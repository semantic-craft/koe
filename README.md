<p align="center">
  <img src="assets/artwork/koe-dayring-icon.png" width="132" alt="Koe">
</p>

<h1 align="center">Koe</h1>

<p align="center">
  <strong>把安克 soundcore Work（D3200）录音豆与日常会议，完整带回本机磁盘。</strong><br>
  <sub>Bring your Anker soundcore Work (D3200) collar recorder and daily meetings home to local disk.</sub>
</p>

<p align="center">
  <a href="docs/releases/v2.10.0.md"><img alt="v2.10.0" src="https://img.shields.io/badge/release-v2.10.0-1f6f54?style=flat-square"></a>
  <img alt="Rust 2021" src="https://img.shields.io/badge/Rust-2021-000000?style=flat-square&logo=rust&logoColor=white">
  <img alt="SwiftUI Native" src="https://img.shields.io/badge/SwiftUI-Native-F05138?style=flat-square&logo=swift&logoColor=white">
  <img alt="macOS 14+" src="https://img.shields.io/badge/macOS-14%2B-000000?style=flat-square&logo=apple&logoColor=white">
  <a href="https://github.com/semantic-craft/koe/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/semantic-craft/koe/ci.yml?branch=main&style=flat-square&label=CI"></a>
  <a href="assets/licenses/soundcore.txt"><img alt="Upstream license: MIT" src="https://img.shields.io/badge/Upstream_license-MIT-blue?style=flat-square"></a>
</p>

<p align="center"><strong>简体中文</strong> · <a href="README.en.md">English</a></p>

安克 **soundcore Work（D3200）** 是一枚硬币大小、自带硬件加密与实体双击手势的领口录音豆，但原厂流程把录音锁在飞书或厂商云端账号里。**Koe 把 D3200 和你每天的会议直接带回本机磁盘。**

Koe 的纯 Rust 内核负责蓝牙协议、音频托管、来源引用与单写者存储。macOS 使用 SwiftUI `KoeMacUI`，iOS 使用 SwiftUI `KoeiOSApp`，Android 使用 Compose/JNI，CLI 与 MCP 共用同一 Rust 运行时契约。离线仍可用 BLE 加密同步、修订原文和 BM25 检索。macOS 可下载本机识别模型，macOS 26+ 和 iOS 26+ 支持 Apple `SpeechAnalyzer`。

云端语音识别默认使用阿里云 DashScope（千问）`qwen-audio-3.1-asr-flash-streaming`，文字整理与问答默认使用 DeepSeek `deepseek-flash`。会议音频默认只留本机，上传许可与引擎选择独立。

<div align="center">
<table>
  <tr>
    <td align="center" width="25%" valign="top">
      <img src="assets/product/guide_connect_device.webp" width="120" alt="BLE GATT 直连"><br>
      <sub><strong>1. BLE 直连免配对</strong><br>直连 GATT <code>020cf5da-...</code>，不占系统经典蓝牙，耳机保持立体声 A2DP，免飞书与安克登录。</sub>
    </td>
    <td align="center" width="25%" valign="top">
      <img src="assets/product/guide_wear.webp" width="120" alt="领口佩戴与一键切源"><br>
      <sub><strong>2. 全天佩戴与一键切源</strong><br>支持领口连续听记或单击闪记，今天页音源条支持一键切换为已连闲置录音豆。</sub>
    </td>
    <td align="center" width="25%" valign="top">
      <img src="assets/product/guide_mark.webp" width="120" alt="正面双击书签"><br>
      <sub><strong>3. 正面双击书签</strong><br>录音中以 <code>20 ms</code> 帧精度记录 D3200 实体双击书签（<code>SliceMark</code>），支持按书签跳转回放与导出。</sub>
    </td>
    <td align="center" width="25%" valign="top">
      <img src="assets/product/guide_sync.webp" width="120" alt="落盘校验与删档保护"><br>
      <sub><strong>4. 校验落盘才删豆内文件</strong><br>本机完成 <code>fsync</code> 并签发 SHA-256 <code>CustodyReceipt</code> 后，内核才放行 <code>0x1A/0x10</code> 删档指令。</sub>
    </td>
  </tr>
</table>
</div>

## 一天一页，三种日常工作区

macOS 打开即见「今天」。可以直接开始带系统音频的双路会议或记闪记，按时间回看今天的记录，并确认待办。侧栏还有「记录」「行动与记忆」「问 AI」和「设置」。手动导入与回收站在记录页，⌘O 可从任何页面导入。硬件设置优先展示 **soundcore Work（D3200）** 录音豆，**DJI Mic Mini 2S** 作为兼容设备按需展开。

