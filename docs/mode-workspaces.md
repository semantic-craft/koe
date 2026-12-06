# 三模式工作区

Koe 三端共享同一份 Rust `ProductWorkspace`，不按模式分库；打开工作区只读览内容，不自动启动采集，重启不自动续录。

- **随心闪记（QuickNote）**：普通录音键默认模式，用于零碎想法与行动线索，支持项目归类；AI 分析独立展示，不覆盖原文。
- **全天听记（AllDay）**：需显式开启，按时间窗口分段为普通记录，投影合并事件并标出暂停与未录音空档，复查可回跳原话与音频。
- **实时纪要（Meeting）**：需显式开启，宽屏并排/窄屏分页展示定稿原文与实时纪要；实时更新不重复创建待办，停录完整整理后才生成待确认行动。

**专属硬件演进目标（DJI-First，按 Wave 1–4 分阶段落地）**：Koe 规划以 DJI Mic Mini 2S 为唯一一等专属硬件（Wave 1 切换自动音源优先级为 `DJI > 系统/蓝牙麦 > Soundcore Work 录音豆`）；桌面经 DJI RX 实时驱动 `实时纪要`（可叠加 Mac 系统音频双路）与 `随心闪记`，离桌 TX 独立内录回仓后（Wave 2）按时长智能分流至 `随心闪记` 或 `全天听记` 并支持手动升级至 `实时纪要`，详见 [ADR 0006](adr/0006-dji-first-product-architecture.md)。

跨端实现细节与常量以 `crates/koe-engine/src/product/` 与 `crates/koe-runtime/src/projection/` 源码为准，实机验收进度见 [progress/](../progress/)。
