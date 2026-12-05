# 验收报告：数据面多协议支持与协议插件化（h2 / h3 / A2A 1.0 / MCP 2026-07-28）

> 关口：F-GATE3 终验（首次终验，已用复审轮数 0） | CHANGE_ID=002-pluggable-protocols | TRACK=brd | 风险档=Standard（GATE1 终审维持，全程无升档触发）
> 被验代码：worktree `feature/002-pluggable-protocols` @ `774076eaed3fa89452c06043e3ca38cad735a515`（区间 `f0295a5..774076e` 共 6 提交）
> 证据来源：04-test-report.md（常规轮 + §8 终验轮）+ 本关口 QA 独立复验（T2/T3 独立实跑、源码抽查、git 全区间核验）
> ease 契约：`$EASE_ROOT/skills/ease-spec/gates/flow-3-delivery.md`（Standard 档逐 Gate 执行，见 §7/§8）

## 1. 验收结论

**通过（PASS）。**

理由：13 条冻结 AC 全部满足或依既定裁定合规降级留痕（AC-3 h3 e2e 层按 02 §6.3⑥ 集成等价 + 显式 SKIP、AC-9 硬上界中断流子项 P1 降级留痕且三段主判据已验）；QA 独立复验 T2 全量回归 **251/251**、T3 端到端 **EXIT=0 / 41 ok / 0 FAIL / 4.10 全段 5/5**，与 TA-F 终验记录逐项吻合；常规轮 3 项条件（BUG-1/2/3 验收脚本缺陷）已在 774076e 修复并经源码核验 + 独立实跑收口；产品代码零缺陷（常规轮 17/17 等价活体 + 终验全脚本双重确认）；五件套齐全；分支/提交/工作树纪律合规；终验轮覆盖本 feature 最终代码提交且其后无新提交。

## 2. AC 核对表（逐条对齐 01 冻结口径 vs 04 实测证据）

| AC | 判定 | 证据（04 报告 + QA 复验） |
| --- | --- | --- |
| AC-1 插件化形态 | **满足** | `plugins_admin` 默认清单 5 条目同构 + h1 enabled（集成断言 + 活体①）；转发无 h1 硬编码旁路（02 §9.4 口径落地） |
| AC-2 h2 + 流式不断流 | **满足** | `h2_proxy`：h2c prior-knowledge 转发、首事件 <400ms 判据、grpc-status trailers 保真；活体③ 123ms；QA 复验 4.10③ **147ms/5 事件** |
| AC-3 h3 + h2 降级 | **满足（集成等价 + 既定 SKIP 留痕）** | `h3_proxy` 4 例：转发成功 / 握手失败回退 + negcache 二次直达 / 坏信任锚优雅降级 / 握手超时可配；e2e 层按 02 §6.3⑥ 既定 SKIP（脚本显式输出留痕，QA 复验确认） |
| AC-4 方向优先级 | **满足** | `plugins_admin::h3_inbound_not_delivered_truthfully` + `tls_alpn_h2:not_delivered` 恒附标注单测——不虚报 |
| AC-5 A2A 1.0 | **满足** | card 透传（protocolVersion=1.0）/ JSON-RPC / REST + `application/a2a+json` 原样 / SSE 任务流 / gRPC 绑定软依赖降级（503 `protocol_disabled` + 管理面标注 + JSON-RPC/REST 仍可用）；活体④a；QA 复验 4.10④ |
| AC-6 MCP 2026-07-28 | **满足** | 无状态无亲和（双实例桩命中不同上游）、`Mcp-Session-Id` 透传不破坏、legacy 恒附 `passthrough_best_effort`；活体④b；4.10④ |
| AC-7 启停不停机 | **满足** | 集成回路 + 活体⑤（PID 54399 不变、uptime 连续）；终验 4.10⑤ **PID 23739 不变、uptime 31→32s**、h1 复跑正常 |
| AC-8 新插件不停机接入 | **满足** | 集成（真实 TCP 上游存量流量不断）+ 活体② + 终验 4.10②（h2 热接入即 h2c 可用） |
| AC-9 drain 三段 + 可配 | **满足（硬上界中断流子项降级留痕）** | 三段集成（新请求拒 / inflight=0 排空卸载）+ 1s/60s 双档 + a2a-card 判定实例（活体与终验 4.10④ 预断言均验）；「窗口过期强制中断存量流」无专项活体（P1 部分降级，机制由 cancel watch 单测与 Q7 语义覆盖）——遗留清单 L3 |
| AC-10 失败隔离 | **满足** | panic 注入集成（核心存活 / failed 可见 / 手动恢复 / 不自动重载）+ 500 `plugin_start_failed`；稳定 code：活体⑤a（HTTP 层 503+code）+ ⑤b（连接层线上 503+code 立即关闭不挂死）；终验 4.10⑤ grpc 守卫复验 |
| AC-11 声明式配置（两半边） | **满足** | 启用集默认 `["h1"]`（零新配置等价现状，TC-8.1 活体）；`[plugins.versions]` 声明-校验三态单测（一致生效 / 失配 fail-fast / 缺省不校验）+ 集成一致态呈现（TC-1.2）——GATE2 R1 方案甲落地核验 |
| AC-12 管理面状态 | **满足** | 字段集终稿 snake_case、稳定 code、降级标注；`plugins_admin` 8 例 |
| AC-13 零回归底线 | **满足** | `cargo test --workspace` **251/251**（QA 独立复验一致）；`probe.rs` 9 例 / `proxy_compat.rs` 2 例零 diff（`git diff f0295a5..774076e` 两文件为空核实）；acceptance 4.1→4.9 全段绿（QA 复验）；`Config::load(None)` 默认锚 |

