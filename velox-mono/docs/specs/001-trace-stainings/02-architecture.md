# 架构设计：服务调用链路探测染色（trace staining）

> 变更身份：CHANGE_ID=001-trace-stainings | TRACK=brd | 风险档=Standard（GATE1 终审确认）| DOMAIN_ID=001-call-chain-tracing | 路径变体=完整（BRD × Standard）
> 上游工件：01-requirements.md（冻结，GATE1 PASS）· 01-requirements-review.md（观察项 N-1~N-4）
> 侦察基线：构建根（仓库根）develop @ `c7a953c` 一带，本工序只读探查代码、零改动。
> 文档路径约定：遵循宪章 §VIII，本文一律使用项目相对路径。
> 返工修订记录：2026-12-03，GATE2 F-2（第 1 轮）——§4.4 事件序号对齐五事件序列、§4.5 `install_snapshot` 签名笔误（`Arc::Snapshot` → `Arc<Snapshot>`）；均为文字修订，设计决策不变。

---

## 1. 需求引用（FR/AC 编号映射）

逐 FR 实现落点（详设见 §4）：

| FR | 摘要 | 实现落点 |
| --- | --- | --- |
| FR-1 | 数据面请求头 `X-Velox-Trace-Probe: 1` 进入探测模式；非触发值零变化 | `velox-mesh/src/proxy.rs`：`forward()` 入口探测分支（唯一截断点） |
| FR-2 | 四步链路模拟、第 5 步截断、上游零请求 | 新模块 `velox-mesh/src/probe.rs`：`run_probe()`；`velox-mesh/src/discovery.rs`：`peek()` |
| FR-3 | 结构化 JSON 报告（probe_id/result/steps/request） | `probe.rs` 报告类型（schema 见 §4.3，本文件定稿） |
| FR-4 | 每步一条带固定关键字 `[vx-probe]` + probe_id 的 INFO 日志 | `probe.rs` 事件发射（单点保证）；velox-common log 组件落盘（零改动） |
| FR-5 | warn 默认下响应报告兜底 + 调级后日志可见 | FR-3 响应通道天然兜底；文档说明调级方式（README 文案要点见 §4.7） |
| FR-6 | 零副作用：不推进 LB 游标、不改共享状态、零控制面调用 | `discovery.rs::peek()` 只读预览（读游标不推进，Q5）；探测仅消费本地快照 |
| FR-7 | 异常/降级链路照常探测（no_such_service / no_healthy_instance / 快照年龄） | `peek()` 区分两态（GATE1 观察项 N-2 消化）；`snapshot_age_secs` 上报 |

AC 与测试落位映射（详设见 §6）：

| AC | 验证层 | 落位 |
| --- | --- | --- |
| AC-1 链路模拟 + 上游零请求 | 集成测试（权威） | `velox-mesh/tests/probe.rs`（假上游计数器） |
| AC-2 染色日志可还原 | 单测（scoped subscriber 捕获）+ e2e（真实日志文件 grep） | `velox-mesh/src/probe.rs` 单测；`velox-demo/scripts/acceptance.sh` 探测段 |
| AC-3 双通道可见性 | 集成测试（响应完整性）+ 文档检查项 | `tests/probe.rs`；README 文案检查（DA 交付） |
| AC-4 非探测请求零变化 | 集成测试（回归） | `velox-mesh/tests/proxy_compat.rs` |
| AC-5 LB 游标不受扰动 | 集成测试 + e2e | `tests/probe.rs`（≥2 实例注入）；acceptance.sh 轮询序列对照（呼应 N-1） |
| AC-6 异常链路两态 | 集成测试 | `tests/probe.rs` |
| AC-7 降级场景 | 集成测试（注入带年龄快照）+ e2e（registry 停机段） | `tests/probe.rs`；acceptance.sh 可选段 |
| AC-8 性能与兼容回归 | 集成测试计时断言 + `cargo test --workspace` | `tests/probe.rs`（NFR-1 口径见 §6.4）；全量回归走既有 CI 门槛 |

## 2. 现状分析（相关模块与既有模式）

### 2.1 velox-mesh 现有结构与热路径

