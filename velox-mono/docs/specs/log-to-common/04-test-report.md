# 测试报告：log-to-common（velox-log 重构为 velox-common，log 作为其中一个组件）——常规轮

> 工序：F-TA-E（MODE=EXECUTE，常规轮）。覆盖提交：**`ce84974`**（refactor(log): velox-log 重构为 velox-common，log 降格为其中一个组件；develop 分支 HEAD，与 DA 汇报提交一致，其后本 feature 无新代码提交）。
> 用例基线：`03-test-cases.md` **v1 定稿**（16 TC）；需求基线：`01-requirements.md` **v2** 冻结 AC-1~AC-8；架构基线：`02-architecture.md` v2（§4.8 两表为 diff 面封闭全集口径）。
> 执行环境：本机 macOS，cargo 1.97（默认 fail-fast，全量口径显式加 `--no-fail-fast`）；执行时点 2026-11-27，工作树与 `ce84974` 一致（仅 docs/specs 未入库工件与未跟踪元文件差异，无代码差异）。
> CLI 路由：CLI_PRIMARY=pi / CLI_BACKUP=codex / CLI_SELECTED=pi / CLI_ATTEMPT=1/2——本会话原生执行，无外部 CLI、无 subagent。

## 1. 测试结论

**有条件通过。**

依据：

- **AC 覆盖**：冻结 AC-1~AC-8 逐条有实证通过（对照矩阵见 §3，16/16 TC 执行完毕，无跳过用例）。
- **缺陷**：本 feature 范围内新增缺陷 **0** 个（§5）。
- **唯一全量失败项**：`demo_consumer::config::tests::defaults_match_contract`——03 v1 §3.8 记录的 demo 范围**既有 flaky**，按 GATE2 v1 终裁 **OP-9**（双向基线预检 + 命中归属判定）判归 demo 既有问题，**不计本 feature 缺陷**。归属证据：① 失败断言 `left: "0.0.0.0:19999"` 系同 bin 兄弟测试经进程全局 env（`VELOX_CONSUMER__SERVER__ADDR`）互踩所致（该文件自带 `ENV_LOCK` 注释自证串行化要求，`config.rs:148-149`）；② 单独过滤跑 PASS（验收前、验收后各一次）；③ 本 feature 对 demo-consumer 的 diff 仅 3 处 import/注释机械替换（`git show ce84974` 核实），不触及 env 处理与测试逻辑；④ `638f5eb` 基线（重构前）该用例并行跑同样高概率失败（03 v1 §3.8 本机实测 + instance-concurrency-limit/04-test-report.md:26 记录）。
- **条件（带入终验轮关注清单）**：`defaults_match_contract` 并行互踩为既有问题，交上游/demo 范围处理（与 F3 留痕口径一致）；终验轮（F-TA-F）按 OP-9 继续双向预检留痕。

## 2. 档位执行说明

| 档位 | 判定 | 结果 | 命令与耗时 |
| ---- | ---- | ---- | ---- |
| **T0 基础（必跑）** | 总是执行 | **执行，通过**（唯一失败为既有 flaky，见 §1） | ① `cargo fmt --all --check` PASS（0.1s）；② `cargo clippy --workspace --all-targets -- -D warnings` PASS 零警告（0.1s）；③ `cargo build --workspace --locked` PASS（0.1s）；④ `cargo test --workspace --no-fail-fast` 5.7s：142 passed / 1 failed（失败=既有 flaky） |
| **T1 冒烟（活体）** | **触发成立**：本 feature 变更五包启动装配接线（5 处 init 调用 crate 路径、5×Cargo.toml 依赖），属启动装配/配置加载级变更，且 TC-08 为 P0 活体用例 | **执行，通过** | 三轮活体（隔离端口 18100-18300/19000/19100、/tmp 数据与日志目录、清理 RUST_LOG/VELOX_* env），合计约 15s：Round1 五进程默认启动（TC-13/TC-08①）；Round2 `VELOX_CONFIG__LOG__LEVEL=debug` 覆盖生效（TC-08②）；Round3 `RUST_LOG=warn` 优先级验证（TC-08②/TC-05 活体面） |
| **T2 全量回归** | **触发成立**：变更面广——五包 + workspace 结构（members/依赖表/Cargo.lock）+ 共享库本体迁移，属公共模块跨模块传导 | **执行，通过** | 与 T0-④ 同一把命令：`cargo test --workspace --no-fail-fast`（13 个测试目标全量，未收窄范围），16 TC 矩阵逐条对照见 §3 |
| **T3 e2e** | **触发成立**：TC-13/TC-14 为端到端脚本级用例，AC-8 明确要求 acceptance.sh 零修改 PASS | **执行，通过** | 前置检查（curl/jq 在位、7 端口空闲）→ `bash velox-demo/scripts/acceptance.sh` **PASS**（exit 0，26.4s，全链路断言通过） |