| 工作区 | 适用场景 | 实际工作流 |
| --- | --- | --- |
| **随心闪记**（默认） | 灵感、临时交代、书单备忘 | 按下录音豆或快捷键默认落入闪记收件箱，保留原始时间戳并支持归入项目；AI 提炼与转写原文并排展示，绝不改写你说过的原话。 |
| **全天听记** | 领口全天连续佩戴 | 采用自适应 VAD 静音切段（120 秒软窗 / 2 秒静音谷 / 300 秒硬上限），前一段后台整理时当前段继续录音不断流；按墙钟合并同批事件并附**子切片直达胶囊**，在单调时间线上如实标出暂停与未录音空档，并提供校验 `[record_id + S#]` 引用且受 `RequestKey` 防重扣费保护的**二阶段当日 AI 回顾**。 |
| **实时纪要** | 线上或线下会议、访谈 | 通过 CoreAudio `CATapDescription` 同步录制 **Mac 系统声音与麦克风双路音轨**，戴耳机开会也能录齐双方声音；实时与录后批转写均完整识别「我」/「对方」双轨并以 6 dB 能量优势抑制串音后合入统一时间轴；热词直注 ASR，支持静音压缩省费与 macOS Metal 离线加速（异常自动回退 CPU）；满 3 句或 20 秒出首版议题，后续按 45 秒防抖滚动刷新，停录封口后单次提取待确认行动项。 |

三种采集模式共用同一份本地资料库，并受三条硬规则约束：

- **每一条摘要与待办都能点回原话。** 纪要、待办、个人记忆、当日 AI 回顾与问答结果统一绑定 `record_id + segment_id` 复合引用，点击即可跳回对应句段并拖动回放。人工修订转写时自动锁存 `original_text` 供一键恢复原文，同时将旧纪要标为待重算；Rust 引擎层的 `validate_minutes_grounding` 会直接打回缺引用、越界引用或捏造数字与词表纠错的生成结果。
- **无大模型也能毫秒级检索长期语料。** 内置 SQLite FTS5 + 中文双字切分与英文 BM25 检索，全库时间分桶覆盖消除 512 条宽泛命中历史盲区，支持按说话人、模式与日期区间结构化筛选，并在空闲清理周期按阈值与 6 小时冷却自动执行 `FTS5('optimize')`。未配置文字模型时，「问 Koe」离线直接返回带 `[S1]`、`[S2]` 编号的原话摘录；语料中缺乏依据的问题在本地直接短路拒答，不消耗 Token 也不编造结论。
- **可逆的 30 天回收站、归档锁与开放进出。** 支持导入 WAV、UTF-8 TXT、Markdown 与含可用文字的无音频 `.koepack`，并支持自定义字段导出标准 Markdown。归档记录锁定防改防删；软删除进入 30 天回收站并提供 8 秒即时撤销条；彻底清除采用两阶段提交，必须在元数据事务落盘后才删除磁盘上的 `.wav` 与 `.opus` 文件。

## 把硬件协议与原生性能做到位

Koe 在纯 Rust 与原生 macOS 适配层处理蓝牙分片、高频采样与系统权限边界，避免跨层胶水拖慢桌面日常运行：

