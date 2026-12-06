# ADR 0006：DJI-First 产品架构与四阶段演进路线

## 状态与定位

- **状态：** 已采纳（PR 0 架构基线），面向 Wave 1–4 增量交付。
- **与 [ADR 0005](0005-dji-mic-mini-2s-integration.md) 的关系：** ADR 0005 定义了 DJI Mic Mini 2S 的底层多格式 WAV 导入、充电仓卷识别、IF4 Bulk DUML v2 协议及 Helios 实机取证（Phase 1 + Phase 2 基础集成已于 `#859`、`#864` 合入）。本 ADR 承接其底座，将 DJI Mic Mini 2S 升格为 Koe 唯一一等专属硬件（替代 ADR 0005 中「与 D3200 并列」的早期表述），并锁定产品体验、状态流转、安全不变量与四波 PR 拆解。

## 七项锁定架构决策

### 1. 硬件层级（唯一一等主角）与自动音源优先级

- **唯一主角：** DJI Mic Mini 2S 成为 Koe 唯一一等专属硬件；`模式选择` 顶栏状态条、`录音管理` 专属硬件区及首次引导文案均围绕 DJI Mic Mini 2S 构建。
- **自动音源优先级：** `CaptureSourcePreference::Auto` 解析顺序锁定为：
  `DJI RX（audio_ready 且存在 DJI USB 音频输入）> 系统默认/蓝牙麦克风 > Soundcore Work 录音豆（D3200）`。
- **防「录空气」守门：** 保留 `avoid_dji` 规则——当 DJI RX 插入但全部 TX 在仓或离线（`!audio_ready`）时，自动音源必须避开空 RX，回退到系统/蓝牙麦，并明确投影原因。
- **兼容硬件降级：** Soundcore Work 录音豆折叠进入「兼容硬件 / 更多设备」，未连接时不常驻侧边栏或主工作区，仅在真实连接、正在连接、被手动选中或存在待导入文件时呈现状态卡片与 Mac/手机接管控制。

### 2. 桌面实时 + 离桌回仓双主力工作流

- **桌面实时采集：** DJI RX 提供 48 kHz USB 实时输入，直接驱动 `实时纪要`（支持叠加 Mac 系统音频双路采集）与 `随心闪记`。
- **离桌独立内录与回仓导入：** 离桌场景使用 TX 板载 14.5 GB 内录（24-bit PCM 约 28 h / 32-bit Float 约 22 h）；回仓接入充电仓 USB Mass Storage（约 34 MB/s）后自动增量导入，并按时长与上下文智能分流：
  - 短片段 → `随心闪记`（QuickNote）
  - 长连续片段 → `全天听记`（AllDay）事件时间轴
  - 任意已入库记录均支持用户手动升级至 `实时纪要`（Meeting）视图整理

### 3. TX 实体内录键联动与回仓重叠去重

- **Responsay 互斥边界：** 严格保留 macOS Responsay v1.43.0+ 对 USB `0x2CA3:0x4015` IF0 Consumer HID 的独占。Koe 绝不申领或读写 IF0 HID，仅通过 IF4 Bulk DUML 监听 `TxInternalRecordingChanged`（`rec` 跳变）。
- **键控即闪记 + 高动态备份：** 桌面 RX 就绪时短按 TX 实体内录键，切换 Koe 桌面 `随心闪记` 实时录制；同时 TX 板载内录保留为高动态安全备份。
- **回仓时间窗去重与断尾补全：** 充电仓导入发现 WAV 时间窗口与既有桌面实时记录重叠时，不新建重复记录，而是将其挂载为原记录的高解析备份音轨；若用户中途走出无线接收范围导致桌面实时轨出现尾段缺失，以 TX 内录完整音频补全断连空档。

### 4. 2TX 自适应单人接力与双人物理分轨

- **主麦默认归属：** 支持将 TX1 指定为默认主麦（说话人默认标记为「我」）。
- **离线回仓自适应策略：**
  - **非重叠时段（TX1/TX2 交替）：** 视为单人续航接力，按时间轴顺接进连续全天记录。
  - **重叠时段（TX1 + TX2 同时内录）：** 自动合并为同一对话记录，按硬件轨道完成物理说话人分离（「我」vs「对方」，支持重命名）。
- **桌面实时双人分轨：** 当 RX 处于立体声模式（L=TX1、R=TX2）实时采集时，直接按声道拆分说话人。
- **无硬件时间码对齐：** DJI Mic Mini 2S 不提供硬件 SMPTE 时间码，离线双 TX 精对齐采用两阶段方案：先由 Koe 时钟同步（`encode_set_time`）提供的绝对时间戳做粗对齐，再通过重叠区音频互相关（cross-correlation）完成精细偏移校正。

### 5. 精选 6 项双向 DUML 控制（免切 DJI Mimo）

