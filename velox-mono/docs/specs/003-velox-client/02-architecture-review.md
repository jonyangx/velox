# 架构评审报告：003-velox-client（GATE2）

> 关口：F-GATE2（架构评审关口，join 工序 F-AA ∥ F-TA-D 均已完成；非终验，本报告不是 05-acceptance）
> 变更身份：CHANGE_ID=003-velox-client | TRACK=brd | DOMAIN_ID=001-client-access | 风险档=Standard（GATE1 终审维持）| 路径变体=完整
> 被审工件：`velox-mono/docs/specs/003-velox-client/02-architecture.md`（721 行 / 9 章 + 附录；方案 = Rust crate `velox-client` 参考实现 + `clients/{go,java,typescript,python}` 平移语义规格）
> 交叉工件：`01-requirements.md`（冻结）、`01-requirements-review.md`（GATE1 PASS，Q1–Q13 裁决权威）、`03-test-cases.md`（v1 定稿，TC-01~35，RQ=0，OP-14/15 待仲裁）
> 现状基线：主检出 `ab95c5e`（只读抽查均在该基线；worktree `velox-003-velox-client` 为 `feature/003-velox-client` @ ab95c5e，干净，本关口未动代码）
> 执行层：`CLI_PRIMARY=pi` / `CLI_SELECTED=pi` / `CLI_ATTEMPT=1/2`（Pi 会话直接执行评审本体）；已用复审轮数 0/2

---

## 1. 评审结论

**通过（PASS）**——无驳回项，OP-14 / OP-15 经仲裁均为**架构层可闭合、非需求问题**（不退回 SA）。

理由：12 条 FR + 7 条 NFR 全部有设计落点且到 DA 可实施粒度（§2）——§4.3 公开 API 签名精确到参数/返回类型，错误枚举精确到字段，状态机精确到步骤与边界，常量全部给值（base 500ms / max 8s / TTL÷3 / margin 5000ms / close 5s / Drop 2s），DA 拿到即可编码、无需再做架构决策（AA 自报重点④达标）；代码库现状匹配经只读抽查逐项属实，AA 自报修正的两处契约事实（`config_not_found`、心跳路由含 `{name}` 段）**均核实属实**（§3）；9 项备选取舍全部含推荐与否决理由（§4）；03 v1 的 AC-1~16 × TC 覆盖矩阵与架构实现路径逐条交叉成立（§5），RQ=0 属实；S1–S11 冻结清单闭合 TC-06①② / TC-09④ / TC-17 / TC-23 四处留白（§6）；M1 治理前置门五件可机械执行（§7.1）；门槛矩阵与 go 守卫满足 AC-16（§7.3，含 1 条守卫表达式校准裁决 = N1，不驳回）；环境事实（java21/Maven3.10.2/node26/npm11.20/python3.13/pytest9.1.1 可用、go 缺失因 goenv shim 损坏）实测复核一致（§8）。ease F2 契约 F2-ART-01 / F2-ADR-01 / F2-NFR-01 / F2-CLR-01 / F2-ENV-01 / F2-SEM-01 PASS，F2-DELTA-01 合规跳过，F2-MODE-01 / F2-TRC-01 / F2-TST-01 部分以流水线等效工件通过，无对应工件形态的登记缺口节（§9–§10）。观察项 N1–N5 供 DA/TA/编排者携带，不改变结论。

---

## 2. 逐 FR 设计覆盖与可实施性（评审要求 1；AA 自报重点④ §4.3 接口粒度）

### 2.1 逐 FR 覆盖矩阵

