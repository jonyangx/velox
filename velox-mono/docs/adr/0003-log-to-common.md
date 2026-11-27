# ADR 0003：velox-log 重构为 velox-common（log 作为其中一个组件）

- 状态：已接受
- 日期：2026-11-27
- 决策人：log-to-common feature（需求冻结 `velox-mono/docs/specs/log-to-common/01-requirements.md` v2；架构定稿 `velox-mono/docs/specs/log-to-common/02-architecture.md` v2，GATE2 复审 PASS）
- 关联：ADR 0002（日志 rotate 设计，本 ADR 仅变更 crate 归属，不推翻其任何技术决策）、ADR 0001（workspace 布局）、development.md §3.4（日志规范）、§5（配置规范）

## 背景

addlog（ADR 0002）建立了共享日志 crate `velox-log`，为五个运行时二进制统一提供等级链解析、本地文件 rotate、lossy 队列落盘与无反馈运维报告。需求方提出：「重构 velox-log，修改为 velox-common，log 只是其中一个组件」——即日志能力降格为通用基础库的一个组件，`velox-log` 不再作为独立 crate 存在；本期为**纯结构重构**，不改任何日志行为，亦不新增/迁移 log 以外的其他公共组件。

## 决策（D1～D7）

| # | 定案 |
|---|------|
| D1 | 目录迁移：`velox-log/` 整目录 `git mv` 为 `velox-common/`（保留文件历史）；日志能力整体迁入 `velox-common/src/log/` 组件目录（`mod.rs` = 原 `lib.rs`，rotate/filter/report/bounded/tests 五文件随迁）；`velox-log` 目录、workspace member 与 path 依赖**完全移除，不留 shim**（OP-2 终裁）。 |
| D2 | 组件化布局与扩展位（OP-1 终裁）：新 crate 根 `src/lib.rs` 仅做 `pub mod log;` + **显式清单顶层再导出**（7 项 API：`LogConfig`/`ResolvedLevel`/`LevelSource`/`resolve_level`/`absolutize`/`init`/`LogGuard` + 4 常量：`MAX_FILE_BYTES`/`KEEP_FILES`/`MAX_EVENT_BYTES`/`QUEUE_EVENTS`，封闭清单 11 项）；组件路径 `velox_common::log::X` 并存可达。**否决 glob 再导出**（内部模块名会泄漏到顶层，扩大可见面）。未来公共组件以 `src/<component>/mod.rs` 平级挂入（lib.rs 一行 `pub mod`），不需改动 `log/` 内部或五包接入；不创建空壳占位组件。 |
| D3 | 五包接入（OP-1 终裁）：velox-config / velox-registry / velox-mesh / demo-provider / demo-consumer 依赖声明改 `velox-common.workspace = true`，源码与测试 `velox_log::` 全部改 `velox_common::` 顶层再导出路径（含 registry `tests/common/mod.rs` 测试夹具与五包 config.rs 注释字面）；`env!("CARGO_PKG_NAME")`、`VELOX_*__LOG__DIR/__LEVEL` 契约、五包 prefix 不变。 |
| D4 | 行为字符串保留（OP-5 终裁，层④豁免三处）：stderr 报告行前缀 `component=velox-log`（report.rs:291）与其 doc 描述（report.rs:7）、worker 线程名 `"velox-log"`（log/mod.rs:187）**保留原值**——三者标识「日志组件自身」而非 crate 包名，属文档化行为契约，随 crate 改名会连带测试/文档锚点漂移且无收益。 |
| D5 | 测试随迁与机械适配边界（OP-7 终裁）：28 例单测整体随迁 crate 内（`FaultFs` 依赖 `pub(crate)` 条目，crate 内组织是注入式设计的硬约束）；适配仅限 import/内联路径（`crate::X` → `crate::log::X` 等价形式）与列明字面（tests.rs 自述、临时目录夹具字面 2 处）；断言语句/用例名/夹具逻辑零改动。**施工补遗**：活体夹具子进程自举参数 `--exact tests::fixture_child` 系内联用例名路径，随模块重嵌套（`tests` → `log::tests`）必须同步为 `--exact log::tests::fixture_child`，否则子进程匹配不到用例、父端 15s 就绪超时——该行系架构 §4.8 两表枚举遗漏，按 OP-7 同类机械适配处置（无断言语义变化）。 |
| D6 | 历史工件豁免（OP-3/OP-6 终裁）：历史规格（`specs/addlog/01~05`、`specs/instance-concurrency-limit/04/05`）中 velox-log 引用原样保留（历史交付证据链）；subsystems.md 三处与 development.md:67 的 addlog 历史术语不动（经核对描述行为仍准确）。 |
| D7 | 依赖与元数据（NFR-4）：零新增外部依赖，tracing/tracing-subscriber/tracing-appender/serde/anyhow 五项随迁不变；`description` 更新为通用基础库口径；Cargo.lock 同提交重生成，`cargo build --workspace --locked` 为一致性证明。 |

