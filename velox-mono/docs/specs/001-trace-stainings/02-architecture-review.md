# GATE2 架构评审记录：001-trace-stainings（服务调用链路探测染色）

> 关口：GATE2（架构评审 + 用例定稿联合评审，dev-pipeline F-GATE2 join）| TRACK=brd | 风险档=Standard（GATE1 终审确认）| DOMAIN_ID=001-call-chain-tracing | 路径变体=完整（BRD × Standard）
> 被审工件：`docs/specs/001-trace-stainings/02-architecture.md`（F-AA 定稿）+ `docs/specs/001-trace-stainings/03-test-cases.md`（F-TA-D v1 定稿，RQ=0）
> 旁证：`01-requirements.md`（冻结）、`01-requirements-review.md`（GATE1 PASS，观察项 N-1~N-4）、`.eases/F1-001-trace-stainings/context.json`、`docs/specs/_pipeline-state.md`（worktree 准入）
> 证据方式：文档逐条核对 + 构建根（仓库根）只读代码抽查；评审关口不改任何被审工件。
> 预算：GATE2 返工 0/2，本轮第 1 次评审（review_rounds_used=1）；GATE1 返工 0/2（未动）。

## 1. 评审结论

**REWORK（驳回返工，第 1 轮）。**

理由：架构设计本身成熟——FR-1~FR-7 覆盖完整、模块/签名/schema/取舍均已决议，与代码库现状逐点匹配，DA 无需再做架构决策；AC×TC 覆盖矩阵无缺口、E-1~E-10 全覆盖。但可测性交叉检查发现 **F-1（REWORK 级）**：03 v1 的染色关键字检索写法未按 02 §4.6/R1 统一 `grep -F`（固定串），正则字符组 `"[vx-probe]"` 会把任意含 v/x/p/r/o/b/e 字母的普通日志行误判为染色行——TC-02①「≥4 条」断言空真（假阳性），TC-04「日志无染色行」在 info 级前置下恒假（假阴性，P0 用例按字面不可执行）。GATE2 是用例冻结点，带此缺陷冻结不可放行。另有 **F-2（编辑性，随轮一并修订）**：02 §4.4 事件序号错位与 §4.5 签名笔误。两项修订均不涉及设计决策与需求变更（01 不动），返工范围小且归属明确。

## 2. 本关口评审清单逐项结果

### 2.1 逐 FR 设计覆盖与可实施性（清单项 1）——满足（F-2 编辑项除外）

| FR | 02 落点 | 可实施性核验 |
|----|---------|--------------|
| FR-1 头触发 | §4.2 `is_probe_request()` + `forward()` 首部分支 | 可实施：`forward()` 为两入口（`proxy_root`/`proxy_rest`）唯一汇流点，单点检测覆盖任意 method 与两种路径形态（E-6）；触发值精确比较 `"1"` |
| FR-2 四步模拟+截断 | 新模块 `probe.rs::run_probe()`；截断为结构性保证（探测分支在 `pick()`/reqwest 发送前短路返回） | 可实施：四步全部为内存只读操作；上游零请求为代码结构保证而非约定 |
| FR-3 JSON 报告 | §4.3 schema 定稿（`ProbeReport`/`ProbeResult`/`ProbeStep` tagged enum/`SelectedInstance`），含三类示例 JSON | 可实施：serde snake_case 合规；01 授权 02 定稿 schema，顶层 `snapshot_age_secs` 提升有据（AC-7 断言不依赖 steps 下标），属定稿权限内细化，非语义漂移 |
| FR-4 染色日志 | §4.6 单点发射（事件与报告同源构造）+ 编译期常量 `PROBE_LOG_KEYWORD` | 可实施：`[vx-probe]` 在行文本（NFR-3）；成功 5 事件/异常 3 事件，AC-2「≥4」不受影响 |
| FR-5 双通道 | 响应报告兜底 + §4.7 README 文案要点（含 grep -F 手册） | 可实施：调级路径 `RUST_LOG=info`/`VELOX_MESH__LOG__LEVEL=info` 与 velox-common 等级链一致（已核实 mesh 经 `velox_common::init`） |
| FR-6 零副作用 | §4.5 `peek()` 读游标预览（`load()` 替代 `fetch_add`）、零共享状态写、零控制面调用 | 可实施：仅 `snapshot()` Arc 克隆 + `next.load()`；无新锁/无后台任务/无新关停通道（§3.3 生命周期声明与现有 `watch` 机制一致） |
| FR-7 异常/降级 | `PeekOutcome{found, healthy_instances}` 两态区分（消化 GATE1 N-2）+ 顶层 `snapshot_age_secs` | 可实施：快照数据结构（`BTreeMap` + `age_secs()`）足以支撑两态与年龄上报；E-4 空快照走 `Snapshot::default()` 语义如实报告 |