| 需求 | 设计落点（02 章节） | 可实施性判定（DA 是否无需再决策） | 证据要点 |
|---|---|---|---|
| FR-1 / AC-1 子系统落地与形态 | §3.2 批次、§3.4 M1 治理门、§4.1 目录布局 | **达标** | 目录树精确到文件级（含 `.gitignore` 追加项与锁文件策略）；workspace members 增补、纯 lib crate 照 velox-common 先例；M1 五件逐件给出插入位置与内容模板 |
| FR-2 / AC-2 注册生命周期 | §4.3.2 签名、§4.3.4 心跳与生命周期 | **达标** | `register → InstanceHandle`、`deregister → DeregisterOutcome`；心跳任务 `tokio::select!` 三路监听；`HeartbeatControl` pause/resume/set_interval；Drop 兜底 spawn 限时 2s；幂等口径（本地已注销 / 服务端 404 → `AlreadyDeregistered`）；重复 register = 新 UUID 实例 |
| FR-3 / AC-3 服务发现 + 快照 | §4.3.2、§4.3.9 | **达标** | `list_services` / `list_instances` / `list_instances_cached` 三签名 + `Snapshot<T>{data,degraded,fetched_at_ms}`；staleness 30s 触发 live 刷新 |
| FR-4 / AC-4 watch 四分支 | §4.3.5 | **达标** | `WatchSession` + `on_change` / `subscribe_stream` / `stop` 双形态；六步状态机（首轮缺省 index 立即快照 → 循环带 index 长轮询 → 响应 index 纠正 → 空转不回调 → Transport 退避重建从最后 index 恢复 → 优雅退出）；钳制 >300→300；HTTP 读超时 = watch_timeout + margin |
| FR-5 / AC-5 配置读取 + 轮询 | §4.3.6 | **达标** | `get_config` / `get_config_key` / `config_poll → PollHandle`；429 归 retryable（5 次退避）；404 `config_not_found` 透传；poll 首回调口径冻结；不依赖服务端 watch（Q4） |
| FR-6 / AC-6 mesh 调用 | §4.3.7 | **达标** | `MeshRequest{service,method,path,headers,body}` / `MeshResponse{status,headers,body,json::<T>()}`；URL 拼装规则；非 2xx 解析两级（velox 契约 → `Api`，否则 `UnknownResponse{status}`）；默认 max_attempts=1；不实现 LB/熔断/编排 |
| FR-7 / AC-7 统一错误契约 | §4.3.3 | **达标** | `VeloxError` 六变体精确到字段；`code()` / `is_retryable()` / `is_degraded()` 三函数；重试分类表逐错误类别标注；退避算法 `delay_n = min(max, base×2^(n-1))` + full jitter `[delay/2, delay]`，jitter 可关供时序断言 |
| FR-8 / AC-8 header 注入点 | §4.3.8 | **达标** | `HeaderInjector::inject(&InjectContext, &mut HeaderMap)` + `InjectTarget{Registry,Config,Mesh}` 三类覆盖；http.rs 单一出口保证全出站；默认不注入；不实现具体方案 |
| FR-9 / AC-9 降级语义 | §4.3.9 | **达标** | 只读（启用缓存）age ≤ staleness → 缓存快照；超时先 live、失败且缓存 → `Snapshot{degraded:true}` + E4；无缓存 → `NoSnapshot`；写路径 max_attempts=1 快速失败 + 后台退避续约 + E6；"不引入新一致性域"论证 |
| FR-10 / AC-10 语义规格 | §4.5、§6.4 | **达标** | 转录清单逐节指明（§4.2/4.3.3/4.3.4/4.3.5/4.3.6/4.3.7/4.3.8/6.4/4.4 + 兼容矩阵初版）；S1–S11 场景表含 AC/TC 对照；冻结时点 GATE2、变更走需求流 |
| FR-11 / AC-11 demo 迁移 | §4.6 | **达标** | 改动面精确到两 crate 的 `Cargo.toml` / `src/main.rs` / `src/lifecycle.rs`（删除）；配置映射（5s 短心跳合法：5<6 短 TTL）论证；行为不变约束 + acceptance.sh 全绿硬判据；不迁移范围明确 |
| FR-12 / AC-12 接入文档与示例 | §4.7 | **达标** | 每语言 README 内容清单 + 最小示例全链路 ≤60 行；五语 `examples/` 落位逐个给出（含 Rust cargo examples 惯例、Java main 方法形态） |

### 2.2 NFR 覆盖

NFR-1（§4.4 依赖选型表 + §6.5）、NFR-2（§6.5 测量口径 + 判定线）、NFR-3（§4.3.4/§4.3.2 close + §6.5）、NFR-4（§4.3.8 E1–E8 + §6.5）、NFR-5（§4.4 基线表 + §6.6）、NFR-6（§3.4 + §6.6）、NFR-7（§4.3.8 日志红线 + §6.5）——**七条全部有量化目标与验证方法**，无空章节、无占位符。

### 2.3 §4.3 接口粒度专项（AA 自报重点④）

**结论：达标。** 依据：
- 公开 API（§4.3.2）为完整 Rust 签名块（`pub async fn … -> Result<…>`），类型全给定（含 `Uuid` / `BTreeMap` / `Duration` / `Arc<dyn Trait>`）；
- 错误模型（§4.3.3）为可编译的 `thiserror` 枚举草案 + 分类函数签名 + 分类表 + 退避公式，无「待定」项；
- 状态机（§4.3.4 心跳、§4.3.5 watch、§4.3.9 降级）均给出分支条件、动作、事件编号与边界处理（404 停任务、钳制、游标纠正、NoSnapshot）；
- 常量与阈值全部给值（TTL/3、500ms/8s、margin 5s、staleness 30s、close join 5s、Drop 2s、重复 register 新 UUID）；
- 四语 API 映射（§4.4）逐语义给出五语形态与并发/退出模型，差异声明为「形态差异、行为等价」。

**一处文档形态瑕疵（记 N2，不驳回）**：§4.3.5 第 3 步括注「空转 200 也回调吗？冻结：空转不回调……」保留了 AA 的自问自答思考痕迹——冻结结论本身明确且被 §6.4 again 冻结（「空转 200 不回调；index 变化才回调」），语义无歧义，但建议 DA 转录 semantic-spec.md 时只转录结论、不转录自问句。

---

## 3. 与代码库现状匹配（评审要求 2；含 AA 两处契约事实修正核实）

