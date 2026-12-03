# GATE1 需求评审记录：001-trace-stainings（服务调用链路探测染色）

> 关口：GATE1（需求评审，dev-pipeline F-GATE1）| TRACK=brd | 风险档=Standard（终审确认）| DOMAIN_ID=001-call-chain-tracing | 路径变体=完整（BRD × Standard）
> 被审工件：`docs/specs/001-trace-stainings/01-requirements.md`（SA 产出）；旁证：`docs/specs/001-trace-stainings/03-test-cases.md`（TA v0 草案）、`.eases/F1-001-trace-stainings/context.json`
> 评审基准：BRD 原件 `docs/brd/003-trace-stainings.md`（只读）："实现服务调用链路调试，不进行真实业务服务调用，只是探测调用服务走过的链路打印日志，加入特殊关键字在日志上。"（范围约束：无）
> 证据方式：文档逐条核对 + 构建根（仓库根）只读代码抽查；评审关口不改任何被审工件。
> 上游裁决输入：Q1-Q9 已按各自建议默认方案采纳推进（状态文件已登记）；Q9 编号映射（F1 001-trace-stainings ← BRD 003-trace-stainings）按既登记约定执行。本次评审不因上述事项驳回。

## 1. 评审结论

**PASS（通过，第 1 轮评审，review_rounds_used=1）。**

理由：需求文档结构完整、语义与 BRD 原件无漂移；7 条 FR 可实现、8 条 AC 全部可判定真伪且附可操作验证方法；10 条边界场景覆盖充分；Q1-Q9 均附默认方案且无与章程/项目规范实质冲突者；影响面经代码抽查逐点证实准确（registry/config 控制面零改动声明成立）；风险档 Standard 的信号证据经复核成立。无驳回项。

## 2. 本关口评审清单逐项结果

### 2.1 FR/AC 可判定真伪（清单项 1）——满足

8 条 AC 均为 Given/When/Then 形态，验证方法可操作：

| AC | 判定性 | 验证方法与证据基础 |
|----|--------|--------------------|
| AC-1 链路模拟与零上游调用 | 可判定 | 假上游计数增量=0 + 响应 JSON 报告字段断言；抽查证实场景真实：demo-provider 存在 `GET /api/v1/greeting/{name}`（velox-demo/provider/src/api.rs），探测 URL `/proxy/demo-provider/api/v1/greeting/velox` 可解析 |
| AC-2 染色日志可还原链路 | 可判定 | info 级运行后读 mesh 日志文件断言 ≥4 条含 `[vx-probe]` 行、probe_id 一致、时间序还原；日志落盘由 velox-common log 组件接管（已证实 mesh 经 `velox_common::init` 初始化） |
| AC-3 可见性双通道 | 可判定 | warn 级下响应报告完整性断言 + 文档检查项（README/subsystems.md 操作说明），检查动作明确 |
| AC-4 非探测请求零变化 | 可判定 | 不带头/头值 `0`/任意非触发值三态对照，上游收到真实转发 + 日志无染色关键字；可自动化 |
| AC-5 LB 游标不受扰动 | 可判定 | 轮询序列基线对比（10 次探测穿插）；游标机制已证实：`Discovery::pick()` 经 `AtomicUsize::fetch_add` 推进（velox-mesh/src/discovery.rs），peek 只读预览不推进游标可实施 |
| AC-6 异常链路探测 | 可判定 | 不存在服务 / 无健康实例两态，均 200 + `result` 字段 + 终止步骤断言；快照数据结构（`Snapshot.services: BTreeMap`）足以区分两态 |
| AC-7 降级场景可用 | 可判定 | registry 停机后探测 + `snapshot_age_secs` 非空断言；快照年龄能力已存在（`Snapshot::age_secs()`），降级语义已存在（refresh 失败沿用旧快照） |
| AC-8 性能与兼容回归 | 可判定 | `cargo test --workspace` 全绿 + 计时断言（P99 ≤ 5 ms、退化 ≤ 10%），NFR-1 给出测量方法（集成测试内本地计时 + 基准抽样） |

