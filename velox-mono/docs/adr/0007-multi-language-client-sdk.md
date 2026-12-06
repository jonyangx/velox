# ADR 0007：多语言客户端 SDK（velox-client）

- 状态：已接受
- 日期：2026-12-05
- 决策人：003-velox-client feature（BRD-005；需求 `velox-mono/docs/specs/003-velox-client/01-requirements.md`，GATE1 PASS；架构 `02-architecture.md`，GATE2 PASS）
- 关联：ADR 0001（monorepo 布局）、ADR 0006（mesh 协议插件化）、`velox-mono/docs/subsystems.md`（velox-client 条目）、`velox-mono/memory/constitution.md` v1.1.0、`velox-mono/docs/specs/003-velox-client/semantic-spec.md`（跨语言语义规格冻结 v1.0）

## 背景

velox 现有两个示例服务（demo-provider / demo-consumer）各自手写一份注册/心跳/注销逻辑（`lifecycle.rs` 各 179 行，结构相同），接入正确性依赖各团队自律。三件套（registry v0.2 watch、config 读面 + 429 限流、mesh 数据面 `/proxy`）的 `/api/v1/` HTTP+JSON 契约已稳定可封装，错误契约 `{"code","message"}` 可编程。BRD-005 要求新建 velox-client 子系统，支持 Java / TypeScript / Python / Go / Rust 五语接入，且服务端零改造。

风险档 Standard（GATE1 终审维持）：触及 workspace 共享构建配置、demo 迁移、四语工具链新依赖面、治理文件级联；Strict 信号（数据迁移/安全/公共契约变更/跨系统/新一致性域）逐项排除。

## 决策（D1–D8，全文收录）

| # | 决策 | 内容 | 依据 |
|---|------|------|------|
| D1 | 子系统形态 | **库制品集合，非常驻服务**：无进程、无端口、无新部署单元，拓扑零变化；SDK 是进程内库，只封装既有 `/api/v1/` HTTP+JSON 业务接入面 | C1；FR-1；AC-1③ |
| D2 | 仓库布局 | Rust = workspace 顶层 crate `velox-client/`（纯 lib，无 main.rs，照 velox-common 先例）；四语 = 仓库根 `clients/{go,java,typescript,python}/`；宪章 Directory Structure 与 Clarifications #5 同步修订（v1.0.0→v1.1.0） | Q1 裁决；GATE1 §6.2 |
| D3 | 封装面 | 只封装既有业务接入面（registry 写面+发现+watch、config 读面、mesh 数据面 `/proxy`）；服务端三件套零改造；mesh 管理面 `:8101` 不封装 | C3；范围外 1/2；契约事实表 |
| D4 | 一致性机制 | 语言无关语义规格 `velox-mono/docs/specs/003-velox-client/semantic-spec.md`（GATE2 冻结 v1.0）+ 跨语言一致断言场景 S1–S11；差异仅限各语言惯用 API 形态，行为一致是硬约束 | C4；Q12；TC-23/24 |
| D5 | 交付批次 | M1 治理 → M2 Rust 参考实现 → M3 demo 迁移 → M4 Go → M5 Java → M6 TypeScript → M7 Python；M4–M7 可并行，每语言独立过 GATE3；判定口径不随批次变化 | Q2 裁决；N7（go 缺失） |
| D6 | 依赖选型 | Rust 复用 workspace reqwest 0.12 / tokio / serde（**零新增**）；Go 标准库 net/http + encoding/json（0 依赖）；Java JDK HttpClient + Jackson-databind 2.x（1 依赖）；TS 全局 fetch + JSON（0 运行时依赖）；Python httpx（1 依赖） | C5/NFR-1；零/轻量依赖底线 |
| D7 | 交付门槛扩展 | 章程 Clarifications #1 增补各语言门槛命令；`scripts/test.sh` 增 clients 守卫段（修改既有文件，不新增仓库根脚本）；工具链缺失=显式跳过+留痕（不静默、不失败），GATE3 前补验或列遗留 | GATE1 §6.2①②④；AC-16 |
| D8 | 版本与兼容 | 各语言独立 semver + 「SDK 版本 × velox 核心版本」兼容矩阵（准绳 = `/api/v1/` 契约与稳定错误码）；v0.x 源码交付，无发布链 | Q8/Q9 裁决 |

## 关键机制与语义（冻结口径摘要）

