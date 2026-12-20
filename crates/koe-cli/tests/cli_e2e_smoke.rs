#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

use koe_engine::{KOE_APP_BUILD, KOE_APP_VERSION, KOE_GITHUB_RELEASES_URL};
use koe_host_api::HostSessionGuard;
use koe_runtime::{resolve_bridge_socket_path, KoeRuntime};
use serde_json::{json, Value};

const EXPECTED_MCP_TOOLS: [&str; 28] = [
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

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(std::env::temp_dir().join(format!(
            "koe-cli-smoke-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )))
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
struct ShortSocketWorkspace(PathBuf);
#[cfg(unix)]
impl ShortSocketWorkspace {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = PathBuf::from("/tmp").join(format!(
            "koe-s-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        assert!(path.join("koe.sock").as_os_str().as_encoded_bytes().len() < 103);
        Self(path)
    }
}
#[cfg(unix)]
impl Drop for ShortSocketWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn cli(ws: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_koe"))
        .args(args)
        .arg("--workspace")
        .arg(ws)
        .output()
        .unwrap()
}

fn cli_json(ws: &Path, args: &[&str]) -> Value {
    let out = cli(ws, args);
    assert!(
        out.status.success(),
        "cmd {args:?} failed: stderr={} stdout={}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

fn cli_stdin(ws: &Path, args: &[&str], body: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_koe"))
        .args(args)
        .arg("--workspace")
        .arg(ws)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(body.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

fn note_fixture(ws: &Path) -> String {
    let mut rt = KoeRuntime::open(ws).unwrap();
    let res: Value = serde_json::from_str(
        &rt.dispatch_json(
            &json!({"type": "create_note", "title": "周五交付", "text": "周五交付原生界面，保留录音来源。"}).to_string(),
            1_775_000_000,
        ),
    )
    .unwrap();
    assert!(res["error"].is_null(), "{res}");
    res["detail"]["id"].as_str().unwrap().into()
}

fn write_test_wav(path: &Path) {
    let pcm = vec![0u8; 3200];
    let mut wav = koe_engine::wav::OpusWave::wav_header(pcm.len() as u32).to_vec();
    wav.extend_from_slice(&pcm);
    fs::write(path, wav).unwrap();
}

#[test]
fn cli_offline_and_flag_contracts_smoke() {
    let ws = Workspace::new();
    let id = note_fixture(&ws.0);

    assert_eq!(cli_json(&ws.0, &["status"])["records"][0]["id"], id);
    let search = cli_json(&ws.0, &["search", "原生界面"]);
    assert_eq!((search["sources"][0]["recordId"].as_str(), search["sources"][0]["segmentId"].as_str()), (Some(id.as_str()), Some("S1")));
    let ask = cli_json(&ws.0, &["ask", "原生界面"]);
    assert_eq!(ask["phase"], "ready");
    assert_eq!(ask["messages"].as_array().unwrap().last().unwrap()["mode"], "retrieval");
    assert!(!KoeRuntime::open(&ws.0).unwrap().store_state().ask_session.messages.is_empty());

    // Occupied store lock must emit stderr JSON and empty stdout.
    {
        let _owner = KoeRuntime::open(&ws.0).unwrap();
        let locked = cli(&ws.0, &["status"]);
        assert!(!locked.status.success() && locked.stdout.is_empty());
        assert!(serde_json::from_slice::<Value>(&locked.stderr).unwrap()["error"].as_str().unwrap().contains("占用"));
    }

    // Trashed record excluded from status and rejected by scoped search/ask.
    let _ = cli_json(&ws.0, &["tool", "call", "manage_record", "--json", &json!({"record_id": id, "action": "trash"}).to_string()]);
    assert!(cli_json(&ws.0, &["status"])["records"].as_array().unwrap().is_empty());
    assert!(!cli(&ws.0, &["search", "原生界面", "--record", &id]).status.success());
    assert!(!cli(&ws.0, &["ask", "原生界面", "--record", &id]).status.success());

    // Offline one-shot CLI refuses memory-only confirm-token mint/consume, keeps restore working.
    for args in [
        vec!["trash", "prepare-purge", id.as_str()],
        vec!["tool", "call", "prepare_destructive_action", "--json", r#"{"operation":"empty_trash"}"#],
        vec!["trash", "purge", id.as_str(), "--confirm-token", "dead-token"],
        vec!["dji", "clean-volume", "vol-1", "--confirm-token", "dead-token"],
    ] {
        let out = cli(&ws.0, &args);
        assert!(!out.status.success(), "{args:?} must fail offline");
        let msg = serde_json::from_slice::<Value>(&out.stderr).unwrap()["error"].as_str().unwrap().to_owned();
        assert!(msg.contains("Koe.app"), "{args:?}: {msg}");
        if args[0] == "trash" && args[1] == "prepare-purge" {
            assert!(msg.contains("mcp-stdio"), "{msg}");
        }
    }
    assert_eq!(cli_json(&ws.0, &["trash", "restore", &id])["ok"], true);

    // Offline doctor exposes app version/build/update metadata.
    let doc = cli_json(&ws.0, &["doctor"]);
    assert_eq!((doc["workspaceReadable"].as_bool(), doc["version"].as_str(), doc["build"].as_str(), doc["appUpdate"]["phase"].as_str(), doc["appUpdate"]["releaseUrl"].as_str()), (Some(true), Some(KOE_APP_VERSION), Some(KOE_APP_BUILD), Some("idle"), Some(KOE_GITHUB_RELEASES_URL)));

    // Side-effect-free flags: version / parity / benchmark --safe / verify-protocol / --help.
    for flag in ["version", "--version", "-V"] {
        let out = Command::new(env!("CARGO_BIN_EXE_koe")).arg(flag).env_remove("HOME").output().unwrap();
        assert!(out.status.success());
        let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!((parsed["name"].as_str(), parsed["version"].as_str(), parsed["build"].as_str()), (Some("koe"), Some(KOE_APP_VERSION), Some(KOE_APP_BUILD)));
    }
    let untouched = Workspace::new();
    let _ = cli_json(&untouched.0, &["version"]);
    let receipt = cli_json(&untouched.0, &["verify-protocol"]);
    assert_eq!((receipt["status"].as_str(), receipt["hardwareVerified"].as_bool()), (Some("ok"), Some(false)));
    let p1 = cli(&untouched.0, &["parity"]);
    let p2 = cli(&untouched.0, &["parity"]);
    assert!(p1.status.success() && p1.stdout == p2.stdout);
    let vectors: Vec<Value> = serde_json::from_slice(&p1.stdout).unwrap();
    assert_eq!(vectors.len(), 20);
    assert_eq!(vectors[0]["rx_count"].as_u64(), Some(2));
    assert_eq!(vectors[0]["ogg_fnv"].as_str().unwrap().len(), 16);
    let bench = cli_json(&untouched.0, &["benchmark", "--safe"]);
    assert_eq!((bench["decoded_packets"].as_u64(), bench["decrypted_bytes"].as_u64(), bench["wav_hdr_len"].as_u64()), (Some(10_000), Some(14_400_000), Some(44)));
    assert!(!untouched.0.exists(), "side-effect-free commands must not create workspace");

    let help = String::from_utf8(Command::new(env!("CARGO_BIN_EXE_koe")).arg("--help").output().unwrap().stdout).unwrap();
    assert!(help.contains("28") && !help.contains("17 个"), "{help}");
    for cmd in ["tool list", "tool schema", "tool call", "view", "capture", "playback", "ui", "rollup", "export", "trash", "dji", "settings"] {
        assert!(help.contains(cmd), "missing {cmd}");
    }
}

#[test]
fn cli_transcript_speaker_and_arg_contract_smoke() {
    let ws = Workspace::new();
    let id = {
        let mut rt = KoeRuntime::open(&ws.0).unwrap();
        let created: Value = serde_json::from_str(&rt.dispatch_json(&json!({"type": "create_note", "title": "架构评审", "text": "西卡达模块按70%灰度推进。\n周五前完成压测验收。"}).to_string(), 1_780_000_000)).unwrap();
        created["detail"]["id"].as_str().unwrap().to_owned()
    };

    // Literal leading-dash argument via `--` (`--workspace` must precede `--`).
    let dash_out = Command::new(env!("CARGO_BIN_EXE_koe"))
        .arg("--workspace")
        .arg(&ws.0)
        .args(["edit-segment", "--record", &id, "--", "S1", "- 列表项：Cicada 85%。"])
        .output()
        .unwrap();
    assert!(dash_out.status.success(), "{}", String::from_utf8_lossy(&dash_out.stderr));
    let dash: Value = serde_json::from_slice(&dash_out.stdout).unwrap();
    assert_eq!(dash["segments"][0]["text"], "- 列表项：Cicada 85%。");

    // Wrong arg count emits exact stderr JSON usage error.
    let bad_rename = cli(&ws.0, &["rename-speaker", "--record", &id, "发言人", "1", "张工"]);
    assert!(!bad_rename.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&bad_rename.stderr).unwrap()["error"], "用法：koe rename-speaker --record <ID> \"<原说话人>\" \"<新说话人>\"");

    let edited = cli_json(&ws.0, &["edit-segment", "--record", &id, "S1", "Cicada", "模块按", "85%", "灰度推进。"]);
    assert_eq!((edited["segments"][0]["originalText"].as_str(), edited["segments"][0]["isEdited"].as_bool()), (Some("西卡达模块按70%灰度推进。"), Some(true)));
    assert_eq!(cli_json(&ws.0, &["set-speaker", "--record", &id, "S1", "发言人", "1："])["segments"][0]["speaker"], "发言人 1");
    let _ = cli_json(&ws.0, &["set-speaker", "--record", &id, "S2", "发言人", "2"]);
    assert_eq!(cli_json(&ws.0, &["set-speaker", "--record", &id, "S2"])["segments"][1]["speaker"], Value::Null);
    let _ = cli_json(&ws.0, &["set-speaker", "--record", &id, "S2", "李工"]);
    assert_eq!(cli_json(&ws.0, &["set-speaker", "--record", &id, "S2", ""])["segments"][1]["speaker"], Value::Null);
    let _ = cli_json(&ws.0, &["set-speaker", "--record", &id, "S2", "发言人 2"]);
    let _ = cli_json(&ws.0, &["rename-speaker", "--record", &id, "发言人 1", "张工："]);
    assert_eq!(cli_json(&ws.0, &["rename-speaker", "--record", &id, "发言人 2", "张工"])["speakers"], json!([{"name": "张工", "segmentCount": 2, "firstSegmentId": "S1"}]));

    // Archive protection blocks edits.
    {
        let mut rt = KoeRuntime::open(&ws.0).unwrap();
        let _ = rt.dispatch_json(&json!({"type": "set_record_archived", "recordId": id, "archived": true}).to_string(), 1_780_000_001);
    }
    let blocked = cli(&ws.0, &["edit-segment", "--record", &id, "S1", "不可改"]);
    assert!(!blocked.status.success() && blocked.stdout.is_empty());
    assert!(serde_json::from_slice::<Value>(&blocked.stderr).unwrap()["error"].as_str().unwrap().contains("归档保护"));
    {
        let mut rt = KoeRuntime::open(&ws.0).unwrap();
        let _ = rt.dispatch_json(&json!({"type": "set_record_archived", "recordId": id, "archived": false}).to_string(), 1_780_000_002);
    }

    // tool call via --json / --args / --stdin, non-object rejections, speaker/mode search & ask --mode error.
    let id2 = cli_json(&ws.0, &["tool", "call", "create_note", "--json", r#"{"title":"乙","text":"Cicada 会议检查"}"#])["id"].as_str().unwrap().to_owned();
    let _ = cli_json(&ws.0, &["capture", "promote-to-meeting", "--record", &id2]);
    assert_eq!(cli_json(&ws.0, &["tool", "call", "get_record", "--args", &json!({"record_id": id}).to_string(), "--json"])["id"], id);
    let stdin_out = cli_stdin(&ws.0, &["tool", "call", "search", "--stdin"], r#"{"query":"Cicada","limit":5}"#);
    assert!(stdin_out.status.success());
    assert!(!serde_json::from_slice::<Value>(&stdin_out.stdout).unwrap()["sources"].as_array().unwrap().is_empty());
    for bad in ["[1,2]", "42", "\"text\"", "true", "null"] {
        assert!(!cli(&ws.0, &["tool", "call", "list_records", "--json", bad]).status.success(), "{bad}");
    }
    assert_eq!(cli_json(&ws.0, &["search", "Cicada", "--speaker", "张工", "--json"])["sources"][0]["recordId"], id);
    assert_eq!(cli_json(&ws.0, &["search", "Cicada", "--mode", "meeting", "--json"])["sources"][0]["recordId"], id2);
    assert!(!cli(&ws.0, &["ask", "Cicada", "--mode", "meeting"]).status.success());
}

#[test]
fn mcp_stdio_protocol_and_error_contracts() {
    let ws = Workspace::new();
    let id = note_fixture(&ws.0);

    let mut proc = Command::new(env!("CARGO_BIN_EXE_koe"))
        .env_remove("KOE_BRIDGE_SOCKET")
        .args(["mcp-stdio", "--workspace"])
        .arg(&ws.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = proc.stdin.take().unwrap();
    for req in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_record","arguments":{"record_id":id}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"google_tasks_sync","arguments":{}}}),
    ] {
        writeln!(stdin, "{req}").unwrap();
    }
    drop(stdin);
    let out = proc.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let resps: Vec<Value> = String::from_utf8(out.stdout).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(resps.len(), 4);
    let names: Vec<_> = resps[1]["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, EXPECTED_MCP_TOOLS);
    let rec: Value = serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(rec["segments"][0]["text"], "周五交付原生界面，保留录音来源。");
    assert!(resps[3]["error"].is_object());

    // Malformed JSON (-32700), uninitialized tools/list (-32600), >2 MiB request (-32600).
    let mut err_proc = Command::new(env!("CARGO_BIN_EXE_koe"))
        .env_remove("KOE_BRIDGE_SOCKET")
        .args(["mcp-stdio", "--workspace"])
        .arg(&ws.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut err_in = err_proc.stdin.take().unwrap();
    let writer = std::thread::spawn(move || {
        let _ = writeln!(err_in, "{{not-valid-json");
        let _ = writeln!(err_in, "{}", json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}));
        let _ = err_in.write_all(format!("{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\",\"params\":\"{}\"}}\n", "z".repeat(2 * 1024 * 1024 + 64)).as_bytes());
        let _ = err_in.flush();
    });
    let err_out = err_proc.wait_with_output().unwrap();
    writer.join().unwrap();
    assert!(!err_out.status.success());
    let err_resps: Vec<Value> = String::from_utf8(err_out.stdout).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!((err_resps[0]["error"]["code"].as_i64(), err_resps[1]["error"]["code"].as_i64(), err_resps[2]["error"]["code"].as_i64()), (Some(-32700), Some(-32600), Some(-32600)));
    assert!(err_resps[2]["error"]["message"].as_str().unwrap().contains("2 MiB"));
    assert!(serde_json::from_slice::<Value>(&err_out.stderr).unwrap()["error"].as_str().unwrap().contains("过长"));
}

#[cfg(unix)]
#[test]
fn bridge_client_socket_security_and_limits() {
    use std::os::unix::{fs::PermissionsExt, net::UnixListener};

    let run_status = |ws: &Path| {
        Command::new(env!("CARGO_BIN_EXE_koe"))
            .env_remove("KOE_BRIDGE_SOCKET")
            .args(["status", "--workspace"])
            .arg(ws)
            .output()
            .unwrap()
    };

    // Regular file sentinel must be rejected untouched.
    let ws_file = ShortSocketWorkspace::new();
    let reg_sock = ws_file.0.join("koe.sock");
    fs::write(&reg_sock, b"regular-file-sentinel").unwrap();
    let file_out = run_status(&ws_file.0);
    assert!(!file_out.status.success() && file_out.stdout.is_empty());
    assert!(serde_json::from_slice::<Value>(&file_out.stderr).unwrap()["error"].as_str().unwrap().contains("不是 Unix 套接字"));
    assert_eq!(fs::read(&reg_sock).unwrap(), b"regular-file-sentinel");

    // 0644 socket must never be accepted.
    let ws_perm = ShortSocketWorkspace::new();
    let perm_sock = ws_perm.0.join("koe.sock");
    let perm_listener = UnixListener::bind(&perm_sock).unwrap();
    perm_listener.set_nonblocking(true).unwrap();
    fs::set_permissions(&perm_sock, fs::Permissions::from_mode(0o644)).unwrap();
    let stop_perm = Arc::new(AtomicBool::new(false));
    let stop_perm_w = Arc::clone(&stop_perm);
    let perm_srv = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut accepted = 0usize;
        while !stop_perm_w.load(Ordering::Acquire) && Instant::now() < deadline {
            match perm_listener.accept() {
                Ok((mut s, _)) => {
                    accepted += 1;
                    let _ = s.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"bypassed\":true}}\n");
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
                Err(_) => break,
            }
        }
        accepted
    });
    let perm_out = run_status(&ws_perm.0);
    stop_perm.store(true, Ordering::Release);
    assert_eq!(perm_srv.join().unwrap(), 0, "0644 socket must never be connected");
    assert!(!perm_out.status.success() && perm_out.stdout.is_empty());
    assert!(serde_json::from_slice::<Value>(&perm_out.stderr).unwrap()["error"].as_str().unwrap().contains("权限不安全"));

    // 0600 socket returning >2 MiB response must be rejected.
    let ws_big = ShortSocketWorkspace::new();
    let big_sock = ws_big.0.join("koe.sock");
    let big_listener = UnixListener::bind(&big_sock).unwrap();
    big_listener.set_nonblocking(true).unwrap();
    fs::set_permissions(&big_sock, fs::Permissions::from_mode(0o600)).unwrap();
    let stop_big = Arc::new(AtomicBool::new(false));
    let stop_big_w = Arc::clone(&stop_big);
    let big_srv = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match big_listener.accept() {
                Ok((mut s, _)) => {
                    s.set_nonblocking(false).unwrap();
                    let mut r = BufReader::new(s.try_clone().unwrap());
                    let mut line = String::new();
                    let _ = r.read_line(&mut line);
                    let _ = s.write_all(format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":\"{}\"}}\n", "a".repeat(2 * 1024 * 1024 + 64)).as_bytes());
                    let _ = s.flush();
                    return true;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if stop_big_w.load(Ordering::Acquire) || Instant::now() >= deadline {
                        return false;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => panic!("accept failed: {e}"),
            }
        }
    });
    let big_out = run_status(&ws_big.0);
    stop_big.store(true, Ordering::Release);
    assert!(big_srv.join().unwrap());
    assert!(!big_out.status.success() && big_out.stdout.is_empty());
    assert!(serde_json::from_slice::<Value>(&big_out.stderr).unwrap()["error"].as_str().unwrap().contains("2 MiB"));
}

#[test]
fn live_bridge_cli_mcp_and_short_commands_roundtrip() {
    let ws = Workspace::new();
    let lock_path = ws.0.join(".koe-workspace.lock");
    assert_eq!(cli_json(&ws.0, &["tool", "list", "--json"])["count"], 28);
    assert_eq!(cli_json(&ws.0, &["tool", "schema", "get_workspace_view", "--json"])["annotations"]["readOnlyHint"], true);
    assert!(!cli(&ws.0, &["tool", "schema", "does_not_exist"]).status.success());
    let off_bridge = cli(&ws.0, &["tool", "list", "--bridge-only"]);
    assert!(!off_bridge.status.success() && serde_json::from_slice::<Value>(&off_bridge.stderr).unwrap()["error"].as_str().unwrap().contains("Koe.app is not running"));
    let off_wifi = cli(&ws.0, &["device", "wifi-sync", "--bridge-only", "--host", "192.168.43.1", "--file-id", "1"]);
    assert!(!off_wifi.status.success() && serde_json::from_slice::<Value>(&off_wifi.stderr).unwrap()["error"].as_str().unwrap().contains("--bridge-only"));
    assert!(!lock_path.exists());

    let host = HostSessionGuard::open(&ws.0).expect("live host session must open");
    assert!(KoeRuntime::open(&ws.0).is_err(), "direct open must fail while HostSessionGuard owns lock");
    assert!(resolve_bridge_socket_path(&ws.0).is_some_and(|s| s.exists()));
    let on_wifi = cli(&ws.0, &["device", "wifi-sync", "--host", "192.168.43.1", "--file-id", "1"]);
    assert!(!on_wifi.status.success() && serde_json::from_slice::<Value>(&on_wifi.stderr).unwrap()["error"].as_str().unwrap().contains("Koe.app"));

    let now_sec = 1_810_000_000u64;
    let seed: Value = serde_json::from_str(&host.dispatch_json(&json!({"type": "create_note", "title": "在线桥接", "text": "单写者一致性。\n双击零延迟。"}).to_string(), now_sec).unwrap()).unwrap();
    let seed_id = seed["detail"]["id"].as_str().unwrap().to_string();
    let _ = host.dispatch_json(&json!({"type": "navigate", "section": "today"}).to_string(), now_sec).unwrap();

    assert_eq!(cli_json(&ws.0, &["tool", "list", "--bridge-only", "--json"])["count"], 28);
    assert_eq!(cli_json(&ws.0, &["tool", "schema", "ui_control", "--bridge-only"])["name"], "ui_control");
    assert_eq!(cli_json(&ws.0, &["status"])["records"][0]["id"], seed_id);
    assert_eq!(cli_json(&ws.0, &["doctor"])["workspaceReadable"], true);
    assert_eq!(cli_json(&ws.0, &["search", "单写者一致性"])["sources"][0]["recordId"], seed_id);
    assert_eq!(cli_json(&ws.0, &["ask", "单写者一致性"])["phase"], "ready");
    assert_eq!(cli_json(&ws.0, &["edit-segment", "--record", &seed_id, "S1", "通过本地桥保持单写者一致性。"])["segments"][0]["text"], "通过本地桥保持单写者一致性。");
    assert_eq!(serde_json::from_str::<Value>(&host.snapshot_json(now_sec).unwrap()).unwrap()["section"], "today");

    // Representative short commands across domains + two-step trash purge + secret/token guards.
    assert_eq!(cli_json(&ws.0, &["view", "overview", "--bridge-only", "--json"])["view"], "overview");
    let src_txt = ws.0.join("meeting-note.txt");
    fs::write(&src_txt, "确认内建 CLI。").unwrap();
    let imported_id = cli_json(&ws.0, &["import", src_txt.to_str().unwrap(), "--bridge-only"])["recordId"].as_str().unwrap().to_owned();
    assert_eq!(cli_json(&ws.0, &["ui", "navigate", "records", "--bridge-only"])["page"], "records");
    assert_eq!(cli_json(&ws.0, &["ui", "select-record", &imported_id, "--bridge-only"])["selectedRecordId"], imported_id);
    assert_eq!(cli_json(&ws.0, &["ui", "open-source", &imported_id, "S1", "--bridge-only"])["focusSegmentId"], "S1");
    let seq1 = cli_json(&ws.0, &["ui", "window", "show", "--bridge-only"])["windowRequestSeq"].as_u64().unwrap();
    let win_focus = cli_json(&ws.0, &["ui", "window", "focus", "--bridge-only"]);
    assert_eq!(win_focus["windowRequestSeq"].as_u64().unwrap(), seq1 + 1);
    assert_eq!(serde_json::from_str::<Value>(&host.snapshot_json(now_sec).unwrap()).unwrap()["lifecycle"]["windowRequestAction"], "focus");
    assert_eq!(cli_json(&ws.0, &["capture", "set-system-audio", "--enabled", "false", "--bridge-only"])["ok"], true);
    let wav = ws.0.join("sample.wav");
    write_test_wav(&wav);
    let _ = cli_json(&ws.0, &["import", wav.to_str().unwrap(), "--bridge-only"]);
    for args in [
        &["playback", "play", "--bridge-only"][..],
        &["playback", "seek", "--position-ms", "100", "--bridge-only"][..],
        &["playback", "pause", "--bridge-only"][..],
    ] {
        assert_eq!(cli_json(&ws.0, args)["ok"], true);
    }
    assert_eq!(cli_json(&ws.0, &["rollup", "get", "2026-12-14", "--bridge-only"])["date"], "2026-12-14");
    let exp_file = ws.0.join("out.md");
    assert_eq!(cli_json(&ws.0, &["export", "workspace", exp_file.to_str().unwrap(), "--record", &imported_id, "--bridge-only"])["ok"], true);
    assert!(exp_file.is_file());
    assert_eq!(cli_json(&ws.0, &["settings", "retention", "--days", "14", "--bridge-only"])["days"], 14);
    assert_eq!(cli_json(&ws.0, &["settings", "provider", "--json", r#"{"model":"deepseek-flash","enable_thinking":false}"#, "--bridge-only"])["ok"], true);
    assert!(!cli(&ws.0, &["settings", "provider", "--json", r#"{"api_key":"sk-forbidden"}"#, "--bridge-only"]).status.success());
    let _ = cli_json(&ws.0, &["tool", "call", "manage_record", "--bridge-only", "--json", &json!({"record_id": imported_id, "action": "trash"}).to_string()]);
    let tok = cli_json(&ws.0, &["trash", "prepare-purge", &imported_id, "--bridge-only"])["confirmToken"].as_str().unwrap().to_owned();
    assert!(!cli(&ws.0, &["trash", "purge", &imported_id, "--confirm-token", "wrong-token", "--bridge-only"]).status.success());
    assert_eq!(cli_json(&ws.0, &["trash", "purge", &imported_id, "--confirm-token", &tok, "--bridge-only"])["purgedCount"], 1);
    assert!(!cli(&ws.0, &["dji", "clean-volume", "vol-1", "--bridge-only"]).status.success());

    // Live mcp-stdio roundtrip + automatic reconnect across host session restart.
    let mut mcp = Command::new(env!("CARGO_BIN_EXE_koe"))
        .args(["mcp-stdio", "--workspace"])
        .arg(&ws.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = mcp.stdin.take().unwrap();
    let mut stdout = BufReader::new(mcp.stdout.take().unwrap());
    writeln!(stdin, "{}", json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"live","version":"1"}}})).unwrap();
    writeln!(stdin, "{}", json!({"jsonrpc":"2.0","method":"notifications/initialized"})).unwrap();
    stdin.flush().unwrap();
    let mut init_line = String::new();
    stdout.read_line(&mut init_line).unwrap();
    let mut send = |req: Value| -> Value {
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    assert_eq!(send(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}))["result"]["tools"].as_array().unwrap().len(), 28);
    assert_eq!(send(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"create_note","arguments":{"title":"重启前速记","text":"跨宿主保留。"}}}))["result"]["isError"], false);
    assert_eq!(send(json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"annotate_segment","arguments":{"record_id":seed_id,"segment_id":"S2","kind":"task"}}}))["result"]["isError"], false);
    assert_eq!(send(json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"manage_record","arguments":{"record_id":seed_id,"action":"purge"}}}))["error"]["code"], -32602);
    let poll_r = send(json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"poll_updates","arguments":{"since_generation":1}}}));
    assert_eq!(serde_json::from_str::<Value>(poll_r["result"]["content"][0]["text"].as_str().unwrap()).unwrap()["hasUpdates"], true);

    drop(host);
    let host2 = HostSessionGuard::open(&ws.0).expect("restarted host session must open");
    assert_eq!(send(json!({"jsonrpc":"2.0","id":7,"method":"tools/list"}))["result"]["tools"].as_array().unwrap().len(), 28);
    let listed_r = send(json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"list_records","arguments":{"limit":10,"offset":0}}}));
    let listed: Value = serde_json::from_str(listed_r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(listed["records"].as_array().unwrap().iter().any(|r| r["title"] == "重启前速记"));
    drop(stdin);
    assert!(mcp.wait().unwrap().success());

    drop(host2);
    assert_eq!(cli_json(&ws.0, &["status"])["records"].as_array().unwrap().len(), 3);
}

