# 验收报告：velox-client 多语言客户端子系统（003-velox-client）

> 变更身份：CHANGE_ID=003-velox-client ｜ TRACK=brd ｜ 风险档=Standard（全部验收条目）｜ DOMAIN_ID=001-client-access ｜ 路径变体=完整
> 验收关口：F-GATE3（MODE=FINAL-ACCEPTANCE）｜ 代码工作树 `/Users/jon/opensource/velox-003-velox-client`（分支 `feature/003-velox-client`，HEAD=8f41f3c，工作树干净）｜ 文档根 `/Users/jon/opensource/velox`
> 提交区间：ab95c5e..8f41f3c（12 提交）｜ 输入：01-requirements.md / 02-architecture.md / 03-test-cases.md（v1 定稿）/ 04-test-report.md（§1~§8）/ semantic-spec.md v1.0 / ADR-0007 / GATE1+GATE2 评审报告
> QA 独立复跑取证：`cargo test --workspace` = 280 passed / 0 failed / 11 ignored；`pytest -m "not cons"` = 64 passed / 7 skipped；`bash velox-demo/scripts/acceptance.sh` = EXIT=0 / 41 [ok] / 0 fail（详见 §4）。

## 1. 验收结论

**有条件通过**——AC-1~AC-16 全部满足，五件套 + semantic-spec + 治理三件齐备非空，常规轮 6 项确定性缺陷（BUG-1~6）已在 04 §7 复验全部通过且新缺陷 0，终验轮（§8）针对最终提交 8f41f3c 的 T2 全量回归与 T3 e2e 有实跑结果、长稳降级有合规留痕；QA 独立复跑三项关键命令与报告完全一致。遗留的环境项（BUG-7 goenv shim）、S3 强断言、NFR-3 严格线程计数与一项 002 存量 flaky 用例均不阻塞交付，但须按 §6 放行条件跟踪闭合。

## 2. AC 核对表

> 证据约定：`§N` = 04-test-report.md 章节；「QA 实证」= 本次验收以只读命令亲自复跑/核对；每条均给出满足/不满足/无法验证判定与证据位置。