- `velox-mesh/src/main.rs`：`MeshState { discovery: Arc<Discovery>, http: reqwest::Client, started_at: Instant }`；双 server（数据面 0.0.0.0:8100 / 管理面 127.0.0.1:8101）经 `watch` 广播优雅关停；main 只装配。
- `velox-mesh/src/api.rs`：`inbound_router` 以 `any(proxy::proxy_root)` / `any(proxy::proxy_rest)` 注册 `/proxy/{service}` 与 `/proxy/{service}/{*rest}`（任意 HTTP method，天然满足 E-6）；`admin_router` 提供 `/api/v1/mesh/routes|status`。
- `velox-mesh/src/proxy.rs`：转发核心 `forward()` = `discovery.pick(&service)` → 拼目标 URL（`base_url + rest 规整 + query`）→ 复制非 hop-by-hop 请求头 → reqwest 发送 → 响应头同规则过滤透传。`is_hop_by_hop()` 已存在可复用。`ProxyError`（thiserror + IntoResponse）仅 `NoInstance`/`Upstream` 两态。
- `velox-mesh/src/discovery.rs`：`Snapshot { services: BTreeMap<String, Vec<Endpoint>>, fetched_at: Option<Instant> }`，经 `RwLock<Arc<Snapshot>>` 短暂替换、热路径 `snapshot()` 返回 Arc 克隆（E-9 原子视图语义现成）；轮询游标 `next: AtomicUsize`，`pick()` 用 `fetch_add` 推进；`Snapshot::age_secs()` 已存在；`run_poller` 后台刷新（registry 不可达沿用旧快照的降级语义现成，支撑 E-3/FR-7）。既有单测验证空快照返回 None 与轮询循环。
- 关键缺口（GATE1 观察项 N-2）：`pick()` 把"服务不存在"与"实例列表为空"合并返回 `None`，无法区分 AC-6 要求的 `no_such_service` / `no_healthy_instance` 两态。
- **velox-mesh 无 `tests/` 目录**——本 feature 的集成套件将是该 crate 首个集成测试（落位方案见 §6.2）。

### 2.2 既有模式与可复用资产

- 日志：五运行时统一走 `velox_common::init`（文件 + stdout 双落点；3×200 MiB 轮转、单事件 64 KiB 截断；默认 warn，`RUST_LOG=info` / `VELOX_MESH__LOG__LEVEL=info` 调级）。探测日志只是新增 tracing 事件源，**组件零改动**（E-10 由既有轮转兜底）。
- 集成测试范本：`velox-registry/tests/common/mod.rs`（TestApp 装配 + `tower::ServiceExt::oneshot` + UUID 隔离临时目录）、`velox-config/tests/api.rs`；dev-dependencies 引 `tower.workspace = true`（workspace 已含 util feature）。
- 依赖：`uuid`（v4 + serde）已在根 `[workspace.dependencies]` 且 `velox-mesh/Cargo.toml` 已引用——**本 feature 零新增 workspace 依赖**；唯一依赖面变化是 velox-mesh 新增 `[dev-dependencies] tower.workspace = true`（引用既有 workspace 条目，非新增声明）。
- e2e：`velox-demo/scripts/acceptance.sh`（curl + jq 断言，§4.5 转发一致性、§4.6 扩容轮询 LB 已有轮询序列断言手法可复用；服务以 `VELOX_<CRATE>__LOG__DIR` 指向验收临时目录，mesh 当前以默认 warn 级启动）。
- demo-provider `GET /api/v1/greeting/{name}` 返回 `instance_id`，可作轮询序列观察口；provider **无逐请求日志/计数端点**（请求路径仅 debug 级配置刷新日志），决定 e2e"上游零请求"的断言分工（§6.5）。
- 测试日志捕获：`tracing-subscriber` workspace 条目含 `fmt`（默认 feature）+ `env-filter` + `registry`，支持 `fmt().with_writer(...)` 自定义 writer + `tracing::subscriber::with_default` 线程内 scoped 捕获——单测断言染色日志无需引入新依赖、不落盘。

## 3. 方案总览

### 3.1 一句话方案

在 `forward()` 入口以请求头检测进入探测分支：新增领域模块 `velox-mesh/src/probe.rs` 同步执行"路由匹配 → 快照 peek → 轮询预览选例 → 目标 URL 构造"四步模拟（只读、零上游请求、零控制面调用），每步发一条带编译期常量 `[vx-probe]` 前缀 + `probe_id` 的 INFO 事件，末尾补一条 `probe_complete` 收束事件，并以 200 + JSON 报告响应调用方。

### 3.2 数据流（探测模式 vs 普通模式）

```mermaid
flowchart TD
    A[调用方 GET /proxy/{service}/...] --> B{forward 入口:<br/>X-Velox-Trace-Probe == 1 ?}
    B -- 否/缺失/非1 --> C[既有转发语义（零变化）<br/>pick → 拼URL → 转发上游]
    C --> C1[上游收到真实请求<br/>业务响应透传]
    B -- 是 --> D[probe::run_probe 同步四步模拟]
    D --> D1["step1 route_match<br/>解析 service / 记录 method+path"]
    D1 --> D2["step2 service_discovery<br/>discovery.peek(): found? healthy_instances? 快照年龄"]
    D2 -- "服务不存在 / 无健康实例" --> DX["result=no_such_service | no_healthy_instance<br/>steps 终止于发现步"]
    D2 -- 有健康实例 --> D3["step3 load_balance<br/>读游标预览（不推进 fetch_add）"]
    D3 --> D4["step4 target_url<br/>build_target_url（与转发共用同一 helper）"]
    D4 --> E
    DX --> E["probe_complete 收束事件 + 200 JSON 报告<br/>（不触达上游/registry/config）"]
```

普通转发路径代码结构不变；探测路径在 `forward()` 第一分支短路返回，**不触碰**既有转发代码（除提取一个共享 URL 构造 helper，见 §4.2）。

### 3.3 语义要点（与 01 边界逐点对齐）

