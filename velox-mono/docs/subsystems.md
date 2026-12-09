# velox 子系统定位

> 每个子系统的职责边界在此固化。**边界变更必须先改本文档并提交 ADR，再动代码。**

---

## velox-mono —— 项目统一入口

**定位**：知识中枢，非运行时组件。

- **做**：总体架构、子系统定位、开发规范、ADR 的唯一权威来源；
- **不做**：不包含可编译的 Rust crate，不放运行时配置。

---

## velox-mesh —— 服务网关

**定位**：宿主机级数据面网关（per-host sidecar daemon），为同宿主机全部业务容器提供统一的出口代理与服务发现接入。

### 职责边界

| 做 | 不做 |
|----|------|
| 入站 HTTP 反向代理（`/proxy/{service}/...`）：HTTP/1.1 常驻 + 明文 h2c（prior knowledge，h2 插件启用时逐连接协商）；入站 h1 终结属核心监听层，不随 h1 插件停用变化（ADR 0006/N5 口径） | 业务逻辑处理 |
| 基于 velox-registry 的服务发现与本地快照缓存（默认 `watch` 长轮询实时感知，保留 `poll` 逃生门，005 / ADR 0008） | 服务注册数据的管理（那是 registry 的事） |
| 负载均衡与元数据路由（005 / 010，ADR 0008 / 0013）：支持 `round_robin`、`least_connections`、`weighted_round_robin`，支持同区优先（`preferred_zone` + 跨区兜底回退）及请求头/声明式元数据灰度路由（支持 `velox-config` 热更新） | 跨宿主机的全局流量调度 |
| 流量韧性保护（005 / ADR 0008）与动态策略热同步（008 / ADR 0011）：单机进程内服务级限流（QPS 令牌桶 + 最大并发）、服务级三态熔断、实例级异常摘除（含 Panic 阈值兜底）与幂等安全重试（含重试预算）；默认全关闭零回归，支持本地 TOML 按服务覆盖或订阅 `velox-config` watch 无停机热更新（坏配置隔离、删除回退本地基线） | 跨宿主机分布式配额/熔断状态同步；协议插件集合中心化下发（留待后续演进） |
| 注册中心不可用时的只读降级 | 配置的存储与分发 |
| 管理 API：路由表/实例表/watch 状态查询、插件清单与启停、保护态势查询与人工复位逃生门（`:8101`，支持 `[auth]` API Token 鉴权，`/healthz` 豁免，009 / ADR 0012） | 跨宿主机的全局流量调度 |
| 协议插件化数据面（002，ADR 0006）：传输插件 h1/h2/h3（出站候选链 h3→h2→h1，h3 仅连接建立期失败回退 + 失败负缓存）+ 应用协议插件 A2A 1.0 / MCP 2026-07-28 透明代理（零语义增值、零协议 SDK）；编译期注册 + 运行时启停状态机，`[plugins]` 声明初始集合与版本校验，drain 窗口默认 30s，panic 隔离（failed 可见、不自动重载） | 协议语义层增值（任务编排/工具审计/prompt 审查）；velox-config 中心化插件下发（后置演进，需 ADR） |
| 响应体流式回吐（废除全量缓冲）：流式请求（gRPC/SSE 类）按空闲超时（默认 60s），普通请求维持总超时（默认 30s） | 请求体全双工透传（client-streaming，后置演进） |
| 调用链路探测（trace staining）：`X-Velox-Trace-Probe: 1` 头触发链路决策模拟（零上游真实请求），返回 JSON 探测报告 + `[vx-probe]` 染色日志；探测仅绑 h1 骨架（D-5），新协议路径上探测头按普通头透传 | 分布式追踪采集上报（仅本地染色日志与探测报告） |

### 部署模型（关键约束）

- 以**宿主机 daemon** 运行（systemd 单元 / 裸进程），**禁止**打进业务容器镜像；
- 一台宿主机 **一个** mesh 进程，服务该机上**全部**容器实例；
- 业务容器通过 `localhost:8100`（host 网络或端口映射）接入；
- 崩溃恢复交由 systemd `Restart=always`。

### API 概览（v0.1）

