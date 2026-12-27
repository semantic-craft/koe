use super::common;
use crate::{KoeRuntime, McpToolCallState, MicrophonePcmChunk, PcmIngestStatus, MAX_COMMAND_JSON_BYTES};
use koe_engine::product::{
    AnalysisStage, CaptureLaneRecord, RecordOrigin, SearchScope, DEFAULT_ASR_MODEL,
    DEFAULT_DASHSCOPE_WS_URL, DEFAULT_DEEPSEEK_ASR_URL, DEFAULT_DEEPSEEK_CHAT_URL,
    DEFAULT_DEEPSEEK_TEXT_MODEL, QWEN_FILETRANS_ASR_MODEL,
};
use serde_json::{json, Value};
use std::path::PathBuf;

struct Sandbox(PathBuf);
impl Sandbox {
    fn new() -> Self {
        let dir = common::Sandbox::new("koe-projection-contract");
        let path = dir.0.clone();
        std::mem::forget(dir);
        Self(path)
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn dispatch(runtime: &mut KoeRuntime, cmd: Value) -> Value {
    serde_json::from_str(&runtime.dispatch_json(&cmd.to_string(), common::NOW)).unwrap()
}

fn find_row<'a>(snapshot: &'a Value, id: &str) -> &'a Value {
    snapshot["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"].as_str() == Some(id))
        .unwrap()
}

#[test]
fn record_can_trash_and_is_transcribing_reflect_domain_state_and_trash_guard() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();

    let created = dispatch(
        &mut runtime,
        json!({"type": "create_note", "title": "Idle Note", "text": "Domain text"}),
    );
    let note_id = created["selectedRecordId"].as_str().unwrap().to_string();
    assert_eq!(find_row(&created, &note_id)["canTrash"], json!(true));
    assert_eq!(find_row(&created, &note_id)["isTranscribing"], json!(false));
    assert_eq!(created["detail"]["canTrash"], json!(true));

    let archived = dispatch(
        &mut runtime,
        json!({"type": "set_record_archived", "recordId": note_id, "archived": true}),
    );
    assert_eq!(find_row(&archived, &note_id)["canTrash"], json!(false));
    assert_eq!(archived["detail"]["canTrash"], json!(false));

    let unarchived = dispatch(
        &mut runtime,
        json!({"type": "set_record_archived", "recordId": note_id, "archived": false}),
    );
    assert_eq!(find_row(&unarchived, &note_id)["canTrash"], json!(true));
    assert_eq!(unarchived["detail"]["canTrash"], json!(true));

    runtime
        .commit(|w| {
            w.insert_record(
                "rec-empty".into(),
                "Awaiting ASR".into(),
                RecordOrigin::Microphone,
                0,
                1_800_000_001,
                5_000,
            )?;
            w.insert_record(
                "rec-interrupted-lane".into(),
                "Partial Lane".into(),
                RecordOrigin::Microphone,
                0,
                1_800_000_002,
                5_000,
            )?;
            w.set_capture_lanes(
                "rec-interrupted-lane",
                vec![CaptureLaneRecord {
                    lane: "microphone".into(),
                    asset_id: None,
                    sample_rate: None,
                    duration_ms: 0,
                    interruption: Some("设备断开".into()),
                    timeline: Vec::new(),
                }],
            )?;
            w.insert_record(
                "rec-transcribing".into(),
                "Transcribing".into(),
                RecordOrigin::Microphone,
                0,
                1_800_000_003,
                5_000,
            )?;
            w.begin_analysis("rec-transcribing", AnalysisStage::Transcribing)?;
            w.insert_record(
                "rec-summarizing".into(),
                "Summarizing".into(),
                RecordOrigin::Note,
                0,
                1_800_000_004,
                0,
            )?;
            w.append_transcript("rec-summarizing", "Need summary", 0, 0, "fixture")?;
            w.begin_analysis("rec-summarizing", AnalysisStage::Summarizing)?;
            w.insert_record(
                "rec-failed".into(),
                "Failed".into(),
                RecordOrigin::Microphone,
                0,
                1_800_000_005,
                5_000,
            )?;
            let failed_key = w.begin_analysis("rec-failed", AnalysisStage::Transcribing)?;
            w.fail_analysis(&failed_key, "provider timeout")?;
            w.insert_record(
                "rec-interrupted".into(),
                "Interrupted".into(),
                RecordOrigin::Microphone,
                0,
                1_800_000_006,
                5_000,
            )?;
            w.begin_analysis("rec-interrupted", AnalysisStage::Transcribing)?;
            w.interrupt_pending();
            w.insert_record(
                "rec-no-speech".into(),
                "No Speech".into(),
                RecordOrigin::Bean,
                0,
                1_800_000_007,
                5_000,
            )?;
            let no_speech_key = w.begin_analysis("rec-no-speech", AnalysisStage::Transcribing)?;
            w.finish_transcription_no_speech(&no_speech_key)?;
            w.begin_analysis("rec-transcribing", AnalysisStage::Transcribing)?;
            w.begin_analysis("rec-summarizing", AnalysisStage::Summarizing)?;
            Ok(())
        })
        .unwrap();

    let snap = runtime.snapshot(1_800_000_010);
    assert_eq!(find_row(&snap, "rec-empty")["isTranscribing"], json!(true));
    assert_eq!(find_row(&snap, "rec-empty")["canTrash"], json!(true));

    assert_eq!(
        find_row(&snap, "rec-interrupted-lane")["isTranscribing"],
        json!(false)
    );
    assert_eq!(
        find_row(&snap, "rec-interrupted-lane")["canTrash"],
        json!(true)
    );

    assert_eq!(
        find_row(&snap, "rec-transcribing")["isTranscribing"],
        json!(true)
    );
    assert_eq!(find_row(&snap, "rec-transcribing")["canTrash"], json!(false));

    assert_eq!(
        find_row(&snap, "rec-summarizing")["isTranscribing"],
        json!(false)
    );
    assert_eq!(find_row(&snap, "rec-summarizing")["canTrash"], json!(false));

    assert_eq!(find_row(&snap, "rec-failed")["isTranscribing"], json!(false));
    assert_eq!(find_row(&snap, "rec-failed")["canTrash"], json!(true));

    assert_eq!(
        find_row(&snap, "rec-interrupted")["isTranscribing"],
        json!(false)
    );
    assert_eq!(find_row(&snap, "rec-interrupted")["canTrash"], json!(true));

    assert_eq!(
        find_row(&snap, "rec-no-speech")["isTranscribing"],
        json!(false)
    );
    assert_eq!(find_row(&snap, "rec-no-speech")["canTrash"], json!(true));
    assert_eq!(find_row(&snap, "rec-no-speech")["status"], json!("无语音"));

    let summarizing_detail = dispatch(
        &mut runtime,
        json!({"type": "select_record", "recordId": "rec-summarizing"}),
    );
    assert_eq!(summarizing_detail["detail"]["canTrash"], json!(false));

    runtime
        .commit(|w| {
            let ask_req = w.begin_ask(
                SearchScope::Record(note_id.clone()),
                "Domain text",
                1_800_000_011,
            )?;
            assert!(ask_req.is_some());
            Ok(())
        })
        .unwrap();
    let during_ask = dispatch(
        &mut runtime,
        json!({"type": "select_record", "recordId": note_id}),
    );
    assert_eq!(find_row(&during_ask, &note_id)["canTrash"], json!(false));
    assert_eq!(during_ask["detail"]["canTrash"], json!(false));

    let capturing = dispatch(
        &mut runtime,
        json!({"type": "start_capture_mode", "mode": "quick_note", "stayOnPage": true}),
    );
    let active_rec_id = capturing["microphone"]["recordId"]
        .as_str()
        .unwrap()
        .to_string();
    let active_ses_id = capturing["microphone"]["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    dispatch(
        &mut runtime,
        json!({
            "type": "microphone_prepared",
            "recordId": active_rec_id,
            "sessionId": active_ses_id,
            "epoch": 0,
            "clockNs": 1_000_000_000u64
        }),
    );
    dispatch(
        &mut runtime,
        json!({
            "type": "microphone_started",
            "recordId": active_rec_id,
            "sessionId": active_ses_id,
            "lane": "microphone",
            "sampleRate": 16000
        }),
    );
    let receipt = runtime.ingest_microphone_pcm(MicrophonePcmChunk {
        record_id: &active_rec_id,
        session_id: &active_ses_id,
        lane: "microphone",
        sequence: 0,
        samples: &[120i16; 320],
        timing: Some((0, 1_000_000_000)),
        last_projected_now_sec: 0,
        now: 1_800_000_012,
    });
    assert_eq!(receipt.status, PcmIngestStatus::Accepted);
    let active_selected = dispatch(
        &mut runtime,
        json!({"type": "select_record", "recordId": active_rec_id}),
    );
    assert_eq!(
        find_row(&active_selected, &active_rec_id)["canTrash"],
        json!(false)
    );
    assert_eq!(active_selected["detail"]["canTrash"], json!(false));
    let rejected_trash = dispatch(
        &mut runtime,
        json!({"type": "trash_record", "recordId": active_rec_id}),
    );
    assert!(rejected_trash["error"].is_string());
}

