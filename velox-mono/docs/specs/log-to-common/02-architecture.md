# 架构设计：log-to-common（velox-log 重构为 velox-common，log 作为其中一个组件）

> 工序：F-AA，**v2 返工轮（GATE2 首轮 REWORK 落实）**，返工预算 1/2。需求基线：`01-requirements.md` **v2**（develop @ `638f5eb`，SHA256 前 16 位 `161566e203fc795a`，冻结不回改）。
> 本轮依据：`02-architecture-review.md`（QA v1 首轮，裁决 REWORK）——§3 问题清单（QA-G2-1/QA-G2-2/QA-G2-3）、§4 AA 修改清单（REWORK 放行条件）、§5 GATE2 终裁（统一 OP-1~9 + QA-3 闭环）。逐条落实对照见 §10。
> 代码基线：develop @ `da16281`（HEAD）；本 v2 新增全部锚点经只读复核（sed/grep 实测，见 §2/§4.8）；v1 既有锚点经 QA 首轮评审数十处抽查吻合，本轮未改动者沿用。
> 角色说明：v1 由 QA 会话代执行 AA 职责产出；v2 由 AA 本职会话（CLI_SELECTED=pi 原生执行）按评审意见修订。
> 性质声明：**纯结构重构**——log 能力代码原样搬移（`git mv` 保留历史），仅 crate 名/模块路径/接线/列明文本适配；不改任何运行时行为（NFR-1 不变量全部保持）。

## 1. 需求引用（FR/AC 编号映射）

| 需求项 | 本文章节 | 说明 |
|---|---|---|
| FR-1 workspace 结构重构本体 | §3、§4.1、§4.6 | velox-log 退场、velox-common 入驻 |
| FR-2 log 组件能力无损迁移 | §4.2、§4.3、§4.4、§4.8 | API 面等价、可见性等价、28 例随迁、自述更新；crate:: 适配面全集 |
| FR-3 五包接入点切换（含测试资产） | §4.5 | 5×Cargo.toml + 全部 `velox_log::` 触点 + registry tests |
| FR-4 依赖图与 Cargo.lock 一致性 | §4.6 | members/依赖表/lock 同提交、`--locked` 证明 |
| FR-5 旧名残留分层清零 | §4.7、§4.8、§5 步骤 7 | 层①②清零、层③④按终裁豁免；源内字面归属全集见 §4.8 表二 |
| FR-6 velox-mono 活文档同步 | §4.7 | 新 ADR（正式产出项）+ 0002 注记；其余按 OP-6 核对 |
| FR-7 velox-common 扩展位预留 | §4.1 | 结构性预留：平级组件目录位，禁空壳 |
| NFR-1 行为零回退 | §3、§4.4、§4.6、§4.8 | 不变量表锚点随迁不变；行为字符串保留（OP-5 终裁，层④三处） |
| NFR-2 五门槛 + acceptance.sh | §5 步骤 7 | 零修改通过 |
| NFR-3 工作树纪律 | §5 步骤 9 | diff 不含 limit.rs / _pipeline-state.md / logs/ / data/ / brd/ |
| NFR-4 依赖与元数据最小扰动 | §4.6、§4.1 | 依赖面 5 项随迁；description 更新通用库口径 |
| NFR-5 测试资产完整性 | §4.4、§4.8、§6 | 28 例逐例对应；机械适配边界按 OP-7 终裁写全 |
| AC-1~AC-8 | §6 验收对照表 | 逐条给出架构侧落地与判定命令 |

## 2. 现状分析（合并后基线 `638f5eb`；本轮复核 @ `da16281`）

