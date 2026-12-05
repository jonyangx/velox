# 架构设计：数据面多协议支持与协议插件化（h2 / h3 / A2A 1.0 / MCP 2026-07-28）

> 变更身份：CHANGE_ID=002-pluggable-protocols | TRACK=brd | 风险档=Standard（GATE1 终审维持） | DOMAIN_ID=002-protocol-plugin | 路径变体=完整
> 工序：F-AA（架构设计） | 输入：`01-requirements.md`（冻结，13 FR / 13 AC / 5 NFR，GATE1 PASS）+ `01-requirements-review.md`（PASS，观察项 N1/N2/N3 与 ease 契约缺口登记）+ BRD `docs/brd/004-pluggable-protocols.md`（只读）
> 代码证据基线：worktree `/Users/jon/opensource/velox-002-pluggable-protocols` @ `f0295a5`（只读抽查；本工序不修改任何代码）
> 治理：本架构已按 NFR-5 落盘 **ADR 0006**（`docs/adr/0006-mesh-protocol-plugins.md`，主检出路径，按 N2 顺延取号），先 ADR 后代码
> 状态：v1（F-AA 定稿，待 GATE2 评审）

---

## 1. 需求引用（FR/AC 编号映射）

### 1.1 FR → 设计落点

| FR | 主题 | 设计落点 |
| --- | --- | --- |
| FR-1 | 协议插件化机制（C1） | §4.2 插件抽象与注册表、§4.3 传输插件、§4.4 应用协议插件；h1 = 第一个内置插件（KD-1/KD-2） |
| FR-2 | h2 传输插件（R1，h2c + 流式不断流） | §4.5（h2 出站栈 + 流式回吐）、§4.6（h2c 入站协商）；TLS ALPN 不交付（Q1） |
| FR-3 | h3 传输插件（R2，h2 降级） | §4.3.3 h3 出站栈、§4.5.4 回退链与负缓存；入站不交付（如实标注） |
| FR-4 | 方向与优先级（出站先行） | §4.3.4 方向矩阵与如实标注（h3 入站 `not_delivered`） |
| FR-5 | A2A 插件（R3） | §4.4.1（Agent Card/绑定/SSE/MIME 透传 + 软依赖降级标注与 gRPC 绑定守卫） |
| FR-6 | MCP 插件（R4） | §4.4.2（无状态透明代理、Streamable HTTP+SSE、旧版本透传尽力而为） |
| FR-7 | 运行时启停（C2.1） | §4.7 管理面启停 API、§4.9 状态机 |
| FR-8 | 新插件不停机接入（C2.2） | §4.9（运行时 enable = 实例化已注册工厂，加载不中断存量连接） |
| FR-9 | 升级平滑替换与 drain（C2.3） | §4.9.3 drain 细则（默认 30s 可配，D-1） |
| FR-10 | 失败隔离（C3） | §4.10（panic 隔离边界 + 稳定错误码契约） |
| FR-11 | 声明式配置（C4 前半） | §4.8 配置节（默认值全量、fail-fast 校验、env 覆盖） |
| FR-12 | 管理面插件状态（C4 后半） | §4.7（`GET /api/v1/mesh/plugins` 字段集终稿） |
| FR-13 | 零回归底线 | §4.5.1（legacy 路径原样保留）、§6.4 回归保护清单、§6.6 命令 |

### 1.2 AC → 验证路径

| AC | 判定口径（冻结） | 验证路径 |
| --- | --- | --- |
| AC-1 | 清单含内置 h1 且结构同构 | §4.7.2 字段结构同构定义 + §6.2 `plugins_admin.rs`（形态精化见 §9.4） |
| AC-2 | h2c gRPC 上游流式不断流 | §6.2 `h2_proxy.rs`（判据量化：首事件提前到达 + 事件计数完整） |
| AC-3 | h3 成功 + h2 降级成功 | §6.2 `h3_proxy.rs`（quinn loopback 假上游 + 握手超时注入降级） |
| AC-4 | 出站先行为主；入站未交付如实标注 | §4.3.4 方向矩阵 + `plugins_admin.rs` 断言 `inbound: "not_delivered"` |
| AC-5 | A2A 五点 + 软依赖降级 | §6.2 `a2a_mcp_proxy.rs` + `plugins_admin.rs` 降级标注断言 |
| AC-6 | MCP 无状态 + 旧版透传 | §6.2 `a2a_mcp_proxy.rs`（无亲和断言：连续请求命中不同上游连接） |
| AC-7 | 启停不停机（PID/uptime/成功率） | §6.2 `plugins_lifecycle.rs`（进程内：Router 持续服务 + `/healthz` 连续）+ e2e §6.3 |
| AC-8 | 新插件不停机接入 | `plugins_lifecycle.rs`（运行中 enable h2 后立即可 h2c 代理，存量连接不断） |
| AC-9 | drain 三段语义 + 窗口可配 | §4.9.3 + `plugins_lifecycle.rs`（可判定实例：a2a-card 请求 / gRPC 形态请求） |
| AC-10 | panic 不退进程 + 稳定 code | §4.10 + `plugins_lifecycle.rs`（panic 注入 + 形态守卫错误码断言） |
| AC-11 | 配置声明生效（启用集合 + 版本两半边）+ 零新配置等价现状 | §4.8（启用集合 `[plugins] enabled` + 版本声明 `[plugins.versions]` 声明-校验，两半边均有实现路径）+ §6.1（版本声明三态单测：一致生效 / 失配 fail-fast / 缺省不校验=现状）+ §6.2 `plugins_admin.rs`（声明一致态 → 管理面 `spec_version` 与声明值一致呈现，与 03 TC-1.2「经管理面核对生效集合与版本」可判定对齐）+ §6.4（`Config::load(None)` 默认集 = `["h1"]`、versions 缺省空 + 全量既有套件绿） |
| AC-12 | 清单字段集 + snake_case + 稳定 code | §4.7.2 字段终稿 + `plugins_admin.rs` |
| AC-13 | 零回归底线 | §6.4 回归清单 + §6.6 命令（含 001 十一例与 acceptance.sh） |

### 1.3 NFR → 量化与验证

见 §6.5（逐条量化指标 + 验证方法）。

## 2. 现状分析（相关模块与既有模式）

以下事实均经 worktree `f0295a5` 只读抽查核实（与 GATE1 证据链一致）：

### 2.1 模块清单（velox-mesh）

| 模块 | 行数 | 现状 | 对本 feature 的意义 |
| --- | --- | --- | --- |
| `src/lib.rs` | 25 | 导出 api/config/discovery/probe/proxy + `MeshState { discovery, http, started_at }`（:20） | `MeshState` 是唯一扩展点；插件注册表挂入此处 |
| `src/main.rs` | 138 | 纯装配：Config→log→两个 reqwest client→Discovery→poller→双 `axum::serve`+graceful shutdown | 装配形态保留，新增插件工厂构建与入站 serve 循环替换 |
| `src/api.rs` | 53 | 数据面 `/proxy/{service}`、`/proxy/{service}/{*rest}`（`any`）+ `/healthz`；管理面 `/api/v1/mesh/routes`、`/api/v1/mesh/status` | 管理面为纯增端点；数据面路由形状不变 |
| `src/proxy.rs` | 248 | `forward()`：pick→转发（reqwest）→**`bytes()` 全量缓冲**（约 :184）→回写；探测分支前置截断（`X-Velox-Trace-Probe` 精确 `1`，:212 一带，001 产物）；`ProxyError::{NoInstance→404/no_healthy_instance, Upstream→502/upstream_error}`；hop-by-hop 过滤 | 核心改造点：流式化 + 传输选择 + 形态守卫；错误契约是新增错误码的模板 |
| `src/config.rs` | 142 | 节：server/registry/proxy/log；`serde(default)` + 手工 env 覆盖（`VELOX_MESH__*`）；`request_timeout_secs` 默认 30（:60 一带）；`load()` 末尾日志等级链 fail-fast | 新增 `[plugins]` 节沿用同一模式；fail-fast 惯例复用 |
| `src/discovery.rs` | 393 | `RwLock<Arc<Snapshot>>` 只读快照 + `pick()` 轮询 LB + `peek()`；registry 不可达时降级用旧快照 | **协议无关，零改动**（C1 的「发现/LB 留核心」正是现状形态） |
| `src/probe.rs` | 587 | `run_probe(...)` 四步链路模拟（h1 骨架），报告 JSON + `[vx-probe]` 染色 | **零改动**（D-5：探测仅绑 h1 骨架） |

### 2.2 HTTP 栈与依赖事实

- 入站：axum 0.8（默认仅 http1）；出站：reqwest 0.12（`default-features=false, features=["json","rustls-tls"]`，根 `Cargo.toml:34` 一带）——**无 http2 能力**。
- workspace `[workspace.dependencies]` 无 h2/h3/QUIC/gRPC/A2A/MCP 直接声明；`Cargo.lock` 中 `quinn 0.11.12`、`rustls 0.23.46`、`hyper-util 0.1.21` 以传递依赖存在（reqwest/axum 链路带入）→ 转**直接依赖**的解锁成本低。
- 硬性规范 1：新依赖只允许声明在根 `[workspace.dependencies]`（§4.11 遵守）。
- 工具链 `rust-toolchain.toml` 锁定 stable；测试框架 = 内建 `cargo test`；mesh 集成测试直接 `import velox_mesh::*`（lib.rs 导出定案）。

### 2.3 既有模式（设计必须沿用的惯例）

