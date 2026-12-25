# Koe 架构与状态所有权

Koe 采用「纯 Rust 内核 + 全原生平台宿主」四层架构。分层依赖 DAG、非 FFI crate 的 `#![forbid(unsafe_code)]`、生产零 `unwrap`/`expect`/`panic!`、跨端命令/快照 DTO 及 C ABI v2（共导出 **19 个符号**）签名均由 `scripts/test_architecture_contracts.py`、`scripts/test_minimal_contracts.py`、`deslop-please`、`swiftlint lint --strict`、`./scripts/verify-local.sh --quick`、`./scripts/check` 与 `python3 scripts/koe-accept.py` 自动门禁校验，源码本身为接口与结构真相源。

## 不可自动化设计边界

- **单一持久化写者与导航解耦**：`ProductStore` 在打开期间持有排他文件锁；设备写入归属与界面当前浏览页面解耦，切页不改变音频或转写写入目标。损坏或未知持久化格式必须报错并保留原文件，不得以空库覆盖。SQLite `SCHEMA_VERSION = 2`（`voice_notes` 整篇归属、输入版本与校订历史）为单向升级边界：完成迁移的工作区会拒绝仅支持 v1 的旧版写入，回退须使用兼容 v2 的构建。
- **计费与安全凭据不变量**：付费云端任务须先持久化 `RequestKey(record_id, attempt, input_revision)`，结果落盘后才算完成；重启后的 `Interrupted` 云端任务永不静默重发。`meeting_audio_policy` 默认 `LocalOnly`。保存新密钥按两阶段先登记 `pending_credentials` 再写入安全存储，启动按精确引用回收孤儿，不枚举 Keychain；开发与自检默认隔离 Keychain。
- **零假数据与真实硬件验收分流**：生产态禁止用本地 RMS 或固定占位句冒充转写/问答结果；空库不注入演示数据。实体 D3200 蓝牙/音频、签名安装升级与系统权限验收独立记录，不以内存协议向量或模拟器替代。
- **跨系统职责边界**：Koe 只做硬件、音频、原文与有据纪要事实源，不内置第三方工单客户端或跨系统自动派单，详见 [ADR 0004](adr/0004-autonomous-ingest-and-agent-boundary.md)。
- **延伸参考**：三模式产品定位见 [mode-workspaces.md](mode-workspaces.md)；D3200 逆向硬件协议及 SoftAP/绑定通道边界见 [PROTOCOL.md](../PROTOCOL.md)；诊断包数据边界见 [SECURITY.md](../SECURITY.md#诊断包与资料包)；Soundcore-First 产品顺位与 Agent 工作流见 [ADR 0007](adr/0007-soundcore-first-and-agent-workflow.md)（替代 [ADR 0006](adr/0006-dji-first-product-architecture.md) 中的硬件顺位）；DJI Mic Mini 2S 底层协议与兼容集成边界见 [ADR 0005](adr/0005-dji-mic-mini-2s-integration.md)。
