use std::fs;
use std::path::PathBuf;

use koe_client_providers::ProviderEvent;
use koe_engine::minutes::parse_meeting_minutes_json;
use koe_engine::product::{
    AllDaySegment, AnalysisStage, CaptureLaneRecord, RecordMode, RecordOrigin,
};
use koe_engine::wav::OpusWave;
use serde_json::{json, Value};

use super::device_bridge_tests::{build_rx_frame, connect_simulated_bean, Sandbox, NOW};
use crate::observability::env::RuntimeEnv;
use crate::processing::credentials::IsolatedCredentials;
use crate::{KoeRuntime, McpToolCallState};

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
        McpToolCallState::Completed(Ok(value)) => value,
        other => panic!("{name} expected Completed(Ok), got {other:?}"),
    }
}

fn call_domain_err(rt: &mut KoeRuntime, name: &str, args: Value, now: u64) -> String {
    match rt.call_mcp_tool_step(name, &args, now).unwrap() {
        McpToolCallState::Completed(Err(err)) => err,
        other => panic!("{name} expected Completed(Err), got {other:?}"),
    }
}

fn call_invalid_params(rt: &mut KoeRuntime, name: &str, args: Value, now: u64) -> String {
    let err = rt
        .call_mcp_tool_step(name, &args, now)
        .expect_err(&format!("{name} with {args} must return -32602"));
    assert_eq!(err.code, -32602, "{name} err={err:?}");
    err.message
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

fn open_utc_runtime(path: &std::path::Path, initial_now: u64) -> KoeRuntime {
    let env = RuntimeEnv::deterministic(initial_now, 42, Some(0));
    KoeRuntime::open_with_env(path, Box::<IsolatedCredentials>::default(), env).unwrap()
}

#[test]
fn mcp_twenty_eight_tools_schema_completeness_and_read_only_classification() {
    let defs = KoeRuntime::mcp_tool_definitions();
    let names: Vec<&str> = defs
        .iter()
        .map(|d| d["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, EXPECTED_28_TOOLS);

    let mut read_only_names = Vec::new();
    for def in &defs {
        let name = def["name"].as_str().unwrap();
        assert!(!def["description"].as_str().unwrap().trim().is_empty());
        assert_eq!(def["inputSchema"]["type"], "object");
        assert_eq!(def["inputSchema"]["additionalProperties"], false);
        assert_eq!(def["annotations"]["openWorldHint"], false);
        let ro = def["annotations"]["readOnlyHint"].as_bool().unwrap();
        assert_eq!(
            KoeRuntime::is_mcp_read_only_tool(name),
            ro,
            "is_mcp_read_only_tool must match readOnlyHint for {name}"
        );
        if ro {
            read_only_names.push(name);
        }
    }
    assert!(!KoeRuntime::is_mcp_read_only_tool("nonexistent_tool"));
    assert_eq!(
        read_only_names,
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

    let cfg_def = defs
        .iter()
        .find(|d| d["name"] == "configure_settings")
        .unwrap();
    let cfg_props = cfg_def["inputSchema"]["properties"].as_object().unwrap();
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
        assert!(
            !cfg_props.contains_key(forbidden),
            "configure_settings schema must never expose {forbidden}"
        );
    }
}

#[test]
fn list_records_filters_by_mode_project_dates_and_returns_enriched_fields() {
    const DAY_JAN_10: u64 = 1_768_032_000;
    const DAY_FEB_15: u64 = 1_771_142_400;
    const DAY_MAR_20: u64 = 1_774_003_200;

    let sandbox = Sandbox::new();
    let mut rt = open_utc_runtime(&sandbox.0, DAY_MAR_20);

    rt.commit(|w| {
        w.insert_record(
            "rec-qn".into(),
            "架构闪记".into(),
            RecordOrigin::Note,
            0,
            DAY_JAN_10,
            0,
        )?;
        w.set_record_mode("rec-qn", RecordMode::QuickNote)?;
        w.set_record_project("rec-qn", Some("Koe"))?;
        w.append_transcript("rec-qn", "快速记录灵感", 0, 1_000, "manual")?;

        w.insert_record(
            "rec-day".into(),
            "全天切片".into(),
            RecordOrigin::Microphone,
            0,
            DAY_FEB_15,
            60_000,
        )?;
        w.group_all_day(
            "rec-day",
            AllDaySegment {
                run_id: "day-run-1".into(),
                ordinal: 3,
            },
        )?;
        w.append_transcript("rec-day", "上午讨论进度", 0, 2_000, "qwen")?;

        w.insert_record(
            "rec-mtg".into(),
            "发布评审会".into(),
            RecordOrigin::Microphone,
            0,
            DAY_MAR_20,
            120_000,
        )?;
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

        w.insert_record(
            "rec-trashed".into(),
            "已删闪记".into(),
            RecordOrigin::Note,
            0,
            DAY_MAR_20,
            0,
        )?;
        w.trash_record("rec-trashed", DAY_MAR_20 * 1000)?;
        Ok(())
    })
    .unwrap();

    let by_mode = call_ok(
        &mut rt,
        "list_records",
        json!({"mode": "all_day"}),
        DAY_MAR_20,
    );
    assert_eq!(by_mode["total"], 1);
    let day_row = &by_mode["records"][0];
    assert_eq!(day_row["id"], "rec-day");
    assert_eq!(day_row["mode"], "all_day");
    assert_eq!(day_row["runId"], "day-run-1");
    assert_eq!(day_row["ordinal"], 3);
    assert_eq!(day_row["isTranscribing"], false);
    assert_eq!(day_row["hasMinutes"], false);
    assert!(day_row["trashedAtMs"].is_null());
    assert!(day_row["expiresAtMs"].is_null());
    assert!(day_row["remainingDays"].is_null());

    let by_project = call_ok(
        &mut rt,
        "list_records",
        json!({"project": "Launch"}),
        DAY_MAR_20,
    );
    assert_eq!(by_project["total"], 1);
    assert_eq!(by_project["records"][0]["id"], "rec-mtg");
    assert_eq!(by_project["records"][0]["project"], "Launch");
    assert_eq!(by_project["records"][0]["hasMinutes"], true);

    let by_date = call_ok(
        &mut rt,
        "list_records",
        json!({"date_from": "2026-01-01", "date_to": "2026-01-31"}),
        DAY_MAR_20,
    );
    assert_eq!(by_date["total"], 1);
    assert_eq!(by_date["records"][0]["id"], "rec-qn");

    let with_trashed = call_ok(
        &mut rt,
        "list_records",
        json!({"include_trashed": true}),
        DAY_MAR_20 + 86_400,
    );
    let trashed_row = with_trashed["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "rec-trashed")
        .unwrap();
    assert_eq!(trashed_row["trashed"], true);
    assert_eq!(trashed_row["trashedAtMs"], DAY_MAR_20 * 1000);
    assert!(trashed_row["expiresAtMs"].as_u64().unwrap() > DAY_MAR_20 * 1000);
    assert_eq!(trashed_row["remainingDays"], 29);

    for bad in [
        json!({"mode": "invalid"}),
        json!({"project": "   "}),
        json!({"date_from": "not-a-date"}),
        json!({"date_to": "2026-02-30"}),
        json!({"date_from": "2026-03-01", "date_to": "2026-02-01"}),
    ] {
        call_invalid_params(&mut rt, "list_records", bad, DAY_MAR_20);
    }
}

#[test]
fn get_workspace_view_covers_all_eleven_views_redacts_secrets_and_bounds_budget() {
    const DAY_MAR_20: u64 = 1_774_003_200;
    const QWEN_SECRET: &str = "sk-qwen-ultra-secret-9988776655";
    const DEEPSEEK_SECRET: &str = "sk-deepseek-ultra-secret-1122334455";

    let sandbox = Sandbox::new();
    let mut rt = open_utc_runtime(&sandbox.0, DAY_MAR_20);

    let cfg_snap: Value = serde_json::from_str(
        &rt.dispatch_json(
            &json!({
                "type": "configure_provider",
                "apiKey": QWEN_SECRET,
                "deepseekApiKey": DEEPSEEK_SECRET,
                "model": "deepseek-flash"
            })
            .to_string(),
            DAY_MAR_20,
        ),
    )
    .unwrap();
    assert!(cfg_snap["error"].is_null(), "{cfg_snap}");

    let qn = call_ok(
        &mut rt,
        "create_note",
        json!({"title": "闪记甲", "text": "核心观察内容"}),
        DAY_MAR_20,
    );
    let qn_id = qn["id"].as_str().unwrap().to_string();
    let _ = call_ok(
        &mut rt,
        "manage_record",
        json!({"record_id": qn_id, "action": "set_project", "project": "Research"}),
        DAY_MAR_20,
    );

    rt.commit(|w| {
        w.insert_record(
            "rec-mtg-view".into(),
            "实时纪要测试".into(),
            RecordOrigin::Microphone,
            0,
            DAY_MAR_20,
            5_000,
        )?;
        w.set_record_mode("rec-mtg-view", RecordMode::Meeting)?;
        w.append_transcript("rec-mtg-view", "会议决定推进二期", 0, 1_000, "qwen")?;

        w.insert_record(
            "rec-day-view".into(),
            "全天切片测试".into(),
            RecordOrigin::Microphone,
            0,
            DAY_MAR_20,
            5_000,
        )?;
        w.set_record_mode("rec-day-view", RecordMode::AllDay)?;
        w.append_transcript("rec-day-view", "全天听记内容", 0, 1_000, "qwen")?;
        Ok(())
    })
    .unwrap();

    let gen_before = rt.generation();
    for view in [
        "overview",
        "quick_note",
        "all_day",
        "live_minutes",
        "capture",
        "playback",
        "settings",
        "trash",
        "ask_history",
        "projects",
        "doctor",
    ] {
        let out = call_ok(&mut rt, "get_workspace_view", json!({"view": view}), DAY_MAR_20);
        assert_eq!(out["view"], view);
        assert_eq!(out["truncated"], false);
        let serialized = out.to_string();
        assert!(
            !serialized.contains(QWEN_SECRET) && !serialized.contains(DEEPSEEK_SECRET),
            "view {view} leaked secret API key!"
        );
        assert!(
            serialized.len() <= 1_200_000,
            "view {view} exceeded 1.2 MiB budget"
        );
    }
    assert_eq!(
        rt.generation(),
        gen_before,
        "read-only get_workspace_view must never bump generation"
    );

    let settings = call_ok(
        &mut rt,
        "get_workspace_view",
        json!({"view": "settings"}),
        DAY_MAR_20,
    );
    assert_eq!(settings["provider"]["credentialState"], "ready");
    assert_eq!(settings["provider"]["deepseekCredentialState"], "ready");
    assert!(settings["speech"].is_object());
    assert!(settings["retention"]["localAudioRetentionDays"].is_u64());
    assert!(settings["inboxSync"].is_object());
    assert!(settings["dji"].is_object());
    assert!(settings["appUpdate"].is_object());
    assert!(settings["audioStorage"].is_object());

    let projects = call_ok(
        &mut rt,
        "get_workspace_view",
        json!({"view": "projects"}),
        DAY_MAR_20,
    );
    assert!(projects["projects"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["name"] == "Research" && p["totalCount"] == 1));

    let all_day_custom = call_ok(
        &mut rt,
        "get_workspace_view",
        json!({"view": "all_day", "date": "2026-01-15"}),
        DAY_MAR_20,
    );
    assert_eq!(all_day_custom["allDay"]["selectedDate"], "2026-01-15");
    assert_eq!(rt.generation(), gen_before);
    assert_eq!(
        rt.snapshot(DAY_MAR_20)["workspaces"]["allDay"]["selectedDate"],
        "2026-03-20"
    );

    let live_mtg = call_ok(
        &mut rt,
        "get_workspace_view",
        json!({"view": "live_minutes", "record_id": "rec-mtg-view"}),
        DAY_MAR_20,
    );
    assert_eq!(live_mtg["liveMinutes"]["selectedRecordId"], "rec-mtg-view");

    call_invalid_params(&mut rt, "get_workspace_view", json!({"view": "nope"}), DAY_MAR_20);
    call_invalid_params(
        &mut rt,
        "get_workspace_view",
        json!({"view": "overview", "date": "2026-03-20"}),
        DAY_MAR_20,
    );
    call_invalid_params(
        &mut rt,
        "get_workspace_view",
        json!({"view": "all_day", "date": "bad-date"}),
        DAY_MAR_20,
    );

    let giant_text = "汉".repeat(550_000);
    let _ = call_ok(
        &mut rt,
        "create_note",
        json!({"title": "超大闪记", "text": format!("{giant_text}\n{giant_text}")}),
        DAY_MAR_20 + 1,
    );
    let bounded = call_ok(
        &mut rt,
        "get_workspace_view",
        json!({"view": "quick_note"}),
        DAY_MAR_20 + 2,
    );
    let bounded_bytes = serde_json::to_vec(&bounded).unwrap().len();
    assert!(
        bounded_bytes <= 1_200_000,
        "get_workspace_view exceeded 1.2 MiB budget: {bounded_bytes}"
    );
    assert_eq!(bounded["truncated"], true);
}

#[test]
fn destructive_confirm_token_blocks_injection_expiry_replay_and_drift() {
    let sandbox = Sandbox::new();
    let mut rt = open_utc_runtime(&sandbox.0, NOW);

    let a = call_ok(&mut rt, "create_note", json!({"title": "记录A", "text": "正文A"}), NOW);
    let b = call_ok(&mut rt, "create_note", json!({"title": "记录B", "text": "正文B"}), NOW + 1);
    let id_a = a["id"].as_str().unwrap().to_string();
    let id_b = b["id"].as_str().unwrap().to_string();

    let err_live = call_domain_err(
        &mut rt,
        "prepare_destructive_action",
        json!({"operation": "purge_record", "record_id": id_a}),
        NOW + 2,
    );
    assert!(err_live.contains("回收站"), "{err_live}");

    let err_empty = call_domain_err(
        &mut rt,
        "prepare_destructive_action",
        json!({"operation": "empty_trash"}),
        NOW + 2,
    );
    assert!(err_empty.contains("空"), "{err_empty}");

    let _ = call_ok(
        &mut rt,
        "manage_record",
        json!({"record_id": id_a, "action": "trash"}),
        NOW + 3,
    );

    call_invalid_params(
        &mut rt,
        "manage_trash",
        json!({"action": "purge_record", "record_id": id_a}),
        NOW + 3,
    );
    call_invalid_params(
        &mut rt,
        "manage_trash",
        json!({"action": "empty_trash"}),
        NOW + 3,
    );

    let err_injected = call_domain_err(
        &mut rt,
        "manage_trash",
        json!({
            "action": "purge_record",
            "record_id": id_a,
            "confirm_token": "koe-confirm-injected-0000"
        }),
        NOW + 3,
    );
    assert!(!err_injected.is_empty());
    assert!(rt.record_header(&id_a).is_some());

    let gen_before = rt.generation();
    let list_res = call_ok(&mut rt, "manage_trash", json!({"action": "list"}), NOW + 4);
    assert_eq!(list_res["count"], 1);
    assert_eq!(list_res["records"][0]["id"], id_a);
    assert_eq!(rt.generation(), gen_before);

    let prep_expired = call_ok(
        &mut rt,
        "prepare_destructive_action",
        json!({"operation": "purge_record", "record_id": id_a, "expected_count": 1}),
        NOW + 5,
    );
    assert_eq!(rt.generation(), gen_before);
    assert_eq!(prep_expired["expiresInSec"], 60);
    assert_eq!(prep_expired["targetCount"], 1);
    let expired_token = prep_expired["confirmToken"].as_str().unwrap().to_string();
    assert!(expired_token.len() >= 32);

    let _ = call_domain_err(
        &mut rt,
        "manage_trash",
        json!({
            "action": "purge_record",
            "record_id": id_a,
            "confirm_token": expired_token
        }),
        NOW + 5 + 61,
    );
    assert!(rt.record_header(&id_a).is_some());

    let prep_wrong_op = call_ok(
        &mut rt,
        "prepare_destructive_action",
        json!({"operation": "purge_record", "record_id": id_a}),
        NOW + 70,
    );
    let wrong_op_token = prep_wrong_op["confirmToken"].as_str().unwrap().to_string();
    let _ = call_domain_err(
        &mut rt,
        "manage_trash",
        json!({"action": "empty_trash", "confirm_token": wrong_op_token}),
        NOW + 75,
    );
    let _ = call_domain_err(
        &mut rt,
        "manage_trash",
        json!({"action": "purge_record", "record_id": id_a, "confirm_token": wrong_op_token}),
        NOW + 76,
    );
    assert!(rt.record_header(&id_a).is_some());

    let prep_drift = call_ok(
        &mut rt,
        "prepare_destructive_action",
        json!({"operation": "empty_trash", "expected_count": 1}),
        NOW + 80,
    );
    let drift_token = prep_drift["confirmToken"].as_str().unwrap().to_string();
    let _ = call_ok(
        &mut rt,
        "manage_record",
        json!({"record_id": id_b, "action": "trash"}),
        NOW + 81,
    );
    let _ = call_domain_err(
        &mut rt,
        "manage_trash",
        json!({"action": "empty_trash", "confirm_token": drift_token}),
        NOW + 82,
    );
    assert!(rt.record_header(&id_a).is_some());
    assert!(rt.record_header(&id_b).is_some());

    let _ = call_domain_err(
        &mut rt,
        "prepare_destructive_action",
        json!({"operation": "empty_trash", "expected_count": 1}),
        NOW + 83,
    );

    let prep_purge = call_ok(
        &mut rt,
        "prepare_destructive_action",
        json!({"operation": "purge_record", "record_id": id_a}),
        NOW + 85,
    );
    let purge_token = prep_purge["confirmToken"].as_str().unwrap().to_string();
    let purged = call_ok(
        &mut rt,
        "manage_trash",
        json!({
            "action": "purge_record",
            "record_id": id_a,
            "confirm_token": purge_token
        }),
        NOW + 85 + 60,
    );
    assert_eq!(purged["ok"], true);
    assert!(rt.record_header(&id_a).is_none());

    let _ = call_domain_err(
        &mut rt,
        "manage_trash",
        json!({
            "action": "purge_record",
            "record_id": id_a,
            "confirm_token": purge_token
        }),
        NOW + 85 + 60,
    );

    let prep_empty = call_ok(
        &mut rt,
        "prepare_destructive_action",
        json!({"operation": "empty_trash", "expected_count": 1}),
        NOW + 150,
    );
    let empty_token = prep_empty["confirmToken"].as_str().unwrap().to_string();
    let emptied = call_ok(
        &mut rt,
        "manage_trash",
        json!({"action": "empty_trash", "confirm_token": empty_token}),
        NOW + 160,
    );
    assert_eq!(emptied["ok"], true);
    assert!(rt.record_header(&id_b).is_none());
}

#[test]
fn capture_control_and_playback_control_validate_and_dispatch() {
    let sandbox = Sandbox::new();
    let mut rt = open_utc_runtime(&sandbox.0, NOW);

    let _ = rt.dispatch_json(
        &json!({
            "type": "sync_app_metadata",
            "version": "2.8.3",
            "build": "21",
            "platform": "macos",
            "supportsSystemAudio": true
        })
        .to_string(),
        NOW,
    );
    let _ = rt.dispatch_json(
        &json!({
            "type": "sync_audio_inputs",
            "inputs": [
                {"id": "mic-1", "name": "Built-in Mic", "transport": "built_in", "isDefault": true}
            ]
        })
        .to_string(),
        NOW,
    );

    let sel = call_ok(
        &mut rt,
        "capture_control",
        json!({"action": "select_source", "source": "input:mic-1"}),
        NOW + 1,
    );
    assert_eq!(sel["ok"], true);

    let sys = call_ok(
        &mut rt,
        "capture_control",
        json!({"action": "set_system_audio", "enabled": true}),
        NOW + 1,
    );
    assert_eq!(sys["capture"]["includeSystemAudio"], true);

    let stop_mic_lanes = |rt: &mut KoeRuntime, now: u64| {
        let mic = rt.snapshot(now)["microphone"].clone();
        if let Some(mic_obj) = mic.as_object() {
            let rec = mic_obj["recordId"].as_str().unwrap().to_string();
            let sess = mic_obj["sessionId"].as_str().unwrap().to_string();
            let epoch = mic_obj["epoch"].as_u64().unwrap();
            for (lane, lane_val) in mic_obj["lanes"].as_object().unwrap() {
                let seq = lane_val["nextSequence"].as_u64().unwrap();
                let _ = rt.dispatch_json(
                    &json!({
                        "type": "microphone_stopped",
                        "recordId": rec,
                        "sessionId": sess,
                        "lane": lane,
                        "sequence": seq,
                        "epoch": epoch
                    })
                    .to_string(),
                    now,
                );
            }
        }
    };

    let started = call_ok(
        &mut rt,
        "capture_control",
        json!({"action": "start_mode", "mode": "live_minutes"}),
        NOW + 2,
    );
    assert_eq!(started["ok"], true);
    assert_eq!(
        rt.snapshot(NOW + 2)["section"],
        "today",
        "ADR 0007: start_mode defaults stay_on_page=true"
    );

    let cancelled = call_ok(
        &mut rt,
        "capture_control",
        json!({"action": "cancel"}),
        NOW + 3,
    );
    assert_eq!(cancelled["ok"], true);
    stop_mic_lanes(&mut rt, NOW + 3);

    let sys_mtg = call_ok(
        &mut rt,
        "capture_control",
        json!({"action": "start_system_meeting"}),
        NOW + 5,
    );
    assert_eq!(sys_mtg["ok"], true);
    assert_eq!(rt.snapshot(NOW + 5)["section"], "today");
    let mic_snap = rt.snapshot(NOW + 5)["microphone"].clone();
    let mic_rec = mic_snap["recordId"].as_str().unwrap().to_string();
    let mic_sess = mic_snap["sessionId"].as_str().unwrap().to_string();
    let _ = rt.dispatch_json(
        &json!({
            "type": "microphone_prepared",
            "recordId": mic_rec,
            "sessionId": mic_sess,
            "epoch": 0,
            "clockNs": 1_000_000_000u64
        })
        .to_string(),
        NOW + 5,
    );
    let _ = rt.dispatch_json(
        &json!({
            "type": "microphone_started",
            "recordId": mic_rec,
            "sessionId": mic_sess,
            "lane": "microphone",
            "sampleRate": 16_000
        })
        .to_string(),
        NOW + 5,
    );
    let _ = rt.dispatch_json(
        &json!({
            "type": "microphone_started",
            "recordId": mic_rec,
            "sessionId": mic_sess,
            "lane": "system",
            "sampleRate": 16_000
        })
        .to_string(),
        NOW + 5,
    );
    let _ = rt.ingest_microphone_pcm(crate::MicrophonePcmChunk {
        record_id: &mic_rec,
        session_id: &mic_sess,
        lane: "microphone",
        sequence: 0,
        samples: &[512i16; 320],
        timing: Some((0, 1_000_000_000)),
        last_projected_now_sec: NOW + 5,
        now: NOW + 5,
    });
    let marked = call_ok(
        &mut rt,
        "capture_control",
        json!({"action": "mark_highlight"}),
        NOW + 6,
    );
    assert_eq!(marked["ok"], true);
    let paused = call_ok(
        &mut rt,
        "capture_control",
        json!({"action": "pause"}),
        NOW + 6,
    );
    assert_eq!(paused["ok"], true);
    let _ = call_ok(&mut rt, "capture_control", json!({"action": "end"}), NOW + 6);
    stop_mic_lanes(&mut rt, NOW + 6);

    let note = call_ok(
        &mut rt,
        "create_note",
        json!({"title": "转会议", "text": "内容"}),
        NOW + 7,
    );
    let note_id = note["id"].as_str().unwrap().to_string();
    let promoted = call_ok(
        &mut rt,
        "capture_control",
        json!({"action": "promote_to_meeting", "record_id": note_id}),
        NOW + 8,
    );
    assert_eq!(promoted["ok"], true);
    assert_eq!(
        rt.record_header(&note_id).unwrap().mode(),
        RecordMode::Meeting
    );

    let key = connect_simulated_bean(&mut rt, "conn-v2", NOW + 8);
    let _ = call_ok(
        &mut rt,
        "capture_control",
        json!({"action": "select_source", "source": "bean"}),
        NOW + 9,
    );
    let _ = call_ok(
        &mut rt,
        "capture_control",
        json!({"action": "start_mode", "mode": "quick_note"}),
        NOW + 10,
    );
    let fid = 7331u32;
    let file_key = [3u8; 32];
    let file_nonce = [1u8; 16];
    let mut plain_key_mat = Vec::with_capacity(46);
    plain_key_mat.extend_from_slice(b"soundcored3200");
    plain_key_mat.extend_from_slice(&file_key);
    let session_nonce = [0x33u8; 16];
    let enc_file_key =
        koe_engine::crypto::DeviceCrypto::aes_ctr_decrypt(&plain_key_mat, &key, &session_nonce)
            .unwrap();
    let mut head_payload = Vec::with_capacity(87);
    head_payload.extend_from_slice(&fid.to_le_bytes());
    head_payload.extend_from_slice(&u32::MAX.to_le_bytes());
    head_payload.extend_from_slice(&file_nonce);
    head_payload.extend_from_slice(&enc_file_key);
    head_payload.extend_from_slice(&session_nonce);
    head_payload.push(0);
    rt.ingest_ble_chunk(&build_rx_frame(0x1A, 0x06, &fid.to_le_bytes()), NOW + 10);
    rt.ingest_ble_chunk(&build_rx_frame(0x1A, 0x07, &head_payload), NOW + 10);
    let _ = call_ok(&mut rt, "capture_control", json!({"action": "pause"}), NOW + 11);
    rt.ingest_ble_chunk(&build_rx_frame(0x18, 0x82, &[2]), NOW + 11);
    let _ = call_ok(&mut rt, "capture_control", json!({"action": "resume"}), NOW + 12);
    let _ = call_ok(&mut rt, "capture_control", json!({"action": "retry_stop"}), NOW + 13);

    call_invalid_params(&mut rt, "capture_control", json!({"action": "start_mode"}), NOW + 14);
    call_invalid_params(
        &mut rt,
        "capture_control",
        json!({"action": "pause", "record_id": note_id}),
        NOW + 14,
    );

    let audio_dir = sandbox.0.join("audio");
    fs::create_dir_all(&audio_dir).unwrap();
    fs::write(audio_dir.join("pb-rec.wav"), make_test_wav_bytes(1600, 16_000)).unwrap();
    fs::write(audio_dir.join("pb-rec-system.wav"), make_test_wav_bytes(1600, 16_000)).unwrap();
    rt.commit(|w| {
        w.insert_record(
            "pb-rec".into(),
            "双轨回放".into(),
            RecordOrigin::Microphone,
            0,
            NOW + 15,
            5_000,
        )?;
        w.set_capture_lanes(
            "pb-rec",
            vec![
                CaptureLaneRecord {
                    lane: "microphone".into(),
                    asset_id: Some("pb-rec".into()),
                    sample_rate: Some(16_000),
                    duration_ms: 5_000,
                    interruption: None,
                    timeline: Vec::new(),
                },
                CaptureLaneRecord {
                    lane: "system".into(),
                    asset_id: Some("pb-rec-system".into()),
                    sample_rate: Some(16_000),
                    duration_ms: 5_000,
                    interruption: None,
                    timeline: Vec::new(),
                },
            ],
        )?;
        Ok(())
    })
    .unwrap();
    let _ = call_ok(
        &mut rt,
        "ui_control",
        json!({"action": "select_record", "record_id": "pb-rec"}),
        NOW + 16,
    );
    let sought = call_ok(
        &mut rt,
        "playback_control",
        json!({"action": "seek", "position_ms": 1200}),
        NOW + 17,
    );
    assert_eq!(sought["playback"]["positionMs"], 1200);
    let playing = call_ok(&mut rt, "playback_control", json!({"action": "play"}), NOW + 18);
    assert_eq!(playing["playback"]["isPlaying"], true);
    let lane = call_ok(
        &mut rt,
        "playback_control",
        json!({"action": "select_lane", "lane": "system"}),
        NOW + 19,
    );
    assert_eq!(lane["playback"]["lane"], "system");
    let mic_lane = call_ok(
        &mut rt,
        "playback_control",
        json!({"action": "select_lane", "lane": "microphone"}),
        NOW + 19,
    );
    assert_eq!(mic_lane["playback"]["lane"], "microphone");
    let paused = call_ok(&mut rt, "playback_control", json!({"action": "pause"}), NOW + 20);
    assert_eq!(paused["playback"]["isPlaying"], false);

    call_invalid_params(&mut rt, "playback_control", json!({"action": "seek"}), NOW + 21);
    call_invalid_params(
        &mut rt,
        "playback_control",
        json!({"action": "select_lane", "lane": "bogus"}),
        NOW + 21,
    );
}

#[test]
fn batch_manage_records_and_daily_rollup_control_work_and_respect_if_stale() {
    const DAY_MAR_20: u64 = 1_774_003_200;
    let sandbox = Sandbox::new();
    let mut rt = open_utc_runtime(&sandbox.0, DAY_MAR_20);

    let r1 = call_ok(&mut rt, "create_note", json!({"title": "批量1", "text": "文本1"}), DAY_MAR_20);
    let r2 = call_ok(&mut rt, "create_note", json!({"title": "批量2", "text": "文本2"}), DAY_MAR_20 + 1);
    let id1 = r1["id"].as_str().unwrap().to_string();
    let id2 = r2["id"].as_str().unwrap().to_string();

    let _ = call_ok(
        &mut rt,
        "batch_manage_records",
        json!({"record_ids": [id1, id2], "action": "set_project", "project": "Q4"}),
        DAY_MAR_20 + 2,
    );
    assert_eq!(rt.record_header(&id1).unwrap().project(), Some("Q4"));
    assert_eq!(rt.record_header(&id2).unwrap().project(), Some("Q4"));

    let _ = call_ok(
        &mut rt,
        "batch_manage_records",
        json!({"record_ids": [id1, id2], "action": "archive"}),
        DAY_MAR_20 + 3,
    );
    assert!(rt.record_header(&id1).unwrap().is_archived());
    let _ = call_ok(
        &mut rt,
        "batch_manage_records",
        json!({"record_ids": [id1, id2], "action": "unarchive"}),
        DAY_MAR_20 + 4,
    );
    let _ = call_ok(
        &mut rt,
        "batch_manage_records",
        json!({"record_ids": [id1, id2], "action": "trash"}),
        DAY_MAR_20 + 5,
    );
    assert!(rt.record_header(&id1).unwrap().is_trashed());
    let _ = call_ok(
        &mut rt,
        "batch_manage_records",
        json!({"record_ids": [id1, id2], "action": "restore"}),
        DAY_MAR_20 + 6,
    );
    assert!(rt.record_header(&id1).unwrap().is_live());

    call_invalid_params(
        &mut rt,
        "batch_manage_records",
        json!({"record_ids": [], "action": "archive"}),
        DAY_MAR_20 + 7,
    );
    call_invalid_params(
        &mut rt,
        "batch_manage_records",
        json!({"record_ids": [id1], "action": "archive", "project": "X"}),
        DAY_MAR_20 + 7,
    );

    rt.commit(|w| {
        w.insert_record(
            "day-slice-1".into(),
            "上午全天切片".into(),
            RecordOrigin::Microphone,
            0,
            DAY_MAR_20,
            30_000,
        )?;
        w.set_record_mode("day-slice-1", RecordMode::AllDay)?;
        w.append_transcript("day-slice-1", "讨论季度目标和里程碑", 0, 2_000, "qwen")?;
        Ok(())
    })
    .unwrap();

    let gen_before = rt.generation();
    let got = call_ok(
        &mut rt,
        "daily_rollup_control",
        json!({"action": "get", "date": "2026-03-20"}),
        DAY_MAR_20 + 8,
    );
    assert_eq!(got["date"], "2026-03-20");
    assert_eq!(got["canGenerateDailyRollup"], true);
    assert_eq!(rt.generation(), gen_before);

    let _ = rt.dispatch_json(
        &json!({
            "type": "configure_provider",
            "deepseekApiKey": "sk-test-rollup-key",
            "model": "deepseek-flash"
        })
        .to_string(),
        DAY_MAR_20 + 9,
    );

    let generated = call_ok(
        &mut rt,
        "daily_rollup_control",
        json!({"action": "generate", "date": "2026-03-20", "if_stale": true}),
        DAY_MAR_20 + 10,
    );
    assert_eq!(generated["skipped"], false);

    let gen_while_pending = rt.generation();
    let skipped_pending = call_ok(
        &mut rt,
        "daily_rollup_control",
        json!({"action": "generate", "date": "2026-03-20", "if_stale": true}),
        DAY_MAR_20 + 11,
    );
    assert_eq!(skipped_pending["skipped"], true);
    assert_eq!(skipped_pending["reason"], "already_generating");
    assert_eq!(rt.generation(), gen_while_pending);

    let op_id = rt.pending_mcp_jobs()[0]["operationId"].as_u64().unwrap();
    rt.processing.test_push_completed(ProviderEvent {
        operation_id: op_id,
        record_id: "daily-rollup:2026-03-20".into(),
        result: Ok(koe_client_providers::ProviderOutput::Chat {
            text: r#"{"schemaVersion":1,"overview":"今日聚焦季度目标。","highlights":[{"text":"确定季度里程碑","citations":["[day-slice-1 + S1]"]}]}"#.into(),
        }),
    });
    rt.poll_timers(0, DAY_MAR_20 + 12);

    let gen_after_fresh = rt.generation();
    let skipped_fresh = call_ok(
        &mut rt,
        "daily_rollup_control",
        json!({"action": "generate", "date": "2026-03-20", "if_stale": true}),
        DAY_MAR_20 + 13,
    );
    assert_eq!(skipped_fresh["skipped"], true);
    assert_eq!(skipped_fresh["reason"], "already_fresh");
    assert_eq!(rt.generation(), gen_after_fresh);

    call_invalid_params(
        &mut rt,
        "daily_rollup_control",
        json!({"action": "get", "date": "2026-03-20", "if_stale": true}),
        DAY_MAR_20 + 14,
    );
}

#[test]
fn import_export_round_trips_and_enforces_path_security_boundary() {
    let sandbox = Sandbox::new();
    let mut rt = open_utc_runtime(&sandbox.0, NOW);

    let io_dir = sandbox.0.join("io");
    let export_dir = io_dir.join("exports");
    fs::create_dir_all(&export_dir).unwrap();
    let wav_path = io_dir.join("sample.wav");
    fs::write(&wav_path, make_test_wav_bytes(1600, 16_000)).unwrap();

    let imported = call_ok(
        &mut rt,
        "import_export",
        json!({"action": "import_file", "path": wav_path}),
        NOW,
    );
    assert_eq!(imported["ok"], true);
    let rec_id = imported["recordId"].as_str().unwrap().to_string();

    let single_md = export_dir.join("single.md");
    let exp_single = call_ok(
        &mut rt,
        "import_export",
        json!({
            "action": "export_workspace_markdown",
            "record_id": rec_id,
            "path": single_md
        }),
        NOW + 1,
    );
    assert_eq!(exp_single["ok"], true);
    assert!(single_md.is_file());

    let batch_dir = io_dir.join("batch_exports");
    fs::create_dir_all(&batch_dir).unwrap();
    let exp_batch = call_ok(
        &mut rt,
        "import_export",
        json!({
            "action": "export_records_markdown",
            "record_ids": [rec_id],
            "directory": batch_dir
        }),
        NOW + 2,
    );
    assert_eq!(exp_batch["ok"], true);
    assert_eq!(fs::read_dir(&batch_dir).unwrap().count(), 1);

    let link_target = io_dir.join("symlink.wav");
    std::os::unix::fs::symlink(&wav_path, &link_target).unwrap();
    let link_dir = io_dir.join("symlink_dir");
    std::os::unix::fs::symlink(&export_dir, &link_dir).unwrap();

    call_invalid_params(
        &mut rt,
        "import_export",
        json!({"action": "import_file", "path": link_target}),
        NOW + 3,
    );
    call_invalid_params(
        &mut rt,
        "import_export",
        json!({
            "action": "export_workspace_markdown",
            "record_id": rec_id,
            "path": link_dir.join("escape.md")
        }),
        NOW + 3,
    );
    call_invalid_params(
        &mut rt,
        "import_export",
        json!({
            "action": "export_records_markdown",
            "record_ids": [rec_id],
            "directory": link_dir
        }),
        NOW + 3,
    );

    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut bad_paths = vec![
        "relative/file.wav".to_string(),
        "/tmp/../etc/passwd".to_string(),
        "/tmp/bad\0null.md".to_string(),
        "/tmp/bad\nnewline.md".to_string(),
        "/etc/passwd".to_string(),
        "/System/Library/CoreServices/SystemVersion.plist".to_string(),
        "/usr/bin/env".to_string(),
        "/bin/sh".to_string(),
        "/sbin/mount".to_string(),
        "/Library/Preferences/test.md".to_string(),
    ];
    if let Some(h) = home {
        for sub in [
            ".private_keys/secret.pem",
            ".ssh/id_ed25519",
            ".aws/credentials",
            ".gnupg/secring.gpg",
            "Library/Keychains/login.keychain-db",
            "Archive/frozen.md",
        ] {
            bad_paths.push(h.join(sub).to_string_lossy().into_owned());
        }
    }
    for bad in bad_paths {
        call_invalid_params(
            &mut rt,
            "import_export",
            json!({"action": "import_file", "path": bad}),
            NOW + 4,
        );
    }

    let real_home = sandbox.0.join("real_home");
    fs::create_dir_all(real_home.join(".ssh")).unwrap();
    fs::create_dir_all(real_home.join(".private_keys")).unwrap();
    fs::create_dir_all(real_home.join("Library/Keychains")).unwrap();
    fs::create_dir_all(real_home.join("Archive")).unwrap();
    fs::create_dir_all(real_home.join("notes")).unwrap();
    fs::write(real_home.join(".ssh/id_ed25519"), b"secret").unwrap();
    fs::write(real_home.join(".private_keys/key.pem"), b"secret").unwrap();
    fs::write(real_home.join("Library/Keychains/login.keychain-db"), b"secret").unwrap();
    fs::write(real_home.join("Archive/frozen.md"), b"archive").unwrap();
    let allowed_note = real_home.join("notes/ok.wav");
    fs::write(&allowed_note, make_test_wav_bytes(1600, 16_000)).unwrap();

    let symlink_home = sandbox.0.join("symlink_home");
    std::os::unix::fs::symlink(&real_home, &symlink_home).unwrap();
    let canonical_real_home = fs::canonicalize(&real_home).unwrap();
    for sensitive in [
        ".ssh/id_ed25519",
        ".private_keys/key.pem",
        "Library/Keychains/login.keychain-db",
        "Archive/frozen.md",
    ] {
        let canonical_target = canonical_real_home.join(sensitive);
        let err = crate::mcp_surface::validate_import_file_path_for_home(
            &canonical_target.to_string_lossy(),
            &symlink_home,
        )
        .expect_err(&format!(
            "canonicalized sensitive path {} under symlinked HOME must be rejected",
            canonical_target.display()
        ));
        assert_eq!(err.code, -32602);
    }
    let canonical_allowed = fs::canonicalize(&allowed_note).unwrap();
    assert!(crate::mcp_surface::validate_import_file_path_for_home(
        &canonical_allowed.to_string_lossy(),
        &symlink_home,
    )
    .is_ok());

    #[cfg(target_os = "macos")]
    {
        if let Ok(rel_under_private) = canonical_real_home.strip_prefix("/private/var/folders") {
            let var_folders_home = PathBuf::from("/var/folders").join(rel_under_private);
            let target = canonical_real_home.join(".ssh/id_ed25519");
            let err = crate::mcp_surface::validate_import_file_path_for_home(
                &target.to_string_lossy(),
                &var_folders_home,
            )
            .expect_err("canonical /private/var/folders path must be rejected when HOME uses /var/folders");
            assert_eq!(err.code, -32602);
        }
    }
}

#[test]
fn configure_settings_updates_non_secret_domains_and_blocks_secrets() {
    const QWEN_SECRET: &str = "sk-qwen-must-stay-hidden-42";
    const DEEPSEEK_SECRET: &str = "sk-deepseek-must-stay-hidden-42";

    let sandbox = Sandbox::new();
    let mut rt = open_utc_runtime(&sandbox.0, NOW);

    let _ = rt.dispatch_json(
        &json!({
            "type": "configure_provider",
            "apiKey": QWEN_SECRET,
            "deepseekApiKey": DEEPSEEK_SECRET,
            "model": "deepseek-flash",
            "minutesVocabulary": ["Koe", "Antigravity"]
        })
        .to_string(),
        NOW,
    );

    for bad in [
        json!({"domain": "provider", "api_key": "sk-hack", "model": "deepseek-flash"}),
        json!({"domain": "provider", "deepseek_api_key": "sk-hack"}),
        json!({"domain": "provider", "doubao_api_key": "fixture"}),
        json!({"domain": "provider", "clear_doubao_api_key": true}),
        json!({"domain": "provider", "clear_credential": "qwen"}),
        json!({"domain": "provider"}),
    ] {
        call_invalid_params(&mut rt, "configure_settings", bad, NOW + 1);
    }

    let prov = call_ok(
        &mut rt,
        "configure_settings",
        json!({"domain": "provider", "enable_thinking": true}),
        NOW + 2,
    );
    assert_eq!(prov["provider"]["enableThinking"], true);
    assert_eq!(prov["provider"]["model"], "deepseek-flash");
    assert_eq!(prov["provider"]["qwenConfigured"], true);
    assert_eq!(prov["provider"]["deepseekConfigured"], true);
    assert!(!prov.to_string().contains(QWEN_SECRET));
    assert!(!prov.to_string().contains(DEEPSEEK_SECRET));
    assert_eq!(
        rt.store_state().provider.minutes_vocabulary,
        vec!["Koe".to_string(), "Antigravity".to_string()]
    );

    let policy = call_ok(
        &mut rt,
        "configure_settings",
        json!({"domain": "audio_policy", "policy": "cloud_allowed"}),
        NOW + 3,
    );
    assert_eq!(policy["provider"]["meetingAudioPolicy"], "cloud_allowed");

    let ret = call_ok(
        &mut rt,
        "configure_settings",
        json!({"domain": "retention", "days": 14}),
        NOW + 4,
    );
    assert_eq!(ret["effectiveDays"], 14);

    let speech = call_ok(
        &mut rt,
        "configure_settings",
        json!({"domain": "speech", "speech_action": "configure", "engine": "cloud"}),
        NOW + 5,
    );
    assert_eq!(speech["speech"]["engine"], "cloud");

    let inbox_dir = sandbox.0.join("inbox");
    fs::create_dir_all(&inbox_dir).unwrap();
    let inbox = call_ok(
        &mut rt,
        "configure_settings",
        json!({
            "domain": "inbox_sync",
            "inbox_action": "configure",
            "enabled": true,
            "inbox_dir": inbox_dir
        }),
        NOW + 6,
    );
    assert_eq!(inbox["inboxSync"]["enabled"], true);

    let polled = call_ok(
        &mut rt,
        "configure_settings",
        json!({"domain": "inbox_sync", "inbox_action": "poll"}),
        NOW + 7,
    );
    assert_eq!(polled["ok"], true);

    for bad_inbox in ["/etc", "  \n  ", " \r\t ", "\0"] {
        call_invalid_params(
            &mut rt,
            "configure_settings",
            json!({
                "domain": "inbox_sync",
                "inbox_action": "configure",
                "enabled": true,
                "inbox_dir": bad_inbox
            }),
            NOW + 8,
        );
    }

    let dji = call_ok(
        &mut rt,
        "configure_settings",
        json!({
            "domain": "dji",
            "auto_stereo_on_dual_tx": false,
            "auto_import": false,
            "tx_quick_note_sync": false,
            "primary_tx_slot": 2
        }),
        NOW + 9,
    );
    assert_eq!(dji["dji"]["autoStereoOnDualTx"], false);
    assert_eq!(dji["dji"]["autoImportEnabled"], false);
    assert_eq!(dji["dji"]["txQuickNoteSyncEnabled"], false);
    assert_eq!(dji["dji"]["primaryTxSlot"], 2);
}

#[test]
fn dji_control_requires_mcp_confirm_token_and_blocks_internal_token_bypass() {
    let sandbox = Sandbox::new();
    let mut rt = open_utc_runtime(&sandbox.0, NOW);

    let _ = call_ok(
        &mut rt,
        "configure_settings",
        json!({"domain": "dji", "auto_import": false}),
        NOW,
    );

    let mount_dir = sandbox.0.join("dji_vol");
    let rec_dir = mount_dir.join("DJI_Audio_001");
    fs::create_dir_all(&rec_dir).unwrap();
    let rel_wav = "DJI_Audio_001/DJI_01_20260320_100000.WAV";
    let wav_full = mount_dir.join(rel_wav);
    fs::write(&wav_full, make_test_wav_bytes(3200, 16_000)).unwrap();

    let mounted_snap: Value = serde_json::from_str(
        &rt.dispatch_json(
            &json!({
                "type": "dji_volumes_changed",
                "volumes": [{
                    "volumeId": "vol-dji-1",
                    "label": "DJI_MIC_MINI",
                    "mountPath": mount_dir,
                    "isRemovable": true,
                    "relativeWavPaths": [rel_wav]
                }]
            })
            .to_string(),
            NOW + 1,
        ),
    )
    .unwrap();
    assert!(mounted_snap["error"].is_null(), "{mounted_snap}");
    let raw_internal_token = mounted_snap["dji"]["volumes"][0]["cleanConfirmToken"]
        .as_str()
        .unwrap()
        .to_string();

    let remembered = call_ok(
        &mut rt,
        "dji_control",
        json!({"action": "remember_volume", "volume_id": "vol-dji-1"}),
        NOW + 2,
    );
    assert_eq!(remembered["dji"]["volumes"][0]["remembered"], true);
    assert!(
        remembered["dji"]["volumes"][0]
            .get("cleanConfirmToken")
            .is_none(),
        "MCP views must not leak internal DJI cleanConfirmToken"
    );

    let _ = call_ok(
        &mut rt,
        "dji_control",
        json!({"action": "import_volume", "volume_id": "vol-dji-1"}),
        NOW + 3,
    );
    for step in 0..100 {
        rt.poll_timers(25, NOW + 4 + step);
        if rt.snapshot(NOW + 4 + step)["dji"]["volumes"][0]["importedCount"]
            .as_u64()
            .unwrap_or(0)
            >= 1
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        rt.snapshot(NOW + 110)["dji"]["volumes"][0]["importedCount"],
        1
    );

    call_invalid_params(
        &mut rt,
        "dji_control",
        json!({"action": "clean_verified_volume", "volume_id": "vol-dji-1"}),
        NOW + 111,
    );

    let _ = call_domain_err(
        &mut rt,
        "dji_control",
        json!({
            "action": "clean_verified_volume",
            "volume_id": "vol-dji-1",
            "expected_count": 1,
            "confirm_token": raw_internal_token
        }),
        NOW + 112,
    );
    assert!(wav_full.exists(), "raw internal DJI token must not bypass MCP confirm_token");

    let prep = call_ok(
        &mut rt,
        "prepare_destructive_action",
        json!({
            "operation": "clean_verified_volume",
            "volume_id": "vol-dji-1",
            "expected_count": 1
        }),
        NOW + 113,
    );
    let mcp_token = prep["confirmToken"].as_str().unwrap().to_string();
    assert_eq!(prep["targetCount"], 1);

    call_invalid_params(
        &mut rt,
        "dji_control",
        json!({
            "action": "clean_verified_volume",
            "volume_id": "vol-dji-1",
            "expected_count": 0,
            "confirm_token": mcp_token
        }),
        NOW + 114,
    );

    let cleaned = call_ok(
        &mut rt,
        "dji_control",
        json!({
            "action": "clean_verified_volume",
            "volume_id": "vol-dji-1",
            "expected_count": 1,
            "confirm_token": mcp_token
        }),
        NOW + 114,
    );
    assert_eq!(cleaned["ok"], true);
    assert!(!wav_full.exists(), "verified WAV should be cleaned after valid two-step token");

    let _ = call_domain_err(
        &mut rt,
        "dji_control",
        json!({
            "action": "clean_verified_volume",
            "volume_id": "vol-dji-1",
            "confirm_token": mcp_token
        }),
        NOW + 115,
    );
}

#[test]
fn ui_control_navigates_all_sections_and_projects_window_requests() {
    let sandbox = Sandbox::new();
    let mut rt = open_utc_runtime(&sandbox.0, NOW);

    let note = call_ok(
        &mut rt,
        "create_note",
        json!({"title": "界面测试", "text": "第一段内容"}),
        NOW,
    );
    let rec_id = note["id"].as_str().unwrap().to_string();

    for (section, expected_page) in [
        ("records", "records"),
        ("tasks", "tasks"),
        ("ask", "ask"),
        ("settings", "settings"),
        ("trash", "trash"),
        ("quick_note", "notes"),
        ("all_day", "all_day"),
        ("live_minutes", "live_minutes"),
        ("today", "today"),
    ] {
        let nav = call_ok(
            &mut rt,
            "ui_control",
            json!({"action": "navigate", "section": section}),
            NOW + 1,
        );
        assert_eq!(nav["page"], expected_page);
    }

    let back = call_ok(&mut rt, "ui_control", json!({"action": "back"}), NOW + 2);
    assert_eq!(back["page"], "live_minutes");

    let sel = call_ok(
        &mut rt,
        "ui_control",
        json!({"action": "select_record", "record_id": rec_id}),
        NOW + 3,
    );
    assert_eq!(sel["selectedRecordId"], rec_id);

    let src = call_ok(
        &mut rt,
        "ui_control",
        json!({"action": "open_source", "record_id": rec_id, "segment_id": "S1"}),
        NOW + 4,
    );
    assert_eq!(src["focusSegmentId"], "S1");

    let _ = call_ok(
        &mut rt,
        "ui_control",
        json!({"action": "select_all_day_date", "date": "2026-03-20"}),
        NOW + 5,
    );
    let _ = call_ok(
        &mut rt,
        "ui_control",
        json!({"action": "select_quick_note", "record_id": rec_id}),
        NOW + 6,
    );
    let _ = call_ok(
        &mut rt,
        "ui_control",
        json!({"action": "select_live_minutes", "record_id": null}),
        NOW + 6,
    );
    let _ = call_ok(
        &mut rt,
        "ui_control",
        json!({"action": "search_records", "query": "第一段", "limit": 10}),
        NOW + 7,
    );
    let _ = call_ok(
        &mut rt,
        "ui_control",
        json!({"action": "set_record_window", "window_days": 30}),
        NOW + 8,
    );
    let _ = call_ok(
        &mut rt,
        "ui_control",
        json!({"action": "set_ask_scope", "scope": "record", "record_id": rec_id}),
        NOW + 9,
    );
    let _ = call_ok(&mut rt, "ui_control", json!({"action": "clear_error"}), NOW + 10);

    let gen_before_status = rt.generation();
    let status0 = call_ok(
        &mut rt,
        "ui_control",
        json!({"action": "window", "window_action": "status"}),
        NOW + 11,
    );
    assert_eq!(status0["windowAction"], "status");
    assert_eq!(status0["windowRequestSeq"], 0);
    assert!(status0["lastWindowAction"].is_null());
    assert_eq!(rt.generation(), gen_before_status);

    for (idx, action) in ["show", "hide", "focus"].iter().enumerate() {
        let seq = (idx + 1) as u64;
        let g0 = rt.generation();
        let res = call_ok(
            &mut rt,
            "ui_control",
            json!({"action": "window", "window_action": action}),
            NOW + 12 + seq,
        );
        assert_eq!(res["windowAction"], *action);
        assert_eq!(res["lastWindowAction"], *action);
        assert_eq!(res["windowRequestSeq"], seq);
        assert_eq!(rt.generation(), g0 + 1);
        let snap = rt.snapshot(NOW + 12 + seq);
        assert_eq!(snap["lifecycle"]["windowRequestSeq"], seq);
        assert_eq!(snap["lifecycle"]["windowRequestAction"], *action);
    }

    let g_status = rt.generation();
    let status1 = call_ok(
        &mut rt,
        "ui_control",
        json!({"action": "window", "window_action": "status"}),
        NOW + 20,
    );
    assert_eq!(status1["windowRequestSeq"], 3);
    assert_eq!(status1["lastWindowAction"], "focus");
    assert_eq!(rt.generation(), g_status);

    call_invalid_params(
        &mut rt,
        "ui_control",
        json!({"action": "window", "window_action": "minimize"}),
        NOW + 21,
    );
    call_invalid_params(
        &mut rt,
        "ui_control",
        json!({"action": "navigate", "section": "unknown"}),
        NOW + 21,
    );
}

#[test]
fn get_workspace_view_live_minutes_rejects_other_meeting_during_active_capture() {
    let sandbox = Sandbox::new();
    let mut rt = open_utc_runtime(&sandbox.0, NOW);

    let _ = rt.dispatch_json(
        &json!({
            "type": "sync_app_metadata",
            "version": "2.8.3",
            "build": "21",
            "platform": "macos",
            "supportsSystemAudio": true
        })
        .to_string(),
        NOW,
    );
    let _ = rt.dispatch_json(
        &json!({
            "type": "sync_audio_inputs",
            "inputs": [
                {"id": "mic-1", "name": "Built-in Mic", "transport": "built_in", "isDefault": true}
            ]
        })
        .to_string(),
        NOW,
    );
    let _ = call_ok(
        &mut rt,
        "capture_control",
        json!({"action": "select_source", "source": "input:mic-1"}),
        NOW + 1,
    );

    rt.commit(|w| {
        w.insert_record(
            "rec-past-meeting".into(),
            "历史评审会".into(),
            RecordOrigin::Microphone,
            0,
            NOW,
            60_000,
        )?;
        w.set_record_mode("rec-past-meeting", RecordMode::Meeting)?;
        w.append_transcript("rec-past-meeting", "历史会议结论", 0, 2_000, "qwen")?;

        w.insert_record(
            "rec-qn-other".into(),
            "普通闪记".into(),
            RecordOrigin::Note,
            0,
            NOW,
            0,
        )?;
        w.set_record_mode("rec-qn-other", RecordMode::QuickNote)?;
        Ok(())
    })
    .unwrap();

    let idle_view = call_ok(
        &mut rt,
        "get_workspace_view",
        json!({"view": "live_minutes", "record_id": "rec-past-meeting"}),
        NOW + 2,
    );
    assert_eq!(idle_view["liveMinutes"]["isActive"], false);
    assert_eq!(
        idle_view["liveMinutes"]["selectedRecordId"],
        "rec-past-meeting"
    );

    let started = call_ok(
        &mut rt,
        "capture_control",
        json!({"action": "start_mode", "mode": "live_minutes"}),
        NOW + 3,
    );
    assert_eq!(started["ok"], true);

    let active_default = call_ok(
        &mut rt,
        "get_workspace_view",
        json!({"view": "live_minutes"}),
        NOW + 4,
    );
    assert_eq!(active_default["liveMinutes"]["isActive"], true);
    let active_id = active_default["liveMinutes"]["activeRecordId"]
        .as_str()
        .expect("active live_minutes capture must expose activeRecordId")
        .to_string();
    assert_ne!(active_id, "rec-past-meeting");
    assert_eq!(active_default["liveMinutes"]["selectedRecordId"], active_id);

    let gen_before = rt.generation();
    let other_err = call_domain_err(
        &mut rt,
        "get_workspace_view",
        json!({"view": "live_minutes", "record_id": "rec-past-meeting"}),
        NOW + 4,
    );
    assert!(
        other_err.contains("实时纪要采集") && other_err.contains("get_record"),
        "unexpected error: {other_err}"
    );
    assert_eq!(rt.generation(), gen_before);

    let active_by_id = call_ok(
        &mut rt,
        "get_workspace_view",
        json!({"view": "live_minutes", "record_id": active_id}),
        NOW + 4,
    );
    assert_eq!(active_by_id["liveMinutes"]["isActive"], true);
    assert_eq!(active_by_id["liveMinutes"]["selectedRecordId"], active_id);
    assert_eq!(rt.generation(), gen_before);

    let non_meeting_err = call_domain_err(
        &mut rt,
        "get_workspace_view",
        json!({"view": "live_minutes", "record_id": "rec-qn-other"}),
        NOW + 4,
    );
    assert!(non_meeting_err.contains("不是实时纪要会议"), "{non_meeting_err}");

    let missing_err = call_domain_err(
        &mut rt,
        "get_workspace_view",
        json!({"view": "live_minutes", "record_id": "rec-does-not-exist"}),
        NOW + 4,
    );
    assert!(missing_err.contains("不存在"), "{missing_err}");

    let _ = call_ok(&mut rt, "capture_control", json!({"action": "cancel"}), NOW + 5);
    let mic = rt.snapshot(NOW + 5)["microphone"].clone();
    if let Some(mic_obj) = mic.as_object() {
        let rec = mic_obj["recordId"].as_str().unwrap().to_string();
        let sess = mic_obj["sessionId"].as_str().unwrap().to_string();
        let epoch = mic_obj["epoch"].as_u64().unwrap();
        for (lane, lane_val) in mic_obj["lanes"].as_object().unwrap() {
            let seq = lane_val["nextSequence"].as_u64().unwrap();
            let _ = rt.dispatch_json(
                &json!({
                    "type": "microphone_stopped",
                    "recordId": rec,
                    "sessionId": sess,
                    "lane": lane,
                    "sequence": seq,
                    "epoch": epoch
                })
                .to_string(),
                NOW + 5,
            );
        }
    }

    let after_cancel = call_ok(
        &mut rt,
        "get_workspace_view",
        json!({"view": "live_minutes", "record_id": "rec-past-meeting"}),
        NOW + 6,
    );
    assert_eq!(after_cancel["liveMinutes"]["isActive"], false);
    assert_eq!(
        after_cancel["liveMinutes"]["selectedRecordId"],
        "rec-past-meeting"
    );
}

#[test]
fn manage_trash_list_bounds_response_within_budget_and_reports_truncation() {
    let small_sandbox = Sandbox::new();
    let mut small_rt = open_utc_runtime(&small_sandbox.0, NOW);
    small_rt
        .commit(|w| {
            w.insert_record(
                "small-trash-1".into(),
                "普通已删记录".into(),
                RecordOrigin::Note,
                0,
                NOW,
                0,
            )?;
            w.append_transcript("small-trash-1", "简短预览文本", 0, 1_000, "manual")?;
            w.trash_record("small-trash-1", NOW * 1000)?;
            Ok(())
        })
        .unwrap();
    let small_res = call_ok(&mut small_rt, "manage_trash", json!({"action": "list"}), NOW + 1);
    assert_eq!(small_res["ok"], true);
    assert_eq!(small_res["action"], "list");
    assert_eq!(small_res["count"], 1);
    assert_eq!(small_res["total"], 1);
    assert_eq!(small_res["truncated"], false);
    assert_eq!(small_res["records"][0]["id"], "small-trash-1");

    let many_sandbox = Sandbox::new();
    let mut many_rt = open_utc_runtime(&many_sandbox.0, NOW);
    let long_title = "回收站标题".repeat(670);
    many_rt
        .commit(|w| {
            for idx in 0..200u64 {
                let id = format!("trash-many-{idx:03}");
                w.insert_record(
                    id.clone(),
                    format!("{long_title}-{idx:03}"),
                    RecordOrigin::Note,
                    0,
                    NOW + idx,
                    0,
                )?;
                w.append_transcript(&id, "回收站切片预览内容", 0, 1_000, "manual")?;
                w.trash_record(&id, (NOW + idx) * 1000)?;
            }
            Ok(())
        })
        .unwrap();

    let gen_before = many_rt.generation();
    let many_res = call_ok(
        &mut many_rt,
        "manage_trash",
        json!({"action": "list"}),
        NOW + 300,
    );
    let many_bytes = serde_json::to_vec(&many_res).unwrap().len();
    assert!(
        many_bytes <= 1_200_000,
        "manage_trash list exceeded 1.2 MiB budget: {many_bytes}"
    );
    assert_eq!(many_res["ok"], true);
    assert_eq!(many_res["action"], "list");
    assert_eq!(many_res["truncated"], true);
    assert_eq!(many_res["total"], 200);
    let many_count = many_res["count"].as_u64().unwrap() as usize;
    assert!(many_count > 0 && many_count < 200, "count={many_count}");
    assert_eq!(many_res["records"].as_array().unwrap().len(), many_count);
    assert_eq!(many_rt.generation(), gen_before);

    let huge_sandbox = Sandbox::new();
    let mut huge_rt = open_utc_runtime(&huge_sandbox.0, NOW);
    let huge_title = "超".repeat(500_000);
    huge_rt
        .commit(|w| {
            w.insert_record(
                "huge-trash-1".into(),
                huge_title,
                RecordOrigin::Note,
                0,
                NOW,
                0,
            )?;
            w.append_transcript("huge-trash-1", "超大记录预览文本", 0, 1_000, "manual")?;
            w.trash_record("huge-trash-1", NOW * 1000)?;
            Ok(())
        })
        .unwrap();

    let huge_res = call_ok(&mut huge_rt, "manage_trash", json!({"action": "list"}), NOW + 1);
    let huge_bytes = serde_json::to_vec(&huge_res).unwrap().len();
    assert!(
        huge_bytes <= 1_200_000,
        "single oversized trashed record exceeded 1.2 MiB budget: {huge_bytes}"
    );
    assert_eq!(huge_res["ok"], true);
    assert_eq!(huge_res["action"], "list");
    assert_eq!(huge_res["total"], 1);
    assert_eq!(huge_res["count"], 1);
    assert_eq!(huge_res["truncated"], true);
    assert_eq!(huge_res["records"][0]["id"], "huge-trash-1");
    assert!(
        huge_res["records"][0]["title"]
            .as_str()
            .unwrap()
            .ends_with('…'),
        "oversized title must be cleanly truncated"
    );
}