**DA 无需再做架构决策**：模块划分（§4.1 十文件改动面）、函数签名（§4.2/§4.4/§4.5）、报告 schema（§4.3）、常量（§4.2）、错误语义（§4.8 不进 `ProxyError`）、测试缝（`install_snapshot`）、测试分层（§6.1）均已决议。唯一保留的实现自由度（夹具粒度，见 §5 观察项 O-1）不构成决策缺口。

### 2.2 与代码库现状匹配（清单项 2）——满足（构建根只读抽查逐点证实）

| 02/03 声明 | 抽查证据 | 结论 |
|------------|----------|------|
| `MeshState { discovery, http, started_at }` | velox-mesh/src/main.rs:21-26 三字段精确一致 | ✓ |
| `forward()` 内联 URL 构造可提取共享 helper | proxy.rs 现状即内联 `format!("{}{}", base_url, path)` + query 拼接 | ✓ |
| `pick()` 游标 `fetch_add`、`discovery.rs:171` | discovery.rs:171 逐字命中 `let idx = self.next.fetch_add(1, Ordering::Relaxed) % endpoints.len();` | ✓（03 引用精确） |
| `Snapshot::age_secs()`/`Arc<Snapshot>` 原子视图/降级语义现成 | discovery.rs 结构与 `run_poller` 降级注释一致 | ✓ |
| mesh 无 `tests/` 目录（首个集成套件） | `ls velox-mesh/` 仅 src/，无 tests/ | ✓ |
| 集成测试范本可复用 | velox-registry/tests/common/ 存在（TestApp+oneshot 模式）；velox-config/tests/api.rs 存在 | ✓ |
| dev-dep 仅引用既有 workspace 条目 | 根 Cargo.toml:37 `tower = { version = "0.5", features = ["util"] }`；:28 `tracing-subscriber`（env-filter+registry，fmt 为默认 feature）——`tower.workspace = true` 引用合法，不新增 workspace 声明，符合规范 1 | ✓ |
| mock registry 两步拉取语义（services → instances?healthy=true） | discovery.rs `refresh()` 逐字一致；03 §2.3 引用精确 | ✓ |
| `poll_secs`/`registry.endpoint`/日志目录可配置（TC-07a/TC-10 前提） | mesh config.rs：`RegistryConfig{endpoint, poll_secs}`（env 覆盖齐全）+ log 目录/等级配置 | ✓ |
| acceptance.sh §4.6 已扩容 2 实例（N-1 e2e 前提） | acceptance.sh:259-286「扩容第二 provider 实例（:9001）验证轮询 LB」，6 次调用断言 2 实例 | ✓ |
| `VELOX_<CRATE>__LOG__DIR` 指向验收临时目录 | acceptance.sh:170 逐字命中 | ✓ |
| demo-provider 无逐请求计数端点（e2e 断言分工依据） | provider 请求路径仅 debug! 级日志，无计数端点；`instance_id` 观察口存在（§4.6 复用） | ✓ |

### 2.3 备选方案取舍（清单项 3）——满足

A-1~A-8 每项均 ≥2 备选 + 理由 + 代价声明，逐项核验成立：**A-2（关键取舍）**「load() 预览 vs fetch_add 回退 vs 独立游标」论证诚实——②③要么引入调度竞态要么新增共享可变状态，均违背 FR-6；①的 advisory 漂移代价以 `preview: true` 字段显性化 + README 声明（R2），语义诚实优先的取舍成立。A-3（URL 构造单一事实源）直击本 feature 要消除的"报告与实际不一致"问题类。A-5（probe_complete 收束事件）与 TC-02「链路收束段」判定兼容且不破坏 AC-2「≥4」。A-6（非触发值头保持透传）与 AC-4/NFR-2「行为零变化」自洽。A-7（不沉淀 common）附复评触发条件，满足章程 Common-First 的项目化先例语义。A-8（测试缝 vs mock registry）风险控制（`#[doc(hidden)]`+命名约定+review 检查点）成立；03 L2 选择 mock registry 夹具与 02 建议属自由度差异，无冲突（见 O-1）。