| AC | 判定 | 证据（报告 + QA 实证） |
|----|------|------------------------|
| AC-1 子系统落地与交付形态 | **满足** | ① `Cargo.toml:11` members 命中 `velox-client`（QA 实证 `grep`）；② 目录 `velox-client/` + `clients/{go,java,typescript,python}/` 齐备（QA `ls -d`）；③ `scripts/run.sh` 无 velox-client 常驻服务条目（QA `grep` 无命中）；④ 治理三件在 feature 分支齐备且一致：`subsystems.md:209` velox-client 条目、`docs/adr/0007-multi-language-client-sdk.md` 存在、`constitution.md` v1.1.0 含 `clients/{go,java,typescript,python}/` 行（QA 实证）。TC-01 报告 §3 通过。 |
| AC-2 注册生命周期封装 | **满足** | ① 注册可见：acceptance 注册/发现段 PASS，QA 复跑 41 [ok] 全绿；② 心跳间隔 TTL/3 配置驱动 + acceptance 心跳维持 ≥2 周期（§3 TC-03，§8.3 短窗口 E3×3）；③ 注销无残留：acceptance SIGTERM 段 + S11 幂等（§7.2 BUG-3 复验 Rust cons 11/11 + 四语 S1 全 PASS）；④ 注入连续 3 次心跳失败后恢复不误剔：终验轮 Rust 代表 30s 停服窗口 E3 count=3 + 8s 短窗口 E6 恢复实测（§8.3），四语 S2 合并代表留痕；⑤ UT 默认值 TTL/3（§3 TC-03）。常规轮 BUG-3 已复验修复。 |
| AC-3 服务发现封装 | **满足** | 服务列表 2 服务 / healthy 过滤只返回健康实例：完备编排四语 S3 确定性断言（两夹具在服务列表、全量⊇注册、healthy⊆全量且全健康、维持心跳者必在 healthy）两轮全 PASS（§7.2 BUG-4 复验）；快照缓存二次读取/显式刷新：mock UT 绿 + Rust S4 自备夹具预热后 PASS（§7.2 BUG-6 复验）；TC-07/08 通过。「静态实例不健康」强断言需短 TTL 核心，作为遗留 QA-2 跟踪，不影响 healthy 过滤正确性（由 S1/S3/S8 + 单测覆盖）。 |
| AC-4 发现订阅封装（watch 四分支） | **满足** | 四语 cons S5 在 cons-churn 变更注入编排下两轮 PASS（§7.2 BUG-5 复验，含变更及时返回与新 index）；index 纠正/超时空转由 mock UT + S5 覆盖；timeout_secs>300 钳制为 300（semantic-spec §4 冻结）；非法 index 400 归一（§3 TC-10 通过）。CONS 五语一致断言 §8.2 复用复验轮结果（同提交）。 |
| AC-5 配置读取封装 | **满足** | §3 TC-11/12/13 通过：四语 S6 PASS（fixture 写入由 e2e.sh 保证，BUG-5 复验统一 cons-fixture），429 退避与 poll UT 绿；404 code 透传按 semantic-spec §5 冻结口径（config_not_found）。 |
| AC-6 mesh 调用封装 | **满足** | 五语 S7 使用完整相对路径 `api/v1/greeting/velox` 200 断言全 PASS（§7.2 BUG-5 复验，demo-provider 常驻 :9000）；acceptance mesh 转发段（via/greeting/instance_id）QA 复跑 PASS；mesh 地址默认/覆盖优先级 UT（§3 TC-17/18 通过）；非 2xx 结构化错误 CONS（TC-16）。 |
| AC-7 统一错误契约封装 | **满足** | §3 TC-19 通过：mock_contract 六分支绿（四类稳定 code + 非 JSON/缺 code 归一未知响应并保留 HTTP 状态码），四语 S8 PASS，Rust S8 PASS；semantic-spec §2 六类错误与重试分类冻结。 |
| AC-8 可编程 header 注入点 | **满足** | §3 TC-20 通过（Rust s9_injection_live_probe PASS + mock IT 三类 target）。QA 实证五语源码均存在注入点：`velox-client/src/headers.rs`、`clients/go/veloxclient/headers.go`、`clients/typescript/src/headers.ts`、`clients/python/velox_client/client.py`、`clients/java/src/main/java/org/velox/client/HeaderInjector.java`；默认不注入符合 semantic-spec §7.1。 |
| AC-9 降级语义 | **满足** | §3 TC-21/22：mock 降级 Snapshot/NoSnapshot UT 绿；终验轮 Rust 代表 30s 停服窗口实测——停服第 8s E3 count=3、第 12s 写请求 2ms 快速失败（E5）、快照超龄只读降级 E4、无缓存键显式 Transport 错误，恢复后重注册写路径成功（§8.3）；8s 短窗口补测 E6 恢复续约且实例存活；四语 S2/S10 与此窗口合并验证（代表=Rust，其余留痕由 UT/mock/CONS 覆盖）。全程无崩溃/死锁/资源泄漏（acceptance 41 [ok] 含 SIGKILL/SIGTERM 段）。 |
| AC-10 跨语言一致性语义规格 | **满足** | §3 TC-23/24 通过。QA 实证 semantic-spec.md v1.0 冻结五项口径（§1 设置表、§2 错误与重试、§3 生命周期、§4 watch、§5 配置、§6 mesh、§7 header/事件）+ §10 场景清单 S1–S11；CONS 层 Rust cons 11/11、四语 e2e 各两轮全绿（§8.2 复用同提交结果）。 |
| AC-11 Rust 参考实现与 demo 迁移锚点 | **满足** | ① QA 复跑 `cargo test --workspace` = 280 passed / 0 failed / 11 ignored，核心 registry/config/mesh diff 为空（QA `git diff ab95c5e..8f41f3c` 0 行）；② QA 复跑 `bash velox-demo/scripts/acceptance.sh` EXIT=0、41 [ok]、0 fail（注册/心跳/mesh 转发/LB/探测/SIGKILL/SIGTERM/插件化冒烟）；③ 两 `lifecycle.rs` 降为 84 行薄适配层，`reqwest` 仅剩 `_http` 未用兼容参数（QA 实证），手写接入逻辑消解。TC-25/26/27 通过。 |
| AC-12 各语言接入文档与最小示例 | **满足** | §3 TC-28 通过（DOC + 抽查实跑）。QA 实证五语 README 齐备（`velox-client/README.md` + `clients/{go,java,typescript,python}/README.md`）+ examples/；Rust 示例由 velox-client/examples 编译、Go examples/basic 编译（§3 证据）。 |
| AC-13 轻依赖底线 | **满足** | §3 TC-29 通过（GOV）。QA 实证：Rust 依赖 tokio/reqwest/serde/serde_json/thiserror/tracing/bytes 均 workspace 既有（零新增）；Go go.mod 无 require；TS 无运行时依赖；Java 仅 jackson-databind；Python 仅 httpx。无 gRPC/MQ/原生扩展（§3 TC-29 扫描）。 |
| AC-14 性能开销（NFR-2） | **满足（含合规降级）** | P99=0.027ms ≪ 1ms（常规轮 2000 采样，§8.3 沿用证据，判定线未放宽）；内存增量 432KB ≪ 10MB、CPU 0% < 1%（终验轮 10min 降级实测 630.5s，判定线未放宽，§8.3/§8.5）。30min→10min 属时间盒降级且留痕明确（QA-5 归档）。 |
| AC-15 资源与退出安全（NFR-3） | **满足（含合规降级）** | 幂等 deregister UT/S11 四语全绿（§7）；终验轮 E7 退出钩子活体实测：`auto_deregister_triggered=ok` count=1、registry 服务条目清理无残留（§8.3）。严格线程/task 计数回落受主机口径限制未做，作为遗留 QA-3 跟踪。 |
| AC-16 语言基线构建与门槛扩展 | **满足** | §3 TC-32/33 通过。五语当前版本构建通过且均满足下限（Rust 1.100.0≥1.80 / Java 21≥17 / Node 26≥18 / Python 3.13≥3.10 / Go 1.24.6≥1.22，§8.3 版本满足核对）；BUG-1/2 门槛修复复验通过——`scripts/test.sh`（full 与 --clients）EXIT=0，Go 门槛真跑 PASS、TS 52/52 真执行（§7.2）。 |