顶栏保持简洁，仅展示连接态与关键遥测；在「硬件设置」抽屉集中提供 6 项高频控制（连同既有时钟同步与电量/在仓/剩余时长遥测）：

1. **32-bit Float 内录开关**
2. **麦克风指示灯关闭**（会议隐私 / 隐身模式）
3. **AI 降噪档位**（关闭 / 基础 / 强）
4. **自动内录策略**（随开机 / 随 RX / 低电等固件支持策略）
5. **声道模式**（单声道 / 立体声双人分轨）
6. **远程启停 TX 内录**

所有写操作经 IF4 Bulk DUML `encode_set_param` 下发，UI 展示状态必须以 RX/TX 回报帧回读后的 Rust 状态快照为唯一真相源，不做无回执假切换。

### 6. 移动端与 BLE 分期策略

- **当前范围（Mac-First）：** 先把 Mac 桌面实时采集、充电仓高速回仓导入、智能去重与双 TX 体验打磨完整；离桌依赖 TX 独立内录，回 Mac 后统一入仓处理。
- **后续延后范围：** 移动端 BLE 轻量遥控与遥测（`0xFFF4`/`0xFFF5`，不走低质量蓝牙语音链路）及移动端 USB-C 充电仓导入留待后续阶段；本路线所有 Rust 快照 DTO 变更仍须同步维护 iOS/Android 解码模型与测试，确保三端构建与契约测试持续全绿。

### 7. TX 14.5 GB 存储安全不变量

- **默认严格只读：** Koe 默认对充电仓挂载卷执行只读扫描与复制，绝不自动删除、清空或格式化任何 TX 文件。
- **手动安全清理门禁：** 仅提供需要用户二次确认的手动「清理已安全入库文件」动作；执行删除前逐文件核验三项必要条件，缺一不可：
  1. 目标音频已在 Koe 本地托管音频区持久化落盘；
  2. TX 源文件当前字节流计算出的 SHA-256 与已入库记录的源内容指纹精确匹配；
  3. 对应已入库记录在当前 `ProductStore` 中真实存在且未损坏。
- 凡未导入、正在导入、校验不匹配或导入失败的 TX 文件一律保留不动。

## 核心状态机与设计不变量

### 主工作区硬件三态投影

| 硬件状态 | 判定条件（Rust 真相源） | `模式选择` 顶栏与采集行为 |
| --- | --- | --- |
| **DJI RX 就绪** | `dji.audio_ready == true` 且存在匹配 DJI USB 音频输入 | 绿色就绪态；展示 DJI Mic Mini 2S 与在线 TX 电量摘要；自动音源选中 DJI RX；提示可直接开启模式或按 TX 内录键独立录制后回仓导入。 |
| **DJI 充电仓已挂载** | `!dji.volumes.is_empty()`（常见于 TX 归仓充电/导盘） | 蓝色挂载态；展示已挂载 TX 卷与待导入 WAV 摘要及快捷导入入口；自动音源受 `avoid_dji` 保护回退系统/蓝牙麦，并提示当前桌面实时录音使用回退麦克风。 |
| **DJI 未连接** | `!dji.audio_ready && dji.volumes.is_empty()` | 中性提示态；展示当前激活音源及 DJI 接入引导（「插入 DJI 接收器实时收音，或插入充电仓导入离线录音」）；未连接录音豆时不出现录音豆干扰提示。 |

三态转换完全由 Rust `koe-runtime` 根据 USB Bulk 状态帧、CoreAudio 输入列表与卷挂载事件驱动，状态变化附带单调递增 `generation` 投影至宿主：

- `未连接 -> RX 就绪`：插入 RX 且至少一颗 TX 离仓在线 + USB 音频输入就绪 → 自动音源切换至 DJI RX。
- `RX 就绪 -> 未连接 / 回退麦`：全部 TX 归仓或断连 → `audio_ready` 置 `false`，`avoid_dji` 阻止继续从空 RX 录空气；若录制中失去可用输入，显式投影未录音空档。
- `任意态 -> 充电仓已挂载`：卷监控发现符合 DJI 结构的挂载卷 → 触发只读稳定度探测与增量导入计划；卸载卷后回落至当前 RX/未连接状态。

### 不可破坏的五条架构不变量

1. **IF0 HID 零触碰：** 任何阶段禁止访问 `0x2CA3:0x4015` IF0 Consumer HID，保障 Responsay 键控零冲突。
2. **Rust 唯一状态所有权：** 设备拓扑、音源决策、去重归并、分轨对齐、安全清理判定全部归属 Rust（`koe-engine` / `koe-runtime` / `koe-client-services`）；原生宿主仅做系统 I/O 桥接、渲染带 `generation` 的快照并发送意图命令。
3. **TX 默认只读：** 未经用户显式二次确认与三重核验，禁止对充电仓挂载卷执行任何写/删操作。
4. **生产零假数据：** 禁止用 RMS 电平、静态文案或未回执控制状态伪造转写、说话人或硬件配置结果。
5. **脱敏飞行记录：** 延续 ADR 0005，`FlightRecorder` 持久化与导出前强制脱敏 `set=0x00, id=0x32` 与 `typ=0x01` 中的序列号及地址后缀。

