# 架构评审：log-to-common（F-GATE2）

> 工序：F-GATE2（架构评审关口，join F-AA + F-TA-D），QA 执行，v1 首轮（返工预算 0/2 → 本轮启用第 1 次返工请求）。
> 评审对象：`02-architecture.md` **v1**（196 行，SHA256 前 16 位 `7695541a8df18687`，工作树现状，未入库属已知口径）；交叉对象：`03-test-cases.md` **v1 定稿**（16 TC，§4 统一 OP-1~9，工作树现状）；需求基线：`01-requirements.md` **v2**（227 行，SHA `161566e203fc795a`，develop @ `638f5eb`，已入库）。
> 代码基线：develop @ `da16281`（HEAD，含合并点 `638f5eb`）。
> 评审方式：文档逐条评审 + 仓库只读抽查实证（仅本评审文件一次写入，不做任何 git 提交/暂存，不动需求与用例文档）。
> CLI 路由：CLI_SELECTED=pi，本会话原生执行评审本职工作（无外部 CLI 调用、无 subagent 派发）。
> 独立性声明：02 v1 与 03 v1 由先前 QA 会话代执行 AA/TA-D 产出；本关口为全新会话独立评审，以下全部结论以本关口只读实测为准，不因产出者身份放松标准。

## 1. 评审结论

**REWORK（驳回返工，第 1/2 轮）**。

理由：02 整体质量高——九节结构完整，现状分析的行号级声明经只读抽查**数十处全部精确吻合**（六文件行数、lock 六处、五包触点、行为字符串、注入式设计、API 面、e1a8738 影响评估均属实），FR/AC 映射完备，§7 六条备选取舍技术全部站得住，OP-1~9 统一表逐条有处置；但存在两处**可实施性/自洽性缺陷**：① §3「唯一 diff 面」枚举与 §4.3「mod.rs 其余内容逐字节不变」的承诺与编译事实矛盾——`log/mod.rs:34-36` 三处与 `rotate.rs:18-19` 的 `crate::` 跨模块引用在组件化迁移后**必然编译失败**，必须适配，但适配面枚举遗漏了它们（只列了 tests.rs）；② 01 FR-5 层①「velox-common/ 零残留」口径下，源内另有 **6 处 velox-log 字面**（rotate.rs:205/211、report.rs:7、tests.rs:1/36/1202）在 02 的适配面与层④豁免清单中**均无归属**——按「逐字节不变/夹具零改动」执行则 AC-5① 层 grep 必命中未分类残留，按层①清零执行则违反零改动承诺，DA 将被迫自行做归属决策。两点都落在本架构核心承诺（「DA 拿到后不需要再做架构决策」「纯结构重构、逐字节不变」）上，须补正后复审。

## 2. 逐项检查结果（按本关口任务六项）

### 2.1 设计覆盖与可实施性

**结论：FR-1~FR-7 设计覆盖完整；「DA 拿到后不需要再做架构决策」不成立（两处缺陷，见 §3 QA-G2-1/QA-G2-2）。**

| 需求项 | 02 承接 | 覆盖判定 | 证据 |
|---|---|---|---|
| FR-1 结构重构本体 | §3 三步、§4.1 布局、§4.6 接线 | ✅ | 目录迁移 `git mv` 序列明确；members/依赖表/lock 同提交闭环 |
| FR-2 能力无损迁移 | §4.2 crate 根 + 再导出清单（11 项）、§4.3 mod.rs 适配、§4.4 测试随迁 | ✅ 主体 / ⚠️ 适配面枚举不全 | 再导出 11 项与实测公开面逐一吻合（见 2.2）；mod.rs/rotate.rs import 适配遗漏（QA-G2-1） |
| FR-3 五包切换 | §4.5 全表（5 Cargo.toml + use/调用/init/registry 测试夹具/5 注释字面 + 明确不动清单） | ✅ | 触点行号与实测逐一命中（见 2.2）；「明确不动」四项防误改 |
| FR-4 lock 一致性 | §4.6 lock 同提交 + `--locked` 证明 | ✅ | 与 AC-4 判定命令闭环 |
| FR-5 分层清零 | §4.7 + §5 步骤 7 分层 grep | ⚠️ | 层②③④处置明确，但 velox-common/ 内 6 处字面无归属（QA-G2-2） |
| FR-6 活文档同步 | §4.7 六点（ADR 0003 新增 + 0002 注记 + 撞号如实记录 + OP-6 核对面） | ✅ | 0002 撞号实测属实（adr/ 下两个 0002 文件并存）；architecture/根 README/velox-mono/README 零旧名实测相符 |
| FR-7 扩展位 | §4.1 组件化布局 + 禁空壳声明 + 新增组件改动面论证 | ✅ | 「lib.rs 一行 pub mod + 新目录，不动 log/ 内部与五包接入」逻辑成立（log 对外面由 log/mod.rs pub 项 + 顶层显式再导出构成，新组件不触碰二者） |

