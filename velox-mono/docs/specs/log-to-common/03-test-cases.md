# 功能测试案例（v1 定稿）：log-to-common（velox-log 重构为 velox-common）

> 状态：**v1 定稿**——F-TA-D 按 `01-requirements.md` **v2** 冻结 AC（AC-1~AC-8）升级自 v0 草案；架构口径对齐 `02-architecture.md` v1（顶层显式再导出 / `src/log/` 组件布局 / 统一 OP 表）。
> 调研基线：develop @ `638f5eb`（e1a8738「velox-config SQLite 迁移」合并后；v0 基线 `cf75e33` 的 velox-config 行号锚点已刷新，其余锚点不变）。
> 执行轮次约定：本 feature 为结构重构，测试轮含 T0 常规轮与终验轮（TAE/FINAL）；已知 flaky 按 OP-9 协议归属。

---

## 1. 功能点与案例总览（FC-x 案例组）

| 功能点 | 描述（业务视角） | 案例编号 | 对应 AC |
| -------- | ------------------ | ---------- | ---------- |
| FC-1 | **workspace 结构重构本体**：velox-log 不再作为独立 crate 存在（目录与 workspace member 移除）；新目录 `velox-common/` 入驻 workspace，log 以 `src/log/` 组件目录形态迁入；组件化布局为后续公共组件预留扩展位（无空壳占位） | TC-01、TC-02 | AC-1、AC-7 |
| FC-2 | **log 组件能力零回退**：rotate/filter/report/bounded 四能力及测试语义全保留——硬边界轮转（3×200 MiB）、等级链解析、无反馈运维报告、lossy 队列；28 例既有测试随迁且全绿、断言零改动 | TC-03~TC-06 | AC-2、AC-8 |
| FC-3 | **五包接入点切换且运行时行为不变**：五包 import 与初始化改走 `velox_common::` 顶层再导出（含 registry 测试夹具与注释字面）；五个二进制日志行为与重构前完全一致 | TC-07~TC-09 | AC-3 |
| FC-4 | **依赖图与工程卫生**：workspace 依赖 path 更新、Cargo.lock 同步、源码与活文档双形式零残留、四门槛全绿、工作树纪律不破坏 | TC-10~TC-12、TC-16 | AC-4、AC-5、AC-8 |
| FC-5 | **端到端活体验证**：五进程日志隔离落盘、demo acceptance 全链路、既有 flaky 基线归属 | TC-13~TC-14 | AC-8 |
| FC-6 | **mono 文档同步**：ADR 0003 新增 + 0002 注记；活文档不以 velox-log 为现行 crate 名；历史规格按 OP-3 豁免 | TC-15 | AC-6 |

覆盖关系：FC-1~FC-6 共 16 条功能案例（TC-01~TC-16），AC 覆盖矩阵见 §2.1。实现形态判定已由架构定稿（02 §4），v0 的【留白】全部落位。

## 2. 功能案例表（TC-x）

> 列说明：功能点=所属 FC 组；操作=可执行验证动作；预期结果=可观察判定。

