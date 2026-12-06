# 需求评审报告：003-velox-client（GATE1）

> 关口：F-GATE1（需求评审关口，非终验；本报告即 GATE1 裁决权威记录）
> 变更身份：CHANGE_ID=003-velox-client | TRACK=brd | DOMAIN_ID=001-client-access | 风险档=Standard（**终审维持**）| 路径变体=完整
> 被审工件：`velox-mono/docs/specs/003-velox-client/01-requirements.md`（FR-1~12 / NFR-1~7 / AC-1~16 / 边界 12 项 / §7 待确认 13 条）
> 需求来源：`velox-mono/docs/brd/005-velox-client.md`（BRD-005，原件未跟踪不入库）
> 证据落盘：`.eases/003-velox-client/checklists/admission-GATE1.json`（含工作树快照）
> 执行层：`CLI_PRIMARY=pi` / `CLI_SELECTED=pi` / `CLI_ATTEMPT=1/2`（Pi 会话直接执行评审本体）
> 评审基线：主检出 `ab95c5e`（与代码 worktree 基线一致；本关口只读取证，未写代码、未动 worktree）

---

## 1. 评审结论

**通过（PASS）**——无驳回项。

理由：12 条 FR 均以「作为谁 / 在什么场景 / 期望什么行为」三要素表述且可判定真伪；16 条 AC 均为 Given/When/Then 形态并附验证方式分级（UT/IT/CONS/BUILD/DOC/GOV），与 FR 一一对应（NFR-4/NFR-7 无独立 AC，见观察项 N3）；边界与异常 12 项覆盖启动期/运行期控制面不可用、限流、watch 协议边界、响应异常、并发、生命周期、配置、地址校验、权限、国际化、契约演进；范围外 8 项逐条对应 BRD §4「不做」且补充 SA 归纳两项，无范围蔓延。影响面代码证据链经主检出只读抽查**逐条属实**（workspace members 7 项、velox-client/ 空目录、ADR 0001–0004+0006、demo 两份 lifecycle.rs 各 9 处调用点、reqwest 0.12 已声明、TTL 默认 30s、限流默认 10 并发、watch 缺省 30s/上限 300s、mesh 数据面/管理面路由、错误契约），**唯一失实处为 Q13/§8.1 的 acceptance.sh 侦察结论**——该结论在本关口以证据修正并裁决闭合（§3 Q13），不构成返工依据。治理预登记（subsystems.md + ADR 0007 + 宪章 Directory Structure 修订）已按「先于任何代码」登记为实施前置（§8.3 + FR-1 + AC-1④）。风险档终审维持 Standard（§5）。ease 契约 F1-ENV-01 / F1-REQ-01 / F1-SEM-01 PASS，F1-DELTA-01 合规跳过，F1-DOM-01 / F1-TRC-01 / F1-BASE-01 与文档追溯图谱在流水线布局无对应工件形态，登记为契约缺口（§8，不作为驳回依据）。

---

## 2. 需求质量检查

### 2.1 FR / AC 可判定性逐项核对（评审要求 1）

