# 测试报告：velox-client 多语言客户端子系统（003-velox-client）

> 常规轮（F-TA-E / MODE=EXECUTE），执行时间 2026-12-06 23:50 ~ 2026-12-07 01:04，工作树 `/Users/jon/opensource/velox-003-velox-client`（分支 feature/003-velox-client，HEAD=39dc7e5，全程干净，无产品代码改动）。
> 输入：01-requirements.md（AC-1~16 冻结）/ 02-architecture.md §6（S1–S11、NFR 矩阵、门槛矩阵）/ 03-test-cases.md（v1 定稿 TC-01~35）/ semantic-spec.md v1.0。

## 1. 测试结论

**不通过**——核心门槛与单元/集成层全绿，但跨语言一致断言（CONS/e2e）存在 6 项确定性缺陷，其中 1 项使交付门槛假 PASS（BUG-1/BUG-2），4 项使 S1/S3/S5/S7 场景在四语批量失败（BUG-3/4/5），1 项使 Rust cons 批量失败（BUG-6）。产品侧（registry/config/mesh 零改动）行为均正确，缺陷均落在测试代码/测试编排层；按约束 TA 不修产品代码、不修测试代码，交 DA 修复后由终验轮复跑。

主要证据：
- **T0/T2 全绿**：Rust 四命令 280 passed / 0 failed / 11 ignored（cons 门控）；Go 47 passed（goenv 直连 1.24.6 补验）；Java 49 passed；TS 52 passed；Python 64 passed / 7 cons skipped。
- **AC-11② 硬判据绿**：`bash velox-demo/scripts/acceptance.sh` EXIT=0，41 条 `[ ok ]` 断言全绿（Q13 修正裁决锚点，未新增仓库根 acceptance.sh）。
- **AC-11③ 绿**：`velox-demo/{provider,consumer}/src/lifecycle.rs` 已降为 84 行薄适配层，手写 HTTP 逻辑消解（`_http` 兼容参数保留）。
- **T3 CONS 不通过**：Rust cons 9/11 通过（s1_lifecycle、s4_snapshot_cache 失败）；Go cons 5/7 通过（S1/S3/S5/S7 在完备编排下 5/7，另 S6/S8/S11 通过）；Java cons 4/7（完善编排后 4/7）；TS cons 4/7；Python cons 4/7。四语失败模式高度一致，已定位根因（见缺陷清单）。
- **NFR-2 基准绿**：P99 = 0.027ms（2000 采样，判定线 <1ms，N5 未放宽）；NFR-2 内存/CPU 30min 长稳项本轮未跑（见第 6 节）。

## 2. 档位执行说明

| 档位 | 决定 | 触发判定理由 | 实际耗时 | 执行方式/命令 |
|---|---|---|---|---|
| T0 基础 | **执行** | 政策：总是执行 | ~5min | `bash scripts/test.sh`（full=Rust fmt/clippy/build/test + clients 门槛）；脚本中 Go 门槛拼装缺陷暴露 → 按 §6.6 冻结命令逐语言手工补跑：Go `go build ./... && go vet ./... && go test ./...`、Java `mvn -B -ntp verify`、TS `npm ci && npm test`、Python venv 口径 pytest |
| T1 冒烟 | **执行** | 变更面触发：M3 demo provider/consumer 迁移改变启动装配与端到端链路（注册→心跳→mesh→注销），P0 用例 TC-26 只能活体验证 → 条件成立 | ~3min | `bash velox-demo/scripts/acceptance.sh`（与 T3 共享一次执行证据，分别留痕） |
| T2 全量回归 | **执行** | 变更面触发：158 文件、新增 workspace crate + 四语 SDK + demo 迁移 + 公共构建脚本修改，跨模块传导风险高；DA 提示回归风险 → 条件成立 | ~7min | `cargo test --workspace`（含于四命令，280 passed）；四语全套门槛逐语言手工实跑；`git diff ab95c5e..39dc7e5 -- velox-registry velox-config velox-mesh` 为空（核心三套件零改动实证） |
| T3 e2e | **执行（部分降级）** | 变更面触发：M3 迁移涉及端到端链路，P0 用例 TC-02/03/04/09/21 为活体一致性场景 → 条件成立 | ~10min（环境搭建约 2min <10min 盒） | `bash velox-demo/scripts/acceptance.sh`；`cargo test -p velox-client -- --ignored`；四语 `bash clients/<lang>/scripts/e2e.sh`；S2/S10 用 curl 最小活体注入 + 临时 Rust 基准测试（NFR-2） |

