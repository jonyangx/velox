# ADR 0008：velox-mesh 流量韧性保护、负载均衡升级与 Registry Watch 发现

- 状态：已接受
- 日期：2026-12-08
- 决策人：005-mesh-resilience-watch feature（需求定稿 `velox-mono/docs/specs/005-mesh-resilience-watch/01-requirements.md`，架构详设 `02-architecture.md`）
- 关联：ADR 0001（monorepo 布局）、ADR 0006（mesh 协议插件化与数据面流式转发）、`velox-mono/docs/subsystems.md`（velox-mesh 职责边界与演进路线）、`velox-mono/docs/architecture.md`（控制面与数据面通信口径）
- 编号说明：按 `velox-mono/docs/adr/` 实际最大编号 `0007` 顺延取 `0008`

## 背景

`velox-mesh` 作为宿主机级数据面网关（per-host sidecar daemon），已完成 HTTP/1.1 反向代理、快照只读降级、调用链路探测（001）以及多协议插件与流式回吐（002），但在生产流量韧性方面仍存在四项关键缺口：

1. **缺乏故障隔离与过载保护**：单上游实例慢死或持续 5xx 仍会被轮询持续命中；下游雪崩或突发流量时缺少服务级熔断与限流兜底；幂等请求遇瞬时连接抖动无法跨实例重试。
2. **负载均衡策略单一**：仅支持 `round_robin`，对响应耗时不均或异构容量实例缺乏 `least_connections` 与加权分流能力。
3. **服务下线存在 0~5s 黑洞**：`velox-registry` v0.2 已提供 `/api/v1/registry/watch` 长轮询推送，但 `velox-mesh` 仍按 `poll_secs = 5` 周期轮询，实例优雅注销后在下一个拉取周期前仍可能收到流量。
4. **运行态保护状态不可见**：管理面（`:8101`）无法观测熔断、限流、摘除实例状态，误熔断时也无进程内快速复位逃生通道。

同时，velox 坚持**轻量化、单机/少量宿主机 + Docker（无 K8s）**与**零回归**原则：不能引入分布式协调状态、不能破坏 001 探测零副作用与 002 流式/多协议语义、不盲目引入重型第三方依赖。

## 决策（D1～D8）

| # | 决策 | 内容 |
|---|------|------|
| D1 | **纯进程内无外部依赖实现** | 限流（令牌桶 + `tokio::sync::Semaphore`）、熔断（按秒分桶定长环形滑动窗口）、异常实例摘除（Outlier Detection）、重试预算与 `least_connections` 原子计数全部在 `velox-mesh/src/protection/` 与 `discovery.rs` 中基于标准库 + 既有 workspace 依赖实现，**零新增 `[workspace.dependencies]` 条目**。 |
| D2 | **保护状态局限于单宿主机进程内** | 熔断、限流、摘除计数与重置操作均为单 mesh 进程内存状态，不跨宿主机同步、不持久化（重启以 TOML 配置收敛），符合 per-host daemon 架构定位；跨机配额协同不纳入 v0.x。 |
| D3 | **默认零回归配置策略** | `[load_balancer].strategy` 默认 `"round_robin"`；`[protection.default]` 下限流、熔断、异常摘除、重试全部默认 `enabled = false`，支持 `[protection.services.<name>]` 按服务覆写；全量配置走 TOML + `VELOX_MESH__*` 覆盖 + 启动期 fail-fast 校验。 |
| D4 | **发现模式默认切换为 `watch`** | `[registry].discovery_mode` 默认 `"watch"`（消费 `velox-registry` v0.2 `GET /api/v1/registry/watch`），消除 0~5s 实例下线黑洞；保留 `"poll"` 作为兼容与排障逃生模式；watch 断连时按指数退避 + full jitter 重连，同时完整保留既有「最后快照只读降级」语义。 |
| D5 | **管线分层与 001 / 002 正交约束** | 在 `proxy::forward()` 既有五步管线中，001 探测分支（`X-Velox-Trace-Probe: 1`）保持前置截断（不消耗限流、不计入熔断/摘除、不触发重试）；保护链顺序为「限流 → 熔断 → 选例（LB + Outlier + Panic 阈值）→ 转发与安全重试」；对 002 `RequestClass::Streaming` 请求禁止跨实例重试，并发许可与实例 `in-flight` 计数绑定至 `InflightGuard` 在流结束或断连时释放；单实例内 `h3→h2→h1` 连接期回退属传输协商，不消耗跨实例重试次数。 |
| D6 | **安全重试与防风暴边界** | 仅允许对幂等方法（默认 `GET/HEAD/OPTIONS`）、非流式可重放请求体、连接/可重放状态码（默认 `502/503/504`）在单请求总超时剩余预算内**切换不同实例**重试；引入滑动窗口重试预算（默认占比 `0.2` + 低流量保底 `10`），防止下游故障时重试放大流量。 |
| D7 | **错误码与管理面契约** | 数据面新增两项稳定错误码：`429 rate_limited`、`503 circuit_open`（延续 `{"code","message"}`）；管理面（`:8101`）向后兼容扩展 `GET /api/v1/mesh/status`（新增 `discovery_mode`/`watch_state`/`watch_index`），新增 `GET /api/v1/mesh/protection`（保护态势查询）与 `POST /api/v1/mesh/protection/{service}/reset`（人工复位熔断与摘除表逃生门）。 |
| D8 | **可注入时钟防测试抖动** | 保护模块内部所有时间读取（滑动窗口、冷却期、令牌补充、摘除到期）通过 `Clock` trait 抽象（生产 `SystemClock`，测试 `MockClock`），避免单测依赖 `sleep` 导致 flaky。 |