量化口径完备：NFR-1 的 P99 ≤ 5 ms / 退化 ≤ 10% 均附验证方法（清单项 1 的"成功标准可量化"成立）。

### 2.2 边界与异常场景覆盖（清单项 2）——满足

E-1～E-10 覆盖：服务不存在（E-1）、无健康实例（E-2）、registry 不可达降级（E-3）、快照从未拉取（E-4）、探测头非法/缺失（E-5）、任意 HTTP method（E-6，已证实入口路由为 `any(proxy::proxy_root/proxy_rest)` 全 method 注册）、高并发混跑（E-7）、hop-by-hop/超长 URL/特殊字符 query（E-8，`is_hop_by_hop` 既有口径可复用）、探测期间快照替换（E-9，`Arc<Snapshot>` 原子读取语义已证实）、日志轮转上界（E-10）。正常路径、异常路径、并发路径、降级路径、数据一致性路径齐备，覆盖充分。

### 2.3 范围外清单明确（清单项 3）——满足

§6 列出 7 条范围外（分布式追踪/多跳传播/历史持久化/流量染色分流/gRPC/控制面操作链路/探测鉴权/demo 业务代码改造），与 BRD 原文"不进行真实业务服务调用，只是探测"的意图一致；"染色=日志标记而非流量调度语义"的消歧明确，防止与 canary 灰度混淆。

### 2.4 待确认问题均附建议默认方案（清单项 4）——满足

Q1～Q9 每条附建议默认方案与备选，上游已按默认采纳（状态文件登记）。逐一核对默认方案与章程/规范无实质冲突：

- Q1 固定关键字常量：不违任何规范，grep 稳定性优先合理；
- Q2 数据面头触发 + v1 不加鉴权：敏感度论证成立（与既有管理面 `GET /api/v1/mesh/routes` 同级，后者已存在且无鉴权——已抽查证实）；
- Q3 INFO + 调级说明 + 响应兜底：符合章程 V（统一 tracing、默认 warn 语义不被破坏）与"禁止自行实现文件日志"约束；
- Q4 200 + `result` 字段：探测动作成功语义，非错误路径，不与错误响应 `{"code","message"}` 规范冲突；JSON snake_case 合规；
- Q5 不推进游标：与 FR-6/AC-5 自洽，且已给 AA 若推翻需回报 GATE2 修订 AC-5 的回路；
- Q6 不新增配置：YAGNI，且注明若加需给默认值（规范 5 合规）；
- Q7 不沉淀 velox-common：与 Common-First 精神不冲突（log 组件先例即"共享使用方出现才提取"），且强制 AA 在 02-architecture 显式裁决留复评注记；
- Q8 URL 原样呈现 + 敏感头只记名：内网定位下可接受，脱敏边界已声明；
- Q9 编号映射：上游已裁决按登记约定执行，本次不复议（亦非驳回事由）。

### 2.5 影响面准确（清单项 5）——满足（构建根只读抽查逐点证实）