- **转发前截断**：探测分支在 `pick()` 之前分流，第 5 步（reqwest 发送）代码在探测路径上不可达——上游请求数增量恒为 0（结构性保证，非约定式保证）。
- **只读预览（Q5/N-2）**：`peek()` 读 `next.load()` 计算选中实例、**不** `fetch_add`；探测不写任何共享状态；快照经 `Arc` 克隆取得 E-9 要求的原子一致视图。
- **探测头不下传**：探测路径零上游请求，标记头天然不会到达上游；对**非触发值**（`0`、其他任意值）保持既有透传语义不变（AC-4 行为零变化，见 §7 取舍 A-6）。
- **报告优先（Q4）**：探测响应恒为 HTTP 200 + JSON 报告，`result` 字段承载 `ok / no_such_service / no_healthy_instance`；不产生 5xx，不进入 `ProxyError` 错误路径。
- **生命周期**：探测为请求域内同步计算（Arc 读 + BTreeMap 查找 + 字符串构造），**无后台任务、无新锁、无新关停通道**——现有 `watch` + graceful shutdown 机制零改动即满足"优雅退出"规范。

## 4. 模块与接口设计

### 4.1 模块划分与改动面

| 文件 | 改动 | 职责 |
| --- | --- | --- |
| `velox-mesh/src/probe.rs` | **新增**（领域模块） | 探测常量、报告类型、`run_probe()` 四步模拟、染色事件发射、单测 |
| `velox-mesh/src/proxy.rs` | 小改 | `forward()` 顶部探测分支；提取 `build_target_url()` 共享 helper；`original_path()` 推导 |
| `velox-mesh/src/discovery.rs` | 中改 | 新增 `PeekOutcome` + `peek()`；`#[doc(hidden)] install_snapshot()` 测试缝；单测补充 |
| `velox-mesh/src/main.rs` | 一行 | `mod probe;` 声明 |
| `velox-mesh/src/api.rs` / `config.rs` | **零改动** | 数据面路由复用；Q6 裁决不新增配置 |
| `velox-mesh/Cargo.toml` | dev-dep | `[dev-dependencies] tower.workspace = true`（集成测试 oneshot 用） |
| `velox-mesh/tests/` | **新增** | 首个 mesh 集成套件（`common/mod.rs` + `probe.rs` + `proxy_compat.rs`） |
| `velox-demo/scripts/acceptance.sh` | 增段 | 探测 e2e 段 + mesh 以 info 级启动（仅验收环境） |
| `velox-mesh/README.md` | 增章 | 探测使用说明（文案要点见 §4.7，DA 交付） |
| `velox-mono/docs/subsystems.md` | 一行 | mesh API 概览补探测说明（内容按 §4.7 要点，随 docs 收口） |

registry / config / velox-common / demo 业务代码：**零改动**。

### 4.2 proxy.rs：探测分支（FR-1 截断点）

```rust
// —— 常量（Q1：编译期定值，不随配置变化）——
/// 探测标记头（FR-1 建议默认）；HeaderName::from_static 构造，小写
pub(crate) const PROBE_HEADER: &str = "x-velox-trace-probe";
/// 触发值：仅 "1" 触发（FR-1）；HTTP 解析层已折叠首尾空白，此处精确比较
pub(crate) const PROBE_TRIGGER_VALUE: &str = "1";
/// 染色关键字（FR-4/Q1）：日志行文本固定前缀，grep 手册稳定
pub const PROBE_LOG_KEYWORD: &str = "[vx-probe]";

/// 是否为探测请求：头存在且值精确等于 "1"（E-5：缺失/为 0/其他值一律按普通转发）
pub(crate) fn is_probe_request(headers: &HeaderMap) -> bool;

/// 由 rest 片段与 query 构造上游目标 URL。
/// 提取自既有 forward() 内联逻辑，forward 与 probe step4 共用，
/// 保证「报告 URL == 真实转发 URL」单一事实源（E-8 同口径解析）。
pub(crate) fn build_target_url(target_base: &str, rest: &str, query: Option<&str>) -> String;

/// 原始入口路径推导："/proxy/{service}"（无尾路径）或 "/proxy/{service}/{rest}"（含前缀，不含 query）
pub(crate) fn original_path(service: &str, rest: &str) -> String;
```

`forward()` 首部插入（其余逐行不动）：

```rust
async fn forward(state: Arc<MeshState>, service: String, rest: String, method: Method,
                 headers: HeaderMap, query: Option<String>, body: Bytes) -> Result<Response, ProxyError> {
    if is_probe_request(&headers) {
        let report = probe::run_probe(&state, &service, &rest, &method, &headers, query.as_deref());
        return Ok((StatusCode::OK, Json(report)).into_response());   // Q4：恒 200 + 报告
    }
    // ……以下既有转发逻辑原样保留（target URL 改经 build_target_url 构造）……
}
```

> 两处入口 `proxy_root`/`proxy_rest` 都汇入 `forward()`，探测检测单点覆盖任意 method（E-6）与两种路径形态；请求体 `body` 在探测路径上被直接丢弃（不读不改不转发）。

### 4.3 probe.rs：报告类型（FR-3 schema 定稿，供 TA-D v1 对齐）