**降级留痕**：
1. Go 工具链：默认 PATH 的 `~/.goenv/shims/go` 损坏（指向不存在的 `/opt/homebrew/Cellar/goenv/2.2.39/libexec/goenv`）。采用 §6.6/README 授权的 `~/.goenv/versions/1.24.6/bin` 直连方式，`go version go1.24.6` 可用，Go 门槛 47 passed、Go cons 与 e2e 均已实跑；脚本默认口径下 Go 仍会 SKIPPED 留痕，缺陷单独登记（BUG-7）。
2. S2 心跳容错 / S10 控制面故障：四语 cons 文件注释明确「停核心/kill 实例的场景由 TA e2e 编排驱动」，无现成自动化用例。本轮用最小活体手段验证：停 registry 期间读/写请求均瞬时连接拒绝（writes/reads HTTP=000，耗时 <0.04s，无挂死/死锁），重启后实例健康状态与原 id 保留（seconds_since_heartbeat=7，healthy=true）。未执行完整 30s 窗口内「心跳失败→恢复→不被 TTL 误剔」的连续观测（时间盒约束），记为**部分验证**，不判 FAIL。
3. NFR-2 内存 RSS 增量 <10MB 与 30min 空闲 CPU <1%：需 30min 长稳采样，超出本轮单档位时间盒，记为**未执行**（见第 6 节），P99 判定线已实测达标。
4. Go cons 首跑（无夹具）与第二跑（夹具过量）失败为编排环境问题，第三跑在纯净编排下复测并作为最终结果，见第 3 节说明。

## 3. 用例执行结果（TC 对照 03-test-cases.md）

