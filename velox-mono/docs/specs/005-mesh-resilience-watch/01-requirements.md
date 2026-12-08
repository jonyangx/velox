# 需求分析：velox-mesh 流量韧性保护、负载均衡升级与 Registry Watch 发现

> 变更身份：CHANGE_ID=005-mesh-resilience-watch | 风险档=Standard（初判，待 GATE1 终审）
> 关联 ADR：`velox-mono/docs/adr/0008-mesh-resilience-and-watch.md`（已接受）
> 状态：已冻结（v1 定稿）
> 路径约定：遵循宪章 §VIII，全文引用均采用项目相对路径。

---

## 1. 背景与目标

### 1.1 现状与痛点

当前 `velox-mesh` 已具备 HTTP/1.1 反向代理、快照只读降级、调用链路探测（`001-trace-stainings`）以及多协议插件与流式回吐（`002-pluggable-protocols`），但作为生产微服务数据面网关仍存在以下缺口：

1. **无故障隔离**：单个上游实例持续返回 5xx、连接拒绝或慢死时，`discovery.rs` 仍按轮询持续转发请求，导致调用方大面积超时。
2. **无过载保护**：缺少服务级熔断器与限流（QPS / 最大并发），下游雪崩或入口突发流量会耗尽网关与上游资源。
3. **无安全重试**：幂等请求遭遇瞬时连接错误或偶发 502/503/504 时直接报错，未尝试切换健康实例。
4. **负载均衡单一**：仅支持 `round_robin`，无法按连接负载（`least_connections`）或实例权重（`weighted_round_robin`）分流。
5. **下线感知滞后**：`velox-registry` v0.2 已提供 `/api/v1/registry/watch`，但 `velox-mesh` 仍按 `poll_secs = 5` 周期拉取快照，实例下线后存在 0~5s 流量黑洞。
6. **保护态不可观测**：管理面（`:8101`）看不到熔断/限流/摘除状态，误熔断时无法在不重启宿主机 daemon 的前提下快速恢复。

### 1.2 目标

1. 为 `velox-mesh` 补齐**服务级限流、服务级熔断、实例级异常摘除（Outlier Detection）、安全重试（含重试预算）**四项数据面韧性能力；
2. 扩展负载均衡策略，新增 `least_connections` 与 `weighted_round_robin`；
3. 将 `velox-mesh` 服务发现默认切换为消费 `velox-registry` v0.2 `watch` 长轮询，消除实例变更感知黑洞，同时保留 `poll` 兼容模式与既有降级语义；
4. 扩展管理面（`:8101`）提供保护态势查询与人工复位逃生门；
5. 严格保证**默认配置零回归**（既有 001 探测、002 多协议与流式转发、`velox-demo/scripts/acceptance.sh` 行为完全兼容）。

### 1.3 非目标（范围外）

- 不包含跨宿主机分布式限流/熔断状态同步；
- 不包含 Prometheus `/metrics` 导出与 W3C `traceparent` 透传（归独立可观测性 feature）；
- 不包含经 `velox-config` 中心化热下发 mesh 保护策略（待 `velox-config` watch 能力落地后另立 ADR）；
- 不修改 `velox-registry`、`velox-config`、`velox-client` 的既有 API 契约；
- 不引入新的外部 workspace 依赖。

---

## 2. 功能需求

### FR-1 服务级限流（QPS 令牌桶 + 最大并发）

- **作为**运维者，**在**保护下游服务免受突发流量冲击时，**期望**可为默认或指定服务配置 QPS 限流（令牌桶，支持 `qps` 与 `burst`）及最大在途并发数（`max_concurrent`）；
- 超限时在转发上游之前立即快速拒绝，返回 HTTP `429 Too Many Requests` 与标准错误体 `{"code": "rate_limited", "message": "..."}`；
- 并发许可必须在请求真正结束（含流式响应体读完或客户端提前断开）后释放，不得提前归还或泄漏。

### FR-2 服务级熔断器（Circuit Breaker）

