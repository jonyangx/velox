# 测试用例（v1 定稿）：全链路可观测性（Prometheus `/metrics` + W3C `traceparent` 透传）

> 变更身份：CHANGE_ID=006-observability-metrics-trace | 对齐：`01-requirements.md`（AC-1~AC-6）、`02-architecture.md`
> 状态：v1 定稿（冻结基线）
> 路径约定：遵循宪章 §VIII，全文引用均采用项目相对路径。

---

## 1. 用例清单

| TC | 落位 | AC | 类型 | 核心断言 |
|----|------|----|------|----------|
| TC-1.1 | `velox-common/src/metrics/mod.rs` | AC-1 | 单测 | Counter/Gauge/Histogram 渲染符合 Prometheus 0.0.4（`# HELP`/`# TYPE`/`_bucket`/`_sum`/`_count`/`+Inf`）、label 转义、动态 collector 实时输出、`status_class` 边界映射 |
| TC-1.2 | `velox-common/src/trace/mod.rs` | AC-1 | 单测 | 合法 W3C `traceparent` 保留 `trace_id` 并生成新 `span_id`；非法/全零/缺段 `traceparent` 自动重生合法 32-hex；`child_traceparent` 保留 `trace_id` 切换 `span_id`；`x-request-id` 沿用或回退 `trace_id` |
| TC-2.1 | `velox-mesh/tests/observability.rs` | AC-2 | 隔离 E2E | `:8101/metrics` 返回 200 + `text/plain; version=0.0.4; charset=utf-8`，包含 `velox_mesh_requests_total`、`velox_mesh_request_duration_seconds_bucket`、`velox_mesh_circuit_state`、`velox_mesh_rate_limited_total`、`velox_mesh_retries_total`、`velox_mesh_outlier_ejected_instances`、`velox_mesh_registry_watch_state`；数据面 `:8100/metrics` 返回 404 |
| TC-2.2 | `velox-mesh/tests/observability.rs` | AC-3 | 隔离 E2E | 入站携带合法 `traceparent` + `x-request-id` → 上游收到同 `trace_id` 的子级 `traceparent`（不同 `span_id`）与同一 `x-request-id`，响应头回写 `traceparent`/`x-request-id`，内存日志捕获到该 `trace_id`；入站缺失或非法 `traceparent` 自动生成合法头并透传；`X-Velox-Trace-Probe: 1` 零上游语义不受影响 |
| TC-3.1 | `velox-registry/tests/e2e_isolated.rs`（R6） | AC-4 | 隔离 E2E | `GET /metrics` 返回 200 Prometheus 文本，验证注册/注销后 `velox_registry_services_total`/`velox_registry_instances_total`、挂起 watch 时 `velox_registry_watch_active_connections == 1` 且唤醒后归 0、TTL 过期 sweep 后 `velox_registry_expired_swept_total >= 1`、写穿故障后 `velox_registry_persist_failures_total >= 1`；响应头回写 `traceparent` 与 `x-request-id` |
| TC-4.1 | `velox-config/tests/e2e_isolated.rs`（C6） | AC-5 | 隔离 E2E | `GET /metrics` 返回 200 Prometheus 文本，验证写后读回填（`cache_misses` +1）→ 二次读命中（`cache_hits` +1）；并发限流饱和 429 时 `/metrics` 豁免仍返回 200 且 `velox_config_rate_limited_total >= 1`；响应头回写 `traceparent` 与 `x-request-id` |
| TC-5.1 | 全仓 CI + System E2E | AC-6 | 全量 | `cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo build --workspace`、`cargo test --workspace`、`bash velox-demo/scripts/acceptance.sh` 全绿 |
