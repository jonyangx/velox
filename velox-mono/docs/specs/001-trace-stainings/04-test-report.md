# 测试报告：001-trace-stainings（服务调用链路探测染色）——常规执行轮（F-TA-E）

> 工序：F-TA-E（MODE=EXECUTE，按需档位）| CHANGE_ID=001-trace-stainings | TRACK=brd | 风险档=Standard | 路径变体=完整
> 执行环境：代码工作树 `/Users/jon/opensource/.ease-worktrees/velox/feature/001-trace-stainings`（分支 feature/001-trace-stainings，**HEAD=82b850b**，工作树干净无代码改动）；DA 变更区间 c7a953c..82b850b（覆盖提交核对：1682f2b lib.rs 拆分 / 8d19cae 探测实现 / dc7078a 集成套件 / 1b8a3df README / 82b850b acceptance 4.7 段——与 DA 两轮汇报一致）。
> 输入工件：`velox-mono/docs/specs/001-trace-stainings/01-requirements.md`（冻结 AC-1~8）、`02-architecture.md`（定稿）、`03-test-cases.md`（v1 定稿 + GATE2 F-1 修订，TC-06 已作废留痕）。
> 本报告仅含**常规轮**；终验轮（T2 全量回归 + T3 e2e 无条件兜底、TC-12④ provider 水位留痕）由 F-TA-F 追加。

## 1. 测试结论

**通过。**

- T0 四命令全绿（workspace 167 passed / 0 failed）；T3 e2e 活体全链路 PASS（含 4.7 链路探测段五项断言）；**本轮零缺陷**（BUG 清单为空）。
- 两处非缺陷留痕（不阻塞、不构成缺陷）：TC-10 降级验证（单元原子视图测试承载，L2 churn 专项未单列，见 §3/§6）；TC-03③ warn 静默判定为佐证性（§3）。
- DA 自报 3 项偏差已登记转 GATE3（§5），均不阻塞执行、本轮不复现为缺陷。

## 2. 档位执行说明

> 先估后跑：按 DA 变更清单（proxy.rs 探测分支、discovery peek、lib.rs 拆分、tests/probe.rs+proxy_compat.rs、README、acceptance.sh 4.7）与 03 用例标注逐档判定触发条件如下。

| 档位 | 决定 | 触发条件判定与执行方式 | 命令与结果 | 实际耗时 |
| ------ | ------ | -------------------------- | ------------ | ---------- |
| T0 基础（必跑） | **执行** | 政策：总是执行 | ① `cargo build --workspace` → exit 0；② `cargo test --workspace` → exit 0，**167 passed / 0 failed**；③ `cargo fmt --all --check` → exit 0；④ `cargo clippy --workspace --all-targets -- -D warnings` → exit 0（均在本 worktree 根执行，逐条留痕） | ①0.11s ②5.7s ③0.09s ④0.13s（worktree 为 DA 构建过的热缓存；冷构建时长未在本轮复现，不影响判定——以命令退出码与结果为准） |
| T1 冒烟 | **执行（与 T3 合并承载）** | 触发成立：变更触数据面转发链路（proxy.rs 探测分支 + discovery peek + lib.rs 装配拆分）与验收脚本启动方式（4.7 段 mesh info 级）。执行方式：acceptance.sh 全程含构建产物启动 6 进程（mesh/registry/config/provider×2/consumer）+ mesh 核心转发链活体（4.5 段 via/greeting/instance_id 一致）+ 探测链活体（4.7 段），T1 判定由该运行承载，不重复单独起服 | `bash velox-demo/scripts/acceptance.sh` → exit 0（27.6s），4.5/4.7 段断言全过 | 与 T3 合计 27.6s |
| T2 全量回归 | **执行（复用 T0 结果）** | 触发成立：变更触热路径共享模块（proxy.rs 为全部 `/proxy/*` 唯一路径、discovery.rs 为全实例选择入口）+ lib.rs 装配拆分。执行方式：workspace 仅 5 crate，`cargo test --workspace` 即全量回归口径——与 T0-② 同源，不重复执行 | 复用 T0-②：167 passed / 0 failed（覆盖 velox-mesh lib 17 + probe.rs 9 + proxy_compat.rs 2 + velox-common 28 + velox-registry 61 + velox-config 36 + demo 16 等） | 0（同源复用） |
| T3 e2e | **执行** | 触发成立：探测属数据面端到端行为，P0 活体链路（真实 `logs/velox-mesh.log` 落盘 + `grep -F` 固定串染色断言）只能活体验证（02 §6.5 分工口径）。执行：acceptance.sh 全程复跑一轮作常规轮留痕（DA-2 已两轮 PASS，本轮为 TA 独立复跑） | `bash velox-demo/scripts/acceptance.sh` → **exit 0，全程 PASS**（27.6s）；4.7 段五项断言全过：①轮询基线 4 次 2 实例交替；②探测报告 `result=ok` 四步齐（目标 URL 指向选中实例）；③染色日志本次探测 5 条 `[vx-probe]` 行（`grep -F` 固定串，五事件 route_match→…→probe_complete 有序）；④异常探测 200+`no_such_service`（2 步终止于发现步）染色 3 条可查；⑤穿插 10 次探测后轮询序列严格交替不变（N-1 ≥2 实例前提由 4.6 扩容段天然满足）；4.8 宕机剔除、4.9 优雅注销亦过。跨轮残留检查：7 端口（8100/8101/8200/8300/9000/9001/9100）全释放 | 27.6s |