- **作为**运维者，**在**某下游服务整体大面积故障时，**期望** mesh 按服务维度维护三态熔断器（`Closed` / `Open` / `HalfOpen`）：
  - `Closed` → `Open`：滑动统计窗口（`window_secs`）内样本数 ≥ `min_requests` 且失败率 ≥ `failure_rate_threshold`；
  - `Open`：冷却窗口（`open_duration_secs`）内直接拒绝请求，返回 HTTP `503 Service Unavailable` 与 `{"code": "circuit_open", "message": "..."}`；
  - `Open` → `HalfOpen`：冷却期满后仅放行最多 `half_open_max_probes` 个并发探针请求，超额请求继续返回 `503 circuit_open`；探针全部成功则恢复 `Closed` 并重置统计窗口，任一失败立即重回 `Open`；
- **失败口径**：上游连接失败、连接/请求/流空闲超时、`5xx`（`500..=599`）计为失败；`2xx/3xx/4xx` 计为成功；被本地 FR-1 限流拒绝的请求不计入熔断统计。

### FR-3 实例级异常摘除（Outlier Detection）

- **作为**运维者，**在**多实例服务中仅个别实例异常时，**期望** mesh 按 `(service, instance_id)` 跟踪连续失败次数（连接失败 / 超时 / `502..=504`）；
- 连续失败达到 `consecutive_failures` 后临时摘除该实例，摘除时长按指数退避计算：`min(max_ejection_secs, base_ejection_secs * 2^(ejection_count - 1))`；
- 摘除到期后放行后续请求探活，成功后重置连续失败与退避计数；
- **Panic 阈值保护**：单服务被摘除实例比例上限为 `max_ejection_percent`（默认 `50`）；若全部健康实例均处于摘除态或超出比例上限，停止扩大摘除并兜底放行（优先选用最快到期的实例），防止全摘导致的自我拒绝服务；
- 实例从 registry 快照中下线后，其摘除状态须随快照更新回收，不得造成内存泄漏。

### FR-4 安全重试与重试预算（Safe Retry）

- **作为**业务调用方，**在**幂等请求遇到瞬时连接故障或偶发上游网关错误时，**期望** mesh 自动切换至其他健康实例重试，提升调用成功率；
- 重试必须**同时满足**以下安全条件：
  1. `retry.enabled == true` 且当前尝试次数小于 `max_retries`；
  2. 请求分类为普通请求（`RequestClass::Normal`），**流式请求（`Streaming`，如 SSE / gRPC streaming）禁止重试**；
  3. 请求方法位于 `retryable_methods`（默认 `["GET", "HEAD", "OPTIONS"]`），且请求体可重放；
  4. 失败类型为连接建立期错误/连接重置，或上游响应状态码位于 `retryable_statuses`（默认 `[502, 503, 504]`）；
  5. 当前服务快照中存在未在本次请求尝试过的其他候选实例（排除已失败 `instance_id`）；
  6. 滑动窗口重试预算未耗尽（`retries / max(total_requests, 1) <= budget_ratio` 或窗口内重试数 `< budget_min_concurrency`）；
  7. 距离单请求总超时 `request_timeout_secs` 仍有剩余时间；
- 与 002 协议插件边界：同一实例内的 `h3→h2→h1` 握手期降级属于传输协商，**不消耗**跨实例重试次数。

### FR-5 负载均衡策略扩展

- **作为**运维者，**在**实例性能不均或并发耗时差异较大时，**期望**除默认 `round_robin` 外，支持在全局或按服务级别配置：
  - `least_connections`：优先选择当前 `in-flight` 请求数最少的可用实例（计入流式在途连接，流结束后释放）；
  - `weighted_round_robin`：读取实例 `metadata.weight`（合法正整数 `1..=100`，缺失或非法按 `1` 处理）执行平滑加权轮询。

### FR-6 Registry Watch 长轮询服务发现

- **作为**运维者与业务方，**在**服务实例上线或优雅注销时，**期望** `velox-mesh` 毫秒级感知注册表变更而非等待 5s 轮询周期；
- `[registry].discovery_mode` 默认 `"watch"`，调用 `velox-registry` v0.2 `GET /api/v1/registry/watch?index={n}&timeout_secs={t}`：
  - 首次不带 `index` 获取全量快照与初始游标；
  - 后续携最后 `index` 挂起等待；响应 `index` 变化则原子更新快照并推进游标，超时空转（200 且 `index` 未变）不覆盖快照但刷新连通时间戳；
  - 断连或非 200 时进入指数退避 + full jitter 重连（`watch_backoff_base_ms` ~ `watch_backoff_max_ms`），期间数据面继续使用最后成功快照只读降级；
  - 响应 graceful shutdown 信号时立即中断挂起中的 watch 请求并退出；
