# 测试用例（v1 定稿）：001-trace-stainings（服务调用链路探测染色）

> 状态：**v1 定稿**——已对齐 `docs/specs/001-trace-stainings/01-requirements.md` 冻结 AC（AC-1~AC-8；GATE1 PASS，第 1 轮）；自 v0 草案（F-TA-C 产物）升级，v0→v1 追溯与作废留痕见 §5.2。
> 返工修订记录：GATE2 REWORK 第 1 轮 **F-1**（2026-12-03，TA）——染色关键字检索 5 处（§2.4 判定点汇总、TC-02②、TC-03③、TC-04④、TC-12③）统一改为 `grep -F "[vx-probe]"` 固定串并补语义注记（§2.4）；判定逻辑与 AC 映射不变，其余章节/用例/OP/侦察笔记零改动。
> 上游裁决落位：OP-1~8 与 Q1-Q9 均已按各自建议默认方案采纳（GATE1 在案），本稿按裁决落位，无未决 OP（对照表见 §1.1）。
> GATE1 观察项处置：**N-1（AC-5 隐含 ≥2 健康实例前提）→ TC-05 强制对齐**（前置/环境准备/判定方式与 AC-5 一致）；N-2（`pick()` 合并"服务不存在/实例为空"，两态区分依赖 peek 检视快照）→ 记为用例判定的实现依赖（§2.3）；N-3（README 内网定位与敏感信息提示）→ 并入 TC-03 文档检查项。
> 侦察基线：仓库根 develop @ `c7a953c`（v0 侦察结论沿用，本轮只读补核夹具事实见 §2.3）；本工序纯设计，未执行任何测试。
> 约束遵守：未读取 02-architecture.md（AA 同波产出）；FR-3 声明报告字段 schema 由架构定稿——本稿判定一律锚定 01 冻结的**最低字段集**（`probe_id`/`result`/`steps`/`request` + FR-2 四步事实），不预设 schema 细节。

---

## 1. 测试范围与分层策略

**范围内**：mesh 数据面探测链路全行为——触发头识别（FR-1）、四步链路模拟与第 5 步截断（FR-2）、JSON 报告（FR-3）、染色日志（FR-4）、可见性双通道（FR-5）、零副作用（FR-6）、异常/降级链路（FR-7）；回归保护面（普通转发零变化，NFR-2）；性能与并发（NFR-1）；日志基建符合性（NFR-3）与健壮性/安全边界（NFR-4）；demo 活体验收。

**范围外**（01 §6，不设用例）：跨服务 trace 上下文传播、多跳探测传播、探测历史持久化、流量染色分流、gRPC、registry/config 控制面操作链路探测、探测鉴权、velox-demo 业务代码改造。

| 层级 | 边界 | 承载用例 |
| ------ | ------ | ---------- |
| L1 单元测试 | DA 随实现附带：`forward()` 探测分支、discovery 只读 peek 语义（不推进游标）、报告构造纯函数 | TC-05/TC-10 的判定前提（peek 只读） |
| L2 集成测试（主力层） | `velox-mesh/tests/`，`axum::Router` 直起不占真实端口 + **假上游计数器** + **mock registry** + **日志文件断言**（临时日志目录） | TC-01~TC-11 |
| L3 e2e 活体 | velox-demo 五服务真实拓扑（:8100/:8101/:8200/:8300/:9000/:9100），脚本化 curl/jq | TC-12 |
| 手工/检查项 | 文档操作说明核对、代码纪律核对 | TC-03④、TC-11③ |

执行档位预告（供 F-TA-E 判定触发，不预先免跑）：T0=新增 mesh 套件 + `cargo test --workspace`；T1 条件触发（本次触数据面装配/转发热路径，P0 活体链路由 L3 兜底）；T2 条件触发（触热路径共享模块 proxy.rs/discovery.rs，按 DA 变更面判定）；T3 条件触发（探测属数据面端到端行为）；终验轮 T2/T3 无条件兜底。

### 1.1 OP 裁决落位表（v0 开放问题 → 冻结结论）