```rust
use serde::Serialize;
use uuid::Uuid;

#[derive(Debug, Serialize)]
pub struct ProbeReport {
    /// uuid v4（workspace 已有依赖），一次探测全程唯一
    pub probe_id: Uuid,
    /// ok | no_such_service | no_healthy_instance（serde snake_case）
    pub result: ProbeResult,
    /// 所用快照年龄（秒）；None = 快照从未成功拉取（E-4）→ JSON null
    pub snapshot_age_secs: Option<u64>,
    pub request: ProbeRequest,
    /// 链路步骤数组：成功 4 步；异常 2 步（终止于 service_discovery，AC-6）
    pub steps: Vec<ProbeStep>,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProbeResult { Ok, NoSuchService, NoHealthyInstance }

#[derive(Debug, Serialize)]
pub struct ProbeRequest {
    pub method: String,
    /// 原始完整路径（含 /proxy/{service} 前缀，不含 query）
    pub path: String,
    /// 原样呈现（Q8；内网调试定位）
    pub query: Option<String>,
    /// 将被转发的请求头**名**列表（过滤 hop-by-hop，与转发同口径）。
    /// v1 只记名永不记值（NFR-4：authorization/proxy-authorization/cookie 类只记名不记值，
    /// 本设计对所有头一律不记值，敏感面为零）
    pub forwarded_header_names: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum ProbeStep {
    RouteMatch  { service: String, method: String, sub_path: String },
    ServiceDiscovery { found: bool, healthy_instances: usize },
    LoadBalance { strategy: &'static str, preview: bool, selected: SelectedInstance },
    TargetUrl   { url: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct SelectedInstance { pub instance_id: Uuid, pub address: String, pub port: u16 }
```

报告 JSON 示例（成功 / 两类异常）：

```json
// result=ok（steps 恒 4 条）
{ "probe_id": "0b9e…", "result": "ok", "snapshot_age_secs": 3,
  "request": { "method": "GET", "path": "/proxy/demo-provider/api/v1/greeting/velox",
               "query": null, "forwarded_header_names": ["accept", "user-agent"] },
  "steps": [
    { "step": "route_match", "service": "demo-provider", "method": "GET", "sub_path": "/api/v1/greeting/velox" },
    { "step": "service_discovery", "found": true, "healthy_instances": 1 },
    { "step": "load_balance", "strategy": "round_robin", "preview": true,
      "selected": { "instance_id": "…", "address": "127.0.0.1", "port": 9000 } },
    { "step": "target_url", "url": "http://127.0.0.1:9000/api/v1/greeting/velox" } ] }

// result=no_such_service（E-1/E-4：快照中无该服务名；steps 终止于发现步）
{ …, "result": "no_such_service", "snapshot_age_secs": null,
  "steps": [ { "step": "route_match", … }, { "step": "service_discovery", "found": false, "healthy_instances": 0 } ] }

// result=no_healthy_instance（E-2：服务存在但实例全被 TTL 剔除）
{ …, "result": "no_healthy_instance",
  "steps": [ { "step": "route_match", … }, { "step": "service_discovery", "found": true, "healthy_instances": 0 } ] }
```

schema 纪律：v0.x 内字段只增不删（宪章 §VI）；`snapshot_age_secs` 提升至报告顶层使 AC-7 断言不依赖步骤数组下标。

### 4.4 probe.rs：`run_probe()` 主流程

```rust
/// 同步执行四步链路模拟并发射染色事件；无 await、无锁写、无网络调用。
/// NFR-4：全程禁 unwrap()/expect()（快照访问复用 snapshot() 的 Arc 克隆，无锁操作代码）。
pub fn run_probe(
    state: &MeshState,
    service: &str,
    rest: &str,
    method: &Method,
    headers: &HeaderMap,
    query: Option<&str>,
) -> ProbeReport {
    let probe_id = Uuid::new_v4();
    let path = crate::proxy::original_path(service, rest);   // pub(crate) 可见
    // step1 route_match（事件 ①）
    // step2 service_discovery（事件 ②）：
    let peek = state.discovery.peek(service);
    //   peek.snapshot.age_secs() → 报告顶层 snapshot_age_secs
    //   !peek.found → result=NoSuchService；found && peek.healthy_instances == 0 → NoHealthyInstance
    //   两类异常：发射发现步事件（found / healthy_instances 事实）+ probe_complete，直接返回（步骤即 2 条）
    // step3 load_balance：preview 选中实例 = peek.selected（事件 ③）
    // step4 target_url：build_target_url(&selected.base_url(), rest, query)（事件 ④）
    // probe_complete 收束事件（result / 步数 / elapsed_us）（事件 ⑤）
    // 返回 ProbeReport（事件发射与报告构造同源，杜绝"日志与报告不一致"）
}
```

注意：成功探测恒发射 5 条事件，序号与顺序为 ①route_match → ②service_discovery → ③load_balance → ④target_url → ⑤probe_complete，与 §4.6 通道说明及 §6.3 单测断言一致（异常探测为 ①②⑤ 共 3 条）；`run_probe` 需要 `proxy::original_path`/`build_target_url` 为 `pub(crate)`；`probe.rs` 与 `proxy.rs` 互为 crate 内依赖（`crate::proxy::…`），方向为 probe → proxy 的纯函数复用，无环。