- **纯 Rust D3200 密码学与 `166 * N` 分片精准续传。** `koe-engine` 在零 `unsafe` 环境下完成临时 NIST P-256 ECDH 密钥协商（`0x2E/0x01`）、RFC 5869 HKDF-SHA256 会话派生、`soundcored3200` 文件密钥校验与基于预计算 T-table 的零分配 AES-256-CTR 流式解密。离线拉取严格对齐 166 字节分片（4 字节序号、1 字节标志、160 字节 `20 ms` Opus 帧与 1 字节分隔），断线重连按 `已收分片数 * 166` 精准续传并配 5 秒无响应看门狗。源码静态编译的 `libopus 1.5.2` 同步解出 `16 kHz` 单声道 PCM16 供识别与 `48 kHz` 音轨供回放。
- **分域 `@Observable` 切片与 `1,314x` 离屏布局门控（`v2.1.0`）。** 二进制采样接口 `koe_host_session_ingest_pcm` 直接传递 `const int16_t *` 指针并按 `250 ms` 批次合并投影，将双路 `48 kHz` 采集 20 拍的全量快照广播从 `323` 次压至 `23` 次，采集 CPU 中位数降低 `81.15%`（`696.66 ms` 降至 `131.30 ms`）。Swift 侧将 `HostSessionStore` 拆分为按更新频率隔离的 `Equatable` 领域切片，配合 `scripts/test_architecture_contracts.py`、`scripts/test_minimal_contracts.py` 与 `swiftlint lint --strict` 持续守护跨端边界，用 50 ms 防抖的 CoreAudio HAL 属性监听替代主线程每秒轮询，并在主窗口关闭或最小化时冻结离屏 `NSHostingView.layout()`，使关窗后台播放 40 拍耗时从 `307.60 ms` 降至 `0.23 ms`（提速 `1,314.5x`，离屏重排从 `40` 次降至 `0` 次）。
- **无感 `-100 dBFS` Barker-13 系统音频权限探针。** macOS 未提供 CoreAudio 系统音频 tap 的公开授权回调，`AudioDeviceStart` 被拒时仅静默返回全零缓冲。Koe 在授权探测期向默认输出端注入人耳不可闻的 `-100 dBFS` Barker-13 序列并配合系统权限弹窗检测，仅在弹窗关闭且仍无非零回环时判定被拒；双路采集中任一路失败都会保留另一路已录音频。
- **抗崩溃 `.capture` 落盘、`RequestKey` 防重扣费与两阶段 Keychain。** 麦克风录音直接写入 `<id>.capture`，每收到音频块即回写偏移量 0 处的 44 字节 WAV 头并执行 `sync_data()`，意外退出后重启自动校验并发布为正式 `.wav`。云端请求发送前先持久化 `RequestKey(record_id, attempt, input_revision)`，中断重启后统一标为 `Interrupted` 等待手动重试，绝不后台静默重发扣费。`meeting_audio_policy` 默认锁定 `LocalOnly`；签名版写入 macOS Keychain 前先在磁盘登记两阶段 `pending_credentials` 引用，启动时按精确 UUID 回收提交前崩溃孤儿项，且绝不读取 `.env` 或 `.envrc`。

> **硬件通道说明。** D3200 的日常桌面与移动端连接默认通过 BLE GATT 完成（免切网、不中断主 Wi-Fi）。[PROTOCOL.md](PROTOCOL.md) 逆向记录的 **Wi-Fi SoftAP 快传**（`koe device wifi-sync`）与 **`03.56+` 固件 `0B/8B` 绑定认证**已在 Rust 内核与 CLI 层实现并受离线/回路单测覆盖，GUI 仍保持 BLE-first 交互；经典蓝牙 SPP、固件 OTA 与生产态 RTC 校时未接入 GUI，固件升级仍由厂商应用负责。

## CLI 与 MCP

macOS 的 `Koe.app` 运行时在容器目录内开放属主私有的 Unix Socket（`.koe` 目录权限 `0700`，`koe.sock` 权限 `0600`，经 `getpeereid` 校验同用户 UID）。执行 `./scripts/install-macos.sh` 安装 `/Applications/Koe.app` 时，会同步以 Developer ID 签装 `Contents/MacOS/koe-cli` 并创建 `~/.local/bin/koe` 软链。CLI 与外部 AI Agent 在应用打开时直连同一活体 `KoeRuntime` 并实时刷新界面，应用关闭后默认回退文件锁直开工作区，传入 `--bridge-only` 时绝不抢锁：

```bash
koe tool list --json
koe view overview --bridge-only
koe search "产品决定" --mode meeting --bridge-only
koe ui navigate records --bridge-only
koe mcp-stdio --bridge-only
koe doctor --bundle diagnostics.json
koe doctor --replay diagnostics.json
```