| OP | v0 议题 | 裁决（上游采纳，GATE1 在案） | 本稿落位 |
| ---- | -------- | ------------------------------ | ---------- |
| OP-1 | 关键字格式与唯一链路标识 | Q1/FR-4：固定编译期常量 `[vx-probe]`（行文本内，不可配置）；`probe_id` 唯一（uuid v4）；结构化字段 `probe_id` + 步骤名；INFO 级 | TC-01/TC-02/TC-09 判定点 |
| OP-2 | 探测触发方式与入口 | Q2/FR-1：数据面请求头 `X-Velox-Trace-Probe: 1`（仅值 `1` 触发）；无管理面端点；v1 不加鉴权 | TC-01/TC-04 |
| OP-3 | 链路探测范围边界 | FR-2/FR-6/01 §6：仅 mesh 数据面四步模拟、第 5 步截断；无跨进程传播、无控制面探测、仅消费本地快照 | TC-01/TC-07/TC-09 |
| OP-4 | 探测日志可见性 | Q3/FR-5：INFO 级 + `RUST_LOG=info` / `VELOX_MESH__LOG__LEVEL=info` 调级说明 + 响应报告兜底；不破坏默认 warn 语义、无独立级别/文件 | TC-02/TC-03/TC-11 |
| OP-5 | 探测副作用边界 | Q5/FR-6：零副作用；不推进 LB 轮询游标（只读 peek 预览） | TC-05 |
| OP-6 | 探测结果呈现载体 | FR-3/FR-5：结构化 JSON 报告为权威通道（`probe_id`/`result`/`steps`/`request`），日志为证据通道，双通道互补 | TC-01/TC-02/TC-03 |
| OP-7 | 异常链路探测语义 | Q4/FR-7：异常探测"正常完成"——HTTP 200 + `result` 枚举（`ok`/`no_such_service`/`no_healthy_instance`），终止于服务发现步；**不做连通性检查**（上游不可达不构成探测输入） | TC-06/TC-07；v0 TC-06 作废（§5.2） |
| OP-8 | 探测能力配置开关 | Q6/Q1：v1 不新增配置节、关键字不可配置、无 `[trace]` 节 | TC-04/TC-11 配置面零变化核对 |

## 2. 测试环境与基建（含 v0 侦察结论）

### 2.1 框架与命令（仓库根执行，CI 四门槛）

- `cargo build --workspace` / `cargo test --workspace` / `cargo fmt --all --check` / `cargo clippy --workspace --all-targets -- -D warnings`（constitution III 交付门槛，AC-8 判定项）。
- L2 主命令：`cargo test -p velox-mesh`（本 feature 落地 mesh 首个 `tests/` 集成套件）；L3：`bash velox-demo/scripts/acceptance.sh`（真实端口五服务，curl+jq）。

### 2.2 v0 侦察结论沿用（精要）

- **日志设施**：五二进制统一 `velox_common::init`；等级链 `RUST_LOG(非空) > VELOX_<CRATE>__LOG__LEVEL(已设置) > 文件 [log].level(显式) > warn`；双落点 `logs/velox-mesh.log`（3×200 MiB 轮转、单事件 64 KiB 截断）+ stdout；**默认 warn，INFO 静默**；禁止自实现文件日志；velox-common 28 例随迁测试守护轮转/等级链语义（E-10 兜底归属）。
- **转发路径**：数据面 :8100 `/proxy/{service}[/{rest}]`（`any` 全 method 注册）；`forward()` = `discovery.pick` → 拼上游 URL → 复制非 hop-by-hop 头 → reqwest 发送；管理面 :8101 `/api/v1/mesh/routes`、`/api/v1/mesh/status`。
- **既有设施**：全仓零 trace_id/染色/探测设施（从零新增，无兼容回归面）；无 span/`#[instrument]` 使用；uuid 已在 workspace 依赖且 velox-mesh 已引用（零新依赖）。

### 2.3 本轮补核的集成夹具事实（判定可操作性的落点）