| 02 中的事实声明 | 只读抽查结果 @ab95c5e | 判定 |
|---|---|---|
| 根 `Cargo.toml` members 7 项无 velox-client；`velox-client/` 空目录；reqwest 0.12 等依赖已在 `[workspace.dependencies]` | 实读 §2.1 全部属实（reqwest 0.12 json+rustls+http2+stream；tokio/serde/thiserror/tracing/uuid/futures 在位） | 属实 |
| **修正①**：config 单键/整读 404 实际 code = `config_not_found`（01 §5.8 的 `namespace_not_found`/`key_not_found` 为示意名） | `velox-config/src/error.rs:44`：`StoreError::NotFound { .. } => (StatusCode::NOT_FOUND, "config_not_found")`；同文件 43 行 `invalid_namespace`、32 行 `too_many_requests`、48 行 `storage_internal_error` | **修正属实** ✓ |
| **修正②**：心跳路由含 `{name}` 段 `PUT /api/v1/registry/services/{name}/instances/{id}/heartbeat` | `velox-registry/src/api.rs:47-50` 逐字一致 | **修正属实** ✓ |
| config 读面 + 限流默认 10 并发、429 `too_many_requests`、`/healthz` 豁免、无服务端 watch | `velox-config/src/api.rs:33-45`、`config.rs:39-48` 实读一致 | 属实 |
| watch 缺省 index 立即快照、不等立即返回（响应内 index 纠正）、timeout 缺省 30 / 0 或 >300 → 400 | `velox-registry/src/api.rs:177-242`（`should_wait_for_change` 与版本返回）、`:446-488` 边界测试；subsystems.md「API 概览 v0.2」一致 | 属实 |
| registry TTL 默认 30s；错误码全集 instance_not_found / service_not_found / persist_failed / invalid_parameter | `velox-registry/src/config.rs:48`、`error.rs:37-59` 实读一致 | 属实 |
| mesh 数据面 `ANY /proxy/{service}` 与 `/{*rest}`；管理面 :8101 不封装 | `velox-mesh/src/api.rs:26-28` / `:36-40` 实读一致 | 属实 |
| 错误契约 `{"code","message"}` snake_case | `velox-registry/src/error.rs:37-59`、`velox-mono/docs/development.md:83-86` 实读一致 | 属实 |
| demo 两 `lifecycle.rs` 各 179 行、结构相同；main.rs `Arc<Lifecycle>` + spawn(run)；heartbeat_interval_secs 默认 5 | `wc -l` 各 179；provider `main.rs:10,20,51,56,65,88` 六处引用点；`config.rs:47,57` 默认 5 | 属实 |
| acceptance.sh 实存于 `velox-demo/scripts/`（Q13 修正裁决）、短 TTL 6s / sweep 2s | `ls` 实存；acceptance.sh 第 11/200/201 行短 TTL 注记与 `VELOX_REGISTRY__REGISTRY__HEARTBEAT_TTL_SECS=6` | 属实 |
| 宪章 Version 1.0.0 / Directory Structure 滞后（adr「当前至 0004」实存 0006）/ Clarifications #1、#5 | 宪章 `**Version**: 1.0.0` 行 + 第 89 行 + 第 128 行实读一致；ADR 目录 0001–0004+0006 | 属实（M1 修订细节见 N3） |
| `scripts/test.sh` 档位 --lint/--fast/--unit；`scripts/run.sh` start/stop/restart/status/logs | 实读 test.sh:6-8,23-27；run.sh:184-196 | 属实 |
| worktree `feature/003-velox-client` @ ab95c5e、干净 | `git worktree list` / `git -C … status --short`（无输出）/ `branch --show-current` | 属实 |

**结论：§2 现状表全部属实，AA 两处主动修正均经证据确认，无失实契约描述。**

---

## 4. 备选方案取舍核对（评审要求 3）

§7 九项（A1–A9）逐项核对：每项均含「备选 ≥2 + 推荐 + 否决理由」，无「仅列不判」或「无理由否决」：

| 议题 | 推荐 | 否决理由核对 | 判定 |
|---|---|---|---|
| A1 Rust HTTP 层 | reqwest（workspace 已有） | 否决手写 TcpStream（重复造轮子、chunked/TLS 边界成本）、hyper 直连（低层封装成本转嫁） | 成立：零新增依赖与 §2.1 事实一致 |
| A2 语义规格载体 | 独立 semantic-spec.md | 否决仅 Rust doc comment（非语言无关）、JSON 代码生成（v0.x 无需求、双源维护） | 成立：TC-23 需机械判据路径 |
| A3 Java JSON | Jackson-databind | 否决 org.json（API 弱）、Gson（动能弱于 Jackson），1 依赖在 NFR-1 白名单 | 成立 |
| A4 Python HTTP | httpx | 否决 requests（无官方 async、超时粗）、urllib（无连接池、长轮询笨重） | 成立：长轮询超时控制为 AC-4 所需 |
| A5 门槛脚本落位 | 修改既有 scripts/test.sh | 否决新增根脚本（触 Clarifications #5、入口分裂）、只写宪章（无机械判据） | 成立：AC-16「纳入门槛脚本并可执行」需可执行载体 |
| A6 快照缓存语义 | cache-first + staleness + 降级标识 | 否决 live-first（违 AC-3③）、cache-only（陈旧无界违 C6） | 成立：同时满足 AC-3③ 与 AC-9① |
| A7 心跳任务模型 | 每实例一任务 | 否决共享调度器（handle 生命周期耦合复杂） | 成立：单进程少量实例量级 |
| A8 Python 异步形态 | 同步主 API + 线程 | 否决 asyncio/双轨（生态分裂推高 CONS 成本，后置演进） | 成立：R5 脚本场景主流同步 |
| A9 仓库布局 | Q1 裁决落位 | 否决五语全收 velox-client/（绕 workspace 惯例、工具链语义混乱） | 成立：Q1 已闭合，本文未重开 |

**结论：九项取舍全部成立，否决理由有证据、无随意取舍。**

---

## 5. 可测性交叉检查（评审要求 4）与 RQ 清单核对

### 5.1 AC × 架构实现路径 × TC 交叉矩阵