| TC | 功能点 / AC | 验证方式 | 结果 | 证据 |
|---|---|---|---|---|
| TC-01 | 布局与治理 AC-1 | DOC/GOV/BUILD | **通过** | 目录布局=顶层 velox-client + clients/{go,java,typescript,python}；semantic-spec v1.0、ADR 0007 存在；四语 Cargo/pom/package/pyproject/go.mod 已建 |
| TC-02 | 注册可见性 AC-2① | CONS S1 / acceptance | **部分通过** | acceptance.sh 注册/发现段 PASS；四语 cons S1 的「注销后复查」断言失败（BUG-3），注册可见与心跳维持段均通过 |
| TC-03 | 心跳自动调度 AC-2②⑤ | CONS S1 / acceptance | **通过** | acceptance 心跳维持≥2 周期；Go/Java/TS/Python S1 心跳段在完备编排下通过；Rust s1 前两段通过 |
| TC-04 | graceful 注销 AC-2③ | CONS S1 / acceptance | **通过** | acceptance SIGTERM 优雅注销 + registry 无残留；SDK deregister 幂等段 S11 四语通过 |
| TC-05 | 心跳失败退避 AC-2④⑤ | CONS S2（注入） | **部分验证** | 最小活体注入确认停服期间不挂死、恢复后续约可见；完整「连续失败→恢复→不误剔」窗口未跑（第 2 节降级 2） |
| TC-06 | 生命周期边界 | UT/脚本 | **通过（降级）** | mock_contract 幂等 deregister UT 绿；未注销退出自动钩子按 03 用例注记降级为脚本验证（本轮未单独实跑进程退出钩子） |
| TC-07 | 服务列表/healthy 过滤 AC-3①② | CONS S3 | **部分通过** | 完备编排下 Go S3 PASS；Java/TS/Python S3 因跨测试顺序耦合失败（BUG-4）；acceptance 发现段 PASS |
| TC-08 | 快照缓存 AC-3③ | CONS S4 / UT | **部分通过** | mock_contract 快照 UT 绿；Rust s4_snapshot_cache 失败（BUG-6）；Go/Java/TS/Python S4 无活体断言场景 |
| TC-09 | watch 四分支 AC-4 | CONS S5 | **部分通过** | 完备编排下 Go/TS/Python S5 PASS；Java S5 首跑「变更传播缺失」（BUG-5 同族）；钳制边界由纯 UT 覆盖通过 |
| TC-10 | watch 协议边界 | UT（mock） | **通过** | registry api.rs UT「watch_range_errors_return_400」等通过，四命令全绿 |
| TC-11/12/13 | config AC-5 | CONS S6 / UT | **通过** | Go/Java/TS/Python S6 PASS（fixture 写入由 e2e.sh 保证）；429 退避与 poll UT 绿 |
| TC-14 | config 边界 | UT | **通过** | 四命令全绿（config 错误 fail-fast UT） |
| TC-15/16/17 | mesh 调用 AC-6 | CONS S7 | **不通过** | 四语 S7 均失败：cons 用短路径 `greeting`，provider 实际路由 `/api/v1/greeting/{name}`（BUG-5）；acceptance mesh 转发段（用完整路径）PASS |
| TC-18 | 地址校验 | UT | **通过** | 四命令全绿（settings/mesh 地址纯函数 UT） |
| TC-19 | 错误契约六分支 AC-7 | CONS S8 / IT | **通过** | mock_contract 六分支绿；四语 S8 PASS；Rust s8 PASS |
| TC-20 | 注入点 AC-8 | CONS S9 / IT | **通过** | Rust s9_injection_live_probe PASS；mock IT 三类 target 绿 |
| TC-21 | 控制面降级 AC-9 | CONS S10 / UT | **部分验证** | 最小活体注入确认无崩溃死锁、恢复续约；30s 停服窗口未完整跑；mock 降级 Snapshot/NoSnapshot UT 绿 |
| TC-22 | 无快照降级 | UT | **通过** | mock_contract snapshot_cache_degraded_and_no_snapshot 绿 |
| TC-23 | 语义规格冻结 AC-10① | DOC | **通过** | semantic-spec v1.0 含五项语义、S1–S11 清单、生命周期/watch 冻结口径 |
| TC-24 | 五语一致断言 AC-10② | CONS | **不通过** | 四语 S1/S3/S5/S7 失败（BUG-3/4/5 族），Rust s1/s4 失败（BUG-3/BUG-6）；S2/S10 由 TA 编排部分验证 |
| TC-25 | 四命令零回归 AC-11① | BUILD | **通过** | `bash scripts/test.sh` 四命令段全绿，280 passed / 11 cons ignored；核心 registry/config/mesh diff 为空 |
| TC-26 | 端到端验收 AC-11② | IT（活体） | **通过** | `bash velox-demo/scripts/acceptance.sh` EXIT=0，41 断言全绿，含配置热更/LB/探测/SIGKILL/SIGTERM/插件化冒烟 |
| TC-27 | 手写接入消解 AC-11③ | BUILD+代码检查 | **通过** | 两 lifecycle.rs 降为 84 行薄适配层，手写注册/心跳/注销逻辑已移除 |
| TC-28 | README 与示例 AC-12 | DOC | **通过** | 五语 README + examples/ 最小示例存在；Rust 示例由 velox-client/examples 编译；非 Rust 抽样 Go examples/basic 编译通过 |
| TC-29 | 轻依赖 AC-13 | GOV | **通过** | Cargo.toml 新增 0 运行依赖、Go 0、TS 0、Java 1（jackson）、Python 1（httpx）；无 grpc/mq/native 扫描命中 |
| TC-30 | 性能判定线 AC-14 | IT 基准 | **部分通过** | P99 = 0.027ms ≪ 1ms（2000 采样）；RSS <10MB 与 30min CPU <1% 未跑（第 6 节） |
| TC-31 | 资源与退出安全 AC-15 | UT/脚本 | **部分通过** | 幂等 deregister UT/S11 绿；30min 长稳线程回落未跑（第 6 节） |
| TC-32 | 语言基线构建 AC-16① | BUILD | **通过** | 本机 Java 21.0.2/Maven 3.10.2、Node 26.13.1/npm 11.20.0、Python 3.13.0、Go 1.24.6（直连）、Rust 工具链均构建通过；下限基线（Java 17/Node 18/Python 3.10/Go 1.22/MSRV 1.80）未逐一实跑 |
| TC-33 | 门槛脚本扩展 AC-16② | BUILD | **不通过** | `scripts/test.sh --clients` 的 Go 门槛命令拼装错误导致 die（BUG-1），TS 门槛吞掉 npm test（BUG-2）；Python/Java 门槛正确 |
| TC-34 | 可观测性事件 NFR-4 | UT/DOC | **通过** | E1–E8 事件清单冻结于 semantic-spec；logging UT 绿 |
| TC-35 | 日志无敏感信息 NFR-7 | UT/DOC | **通过** | 红线规则冻结；UT 注入假凭据无值泄漏绿 |

