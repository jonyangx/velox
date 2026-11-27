# 测试报告：demo-hygiene 独立修复验证（波次38）

> 工序：F-TA-E / MODE=EXECUTE；分支：`develop`；覆盖 HEAD：`eb28fcdb55dc3de15fb98a617a3147df1c0afeb1`。
> 本遗留修复流无完整 01/02/03，验收直接依据 `log-to-common/05-acceptance.md` §5 QA-1/QA-2 与本次授权；不虚构规格或用例编号。
> 修复提交：QA-1=`04dc9b14ed55144d837b5c07c575f3d1905e0899`（仅 acceptance.sh）；QA-2=`434f0c19d08e6b8accf631af04cdb8b6535d84fa`（仅 consumer/config.rs 测试）。以下均为 TA 独立实跑，不采用 DA 自验作为本轮证据。
> 证据根：`/tmp/velox-ta-wave38.nKWMoV40`；各命令 `.json` 保存 argv、起始 epoch、单调时钟耗时、真实退出码与 `.log` 绝对路径。

## 1. 测试结论

**不通过。** QA-2 独立修复验证通过；QA-1 的 SQLite 清理改动已获静态与清理结果支持，但“两轮连续验收均通过、第二轮 4.3 builtin”未完成，不能正式确认 QA-1 完整闭合。

- consumer 默认并行连续 10 轮各 **11/11** 全绿，workspace **143/143** 全绿；build --locked、fmt、clippy 全绿。
- demo 验收第一轮 **PASS，exit 0，27.370s**；紧接第二轮 **FAIL，exit 1，2.378s**，在 **4.2** 因 consumer 健康实例数期望 1、实际 2 中止，尚未执行 4.3。
- 新增 **BUG-A1：中，测试资产**。registry JSON 快照跨轮恢复未过 TTL 的旧 consumer，叠加新注册导致实例数断言失败。产品持久化行为符合既有语义；不能将该失败归为原 SQLite 模板残留，也不能以人工清除 registry 数据使两轮变绿。
- 两轮结束后 SQLite 主库及 -wal/-shm 均不存在，服务端口无监听残留。原有 data/logs/.run 已按哈希恢复；未修改任何产品或测试源码/脚本。

## 2. 环境与档位执行说明

- macOS 27.2.1（26B131）、arm64、Apple M4、10 CPU、32 GiB；rustc 1.97.1 / cargo 1.97.1，使用仓库锁定工具链；bash 5.3.20。
- 开工 HEAD 与任务一致；暂存区空；既有 F3 报告修改与未跟踪 BRD/流水线状态保留。F3 报告 SHA-256=`e3131690be62695b92dd9bfb9c79501636a41935771c1d0a8b79d07084f8ea73`。
- 开工无 cargo/rustc/验收/e2e/服务进程，8100/8101/8200/8300/9000/9001/9100 空闲；用户原有其他端口与进程未触碰。
- 子命令去除继承的 `VELOX_*` 与 `CARGO_TARGET_DIR`，统一 `RUST_LOG=warn`；`RUST_TEST_THREADS` 未设置，consumer 测试没有传 `--test-threads`，使用默认并行。

| 档位 | 执行/触发依据 | 内容与成本 |
|---|---|---|
| T0 | 必跑；直接验证 env 竞态与构建门槛 | consumer 默认并行 ×10；build --locked、fmt、clippy；详见 §3 |
| T1 | 触发：脚本装配与运行状态清理变化 | 并入两轮真实服务验收，未单独重复启动 |
| T2 | 触发：任务明确要求全 workspace、不静默过滤失败 | `cargo test --workspace --no-fail-fast`，143/143，5.652s |
| T3 | 触发：QA-1 只能由连续真实链路验证 | acceptance 连续两轮，27.370s + 2.378s；第二轮真实失败保留 |

无跳档、无降级；所有执行均先于 B1/B2，无与性能采样交错的测试。

## 3. 命令、耗时、退出码与逐项证据

