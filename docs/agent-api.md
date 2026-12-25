# Koe Agent 接口与自动化指南

本文档说明本地 AI Agent（Antigravity、Codex、Claude Code 或自定义脚本）如何通过统一协议观测、控制与验收运行中的 Koe。全部接口共享 Rust 内核单一真相源，遵循 [ADR 0004](adr/0004-autonomous-ingest-and-agent-boundary.md) 的安全边界与 [ADR 0007](adr/0007-soundcore-first-and-agent-workflow.md) 的后台静默约定。

## 三平面架构

| 平面 | 入口 | 适用场景 |
| --- | --- | --- |
| **MCP 工具面** | `/Applications/Koe.app/Contents/MacOS/koe-cli mcp-stdio --bridge-only` | 接入标准 MCP 客户端，调用全部 28 个深度领域工具 |
| **统一 CLI 面** | `~/.local/bin/koe`（软链至 `Koe.app/Contents/MacOS/koe-cli`） | 终端脚本、任意 Agent Shell 工具、零胶水调用任意 MCP 工具及短命令 |
| **macOS UI / AX 面** | `scripts/mac-ax` + `KoeAccessibilityID` | 按稳定 `AXIdentifier` 读取界面状态、触发原生控件、等待状态收敛与干净截窗 |

`Koe.app` 运行时在容器目录开放属主私有的 Unix Domain Socket（`<Container>/.koe/koe.sock`，目录权限 `0700`，套接字权限 `0600`，经 `getpeereid` 校验同 UID，协议单行上限 `2 MiB`）。通过桥接发起的变更直接作用于活体 `KoeRuntime` 并触发 `wakeup.notify()` 实时刷新桌面界面；未运行 `Koe.app` 时普通 CLI 默认回退文件锁直开工作区，传入 `--bridge-only` 则直接返回离线错误且绝不获取 `.koe-workspace.lock`。涉及两步内存确认令牌的永久销毁命令须经活体 `Koe.app`（`koe.sock`）或单进程常驻 `koe mcp-stdio` 会话执行，离线单次 CLI 会明确拒绝。

## 平面 1：28 个深度领域 MCP 工具

所有 MCP 工具定义由 `crates/koe-runtime/src/mcp_surface/definitions.rs` 统一维护，可通过 `koe tool list` 或 `koe tool schema <工具名>` 实时查询最新参数 Schema。

- **只读检索与切面视图（9 个）**：`search`、`get_today_brief`、`list_records`、`get_record`、`list_review_items`、`device_status`、`poll_updates`、`get_workspace_view`、`prepare_destructive_action`。
- **问答、笔记与转写编辑（8 个）**：`ask`、`review_item`、`complete_task`、`edit_item`、`create_note`、`annotate_segment`、`edit_transcript`、`manage_record`。
- **采集、回放与批量处理（6 个）**：`capture_control`、`playback_control`、`batch_manage_records`、`manage_trash`、`daily_rollup_control`、`import_export`。
- **配置、硬件与界面控制（5 个）**：`manage_vocabulary`、`configure_settings`、`device_control`、`dji_control`、`ui_control`。

典型 MCP 客户端配置示例（推荐常驻开启 `--bridge-only` 以免与 `Koe.app` 争锁）：

```json
{
  "mcpServers": {
    "koe": {
      "command": "/Applications/Koe.app/Contents/MacOS/koe-cli",
      "args": ["mcp-stdio", "--bridge-only"]
    }
  }
}
```

## 平面 2：统一 `koe` CLI

执行 `./scripts/install-macos.sh` 安装至 `/Applications/Koe.app` 或 `~/Applications/Koe.app` 时，脚本会同步编译并以同一 Developer ID 由内向外签名 `Contents/MacOS/koe-cli`，同时原子创建 `~/.local/bin/koe` 软链（若目标路径已存在常规文件或父目录含非法符号链接则拒绝覆盖并报错；`--dry-run` 不改动链接）。

### 通用工具命令