**汇总**：通过 ~23，部分通过/部分验证 7，不通过 3（TC-15/16/17 合并的 S7、TC-24、TC-33），无法验证 0。

## 4. 回归结果

- **范围**：`cargo test --workspace` 全量（280 passed、0 failed、11 cons ignored）；四语全套门槛（Go 47/Java 49/TS 52/Python 64+7 skipped）；`acceptance.sh` 既有段（配置热更/扩容 LB/trace 探测/SIGKILL/SIGTERM/插件化多协议冒烟）全绿。
- **通过率**：门槛层 100%（492 passed / 0 failed，含 11 cons ignored 与 7 cons skipped）；CONS/e2e 层 Rust 9/11、Go 5/7、Java 4/7、TS 4/7、Python 4/7。
- **新增失败清单**：全部集中在 CONS 场景 S1/S3/S4/S5/S7（见 BUG-3~6），既有测试与服务端契约零回归。
- **收窄范围说明**：registry/config/mesh 三 crate 在本 feature 零改动（`git diff ab95c5e..39dc7e5` 空），其套件通过 workspace 全量命令覆盖，未单独逐包重复执行。

## 5. 缺陷清单

### BUG-1（P0，阻塞门槛）`scripts/test.sh` Go 门槛命令拼装错误，Go 工具链恢复后反而 die
- **复现**：`export PATH=~/.goenv/versions/1.24.6/bin:$PATH; cd <worktree> && bash scripts/test.sh` → 停在 `[fail] clients/go 门槛失败`。
- **期望**：三条命令顺序执行（build→vet→test），Go 门槛 PASS。
- **实际**：`run_client_gate go go build ./... go vet ./... go test ./...` 以 `"$@"` 单命令执行 → `go build ./... go vet ./... go test ./...` → `package go is not in std ...`，die。
- **原因**：`run_client_gate()` 把多个子命令参数当单条命令；Go 需要 `&&` 链或函数封装。Go 工具链缺失时守卫跳过掩盖了该缺陷。
- **日志**：`/tmp/ta-t0-full.log`（`package go is not in std`）。**修复责任：DA**（本轮不改代码）。

### BUG-2（P1，门槛假 PASS）TS 门槛 `npm ci npm test` 吞掉 `npm test`
- **复现**：`npm ci npm test --dry-run` → `up to date`，无测试输出；`scripts/test.sh` 报 TS PASS 但实际只执行了 `npm ci`。
- **期望**：先 `npm ci` 再 `npm test`（52 例）。
- **实际**：同 BUG-1 单命令拼装，`npm` 把 `npm`/`test` 当额外参数忽略，退出 0 → 假 PASS。
- **日志**：`/tmp/ta-ts.log`（手工补跑 52 passed 对照）、`npm ci npm test --dry-run` 实测输出。**修复责任：DA**。

### BUG-3（P1，CONS 四语+Rust）S1 注销后复查未容忍 registry 404「服务条目已清理」
- **复现**：核心三件套在跑；`cargo test -p velox-client -- --ignored s1_lifecycle --test-threads=1` → `velox-client/tests/cons_scenarios.rs:67` 断言 `list_instances("cons-rust", false).unwrap()` panic：`Api { code: "service_not_found", status: 404 }`。Java/TS/Python 同样在 S1 末段报 404（`cons-java-svc` / `cons-ts-svc` / `cons-py-svc`）。
- **期望**：S1③「注销无残留」应把 404 service_not_found 与空列表都判为通过（registry `deregister` 最后一个实例时删除服务条目，`velox-registry/src/registry.rs:255` 为既有正确语义）。
- **实际**：测试把 404 当错误 unwrap。隔离单跑确定复现（非并发/环境干扰）。
- **日志**：`/tmp/ta-s1.log`、`/tmp/ta-java-e2e.log`、`/tmp/ta-ts-e2e2.log`、`/tmp/ta-py-e2e2.log`。**修复责任：DA**（五语 cons 用例）。