补充说明：

1. T0 ②③为增量缓存命中（0.1s 量级）——工作树自 `ce84974` 后无任何代码改动，cargo 指纹校验有效；且 `--locked` 构建通过本身即 lock 一致性的直接证明（失同步必失败）。
2. 无跳过/降级档位：四档触发条件全部成立并全部实跑；终验轮（F-TA-F）须按其规则核对覆盖提交后决定复用或补跑。
3. OP-9 双向预检：验收前单独跑 PASS、验收后单独跑 PASS（双向均过）；同 bin 并行复跑失败（复现既有互踩），归属判定证据见 §1。

## 3. 用例执行结果（对照 03 v1 16 TC）

| TC | 结果 | 证据摘要 |
| ---- | ---- | ---- |
| TC-01 velox-log 退场、velox-common 入驻（P0/AC-1） | ✅ PASS | ① 根 `Cargo.toml` members 含 `velox-common`、不含 `velox-log`；② `velox-log/` 目录不存在（ls 报 No such file）；③ `cargo metadata`：依赖图 6 包 = demo-consumer/demo-provider/velox-common/velox-config/velox-mesh/velox-registry，`velox-log in graph: False`、`velox-common in graph: True`（path member） |
| TC-02 组件化布局与扩展位（P1/AC-2、AC-7） | ✅ PASS | ① 布局 = `src/lib.rs` + `src/log/{mod,rotate,filter,report,bounded,tests}.rs`，与 02 §4.1 一致；② `src/lib.rs` 与 02 §4.2 给定全文逐字一致：`pub mod log;` + 显式 11 项再导出（7 API 含 LevelSource + 4 常量），无 glob；内部模块名（bounded/filter/report/rotate）不在顶层导出面，`pub mod` 声明随组件根保留（组件路径 `velox_common::log::*` 并存可达）；③ 扩展位：`src/` 仅 `lib.rs` + `log/`，无空壳占位组件/仪式性空目录；新增平级组件仅需 lib.rs 一行 `pub mod` + 新目录，不触碰 `log/` 内部与五包接入 |
| TC-03 28 例随迁全绿与用例对账（P0/AC-2、AC-8） | ✅ PASS | `velox-common/src/log/tests.rs` 随迁在位；`cargo test --workspace` 中 velox-common **28/28 passed**（1.12s）；28 例用例名与 03 v1 §3.4 基线清单 **diff 完全一致**（含 D5 施工补遗适配的 `fixture_child` 与活体 `live_rotation_concurrent`，子进程自举正常） |
| TC-04 轮转硬边界语义不回退（P0/AC-2、AC-8） | ✅ PASS | 经随迁单测注入式复跑全绿：`writer_rotates_and_caps_file_count`、`writer_exact_fill_rotates_on_next_record`、`writer_retention_removes_oldest`、`restart_appends_history_preserved`、`init_normalizes_oversize_and_legacy_copies`、`oversize_record_truncated_within_cap`、`identity_check_reopens_after_unlink`、`reopen_truncates_oversize_path`、`fault_*` 8 例、`live_rotation_concurrent`（活体并发轮转，macOS 敏感性场景本轮未复现异常）；生产常量活体核实：init 行 `max_file_bytes=209715200 keep_files=3 event_cap_bytes=65536 queue_events=1024` |
| TC-05 等级链解析语义不回退（P0/AC-2、AC-8） | ✅ PASS | 随迁单测全绿：`level_chain_priority_table`、`level_chain_edge_cases`、`strict_syntax_whitelist`；活体实证（T1 Round2/3）：`VELOX_CONFIG__LOG__LEVEL=debug` 覆盖生效且 init 行记录 `source=env:VELOX_CONFIG__LOG__LEVEL value=debug`（来源绑定准确）；`RUST_LOG=warn` + 包级 env=debug → INFO 行 0 条（RUST_LOG 优先级活体保持）；默认 warn → 五进程日志 0 条 INFO |
| TC-06 运维报告与有界队列语义不回退（P1/AC-2） | ✅ PASS | 随迁单测全绿：`std_report_sink_rate_limits_by_category`、`queue_full_drops_counted_no_backpressure`、`no_feedback_after_producers_stop`、`guard_drop_returns_within_budget_when_worker_blocked`、`full_chain_event_cap_and_rotation_via_dispatch`；层④行为字符串保留核实：`component=velox-log`（report.rs:291）、线程名（log/mod.rs:187）、行格式 doc（report.rs:7）三处原值在位（与 GATE2 v1 终裁层④三处豁免一致） |
| TC-07 五包接入切换零残留（P0/AC-3） | ✅ PASS | ① 双形式 grep（`velox-log\|velox_log`，`--include="*.rs"`，覆盖 velox-config/src、velox-registry/src、velox-registry/tests、velox-mesh/src、velox-demo）**零命中**（exit=1）；② 五包 `Cargo.toml:11` 全部为 `velox-common.workspace = true`（统一 workspace 引用）；③ `cargo build --workspace` 零错误零警告（含 clippy -D warnings） |
| TC-08 五二进制运行时日志行为不变（P0/AC-3） | ✅ PASS | 活体三轮（T1）：① 五份落盘文件名 stem 不变：`velox-config.log`/`velox-registry.log`/`velox-mesh.log`/`demo-provider.log`/`demo-consumer.log`；② env 覆盖（`VELOX_CONFIG__LOG__LEVEL`）与 RUST_LOG 优先级行为与重构前一致（证据同 TC-05）；③ prefix 解析不变：init 行 `source=env:VELOX_CONFIG__LOG__LEVEL` 证明 CONFIG prefix 端到端解析正常，其余四包走同一 `resolve_level` 代码路径且由 `level_chain_priority_table` 参数化覆盖；日志行模块路径已呈现 `velox_common::log`（活体确认运行的是迁移后组件） |
| TC-09 registry 测试夹具随迁适配（P1/AC-3） | ✅ PASS | ① `velox-registry/tests/common/mod.rs:39-40` 已改 `velox_common::LogConfig::default()` / `velox_common::ResolvedLevel::default()`；② registry 集成套件全绿：lib 38 + compat 2 + persistence 8 + watch 11，无接入切换引入的失败 |
| TC-10 workspace 依赖图一致性（P0/AC-4） | ✅ PASS | ① members/依赖表更新且统一走 workspace 引用；② `grep "velox-log" Cargo.lock` **零命中**；`name = "velox-common"` 于 lock:1610 就位，`velox-common` 共 6 处出现（包定义 1 + 五包依赖列表 5，与原 velox-log 6 处结构对位）；③ `cargo build --workspace --locked` PASS |
| TC-11 分层零残留（P0/AC-5） | ✅ PASS（按终裁口径） | 层①：源码+Cargo.toml 双形式扫描，命中**恰 3 处** = 层④豁免清单（report.rs:7/291、log/mod.rs:187），五包与根/各包 Cargo.toml 零命中 → 层①清零成立；层②：architecture.md/development.md/subsystems.md/根 README 均 0 命中；adr/ 目录按 OP-4 终裁口径核对——0002 正文 6 处历史字面原样保留（正文不改写）但顶部注记已就位、不再以 velox-log 为**现行** crate 名描述机制，0003 系改名决策记录（引用旧名为历史描述）；层③：specs/addlog + instance-concurrency-limit/04/05 共 64 处，按 OP-3 原样保留、不计残留；层④：恰 3 处豁免（与 02 v2 §4.8 表二完全一致），rotate.rs:205/211、tests.rs:1/36/1202 五处已按层①机械适配更新（grep 层①零未分类命中佐证） |
| TC-12 CI 四门槛全绿（P0/AC-8） | ✅ PASS | fmt --all --check PASS；clippy --workspace --all-targets -D warnings 零警告；build --workspace PASS（含 --locked）；test --workspace --no-fail-fast 142/143（唯一失败=既有 flaky，OP-9 归属，见 §1）；`scripts/test.sh` 本期未改（OP-8 终裁，git show 核实 diff 不含该脚本） |
| TC-13 五进程日志隔离与落盘（P1/AC-8） | ✅ PASS | T1 Round1 隔离活体：五进程并行启动，`/tmp/ta-tae-live/logs-r1/` 五份实名日志独立存在、内容与进程对应（registry 另经验收期日志归属 sanity：WARN sweep 事件为其自身业务）、无串写交错、无多余副本；SIGTERM 五进程全部优雅退出；acceptance.sh 全链路期间日志机制正常（脚本步骤 4.6 依赖并清理 `demo-provider-2` 旧日志副本，运行正常） |
| TC-14 demo acceptance 全链路（P1/AC-8） | ✅ PASS | `bash velox-demo/scripts/acceptance.sh` **PASS**（exit 0，26.4s，零修改运行）：健康检查×6 → 注册/发现 → 直连 builtin → 配置热更 config_center → mesh 转发一致（via/greeting/instance_id）→ 扩容轮询 LB（6 次 2 实例）→ SIGKILL 剔除回落 → SIGTERM 优雅注销；五服务日志落盘正常（`logs/` 五份实名文件 + provider-2 独立目录）；OP-9 双向预检：验收前/后单独跑 defaults_match_contract 均 PASS（归属判定见 §1） |
| TC-15 mono 活文档引用同步（P1/AC-6） | ✅ PASS | ① `docs/adr/0003-log-to-common.md` 就位（46 行：D1~D6 决策 + 施工补遗 D5 + 「统一 OP-1~9 终裁引用」节，OP-1~9 全部回写）；② `adr/0002-log-rotation.md` 顶部注记就位（指向 0003、rotate 决策仍有效声明），正文未改写（D1 等历史行原样）；③ `subsystems.md:61/113/173` 三处「子系统日志（addlog）」注释按 OP-6 不动，其描述行为（进程内轮转 3 份×200 MiB、默认 warn）经本轮活体核实仍准确；④ `development.md:67` addlog 术语不动、行为描述准确；⑤ architecture.md 与根 README 维持零旧名（0 命中） |
| TC-16 工作树纪律（P2/AC-8） | ✅ PASS | ① `git show --name-only ce84974`（28 文件）grep 纪律文件（limit.rs/_pipeline-state/logs/data/brd）零命中——提交 diff 不含纪律文件；② 未跟踪项 `_pipeline-state.md`、`docs/brd/`、各级 `AGENTS.md` 状态原样（仍 untracked 未触碰）；运行数据 `logs/`、`data/` 为验收脚本运行时产物，不入库（.gitignore 覆盖，git status 未列） |