**AC 判定汇总**：满足 16 / 不满足 0 / 无法验证 0。其中 AC-3/14/15 含合规降级留痕与遗留跟踪项，均已计入 §5 问题清单与 §6 放行条件。

## 3. 交付产出清单（Standard 全件套）

| 工件 | 状态 | 证据 |
|------|------|------|
| 01-requirements.md（需求文档） | **有**（222 行非空） | FR-1~12 / NFR-1~7 / AC-1~16 / 边界 12 项 / Q1–Q13 裁决；GATE1 评审 PASS |
| 02-architecture.md（架构文档） | **有**（721 行非空） | §1~§9 + 设计完备性自查；GATE2 评审 PASS；02-architecture-review.md 在位 |
| 03-test-cases.md（测试用例 v1 定稿） | **有**（258 行非空） | TC-01~35 + §4 AC×TC 覆盖矩阵（AC-1~16 全覆盖、无缺口）+ §5 边界对照；头部 v1 定稿状态行 |
| 代码 + 单测（worktree 分支） | **有** | 12 提交 / 147 文件（100 clients + 25 velox-client + 6 demo + 治理）；QA 复跑 Rust 280 passed、Python 64 passed、Go 47 / Java 49 / TS 52（§7 复验证据）；五语 e2e 脚本齐备 |
| 04-test-report.md（测试报告） | **有**（211 行非空） | §1~§6 常规轮（不通过）→ §7 复验轮（通过，BUG-1~6 全复验通过、新缺陷 0）→ §8 终验轮（通过，T2/T3 实跑 + 降级留痕）；结论与 TC 表逐 TC 对应 |
| 01-requirements-review.md / 02-architecture-review.md（关口评审） | **有** | 两份报告结论均 PASS、无驳回项；admission-GATE1/GATE2.json 在位 |
| semantic-spec.md（v1.0 冻结语义规格） | **有**（202 行非空） | 五项口径 + E1–E8 + S1–S11 场景清单，GATE2 冻结 |
| ADR-0007（架构决策记录） | **有** | `velox-mono/docs/adr/0007-multi-language-client-sdk.md`（worktree 分支），D1–D8 + 5 项备选否决 |
| 治理三件（subsystems.md 条目 / constitution v1.1.0 / AGENTS.md 同步） | **有** | feature 分支内 subsystems.md:209、constitution 含 clients/ 行且版本递增、AGENTS.md 双同步；架构.md 拓扑接入层同步 |
| 五语 README + 示例 | **有** | QA `ls` 实证五语 README + examples/ 齐备 |