| 夹具 | 代码事实 | 支撑判定 |
| -------- | ---------- | ---------- |
| 假上游（计数器） | in-test `axum` 服务 + `Arc<AtomicUsize>` 请求计数；mesh 转发目标 URL 可任意指向 | AC-1 增量=0、TC-04 转发到达、TC-09 body 不转发 |
| mock registry | mesh `registry.endpoint` 可配置 → 指向 in-test mock（ephemeral 端口）。mesh 先 `GET /api/v1/registry/services` 再逐服务 `GET .../instances?healthy=true`，**快照仅含健康实例** | 服务列表含/不含目标名 → `no_such_service`/`ok`；实例列表空 → `no_healthy_instance`；返回 ≥2 实例 → AC-5 前提；**drop mock** → registry 不可达降级（E-3）；启动即指向关闭端口 → 空快照（E-4） |
| 快照年龄 | `Snapshot{services: BTreeMap<String,Vec<Endpoint>>, fetched_at}` + `age_secs()` 已存在 | AC-7 `snapshot_age_secs` 非空判定 |
| 轮询游标 | `Discovery::pick()` 经 `AtomicUsize::fetch_add` 推进（`velox-mesh/src/discovery.rs:171`）；快照经 `Arc<Snapshot>` 整体替换（原子视图） | AC-5 序列基线判定；**N-2 实现依赖**：peek 需直接检视 services map 以区分两态（TC-06 判定前提，AA/DA 落实） |
| 日志断言夹具（要点，实现期落定） | `velox_common::init` 进程内仅可安装一次全局 subscriber；集成测试以临时 `LogConfig`（dir=UUID 临时目录）+ 调级 env **一次性**初始化（用例集内 init 后串行复用），或以 tracing 测试捕获层替代文件断言 | AC-2/TC-02 日志文件断言；L2 判"临时日志文件"，L3 判 `logs/velox-mesh.log` |
| method 覆盖 | 入口路由 `any(proxy::proxy_root/proxy_rest)` 全 method 注册 | E-6（TC-09） |

### 2.4 判定点汇总（可操作检测点）

| 判定对象 | 检测手段 |
| ---------- | ---------- |
| 染色关键字 | `grep -F "[vx-probe]" <mesh 日志文件>`（**固定串检索**，见下方注记；行文本含，非仅结构化字段——NFR-3） |

> **固定串（`-F`）语义注记（GATE2 F-1 修订）**：染色关键字检索一律用 `grep -F "[vx-probe]"`（等价 `fgrep`）。不加 `-F` 时 `[` 开启正则字符组，模式实际匹配单字符 `v/x/-/p/r/o/b/e` 之一——任意含这些字母的普通日志行均命中：TC-02①「≥4 条」断言空真（假阳性）、TC-04「日志无染色行」在 info 级前置下恒假（假阴性），P0 用例按字面不可执行（QA 已验证）。`-F` 按固定字符串匹配，仅命中字面 `[vx-probe]` 染色行。 |
| 探测唯一性/串联 | 报告 `probe_id`（uuid）↔ 日志行 `probe_id` 字段过滤比对；两次探测 id 互异 |
| 报告结论 | JSON 断言：`result` ∈ {ok, no_such_service, no_healthy_instance}；`steps` 覆盖/终止步骤断言；`request.method/path`；`snapshot_age_secs` 非空 |
| 零上游调用 | 假上游 `Arc<AtomicUsize>` 增量=0；body 转发核对 |
| LB 游标不扰动 | 正常请求轮询实例序列基线延续比对（≥2 实例，N-1） |
| 普通转发零变化 | 上游计数增量=1 + 业务响应体 + 日志无关键字（info 级下判定更强） |
| 性能 | 集成测试内计时断言（P99 ≤ 5ms；混跑退化 ≤ 10%），基准抽样留终验轮 |

## 3. 用例表（TC-01~TC-12）

> 列说明：对应 AC/边界 = 冻结验收标准与边界场景编号；类型 = L1/L2/L3/检查项；优先级 P0=冒烟 / P1=核心 / P2=健壮性；可自动化 = 是（L2）/是（L3）/部分（检查项）。

