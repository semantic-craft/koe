#![forbid(unsafe_code)]

mod bridge_client;
mod mcp;
mod protocol;
mod short_commands;
mod tool_cli;

use bridge_client::{BridgeClient, BridgeOnlyClient, BRIDGE_OFFLINE_ERROR_MESSAGE};
use koe_client_base::atomic_fs::write_atomic_private;
use koe_engine::protocol::wifi::{
    parse_sha256_hex_bytes, WifiSoftApEndpoint, WifiSyncOptions, D3200_WIFI_UDP_KEEPALIVE_PORT,
};
use koe_runtime::{DiagnosticsBundle, KoeRuntime};
use mcp::McpBackend;
use serde_json::{json, Value};
use short_commands::{is_short_command, parse_short_command};
use std::{
    env,
    fs::{self, File},
    io::Read,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
use tool_cli::{format_tool_list, format_tool_schema, parse_tool_cli, CliArg, ToolCliAction};

const MAX_REPLAY_BUNDLE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BridgeConnectionPolicy {
    AutoFallback,
    BridgeOnly,
}

enum WorkspaceBackend<'a> {
    Offline(&'a mut KoeRuntime),
    Online {
        client: &'a mut BridgeClient,
        workspace: &'a Path,
    },
}

enum DoctorMode {
    Snapshot,
    Bundle(Option<PathBuf>),
    Replay(PathBuf),
}

struct WifiSyncCliArgs {
    host: Option<Ipv4Addr>,
    port: u16,
    udp_port: u16,
    file_id: Option<u32>,
    session_key: Option<[u8; 32]>,
    cert_sha256: Option<[u8; 32]>,
    plaintext_ws: bool,
}

impl Default for WifiSyncCliArgs {
    fn default() -> Self {
        Self {
            host: None,
            port: 443,
            udp_port: D3200_WIFI_UDP_KEEPALIVE_PORT,
            file_id: None,
            session_key: None,
            cert_sha256: None,
            plaintext_ws: false,
        }
    }
}

struct SearchFilters {
    date_from: Option<String>,
    date_to: Option<String>,
    speaker: Option<String>,
    mode: Option<String>,
}

impl SearchFilters {
    fn is_empty(&self) -> bool {
        self.date_from.is_none()
            && self.date_to.is_none()
            && self.speaker.is_none()
            && self.mode.is_none()
    }
}

struct Options {
    command: String,
    words: Vec<String>,
    sub_args: Vec<CliArg>,
    workspace: Option<PathBuf>,
    record: Option<String>,
    limit: usize,
    search_filters: SearchFilters,
    safe: bool,
    bridge_policy: BridgeConnectionPolicy,
    doctor_mode: DoctorMode,
    wifi_sync: WifiSyncCliArgs,
}

impl Options {
    fn uses_subcommand_args(command: &str) -> bool {
        command == "tool" || is_short_command(command)
    }

    fn parse_from<I, S>(iter: I) -> Result<Self, String>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut args = iter.into_iter().map(Into::into).peekable();
        let mut options = Self {
            command: String::new(),
            words: Vec::new(),
            sub_args: Vec::new(),
            workspace: None,
            record: None,
            limit: 10,
            search_filters: SearchFilters {
                date_from: None,
                date_to: None,
                speaker: None,
                mode: None,
            },
            safe: false,
            bridge_policy: BridgeConnectionPolicy::AutoFallback,
            doctor_mode: DoctorMode::Snapshot,
            wifi_sync: WifiSyncCliArgs::default(),
        };
        while let Some(arg) = args.next() {
            if Self::uses_subcommand_args(&options.command) {
                match arg.as_str() {
                    "--workspace" | "--export-dir" => {
                        options.workspace =
                            Some(PathBuf::from(args.next().ok_or("缺少工作区路径")?));
                    }
                    "--bridge-only" => options.bridge_policy = BridgeConnectionPolicy::BridgeOnly,
                    "-h" | "--help" => {
                        options.command = "help".into();
                        break;
                    }
                    "--" => {
                        options.sub_args.extend(args.by_ref().map(|text| CliArg {
                            text,
                            literal: true,
                        }));
                        break;
                    }
                    _ => options.sub_args.push(CliArg {
                        text: arg,
                        literal: false,
                    }),
                }
                continue;
            }
            match arg.as_str() {
                "--workspace" | "--export-dir" => {
                    options.workspace = Some(PathBuf::from(args.next().ok_or("缺少工作区路径")?))
                }
                "--record" => options.record = Some(args.next().ok_or("缺少记录 ID")?),
                "--limit" => {
                    options.limit = args
                        .next()
                        .ok_or("缺少结果数量")?
                        .parse()
                        .map_err(|_| "结果数量必须是整数")?;
                    if !(1..=100).contains(&options.limit) {
                        return Err("结果数量必须在 1 到 100 之间".into());
                    }
                }
                "--date-from" => {
                    options.search_filters.date_from =
                        Some(args.next().ok_or("缺少 --date-from 日期")?);
                }
                "--date-to" => {
                    options.search_filters.date_to =
                        Some(args.next().ok_or("缺少 --date-to 日期")?);
                }
                "--speaker" => {
                    options.search_filters.speaker =
                        Some(args.next().ok_or("缺少 --speaker 说话人")?);
                }
                "--mode" => {
                    options.search_filters.mode = Some(
                        args.next()
                            .ok_or("缺少 --mode 模式")?
                            .trim()
                            .replace('-', "_"),
                    );
                }
                "--json" => {}
                "--bundle" => {
                    if !matches!(options.doctor_mode, DoctorMode::Snapshot) {
                        return Err("--bundle 与 --replay 不能同时使用".into());
                    }
                    let path = if !options.command.is_empty()
                        && args.peek().is_some_and(|next| !next.starts_with('-'))
                    {
                        args.next().map(PathBuf::from)
                    } else {
                        None
                    };
                    options.doctor_mode = DoctorMode::Bundle(path);
                }
                "--replay" => {
                    if !matches!(options.doctor_mode, DoctorMode::Snapshot) {
                        return Err("--bundle 与 --replay 不能同时使用".into());
                    }
                    let path = PathBuf::from(args.next().ok_or("缺少诊断包文件路径")?);
                    options.doctor_mode = DoctorMode::Replay(path);
                }
                "--bridge-only" => options.bridge_policy = BridgeConnectionPolicy::BridgeOnly,
                "--host" => {
                    let raw = args.next().ok_or("缺少 --host IPv4 地址")?;
                    options.wifi_sync.host = Some(
                        raw.parse::<Ipv4Addr>()
                            .map_err(|_| "无效 --host IPv4 地址（例如 192.168.43.1）")?,
                    );
                }
                "--port" => {
                    options.wifi_sync.port = args
                        .next()
                        .ok_or("缺少 --port 端口号")?
                        .parse()
                        .map_err(|_| "无效 --port 端口号")?;
                    if options.wifi_sync.port == 0 {
                        return Err("--port 必须大于 0".into());
                    }
                }
                "--udp-port" => {
                    options.wifi_sync.udp_port = args
                        .next()
                        .ok_or("缺少 --udp-port 端口号")?
                        .parse()
                        .map_err(|_| "无效 --udp-port 端口号")?;
                }
                "--file-id" => {
                    let id: u32 = args
                        .next()
                        .ok_or("缺少 --file-id 文件 ID")?
                        .parse()
                        .map_err(|_| "无效 --file-id 整数")?;
                    if id == 0 {
                        return Err("--file-id 必须大于 0".into());
                    }
                    options.wifi_sync.file_id = Some(id);
                }
                "--session-key" => {
                    let hex = args.next().ok_or("缺少 --session-key 64 位十六进制密钥")?;
                    options.wifi_sync.session_key = Some(
                        parse_sha256_hex_bytes(&hex)
                            .ok_or("无效 --session-key（需要 64 位十六进制字节）")?,
                    );
                }
                "--cert-sha256" => {
                    let hex = args.next().ok_or("缺少 --cert-sha256 64 位十六进制指纹")?;
                    options.wifi_sync.cert_sha256 = Some(
                        parse_sha256_hex_bytes(&hex)
                            .ok_or("无效 --cert-sha256（需要 64 位十六进制 SHA-256 指纹）")?,
                    );
                }
                "--plaintext-ws" => options.wifi_sync.plaintext_ws = true,
                "--safe" => options.safe = true,
                "-h" | "--help" => options.command = "help".into(),
                "-V" | "--version" => options.command = "version".into(),
                "--mcp-stdio" => options.command = "mcp-stdio".into(),
                "--verify-protocol" => options.command = "verify-protocol".into(),
                "--parity" => options.command = "parity".into(),
                "--bench-soa" => options.command = "benchmark".into(),
                "--bench-safe" => {
                    options.command = "benchmark".into();
                    options.safe = true;
                }
                "--" => {
                    if options.command.is_empty() {
                        if let Some(cmd) = args.next() {
                            options.command = cmd;
                        }
                    }
                    if Self::uses_subcommand_args(&options.command) {
                        options.sub_args.extend(args.by_ref().map(|text| CliArg {
                            text,
                            literal: true,
                        }));
                    } else {
                        options.words.extend(args.by_ref());
                    }
                    break;
                }
                _ if arg.starts_with('-') => return Err(format!("未知参数：{arg}")),
                _ if options.command.is_empty() => options.command = arg,
                _ => options.words.push(arg),
            }
        }
        Ok(options)
    }

    fn path(&self) -> Result<PathBuf, String> {
        if let Some(path) = &self.workspace {
            return Ok(path.clone());
        }
        let home = env::var_os("HOME")
            .filter(|s| !s.is_empty())
            .ok_or("无法确定用户目录，请传入 --workspace")?;
        Ok(PathBuf::from(home).join(
            "Library/Containers/com.anker.ankerRecorder/Data/Library/Application Support/KoeWorkspace",
        ))
    }

    fn run(self) -> Result<(), String> {
        if self.command != "doctor" && !matches!(self.doctor_mode, DoctorMode::Snapshot) {
            return Err("--bundle 和 --replay 仅支持用于 doctor 命令".into());
        }
        if self.command != "search" && !self.search_filters.is_empty() {
            return Err("--date-from、--date-to、--speaker 和 --mode 仅支持用于 search 命令".into());
        }
        match self.command.as_str() {
            "" | "help" => {
                help();
                return Ok(());
            }
            "version" => {
                println!(
                    "{}",
                    json!({
                        "name": "koe",
                        "version": koe_engine::KOE_APP_VERSION,
                        "build": koe_engine::KOE_APP_BUILD
                    })
                );
                return Ok(());
            }
            "verify-protocol" => {
                println!("{}", protocol::verify()?);
                return Ok(());
            }
            "parity" => {
                let vectors = (0..20)
                    .map(protocol::run_parity_seed)
                    .collect::<Result<Vec<_>, _>>()?;
                println!("[{}]", vectors.join(","));
                return Ok(());
            }
            "benchmark" => {
                protocol::run_benchmark(!self.safe)?;
                return Ok(());
            }
            "device" => {
                return self.run_device_subcommand();
            }
            "tool" => {
                return self.run_tool_subcommand();
            }
            cmd if is_short_command(cmd) => {
                return self.run_short_subcommand();
            }
            "status" | "doctor" | "search" | "ask" | "edit-segment" | "set-speaker"
            | "rename-speaker" | "mcp-stdio" => {}
            other => return Err(format!("未知命令：{other}；运行 koe --help 查看用法")),
        }

        if let DoctorMode::Replay(bundle_path) = &self.doctor_mode {
            let report = run_doctor_replay(bundle_path)?;
            println!("{report}");
            return Ok(());
        }

        let workspace_path = self.path()?;
        if self.bridge_policy == BridgeConnectionPolicy::BridgeOnly && self.command == "mcp-stdio" {
            return mcp::serve(McpBackend::BridgeOnly(BridgeOnlyClient::new(
                workspace_path,
            )));
        }
        let readonly = matches!(self.command.as_str(), "doctor" | "search");
        self.with_workspace_backend(&workspace_path, readonly, |backend| {
            self.dispatch_workspace_command(backend)
        })
    }

    fn with_workspace_backend<F>(&self, workspace_path: &Path, readonly: bool, run: F) -> Result<(), String>
    where
        F: FnOnce(WorkspaceBackend<'_>) -> Result<(), String>,
    {
        if let Some(mut client) = BridgeClient::try_connect(workspace_path)? {
            return run(WorkspaceBackend::Online {
                client: &mut client,
                workspace: workspace_path,
            });
        }
        if self.bridge_policy == BridgeConnectionPolicy::BridgeOnly {
            return Err(BRIDGE_OFFLINE_ERROR_MESSAGE.into());
        }
        if readonly {
            let mut runtime = KoeRuntime::open_readonly_fast(workspace_path)?;
            return run(WorkspaceBackend::Offline(&mut runtime));
        }
        let mut runtime = KoeRuntime::open(workspace_path)?;
        runtime.poll_timers(0, now());
        run(WorkspaceBackend::Offline(&mut runtime))
    }

    fn fetch_tools_list(&self) -> Result<Value, String> {
        match self.path() {
            Ok(workspace_path) => {
                if let Some(mut client) = BridgeClient::try_connect(&workspace_path)? {
                    return client.mcp_tools_list().map_err(|err| err.message);
                }
                if self.bridge_policy == BridgeConnectionPolicy::BridgeOnly {
                    return Err(BRIDGE_OFFLINE_ERROR_MESSAGE.into());
                }
                Ok(KoeRuntime::mcp_tools_list())
            }
            Err(err) => {
                if self.bridge_policy == BridgeConnectionPolicy::BridgeOnly {
                    return Err(err);
                }
                Ok(KoeRuntime::mcp_tools_list())
            }
        }
    }

    fn run_tool_subcommand(self) -> Result<(), String> {
        match parse_tool_cli(&self.sub_args)? {
            ToolCliAction::List => {
                let output = format_tool_list(self.fetch_tools_list()?)?;
                println!("{output}");
                Ok(())
            }
            ToolCliAction::Schema(target) => {
                let output = format_tool_schema(self.fetch_tools_list()?, target.as_deref())?;
                println!("{output}");
                Ok(())
            }
            ToolCliAction::Call { name, args } => {
                let workspace_path = self.path()?;
                let readonly = KoeRuntime::is_mcp_read_only_tool(&name)
                    && !is_live_session_only_destructive_tool(&name, &args);
                self.with_workspace_backend(&workspace_path, readonly, |mut backend| {
                    let output = backend.call_tool(&name, args)?;
                    println!("{output}");
                    Ok(())
                })
            }
        }
    }

    fn run_short_subcommand(self) -> Result<(), String> {
        let call = parse_short_command(&self.command, &self.sub_args)?;
        let workspace_path = self.path()?;
        let readonly = self.command == "view";
        self.with_workspace_backend(&workspace_path, readonly, |mut backend| {
            let output = backend.call_tool(call.tool, call.args)?;
            println!("{output}");
            Ok(())
        })
    }

    fn run_device_subcommand(self) -> Result<(), String> {
        if self.bridge_policy == BridgeConnectionPolicy::BridgeOnly {
            return Err("device wifi-sync 仅支持离线直连模式，不支持 --bridge-only".into());
        }
        match self.words.first().map(String::as_str) {
            Some("wifi-sync") => {
                let host = self
                    .wifi_sync
                    .host
                    .ok_or("用法：koe device wifi-sync --host <IP> --port <PORT> --file-id <ID> [--udp-port 32003] [--session-key <64-hex>] [--cert-sha256 <64-hex>] [--plaintext-ws]")?;
                let file_id = self.wifi_sync.file_id.ok_or("缺少 --file-id <ID>")?;
                let endpoint = WifiSoftApEndpoint {
                    ip: host.octets(),
                    port: self.wifi_sync.port,
                };
                let mut sync_opts = if self.wifi_sync.plaintext_ws {
                    WifiSyncOptions::plaintext(endpoint)
                } else if let Some(pin) = self.wifi_sync.cert_sha256 {
                    WifiSyncOptions::with_pinned_sha256(endpoint, pin)
                } else {
                    WifiSyncOptions::pinned(endpoint)
                };
                sync_opts.udp_keepalive_port = self.wifi_sync.udp_port;
                let workspace_path = self.path()?;
                if BridgeClient::try_connect(&workspace_path)?.is_some() {
                    return Err(
                        "Koe.app 正在运行并占用工作区本地桥；请先退出 Koe.app 后再执行 device wifi-sync"
                            .into(),
                    );
                }
                let mut runtime = KoeRuntime::open(workspace_path)?;
                let receipt = runtime.sync_bean_file_over_wifi(
                    &sync_opts,
                    file_id,
                    self.wifi_sync.session_key,
                    now(),
                )?;
                println!(
                    "{}",
                    json!({
                        "fileId": receipt.file_id,
                        "expectedWireBytes": receipt.expected_wire_bytes,
                        "receivedSlices": receipt.received_slices,
                        "newlyDownloadedSlices": receipt.newly_downloaded_slices,
                        "wireBytesReceived": receipt.wire_bytes_received,
                        "udpKeepalivesSent": receipt.udp_keepalives_sent,
                        "recordIds": receipt.record_ids,
                        "custodySha256": receipt.custody_receipt.as_ref().map(|r| r.sha256_hex()),
                    })
                );
                Ok(())
            }
            _ => Err("用法：koe device wifi-sync --host <IP> --port <PORT> --file-id <ID>".into()),
        }
    }

    fn dispatch_workspace_command(&self, mut backend: WorkspaceBackend<'_>) -> Result<(), String> {
        let output = match self.command.as_str() {
            "status" => match &mut backend {
                WorkspaceBackend::Online { client, .. } => client.status()?,
                WorkspaceBackend::Offline(runtime) => runtime.snapshot(now()),
            },
            "doctor" => match &self.doctor_mode {
                DoctorMode::Snapshot => match &mut backend {
                    WorkspaceBackend::Online { client, .. } => client.doctor()?,
                    WorkspaceBackend::Offline(runtime) => {
                        if runtime.is_readonly_fast() {
                            runtime.doctor_snapshot_readonly()
                        } else {
                            runtime.doctor_snapshot(now())
                        }
                    }
                },
                DoctorMode::Bundle(target_path) => {
                    let bundle = match &mut backend {
                        WorkspaceBackend::Online { client, .. } => client.diagnostics()?,
                        WorkspaceBackend::Offline(runtime) => {
                            serde_json::to_value(runtime.export_diagnostics_bundle(now()))
                                .map_err(|e| format!("序列化诊断包失败：{e}"))?
                        }
                    };
                    if let Some(path) = target_path {
                        let serialized = serde_json::to_string_pretty(&bundle)
                            .map_err(|e| format!("格式化诊断包失败：{e}"))?;
                        write_atomic_private(path, serialized.as_bytes())
                            .map_err(|e| format!("写入诊断包失败：{e}"))?;
                        json!({
                            "written": true,
                            "path": path.to_string_lossy(),
                            "bundleVersion": bundle["bundleVersion"],
                            "entries": bundle["flightRecorder"]["entries"].as_array().map_or(0, Vec::len),
                        })
                    } else {
                        bundle
                    }
                }
                DoctorMode::Replay(bundle_path) => run_doctor_replay(bundle_path)?,
            },
            "search" | "ask" => self.query(&mut backend)?,
            "edit-segment" | "set-speaker" | "rename-speaker" => {
                self.edit_transcript(&mut backend)?
            }
            "mcp-stdio" => {
                let mcp_backend = match backend {
                    WorkspaceBackend::Offline(runtime) => McpBackend::Offline(runtime),
                    WorkspaceBackend::Online { client, workspace } => {
                        McpBackend::Online { client, workspace }
                    }
                };
                return mcp::serve(mcp_backend);
            }
            other => return Err(format!("未知命令：{other}；运行 koe --help 查看用法")),
        };
        println!("{output}");
        Ok(())
    }

    fn query(&self, backend: &mut WorkspaceBackend<'_>) -> Result<Value, String> {
        let text = self.words.join(" ");
        let search = self.command == "search";
        if text.trim().is_empty() {
            return Err(if search {
                "请输入搜索内容"
            } else {
                "请输入问题"
            }
            .into());
        }
        let mut args = if search {
            json!({"query": text, "limit": self.limit})
        } else {
            json!({"question": text})
        };
        if let Some(id) = &self.record {
            args["record_id"] = json!(id);
        }
        if search {
            if let Some(date_from) = &self.search_filters.date_from {
                args["date_from"] = json!(date_from);
            }
            if let Some(date_to) = &self.search_filters.date_to {
                args["date_to"] = json!(date_to);
            }
            if let Some(speaker) = &self.search_filters.speaker {
                args["speaker"] = json!(speaker);
            }
            if let Some(mode) = &self.search_filters.mode {
                args["mode"] = json!(mode);
            }
        }
        backend.call_tool(&self.command, args)
    }

    fn edit_transcript(&self, backend: &mut WorkspaceBackend<'_>) -> Result<Value, String> {
        let record_id = self.record.as_deref().ok_or("缺少 --record <ID>")?;
        let words = &self.words;
        let mut args = match self.command.as_str() {
            "rename-speaker" => {
                if words.len() != 2 {
                    return Err(
                        "用法：koe rename-speaker --record <ID> \"<原说话人>\" \"<新说话人>\""
                            .into(),
                    );
                }
                json!({"action": "rename_speaker", "from_speaker": words[0], "to_speaker": words[1]})
            }
            "edit-segment" | "set-speaker" => {
                let segment_id = words.first().ok_or("缺少片段 ID")?;
                if self.command == "edit-segment" {
                    if words.len() < 2 {
                        return Err("缺少要更新的原文内容".into());
                    }
                    json!({"action": "edit_segment", "segment_id": segment_id, "text": words[1..].join(" ")})
                } else {
                    let speaker = (words.len() > 1).then(|| words[1..].join(" "));
                    json!({"action": "set_speaker", "segment_id": segment_id, "speaker": speaker})
                }
            }
            _ => unreachable!("not a transcript edit command"),
        };
        args["record_id"] = json!(record_id);
        backend.call_tool("edit_transcript", args)?;
        backend.call_tool("get_record", json!({"record_id": record_id}))
    }
}

fn is_live_session_only_destructive_tool(name: &str, args: &Value) -> bool {
    match name {
        "prepare_destructive_action" => true,
        "manage_trash" => matches!(
            args.get("action").and_then(Value::as_str),
            Some("purge_record" | "empty_trash")
        ),
        "dji_control" => matches!(
            args.get("action").and_then(Value::as_str),
            Some("clean_verified_volume")
        ),
        _ => false,
    }
}

impl WorkspaceBackend<'_> {
    fn call_tool(&mut self, name: &str, args: Value) -> Result<Value, String> {
        match self {
            Self::Online { client, .. } => client.call_tool_value(name, args),
            Self::Offline(runtime) => {
                if is_live_session_only_destructive_tool(name, &args) {
                    return Err(
                        "两步永久销毁确认令牌仅驻留活体会话内存，离线单次 CLI 退出后令牌会立即失效；请先启动 Koe.app（经 koe.sock / --bridge-only）或使用常驻 koe mcp-stdio 会话执行"
                            .into(),
                    );
                }
                mcp::call_offline_tool(runtime, name, &args).map_err(|err| err.message)?
            }
        }
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn main() {
    if let Err(error) = Options::parse_from(env::args().skip(1)).and_then(Options::run) {
        eprintln!("{}", json!({"error":error}));
        std::process::exit(1);
    }
}

struct TempReplayDir(PathBuf);

impl TempReplayDir {
    fn create() -> Result<Self, String> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let dir = env::temp_dir().join(format!(
            "koe-cli-replay-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).map_err(|e| format!("创建临时回放目录失败：{e}"))?;
        Ok(Self(dir))
    }
}

impl Drop for TempReplayDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_doctor_replay(bundle_path: &Path) -> Result<Value, String> {
    let file = File::open(bundle_path).map_err(|e| format!("无法打开诊断包文件：{e}"))?;
    let mut raw = Vec::new();
    file.take(MAX_REPLAY_BUNDLE_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(|e| format!("读取诊断包失败：{e}"))?;
    if raw.len() as u64 > MAX_REPLAY_BUNDLE_BYTES {
        return Err("诊断包文件超过 16 MiB 上限".into());
    }
    let bundle: DiagnosticsBundle =
        serde_json::from_slice(&raw).map_err(|e| format!("解析诊断包失败：{e}"))?;
    let temp_dir = TempReplayDir::create()?;
    let report = KoeRuntime::replay_bundle(&temp_dir.0, &bundle)?;
    serde_json::to_value(report).map_err(|e| format!("序列化回放结果失败：{e}"))
}

fn help() {
    println!("Koe {}\n\n用法：koe <命令> [参数]\n\n命令：\n  status                  查看与原生应用同源的工作区快照\n  doctor                  查看工作区、设备与模型状态\n  doctor --bundle [路径]  导出脱敏后的诊断包（默认输出到标准输出）\n  doctor --replay <文件>  在临时隔离工作区确定性回放诊断包\n  tool list               列出全部 28 个 MCP 工具定义\n  tool schema [名称]      查看单个或全部 MCP 工具参数 Schema\n  tool call <名称>        调用任意 MCP 工具（支持 --json '{{...}}' / --args '{{...}}' / --stdin）\n  view <切面>             读取工作区切面视图（overview/quick_note/all_day/live_minutes/capture/playback/settings/trash/ask_history/projects/doctor）\n  capture <动作>          控制麦克风、系统音频与模式采集（start-mode/start-system-meeting/pause/resume/end/cancel/mark-highlight/promote-to-meeting/select-source/set-system-audio）\n  playback <动作>         控制音频回放（play/pause/seek/select-lane）\n  ui <动作>               控制界面导航、记录与原话定位、搜索、范围与窗口显隐（window status|show|hide|focus）\n  rollup <get|generate>   读取或生成指定日期全天听记 AI 每日回顾\n  import <路径>           按安全边界导入音频或文本文件\n  export <workspace|records> 导出单条、当日或批量记录 Markdown\n  trash <动作>            管理回收站（list/restore/prepare-purge/purge/prepare-empty/empty）\n  dji <动作>              控制 DJI 发射器与离线卷（set-tx-recording/import-volume/remember-volume/prepare-clean/clean-volume）\n  settings <域>           配置非密钥项（retention/audio-policy/inbox-sync/inbox-poll/speech/provider/dji）\n  search <内容>           搜索真实记录及来源（支持 --date-from/--date-to/--speaker/--mode/--record/--limit）\n  ask <问题>              查询记录；未配置模型时返回本地来源\n  edit-segment <片段> <词> 修改指定记录的单段原文（需配合 --record）\n  set-speaker <片段> [人]  设置或清空指定片段说话人（需配合 --record）\n  rename-speaker <原> <新> 批量重命名或合并说话人（需配合 --record）\n  mcp-stdio               提供全部 28 个工作区与设备 MCP 工具\n  verify-protocol         在内存中验证协议与编解码\n  device wifi-sync        显式经 D3200 SoftAP WSS 同步单条离线录音（绝不自动切系统 Wi-Fi）\n  benchmark [--safe]      运行协议和音频封装基准\n  version                 查看版本与构建号（或 --version / -V）\n\n参数：\n  --workspace <目录>      工作区（--export-dir 为兼容别名）\n  --bridge-only           仅通过 Koe.app 本地桥访问，不获取本地工作区排他锁\n  --json [对象]           输出 JSON（在 tool call / settings 中可附带 JSON 对象参数）\n  --record <ID>           限定 search/ask/view/export 或指定要编辑的记录\n  --limit <1..100>        搜索结果数量\n  --date-from/--date-to   按日期区间过滤 search（YYYY-MM-DD）\n  --speaker <名称>        按说话人过滤 search\n  --mode <模式>           按模式过滤 search（quick_note/all_day/meeting）\n\n默认工作区：~/Library/Containers/com.anker.ankerRecorder/Data/Library/Application Support/KoeWorkspace\nKoe.app 运行时自动经本地桥访问活体会话；未运行时默认打开本地工作区，传入 --bridge-only 时不抢锁。", koe_engine::KOE_APP_VERSION);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_parse_bridge_only_for_mcp_and_subcommands() {
        let default_opts = Options::parse_from(["mcp-stdio"]).unwrap();
        assert_eq!(default_opts.command, "mcp-stdio");
        assert_eq!(
            default_opts.bridge_policy,
            BridgeConnectionPolicy::AutoFallback
        );

        let flag_opts = Options::parse_from(["--mcp-stdio", "--bridge-only"]).unwrap();
        assert_eq!(flag_opts.command, "mcp-stdio");
        assert_eq!(flag_opts.bridge_policy, BridgeConnectionPolicy::BridgeOnly);

        let sub_opts = Options::parse_from(["--bridge-only", "status"]).unwrap();
        assert_eq!(sub_opts.command, "status");
        assert_eq!(sub_opts.bridge_policy, BridgeConnectionPolicy::BridgeOnly);
    }

    #[test]
    fn cli_subcommand_with_bridge_only_fails_fast_without_locking_workspace() {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let dir = env::temp_dir().join(format!(
            "kcli-bo-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let lock_path = dir.join(".koe-workspace.lock");

        let opts = Options::parse_from([
            "status",
            "--bridge-only",
            "--workspace",
            dir.to_str().unwrap(),
        ])
        .unwrap();
        let err = opts
            .run()
            .expect_err("offline bridge-only status must fail fast");
        assert_eq!(err, BRIDGE_OFFLINE_ERROR_MESSAGE);
        assert!(!lock_path.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn options_parse_opt_in_device_wifi_sync_flags_and_reject_invalid_inputs() {
        let valid = Options::parse_from([
            "device",
            "wifi-sync",
            "--host",
            "192.168.43.1",
            "--port",
            "443",
            "--udp-port",
            "32003",
            "--file-id",
            "1792377669",
            "--session-key",
            &"42".repeat(32),
            "--cert-sha256",
            koe_engine::protocol::wifi::D3200_WIFI_CERT_SHA256_HEX,
        ])
        .unwrap();
        assert_eq!(valid.command, "device");
        assert_eq!(valid.words, vec!["wifi-sync"]);
        assert_eq!(valid.wifi_sync.host, Some(Ipv4Addr::new(192, 168, 43, 1)));
        assert_eq!(valid.wifi_sync.port, 443);
        assert_eq!(valid.wifi_sync.udp_port, 32003);
        assert_eq!(valid.wifi_sync.file_id, Some(1_792_377_669));
        assert_eq!(valid.wifi_sync.session_key, Some([0x42u8; 32]));
        assert_eq!(
            valid.wifi_sync.cert_sha256,
            Some(koe_engine::protocol::wifi::D3200_WIFI_CERT_SHA256)
        );
        assert!(!valid.wifi_sync.plaintext_ws);

        assert!(Options::parse_from(["device", "wifi-sync", "--host", "not-an-ip"]).is_err());
        assert!(Options::parse_from(["device", "wifi-sync", "--port", "0"]).is_err());
        assert!(Options::parse_from(["device", "wifi-sync", "--file-id", "0"]).is_err());
        assert!(Options::parse_from(["device", "wifi-sync", "--cert-sha256", "abcd"]).is_err());
    }
}