模块布局、迁移步骤、接线方式、命名口径均已定案——**除 QA-G2-1 的 import 适配面与 QA-G2-2 的字面归属外**，DA 无需再做架构决策。

### 2.2 与代码库现状匹配（只读抽查 @ develop `da16281`）

**结论：全部精确吻合，仅 QA-G2-1/QA-G2-2 揭示的「枚举遗漏」类问题（非锚点错误）。**

| 02 声明 | 实测 | 判定 |
|---|---|---|
| velox-log/src 六文件 3346 行（lib.rs 295 / rotate.rs 672 / filter.rs 242 / report.rs 370 / bounded.rs 113 / tests.rs 1654） | `wc -l` 逐一精确一致 | ✅ |
| `#[cfg(test)] mod tests;` 于 lib.rs:21-22 | 行 21/22 命中 | ✅ |
| `pub mod bounded/filter/report/rotate` 于 lib.rs:16-19 | 逐一命中 | ✅ |
| 对外消费面 7 项 API + 4 常量（LevelSource lib.rs:93、filter():122、source_display():126、absolutize:136、resolve_level:149、LogGuard:219、init:266、LogConfig:54、常量 39/41/43/45） | 逐一命中 | ✅ |
| 五包 `Cargo.toml:11` `velox-log.workspace = true` | 五包逐一命中 | ✅ |
| 全部 velox_log:: 触点（config.rs:4,124-125/main.rs:36；registry config.rs:10,134-135/lib.rs:94/tests/common/mod.rs:39-40；mesh config.rs:4,108-109/main.rs:43；provider config.rs:7,137-138/main.rs:38；consumer config.rs:7,132-133/main.rs:39） | 21 行逐一命中，无多余触点 | ✅ |
| 五处连字符注释字面（config.rs:119、registry:129、mesh:103、provider:132、consumer:127） | 逐一命中 | ✅ |
| 根 Cargo.toml:9 members / :26 path 依赖 | 命中 | ✅ |
| Cargo.lock 六处（181/200/1626/1630/1656/1674） | grep 逐一命中；velox-common 现不存在（exit=1） | ✅ |
| e1a8738 触及 velox-config 代码与 docs（subsystems.md、新 0002-config-sqlite-storage），未触及 velox-log 与其余四包 | `git show e1a8738 --stat`：14 文件全部落在该范围；含 velox-config/src/limit.rs（01 v2「已随合并消解」口径与实测一致） | ✅ |
| subsystems.md:61/113/173 三处 addlog 注释；development.md:67 | 命中 | ✅ |
| adr/0002-log-rotation.md 六处字面（1/18/41/46/57/58） | 逐一命中 | ✅ |
| 行为字符串锚点（report.rs:291 `component=velox-log`、lib.rs:187 `thread_name("velox-log")`） | 命中 | ✅ |
| 注入式测试设计（filter.rs EnvInputs:23、tests.rs:124 FaultFs、report.rs:319 TestReportSink、rotate.rs:45 `injected`） | 逐一命中；RotationLimits 为 pub(crate)（rotate.rs:28） | ✅ |
| velox-log/Cargo.toml 依赖面 tracing/tracing-subscriber/tracing-appender/serde/anyhow + workspace 元数据继承 | 实测相符（NFR-4 零新增成立） | ✅ |
| scripts/test.sh:51 `cargo test --workspace`（无 --no-fail-fast） | 命中（OP-8「不纳入本期」的现状依据成立） | ✅ |
| scripts/test.sh:51 `cargo test --workspace`（无 --no-fail-fast） | 命中（OP-8「不纳入本期」的现状依据成立） | ✅ |
| 本机 cargo 1.97（fail-fast 口径依据） | cargo 1.97.1 | ✅ |

**QA-G2-1 证据（适配面遗漏）**：

