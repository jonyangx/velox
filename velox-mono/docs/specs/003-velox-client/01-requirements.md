# 需求分析：velox-client 多语言客户端子系统（Java / TypeScript / Python / Go / Rust 接入 SDK）

> 变更身份：CHANGE_ID=003-velox-client | TRACK=brd | 风险档=Standard（SA 复核**维持**，初判 Standard；GATE1 终审）
> DOMAIN_ID=001-client-access | 路径变体=完整（BRD × Standard）
> 需求来源：velox-mono/docs/brd/005-velox-client.md（BRD-005 原件，未跟踪不入库）——原文（verbatim，BRD §0）：「新建velox-client客户端子系统，用于构建适合不同语言接入velox系统生态，主流语言要支持java/typescript/python/go/rust」
> 上游裁决登记：BRD §7 待澄清问题 Q1–Q12 **尚未裁决**——本文 §7 逐条登记并附 BRD 建议默认方案与 SA 倾向，由 GATE1 裁决闭合；SA 不自行闭合（另有 SA 新增发现 Q13，见 §7.13）。
> 语义漂移说明：任务文本携带的原文与 BRD §0 verbatim 一致，无漂移。BRD §3 已把原话澄清为六条业务约束（C1–C6），本文以 BRD 为基准展开，不引入 BRD 之外的语义。

---

## 1. 背景与目标

### 1.1 现状（代码事实，只读抽查核实）

- **接入逻辑手写且重复**：workspace 内仅有的两个 Rust 示例服务各自维护一份接入逻辑——`velox-demo/provider/src/lifecycle.rs` 与 `velox-demo/consumer/src/lifecycle.rs`（注册/心跳/注销逻辑各重复实现一遍，各 9 处相关调用点）；Library-First（章程 I 项目化 Common-First）视角下这是「接入逻辑未沉淀共享库」的实证。
- **接入面契约已稳定可封装**（三件套只读抽查）：
  - registry（:8300）：`velox-registry/src/api.rs:37-54` 注册 `POST /api/v1/registry/services/{name}/instances`、心跳 `PUT .../instances/{id}/heartbeat`、注销 `DELETE .../instances/{id}`、发现 `GET /api/v1/registry/services`（含 `?healthy=true` 过滤）、watch 长轮询 `GET /api/v1/registry/watch?index={n}&timeout_secs={t}`（index 相等挂起/超时 200 空转/响应内 index 纠正；缺省 30s、上限 300s，见 `velox-registry/src/api.rs:485-488` 边界测试与 velox-mono/docs/subsystems.md「API 概览 v0.2」）；心跳 TTL 默认 30s（`velox-registry/src/config.rs:48`）。
  - config（:8200）：`velox-config/src/api.rs:33-45` 读面 `GET /api/v1/config/{namespace}`、`GET /api/v1/config/{namespace}/{key}`、`GET /api/v1/config`；业务路由挂并发限流层（`limit.rs`，默认单实例 10 并发，超限 429 `too_many_requests`），`/healthz` 豁免；**服务端无 watch/变更监听端点**（subsystems.md 列为 v0.2 规划）。
  - mesh（:8100 数据面 / :8101 管理面）：`velox-mesh/src/api.rs:26-28` 数据面 `ANY /proxy/{service}` 与 `/proxy/{service}/{*rest}`；管理面 `:8101` 路由/插件/状态端点（`api.rs:36-40`，**不在封装范围**，见 C3）。
  - 错误契约：统一 `{"code": "<稳定标识>", "message": "..."}`，`code` 可编程处理（velox-mono/docs/development.md:83-86；实证 `velox-registry/src/error.rs:37-59`）；全 JSON snake_case、路径前缀 `/api/v1/`。
- **构建与治理基线**：仓库根 = Cargo workspace 根，成员见根 `Cargo.toml`（velox-mesh / velox-config / velox-registry / velox-demo/{provider,consumer,fixture-protocols} / velox-common），**velox-client 不在成员列表**；`velox-client/` 空目录已存在于仓库根（本工序 `ls` 实证，0 个文件）；MSRV = 1.80（`rust-toolchain.toml` + 根 `Cargo.toml` `rust-version`）；HTTP 客户端 `reqwest 0.12` 已声明于 `[workspace.dependencies]`（Rust client 可复用，零新增或极少新增）；交付门槛 = 仓库根四条 cargo 命令（velox-mono/memory/constitution.md Clarifications #1）；宪章 Directory Structure 为 NON-NEGOTIABLE 且 Clarifications #5 规定「仓库根不新增文件/目录」（新增 `clients/<lang>/` 与之冲突，BRD §6 已预登记，处置见 §8.3）；ADR 目录现状 0001–0004、0006（0005 编号缺位），BRD 建议新 ADR 编号 0007；velox-mono/docs/domains/ 目录当前为空，DOMAIN_ID=001-client-access 为编排者预分配，无编号冲突。

### 1.2 目标

