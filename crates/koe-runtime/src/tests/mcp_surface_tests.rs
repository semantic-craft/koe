use std::fs;

use koe_client_providers::{ProviderEvent, ProviderOutput};
use koe_engine::commands::DeviceCommands;
use serde_json::{json, Value};

use super::device_bridge_tests::{build_rx_frame, connect_simulated_bean, Sandbox, NOW};
use crate::{KoeRuntime, LocalAsrEffect, McpToolCallState, RecordQuery};
use koe_client_services::recording_assets;
use koe_engine::product::{AnalysisStage, AnalysisState, RecordOrigin, SearchScope, SpeechEngine};
use std::path::Path;

#[test]
fn mcp_seventeen_tools_cover_full_workspace_and_reject_unknown_or_destructive_actions() {
    let sandbox = Sandbox::new();
    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();

    let tools_list = KoeRuntime::mcp_tools_list();
    let names: Vec<&str> = tools_list["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec![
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
        ]
    );
    assert!(!names.contains(&"purge_record"));
    assert!(!names.contains(&"empty_trash"));

    let unknown = runtime
        .call_mcp_tool_step("google_tasks_sync", &json!({}), NOW)
        .unwrap_err();
    assert_eq!(unknown.code, -32602);
    assert_eq!(
        runtime
            .call_mcp_tool_step("search", &json!(["not-an-object"]), NOW)
            .unwrap_err()
            .code,
        -32602
    );
    assert_eq!(
        runtime
            .call_mcp_tool_step("search", &json!({"query": "x", "extra": 1}), NOW)
            .unwrap_err()
            .code,
        -32602
    );

    let call_ok = |rt: &mut KoeRuntime, name: &str, args: Value, now: u64| -> Value {
        match rt.call_mcp_tool_step(name, &args, now).unwrap() {
            McpToolCallState::Completed(Ok(v)) => v,
            other => panic!("{name} expected Completed(Ok), got {other:?}"),
        }
    };

    let created = call_ok(
        &mut runtime,
        "create_note",
        json!({
            "title": "架构评审记录",
            "text": "周三前完成本地桥与领夹麦联调。\n保留十六千赫兹原始采样。"
        }),
        NOW,
    );
    let record_id = created["id"].as_str().unwrap().to_string();
    assert_eq!(runtime.snapshot(NOW)["section"], "today");

    let edited = call_ok(
        &mut runtime,
        "edit_transcript",
        json!({
            "record_id": record_id,
            "action": "edit_segment",
            "segment_id": "S1",
            "text": "周五前完成本地桥与领夹麦联调。"
        }),
        NOW + 1,
    );
    assert_eq!(edited["ok"], true);
    let _ = call_ok(
        &mut runtime,
        "edit_transcript",
        json!({
            "record_id": record_id,
            "action": "set_speaker",
            "segment_id": "S1",
            "speaker": "Speaker A"
        }),
        NOW + 2,
    );
    let renamed_spk = call_ok(
        &mut runtime,
        "edit_transcript",
        json!({
            "record_id": record_id,
            "action": "rename_speaker",
            "from_speaker": "Speaker A",
            "to_speaker": "Xianwei"
        }),
        NOW + 3,
    );
    assert_eq!(renamed_spk["updatedSegments"], 1);

    let detail = call_ok(
        &mut runtime,
        "get_record",
        json!({"record_id": record_id}),
        NOW + 3,
    );
    assert_eq!(detail["segments"][0]["text"], "周五前完成本地桥与领夹麦联调。");
    assert_eq!(
        detail["segments"][0]["originalText"],
        "周三前完成本地桥与领夹麦联调。"
    );
    assert_eq!(detail["segments"][0]["isEdited"], true);
    assert_eq!(detail["segments"][0]["speaker"], "Xianwei");
    assert_eq!(detail["speakers"][0]["name"], "Xianwei");
    assert_eq!(runtime.snapshot(NOW + 3)["section"], "today");

    let search = call_ok(
        &mut runtime,
        "search",
        json!({"query": "周五前完成本地桥", "limit": 5}),
        NOW + 3,
    );
    assert_eq!(search["sources"][0]["recordId"], record_id);
    assert_eq!(search["sources"][0]["segmentId"], "S1");

    let hl = call_ok(
        &mut runtime,
        "annotate_segment",
        json!({"record_id": record_id, "segment_id": "S2", "kind": "highlight"}),
        NOW + 4,
    );
    assert_eq!(hl["ok"], true);
    let task_ann = call_ok(
        &mut runtime,
        "annotate_segment",
        json!({"record_id": record_id, "segment_id": "S1", "kind": "task"}),
        NOW + 4,
    );
    let task_id = task_ann["itemId"].as_str().unwrap().to_string();
    let mem_ann = call_ok(
        &mut runtime,
        "annotate_segment",
        json!({"record_id": record_id, "segment_id": "S2", "kind": "memory"}),
        NOW + 4,
    );
    assert!(mem_ann["itemId"].is_string());

    let items = call_ok(
        &mut runtime,
        "list_review_items",
        json!({"kind": "task", "state": "accepted"}),
        NOW + 4,
    );
    assert_eq!(items["items"].as_array().unwrap().len(), 1);

    let _ = call_ok(
        &mut runtime,
        "review_item",
        json!({"item_id": task_id, "decision": "reset"}),
        NOW + 5,
    );
    let _ = call_ok(
        &mut runtime,
        "review_item",
        json!({"item_id": task_id, "decision": "accept"}),
        NOW + 5,
    );
    let _ = call_ok(
        &mut runtime,
        "edit_item",
        json!({"item_id": task_id, "text": "周五前交付本地桥与领夹麦", "due": "2026-11-13"}),
        NOW + 5,
    );
    let _ = call_ok(
        &mut runtime,
        "complete_task",
        json!({"item_id": task_id, "completed": true}),
        NOW + 5,
    );

    let brief = call_ok(&mut runtime, "get_today_brief", json!({}), NOW + 5);
    assert_eq!(brief["counts"]["liveRecords"], 1);
    assert_eq!(brief["counts"]["acceptedMemories"], 1);

    let listed = call_ok(
        &mut runtime,
        "list_records",
        json!({"origin": "note", "limit": 10, "offset": 0}),
        NOW + 5,
    );
    assert_eq!(listed["total"], 1);
    assert_eq!(listed["records"][0]["id"], record_id);

    let retrieval_ask = call_ok(
        &mut runtime,
        "ask",
        json!({"question": "周五前完成本地桥", "record_id": record_id}),
        NOW + 6,
    );
    assert_eq!(retrieval_ask["phase"], "ready");

    let ask_op = runtime
        .commit(|w| {
            let req = w
                .begin_ask(
                    SearchScope::Record(record_id.clone()),
                    "十六千赫兹原始采样",
                    NOW + 7,
                )?
                .unwrap();
            Ok(req.operation)
        })
        .unwrap();
    let job_id = runtime.processing.test_queue_pending_ask(&mut runtime.job_seq, ask_op);
    assert!(runtime.poll_mcp_ask(10, NOW + 7).is_none());
    runtime.processing.test_push_completed(ProviderEvent {
        operation_id: job_id,
        record_id: "ask".into(),
        result: Ok(ProviderOutput::Chat {
            text: "保留十六千赫兹原始采样 [S1]".into(),
        }),
    });
    let polled_ask = runtime
        .poll_mcp_ask(10, NOW + 8)
        .expect("completed ask must settle on poll_mcp_ask")
        .unwrap();
    assert_eq!(polled_ask["phase"], "ready");

    for forbidden in ["purge", "empty_trash", "destroy"] {
        let err = runtime
            .call_mcp_tool_step(
                "manage_record",
                &json!({"record_id": record_id, "action": forbidden}),
                NOW + 9,
            )
            .unwrap_err();
        assert_eq!(err.code, -32602, "action {forbidden} must fail with -32602");
    }

    let _ = call_ok(
        &mut runtime,
        "manage_record",
        json!({"record_id": record_id, "action": "rename", "title": "终版评审记录"}),
        NOW + 9,
    );
    let _ = call_ok(
        &mut runtime,
        "manage_record",
        json!({"record_id": record_id, "action": "archive"}),
        NOW + 9,
    );
    let _ = call_ok(
        &mut runtime,
        "manage_record",
        json!({"record_id": record_id, "action": "unarchive"}),
        NOW + 9,
    );
    let _ = call_ok(
        &mut runtime,
        "manage_record",
        json!({"record_id": record_id, "action": "trash"}),
        NOW + 9,
    );
    match runtime
        .call_mcp_tool_step("get_record", &json!({"record_id": record_id}), NOW + 9)
        .unwrap()
    {
        McpToolCallState::Completed(Err(_)) => {}
        other => panic!("trashed get_record must return domain error, got {other:?}"),
    }
    match runtime
        .call_mcp_tool_step(
            "ask",
            &json!({"question": "终版", "record_id": record_id}),
            NOW + 9,
        )
        .unwrap()
    {
        McpToolCallState::Completed(Err(_)) => {}
        other => panic!("trashed ask must return domain error, got {other:?}"),
    }
    let _ = call_ok(
        &mut runtime,
        "manage_record",
        json!({"record_id": record_id, "action": "restore"}),
        NOW + 10,
    );

    let _ = call_ok(
        &mut runtime,
        "device_control",
        json!({"action": "release_ble"}),
        NOW + 10,
    );
    let dev_status = call_ok(&mut runtime, "device_status", json!({}), NOW + 10);
    assert_eq!(dev_status["autoConnect"], false);

    let updates_initial = call_ok(
        &mut runtime,
        "poll_updates",
        json!({"since_generation": 1}),
        NOW + 10,
    );
    assert_eq!(updates_initial["hasUpdates"], true);
    let current_gen = updates_initial["generation"].as_u64().unwrap();
    let current_rev = updates_initial["revision"].as_u64().unwrap();
    let updates_caught_up = call_ok(
        &mut runtime,
        "poll_updates",
        json!({"since_generation": current_gen, "since_revision": current_rev}),
        NOW + 10,
    );
    assert_eq!(updates_caught_up["hasUpdates"], false);
}