### 4.5 discovery.rs：`peek()`（FR-6 / Q5 / N-2 核心新增）

```rust
/// 只读探测结果：区分「服务不存在」与「存在但无健康实例」（GATE1 N-2）。
pub struct PeekOutcome {
    /// 探测时刻快照的原子视图（E-9：后续步骤全部使用该份 Arc，不受并发刷新影响）
    pub snapshot: Arc<Snapshot>,
    pub found: bool,
    pub healthy_instances: usize,
    /// 预览选中实例；Some 当且仅当 healthy_instances > 0
    pub selected: Option<Endpoint>,
}

impl Discovery {
    /// 只读预览：不推进轮询游标（Q5/FR-6/AC-5）。
    /// 实现仅用 self.snapshot()（Arc 克隆）与 self.next.load(Relaxed)，
    /// 不写任何状态、不触碰锁写路径；idx 公式与 pick() 一致（load 替代 fetch_add）。
    pub fn peek(&self, service: &str) -> PeekOutcome;

    /// 仅测试缝（§6.2）：直接注入快照，集成测试无需起真实 registry。
    /// #[doc(hidden)]；不进入任何生产请求路径。
    #[doc(hidden)]
    pub fn install_snapshot(&self, snapshot: Arc<Snapshot>);
}
```

并发语义（诚实声明）：并发真实流量会在探测间隙推进游标，因此 `preview: true` 的选中实例是"探测时刻将选中者"的 advisory 快照，不承诺等于并发环境下的下一次真实选择；单探测内部（快照 + 游标读取）自洽，满足 E-9"报告反映其中一次一致的选择"。探测/转发与 peek 的并发安全性由现有 `AtomicUsize`/`RwLock<Arc>` 语义保证，无新互斥（E-7）。

### 4.6 染色日志通道（FR-4 / FR-5 / NFR-3）

- **单点发射**：`run_probe()` 内逐步 `tracing::info!`，事件与报告步骤同源构造——日志还原与报告结论由构造保证一致。
- **行文格式**：message 以固定常量开头（`[vx-probe] route_match` / `… service_discovery` / `… load_balance` / `… target_url` / `… probe_complete`），关键字在日志行文本中（NFR-3，纯文本工具可用）；`[vx-probe]` 为编译期 `pub const`，不可配置（Q1）。
- **结构化字段**：每条事件均带 `probe_id`（Display），另带步骤事实字段（如 `service`、`found`、`healthy_instances`、`instance_id`、`address`、`port`、`url`、收束条带 `result`/`steps`/`elapsed_us`）——符合 development.md §3.4"结构化字段优先于拼接"。
- **级别**：INFO（`tracing::info!`）；默认 warn 下静默，`RUST_LOG=info` 或 `VELOX_MESH__LOG__LEVEL=info` 调级可见（FR-5；不破坏"WARN=可恢复异常"级别语义，Q3）。
- **收束事件**：除步骤事件外加一条 `probe_complete`（成功探测共 5 条，异常探测 3 条）。理由：TA v0 草案 FC-2/TC-02 以"链路收束段"为独立判定段；AC-2 的"≥4 条"断言不受影响（5 ≥ 4）。
- **落盘**：全部经 velox-common log 组件既有 dispatch（文件 + stdout），**零组件改动、不自实现文件日志**（E-10 由 3×200 MiB 轮转兜底；探测单事件远小于 64 KiB 截断阈值）。
- **消费手册（grep 注意）**：`[vx-probe]` 含正则元字符 `[]`，验收/文档统一用 `grep -F "[vx-probe]" logs/velox-mesh.log`（固定串），再用 `grep -F "<probe_id>"` 过滤同一探测；该用法写入 README 与 acceptance.sh。

### 4.7 文档与 API 面（Q2/Q6 裁决下的"零新增"说明）

- **API**：无新管理面端点（Q2 采用数据面头触发）；探测响应为数据面既有路径上的 opt-in 新响应契约，`/api/v1/` 前缀与错误响应规范不涉及（探测不走错误路径）；既有 `ProxyError` 契约零变化。
- **配置**：v1 零新增配置项（Q6 YAGNI）：触发靠请求头、关键字为编译期常量、无开关、无采样；若后续裁决需开关，按规范补 `[trace]` 节并给默认值（复评注记见 §9）。
- **velox-mesh/README.md 新章节要点**（DA 交付，AC-3 文档检查项）：① 触发头与触发值；② 关键字 `[vx-probe]` 与 `grep -F` 用法、probe_id 过滤；③ 调级方式（`RUST_LOG=info` / `VELOX_MESH__LOG__LEVEL=info`，须重启）；④ 默认 warn 下响应报告即完整结论（双通道语义）；⑤ 敏感边界：探测暴露内部拓扑（与管理面 routes 同级）、URL query 原样呈现（N-3：提示 query 可能含 token 类敏感参数，内网调试定位、脱敏列范围外）、请求头只记名不记值；⑥ 明确"非触发值的探测头会随普通转发下传上游"属既有透传语义（该头仅对 mesh 有意义）。
- **subsystems.md**：mesh「API 概览」表补一行 `ANY /proxy/{service}/*（携带 X-Velox-Trace-Probe: 1 → 链路探测报告）`；不改"做/不做"边界（反向代理职责的自然延伸，无需 ADR，与 GATE1 §4 一致）。