- **重构对象**：`velox-log/`（workspace path member）——`Cargo.toml` + `src/` 六文件共 3346 行：`lib.rs`(295，含 `#[cfg(test)] mod tests;` 于 21-22 行) / `rotate.rs`(672) / `filter.rs`(242) / `report.rs`(370) / `bounded.rs`(113) / `tests.rs`(1654，28 例 `#[test]`，已复核)。
- **可见性现状**：`pub mod bounded/filter/report/rotate`（lib.rs:16-19）+ 各模块条目 `pub(crate)`；对外消费面仅 7 项 API（`LogConfig`、`ResolvedLevel`（含 `filter()`/`source_display()`，关联枚举 `LevelSource`）、`resolve_level`、`absolutize`、`init`、`LogGuard`）+ 4 常量（`MAX_FILE_BYTES`/`KEEP_FILES`/`MAX_EVENT_BYTES`/`QUEUE_EVENTS`）。pub(crate) 关键条目：`build_dispatch`（lib.rs:173）、`BuildOptions`（lib.rs:161）、`record_cap`（rotate.rs:22）、`cap_with_marker`（bounded.rs:21）、`RotationLimits`（rotate.rs:28）、`FileOps`；私有条目 `RawLogConfig`（lib.rs:75）。
- **crate:: 跨模块引用全集**（20 行，`grep -n "crate::"` 六文件实测 @ `da16281`）：`lib.rs:34-36`（3 行，迁移后即 `log/mod.rs`）、`rotate.rs:18-19/38-39`（4 行）、`filter.rs:16`（1 行）、`tests.rs:19-23/287-288/301/310/319/326/357`（12 行）；`report.rs`/`bounded.rs` 零命中（无适配点）。逐行处置见 §4.8 表一。
- **源内旧名字面全集**（10 处，`grep -rn "velox-log\|velox_log" velox-log/` 实测 @ `da16281`）：`Cargo.toml:2`（name 字段）、`lib.rs:1`（自述）、`lib.rs:187`（线程名）、`report.rs:7`（行格式 doc 描述）、`report.rs:291`（stderr 行前缀）、`rotate.rs:205/211`（平台错误文本）、`tests.rs:1`（自述）、`tests.rs:36/1202`（测试夹具路径字面）。归属与处置见 §4.8 表二。
- **五包触点**（01 v2 §8.1 已核实）：5×`Cargo.toml:11` 依赖声明；config/registry/mesh/provider/consumer 的 use/absolutize/resolve_level/init 调用点；registry `tests/common/mod.rs:39-40`（唯一测试侧触点）。
- **workspace**：根 `Cargo.toml:9` members、`:26` path 依赖；`Cargo.lock` velox-log 条目 6 处（181/200/1626/1630/1656/1674）。
- **e1a8738 合并影响评估**：远程「velox-config SQLite 迁移」触及 velox-config 代码与 docs（subsystems.md、新 ADR 0002-config-sqlite-storage），**未触及 velox-log 与其余四包 log 接入**；本重构与其无语义交集，仅行号锚点已按合并后刷新（01 v2 已同步）。
- **注入式测试设计**（随迁不可破坏）：`EnvInputs`（filter.rs，map 注入避免改进程环境）、`FaultFs`/`FaultController`（tests.rs:124，op×序号故障注入）、`TestReportSink`（report.rs）、`RotationLimits::injected`（rotate.rs:45）、活体子进程自举 `VELOX_LOG_FIXTURE=1` env 门（tests.rs:1242-1246，机制不依赖 crate 名）。
- **行为字符串锚点**（OP-5 终裁保留）：`report.rs:291` stderr 行前缀 `component=velox-log`、`lib.rs:187` worker 线程名 `"velox-log"`——均为文档化契约，非 crate 包名引用；随终裁层④豁免清单扩为三处（+`report.rs:7` doc 描述，§4.8 表二）。

## 3. 方案总览

**三步纯结构重构**：

1. **目录迁移**（`git mv`，保留文件历史）：`velox-log/` → `velox-common/`；`src/lib.rs` → `src/log/mod.rs`；`src/{rotate,filter,report,bounded,tests}.rs` → `src/log/`。
2. **适配（diff 面 = §4.8 两表全集，无其他改动点）**：组件根自述文本新口径（原 lib.rs:1）；`log/mod.rs` import 适配（34-36 行 `crate::{bounded,report,rotate}::…` → `crate::log::…` 等价形式，QA-G2-1 落实）；`log/rotate.rs` import 适配（18-19 行）与平台错误文本更新（205/211 行）；`log/tests.rs` 适配（import/内联路径 19-22/287-288/301/310/319/326 行 + 自述 1 行与夹具字面 36/1202 行）；新建 crate 根 `lib.rs`（组件声明 + 显式顶层再导出）。
3. **接线**：velox-common/Cargo.toml 元数据、五包依赖与 use 路径、根 Cargo.toml members/依赖表、Cargo.lock 重生成。

对应目标：G1（新 crate 入驻）→ 步骤 1/3；G2（velox-log 退场）→ 步骤 1（目录即删）；G3（五包切换+零回退）→ 步骤 3 + 能力代码零改动；G4（扩展位）→ §4.1 组件化布局；G5（文档同步）→ §4.7。

**零回退保障机制**：能力实现文件（rotate/filter/report/bounded）除 §4.8 列明的 import 路径适配与字面更新外逐字节不变 → NFR-1 不变量表锚点语义天然保持；28 例单测随迁且断言零改动（列明字面均无断言依赖，§4.8 表二注记）→ 行为等价由既有测试实证；五门槛 + acceptance.sh 全绿兜底。

## 4. 模块与接口设计

### 4.1 目标目录布局（FR-1/FR-7/AC-7）

```text
velox-common/                     # 新 workspace path member（git mv 产物）
├── Cargo.toml                    # name=velox-common；description 更新通用库口径（NFR-4）
└── src/
    ├── lib.rs                    # 新建 crate 根：模块纪律自述 + pub mod log + 显式顶层再导出
    └── log/                      # log 组件（原 velox-log crate 本体）
        ├── mod.rs                # = 原 src/lib.rs（自述新口径、34-36 行 import 适配，其余逐字节不变）
        ├── rotate.rs             # git mv + 18-19 行 import 适配 + 205/211 行字面更新（§4.8）
        ├── filter.rs             # git mv 原样（16 行 crate:: 引用经再导出恰好可保留）
        ├── report.rs             # git mv 原样（无 crate:: 引用；7/291 行字面层④豁免保留）
        ├── bounded.rs            # git mv 原样（无 crate:: 引用）
        └── tests.rs              # git mv + §4.4/§4.8 列明适配（import/内联路径 + 3 处列明字面）
```

