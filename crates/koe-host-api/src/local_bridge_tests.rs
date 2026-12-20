use std::{
    ffi::c_void,
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{
        fs::{FileTypeExt, MetadataExt},
        net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use koe_runtime::{KoeRuntime, McpToolCallState, WakeupSignal, resolve_bridge_socket_path};
use serde_json::{Value, json};

use crate::{HostSessionGuard, koe_host_session_set_wakeup_callback};

use super::BridgeServer;

pub(crate) fn temp_workspace() -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    std::env::temp_dir().join(format!(
        "koe-bridge-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

#[test]
fn host_session_binds_0600_socket_serves_rpc_and_unlinks_on_destroy() {
    let ws = temp_workspace();
    let _ = fs::remove_dir_all(&ws);
    let sock_path = resolve_bridge_socket_path(&ws).unwrap();

    fs::create_dir_all(&ws).unwrap();
    drop(UnixListener::bind(&sock_path).unwrap());

    let session = HostSessionGuard::open(&ws).expect("host session should open");
    let meta = fs::symlink_metadata(&sock_path).unwrap();
    assert!(meta.file_type().is_socket());
    assert_eq!(meta.mode() & 0o777, 0o600);

    let mut client = UnixStream::connect(&sock_path).unwrap();
    writeln!(
        client,
        "{}",
        json!({"jsonrpc": "2.0", "id": 1, "method": "koe/mcp_tools_list"})
    )
    .unwrap();
    client.flush().unwrap();
    let mut reader = BufReader::new(client.try_clone().unwrap());
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).unwrap();
    let resp: Value = serde_json::from_str(&resp_line).unwrap();
    assert_eq!(resp["result"]["tools"].as_array().unwrap().len(), 28);

    drop(client);
    drop(reader);
    drop(session);
    assert!(!sock_path.exists());
    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn host_session_destroy_finishes_after_socket_path_is_removed() {
    const CHILD_WORKSPACE: &str = "KOE_BRIDGE_DROP_TEST_WORKSPACE";
    if let Some(ws) = std::env::var_os(CHILD_WORKSPACE) {
        let ws = PathBuf::from(ws);
        let session = HostSessionGuard::open(&ws).unwrap();
        fs::remove_file(resolve_bridge_socket_path(&ws).unwrap()).unwrap();
        drop(session);
        return;
    }

    let ws = temp_workspace();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "local_bridge::tests::host_session_destroy_finishes_after_socket_path_is_removed",
            "--nocapture",
        ])
        .env(CHILD_WORKSPACE, &ws)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            break None;
        }
        thread::sleep(Duration::from_millis(10));
    };
    let _ = fs::remove_dir_all(&ws);
    assert!(
        status.is_some_and(|status| status.success()),
        "destroy did not finish after its socket path was removed"
    );
}

#[test]
fn local_bridge_start_preserves_non_socket_files() {
    let ws = temp_workspace();
    fs::create_dir_all(&ws).unwrap();
    let path = resolve_bridge_socket_path(&ws).unwrap();
    fs::write(&path, b"unrelated file").unwrap();
    let bridge = BridgeServer::start(Arc::new(Mutex::new(None)), WakeupSignal::new(), &ws);
    let rejected = bridge.is_none();
    drop(bridge);
    let contents = fs::read(&path).ok();
    let _ = fs::remove_dir_all(&ws);
    assert!(rejected, "bridge replaced a non-socket file");
    assert_eq!(contents.as_deref(), Some(b"unrelated file".as_slice()));
}