### 2.4 可测性交叉检查（清单项 4）——**存在 REWORK 项 F-1**

**schema × 判定字段对账**（上游关注点①口径：锚点存在且不冲突）：

| 用例判定 | 02 schema 产出物 | 对账 |
|----------|------------------|------|
| TC-01 `probe_id`/`result=ok`/四步覆盖/目标 URL=选中实例 | `probe_id`、`result`、`steps`（tag 序 route_match→service_discovery→load_balance→target_url）、`steps[3].url` 与 `steps[2].selected` 同源构造 | ✓ |
| TC-05 选中实例 ∈ {A,B} | `steps[2].selected.address/port` | ✓ |
| TC-06 两态 + 终止于发现步（steps 2 条） | §4.3 异常示例 JSON 与 TC-06 期望逐字段一致（found/healthy_instances 区分两态） | ✓ |
| TC-07 `snapshot_age_secs` 非空/null（E-4） | 顶层字段（`Option<u64>`，None→null） | ✓ |
| TC-09 method/path 记录、hop-by-hop 过滤、敏感头值零出现 | `request.method/path`、`forwarded_header_names`（与转发同口径过滤；全部头只记名） | ✓ |
| TC-10 报告内部自洽（E-9） | peek 返回单份 `Arc<Snapshot>` 原子视图，四步共用 | ✓ |
| AC-2 ≥4 条染色行 | 成功 5 事件（5≥4） | ✓ |

**检索机制对账——不通过（F-1，详见 §5）**：02 §4.6 明确「`[vx-probe]` 含正则元字符，验收/文档统一 `grep -F`」并在 R1 将「TA 用例明确写法」列为缓解措施；03 v1 的 §2.4 判定点汇总、TC-02②、TC-03③、TC-04④、TC-12③ 共 5 处仍写 `grep "[vx-probe]"`（正则），R1 指派未落实。正则字符组匹配单字符 v/x/-/p/r/o/b/e，任意含这些字母的普通日志行均命中：TC-02①「≥4 条」在 info 级日志下空真（假阳性）；TC-04 前置刻意要求 info 级（「使无染色行判定不被级别掩盖」），而 info 级下普通日志行几乎必然含上述字母 → 「日志无 [vx-probe] 行」恒假（假阴性），P0 用例按字面不可执行；TC-03③ 同类。schema 字段路径无此问题（01 冻结最低字段集锚定策略成立，TA-E 执行前微调条款不受影响）。

**覆盖完整性对账**：AC-1~8 × TC 矩阵无缺口、每 TC 回指 ≥1 AC 无孤儿（03 §4）；E-1~E-10 全覆盖（03 §5）；v0→v1 追溯与作废留痕完整（03 §5.2，含 TC-06 作废依据 OP-7）；分层 ≥2 技术（L1 单元/L2 集成/L3 e2e/检查项）满足 F2-TST-01。

## 3. 上游转述关注点逐条结论