1. 新增 **velox-client 子系统 = 多语言官方客户端库集合（SDK）**，把「如何正确接入 velox」固化为库行为（心跳调度、TTL 对齐、退避、降级、错误解析），使接入正确性由验收保障而非各团队自律（BRD §1）。
2. 五语言（Rust / Go / Java / TypeScript / Python）全部为承诺交付矩阵（BRD §2.2 R1–R5、§3 C2），Rust 版作为参考实现先行并供 workspace 内业务复用；其余四语按参考实现平移（批次属 Q2，待 GATE1 裁决）。
3. 封装对象 = 既有 velox 接入面契约（BRD §2.3 能力矩阵 A1–A8），**服务端三件套零改造**为前提；SDK 是 HTTP + JSON 客户端封装，不是常驻运行时服务（无进程、无端口、无新部署单元，拓扑零变化，C1）。
4. velox-demo 两示例服务迁移到 Rust client，作为 workspace 内复用与回归锚点（BRD §4 做·第 5 条；范围属 Q11，待裁决）。

## 2. 功能需求

> 每条含「作为谁 / 在什么场景 / 期望什么行为」。批次与优先级标注依赖 §7 Q2/Q3 的 GATE1 裁决；「五语」指 R1–R5 全部承诺语言（C2、C4：行为一致是硬约束，差异仅限各语言惯用 API 形态）。

### FR-1 子系统落地与交付形态（C1 / C2；R1–R5）

- **作为** velox 项目维护者，**在**新增客户端子系统时，**期望** velox-client 以「每个语言一个库制品 + 仓库内源码」形态交付：Rust = workspace 顶层 crate（默认方案落位 `velox-client/`，Q1）；Go / Java / TypeScript / Python = 仓库内源码目录（默认方案 `clients/{go,java,typescript,python}/`，Q1）；**不引入**新进程、新端口、新部署单元；
- 子系统落位的前置条件 = §8.3 治理前置三件（subsystems.md 新条目 + ADR 0007 + 宪章 Directory Structure 修订）完成，先于任何代码合入；
- 仓库布局细节、交付批次以 Q1/Q2 裁决为准；裁决前本文按「建议默认方案」表述。

### FR-2 注册生命周期封装（A1；C6 心跳口径）

- **作为**业务服务开发者（五语任一），**在**服务启动接入 registry 时，**期望**SDK 提供 register（`POST /api/v1/registry/services/{name}/instances`）→ **内置自动心跳调度**（默认间隔 = heartbeat_ttl/3，30s TTL → 10s，可配；Q5 默认方案：SDK 内置后台任务 + 优雅退出 + 暴露启停句柄）→ graceful deregister（`DELETE .../instances/{id}`）的完整生命周期 API；
- 心跳失败按退避重试，实例不因瞬时控制面抖动被误剔（A1 原文约束）；
- 进程退出语义（Q6 默认方案）：显式 `deregister()` 为主 API；另提供各语言惯用的尽力而为自动钩子（Rust Drop / Java shutdown hook / Python atexit / TS·Go 进程信号钩子）作兜底，规格内统一「尽力而为自动注销 + 显式 API 兜底」。

### FR-3 服务发现封装（A2）

- **作为**业务服务开发者，**在**需要调用其他服务前查询可用实例时，**期望**SDK 提供 `GET /api/v1/registry/services` 与 `GET .../services/{name}/instances?healthy=true` 的封装，支持单次查询，并提供可选的本地快照缓存（供 A8 降级使用）。

### FR-4 发现订阅封装（A3）

- **作为**业务服务开发者，**在**需要感知服务实例变更时，**期望**SDK 封装 watch 长轮询协议（`GET /api/v1/registry/watch?index={n}&timeout_secs={t}`）：index 相等挂起、变更及时返回、超时 200 空转、响应内 index 纠正、timeout 上限 300s 均正确处理；以回调或异步流形态暴露（语言惯用）；
- 优先级属 Q3 裁决（默认方案：紧随首批同需求内交付）。

### FR-5 配置读取封装（A4；Q4 约束）

- **作为**业务服务开发者，**在**启动与运行期读取配置时，**期望**SDK 提供 `GET /api/v1/config/{namespace}`（namespace 整读）与 `GET /api/v1/config/{namespace}/{key}`（单键）的封装；
- config 限流（默认单实例 10 并发，超限 429 `too_many_requests`）按可重试错误类别做退避处理，不向业务抛瞬时限流错（可重试类别口径统一进语义规格，见 FR-10）；
- **配置变更监听**：config 服务端尚无 watch API，SDK 首批只做**显式拉取 + 应用层轮询 helper**（间隔可配，Q4 默认方案）；服务端 watch 落地后另行小需求流升级，不在本需求内夹带服务端改造。

### FR-6 mesh 调用封装（A5；Q7）

- **作为**业务服务开发者，**在**经 mesh 数据面调用其他服务时，**期望**SDK 提供「服务名 → mesh URL」的便捷调用封装（`ANY /proxy/{service}/*path`，数据面默认 `http://127.0.0.1:8100`，环境变量/构造参数可覆盖，Q7 默认方案：不经 velox-config 分发）；请求超时可配；非 2xx 响应解析为结构化错误（含稳定 code）；
- SDK **不**重复实现负载均衡、熔断、服务间编排（mesh 已承担，BRD §4 不做·第 8 条）。

