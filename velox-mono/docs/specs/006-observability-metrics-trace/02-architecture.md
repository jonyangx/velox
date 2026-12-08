# 架构设计：全链路可观测性（Prometheus `/metrics` + W3C `traceparent` 透传）

> 变更身份：CHANGE_ID=006-observability-metrics-trace | 风险档=Standard
> 关联：`velox-mono/docs/adr/0009-observability-metrics-trace.md`、`01-requirements.md`、`03-test-cases.md`
> 状态：v1 定稿（实施基线）
> 路径约定：遵循宪章 §VIII，全文引用均采用项目相对路径。

---

## 1. 模块布局与特征开关

| 路径 | 动作 | 核心职责 |
|------|------|----------|
| `velox-common/Cargo.toml` | 修改 | 新增 `http-obs = ["dep:axum", "dep:uuid"]`，`test-support` 保持兼容并可复用 |
| `velox-common/src/metrics/mod.rs` | **新增** | `MetricsRegistry`、Counter / Gauge / Histogram、动态 Collector 回调、Prometheus 0.0.4 文本编码、`status_class()`、`#[cfg(feature = "http-obs")] metrics_response()` |
| `velox-common/src/trace/mod.rs` | **新增** | `TraceContext`、W3C `traceparent` 解析/校验/子级生成、`X-Request-Id` 解析/生成、`#[cfg(feature = "http-obs")] trace_layer` axum 中间件 |
| `velox-common/src/lib.rs` | 修改 | 导出 `pub mod metrics;` 与 `pub mod trace;` |
| `velox-mesh/Cargo.toml`、`src/{lib,api,proxy}.rs` | 修改 | 启用 `velox-common/http-obs`；`MeshRuntime` 挂 `Arc<MetricsRegistry>` + 动态 collector；`:8101/metrics` 暴露；数据面挂载 `trace_layer` + 转发注入子 `traceparent` 与 `x-request-id` + 记录 RED 指标 |
| `velox-registry/Cargo.toml`、`src/{registry,api}.rs` | 修改 | 启用 `velox-common/http-obs`；`Registry` 内置 `expired_swept_total` 原子计数；`api::router` 挂 `GET /metrics`、`trace_layer`、HTTP 指标中间件、watch 活跃连接 RAII 计数与写穿失败计数 |
| `velox-config/Cargo.toml`、`src/{store,limit,api}.rs` | 修改 | 启用 `velox-common/http-obs`；`Store` 内置 `cache_hits` / `cache_misses` / `db_errors` 原子计数；`limit::ConcurrencyLimit` 内置 `rejected_total` 计数；`api::router` 在限流层外注册 `GET /metrics` 并挂载 `trace_layer` + HTTP 指标中间件 |

---

## 2. 核心接口冻结契约

### 2.1 `velox_common::metrics`
- `pub const PROMETHEUS_CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";`
- `pub const DEFAULT_HTTP_BUCKETS: &[f64] = &[0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0];`
- `pub fn status_class(code: u16) -> &'static str`（`"2xx" | "3xx" | "4xx" | "5xx" | "other"`）
- `MetricsRegistry`:
  - `pub fn new() -> Arc<Self>`
  - `pub fn inc_counter(&self, name: &'static str, help: &'static str, labels: &[(&'static str, &str)], delta: u64)`
  - `pub fn set_gauge(&self, name: &'static str, help: &'static str, labels: &[(&'static str, &str)], value: i64)`
  - `pub fn add_gauge(&self, name: &'static str, help: &'static str, labels: &[(&'static str, &str)], delta: i64)`
  - `pub fn observe_histogram(&self, name: &'static str, help: &'static str, labels: &[(&'static str, &str)], value_secs: f64)`
  - `pub fn register_collector<F>(&self, collector: F) where F: Fn(&mut DynamicMetrics) + Send + Sync + 'static`
  - `pub fn render_prometheus(&self) -> String`
  - `#[cfg(feature = "http-obs")] pub fn http_response(&self) -> axum::response::Response`（200 + `PROMETHEUS_CONTENT_TYPE`）
- `DynamicMetrics`：提供 `counter(name, help, labels, val: u64)`、`gauge(name, help, labels, val: i64)` 供 collector 在抓取瞬间写入。