```text
velox-log/src/lib.rs:34  use crate::bounded::BoundedMakeWriter;          # 迁移后 crate::bounded 不存在 → 编译失败
velox-log/src/lib.rs:35  use crate::report::{ReportSink, StdReportSink};  # 同上
velox-log/src/lib.rs:36  use crate::rotate::{LogPaths, QueueDropState, RotationLimits, SizeRotatingWriter, StdFs};  # 同上
velox-log/src/rotate.rs:18  use crate::report::{ReportEvent, ReportSink};             # 失效
velox-log/src/rotate.rs:19  use crate::{bounded::cap_with_marker, MAX_EVENT_BYTES};   # bounded 部分失效（常量部分经顶层再导出恰好可保留）
# report.rs / bounded.rs 无 crate:: 引用（grep 零命中）→ 无适配点
# filter.rs:16 use crate::{LevelSource, LogConfig, ResolvedLevel} → 经顶层再导出恰好可保留
# tests.rs:19-23 五条 use 的模块路径部分全部须改；tests.rs:22 的 build_dispatch/BuildOptions 为 pub(crate)
#   （lib.rs:161/173 实测），不在顶层再导出清单，必须改走 crate::log:: 路径
```

02 §3 称「适配（唯一 diff 面）：组件根自述文本新口径、**tests.rs** import 路径机械适配、新建 crate 根 lib.rs」——遗漏 mod.rs 与 rotate.rs 的 import 适配；§4.3 称 mod.rs「其余内容（含 `#[cfg(test)] mod tests;`、常量、API、init 逻辑）**逐字节不变**」——与上列 34-36 行必改直接矛盾。同文 §3 零回退机制句「能力实现文件除 import 路径外逐字节不变」反而自洽地承认了 rotate.rs 的 import 改动——文档内部前后不一。

**QA-G2-2 证据（源内旧名字面无归属）**：01 FR-5 层④豁免清单仅列 report.rs:291 与 lib.rs:187 两处；实测 velox-log 源内 velox-log/velox_log 字面全集为 11 处，其中 **6 处既不在 02 适配面也不在层④清单**：

```text
velox-log/src/rotate.rs:205  panic!("velox-log 仅支持 Unix 平台（NFR-7）")            # #[cfg(not(unix))] 路径
velox-log/src/rotate.rs:211  compile_error!("velox-log 仅支持 Unix 平台（…）")        # 非 Unix 编译期拒绝
velox-log/src/report.rs:7    //! 行格式 `component=velox-log …`…                     # 291 行格式的 doc 描述
velox-log/src/tests.rs:1     //! velox-log 测试（架构 §6，G2-6 定案接口）。           # 自述文本
velox-log/src/tests.rs:36    let p = base.join(format!("velox-log-test-{tag}-…"));    # 测试临时目录前缀
velox-log/src/tests.rs:1202  let dir = …"/tmp/velox-log-rate-test";                   # 测试临时目录
```

无任何测试断言依赖这 6 处字符串（tests.rs 内该字面仅此 3 行，无 assert/expect 引用）；rotate.rs:205/211 在 Unix 构建下不参与编译/不执行。归属判定本身无争议（见 §4 修改清单），但 02 未写 → 与「夹具逻辑零改动」「能力文件逐字节不变」+「AC-5① 零残留」构成 DA 无法自行消解的指令矛盾。

### 2.3 备选方案取舍（§7）

**结论：通过，六条取舍技术全部站得住。**

- B 平铺 `src/`：无法表达组件边界，新增组件顶层污染——成立；
- C shim：违反意图原文「velox-log 不再作为独立 crate 存在」（01 §6.4/OP-2），workspace 内部库无外部消费者（全仓 grep 证实 velox_log 消费面仅五包）——成立；
- D glob 再导出：`pub use log::*` 会把模块名 bounded/filter/report/rotate 泄漏到顶层路径——技术判断正确（与 §4.2 显式清单互证）；
- E workspace `tests/`：集成测试是独立 crate，看不到 `pub(crate)` 条目（FileOps/FaultFs 注入链实测 pub(crate)）——技术判断正确；
- F `pub(in crate::log)` 收敛延后：避免无行为收益的机械 diff，留待多组件落地 + ADR——权衡合理（与 §4.2 可见性注记一致）。

### 2.4 可测性交叉检查（本关口必做）

**结论：16 TC 中 14 条在架构方案下可执行、断言可落地；TC-11 与 TC-03 受 QA-G2-1/QA-G2-2 影响存在判定歧义，修订后即可执行。OP-1~9 统一表在 02 §9 逐条有处置；QA-3 本关口仲裁闭环（见 §5）。**

