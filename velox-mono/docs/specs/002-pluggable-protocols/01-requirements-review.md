# 需求评审报告：002-pluggable-protocols（GATE1）

> 评审角色：QA（F-GATE1 需求评审关口，Standard 档全深度） | 评审轮次：第 1 轮（已用复审轮数 0）
> 被审工件：`docs/specs/002-pluggable-protocols/01-requirements.md`（F-SA 产物，271 行，13 FR / 13 AC / 5 NFR）
> 权威需求：`docs/brd/004-pluggable-protocols.md`（BRD 原件，只读） | 契约：`$EASE_ROOT/skills/ease-spec/gates/brd-flow-1-to-flow-2.md`
> 代码证据基线：worktree `/Users/jon/opensource/velox-002-pluggable-protocols` @ `f0295a5`（develop 基线，已验证 `git status --porcelain` 为空、HEAD=f0295a5）
> 本评审不写 05-acceptance.md（非终验）；同目录 03-test-cases.md v0 草案为平行工序产物，按任务约定不流入 GATE1。

## 1. 评审结论

**通过（PASS）。**

理由：13 条 FR 全部可判定、13 条 AC 均为可判定真伪的 Given/When/Then 口径并与 FR 一一对应；边界与异常覆盖完整（11 项）；范围外清单明确；Q1–Q9 上游裁决忠实落档；新增待确认 D-1~D-5 逐条裁决其建议默认方案**全部成立并据此闭合**；§8 影响面的代码证据链经 worktree 只读抽查**逐条属实**；风险档终审维持 Standard、无升档信号。无驳回项；仅登记 3 条不阻塞的观察项（§10）。

## 2. 需求质量检查

### 2.1 FR/AC 可判定性逐项核对

| FR ⇄ AC | 判定 | 依据摘要 |
| --- | --- | --- |
| FR-1 ⇄ AC-1 | 满足（带注记） | 插件化形态可经管理面清单 API 判定；AC-1 自带「形态类」注记并明确架构阶段精化路径，Then 子句本身已可测（清单含 HTTP/1.1 内置插件呈现且结构与协议插件一致） |
| FR-2 ⇄ AC-2 | 满足 | h2c prior knowledge + 流式不断流（"无全量缓冲后才回吐的首字节阻塞表现"为可观测判定）；与 NFR-1 的禁整体缓冲互为支撑 |
| FR-3 ⇄ AC-3 | 满足 | h3 上游成功 + h2 降级路径成功，双分支均可注入测试上游判定 |
| FR-4 ⇄ AC-4 | 满足 | "出站先行为主 + 入站未交付须如实标注（不虚报）"为可判定口径，避免方向语义漂移 |
| FR-5 ⇄ AC-5 | 满足 | Agent Card / 三绑定 / SSE / MIME 透传 / 软依赖降级五点全覆盖，Given/When/Then 完整；降级态"JSON-RPC/REST 仍可用 + gRPC 得可编程错误"可注入判定 |
| FR-6 ⇄ AC-6 | 满足 | 无状态化（无会话亲和，"连续请求命中不同上游连接而语义不受影响"可测）+ 旧日期版本"透传尽力而为、不崩溃/挂死"底线可测 |
| FR-7 ⇄ AC-7 | 满足 | PID 不变 + uptime 连续 + 既有 h1 成功率无可观测退化，三重客观判据 |
| FR-8 ⇄ AC-8 | 满足 | 存量连接不中断 + 新协议代理成功，可测 |
| FR-9 ⇄ AC-9 | 满足 | drain 窗口三段语义（新请求拒、存量排空、过期卸载）+ 窗口可配置生效，逐段可测；默认值缺口由 D-1 裁决闭合 |
| FR-10 ⇄ AC-10 | 满足 | panic 注入不退进程 + 未启用协议得稳定 code 错误，可注入判定 |
| FR-11 ⇄ AC-11 | 满足 | 配置声明生效 + 零新配置项时行为等价现状，可测 |
| FR-12 ⇄ AC-12 | 满足 | 清单字段集（插件名/协议/版本/启用状态/降级标注）+ snake_case + 稳定 code，可测；具体路径留给架构终稿（D-2 一并裁决）是合理让渡 |
| FR-13 ⇄ AC-13 | 满足 | 零回归底线以 workspace 全量测试 + 001 既有 11 例 mesh 集成套件 + acceptance.sh 为客观判据 |

- FR→AC 对应完整性：13/13，无孤儿 FR、无孤儿 AC。
- BRD §5 七条业务验收期望映射（AC-2/5/6/7/8/10/13）：**七条全覆盖、映射准确**，逐条与 BRD 原文比对无遗漏、无加戏。

