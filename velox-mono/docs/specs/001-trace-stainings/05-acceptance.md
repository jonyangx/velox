# 验收报告：001-trace-stainings（服务调用链路探测染色）

> 关口：GATE3 五件套终审（dev-pipeline F-GATE3）| CHANGE_ID=001-trace-stainings | TRACK=brd | 风险档=Standard（GATE1 终审确认）| DOMAIN_ID=001-call-chain-tracing | 路径变体=完整
> 代码工作树：`/Users/jon/opensource/.ease-worktrees/velox/feature/001-trace-stainings`（分支 feature/001-trace-stainings，HEAD=**82b850baafe607c43bc7f45dad0f267640a3be50**）；文档工作路径：velox-mono
> 需求基准：BRD 003（只读）"实现服务调用链路调试，不进行真实业务服务调用，只是探测调用服务走过的链路打印日志，加入特殊关键字在日志上。"
> 本轮为第 1 次终审（review_rounds_used=1）；GATE1 0/2 · GATE2 1/2（历史 PASS）。

## 1. 验收结论

**通过（PASS）。**

一句话理由：AC-1~8 证据链完整且经 GATE3 独立复验（四命令在本 worktree 实跑全绿 167/0、终验轮覆盖最终提交 82b850b 且其后零新代码提交）；交付物与需求/架构预期逐点一致；三项 DA 偏差与全部留痕经逐项评审均为"接受"；分支与提交纪律合规；未发现任何驳回级问题。

## 2. AC 核对表（逐条：满足/不满足/无法验证 + 证据）

| AC | 冻结判定要点 | 结论 | 证据链（04 §3/§7 映射 + GATE3 复验） |
|----|--------------|------|--------------------------------------|
| AC-1 | 200+JSON 报告（probe_id/result=ok/四步/目标 URL 指向选中实例），假上游增量=0 | **满足** | L2 `probe_report_ok_and_upstream_receives_zero_requests`（计数恒 0，权威断言）；L3 acceptance.sh 4.7②（报告四步齐、URL=选中实例）；TA-F(a) 活体 10 探测 10/10 ok、provider 水位 3→3 |
| AC-2 | 日志 ≥4 条含 `[vx-probe]`，probe_id 一致，时序还原四步 | **满足** | L2 `probe_through_router_emits_dyed_events_in_order`（五事件有序）+ L1 唯一性；L3 4.7③ 真实 `logs/velox-mesh.log` `grep -F` 5 条有序（GATE2 F-1 同口径）；TA-F(a) 10 探测 × 5 事件 = 50 行活体复证 |
| AC-3 | warn 级下响应报告完整 + 文档含调级说明 | **满足** | L2 报告字段断言（响应路径与级别无关）；README 六项核对全过（1b8a3df，触发头/`grep -F`/调级/双通道/敏感边界/头记名）；TC-03③ warn 静默为超出 AC 字面的加强项，佐证级留痕（见 §6-B4） |
| AC-4 | 不带头/值 0/任意值 → 普通转发、业务响应、日志无关键字 | **满足** | L2 `non_probe_requests_forward_as_before` + `non_probe_requests_emit_no_dyed_logs`（info 级夹具下判定有效）；L1 `probe_trigger_requires_exact_value_one` |
| AC-5 | 轮询序列基线对比：穿插 10 次探测后一致（≥2 实例前提 N-1） | **满足** | L2 `probes_do_not_disturb_round_robin_sequence`（2 实例夹具）；L1 `peek_does_not_advance_round_robin_cursor`；L3 4.7⑤ 穿插 10 次后序列严格交替 |
| AC-6 | 不存在服务/无健康实例：200 + result 区分 + 终止于发现步 + 染色 | **满足** | L2 `probe_two_absence_states_terminate_at_discovery_step` + L1 `peek_distinguishes_two_absence_states`（TC-06 作废留痕后的承载迁移，04 §6 注 1 口径清楚）；L3 4.7④ ghost-service 200+`no_such_service` 活体 |
| AC-7 | registry 停机降级：探测正常 + snapshot_age_secs 非空 | **满足** | L2 `probe_on_stale_snapshot_reports_age`（7s 龄快照，age≥7）+ `probe_on_never_fetched_snapshot_is_honest_and_stable`（E-4 不 panic）；L1 两态同型断言 |
| AC-8 | 四命令全绿 + 探测 P99≤5ms + 混跑退化≤10% | **满足** | GATE3 本 worktree 独立复验四命令全绿（build OK / **167 passed 0 failed** / fmt OK / clippy -D warnings OK）；L2 `probe_latency_p99_within_budget`（TA-F 3 轮 × 120 样本）；`mixed_probe_traffic_...`（DA 偏差③形态：5 轮×200 样本+轮序交替取中位，阈值 ≤10% 未动——较 02 §6.4 建议加严，满足 AC 本意，评审接受见 §6-A3）；活体抽样 p99=0.54ms（参考口径） |

