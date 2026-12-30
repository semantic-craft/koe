use super::common::{command_at, Sandbox, NOW};
use crate::KoeRuntime;
use koe_client_services::{
    product_store::{VoiceNoteMember, VoiceNoteMembers},
    recording_assets,
};
use koe_engine::product::{AnalysisStage, RecordOrigin};
use serde_json::{json, Value};

fn dispatch(rt: &mut KoeRuntime, cmd: Value) -> Value {
    command_at(rt, cmd, NOW)
}

fn save_audio(dir: &Sandbox, id: &str) {
    let mut wav = koe_engine::wav::OpusWave::wav_header_with_rate(320_000, 16_000).to_vec();
    wav.resize(320_044, 0);
    recording_assets::save_audio(&dir.0, id, &wav).unwrap();
}

#[test]
fn queue_spans_the_library_skips_busy_and_archived_and_replaces_its_own_detail() {
    let dir = Sandbox::new("koe-pending");
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.commit(|w| {
        for index in 0..25 {
            let id = format!("rec-{index:02}");
            w.insert_record(
                id.clone(),
                id.clone(),
                RecordOrigin::ImportedAudio,
                0,
                NOW - 86400 * (index + 1),
                10000,
            )?;
            w.append_transcript(&id, "原文", 0, 9000, "test")?;
        }
        w.set_record_archived("rec-02", true)?;
        w.trash_record("rec-03", NOW * 1000)?;
        w.begin_analysis("rec-04", AnalysisStage::Summarizing)?;
        w.insert_record(
            "missing".into(),
            "无音频".into(),
            RecordOrigin::Bean,
            9,
            NOW,
            5000,
        )?;
        Ok(())
    })
    .unwrap();
    let first = rt.snapshot(NOW);
    assert_eq!(first["recordWindow"]["loadedCount"], 20);
    assert_eq!(first["pendingQueue"]["totalCount"], 22);
    assert_eq!(first["pendingQueue"]["items"][0]["action"], "summarize");
    assert_eq!(first["pendingQueue"]["items"].as_array().unwrap().len(), 20);
    let opened = dispatch(&mut rt, json!({"type":"open_pending","recordId":"rec-01"}));
    assert_eq!(opened["detail"]["id"], "rec-01");
    assert_eq!(opened["pendingQueue"]["nextId"], "rec-05");
    let next = dispatch(&mut rt, json!({"type":"next_pending","recordId":"rec-01"}));
    assert_eq!(next["pendingQueue"]["currentId"], "rec-05");
    assert_eq!(next["pendingQueue"]["totalCount"], 22);
    let late = rt.dispatch_json(r#"{"type":"next_pending","recordId":"rec-01"}"#, NOW);
    assert!(serde_json::from_str::<Value>(&late).unwrap()["error"].is_string());
    let back = dispatch(&mut rt, json!({"type":"back"}));
    assert_eq!(back["section"], "today");
    assert!(back["pendingQueue"]["currentId"].is_null());
    assert!(!back["canGoBack"].as_bool().unwrap());
}

fn split_recording(dir: &Sandbox, silent: bool) -> KoeRuntime {
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let members = VoiceNoteMembers::new(
        "batch".into(),
        20000,
        ["head", "tail"]
            .into_iter()
            .zip([0, 10000])
            .map(|(id, start_ms)| VoiceNoteMember {
                record_id: id.into(),
                start_ms,
                end_ms: start_ms + 10000,
                file_offset_ms: 0,
            })
            .collect(),
        vec![],
    );
    rt.store
        .transact_voice_note(&["head", "tail"], members, |w| {
            for id in ["head", "tail"] {
                w.insert_record(id.into(), id.into(), RecordOrigin::Bean, 7, NOW, 10000)?;
            }
            w.append_transcript("head", "开头", 0, 7000, "test")?;
            let key = w.begin_analysis("tail", AnalysisStage::Transcribing)?;
            if silent {
                w.finish_transcription_no_speech(&key)
            } else {
                w.fail_analysis(&key, "failed")
            }
        })
        .unwrap();
    save_audio(dir, "tail");
    rt
}

#[test]
fn queue_does_not_offer_an_unavailable_summary_for_a_silent_part() {
    let dir = Sandbox::new("koe-pending-silent");
    let mut rt = split_recording(&dir, true);
    assert!(!rt.voice_note_members_ready("head"));
    let snap = rt.snapshot(NOW);
    assert_eq!(
        snap["pendingQueue"]["totalCount"], 0,
        "{}",
        snap["pendingQueue"]
    );
    let stale: Value = serde_json::from_str(
        &rt.dispatch_json(r#"{"type":"open_pending","recordId":"head"}"#, NOW),
    )
    .unwrap();
    assert!(stale["error"].is_string());
}

#[test]
fn one_logical_note_targets_the_unfinished_physical_record_without_resubmitting() {
    let dir = Sandbox::new("koe-pending-split");
    let mut rt = split_recording(&dir, false);
    let snap = rt.snapshot(NOW);
    assert_eq!(snap["pendingQueue"]["totalCount"], 1);
    let item = &snap["pendingQueue"]["items"][0];
    assert_eq!(item["recordId"], "tail");
    assert_eq!(item["title"], "head");
    assert_eq!(item["action"], "transcribe");
    assert!(item["reason"].as_str().unwrap().contains("失败"));
    let revision = rt.store.state().revision;
    let opened = dispatch(&mut rt, json!({"type":"open_pending","recordId":"tail"}));
    assert_eq!(opened["detail"]["id"], "tail");
    assert_eq!(opened["pendingQueue"]["currentId"], "tail");
    assert!(opened["pendingQueue"]["nextId"].is_null());
    assert_eq!(rt.store.state().revision, revision);
}

fn playing(dir: &Sandbox) -> (KoeRuntime, u64) {
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.commit(|w| {
        w.insert_record(
            "heard".into(),
            "录音".into(),
            RecordOrigin::Microphone,
            0,
            NOW,
            10000,
        )?;
        w.append_transcript("heard", "重点", 7200, 9000, "test")?;
        Ok(())
    })
    .unwrap();
    save_audio(dir, "heard");
    dispatch(&mut rt, json!({"type":"select_record","recordId":"heard"}));
    let snap = dispatch(&mut rt, json!({"type":"playback","isPlaying":true}));
    (rt, snap["playback"]["requestId"].as_u64().unwrap())
}

#[test]
fn only_real_playback_can_replace_the_restart_checkpoint() {
    let dir = Sandbox::new("koe-resume");
    let (mut rt, req) = playing(&dir);
    rt.report_playback_progress("heard", req, 1415, true, NOW, NOW);
    rt.report_playback_progress("heard", req, 2530, true, NOW, NOW);
    dispatch(&mut rt, json!({"type":"playback","isPlaying":false}));
    let jump = dispatch(
        &mut rt,
        json!({"type":"open_source","recordId":"heard","segmentId":"S1"}),
    );
    let silent = jump["playback"]["requestId"].as_u64().unwrap();
    rt.report_playback_progress("heard", silent, 7201, false, NOW, NOW);
    rt.report_playback_progress("heard", req, 8000, true, NOW, NOW);
    dispatch(&mut rt, json!({"type":"seek","positionMs":9250}));
    assert_eq!(rt.snapshot(NOW)["resumeListening"]["positionMs"], 2530);
    drop(rt);
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    let today = rt.snapshot(NOW);
    assert_eq!(today["resumeListening"]["recordId"], "heard");
    assert!(!today["playback"]["isPlaying"].as_bool().unwrap());
    let resumed = dispatch(
        &mut rt,
        json!({"type":"resume_listening","recordId":"heard"}),
    );
    assert_eq!(resumed["playback"]["positionMs"], 2530);
    assert_eq!(resumed["playback"]["isPlaying"], true);
    let req = resumed["playback"]["requestId"].as_u64().unwrap();
    let end = rt.report_playback_progress("heard", req, 9999, false, NOW, NOW);
    assert!(end.needs_full_snapshot);
    assert!(rt.snapshot(NOW)["resumeListening"].is_null());
    drop(rt);
    assert!(KoeRuntime::open(&dir.0).unwrap().snapshot(NOW)["resumeListening"].is_null());
}

#[test]
fn replaced_or_deleted_audio_is_not_resumable() {
    for replace in [false, true] {
        let dir = Sandbox::new("koe-resume-stale");
        let (mut rt, req) = playing(&dir);
        rt.report_playback_progress("heard", req, 3000, true, NOW, NOW);
        assert_eq!(rt.snapshot(NOW)["resumeListening"]["positionMs"], 3000);
        if replace {
            let path = recording_assets::audio_path(&dir.0, "heard").unwrap();
            let mut bytes = std::fs::read(&path).unwrap();
            bytes[255] = 1;
            koe_client_base::atomic_fs::write_atomic_private(&path, &bytes).unwrap();
        } else {
            dispatch(&mut rt, json!({"type":"trash_record","recordId":"heard"}));
        }
        assert!(rt.snapshot(NOW)["resumeListening"].is_null());
        let rejected: Value = serde_json::from_str(
            &rt.dispatch_json(r#"{"type":"resume_listening","recordId":"heard"}"#, NOW),
        )
        .unwrap();
        assert!(rejected["error"].is_string());
    }
}

#[test]
fn finishing_a_part_preserves_the_next_physical_start_across_reopen() {
    for one_callback in [false, true] {
        let dir = Sandbox::new("koe-resume-at-cut");
        let mut rt = split_recording(&dir, false);
        save_audio(&dir, "head");
        dispatch(&mut rt, json!({"type":"select_record","recordId":"head"}));
        let snap = dispatch(&mut rt, json!({"type":"playback","isPlaying":true}));
        let request = snap["playback"]["requestId"].as_u64().unwrap();
        if !one_callback {
            rt.report_playback_progress("head", request, 8000, true, NOW, NOW);
            assert_eq!(rt.snapshot(NOW)["resumeListening"]["positionMs"], 8000);
        }
        let end = rt.report_playback_progress("head", request, 10000, false, NOW, NOW);
        let snapshot = rt.snapshot(NOW);
        let mark = &snapshot["resumeListening"];
        assert_eq!(mark["recordId"], "tail", "{mark}");
        assert_eq!(mark["positionMs"], 10000);
        assert_eq!(mark["durationMs"], 20000);
        assert_eq!(mark["title"], "head");
        assert_eq!(snapshot["playback"]["isPlaying"], false);
        assert!(end.needs_full_snapshot);
        drop(rt);
        let mut rt = KoeRuntime::open(&dir.0).unwrap();
        assert_eq!(rt.snapshot(NOW)["resumeListening"], *mark);
        let snap = dispatch(
            &mut rt,
            json!({"type":"resume_listening","recordId":"tail"}),
        );
        assert_eq!(snap["playback"]["recordId"], "tail");
        assert_eq!(snap["playback"]["positionMs"], 0);
        assert_eq!(snap["playback"]["isPlaying"], true);
        let next = snap["playback"]["requestId"].as_u64().unwrap();
        rt.report_playback_progress("tail", next, 1200, true, NOW, NOW);
        assert_eq!(rt.snapshot(NOW)["resumeListening"]["positionMs"], 11200);
        rt.report_playback_progress("tail", next, 10000, false, NOW, NOW);
        assert!(rt.snapshot(NOW)["resumeListening"].is_null());
    }
}

#[test]
fn a_cut_does_not_claim_a_missing_or_replaced_next_recording() {
    for replace in [false, true] {
        let dir = Sandbox::new("koe-resume-missing-part");
        let mut rt = split_recording(&dir, false);
        save_audio(&dir, "head");
        let path = recording_assets::audio_path(&dir.0, "tail").unwrap();
        if !replace {
            std::fs::remove_file(&path).unwrap();
        }
        dispatch(&mut rt, json!({"type":"select_record","recordId":"head"}));
        let snap = dispatch(&mut rt, json!({"type":"playback","isPlaying":true}));
        let request = snap["playback"]["requestId"].as_u64().unwrap();
        rt.report_playback_progress("head", request, 8000, true, NOW, NOW);
        rt.report_playback_progress("head", request, 10000, false, NOW, NOW);
        if replace {
            assert_eq!(rt.snapshot(NOW)["resumeListening"]["recordId"], "tail");
            let mut bytes = std::fs::read(&path).unwrap();
            bytes[255] = 1;
            koe_client_base::atomic_fs::write_atomic_private(&path, &bytes).unwrap();
        }
        assert!(rt.snapshot(NOW)["resumeListening"].is_null());
    }
}

#[test]
fn a_final_short_part_retires_only_the_bookmark_of_its_own_note() {
    let dir = Sandbox::new("koe-resume-tail-only");
    let mut rt = split_recording(&dir, false);
    save_audio(&dir, "head");
    rt.commit(|w| {
        w.insert_record(
            "another".into(),
            "另一条录音".into(),
            RecordOrigin::ImportedAudio,
            0,
            NOW,
            10000,
        )
    })
    .unwrap();
    save_audio(&dir, "another");
    dispatch(&mut rt, json!({"type":"select_record","recordId":"head"}));
    let snap = dispatch(&mut rt, json!({"type":"playback","isPlaying":true}));
    let first = snap["playback"]["requestId"].as_u64().unwrap();
    rt.report_playback_progress("head", first, 8000, true, NOW, NOW);
    dispatch(&mut rt, json!({"type":"playback","isPlaying":false}));
    for id in ["another", "tail"] {
        dispatch(&mut rt, json!({"type":"select_record","recordId":id}));
        dispatch(&mut rt, json!({"type":"seek","positionMs":9800}));
        let snap = dispatch(&mut rt, json!({"type":"playback","isPlaying":true}));
        assert_eq!(snap["playback"]["recordId"], id);
        assert_eq!(snap["resumeListening"]["recordId"], "head");
        let req = snap["playback"]["requestId"].as_u64().unwrap();
        rt.report_playback_progress(id, req, 10000, false, NOW, NOW);
    }
    assert!(rt.snapshot(NOW)["resumeListening"].is_null());
    drop(rt);
    assert!(KoeRuntime::open(&dir.0).unwrap().snapshot(NOW)["resumeListening"].is_null());
}