| 01 文档声明 | 抽查证据 | 结论 |
|-------------|----------|------|
| 核心改 `velox-mesh/src/proxy.rs` `forward()` 探测分支 | `forward()` 存在（state→discovery→pick→URL 构造→转发），探测分支可在此截断 | 准确 |
| `discovery.rs` 新增只读 peek + 暴露快照年龄/实例数 | `pick()` 用 `AtomicUsize` 游标（peek 需绕开推进，确属新增能力）；`Snapshot::age_secs()` 已存在；`Arc<Snapshot>` 读取语义支持原子视图 | 准确 |
| uuid 零新依赖 | uuid 已在根 `Cargo.toml` `[workspace.dependencies]`（v4+serde），且 velox-mesh/Cargo.toml 已引用 `uuid.workspace = true`——比文档声明（registry 在用）更强，零新依赖成立 | 准确 |
| 日志走 velox-common log 统一接管 | mesh main.rs 经 `velox_common::init` 初始化；velox-common 存在 log 组件 | 准确 |
| 管理面敏感度参照 `:8101 routes/status` | `GET /api/v1/mesh/routes`、`/api/v1/mesh/status` 存在 | 准确 |
| 验收环境传导 `velox-demo/scripts/acceptance.sh` | 脚本存在，curl/jq 驱动，可挂探测 e2e 场景 | 准确 |
| registry/config 控制面零改动 | 探测仅消费 mesh 本地快照（discovery 快照为本地缓存，热路径不依赖中心组件——代码注释与结构证实）；文档声明与架构事实一致 | 准确 |

"明确不受影响"清单与代码事实一致。影响面判定准确。

### 2.6 风险档结论与信号证据（清单项 6）——满足，维持 Standard

- **Standard 信号成立**：改动触 mesh 数据面热路径共享模块（proxy.rs 为全部 `/proxy/*` 流量唯一转发路径；discovery.rs 为全实例选择入口），跨子系统传导至 velox-demo 验收脚本与 velox-mono 文档——信号真实存在，非夸大；
- **Strict 信号排除有据**：无存储 schema 变更（registry SQLite/config 数据/快照均不触碰）、无不可逆操作（只读模拟）、无公共 API 契约破坏（opt-in 新增，AC-4 守护既有契约零变化）、安全面新增 ≤ 既有管理面；
- **不低于 Lite 有据**：预计改动 >5 文件（proxy/discovery/测试/acceptance.sh/subsystems.md/README）且跨模块，超 Lite 上限；
- **只升不降纪律遵守**：SA 复核修正（初判"触 config/registry 多模块"→"控制面零代码改动"）不改变档位，修正本身经抽查证实；
- **终审结论：Standard 维持，GATE1 确认。**

## 3. ease 关口契约检查（brd-flow-1-to-flow-2.md，Standard 档必做）

| Gate ID | 契约要求 | 本次执行结果 |
|---------|----------|--------------|
| F1-ENV-01 | 宪章存在并包含 MUST/SHOULD；领域目录结构合规 | 满足：`memory/constitution.md` v1.0.0 存在，含 NON-NEGOTIABLE（MUST 性质）条款与 Clarifications；目录结构按章程声明布局。docs/domains/ 目录尚未建立 → 一并记入契约缺口（见 §5） |
| F1-DOM-01 | 领域建模全集（核心/支撑/通用域、限界上下文、聚合根等） | 契约缺口：dev-pipeline 布局无领域建模工件形态（DOMAIN_ID=001-call-chain-tracing 由编排者按身份契约预分配，为标识字段非建模文档）；不作为驳回依据 |
| F1-REQ-01 | 每用例有 Actor/Goal/主成功路径/异常边界；规则可验证；成功标准可量化 | 满足：FR-1～FR-7 均为"作为/在/期望"Actor-Goal 结构；FR-2 主成功路径四步明确；异常路径 FR-7 + E-1～E-10；AC-1～AC-8 全部可判定（见 §2.1），NFR-1 量化附验证方法 |
| F1-TRC-01 | context.json 有效；分析报告索引完整；specify→plan→tasks 完整非空 | 部分满足：context.json 已核验有效（schema_version="1.0" 字符串、change_id/domain_id/track/requirement_source/git 块完整且与 worktree 准入一致）；"分析报告索引/specify→plan→tasks"为 ease-spec 生命周期工件，dev-pipeline 无对应形态（五件套体系取代）→ 记入契约缺口 |
| F1-BASE-01 | 领域基线有效；活动 UC/BR 来源/ID/状态完整 | 契约缺口：无领域基线工件形态；worktree 准入基线（develop @ c7a953c）由状态文件承载；不作为驳回依据 |
| F1-DELTA-01 | 增量专属 Gate | 按契约自身条件不启用：本次 REQUIREMENT_MODE=完整（BRD × Standard），非 incremental-domain |
| F1-SEM-01 | 阻断性歧义、假设、语义冲突已获确认（开放问题非空即失败） | 满足：开放问题全集 Q1～Q9 均已获上游确认（按建议默认方案采纳，状态文件登记裁决 ①②），无未决阻断性歧义；Q9 映射约定已登记闭环 |