#[test]
fn review_counts_project_proposed_tasks_memories_actions_and_active_memories() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();

    let created = dispatch(
        &mut runtime,
        json!({"type": "create_note", "title": "Counts", "text": "Line one\nLine two"}),
    );
    let record_id = created["selectedRecordId"].as_str().unwrap().to_string();
    let segments = created["detail"]["segments"].as_array().unwrap();
    let seg1 = segments[0]["id"].as_str().unwrap().to_string();
    let seg2 = segments[1]["id"].as_str().unwrap().to_string();

    dispatch(
        &mut runtime,
        json!({"type": "create_task", "recordId": record_id, "segmentId": seg1}),
    );
    dispatch(
        &mut runtime,
        json!({"type": "create_task", "recordId": record_id, "segmentId": seg2}),
    );
    dispatch(
        &mut runtime,
        json!({"type": "save_memory", "recordId": record_id, "segmentId": seg1}),
    );
    let snap = dispatch(
        &mut runtime,
        json!({"type": "save_memory", "recordId": record_id, "segmentId": seg2}),
    );
    let task_ids: Vec<String> = snap["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap().to_string())
        .collect();
    let mem_ids: Vec<String> = snap["memories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_string())
        .collect();
    for id in task_ids.iter().chain(mem_ids.iter()) {
        dispatch(
            &mut runtime,
            json!({"type": "review_item", "itemId": id, "decision": "reset"}),
        );
    }
    let proposed = runtime.snapshot(1_800_000_000);
    assert_eq!(
        proposed["reviewCounts"],
        json!({
            "proposedTaskCount": 2,
            "proposedMemoryCount": 2,
            "proposedActionCount": 4,
            "activeMemoryCount": 2,
        })
    );

    dispatch(
        &mut runtime,
        json!({"type": "review_item", "itemId": task_ids[0], "decision": "accept"}),
    );
    dispatch(
        &mut runtime,
        json!({"type": "review_item", "itemId": mem_ids[0], "decision": "accept"}),
    );
    let reviewed = dispatch(
        &mut runtime,
        json!({"type": "review_item", "itemId": mem_ids[1], "decision": "dismiss"}),
    );
    assert_eq!(
        reviewed["reviewCounts"],
        json!({
            "proposedTaskCount": 1,
            "proposedMemoryCount": 0,
            "proposedActionCount": 1,
            "activeMemoryCount": 1,
        })
    );
}

#[test]
fn provider_snapshot_projects_authoritative_catalog_and_resolved_default_endpoints() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();

    let initial = runtime.snapshot(1_800_000_000);
    let provider = &initial["provider"];
    assert_eq!(provider["defaultAsrEndpoint"], json!(DEFAULT_DASHSCOPE_WS_URL));
    assert_eq!(
        provider["defaultChatEndpoint"],
        json!(DEFAULT_DEEPSEEK_CHAT_URL)
    );

    let catalog = &provider["catalog"];
    assert_eq!(catalog["qwenAsrModels"].as_array().unwrap().len(), 4);
    assert_eq!(catalog["deepseekLlmModels"].as_array().unwrap().len(), 2);
    assert_eq!(catalog["defaultQwenHost"], json!("dashscope.aliyuncs.com"));
    assert_eq!(
        catalog["qwenWorkspaceHostSuffix"],
        json!(".cn-beijing.maas.aliyuncs.com")
    );
    assert_eq!(
        catalog["defaultDeepseekAsrEndpoint"],
        json!(DEFAULT_DEEPSEEK_ASR_URL)
    );
    assert_eq!(
        catalog["defaultDeepseekChatEndpoint"],
        json!(DEFAULT_DEEPSEEK_CHAT_URL)
    );
    assert_eq!(catalog["defaultQwenAsrModel"], json!(DEFAULT_ASR_MODEL));
    assert_eq!(
        catalog["defaultDeepseekLlmModel"],
        json!(DEFAULT_DEEPSEEK_TEXT_MODEL)
    );

    let configured_qwen = dispatch(
        &mut runtime,
        json!({
            "type": "configure_provider",
            "asrProvider": "qwen",
            "asrModel": QWEN_FILETRANS_ASR_MODEL,
            "llmProvider": "deepseek",
            "model": DEFAULT_DEEPSEEK_TEXT_MODEL,
            "qwenWorkspaceId": "ws-bj-42",
            "asrEndpoint": "",
            "chatEndpoint": ""
        }),
    );
    let expected_ws_ep =
        "https://ws-bj-42.cn-beijing.maas.aliyuncs.com/api/v1/services/audio/asr/transcription";
    assert_eq!(
        configured_qwen["provider"]["asrEndpoint"],
        json!(expected_ws_ep)
    );
    assert_eq!(
        configured_qwen["provider"]["defaultAsrEndpoint"],
        json!(expected_ws_ep)
    );
    assert_eq!(
        configured_qwen["provider"]["defaultChatEndpoint"],
        json!(DEFAULT_DEEPSEEK_CHAT_URL)
    );

    let configured_ds_custom = dispatch(
        &mut runtime,
        json!({
            "type": "configure_provider",
            "asrProvider": "deepseek",
            "asrModel": "",
            "llmProvider": "deepseek",
            "model": "deepseek-v4-pro",
            "asrEndpoint": "https://proxy.example.com/v1/tools/asr",
            "chatEndpoint": "https://proxy.example.com/chat/completions"
        }),
    );
    assert_eq!(
        configured_ds_custom["provider"]["asrEndpoint"],
        json!("https://proxy.example.com/v1/tools/asr")
    );
    assert_eq!(
        configured_ds_custom["provider"]["defaultAsrEndpoint"],
        json!(DEFAULT_DEEPSEEK_ASR_URL)
    );
    assert_eq!(
        configured_ds_custom["provider"]["chatEndpoint"],
        json!("https://proxy.example.com/chat/completions")
    );
    assert_eq!(
        configured_ds_custom["provider"]["defaultChatEndpoint"],
        json!(DEFAULT_DEEPSEEK_CHAT_URL)
    );
}

#[test]
fn record_can_trash_flips_false_while_quitting_and_recovers_on_cancel_quit() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();

    let created = dispatch(
        &mut runtime,
        json!({"type": "create_note", "title": "Quit Guard", "text": "Protected while quitting"}),
    );
    let note_id = created["selectedRecordId"].as_str().unwrap().to_string();
    assert_eq!(find_row(&created, &note_id)["canTrash"], json!(true));
    assert_eq!(created["detail"]["canTrash"], json!(true));

    let quitting = dispatch(&mut runtime, json!({"type": "request_quit"}));
    assert_eq!(find_row(&quitting, &note_id)["canTrash"], json!(false));
    assert_eq!(quitting["detail"]["canTrash"], json!(false));

    let rejected = dispatch(
        &mut runtime,
        json!({"type": "trash_record", "recordId": note_id}),
    );
    assert!(rejected["error"].is_string());

    let resumed = dispatch(&mut runtime, json!({"type": "cancel_quit"}));
    assert_eq!(find_row(&resumed, &note_id)["canTrash"], json!(true));
    assert_eq!(resumed["detail"]["canTrash"], json!(true));
}

#[test]
fn dispatch_json_rejects_payload_exceeding_max_command_json_bytes() {
    assert_eq!(MAX_COMMAND_JSON_BYTES, 2 * 1024 * 1024);
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let oversized = " ".repeat(MAX_COMMAND_JSON_BYTES + 1);
    let snap: Value =
        serde_json::from_str(&runtime.dispatch_json(&oversized, 1_800_000_000)).unwrap();
    assert_eq!(snap["error"], json!("操作内容过大"));
}

