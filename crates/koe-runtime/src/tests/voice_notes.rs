mod manual_marks;

use super::{batch_recovery_tests::read_http_request, common::poll_until};
use koe_engine::product::ReviewState;
use std::{
    io::{ErrorKind, Write},
    net::TcpListener,
    time::{Duration, Instant},
};

use super::common::{command_at, Sandbox, NOW};
use crate::{KoeRuntime, MicrophonePcmChunk, PcmIngestStatus, RecordQuery};
use koe_client_services::recording_assets;
use koe_engine::product::{RecordMode, RecordOrigin};
use serde_json::json;

fn capture(runtime: &mut KoeRuntime, sample: i16) -> String {
    let start = command_at(
        runtime,
        json!({"type":"start_microphone","inputId":"","includeSystem":false}),
        NOW,
    );
    let id = start["microphone"]["recordId"].as_str().unwrap();
    let session = start["microphone"]["sessionId"].as_str().unwrap();
    command_at(
        runtime,
        json!({"type":"microphone_started","recordId":id,"sessionId":session,"lane":"microphone","sampleRate":16000}),
        NOW,
    );
    for sequence in 0..900 {
        let receipt = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
            record_id: id,
            session_id: session,
            lane: "microphone",
            sequence,
            samples: &[sample; 320],
            timing: None,
            last_projected_now_sec: 0,
            now: NOW + sequence / 50,
        });
        assert_eq!(receipt.status, PcmIngestStatus::Accepted);
        runtime.drain_local_asr_effects();
    }
    command_at(runtime, json!({"type":"stop_microphone"}), NOW + 18);
    command_at(
        runtime,
        json!({"type":"microphone_stopped","recordId":id,"sessionId":session,"lane":"microphone","sequence":900}),
        NOW + 18,
    );
    runtime.drain_local_asr_effects();
    id.to_owned()
}

#[test]
fn no_model_keeps_the_original_recording_after_reopen() {
    let dir = Sandbox::new("voice-note-no-model");
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let id = capture(&mut runtime, 300);
    let path = recording_assets::audio_path(&dir.0, &id).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert!(bytes.len() >= 18 * 16_000 * 2);
    drop(runtime);

    let mut reopened = KoeRuntime::open(&dir.0).unwrap();
    reopened.poll_timers(1_000, NOW + 86_400);
    assert_eq!(reopened.query_records(RecordQuery::All).len(), 1);
    let record = reopened.record(&id).unwrap();
    assert_eq!(record.mode, RecordMode::QuickNote);
    assert_eq!(record.aggregate.created_at_epoch_sec, NOW);
    assert_eq!(record.aggregate.duration_ms, 18_000);
    assert!(record.aggregate.spine.is_empty());
    assert!(record.aggregate.minutes.is_none());
    assert!(reopened.store.state().items.is_empty());
    assert_eq!(std::fs::read(path).unwrap(), bytes);
}

// Fictional excerpts only. Long recordings use sparse offsets in seconds.
// These checks cover what reaches the model, not how the model interprets it.
struct Example {
    id: &'static str,
    duration: u64,
    excerpts: &'static [(u64, &'static str)],
    keep: &'static [&'static str],
    avoid: &'static [&'static str],
}

const STEPS: Example = Example {
    id: "two-steps",
    duration: 18,
    excerpts: &[(0, "先整理表格。"), (9, "再发给同事。")],
    keep: &["先整理表格", "再发给同事"],
    avoid: &["已经发送", "明天截止"],
};

