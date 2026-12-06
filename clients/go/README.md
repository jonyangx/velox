# velox-client Go SDK

velox 多语言客户端 SDK 的 Go 实现（参考实现：Rust `velox-client` crate）。
封装 velox 三件套既有 `/api/v1/` HTTP+JSON 业务接入面（服务端零改造）：
注册生命周期（内置心跳 TTL/3、退避、优雅注销）、服务发现（可选快照缓存降级）、
watch 长轮询订阅、配置读取与轮询、mesh 服务名便捷调用、统一错误契约与 header 注入点。

SDK 是进程内库：无进程、无端口、无新部署单元（拓扑零变化）。

> **跨语言行为一致性权威口径**：`velox-mono/docs/specs/003-velox-client/semantic-spec.md`（GATE2 冻结 v1.0）。
> 本 README 的行为描述均为该规格的引用，不一致时以规格为准。

## 定位与边界

- **做**：封装 registry（注册/心跳/注销/发现/watch）、config（namespace/key 读 + 429 退避）、mesh 数据面 `/proxy/{service}`；统一错误契约 `{"code","message"}` 稳定 code 透传。
- **不做**：三件套服务端改造；mesh 管理面（:8101）；负载均衡/熔断/服务编排（mesh 已承担）；鉴权/mTLS/多租户（仅留 header 注入点）；公网发布链。

## 安装（v0.x 源码引用，Q8 口径）

无发布链，源码交付。业务 `go.mod` 以 replace 指向本仓库：

```go
require github.com/velox-project/velox-client-go v0.1.0

replace github.com/velox-project/velox-client-go => <velox 仓库>/clients/go
```

基线：**Go 1.22+**；运行时依赖 **0**（仅标准库）。

## 快速开始

见 `examples/basic/main.go`（注册 → 观察 ≥1 心跳 → 经 mesh 调用 → graceful 注销）：

```go
client, err := velox.NewClient(
    velox.WithRegistryEndpoint("http://127.0.0.1:8300"),
)
handle, err := client.Register(ctx, velox.NewRegisterRequest("demo-consumer", "127.0.0.1", 9210))
defer func() { _, _ = client.Deregister(ctx, handle); client.Close() }()
```

## 设置（语义规格 §1.1 设置表）

地址解析优先级冻结：**构造参数 > 环境变量 > 默认值**（`VELOX_CLIENT__REGISTRY_ENDPOINT` / `VELOX_CLIENT__CONFIG_ENDPOINT` / `VELOX_CLIENT__MESH_ENDPOINT`）。

| 选项 | 默认 | 校验（构造期拒绝 → KindInvalidParameter） |
|---|---|---|
| WithRegistryEndpoint / WithConfigEndpoint / WithMeshEndpoint | 127.0.0.1:8300 / 8200 / 8100 | 合法 http(s) URL |
| WithHeartbeatTTLSecs | 30 | ≥1 |
| WithHeartbeatIntervalSecs | ttl/3 | 1 ≤ x < ttl |
| WithRequestTimeoutMs | 5000 | ≥1 |
| WithWatchTimeoutSecs | 30 | 1 ≤ x ≤ 300 |
| WithWatchRequestMarginMs | 5000 | ≥0 |
| WithRetryRead / WithRetryWrite / WithRetryMesh | 5 次 / 1 次 / 1 次（base 500ms、max 8s、full jitter） | MaxAttempts ≥1 |
| WithSnapshotCache | 禁用 | RefreshIntervalSecs 启用时 ≥1 |
| WithConfigPollIntervalMs | 30000 | >0 |
| WithDefaultHeader | 空 | — |

## 行为要点（均见语义规格）

- **心跳**：注册成功派生 1 个 goroutine，间隔默认 ttl/3；失败快速重试（间隔 ≤ 正常间隔）；404 `instance_not_found` → 任务停止（E3 终态），须重新 Register。`HeartbeatControl`：Pause/Resume/SetIntervalSecs。
- **注销幂等**：本地已注销或服务端 404 → `AlreadyDeregistered`（不发请求/映射）；重复 Register = 新实例（业务应避免）。
- **退出兜底**：Go 无 GC 终结器——`Close()` 停全部后台任务（有界 5s）并对仍注册实例做尽力而为兜底注销（限时 2s、结果仅记 E7、不保证成功）；业务信号钩子（SIGTERM → `Close()`）为惯用兜底，显式 `Deregister` 是主 API。未注销退出由 registry TTL 剔除兜底。
- **watch**：首轮缺省 index 立即快照 → 循环长轮询（timeout_secs >300 钳制 300 后发出）→ 响应内 index 纠正游标 → 空转不回调、index 变化才回调 → 失败按读退避重建（E8）并从最后 index 恢复。`WatchHandle.Stop()` / `Events()` 可选流。
- **配置**：429 `too_many_requests` 退避消化（默认 5 次）；`config_poll` 首次立即回调、JSON 相等比较、`Stop()` 退出；不依赖服务端 watch。
- **mesh**：URL = `{mesh}/proxy/{service}[/{path}]`；非 2xx 按 `{"code","message"}` 解析 → `KindApi`（稳定 code），否则 `KindUnknownResponse`（保留状态码）；默认不重试。
- **错误六类**：Api / UnknownResponse / Transport / InvalidParameter / NoSnapshot / Closed；`IsRetryable()` = Transport + 5xx + 429。
- **事件 E1–E8**：`SetLogger` 注入 `ClientLogger`；默认 no-op。日志红线：鉴权/凭据类 header 值一律脱敏（`RedactHeaderValue`）。

## 交付门槛（02-architecture §6.6 命令矩阵）

```bash
cd clients/go && go build ./... && go vet ./... && go test ./...
```

- 本机 go 工具链缺失（goenv shim 损坏）时由 `scripts/test.sh` 显式跳过并留痕（`CLIENT_GATE_SKIPPED lang=go reason=...`），不静默、不伪造通过。
- 补验命令：修复 goenv（`brew reinstall goenv && goenv rehash`）或直装 Go ≥1.22 使 `go version` 可用，然后 `cd clients/go && go build ./... && go vet ./... && go test ./...`。
- 本仓库开发期曾以 goenv 管理的 1.24.6 直连二进制（`~/.goenv/versions/1.24.6/bin/go`）完成构建/单测验证，与上述门槛命令等价。

## CONS/e2e（需核心三件套在跑）

```bash
bash clients/go/scripts/e2e.sh   # 三步编排：探测/起核心 → cons 测试 → 按需停核心
# 或手动：cd clients/go && go test -tags=cons ./test/cons/
```

## 目录

```text
clients/go/
├── go.mod                  # module github.com/velox-project/velox-client-go（占位名，Q8）
├── veloxclient/            # 包源码（client/settings/errors/retry/headers/logger/registry/discovery/watch/configcenter/mesh/snapshot）
├── test/unit/              # 单测（mock HTTP 服务，零网络依赖）
├── test/cons/              # cons 构建标签门控（-tags=cons，需核心）
├── examples/basic/main.go  # 最小可运行示例（FR-12）
├── scripts/e2e.sh          # OP-15 三步编排
└── README.md
```