| AC | 架构实现路径 | 03 覆盖 TC | 交叉判定 |
|---|---|---|---|
| AC-1 | §3.4 M1 门 + §4.1 布局 + §2.1 事实 | TC-01（BUILD+GOV 四分支） | 闭合：①members 命中②目录落位③run.sh status④三件一致，全机械可查 |
| AC-2 | §4.3.2 register/deregister + §4.3.4 心跳状态机 | TC-02/03/04/05/06 | 闭合：间隔 TTL/3、3 次失败不误剔、幂等口径均可测；TC-06③ 自动钩子按 OP-6 降级脚本/手工验证（执行注记，非缺口） |
| AC-3 | §4.3.2 `list_*_cached` + §4.3.9 Snapshot | TC-07/08 | 闭合：healthy 过滤 + 二次命中 + 显式刷新 + 降级标识 |
| AC-4 | §4.3.5 六步状态机 + 钳制 | TC-09（四分支）/10（边界） | 闭合：四分支逐条对应 TC-09①~④；④钳制口径由 §6.4 冻结（见 §6） |
| AC-5 | §4.3.6 get/poll + §4.3.3 429 retryable | TC-11/12/13/14 | 闭合：429 退避 5 次、超限抛错、poll 首回调、404 code 透传；TC-14① 的示意 code 由 §2.2 修正为 `config_not_found` |
| AC-6 | §4.3.7 MeshRequest/Response + URL 拼装 | TC-15/16/17/18 | 闭合：2xx、非 2xx 结构化、默认地址/覆盖/优先级、非法 URL |
| AC-7 | §4.3.3 六变体 + 分类表 | TC-19（六分支） | 闭合：4 稳定 code + 非 JSON + 缺 code 归一 UnknownResponse 保留状态码 |
| AC-8 | §4.3.8 HeaderInjector + 单一出口 | TC-20 | 闭合：注入点存在、三类 target 全出站、默认零注入 |
| AC-9 | §4.3.9 降级状态机 + Snapshot.degraded | TC-21（四断言）/22 | 闭合：只读降级/写快失败/恢复续约/无崩溃 + NoSnapshot 边界 |
| AC-10 | §4.5 转录 + §6.4 S1–S11 | TC-23（冻结核验）/24（五语 CONS） | 闭合：五项口径 + 场景清单冻结；冻结前临时判据由 OP-14 仲裁闭合（§6.1） |
| AC-11 | §4.6 demo 迁移 | TC-25/26/27 | 闭合：四命令、acceptance.sh（Q13 锚点）、lifecycle.rs 消解 |
| AC-12 | §4.7 README + examples | TC-28 | 闭合：五语文档 + 实跑抽查 |
| AC-13 | §4.4 依赖选型 + §6.5 GOV | TC-29 | 闭合：零新增/白名单/[workspace.dependencies] 纪律 |
| AC-14 | §6.5 测量口径 + 判定线 | TC-30 | 闭合：P99 <1ms / <10MB / CPU <1%，测量口径明确（SDK 进入到响应解析完成，不含网络） |
| AC-15 | §4.3.4 close + 幂等 + §4.4 并发模型 | TC-31 + TC-06 | 闭合：优雅退出、幂等、各语言内存模型安全 |
| AC-16 | §4.4 基线表 + §6.6 门槛矩阵 | TC-32/33 | 闭合：五语基线构建 + 命令矩阵 + go 守卫（N1 守卫表达式校准见 §7.3） |
| NFR-4 / NFR-7（无独立 AC，GATE1 N3 授权补齐） | §4.3.8 E1–E8 + 日志红线 + §6.5 | TC-34 / TC-35 | 闭合：观察项补齐用例已在 03 定稿落地 |

**结论：AC-1~16 全部具备架构实现路径且有对应 TC，无覆盖缺口、无可测性悬空。**

### 5.2 RQ=0 核对

03 §6.1 声明「需求问题（RQ-x）无」，并给出四条依据：①AC-11② 锚点经 Q13 修正裁决明确；②AC-14 数值经 Q-附 确认判定线；③AC-4④/§5.4 双策略由 AC 文本「或按规格处理」+ GATE2 冻结承载，服务端 301→400 锚点已实证；④NFR-4/7 由 GATE1 N3 授权补 TC-34/35。本关口逐条复核：四条依据均与 GATE1 裁决报告 §3 一致，且 02 §6.4 已把③的「钳制」冻结为唯一口径（消除双策略歧义）。**RQ=0 成立，无需求问题，故无「退回 SA 定向修订」事项**（OP-14/15 仲裁见 §6，均为架构层闭合）。

---

## 6. OP-14 / OP-15 仲裁与冻结留白闭合（AA 自报重点②）

### 6.1 OP-14 仲裁（语义规格文档与一致断言场景清单 GATE2 冻结）

- **仲裁结论：由 GATE2 闭合，非需求问题，不退回 SA。**
- **闭合证据**：02 §6.4 已冻结五项语义口径（心跳 TTL/3 + 失败快速重试 + 404 停任务；退避 500ms/8s/full jitter/读5写1；可重试类别 Transport+5xx+429；降级缓存只读带标识+写快失败+后台续约+NoSnapshot；错误解析稳定 code 透传+UnknownResponse 归一保留状态码+message 不本地化）、生命周期口径（deregister 幂等、重复 register 新实例、退出兜底）、watch 口径（钳制 300、空转不回调、index 变化才回调、断线重建）、场景清单 S1–S11（逐场景含 AC/TC 对照）；§4.5 定义语义规格落位 `velox-mono/docs/specs/003-velox-client/semantic-spec.md` 与逐字转录范围，冻结时点 GATE2、变更走需求流。
- **对 TC 的效力**：03 TC-23（GATE2 时点核验 TC-09/12/17/19/21 留白闭合）与 TC-24（五语 CONS）的临时判据（AC 文本 + BRD §5.1–5.5）自 GATE2 起切换为冻结规格口径；DA 于 M1 转录 semantic-spec.md 时**不得增改语义**（§4.5），本评审报告 + 02 §6.4 即冻结来源。
- **仲裁记录口径**：03 §6.2 OP-14 状态可由编排者/TA 更新为「✅ GATE2 闭合（语义规格冻结，TC-23/24 判据切换）」；本关口只登记裁决，不代改 03（QA 写权限仅限本报告 + 证据文件）。