| 需求 | 对应 AC | 结论 | 判定依据（可判定性 / 验证方式） |
|---|---|---|---|
| FR-1 子系统落地与交付形态（C1/C2；R1–R5） | AC-1 | 满足 | ①`rg '"velox-client"' Cargo.toml` 命中 members（可机械执行）；②五语目录落位与 Q1 裁决一致；③`scripts/run.sh status` 无新增常驻服务（**已核实 run.sh 有 status 子命令**，第 144/195 行）；④GOV 三件工件存在性检查。Given 假定治理前置三件完成，顺序约束另见观察项 N6 |
| FR-2 注册生命周期（A1；心跳口径） | AC-2 | 满足 | 四分支全可测：注册后实例可见（IT）、心跳间隔 ≈ TTL/3（IT 侧时间戳或 SDK 埋点）、注销无残留（IT）、连续 3 次心跳失败恢复后未被 TTL 剔除（故障注入 IT）；⑤UT 断言默认值 = TTL/3（30s TTL → 10s，**已核实 `velox-registry/src/config.rs:48` heartbeat_ttl_secs=30**） |
| FR-3 服务发现（A2） | AC-3 | 满足 | 预置 2 服务 3 实例（含 1 不健康）→ 列表返回 2 服务、healthy 过滤、缓存命中与显式刷新，三分支可测（IT/UT） |
| FR-4 发现订阅（A3） | AC-4 | 满足 | 四分支（挂起→超时 200 空转 / 变更及时返回 / 响应 index 纠正 / timeout_secs 钳制 ≤300s）均有服务端既有行为锚点（**已核实 `velox-registry/src/api.rs:446-488` 边界测试：非法 index/timeout → 400 `invalid_parameter`，`timeout_secs=0/301` 拒绝**）；CONS 断言五语一致 |
| FR-5 配置读取（A4；Q4 约束） | AC-5 | 满足 | 读写一致性（IT）、限流注入触发 429 后退避消化且不抛瞬时错（IT）、轮询 helper 可配间隔（UT）；**已核实限流默认 10 并发（`velox-config/src/config.rs:39-48`「未配置取 10」）、`/healthz` 豁免** |
| FR-6 mesh 调用封装（A5；Q7） | AC-6 | 满足 | 服务名调用 2xx（IT）、非 2xx → 结构化错误（CONS）、默认地址与覆盖通道（UT）；**已核实数据面 `ANY /proxy/{service}` 与 `/proxy/{service}/{*rest}`（`velox-mesh/src/api.rs:26-28`）** |
| FR-7 统一错误契约（A6） | AC-7 | 满足 | 四类稳定码 + 非 JSON + 缺 code 共六分支，五语一致（CONS+UT）；**已核实 `velox-registry/src/error.rs:37-59` 产出 `{"code","message"}`（instance_not_found / service_not_found / persist_failed / invalid_parameter）** |
| FR-8 header 注入点（A7） | AC-8 | 满足 | 存在性 + 注入出现在所有出站请求 + 默认不注入（UT+IT 抓包），可判定 |
| FR-9 降级语义（A8；C6） | AC-9 | 满足 | 只读降级带标识、写调用快速失败（响应时限 < 配置超时，可测）、恢复续约、无崩溃无死锁无泄漏（CONS+IT 故障注入） |
| FR-10 跨语言一致性语义规格（C4；Q12） | AC-10 | 满足 | DOC+GOV 核对规格文档冻结五项口径与场景清单（GATE2 时点核验）；CONS 对 BRD §5.1–5.5 场景五语全通过 |
| FR-11 demo 迁移（R1 复用锚点；Q11） | AC-11 | 满足 | ①四命令全绿零回归（BUILD）；②端到端全绿（**入口经本关口 Q13 修正裁决锚定既有 `velox-demo/scripts/acceptance.sh`**，见 §3）；③手写接入逻辑消解（**已核实两份 lifecycle.rs 各含 5 处 reqwest 引用、9 处注册/心跳/注销调用点**，`rg -c reqwest` 可机械判定） |
| FR-12 各语言接入文档与最小示例 | AC-12 | 满足 | 每语言 README + 最小可运行示例，抽查 Rust + 一门非 Rust 实跑（DOC） |
| NFR-1 轻依赖底线（C5） | AC-13 | 满足 | 五语依赖清单 GOV 评审 + Rust 新增依赖必须入 `[workspace.dependencies]`（章程纪律），可机械核查 |
| NFR-2 性能开销 | AC-14 | 满足 | P99 < 1ms / 内存增量 < 10MB / 长稳 ≥30min 空闲 CPU < 1%，三项量化；**数值经本关口确认采纳为判定线**（§3 裁决 Q-附） |
| NFR-3 资源与退出安全 | AC-15 | 满足 | 优雅退出后线程/goroutine/timer 数回落基线、重复 `deregister()` 幂等（UT+IT） |
| NFR-4 可观测性 | （无独立 AC） | 部分覆盖 | 错误 code 由 AC-7 覆盖；日志钩子/事件与「日志不含敏感信息」无独立 AC → 观察项 N3 |
| NFR-5 兼容性 | AC-16 | 满足 | 各语言在 Q10 定稿基线上构建测试通过 + 兼容矩阵；**Rust 口径措辞需按 Q10 裁决澄清（MSRV 兼容下限 ≠ 工具链锁定）** → 观察项 N1 |
| NFR-6 交付门槛扩展 | AC-16 | 满足 | 各语言检查命令纳入门槛脚本并可执行；章程级修订处置见 §6 |
| NFR-7 安全 | （无独立 AC） | 部分覆盖 | 范围外第 5 条 + FR-8 注入点已界定；「日志与错误信息不得记录鉴权头/凭据」无独立 AC → 观察项 N3 |

**能力矩阵覆盖对账（BRD §2.3 A1–A8 → FR）**：A1→FR-2、A2→FR-3、A3→FR-4、A4→FR-5、A5→FR-6、A6→FR-7、A7→FR-8、A8→FR-9，**八项全覆盖无遗漏**；A4「配置变更监听」按 Q4 降为显式拉取 + 轮询 helper，与 BRD §4 不做·第 1 条（服务端零改造）一致。

**业务约束覆盖对账（BRD §3 C1–C6）**：C1→FR-1（无进程/无端口/无新部署单元，AC-1③ 兜底）、C2→FR-1 + FR-10、C3→FR-6 + 范围外第 2 条、C4→FR-10 + AC-10、C5→NFR-1 + AC-13、C6→FR-9 + AC-9，**六条全覆盖**。

### 2.2 边界与异常覆盖（评审要求 1）

§5 共 12 项，逐项可判定且与 FR/AC 闭环：①启动期控制面不可用（明确错误不静默吞错）；②运行期降级 + 「无快照」显式错误（防空数据误用）；③429 退避上限与最大重试次数可配、超限抛明确错误（不无限重试）；④watch 协议边界（非法 index → 400、timeout 钳制、连接断开自动重建并以响应 index 恢复游标）；⑤响应异常（5 类均归一为结构化错误、不 panic）；⑥并发与线程安全（按各语言内存模型，Rust Send+Sync 等，口径进语义规格）；⑦生命周期边界（未 register 先 deregister、重复 register、进程未 deregister 退出 → TTL 兜底）；⑧配置边界（404 稳定 code 透传、轮询间隔 ≤0 构造期拒绝）；⑨地址与网络配置（非法 URL 构造期拒绝、构造参数优先于环境变量）；⑩权限（无凭据管理面，仅 FR-8 注入点）；⑪国际化（code 英文稳定标识、message 透传不本地化）；⑫服务端契约演进（零改造，缺口另立需求流）。

对照 BRD §5 业务验收期望 1–7：期望1→AC-2/AC-11②、期望2→AC-4、期望3→AC-9、期望4→AC-5、期望5→AC-6、期望6→AC-13、期望7→AC-11①/②+AC-16，**七项全部落 AC，无悬空期望**。

