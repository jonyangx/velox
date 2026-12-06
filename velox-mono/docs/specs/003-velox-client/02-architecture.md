# 架构设计：velox-client 多语言客户端子系统（Java / TypeScript / Python / Go / Rust 接入 SDK）

> CHANGE_ID=003-velox-client（不得改号）｜工序 F-AA｜STAGE=AA
> 变更身份：TRACK=brd ｜ 风险档=Standard（GATE1 终审维持）｜ DOMAIN_ID=001-client-access ｜ 路径变体=完整
> 需求原文（verbatim，BRD-005 §0）：「新建velox-client客户端子系统，用于构建适合不同语言接入velox系统生态，主流语言要支持java/typescript/python/go/rust」
> 输入：`velox-mono/docs/specs/003-velox-client/01-requirements.md`（FR-1~12/NFR-1~7/AC-1~16，冻结）＋ `01-requirements-review.md`（GATE1 PASS，Q1–Q13 裁决闭合、观察项 N1–N7）＋ `velox-mono/docs/brd/005-velox-client.md` ＋ `.eases/003-velox-client/context.json`
> 现状基线：主检出 `ab95c5e`（本工序只读抽查全部在该基线完成；代码改动在 worktree `feature/003-velox-client` 进行，本工序不动代码）
> 交叉引用：`03-test-cases.md`（v1 定稿，同波 F-TA-D 产出）——本文 §6.4 冻结其留白（TC-06①②、TC-09④、TC-17、TC-23 场景清单），GATE2 复核

---

## 1. 需求引用（FR/AC 编号映射）

| 需求条目 | 摘要 | 设计落点（章节） |
|---|---|---|
| FR-1 / AC-1 | 子系统落地与交付形态（治理前置先行） | §3.2 批次、§3.4 治理前置 M1、§4.1 目录布局 |
| FR-2 / AC-2 | 注册生命周期封装（内置心跳 TTL/3、退避、优雅注销） | §4.3.2、§4.3.4 |
| FR-3 / AC-3 | 服务发现封装 + 可选快照缓存 | §4.3.2、§4.3.9 |
| FR-4 / AC-4 | watch 长轮询订阅封装（四分支协议） | §4.3.5 |
| FR-5 / AC-5 | 配置读取封装（显式拉取 + 轮询 helper、429 退避） | §4.3.6 |
| FR-6 / AC-6 | mesh 调用封装（服务名→URL、非 2xx 结构化错误） | §4.3.7 |
| FR-7 / AC-7 | 统一错误契约封装（稳定 code、未知响应归一） | §4.3.3 |
| FR-8 / AC-8 | 可编程 header 注入点（预留，不实现具体方案） | §4.3.8 |
| FR-9 / AC-9 | 降级语义（快照只读降级、写快速失败、恢复续约） | §4.3.9 |
| FR-10 / AC-10 | 跨语言语义规格（载体 + 五项口径 + 一致断言场景） | §4.6、§6.4 |
| FR-11 / AC-11 | velox-demo 迁移为 Rust client 复用锚点 | §4.7 |
| FR-12 / AC-12 | 各语言接入文档与最小示例 | §4.8 |
| NFR-1 / AC-13 | 轻依赖底线 | §4.4 依赖选型、§6.5 验证矩阵 |
| NFR-2 / AC-14 | 性能开销量化（判定线 P99<1ms / <10MB / CPU<1%） | §6.5（测量方法与判定线） |
| NFR-3 / AC-15 | 资源与退出安全（优雅退出、幂等、无泄漏） | §4.3.4、§6.5 |
| NFR-4（无独立 AC，N3） | 可观测性（关键事件钩子） | §4.3.8 事件清单 E1–E8（并入语义规格冻结清单，N3 处置） |
| NFR-5 / AC-16 | 兼容性（语言基线、兼容矩阵） | §4.4 基线表、§6.6 门槛矩阵 |
| NFR-6 / AC-16 | 交付门槛扩展（章程级修订） | §3.4、§6.6 |
| NFR-7（无独立 AC，N3） | 安全（日志红线） | §4.3.8 红线规则（并入语义规格） |

AC 与设计断言的对应关系已在上表逐条落位；GATE2 可测性交叉检查以 `03-test-cases.md` TC-01~TC-37 对照本文各节执行。

---

## 2. 现状分析（只读抽查 @ab95c5e，全部实证）

### 2.1 workspace 与构建基线

- 仓库根 = Cargo workspace 根；根 `Cargo.toml` `members` 现含 **7 项**（velox-mesh / velox-config / velox-registry / velox-demo/{provider,consumer,fixture-protocols} / velox-common），**无 velox-client**；`velox-client/` 目录已存在且为**空**（`ls` 实证 0 文件）。
- `[workspace.dependencies]` 已声明 `reqwest = { version = "0.12", default-features = false, features = ["json","rustls-tls","http2","stream"] }`、`tokio`（full）、`serde`/`serde_json`、`thiserror`、`tracing`、`uuid`（v4+serde）、`futures`——Rust SDK 所需依赖**全部已在 workspace 层就绪，预期零新增**。
- `rust-version = "1.80"`（MSRV 兼容下限）；`rust-toolchain.toml` = `channel = "stable"`（注释锁 1.100.0）——**两点口径分开**（N1，Q10 裁决）：代码兼容下限 = 1.80，构建工具链 = stable 频道随 `rust-toolchain.toml`。
- 库 crate 先例：`velox-common`（纯 lib，无 main.rs，`version.workspace = true` 等字段继承 workspace）——velox-client crate 照此惯例。
- 仓库根 `scripts/` = build/common/package/run/test + README；`scripts/test.sh` = 四命令门槛（支持 --lint/--fast/--unit 档位）；`scripts/run.sh` = start/stop/restart/status/logs（core 三件套起停）。**端到端验收脚本实存于 `velox-demo/scripts/acceptance.sh`**（宪章 §IV / AGENTS.md / Q13 修正裁决一致；仓库根不新增 acceptance.sh）。

### 2.2 接入面契约事实（SDK 封装对象，服务端零改造）

| 契约 | 方法与路径 | 请求体 | 响应体 | 服务端错误码（实测） |
|---|---|---|---|---|
| 注册 | `POST /api/v1/registry/services/{name}/instances` | `{"address","port","metadata"}` | `InstanceView`（见 §5.1） | 400 `invalid_parameter` |
| 心跳 | `PUT /api/v1/registry/services/{name}/instances/{id}/heartbeat` | — | `{"ok":true}` | 404 `instance_not_found`（**路由含 {name} 段**，`velox-registry/src/api.rs:47-50`） |
| 注销 | `DELETE /api/v1/registry/services/{name}/instances/{id}` | — | `{"ok":true}` | 404 `instance_not_found` |
| 服务列表 | `GET /api/v1/registry/services` | — | `[string]` | — |
| 实例列表 | `GET /api/v1/registry/services/{name}/instances?healthy=true` | — | `[InstanceView]` | 404 `service_not_found` |
| watch 长轮询 | `GET /api/v1/registry/watch?index={n}&timeout_secs={t}` | — | `{"index":u64,"services":{name:[InstanceView]}}`；index 缺省=立即快照、相等=挂起、不等=立即返回（响应内 index 纠正）；timeout 缺省 30、0 或 >300 → 400 | 400 `invalid_parameter` |
| config 单键 | `GET /api/v1/config/{ns}/{key}` | — | JSON 值原样 | 404 `config_not_found`、400 `invalid_namespace` |
| config 整读 | `GET /api/v1/config/{ns}` | — | `{key: value}`（BTreeMap） | 同上（ns 不存在 → 404 `config_not_found`，`velox-config/src/error.rs:44`） |
| config 列 ns | `GET /api/v1/config` | — | `[string]` | — |
| mesh 数据面 | `ANY /proxy/{service}` 与 `/proxy/{service}/{*rest}`（:8100） | 透传 | 上游响应透传 | 非 velox 契约（mesh 自身错误视实现） |

- 错误契约统一 `{"code":"<稳定标识>","message":"..."}`，全 JSON snake_case（`velox-mono/docs/development.md`）；registry 错误码全集：`instance_not_found` / `service_not_found` / `persist_failed`(500) / `invalid_parameter`；config 错误码全集：`too_many_requests`(429，限流默认单实例 10 并发，`/healthz` 豁免) / `config_not_found` / `invalid_namespace` / `storage_internal_error`(500)。**01 §5.8 所列「namespace_not_found/key_not_found」为示意名，服务端实际稳定 code 为 `config_not_found`**——SDK 按服务端事实透传，语义规格以此为准。
- registry 心跳 TTL 默认 30s（`velox-registry/src/config.rs:48`）；watch 缺省 30s、上限 300s。
- mesh 管理面 `:8101`（routes/status/plugins）**不在封装范围**（C3）。

### 2.3 demo 接入现状（FR-11 迁移对象）

- `velox-demo/provider/src/lifecycle.rs` 与 `velox-demo/consumer/src/lifecycle.rs` **各 179 行、结构相同**：`Lifecycle` struct 持 `RegistryConfig + reqwest::Client`，提供 `register/heartbeat/deregister/run(shutdown watch)`；main.rs 以 `Arc<Lifecycle>` + `tokio::spawn(run)` 接线（provider 实证 5 处引用点）。
- `RegistryConfig { endpoint, service_name, advertise_host, advertise_port, heartbeat_interval_secs(默认 5) }`——demo 以 5s 短心跳加速验收收敛（acceptance.sh 同口径）。
- acceptance.sh（`velox-demo/scripts/acceptance.sh`）覆盖：健康检查 → 注册/发现 → 直连 → 配置热更 → mesh 转发一致性 → 扩容 LB → trace 探测 → SIGKILL 剔除 → SIGTERM 优雅注销；自带短 TTL（6s）加速与每轮隔离运行目录。**迁移后此脚本必须零回归全绿（AC-11②）**。

### 2.4 治理基线

