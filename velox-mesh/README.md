# velox-mesh —— 服务网关

宿主机级数据面网关（**per-host sidecar daemon**）：一台宿主机一个 mesh 进程，为该机上全部业务容器提供统一的出口代理与服务发现接入。**禁止打进业务容器镜像。**

架构定位与部署模型详见 [velox-mono/docs/subsystems.md](../velox-mono/docs/subsystems.md)。

## 部署模型

```
┌────────────── 宿主机 ──────────────┐
│  ┌──────────┐  ┌──────────┐        │
│  │ 容器 svcA │  │ 容器 svcB │  ...  │
│  └────┬─────┘  └────┬─────┘        │
│       └──────┬──────┘              │
│        localhost:8100               │
│      ┌──────▼───────┐               │
│      │  velox-mesh  │──► registry   │
│      │ (host daemon)│──► config     │
│      └──────────────┘               │
└─────────────────────────────────────┘
```

- systemd 部署建议：`Restart=always`（mesh 崩溃由 systemd 拉起）；
- 业务容器通过 `localhost:8100`（host 网络或端口映射）接入。

## 快速开始

```bash
cargo run -p velox-mesh                          # 默认：数据面 :8100，管理面 :8101
cargo run -p velox-mesh -- config/velox-mesh.toml
```

## API（v0.1）

数据面（`:8100`）：

```
GET   /healthz                      # 健康检查
ANY   /proxy/{service}[/...]        # 反向代理到目标服务的健康实例（轮询负载均衡）
```

管理面（`:8101`，仅本机访问）：

```
GET   /healthz                      # 健康检查
GET   /api/v1/mesh/routes           # 当前服务快照
GET   /api/v1/mesh/status           # 运行状态（uptime / 快照年龄 / 实例数）
```

转发示例（目标服务 `demo` 已注册到 velox-registry）：

```bash
curl localhost:8100/proxy/demo/api/v1/ping
```

## 调用链路探测（trace staining）

对数据面 `/proxy/{service}[/...]` 请求携带探测标记头即进入**探测模式**：mesh 完整模拟
一次真实调用的链路决策（路由匹配 → 服务发现 → 负载均衡 → 目标 URL 构造），**不向上游
发送任何真实业务请求**，并以 HTTP 200 + JSON 报告返回结论；链路每一步打印一条带固定
关键字与 `probe_id` 的 INFO 日志，可 grep 还原完整链路。

### 触发方式

```
curl -H "X-Velox-Trace-Probe: 1" localhost:8100/proxy/demo/api/v1/ping
```

- 仅头值**精确等于 `1`** 触发；头缺失、为 `0` 或其他任意值 → 完全按既有普通转发语义
  处理（行为零变化，该头会随既有转发透传上游——属既有透传行为范畴，此头仅对 mesh 有意义）。
- 探测结果恒为 `200 + JSON 报告`（异常链路也是 200，结论在 `result` 字段，不产生 5xx）；
  探测是只读模拟，不推进负载均衡轮询游标、不改共享状态、不调用 registry/config 控制面。

### 报告结构（v0.x，字段只增不删）

```json
{
  "probe_id": "0b9e…",            // 本次探测唯一 id（uuid v4），日志串联键
  "result": "ok",                  // ok | no_such_service | no_healthy_instance
  "snapshot_age_secs": 3,          // 所用快照年龄（秒）；null = 快照从未成功拉取
  "request": {
    "method": "GET",
    "path": "/proxy/demo/api/v1/ping",
    "query": "a=1",                // 原样呈现（内网调试定位）
    "forwarded_header_names": ["accept"]   // 将被转发的头名（过滤 hop-by-hop；只记名永不记值）
  },
  "steps": [                       // 成功 4 步；异常 2 步（终止于服务发现步）
    { "step": "route_match", "service": "demo", "method": "GET", "sub_path": "/api/v1/ping" },
    { "step": "service_discovery", "found": true, "healthy_instances": 1 },
    { "step": "load_balance", "strategy": "round_robin", "preview": true,
      "selected": { "instance_id": "…", "address": "10.0.0.1", "port": 9000 } },
    { "step": "target_url", "url": "http://10.0.0.1:9000/api/v1/ping?a=1" }
  ]
}
```

### 染色日志与 grep 手册

链路每步一条 INFO 事件（成功 5 条：四步 + `probe_complete` 收束；异常 3 条），行文本以
**固定编译期常量 `[vx-probe]`** 开头，且每条带 `probe_id` 结构化字段。默认日志级别
`warn` 下这些 INFO 静默——此时**响应报告即完整结论**（双通道兜底）；需留日志证据时调级
（须重启）：

```bash
RUST_LOG=info cargo run -p velox-mesh        # 或 VELOX_MESH__LOG__LEVEL=info
```

检索（**务必 `grep -F` 固定串**：`[` 是正则元字符，不加 `-F` 会匹配任意含 v/x/p/r/o/b/e
字母的普通行）：

```bash
grep -F "[vx-probe]" logs/velox-mesh.log | grep -F "<probe_id>"   # 还原一次完整链路
```

### 敏感边界（内网调试定位）

- 探测报告暴露内部拓扑（实例地址/端口），敏感度与既有管理面 `GET /api/v1/mesh/routes` 相当；
  v1 不加鉴权；
- URL query 原样呈现——query 可能含 token 类敏感参数，排障时注意脱敏（脱敏能力范围外）；
- 请求头**只记名、永不记值**（authorization/cookie 类敏感头零值暴露）。

## 降级语义

- mesh 启动时不依赖 registry 可用（首拉失败仅告警，poller 持续重试）；
- registry 不可达期间使用**最后一次成功快照**继续转发（WARN 日志）；
- 目标服务无健康实例 → `404 {"code":"no_healthy_instance"}`；上游失败 → `502 {"code":"upstream_error"}`。

## 配置

| 项 | 默认值 | 环境变量覆盖 |
|----|--------|--------------|
| `server.inbound_addr` | `0.0.0.0:8100` | `VELOX_MESH__SERVER__INBOUND_ADDR` |
| `server.admin_addr` | `127.0.0.1:8101` | `VELOX_MESH__SERVER__ADMIN_ADDR` |
| `registry.endpoint` | `http://127.0.0.1:8300` | `VELOX_MESH__REGISTRY__ENDPOINT` |
| `log.dir` | `logs` | `VELOX_MESH__LOG__DIR` |
| `log.level` | `warn` | `VELOX_MESH__LOG__LEVEL`（严格语法；`RUST_LOG` 完整语法且优先级最高，调级须重启） |

> 日志（addlog）：进程自身写 `logs/velox-mesh.log` 并按大小轮转（含活跃共 3 份、单份 200 MiB 硬上限，归档 `.log.1/.log.2`）；默认 `warn` 静默 INFO（启动横幅），排障用 `RUST_LOG=info`。详见 [velox-mono/docs/adr/0002-log-rotation.md](../velox-mono/docs/adr/0002-log-rotation.md)。
| `registry.poll_secs` | `5` | `VELOX_MESH__REGISTRY__POLL_SECS` |
| `proxy.connect_timeout_secs` | `3` | `VELOX_MESH__PROXY__CONNECT_TIMEOUT_SECS` |
| `proxy.request_timeout_secs` | `30` | `VELOX_MESH__PROXY__REQUEST_TIMEOUT_SECS` |
