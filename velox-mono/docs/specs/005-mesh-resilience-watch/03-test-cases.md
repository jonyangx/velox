# 测试用例（v1 定稿）：velox-mesh 流量韧性保护、负载均衡升级与 Registry Watch 发现

> 变更身份：CHANGE_ID=005-mesh-resilience-watch | 风险档=Standard
> 对齐基线：`velox-mono/docs/specs/005-mesh-resilience-watch/01-requirements.md`（FR-1~FR-9 / AC-1~AC-9）与 `02-architecture.md`（§4 详细设计）
> 测试规范基线：`velox-mono/docs/development.md` §6（三层金字塔 + 子系统隔离 E2E 纪律）
> 状态：v1 定稿（冻结基线）
> 优先级口径：P0 冒烟/阻断级 / P1 核心功能 / P2 边界与健壮性
> 路径约定：遵循宪章 §VIII，全文一律使用项目相对路径。

---

## 1. 测试范围与三层分层策略

### 1.1 范围

- **测**：AC-1 ~ AC-9 全覆盖——服务级限流（令牌桶 + 最大并发 + 流式归还）、服务级熔断三态与探针防泄漏、实例级异常摘除与 Panic 阈值兜底、安全重试与重试预算、LB 策略（RR / LC / Smooth WRR）、Registry Watch 四分支与降级恢复、配置默认值与 fail-fast 校验、管理面观测与人工 `/reset`、001 探测零副作用与 002 多协议零回归。
- **不测**（范围外，01 §1.3）：跨宿主机分布式配额同步、Prometheus `/metrics` 指标与 `traceparent` 透传（归独立可观测性 feature）、经 `velox-config` 中心化热下发策略、服务端 `velox-registry`/`velox-config` 自身契约变更。

### 1.2 三层测试分层与防 Flaky 纪律

| 层级 | 落位 | 隔离与时间手段 | 覆盖重点 |
|------|------|----------------|----------|
| **L1 领域单测** | `velox-mesh/src/protection/*.rs`、`discovery.rs`、`config.rs`（内联 `#[cfg(test)]`） | **注入 `MockClock`，严禁 `sleep`** | 令牌桶补充、熔断窗口与状态迁移、探针 Drop 回收、Outlier 指数退避与 Panic 阈值、Smooth WRR 分布、重试预算、配置校验 fail-fast |
| **L2 子系统隔离 E2E** | `velox-mesh/tests/protection.rs` + `velox-mesh/tests/e2e_isolated.rs`（新增 M7–M9） | 绑定 `127.0.0.1:0`，复用 `velox-common` `MockRegistryServer` / `MockUpstreamServer` / `MemoryLogSink`，**严禁启动外部真实子系统** | 完整 HTTP 数据面与管理面契约、流式并发许可归还、Watch 毫秒推送与降级重连、001 探测正交、真实 binary 子进程启动与优雅退出 |
| **L3 跨子系统 System E2E** | `velox-demo/scripts/acceptance.sh` | 真实三件套 + demo-provider/consumer | 默认配置零回归（含默认 `watch` 模式下实例扩容/下线转发验收） |

---

## 2. 测试基建复用与新增清单

| 基建 | 来源 / 落位 | 用途 |
|------|-------------|------|
| `MockRegistryServer` | 已有：`velox-common/src/test_support/mocks.rs` | 模拟 `/api/v1/registry/watch`（挂起/推送/超时 200、`healthy: false` 实例、`metadata.weight`、`set_unavailable` 503） |
| `MockUpstreamServer` | 已有：`velox-common/src/test_support/mocks.rs` | 可控 200/500/502/503/400、请求计数、慢响应（门闩挂起模拟 `in-flight`）、SSE 流式响应 |
| `MemoryLogSink` / `capture_logs_async` | 已有：`velox-common/src/test_support/mod.rs` | 零磁盘副作用断言熔断切换、摘除恢复、watch 降级、人工 `/reset` 日志 |
| `MockClock` | 新增：`velox-mesh/src/protection/mod.rs`（测试缝） | 确定性推进单调时钟，驱动滑动窗口、冷却期、摘除到期与令牌补充 |
| `Discovery::set_instance_weights` | 新增（`#[doc(hidden)]`）：`velox-mesh/src/discovery.rs` | 集成测试直接注入权重，无需改变 `Endpoint` 公开字段 |