- 宪章 `velox-mono/memory/constitution.md`：Directory Structure（NON-NEGOTIABLE）当前树只列 Rust workspace 布局，且「adr/ 当前至 0004」文本滞后（实存 0001–0004+0006，0005 缺位，N4）；Clarifications #1 = 四条 cargo 命令交付门槛；#5 = 「仓库根不新增文件/目录」——新增 `velox-client/`（crate）与 `clients/<lang>/`（非 Rust 目录）必须走宪章修订（GATE1 §6.2 已裁决增补成立）。
- `docs/adr/` 编号顺延，下一个 = **0007**；AGENTS.md「职责边界变更流程」= 先改 `docs/subsystems.md` + 提交 ADR，再动代码。
- `docs/domains/` 目录为空，DOMAIN_ID=001-client-access 无编号冲突（GATE1 核验属实）。

### 2.5 本机工具链事实（N7 上游留痕，F-DA/TA 执行口径依据）

| 工具 | 本机实测 | 结论 |
|---|---|---|
| java | `21.0.2`（LTS） | ✓ 满足 Q10 基线 Java 17+ |
| Maven | `3.10.2` | ✓ 可执行 `mvn verify` |
| node / npm | `26.13.1` / `11.20.0` | ✓ 满足基线 Node 18+ |
| python3 / pytest | `3.13.0` / `9.1.1` | ✓ 满足基线 Python 3.10+ |
| go | **缺失**：`go` 经 goenv shim（`~/.goenv/shims/go`）指向损坏的 goenv 安装，任何 go 命令报错 | ✗ Go 批次门槛命令本机不可执行 → §6.6 守卫 + 留痕 + 补验口径（GATE1 §6.2④） |
| cargo / rustc | stable 频道（`rust-toolchain.toml`） | ✓ 既有门槛不变 |

---

## 3. 方案总览

### 3.1 一句话方案

**新建「velox-client」库集合子系统：以 Rust crate `velox-client` 为参考实现（workspace 成员），四语言以 `clients/{go,java,typescript,python}/` 源码目录平移同一份语言无关语义规格；SDK 是进程内库（无进程/端口/部署单元），只封装既有 `/api/v1/` HTTP+JSON 契约，服务端三件套零改造；治理前置（subsystems.md + ADR 0007 + 宪章修订）作为 DA 的 M1 提交先于一切代码。**

### 3.2 调用与数据流（拓扑零变化）

```mermaid
flowchart LR
    subgraph 业务进程（五语任一，进程内链接 SDK）
        A[业务代码] --> S[velox-client SDK<br/>生命周期·心跳·发现·配置·mesh·降级·错误]
    end
    S -->|注册/心跳/注销/发现/watch<br/>HTTP+JSON /api/v1/| R[(velox-registry :8300)]
    S -->|读 ns/key、轮询 helper<br/>HTTP+JSON /api/v1/| C[(velox-config :8200)]
    S -->|服务名便捷调用<br/>ANY /proxy/{service}/*path| M[(velox-mesh :8100)]
    M -.发现快照.-> R
    M -->|LB 转发| T[目标业务实例]
```

- SDK 内部后台任务拓扑（每客户端实例）：每个已注册实例 1 个心跳任务；每个 watch 会话 1 个长轮询任务；每个启用的缓存/轮询 helper 至多 1 个刷新任务。全部任务具备优雅退出通道（NFR-3/章程硬性规范），无新增端口与进程。

### 3.3 关键架构决策（D1–D8，ADR 0007 的决策要点，§3.4 由 DA 物化）

| # | 决策 | 内容 | 依据 |
|---|---|---|---|
| D1 | 子系统形态 | 库制品集合，非常驻服务：无进程、无端口、拓扑零变化 | C1；FR-1；AC-1③ |
| D2 | 仓库布局 | Rust = workspace 顶层 crate `velox-client/`；四语 = 仓库根 `clients/{go,java,typescript,python}/`；宪章 Directory Structure 与 Clarifications #5 同步修订（版本 v1.0.0→v1.1.0） | Q1 裁决；GATE1 §6.2 |
| D3 | 封装面 | 只封装既有 `/api/v1/` HTTP+JSON 业务接入面；服务端零改造；mesh 管理面 :8101 不封装 | C3；范围外 1/2；§2.2 事实 |
| D4 | 一致性机制 | 语言无关语义规格 `velox-mono/docs/specs/003-velox-client/semantic-spec.md`（GATE2 冻结）+ 跨语言一致断言场景 S1–S11（§6.4） | C4；Q12；TC-23/24 |
| D5 | 交付批次 | M1 治理 → M2 Rust 参考实现 → M3 demo 迁移 → M4 Go → M5 Java → M6 TypeScript → M7 Python；M4–M7 可并行，每语言独立过 GATE3；判定口径不随批次变化 | Q2 裁决；N7 |
| D6 | 依赖选型 | Rust 复用 workspace reqwest/tokio（零新增）；Go 标准库 net/http+encoding/json（零依赖）；Java JDK HttpClient + Jackson-databind（1 个运行时依赖）；TS fetch+JSON（零运行时依赖）；Python httpx（1 个运行时依赖） | C5/NFR-1；§7 取舍 |
| D7 | 交付门槛扩展 | 章程 Clarifications #1 增补各语言门槛命令；`scripts/test.sh` 增 clients 守卫段（修改既有文件，不新增仓库根脚本）；工具链缺失=显式跳过+留痕，不静默、不失败 | GATE1 §6.2①②④；AC-16「纳入门槛脚本」 |
| D8 | 版本与兼容 | 各语言独立 semver + 「SDK 版本 × velox 核心版本」兼容矩阵（准绳 = `/api/v1/` 契约与稳定错误码）；v0.x 源码交付，无发布链 | Q8/Q9 裁决 |

### 3.4 治理前置三件处置设计（DA 的 M1 提交，先于一切代码提交）

> N6 落地：本节是 **F-DA 的开工前置门**——DA 第一个提交（M1）只含治理工件，M1 未合入前禁止任何 `velox-client/`、`clients/`、demo 迁移代码提交。AC-1④/TC-01 为其机械判据。

**M1 提交清单（一个提交，`docs(mono)` 或按 Conventional Commits scope=mono）：**

1. **`velox-mono/docs/subsystems.md` 新增条目**（插入位置：`## velox-registry` 节之后、`## velox-demo` 节之前，格式随既有节式）：

   > ## velox-client —— 多语言客户端 SDK 集合
   > ### 定位
   > 多语言官方客户端库集合（Rust/Go/Java/TypeScript/Python），把「如何正确接入 velox」固化为库行为（注册生命周期/自动心跳/发现/watch/配置读取/mesh 调用/降级/错误解析）。**是库制品，不是常驻运行时服务**：无进程、无端口、无新部署单元，拓扑零变化。
   > ### 职责边界（做/不做）
   > 做：封装三件套既有业务接入面（registry 写面+发现面+watch、config 读面、mesh 数据面 `/proxy`）；跨语言行为一致性（语义规格 + 一致断言）；各语言接入文档与最小示例。
   > 不做：三件套服务端任何改造；mesh 管理面（:8101）与运维工具封装；负载均衡/熔断/服务编排（mesh 已承担）；鉴权/mTLS/多租户（仅留 header 注入点）；公网发布链（v0.x 源码交付）；五语言之外绑定与框架深度集成（后置演进）。
   > ### 部署模型
   > 业务进程内链接（crate / go module / jar / npm 包 / Python 包）；Rust 版 = workspace crate `velox-client`，其余四语 = 仓库根 `clients/{go,java,typescript,python}/` 源码交付。
   > ### API 概览（封装对象）
   > 复用 velox-registry（注册/心跳/注销/发现/watch v0.2）、velox-config（namespace/key 读 + 限流 429）、velox-mesh（数据面 `/proxy/{service}`）既有契约；统一错误契约 `{"code","message"}` 透传稳定 code。权威口径：`velox-mono/docs/specs/003-velox-client/semantic-spec.md` 与 ADR-0007。
   > ### 关键配置
   > SDK 无服务端配置；客户端设置项（地址/心跳间隔/退避/缓存）见语义规格设置表；默认值对齐三件套缺省（TTL 30s→心跳 10s；registry :8300 / config :8200 / mesh :8100）。
   > ### 演进路线
   > v0.x：五语 SDK + demo 迁移锚点。后置演进：config 服务端 watch 落地后订阅 API 升级（另立需求流）、框架深度集成、公网发布链、鉴权（header 注入点已预留）。

2. **`velox-mono/docs/adr/0007-multi-language-client-sdk.md` 新增**（格式参照 0002：背景/决策/理由/后果/备选已否决），决策要点 = §3.3 D1–D8 全文收录；备选已否决记录 5 项：① sidecar agent 常驻进程（违 C1/拓扑零变化）；② gRPC 统一客户端协议（违章程 II 与 C5）；③ C-ABI 共享核 + FFI 绑定（原生扩展违 C5，五语 FFI 维护成本高）；④ 五语各立仓库（违 Q8 源码交付与 monorepo 纪律）；⑤ 五语齐发不分批（违 Q2：参考实现先行可尽早暴露语义规格缺陷）。ADR 同时**顺带修正**宪章 Directory Structure 中「adr/ 编号顺延，当前至 0004」的滞后文本（N4）——改为「编号顺延（以 `docs/adr/` 目录实际清单为准）」，消除未来再次滞后。

3. **`velox-mono/memory/constitution.md` 修订（章程级，版本 v1.0.0 → v1.1.0，修订记录追加一行）**：
   - **Directory Structure（NON-NEGOTIABLE）**：仓库根树形图增补两行——`velox-client/  # 多语言客户端 SDK（Rust 参考实现，workspace crate）` 与 `clients/{go,java,typescript,python}/  # 非 Rust 语言 SDK 源码目录`；
   - **Clarifications #5 修订**：「仓库根不新增文件/目录」补充例外登记——「宪章 Directory Structure 明文登记的顶层布局项（v1.1.0 增补：`velox-client/`、`clients/`）除外；新增顶层布局仍须走宪章修订」；
   - **Clarifications #1 修订（交付门槛扩展）**：在四条 cargo 命令之后增补——「非 Rust 语言 SDK（`clients/<lang>/`）的交付门槛 = §6.6 命令矩阵（命令矩阵与执行档位由 02-architecture §6.6 冻结，GATE2 复核）；某语言工具链缺失时由门槛脚本显式跳过并留痕（不静默、不失败），该批次 GATE3 前须补验或在遗留问题清单注明」；
   - **AGENTS.md 同步**：子系统总表加 velox-client 行（角色=多语言客户端 SDK 集合，端口=—）；常用命令节补一句「非 Rust SDK 门槛：`bash scripts/test.sh --clients`（逐语言守卫，工具链缺失显式跳过）」。