1. 错误契约：`{"code": "<稳定标识>", "message": "..."}` + 状态码（`IntoResponse`），数据面既有 `no_healthy_instance`/`upstream_error` 为模板；
2. 配置：TOML + `serde(default)` 全默认值 + `VELOX_MESH__<SECTION>__<FIELD>` env 覆盖 + 启动期 fail-fast；
3. 装配：`main.rs` 只装配；领域逻辑独立模块；后台任务带 `watch` 优雅退出；
4. 测试组织：模块内 `#[cfg(test)]` 单测 + `tests/` 集成套件（oneshot 经 Router，真实 TCP 仅在 fake_upstream 侧）；`tests/common/mod.rs` 提供 `fake_upstream`（真实 tokio TCP + 请求计数）、`state_with_instances`（快照注入）、`capture_logs_async`（日志断言）；
5. 文档纪律：边界变更先改 `subsystems.md` 再动代码（Q9）。

## 3. 方案总览

### 3.1 架构与数据流

```mermaid
flowchart LR
    subgraph DP["数据面 :8100（serve.rs 逐连接协商）"]
        BC[业务容器] -->|HTTP/1.1 或 h2c prior-knowledge| ACC[accept 循环<br/>peek h2 preface]
        ACC -->|preface 且 h2 插件未启用| E503[503 protocol_disabled]
        ACC -->|否则| RT[axum Router<br/>/proxy/:service/*rest]
        RT --> FW[proxy::forward 管线]
        FW -->|① 形态守卫| RG[(PluginRegistry<br/>状态机+在途计数)]
        FW -->|② 请求分类 Normal/Streaming| CH[③ 出站传输链<br/>h3→h2→h1]
        CH --> T1["H1: reqwest 既有 client<br/>(零回归保留)"]
        CH --> T2["H2: hyper-util prior-knowledge<br/>(trailers 保真)"]
        CH --> T3["H3: quinn+h3<br/>(握手失败降级+negcache)"]
        T1 & T2 & T3 -->|Discovery::pick| UP[上游健康实例]
        T1 & T2 & T3 --> SB[④ 流式回吐<br/>空闲超时 + 在途 guard]
    end
    subgraph ADM["管理面 :8101（HTTP/1.1 + JSON 不变）"]
        OPS[运维] --> API["GET /api/v1/mesh/plugins<br/>POST .../plugins/:name/enable|disable"]
        API --> RG
        RG --> DR[drain 任务<br/>默认 30s（D-1）]
    end
```

转发管线（`forward()` 改造后的五步，详见 §4.5）：

1. **形态守卫**：静态协议形态匹配（gRPC/A2A Card/MCP legacy），命中未启用或 Draining 插件 → 稳定错误码拒绝（AC-10 后半）；
2. **请求分类**：Normal / Streaming（决定超时口径，D-4）；
3. **出站传输链解析**：按启用集合 + 分类要求生成 h3→h2→h1 候选链（无可用传输 → 稳定错误码）；
4. **探测分流（D-5）**：仅当链解析为 h1 骨架时拦截 `X-Velox-Trace-Probe: 1`（001 语义原样）；否则探测头按普通头透传；
5. **逐传输尝试转发**：仅 h3 连接建立期失败回退下一传输；响应一律流式回吐（空闲超时 + 在途计数 guard）。

### 3.2 关键决策摘要（KD-1～KD-12）

| # | 决策 | 细节 |
| --- | --- | --- |
| KD-1 | 插件形态 = 编译期注册 + 运行时状态机启停（进程内） | §4.2、§7.1；ADR 0006 D1 |
| KD-2 | 插件分两层：传输插件（h1/h2/h3）+ 应用协议插件（a2a/mcp，透明代理零语义） | §4.3/§4.4；ADR 0006 D2 |
| KD-3 | h1 = 第一个内置插件，legacy 路径行为逐字节保留 | §4.3.1、§4.5.1 |
| KD-4 | 响应体全面流式回吐；超时口径按请求分类切换（D-4） | §4.5.2/§4.5.3 |
| KD-5 | h2 出站用 hyper-util（trailers 保真，reqwest 不合格）；入站交付 h2c（逐连接协商） | §4.3.2、§4.6 |
| KD-6 | h3 出站用 quinn+h3 直连；同端口 UDP 约定；回退链 + 失败负缓存；入站不交付 | §4.3.3 |
| KD-7 | 协议形态守卫仅设自描述形态（gRPC、A2A Card）；MCP 流量无确定性流量标记 → 不设流量级守卫，能力标注在管理面 | §4.4.3 |
| KD-8 | 生命周期状态机 Disabled/Enabled/Draining/Failed；drain 默认 30s（D-1）；failed 不自动重载（D-3）；启停幂等 | §4.9 |
| KD-9 | 触发通道 = 管理面启停 API（D-2）；TOML 声明初始集合；运行时操作不持久化 | §4.7、§4.8 |
| KD-10 | 失败隔离 = catch_unwind + task 边界，panic=unwind 锁定 | §4.10 |
| KD-11 | 依赖：reqwest +features；hyper/hyper-util/quinn/h3/h3-quinn/rustls/webpki-roots/rustls-pemfile 新增；rcgen 仅 dev；零协议 SDK | §4.11；ADR 0006 D7 |
| KD-12 | 探测仅 h1 骨架（D-5）；管理面/控制面保持 HTTP+JSON | §4.5.5、§4.7 |

## 4. 模块与接口设计

### 4.1 模块划分（新增/修改清单）

| 文件 | 动作 | 职责 |
| --- | --- | --- |
| `velox-mesh/src/plugins/mod.rs` | 新增 | 插件抽象（trait/元数据/形态匹配器）、`PluginRegistry`、状态机、错误与状态视图 |
| `velox-mesh/src/plugins/h1.rs` | 新增 | 内置 h1 传输插件（包装既有 reqwest legacy client 的表述与守卫） |
| `velox-mesh/src/plugins/h2.rs` | 新增 | h2 传输插件（hyper-util 出站 client + 在途计数） |
| `velox-mesh/src/plugins/h3.rs` | 新增 | h3 传输插件（quinn+h3 出站、negcache、回退语义） |
| `velox-mesh/src/plugins/a2a.rs` | 新增 | A2A 应用协议插件（形态匹配 + 降级标注） |
| `velox-mesh/src/plugins/mcp.rs` | 新增 | MCP 应用协议插件（形态匹配 + 降级标注） |
| `velox-mesh/src/stream.rs` | 新增 | 流式体包装：`IdleTimeoutBody`（http_body 级，含 trailers 透传）与 `IdleTimeoutStream`（reqwest stream 级）+ `InflightGuard` |
| `velox-mesh/src/serve.rs` | 新增 | 数据面 accept 循环：逐连接 h2 preface 协商 + hyper-util 连接服务 |
| `velox-mesh/src/proxy.rs` | 修改 | `forward()` 五步管线化；`ProxyError` 扩两个稳定错误码；探测分支与 hop-by-hop 逻辑保留 |
| `velox-mesh/src/api.rs` | 修改 | 管理面 +3 端点；数据面路由形状不变 |
| `velox-mesh/src/config.rs` | 修改 | 新增 `PluginsConfig` 节 + `[proxy] stream_idle_timeout_secs` + fail-fast 校验 + env 覆盖 |
| `velox-mesh/src/lib.rs` | 修改 | 导出 plugins/serve/stream 模块；`MeshState` 扩展 |
| `velox-mesh/src/main.rs` | 修改 | 装配：插件工厂清单→registry→TransportPool；入站 serve 循环替换 `axum::serve`（仅数据面） |
| 根 `Cargo.toml` | 修改 | §4.11 依赖清单 |
| `velox-mesh/Cargo.toml` | 修改 | workspace 引用 + dev-deps（rcgen、tempfile 如需） |
| `velox-demo/fixture-protocols/` | 新增 | e2e 协议假上游（h2c + SSE + A2A Card + MCP 桩，hyper-util 实现，见 §6.3） |
| `velox-demo/scripts/acceptance.sh` | 修改 | 新增段 4.10「插件化与多协议冒烟」（§6.3） |
| `velox-mono/docs/subsystems.md`、`docs/architecture.md` | 修改（F-DA 首步提交） | velox-mesh 职责表述 + 演进路线（Q9 取代 v0.4+ gRPC 条目）+ `architecture.md:65` 口径行（先文档后代码） |

`discovery.rs`、`probe.rs` **零改动**。

### 4.2 插件抽象与注册表（`plugins/mod.rs`）

#### 4.2.1 元数据与状态

```rust
pub const PLUGIN_H1: &str = "h1";   // 其余："h2" / "h3" / "a2a" / "mcp"

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginKind { Transport, Application }

/// 运行态（管理面呈现字符串 = serde snake_case）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginRunState { Disabled, Enabled, Draining, Failed }

#[derive(Debug, Clone)]
pub struct PluginMeta {
    pub name: &'static str,
    pub protocol: &'static str,      // 展示名："HTTP/1.1" / "HTTP/2" / "HTTP/3" / "A2A" / "MCP"
    pub spec_version: &'static str,  // "RFC 9110/9112" / "RFC 9113" / "RFC 9114 (QUIC RFC 9000)"
                                     // / "1.0.0 (2026-03-12, 含 1.0.1 MIME 修正)" / "2026-07-28"
    pub kind: PluginKind,
}
```

#### 4.2.2 插件 trait（仅同步方法 → dyn 安全，无 async-trait 依赖）

```rust
pub trait ProtocolPlugin: Send + Sync {
    fn meta(&self) -> &'static PluginMeta;
    /// 软依赖插件名（Q5）：["h2"] for a2a；其余为 []
    fn soft_deps(&self) -> &'static [&'static str];
    /// 请求形态匹配（静态、无 IO、不读 body）：命中返回 Some(形态名)
    fn classify(&self, ctx: &RequestCtx<'_>) -> Option<&'static str>;
    /// 启用期初始化（h3：构建 quinn Endpoint；其余 Ok(())）；失败 → failed + plugin_start_failed
    fn start(&self) -> Result<(), String> { Ok(()) }
    /// 卸载期清理（h3：关闭 Endpoint）；默认空
    fn stop(&self) {}
}
```