| 命令 | 结果 / 退出码 | 单调耗时（秒） | 原始日志（证据根下） |
|---|---|---|---|
| `cargo test -p demo-consumer` ×10 | 各 11 passed、0 failed、0 filtered，均 exit 0 | 0.129 / 0.076 / 0.073 / 0.074 / 0.076 / 0.130 / 0.127 / 0.074 / 0.076 / 0.072 | `A-consumer-01.log` 至 `A-consumer-10.log`，对应同名 `.json` |
| `cargo test --workspace --no-fail-fast` | 143 passed、0 failed，exit 0 | 5.652 | `A-workspace.log` |
| `cargo build --workspace --locked` | PASS，exit 0 | 0.454 | `A-build.log` |
| `cargo fmt --all --check` | PASS，exit 0 | 0.129 | `A-fmt.log` |
| `cargo clippy --workspace --all-targets -- -D warnings` | PASS，exit 0 | 0.183 | `A-clippy.log` |
| `bash velox-demo/scripts/acceptance.sh` 第1轮 | 5/5 完成，PASS，exit 0；4.3 builtin 已证 | 27.370 | `A-acceptance-1.log` |
| 同一命令第2轮，紧接前轮、不额外清库 | 4.2 失败，exit 1；4.3 未到达 | 2.378 | `A-acceptance-2.log` |

### QA-2：独立确认闭合

只读检查修复：`with_env_cleaned` 持 `ENV_LOCK`，进出清理声明的 9 个 env 键；4 个配置用例（defaults / TOML / env 优先级 / 非法数值）均进入夹具。10 次独立默认并行运行均为 11/11，workspace 运行中同目标亦 11/11，无 `0.0.0.0:19999` 泄漏失败。本轮支持已知并行竞态修复，不声称有限轮次能证明任何调度下绝无竞态。

### QA-1：清理机制有证据，完整连续验收未闭合

只读检查 acceptance.sh 启动前与 EXIT cleanup 均删除 `data/demo.json`、`data/velox-config.db`、`-wal`、`-shm`。第1轮原始输出包含：

```text
[ ok ] 直连 greeting template_source：builtin
[ ok ] provider 模板热更生效：config_center
[ ok ] ════════ velox-demo 验收 PASS ════════
```

两轮结束后的 `A-cleanup-1.json` / `A-cleanup-2.json` 四路径存在性均为 false。两轮之间仅执行只读进程/端口与文件存在性检查，**没有人工删库、删 registry 快照或等待 TTL 来掩盖缺陷**。第二轮在 4.2 即停止，无法补造其 4.3 builtin 证据。

## 4. 全量回归与数据恢复

workspace 143 例分布：demo-consumer 11、demo-provider 5、velox-common 28、velox-config 单元 35 + 集成 1、velox-mesh 4、registry lib 38 + compat 2 + persistence 8 + watch 11；另空 binary/doc-test 目标均成功，未过滤失败。

运行前将既有 root `data`、`logs`、`.run` 移至系统临时目录保存原目录，运行于新建空目录；两个 acceptance 共用同一运行状态，未在两轮之间替换或清理。完成后将本轮生成目录移入 `A-runtime/{data,logs,.run}.generated` 留证，并原样移回原目录。`A-runtime/before.json` 保存逐文件 SHA-256，`restored.json` 表示逐项哈希复核一致；原 data 的 registry 快照 SHA-256=`a9b6811c94c2428f345568a26bde816489239f4427a37eb4ce2522de71e76688` 已恢复。

每轮 `A-after-1/2.processes.txt` / `.ports.txt` 保存进程与端口快照，7 个服务端口均空闲；`A-restored.*` 保存恢复后现场。只处理本任务生成状态，未终止其他进程。A 完成全部清理/恢复后才开始 B1。

## 5. 缺陷清单

### BUG-A1（中，测试资产）：registry 持久化残留使紧接第二轮验收在 4.2 失败

- 复现：保护既有运行数据后，以空运行目录运行 `bash velox-demo/scripts/acceptance.sh`；第1轮 PASS 后立即运行同命令，不进行额外清库。
- 期望：每轮隔离前轮运行状态，两轮均完成至 5/5，第2轮 4.3 仍为 builtin。
- 实际：第2轮 4.2 `demo-consumer 健康实例数=1：期望 '1'，实际 '2'`，exit 1。响应保留旧 id=`d72938a0-6e14-41a4-ac2b-629e41b5457d`（heartbeat age=3s）与新 id=`06493228-4e0e-469b-8d16-d56caacb219a`（age=0s），均 healthy=true。
- 证据：`A-acceptance-2.log` 原始完整响应；`A-runtime/data.generated/registry/registry-state.json` 含同两 id，last_heartbeat_epoch 分别 `1795751085`、`1795751088`。第1轮 cleanup 对 consumer 使用 SIGKILL，未主动注销；脚本清理配置库但保留 registry 快照，第二轮短 TTL6 窗口内启动恢复旧实例，与观察一致。
- 归属/建议：交 DA 完善**测试脚本的 registry 状态隔离**，不得改产品持久化/恢复语义来规避。修复后重新做紧接两轮；本轮不改脚本、不以额外人工清理换取绿结果。

