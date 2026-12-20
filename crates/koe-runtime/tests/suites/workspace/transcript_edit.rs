#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::net::TcpListener;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use koe_engine::product::AnalysisState;
use serde_json::{json, Value};

use super::common::{
    accept_http_stream, catalog_1b0e_rx, connect_bean, create_note, dispatch_ok, dispatch_raw,
    gated_asr_server, poll_until, rx_frame, single_chat_server, slices_rx, start_and_ingest_mic,
    unencrypted_file_head_rx, write_chat_response, write_wav, Sandbox, NOW,
};

const TEST_KEY: &str = "local-transcript-edit-key";

fn sandbox() -> Sandbox {
    Sandbox::new("koe-transcript-edit")
}

fn summary_payload(overview: &str) -> String {
    json!({
        "schemaVersion": 2,
        "title": "配额复盘",
        "overview": overview,
        "topics": [{"text": "灰度比例", "summary": overview, "sources": ["S1"]}],
        "decisions": [{"text": overview, "sources": ["S1"]}],
        "actions": [],
        "questions": [],
        "terms": [],
        "reviewItems": []
    })
    .to_string()
}

#[test]
fn utterance_edits_and_speaker_merges_persist_and_update_retained_minutes() {
    let dir = sandbox();
    let mut runtime = dir.open();

    let created = dispatch_ok(
        &mut runtime,
        json!({
            "type": "create_note",
            "title": "灰度评审",
            "text": "西卡达模块按70%灰度推进。\n周五前完成压测验收。\n确认网关告警阈值。"
        }),
        NOW,
    );
    let id = created["selectedRecordId"].as_str().unwrap().to_owned();
    assert_eq!(created["detail"]["canEditTranscript"], true);
    assert_eq!(created["detail"]["minutesStale"], false);

    // Speaker normalization/clearing/idempotency covered by koe-engine::product_transcript_edit.
    let sp1 = dispatch_ok(
        &mut runtime,
        json!({"type": "set_segment_speaker", "recordId": id, "segmentId": "S1", "speaker": "发言人 1"}),
        NOW,
    );
    assert_eq!(sp1["notice"], "已更新说话人");
    assert_eq!(sp1["detail"]["segments"][0]["speaker"], "发言人 1");

    let initial_minutes = json!({
        "schemaVersion": 2,
        "title": "灰度评审",
        "overview": "发言人 1 提议西卡达模块按70%灰度推进。",
        "topics": [{"text": "灰度节奏", "summary": "发言人 1 提议按70%灰度推进", "sources": ["S1"]}],
        "decisions": [{"text": "发言人 1 决定按70%灰度推进", "speaker": "发言人 1", "sources": ["S1"]}],
        "actions": [{"text": "周五前完成压测验收", "owner": "发言人 2", "due": "周五", "sources": ["S2"]}],
        "questions": [],
        "terms": [],
        "reviewItems": []
    })
    .to_string();
    let (chat_url, chat_handle) = single_chat_server(initial_minutes);
    dispatch_ok(
        &mut runtime,
        json!({"type": "configure_provider", "apiKey": TEST_KEY, "model": "qwen-plus", "chatEndpoint": chat_url}),
        NOW,
    );
    dispatch_ok(&mut runtime, json!({"type": "summarize", "recordId": id}), NOW);
    let summarized = poll_until(&mut runtime, NOW, |rt| {
        matches!(rt.record(&id).unwrap().analysis, AnalysisState::Ready { .. })
    });
    chat_handle.join().unwrap();
    assert_eq!(summarized["detail"]["status"], "已整理");
    assert_eq!(summarized["detail"]["minutesStale"], false);
    assert_eq!(summarized["detail"]["structuredMinutes"]["chapters"][0]["segmentId"], "S1");
    assert_eq!(
        summarized["records"][0]["summaryPreview"],
        "发言人 1 提议西卡达模块按70%灰度推进。"
    );

    // Multi-cycle edit/revert/merge rules covered by koe-engine::product_transcript_edit.
    let edited = dispatch_ok(
        &mut runtime,
        json!({"type": "edit_segment_text", "recordId": id, "segmentId": "S1", "text": "Cicada 模块按 85% 灰度推进。"}),
        NOW + 1,
    );
    assert_eq!(edited["notice"], "已更新原文片段");
    assert_eq!(edited["detail"]["minutesStale"], true);
    assert_eq!(edited["detail"]["structuredMinutes"], Value::Null);
    assert_eq!(edited["records"][0]["summaryPreview"], Value::Null);
    assert_eq!(edited["detail"]["status"], "原文已变更待重算");
    assert_eq!(edited["records"][0]["status"], "原文已变更待重算");

    let renamed = dispatch_ok(
        &mut runtime,
        json!({"type": "rename_speaker", "recordId": id, "fromSpeaker": "发言人 1", "toSpeaker": "张工"}),
        NOW + 2,
    );
    assert_eq!(renamed["notice"], "已将 1 段说话人更新为 张工");
    drop(runtime);

    let mut reopened = dir.open();
    let persisted = dispatch_ok(&mut reopened, json!({"type": "select_record", "recordId": id}), NOW + 3);
    assert_eq!(persisted["detail"]["segments"][0]["text"], "Cicada 模块按 85% 灰度推进。");
    assert_eq!(persisted["detail"]["segments"][0]["originalText"], "西卡达模块按70%灰度推进。");
    assert_eq!(persisted["detail"]["segments"][0]["isEdited"], true);
    assert_eq!(
        persisted["detail"]["speakers"],
        json!([{"name": "张工", "segmentCount": 1, "firstSegmentId": "S1"}])
    );
    assert_eq!(persisted["detail"]["minutesStale"], true);
    assert_eq!(persisted["detail"]["status"], "原文已变更待重算");
    assert_eq!(persisted["detail"]["canEditTranscript"], true);
}

