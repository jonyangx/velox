# 架构设计：velox-mesh 流量韧性保护、负载均衡升级与 Registry Watch 发现

> 变更身份：CHANGE_ID=005-mesh-resilience-watch | 风险档=Standard
> 关联需求：`velox-mono/docs/specs/005-mesh-resilience-watch/01-requirements.md`（FR-1~FR-9 / AC-1~AC-9 / NFR-1~NFR-4）
> 关联 ADR：`velox-mono/docs/adr/0008-mesh-resilience-and-watch.md`（D1–D8）
> 代码取证基线：仓库 `develop`（`velox-mesh/src/*`、`velox-common/src/test_support/mocks.rs`）
> 状态：v1 定稿（实施基线）
> 路径约定：遵循宪章 §VIII，全文文件引用一律使用项目相对路径。

---

## 1. 需求与验收映射

### 1.1 FR → 设计落点

| FR | 主题 | 设计落点 |
|----|------|----------|
| FR-1 | 服务级限流（令牌桶 + 最大并发） | §4.2 `protection/rate_limit.rs`、§4.5 `stream.rs`（`StreamPermit` RAII 绑定流生命周期）、§4.6 `proxy.rs` |
| FR-2 | 服务级熔断器（Closed/Open/HalfOpen） | §4.2 `protection/circuit_breaker.rs`（按秒环形滑动窗口 + 探针并发门控）、§4.6 `proxy.rs` |
| FR-3 | 实例级异常摘除（Outlier + Panic 阈值） | §4.2 `protection/outlier.rs`、§4.4 `discovery.rs` 选例过滤与快照清理联动 |
| FR-4 | 安全重试与重试预算 | §4.2 `protection/retry.rs`、§4.6 `proxy.rs` 重试循环（与 002 h3 传输回退分层解耦） |
| FR-5 | 负载均衡扩展（LC / Smooth WRR） | §4.4 `discovery.rs`（`pick_with_policy`、`InflightCell` 复用、独立权重表保持 `Endpoint` 零字段破坏） |
| FR-6 | Registry Watch 发现与降级 | §4.4 `discovery.rs::run_watcher`（独立 watch HTTP 超时、过滤 `healthy=true`、退避重连 + 优雅退出） |
| FR-7 | 声明式配置与按服务覆盖 | §4.7 `config.rs`（`LoadBalancerConfig`/`ProtectionConfig`/`RegistryConfig` 扩展 + ENV + fail-fast） |
| FR-8 | 管理面观测与人工复位逃生门 | §4.8 `api.rs`（扩展 `/status` + 新增 `/protection` + `POST /protection/{service}/reset`） |
| FR-9 | 零回归与 001/002 正交底线 | §4.1 `MeshRuntime` 挂载（`MeshState`/`Endpoint`/`Snapshot` 零字段破坏）、§4.6 探测前置截断 |

### 1.2 AC → 验证落位

详见 `velox-mono/docs/specs/005-mesh-resilience-watch/03-test-cases.md` §4 覆盖矩阵（覆盖 `velox-mesh/src/protection/*` 领域单测、`velox-mesh/tests/protection.rs` 与 `e2e_isolated.rs` 隔离 E2E、以及 `velox-demo/scripts/acceptance.sh` 全量回归）。

---

## 2. 现状取证与零破坏约束

基于 `velox-mesh/src/` 现有源码核实的关键架构事实：

| 文件 | 现状要点 | 本 feature 约束与扩展点 |
|------|----------|-------------------------|
| `velox-mesh/src/lib.rs` | `MeshState { discovery, http, started_at }` 刻意保持 001 三字段原样；002 经 `MeshRuntime` 挂载 `plugins`/`http_stream`/超时 | **沿用同一模式**：`protection: Arc<ProtectionManager>` 与 `lb_default` 挂入 `MeshRuntime`；`MeshState` 三字段不动，`MeshRuntime::legacy_default` 自动以默认关闭配置装配，既有测试零 diff |
| `velox-mesh/src/discovery.rs` | `Endpoint { instance_id, address, port }` 与 `Snapshot { services, fetched_at }` 在 `tests/common/mod.rs` 被字面量直接构造；`run_poller` 按 `poll_secs` 刷新 | **`Endpoint` 与 `Snapshot` 保持零字段变更**：实例权重表、实例 `InflightCell` 表、Smooth WRR 状态与 `WatchStatus` 均存 `Discovery` 内部字段，对外通过方法暴露；既有 `pick()`/`peek()` 行为不变 |
| `velox-mesh/src/proxy.rs` | `forward()` 五步管线：①形态守卫 → ②分类 → ③出站链解析 → ④探测分流（仅 `[h1]` 且 `X-Velox-Trace-Probe: 1`）→ ⑤选例与传输转发；`ProxyError` 已有 5 变体 | 在 ④ 与 ⑤ 之间插入「限流 → 熔断」检查，将 ⑤ 升级为「选例 + 安全重试循环 + 结果上报」；`ProxyError` 增 `RateLimited` / `CircuitOpen` 两变体 |
| `velox-mesh/src/stream.rs` | `TimeoutControl` 持有 `guards: Vec<InflightGuard>`（RAII，Drop 递减 `InflightCell`） | **直接复用 `InflightCell`/`InflightGuard` 做实例级 `in-flight` 计数**；并在 `TimeoutControl` 增持 `permits: Vec<OwnedSemaphorePermit>`（或通用 `DropGuard`），使并发限流许可与实例计数随流式体结束/断连自动归还 |
| `velox-mesh/src/main.rs` | `control_http` 客户端硬设 `.timeout(Duration::from_secs(5))`；启动先 `discovery.refresh().await`，再 `tokio::spawn(run_poller)` | **watch 必须独立超时**：`watch_timeout_secs` 默认 30s，须为 watch 构建独立 `watch_http`（`connect_timeout = 3s`, `timeout = watch_timeout_secs + 10s`），避免 5s 总超时误杀挂起的长轮询 |
| `velox-common/src/test_support/mocks.rs` | `MockRegistryServer` 已完整实现 `/api/v1/registry/watch`（返回 `{"index": u64, "services": BTreeMap<String, Vec<MockInstance>>}`，含 `healthy` 与 `metadata`） | `discovery.rs` 解析 watch 响应时**必须过滤 `i.healthy == true`**，并与 `MockRegistryServer` 契约 100% 对齐，直接复用作隔离 E2E 基建 |

