# 参与贡献

项目文档以中文为主，代码、命令与标识符用英文。

## 验证与交付

- 快速检查：`./scripts/verify-local.sh --quick`
- 全量门禁：`./scripts/check`
- 签名安装自检：`./scripts/install-macos.sh`
- 只经分支 + PR 交付，只用 squash 合并，禁止直推 `main` 或 force push；开工前核对开放 PR 避免同文件冲突。
- 按 [PR 模板](.github/PULL_REQUEST_TEMPLATE.md) 写清三项验收（先红后绿的行为回退测试、真实使用情况、未覆盖项目）；真机、实体 D3200 与签名安装验收拆为独立 `ready-for-human` 工单，代码过审先合并。
- 付费云端请求须先持久化 `RequestKey`，落盘后才算完成；重启后处于 `Interrupted` 的云端任务不得静默重试。
- 不要提交密钥或个人数据，安全问题按 [SECURITY.md](SECURITY.md) 私下报告。
- AI 编程助手入口见 [AGENTS.md](AGENTS.md)。