#[test]
fn poll_mcp_ask_ignores_unrelated_runtime_error_and_create_note_increments_generation_once() {
    let sandbox = Sandbox::new();
    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();

    let gen_before = runtime.generation();
    let created = match runtime
        .call_mcp_tool_step(
            "create_note",
            &json!({"title": "代次校验", "text": "单次提交只递增一代快照。"}),
            NOW,
        )
        .unwrap()
    {
        McpToolCallState::Completed(Ok(value)) => value,
        other => panic!("expected completed create_note, got {other:?}"),
    };
    assert_eq!(
        runtime.generation(),
        gen_before + 1,
        "create_note must advance snapshot generation by exactly 1"
    );
    let record_id = created["id"].as_str().unwrap().to_string();

    let ask_op = runtime
        .commit(|w| {
            let req = w
                .begin_ask(
                    SearchScope::Record(record_id.clone()),
                    "单次提交",
                    NOW + 1,
                )?
                .unwrap();
            Ok(req.operation)
        })
        .unwrap();
    let job_id = runtime.processing.test_queue_pending_ask(&mut runtime.job_seq, ask_op);
    runtime.set_error("无关并发操作错误");
    runtime.processing.test_push_completed(ProviderEvent {
        operation_id: job_id,
        record_id: "ask".into(),
        result: Ok(ProviderOutput::Chat {
            text: "单次提交只递增一代快照 [S1]".into(),
        }),
    });
    let settled = runtime
        .poll_mcp_ask(0, NOW + 2)
        .expect("completed ask must settle")
        .expect("unrelated runtime.error must not fail settled ask");
    assert_eq!(settled["phase"], "ready");

    let fail_op = runtime
        .commit(|w| {
            let req = w
                .begin_ask(SearchScope::Record(record_id), "单次提交", NOW + 3)?
                .unwrap();
            Ok(req.operation)
        })
        .unwrap();
    let fail_job = runtime.processing.test_queue_pending_ask(&mut runtime.job_seq, fail_op);
    runtime.clear_error();
    runtime.processing.test_push_completed(ProviderEvent {
        operation_id: fail_job,
        record_id: "ask".into(),
        result: Err("模型服务暂时不可用".into()),
    });
    let failed_err = runtime
        .poll_mcp_ask(0, NOW + 4)
        .expect("failed ask must settle")
        .unwrap_err();
    assert!(failed_err.contains("模型服务暂时不可用"), "{failed_err}");
}

