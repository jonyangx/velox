# ADR 0009：全链路可观测性基础（velox-common Prometheus `/metrics` + W3C `traceparent` 上下文透传）

- 状态：已接受
- 日期：2026-12-08
- 决策人：006-observability-metrics-trace feature（需求定稿 `velox-mono/docs/specs/006-observability-metrics-trace/01-requirements.md`，架构详设 `02-architecture.md`）
- 关联：ADR 0001（monorepo 布局）、ADR 0003（velox-common 通用基础库）、ADR 0008（mesh 流量韧性与 Watch 发现）、`velox-mono/docs/subsystems.md`、`velox-mono/docs/architecture.md`
- 编号说明：按 `velox-mono/docs/adr/` 实际最大编号 `0008` 顺延取 `0009`

## 背景

velox 三件套目前已有 `velox-common` 统一日志轮转（ADR 0002/0003）与 `velox-mesh` 干跑调用链路探测（`001-trace-stainings`），但线上真实运行态仍缺少两块可观测性闭环能力：

1. **运行态指标盲区**：三件套均未暴露 Prometheus `/metrics` 端点，运维无法统一采集 QPS、错误率、延迟分位数、熔断/限流/摘除态势、注册实例数、watch 活跃连接及配置缓存命中率。
2. **真实流量日志难串联**：`001-trace-stainings` 仅用于零上游请求的模拟探测，真实业务调用（`业务 → velox-mesh → 上游服务` 及控制面访问）尚未建立统一的 `traceparent` / `X-Request-Id` 透传与 `tracing` span 注入机制。

## 决策（D1～D7）

| # | 决策 | 内容 |
|---|------|------|
| D1 | **Common-First 沉淀至 `velox-common`** | 在 `velox-common` 新增平级组件 `src/metrics/` 与 `src/trace/`，并通过可选 feature `http-obs = ["dep:axum", "dep:uuid"]` 暴露 axum 中间件与 `/metrics` 处理器；纯逻辑（Prometheus 文本编码、W3C `traceparent` 解析生成）零 `axum` 依赖。 |
| D2 | **零新增外部 workspace 依赖** | 基于标准库原子类型（`AtomicU64`/`AtomicI64`）+ `RwLock<BTreeMap>` 自研轻量 Prometheus Exposition Format 0.0.4 编码器（Counter / Gauge / Histogram + 动态 Collector 回调），并用既有 `uuid` 生成 128-bit `trace_id` / 64-bit `span_id`，**零新增 `[workspace.dependencies]` 条目**。 |
| D3 | **端口暴露边界与限流豁免** | `velox-mesh` 的 `/metrics` **仅暴露在管理面 `:8101/metrics`**（严禁暴露在数据面 `:8100`）；`velox-registry`（`:8300/metrics`）与 `velox-config`（`:8200/metrics`）在各自 HTTP 端口暴露，且 `velox-config` 的 `/metrics` 与 `/healthz` 同等**豁免并发限流**，确保 429 饱和期仍可抓取告警指标。 |
| D4 | **低基数标签红线** | 所有指标标签严禁放入高基数字段（原始 URL path、`instance_id`、`trace_id`、配置 key）；HTTP 状态统一归类为 `status_class`（`2xx`/`3xx`/`4xx`/`5xx`/`other`），路由统一归类为有限枚举 `endpoint`。 |
| D5 | **动态 Collector 复用权威状态** | 熔断态、限流拒绝数、重试数、摘除实例数、watch 连接态、注册表实例数等已有权威状态的指标，通过 `MetricsRegistry::register_collector` 在抓取瞬间按需读取，杜绝热路径双写与状态漂移。 |
| D6 | **W3C `traceparent` + `X-Request-Id` 双向契约** | 三件套入口经 `velox_common::trace::trace_layer` 统一解析或生成合法 W3C `traceparent`（`00-<32hex>-<16hex>-<2hex>`）与 `x-request-id`，创建携带 `trace_id`/`span_id`/`request_id` 的 `tracing::info_span!` 包裹请求全过程，并将两者写回响应头；`velox-mesh` 转发上游时自动下传同 `trace_id` 的子级 `traceparent` 与一致的 `x-request-id`。与 `001-trace-stainings` 正交无冲突。 |
| D7 | **既有结构体零破坏兼容** | `velox-mesh::MeshState`、`velox-registry::AppState`、`velox-config::api::router(store, max_concurrent)` 公开签名与既有字段全部保持向后兼容，确保全仓既有单测、隔离 E2E 与 `acceptance.sh` 零回归。 |

## 备选方案（已否决）

| 备选 | 否决理由 |
|------|----------|
| 引入 `opentelemetry` + OTLP 导出全栈 | 依赖庞大、引入后台上报进程与外部 Collector 运维门槛，违背 velox 单机/少量宿主机轻量化原则（宪章 VII）；当前阶段以日志 `trace_id` 串联 + W3C 标准头透传即可无痛对接未来 OTel。 |
| 引入 `metrics` + `metrics-exporter-prometheus` 外部 crate | 需新增多个 workspace 依赖并引入全局静态 recorder（导致并行单测互相污染）；自研可实例化 `MetricsRegistry` 零依赖、隔离性好、支持按需动态 collector 且体量仅约 300 行。 |
| 在 `velox-mesh` 数据面 `:8100/metrics` 暴露指标 | 数据面面向同机业务容器监听 `0.0.0.0:8100`，管理指标应严格隔离在仅绑本机的 `:8101` 管理面。 |

## 后果

- **正面**：三件套补齐标准 Prometheus 监控采集面与跨服务真实流量 `trace_id` 日志串联能力；零外部依赖与零全局静态状态污染测试；指标抓取与热路径解耦、限流饱和时仍可观测。
- **负面 / 取舍**：不提供分布式 Span 上报（Jaeger/Tempo 需后续另立 ADR 接入）；自研 Prometheus 编码器聚焦 Counter/Gauge/Histogram 三种核心指标类型，不覆盖 Summary 等复杂分位数算子。

## 参考

- 需求与架构：`velox-mono/docs/specs/006-observability-metrics-trace/01-requirements.md`、`02-architecture.md`、`03-test-cases.md`
- 关联规范：`velox-mono/docs/subsystems.md`、`velox-mono/docs/architecture.md`、`velox-mono/memory/constitution.md` §V
