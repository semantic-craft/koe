# Koe

- 快速门禁：`./scripts/verify-local.sh --quick`；全量门禁：`./scripts/check`；签名安装：`./scripts/install-macos.sh`。
- 进度页仅经 `python3 progress/progress.py refresh|render|check` 更新，生成物不手改。
- 只经分支 + PR 交付，只用 squash 合并；禁止直推 `main` 与 force push；开工前查开放 PR（`gh pr list -R semantic-craft/koe --state open`），同文件单写者。
- 每个 commit 与 PR 正文写三项验收：①先红后绿的行为回退测试；②真实环境使用情况（未跑写「未在真实环境验证」）；③未覆盖/跳过的检查及原因。
- 不碰密钥与个人 Keychain；实体硬件、真机与签名安装验收拆为独立 `ready-for-human` 工单，代码过审先合并。
- 生产态禁止用本地 RMS 或固定占位文案伪造转写/问答结果；业务状态归 Rust，原生宿主仅渲染带 `generation` 的快照并发送意图。
