# velox-client 跨语言语义规格（semantic-spec）

> **冻结**：GATE2（`velox-mono/docs/specs/003-velox-client/02-architecture-review.md` 引用）；**版本 v1.0**；变更须走需求流并递增版本。
> 本文为 02-architecture.md §4.2 / §4.3.3 / §4.3.4 / §4.3.5 / §4.3.6 / §4.3.7 / §4.3.8 / §6.4 / §4.4 的冻结转录（GATE2 裁决：只转录结论，不带自问句；TS index 2^53 注记按 N4 补强）。五语言 README 一律链接本文件。
> SDK = 进程内库（无进程、无端口、无新部署单元）；封装对象 = 三件套既有 `/api/v1/` HTTP+JSON 契约；服务端零改造。

---

## 1. 客户端设置与地址解析（02 §4.2 冻结口径）

### 1.1 设置表

| 设置项 | 类型 | 默认值 | 覆盖通道 | 校验规则（构造期拒绝→InvalidParameter） |
|---|---|---|---|---|
| registry_endpoint | URL | `http://127.0.0.1:8300` | 构造参数 > 环境变量 `VELOX_CLIENT__REGISTRY_ENDPOINT` > 默认 | 非法 URL 拒绝 |
| config_endpoint | URL | `http://127.0.0.1:8200` | 同上（`VELOX_CLIENT__CONFIG_ENDPOINT`） | 同上 |
| mesh_endpoint | URL | `http://127.0.0.1:8100` | 同上（`VELOX_CLIENT__MESH_ENDPOINT`） | 同上 |
| heartbeat_ttl_secs | u64 | 30（对齐 registry `heartbeat_ttl_secs` 缺省） | 构造参数 | ≥1 |
| heartbeat_interval_secs | u64 | heartbeat_ttl_secs/3（30→10） | 构造参数 | 1 ≤ x < ttl |
| request_timeout_ms | u64 | 5000（常规请求；watch 单独计） | 构造参数 | ≥1 |
| watch_timeout_secs | u64 | 30 | 构造参数 | 1 ≤ x ≤ 300 |
| watch_request_margin_ms | u64 | 5000（watch HTTP 超时 = watch_timeout_secs*1000 + margin） | 构造参数 | ≥0 |
| retry（读操作） | 策略 | max_attempts=5, base_delay_ms=500, max_delay_ms=8000, jitter=full | 构造参数 | max_attempts ≥1 |
| retry（写操作 register/deregister） | 策略 | **max_attempts=1**（立即明确错误，不挂死） | 构造参数可调大 | — |
| retry（mesh 调用） | 策略 | **max_attempts=1**（代理业务调用不自动重试，避免副作用重复） | 构造参数可调大 | — |
| snapshot_cache | 枚举 | Disabled / Enabled{ refresh_interval_secs?, max_staleness_secs=30 } | 构造参数 | refresh_interval ≥1（启用后台刷新时） |
| config_poll_interval_ms | u64 | 30000 | 构造参数 / poll 调用参数 | >0（≤0 构造期拒绝） |
| default_headers | 键值 | 空 | 构造参数 | — |
| header_injector | 扩展点 | 无 | 构造参数 / setter | — |
| logger | 钩子 | no-op | 构造参数 / setter | — |

### 1.2 地址解析优先级（冻结）

**构造参数 > 环境变量 > 默认值**（三地址同口径；构造参数与环境变量并存时构造参数优先）。

### 1.3 心跳间隔语义（冻结）

默认 = heartbeat_ttl_secs/3（30s TTL → 10s）；业务显式覆盖时以业务值为准（校验规则 1 ≤ x < ttl）。

---

## 2. 错误模型与重试分类（02 §4.3.3 冻结口径）

### 2.1 错误类别（六类，全语言对应）

| 类别 | 含义 | 稳定 code |
|---|---|---|
| Api | 服务端契约错误 | 透传服务端稳定 code（如 `instance_not_found` / `service_not_found` / `too_many_requests` / `config_not_found` / `invalid_namespace` / `invalid_parameter` / `persist_failed` / `storage_internal_error`） |
| UnknownResponse | 非 JSON 响应或缺失 code 字段 | 无（保留 HTTP 状态码） |
| Transport | 连接拒绝 / 超时 / DNS 失败 | 无（含端点） |
| InvalidParameter | 构造期/调用期参数校验失败 | 无（含参数名与原因） |
| NoSnapshot | 启用缓存但快照为空时的降级读 | 无（含端点） |
| Closed | 客户端已 close 后再调用 | 无 |