4. **`velox-mono/docs/architecture.md` 同步**（BRD §6）：拓扑图补「业务服务 → SDK → 三件套」接入层表述（§3.2 的 mermaid 可直接采用）；通信协议表补一行「业务服务→SDK→三件套：HTTP+JSON `/api/v1/`，SDK 进程内库、无端口」。

5. **`velox-mono/docs/specs/003-velox-client/semantic-spec.md` 创建（v1.0，GATE2 冻结转录）**：内容 = 本文 §4.2（设置表）、§4.3.3（错误与重试分类）、§4.6（五项口径 + 场景清单 S1–S11 + 兼容矩阵初版）**逐字转录**，头部标注「冻结：GATE2（003-velox-client 02-architecture-review 引用）；版本 v1.0；变更须走需求流」。五语言 README（FR-12）一律链接此文件。

**M1 完成判据（TC-01④ 机械可查）**：`docs/subsystems.md` 含 velox-client 条目 ∧ `docs/adr/0007-*` 存在 ∧ 宪章 Directory Structure 含 `clients/` 行且版本号已递增 ∧ AGENTS.md 总表含 velox-client 行 ∧ 三者相互一致（做/不做口径一致）。

---

## 4. 模块与接口设计

### 4.1 目录布局（Q1 裁决落位，AC-1② 判据）

```text
仓库根（workspace 构建根）
├── Cargo.toml                    # members 增补 "velox-client"（M2 首个代码提交）
├── velox-client/                 # Rust 参考实现（workspace crate，纯 lib 无 bin）
│   ├── Cargo.toml                # name="velox-client"，字段 workspace 继承（照 velox-common 惯例）
│   ├── src/…                     # §4.3.1 模块树
│   ├── tests/                    # UT 边界 + cons_scenarios.rs（#[ignore]，需核心在跑）
│   └── README.md                 # Rust 接入指南 + 最小示例（FR-12）
├── clients/                      # 非 Rust SDK（仓库根新增，宪章 v1.1.0 登记）
│   ├── go/                       # M4
│   │   ├── go.mod  go.sum        # module github.com/velox-project/velox-client-go（占位名，发布改名是机械改动）
│   │   ├── veloxclient/          # 包源码（§4.5）
│   │   ├── test/unit/  test/cons/
│   │   ├── scripts/e2e.sh
│   │   └── README.md
│   ├── java/                     # M5
│   │   ├── pom.xml               # groupId=org.velox, artifactId=velox-client-java, release=17
│   │   ├── src/main/java/org/velox/client/
│   │   ├── src/test/java/org/velox/client/
│   │   ├── scripts/e2e.sh
│   │   └── README.md
│   ├── typescript/               # M6
│   │   ├── package.json  package-lock.json  tsconfig.json   # name=@velox/client, private=true
│   │   ├── src/  test/unit/  test/cons/
│   │   ├── scripts/e2e.sh
│   │   └── README.md
│   └── python/                   # M7
│       ├── pyproject.toml        # name=velox-client, requires-python>=3.10, deps=[httpx]
│       ├── velox_client/
│       ├── tests/
│       ├── scripts/e2e.sh
│       └── README.md
├── scripts/test.sh               # 既有文件修改：增 clients 守卫段（D7，不新增根脚本）
├── velox-demo/{provider,consumer}/src/lifecycle.rs   # M3 迁移消解（FR-11）
└── .gitignore                    # 增补四语忽略项：clients/typescript/{node_modules,dist}/、
                                  # clients/python/{.venv,__pycache__,*.egg-info}/、clients/java/target/、
                                  # clients/go/（无构建产物入仓）；锁文件入库（go.sum/package-lock.json）
```

- workspace members 增补 `"velox-client"`；`[workspace.dependencies]` 预期零新增（reqwest/tokio/serde/serde_json/thiserror/tracing/uuid/futures 均已在位）；任何新增依赖须先声明于根 `[workspace.dependencies]`（章程依赖纪律，AC-13）。
- velox-client 为纯 lib crate（无 `main.rs`、无端口），与 velox-common 先例一致；不受「main.rs 只做装配」条款约束（该条款针对 bin crate）。

### 4.2 客户端设置与地址解析（GATE2 冻结口径，全语言一致）

**设置表（语义规格 §2 转录自本节）**：

| 设置项 | 类型 | 默认值 | 覆盖通道 | 校验规则（构造期拒绝→InvalidParameter） |
|---|---|---|---|---|
| registry_endpoint | URL | `http://127.0.0.1:8300` | 构造参数 > 环境变量 `VELOX_CLIENT__REGISTRY_ENDPOINT` > 默认 | 非法 URL 拒绝 |
| config_endpoint | URL | `http://127.0.0.1:8200` | 同上（`VELOX_CLIENT__CONFIG_ENDPOINT`） | 同上 |
| mesh_endpoint | URL | `http://127.0.0.1:8100` | 同上（`VELOX_CLIENT__MESH_ENDPOINT`） | 同上 |
| heartbeat_ttl_secs | u64 | 30（对齐 registry `heartbeat_ttl_secs` 缺省） | 构造参数 | ≥1 |
| heartbeat_interval_secs | u64 | heartbeat_ttl_secs/3（30→10） | 构造参数 | 1 ≤ x < ttl |
| request_timeout_ms | u64 | 5000（常规请求；watch 单独计） | 构造参数 | ≥1 |
| watch_timeout_secs | u64 | 30 | 构造参数 | 1 ≤ x ≤ 300（§5.4 钳制口径） |
| watch_request_margin_ms | u64 | 5000（watch HTTP 超时 = watch_timeout_secs*1000 + margin） | 构造参数 | ≥0 |
| retry（读操作） | 策略 | max_attempts=5, base_delay_ms=500, max_delay_ms=8000, jitter=full | 构造参数 | max_attempts ≥1 |
| retry（写操作 register/deregister） | 策略 | **max_attempts=1**（立即明确错误，不挂死） | 构造参数可调大 | — |
| retry（mesh 调用） | 策略 | **max_attempts=1**（代理业务调用不自动重试，避免副作用重复） | 构造参数可调大 | — |
| snapshot_cache | 枚举 | Disabled / Enabled{ refresh_interval_secs?, max_staleness_secs=30 } | 构造参数 | refresh_interval ≥1（启用后台刷新时） |
| config_poll_interval_ms | u64 | 30000 | 构造参数 / poll 调用参数 | >0（§5.8：≤0 构造期拒绝） |
| default_headers | 键值 | 空 | 构造参数 | — |
| header_injector | 扩展点 | 无 | 构造参数 / setter | — |
| logger | 钩子 | no-op | 构造参数 / setter | — |

- **地址解析优先级（冻结）**：构造参数 > 环境变量 > 默认值（§5.9；TC-17③）。
- 心跳间隔语义：默认 = ttl/3（Q5）；业务显式覆盖时以业务值为准（demo 迁移沿用 5s 短心跳即走此通道，§4.7）。

### 4.3 Rust 参考实现（velox-client crate）

#### 4.3.1 模块树与职责

```text
velox-client/src/
├── lib.rs          # 公开 API 汇出（VeloxClient / settings / error / 各域 facade）
├── settings.rs     # ClientSettings + Builder（§4.2 设置表与校验规则）
├── error.rs        # VeloxError 枚举 + code()/is_retryable()/is_degraded() 分类函数
├── http.rs         # 传输层：reqwest 封装（超时/JSON 编解码/错误解析/header 注入挂点）
├── retry.rs        # 退避策略（指数 + full jitter；纯函数可测）
├── headers.rs      # HeaderInjector trait + InjectTarget/InjectContext
├── logging.rs      # ClientLogger trait + ClientEvent 事件枚举（E1–E8）
├── degrade.rs      # Snapshot<T> 降级包装 + 端点降级状态（§4.3.9）
├── registry/
│   ├── types.rs    # RegisterRequest/InstanceView/WatchResponse 契约类型（serde snake_case）
│   ├── lifecycle.rs# register/deregister + 心跳后台任务（§4.3.4）
│   ├── discovery.rs# 服务/实例查询 + SnapshotCache（§4.3.9）
│   └── watch.rs    # watch 长轮询会话状态机（§4.3.5）
├── configcenter/
│   ├── types.rs    # 契约类型
│   ├── client.rs   # get_namespace/get_key（429 归 retryable 退避）
│   └── poll.rs     # 轮询 helper（PollHandle）
├── mesh.rs         # MeshRequest/MeshResponse + 服务名便捷调用
└── runtime.rs      # 后台任务监督与统一优雅退出（shutdown watch + 任务句柄登记）
```

依赖（全部 workspace = true）：tokio、reqwest、serde、serde_json、thiserror、tracing、uuid、futures。**零新增依赖。**

#### 4.3.2 核心公开 API（签名草案，DA 按此实现不再做决策）

