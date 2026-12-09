# AGENTS.md —— velox 全局 + velox-mono（文档中枢）

> 仓库根 `../AGENTS.md` 仅指向本文件：这里是项目全局上下文（总表、命令、规范、纪律、记忆）的**唯一权威来源**，同时承载 velox-mono 目录自身的工作纪律。进入其他子系统前，另读该子目录自己的 `AGENTS.md`。

## 项目是什么

velox：以 Rust 构建的轻量微服务体系，目标环境为**单机/少量宿主机 + Docker 容器（无 K8s）**。三个核心子系统 + 示例环境 + 共享日志库：

| 目录 | crate | 角色 | 端口 |
|------|-------|------|------|
| `../velox-mesh/` | velox-mesh | 服务网关（per-host daemon，数据面） | 8100 数据面 / 8101 管理 |
| `../velox-config/` | velox-config | 配置中心（唯一权威存储） | 8200 |
| `../velox-registry/` | velox-registry | 服务注册中心（唯一事实来源） | 8300 |
| `../velox-demo/` | demo-provider / demo-consumer | 示例与验收环境（非子系统） | 9000 / 9100 |
| `../velox-common/` | velox-common | 通用基础库（log 组件：rotate + 等级链，非运行时子系统） | — |
| `../velox-client/` | velox-client | 多语言客户端 SDK 集合（Rust 参考实现 + `clients/{go,java,typescript,python}/`，进程内库，非运行时子系统） | — |
| `velox-mono/`（本目录） | —（非 crate） | 文档中枢：架构、规范、ADR、specs | — |

核心架构决策（详见 `docs/architecture.md`）：mesh 是**宿主机 daemon**（禁止打进业务容器镜像）；控制面（registry/config）与数据面（mesh）分离，控制面短暂不可用时 mesh 用最后快照只读降级；v0.x 全部 HTTP + JSON。

## 常用命令（一律在仓库根执行）

```bash
cargo build --workspace
cargo test --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
bash scripts/test.sh --clients               # 非 Rust SDK 门槛（逐语言守卫，工具链缺失显式跳过）
bash velox-demo/scripts/acceptance.sh        # 端到端验收（占用 8100-8300/9000-9100 端口）
```

提交前四条 cargo 命令必须全绿（CI 门槛）。端到端联调见 `scripts/run.sh`（start/stop core 三件套）。

## 硬性规范（违反 = 返工，详见 docs/development.md）

1. **依赖只允许声明在根 `Cargo.toml` 的 `[workspace.dependencies]`**，成员 crate 用 `{ workspace = true }` 引用；新增/升级依赖属于架构决策，需说明理由。
2. **工具链**由 `rust-toolchain.toml` 锁定（workspace MSRV 1.80）；不用其他版本。
3. **crate 内部布局**：`main.rs` 只做装配（禁业务逻辑）；`api.rs` 只做协议转换（handler 禁直连存储）；领域逻辑独立模块；错误用 thiserror 枚举 + IntoResponse。
4. **请求路径禁止 `unwrap()`/`expect()`**（启动期配置解析允许带信息的 expect）；async 上下文禁阻塞调用（用 `spawn_blocking`）；后台任务必须有优雅退出通道。
5. **API**：前缀 `/api/v1/`，健康检查统一 `GET /healthz`，错误响应 `{"code": "<稳定标识>", "message": "..."}`，JSON 字段 snake_case。
6. **配置**：TOML，环境变量覆盖前缀 `VELOX_<CRATE>__` 双下划线分层；新配置项必须给默认值；生产配置/密码不入库。
7. **日志**：统一 tracing，默认 `warn`（INFO 默认静默，排障 `RUST_LOG=info`）；文件侧由 velox-common 的 log 组件统一接管（3 份 × 200 MiB 硬上界），**不得自行实现文件日志**。
8. **文档与注释以中文为主**；代码标识符英文。

## Git 纪律