---

## 3. 用例详表（FC-1 ~ FC-8）

### 3.1 FC-1 服务级限流（AC-1）

| TC | 用例名称 | AC | 类型 | 前置 | 操作步骤 | 期望结果 | 优先级 |
|----|----------|----|------|------|----------|----------|--------|
| TC-1.1 | QPS 令牌桶精确限流与恢复 | AC-1 | 单测 | `MockClock`、`qps=10, burst=10` | ① 同刻连续申请 12 次；② `MockClock::advance(500ms)` 再申请 6 次 | ① 前 10 次放行，第 11/12 次拒绝（`retry_after_secs >= 1`）；② 推进 500ms 后精确补充 5 个令牌，5 次放行、第 6 次拒绝 | P0 |
| TC-1.2 | HTTP 429 契约与上游零请求 | AC-1 | 隔离 E2E | 服务启用 `qps=2, burst=2`，挂载 `MockUpstreamServer` | 连续发 4 次 `GET /proxy/svc/ping` | 前 2 次 200；后 2 次返回 `429`、`{"code": "rate_limited", "message": ...}` 与 `Retry-After` 头；假上游请求计数严格为 2 | P0 |
| TC-1.3 | 最大并发限流与正常归还 | AC-1 | 隔离 E2E | 服务启用 `max_concurrent=2`，上游为可阻塞门闩响应 | 并发发 3 个请求：2 个被上游门闩阻塞在途，发第 3 个；随后放行前 2 个并再发第 4 个 | 第 3 个立即 `429 rate_limited`；前 2 个完成后，管理面 `inflight == 0`，第 4 个成功 200 | P0 |
| TC-1.4 | 流式请求并发许可随流结束/断连归还 | AC-1 / NFR-1 | 隔离 E2E | 服务启用 `max_concurrent=1`，SSE 分段流式上游 | ① 发起 SSE 请求收到首帧但流未结束时，发第 2 个请求；② 客户端主动取消/断开第 1 个流后，发第 3 个请求 | ① 第 2 个请求返回 `429 rate_limited`（许可未提前释放）；② 第 1 个流断开后许可确定性归还，第 3 个请求返回 200 | P1 |
| TC-1.5 | QPS 失败不泄漏并发许可 | AC-1 | 单测 | 同时开启 `max_concurrent=1` 与 `qps=1, burst=1` | 第 1 次拿满并立即归还；同刻发第 2 次触发 QPS 拒绝；推进 1s 发第 3 次 | 第 2 次被 QPS 拒绝时同步退还并发信号量，第 3 次成功放行而非被并发锁死 | P2 |

### 3.2 FC-2 服务级熔断器（AC-2）