```bash
# 列出全部 28 个工具定义（离线不抢锁；Koe 运行时直连桥接）
koe tool list --json

# 查看单个或全部工具参数 Schema
koe tool schema get_workspace_view --json

# 调用任意 MCP 工具（支持 --json '{...}'、--args '{...}' 或 --stdin）
koe tool call list_records --bridge-only --json '{"mode":"meeting","limit":10}'
echo '{"query":"发布计划","limit":5}' | koe tool call search --bridge-only --stdin
```

### 常用短命令

所有短命令均直通对应 MCP 工具，统一支持 `--bridge-only`、`--workspace <目录>` 与 `--json` 输出。

```bash
# 结构化搜索（日期范围、说话人、模式、记录限定）
koe search "发布计划" --date-from 2026-12-01 --date-to 2026-12-14 --speaker 张三 --mode meeting --bridge-only

# 工作区切面视图（overview / quick_note / all_day / live_minutes / capture / playback / settings / trash / ask_history / projects / doctor）
koe view overview --bridge-only
koe view all_day --date 2026-12-14 --bridge-only

# 采集与回放控制
koe capture start-mode --mode quick_note --bridge-only
koe capture set-system-audio --enabled true --bridge-only
koe capture end --bridge-only
koe playback play --bridge-only
koe playback seek --position-ms 12000 --bridge-only
koe playback select-lane --lane mix --bridge-only

# 界面导航、原话定位与窗口显隐
koe ui navigate records --bridge-only
koe ui open-source <record_id> S1 --bridge-only
koe ui set-record-window 30 --bridge-only
koe ui set-ask-scope record --record <record_id> --bridge-only
koe ui window status --bridge-only
koe ui window show --bridge-only
koe ui window hide --bridge-only
koe ui window focus --bridge-only

# 全天 AI 每日回顾、导入与 Markdown 导出
koe rollup get 2026-12-14 --bridge-only
koe rollup generate 2026-12-14 --if-stale --bridge-only
koe import /Users/you/Notes/meeting.txt --bridge-only
koe export workspace /Users/you/Notes/out.md --record <record_id> --bridge-only
koe export records /Users/you/Notes/exports <id1> <id2> --no-sources --bridge-only

# 非密钥配置（严禁经 CLI/MCP 读写 API Key）
koe settings retention --days 30 --bridge-only
koe settings audio-policy local_only --bridge-only
koe settings inbox-sync --enabled true --inbox-dir /Users/you/KoeInbox --bridge-only
koe settings inbox-poll --bridge-only
koe settings provider --json '{"model":"deepseek-flash","enable_thinking":false}' --bridge-only

# 回收站与 DJI 控制
koe trash list --bridge-only
koe trash restore <record_id> --bridge-only
koe dji set-tx-recording 1 on --bridge-only
koe dji import-volume <volume_id> --bridge-only
```

`koe device wifi-sync` 仅用于离线直连 D3200 SoftAP 同步，显式拒绝 `--bridge-only`，并在检测到 `Koe.app` 本地桥在线时提前报错退出，不与桌面应用争夺工作区排他锁。

## 两步永久销毁确认协议

为防止外部录音原话中的提示词注入触发不可逆删除，以下三项永久销毁操作必须执行两步确认：

| 目标操作 | 第一步（只读预检签发令牌） | 第二步（携带 `confirm_token` 执行） |
| --- | --- | --- |
| 永久清除单条记录 | `koe trash prepare-purge <record_id>` | `koe trash purge <record_id> --confirm-token <tok>` |
| 清空回收站 | `koe trash prepare-empty` | `koe trash empty --confirm-token <tok>` |
| 清理已核验 DJI 闪存卷 | `koe dji prepare-clean <vol_id> [--expected-count <n>]` | `koe dji clean-volume <vol_id> --confirm-token <tok> [--expected-count <n>]` |