#[cfg(unix)]
#[test]
fn live_bridge_mcp_online_ask_roundtrip() {
    let ws = ShortSocketWorkspace::new();
    let Some(sock_path) = resolve_bridge_socket_path(&ws.0) else { return };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let chat_url = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let stop_w = Arc::clone(&stop);
    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut stream = loop {
            match listener.accept() {
                Ok((s, _)) => break s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if stop_w.load(Ordering::Acquire) || Instant::now() >= deadline { return false; }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => panic!("{e}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        let mut req = Vec::new();
        let mut buf = [0u8; 4096];
        let hdr_end = loop {
            let n = stream.read(&mut buf).unwrap();
            assert!(n > 0, "unexpected EOF reading chat request headers");
            req.extend_from_slice(&buf[..n]);
            if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") { break pos + 4; }
        };
        let content_len = String::from_utf8_lossy(&req[..hdr_end]).lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length").then(|| v.trim().parse::<usize>().ok()).flatten()
        }).unwrap_or(0);
        while req.len() < hdr_end + content_len {
            let n = stream.read(&mut buf).unwrap();
            assert!(n > 0, "unexpected EOF reading chat request body");
            req.extend_from_slice(&buf[..n]);
        }
        assert!(String::from_utf8_lossy(&req[hdr_end..hdr_end + content_len]).contains("何时交付原生界面"));
        std::thread::sleep(Duration::from_millis(40));
        let body = json!({"choices": [{"message": {"content": "周五前交付原生界面，并保留录音来源 [S1]。"}}]}).to_string();
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
        true
    });

    let now_sec = 1_820_000_000u64;
    let host = HostSessionGuard::open(&ws.0).expect("host session must open");
    assert!(sock_path.exists());
    let created: Value = serde_json::from_str(&host.dispatch_json(&json!({"type": "create_note", "title": "交付", "text": "周五前交付原生界面，并保留录音来源。"}).to_string(), now_sec).unwrap()).unwrap();
    let seed_id = created["detail"]["id"].as_str().unwrap().to_owned();
    let _ = host.dispatch_json(&json!({"type": "configure_provider", "apiKey": "online-ask-key", "model": "deepseek-chat", "chatEndpoint": chat_url}).to_string(), now_sec).unwrap();

    let mut proc = Command::new(env!("CARGO_BIN_EXE_koe"))
        .env("KOE_BRIDGE_SOCKET", &sock_path)
        .args(["mcp-stdio", "--workspace"])
        .arg(&ws.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = proc.stdin.take().unwrap();
    let ask_seed_id = seed_id.clone();
    let writer = std::thread::spawn(move || {
        for req in [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"ask","version":"1"}}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ask","arguments":{"question":"何时交付原生界面？","record_id":ask_seed_id}}}),
        ] {
            writeln!(stdin, "{req}").unwrap();
        }
    });
    let out = proc.wait_with_output().unwrap();
    writer.join().unwrap();
    stop.store(true, Ordering::Release);
    assert!(server.join().unwrap());
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let resps: Vec<Value> = String::from_utf8(out.stdout).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(resps[1]["result"]["isError"], false);
    let ask_val: Value = serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let last = ask_val["messages"].as_array().unwrap().last().unwrap();
    assert_eq!((ask_val["phase"].as_str(), last["mode"].as_str(), last["sources"][0]["segmentId"].as_str()), (Some("ready"), Some("answer"), Some("S1")));
    drop(host);
    let reopened = KoeRuntime::open(&ws.0).unwrap();
    let persisted = reopened.store_state().ask_session.messages.last().unwrap();
    assert!(persisted.grounded && !persisted.notice && persisted.text.contains("周五前交付原生界面"));
    assert_eq!(persisted.sources[0].source.recording_key, seed_id);
}