```rust
pub struct VeloxClient { /* Arc<Inner>：settings + http + injector + 缓存 + 运行时句柄表 */ }
pub struct ClientSettings { /* §4.2 全量字段 */ }
impl ClientSettings { pub fn builder() -> ClientSettingsBuilder; }   // build() 做全量校验

impl VeloxClient {
    pub fn new(settings: ClientSettings) -> Result<Self, VeloxError>;

    // FR-2 生命周期（写操作默认 max_attempts=1：快速失败语义）
    pub async fn register(&self, req: RegisterRequest) -> Result<InstanceHandle, VeloxError>;
    pub async fn deregister(&self, handle: &InstanceHandle) -> Result<DeregisterOutcome, VeloxError>;

    // FR-3 发现（读操作默认重试策略；带缓存变体返回 Snapshot<T>）
    pub async fn list_services(&self) -> Result<Vec<String>, VeloxError>;
    pub async fn list_instances(&self, service: &str, healthy_only: bool)
        -> Result<Vec<InstanceView>, VeloxError>;
    pub async fn list_instances_cached(&self, service: &str, healthy_only: bool)
        -> Result<Snapshot<Vec<InstanceView>>, VeloxError>;   // 需 snapshot_cache=Enabled

    // FR-4 订阅
    pub fn watch(&self) -> WatchSession;

    // FR-5 配置
    pub async fn get_config(&self, namespace: &str)
        -> Result<BTreeMap<String, serde_json::Value>, VeloxError>;
    pub async fn get_config_key(&self, namespace: &str, key: &str)
        -> Result<serde_json::Value, VeloxError>;
    pub fn config_poll(&self, namespace: &str, interval: Duration) -> PollHandle;

    // FR-6 mesh
    pub async fn mesh_invoke(&self, req: MeshRequest) -> Result<MeshResponse, VeloxError>;

    // FR-8/NFR-4 扩展点
    pub fn set_header_injector(&self, injector: Arc<dyn HeaderInjector>);
    pub fn set_logger(&self, logger: Arc<dyn ClientLogger>);

    // NFR-3 统一优雅退出（停所有后台任务；幂等）
    pub async fn close(&self);
}

pub struct RegisterRequest { pub service: String, pub address: String,
                             pub port: u16, pub metadata: BTreeMap<String, String> }
pub struct InstanceHandle { /* id + service + 心跳任务句柄；Drop = 尽力而为自动注销（Q6） */ }
impl InstanceHandle {
    pub fn id(&self) -> Uuid;                              // RFC 4122 字符串形态对外
    pub fn heartbeat_control(&self) -> HeartbeatControl;   // Q5 启停句柄：pause/resume/set_interval
}
pub enum DeregisterOutcome { Deregistered, AlreadyDeregistered }   // 幂等口径（§4.6 冻结）
```

#### 4.3.3 错误模型与重试分类（FR-7/AC-7；语义规格冻结）

```rust
#[derive(Debug, thiserror::Error)]
pub enum VeloxError {
    #[error("api error: code={code}, status={status}, message={message}")]
    Api        { code: String, message: String, status: u16 },   // 服务端契约错误，code 透传
    #[error("unknown response: status={status:?}, detail={detail}")]
    UnknownResponse { status: Option<u16>, detail: String },     // 非 JSON / 缺 code 字段
    #[error("transport: {kind:?} -> {endpoint}")]
    Transport  { kind: TransportKind, endpoint: String },        // 连接拒绝/超时/DNS
    #[error("invalid parameter: {name}: {reason}")]
    InvalidParameter { name: String, reason: String },           // 构造期/调用期参数校验
    #[error("no snapshot: {endpoint}")]
    NoSnapshot { endpoint: String },                             // 启用缓存但快照为空时降级读
    #[error("client closed")]
    Closed,
}
impl VeloxError {
    pub fn code(&self) -> Option<&str>;   // 仅 Api 有稳定 code；其余 None
    pub fn is_retryable(&self) -> bool;   // 冻结分类函数（下表）
    pub fn is_degraded(&self) -> bool;    // 恒 false（降级成功不是错误；降级经 Snapshot.degraded 表达）
}
```

**重试分类（冻结，TC-19/TC-12 判据）**：

| 错误 | 可重试 | 说明 |
|---|---|---|
| Transport{ConnectionRefused/Timeout/DnsFailure} | ✓ | 网络瞬态；写操作默认不重试（max_attempts=1） |
| Api 且 status 5xx（含 persist_failed / storage_internal_error） | ✓ | 服务端瞬态 |
| Api 且 code=too_many_requests（429） | ✓ | config 限流退避消化（AC-5②） |
| Api 其余 4xx（instance_not_found / service_not_found / config_not_found / invalid_namespace / invalid_parameter） | ✗ | 业务性错误，立即返回业务 |
| UnknownResponse | ✗ | 快速失败，保留 HTTP 状态码 |
| InvalidParameter / NoSnapshot / Closed | ✗ | 本地错误 |

**退避算法（冻结）**：`delay_n = min(max_delay_ms, base_delay_ms × 2^(n-1))`，full jitter 取 `[delay/2, delay]` 均匀随机；jitter 可关（`jitter=off`，供时序断言测试）。心跳任务失败进入**快速重试模式**：重试间隔按退避策略但**不超过正常心跳间隔**（保证每个 TTL 窗口内至少 2 次尝试，支撑 AC-2④「连续 3 次失败不误剔」）。心跳任务收到 `404 instance_not_found`（实例已被 TTL 剔除）→ 任务**停止**并发事件 E3 终态，业务须重新 register。

#### 4.3.4 心跳调度与生命周期（FR-2/AC-2；Q5/Q6 落地）

- register 成功 → runtime 派生 1 个心跳任务（间隔 = settings.heartbeat_interval_secs，默认 ttl/3=10s）：`tokio::select!` 监听 {interval tick, shutdown watch, pause 信号}；PUT 心跳成功 → 下一轮；失败（retryable）→ 快速重试模式 + E3 事件；失败（404 instance_not_found）→ 任务停止。
- `HeartbeatControl`：pause()/resume()/set_interval_secs()（Q5 启停句柄；set_interval 立即生效于下一轮）。
- `InstanceHandle::Drop`（Q6 尽力而为自动注销兜底）：Drop 时若 tokio runtime Handle 仍可用（`Handle::try_current` 或 client 保留的 Handle），spawn 一次 fire-and-forget deregister（限时 2s，结果仅记 E7 事件，不阻塞 drop、不 panic）；runtime 已不可用则只记本地日志语义（实际由 registry TTL 剔除兜底）。规格明示：**兜底不保证成功，显式 `deregister()` 是主 API**。
- `deregister()` 幂等口径（TC-06①/AC-15 冻结）：SDK 侧已注销的 handle 直接返回 `AlreadyDeregistered`（不发请求）；服务端 404 `instance_not_found` 亦映射为 `AlreadyDeregistered`。**重复 register 冻结口径（TC-06②）**：每次 `register()` 向服务端创建**新实例**（新 UUID，服务端语义），SDK 不覆盖、不报错，文档明示「业务应避免重复 register」。
- `client.close()`：停所有后台任务（心跳/watch/poll/缓存刷新），幂等，等待任务 join（有界 5s）；close 后 API 调用返回 `Closed`。

#### 4.3.5 watch 会话（FR-4/AC-4 四分支；TC-09）

```rust
pub struct WatchSession { /* 单长轮询任务 */ }
impl WatchSession {
    pub fn on_change(&self, cb: Arc<dyn WatchCallback>) -> WatchGuard; // 消费形态 A（跨语言主形态）
    pub fn subscribe_stream(&self) -> tokio::sync::mpsc::Receiver<ChangeEvent>; // 形态 B（Rust 惯用）
    pub fn stop(&self);   // 优雅退出长轮询任务
}
pub trait WatchCallback: Send + Sync { fn on_change(&self, event: &ChangeEvent); }
pub struct ChangeEvent { pub index: u64, pub services: BTreeMap<String, Vec<InstanceView>> }
```

会话状态机（单任务循环，全部五语一致的行为规格）：
1. 首轮 `index` 缺省（None）→ 服务端立即返回快照（index=i₀）→ 回调；
2. 循环发 `?index=i&timeout_secs=t`（t = settings.watch_timeout_secs，∈[1,300]）：**请求参数 >300 一律钳制为 300 后发出（原值不发往服务端，TC-09④ 冻结）**；
3. 响应到达 → **以响应内 index 纠正本地游标**（i = resp.index）→ 回调（无论是否空转——空转 200 也回调吗？冻结：**空转不回调**，仅内部继续；变更（services 内容变化由业务比对或以 index 变化为准）→ 回调。规格采用「index 变化才回调」口径：`resp.index != last_notified_index` 时回调）；
4. 超时 200 空转 → 不回调，回到步骤 2；
5. Transport 失败 → 按退避重试重建会话（E8 事件），**从最后已知 index 恢复**（服务端 index 不等即立即返回纠正，无窗口丢失）；
6. `stop()`/client.close() → 任务退出。
- HTTP 读超时 = watch_timeout_secs + watch_request_margin_ms（长轮询挂起不被客户端超时截断）。
- index 类型：u64（Go uint64 / Java long / TS number（2^53 安全域，规格注明）/ Python int）；非法 index（负数）构造期拒绝，超精度由各语言类型域约束（§5.4）。

#### 4.3.6 配置读取与轮询 helper（FR-5/AC-5）

- `get_config/get_config_key`：GET 封装，429 `too_many_requests` → retryable 退避消化（默认 5 次后返回最后一个错误，不无限重试）；404 `config_not_found` → 透传 `Api{code:"config_not_found"}`（TC-14① 冻结实际 code）。
- `config_poll(ns, interval)`：返回 `PollHandle`（stop()）；间隔可配（>0 构造/调用期校验，TC-14② 冻结：非法值构造期拒绝）；触发时显式拉取整读 ns，值与上次不同（JSON 相等比较）→ 回调（`on_change(ns, map)`）+ 首次立即回调一次（语义规格冻结，便于业务初始化）。**不依赖任何服务端 watch 能力**（Q4）。

#### 4.3.7 mesh 调用（FR-6/AC-6）

```rust
pub struct MeshRequest { pub service: String, pub method: http::Method,
                         pub path: String,               // 不含 /proxy 前缀，如 "greeting"
                         pub headers: HeaderMap, pub body: Option<Bytes> }
pub struct MeshResponse { pub status: u16, pub headers: HeaderMap, pub body: Bytes }
impl MeshResponse { pub fn json<T: DeserializeOwned>(&self) -> Result<T, VeloxError>; }
```

- URL = `{mesh_endpoint}/proxy/{service}` +（path 非空时）`/{path}`；默认地址 `http://127.0.0.1:8100`（Q7）。
- 非 2xx 解析规则（冻结）：尝试按 `{"code","message"}` JSON 解析 → 成功则 `Api{code,message,status}`（AC-6②）；失败（上游非 velox 契约）→ `UnknownResponse{status}`（保留状态码，不崩溃）。
- 默认 max_attempts=1（代理调用不自动重试）；SDK **不实现**负载均衡/熔断/编排（范围外 8）。

