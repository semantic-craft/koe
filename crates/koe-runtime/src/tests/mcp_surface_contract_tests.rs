use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use koe_client_providers::{ProviderEvent, ProviderOutput};
use koe_client_services::product_store::{ProductStore, PRODUCT_WORKSPACE_FILE};
use koe_client_services::recording_assets;
use koe_engine::commands::DeviceCommands;
use koe_engine::minutes::parse_meeting_minutes_json;
use koe_engine::product::{
    AllDaySegment, AnalysisStage, AnalysisState, CaptureLaneRecord, RecordMode, RecordOrigin,
    SearchScope, SpeechEngine,
};
use koe_engine::wav::OpusWave;
use serde_json::{json, Value};

use super::device_bridge_tests::{build_rx_frame, connect_simulated_bean, Sandbox, NOW};
use crate::observability::env::RuntimeEnv;
use crate::processing::credentials::IsolatedCredentials;
use crate::{KoeRuntime, LocalAsrEffect, McpToolCallState, RecordQuery};

const EXPECTED_28_TOOLS: [&str; 28] = [
    "search",
    "get_today_brief",
    "list_records",
    "get_record",
    "ask",
    "list_review_items",
    "review_item",
    "complete_task",
    "edit_item",
    "create_note",
    "annotate_segment",
    "edit_transcript",
    "manage_record",
    "device_status",
    "device_control",
    "poll_updates",
    "manage_vocabulary",
    "get_workspace_view",
    "prepare_destructive_action",
    "capture_control",
    "playback_control",
    "batch_manage_records",
    "manage_trash",
    "daily_rollup_control",
    "import_export",
    "configure_settings",
    "dji_control",
    "ui_control",
];

fn call_ok(rt: &mut KoeRuntime, name: &str, args: Value, now: u64) -> Value {
    match rt.call_mcp_tool_step(name, &args, now).unwrap() {
        McpToolCallState::Completed(Ok(v)) => v,
        other => panic!("{name}({args}) expected Completed(Ok), got {other:?}"),
    }
}

fn call_domain_err(rt: &mut KoeRuntime, name: &str, args: Value, now: u64) -> String {
    match rt.call_mcp_tool_step(name, &args, now).unwrap() {
        McpToolCallState::Completed(Err(err)) => err,
        other => panic!("{name} expected Completed(Err), got {other:?}"),
    }
}

fn call_invalid_params(rt: &mut KoeRuntime, name: &str, args: Value, now: u64) {
    let err = rt
        .call_mcp_tool_step(name, &args, now)
        .expect_err(&format!("{name} with {args} must return -32602"));
    assert_eq!(err.code, -32602, "{name} err={err:?}");
}

fn dispatch_ok(rt: &mut KoeRuntime, cmd: Value, now: u64) -> Value {
    let snap: Value = serde_json::from_str(&rt.dispatch_json(&cmd.to_string(), now)).unwrap();
    assert!(snap["error"].is_null(), "{cmd} failed: {snap}");
    snap
}

fn open_utc_runtime(path: &Path, initial_now: u64) -> KoeRuntime {
    let env = RuntimeEnv::deterministic(initial_now, 42, Some(0));
    KoeRuntime::open_with_env(path, Box::<IsolatedCredentials>::default(), env).unwrap()
}

fn make_test_wav_bytes(samples: usize, sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples * 2) as u32;
    let mut wav = OpusWave::wav_header_with_rate(data_bytes, sample_rate).to_vec();
    for i in 0..samples {
        let sample = ((i % 32) as i16).saturating_mul(256);
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}

fn save_silent_pcm_wav(root: &Path, record_id: &str, duration_ms: u32) {
    let pcm_bytes = duration_ms.saturating_mul(32);
    let mut wav = OpusWave::wav_header_with_rate(pcm_bytes, 16_000).to_vec();
    wav.extend(std::iter::repeat_n(0u8, pcm_bytes as usize));
    recording_assets::save_audio(root, record_id, &wav).unwrap();
}

fn complete_active_apple_speech_job(rt: &mut KoeRuntime, text: &str, now: u64) {
    let op_id = rt
        .drain_local_asr_effects()
        .into_iter()
        .find_map(|effect| match effect {
            LocalAsrEffect::Start { operation_id, .. } => Some(operation_id),
            _ => None,
        })
        .expect("expected active AppleSpeech Start effect");
    dispatch_ok(
        rt,
        json!({"type": "local_asr_result", "operationId": op_id, "text": text, "startMs": 0, "endMs": 1_000, "isFinal": true}),
        now,
    );
    dispatch_ok(
        rt,
        json!({"type": "local_asr_finished", "operationId": op_id}),
        now,
    );
    assert!(rt.active_local_speech_jobs().is_empty());
}

#[allow(clippy::too_many_arguments)]
fn seed_partial_transcription(
    rt: &mut KoeRuntime,
    root: &Path,
    id: &str,
    origin: RecordOrigin,
    file_id: u32,
    engine: SpeechEngine,
    text: &str,
    now: u64,
    failed: Option<&str>,
) {
    rt.commit(|w| {
        w.insert_record(id.into(), id.into(), origin, file_id, now, 3_000)?;
        w.bind_speech_engine(id, engine)?;
        let key = w.begin_analysis(id, AnalysisStage::Transcribing)?;
        w.accept_transcript(&key, "seg-1", text, 0, 1_000, "asr")?;
        if let Some(msg) = failed {
            w.fail_analysis(&key, msg)?;
        } else {
            w.interrupt_pending();
        }
        Ok(())
    })
    .unwrap();
    save_silent_pcm_wav(root, id, 3_000);
}

fn stop_mic_lanes(rt: &mut KoeRuntime, now: u64) {
    let mic = rt.snapshot(now)["microphone"].clone();
    if let Some(mic_obj) = mic.as_object() {
        let rec = mic_obj["recordId"].as_str().unwrap().to_string();
        let sess = mic_obj["sessionId"].as_str().unwrap().to_string();
        let epoch = mic_obj["epoch"].as_u64().unwrap();
        for (lane, lane_val) in mic_obj["lanes"].as_object().unwrap() {
            let seq = lane_val["nextSequence"].as_u64().unwrap();
            let _ = rt.dispatch_json(
                &json!({"type": "microphone_stopped", "recordId": rec, "sessionId": sess, "lane": lane, "sequence": seq, "epoch": epoch}).to_string(),
                now,
            );
        }
    }
}

fn setup_mic_runtime(root: &Path, now: u64) -> KoeRuntime {
    let mut rt = open_utc_runtime(root, now);
    dispatch_ok(
        &mut rt,
        json!({"type": "sync_app_metadata", "version": "2.10.0", "build": "26", "platform": "macos", "supportsSystemAudio": true}),
        now,
    );
    dispatch_ok(
        &mut rt,
        json!({"type": "sync_audio_inputs", "inputs": [{"id": "mic-1", "name": "Built-in Mic", "transport": "built_in", "isDefault": true}]}),
        now,
    );
    let _ = call_ok(
        &mut rt,
        "capture_control",
        json!({"action": "select_source", "source": "input:mic-1"}),
        now + 1,
    );
    rt
}