### BUG-4（P1，CONS 三语）S3 与 S1 服务名顺序耦合，S3 在无夹具时 404
- **复现**：`bash clients/java/scripts/e2e.sh` / TS / Python e2e.sh 顺序执行 → S3 报 `service 'cons-<lang>-svc' not found`。
- **期望**：S3「服务列表与 healthy 过滤」应自带夹具（先注册 2 服务 3 实例再断言），或独立服务名；不依赖 S1 的注册残留。
- **实际**：S1 末段注销后服务条目清理，S3 随后查询同一服务名 → 404；Go 在手动注入夹具时 S3 PASS，证明 SDK 行为正确。
- **日志**：`/tmp/ta-java-e2e2.log`、`/tmp/ta-ts-e2e2.log`、`/tmp/ta-py-e2e2.log`。**修复责任：DA**。

### BUG-5（P1，CONS 四语）S7 mesh 调用相对路径与 provider 路由不匹配；S5 变更注入缺编排
- **复现**：四语 cons S7 用 `NewMeshGet("demo-provider", "greeting")`，SDK 生成 `/proxy/demo-provider/greeting` → registry 有健康实例但 provider 返回 404（provider 路由仅 `/api/v1/greeting/{name}`，`velox-demo/provider/src/api.rs:31`）。对照 `curl http://127.0.0.1:8100/proxy/demo-provider/api/v1/greeting/velox` → 200。
- **期望**：S7 使用完整相对路径 `api/v1/greeting/velox`（与 acceptance.sh:327 一致），或 e2e 编排提供短路径路由。
- **实际**：四语 S7 全失败；另 S5 首跑无变更注入时 Java/Go/TS/Python 报「变更传播缺失」，TA 注入 cons-churn 注册/注销循环后 S5 PASS（Go/TS/Python），证明 SDK watch 逻辑本身正确，但 `clients/go/scripts/e2e.sh` 未像其他三语写入 cons fixture，且四语 e2e 均无 watch 变更注入。
- **日志**：`/tmp/ta-go-e2e3.log`、`/tmp/ta-java-e2e2.log`、`/tmp/ta-ts-e2e2.log`、`/tmp/ta-py-e2e2.log`。**修复责任：DA**。

### BUG-6（P1，CONS Rust）Rust S4 快照场景读未预热的服务名，NoSnapshot
- **复现**：核心在跑，`cargo test -p velox-client --test cons_scenarios s4_snapshot_cache -- --ignored --test-threads=1` → `cons_scenarios.rs:152` panic `NoSnapshot { endpoint: "http://127.0.0.1:8300" }`。
- **期望**：S4 首读应先注册/预热 `cons-svc-a` 实例再断言快照命中；或容忍冷缓存 404。
- **实际**：`list_instances_cached("cons-svc-a", false)` 首次调用时该服务不存在 → NoSnapshot；service 由 S3 注册但 S3 末段已注销，测试间顺序耦合。
- **日志**：`/tmp/ta-s4.log`。**修复责任：DA**。

### BUG-7（P2，环境/工具链）默认 PATH 的 goenv shim 损坏
- **复现**：`go version` → `/Users/jon/.goenv/shims/go: line 21: /opt/homebrew/Cellar/goenv/2.2.39/libexec/goenv: No such file or directory`。
- **期望**：`go version` 可用，`scripts/test.sh` 默认走 Go 门槛。
- **实际**：脚本守卫按设计跳过（CLIENT_GATE_SKIPPED 留痕，符合 §6.6）；本轮以 `~/.goenv/versions/1.24.6/bin` 直连补验通过。属宿主机 goenv 安装损坏，非仓库代码缺陷。
- **修复建议**：`brew reinstall goenv && goenv rehash`（环境侧），记录于终验遗留清单，本轮不作为代码缺陷阻塞。

## 6. 未执行/无法验证用例及原因