#[test]
fn custody_guards_reject_edits_across_trash_archive_mic_ble_and_cloud_transcription() {
    let dir = sandbox();
    let mut runtime = dir.open();

    let rec_id = create_note(&mut runtime, "受保护记录", "初始句子内容。", NOW);
    assert_eq!(runtime.snapshot(NOW)["detail"]["canEditTranscript"], true);

    // Exhaustive archived/trashed command rejections covered by koe-engine::product_transcript_edit.
    let archived = dispatch_ok(
        &mut runtime,
        json!({"type": "set_record_archived", "recordId": rec_id, "archived": true}),
        NOW,
    );
    assert_eq!(archived["detail"]["canEditTranscript"], false);
    let rej_arch = dispatch_raw(
        &mut runtime,
        json!({"type": "edit_segment_text", "recordId": rec_id, "segmentId": "S1", "text": "禁止修改"}),
        NOW,
    );
    assert!(rej_arch["error"].as_str().unwrap().contains("归档保护"));
    dispatch_ok(
        &mut runtime,
        json!({"type": "set_record_archived", "recordId": rec_id, "archived": false}),
        NOW,
    );
    dispatch_ok(&mut runtime, json!({"type": "trash_record", "recordId": rec_id}), NOW);
    let rej_trash = dispatch_raw(
        &mut runtime,
        json!({"type": "edit_segment_text", "recordId": rec_id, "segmentId": "S1", "text": "回收站禁止修改"}),
        NOW,
    );
    assert!(rej_trash["error"].as_str().unwrap().contains("回收站"));
    dispatch_ok(&mut runtime, json!({"type": "restore_record", "recordId": rec_id}), NOW);
    assert_eq!(
        dispatch_ok(&mut runtime, json!({"type": "select_record", "recordId": rec_id}), NOW)["detail"]["canEditTranscript"],
        true
    );

    let quitting = dispatch_ok(&mut runtime, json!({"type": "request_quit"}), NOW);
    assert_eq!(quitting["detail"]["canEditTranscript"], false);
    assert!(dispatch_raw(
        &mut runtime,
        json!({"type": "edit_segment_text", "recordId": rec_id, "segmentId": "S1", "text": "退出中"}),
        NOW
    )["error"].is_string());
    assert_eq!(
        dispatch_ok(&mut runtime, json!({"type": "cancel_quit"}), NOW)["detail"]["canEditTranscript"],
        true
    );

    let (mic_id, mic_session) = start_and_ingest_mic(&mut runtime, false, 12, NOW);
    assert_eq!(
        dispatch_raw(
            &mut runtime,
            json!({"type": "edit_segment_text", "recordId": mic_id, "segmentId": "S1", "text": "录音中禁止修改"}),
            NOW
        )["error"],
        "录音仍在进行或等待保存，完成后才能编辑原文"
    );
    dispatch_ok(&mut runtime, json!({"type": "stop_microphone"}), NOW);
    dispatch_ok(
        &mut runtime,
        json!({"type": "microphone_stopped", "recordId": mic_id, "sessionId": mic_session, "lane": "microphone", "sequence": 1}),
        NOW,
    );

    connect_bean(&mut runtime, "ble-edit-guard", NOW);
    dispatch_ok(&mut runtime, json!({"type": "device_start"}), NOW);
    runtime.drain_outbound_ble_frames();
    let fid = NOW as u32;
    runtime.ingest_ble_chunk(&unencrypted_file_head_rx(fid, 0xFFFF_FFFF), NOW);
    runtime.ingest_ble_chunk(&slices_rx(0..1), NOW);
    let live_id = runtime.snapshot(NOW)["device"]["liveRecordId"].as_str().unwrap().to_owned();
    assert_eq!(
        dispatch_ok(&mut runtime, json!({"type": "select_record", "recordId": live_id}), NOW)["detail"]["canEditTranscript"],
        false
    );
    assert_eq!(
        dispatch_raw(
            &mut runtime,
            json!({"type": "edit_segment_text", "recordId": live_id, "segmentId": "S1", "text": "同步中"}),
            NOW
        )["error"],
        "这条录音正在同步或保存中，请等待完成后再编辑原文"
    );

    runtime.ingest_ble_chunk(&rx_frame(0x18, 0x82, &[0]), NOW + 1);
    runtime.poll_timers(2_000, NOW + 3);
    runtime.ingest_ble_chunk(&catalog_1b0e_rx(fid, 2_000, fid + 2), NOW + 3);
    let pulling = dispatch_ok(&mut runtime, json!({"type": "device_download", "fileId": fid}), NOW + 3);
    assert_eq!(pulling["device"]["transferPhase"], "pulling_offline");
    assert_eq!(
        dispatch_ok(&mut runtime, json!({"type": "select_record", "recordId": live_id}), NOW + 3)["detail"]["canEditTranscript"],
        false
    );
    assert_eq!(
        dispatch_raw(
            &mut runtime,
            json!({"type": "edit_segment_text", "recordId": live_id, "segmentId": "S1", "text": "拉取中"}),
            NOW + 3
        )["error"],
        "这条录音正在同步或保存中，请等待完成后再编辑原文"
    );
    dispatch_ok(&mut runtime, json!({"type": "device_disconnect"}), NOW + 3);
    dispatch_ok(&mut runtime, json!({"type": "trash_record", "recordId": mic_id}), NOW + 3);
    dispatch_ok(&mut runtime, json!({"type": "trash_record", "recordId": live_id}), NOW + 3);

    let wav_path = dir.0.join("cloud-transcribe.wav");
    write_wav(&wav_path, 7);
    let cloud_id = dispatch_ok(&mut runtime, json!({"type": "import_file", "path": wav_path}), NOW + 4)
        ["selectedRecordId"]
        .as_str()
        .unwrap()
        .to_owned();

    let (asr_url, wait_audio, release_finals, asr_handle) =
        gated_asr_server(TEST_KEY, "云端转写首句。");
    let (chat_url, chat_handle) = single_chat_server(summary_payload("云端转写首句。"));
    dispatch_ok(
        &mut runtime,
        json!({"type": "configure_provider", "apiKey": TEST_KEY, "model": "qwen-plus", "asrEndpoint": asr_url, "chatEndpoint": chat_url}),
        NOW + 4,
    );
    dispatch_ok(&mut runtime, json!({"type": "configure_speech", "engine": "cloud"}), NOW + 4);
    let transcribing = dispatch_ok(&mut runtime, json!({"type": "transcribe", "recordId": cloud_id}), NOW + 4);
    assert_eq!(transcribing["detail"]["status"], "转写中");
    assert_eq!(transcribing["detail"]["canEditTranscript"], false);
    wait_audio.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(dispatch_raw(
        &mut runtime,
        json!({"type": "edit_segment_text", "recordId": cloud_id, "segmentId": "S1", "text": "转写中禁止修改"}),
        NOW + 4
    )["error"].is_string());
    dispatch_ok(&mut runtime, json!({"type": "clear_error"}), NOW + 4);

    release_finals.send(()).unwrap();
    let finished = poll_until(&mut runtime, NOW + 5, |rt| {
        matches!(rt.record(&cloud_id).unwrap().analysis, AnalysisState::Ready { .. })
    });
    asr_handle.join().unwrap();
    chat_handle.join().unwrap();
    assert_eq!(finished["detail"]["canEditTranscript"], true);
}