## 四阶段 PR 拆解与验收规划

前置基线为 **PR 0（本文档）**：固化 7 项决策、状态机、触达边界与验收拆分，不改动业务代码。

### Wave 1：DJI 升格唯一主角与兼容硬件降级

- **目标 PR：** `feat/dji-first-wave1`
- **精确触达点：**
  - Rust：`crates/koe-runtime/src/capture/studio.rs`（一等 DJI 音源优先级 `DJI > 系统/蓝牙麦 > 录音豆` 与 `avoid_dji` 守门）、`crates/koe-runtime/src/projection/mode_workspaces.rs`（`ModePickerDto` 三态投影）、`crates/koe-runtime/src/command.rs` / `crates/koe-runtime/src/dispatch.rs`（必要快捷意图）
  - macOS / Apple Shared：`platforms/apple-shared/Sources/KoeAppleCore/ModeWorkspacesSnapshot.swift`、`DjiSnapshot.swift`、`platforms/apple-shared/Sources/KoeMacUI/TodayView.swift`、`CaptureView.swift`、`SidebarView.swift`、`DjiDevicePopoverView.swift`
  - 跨端契约同步：`platforms/ios/App/Sources/IOSModeWorkspacesView.swift`、`platforms/android/gradle-app/app/src/main/java/com/semanticcraft/koe/core/ModeWorkspaceModels.kt` 及跨端快照测试固件
- **自动化测试（先红后绿）：**
  - `crates/koe-runtime/tests/`：验证自动音源优先级、`avoid_dji` 拒绝空 RX、`ModePickerDto` 三态（RX 就绪 / 充电仓挂载 / 未连接）及录音豆连接/断开投影。
  - `platforms/apple-shared/Tests/` 与 Android/iOS 契约测试：验证新快照字段解码、录音豆折叠/展开与 DJI 主导状态展示。
- **独立 `ready-for-human` 真机验收：** 在 Helios / Mac 签名版上实测 RX 插拔、TX 离仓/入仓切换、充电仓挂载提示及录音豆真机兼容折叠。

### Wave 2：实体键闪记联动、智能分流、重叠去重与安全清理

- **目标 PR：** `feat/dji-first-wave2`（必要时拆为 2A 键控与智能分流 / 2B 去重补尾与安全清理两个小 PR）
- **精确触达点：**
  - Engine：`crates/koe-engine/src/dji/import.rs`（智能分流规则、时间窗重叠判定与备份音轨关联计划）、`crates/koe-engine/src/product/record.rs`（记录备份音轨/来源元数据与向后兼容反序列化）
  - Client Services：`crates/koe-client-services/src/recording_assets.rs`、`crates/koe-client-services/src/product_store.rs`（备份音轨持久化、SHA-256 核验查询）
  - Runtime：`crates/koe-runtime/src/device/dji.rs`（`TxInternalRecordingChanged` 触发桌面 `QuickNote` 启停且受 `audio_ready` 守门）、`crates/koe-runtime/src/device/dji_case.rs` & `crates/koe-runtime/src/device/dji_case/case_import.rs`（智能路由到 `QuickNote`/`AllDay`、时间窗重叠去重与断尾补全、三重核验安全清理执行器）、`crates/koe-runtime/src/capture/flow.rs`
  - macOS UI：`platforms/apple-shared/Sources/KoeMacUI/CaptureView.swift`、`RecordDetailView.swift`（备份音轨展示、手动升级为 `实时纪要`、二次确认安全清理交互）
- **自动化测试（先红后绿）：**
  - 纯 Rust 引擎与运行时集成测试：模拟 `TxInternalRecordingChanged` 跳变启停 `QuickNote`（离线/在仓时拒绝）；模拟短/长 WAV 回仓智能分流；模拟重叠桌面记录与断连缺尾的去重合轨；模拟安全清理对「已验证 / 未导入 / SHA-256 失配 / 孤儿记录」四类文件的删除与保护断言。
- **独立 `ready-for-human` 真机验收：** 真机短按 TX 内录键联动桌面 `QuickNote` 并确认 Responsay IF0 HID 无冲突；走远断连后回仓验证去重与尾段补全；在测试 WAV 上验证二次确认安全清理仅删已安全入库文件。

### Wave 3：精选 6 项双向 DUML 硬件控制抽屉

