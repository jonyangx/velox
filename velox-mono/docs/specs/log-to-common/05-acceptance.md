# 验收报告：log-to-common（velox-log 重构为 velox-common，log 作为其中一个组件）

> 工序：F-GATE3（终验关口，五件套验收），QA 执行。验收对象：`ce84974`（F4 代码提交）+ `ccfdf75`（docs 收口，当前 develop HEAD，其父即 ce84974）。
> 验收方式：工件逐件核读（01 v2/02 v2/03 v1/04 含 §7/两份关口评审记录）+ QA 独立实跑交叉证实（构建门槛、全量回归、AC-5 分层 grep、diff 面封闭性核对、T3 e2e 复现链）。只读取证 + 本报告一次写入，不做任何 git 提交/暂存。
> CLI 路由：CLI_PRIMARY=pi / CLI_BACKUP=claude / CLI_SELECTED=pi / CLI_ATTEMPT=1/2——本会话原生执行终验本职工作，无外部 CLI、无 subagent；原生执行成功，未启用备用。
> `CLI_RESULT role=QA primary=pi actual=pi attempt=1/2 status=OK reason=无 logs=无`

## 1. 验收结论

**通过。**

一句话理由：冻结 AC-1~AC-8 逐条有 QA 独立实跑/实测证据支持（五门槛全绿、28/28 随迁对账一致、分层残留与 GATE2 终裁口径完全吻合、diff 面封闭可复算），五件套齐备一致、提交链语义清晰、工作树纪律无破坏；发现的全部问题均为 F4 之前的既有问题且归属留痕完整，不构成本 feature 缺陷。

## 2. AC 核对表

判定口径：以 01 v2 冻结 AC 为准，OP-1~9 按 02 §9 终裁执行；QA 全部亲自复测，不单凭 04 报告转述。

| AC | 判定 | QA 独立证据（本关口实跑/实测） |
|----|------|------|
| AC-1 velox-log 退场、velox-common 入驻 | ✅ 满足 | 根 `Cargo.toml:9` members 含 `velox-common`、无 `velox-log`；`ls velox-log` → No such file or directory；`cargo metadata` 实测 6 包 = demo-consumer/demo-provider/velox-common/velox-config/velox-mesh/velox-registry，依赖图无 velox-log 节点 |
| AC-2 log 组件 API 与测试无损迁移 | ✅ 满足 | `velox-common/src/lib.rs` 与 02 §4.2 给定全文一致：`pub mod log;` + 显式 11 项再导出（7 API 含 LevelSource + 4 常量），无 glob；`cargo test -p velox-common` **28/28**；28 例用例名与 03 §3.4 基线脚本对账 **missing=∅ extra=∅**（含 `fixture_child`/`live_rotation_concurrent` 活体）；可见性等价：内部 4 模块仍 `pub mod`，`pub(crate)` 条目在位（mod.rs:161 BuildOptions / :173 build_dispatch）；`git diff da16281 HEAD` 实测 filter/report/bounded **逐字节不变**（R100、diff 空），mod.rs 仅 4 行（自述+3 import）、rotate.rs 仅 4 行（2 import+2 平台文本）、tests.rs 仅列明适配行——与 02 §4.8 两表逐行吻合 |
| AC-3 五包接入点切换完整（含测试资产） | ✅ 满足 | 双形式 `grep -rn "velox-log\|velox_log" --include="*.rs"`（config/registry src+tests、mesh、demo）**零命中（exit=1）**；五包 `Cargo.toml:11` 全部 `velox-common.workspace = true`；`velox-registry/tests/common/mod.rs:39-40` 已用 `velox_common::LogConfig/ResolvedLevel`；`cargo build --workspace` 零错误零警告（clippy -D warnings 独立复跑 PASS）；五包 diff 抽查（demo-consumer config.rs 全文）仅 use/注释字面/两处路径调用机械替换 |
| AC-4 依赖图与 lock 一致 | ✅ 满足 | `grep "velox-log" Cargo.lock` **零命中（exit=1）**；`velox-common` 恰 6 处（:1610 包定义 + :181/200/1637/1656/1674 五包依赖列表，与原 velox-log 6 处结构对位）；`cargo build --workspace --locked` **PASS**（lock 一致性直接证明） |
| AC-5 旧名残留分层清零 | ✅ 满足（按终裁口径） | 层①（源码+Cargo.toml，按任务口径排除未跟踪元文件 AGENTS.md，QA-N1 留痕于 GATE2 §7）：双形式 grep 命中**恰 3 处** = 层④豁免清单（report.rs:7/291、log/mod.rs:187），rotate.rs:205/211 与 tests.rs:1/36/1202 五处经 diff 实测已按 02 §4.8 表二机械适配更新；层②：architecture.md/development.md/subsystems.md/根 README **0 命中**，adr/ 仅 0002（历史正文+顶部注记）与 0003（改名决策记录），符合 OP-4「不以 velox-log 为现行 crate 名」；层③：specs/addlog + instance-concurrency-limit/04/05 实测 **64 处**原样保留（OP-3 豁免）；层④：恰三处豁免，与 GATE2 §9 终裁及 02 v2 §4.8 表二完全一致 |
| AC-6 活文档同步 | ✅ 满足 | `docs/adr/0003-log-to-common.md` 就位（46 行：D1~D7 决策 + D5 施工补遗 + 统一 OP-1~9 终裁引用节）；`adr/0002-log-rotation.md` 顶部注记就位（指向 0003、rotate 决策仍有效声明），正文未改写；subsystems.md:61/113/173 三处与 development.md:67 按 OP-6 不动，其描述（3 份×200 MiB、默认 warn）经与代码常量（MAX_FILE_BYTES/KEEP_FILES/默认 warn）交叉核对仍然准确；architecture.md 与根 README 维持零旧名 |
| AC-7 扩展位结构性预留 | ✅ 满足 | `velox-common/src/` 仅 `lib.rs` + `log/`，无空壳占位组件/仪式性空目录；新增平级组件仅需 lib.rs 一行 `pub mod <component>;` + 新目录，不触碰 `log/` 内部与五包接入（组件路径 `velox_common::log::X` 由 `pub mod log` 天然并存可达） |
| AC-8 整体门槛与不回退实证 | ✅ 满足 | QA 独立复跑五门槛：`cargo build --workspace --locked` PASS / `cargo fmt --all --check` PASS / `cargo clippy --workspace --all-targets -- -D warnings` PASS 零警告 / `cargo test --workspace --no-fail-fast` 142/143（13 测试目标全量未收窄；唯一失败=OP-9 既有 flaky，见 §5 QA-2）/ `bash velox-demo/scripts/acceptance.sh` 干净态 **PASS（exit 0，全链路断言通过）**；velox-common 28/28；`git show --name-only ce84974`（28 文件）grep 纪律文件（limit.rs/_pipeline-state/logs/data/brd）零命中；终验轮（§7 覆盖 `ce84974`）之后本 feature 无新代码提交（`ccfdf75` 仅 specs 四件 docs） |

