# velox Constitution

## 角色设定 (Role)

> 你是这个代码库的主人和长期维护者，设计由你定。

## Core Principles

### 0. Project Type Detection（已执行）

- 项目类型：**Rust 微服务体系**（非 Java/Mumble，按 `Other → Rust` 规范）
- workspace 根 = 仓库根；工具链由 `rust-toolchain.toml` 锁定（MSRV 1.80）
- 目标环境：单机/少量宿主机 + Docker 容器（无 K8s）；v0.x 全部 HTTP + JSON

### I. Library-First（项目化：Common-First）

- 可跨子系统复用的能力必须沉淀为 `velox-common` 组件（先例：log 组件，ADR-0002/0003）
- 各子系统 crate 独立可构建、可测试、文档齐全
- 职责边界以 `velox-mono/docs/subsystems.md` 为唯一权威（做/不做）；边界变更先改该文档并提交 ADR，再动代码；禁止静默偏离

### II. HTTP API Interface（项目化：接口面统一 HTTP + JSON）

- API 统一前缀 `/api/v1/`；健康检查统一 `GET /healthz`
- 错误响应 `{"code": "<稳定标识>", "message": "..."}`；JSON 字段 snake_case
- 端口规划：mesh 8100（数据面）/ 8101（管理面）、config 8200、registry 8300、demo 9000/9100
- mesh 是宿主机 daemon，禁止打进业务容器镜像；控制面（registry/config）与数据面（mesh）分离，控制面短暂不可用时 mesh 以最后快照只读降级

### III. Test-First（NON-NEGOTIABLE，项目化裁决见 Clarifications #1/#2/#3）

- 测试用例先于实现定稿（GATE2 冻结）；实现交付时相关单测全绿
- bugfix 必须附带回归测试（先复现后修复）
- 交付门槛 = 仓库根四命令全绿：`cargo build --workspace`、`cargo test --workspace`、`cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`（本条为 ease-spec "Final Delivery 禁全量测试" 模板规则的项目化覆盖：workspace 仅 5 crate，全量成本低且为既定 CI 门槛）
- 不设覆盖率数字门槛；质量底线 = 四命令全绿 + TA 终验轮（T2 全量回归 + T3 e2e）；覆盖率基建成熟后再以 MINOR 修订增补

### IV. Integration Testing

- 跨服务契约（API、配置语义、注册/心跳语义、错误码、健康检查）变更必须有集成测试
- 端到端验收统一走 `velox-demo/scripts/acceptance.sh`（占用 8100-8300 / 9000-9100 端口）
- 共享组件（velox-common log 等）行为变更必须随迁测试，行为零回退

### V. Observability

- 统一 tracing，默认 `warn`（INFO 默认静默，排障 `RUST_LOG=info`）
- 文件日志统一由 velox-common log 组件接管（3 × 200 MiB 轮转硬上界）；**禁止自行实现文件日志**
- 跨服务调用以 trace 标识串联日志（trace_id / 染色关键字等），保障链路可调试

### VI. Versioning & Breaking Changes

- 语义化版本（当前 v0.x）；破坏性变更需迁移说明并先提交 ADR
- API 演进保持 `code` 稳定标识；字段只增不删（v0.x 内）

### VII. Simplicity

- YAGNI：避免过度工程，复杂度必须说明理由
- 在单机/少量宿主机 + Docker 的目标环境内求解，不引入 K8s、服务网格等重型设施

### VIII. Relative Paths (NON-NEGOTIABLE)

- 所有文件与目录引用必须使用项目相对路径；禁止 `/` 开头的绝对路径
- 正确：`velox-mono/docs/specs/`、`memory/constitution.md`；错误：`/docs/...`、`/memory/...`
- 适用于文档内容、代码注释、配置文件、生成的产出物

## Project-Specific Constraints（源自 AGENTS.md，自动识别，NON-NEGOTIABLE）

1. 依赖只允许声明在仓库根 `Cargo.toml` 的 `[workspace.dependencies]`，成员 crate 以 `{ workspace = true }` 引用；新增/升级依赖属架构决策，需说明理由
2. 工具链由 `rust-toolchain.toml` 锁定（workspace MSRV 1.80），不使用其他版本
3. crate 布局：`main.rs` 只做装配（禁业务逻辑）；`api.rs` 只做协议转换（handler 禁直连存储）；领域逻辑独立模块；错误用 thiserror 枚举 + IntoResponse
4. 请求路径禁止 `unwrap()`/`expect()`（启动期配置解析允许带信息的 expect）；async 上下文禁阻塞调用（用 `spawn_blocking`）；后台任务必须有优雅退出通道
5. 配置 TOML；环境变量覆盖前缀 `VELOX_<CRATE>__` 双下划线分层；新配置项必须给默认值；生产配置/密码不入库
6. 文档与注释以中文为主；代码标识符英文
7. 构建与检查命令一律在仓库根（workspace 根）执行

## Directory Structure (NON-NEGOTIABLE，项目实际布局)

