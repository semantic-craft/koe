# ADR 0007：Soundcore-First 架构演进、日常离线流转与 Agent 文本桥梁

- **状态：** 已采纳（PR-1 起实施；产品硬件顺位与默认展开策略替代 [ADR 0006](0006-dji-first-product-architecture.md) 中的「DJI 唯一一等硬件」定位）
- **日期：** 2026-12-13
- **关联文档：** [ARCHITECTURE.md](../ARCHITECTURE.md)、[mode-workspaces.md](../mode-workspaces.md)、[PROTOCOL.md](../../PROTOCOL.md)、[SECURITY.md](../../SECURITY.md)、[ADR 0004](0004-autonomous-ingest-and-agent-boundary.md)、[ADR 0005](0005-dji-mic-mini-2s-integration.md)、[ADR 0006](0006-dji-first-product-architecture.md)

## 1. 背景与决策动机

Koe 在 Wave 1–4 合入 DJI Mic Mini 2S 完整能力后，验证了高保真双 TX 内录与充电仓高速导出链路；但在实际日常连续佩戴场景中，核心瓶颈落在两类现实约束上。

1. **佩戴频率决定主入口：** Soundcore Work（D3200）具备全天随身佩戴、实体按键直录与 58.2 GB 独立闪存优势，适合无准备对话、日常灵感与跨端随手捕捉。DJI Mic Mini 2S 仅在桌面接 RX 会议或携带 TX/充电仓外采时插线出现，日常闲置时不该长期占据未连接横幅与设置首屏。
2. **长期可信先于新功能：** 实机高频故障集中在四个底层缺口：
   - 豆子设备端暂停（`0x18 0x82 [0x02]`，即 `recording_status == 2`）当前通过 `finalize_active_transfer(now)`（内部传 `true`）结单并签发 `CustodyReceipt`，且同一 `file_id` 暂停后再连录会从 `slice 0` 重新投递前缀；
   - Mac 在显式释放（`autoConnect == false`）与跨端让出时会抹除 `savedPeripheralKey`，同时 DarkWake（Power Nap）在锁屏状态下触发无意义 BLE 扫描；
   - `scripts/install-macos.sh` 遇到运行中的旧版 `Koe.app` 直接阻断失败，人工强杀则会绕过 `NativeQuitCoordinator` 中断正在进行的采集落盘；
   - 离线超长文件全量进 256 MiB 内存缓冲与 48 kHz RIFF WAV 4 GiB（约 12.42 小时）上限，且手机外采录音缺少免重复云端转写的文本直通桌面链路。

为此，Koe 确立 **Soundcore-First + DJI 一等备选双栖** 长期架构，通过 5 个有序 PR 分步收敛，单个 PR 严守单一职责与自动化+真机双轨验证。

## 2. 架构决策

### 2.1 硬件主次顺位与零回退兼容

- **自动音源优先级：** `CaptureSourcePreference::Auto` 的默认选源顺位调整为：
  1. `Bean`（BLE 已连接且处于空闲就绪态）；
  2. `DJI RX`（`audio_ready` 且未配置 `avoid_dji`）；
  3. 外置 USB/蓝牙麦克风（跳过虚拟 loopback 设备）；
  4. 系统默认内置麦克风。
- **DJI 零功能回退：** [ADR 0005](0005-dji-mic-mini-2s-integration.md) 与 [ADR 0006](0006-dji-first-product-architecture.md) 已落地的 6 项双向 DUML 控制、充电仓目录导入、2TX NCC 对齐合轨及 RX L/R 分轨能力保持完整有效。界面默认折叠未接入的 DJI 状态；一旦检测到 DJI RX 或充电仓接入，界面自动展开 DJI 次席入口与控制面板。
- **静默按键启录：** 物理豆子按键触发 `liveRecordId` 变化时，三端仅静默刷新菜单栏状态（macOS Dayring 变色）与快照状态，禁止弹出或抢占桌面当前焦点窗口。

### 2.2 D3200 暂停托管安全与 58.2 GB 零自动删档