### 2.2 边界与异常覆盖

§5 共 11 项，覆盖：未启用协议请求错误契约（对齐既有 `no_healthy_instance` 语义）、panic 隔离、A2A 软依赖降级、drain 到期中断流语义、配置异常 fail-fast（对齐开发规范 4）、并发启停幂等收敛、MCP 旧版本流量、SSE 长流与既有 30s 总超时冲突（升级为 D-4）、上游不健康错误契约不变、h2c/TLS 混用形态、探测请求 × 新协议叠加（升级为 D-5）。**异常路径覆盖充分**，且第 8/11 项主动识别了两个易漏的交叉冲突并转待确认，评审认可。

### 2.3 范围外清单

§6 八项 = BRD §4「不做」六项逐字覆盖 + Q1/Q6 裁决派生的两项（TLS ALPN h2、velox-config 中心化下发）。头部"以 BRD §4 为准，无额外约束"表述与第 7/8 项存在轻微措辞张力（该两项源自 BRD §7 裁决而非 §4 原文），语义无歧义、不构成缺陷，记观察项 N3。

### 2.4 语义漂移对账

- 任务文本原文「…mcp**最新**2.0版本…」vs BRD §0「…mcp 2.0版本…」的"最新"微差，01 §1 已显式登记并以 BRD §2 日期版本 2026-07-28 为权威口径回引，处理正确。
- Q1–Q9 落档表与 BRD §7 原表逐条比对（见 §5），无语义漂移。

## 3. D-1~D-5 待确认项逐条裁决（GATE1 关口裁决，裁决即闭合）

| # | 待确认问题 | 建议默认方案 | 裁决 | 裁决依据 |
| --- | --- | --- | --- | --- |
| D-1 | drain 窗口默认值 | 默认 30 秒，配置可覆盖（`[plugins] drain_timeout_secs = 30`） | **采纳成立** | Q7 要求"默认给值"，30s 与既有 `proxy.request_timeout_secs` 默认 30s（config.rs:60 实证）同量级，运维心智一致；可配置覆盖满足 FR-9 |
| D-2 | 运行时启停触发通道 | 管理面启停 API 为 v1 触发通道，TOML 声明初始加载集合；TOML 热加载由架构按代价裁决、不作达标线 | **采纳成立** | 与 FR-12 管理面、Q6 本地 TOML、C2.1/C2.2 业务语义自洽；建议路径 `POST /api/v1/mesh/plugins/{name}/enable\|disable` 符合 `/api/v1/` 规范；具体端点终稿留架构是合理让渡 |
| D-3 | 崩溃后恢复策略 | failed 状态管理面可见 + 手动重新启用 + 不自动重载 | **采纳成立** | 防 crash loop 拖累宿主机，与 Q8"panic 不致进程退出"底线一致；failed 状态可观测满足 AC-10/AC-12 判定链 |
| D-4 | 流式请求超时口径 | 流式响应改用空闲超时（默认 60s 无数据断开），普通请求维持既有总超时；FR-13 零回归优先 | **采纳成立** | 不裁决则 AC-2/5/6 与既有 30s 总超时直接冲突，此默认方案是消解冲突的必要口径；"零回归优先"排序正确；具体空闲阈值终值留架构微调不影响可判定性 |
| D-5 | 探测请求命中新协议形态 | v1 探测仅对 HTTP/1.1 骨架生效，新协议路径探测头按普通头透传；扩展列后置演进 | **采纳成立** | 001 探测语义绑定 h1 转发骨架（`X-Velox-Trace-Probe` 分支实证于 proxy.rs:212）；不扩展范围、保护 001 交付语义 |

裁决后开放问题全集 = ∅（Q1–Q9 上游裁决 + D-1~D-5 本关口裁决）。

## 4. Q1–Q9 上游裁决忠实性核对

01 §7.1 表逐条与 BRD §7 原表比对：Q1（h2c 支持、TLS ALPN 随 mTLS）、Q2（两者、出站先行为主）、Q3（BRD 只约束 C2 语义、形态归 ADR、运行时启停为最低达标线）、Q4（仅声明 2026-07-28、旧版透传尽力而为）、Q5（软依赖、如实标注降级）、Q6（v1 本地 TOML、中心化下发后置需 ADR）、Q7（停收新请求 + 可配置窗口排空、默认给值）、Q8（panic 不退进程 + 错误可编程为底线）、Q9（取代 v0.4+ gRPC 代理条目、同步修订 subsystems.md）——**九条全部忠实转录，无淡化、无加码**。

## 5. 影响面代码证据链核验（worktree @f0295a5 只读抽查）