#[test]
fn inflight_summary_race_allows_edits_drops_stale_minutes_and_resummarizes_cleanly() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let chat_url = format!("http://{}/chat/completions", listener.local_addr().unwrap());

    let (req1_seen, wait_req1) = mpsc::channel();
    let (release_req1, hold_req1) = mpsc::channel::<String>();
    let (req2_seen, wait_req2) = mpsc::channel();
    let (release_req2, hold_req2) = mpsc::channel::<String>();
    let (req3_seen, wait_req3) = mpsc::channel();
    let (release_req3, hold_req3) = mpsc::channel::<String>();

    let server = thread::spawn(move || {
        let s1 = accept_http_stream(&listener).expect("req1");
        req1_seen.send(()).unwrap();
        write_chat_response(s1, &hold_req1.recv_timeout(Duration::from_secs(10)).unwrap());

        let s2 = accept_http_stream(&listener).expect("req2");
        req2_seen.send(()).unwrap();
        let s3 = accept_http_stream(&listener).expect("req3");
        req3_seen.send(()).unwrap();

        write_chat_response(s2, &hold_req2.recv_timeout(Duration::from_secs(10)).unwrap());
        write_chat_response(s3, &hold_req3.recv_timeout(Duration::from_secs(10)).unwrap());
    });

    let dir = sandbox();
    let mut runtime = dir.open();
    let id = create_note(&mut runtime, "配额复盘", "灰度比例定在 80% 推进。\n周五补齐监控。", NOW);
    dispatch_ok(
        &mut runtime,
        json!({"type": "configure_provider", "apiKey": TEST_KEY, "model": "qwen-plus", "chatEndpoint": chat_url}),
        NOW,
    );

    let started1 = dispatch_ok(&mut runtime, json!({"type": "summarize", "recordId": id}), NOW);
    assert_eq!(started1["detail"]["status"], "整理中");
    assert_eq!(started1["detail"]["canEditTranscript"], true);
    wait_req1.recv_timeout(Duration::from_secs(5)).unwrap();

    let edited1 = dispatch_ok(
        &mut runtime,
        json!({"type": "edit_segment_text", "recordId": id, "segmentId": "S1", "text": "灰度比例定在 82% 推进。"}),
        NOW + 1,
    );
    assert_eq!(edited1["detail"]["canEditTranscript"], true);
    assert_eq!(edited1["detail"]["status"], "已有文字");

    release_req1.send(summary_payload("灰度比例定在 80% 推进。")).unwrap();
    thread::sleep(Duration::from_millis(30));
    runtime.poll_timers(30, NOW + 2);
    let after_stale1 = runtime.snapshot(NOW + 2);
    assert!(after_stale1["error"].is_null());
    assert_eq!(after_stale1["detail"]["status"], "已有文字");
    assert!(after_stale1["detail"]["summary"].as_array().unwrap().is_empty());
    assert!(!matches!(runtime.record(&id).unwrap().analysis, AnalysisState::Failed { .. }));

    dispatch_ok(&mut runtime, json!({"type": "summarize", "recordId": id}), NOW + 3);
    wait_req2.recv_timeout(Duration::from_secs(5)).unwrap();

    dispatch_ok(
        &mut runtime,
        json!({"type": "edit_segment_text", "recordId": id, "segmentId": "S1", "text": "灰度比例定在 85% 推进。"}),
        NOW + 4,
    );
    let restarted = dispatch_ok(&mut runtime, json!({"type": "summarize", "recordId": id}), NOW + 4);
    assert_eq!(restarted["detail"]["status"], "整理中");
    assert_eq!(restarted["detail"]["canEditTranscript"], true);
    wait_req3.recv_timeout(Duration::from_secs(5)).unwrap();

    release_req2.send(summary_payload("灰度比例定在 82% 推进。")).unwrap();
    thread::sleep(Duration::from_millis(30));
    runtime.poll_timers(30, NOW + 5);
    assert_eq!(runtime.snapshot(NOW + 5)["detail"]["status"], "整理中");

    release_req3.send(summary_payload("灰度比例定在 85% 推进。")).unwrap();
    let refreshed = poll_until(&mut runtime, NOW + 6, |rt| {
        matches!(rt.record(&id).unwrap().analysis, AnalysisState::Ready { .. })
    });
    server.join().unwrap();
    assert_eq!(refreshed["detail"]["status"], "已整理");
    assert_eq!(refreshed["detail"]["minutesStale"], false);
    assert_eq!(refreshed["detail"]["summary"][0]["text"], "灰度比例定在 85% 推进。");
}