- 保留 `discovery_mode = "poll"` 模式作为兼容与排障逃生通道。

### FR-7 声明式配置与按服务覆盖

- 新增 `[load_balancer]`、`[protection.default.*]`、`[protection.services.<name>.*]` 以及 `[registry]` watch 相关字段；
- 所有新配置项均具备向后兼容默认值（`#[serde(default)]`），支持 `VELOX_MESH__<SECTION>__<FIELD>` 环境变量覆盖；
- 启动期对所有阈值、枚举、区间执行 fail-fast 校验（非法配置拒绝启动并给出精确字段与实际值）。

### FR-8 管理面保护态势查询与人工复位逃生门

- 管理面（`:8101`，HTTP + JSON，snake_case）提供以下接口：
  1. 扩展既有 `GET /api/v1/mesh/status`：增量返回 `discovery_mode`、`watch_state`（`"connected" | "degraded" | "polling"`）、`watch_index`（`u64 | null`），既有字段保持不变；
  2. 新增 `GET /api/v1/mesh/protection`：返回各服务的 LB 策略、熔断器状态与窗口统计、限流在途数与累计拒绝数、重试次数与预算耗尽数、当前被摘除实例清单；
  3. 新增 `POST /api/v1/mesh/protection/{service}/reset`：手动将指定服务的熔断器复位为 `Closed` 并清空该服务异常摘除记录（幂等操作，返回 200 JSON 摘要；仅作用于当前进程内存，不持久化）。

### FR-9 零回归与既有特性正交底线

- 默认配置下（未显式开启任何保护开关、LB 为默认 `round_robin`），所有既有业务转发语义、管理面既有字段、`001-trace-stainings` 探测语义（含零副作用、不推进 LB 游标、不触碰保护计数器）、`002-pluggable-protocols` 协议插件与流式回吐语义保持完全一致。

---

## 3. 非功能需求

### NFR-1 性能与资源边界
- 数据面热路径保护判定（限流/熔断/选例）不引入阻塞 IO 或跨 `.await` 持锁；
- 实例下线后，关联的摘除记录与 `in-flight` 计数器随快照刷新清理，长运行无内存泄漏。

### NFR-2 可观测性（日志）
- 熔断状态切换（`Closed↔Open↔HalfOpen`）、实例摘除/恢复、watch 断连降级与恢复、人工 `/reset` 操作均通过 `tracing` 输出结构化 `WARN` / `INFO` 日志（走 `velox-common` 统一日志组件，不得自行实现文件日志）。

### NFR-3 可测试性与零 Flaky
- 保护状态机内部时间源通过 `Clock` trait 抽象，单元测试以可控模拟时钟驱动时间窗口与冷却期，禁止依赖真实 `sleep` 制造竞态；
- 新增测试遵循 `velox-mono/docs/development.md` §6 三层规范：领域单测 + 子系统隔离 E2E（本地 `127.0.0.1:0` Mock Registry 与可控故障 Fake Upstream，严禁依赖外部真实进程）+ 全量验收回归。

### NFR-4 治理与依赖合规
- 先完成 `velox-mono/docs/adr/0008-mesh-resilience-and-watch.md` 评审与 `velox-mono/docs/subsystems.md` / `velox-mono/docs/architecture.md` 修订，再动代码；
- 零新增 `[workspace.dependencies]` 外部 crate；
- 交付前仓库根四条 cargo 门槛命令与 `velox-demo/scripts/acceptance.sh` 必须全绿。

---

## 4. 验收标准