### 6.2 OP-15 仲裁（非 Rust 批次 e2e 场景脚本落位与命名）

- **仲裁结论：由 GATE2 闭合，非需求问题，不退回 SA。**
- **闭合证据**：02 §4.1 目录树逐语言给出 `clients/{go,java,typescript,python}/scripts/e2e.sh`；§6.1 定义每脚本三步编排（①探测核心健康，未起则 `scripts/run.sh start core`；②跑本语言 cons 测试 S1–S11；③仅当本脚本启动过核心才反向 stop）；Rust 批次 e2e = `cargo test -p velox-client -- --ignored` + `bash velox-demo/scripts/acceptance.sh`（Q13 锚点）；§9 Q13 行显式「本文定稿其形态与命名：clients/<lang>/scripts/e2e.sh——GATE2 复核」。**落位与命名均已定稿，无悬空。**
- **对 TC 的效力**：03 §1.1 e2e 行与 TC-26 的非 Rust 批次留白由此闭合；`e2e.sh` 属 DA 实现产物（各语言批次内交付），命名/路径不再是开放问题。
- **仲裁记录口径**：03 §6.2 OP-15 状态可更新为「✅ GATE2 闭合（clients/<lang>/scripts/e2e.sh，三步编排）」。

### 6.3 四处留白闭合核对（TC-06①② / TC-09④ / TC-17 / TC-23）

| 留白 | 03 原表述 | 02 冻结口径 | 闭合判定 |
|---|---|---|---|
| TC-06① 未 register 先 deregister / ②重复 register | 「按语义规格统一口径，GATE2 冻结」「新实例覆盖或明确错误」 | §4.3.4：本地已注销或服务端 404 → `AlreadyDeregistered`；重复 register = 新 UUID 实例，SDK 不覆盖不报错，文档明示业务应避免 | **闭合**（两分支均唯一化） |
| TC-09④ timeout_secs>300 | 「钳制 ≤300 或显式参数错误，GATE2 定稿；超限请求不发往服务端」 | §4.3.5 第 2 步 + §6.4：一律钳制为 300 后发出，原值不发往服务端 | **闭合**（选钳制，排除参数错误分支） |
| TC-17③ 构造参数 + env 并存 | 「优先级进语义规格，GATE2 冻结」 | §4.2 设置表 + 地址解析优先级：构造参数 > 环境变量 > 默认值（三地址同口径） | **闭合** |
| TC-23 场景清单与五项口径 | 「GATE2 时点核对冻结」 | §6.4 五项口径 + S1–S11 场景表 + §4.5 转录规则 | **闭合** |

**S1–S11 与 AC 对账**：S1→AC-2①②③、S2→AC-2④⑤、S3→AC-3①②、S4→AC-3③、S5→AC-4、S6→AC-5、S7→AC-6、S8→AC-7、S9→AC-8、S10→AC-9、S11→AC-15/§5.7（TC-06）；逐一对应且有 TC 编号，**无孤儿场景、无未覆盖 AC 断言**。§4.6 自报「待 GATE2 确认」的四处留白即上表四项，本评审确认闭合。

---

## 7. AA 自报重点①③④与环境事实核对

### 7.1 重点①：§3.4 M1 治理前置门可机械执行性

M1 五件 + 完成判据逐件核对：

| M1 工件 | 机械判据 | 可执行性判定 |
|---|---|---|
| subsystems.md 新条目 | 插入位置明确（registry 节后、demo 节前；实读现有节序 mono/mesh/config/registry/demo 吻合）+ 内容模板六段（定位/做不做/部署模型/API 概览/关键配置/演进路线） | **可执行** |
| ADR 0007 | 命名 `0007-multi-language-client-sdk.md`、格式参照 0002、D1–D8 全文收录、5 项备选已否决、顺带修 N4 | **可执行**（0005 缺位、下一个确为 0007） |
| constitution.md v1.0.0→v1.1.0 | Directory Structure 增两行、Clarifications #5 例外登记、#1 门槛扩展；AGENTS.md 同步子系统的表 + 常用命令 | **基本可执行**；细节校准见 N3（宪章无独立 changelog 节，Version 行即修订记录） |
| architecture.md 同步 | 拓扑 mermaid 直接采用 §3.2；通信协议表补一行 | **可执行** |
| semantic-spec.md v1.0 | §4.2/4.3.3/4.3.4/4.3.5/4.3.6/4.3.7/4.3.8/6.4/4.4 + 兼容矩阵初版逐字转录；头部冻结标注 | **可执行**（转录范围逐节列明）；注意 N2（只转录冻结结论） |

完成判据 TC-01④：`docs/subsystems.md` 含 velox-client 条目 ∧ `docs/adr/0007-*` 存在 ∧ 宪章 Directory Structure 含 `clients/` 行且版本号递增 ∧ AGENTS.md 总表含 velox-client 行 ∧ 三者相互一致——全部可脚本断言，**M1 前置门机械可执行**（N6 落地成立）。

### 7.2 重点③：§6.6 门槛矩阵与 go 守卫（AC-16）