### 2.3 范围外清单对 BRD §4 核对（评审要求 1）

§6 八项 = BRD §4「不做」八项逐条对应：①服务端零改造（缺口另立需求流）②管理面/平台工具③五语之外语言④框架深度集成⑤鉴权/mTLS/多租户⑥公网发布链⑦性能基准/压测工具集（仅保留验收用最小基准）⑧业务侧服务治理逻辑（LB/熔断/编排）。SA 补充两项（A4 服务端 watch 与订阅升级、三件套内部调用迁移不强制）均有 BRD 依据（Q4/Q11），措辞未越权。**无范围蔓延、无遗漏**。

### 2.4 语义漂移对账（契约 F1-SEM-01 的前置）

- 需求原文对账：任务文本原文与 BRD §0 verbatim 完全一致（01 头部已显式声明「无漂移」，经本关口逐字比对属实）。
- BRD → 01 语义对账：01 §1.2 目标四条 = BRD §1 动机 + §2.1 定位 + §3 C1/C2 + §4 做·第 5 条；FR 编号不预设批次、AC 执行时点服从 Q2 裁决的表述与 BRD「实现形态细节不在 BRD 层裁定」一致；01 未引入 BRD 之外的新语义。
- 唯一需修正的传递误差：BRD §5.7 引用 `scripts/acceptance.sh`（缺 `velox-demo/` 前缀，**BRD 原件笔误，BRD 不触碰**）→ 01 Q13 据此侦察并得出「不存在」的失实结论 → 本关口 Q13 修正裁决闭合（§3）。01 头部「不引入 BRD 之外的语义」表述成立。

---

## 3. Q1–Q13 待确认问题逐条裁决（GATE1 关口裁决，裁决即闭合）

> 口径：Q1–Q12 无否决理由即按 BRD 建议默认方案闭合；Q13 事实前提不成立，**否决原默认方案的关键部分并给出修正裁决**。裁决结果为需求冻结的一部分，F-AA / F-TA-D 必须据此落 02 / 03（01 §7 头部已自述「裁决结果须回写本文与后续工件」；002 先例为裁决即闭合、评审报告为权威记录）。

