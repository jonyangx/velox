# velox-client TypeScript SDK

velox 多语言客户端 SDK 的 TypeScript 实现（参考实现：Rust `velox-client` crate）。
封装 velox 三件套既有 `/api/v1/` HTTP+JSON 业务接入面（服务端零改造）：
注册生命周期（内置心跳 TTL/3、退避、优雅注销）、服务发现（可选快照缓存降级）、
watch 长轮询订阅、配置读取与轮询、mesh 服务名便捷调用、统一错误契约与 header 注入点。

SDK 是进程内库：无进程、无端口、无新部署单元（拓扑零变化）。

> **跨语言行为一致性权威口径**：`velox-mono/docs/specs/003-velox-client/semantic-spec.md`（GATE2 冻结 v1.0）。
> 本 README 的行为描述均为该规格的引用，不一致时以规格为准。

## 定位与边界

- **做**：封装 registry（注册/心跳/注销/发现/watch）、config（namespace/key 读 + 429 退避）、mesh 数据面 `/proxy/{service}`；统一错误契约 `{"code","message"}` 稳定 code 透传。
- **不做**：三件套服务端改造；mesh 管理面（:8101）；负载均衡/熔断/编排（mesh 已承担）；鉴权/mTLS/多租户（仅留 header 注入点）；公网发布链。

## 安装（v0.x 源码引用，Q8 口径）

无发布链，源码交付。业务以仓库路径/file 依赖引用（`@velox/client` 为占位名，发布改名是机械改动）：

```jsonc
// package.json
"dependencies": { "@velox/client": "file:../velox/clients/typescript" }
```

基线：**Node.js 18+**；运行时依赖 **0**（fetch + JSON.parse 原生）；开发期仅 `typescript`（构建/测试，非运行时）。

## 快速开始

见 `examples/basic.ts`（注册 → 观察 ≥1 心跳 → 经 mesh 调用 → graceful 注销）：

```ts
import {createClient, installExitHooks, registerRequest} from "@velox/client";

const client = createClient({registryEndpoint: "http://127.0.0.1:8300"});
installExitHooks(client); // SIGINT/SIGTERM → close → exit（兜底；显式 deregister 是主 API）
const handle = await client.register(registerRequest("demo-consumer", "127.0.0.1", 9240));
// ...（心跳由 SDK 内置异步任务维持，间隔默认 ttl/3 = 10s）
await client.deregister(handle);
await client.close();
```

## 设置（语义规格 §1.1 设置表）

地址解析优先级冻结：**构造参数 > 环境变量 > 默认值**（`VELOX_CLIENT__REGISTRY_ENDPOINT` / `VELOX_CLIENT__CONFIG_ENDPOINT` / `VELOX_CLIENT__MESH_ENDPOINT`）。

| 选项 | 默认 | 校验（createClient 拒绝 → Kind.InvalidParameter） |
|---|---|---|
| registryEndpoint / configEndpoint / meshEndpoint | 127.0.0.1:8300 / 8200 / 8100 | 合法 http(s) URL |
| heartbeatTtlSecs | 30 | ≥1 |
| heartbeatIntervalSecs | ttl/3 | 1 ≤ x < ttl |
| requestTimeoutMs | 5000 | ≥1 |
| watchTimeoutSecs | 30 | 1 ≤ x ≤ 300 |
| watchRequestMarginMs | 5000 | ≥0 |
| retryRead / retryWrite / retryMesh | 5 次 / 1 次 / 1 次（base 500ms、max 8s、full jitter） | maxAttempts ≥1 |
| snapshotCache | 禁用 | — |
| configPollIntervalMs | 30000 | >0 |
| defaultHeaders | 空 | — |

## 行为要点（均见语义规格）

- **心跳**：注册成功派生 1 个异步任务，间隔默认 ttl/3；失败快速重试（间隔 ≤ 正常间隔）；404 `instance_not_found` → 任务停止（E3 终态），须重新 register。`HeartbeatControl`：pause/resume/setIntervalSecs。
- **注销幂等**：本地已注销或服务端 404 → `AlreadyDeregistered`；重复 register = 新实例（业务应避免）。
- **退出兜底**：`close()` 停全部后台任务并尽力而为注销（限时 2s/实例、结果仅记 E7、不保证成功）；`installExitHooks` 提供 SIGINT/SIGTERM 钩子（映射表口径）；显式 `deregister` 是主 API；未注销退出由 registry TTL 剔除兜底。
- **watch**：首轮缺省 index 立即快照 → 循环长轮询（timeout_secs >300 钳制 300 后发出）→ 响应内 index 纠正游标 → 空转不回调、index 变化才回调 → 失败按读退避重建（E8）并从最后 index 恢复。**TS 侧 index 超 2^53 安全域拒绝**（semantic-spec §4 注记）。
- **配置**：429 `too_many_requests` 退避消化（默认 5 次）；`configPoll` 首次立即回调、JSON 语义相等比较（键序无关）、stop() 退出；不依赖服务端 watch。
- **mesh**：URL = `{mesh}/proxy/{service}[/{path}]`；非 2xx 按 `{"code","message"}` 解析 → `Kind.Api`（稳定 code），否则 `Kind.UnknownResponse`（保留状态码）；默认不重试。
- **错误六类**：`ErrorKind` = Api / UnknownResponse / Transport / InvalidParameter / NoSnapshot / Closed；`isRetryable()` = Transport + 5xx + 429。
- **事件 E1–E8**：`setLogger` 注入 `ClientLogger`；默认 no-op。日志红线：鉴权/凭据类 header 值一律脱敏（`redactHeaderValue`）。

## 交付门槛（02-architecture §6.6 命令矩阵）

```bash
cd clients/typescript && npm ci && npm test    # tsc 编译 + node --test test/unit/
```

## CONS/e2e（需核心三件套在跑）

```bash
bash clients/typescript/scripts/e2e.sh   # 三步编排：探测/起核心 → cons 测试 → 按需停核心
# 或手动：npm run build && node --test dist/test/cons/
```

## 目录

```text
clients/typescript/
├── package.json / package-lock.json / tsconfig.json   # @velox/client，private，NodeNext
├── src/                                               # client/settings/errors/retry/headers/logger/
│                                                      #   registry/discovery/watch/configcenter/mesh/snapshot/index
├── test/unit/                                         # 单测（node:test + node:http mock）
├── test/cons/                                         # cons 用例（文件名约定门控，仅 e2e 执行）
├── examples/basic.ts                                  # 最小可运行示例（FR-12）
├── scripts/e2e.sh                                     # OP-15 三步编排
└── README.md
```
