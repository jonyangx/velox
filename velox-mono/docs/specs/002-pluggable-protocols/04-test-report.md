# 测试报告（常规轮）：数据面多协议支持与协议插件化（h2 / h3 / A2A 1.0 / MCP 2.0）

> 状态：**常规轮（F-TA-E）**——按需档位执行；终验轮（F-TA-F）将无条件复跑 T2 全量回归 + T3 e2e 并追加「7. 终验轮」章节。
> CHANGE_ID=002-pluggable-protocols；TRACK=brd；风险档=Standard；DOMAIN_ID=002-protocol-plugin；路径变体=完整
> 输入基线：01-requirements.md（GATE1 冻结，AC-1~13）/ 02-architecture.md（GATE2 PASS 终稿）/ 03-test-cases.md（v1 定稿 TC×37）
> 执行日期：2026-12-05；执行者：TA（Pi 原生会话，CLI_SELECTED=pi per 路由头）

## 0. 执行环境与覆盖提交

| 项 | 值 |
|----|----|
| 代码工作树 | `/Users/jon/opensource/velox-002-pluggable-protocols`（worktree，分支 `feature/002-pluggable-protocols`） |
| 覆盖提交 | **64d86a2**（当时 worktree HEAD；区间 `f0295a5..64d86a2` 共 5 提交：0d150a6 / 6b06b78 / 12d5992 / 1865420 / 64d86a2） |
| 工作树状态 | `git status` 干净（执行前后一致，未触碰任何代码/既有文档） |
| 平台 / 工具链 | macOS（darwin, arm64）；Rust stable（`rust-toolchain.toml` 锁定）；curl 8.x（HTTP2 支持）；jq；`gdate`（coreutils）可用 |
| 测试框架 | Rust 内建测试：`cargo test --workspace`；集成套件 `velox-mesh/tests/`（自带 runtime 装配夹具）；e2e `velox-demo/scripts/acceptance.sh`（host 模式，端口 8100–8300/9000–9100/9200） |
| 新增集成套件（12d5992） | `plugins_admin`（8）/ `plugins_lifecycle`（6）/ `h2_proxy`（5）/ `h3_proxy`（4）/ `a2a_mcp_proxy`（4）/ `streaming_compat`（3）；夹具扩展 `tests/common/mod.rs`（+111 行 runtime/路由构造） |
| 运行时日志 | `/tmp/ta-t0-build-fmt.log`、`/tmp/ta-t0-clippy.log`、`/tmp/ta-t0-test.log`、`/tmp/ta-acceptance.log`、等价驱动 `/tmp/ta-min-e2e.sh`（全部位于项目外临时目录，未入工件树） |

## 1. 测试结论

**有条件通过。**

- **产品侧未发现缺陷**：T0 全量回归 251/251 全绿、四命令 CI 门槛全过；活体链路的产品级判据全部通过（含 4.10 段的等价最小活体 17/17，SSE 首事件 123ms/5/5、A2A card 透传、MCP session 头透传、热插拔 PID 不变/uptime 连续、503 稳定错误契约）。
- **条件**（3 条，均为验收脚本 harness 缺陷，非产品代码）：`velox-demo/scripts/acceptance.sh` 段 4.10 存在三处缺陷（BUG-1/2/3，见 §5），导致正式验收脚本在本机无法完成 4.10 全段；修复交回 DA（脚本属验收工件），终验轮（F-TA-F）无条件复跑 T2+T3 收口。
- **对 DA 自报的核实**：workspace 251/251、四命令全绿、probe/proxy_compat 零 diff 均与事实一致（独立复验）；但「acceptance.sh 段 4.10 插件化冒烟」**未见端到端跑绿证据**——本次正式运行在 4.10③ 即因 BUG-1 中断，即使修复 BUG-1，4.10④ 仍会因 BUG-2 必败（平台无关）。该段当前状态为「已编写、未通过」。

## 2. 档位执行说明