| 编号 | 功能点 | 场景 | 操作 | 预期结果 | 优先级 |
| ------ | -------- | ------ | ------ | ---------- | -------- |
| TC-01 | FC-1 | velox-log 独立 crate 退场 | ① 检查根 `Cargo.toml` workspace `members`；② 检查 `velox-log/` 目录是否存在；③ `cargo metadata`/构建树确认无 velox-log 节点 | ① members 不含 `velox-log`、含 `velox-common`；② `velox-log/` 目录不复存在；③ 依赖图中 velox-log 消失、velox-common 为 path 成员 | P0 |
| TC-02 | FC-1 | velox-common 组件化布局与扩展位 | ① 检查 `velox-common/` 布局：`src/lib.rs` + `src/log/{mod,rotate,filter,report,bounded,tests}.rs`；② 检查 `src/lib.rs`：`pub mod log;` + 显式顶层再导出清单（7 API + 4 常量，非 glob）；③ 审视新增平级组件（假想 `src/<component>/mod.rs`）所需改动面 | ① 布局与 02 §4.1 一致；② 内部模块名（bounded/filter/report/rotate）不出现在顶层导出面（可见性未扩大）；③ 新增组件仅需 lib.rs 一行 `pub mod` + 新目录，不改动 `log/` 内部与五包接入；仓库无空壳占位组件/仪式性空目录 | P1 |
| TC-03 | FC-2 | 28 例既有日志测试随迁全绿 | ① 定位随迁资产 `velox-common/src/log/tests.rs`；② `cargo test -p velox-common` 执行；③ 28 例用例名与基线清单（§3.4）逐一比对 | ① 测试资产完整随迁、无遗失；② 28/28 通过；③ 用例集合与基线一致：仅允许 import 路径机械适配（`crate::X` → `crate::log::X` 等价形式），断言语句/夹具逻辑/用例名零改动（OP-7 边界） | P0 |
| TC-04 | FC-2 | 轮转硬边界语义不回退 | 以注入小阈值（`RotationLimits`）复跑轮转/保留用例：边界轮转、含活跃共 3 份、单文件硬字节上界（0 超限容差）、超长单事件截断（R=min(M,64 KiB)）、旧超限文件启动规范化收敛 | 与 addlog 基线行为逐项一致：轮转触发点、文件数恒 ≤3、逻辑长度恒 ≤M、截断标记 ` [truncated]`、启动收敛不失败（对齐 addlog TC-04/05/03/07 语义） | P0 |
| TC-05 | FC-2 | 等级链解析语义不回退 | 以 EnvInputs 注入复跑等级链用例：优先级表（RUST_LOG > `VELOX_*__LOG__LEVEL` > 文件显式 > warn）、高层合法覆盖低层非法、空串回落、非法值 fail-fast（错误含实际值与准确来源）、off 级别 | 与 addlog 基线逐项一致（对齐 addlog TC-11~TC-16 语义），含来源绑定记录（Default/File 绝对路径/env 具体变量名），生效来源不冒充 | P0 |
| TC-06 | FC-2 | 运维报告与有界队列语义不回退 | 复跑 report/bounded 用例：轮转/删除/截断/IO 事件 stderr 直达且不回流日志、按类别限频、队列满丢弃计数外显（无背压反压）、生产者停止后无反馈、guard drop 有界等待预算；并核对报告行前缀仍为 `component=velox-log`（OP-5 保留） | 与 addlog 基线逐项一致（对齐 addlog TC-24/25 及报告组语义）；无反馈原则保持；行为字符串不漂移 | P1 |
| TC-07 | FC-3 | 五包接入点切换（双形式零残留） | ① `grep -rn "velox-log\|velox_log" --include="*.rs" velox-config/src velox-registry/src velox-registry/tests velox-mesh/src velox-demo`（双形式，与冻结 AC-3 一致）；② 逐包检查 Cargo.toml 依赖项；③ `cargo build --workspace` | ① 源码与测试代码零 `velox-log`/`velox_log` 残留——use/init 调用改为 `velox_common::…`，五包 config.rs 注释字面更新为 velox-common log 组件口径（含 `velox-config/src/config.rs:119` 等五处，行号见 §3.2）；② 五包依赖项指向 `velox-common.workspace = true`；③ 编译零错误零警告 | P0 |
| TC-08 | FC-3 | 五二进制运行时日志行为不变 | 分别启动五个二进制（默认配置与 env 覆盖各一轮抽查）：断言落盘路径/文件名、等级链行为、`VELOX_*__LOG__DIR`/`__LOG__LEVEL` 覆盖 | ① 落盘 `logs/<包名>.log`：`velox-mesh.log`/`velox-config.log`/`velox-registry.log`/`demo-provider.log`/`demo-consumer.log`（**文件名五份不变**——stem 取自各二进制包名，共享库更名不影响）；② 等级链/env 覆盖行为与重构前一致；③ 五包 prefix（CONFIG/REGISTRY/MESH/PROVIDER/CONSUMER）解析行为不变 | P0 |
| TC-09 | FC-3 | registry 集成测试夹具随迁适配 | ① 检查 `velox-registry/tests/common/mod.rs:39-40` 对 `velox_common::LogConfig::default()`/`velox_common::ResolvedLevel::default()` 的引用；② 跑 registry 集成套件（`cargo test -p velox-registry`） | ① 夹具改用顶层再导出路径；② registry 集成套件全绿，无因接入切换引入的失败 | P1 |
| TC-10 | FC-4 | workspace 依赖图一致性 | ① 根 `Cargo.toml`：members 与 `[workspace.dependencies]` path 更新；② `grep -n '"velox-log"' Cargo.lock`（应清零）与 velox-common 条目核对；③ `cargo build --workspace --locked` | ① 依赖表更新且统一走 workspace 引用（无散落版本）；② Cargo.lock 六处旧条目清零、velox-common 条目就位且五包依赖列表同步；③ `--locked` 构建通过 | P0 |
| TC-11 | FC-4 | 源码与活文档零残留（分层） | `grep -rn "velox-log\|velox_log"` 分层扫描：① 源码与 Cargo.toml（含 velox-common 自身）；② 活文档（adr/architecture.md/development.md/subsystems.md/根 README）；③ 历史规格（specs/addlog、instance-concurrency-limit/04/05）；④ 行为字符串（`component=velox-log`、线程名） | ①② 双形式零残留（命中点全部更新）；③ 按 OP-3 原样保留、不计残留；④ 按 OP-5 保留原值、不计残留（若 GATE2 改判则同步全部锚点并更新行为测试） | P0 |
| TC-12 | FC-4 | CI 四门槛全绿 | ① `cargo fmt --all --check`；② `cargo clippy --workspace --all-targets -- -D warnings`；③ `cargo build --workspace`；④ `cargo test --workspace --no-fail-fast`（本机 cargo 1.97 默认 fail-fast，全量口径必须显式加） | 四命令全部通过；`scripts/test.sh` 本期不改（OP-8 建议不纳入，直跑命令留痕） | P0 |
| TC-13 | FC-5 | 五进程日志隔离与落盘（活体） | 从仓库根并行启动五服务（core 三件套经 run.sh + demo 两裸进程），各触发 ≥1 条可归属事件，清点 `logs/` 并抽查内容归属 | 五份实名日志独立存在、内容与进程对应、无串写交错、无多余副本（对齐 addlog TC-01/TC-02 手段） | P1 |
| TC-14 | FC-5 | demo acceptance 全链路（活体 e2e） | `bash velox-demo/scripts/acceptance.sh`（前置：7 端口空闲、curl/jq 在位）；执行前后各跑一次 `cargo test -p demo-consumer defaults_match_contract` 记录 flaky 基线状态（OP-9 双向预检） | ① acceptance 全链路 PASS（健康检查→注册发现→热更→mesh 转发→扩容 LB→宕机剔除→优雅注销）；② 五服务日志落盘正常（脚本已依赖 `logs/<bin>.log` 实名机制）；③ `defaults_match_contract` 若命中 flaky，对照预检基线判定归属（demo 既有问题不计本 feature 缺陷） | P1 |
| TC-15 | FC-6 | mono 活文档引用同步 | 检查：① `docs/adr/0003-log-to-common.md` 新增就位；② `docs/adr/0002-log-rotation.md` 顶部注记（正文不改写）；③ `docs/subsystems.md:61/113/173`（三处「子系统日志（addlog）」注释，行号为 e1a8738 合并后）；④ `docs/development.md:67`；⑤ `docs/architecture.md` 与根 `README.md` | ① 0003 记录结构重构决策并含统一 OP 裁决引用；② 0002 注记指向 0003、正文原样；③④ 无 velox-log 字面（addlog 术语按 OP-6 不动），其描述行为经核对仍准确；⑤ 维持零旧名引用 | P1 |
| TC-16 | FC-4 | 工作树纪律 | `git status` 与提交 diff 文件清单核对：① 提交 diff 不含 `velox-config/src/limit.rs`（v0 时在途的 rustfmt 改动已随 e1a8738 合并消解，本 feature 仍不得触碰该文件）；② 未跟踪项 `_pipeline-state.md`、`logs/`、`data/`、`velox-mono/docs/brd/` 不入库不被触碰 | ① diff 文件清单不含纪律文件；② 四类未跟踪内容状态不变（验收时仅状态核对，不做清理动作） | P2 |