**扩展位判定（FR-7/AC-7）**：未来公共组件以 `src/<component>/mod.rs` 平级挂入（`lib.rs` 加一行 `pub mod <component>;` 及按需再导出），**不需要改动 `log/` 内任何文件、不需要改动五包既有接入**——log 为自包含组件目录，其对外面由 `log/mod.rs` 的 pub 项 + 顶层显式再导出构成，新增组件不触碰二者。**不创建空壳占位组件/空目录仪式文件**（AC-7 禁止项）。

### 4.2 crate 根与顶层再导出（FR-2/OP-1 终裁采纳）

`velox-common/src/lib.rs`（新建，全文）：

```rust
//! velox-common：velox 通用基础库。本期仅含 log 组件；
//! 后续公共组件以 `src/<component>/mod.rs` 平级挂入，顶层按需再导出。

pub mod log;

pub use log::{
    absolutize, init, resolve_level, LevelSource, LogConfig, LogGuard, ResolvedLevel,
    KEEP_FILES, MAX_EVENT_BYTES, MAX_FILE_BYTES, QUEUE_EVENTS,
};
```

**OP-1 终裁：采纳顶层再导出（显式清单，非 glob）**，组件路径 `velox_common::log::X` 并存可达，理由：

- 五包 diff 最小：仅 use 行 crate 名替换（`velox_log::` → `velox_common::`），路径语义零变化；
- 「log 是组件」由目录结构（`src/log/`）表达，顶层再导出不与扩展位冲突（组件路径 `velox_common::log::X` 同样可达，两形态自然并存）；
- **显式清单否决 glob**：`pub use log::*` 会把内部模块名（bounded/filter/report/rotate）泄漏到顶层路径，扩大可见面，违反 FR-2「不意外扩大」；
- 再导出清单 11 项（7 API + 4 常量）为**封闭清单**（GATE2 终裁口径），与实测公开面逐一吻合。

**可见性等价声明**：内部模块保持 `pub mod`（路径 `velox_common::log::rotate` 等可达，与现状 `velox_log::rotate` 等价）；条目保持 `pub(crate)`。语义注记（供 GATE3 评审者）：`pub(crate)` 的 crate 边界由 velox-log 变为 velox-common，**对五包等外部消费者的可见性不变**（pub(crate) 条目本就不对外）；crate 内部放宽（log 与未来组件之间）是结构重组的固有语义，本期不做 `pub(in crate::log)` 收敛——避免无意义 diff，未来多组件落地时按需收紧并留 ADR。**pub(crate)/私有条目不在顶层再导出面**（build_dispatch/BuildOptions/RawLogConfig/record_cap 等），组件内引用一律走 `crate::log::` 前缀（§4.8 表一）。

### 4.3 组件根 `log/mod.rs` 适配点（原 lib.rs 的全部改动）

1. **自述文本**（1 行 + 关联段）：`//! velox-log：velox 共享日志库（BRD 001-addlog / 架构 02 定稿）` → 新口径「velox-common log 组件：velox 五个运行时二进制共享的日志能力（本地 rotate/等级链/无反馈报告）；crate 归属变更见 ADR 0003」，正文职责描述原样保留（能力未变）；
2. **import 路径适配（34-36 行，QA-G2-1 落实）**：`use crate::bounded::BoundedMakeWriter;`、`use crate::report::{ReportSink, StdReportSink};`、`use crate::rotate::{LogPaths, QueueDropState, RotationLimits, SizeRotatingWriter, StdFs};` → `crate::log::` 前缀（或 `self::` 等价形式）——迁移后 `crate::bounded` 等路径不存在，原样保留必编译失败；
3. 其余内容（含 `#[cfg(test)] mod tests;`、常量、API、init 逻辑、私有 `RawLogConfig` 条目）**除上述 1/2 外逐字节不变**；上述改动均为单行内容替换、行数守恒 → NFR-1 锚点行号（39/41/43/45/149/182-189/245-261）迁移后不变。

### 4.4 测试资产随迁与适配边界（FR-2/NFR-5/OP-7 终裁）

- `tests.rs` 整体 `git mv` 至 `log/tests.rs`，`#[cfg(test)] mod tests;` 声明随组件根保留（crate 内测试）；
- **机械适配边界（OP-7 终裁：import/内联路径 + §4.8 表二列明字面）**：
  - import 行（tests.rs:19-23）：19/20/21 行模块路径部分改 `crate::log::`；22 行为混合行——`build_dispatch`/`BuildOptions` 为 pub(crate)（log/mod.rs:173/161）**不在顶层再导出面，必须改**，`LevelSource`/`LogConfig` 经顶层再导出可保留（推荐拆为 `use crate::log::{build_dispatch, BuildOptions};` + `use crate::{LevelSource, LogConfig};`，等价形式可接受）；23 行整行保留（4 常量全在再导出面）；
  - 内联路径（tests.rs:287-288）：`crate::rotate::record_cap`（record_cap 为 pub(crate)，rotate.rs:22）→ `crate::log::rotate::record_cap`；
  - 内联路径（tests.rs:301/310/319/326）：`crate::RawLogConfig`（mod.rs 私有条目）→ `crate::log::RawLogConfig`——私有可见性经「后代模块」关系保持（tests 仍是 log/mod.rs 子模块），语义等价；
  - 保留不改：tests.rs:357 `crate::ResolvedLevel`（pub 类型在再导出面）；filter.rs:16、rotate.rs:38-39 同理（§4.8 表一）；
  - **列明字面更新**（§4.8 表二）：自述 tests.rs:1、夹具字面 tests.rs:36/1202——文本随新口径更新，均无断言依赖；
  - **断言语句、用例名、夹具逻辑逐例零改动**（上述列明行除外；28 例基线清单见 03 v1 §3.4）；