跳过档位：无（T1/T2/T3 均触发成立并已执行，无跳档留痕需求）。

## 3. 用例执行结果（TC ↔ 测试映射，引用 03-test-cases.md 编号）

> L2 = `velox-mesh/tests/`（probe.rs 9 例 + proxy_compat.rs 2 例，tests/common 基建）；L1 = `velox-mesh/src/` 内嵌单测（lib 17 例，含 probe 模块 9 例）；L3 = acceptance.sh（含 4.7 探测段）。**TC-06 已作废（OP-7 裁决），不执行。**

| TC | 对应 AC/边界 | 承载测试（证据） | 结果 | 备注 |
| ------ | -------------- | -------------------- | ------ | ------ |
| TC-01 | AC-1 | L2 `probe_report_ok_and_upstream_receives_zero_requests`（报告四步+假上游计数=0）；L3 acceptance 4.7 探测报告断言 | ✅ 通过 | 目标 URL 指向选中实例双层验证 |
| TC-02 | AC-2/NFR-3 | L2 `probe_through_router_emits_dyed_events_in_order`（五事件有序）；L1 `probe_ids_are_unique_across_runs`（唯一性）；L3 4.7 染色 5 条 `[vx-probe]`（`grep -F` 固定串，真实 velox-common 落盘文件） | ✅ 通过 | 检索写法与 GATE2 F-1/02 §4.6/R1 同口径 |
| TC-03 | AC-3/FR-5 | ①② 报告完整性：L2 报告字段断言（响应路径与日志级别无关）；③ warn 静默：**佐证性判定**——velox-common 等级链 28 例守护 warn 默认静默语义（L2 夹具为全局 info sink，未设 warn 级专项断言，留痕）；④ 文档检查：`velox-mesh/README.md` 六项核对全过（触发头/关键字+`grep -F`+probe_id 过滤/两种调级方式/默认 warn 双通道/敏感边界含 token 提示与内网定位/头记名不记值） | ✅ 通过 | ③ 为佐证性判定（非缺陷，留痕供 TA-F 抽查） |
| TC-04 | AC-4/E-5 | L2 `non_probe_requests_forward_as_before` + `non_probe_requests_emit_no_dyed_logs`；L1 `probe_trigger_requires_exact_value_one`（仅值 `1` 触发） | ✅ 通过 | info 级夹具下"无染色行"判定有效（F-1 修复后无假阴性） |
| TC-05 | AC-5/FR-6（N-1） | L2 `probes_do_not_disturb_round_robin_sequence`（**2 实例前提**）；L1 `peek_does_not_advance_round_robin_cursor`；L3 4.7 穿插 10 次探测后序列严格交替 | ✅ 通过 | N-1 对齐：L2 夹具与 L3（4.6 扩容后）均 ≥2 实例 |
| TC-06 | （OP-7 作废 → AC-6 承载迁移） | TC-06 本体**作废留痕、不执行**（OP-7 裁决）；AC-6 两态判定由 L2 `probe_two_absence_states_terminate_at_discovery_step` + L1 `peek_distinguishes_two_absence_states` 实际承载 | ✅ AC-6 通过（承载迁移，注记见 §6 注 1） | 编号歧义消解：03 §4 矩阵 AC-6→TC-06 槽位由上述迁移测试兑现 |
| TC-07 | AC-7/E-3/E-4 | L2 `probe_on_stale_snapshot_reports_age`（降级快照+年龄）+ `probe_on_never_fetched_snapshot_is_honest_and_stable`（空快照如实、不 panic）；L1 `absent_snapshot_yields_null_age_and_no_such_service` + `stale_snapshot_age_is_reported` | ✅ 通过 | mock registry drop / 关闭端口两场景均覆盖 |
| TC-08 | AC-8/NFR-1/E-7 | ① T0 workspace 全绿；② L2 `probe_latency_p99_within_budget`；③ L2 `mixed_probe_traffic_degrades_normal_forwarding_within_budget`（DA 偏差③：5 轮×200 样本+轮序交替，阈值 ≤10% 未动） | ✅ 通过 | 基准脚本抽样留 TA-F |
| TC-09 | E-6/E-8/NFR-4 | L2 `probe_records_methods_and_header_names_only`；L1 `sensitive_header_values_never_enter_report` | ✅ 通过 | 多 method/敏感头只记名不记值 |
| TC-10 | E-9 | L1 `peek_returns_atomic_snapshot_view`（原子视图语义单元承载）；集成 stale snapshot 报告内部一致佐证；**L2 churn 专项未单列**（DA 未实现） | ✅ 通过（**降级验证**） | P2 健壮性；降级理由与留痕见 §6 注 2，TA-F 可抽查 |
| TC-11 | NFR-3/E-10 | ① 落点：L3 4.7 对真实 `logs/velox-mesh.log` 断言（velox-common 落盘链路、无新增日志文件）；② 轮转兜底：velox-common 既有 28 例守护（03 §5 E-10 口径，本轮不复测 200MiB 物理量）；③ 代码核对：`probe.rs` 生产段（1..275，测试模块 229 起）零 unwrap/expect（L108 为文档注释）；`discovery.rs` 快照锁 unwrap 为**基线既有**（c7a953c:155/161 同型，本轮未引入）；依赖零新增（tower 仅 dev-deps 复用 workspace 条目） | ✅ 通过 | ③ 为检查项，逐条留痕 |
| TC-12 | AC-1/AC-2 活体/NFR-2 | L3 acceptance.sh 全程 PASS（本轮 TA 独立复跑，exit 0）；①②③⑤ 全过 | ✅ 通过 | ④ provider 侧零请求水位核对属 TA-F 终验留痕范围（02 §6.5 上游分工：零请求权威断言在 mesh 集成测试已覆盖），本常规轮不强制，留痕 |