```
GET  /healthz                        # 数据面健康检查（:8100）
ANY  /proxy/{service}/*path          # 反向代理到目标服务健康实例
GET  /api/v1/mesh/routes             # 当前路由快照（:8101）
GET  /api/v1/mesh/status             # mesh 运行状态与 watch 发现态（:8101）
GET  /api/v1/mesh/plugins            # 已注册协议插件清单与状态（:8101，002）
POST /api/v1/mesh/plugins/{name}/enable   # 启用插件（:8101，002）
POST /api/v1/mesh/plugins/{name}/disable  # 停用插件（drain 排空，:8101，002）
GET  /api/v1/mesh/protection         # 服务级保护态势与摘除实例列表（:8101，005）
POST /api/v1/mesh/protection/{service}/reset # 人工复位熔断与摘除表逃生门（:8101，005）
GET  /metrics                        # Prometheus 0.0.4 运行指标（仅管理面 :8101，006 / ADR 0009）
```

### 关键配置

```toml
[server]
inbound_addr = "0.0.0.0:8100"   # 数据面监听
admin_addr   = "127.0.0.1:8101" # 管理 API 仅本机可访问

[registry]
endpoint              = "http://127.0.0.1:8300"
discovery_mode        = "watch" # "watch"（默认）| "poll"（005）
watch_timeout_secs    = 30      # 长轮询超时（1..=300）
watch_backoff_base_ms = 500
watch_backoff_max_ms  = 8000
poll_secs             = 5       # poll 模式快照刷新周期

[load_balancer]
strategy = "round_robin"        # round_robin | least_connections | weighted_round_robin（005）

# 流量韧性保护（005，ADR 0008）：默认全关闭零回归，可按 [protection.services.<name>] 覆写
[protection.default.rate_limit]
enabled = false
[protection.default.circuit_breaker]
enabled = false
[protection.default.outlier_detection]
enabled = false
[protection.default.retry]
enabled = false

[proxy]
connect_timeout_secs = 3
request_timeout_secs = 30
stream_idle_timeout_secs = 60   # 流式响应空闲超时（002）

# 协议插件（002）：初始启用集合默认 ["h1"]（零回归）；版本声明可选，失配启动 fail-fast
[plugins]
enabled = ["h1"]
drain_timeout_secs = 30
# [plugins.versions]
# h2 = "RFC 9113"

# 子系统日志（addlog）：进程内轮转，3 份 × 200 MiB；默认 warn
[log]
dir = "logs"   # VELOX_MESH__LOG__DIR 可覆盖
level = "warn" # VELOX_MESH__LOG__LEVEL / RUST_LOG 可覆盖（调级须重启）
```

### 演进路线

v0.1 轮询负载均衡 → v0.2 降级策略完善 + 005 流量韧性保护（限流/熔断/异常摘除/安全重试/最少连接/平滑加权/watch 发现，ADR 0008）→ v0.3 mTLS（TLS ALPN h2 随 mTLS 交付）、路由热更新、可观测性（metrics + traceparent）→ v0.4+ 灰度、协议插件后置演进（h3 连接池/0-RTT、服务级协议标签、velox-config 插件/策略下发——均见 ADR 0006/0008）。原「v0.4+ gRPC 代理」条目已由 002 多协议插件矩阵（h2 + A2A/MCP 透明代理）取代（Q9）。

---

## velox-config —— 配置中心

**定位**：服务治理配置与系统配置的**唯一权威存储**，提供写入、读取与（后续）变更监听。

### 职责边界

| 做 | 不做 |
|----|------|
| 配置的写入、读取、删除（namespace + key 二级结构） | 配置内容的校验规则（由消费方负责） |
| 落盘持久化（SQLite 单文件 `data/velox-config.db`，重启不丢） | 服务发现（那是 registry 的事） |
| 按 namespace 列举配置 | 加密存储（v0.3+ 规划） |
| 变更监听（长轮询 `watch`）、不可变版本历史与一键回滚（007 / ADR 0010）；可选 `[auth]` API Token 鉴权（默认保护写删面，支持 `protect_reads`，009 / ADR 0012） | 配置渲染/模板 |

### API 概览（v0.1）