---

## 3. 总体架构与数据流

```mermaid
flowchart TD
    REQ[入站请求 /proxy/:service/*rest] --> S1["① 形态守卫 (002)"]
    S1 --> S2["② 请求分类 Normal | Streaming (002)"]
    S2 --> S3["③ 出站传输链解析 h3→h2→h1 (002)"]
    S3 --> S4{"④ 仅 h1 且 X-Velox-Trace-Probe == 1 ?"}
    S4 -- 是 --> PROBE["probe::run_probe 同步返回 200<br/>(零上游 / 不消耗限流 / 不计熔断)"]
    S4 -- 否 --> S5["⑤ 服务级限流 RateLimit<br/>(令牌桶 + Semaphore)"]
    S5 -- 超限 --> E429["429 rate_limited"]
    S5 -- 通过/持 Permit --> S6["⑥ 服务级熔断 CircuitBreaker<br/>(Closed / Open / HalfOpen)"]
    S6 -- Open 或探针满 --> E503["503 circuit_open"]
    S6 -- 放行 --> LOOP["⑦ 安全重试循环 attempt = 0..=max_retries"]
    LOOP --> PICK["7a. Discovery::pick_with_policy<br/>(LB策略 + 排除 excluded + Outlier过滤 + Panic兜底)"]
    PICK -- 无实例 --> E404["404 no_healthy_instance"]
    PICK -- 命中 target --> TX["7b. 获取实例 InflightGuard → 传输链转发<br/>(h3 建立失败在单实例内回退 h2/h1，不耗重试)"]
    TX --> OUT["7c. 上报单次结果给 OutlierDetector"]
    OUT --> RETRY{"失败且满足安全重试 + 预算充足 + 超时未尽?"}
    RETRY -- 是 --> LOOP
    RETRY -- 否 --> CB["⑧ 上报最终结果给 CircuitBreaker"]
    CB --> RESP["流式回吐响应<br/>(TimeoutControl 持有 Permit + 实例/插件 InflightGuard)"]
```

---

## 4. 模块与接口详细设计

### 4.1 模块清单与改动面

| 路径 | 动作 | 核心职责 |
|------|------|----------|
| `velox-mesh/src/protection/mod.rs` | **新增** | `Clock` trait（`SystemClock`/`MockClock`）、`ProtectionManager`、服务保护视图 DTO、人工复位入口 |
| `velox-mesh/src/protection/rate_limit.rs` | **新增** | 令牌桶（浮点平滑补充）+ `Arc<Semaphore>` 并发许可、`RateLimitDecision` |
| `velox-mesh/src/protection/circuit_breaker.rs` | **新增** | 按秒环形分桶滑动窗口、`Closed/Open/HalfOpen` 状态机、`ProbeGuard`（防 HalfOpen 探针泄漏） |
| `velox-mesh/src/protection/outlier.rs` | **新增** | 实例连续失败计数、指数退避摘除、Panic 阈值筛选逻辑、快照同步清理 |
| `velox-mesh/src/protection/retry.rs` | **新增** | 安全重试条件判定、按秒滑动窗口重试预算（`budget_ratio` + `budget_min_concurrency`） |
| `velox-mesh/src/discovery.rs` | **修改** | `run_watcher` 长轮询与退避状态机、`WatchStatus`、实例权重表、`InflightCell` 映射、`pick_with_policy`（RR / LC / Smooth WRR） |
| `velox-mesh/src/stream.rs` | **修改** | `TimeoutControl` 增持 `permits: Vec<OwnedSemaphorePermit>`（RAII 归还） |
| `velox-mesh/src/proxy.rs` | **修改** | `ProxyError` 扩 `RateLimited`/`CircuitOpen`、`forward()` 接入保护与安全重试循环 |
| `velox-mesh/src/config.rs` | **修改** | `RegistryConfig` watch 字段、`LoadBalancerConfig`、`ProtectionConfig` + 按服务覆盖 + ENV + fail-fast |
| `velox-mesh/src/api.rs` | **修改** | 扩展 `GET /api/v1/mesh/status`，新增 `GET /api/v1/mesh/protection`、`POST /api/v1/mesh/protection/{service}/reset` |
| `velox-mesh/src/lib.rs` | **修改** | 导出 `pub mod protection;`；`MeshRuntime` 挂入 `protection: Arc<ProtectionManager>` |
| `velox-mesh/src/main.rs` | **修改** | 按 `discovery_mode` 装配 `run_watcher` 或 `run_poller`（独立 `watch_http`）；装配 `ProtectionManager` |
| `velox-mono/docs/subsystems.md`、`docs/architecture.md` | **修改** | 实施前首步同步更新职责边界、API、配置与通信口径 |