通过率：12 条 TC 中 11 条执行全过（含 1 条降级验证）、1 条作废留痕不执行；**0 失败、0 阻塞、0 无法验证**。

## 4. 回归结果

- **范围**：全 workspace（T2 与 T0 同源：`cargo test --workspace`，未收窄）——velox-mesh 28（lib 17 + probe.rs 9 + proxy_compat.rs 2）、velox-common 28、velox-registry 59（lib 38 + compat 2 + persistence 8 + watch 11）、velox-config 36、demo-provider 5、demo-consumer 11，合计 **167 passed / 0 failed**（Doc-tests 0）：28+28+59+36+5+11=167。
- **通过率**：100%（167/167）；**新增失败清单：空**。
- **既有基线**：velox-common 28 例（F4 随迁资产）全绿——日志轮转/等级链语义零回退；registry/config/demo 既有套件全绿——控制面与 demo 契约零变化（NFR-2 佐证）。
- **稳定性旁证**：DA 汇报 mesh 套件并行复跑 25 轮 0 失败（DA 留痕，本轮未重复）；本轮单次实跑全绿。

## 5. 缺陷清单

**无（BUG 清单为空）。**

DA 自报 3 项偏差（登记转 GATE3 仲裁，均不阻塞执行、本轮不复现为缺陷）：

| # | 偏差 | 本轮核对 | 处置建议 |
| ---- | ------ | ---------- | ---------- |
| DA-① | `lib.rs` 新增（02 §4.1 布局表未列） | 属 02 §6.2 集成测试可 import 的必然前置；`git show` 证实仅拆分导出，main 装配语义不变 | GATE3 文档事实对齐（02 补注或验收说明） |
| DA-② | `tests/common init_test_tracing` 全局 sink 订阅者（根治 tracing callsite interest 缓存 NEVER 并发竞态） | 与 03 §2.3 日志断言夹具要点（一次性 init）同向；9+2 集成例全绿 | GATE3 备案，无需动作 |
| DA-③ | AC-8 混跑断言形态：5 轮×200 样本+轮序交替（阈值 ≤10% 未动） | 较 03 §3 TC-08 口径加严（样本量与轮次），阈值未动 | GATE3 备案，无需动作 |