### 4.8 错误处理与退出路径

- 探测路径**不产生** `ProxyError`：快照缺失/无实例是报告内的 `result` 值而非错误（Q4）；`run_probe` 为纯内存计算，无 io::Result 传播面。
- NFR-4：新增代码禁 `unwrap()/expect()`——`peek()` 只调 `snapshot()`（既有 Arc 克隆）与 `next.load()`，无锁操作代码；`install_snapshot` 为 `#[doc(hidden)]` 测试缝，允许 `expect` 带信息（非请求路径，与既有 discovery 单测同惯例）。
- 无后台任务、无新 spawn：现有 `run_poller` / 双 server 的 `watch` 优雅退出机制零改动；探测请求随 axum graceful shutdown 的在途排空自然结束。

## 5. 数据模型与迁移

- **无存储**：探测即用即走，不落盘、不入库、无 SQLite/快照文件变更（ Strict 信号排除已由 01 §9 证实）。
- **API 数据模型**：`ProbeReport` 及子类型（§4.3）即本 feature 的唯一"数据模型"，serde 序列化契约遵循 snake_case；v0.x 字段只增不删。
- **迁移**：无存量数据；无行为迁移（默认路径零变化由 AC-4 守护）。
- **状态迁移**：无新增共享状态/计数器；`Discovery` 仅增方法不改字段。

## 6. 测试策略建议（供 DA/TA 参考与对齐）

### 6.1 分层

| 层 | 落位 | 覆盖 |
| --- | --- | --- |
| 单元（同文件 `#[cfg(test)]`） | `probe.rs`、`discovery.rs` | run_probe 四步模拟与两类异常结果（注入快照）；peek 两态区分与游标不推进；**染色日志捕获断言**（scoped subscriber，AC-2 权威自动化）；报告 serde 契约（snake_case/tag） |
| 集成（`velox-mesh/tests/`，首个 mesh 集成套件） | `common/mod.rs` + `probe.rs` + `proxy_compat.rs` | AC-1/3/4/5/6/7/8（router 装配 + oneshot + 假上游计数器，不占固定端口） |
| e2e（velox-demo） | `velox-demo/scripts/acceptance.sh` 探测段 | AC-1（响应面）/AC-2（真实日志文件）/AC-5（轮询序列）/AC-6（no_such_service）/AC-3 文档检查项 |
| 终验（TA-F） | 既有命令 + acceptance.sh | 四命令全绿 + T2 全量回归 + T3 e2e（NFR-2） |

### 6.2 mesh 集成套件落位方案（针对"现无 tests/"缺口）

```text
velox-mesh/tests/
├── common/mod.rs        # 夹具：make_state(instances) —— Discovery::new + install_snapshot 注入；
│                        #           fake_upstream() —— axum Router + TcpListener::bind("127.0.0.1:0")，
│                        #           Arc<AtomicUsize> 请求计数，返回 (base_url, 计数 handle)；
│                        #           get()/send() 请求构造器（tower::ServiceExt::oneshot）
├── probe.rs             # AC-1/5/6/7/8 用例组
└── proxy_compat.rs      # AC-4/E-5 回归组（不带带头/0/任意值 → 假上游计数+1、业务响应透传、
                         #   mesh 无染色关键字事件（scoped subscriber 断言无 [vx-probe]））
```

- 复用 registry 测试范本（oneshot、UUID 隔离）；`Cargo.toml` 增 `[dev-dependencies] tower.workspace = true`。
- 假上游仅在 AC-4/AC-1 对照用例需要（探测路径根本不发请求，AC-1 的"计数增量=0"以"计数恒 0"断言）。
- 日志文件断言**不进**集成测试（避免 velox_common init 副作用），由单测 scoped 捕获 + e2e 真实文件双层承担。

### 6.3 单测关键断言清单

- 染色捕获（AC-2）：`Arc<Mutex<Vec<u8>>>` 作 writer 建 `fmt()` subscriber，`tracing::subscriber::with_default` 内调 `run_probe`；断言：≥5 行含 `[vx-probe]`、全部行含同一 probe_id、顺序为 route_match→service_discovery→load_balance→target_url→probe_complete；异常探测为 3 行且无 load_balance/target_url。
- peek（AC-5/N-2）：2 实例注入后 `pick()→A`、`peek()×10 恒预览 B`、`pick()→B`（peek 若推进游标则第二次 pick 必错）；`peek("缺失服务")` found=false；注入空实例列表 found=true、healthy_instances=0。
- AC-7：注入 `fetched_at = Instant::now() - 7s` 快照 → `snapshot_age_secs >= 7`；`Snapshot::default()` → result=no_such_service 且 age=null、无 panic（E-4）。
- E-6：POST + body 探测 → method 记录正确、假上游计数 0；E-8：带 hop-by-hop 头 → 不进 `forwarded_header_names`；带 `authorization` 头 → 名在列表、**值不出现在任何序列化输出**（对报告 JSON 全文断言不含头值字符串）。