---

### 4.2 `velox-mesh/src/protection/` 领域模型与算法

#### 4.2.1 时钟抽象（D8，零 Flaky 基石）

```rust
/// 内部单调时钟抽象：生产用 SystemClock，单测用 MockClock。
pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> Instant;
}

/// 生产时钟实现（零成本包装）。
#[derive(Debug, Default)]
pub struct SystemClock;
impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}
```
> 说明：`MockClock` 在 `#[cfg(test)]` 或 `#[doc(hidden)]` 测试缝中通过 `Mutex<Instant>` 实现 `advance(Duration)`，全量保护状态机单测无任何 `sleep`。

#### 4.2.2 `ProtectionManager` 顶层外观

```rust
pub struct ProtectionManager {
    config: ProtectionConfig,
    lb_default: LoadBalancerStrategy,
    clock: Arc<dyn Clock>,
    /// 按服务名惰性创建，仅短暂读写锁（不跨 .await）
    services: RwLock<HashMap<String, Arc<ServiceProtection>>>,
}

pub struct ServiceProtection {
    pub service: String,
    pub lb_strategy: LoadBalancerStrategy,
    pub rate_limiter: Option<ServiceRateLimiter>,
    pub circuit_breaker: Option<CircuitBreaker>,
    pub outlier: Option<OutlierDetector>,
    pub retry_policy: Option<RetryPolicy>,
}
```
关键方法：
- `resolve(&self, service: &str) -> Arc<ServiceProtection>`：优先读锁命中；未命中则写锁按 `[protection.services.<service>]` 覆写合并 `[protection.default]` 构造并插入。
- `on_snapshot_updated(&self, active_ids: &HashMap<String, HashSet<Uuid>>)`：遍历已有 `ServiceProtection`，清理 `outlier` 中已不在 `active_ids` 内的离线实例状态（NFR-1 防内存泄漏）。
- `snapshot_views(&self) -> Vec<ServiceProtectionView>`：供 `GET /api/v1/mesh/protection` 组装按服务名排序（`BTreeMap`）的 JSON 视图。
- `reset_service(&self, service: &str) -> ResetResult`：将目标服务的 `circuit_breaker` 强制切回 `Closed` 并清零窗口、`outlier` 清空摘除表；输出 `tracing::warn!` 审计日志；若服务尚未创建状态则幂等返回 `existed = false`。

#### 4.2.3 限流器（`rate_limit.rs`）

- **结构**：
  - QPS 令牌桶：`Mutex<TokenBucketState { tokens: f64, last_refill: Instant }>`，`burst = if cfg.burst == 0 { cfg.qps.max(1) } else { cfg.burst }`；
  - 最大并发：`Option<Arc<Semaphore>>`（`max_concurrent > 0` 时启用）；
  - 统计计数器：`rejected_total: AtomicU64`、`inflight: AtomicUsize`。
- **判定流程 `try_acquire(&self) -> Result<RateLimitLease, RateLimitRejected>`**：
  1. 若配置了 `Semaphore`，先 `Arc::clone(sem).try_acquire_owned()`；失败即 `rejected_total += 1`，返回 `Err(RateLimitRejected { retry_after_secs: 1 })`；
  2. 若配置了 `qps > 0`，加短锁按 `elapsed_secs * qps` 补充令牌（上限 `burst`）：若 `tokens >= 1.0` 则减 `1.0` 放行；否则释放步骤 1 已拿到的 `OwnedSemaphorePermit`（避免失败路径泄漏并发许可！），`rejected_total += 1`，返回 `Err(RateLimitRejected { retry_after_secs: ((1.0 - tokens) / qps as f64).ceil().max(1.0) as u64 })`。
- **RAII 租约**：`RateLimitLease { permit: Option<OwnedSemaphorePermit>, inflight_counter: Option<Arc<AtomicUsize>> }`；转发成功进入流式响应时，经 `into_parts()` 转交 `TimeoutControl` 持有，直至流自然结束或客户端断开 `Drop` 时归还。

#### 4.2.4 熔断器（`circuit_breaker.rs`）