## 6. 未执行/无法验证项与局限

- QA-1 第二轮 4.3 builtin 与其后链路未执行：第二轮在 4.2 因 BUG-A1 中止；原 SQLite 残留路径未再观察到，但完整 QA-1 验收闭合证据不足。
- QA-2 已独立确认，新增功能断言失败 0、测试资产缺陷 1（中），无环境阻塞。A 的业务结论不通过不构成 CLI 故障。
- 旧 F1/F4 验收报告、F3 报告与所有规格均未修改。仅新增本报告；未暂存、未提交。

CLI_RESULT role=TA primary=pi actual=pi attempt=1/2 status=OK reason=无 logs=/tmp/velox-ta-wave38.nKWMoV40
PIPELINE demo-hygiene TAE OK

---

## 测试报告：demo-hygiene 独立复测（波次40）

> 工序：F-TA-E / MODE=EXECUTE（BUG-A1 修复后第 1 轮独立复测）；分支：`develop`；覆盖 HEAD：`b2b9a60f786b363cf06f821139f3855896fc5b13`。
> 复测对象：`46e1a84430f3d0f89a32939164c5cd53baf8e2b0`（BUG-A1 修复：仅 acceptance.sh +44/-17，mktemp 独占运行目录隔离 registry/config 状态与 logs/pid、自管 pid 生命周期）；`434f0c1`（QA-2）上轮已独立闭合，本轮仅抽测回归确认、不重复 10 轮。
> DA 自验证据（两轮 exit0 等）仅作背景对照，以下全部为本轮 TA 独立实跑。
> 证据根：`/var/folders/ny/sl3tct6s4p9789fk4xsytd_r0000gn/T/velox-ta-wave40.UeNZ2wdFsT`；执行环境同波次38（macOS 26B131、arm64、Apple M4、10 CPU、32 GiB；rustc/cargo 1.97.1 仓库锁定工具链）。

## 复测轮结论

**通过；QA-1 判定闭合（BUG-A1 修复验证成立，无新缺陷）。**

- 独立实跑 `bash velox-demo/scripts/acceptance.sh` **紧接两轮**：两轮均 **5/5 断言全过、`══ velox-demo 验收 PASS ══` 横幅、exit 0**（23.758s / 23.769s）——上轮第 2 轮 4.2 失败的 BUG-A1 未复现。
- 第 2 轮逐项核对：4.2 `demo-consumer 健康实例数=1：1`（**恰 1 个**，无旧实例并存）；4.3 `[ ok ] 直连 greeting template_source：builtin`。
- 隔离运行目录生效：两轮分别使用独立 mktemp 目录 `velox-demo-acceptance.zE0MtzCC` / `.mNJ427Lq`（脚本日志原样打印），收尾自清理（运行后 tmp 下该前缀目录数=0）；本轮用户 data/logs/.run 占位目录**零文件写入**（对照：上轮脚本以仓库根为 cwd 落快照）→ 无跨轮 registry JSON/SQLite 状态恢复路径。
- 进程/端口零残留（7 个服务端口 lsof 无 LISTEN，pgrep 无服务进程）；用户数据原样恢复、逐文件哈希一致。
- 静态门槛一次全绿：`cargo build --workspace --locked`、`cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`；consumer 默认并行抽测 11/11 全绿（QA-2 回归确认）。
- 无新增缺陷（无 BUG-A2…）；QA-1 修复预算第 2 轮未消耗。

## 2. 命令、耗时、退出码与逐项核对

| 命令 | 结果 / 退出码 | 单调耗时（秒） | 原始日志（证据根下） |
|---|---|---|---|
| `env -u CARGO_TARGET_DIR RUST_LOG=warn bash velox-demo/scripts/acceptance.sh` 第 1 轮 | 5/5 完成，PASS 横幅，exit 0 | 23.758 | `A-acceptance-1.log` |
| 同一命令**紧接**第 2 轮（两轮之间零干预、不清理） | 5/5 完成，PASS 横幅，exit 0 | 23.769 | `A-acceptance-2.log` |
| `cargo build --workspace --locked` | PASS，exit 0 | 0.198 | `A-build.log` |
| `cargo fmt --all --check` | PASS，exit 0 | 0.216 | `A-fmt.log` |
| `cargo clippy --workspace --all-targets -- -D warnings` | PASS，exit 0 | 0.276 | `A-clippy.log` |
| `cargo test -p demo-consumer`（默认并行，抽测 1 轮） | 11 passed / 0 failed，exit 0 | 0.230 | `A-consumer-01.log` |