`RequestCtx<'a> { method: &'a Method, headers: &'a HeaderMap, path: &'a str }`（`path` = `/proxy/{service}` 之后的 rest，形态匹配只允许看这三样，禁读 body——透明代理纪律）。

#### 4.2.3 工厂与内置清单（编译期注册，KD-1）

```rust
pub struct PluginFactory {
    pub meta: PluginMeta,
    pub soft_deps: &'static [&'static str],
    pub build: fn(&PluginsConfig) -> Result<Arc<dyn ProtocolPlugin>, String>,
}

/// 内置清单（顺序即管理面缺省展示顺序）：
pub fn builtin_factories() -> Vec<PluginFactory> { vec![h1::factory(), h2::factory(), h3::factory(), a2a::factory(), mcp::factory()] }
```

#### 4.2.4 注册表与并发模型

```rust
pub struct PluginRegistry {
    inner: std::sync::RwLock<RegistryInner>,   // 短临界区（无 await 持锁），沿 discovery.rs 惯例
    drain_default: Duration,                   // D-1 默认 30s
    notify: tokio::sync::Notify,               // 在途计数归零唤醒 drain 任务
}
struct PluginCell {
    state: PluginRunState,
    instance: Option<Arc<dyn ProtocolPlugin>>, // Enabled/Draining 时在位
    failure_reason: Option<String>,            // Failed 时在位
    drain_deadline: Option<Instant>,           // Draining 时在位
    inflight: std::sync::atomic::AtomicUsize,  // 在途流/请求计数（经 guard 增减）
    cancel: tokio::sync::watch::Sender<bool>,  // drain 到期强制中断信号
}
```

公开 API（全部 `&self`，`Arc<PluginRegistry>` 入 `MeshState`）：

```rust
impl PluginRegistry {
    pub fn new(cfg: &PluginsConfig, factories: Vec<PluginFactory>) -> Result<Self, PluginConfigError>;
    pub fn snapshot(&self) -> Vec<PluginStatusView>;            // 管理面清单（BTreeMap 序，稳定输出）
    pub fn state_of(&self, name: &str) -> Option<PluginRunState>;
    pub fn enable(&self, name: &str) -> Result<PluginRunState, AdminError>;      // 同步构建实例 + start()
    pub fn disable(&self, name: &str, drain: Duration) -> Result<PluginRunState, AdminError>; // 进入 Draining 并 spawn drain 任务
    pub fn check_forms(&self, ctx: &RequestCtx<'_>) -> Result<(), ProxyError>;   // 形态守卫（KD-7）
    pub fn resolve_outbound(&self, class: RequestClass) -> Result<OutboundPlan, ProxyError>;
    pub fn h2_inbound_allowed(&self) -> bool;                   // serve.rs 逐连接协商用
    pub fn drain_timeout(&self) -> Duration;
}
```

线程模型：`enable/disable` 在管理面 handler 的 async 上下文调用，但实现内**不 await 持锁**（构建实例在锁外）；drain 任务为独立 `tokio::spawn`（优雅退出通道挂 `MeshState` 既有 `shutdown_rx` 惯例）。

#### 4.2.5 状态视图（AC-1/AC-12 字段终稿，全 snake_case）

```rust
#[derive(Debug, Clone, serde::Serialize)]
pub struct PluginStatusView {
    pub name: String,
    pub protocol: String,
    pub spec_version: String,
    pub kind: String,                      // "transport" | "application"
    pub state: String,                     // "enabled"|"disabled"|"draining"|"failed"
    pub inbound: String,                   // "enabled"|"disabled"|"not_delivered"（AC-4 如实标注）
    pub outbound: String,                  // 同上值域
    pub degradations: Vec<String>,         // 降级标注（Q5：如 "grpc_binding_unavailable:h2_disabled"）
    pub failure_reason: Option<String>,    // Failed 时非空
    pub drain_remaining_secs: Option<u64>, // Draining 时非空
}
```

方向值域规则（AC-4 判定源）：

| 插件 | inbound | outbound |
| --- | --- | --- |
| h1 | 恒 `"enabled"`（入站 h1 终结属核心监听层，不随插件停用变化——文档化口径） | 插件启用 `"enabled"` / 停用 `"disabled"` |
| h2 | 插件启用 `"enabled"`（h2c 协商开放）/ 停用 `"disabled"` | 同步随插件状态 |
| h3 | **恒 `"not_delivered"`**（v1 未交付） | 插件启用 `"enabled"` / 停用 `"disabled"` |
| a2a / mcp | 启用 `"enabled"` / 停用 `"disabled"`（透明代理语义：双向均经代理面） | 同 inbound |

降级标注规则：`a2a` 在 `h2` 非 Enabled 时附 `"grpc_binding_unavailable:h2_disabled"`（Q5/AC-5）；`h2` 恒附 `"tls_alpn_h2:not_delivered"`（Q1 如实标注）；`h3` 恒附 `"inbound:not_delivered"`；`mcp` 恒附 `"legacy_versions:passthrough_best_effort"`（Q4）。

### 4.3 传输插件

#### 4.3.1 h1（内置第一插件，KD-3）

- **实例**：包装既有 `MeshState.http`（reqwest legacy client：connect_timeout 3s + 总超时 30s，构建参数逐字节不动）。
- **出站**：Normal 分类请求的默认与最终回退传输；转发构造（URL 拼接、hop-by-hop 过滤、头透传）复用既有 `build_target_url`/`is_hop_by_hop` 函数原样（`forward()` 内联逻辑已抽函数，直接复用）。
- **流式**：Streaming 分类请求改用 `MeshState.http_stream`（新 reqwest client：仅 connect_timeout，无总超时；reqwest 需 +`stream` feature），响应经 `IdleTimeoutStream` 回吐（§4.5.3）。
- **入站**：h1 终结由核心监听层承载（serve.rs http1 分支），不随 h1 插件停用关闭端口；h1 停用仅意味着「不再选作出站传输」——若停用 h1 时无其他可用传输，Normal 请求得 `503 transport_unavailable`（文档化口径，运维显式风险）。

#### 4.3.2 h2（RFC 9113，KD-5）

- **出站 client**：`hyper_util::client::legacy::Client`（`TokioExecutor`，http2 prior-knowledge 配置；连接池沿用 hyper-util 默认）。选 hyper-util 而非 reqwest 的硬理由：**reqwest `bytes_stream` 不透传 HTTP/2 trailers，gRPC `grpc-status` 会丢失**；hyper 1.x 的 `Incoming` body 原生携带 trailers，且 hyper/axum 共用 `http` crate 类型，转换零成本。prior-knowledge 具体开关以施工期所解析 hyper-util 版本文档为准（legacy builder 的 http2-only 配置；若未暴露则退化为 `hyper::client::conn` h2 直连封装——接口面一致，均收敛于本节 `send()` 签名，不改架构）。
- **出站请求构造**：method/headers（hop-by-hop 过滤后）/query/body(Bytes) → `http::Request<Body>`；**Normal 分类**逐请求加总超时（`RequestBuilder`/`Request` 层 timeout，复用 `request_timeout_secs`，保持既有 30s 封顶语义）；**Streaming 分类**不加总超时。
- **响应**：status/headers 透传（hop-by-hop 过滤）；body 以 `http_body::Body` 级包装 `IdleTimeoutBody<Incoming>`（Streaming 分类套空闲超时，Normal 直接透传——总超时已由请求层生效）回吐 axum Response，**trailers 原样透传**（仅对 trailers 名做 hop-by-hop 过滤，`te` 等）。
- **入站（h2c）**：见 §4.6；TLS ALPN h2 不交付（Q1）：明文监听端口收到 TLS 握手字节时，连接层立即协议错误关闭（无法解析为 HTTP，不可能产出 JSON 错误体；保证「不挂死、不静默降级 h1」，错误日志 `tls_on_plaintext_port`），JSON 错误契约只在 HTTP 层路由上生效——文档化口径，与边界场景 10 一致。
- **在途计数**：响应 body 包装 `InflightGuard`（h2 插件 cell），body 完成或 Drop 时递减（drain 判定依据，§4.9.3）。

#### 4.3.3 h3（RFC 9114 / QUIC RFC 9000，KD-6）

- **栈**：`quinn::Endpoint`（client，UDP 任意本地端口）+ `h3`/`h3-quinn` 客户端；`start()` 时构建 Endpoint 与 rustls client config（ALPN=`h3`，TLS 1.3 为协议自身强制；信任锚 = `[plugins.h3] tls_ca_pem_path` 指定 PEM（多级 CA 按序加载）或空值默认 `webpki-roots`；上游为 IP 直连 → rustls `ServerName::IpAddress`，测试证书必须含 IP SAN，见 §6.2）。
- **端点约定（v1 契约，文档化）**：上游 h3 服务监听**与 registry TCP 端口号相同的 UDP 端口**；registry `Endpoint::base_url()` 的 host:port 直接复用（`discovery.rs` 零改动）。alt-svc 发现 / registry 协议元数据列为后置演进（需另行 ADR/契约变更）。
- **每次转发流程**：`endpoint.connect((host, port), server_name)` → `timeout(handshake_timeout_secs)`（默认 5s）内完成 QUIC+TLS 握手 → h3 连接建立 → 发送请求（同 h2 的头/body 构造）→ 等响应头（受同一握手/请求上界约束）→ body 帧流式回吐（`IdleTimeoutBody` 同款语义）。**v1 无连接池、无会话恢复（0-RTT 受限）**——诚实标注为 v1 边界，连接复用列后置演进。
- **回退语义（AC-3）**：仅**连接建立期失败**（握手超时/QUIC 连接错误）回退链内下一传输；请求字节已发出后的失败一律 `upstream_error`（禁止重放副作用）。
- **失败负缓存（negcache）**：`Mutex<HashMap<(host, port), Instant>>`，h3 建立失败按端点记录 60s（常量 `H3_NEGCACHE_SECS`，v1 不可配，文档化）；缓存期内该端点跳过 h3 直接走 h2——避免对 h2-only 上游逐请求承受握手超时。缓存条目按服务随快照失效可容忍（60s 自动过期即可，不主动清理）。
- **入站**：不交付（KD-6/AC-4），管理面 `inbound: "not_delivered"`。