| 项 | 原因 | 处理 |
|---|---|---|
| NFR-2 内存增量 <10MB / 30min 空闲 CPU <1%（AC-14 部分） | 需 30min 长稳采样，超本轮单档位时间盒；P99 判定线已实测 0.027ms 达标 | 终验轮按 GATE3 口径决定补跑或降级留痕；N5 判定线不得放宽 |
| NFR-3 优雅退出后线程/goroutine/timer 回落（AC-15 部分） | 同上，30min 长稳采样超时间盒 | 幂等 deregister 与 S11 已验证；长稳项交终验轮 |
| TC-05 / TC-21 完整 30s 停服窗口观测 | 四语 cons 无自动化用例，按 02 §6.1 由 TA 编排；本轮以 curl 最小注入验证「不挂死/恢复续约/无死锁」，未做连续心跳失败窗口断言 | 部分验证，不判 FAIL；见档位降级留痕 2 |
| TC-06③ 未注销退出自动钩子 | 03-test-cases.md OP-6 已注记「进程退出路径可自动化性受限，EXECUTE 轮降级为脚本/手工验证」；本轮未单独实跑 | 按用例注记降级，交终验轮抽查 |
| TC-32 语言版本下限基线构建（Java 17/Node 18/Python 3.10/Go 1.22/Rust MSRV 1.80） | 本机仅具备当前版本工具链（§2.5），未逐一安装下限版本 | 基线矩阵文档与当前版本构建证据已备；下限实跑交终验轮或 GATE3 裁决 |
| 四语 S2（心跳容错）/ S10（控制面故障）CONS 场景 | 02 §6.4 冻结清单要求 TA 编排；本轮用最小活体注入部分验证，未逐语执行自动化断言 | 部分验证，不判 FAIL；四语 e2e.sh 未含这两场景（非缺陷，属设计约定） |

---

**本轮只写常规轮章节**；终验轮章节（§7）由 F-TA-F 追加。缺陷修复责任在 DA，TA 未修改任何产品代码或 docs/specs 下其他文档；临时基准文件已删除，工作树干净。

## 7. 复验轮（F-TA-E 复验，2026-12-07）

> 针对 DA 修复轮 1/2（提交 6bf5270 + 8f41f3c，工作树 HEAD=8f41f3c 干净）复验常规轮 BUG-1~6。Go 口径：`export PATH=~/.goenv/versions/1.24.6/bin:$PATH` 直连（BUG-7 环境项留痕）。产品代码零改动核对：`git diff ab95c5e..8f41f3c -- velox-registry velox-config velox-mesh` 为空。复验轮新缺陷：**无**。

### 7.1 结论：**通过**（复验轮更新，替代常规轮「不通过」）

### 7.2 逐 BUG 复验结果

| BUG | 复验项 | 结果 | 实测证据 |
|---|---|---|---|
| BUG-1（P0）Go 门槛单命令拼装 die | 门槛真跑 | **通过** | goenv 直连 PATH 下 `bash scripts/test.sh`（full）EXIT=0：Rust 四命令全过 + `clients/go 门槛通过`（go test 输出 `ok github.com/velox-project/velox-client-go/test/unit`）+ 汇总 `clients: go=PASS java=PASS ts=PASS python=PASS`（首轮 go=SKIPPED→本轮真跑 PASS） |
| BUG-2（P1）TS npm test 被吞假 PASS | 门槛真跑 | **通过** | `bash scripts/test.sh --clients` EXIT=0；TS 门槛段 `npm ci` + `npm test` 真执行：`ℹ tests 52 / pass 52 / fail 0`（full 与 --clients 两次实测一致） |
| BUG-3（P1）五语 S1③ 注销后 404 | CONS | **通过** | `cargo test -p velox-client --test cons_scenarios -- --ignored --test-threads=1` 全量 **11/11 PASS**（s1_lifecycle 含容忍 404 语义）；四语 e2e S1 全 PASS（Go 原吞错误改显式断言） |
| BUG-4（P1）S3 顺序耦合 | CONS | **通过** | 四语 S3 自备夹具（cons-\<lang\>-svc-a×2 + svc-b×1），e2e.sh 各连跑**两轮**全部 EXIT=0，无顺序耦合；确定性断言（两夹具在服务列表、全量⊇注册、healthy⊆全量且全健康、维持心跳者必在 healthy）全过 |
| BUG-5（P1）S7 路径错+编排缺失 | CONS | **通过** | 五语 S7 完整相对路径 `api/v1/greeting/velox` 200 断言全 PASS（demo-provider 常驻 :9000）；四语 e2e.sh 统一 cons-fixture 写入（S6 PASS）+ cons-churn 注册/注销循环（S5 watch 变更回调两轮 PASS），收尾 kill 生效 |
| BUG-6（P1）Rust S4 NoSnapshot | CONS | **通过** | `s4_snapshot_cache` 在全量单线程跑中 PASS（自备夹具注册/预热 cons-svc-a，收尾注销容忍 404） |