```
GET    /healthz                                  # 健康检查（豁免并发限流）
GET    /metrics                                  # Prometheus 0.0.4 运行指标（豁免并发限流，006 / ADR 0009）
GET    /api/v1/config/{namespace}                # 列举 namespace 下全部配置
GET    /api/v1/config/{namespace}/{key}          # 读取单项配置
PUT    /api/v1/config/{namespace}/{key}          # 写入（body = JSON 值）
DELETE /api/v1/config/{namespace}/{key}          # 删除
GET    /api/v1/config/watch                      # 长轮询监听变更（?namespace=&revision=&timeout_secs=，豁免限流，007）
GET    /api/v1/config/{namespace}/{key}/history  # 查询版本历史（?limit=20，007）
POST   /api/v1/config/{namespace}/{key}/rollback # 一键回滚至指定 revision（body = {"revision": n}，007）
```

### 存储模型

- 逻辑结构：`namespace`（如 `velox-mesh`、`service-a`）→ `key`（如 `governance.toml`）→ JSON 值；
- 物理存储：SQLite 单文件 `data/velox-config.db`，KV 表 `config(namespace, key, value, updated_at)`，复合主键聚簇（`WITHOUT ROWID`），库文件即唯一真相；
- 读缓存：namespace 快照级 TTL 缓存（默认 300 秒，`cache.ttl_secs` 可配，0 表示禁用）；写操作即时驱逐缓存，读己之写不受影响；单实例部署下 TTL 只控制回源频率；
- 启动迁移：目录中的旧版 `{namespace}.json` 在首次启动时一次性导入，并改名 `{namespace}.json.migrated`。

### 关键配置

```toml
[server]
addr = "0.0.0.0:8200"
max_concurrent_requests = 10  # 单实例最大并发处理请求数

[storage]
data_dir = "./data"

# 子系统日志（addlog）：进程内轮转，3 份 × 200 MiB；默认 warn
[log]
dir = "logs"   # VELOX_CONFIG__LOG__DIR 可覆盖
level = "warn" # VELOX_CONFIG__LOG__LEVEL / RUST_LOG 可覆盖（调级须重启）
```

### 演进路线

v0.1 SQLite 存储 + TTL 读缓存 → v0.2 长轮询监听 + 版本号/etag（`updated_at` 列已预留）→ v0.3 加密项、审计日志 → v0.4+ 集群与备份。

---

## velox-registry —— 服务注册中心

**定位**：服务实例的**唯一事实来源**，管理服务注册、心跳续约、健康状态与生命周期。

### 职责边界

| 做 | 不做 |
|----|------|
| 实例注册 / 注销 / 心跳续约 | 流量转发（那是 mesh 的事） |
| 心跳 TTL 超时自动剔除（后台任务） | 配置存储 |
| 健康/全量实例查询，供 mesh 拉取快照 | 实例间调用链追踪 |
| 实例元数据（version、zone 等）存储与查询；可选 `[auth]` API Token 鉴权（默认保护写面，支持 `protect_reads`，009 / ADR 0012） | 复杂服务治理规则 |

### 生命周期状态机

```
              register
   ┌──────┐ ─────────► ┌──────────┐  heartbeat(TTL 内)  ┌──────────┐
   │ 不存在 │            │ HEALTHY  │ ──────────────────► │ HEALTHY  │
   └──────┘            └────┬─────┘                     └──────────┘
        ▲                   │ TTL 超时 / deregister          │ deregister
        │                   ▼                                ▼
        └───────────── ┌───────────┐ ◄──────────────── ┌──────┴───┐
                       │  剔除/移除 │                   │  REMOVED │
                       └───────────┘                   └──────────┘
```

### API 概览（v0.2，含 watch 长轮询）

```
GET    /healthz                                              # 健康检查
GET    /metrics                                              # Prometheus 0.0.4 运行指标（006 / ADR 0009）
POST   /api/v1/registry/services/{name}/instances            # 注册 → instance_id
PUT    /api/v1/registry/services/{name}/instances/{id}/heartbeat  # 心跳续约
PUT    /api/v1/registry/services/{name}/instances/{id}/status     # 切换实例状态（draining / healthy，无损摘流，010 / ADR 0013）
DELETE /api/v1/registry/services/{name}/instances/{id}       # 注销
GET    /api/v1/registry/services                             # 服务名列表
GET    /api/v1/registry/services/{name}/instances            # 实例列表（?healthy=true 过滤）
GET    /api/v1/registry/watch?index={n}&timeout_secs={t}     # watch 长轮询（v0.2）：index 相等挂起等变更/超时 200；
                                                              # 不等立即回快照并以响应内 index 纠正（缺省 30s、上限 300s）
```