## 统一 OP-1~9 终裁引用（GATE2 v1 终裁，全文回写见 02 v2 §9）

OP-1 顶层显式再导出（封闭清单 11 项）；OP-2 完全移除无 shim；OP-3 历史规格原样保留（层③豁免）；OP-4 本 ADR 为正式产出项 + ADR 0002 顶部注记、正文不改写；OP-5 行为字符串保留原值、层④豁免扩为三处（+report.rs:7）；OP-6 addlog 历史术语不动；OP-7 测试整体随迁 crate 内 + 仅机械适配；OP-8 `scripts/test.sh` 本期不改；OP-9 flaky `defaults_match_contract` 双向基线预检 + 归属判定（demo 既有，不计本 feature 缺陷）。

## 旧名残留分层口径（FR-5/AC-5）

- 层① 源码与构建清单（零残留）：velox-common、五包 src+tests、根与各包 Cargo.toml——除层④三处外，源内旧名字面（crate 改名、自述、平台错误文本、测试夹具字面）全部随机械适配更新；
- 层② 活文档（零残留）：ADR 0002 经顶部注记指向本 ADR 后，活文档不再以 velox-log 为**现行** crate 名描述日志机制；
- 层③ 历史规格（OP-3 豁免）：原样保留，不计残留；
- 层④ 行为字符串（OP-5 豁免三处）：见 D4。

## 后果

- 正面：通用基础库演进路径就位（组件化布局 + 显式再导出扩展位）；五包 diff 最小（仅 use 行 crate 名替换）；日志行为零回退（能力文件除列明适配外逐字节不变，28 例随迁测试全绿实证）；文件历史经 `git mv` 保留。
- 负面/取舍：`pub(crate)` 的 crate 边界由 velox-log 变为 velox-common（对五包等外部消费者可见性不变；crate 内部放宽是结构重组固有语义，本期不做 `pub(in crate::log)` 收敛，未来多组件落地时按需收紧并另立 ADR）；tests.rs 夹具字面 `velox-common-test-` 较原字面长 2 字符，一处 `format!` 经 rustfmt 换行（仅布局变化）。
- 中立：日志文件名/stem、环境变量契约、stderr 行格式、线程名等可观测行为全部不变；ADR 目录现存两个 0002（0002-log-rotation / 0002-config-sqlite-storage，系 e1a8738 远程合并带入的历史撞号），本期顺延取 0003，撞号重编号留待上游处理。
> 更新（2026-11-27）：0002-config-sqlite-storage 已重编号为 0004，撞号已消解。

## 参考

- 需求：`velox-mono/docs/specs/log-to-common/01-requirements.md`（v2 冻结，AC-1~AC-8）
- 架构：`velox-mono/docs/specs/log-to-common/02-architecture.md`（v2，GATE2 复审 PASS；§4.8 两表为施工 diff 面全集）
- 测试案例：`velox-mono/docs/specs/log-to-common/03-test-cases.md`（v1 定稿，16TC；§3.4 为 28 例基线清单）
- 前置决策：ADR 0002（rotate 设计，仍全部有效）