- 不上移 workspace `tests/`：`FaultFs` 依赖 `rotate::FileOps` 等 `pub(crate)` 条目，crate 外不可见——crate 内组织是注入式设计的硬约束（否决 03 旧 OP-5 备选）；
- `VELOX_LOG_FIXTURE` env 门机制与 crate 名解耦，活体子进程自举（`fixture_child`/`live_rotation_concurrent`）行为不变。

### 4.5 五包接入切换（FR-3/OP-1 落地）

| 触点 | 变更 | 数量 |
|---|---|---|
| `velox-{config,registry,mesh}/Cargo.toml:11`、`velox-demo/{provider,consumer}/Cargo.toml:11` | `velox-log.workspace = true` → `velox-common.workspace = true` | 5 |
| 各包 `src/config.rs` use 行 | `use velox_log::{LogConfig, ResolvedLevel}` → `use velox_common::{…}` | 5 |
| 各包 `src/config.rs` 路径调用 | `velox_log::absolutize`/`velox_log::resolve_level` → `velox_common::…` | 5×2 |
| init 调用 | `velox_log::init(…)` → `velox_common::init(…)` | 5（config/mesh/provider/consumer 的 main.rs + registry 的 lib.rs） |
| **registry 测试夹具** | `tests/common/mod.rs:39-40` `velox_log::LogConfig::default()`/`ResolvedLevel::default()` → `velox_common::…` | 2 |
| 五包 `src/config.rs` 注释字面 | 「见 velox-log §4.4」→「见 velox-common log 组件 §4.4」（连字符字面，FR-5 层①清零范围） | 5 |

**明确不动**：`env!("CARGO_PKG_NAME")`（stem 来自消费方包名）、五包日志 prefix（CONFIG/REGISTRY/MESH/PROVIDER/CONSUMER）、`VELOX_*__LOG__DIR/__LEVEL` env 契约、各包 config.rs 结构（最小 diff，01 §6.7）。

### 4.6 workspace 接线、锁定与行为字符串（FR-4/NFR-4/OP-5 终裁）

- 根 `Cargo.toml:9` members：`"velox-log"` → `"velox-common"`；`:26`：`velox-log = { path = "velox-log" }` → `velox-common = { path = "velox-common" }`（统一引用纪律不变）；
- `velox-common/Cargo.toml`：`name = "velox-common"`（原 `velox-log/Cargo.toml:2` name 字段随改名更新，§4.8 表二层①）；`description = "velox 通用基础库：log 组件（本地文件 rotate/等级链解析/无反馈运维报告），为后续公共组件预留扩展位"`；其余 workspace 元数据继承不变；依赖面 tracing/tracing-subscriber/tracing-appender/serde/anyhow 五项随迁不变（NFR-4 零新增）；
- `Cargo.lock` 同一提交重生成（六处条目随改名更新）；`cargo build --workspace --locked` 为 lock 一致性直接证明（AC-4）；
- **行为字符串保留（OP-5 终裁采纳，改判分支随终裁失效删除）**：`component=velox-log`（report.rs:291）与 worker 线程名 `"velox-log"`（原 lib.rs:187，迁移后 log/mod.rs:187）不随改名——二者标识「日志组件自身」，行格式为文档化 stderr 契约，改动将连带测试/文档锚点漂移且无收益；随终裁**层④豁免清单扩为三处**（+report.rs:7 行格式 doc 描述，与代码字符串同体一致——GATE2 v1 裁决），GATE3 按 §4.8 表二豁免口径执行。

### 4.7 文档与 ADR（FR-5/FR-6/OP-3/OP-4/OP-6 终裁）