| # | 关注点 | 结论 | 证据 |
|---|--------|------|------|
| ① | FR-3 报告 schema 与用例判定字段一致性 | **满足**（机制级例外见 F-1） | 03 锚定 01 冻结最低字段集（probe_id/result/steps/request），02 schema 全部包含且语义一致；无字段冲突；TA-E 执行前按实际 schema 微调的口径保留有效 |
| ② | TC-06 两态区分依赖 peek（N-2），架构与用例口径一致 | **通过** | 02 §4.5 `PeekOutcome{found, healthy_instances}` 落实 N-2；TC-06 场景 a/b（服务列表不含目标名 / 实例列表空）与两态语义一一对应；v0 TC-06（上游不可达）已作废留痕（03 §5.2，OP-7「不做连通性检查」），两态语义由 v1 TC-06（E-1/E-2）+ TC-07（E-3/E-4）承接，两件工件口径一致 |
| ③ | N-1 e2e 2 实例前提双向落位 | **通过** | 03 TC-05 前置显式「实例数=2（实例 A/B）」；02 §6.5 e2e 轮询序列断言依赖 acceptance.sh §4.6 既有双实例扩容（代码 259-286 行证实，6 次调用断言 2 实例），时序天然满足；AC-5↔TC-05 判定方式一致 |
| ④ | mesh 首个集成套件落位合规性 | **通过** | development.md 测试组织条款（集成测试放 tests/、axum Router 直起不占真实端口、单元测试同文件）与 02 §6.2 落位逐条吻合；`[dev-dependencies] tower.workspace = true` 仅引用既有 workspace 条目（tower 0.5 util 在根 Cargo.toml:37 证实），不违反「依赖只允许声明在 workspace.dependencies」；velox_common init 单次初始化约束已被 03 §2.3 识别并给出兼容口径（一次性 init 串行复用或捕获层替代） |

**N-4 处置核对**：02 §9 将 N-4（章程 Numbering Rules 示例措辞 vs 状态文件登记映射约定）定性为「上游治理事项，不在本设计范围」——**处置合理，非架构遗漏**：N-4 是治理文档表述差异（GATE1 已裁定不属驳回事项、建议后续章程 MINOR 修订对齐），不产生任何架构决策或实现约束；若 02 强行纳入反而越权。不构成返工事由。

## 4. ease 关口契约检查（brd-flow-2-to-flow-3.md，Standard 档必做）

| Gate ID | 契约要求 | 本次执行结果 |
|---------|----------|--------------|
| F2-ART-01 | 章节/owner/风险/迁移/回滚/handoff 完整 | 满足：九节齐全无占位符；风险 R1~R7 均附等级与缓解；迁移=无存储无行为迁移（§5，Strict 信号排除有据）；handoff 明确（README=DA 交付、测试落位=DA/TA、docs 收口=上游）；回滚语义以「纯新增 opt-in + 默认路径零变化（AC-4 守护）+ 无状态迁移」隐含覆盖（还原提交即回滚），未显式成节——记观察 O-3，不驳回 |
| F2-ADR-01 | 重大决策 ≥2 方案比较 + 证据/风险/可逆性 | 满足：§7 A-1~A-8 每项 ≥2 备选含代价与可逆性；A-7 复评注记为等价 ADR 记录；无边界变更故无 ADR 义务（与 GATE1 结论一致） |
| F2-NFR-01 | 每项 NFR 量化目标 + 验证方法；三集合对账 | 满足：NFR-1（P99≤5ms/退化≤10%，02 §6.4 口径 + TC-08）、NFR-2（AC-4/TC-04 回归组）、NFR-3（TC-02/TC-11 + 单测 scoped 捕获与 e2e 真实文件双层）、NFR-4（禁 unwrap/expect + 头只记名 + TC-09③ 报告全文无头值断言）；NFR 需求集合 = 设计响应 = 验证计划，对账一致 |
| F2-DELTA-01 | 增量专属语义（按模式） | 按模式适用 new 分支：02 §4.1 NEW/MOD 文件全集明确（probe.rs 新增/proxy 小改/discovery 中改/tests 新增/acceptance.sh 增段/README+subsystems 各一行，registry/config/velox-common/demo 业务零改动）；非 incremental-domain，无 Δ 对账义务 |
| F2-CLR-01 | 开放架构决策集合为空 | 满足：Q1~Q9 上游裁决 + 02 §9 逐条落位；A-2 advisory 语义已显性化（`preview` 字段）非开放决策；无未决架构问题 |
| F2-ENV-01 | 特性分支/worktree 已验证 | 满足：worktree 准入（波次 0）feature/001-trace-stainings @ develop c7a953c，context.json git 块一致，状态文件在案 |
| F2-MODE-01 | 可编译骨架/TODO/失败测试骨架/manifests（按模式） | 契约缺口：ease-spec TDD 流程工件在 dev-pipeline 无对应形态（DA 工序承载实现；章程 Clarifications #2「用例先行非严格 TDD」）；02 §4.1 改动面清单 + 03 用例集承担同等语义 → 登记 §6 |
| F2-TRC-01 | 追溯 ≥80%、来源覆盖 100%、无孤儿引用 | 满足：02 §1 FR×落点 + AC×测试落位双向映射；03 §4 AC 矩阵（AC-1~8 全覆盖无缺口）+ §5 E 矩阵（E-1~10 全覆盖）+ §5.2 v0→v1 逐条追溯含作废留痕；无孤儿 TC、无废弃引用（v0→v1 映射全闭合） |
| F2-TST-01 | 测试文档/映射/≥2 技术/风险优先级/接口覆盖 | 满足（除 F-1）：四层技术（单元/集成/e2e/检查项）；P0-P2 分级；被测接口面（`/proxy/{service}/*` 探测行为）由 TC-01~12 全覆盖；与 02 §6 分层建议对齐（夹具粒度自由度见 O-1） |
| F2-SEM-01 | Flow 2 未静默改变业务事实 | 满足：02 §3.3 与 01 边界逐点对齐；03 §1.1 OP-1~8 → Q1~Q9 裁决落位无漂移；snapshot_age_secs 顶层提升属 schema 定稿权限内细化（01 FR-3「steps 含关键事实」的建议性表述，02 给出 AC-7 稳健性理由），非业务事实改变；N-1/N-2/N-3 消化不改变需求语义；RQ=0 与对齐核验说明成立 |