| 档位 | 触发判定 | 执行/跳过/降级 | 依据与结果 | 实际耗时 |
|------|----------|----------------|------------|----------|
| **T0 基础（必跑）** | 必跑 | **实跑** | `cargo build --workspace` ✔；`cargo fmt --all --check` ✔；`cargo clippy --workspace --all-targets -- -D warnings` exit 0 ✔；`cargo test --workspace` **251 passed / 0 failed**（26 个测试二进制全 ok，TEST_EXIT=0） | 约 1.5 min（增量缓存；clippy 0.20s 缓存命中，内容与 DA 复验基线一致且 git status 干净） |
| **T1 冒烟** | **触发成立**：变更涉及启动装配（serve.rs 逐连接协商、main.rs 装配）、配置加载（config.rs `[plugins]` 节）、服务间链路（proxy.rs 全量改造） | **实跑（与 T3 共享一次活体）** | acceptance.sh 4.1→4.9 全绿 + 4.10 等价最小活体 17/17；见 §2.1 | 约 2.5 min |
| **T2 全量回归** | **触发成立**：变更面广（config/lib/proxy 公共模块跨模块传导；新增依赖 quinn/h3/hyper-util；夹具公共扩展） | **实跑，复用 T0 证据** | 本任务 T0 定义即 `cargo test --workspace`（workspace 全套件），与 T2 执行内容完全同命令同范围，不重复执行；终验轮无条件复跑 | 0（复用） |
| **T3 e2e** | **触发成立**：端到端链路改造；P0 e2e 用例（TC-2.1 PID/uptime、TC-2.2 热接入、TC-8.1 既有链路）只能活体验证 | **部分实跑 + 等价最小活体** | ① 正式脚本：4.1→4.9 全绿、4.10①② 绿、③ 因 BUG-1 中断、④⑤ 未达（BUG-2/3 潜伏）；② 等价最小活体驱动（gdate 计时修复，复刻 4.10①~⑤ 产品级断言）**17/17 通过**；③ h3 e2e 按 02 §6.3⑥ 既定口径 SKIP（集成 quinn loopback 已覆盖 TC-5.x，验收环境 UDP/证书变量）——留痕；④ TC-6.6 推送通知活体未建——留痕 | 正式 ~2 min + 驱动 3 轮 ×~30 s |

### 2.1 等价最小活体驱动（/tmp/ta-min-e2e.sh）执行记录

起因：acceptance.sh 4.10③ 因 `date +%s%3N` 平台缺陷中断（BUG-1）。按 T3「活体验证用最小手段」规则，以 /tmp 驱动等价复刻 4.10 段产品级断言（registry(:8300)+mesh(:8100/:8101)+fixture-protocols(:9200)，gdate 毫秒计时）：

```
① 清单 5 条目 + h1 enabled                          PASS
② h2 热接入 + h2c prior-knowledge echo 转发          PASS
③ SSE 非缓冲：首事件 123ms（<400ms），事件计数 5/5   PASS
④a-pre a2a 未启用 → 503 protocol_disabled（形态守卫） PASS（锁定 BUG-2 证据）
④a  a2a enable → card protocolVersion=1.0 透传       PASS
④a  content-type=application/json                    PASS
④b  MCP Streamable + mcp-session-id 头透传           PASS（mcp 无流量级守卫，走透明透传——02 N3 既定口径）
⑤   h2 disable → draining                            PASS
⑤a  h2 停用后 grpc 形态 → 503 protocol_disabled      PASS（HTTP 层守卫）
⑤b  h2c preface → 线上 503+protocol_disabled 且立即关闭 PASS（连接层稳定错误，不挂死）
⑤   h2 re-enable → enabled；h2c 转发再次可用          PASS
⑤   PID 不变（54399）、uptime 连续（6→9s）           PASS
⑤   h1 链路复跑正常                                  PASS
⑤   disable 幂等复压 HTTP=200                        PASS（信息项）
════ 17 PASS / 0 FAIL ════
```

（信息项：停用窗口内 curl `--http2-prior-knowledge` 对 h1 编码的 503 响应记 status=000——h2 客户端无法解析 h1 帧，非产品失败，见 BUG-3。）

## 3. 用例执行结果（TC×37，引用 03-test-cases.md 编号）

统计：**PASS 27 / 降级留痕 6 / 无法验证 1 / 未执行 3**。P0×12 与 P1×11 合计 23 条全部有 PASS 或机制级可判定证据，无 P0 缺证。

### FC-1 协议插件机制与声明式控制（5/5 PASS）