### 关键配置

```toml
[server]
addr = "0.0.0.0:8300"

[registry]
heartbeat_ttl_secs   = 30   # 心跳超时阈值
sweep_interval_secs  = 5    # 后台剔除扫描周期

# 快照持久化（v0.2，默认开启；关闭为排障逃生门）：
# 注册/注销写穿（失败 500 persist_failed），心跳置脏、按周期合并刷盘；
# 启动接客前从 <data_dir>/registry/registry-state.json 恢复并按 TTL 丢弃超时实例
[persistence]
enabled             = true
data_dir            = "./data"
flush_interval_secs = 5    # 须 ≥1 且 < heartbeat_ttl_secs，否则启动 fail-fast

# 子系统日志（addlog）：进程内轮转，3 份 × 200 MiB；默认 warn
[log]
dir = "logs"   # VELOX_REGISTRY__LOG__DIR 可覆盖
level = "warn" # VELOX_REGISTRY__LOG__LEVEL / RUST_LOG 可覆盖（调级须重启）
```

### 演进路线

v0.1 内存注册表 + TTL 剔除 → v0.2 状态持久化、watch 推送 → v0.3 多节点仲裁（Raft）/ etcd 后端适配 → v0.4+ 多机房 zone 感知。

---

## velox-client —— 多语言客户端 SDK 集合

**定位**：多语言官方客户端库集合（Rust/Go/Java/TypeScript/Python），把「如何正确接入 velox」固化为库行为（注册生命周期/自动心跳/发现/watch/配置读取/mesh 调用/降级/错误解析）。**是库制品，不是常驻运行时服务**：无进程、无端口、无新部署单元，拓扑零变化。

### 职责边界

| 做 | 不做 |
|----|------|
| 封装三件套既有业务接入面（registry 写面+发现面+watch、config 读面、mesh 数据面 `/proxy`） | 三件套服务端任何改造 |
| 跨语言行为一致性（语义规格 + 一致断言 S1–S11） | mesh 管理面（:8101）与运维工具封装 |
| 各语言接入文档与最小示例 | 负载均衡/熔断/服务编排（mesh 已承担） |
| — | 鉴权/mTLS/多租户（仅留 header 注入点） |
| — | 公网发布链（v0.x 源码交付） |
| — | 五语言之外绑定与框架深度集成（后置演进） |

### 部署模型

业务进程内链接（crate / go module / jar / npm 包 / Python 包）；Rust 版 = workspace crate `velox-client`，其余四语 = 仓库根 `clients/{go,java,typescript,python}/` 源码交付。**无进程、无端口**，`scripts/run.sh status` 无新增常驻服务条目。

### API 概览（封装对象）

复用 velox-registry（注册/心跳/注销/发现/watch v0.2）、velox-config（namespace/key 读 + 限流 429）、velox-mesh（数据面 `/proxy/{service}`）既有契约；统一错误契约 `{"code","message"}` 透传稳定 code。权威口径：`velox-mono/docs/specs/003-velox-client/semantic-spec.md` 与 ADR 0007。

### 关键配置

SDK 无服务端配置；客户端设置项（地址/心跳间隔/退避/缓存）见语义规格设置表；默认值对齐三件套缺省（TTL 30s→心跳 10s；registry :8300 / config :8200 / mesh :8100）。

### 演进路线

v0.x：五语 SDK + demo 迁移锚点。后置演进：config 服务端 watch 落地后订阅 API 升级（另立需求流）、框架深度集成、公网发布链、鉴权（header 注入点已预留）。

---

## velox-demo —— 示例与验收环境

**定位**：提供可运行的示例业务服务（容器化）与端到端验收脚本，验证 mesh / registry / config 协同工作。已建成：`demo-provider` / `demo-consumer` 两个示例服务（注册 + 心跳 + 经 mesh 转发）、`docker-compose.yml` 一键拉起、`scripts/acceptance.sh` 端到端验收，详见 [velox-demo/README.md](../../velox-demo/README.md)。
