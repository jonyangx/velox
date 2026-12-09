# 测试用例（v1 定稿）：实例 `DRAINING` 无损上下线、元数据灰度/同区路由与统一运维 CLI

> 变更身份：CHANGE_ID=010-draining-and-metadata-routing | 对齐：`01-requirements.md`（AC-1~AC-5）、`02-architecture.md`
> 状态：v1 定稿（冻结基线）
> 路径约定：遵循宪章 §VIII，全文引用均采用项目相对路径。

---

## 1. 用例清单

| TC | 落位 | AC | 类型 | 核心断言 |
|----|------|----|------|----------|
| TC-1.1 | `velox-registry/tests/e2e_isolated.rs`（R8） | AC-1 | 隔离 E2E | 注册实例 → `PUT .../status {"status":"draining"}` 立即唤醒 watch、`?healthy=true` 排除、全量查询返回 `status="draining", healthy=false`；发心跳后仍保持 `draining`；重开持久化快照恢复后仍为 `draining`；切回 `"healthy"` 后重新进入健康集合；非法状态 400 `invalid_parameter` |
| TC-2.1 | `velox-mesh/tests/routing.rs` | AC-2 | 隔离 E2E | 配置 `preferred_zone="az-a"`，注册 `az-a` 与 `az-b` 实例 → 连续 6 次请求全命中 `az-a`；将 `az-a` 从快照摘流（模拟 `draining`）后立即自动回退命中 `az-b` |
| TC-2.2 | `velox-mesh/tests/routing.rs` | AC-3 | 隔离 E2E | 注册 `version=v1, env=stable` 与 `version=v2, env=canary` 实例：① `X-Velox-Route-Version: v2` 精确命中 v2；② `X-Velox-Route-Match: env=canary,version=v2` 精确命中 v2；③ 配置声明式 `header_rules`（`x-canary: true -> version=v2`）并验证经 `MockConfigServer` watch 热更新生效；④ 无匹配实例时 `fallback_to_any=true` 回退健康实例、`fallback_to_any=false` 返回 404 `no_healthy_instance` |
| TC-3.1 | `scripts/veloxctl.sh` | AC-4 | 语法与冒烟 | `bash -n scripts/veloxctl.sh` 通过、`scripts/veloxctl.sh help` 退出 0 |
| TC-4.1 | 全仓 CI + System E2E | AC-5 | 全量 | 四条 Cargo CI 门槛 + `velox-demo/scripts/acceptance.sh` 全绿 |