### 2.1 AC 覆盖矩阵（冻结 AC-1~AC-8 ↔ TC）

| AC | 判定要点（01 v2 原文口径） | 覆盖 TC | 覆盖方式 |
|---|---|---|---|
| AC-1 | velox-log 退场、velox-common 入驻（members/目录/依赖图） | TC-01 | 直接判定（三步命令） |
| AC-2 | API 面（7 项含 LevelSource + 4 常量）等价、28/28 随迁、可见性未扩大/收窄 | TC-02、TC-03、TC-04~TC-06 | TC-02 判可见性与导出面；TC-03 判 28/28 与用例对账；TC-04~06 判语义不回退 |
| AC-3 | 五包双形式零残留（含测试资产与注释字面）、依赖声明、编译 | TC-07、TC-09 | TC-07 直接判定；TC-09 补测试资产深度 |
| AC-4 | lock 六处清零 + `--locked` 通过 | TC-10 | 直接判定 |
| AC-5 | 分层清零（层①②零、层③④按 OP-3/OP-5 豁免） | TC-11 | 直接判定（分层扫描） |
| AC-6 | 活文档同步（ADR 0003+0002 注记、其余维持零旧名） | TC-15 | 直接判定（五点核对） |
| AC-7 | 扩展位结构性预留、无空壳占位 | TC-02 | TC-02③ 假想组件改动面审视 |
| AC-8 | 五门槛全绿 + 28/28 + 提交 diff 纪律核对 | TC-12、TC-03、TC-13、TC-14、TC-16 | TC-12 四门槛；TC-03 28/28；TC-13/14 活体链路；TC-16 diff 纪律 |