### 2.2 `velox_common::trace`
- `pub const TRACEPARENT_HEADER: &str = "traceparent";`
- `pub const REQUEST_ID_HEADER: &str = "x-request-id";`
- `#[derive(Debug, Clone, PartialEq, Eq)] pub struct TraceContext { pub trace_id: String, pub span_id: String, pub flags: u8, pub request_id: String }`
  - `pub fn from_headers(headers: &axum::http::HeaderMap) -> Self`（解析合法 `traceparent`；合法时保留 `trace_id` 与 `flags` 并为本服务生成新的 16-hex `span_id`；缺失/非法时生成新 32-hex `trace_id`、16-hex `span_id`、`flags = 1`；`x-request-id` 有效非空 ASCII 时沿用否则取 `trace_id`）
  - `pub fn traceparent_value(&self) -> String`（`format!("00-{}-{}-{:02x}", self.trace_id, self.span_id, self.flags)`）
  - `pub fn child_traceparent(&self) -> String`（同 `trace_id` + 新随机 16-hex `span_id` + 同 `flags`）
- `#[cfg(feature = "http-obs")] pub async fn trace_middleware(service_name: &'static str, req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response`（或提供便捷 `pub fn trace_layer(service_name: &'static str)` / 路由挂载 helper，兼容 `Router::layer(axum::middleware::from_fn(...))`）：
  - 提取/生成 `TraceContext`，写入 `req.extensions_mut().insert(ctx.clone())`；
  - 用 `tracing::info_span!("http_request", service = service_name, trace_id = %ctx.trace_id, span_id = %ctx.span_id, request_id = %ctx.request_id, method = %method)` 搭配 `tracing::Instrument::instrument` 包裹 `next.run(req)`；
  - 回写响应头 `traceparent` 与 `x-request-id`。

---

## 3. 三件套指标清单（全低基数）

| 子系统 | 端点 | 指标名 | 类型 | 标签 |
|--------|------|--------|------|------|
| `velox-mesh` | `:8101/metrics` | `velox_mesh_requests_total` | Counter | `service`, `protocol`, `status_class` |
| `velox-mesh` | `:8101/metrics` | `velox_mesh_request_duration_seconds` | Histogram | `service` |
| `velox-mesh` | `:8101/metrics` | `velox_mesh_inflight_requests` | Gauge | `service` |
| `velox-mesh` | `:8101/metrics` | `velox_mesh_circuit_state` | Gauge (动态) | `service`（0=closed/disabled, 1=open, 2=half_open） |
| `velox-mesh` | `:8101/metrics` | `velox_mesh_rate_limited_total` | Counter (动态) | `service` |
| `velox-mesh` | `:8101/metrics` | `velox_mesh_retries_total` | Counter (动态) | `service` |
| `velox-mesh` | `:8101/metrics` | `velox_mesh_outlier_ejected_instances` | Gauge (动态) | `service` |
| `velox-mesh` | `:8101/metrics` | `velox_mesh_registry_watch_state` | Gauge (动态) | 无（0=degraded, 1=connected, 2=polling） |
| `velox-registry` | `:8300/metrics` | `velox_registry_http_requests_total` | Counter | `endpoint`, `status_class` |
| `velox-registry` | `:8300/metrics` | `velox_registry_http_request_duration_seconds` | Histogram | `endpoint` |
| `velox-registry` | `:8300/metrics` | `velox_registry_services_total` | Gauge (动态) | 无 |
| `velox-registry` | `:8300/metrics` | `velox_registry_instances_total` | Gauge (动态) | `healthy` (`true`/`false`) |
| `velox-registry` | `:8300/metrics` | `velox_registry_watch_active_connections` | Gauge | 无 |
| `velox-registry` | `:8300/metrics` | `velox_registry_expired_swept_total` | Counter (动态) | 无 |
| `velox-registry` | `:8300/metrics` | `velox_registry_persist_failures_total` | Counter | 无 |
| `velox-config` | `:8200/metrics` | `velox_config_http_requests_total` | Counter | `endpoint`, `status_class` |
| `velox-config` | `:8200/metrics` | `velox_config_http_request_duration_seconds` | Histogram | `endpoint` |
| `velox-config` | `:8200/metrics` | `velox_config_rate_limited_total` | Counter (动态) | 无 |
| `velox-config` | `:8200/metrics` | `velox_config_cache_hits_total` | Counter (动态) | 无 |
| `velox-config` | `:8200/metrics` | `velox_config_cache_misses_total` | Counter (动态) | 无 |
| `velox-config` | `:8200/metrics` | `velox_config_db_errors_total` | Counter (动态) | 无 |