## 4. 发现的问题与观察（非驳回项）

本轮无 REWORK 级问题。以下为留给下游工序的观察项（均已由 01 文档或既有机制覆盖，仅作提示）：

- **N-1（建议，给 TA-D/GATE2）**：AC-5 的"轮询实例序列基线"隐含需要目标服务 ≥2 个健康实例才有判定意义；TA v0 草案 TC-10 已按"2 个健康实例"设计，v1 定稿时两侧对齐写明实例数前提即可。
- **N-2（提示，给 AA/GATE2）**：现有 `Discovery::pick()` 将"服务不存在"与"实例列表为空"合并返回 `None`；AC-6 要求的 `no_such_service`/`no_healthy_instance` 区分需 peek 只读接口直接检视快照 `services` Map。01 §8 的 discovery.rs 改造项已隐含该能力，架构工序落实时显式设计即可。
- **N-3（提示，给 DA/文档工序）**：Q8 已裁决 URL query 原样呈现；query 中可能携带敏感参数（如 token 类），建议 README 使用说明随 NFR-4 敏感头说明一并提示内网调试定位与脱敏边界，无需改需求。
- **N-4（治理备注，非本次范围）**：章程 Numbering Rules 示例措辞（"如 003-trace-stainings"）与状态文件已登记映射约定（F1 001-trace-stainings ← BRD 003-trace-stainings）存在表述差异；Q9 上游已裁决按登记约定执行，建议后续章程 MINOR 修订时顺带对齐示例措辞。不属本次评审驳回事项。

## 5. ease 契约缺口（不作为驳回依据）

流水线布局没有对应工件形态的契约项，逐条登记如下（Standard 档应附补齐方向）：

1. **F1-DOM-01 领域建模全集**：dev-pipeline 无 DDD 建模工件（docs/domains/ 目录未建立，领域身份仅以 DOMAIN_ID 字段存在）。补齐方向：若项目后续引入领域建模，按章程目录结构建 `docs/domains/001-call-chain-tracing/`；当前阶段以 01 文档 §1 背景与 §6 范围外承载领域边界语义。
2. **F1-TRC-01 生命周期工件**（分析报告索引、specify→plan→tasks）：dev-pipeline 以五件套（01-05）+ 状态文件 + admission 证据 JSON 承载同等追溯语义（context.json ✓ / 01 ✓ / 03 草案 ✓ / 状态文件工序链 ✓）。
3. **F1-BASE-01 领域基线**：以 worktree 准入（基线 develop @ c7a953c，状态文件波次 0 登记）+ context.json git 块承载。
4. **gate-submission.md / admission-flow-1.md**：dev-pipeline 以 `01-requirements-review.md`（本报告）+ `.eases/F1-001-trace-stainings/checklists/admission-GATE1.json` 承载 READY_FOR_ADMISSION 等价语义。

## 6. 结论与后续

- **结论：PASS**。01-requirements.md 冻结推进至 F-AA（架构设计）∥ F-TA-D（用例 v1 定稿，以本轮 AC 为冻结基线补齐覆盖矩阵）。
- 证据文件：`.eases/F1-001-trace-stainings/checklists/admission-GATE1.json`（含被审工件工作树快照，评审报告定稿后生成）。
- 返工预算：GATE1 已用 0/2；CLI：pi 1/2（无故障）。