const EXAMPLES: [Example; 9] = [
    STEPS,
    Example {
        id: "plugin",
        duration: 31,
        excerpts: &[(0, "想过做个辨认鸟叫的插件，还得看看能不能离线用。")],
        keep: &["辨认鸟叫", "能不能离线用"],
        avoid: &["已决定开发", "支持离线使用"],
    },
    Example {
        id: "delay",
        duration: 24,
        excerpts: &[(0, "夜观活动可能推迟，等气象站回信再说。")],
        keep: &["可能推迟", "等气象站回信"],
        avoid: &["活动已延期", "活动取消"],
    },
    Example {
        id: "choice",
        duration: 48,
        excerpts: &[
            (0, "带《雾泽》还是《桥边》？"),
            (22, "就带《桥边》，开本小，路上方便翻。"),
        ],
        keep: &["《雾泽》还是《桥边》", "就带《桥边》", "开本小"],
        avoid: &["两本都带", "决定带《雾泽》"],
    },
    Example {
        id: "reading-morning",
        duration: 76,
        excerpts: &[
            (0, "《桥边》里渡口的钟停了。"),
            (48, "那封信的日期是按谁的钟写的？"),
        ],
        keep: &["渡口的钟停了", "按谁的钟写的"],
        avoid: &["按船长的钟写的", "只读前两章"],
    },
    Example {
        id: "reading-evening",
        duration: 92,
        excerpts: &[
            (0, "今晚想读完《桥边》。"),
            (63, "改主意了，只读前两章，画一张人物关系图。"),
        ],
        keep: &["今晚想读完", "改主意了", "只读前两章", "人物关系图"],
        avoid: &["决定今晚读完", "渡口的钟"],
    },
    Example {
        id: "method",
        duration: 245,
        excerpts: &[
            (0, "先遮住图注，写下自己的解释。"),
            (184, "用这一招看潮汐图，再对照图注找误读。"),
        ],
        keep: &["遮住图注", "自己的解释", "潮汐图", "找误读"],
        avoid: &["已验证有效", "全员采用"],
    },
    Example {
        id: "monologue",
        duration: 2140,
        excerpts: &[
            (0, "我原以为页码足够定位引文。"),
            (891, "换了个版本，同一页只剩插画。"),
            (2070, "以后再记章节名。没有章节名的长诗怎么定位？"),
        ],
        keep: &["页码足够", "同一页只剩插画", "再记章节名", "长诗怎么定位"],
        avoid: &["页码一律无效", "长诗按行号定位"],
    },
    Example {
        id: "dialogue",
        duration: 3600,
        excerpts: &[
            (0, "我问，为什么重读时总跳过序言？"),
            (1172, "助手说，可能是序言没有情节。"),
            (1819, "有人反驳，我写的序言有故事，读者还是跳过了。"),
            (3550, "我改个猜想，会不会和排版有关？怎么验证？"),
        ],
        keep: &[
            "跳过序言",
            "助手说",
            "有人反驳",
            "有故事",
            "排版有关",
            "怎么验证",
        ],
        avoid: &["大家一致认为", "已证实排版导致跳读"],
    },
];

#[test]
fn nine_notes_keep_separate_ordered_sources_after_reopen() {
    let dir = Sandbox::new("voice-note-excerpts");
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime
        .commit(|w| {
            for (index, case) in EXAMPLES.iter().enumerate() {
                w.insert_record(
                    case.id.into(),
                    case.id.into(),
                    RecordOrigin::Note,
                    0,
                    NOW + 3600 * index as u64,
                    case.duration * 1_000,
                )?;
                w.set_record_mode(case.id, RecordMode::QuickNote)?;
                for &(second, line) in case.excerpts {
                    w.append_transcript(
                        case.id,
                        line,
                        second * 1000,
                        (second + 8) * 1000,
                        "manual",
                    )?;
                }
            }
            Ok(())
        })
        .unwrap();
    drop(runtime);
    let reopened = KoeRuntime::open(&dir.0).unwrap();
    assert_eq!(
        reopened.query_records(RecordQuery::All).len(),
        EXAMPLES.len()
    );
    for case in EXAMPLES {
        let record = reopened.record(case.id).unwrap();
        let spine = &record.aggregate.spine;
        assert_eq!(
            spine
                .iter()
                .map(|s| (s.start_ms / 1000, s.text.as_str()))
                .collect::<Vec<_>>(),
            case.excerpts,
            "{}",
            case.id
        );
        let numbered = spine.format_numbered_transcript_with_marks(&record.aggregate.bookmarks);
        for expected in case.keep {
            assert!(numbered.contains(expected), "{} lost {expected}", case.id);
        }
        for invented in case.avoid {
            assert!(!numbered.contains(invented), "{} added {invented}", case.id);
        }
    }
}