- 命令矩阵（冻结）覆盖五语，每语给出「门槛命令（UT/IT，无需核心）+ 工具链守卫 + CONS/e2e 命令」三列，**满足 AC-16「各语言检查命令纳入门槛脚本并可执行」的设计要求**。
- `scripts/test.sh` 修改方案明确「修改既有文件增 clients 段、不新增根脚本（D7）」，含 `--clients` / `--rust-only` 旗标与 `CLIENT_GATE_SKIPPED lang=<lang> reason=<...>` 留痕格式，汇总行示例给出——不静默、不失败、不 die（工具链缺失时），与 GATE1 §6.2④ 一致。
- go 守卫：`go version` 失败 → 跳过并留痕，补验命令（`brew reinstall goenv` 或直装 Go ≥1.22 后移除 shim）与 GATE3 降级口径均给出。
- Python 守卫表达式需校准（N1，见 §8.2），不改变「门槛矩阵满足 AC-16」的结论。

### 7.3 重点④（§4.3 接口粒度）

见 §2.3：**达标**。

---

## 8. 环境事实核对（评审要求 6）

### 8.1 实测结果

| 工具 | 02 §2.5 留痕 | 本关口实测 | 判定 |
|---|---|---|---|
| java | 21.0.2 ✓ | `java -version` → 21.0.2 LTS | 属实 |
| Maven | 3.10.2 ✓ | `mvn -v` → Apache Maven 3.10.2 | 属实 |
| node / npm | 26.13.1 / 11.20.0 ✓ | `node -v` → v26.13.1；`npm -v` → 11.20.0 | 属实 |
| python3 | 3.13.0 ✓ | `python3 --version` → Python 3.13.0 | 属实 |
| pytest | 9.1.1 ✓ | `pytest --version` → 9.1.1（`/opt/homebrew/Caskroom/miniconda/base/bin/pytest`）；**`python3 -m pytest --version` → No module named pytest（pyenv python3）** | 版本属实，调用入口双形态 → N1 |
| go | 缺失（goenv shim 损坏） | `go version` → `/Users/jon/.goenv/shims/go: line 21: /opt/homebrew/Cellar/goenv/2.2.39/libexec/goenv: No such file or directory`；`command -v go` → shim 路径存在但损坏 | **属实**（原因与 §2.5/R2 完全一致） |
| cargo/rustc | stable 频道 ✓ | `rust-toolchain.toml` channel=stable（注释锁 1.100.0）；工作树基线一致 | 属实 |

### 8.2 环境事实引出的守卫校准裁决（N1，不驳回）

**问题**：§6.6 Python 守卫写为「`command -v python3` 且 `python3 -m pytest --version` 可用」，本机该探测失败（pyenv python3 无 pytest 模块），但 §6.6 同表的 Python 门槛命令 `python3 -m venv .venv && .venv/bin/pip install -e '.[dev]' -q && .venv/bin/pytest -m "not cons" -q` **经本关口实测可执行**（在 /tmp 建 venv → pip install pytest → `.venv/bin/pytest --version` → 9.2.0 ✓）。即守卫会把一个实际可执行的语言误判为 SKIPPED，与「工具链缺失才跳过」的设计意图相悖。

**GATE2 裁决（补充冻结，DA 按此实现，无需再决策）**：Python 守卫探测改为与执行路径一致——`command -v python3 && python3 -m venv <临时目录>` 成功即视为可执行（pytest 由 `.venv/bin/pip install -e '.[dev]'` 自行安装，不依赖系统 pytest）；不得用 `python3 -m pytest --version` 作为跳过条件。§2.5 的「pytest 9.1.1 ✓」留痕保留（版本事实属实，入口为 miniconda `pytest` 命令），但执行口径以 venv 自装为准。**该裁决为 §6.6 的局部校准，不改变命令矩阵其余四语、不改变 go 守卫、不触 AC-16 判定口径。**

---

## 9. ease 关口契约执行记录（`brd-flow-2-to-flow-3.md`，Standard 档必做）