| # | 问题 | 裁决 | 裁决依据 / 修正要点 |
|---|---|---|---|
| Q1 | 仓库布局：Rust crate 与四语言目录落位 | **采纳默认** | 默认：Rust = workspace 顶层 crate `velox-client/`；四语言 = 仓库根 `clients/{java,typescript,python,go}/`，各带构建清单；ADR 0007 固化。依据：主检出实证 `velox-client/` 空目录已存在（落位顺水推舟）、根 `Cargo.toml` members 现为 7 项且无 velox-client、`clients/` 现不存在；ADR 目录实存 0001–0004 + 0006（0005 缺位），**0007 编号顺延与目录现状一致**；与宪章 Clarifications #5「仓库根不新增文件/目录」的冲突由 §8.3.2 宪章修订同步消解，AC-1④ GOV 检查兜底 |
| Q2 | 交付批次：五语齐发 vs 分批 | **采纳默认** | 默认：分批——Rust 参考实现先行（含 demo 迁移验收），其余四语按参考实现平移（建议序 Go → Java → TS → Python，可并行），每语言独立过 GATE3。依据：Rust 先行可尽早暴露语义规格（FR-10）缺陷；**环境事实留痕（任务项 5）**：本机 java 21.0.2 / node 26.13.1 / python 3.13.0 可用、**go 工具链缺失**（TA-C 03 §3.4 已留痕），Go 批次的门槛命令在本机不可执行 → 执行轮须补装环境或按终验降级留痕规则处理（写明原因），该口径随 §6 交付门槛裁决一并落 GATE2/03 定稿 |
| Q3 | 能力优先级：A1–A8 是否全为首批 | **采纳默认** | 默认：A1/A2/A5/A6 首批硬性；A3/A7/A8 紧随同需求内交付；A4 监听除外（Q4）。依据：与 §6 范围外一致，且 AC 判定口径不随批次变化（01 已明示） |
| Q4 | 配置变更监听：服务端无 watch API | **采纳默认** | 默认：首批仅显式拉取 + 应用层轮询 helper（间隔可配）；服务端 watch 落地后另立小需求流。依据：与范围外第 1 条「服务端零改造」自洽；**已核实 config 服务端仅 GET/PUT/DELETE + 限流层，无 watch 端点（`velox-config/src/api.rs:33-45`）**，subsystems.md 列为 v0.2 规划 |
| Q5 | 心跳调度责任 | **采纳默认** | 默认：SDK 内置后台任务 + 优雅退出 + 暴露启停句柄；默认间隔 = heartbeat_ttl/3（30s → 10s）可配。依据：对齐章程「后台任务必须有优雅退出通道」硬性规范；NFR-3/AC-15 已按此口径约束；**TTL 默认 30s 已核实** |
| Q6 | 进程退出注销语义 | **采纳默认** | 默认：显式 `deregister()` 为主 + 各语言惯用尽力而为自动钩子（Rust Drop / Java shutdown hook / Python atexit / TS·Go 信号钩子）兜底。依据：AC-2 以显式 API 为主路径、钩子作边界断言（§5.7），与 registry TTL 剔除兜底形成双保险 |
| Q7 | mesh 地址解析：默认值与配置通道 | **采纳默认** | 默认：`http://127.0.0.1:8100`，环境变量/构造参数可覆盖，不经 velox-config 分发。依据：本地配置即可、避免中心化分发耦合；registry/config 地址同口径（构造参数优先于环境变量，§5.9）进语义规格，GATE2 冻结 |
| Q8 | 发布通道 | **采纳默认** | 默认：v0.x 源码即交付（仓库引用/子模块/vendor）；公网发布链列后置演进需 ADR。依据：与范围外第 6 条一致；避免 CI 凭据与版本同步在 v0.x 引入 |
| Q9 | 版本策略 | **采纳默认** | 默认：各语言独立 semver + 官方维护「SDK 版本 × velox 核心版本」兼容矩阵（以 `/api/v1/` 契约与稳定错误码为准绳）。依据：与 NFR-5 一致；契约演进由 §5.12 约束 |
| Q10 | 语言版本基线 | **采纳默认并定稿（附口径澄清）** | 定稿基线：Java 17+ / TypeScript Node.js 18+ / Python 3.10+ / Go 1.22+ / **Rust = workspace MSRV 1.80 为代码兼容下限**（根 `Cargo.toml` `rust-version = "1.80"`），**构建工具链随 `rust-toolchain.toml`（`channel = "stable"`，注释锁 1.100.0）——MSRV 兼容下限 ≠ 工具链锁定版本**，两点口径须在 02/NFR-5 中分开表述（TA-C 03 OP-10 同口径）。本机 java 21 / node 26 / python 3.13 实测满足基线，go 缺失已留痕（见 Q2） |
| Q11 | workspace 内复用范围 | **采纳默认** | 默认：velox-demo 两示例服务迁移作验收锚点；mesh/registry/config 内部 HTTP 调用不强制迁移。依据：避免大范围重构耦合本需求；FR-11/AC-11 按此口径写 |
| Q12 | 语义规格载体 | **采纳默认** | 默认：Rust 参考实现 + 一份语言无关语义规格文档（`docs/specs/003-velox-client/` 工件内或其引用的独立规格文件），一致断言场景清单 GATE2 冻结。依据：C4 硬约束需要单一规格源；冻结时点落在 GATE2 与章程「用例先行定稿（GATE2 冻结）」一致 |
| **Q13** | 端到端验收脚本入口（SA 新增发现） | **否决原默认方案的事实前提，修正裁决** | **事实修正**：`acceptance.sh` **实存于 `velox-demo/scripts/acceptance.sh`**（本关口 `ls` 实证；宪章 §IV「端到端验收统一走 `velox-demo/scripts/acceptance.sh`」、velox-mono/AGENTS.md 常用命令、TA-C 03 §3.3 与 TC-35 三处口径一致）。SA 侦察仅查仓库根 `scripts/`（实存 build/common/package/run/test + README，确无 acceptance.sh），据此得出「不存在」的失实结论；BRD §5.7 引用 `scripts/acceptance.sh` 系**BRD 原件笔误（缺 `velox-demo/` 前缀）**，BRD 不触碰。<br>**修正裁决**：①AC-11② 端到端验收锚点 = 既有 `bash velox-demo/scripts/acceptance.sh`（demo 迁移后必须全绿，含注册/发现/mesh 转发/宕机剔除/优雅注销既有段）；②**不新增仓库根 acceptance.sh**（与宪章 Clarifications #5「仓库根不新增文件/目录」一致）；③五语生命周期端到端场景按 Q2 批次扩展——Rust 批次随 acceptance.sh 既有段 + demo 迁移回归，非 Rust 批次场景脚本落位随 Q1 裁决归入各语言目录，形态与命名由 GATE2 语义规格/架构定稿；④01 §8.1 `scripts/` 行「无 acceptance.sh」失实表述随裁决回写修正，下游一律以本裁决口径执行 |
| Q-附（AC-14 约定） | NFR-2 量化值确认 | **确认采纳为判定线** | AC-14 自述「建议值经 GATE1 确认后即为判定线」：单次调用封装开销 P99 < 1ms、空闲内存增量 < 10MB、长稳 ≥30min 空闲 CPU < 1%，三项采纳为判定线（GATE2 语义规格可复核校准，不得放宽） |

**裁决后开放问题全集 = ∅**（Q1–Q13 全部闭合；Q13 以修正裁决闭合）。

---

## 4. 影响面代码证据链核验（主检出 @`ab95c5e` 只读抽查，评审要求 3）