### FR-7 统一错误契约封装（A6）

- **作为**业务服务开发者，**在**处理三件套返回的非 2xx 响应时，**期望**五语 SDK 的错误对象统一保留稳定 `code` 标识（如 `instance_not_found` / `too_many_requests` / `invalid_parameter`，可编程分支），`message` 仅作展示不做本地化；对非 JSON 响应或缺失 code 字段的异常响应，SDK 归一到明确的「未知响应」错误类别（含 HTTP 状态码），不崩溃。

### FR-8 可编程 header 注入点（A7）

- **作为**平台/中间件开发者，**在**未来需要统一注入 Trace 上下文（如 W3C Trace Context）或鉴权头时，**期望**五语 SDK 在所有出站请求上预留统一的 header 注入点（扩展点接口）；**本需求不实现**任何具体方案（BRD §4 不做·第 5 条：鉴权/mTLS 随核心 v0.3 另行跟进）。

### FR-9 降级语义（A8；C6）

- **作为**业务服务开发者，**在**registry/config 控制面短暂不可用时，**期望**SDK 与 mesh 既有降级口径一致（architecture.md §3.2）：只读能力按**最后快照只读降级**（启用缓存/快照时）、恢复后自动重连；写操作（注册/心跳/注销）**立即得到明确错误**（不挂死），由 SDK 后台任务按退避重试，控制面恢复后自动续约，实例不被误剔。

### FR-10 跨语言行为一致性语义规格（C4；Q12）

- **作为** velox 项目维护者与五语接入方，**在**多语言并行接入时，**期望**存在**一份语言无关的语义规格文档**（规格载体默认 = Rust 参考实现 + docs/specs 工件内规格文档，Q12），冻结以下统一口径并由跨语言一致断言测试保障：心跳调度口径（默认 TTL/3）、退避策略、可重试错误类别（含 429）、降级语义、错误解析规则；禁止各语言自由发挥；差异仅限各语言惯用 API 形态（同步/异步模型、类型系统习惯、包管理器）；
- 一致断言场景清单在该规格中冻结（Q12 默认方案：GATE2 冻结）。

### FR-11 velox-demo 迁移为 Rust client 复用锚点（Q11 默认方案）

- **作为** velox 项目维护者，**在**Rust 参考实现完成后，**期望**velox-demo 的两示例服务（`velox-demo/provider`、`velox-demo/consumer`）迁移到使用 Rust client，消解现存两份手写 `lifecycle.rs` 的重复接入逻辑，并作为 workspace 内复用与端到端回归锚点；
- 迁移后服务**外部行为不变**（对 registry/config/mesh 的调用契约不变，仅实现方式从手写 HTTP 换为 SDK）；
- mesh / registry / config 内部 HTTP 调用**不**强制迁移（Q11 默认方案：避免大范围重构耦合本需求）。

### FR-12 各语言接入文档与最小示例

- **作为**五语接入方，**在**评估与接入 SDK 时，**期望**每语言交付 README / 接入指南（含最小可运行示例：注册 → 心跳 → mesh 调用 → 注销全链路），示例与语义规格一致（BRD §4 做·第 4 条）。

## 3. 非功能需求

- **NFR-1 轻依赖底线（C5）**：各语言 SDK 只依赖语言标准库 HTTP 客户端或该语言最通用的轻量 HTTP 库 + JSON 编解码；禁止 gRPC、消息队列、原生扩展（native module）、框架级依赖。Rust 版复用既有 `reqwest`（根 `Cargo.toml` `[workspace.dependencies]` 已声明 0.12），预期零新增或极少新增，且任何新增必须声明于 `[workspace.dependencies]`（章程依赖纪律）。交付前依赖清单评审通过（BRD §5.6）。
- **NFR-2 性能开销（量化，建议值待 GATE1/GATE2 确认）**：SDK 封装层自身引入的额外开销（不含网络传输与服务端处理）单次调用 P99 < 1ms；单实例客户端空闲态（仅心跳调度 + 启用缓存）内存增量 < 10MB；心跳调度器在默认间隔（10s）下 CPU 占用可忽略（长稳测试中空闲 CPU < 1%）。SDK 不得显著放大对三件套的请求量（心跳按 TTL/3 即约 3 次/TTL·实例，watch 单连接长轮询）。
- **NFR-3 资源与退出安全**：所有后台任务（心跳、退避重试、watch 轮询）必须有优雅退出通道（章程对后台任务的硬性要求）；重复 `deregister()` 幂等（已注销再调返回明确结果不报错崩溃）；无 goroutine / thread / timer 泄漏（长稳测试断言资源数稳定）。
- **NFR-4 可观测性**：错误对象保留稳定 `code`（FR-7）；SDK 关键事件（注册成功/失败、心跳失败与退避、降级切换、恢复续约、自动注销兜底触发）提供语言惯用的日志接口或钩子，日志不含敏感信息（见 NFR-7）。
- **NFR-5 兼容性**：语言版本基线按 Q10 默认方案：Java 17+ / TypeScript Node.js 18+ / Python 3.10+ / Go 1.22+ / Rust = workspace MSRV 1.80（`rust-toolchain.toml` 事实），GATE1 定稿；官方维护「SDK 版本 × velox 核心版本」兼容矩阵，以 `/api/v1/` 契约与稳定错误码为准绳，随每次核心契约变更评审（Q9 默认方案：各语言独立 semver）。
- **NFR-6 交付门槛扩展（治理前置，待裁决）**：现行门槛 = 仓库根四条 cargo 命令全绿（`cargo build --workspace` / `cargo test --workspace` / `cargo fmt --all --check` / `cargo clippy --workspace --all-targets -- -D warnings`，章程 Clarifications #1），**不覆盖非 Rust 语言**；须增补各语言构建/测试检查（如 `go test` / `mvn verify` / `npm test` / `pytest`）为交付门槛一部分——属章程级修订，BRD §6 建议 GATE1 一并裁决；裁决前 Rust 侧仍以四命令全绿为底线。
- **NFR-7 安全**：v0.x 核心无鉴权，SDK 不实现鉴权/mTLS/多租户（仅 FR-8 注入点）；SDK 日志与错误信息不得记录完整鉴权头/凭据类内容；传输为内网明文 HTTP，与核心现状一致（mTLS 随核心 v0.3 规划另行跟进）。