## 3. 交付产出清单（五件套，逐项）

| # | 产出 | 状态 | 核验 |
|---|------|------|------|
| 1 | 01-requirements.md | **有**（v2，227 行，SHA256 前 16 位 `161566e203fc795a`，与冻结口径一致） | 随 `da16281` 入库；AC-1~8 冻结文本完整；SHA 与任务给定一致 |
| 2 | 02-architecture.md | **有**（v2，266 行，SHA `ca78b6e43eb018fe`，GATE2 复审 PASS 放行版） | 随 `ccfdf75` 入库；§4.8 两表经 QA diff 实测逐行吻合；§9 OP 终裁与评审记录一致 |
| 3 | 03-test-cases.md | **有**（v1 定稿，16 TC，§4 统一 OP-1~9，AC 覆盖矩阵无缺口） | 随 `ccfdf75` 入库；§3.4 28 例基线清单与实际测试逐例一致 |
| 4 | 04-test-report.md | **有**（101 行：常规轮 §1~6 + §7 终验轮） | 随 `ccfdf75` 入库；§7 覆盖提交 = `ce84974` = 最终代码提交 = 当前 HEAD 父，与 HEAD 代码一致性成立；终验轮含 T2/T3 实跑记录（合规复用留痕）+ OP-9 单跑复核 + 施工补遗复核 + 层④三处核对；结果统计与 QA 复跑一致（无通过数超套件规模等可疑项）；缺陷均附复现步骤 |
| 5 | 代码+单测 | **有**（`ce84974` 重构实现 28 文件 + `ccfdf75` docs 收口；单测随迁 28 例） | QA 独立复跑全绿（§2 AC-2/AC-8） |

一致性交叉检查：01↔02（AC-5 层④三处/OP 终裁引用）一致；02↔代码（§4.8 两表 vs `git diff da16281 HEAD`）逐行吻合；03↔04（16 TC ↔ 执行矩阵）一一对应无跳过；04↔QA 复跑（142/143、28/28、acceptance 干净态 PASS）一致。

## 4. 分支与提交检查结果

- **分支**：`develop`（QA 实测 `git branch --show-current`）；HEAD=`ccfdf75a0508d446bcd65ae53fb4b473aa3bfce9`。
- **提交链**：`8d50993`（01 v1+03 v0+GATE1 评审）→ `da16281`（01 v2+GATE1 复审 PASS）→ `ce84974`（F4 代码重构）→ `ccfdf75`（docs 收口：02v2/03v1/02-review/04 恰四件入库）——语义清晰、粒度合理、信息全部符合 Conventional Commits（`docs(specs)`/`refactor(log)`），无 wip/调试残留。
- **提交内容与变更说明一致**（抽查 diff）：`ce84974` 28 文件恰为重构范围（git mv 六源文件 + 新 lib.rs + 五包 15 触点 + 根 Cargo.toml/Cargo.lock + ADR 0003/0002），无越界混入——**不含 `velox-config/src/limit.rs`**、不含 `_pipeline-state.md`/`logs/`/`data/`/`docs/brd/`；`ccfdf75` 恰 specs 四件。
- **工作树**：`git status` 本 feature 范围内**无未提交/未跟踪遗留**（仅各级 AGENTS.md×6、`docs/brd/`、`_pipeline-state.md` 未跟踪元文件，属其他流程处置项，QA-N1 口径排除；QA 期间恢复原状后复核与开工时一致）。
- **敏感信息检查**：`ce84974`/`ccfdf75` 全文扫描 password/token/secret/api_key/dbg! 等无命中；无注释掉的大段代码（diff 仅列明机械适配行）。