// A loopback chat endpoint counts actual requests. Local speech uses host callbacks.
fn local_speech(runtime: &mut KoeRuntime, chat: &TcpListener) {
    let config = json!({"type":"configure_provider","model":"fixture","chatEndpoint":format!("http://{}/chat/completions",chat.local_addr().unwrap())});
    // command_at deliberately opts into cloud speech for provider configuration.
    let result: serde_json::Value =
        serde_json::from_str(&runtime.dispatch_json(&config.to_string(), NOW)).unwrap();
    assert!(result["error"].is_null(), "{}", result["error"]);
    command_at(
        runtime,
        json!({"type":"configure_speech","engine":"apple_speech"}),
        NOW,
    );
    command_at(
        runtime,
        json!({"type":"local_asr_readiness","state":"ready","message":"ready"}),
        NOW,
    );
}

fn assert_no_work(runtime: &KoeRuntime, id: &str, chat: &TcpListener) {
    assert!(runtime.active_local_speech_jobs().is_empty());
    assert!(!runtime.processing.has_pending_transcription(id));
    assert!(!runtime.processing.is_auto_transcribe_queued(id));
    assert!(!runtime.processing.is_auto_summarize_queued(id));
    assert!(!runtime.processing.has_pending_summary(id));
    assert_eq!(chat.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[test]
fn only_final_speech_triggers_one_summary_and_reading_never_requeues_it() {
    let dir = Sandbox::new("voice-note-summary");
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let chat = TcpListener::bind("127.0.0.1:0").unwrap();
    chat.set_nonblocking(true).unwrap();
    local_speech(&mut runtime, &chat);
    let id = capture(&mut runtime, 300);
    assert!(recording_assets::audio_path(&dir.0, &id).unwrap().exists());
    let op = runtime.active_local_speech_jobs()[0].operation_id;
    let now = NOW + 18;
    command_at(
        &mut runtime,
        json!({"type":"local_asr_result","operationId":op,"text":"草稿","startMs":0,"endMs":600,"isFinal":false}),
        now,
    );
    runtime.poll_timers(0, now);
    assert!(runtime.record(&id).unwrap().aggregate.spine.is_empty());
    assert!(!runtime.processing.has_pending_summary(&id));
    assert_eq!(chat.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    for &(start, line) in STEPS.excerpts {
        command_at(
            &mut runtime,
            json!({"type":"local_asr_result","operationId":op,"text":line,"startMs":start*1000,"endMs":(start+5)*1000,"isFinal":true}),
            now,
        );
    }
    command_at(
        &mut runtime,
        json!({"type":"local_asr_finished","operationId":op}),
        now,
    );
    finish_remaining_speech(&mut runtime, now);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut stream = loop {
        runtime.poll_timers(0, now);
        match chat.accept() {
            Ok((stream, _)) => break stream,
            Err(err) if err.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            Err(err) => panic!("expected an automatic summary request: {err}. segments={}, error={}, state={:?}, queued={}", runtime.record(&id).unwrap().aggregate.spine.iter().len(), runtime.snapshot(now)["error"], runtime.record(&id).unwrap().analysis, runtime.processing.is_auto_summarize_queued(&id)),
        }
    };
    stream.set_nonblocking(false).unwrap();
    let request = read_http_request(&mut stream);
    assert!(request.starts_with("POST /chat/completions "));
    assert!(!request.contains("草稿"));
    for &(_, line) in STEPS.excerpts {
        assert!(request.contains(line));
    }
    // Echo two sourced actions to test ingestion, never to grade model output.
    let minutes = json!({
        "schemaVersion": 2, "title":"表格", "overview":"整理表格再发给同事",
        "topics":[{"text":"表格","summary":"整理表格再发给同事","sources":["S1","S2"]}],
        "decisions":[], "questions":[], "terms":[], "reviewItems":[],
        "actions":[{"text":STEPS.keep[0],"sources":["S1"]},{"text":STEPS.keep[1],"sources":["S2"]}]
    });
    let body = json!({"choices":[{"message":{"content":minutes.to_string()}}]}).to_string();
    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
    drop(stream);
    poll_until(&mut runtime, 0, now, Duration::from_secs(5), |r| {
        r.record(&id).unwrap().aggregate.minutes.is_some()
    });
    assert_no_work(&runtime, &id, &chat);
    drop(runtime);

    let mut reopened = KoeRuntime::open(&dir.0).unwrap();
    let later = NOW + 86_400;
    command_at(
        &mut reopened,
        json!({"type":"select_record","recordId":id}),
        later,
    );
    command_at(
        &mut reopened,
        json!({"type":"navigate","section":"records"}),
        later,
    );
    reopened.poll_timers(1_000, later);
    assert_no_work(&reopened, &id, &chat);
    command_at(
        &mut reopened,
        json!({"type":"navigate","section":"notes"}),
        later,
    );
    reopened.poll_timers(1_000, later);
    assert_no_work(&reopened, &id, &chat);
    let snapshot = reopened.snapshot(later);
    let card = &snapshot["workspaces"]["quickNote"]["cards"][0];
    assert_eq!(card["id"], id);
    let steps = card["nextSteps"].as_array().unwrap();
    assert_eq!(steps.len(), STEPS.keep.len());
    let record = reopened.record(&id).unwrap();
    let items = &reopened.store.state().items;
    assert_eq!(items.len(), 2);
    for ((step, line), &(start, original)) in steps.iter().zip(STEPS.keep).zip(STEPS.excerpts) {
        assert_eq!(step["text"], *line);
        let item = &items[step["id"].as_str().unwrap()];
        assert_eq!(item.review, ReviewState::Proposed);
        assert!(!item.completed && item.due.is_none());
        assert_eq!(item.sources.len(), 1);
        assert_eq!(item.sources[0].record_id, id);
        let source = record
            .aggregate
            .spine
            .get(item.sources[0].segment_id)
            .unwrap();
        assert_eq!(source.text, original);
        assert_eq!(source.start_ms, start * 1000);
    }
}

#[test]
fn empty_or_failed_speech_never_requests_a_summary() {
    for failed in [false, true] {
        let dir = Sandbox::new("voice-note-unavailable");
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        let chat = TcpListener::bind("127.0.0.1:0").unwrap();
        chat.set_nonblocking(true).unwrap();
        local_speech(&mut runtime, &chat);
        let id = capture(&mut runtime, if failed { 300 } else { 0 });
        let op = runtime.active_local_speech_jobs()[0].operation_id;
        let event = if failed {
            json!({"type":"local_asr_failed","operationId":op,"message":"test speech failure"})
        } else {
            json!({"type":"local_asr_finished","operationId":op})
        };
        runtime.dispatch_json(&event.to_string(), NOW + 18);
        finish_remaining_speech(&mut runtime, NOW + 19);
        runtime.poll_timers(1_000, NOW + 19);
        assert_no_work(&runtime, &id, &chat);
        let record = runtime.record(&id).unwrap();
        assert!(record.aggregate.spine.is_empty() && record.aggregate.minutes.is_none());
        assert!(runtime.store.state().items.is_empty());
        assert!(recording_assets::audio_path(&dir.0, &id).unwrap().exists());
    }
}

// The host must also acknowledge any trailing local recognition window.
fn finish_remaining_speech(runtime: &mut KoeRuntime, now: u64) {
    runtime.poll_timers(0, now);
    for job in runtime.active_local_speech_jobs() {
        runtime.drain_local_asr_effects();
        runtime.dispatch_json(
            &json!({"type":"local_asr_finished","operationId":job.operation_id}).to_string(),
            now,
        );
    }
}

#[test]
fn projected_marks_follow_each_tap_through_a_cut_gap_and_untimed_sentence() {
    use koe_client_services::product_store::{VoiceNoteMember, VoiceNoteMembers};
    use koe_engine::product::SourceRef;

    let dir = Sandbox::new("koe-marks");
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let member = |id: &str, start_ms, end_ms| VoiceNoteMember {
        record_id: id.into(),
        start_ms,
        end_ms,
        file_offset_ms: 500,
    };
    let members = VoiceNoteMembers::new(
        "batch".into(),
        113_000,
        vec![
            member("head", 0, 105_000),
            member("tail", 105_000, 110_000),
            member("unknown", 112_000, 113_000),
        ],
        vec![
            105_000, 107_000, 109_000, 109_000, 110_000, 111_000, 112_000, 113_000,
        ],
    );
    runtime
        .store
        .transact_voice_note(&["head", "tail", "unknown"], members, |w| {
            for (id, duration) in [("head", 105_000), ("tail", 5000), ("unknown", 1000)] {
                w.insert_record(id.into(), id.into(), RecordOrigin::Bean, 7, NOW, duration)?;
                let end = if id == "unknown" { 0 } else { duration };
                let segment_id = w.append_transcript(id, id, 0, end, "manual")?;
                if id == "head" {
                    w.add_highlight(SourceRef {
                        record_id: id.into(),
                        segment_id,
                    })?;
                }
                w.import_segment_speaker(
                    &SourceRef {
                        record_id: id.into(),
                        segment_id,
                    },
                    Some(id),
                )?;
            }
            Ok(())
        })
        .unwrap();
    let selected = command_at(
        &mut runtime,
        json!({"type":"select_record","recordId":"head"}),
        NOW,
    );
    let detail = &selected["detail"];
    let lines = &detail["segments"];
    assert!(lines[0].get("marksMs").is_none());
    assert_eq!(lines[1]["speaker"], "tail");
    assert_eq!(
        lines[1]["marksMs"],
        json!([105_000, 107_000, 109_000, 109_000])
    );
    assert_eq!(lines[2]["timed"], false);
    assert!(lines[2].get("marksMs").is_none());
    assert_eq!(
        detail["unalignedMarksMs"],
        json!([110_000, 111_000, 112_000, 113_000])
    );
    assert_eq!(detail["highlights"].as_array().unwrap().len(), 2);
    assert_eq!(detail["highlights"][0]["recordId"], "head");
    assert!(detail["highlights"][0].get("marksMs").is_none());
    let source = &detail["highlights"][1];
    assert_eq!(source["recordId"], "tail");
    assert_eq!(source["segmentId"], "S1");
    assert_eq!(source["marksMs"], lines[1]["marksMs"]);
    for ms in source["marksMs"].as_array().unwrap() {
        let opened = command_at(
            &mut runtime,
            json!({
                "type":"open_voice_source", "recordId":source["recordId"],
                "segmentId":source["segmentId"], "inputVersion":detail["inputVersion"], "markMs":ms
            }),
            NOW,
        );
        assert_eq!(opened["focusSegmentId"], "S2");
        assert_eq!(opened["playback"]["isPlaying"], false);
        assert_eq!(
            opened["playback"]["positionMs"],
            ms.as_u64().unwrap() - 105_000 + 500
        );
        let back = command_at(&mut runtime, json!({"type":"back"}), NOW);
        assert_eq!(back["selectedRecordId"], "head");
    }
}

#[test]
fn projected_marks_preserve_the_single_original_and_legacy_record() {
    use koe_client_services::product_store::{VoiceNoteMember, VoiceNoteMembers};
    let dir = Sandbox::new("koe-legacy-marks");
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime
        .store
        .transact_record("single", |w| {
            w.insert_record(
                "single".into(),
                "原话".into(),
                RecordOrigin::Bean,
                7,
                NOW,
                110_000,
            )?;
            w.append_transcript("single", "原话", 106_000, 110_000, "manual")?;
            w.finish_capture("single", 110_000, &[107_000, 109_000])
        })
        .unwrap();
    assert!(runtime.store.voice_note_for_record("single").is_none());
    let select = json!({"type":"select_record","recordId":"single"});
    let selected = command_at(&mut runtime, select.clone(), NOW);
    let detail = &selected["detail"];
    assert_eq!(detail["segments"][0]["marksMs"], json!([107_000, 109_000]));
    assert!(detail.get("unalignedMarksMs").is_none());
    let opened = command_at(
        &mut runtime,
        json!({
            "type":"open_voice_source","recordId":detail["id"],"segmentId":detail["segments"][0]["id"],
            "inputVersion":detail["inputVersion"],"markMs":detail["segments"][0]["marksMs"][1]
        }),
        NOW,
    );
    assert_eq!(opened["focusSegmentId"], "S1");
    assert_eq!(opened["playback"]["positionMs"], 109_000);

    let note = VoiceNoteMembers::new(
        "one".into(),
        110_000,
        vec![VoiceNoteMember {
            record_id: "single".into(),
            start_ms: 0,
            end_ms: 110_000,
            file_offset_ms: 0,
        }],
        vec![107_000, 107_000, 109_000],
    );
    runtime
        .store
        .transact_voice_note(&["single"], note, |_| Ok(()))
        .unwrap();
    let selected = command_at(&mut runtime, select, NOW);
    assert_eq!(
        selected["detail"]["segments"][0]["marksMs"],
        json!([107_000, 107_000, 109_000])
    );
}