- **目标 PR：** `feat/dji-first-wave3`
- **协议前置门禁：** 全部 6 项 `encode_set_param` 命令码、目标地址（`RX`/`TX`/`AllTx`）、位掩码与状态回读偏移须以开源协议考证 + Helios 实机固件 `10.00.03.02` 实测回执为准；任何未获实机回执确认的控制项在 UI 显式降级为只读或禁用，禁止发送未验证盲包。
- **精确触达点：**
  - Engine：`crates/koe-engine/src/dji/duml.rs`（6 项控制帧编码、状态帧参数解析、脱敏边界保持）
  - Runtime：`crates/koe-runtime/src/device/dji.rs`（指令队列、ACK/回读同步与超时回滚）、`crates/koe-runtime/src/command.rs`、`crates/koe-runtime/src/dispatch.rs`
  - Native Host：`platforms/macos/Sources/Koe/DjiHardwareHost.swift`、`platforms/apple-shared/Sources/KoeAppleCore/DjiUsbBulkBridge.swift`（复核 Bulk OUT `0x04` 写入路径）、`DjiSnapshot.swift`、`HostCommand.swift`
  - macOS UI：`platforms/apple-shared/Sources/KoeMacUI/DjiDevicePopoverView.swift` & `CaptureView.swift`（新增「硬件设置」抽屉）
  - 跨端契约同步：`platforms/android/gradle-app/app/src/main/java/com/semanticcraft/koe/core/DjiSnapshotModels.kt`、`HostCommandModels.kt`
- **自动化测试（先红后绿）：**
  - `crates/koe-engine` 单元测试：6 项指令帧编码 + CRC-8/CRC-16 校验 + 状态回读解析与未响应回滚；`FlightRecorder` 脱敏回归。
  - `crates/koe-runtime` 状态机测试：离线/在仓时下发控制的错误边界与成功回读后的快照更新。
- **独立 `ready-for-human` 真机验收：** 在 Helios 实机逐项触发 6 项控制并核对硬件 LED、32-bit Float 输出文件头、降噪/自动内录/声道模式及远程启停内录的真实状态回读。

### Wave 4：2TX 自适应单人接力、离线互相关对齐与双人物理分轨

- **目标 PR：** `feat/dji-first-wave4`
- **精确触达点：**
  - Engine：`crates/koe-engine/src/wav.rs`（立体声 L/R 分离与对齐重采样原语）、`crates/koe-engine/src/dji/import.rs`（TX1/TX2 时间窗重叠配对、互相关偏移估算、单人接力 vs 双人合轨规划）、`crates/koe-engine/src/product/record.rs`（多轨道与说话人映射「我」/「对方」及重命名持久化）
  - Runtime：`crates/koe-runtime/src/device/dji_case/case_import.rs`（双 TX 跨卷配对与合轨导入）、`crates/koe-runtime/src/capture/microphone.rs` & `crates/koe-runtime/src/capture/flow.rs`（桌面 RX 立体声 L/R 实时分轨）、`crates/koe-runtime/src/projection/`（双人说话人标签投影）
  - macOS / Apple UI：`platforms/apple-shared/Sources/KoeMacUI/CaptureView.swift`（默认主麦 TX1 设定）、`TranscriptDetailView.swift` & `LiveMinutesView.swift`（硬件分轨说话人展示与重命名）
- **自动化测试（先红后绿）：**
  - 合成双轨 WAV 测试：构造已知毫秒偏移的 TX1/TX2 重叠样本，验证互相关对齐误差在阈值内、自动合轨并正确归属「我」/「对方」；构造非重叠 TX1/TX2 样本验证单人接力不误合并；构造桌面立体声 L/R PCM 验证实时分轨。
- **独立 `ready-for-human` 真机验收：** 双人佩戴 TX1/TX2 实测桌面 RX 立体声实时对话与离桌双 TX 独立内录回仓合并，核对时间轴同步、串音鲁棒性与说话人标签准确度。

## 风险与兜底

- **无硬件时间码漂移：** 离线双 TX 长时间录制若存在轻微晶振时钟漂移，Wave 4 互相关对齐先保证会话起止与分段级对齐，长时漂移校准通过分段窗口相关性检测并在超阈值时回退为保留独立分轨、不强行破坏音频同步。
- **固件协议差异：** Wave 3 中任何在固件 `10.00.03.02` 未获实机 ACK 的控制项不阻断其他已验证项合入，按特性位单独门控并登记独立真机验证工单。
- **真机验收与代码合并解耦：** 严格遵循 `AGENTS.md`，所有依赖实体 DJI Mic Mini 2S、双 TX 或签名安装包的验证项拆分独立 `ready-for-human` 工单，自动化门禁（`./scripts/verify-local.sh --quick` / `./scripts/check`）与同行复审通过后即允许 squash 合并。