### 6.4 NFR-1 计时口径（AC-8）

- 集成测试内 `Instant::now()` 环绕 `oneshot`（进程内，无 socket 往返，属 mesh 处理耗时的保守测量）；样本 ≥100 次取 P99 ≤ 5 ms。
- 退化断言：先跑 N 次普通转发取 P99 基线，再"探测+普通"交替 N 次取 P99，退化 ≤ 10%。该断言对宿主负载敏感（CI 抖动风险）：样本量与单请求计算量极小（微秒级），建议实现按"基线与混跑各 3 轮取中位 P99"降噪；若 TA-E 在低配环境仍遇偶发超限，按环境敏感用例留痕重跑，不改阈值。

### 6.5 e2e 断言分工（demo 验收环境传导，01 §8）

- `acceptance.sh` 调整：启动 `velox-mesh` 时附加 `VELOX_MESH__LOG__LEVEL=info`（仅验收环境，使染色日志可断言；其余服务不变）。
- 新增探测段（建议置于 §4.6 轮询 LB 之后）：
  1. `curl -s -H "X-Velox-Trace-Probe: 1" $MESH_URL/proxy/demo-provider/api/v1/greeting/velox` → jq 断言 `.result=="ok"`、`.steps|length==4`、`.steps[3].url` 以 `http://127.0.0.1:900` 开头、`.probe_id` 非空、`.request.method=="GET"`（AC-1 响应面）；
  2. `grep -F "[vx-probe]" "$VELOX_LOG_DIR/velox-mesh.log"` 行数 ≥5，且 `grep -F "<probe_id>"` 全部命中（AC-2 真实文件、velox-common 落盘链路）；
  3. 探测不存在的服务 → HTTP 200 + `.result=="no_such_service"`（AC-6）；
  4. 轮询序列不受扰动：穿插 ≥10 次探测前后，各执行 §4.6 手法的 greeting `instance_id` 序列断言（复用既有轮询断言思路；呼应 N-1 的"≥2 实例"前提——4.6 段已完成扩容至 2 实例，时序上天然满足）。
- **"上游零请求"的权威断言在 mesh 集成测试**（假上游计数器，进程内可靠计数）；e2e 层以"LB 序列不变 + provider 无异常"间接佐证——demo-provider 无逐请求计数端点且 demo 业务代码零改造（01 §6 范围外），bash 层不引入额外假上游进程。此分工如实写入 acceptance.sh 注释与 TA 用例，避免双口径。

## 7. 备选方案与取舍

| # | 决策点 | 备选 | 结论与理由 |
| --- | --- | --- | --- |
| A-1 | 触发通道 | ① 数据面请求头（**选**）② 管理面 `POST /api/v1/mesh/probe` | Q2 已裁决数据面头；架构复评维持：头触发保留"探测这次调用"的天然上下文（method/path/query/headers 全部免传参），零新端点面、零配置；管理面方案需自定义请求体 schema 复刻上下文，复杂度更高且丢失同入口语义。 |
| A-2 | peek 游标语义 | ① 读游标预览 `load()`（**选**）② `fetch_add` 后回退 `fetch_sub` ③ 独立探测游标 | ① 零副作用、实现最小；② 在 add/sub 窗口内真实请求会被错误调度，违背 FR-6 精神且引入窗口竞态；③ 新增共享可变状态（违背"探测零状态"）。① 的代价是并发下 advisory 漂移，已在 §4.5 诚实声明并由 `preview: true` 字段显性化。**此为本 feature 关键取舍**：选"语义诚实 + 零扰动"，放弃"绝对还原下一次真实选择"（该承诺在并发环境下本就不可兑现）。 |
| A-3 | URL 构造归属 | ① 提取 `build_target_url` 共享（**选**）② probe.rs 复制一份实现 | ① 单一事实源，"报告 URL == 真实转发 URL"由构造保证；② 两处实现漂移会让报告失真（正是本 feature 要消除的问题类）。 |
| A-4 | 报告构造位置 | ① 新领域模块 probe.rs（**选**）② 内联在 proxy.rs/api.rs | 布局规范"领域逻辑独立模块"；api.rs 只做协议转换、handler 禁直连领域外逻辑；独立模块使 run_probe 可脱离 router 单测（§6.3）。 |
| A-5 | 收束事件 | ① 步骤事件 + `probe_complete`（**选**，5 条/次）② 严格每步一条（4 条） | ① 满足 TC-02"链路收束段"独立判定与 grep 对账（首尾行夹逼）；AC-2"≥4"不受影响；② 少一条日志但收束时刻/总耗时需从末步推断。 |
| A-6 | 非触发值探测头的透传 | ① 保持既有透传（**选**）② mesh 统一剥离该头 | AC-4/FR-1 要求"行为零变化"——① 是既有语义本身；② 会改变不带触发值的既有请求的下游可见头集合，违反 NFR-2。代价：上游可能收到无语义的头，属既有透传行为范畴，README 说明。 |
| A-7 | velox-common 沉淀（Q7） | ① 不沉淀（**选**）② 关键字/报告类型下沉 common | 当前唯一使用方是 mesh（YAGNI；log 组件先例为"第二个使用方出现时提取"）。**复评注记**：当出现第二个使用方（如管理面探测端点、consumer 侧探针）或"跨进程标记传播"feature 立项时，将 `PROBE_LOG_KEYWORD`/报告 schema 评审下沉至 velox-common（trace 组件雏形）。 |
| A-8 | 集成测试快照来源 | ① `install_snapshot` 测试缝（**选**）② 测试内起 mock registry HTTP 服务 | ① 确定性、毫秒级、覆盖 AC-5/6/7 所需的任意快照形态；② 仅 AC-3/E-3 的"refresh 失败降级"链路需要（该链路属既有 poller 行为，已有降级语义与 demo e2e 覆盖），不为探测引入重量级夹具。① 的测试缝风险（生产误用）以 `#[doc(hidden)]` + 命名约定 + review 检查点控制。 |