| 01 §1/§8 主张 | 抽查证据 | 结果 |
| --- | --- | --- |
| reqwest 仅启用 `json` + `rustls-tls`，未启用 http2 | 根 `Cargo.toml:34`：`default-features = false, features = ["json", "rustls-tls"]` | 属实 |
| 响应体整体缓冲（`forward()` `bytes()`） | `velox-mesh/src/proxy.rs:184` `.bytes()` | 属实（NFR-1 改造点成立） |
| 数据面 `/proxy/{service}[/...]` + `/healthz` @8100 | `api.rs:16-18`；`config.rs:29` 默认 `0.0.0.0:8100` | 属实 |
| 管理面仅 `routes`/`status`/`healthz` @8101 仅绑本机 | `api.rs:25-27`；`config.rs:30` 默认 `127.0.0.1:8101` | 属实 |
| 配置节 server/registry/proxy/log，无协议节 | `config.rs:8/21/36/51` + `log: LogConfig`（velox-common） | 属实 |
| workspace 无 h2/h3/QUIC/gRPC/A2A/MCP 直接声明；quinn 仅传递依赖 | 根 Cargo.toml 无匹配；Cargo.lock 有 quinn（传递） | 属实 |
| `ProxyError::NoInstance` → 404 + `no_healthy_instance` | `proxy.rs:20/28/152` | 属实（§5.9 错误契约不变主张成立） |
| 探测分支（001 产物）在 proxy.rs | `proxy.rs:212` `X-Velox-Trace-Probe` | 属实（FR-13/AC-13 保护对象存在） |
| `MeshState` 扩展点、模块导出 | `lib.rs:20` `pub struct MeshState` + api/config/discovery/probe/proxy 模块 | 属实 |
| main.rs 仅装配 | 138 行，装配形态 | 属实 |
| 既有集成测试 `proxy_compat.rs`、`probe.rs`、`common/` | `velox-mesh/tests/` 实测三者齐备 | 属实 |
| discovery 快照语义（§5.9 沿用） | `discovery.rs` `RwLock<Arc<Snapshot>>` + `snapshot()` 只读句柄 | 属实 |
| `architecture.md:65`「v0.x 全部 HTTP + JSON」 | 该行实证一致 | 属实 |
| 章程 §I/II「v0.x 全部 HTTP + JSON」 | `memory/constitution.md:13` + §II 标题 | 属实 |
| `subsystems.md:70` 演进路线 v0.4+ gRPC 代理 | 内容属实；实际行号为 71（70 为空行），±1 行号微偏 | 属实（记观察项 N1） |
| 「ADR 现有至 0004，新增为 0005-*」 | 基线 f0295a5 属实（worktree 检出仅 0001–0004）；但主检出存在**另一在途 feature 的未跟踪** `adr/0005-mesh-service-protection-observability.md`（git status `??`，状态"已接受"，2026-12-05） | 基线属实（记观察项 N2：F-AA 落盘时按主检出实际目录顺延取号） |

**结论：§8 影响面代码证据链全部属实，无虚构文件、无失实行为描述。**

## 6. 风险档终审（GATE1 关口职责）

**终审结论：维持 Standard，不升 Strict，不降 Lite。**

- 无 Strict 信号（逐项核）：无数据迁移（插件态为运行时，registry/config 控制面不动，范围外 5）；无新增鉴权/加密（mTLS 归 v0.3，TLS ALPN h2 随 mTLS 另行交付）；无跨系统耦合（Q6 已将 velox-config 下发裁为后置演进）；无不可逆操作；无事务一致性边界；公共 API 为**纯增量**（数据面既有契约由 FR-13/AC-13 零回归保护，管理面为新增端点）。
- Standard 信号成立（多项，已实证）：新增重型 workspace 依赖（现工作区确无 h2/h3/gRPC 等直接声明）；mesh 数据面核心跨模块传导（proxy/api/config/lib/main 全触及）；公共配置面扩展（新 TOML 节）；架构级决策（插件化 + 章程口径修订须 ADR 先行）。
- Lite 信号不成立：触及文件远超 ≤5 文件/≤200 行/单模块。
- 路径变体：BRD × Standard → **完整路径**，与编排者给定一致。

## 7. ease 关口契约执行记录（brd-flow-1-to-flow-2.md，Standard 档必做）