**项目入口 = `velox-mono/`**（治理与文档中枢；不新增可编译代码或运行时配置）：

```text
velox-mono/                       # 项目入口
├── memory/
│   └── constitution.md           # 项目宪章（本文件）
├── .eases/                       # 单次变更过程与验收证据
│   └── ${CHANGE_ID}/             # 每需求唯一，如 001-trace-stainings
│       ├── context.json          # DOMAIN_ID / CHANGE_ID / TRACK 映射
│       └── ...                   # flow 产出与关口证据
└── docs/
    ├── architecture.md           # 总体架构
    ├── subsystems.md             # 职责边界（做/不做）
    ├── development.md            # 开发规范
    ├── adr/                      # 架构决策记录（编号顺延，以目录实际清单为准）
    ├── domains/                  # 领域文档根（[三位编号]-[module_name]/）
    ├── specs/<slug>/             # feature 工件五件套（01-05）
    ├── specs/_pipeline-state.md  # dev-pipeline 自动维护，禁手改禁提交
    └── brd/                      # BRD 原始输入（不入库、不触碰）

仓库根（workspace 构建根）
├── Cargo.toml / Cargo.lock / rust-toolchain.toml
├── velox-mesh/ / velox-config/ / velox-registry/ / velox-common/ / velox-demo/
├── velox-client/                 # 多语言客户端 SDK（Rust 参考实现，workspace crate）
├── clients/{go,java,typescript,python}/  # 非 Rust 语言 SDK 源码目录
└── scripts/
```

## Numbering Rules (NON-NEGOTIABLE)

- 领域/子领域/用例：三位编号顺延（扫描现有最大编号 +1）
- feature 登记：CHANGE_ID = `F<序号>`；DOMAIN_ID = `<三位编号>-<名称>`（如 `001-call-chain-tracing`）；工件目录 slug 与 BRD 编号对应（如 `003-trace-stainings`）；编号一律沿用既有登记，不重取号

## Commands that Invoke ease-spec / 流水线工序

- 本项目以 **dev-pipeline** 为编排入口：F-SA∥F-TA-C → GATE1 → F-AA∥F-TA-D → GATE2 → F-DA → F-TA-E（按需档位）→ F-TA-F（终验轮：T2 全量回归 + T3 e2e 必跑）→ GATE3
- 三道 QA 关口：GATE1（需求/用例草案）、GATE2（架构/用例定稿）、GATE3（验收）；驳回自动返工，预算内重试
- 关口证据快照落 `.eases/${CHANGE_ID}/`；终态工件入 `docs/specs/<slug>/` 并入库

## Governance

- 宪章优先于其他实践；与 AGENTS.md 冲突时走修订流程（宪章修订 + AGENTS.md 同步），保持两者一致
- 修订需文档化、批准与迁移说明；按语义化版本递增（MAJOR/MINOR/PATCH）
- 评审机制：QA 三道关口 + 架构级改动先 ADR；不设人工双人审批硬门槛（Clarifications #4）
- 不提交：`logs/`、`data/`、`docs/specs/_pipeline-state.md`、`docs/brd/`；`.eases/` 过程证据默认不入库（验收结论以 `docs/specs/<slug>/05-acceptance` 入库为准）

## Clarifications

### Session 2026-12-03

- #0（自动识别）技术栈/工具链/API/配置/日志/Git 规范：全部取自 `velox-mono/AGENTS.md` 与仓库现状
- #1 交付门槛全量测试冲突 → 保留项目纪律：提交前四命令全绿（项目化覆盖模板 Final-Delivery 禁令）；非 Rust 语言 SDK（`clients/<lang>/`）的交付门槛 = 02-architecture §6.6 命令矩阵（Java `mvn -B -ntp verify` / TypeScript `npm ci && npm test` / Python venv 自装 pytest 后 `pytest -m "not cons" -q` / Go `go build && go vet && go test`），由 `scripts/test.sh --clients` 逐语言守卫执行；某语言工具链缺失时显式跳过并留痕（不静默、不失败），该批次 GATE3 前须补验或在遗留问题清单注明
- #2 TDD 严格度 → 用例先行定稿（GATE2 冻结）+ 实现单测全绿 + bugfix 附回归测试；不强制逐函数 red-green
- #3 覆盖率门槛 → 不设数字门槛；四命令全绿 + TA 终验轮为底线，基建成熟后 MINOR 增补
- #4 人工评审 → 不设双人审批硬门槛；以 QA 三关口 + ADR 为评审机制
- #5 项目入口 → velox-mono 为项目入口（memory/、.eases/、docs 工件落位于此）；构建与 cargo 命令在仓库根执行；仓库根不新增文件/目录——例外：宪章 Directory Structure 明文登记的顶层布局项（v1.1.0 增补 `velox-client/`、`clients/`）除外；新增顶层布局仍须走宪章修订

[Always respond in 中文]

**Version**: 1.1.0 | **Ratified**: 2026-12-03 | **Last Amended**: 2026-12-05