- **28 项深度领域 MCP 工具与统一 CLI。** 覆盖全文结构化检索、11 个工作区切面只读视图、记录列表/分页详情/批量管理、带来源问答、待办与记忆审核、新建笔记与转写修订、麦克风/系统音采集、音频回放与分轨切换、全天 AI 日报、导入与 Markdown 导出、非密钥配置、热词表同步、D3200 与 DJI 控制、界面导航与窗口显隐，详见 [Agent 接口与自动化指南](docs/agent-api.md)。永久销毁操作受两步短效 `confirm_token` 门控，且严禁经 CLI/MCP 读写任何 API Key 或 Keychain 凭据。
- **macOS 语义无障碍驱动。** 原生 `KoeMacUI` 通过集中式 `KoeAccessibilityID` 注册表暴露稳定 `AXIdentifier` 与状态值，配合 `scripts/mac-ax` 支持 `--json`、`--id`、`type --submit`、`wait` 与窗口截图。
- **脱敏诊断回放。** 三端可导出 Rust 飞行记录；`koe doctor --bundle [路径]` 生成同格式 JSON，省略路径时写标准输出。用 `koe doctor --replay <文件>` 在临时工作区确定性回放，核对状态转换与处理结果。数据边界见 [安全策略](SECURITY.md#诊断包与资料包)。

## 构建与安装

> **升级到 2.10.0 前请留意**
>
> 迁移完成后，本地资料库从 v1 升至 v2。只支持 v1 的旧版会拒绝打开升级后的库，回退需使用兼容 v2 的版本。

macOS 宿主构建需 macOS 14+（系统音频双路采集需 macOS 14.2+，Apple 本机识别需 macOS 26+）、Xcode Command Line Tools（Swift 5.10+）、Rust 1.85+ 与 CMake。`libopus 1.5.2` 从仓库锁定的源码静态编译，无需预先安装外部音频库。

```bash
# 编译 C ABI 静态库与原生 macOS 宿主
cargo build --package koe-host-api
swift build --package-path platforms/macos

# 打包并以 Developer ID 签名安装至 /Applications/Koe.app，自动执行 --verify-self 与 --smoke-test
./scripts/install-macos.sh

# 本地开发门禁：快速增量校验与全量测试套件
./scripts/verify-local.sh --quick
./scripts/check
```

iOS（iOS 17+，支持来电/Siri 音频中断自动续录并默认避开蓝牙 HFP 降质通道）使用 [XcodeGen 规格](platforms/ios/project.yml) 和 [原生库构建脚本](platforms/ios/build-native.sh)。Android（API 29+，支持 `PARTIAL_WAKE_LOCK`、硬件 `ScanFilter` 节能 BLE 扫描与媒体回放避让）使用 [Gradle 工程](platforms/android/gradle-app/) 和 [JNI 构建脚本](platforms/android/build-native.sh)。本地与 CI 门禁由 `./scripts/verify-local.sh --quick`、`./scripts/check`、`python3 scripts/koe-accept.py`、`swiftlint lint --strict`、`deslop-please` 及 Ruff/ShellCheck 共同守护。

## 四层架构与文档

Koe 严格按四层单向依赖组织代码。C ABI `KOE_HOST_API_VERSION = 2` 导出 19 个符号，以 `catch_unwind` 隔离 Rust panic。跨端命令、快照 DTO、JNI 绑定与架构耦合边界由 `scripts/test_architecture_contracts.py`、`scripts/test_minimal_contracts.py`、`deslop-please` 与 `swiftlint lint --strict` 自动门禁校验。

| 层级 | 目录 | 职责边界 |
| --- | --- | --- |
| 第一层 Engine | [koe-engine](crates/koe-engine/)、[koe-opus](crates/koe-opus/) | 无 I/O 协议与领域状态机：D3200 加解密与分片对齐、采集排序、纪要证据门禁、待办/记忆审核、BM25 与静态 `libopus` 封装 |
| 第二层 Client | [koe-client-base](crates/koe-client-base/)、[koe-client-providers](crates/koe-client-providers/)、[koe-client-services](crates/koe-client-services/) | 防符号链接原子写与文件锁、真实 HTTPS/WebSocket 流式请求与本机离线模型线程、单写者 `ProductStore` 与音频资产保管 |
| 第三层 Runtime & Host API | [koe-runtime](crates/koe-runtime/)、[koe-host-api](crates/koe-host-api/) | 会话编排、`RequestKey` 持久化事务、二进制采样快路径、不可变 `generation` 快照与 `.koe/koe.sock` 本地 RPC |
| 第四层 Native Hosts & CLI | [apple-shared](platforms/apple-shared/)、[macOS](platforms/macos/)、[iOS](platforms/ios/)、[Android](platforms/android/)、[koe-cli](crates/koe-cli/) | Apple 共用无界面的 `KoeAppleCore`，macOS 使用 `KoeMacUI`，iOS 使用 `KoeiOSApp`，Android 使用 Compose/JNI。宿主适配系统 I/O，CLI/MCP 使用同一工作区契约 |

延伸阅读：[架构与状态所有权](docs/ARCHITECTURE.md) · [Agent 接口与自动化指南](docs/agent-api.md) · [D3200 协议逆向笔记](PROTOCOL.md) · [三模式工作区定义](docs/mode-workspaces.md) · [v2.10.0 发行说明](docs/releases/v2.10.0.md) · [路线图](ROADMAP.md) · [贡献指南](CONTRIBUTING.md) · [安全策略](SECURITY.md) · [第三方组件与署名](THIRD_PARTY_NOTICES.md)。

## 开源致谢

Koe 在独立实现的 Rust 与原生宿主 代码底座上吸收了多个开源项目的架构与工程思路，并在仓库中完整保留上游署名与许可记录：

| 项目 | 启发来源 | Koe 中的落地实现 |
| --- | --- | --- |
| **[msime](https://github.com/metasequoiaime/msime)** | 纯 Rust 内核配全原生 Apple 宿主的四层分离 | 以 C ABI v2、不可变 `generation` 快照与属主私有 `koe.sock` 让桌面端、CLI 与 MCP 共用同一运行时 |
| **[tacshi/Soundcore](https://github.com/tacshi/Soundcore)** | 安克 D3200 BLE 协议逆向文档与 Dart 实现 | 移植为零 `unsafe` 纯 Rust 状态机，按实测 166 字节记录对齐 `166 * N` 断点续传并解析双击与遥测标志 |
| **[BasedHardware/omi](https://github.com/BasedHardware/omi)** | 穿戴设备断线 WAL 托管与审核确认卡 | 将 `CustodyReceipt` 设为 `0x1A/0x10` 硬件删档硬前置锁，把三态审核接入单写者存储与 28 项 MCP 工具 |
| **[screenpipe](https://github.com/screenpipe/screenpipe)** | 时间轴上下文聚合与全局实时字幕条 | 由 Rust `SpeechSession` 快照直接驱动 `LiveCaptionBar`，统一录音豆与 Mac 麦克风实时字幕 |
| **[TaoSheng（涛声）](https://github.com/0xCoach/TaoSheng)** | 全天分段记忆、多模式工作区、引用重标与乐观锁 | 落地三模式工作区、5 分钟无阻塞分段、`RequestKey` 防过期覆盖与 `relabel_citations` 引用重排 |
| **[Shiyin（拾音）](https://github.com/juinwei7/Shiyin)** | CoreAudio 麦克风与系统音频采集及结构化纪要 | 结合 `-100 dBFS` Barker-13 探针与系统弹窗检测判定授权，由 Rust 统一对齐双路稀疏时间轴与暂停代次 |
| **[Meetily](https://github.com/Zackriya-Solutions/meetily) & [Ownscribe](https://github.com/paberr/ownscribe)** | 议题/决策/行动项结构化约束与反编造规则 | 在引擎层执行确定性 `validate_minutes_grounding` 校验，拦截缺引用、越界分段号与无依据的数字或词表修订 |
| **[transcribe.cpp](https://github.com/anomalyco/transcribe.cpp) & [Hex](https://github.com/anomalyco/hex)** | 静态嵌入式 CPU 离线识别与锁定模型清单 | 进程内运行 SenseVoice Small（约 253 MB）与 Qwen3 ASR 0.6B（约 850 MB），流式校验 SHA-256 后原子落盘 |
| **[vecta](https://github.com/nitishagar/vecta) & Cicada** | 符号链接越界防护与实时滚动纪要节奏 | 读写前执行 `reject_symlink_path` 校验，落地 3 句/20 秒首发与 45 秒防抖纪要调度 |

## 发布与验收现状

| 状态 | 覆盖范围 |
| --- | --- |
| **[v2.10.0（构建 26）](docs/releases/v2.10.0.md)** | 三端波形进度条与 Rust 权威四档倍速/锁屏同步（含 Android `MediaStyle` 通知）、全端日常高频交互齐平（标重点、说话人一键合并、带引文摘录、macOS 快捷键与问 AI 任选记录）、术语纠错与热词自进化闭环、跨记录待办查重/改期提示、多日演进打包器、六套件离线评测门禁及长会议摘要逐句核实回听与录音豆连接引导升级。Mac 与 Android 通过 GitHub Releases 分发，iOS 通过 TestFlight 分发。 |
| **主线实现与自动化证据** | 三端原生工作区、CLI/MCP 和脱敏诊断。iOS 模拟器、Android 模拟器与自动化检查的实跑范围见[进度页](progress/)。 |
| **真实使用待验证** | 真实录音、回听与模型整理质量按[随心闪记 #966](https://github.com/semantic-craft/koe/issues/966)和[长录音 #968](https://github.com/semantic-craft/koe/issues/968)分别验证。实体录音豆的连接与取回见 [#915](https://github.com/semantic-craft/koe/issues/915)。 |

## 许可证

D3200 协议逆向文档与 Rust 移植实现源自 [tacshi/Soundcore](https://github.com/tacshi/Soundcore)（MIT License，Copyright (c) 2026 Rocky Shi），完整许可正文见 [soundcore.txt](assets/licenses/soundcore.txt)；其余参考项目、模型与依赖许可说明见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。

仓库根许可证（[Semantic Craft No-Claude License 1.0（禁止 Claude / Anthropic）](LICENSE)）不替代第三方组件的独立许可证；签名版安装包会在 `Koe.app/Contents/Resources/Licenses/` 目录随包附带完整署名与许可正文。