### 2.2 重试分类（冻结，可重试判定函数口径）

| 错误 | 可重试 | 说明 |
|---|---|---|
| Transport（ConnectionRefused / Timeout / DnsFailure） | ✓ | 网络瞬态；写操作默认不重试（max_attempts=1） |
| Api 且 status 5xx（含 persist_failed / storage_internal_error） | ✓ | 服务端瞬态 |
| Api 且 code=too_many_requests（429） | ✓ | config 限流退避消化 |
| Api 其余 4xx（instance_not_found / service_not_found / config_not_found / invalid_namespace / invalid_parameter） | ✗ | 业务性错误，立即返回业务 |
| UnknownResponse | ✗ | 快速失败，保留 HTTP 状态码 |
| InvalidParameter / NoSnapshot / Closed | ✗ | 本地错误 |

### 2.3 退避算法（冻结）

`delay_n = min(max_delay_ms, base_delay_ms × 2^(n-1))`，full jitter 取 `[delay/2, delay]` 均匀随机；jitter 可关（`jitter=off`，供时序断言测试）。默认参数：base=500ms、max=8000ms、读操作 max_attempts=5。

### 2.4 错误解析规则（冻结）

非 2xx 响应：尝试按 `{"code","message"}` JSON 解析 → 成功则 Api（code 透传）；失败（上游非 velox 契约）→ UnknownResponse（保留 HTTP 状态码，不崩溃）。`message` 透传服务端原文，**不本地化**。

---

## 3. 生命周期口径（02 §4.3.4 冻结；TC-06 留白冻结）

1. **deregister 幂等**：SDK 侧已注销的 handle 直接返回 `AlreadyDeregistered`（不发请求）；服务端 404 `instance_not_found` 亦映射为 `AlreadyDeregistered`。
2. **重复 register**：每次 `register()` 向服务端创建**新实例**（新 UUID，服务端语义），SDK 不覆盖、不报错；文档明示「业务应避免重复 register」。
3. **心跳调度**：register 成功 → SDK 派生 1 个心跳后台任务（间隔默认 ttl/3）；失败（可重试）→ **快速重试模式**：重试间隔按退避策略但**不超过正常心跳间隔**（保证每个 TTL 窗口内至少 2 次尝试）；失败（404 instance_not_found）→ 任务**停止**并发 E3 终态，业务须重新 register。
4. **心跳启停句柄**：pause()/resume()/set_interval()（set_interval 立即生效于下一轮）。
5. **退出兜底（尽力而为自动注销）**：显式 `deregister()` 是主 API；各语言惯用钩子（Rust Drop / Java shutdown hook / Python atexit / TS·Go 进程信号钩子）作兜底——限时触发、结果仅记事件、不阻塞退出、不保证成功；未注销退出最终由 registry TTL 剔除兜底。
6. **close()**：停所有后台任务（心跳/watch/poll/缓存刷新），幂等，有界等待任务结束（Rust 5s）；close 后 API 调用返回 Closed。

---

## 4. watch 会话口径（02 §4.3.5 冻结；TC-09④ 留白冻结）

会话状态机（全语言一致）：
1. 首轮 index 缺省（None）→ 服务端立即返回快照（index=i₀）→ 回调；
2. 循环发 `?index=i&timeout_secs=t`（t = watch_timeout_secs，∈[1,300]）；**请求 timeout_secs >300 一律钳制为 300 后发出（原值不发往服务端）**；
3. 响应到达 → **以响应内 index 纠正本地游标**（i = resp.index）；**空转（200 无变化）不回调**；**index 变化才回调**（`resp.index != last_notified_index` 时回调）；
4. 长轮询挂起超时 200 空转 → 不回调，回到步骤 2；
5. Transport 失败 → 按退避重试重建会话（E8 事件），**从最后已知 index 恢复**（服务端 index 不等即立即返回纠正，无窗口丢失）；
6. `stop()` / client.close() → 任务退出。

补充：HTTP 读超时 = watch_timeout_secs + watch_request_margin_ms（长轮询挂起不被客户端超时截断）。