1. **新增 `velox-mono/docs/adr/0003-log-to-common.md`（OP-4 终裁确认的正式产出项，QA-3 仲裁闭环）**：记录本次结构重构决策——背景（通用基础库演进）、组件化布局与顶层显式再导出（OP-1）、velox-log 完全移除无 shim（OP-2）、行为字符串保留与层④三处豁免（OP-5）、历史工件豁免（OP-3）、测试随迁与机械适配边界（OP-7）、并**引用统一 OP-1~9 终裁结论**（GATE2 v1 终裁，03 TC-15① 判定要求）；
2. **`adr/0002-log-rotation.md` 顶部加注记**（引述块，正文不改写）：crate 已更名为 velox-common 之 log 组件，本 ADR 的 rotate 设计决策仍有效，结构现状见 0003——满足 FR-6「不以 velox-log 为现行 crate 名描述机制」；
3. **ADR 编号撞号（如实记录，非本期范围）**：`adr/` 现存两个 0002（`0002-log-rotation.md` 与 e1a8738 引入的 `0002-config-sqlite-storage.md`），系远程合并带入的历史撞号；本期新 ADR 顺延取 **0003**，撞号重编号建议交上游另行处理（遗留记录，不入本 feature 验收）；
4. `subsystems.md:61/113/173` 三处注释与 `development.md:67`：**OP-6 终裁不动**（无 velox-log 字面，仅 addlog 历史术语），验收时仅核对描述行为仍准确；
5. `architecture.md`、根 `README.md`：无 velox-log 字面（已核实），无改动义务；
6. 历史规格（`specs/addlog/01~05`、`specs/instance-concurrency-limit/04/05`）：**OP-3 终裁原样保留**，残留检查分层豁免（AC-5 层③）。

### 4.8 crate:: 引用适配面与旧名字面归属（QA-G2-1/QA-G2-2 落实，GATE2 v1 终裁口径）

本节为 DA 施工 diff 面的**封闭全集**：除表一与表二列明行外，六源文件（迁移后 `log/` 五文件 + `mod.rs`）无任何其他 diff；新建 `lib.rs` 与接线面（§4.5/§4.6）另计。

**表一：crate:: 跨模块引用逐行处置**（全集 20 行：必改/部分改 15、整行保留 5；位置列按迁移后路径）：

| 位置（迁移后） | 现状内容（@ `da16281`） | 处置 |
|---|---|---|
| `log/mod.rs:34-36` | `use crate::bounded::BoundedMakeWriter;` ／ `use crate::report::{ReportSink, StdReportSink};` ／ `use crate::rotate::{LogPaths, QueueDropState, RotationLimits, SizeRotatingWriter, StdFs};` | **必改** → `crate::log::` 前缀（或 `self::` 等价形式） |
| `log/rotate.rs:18` | `use crate::report::{ReportEvent, ReportSink};` | **必改** → `crate::log::report::…` |
| `log/rotate.rs:19` | `use crate::{bounded::cap_with_marker, MAX_EVENT_BYTES};` | **部分必改**：`cap_with_marker`（pub(crate)，bounded.rs:21）→ `crate::log::bounded::cap_with_marker`；`MAX_EVENT_BYTES` 经顶层再导出保留（单行内混合 `use crate::{log::bounded::cap_with_marker, MAX_EVENT_BYTES};` 或拆行均可） |
| `log/rotate.rs:38-39` | `max_bytes: crate::MAX_FILE_BYTES,` ／ `keep_files: crate::KEEP_FILES,` | **保留**（pub 常量在再导出面） |
| `log/filter.rs:16` | `use crate::{LevelSource, LogConfig, ResolvedLevel};` | **保留**（pub 类型在再导出面） |
| `log/tests.rs:19-21` | `use crate::filter/report/rotate::…` | **必改** → 模块路径部分 `crate::log::` 前缀 |
| `log/tests.rs:22` | `use crate::{build_dispatch, BuildOptions, LevelSource, LogConfig};` | **部分必改**：`build_dispatch`/`BuildOptions`（pub(crate)，log/mod.rs:173/161）不在再导出面 → `crate::log::`；`LevelSource`/`LogConfig` 保留（推荐拆行，§4.4） |
| `log/tests.rs:23` | `use crate::{KEEP_FILES, MAX_EVENT_BYTES, MAX_FILE_BYTES, QUEUE_EVENTS};` | **保留**（4 常量全在再导出面） |
| `log/tests.rs:287-288` | `assert_eq!(crate::rotate::record_cap(…), …)` ×2 | **必改** → `crate::log::rotate::record_cap`（record_cap pub(crate)，rotate.rs:22） |
| `log/tests.rs:301/310/319/326` | `let cfg: LogConfig = crate::RawLogConfig { … }` ×4 | **必改** → `crate::log::RawLogConfig`（mod.rs 私有条目；可见性经后代模块关系保持，§4.4） |
| `log/tests.rs:357` | `-> anyhow::Result<crate::ResolvedLevel>` | **保留**（pub 类型在再导出面） |

（`report.rs`/`bounded.rs` 无 crate:: 引用，实测零命中，无适配点。）

**表二：源内旧名字面归属**（全集 10 处，`grep -rn "velox-log\|velox_log" velox-log/` 实测 @ `da16281`）：

