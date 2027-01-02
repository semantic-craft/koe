use super::*;
use crate::host::platform::HostPlatformKind;

const F: u32 = NOW as u32;
fn ios() -> (Sandbox, KoeRuntime) {
    let dir = Sandbox::new();
    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.platform.kind = HostPlatformKind::Ios;
    rt.env = crate::RuntimeEnv::deterministic(NOW + 86400, 1, Some(28800));
    send(
        &mut rt,
        json!({"type":"set_bean_auto_download","enabled":false}),
    );
    (dir, rt)
}
fn send(rt: &mut KoeRuntime, cmd: Value) -> Value {
    serde_json::from_str(&rt.dispatch_json(&cmd.to_string(), NOW)).unwrap()
}
fn queue(rt: &mut KoeRuntime, id: u32, priority: bool) -> Value {
    let snap = send(
        rt,
        json!({"type":"queue_bean_recording","fileId":id,"prioritize":priority}),
    );
    assert!(snap["error"].is_null(), "{}", snap["error"]);
    snap["device"].clone()
}
fn page(rt: &mut KoeRuntime, ids: &[u32]) {
    let entries: Vec<_> = ids.iter().map(|&id| (id, 800, F + 2)).collect();
    rt.ingest_ble_chunk(&build_catalog_1b0e_rx(&entries), NOW);
}
fn pulls(rt: &mut KoeRuntime) -> Vec<(u32, u32)> {
    extract_1a07_pull_requests(&rt.drain_outbound_ble_frames())
}
fn audio(rt: &mut KoeRuntime, key: &[u8; 32], start: u32, end: u32) {
    rt.ingest_ble_chunk(&build_head_rx(key, F, 40 * 166, &[7; 32], &[8; 16]), NOW);
    rt.ingest_ble_chunk(
        &build_encrypted_custom_slices_rx(
            &[7; 32],
            &[8; 16],
            start,
            end - start,
            &REAL_OPUS_20MS_440HZ_PACKET,
            None,
        ),
        NOW,
    );
    if end == 40 {
        rt.ingest_ble_chunk(&build_rx_frame(0x1a, 0x0a, &F.to_le_bytes()), NOW);
    }
}
fn interrupt(rt: &mut KoeRuntime) {
    send(
        rt,
        json!({"type":"device_event","event":"disconnected","connectionId":"bean"}),
    );
}
#[test]
fn ios_progressive_catalog_generation_history_order_and_auto_boundary() {
    for auto in [true, false] {
        let (_dir, mut rt) = ios();
        send(
            &mut rt,
            json!({"type":"set_bean_auto_download","enabled":auto}),
        );
        connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
        let before = rt.snapshot(NOW);
        page(&mut rt, &[11, F - 1, 12, F, 13, 14, 15, 16, 17, 18]);
        let snap = rt.snapshot(NOW);
        assert!(snap["generation"].as_u64() > before["generation"].as_u64());
        let d = &snap["device"];
        assert_eq!(d["catalogLoading"], true);
        assert_ne!(d["catalogHistory"]["current"], true);
        assert!(!rt.device.test_session().has_complete_catalog());
        assert_eq!(rt.device.test_session().iter_catalog().count(), 0);
        assert!(pulls(&mut rt).is_empty());
        let files = &d["files"];
        assert_eq!(files[0]["id"], F);
        assert_eq!(files[0]["createdAtEpochSec"], F);
        assert_eq!(files[0]["displayTitle"], "01-15 16:00 录音");
        assert_eq!(files[9]["title"], "录音 11");
        assert!(files[9]["displayTitle"].is_null());
        page(&mut rt, &[19]);
        assert_eq!(
            rt.snapshot(NOW)["device"]["catalogHistory"]["knownCount"],
            11
        );
        assert_eq!(!pulls(&mut rt).is_empty(), auto);
    }
}
#[test]
fn ios_first_page_sync_and_file_queue_survive_interrupt() {
    let (_dir, mut rt) = ios();
    let key = connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
    let ids = [F, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    page(&mut rt, &ids);
    assert_eq!(
        queue(&mut rt, F, false)["files"][0]["queuedForTranscribe"],
        true
    );
    assert_eq!(pulls(&mut rt), [(F, 0)]);
    page(&mut rt, &[10]);
    assert_eq!(queue(&mut rt, 1, false)["transferPhase"], "pulling_offline");
    assert!(pulls(&mut rt).is_empty());
    audio(&mut rt, &key, 0, 20);
    interrupt(&mut rt);
    let d = queue(&mut rt, 2, false);
    assert!(d["files"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["id"] == 2 && f["queued"] == true));
    let key = connect_simulated_bean_raw(&mut rt, "again", NOW, 0);
    assert_eq!(pulls(&mut rt), [(F, 20 * 166)]);
    audio(&mut rt, &key, 20, 40);
    assert_eq!(pulls(&mut rt), [(1, 0)]);
    page(&mut rt, &ids);
    let s = rt.snapshot(NOW);
    let file = &s["device"]["files"][0];
    assert_eq!(file["synced"], true);
    assert_ne!(file["queuedForTranscribe"], true);
    let id = file["entryRecordId"].as_str().unwrap();
    assert_eq!(file["recordStage"], "pending_transcribe");
    assert_eq!(s["speech"]["pendingRetryRecordId"], id);
    assert!(rt.processing.is_auto_transcribe_queued(id));
    rt.processing.dequeue_auto_transcribe(id);
    queue(&mut rt, F, true);
    assert!(rt.processing.is_auto_transcribe_queued(id));
    let s = send(&mut rt, json!({"type":"select_record","recordId":id}));
    for row in [&s["records"][0], &s["detail"]] {
        assert_eq!(row["displayTitle"], "01-15 16:00 录音");
        assert_eq!(row["beanOfflineNote"], true);
        assert_eq!(row["recordStage"], "pending_transcribe");
    }
    assert!(rt
        .store
        .record_header(id)
        .unwrap()
        .title()
        .starts_with("录音 "));
}
#[test]
fn ios_preemption_rejection_disconnect_and_device_identity() {
    for end in ["device_disconnect", "device_release", "switch"] {
        let (_dir, mut rt) = ios();
        rt.device.test_session_mut().reconnect_on_busy = true;
        send(
            &mut rt,
            json!({"type":"set_bean_auto_download","enabled":true}),
        );
        connect_simulated_bean(&mut rt, "bean", NOW);
        page(&mut rt, &[F]);
        assert_eq!(pulls(&mut rt), [(F, 0)]);
        page(&mut rt, &[F, 11, 12]);
        let bad = send(&mut rt, json!({"type":"queue_bean_recording","fileId":999}));
        assert!(bad["error"].is_string());
        assert!(!bad["device"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["queuedForTranscribe"] == true));
        assert_eq!(
            queue(&mut rt, 11, false)["transferPhase"],
            "pulling_offline"
        );
        let d = send(&mut rt, json!({"type":"queue_bean_recording","fileId":12}));
        assert_eq!(d["device"]["transferPhase"], "reconnecting");
        if end == "switch" {
            interrupt(&mut rt);
            let telemetry = common::build_telemetry_rx_with(b"D3200COLLAR00002", 8, 0, 0);
            common::connect_simulated_bean_raw(
                &mut rt,
                "other",
                NOW,
                Some(&telemetry),
                false,
                false,
            );
            page(&mut rt, &[12, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
        } else {
            send(&mut rt, json!({"type":end}));
        }
        let d = rt.snapshot(NOW);
        for f in d["device"]["files"].as_array().unwrap() {
            assert_ne!(f["queuedForTranscribe"], true);
            if end == "switch" {
                assert_ne!(f["id"], F);
            }
        }
    }
}

fn stage_multiple_cuts(rt: &mut KoeRuntime) {
    use koe_engine::session::{FinalizedRecording, RecordingEntry};
    rt.set_all_day_vad_config(koe_engine::VadSegmenterConfig {
        soft_min_ms: 90_020,
        hard_max_ms: 90_020,
        ..Default::default()
    });
    let mut frame = [0; OPUS_FRAME_BYTES];
    frame[..REAL_OPUS_20MS_440HZ_PACKET.len()].copy_from_slice(&REAL_OPUS_20MS_440HZ_PACKET);
    let mut audio = frame.repeat(178_000 / 20);
    audio.resize(181_000 / 20 * OPUS_FRAME_BYTES, 0);
    rt.device.test_finalized_mut().push(FinalizedRecording {
        entry: RecordingEntry {
            id: F,
            bean_file_id: F,
            created_at_epoch_sec: NOW + 86400,
            duration_ms: 181_000,
            marks_ms: vec![],
            byte_count: audio.len() as u32,
        },
        ogg_opus_bytes: koe_engine::ogg_opus::OggOpus::mux_raw_frames(&audio),
        raw_opus_frames: audio,
        is_realtime: false,
        is_complete: true,
        base_slice_offset: 0,
    });
}

#[test]
fn ios_cloud_consent_excludes_every_finalized_bean_cut() {
    let (_dir, mut rt) = ios();
    stage_multiple_cuts(&mut rt);
    rt.resolve_speech("cloud", None, true, false).unwrap();
    rt.save_device_recordings(NOW + 86400).unwrap();
    let note = rt
        .store
        .voice_note_for_batch(&format!("bean-offline-{F}"))
        .unwrap();
    assert_eq!(note.members.len(), 2);
    for member in &note.members {
        assert!(!rt.processing.is_auto_transcribe_queued(&member.record_id));
    }
}

#[test]
fn ios_cloud_consent_allows_explicit_requeue_during_download() {
    let (_dir, mut rt) = ios();
    let key = connect_simulated_bean(&mut rt, "bean", NOW);
    page(&mut rt, &[F, F - 1]);
    queue(&mut rt, F, false);
    queue(&mut rt, F - 1, false);
    rt.resolve_speech("cloud", None, true, false).unwrap();
    assert!(!rt.device.queued_for_transcribe(F));
    assert!(!rt.device.queued_for_transcribe(F - 1));
    queue(&mut rt, F, false);
    audio(&mut rt, &key, 0, 40);
    let snap = rt.snapshot(NOW);
    let id = snap["device"]["files"][0]["entryRecordId"]
        .as_str()
        .unwrap();
    assert!(rt.processing.is_auto_transcribe_queued(id));
    assert!(!rt.device.queued_for_transcribe(F - 1));
}

#[test]
fn ios_multiple_cuts_enqueued_before_consumption_preserve_reader() {
    let (_dir, mut rt) = ios();
    let s = send(
        &mut rt,
        json!({"type":"create_note","title":"reading","text":"stay here"}),
    );
    let reader = s["selectedRecordId"].as_str().unwrap();
    connect_simulated_bean(&mut rt, "bean", NOW);
    rt.ingest_ble_chunk(&build_catalog_1b0e_rx(&[(F, 181_000, F + 181)]), NOW);
    queue(&mut rt, F, false);
    stage_multiple_cuts(&mut rt);
    rt.save_device_recordings(NOW + 86400).unwrap();
    let note = rt
        .store
        .voice_note_for_batch(&format!("bean-offline-{F}"))
        .unwrap();
    assert_eq!(note.members.len(), 2);
    for m in &note.members {
        assert!(rt.processing.is_auto_transcribe_queued(&m.record_id));
    }
    let snap = rt.snapshot(NOW + 86400);
    assert_eq!(snap["selectedRecordId"], reader);
    assert_eq!(
        snap["speech"]["pendingRetryRecordId"],
        note.members[0].record_id
    );
    let file = &snap["device"]["files"][0];
    assert_eq!(file["entryRecordId"], note.note_id);
    assert_ne!(file["queuedForTranscribe"], true);
    let id = note.note_id.clone();
    let snap = send(&mut rt, json!({"type":"select_record","recordId":id}));
    assert_eq!(snap["detail"]["beanOfflineNote"], true);
    assert_eq!(snap["detail"]["displayTitle"], "01-15 16:00 录音");
}

#[test]
fn ios_rejects_unverified_or_recording_and_clears_on_restore() {
    for (serial, status) in [(b"0000000000000000", 0), (b"D3200COLLAR00001", 1)] {
        let (_dir, mut rt) = ios();
        let telemetry = common::build_telemetry_rx_with(serial, 8, 0, status);
        common::connect_simulated_bean_raw(&mut rt, "bean", NOW, Some(&telemetry), false, false);
        page(&mut rt, &[F]);
        let bad = send(&mut rt, json!({"type":"queue_bean_recording","fileId":F}));
        assert!(bad["error"].is_string());
        assert!(!rt.device.queued_for_transcribe(F));
    }
    let (_dir, mut rt) = ios();
    let backup =
        crate::tests::library_backup::success(&mut rt, json!({"type":"create_library_backup"}));
    connect_simulated_bean(&mut rt, "bean", NOW);
    page(&mut rt, &[F]);
    interrupt(&mut rt);
    queue(&mut rt, F, false);
    assert!(rt.device.queued_for_transcribe(F));
    crate::tests::library_backup::restore_from(&mut rt, &backup["entries"][0]["path"]);
    assert!(!rt.device.queued_for_transcribe(F));
    connect_simulated_bean_raw(&mut rt, "again", NOW, 0);
    assert!(pulls(&mut rt).is_empty());
}

#[test]
fn ios_priority_head_after_link_reset_and_manual_first_page() {
    let (_dir, mut rt) = ios();
    rt.device.test_session_mut().reconnect_on_busy = true;
    send(
        &mut rt,
        json!({"type":"set_bean_auto_download","enabled":true}),
    );
    connect_simulated_bean(&mut rt, "bean", NOW);
    page(&mut rt, &[F]);
    assert_eq!(pulls(&mut rt), [(F, 0)]);
    page(&mut rt, &[F, 11, 12]);
    queue(&mut rt, 11, false);
    queue(&mut rt, 12, true);
    interrupt(&mut rt);
    connect_simulated_bean_raw(&mut rt, "again", NOW, 0);
    assert_eq!(pulls(&mut rt), [(12, 0)]);
    let (_dir, mut rt) = ios();
    connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
    page(&mut rt, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    assert!(send(&mut rt, json!({"type":"device_download","fileId":10}))["error"].is_null());
    assert_eq!(pulls(&mut rt), [(10, 0)]);
}

#[test]
fn ios_progress_second_page_late_tail_and_retry() {
    let (_dir, mut rt) = ios();
    connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
    let first: Vec<_> = (1..=10).collect();
    let second: Vec<_> = (11..=20).collect();
    page(&mut rt, &first);
    let before = rt.snapshot(NOW);
    page(&mut rt, &second);
    let s = rt.snapshot(NOW);
    assert!(s["generation"].as_u64() > before["generation"].as_u64());
    assert_eq!(s["device"]["files"].as_array().unwrap().len(), 20);
    assert!(rt.device.test_session().iter_catalog().next().is_none());
    rt.poll_timers(3000, NOW + 3);
    rt.ingest_ble_chunk(&build_catalog_1b0e_rx(&[(99, 800, F)]), NOW + 3);
    assert_eq!(rt.snapshot(NOW + 3)["device"]["files"][0]["id"], 20);
    assert!(!rt.device.test_session().has_complete_catalog());
    page(&mut rt, &first);
    page(&mut rt, &[21]);
    let d = &rt.snapshot(NOW + 4)["device"];
    assert_eq!(d["files"].as_array().unwrap().len(), 11);
    assert_eq!(d["catalogHistory"]["knownCount"], 11);
    assert!(pulls(&mut rt).is_empty());
}

#[test]
fn ios_machine_stages_preserve_manual_all_day_and_custom_title() {
    use koe_engine::product::{AllDaySegment, AnalysisStage, RecordOrigin};
    let (_dir, mut rt) = ios();
    rt.commit(|w| {
        for id in ["silent", "failed", "manual"] {
            w.insert_record(
                id.into(),
                "录音 11".into(),
                RecordOrigin::Bean,
                11,
                NOW,
                1000,
            )?;
        }
        w.group_all_day(
            "manual",
            AllDaySegment {
                run_id: "user-run".into(),
                ordinal: 1,
            },
        )?;
        let key = w.begin_analysis("silent", AnalysisStage::Transcribing)?;
        w.finish_transcription_no_speech(&key)?;
        let key = w.begin_analysis("failed", AnalysisStage::Transcribing)?;
        w.fail_analysis(&key, "error")
    })
    .unwrap();
    for (id, stage) in [
        ("silent", "no_speech"),
        ("failed", "failed"),
        ("manual", "pending_transcribe"),
    ] {
        let s = send(&mut rt, json!({"type":"select_record","recordId":id}));
        assert_eq!(s["detail"]["recordStage"], stage);
        assert!(s["detail"]["beanOfflineNote"].is_null());
        assert!(s["detail"]["displayTitle"].is_null());
    }
    let key = connect_simulated_bean(&mut rt, "bean", NOW);
    page(&mut rt, &[F]);
    queue(&mut rt, F, false);
    audio(&mut rt, &key, 0, 40);
    let s = rt.snapshot(NOW);
    let id = s["device"]["files"][0]["entryRecordId"].as_str().unwrap();
    rt.commit(|w| w.rename_record(id, "周会")).unwrap();
    let s = send(&mut rt, json!({"type":"select_record","recordId":id}));
    assert_eq!(s["device"]["files"][0]["recordTitle"], "周会");
    assert!(s["detail"]["displayTitle"].is_null());
    assert_eq!(s["detail"]["title"], "周会");
}

#[test]
fn ios_first_page_receipt_survives_restart_without_completing_catalog() {
    let (dir, mut rt) = ios();
    let key = connect_simulated_bean_raw(&mut rt, "bean", NOW, 0);
    page(&mut rt, &[F, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
    queue(&mut rt, F, false);
    audio(&mut rt, &key, 0, 40);
    let s = rt.snapshot(NOW);
    assert_eq!(s["device"]["files"][0]["synced"], true);
    let history = &s["device"]["catalogHistory"];
    assert_eq!(history["current"], false);
    assert_eq!(history["lastCheckedEpochSec"], 0);
    let receipt = &history["entries"][0];
    assert_eq!(receipt["id"], F);
    assert_eq!(receipt["saved"], true);
    assert_eq!(receipt["durationMs"], 800);
    assert_eq!(receipt["lastSeenEpochSec"], NOW);
    assert_eq!(receipt["recordId"], s["device"]["files"][0]["entryRecordId"]);
    assert!(!rt.device.test_session().has_complete_catalog());
    interrupt(&mut rt);
    drop(rt);

    let mut rt = KoeRuntime::open(&dir.0).unwrap();
    rt.platform.kind = HostPlatformKind::Ios;
    let other = common::build_telemetry_rx_with(b"D3200COLLAR00002", 8, 0, 0);
    common::connect_simulated_bean_raw(&mut rt, "other", NOW, Some(&other), false, false);
    page(&mut rt, &[F]);
    let s = rt.snapshot(NOW);
    let file = &s["device"]["files"][0];
    assert_eq!(file["synced"], false);
    assert!(file["entryRecordId"].is_null());
    queue(&mut rt, F, false);
    assert_eq!(pulls(&mut rt), [(F, 0)]);
}

#[test]
fn ios_recording_reconnect_resumes_accepted_queue_when_idle() {
    let (_dir, mut rt) = ios();
    connect_simulated_bean(&mut rt, "bean", NOW);
    page(&mut rt, &[F]);
    interrupt(&mut rt);
    queue(&mut rt, F, false);
    let key = connect_simulated_bean_raw(&mut rt, "again", NOW, 1);
    assert!(pulls(&mut rt).is_empty());
    assert!(rt.device.queued_for_transcribe(F));
    rt.ingest_ble_chunk(&build_telemetry_rx(0, 8), NOW);
    assert_eq!(pulls(&mut rt), [(F, 0)]);
    audio(&mut rt, &key, 0, 40);
    let s = rt.snapshot(NOW);
    let id = s["device"]["files"][0]["entryRecordId"].as_str().unwrap();
    assert_eq!(s["speech"]["pendingRetryRecordId"], id);
}

#[test]
fn ios_terminal_pull_failure_clears_queue_and_allows_retry() {
    let (_dir, mut rt) = ios();
    connect_simulated_bean(&mut rt, "bean", NOW);
    page(&mut rt, &[F]);
    queue(&mut rt, F, true);
    assert_eq!(pulls(&mut rt), [(F, 0)]);
    let mut head = F.to_le_bytes().to_vec();
    head.extend_from_slice(&u32::MAX.to_le_bytes());
    head.push(1);
    rt.ingest_ble_chunk(&build_rx_frame(0x1a, 0x07, &head), NOW);
    let s = rt.snapshot(NOW);
    let device = &s["device"];
    assert_eq!(device["transferPhase"], "failed");
    assert_eq!(device["transferErrorCode"], 1);
    let file = &device["files"][0];
    assert_ne!(file["queuedForTranscribe"], true);
    assert_ne!(file["queued"], true);
    assert!(s["error"].as_str().is_some_and(|e| e.contains("取回")));
    queue(&mut rt, F, true);
    assert_eq!(pulls(&mut rt), [(F, 0)]);
}