- **滑动窗口**：`RingWindow { buckets: Vec<Bucket>, window_secs: usize }`，每桶记录 `{ epoch_sec: u64, total: u64, failures: u64 }`。写入时按 `now_sec % window_secs` 定位，若桶内 `epoch_sec != now_sec` 则覆盖清零；汇总时仅累加 `now_sec - bucket.epoch_sec < window_secs` 的桶。时间复杂度 O(1) 写、O(window_secs) 读（最大 300 桶，纳秒级），零后台线程。
- **状态机与防泄漏探针**：
  ```rust
  enum CbInnerState {
      Closed,
      Open { opened_at: Instant },
      HalfOpen { in_flight_probes: u32, succeeded_probes: u32 },
  }
  ```
  - `before_request(&self) -> Result<CbPermit, CircuitOpenInfo>`：
    - `Closed` → 放行，返回 `CbPermit::Normal`；
    - `Open { opened_at }`：若 `now.duration_since(opened_at) >= open_duration` → 切至 `HalfOpen { in_flight_probes: 1, succeeded_probes: 0 }` 并打 `WARN` 日志，返回 `CbPermit::HalfOpenProbe`；否则 `open_rejected_total += 1`，返回 `Err(CircuitOpenInfo { remaining_secs })`；
    - `HalfOpen { in_flight_probes, succeeded_probes }`：若 `in_flight_probes + succeeded_probes < half_open_max_probes` → `in_flight_probes += 1`，返回 `CbPermit::HalfOpenProbe`；否则返回 `Err(CircuitOpenInfo { remaining_secs: 0 })`。
  - **防探针泄漏**：`CbPermit` 持有 `completed: bool`；若请求在 `HalfOpen` 探针期间被客户端取消（Future 被 Drop 而未调用 `record_outcome`），`CbPermit::drop` 自动将 `in_flight_probes` 减 1（不误判为成功、也不永久卡死 `HalfOpen` 槽位）。
  - `record_outcome(permit, outcome: CbOutcome)`：
    - `Closed`：写入环形桶；若 `window.total >= min_requests && (window.failures as f64 / window.total as f64) >= failure_rate_threshold` → 切至 `Open { opened_at: now }` 并输出 `tracing::warn!`；
    - `HalfOpen`：成功则 `in_flight_probes -= 1, succeeded_probes += 1`，当 `succeeded_probes >= half_open_max_probes` → 切至 `Closed`、清空环形桶并输出 `tracing::info!`；任一失败 → 立即切回 `Open { opened_at: now }` 并输出 `tracing::warn!`。
- **失败归因常量规则**：
  - `Success`：上游返回 `2xx` / `3xx` / `4xx`；
  - `Failure`：上游返回 `5xx`、连接错误、总超时、流空闲超时（注：流式响应首响应头已返回 200 时在响应头到达时计成功，不阻塞熔断判定；若连接/首包前失败则计失败）；
  - 不计入：限流 `429`、无可用实例 `404`、探测请求。

#### 4.2.5 异常实例摘除（`outlier.rs`）

- **状态结构**：`Mutex<HashMap<Uuid, OutlierEntry>>`，其中：
  ```rust
  struct OutlierEntry {
      consecutive_failures: u32,
      ejection_count: u32,
      ejected_until: Option<Instant>,
  }
  ```
- **筛选方法 `filter_candidates(&self, endpoints: &[Endpoint], now: Instant) -> Vec<Endpoint>`**：
  1. 统计当前快照实例集合中 `ejected_until.is_some_and(|t| t > now)` 的数量 `ejected_num`；
  2. 计算允许最大摘除数：`max_allowed = (endpoints.len() * max_ejection_percent as usize) / 100`；
  3. 若 `ejected_num == 0` → 直接返回全部候选；
  4. 若 `ejected_num <= max_allowed && ejected_num < endpoints.len()` → 正常过滤掉已摘除实例；
  5. **Panic 阈值触发**（`ejected_num > max_allowed` 或全被摘除）：将未摘除实例全部保留，并按 `ejected_until` 从早到晚（最快到期优先）补足至 `endpoints.len() - max_allowed`（至少 1 个实例），同时输出限频 `WARN` 日志，避免自我拒绝服务。
- **结果上报**：
  - `record_success(id)`：`consecutive_failures = 0`；若此前存在 `ejected_until`（探活成功），则清除 `ejected_until = None` 且 `ejection_count = 0`，输出 `INFO` 恢复日志；
  - `record_failure(id)`：`consecutive_failures += 1`；达到 `consecutive_failures` 阈值时：`ejection_count = ejection_count.saturating_add(1)`，计算 `secs = min(max_ejection_secs, base_ejection_secs.saturating_mul(1u64 << (ejection_count - 1).min(20)))`，置 `ejected_until = Some(now + Duration::from_secs(secs))` 并归零 `consecutive_failures`，输出 `WARN` 摘除日志。

#### 4.2.6 安全重试与重试预算（`retry.rs`）

- **预算窗口**：复用按秒定长环形桶（固定 10s 窗口），记录 `{ requests: u64, retries: u64 }`；每次进入代理转发的请求记录一次 `record_request()`；
- **放行判定 `try_consume_retry_budget(&self) -> bool`**：
  - 计算窗口内 `allowed = ((total_requests as f64) * budget_ratio).ceil() as u64`，实际容许上界 `cap = allowed.max(budget_min_concurrency as u64)`；
  - 若 `window_retries < cap` → 记一次重试并返回 `true`；否则 `budget_exhausted_total += 1` 并返回 `false`。