**结论：16/16 TC PASS，无跳过、无降级、无无法验证项。**

## 4. 回归结果

- **范围**：workspace 全量（13 个测试目标，未收窄）——`cargo test --workspace --no-fail-fast`，5.7s。
- **通过率**：143 执行 / 142 通过 / 1 失败（原始 99.3%）；剔除既有 flaky 后 **142/142 = 100%**。
- **分 crate 明细**：velox-common **28/28**（与 03 v1 §3.4 基线逐例一致）；velox-config 35+1（tests/api.rs）全绿；velox-registry 38+2+8+11 全绿；velox-mesh 4/4；demo-provider 5/5；demo-consumer 10/11（唯一失败=既有 flaky `defaults_match_contract`）。与 DA 汇报（common 28 / config 35 / registry / mesh 4 / provider 5）一致。
- **新增失败清单**：**无**。唯一失败项为既有 flaky（重构前基线 `638f5eb` 即存在，OP-9 归属留痕，非本 feature 引入；本 feature 对该包 diff 仅 3 处 import/注释机械替换）。

## 5. 缺陷清单

**本 feature 范围内：无缺陷（0 个）。**

既有问题留痕（不计缺陷，按 OP-9）：

- `demo_consumer::config::tests::defaults_match_contract` 并行互踩（进程全局 env 无锁互踩，同 bin 兄弟测试）；复现步骤：`cargo test -p demo-consumer --bin demo-consumer`（并行）→ 高概率 `assertion left == right failed: left: "0.0.0.0:19999" right: "0.0.0.0:9100"`；单独过滤跑稳定 PASS。归属 demo 既有，交上游处理（与 F3 留痕口径一致）。