#### 4.3.4 传输选择（`resolve_outbound` + 方向矩阵，FR-4）

出站候选链（按启用状态过滤 + 请求分类要求）：

| 请求分类 | h3 Enabled | h2 Enabled | h1 Enabled | 候选链 |
| --- | --- | --- | --- | --- |
| Streaming/Normal 任意 | 是 | 任意 | 任意 | [h3, h2(如启用), h1(如启用)]——h3 在链首（Q2 出站先行/跨宿主机优先），negcache 命中则跳过 |
| 同上 | 否 | 是 | 任意 | [h2, h1(如启用)] |
| 同上 | 否 | 否 | 是 | [h1]（零回归默认形态） |
| 任意 | 任意 | 任意 | 全部未启用 | — `503 transport_unavailable` |

- 分类不改变链序，仅决定：① Streaming 请求在 h2 上不加总超时；② negcache 只对 h3 生效。**gRPC 形态请求（content-type `application/grpc*`）要求链内含 h2**：h2 未启用 → `503 protocol_disabled`（形态守卫阶段即拒绝，见 §4.4.3，不进入链解析）。
- 入站方向交付矩阵即 §4.2.5 表（h3 入站 `not_delivered`；TLS ALPN h2 随 mTLS 后置）——AC-4 的「出站先行为主」由此表与链规则共同构成。

### 4.4 应用协议插件（透明代理，KD-2/KD-7）

设计立场（FR-5/FR-6 原文约束）：mesh **不实现** A2A/MCP 语义层增值，应用协议插件的 v1 职责 = ①能力与版本在管理面的呈现（含降级标注）；②自描述形态守卫（未启用即稳定错误）；③透传保真约束的**验收责任主体**（SSE 不断流、MIME 不改写、会话头不剥离——由核心流式/透传行为保证，插件用例锁定）。

#### 4.4.1 a2a 插件（A2A 1.0 = 1.0.0，含 1.0.1 MIME 修正）

| BRD §2 R3 能力面 | v1 实现落点 |
| --- | --- |
| Agent Card `/.well-known/agent-card.json` | 形态匹配器 `path == "/.well-known/agent-card.json"`（rest 归一化后精确匹配，`normalized_forward_path` 口径）；插件未启用/Draining 时该路径请求 → `503 protocol_disabled`（AC-9 可判定实例之一） |
| 三绑定：JSON-RPC 2.0 / gRPC / HTTP+JSON | JSON-RPC/REST = 普通透明 HTTP 转发（核心保证）；gRPC 绑定 = gRPC 形态（走 §4.4.3 守卫 + h2 传输），`application/grpc*` 请求头透传原样 |
| SSE 流式任务更新 | 核心流式回吐 + 空闲超时（`Accept: text/event-stream` → Streaming 分类） |
| `application/a2a+json` MIME | 核心透传不改写（用例锁定：请求/响应头原样，不因未知 MIME 拒绝——现状 hop-by-hop 过滤本就不触碰 content-type，零改动即满足） |
| 长任务与推送通知 | 长任务 = SSE/长响应（流式覆盖）；推送通知回调是 agent 间的**入站** HTTP 流量，经同一 `/proxy` 透明代理（无特殊处理；TC-6.6 按透传层判定） |
| 软依赖 h2（Q5） | `soft_deps = ["h2"]`：管理面降级标注（§4.2.5）；gRPC 绑定调用在 h2 未启用时得稳定错误（AC-5 后半）；JSON-RPC/REST 绑定不受影响 |

#### 4.4.2 mcp 插件（MCP 2026-07-28）

| BRD §2 R4 能力面 | v1 实现落点 |
| --- | --- |
| 无状态化（无会话亲和） | 核心本就无会话亲和（`Discovery::pick` 轮询 + 无粘滞状态），**零改动满足**；用例锁定「连续请求命中不同上游连接而语义不受影响」（AC-6） |
| Streamable HTTP + SSE | 同核心流式（`Accept: text/event-stream` → Streaming 分类）；`Mcp-Session-Id`、`MCP-Protocol-Version` 等请求头不在 hop-by-hop 名单，原样透传 |
| `server/discover` 能力发现 RPC | 普通透明转发（无特殊处理；TC-7.3 按透传层判定） |
| Tasks / Apps 扩展流量 | 普通透明转发（HTTP 语义覆盖，mesh 不感知扩展语义） |
| 旧日期版本（2025-03-26/06-18/11-25，带握手与会话头） | **透传尽力而为**（Q4）：无任何拦截/改写/亲和；不保证会话语义、保证不崩溃/不挂死（管理面恒附降级标注 `legacy_versions:passthrough_best_effort`） |

#### 4.4.3 协议形态守卫全集（KD-7，AC-10 的可操作定义）

| 形态 ID | 判定（静态、无 IO） | 归属插件 | 未启用/Draining 时 | 判定依据说明 |
| --- | --- | --- | --- | --- |
| `grpc` | 请求 `content-type` 以 `application/grpc` 开头 | h2（传输层要求） | `503 protocol_disabled` | gRPC over HTTP/1.1 不可正确承载（缺 trailers/多路复用），属确定性判定 |
| `a2a-card` | rest 路径精确 `/.well-known/agent-card.json` | a2a | `503 protocol_disabled` | A2A 规范固定发现路径，自描述 |
| `mcp-legacy-passthrough` | 请求头 `mcp-session-id` 存在 | 无（不守卫） | 永不拦截 | 旧版会话头是唯一确定性标记；按 Q4 透传尽力而为 |

**MCP 2026-07-28 流量不设流量级守卫**（诚实决策）：该版本无状态化后协议标识随 `_meta` 入 JSON body（读 body 违反透明代理纪律），且无强制自描述头 → v1 无法在不解析业务语义的前提下确定性识别 MCP 流量。mcp 插件的启用/停用因此只影响管理面能力标注与未来钩子，不影响流量转发——与「透明代理、零语义增值」立场一致。**服务级协议标签**（配置声明某 service 的上游协议族，从而获得流量级守卫与 drain 可判定性）列为后置演进（需新增配置契约，本期不做）。AC-10 的可判定实例取 `grpc`（h2 未启用）与 `a2a-card`（a2a 未启用）两个自描述形态——TA-D 据此转写。

### 4.5 转发核心改造（`proxy.rs`）

#### 4.5.1 保留面（零回归，FR-13）

- 既有 `MeshState.http`（legacy reqwest client）及其构建参数**逐字节不动**；Normal + h1 链的转发 = 既有语义（含 30s 总超时封顶）。
- `proxy_root`/`proxy_rest` 入口签名、`build_target_url`、`normalized_forward_path`、`original_path`、`is_hop_by_hop`、探测常量与 `is_probe_request` **原样保留**（探测逻辑仅挪动分流位置，见 4.5.5）。
- `ProxyError::{NoInstance, Upstream}` 及其状态码/错误码**原样保留**（`no_healthy_instance` 404 / `upstream_error` 502，边界场景 9：发现侧错误契约不因协议改变）。

#### 4.5.2 请求分类（Streaming/Normal，D-4 落地）

```rust
pub enum RequestClass { Normal, Streaming }

fn classify_request(method: &Method, headers: &HeaderMap) -> RequestClass {
    // Streaming 判定（任一命中）：
    // ① content-type 以 "application/grpc" 开头（gRPC 请求，响应必为流式/带 trailers）
    // ② accept 头含 "text/event-stream"（SSE 类：h2 gRPC-streaming 之外的 SSE/A2A 任务流/MCP Streamable）
    // 其余 → Normal
}
```

说明：请求级分类决定**发送通道与超时口径**；这是 D-4「流式响应改用空闲超时」的可实施化——总超时在 client/请求层生效，必须在发送前决策，无法等响应头后反悔。标准 SSE/gRPC 客户端必带上述标记（SSE 语义要求 Accept、gRPC 要求 content-type），覆盖 AC-2/AC-5/AC-6 全部流式用例；未带标记却返回 `text/event-stream` 的非标准响应记 warn 日志（`unclassified_streaming_response`），行为维持 Normal 口径（不劣于现状，零回归优先）。

#### 4.5.3 响应流式回吐（NFR-1）

- **一律流式**：废除 `bytes()`。Normal 请求：Streaming 通道本就受请求层总超时约束，body 以 `IdleTimeoutBody`/`bytes_stream` 直接回吐（内存平坦；客户端首字节提前属行为改善而非回归——语义三要素 status/headers/body 不变，既有用例按完整性判定）。
- **Streaming 请求**：body 包装空闲超时——

```rust
// stream.rs：两个等价包装（分别对应 http_body 级与 reqwest Stream 级）
// poll_frame/poll_next 内以 tokio::time::timeout(stream_idle_timeout_secs) 包裹；
// 超时 → 返回错误（axum 中止连接，客户端可感知终止）+ tracing::warn!(plugin, idle_secs, "stream idle timeout")
// InflightGuard：持有 &PluginCell 计数句柄，Drop 时递减并 notify（drain 收敛依据）
```

- 默认空闲 60s（`[proxy] stream_idle_timeout_secs`，D-4 建议 60s 采纳）；drain 到期强制中断复用同一包装的 cancel watch（§4.9.3）。

#### 4.5.4 `forward()` 五步管线（改造后签名不变，入参仍为 `Bytes` 请求体）