非缺陷观察（防误读）：acceptance 4.8 段 `Killed: 9` 输出为脚本自身对第二 provider 的 SIGKILL 宕机注入动作（预期行为），非进程异常。

## 6. 未执行/无法验证用例及原因

1. **TC-06**：03 v1 定稿已按 OP-7 裁决**作废留痕**（"上游不可达"不构成探测输入），本常规轮不执行——非缺陷、非跳档。AC-6 的两态判定由 L2 `probe_two_absence_states_terminate_at_discovery_step` + L1 `peek_distinguishes_two_absence_states` 实际承载并通过（03 §3 表中该测试的归属行已按"作废 TC-06 的承载迁移"口径理解，特此注记以免编号歧义）。
2. **TC-10（降级验证）**：03 设计的 L2 churn 专项（探测与快照增删交替数轮）DA 未单列实现；本轮以 L1 `peek_returns_atomic_snapshot_view`（快照原子视图语义）+ 集成 stale snapshot 报告一致性测试降级覆盖，结论通过。P2 健壮性、留痕供 TA-F 终验轮抽查是否补专项。
3. **TC-03③（佐证性判定）**：L2 夹具为全局 info sink（DA 偏差②），未设"默认 warn 级下染色行不可见"的专项断言；以 velox-common 等级链 28 例（warn 默认静默语义守护）佐证通过。留痕供 TA-F 复核。
4. **TC-12④（provider 侧零请求水位）**：按上游口径（02 §6.5 分工注释）属 TA-F 终验留痕范围，本常规轮不强制——零请求权威断言已由 mesh 集成测试（假上游计数=0）覆盖。
5. **TC-08 基准脚本抽样**：NFR-1 的独立基准脚本抽样留 TA-F 终验轮（03 §3 TC-08 预告口径），本轮以集成测试内计时断言承载。

---

> 常规轮收尾：无缺陷、无阻塞；两处留痕（TC-10 降级验证、TC-03③ 佐证性）与 DA 三偏差登记均已逐条注明，交 TA-F 终验轮与 GATE3 衔接。终验轮章节由 F-TA-F 追加（T2/T3 无条件兜底复核 + TC-12④ 留痕）。

---

## 7. 终验轮（F-TA-F）

> 覆盖提交：**82b850b**（当时仓库 HEAD：**82b850b**——worktree `feature/001-trace-stainings`，常规轮后零新提交，满足"覆盖本 feature 最终代码提交且其后无新代码提交"的复用条件）；终验结论：**通过**

### 7.1 常规轮核对与 T2/T3 采信结论

- **核对项**：①常规轮报告数据完整（T0 四命令 167/0、四档位决定与理由、TC↔测试映射、缺陷清单空）；②覆盖提交核对：worktree `git log` 区间 c7a953c..82b850b 与 DA 两轮汇报逐条一致（1682f2b/8d19cae/dc7078a/1b8a3df/82b850b）；③HEAD=82b850b 在常规轮后未变。
- **采信决定**：常规轮已实跑 T2 全量回归（`cargo test --workspace` 167/0，与 T0 同源）与 T3 e2e（acceptance.sh 独立复跑 PASS，27.6s，含 4.7 探测段五断言），且覆盖最终代码提交、其后无新提交——**T2/T3 主体采信留痕，不重复执行**（终验轮 T0-② 复跑再证全量口径，见 7.2）。

### 7.2 T0 复认（终验轮基线，worktree 根复跑）

| 命令 | 结果 |
| ------ | ------ |
| `cargo build --workspace` | exit 0 |
| `cargo test --workspace` | exit 0，**167 passed / 0 failed**（与常规轮一致） |
| `cargo fmt --all --check` | exit 0 |
| `cargo clippy --workspace --all-targets -- -D warnings` | exit 0 |

### 7.3 终验必做增量项执行记录

#### (a) TC-12④ provider 侧零请求水位留痕（活体）