## 6. 未执行/无法验证用例及原因

**无。** 16 TC 全部执行。

子项级说明（非缺口，均为等价覆盖）：

1. **TC-06 层④ stderr 行前缀活体未直接触发**：`component=velox-log` 前缀需轮转/删除/截断/IO 报告事件才在 stderr 出现，本轮活体未制造该类事件；由随迁单测（`std_report_sink_rate_limits_by_category` 等，断言覆盖行格式）+ 源码 grep 核实（恰 3 处豁免原值在位）等价覆盖。
2. **TC-04 大文件活体轮转未单独演练**：轮转/保留语义由注入小阈值单测（随迁 28 例中的轮转组 + 活体 `live_rotation_concurrent`）按 01 NFR-1 口径实证，无需 200 MiB 级活体文件。

## 7. 终验轮（F-TA-F）

> 覆盖提交：`ce8497439c765ece9555f88d3258f367626c147a`（`ce84974`，本 feature 最终代码提交；其后本 feature 无新代码提交）；当时仓库 HEAD：`ce84974`（终验执行时点复核一致）。
> 终验结论：**通过**——本 feature 范围内新增缺陷 0 个，冻结 AC-1~AC-8 实证维持；OP-9 既有 flaky 归属留痕完整、demo 范围交上游，不构成本 feature 放行缺口。
> CLI 路由：CLI_PRIMARY=pi / CLI_BACKUP=codex / CLI_SELECTED=pi / CLI_ATTEMPT=1/2——本会话原生执行终验，无外部 CLI、无 subagent；原生执行成功，未启用备用。