**终验轮章节核对（QA.md 第 3 条硬性项）**：04 §8 明确覆盖提交 8f41f3c（本 feature 最终代码提交，其后无新提交，HEAD 核实一致）；T2 `cargo test --workspace` 本轮实跑 EXIT=0 / 280 passed（QA 复跑一致）；T3 `bash velox-demo/scripts/acceptance.sh` 本轮实跑 EXIT=0 / 41 [ok]（QA 复跑一致），Rust cons 11/11 与四语 e2e 各两轮复用 §7 复验结果（同提交 8f41f3c、同口径，注明复用依据）；降级项 NFR-2/3 长稳 30min→10min 写明「时间盒」具体原因且判定线未放宽；S3 强断言与 BUG-7 明确登记交 GATE3 裁决。**无缺终验轮记录、无终验轮后新代码提交、无「未跑」含糊留痕、无通过数超套件规模的可疑统计**。

## 4. 分支与提交检查结果

> 全部命令在 worktree `/Users/jon/opensource/velox-003-velox-client` 内执行。

| 检查项 | 结果 | 证据 |
|--------|------|------|
| git status | **干净** | `On branch feature/003-velox-client` / `nothing to commit, working tree clean` |
| 分支命名 | **合规** | `feature/003-velox-client`（符合 `feature/<slug>` 约定） |
| HEAD | **一致** | `8f41f3cc2c6136cb7ac4134e87b451c6a635eaaa`（与任务给定 8f41f3c 一致；终验轮 §8 覆盖此提交） |
| 提交历史 | **清晰** | 12 提交全部 Conventional Commits（`feat/fix/refactor/chore/docs` + scope + 说明）；无 wip/debug/FIXME/TMP 类残留（QA `git log --format=%s` 扫描 0 命中） |
| 提交内容与说明一致 | **抽查通过** | `6bf5270`「门槛命令逐条执行修复 Go/TS 假 PASS」→ diff 显示 `run_client_gate` 改为 for 循环逐条 eval + 任一失败即 die（Go/TS 命令拆为独立参数），与说明一致；`6aac28e`「Content-Type 修复」→ diff 改 `client.go` + `http.rs` 两文件；`14bbbec` 治理前置五件 → 11 个 velox-mono 文件 |
| 变更范围（F3-SCP-01） | **在范围内** | 147 文件 = 100 clients + 25 velox-client + 6 velox-demo + 11 velox-mono + 5 根级（Cargo/Cargo.lock/.gitignore/AGENTS.md/scripts），与 D1–D8 设计授权集合一致；核心三套件 diff 0 行（服务端零改造实证） |
| 敏感信息 | **无** | 新增行扫描 secret/api_key/api-key/token/credential/private_key 均 0 命中（QA 对 `git diff ab95c5e..8f41f3c` 新增行逐词扫描） |
| 调试残留 | **无** | 提交信息扫描 0 命中；注释掉的大段代码未发现（抽查修复提交 diff 为正则实现） |

**QA 独立复跑实证（交叉核对报告结论）**：

1. `cargo test --workspace`（worktree，HEAD=8f41f3c）→ EXIT=0，**280 passed / 0 failed / 11 ignored**（与 §8.2 报告完全一致）。注：首轮一次全量跑中 mesh 既有用例 `mixed_probe_traffic_degrades_normal_forwarding_within_budget` 曾失败一次，隔离单跑 1/1 通过、整套 `cargo test -p velox-mesh --test probe` 9/9 通过、后续两次全量 workspace 跑均 0 failed——定位为 002 feature 存量用例在高负载下的偶发抖动，本 feature 对 mesh 零改动（diff 0 行），记为观察项 QA-4，不作为本 feature 缺陷。
2. `clients/python` 下 `.venv/bin/pytest -q -m "not cons"` → **64 passed / 7 skipped / 21.91s**（与 §3/§7 报告一致）。
3. `bash velox-demo/scripts/acceptance.sh`（端口 8100/8200/8300/9000 预先核实空闲）→ **EXIT=0、41 [ok]、0 fail**，末行 `[velox] 覆盖：健康检查×6 → 注册/发现 → 配置热更 → mesh 转发 → LB → 探测 → SIGKILL/SIGTERM → 插件化冒烟`（与 §8.2 报告一致）。
4. GATE1/GATE2 证据快照逐文件哈希比对：被审工件 `01-requirements.md`、`01-requirements-review.md`、`02-architecture.md`、`02-architecture-review.md`、`03-test-cases.md`（GATE2 快照版本）全部哈希一致；`evidence_contract.py verify` 报 FAIL 仅因 scope 目录在关口后合法新增 04-test-report.md / semantic-spec.md / 本验收报告（目录级快照字段变化），非被审工件篡改，GATE1/GATE2 结论仍有效。

## 5. 问题清单