| TC | 结果 | 证据 |
|----|------|------|
| TC-1.1 管理面清单 P0 | **PASS** | `plugins_admin::default_list_five_entries_isomorphic_h1_enabled`；活体①（5 条目、h1 enabled） |
| TC-1.2 配置声明生效 P1 | **PASS** | `plugins_admin::version_declaration_consistent_startup_and_spec_version_visible`；`config.rs` 版本声明单测（mismatch/unknown_key fail-fast） |
| TC-1.3 h1 内置插件形态 P1 | **PASS** | 同上套件（5 条目同字段集同构断言）+ 活体① |
| TC-1.4 方向生效面标注 P1 | **PASS** | `plugins_admin::h3_inbound_not_delivered_truthfully`；`mod.rs` 单测（`tls_alpn_h2:not_delivered` 恒附 tag） |
| TC-1.5 配置异常 fail-fast P2 | **PASS（超集）** | `config.rs` 8 例单测：unknown_plugin_name / duplicate_plugin_name / drain_timeout_out_of_range / stream_idle_timeout_out_of_range / h3_handshake_timeout_out_of_range / tls_ca_pem_path_unreadable / version_declaration_mismatch / version_declaration_unknown_key |

### FC-2 热插拔生命周期（4 PASS + 1 降级）

| TC | 结果 | 证据 |
|----|------|------|
| TC-2.1 不停机启停回路 P0 | **PASS** | 集成 `plugins_lifecycle::enable_disable_cycle_keeps_router_alive_and_h1_serving`；**活体⑤**：PID 54399 全程不变、uptime 6→9s 连续、h1 复跑正常、disable→enable 完整回路 |
| TC-2.2 不停机新接入 P0 | **PASS** | 集成 `plugins_lifecycle::enabling_new_plugin_does_not_interrupt_existing_traffic`；活体②（h2 热接入后 h2c 立即可用，h1 链路全程可用） |
| TC-2.3 drain 三段语义 P1 | **降级留痕（部分）** | 集成 `drain_rejects_new_form_and_drains_when_inflight_zero`（①新请求拒 ③卸载完成+inflight=0 排空）+ `drain_timeout_configurable_two_tiers`（④1s/60s 双档可配置生效）+ 活体⑤（draining→新请求 503→恢复）；**未覆盖**：窗口过期仍有在途流时的「硬上界卸载、被中断流客户端可感知」——无专项断言构造（需真实长流+短窗口组合），终验轮可选补 |
| TC-2.4 加载不断存量流 P1 | **PASS** | 集成 `enabling_new_plugin_does_not_interrupt_existing_traffic`（真实 TCP 上游存量流量不断） |
| TC-2.5 并发启停幂等 P2 | **PASS** | 集成 `concurrent_toggle_converges` + `plugins_admin::admin_enable_disable_idempotency`（enable×2 no-op、disable×2 收敛、404/409 码）+ 活体 disable 复压 200 |

### FC-3 失败隔离（3 PASS + 1 降级）

| TC | 结果 | 证据 |
|----|------|------|
| TC-3.1 崩溃隔离 + failed 可见 P0 | **PASS** | 集成 `panic_plugin_isolated_core_alive_and_manual_recovery`（进程内 panic 注入：核心存活、failed 可见、不自动重载）+ `plugins_admin::admin_start_failure_yields_500_and_failed_state` |
| TC-3.2 未启用协议可编程错误 P0 | **PASS** | 集成 `form_guards_reject_with_stable_code`（grpc/a2a-card 形态 503 `protocol_disabled`）+ `h2_proxy::grpc_form_rejected_when_h2_disabled`；**活体⑤a**（grpc 形态 503+code）+ **活体⑤b**（h2c preface 连接层线上 503+code、立即关闭不挂死） |
| TC-3.3 崩溃后手动恢复 P2 | **PASS** | `panic_plugin_isolated_core_alive_and_manual_recovery`（崩溃→手动 enable 恢复→协议重新可用，无需重启）；活体⑤ 还原路径等价佐证 |
| TC-3.4 发现侧错误契约不变 P2 | **降级留痕（部分）** | 单元级：`proxy.rs` NoInstance→`(404, no_healthy_instance)` 单一映射（协议无关单点，含断言 `proxy.rs:619`）；目录级：形态守卫证明新协议形态与 h1 同走该 proxy 层；**未覆盖**：新协议启用 + 快照缺失/无健康实例的集成级 404 构造（集成套件中无此专项） |