#### 4.3.8 header 注入点与可观测性（FR-8/AC-8；NFR-4/NFR-7）

```rust
pub trait HeaderInjector: Send + Sync + 'static {
    fn inject(&self, ctx: &InjectContext, headers: &mut HeaderMap);
}
pub struct InjectContext { pub target: InjectTarget, pub operation: &'static str }
pub enum InjectTarget { Registry, Config, Mesh }   // 三类出站全部经过注入点
```

- 默认不注入任何头（AC-8③）；注入点在 http.rs 单一出口实现，保证「所有出站请求」覆盖（AC-8②抓包断言）。
- 日志钩子（NFR-4，N3 处置——并入语义规格冻结清单，并建议 F-TA-D 已在 03 TC 中对齐）：

  ```rust
  pub trait ClientLogger: Send + Sync + 'static { fn event(&self, e: ClientEvent, detail: &str); }
  pub enum ClientEvent {   // E1–E8 冻结事件清单
      RegisterOk,          // E1 注册成功
      RegisterFailed,      // E2 注册失败（含 code）
      HeartbeatFailedBackoff, // E3 心跳失败进入退避（含连续失败次数；404 剔除终态亦记）
      DegradedRead,        // E4 只读降级命中快照
      WriteFailFast,       // E5 写操作快速失败
      ResumedRenewal,      // E6 控制面恢复续约成功
      AutoDeregisterTriggered, // E7 自动注销兜底触发（含结果）
      WatchReconnect,      // E8 watch 断线重建
  }
  ```

  默认 no-op；Rust 侧可选桥接 tracing（业务自装 subscriber，SDK 不初始化全局 subscriber、不自行实现文件日志——章程硬性规范 7）。各语言用惯用日志门面注入（§4.4），SDK 不强制日志框架。
- **日志红线（NFR-7，冻结）**：SDK 日志与错误信息不得记录 Authorization/Cookie/Set-Cookie 等鉴权头与凭据类内容；header 名允许记录，值一律脱敏。由 UT 断言（注入假凭据头 → 捕获日志输出 → 无值泄漏）。

#### 4.3.9 降级语义实现（FR-9/AC-9；§4.3.2 Snapshot）

```rust
pub struct Snapshot<T> { pub data: T, pub degraded: bool, pub fetched_at_ms: u64 }  // degraded=降级标识
```

状态机（每端点 registry/config 独立；与 mesh 既有口径 architecture.md §3.2 一致）：
- **只读路径（启用缓存）**：age ≤ max_staleness_secs（默认 30）→ 服务缓存快照（degraded=false）；age > staleness → 先试 live 拉取（成功则更新缓存）；live 失败且有缓存 → 返回 `Snapshot{degraded:true}` + E4；无缓存 → `Err(NoSnapshot)`（§5.2「无快照」明确错误，TC-22）。
- **只读路径（未启用缓存）**：直连 live，失败按重试策略后返回错误（无降级语义）。
- **写路径（register/heartbeat/deregister）**：Transport 失败 → 立即明确错误（E5；默认 max_attempts=1 不挂死，响应时限 < 配置超时）；心跳任务后台按退避持续重试；控制面恢复（任一次成功）→ E6 续约恢复、降级标识清除。**SDK 不引入新的一致性域**（降级口径为 mesh 既有语义的客户端复刻，Strict 信号不成立）。

### 4.4 四语言 SDK 平移矩阵（Q2 批次：Go→Java→TS→Python，可并行）

**语言基线与依赖选型（Q10 定稿 + NFR-1；AC-13 评审对象）**：

| 批次 | 语言 | 基线（Q10 定稿） | HTTP | JSON | 运行时依赖 | 测试框架 |
|---|---|---|---|---|---|---|
| M2 | Rust | MSRV 1.80（兼容下限）/ stable 工具链（构建） | reqwest 0.12（workspace） | serde_json | **0 新增** | cargo test（内嵌 #[test]） |
| M4 | Go | 1.22+ | net/http（标准库） | encoding/json（标准库） | **0** | go test（testing） |
| M5 | Java | 17+ | java.net.http.HttpClient（JDK） | com.fasterxml.jackson.core:jackson-databind 2.x | **1**（Jackson） | JUnit 5（test scope） |
| M6 | TypeScript | Node.js 18+ | fetch（全局，Node 18+） | JSON.parse/stringify | **0** | node:test（标准库）+ tsc 编译 |
| M7 | Python | 3.10+ | httpx | json（标准库）+ httpx 内置 JSON | **1**（httpx） | pytest |

**API 形态映射（行为一致 C4，差异仅惯用形态）**：

| 语义（Rust 参考实现） | Go | Java | TypeScript | Python |
|---|---|---|---|---|
| VeloxClient::new(settings) | NewClient(opts ...Option) | VeloxClient.builder()…build() | createClient(settings) | VeloxClient(settings) |
| register → InstanceHandle | Register(ctx, req) (*InstanceHandle, error) | register(req): InstanceHandle（同步） | await client.register(req): Promise\<InstanceHandle\> | client.register(req) -> InstanceHandle（同步主 API） |
| deregister 幂等 | Deregister(ctx, h) (Outcome, error) | deregister(h): Outcome | await client.deregister(h) | client.deregister(h) -> Outcome |
| heartbeat_control 启停句柄 | HeartbeatControl 方法集 | HeartbeatControl 对象 | HeartbeatControl 对象 | HeartbeatControl 对象 |
| 自动钩子（Q6 尽力而为） | context 取消 + SIGTERM 信号钩子 | Runtime.addShutdownHook | process.on('SIGINT'/'SIGTERM') + unref 兜底 | atexit.register |
| Drop 兜底 | GC 无法钩 → 仅显式 Close() + 信号钩子兜底 | shutdown hook 兜底 | 进程信号钩子兜底 | atexit 兜底 |
| watch().on_change(cb) | Watch(ctx, cb)（goroutine + channel 可选） | watch(cb): WatchSession（守护线程） | watch(cb): WatchHandle（async 循环 + AbortSignal） | watch(cb): WatchHandle（后台线程 + Event 停止） |
| get_config / get_config_key | GetNamespace/GetKey(ctx,…) | 同名方法（同步） | await 同名（Promise） | 同名方法（同步） |
| config_poll → PollHandle | goroutine + context | ScheduledExecutor | setInterval + AbortSignal | threading.Timer + stop() |
| mesh_invoke | Invoke(ctx, req) | invoke(req)（同步） | await invoke(req) | invoke(req) |
| HeaderInjector | 接口（func 适配器） | 接口 | 函数类型 `(ctx, headers) => void` | Callable `(ctx, headers)` |
| ClientLogger | log/slog 注入 | java.util.logging / 注入接口 | 注入 logger 函数 | logging 标准库注入 |

**并发/退出模型（规格差异声明，行为等价）**：Go=goroutine+context.Context；Java=守护线程+ExecutorService.shutdown；TS=单线程事件循环（setTimeout/AbortController，长轮询 fetch 用 AbortSignal.timeout）；Python=threading 守护线程（同步主 API，v0.x 不提供 async 变体——形态差异允许，行为一致）。全部实现「优雅退出通道」等价语义（close/stop/Context 取消 → 任务 join、线程数回落基线，AC-15）。

**各语言目录文件清单（DA 实现粒度，§4.1 树的展开）**：

- `clients/go/veloxclient/`：`client.go`（Client+New+Close）、`settings.go`（Options 函数式）、`errors.go`（VeloxError+分类）、`retry.go`、`headers.go`、`logger.go`、`registry.go`（register/deregister/心跳 goroutine）、`discovery.go`（+SnapshotCache）、`watch.go`、`configcenter.go`（+poll）、`mesh.go`、`snapshot.go`（Snapshot[T] 泛型）；`test/unit/`（白盒 UT，同包或 _test 包）、`test/cons/`（cons 构建标签）；`scripts/e2e.sh`。
- `clients/java/src/main/java/org/velox/client/`：`VeloxClient.java`、`VeloxSettings.java`（Builder）、`VeloxError.java`、`RetryPolicy.java`、`HeaderInjector.java`、`ClientLogger.java`、`Snapshot.java`、子包 `registry/`（Lifecycle+HeartbeatScheduler）、`discovery/`、`watch/`、`configcenter/`、`mesh/`；测试 `src/test/java/...`（unit 默认 / @Tag("cons") 门控）；`scripts/e2e.sh`。
- `clients/typescript/`：`src/`（`client.ts`、`settings.ts`、`errors.ts`、`retry.ts`、`headers.ts`、`logger.ts`、`registry.ts`、`discovery.ts`、`watch.ts`、`configcenter.ts`、`mesh.ts`、`snapshot.ts`、`index.ts`）；`test/unit/*.test.ts`、`test/cons/*.cons.ts`（文件名约定区分，gate 只跑 unit）；`scripts/e2e.sh`。
- `clients/python/velox_client/`：`client.py`、`settings.py`、`errors.py`、`retry.py`、`headers.py`、`logger.py`、`registry.py`、`discovery.py`、`watch.py`、`configcenter.py`、`mesh.py`、`snapshot.py`；`tests/`（unit 默认 / `@pytest.mark.cons` 门控）；`scripts/e2e.sh`。

### 4.5 语义规格文档（FR-10/Q12；DA 于 M1 创建 v1.0）

- 落位：`velox-mono/docs/specs/003-velox-client/semantic-spec.md`（TC-23 判据路径）。内容逐字转录本文 §4.2（设置表+地址优先级）、§4.3.3（错误模型+重试分类+退避）、§4.3.4（生命周期口径：幂等 deregister、重复 register=新实例、Drop 兜底语义）、§4.3.5（watch 四分支+钳制+空转不回调）、§4.3.6（poll 首回调口径）、§4.3.7（mesh 非 2xx 解析）、§4.3.8（E1–E8 事件清单+日志红线）、§6.4（场景清单 S1–S11）、§4.4（语言基线/依赖/并发模型声明）、兼容矩阵初版（SDK 0.1.x ↔ velox 核心 `/api/v1@v0.2`：registry v0.2 watch 契约 + config 限流契约 + 稳定错误码全集，准绳口径 Q9）。
- 冻结时点：GATE2（本文 §6.4 + §4.6 口径经 GATE2 评审即冻结；DA 转录不得增改语义）。后续修订走需求流并递增规格版本。