### 7.1 覆盖核对结论（先核对再执行）与环境自检

- **覆盖核对：通过，复用常规轮结果，不重复执行全量。** 常规轮报告（§1~§6）已含针对最终代码提交 `ce84974` 的 T2 全量回归实跑记录（`cargo test --workspace --no-fail-fast`，13 个测试目标未收窄，5.7s，142/143，16TC 矩阵逐条结果见 §3）与 T3 e2e 实跑记录（`bash velox-demo/scripts/acceptance.sh` PASS，exit 0，26.4s）；命令、范围、耗时、逐条结果齐备，执行时点 2026-11-27 且其后无本 feature 新代码提交（`git log` 核实 HEAD 即 `ce84974`）→ 满足工序契约「仅补终验轮章节、不重复执行」条件。
- **环境自检：通过。** HEAD=`ce8497439c765ece9555f88d3258f367626c147a`；`git status --porcelain` + `git diff --name-only` 核实工作树相对 `ce84974` 仅有 docs/specs 工件差异（03-test-cases.md 未入库修改）与未跟踪元文件（各级 AGENTS.md、docs/brd/、_pipeline-state.md、02/02-review/04 工件），**无代码差异**；未触碰 AGENTS.md 与 limit.rs，未做任何 git 提交/暂存。

### 7.2 关注清单处置留痕