| 位置（迁移后） | 内容 | 归属（GATE2 v1 终裁） |
|---|---|---|
| `Cargo.toml:2` | `name = "velox-log"` | crate 改名随迁 → `name = "velox-common"`（§4.6）——层① |
| `log/mod.rs:1` | 自述「velox-log：velox 共享日志库…」 | 机械适配更新面 → §4.3 新口径自述——层① |
| `log/mod.rs:187` | 线程名 `"velox-log"` | **层④豁免**（OP-5 终裁保留原值） |
| `log/report.rs:7` | `//! 行格式 \`component=velox-log …\`` | **层④豁免**（291 行格式的 doc 描述，与代码字符串必须一致、同体豁免——**GATE2 v1 裁决扩充项**） |
| `log/report.rs:291` | `component=velox-log` 行前缀 | **层④豁免**（OP-5 终裁保留原值） |
| `log/rotate.rs:205` | `panic!("velox-log 仅支持 Unix 平台（NFR-7）")` | 机械适配更新面 → `panic!("velox-common log 组件仅支持 Unix 平台（NFR-7）")`（`#[cfg(not(unix))]` 路径，Unix 构建下不参与编译/执行）——层① |
| `log/rotate.rs:211` | `compile_error!("velox-log 仅支持 Unix 平台（…）")` | 机械适配更新面 → `compile_error!("velox-common log 组件仅支持 Unix 平台（NFR-7：Linux/macOS），不承诺 Windows")`（非 Unix 编译期拒绝，同上）——层① |
| `log/tests.rs:1` | 自述「//! velox-log 测试（架构 §6，G2-6 定案接口）。」 | 机械适配更新面 → `//! velox-common log 组件测试（架构 02 §6，G2-6 定案接口）。`——层① |
| `log/tests.rs:36` | 夹具前缀 `velox-log-test-{tag}-…` | 机械适配更新面 → `velox-common-test-{tag}-…`（无断言引用）——层① |
| `log/tests.rs:1202` | 夹具路径 `/tmp/velox-log-rate-test` | 机械适配更新面 → `/tmp/velox-common-rate-test`（无断言引用）——层① |

**口径注记**：

1. 表二「机械适配更新面」5 处（rotate.rs:205/211、tests.rs:1/36/1202）随 OP-7 终裁纳入机械适配边界（FR-5 层①清零）；每处均为单行文本替换、**行数守恒**，28 例与 03 §3.4 清单的对应关系不受影响；
2. **层④豁免清单由 2 处扩为 3 处**（report.rs:291 + log/mod.rs:187 + report.rs:7）：扩充项 report.rs:7 系 291 行格式的文档化描述，与代码字符串同体一致（GATE2 v1 评审裁决）；01 层④清单文本冻结不回改，其「按 OP-5 默认豁免」引用即指向本终裁口径，GATE3 按 01 AC-5④ + 本表执行；
3. 全部字面更新**无测试断言依赖**（rotate.rs 两处在 Unix 构建下不参与编译/执行；tests.rs 三处无 assert/expect 引用，已实测），行为不变量零影响；
4. 层②（活文档）与层③（历史规格）处置见 §4.7（OP-3/OP-4/OP-6 终裁）。

## 5. 迁移与实施步骤（DA 施工序列）

1. `git mv velox-log velox-common`；`git mv velox-common/src/lib.rs velox-common/src/log/mod.rs`；其余四源文件 + tests.rs `git mv` 入 `src/log/`（保留历史）；
2. 新建 `src/lib.rs`（§4.2 全文）；`log/mod.rs` 自述与 import 适配（§4.3、§4.8 表一）；`log/rotate.rs` import 适配与平台错误文本更新（§4.8 表一/表二）；`log/filter.rs`/`log/bounded.rs`/`log/report.rs` 原样不动（filter.rs:16 crate:: 引用经再导出恰好可保留）；
3. `log/tests.rs` 适配：import/内联路径（§4.4、§4.8 表一）+ 自述与夹具字面更新（§4.8 表二）；
4. `velox-common/Cargo.toml`：name/description 更新（依赖与元数据继承不变）；
5. 五包 `Cargo.toml` + 源码/测试 use 与路径替换（§4.5 全表，含 5 处注释字面）；
6. 根 `Cargo.toml` members 与依赖表更新；`cargo check --workspace` 让 lock 随改名重生成；
7. 验证：五门槛（build / test `--workspace --no-fail-fast` / fmt --check / clippy -D warnings）+ `bash velox-demo/scripts/acceptance.sh` + `cargo build --workspace --locked` + AC-5 分层 grep（层①②清零、层③豁免核对、**层④三处豁免核对**）+ 28 例对账；
8. 文档：新增 ADR 0003（含统一 OP-1~9 终裁结论引用）+ 0002 注记（§4.7）；
9. 提交：结构化少量提交（迁移+适配+接线可一提，文档单独一提均可）；**提交 diff 不得含** `velox-config/src/limit.rs`、`_pipeline-state.md`、`logs/`、`data/`、`velox-mono/docs/brd/`（NFR-3）。

## 6. 测试策略建议与 AC 验收对照（TAD v1 对齐合同）