### 4.6 demo 迁移设计（FR-11/AC-11；M3）

- **改动面（仅 velox-demo 两 crate）**：`velox-demo/provider` 与 `velox-demo/consumer` 的 `Cargo.toml` 增 `velox-client.workspace = true`、可移除直接 reqwest 依赖（如 lifecycle.rs 消解后无他处使用）；`src/lifecycle.rs` **删除**（179 行 × 2 份手写接入逻辑消解，AC-11③ 判据：`rg -c "reqwest" velox-demo/{provider,consumer}/src/lifecycle.rs` 无命中——文件不存在）；`main.rs` 接线改为：构建 `VeloxClient`（registry_endpoint=cfg.registry.endpoint 等）→ `register(RegisterRequest{ service, address: advertise_host, port: advertise_port, metadata })` → `tokio::spawn` 心跳由 SDK 内置任务承担（main 不再自管心跳循环）→ 优雅退出路径调 `deregister + client.close()`。
- **配置兼容**：`RegistryConfig.heartbeat_interval_secs`（默认 5）保留——迁移后映射为 `settings.heartbeat_interval_secs` 显式覆盖（§4.2 校验规则允许 1≤x<ttl；**注意：demo 在 acceptance.sh 短 TTL(6s) 环境下 5<6 合法**）；`refresh_interval_secs`（config 轮询）映射为 `config_poll` 间隔。
- **行为不变约束**：对 registry/config/mesh 的调用契约、服务名、元数据、通告地址均不变；`bash velox-demo/scripts/acceptance.sh` 全绿零回归（AC-11②，Q13 修正裁决锚点，**不新增仓库根 acceptance.sh**）。
- **不迁移范围（Q11）**：velox-mesh/registry/config 内部 HTTP 调用保持原样，避免大范围重构耦合本需求。

### 4.7 接入文档与最小示例（FR-12/AC-12）

- 每语言 `README.md`（中文为主，代码标识符英文）：定位、安装（v0.x 源码引用方式，Q8）、设置表引用语义规格、**最小可运行示例**（注册 → 观察 ≥1 心跳 → 经 mesh 调用 demo-provider → graceful 注销，全链路 ≤60 行）；Rust + 至少一门非 Rust 示例在端口就绪的三件套上实跑抽查（AC-12）。
- 示例代码落位：各语言目录 `examples/`（Go：`examples/basic/main.go`；Java：`src/test/java/.../examples/`（以 main 方法形式可运行）；TS：`examples/basic.ts`；Python：`examples/basic.py`；Rust：`velox-client/examples/basic.rs`——cargo examples 惯例）。

---

## 5. 数据模型与迁移

### 5.1 契约数据模型（服务端事实，§2.2 表的 SDK 侧类型化）

- `InstanceView`（registry 返回，全语言字段一致，snake_case JSON 解析）：

  | 字段 | 类型 | 说明 |
  |---|---|---|
  | id | UUID 字符串 | 实例标识（注册响应返回；心跳/注销凭 id+service） |
  | service | string | 服务名 |
  | address / port | string / u16 | 通告地址 |
  | metadata | map\<string,string\> | 自由元数据 |
  | seconds_since_heartbeat | u64 | 距上次心跳秒数 |
  | healthy | bool | TTL 内有心跳 |

- `WatchResponse{ index: u64, services: map<name, [InstanceView]> }`；注册请求 `RegisterRequest{ address, port, metadata }`；心跳/注销响应 `{"ok":true}`；config 整读 `{key: value}`（JSON 值原样保真，TC-11）。
- 各语言类型映射冻结：UUID=字符串形态（Rust `Uuid`、Go `string`、Java `String`、TS `string`、Python `str`——SDK 对外一律字符串，内部 Rust 可保留 Uuid）；u64 → Go uint64 / Java long / TS number / Python int。

### 5.2 SDK 侧状态（全部内存态，无持久化、无迁移）

- 每客户端：settings（不可变）、HTTP 连接池（reqwest/各语言 Client）、注入器与 logger 引用、任务句柄表；可变态仅：SnapshotCache（per-capability 最后快照 + fetched_at）、watch 游标 index、心跳任务状态。**SDK 不落盘任何数据**——缓存即内存快照，进程重启即重建（首次 live 拉取或 NoSnapshot）。
- 无数据库/文件格式变更 → **零数据迁移**（demo 迁移为纯代码重构，GATE1 风险终审已排除 Strict 数据迁移信号）。

### 5.3 兼容与迁移

- **服务端兼容**：三件套零改造；SDK 全部行为锚定 §2.2 契约事实；契约演进经兼容矩阵跟进（Q9），本需求内不发生。
- **demo 兼容**：外部行为不变（§4.6）；`RegistryConfig` 字段保留并映射 SDK 设置，既有 demo TOML 配置文件无需改动。
- **仓库/构建兼容**：workspace members 追加式（既有 7 成员不受影响）；四命令门槛语义不变（clients 段为追加 stage，`--rust-only` 保留旧行为逃生口）；`.gitignore` 追加四语条目（§4.1）。

---

## 6. 测试策略建议（供 DA/TA 参考；执行档位与触发判定由 F-TA-E/F 留痕）

### 6.1 测试分层与门控原则（核心设计：门槛命令无需核心在跑）

- **UT**：纯客户端逻辑（间隔计算、退避序列、地址解析/优先级、参数校验、错误归一、缓存刷新、poll 触发）——零网络依赖。
- **IT（本地 mock）**：进程内起 mock HTTP 服务模拟契约边缘（400 invalid_parameter、非 JSON、缺 code、429、5xx、断连）——Rust 用 workspace 内 axum 起 test server（零新依赖）；Go `httptest`、Java JDK `com.sun.net.httpserver`、TS `node:http`、Python `http.server`/httpx MockTransport——**全部标准库/已有依赖**。
- **CONS/e2e（需真实三件套）**：一律**门控执行**——Rust `#[ignore]` + `cargo test -p velox-client -- --ignored`；Go `-tags=cons`；Java `@Tag("cons")` + surefire 默认 excludedGroups、`-Pe2e` 启用；TS 文件名 `*.cons.ts` 只在 e2e 脚本执行；Python `@pytest.mark.cons` + 默认 `-m "not cons"`。**保证 `scripts/test.sh`（CI 门槛）在无核心环境下全绿**，CONS 由 e2e 脚本显式执行。
- e2e 编排：`clients/<lang>/scripts/e2e.sh`（每语言一个，§4.1）：①探测核心健康（`scripts/run.sh status` / healthz）→ 未起则 `scripts/run.sh start core`；②跑本语言 cons 测试（S1–S11）；③仅当本脚本启动过核心才反向 stop。Rust 批次 e2e = `cargo test -p velox-client -- --ignored` + demo 迁移后 `bash velox-demo/scripts/acceptance.sh`（TC-26）。

### 6.2 Rust 单测边界（M2 验收）

- settings 校验全表（§4.2 每行校验规则各一例）；地址优先级三态；退避序列（jitter=off 精确断言 / on 断言界）；错误分类函数表驱动（§4.3.3 每行一例）；心跳间隔默认 ttl/3 + 配置驱动（AC-2⑤）；幂等 deregister 状态机；watch 钳制与游标纠正纯函数；日志红线 UT（§4.3.8）。
- IT（mock）：AC-7 六分支（4 稳定 code + 非 JSON + 缺 code）；429 退避消化；降级 Snapshot/NoSnapshot；header 注入覆盖三类 target；close 后 Closed。

### 6.3 跨语言一致断言（CONS）执行模型

- 同一场景编号在五语测试中同名对齐（如 `S5_watch_four_branches` / `watch_four_branches` test 名），结果在 04-test-report 按「场景 × 语言」矩阵对照（TC-24）。
- CONS 由 `clients/<lang>/scripts/e2e.sh` 驱动；本机四语可跑（§2.5），Go 待环境补装后补跑（N7）。

### 6.4 语义规格冻结清单（GATE2 冻结项——本文即为冻结来源，DA 转录）

**五项语义口径**：① 心跳调度 = TTL/3 默认、失败快速重试（间隔 ≤ 正常间隔）、404 即停任务；② 退避 = 指数 base 500ms / max 8s / full jitter / 读 5 次-写与 mesh 1 次（可配）；③ 可重试错误类别 = Transport + 5xx + 429（其余不重试，§4.3.3 表）；④ 降级 = 缓存只读降级带标识 + 写快速失败 + 后台退避续约 + NoSnapshot 明确错误；⑤ 错误解析 = 稳定 code 透传 + 非 JSON/缺 code 归一 UnknownResponse 保留状态码 + message 不本地化。

**生命周期口径（TC-06 留白冻结）**：deregister 幂等成功（本地已注销/服务端 404 均 `AlreadyDeregistered`）；重复 register = 创建新实例（新 UUID）；未注销退出 = 尽力而为钩子 + registry TTL 兜底。

**watch 口径（TC-09④ 留白冻结）**：timeout_secs >300 钳制 300 后发出（原值不发往服务端）；空转 200 不回调；index 变化才回调；断线按退避重建、响应 index 恢复游标。

**一致断言场景清单 S1–S11（TC-23/24 冻结判据；与 AC 对照）**：