- **重试资格判定 `should_retry(...)`**：
  - 须同时满足：`class == RequestClass::Normal`、`attempt < max_retries`、`retryable_methods.contains(method)`、`failure_is_retryable`（连接建立/发送层错误 或 状态码 ∈ `retryable_statuses`）、`remaining_timeout > Duration::ZERO`、存在未尝试过的候选实例，且 `try_consume_retry_budget() == true`。

---

### 4.3 `velox-mesh/src/stream.rs` RAII 许可绑定扩展

在 `TimeoutControl` 中新增：

```rust
struct TimeoutControl {
    limit: Option<FlowLimit>,
    timer: Option<Pin<Box<tokio::time::Sleep>>>,
    cancel: Option<watch::Receiver<bool>>,
    plugin: &'static str,
    #[allow(dead_code)]
    guards: Vec<InflightGuard>,
    /// 服务级并发限流许可（RAII 持有至响应体结束或断连释放）
    #[allow(dead_code)]
    permits: Vec<tokio::sync::OwnedSemaphorePermit>,
    /// 服务级限流在途计数递减钩子（与 permits 生命周期严格绑定）
    #[allow(dead_code)]
    on_drop_counters: Vec<Arc<AtomicUsize>>,
}
```
- `TimeoutBody` 与 `TimeoutStream` 的现有构造函数保留向后兼容签名，新增 `with_permits(...)` 链式方法（或在参数包 `H1SendParams`/`H2SendParams`/`H3SendParams` 中增加默认空 `permits`）；
- 实例级 `in-flight` 计数直接复用既有 `InflightCell` + `InflightGuard`，压入现有 `guards: Vec<InflightGuard>`，无需额外类型！

---

### 4.4 `velox-mesh/src/discovery.rs` 扩展设计（Watch + LB + 零字段破坏）

#### 4.4.1 保持 `Endpoint` / `Snapshot` 零字段变更

`Discovery` 新增内部状态（全部 `std::sync::RwLock`，仅短暂临界区，绝不跨 `.await`）：

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchState {
    Connected,
    Degraded,
    Polling,
}

#[derive(Debug, Clone)]
pub struct WatchStatus {
    pub discovery_mode: String,
    pub state: WatchState,
    pub index: Option<u64>,
    pub last_contact_at: Option<Instant>,
}
```
`Discovery` 新增字段：
- `weights: RwLock<HashMap<Uuid, u32>>`（由 `metadata.get("weight")` 解析：`1..=100` 有效，缺省或非法记 `1`）；
- `inflight: RwLock<HashMap<Uuid, Arc<InflightCell>>>`（为每个实例懒创建 `Arc<InflightCell>`，供 `least_connections` 读取并签发 `InflightGuard`）；
- `wrr_states: Mutex<HashMap<String, HashMap<Uuid, i64>>>`（Nginx Smooth WRR 当前权重表）；
- `watch_status: RwLock<WatchStatus>`；
- `snapshot_hook: RwLock<Option<Arc<dyn Fn(&HashMap<String, HashSet<Uuid>>) + Send + Sync>>>`（供 `ProtectionManager::on_snapshot_updated` 订阅快照清理）。

#### 4.4.2 选例接口 `pick_with_policy`

- 既有 `pub fn pick(&self, service: &str) -> Option<Endpoint>` 与 `pub fn peek(&self, service: &str) -> PeekOutcome` **原样保留**（001/002 零回归）；
- 新增：
  ```rust
  pub fn pick_with_policy<F>(
      &self,
      service: &str,
      strategy: LoadBalancerStrategy,
      excluded: &HashSet<Uuid>,
      filter_fn: F,
  ) -> Option<(Endpoint, InflightGuard)>
  where
      F: FnOnce(&[Endpoint]) -> Vec<Endpoint>,
  ```
  执行步骤：
  1. 取 `snapshot` 中 `service` 的健康实例列表；
  2. 先排除 `excluded`（本次重试已失败的实例）；
  3. 若剩余为空返回 `None`；否则交 `filter_fn` 执行 Outlier 过滤与 Panic 阈值兜底；
  4. 按 `strategy` 选例：
     - `RoundRobin`：`self.next.fetch_add(1, Ordering::Relaxed) % candidates.len()`；
     - `LeastConnections`：若 `candidates.len() <= 16` 线性扫描 `inflight_count` 最小者（平局按 `next` 游标打破，避免总是打第一个实例）；若 `> 16` 用确定性/轮转偏移挑两个候选做 Power-of-Two-Choices；
     - `WeightedRoundRobin`：标准平滑加权轮询（`current_weight += eff_weight`，选最大值并减去 `total_weight`）；
  5. 为选中 `endpoint.instance_id` 获取 `InflightGuard::acquire(&cell)` 返回。

#### 4.4.3 `run_watcher` 后台任务（FR-6）

```rust
#[derive(Debug, Deserialize)]
struct RegistryWatchResponse {
    index: u64,
    services: BTreeMap<String, Vec<RegistryInstance>>,
}