- Conventional Commits：`<type>(<scope>): <subject>`，scope 取子系统名（mesh/config/registry/mono/log/demo）；
- 分支：`main` 保护；功能 `feat/<topic>`、修复 `fix/<topic>`、文档 `docs/<topic>`；
- 一次 PR 只做一件事；架构级改动先补 ADR（`docs/adr/`）再动代码；
- **不提交**：运行数据（`logs/`、`data/`）、`docs/specs/_pipeline-state.md`（流水线自动维护）、`docs/brd/`（未跟踪内容，不触碰）。

## 项目记忆（截至 2026-12-09，动态信息，过时请更新）

- **演进阶段**：v0.1 骨架 + v0.2 核心能力 + 微服务闭环演进（005–010，ADR 0008–0013，全程零新增外部 workspace 依赖）已落地：mesh 流量韧性保护（限流/熔断/异常摘除/安全重试/LC/Smooth WRR/Watch 发现）+ 全链路 Prometheus `/metrics` 与 W3C `traceparent` + config 长轮询 Watch/版本历史/一键回滚 + mesh 动态治理策略热同步 + 三件套统一 API Token 鉴权中间件 + registry `DRAINING` 无损上下线 + mesh 同区优先/元数据灰度路由 + 统一运维 CLI `scripts/veloxctl.sh`。
- **已完成 feature**（工件在 `docs/specs/<slug>/`）：
  - F1 addlog（DONE）：velox-log 共享库 + 五个运行时二进制接入；
  - F2 registry-persistence-watch（CONDITIONAL-DONE，终态维持）：唯一结转遗留 = AC-13 register/deregister 写穿裁决交上游（有效测量比值 9.444/11.808>2，属写穿语义与端点阈值的需求侧张力，处置后 GATE3 复核）；
  - F3 instance-concurrency-limit（DONE）：C1/C2 闭合；
  - F4 log-to-common（DONE）：velox-log 重构为 velox-common（log 降格为组件，28 例随迁测试全绿、行为零回退），主实现 `ce84974`；
  - trace-stainings（DONE，2026-12-03，新流水线册 F1）：mesh 调用链路探测（`X-Velox-Trace-Probe: 1` 触发、probe.rs 四步模拟零上游请求、discovery 只读 peek、`[vx-probe]` 染色日志 + JSON 报告），首个 mesh 集成套件 11 例随迁 + acceptance.sh 4.7 探测 e2e 段，全量 167 测试绿；GATE3 一次通过，工件 HEAD `82b850b`。
  - F2 002-pluggable-protocols（DONE，2026-12-05，新流水线册 F2 ← BRD-004）：数据面多协议支持与协议插件化（h1 内置零回归 / h2 hyper-util trailers 保真 / h3 quinn 同端口+回退链 / A2A 1.0·MCP 2026-07-28 透明代理零 SDK；编译期注册+运行时状态机插件化，`[plugins]`/`[plugins.versions]` 声明-校验，管理面插件 API `:8101`）；GATE2 返工 1 轮（AC-11 版本半边）后 PASS，GATE3 PASS 无保留（T2 251/251、T3 e2e 41 ok/0 FAIL、4.10 全段 5/5）；ADR-0006 先行入库；工件 HEAD `774076e`。
  - F3 003-velox-client（DONE，2026-12-07，新流水线册 F3 ← BRD-005）：多语言客户端 SDK 子系统（`velox-client/` Rust 参考实现 + `clients/{go,java,typescript,python}/` 四语 SDK，行为一致平移 semantic-spec 冻结口径：registry 生命周期/发现快照降级/watch 四分支、config 轮询与限流 429、mesh 代理封装、统一错误契约 `{"code","message"}`）；demo provider/consumer 迁移复用客户端（净 -196 行，消解 lifecycle 重复）；`scripts/test.sh --clients` 门槛段（Python venv 守卫、go 缺失守卫跳过留痕+补验口径）；治理先行入库（subsystems 条目 + ADR-0007 + 宪章 v1.1.0 + AGENTS 双同步）；五语单测 492 例 + CONS 场景 + 四语 e2e；TA-E 常规轮不通过（6 项测试编排层缺陷 BUG-1~6）→ DA 修复 1 轮（修复预算 1/2）全闭合，复验/终验通过、GATE3 有条件通过（QA 独立复跑 Rust 280 绿 + acceptance.sh 41 ok；放行条件 QA-1~4 均不阻塞）；工件 HEAD `8f41f3c`（已合并 develop 并推送）。
  - 005–010 微服务闭环演进（DONE，2026-12-08~09，ADR 0008–0013，零新增外部依赖）：005 mesh 流量韧性与 Watch 发现、006 全链路 Prometheus `/metrics` 与 W3C `traceparent`（沉淀至 `velox-common/{metrics,trace}`）、007 config 长轮询 Watch/持久化版本历史/一键回滚、008 mesh 动态治理策略热同步、009 三件套统一 API Token 鉴权中间件（`velox-common/auth` 常量时间比对 + 多 Token 平滑轮换 + 脱敏红线）、010 registry 实例 `DRAINING` 无损摘流 + mesh 同区优先/元数据灰度路由 + 统一运维 CLI `scripts/veloxctl.sh`；全仓四门槛 + 隔离 E2E + `acceptance.sh` 全绿。