| TC | 用例名称 | AC | 类型 | 前置 | 操作步骤 | 期望结果 | 优先级 |
|----|----------|----|------|------|----------|----------|--------|
| TC-2.1 | 熔断三态完整闭环（Closed→Open→HalfOpen→Closed） | AC-2 | 单测 | `MockClock`、`window=30s, min_req=10, threshold=0.5, open=30s, half_open_probes=2` | ① 注入 5 成功 + 5 失败；② 立刻再请求；③ 推进 30s 发 3 个并发请求；④ 前 2 个探针均成功 | ① 触发 `Open`；② 立即拒绝 `CircuitOpen`；③ 仅前 2 个放行 `HalfOpenProbe`，第 3 个被拒；④ 2 探针均成功后恢复 `Closed` 并清零窗口 | P0 |
| TC-2.2 | HalfOpen 探针失败重回 Open | AC-2 | 单测 | 处于 `HalfOpen`（`half_open_probes=2`） | 第 1 个探针成功、第 2 个探针失败 | 立即切回 `Open` 并重新开始 30s 冷却计时 | P0 |
| TC-2.3 | 失败归因口径（5xx/连接错计失败，4xx 与本地 429 不计） | AC-2 | 隔离 E2E | 服务启用熔断（`min_req=5, threshold=0.5`） | ① 上游连续返回 10 次 400/404；② 叠加限流触发 10 次 429；③ 上游改为返回 5 次 500 | ①② 期间熔断器始终保持 `Closed`；③ 5 次 500 后切为 `Open`，第 6 次返回 `503 circuit_open` 且假上游计数停在 5 | P0 |
| TC-2.4 | HalfOpen 探针被客户端取消不泄漏槽位 | AC-2 / 风险 4 | 单测 | 处于 `HalfOpen`（`half_open_probes=1`） | 拿到 `CbPermit::HalfOpenProbe` 后不调用 `record_outcome` 直接 `drop`；再发起新请求 | `Drop` 自动递减 `in_flight_probes`，新请求仍可正常获得探针，不永久卡死 | P1 |
| TC-2.5 | 滑动窗口过期自动衰减 | AC-2 | 单测 | `MockClock`、`window=10s, min_req=4, threshold=0.5` | t=0 注入 3 失败；推进 11s（旧桶全部过期）；t=11 注入 2 成功 | 旧失败桶不参与计算，样本仅 2 且失败率 0%，不误熔断 | P2 |

### 3.3 FC-3 实例级异常摘除（AC-3）

| TC | 用例名称 | AC | 类型 | 前置 | 操作步骤 | 期望结果 | 优先级 |
|----|----------|----|------|------|----------|----------|--------|
| TC-3.1 | 单故障实例摘除与健康实例分流 | AC-3 | 隔离 E2E | 3 实例 A/B/C，`consecutive_failures=3, base_ejection=30s`；A 返回 502，B/C 返回 200 | 连续发送足够请求使 A 连续失败 3 次，随后再发 10 次请求 | A 被摘除；后 10 次请求全部命中 B/C，假上游 A 计数不再增加；管理面 `ejected_instances` 包含 A | P0 |
| TC-3.2 | 指数退避摘除与探活恢复 | AC-3 | 单测 | `MockClock`、`consecutive=2, base=10s, max=35s` | ① 连续 2 败→第 1 次摘除；② 推进 10s 探活再连败 2 次→第 2 次摘除；③ 推进 20s 探活再连败 2 次→第 3 次摘除；④ 推进 35s 探活成功 | 摘除时长依次为 10s → 20s → 35s（受 `max_ejection_secs` 封顶）；第 ④ 步探活成功后 `ejection_count` 归零 | P1 |
| TC-3.3 | Panic 阈值兜底防止全摘 | AC-3 | 单测 + 隔离 E2E | 2 实例 A/B，`max_ejection_percent=50` | A 先被摘除；随后 B 也连续失败达阈值 | 触发 Panic 阈值保护，不出现候选列表为空导致的永久全拒；至少放行最快到期实例且输出 WARN 日志 | P0 |
| TC-3.4 | 离线实例状态随快照更新清理 | AC-3 / NFR-1 | 隔离 E2E | 实例 A 处于被摘除态 | Mock Registry 移除实例 A 并推送新快照 | `Discovery` 快照更新回调触发，A 从 `outlier` 表与管理面 `ejected_instances` 中消失，无内存残留 | P1 |

### 3.4 FC-4 安全重试与重试预算（AC-4）