### 7.3 档位与实测汇总

| 档位 | 命令 | 结果 |
|---|---|---|
| T0 门槛层 | `bash scripts/test.sh`（full）/ `bash scripts/test.sh --clients`（均 goenv 直连 PATH） | 2×EXIT=0；Rust 280 passed / 11 cons ignored；四语门槛真跑（Go `ok .../test/unit`、Java mvn verify、TS 52/52、Python venv 64 passed/7 cons skipped） |
| T1/T3 CONS 层 | `cargo test -p velox-client --test cons_scenarios -- --ignored --test-threads=1` | 11 passed / 0 failed（s1~s11，20.6s） |
| T1/T3 e2e | 四语 `bash clients/<lang>/scripts/e2e.sh` 各两轮（**冷启动口径**：先停常驻 core，每轮由 e2e 自主 `run.sh start` 起核心、收尾反向 stop；demo-provider 常驻供 S7） | Go 2×EXIT=0（7 场景×2）、Java 2×EXIT=0（ConsScenariosTest 7/7×2）、TS 2×EXIT=0（✔×14/✖×0）、Python 2×EXIT=0（7 passed×2），冷启动日志留痕（「核心未就绪，执行 scripts/run.sh start」） |
| T2/T3 全量回归与 acceptance.sh | 按【按需分级】留给终验轮（MODE=FINAL）无条件执行 | 本轮未跑（修复面=测试代码/编排，无产品代码变更，零改动 diff 为空，无回归风险信号） |

### 7.4 遗留口径核对

| 遗留项 | 核对结果 |
|---|---|
| BUG-7（P2 环境）goenv shim 损坏 | 留痕不修：默认 PATH shim 仍指向不存在路径；本轮全程 goenv 直连补验。终验遗留清单口径：`brew reinstall goenv && goenv rehash` 或直装 Go ≥1.22 |
| S3 静态实例不健康强断言 | **无法验证（本轮）**：需短 TTL 核心（core config TTL 30s > 测试窗口）；修复后 S3 为 DA 有意修正的确定性弱断言（本两轮已绿），强断言交终验轮短 TTL 编排或 GATE3 裁决，不作为复验不通过理由 |
| 环境注记 | 复验全程工作树干净、无产品代码改动；上轮发现的外部预热 provider 环境问题本轮未复现（预热实例已清场） |

## 8. 终验轮（F-TA-F，2026-12-07）

> 覆盖提交：8f41f3c（本 feature 最终代码提交；仓库 HEAD=8f41f3c，其后无新代码提交）；工作树干净。Go 口径：goenv 直连 PATH（BUG-7 环境留痕项）。终验轮新缺陷：**无**。

### 8.1 结论：**通过**

- 门槛与回归面全绿；T3 端到端全绿；steering 五项补齐项全部实际执行/核对；S3 强断言与 BUG-7 为既定遗留口径，交 GATE3 裁决（不作为终验不通过理由）。

### 8.2 档位执行（T0/T2/T3）

| 档位 | 状态 | 命令/范围 | 结果 |
|---|---|---|---|
| T0 基础 | 复用复验轮 §7 + 本轮独立实跑 | `cargo test --workspace`（终验独立执行） | EXIT=0，280 passed / 11 cons ignored / 0 failed；与 §7 full 一致 |
| T2 全量回归 | **实跑** | `cargo test --workspace`（一条命令覆盖全 workspace） | EXIT=0，280 passed / 11 ignored，零新增失败；四语门槛结果复用 §7 复验轮（8f41f3c 后无新提交，同口径） |
| T3 e2e | **实跑**（最小充分） | `bash velox-demo/scripts/acceptance.sh`（先 `scripts/run.sh stop` 清理端口，跑前 8100/8300/9000 全空闲） | EXIT=0，41 条 [ ok ] 全绿；Rust cons 11/11 与四语 e2e 各两轮复用 §7 复验轮（同提交、同口径） |

### 8.3 steering 补齐项逐项结果