P0×12 / P1×11 全部有 PASS 或机制级可判定证据，无 P0 缺证。

## 3. 交付产出清单（五件套逐项）

| 件 | 状态 |
| --- | --- |
| 01-requirements.md | **有**（GATE1 冻结，13 FR / 13 AC / 5 NFR；哈希自 GATE1 起未变） |
| 02-architecture.md + ADR-0006 | **有**（796 行，GATE2 复审 PASS 终稿；ADR 0006「已接受」随 0d150a6 入库） |
| 03-test-cases.md | **有**（v1 定稿 TC×37，AC 矩阵 13 行，边界 11/11 对号，RQ=∅） |
| 04-test-report.md | **有**（常规轮「有条件通过」+ §8 终验轮「通过」双轮结构；结论有依据：BUG-1/2/3 均有位置/复现/期望/实际/修复方向；**终验轮 T2 全量 + T3 e2e 对最终代码 774076e 有实跑结果**；其后无本 feature 新代码提交——`git log` 核实 HEAD 即 774076e） |
| 代码 + 单测 | **有**（31 文件 +6602/-93；251 测试含 30 新集成 + 71 mesh 单测；worktree 干净） |
| 05-acceptance.md | **有**（本报告） |

结果统计可信度抽查：251 计数与分套件明细（8+6+5+4+4+3 新集成 + 9+2 既有 + 71 mesh 单测 + registry/config/common/demo）交叉核对一致；无「通过数超套件规模」异常。

## 4. 分支与提交检查结果（worktree 内核验）

| 项 | 结果 |
| --- | --- |
| 分支命名 | `feature/002-pluggable-protocols` ✅ |
| HEAD | `774076eaed3fa89452c06043e3ca38cad735a515` ✅（终验覆盖提交一致） |
| 工作树 | `git status --porcelain` = 0（干净）✅ |
| 提交历史 | 6 提交 Conventional Commits：`0d150a6 docs(mono)` / `6b06b78 feat(mesh)` / `12d5992 test(mesh)` / `1865420 test(demo)` / `64d86a2 style(demo)` / `774076e fix(demo)`——粒度合理、无 wip/调试残留 ✅ |
| 提交内容与说明一致 | 774076e 仅 `velox-demo/scripts/acceptance.sh`（+62/-4，`--stat` 核实）；12d5992 纯测试；变更范围 ⊆ 02 §4.1 设计授权清单 ✅ |
| 敏感信息/调试残留 | 全 diff 扫描：密钥/token/`{{SECRET_*}}`/TODO/FIXME/dbg!/println! **零命中** ✅ |
| 请求路径 unwrap 纪律 | 非测试区仅 2 处**带信息不变式 expect**（`mod.rs:535` "刚置入"、`:687` "cell 与工厂同源构建"，同步临界区内、非 IO 吞没，与既有 `discovery.rs` house 模式一致）；proxy.rs 运行时区零 unwrap ✅ |
| 依赖纪律 | 全部落根 `[workspace.dependencies]`，逐项与 ADR-0006 D7 一致（reqwest +http2/stream、hyper/hyper-util/quinn/h3/h3-quinn/rustls ring 线/webpki-roots/rustls-pemfile；零协议 SDK）✅ |