### FC-4 h2 协议（2 PASS + 2 降级 + 1 无法验证 + 1 未执行）

| TC | 结果 | 证据 |
|----|------|------|
| TC-4.1 h2c 出站转发 P0 | **PASS** | `h2_proxy::h2c_prior_knowledge_forward_succeeds` + `h2_enabled_becomes_chain_head`；活体② |
| TC-4.2 gRPC 流式不断流 P0 | **PASS** | `h2_proxy::sse_stream_not_buffered_first_event_early`（首事件 <400ms 判据）+ `grpc_trailers_passed_through`（grpc-status trailers 保真）；活体③（123ms、事件计数 5/5） |
| TC-4.3 TLS ALPN h2 按未启用形态处理 P2 | **降级留痕（部分）** | 管理面如实标注断言已覆盖（`plugins_admin` + `mod.rs` 单测 `tls_alpn_h2:not_delivered`）；连接层「明文端口收 TLS 握手字节→协议错误立即关闭（tls_on_plaintext_port）」为 02 §4.6 文档化口径，无专项自动化（活体 TLS ClientHello 注入未构造），终验轮可选补 |
| TC-4.4 h2 多路复用/流控 P2 | **未执行留痕** | 无专项集成用例（多并发流+大小响应混合单连接构造缺失）；hyper-util auto builder 承担，SSE 多段/grpc trailers 为间接佐证。终验轮可选补 |
| TC-4.5 流式转发内存平稳 P2 | **无法验证（本工件无手段）** | 无内存采样夹具；机制证据：`stream.rs` 逐帧转发不缓冲 + 首事件提前断言（无全量缓冲），但「内存占用不随时长线性增长」采样序列断言未构造 |
| TC-4.6 流式空闲超时口径 P1 | **降级留痕（机制级已验）** | `stream.rs` 单测：`stream_idle_timeout_errors_when_no_data`（空闲超时错误可观察）+ 空闲重置口径（10 项×10ms 间隔 < idle 500ms 全部送达）+ `streaming_compat::normal_channel_big_response_integrity` / `normal_response_head_not_blocked_by_body_buffering`（普通通道维持既有行为）；**未覆盖**：总时长 >30s 实时长流不中断的活体（时间成本，判定机制已由单测覆盖） |

### FC-5 h3 协议（3/3 PASS，集成等价；e2e 层按 02 §6.3⑥ 既定 SKIP）

| TC | 结果 | 证据 |
|----|------|------|
| TC-5.1 h3 出站转发 P1 | **PASS（集成等价）** | `h3_proxy::h3_forward_succeeds_with_ip_san_trust_anchor`（quinn loopback + rcgen IP SAN 信任锚） |
| TC-5.2 h3→h2 降级路径 P1 | **PASS（集成等价）** | `h3_proxy::h3_failure_falls_back_and_negcache_skips_subsequent`（握手失败→回退 + negcache 二次直达） |
| TC-5.3 h3 强制 TLS 1.3 P2 | **PASS（集成等价）** | `h3_proxy::bad_trust_anchor_falls_back_gracefully` + `h3_handshake_timeout_configured` |

注：h3 e2e 层按 02 §6.3⑥ / GATE2 N3 既定口径 SKIP（验收环境 UDP/证书变量风险，集成层已覆盖判定）——非本轮自行跳过，沿用架构裁定留痕。

### FC-6 A2A 1.0 代理（5 PASS + 1 未执行）

| TC | 结果 | 证据 |
|----|------|------|
| TC-6.1 Agent Card 发现 P0 | **PASS** | `a2a_mcp_proxy::a2a_card_rpc_mime_and_sse_passthrough`；活体④a（启用 a2a 后 protocolVersion=1.0 完整透传） |
| TC-6.2 JSON-RPC 2.0 绑定 P0 | **PASS** | 同套件（`/a2a/rpc` jsonrpc 2.0 调用与响应回显） |
| TC-6.3 REST 绑定 + MIME 容忍 P1 | **PASS** | 同套件（`application/a2a+json` MIME 原样回显，不被改写/拒绝） |
| TC-6.4 SSE 流式任务更新 P1 | **PASS** | 同套件 SSE 段（首事件计时 + 事件序列完整）；fixture `/tasks/stream` 长任务流路由 |
| TC-6.5 gRPC 绑定 + 软依赖降级 P1 | **PASS** | `a2a_mcp_proxy::a2a_grpc_binding_guarded_when_h2_missing` + `plugins_admin::a2a_soft_dep_degradation_when_h2_missing` + `h2_proxy::grpc_form_rejected_when_h2_disabled`（管理面如实标注降级、gRPC 明确可编程错误、JSON-RPC/REST 仍可用） |
| TC-6.6 长任务与推送通知 P2 | **未执行留痕** | 推送通知路径无模拟上游断言；SSE 长任务由 TC-6.4 集成覆盖，推送通知活体未构造。终验轮可选补 |

