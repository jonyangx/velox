# 验收报告：demo-hygiene（遗留修复流验收记录）

> 工序：F-GATE3 验收（遗留修复流，无完整 01/02/03；验收依据 `log-to-common/05-acceptance.md` §5 QA-1/QA-2 与流水线授权）；验收日期：2026-11-27。
> 验收人：QA（全新独立会话，CLI_SELECTED=pi 原生执行）；方式：04-test-report.md 证据链核验 + 只读 git/脚本抽查，不重跑测试。
> 证据源：`docs/specs/demo-hygiene/04-test-report.md`（波次38 报告 + 波次40 复测轮）SHA-256=`2b49e5ffa35879fbf26ac1d490d48b07cb72a5cbcc600546259516aca8d6aa3f`（与任务锁定值一致）；仓库 develop HEAD=`b2b9a60f786b363cf06f821139f3855896fc5b13`。
> 修复提交链（git 只读核对，按时间序）：`04dc9b1`（fix(demo)：验收启动前清理覆盖 velox-config SQLite 持久化，仅 acceptance.sh）→ `434f0c1`（test(demo)：demo-consumer 配置测试以 env 清理夹具根治并行互踩，仅 consumer/src/config.rs 测试部分）→ `46e1a84`（fix(demo)：验收脚本运行状态隔离根治跨轮 registry 残留 BUG-A1，仅 acceptance.sh +44/-17）。

## 1. 验收结论

**通过（PASS）。** 一句话理由：QA-1/QA-2 两问题的修复均经 TA 波次38 与波次40 两轮独立实跑验证闭合（QA-2 十轮并行 + workspace 全量；QA-1 修复后紧接两轮验收全 PASS 且上轮失败点逐项复核），BUG-A1 修复验证无新缺陷，修复链零产品代码改动、隔离机制在脚本中实证在位，遗留=无。

## 2. 两问题修复验证核验（对照 04 报告逐项）

### 2.1 QA-2（demo-consumer 配置测试并行 env 竞态）——闭合

- 修复 `434f0c1`：`with_env_cleaned` 持 `ENV_LOCK` 并进出清理 9 个 env 键，4 个配置用例全部进入夹具（TA 波次38 只读核对在位）。
- 独立验证（波次38）：consumer 默认并行连续 **10 轮各 11/11 全绿**（逐轮 exit 0，`A-consumer-01..10.log` 在案）+ `cargo test --workspace --no-fail-fast` **143/143 全绿**、无 `0.0.0.0:19999` 泄漏失败；`cargo build --workspace --locked`、fmt、clippy 全绿。
- 回归确认（波次40）：默认并行抽测 11/11 全绿。
- 诚实口径保留：有限轮次不声称「任何调度下绝无竞态」——予以认可，不构成放行障碍。

### 2.2 QA-1（验收脚本运行状态隔离 / BUG-A1）——闭合

- **波次38 发现过程诚实**：第 1 轮 PASS（27.370s，exit 0，4.3 builtin 已证）后**紧接第 2 轮**在 4.2 失败（期望 1、实际 2，exit 1，4.3 未到达）——未以人工清库/等 TTL 换取绿结果，据实立 BUG-A1（registry JSON 快照跨轮恢复旧实例与新注册并存，中等级测试资产缺陷），未误判为产品持久化缺陷。
- **修复 `46e1a84` 机制本关口只读实证在位**：`ACCEPTANCE_RUNTIME="$(mktemp -d …/velox-demo-acceptance.XXXXXXXX)"` 独占运行目录；`VELOX_REGISTRY__PERSISTENCE__DATA_DIR` 与 `VELOX_CONFIG__STORAGE__DATA_DIR` 显式指向隔离目录；`trap cleanup EXIT`（含 INT/TERM 退出码保护）收尾 `rm -rf`——registry/config 状态与 logs/pid 全部落本轮临时目录，第 2 轮启动时不存在任何前轮快照可恢复。
- **独立复测（波次40）逐项核验**：
  - 紧接两轮均 **5/5 断言全过、PASS 横幅、exit 0**（23.758s / 23.769s）——上轮 4.2 失败点未复现；
  - 第 2 轮 4.2 `demo-consumer 健康实例数=1：1`（恰 1 个，无旧实例并存）；4.3 `直连 greeting template_source：builtin`；
  - 隔离运行目录生效：两轮独立 mktemp 目录、收尾自清理（运行后该前缀目录数=0）、用户 data/logs/.run 零文件写入；
  - 进程/端口零残留（7 服务端口无 LISTEN、pgrep 无服务进程）；
  - 数据保护/恢复：before/restored 逐文件 SHA-256 复核一致（registry 快照 `a9b6811c…` 与波次38 记录值交叉一致）。

## 3. 分支与提交检查

- 三笔修复提交均为 Conventional Commits，文件范围与说明逐一吻合（git show 核对：`04dc9b1`/`46e1a84` 仅 `velox-demo/scripts/acceptance.sh`，`434f0c1` 仅 `velox-demo/consumer/src/config.rs`）；**零产品代码改动**（registry/config/mesh/provider/consumer 产品源码未动），符合「不得改产品持久化语义规避缺陷」的修复约束。
- 波次40 复测覆盖 HEAD=`b2b9a60`，其后本流无新代码提交；改动均为脚本隔离逻辑，无密钥/token/调试残留。

## 4. 问题清单与遗留盘点

| 编号 | 处置 |
|---|---|
| QA-2（demo-consumer 配置测试并行 env 竞态 flaky） | **已修复且验证关闭**（`434f0c1`；10 轮并行 + workspace 143/143 + 复测抽测确认） |
| QA-1（验收脚本运行状态隔离，含 SQLite 清理与 BUG-A1 跨轮 registry 残留） | **已修复且验证关闭**（`04dc9b1` + `46e1a84`；紧接两轮 5/5 PASS、上轮失败点逐项复核） |
| BUG-A1（registry 快照跨轮恢复致第二轮 4.2 失败，测试资产） | **已修复且验证关闭**（`46e1a84`；无 BUG-A2 级新缺陷） |

**遗留=无。** 有限轮次证据口径（紧接两轮验收、10 轮并行）在 04 报告中如实声明，不列为遗留。

## 5. 验收留痕

本关口仅新建本文件；未修改 04 及任何产品/测试资产，未运行构建/测试/验收脚本，未执行任何 git 写操作。04 报告按流水线指令留终态 docs 收口统一入库。

PIPELINE demo-hygiene GATE3 PASS QA-1/QA-2/BUG-A1 修复经波次38+波次40 两轮独立实跑验证闭合（紧接两轮验收5/5 PASS exit0、round2 4.2恰1实例、4.3 builtin、mktemp隔离运行目录生效、数据恢复哈希一致；consumer并行10轮+workspace 143/143全绿），修复链04dc9b1→434f0c1→46e1a84零产品代码改动，遗留=无（波次41 QA核验）