## 5. 问题清单

### REWORK 项（与 admission-GATE2.json failed_items 一致）

- **F-1（REWORK 级｜归属 TA，修订 03-test-cases.md）**：染色关键字检索写法未按 02 §4.6/R1 统一 `grep -F "[vx-probe]"`（固定串）。位置共 5 处：§2.4 判定点汇总行、TC-02 步骤②、TC-03 步骤③、TC-04 步骤④期望、TC-12 步骤③。缺陷机理：`grep "[vx-probe]"`（无 -F）按正则解释，`[vx-probe]` 为字符组（匹配 v/x/-/p/r/o/b/e 之单字符），任意含这些字母的日志行均命中——TC-02①「≥4 条」断言空真（假阳性，失去回归力）；TC-04 前置刻意 info 级（增强负向判定），info 级普通日志行几乎必然含上述字母 → 「mesh 日志无 [vx-probe] 行」恒假（假阴性，P0 用例按字面不可执行）；TC-03③ 同类。02 R1「TA 用例明确写法」缓解指派未落实，两件冻结工件出现两种写法。**修改要求**：上述 5 处统一为 `grep -F "[vx-probe]"`（或等价 fgrep），并在 §2.4 注明固定串语义（「含正则元字符，禁用正则解释」）；判定逻辑与 AC 映射不变，不涉 01/02 改动。
- **F-2（编辑性｜归属 AA，修订 02-architecture.md，随本轮一并修订）**：① §4.4 伪代码注释的圆圈事件序号错位（step1=①、step2 无号、step3=②、step4=③、complete=④），与 §4.6「成功探测共 5 条（route_match→service_discovery→load_balance→target_url→probe_complete）」及 §6.3 单测五事件顺序断言不一致，DA 按注释序号实现可能漏发 service_discovery 事件或误判事件数；② §4.5 `install_snapshot(&self, snapshot: Arc::Snapshot)` 签名笔误，应为 `Arc<Snapshot>`。两处均为文字修订，不改变任何设计决策。

### 观察项（非驳回，留 DA/TA 实现期消化）

- **O-1（夹具粒度自由度）**：02 §6.2/A-8 建议 L2 以 `install_snapshot` 注入快照，03 v1（用例权威）L2 以 mock registry 为夹具（经真实 refresh 链路，TC-07a/TC-10 天然可用）。两者并存无冲突（install_snapshot 服务单测，mock registry 服务 L2），DA 按用例前置实现 mock registry 夹具即可；建议 DA 在实现说明中留一句夹具分工注记。
- **O-2（日志断言载体）**：02 §6.2「日志文件断言不进集成测试」与 03 TC-02 L2「临时日志目录」的差异已被 03 §2.3 兼容口径覆盖（velox_common init 一次性初始化 + 串行复用，或捕获层替代）；实现期择一即可，真实文件断言由 e2e（TC-12③）兜底。
- **O-3（回滚小节）**：02 未设显式「回滚」小节；纯新增 opt-in 特性回滚语义平凡（还原提交、无状态/数据迁移），建议未来 Standard/Strict 档设计以两三行显式写明回滚方式，本档不强制。

