use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    io::{BufRead, BufReader, ErrorKind, Read},
    net::Shutdown,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{
            fs::{FileTypeExt, MetadataExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Condvar, Mutex,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use koe_runtime::{
    drive_mcp_tool_blocking, resolve_bridge_socket_path, KoeRuntime, McpToolError, WakeupSignal,
};
use serde_json::{json, Value};

use crate::{now, with_runtime};

const MAX_LINE_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Default)]
struct WorkerState {
    count: Mutex<usize>,
    cvar: Condvar,
}

struct WorkerGuard {
    conn_id: u64,
    active_streams: Arc<Mutex<BTreeMap<u64, UnixStream>>>,
    worker_state: Arc<WorkerState>,
}

impl WorkerGuard {
    fn acquire(
        conn_id: u64,
        active_streams: Arc<Mutex<BTreeMap<u64, UnixStream>>>,
        worker_state: Arc<WorkerState>,
    ) -> Self {
        if let Ok(mut count) = worker_state.count.lock() {
            *count = count.saturating_add(1);
        }
        Self {
            conn_id,
            active_streams,
            worker_state,
        }
    }
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        if let Ok(mut streams) = self.active_streams.lock() {
            streams.remove(&self.conn_id);
        }
        if let Ok(mut count) = self.worker_state.count.lock() {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.worker_state.cvar.notify_all();
            }
        }
    }
}

pub(crate) struct BridgeServer {
    sock_path: PathBuf,
    sock_ino: Option<u64>,
    shutdown: Arc<AtomicBool>,
    wakeup_write_fd: OwnedFd,
    active_streams: Arc<Mutex<BTreeMap<u64, UnixStream>>>,
    worker_state: Arc<WorkerState>,
    accept_thread: Option<JoinHandle<()>>,
}

impl BridgeServer {
    // Stop new runtime calls when the registry removes this bridge, before joining workers.
    pub(crate) fn begin_shutdown(&self) {
        if !self.shutdown.swap(true, Ordering::SeqCst) {
            signal_wakeup_pipe(self.wakeup_write_fd.as_raw_fd());
        }
    }