| TC | 用例名称 | AC | 类型 | 前置 | 操作步骤 | 期望结果 | 优先级 |
|----|----------|----|------|------|----------|----------|--------|
| TC-4.1 | 幂等 GET 命中故障实例自动换实例成功 | AC-4 | 隔离 E2E | 2 实例：A 返回 503（或端口关闭），B 返回 200；启用 `max_retries=1` | 发起 `GET /proxy/svc/item`（首命中 A） | 自动排除 A 并重试 B，调用方最终收到 200，管理面 `retries_total == 1` | P0 |
| TC-4.2 | 非幂等 POST 绝不重试 | AC-4 | 隔离 E2E | 同 TC-4.1，默认 `retryable_methods=["GET","HEAD","OPTIONS"]` | 发起 `POST /proxy/svc/order`（首命中返回 503 的 A） | 不触发重试，直接返回 503，B 请求计数为 0，`retries_total == 0` | P0 |
| TC-4.3 | Streaming 请求严禁跨实例重试 | AC-4 / D5 | 隔离 E2E | 2 实例（A 立即返 503，B 正常 SSE），启用重试 | 发起带 `Accept: text/event-stream` 的 GET 请求（首命中 A） | 分类为 `Streaming`，不重试 B，直接透传错误且 `retries_total == 0` | P1 |
| TC-4.4 | 重试预算耗尽止损 | AC-4 | 单测 | `MockClock`、`budget_ratio=0.2, budget_min_concurrency=2` | 窗口内 10 次请求全失败并尝试重试 | 仅前 2 次允许重试（`max(10*0.2, 2)=2`），后续 8 次因预算耗尽不重试，`budget_exhausted_total == 8` | P1 |
| TC-4.5 | 重试不越界单请求总超时 | AC-4 | 隔离 E2E | `request_timeout_secs=1`，实例 A 延迟 950ms 后返 503，实例 B 延迟 500ms | 发起 `GET`（首命中 A） | 剩余预算不足以撑完无限重试，最终在总超时上界附近收敛失败，不翻倍拖长耗时 | P2 |
| TC-4.6 | 单实例 h3→h1 握手回退不消耗跨实例重试 | AC-4 / D5 | 隔离 E2E | 启用 `h1 + h3` 与 `max_retries=1`，单实例 h1-only 上游 | 发起 `GET` | 单实例内 h3 握手失败回退 h1 成功，管理面 `retries_total == 0` | P2 |

### 3.5 FC-5 负载均衡策略（AC-5）

| TC | 用例名称 | AC | 类型 | 前置 | 操作步骤 | 期望结果 | 优先级 |
|----|----------|----|------|------|----------|----------|--------|
| TC-5.1 | `least_connections` 避开慢节点 | AC-5 | 隔离 E2E | 2 实例 A/B，`strategy="least_connections"`；A 挂起 2 个慢请求未返回 | 发起 4 个新请求 | 4 个新请求全部路由至当前 `in-flight=0` 的实例 B；待 A 的慢请求释放后，新流量恢复均衡分配 | P0 |
| TC-5.2 | `weighted_round_robin` 平滑权重分发 | AC-5 | 单测 + 隔离 E2E | 2 实例 A(`weight=3`)、B(`weight=1`) | 连续选例 8 次（通过 Mock Registry `metadata.weight` 下发） | A 命中 6 次、B 命中 2 次，且序列平滑穿插（如 `A,A,B,A,A,A,B,A` 而非连续 6 次 A） | P1 |
| TC-5.3 | 非法或缺失 `metadata.weight` 兜底为 1 | AC-5 | 单测 | 实例 metadata 分别为缺失、`"0"`、`"-5"`、`"abc"`、`"999"` | 解析权重并执行 WRR | 全部安全回退默认权重 `1`，不 panic、不除零 | P2 |

### 3.6 FC-6 Registry Watch 发现与降级（AC-6）