- **状态机严格隔离暂停与封箱：**
  - `TransportSession`（[crates/koe-engine/src/session/transfer.rs](../../crates/koe-engine/src/session/transfer.rs)）显式跟踪 `PausedOnDevice`（由 `0x18 0x82 [0x02]`、`1A/06` 状态 `2` 或设备握手 `recording_status == 2` 触发）。
  - 暂停分段落盘后必须标记 `FinalizedRecording.is_complete = false`。`DeviceCustody`（[crates/koe-runtime/src/device/custody/mod.rs](../../crates/koe-runtime/src/device/custody/mod.rs)）对 `is_complete == false`、`recording_status == 2`（暂停未封箱）或 `base_slice_offset > 0` 的续录前缀**严禁签发 `CustodyReceipt`**。
  - 当同一 `file_id` 从暂停态继续录制（`1A/06` 状态 `1` 或目录重连识别）时，`finalize_staged_catalog` 与 `ingest` 分发入口必须以该文件已捕获片数 `captured_slices` 作为 `base_slice_offset` 续接，禁止从 `slice 0` 重新回灌已落盘前缀。
- **D3200 硬件闪存零自动删档：**
  - 针对豆子 58.2 GB 机载存储，Koe 永久禁止后台无人值守自动删档，避免未封箱、低时间戳未对齐或跨端尚未同步的设备原声丢失。
  - 设备删档（`0x04`）仅可由人工显式维护动作触发，且必须继续通过现有 `CustodyReceipt`、`contentHash` 与磁盘音频存在性校验。

### 2.3 BLE 内存暂让态、DarkWake 过滤与已知外设重连

- **暂让与持久开关解耦：** `BluetoothBridge`（[BluetoothBridge+Control.swift](../../platforms/apple-shared/Sources/KoeAppleCore/BluetoothBridge+Control.swift)、[BluetoothBridge+Reconnect.swift](../../platforms/apple-shared/Sources/KoeAppleCore/BluetoothBridge+Reconnect.swift)）引入仅存内存的 `BleHostYieldState`（`PR-1` 接线连续锁屏 2 分钟让出 `.screenLocked`，并保留 `.phoneHandoff` 与 `.hostSleep` 枚举位）。暂让动作仅取消连接与退避扫描定时器，**绝不移除 `savedPeripheralKey`，也不改写持久化的 `ble_auto_connect`**。
- **控制台与锁屏过滤：** [KoeMacApp.swift](../../platforms/macos/Sources/Koe/KoeMacApp.swift) 响应 `NSWorkspace.didWakeNotification` 时，必须确认会话处于活动控制台且屏幕未锁屏（过滤 DarkWake 与 Power Nap 静默唤醒）。屏幕锁定超过 2 分钟自动进入暂让态；解锁控制台时优先按 `savedPeripheralKey` 检索 `retrievePeripherals(withIdentifiers:)` 直接回连已知外设，避免全量广播盲扫耗电。

### 2.4 日常随身离线流水线（PR-3 演进边界）

- **流式盘暂存：** 用磁盘流 `.bean-pull-staging/<file_id>.part` 与原子 `.part.meta`（磁盘不落任何密钥字节）替代 `256 MiB` 内存 `opus_buffer` 上限，支持断链后按 `166 * N` 字节精确续传。
- **超长文件保护：** `.opus` 设为磁盘长期主本，超过 48 kHz RIFF WAV 4 GiB 上限（约 12.42 小时）的文件按有界窗口分段解码供本地/云端转写，避免 `WavCapacityExceeded` 与内存峰值飙升。
- **防饥饿拉取调度与智能分流：** 离线队列按「半截 `.part`（含防饥饿计数） > `< 15 min` 最新闪记快车道 > 长文件从新到旧」排序；拉取结束后按 `< 3 min` 进 `QuickNote`、`>= 3 min` 按离线 VAD 静音边界拆段进 `AllDay`（注：`v2.9.0` `#969` 起，离线普通长录底层仍按 `180 s` 切片托管与转写，但按单次采集归入同一 `voice_notes` 入口整篇整理，详见 [mode-workspaces.md](../mode-workspaces.md)）。
- **重点标记与对时护栏：** 硬件双击 `SliceMark`（`flags & 0x01`）经 `segment_covering_ms` 标红为 `[S# ★ 重点标记]` 注入纪要提示词并保留前端跳转标签；`PR-3` 规划新增的 `DeviceCommands::sync_time`（`0x01/0xA6`）须在实机 `04.92` 固件向量验明后再启用，低时间戳未同步 `file_id < 1_700_000_000` 禁止盲目合并前缀。