| AC | 架构侧落地 | 判定命令/证据 |
|---|---|---|
| AC-1 | §4.1 布局 + §4.6 接线 | 根 members、`ls velox-log/` 不存在、`cargo metadata` 依赖图 |
| AC-2 | §4.2 显式再导出 7 API（含 LevelSource）+4 常量、§4.3/4.4/4.8 列明适配外零改动搬移 | API 面对照清单、`cargo test -p velox-common` 28/28、用例名对账（03 v1 §3.4） |
| AC-3 | §4.5 全表（含测试资产与注释字面） | 双形式 grep `velox-log\|velox_log`（五包 src+tests）、逐包 Cargo.toml、build 零警告 |
| AC-4 | §4.6 lock 同提交 | `grep "velox-log" Cargo.lock` 清零、`cargo build --workspace --locked` |
| AC-5 | §4.7 分层口径 + §4.8 表二归属 | 层①②双形式 grep 清零；层③ OP-3 豁免核对；**层④三处豁免核对（report.rs:291 / log/mod.rs:187 / report.rs:7，OP-5 终裁）** |
| AC-6 | §4.7 ADR 0003（含 OP 终裁引用）+ 0002 注记 | 活文档「现行 crate 名」口径核对；architecture/README 维持零旧名 |
| AC-7 | §4.1 组件化布局 | 新增平级组件改动面审视（lib.rs 一行 + 新目录）；无空壳占位 |
| AC-8 | §3 零回退机制 + §5 步骤 7/9 | 五门槛 + acceptance.sh 全绿；28/28；提交 diff 文件清单核对 |

执行口径：全量回归用 `cargo test --workspace --no-fail-fast`（本机 cargo 1.97 默认 fail-fast 会截断全量）；分 crate 快筛 `cargo test -p velox-common`；已知 flaky `defaults_match_contract` 按 **OP-9 终裁双向基线预检 + 命中归属判定** 处理（demo 既有，不计本 feature 缺陷）。

**AC-2 计数口径注记（QA-G2-3 统一）**：本架构与 03 v1 均按「7 项 API（含 LevelSource）+ 4 常量」表述；01 AC-2 的「6 项 API」系将关联枚举 `LevelSource` 计入 `ResolvedLevel` 名下的等价口径（LevelSource 仅经 ResolvedLevel 关联返回，不独立对外消费）。两口径同义、不构成需求偏差，**以 11 项再导出封闭清单为唯一判定面**。

## 7. 备选方案与取舍

| 方案 | 取舍 |
|---|---|
| **A. `src/log/` 组件目录 + 顶层显式再导出（选定，OP-1 终裁确认）** | 组件边界清晰、扩展位结构化、五包 diff 最小 |
| B. 平铺 `src/`（log.rs + 四模块直接挂顶层） | 无法表达「log 是组件」的边界，新增组件时顶层污染，否决 |
| C. 保留 velox-log 薄壳 shim（deprecation 再导出） | 违反意图原文「不再作为独立 crate 存在」（01 §6.4/OP-2 终裁），workspace 内部库无外部消费者，否决 |
| D. 顶层 `pub use log::*` glob 再导出 | 内部模块名泄漏到顶层路径、可见面扩大（FR-2 禁止；OP-1 终裁否决维持），否决 |
| E. 28 例测试上移 workspace `tests/` | `pub(crate)` 条目（FileOps/FaultFs 注入链）crate 外不可见，破坏注入式设计（§4.4），否决 |
| F. `pub(in crate::log)` 收敛内部可见性 | 技术可行但属无行为收益的机械 diff（~数十处），留待多组件落地时按需执行，否决（本期） |

## 8. 风险与工作量评估

| 风险 | 等级 | 缓解 |
|---|---|---|
| import/内联路径适配遗漏 | 低 | 编译期即暴露（`cargo check`）；§4.8 表一已给全集逐行清单（含 v1 遗漏的 mod.rs:34-36、rotate.rs:18-19 与 tests.rs 内联路径），无枚举盲区 |
| 列明字面更新被误判为「行为改动」或反向漏改 | 中 | §4.8 表二逐处给出归属、更新目标文本与终裁依据，均无断言依赖；层④三处豁免口径闭环 AC-5/TC-07/TC-11 判定 |
| `pub(crate)` 语义变化被误读为「可见性扩大」违规 | 中 | §4.2 显式声明外部可见性不变 + 语义注记，GATE3 评审有据可依 |
| ADR 撞号（两个 0002）被误判为本 feature 缺陷 | 低 | §4.7 如实记录来源（e1a8738），遗留交上游 |
| 已知 flaky 干扰全量回归结论 | 中 | OP-9 终裁双向基线预检 + 归属判定（03 v1 TC-14） |
| lock 重生成引入无关版本漂移 | 低 | 仅 crate 改名求解，不升级任何版本；`--locked` 构建复核 |

工作量：DA 施工约 0.5 天（含全量回归）；无外部依赖引入、无数据迁移。

## 9. 对待确认问题的处置与限域移交（统一 OP 表，GATE2 v1 终裁回写）

> 03 v0 原用 OP-1~OP-7，与 01 的 OP-1~OP-6 在 5/6 撞号。本节给出**统一编号**（01 的 OP-1~6 语义不变，03 旧 OP-5/6/7 顺延为 OP-7/8/9）。**终裁权归 F-GATE2，本轮 v2 已将 GATE2 v1 首轮终裁全文回写如下**（裁决原文见 `02-architecture-review.md` §5）。