| Gate ID | 必须验证的内容 | 结论 | 证据 / 反证尝试 |
|---|---|---|---|
| F2-ART-01 | arch/detail/API 报告章节、owner、风险、迁移、回滚、handoff 完整 | **PASS（流水线等效）** | 02 九章 + 附录齐全（§1 需求映射 / §2 现状 / §3 方案 / §4 模块接口 / §5 数据 / §6 测试策略 / §7 备选 / §8 风险工作量 / §9 裁决处置 + 完备性自查）；owner = CHANGE_ID/工序头部明确；风险 R1–R8 逐条含缓解；迁移/回滚 = §5.2/5.3（零数据迁移、workspace 追加式、--rust-only 逃生口）；handoff = §11 下游携带事项（本报告）+ 02 头部输入声明。反证尝试：空章节/占位符/无失败语义——未发现（§4.3 各状态机均含失败分支） |
| F2-ADR-01 | 每个重大决策比较≥2方案，含证据、风险、可逆性、ADR 及追溯；`重大决策集合 = ADR/等价记录集合` | **PASS** | 重大决策 D1–D8（§3.3）中需取舍者均由 §7 A1–A9 以 ≥2 备选 + 否决理由承载；ADR 0007 决策要点与 M1 物化方案已设计（§3.4 第 2 条）；集合对账：D1–D8 ↔ ADR 0007 决策要点 ↔ §7 备选，无孤儿决策；可逆性（--rust-only 逃生口、分批独立 GATE3、源码交付）已述。ADR 实物在 M1 生成（本关口 artifact 缺口见 §10 G1） |
| F2-NFR-01 | 每项 NFR 有量化目标与验证方法；`NFR 需求集合 = 设计响应集合 = 验证计划集合` | **PASS** | §6.5 七行逐条含方法与判定线；对账 NFR-1~7（01 §3）= §6.5 七行 = 03 TC-29/30/31/34/35/32-33/29 验证计划；集合相等，无未响应 NFR |
| F2-DELTA-01 | 增量摘要、Δ 标记与 Flow 1 一致 | **合规跳过** | 契约自述按模式适用；本 feature 为新子系统（非 incremental-domain），无 Δ 标记集合；01 §2.4 语义漂移对账 = 无漂移 |
| F2-CLR-01 | 入口决策、clarify、用例冲突、低置信度人工确认完成；开放架构决策集合必须为空 | **PASS** | Q1–Q13 由 GATE1 闭合，02 §9 逐条落实；OP-14/15 经本评审 §6 闭合；RQ=0（§5.2）；02 §4.3 所有「冻结」口径均给定唯一值（含 §4.3.5 钳制、§4.3.4 幂等）——开放架构决策集合 = ∅。N1 守卫校准为本关口裁决（非开放项） |
| F2-ENV-01 | 独立 GitFlow 特性分支及工作目录已验证 | **PASS** | `git worktree list`：主检出 `/Users/jon/opensource/velox` @ ab95c5e [develop]，worktree `/Users/jon/opensource/velox-003-velox-client` @ ab95c5e [feature/003-velox-client]；`git -C … status --short` 无输出（干净）；context.json git 块（branch/worktree_path/policy auto/isolation active）一致 |
| F2-MODE-01 | new：可编译骨架、UC/BR TODO、失败测试骨架、manifests 完整 | **部分 PASS + 缺口登记** | 本流水线无「骨架生成」工序形态；等效证据 = §4.1 目录/文件清单 + §4.3.2 API 签名草案 + §4.4 各语言文件清单 + §6.1/§6.2 测试骨架设计（UT/IT/CONS 分层、门控命令）——均为可编译骨架的规格描述，实物由 F-DA 生成。骨架实物/manifests 无对应工件形态 → §10 G2 |
| F2-TRC-01 | ≥80% 设计要点追溯；NEW/MOD UC/BR 设计覆盖 100%；无孤儿/废弃引用 | **PASS（等效）** | 02 §1 FR/AC→章节映射表 20 行（FR-1~12 + NFR-1~7 含无独立 AC 的 NFR-4/7）= 100% 设计覆盖；§6.4 S1–S11 场景逐条带 AC/TC 对照（§6.3）；03 §4 AC×TC 矩阵无缺口；无孤儿设计项（§2 逐 FR 矩阵一一对应）。追溯矩阵工件形态缺失 → §10 G3 |
| F2-TST-01 | 测试文档、UC/BR 映射、≥2 技术、风险优先级、接口覆盖与分层案例合格；接口集合双向相等 | **PASS（等效）** | 03 v1：TC-01~35 五层（UT/IT/CONS/e2e/BUILD + GOV/DOC）≥2 技术；§4 AC 覆盖矩阵含 P0/P1 优先级；§5 边界 12 项对照；接口覆盖 = 02 §2.2 契约表 10 行（注册/心跳/注销/服务列表/实例列表/watch/config 单键/整读/列 ns/mesh）↔ 03 TC 引用（TC-02/04/07/09/11/15 等）双向对账无遗漏。「API 报告」独立工件形态缺失 → §10 G4 |
| F2-SEM-01 | Flow 2 未静默改变业务事实 | **PASS** | 02 §2.2 主动修正两处示意名/路由（config_not_found、心跳 {name}）并经本关口实证（§3）；§9 逐条落实 GATE1 Q1–Q13 裁决，未引入新语义；Q13 修正裁决锚点采纳、Q10 两点口径分述、Q12 冻结来源明确。无语义漂移 |
| TC 与架构证据补充验收 | durable-test-assets selection 与长期 TC、高风险义务有案例、revision/hash 与运行证据对账 | **部分 PASS + 缺口登记** | 等效：03 §1.3 v0→v1 处置痕迹 + §6.2 OP 全集 = selection 记录；高风险义务（并发安全 R1、go 缺失 R2、治理前置 R8、demo 回归 R3）均有 TC-31/32/01/26 覆盖；revision/hash = 03 v1 头部状态 + 快照证据文件。资产脚本（manage_test_assets.py）与真实运行证据属 Flow 3 执行轮产物 → §10 G5 |
| E2E 条件验收 | 已接入只验收本次选择场景；blocked/skipped 不算 PASS | **PASS（设计层）** | 已接入：02 §6.1 e2e = Rust acceptance.sh + 各语言 e2e.sh（Q13/OP-15 闭合）；本次选择场景 S1–S11（§6.4）与 TC-26；设计核对范围/断言/执行条件齐备；真实逐例结果属 F-TA-F/GATE3（本关口不验执行结果，符合 GATE2 职责） |
| 内置文档追溯验收 | 稳定 ID / 锚点 / ID-path 一致性 / 图谱快照 | **缺口登记** | 流水线无追溯图谱工件形态；等效 = 02 §1 映射表 + 03 §4 AC×TC 矩阵 + 本评审 §5 交叉矩阵；图谱快照无对应工件 → §10 G6 |

---

## 10. ease 契约缺口（登记，不作为驳回依据）