## 5. 问题清单

- **产品代码缺陷：0**（常规轮等价活体 17/17 + 终验全脚本 + QA 复验三重确认，无未决产品缺陷）。
- **BUG-1/2/3（验收脚本 harness 缺陷）**：全部**已修复并验证**——`now_ms()` 能力探测链（BUG-1）、a2a 预断言默认 503 `protocol_disabled` 后 enable（BUG-2，升级为 AC-9 可判定实例）、grpc 形态守卫断言替代 h2 客户端耦合断言（BUG-3，附降级理由与双重覆盖说明）。QA 源码核验 + 独立实跑均收口。
- **QA-1（观察，低）**：02 文档头状态行仍为「v1（待 GATE2 评审）」未随修订升版（GATE2 N6 顺延）。纯版本标记，溯源链完整（正文 `GATE2 R1` 标记 + ADR D8 补录 + admission 证据）。处置：后续任何 02 改动顺手更正，不阻塞。
- **QA-2（环境注记，低）**：本机 `/bin/bash` 为 macOS 自带 3.2.57，无法 source `scripts/common.sh`（`declare -A` 需 bash≥4，既有基建 5771299 引入，早于本 feature）——本轮验收以 Homebrew bash 5.3.20 执行。建议上游在 development.md 或脚本头注明「验收脚本需 bash≥4」运行前提（非本 feature 交付物，不阻塞）。

## 6. 遗留问题盘点（已记录待办，均不阻塞交付）

| # | 项 | 定性 | 处置 |
| --- | --- | --- | --- |
| L1 | h3 e2e 层 SKIP（TC-5.1/5.2/5.3 终验仍为集成等价 + 脚本显式 SKIP 留痕） | 既定架构裁定（02 §6.3⑥，GATE2 N3 裁决接受）+ 合规降级留痕 | 按QA.md 要求列入遗留：后续若验收环境补 UDP/证书能力可升级 e2e 实跑；integration 已覆盖判定 |
| L2 | TC-6.6 推送通知活体未建 | P2 未执行留痕（SSE 长任务路径由 TC-6.4 集成覆盖） | 后续按需补 fixture |
| L3 | P2 可选补盖项：TC-2.3 硬上界中断流活体、TC-3.4 新协议 404 集成构造、TC-4.3 TLS 握手字节活体、TC-4.4 多路复用专项、TC-4.5 内存采样、TC-7.3 server/discover 专项、TC-7.5 Tasks/Apps、TC-8.3 探测×新协议专项 | 降级/未执行留痕，机制级或间接证据在案（04 §3/§8.4 逐条注明） | 按最小充分原则不扩大终验范围；后续迭代按需补 |
| L4 | `docs/specs/_pipeline-state.md`、`docs/brd/` 未跟踪不入库 | 项目纪律既定 | 无需处置 |
| L5 | F2 结转项（AC-13 register/deregister 写穿裁决） | 上游既有事项（非本 feature 范围） | 维持上游裁决流程 |

**放行条件：无（PASS 无保留）。**

## 7. ease 关口契约执行记录（flow-3-delivery.md，Standard 档）