| 01 中的现状声明 | 只读核验结果 | 判定 |
|---|---|---|
| 根 `Cargo.toml` members 含 7 成员、无 velox-client | 实读：velox-mesh / velox-config / velox-registry / velox-demo/{provider,consumer,fixture-protocols} / velox-common，共 7 项，无 velox-client | 属实 |
| `velox-client/` 空目录已存在（0 文件） | `ls -la`：目录存在，0 个文件 | 属实 |
| `[workspace.dependencies]` 已有 reqwest 0.12 | 实读：`reqwest = { version = "0.12", default-features = false, features = ["json","rustls-tls","http2","stream"] }` | 属实 |
| MSRV = 1.80 | 根 `Cargo.toml` `rust-version = "1.80"` ✓；`rust-toolchain.toml` 为 `channel = "stable"`（注释锁 1.100.0）——**MSRV 属实，但「随 rust-toolchain.toml」的措辞未区分兼容下限与工具链锁定** → 观察项 N1（Q10 裁决已澄清） | 属实（措辞待澄清） |
| ADR 目录现状 0001–0004、0006（0005 缺位） | 实读：`0001-mono-repo-layout / 0002-log-rotation / 0003-log-to-common / 0004-config-sqlite-storage / 0006-mesh-protocol-plugins` | 属实 |
| 宪章 Directory Structure 中「当前至 0004」文本滞后 | 实读宪章第 89 行 `adr/ # 架构决策记录（编号顺延，当前至 0004）` | 属实（01 已登记为不阻塞的治理维护项） |
| `docs/domains/` 当前为空，DOMAIN_ID 无冲突 | `ls` 输出为空；`_pipeline-state.md` 登记「DOMAIN_ID=001-client-access（docs/domains/ 为空，新设）」，编号映射 BRD-005 → 003-velox-client（先例 002 ← BRD-004）符合宪章 Numbering Rules「沿用既有登记，不重取号」 | 属实 |
| 交付门槛 = 仓库根四条 cargo 命令（章程 Clarifications #1） | 实读宪章 §III 第 32 行四命令 + Clarifications #1 | 属实 |
| 宪章 Clarifications #5「仓库根不新增文件/目录」 | 实读宪章第 128 行 | 属实 |
| demo 两份 `lifecycle.rs` 重复接入逻辑，各 9 处调用点 | `rg -c` 各 9 处（heartbeat/register/deregister）；且各含 5 处 `reqwest` 引用（AC-11③ 可机械判定） | 属实 |
| registry 注册/心跳/注销/发现/watch 路由 | 实读 `velox-registry/src/api.rs:37-54`：`POST .../instances`、`PUT .../heartbeat`、`DELETE .../instances/{id}`、`GET /services`、`GET /watch` | 属实 |
| watch 缺省 30s、上限 300s；非法参数 400 | 实读 `api.rs:446-488` 边界测试（index 非数字/负数/溢出/空、timeout 0/301 全部 400 `invalid_parameter`）+ subsystems.md「API 概览 v0.2」第 175-176 行口径 | 属实 |
| 心跳 TTL 默认 30s | 实读 `velox-registry/src/config.rs:48` `heartbeat_ttl_secs: 30` | 属实 |
| config 读面 + 限流默认 10 并发 + `/healthz` 豁免 | 实读 `velox-config/src/api.rs:33-45`（GET namespace/key、`/healthz` 豁免）+ `config.rs:39-48`（「未配置取 10」） | 属实 |
| mesh 数据面 `/proxy/{service}`、管理面 `:8101` 不在封装范围 | 实读 `velox-mesh/src/api.rs:26-28`（数据面 `any(proxy_root/proxy_rest)`）与 `:36-40`（管理面 routes/status/plugins 启停） | 属实 |
| 错误契约 `{"code","message"}` 稳定标识 | 实读 `velox-registry/src/error.rs:37-59`（instance_not_found / service_not_found / persist_failed / invalid_parameter）+ `docs/development.md:83-86` | 属实 |
| `clients/{java,typescript,python,go}/` 不存在 | 仓库根无 `clients/` | 属实 |
| `scripts/` 只有 build/common/package/run/test + README，**无 acceptance.sh** | 仓库根 `scripts/` 实读属实（6 项）；**但据此推断「acceptance.sh 不存在」失实——实存于 `velox-demo/scripts/acceptance.sh`**（宪章 §IV / AGENTS.md / TA-C 03 §3.3 口径一致） | **部分失实 → Q13 修正裁决（§3）** |
| context.json 有效（schema 1.0 / git 块） | harness `validate_flow_context.py --input … --change 003-velox-client --domain 001-client-access --track brd` → `{"status":"passed","failures":[]}`；git 块 `feature/003-velox-client` + worktree `/Users/jon/opensource/velox-003-velox-client` + policy auto + isolation active，与 dev-pipeline 准入映射一致 | 属实 |

**核验结论**：影响面证据链 18 项中 17 项完全属实、1 项部分失实（acceptance.sh 侦察），该失实已由本关口 Q13 修正裁决闭合，**不构成驳回项**；无虚构文件、无失实行为描述。

---

## 5. 风险档终审（GATE1 关口职责，评审要求 4）

**终审结论：维持 Standard（不升 Strict，不降 Lite）。**

Standard 信号逐项实证：
1. **新 workspace crate**：根 `Cargo.toml` members 与 `[workspace.dependencies]` 属共享构建配置，新增 `velox-client` 成员（已核实 members 现无该项）。
2. **非 Rust 构建链入仓**：`clients/<lang>/` + go.mod / pom.xml / package.json / pyproject.toml 与各自锁文件、依赖缓存，首次把非 Rust 生态引入仓库（宪章 Directory Structure 须修订）。
3. **跨模块 / 布局传导**：velox-demo 三 crate 迁移（FR-11/AC-11）+ 治理文件级联（subsystems.md / architecture.md / ADR 0007 / constitution.md / AGENTS.md）+ 交付门槛扩展传导至全部后续 feature。
4. **可能新增依赖**：四语言工具链为新增依赖面；Rust 侧复用既有 reqwest 0.12（预期零新增或极少新增，NFR-1/AC-13 已设 GOV 检查）。