## 4. 验收标准（与 FR 编号对应，每条附可判定验证方式）

> 验证方式分级：`UT`=单元测试、`IT`=集成测试（起真实三件套，可用 `scripts/run.sh start/stop` 起停）、`CONS`=跨语言一致断言（同一场景断言在五语全部成立，场景清单按 FR-10 规格冻结）、`BUILD`=构建/门槛命令、`DOC`=文档检查、`GOV`=治理工件检查。批次相关 AC 的执行时点服从 Q2 裁决（Rust 先行，四语分批），但**判定口径不变**。

- **AC-1（FR-1）** Given 治理前置三件完成（subsystems.md 含 velox-client 条目、ADR 0007 合入、宪章 Directory Structure 修订并同步 AGENTS.md），When 检查仓库与构建，Then：① `rg '"velox-client"' Cargo.toml` 命中 workspace members；② 五语目录落位与 Q1 裁决一致（默认：`velox-client/` + `clients/{java,typescript,python,go}/`）；③ `scripts/run.sh status` 无新增常驻服务条目（无新进程/端口）；④ `GOV`：docs/subsystems.md、docs/adr/0007-*、constitution.md 三处工件存在且相互一致。
- **AC-2（FR-2）** Given 五语示例程序各自面向同一 registry 实例，When 依次执行 register → 观察 ≥2 个心跳周期 → graceful deregister，Then：① 注册后 `GET /api/v1/registry/services/{name}/instances` 出现该实例（`IT`）；② 心跳间隔实测 ≈ heartbeat_ttl/3（可配生效，`IT` 读 registry 侧心跳时间戳或 SDK 侧埋点）；③ 注销后实例列表不含该实例，registry 无残留（`IT`）；④ 注入连续 3 次心跳失败（控制面瞬时不可用）后恢复，实例未被 TTL 剔除（`IT` 故障注入）；⑤ `UT`：心跳间隔、退避序列为配置驱动且默认值 = TTL/3。
- **AC-3（FR-3）** Given registry 内预置 2 服务 3 实例（含 1 不健康），When 调 SDK 发现 API，Then：① 服务列表返回 2 服务；② healthy 过滤只返回健康实例（`IT`）；③ 启用缓存时二次读取命中快照且可显式刷新（`UT`/`IT`）。
- **AC-4（FR-4）** Given watch 会话已建立（index=i），When：① 无变更挂起到超时 → SDK 收到 200 空转并继续下一轮；② 期间发生变更 → 及时（≤ 1 个长轮询周期）收到变更与新 index；③ 服务端响应内 index 与本地不一致 → SDK 以响应 index 纠正本地游标；④ 请求 timeout_secs 被钳制在 ≤ 300s（上超限请求不发出或按规格处理），Then 以上四分支断言在五语全部成立（`CONS`+`IT`，对应 `velox-registry/src/api.rs:446-488` 既有服务端行为）。
- **AC-5（FR-5）** Given config 写入 ns/k1=v1、k2=v2，When SDK 读 namespace 与单键，Then 返回值与写入一致（`IT`）；When 并发压至限流阈值触发 429 `too_many_requests`，Then SDK 按退避重试消化、最终成功且不向业务抛瞬时限流错（`IT` 限流注入）；轮询 helper 以可配间隔触发回调/刷新（`UT`）。
- **AC-6（FR-6）** Given demo-provider 经 SDK 注册且 mesh 已起，When 五语任一 SDK 以服务名调用 `GET /proxy/demo-provider/greeting`（或既有 demo 路径），Then 收到 2xx 业务响应（`IT`，即 BRD §5.5）；When 上游返回非 2xx，Then 得到含稳定 code 的结构化错误对象（`CONS`）；mesh 地址默认 `http://127.0.0.1:8100` 且可经环境变量/构造参数覆盖（`UT`）。
- **AC-7（FR-7）** Given 三件套返回各稳定错误码样例（`instance_not_found` / `service_not_found` / `too_many_requests` / `invalid_parameter`）及非 JSON 响应、缺 code 字段响应，When SDK 解析，Then 前者 code 与服务端一致可编程分支，后两者归一为「未知响应」类别并保留 HTTP 状态码，五语一致（`CONS`+`UT`）。
- **AC-8（FR-8）** When 检查五语 SDK 公开 API 与实现，Then 存在统一 header 注入点且注入 header 出现在所有出站请求上；默认不注入任何头（`UT`+`IT` 抓包断言）。
- **AC-9（FR-9）** Given 启用快照缓存且控制面可注入故障，When registry+config 同时短暂不可用（如停服 30s）：① 只读调用返回最后快照数据并带降级标识；② 写调用立即返回明确错误（无挂死，响应时限 < 配置超时）；③ 恢复后只读自动重连成功、写后台任务完成续约、实例未被误剔；④ SDK 全程无崩溃、无死锁、无资源泄漏，Then 全部成立且五语一致（`CONS`+`IT` 故障注入，即 BRD §5.3）。
- **AC-10（FR-10）** `DOC`+`GOV`：语义规格文档存在且冻结心跳口径/退避策略/可重试错误类别/降级语义/错误解析五项口径与一致断言场景清单（GATE2 冻结时点核验）；`CONS`：§5 业务验收期望 1–5 对应场景断言在五语全部通过。
- **AC-11（FR-11）** Given demo 两服务迁移到 Rust client，When 执行仓库根四条 cargo 命令与 demo 端到端场景，Then：① 四命令全绿、既有全部测试零回归（`BUILD`，章程 III 底线）；② 端到端场景（启动三件套 + provider/consumer → 注册 → 心跳 → mesh 调用成功 → graceful 注销 → registry 无残留实例）全绿（`IT`；端到端脚本入口见 §7.13 Q13 裁决）；③ `rg -c "reqwest" velox-demo/{provider,consumer}/src/lifecycle.rs` 类手写接入逻辑消解（文件删除或降为薄调用，`BUILD`+代码检查）。
- **AC-12（FR-12）** `DOC`：每语言存在 README/接入指南且含最小可运行示例；示例代码可按文档步骤在端口就绪的三件套上跑通（抽查至少 Rust + 一门非 Rust 语言实跑）。
- **AC-13（NFR-1）** `GOV`：五语依赖清单（go.mod / pom.xml 或 build.gradle / package.json / pyproject.toml / Cargo.toml）评审通过：无 gRPC / MQ / 原生扩展 / 框架级依赖；Rust 新增依赖（如有）全部声明于根 `[workspace.dependencies]`。
- **AC-14（NFR-2）** 基准脚本或测试实测：封装层单次调用额外开销 P99 < 1ms（不含网络）；空闲内存增量 < 10MB；长稳（≥30min）空闲 CPU < 1%（`IT`/基准，建议值经 GATE1 确认后即为判定线）。
- **AC-15（NFR-3）** 长稳与压力测试断言：优雅退出后线程/goroutine/timer 数回落基线；重复 `deregister()` 幂等（`UT`+`IT`）。
- **AC-16（NFR-5/6）** `BUILD`：各语言在 Q10 定稿基线版本上构建与测试通过；Rust 四命令全绿；各语言检查命令（Q-治理裁决后）纳入门槛脚本并可执行。