**index 类型跨语言映射**：Rust u64 / Go uint64 / Java long / TS number / Python int；UUID 一律字符串形态对外。**TS 侧拒绝 >2^53 的 index（构造期/解析期，Number 精度安全域）**；Java long 与 Rust/Go u64 上界差异由各语言类型域约束，非法 index（负数）构造期拒绝。

---

## 5. 配置读取与轮询口径（02 §4.3.6 冻结）

1. `get_config(namespace)`（整读）/ `get_config_key(namespace, key)`（单键）：GET 封装；429 `too_many_requests` → 可重试退避消化（默认 5 次后返回最后一个错误，不无限重试）；404 `config_not_found` → 透传 `Api{code:"config_not_found"}`（服务端实际稳定 code，非示意名）。
2. 轮询 helper `config_poll(ns, interval)`：返回可 stop 的句柄；间隔 >0 校验（非法值构造期拒绝）；触发时显式拉取整读 ns，值与上次不同（JSON 相等比较）→ 回调；**首次立即回调一次**（便于业务初始化）。**不依赖任何服务端 watch 能力**。

---

## 6. mesh 调用口径（02 §4.3.7 冻结）

1. URL = `{mesh_endpoint}/proxy/{service}` +（path 非空时）`/{path}`；默认地址 `http://127.0.0.1:8100`（地址解析同 §1.2）。
2. 非 2xx 解析：按 §2.4 规则（velox 契约 → Api 含稳定 code；否则 UnknownResponse 保留状态码）。
3. 默认 max_attempts=1（代理业务调用不自动重试，避免副作用重复）；SDK **不实现**负载均衡/熔断/编排。

---

## 7. header 注入点与可观测性（02 §4.3.8 冻结）

### 7.1 注入点

- 统一 header 注入点作用于**全部出站请求**（Registry / Config / Mesh 三类 target 单一出口覆盖）；默认不注入任何头。
- 注入上下文含 target（Registry/Config/Mesh）与操作标识。

### 7.2 事件清单 E1–E8（冻结）

| 事件 | 含义 |
|---|---|
| E1 RegisterOk | 注册成功 |
| E2 RegisterFailed | 注册失败（含 code） |
| E3 HeartbeatFailedBackoff | 心跳失败进入退避（含连续失败次数；404 剔除终态亦记） |
| E4 DegradedRead | 只读降级命中快照 |
| E5 WriteFailFast | 写操作快速失败 |
| E6 ResumedRenewal | 控制面恢复续约成功 |
| E7 AutoDeregisterTriggered | 自动注销兜底触发（含结果） |
| E8 WatchReconnect | watch 断线重建 |

### 7.3 日志红线（NFR-7 冻结）

SDK 日志与错误信息**不得记录** Authorization / Cookie / Set-Cookie 等鉴权头与凭据类内容；header 名允许记录，值一律脱敏。

---

## 8. 降级语义（02 §4.3.9 冻结；五项口径之④）

状态机（每端点 registry/config 独立；与 mesh 既有口径一致，SDK 不引入新的一致性域）：

1. **只读路径（启用缓存）**：age ≤ max_staleness_secs（默认 30）→ 服务缓存快照（degraded=false）；age > staleness → 先试 live 拉取（成功则更新缓存）；live 失败且有缓存 → 返回降级标识快照（degraded=true）+ E4；无缓存 → 明确 NoSnapshot 错误。
2. **只读路径（未启用缓存）**：直连 live，失败按重试策略后返回错误（无降级语义）。
3. **写路径（register/heartbeat/deregister）**：Transport 失败 → 立即明确错误（E5；默认 max_attempts=1 不挂死）；心跳任务后台按退避持续重试；控制面恢复（任一次成功）→ E6 续约恢复、降级标识清除。

---

## 9. 五项语义口径总表（02 §6.4 冻结）

1. **心跳调度** = TTL/3 默认、失败快速重试（间隔 ≤ 正常间隔）、404 即停任务；
2. **退避** = 指数 base 500ms / max 8s / full jitter / 读 5 次-写与 mesh 1 次（可配）；
3. **可重试错误类别** = Transport + 5xx + 429（其余不重试）；
4. **降级** = 缓存只读降级带标识 + 写快速失败 + 后台退避续约 + NoSnapshot 明确错误；
5. **错误解析** = 稳定 code 透传 + 非 JSON/缺 code 归一 UnknownResponse 保留状态码 + message 不本地化。

