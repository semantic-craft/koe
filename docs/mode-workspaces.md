# 三模式工作区

Koe 三端共享同一份 Rust `ProductWorkspace`，不按模式分库；打开工作区只读览内容，不自动启动采集，重启不自动续录。

- **随心闪记（QuickNote）**：普通录音键默认模式，用于零碎想法与行动线索，支持项目归类；AI 分析独立展示，不覆盖原文。
- **全天听记（AllDay）**：需显式开启，按自适应静音窗口分段为普通记录，投影合并事件并附**子切片直达胶囊**，如实标出暂停与未录音空档，并提供校验 `[record_id + S#]` 引用且受 `RequestKey` 防重扣费保护的**二阶段当日 AI 回顾**，复查可回跳任意切片与原话音频。
- **实时纪要（Meeting）**：需显式开启，macOS 支持系统音频（「对方」）与麦克风（「我」）双路实时及录后完整转写（配 6 dB 串音抑制合入统一时间轴）；宽屏并排/窄屏分页展示定稿原文与实时纪要，实时更新不重复创建待办，停录完整整理后才生成待确认行动。

**硬件定位（Soundcore-First，见 [ADR 0007](adr/0007-soundcore-first-and-agent-workflow.md)）**：Koe 以 **Soundcore Work（D3200）** 为主力随身硬件（三端 BLE 直连优先，CLI 层提供 Wi-Fi SoftAP 快传 `koe device wifi-sync` 与 `03.56+` 绑定认证），**DJI Mic Mini 2S** 作为兼容扩展保留桌面 RX 实时收音、充电仓只读导入与智能分流支持（替代早期 [ADR 0006](adr/0006-dji-first-product-architecture.md) 中的 DJI 唯一一等硬件定位）。

macOS 的「今天」直接显示设备状态、当日记录和待确认行动。记录页按类型筛选，闪记和全天听记可转为会议纪要。「行动与记忆」合并复核入口。设置分为硬件与音频、转写与模型、诊断与更新。选中闪记、全天听记或会议筛选后，可打开对应工作区。没有记录时也可进入并开启全天听记。原有工作区深链继续可用。

跨端实现细节与常量以 `crates/koe-engine/src/product/` 与 `crates/koe-runtime/src/projection/` 源码为准，实机验收进度见 [progress/](../progress/)。