Strict 信号逐项排除（均已核实成立）：
- 数据迁移：无（demo 迁移为代码重构，不涉持久化数据）；
- 安全：无（v0.x 无鉴权/mTLS，SDK 仅留 FR-8 注入点；范围外第 5 条）;
- 公共 API 契约变更：无（**服务端三件套零改造**在 FR-1 目标 3、§5.12、§6.1 三处硬约束；SDK 为新增制品而非既有契约变更）;
- 跨系统：无（单仓库内多语言交付）;
- 不可逆 / 高可用事务一致性：无（库制品；降级为 mesh 既有口径的客户端复刻）。

**升档触发条件（预登记）**：若后续裁决引入鉴权 / mTLS、公网发布链、或夹带服务端 watch 改造（config 服务端能力），须重新评估档位（01 §9 已自述）。

---

## 6. 治理预登记核对与交付门槛扩展裁决（评审要求 5、6）

### 6.1 治理预登记（BRD §6 → 实施前置条件）

| BRD §6 预登记项 | 01 中的处置 | 判定 |
|---|---|---|
| 子系统边界变更：`docs/subsystems.md` 新条目 + ADR（建议 0007），**先于代码** | §8.3.1 登记；FR-1「子系统落位的前置条件 = §8.3 治理前置三件完成，**先于任何代码合入**」；AC-1④ GOV 检查三件工件存在且相互一致；§8.2 登记 architecture.md 拓扑/通信协议表同步 | **已登记（先于代码）** ✓ |
| 宪章 Directory Structure 修订（NON-NEGOTIABLE，语义化版本递增 + AGENTS.md 同步） | §8.3.2 登记（含与 Clarifications #5 冲突的消解）；FR-1/AC-1④ 绑定 | **已登记** ✓ |
| 交付门槛扩展（各语言构建/测试检查） | §8.3.3 + NFR-6 + AC-16 登记为待裁决治理项 | **已登记**，裁决见 §6.2 |
| workspace 依赖纪律（依赖只声明于根 `[workspace.dependencies]`） | §8.3.4 + NFR-1 + AC-13 登记 | 已登记 ✓ |
| HTTP + JSON 章程一致 / Library-First 方向一致（demo lifecycle.rs 重复为反面证据） | §8.3.5 + §1.1 + FR-11 登记 | 已登记 ✓ |
| Git/CI（锁文件与依赖缓存、`.gitignore`、CI 缓存策略） | §8.3.6 + §8.1 `.gitignore` 行登记 | 已登记 ✓ |

**核对结论（任务项 6）：通过**——「docs/subsystems.md 修订 + ADR 0007 + 宪章 Directory Structure 修订」三项均已登记为**实施前置条件且绑定「先于任何代码合入」**，无缺失。

### 6.2 交付门槛扩展议题裁决（任务项 5 留痕）

- **事实**：现行交付门槛 = 仓库根四条 cargo 命令（章程 §III / Clarifications #1），**不覆盖非 Rust 语言**（已实读宪章核实）；本机工具链 java 21.0.2 + Maven 3.10.2 / node 26.13.1 + npm 11.20.0 / python 3.13.0 + pytest 9.1.1 **可用**，**go 缺失**（与 TA-C 03 §3.4 一致）。
- **裁决**：①**增补成立**——各语言构建/测试检查（按各语言惯用命令，如 `go test` / `mvn verify` / `npm test` / `pytest`）纳入交付门槛的一部分，属**章程级修订**，与 §8.3.2 宪章 Directory Structure 修订同工序落地（Clarifications #1 修订 + 语义化版本递增 + AGENTS.md 同步），列为本需求实施前置；②**Rust 侧底线不变**——四命令全绿仍是 AC-11①/AC-16 硬判据；③**具体命令矩阵与执行档位**由 GATE2 语义规格 / 架构定稿，03 定稿时同步闭合 TA-C OP-13；④**go 缺失的处置口径**：Go 批次执行轮在本机不可执行门槛命令时，须补装环境后补验，或按 QA 终验降级留痕规则处理（**写明具体原因**，不得记「未跑」），并在 GATE3 遗留问题清单注明。

---

## 7. ease 关口契约执行记录（`brd-flow-1-to-flow-2.md`，Standard 档必做）