#[test]
fn mcp_create_note_preserves_foreground_quick_note_selection() {
    let sandbox = Sandbox::new();
    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();

    let first_snap: Value = serde_json::from_str(
        &runtime.dispatch_json(
            &json!({
                "type": "create_note",
                "title": "第一条闪记",
                "text": "初始闪记正文",
                "stayOnPage": true
            })
            .to_string(),
            NOW,
        ),
    )
    .unwrap();
    assert!(first_snap["error"].is_null(), "{first_snap}");
    let note_1_id = first_snap["workspaces"]["quickNote"]["selectedRecordId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!note_1_id.is_empty());

    let mcp_created = match runtime
        .call_mcp_tool_step(
            "create_note",
            &json!({
                "title": "MCP闪记",
                "text": "通过MCP写入的新闪记"
            }),
            NOW + 1,
        )
        .unwrap()
    {
        McpToolCallState::Completed(Ok(value)) => value,
        other => panic!("create_note expected Completed(Ok), got {other:?}"),
    };
    let note_2_id = mcp_created["id"].as_str().unwrap().to_owned();
    assert_ne!(note_2_id, note_1_id);
    assert_eq!(
        runtime.record(&note_2_id).unwrap().mode,
        koe_engine::product::RecordMode::QuickNote
    );

    let after_mcp = runtime.snapshot(NOW + 1);
    let card_ids: Vec<&str> = after_mcp["workspaces"]["quickNote"]["cards"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["id"].as_str())
        .collect();
    assert!(
        card_ids.contains(&note_2_id.as_str()),
        "MCP create_note must project into QuickNote cards: {card_ids:?}"
    );
    assert_eq!(
        after_mcp["workspaces"]["quickNote"]["selectedRecordId"],
        json!(note_1_id),
        "MCP create_note must preserve foreground Quick Note selection"
    );
}

#[test]
fn mcp_get_today_brief_counts_archived_live_records_today_while_excluding_from_recent() {
    let sandbox = Sandbox::new();
    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();

    let created: Value = serde_json::from_str(
        &runtime.dispatch_json(
            &json!({
                "type": "create_note",
                "title": "归档今日记录",
                "text": "归档保护仍是今日有效记录",
                "stayOnPage": true
            })
            .to_string(),
            NOW,
        ),
    )
    .unwrap();
    assert!(created["error"].is_null(), "{created}");
    let note_id = created["records"][0]["id"].as_str().unwrap().to_owned();

    let archived: Value = serde_json::from_str(
        &runtime.dispatch_json(
            &json!({
                "type": "set_record_archived",
                "recordId": note_id,
                "archived": true
            })
            .to_string(),
            NOW,
        ),
    )
    .unwrap();
    assert!(archived["error"].is_null(), "{archived}");

    let brief = match runtime
        .call_mcp_tool_step("get_today_brief", &json!({}), NOW)
        .unwrap()
    {
        McpToolCallState::Completed(Ok(value)) => value,
        other => panic!("get_today_brief expected Completed(Ok), got {other:?}"),
    };
    assert_eq!(brief["todayRecordIds"], json!([note_id]));
    assert_eq!(brief["counts"]["todayRecords"], 1);
    assert_eq!(brief["counts"]["liveRecords"], 1);
    assert_eq!(brief["recentRecords"], json!([]));
}

#[test]
fn mcp_device_start_respects_all_day_and_bean_mode_guards() {
    let sandbox = Sandbox::new();
    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();
    let _session_key = connect_simulated_bean(&mut runtime, "c-mcp-guard", NOW);
    let _ = runtime.drain_outbound_ble_frames();

    let started = serde_json::from_str::<Value>(
        &runtime.dispatch_json(&json!({"type": "start_all_day", "source": "bean"}).to_string(), NOW),
    )
    .unwrap();
    assert!(started["error"].is_null(), "{started}");
    let _ = runtime.drain_outbound_ble_frames();

    match runtime
        .call_mcp_tool_step("device_control", &json!({"action": "start_recording"}), NOW + 1)
        .unwrap()
    {
        McpToolCallState::Completed(Err(err)) => {
            assert!(err.contains("结束当前记录") || err.contains("无法开始"), "{err}");
        }
        other => panic!("MCP start_recording during active all-day must reject, got {other:?}"),
    }
    assert!(runtime.drain_outbound_ble_frames().is_empty());
}

#[test]
fn poll_updates_detects_generation_reset_and_surfaces_active_local_speech_jobs() {
    let sandbox = Sandbox::new();
    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();
    assert_eq!(runtime.generation(), 1);

    let reset_poll = match runtime
        .call_mcp_tool_step(
            "poll_updates",
            &json!({"since_generation": 50, "since_revision": 0}),
            NOW,
        )
        .unwrap()
    {
        McpToolCallState::Completed(Ok(value)) => value,
        other => panic!("poll_updates failed: {other:?}"),
    };
    assert_eq!(reset_poll["hasUpdates"], true);
    assert_eq!(reset_poll["generationReset"], true);

    let current_rev = reset_poll["revision"].as_u64().unwrap();
    let steady_poll = match runtime
        .call_mcp_tool_step(
            "poll_updates",
            &json!({"since_generation": 1, "since_revision": current_rev}),
            NOW,
        )
        .unwrap()
    {
        McpToolCallState::Completed(Ok(value)) => value,
        other => panic!("steady poll_updates failed: {other:?}"),
    };
    assert_eq!(steady_poll["hasUpdates"], false);
    assert_eq!(steady_poll["generationReset"], false);

    let _ = runtime.dispatch_json(
        &json!({"type": "configure_speech", "engine": "apple_speech"}).to_string(),
        NOW,
    );
    let _ = runtime.dispatch_json(
        &json!({"type": "local_asr_readiness", "state": "ready", "message": "ready"}).to_string(),
        NOW,
    );
    let rec_id = "bean-local-poll";
    runtime
        .commit(|w| {
            w.insert_record(
                rec_id.into(),
                "Local Poll".into(),
                RecordOrigin::Bean,
                77,
                NOW,
                1_000,
            )
        })
        .unwrap();
    let wav = {
        let mut bytes = koe_engine::wav::OpusWave::wav_header_with_rate(3_200, 16_000).to_vec();
        bytes.extend(std::iter::repeat_n(0u8, 3_200));
        bytes
    };
    recording_assets::save_audio(&sandbox.0, rec_id, &wav).unwrap();
    runtime
        .processing
        .test_auto_transcribe_insert(rec_id.into());
    runtime.poll_timers(0, NOW);
    runtime.poll_timers(0, NOW);

    let active_jobs = runtime.active_local_speech_jobs();
    assert_eq!(active_jobs.len(), 1);
    let expected_op = active_jobs[0].operation_id;

    let active_poll = match runtime
        .call_mcp_tool_step("poll_updates", &json!({}), NOW)
        .unwrap()
    {
        McpToolCallState::Completed(Ok(value)) => value,
        other => panic!("active poll_updates failed: {other:?}"),
    };
    let pending_jobs = active_poll["pendingJobs"].as_array().unwrap();
    assert!(
        pending_jobs.iter().any(|job| {
            job["kind"] == "local_transcription"
                && job["recordId"] == rec_id
                && job["engine"] == "apple_speech"
                && job["operationId"] == expected_op
        }),
        "expected local_transcription job in pendingJobs, got {pending_jobs:?}"
    );
}

#[test]
fn manage_record_if_idle_prevents_duplication_and_supports_set_project_and_device_download_all() {
    let sandbox = Sandbox::new();
    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();

    let call_ok = |rt: &mut KoeRuntime, name: &str, args: Value, now: u64| -> Value {
        match rt.call_mcp_tool_step(name, &args, now).unwrap() {
            McpToolCallState::Completed(Ok(v)) => v,
            other => panic!("{name} expected Completed(Ok), got {other:?}"),
        }
    };

    let created = call_ok(
        &mut runtime,
        "create_note",
        json!({"title": "Ops Sync", "text": "部署完成。\n保留审计日志。"}),
        NOW,
    );
    let record_id = created["id"].as_str().unwrap().to_string();
    let count_before = runtime.query_records(RecordQuery::All).len();

    let skip_transcribe = call_ok(
        &mut runtime,
        "manage_record",
        json!({"record_id": record_id, "action": "transcribe", "if_idle": true}),
        NOW + 1,
    );
    assert_eq!(skip_transcribe["ok"], true);
    assert_eq!(skip_transcribe["skipped"], true);
    assert_eq!(skip_transcribe["recordId"], record_id);
    assert_eq!(skip_transcribe["action"], "transcribe");
    assert!(skip_transcribe["reason"]
        .as_str()
        .is_some_and(|r| !r.is_empty()));
    assert_eq!(
        runtime.query_records(RecordQuery::All).len(),
        count_before,
        "if_idle transcribe must not create duplicate retry record"
    );

    runtime
        .commit(|w| {
            let key = w.begin_analysis(&record_id, AnalysisStage::Summarizing)?;
            let minutes = koe_engine::minutes::parse_meeting_minutes_json(
                r#"{"schemaVersion":2,"title":"Ops Sync","overview":"完成部署","topics":[],"decisions":[{"text":"保留审计日志","sources":["S2"]}],"actions":[],"questions":[],"terms":[],"reviewItems":[]}"#,
                &w.record(&record_id).unwrap().aggregate.spine,
            )
            .unwrap();
            w.complete_summary(&key, minutes)
        })
        .unwrap();

    let skip_summary = call_ok(
        &mut runtime,
        "manage_record",
        json!({"record_id": record_id, "action": "summarize", "if_idle": true}),
        NOW + 2,
    );
    assert_eq!(skip_summary["ok"], true);
    assert_eq!(skip_summary["skipped"], true);
    assert_eq!(skip_summary["action"], "summarize");

    let empty_id = "bean-queued-idle";
    runtime
        .commit(|w| {
            w.insert_record(
                empty_id.into(),
                "Queued Bean".into(),
                RecordOrigin::Bean,
                91,
                NOW + 3,
                1_000,
            )
        })
        .unwrap();
    runtime
        .processing
        .test_auto_transcribe_insert(empty_id.into());
    let skip_queued = call_ok(
        &mut runtime,
        "manage_record",
        json!({"record_id": empty_id, "action": "transcribe", "if_idle": true}),
        NOW + 3,
    );
    assert_eq!(skip_queued["ok"], true);
    assert_eq!(skip_queued["skipped"], true);

    runtime
        .processing
        .test_auto_summarize_insert(empty_id.into());
    let skip_queued_sum = call_ok(
        &mut runtime,
        "manage_record",
        json!({"record_id": empty_id, "action": "summarize", "if_idle": true}),
        NOW + 3,
    );
    assert_eq!(skip_queued_sum["ok"], true);
    assert_eq!(skip_queued_sum["skipped"], true);

    let set_proj = call_ok(
        &mut runtime,
        "manage_record",
        json!({"record_id": record_id, "action": "set_project", "project": "koe-ops"}),
        NOW + 4,
    );
    assert_eq!(set_proj["ok"], true);
    assert_eq!(set_proj["action"], "set_project");
    let detail = call_ok(
        &mut runtime,
        "get_record",
        json!({"record_id": record_id, "include_segments": false}),
        NOW + 4,
    );
    assert_eq!(detail["project"], "koe-ops");
    assert_eq!(detail["segments"], json!([]));
    assert_eq!(detail["totalSegments"], 2);
    assert_eq!(detail["segmentOffset"], 0);
    assert_eq!(detail["segmentsTruncated"], true);
    assert_eq!(detail["nextSegmentOffset"], 0);
    assert!(!detail["summary"].as_array().unwrap().is_empty());

    let _ = call_ok(
        &mut runtime,
        "manage_record",
        json!({"record_id": record_id, "action": "set_project", "project": null}),
        NOW + 5,
    );
    let cleared = call_ok(
        &mut runtime,
        "get_record",
        json!({"record_id": record_id, "include_segments": false}),
        NOW + 5,
    );
    assert!(cleared["project"].is_null());

    for forbidden in ["purge", "empty_trash"] {
        let err = runtime
            .call_mcp_tool_step(
                "manage_record",
                &json!({"record_id": record_id, "action": forbidden, "if_idle": true}),
                NOW + 6,
            )
            .unwrap_err();
        assert_eq!(err.code, -32602);
    }

    let _ = connect_simulated_bean(&mut runtime, "ble-dl-all", NOW + 7);
    let _ = runtime.drain_outbound_ble_frames();
    let mut cat_bytes = Vec::new();
    cat_bytes.extend_from_slice(&1u16.to_le_bytes());
    cat_bytes.extend_from_slice(&8801u32.to_le_bytes());
    cat_bytes.extend_from_slice(&((NOW + 7) as u32).to_le_bytes());
    cat_bytes.extend_from_slice(&1_000u32.to_le_bytes());
    runtime.ingest_ble_chunk(&build_rx_frame(0x1B, 0x0E, &cat_bytes), NOW + 8);
    let _ = runtime.drain_outbound_ble_frames();
    runtime.device.test_session_mut().transfer.phase =
        koe_engine::session::TransferPhaseTag::Failed;
    runtime.device.test_session_mut().transfer.file_id = 8801;

    let dl_all = call_ok(
        &mut runtime,
        "device_control",
        json!({"action": "download_all"}),
        NOW + 9,
    );
    assert_eq!(dl_all["ok"], true);
    assert_eq!(dl_all["action"], "download_all");
    let tx = runtime.drain_outbound_ble_frames();
    assert!(
        tx.contains(&DeviceCommands::start_transport_audio_file(8801, 0, 0)),
        "download_all must dispatch HostIntent::DeviceDownloadAll and emit 1A/07 pull"
    );
}

#[test]
fn get_record_rejects_zero_limit_and_caps_oversized_single_segment() {
    let sandbox = Sandbox::new();
    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();

    let giant_text = "中".repeat(550_000);
    let rec_id = "giant-seg";
    runtime
        .commit(|w| {
            w.insert_record(rec_id.into(), "Giant".into(), RecordOrigin::Note, 0, NOW, 0)?;
            w.append_transcript(rec_id, &giant_text, 0, 1000, "manual")?;
            w.append_transcript(rec_id, "second short segment", 1000, 2000, "manual")?;
            Ok(())
        })
        .unwrap();

    let bad_limit = runtime
        .call_mcp_tool_step(
            "get_record",
            &json!({"record_id": rec_id, "segment_limit": 0}),
            NOW,
        )
        .unwrap_err();
    assert_eq!(bad_limit.code, -32602);

    let first = match runtime
        .call_mcp_tool_step("get_record", &json!({"record_id": rec_id}), NOW)
        .unwrap()
    {
        McpToolCallState::Completed(Ok(value)) => value,
        other => panic!("get_record giant segment failed: {other:?}"),
    };
    let encoded_len = serde_json::to_vec(&first).unwrap().len();
    assert!(
        encoded_len <= 1_500_000,
        "capped single-segment response exceeded 1.5MB budget: {encoded_len}"
    );
    assert_eq!(first["totalSegments"], 2);
    assert_eq!(first["segmentOffset"], 0);
    assert_eq!(first["segmentsTruncated"], true);
    assert_eq!(first["nextSegmentOffset"], 1);
    assert_eq!(first["segments"].as_array().unwrap().len(), 1);
    assert_eq!(first["segments"][0]["id"], "S1");

    let second = match runtime
        .call_mcp_tool_step(
            "get_record",
            &json!({"record_id": rec_id, "segment_offset": 1}),
            NOW,
        )
        .unwrap()
    {
        McpToolCallState::Completed(Ok(value)) => value,
        other => panic!("get_record second page failed: {other:?}"),
    };
    assert_eq!(second["segments"].as_array().unwrap().len(), 1);
    assert_eq!(second["segments"][0]["id"], "S2");
    assert_eq!(second["segments"][0]["text"], "second short segment");
    assert_eq!(second["segmentsTruncated"], false);
    assert!(second["nextSegmentOffset"].is_null());
}

#[test]
fn manage_vocabulary_enforces_bounds_is_idempotent_and_preserves_terms_when_configure_provider_omits_it() {
    let sandbox = Sandbox::new();
    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();

    let call_ok = |rt: &mut KoeRuntime, args: Value, now: u64| -> Value {
        match rt.call_mcp_tool_step("manage_vocabulary", &args, now).unwrap() {
            McpToolCallState::Completed(Ok(value)) => value,
            other => panic!("manage_vocabulary expected Completed(Ok), got {other:?}"),
        }
    };

    assert_eq!(
        runtime
            .call_mcp_tool_step(
                "manage_vocabulary",
                &json!({"action": "get", "terms": ["x"]}),
                NOW
            )
            .unwrap_err()
            .code,
        -32602
    );
    assert_eq!(
        runtime
            .call_mcp_tool_step("manage_vocabulary", &json!({"action": "set"}), NOW)
            .unwrap_err()
            .code,
        -32602
    );
    assert_eq!(
        runtime
            .call_mcp_tool_step("manage_vocabulary", &json!({"action": "set", "terms": [123]}), NOW)
            .unwrap_err()
            .code,
        -32602
    );
    assert_eq!(
        runtime
            .call_mcp_tool_step(
                "manage_vocabulary",
                &json!({"action": "set", "terms": "not-an-array"}),
                NOW,
            )
            .unwrap_err()
            .code,
        -32602
    );
    assert_eq!(
        runtime
            .call_mcp_tool_step("manage_vocabulary", &json!({"action": "set", "terms": null}), NOW)
            .unwrap_err()
            .code,
        -32602
    );
    assert_eq!(
        runtime
            .call_mcp_tool_step("manage_vocabulary", &json!({"action": "clear"}), NOW)
            .unwrap_err()
            .code,
        -32602
    );

    let mut max_valid: Vec<String> = (1..=200).map(|i| format!("词条{i:03}")).collect();
    max_valid.push("  词条001  ".into());
    max_valid.push("".into());
    max_valid.push("   ".into());
    let set200 = call_ok(
        &mut runtime,
        json!({"action": "set", "terms": max_valid}),
        NOW,
    );
    assert_eq!(set200["count"], 200);
    assert_eq!(set200["maxTerms"], 200);
    let rev_after_200 = set200["revision"].as_u64().unwrap();

    let repeat200 = call_ok(
        &mut runtime,
        json!({"action": "set", "terms": (1..=200).map(|i| format!("词条{i:03}")).collect::<Vec<_>>()}),
        NOW + 1,
    );
    assert_eq!(repeat200["revision"].as_u64().unwrap(), rev_after_200);

    let too_many: Vec<String> = (1..=201).map(|i| format!("词条{i:03}")).collect();
    assert_eq!(
        runtime
            .call_mcp_tool_step(
                "manage_vocabulary",
                &json!({"action": "set", "terms": too_many}),
                NOW + 2
            )
            .unwrap_err()
            .code,
        -32602
    );
    assert_eq!(
        call_ok(&mut runtime, json!({"action": "get"}), NOW + 2)["count"],
        200
    );

    let exact_64 = "语".repeat(64);
    let set64 = call_ok(
        &mut runtime,
        json!({"action": "set", "terms": [format!("  {exact_64}  ")]}),
        NOW + 3,
    );
    assert_eq!(set64["terms"], json!([exact_64]));
    assert_eq!(set64["count"], 1);

    let over_64 = "语".repeat(65);
    assert_eq!(
        runtime
            .call_mcp_tool_step(
                "manage_vocabulary",
                &json!({"action": "set", "terms": [over_64]}),
                NOW + 4
            )
            .unwrap_err()
            .code,
        -32602
    );
    for injected in [
        "Koe\nLine2",
        "Koe\u{2028}injected",
        "Koe\u{2029}injected",
        "\u{2028}",
    ] {
        assert_eq!(
            runtime
                .call_mcp_tool_step(
                    "manage_vocabulary",
                    &json!({"action": "set", "terms": [injected]}),
                    NOW + 4,
                )
                .unwrap_err()
                .code,
            -32602,
            "manage_vocabulary must reject {injected:?} with -32602"
        );
    }

    let cfg_snap: Value = serde_json::from_str(&runtime.dispatch_json(
        &json!({"type": "configure_provider", "model": "deepseek-v4-pro"}).to_string(),
        NOW + 5,
    ))
    .unwrap();
    assert!(cfg_snap["error"].is_null(), "{cfg_snap}");

    for bad_term in [
        "bad\nterm",
        "Koe\u{2028}injected",
        "Koe\u{2029}injected",
        "\u{2028}",
    ] {
        let bad_cfg_snap: Value = serde_json::from_str(&runtime.dispatch_json(
            &json!({
                "type": "configure_provider",
                "model": "deepseek-v4-pro",
                "minutesVocabulary": [bad_term]
            })
            .to_string(),
            NOW + 6,
        ))
        .unwrap();
        assert!(
            !bad_cfg_snap["error"].is_null(),
            "configure_provider must reject {bad_term:?}: {bad_cfg_snap}"
        );
    }

    let after_cfg = call_ok(&mut runtime, json!({"action": "get"}), NOW + 7);
    assert_eq!(after_cfg["terms"], json!(["语".repeat(64)]));
}

fn save_silent_pcm_wav(root: &Path, record_id: &str, duration_ms: u32) {
    let pcm_bytes = duration_ms.saturating_mul(32);
    let mut wav = koe_engine::wav::OpusWave::wav_header_with_rate(pcm_bytes, 16_000).to_vec();
    wav.extend(std::iter::repeat_n(0u8, pcm_bytes as usize));
    recording_assets::save_audio(root, record_id, &wav).unwrap();
}

fn call_mcp_ok(runtime: &mut KoeRuntime, name: &str, args: Value, now: u64) -> Value {
    match runtime.call_mcp_tool_step(name, &args, now).unwrap() {
        McpToolCallState::Completed(Ok(v)) => v,
        other => panic!("{name} expected Completed(Ok), got {other:?}"),
    }
}

fn complete_active_apple_speech_job(runtime: &mut KoeRuntime, text: &str, now: u64) {
    let op_id = runtime
        .drain_local_asr_effects()
        .into_iter()
        .find_map(|effect| match effect {
            LocalAsrEffect::Start { operation_id, .. } => Some(operation_id),
            _ => None,
        })
        .expect("expected active AppleSpeech Start effect");
    let final_snap: Value = serde_json::from_str(
        &runtime.dispatch_json(
            &json!({
                "type": "local_asr_result",
                "operationId": op_id,
                "text": text,
                "startMs": 0,
                "endMs": 1_000,
                "isFinal": true
            })
            .to_string(),
            now,
        ),
    )
    .unwrap();
    assert!(final_snap["error"].is_null(), "{final_snap}");
    let done_snap: Value = serde_json::from_str(
        &runtime.dispatch_json(
            &json!({"type": "local_asr_finished", "operationId": op_id}).to_string(),
            now,
        ),
    )
    .unwrap();
    assert!(done_snap["error"].is_null(), "{done_snap}");
    assert!(runtime.active_local_speech_jobs().is_empty());
}

#[test]
fn manage_record_if_idle_recovers_partial_transcriptions_and_skips_completed_or_summary_states() {
    let sandbox = Sandbox::new();
    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();
    let _ = runtime.dispatch_json(
        &json!({"type": "configure_speech", "engine": "apple_speech"}).to_string(),
        NOW,
    );
    let _ = runtime.dispatch_json(
        &json!({"type": "local_asr_readiness", "state": "ready", "message": "ready"}).to_string(),
        NOW,
    );

    let interrupted_id = "bean-interrupted-partial";
    runtime
        .commit(|w| {
            w.insert_record(
                interrupted_id.into(),
                "Interrupted Partial".into(),
                RecordOrigin::Bean,
                101,
                NOW,
                3_000,
            )?;
            w.bind_speech_engine(interrupted_id, SpeechEngine::AppleSpeech)?;
            let first = w.begin_analysis(interrupted_id, AnalysisStage::Transcribing)?;
            w.accept_transcript(&first, "seg-1", "前半段已保存", 0, 1_000, "apple-speech")?;
            w.interrupt_pending();
            let _second = w.begin_analysis(interrupted_id, AnalysisStage::Transcribing)?;
            w.interrupt_pending();
            Ok(())
        })
        .unwrap();
    save_silent_pcm_wav(&sandbox.0, interrupted_id, 3_000);
    let interrupted_rec = runtime.record(interrupted_id).unwrap();
    assert!(matches!(
        &interrupted_rec.analysis,
        AnalysisState::Interrupted {
            key,
            stage: Some(AnalysisStage::Transcribing),
        } if key.input_revision == interrupted_rec.content_revision
    ));

    let count_before = runtime.query_records(RecordQuery::All).len();
    let recover_interrupted = call_mcp_ok(
        &mut runtime,
        "manage_record",
        json!({"record_id": interrupted_id, "action": "transcribe", "if_idle": true}),
        NOW + 1,
    );
    assert_eq!(recover_interrupted["ok"], true);
    assert!(
        recover_interrupted.get("skipped").is_none(),
        "interrupted partial transcription must not be skipped by if_idle: {recover_interrupted}"
    );
    assert_eq!(
        runtime.query_records(RecordQuery::All).len(),
        count_before,
        "in-place partial recovery must not create a duplicate retry record"
    );
    assert!(matches!(
        runtime.record(interrupted_id).unwrap().analysis,
        AnalysisState::Pending {
            stage: AnalysisStage::Transcribing,
            ..
        }
    ));
    assert_eq!(runtime.active_local_speech_jobs().len(), 1);
    assert_eq!(runtime.active_local_speech_jobs()[0].record_id, interrupted_id);

    let skip_while_running = call_mcp_ok(
        &mut runtime,
        "manage_record",
        json!({"record_id": interrupted_id, "action": "transcribe", "if_idle": true}),
        NOW + 1,
    );
    assert_eq!(skip_while_running["ok"], true);
    assert_eq!(skip_while_running["skipped"], true);
    assert_eq!(skip_while_running["reason"], "already_processing");

    complete_active_apple_speech_job(&mut runtime, "后半段补全", NOW + 2);
    let completed_rec = runtime.record(interrupted_id).unwrap();
    assert_eq!(completed_rec.aggregate.spine.len(), 2);
    assert!(matches!(completed_rec.analysis, AnalysisState::Idle));

    let skip_completed = call_mcp_ok(
        &mut runtime,
        "manage_record",
        json!({"record_id": interrupted_id, "action": "transcribe", "if_idle": true}),
        NOW + 3,
    );
    assert_eq!(skip_completed["ok"], true);
    assert_eq!(skip_completed["skipped"], true);
    assert_eq!(skip_completed["reason"], "already_transcribed");
    assert!(runtime.active_local_speech_jobs().is_empty());
    assert_eq!(runtime.query_records(RecordQuery::All).len(), count_before);

    let failed_id = "bean-failed-partial";
    runtime
        .commit(|w| {
            w.insert_record(
                failed_id.into(),
                "Failed Partial".into(),
                RecordOrigin::Bean,
                102,
                NOW + 4,
                3_000,
            )?;
            w.bind_speech_engine(failed_id, SpeechEngine::AppleSpeech)?;
            let key = w.begin_analysis(failed_id, AnalysisStage::Transcribing)?;
            w.accept_transcript(&key, "seg-1", "失败前已保存", 0, 1_000, "apple-speech")?;
            w.fail_analysis(&key, "本地识别超时")?;
            Ok(())
        })
        .unwrap();
    save_silent_pcm_wav(&sandbox.0, failed_id, 3_000);
    assert!(matches!(
        runtime.record(failed_id).unwrap().analysis,
        AnalysisState::Failed {
            stage: Some(AnalysisStage::Transcribing),
            ..
        }
    ));

    let count_before_failed = runtime.query_records(RecordQuery::All).len();
    let recover_failed = call_mcp_ok(
        &mut runtime,
        "manage_record",
        json!({"record_id": failed_id, "action": "transcribe", "if_idle": true}),
        NOW + 5,
    );
    assert_eq!(recover_failed["ok"], true);
    assert!(
        recover_failed.get("skipped").is_none(),
        "failed partial transcription must not be skipped by if_idle: {recover_failed}"
    );
    assert_eq!(
        runtime.query_records(RecordQuery::All).len(),
        count_before_failed,
        "failed partial recovery must not create a duplicate retry record"
    );
    assert!(matches!(
        runtime.record(failed_id).unwrap().analysis,
        AnalysisState::Pending {
            stage: AnalysisStage::Transcribing,
            ..
        }
    ));
    assert_eq!(runtime.active_local_speech_jobs().len(), 1);
    assert_eq!(runtime.active_local_speech_jobs()[0].record_id, failed_id);
    complete_active_apple_speech_job(&mut runtime, "失败后补全", NOW + 6);
    assert_eq!(
        runtime.record(failed_id).unwrap().aggregate.spine.len(),
        2
    );

    runtime
        .commit(|w| {
            let _ = w.begin_analysis(interrupted_id, AnalysisStage::Summarizing)?;
            w.interrupt_pending();
            Ok(())
        })
        .unwrap();
    let skip_interrupted_summary = call_mcp_ok(
        &mut runtime,
        "manage_record",
        json!({"record_id": interrupted_id, "action": "transcribe", "if_idle": true}),
        NOW + 7,
    );
    assert_eq!(skip_interrupted_summary["ok"], true);
    assert_eq!(skip_interrupted_summary["skipped"], true);
    assert_eq!(skip_interrupted_summary["reason"], "already_transcribed");
    assert!(runtime.active_local_speech_jobs().is_empty());
    assert_eq!(runtime.query_records(RecordQuery::All).len(), count_before_failed);

    runtime
        .commit(|w| {
            let key = w.begin_analysis(interrupted_id, AnalysisStage::Summarizing)?;
            w.fail_analysis(&key, "纪要请求超时")?;
            Ok(())
        })
        .unwrap();
    let skip_failed_summary = call_mcp_ok(
        &mut runtime,
        "manage_record",
        json!({"record_id": interrupted_id, "action": "transcribe", "if_idle": true}),
        NOW + 8,
    );
    assert_eq!(skip_failed_summary["ok"], true);
    assert_eq!(skip_failed_summary["skipped"], true);
    assert_eq!(skip_failed_summary["reason"], "already_transcribed");
    assert!(runtime.active_local_speech_jobs().is_empty());
    assert_eq!(runtime.query_records(RecordQuery::All).len(), count_before_failed);
}

#[test]
fn manage_record_if_idle_handles_legacy_stage_none_partial_transcription_and_summary() {
    use koe_client_services::product_store::{ProductStore, PRODUCT_WORKSPACE_FILE};

    let sandbox = Sandbox::new();
    let failed_partial_id = "legacy-failed-partial";
    let interrupted_partial_id = "legacy-interrupted-partial";
    let summary_id = "legacy-interrupted-summary";
    {
        let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();
        let _ = runtime.dispatch_json(
            &json!({"type": "configure_speech", "engine": "apple_speech"}).to_string(),
            NOW,
        );
        runtime
            .commit(|w| {
                w.insert_record(
                    failed_partial_id.into(),
                    "Legacy Failed Partial".into(),
                    RecordOrigin::Bean,
                    111,
                    NOW,
                    3_000,
                )?;
                w.bind_speech_engine(failed_partial_id, SpeechEngine::AppleSpeech)?;
                let partial_key = w.begin_analysis(failed_partial_id, AnalysisStage::Transcribing)?;
                w.accept_transcript(&partial_key, "1", "旧版失败部分", 0, 1_000, "apple-speech")?;
                w.fail_analysis(&partial_key, "旧版失败")?;

                w.insert_record(
                    interrupted_partial_id.into(),
                    "Legacy Interrupted Partial".into(),
                    RecordOrigin::Bean,
                    112,
                    NOW + 1,
                    3_000,
                )?;
                w.bind_speech_engine(interrupted_partial_id, SpeechEngine::AppleSpeech)?;
                let int_key =
                    w.begin_analysis(interrupted_partial_id, AnalysisStage::Transcribing)?;
                w.accept_transcript(&int_key, "1", "旧版中断部分", 0, 1_000, "apple-speech")?;

                w.insert_record(
                    summary_id.into(),
                    "Legacy Summary".into(),
                    RecordOrigin::Bean,
                    113,
                    NOW + 2,
                    3_000,
                )?;
                w.bind_speech_engine(summary_id, SpeechEngine::AppleSpeech)?;
                let asr_key = w.begin_analysis(summary_id, AnalysisStage::Transcribing)?;
                w.accept_transcript(&asr_key, "1", "旧版完整转写", 0, 1_000, "apple-speech")?;
                w.finish_transcription(&asr_key)?;
                let _ = w.begin_analysis(summary_id, AnalysisStage::Summarizing)?;
                Ok(())
            })
            .unwrap();
        save_silent_pcm_wav(&sandbox.0, failed_partial_id, 3_000);
        save_silent_pcm_wav(&sandbox.0, interrupted_partial_id, 3_000);
        save_silent_pcm_wav(&sandbox.0, summary_id, 3_000);
    }

    let mut raw: Value = {
        let store = ProductStore::open(&sandbox.0).unwrap();
        serde_json::from_str(&store.export_json().unwrap()).unwrap()
    };
    for rec in raw["records"].as_array_mut().unwrap() {
        rec["analysis"].as_object_mut().unwrap().remove("stage");
    }
    for name in [
        "workspace.db",
        "workspace.db-wal",
        "workspace.db-shm",
        "product-workspace.json.bak",
    ] {
        let _ = fs::remove_file(sandbox.0.join(name));
    }
    fs::write(sandbox.0.join(PRODUCT_WORKSPACE_FILE), serde_json::to_vec(&raw).unwrap()).unwrap();

    let mut reopened = KoeRuntime::open(&sandbox.0).unwrap();
    assert!(matches!(
        reopened.record(failed_partial_id).unwrap().analysis,
        AnalysisState::Failed { stage: None, .. }
    ));
    assert!(matches!(
        reopened
            .record(interrupted_partial_id)
            .unwrap()
            .analysis,
        AnalysisState::Interrupted { stage: None, .. }
    ));
    assert!(matches!(
        reopened.record(summary_id).unwrap().analysis,
        AnalysisState::Interrupted { stage: None, .. }
    ));
    assert!(!reopened.processing.is_auto_transcribe_queued(failed_partial_id));
    assert!(reopened.processing.is_auto_transcribe_queued(interrupted_partial_id));
    assert!(!reopened.processing.is_auto_transcribe_queued(summary_id));

    let count_before = reopened.query_records(RecordQuery::All).len();
    let skip_queued_legacy = call_mcp_ok(
        &mut reopened,
        "manage_record",
        json!({"record_id": interrupted_partial_id, "action": "transcribe", "if_idle": true}),
        NOW + 3,
    );
    assert_eq!(skip_queued_legacy["ok"], true);
    assert_eq!(skip_queued_legacy["skipped"], true);
    assert_eq!(skip_queued_legacy["reason"], "already_queued");

    reopened
        .processing
        .test_auto_transcribe_remove(interrupted_partial_id);
    let _ = reopened.dispatch_json(
        &json!({"type": "local_asr_readiness", "state": "ready", "message": "ready"}).to_string(),
        NOW + 3,
    );
    assert!(reopened.active_local_speech_jobs().is_empty());
    let recover_legacy_interrupted = call_mcp_ok(
        &mut reopened,
        "manage_record",
        json!({"record_id": interrupted_partial_id, "action": "transcribe", "if_idle": true}),
        NOW + 4,
    );
    assert_eq!(recover_legacy_interrupted["ok"], true);
    assert!(
        recover_legacy_interrupted.get("skipped").is_none(),
        "legacy stage:None interrupted partial must recover under if_idle: {recover_legacy_interrupted}"
    );
    assert_eq!(reopened.query_records(RecordQuery::All).len(), count_before);
    assert_eq!(reopened.active_local_speech_jobs().len(), 1);
    assert_eq!(
        reopened.active_local_speech_jobs()[0].record_id,
        interrupted_partial_id
    );
    complete_active_apple_speech_job(&mut reopened, "旧版中断后半段", NOW + 5);
    assert_eq!(
        reopened
            .record(interrupted_partial_id)
            .unwrap()
            .aggregate
            .spine
            .len(),
        2
    );

    let recover_legacy_failed = call_mcp_ok(
        &mut reopened,
        "manage_record",
        json!({"record_id": failed_partial_id, "action": "transcribe", "if_idle": true}),
        NOW + 6,
    );
    assert_eq!(recover_legacy_failed["ok"], true);
    assert!(
        recover_legacy_failed.get("skipped").is_none(),
        "legacy stage:None failed partial must recover under if_idle: {recover_legacy_failed}"
    );
    assert_eq!(reopened.query_records(RecordQuery::All).len(), count_before);
    assert_eq!(reopened.active_local_speech_jobs().len(), 1);
    assert_eq!(
        reopened.active_local_speech_jobs()[0].record_id,
        failed_partial_id
    );
    complete_active_apple_speech_job(&mut reopened, "旧版失败后半段", NOW + 7);
    assert_eq!(
        reopened
            .record(failed_partial_id)
            .unwrap()
            .aggregate
            .spine
            .len(),
        2
    );

    let skip_legacy_summary = call_mcp_ok(
        &mut reopened,
        "manage_record",
        json!({"record_id": summary_id, "action": "transcribe", "if_idle": true}),
        NOW + 8,
    );
    assert_eq!(skip_legacy_summary["ok"], true);
    assert_eq!(skip_legacy_summary["skipped"], true);
    assert_eq!(skip_legacy_summary["reason"], "already_transcribed");
    assert!(reopened.active_local_speech_jobs().is_empty());
    assert_eq!(reopened.query_records(RecordQuery::All).len(), count_before);
}

#[test]
fn manage_record_if_idle_skips_cloud_partial_transcriptions_without_creating_retry_copies() {
    let asr_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    asr_listener.set_nonblocking(true).unwrap();
    let asr_endpoint = format!("ws://{}/asr", asr_listener.local_addr().unwrap());

    let sandbox = Sandbox::new();
    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();
    for cmd in [
        json!({"type": "configure_speech", "engine": "cloud"}),
        json!({"type": "set_meeting_audio_policy", "policy": "cloud_allowed"}),
        json!({
            "type": "configure_provider",
            "apiKey": "cloud-if-idle-guard-key",
            "model": "fixture",
            "asrEndpoint": asr_endpoint
        }),
        json!({"type": "local_asr_readiness", "state": "ready", "message": "ready"}),
    ] {
        let snap: Value =
            serde_json::from_str(&runtime.dispatch_json(&cmd.to_string(), NOW)).unwrap();
        assert!(snap["error"].is_null(), "{cmd} failed: {snap}");
    }

    let cloud_interrupted_id = "cloud-interrupted-partial";
    runtime
        .commit(|w| {
            w.insert_record(
                cloud_interrupted_id.into(),
                "Cloud Interrupted Partial".into(),
                RecordOrigin::Microphone,
                0,
                NOW,
                3_000,
            )?;
            w.bind_speech_engine(cloud_interrupted_id, SpeechEngine::Cloud)?;
            let key = w.begin_analysis(cloud_interrupted_id, AnalysisStage::Transcribing)?;
            w.accept_transcript(&key, "seg-1", "云端中断前已保存", 0, 1_000, "cloud-live")?;
            w.interrupt_pending();
            Ok(())
        })
        .unwrap();
    save_silent_pcm_wav(&sandbox.0, cloud_interrupted_id, 3_000);
    assert!(matches!(
        runtime.record(cloud_interrupted_id).unwrap().analysis,
        AnalysisState::Interrupted {
            stage: Some(AnalysisStage::Transcribing),
            ..
        }
    ));

    let count_before_cloud = runtime.query_records(RecordQuery::All).len();
    let skip_cloud_interrupted = call_mcp_ok(
        &mut runtime,
        "manage_record",
        json!({"record_id": cloud_interrupted_id, "action": "transcribe", "if_idle": true}),
        NOW + 1,
    );
    assert_eq!(skip_cloud_interrupted["ok"], true);
    assert_eq!(
        skip_cloud_interrupted["skipped"], true,
        "Cloud-bound interrupted partial must skip under if_idle instead of spawning retry copy (records before={count_before_cloud}, after={}): {skip_cloud_interrupted}",
        runtime.query_records(RecordQuery::All).len()
    );
    assert_eq!(skip_cloud_interrupted["reason"], "already_transcribed");
    assert_eq!(
        runtime.query_records(RecordQuery::All).len(),
        count_before_cloud,
        "Cloud-bound interrupted partial must not create -retry- copies"
    );
    assert!(runtime.processing.test_pending_is_empty());
    assert_eq!(
        asr_listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    let switch_local: Value = serde_json::from_str(
        &runtime.dispatch_json(
            &json!({"type": "configure_speech", "engine": "apple_speech"}).to_string(),
            NOW + 1,
        ),
    )
    .unwrap();
    assert!(switch_local["error"].is_null(), "{switch_local}");
    let skip_cloud_bound_under_local_default = call_mcp_ok(
        &mut runtime,
        "manage_record",
        json!({"record_id": cloud_interrupted_id, "action": "transcribe", "if_idle": true}),
        NOW + 2,
    );
    assert_eq!(skip_cloud_bound_under_local_default["ok"], true);
    assert_eq!(skip_cloud_bound_under_local_default["skipped"], true);
    assert_eq!(
        skip_cloud_bound_under_local_default["reason"],
        "already_transcribed"
    );
    assert_eq!(runtime.query_records(RecordQuery::All).len(), count_before_cloud);
    assert!(runtime.processing.test_pending_is_empty());

    let switch_cloud: Value = serde_json::from_str(
        &runtime.dispatch_json(
            &json!({"type": "configure_speech", "engine": "cloud"}).to_string(),
            NOW + 2,
        ),
    )
    .unwrap();
    assert!(switch_cloud["error"].is_null(), "{switch_cloud}");

    let failed_partial_id = "failed-partial-under-cloud";
    runtime
        .commit(|w| {
            w.insert_record(
                failed_partial_id.into(),
                "Failed Partial Under Cloud".into(),
                RecordOrigin::Bean,
                201,
                NOW + 3,
                3_000,
            )?;
            w.bind_speech_engine(failed_partial_id, SpeechEngine::AppleSpeech)?;
            let key = w.begin_analysis(failed_partial_id, AnalysisStage::Transcribing)?;
            w.accept_transcript(&key, "seg-1", "失败前已保存", 0, 1_000, "apple-speech")?;
            w.fail_analysis(&key, "转写中断失败")?;
            Ok(())
        })
        .unwrap();
    save_silent_pcm_wav(&sandbox.0, failed_partial_id, 3_000);
    assert!(matches!(
        runtime.record(failed_partial_id).unwrap().analysis,
        AnalysisState::Failed {
            stage: Some(AnalysisStage::Transcribing),
            ..
        }
    ));

    let count_before_failed = runtime.query_records(RecordQuery::All).len();
    let skip_failed_under_cloud = call_mcp_ok(
        &mut runtime,
        "manage_record",
        json!({"record_id": failed_partial_id, "action": "transcribe", "if_idle": true}),
        NOW + 4,
    );
    assert_eq!(skip_failed_under_cloud["ok"], true);
    assert_eq!(
        skip_failed_under_cloud["skipped"], true,
        "Failed partial under Cloud default must skip under if_idle instead of spawning retry copy (records before={count_before_failed}, after={}): {skip_failed_under_cloud}",
        runtime.query_records(RecordQuery::All).len()
    );
    assert_eq!(skip_failed_under_cloud["reason"], "already_transcribed");
    assert_eq!(
        runtime.query_records(RecordQuery::All).len(),
        count_before_failed,
        "Failed partial under Cloud default must not create -retry- copies"
    );
    assert!(runtime.processing.test_pending_is_empty());
    assert_eq!(
        asr_listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    let bound_apple_id = "bound-apple-interrupted-under-cloud";
    runtime
        .commit(|w| {
            w.insert_record(
                bound_apple_id.into(),
                "Bound Apple Interrupted Under Cloud".into(),
                RecordOrigin::Bean,
                202,
                NOW + 5,
                3_000,
            )?;
            w.bind_speech_engine(bound_apple_id, SpeechEngine::AppleSpeech)?;
            let key = w.begin_analysis(bound_apple_id, AnalysisStage::Transcribing)?;
            w.accept_transcript(&key, "seg-1", "本机已保存前半段", 0, 1_000, "apple-speech")?;
            w.interrupt_pending();
            Ok(())
        })
        .unwrap();
    save_silent_pcm_wav(&sandbox.0, bound_apple_id, 3_000);

    let count_before_apple = runtime.query_records(RecordQuery::All).len();
    let resume_bound_apple = call_mcp_ok(
        &mut runtime,
        "manage_record",
        json!({"record_id": bound_apple_id, "action": "transcribe", "if_idle": true}),
        NOW + 6,
    );
    assert_eq!(resume_bound_apple["ok"], true);
    assert!(
        resume_bound_apple.get("skipped").is_none(),
        "Bound AppleSpeech interrupted partial must resume in place even when default engine is Cloud: {resume_bound_apple}"
    );
    assert_eq!(
        runtime.query_records(RecordQuery::All).len(),
        count_before_apple,
        "Bound AppleSpeech in-place resume must not create a copy"
    );
    assert!(matches!(
        runtime.record(bound_apple_id).unwrap().analysis,
        AnalysisState::Pending {
            stage: AnalysisStage::Transcribing,
            ..
        }
    ));
    assert_eq!(runtime.active_local_speech_jobs().len(), 1);
    assert_eq!(runtime.active_local_speech_jobs()[0].record_id, bound_apple_id);
    assert_eq!(runtime.active_local_speech_jobs()[0].engine, "apple_speech");
    assert!(runtime.processing.test_pending_is_empty());
    assert_eq!(
        asr_listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    complete_active_apple_speech_job(&mut runtime, "本机补全后半段", NOW + 7);
    let completed_apple = runtime.record(bound_apple_id).unwrap();
    assert_eq!(completed_apple.aggregate.spine.len(), 2);
    assert!(matches!(completed_apple.analysis, AnalysisState::Idle));

    let skip_completed_apple = call_mcp_ok(
        &mut runtime,
        "manage_record",
        json!({"record_id": bound_apple_id, "action": "transcribe", "if_idle": true}),
        NOW + 8,
    );
    assert_eq!(skip_completed_apple["ok"], true);
    assert_eq!(skip_completed_apple["skipped"], true);
    assert_eq!(skip_completed_apple["reason"], "already_transcribed");
    assert_eq!(runtime.query_records(RecordQuery::All).len(), count_before_apple);
}

#[test]
fn mcp_device_status_and_record_highlights_filters_expose_pr4_fields() {
    let sandbox = Sandbox::new();
    let inbox_dir = sandbox.0.join("mcp-inbox");
    fs::create_dir_all(&inbox_dir).unwrap();
    let mut runtime = KoeRuntime::open(&sandbox.0).unwrap();

    let _ = runtime.dispatch_json(
        &json!({
            "type": "configure_inbox_sync",
            "enabled": true,
            "inboxDir": inbox_dir.to_string_lossy()
        })
        .to_string(),
        NOW,
    );
    let _ = runtime.dispatch_json(
        &json!({
            "type": "set_local_audio_retention_days",
            "days": 14
        })
        .to_string(),
        NOW + 1,
    );

    let dev_status = match runtime
        .call_mcp_tool_step("device_status", &json!({}), NOW + 2)
        .unwrap()
    {
        McpToolCallState::Completed(Ok(v)) => v,
        other => panic!("device_status failed: {other:?}"),
    };
    assert_eq!(dev_status["connected"], false);
    assert_eq!(dev_status["deviceName"], "Soundcore Work");
    assert_eq!(dev_status["secondaryHardware"]["kind"], "dji_mic_mini_2s");
    assert_eq!(dev_status["secondaryHardware"]["connected"], false);
    assert_eq!(dev_status["secondaryHardware"]["audioReady"], false);
    assert!(dev_status["secondaryHardware"]["deviceName"].is_null());
    assert!(dev_status["secondaryHardware"]["firmwareVersion"].is_null());
    assert!(dev_status["secondaryHardware"]["rxBatteryLevel"].is_null());
    assert!(dev_status["secondaryHardware"]["rxChannelMode"].is_null());
    assert_eq!(dev_status["secondaryHardware"]["onlineTransmitters"], 0);
    assert_eq!(dev_status["secondaryHardware"]["mountedCaseVolumes"], 0);
    assert_eq!(dev_status["secondaryHardware"]["caseImporting"], false);

    assert_eq!(
        dev_status["inboxSyncStatus"]["localAudioRetentionDays"],
        14
    );
    assert_eq!(dev_status["inboxSyncStatus"]["enabled"], true);
    assert_eq!(
        dev_status["inboxSyncStatus"]["inboxDir"],
        inbox_dir.to_string_lossy().as_ref()
    );
    assert_eq!(dev_status["inboxSyncStatus"]["pendingTransitCount"], 0);
    assert_eq!(dev_status["inboxSyncStatus"]["ingestedCount"], 0);
    assert_eq!(dev_status["inboxSyncStatus"]["exportedCount"], 0);
    assert_eq!(dev_status["inboxSyncStatus"]["outboxPendingFiles"], json!([]));

    let plain_note = match runtime
        .call_mcp_tool_step(
            "create_note",
            &json!({"title": "普通笔记", "text": "没有重点标记的段落。"}),
            NOW + 3,
        )
        .unwrap()
    {
        McpToolCallState::Completed(Ok(v)) => v["id"].as_str().unwrap().to_owned(),
        other => panic!("create_note plain failed: {other:?}"),
    };
    let starred_note = match runtime
        .call_mcp_tool_step(
            "create_note",
            &json!({"title": "重点笔记", "text": "包含重要行动项的段落。"}),
            NOW + 4,
        )
        .unwrap()
    {
        McpToolCallState::Completed(Ok(v)) => v["id"].as_str().unwrap().to_owned(),
        other => panic!("create_note starred failed: {other:?}"),
    };
    let _ = runtime
        .call_mcp_tool_step(
            "annotate_segment",
            &json!({"record_id": starred_note, "segment_id": "S1", "kind": "highlight"}),
            NOW + 5,
        )
        .unwrap();

    let conflict_err = runtime
        .call_mcp_tool_step(
            "list_records",
            &json!({"has_highlights": true, "hasHighlights": false}),
            NOW + 6,
        )
        .unwrap_err();
    assert_eq!(conflict_err.code, -32602);

    let only_starred = match runtime
        .call_mcp_tool_step("list_records", &json!({"has_highlights": true}), NOW + 6)
        .unwrap()
    {
        McpToolCallState::Completed(Ok(v)) => v,
        other => panic!("list_records starred failed: {other:?}"),
    };
    assert_eq!(only_starred["total"], 1);
    assert_eq!(only_starred["records"][0]["id"], starred_note);
    assert_eq!(only_starred["records"][0]["hasHighlights"], true);

    let only_plain = match runtime
        .call_mcp_tool_step("list_records", &json!({"hasHighlights": false}), NOW + 6)
        .unwrap()
    {
        McpToolCallState::Completed(Ok(v)) => v,
        other => panic!("list_records plain failed: {other:?}"),
    };
    assert_eq!(only_plain["total"], 1);
    assert_eq!(only_plain["records"][0]["id"], plain_note);
    assert_eq!(only_plain["records"][0]["hasHighlights"], false);

    let starred_detail = match runtime
        .call_mcp_tool_step("get_record", &json!({"record_id": starred_note}), NOW + 7)
        .unwrap()
    {
        McpToolCallState::Completed(Ok(v)) => v,
        other => panic!("get_record starred failed: {other:?}"),
    };
    assert_eq!(starred_detail["hasHighlights"], true);

    let plain_detail = match runtime
        .call_mcp_tool_step("get_record", &json!({"record_id": plain_note}), NOW + 7)
        .unwrap()
    {
        McpToolCallState::Completed(Ok(v)) => v,
        other => panic!("get_record plain failed: {other:?}"),
    };
    assert_eq!(plain_detail["hasHighlights"], false);
}