// Note: markdown_export_includes_speaker_prefixes_and_stale_minutes_banner removed;
// covered by koe-engine::product_mode_workspaces::markdown_export_prioritizes_raw_transcript_and_respects_analysis_and_source_flags
// and workspace::mode_workspaces::export_workspace_markdown_supports_record_and_all_day.

#[test]
fn busy_summary_lane_preserves_record_state_while_ask_runs_independently() {
    // Stale-summary reclaim before trash is covered by
    // record_trash::late_cloud_summary_and_stale_ask_completions_on_trashed_or_purged_records_converge_quit_to_ready.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let chat_url = format!("http://{}/chat/completions", listener.local_addr().unwrap());

    let (req_ask_seen, wait_ask) = mpsc::channel();
    let (release_ask, hold_ask) = mpsc::channel::<String>();
    let (req_sum_seen, wait_sum) = mpsc::channel();
    let (release_sum, hold_sum) = mpsc::channel::<String>();

    let server = thread::spawn(move || {
        let s_ask = accept_http_stream(&listener).expect("ask");
        req_ask_seen.send(()).unwrap();
        let s_sum = accept_http_stream(&listener).expect("sum");
        req_sum_seen.send(()).unwrap();
        write_chat_response(s_sum, &hold_sum.recv_timeout(Duration::from_secs(10)).unwrap());
        write_chat_response(s_ask, &hold_ask.recv_timeout(Duration::from_secs(10)).unwrap());
    });

    let dir = sandbox();
    let mut runtime = dir.open();
    let rec2 = create_note(&mut runtime, "网关预案", "负责主备切换演练。", NOW);
    let rec3 = create_note(&mut runtime, "容量规划", "核对峰值并发预算。", NOW);
    dispatch_ok(
        &mut runtime,
        json!({"type": "set_segment_speaker", "recordId": rec2, "segmentId": "S1", "speaker": "林架构师"}),
        NOW,
    );
    dispatch_ok(
        &mut runtime,
        json!({"type": "configure_provider", "apiKey": TEST_KEY, "model": "qwen-plus", "chatEndpoint": chat_url}),
        NOW,
    );

    dispatch_ok(&mut runtime, json!({"type": "select_record", "recordId": rec2}), NOW + 2);
    dispatch_ok(
        &mut runtime,
        json!({"type": "ask", "question": "林架构师负责什么？", "scope": "record", "recordId": rec2}),
        NOW + 2,
    );
    wait_ask.recv_timeout(Duration::from_secs(5)).unwrap();

    dispatch_ok(&mut runtime, json!({"type": "summarize", "recordId": rec3}), NOW + 2);
    wait_sum.recv_timeout(Duration::from_secs(5)).unwrap();

    let busy = dispatch_raw(&mut runtime, json!({"type": "summarize", "recordId": rec2}), NOW + 2);
    assert_eq!(busy["error"], "已有云端任务正在处理，请稍后重试");
    runtime.poll_timers(20, NOW + 2);
    assert!(!matches!(runtime.record(&rec2).unwrap().analysis, AnalysisState::Failed { .. }));
    assert_eq!(
        dispatch_ok(&mut runtime, json!({"type": "select_record", "recordId": rec2}), NOW + 2)["detail"]["status"],
        "已有文字"
    );

    release_sum.send(r#"{"schemaVersion":2,"title":"容量规划","overview":"核对峰值并发预算。","topics":[],"decisions":[],"actions":[],"questions":[],"terms":[],"reviewItems":[]}"#.into()).unwrap();
    release_ask.send("林架构师负责主备切换演练 [S1]。".into()).unwrap();
    let answered = poll_until(&mut runtime, NOW + 3, |rt| {
        rt.snapshot(NOW + 3)["ask"]["phase"] == "ready"
            && matches!(rt.record(&rec3).unwrap().analysis, AnalysisState::Ready { .. })
    });
    server.join().unwrap();
    assert!(answered["error"].is_null());
    assert!(!matches!(runtime.record(&rec2).unwrap().analysis, AnalysisState::Failed { .. }));
}

#[test]
fn persisted_workspace_messy_speakers_normalize_on_reopen_without_bumping_edit_revision() {
    let dir = sandbox();
    let messy_speaker = format!("  发言人\u{0007}_{}：: ", "甲".repeat(45));
    let record_id = {
        let mut runtime = dir.open();
        create_note(&mut runtime, "历史记录", "历史遗留分段文本。", NOW)
    };

    let mut persisted: Value = {
        let store = koe_client_services::product_store::ProductStore::open(&dir.0).unwrap();
        serde_json::from_str(&store.export_json().unwrap()).unwrap()
    };
    let rec_json = persisted["records"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|r| r["id"].as_str() == Some(record_id.as_str()))
        .unwrap();
    rec_json["segments"][0]["speaker"] = json!(messy_speaker);
    for name in [
        "workspace.db",
        "workspace.db-wal",
        "workspace.db-shm",
        "product-workspace.json.bak",
    ] {
        let _ = fs::remove_file(dir.0.join(name));
    }
    fs::write(dir.0.join("product-workspace.json"), persisted.to_string()).unwrap();

    let runtime = dir.open();
    let record = runtime.record(&record_id).unwrap();
    assert_eq!(record.content_revision, 1);
    let seg = record.aggregate.spine.first().unwrap();
    let spk = seg.speaker.as_deref().unwrap();
    assert_eq!(spk.chars().count(), 40);
    assert!(!spk.chars().any(char::is_control));
    assert!(!spk.ends_with([':', '：']));
    assert!(!seg.is_edited());
}