| 编号 | 功能点 | 对应 AC/边界 | 类型 | 前置条件 | 操作步骤 | 期望结果 | 优先级 | 可自动化 |
| ------ | -------- | -------------- | ------ | ---------- | ---------- | ---------- | -------- | ---------- |
| TC-01 | 探测主链路与零上游调用 | AC-1 | L2 | mock registry 返回 demo-provider 1 个健康实例（指向假上游）；假上游带请求计数器；mesh 以 info 级运行（临时日志目录） | ① `GET /proxy/demo-provider/api/v1/greeting/velox` 携带 `X-Velox-Trace-Probe: 1`；② 断言响应体 JSON；③ 读假上游计数与收到的 body | ① 响应 200，报告 `probe_id` 非空、`result=ok`、`steps` 逐步覆盖**路由匹配/服务发现/负载均衡/目标 URL** 四步（健康实例数=1、目标 URL=选中实例 base_url+转发路径）、`request` 含 method/path；②③ 假上游**计数增量=0**、无 body 转发、无业务响应返回调用方 | P0 | 是（L2） |
| TC-02 | 染色日志还原链路 | AC-2、NFR-3 | L2 | 同 TC-01；mesh info 级且日志落盘临时目录 | ① 执行 TC-01 同款探测两次；② `grep -F "[vx-probe]"` 临时日志文件（固定串，见 §2.4 注记）；③ 按 `probe_id` 过滤各次全部行；④ 时间序核对步骤 | ① 每次探测产生 **≥4 条**含 `[vx-probe]` 的日志行（关键字在行文本）；② 同次探测全部行 `probe_id` 一致且等于该次报告 `probe_id`；③ 两次 `probe_id` 互不相同（唯一性）；④ 过滤后行序可还原 FR-2 四步，与报告 `steps` 一致 | P0 | 是（L2） |
| TC-03 | 可见性双通道 | AC-3、FR-5 | L2+检查项 | mesh **默认 warn 级**（无调级 env）运行 | ① 默认级别下发起探测；② 核对响应报告完整性；③ `grep -F "[vx-probe]"` 日志核对染色行可见性（固定串，见 §2.4 注记）；④ 文档检查：velox-mesh README 与 velox-mono/docs/subsystems.md 含触发头、关键字、`RUST_LOG=info`/`VELOX_MESH__LOG__LEVEL=info` 调级说明 | ①② 报告完整（`result`/`steps`/`probe_id` 全在），调用方**不依赖日志**即可读链路结论；③ warn 级日志无 `[vx-probe]` 行（INFO 静默、级别语义不被破坏）；④ 两处文档均含操作说明；N-3：含内网调试定位与敏感信息（URL query 原样呈现）提示更佳，不作硬判定 | P1 | 报告部分=是（L2）；④手工检查项 |
| TC-04 | 非探测请求零变化 | AC-4、E-5、NFR-2 | L2 | 同 TC-01 环境（**info 级**，使"无染色行"判定不被级别掩盖）；假上游计数基线 | ① 不带头请求；② 头值 `X-Velox-Trace-Probe: 0`；③ 头值任意非触发值（如 `on`）；④ 三态各核对响应/上游计数/日志（`grep -F "[vx-probe]"` 无命中，固定串见 §2.4 注记） | ①②③ 均按普通转发：上游收到真实转发请求（计数增量=1）、响应为业务响应（非 JSON 报告）、mesh 日志**无** `[vx-probe]` 行、既有 hop-by-hop 头口径不变 | P0 | 是（L2） |
| TC-05 | LB 游标不受扰动（**N-1 对齐**） | AC-5、FR-6 | L2 | mock registry 返回目标服务 **≥2 个健康实例**（=2：实例 A/B，N-1 前提）；假上游 A/B 端口独立计数 | ① 交替发起普通请求 ≥4 次记录轮询实例序列基线（如 A,B,A,B）；② **穿插执行 10 次探测**（与 AC-5 When 一致）；③ 再发普通请求记录序列；④ 核对 10 份报告选中实例分布 | ①③ 序列与基线延续一致（游标未被探测推进）；② 各报告 `result=ok` 且选中实例 ∈ {A,B}（peek 只读预览）；④ 假上游计数仅反映普通请求（探测零到达） | P1 | 是（L2） |
| TC-06 | 异常链路两态探测 | AC-6、E-1/E-2 | L2 | mock registry 场景 a：服务列表不含目标名；场景 b：含目标名但 `instances?healthy=true` 返回空列表 | ① 场景 a 探测不存在服务；② 场景 b 探测无健康实例服务；③ 各核对响应/日志 | ①② 均 **HTTP 200**（探测动作成功语义，Q4）：`result` 分别为 `no_such_service` / `no_healthy_instance`；`steps` **终止于服务发现步**（无 LB/URL 步）；日志染色行含同 `probe_id` 可查；全程零上游调用。**判定前提（N-2）**：两态区分依赖 peek 检视快照 services map | P0 | 是（L2） |
| TC-07 | 降级与空快照探测 | AC-7、E-3/E-4 | L2 | 场景 a：mock registry 正常供快照后 **drop**（registry 不可达，mesh 只读降级）；场景 b：mesh 启动即指向已关闭端口（快照从未成功拉取） | ① 场景 a 发起探测；② 核对报告快照年龄；③ 场景 b 发起探测；④ 核对行为与稳定性 | ①② 探测正常返回报告（消费最后快照、选中实例可解析），`snapshot_age_secs` 非空且随时间增长（证明为旧快照）；③④ 空快照按 E-1 语义如实报告、不 panic（NFR-4：探测路径禁 unwrap/expect） | P1 | 是（L2） |
| TC-08 | 性能与并发回归 | AC-8、E-7、NFR-1 | L2 | 同 TC-01；本机测量口径 | ① `cargo test --workspace`；② 集成测试内计时：单次探测样本 ≥100 取 P99；③ ≥50 并发探测 + 正常流量混跑，正常请求转发 P99 对比无探测基线 | ① 全绿；② **单次探测 P99 ≤ 5 ms**；③ **退化 ≤ 10%**；计时断言自动化，基准脚本抽样留终验轮复核 | P1 | 是（L2 计时断言；抽样=终验轮） |
| TC-09 | method 与头部边界 | E-6/E-8、NFR-4、AC-1 引申 | L2 | 同 TC-01（假上游计数） | ① POST/PUT/DELETE 探测各一次；② 携带 hop-by-hop 头（connection/te 等）、超长 URL、特殊字符 query 探测；③ 携带 `authorization`/`proxy-authorization`/`cookie` 探测 | ① 全部 200+`result=ok`，`request` 记录 method/原始 path，body 不转发（计数=0）；② 与普通转发同口径解析（仅构造与记录，不发送），报告不因特殊输入异常；③ 敏感头**只记名不记值**——报告与日志中均无头值出现 | P1 | 是（L2） |
| TC-10 | 快照替换一致性 | E-9、FR-6 | L2 | mock registry 可动态变更实例集；mesh 短 `poll_secs` 后台刷新 | ① 探测与 mock registry 实例增删交替进行（churn 数轮）；② 逐份报告核对内部一致性 | 每份报告 `steps` 内部自洽：选中实例属于该次快照视图中的健康实例、目标 URL 由该选中实例构造；无跨快照混拼（`Arc<Snapshot>` 原子视图语义） | P2 | 是（L2 一致性断言） |
| TC-11 | 日志基建与轮转兜底 | NFR-3、E-10、AC-2 引申 | L2+检查项 | 同 TC-02；默认日志配置（无新增日志路径） | ① 核对探测日志落点；② 大量探测（≈2000 次）后核对日志文件族；③ 代码核对：探测路径无 unwrap/expect（请求路径）、无自实现文件日志、无新增依赖（uuid 已有） | ① 仅 `logs/velox-mesh.log` + stdout 双落点，无新增日志文件；② 3 文件轮转族与 `[truncated]` 语义不变（E-10 磁盘上界兜底归属 velox-common 既有 28 例测试，本条不复测 200 MiB 物理量）；③ 三项核对全部成立 | P2 | 部分（①② L2 断言；③ 检查项） |
| TC-12 | demo 活体 e2e | AC-1/AC-2 活体、NFR-2、FR-5 | L3 | velox-demo 五服务起齐（8100/8101/8200/8300/9000/9100 空闲；真实 registry/config/provider/consumer） | ① 经 mesh :8100 对 demo-provider 发起探测（curl 携带触发头）；② 核对报告；③ `RUST_LOG=info` 重启轮：`grep -F "[vx-probe]" logs/velox-mesh.log`（固定串，见 §2.4 注记） 按 `probe_id` 还原；④ provider 侧零新增业务请求（日志水位/status 核对）；⑤ 复跑 acceptance.sh 常规链路 | ①② 报告完整、选中实例=真实 provider 实例；③ 染色日志可还原；④ provider 零业务请求；⑤ 既有 e2e 不回退。acceptance.sh 是否并入探测场景由 DA 实现落定，TC-12 先以独立活体步骤留痕 | P1 | 是（L3 脚本化活体） |