| Gate ID | 必须验证的内容 | 结论 | 证据 / 反证尝试 |
|---|---|---|---|
| F1-ENV-01 | 宪章存在并包含 MUST/SHOULD；领域目录结构合规 | **PASS** | 宪章 `velox-mono/memory/constitution.md` 存在，含 NON-NEGOTIABLE 条款（§III Test-First、§VIII Relative Paths、Directory Structure、Numbering Rules）与 Clarifications #1–#5（实读第 20-130 行）；仓库布局与宪章 Directory Structure 一致（velox-mono 入口 / specs / brd 不入库 / 仓库根 cargo 命令）；`docs/domains/` 存在（空），DOMAIN_ID 预分配无冲突（`_pipeline-state.md` 编号映射登记）。反证尝试：查找缺失原则或非法目录——未发现（唯一滞后项为宪章「adr 当前至 0004」文本，实存 0006，01 §8.2 已登记为不阻塞维护项） |
| F1-DOM-01 | 核心/支撑/通用域、限界上下文、上下文映射、聚合根/实体/值对象、统一语言均完成 | **缺口登记（不驳回）** | 流水线布局无 DDD 领域建模工件形态：`docs/domains/001-client-access/` 未产出，dev-pipeline 工序序列无领域分析工序；01 §8.2 仅登记归属（由 ease-analysis 流程维护）。见 §8 |
| F1-REQ-01 | 每个用例有 Actor、Goal、主成功路径、异常/边界；每条规则可验证；成功标准可量化 | **PASS（实质等效）** | 逐 FR 核对：FR-1~12 均含 Actor（作为…）/ 场景（在…）/ 行为（期望…）三要素，主成功路径由 AC Given/When/Then 承载，异常/边界见 §5 十二项；规则可验证（NFR-1~7 均附验证方式）；成功标准可量化（AC-14 三项量化 + 其余 AC 二值可判定）。反证尝试：寻找模糊、无 Actor、无失败路径或主观指标的反例——未发现；以 FR/AC 形态而非 UC 表形态承载，实质满足该 Gate 意图 |
| F1-TRC-01 | `context.json` 有效；分析报告索引完整；specify→plan→tasks 完整且文件非空 | **部分 PASS + 缺口登记** | `context.json` **有效**：harness `validate_flow_context.py` → `{"status":"passed","failures":[]}`（schema_version 字符串 "1.0"、change_id/domain_id/track 与任务一致、git 块符合准入映射）；工件非空：01-requirements.md（36.7KB）、03-test-cases.md（23.5KB，F-TA-C 并行波次）。「分析报告索引」与「specify→plan→tasks 生命周期产物」在流水线布局无对应工件形态 → 见 §8 |
| F1-BASE-01 | 领域基线有效；活动 UC/BR 来源、ID、状态、DDR 完整；NEW/MOD 集合对账 | **缺口登记（不驳回）** | 流水线无领域基线 / UC-BR DDR 工件形态；语义基准对账由「BRD §0 verbatim 逐字一致 + §2.4 语义漂移对账 + BRD-005 → 003-velox-client 编号映射登记（`_pipeline-state.md`）」等效承载。见 §8 |
| F1-DELTA-01 | 增量模式、匹配领域、delta-analysis、MOD 前后/原因、规则历史、追加标记 | **合规跳过** | 契约自述「增量专属 Gate 仅当 `REQUIREMENT_MODE=incremental-domain` 时启用」；本 feature 为新子系统需求（非增量域模式），该 Gate 未启用 |
| F1-SEM-01 | 阻断性歧义、假设和业务语义冲突已获得确认；开放问题全集非空即失败 | **PASS** | Q1–Q13 逐条裁决（§3），裁决后开放问题全集 = ∅；Q13 事实前提经证据修正后闭合（acceptance.sh 实存性已核实）；语义冲突（BRD §5.7 引用笔误 vs 宪章 §IV 口径）已显式裁决 |
| 内置文档追溯验收 | 反向恢复 documents/artifacts 全集、稳定 ID/锚点一致性、关系出处、图谱快照 | **缺口登记（不驳回）** | 流水线布局无追溯矩阵 / 文档图谱快照工件形态（harness `document_graph.py` 存在但本流水线未产出图谱工件）；等效追溯检查 = 本报告 §2.4（BRD↔FR↔AC↔BRD §5 对账）+ §4（影响面证据链）。见 §8 |

---

## 8. ease 契约缺口（登记，不作为驳回依据）

| # | 契约项 | 缺口描述（流水线布局无对应工件形态） | 建议补齐（责任工序，Standard 档不强制） |
|---|---|---|---|
| G1 | F1-DOM-01 | DDD 领域建模全集（核心/支撑/通用域、限界上下文、上下文映射、聚合根/实体/值对象、统一语言）无工件；`docs/domains/001-client-access/` 目录存在但未产出内容 | 若启用 ease-analysis 流程，由领域分析工序产出 `docs/domains/001-client-access/` 领域文档；当前流水线以 DOMAIN_ID 预分配 + context.json 映射替代（编排者登记已落 `_pipeline-state.md`）。责任：ease-analysis（非本流水线工序） |
| G2 | F1-TRC-01 | 「分析报告索引」与「specify→plan→tasks 生命周期产物（gate-submission.md 等）」无工件形态；流水线以 01→02→03→04→05 五件套替代 | 无需补齐（流水线有意偏差，见 dev-pipeline「与 ease 生态的融合边界」）；如需兼容，可在 01 §1.1 增「证据索引」小节。责任：无（登记即止） |
| G3 | F1-BASE-01 | 领域基线、活动 UC/BR 的 ID/状态/DDR、NEW/MOD 集合对账无工件形态 | 同 G1；当前以 BRD verbatim + 语义漂移对账等效承载。责任：ease-analysis |
| G4 | 内置文档追溯验收 | 文档关联图谱快照 / 稳定 ID 锚点矩阵无工件形态 | 如需，可由 harness `document_graph.py` 在 GATE2 前生成一次图谱快照作为补充证据。责任：编排者（可选） |
| G5 | F1-DELTA-01 | 非缺口——增量专属 Gate 按契约自身条件未启用（REQUIREMENT_MODE ≠ incremental-domain） | 无 |

---

## 9. 驳回项

**无。**（本关口 PASS）

---

## 10. 观察项（不驳回，供下游携带）