- **遗留修复流 demo-hygiene**（PASS 留痕）：QA-1/QA-2/BUG-A1 全闭合——demo-consumer `defaults_match_contract` flaky 已由 `434f0c1` env 清理夹具根治、验收脚本跨轮 registry 残留已由 `46e1a84` 修复。
- **在途**：无。
- **已知既有问题**：唯一结转未处置项 = F2 的 AC-13 register/deregister 写穿裁决（见上，交上游，处置后 GATE3 复核）；003 放行条件 QA-1~4 按责任工序跟踪闭合（QA-1 goenv shim 环境修复 `brew reinstall goenv && goenv rehash`、QA-2 S3 短 TTL 强断言口径、QA-3 NFR-3 严格线程计数、QA-4 002 mesh probe flaky 观察项），均不阻塞放行；另有 `velox-client` settings_and_retry 套件全仓并行首跑 1 例偶发失败（负载敏感，隔离+全仓复跑 4 连绿，观察项，复发则立 BUG）；其余已处置（`velox-config/src/limit.rs` 历史 rustfmt 工作树改动已随 e1a8738 远程合并消解；demo flaky 与验收脚本跨轮残留见 demo-hygiene 修复流，均已闭合）。
- **职责边界变更流程**：先改 `docs/subsystems.md` 并提交 ADR，再动代码。禁止静默偏离规范。

## 更多文档

- `../README.md` 与本目录 `README.md` —— 项目入口与文档导航
- `docs/architecture.md` —— 总体架构（拓扑、数据流、端口规划、技术选型）
- `docs/subsystems.md` —— 各子系统职责边界（做/不做）
- `docs/development.md` —— 开发规范全文（编码前必读）
- `docs/adr/` —— 架构决策记录
- `scripts/README.md`（仓库根）—— 构建/运行/打包脚本说明

---

## velox-mono 目录自身

### 定位

velox 的知识中枢与工程入口，**非 crate、无运行时代码**。是以下内容的唯一权威来源：

- `docs/architecture.md` —— 总体架构（拓扑、数据流、端口规划、技术选型）
- `docs/subsystems.md` —— 各子系统职责边界（做/不做表格）；**边界变更必须先改此文档并提交 ADR，再动代码**
- `docs/development.md` —— 开发规范（编码、API、Git、测试、配置），编码前必读
- `docs/adr/` —— 架构决策记录（已接受：0001 monorepo 布局、0002 日志轮转）
- `docs/specs/<slug>/` —— feature 五件套工件：01-requirements（冻结）→ 02-architecture → 03-test-cases → 04-test-report → 05-acceptance
- `docs/brd/` —— 业务需求原始输入（未跟踪目录，**不入库、不触碰**）