| 统一编号 | 议题 | 本架构建议 | **GATE2 v1 终裁** |
|---|---|---|---|
| OP-1 | 五包接入形态 | 顶层显式再导出（§4.2），组件路径并存 | **采纳**：顶层显式再导出（§4.2 全文给定），组件路径 `velox_common::log::X` 并存可达；再导出清单 11 项为**封闭清单**，glob 否决（§7-D）维持 |
| OP-2 | 是否保留 shim | 完全移除（§4.1/§7-C） | **采纳**：完全移除，无 shim（§7-C 否决维持） |
| OP-3 | 历史规格回溯修订 | 原样保留（§4.7-6） | **采纳**：历史规格原样保留，层③豁免 |
| OP-4 | ADR 0002 处置 | 新增 0003 + 0002 顶部注记，正文不改写（§4.7-2） | **采纳**：新增 ADR 0003 + 0002 顶部注记、正文不改写；**QA-3 仲裁闭环**——GATE1 提示「OP-4 若采纳默认方案须补新增 ADR 文件产出项」，本关口确认「新增 velox-mono/docs/adr/0003-log-to-common.md」为**正式产出项**（已落实于 §4.7-1 内容清单、§5 步骤 8 施工序列、§6 AC-6 判定命令，03 TC-15① 同步覆盖）；01 §8.2 不必回改 |
| OP-5 | 行为字符串（component=velox-log/线程名） | 保留原值（§4.6） | **采纳**：行为字符串保留原值，层④豁免；**清单扩充（本关口裁决）**——层④由 report.rs:291 + log/mod.rs:187 两处扩为三处，新增 report.rs:7（291 行格式的 doc 描述，与代码字符串必须一致、同体豁免）；rotate.rs:205/211 与 tests.rs:1/36/1202 不入层④，按 §4.8 表二归机械适配更新面（层①清零） |
| OP-6 | addlog 历史术语（subsystems/development） | 不动，仅核对准确性（§4.7-4） | **采纳**：addlog 历史术语不动，仅核对描述行为准确性 |
| OP-7 | 测试组织与适配边界（原 03 OP-5） | 整体随迁 crate 内；仅机械适配；`-p velox-common` 口径（§4.4） | **采纳**：测试整体随迁 crate 内 + 仅机械适配 + `-p velox-common` 口径；「机械适配」边界按本 v2 写全——import/内联路径（§4.8 表一）+ tests.rs 自述与夹具字面（§4.8 表二列明 3 处） |
| OP-8 | `scripts/test.sh` test 阶段加 `--no-fail-fast`（原 03 OP-6） | 不纳入本期（§6 执行口径） | **采纳**：不纳入本期（scripts/test.sh 不改，与 NFR-2「脚本零修改」自洽；scripts/test.sh:51 现状实测无 --no-fail-fast），全量回归直跑 `cargo test --workspace --no-fail-fast` 留痕，脚本微调另行处理 |
| OP-9 | flaky `defaults_match_contract` 基线协议（原 03 OP-7） | 双向基线预检 + 归属判定（§6） | **采纳**：flaky 双向基线预检 + 命中归属判定，不阻断本 feature 结论（demo 既有问题不计本 feature 缺陷） |

**终裁总注记**：除 OP-4/OP-5 附带细化外，全部采纳建议默认方案；**改判联动口径（01 AC-5③④ 的「若上游改判」条件分支）随采纳失效**，一律按采纳口径执行（01 冻结文本不回改）。QA-3（OP-4 新增 ADR 产出项提示）经 GATE2 v1 首轮仲裁闭环（见 OP-4 行）。

## 10. v2 返工落实对照（供 GATE2 复审核验）

| 评审要求（02-architecture-review.md） | 本 v2 落实位置 |
|---|---|
| QA-G2-1 / 修改清单 1：diff 面枚举补全 + 「逐字节不变」精确化 + 「恰好可保留」甄别 | §3 步骤 2（diff 面全集）、§4.3-2（mod.rs:34-36 import 适配）、§4.3-3（精确逐字节口径）、§4.4（tests.rs 逐行处置，含 pub(crate) 项必改甄别）、§4.8 表一（20 行全集：必改 15、保留 5） |
| QA-G2-2 / 修改清单 2：6 处字面归属 + 层④扩三处 + 精确口径联动 | §2（字面全集 10 处实测）、§4.8 表二（逐处归属与更新目标文本）、§4.6（层④三处 + 改判分支删除）、§4.4/§3 零回退机制句（「除 §4.8 列明外」精确口径）、§9 OP-5 行（扩充裁决回写） |
| QA-G2-3 / 修改清单 3：AC-2 计数统一 + ADR 0003 补 OP 终裁引用 | §6 计数口径注记、§6 AC-2 行、§4.7-1（「引用统一 OP-1~9 终裁结论」） |
| §5 终裁回写 + §4/§6 口径联动 | §9 全表（OP-1~9 终裁 + QA-3 闭环 + 改判分支失效注记）、§4.2（OP-1 终裁采纳）、§4.6（OP-5 三处）、§4.7（OP-3/4/6 终裁）、§6（AC-5 层④三处、OP-8/OP-9 终裁口径）、§8（风险表同步）、03 §4 OP-5 行（层④扩充同步，见本轮完成说明） |