#[test]
fn device_snapshot_explicit_disconnect_count_tracks_explicit_disconnects_and_ignores_link_drops() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();

    let initial = runtime.snapshot(1_800_000_000);
    assert_eq!(initial["device"]["phase"], json!("disconnected"));
    assert_eq!(initial["device"]["explicitDisconnectCount"], json!(0));

    dispatch(
        &mut runtime,
        json!({"type": "device_event", "event": "scanning", "connectionId": "conn-1"}),
    );
    dispatch(
        &mut runtime,
        json!({"type": "device_event", "event": "connecting", "connectionId": "conn-1", "deviceName": "Soundcore Work"}),
    );
    let dropped = dispatch(
        &mut runtime,
        json!({"type": "device_event", "event": "disconnected", "connectionId": "conn-1"}),
    );
    assert_eq!(dropped["device"]["phase"], json!("disconnected"));
    assert_eq!(dropped["device"]["explicitDisconnectCount"], json!(0));

    let mcp_disconnect = match runtime
        .call_mcp_tool_step(
            "device_control",
            &json!({"action": "disconnect"}),
            1_800_000_001,
        )
        .unwrap()
    {
        McpToolCallState::Completed(Ok(value)) => value,
        other => panic!("unexpected MCP device_control result: {other:?}"),
    };
    assert_eq!(mcp_disconnect["device"]["phase"], json!("disconnected"));
    assert_eq!(
        mcp_disconnect["device"]["explicitDisconnectCount"],
        json!(1)
    );
    assert_eq!(
        runtime.snapshot(1_800_000_001)["device"]["explicitDisconnectCount"],
        json!(1)
    );

    let direct_disconnect = dispatch(&mut runtime, json!({"type": "device_disconnect"}));
    assert_eq!(
        direct_disconnect["device"]["explicitDisconnectCount"],
        json!(2)
    );

    let released = dispatch(&mut runtime, json!({"type": "device_release"}));
    assert_eq!(released["device"]["autoConnect"], json!(false));
    assert_eq!(released["device"]["explicitDisconnectCount"], json!(3));

    dispatch(&mut runtime, json!({"type": "request_quit"}));
    let rejected = dispatch(&mut runtime, json!({"type": "device_disconnect"}));
    assert!(rejected["error"].is_string());
    assert_eq!(rejected["device"]["explicitDisconnectCount"], json!(3));

    dispatch(&mut runtime, json!({"type": "cancel_quit"}));
    dispatch(
        &mut runtime,
        json!({"type": "device_event", "event": "scanning", "connectionId": "conn-2"}),
    );
    let dropped_again = dispatch(
        &mut runtime,
        json!({"type": "device_event", "event": "disconnected", "connectionId": "conn-2"}),
    );
    assert_eq!(dropped_again["device"]["explicitDisconnectCount"], json!(3));
}

#[test]
fn snapshot_with_many_summarized_notes_and_meetings_avoids_lru_thrashing() {
    use koe_engine::minutes::parse_meeting_minutes_json;
    use koe_engine::product::RecordMode;

    let dir = Sandbox::new();
    {
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        runtime
            .commit(|w| {
                for i in 0..40usize {
                    let id = format!("qn-{i:03}");
                    let text = format!("Quick note utterance {i}");
                    w.insert_record(
                        id.clone(),
                        format!("Quick Note {i}"),
                        RecordOrigin::Note,
                        0,
                        1_800_000_000 + i as u64,
                        5_000,
                    )?;
                    w.set_record_mode(&id, RecordMode::QuickNote)?;
                    if i % 3 == 1 {
                        w.set_record_project(&id, Some("Alpha"))?;
                    } else if i % 3 == 2 {
                        w.set_record_project(&id, Some("Beta"))?;
                    }
                    w.append_transcript(&id, &text, 0, 4_000, "manual")?;
                    let key = w.begin_analysis(&id, AnalysisStage::Summarizing)?;
                    let spine = w.record(&id).unwrap().aggregate.spine.clone();
                    let raw = json!({
                        "schemaVersion": 2,
                        "title": format!("Quick Note {i}"),
                        "overview": format!("Overview for {id}"),
                        "topics": [{"text": "Note", "summary": text, "sources": ["S1"]}],
                        "decisions": [{"text": text, "sources": ["S1"]}],
                        "actions": [],
                        "questions": [],
                        "terms": [],
                        "reviewItems": []
                    })
                    .to_string();
                    let minutes = parse_meeting_minutes_json(&raw, &spine).unwrap();
                    w.complete_summary(&key, minutes)?;
                }
                for i in 0..40usize {
                    let id = format!("mtg-{i:03}");
                    let text = format!("Meeting utterance {i}");
                    w.insert_record(
                        id.clone(),
                        format!("Meeting {i}"),
                        RecordOrigin::Note,
                        0,
                        1_800_001_000 + i as u64,
                        5_000,
                    )?;
                    w.set_record_mode(&id, RecordMode::Meeting)?;
                    w.append_transcript(&id, &text, 0, 4_000, "manual")?;
                    let key = w.begin_analysis(&id, AnalysisStage::Summarizing)?;
                    let spine = w.record(&id).unwrap().aggregate.spine.clone();
                    let raw = json!({
                        "schemaVersion": 2,
                        "title": format!("Meeting {i}"),
                        "overview": format!("Meeting overview {id}"),
                        "topics": [{"text": "Topic", "summary": text, "sources": ["S1"]}],
                        "decisions": [{"text": text, "sources": ["S1"]}],
                        "actions": [],
                        "questions": [],
                        "terms": [],
                        "reviewItems": []
                    })
                    .to_string();
                    let minutes = parse_meeting_minutes_json(&raw, &spine).unwrap();
                    w.complete_summary(&key, minutes)?;
                }
                Ok(())
            })
            .unwrap();
    }

    let runtime = KoeRuntime::open(&dir.0).unwrap();
    assert_eq!(runtime.store.hydrated_cache_len(), 0);

    let snap = runtime.snapshot(1_800_002_000);
    let qn_cards = snap["workspaces"]["quickNote"]["cards"].as_array().unwrap();
    assert_eq!(qn_cards.len(), 40);
    for card in qn_cards {
        let id = card["id"].as_str().unwrap();
        assert_eq!(card["gist"].as_str(), Some(format!("Overview for {id}").as_str()));
        assert_eq!(card["segments"].as_array().unwrap().len(), 1);
    }

    let past_meetings = snap["workspaces"]["liveMinutes"]["pastMeetings"]
        .as_array()
        .unwrap();
    assert_eq!(past_meetings.len(), 40);
    for meeting in past_meetings {
        assert_eq!(meeting["decisionCount"], json!(1));
    }

    assert!(
        runtime.store.hydrated_cache_len() <= 8,
        "snapshot thrashed LRU cache: hydrated_cache_len={}",
        runtime.store.hydrated_cache_len()
    );
}

#[test]
fn projection_cache_invalidates_when_dji_verified_local_sha256_updates() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime
        .commit(|w| {
            w.insert_record(
                "dji-skip".into(),
                "Skip Import Audio".into(),
                RecordOrigin::ImportedAudio,
                0,
                1_800_000_000,
                5_000,
            )?;
            Ok(())
        })
        .unwrap();

    let rev_before = runtime.store_state().revision;
    let before = runtime.snapshot(1_800_000_010);
    assert_eq!(find_row(&before, "dji-skip")["source"], json!("导入音频"));

    runtime
        .device
        .test_record_verified_local_sha256(&dir.0, "dji-skip", "deadbeef")
        .unwrap();
    assert_eq!(runtime.store_state().revision, rev_before);

    let after = runtime.snapshot(1_800_000_010);
    assert_eq!(
        find_row(&after, "dji-skip")["source"],
        json!("DJI Mic Mini 2S")
    );
}

const WINDOW_DAY: u64 = 86_400;

fn seed_window_records(
    runtime: &mut KoeRuntime,
    specs: impl IntoIterator<Item = (String, u64, koe_engine::product::RecordMode, Option<String>, Option<String>)>,
) {
    runtime
        .commit(|w| {
            for (i, (id, created, mode, run_id, project)) in specs.into_iter().enumerate() {
                w.insert_record(id.clone(), id.clone(), RecordOrigin::Note, 0, created, 5_000)?;
                w.set_record_mode(&id, mode)?;
                if let Some(run_id) = run_id {
                    w.group_all_day(
                        &id,
                        koe_engine::product::AllDaySegment {
                            run_id,
                            ordinal: i as u64 + 1,
                        },
                    )?;
                }
                if let Some(project) = project {
                    w.set_record_project(&id, Some(&project))?;
                }
                w.append_transcript(&id, "window item", 0, 1_000, "manual")?;
            }
            Ok(())
        })
        .unwrap();
}