| 编号 | 描述 | 证据 | 严重级别 | 处置建议 / 结论 |
|------|------|------|----------|-----------------|
| QA-1 | BUG-7：宿主机 goenv shim 损坏，`~/.goenv/shims/go` 指向不存在的 `/opt/homebrew/Cellar/goenv/2.2.39/libexec/goenv`；属环境项非代码缺陷 | QA 实证 `~/.goenv/shims/go version` 报 No such file；`~/.goenv/versions/1.24.6/bin/go version` = go1.24.6 可用；Go 全部验证以直连完成（build/vet/test 47 例真跑），补验命令留于 `scripts/test.sh` 注释与 Go README（§2 降级留痕 1 / §8.4） | 低（环境） | **记遗留，不阻塞交付**。放行条件：环境侧 `brew reinstall goenv && goenv rehash`（责任：环境运维/上游），后续 Go 批次门槛恢复默认 PATH 口径 |
| QA-2 | S3「静态实例不健康」强断言未构造短 TTL 核心（core config TTL=30s > 测试窗口），当前为确定性子集关系弱断言 | §7.4 / §8.4；S3 确定性断言（healthy⊆全量、维持心跳者必在 healthy）两轮全绿；healthy 过滤正确性另由 S1/S3/S8 + 单测覆盖 | 低 | **记遗留，不阻塞交付**。放行条件：后续短 TTL 核心专项编排补强断言（责任：TA 专项测试），不视为 AC-3 不满足 |
| QA-3 | NFR-3 严格线程/goroutine/timer 计数回落未做：主机 `ps -M <pid>` 口径不反映进程内 tokio 任务数 | §8.3：同一 10min 测试 before_close=0/after_close=0 无法作为回落断言；回落语义由幂等 deregister UT/S11（§7 四语全绿）与 E7 钩子活体实测（§8.3）间接佐证 | 低 | **记遗留，不阻塞交付**。放行条件：专项环境按语言运行时口径（tokio task / goroutine / thread）做严格计数回落验证（责任：TA 专项测试） |
| QA-4 | 002 存量 flaky 用例：`velox-mesh/tests/probe.rs::mixed_probe_traffic_degrades_normal_forwarding_within_budget` 在 QA 首次全量跑中偶发失败一次，隔离与后续全量跑均通过 | QA 复跑记录（§4）：隔离 `cargo test -p velox-mesh --test probe` 9/9 通过；两次全量 workspace 跑 280/0/11；该用例来自 002 feature（提交 12d5992），本 feature 对 mesh diff 0 行 | 中（观察项，非本 feature 缺陷） | **观察项，不阻塞本 feature**。建议上游在后续维护窗口加固该用例的超时/抖动阈值（责任：002 维护/上游），不消耗本 feature 修复预算 |
| QA-5 | NFR-2/3 长稳时长 30min→10min 时间盒降级：判定线（RSS <10MB / CPU <1%）未放宽，实测 432KB / 0% 达标 | §8.3/§8.5：实测 630.5s < 10.5min，唯一降级项；P99=0.027ms（常规轮实测）≪1ms | 低（已合规降级） | **归档留痕，不阻塞**。降级原因（时间盒）与判定线未放宽均有据，符合 QA.md「合规降级留痕」要求 |

**首轮 BUG-1~6 修复确认**：04 §7.2 逐 BUG 复验全部通过（BUG-1 Go 门槛真跑 PASS；BUG-2 TS 52/52 真执行；BUG-3 S1 容忍 404、Rust cons 11/11；BUG-4 S3 自备夹具两轮无耦合；BUG-5 S7 完整路径 + cons-churn 编排两轮 PASS；BUG-6 Rust S4 自备夹具 PASS），复验轮新缺陷 0；修复提交 6bf5270 + 8f41f3c 已核对 diff 与说明一致（§4）。BUG-7（QA-1）为环境项，按遗留处置。

## 6. 有条件通过的放行条件清单

本次为**有条件通过**，交付主体（五件套 + 代码 + 治理）验收通过、可进入合并排队；以下条件须按责任工序跟踪闭合，均不阻塞本次 GATE3 放行：