## 4. AC 覆盖矩阵（AC × TC）

| AC | 冻结判定要点（01 口径） | 覆盖 TC | 覆盖方式 | P0/P1 缺口 |
| ---- | ------------------------ | ---------- | ---------- | ------------ |
| AC-1 | 报告 200+`probe_id` 非空+`result=ok`+四步+目标 URL 指向选中实例；假上游增量=0 | **TC-01**、TC-12 | TC-01 直接判定（L2 全字段断言）；TC-12 真实拓扑活体 | 无 |
| AC-2 | 日志 ≥4 条含 `[vx-probe]`，`probe_id` 与报告一致，时间序还原四步 | **TC-02**、TC-12 | TC-02 直接判定（临时日志文件）；TC-12 活体（`logs/velox-mesh.log`） | 无 |
| AC-3 | 默认 warn 下响应报告完整；文档含调级操作说明 | **TC-03** | ①②③ L2 判定 + ④ 文档检查项 | 无 |
| AC-4 | 不带头/值 `0`/任意非触发值 → 普通转发、业务响应、日志无关键字 | **TC-04** | 三态对照直接判定（info 级增强） | 无 |
| AC-5 | 轮询实例序列基线对比：穿插 10 次探测后序列一致（**≥2 实例前提，N-1**） | **TC-05** | 基线延续直接判定（实例数=2 写入前置） | 无 |
| AC-6 | 不存在服务/无健康实例：均 200+`result` 区分+终止于服务发现步+日志染色 | **TC-06** | 两态直接判定（N-2 peek 前提已标注） | 无 |
| AC-7 | registry 停机降级：探测正常返回+`snapshot_age_secs` 非空 | **TC-07** | 降级/空快照两场景直接判定 | 无 |
| AC-8 | workspace 全绿 + P99 ≤ 5ms + 混跑退化 ≤ 10% | **TC-08** | 四门槛+计时断言直接判定；抽样复核留终验轮 | 无 |