```rust
async fn forward(state, service, rest, method, headers, query, body: Bytes) -> Result<Response, ProxyError> {
    let ctx = RequestCtx { method: &method, headers: &headers, path: &rest };
    // ① 形态守卫（§4.4.3）：命中未启用/Draining 插件 → Err(ProtocolDisabled)
    state.plugins.check_forms(&ctx)?;
    // ② 分类（§4.5.2）
    let class = classify_request(&method, &headers);
    // ③ 出站链解析（§4.3.4）：空链 → Err(TransportUnavailable)
    let plan = state.plugins.resolve_outbound(class)?;
    // ④ 探测分流（D-5）：仅 plan 首选且唯一可能为 h1（链 == [h1]）时拦截，分支原样；
    //    其余路径 X-Velox-Trace-Probe 按普通头透传（不进探测报告）
    if plan.is_h1_only() && is_probe_request(&headers) { /* 001 探测分支原样，run_probe 不动 */ }
    // ⑤ pick（语义不变）→ 逐传输尝试（仅 h3 建立期失败回退）→ 流式回吐（§4.5.3）
    let target = state.discovery.pick(&service).ok_or(ProxyError::NoInstance(service.clone()))?;
    for transport in plan.chain() {
        match transport.send(...).await {
            Ok(resp) => return Ok(wrap_streaming_body(resp, class, transport, state)),
            Err(TransportError::Establishment(_)) if transport.is_h3() => { warn!; continue; }
            Err(e) => return Err(ProxyError::Upstream(e.to_string())),
        }
    }
    Err(ProxyError::TransportUnavailable(service))
}
```

请求体仍整体读入 `Bytes` 后转发（既有行为不变）；**请求侧流式（client-streaming 全双工）不在本期范围**——文档化边界：请求体大小与现状同量级假设成立（A2A/MCP 网关化场景以 server-streaming 为主），全双工透传列后置演进。

#### 4.5.5 探测语义（D-5）

- 探测拦截条件 = `X-Velox-Trace-Probe: 1` **且** 出站链解析为 `[h1]`（默认配置即此形态 → 001 十一例与 acceptance 4.7 段零回归）。
- h2/h3 参与链的请求上探测头按普通头透传、不产出探测报告（`run_probe`/`probe.rs` 零改动；h2 入站连接上若链为 [h1]，探测照常拦截——探测绑定的是转发骨架，非入站协议）。

### 4.6 入站连接协商（`serve.rs`，KD-5）

数据面 `:8100` 从 `axum::serve` 替换为逐连接 accept 循环（管理面 `:8101` 不动，保持 `axum::serve` + h1）：

```rust
pub async fn serve_inbound(listener: TcpListener, state: Arc<MeshState>, shutdown: watch::Receiver<bool>) {
    // select! { shutdown.changed() => 退出, accept => tokio::spawn(handle_conn(tcp, state.clone())) }
}

async fn handle_conn(tcp: TcpStream, state: Arc<MeshState>) {
    // 1) peek 前 24 字节（h2 客户端 preface = "PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n"，短超时防慢连）
    // 2) preface 命中：
    //    - state.plugins.h2_inbound_allowed() == true  → hyper-util auto Builder（http1+http2）服务该连接
    //    - == false → 直接写 503 {"code":"protocol_disabled","message":"h2 inbound not enabled"} 并关闭
    //                 （HTTP/2 preface 对 http1 解析器只产生非契约 400，这里主动给出稳定 code，AC-10 口径）
    // 3) 非 preface → hyper-util auto Builder 仅 http1（等价 axum::serve 内部行为，h1 零回归）
}
```

- Router 服务化：`inbound_router(state)` 产物为 `Router`，经 `map_request(|req: http::Request<hyper::body::Incoming>| req.map(Body::new))` 适配为 hyper-util `serve_connection_with_upgrades` 所需 Tower service（axum 0.8 文档模式；`tower` util feature 已在 workspace）。
- 逐连接协商使 h2 插件运行时停用即刻对**新**入站 h2 连接生效，存量 h2 连接走 drain（§4.9.3）。

### 4.7 管理面 API（FR-12/D-2 终稿，KD-9）

#### 4.7.1 端点

| 方法与路径 | 语义 | 成功 | 失败 |
| --- | --- | --- | --- |
| `GET /api/v1/mesh/plugins` | 已注册插件清单与状态（含未启用者） | 200 `{ "plugins": [PluginStatusView...] }` | — |
| `POST /api/v1/mesh/plugins/{name}/enable` | 启用（构建实例 + start()） | 200 `{ "name": "...", "state": "enabled" }` | 404 `plugin_not_found`；409 `plugin_draining`（drain 进行中需等待完成后再启用）；500 `plugin_start_failed`（实例构建/初始化失败，插件置 failed 并带 `failure_reason`） |
| `POST /api/v1/mesh/plugins/{name}/disable` | 停用（进入 Draining，窗口 = `drain_timeout_secs`） | 200 `{ "name": "...", "state": "draining" }`（存量排空完成后清单自动转 `disabled`） | 404 `plugin_not_found` |

幂等收敛（边界场景 6）：enable 已 Enabled → 200 原状（no-op）；disable 已 Disabled/Failed → 200（Failed → Disabled 卸载失败实例）；disable 已 Draining → 200 保持原 deadline（不重置窗口）。enable 已 Draining → 409（唯一非幂等入口，客户端等 drain 完成后重试——确定性收敛）。

#### 4.7.2 AC-1 形态精化（可测定义）

默认配置启动时 `GET /api/v1/mesh/plugins` 返回 5 条目（h1/h2/h3/a2a/mcp），其中 `h1.state == "enabled"`、其余 `"disabled"`；**所有条目共享同一字段集与值域**（§4.2.5），且数据面 `/proxy` 转发一律经 `resolve_outbound`（无 h1 硬编码旁路）——「第一个内置插件」的呈现与实现双重成立。

#### 4.7.3 既有端点

`GET /api/v1/mesh/routes`、`GET /api/v1/mesh/status`、`GET /healthz`（数据面+管理面）**零改动**。

### 4.8 配置（FR-11/NFR-4，D-1/D-4 数值锚定 + C4 版本声明）

#### 4.8.1 TOML schema（全部有默认值；未写任何新项 = 行为等价现状）

```toml
[plugins]
# 初始启用集合；默认 ["h1"]（零回归底线）。未知名/重复名 → 启动 fail-fast（边界场景 5）
enabled = ["h1"]
# drain 窗口默认值（D-1 裁决：30s）；合法域 1..=3600，越界 fail-fast
drain_timeout_secs = 30

# 可选期望版本映射（AC-11 版本半边，FR-11/C4；GATE2 R1）：键 = 插件名（h1/h2/h3/a2a/mcp），
# 值 = 期望 spec 版本串；缺省不声明（表省略或空）= 不校验 = 行为等价现状（NFR-4）。
# 声明后启动期与编译期 PluginMeta.spec_version 精确比对，失配 fail-fast（开发规范 4，
# 消息含插件名/期望值/实际值）；未知键 fail-fast。运维价值：二进制↔配置版本漂移检测。
[plugins.versions]
# h2 = "RFC 9113"   # 示例（注释态 = 不声明不校验；整个子表可省略）

[plugins.h3]
# QUIC 握手上界（秒），超时回退 h2；合法域 1..=60
handshake_timeout_secs = 5
# h3 上游信任锚：空 = webpki-roots 默认根；否则为 PEM 根证书文件路径（多证书按序加载），路径不存在 fail-fast
tls_ca_pem_path = ""

[proxy]  # 既有节追加一项
# 流式响应空闲超时（D-4 裁决：默认 60s）；合法域 1..=3600
stream_idle_timeout_secs = 60
```

#### 4.8.2 env 覆盖（沿用 `VELOX_MESH__` 双下划线惯例）

`VELOX_MESH__PLUGINS__ENABLED`（逗号分隔，如 `h1,h2`）、`VELOX_MESH__PLUGINS__DRAIN_TIMEOUT_SECS`、`VELOX_MESH__PLUGINS__VERSIONS__<NAME>`（版本映射逐键覆盖，`<NAME>` 为大写插件名如 `VELOX_MESH__PLUGINS__VERSIONS__H2="RFC 9113"`，解析时键名小写化；env 声明与 TOML 声明同语义、同 fail-fast 校验）、`VELOX_MESH__PLUGINS__H3__HANDSHAKE_TIMEOUT_SECS`、`VELOX_MESH__PLUGINS__H3__TLS_CA_PEM_PATH`、`VELOX_MESH__PROXY__STREAM_IDLE_TIMEOUT_SECS`。

#### 4.8.3 校验规则（`Config::load` 内，fail-fast 带信息）

未知插件名（列出已知名）、重复名、`drain_timeout_secs`/`stream_idle_timeout_secs`/`handshake_timeout_secs` 越界、`tls_ca_pem_path` 非空但不可读、软依赖前向声明（a2a 启用而 h2 未启用 → **允许启动**，`tracing::warn!` + 降级标注，Q5 软语义）。

**版本声明校验（`[plugins.versions]`，AC-11 版本半边）**：

1. 键必须为已知插件名，否则 fail-fast（与 enabled 同规则）；校验与启用集合**解耦**（未启用插件的版本声明同样校验——spec_version 为编译期常量，校验零成本且语义一致）；
2. 值与该插件编译期 `PluginMeta.spec_version` **精确不一致 → 启动期 fail-fast 带信息**（消息含插件名/期望值/实际值，开发规范 4）；
3. 缺省（子表省略或空）→ 不校验，行为等价现状（NFR-4 默认值纪律保持）；
4. **无新增 HTTP 错误码**：失配发生在启动期（进程拒绝启动），不进入运行时错误路径，§4.10.4 错误码总表不变；
5. **语义收敛显式登记**（防口径漂移）：C4「版本由配置声明」在 KD-1 编译期注册形态下落地为**声明-校验**语义——配置声明期望版本、二进制实际版本必须与之一致方可启动；实际运行版本由编译期锚定并经管理面 `spec_version` 字段呈现（AC-12），**不是**「配置选择运行哪个版本」（编译期注册形态下无多版本并存）。多版本并存/配置选版列为后置演进（需 cdylib 形态或另立 ADR）。TC-1.2 在此口径下可判定：声明与实际一致 → 启动成功且管理面呈现值 = 声明值；失配 → 启动失败（fail-fast），不存在「虚报生效」态。