8/8 满足，0 无法验证。核对基准：01 冻结版（SHA-256 前缀 c021f0ac87e082e5，与 GATE1/GATE2 证据快照一致——冻结后未被改动）。

## 3. 交付产出清单（五件套逐项）

| 产出 | 状态 | 核验 |
|------|------|------|
| 01-requirements.md（冻结） | **有** | GATE1 PASS；SHA-256 与关口快照一致，冻结态未被改动 |
| 02-architecture.md（定稿） | **有** | GATE2 第 2 轮 PASS；F-2 修订留痕在头部 |
| 03-test-cases.md（v1 定稿） | **有** | GATE2 第 2 轮 PASS；F-1 修订留痕在头部；TC-06 作废留痕（§5.2） |
| 04-test-report.md | **有** | §1 常规轮结论"通过"（12 TC：11 执行全过含 1 降级、1 作废留痕、0 失败）+ §7 终验轮结论"通过"（T0 复认 167/0、T2/T3 采信条件成立、增量 (a)(b)(c) 完成、缺陷 0）；结论与用例表逐 TC 对应、缺陷清单空、降级均留痕且理由具体 |
| 代码 + 单测 | **有** | worktree feature/001-trace-stainings @ 82b850b：probe.rs（领域模块+9 单测）、discovery peek（含两态/游标不推进单测）、proxy 探测分支、tests/ 首个 mesh 集成套件（9+2）、lib.rs/main.rs 装配；单测全绿 |
| （旁证）README/acceptance.sh | **有** | README 探测使用说明（1b8a3df）；acceptance.sh 4.7 探测段（82b850b，grep -F 同口径） |

测试报告可信度抽查：终验轮"覆盖提交核对"（c7a953c..82b850b 五提交与 DA 汇报一致）、"HEAD 未变"（本轮 GATE3 复核 HEAD 仍为 82b850b——**终验轮之后本 feature 零新代码提交**）、结果统计自洽（分 crate 计数加总 167=167，无超套件规模异常）均成立；降级项均有具体理由与留痕，无"未跑"或含糊表述。**T3 无集成等价替代**：e2e 实跑（acceptance.sh 全程 + 4.7 五断言）。

## 4. 分支与提交检查结果（worktree 内执行）

- **git status**：干净（porcelain 0 行），本 feature 范围无未提交/未跟踪遗留。
- **分支**：feature/001-trace-stainings ✓（命名合规）。
- **提交历史**（c7a953c..82b850b，5 提交）：`1682f2b refactor(mesh)` → `8d19cae feat(mesh)` → `dc7078a test(mesh)` → `1b8a3df docs(mesh)` → `82b850b test(demo)`——Conventional Commits 格式合规，scope=mesh×4+demo×1 与授权一致，一次提交一件事（重构/实现/测试/文档/e2e 分明），无 wip/调试残留。
- **变更范围核对（F3-SCP-01 口径）**：12 文件 = 02 §4.1 授权 10（probe.rs/proxy.rs/discovery.rs/main.rs/Cargo.toml/tests×3/acceptance.sh/README.md）+ lib.rs（偏差①，已备案接受）+ Cargo.lock（dev-dep 引用的机械锁文件同步，非顺手修改）。差异集合解释完备。
- **敏感信息**：无密钥/token（secret 扫描命中均为测试负向断言夹具数据——断言头值"不得出现在序列化输出"）；无 TODO/FIXME/dbg!/println! 残留；注释掉的大段代码无。
- **宪章硬规抽查**：probe.rs 生产段（L1-228，测试模块 L229 起）零 unwrap/expect（L108 为 NFR-4 文档注释）；proxy.rs 生产段零 unwrap/expect；根 `Cargo.toml` `[workspace.dependencies]` 零变更（零新 workspace 依赖，tower 仅 dev-deps 引用既有条目）；ProxyError 沿用 thiserror + IntoResponse；探测日志全经 `tracing::info!` → velox-common 统一落盘（无自实现文件日志）；main.rs 仅装配（`run()` 留在 main，模块导出经 lib.rs）。

## 5. 问题清单（QA-x）

本轮无驳回级问题。以下为备案与提示级事项：