**覆盖完整性自检**：AC-1~AC-8 每条至少 1 条 P0/P1 用例直接判定，无缺口；TC-01~TC-12 每条回指 ≥1 条 AC 或其引申（TC-09/TC-10/TC-11 为 E-x/NFR 支撑用例，映射见 §3/§5）；无孤儿 TC。

## 5. 边界场景覆盖对照（E-1~E-10 × TC）

| 边界 | 场景（01 §5） | 覆盖 TC | 判定要点 |
| ------ | ---------------- | ---------- | ---------- |
| E-1 | 服务名不存在 | TC-06① | 200+`no_such_service`+终止于发现步+染色 |
| E-2 | 服务存在但无健康实例 | TC-06② | 200+`no_healthy_instance`+终止于发现步+染色 |
| E-3 | registry 不可达（只读降级） | TC-07①② | 最后快照探测+`snapshot_age_secs` 非空 |
| E-4 | 快照从未成功拉取 | TC-07③④ | E-1 语义如实反映，不 panic |
| E-5 | 探测头非法/为 0/缺失 | TC-04①②③ | 普通转发三态对照，零探测行为 |
| E-6 | 任意 HTTP method | TC-09① | 全 method 支持；method/path 入报告；body 不转发 |
| E-7 | 高并发探测+正常流量混跑 | TC-08③ | 只读无互斥，正常转发 P99 退化 ≤ 10% |
| E-8 | hop-by-hop 头/超长 URL/特殊字符 query；敏感头 | TC-09②③ | 同口径解析（仅构造记录不发送）；敏感头只记名不记值 |
| E-9 | 探测期间快照被替换 | TC-10 | 报告内部一致（单次快照原子视图，无混拼） |
| E-10 | 日志磁盘达轮转上界 | TC-11② | velox-common 既有轮转语义兜底，探测不受影响（归属既有 28 例测试守护） |