## 6. ease 契约缺口（不作为驳回依据）

1. **gate-submission.md / admission-flow-2.md**：dev-pipeline 以本评审报告 + `.eases/F1-001-trace-stainings/checklists/admission-GATE2.json` 承载 READY_FOR_ADMISSION 等价语义。
2. **ADR 集合**：以 §7 备选取舍表（A-1~A-8）+ A-7 复评注记承载决策记录语义（无边界变更，无强制 ADR 义务）。
3. **durable-test-assets / manage_test_assets.py / 追溯矩阵**：以 03 §4/§5/§5.2 矩阵与留痕承载；manage_test_assets.py 工具链未纳入 dev-pipeline 布局。
4. **e2e-integration 接入核对**：acceptance.sh 为既有已接入通道（非「未接入仅保留 TRD」分支），TC-12 场景选择在案，无新增门禁义务。
5. **F2-MODE-01 骨架/manifests**：dev-pipeline 以 DA 工序承载实现启动（见 §4 表内说明）。

## 7. 返工指引（与 failed_items 一致，供编排者派发）

| 项 | 归属 | 工件 | 修改内容 | 预算 |
|----|------|------|----------|------|
| F-1 | TA（定向修订，无需重跑设计） | 03-test-cases.md | 5 处 `grep "[vx-probe]"` → `grep -F "[vx-probe]"`（§2.4、TC-02②、TC-03③、TC-04④、TC-12③），§2.4 增注固定串语义；其余不动 | GATE2 返工 1/2 |
| F-2 | AA（编辑修订） | 02-architecture.md | §4.4 事件序号按 §4.6 五事件序列修正（①route_match ②service_discovery ③load_balance ④target_url ⑤probe_complete）；§4.5 `Arc::Snapshot` → `Arc<Snapshot>`；其余不动 | 同上轮 |

返工后复评仅需核对上述修订点（无新增评审范围）；01-requirements.md 无需改动，无 SA 退回事项。

## 8. 证据文件

- `.eases/F1-001-trace-stainings/checklists/admission-GATE2.json`（快照于本报告定稿后生成，覆盖 01/02/03/评审记录四件工件终态）。
- 构建根抽查基线：develop @ c7a953c（只读，零改动）。

---

## 9. GATE2 复评（第 2 轮，review_rounds_used=2）

> 复评范围（按第 1 轮评审原注，surgical）：核对 F-1 五处 + F-2 两处修订点 + 增量复核（返工是否引入新问题）；第 1 轮已通过部分不重审。本轮为 GATE2 最后一轮预算，再 REWORK 即熔断 BLOCKED。
> 复评依据：第 1 轮 failed_items（与 admission-GATE2.json 第 1 轮版逐字一致）+ TA/AA 返工实施记录。

### 9.1 F-1 逐处核对（TA 修订 03-test-cases.md）——全部闭合

| 处 | 第 1 轮缺陷位置 | 复评证据 | 结论 |
|----|------------------|----------|------|
| ① | §2.4 判定点汇总「染色关键字」行 | 现为 `grep -F "[vx-probe]" <mesh 日志文件>`（固定串检索，标注见下方注记） | ✓ |
| ② | §2.4 语义注记（新增） | 注记准确：说明不加 `-F` 时 `[` 开启正则字符组、模式实际匹配单字符 v/x/-/p/r/o/b/e 之一 → TC-02① 空真（假阳性）、TC-04 恒假（假阴性）、P0 按字面不可执行；`-F` 按固定串仅命中字面染色行——与第 1 轮 F-1 机理表述一致 | ✓ |
| ③ | TC-02 步骤② | `grep -F "[vx-probe]"` 临时日志文件（固定串，见 §2.4 注记） | ✓ |
| ④ | TC-03 步骤③ | `grep -F "[vx-probe]"` 日志核对染色行可见性（固定串，见 §2.4 注记） | ✓ |
| ⑤ | TC-04 步骤④ | 期望改为「`grep -F "[vx-probe]"` 无命中」（固定串见 §2.4 注记）——负向断言语义恢复：info 级下仅字面染色行命中，非探测请求零染色行可真实判定 | ✓ |
| ⑥ | TC-12 步骤③ | `grep -F "[vx-probe]" logs/velox-mesh.log`（固定串，见 §2.4 注记） | ✓ |