    pub(crate) fn start(
        entry: Arc<Mutex<Option<KoeRuntime>>>,
        wakeup: WakeupSignal,
        workspace: &Path,
    ) -> Option<Self> {
        let sock_path = resolve_bridge_socket_path(workspace)?;
        if let Some(parent) = sock_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let existed = parent.exists();
            fs::create_dir_all(parent).ok()?;
            if !existed || parent.file_name() == Some(OsStr::new(".koe")) {
                fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).ok()?;
            }
        }
        if let Ok(meta) = fs::symlink_metadata(&sock_path) {
            if !meta.file_type().is_socket() {
                return None;
            }
            unlink_matching_socket(&sock_path, Some(meta.ino()));
        }

        let (wakeup_read_fd, wakeup_write_fd) = create_wakeup_pipe()?;
        let listener = UnixListener::bind(&sock_path).ok()?;
        let sock_ino = fs::symlink_metadata(&sock_path).ok().map(|m| m.ino());
        if listener.set_nonblocking(true).is_err()
            || fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600)).is_err()
        {
            unlink_matching_socket(&sock_path, sock_ino);
            return None;
        }

        let shutdown = Arc::new(AtomicBool::new(false));
        let active_streams = Arc::new(Mutex::new(BTreeMap::new()));
        let worker_state = Arc::new(WorkerState::default());

        let accept_shutdown = Arc::clone(&shutdown);
        let accept_streams = Arc::clone(&active_streams);
        let accept_workers = Arc::clone(&worker_state);
        let accept_thread = thread::spawn(move || {
            static NEXT_CONN: AtomicU64 = AtomicU64::new(1);
            let _wakeup_read = wakeup_read_fd;
            let listener_fd = listener.as_raw_fd();
            let wakeup_fd = _wakeup_read.as_raw_fd();
            while !accept_shutdown.load(Ordering::Acquire) {
                let mut fds = [
                    libc::pollfd {
                        fd: listener_fd,
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: wakeup_fd,
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                // SAFETY: `fds` points to two valid `pollfd` entries referencing live fds owned by this thread.
                #[allow(unsafe_code)]
                let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
                if rc < 0 {
                    if std::io::Error::last_os_error().kind() == ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if accept_shutdown.load(Ordering::Acquire)
                    || (fds[1].revents
                        & (libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL))
                        != 0
                {
                    break;
                }
                if (fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                    break;
                }
                if (fds[0].revents & libc::POLLIN) == 0 {
                    continue;
                }
                loop {
                    if accept_shutdown.load(Ordering::Acquire) {
                        break;
                    }
                    let stream = match listener.accept() {
                        Ok((stream, _)) => stream,
                        Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                        Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                        Err(_) => return,
                    };
                    if stream.set_nonblocking(false).is_err() {
                        continue;
                    }
                    set_nosigpipe(&stream);
                    if accept_shutdown.load(Ordering::Acquire) || !verify_same_uid(&stream) {
                        let _ = stream.shutdown(Shutdown::Both);
                        continue;
                    }
                    let Ok(ctrl_clone) = stream.try_clone() else {
                        continue;
                    };
                    let conn_id = NEXT_CONN.fetch_add(1, Ordering::Relaxed);
                    if let Ok(mut map) = accept_streams.lock() {
                        map.insert(conn_id, ctrl_clone);
                    }
                    let guard = WorkerGuard::acquire(
                        conn_id,
                        Arc::clone(&accept_streams),
                        Arc::clone(&accept_workers),
                    );
                    let conn_shutdown = Arc::clone(&accept_shutdown);
                    let conn_entry = Arc::clone(&entry);
                    let conn_wakeup = wakeup.clone();
                    thread::spawn(move || {
                        let _guard = guard;
                        serve_client(&conn_entry, &conn_wakeup, stream, conn_shutdown);
                    });
                }
            }
        });

        Some(Self {
            sock_path,
            sock_ino,
            shutdown,
            wakeup_write_fd,
            active_streams,
            worker_state,
            accept_thread: Some(accept_thread),
        })
    }
}

impl Drop for BridgeServer {
    fn drop(&mut self) {
        self.begin_shutdown();
        if let Some(accept_thread) = self.accept_thread.take() {
            let _ = accept_thread.join();
        }
        unlink_matching_socket(&self.sock_path, self.sock_ino);
        if let Ok(mut map) = self.active_streams.lock() {
            for (_, stream) in std::mem::take(&mut *map) {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
        if let Ok(guard) = self.worker_state.count.lock() {
            let _ = self.worker_state.cvar.wait_timeout_while(
                guard,
                Duration::from_secs(2),
                |&mut count| count > 0,
            );
        }
    }
}

fn create_wakeup_pipe() -> Option<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: `fds` is a valid 2-element `c_int` array for `pipe(2)`.
    #[allow(unsafe_code)]
    let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    // SAFETY: `pipe(2)` succeeded and returned two newly opened owned descriptors.
    #[allow(unsafe_code)]
    let (read_fd, write_fd) =
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    if !configure_fd(read_fd.as_raw_fd(), false) || !configure_fd(write_fd.as_raw_fd(), true) {
        return None;
    }
    Some((read_fd, write_fd))
}

fn configure_fd(fd: libc::c_int, nonblocking: bool) -> bool {
    // SAFETY: `fd` is an open file descriptor owned by the caller.
    #[allow(unsafe_code)]
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) < 0 {
            return false;
        }
        if nonblocking {
            let status = libc::fcntl(fd, libc::F_GETFL);
            if status < 0 || libc::fcntl(fd, libc::F_SETFL, status | libc::O_NONBLOCK) < 0 {
                return false;
            }
        }
    }
    true
}

fn signal_wakeup_pipe(fd: libc::c_int) {
    let byte: u8 = 1;
    loop {
        // SAFETY: `fd` is a valid non-blocking pipe write descriptor and `&byte` is a 1-byte buffer.
        #[allow(unsafe_code)]
        let rc = unsafe { libc::write(fd, (&raw const byte).cast::<libc::c_void>(), 1) };
        if rc >= 0 || std::io::Error::last_os_error().kind() != ErrorKind::Interrupted {
            break;
        }
    }
}