## 5. 边界与异常场景

1. **控制面不可用（启动期）**：register 时 registry 不可用 → 明确错误立即返回（不无限阻塞），由业务决定重试或退出；SDK 不静默吞错。
2. **控制面不可用（运行期）**：见 FR-9/AC-9（只读降级 + 写快速失败 + 后台退避重试 + 恢复自动续约）。降级期间快照为空（未启用缓存或从未成功拉取）→ 只读调用返回明确「无快照」错误而非空数据误用。
3. **限流（429 `too_many_requests`）**：按可重试类别退避；退避上限与最大重试次数可配；超限后向业务抛明确错误（不无限重试）。
4. **watch 协议边界**：index 非法（负数/超精度整数）→ 服务端 400，SDK 归一为参数错误；`timeout_secs` 缺省 30s、上限 300s，SDK 钳制；长轮询连接被中间设备断开 → 自动重建会话（以响应 index 恢复游标），不丢变更窗口之外的状态。
5. **响应异常**：非 JSON body、缺 `code` 字段、HTTP 5xx、网络超时/连接拒绝 → 均归一到结构化错误类别（FR-7/AC-7），不 panic、不崩溃（异常安全是 CONS 场景的隐含断言）。
6. **并发与线程安全**：同一客户端实例被多线程/多协程并发使用（发现、调用、注册生命周期并行）→ 五语按各自内存模型保证安全（Rust `Send+Sync`、Go 并发安全、Java 线程安全、TS 单线程事件循环语义 + Python 线程安全口径），具体口径进语义规格（FR-10）。
7. **生命周期边界**：未 register 先 deregister → 明确错误或幂等成功（规格统一，进 FR-10 口径）；register 重复调用 → 以新实例覆盖或明确错误（规格统一）；进程未 deregister 即退出 → 尽力而为自动钩子兜底（Q6），实例最终由 registry TTL 剔除兜底（SDK 不假设钩子必然成功）。
8. **配置边界**：namespace/key 不存在 → 服务端 404（`code` 如 `namespace_not_found`/`key_not_found`，以服务端错误契约为准），SDK 透传稳定 code；轮询 helper 间隔非法值（≤0）→ 构造期参数校验拒绝。
9. **地址与网络配置边界**：mesh 地址/registry 地址/config 地址非法 URL → 构造期校验拒绝；环境变量与构造参数同时存在 → 构造参数优先（优先级进规格）。
10. **权限**：v0.x 三件套无鉴权，SDK 无凭据管理面；未来鉴权仅经 FR-8 注入点，SDK 不存储/刷新凭据（本需求内）。
11. **国际化**：错误 `code` 为英文稳定标识（编程用），`message` 透传服务端原文、SDK 不做本地化翻译；文档中文为主、代码标识符英文（项目纪律）。
12. **服务端契约演进**：三件套 `/api/v1/` 契约或稳定错误码变更 → SDK 经兼容矩阵（NFR-5）跟进；本需求内 SDK 对服务端**零改造**，封装过程发现契约缺口（如 config watch）一律另行立需求流（BRD §4 不做·第 1 条）。