### 4.9 生命周期状态机（FR-7/8/9，KD-8）

#### 4.9.1 状态迁移

```text
Disabled --enable--> Enabled --disable--> Draining --(在途=0 或 deadline)--> Disabled
   ^                    |  panic/start 失败                    |
   |                    +-------- Failed <--- 运行期 panic ----+
   +-- enable（手动，D-3 不自动重载）--^
```

- **enable**：锁外构建实例（factory.build + `start()`）→ 置 Enabled。失败 → Failed{failure_reason} + 500 `plugin_start_failed`（h3 典型：UDP bind 失败/TLS 配置错误）。
- **disable(name, drain)**：置 Draining{deadline=now+drain}；语义分型：
  - **传输插件**：即刻从出站链剔除（后续请求自动落链内其余传输，不拒答）；h2 同时关闭入站协商（新 h2 连接得 `protocol_disabled`）；在途流继续排空；
  - **应用协议插件**：其形态守卫即刻对新请求返回 `503 protocol_disabled`（AC-9 可判定实例：a2a-card）；在途分类请求继续。
- **drain 完成**：`inflight == 0` → 立即卸载（instance 移除、h3 `stop()` 关 Endpoint）→ Disabled；到期仍有在途 → cancel watch 置位强制中断余流（body 包装返回错误、连接终止，Q7「窗口是硬上界、中断可感知」）→ 卸载 → Disabled。
- **Failed**：运行期插件边界 panic（§4.10）→ 置 Failed + `failure_reason`，不自动重载（D-3）；管理面可见；手动 enable 重试。

#### 4.9.2 并发与一致性

- 状态迁移全部经 `RwLock` 短临界区串行化 → 并发/重复启停天然幂等收敛（边界场景 6）；
- 在途计数 `AtomicUsize` + `Notify`：guard Drop 递减并唤醒 drain 任务（无轮询风暴；drain 任务内 100ms 兜底轮询）；
- drain 任务持有 `shutdown_rx` 克隆：mesh 进程退出时与既有优雅关停同通道收敛（不新起不可控后台）。

#### 4.9.3 drain 可判定性（AC-9 供 TA 转写）

| 阶段 | 可观察判据 |
| --- | --- |
| 停用触发后、窗口内 | 新形态命中请求 → 503 `protocol_disabled`（a2a-card/grpc）或链剔除（传输）；存量 SSE 流继续收到事件（fake_upstream 计数推进） |
| 窗口内自然排空 | 在途=0 即卸载：清单 `state` 从 `draining` 转 `disabled`，`drain_remaining_secs` 消失 |
| 窗口到期强制 | 存量流收到连接终止（读端 error/EOF）；卸载完成同上 |
| 窗口可配置 | `drain_timeout_secs` 设 1s/60s 两档，行为随之变化（用例双档） |

### 4.10 失败隔离（FR-10/Q8，KD-10）

1. **panic 边界**：插件同步方法（`classify`/`start`/`stop`/`meta`）调用点统一 `std::panic::catch_unwind(AssertUnwindSafe(...))`；`send()` 类 async 路径经 `tokio::spawn` 任务边界 + `JoinHandle` 监控（tokio task panic 不杀进程，但必须被捕获置 Failed 而非悬空）；drain 任务同。
2. **panic 策略锁定**：workspace 保持默认 unwind；**禁止**在任何 profile 设 `panic = "abort"`（否则 catch_unwind 失效、Q8 底线破约）——写入 §6.6 检查项。
3. **核心不依赖插件存活**：`forward()` 管线中插件调用仅①③④三处纯判定/选择（无 IO），其 panic 被边界捕获后该请求得 `503 plugin_failed`（新错误码，见 §4.10.4），核心转发与其他协议不受影响（AC-10 前半）。
4. **错误码契约总表**（开发规范 5）：

| code | 状态码 | 来源 | 触发 |
| --- | --- | --- | --- |
| `no_healthy_instance` | 404 | 既有 | 保留不变 |
| `upstream_error` | 502 | 既有 | 保留不变 |
| `protocol_disabled` | 503 | 新增 | 请求命中未启用/Draining 插件的形态（grpc/a2a-card）；h2 停用时的入站 h2 preface |
| `transport_unavailable` | 503 | 新增 | 出站链为空（无任何启用传输） |
| `plugin_failed` | 503 | 新增 | 请求路由经 failed 插件（形态命中或链选择时） |
| `plugin_not_found` | 404 | 新增 | 管理面未知插件名 |
| `plugin_draining` | 409 | 新增 | 管理面对 Draining 插件 enable |
| `plugin_start_failed` | 500 | 新增 | 管理面 enable 时实例构建/初始化失败 |

### 4.11 依赖变更（NFR-5/硬性规范 1，ADR 0006 D7）

根 `Cargo.toml` `[workspace.dependencies]`（唯一声明点；成员 `{ workspace = true }`）：

```toml
# —— 修改既有条目（features 纯增量，不改变既有行为）——
reqwest = { version = "0.12", default-features = false, features = ["json", "rustls-tls", "http2", "stream"] }
#   +http2：reqwest 侧 TLS ALPN 协商能力预留（随 mTLS 后置交付）；+stream：h1 Streaming 通道 bytes_stream()

# —— 新增（h2 直连栈：流式 + trailers 保真 + 入站逐连接协商；hyper/axum 同源传递依赖显式化）——
hyper      = { version = "1", default-features = false, features = ["http1", "http2"] }
hyper-util = { version = "0.1", features = ["tokio", "client", "client-legacy", "server", "server-auto", "service", "http1", "http2"] }

# —— 新增（h3/QUIC 出站；Cargo.lock 已有 quinn 0.11.12 传递依赖转直接）——
quinn          = { version = "0.11", default-features = false, features = ["runtime-tokio", "rustls"] }
h3             = "0.0"       # 以施工期可解析最新稳定线为准，Cargo.lock 固化
h3-quinn       = "0.0"
rustls         = { version = "0.23", default-features = false, features = ["ring", "logging", "std", "tls12"] }
webpki-roots   = "0.26"      # h3 默认信任锚
rustls-pemfile = "2"         # [plugins.h3] tls_ca_pem_path 解析

# —— velox-mesh dev-dependencies ——
rcgen = "0.13"              # 测试期运行生成自签证书（含 IP SAN），产物不入库（OP-9 关口答复）
```

理由与说明：

1. **零协议 SDK**：A2A/MCP/gRPC（tonic）均不引入——mesh 是透明代理（KD-2），这是本设计对「重型依赖」最重要的收敛；
2. hyper/hyper-util 已是 axum 传递依赖，显式化仅补 feature，二进制增量主要来自 http2/h3 连接栈（预估 release 二进制 +3~5MB 量级，可接受并留验收实测）；
3. crypto provider 统一 **ring** 系（quinn/rustls feature 名以施工期解析版本文档为准），避免 aws-lc-rs 的 cmake/perl 构建链；reqwest 既有 `rustls-tls` 同源；
4. 版本锚策略：本文档锚定**最低可用线**（reqwest 0.12 / hyper 1 / hyper-util 0.1 / quinn 0.11 / rustls 0.23）；施工期 `cargo update` 解析结果以 Cargo.lock 固化提交，若 h3 生态发布更高稳定版（如 1.0）由 DA 按同线升级并在 04 报告记录。

## 5. 数据模型与迁移

### 5.1 运行时数据模型（无持久化）

| 结构 | 位置 | 生命周期 | 说明 |
| --- | --- | --- | --- |
| `PluginRegistry`（工厂清单 + `BTreeMap<name, PluginCell>`） | `MeshState.plugins: Arc<...>` | 进程内 | 状态/在途计数/失败原因/drain deadline/cancel watch |
| `PluginStatusView` | 管理面响应 | 请求级 | 纯投影，无独立存储 |
| h3 negcache `HashMap<(host,port), Instant>` | h3 实例内 `Mutex` | 进程内，条目 60s 过期 | 不主动清理，量级 = 上游端点数 |
| 传输 client/Endpoint | 插件实例内 | 随 enable/disable | enable 期构建，disable 卸载 |

**插件状态不持久化**：重启后以 TOML `[plugins] enabled` 声明收敛（C4 声明式语义：配置是初始态唯一权威，管理面操作是运行时变更）——文档化口径，无状态文件、无迁移。

### 5.2 配置向后兼容（NFR-4）

- 新配置项全部带默认值且默认集 = `["h1"]`（`[plugins.versions]` 缺省空表 = 不校验，同在此列）：不写新项 → registry 等价现状（仅 h1 启用）→ 数据面行为经 §4.5.1 保留面约束等价现状（AC-11/AC-13）；
- 既有配置节（server/registry/proxy/log）零改动（proxy 节纯增一字段）；
- registry/config 控制面与其持久化 schema **零改动**（范围外 5）；无数据迁移。

### 5.3 API 兼容

- 数据面 `/proxy/{service}[/...]` 路径、方法透传、错误契约、探测语义（默认配置下）零变化；
- 管理面为**纯增**端点（3 个），既有 3 端点零改动。

## 6. 测试策略与 NFR 验证（供 F-DA/F-TA-E/F-TA-F 使用）

### 6.1 单测边界（模块内 `#[cfg(test)]`）