### 5.1 需求侧联动说明（非问题项）

- **N-2 依赖**：TC-06 两态区分依赖 discovery 只读 peek 检视快照 services map（现有 `pick()` 合并返回 `None`）——已作为实现依赖标注于 TC-06/§2.3，由 AA（02）/DA 落实，不构成用例不可执行。
- **schema 依赖**：FR-3 字段 schema 由 02-architecture 定稿；本稿全部 JSON 断言锚定 01 冻结最低字段集（`probe_id`/`result`/`steps`/`request`），02 定稿后在 F-TA-E 执行前按实际 schema 微调字段路径即可，不改变判定逻辑。

### 5.2 v0→v1 追溯与作废留痕

| v0 草案 | v1 定稿 | 处置说明 |
| ---------- | ---------- | ---------- |
| TC-01 探测不触发真实调用 | TC-01 | 保留，判定升级为 AC-1 全字段断言（OP-2/OP-6 裁决落位：头触发+JSON 报告） |
| TC-02 链路逐段日志 | TC-02 | 保留，判定升级为 AC-2 量化口径（≥4 条/`[vx-probe]`/`probe_id` 一致） |
| TC-03 关键字染色串联 | 并入 TC-02 | OP-1 裁决后唯一性/串联判定与 AC-2 合并为一组断言 |
| TC-04 普通请求行为不变 | TC-04 | 保留，升级为 AC-4 三态对照 + info 级增强判定 |
| TC-05 无健康实例探测 | TC-06 | 保留，升级为 AC-6 两态（新增 `no_such_service` 态） |
| TC-06 上游不可达探测（条件用例） | **作废（留痕）** | OP-7 裁决：不做连通性检查、探测严格不触达上游——"上游不可达"不构成 v1 探测输入；异常覆盖由 TC-06（AC-6）与 TC-07（AC-7 降级）承接 |
| TC-07 发现数据来源体现 | 并入 TC-01/TC-07 | OP-3 裁决后范围固化为数据面四步；来源/年龄事实由 `steps` 服务发现步与 `snapshot_age_secs` 承载 |
| TC-08 探测日志落盘与可见性 | TC-11 + TC-03 | 拆分：落盘/轮转/基建核对归 TC-11；可见性双通道归 TC-03（AC-3） |
| TC-09 日志规范符合性 | TC-11③ + TC-02 | 级别/结构化字段判定并入 AC-2/NFR-3 用例与代码核对项 |
| TC-10 探测零副作用 | TC-05 | **N-1 对齐**：补 ≥2 健康实例前提（实例数=2 写入前置），判定方式与 AC-5 一致 |
| TC-11 demo 活体链路 | TC-12 | 保留，升级为 AC-1/AC-2 活体 + acceptance 回归 |

## 6. 需求问题清单（RQ-x）

**无。**

对齐核验说明：逐条核对 AC-1~AC-8——均为 Given/When/Then 形态且验证手段可操作（假上游计数器、日志 grep+`probe_id` 过滤、JSON 字段断言、轮询序列基线、`snapshot_age_secs`、计时断言均有落点，见 §2.4 判定点汇总）；GATE1 N-1（AC-5 实例数前提）按评审建议以"TC-05 前置对齐"方式消化，属已登记的观察项闭环，不构成需求缺陷；FR-3 schema 交由 02 定稿是需求显式声明（01 §FR-3 在案），用例锚定冻结最低字段集即可判定，不构成不可测。未发现 AC 不可判定、自相矛盾或缺覆盖项，RQ 数量 = 0。
