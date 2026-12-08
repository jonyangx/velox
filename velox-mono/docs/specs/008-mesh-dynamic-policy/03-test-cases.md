# 测试用例（v1 定稿）：velox-mesh 动态治理策略同步

> 变更身份：CHANGE_ID=008-mesh-dynamic-policy | 对齐：`01-requirements.md`（AC-1~AC-5）、`02-architecture.md`
> 状态：v1 定稿（冻结基线）
> 路径约定：遵循宪章 §VIII，全文引用均采用项目相对路径。

---

## 1. 用例清单

| TC | 落位 | AC | 类型 | 核心断言 |
|----|------|----|------|----------|
| TC-1.1 | `velox-mesh/src/config.rs` | AC-1 | 单测 | `[config_center]` 默认 `enabled=false`；ENV 覆盖生效；非法 `namespace`/`policy_key`/`watch_timeout_secs`/`backoff` 启动 fail-fast |
| TC-2.1 | `velox-mesh/tests/dynamic_policy.rs` | AC-1 / AC-2 | 隔离 E2E | 关闭时 `config_sync_state="disabled"` 且 `MockConfigServer` 0 请求；开启后 `PUT /api/v1/config/velox-mesh/governance` 启用限流 `qps=1, burst=1`，500ms 内数据面立刻生效返回 429 `rate_limited`，`/protection` 显示 `policy_source="config_center"` 与新 `policy_revision`，`/metrics` 显示 `velox_mesh_config_sync_state 1` |
| TC-2.2 | `velox-mesh/tests/dynamic_policy.rs` | AC-3 | 隔离 E2E | 写入非法配置（`failure_rate_threshold=2.0`）→ 拒绝生效、先前限流策略持续有效、`/status` `config_last_error` 非空、`/metrics` `velox_mesh_config_sync_rejections_total 1`；删除 `governance` key → 自动回退本地基线（限流关闭，连续请求均 200，`policy_source="local"`） |
| TC-2.3 | `velox-mesh/tests/dynamic_policy.rs` | AC-4 | 隔离 E2E | `MockConfigServer` 注入 503 → `/status` 切 `degraded`、`/metrics` `velox_mesh_config_sync_state 0`、已生效远端策略持续保护数据面；解除 503 并更新策略 → 自动重连切至新策略并恢复 `connected`；触发 `shutdown` 立即退出 |
| TC-3.1 | 全仓 CI + System E2E | AC-5 | 全量 | 四条 Cargo CI 门槛 + `velox-demo/scripts/acceptance.sh` 全绿 |