| 对象 | 用例要点 |
| --- | --- |
| `config.rs` | 默认值锚（enabled=["h1"]、versions 空、drain=30、idle=60、handshake=5）；未知/重复插件名 fail-fast；越界 fail-fast；env 覆盖生效（CSV 解析 + `VERSIONS__<NAME>` 逐键）；**版本声明三态**（AC-11 版本半边）：声明且与 `PluginMeta.spec_version` 一致 → 启动成功 / 失配 → fail-fast（消息含插件名/期望/实际）/ 缺省不声明 → 不校验等价现状 |
| `plugins/mod.rs` | 状态机全迁移表（含幂等：enable×2/disable×2/disable-Draining 保 deadline）；形态匹配（grpc 前缀、a2a-card 精确、mcp-legacy）；`check_forms` 对未启用/Draining 拒绝；`resolve_outbound` 链矩阵（§4.3.4 全组合）；降级标注生成（a2a×h2 缺位、h3/h2 恒标注） |
| `stream.rs` | `IdleTimeoutBody/Stream`：无数据超 idle 即 Err；持续数据不误杀；`InflightGuard` Drop 递减 + notify |
| `proxy.rs` | 既有三例保留；新增：分类判定两态、探测拦截仅 [h1] 链（h2 启用时透传）、错误码映射 |

### 6.2 集成测试（`velox-mesh/tests/`，复用 `common/` 夹具）

| 新文件 | 覆盖 AC | 要点 |
| --- | --- | --- |
| `plugins_admin.rs` | AC-1/4/10(后半)/11(版本半边)/12 | 默认启动清单 5 条目同构 + h1 enabled；字段 snake_case；enable/disable 幂等与 409/404/500 码；h3 inbound=`not_delivered`；grpc/a2a-card 形态 503 `protocol_disabled`；**`[plugins.versions]` 声明一致态**：带版本声明启动成功且清单 `spec_version` = 声明值（TC-1.2 版本半边集成落点；失配态在 §6.1 单测覆盖——进程拒绝启动无运行时可观测面） |
| `plugins_lifecycle.rs` | AC-7/8/9/10(前半) | enable→disable→drain→enable 全程 Router 持续服务、`/healthz` 连续（进程内等价 PID 连续；PID/uptime 断言在 e2e §6.3）；drain 期新请求拒/存量流排空/到期强制中断三段；**panic 注入**（假插件 factory + `catch_unwind` 后 Failed + 核心存活 + 手动恢复）；drain 1s/60s 双档 |
| `h2_proxy.rs` | AC-2 | 假 h2c 上游（hyper-util auto builder，真实 TCP）：h2c prior-knowledge 转发成功；**SSE 不断流判据量化**：上游发 10 事件 × 100ms 间隔，断言客户端**首事件到达 < 400ms**（排除全量缓冲，现实现下该断言必失败=改造有效性证明）且事件计数完整 =10；gRPC trailers 透传（假 grpc 响应带 grpc-status trailer，客户端侧可见） |
| `h3_proxy.rs` | AC-3 | 假 h3 上游（quinn server + rcgen 运行生成证书含 127.0.0.1 IP SAN，`tls_ca_pem_path` 注入）：h3 转发成功；对 h2-only 上游：首次请求 h3 握手失败→h2 成功（降级路径），第二次请求经 negcache 直达 h2（延迟断言 < 握手超时） |
| `a2a_mcp_proxy.rs` | AC-5/6 | 假 A2A 上游：card 路径透传、JSON-RPC/REST 绑定、`application/a2a+json` 请求与响应原样透传（头断言）、SSE 任务流；h2 未启用时 gRPC 绑定 503 `protocol_disabled` + 管理面降级标注；假 MCP 上游：无亲和断言（两实例轮询命中不同 upstream 连接而语义不受影响）、`mcp-session-id` 透传不剥离不崩溃、Streamable HTTP SSE |
| `streaming_compat.rs` | NFR-1/FR-13 交叉 | h1 Streaming 通道（Accept SSE 经 reqwest stream）：首事件提前到达判据同上；Normal 大响应（如 5MB）内存平坦（流式路径代码审查判据 + 首字节提前）+ 完整性 |

既有套件 `proxy_compat.rs`（2 例）、`probe.rs`（9 例；001 套件合计 11 例）**零改动零回归**（§6.4；GATE2 N1 归属更正）。测试证书方案（OP-9 关口答复）：`rcgen` 运行期生成、写入 `std::env::temp_dir()`，仓库零证书产物；CI 需 UDP loopback 可用（常规 Linux/macOS runner 满足）。

### 6.3 e2e（`velox-demo/`）

- 新增 `velox-demo/fixture-protocols/`（workspace member）：hyper-util 假上游（约 250 行），端点：h2c echo、SSE 流（可配事件间隔）、`/.well-known/agent-card.json` 桩、MCP Streamable 桩；监听 `:9200`（acceptance 常量段新增，启动前空闲检查）。
- `acceptance.sh` 新增 **段 4.10「插件化与多协议冒烟」**（在 4.9 之后、收尾之前）：
  1. `GET /api/v1/mesh/plugins` 默认清单断言（h1 enabled，5 条目同构）；
  2. `POST .../plugins/h2/enable` → `curl --http2-prior-knowledge` 经 mesh 命中 fixture h2c 端点转发成功（脚本头部 curl 能力检查：无 http2 支持则显式报错退出）；
  3. SSE 非缓冲断言：`curl -N` 计时首事件 < 400ms 且事件计数完整；
  4. a2a card 透传 + MIME 原样（jq 断言头）；MCP 桩冒烟；
  5. `disable h2` → 新 h2c 请求 503 `protocol_disabled` → `enable` 恢复；全程 `/api/v1/mesh/status` 的 `uptime_secs` 连续递增、进程 PID 不变（AC-7 进程级判据）、4.5 段既有 h1 转发链路复跑成功率不受影响；
  6. h3 不进 e2e（integration 层已覆盖，e2e 留痕 skip：避免验收环境 UDP/证书变量——最小充分原则）。
- 脚本纪律沿用：独占临时运行目录（BUG-A1 修复模式）、失败打印原始响应、收尾反向清理。

### 6.4 回归保护清单（AC-13）

1. `cargo test --workspace` 全绿（含 001 十一例 mesh 集成 + 全 workspace 167+ 例）；
2. `proxy_compat.rs` / `probe.rs` 文件 diff 为零（本 feature 不得触碰）；
3. `Config::load(None)` 快照断言：新字段默认值锚 + 既有字段默认值不变；
4. `acceptance.sh` 段 4.1–4.9 全部原样通过（4.5 一致性、4.7 探测段为 h1 零回归的直接证据）；
5. `git diff` 审查项：`discovery.rs`、`probe.rs` 零改动；`MeshState.http` 构建参数 diff 为零。

### 6.5 NFR 量化与验证方法

| NFR | 量化口径 | 验证方法 |
| --- | --- | --- |
| NFR-1 流式保真 | ①响应路径无全量缓冲：`git grep -n "\.bytes()" velox-mesh/src/proxy.rs` 零命中（改造点唯一性）；②首事件提前：10×100ms SSE，首事件 < 400ms（§6.2 两处用例）；③内存平坦：转发路径仅 chunk 级缓冲（reqwest/hyper 窗口），无随时长增长的累积结构（代码审查判据 + 首字节判据佐证）；④h1 成功率/延迟无退化：acceptance 4.5/4.6 段绿 + proxy_compat 绿 | 静态检查 + §6.2 集成用例 + §6.3 e2e |
| NFR-2 可观测性 | 生命周期事件日志清单：`plugin_enabled`/`plugin_disabled`/`plugin_draining_started`/`plugin_drained`/`plugin_drain_forced`/`plugin_failed`（tracing，文件侧 velox-common log 接管，不自行实现文件日志）；管理面清单 API 为持续入口 | `capture_logs_async` 断言事件发射（§6.2 lifecycle 用例）+ 管理面轮询断言 |
| NFR-3 安全 | h3 强制 TLS 1.3（quinn/rustls 协议自身保证，用例：非 TLS 1.3 配置握手失败→降级可观察）；无新增密钥类敏感配置（仅 `tls_ca_pem_path` 信任锚路径）；测试证书不入库 | §6.2 `h3_proxy.rs` 负路径用例 + 仓库 `git grep` 证书产物零命中 |
| NFR-4 配置兼容 | 零新配置行为等价：默认集断言 + §6.4 第 1/4 项全绿；env 覆盖五键生效 | §6.1 config 单测 + §6.4 |
| NFR-5 治理 | ADR 0006 先于代码落盘（已完成）；依赖仅根 `[workspace.dependencies]`（`git grep` 成员 crate Cargo.toml 无直接版本声明）；subsystems.md/architecture.md 修订先于代码提交（F-DA 首步） | 交付审查（GATE3 五件套 + git log 顺序） |

### 6.6 构建/验证命令（仓库根或 worktree 根执行；F-DA/F-TA 直接采用）

```bash
cargo build --workspace
cargo test --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
bash velox-demo/scripts/acceptance.sh   # 占用 8100-8300 / 9000-9100 / 9200，启动前需空闲
```

附加检查项（GATE3 审查用）：`git grep -n 'panic = "abort"'` 零命中（§4.10.2）；`git grep -n '\.bytes()' velox-mesh/src/proxy.rs` 零命中；`discovery.rs`/`probe.rs` diff 为零。

## 7. 备选方案与取舍

### 7.1 插件实现形态（Q3 核心裁决，KD-1）

| 方案 | 评估 | 结论 |
| --- | --- | --- |
| A. cdylib 动态库（libloading） | Rust 无稳定插件 ABI，跨编译版本加载即 UB；unsafe 面 + 热升级安全 + 符号版本管理成本巨大；与工具链锁定纪律冲突 | **否决** |
| B. 子进程插件 | 进程级隔离最强；但需自定义 IPC + 流式数据跨进程序列化（SSE/gRPC trailers），生命周期复杂度翻倍；FR-10 底线仅 panic 级；01 §9 明示引入即范围膨胀须重开风险评估 | **否决**（重开条件：不可信/多租户插件诉求） |
| C. 编译期注册 + 运行时状态机 | C2 三语义全覆盖（启停/接入/升级替换均在状态机内达成）；类型安全零 unsafe；改动收敛于 mesh 单 crate | **采纳**（KD-1） |