| TC 组 | 可测性判定 | 依据 |
|---|---|---|
| TC-01（退场判定） | ✅ | §4.1/§4.6 下三步命令（members/ls/metadata）均可执行 |
| TC-02（布局与扩展位） | ✅ | §4.1 布局 + §4.2 lib.rs 全文给定；内部模块名不出现在顶层导出面可静态判定 |
| TC-03（28/28 随迁对账） | ✅（修订后） | §4.4 crate 内随迁 + `cargo test -p velox-common` 口径可行；03 §3.4 的 28 例名抽查 8 例全部实存（production_constants_and_injection / level_chain_priority_table / fault_move_one_retries_without_double_shift / live_rotation_concurrent / guard_drop_returns_within_budget_when_worker_blocked / std_report_sink_rate_limits_by_category / queue_full_drops_counted_no_backpressure / oversize_record_truncated_within_cap，各 grep 命中 1）。⚠️ 「仅 import 机械适配」边界须按 QA-G2-2 修订（tests.rs:1 自述与 36/1202 夹具字面的处置写清），否则「零改动」断言与残留清零互相矛盾 |
| TC-04~06（语义不回退） | ✅ | 注入式设计四件套随迁且保持 crate 内（pub(crate) 可达性不变）；注入阈值/EnvInputs/TestReportSink 全部可用；OP-5 保留 → TC-06 前缀断言可执行 |
| TC-07（双形式零残留） | ✅（修订后） | 命令面与冻结 AC-3 一致；五包触点清零后可过；velox-common/ 内字面归属须按 QA-G2-2 写明 |
| TC-08（五二进制运行行为） | ✅ | §4.5「明确不动」保住 CARGO_PKG_NAME stem 与 env 契约 → 文件名五份不变可判定 |
| TC-09（registry 夹具） | ✅ | §4.5 表显式含 tests/common/mod.rs:39-40 两行 |
| TC-10（lock 一致） | ✅ | §4.6 与 AC-4 判定命令一致 |
| TC-11（分层残留） | ⚠️（修订后 ✅） | 分层扫描命令可执行，但 velox-common/ 内 6 处字面的层归属未定 → 判定歧义，QA-G2-2 修订后消除 |
| TC-12（四门槛） | ✅ | `--no-fail-fast` 口径 02 §6 与 03 TC-12 一致；scripts/test.sh 不改（OP-8）与 NFR-2「零修改」自洽 |
| TC-13/14（活体 + acceptance） | ✅ | 五进程实名落盘契约不受重构影响（stem 不变）；acceptance.sh 零旧名实测；OP-9 双向预检写入 TC-14 |
| TC-15（mono 文档） | ✅ | §4.7 六点全覆盖 TC-15 五个核对面；ADR 0003 为正式产出项（§4.7-1/§5-8） |
| TC-16（工作树纪律） | ✅ | §5 步骤 9 与 AC-8 一致 |

OP-1~9 处置核对：02 §9 表逐条给出「本架构建议 + 终裁 GATE2」，且与正文锚点（§4.2/§4.1/§4.7-6/§4.7-2/§4.6/§4.7-4/§4.4/§9-OP8/§6）对应关系完整，无悬空项。✅

### 2.5 不回退与扩展位承诺（三项关键约束的设计承接）

**结论：主体承接成立，一处边界矛盾待修订（QA-G2-2）。**

1. **rotate/filter/report/bounded 及测试语义全保留**：§3 零回退机制（能力文件除 import 外逐字节不变 + 不变量锚点随迁天然保持 + 五门槛兜底）逻辑成立；NFR-1 锚点（lib.rs:39/41/43/45/149/182-189/245-261、report.rs:7/291）实测全部实存。⚠️ 但「逐字节不变」的字面承诺与 QA-G2-1（rotate.rs:18-19 必改）及 QA-G2-2（rotate.rs:205/211 等字面归属）冲突，须改为「除 import 路径与 §X 列明字面适配外逐字节不变」的精确口径。
2. **28 例测试随迁**：§4.4（整体 git mv + `#[cfg(test)] mod tests;` 保留 + 断言/用例名/夹具逻辑零改动）+ §6 用例名对账（03 v1 §3.4）+ TC-03 判定——承接完整；拒绝 workspace tests/ 的理由（E 方案）与技术事实相符。
3. **预留扩展位**：§4.1 结构性预留（平级 `src/<component>/mod.rs` + lib.rs 一行）+ 禁空壳 + AC-7/TC-02③ 判定面——承接完整，且论证了「新增组件不触碰 log/ 内部与五包接入」的可达性根据。

### 2.6 NFR 覆盖

**结论：通过。**

- **NFR-1**：§3 零回退机制 + §4.4 注入式设计保护 + §4.6 OP-5 行为字符串处置——保障路径闭环（边界矛盾见 QA-G2-2，修订后闭环）；
- **NFR-2**：§5 步骤 7 五条基线命令原样列出 + §6 执行口径（`--no-fail-fast` + `-p velox-common` 快筛 + OP-9 flaky 协议）——与 01 NFR-2 逐字一致，脚本零修改口径与 OP-8 自洽；
- **NFR-3**：§5 步骤 9 diff 排除清单与 01 NFR-3 五项逐一对应（limit.rs/_pipeline-state.md/logs/data/brd）；
- **NFR-4**：§4.6 元数据继承 + 依赖面五项随迁零新增——Cargo.toml 实测相符；description 更新通用库口径符合 01；
- **NFR-5**：§4.4 + §6 28 例对账 + OP-9 归属判定——闭环。