| 场景 | 断言要点 | AC/TC 对照 |
|---|---|---|
| S1 生命周期 | register 可见 → ≥2 心跳周期（间隔≈ttl/3）→ graceful deregister 无残留 | AC-2①②③ / TC-02/03/04 |
| S2 心跳容错 | 连续 3 次心跳失败 → 恢复 → 不被 TTL 误剔、续约成功 | AC-2④⑤ / TC-05 |
| S3 发现过滤 | 2 服务 3 实例（1 不健康）→ 列表/healthy 过滤正确 | AC-3①② / TC-07 |
| S4 快照缓存 | 二次读取命中快照 + 显式刷新生效 + 降级读带标识 | AC-3③ / TC-08 |
| S5 watch 四分支 | 挂起空转/及时变更/index 纠正/钳制 ≤300 | AC-4 / TC-09 |
| S6 配置读取 | ns 整读+单键一致；429 退避消化不抛业务；poll 间隔可配触发 | AC-5 / TC-11/12/13 |
| S7 mesh 调用 | 服务名调用 2xx；非 2xx 结构化错误含稳定 code；地址默认/覆盖/优先级 | AC-6 / TC-15/16/17 |
| S8 错误归一 | 4 稳定 code 透传可分支 + 非 JSON/缺 code → UnknownResponse 保留状态码 | AC-7 / TC-19 |
| S9 注入点 | 注入 header 出现在全部出站请求；默认零注入 | AC-8 / TC-20 |
| S10 控制面故障 | 停 30s：只读快照降级/写快速失败/恢复续约/无崩溃死锁泄漏 | AC-9 / TC-21 |
| S11 幂等与边界 | 重复 deregister 幂等；重复 register 新实例；退出兜底 | AC-15/§5.7 / TC-06 |

### 6.5 NFR-1~7 验证矩阵（每条含方法与判定线；N5：判定线不得放宽）

| NFR | 验证方法 | 判定线 |
|---|---|---|
| NFR-1 轻依赖 | AC-13 GOV：逐语言清单检查（go.mod/pom.xml/package.json/pyproject.toml/Cargo.toml）+ rg 扫描禁用项（grpc/mq/native module/框架） | Rust 新增 0；Go 0；Java 1（jackson-databind）；TS 运行时 0；Python 1（httpx）；Rust 新增一律入根 `[workspace.dependencies]` |
| NFR-2 性能 | 封装层开销基准（语言内计时：Instant/nanoTime/performance.now/perf_counter，进程内 mock 服务，≥1000 次取样取 P99，**口径=SDK 进入到请求构造完成+响应解析完成，不含网络**）；内存=空闲客户端（心跳+缓存启用）进程 RSS 增量；CPU=30min 长稳采样 | P99 < 1ms；内存增量 < 10MB；空闲 CPU < 1%（GATE1 已确认采纳为判定线，Q-附） |
| NFR-3 资源安全 | UT：幂等 deregister；IT/长稳：优雅退出后任务/线程/goroutine 计数回落基线（各语言运行时 API 采样，30min 长稳随 NFR-2 CPU 项同跑） | 退出后计数=基线；重复 deregister 幂等成功；零泄漏 |
| NFR-4 可观测性 | UT 断言 E1–E8 在模拟条件下触发（注入 logger 捕获）；DOC：语义规格事件清单存在 | 事件清单冻结（§4.3.8）；关键事件可达（注册/心跳失败/降级/恢复/兜底/watch 重连） |
| NFR-5 兼容性 | AC-16 BUILD：基线版本构建测试（§6.6 矩阵）；DOC：semantic-spec 兼容矩阵（SDK 0.1.x ↔ 核心 /api/v1@v0.2） | 基线：Java 17+/Node 18+/Python 3.10+/Go 1.22+/Rust MSRV 1.80（下限）stable（工具链）；矩阵文档存在且随契约变更评审 |
| NFR-6 门槛扩展 | AC-16 BUILD：`scripts/test.sh` clients 段逐语言可执行（§6.6）；TC-25 Rust 四命令 | 四命令全绿 + 各语言门槛命令在其批次可执行（或显式守卫留痕） |
| NFR-7 安全 | UT：注入假凭据头 → 捕获日志/错误输出 → 无值泄漏；DOC：红线规则在语义规格 | 零凭据泄漏记录；红线规则冻结 |

### 6.6 交付门槛矩阵与 go 守卫（NFR-6/AC-16；GATE1 §6.2 落地，D7）

**命令矩阵（冻结；章程 Clarifications #1 修订引用本表）**：

| 语言 | 目录 | 门槛命令（UT/IT，无需核心） | 工具链守卫（缺失=显式跳过+留痕） | CONS/e2e 命令（需核心） |
|---|---|---|---|---|
| Rust | 仓库根 | `cargo fmt --all --check` + `cargo clippy --workspace --all-targets -- -D warnings` + `cargo build --workspace` + `cargo test --workspace`（四命令，底线不变） | 既有工具链（rust-toolchain.toml） | `cargo test -p velox-client -- --ignored`；`bash velox-demo/scripts/acceptance.sh`（M3 后） |
| Go | `clients/go/` | `go build ./... && go vet ./... && go test ./...` | `go version` 失败 → 跳过并记录原因 | `bash clients/go/scripts/e2e.sh` |
| Java | `clients/java/` | `mvn -B -ntp verify` | `command -v mvn && command -v java` | `bash clients/java/scripts/e2e.sh` |
| TypeScript | `clients/typescript/` | `npm ci && npm test`（=tsc 编译 + `node --test test/unit/`） | `command -v node && command -v npm` | `bash clients/typescript/scripts/e2e.sh` |
| Python | `clients/python/` | `python3 -m venv .venv && .venv/bin/pip install -e '.[dev]' -q && .venv/bin/pytest -m "not cons" -q` | `command -v python3` 且 `python3 -m pytest --version` 可用 | `bash clients/python/scripts/e2e.sh` |

**scripts/test.sh 修改方案（既有文件，D7）**：full 模式追加「clients 门槛」stage（在既有四命令之后）：逐语言按上表守卫探测 → 通过则执行门槛命令 → 失败即 die；**守卫不过则打印 `CLIENT_GATE_SKIPPED lang=<lang> reason=<探测失败原因>` 并计入汇总行**（不 die、不静默）；新增旗标 `--clients`（只跑 clients 段）、`--rust-only`（保持旧行为，CI 兼容逃生口）。汇总行形如 `clients: go=SKIPPED(reason=…) java=PASS ts=PASS python=PASS`。

**本机执行口径（F-DA/TA 直接可执行；N7 落地）**：

```bash
# Rust（M2/M3 后，仓库根）
cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings \
  && cargo build --workspace && cargo test --workspace
bash velox-demo/scripts/acceptance.sh          # M3 后（占用 8100-8300/9000-9100）

# Java（本机 java 21.0.2 + Maven 3.10.2 ✓）
cd clients/java && mvn -B -ntp verify && cd -

# TypeScript（本机 node 26.13.1 + npm 11.20.0 ✓）
cd clients/typescript && npm ci && npm test && cd -

# Python（本机 python 3.13.0 + pytest 9.1.1 ✓）
cd clients/python && python3 -m venv .venv \
  && .venv/bin/pip install -e '.[dev]' -q && .venv/bin/pytest -m "not cons" -q && cd -

# Go（本机缺失：goenv shim 损坏）——守卫自动跳过并留痕；补验路径：
#   修复 goenv（brew reinstall goenv）或直装 Go ≥1.22 后移除 shim，使 `go version` 可用，
#   然后 cd clients/go && go build ./... && go vet ./... && go test ./...
# GATE3 口径：Go 批次如届时环境仍未修复，按 QA 终验降级留痕规则处理
#（写明「go 工具链缺失（goenv shim 损坏）」具体原因），并在遗留问题清单注明。
```

### 6.7 既有测试基线保护

- 四命令全绿含既有全部测试（01 记录约 187 内嵌例 + 各 crate 集成套件，以实跑为准）；demo 迁移后 acceptance.sh 既有段（配置热更/扩容 LB/trace 探测/SIGKILL/SIGTERM）零回归（TC-26）；registry/config/mesh crate 在本需求内零改动（改到即违规，GATE2 抽查）。

---

## 7. 备选方案与取舍

| # | 议题 | 备选 | 推荐 | 取舍理由 / 否决原因 |
|---|---|---|---|---|
| A1 | Rust HTTP 层 | (a) 复用 reqwest；(b) std TcpStream 手写 HTTP/1.1；(c) hyper 直连 | **(a)** | workspace 已有且被 demo/mesh 依赖，连接池/超时/JSON 开箱即用；零新增依赖（NFR-1）。否决 (b)：重复造轮子、chunked/TLS 边界维护成本高；否决 (c)：低层 API，封装成本转嫁 SDK |
| A2 | 语义规格载体 | (a) 独立 semantic-spec.md（specs 工件内）；(b) 仅 Rust doc comment；(c) 机器可读 JSON 规格代码生成 | **(a)** | 语言无关、GOV 可查（TC-23 机械判据）、五语 README 单一链接源（Q12/GATE1）。否决 (b)：非语言无关、不可独立评审；否决 (c)：v0.x 无代码生成需求，维护双源 |
| A3 | Java JSON | (a) Jackson-databind；(b) Gson；(c) org.json | **(a)** | 事实标准、数据绑定注解生态成熟；1 个运行时依赖在 NFR-1「JSON 编解码」白名单内。否决 (c)：API 弱、无 POJO 绑定；Gson 可接受但社区动能弱于 Jackson |
| A4 | Python HTTP | (a) httpx；(b) requests；(c) stdlib urllib | **(a)** | 同一库覆盖同步 API（v0.x 主形态）与超时粒度/连接池，长轮询超时控制精确；1 个依赖合规。否决 (b)：无官方 async 路线且超时粒度粗；否决 (c)：无连接池、无 per-request 超时语义清晰度，长轮询会话管理笨重 |
| A5 | 门槛脚本落位 | (a) 修改既有 `scripts/test.sh` 增 clients 守卫段；(b) 新增 `scripts/test-clients.sh`；(c) 只写宪章不改脚本 | **(a)** | AC-16 要求「纳入门槛脚本并可执行」；改既有文件不触 Clarifications #5（不新增根文件）；--rust-only 保留旧行为。否决 (b)：新增根脚本需宪章例外登记且入口分裂；否决 (c)：无机械判据，TA/GATE3 难执行 |
| A6 | 快照缓存语义 | (a) cache-first + max_staleness + 降级标识；(b) live-first + 失败回退缓存；(c) cache-only（启用后永不过期） | **(a)** | 同时满足 AC-3③（二次读命中快照）、AC-9①（降级带标识）、防无限陈旧（staleness 触发 live 刷新）；§4.3.9。否决 (b)：二次读不命中快照，违 AC-3③；否决 (c)：陈旧数据无界，违 C6 核心口径跟进 |
| A7 | 心跳任务模型 | (a) 每实例一任务；(b) 共享单调度器轮询全实例 | **(a)** | 实例数 = 业务量级（单进程少量实例），每实例任务模型退出边界干净（handle 生命周期=任务生命周期），代码量最小。否决 (b)：调度器与 handle 生命周期耦合复杂，v0.x 无规模必要性 |
| A8 | Python 异步形态 | (a) 同步主 API（线程后台任务）；(b) asyncio 优先；(c) 双轨同步+async | **(a)** | AI/脚本/数据场景（R5 诉求）主流是同步脚本；行为一致性最易保障；线程模型对长轮询/心跳足够。否决 (b)/(c)：async 生态分裂（uvloop/trio 兼容面）推高 CONS 成本，列后置演进 |
| A9 | 仓库布局 | (a) Q1 裁决：`velox-client/` + `clients/<lang>/`；(b) 五语全部收进 `velox-client/{rust,go,…}/` | **(a)** | Q1 已裁决（GATE1 闭合，本文不重开）：crate 落位顺既有空目录之势，四语与 Rust 构建域隔离清晰；宪章修订一次到位。否决 (b)：cargo workspace member 路径写法绕惯例，且 Go/Java 工具链嵌套 Rust 目录语义混乱 |