## 6. 范围外（引 BRD §4「不做」清单，权威口径）

以下均**不在本需求内**（BRD §4，逐条照录）：

1. registry / config / mesh 服务端任何改造（封装中发现契约缺口——如 config watch——另行立需求流，不夹带）；
2. 管理面封装（mesh :8101 API、控制面运维操作）与平台工具（CLI / GUI / 控制台）；
3. 五语言之外的语言绑定（C++ / Ruby / PHP / .NET 等，列后置演进）；
4. 框架深度集成（Spring Boot starter、FastAPI 插件、Express 中间件等，列后置演进）；
5. 鉴权 / mTLS / 多租户（v0.x 核心无鉴权，SDK 仅留 A7 注入点；随核心 v0.3 mTLS 规划另行跟进）；
6. 发布到公网仓库（Maven Central / npm / PyPI / crates.io 发布链、CI 凭据管理，列后置演进，Q8）；
7. 性能基准 / 压测工具集（本需求的 NFR-2 实测仅作为验收证据的最小基准，不交付通用压测工具）；
8. 业务侧服务治理逻辑（客户端负载均衡、熔断、服务间编排——mesh 已承担，SDK 不重复）。

补充（SA 依据 BRD 语义归纳）：A4 的服务端 watch 能力（config 长轮询）及 SDK 订阅 API 升级、mesh/registry/config 内部 HTTP 调用迁移到 Rust client（Q11 明确不强制）均不在本需求内。

## 7. 待确认问题（逐条附建议默认方案，由 GATE1 裁决闭合；SA 不自行闭合）

> Q1–Q12 照录 BRD §7 的问题与「建议默认方案」，SA 倾向仅供 GATE1 参考。裁决结果须回写本文与后续工件（02-architecture / 03-test-cases 以冻结口径为准）。