- **设置与地址**：三地址（registry/config/mesh）解析优先级 = 构造参数 > 环境变量 `VELOX_CLIENT__*` > 默认值；心跳默认 ttl/3（30s→10s）；构造期全量校验，非法即 InvalidParameter。
- **错误与重试**：六类错误（Api/UnknownResponse/Transport/InvalidParameter/NoSnapshot/Closed）；可重试 = Transport + 5xx + 429；退避 `delay_n = min(max, base×2^(n-1))` + full jitter `[delay/2, delay]`，base 500ms / max 8s，读 5 次、写与 mesh 1 次（可配）。
- **生命周期**：register → 内置心跳任务（失败快速重试间隔 ≤ 正常间隔，404 即停任务）；deregister 幂等（本地已注销/服务端 404 → AlreadyDeregistered）；重复 register = 新 UUID 实例；显式 deregister 主 API + 各语言惯用尽力而为自动钩子兜底；close 统一优雅退出（幂等，有界 join）。
- **watch 四分支**：首轮缺省 index 立即快照；挂起空转不回调；index 变化才回调；响应 index 纠正本地游标；timeout>300 钳制 300；断线按退避重建、从最后 index 恢复。
- **降级**：启用缓存时只读用最后快照（staleness 30s 触发 live 刷新），失败且有缓存 → 带降级标识 + E4，无缓存 → NoSnapshot；写快速失败 + 后台退避续约 + E6；不引入新一致性域（mesh 既有口径的客户端复刻）。
- **可观测性与安全**：E1–E8 关键事件钩子（默认 no-op）；日志红线——鉴权头/凭据值一律不记录，header 名可记、值脱敏。
- **demo 迁移**：velox-demo provider/consumer 删除手写 `lifecycle.rs`，改调 Rust client；外部行为不变，`velox-demo/scripts/acceptance.sh` 零回归为硬判据；mesh/registry/config 内部调用不迁移。

以上语义的完整冻结口径以 `velox-mono/docs/specs/003-velox-client/semantic-spec.md`（v1.0，GATE2 冻结）为准；本 ADR 与 `docs/subsystems.md`、宪章 Directory Structure 三者做/不做口径一致。

## 理由

1. Library-First（宪章 I 项目化 Common-First）：接入逻辑沉淀为共享库，消除 demo 两份重复实现，接入正确性由验收保障。
2. 服务端零改造：SDK 仅封装既有稳定 `/api/v1/` 契约，不引入服务端变更面，风险可控、交付独立。
3. 单一语义规格 + 一致断言：五语行为一致性由文档冻结与跨语言场景 S1–S11 机械保障，形态差异不影响行为契约。
4. Rust 参考实现先行：尽早暴露语义规格缺陷，四语平移成本最低；分批独立 GATE3，单语言工具链缺失不阻塞其他批次。
5. 轻依赖：复用 workspace reqwest 与语言标准库，运行时依赖最少（Java 1 / Python 1 / 其余 0）。

## 后果

- **正面**：五语统一接入行为与错误语义；demo 重复逻辑消解；交付门槛覆盖非 Rust 语言；拓扑零变化、无新运行时故障域。
- **负面/取舍**：五语 SDK 需长期维护语义一致性（由 semantic-spec.md + S1–S11 约束）；四语工具链进入仓库构建面（由 `scripts/test.sh` 守卫段与兼容矩阵管理）；同步主 API 形态（Python/Java）与异步形态（TS/Rust）差异由规格声明为行为等价。
- **中立**：v0.x 源码交付，无发布链；Go 批次本机因 goenv shim 损坏按守卫跳过 + 留痕，补验命令见 02 §6.6；config 服务端 watch 列后置演进。

## 备选方案（已否决）

| 备选 | 否决理由 |
|------|---------|
| ① sidecar agent 常驻进程 | 违 C1 / 拓扑零变化；引入新进程与端口，运维面扩大 |
| ② gRPC 统一客户端协议 | 违宪章 II（全 HTTP+JSON）与 C5（轻依赖）；引入 protobuf 工具链和新传输面 |
| ③ C-ABI 共享核 + FFI 绑定五语 | 原生扩展违 C5；五语 FFI 维护成本高、跨平台构建复杂 |
| ④ 五语各立独立仓库 | 违 Q8 源码交付与 monorepo 纪律；语义规格与兼容矩阵无法单一来源管控 |
| ⑤ 五语齐发不分批 | 违 Q2：参考实现先行可尽早暴露语义规格缺陷，齐发放大返工面 |

## 参考

- 需求：`velox-mono/docs/specs/003-velox-client/01-requirements.md`（冻结，FR-1~12 / NFR-1~7 / AC-1~16）
- 架构：`velox-mono/docs/specs/003-velox-client/02-architecture.md`（721 行，GATE2 PASS；D1–D8 见 §3.3，M1 前置门见 §3.4）
- GATE2 裁决：`velox-mono/docs/specs/003-velox-client/02-architecture-review.md`（PASS，N1 Python 守卫校准见 §8.2）
- 语义规格：`velox-mono/docs/specs/003-velox-client/semantic-spec.md`（v1.0 冻结）
- 契约事实与目录布局：02 §2.2 / §4.1；宪章 v1.1.0 Directory Structure / Clarifications #1、#5