#[test]
fn record_window_defaults_to_seven_days_with_global_totals_and_projects() {
    use koe_engine::product::RecordMode;

    const NOW: u64 = common::NOW;
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    seed_window_records(
        &mut runtime,
        (0..100u64).map(|i| {
            let days_ago = (i * 30) / 100;
            let mode = match i % 3 {
                0 => RecordMode::QuickNote,
                1 => RecordMode::Meeting,
                _ => RecordMode::AllDay,
            };
            let run_id = (mode == RecordMode::AllDay).then(|| format!("run-{days_ago}"));
            let project = match i {
                5 => Some("近期项目".to_owned()),
                90 => Some("旧项目".to_owned()),
                _ => None,
            };
            (
                format!("rec-{i:03}"),
                NOW - days_ago * WINDOW_DAY - (i % 10),
                mode,
                run_id,
                project,
            )
        }),
    );

    let snap = runtime.snapshot(NOW);
    let rows = snap["records"].as_array().unwrap();
    let window = &snap["recordWindow"];
    assert_eq!(window["windowDays"], json!(7));
    assert_eq!(window["totalLiveCount"], json!(100));
    assert_eq!(window["hasMore"], json!(true));
    assert_eq!(window["loadedCount"], json!(rows.len()));
    assert!(rows.len() >= 20 && rows.len() < 100);
    let expected_oldest = rows
        .iter()
        .map(|row| row["createdAtEpochSec"].as_u64().unwrap())
        .min()
        .unwrap();
    assert_eq!(window["oldestLoadedEpochSec"], json!(expected_oldest));
    assert_eq!(
        window["distinctProjects"],
        json!(["旧项目", "近期项目"])
    );

    let quick_note = &snap["workspaces"]["quickNote"];
    assert_eq!(quick_note["totalCount"], json!(34));
    assert!(quick_note["cards"].as_array().unwrap().len() < 34);
    assert!(quick_note["cards"]
        .as_array()
        .unwrap()
        .iter()
        .any(|card| card["id"] == "rec-090"));

    let live_minutes = &snap["workspaces"]["liveMinutes"];
    assert!(live_minutes["pastMeetings"].as_array().unwrap().len() < 33);
    assert_eq!(
        snap["workspaces"]["picker"]["cards"][2]["metricText"],
        json!("往期会议 33 场")
    );
    assert!(
        snap["workspaces"]["allDay"]["availableDates"]
            .as_array()
            .unwrap()
            .len()
            >= 20
    );
}