### 7.2 出站 h2 栈（KD-5）

| 方案 | 评估 | 结论 |
| --- | --- | --- |
| A. reqwest +`http2` feature | 开关现成；但 `bytes_stream` **不透传 trailers**，gRPC `grpc-status` 丢失=语义断裂；且 prior-knowledge 为 client 级配置粒度过粗 | **否决**（保留 +`http2` feature 仅为 mTLS/ALPN 预留） |
| B. hyper-util legacy client（http2 prior-knowledge） | 与 axum 同源 `http` crate 类型零转换；`Incoming` body 携带 trailers；连接池现成；粒度收敛在传输插件内部 | **采纳** |
| C. `hyper::client::conn` 逐连接 h2 | 无连接池，gRPC 长连接复用差 | 作为 B 的 builder 开关缺失时降级实现（接口面一致） |

### 7.3 h3 栈（KD-6）

| 方案 | 评估 | 结论 |
| --- | --- | --- |
| A. reqwest http3 | 现版本无稳定 h3 能力（experimental behind flags） | **否决** |
| B. quinn + h3 直连 client | 协议矩阵 R2 必需；依赖已半在位（quinn 传递存在）；回退链与 negcache 使 h2-only 上游零代价 | **采纳** |
| C. 延迟交付 h3 | AC-3 明确要求 h3 成功 + 降级双路径，不可免除 | **否决** |

### 7.4 入站 h2c（FR-4 框架内细化）

| 方案 | 评估 | 结论 |
| --- | --- | --- |
| A. v1 交付入站 h2c | 成本 = 一个逐连接协商循环（约百行）+ serve 循环替换；消解 AC-2「以 h2 发起」双向歧义；为未来 gRPC-in/mTLS ALPN 打底 | **采纳**（KD-5） |
| B. 入站延后（如实标注） | AC-4 允许；但 R1「与上游/下游通信」只交付一半，且探测语义与入站协议解耦的口径仍需文档化 | 否决（成本收益不成立） |
| 入站 h3 | loopback UDP 收益存疑（Q2 原文）；证书/TLS 终结面扩大 | **不交付**，`not_delivered` 如实标注（AC-4 合规） |

### 7.5 协议 SDK 引入与否（KD-11）

引入 A2A/MCP/tonic SDK 可获得规范类型与解析，但 mesh 为透明代理（FR-5/FR-6 原文「不实现语义层增值」），SDK 仅带来重型依赖、版本漂移与不必要的能力诱惑（语法层改写风险）。**否决引入**；协议版本锚以插件元数据字符串呈现（管理面可见，AC-12）。

### 7.6 配置形态

| 方案 | 评估 | 结论 |
| --- | --- | --- |
| A. 单一 `enabled` 列表 + 按插件子表放参数 | 最小 TOML 面 + fail-fast 友好；per-plugin 参数（h3 握手/信任锚）有自然落点 | **采纳** |
| B. 每插件独立 enabled 布尔 | 冗长且两处真值易漂移 | 否决 |

## 8. 风险与工作量评估

### 8.1 风险

| # | 风险 | 等级 | 缓解 |
| --- | --- | --- | --- |
| R1 | h3 crate 生态成熟度（0.0.x 线 API 变动、与 quinn/rustls feature 矩阵匹配） | 高 | M7 首日 POC 冒烟先行（quinn loopback 握手 + 单请求转发跑通再做完整实现）；接口隔离在 `OutboundTransport` 语义内，重写不外溢；版本以 Cargo.lock 固化 |
| R2 | 流式改造回归既有 h1 路径 | 中 | legacy client 与 h1 Normal 通道逐字节保留（§4.5.1）；`proxy_compat`/`probe` 零 diff 红线；acceptance 4.1–4.9 全绿门槛 |
| R3 | trailers 透传缺口（若误用 reqwest 作 h2 栈） | 中 | 设计已消解（hyper-util）；§6.2 `h2_proxy.rs` 增加 trailers 显式断言防回归 |
| R4 | panic 隔离边界盲区（Drop panic、`panic=abort` 误配置） | 中 | §4.10 边界清单 + §6.6 `git grep` 检查项；task 边界 JoinHandle 监控 |
| R5 | 与并行 feature（0005 mesh-service-protection）同文件（proxy/api/config/main）冲突 | 中 | 合并顺序由编排者统一排队（GATE1 N2 已提示）；本设计改动集中在新增模块，对既有函数以「外包不改体」方式接线，冲突面收敛在 `forward()` 一处 |
| R6 | e2e 环境变量（curl http2 支持、:9200 端口、UDP loopback） | 低 | 脚本头部能力显式检查并报错；端口纳入前置检查；h3 不进 e2e（integration 覆盖） |
| R7 | rustls provider 分裂（aws-lc-rs 拉入 cmake 构建链） | 低 | 统一 ring feature 线（§4.11.3）；CI 即时暴露 |

### 8.2 工作量：**L**

| 里程碑 | 内容 | 量级 |
| --- | --- | --- |
| M1 文档先行 | subsystems.md/architecture.md 修订提交（Q9；ADR 0006 已落盘） | S |
| M2 依赖+配置 | workspace deps + `PluginsConfig` + 校验/单测 | S |
| M3 插件骨架+管理面 | plugins/mod.rs、registry 状态机、h1 表述化、admin 3 端点 | M |
| M4 流式核心 | proxy.rs 五步管线 + stream.rs | M |
| M5 h2 | h2.rs（hyper-util 栈）+ serve.rs 入站协商 | M |
| M6 a2a/mcp | 形态匹配 + 降级标注 + 守卫 | S |
| M7 h3 | quinn+h3 栈、negcache、回退（POC 先行） | L |
| M8 生命周期完善 | drain 三段、failed、幂等收敛 | M |
| M9 测试 | §6.1/§6.2 全部（6 个新集成文件 + 夹具/证书扩展） | L |
| M10 demo+验收 | fixture-protocols crate + acceptance 4.10 段 | M |

建议实施顺序即 M1→M10（M3 后既有测试须全绿一次作为基线锚；M7 POC 不过 → 立即上报，不得带病硬编码绕过 AC-3）。

## 9. 对待确认问题的处置

### 9.1 D-1~D-5 逐条落实

| # | 裁决 | 落实点 |
| --- | --- | --- |
| D-1 | drain 默认 30s 可配置 | §4.8.1 `drain_timeout_secs = 30`（合法域 1..=3600）+ §4.9.3 行为表 |
| D-2 | 管理面启停 API 为 v1 触发通道 | §4.7.1 端点终稿（`enable\|disable`）；TOML 声明初始集合（§4.8）；TOML 文件热加载**不做**（D-2 允许按代价裁决，v1 以管理面 API 为准，watch 热加载列后置演进） |
| D-3 | failed 不自动重载 | §4.9.1 Failed 语义（手动 enable 重试，无自动重载/退避任务） |
| D-4 | 流式空闲超时且 FR-13 优先 | §4.5.2 请求级分类 + §4.5.3 空闲超时默认 60s（`stream_idle_timeout_secs`）；Normal 通道与 legacy client 完整保留（FR-13 优先的机制保证） |
| D-5 | 探测仅 h1 骨架 | §4.5.5：拦截条件 = 探测头 + 链 `[h1]`；新协议路径探测头普通透传；`probe.rs` 零改动 |

### 9.2 GATE1 观察项处置

- **N1**（行号微偏）：本架构引用一律用内容锚（「`subsystems.md` 演进路线表」「`architecture.md:65` 口径行」）；F-DA 修订文档时以内容锚定位，不沿用旧行号。
- **N2**（ADR 撞号）：已按主检出实际目录顺延取 **0006**（`docs/adr/0006-mesh-protocol-plugins.md`，本工序已落盘）；0005 为并行 feature 文件，未触碰。与并行 feature 的合并顺序属编排者职责（R5 已列）。
- **N3**（范围外两类来源）：本架构行文区分「BRD §4 不做」与「裁决派生不做」（TLS ALPN h2、velox-config 下发、TOML 热加载、MCP 流量级守卫/服务级协议标签、h3 连接池/0-RTT、请求体全双工、alt-svc/registry 协议元数据——均为后置演进，逐项已注明），不与 BRD §4 原文混排。

### 9.3 ease 契约缺口承接（GATE1 §8 登记项）

领域建模全集/基线工件/`gate-submission.md`/追溯矩阵四项缺口维持登记不补齐（Standard 档不强制）；本 02 文档 §1.2 的 AC→验证路径表即轻量追溯矩阵等价物，供 GATE2 可测性交叉检查直接使用。

### 9.4 AC-1 呈现形态精化（GATE1 §11.2 要求，TA-D 转写依据）

可测定义：默认配置启动 → `GET /api/v1/mesh/plugins` 返回**恰好 5 条目**（h1/h2/h3/a2a/mcp），字段集与值域同构（§4.2.5），其中 `h1: {kind:"transport", state:"enabled", inbound:"enabled", outbound:"enabled"}`；且实现层 `/proxy` 转发无 h1 硬编码旁路（一律经 `resolve_outbound`）。

### 9.5 风险评估不重开声明

本设计**未引入**子进程隔离与 velox-config 中心化下发（01 §9 两个重开触发器均未触发）；新增依赖全部在 ADR 0006 D7 说明理由。风险档维持 Standard 有据。

---

> 附：本文档为 F-AA 产物（v1），随 GATE2 评审意见修订升版；修改仅限 `docs/specs/002-pluggable-protocols/` 与主检出 `docs/adr/` 范围。