| Gate | 执行结果 |
| --- | --- |
| F1-ENV-01 | **PASS**：`memory/constitution.md` v1.0.0 存在且含 MUST/项目化条目（§I/II 实证）；docs/specs 编号布局合规（002- 前缀） |
| F1-DOM-01 | 见 §8 契约缺口（管线无领域建模工件形态；领域身份由 DOMAIN_ID=002-protocol-plugin + context.json 承载） |
| F1-REQ-01 | **PASS**：每条 FR 有 Actor/Goal（"作为…在…期望"）；主成功路径 = AC 的 Given/When/Then；异常/边界 = §5 十一项；规则可验证、成功标准可量化（AC-1 形态类注记见 §2.1） |
| F1-TRC-01 | **PASS**：`.eases/002-pluggable-protocols/context.json` 有效（schema_version="1.0"，git 块与 worktree 准入一致，编排者 validate_flow_context.py passed）；01 章节索引完整；specify→plan→tasks 对应本管线 01→03 工件（03 v0 草案在场，不流入 GATE1） |
| F1-BASE-01 | 见 §8 契约缺口（基线语义由 FR-13 零回归 + BRD §2 NEW 矩阵承载） |
| F1-DELTA-01 | 不启用（REQUIREMENT_MODE 非 incremental-domain，契约自身规定增量专属） |
| F1-SEM-01 | **PASS**：开放问题全集经裁决闭合为 ∅（Q1–Q9 上游裁决落档 §7.1 + D-1~D-5 本关口裁决成立）；无未确认的阻断性歧义 |

## 8. ease 契约缺口（登记，不作为驳回依据）

按任务约定，管线布局无对应工件形态的契约项逐条登记如下（Strict 档才强制补齐建议；本 feature 为 Standard，仅登记）：

1. 领域建模全集（F1-DOM-01：核心/支撑/通用域、限界上下文、上下文映射、聚合根/实体/值对象、统一语言文档）——管线未布局 `docs/domains/` 与领域建模工序，以 DOMAIN_ID + context.json 承载领域身份登记。
2. 领域基线工件（F1-BASE-01：活动 UC/BR 来源、ID、状态、DDR 与 NEW/MOD 基线集合）——管线以 BRD §2 协议矩阵（NEW）+ FR-13 零回归底线（基线保护）承载同等语义。
3. `gate-submission.md`（READY_FOR_ADMISSION）与 Flow 2 `admission-flow-1.md` 逐 Gate 记录——管线以本评审报告 + `admission-GATE1.json` 证据文件承载同等职能。
4. 内置文档追溯验收（documents/artifacts 全集反向恢复、稳定 ID、图谱快照）——管线暂无追溯矩阵工件；FR/AC ⇄ BRD §5 期望映射已在 §2.1 以表格形式完成等价追溯，建议后续 feature 引入轻量追溯矩阵。

## 9. 驳回项

无。

## 10. 观察项（不驳回，供下游携带）

| 编号 | 描述 | 证据 | 处置建议 |
| --- | --- | --- | --- |
| N1 | 01 §1 引用 `subsystems.md:70`，"v0.4+ gRPC 代理"实际在第 71 行（70 为空行），±1 行号微偏，内容属实 | sed 实测 68–72 行 | Q9 本就要求 F-AA 修订 subsystems.md，届时顺手以实际行号/锚点更新引用即可 |
| N2 | 主检出 `docs/adr/` 存在另一在途 feature 的**未跟踪** `0005-mesh-service-protection-observability.md`（已接受，2026-12-05）；01 §8"现有至 0004、新增 0005-*"在冻结基线 f0295a5 上属实，但 F-AA 实际落盘时若沿用 0005 将与并行工件撞号 | `git status --porcelain` 显示 `??`；worktree 检出仅 0001–0004 | F-AA 落盘 ADR 时按主检出 `docs/adr/` 实际目录顺延取号（0005 被占则用 0006）；该并行 feature 同样触及 velox-mesh proxy/api/config——合并顺序协调属编排者职责，超出本关口权限，仅提示 |
| N3 | 01 §6 头部"以 BRD §4 为准，无额外约束"与第 7/8 项（源自 Q1/Q6 裁决而非 §4 原文）存在轻微措辞张力，语义无歧义 | §6 原文 | 不需返工；F-AA 起草时注意区分"BRD §4 不做"与"裁决派生不做"两类来源即可 |

## 11. 下游工序携带注意事项

1. D-1~D-5 裁决结果（§3）为需求冻结的一部分，F-AA 必须在 02-architecture 中落实：drain 默认 30s 可配置、管理面启停 API 为 v1 触发通道、failed 不自动重载、流式空闲超时口径（FR-13 优先）、探测仅 h1 骨架。
2. AC-1 的"呈现形态"精化与 FR-12 的 `GET /api/v1/mesh/plugins` 端点终稿由 F-AA 给出，TA-D 转写用例时对齐。
3. N2 的 ADR 取号与并行 feature（mesh-service-protection-observability）的合并顺序由编排者在合并排队时统一裁决。