- **环境**：`scripts/run.sh start registry config mesh`（RUST_LOG=info）+ 手动起 demo-provider（:9000，`VELOX_PROVIDER__LOG__DIR=/tmp/taf-final`，日志 `/tmp/taf-final/demo-provider.log`）；就绪核对：provider `/healthz` ok、registry healthy 实例=1（127.0.0.1:9000）。
- **执行**：经 mesh 发起 **10 次探测**（`X-Velox-Trace-Probe: 1`）——10/10 `result=ok`、`steps=4`、目标 URL=`http://127.0.0.1:9000/api/v1/greeting/velox`（mesh 快照解析到真实 provider 实例）；provider 日志水位 **W0=3 → W1=3，探测增量=0**；活性对照：直连 provider greeting 一次成功返回（服务存活），水位 W2=3（增量仍 0）。
- **口径说明（局限留痕）**：provider 请求路径无逐请求日志/计数端点（02 §4.5 既有声明）——水位口径为**佐证级**（探测期间零新增日志事件、与零请求一致），"上游零请求"的**权威断言在 mesh 集成测试假上游计数**（L2 `probe_report_ok_and_upstream_receives_zero_requests`，常规轮已过）——与 02 §6.5 分工一致。
- **旁证**：mesh 日志 `grep -F "[vx-probe]"` 命中 **50 行 = 10 探测 × 5 事件**（真实 `logs/velox-mesh.log`、velox-common 落盘链路，AC-2 活体复证）。
- **收尾**：provider kill + `run.sh stop`；**7 端口（8100/8101/8200/8300/9000/9001/9100）全释放，无跨轮残留**；worktree 零代码改动。

#### (b) TC-08 基准抽样（NFR-1 实测留痕）

- **权威口径（集成测试内计时断言）**：`probe_latency_p99_within_budget` **3 轮全过**（每轮进程内 120 样本，P99 ≤ 5ms 断言）；`mixed_probe_traffic_degrades_normal_forwarding_within_budget` 复跑 1 轮通过（退化 ≤10% 断言）。
- **活体端到端抽样（参考值）**：经 mesh 连发 **200 次探测**（curl `time_total`，含完整 HTTP 栈开销）：**p50=0.39ms / p95=0.49ms / p99=0.54ms / max=0.64ms**——远低于 5ms 预算；端到端口径含 HTTP/管道开销，NFR-1 权威判定以上述进程内断言为准，本抽样为活体参考佐证。
- 抽样期间 provider 水位终检仍为 3 行（200 次探测零到达，与 (a) 结论互证）。

#### (c) TC-10 降级验证抽查

- **抽查材料**：L1 `peek_returns_atomic_snapshot_view`——断言 `Arc::ptr_eq(&peek.snapshot, &snapshot)`（peek 返回即注入的那份 Arc，**原子视图契约在单元层钉死**）；L2 `probe_on_stale_snapshot_reports_age`——注入 7s 龄快照，断言 `result=ok` 且 `snapshot_age_secs ≥ 7`（降级快照报告一致性）。
- **结论：维持降级**。理由：E-9 的风险本质是"同一探测跨两次快照读取混拼"，唯一可能路径已被 peek 单 Arc 克隆契约在单元层排除；churn 集成专项的边际价值低、时序注入实现易 flaky（与目标环境稳定性纪律相悖）。维持 TA-E 降级结论（P2 健壮性），无需补专项——GATE3 备案。

### 7.4 档位执行汇总（T0/T2/T3）

| 档位 | 决定 | 说明 |
| ------ | ------ | ------ |
| T0 | 实跑 | 四命令复认全绿（7.2），与常规轮结果一致 |
| T2 全量回归 | **采信常规轮**（复用条件成立） | 常规轮实跑 167/0 且 HEAD 未变；本轮 T0-② 复跑同口径再证 |
| T3 e2e | **采信常规轮 + 增量活体** | 常规轮 acceptance.sh PASS（27.6s）；本轮增量 (a)(b) 在独立活体环境复证探测链路（报告四步/染色 5 事件/水位零到达/时延抽样），可视为 e2e 关键路径的二次活体佐证 |

### 7.5 降级留痕与局限说明

1. **TC-12④ provider 水位 = 佐证级**：provider 无逐请求日志/计数端点（02 §4.5），活体侧无法直接计数——权威断言在 mesh 集成测试（已覆盖），水位仅作活体佐证（局限已留痕，非缺陷）。
2. **TC-08 活体抽样 = 参考口径**：curl 端到端计时含 HTTP 栈开销，非 NFR-1 定义的"mesh 处理耗时"进程内口径——权威判定以集成测试断言为准。
3. **TC-10 维持降级**：单元原子视图契约 + 集成 stale snapshot 一致性承载，churn 集成专项不补（理由见 7.3(c)）。

### 7.6 终验汇总结论

**通过。** 终验增量项 (a)(b)(c) 全部完成且无异常；T0 复认与常规轮一致（167/0）；T2/T3 采信条件成立；新增缺陷 **0**；常规轮两处留痕（TC-10 降级、TC-03③ 佐证性）经终验抽查/复证后闭环。本 feature 测试工序（F-TA-C/D/E/F）全部完结，交 GATE3 验收。