| Gate | 结果 | 依据 |
| --- | --- | --- |
| F3-TDD-01 | PASS | 章程 Clarifications「用例先行非严格 TDD」为合法比例依据；03 v1 先于 DA 代码、测试与实现同轮落地（6b06b78/12d5992）；BRD 非强制完整 TDD |
| F3-TST-01 | PASS | 251/251 全绿、输出干净（exit 0、四命令门槛）；覆盖率门槛 N/A 有据（章程明示不设）；L2/变异冒烟无对应工件形态 → §8 缺口登记 |
| F3-QLT-01 | PASS | TODO/死代码/敏感信息全 diff 零命中；错误处理（thiserror+IntoResponse+8 码稳定契约）；生命周期日志事件清单有断言（NFR-2）；unwrap 纪律合规（§4） |
| F3-SCP-01 | PASS | 实际变更 31 文件 ⊆ 设计授权集合（02 §4.1 模块清单 + 文档治理 + demo fixture + acceptance 4.10），无顺手修改（逐文件比对） |
| F3-ARC-01 | PASS | 实现组件/接口/依赖 ⊆ 设计集合：模块清单吻合、依赖逐项对 ADR D7、错误码对 §4.10.4 总表、`[plugins.versions]` 对 GATE2 R1 方案甲、形态守卫对 §4.4.3；文档漂移已处理（subsystems/architecture 随 0d150a6 修订，先文档后代码 Q9/N5） |
| F3-DELTA-01 | 不启用 | 非 incremental-domain 模式（与 GATE1/2 同口径） |
| F3-TASK-01 | PASS | M1~M10 全部有提交证据：0d150a6=M1 / 6b06b78=M2-M8 / 12d5992=M9 / 1865420=M10 / 64d86a2=fmt / 774076e=修复轮；M7 h3 已交付（4 例集成 + e2e 既定 SKIP） |
| F3-TRC-01 | PASS | AC×TC 矩阵 13/13、TC×37 逐条有结果或留痕（04 §3）、BRD §5 七期望映射闭环、无孤儿引用 |
| F3-DRIFT-01 | PASS | 无静默语义变化：GATE2 已审语义收敛（C4 声明-校验、MCP 守卫立场、边界 10 终稿）在实现中逐一落实；实现抽查与冻结口径一致 |
| F3-RLS-01 | N/A | TRACK=brd，无 TRD 风险集（兼容/灰度/回滚义务不触发） |
| 补充：ADR 冻结 | PASS | ADR-0006「已接受」+ 实现一致（D1~D8 对照 KD/实现抽查）；无生效 ADR 冲突 |
| 补充：E2E 条件验收 | PASS | 已接入形态：真实逐例结果在案（终验 41 ok / 0 FAIL，QA 复验一致）；必选案例无 blocked/skipped 判 FAIL 之情形（h3 SKIP 为非必选——集成等价覆盖 + 架构既定裁定 + 显式留痕三要素齐备） |

## 8. ease 契约缺口（登记，Standard 档不作为驳回依据、无需强制补齐建议）

1. `delivery-submission.md` / `delivery-review.md` / PENDING 状态机——管线以 04（TA 双轮报告）+ 05（本验收）+ admission 证据文件承载同等职能。
2. 覆盖率报告 / L2 / 变异冒烟 / D-Gate——章程 Clarifications 明示「不设覆盖率门槛」，管线无变异测试工序。
3. `manage_test_assets.py` / durable-test-assets 义务恢复机制——管线无此工件形态；TC×37 矩阵 + 降级留痕为等价物。
4. 内置文档追溯矩阵（documents/artifacts 全集反向恢复、图谱快照）——同 GATE1/2 登记；FR→设计落点表 + AC×TC 矩阵 + 本报告 AC 对照表为轻量等价。

## 9. 合并建议（交编排者，非本关口动作）

分支 `feature/002-pluggable-protocols`（`f0295a5..774076e`，6 提交）PASS 登记「待合并」。注意与并行 feature（mesh-service-protection-observability，adr/0005）在 `proxy.rs`/`api.rs`/`config.rs`/`main.rs` 存在已知重叠面（02 §8.1 R5：本侧以「外包不改体」收敛，冲突面集中在 `forward()` 接线处）——同一时间只建议合并一个，合并顺序由编排者统一裁决；合并后建议跑一轮 `cargo test --workspace` + `acceptance.sh` 确认双 feature 叠加无回归。