#[test]
fn mcp_tool_catalog_schema_and_read_only_table() {
    let sandbox = Sandbox::new();
    let mut rt = KoeRuntime::open(&sandbox.0).unwrap();

    let tools_list = KoeRuntime::mcp_tools_list();
    let list_names: Vec<&str> = tools_list["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(list_names, EXPECTED_28_TOOLS);
    assert!(!list_names.contains(&"purge_record"));
    assert!(!list_names.contains(&"empty_trash"));

    let defs = KoeRuntime::mcp_tool_definitions();
    let def_names: Vec<&str> = defs.iter().map(|d| d["name"].as_str().unwrap()).collect();
    assert_eq!(def_names, EXPECTED_28_TOOLS);

    let mut read_only = Vec::new();
    for def in &defs {
        let name = def["name"].as_str().unwrap();
        assert!(!def["description"].as_str().unwrap().trim().is_empty());
        assert_eq!(def["inputSchema"]["type"], "object");
        assert_eq!(def["inputSchema"]["additionalProperties"], false);
        assert_eq!(def["annotations"]["openWorldHint"], false);
        let ro = def["annotations"]["readOnlyHint"].as_bool().unwrap();
        assert_eq!(KoeRuntime::is_mcp_read_only_tool(name), ro, "{name}");
        if ro {
            read_only.push(name);
        }
    }
    assert!(!KoeRuntime::is_mcp_read_only_tool("nonexistent_tool"));
    assert_eq!(
        read_only,
        vec![
            "search",
            "get_today_brief",
            "list_records",
            "get_record",
            "list_review_items",
            "device_status",
            "poll_updates",
            "get_workspace_view",
            "prepare_destructive_action",
        ]
    );

    let cfg_props = defs
        .iter()
        .find(|d| d["name"] == "configure_settings")
        .unwrap()["inputSchema"]["properties"]
        .as_object()
        .unwrap();
    for forbidden in [
        "api_key",
        "deepseek_api_key",
        "doubao_api_key",
        "clear_doubao_api_key",
        "clear_credential",
        "credential",
        "secret",
        "password",
        "token",
    ] {
        assert!(!cfg_props.contains_key(forbidden), "{forbidden}");
    }

    for (name, args) in [
        ("google_tasks_sync", json!({})),
        ("search", json!(["not-an-object"])),
        ("search", json!({"query": "x", "extra": 1})),
    ] {
        call_invalid_params(&mut rt, name, args, NOW);
    }
}

#[test]
fn mcp_workspace_read_tools_and_filters_table() {
    const DAY_JAN_10: u64 = 1_768_032_000;
    const DAY_FEB_15: u64 = 1_771_142_400;
    const DAY_MAR_20: u64 = 1_774_003_200;
    const QWEN_SECRET: &str = "sk-qwen-ultra-secret-9988776655";
    const DEEPSEEK_SECRET: &str = "sk-deepseek-ultra-secret-1122334455";

    let sandbox = Sandbox::new();
    let inbox_dir = sandbox.0.join("mcp-inbox");
    fs::create_dir_all(&inbox_dir).unwrap();
    let mut rt = open_utc_runtime(&sandbox.0, DAY_MAR_20);

    dispatch_ok(
        &mut rt,
        json!({"type": "configure_provider", "apiKey": QWEN_SECRET, "deepseekApiKey": DEEPSEEK_SECRET, "model": "deepseek-flash"}),
        DAY_MAR_20,
    );
    dispatch_ok(
        &mut rt,
        json!({"type": "configure_inbox_sync", "enabled": true, "inboxDir": inbox_dir.to_string_lossy()}),
        DAY_MAR_20,
    );
    dispatch_ok(
        &mut rt,
        json!({"type": "set_local_audio_retention_days", "days": 14}),
        DAY_MAR_20,
    );

    let dev_status = call_ok(&mut rt, "device_status", json!({}), DAY_MAR_20);
    assert_eq!(dev_status["connected"], false);
    assert_eq!(dev_status["deviceName"], "Soundcore Work");
    assert_eq!(dev_status["secondaryHardware"]["kind"], "dji_mic_mini_2s");
    assert_eq!(dev_status["secondaryHardware"]["connected"], false);
    assert_eq!(dev_status["secondaryHardware"]["audioReady"], false);
    assert_eq!(dev_status["secondaryHardware"]["onlineTransmitters"], 0);
    assert_eq!(dev_status["secondaryHardware"]["mountedCaseVolumes"], 0);
    assert_eq!(dev_status["secondaryHardware"]["caseImporting"], false);
    assert_eq!(dev_status["inboxSyncStatus"]["localAudioRetentionDays"], 14);
    assert_eq!(dev_status["inboxSyncStatus"]["enabled"], true);
    assert_eq!(dev_status["inboxSyncStatus"]["inboxDir"], inbox_dir.to_string_lossy().as_ref());
    assert_eq!(dev_status["inboxSyncStatus"]["outboxPendingFiles"], json!([]));

    rt.commit(|w| {
        w.insert_record("rec-qn".into(), "架构闪记".into(), RecordOrigin::Note, 0, DAY_JAN_10, 0)?;
        w.set_record_mode("rec-qn", RecordMode::QuickNote)?;
        w.set_record_project("rec-qn", Some("Research"))?;
        w.append_transcript("rec-qn", "快速记录灵感", 0, 1_000, "manual")?;

        w.insert_record("rec-day".into(), "全天切片".into(), RecordOrigin::Microphone, 0, DAY_FEB_15, 60_000)?;
        w.group_all_day("rec-day", AllDaySegment { run_id: "day-run-1".into(), ordinal: 3 })?;
        w.append_transcript("rec-day", "上午讨论进度", 0, 2_000, "qwen")?;

        w.insert_record("rec-mtg".into(), "发布评审会".into(), RecordOrigin::Microphone, 0, DAY_MAR_20, 120_000)?;
        w.set_record_mode("rec-mtg", RecordMode::Meeting)?;
        w.set_record_project("rec-mtg", Some("Launch"))?;
        w.append_transcript("rec-mtg", "确认周五发布", 0, 2_000, "qwen")?;
        let key = w.begin_analysis("rec-mtg", AnalysisStage::Summarizing)?;
        let minutes = parse_meeting_minutes_json(
            r#"{"schemaVersion":2,"title":"发布评审会","overview":"确认周五发布","topics":[{"text":"发布","summary":"周五发布","sources":["S1"]}],"decisions":[],"actions":[],"questions":[],"terms":[],"reviewItems":[]}"#,
            &w.record("rec-mtg").unwrap().aggregate.spine,
        )
        .unwrap();
        w.complete_summary(&key, minutes)?;

        w.insert_record("rec-trashed".into(), "已删闪记".into(), RecordOrigin::Note, 0, DAY_MAR_20, 0)?;
        w.trash_record("rec-trashed", DAY_MAR_20 * 1000)?;
        Ok(())
    })
    .unwrap();
    let _ = call_ok(&mut rt, "annotate_segment", json!({"record_id": "rec-qn", "segment_id": "S1", "kind": "highlight"}), DAY_MAR_20);

    // list_records filter matrix including wave_a3 origin + include_trashed regression.
    for (args, expected_id) in [
        (json!({"mode": "all_day"}), Some("rec-day")),
        (json!({"project": "Launch"}), Some("rec-mtg")),
        (json!({"date_from": "2026-01-01", "date_to": "2026-01-31"}), Some("rec-qn")),
        (json!({"has_highlights": true}), Some("rec-qn")),
        (json!({"hasHighlights": false}), None),
        (json!({"origin": "microphone", "include_trashed": true, "date_from": "2026-03-20", "date_to": "2026-03-20"}), Some("rec-mtg")),
        (json!({"origin": "note", "include_trashed": true}), None),
    ] {
        let res = call_ok(&mut rt, "list_records", args.clone(), DAY_MAR_20);
        if let Some(id) = expected_id {
            assert_eq!(res["records"][0]["id"], id, "args={args}");
            if id == "rec-day" {
                assert_eq!(res["records"][0]["runId"], "day-run-1");
                assert_eq!(res["records"][0]["ordinal"], 3);
                assert_eq!(res["records"][0]["hasMinutes"], false);
                assert!(res["records"][0]["remainingDays"].is_null());
            } else if id == "rec-mtg" && args.get("project").is_some() {
                assert_eq!(res["records"][0]["hasMinutes"], true);
            } else if id == "rec-mtg" && args.get("origin").is_some() {
                assert_eq!(res["total"], 1, "{res}");
            } else if id == "rec-qn" && args.get("has_highlights").is_some() {
                assert_eq!(res["records"][0]["hasHighlights"], true);
            }
        } else if args.get("origin").is_some() {
            let ids: Vec<&str> = res["records"].as_array().unwrap().iter().filter_map(|r| r["id"].as_str()).collect();
            assert!(ids.contains(&"rec-trashed") && !ids.contains(&"rec-mtg"), "{ids:?}");
        } else {
            assert!(res["records"].as_array().unwrap().iter().all(|r| r["hasHighlights"] == false));
        }
    }
    let with_trashed = call_ok(&mut rt, "list_records", json!({"include_trashed": true}), DAY_MAR_20 + 86_400);
    let trashed_row = with_trashed["records"].as_array().unwrap().iter().find(|r| r["id"] == "rec-trashed").unwrap();
    assert_eq!(trashed_row["trashed"], true);
    assert_eq!(trashed_row["remainingDays"], 29);
    assert!(trashed_row["expiresAtMs"].as_u64().unwrap() > DAY_MAR_20 * 1000);
    assert_eq!(call_ok(&mut rt, "get_record", json!({"record_id": "rec-qn"}), DAY_MAR_20)["hasHighlights"], true);
    assert_eq!(call_ok(&mut rt, "get_record", json!({"record_id": "rec-mtg"}), DAY_MAR_20)["hasHighlights"], false);

    for bad in [
        json!({"mode": "invalid"}),
        json!({"project": "   "}),
        json!({"date_from": "not-a-date"}),
        json!({"date_to": "2026-02-30"}),
        json!({"date_from": "2026-03-01", "date_to": "2026-02-01"}),
        json!({"has_highlights": true, "hasHighlights": false}),
    ] {
        call_invalid_params(&mut rt, "list_records", bad, DAY_MAR_20);
    }

    // All 11 workspace views: redaction, budget, read-only generation, custom date isolation.
    let gen_before = rt.generation();
    for view in [
        "overview", "quick_note", "all_day", "live_minutes", "capture", "playback", "settings",
        "trash", "ask_history", "projects", "doctor",
    ] {
        let out = call_ok(&mut rt, "get_workspace_view", json!({"view": view}), DAY_MAR_20);
        assert_eq!(out["view"], view);
        assert_eq!(out["truncated"], false);
        let s = out.to_string();
        assert!(!s.contains(QWEN_SECRET) && !s.contains(DEEPSEEK_SECRET), "{view} leaked secret");
        assert!(s.len() <= 1_200_000, "{view} exceeded 1.2 MiB");
    }
    assert_eq!(rt.generation(), gen_before);
    let settings = call_ok(&mut rt, "get_workspace_view", json!({"view": "settings"}), DAY_MAR_20);
    assert_eq!(settings["provider"]["credentialState"], "ready");
    assert_eq!(settings["provider"]["deepseekCredentialState"], "ready");
    let projects = call_ok(&mut rt, "get_workspace_view", json!({"view": "projects"}), DAY_MAR_20);
    assert!(projects["projects"].as_array().unwrap().iter().any(|p| p["name"] == "Research" && p["totalCount"] == 1));
    let custom_day = call_ok(&mut rt, "get_workspace_view", json!({"view": "all_day", "date": "2026-01-15"}), DAY_MAR_20);
    assert_eq!(custom_day["allDay"]["selectedDate"], "2026-01-15");
    assert_eq!(rt.snapshot(DAY_MAR_20)["workspaces"]["allDay"]["selectedDate"], "2026-03-20");
    assert_eq!(rt.generation(), gen_before);
    for bad in [
        json!({"view": "nope"}),
        json!({"view": "overview", "date": "2026-03-20"}),
        json!({"view": "all_day", "date": "bad-date"}),
    ] {
        call_invalid_params(&mut rt, "get_workspace_view", bad, DAY_MAR_20);
    }

    // Archived live record counted in get_today_brief but excluded from recentRecords.
    dispatch_ok(&mut rt, json!({"type": "set_record_archived", "recordId": "rec-mtg", "archived": true}), DAY_MAR_20);
    let brief = call_ok(&mut rt, "get_today_brief", json!({}), DAY_MAR_20);
    assert_eq!(brief["todayRecordIds"], json!(["rec-mtg"]));
    assert_eq!(brief["counts"]["todayRecords"], 1);
    assert_eq!(brief["counts"]["liveRecords"], 3);
    assert!(
        !brief["recentRecords"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == "rec-mtg"),
        "archived today record must be excluded from recentRecords: {brief}"
    );

    // Oversized quick_note workspace view truncation.
    let giant = "汉".repeat(550_000);
    let _ = call_ok(&mut rt, "create_note", json!({"title": "超大闪记", "text": format!("{giant}\n{giant}")}), DAY_MAR_20 + 1);
    let bounded = call_ok(&mut rt, "get_workspace_view", json!({"view": "quick_note"}), DAY_MAR_20 + 2);
    assert!(serde_json::to_vec(&bounded).unwrap().len() <= 1_200_000);
    assert_eq!(bounded["truncated"], true);

    // poll_updates generationReset + active local speech job surfacing.
    let reset_poll = call_ok(&mut rt, "poll_updates", json!({"since_generation": 999, "since_revision": 0}), DAY_MAR_20 + 3);
    assert_eq!(reset_poll["hasUpdates"], true);
    assert_eq!(reset_poll["generationReset"], true);
    let steady = call_ok(&mut rt, "poll_updates", json!({"since_generation": reset_poll["generation"], "since_revision": reset_poll["revision"]}), DAY_MAR_20 + 3);
    assert_eq!(steady["hasUpdates"], false);
    assert_eq!(steady["generationReset"], false);

    // Active live_minutes capture rejects switching to other meeting / non-meeting / missing record.
    let mut mic_rt = setup_mic_runtime(&sandbox.0.join("mic-view"), NOW);
    mic_rt.commit(|w| {
        w.insert_record("past-mtg".into(), "历史会".into(), RecordOrigin::Microphone, 0, NOW, 60_000)?;
        w.set_record_mode("past-mtg", RecordMode::Meeting)?;
        w.insert_record("other-qn".into(), "闪记".into(), RecordOrigin::Note, 0, NOW, 0)?;
        w.set_record_mode("other-qn", RecordMode::QuickNote)?;
        Ok(())
    }).unwrap();
    let _ = call_ok(&mut mic_rt, "capture_control", json!({"action": "start_mode", "mode": "live_minutes"}), NOW + 2);
    let active_id = call_ok(&mut mic_rt, "get_workspace_view", json!({"view": "live_minutes"}), NOW + 3)["liveMinutes"]["activeRecordId"].as_str().unwrap().to_string();
    let g = mic_rt.generation();
    assert!(call_domain_err(&mut mic_rt, "get_workspace_view", json!({"view": "live_minutes", "record_id": "past-mtg"}), NOW + 3).contains("get_record"));
    assert!(call_domain_err(&mut mic_rt, "get_workspace_view", json!({"view": "live_minutes", "record_id": "other-qn"}), NOW + 3).contains("不是实时纪要会议"));
    assert!(call_domain_err(&mut mic_rt, "get_workspace_view", json!({"view": "live_minutes", "record_id": "missing"}), NOW + 3).contains("不存在"));
    assert_eq!(call_ok(&mut mic_rt, "get_workspace_view", json!({"view": "live_minutes", "record_id": active_id}), NOW + 3)["liveMinutes"]["isActive"], true);
    assert_eq!(mic_rt.generation(), g);
    let _ = call_ok(&mut mic_rt, "capture_control", json!({"action": "cancel"}), NOW + 4);
    stop_mic_lanes(&mut mic_rt, NOW + 4);
    assert_eq!(call_ok(&mut mic_rt, "get_workspace_view", json!({"view": "live_minutes", "record_id": "past-mtg"}), NOW + 5)["liveMinutes"]["isActive"], false);

    // Local speech pendingJobs in poll_updates.
    let mut job_rt = KoeRuntime::open(sandbox.0.join("local-job")).unwrap();
    dispatch_ok(&mut job_rt, json!({"type": "configure_speech", "engine": "apple_speech"}), NOW);
    dispatch_ok(&mut job_rt, json!({"type": "local_asr_readiness", "state": "ready", "message": "ready"}), NOW);
    job_rt.commit(|w| w.insert_record("bean-local-poll".into(), "Local Poll".into(), RecordOrigin::Bean, 77, NOW, 1_000)).unwrap();
    save_silent_pcm_wav(&sandbox.0.join("local-job"), "bean-local-poll", 100);
    job_rt.processing.test_auto_transcribe_insert("bean-local-poll".into());
    job_rt.poll_timers(0, NOW);
    job_rt.poll_timers(0, NOW);
    let op = job_rt.active_local_speech_jobs()[0].operation_id;
    let poll = call_ok(&mut job_rt, "poll_updates", json!({}), NOW);
    assert!(poll["pendingJobs"].as_array().unwrap().iter().any(|j| {
        j["kind"] == "local_transcription" && j["recordId"] == "bean-local-poll" && j["engine"] == "apple_speech" && j["operationId"] == op
    }));
}

#[test]
fn mcp_record_lifecycle_edit_ask_and_device_smoke() {
    let sandbox = Sandbox::new();
    let mut rt = KoeRuntime::open(&sandbox.0).unwrap();

    let first = dispatch_ok(&mut rt, json!({"type": "create_note", "title": "第一条", "text": "初始正文", "stayOnPage": true}), NOW);
    let note_1 = first["workspaces"]["quickNote"]["selectedRecordId"].as_str().unwrap().to_owned();
    let gen_before = rt.generation();
    let created = call_ok(&mut rt, "create_note", json!({"title": "架构评审记录", "text": "周三前完成本地桥与领夹麦联调。\n保留十六千赫兹原始采样。"}), NOW + 1);
    assert_eq!(rt.generation(), gen_before + 1);
    let id = created["id"].as_str().unwrap().to_string();
    assert_eq!(rt.record(&id).unwrap().mode, RecordMode::QuickNote);
    let snap = rt.snapshot(NOW + 1);
    assert_eq!(snap["section"], "today");
    assert_eq!(snap["workspaces"]["quickNote"]["selectedRecordId"], note_1);
    assert!(snap["workspaces"]["quickNote"]["cards"].as_array().unwrap().iter().any(|c| c["id"] == id));

    let _ = call_ok(&mut rt, "edit_transcript", json!({"record_id": id, "action": "edit_segment", "segment_id": "S1", "text": "周五前完成本地桥与领夹麦联调。"}), NOW + 2);
    let _ = call_ok(&mut rt, "edit_transcript", json!({"record_id": id, "action": "set_speaker", "segment_id": "S1", "speaker": "Speaker A"}), NOW + 2);
    assert_eq!(call_ok(&mut rt, "edit_transcript", json!({"record_id": id, "action": "rename_speaker", "from_speaker": "Speaker A", "to_speaker": "Xianwei"}), NOW + 2)["updatedSegments"], 1);
    let detail = call_ok(&mut rt, "get_record", json!({"record_id": id}), NOW + 2);
    assert_eq!(detail["segments"][0]["originalText"], "周三前完成本地桥与领夹麦联调。");
    assert_eq!(detail["segments"][0]["isEdited"], true);
    assert_eq!(detail["speakers"][0]["name"], "Xianwei");
    assert_eq!(call_ok(&mut rt, "search", json!({"query": "周五前完成本地桥", "limit": 5}), NOW + 2)["sources"][0]["segmentId"], "S1");

    let _ = call_ok(&mut rt, "annotate_segment", json!({"record_id": id, "segment_id": "S2", "kind": "highlight"}), NOW + 3);
    let task_id = call_ok(&mut rt, "annotate_segment", json!({"record_id": id, "segment_id": "S1", "kind": "task"}), NOW + 3)["itemId"].as_str().unwrap().to_string();
    let _ = call_ok(&mut rt, "annotate_segment", json!({"record_id": id, "segment_id": "S2", "kind": "memory"}), NOW + 3);
    assert_eq!(call_ok(&mut rt, "list_review_items", json!({"kind": "task", "state": "accepted"}), NOW + 3)["items"].as_array().unwrap().len(), 1);
    let _ = call_ok(&mut rt, "review_item", json!({"item_id": task_id, "decision": "reset"}), NOW + 3);
    let _ = call_ok(&mut rt, "review_item", json!({"item_id": task_id, "decision": "accept"}), NOW + 3);
    let _ = call_ok(&mut rt, "edit_item", json!({"item_id": task_id, "text": "周五前交付本地桥与领夹麦", "due": "2026-11-13"}), NOW + 3);
    let _ = call_ok(&mut rt, "complete_task", json!({"item_id": task_id, "completed": true}), NOW + 3);
    assert_eq!(call_ok(&mut rt, "get_today_brief", json!({}), NOW + 3)["counts"]["acceptedMemories"], 1);

    // Ask retrieval, settlement unaffected by unrelated runtime.error, and failure propagation.
    assert_eq!(call_ok(&mut rt, "ask", json!({"question": "周五前完成本地桥", "record_id": id}), NOW + 4)["phase"], "ready");
    let ask_op = rt.commit(|w| Ok(w.begin_ask(SearchScope::Record(id.clone()), "十六千赫兹", NOW + 5)?.unwrap().operation)).unwrap();
    let job_id = rt.processing.test_queue_pending_ask(&mut rt.job_seq, ask_op);
    assert!(rt.poll_mcp_ask(10, NOW + 5).is_none());
    rt.set_error("无关并发操作错误");
    rt.processing.test_push_completed(ProviderEvent { operation_id: job_id, record_id: "ask".into(), result: Ok(ProviderOutput::Chat { text: "保留十六千赫兹 [S1]".into() }) });
    assert_eq!(rt.poll_mcp_ask(10, NOW + 6).unwrap().unwrap()["phase"], "ready");
    let fail_op = rt.commit(|w| Ok(w.begin_ask(SearchScope::Record(id.clone()), "十六千赫兹", NOW + 7)?.unwrap().operation)).unwrap();
    let fail_job = rt.processing.test_queue_pending_ask(&mut rt.job_seq, fail_op);
    rt.clear_error();
    rt.processing.test_push_completed(ProviderEvent { operation_id: fail_job, record_id: "ask".into(), result: Err("模型服务暂时不可用".into()) });
    assert!(rt.poll_mcp_ask(0, NOW + 8).unwrap().unwrap_err().contains("模型服务暂时不可用"));

    // Forbidden manage_record actions & lifecycle transitions + set_project.
    for forbidden in ["purge", "empty_trash", "destroy"] {
        call_invalid_params(&mut rt, "manage_record", json!({"record_id": id, "action": forbidden}), NOW + 9);
        call_invalid_params(&mut rt, "manage_record", json!({"record_id": id, "action": forbidden, "if_idle": true}), NOW + 9);
    }
    for action_args in [
        json!({"record_id": id, "action": "rename", "title": "终版评审记录"}),
        json!({"record_id": id, "action": "set_project", "project": "koe-ops"}),
        json!({"record_id": id, "action": "archive"}),
        json!({"record_id": id, "action": "unarchive"}),
        json!({"record_id": id, "action": "trash"}),
    ] {
        let _ = call_ok(&mut rt, "manage_record", action_args, NOW + 9);
    }
    assert_eq!(call_ok(&mut rt, "get_record", json!({"record_id": note_1, "include_segments": false}), NOW + 9)["segmentsTruncated"], true);
    let _ = call_domain_err(&mut rt, "get_record", json!({"record_id": id}), NOW + 9);
    let _ = call_domain_err(&mut rt, "ask", json!({"question": "终版", "record_id": id}), NOW + 9);
    let _ = call_ok(&mut rt, "manage_record", json!({"record_id": id, "action": "restore"}), NOW + 10);
    let _ = call_ok(&mut rt, "manage_record", json!({"record_id": id, "action": "set_project", "project": null}), NOW + 10);
    assert!(call_ok(&mut rt, "get_record", json!({"record_id": id, "include_segments": false}), NOW + 10)["project"].is_null());

    // Device guards: release_ble, all-day start_recording rejection (isolated runtime), download_all 1A/07 frame.
    let _ = call_ok(&mut rt, "device_control", json!({"action": "release_ble"}), NOW + 10);
    assert_eq!(call_ok(&mut rt, "device_status", json!({}), NOW + 10)["autoConnect"], false);
    {
        let guard_sb = Sandbox::new();
        let mut guard_rt = KoeRuntime::open(&guard_sb.0).unwrap();
        let _ = connect_simulated_bean(&mut guard_rt, "c-mcp-guard", NOW);
        let _ = guard_rt.drain_outbound_ble_frames();
        dispatch_ok(&mut guard_rt, json!({"type": "start_all_day", "source": "bean"}), NOW);
        let _ = guard_rt.drain_outbound_ble_frames();
        let guard_err = call_domain_err(&mut guard_rt, "device_control", json!({"action": "start_recording"}), NOW + 1);
        assert!(guard_err.contains("结束当前记录") || guard_err.contains("无法开始"), "{guard_err}");
        assert!(guard_rt.drain_outbound_ble_frames().is_empty());
    }
    let _ = connect_simulated_bean(&mut rt, "ble-dl-all", NOW + 11);
    let _ = rt.drain_outbound_ble_frames();

    let mut cat = Vec::new();
    cat.extend_from_slice(&1u16.to_le_bytes());
    cat.extend_from_slice(&8801u32.to_le_bytes());
    cat.extend_from_slice(&((NOW + 12) as u32).to_le_bytes());
    cat.extend_from_slice(&1_000u32.to_le_bytes());
    rt.ingest_ble_chunk(&build_rx_frame(0x1B, 0x0E, &cat), NOW + 12);
    let _ = rt.drain_outbound_ble_frames();
    rt.device.test_session_mut().transfer.phase = koe_engine::session::TransferPhaseTag::Failed;
    rt.device.test_session_mut().transfer.file_id = 8801;
    assert_eq!(call_ok(&mut rt, "device_control", json!({"action": "download_all"}), NOW + 13)["action"], "download_all");
    assert!(rt.drain_outbound_ble_frames().contains(&DeviceCommands::start_transport_audio_file(8801, 0, 0)));

    let updates = call_ok(&mut rt, "poll_updates", json!({"since_generation": 1}), NOW + 13);
    assert_eq!(updates["hasUpdates"], true);
    assert_eq!(call_ok(&mut rt, "poll_updates", json!({"since_generation": updates["generation"], "since_revision": updates["revision"]}), NOW + 13)["hasUpdates"], false);
}

#[test]
fn mcp_manage_record_if_idle_matrix() {
    // (1) Completed, summarized, queued, AppleSpeech interrupted/failed partials, and summary failures.
    let s1 = Sandbox::new();
    let mut rt = KoeRuntime::open(&s1.0).unwrap();
    let note_id = call_ok(&mut rt, "create_note", json!({"title": "Ops", "text": "部署完成。"}), NOW)["id"].as_str().unwrap().to_string();
    rt.commit(|w| {
        let key = w.begin_analysis(&note_id, AnalysisStage::Summarizing)?;
        let minutes = parse_meeting_minutes_json(r#"{"schemaVersion":2,"title":"Ops","overview":"完成","topics":[],"decisions":[],"actions":[],"questions":[],"terms":[],"reviewItems":[]}"#, &w.record(&note_id).unwrap().aggregate.spine).unwrap();
        w.complete_summary(&key, minutes)
    }).unwrap();
    rt.commit(|w| w.insert_record("queued-bean".into(), "Q".into(), RecordOrigin::Bean, 91, NOW, 1_000)).unwrap();
    rt.processing.test_auto_transcribe_insert("queued-bean".into());
    rt.processing.test_auto_summarize_insert("queued-bean".into());
    for (rec_id, action) in [(&note_id, "transcribe"), (&note_id, "summarize"), (&"queued-bean".to_string(), "transcribe"), (&"queued-bean".to_string(), "summarize")] {
        assert_eq!(call_ok(&mut rt, "manage_record", json!({"record_id": rec_id, "action": action, "if_idle": true}), NOW + 1)["skipped"], true);
    }

    dispatch_ok(&mut rt, json!({"type": "configure_speech", "engine": "apple_speech"}), NOW + 1);
    dispatch_ok(&mut rt, json!({"type": "local_asr_readiness", "state": "ready", "message": "ready"}), NOW + 1);
    seed_partial_transcription(&mut rt, &s1.0, "int-partial", RecordOrigin::Bean, 101, SpeechEngine::AppleSpeech, "前半段", NOW + 2, None);
    rt.commit(|w| {
        let _ = w.begin_analysis("int-partial", AnalysisStage::Transcribing)?;
        w.interrupt_pending();
        Ok(())
    })
    .unwrap();
    let base_count = rt.query_records(RecordQuery::All).len();
    assert!(call_ok(&mut rt, "manage_record", json!({"record_id": "int-partial", "action": "transcribe", "if_idle": true}), NOW + 3).get("skipped").is_none());
    assert_eq!(rt.query_records(RecordQuery::All).len(), base_count);
    assert_eq!(call_ok(&mut rt, "manage_record", json!({"record_id": "int-partial", "action": "transcribe", "if_idle": true}), NOW + 3)["reason"], "already_processing");
    complete_active_apple_speech_job(&mut rt, "后半段", NOW + 4);
    assert_eq!(rt.record("int-partial").unwrap().aggregate.spine.len(), 2);
    assert_eq!(call_ok(&mut rt, "manage_record", json!({"record_id": "int-partial", "action": "transcribe", "if_idle": true}), NOW + 5)["reason"], "already_transcribed");

    seed_partial_transcription(&mut rt, &s1.0, "fail-partial", RecordOrigin::Bean, 102, SpeechEngine::AppleSpeech, "失败前", NOW + 6, Some("超时"));
    let fail_count = rt.query_records(RecordQuery::All).len();
    assert!(call_ok(&mut rt, "manage_record", json!({"record_id": "fail-partial", "action": "transcribe", "if_idle": true}), NOW + 7).get("skipped").is_none());
    assert_eq!(rt.query_records(RecordQuery::All).len(), fail_count);
    complete_active_apple_speech_job(&mut rt, "补全", NOW + 8);
    assert_eq!(rt.record("fail-partial").unwrap().aggregate.spine.len(), 2);

    rt.commit(|w| { let _ = w.begin_analysis("int-partial", AnalysisStage::Summarizing)?; w.interrupt_pending(); Ok(()) }).unwrap();
    assert_eq!(call_ok(&mut rt, "manage_record", json!({"record_id": "int-partial", "action": "transcribe", "if_idle": true}), NOW + 9)["reason"], "already_transcribed");
    rt.commit(|w| { let k = w.begin_analysis("int-partial", AnalysisStage::Summarizing)?; w.fail_analysis(&k, "纪要超时") }).unwrap();
    assert_eq!(call_ok(&mut rt, "manage_record", json!({"record_id": "int-partial", "action": "transcribe", "if_idle": true}), NOW + 10)["reason"], "already_transcribed");

    // (2) Legacy JSON missing `stage` field on Interrupted/Failed partials and summary.
    let s2 = Sandbox::new();
    {
        let mut legacy_rt = KoeRuntime::open(&s2.0).unwrap();
        dispatch_ok(&mut legacy_rt, json!({"type": "configure_speech", "engine": "apple_speech"}), NOW);
        seed_partial_transcription(&mut legacy_rt, &s2.0, "leg-fail", RecordOrigin::Bean, 111, SpeechEngine::AppleSpeech, "旧失败", NOW, Some("err"));
        seed_partial_transcription(&mut legacy_rt, &s2.0, "leg-int", RecordOrigin::Bean, 112, SpeechEngine::AppleSpeech, "旧中断", NOW + 1, None);
        legacy_rt.commit(|w| {
            w.insert_record("leg-sum".into(), "S".into(), RecordOrigin::Bean, 113, NOW + 2, 3_000)?;
            w.bind_speech_engine("leg-sum", SpeechEngine::AppleSpeech)?;
            let k = w.begin_analysis("leg-sum", AnalysisStage::Transcribing)?;
            w.accept_transcript(&k, "1", "完整", 0, 1_000, "apple-speech")?;
            w.finish_transcription(&k)?;
            let _ = w.begin_analysis("leg-sum", AnalysisStage::Summarizing)?;
            Ok(())
        }).unwrap();
        save_silent_pcm_wav(&s2.0, "leg-sum", 3_000);
    }
    let mut raw: Value = serde_json::from_str(&ProductStore::open(&s2.0).unwrap().export_json().unwrap()).unwrap();
    for rec in raw["records"].as_array_mut().unwrap() {
        rec["analysis"].as_object_mut().unwrap().remove("stage");
    }
    for name in ["workspace.db", "workspace.db-wal", "workspace.db-shm", "product-workspace.json.bak"] {
        let _ = fs::remove_file(s2.0.join(name));
    }
    fs::write(s2.0.join(PRODUCT_WORKSPACE_FILE), serde_json::to_vec(&raw).unwrap()).unwrap();
    let mut reopened = KoeRuntime::open(&s2.0).unwrap();
    assert!(matches!(reopened.record("leg-fail").unwrap().analysis, AnalysisState::Failed { stage: None, .. }));
    assert!(matches!(reopened.record("leg-int").unwrap().analysis, AnalysisState::Interrupted { stage: None, .. }));
    assert_eq!(call_ok(&mut reopened, "manage_record", json!({"record_id": "leg-int", "action": "transcribe", "if_idle": true}), NOW + 3)["reason"], "already_queued");
    reopened.processing.test_auto_transcribe_remove("leg-int");
    dispatch_ok(&mut reopened, json!({"type": "local_asr_readiness", "state": "ready", "message": "ready"}), NOW + 3);
    for rec_id in ["leg-int", "leg-fail"] {
        assert!(call_ok(&mut reopened, "manage_record", json!({"record_id": rec_id, "action": "transcribe", "if_idle": true}), NOW + 4).get("skipped").is_none());
        complete_active_apple_speech_job(&mut reopened, "补全", NOW + 5);
        assert_eq!(reopened.record(rec_id).unwrap().aggregate.spine.len(), 2);
    }
    assert_eq!(call_ok(&mut reopened, "manage_record", json!({"record_id": "leg-sum", "action": "transcribe", "if_idle": true}), NOW + 6)["reason"], "already_transcribed");

    // (3) Cloud-bound & failed partials under Cloud default must skip without retry copies or network; AppleSpeech-bound resumes in place.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let asr_endpoint = format!("ws://{}/asr", listener.local_addr().unwrap());
    let s3 = Sandbox::new();
    let mut crt = KoeRuntime::open(&s3.0).unwrap();
    for cmd in [
        json!({"type": "configure_speech", "engine": "cloud"}),
        json!({"type": "set_meeting_audio_policy", "policy": "cloud_allowed"}),
        json!({"type": "configure_provider", "apiKey": "cloud-guard-key", "model": "fixture", "asrEndpoint": asr_endpoint}),
        json!({"type": "local_asr_readiness", "state": "ready", "message": "ready"}),
    ] {
        dispatch_ok(&mut crt, cmd, NOW);
    }
    seed_partial_transcription(&mut crt, &s3.0, "cloud-int", RecordOrigin::Microphone, 0, SpeechEngine::Cloud, "云端前", NOW, None);
    seed_partial_transcription(&mut crt, &s3.0, "fail-under-cloud", RecordOrigin::Bean, 201, SpeechEngine::AppleSpeech, "失败前", NOW, Some("err"));
    seed_partial_transcription(&mut crt, &s3.0, "apple-under-cloud", RecordOrigin::Bean, 202, SpeechEngine::AppleSpeech, "本机前", NOW, None);
    let total = crt.query_records(RecordQuery::All).len();
    for (default_engine, rec_id) in [("cloud", "cloud-int"), ("apple_speech", "cloud-int"), ("cloud", "fail-under-cloud")] {
        dispatch_ok(&mut crt, json!({"type": "configure_speech", "engine": default_engine}), NOW + 1);
        let res = call_ok(&mut crt, "manage_record", json!({"record_id": rec_id, "action": "transcribe", "if_idle": true}), NOW + 2);
        assert_eq!(res["skipped"], true, "{default_engine} / {rec_id}: {res}");
        assert_eq!(res["reason"], "already_transcribed");
        assert_eq!(crt.query_records(RecordQuery::All).len(), total);
        assert!(crt.processing.test_pending_is_empty());
        assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    }
    assert!(call_ok(&mut crt, "manage_record", json!({"record_id": "apple-under-cloud", "action": "transcribe", "if_idle": true}), NOW + 3).get("skipped").is_none());
    assert_eq!(crt.query_records(RecordQuery::All).len(), total);
    assert_eq!(crt.active_local_speech_jobs()[0].engine, "apple_speech");
    assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    complete_active_apple_speech_job(&mut crt, "本机后", NOW + 4);
    assert_eq!(crt.record("apple-under-cloud").unwrap().aggregate.spine.len(), 2);
    assert_eq!(call_ok(&mut crt, "manage_record", json!({"record_id": "apple-under-cloud", "action": "transcribe", "if_idle": true}), NOW + 5)["reason"], "already_transcribed");
}

#[test]
fn mcp_vocabulary_bounds_and_provider_preservation() {
    let sandbox = Sandbox::new();
    let mut rt = KoeRuntime::open(&sandbox.0).unwrap();

    for bad in [
        json!({"action": "get", "terms": ["x"]}),
        json!({"action": "set"}),
        json!({"action": "set", "terms": [123]}),
        json!({"action": "set", "terms": "not-an-array"}),
        json!({"action": "set", "terms": null}),
        json!({"action": "clear"}),
    ] {
        call_invalid_params(&mut rt, "manage_vocabulary", bad, NOW);
    }

    let mut max_valid: Vec<String> = (1..=200).map(|i| format!("词条{i:03}")).collect();
    max_valid.extend(["  词条001  ", "", "   "].into_iter().map(str::to_string));
    let set200 = call_ok(&mut rt, "manage_vocabulary", json!({"action": "set", "terms": max_valid}), NOW);
    assert_eq!(set200["count"], 200);
    assert_eq!(set200["maxTerms"], 200);
    let rev = set200["revision"].as_u64().unwrap();
    let repeat = call_ok(&mut rt, "manage_vocabulary", json!({"action": "set", "terms": (1..=200).map(|i| format!("词条{i:03}")).collect::<Vec<_>>()}), NOW + 1);
    assert_eq!(repeat["revision"].as_u64().unwrap(), rev);

    call_invalid_params(&mut rt, "manage_vocabulary", json!({"action": "set", "terms": (1..=201).map(|i| format!("词条{i:03}")).collect::<Vec<_>>()}), NOW + 2);
    assert_eq!(call_ok(&mut rt, "manage_vocabulary", json!({"action": "get"}), NOW + 2)["count"], 200);

    let exact_64 = "语".repeat(64);
    assert_eq!(call_ok(&mut rt, "manage_vocabulary", json!({"action": "set", "terms": [format!("  {exact_64}  ")]}), NOW + 3)["terms"], json!([exact_64]));
    for bad in [
        "语".repeat(65),
        "Koe\nLine2".into(),
        "Koe\u{2028}injected".into(),
        "Koe\u{2029}injected".into(),
        "\u{2028}".into(),
    ] {
        call_invalid_params(&mut rt, "manage_vocabulary", json!({"action": "set", "terms": [bad]}), NOW + 4);
    }

    dispatch_ok(&mut rt, json!({"type": "configure_provider", "model": "deepseek-v4-pro"}), NOW + 5);
    for bad in ["bad\nterm", "Koe\u{2028}injected", "Koe\u{2029}injected", "\u{2028}"] {
        let snap: Value = serde_json::from_str(&rt.dispatch_json(&json!({"type": "configure_provider", "model": "deepseek-v4-pro", "minutesVocabulary": [bad]}).to_string(), NOW + 6)).unwrap();
        assert!(!snap["error"].is_null(), "{bad:?}: {snap}");
    }
    assert_eq!(call_ok(&mut rt, "manage_vocabulary", json!({"action": "get"}), NOW + 7)["terms"], json!([exact_64]));
}

#[test]
fn mcp_response_budget_and_truncation_table() {
    let sandbox = Sandbox::new();
    let mut rt = open_utc_runtime(&sandbox.0, NOW);
    rt.commit(|w| {
        w.insert_record("giant-seg".into(), "Giant".into(), RecordOrigin::Note, 0, NOW, 0)?;
        w.append_transcript("giant-seg", &"中".repeat(550_000), 0, 1_000, "manual")?;
        w.append_transcript("giant-seg", "second short segment", 1_000, 2_000, "manual")?;
        Ok(())
    }).unwrap();
    call_invalid_params(&mut rt, "get_record", json!({"record_id": "giant-seg", "segment_limit": 0}), NOW);
    let p0 = call_ok(&mut rt, "get_record", json!({"record_id": "giant-seg"}), NOW);
    assert!(serde_json::to_vec(&p0).unwrap().len() <= 1_500_000);
    assert_eq!((p0["totalSegments"].as_u64(), p0["segmentsTruncated"].as_bool(), p0["nextSegmentOffset"].as_u64()), (Some(2), Some(true), Some(1)));
    let p1 = call_ok(&mut rt, "get_record", json!({"record_id": "giant-seg", "segment_offset": 1}), NOW);
    assert_eq!(p1["segments"][0]["text"], "second short segment");
    assert_eq!(p1["segmentsTruncated"], false);
    assert!(p1["nextSegmentOffset"].is_null());

    // manage_trash list budget: small, 200 long-title items, 1 huge-title item.
    for (count, title_len, expect_truncated) in [(1usize, 6usize, false), (200, 3_350, true), (1, 500_000, true)] {
        let sb = Sandbox::new();
        let mut trt = open_utc_runtime(&sb.0, NOW);
        let base_title = "超".repeat(title_len);
        trt.commit(|w| {
            for idx in 0..count {
                let id = format!("trash-{idx:03}");
                w.insert_record(id.clone(), format!("{base_title}-{idx:03}"), RecordOrigin::Note, 0, NOW + idx as u64, 0)?;
                w.append_transcript(&id, "预览", 0, 1_000, "manual")?;
                w.trash_record(&id, (NOW + idx as u64) * 1000)?;
            }
            Ok(())
        }).unwrap();
        let g = trt.generation();
        let res = call_ok(&mut trt, "manage_trash", json!({"action": "list"}), NOW + 300);
        assert!(serde_json::to_vec(&res).unwrap().len() <= 1_200_000);
        assert_eq!(res["total"], count);
        assert_eq!(res["truncated"], expect_truncated);
        assert_eq!(trt.generation(), g);
        if count == 200 {
            let c = res["count"].as_u64().unwrap() as usize;
            assert!(c > 0 && c < 200);
        } else if expect_truncated {
            assert!(res["records"][0]["title"].as_str().unwrap().ends_with('…'));
        }
    }

    // wave_a3_mcp_ask_bounds_history_and_keeps_latest_pair.
    let ask_sb = Sandbox::new();
    let mut ask_rt = KoeRuntime::open(&ask_sb.0).unwrap();
    for old_q in ["旧".repeat(240_000), "前".repeat(240_000)] {
        let _ = call_ok(&mut ask_rt, "ask", json!({"question": old_q}), NOW);
    }
    let latest = call_ok(&mut ask_rt, "ask", json!({"question": "最新问题"}), NOW + 1);
    assert!(latest.to_string().len() <= 1_200_000);
    let msgs = latest["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 5);
    assert_eq!(msgs[1]["text"], "前".repeat(240_000));
    assert_eq!(msgs[3]["text"], "最新问题");
    let persisted = &ask_rt.store_state().ask_session.messages;
    assert_eq!(msgs[4]["text"], persisted.last().unwrap().text);
    assert_eq!(persisted.len(), 6);

    // wave_a3_mcp_ask_trims_standalone_notices.
    let notice_sb = Sandbox::new();
    let legacy = json!({
        "version": 1, "revision": 1, "next_operation": 2, "ble_auto_connect": true,
        "migrations": [], "purged_bean_file_ids": [], "records": [], "items": [],
        "ask": {
            "id": "product-ask", "created_at": 0, "draft": "", "in_flight": false,
            "scope": null, "pending": null, "last_operation": null,
            "messages": [{"id": format!("k{NOW}_1"), "role": "assistant", "text": "旧".repeat(420_000), "at": NOW, "sources": [], "status": "done", "grounded": false, "via_voice": false, "notice": true}]
        }
    });
    fs::create_dir_all(&notice_sb.0).unwrap();
    fs::write(notice_sb.0.join(PRODUCT_WORKSPACE_FILE), serde_json::to_vec(&legacy).unwrap()).unwrap();
    let mut nrt = KoeRuntime::open(&notice_sb.0).unwrap();
    let n_latest = call_ok(&mut nrt, "ask", json!({"question": "最新问题"}), NOW + 1);
    assert!(n_latest.to_string().len() <= 1_200_000);
    assert_eq!(n_latest["messages"].as_array().unwrap().len(), 2);
    assert_eq!(n_latest["messages"][0]["text"], "最新问题");
    assert_eq!(nrt.store_state().ask_session.messages.len(), 3);
}

#[test]
fn mcp_destructive_confirm_token_table() {
    let sandbox = Sandbox::new();
    let mut rt = open_utc_runtime(&sandbox.0, NOW);
    let id_a = call_ok(&mut rt, "create_note", json!({"title": "A", "text": "A"}), NOW)["id"].as_str().unwrap().to_string();
    let id_b = call_ok(&mut rt, "create_note", json!({"title": "B", "text": "B"}), NOW + 1)["id"].as_str().unwrap().to_string();

    assert!(call_domain_err(&mut rt, "prepare_destructive_action", json!({"operation": "purge_record", "record_id": id_a}), NOW + 2).contains("回收站"));
    assert!(call_domain_err(&mut rt, "prepare_destructive_action", json!({"operation": "empty_trash"}), NOW + 2).contains("空"));
    let _ = call_ok(&mut rt, "manage_record", json!({"record_id": id_a, "action": "trash"}), NOW + 3);

    call_invalid_params(&mut rt, "manage_trash", json!({"action": "purge_record", "record_id": id_a}), NOW + 3);
    call_invalid_params(&mut rt, "manage_trash", json!({"action": "empty_trash"}), NOW + 3);
    let _ = call_domain_err(&mut rt, "manage_trash", json!({"action": "purge_record", "record_id": id_a, "confirm_token": "koe-confirm-injected-0000"}), NOW + 3);

    let g = rt.generation();
    assert_eq!(call_ok(&mut rt, "manage_trash", json!({"action": "list"}), NOW + 4)["count"], 1);
    let exp_prep = call_ok(&mut rt, "prepare_destructive_action", json!({"operation": "purge_record", "record_id": id_a, "expected_count": 1}), NOW + 5);
    assert_eq!(rt.generation(), g);
    assert_eq!(exp_prep["expiresInSec"], 60);
    let exp_tok = exp_prep["confirmToken"].as_str().unwrap().to_string();
    assert!(exp_tok.len() >= 32);
    let _ = call_domain_err(&mut rt, "manage_trash", json!({"action": "purge_record", "record_id": id_a, "confirm_token": exp_tok}), NOW + 66);
    assert!(rt.record_header(&id_a).is_some());

    let wrong_op_tok = call_ok(&mut rt, "prepare_destructive_action", json!({"operation": "purge_record", "record_id": id_a}), NOW + 70)["confirmToken"].as_str().unwrap().to_string();
    let _ = call_domain_err(&mut rt, "manage_trash", json!({"action": "empty_trash", "confirm_token": wrong_op_tok}), NOW + 75);
    let _ = call_domain_err(&mut rt, "manage_trash", json!({"action": "purge_record", "record_id": id_a, "confirm_token": wrong_op_tok}), NOW + 76);
    assert!(rt.record_header(&id_a).is_some());

    let drift_tok = call_ok(&mut rt, "prepare_destructive_action", json!({"operation": "empty_trash", "expected_count": 1}), NOW + 80)["confirmToken"].as_str().unwrap().to_string();
    let _ = call_ok(&mut rt, "manage_record", json!({"record_id": id_b, "action": "trash"}), NOW + 81);
    let _ = call_domain_err(&mut rt, "manage_trash", json!({"action": "empty_trash", "confirm_token": drift_tok}), NOW + 82);
    let _ = call_domain_err(&mut rt, "prepare_destructive_action", json!({"operation": "empty_trash", "expected_count": 1}), NOW + 83);
    assert!(rt.record_header(&id_a).is_some() && rt.record_header(&id_b).is_some());

    let purge_tok = call_ok(&mut rt, "prepare_destructive_action", json!({"operation": "purge_record", "record_id": id_a}), NOW + 85)["confirmToken"].as_str().unwrap().to_string();
    assert_eq!(call_ok(&mut rt, "manage_trash", json!({"action": "purge_record", "record_id": id_a, "confirm_token": purge_tok}), NOW + 145)["ok"], true);
    assert!(rt.record_header(&id_a).is_none());
    let _ = call_domain_err(&mut rt, "manage_trash", json!({"action": "purge_record", "record_id": id_a, "confirm_token": purge_tok}), NOW + 145);

    let empty_tok = call_ok(&mut rt, "prepare_destructive_action", json!({"operation": "empty_trash", "expected_count": 1}), NOW + 150)["confirmToken"].as_str().unwrap().to_string();
    assert_eq!(call_ok(&mut rt, "manage_trash", json!({"action": "empty_trash", "confirm_token": empty_tok}), NOW + 160)["ok"], true);
    assert!(rt.record_header(&id_b).is_none());

    // DJI internal cleanConfirmToken must be hidden from MCP and cannot bypass MCP confirm_token.
    let _ = call_ok(&mut rt, "configure_settings", json!({"domain": "dji", "auto_import": false}), NOW + 170);
    let mount_dir = sandbox.0.join("dji_vol");
    fs::create_dir_all(mount_dir.join("DJI_Audio_001")).unwrap();
    let rel_wav = "DJI_Audio_001/DJI_01_20260320_100000.WAV";
    let wav_full = mount_dir.join(rel_wav);
    fs::write(&wav_full, make_test_wav_bytes(3200, 16_000)).unwrap();
    let mounted = dispatch_ok(&mut rt, json!({"type": "dji_volumes_changed", "volumes": [{"volumeId": "vol-dji-1", "label": "DJI_MIC_MINI", "mountPath": mount_dir, "isRemovable": true, "relativeWavPaths": [rel_wav]}]}), NOW + 171);
    let internal_tok = mounted["dji"]["volumes"][0]["cleanConfirmToken"].as_str().unwrap().to_string();
    let remembered = call_ok(&mut rt, "dji_control", json!({"action": "remember_volume", "volume_id": "vol-dji-1"}), NOW + 172);
    assert!(remembered["dji"]["volumes"][0].get("cleanConfirmToken").is_none());

    let _ = call_ok(&mut rt, "dji_control", json!({"action": "import_volume", "volume_id": "vol-dji-1"}), NOW + 173);
    for step in 0..100 {
        rt.poll_timers(25, NOW + 174 + step);
        if rt.snapshot(NOW + 174 + step)["dji"]["volumes"][0]["importedCount"].as_u64().unwrap_or(0) >= 1 {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(rt.snapshot(NOW + 280)["dji"]["volumes"][0]["importedCount"], 1);
    call_invalid_params(&mut rt, "dji_control", json!({"action": "clean_verified_volume", "volume_id": "vol-dji-1"}), NOW + 281);
    let _ = call_domain_err(&mut rt, "dji_control", json!({"action": "clean_verified_volume", "volume_id": "vol-dji-1", "expected_count": 1, "confirm_token": internal_tok}), NOW + 282);
    assert!(wav_full.exists());
    let mcp_tok = call_ok(&mut rt, "prepare_destructive_action", json!({"operation": "clean_verified_volume", "volume_id": "vol-dji-1", "expected_count": 1}), NOW + 283)["confirmToken"].as_str().unwrap().to_string();
    call_invalid_params(&mut rt, "dji_control", json!({"action": "clean_verified_volume", "volume_id": "vol-dji-1", "expected_count": 0, "confirm_token": mcp_tok}), NOW + 284);
    assert_eq!(call_ok(&mut rt, "dji_control", json!({"action": "clean_verified_volume", "volume_id": "vol-dji-1", "expected_count": 1, "confirm_token": mcp_tok}), NOW + 284)["ok"], true);
    assert!(!wav_full.exists());
    let _ = call_domain_err(&mut rt, "dji_control", json!({"action": "clean_verified_volume", "volume_id": "vol-dji-1", "confirm_token": mcp_tok}), NOW + 285);
}

#[test]
fn mcp_capture_playback_and_ui_control_table() {
    let sandbox = Sandbox::new();
    let mut rt = setup_mic_runtime(&sandbox.0, NOW);
    assert_eq!(call_ok(&mut rt, "capture_control", json!({"action": "set_system_audio", "enabled": true}), NOW + 2)["capture"]["includeSystemAudio"], true);

    assert_eq!(call_ok(&mut rt, "capture_control", json!({"action": "start_mode", "mode": "live_minutes"}), NOW + 2)["ok"], true);
    assert_eq!(rt.snapshot(NOW + 2)["section"], "today");
    let _ = call_ok(&mut rt, "capture_control", json!({"action": "cancel"}), NOW + 3);
    stop_mic_lanes(&mut rt, NOW + 3);

    assert_eq!(call_ok(&mut rt, "capture_control", json!({"action": "start_system_meeting"}), NOW + 4)["ok"], true);
    assert_eq!(rt.snapshot(NOW + 4)["section"], "today");
    let mic_snap = rt.snapshot(NOW + 4)["microphone"].clone();
    let (mic_rec, mic_sess) = (mic_snap["recordId"].as_str().unwrap().to_string(), mic_snap["sessionId"].as_str().unwrap().to_string());
    dispatch_ok(&mut rt, json!({"type": "microphone_prepared", "recordId": mic_rec, "sessionId": mic_sess, "epoch": 0, "clockNs": 1_000_000_000u64}), NOW + 4);
    for lane in ["microphone", "system"] {
        dispatch_ok(&mut rt, json!({"type": "microphone_started", "recordId": mic_rec, "sessionId": mic_sess, "lane": lane, "sampleRate": 16_000}), NOW + 4);
    }
    let _ = rt.ingest_microphone_pcm(crate::MicrophonePcmChunk { record_id: &mic_rec, session_id: &mic_sess, lane: "microphone", sequence: 0, samples: &[512i16; 320], timing: Some((0, 1_000_000_000)), last_projected_now_sec: NOW + 4, now: NOW + 4 });
    for action in ["mark_highlight", "pause", "end"] {
        let _ = call_ok(&mut rt, "capture_control", json!({"action": action}), NOW + 5);
    }
    stop_mic_lanes(&mut rt, NOW + 5);

    let note_id = call_ok(&mut rt, "create_note", json!({"title": "转会议", "text": "第一段内容"}), NOW + 6)["id"].as_str().unwrap().to_string();
    let _ = call_ok(&mut rt, "capture_control", json!({"action": "promote_to_meeting", "record_id": note_id}), NOW + 7);
    assert_eq!(rt.record_header(&note_id).unwrap().mode(), RecordMode::Meeting);

    // Bean pause / resume / retry_stop.
    let key = connect_simulated_bean(&mut rt, "conn-v2", NOW + 8);
    let _ = call_ok(&mut rt, "capture_control", json!({"action": "select_source", "source": "bean"}), NOW + 8);
    let _ = call_ok(&mut rt, "capture_control", json!({"action": "start_mode", "mode": "quick_note"}), NOW + 9);
    let fid = 7331u32;
    let mut plain_key_mat = Vec::with_capacity(46);
    plain_key_mat.extend_from_slice(b"soundcored3200");
    plain_key_mat.extend_from_slice(&[3u8; 32]);
    let session_nonce = [0x33u8; 16];
    let enc_file_key = koe_engine::crypto::DeviceCrypto::aes_ctr_decrypt(&plain_key_mat, &key, &session_nonce).unwrap();
    let mut head = Vec::with_capacity(87);
    head.extend_from_slice(&fid.to_le_bytes());
    head.extend_from_slice(&u32::MAX.to_le_bytes());
    head.extend_from_slice(&[1u8; 16]);
    head.extend_from_slice(&enc_file_key);
    head.extend_from_slice(&session_nonce);
    head.push(0);
    rt.ingest_ble_chunk(&build_rx_frame(0x1A, 0x06, &fid.to_le_bytes()), NOW + 9);
    rt.ingest_ble_chunk(&build_rx_frame(0x1A, 0x07, &head), NOW + 9);
    let _ = call_ok(&mut rt, "capture_control", json!({"action": "pause"}), NOW + 10);
    rt.ingest_ble_chunk(&build_rx_frame(0x18, 0x82, &[2]), NOW + 10);
    let _ = call_ok(&mut rt, "capture_control", json!({"action": "resume"}), NOW + 11);
    let _ = call_ok(&mut rt, "capture_control", json!({"action": "retry_stop"}), NOW + 12);
    for bad in [json!({"action": "start_mode"}), json!({"action": "pause", "record_id": note_id})] {
        call_invalid_params(&mut rt, "capture_control", bad, NOW + 13);
    }

    // Dual-lane playback control.
    let audio_dir = sandbox.0.join("audio");
    fs::create_dir_all(&audio_dir).unwrap();
    fs::write(audio_dir.join("pb-rec.wav"), make_test_wav_bytes(1600, 16_000)).unwrap();
    fs::write(audio_dir.join("pb-rec-system.wav"), make_test_wav_bytes(1600, 16_000)).unwrap();
    rt.commit(|w| {
        w.insert_record("pb-rec".into(), "双轨".into(), RecordOrigin::Microphone, 0, NOW + 14, 5_000)?;
        w.set_capture_lanes("pb-rec", vec![
            CaptureLaneRecord { lane: "microphone".into(), asset_id: Some("pb-rec".into()), sample_rate: Some(16_000), duration_ms: 5_000, interruption: None, timeline: Vec::new() },
            CaptureLaneRecord { lane: "system".into(), asset_id: Some("pb-rec-system".into()), sample_rate: Some(16_000), duration_ms: 5_000, interruption: None, timeline: Vec::new() },
        ])
    }).unwrap();
    let _ = call_ok(&mut rt, "ui_control", json!({"action": "select_record", "record_id": "pb-rec"}), NOW + 15);
    assert_eq!(call_ok(&mut rt, "playback_control", json!({"action": "seek", "position_ms": 1200}), NOW + 15)["playback"]["positionMs"], 1200);
    assert_eq!(call_ok(&mut rt, "playback_control", json!({"action": "play"}), NOW + 15)["playback"]["isPlaying"], true);
    assert_eq!(call_ok(&mut rt, "playback_control", json!({"action": "select_lane", "lane": "system"}), NOW + 15)["playback"]["lane"], "system");
    assert_eq!(call_ok(&mut rt, "playback_control", json!({"action": "select_lane", "lane": "microphone"}), NOW + 15)["playback"]["lane"], "microphone");
    assert_eq!(call_ok(&mut rt, "playback_control", json!({"action": "pause"}), NOW + 15)["playback"]["isPlaying"], false);
    for bad in [json!({"action": "seek"}), json!({"action": "select_lane", "lane": "bogus"})] {
        call_invalid_params(&mut rt, "playback_control", bad, NOW + 16);
    }

    // ui_control navigation table + window request projection.
    for (section, page) in [
        ("records", "records"), ("tasks", "tasks"), ("ask", "ask"), ("settings", "settings"),
        ("trash", "trash"), ("quick_note", "notes"), ("all_day", "all_day"),
        ("live_minutes", "live_minutes"), ("today", "today"),
    ] {
        assert_eq!(call_ok(&mut rt, "ui_control", json!({"action": "navigate", "section": section}), NOW + 17)["page"], page);
    }
    assert_eq!(call_ok(&mut rt, "ui_control", json!({"action": "back"}), NOW + 17)["page"], "live_minutes");
    assert_eq!(call_ok(&mut rt, "ui_control", json!({"action": "select_record", "record_id": note_id}), NOW + 17)["selectedRecordId"], note_id);
    assert_eq!(call_ok(&mut rt, "ui_control", json!({"action": "open_source", "record_id": note_id, "segment_id": "S1"}), NOW + 17)["focusSegmentId"], "S1");
    for args in [
        json!({"action": "select_all_day_date", "date": "2026-03-20"}),
        json!({"action": "select_quick_note", "record_id": note_id}),
        json!({"action": "select_live_minutes", "record_id": null}),
        json!({"action": "search_records", "query": "第一段", "limit": 10}),
        json!({"action": "set_record_window", "window_days": 30}),
        json!({"action": "set_ask_scope", "scope": "record", "record_id": note_id}),
        json!({"action": "clear_error"}),
    ] {
        let _ = call_ok(&mut rt, "ui_control", args, NOW + 18);
    }
    let g0 = rt.generation();
    let st0 = call_ok(&mut rt, "ui_control", json!({"action": "window", "window_action": "status"}), NOW + 19);
    assert_eq!(st0["windowRequestSeq"], 0);
    assert!(st0["lastWindowAction"].is_null());
    assert_eq!(rt.generation(), g0);
    for (idx, action) in ["show", "hide", "focus"].iter().enumerate() {
        let seq = (idx + 1) as u64;
        let g = rt.generation();
        let res = call_ok(&mut rt, "ui_control", json!({"action": "window", "window_action": action}), NOW + 20 + seq);
        assert_eq!((res["lastWindowAction"].as_str(), res["windowRequestSeq"].as_u64()), (Some(*action), Some(seq)));
        assert_eq!(rt.generation(), g + 1);
    }
    let g1 = rt.generation();
    let st1 = call_ok(&mut rt, "ui_control", json!({"action": "window", "window_action": "status"}), NOW + 30);
    assert_eq!((st1["windowRequestSeq"].as_u64(), st1["lastWindowAction"].as_str()), (Some(3), Some("focus")));
    assert_eq!(rt.generation(), g1);
    for bad in [json!({"action": "window", "window_action": "minimize"}), json!({"action": "navigate", "section": "unknown"})] {
        call_invalid_params(&mut rt, "ui_control", bad, NOW + 31);
    }
}

#[test]
fn mcp_batch_manage_and_daily_rollup_if_stale() {
    const DAY_MAR_20: u64 = 1_774_003_200;
    let sandbox = Sandbox::new();
    let mut rt = open_utc_runtime(&sandbox.0, DAY_MAR_20);
    let id1 = call_ok(&mut rt, "create_note", json!({"title": "批量1", "text": "1"}), DAY_MAR_20)["id"].as_str().unwrap().to_string();
    let id2 = call_ok(&mut rt, "create_note", json!({"title": "批量2", "text": "2"}), DAY_MAR_20 + 1)["id"].as_str().unwrap().to_string();
    let _ = call_ok(&mut rt, "batch_manage_records", json!({"record_ids": [id1, id2], "action": "set_project", "project": "Q4"}), DAY_MAR_20 + 2);
    assert_eq!(rt.record_header(&id1).unwrap().project(), Some("Q4"));
    for action in ["archive", "unarchive", "trash", "restore"] {
        let _ = call_ok(&mut rt, "batch_manage_records", json!({"record_ids": [id1, id2], "action": action}), DAY_MAR_20 + 3);
    }
    assert!(rt.record_header(&id1).unwrap().is_live());
    for bad in [json!({"record_ids": [], "action": "archive"}), json!({"record_ids": [id1], "action": "archive", "project": "X"})] {
        call_invalid_params(&mut rt, "batch_manage_records", bad, DAY_MAR_20 + 4);
    }

    rt.commit(|w| {
        w.insert_record("day-slice-1".into(), "全天".into(), RecordOrigin::Microphone, 0, DAY_MAR_20, 30_000)?;
        w.set_record_mode("day-slice-1", RecordMode::AllDay)?;
        w.append_transcript("day-slice-1", "讨论季度目标", 0, 2_000, "qwen")
    }).unwrap();
    let g = rt.generation();
    assert_eq!(call_ok(&mut rt, "daily_rollup_control", json!({"action": "get", "date": "2026-03-20"}), DAY_MAR_20 + 5)["canGenerateDailyRollup"], true);
    assert_eq!(rt.generation(), g);
    dispatch_ok(&mut rt, json!({"type": "configure_provider", "deepseekApiKey": "sk-test-rollup-key", "model": "deepseek-flash"}), DAY_MAR_20 + 6);
    assert_eq!(call_ok(&mut rt, "daily_rollup_control", json!({"action": "generate", "date": "2026-03-20", "if_stale": true}), DAY_MAR_20 + 7)["skipped"], false);
    let g_pending = rt.generation();
    assert_eq!(call_ok(&mut rt, "daily_rollup_control", json!({"action": "generate", "date": "2026-03-20", "if_stale": true}), DAY_MAR_20 + 8)["reason"], "already_generating");
    assert_eq!(rt.generation(), g_pending);
    let op_id = rt.pending_mcp_jobs()[0]["operationId"].as_u64().unwrap();
    rt.processing.test_push_completed(ProviderEvent {
        operation_id: op_id,
        record_id: "daily-rollup:2026-03-20".into(),
        result: Ok(ProviderOutput::Chat { text: r#"{"schemaVersion":1,"overview":"今日聚焦。","highlights":[{"text":"里程碑","citations":["[day-slice-1 + S1]"]}]}"#.into() }),
    });
    rt.poll_timers(0, DAY_MAR_20 + 9);
    let g_fresh = rt.generation();
    assert_eq!(call_ok(&mut rt, "daily_rollup_control", json!({"action": "generate", "date": "2026-03-20", "if_stale": true}), DAY_MAR_20 + 10)["reason"], "already_fresh");
    assert_eq!(rt.generation(), g_fresh);
    call_invalid_params(&mut rt, "daily_rollup_control", json!({"action": "get", "date": "2026-03-20", "if_stale": true}), DAY_MAR_20 + 11);
}

#[test]
fn mcp_import_export_and_settings_security_table() {
    const QWEN_SECRET: &str = "sk-qwen-must-stay-hidden-42";
    const DEEPSEEK_SECRET: &str = "sk-deepseek-must-stay-hidden-42";

    let sandbox = Sandbox::new();
    let mut rt = open_utc_runtime(&sandbox.0, NOW);
    let io_dir = sandbox.0.join("io");
    let export_dir = io_dir.join("exports");
    let batch_dir = io_dir.join("batch");
    fs::create_dir_all(&export_dir).unwrap();
    fs::create_dir_all(&batch_dir).unwrap();
    let wav_path = io_dir.join("sample.wav");
    fs::write(&wav_path, make_test_wav_bytes(1600, 16_000)).unwrap();

    let rec_id = call_ok(&mut rt, "import_export", json!({"action": "import_file", "path": wav_path}), NOW)["recordId"].as_str().unwrap().to_string();
    let single_md = export_dir.join("single.md");
    assert_eq!(call_ok(&mut rt, "import_export", json!({"action": "export_workspace_markdown", "record_id": rec_id, "path": single_md}), NOW + 1)["ok"], true);
    assert!(single_md.is_file());
    assert_eq!(call_ok(&mut rt, "import_export", json!({"action": "export_records_markdown", "record_ids": [rec_id], "directory": batch_dir}), NOW + 2)["ok"], true);
    assert_eq!(fs::read_dir(&batch_dir).unwrap().count(), 1);

    let link_wav = io_dir.join("symlink.wav");
    let link_dir = io_dir.join("symlink_dir");
    std::os::unix::fs::symlink(&wav_path, &link_wav).unwrap();
    std::os::unix::fs::symlink(&export_dir, &link_dir).unwrap();
    for bad_call in [
        json!({"action": "import_file", "path": link_wav}),
        json!({"action": "export_workspace_markdown", "record_id": rec_id, "path": link_dir.join("escape.md")}),
        json!({"action": "export_records_markdown", "record_ids": [rec_id], "directory": link_dir}),
    ] {
        call_invalid_params(&mut rt, "import_export", bad_call, NOW + 3);
    }

    let mut bad_paths = vec![
        "relative/file.wav".to_string(), "/tmp/../etc/passwd".into(), "/tmp/bad\0null.md".into(),
        "/tmp/bad\nnewline.md".into(), "/etc/passwd".into(), "/System/Library/CoreServices/SystemVersion.plist".into(),
        "/usr/bin/env".into(), "/bin/sh".into(), "/sbin/mount".into(), "/Library/Preferences/test.md".into(),
    ];
    if let Some(h) = std::env::var_os("HOME").map(PathBuf::from) {
        for sub in [".private_keys/secret.pem", ".ssh/id_ed25519", ".aws/credentials", ".gnupg/secring.gpg", "Library/Keychains/login.keychain-db", "Archive/frozen.md"] {
            bad_paths.push(h.join(sub).to_string_lossy().into_owned());
        }
    }
    for bad in bad_paths {
        call_invalid_params(&mut rt, "import_export", json!({"action": "import_file", "path": bad}), NOW + 4);
    }

    let real_home = sandbox.0.join("real_home");
    for sub in [".ssh", ".private_keys", "Library/Keychains", "Archive", "notes"] {
        fs::create_dir_all(real_home.join(sub)).unwrap();
    }
    for (rel, body) in [(".ssh/id_ed25519", b"s".as_slice()), (".private_keys/key.pem", b"s"), ("Library/Keychains/login.keychain-db", b"s"), ("Archive/frozen.md", b"a")] {
        fs::write(real_home.join(rel), body).unwrap();
    }
    let ok_wav = real_home.join("notes/ok.wav");
    fs::write(&ok_wav, make_test_wav_bytes(1600, 16_000)).unwrap();
    let symlink_home = sandbox.0.join("symlink_home");
    std::os::unix::fs::symlink(&real_home, &symlink_home).unwrap();
    let canon_home = fs::canonicalize(&real_home).unwrap();
    for sensitive in [".ssh/id_ed25519", ".private_keys/key.pem", "Library/Keychains/login.keychain-db", "Archive/frozen.md"] {
        let err = crate::mcp_surface::validate_import_file_path_for_home(&canon_home.join(sensitive).to_string_lossy(), &symlink_home).unwrap_err();
        assert_eq!(err.code, -32602);
    }
    assert!(crate::mcp_surface::validate_import_file_path_for_home(&fs::canonicalize(&ok_wav).unwrap().to_string_lossy(), &symlink_home).is_ok());
    #[cfg(target_os = "macos")]
    if let Ok(rel) = canon_home.strip_prefix("/private/var/folders") {
        let alias_home = PathBuf::from("/var/folders").join(rel);
        assert_eq!(crate::mcp_surface::validate_import_file_path_for_home(&canon_home.join(".ssh/id_ed25519").to_string_lossy(), &alias_home).unwrap_err().code, -32602);
    }

    // configure_settings domain matrix & secret blocking.
    dispatch_ok(&mut rt, json!({"type": "configure_provider", "apiKey": QWEN_SECRET, "deepseekApiKey": DEEPSEEK_SECRET, "model": "deepseek-flash", "minutesVocabulary": ["Koe", "Antigravity"]}), NOW + 5);
    for bad in [
        json!({"domain": "provider", "api_key": "sk-hack", "model": "deepseek-flash"}),
        json!({"domain": "provider", "deepseek_api_key": "sk-hack"}),
        json!({"domain": "provider", "doubao_api_key": "fixture"}),
        json!({"domain": "provider", "clear_doubao_api_key": true}),
        json!({"domain": "provider", "clear_credential": "qwen"}),
        json!({"domain": "provider"}),
    ] {
        call_invalid_params(&mut rt, "configure_settings", bad, NOW + 6);
    }
    let prov = call_ok(&mut rt, "configure_settings", json!({"domain": "provider", "enable_thinking": true}), NOW + 7);
    assert_eq!(prov["provider"]["model"], "deepseek-flash");
    assert_eq!((prov["provider"]["enableThinking"].as_bool(), prov["provider"]["qwenConfigured"].as_bool(), prov["provider"]["deepseekConfigured"].as_bool()), (Some(true), Some(true), Some(true)));
    assert!(!prov.to_string().contains(QWEN_SECRET) && !prov.to_string().contains(DEEPSEEK_SECRET));
    assert_eq!(rt.store_state().provider.minutes_vocabulary, vec!["Koe".to_string(), "Antigravity".to_string()]);
    assert_eq!(call_ok(&mut rt, "configure_settings", json!({"domain": "audio_policy", "policy": "cloud_allowed"}), NOW + 8)["provider"]["meetingAudioPolicy"], "cloud_allowed");
    assert_eq!(call_ok(&mut rt, "configure_settings", json!({"domain": "retention", "days": 14}), NOW + 8)["effectiveDays"], 14);
    assert_eq!(call_ok(&mut rt, "configure_settings", json!({"domain": "speech", "speech_action": "configure", "engine": "cloud"}), NOW + 8)["speech"]["engine"], "cloud");
    let inbox_dir = sandbox.0.join("inbox");
    fs::create_dir_all(&inbox_dir).unwrap();
    assert_eq!(call_ok(&mut rt, "configure_settings", json!({"domain": "inbox_sync", "inbox_action": "configure", "enabled": true, "inbox_dir": inbox_dir}), NOW + 8)["inboxSync"]["enabled"], true);
    assert_eq!(call_ok(&mut rt, "configure_settings", json!({"domain": "inbox_sync", "inbox_action": "poll"}), NOW + 8)["ok"], true);
    for bad_inbox in ["/etc", "  \n  ", " \r\t ", "\0"] {
        call_invalid_params(&mut rt, "configure_settings", json!({"domain": "inbox_sync", "inbox_action": "configure", "enabled": true, "inbox_dir": bad_inbox}), NOW + 9);
    }
    let dji = call_ok(&mut rt, "configure_settings", json!({"domain": "dji", "auto_stereo_on_dual_tx": false, "auto_import": false, "tx_quick_note_sync": false, "primary_tx_slot": 2}), NOW + 9);
    assert_eq!((dji["dji"]["autoStereoOnDualTx"].as_bool(), dji["dji"]["autoImportEnabled"].as_bool(), dji["dji"]["txQuickNoteSyncEnabled"].as_bool(), dji["dji"]["primaryTxSlot"].as_u64()), (Some(false), Some(false), Some(false), Some(2)));
}

#[test]
fn mcp_voice_note_lists_and_filters_one_entry_but_keeps_physical_links() {
    const DAY_MAR_20: u64 = 1_774_003_200;
    use koe_client_services::product_store::{VoiceNoteMember, VoiceNoteMembers};

    let sandbox = Sandbox::new();
    let mut rt = open_utc_runtime(&sandbox.0, DAY_MAR_20);
    let ids = ["part-a", "part-b"];
    let members = ids.iter().zip([0, 10_000]).map(|(id, start_ms)| VoiceNoteMember {
        record_id: (*id).into(),
        start_ms,
        end_ms: start_ms + 10_000,
        file_offset_ms: 0,
    }).collect();
    rt.store.transact_voice_note(
        &ids,
        VoiceNoteMembers::new("reading".into(), 20_000, members, vec![11_000, 12_000]),
        |w| {
            for (id, time) in ids.into_iter().zip([DAY_MAR_20, DAY_MAR_20 + 10]) {
                w.insert_record(id.into(), id.into(), RecordOrigin::ImportedAudio, 0, time, 10_000)?;
                w.set_record_mode(id, RecordMode::QuickNote)?;
                let key = w.begin_analysis(id, AnalysisStage::Transcribing)?;
                w.accept_transcript(&key, id, id, 0, 4_000, "test")?;
                w.finish_transcription(&key)?;
            }
            Ok(())
        },
    ).unwrap();

    let list = call_ok(&mut rt, "list_records", json!({"limit": 1}), DAY_MAR_20);
    assert_eq!(list["total"], 1);
    let row = &list["records"][0];
    assert_eq!(row["id"], "part-a");
    assert_eq!(row["durationMs"], 20_000);
    assert_eq!(row["segmentCount"], 2);
    assert_eq!(row["hasHighlights"], true);
    for (args, count) in [
        (json!({"hasHighlights": true}), 1),
        (json!({"has_highlights": false}), 0),
        (json!({"offset": 1}), 0),
    ] {
        let list = call_ok(&mut rt, "list_records", args, DAY_MAR_20);
        assert_eq!(list["records"].as_array().unwrap().len(), count);
    }
    let page = call_ok(&mut rt, "get_record", json!({
        "record_id": "part-a", "include_segments": true, "segment_offset": 1, "segment_limit": 1
    }), DAY_MAR_20);
    assert_eq!(page["hasHighlights"], true);
    assert_eq!(page["segments"][0]["recordId"], "part-b");
    assert_eq!(page["highlights"][0]["marksMs"], json!([11_000, 12_000]));
    let old = call_ok(&mut rt, "get_record", json!({
        "record_id": "part-b", "include_segments": true
    }), DAY_MAR_20);
    assert_eq!(old["id"], "part-b");
    assert_eq!(old["segments"].as_array().unwrap().len(), 1);
    assert_eq!(old["hasHighlights"], false);

    rt.commit(|w| w.trash_record("part-a", DAY_MAR_20 * 1000)).unwrap();
    let after = call_ok(&mut rt, "list_records", json!({}), DAY_MAR_20);
    assert_eq!(after["total"], 1);
    let fallback = &after["records"][0];
    assert_eq!(fallback["id"], "part-b");
    assert_eq!(fallback["segmentCount"], 1);
    assert_eq!(fallback["createdAtEpochSec"], DAY_MAR_20 + 10);
    assert_eq!(fallback["durationMs"], 20_000);
    assert_eq!(fallback["hasHighlights"], true);
    let all = call_ok(&mut rt, "list_records", json!({"include_trashed": true}), DAY_MAR_20);
    assert_eq!(all["total"], 2);
    let trashed = all["records"].as_array().unwrap().iter()
        .find(|record| record["trashed"] == true).unwrap();
    assert_eq!(trashed["id"], "part-a");
    assert_eq!(trashed["durationMs"], 10_000);
    assert_eq!(trashed["hasHighlights"], false);
}