fn unlink_matching_socket(path: &Path, expected_ino: Option<u64>) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_socket() && expected_ino.is_some_and(|ino| meta.ino() == ino) {
        let _ = fs::remove_file(path);
    }
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
fn set_nosigpipe(stream: &UnixStream) {
    let one: libc::c_int = 1;
    // SAFETY: `stream` owns a valid AF_UNIX socket file descriptor.
    #[allow(unsafe_code)]
    unsafe {
        let _ = libc::setsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_NOSIGPIPE,
            (&raw const one).cast::<libc::c_void>(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)))]
fn set_nosigpipe(_stream: &UnixStream) {
    // Linux/Android have no SO_NOSIGPIPE socket option; SIGPIPE is suppressed per-send via MSG_NOSIGNAL.
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
fn verify_same_uid(stream: &UnixStream) -> bool {
    let mut euid: libc::uid_t = u32::MAX;
    let mut egid: libc::gid_t = u32::MAX;
    // SAFETY: `stream` owns an active connected AF_UNIX socket descriptor; `getuid` has no preconditions.
    #[allow(unsafe_code)]
    unsafe {
        let rc = libc::getpeereid(stream.as_raw_fd(), &mut euid, &mut egid);
        rc == 0 && euid == libc::getuid()
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn verify_same_uid(stream: &UnixStream) -> bool {
    let mut cred = libc::ucred {
        pid: 0,
        uid: libc::uid_t::MAX,
        gid: libc::gid_t::MAX,
    };
    let expected_len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let mut len = expected_len;
    // SAFETY: `stream` owns an active connected AF_UNIX socket descriptor, `cred` points to a
    // valid writable `libc::ucred` with `len == size_of::<libc::ucred>()`, and `geteuid` has no preconditions.
    #[allow(unsafe_code)]
    unsafe {
        let rc = libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast::<libc::c_void>(),
            &raw mut len,
        );
        rc == 0 && len == expected_len && cred.uid == libc::geteuid()
    }
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
    target_os = "linux",
    target_os = "android"
)))]
fn verify_same_uid(_stream: &UnixStream) -> bool {
    false
}