- **全文件残留检查**：`grep "\[vx-probe\]"`（正则写法）零残留。
- **判定语义恢复核验**：TC-02①「≥4 条」在 -F 下仅统计字面染色行，空真消除（假阳性修复）；TC-04「日志无染色行」在 -F 下可真实通过/失败，恒假消除（假阴性修复）；TC-03③ 同步恢复。
- **判定逻辑与 AC 映射不变性**：TC-02 期望①②③④（≥4 条/probe_id 一致/唯一性/时序还原四步）、TC-04 期望①②③、AC 覆盖矩阵（AC-1~8 × TC）逐字未动；§3 用例表 12 行、§4 矩阵 8 行、§5.2 v0→v1 追溯 11 行结构完整。
- **修订留痕**：文件头部返工修订记录在案（F-1，2026-12-03，TA，5 处 + 语义注记，其余零改动）。

### 9.2 F-2 逐处核对（AA 修订 02-architecture.md）——全部闭合

| 处 | 第 1 轮缺陷位置 | 复评证据 | 结论 |
|----|------------------|----------|------|
| ① | §4.4 事件序号错位（step1=①、step2 无号、step3=②、step3=③、complete=④） | 现为 step1=①、step2 service_discovery=②、step3=③、step4=④、probe_complete=⑤，五事件齐备且序号与步骤顺序一致；并新增一致性注记「成功探测恒发射 5 条事件，序号与顺序为 ①route_match → ②service_discovery → ③load_balance → ④target_url → ⑤probe_complete，与 §4.6 及 §6.3 一致（异常探测为 ①②⑤ 共 3 条）」——与 §4.6（成功 5 条/异常 3 条）和 §6.3 单测五事件顺序断言完全对齐，service_discovery 缺失问题消解 | ✓ |
| ② | §4.5 `install_snapshot` 签名笔误 `Arc::Snapshot` | 现为 `pub fn install_snapshot(&self, snapshot: Arc<Snapshot>);`；全文件 `Arc::Snapshot` 零残留 | ✓ |

- **周边自洽**：§4.4 异常路径说明（「步骤即 2 条」+ 异常 ①②⑤ 3 事件）与 §4.6/§6.3 一致；§4.6 grep -F 消费手册、§4.7 README 要点、§6.5 e2e grep -F、R1 缓解措施各行未被破坏，且 R1「TA 用例明确写法」现已在 03 落实（两件工件口径闭合）。
- **修订留痕**：文件头部返工修订记录在案（F-2，2026-12-03，AA，两处文字修订，设计决策不变）。

### 9.3 增量复核（surgical）——未发现新引入问题

- 03：除 5 处 grep 写法与 §2.4 注记、头部修订记录外，用例表行数、AC×TC 矩阵、E-1~E-10 对照、OP 落位表、RQ 清单（RQ=0）均未变动；修订处上下文自洽（表列对齐、注记引用可达）。
- 02：除 §4.4 序号与一致性注记、§4.5 签名、头部修订记录外，九节结构、schema（§4.3）、模块划分（§4.1）、备选取舍（§7）、风险表（§8）、Q1-Q9 处置（§9）均未变动；无越权修改（未触碰 01/禁改清单）。
- 两件工件相互引用口径（grep -F、五事件序列、peek 两态、N-1 双实例）全部一致。

### 9.4 复评结论

**PASS（通过，第 2 轮复评，review_rounds_used=2）。** F-1 五处、F-2 两处全部按第 1 轮修改要求闭合，判定语义恢复可执行，无新问题引入；01/02/03 三件工件达冻结态，放行 F-DA（实现）∥ F-TA-E（按需档位）。预算：GATE2 返工 1/2（未熔断）；GATE1 0/2（未动）。证据文件 admission-GATE2.json 已更新为复评版（conclusion=PASS，failed_items 注明第 1 轮已闭合），快照于复评章节定稿后重新生成。