- **Q1 仓库布局：Rust crate 与四语言目录的落位**｜BRD 默认：Rust 版 = workspace 顶层 crate `velox-client`（与 velox-mesh 平级，沿用既有布局惯例）；Java/TS/Python/Go = 仓库根 `clients/{java,typescript,python,go}/`，各带本语言构建清单；ADR 0007 固化｜SA 倾向：采纳默认；注意与宪章 Clarifications #5「仓库根不新增文件/目录」的冲突须以宪章修订同步消解（见 §8.3）。
- **Q2 交付批次：五语齐发 vs 分批**｜BRD 默认：分批——Rust 参考实现先行（含 demo 迁移验收），其余四语按参考实现平移分批交付（建议序 Go → Java → TypeScript → Python，可并行）；每语言独立过 GATE3｜SA 倾向：采纳默认（Rust 先行可尽早暴露语义规格缺陷，四语平移成本低）。
- **Q3 能力优先级：A1–A8 是否全为首批**｜BRD 默认：A1/A2/A5/A6 为首批硬性范围；A3（watch 封装）、A7（header 注入点）、A8（降级缓存）紧随其后同需求内交付；A4 监听除外（Q4）｜SA 倾向：采纳默认；本文 FR 编号不预设批次，AC 执行时点服从裁决。
- **Q4 配置变更监听：config 服务端尚无 watch API**｜BRD 默认：SDK 首批只做显式拉取 + 应用层轮询 helper（间隔可配）；config 服务端 watch（长轮询，v0.2 规划口径）落地后以小需求流升级为订阅 API——不在本需求内夹带服务端改造｜SA 倾向：采纳默认（与范围外第 1 条一致）。
- **Q5 心跳调度责任：SDK 内置后台任务 vs 暴露 API 由应用调度**｜BRD 默认：SDK 内置（后台任务 + 优雅退出，对齐章程「后台任务必须有优雅退出通道」），默认间隔 = heartbeat_ttl/3（30s TTL → 10s），可配；暴露启停句柄｜SA 倾向：采纳默认（NFR-3 已按此口径约束）。
- **Q6 进程退出时的注销语义：自动钩子 vs 显式调用**｜BRD 默认：显式 `deregister()` API 为主；另提供各语言惯用的尽力而为自动钩子（Rust Drop / Java shutdown hook / Python atexit / TS·Go 进程信号钩子）作兜底；规格内统一「尽力而为自动注销 + 显式 API 兜底」｜SA 倾向：采纳默认；AC-2 验收以显式 API 为主路径，自动钩子作为边界场景断言（§5.7）。
- **Q7 mesh 地址解析：默认值与配置通道**｜BRD 默认：默认 `http://127.0.0.1:8100`，环境变量/构造参数可覆盖；不经 velox-config 分发（本地配置即可，中心化分发列后置演进）｜SA 倾向：采纳默认；registry/config 地址的默认值与覆盖通道应在语义规格中同口径处理（GATE2 冻结）。
- **Q8 发布通道：monorepo 源码交付 vs 各语言官方仓库**｜BRD 默认：v0.x 源码即交付（业务方经仓库引用 / 子模块 / vendor）；Maven Central / npm / PyPI / crates.io 发布链（CI 凭据、版本同步）列后置演进，需 ADR｜SA 倾向：采纳默认（与范围外第 6 条一致）。
- **Q9 版本策略：五语独立 semver vs 与核心同步版本号**｜BRD 默认：各语言独立 semver；官方维护「SDK 版本 × velox 核心版本」兼容矩阵（以 `/api/v1/` 契约与稳定错误码为准绳），随每次核心契约变更评审｜SA 倾向：采纳默认。
- **Q10 语言版本基线**｜BRD 默认：Java 17+ / TypeScript Node.js 18+ / Python 3.10+ / Go 1.22+ / Rust = workspace MSRV（1.80，随 `rust-toolchain.toml`）；GATE1 定稿｜SA 倾向：采纳默认（Rust 1.80 与仓库 `rust-toolchain.toml` 事实一致）。
- **Q11 workspace 内复用范围：哪些存量代码迁移到 Rust client**｜BRD 默认：velox-demo 两示例服务迁移（作验收锚点）；velox-mesh / registry / config 内部 HTTP 调用不强制迁移（避免大范围重构耦合本需求，另行评估）｜SA 倾向：采纳默认（FR-11/AC-11 按此口径写）。
- **Q12 语义规格载体：五语一致性的「单一规格」放哪**｜BRD 默认：以 Rust 参考实现 + 一份语言无关语义规格文档（docs/specs 工件内）为基准；跨语言一致断言场景清单在该规格中冻结（GATE2）｜SA 倾向：采纳默认；规格文档落位建议 `docs/specs/003-velox-client/` 工件内或其引用的独立规格文件，GATE2 时冻结。
- **Q13（SA 新增发现，非 BRD 原列）端到端验收脚本入口**：BRD §5.7 与本文 AC-11 引用 `scripts/acceptance.sh`，但仓库 `scripts/` 实际只有 `build.sh / common.sh / package.sh / run.sh / test.sh / README.md`（本工序只读实证），**不存在 acceptance.sh**；`scripts/test.sh` = CI 四命令门槛，`scripts/run.sh` = 三件套起停管理。｜建议默认：端到端验收口径改为「`scripts/test.sh`（四命令）+ 基于 `scripts/run.sh` 起停三件套的五语生命周期端到端场景（脚本作为本需求交付物新增，落位与命名由架构阶段定，或按 Q1 裁决归入各语言目录）」；GATE1 明确是否新增 acceptance.sh 及其归属，避免 AC 悬空。

## 8. 影响面（涉及的模块/文件；本工序只读核实，未改动任何代码）

### 8.1 代码与构建面（实现阶段落点，本需求新增/修改）

| 位置 | 现状（核实凭据） | 影响 |
|------|------------------|------|
| `velox-client/`（仓库根） | **已存在且为空目录**（ls 实证，0 文件） | FR-1 默认方案落位：新增 Rust crate（Cargo.toml + src/），入 workspace members |
| 根 `Cargo.toml` | members 现含 7 成员，无 velox-client；`[workspace.dependencies]` 已有 reqwest 0.12 | members 增补 `velox-client`；Rust client 新增依赖（如有）声明于此 |
| `clients/{java,typescript,python,go}/`（仓库根，待 Q1） | 不存在 | 新增四语言源码目录 + 各自构建清单（pom/build.gradle、package.json、pyproject.toml、go.mod） |
| `.gitignore` | 现为 Rust 单生态忽略 | 五语锁文件与依赖缓存（package-lock.json / go.sum / uv.lock 等）需评估（BRD §6 Git/CI 注意） |
| `velox-demo/provider/src/lifecycle.rs`、`velox-demo/consumer/src/lifecycle.rs` | 两份手写接入逻辑（重复实证，rg 各 9 处心跳/注册/注销调用点） | FR-11：迁移为 Rust client 调用（重复消解）；两 crate 的 `Cargo.toml`、`main.rs` 接线随迁 |
| `velox-registry/src/api.rs`、`velox-config/src/api.rs`、`velox-mesh/src/api.rs` | 既有契约入口（只读参照：`/api/v1/` 注册/心跳/注销/发现/watch、config 读写+限流、`/proxy/{service}` 数据面） | **零改造**（范围外第 1 条）；仅作为 SDK 封装契约的权威参照 |
| `scripts/`（build/common/package/run/test） | test.sh=四命令门槛；run.sh=三件套起停；**无 acceptance.sh**（Q13） | 门槛扩展（NFR-6 裁决后）与端到端场景脚本入口待 Q13/Q-治理裁决 |