#[test]
fn record_window_pins_selected_playback_and_ask_scoped_old_records() {
    use koe_engine::product::RecordMode;

    const NOW: u64 = common::NOW;
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let specs = (0..25u64)
        .map(|i| (format!("recent-{i:02}"), NOW - i * 60, RecordMode::QuickNote, None, None))
        .chain([
            ("old-selected".into(), NOW - 60 * WINDOW_DAY, RecordMode::QuickNote, None, None),
            ("old-playback".into(), NOW - 60 * WINDOW_DAY, RecordMode::QuickNote, None, None),
            ("old-ask".into(), NOW - 60 * WINDOW_DAY, RecordMode::Meeting, None, None),
            ("old-unpinned".into(), NOW - 60 * WINDOW_DAY, RecordMode::QuickNote, None, None),
        ]);
    seed_window_records(&mut runtime, specs);

    let has_record = |snap: &Value, id: &str| {
        snap["records"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"].as_str() == Some(id))
    };

    let initial = runtime.snapshot(NOW);
    assert_eq!(initial["recordWindow"]["totalLiveCount"], json!(29));
    assert_eq!(initial["recordWindow"]["loadedCount"], json!(25));
    assert!(!has_record(&initial, "old-selected"));
    assert!(!has_record(&initial, "old-playback"));
    assert!(!has_record(&initial, "old-ask"));

    let selected = dispatch(
        &mut runtime,
        json!({"type": "select_record", "recordId": "old-selected"}),
    );
    assert!(has_record(&selected, "old-selected"));
    assert_eq!(selected["detail"]["id"], json!("old-selected"));
    assert!(!has_record(&selected, "old-unpinned"));

    let scoped = dispatch(
        &mut runtime,
        json!({"type": "set_ask_scope", "scope": "record", "recordId": "old-ask"}),
    );
    assert!(has_record(&scoped, "old-selected"));
    assert!(has_record(&scoped, "old-ask"));
    assert!(!has_record(&scoped, "old-unpinned"));

    runtime.selection.playback.record = Some("old-playback".into());
    let with_playback = runtime.snapshot(NOW);
    assert!(has_record(&with_playback, "old-playback"));
    assert!(has_record(&with_playback, "old-selected"));
    assert!(has_record(&with_playback, "old-ask"));
    assert!(!has_record(&with_playback, "old-unpinned"));
}

#[test]
fn set_record_window_steps_ranges_and_rejects_out_of_bounds_values() {
    use koe_engine::product::RecordMode;

    const NOW: u64 = common::NOW;
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    seed_window_records(
        &mut runtime,
        (0..50u64).map(|i| (format!("win-{i:02}"), NOW - i * 2 * WINDOW_DAY, RecordMode::QuickNote, None, None)),
    );

    let seven = runtime.snapshot(NOW);
    assert_eq!(seven["recordWindow"]["windowDays"], json!(7));
    assert_eq!(seven["recordWindow"]["loadedCount"], json!(20));
    assert_eq!(seven["recordWindow"]["totalLiveCount"], json!(50));
    assert_eq!(seven["recordWindow"]["hasMore"], json!(true));

    let thirty = dispatch(
        &mut runtime,
        json!({"type": "set_record_window", "windowDays": 30}),
    );
    assert!(thirty["error"].is_null());
    assert_eq!(thirty["recordWindow"]["windowDays"], json!(30));
    assert_eq!(thirty["recordWindow"]["loadedCount"], json!(20));
    assert_eq!(thirty["recordWindow"]["hasMore"], json!(true));

    let sixty = dispatch(
        &mut runtime,
        json!({"type": "set_record_window", "windowDays": 60}),
    );
    assert!(sixty["error"].is_null());
    assert_eq!(sixty["recordWindow"]["windowDays"], json!(60));
    assert_eq!(sixty["recordWindow"]["loadedCount"], json!(31));
    assert_eq!(sixty["recordWindow"]["hasMore"], json!(true));

    let all = dispatch(
        &mut runtime,
        json!({"type": "set_record_window", "windowDays": null}),
    );
    assert!(all["error"].is_null());
    assert!(all["recordWindow"]["windowDays"].is_null());
    assert_eq!(all["recordWindow"]["loadedCount"], json!(50));
    assert_eq!(all["recordWindow"]["hasMore"], json!(false));

    let zero_err = dispatch(
        &mut runtime,
        json!({"type": "set_record_window", "windowDays": 0}),
    );
    assert_eq!(zero_err["error"], json!("日期窗口范围无效"));
    assert!(zero_err["recordWindow"]["windowDays"].is_null());

    let huge_err = dispatch(
        &mut runtime,
        json!({"type": "set_record_window", "windowDays": 9999}),
    );
    assert_eq!(huge_err["error"], json!("日期窗口范围无效"));
    assert!(huge_err["recordWindow"]["windowDays"].is_null());
}

#[test]
fn search_records_finds_six_month_old_cjk_english_and_title_only_records_and_clears() {
    const NOW: u64 = 1_800_000_000;
    const DAY: u64 = 86_400;

    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime
        .commit(|w| {
            for i in 0..25u64 {
                let id = format!("new-{i:02}");
                w.insert_record(
                    id.clone(),
                    format!("Recent Note {i}"),
                    RecordOrigin::Note,
                    0,
                    NOW - i * 300,
                    5_000,
                )?;
                w.append_transcript(&id, "日常记录常规内容", 0, 2_000, "manual")?;
            }
            let old_epoch = NOW - 180 * DAY;
            w.insert_record(
                "old-budget".into(),
                "季度复盘".into(),
                RecordOrigin::Note,
                0,
                old_epoch,
                30_000,
            )?;
            w.append_transcript(
                "old-budget",
                "今天详细讨论了明年季度预算分配方案与交付节奏",
                12_000,
                18_000,
                "manual",
            )?;

            w.insert_record(
                "old-book".into(),
                "周末阅读".into(),
                RecordOrigin::Note,
                0,
                old_epoch - 10,
                20_000,
            )?;
            w.append_transcript(
                "old-book",
                "刚读完一本关于软件架构的书很有启发",
                5_000,
                9_000,
                "manual",
            )?;

            w.insert_record(
                "old-english".into(),
                "Architecture Sync".into(),
                RecordOrigin::Note,
                0,
                old_epoch - 20,
                20_000,
            )?;
            w.append_transcript(
                "old-english",
                "We planned the storage rollout carefully",
                3_000,
                7_000,
                "manual",
            )?;

            w.insert_record(
                "old-title-only".into(),
                "未转写专属标题XYZ".into(),
                RecordOrigin::Microphone,
                0,
                old_epoch - 30,
                10_000,
            )?;
            Ok(())
        })
        .unwrap();

    let initial = runtime.snapshot(NOW);
    assert_eq!(initial["recordWindow"]["loadedCount"], json!(25));
    assert_eq!(initial["recordWindow"]["totalLiveCount"], json!(29));
    assert_eq!(initial["recordSearch"]["totalHits"], json!(0));

    let cjk2 = dispatch(
        &mut runtime,
        json!({"type": "search_records", "query": "预算", "limit": 40}),
    );
    assert!(cjk2["error"].is_null());
    assert_eq!(cjk2["recordSearch"]["query"], json!("预算"));
    assert_eq!(cjk2["recordSearch"]["totalHits"], json!(1));
    let hit = &cjk2["recordSearch"]["hits"][0];
    assert_eq!(hit["record"]["id"], json!("old-budget"));
    assert_eq!(hit["matchedSegmentId"], json!("S1"));
    assert_eq!(hit["startMs"], json!(12_000));
    assert!(hit["snippet"].as_str().unwrap().contains("预算"));
    assert!(hit["snippet"].as_str().unwrap().chars().count() <= 160);

    let opened = dispatch(
        &mut runtime,
        json!({
            "type": "open_source",
            "recordId": hit["record"]["id"],
            "segmentId": hit["matchedSegmentId"]
        }),
    );
    assert!(opened["error"].is_null());
    assert_eq!(opened["detail"]["id"], json!("old-budget"));

    let cjk1 = dispatch(&mut runtime, json!({"type": "search_records", "query": "书"}));
    assert_eq!(cjk1["recordSearch"]["totalHits"], json!(1));
    assert_eq!(cjk1["recordSearch"]["hits"][0]["record"]["id"], json!("old-book"));
    assert_eq!(cjk1["recordSearch"]["hits"][0]["matchedSegmentId"], json!("S1"));
    assert_eq!(cjk1["recordSearch"]["hits"][0]["startMs"], json!(5_000));

    let eng = dispatch(
        &mut runtime,
        json!({"type": "search_records", "query": "planning"}),
    );
    assert_eq!(eng["recordSearch"]["totalHits"], json!(1));
    assert_eq!(eng["recordSearch"]["hits"][0]["record"]["id"], json!("old-english"));
    assert_eq!(eng["recordSearch"]["hits"][0]["matchedSegmentId"], json!("S1"));
    assert_eq!(eng["recordSearch"]["hits"][0]["startMs"], json!(3_000));

    let title_only = dispatch(
        &mut runtime,
        json!({"type": "search_records", "query": "专属标题xyz"}),
    );
    assert_eq!(title_only["recordSearch"]["totalHits"], json!(1));
    let title_hit = &title_only["recordSearch"]["hits"][0];
    assert_eq!(title_hit["record"]["id"], json!("old-title-only"));
    assert!(title_hit["matchedSegmentId"].is_null());
    assert!(title_hit["startMs"].is_null());
    assert_eq!(title_hit["snippet"], json!("未转写专属标题XYZ"));

    let cleared = dispatch(
        &mut runtime,
        json!({"type": "search_records", "query": "   "}),
    );
    assert_eq!(cleared["recordSearch"]["query"], json!(""));
    assert_eq!(cleared["recordSearch"]["totalHits"], json!(0));
    assert_eq!(cleared["recordSearch"]["hits"], json!([]));
}

#[test]
fn search_records_grouped_prevents_multi_segment_crowding() {
    const NOW: u64 = 1_800_000_000;
    const DAY: u64 = 86_400;

    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime
        .commit(|w| {
            w.insert_record(
                "rec-a-dense".into(),
                "Dense Session".into(),
                RecordOrigin::Note,
                0,
                NOW - 60,
                150 * 2_000,
            )?;
            for i in 0..150u64 {
                w.append_transcript(
                    "rec-a-dense",
                    &format!("季度预算复盘第{i}段讨论季度预算细节"),
                    i * 2_000,
                    (i + 1) * 2_000,
                    "manual",
                )?;
            }

            w.insert_record(
                "rec-b-older".into(),
                "Older Note".into(),
                RecordOrigin::Note,
                0,
                NOW - 180 * DAY,
                10_000,
            )?;
            w.append_transcript(
                "rec-b-older",
                "半年前会议只提过一次季度预算以及长篇其他背景说明内容",
                4_000,
                8_000,
                "manual",
            )?;
            Ok(())
        })
        .unwrap();

    let searched = dispatch(
        &mut runtime,
        json!({"type": "search_records", "query": "季度预算", "limit": 10}),
    );
    assert!(searched["error"].is_null(), "{searched}");
    let hits = searched["recordSearch"]["hits"].as_array().unwrap();
    let hit_ids: Vec<&str> = hits
        .iter()
        .map(|h| h["record"]["id"].as_str().unwrap())
        .collect();
    assert_eq!(hit_ids.len(), 2, "expected both records without crowding: {hit_ids:?}");
    assert!(hit_ids.contains(&"rec-a-dense"), "{hit_ids:?}");
    assert!(hit_ids.contains(&"rec-b-older"), "{hit_ids:?}");
}

#[test]
fn search_records_inline_filters_support_filter_only_and_multi_colon_literals() {
    use koe_engine::product::{AnalysisStage, RecordMode, TranscriptFinal};

    const NOW: u64 = 1_800_000_000;
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime
        .commit(|w| {
            w.insert_record(
                "rec-lin".into(),
                "架构评审".into(),
                RecordOrigin::Microphone,
                0,
                NOW - 30,
                10_000,
            )?;
            w.set_record_mode("rec-lin", RecordMode::Meeting)?;
            let k1 = w.begin_analysis("rec-lin", AnalysisStage::Transcribing)?;
            w.accept_transcript_with_speaker(
                &k1,
                TranscriptFinal {
                    final_id: "1",
                    text: "今天讨论架构迁移方案",
                    start_ms: 0,
                    end_ms: 3_000,
                    provider: "manual",
                    speaker: Some("林工"),
                },
            )?;
            w.finish_transcription(&k1)?;

            w.insert_record(
                "rec-zhang".into(),
                "随手记".into(),
                RecordOrigin::Note,
                0,
                NOW - 20,
                10_000,
            )?;
            w.set_record_mode("rec-zhang", RecordMode::QuickNote)?;
            let k2 = w.begin_analysis("rec-zhang", AnalysisStage::Transcribing)?;
            w.accept_transcript_with_speaker(
                &k2,
                TranscriptFinal {
                    final_id: "1",
                    text: "我们提到 speaker 字段设计",
                    start_ms: 0,
                    end_ms: 3_000,
                    provider: "manual",
                    speaker: Some("张三"),
                },
            )?;
            w.finish_transcription(&k2)?;

            w.insert_record(
                "rec-literal".into(),
                "线上排障".into(),
                RecordOrigin::Note,
                0,
                NOW - 10,
                10_000,
            )?;
            w.set_record_mode("rec-literal", RecordMode::QuickNote)?;
            let k3 = w.begin_analysis("rec-literal", AnalysisStage::Transcribing)?;
            w.accept_transcript_with_speaker(
                &k3,
                TranscriptFinal {
                    final_id: "1",
                    text: "日志里出现 speaker:foo:bar 报错 需要排查",
                    start_ms: 0,
                    end_ms: 3_000,
                    provider: "manual",
                    speaker: Some("王五"),
                },
            )?;
            w.finish_transcription(&k3)?;
            Ok(())
        })
        .unwrap();

    let hit_ids_for = |runtime: &mut KoeRuntime, query: &str| -> Vec<String> {
        let resp = dispatch(
            runtime,
            json!({"type": "search_records", "query": query, "limit": 10}),
        );
        assert!(resp["error"].is_null(), "{query} -> {resp}");
        resp["recordSearch"]["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["record"]["id"].as_str().unwrap().to_owned())
            .collect()
    };

    let literal_hits = hit_ids_for(&mut runtime, "speaker:foo:bar 报错");
    assert_eq!(
        literal_hits.first().map(String::as_str),
        Some("rec-literal"),
        "multi-colon token must be searched literally, got: {literal_hits:?}"
    );
    assert_eq!(hit_ids_for(&mut runtime, "speaker:林工"), vec!["rec-lin"]);
    assert_eq!(hit_ids_for(&mut runtime, "mode:meeting"), vec!["rec-lin"]);
    assert_eq!(
        hit_ids_for(&mut runtime, "speaker:林工 mode:meeting"),
        vec!["rec-lin"]
    );
    assert!(hit_ids_for(&mut runtime, "speaker:林工 mode:quick_note").is_empty());
}

fn quick_card<'a>(snapshot: &'a Value, id: &str) -> &'a Value {
    snapshot["workspaces"]["quickNote"]["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .unwrap()
}

fn summarize_note(w: &mut koe_engine::product::ProductWorkspace, title: &str, actions: Value) {
    let key = w
        .begin_analysis("note", AnalysisStage::Summarizing)
        .unwrap();
    let spine = &w.record("note").unwrap().aggregate.spine;
    let raw = json!({
        "schemaVersion": 2, "title": title, "overview": title,
        "topics": [{"text": title, "summary": title, "sources": ["S1"]}],
        "decisions": [], "actions": actions, "questions": [], "terms": [], "reviewItems": []
    });
    let minutes = koe_engine::minutes::parse_meeting_minutes_json(&raw.to_string(), spine).unwrap();
    w.complete_summary(&key, minutes).unwrap();
}

#[test]
fn note_previews_keep_signed_numbers_and_embedded_headings() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime
        .commit(|w| {
            w.insert_record(
                "note".into(),
                "温度".into(),
                RecordOrigin::Note,
                0,
                common::NOW,
                5_000,
            )?;
            w.set_record_mode("note", koe_engine::product::RecordMode::QuickNote)?;
            w.append_transcript(
                "note",
                "温度 -5°C。降幅：-1.5%。比例 .5%。温度计校准，版本 1.2，X-ray。",
                0,
                4_000,
                "manual",
            )?;
            Ok(())
        })
        .unwrap();
    for (heading, title, expected) in [
        ("温度", "温度 -5°C", "-5°C"),
        ("降幅", "降幅：-1.5%", "-1.5%"),
        ("比例", "比例 .5%", ".5%"),
        ("温度", "温度计校准", "温度计校准"),
        ("版本 1", "版本 1.2", "版本 1.2"),
        ("X", "X-ray", "X-ray"),
        ("温度", "温度 - 读数", "读数"),
    ] {
        runtime
            .commit(|w| {
                w.rename_record("note", heading)?;
                summarize_note(w, title, json!([]));
                Ok(())
            })
            .unwrap();
        let snap = runtime.snapshot(common::NOW);
        for row in [find_row(&snap, "note"), quick_card(&snap, "note")] {
            assert_eq!(row["summaryPreview"], expected, "{title}");
        }
    }
}