## 8. 风险与工作量评估

| # | 风险 | 等级 | 缓解 |
| --- | --- | --- | --- |
| R1 | `grep "[vx-probe]"` 被当正则字符组误用 → 命中任意含 v/x/p… 字符的行，AC-2 断言失真 | 中 | README/acceptance.sh/测试统一 `grep -F`；TA 用例明确写法 |
| R2 | 并发真实流量下 preview 实例与下一次真实选择漂移，被误读为"报告不准" | 中 | `preview: true` 显性化 advisory 语义；README 声明；E-9 原子快照视图保证探测内部自洽 |
| R3 | AC-8 计时断言在 CI/低配机抖动 → 偶发假阴性 | 中 | §6.4 降噪口径（多轮中位 P99、样本 ≥100）；阈值不动，环境敏感留痕重跑 |
| R4 | info 级排障期探测量大导致日志膨胀 | 低 | velox-common 3×200 MiB 轮转兜底（E-10）；单事件远小于 64 KiB 截断 |
| R5 | 探测暴露拓扑 + query 原样呈现（敏感面） | 低 | 内网定位（Q2/NFR-4）；头只记名不记值；README 双提示（拓扑 + N-3 query 参数） |
| R6 | 首个 mesh 集成套件夹具质量 / 测试缝滥用 | 低 | 复用 registry 范本；`#[doc(hidden)]` + `_for_test` 语义命名；GATE2/QA 检查点 |
| R7 | `forward()` 改动触及全部 `/proxy/*` 流量热路径 | 低 | 探测分支为入口前置 if，未命中时零额外开销（一次 HeaderMap 查找）；既有转发逻辑除提取 helper 外逐行不动；AC-4 回归组守护 |

**工作量：M**（Standard 档典型量级）。代码约 6 文件（probe.rs 新增 ~250 行 + proxy/discovery 改动 ~80 行 + 测试 ~400 行）+ acceptance.sh 增段 + README 章节；DA 预估 1~2 个工作日；无新 workspace 依赖、无迁移、无 ADR。

## 9. 对待确认问题的处置

| # | 裁决（上游已按默认采纳） | 本设计处置 |
| --- | --- | --- |
| Q1 | 关键字固定编译期常量 `[vx-probe]`，不可配置 | §4.2/§4.6 落为 `pub const PROBE_LOG_KEYWORD` |
| Q2 | 数据面头触发，v1 无鉴权 | §4.2；无新管理端点；README 敏感边界提示（§4.7） |
| Q3 | INFO + 调级说明 + 响应兜底 | §4.6 级别与 §4.7 文档要点；不引入独立级别/文件 |
| Q4 | 异常链路 200 + result 字段 | §3.3/§4.2：探测恒 200，不进 ProxyError |
| Q5 | 不推进 LB 游标 | §4.5 `peek()` 读游标预览；取舍 A-2 |
| Q6 | 不新增配置节 | §4.7：零配置项；开关复评注记——若裁决反转，默认关闭 + `[trace].enabled` |
| Q7 | 不沉淀 velox-common | §7 A-7 显式裁决 + 复评触发条件留痕 |
| Q8 | URL 原样、敏感头只记名不记值 | §4.3：头一律只记名；query 原样；README N-3 提示 |
| Q9 | 编号映射按登记约定 | 不涉及设计；本文沿用 001-trace-stainings |

GATE1 观察项处置：**N-2** → `peek()` 两态区分（§4.5，消解 `pick()` 合并语义）；**N-3** → README 要点 ⑤（§4.7）；**N-1** → §6.5 e2e 轮询序列断言显式依赖 §4.6 扩容后的 2 实例前提（TA-D v1 对齐）；**N-4** → 上游治理事项，不在本设计范围。

> 本文为 DA 实施的架构定稿：模块/签名/schema/测试落位均已决议；如实现中发现与代码事实冲突，按流水线规则返工至 F-AA，不得静默偏离。