第 2 轮关键断言原文（`A-acceptance-2.log`）：

```text
[ ok ] demo-provider 健康实例数=1：1
[ ok ] demo-consumer 健康实例数=1：1          ← 4.2 恰 1 个（上轮实际 '2' 失败点）
[ ok ] 直连 greeting template_source：builtin  ← 4.3
[ ok ] ════════ velox-demo 验收 PASS ════════
```

逐项核对表：

| 复测项 | 要求 | 实测 | 判定 |
|---|---|---|---|
| 两轮 5/5 PASS 横幅 | 两轮均达 | `A-acceptance-1/2.log` 均含 `步骤 5/5：全部断言通过` + PASS 横幅 | ✔ |
| 两轮 exit 0 | 0/0 | 0 / 0 | ✔ |
| 第 2 轮 4.2 恰 1 个 consumer 健康实例 | =1 | `健康实例数=1：1` | ✔ |
| 第 2 轮 4.3 直连 builtin | template_source=builtin | 原文断言通过 | ✔ |
| 隔离运行目录生效 | 无跨轮 registry/SQLite 状态恢复 | 两轮独立 mktemp 目录；本轮无任何 `期望 '1'，实际 '2'`；脚本启动前清理+EXIT 收尾均在隔离目录内 | ✔ |
| 进程/端口零残留 | 无 | `A-after.processes.txt`（pgrep 空）、`A-after.ports.txt`（7 端口无 LISTEN） | ✔ |
| 数据恢复哈希一致 | 逐文件一致 | `A-runtime/restored.json` 复核 MISMATCH/MISSING=无 | ✔ |

## 3. QA-1 最终判定：闭合（依据）

- **BUG-A1 复现链逐环节被修复阻断**：上轮链条=第 1 轮 consumer SIGKILL 未注销 → registry JSON 快照存旧实例于用户 `data/` → 第 2 轮短 TTL6 窗口恢复旧实例与新注册并存 → 4.2 实际 2。本轮：①快照落本轮 mktemp 独占目录（`VELOX_REGISTRY__PERSISTENCE__DATA_DIR` 显式覆盖，`A-acceptance-*.log` 启动 env 原样可见）；②config SQLite 同理落隔离目录；③运行目录收尾 `rm -rf` 自清理，第 2 轮启动时**不存在任何前轮快照可恢复**；④用户 data/logs/.run 全程零读写（占位目录 0 文件实证）。4.2 双实例失败点两轮均恰 1，4.3 第 2 轮 builtin 已取证。
- 与上轮相同的诚实口径：连续两轮 PASS 属有限轮次证据，不声称穷尽所有调度；但上轮失败路径（同命令紧接两轮）本轮按原样复测通过，QA-1 的验收口径（QA 提出：紧接两轮均过且第 2 轮 4.3 builtin）已满足 → **闭合**。

## 4. 数据保护与恢复（沿用波次38 做法）

- 运行前逐文件 SHA-256 快照 `A-runtime/before.json`：data 1 文件（`registry/registry-state.json`=`a9b6811c94c2428f345568a26bde816489239f4427a37eb4ce2522de71e76688`，与波次38 报告记录值一致）、logs 6 文件、.run 空；原目录移至证据根 `A-runtime/userdata-backup/`，原地留空占位以侦测脚本写入。
- 测试后恢复原目录，`A-runtime/restored.json` 逐文件复核：**MISMATCH/MISSING=无，EXTRA=无**。
- 未修改任何产品/测试源码与脚本；未暂存、未提交；F3 报告与 BRD/流水线状态未触碰。

## 5. 局限

- QA-2 仅抽测 1 轮并行（上轮 10 轮 + workspace 全绿已闭合，本轮为回归确认）；有限轮次不构成「任何调度下绝无竞态」的证明（与上轮口径一致）。
- 连续两轮验收通过证明 BUG-A1 修复有效；同样属有限轮次证据。

## 6. 证据绝对路径

- 证据根：`/var/folders/ny/sl3tct6s4p9789fk4xsytd_r0000gn/T/velox-ta-wave40.UeNZ2wdFsT`（含 §2 全部日志、运行前后进程/端口快照、before/restored 哈希）。

CLI_RESULT role=TA primary=pi actual=pi attempt=1/2 status=OK reason=无 logs=/var/folders/ny/sl3tct6s4p9789fk4xsytd_r0000gn/T/velox-ta-wave40.UeNZ2wdFsT
PIPELINE demo-hygiene TAE OK