`prepare_destructive_action` 仅做只读预检，返回绑定目标集合哈希、单次有效且 60 秒过期的 `confirmToken`。若目标记录集合在预检与执行之间发生变化、令牌过期或重复提交，内核直接拒绝执行。由于 `confirmToken` 严格仅驻留活体会话内存且绝不落盘，上述两步命令必须在运行中的 `Koe.app`（经 `koe.sock` / `--bridge-only`）或单进程常驻 `koe mcp-stdio` 会话内连续完成；离线单次 CLI 调用会直接报错提示，避免签发进程退出即失效的无效令牌。

## 平面 3：macOS 语义无障碍与 `scripts/mac-ax`

原生 `KoeMacUI` 控件在 `platforms/apple-shared/Sources/KoeMacUI/AccessibilityIDs.swift` 中集中登记稳定标识符（前缀 `koe.*`，例如 `koe.sidebar.nav.records`、`koe.today.start-meeting`、`koe.workspace.section-title`），带状态控件同步暴露语义 `accessibilityValue`。

`scripts/mac-ax` 默认按 Bundle ID `com.anker.ankerRecorder` 定位运行中的 `Koe.app`（macOS 27.3+ 需在 `System Settings -> Privacy & Security -> System & App Protection Override (系统与App保护覆盖)` 中点击 `+ -> Recently Requested (最近请求) -> Override System Protections (覆盖系统保护)`，或执行 `macos-perm ensure` 为终端/宿主应用授权；macOS 27.0–27.2 为 `Device Control and Data Access`，macOS 26 及更早为 `Accessibility`）：

```bash
# 检查当前宿主进程的 4 态权限状态（granted / needs_restart / limited / denied）或执行非抢焦探针
scripts/mac-ax permissions --json
scripts/mac-ax --macos-perm-probe /tmp/koe-mac-ax-perm.json

# 以 JSON 导出当前窗口的语义控件树
scripts/mac-ax dump --json --scope window

# 按稳定 AXIdentifier 点击、输入并触发 SwiftUI .onSubmit
scripts/mac-ax press --id koe.sidebar.nav.records --json
scripts/mac-ax type --id koe.records.search-field "发布计划" --clear --submit --json

# 等待目标控件出现后按 CGWindowID 干净截窗
scripts/mac-ax wait --id koe.workspace.section-title --timeout 5 --json
scripts/mac-ax screenshot /tmp/koe-records.png --json
```

`scripts/test_minimal_contracts.py` 已接入 `./scripts/verify-local.sh`，持续守护 `KoeAccessibilityID` 静态标识唯一性与 legacy 兼容契约。

## 安全与后台静默边界

- **零凭据与 Keychain 隔离（ADR 0004）**：MCP 与 CLI 不提供任何读取、回显或写入 API Key 及 macOS Keychain 凭据的入口。`get_workspace_view(view="settings")` 只返回脱敏后的配置与凭据就绪状态，`configure_settings` 遇到未知密钥字段直接拒绝。
- **文件系统路径边界**：`import_export` 与 `configure_settings(domain="inbox_sync")` 仅接受绝对路径，拒绝 `..`、任何路径段上的符号链接，以及 `/etc`、`/System`、`/usr`、`/Library`、`~/.private_keys`、`~/.ssh`、`~/.aws`、`~/.gnupg`、`~/Library/Keychains`、`~/Archive` 等受保护目录。
- **响应预算与防重扣费（ADR 0004）**：工具响应受 `1.2 MiB` 字节预算裁剪并严格低于 `2 MiB` 单行协议上限；`manage_record` 支持 `if_idle`，`daily_rollup_control` 支持 `--if-stale` 与 `RequestKey` 防重复云端调用。
- **后台静默不抢焦点（ADR 0007）**：`capture_control` 默认 `stay_on_page: true`；`ui_control` 的 `window_action="show"` 通过 `KoeWindowPresenter` 仅取消最小化并 `orderFront` 显示窗口，不激活应用也不抢占当前前台焦点；`window_action="hide"` 隐藏窗口并关闭离屏 UI 切片更新；仅在显式调用 `window_action="focus"` 或向 `scripts/mac-ax` 传入 `--activate` 时才前置激活 Koe 窗口。