fn write_response_line(writer: &UnixStream, value: &Value) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(value)
        .map_err(|err| std::io::Error::new(ErrorKind::InvalidData, err))?;
    bytes.push(b'\n');
    write_all_nosigpipe(writer, &bytes)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn write_all_nosigpipe(writer: &UnixStream, mut bytes: &[u8]) -> std::io::Result<()> {
    let fd = writer.as_raw_fd();
    while !bytes.is_empty() {
        // SAFETY: `fd` is a valid connected AF_UNIX socket descriptor owned by `writer` and
        // `bytes` is a readable slice of `bytes.len()` bytes for the duration of `send(2)`.
        #[allow(unsafe_code)]
        let sent = unsafe {
            libc::send(
                fd,
                bytes.as_ptr().cast::<libc::c_void>(),
                bytes.len(),
                libc::MSG_NOSIGNAL,
            )
        };
        if sent < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        let Ok(written) = usize::try_from(sent) else {
            return Err(std::io::Error::other("unexpected negative send length"));
        };
        if written == 0 {
            return Err(std::io::Error::new(
                ErrorKind::WriteZero,
                "failed to write whole buffer to local bridge socket",
            ));
        }
        bytes = &bytes[written..];
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn write_all_nosigpipe(mut writer: &UnixStream, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    writer.write_all(bytes)?;
    writer.flush()
}

fn serve_client(
    entry: &Mutex<Option<KoeRuntime>>,
    wakeup: &WakeupSignal,
    stream: UnixStream,
    shutdown: Arc<AtomicBool>,
) {
    let Ok(writer) = stream.try_clone() else {
        return;
    };
    set_nosigpipe(&writer);
    let mut reader = BufReader::new(stream);

    loop {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        let mut line = String::new();
        let Ok(read) = reader
            .by_ref()
            .take(MAX_LINE_BYTES + 1)
            .read_line(&mut line)
        else {
            break;
        };
        if read == 0 {
            break;
        }
        if read as u64 > MAX_LINE_BYTES {
            let resp = jsonrpc_error(Value::Null, -32600, "请求超过 2 MiB 限制");
            let _ = write_response_line(&writer, &resp);
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(&line) {
            Ok(val) => val,
            Err(_) => {
                let resp = jsonrpc_error(Value::Null, -32700, "无效 JSON");
                if write_response_line(&writer, &resp).is_err() {
                    break;
                }
                continue;
            }
        };

        let Some(method) = request.get("method").and_then(Value::as_str) else {
            let id = request.get("id").cloned().unwrap_or(Value::Null);
            let resp = jsonrpc_error(id, -32600, "无效 JSON-RPC 请求");
            if write_response_line(&writer, &resp).is_err() {
                break;
            }
            continue;
        };

        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let response = match handle_rpc_call(entry, wakeup, method, &request, &shutdown) {
            Ok(result) => jsonrpc_result(id, result),
            Err((code, message)) => jsonrpc_error(id, code, &message),
        };
        if write_response_line(&writer, &response).is_err() {
            break;
        }
    }
}

fn with_bridge_runtime<R>(
    entry: &Mutex<Option<KoeRuntime>>,
    wakeup: &WakeupSignal,
    shutdown: &AtomicBool,
    op: impl FnOnce(&mut KoeRuntime) -> R,
) -> Option<R> {
    if shutdown.load(Ordering::Acquire) {
        return None;
    }
    let (result, mutated) = with_runtime(entry, |rt| {
        let before = rt.generation();
        let value = op(rt);
        (value, rt.generation() > before)
    })?;
    if mutated {
        wakeup.notify();
    }
    Some(result)
}

fn handle_rpc_call(
    entry: &Mutex<Option<KoeRuntime>>,
    wakeup: &WakeupSignal,
    method: &str,
    request: &Value,
    shutdown: &Arc<AtomicBool>,
) -> Result<Value, (i64, String)> {
    match method {
        "koe/status" => with_bridge_runtime(entry, wakeup, shutdown, |rt| {
            let t = now(0);
            rt.poll_timers(0, t);
            rt.snapshot(t)
        })
        .ok_or_else(|| (-32000, "Koe 会话已关闭".to_string())),
        "koe/doctor" => with_bridge_runtime(entry, wakeup, shutdown, |rt| rt.doctor_snapshot(now(0)))
            .ok_or_else(|| (-32000, "Koe 会话已关闭".to_string())),
        "koe/diagnostics" => with_bridge_runtime(entry, wakeup, shutdown, |rt| {
            serde_json::to_value(rt.export_diagnostics_bundle(now(0)))
                .map_err(|e| (-32603, format!("序列化诊断包失败：{e}")))
        })
        .ok_or_else(|| (-32000, "Koe 会话已关闭".to_string()))?,
        "koe/mcp_tools_list" => Ok(KoeRuntime::mcp_tools_list()),
        "koe/mcp_tool_call" => handle_mcp_tool_call(entry, wakeup, request, shutdown),
        _ => Err((-32601, "未知方法".to_string())),
    }
}

fn handle_mcp_tool_call(
    entry: &Mutex<Option<KoeRuntime>>,
    wakeup: &WakeupSignal,
    request: &Value,
    shutdown: &Arc<AtomicBool>,
) -> Result<Value, (i64, String)> {
    let params = request.get("params").unwrap_or(&Value::Null);
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| (-32602, "缺少工具名称".to_string()))?;
    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let outcome = drive_mcp_tool_blocking(
        (),
        |()| {
            with_bridge_runtime(entry, wakeup, shutdown, |rt| {
                rt.call_mcp_tool_step(name, &arguments, now(0))
            })
            .ok_or_else(|| McpToolError {
                code: -32000,
                message: "Koe 会话已关闭".to_string(),
            })?
        },
        |(), _elapsed_ms, message_id, scope| {
            if shutdown.load(Ordering::Acquire) {
                return Ok(Some(Err("Koe 会话正在关闭".into())));
            }
            Ok(with_bridge_runtime(entry, wakeup, shutdown, |rt| {
                rt.poll_mcp_ask_for(message_id, scope, 0, now(0))
            })
            .unwrap_or_else(|| Some(Err("Koe 会话已关闭".into()))))
        },
    );

    match outcome {
        Err(McpToolError { code, message }) => Err((code, message)),
        Ok(Ok(value)) => Ok(json!({
            "isError": false,
            "value": value
        })),
        Ok(Err(error)) => Ok(json!({
            "isError": true,
            "error": error
        })),
    }
}

fn jsonrpc_result(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn jsonrpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}

#[cfg(test)]
#[path = "local_bridge_tests.rs"]
pub(crate) mod tests;