#[test]
fn local_bridge_rejects_raw_dispatch() {
    let base = PathBuf::from(format!("/tmp/kb-{}", std::process::id()));
    let container_ws = base.join(
        "Containers/com.anker.ankerRecorder/Data/Library/Application Support/KoeWorkspace",
    );
    let _ = fs::remove_dir_all(&base);
    let sock_path = resolve_bridge_socket_path(&container_ws).unwrap();
    let dot_koe = sock_path.parent().unwrap();

    let session = HostSessionGuard::open(&container_ws).expect("host session should open");
    let dir_meta = fs::metadata(dot_koe).unwrap();
    assert_eq!(dir_meta.mode() & 0o777, 0o700);

    let mut rpc_client = UnixStream::connect(&sock_path).unwrap();
    writeln!(
        rpc_client,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "koe/dispatch",
            "params": {"command": {"type": "empty_trash"}}
        })
    )
    .unwrap();
    rpc_client.flush().unwrap();
    let mut rpc_reader = BufReader::new(rpc_client.try_clone().unwrap());
    let mut dispatch_resp_line = String::new();
    rpc_reader.read_line(&mut dispatch_resp_line).unwrap();
    let dispatch_resp: Value = serde_json::from_str(&dispatch_resp_line).unwrap();
    assert_eq!(dispatch_resp["error"]["code"], -32601);

    drop(rpc_reader);
    drop(rpc_client);
    drop(session);
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn local_bridge_shutdown_wakes_poll_within_50ms() {
    let ws = temp_workspace();
    let _ = fs::remove_dir_all(&ws);
    fs::create_dir_all(&ws).unwrap();

    let bridge = BridgeServer::start(Arc::new(Mutex::new(None)), WakeupSignal::new(), &ws)
        .expect("bridge should start");
    // Give accept_thread time to block inside libc::poll(..., -1).
    thread::sleep(Duration::from_millis(15));

    let started = Instant::now();
    drop(bridge);
    let elapsed = started.elapsed();
    let _ = fs::remove_dir_all(&ws);
    assert!(
        elapsed < Duration::from_millis(50),
        "BridgeServer::drop took {:?}, expected < 50ms",
        elapsed
    );
}

