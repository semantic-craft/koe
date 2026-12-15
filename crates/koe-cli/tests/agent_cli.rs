#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use koe_host_api::HostSessionGuard;
use koe_runtime::resolve_bridge_socket_path;
use serde_json::{json, Value};

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let base = std::env::temp_dir()
            .canonicalize()
            .unwrap_or_else(|_| std::env::temp_dir());
        let dir = base.join(format!(
            "ka-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

fn write_test_wav(path: &Path) {
    let pcm_bytes = vec![0u8; 3200];
    let mut wav = koe_engine::wav::OpusWave::wav_header(pcm_bytes.len() as u32).to_vec();
    wav.extend_from_slice(&pcm_bytes);
    fs::write(path, wav).unwrap();
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_cli(workspace: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_koe"))
        .args(args)
        .arg("--workspace")
        .arg(workspace)
        .output()
        .unwrap()
}

fn run_cli_json(workspace: &Path, args: &[&str]) -> Value {
    let out = run_cli(workspace, args);
    assert!(
        out.status.success(),
        "command {:?} failed: stderr={} stdout={}",
        args,
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "command {:?} emitted invalid JSON ({e}): {}",
            args,
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

fn run_cli_stdin(workspace: &Path, args: &[&str], stdin_body: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_koe"))
        .args(args)
        .arg("--workspace")
        .arg(workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(stdin_body.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn tool_list_and_schema_work_offline_without_locking_and_online_over_bridge() {
    let ws = TempWorkspace::new();
    let lock_path = ws.0.join(".koe-workspace.lock");

    let list = run_cli_json(&ws.0, &["tool", "list", "--json"]);
    assert_eq!(list["count"], 28);
    assert_eq!(list["tools"].as_array().unwrap().len(), 28);
    assert!(
        !lock_path.exists(),
        "offline tool list must not lock workspace"
    );

    let all_schemas = run_cli_json(&ws.0, &["tool", "schema"]);
    assert_eq!(all_schemas["count"], 28);
    assert!(!lock_path.exists());

    let one_schema = run_cli_json(&ws.0, &["tool", "schema", "get_workspace_view", "--json"]);
    assert_eq!(one_schema["name"], "get_workspace_view");
    assert_eq!(one_schema["annotations"]["readOnlyHint"], true);
    assert!(one_schema["inputSchema"]["properties"]["view"].is_object());
    assert!(!lock_path.exists());

    let missing_schema = run_cli(&ws.0, &["tool", "schema", "does_not_exist"]);
    assert!(!missing_schema.status.success());
    assert!(!lock_path.exists());

    let offline_bridge_only = run_cli(&ws.0, &["tool", "list", "--bridge-only"]);
    assert!(!offline_bridge_only.status.success());
    let err: Value = serde_json::from_slice(&offline_bridge_only.stderr).unwrap();
    assert!(err["error"].as_str().unwrap().contains("Koe.app is not running"));
    assert!(!lock_path.exists());

    let guard = HostSessionGuard::open(&ws.0).expect("live host session must open");
    assert!(resolve_bridge_socket_path(&ws.0).is_some_and(|sock| sock.exists()));
    let online_list = run_cli_json(&ws.0, &["tool", "list", "--bridge-only", "--json"]);
    assert_eq!(online_list["count"], 28);
    let online_schema = run_cli_json(&ws.0, &["tool", "schema", "ui_control", "--bridge-only"]);
    assert_eq!(online_schema["name"], "ui_control");
    drop(guard);
}

#[test]
fn tool_call_supports_json_args_stdin_and_rejects_non_objects() {
    let ws = TempWorkspace::new();

    let created = run_cli_json(
        &ws.0,
        &[
            "tool",
            "call",
            "create_note",
            "--json",
            r#"{"title":"架构周会","text":"第一段讨论 MCP 统一 CLI。"}"#,
        ],
    );
    let record_id = created["id"].as_str().unwrap().to_owned();

    let fetched = run_cli_json(
        &ws.0,
        &[
            "tool",
            "call",
            "get_record",
            "--args",
            &json!({"record_id": record_id}).to_string(),
            "--json",
        ],
    );
    assert_eq!(fetched["id"], record_id);

    let brief = run_cli_json(&ws.0, &["tool", "call", "get_today_brief", "--json"]);
    assert!(brief["today"].is_object() || brief["recentRecords"].is_array());

    let stdin_out = run_cli_stdin(
        &ws.0,
        &["tool", "call", "search", "--stdin"],
        r#"{"query":"统一 CLI","limit":5}"#,
    );
    assert!(
        stdin_out.status.success(),
        "{}",
        String::from_utf8_lossy(&stdin_out.stderr)
    );
    let stdin_val: Value = serde_json::from_slice(&stdin_out.stdout).unwrap();
    assert_eq!(stdin_val["sources"][0]["recordId"], record_id);

    for bad in ["[1,2]", "42", "\"text\"", "true", "null"] {
        let out = run_cli(&ws.0, &["tool", "call", "list_records", "--json", bad]);
        assert!(
            !out.status.success(),
            "non-object payload {bad} must be rejected"
        );
    }
}

#[test]
fn enhanced_search_filters_by_date_speaker_and_mode() {
    let ws = TempWorkspace::new();
    let guard = HostSessionGuard::open(&ws.0).expect("live host session must open");
    assert!(resolve_bridge_socket_path(&ws.0).is_some_and(|sock| sock.exists()));

    let note1 = run_cli_json(
        &ws.0,
        &[
            "tool",
            "call",
            "create_note",
            "--bridge-only",
            "--json",
            r#"{"title":"甲方案","text":"量子协议对齐检查清单"}"#,
        ],
    );
    let id1 = note1["id"].as_str().unwrap().to_owned();
    let _ = run_cli_json(
        &ws.0,
        &["set-speaker", "--record", &id1, "S1", "张三", "--json"],
    );

    let note2 = run_cli_json(
        &ws.0,
        &[
            "tool",
            "call",
            "create_note",
            "--bridge-only",
            "--json",
            r#"{"title":"乙方案","text":"量子协议对齐检查清单"}"#,
        ],
    );
    let id2 = note2["id"].as_str().unwrap().to_owned();
    let _ = run_cli_json(
        &ws.0,
        &["set-speaker", "--record", &id2, "S1", "李四", "--json"],
    );
    let _ = run_cli_json(
        &ws.0,
        &[
            "capture",
            "promote-to-meeting",
            "--record",
            &id2,
            "--bridge-only",
        ],
    );

    let by_speaker = run_cli_json(
        &ws.0,
        &[
            "search",
            "量子协议",
            "--speaker",
            "张三",
            "--bridge-only",
            "--json",
        ],
    );
    let sp_sources = by_speaker["sources"].as_array().unwrap();
    assert_eq!(sp_sources.len(), 1);
    assert_eq!(sp_sources[0]["recordId"], id1);

    let by_mode = run_cli_json(
        &ws.0,
        &[
            "search",
            "量子协议",
            "--mode",
            "meeting",
            "--bridge-only",
            "--json",
        ],
    );
    let mode_sources = by_mode["sources"].as_array().unwrap();
    assert_eq!(mode_sources.len(), 1);
    assert_eq!(mode_sources[0]["recordId"], id2);

    let future_only = run_cli_json(
        &ws.0,
        &[
            "search",
            "量子协议",
            "--date-from",
            "2099-01-01",
            "--date-to",
            "2099-12-31",
            "--bridge-only",
        ],
    );
    assert!(future_only["sources"].as_array().unwrap().is_empty());

    let bad_ask = run_cli(&ws.0, &["ask", "量子协议", "--mode", "meeting"]);
    assert!(!bad_ask.status.success());

    drop(guard);
}

#[test]
fn short_commands_cover_view_ui_capture_playback_import_export_trash_settings_rollup_and_dji() {
    let ws = TempWorkspace::new();
    let guard = HostSessionGuard::open(&ws.0).expect("live host session must open");
    assert!(resolve_bridge_socket_path(&ws.0).is_some_and(|sock| sock.exists()));

    let overview = run_cli_json(&ws.0, &["view", "overview", "--bridge-only", "--json"]);
    assert_eq!(overview["view"], "overview");
    let settings_view = run_cli_json(&ws.0, &["view", "settings", "--bridge-only"]);
    assert_eq!(settings_view["view"], "settings");

    let import_src = ws.0.join("meeting-note.txt");
    fs::write(&import_src, "第一行：确认签名包内建 CLI 分发方案。").unwrap();
    let imported = run_cli_json(
        &ws.0,
        &[
            "import",
            import_src.to_str().unwrap(),
            "--bridge-only",
            "--json",
        ],
    );
    assert_eq!(imported["ok"], true);
    let rec_id = imported["recordId"].as_str().unwrap().to_owned();

    let nav = run_cli_json(&ws.0, &["ui", "navigate", "records", "--bridge-only"]);
    assert_eq!(nav["page"], "records");
    let sel = run_cli_json(&ws.0, &["ui", "select-record", &rec_id, "--bridge-only"]);
    assert_eq!(sel["selectedRecordId"], rec_id);
    let src = run_cli_json(
        &ws.0,
        &["ui", "open-source", &rec_id, "S1", "--bridge-only"],
    );
    assert_eq!(src["focusSegmentId"], "S1");
    let _ = run_cli_json(&ws.0, &["ui", "back", "--bridge-only"]);
    let _ = run_cli_json(
        &ws.0,
        &["ui", "select-all-day-date", "2026-12-14", "--bridge-only"],
    );
    let _ = run_cli_json(&ws.0, &["ui", "select-quick-note", "--bridge-only"]);
    let _ = run_cli_json(&ws.0, &["ui", "select-live-minutes", "--bridge-only"]);
    let _ = run_cli_json(
        &ws.0,
        &["ui", "search", "签名包", "--limit", "5", "--bridge-only"],
    );
    let _ = run_cli_json(&ws.0, &["ui", "set-record-window", "30", "--bridge-only"]);
    let _ = run_cli_json(&ws.0, &["ui", "set-record-window", "all", "--bridge-only"]);
    let _ = run_cli_json(
        &ws.0,
        &[
            "ui",
            "set-ask-scope",
            "record",
            "--record",
            &rec_id,
            "--bridge-only",
        ],
    );
    let _ = run_cli_json(&ws.0, &["ui", "set-ask-scope", "all", "--bridge-only"]);
    let _ = run_cli_json(&ws.0, &["ui", "clear-error", "--bridge-only"]);

    let win_show = run_cli_json(&ws.0, &["ui", "window", "show", "--bridge-only"]);
    assert_eq!(win_show["windowAction"], "show");
    let seq1 = win_show["windowRequestSeq"].as_u64().unwrap();
    assert!(seq1 >= 1);
    let win_focus = run_cli_json(&ws.0, &["ui", "window", "focus", "--bridge-only"]);
    assert_eq!(win_focus["windowAction"], "focus");
    assert_eq!(win_focus["windowRequestSeq"].as_u64().unwrap(), seq1 + 1);
    let win_status = run_cli_json(&ws.0, &["ui", "window", "status", "--bridge-only"]);
    assert_eq!(win_status["lastWindowAction"], "focus");
    assert_eq!(win_status["windowRequestSeq"].as_u64().unwrap(), seq1 + 1);

    let live_snap: Value = serde_json::from_str(&guard.snapshot_json(1_800_000_000).unwrap()).unwrap();
    assert_eq!(live_snap["lifecycle"]["windowRequestSeq"], seq1 + 1);
    assert_eq!(live_snap["lifecycle"]["windowRequestAction"], "focus");

    let sys_audio = run_cli_json(
        &ws.0,
        &["capture", "set-system-audio", "--enabled", "false", "--bridge-only"],
    );
    assert_eq!(sys_audio["ok"], true);

    let wav_src = ws.0.join("sample.wav");
    write_test_wav(&wav_src);
    let wav_imported = run_cli_json(
        &ws.0,
        &["import", wav_src.to_str().unwrap(), "--bridge-only"],
    );
    assert_eq!(wav_imported["ok"], true);
    let pb_play = run_cli_json(&ws.0, &["playback", "play", "--bridge-only"]);
    assert_eq!(pb_play["ok"], true);
    let pb_seek = run_cli_json(
        &ws.0,
        &["playback", "seek", "--position-ms", "100", "--bridge-only"],
    );
    assert_eq!(pb_seek["ok"], true);
    let pb_lane = run_cli_json(
        &ws.0,
        &["playback", "select-lane", "--lane", "mix", "--bridge-only"],
    );
    assert_eq!(pb_lane["ok"], true);
    let pb_pause = run_cli_json(&ws.0, &["playback", "pause", "--bridge-only"]);
    assert_eq!(pb_pause["ok"], true);

    let rollup_get = run_cli_json(&ws.0, &["rollup", "get", "2026-12-14", "--bridge-only"]);
    assert_eq!(rollup_get["ok"], true);
    assert_eq!(rollup_get["date"], "2026-12-14");

    let export_file = ws.0.join("exported.md");
    let exp_ws = run_cli_json(
        &ws.0,
        &[
            "export",
            "workspace",
            export_file.to_str().unwrap(),
            "--record",
            &rec_id,
            "--no-analysis",
            "--no-sources",
            "--bridge-only",
        ],
    );
    assert_eq!(exp_ws["ok"], true);
    assert!(export_file.is_file());

    let export_dir = ws.0.join("exported-batch");
    fs::create_dir_all(&export_dir).unwrap();
    let exp_rec = run_cli_json(
        &ws.0,
        &[
            "export",
            "records",
            export_dir.to_str().unwrap(),
            &rec_id,
            "--bridge-only",
        ],
    );
    assert_eq!(exp_rec["ok"], true);

    let ret = run_cli_json(
        &ws.0,
        &["settings", "retention", "--days", "14", "--bridge-only", "--json"],
    );
    assert_eq!(ret["days"], 14);
    let pol = run_cli_json(
        &ws.0,
        &["settings", "audio-policy", "local_only", "--bridge-only"],
    );
    assert_eq!(pol["policy"], "local_only");
    let inbox_dir = ws.0.join("inbox");
    fs::create_dir_all(&inbox_dir).unwrap();
    let inbox_cfg = run_cli_json(
        &ws.0,
        &[
            "settings",
            "inbox-sync",
            "--enabled",
            "true",
            "--inbox-dir",
            inbox_dir.to_str().unwrap(),
            "--bridge-only",
        ],
    );
    assert_eq!(inbox_cfg["ok"], true);
    let inbox_poll = run_cli_json(&ws.0, &["settings", "inbox-poll", "--bridge-only"]);
    assert_eq!(inbox_poll["inboxAction"], "poll");
    let prov = run_cli_json(
        &ws.0,
        &[
            "settings",
            "provider",
            "--json",
            r#"{"model":"deepseek-flash","enable_thinking":false}"#,
            "--bridge-only",
        ],
    );
    assert_eq!(prov["ok"], true);
    let cred_attempt = run_cli(
        &ws.0,
        &[
            "settings",
            "provider",
            "--json",
            r#"{"api_key":"sk-forbidden"}"#,
            "--bridge-only",
        ],
    );
    assert!(!cred_attempt.status.success());

    let _ = run_cli_json(
        &ws.0,
        &[
            "tool",
            "call",
            "manage_record",
            "--bridge-only",
            "--json",
            &json!({"record_id": rec_id, "action": "trash"}).to_string(),
        ],
    );
    let trash_list = run_cli_json(&ws.0, &["trash", "list", "--bridge-only"]);
    assert_eq!(trash_list["count"], 1);

    let prep = run_cli_json(&ws.0, &["trash", "prepare-purge", &rec_id, "--bridge-only"]);
    let tok = prep["confirmToken"].as_str().unwrap().to_owned();
    let bad_purge = run_cli(
        &ws.0,
        &[
            "trash",
            "purge",
            &rec_id,
            "--confirm-token",
            "wrong-token",
            "--bridge-only",
        ],
    );
    assert!(!bad_purge.status.success());
    let purged = run_cli_json(
        &ws.0,
        &[
            "trash",
            "purge",
            &rec_id,
            "--confirm-token",
            &tok,
            "--bridge-only",
        ],
    );
    assert_eq!(purged["ok"], true);
    assert_eq!(purged["purgedCount"], 1);

    let dji_missing_tok = run_cli(&ws.0, &["dji", "clean-volume", "vol-1", "--bridge-only"]);
    assert!(!dji_missing_tok.status.success());
    let dji_remember = run_cli(&ws.0, &["dji", "remember-volume", "vol-missing", "--bridge-only"]);
    assert!(!dji_remember.status.success());

    drop(guard);
}

#[test]
fn device_wifi_sync_rejects_bridge_only_and_active_koe_bridge() {
    let ws = TempWorkspace::new();

    let bridge_only = run_cli(
        &ws.0,
        &[
            "device",
            "wifi-sync",
            "--bridge-only",
            "--host",
            "192.168.43.1",
            "--file-id",
            "1",
        ],
    );
    assert!(!bridge_only.status.success());
    let err: Value = serde_json::from_slice(&bridge_only.stderr).unwrap();
    assert!(err["error"].as_str().unwrap().contains("--bridge-only"));

    let guard = HostSessionGuard::open(&ws.0).expect("live host session must open");
    assert!(resolve_bridge_socket_path(&ws.0).is_some_and(|sock| sock.exists()));
    let while_online = run_cli(
        &ws.0,
        &[
            "device",
            "wifi-sync",
            "--host",
            "192.168.43.1",
            "--file-id",
            "1",
        ],
    );
    assert!(!while_online.status.success());
    let online_err: Value = serde_json::from_slice(&while_online.stderr).unwrap();
    assert!(
        online_err["error"].as_str().unwrap().contains("Koe.app"),
        "expected bridge active error, got: {online_err}"
    );
    drop(guard);
}

#[test]
fn offline_one_shot_cli_rejects_memory_only_two_step_destructive_commands() {
    let ws = TempWorkspace::new();
    let created = run_cli_json(
        &ws.0,
        &[
            "tool",
            "call",
            "create_note",
            "--json",
            r#"{"title":"离线删除测试","text":"验证离线单次 CLI 拒绝签发会失效的确认令牌。"}"#,
        ],
    );
    let rec_id = created["id"].as_str().unwrap().to_owned();
    let _ = run_cli_json(
        &ws.0,
        &[
            "tool",
            "call",
            "manage_record",
            "--json",
            &json!({"record_id": rec_id, "action": "trash"}).to_string(),
        ],
    );

    let offline_prep = run_cli(&ws.0, &["trash", "prepare-purge", &rec_id]);
    assert!(
        !offline_prep.status.success(),
        "offline one-shot trash prepare-purge must fail rather than minting a dead token"
    );
    let prep_err: Value = serde_json::from_slice(&offline_prep.stderr).unwrap();
    let prep_msg = prep_err["error"].as_str().unwrap();
    assert!(
        prep_msg.contains("Koe.app") && prep_msg.contains("mcp-stdio"),
        "unexpected offline prepare-purge error: {prep_msg}"
    );

    let offline_tool = run_cli(
        &ws.0,
        &[
            "tool",
            "call",
            "prepare_destructive_action",
            "--json",
            r#"{"operation":"empty_trash"}"#,
        ],
    );
    assert!(!offline_tool.status.success());
    let tool_err: Value = serde_json::from_slice(&offline_tool.stderr).unwrap();
    assert!(tool_err["error"].as_str().unwrap().contains("Koe.app"));

    let offline_purge = run_cli(
        &ws.0,
        &["trash", "purge", &rec_id, "--confirm-token", "dead-token"],
    );
    assert!(!offline_purge.status.success());
    let purge_err: Value = serde_json::from_slice(&offline_purge.stderr).unwrap();
    assert!(purge_err["error"].as_str().unwrap().contains("Koe.app"));

    let offline_clean = run_cli(
        &ws.0,
        &["dji", "clean-volume", "vol-1", "--confirm-token", "dead-token"],
    );
    assert!(!offline_clean.status.success());
    let clean_err: Value = serde_json::from_slice(&offline_clean.stderr).unwrap();
    assert!(clean_err["error"].as_str().unwrap().contains("Koe.app"));

    let restored = run_cli_json(&ws.0, &["trash", "restore", &rec_id]);
    assert_eq!(restored["ok"], true);
}

#[test]
fn help_documents_28_mcp_tools_and_new_agent_commands() {
    let out = Command::new(env!("CARGO_BIN_EXE_koe"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("28"), "help must reference 28 MCP tools: {text}");
    assert!(!text.contains("17 个"), "stale 17 tool count remained in help: {text}");
    for cmd in ["tool list", "tool schema", "tool call", "view", "capture", "playback", "ui", "rollup", "export", "trash", "dji", "settings"] {
        assert!(text.contains(cmd), "help missing command {cmd}");
    }
}