| # | 契约项 | 缺口描述（流水线布局无对应工件形态） | 建议补齐（责任工序，Standard 不强制） |
|---|---|---|---|
| G1 | F2-ADR-01 | ADR 0007 实物尚未生成（M1 治理前置提交内容，§3.4 已给出完整决策要点与格式模板） | F-DA M1 提交时生成（本需求内已有工序，非缺口性返工）；本关口以设计决策集合 D1–D8 + §7 备选对账等效验收 |
| G2 | F2-MODE-01 | 可编译骨架 / manifests / 失败测试骨架实物未生成（F-DA 实施产物） | F-DA 按 §4.1/§4.4 文件清单生成；02 已给出规格级骨架描述 |
| G3 | F2-TRC-01 | 独立追溯矩阵工件形态缺失 | 02 §1 + 03 §4 + 本评审 §5 等效承载；如需兼容可由编排者用 harness `document_graph.py` 生成快照（可选） |
| G4 | F2-TST-01 | 独立「API 报告」工件形态缺失 | 02 §2.2 契约事实表 + §4.3 接口签名等效承载；接口集合双向对账已执行（§9 F2-TST-01） |
| G5 | TC/架构证据补充 | `manage_test_assets.py` 资产脚本与真实运行证据（revision/hash + 执行快照）属 Flow 3 | F-TA-E/F 执行轮与 GATE3 终验产出；本关口只验设计层 selection 与义务覆盖 |
| G6 | 内置文档追溯 | 图谱快照工件形态缺失 | 同 G3，可选补齐；不阻塞 |

---

## 11. 观察项（不驳回，供下游携带）

| # | 描述 | 证据位置 | 处置建议（已裁决者按裁决执行） |
|---|---|---|---|
| N1 | §6.6 Python 守卫探测式 `python3 -m pytest --version` 在本机 pyenv python3 下失败（pytest 9.1.1 实存于 miniconda `pytest` 命令；venv 自装 pytest 可执行），会把可执行语言误判 SKIPPED | 02 §6.6 守卫列；§8 实测 | **按 §8.2 GATE2 裁决执行**：守卫改为 `command -v python3 && python3 -m venv <tmp>` 成功即可执行；不得用 `python3 -m pytest --version` 作跳过条件；DA 无需再决策 |
| N2 | §4.3.5 第 3 步括注保留 AA 自问自答「空转 200 也回调吗？冻结：空转不回调……」的思考痕迹 | 02 §4.3.5 步骤 3 | 冻结结论明确（§6.4 再冻结），语义无歧义；DA 转录 semantic-spec.md 时只转录结论、去掉自问句 |
| N3 | §3.4 M1 第 3 条「宪章修订（版本 v1.0.0→v1.1.0，修订记录追加一行）」——宪章无独立 changelog 节，仅有 `**Version**: 1.0.0 \| **Ratified**: … \| **Last Amended**: …` 行（第 132 行） | 02 §3.4；宪章第 132 行（实读） | M1 执行时更新 Version / Last Amended 行即可（不必新增章节）；判据「版本号已递增」仍机械可查，不影响 TC-01④ |
| N4 | §4.3.5 index 类型跨语言映射：TS `number` 仅 2^53 安全域、Java `long` 与 Rust/Go `u64` 上界不同；规格已注「TS number 2^53 安全域」但未给超界请求在服务端的实际响应（服务端 u64 接受、TS 侧精度丢失风险） | 02 §4.3.5 末段、§5.1 类型映射；服务端 api.rs:446-488 边界（超精度 → 400） | 不需返工；建议 semantic-spec.md 冻结注记「TS 侧拒绝 >2^53 的 index（构造期/解析期）」，属规格描述补强，不改变架构决策；F-TA-D/DA 可在实现时按 400 归一处理 |
| N5 | 02 头部称「GATE2 复核 TC-01~TC-37」，而 03 v1 定稿为 TC-01~35（v0 的 TC-1~37 已按 §1.3 处置痕迹重编号） | 02 头部交叉引用行；03 §1.3 处置表 | 不需返工；02 §1 正文映射表与 §6.4 场景表均已用 v1 编号且本评审交叉核对通过，头部数字为旧稿残留；编排者归档时可顺手订正（不影响判据） |

---

## 12. 驳回项

**无。**（本关口 PASS；OP-14 / OP-15 经仲裁均为架构层闭合、非需求问题，无「退回 SA 定向修订」事项；RQ=0 成立。）

---

## 13. 下游工序携带注意事项

1. **冻结口径权威来源**：02 §6.4 五项语义口径 + S1–S11 + §4.6 生命周期口径 + §4.2 设置表为 GATE2 冻结内容；DA 于 M1 逐字转录 `velox-mono/docs/specs/003-velox-client/semantic-spec.md`（N2：只转录结论，去自问句；N4：建议补 TS 2^53 注记）。
2. **OP-14 / OP-15 闭合**：03 §6.2 两项状态可更新为「✅ GATE2 闭合」（语义规格冻结 / `clients/<lang>/scripts/e2e.sh` 三步编排）；QA 不代改 03，由编排者/TA 处理。
3. **N1 裁决须落实**：§6.6 Python 守卫探测式按 §8.2 校准（venv 可用性），否则 Python 批次会被误跳过，影响 AC-16。
4. **M1 前置门**（§3.4）：五件治理工件先于一切代码提交；TC-01④ 机械判据；宪章版本号更新 Version/Last Amended 行（N3）。
5. **两处契约修正以 AA 实证为准**：config `config_not_found`（error.rs:44）、心跳路由 `{name}` 段（api.rs:47-50）；03 TC-14① 的示意名以服务端实际 code 校验。
6. **风险档维持 Standard**；go 缺失（goenv shim 损坏）已实测确认，Go 批次按 §6.6 守卫 + GATE3 降级留痕口径处理，不得记「未跑」。

---

*评审人：QA（GATE2）｜评审基线：主检出 `ab95c5e`（worktree `feature/003-velox-client` 干净）｜证据文件：`.eases/003-velox-client/checklists/admission-GATE2.json`（内嵌 `velox-mono/docs/specs/003-velox-client` 工作树快照）*