### 2.5 本地原声过期与纯文字 Agent 桥梁（PR-4 演进边界）

- **单机原声过期策略：** `local_audio_retention_days`（macOS 默认 30 天，移动端默认 7 天，设 0 关闭）仅清理超出期限且已完成转写的本地 `.opus`/`.wav`（加星、归档、回收站及未转写记录豁免），**原文段落、说话人及有据纪要永久保留**，并绝不回删 D3200 设备闪存。
- **零原声中转协议：** 移动端（iOS iCloud `KoeInbox` 与 Android 用户选定 SAF 目录）与 Mac 之间只同步 `audio.included == false` 的 `.koepack v2`（携带 `device_file_id`、`contentHash`、原文分段、标记与已校验纪要）。Mac 侧按 `(device_file_id, contentHash)` 幂等入库并原子删除已消费中转包，确保零重复云端 ASR 计费，并通过 `koe.sock` MCP 只读暴露给外部 Agent。

### 2.6 优雅安装与 System 1 验收（PR-1 与 PR-5）

- **优雅退出重装：** [scripts/install-macos.sh](../../scripts/install-macos.sh) 在向旧版应用发送退出请求前，先查询 `koe.sock` 确认无活跃采集或离线传输（若正在录音则直接报错退出，避免触发 `NativeQuitCoordinator` 自动停录），仅在空闲时经 Cocoa AppleEvent（`osascript`）请求退出，禁止发送 `SIGTERM` 或 `SIGKILL`；`--dry-run` 仅在暂存目录校验打包与自检，绝不退出运行中宿主或覆盖目标；常规安装完成后若原应用处于运行态则自动重开安装目标。
- **低成本日常验收：** PR-5 提供 `scripts/koe-accept.py` 聚合离线静态契约、`--verify-protocol`、`--parity`、`doctor --replay` 及移动端模拟验证；所有依赖实体 D3200、双 TX 与公证签名的真机检查保留独立人工清单，不阻断自动化合规代码合并。

## 3. 五阶段 PR 演进路线

| 阶段 | 范围与核心交付 | 依赖 | 状态门禁 |
|---|---|---|---|
| **PR-1** | 本 ADR 落盘、`PausedOnDevice` 托管隔离与偏移续录、BLE 暂让态与 DarkWake/锁屏控制、AppleEvent 优雅安装 | 无 | 自动化门禁通过即 squash 合并 |
| **PR-2** | 三端 Soundcore-First 默认选源与主入口、DJI 折叠次席与 6 项 DUML 零回退、禁按键抢焦点 | PR-1 | 含 UI 截屏与录屏人工审阅门禁 |
| **PR-3** | `.part` 流式盘暂存、防饥饿快车道、`< 3m / >= 3m` 分流、`[S# ★ 重点标记]`、超长分段解码、静默通知 | PR-1 | 含 UI 截屏与录屏人工审阅门禁 |
| **PR-4** | `local_audio_retention_days`、纯文字 `.koepack v2`、`KoeInbox` / SAF 幂等入库、MCP 扩展 | PR-2、PR-3 | 含设置与同步状态审阅门禁 |
| **PR-5** | `koe-accept.py` 单命令验收、DJI 冒烟脚本收口、`progress/progress.json` 更新 | PR-4 | 全量门禁通过即收口 |

各阶段修改文件清单遵循单写者边界，不跨 PR 抢改共享契约。

## 4. 与既有 ADR 的关系

- **继承与收紧 ADR 0004：** 完整保留 [ADR 0004](0004-autonomous-ingest-and-agent-boundary.md) 的四系统职责边界、单写者锁及云端零静默重扣费不变量；将第一阶段「延后设备自动删档」收紧为面向 D3200 58.2 GB 闪存的长期零自动删档规则。
- **完整保留 ADR 0005：** [ADR 0005](0005-dji-mic-mini-2s-integration.md) 定义的 DJI Mic Mini 2S 底层 DUML 指令集、充电仓只读导入与防重放结构全部保持不变。
- **演进修正 ADR 0006：** 收回 [ADR 0006](0006-dji-first-product-architecture.md) 中把 DJI 作为唯一常驻主界面的产品假设，将其定位为插线或离桌外采场景下的一等高保真双轨设备；双 TX 合成、立体声分轨与全部 DUML 控制维持零回退。