| # | 描述 | 证据位置 | 处置建议 |
|---|---|---|---|
| N1 | 01 §1.1「MSRV = 1.80（rust-toolchain.toml + 根 Cargo.toml rust-version）」与 NFR-5「Rust = workspace MSRV 1.80（rust-toolchain.toml 事实）」未区分「MSRV 兼容下限（`rust-version = 1.80`）」与「工具链锁定（`rust-toolchain.toml` = stable 频道，本机 1.100.0）」 | 01 §1.1 / NFR-5；根 `Cargo.toml`、`rust-toolchain.toml`；TA-C 03 OP-10 同口径 | 不需返工；Q10 裁决已澄清两点口径，F-AA 在 02 中分开表述，GATE2 冻结时校准 |
| N2 | 01 §7.13 Q13 与 §8.1 `scripts/` 行的失实侦察结论（「不存在 acceptance.sh」）——实存于 `velox-demo/scripts/acceptance.sh` | 01 §7.13 / §8.1；`velox-demo/scripts/`（ls 实证）；宪章 §IV；velox-mono/AGENTS.md:27；TA-C 03 §3.3 + TC-35 | 不需返工（Q13 已修正裁决闭合，AC-11② 锚点明确）；01 若按自身 §7 头部约定回写裁决结果，须重取快照并由编排者重跑 verify；不回写则下游一律以本报告 §3 Q13 裁决为准（002 先例：裁决即闭合、评审报告为权威记录） |
| N3 | NFR-4（可观测性：关键事件日志接口/钩子）与 NFR-7（安全：日志与错误信息不得记录鉴权头/凭据）无独立 AC，仅部分由 AC-7 覆盖 | 01 §3 NFR-4 / NFR-7 与 §4 AC 列表 | 不需返工；建议 GATE2 定稿时并入 FR-10 语义规格冻结清单，或由 F-TA-D 在 03 定稿补齐对应用例（对齐冻结 AC） |
| N4 | 宪章 Directory Structure「adr/ 当前至 0004」文本滞后（实存 0006） | 宪章第 89 行；`docs/adr/` ls | 不需返工；01 §8.2 已登记为治理文档维护项，随 ADR 0007 工序一并修正 |
| N5 | AC-14 的 NFR-2 三项数值原为「建议值」，本关口已确认采纳为判定线（P99 < 1ms / < 10MB / 长稳 ≥30min 空闲 CPU < 1%） | 01 §3 NFR-2、§4 AC-14；本报告 §3 Q-附 | F-TA-D 在 03 定稿时按判定线锚定用例；GATE2 可复核校准但**不得放宽** |
| N6 | AC-1 的 Given 假定治理前置三件已完成（subsystems.md + ADR 0007 + 宪章修订），「先于任何代码合入」的工序门约束目前只体现在 FR-1 文字与 AC-1④ 的存在性检查 | 01 FR-1 / AC-1 / §8.3 | 建议 F-AA 在 02 中把「治理前置三件先于代码」落为可执行工序门（DA 开工前置检查），GATE2 复核 |
| N7 | 环境事实：go 工具链本机缺失（java 21 / node 26 / python 3.13 可用），Go 批次门槛命令本机不可执行 | TA-C 03 §3.4；本报告 §6.2 | Go 批次执行轮须补装环境后补验，或按终验降级留痕规则处理（写明具体原因），并在 GATE3 遗留问题清单注明 |

---

## 11. 下游工序携带注意事项

1. **Q1–Q13 裁决结果（§3）为需求冻结的一部分**：F-AA 必须在 02-architecture 中落实——布局 `velox-client/` + `clients/{go,java,typescript,python}/`（Q1）、分批交付且 Rust 先行（Q2）、A1/A2/A5/A6 首批与 A3/A7/A8 紧随（Q3）、config 仅显式拉取 + 轮询 helper（Q4）、SDK 内置心跳后台任务 TTL/3 + 优雅退出 + 启停句柄（Q5）、显式 deregister 为主 + 尽力而为自动钩子兜底（Q6）、mesh 默认 `http://127.0.0.1:8100` 且不经 config 分发（Q7）、源码即交付（Q8）、独立 semver + 兼容矩阵（Q9）、语言基线定稿含 Rust「MSRV 1.80 下限 / 工具链 stable」两点口径（Q10）、仅 demo 两服务迁移（Q11）、语义规格载体与 GATE2 冻结（Q12）。
2. **Q13 修正裁决为 AC-11② 的唯一权威锚点**：端到端验收走既有 `bash velox-demo/scripts/acceptance.sh`；**不新增仓库根 acceptance.sh**；非 Rust 批次的五语生命周期场景脚本落位随 Q1 裁决归入各语言目录，形态与命名由 GATE2 定稿。F-TA-D 定稿 03 时须据此校准（TA-C TC-35 已正确锚定该脚本，保持即可）。
3. **交付门槛扩展（§6.2）随宪章修订工序落地**：Clarifications #1 修订 + 语义化版本递增 + AGENTS.md 同步，与 Directory Structure 修订同工序；命令矩阵与执行档位 GATE2 定稿；go 缺失的处置口径（N7）在 Go 批次执行轮与 GATE3 显式留痕。
4. **治理前置三件（subsystems.md + ADR 0007 + 宪章 Directory Structure 修订）先于任何代码合入**（N6 建议在 02 落为工序门）；ADR 0007 同时修正宪章「当前至 0004」滞后文本（N4）。
5. **风险档维持 Standard**；若后续裁决引入鉴权/mTLS、公网发布链或夹带 config 服务端 watch 改造，须重新评估档位（§5 升档触发条件）。
6. **ease 契约缺口 G1–G4（§8）** 均为流水线布局无对应工件形态的登记项，不作为驳回依据；本关口不要求补齐。

---

*评审人：QA（GATE1）｜评审基线：主检出 `ab95c5e`｜证据文件：`.eases/003-velox-client/checklists/admission-GATE1.json`（内嵌 `velox-mono/docs/specs/003-velox-client` 工作树快照）*
