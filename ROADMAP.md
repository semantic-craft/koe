# Koe 路线图

macOS、iOS 与 Android 原生宿主已交付，共用 Rust 领域、服务与运行时。围绕 **Soundcore Work（D3200）录音豆主力硬件**（DJI Mic Mini 2S 兼容支持）与 System 1 极简体验组织，macOS 采用 4+1 侧栏（`今天`、`记录`、`行动与记忆`、`问 AI` + `设置`）与 Soundcore-First 状态栏菜单，移动端用原生标签页及宽窄屏布局。业务定义见 [三模式工作区](docs/mode-workspaces.md) 与 [ADR 0007](docs/adr/0007-soundcore-first-and-agent-workflow.md)（替代早期 [ADR 0006](docs/adr/0006-dji-first-product-architecture.md) 硬件顺位），实现与验收证据见 [进度页](progress/)。

## 当前产品范围

| 部分 | 范围 |
| --- | --- |
| 输入 | **Soundcore Work（D3200）录音豆为主力硬件**：三端 BLE GATT 零配对直连、166 字节精准断点续传、双击书签与 `CustodyReceipt` 落盘删档保护，离线普通录音按次归篇，全天听记按事件归组，并在 Rust/CLI 层提供 Wi-Fi SoftAP 快传（`koe device wifi-sync`）与 `03.56+` 固件 `0B/8B` 绑定认证（GUI 保持 BLE-first）。**DJI Mic Mini 2S 为兼容扩展**：支持桌面 RX 48 kHz 收音（不碰 Responsay IF0 HID）、macOS/Android/iOS 三端充电仓 USB-C 只读导盘（`stagedReadOnly` 零清卡门禁）、2TX NCC 对齐合轨与详情页 TX1/TX2/备份轨切换回听。另支持 Mac 麦克风 + 系统音频双路、三端麦克风（iOS 中断自动续录与 HFP 规避、Android `PARTIAL_WAKE_LOCK` + BLE `ScanFilter` + 媒体回放避让）、手动文字与 WAV/TXT/Markdown/`.koepack` 导入 |
| 硬件与音频 | 统一收拢至「设置 → 硬件与音频」，优先展示 Soundcore Work 录音豆连接/控制/释放手机与音频保留配额，兼容展示 DJI 自动化导入与精简双向 DUML 控制（零格式化入口）以及本机音频路径 |
| 转写与模型 | 收拢至「设置 → 转写与模型」，阿里云 DashScope（千问）、DeepSeek 与火山引擎豆包三槽凭据分别由平台安全存储保管并严格隔离端点。云端 ASR 默认 `qwen-audio-3.1-asr-flash-streaming`（热词直注 ASR 阶段并支持云端/本地静音压缩），另有千问文件转写（离线批转写 3 槽并发且绕过静音压缩）、火山引擎豆包语音识别 2.0（含 `doubao-hybrid` 豆包转写 + DeepSeek 分析一键预设与 `2 GiB` 长 WAV 有界分窗续接）、DeepSeek ASR、Apple 本机识别及 macOS Metal 加速离线模型（失败自动回退 CPU），纯静音进入中性 `AnalysisState::NoSpeech` 终态。文字整理与问答默认 `deepseek-flash`，可选 `deepseek-v4-pro` 或自定义 OpenAI 兼容服务 |
| 处理 | Rust 管理音频与记录归属；共享 SpeechSession 接 Apple、下载模型与云端识别（含 Mac 系统音频「对方」+ 麦克风「我」双路实时与录后批转写、6 dB 双轨串音抑制、静音压缩时间轴回映与长音频有界背压）；全天听记采用平稳滑窗最小噪底自适应 VAD 静音切段（120 秒软窗 + 2 秒静音谷 + 300 秒硬上限），提供三端合并事件子切片直达与校验 `[record_id + S#]` 引用的二阶段当日 AI 回顾（受 `RequestKey` 防重扣费保护） |
| 首页与导航 | macOS 默认「今天」活首页（顶部捕获条支持一键开始双路会议与记闪记、优先展示录音豆状态、下方直显今日时间轴与待确认行动，支持事后一键「转为会议纪要」）；侧栏精简为 4+1，状态栏提供录音豆/采集实时态、一键开双路会议、记闪记与录音中「标记重点」（`slice_marks`）；记录页支持全文与结构化筛选（说话人/模式/日期区间）并保留工作区入口与深链 |
| 随心闪记 | Mac、iOS、Android 先保存录音，获准后自动转写和整理。列表保留记录名，另显本次主题、概览或有标识的原话。短记可从要点直接查原话 |
| 普通长录 | 一次录音一篇，跨日、分片仍有同一入口。三端按主题读整理稿，按时间查原文，次要话题也能搜到。从引文或每次手动标记可静音定位到原片，再返回整篇。修订后撤下过期结论，保留已确认事项 |
| 记录详情 | 阅读大纲、有据章节导航、三端重点跳播与过期重算提示、原文分段编辑与说话人改名合并、分轨回听、重命名、归档防误删与移到回收站、Markdown 导出 |
| [录音处理与备份](docs/recording-workflows.md) | 三端共用待处理队列、继续回听、分类定位、原文顺序章节、整理稿编辑和重做复核。录音豆支持历史清单与独立自动取回，DeepSeek HTTP 转写支持手动续传。整库备份可手动或按期创建，校验后确认恢复 |
| 回收站 | 30 天保留期软删除、底部可撤销提示、恢复、单条彻底清除与清空回收站；先提交元数据再清理本机音频 |
| 待办与记忆 | 候选审核、编辑、忽略、恢复与待办完成；保留真实来源 |
| 实时纪要 | 独立页面展示本次采集原文与已有 AI 纪要，全天按已完成分段更新，普通会议停录后整理；停止后保持范围，历史转写不会抢占。三端记录详情逐句标注摘要出处或待核，会议行动核对承诺、期限与后文变更。Mac 详情支持按观点复制引文、录音标识和修订信息 |
| 问答 | 独立主导航，指定记录或全库检索；有配置时调用模型；无配置时明确展示原文检索 |
| 本地 AI 接口 | macOS 运行中经属主私有 `koe.sock` 提供本地 RPC，统一签名 `koe` CLI（随 `Koe.app` 打包）与 MCP stdio 支持默认回退单写或 `--bridge-only` 零抢锁模式；MCP stdio 提供 28 项深度领域工具（含检索、`get_record` 分段分页与安全结构化元数据、审核、修订、`manage_vocabulary` 纪要热词、设备控制及两步 `confirm_token` 永久销毁门控），并支持跨端 iCloud Drive `KoeInbox` 纯文字同步；macOS 断链/唤醒自动重连已落地（真机验收归口 [#915](https://github.com/semantic-craft/koe/issues/915)）；无人值守采集与外部代理边界见 [ADR 0004](docs/adr/0004-autonomous-ingest-and-agent-boundary.md) |
| 诊断 | 三端分享或保存脱敏飞行记录，CLI 使用 `koe doctor --bundle` 导出并用 `--replay` 在隔离工作区确定性回放 |
| 版本与更新 | 侧栏顶部版本胶囊、状态栏/Dock 菜单、关于面板与 CLI（`version` / `doctor`）同源展示版本号与构建号；点击侧栏版本胶囊、应用菜单或状态栏/Dock 菜单支持按需手动连接 GitHub Releases 检查正式版更新、展示发行说明与架构匹配安装包下载入口，后台不自动联网 |

当前范围不等于所有设备场景已经验收。实现进度和验收证据以 [progress/](progress/) 及对应工单为准，不用测试数量或一次演示替代真实使用结果。

## 优先验收与完善

1. **实际录音的完整生命周期。** N3A 已实现 Mac 单路麦克风、有界采集、停止末块与持久收尾，权限和真实输入切换、回放及退出重开待 [#616](https://github.com/semantic-craft/koe/issues/616)。分路回放已接 Rust 共同时间计划，本地 PCM 与异步回归已验证；签名版听感随日常使用检验。原生麦克风已接真实首样本时间与暂停恢复，授权后才确认时钟；可选的系统音频双路已接入公开 API 检测信号授权判据，单路失败保留另一路，签名版真实授权组合、输出切换与听感尚未验收；崩溃找回后续处理。 用 D3200 核对连接、开始/结束、离线取回、重复取回、断开后恢复和长时间录制；每次结果必须属于正确的记录。持续音频与实时转写应在录音结束前可见，结束后再完成纪要与候选项。
2. **真实云端与失败处理。** N1 已实现服务配置与安全凭据持久化、失败区分和清除墓碑；签名版覆盖升级已多次实机确认 Keychain 静默继承，此后随日常使用检验（[#603](https://github.com/semantic-craft/koe/issues/603) 已关闭），崩溃孤儿安全项回收已由 [#604](https://github.com/semantic-craft/koe/issues/604) 实现。 覆盖无配置、服务拒绝、断网、超时、队列满和退出重启。验证已发出但结果未知的付费请求不会自动重发，返回结果在保存失败时不会被误报完成。
3. **会议音频隐私与本机识别。** N4A 已实现持久的会议音频上传策略，默认只留本机。切换会取消音频任务，文字纪要和问答仍可使用云服务。录音豆本机实时识别接入 Apple SpeechAnalyzer，字幕显示在所有页面顶部；下载模型接通文件本机补转写，音频上传许可与引擎选择分离。本轮签名版与真实设备验收见 [#655](https://github.com/semantic-craft/koe/issues/655)。
4. **本机数据与恢复。** 保持已保存的 Rust 工作区和记录可读。旧 Flutter 目录导入已移除。全天分段的音频、原文、恢复与来源身份按 [#661](https://github.com/semantic-craft/koe/issues/661) 验收。
5. **原生界面连续使用。** N2 已接通 Rust 活动/退出状态与原生系统适配，结果保存失败会阻止成功退出；签名版断言、锁屏和录音中退出重开待 [#612](https://github.com/semantic-craft/koe/issues/612) 验收。 从今天进入记录，确认待办与记忆，跨记录提问、打开来源并返回；覆盖键盘输入、窗口关闭后恢复、播放、文件选择与导出。
6. **一天一页采集体验。** 三模式复用真实 Rust 会话与命令，全天二阶段有据当日 AI 回顾与合并事件子切片直达胶囊已落地；隔离窗口验证与真机录音验收分别记录，后者归口 [#915](https://github.com/semantic-craft/koe/issues/915) 并由 `scripts/koe-accept.py` 核验。周报与只留文字删音频模式留待后续评估。
7. **长期资料库。** 已在单一 Rust 工作区契约内落地 SQLite WAL 窄事务、校验型 Ogg/Opus 归档、消除 512 条历史截断的两阶段 FTS5 检索、结构化过滤（说话人/模式/日期区间）与空闲 `FTS5('optimize')` 维护；后续继续按超大规模真实记录库评估向量语义检索与冷热分层，保持领域接口和单一状态所有者。
8. **移动端真机。** iOS 模拟器和 Android 模拟器已覆盖原生流程。签装升级、后台及锁屏续录与回放、实体录音豆、麦克风、文件选择器和安全存储分别按 [#775](https://github.com/semantic-craft/koe/issues/775) 与 [#777](https://github.com/semantic-craft/koe/issues/777) 验收。

三端签名安装、真实录音与回听分别跟踪[短记 #966](https://github.com/semantic-craft/koe/issues/966)和[长录 #968](https://github.com/semantic-craft/koe/issues/968)，实体录音豆见 [#915](https://github.com/semantic-craft/koe/issues/915)。真实模型另做同源盲评。无硬件或无账号时，不把本地协议测试和服务替身结果写成真机通过。

## 后续产品

- **DJI Mic Mini 2S 移动端延伸。** Mac 桌面实时收音、充电仓 0 点击导入、2TX 精对齐合轨、6 项双向 DUML 控制、System 1 减法重构以及 Android（[#940](https://github.com/semantic-craft/koe/pull/940)）与 iOS（[#944](https://github.com/semantic-craft/koe/pull/944)）充电仓 USB-C 只读导盘与分轨回听均已合入 `main`（实机收口归口 [#915](https://github.com/semantic-craft/koe/issues/915)）；后续按需补齐移动端 BLE 轻量遥测（`0xFFF4`/`0xFFF5`）。

- **iOS ActivityKit 扩展。** 已有锁屏媒控，灵动岛与实时活动另行评估。
- **跨设备资料同步。** 先确定身份、冲突、原始音频归档和撤销规则，再接跨端增量同步。当前可通过备份文件整库迁移，恢复时不合并两端记录。
- **新的采集与模型入口。** 屏幕与翻译分别定义使用场景与验收条件，不在现有界面以未接通的开关占位（基于静音的全天自适应 VAD 切段已落地）。
- **外部服务扩展。** Google 同步、云端备份及 ACP 等在明确授权、状态持久化与失败恢复后再接入；外部代理分流、工单派发与词库同步遵循 [ADR 0004](docs/adr/0004-autonomous-ingest-and-agent-boundary.md) 的外置薄调度边界，不在 Koe 内核及界面添加未接通的第三方工单开关。