1. **QA-1（BUG-7 环境）**：环境侧执行 `brew reinstall goenv && goenv rehash`（或直装 Go ≥1.22），恢复 `scripts/test.sh` 默认 PATH 的 Go 门槛口径；在此之前 Go 批次继续用 goenv 1.24.6 直连补验。责任：环境运维 / 上游。
2. **QA-2（S3 强断言）**：以短 TTL 核心编排补做「静态实例不健康」强断言专项验证，确认 healthy 过滤对不健康实例的剔除语义；当前确定性弱断言维持。责任：TA 专项测试。
3. **QA-3（NFR-3 严格计数）**：在可观测 tokio task / goroutine / thread 的专项环境补做优雅退出后计数回落断言；当前以 E7 钩子 + UT/S11 佐证。责任：TA 专项测试。
4. **QA-4（mesh flaky 观察项）**：上游在 002 维护窗口加固 `velox-mesh/tests/probe.rs` 混合探测用例的抖动阈值，消除高负载全量跑偶发失败；本 feature 不因此返工。责任：上游 / 002 维护。
5. **合并建议**：本 feature GATE3 有条件通过，登记「待合并」；合并时仅合并 `feature/003-velox-client`（区间 ab95c5e..8f41f3c），核心三套件零改动、与共享模块无冲突，合并后建议上游追加一次全仓 T2 全量回归与核心 e2e（流水线外动作）。

## 7. ease GATE3 契约（flow-3-delivery.md）补充检查

> Standard 档：流水线布局存在对应工件的逐项执行；无对应工件形态的登记「ease 契约缺口」，不作为驳回依据。

**已对账（存在对应工件）**：

| Gate ID | 核对结果 | 证据 |
|---------|----------|------|
| F3-TST-01 测试全绿、输出干净 | 通过 | QA 复跑 Rust 280/0/11、Python 64/7、acceptance 41 [ok]；§7 复验四语门槛真跑全绿 |
| F3-QLT-01 TODO/死代码、敏感信息合规 | 通过 | 新增行敏感词 0 命中；提交无 debug/wip 残留；`lifecycle.rs` 薄适配层 `_http` 为兼容参数非死代码 |
| F3-SCP-01 git diff 仅任务范围 | 通过 | 147 文件变更集合 - 设计授权集合（D1–D8 + §8.1 影响面）= ∅；核心三套件 0 行 |
| F3-ARC-01 实现与权威设计一致 | 通过 | 布局/依赖/CONS 场景/E1–E8 与 02 §3/§4 + semantic-spec v1.0 一致，未见未授权模式或依赖 |
| F3-TRC-01 NEW/MOD 集合对账 | 通过 | 01 AC-1~16 = 03 §4 覆盖矩阵 = 04 §3 TC 表 = 05 §2 核对表，四集合一致无孤儿/缺口 |
| F3-DRIFT-01 领域漂移 | 通过 | 需求原文与 BRD §0 verbatim 一致；semantic-spec v1.0 冻结口径与实现一致；无静默语义变化 |
| F3-RLS-01 风险兼容/灰度/回滚证据 | 通过（brd 档适用项） | 本 feature 为 brd 无 TRD 风险缓解项；降级/兼容口径（semantic-spec §2 重试分类、§3 幂等、§5 兼容）有验证证据 |
| F3-TDD-01 TDD RED/GREEN/重构证据时序 | 部分适用 | 五语含 UT 先行证据（各语言单测套件 + cons 门控），但流水线未强制留存逐变更 RED/GREEN 时序工件；按 Lite/Standard「按风险比例执行 + 合法 N/A 依据」记录 |

**ease 契约缺口（流水线布局无对应工件形态，不作驳回依据）**：

- `delivery-submission.md` / `delivery-review.md`：流水线以 `04-test-report.md`（TA 执行）+ `05-acceptance.md`（QA 终验）承担对应职责，无 ease 名义的 submit/review 文件（防伪合规，见 dev-pipeline.md「不产出 ease 名义准入文件」）。
- 权威 tasks 完成证据清单 / `gate-submission.md`：流水线以 `docs/specs/_pipeline-state.md` 波次日志与提交历史承载工序完成证据，无独立 tasks 清单工件。
- ADR 集合正式 `decision_findings` 冻结件：以 ADR-0007 + semantic-spec.md v1.0 冻结声明承载决策证据，无 `decision_findings` 专档。
- 文档追溯图谱快照 / 稳定 ID 关系图：流水线以工件交叉引用（01/02/03/04/05 + semantic-spec + ADR）承载追溯，无图谱快照工件。

> Standard 档缺口仅登记不驳回；上述缺口项如需按 ease 原生布局补齐，责任工序为 DA（实现期工件）与 QA（关口证据），由上游决定是否在后续 feature 启用 L1.5 对齐时统一处理。

---

*F-GATE3 终验结论：有条件通过。QA 独立复跑与报告证据一致，无 AC 不满足、无工件缺失、无终验轮缺失、无分支卫生问题。放行条件见 §6。*