### 8.2 文档面（velox-mono）

- `docs/subsystems.md`：新增 velox-client 条目（定位 / 做不做 / 无端口）；architecture.md 拓扑图与通信协议表补「业务服务 → SDK → 三件套」接入层表述（BRD §6）。
- `docs/adr/`：新增 **ADR 0007**（编号顺延；目录现状 0001–0004、0006，0005 缺位；宪章 §Directory Structure 中「当前至 0004」文本滞后，可在 0007 工序一并修正——治理文档维护项，不阻塞）。
- `memory/constitution.md`：Directory Structure（NON-NEGOTIABLE）与 Clarifications（#1 交付门槛、#5 仓库根不新增目录）修订；`AGENTS.md` 同步。
- `docs/domains/001-client-access/`：DOMAIN_ID 对应领域文档（由 ease-analysis 流程维护，本工序不产出，仅登记归属）。
- `docs/specs/003-velox-client/`：本五件套工件（01-requirements 本文档；02/03/04/05 由后续工序产出）；语义规格文档按 Q12 落位于此。

### 8.3 治理预登记（BRD §6 → 实施前置条件，架构阶段处置，本阶段不动代码）

1. **子系统边界变更先行**：先改 `docs/subsystems.md`（新增条目）+ 提交 ADR 0007，**再动代码**（AGENTS.md 边界变更流程）；architecture.md 同步。
2. **宪章目录结构修订先行**：新增 `velox-client`（workspace crate）与 `clients/<lang>/`（非 Rust 目录，与 Clarifications #5「仓库根不新增文件/目录」冲突）须走宪章修订（语义化版本递增 + AGENTS.md 同步）。
3. **交付门槛扩展**：四条 cargo 命令不覆盖非 Rust 语言，增补各语言构建/测试检查属**章程级修订**，建议 GATE1 一并裁决（NFR-6 / AC-16）。
4. **workspace 依赖纪律**：Rust client 依赖全部声明于根 `[workspace.dependencies]`（复用 reqwest，预期零新增或极少新增）。
5. **章程一致性**：SDK = HTTP + JSON 客户端封装，与章程 II（全 HTTP+JSON）及 Library-First（章程 I 项目化 Common-First）方向一致；demo 重复 lifecycle.rs 随迁移消解。
6. **Git/CI**：五语言锁文件与缓存策略随实现评估（`.gitignore`、CI 缓存）。

## 9. 风险档评估

**结论：维持 Standard（初判 Standard，SA 复核不升不降；GATE1 终审）。**

- **Standard 信号成立（命中多项）**：
  - 触及共享构建配置：根 `Cargo.toml` workspace members 与 `[workspace.dependencies]` 变更（共享配置）；
  - 跨模块传导：velox-demo 两示例服务迁移（FR-11）波及 demo 三 crate 与既有测试基线；交付门槛扩展传导至全部后续 feature 的验收口径；
  - 引入新依赖：四语言工具链与包管理生态（go.mod / package.json / pyproject.toml / Maven）为仓库**新增依赖面**（NFR-1）；
  - 治理文件级联：subsystems.md / ADR 0007 / constitution.md（NON-NEGOTIABLE 条款）/ AGENTS.md 均需修订（§8.3）。
- **Strict 信号逐项排除**：
  - 数据迁移：无（demo 迁移为代码重构，不涉及持久化数据迁移）；
  - 安全：无（v0.x 无鉴权/mTLS，SDK 仅留注入点，范围外第 5 条）；
  - 公共 API 契约变更：无（三件套服务端零改造，`/api/v1/` 契约与稳定错误码原样封装；SDK 是**新增**制品而非既有契约变更）；
  - 跨系统：无（单仓库内多语言交付，无外部系统集成）；
  - 不可逆操作 / 高可用与事务一致性：无（SDK 为库制品；降级语义为既有 mesh 口径的客户端复刻，不引入新的一致性域）。
- 若 GATE1 裁决引入鉴权/发布链/服务端 watch 夹带等，则档位可能上升，须重新评估。

## 10. 方案设计

不适用（TRACK=brd；方案设计由 F-AA 产出 02-architecture.md）。