| # | 描述 | 证据/归属 | 级别 | 处置 |
|---|------|-----------|------|------|
| QA-1 | 02 §4.1 布局表未列 lib.rs（偏差①） | F-GATE3 §6-A1 | 备案 | 接受；本验收报告 §6-A1 即文档事实对齐记录（禁改 02，不改写） |
| QA-2 | subsystems.md 探测说明一行尚未落位（velox-mono 工作树） | 02 §4.1 授权项"随 docs 收口" | 上游待办 | 非缺陷：按上游约定，工件入库提交（含五件套、评审记录、subsystems.md 一行、05-acceptance）由上游在 GATE3 后一并执行（见 §8） |
| QA-3 | docs/domains/ 目录未建立（DOMAIN_ID 仅身份字段） | 与 GATE1/GATE2 一致 | 提示 | ease 契约缺口既案，无领域素材落位，无需动作 |

## 6. 备案评审结论（逐项：接受/需处置）

**A 组：DA 偏差（3/3 接受）**

- **A1 偏差①（lib.rs 新增未列 02 §4.1）——接受。** 复核：lib.rs 仅导出模块 + MeshState 迁移，`run()` 装配留在 main.rs（main 只装配语义不变）；bin crate 私有模块无法被 tests/ import 为集成测试的结构性前置（registry lib.rs 同模式）；属 02 §6.2 首个集成套件落位的必然伴随物，非范围蔓延。对齐方式：本报告备案记录（QA-1）。
- **A2 偏差②（tests/common init_test_tracing 全局 sink 订阅者）——接受。** 复核：代码注释完整论证 callsite interest 缓存 `Interest::never()` 并发竞态机理与修复方式（fmt→io::sink，interest 恒 SOMETIMES）；仅测试基建、生产代码零触碰；与 03 §2.3"一次性 init/捕获层替代"要点同向，9+2 集成例全绿佐证。
- **A3 偏差③（AC-8 混跑断言 5 轮×200 样本+轮序交替）——接受。** 复核：测试实码证实（基线/混跑各 5 轮 × 200 样本取 P99 再取中位，偶/奇轮交替先后抵消宿主漂移）；退化阈值 ≤10% **未动**。较 02 §6.4 建议口径（3 轮）加严，测量更稳健，结论更可信——满足 AC-8 本意，且不构成"放宽通过条件"。

**B 组：留痕项（4/4 接受）**

- **B1 TC-03③ 佐证性留痕——接受。** AC-3 冻结字面判定（报告完整 + 文档检查）已由 L2 + README 核对满足；"warn 级无染色行"是 TA 加强项，夹具为全局 info sink 无法直接断言，以 velox-common 等级链 28 例（warn 默认静默语义守护）佐证——超出 AC 义务的加强项降为佐证级，不构成覆盖缺口。
- **B2 TA-F 局限 1（provider 水位佐证级）——接受。** provider 无逐请求计数端点为架构事实（02 §4.5）；"上游零请求"权威断言在 L2 假上游计数（已过）；活体水位 W0=W1=W2=3（10 次探测 + 200 次抽样零增量）与权威断言互证，口径诚实留痕。
- **B3 TA-F 局限 2（curl 抽样参考口径）——接受。** NFR-1 权威判定为集成测试进程内计时（3 轮×120 样本通过）；活体 p99=0.54ms 远低于 5ms 为参考佐证，口径区分明确。
- **B4 TA-F 局限 3（TC-10 维持降级）——接受。** E-9 风险本质（同一探测跨两次快照读取混拼）已被 L1 `Arc::ptr_eq` 原子视图契约在单元层钉死 + L2 stale snapshot 一致性佐证；churn 集成专项边际价值低且时序注入易 flaky；P2 健壮性、留痕充分。**注意：E-9 非冻结 AC 条目（AC-1~8 之外），降级不影响 AC 覆盖完整性。**
- **B5 附带留痕（run.sh 不接受 core 关键字操作）——接受。** 操作面局限记录，不影响交付物与验收判定。

## 7. ease 关口契约检查（flow-3-delivery.md，Standard 档）