#[test]
fn editing_note_retires_only_unreviewed_unchanged_summary_actions() {
    use koe_engine::product::{ItemKind, RecordMode, ReviewDecision, ReviewState, SourceRef};

    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime
        .commit(|w| {
            w.insert_record(
                "note".into(),
                "订单".into(),
                RecordOrigin::Note,
                0,
                common::NOW,
                5_000,
            )?;
            w.set_record_mode("note", RecordMode::QuickNote)?;
            let segment_id =
                w.append_transcript("note", "明天发货，先备货、打包、复核。", 0, 4_000, "manual")?;
            let source = SourceRef {
                record_id: "note".into(),
                segment_id,
            };
            summarize_note(
                w,
                "订单",
                json!([
                    {"text":"明天发货","sources":["S1"]},
                    {"text":"备货","sources":["S1"]},
                    {"text":"打包","sources":["S1"]},
                    {"text":"复核","sources":["S1"]}
                ]),
            );
            for (text, decision) in [
                ("备货", ReviewDecision::Accept),
                ("打包", ReviewDecision::Dismiss),
            ] {
                let id = w.propose_item(ItemKind::Task, text, vec![source.clone()])?;
                w.review_item(&id, decision)?;
            }
            let edited = w.propose_item(ItemKind::Task, "复核", vec![source.clone()])?;
            w.edit_item(&edited, "人工复核", None)?;
            w.propose_item(ItemKind::Task, "手填提醒", vec![source])?;
            Ok(())
        })
        .unwrap();
    let before = runtime.snapshot(common::NOW);
    let card = quick_card(&before, "note");
    assert!(card["nextSteps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["text"] == "明天发货"));
    let source = runtime.store.state().items.values().next().unwrap().sources[0].clone();
    runtime
        .commit(|w| {
            w.edit_segment_text(&source, "不发货")?;
            Ok(())
        })
        .unwrap();
    drop(runtime);
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    for refreshed in [false, true] {
        if refreshed {
            runtime
                .commit(|w| {
                    summarize_note(w, "不发货", json!([]));
                    Ok(())
                })
                .unwrap();
        }
        let snapshot = runtime.snapshot(common::NOW);
        let card = quick_card(&snapshot, "note");
        assert_eq!(card["minutesStale"], !refreshed);
        let steps = card["nextSteps"].as_array().unwrap();
        assert!(!steps.iter().any(|row| row["text"] == "明天发货"));
        for text in ["备货", "人工复核", "手填提醒"] {
            assert!(steps.iter().any(|row| row["text"] == text), "{text}");
        }
        assert_eq!(steps.len(), 3);
        let items = &runtime.store.state().items;
        assert!(items
            .values()
            .any(|it| it.text == "备货" && it.review == ReviewState::Accepted));
        assert!(items
            .values()
            .any(|it| it.text == "打包" && it.review == ReviewState::Dismissed));
    }
}

#[test]
fn note_previews_preserve_names_and_focus_across_reopens_and_reject_late_summaries() {
    use koe_engine::minutes::parse_meeting_minutes_json;
    use koe_engine::product::{ProductError, RecordMode};

    let dir = Sandbox::new();
    let morning = common::NOW - 36_000;
    let original = "随心闪记 08:00";
    let edited = "读《乡土中国》";
    let topic = "差序格局";
    let overview = "关系像水波一样向外扩展。";
    let evening = "文字下乡";
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    runtime
        .commit(|w| {
            for (id, at, text) in [
                ("am", morning, "今天读差序格局，关系像水波一样向外扩展。"),
                ("pm", common::NOW, "晚上再读文字下乡，熟人社会如何交流？"),
                ("other", morning + 60, "回家路上再想想。"),
            ] {
                w.insert_record(id.into(), original.into(), RecordOrigin::Note, 0, at, 5_000)?;
                w.set_record_mode(id, RecordMode::QuickNote)?;
                w.append_transcript(id, text, 0, 4_000, "manual")?;
            }
            // Project heads expose their citation-bearing detail alongside the list.
            w.set_record_project("am", Some("读书"))?;
            w.rename_record("am", edited)?;
            Ok(())
        })
        .unwrap();
    drop(runtime);
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let initial = runtime.snapshot(common::NOW);
    assert_eq!(quick_card(&initial, "am")["title"], edited);
    assert!(find_row(&initial, "am")["summaryPreview"].is_null());
    assert!(find_row(&initial, "am")["preview"]
        .as_str()
        .unwrap()
        .contains(topic));
    runtime
        .commit(|w| {
            for (id, title, summary) in [
                ("am", topic, overview),
                ("pm", evening, "文字下乡，熟人社会如何交流？"),
                ("other", original, " 本次讨论围绕…… "),
            ] {
                let key = w.begin_analysis(id, AnalysisStage::Summarizing)?;
                let spine = &w.record(id).unwrap().aggregate.spine;
                let raw = json!({
                    "schemaVersion": 2, "title": title, "overview": summary,
                    "topics": [{"text": title, "summary": summary, "sources": ["S1"]}],
                    "decisions": [], "actions": [], "questions": [], "terms": [], "reviewItems": []
                });
                let minutes = parse_meeting_minutes_json(&raw.to_string(), spine).unwrap();
                w.complete_summary(&key, minutes)?;
            }
            Ok(())
        })
        .unwrap();
    drop(runtime);
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let snap = runtime.snapshot(common::NOW);
    for row in [find_row(&snap, "am"), quick_card(&snap, "am")] {
        assert_eq!(row["title"], edited);
        assert_eq!(row["createdAtEpochSec"], morning);
        assert_eq!(row["durationMs"], 5_000);
        let preview = row["summaryPreview"].as_str().unwrap();
        assert!(preview.contains(topic) && preview.contains(overview));
    }
    assert_eq!(quick_card(&snap, "am")["gist"], overview);
    for row in [find_row(&snap, "pm"), quick_card(&snap, "pm")] {
        assert_eq!(row["title"], original);
        assert_eq!(row["createdAtEpochSec"], common::NOW);
        assert_eq!(row["summaryPreview"], "文字下乡，熟人社会如何交流？");
    }
    for row in [find_row(&snap, "other"), quick_card(&snap, "other")] {
        assert!(row["summaryPreview"].is_null());
    }
    runtime.commit(|w| w.rename_record("am", topic)).unwrap();
    drop(runtime);
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let snap = runtime.snapshot(common::NOW);
    for row in [find_row(&snap, "am"), quick_card(&snap, "am")] {
        assert_eq!(row["title"], topic);
        assert_eq!(row["summaryPreview"], overview);
    }
    let detail = runtime.record_detail_json("am").unwrap();
    assert!(!detail["summary"].as_array().unwrap().is_empty());
    assert!(!detail["structuredMinutes"].is_null());
    assert!(!quick_card(&snap, "am")["topics"][0]["sources"]
        .as_array()
        .unwrap()
        .is_empty());
    runtime
        .commit(|w| {
            let old = w.record("am").unwrap().aggregate.minutes.clone().unwrap();
            let key = w.begin_analysis("am", AnalysisStage::Summarizing)?;
            w.append_transcript("am", "刚才的说法需要修正。", 4_000, 5_000, "manual")?;
            assert!(matches!(
                w.complete_summary(&key, old),
                Err(ProductError::StaleRequest)
            ));
            w.append_transcript("pm", "也要看看陌生人之间。", 4_000, 5_000, "manual")?;
            Ok(())
        })
        .unwrap();
    drop(runtime);
    let runtime = KoeRuntime::open(&dir.0).unwrap();
    let snap = runtime.snapshot(common::NOW);
    for row in [find_row(&snap, "am"), quick_card(&snap, "am")] {
        assert_eq!(row["title"], topic);
        assert!(row["summaryPreview"].is_null());
        assert_eq!(row["status"], "处理失败");
    }
    for row in [find_row(&snap, "pm"), quick_card(&snap, "pm")] {
        assert!(row["summaryPreview"].is_null());
        assert_eq!(row["status"], "原文已变更待重算");
    }
    assert!(quick_card(&snap, "am")["gist"].is_null());
    assert_eq!(quick_card(&snap, "am")["topics"], json!([]));
    let detail = runtime.record_detail_json("am").unwrap();
    assert!(detail["structuredMinutes"].is_null());
    assert_eq!(detail["summary"], json!([]));
}

#[test]
fn pending_note_previews_keep_raw_transcript_and_expose_processing_status() {
    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let text = "下周回访读者。";
    let key = runtime
        .commit(|w| {
            w.insert_record(
                "note".into(),
                "回访".into(),
                RecordOrigin::Note,
                0,
                common::NOW,
                5_000,
            )?;
            w.set_record_mode("note", koe_engine::product::RecordMode::QuickNote)?;
            w.append_transcript("note", text, 0, 4_000, "manual")?;
            w.begin_analysis("note", AnalysisStage::Summarizing)
        })
        .unwrap();
    for status in ["整理中", "处理失败"] {
        if status == "处理失败" {
            runtime
                .commit(|w| w.fail_analysis(&key, "offline"))
                .unwrap();
        }
        let snap = runtime.snapshot(common::NOW);
        let row = find_row(&snap, "note");
        let card = quick_card(&snap, "note");
        assert_eq!(row["preview"], text);
        assert_eq!(card["segments"][0]["text"], text);
        for entry in [row, card] {
            assert!(entry["summaryPreview"].is_null());
            assert_eq!(entry["status"], status);
        }
    }
}

#[test]
fn voice_note_entry_precedes_windowing_and_keeps_old_links_across_midnight_and_trash() {
    use common::NOW;
    use koe_client_services::product_store::{VoiceNoteMember, VoiceNoteMembers};
    use koe_engine::product::{AllDaySegment, RecordMode};

    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let start = NOW - 30 * WINDOW_DAY;
    let day_ms = WINDOW_DAY * 1_000;
    let slices = [("backfill", 0), ("entry", day_ms), ("tail", day_ms + 5_000)];
    let note = VoiceNoteMembers::new(
        "transfer".into(),
        day_ms + 10_000,
        slices
            .map(|(id, start_ms)| VoiceNoteMember {
                record_id: id.into(),
                start_ms,
                end_ms: start_ms + 5_000,
                file_offset_ms: start_ms,
            })
            .into(),
        vec![],
    );
    let mut initial = note.clone();
    initial.members.remove(0);
    initial.note_id = "entry".into();
    for (round, membership) in [(&slices[1..], initial), (&slices[..1], note)] {
        let ids: Vec<_> = round.iter().map(|s| s.0).collect();
        runtime
            .store
            .transact_voice_note(&ids, membership, |w| {
                for &(id, offset) in round {
                    w.insert_record(
                        id.into(),
                        id.into(),
                        RecordOrigin::Bean,
                        7,
                        start + offset / 1_000,
                        5_000,
                    )?;
                    w.set_record_mode(id, RecordMode::AllDay)?;
                    w.group_all_day(
                        id,
                        AllDaySegment {
                            run_id: "bean".into(),
                            ordinal: offset + 1,
                        },
                    )?;
                    w.append_transcript(id, id, 0, 1_000, "manual")?;
                }
                Ok(())
            })
            .unwrap();
    }
    seed_window_records(
        &mut runtime,
        (0..20)
            .map(|i| {
                (
                    format!("recent-{i}"),
                    NOW - i,
                    RecordMode::QuickNote,
                    None,
                    None,
                )
            })
            .chain([
                (
                    "day".into(),
                    NOW,
                    RecordMode::AllDay,
                    Some("day".into()),
                    None,
                ),
                ("meeting".into(), NOW, RecordMode::Meeting, None, None),
                ("old".into(), start + 1, RecordMode::QuickNote, None, None),
            ]),
    );

    let initial = runtime.snapshot(NOW);
    assert_eq!(initial["recordWindow"]["totalLiveCount"], 24);
    assert_eq!(initial["recordWindow"]["loadedCount"], 22);
    let day = &initial["workspaces"]["allDay"];
    assert_eq!(day["eventCount"], 1);
    assert_eq!(day["availableDates"].as_array().unwrap().len(), 1);
    runtime.selection.selected_quick_note_record = Some("tail".into());
    let selected = dispatch(
        &mut runtime,
        json!({"type": "select_record", "recordId": "tail"}),
    );
    assert_eq!(selected["detail"]["id"], "tail");
    assert_eq!(selected["recordWindow"]["loadedCount"], 23);
    let row = find_row(&selected, "entry");
    assert_eq!(row["createdAtEpochSec"], start);
    assert_eq!(row["durationMs"], day_ms + 10_000);
    assert_eq!(row["segmentCount"], 3);
    assert_eq!(row["mode"], RecordMode::QuickNote.as_str());
    assert!(row["runId"].is_null());
    let quick = &selected["workspaces"]["quickNote"];
    assert_eq!(quick["selectedRecordId"], "entry");
    assert_eq!(quick["totalCount"], 22);
    assert_eq!(quick["inboxCount"], 22);
    let card = quick["cards"].as_array().unwrap().last().unwrap();
    assert_eq!(card["id"], "entry");
    assert_eq!(card["durationMs"], day_ms + 10_000);
    assert_eq!(card["createdAtEpochSec"], start);

    let trashed = dispatch(
        &mut runtime,
        json!({"type": "trash_record", "recordId": "entry"}),
    );
    assert_eq!(trashed["recordWindow"]["totalLiveCount"], 23);
    let quick = &trashed["workspaces"]["quickNote"];
    assert_eq!(quick["totalCount"], 21);
    assert_eq!(quick["inboxCount"], 21);
    for (id, _) in slices {
        assert!(runtime.store.record_header(id).unwrap().is_trashed());
        for rows in [&trashed["records"], &quick["cards"]] {
            assert!(rows.as_array().unwrap().iter().all(|row| row["id"] != id));
        }
    }

    let restored = dispatch(
        &mut runtime,
        json!({"type": "restore_record", "recordId": "entry"}),
    );
    assert_eq!(restored["recordWindow"]["totalLiveCount"], 24);
    assert_eq!(restored["workspaces"]["quickNote"]["totalCount"], 22);
    let reopened = dispatch(
        &mut runtime,
        json!({"type": "select_record", "recordId": "tail"}),
    );
    assert_eq!(find_row(&reopened, "entry")["segmentCount"], 3);
    assert_eq!(runtime.store.voice_note_entry_id("tail"), Some("entry"));

    // A source-only transaction bypasses the whole-note intent, leaving a gap.
    runtime
        .commit_record("entry", |w| w.trash_record("entry", NOW * 1_000))
        .unwrap();
    let partial = runtime.snapshot(NOW);
    assert_eq!(partial["recordWindow"]["totalLiveCount"], 24);
    assert_eq!(partial["workspaces"]["quickNote"]["totalCount"], 22);
    assert_eq!(find_row(&partial, "backfill")["segmentCount"], 2);
    assert_eq!(runtime.store.voice_note_entry_id("tail"), Some("backfill"));
    let read = runtime.store.voice_note_read("tail").unwrap().unwrap();
    assert_eq!(
        read.members.gaps().collect::<Vec<_>>(),
        vec![5_000..day_ms + 5_000]
    );
}

#[test]
fn voice_note_detail_maps_duplicate_sentence_ids_and_uses_current_edition() {
    use koe_client_services::product_store::{VoiceNoteMember, VoiceNoteMembers};
    use koe_engine::product::RecordMode;

    let dir = Sandbox::new();
    let mut runtime = KoeRuntime::open(&dir.0).unwrap();
    let parts = [("head", 0, "先整理表格"), ("tail", 5000, "再发给同事")];
    let membership = VoiceNoteMembers::new(
        "batch".into(),
        10_000,
        parts
            .map(|(id, start_ms, _)| VoiceNoteMember {
                record_id: id.into(),
                start_ms,
                end_ms: start_ms + 5000,
                file_offset_ms: 0,
            })
            .into(),
        vec![],
    );
    runtime
        .store
        .transact_voice_note(&["head", "tail"], membership, |w| {
            for (id, start, text) in parts {
                w.insert_record(
                    id.into(),
                    id.into(),
                    RecordOrigin::Bean,
                    7,
                    common::NOW + start / 1000,
                    5000,
                )?;
                w.set_record_mode(id, RecordMode::QuickNote)?;
                w.append_transcript(id, text, 0, 1000, "manual")?;
            }
            Ok(())
        })
        .unwrap();
    let before = runtime.snapshot(common::NOW);
    assert_eq!(find_row(&before, "head")["status"], "待整理");
    let read = runtime.store.voice_note_read("head").unwrap().unwrap();
    let version = runtime
        .store
        .voice_note_input_version("head")
        .unwrap()
        .unwrap();
    let raw = json!({
        "schemaVersion": 2, "title":"表格", "overview":"整理表格再发给同事",
        "topics":[{"text":"表格","summary":"再发给同事","sources":["S2"]}],
        "decisions":[], "questions":[], "terms":[], "reviewItems":[],
        "actions":[{"text":"再发给同事","sources":["S2"]}]
    });
    let minutes = koe_engine::minutes::parse_meeting_minutes_json(
        &raw.to_string(),
        &read.aggregate.spine,
    )
    .unwrap();
    publish_projected_note(&mut runtime, "head", version, &minutes);
    let snap = dispatch(
        &mut runtime,
        json!({"type": "select_record", "recordId": "head"}),
    );
    let detail = &snap["detail"];
    assert_eq!(detail["durationMs"], 10_000);
    assert_eq!(detail["inputVersion"], version);
    let second = &detail["segments"][1];
    assert_eq!(second["id"], "S2");
    assert_eq!(second["recordId"], "tail");
    assert_eq!(second["segmentId"], "S1");
    assert!(second["contentRevision"].is_number() && second["revision"].is_number());
    assert_eq!(second["text"], "再发给同事");
    assert_eq!(second["startMs"], 5000);
    assert_eq!(detail["structuredMinutes"]["overview"], minutes.overview);
    let card = quick_card(&snap, "head");
    assert_eq!(card["gist"], minutes.overview);
    assert_eq!(card["inputVersion"], version);
    assert_eq!(card["nextSteps"][0]["text"], "再发给同事");
    for row in [card, detail, find_row(&snap, "head")] {
        assert_eq!(row["status"], "已整理");
    }
    assert_eq!(card["segments"], detail["segments"]);
    assert_eq!(card["topics"][0]["sources"][0]["recordId"], "tail");
    assert_eq!(card["summaryPreview"], find_row(&snap, "head")["summaryPreview"]);
    assert!(card["summaryPreview"].is_string());
    let selected = dispatch(
        &mut runtime,
        json!({"type": "select_record", "recordId": "tail"}),
    );
    assert_eq!(selected["detail"]["id"], "tail");
    assert_eq!(selected["detail"]["segments"], detail["segments"]);
    let physical = runtime.record_detail_json("tail").unwrap();
    assert_eq!(physical["segments"][0]["text"], "再发给同事");
    assert!(physical["segments"][0].get("recordId").is_none());
    let mut revised = minutes;
    revised.overview = "先整理表格。再发给同事。".into();
    revised.topics[0].citations = vec![
        koe_engine::domain::SegmentId::new(1).unwrap(),
        koe_engine::domain::SegmentId::new(2).unwrap(),
    ];
    publish_projected_note(&mut runtime, "head", version, &revised);
    let refreshed = dispatch(&mut runtime, json!({"type":"select_record","recordId":"head"}));
    let detail = &refreshed["detail"];
    assert_eq!(detail["structuredMinutes"]["overviewPoints"], json!([]));
    assert_eq!(detail["summary"][0]["title"], "摘要");
    assert_eq!(detail["summary"][0]["text"], "先整理表格。再发给同事。");
    assert_eq!(detail["summary"][0]["sources"], json!([]));
    for (index, record, ms) in [(0usize, "head", 0), (1, "tail", 5000)] {
        let source = &detail["summary"][1]["sources"][index];
        assert_eq!(source["recordId"], record);
        assert_eq!(source["segmentId"], "S1");
        assert_eq!(source["recordingStartMs"], 0);
        assert_eq!(source["startMs"], ms);
        assert_eq!(detail["segments"][index]["fileStartMs"], 0);
    }
    assert_note_withdrawn_after_edit(&mut runtime, "head", "tail", version);
}

fn publish_projected_note(
    runtime: &mut KoeRuntime,
    id: &str,
    version: u64,
    minutes: &koe_engine::domain::MeetingMinutes,
) {
    let read = runtime.store.voice_note_read(id).unwrap().unwrap();
    let sources: Vec<_> = read
        .aggregate
        .spine
        .iter()
        .map(|line| read.source(line.id).unwrap().source.clone())
        .collect();
    runtime
        .store
        .publish_voice_note(id, version, minutes, |w| {
            let key = w.begin_analysis(id, AnalysisStage::Summarizing)?;
            w.complete_voice_note(&key, &read.aggregate, &sources, minutes)
        })
        .unwrap();
}

#[test]
fn voice_note_detail_prefers_the_single_long_edition_but_keeps_short_minutes() {
    use koe_client_services::product_store::VoiceNoteMembers;
    for duration in [5_000, 1_200_000] {
        let dir = Sandbox::new();
        let mut runtime = KoeRuntime::open(&dir.0).unwrap();
        runtime
            .commit(|w| {
                w.insert_record(
                    "note".into(),
                    "行程".into(),
                    RecordOrigin::Bean,
                    7,
                    common::NOW,
                    duration,
                )?;
                w.set_record_mode("note", koe_engine::product::RecordMode::QuickNote)?;
                w.append_transcript("note", "准备出发", 0, 1000, "manual")?;
                w.append_transcript("note", "改成明天走", duration - 2000, duration - 1000, "manual")?;
                summarize_note(w, "先前纪要", json!([{"text":"准备出发","sources":["S1"]}]));
                Ok(())
            })
            .unwrap();
        let single = VoiceNoteMembers::single(&runtime.store.record("note").unwrap());
        runtime.store.transact_voice_note(&["note"], single, |_| Ok(())).unwrap();
        let version = runtime.store.voice_note_input_version("note").unwrap().unwrap();
        let before = dispatch(&mut runtime, json!({"type":"select_record","recordId":"note"}));
        let card = quick_card(&before, "note");
        if duration == 5_000 {
            assert_eq!(card["gist"], "先前纪要");
            assert_eq!(before["detail"]["structuredMinutes"]["overview"], "先前纪要");
            assert_eq!(card["status"], "已整理");
            assert_eq!(card["inputVersion"], version);
            assert_eq!(card["title"], "行程");
            runtime.commit(|w| {
                w.append_transcript("note", "再等一等", 4000, 5000, "manual")?;
                Ok(())
            }).unwrap();
            let stale = runtime.snapshot(common::NOW);
            let card = quick_card(&stale, "note");
            assert!(card["gist"].is_null());
            assert_eq!(card["minutesStale"], true);
            assert_eq!(card["status"], "原文已变更待重算");
            continue;
        }
        assert_eq!(card["status"], "待整理");
        assert!(card["gist"].is_null());
        assert_eq!(card["nextSteps"], json!([]));
        let read = runtime.store.voice_note_read("note").unwrap().unwrap();
        let raw = json!({
            "schemaVersion":2, "title":"行程", "overview":"改成明天走",
            "topics":[{"text":"行程","summary":"改成明天走","sources":["S2"]}],
            "decisions":[], "actions":[{"text":"改成明天走","sources":["S2"]}],
            "questions":[], "terms":[], "reviewItems":[]
        });
        let minutes = koe_engine::minutes::parse_meeting_minutes_json(
            &raw.to_string(),
            &read.aggregate.spine,
        ).unwrap();
        publish_projected_note(&mut runtime, "note", version, &minutes);
        let snap = runtime.snapshot(common::NOW);
        let card = quick_card(&snap, "note");
        let detail = &snap["detail"];
        assert_eq!(detail["structuredMinutes"]["overview"], "改成明天走");
        assert_eq!(card["gist"], "改成明天走");
        assert_eq!(card["inputVersion"], version);
        assert_eq!(card["segments"], detail["segments"]);
        assert_eq!(card["nextSteps"].as_array().unwrap().len(), 1);
        assert_eq!(card["nextSteps"][0]["text"], "改成明天走");
        assert_eq!(card["summaryPreview"], find_row(&snap, "note")["summaryPreview"]);
        for row in [card, detail, find_row(&snap, "note")] {
            assert_eq!(row["status"], "已整理");
            assert!(!row.to_string().contains("先前纪要"));
        }
        assert_note_withdrawn_after_edit(&mut runtime, "note", "note", version);
    }
}

fn assert_note_withdrawn_after_edit(runtime: &mut KoeRuntime, head: &str, edited: &str, version: u64) {
    runtime.commit(|w| {
        w.append_transcript(edited, "再等一等", 3000, 4000, "manual")?;
        Ok(())
    }).unwrap();
    let snap = runtime.snapshot(common::NOW);
    let card = quick_card(&snap, head);
    assert_eq!(card["inputVersion"], snap["detail"]["inputVersion"]);
    assert_ne!(card["inputVersion"], version);
    assert_eq!(card["nextSteps"], json!([]));
    assert!(card["gist"].is_null());
    assert!(snap["detail"]["structuredMinutes"].is_null());
    assert!(find_row(&snap, head)["summaryPreview"].is_null());
    assert_eq!(card["status"], "待整理");
}