---

## 10. 跨语言一致断言场景清单 S1–S11（02 §6.4 冻结）

| 场景 | 断言要点 | AC/TC 对照 |
|---|---|---|
| S1 生命周期 | register 可见 → ≥2 心跳周期（间隔≈ttl/3）→ graceful deregister 无残留 | AC-2①②③ / TC-02/03/04 |
| S2 心跳容错 | 连续 3 次心跳失败 → 恢复 → 不被 TTL 误剔、续约成功 | AC-2④⑤ / TC-05 |
| S3 发现过滤 | 2 服务 3 实例（1 不健康）→ 列表/healthy 过滤正确 | AC-3①② / TC-07 |
| S4 快照缓存 | 二次读取命中快照 + 显式刷新生效 + 降级读带标识 | AC-3③ / TC-08 |
| S5 watch 四分支 | 挂起空转/及时变更/index 纠正/钳制 ≤300 | AC-4 / TC-09 |
| S6 配置读取 | ns 整读+单键一致；429 退避消化不抛业务；poll 间隔可配触发 | AC-5 / TC-11/12/13 |
| S7 mesh 调用 | 服务名调用 2xx；非 2xx 结构化错误含稳定 code；地址默认/覆盖/优先级 | AC-6 / TC-15/16/17 |
| S8 错误归一 | 4 稳定 code 透传可分支 + 非 JSON/缺 code → UnknownResponse 保留状态码 | AC-7 / TC-19 |
| S9 注入点 | 注入 header 出现在全部出站请求；默认零注入 | AC-8 / TC-20 |
| S10 控制面故障 | 停 30s：只读快照降级/写快速失败/恢复续约/无崩溃死锁泄漏 | AC-9 / TC-21 |
| S11 幂等与边界 | 重复 deregister 幂等；重复 register 新实例；退出兜底 | AC-15/§5.7 / TC-06 |

---

## 11. 语言基线、依赖与并发模型（02 §4.4 冻结）

| 语言 | 基线 | HTTP | JSON | 运行时依赖 | 测试框架 | 并发/退出模型 |
|---|---|---|---|---|---|---|
| Rust | MSRV 1.80（兼容下限）/ stable 工具链（构建） | reqwest 0.12（workspace） | serde_json | **0 新增** | cargo test | tokio 任务 + watch channel 优雅退出 |
| Go | 1.22+ | net/http（标准库） | encoding/json（标准库） | **0** | go test（testing） | goroutine + context.Context |
| Java | 17+ | java.net.http.HttpClient（JDK） | com.fasterxml.jackson.core:jackson-databind 2.x | **1**（Jackson） | JUnit 5（test scope） | 守护线程 + ExecutorService.shutdown |
| TypeScript | Node.js 18+ | fetch（全局，Node 18+） | JSON.parse/stringify | **0** | node:test（标准库）+ tsc 编译 | 单线程事件循环（setTimeout/AbortController，长轮询 fetch 用 AbortSignal.timeout） |
| Python | 3.10+ | httpx | json（标准库）+ httpx 内置 JSON | **1**（httpx） | pytest | threading 守护线程（同步主 API，v0.x 不提供 async 变体——形态差异允许，行为一致） |

全部实现「优雅退出通道」等价语义（close/stop/Context 取消 → 任务 join、线程数回落基线）。API 形态差异仅限语言惯用（同步/异步模型、类型系统习惯、包管理器），**行为一致是硬约束**。

---

## 12. 兼容矩阵（初版，Q9 口径）

| SDK 版本 | velox 核心版本 | 契约准绳 |
|---|---|---|
| velox-client 0.1.x（五语） | velox `/api/v1@v0.2` | registry v0.2 watch 契约（index 相等挂起/响应内 index 纠正/timeout 缺省 30 上限 300）+ config 限流契约（429 `too_many_requests`）+ 稳定错误码全集（`instance_not_found` / `service_not_found` / `persist_failed` / `invalid_parameter` / `too_many_requests` / `config_not_found` / `invalid_namespace` / `storage_internal_error`） |

各语言独立 semver；矩阵以 `/api/v1/` 契约与稳定错误码为准绳，随每次核心契约变更评审。