#[test]
fn cli_doctor_bundle_replay_and_ipc_budget() {
    let ws = Workspace::new();
    let now_sec = 1_820_000_000u64;
    let bundle_path = ws.0.join("exported-bundle.json");
    let host = HostSessionGuard::open(&ws.0).expect("host session must open");
    let _ = host.dispatch_json(&json!({"type": "configure_provider", "apiKey": "sk-cli-secret-88888", "model": "deepseek-flash"}).to_string(), now_sec).unwrap();
    let _ = host.dispatch_json(&json!({"type": "create_note", "title": "CLI私密标题", "text": "CLI私密正文"}).to_string(), now_sec + 1).unwrap();

    let stdout_raw = String::from_utf8(cli(&ws.0, &["doctor", "--bundle"]).stdout).unwrap();
    assert!(!stdout_raw.contains("sk-cli-secret-88888") && !stdout_raw.contains("CLI私密标题") && !stdout_raw.contains("CLI私密正文"));
    let online_bundle: Value = serde_json::from_str(&stdout_raw).unwrap();
    assert_eq!(online_bundle["bundleVersion"], 1);
    assert!(online_bundle["flightRecorder"]["entries"].as_array().unwrap().len() >= 2);

    let file_out = cli(&ws.0, &["doctor", "--bundle", bundle_path.to_str().unwrap()]);
    assert!(file_out.status.success(), "{}", String::from_utf8_lossy(&file_out.stderr));
    let file_raw = fs::read_to_string(&bundle_path).unwrap();
    assert!(!file_raw.contains("sk-cli-secret-88888") && !file_raw.contains("CLI私密标题") && !file_raw.contains("CLI私密正文"));
    let file_bundle: Value = serde_json::from_str(&file_raw).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&bundle_path).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let replay_out = Command::new(env!("CARGO_BIN_EXE_koe")).args(["doctor", "--replay", bundle_path.to_str().unwrap()]).output().unwrap();
    assert!(replay_out.status.success());
    let report: Value = serde_json::from_slice(&replay_out.stdout).unwrap();
    assert_eq!(report["finalGeneration"], file_bundle["doctor"]["generation"]);
    assert_eq!(report["doctor"]["runtimeState"], file_bundle["doctor"]["runtimeState"]);
    assert_eq!(report["snapshotSummary"]["recordCount"], 1);

    // 2048 large BLE chunks must stay under the 2 MiB IPC limit.
    let chunk = vec![0xABu8; 512];
    for i in 0..2048u64 {
        let _ = host.ingest_ble(&chunk, now_sec + 10 + i);
    }
    let diag = cli(&ws.0, &["doctor", "--bundle"]);
    assert!(diag.status.success() && diag.stdout.len() < 2 * 1024 * 1024);
    assert!(serde_json::from_slice::<Value>(&diag.stdout).unwrap()["flightRecorder"]["droppedCount"].as_u64().unwrap() > 0);

    drop(host);
    assert_eq!(cli_json(&ws.0, &["doctor", "--bundle"])["bundleVersion"], 1);
    let prefix = Command::new(env!("CARGO_BIN_EXE_koe")).args(["--bundle", "doctor", "--workspace"]).arg(&ws.0).output().unwrap();
    assert!(prefix.status.success() && !ws.0.join("doctor").exists());
    assert_eq!(serde_json::from_slice::<Value>(&prefix.stdout).unwrap()["bundleVersion"], 1);
}