## 5. 问题清单

| # | 描述 | 证据 | 严重级别 | 处置 |
|---|------|------|----------|------|
| QA-1 | **【新观察·既有问题，非本 feature 缺陷】`acceptance.sh` 状态清理逻辑与 e1a8738 SQLite 持久化不匹配：连续两轮验收时第二轮必败于步骤 4.3**（直连 greeting 期望 `builtin` 实际 `config_center`）。根因：脚本 :110/:120 仅清 `data/demo.json`（旧写穿文件布局），而 velox-config 自 e1a8738 起持久化于 `data/velox-config.db`，上轮 4.4 热更的模板跨轮残留。**F4 代码无涉**：其 28 文件 diff 未触及 velox-config 存储、demo greeting 逻辑或验收脚本；04 报告 T3 PASS（干净态首跑）仍有效。 | QA 复现链：① `data/velox-config.db` config 表实存上一轮热更行 `demo\|greeting-template\|"你好 {name}！（来自配置中心）"\|1795744707099`（时间戳≈TA 终验轮验收时点）；② QA 清态复跑 **RUN1 PASS（exit 0）**；③ 紧接 **RUN2 同点 FAIL**（无任何代码变更），残留机制确定性复现。仅触碰未跟踪运行数据（`data/` 备份至 /tmp 后原样恢复），`git status` 复核无痕 | 中（影响验收脚本可重复性，不影响 F4 交付与 AC） | **交上游**（velox-config/demo 范围，e1a8738 所有方）：建议脚本清理 SQLite 中验收键（或整库重置），恢复「每轮从 builtin 起步」契约；上游处置前，连跑验收需先清理 `data/velox-config.db*` |
| QA-2 | 【既有·OP-9】`demo_consumer::config::tests::defaults_match_contract` 并行互踩 | QA 复跑全量时命中：并行 FAIL（`left: "0.0.0.0:19999"`，同 bin 兄弟测试进程全局 env 互踩）；单跑过滤 PASS；F4 对 demo-consumer diff 仅 3 文件机械替换（git show 实测） | 低（既有，与 F2/F3 留痕口径一致） | **交上游**（demo 范围），按 OP-9 归属判定不计本 feature 缺陷，如实留痕 |
| QA-3 | 施工补遗：tests.rs 活体夹具 `--exact` 用例名机械适配（`tests::fixture_child`→`log::tests::fixture_child`） | `git show ce84974 -- velox-common/src/log/tests.rs` 实测该行适配；系 libtest `--exact` 需内联用例全路径的机械适配（02 §4.8 枚举遗漏项），已闭环于 ADR 0003 D5 + 04 §7.2-2 + 提交正文；QA 复测 28/28 且用例名与基线逐例一致（含 `fixture_child`/`live_rotation_concurrent`），子进程自举端到端正常 | —（无断言语义变化） | **本 feature 内闭合**，无遗留动作 |
| QA-4 | `velox-common/AGENTS.md` 未跟踪随迁（原 velox-log/AGENTS.md 随 `git mv` 物理迁移，内容未动未提交） | `git status` 实测 untracked；与其余五级 AGENTS.md 同状态 | 低 | **交上游**（元文件体系统一处置）；AC-5 层①按 QA-N1 口径排除，不计残留 |
| QA-5 | ADR 目录两个 0002 撞号（`0002-log-rotation.md` 与 e1a8738 引入的 `0002-config-sqlite-storage.md`） | 02 §4.7-3 已如实记录来源（远程合并带入，非本 feature）；本期新 ADR 已顺延取 0003 | 低 | **交上游**（撞号重编号另行处理），不入本 feature 验收 |

遗留问题盘点汇总：QA-3 本 feature 内闭合；QA-1/QA-2/QA-4/QA-5 均为 F4 范围外既有/元事项，归属与责任方明确（QA-1/QA-2=velox-config/demo 范围上游、QA-4/QA-5=仓库治理上游），**均不阻塞交付**。

## 6. 放行条件清单

结论为**通过**，无放行条件。QA-1（验收脚本连跑残留问题）建议上游尽快处置以恢复验收脚本可重复性，但归属 F4 之前合并引入的既有问题，不构成本 feature 放行缺口。

---

> 验收溯源：AC 判定全部基于本关口独立实测（命令与输出见 §2 各行），工件 SHA 与提交号经 `shasum`/`git` 核对；QA 期间仅写入本报告，`data/` 运行数据按 §5 QA-1 复现链说明备份/恢复，工作树终态与开工时一致（仅未跟踪元文件）。