#[test]
fn local_bridge_wakeup_window_two_step_purge_and_budget_smoke() {
    struct WakeupCounter {
        count: Mutex<usize>,
        cvar: Condvar,
    }

    #[allow(unsafe_code)]
    unsafe extern "C" fn on_wakeup(context: *mut c_void) {
        // SAFETY: `context` points to a pinned `WakeupCounter` that outlives callback registration.
        let counter = unsafe { &*(context.cast::<WakeupCounter>()) };
        if let Ok(mut guard) = counter.count.lock() {
            *guard += 1;
            counter.cvar.notify_all();
        }
    }

    let ws = temp_workspace();
    let _ = fs::remove_dir_all(&ws);
    // Seed one oversized record (>1.5 MiB raw UTF-8) before starting the live bridge.
    let giant_id = {
        let mut rt = KoeRuntime::open(&ws).expect("seed runtime should open");
        let giant_text = format!("{}\ntail-ok", "中".repeat(550_000));
        match rt
            .call_mcp_tool_step("create_note", &json!({"title": "Oversized", "text": giant_text}), 1_800_000_000)
            .unwrap()
        {
            McpToolCallState::Completed(Ok(v)) => v["id"].as_str().unwrap().to_string(),
            other => panic!("create_note failed: {other:?}"),
        }
    };

    let sock_path = resolve_bridge_socket_path(&ws).unwrap();
    let session = HostSessionGuard::open(&ws).expect("host session should open");
    let counter = Box::new(WakeupCounter {
        count: Mutex::new(0),
        cvar: Condvar::new(),
    });
    let ctx_ptr = (&raw const *counter).cast_mut().cast::<c_void>();
    // SAFETY: `counter` outlives the registration which is explicitly cleared before drop.
    #[allow(unsafe_code)]
    let armed = unsafe {
        koe_host_session_set_wakeup_callback(session.handle(), Some(on_wakeup), ctx_ptr)
    };
    assert!(armed);

    let mut client = UnixStream::connect(&sock_path).unwrap();
    let mut reader = BufReader::new(client.try_clone().unwrap());
    let mut send_rpc = |payload: Value| -> (usize, Value) {
        writeln!(client, "{payload}").unwrap();
        client.flush().unwrap();
        let mut line = String::new();
        let bytes = reader.read_line(&mut line).unwrap();
        assert!(bytes > 0, "bridge closed unexpectedly");
        (bytes, serde_json::from_str(&line).unwrap())
    };
    let wait_wakeup_above = |prev: usize, label: &str| {
        let (guard, timeout) = counter
            .cvar
            .wait_timeout_while(counter.count.lock().unwrap(), Duration::from_millis(50), |&mut n| n <= prev)
            .unwrap();
        assert!(!timeout.timed_out() && *guard > prev, "{label} must fire wakeup within 50ms");
        *guard
    };

    // Read-only RPCs and window status must never fire wakeup.
    assert_eq!(send_rpc(json!({"jsonrpc": "2.0", "id": 1, "method": "koe/mcp_tools_list"})).1["result"]["tools"].as_array().unwrap().len(), 28);
    assert_eq!(send_rpc(json!({"jsonrpc": "2.0", "id": 2, "method": "koe/mcp_tool_call", "params": {"name": "manage_vocabulary", "arguments": {"action": "get"}}})).1["result"]["isError"], false);
    assert_eq!(send_rpc(json!({"jsonrpc": "2.0", "id": 3, "method": "koe/mcp_tool_call", "params": {"name": "get_workspace_view", "arguments": {"view": "overview"}}})).1["result"]["isError"], false);
    assert_eq!(send_rpc(json!({"jsonrpc": "2.0", "id": 4, "method": "koe/mcp_tool_call", "params": {"name": "ui_control", "arguments": {"action": "window", "window_action": "status"}}})).1["result"]["value"]["windowRequestSeq"], 0);
    assert_eq!(*counter.count.lock().unwrap(), 0, "read-only calls must not trigger wakeup");

    // Window focus mutation fires wakeup and projects into koe/status.
    let win_focus = send_rpc(json!({"jsonrpc": "2.0", "id": 5, "method": "koe/mcp_tool_call", "params": {"name": "ui_control", "arguments": {"action": "window", "window_action": "focus"}}})).1;
    assert_eq!(win_focus["result"]["value"]["windowRequestSeq"], 1);
    let mut seq = wait_wakeup_above(0, "window focus");
    let status = send_rpc(json!({"jsonrpc": "2.0", "id": 6, "method": "koe/status"})).1;
    assert_eq!(status["result"]["lifecycle"]["windowRequestSeq"], 1);
    assert_eq!(status["result"]["lifecycle"]["windowRequestAction"], "focus");

    // Two-step destructive purge: prepare does NOT trigger wakeup; purge DOES trigger wakeup.
    let created = send_rpc(json!({"jsonrpc": "2.0", "id": 7, "method": "koe/mcp_tool_call", "params": {"name": "create_note", "arguments": {"title": "待清理", "text": "桥接清除测试"}}})).1;
    let rec_id = created["result"]["value"]["id"].as_str().unwrap().to_string();
    seq = wait_wakeup_above(seq, "create_note");
    let _ = send_rpc(json!({"jsonrpc": "2.0", "id": 8, "method": "koe/mcp_tool_call", "params": {"name": "manage_record", "arguments": {"record_id": rec_id, "action": "trash"}}}));
    seq = wait_wakeup_above(seq, "trash");

    let prepared = send_rpc(json!({"jsonrpc": "2.0", "id": 9, "method": "koe/mcp_tool_call", "params": {"name": "prepare_destructive_action", "arguments": {"operation": "purge_record", "record_id": rec_id}}})).1;
    assert_eq!(*counter.count.lock().unwrap(), seq, "prepare_destructive_action must not trigger wakeup");
    let tok = prepared["result"]["value"]["confirmToken"].as_str().unwrap().to_string();
    assert_eq!(send_rpc(json!({"jsonrpc": "2.0", "id": 10, "method": "koe/mcp_tool_call", "params": {"name": "manage_trash", "arguments": {"action": "purge_record", "record_id": rec_id, "confirm_token": tok}}})).1["result"]["isError"], false);
    let _ = wait_wakeup_above(seq, "purge_record");
    assert_eq!(send_rpc(json!({"jsonrpc": "2.0", "id": 11, "method": "koe/mcp_tool_call", "params": {"name": "manage_trash", "arguments": {"action": "list"}}})).1["result"]["value"]["count"], 0);

    // Compact live-bridge line budget smoke: oversized segment paginates cleanly under 1.5 MiB.
    let (p0_bytes, p0) = send_rpc(json!({"jsonrpc": "2.0", "id": 12, "method": "koe/mcp_tool_call", "params": {"name": "get_record", "arguments": {"record_id": giant_id}}}));
    assert!(p0_bytes <= 1_572_864, "page 0 exceeded 1.5 MiB: {p0_bytes}");
    assert_eq!(p0["result"]["value"]["segmentsTruncated"], true);
    assert_eq!(p0["result"]["value"]["nextSegmentOffset"], 1);
    let (p1_bytes, p1) = send_rpc(json!({"jsonrpc": "2.0", "id": 13, "method": "koe/mcp_tool_call", "params": {"name": "get_record", "arguments": {"record_id": giant_id, "segment_offset": 1}}}));
    assert!(p1_bytes <= 1_572_864);
    assert_eq!(p1["result"]["value"]["segments"][0]["text"], "tail-ok");
    assert_eq!(p1["result"]["value"]["segmentsTruncated"], false);

    // SAFETY: Clearing callback with null pointer is always safe.
    #[allow(unsafe_code)]
    let cleared = unsafe {
        koe_host_session_set_wakeup_callback(session.handle(), None, std::ptr::null_mut())
    };
    assert!(cleared);
    drop(reader);
    drop(client);
    drop(session);
    drop(counter);
    let _ = fs::remove_dir_all(&ws);
}