### FC-7 MCP "2.0" 代理（3 PASS + 1 降级 + 1 未执行）

| TC | 结果 | 证据 |
|----|------|------|
| TC-7.1 无状态代理 + 无会话亲和 P0 | **PASS** | `a2a_mcp_proxy::mcp_stateless_no_affinity_and_session_header_passthrough`（多实例桩：连续请求命中不同上游实例、语义不受影响）；活体④b |
| TC-7.2 Streamable HTTP + SSE 流 P1 | **PASS** | 同套件 SSE 流透传 + 活体④b（`event: message` 单事件、不缓冲） |
| TC-7.3 server/discover 透传 P2 | **降级留痕（部分）** | 无 server/discover 专项断言；等价证据 = 任意 RPC 透明透传（tools/list、双实例无亲和），mesh 不感知 MCP 语义 |
| TC-7.4 旧日期版本透传尽力而为 P2 | **PASS** | `mcp_stateless...`（`Mcp-Session-Id` 头透传不破坏）+ `mcp_degradation_tag_always_present`（`legacy_versions:passthrough_best_effort` 恒附标注）；活体④b session 头透传；判定口径=存活+透传层（Q4 冻结），语义不计缺陷 |
| TC-7.5 Tasks/Apps 扩展流量 P2 | **未执行留痕** | fixture 无 Tasks/Apps 扩展流量模拟，无专项断言。终验轮可选补 |

### FC-8 零回归底线（2 PASS + 1 降级）

| TC | 结果 | 证据 |
|----|------|------|
| TC-8.1 无新配置行为不变 P0 | **PASS** | **活体**：acceptance.sh 4.1→4.9 全段绿（健康检查×6 / 注册发现 / 直连 builtin / 配置热更 / mesh 转发一致 / 扩容轮询 LB / 链路探测四步+染色+两态+游标不扰动 / SIGKILL 剔除 / SIGTERM 优雅注销）；4.10 的①清单默认集（enabled=["h1"]）与既有行为等价佐证 |
| TC-8.2 既有测试全绿 P0 | **PASS** | T0：`cargo test --workspace` **251/251**（含 `proxy_compat` 2 例、`probe` 9 例既有套件；167 既有 + 54 单测 + 30 集成口径与 DA 自报一致）+ 四命令门槛全过 |
| TC-8.3 探测×新协议边界 P2 | **降级留痕（部分）** | `probe.rs` 9 例全绿（h1 骨架 001 语义保护，零 diff 已核实）；结构性证据：探测注入仅当链解析为 `[h1]` 时触发（`proxy.rs:8`/`:496`），新协议链不含 h1 骨架故探测分支不可达；**未覆盖**：`X-Velox-Trace-Probe: 1` 命中新协议路径的「按普通头透传」专项集成断言 |

## 4. 回归结果

| 项 | 结果 |
|----|------|
| 范围 | `cargo test --workspace` 全量（26 个测试二进制：unit + 6 新集成套件 + 既有 `proxy_compat`/`probe` + demo 测试） |
| 通过率 | **251/251 = 100%**，0 failed，0 ignored 报告 |
| 新增失败 | 无 |
| CI 四命令 | build ✔ / fmt --check ✔ / clippy -D warnings ✔（exit 0）/ test ✔ |
| 既有套件零回归 | `proxy_compat`（2）与 `probe`（9）全绿；`git diff f0295a5..64d86a2` 对两文件为空（零 diff 声明核实） |
| 活体零回归 | acceptance.sh 4.1→4.9 全绿（001-trace-stainings 探测语义、LB 游标、优雅注销等既有行为无退化） |