| Gate ID | 契约要求 | 执行结果 |
|---------|----------|----------|
| F3-TDD-01 | BRD/Strict 完整 TDD；Lite/Standard 按风险比例 + 合法 N/A 依据 | 满足（按章程项目化口径）：用例先行非严格 TDD（章程 Clarifications #2）——03 v1 于 GATE2 冻结先于 F-DA 实现；实现交付 9+2 集成例 + 17 lib 单测全绿；逐函数 red-green 不适用（章程裁决即合法依据） |
| F3-TST-01 | 测试全绿、输出干净、覆盖率、L2、D-Gate、变异冒烟 | 满足（适用项）：全绿（167/0，GATE3 复验）、输出干净、L2 集成套件在位；覆盖率无数字门槛（章程 Clarifications #3，合法依据）；D-Gate/变异冒烟无对应工件形态 → 契约缺口 |
| F3-QLT-01 | TODO/死代码清理、错误处理、日志、敏感信息合规 | 满足：新增行零 TODO/FIXME/dbg!/println!；常量零死代码（PROBE_* 全部被生产/测试引用）；thiserror + 无 unwrap/expect；日志经 velox-common；敏感头只记名不记值（L1 负向断言钉死） |
| F3-SCP-01 | 实际变更集合 − 设计授权集合 = ∅ | 满足：12 文件差异全部可解释（授权 10 + 偏差①备案 1 + Cargo.lock 机械同步 1）；无顺手修改 |
| F3-ARC-01 | 实现与权威设计一致，无未授权模式/依赖，文档漂移已处理 | 满足：probe 五事件/报告 schema/peek 语义/常量与 02 §4 一致；依赖面 = 授权内（tower dev-dep）；偏差①②③全部登记并经本轮评审接受（无静默偏离） |
| F3-DELTA-01 | 增量 Δ 对账（按模式） | 按模式不适用：本 feature 为 new 特性（完整路径变体），无存量 Δ 标记义务；new 变更集合对账由 F3-SCP-01 承载 |
| F3-TASK-01 | 权威 tasks 全部有真实完成证据 | 满足（流水线形态）：DA 变更面五提交 + 测试证据逐一对应（04 §7.1 覆盖提交核对一致）；流水线无 spec/plan/tasks 工件形态 → 契约缺口登记 |
| F3-TRC-01 | NEW/MOD 设计-代码-测试证据 100%，无孤儿引用 | 满足（流水线形态）：AC-1~8 × TC × 测试 × 提交四层映射闭合（03 §4/§5 + 04 §3/§7 + 本报告 §2）；无孤儿 TC/AC；UC/BR 术语体系非流水线工件形态 → 契约缺口登记 |
| F3-DRIFT-01 | 无未解决领域漂移或静默语义变化 | 满足：01 冻结哈希未变；报告/实现与冻结 AC 逐条对账一致；Q1~Q9 裁决语义全程未漂移 |
| F3-RLS-01 | TRD 风险要求的兼容/灰度/观测/回滚证据 | 按模式不适用：TRACK=brd，无 TRD 风险清单；兼容性由 NFR-2/AC-4 回归组承载（167/0 含既有套件全绿） |

**契约缺口**（无对应工件形态，不作为驳回依据）：① delivery-submission.md/delivery-review.md（以 04-test-report + 本 05-acceptance + admission-GATE3.json 承载）；② 变异冒烟/D-Gate 记录；③ 权威 tasks 清单文件；④ UC/BR 追溯矩阵（以 AC×TC×测试映射承载）；⑤ manage_test_assets.py 长期用例资产管理；⑥ docs/domains/ 领域素材（GATE1 以来既案）。

## 8. 上游入库待办（GATE3 结论落定后，按既有约定由上游执行）

1. docs 收口提交：五件套（含本 05-acceptance.md）+ 01/02 评审记录 + `.eases/` 过程证据按治理约定处置 + `velox-mono/docs/subsystems.md` 补探测说明一行（内容按 02 §4.7 要点：`ANY /proxy/{service}/*` 携带 `X-Velox-Trace-Probe: 1` → 链路探测报告）；不改"做/不做"边界，无需 ADR（GATE1 已裁定）。
2. worktree 分支 feature/001-trace-stainings（c7a953c..82b850b）合并排队与 push origin develop 由上游执行。
3. `_pipeline-state.md` 状态推进由 dev-pipeline 自动维护。

## 9. 遗留问题盘点

- **阻塞交付**：无。
- **已修复**：GATE2 F-1（grep -F）/F-2（事件序号/签名）——复评闭合，交付物口径一致（acceptance.sh 与用例均 grep -F）。
- **已记录待办**：QA-2 上游 docs 收口（含 subsystems.md 一行）——工序约定内，非缺陷。
- **留痕观察**：TC-10 churn 专项未单列（降级维持，单元原子视图契约承载）；TC-03③ 佐证级；两处非缺陷口径留痕（provider 水位佐证级、curl 抽样参考）。均不阻塞、均有明确承载与理由。

**证据文件**：`.eases/F1-001-trace-stainings/checklists/admission-GATE3.json`（head_commit=82b850baafe607c43bc7f45dad0f267640a3be50；快照于本报告定稿后生成）。