CI 四门槛可行性：全部为仓库既有命令（AGENTS.md 常用命令节一致），无新工具依赖，可行。

## 3. 问题清单

| # | 描述 | 证据 | 严重级别 | 处置建议 |
|---|---|---|---|---|
| QA-G2-1 | 适配面枚举不全且自相矛盾：§3「唯一 diff 面」只列 tests.rs import 适配，遗漏 mod.rs:34-36 三处与 rotate.rs:18-19 的 `crate::` 跨模块引用（迁移后编译必败）；§4.3「mod.rs 其余内容逐字节不变」为错误承诺；同时未甄别「恰好可保留」项（rotate.rs:38-39、filter.rs:16、tests.rs:23 经顶层再导出仍可编译；tests.rs:22 的 build_dispatch/BuildOptions 为 pub(crate) 不在再导出面，必须改走 crate::log::） | 2.2 节 QA-G2-1 证据块（逐行实测） | 高（DA 按文档执行必编译失败，或被迫偏离文档自行修正） | 见 §4 修改清单第 1 条 |
| QA-G2-2 | velox-common/ 内 6 处 velox-log 字面无归属：rotate.rs:205/211（平台错误文本）、report.rs:7（行格式 doc 描述）、tests.rs:1（自述）、tests.rs:36/1202（测试夹具路径字面）——不在 02 适配面、不在 01 层④豁免清单；「逐字节不变/夹具零改动」与 AC-5①「velox-common/ 零残留」在其上互相矛盾，DA 须自行做归属决策 | 2.2 节 QA-G2-2 证据块；全仓字面 grep 全集 11 处比对层④清单（2 处） | 高（直接卡 AC-5/TC-07/TC-11 验收判定，GATE3 证据链断裂） | 见 §4 修改清单第 2 条 |
| QA-G2-3 | 提示级：AC-2 API 计数口径——01 AC-2 写「6 项 API + 4 常量」，02 §4.2/§6 与 03 §2.1 写「7 项（含 LevelSource）+ 4 常量」，LevelSource 是否单独计数两文不一致（语义无冲突：02 的 11 项再导出清单是精确超集且与实测一致） | 01 AC-2 vs 02 §4.2 vs 03 §2.1 | 提示（不影响判定） | AA 修订时顺带统一表述；不单独作放行条件 |

## 4. AA 修改清单（REWORK 放行条件）

1. **修正 diff 面枚举与「逐字节不变」口径**（消解 QA-G2-1）：
   - §3「适配（唯一 diff 面）」补入：`log/mod.rs` import 适配（34-36 行 `crate::{bounded,report,rotate}::…` → `crate::log::…` 或 `self::…` 等价形式）与 `rotate.rs` import 适配（18-19 行 `crate::report`/`crate::bounded` 部分失效）；
   - §4.3 的「其余内容逐字节不变」改为精确表述：「除自述文本与 34-36 行 import 路径适配外逐字节不变」；
   - 写明「恰好可保留」甄别（避免 DA 误改/漏改）：rotate.rs:38-39、filter.rs:16、tests.rs:23 的 `crate::{常量/pub 类型}` 经顶层再导出仍可编译，**不改**；tests.rs:19-22 的模块路径部分与 pub(crate) 项（build_dispatch/BuildOptions）**必须改**为 `crate::log::` 前缀（pub(crate) 项不在顶层再导出面）。
2. **补全源内旧名字面归属清单**（消解 QA-G2-2）：在 §2（或 §9 新增小节）列明 6 处字面并给出 GATE2 终裁归属（与本评审 §5 仲裁一致）：
   - `rotate.rs:205/211`、`tests.rs:1`、`tests.rs:36/1202` → **归入机械适配更新面**（文本随 crate 名/组件口径更新；均无行为不变量与测试断言依赖——rotate.rs 两处在 Unix 构建下不参与编译/执行，tests.rs 两处无断言引用，已实测），层①清零；
   - `report.rs:7` → **随 OP-5 归层④豁免**（与 report.rs:291 同体：`component=velox-log` 行格式契约的文档化描述；保留代码字符串则 doc 描述必须一致）——即层④清单由 2 处扩为 3 处（2 处行为字面 + 1 处 doc 描述），并在 §9 OP-5 行注明「层④豁免清单扩充至含 report.rs:7（GATE2 v1 评审裁决）」，供 GATE3 按裁决口径执行；
   - 同步将 §3/§4.4 的「逐字节不变/夹具逻辑零改动」表述改为「除上述列明字面适配外」的精确口径。