### 目录工作纪律（关键）

1. `docs/specs/_pipeline-state.md` 由 dev-pipeline **自动维护**，**禁止手改、禁止提交**；
2. `docs/brd/` 未跟踪内容不入库；
3. 修改本目录文档时保持与代码事实同步 —— 文档宣称的行为（API、配置、日志语义）必须与实现一致，或注明所属版本；
4. 新增 ADR 编号顺延（下一个为 0005），格式参照 `docs/adr/0002-log-rotation.md`（背景/决策/理由/后果/备选已否决）；
5. 本目录不新增任何可编译代码或运行时配置；
6. 本目录为**项目入口**（2026-12-03 起）：`memory/constitution.md`（项目宪章）与 `.eases/`（变更证据）落位于此，构建/cargo 命令仍在仓库根执行。

### 目录记忆（截至 2026-12-07，动态信息，过时请更新）

- 项目宪章已初始化：`memory/constitution.md` **v1.1.0**（2026-12-03 Ratified，2026-12-06 修订：Directory Structure 增 `velox-client/`、`clients/`、Clarifications #1 增补非 Rust SDK 门槛矩阵，随 ADR-0007 入库），ease-spec/dev-pipeline 治理基线；四项项目化裁决（交付门槛四命令全绿、用例先行非严格 TDD、不设覆盖率门槛、QA 关口替代双人审批）见章程 Clarifications；
- feature 工件现状（2026-11-27 QA 批量复审后终态）：
  - `specs/addlog/` 五件套齐全，05-acceptance **PASS**（F1=DONE）；
  - `specs/registry-persistence-watch/` 五件套齐全，05-acceptance **CONDITIONAL**（F2 终态维持：条件①②④⑤已闭合结清，唯一结转=AC-13 register/deregister 写穿裁决交上游，处置后 GATE3 复核）；
  - `specs/instance-concurrency-limit/` 五件套齐全，05-acceptance **DONE**（F3 终态：C1/C2 闭合）；
  - `specs/log-to-common/` 七件套齐全（五件套 + 01/02 评审记录），05-acceptance **PASS**（F4=DONE，终验覆盖 `ce84974`）；
  - `specs/001-trace-stainings/` 七件套齐全（五件套 + 01/02 评审记录），05-acceptance **PASS**（trace-stainings 终态，GATE3 一次通过，区间 `c7a953c..82b850b`；BRD 原件 `docs/brd/003-trace-stainings.md`，编号映射按章程登记）；
  - `specs/002-pluggable-protocols/` 七件套齐全（五件套 + 01/02 评审记录），05-acceptance **PASS**（002 终态，GATE3 PASS，区间 `f0295a5..774076e`；BRD 原件 `docs/brd/004-pluggable-protocols.md`）；
  - `specs/003-velox-client/` 七件套齐全（五件套 + 01/02 评审记录 + semantic-spec v1.0），05-acceptance **CONDITIONAL**（003 终态，GATE3 有条件通过，QA-1~4 不阻塞；区间 `ab95c5e..8f41f3c`；BRD 原件 `docs/brd/005-velox-client.md`）；
  - `specs/demo-hygiene/` 新增 04+05 两件（遗留修复流留痕，无 01-03 工件），05-acceptance **PASS**（QA-1/QA-2/BUG-A1 全闭合：demo flaky 由 `434f0c1` 根治、验收脚本跨轮 registry 残留由 `46e1a84` 修复）；
- 上述 04/05 报告已随 docs 收口提交 `cf75e33` 入库；提交区间与裁决细节见 `_pipeline-state.md`（只读）；
- 文档引用 velox-log 的位置同步已完成：ADR-0002 顶部注记指向 ADR-0003；development.md 与 subsystems.md 活文档零 velox-log 残留（2026-11-27 核实）。
