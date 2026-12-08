# 需求分析：全链路可观测性（Prometheus `/metrics` + W3C `traceparent` 透传）

> 变更身份：CHANGE_ID=006-observability-metrics-trace | 风险档=Standard
> 关联 ADR：`velox-mono/docs/adr/0009-observability-metrics-trace.md`（已接受）
> 状态：已冻结（v1 定稿）
> 路径约定：遵循宪章 §VIII，全文引用均采用项目相对路径。

---

## 1. 背景与目标

1. 在 `velox-common` 沉淀共享 `metrics`（Prometheus Exposition 0.0.4）与 `trace`（W3C `traceparent` + `X-Request-Id`）组件，零新增外部 workspace 依赖；
2. `velox-mesh`（`:8101/metrics`）、`velox-registry`（`:8300/metrics`）、`velox-config`（`:8200/metrics`，豁免并发限流）全面暴露低基数核心 RED 与领域指标；
3. 三件套入口统一解析/生成 W3C `traceparent` 与 `X-Request-Id`，注入结构化 `tracing` span 并回写响应头；`velox-mesh` 数据面向上游透传同 `trace_id` 的子级 `traceparent` 与一致的 `X-Request-Id`；
4. 严格保证所有既有 API、错误码、`001-trace-stainings`、`002-pluggable-protocols`、`005-mesh-resilience-watch` 及 `velox-demo/scripts/acceptance.sh` 零回归。

---

## 2. 功能需求

- **FR-1 `velox-common` 指标引擎与 Prometheus 0.0.4 导出**：提供可实例化 `MetricsRegistry`（Counter / Gauge / Histogram / 动态 Collector），输出符合 Prometheus 文本格式 0.0.4（`text/plain; version=0.0.4; charset=utf-8`）及标准 label 转义。
- **FR-2 `velox-common` W3C `traceparent` 与 `X-Request-Id` 中间件**：校验合法 `traceparent`（拒绝全零或非法长度/字符并自动重新生成），生成子级 `traceparent`，注入 `tracing::info_span!`（含 `trace_id`/`span_id`/`request_id`），并写回响应头 `traceparent` 与 `x-request-id`。
- **FR-3 `velox-mesh` 指标与 Trace 透传**：
  - 管理面暴露 `GET :8101/metrics`（数据面 `:8100/metrics` 不暴露）；
  - 记录 `velox_mesh_requests_total{service,protocol,status_class}`、`velox_mesh_request_duration_seconds{service}`、`velox_mesh_inflight_requests{service}`，并通过动态 collector 导出 `velox_mesh_circuit_state`、`velox_mesh_rate_limited_total`、`velox_mesh_retries_total`、`velox_mesh_outlier_ejected_instances`、`velox_mesh_registry_watch_state`；
  - 数据面转发上游时下传同 `trace_id` 的子级 `traceparent`（新 `parent_id`）与一致的 `x-request-id`；探测请求（`X-Velox-Trace-Probe: 1`）零上游语义不受破坏。
- **FR-4 `velox-registry` 指标与 Trace 中间件**：
  - 暴露 `GET :8300/metrics`，挂载 `trace_layer`；
  - 导出 `velox_registry_http_requests_total{endpoint,status_class}`、`velox_registry_http_request_duration_seconds{endpoint}`、`velox_registry_services_total`、`velox_registry_instances_total{healthy}`、`velox_registry_watch_active_connections`、`velox_registry_expired_swept_total`、`velox_registry_persist_failures_total`。
- **FR-5 `velox-config` 指标与 Trace 中间件**：
  - 暴露 `GET :8200/metrics`（与 `/healthz` 同等豁免并发限流），挂载 `trace_layer`；
  - 导出 `velox_config_http_requests_total{endpoint,status_class}`、`velox_config_http_request_duration_seconds{endpoint}`、`velox_config_rate_limited_total`、`velox_config_cache_hits_total`、`velox_config_cache_misses_total`、`velox_config_db_errors_total`。

---

## 3. 非功能需求与验收标准

- **NFR-1 零新增外部依赖**：`Cargo.toml` 不增加任何外部 crate；
- **NFR-2 低基数红线**：严禁将原始 path / `instance_id` / `trace_id` / config key 作为指标 label；
- **NFR-3 零回归**：既有公开状态结构体（`MeshState`、`AppState`）与测试零破坏，CI 四门槛与 `acceptance.sh` 全绿。

### 验收标准（AC-1 ~ AC-6）
- **AC-1**：`velox-common` 单元测试覆盖 Counter/Gauge/Histogram 渲染、label 转义、动态 collector、合法/非法 `traceparent` 解析生成与子 span 推导；
- **AC-2**：`velox-mesh` 经 `:8101/metrics` 返回 Prometheus 0.0.4 文本（`:8100/metrics` 404），含 RED 指标与熔断/限流/摘除/watch 动态指标；
- **AC-3**：`velox-mesh` 数据面转发时，入站携带 `traceparent` 与 `x-request-id` → 上游收到同一 `trace_id` 的子 `traceparent` 与同一 `x-request-id`，且响应头与内存日志均含该 `trace_id`；入站缺失或非法时自动生成有效 32-hex `trace_id` 并透传；
- **AC-4**：`velox-registry` `:8300/metrics` 反映注册/注销实例数、watch 挂起连接数、TTL 剔除数与持久化失败数，且响应带 `traceparent`/`x-request-id`；
- **AC-5**：`velox-config` `:8200/metrics` 反映缓存命中/未命中与 429 计数，且在并发限流饱和期间 `/metrics` 仍返回 200；
- **AC-6**：`cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo build --workspace`、`cargo test --workspace` 与 `velox-demo/scripts/acceptance.sh` 全部通过。