#[derive(Debug, Deserialize)]
struct RegistryInstance {
    id: Uuid,
    address: String,
    port: u16,
    #[serde(default)]
    metadata: BTreeMap<String, String>,
    #[serde(default = "default_healthy_true")]
    healthy: bool,
}
```
关键行为契约：
1. **健康过滤**：将 `watch` 响应转换为 `Snapshot` 时，仅保留 `i.healthy == true` 的实例（与 `refresh()` 的 `?healthy=true` 语义严格一致）；
2. **四分支对齐**：
   - 首轮（`last_index == None`）：请求 `GET {endpoint}/api/v1/registry/watch?timeout_secs={t}`（不带 `index`）立即拿全量快照，记录 `last_index = Some(resp.index)`，置 `WatchState::Connected`；
   - 后续（`last_index == Some(idx)`）：请求 `GET {endpoint}/api/v1/registry/watch?index={idx}&timeout_secs={t}`；
     - 若返回 `resp.index != idx`：原子替换快照、更新权重表并触发清理钩子、推进 `last_index = Some(resp.index)`；
     - 若返回 `resp.index == idx`（长轮询超时空转）：不覆盖快照内容，仅刷新 `last_contact_at` 与保持 `Connected`；
3. **断连降级与退避重连**：
   - 网络错、超时或非 200 响应 → 置 `WatchState::Degraded`、输出 `WARN` 日志，保留最后快照只读降级；
   - 退避时长：`delay = min(max_ms, base_ms * 2^(attempt.min(16)))`，施加 `[delay/2, delay]` 抖动（利用 `Uuid::new_v4()` 随机字节，零新增 `rand` 依赖！）；
   - 退避等待通过 `tokio::select!` 监听 `shutdown.changed()`，收到关停立即退出；
4. **优雅退出**：每次 `watch` HTTP 请求均包裹在 `tokio::select! { _ = shutdown.changed() => break, res = req.send() => ... }`，关停时立刻 drop 挂起中的长轮询 future，无阻塞延迟。

---

### 4.5 `velox-mesh/src/proxy.rs` 转发与重试管线

#### 4.5.1 新增 `ProxyError` 变体

```rust
pub enum ProxyError {
    // 既有 5 变体保持原样...
    #[error("service '{service}' rate limited")]
    RateLimited {
        service: String,
        retry_after_secs: u64,
    },
    #[error("service '{service}' circuit breaker open")]
    CircuitOpen { service: String },
}
```
`IntoResponse` 映射：
- `ProxyError::RateLimited { retry_after_secs, .. }` → `429 Too Many Requests` + `Retry-After: <retry_after_secs>` + `{"code": "rate_limited", "message": "..."}`；
- `ProxyError::CircuitOpen { .. }` → `503 Service Unavailable` + `{"code": "circuit_open", "message": "..."}`。

#### 4.5.2 `forward()` 完整流程细则

1. 既有 ①形态守卫 → ②分类 → ③出站链解析 → ④探测分流（仅 `[h1]` 且 `X-Velox-Trace-Probe: 1`）完全不变；
2. 获取 `sp = rt.protection.resolve(&service)`；
3. **限流检查**：若启用，执行 `sp.try_acquire_rate_limit()`；失败直接返回 `Err(ProxyError::RateLimited)`；成功得到 `lease`；
4. **熔断检查**：若启用，执行 `sp.before_circuit_request()`；失败释放 `lease` 并返回 `Err(ProxyError::CircuitOpen)`；成功得到 `cb_permit`；
5. 记录请求总截止时刻 `request_deadline = Instant::now() + rt.request_timeout`（`Normal` 类用于约束重试剩余时间）与重试预算分母 `sp.record_retry_request()`；
6. **重试循环**（`attempt = 0..=max_retries`，维护 `excluded: HashSet<Uuid>`）：
   - 调用 `discovery.pick_with_policy(&service, sp.lb_strategy, &excluded, |eps| sp.filter_outliers(eps))`；
     - 首次选例失败 → `Err(ProxyError::NoInstance(service))`（不计熔断失败）；
     - 重试轮无更多实例 → 跳出循环返回上一轮失败结果；
   - 将实例 `InflightGuard` 与应用/传输插件 `InflightGuard` 合并，在单次实例转发内执行既有 `for transport in plan.chain()`（单实例内 `h3→h2→h1` 握手失败回退不消耗跨实例重试）；
   - **判定本次尝试结果**：
     - 若成功获得 `Response`：
       - 若 `status.is_server_error()`（`500..=599`）：
         - 若 `502..=504` 上报 `sp.record_outlier_failure(target.instance_id)`；
         - 检查 `should_retry`（含 `status ∈ retryable_statuses`）：满足则 `excluded.insert(target.instance_id)`、丢弃该响应、继续下一轮重试；否则将 `lease` 转交给响应流（若仍有 body），上报 `cb_permit.record_failure()`，返回该响应；
       - 否则（`2xx/3xx/4xx`）：上报 `sp.record_outlier_success(target.instance_id)`、`cb_permit.record_success()`，将 `lease` 挂入流式 body 生命周期，返回响应；
     - 若发生传输层失败（`TransportError`）：
       - 上报 `sp.record_outlier_failure(target.instance_id)`；
       - 检查 `should_retry`（连接/发送层错误在幂等 + Normal 条件下允许换实例重试）：满足则 `excluded.insert(target.instance_id)` 继续下一轮；否则上报 `cb_permit.record_failure()`，返回 `Err(ProxyError::Upstream(...))`；
     - 若发生插件任务 `panic`：直接置插件 `Failed` 并返回 `Err(ProxyError::PluginFailed)`（不重试，不误伤上游健康状态）。

> 注意：`RateLimitLease` 的 `OwnedSemaphorePermit` 只有在最终确定返回某个响应时才转交该响应的 `TimeoutControl`；重试中间轮丢弃的失败响应不提前释放 `lease`，保证整个请求（含重试过程）始终只占 1 个并发名额，结束时精确归还。

---

### 4.6 `velox-mesh/src/config.rs` 完整结构、ENV 与校验

#### 4.6.1 新增/扩展结构体

- `RegistryConfig` 扩展：
  ```rust
  pub struct RegistryConfig {
      pub endpoint: String,
      pub poll_secs: u64,
      pub discovery_mode: DiscoveryMode,   // Default::Watch ("watch" | "poll")
      pub watch_timeout_secs: u64,         // 默认 30，合法 1..=300
      pub watch_backoff_base_ms: u64,      // 默认 500，合法 >= 50
      pub watch_backoff_max_ms: u64,       // 默认 8000，合法 >= base
  }
  ```
- `LoadBalancerConfig`（默认 `RoundRobin`）：
  ```rust
  #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
  #[serde(rename_all = "snake_case")]
  pub enum LoadBalancerStrategy {
      #[default]
      RoundRobin,
      LeastConnections,
      WeightedRoundRobin,
  }
  ```
- `ProtectionConfig`：
  ```rust
  #[derive(Debug, Clone, Default, Deserialize)]
  #[serde(default)]
  pub struct ProtectionConfig {
      pub default: ServiceProtectionConfig,
      pub services: BTreeMap<String, ServiceProtectionOverride>,
  }
  ```
  其中 `ServiceProtectionOverride` 各子节与字段均为 `Option<...>`，合并时“显式字段覆盖 `default`，缺省字段继承 `default`”。

#### 4.6.2 环境变量覆盖约定（`VELOX_MESH__*`）

- `[registry]`：`VELOX_MESH__REGISTRY__DISCOVERY_MODE`、`VELOX_MESH__REGISTRY__WATCH_TIMEOUT_SECS`、`VELOX_MESH__REGISTRY__WATCH_BACKOFF_BASE_MS`、`VELOX_MESH__REGISTRY__WATCH_BACKOFF_MAX_MS`；
- `[load_balancer]`：`VELOX_MESH__LOAD_BALANCER__STRATEGY`；
- `[protection.default.*]`：遵循双下划线分层，如 `VELOX_MESH__PROTECTION__DEFAULT__RATE_LIMIT__ENABLED`、`VELOX_MESH__PROTECTION__DEFAULT__CIRCUIT_BREAKER__ENABLED`、`VELOX_MESH__PROTECTION__DEFAULT__OUTLIER_DETECTION__ENABLED`、`VELOX_MESH__PROTECTION__DEFAULT__RETRY__ENABLED` 及对应数值项。

#### 4.6.3 启动期 fail-fast 校验规则

| 校验项 | 合法域 / 条件 | 失败处理 |
|--------|---------------|----------|
| `registry.watch_timeout_secs` | `1..=300` | 启动报错含字段名与实际值 |
| `registry.watch_backoff_base_ms` / `max_ms` | `base >= 50` 且 `max >= base` | 启动报错 |
| `registry.poll_secs` | `>= 1` | 启动报错 |
| `rate_limit`（当 `enabled = true`） | `qps > 0 \|\| max_concurrent > 0` | 启动报错 |
| `circuit_breaker` | `window_secs ∈ 1..=300`、`min_requests >= 1`、`failure_rate_threshold ∈ (0.0, 1.0]`、`open_duration_secs >= 1`、`half_open_max_probes >= 1` | 启动报错 |
| `outlier_detection` | `consecutive_failures >= 1`、`base_ejection_secs >= 1`、`max_ejection_secs >= base_ejection_secs`、`max_ejection_percent <= 100` | 启动报错 |
| `retry` | `max_retries <= 5`、`retryable_methods` 每项为合法 HTTP Method、`retryable_statuses` 每项在 `500..=599`、`budget_ratio ∈ (0.0, 1.0]` | 启动报错 |

---

### 4.7 管理面 API 终稿（`velox-mesh/src/api.rs`，`:8101`）

1. **`GET /api/v1/mesh/status`**（向后兼容增量扩展）：
   ```json
   {
     "version": "0.1.0",
     "uptime_secs": 120,
     "registry_endpoint": "http://127.0.0.1:8300",
     "snapshot_age_secs": 2,
     "service_count": 2,
     "instance_count": 4,
     "discovery_mode": "watch",
     "watch_state": "connected",
     "watch_index": 18
   }
   ```
2. **`GET /api/v1/mesh/protection`**（新增，200 JSON）：
   ```json
   {
     "default_lb_strategy": "round_robin",
     "services": [
       {
         "service": "order-service",
         "lb_strategy": "least_connections",
         "circuit_breaker": {
           "enabled": true,
           "state": "closed",
           "window_requests": 142,
           "window_failures": 3,
           "failure_rate": 0.021,
           "open_remaining_secs": 0,
           "rejected_total": 0
         },
         "rate_limit": {
           "enabled": true,
           "qps": 100,
           "burst": 100,
           "max_concurrent": 50,
           "inflight": 4,
           "rejected_total": 12
         },
         "retry": {
           "enabled": true,
           "retries_total": 5,
           "budget_exhausted_total": 0
         },
         "ejected_instances": [
           {
             "instance_id": "550e8400-e29b-41d4-a716-446655440000",
             "consecutive_failures": 0,
             "ejection_count": 1,
             "remaining_secs": 24
           }
         ]
       }
     ]
   }
   ```
3. **`POST /api/v1/mesh/protection/{service}/reset`**（新增，幂等 200 JSON）：
   ```json
   {
     "service": "order-service",
     "existed": true,
     "circuit_reset": true,
     "cleared_ejected_instances": 1
   }
   ```

---

### 4.8 `velox-mesh/src/main.rs` 装配与关停顺序

1. 构造 3 个语义清晰的 HTTP client（均来自既有 `reqwest`，零新增依赖）：
   - `control_http`：`connect_timeout = 3s`, `timeout = 5s`（用于 `poll` 模式与首拉兜底）；
   - `watch_http`：`connect_timeout = 3s`, `timeout = cfg.registry.watch_timeout_secs + 10s`（用于 `watch` 长轮询，防止 5s 误掐断）；
   - `proxy_http`：既有数据面 client 参数原样不动。
2. 创建 `Discovery` 与 `ProtectionManager`，注册快照清理回调 `discovery.set_snapshot_hook(...)`；
3. 按 `cfg.registry.discovery_mode` 启动后台任务：
   - `Watch`：先尝试一次非阻塞/短超时 `refresh()` 或直接由 `run_watcher` 首轮拉取（建议 `run_watcher` 启动即刻发起无 `index` 首拉，并在 `main.rs` 等待首拉结果至多 3s 再开接客，失败同样不阻断启动、走降级重试）；
   - `Poll`：完全沿用既有 `refresh()` + `run_poller`。
4. 收到 `ctrl_c` 后广播 `shutdown_tx.send(true)`，依次等待发现任务（`watcher`/`poller`）、`inbound`、`admin` 全部退出，最后释放 `_log_guard`。

---

## 5. 风险与应对

| 风险 | 影响 | 缓解措施 |
|------|------|----------|
| `watch_http` 沿用旧 5s 超时导致长轮询每 5s 误报降级 | 日志刷屏 + 误显 `degraded` | §4.8 显式拆分 `watch_http`，超时 = `watch_timeout_secs + 10s` |
| `watch` 返回含 `healthy: false` 实例被直接导入快照 | 转发打到失联实例 | §4.4.3 强制过滤 `i.healthy == true`，与 `refresh()` 一致并设专门测试用例 |
| 流式请求提前断连导致并发许可或 `in-flight` 泄漏 | 长期运行服务假死/限流饿死 | `TimeoutControl` 持有 `OwnedSemaphorePermit` + `InflightGuard`，利用 Rust RAII 在 `Drop` 时确定性回收 |
| `HalfOpen` 探针请求被客户端取消导致永久卡在 `HalfOpen` | 熔断器无法恢复 | §4.2.4 `CbPermit::drop` 兜底递减 `in_flight_probes` |
| 全量实例短时波动触发 Outlier 全摘 | 自我拒绝服务 | §4.2.5 `max_ejection_percent` Panic 阈值兜底，至少保留可用候选 |
| 单测依赖 `sleep` 引发 CI 偶发失败（吸取既有教训） | 流水线抖动 | 全保护状态机注入 `Clock` trait，单测用 `MockClock` 确定性推进时间 |

---

## 6. 交付与文档同步顺序

1. **文档先行**：评审确认 `velox-mono/docs/adr/0008-mesh-resilience-and-watch.md`、`01-requirements.md`、`02-architecture.md`、`03-test-cases.md` 后，先同步更新 `velox-mono/docs/subsystems.md` 与 `velox-mono/docs/architecture.md` §3.3；
2. **分步实现**：`config.rs` → `protection/*`（含 `MockClock` 单测）→ `stream.rs` → `discovery.rs`（watch + LB）→ `proxy.rs` → `api.rs` / `lib.rs` / `main.rs`；
3. **测试与门槛**：补齐 `velox-mesh/tests/protection.rs` 与 `e2e_isolated.rs` 新增用例，仓库根执行四条 cargo 门槛命令 + `velox-demo/scripts/acceptance.sh` 全绿。