1. **OP-9：`demo_consumer::config::tests::defaults_match_contract`（demo 既有 flaky）终验复核——归属判定仍成立。** 终验轮单跑复核（最小充分）：`cargo test -p demo-consumer --bin demo-consumer defaults_match_contract` → **PASS**（1 passed / 0 failed / 10 filtered out，0.00s，终验时点实跑），确认单独过滤跑仍稳定通过；并如实引用常规轮双向预检证据（验收前/验收后单独跑均 PASS，04 §2 补充说明 3）与归属证据链（① 同 bin 兄弟测试经进程全局 env `VELOX_CONSUMER__SERVER__ADDR` 无锁互踩，config.rs:148-149 `ENV_LOCK` 自证；② 单跑双向 PASS；③ 本 feature 对 demo-consumer diff 仅 3 处 import/注释机械替换；④ `638f5eb` 重构前基线同现象 + instance-concurrency-limit/04-test-report.md:26 历史记录）。处置口径：归属 demo 既有问题、交上游处理（与 F2/F3 留痕口径一致），不计本 feature 缺陷。
2. **施工补遗复核（tests.rs:1443 `--exact` 用例名机械适配）——无断言语义变化，确认。** `git show ce84974 -- velox-common/src/log/tests.rs` 核实：活体夹具子进程自举参数由 `--exact tests::fixture_child` 适配为 `--exact log::tests::fixture_child`（现 tests.rs:1442-1443），系 libtest `--exact` 需内联用例全模块路径、随模块重嵌套至 `log::tests` 的机械路径适配；diff 头注「施工补遗」说明在案。父端断言与轮转校验逻辑未触碰；TC-03 实证 velox-common 28/28 全绿且用例名清单与重构前基线完全一致（含 `fixture_child` 与活体 `live_rotation_concurrent`），证明适配后子进程自举端到端正常（spawn→轮转→优雅退出无孤儿）。
3. **层④三处豁免与 GATE2 终裁一致性——一致，确认。** GATE2 v1 终裁（02-architecture-review.md §5 OP-5 行）裁决：层④豁免清单由 2 处扩为 3 处（report.rs:291 行为字面行前缀 + lib.rs:187 线程名〔迁移后 mod.rs:187〕+ report.rs:7 行格式 doc 描述同体豁免），rotate.rs:205/211、tests.rs:1/36/1202 五处归层①机械适配清零。终验时点实测：`grep -n "velox-log" velox-common/src/log/report.rs velox-common/src/log/mod.rs` 命中**恰 3 处**（report.rs:7 / report.rs:291 / mod.rs:187）且原值在位；层①双形式扫描（`velox-log|velox_log`，--include="*.rs"）五包源码零命中、velox-common/src 排除三处豁免后零未分类命中——与 GATE2 v2 复审「层①清零 7 处 + 层④豁免 3 处」封闭口径及 02 v2 §4.8 表二完全一致。

### 7.3 档位执行（T0/T2/T3）

- **T0 / T2 / T3：复用常规轮结果**（覆盖核对通过，见 §7.1）——T0 四门槛全绿（fmt PASS / clippy -D warnings 零警告 / build --workspace --locked PASS / test --workspace --no-fail-fast 142/143，唯一失败=OP-9 既有 flaky）；T2 全量回归 16/16 TC 逐条 PASS（§3 矩阵）；T3 e2e acceptance.sh PASS（exit 0，26.4s）。终验轮仅新增一条低成本实跑（§7.2-1 OP-9 单跑复核，0.00s）。
- 降级留痕与局限说明：无（终验轮无降级档位；常规轮 §6 子项级等价覆盖说明沿用，非缺口）。