## 5. 缺陷清单

> 本轮 0 个产品代码缺陷；3 个验收脚本（harness）缺陷，修复责任交回 DA。产品级行为已由等价最小活体逐条证伪「疑似产品失败」的可能。

### BUG-1（harness，中；阻断 e2e 4.10③，macOS 可复现）

- **位置**：`velox-demo/scripts/acceptance.sh` 4.10③ SSE 计时（L492 `first_event_ms=$(( $(date +%s%3N) - sse_start_ms ))`）
- **复现**：macOS（BSD date）上执行 `bash velox-demo/scripts/acceptance.sh`（前置端口空闲、T0 已构建）
- **期望**：SSE 首事件 <400ms、事件计数 5/5 断言通过
- **实际**：L492 bash 报 `value too great for base`（BSD `date +%s%3N` 输出 `17964805973N`，%N 不支持字面尾缀）→ `first_event_ms` 恒空 → 误报「未捕获首事件」→ die。**证据：错误行仅在 `grep '^event:'` 命中后才执行**，即 SSE 事件已真实到达；等价驱动实测首事件 123ms、计数 5/5——产品 SSE 转发正常。
- **修复方向**：计时改可移植手段（`gdate`/python3/秒级+容差），或统一 CI 环境为 GNU coreutils。

### BUG-2（harness，中；阻断 e2e 4.10④，平台无关）

- **位置**：`velox-demo/scripts/acceptance.sh` 4.10④ A2A card 断言（`must_get .../.well-known/agent-card.json`）
- **复现**：任意平台，默认配置启动 mesh 后执行 4.10 段（即使修复 BUG-1）
- **期望**：card `protocolVersion=1.0` 透传成功
- **实际**：`[plugins]` 默认启用集合 = `["h1"]`（`config.rs:99`；`velox-mesh.toml` 无 `[plugins]` 节）→ a2a 形态守卫返回 **503 `protocol_disabled`** → `must_get` die。等价驱动已双向实证：a2a 未启用 → 503 `protocol_disabled`（与 `plugins_admin::form_guards_reject_with_stable_code` 同口径）；`POST /plugins/a2a/enable` 后 → card 1.0 透传成功。
- **修复方向**：4.10④ 前先启用 a2a（`POST /api/v1/mesh/plugins/a2a/enable`）再断言；MCP 无流量级守卫（02 N3 既定）无需 enable，现状即可。

### BUG-3（harness，低；阻断 e2e 4.10⑤，平台无关）

- **位置**：`velox-demo/scripts/acceptance.sh` 4.10⑤ 停用后断言（`curl --http2-prior-knowledge` 期望 `http_code == 503`）
- **复现**：h2 停用（draining/disabled）后以 h2c prior-knowledge 请求 mesh 数据面
- **期望（脚本口径）**：curl 读到 503
- **实际**：connection 层实现（`serve.rs::write_h2_disabled_response`，02 §4.6 口径）以 **HTTP/1.1 编码**回 503+`protocol_disabled` 后立即关闭；h2 客户端 curl 无法把 h1 编码响应解析为 h2 帧 → status 记 **000**（等价驱动信息项实测）。产品行为符合 AC-10：线上稳定 code、立即可观察、不挂死——等价驱动⑤a（HTTP 层 503+code）与⑤b（裸字节读线上 503+`protocol_disabled`）均通过。
- **修复方向**：断言改为 HTTP 层形态守卫路径（grpc content-type → 503）或裸字节读取（`nc`+preface）断言，不与 h2 客户端解析能力耦合。

## 6. 未执行/无法验证用例及原因

| TC | 状态 | 原因 | 终验轮处置 |
|----|------|------|-----------|
| TC-4.4 h2 多路复用/流控 P2 | 未执行 | 无单连接多并发流专项构造 | 可选补；hyper-util 承担 + 间接佐证 |
| TC-4.5 流式内存平稳 P2 | 无法验证 | 无内存采样夹具/手段（NFR-1 采样断言） | 可选补；机制证据（逐帧不缓冲）已列 |
| TC-6.6 长任务与推送通知 P2 | 未执行 | 推送通知路径无模拟上游/断言 | 可选补 |
| TC-7.5 Tasks/Apps 扩展 P2 | 未执行 | fixture 无扩展流量模拟 | 可选补 |
| TC-2.3/3.4/4.3/4.6/7.3/8.3 | 降级留痕（部分） | 各自「未覆盖」子项已逐条注明（§3） | 终验轮按最小充分原则补盖可补项 |