## 关键机制与口径摘要

- **失败归因口径**：熔断器将上游连接失败、超时与 `5xx` 计为失败，`2xx/3xx/4xx` 计为成功，本地限流 `429` 不计入熔断样本；异常实例摘除（Outlier）按连续失败次数触发，退避时长 `min(max_ejection_secs, base_ejection_secs * 2^(count-1))`，并受 `max_ejection_percent`（默认 50%）Panic 阈值兜底，避免全实例摘除造成自我拒绝服务。
- **内存边界**：`Discovery` 安装新快照时清理已离线 `instance_id` 的摘除记录与 `in-flight` 计数器；保护状态按服务惰性创建、按配置或活跃服务有界维护，杜绝长运行内存泄漏。
- **配置来源范围**：本期保护策略与 LB 配置继续走 `velox-mesh` 本地 TOML（沿用 ADR 0006 D8 口径）；经 `velox-config` 中心化热下发待 `velox-config` watch 能力落地后另立 ADR 演进。

## 备选方案（已否决）

| 备选 | 否决理由 |
|------|----------|
| 引入第三方治理框架（如 `tower::limit` + `governor` + 外部熔断 crate） | 需新增多个 workspace 依赖并引入额外锁/任务模型；velox 需求边界清晰，自实现约数百行即可精确控制 `Clock` 注入、`InflightGuard` 流式释放与快照联动清理，维护成本更低。 |
| 熔断与限流状态经 `velox-config` / Redis 跨宿主机共享 | 违背数据面热路径不依赖外部组件（`velox-mono/docs/architecture.md` §3.2）与轻量部署目标；跨机同步延迟与一致性复杂度得不偿失。 |
| 保持默认 `poll_secs = 5`、仅将 `watch` 作为可选开关 | 无法在默认体验下消除实例下线流量黑洞；`velox-registry` v0.2 watch 已验证稳定，设为默认并保留 `poll` 逃生门收益最大。 |
| 仅做服务级熔断、不做实例级异常摘除 | 单节点故障场景（如 3 个实例坏 1 个，错误率 33% 未达 50% 熔断线）无法被服务级熔断拦截，必须分层治理。 |
| 允许对所有 HTTP 方法或流式请求自动重试 | 非幂等方法（`POST`）重试会导致重复写入，流式请求已发部分字节无法安全重放，存在数据一致性风险。 |

## 后果

- **正面**：`velox-mesh` 补齐生产必需的故障隔离、过载保护、动态负载分配与毫秒级实例感知；零新增外部依赖；零配置启动行为完全兼容存量业务与 001/002/demo 验收；管理面具备可观测与人工应急复位能力。
- **负面 / 取舍**：保护状态不跨宿主机共享，多宿主机部署下各机独立判定熔断与限流配额；运行时经 `/reset` 或策略调优暂不持久化（中心化下发留待下一阶段）；`watch` 模式下 mesh 与 registry 之间会保持一条长连接（已有优雅退出取消通道兜底）。
- **文档治理影响**：代码实施前须同步更新 `velox-mono/docs/subsystems.md`（velox-mesh 职责表、API 概览、配置示例与演进路线）及 `velox-mono/docs/architecture.md` §3.3（mesh → registry 通信口径由周期 pull 更新为 watch 推送为主、poll 兼容）。

## 参考

- 需求规格草案：`velox-mono/docs/specs/005-mesh-resilience-watch/01-requirements.md`
- 既有架构基线：`velox-mono/docs/architecture.md`、`velox-mono/docs/subsystems.md`
- 相关 ADR：`velox-mono/docs/adr/0006-mesh-protocol-plugins.md`、`velox-mono/docs/adr/0007-multi-language-client-sdk.md`
- 既有 registry watch 契约：`velox-mono/docs/specs/003-velox-client/semantic-spec.md`
