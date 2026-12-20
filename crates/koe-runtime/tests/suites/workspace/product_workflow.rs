#![allow(clippy::unwrap_used, clippy::expect_used)]

use koe_runtime::KoeRuntime;
use serde_json::{json, Value};

use super::common::{create_note, dispatch_ok, write_wav, Sandbox, NOW};

fn sandbox() -> Sandbox {
    Sandbox::new("koe-product-flow")
}

fn command(runtime: &mut KoeRuntime, value: Value) -> Value {
    dispatch_ok(runtime, value, NOW)
}

fn note(runtime: &mut KoeRuntime, title: &str, text: &str) -> String {
    create_note(runtime, title, text, NOW)
}

#[test]
fn records_reviewed_items_and_untimed_highlights_survive_reopen() {
    let dir = sandbox();
    let mut runtime = dir.open();
    assert_eq!(runtime.snapshot(NOW)["records"], json!([]));
    let first = note(&mut runtime, "Project Alpha", "Alpha delivery on Friday.");
    let second = note(
        &mut runtime,
        "Project Beta",
        "Send the prototype Friday.\nKeep the interface simple.",
    );
    let task = command(&mut runtime, json!({"type":"create_task","recordId":second,"segmentId":"S1"}))
        ["tasks"][0]["id"]
        .clone();
    command(&mut runtime, json!({"type":"complete_task","itemId":task,"completed":true}));
    command(&mut runtime, json!({"type":"save_memory","recordId":second,"segmentId":"S2"}));
    command(&mut runtime, json!({"type":"add_highlight","recordId":second,"segmentId":"S2"}));
    let selected = command(&mut runtime, json!({"type":"select_record","recordId":first}));
    assert_eq!(selected["detail"]["segments"][0]["text"], "Alpha delivery on Friday.");
    drop(runtime);

    let mut reopened = dir.open();
    let result = command(&mut reopened, json!({"type":"select_record","recordId":second}));
    assert_eq!(result["records"].as_array().unwrap().len(), 2);
    assert_eq!(result["detail"]["segments"][0]["text"], "Send the prototype Friday.");
    assert_eq!(result["tasks"][0]["completed"], true);
    assert_eq!(result["memories"][0]["state"], "accepted");
    assert_eq!(result["detail"]["highlights"].as_array().unwrap().len(), 1);
    assert_eq!(result["detail"]["highlights"][0]["segmentId"], "S2");
}

#[test]
fn source_navigation_and_back_preserve_grounded_global_conversation() {
    let dir = sandbox();
    let mut runtime = dir.open();
    note(&mut runtime, "Blue", "蓝色原型用于首页。");
    let target = note(&mut runtime, "Orange", "橙色原型用于录音详情。");
    let answer = command(
        &mut runtime,
        json!({"type":"ask","question":"橙色","scope":"all","recordId":null}),
    );
    let message = answer["ask"]["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(message["mode"], "retrieval");
    let source = &message["sources"][0];
    assert_eq!(source["recordId"], target);
    let opened = command(
        &mut runtime,
        json!({"type":"open_source","recordId":target,"segmentId":source["segmentId"]}),
    );
    assert_eq!(opened["section"], "detail");
    let back = command(&mut runtime, json!({"type":"back"}));
    assert_eq!(back["section"], "ask");
    assert_eq!(back["ask"]["messages"], answer["ask"]["messages"]);
    // Cross-scope empty grounding is covered by koe-engine::product_workflow.
}

#[test]
fn failed_save_is_visible_and_does_not_publish_uncommitted_record() {
    let dir = sandbox();
    let mut runtime = dir.open();
    let _block = koe_client_base::fault_injection::arm_persistent_fs_fault(
        koe_client_base::fault_injection::FsFaultPoint::AtomicRename,
        "simulated blocked storage",
    );
    let value: Value = serde_json::from_str(&runtime.dispatch_json(
        r#"{"type":"create_note","title":"Blocked","text":"Must not be acknowledged"}"#,
        NOW,
    ))
    .unwrap();
    assert!(value["error"].is_string());
    assert_eq!(value["records"], json!([]));
}

#[test]
fn stale_scan_and_gatt_disconnect_are_ignored() {
    let dir = sandbox();
    let mut runtime = dir.open();
    let mut event = |kind, id| {
        command(&mut runtime, json!({"type":"device_event","event":kind,"connectionId":id}))
            ["device"]
            .clone()
    };
    assert_eq!(event("scanning", "first")["phase"], "scanning");
    assert_eq!(event("scanning", "retry")["phase"], "scanning");
    assert_eq!(event("disconnected", "first")["phase"], "scanning");
    assert_eq!(event("ready", "retry")["phase"], "scanning");
    assert_eq!(event("disconnected", "retry")["phase"], "disconnected");

    command(&mut runtime, json!({"type":"device_event","event":"connecting","connectionId":"new"}));
    command(&mut runtime, json!({"type":"device_event","event":"ready","connectionId":"new"}));
    assert!(!runtime.drain_outbound_ble_frames().is_empty());
    let before = runtime.snapshot(NOW)["device"]["state"].clone();
    assert_eq!(
        command(&mut runtime, json!({"type":"device_event","event":"disconnected","connectionId":"old"}))
            ["device"]["state"],
        before
    );
    assert_eq!(
        command(&mut runtime, json!({"type":"device_event","event":"disconnected","connectionId":"new"}))
            ["device"]["state"],
        "未连接"
    );
}

#[test]
fn wav_import_persists_real_audio_file() {
    let dir = sandbox();
    let input = dir.0.join("input.wav");
    write_wav(&input, 0);
    let mut runtime = dir.open();
    let imported = command(&mut runtime, json!({"type":"import_file","path":input}));
    assert_eq!(imported["detail"]["durationMs"], 100);
    assert!(std::path::Path::new(imported["detail"]["audioPath"].as_str().unwrap()).exists());
    // Markdown export file persistence is covered by mode_workspaces::export_workspace_markdown_supports_record_and_all_day.
}