**覆盖完整性自检**：AC-1~AC-8 每条至少一个 TC 直接判定；TC-01~TC-16 每条映射回 ≥1 个 AC；无 AC 缺口、无孤儿 TC。

---

## 3. 测试基建侦察笔记（框架、命令、夹具、e2e 手段）

### 3.1 重构对象：velox-log crate 现状（`638f5eb`）

- 位置 `velox-log/`，workspace path member；`src/` 六文件共 3346 行：`lib.rs`(295，`#[cfg(test)] mod tests;` 于 21-22 行) / `rotate.rs`(672) / `filter.rs`(242) / `report.rs`(370) / `bounded.rs`(113) / `tests.rs`(1654)。
- 公共 API 面（五包实际消费）：`LogConfig`、`ResolvedLevel`（含 `filter()`/`source_display()`，关联枚举 `LevelSource`）、`resolve_level(&LogConfig, Option<&Path>, prefix)`、`absolutize(&Path)`、`init(crate_name, &LogConfig, &ResolvedLevel) -> LogGuard`；常量 `MAX_FILE_BYTES`(200 MiB)/`KEEP_FILES`(3)/`MAX_EVENT_BYTES`(64 KiB)/`QUEUE_EVENTS`(1024)；内部模块 `bounded`/`filter`/`report`/`rotate` 为 pub mod。
- 依赖：tracing、tracing-subscriber、tracing-appender(=0.2.4)、serde、anyhow——均为 workspace 统一版本。重构后这些依赖归属 velox-common。
- 五包等级链 prefix 均为各包专有（CONFIG/REGISTRY/MESH/PROVIDER/CONSUMER），由各包 config.rs 传入，与共享库 crate 名解耦——共享库更名不触及该机制。
- e1a8738 合并未触及 velox-log 与其余四包 log 接入；仅 velox-config 代码与 docs 行号刷新（§3.2/§3.7 已按 `638f5eb` 更新）。

### 3.2 五包接入点清单（TAE 逐点核对依据；行号 @ `638f5eb`）

| 包 | 依赖声明 | import / 调用点 | init 调用 | 注释字面（连字符） |
| ---- | ---------- | ------------------ | ----------- | ------------------ |
| velox-config | Cargo.toml:11 | src/config.rs:4,119,124-125（prefix `CONFIG`） | src/main.rs:36 | config.rs:119 |
| velox-registry | Cargo.toml:11 | src/config.rs:10,129,134-135（prefix `REGISTRY`）；**tests/common/mod.rs:39-40**（测试夹具） | src/lib.rs:94 | config.rs:129 |
| velox-mesh | Cargo.toml:11 | src/config.rs:4,103,108-109（prefix `MESH`） | src/main.rs:43 | config.rs:103 |
| velox-demo/provider | Cargo.toml:11 | src/config.rs:7,132,137-138（prefix `PROVIDER`） | src/main.rs:38 | config.rs:132 |
| velox-demo/consumer | Cargo.toml:11 | src/config.rs:7,127,132-133（prefix `CONSUMER`） | src/main.rs:39 | config.rs:127 |
| 根 Cargo.toml | members:9 + `[workspace.dependencies]`:26 velox-log path | — | — | — |

注意：① registry 是唯一在**测试代码**中直接引用 velox_log 的包（tests/common/mod.rs 夹具构造），接入切换必须覆盖测试资产，不能只改 src；② velox-config 行号系 e1a8738 合并后刷新（原 101/106-107/35 → 119/124-125/36），其余四包锚点未变。

### 3.3 测试框架与命令