3. （提示级，随第 1/2 条顺带）统一 AC-2 计数表述（QA-G2-3）；§4.7-1 的 ADR 0003 内容清单建议补一句「并引用统一 OP-1~9 终裁结论」（03 TC-15① 判定要求含统一 OP 裁决引用）。

复审口径：AA 按上述清单修订 02 后重派 F-GATE2 复审；复审以本轮问题清单与修改清单为焦点，其余部分（现状分析、备选取舍、OP 框架、NFR 覆盖等本轮已通过项）不重复全量评审。返工预算：本轮记 1/2。

## 5. GATE2 终裁：统一 OP-1~9 仲裁 + QA-3 处置

> 终裁权归 GATE2（01 §7/03 §4/02 §9 三处一致约定）。除 OP-4/OP-5 附带细化外，全部采纳建议默认方案；改判联动口径（AC-5③④ 条件分支）随之失效，按采纳口径执行。

| 编号 | 终裁 | 附带要求 |
|---|---|---|
| OP-1 | **采纳：顶层显式再导出**（02 §4.2 全文给定），组件路径 `velox_common::log::X` 并存可达 | 再导出清单 11 项为封闭清单；否决 glob（§7-D） |
| OP-2 | **采纳：完全移除**，无 shim | §7-C 否决维持 |
| OP-3 | **采纳：历史规格原样保留**，层③豁免 | 无 |
| OP-4 | **采纳：新增 ADR 0003 + 0002 顶部注记，正文不改写** | **QA-3 仲裁闭环**：GATE1 提示「OP-4 若采纳默认方案须补新增 ADR 文件产出项」——经核，02 已将该产出项落实于 §4.7-1（0003 内容清单）、§5 步骤 8（施工序列）、§6（AC-6 判定命令含 0003），03 TC-15① 判定面同步覆盖。**本关口确认「新增 velox-mono/docs/adr/0003-log-to-common.md」为正式产出项**，AA 修订时按 §4 修改清单第 3 条补「引用统一 OP 终裁结论」一句即可；01 §8.2 不必回改（产出项已在架构与用例两侧定案） |
| OP-5 | **采纳：行为字符串保留原值**，层④豁免 | **清单扩充（本关口裁决）**：层④由 report.rs:291 + lib.rs:187 两处扩为三处——新增 report.rs:7（291 行格式的 doc 描述，与代码字符串必须一致，同体豁免）；rotate.rs:205/211 与 tests.rs:1/36/1202 不入层④，按修改清单第 2 条归入机械适配更新面 |
| OP-6 | **采纳：addlog 历史术语不动**，仅核对描述行为准确性 | 无 |
| OP-7 | **采纳：测试整体随迁 crate 内 + 仅机械适配 + `-p velox-common` 口径** | 「机械适配」边界按修改清单第 1/2 条写全（含 tests.rs 自述与夹具字面） |
| OP-8 | **采纳：不纳入本期**（scripts/test.sh 不改），全量回归直跑 `cargo test --workspace --no-fail-fast` 留痕 | 与 NFR-2「脚本零修改」自洽；scripts/test.sh:51 现状实测无 --no-fail-fast |
| OP-9 | **采纳：flaky 双向基线预检 + 命中归属判定**，不阻断本 feature 结论 | demo 既有问题不计本 feature 缺陷 |

## 6. CLI 路由记录与登记

```text
CLI_RESULT role=QA primary=pi actual=pi attempt=1/2 status=OK reason=无 logs=无
PIPELINE log-to-common GATE2 REWORK <见 §3 QA-G2-1/QA-G2-2 与 §4 AA 修改清单>
```

评审全程只读取证（git 只读、grep/wc/sed 只读、git show 只读），唯一写入为本文件；未做任何 git 提交/暂存；未触碰需求与用例文档。

## 7. 复审记录（第二轮，焦点式复审）

> 工序：F-GATE2 复审（REWORK 后复审收口），QA 独立全新会话执行；返工预算已用 1/2，本轮 PASS → 放行 F-DA，再 REWORK 即预算用尽（BLOCKED）。
> 复审对象指纹锁定：`02-architecture.md` **v2**（266 行，SHA256 前 16 位 `ca78b6e43eb018fe`，@ 落盘 09:22，工作树现状未入库属已知口径）——**指纹相符，评审继续**。
> 基线：01 v2（SHA `161566e203fc795a` 实测未变）冻结；代码 develop @ `da16281`；03 v1 定稿（146 行）。
> 性质：焦点式——不重走首轮六项全量，只核对「首轮 REWORK 修改清单逐条落实 + AA 新增改判成立与否」；只读实测取证，唯一写入为本节追加，无任何 git 提交/暂存。