## 7. 终验轮待办（F-TA-F）

1. **无条件复跑 T2 全量回归**：`cargo test --workspace` 一条命令取全量；确认覆盖本 feature 最终代码提交（若其后无新代码提交，可复用本轮 251/251 记录）。
2. **无条件执行 T3 e2e**：修复 BUG-1/2/3 后复跑 `bash velox-demo/scripts/acceptance.sh` 全脚本（含 4.10 全段）；h3 e2e 维持 02 §6.3⑥ 既定 SKIP 留痕；若脚本修复未到位，继续以等价最小活体兜底并留痕。
3. **可选补盖**：TC-2.3 硬上界中断流、TC-3.4 新协议 404 构造、TC-4.3 TLS 握手字节活体、TC-7.3 server/discover、TC-8.3 探测×新协议专项（均 P2 或已有机制级证据）。
4. 终验轮结束在本文追加「## 7. 终验轮（F-TA-F）」章节（避免与本节序号冲突时顺延编号），标注覆盖提交与当时仓库 HEAD。

## 8. 终验轮（F-TA-F）

> 覆盖提交：**774076e**（本 feature 最终代码提交；当时仓库 HEAD=774076e，终验开始时 worktree 干净、分支 feature/002-pluggable-protocols）。覆盖区间 `f0295a5..774076e` 共 6 提交；其中 774076e 仅改 `velox-demo/scripts/acceptance.sh`（修复轮，产品代码零变更，`git diff 64d86a2..774076e --stat` 核实：1 file, +62/-4）。终验结论：**通过**——常规轮 3 项条件（BUG-1/2/3 脚本缺陷修复）已全部在 774076e 独立实跑收口。

### 8.1 档位执行（T0/T2/T3）

| 档位 | 执行方式 | 命令与范围 | 结果 | 耗时 |
|------|----------|-----------|------|------|
| **T0/T2 合并（全量回归，无条件实跑）** | 实跑（基线 64d86a2→774076e 前进，不可复用常规轮） | `cargo test --workspace`（在 774076e worktree 根，一条命令取全量） | **EXIT=0，26 个测试二进制全 ok，251 passed / 0 failed**——与常规轮 251/251 计数一致，基线未被 774076e 破坏 | 13s（增量缓存；774076e 未触 Rust 代码） |
| **T3 e2e（无条件实跑）** | 实跑 | `bash velox-demo/scripts/acceptance.sh` 全脚本（端口 8100-8300/9000-9100，起 registry+mesh×2+providers×2+fixture-protocols 活体） | **EXIT=0，全脚本 41 条 `[ ok ]`、0 FAIL，「步骤 5/5：全部断言通过」「velox-demo 验收 PASS」**；段落轨迹 4.1→4.10 全部推进（详 §8.2/§8.3） | 36s |
| T1 冒烟 | 复用 T3 证据 | 同上（acceptance.sh 4.1~4.9 即启动装配+配置加载+服务间链路活体） | 4.1~4.9 全绿（零回归维持） | —（含在 T3 内） |

### 8.2 T3 acceptance.sh 分段结果（774076e 独立实跑）