| TC | 用例名称 | AC | 类型 | 前置 | 操作步骤 | 期望结果 | 优先级 |
|----|----------|----|------|------|----------|----------|--------|
| TC-6.1 | Watch 毫秒级感知实例下线与切换 | AC-6 | 隔离 E2E | `velox-mesh` 以默认 `discovery_mode="watch"` 连 `MockRegistryServer`，初态仅 V1 | ① 转发确认命中 V1；② Mock Registry 切流为 V2（推进 index）；③ 500ms 内发起转发 | 无需等待 5s 轮询，500ms 内流量切至 V2；`/api/v1/mesh/status` 显示 `discovery_mode="watch"`, `watch_state="connected"`, `watch_index` 递增 | P0 |
| TC-6.2 | Watch 过滤 `healthy: false` 实例 | AC-6 / 风险 2 | 隔离 E2E | Mock Registry 推送同服务 2 实例：A(`healthy=true`)、B(`healthy=false`) | 连续转发 6 次 | 全部命中 A，B 计数恒为 0；`/api/v1/mesh/routes` 仅列 A | P0 |
| TC-6.3 | Watch 超时空转不覆盖快照、不误降级 | AC-6 | 隔离 E2E | `watch_timeout_secs=1`，Mock Registry 无变更 | 持续运行 2.5s（历经 2 次空转 200） | `watch_state` 始终为 `"connected"`，既有快照与转发零中断 | P1 |
| TC-6.4 | Watch 断连只读降级与退避重连追平 | AC-6 | 隔离 E2E | 初态连 V1；`backoff_base_ms=100, max_ms=400` | ① Mock Registry 注入 503 不可用；② 转发并查 `/status`；③ 解除 503 并切流 V2 | ①② 数据面仍正常命中 V1，`/status` 为 `watch_state="degraded"`，内存日志捕获 WARN；③ 恢复后自动重连追平 V2，`watch_state` 回 `"connected"` | P0 |
| TC-6.5 | `discovery_mode="poll"` 逃生门兼容 | AC-6 | 隔离 E2E | 配置 `discovery_mode="poll", poll_secs=1` | 启动并查 `/status` 与动态切流 | `/status` 显示 `discovery_mode="poll", watch_state="polling"`，按既有 poll 路径刷新 | P1 |
| TC-6.6 | 挂起 Watch 优雅关停无阻塞 | AC-6 / NFR-1 | 隔离 E2E | 真实 binary 子进程或进程内任务正挂起于 `watch_timeout_secs=30` | 发送 `SIGINT` / 触发 `shutdown_tx` | 1s 内干净退出（退出码 0），不等待 30s 长轮询超时 | P1 |

### 3.7 FC-7 配置解析、按服务覆写与 fail-fast（AC-7）

| TC | 用例名称 | AC | 类型 | 前置 | 操作步骤 | 期望结果 | 优先级 |
|----|----------|----|------|------|----------|----------|--------|
| TC-7.1 | 零配置默认值向后兼容 | AC-7 | 单测 | `Config::load(None)` | 检查全部新配置节 | `discovery_mode=Watch`、`lb=RoundRobin`、四项保护默认全部 `enabled=false` | P0 |
| TC-7.2 | 按服务覆写继承合并与 ENV 覆盖 | AC-7 | 单测 | TOML 设 `[protection.default]` 与 `[protection.services.svc-a]` + `VELOX_MESH__*` 环境变量 | 解析配置并 `ProtectionManager::resolve` | `svc-a` 仅覆写显式字段、其余继承 `default`；其他服务沿用 `default`；环境变量优先级高于 TOML | P1 |
| TC-7.3 | 非法配置项启动期 fail-fast | AC-7 | 单测 + 子进程 | 逐一构造越界配置：`watch_timeout_secs=0/301`、`failure_rate_threshold=0.0/1.5`、`max_ejection_percent=101`、`rate_limit.enabled=true` 且 `qps=0, max_concurrent=0`、`max_ejection_secs < base_ejection_secs`、非法 LB 策略/HTTP method | 执行 `Config::load` 及子进程启动 | 全部 fail-fast 拒绝启动，错误消息精确包含字段名与实际值 | P1 |

### 3.8 FC-8 管理面观测、复位逃生门与零回归（AC-8 / AC-9）