- 框架：Rust 内建 `#[test]`；velox-log 测试集中 crate 内 `src/tests.rs`（28 例 `#[test]`，无 async 测试）；重构后口径 `cargo test -p velox-common`。
- CI 门槛：`scripts/test.sh` = fmt + clippy(--workspace --all-targets -D warnings) + build + test（51 行 `cargo test --workspace`，无 `--no-fail-fast`）；另有 `--lint/--fast/--unit` 降级模式。**本期不改该脚本**（OP-8），全量回归直跑命令并留痕。
- 基线命令（01 v2 NFR-2 冻结口径）：
  - `cargo build --workspace`
  - `cargo test --workspace --no-fail-fast`（**本机 cargo 1.97 默认 fail-fast，全量口径必须显式加**）
  - `cargo fmt --all --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `bash velox-demo/scripts/acceptance.sh`
- 执行口径建议：T0 用 `cargo test --workspace --no-fail-fast` 一把拿全量；分 crate 快筛用 `cargo test -p velox-common`。

### 3.4 28 例既有测试基线清单（随迁完整性比对依据）

`production_constants_and_injection`、`logconfig_raw_conversion_records_presence`、`level_chain_priority_table`、`level_chain_edge_cases`、`strict_syntax_whitelist`、`writer_rotates_and_caps_file_count`、`writer_exact_fill_rotates_on_next_record`、`writer_retention_removes_oldest`、`restart_appends_history_preserved`、`init_normalizes_oversize_and_legacy_copies`、`oversize_record_truncated_within_cap`、`identity_check_reopens_after_unlink`、`fault_remove_oldest_retries_same_step`、`fault_move_one_retries_without_double_shift`、`fault_open_failure_recovers_via_open_fresh`、`fault_write_error_keeps_prefix_and_reopens`、`fault_short_write_continues_within_record`、`fault_write_zero_transitions_reopen`、`fault_interrupted_retry_budget_then_reopen`、`fault_flush_failure_reopens_no_rollback`、`reopen_truncates_oversize_path`、`full_chain_event_cap_and_rotation_via_dispatch`、`queue_full_drops_counted_no_backpressure`、`no_feedback_after_producers_stop`、`guard_drop_returns_within_budget_when_worker_blocked`、`std_report_sink_rate_limits_by_category`、`fixture_child`、`live_rotation_concurrent`（28 例）。

### 3.5 夹具与可复用资产

- **FaultFs/FaultController**（tests.rs 内建）：按 op×调用序号注入 IO 故障（remove/rename/open/write/flush/metadata/set_len），含读关门/写关门并发门——故障语义用例核心夹具，随迁不可丢；依赖 `rotate::FileOps` 等 `pub(crate)` 条目，**故测试必须留 crate 内**（架构 §4.4 硬约束）。
- **TestReportSink**：报告事件收集 sink，report 语义断言用。
- **临时目录夹具**：TempLogDir 带 drop 清理。
- **活体子进程自举夹具**：`current_exe()` 自举 + `VELOX_LOG_FIXTURE=1` 环境门（`fixture_child`/`live_rotation_concurrent`），真实 subscriber + NonBlocking + TCP 负载的并发轮转活体验证——该环境门机制与 crate 名解耦，重构后行为不变。
- **registry tests/common/mod.rs**：跨包测试夹具直接构造 `velox_log::LogConfig::default()`——接入切换的测试侧触点（TC-09）。
- **addlog 基线资产**：`docs/specs/addlog/03-test-cases.md`（TC-01~TC-25 v1 定稿）与 `04-test-report.md`——本 feature 行为零回退判定的语义参照，可复用其操作步骤设计（不直接复用编号）。

### 3.6 e2e 手段

- `velox-demo/scripts/acceptance.sh`：host 模式全链路（健康检查×6 → 注册/发现 → 直连 → 配置热更 → mesh 转发一致 → 扩容轮询 LB → SIGKILL 剔除 → SIGTERM 注销）；固定端口 8100/8101/8200/8300/9000/9001/9100；依赖 curl/jq；脚本自身已依赖「进程自身写 `logs/<bin>.log`」机制（步骤 4.6 显式清理 demo-provider-2 旧日志副本）——本 feature 不得破坏该契约；脚本无 velox-log 字面（`VELOX_LOG_DIR` 为脚本自设变量），应零修改 PASS。
- `velox-registry/tests/registry-e2e.sh`、`registry-perf.sh`：registry 专项脚本，本 feature 无关但全量回归时在 workspace 范围内。
- `scripts/run.sh` / `build.sh` / `common.sh`：core 三件套启停与构建；`scripts/README.md` 有 `RUST_LOG` 使用文档——文档同步核对点之一。

### 3.7 mono 文档引用点盘点（TC-15 核对清单；行号 @ `638f5eb`）

- 活文档：`docs/adr/0002-log-rotation.md`（velox-log 字面 6 处：行 1/18/41/46/57/58——标题、D1 决策、依赖配置示例、cargo tree 证据）；`docs/subsystems.md` :61/:113/:173（三处「子系统日志（addlog）」配置注释，addlog 术语，111→113、171→173 系 e1a8738 插入 SQLite 内容所致）；`docs/development.md:67`（「addlog，ADR-0002」机制描述）。
- 历史规格：`docs/specs/addlog/01~05`（62 处）、`docs/specs/instance-concurrency-limit/04/05` 内 velox-log 引用——历史交付记录，处置口径见 OP-3。
- `architecture.md`、根 `README.md`：未发现 velox-log 字面引用（已核对，含合并后复核）。
- ADR 目录注意：现存两个 0002（`0002-log-rotation.md` / e1a8738 引入的 `0002-config-sqlite-storage.md`）——**撞号系远程合并带入，非本 feature 引入**；本期新增 ADR 顺延取 0003，撞号重编号为遗留事项交上游。

### 3.8 已知风险与既有问题（非本 feature）

- **既有 flaky**：`velox-demo/consumer/src/config.rs::defaults_match_contract`（env 全局状态互踩类，demo 范围既有；`638f5eb` 本机实测并行跑高概率失败、单跑通过）——执行轮按 OP-9 双向基线预检，命中时对照归属，不计本 feature 缺陷。
- **fail-fast 陷阱**：本机 cargo 1.97 `cargo test --workspace` 默认 fail-fast，首个失败 crate 会截断全量口径——全量回归必须 `--no-fail-fast`。
- ~~velox-config/src/limit.rs 既有未暂存改动（rustfmt）~~：**已消解**——该改动随 e1a8738 合并落库（形态一致，stash 已确认冗余并清理）；本 feature 提交 diff 仍不得含该文件（TC-16）。
- 未跟踪内容不入库不触碰：`_pipeline-state.md`、`logs/`、`data/`、`velox-mono/docs/brd/`。

---

## 4. 开放问题（统一 OP 表，OP-1~OP-9）

> 编号合并说明：v0 原用 OP-1~OP-7，与 01 的 OP-1~OP-6 在 5/6 撞号。F-TA-D 统一如下：**OP-1~OP-4 两文同义直接沿用；01 的 OP-5（行为字符串）/OP-6（addlog 术语）保持原号；v0 的 OP-5/OP-6/OP-7 顺延重编为 OP-7/OP-8/OP-9**（文中引用已全部改写）。终裁归 F-GATE2；02-architecture.md §9 已附同表建议。

| 统一编号 | 议题 | 建议默认（来源） | 影响 TC |
| ------ | ------ | ------------------ | -------- |
| OP-1 | 五包接入形态：顶层再导出 vs 组件路径 | 顶层显式再导出（01/02 §4.2） | TC-02/07/09 |
| OP-2 | 是否保留薄再导出壳 crate | 完全移除（01/02） | TC-01/11 |
| OP-3 | 历史规格是否回溯修订 | 原样保留，不计残留（01/02） | TC-11/15 |
| OP-4 | ADR-0002 处置方式 | 新增 ADR 0003 + 0002 顶部注记，正文不改写（01/02） | TC-15 |
| OP-5 | 行为字符串 `component=velox-log`/线程名是否随改名 | 保留原值（01）；**GATE2 v1 终裁采纳**——层④豁免清单扩至三处（新增 report.rs:7 行格式 doc 描述，同体豁免；详见 02 v2 §4.8 表二） | TC-06/11 |
| OP-6 | addlog 历史术语（subsystems/development）是否统一 | 不动，仅核对描述准确性（01） | TC-15 |
| OP-7 | 测试组织与适配边界（原 v0 OP-5） | 整体随迁 crate 内；仅 import 路径机械适配；`-p velox-common` 口径（02 §4.4） | TC-03 |
| OP-8 | `scripts/test.sh` test 阶段加 `--no-fail-fast`（原 v0 OP-6） | **不纳入本期**，直跑命令留痕；脚本微调另行处理（02 §9） | TC-12 |
| OP-9 | flaky `defaults_match_contract` 基线协议（原 v0 OP-7） | 双向基线预检 + 命中归属判定，不阻断本 feature 结论（02 §6） | TC-14 |