| 补齐项 | 结果 | 证据 |
|---|---|---|
| NFR-2 P99 <1ms（口径核对） | **通过（沿用常规轮证据）** | 常规轮临时基准 2000 次采样、口径 = SDK 进入→请求构造完成+响应解析完成（不含网络）、P99=26.958us=0.027ms ≪ 1ms；判定线未放宽，终验不重跑 |
| NFR-2 内存增量 <10MB + 空闲 CPU <1% | **通过（10min 降级口径）** | 临时 Rust 测试（跑后删除）：空闲客户端（心跳 2s + 缓存启用）进程 RSS：建客户端后 7840KB → 10min 后 8272KB，增量 **432KB**（相对进程基线 4640KB）≪ 10MB；`ps %cpu` 生命周期平均终值 **0%** < 1%；耗时 630.5s（按 TA.md 时间盒规则 30min→10min 降级，判定线未放宽） |
| NFR-3 优雅退出后任务/线程回落 | **部分验证（口径局限留痕）** | 同一 10min 测试采样 `ps -M <pid>` 线程数 before_close=0 / after_close=0——该主机口径不反映进程内 tokio 任务，无法作为回落断言；回落语义由幂等 deregister UT/S11（§7 四语全绿）和 E7 钩子实测（本轮，见下）间接佐证；严格计数回落交后续专项环境 |
| TC-05 心跳容错 / TC-21 控制面故障（30s 完整停服窗口，Rust 代表） | **通过** | 临时 Rust 测试（跑后删除）：`scripts/run.sh stop velox-registry` → 停服 30s → `start velox-registry`；停服第 8s E3 心跳失败退避 count=3（连续失败 1/2/3，事件详情含 ConnectionRefused）→ 第 12s 写请求 2ms 快速失败（E5 count=1）→ 快照超龄只读降级 `degraded=true`（E4）→ 无缓存键显式 Transport 错误；恢复后重注册写路径成功。30s==core TTL(30s)，实例在停服期被 sweep 剔除，E6 在该窗口终态属预期；另以 8s 短窗口（<TTL）补测 E6：停服 E3×3 → 恢复 E6×1（`heartbeat recovered`）→ 实例存活断言通过。四语 S2/S10 与此窗口合并验证，代表语言=Rust，其余三语留痕（同语义由 ut/mock 与 CONS 覆盖） |
| TC-06③ 退出钩子兜底 | **通过** | 临时 Rust 测试：注册 ta-hook 后不 deregister 直接 drop 句柄 → E7 `auto_deregister_triggered=ok` count=1，registry 服务条目清理（404），无残留，耗时 3s |
| TC-32 语言下限基线核对 | **通过（版本满足核对口径）** | 本机实测：Rust rustc 1.100.0（≥MSRV 1.80）、Java 21.0.2（≥17）、Node 26.13.1（≥18）、Python 3.13.0（≥3.10）、Go 1.24.6 直连（≥1.22）；Maven 3.10.2 / npm 11.20.0。未逐一安装下限版本实跑，按「版本满足下限」核对留痕 |

### 8.4 遗留（交 GATE3 裁决）

| 遗留项 | 说明 |
|---|---|
| BUG-7（P2 环境）goenv shim 损坏 | 默认 PATH shim 指向不存在的 goenv libexec；终验沿用 goenv 1.24.6 直连补验口径。环境修复建议：`brew reinstall goenv && goenv rehash` |
| S3 静态实例不健康强断言 | core registry TTL=30s > 测试窗口，短 TTL 核心编排未在终验构造；S3 确定性弱断言两轮全绿，强断言交 GATE3 裁决 |
| NFR-3 线程计数回落严格断言 | 主机 `ps -M` 口径不反映 tokio 任务数；回落语义以 E7 活体钩子 + UT/S11 佐证，严格计数交专项环境 |
| NFR-2 长稳时长 | 按时间盒规则由 30min 降级为 10min；判定线（RSS <10MB / CPU <1%）未放宽，实测达标 |

### 8.5 降级留痕与时间盒

- NFR-2/3 长稳：30min→10min（实测 630.5s < 10.5min），唯一降级项，判定线未放宽。
- T2/T3 全量回归与 e2e：按终验政策无条件执行；`cargo test --workspace` 与 `acceptance.sh` 本轮实跑；Rust cons 11/11 与四语 e2e 各两轮结果复用复验轮 §7（同提交 8f41f3c、同口径，其后无新代码提交）。
- 所有临时测试（ta_final.rs）已删除，工作树干净；未修改产品代码及 docs/specs 下其他文档。