### 7.1 复审结论

**PASS（复审通过，放行 F-DA）**。

理由：首轮两处高严重度缺陷（QA-G2-1 适配面枚举不全、QA-G2-2 字面归属缺失）已在 v2 §4.8 两表**逐行逐处**落实且与仓库现状实测精确一致；AA 新增改判项（tests.rs 内联 crate:: 必改 6 行、字面全集 10 处收窄）经实测**全部成立**；OP-1~9 终裁九行全文回写与 QA-3 闭环、改判分支失效注记在位；触碰面纪律无违例；§4.8 两表构成封闭施工全集，DA 按图施工无需再做架构决策、无编译失败路径。遗留一条提示级注记（QA-N1，AGENTS.md 元文件执行口径），不影响放行。

### 7.2 复审清单逐项核验（七项）

**① QA-G2-1 适配面补全 —— 落实 ✅**
- `grep -rn "crate::" velox-log/src/` 实测全集 **20 行**，与 v2 §2/§4.8 表一声明精确一致：lib.rs:34-36（3）、rotate.rs:18-19/38-39（4）、filter.rs:16（1）、tests.rs:19-23/287-288/301/310/319/326/357（12）；report.rs/bounded.rs 零命中 ✅。`super::`/`self::` 旁路引用零命中，无枚举盲区。
- 表一逐行处置与实测一一对应（必改/部分必改 15、保留 5）：mod.rs:34-36 必改 ✅、rotate.rs:18 必改/19 部分必改 ✅。
- 「恰好可保留」甄别正确：rotate.rs:38-39（pub 常量 @ lib.rs:39/41）、filter.rs:16（pub 类型 @ lib.rs:54/93）、tests.rs:23（4 常量）、tests.rs:357（ResolvedLevel）→ 保留；**tests.rs:22 pub(crate) 项必改**——build_dispatch（lib.rs:173）/BuildOptions（lib.rs:161）实测 `pub(crate)`，不在 11 项再导出面 ✅。
- 「mod.rs 逐字节不变」已改精确口径：§4.3-3「除上述 1/2 外逐字节不变」+ §3 零回退机制句「除 §4.8 列明…外」同步 ✅。

**② QA-G2-2 字面归属 + AA「10 处」改判裁决 —— 落实且改判成立 ✅**
- 表二 10 处归属全部明确：层①清零 7 处（Cargo.toml:2 改名随迁、mod.rs:1 自述、rotate.rs:205/211 平台错误文本、tests.rs:1/36/1202 自述与夹具字面）+ 层④豁免 3 处（report.rs:291、log/mod.rs:187、report.rs:7）；每处给出更新目标文本，行数守恒。
- **AA 改判裁决：AA 对，首轮「源内 11 处」口径含混**。目录级 `grep -rn "velox-log\|velox_log" velox-log/` 实测 11 行 = 源内 10 处 + `velox-log/AGENTS.md:1`（未跟踪工作区元文件，非源码）；首轮证据块自身可归属项合计恰为 10，"11" 系目录级 grep 混入元文件所致。v2 以「源内（src + Cargo.toml）」口径收窄为 10 处，**精确成立**；表二作为 DA 施工封闭全集完备。
- 与 AC-5① 自洽：施工后源内字面仅剩层④三处（豁免），零残留判定无歧义 ✅。

**③ AA 新增改判项（tests.rs 内联 crate:: 必改 6 行）复核 —— 成立 ✅**
- tests.rs:287-288 `crate::rotate::record_cap` 实测命中，record_cap（rotate.rs:22）实测 `pub(crate)` → 必改 `crate::log::rotate::record_cap` 正确；
- tests.rs:301/310/319/326 `crate::RawLogConfig` 实测命中 ×4，RawLogConfig（lib.rs:75）实测私有（无 pub）→ 必改 `crate::log::RawLogConfig` 正确（tests 为 log/mod.rs 后代模块，私有可见性经后代关系保持，Rust 语义成立）；
- 首轮仅列 use 行 19-23，AA 补列内联项使 DA 施工清单完备，归属与可见性判定均正确。