| 段 | 内容 | 结果 |
|----|------|------|
| 4.1 健康检查 | registry/mesh/provider 存活 | PASS |
| 4.2 注册与发现 | 各 1 健康实例 | PASS |
| 4.3 直连 provider（template_source=builtin） | PASS |
| 4.4 配置中心热更（builtin → config_center） | PASS |
| 4.5 consumer → mesh → provider 转发一致性（via/greeting/instance_id） | PASS |
| 4.6 扩容与轮询 LB | 6 次调用覆盖 2 实例 | PASS |
| 4.7 链路探测 | 四步齐、染色 5 条、两态、游标不受扰动 | PASS（001 语义零回归） |
| 4.8 宕机剔除（SIGKILL） | 健康实例回落=1 | PASS |
| 4.9 优雅注销（SIGTERM） | registry 不再包含实例 | PASS |
| **4.10① 插件清单与 fixture 热接入前置** | fixture-protocols :9200 就绪、mesh 快照含 fixture、默认插件清单 5 条目（h1 enabled） | PASS |
| **4.10② h2 热接入** | h2c prior-knowledge 转发成功 | PASS |
| **4.10③ SSE 非缓冲** | 首事件 **152ms**（<400ms 判据），事件计数 **5/5** | PASS |
| **4.10④ A2A/MCP 透传** | card protocolVersion=1.0 透传 + MCP session 头透传（含启用前 503 `protocol_disabled` 形态守卫预断言，AC-9 判定实例） | PASS |
| **4.10⑤ 热插拔生命周期** | disable→enable 全程 **PID 不变（23739）、uptime 连续（31→32s）**、h1 复跑正常、停用后 grpc 形态 503 `protocol_disabled`（AC-10 稳定错误契约） | PASS |
| h3 e2e | **SKIP 留痕**（脚本显式输出）：integration 层已覆盖 TC-5.1/5.3，验收环境 UDP/证书变量风险——02 §6.3⑥ 既定口径 | SKIP（既定） |

### 8.3 BUG-1/2/3 修复验证结论（终验轮关注清单收口）

| BUG | 修复内容（`git diff 64d86a2..774076e` 源码核实） | 终验验证证据 | 结论 |
|-----|-----------------------------------------------|-------------|------|
| **BUG-1**（macOS 毫秒计时） | `now_ms()` 能力探测链：GNU `date +%N` → `gdate` → `python3`，三者皆缺显式 die；SSE 计时改用 `now_ms` | 4.10③ 实跑输出「首事件 **152ms**（<400ms），事件计数 5/5」，不再出现 `value too great for base` | **已修复，验证通过** |
| **BUG-2**（a2a 默认未启用即断言 card） | 4.10④ 先预断言默认拒绝 503 `protocol_disabled`（升级为 AC-9 可判定实例），再 `POST /plugins/a2a/enable` 后断言 card 透传 | 4.10④ 实跑「A2A card 透传 + MCP 桩冒烟（session 头透传）」PASS，含形态守卫预断言 | **已修复，验证通过** |
| **BUG-3**（h2 客户端解析 h1 编码 503 耦合） | ⑤ 停用断言改型形态守卫路径：grpc 形态（`content-type: application/grpc*` 前缀，与 HTTP 版本无关）断言 503+`protocol_disabled`（脚本 L581-590）；h2c curl status=000 降级为信息行 | 4.10⑤ 实跑信息行「停用期 h2c curl status=000（h1 编码响应不可被 h2 客户端解析，非挂死）」+ 热插拔段全绿（PID/uptime/h1 复跑/grpc 守卫） | **已修复，验证通过** |

### 8.4 降级留痕与局限说明

- **h3 e2e SKIP**（既定口径，非本轮降级）：02 §6.3⑥ 既定——integration 层 quinn loopback 已覆盖 TC-5.1/5.3（含 TC-5.2 兼容回退），验收脚本层因 UDP/证书环境变量风险维持 SKIP，脚本已显式留痕输出。
- **TC-6.6 推送通知活体**：仍未建（`velox-demo/tests/` 无 PushNotification 相关夹具，774076e diff 未触及测试代码）——维持常规轮「未执行留痕」，P2 且 SSE 长任务路径由 TC-6.4 集成覆盖。
- **可选补盖项未补**（TC-2.3 硬上界中断流、TC-3.4 新协议 404 构造、TC-4.3 TLS 握手字节活体、TC-4.4/4.5、TC-7.3/7.5、TC-8.3）：均 P2 或已有机制级/间接证据（§3 逐条注明），按最小充分原则终验轮不扩大范围；不构成终验结论障碍。

### 8.5 终验轮结论

**通过。** 常规轮「有条件通过」的 3 项条件（BUG-1/2/3 验收脚本缺陷）已由 DA 在 774076e 修复，终验轮对最终代码提交独立实跑 T2 全量回归（251/251）与 T3 全脚本 e2e（41 ok / 0 FAIL / 步骤 5/5 PASS）逐项收口；产品代码零缺陷结论维持；h3 e2e SKIP 与 TC-6.6 未建均为既定/留痕口径，不影响结论。无未决缺陷。