- **AC-1（FR-1 限流）**：Given 某服务启用 `qps` 或 `max_concurrent` 限流，When 并发或速率超出配置阈值，Then 超额请求直接返回 `429` + `{"code": "rate_limited", ...}` 且不触达上游；在途普通或流式请求结束后，并发许可正确归还，后续请求恢复正常。
- **AC-2（FR-2 熔断三态）**：Given 某服务启用熔断器，When 窗口内样本数达标且上游 `5xx`/连接错误率超阈值，Then 状态切为 `Open` 且后续请求直接返回 `503` + `{"code": "circuit_open", ...}`（上游零请求）；4xx 响应与本地 429 不触发熔断；冷却期满进入 `HalfOpen`，仅放行 `half_open_max_probes` 个探针，全部成功回 `Closed`，任一失败立刻回 `Open`。
- **AC-3（FR-3 异常实例摘除与 Panic 兜底）**：Given 服务有 3 个上游实例且启用 outlier detection，When 实例 A 连续失败达阈值，Then 实例 A 被摘除且在退避期内不再被选中，流量全部落向实例 B/C；到期后探活成功则恢复；Given 超过 `max_ejection_percent` 或全部实例连续失败，Then 触发 Panic 阈值兜底，服务不因自我摘除陷入永久全拒；实例从快照移除后状态被清理。
- **AC-4（FR-4 安全重试与预算）**：Given 服务有 2 个实例且启用重试，When 幂等 `GET` 请求命中故障实例（连接拒绝或 502/503），Then 自动切换至另一健康实例并返回 200；When 发送非幂等 `POST` 或 `Streaming` 请求，Then 绝不触发跨实例重试；When 故障比例触发重试预算上限，Then 停止重试防止风暴。
- **AC-5（FR-5 负载均衡）**：Given 服务配置 `least_connections`，When 实例 A 持有未结束的慢请求/流，Then 新请求优先分配至 `in-flight` 更少的实例 B；Given 配置 `weighted_round_robin` 且实例 metadata 设 `weight=3` 与 `weight=1`，Then 连续请求按约 3:1 比例平滑分发。
- **AC-6（FR-6 Watch 发现与降级）**：Given `velox-mesh` 以默认 `discovery_mode = "watch"` 连接 Mock Registry，When Mock Registry 推送实例下线变更，Then mesh 在 500ms 内更新快照（无需等待 5s 轮询）；When Mock Registry 断开，Then `status` 显示 `watch_state = "degraded"` 且数据面继续按最后快照转发；When Mock Registry 恢复，Then 按最后 `index` 退避重连恢复 `connected`；配置 `discovery_mode = "poll"` 时按旧周期轮询语义工作。
- **AC-7（FR-7 配置与校验）**：Given 缺失新配置节启动，Then 所有新项取默认值、保护默认关闭、行为零回归；Given 配置非法阈值（如 `failure_rate_threshold = 1.5` 或 `watch_timeout_secs = 999`），Then 启动 fail-fast 失败并输出包含字段名与实际值的明确错误信息；按服务覆写优先于 `[protection.default]`。
- **AC-8（FR-8 管理面观测与复位）**：Given 服务触发熔断或实例摘除，When 调用 `GET /api/v1/mesh/protection`，Then 如实返回熔断态、统计值与被摘除实例列表；When 调用 `POST /api/v1/mesh/protection/{service}/reset`，Then 熔断立即复位为 `closed`、摘除列表清空，后续请求立即恢复转发上游；`GET /api/v1/mesh/status` 保留全部既有字段并增量返回 watch 状态字段。
- **AC-9（FR-9 零回归与探测正交）**：Given 服务启用保护且处于熔断或限流压测态，When 发送携带 `X-Velox-Trace-Probe: 1` 的探测请求，Then 仍按 001 语义返回 200 JSON 报告且不推进 LB 游标、不计入保护统计；默认配置下执行 `cargo test --workspace` 与 `velox-demo/scripts/acceptance.sh` 全部通过。

---

## 5. 待确认项与已采纳默认裁决

以下 2 项已在前期沟通中按推荐方案采纳，纳入本需求口径：

1. **保留管理面复位逃生口**：交付 `POST /api/v1/mesh/protection/{service}/reset`，避免误熔断时需重启整机 mesh daemon。
2. **默认 `discovery_mode = "watch"`**：开箱消除 5s 实例下线黑洞，同时保留 `"poll"` 作为兼容与排障逃生配置。

后续架构阶段（`02-architecture.md`）需细化的实现点：
- 令牌桶平滑补充精度（毫秒级单调时钟累积 vs 固定时间片）与锁粒度；
- 限流 `429` 是否附带 `Retry-After` 响应头（建议附带整数秒估值，不破坏现有契约）；
- `velox-mesh/tests/e2e_isolated.rs` 与新增 `tests/protection.rs` 的 Mock Registry Watch 夹具复用（可沉淀至 `velox-common/src/test_support/mocks.rs`）。