**④ §5 OP-1~9 终裁落实 —— 全部落位 ✅**
- 02 §9 统一 OP 表 `grep "^| OP-"` 计数 = **9**（OP-1~OP-9），每行含「**采纳**」终裁，内容与首轮 §5 终裁一致 ✅；
- QA-3 闭环：OP-4 行 + §4.7-1「新增 ADR 0003 正式产出项」+「引用统一 OP-1~9 终裁结论」在位 ✅；
- 改判分支失效注记：§9 终裁总注记（01 AC-5③④ 条件分支随采纳失效）+ §4.6「改判分支随终裁失效删除」在位 ✅；
- 联动同步：§4.2（OP-1 封闭清单）、§4.6（层④三处）、§4.7（OP-3/4/6）、§6（AC-5 层④三处核对、OP-8/OP-9 执行口径）、§8（风险表含 v1 遗漏项注记）逐处更新 ✅；
- 03 §4 OP-5 行（142 行）已同步「GATE2 v1 终裁采纳——层④扩至三处（+report.rs:7）；详见 02 v2 §4.8 表二」✅。

**⑤ QA-G2-3 计数口径 —— 已统一 ✅**
- 02 §6「AC-2 计数口径注记（QA-G2-3 统一）」在位：说明 01「6 项 API」系 LevelSource 计入 ResolvedLevel 名下的等价口径，以 11 项再导出封闭清单为唯一判定面；01 AC-2 原文（:119「6 项 API + 4 常量」）实测确认，语义无冲突 ✅。

**⑥ 触碰面纪律 —— 无违例 ✅**
- 01 SHA 实测仍为 `161566e203fc795a`（冻结未动）✅；
- 02-architecture-review.md 首轮内容完整未改（§1 REWORK 结论、§3 QA-G2-1/2/3、§4 修改清单、§5 终裁、§6 路由记录逐节在位；本轮之前无任何第二轮章节被预置）✅；
- 03 总行数 146 不变；本轮返工标记字面（`GATE2 v1`/`02 v2`/`report.rs:7`）仅出现于 §4 OP-5 行（142 行）——其余命中（42/118/134 行）均为 TAD v1 原有内容（subsystems 三处注释、编号合并说明）；git diff 显示的 v0→v1 差异（86+/67-）系 TAD 在途工件未入库所致，**AA 本轮触碰 = §4 OP-5 单行，合规** ✅。

**⑦ 可实施性终判 —— 通过 ✅**
- §4.8 两表 = 封闭施工全集（crate:: 20/20 + 字面 10/10 实测互证，六源文件除列明行外无其他 diff）；新建 lib.rs 再导出 11 项经实测均为 log/mod.rs pub 条目（absolutize/init/resolve_level/LevelSource/LogConfig/LogGuard/ResolvedLevel + 4 常量）；
- 编译路径逐项可行：`crate::log::` 前缀全部有效（pub/pub(crate) 可见性实测）；RawLogConfig 私有经后代模块可达；mod.rs 单行替换行数守恒 → NFR-1 锚点（39/41/43/45/149/182-189/245-261）迁移后行号不变；rotate.rs:205/211 实测位于 `#[cfg(not(unix))]` 路径（Unix 构建不参与，文本更新零风险）；tests.rs 28 例计数实测 = 28；
- OP-8 现状依据复核：scripts/test.sh:51 实测 `cargo test --workspace`（无 --no-fail-fast）✅；
- DA 按 §5 序列 + §4.8 两表执行无需再做架构决策，无编译失败路径。

### 7.3 提示级注记（不构成 REWORK 事由）

| # | 描述 | 处置建议 |
|---|---|---|
| QA-N1 | 01 AC-5① 层① grep 若按目录字面执行（`grep -rn "velox-log\|velox_log" velox-common/`），将命中随 `git mv` 目录改名带入的未跟踪元文件 `AGENTS.md:1`（「velox-log（共享日志库）」标题）——该文件非源码、非构建清单、不入库，不在 01 层①「源码与构建清单」类目内；02 v2 表二「源内 10 处」口径对其本已正确排除，仅引用命令按目录级执行会多命中此行 | GATE3/TA 执行 AC-5① 时按 01 层① 类目口径排除未跟踪工作区元文件（AGENTS.md/_pipeline-state.md 等），命中不计残留；如需归档可由上游另行处置，不入本 feature diff 面 |

### 7.4 复审口径与预算

焦点复审范围：首轮 §3/§4 修改清单 + AA 改判项；首轮已通过项（现状分析、§7 备选取舍、NFR 覆盖、16 TC 可测性框架等）未重复全量评审。本轮 **PASS**，GATE2 返工预算收口（1/2 未用尽），放行 F-DA。

```text
CLI_RESULT role=QA primary=pi actual=pi attempt=1/2 status=OK reason=无 logs=无
PIPELINE log-to-common GATE2 PASS
```

复审全程只读取证（git 只读、grep/wc/sed 只读），唯一写入为本节追加；未做任何 git 提交/暂存；未触碰 01/03 与代码。