| TC | 用例名称 | AC | 类型 | 前置 | 操作步骤 | 期望结果 | 优先级 |
|----|----------|----|------|------|----------|----------|--------|
| TC-8.1 | `GET /api/v1/mesh/protection` 态势准确呈现 | AC-8 | 隔离 E2E | 服务触发限流、重试、熔断与实例摘除 | 调用 `GET :8101/api/v1/mesh/protection` | 200 JSON，全字段 snake_case，`state`/`window_requests`/`rejected_total`/`retries_total`/`ejected_instances` 与实测一致 | P0 |
| TC-8.2 | `POST /api/v1/mesh/protection/{service}/reset` 应急复位 | AC-8 | 隔离 E2E | 服务处于 `Open` 熔断态且含摘除实例 | ① 调 `POST /api/v1/mesh/protection/svc/reset`；② 再次转发正常上游；③ 对不存在服务调 `reset` | ① 返回 200 + `circuit_reset=true` + 清除数量，内存日志记 WARN；② 转发立刻恢复 200；③ 未知服务幂等返回 200 `existed=false` | P0 |
| TC-8.3 | 001 探测与保护链完全正交（零副作用） | AC-9 | 隔离 E2E | 服务处于 `Open` 熔断态且限流已满（`qps=1` 已耗尽） | 发送 `GET /proxy/svc/ping` 携带 `X-Velox-Trace-Probe: 1` | 仍返回 200 JSON 探测报告（`result=ok`），不被 429/503 拦截、不推进 LB 游标、不改变保护计数器、上游零请求 | P0 |
| TC-8.4 | 全量回归（既有单测 + 隔离 E2E + System E2E） | AC-9 | 全量 | 默认配置 | 执行 `cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo build --workspace`、`cargo test --workspace`、`bash velox-demo/scripts/acceptance.sh` | 全部绿灯，001（11 例）/ 002 / 004 隔离 E2E / acceptance.sh（41 ok）零回归 | P0 |

---

## 4. AC 覆盖追踪矩阵

| AC | 对应需求 | 覆盖用例 | 验证层级 |
|----|----------|----------|----------|
| AC-1 | FR-1 服务级限流 | TC-1.1 ~ TC-1.5 | 单测 + 隔离 E2E |
| AC-2 | FR-2 服务级熔断 | TC-2.1 ~ TC-2.5 | 单测 + 隔离 E2E |
| AC-3 | FR-3 异常实例摘除与 Panic 兜底 | TC-3.1 ~ TC-3.4 | 单测 + 隔离 E2E |
| AC-4 | FR-4 安全重试与重试预算 | TC-4.1 ~ TC-4.6 | 单测 + 隔离 E2E |
| AC-5 | FR-5 负载均衡策略 | TC-5.1 ~ TC-5.3 | 单测 + 隔离 E2E |
| AC-6 | FR-6 Registry Watch 发现与降级 | TC-6.1 ~ TC-6.6 | 隔离 E2E + 子进程 |
| AC-7 | FR-7 配置默认与 fail-fast | TC-7.1 ~ TC-7.3 | 单测 + 子进程 |
| AC-8 | FR-8 管理面态势与复位 | TC-8.1 ~ TC-8.2 | 隔离 E2E |
| AC-9 | FR-9 零回归与探测正交 | TC-8.3 ~ TC-8.4 | 隔离 E2E + System E2E |

---

## 5. 执行命令（一律在仓库根执行）

```bash
# 1. 仅跑 velox-mesh 单测与保护/隔离 E2E（开发期快速反馈）
cargo test -p velox-mesh --lib
cargo test -p velox-mesh --test protection
cargo test -p velox-mesh --test e2e_isolated

# 2. 交付前四条 CI 硬门槛（必绿）
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo build --workspace
cargo test --workspace

# 3. 跨子系统真实联调 System E2E（验证默认 watch 发现与全链路零回归）
bash velox-demo/scripts/acceptance.sh
```