---

## 8. 风险与工作量评估

### 8.1 风险登记（R1–R8）

| # | 风险 | 等级 | 缓解（已落设计） |
|---|---|---|---|
| R1 | 五语并发模型差异导致行为漂移（TS 单线程 timer、Python GIL 线程、goroutine 调度） | 高 | 语义规格冻结口径（§4.6）+ S1–S11 一致断言（§6.4）；差异仅限 API 形态 |
| R2 | go 工具链缺失 → Go 批次门槛/CONS 无法本机执行 | 高（确定性发生） | §6.6 守卫跳过+留痕；GATE3 降级留痕规则（写明 goenv shim 损坏原因）；补验路径已给命令 |
| R3 | demo 迁移回归（acceptance.sh 9 段链路） | 中 | 行为不变约束（§4.6）+ acceptance.sh 全绿为 AC-11② 硬判据；demo 短 TTL 配置经 §4.2 校验合法（5<6） |
| R4 | scripts/test.sh 修改影响全仓 CI 口径 | 中 | clients 段守卫跳过设计（工具链缺失不 fail）；--rust-only 逃生口；Rust 四命令语义不变 |
| R5 | watch 长轮询边缘（中间设备断连、300s 上限、index 溢出） | 中 | 状态机内建重连+游标恢复（§4.3.5）；服务端 400 边界为既有测试锚（api.rs:446-488） |
| R6 | 四语依赖引入漂移（测试/构建期依赖超白名单） | 中 | AC-13 依赖清单 GOV 评审；测试框架全部标准库或 test-scope（JUnit/pytest/tsc+node:test） |
| R7 | NFR-2 量化线在动态语言紧张（TS/Python 封装开销） | 中 | 测量口径明确（不含网络，进程内 mock）；判定线不得放宽（Q-附）；json 解析走零拷贝路径（TS JSON.parse 原生 / Python json C 加速器）——若仍超线，属实现优化问题而非架构问题，返工面限于单语言实现 |
| R8 | 治理前置被跳过（先代码后文档） | 高（流程性） | §3.4 M1 前置门：DA 第一个提交只含治理工件；TC-01④ 机械判据；GATE2 复核 |

### 8.2 工作量（粗粒度 S/M/L）

| 批次 | 内容 | 量级 | 备注 |
|---|---|---|---|
| M1 | 治理前置五件（§3.4） | S | 纯文档，一个提交 |
| M2 | Rust 参考实现（A1–A8 全量 + UT/IT + semantic-spec 落位） | **L** | 参考实现质量决定四语平移成本 |
| M3 | demo 迁移 + acceptance.sh 回归 | M | 两 crate + 配置映射 |
| M4 | Go SDK | M | 零依赖，泛型 Snapshot |
| M5 | Java SDK | M | Jackson 绑定 + 线程模型 |
| M6 | TypeScript SDK | M | 零运行时依赖 + 事件循环模型 |
| M7 | Python SDK | M | httpx + 线程模型 |
| 附 | scripts/test.sh clients 段 + 5 个 e2e.sh | S | 门槛与 CONS 编排 |

总体 **L**（约等于 1 个 L 级 Rust 实现 + 1 个 M 级迁移 + 4 个 M 级平移 + S 级基建）；M4–M7 可并行，单语言批次的 GATE3 判定口径不变（Q2）。

---

## 9. 对待确认问题的处置（Q1–Q13 裁决逐条落实 + N1–N7 携带处置）

| # | GATE1 裁决 | 本文处置（章节） |
|---|---|---|
| Q1 | 采纳默认：`velox-client/` + `clients/{java,typescript,python,go}/` | §4.1 目录布局（判据 AC-1②）；宪章/Clarifications #5 冲突由 §3.4 修订消解 |
| Q2 | 采纳默认：分批 Rust 先行，序 Go→Java→TS→Python，可并行，每语言独立 GATE3 | §3.3 D5 批次 M1–M7；§6.6 各批次门槛与守卫 |
| Q3 | 采纳默认：A1/A2/A5/A6 首批，A3/A7/A8 紧随同需求 | §4.3 模块按能力分域实现，M2 内不设子批次（Rust 一次交付 A1–A8）；四语平移逐语言全量；AC 判定口径不随批次变化 |
| Q4 | 采纳默认：config 仅显式拉取 + 轮询 helper，服务端零改造 | §4.3.6（poll helper 口径）；无任何服务端改动设计 |
| Q5 | 采纳默认：SDK 内置心跳后台任务 TTL/3 + 优雅退出 + 启停句柄 | §4.3.4（HeartbeatControl + runtime 退出通道） |
| Q6 | 采纳默认：显式 deregister 主 API + 尽力而为自动钩子兜底 | §4.3.4（Drop 语义冻结）；各语言钩子映射 §4.4 |
| Q7 | 采纳默认：mesh 默认 `http://127.0.0.1:8100`，env/构造覆盖，不经 config 分发 | §4.2 设置表（三地址同口径，构造参数 > env > 默认冻结） |
| Q8 | 采纳默认：v0.x 源码交付，无发布链 | §4.7 README 安装节（仓库引用/vendor）；Go module 占位名注明 |
| Q9 | 采纳默认：独立 semver + 兼容矩阵 | §4.5 semantic-spec 兼容矩阵节；D8 |
| Q10 | 采纳默认并定稿：Java 17+/TS Node 18+/Python 3.10+/Go 1.22+/Rust MSRV 1.80 下限、stable 工具链（两点口径分开） | §4.4 基线表；§6.6 矩阵（N1 处置：下限=1.80 rust-version，工具链=stable 随 rust-toolchain.toml，本机 stable 注释锁 1.100.0） |
| Q11 | 采纳默认：仅 demo 两服务迁移 | §4.6（mesh/registry/config 内部调用不迁移） |
| Q12 | 采纳默认：Rust 参考实现 + 语言无关规格文档，场景清单 GATE2 冻结 | §4.5 落位与转录规则；§6.4 清单 S1–S11（本文为冻结来源） |
| Q13 | **修正裁决**：AC-11② 锚定既有 `bash velox-demo/scripts/acceptance.sh`；不新增仓库根 acceptance.sh；非 Rust 场景脚本归各语言目录、形态命名 GATE2 定稿 | §2.1/§4.6（锚点采纳）；**本文定稿其形态与命名**：`clients/<lang>/scripts/e2e.sh`（§4.1/§6.1）——GATE2 复核 |
| N1 | MSRV 下限 ≠ 工具链锁定，02 中分开表述 | §2.1/§4.4/§6.6 已分述 |
| N2 | acceptance.sh 实存于 velox-demo/scripts/ | 全文按修正裁决执行（§4.6、§6.6），无仓库根新脚本 |
| N3 | NFR-4/NFR-7 无独立 AC | E1–E8 事件清单 + 日志红线并入语义规格冻结清单（§4.3.8/§6.4）；UT 断言落 §6.5；03（v1）已对齐，GATE2 交叉复核 |
| N4 | 宪章「当前至 0004」滞后 | §3.4 M1 第 2 条随 ADR 0007 一并修正（改为「以目录实际清单为准」防再滞后） |
| N5 | AC-14 三项数值为判定线 | §6.5 NFR-2（不得放宽；测量口径已定义） |
| N6 | 治理前置落为可执行工序门 | §3.4 M1 前置门（DA 开工前置检查 + TC-01④ 机械判据） |
| N7 | go 缺失，Go 批次不可本机执行 | §2.5 事实留痕 + §6.6 守卫/留痕/补验命令（写明 goenv shim 损坏具体原因；GATE3 遗留清单口径） |

---

## 附：设计完备性自查（F-GATE2 对照）

- 逐 FR 覆盖：FR-1~12 全部有设计落点（§1 映射表），组件/接口/数据流/目录/错误处理/依赖选型到 DA 可执行粒度（§3~§6）；
- 治理前置：§3.4 五件处置（含 architecture.md 同步与 semantic-spec 转录），M1 先于一切代码；
- 环境事实：§2.5 + §6.6 本机可执行命令逐条给出（java/maven/node/python ✓，go 守卫留痕）；
- 代码库匹配：§2 全部只读实证 @ab95c5e（含心跳路由 {name} 段、config 实际错误码 `config_not_found` 等对 01 示意名的修正）；
- 备选取舍：§7 九项议题均有推荐与否决理由；
- NFR 量化：§6.5 七条全部有方法与判定线；
- 冻结留白闭合：TC-06①②（生命周期口径）、TC-09④（watch 钳制）、TC-17（地址优先级）、TC-23（场景清单）已在 §4.6/§6.4 冻结，待 GATE2 确认。
