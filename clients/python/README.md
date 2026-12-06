# velox-client Python SDK

velox 多语言客户端 SDK 的 Python 实现（参考实现：Rust `velox-client` crate）。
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

无发布链，源码交付：

```bash
pip install -e '<velox 仓库>/clients/python'
```

基线：**Python 3.10+**；运行时依赖 **1**（`httpx`）。

## 快速开始

见 `examples/basic.py`（注册 → 观察 ≥1 心跳 → 经 mesh 调用 → graceful 注销）：

```python
from velox_client import create_client, register_request

client = create_client(registry_endpoint="http://127.0.0.1:8300")
handle = client.register(register_request("demo-consumer", "127.0.0.1", 9260))
# ...（心跳由 SDK 内置守护线程维持，间隔默认 ttl/3 = 10s）
client.deregister(handle)
client.close()
```

同步主 API（A8 形态：threading 守护线程，v0.x 不提供 async 变体——行为一致，形态差异允许）。

## 设置（语义规格 §1.1 设置表）

地址解析优先级冻结：**构造参数 > 环境变量 > 默认值**（`VELOX_CLIENT__REGISTRY_ENDPOINT` / `VELOX_CLIENT__CONFIG_ENDPOINT` / `VELOX_CLIENT__MESH_ENDPOINT`）。

| 选项 | 默认 | 校验（构造期拒绝 → Kind.INVALID_PARAMETER） |
|---|---|---|
| registry_endpoint / config_endpoint / mesh_endpoint | 127.0.0.1:8300 / 8200 / 8100 | 合法 http(s) URL |
| heartbeat_ttl_secs | 30 | ≥1 |
| heartbeat_interval_secs | ttl/3 | 1 ≤ x < ttl |
| request_timeout_ms | 5000 | ≥1 |
| watch_timeout_secs | 30 | 1 ≤ x ≤ 300 |
| watch_request_margin_ms | 5000 | ≥0 |
| retry_read / retry_write / retry_mesh | 5 次 / 1 次 / 1 次（base 500ms、max 8s、full jitter） | max_attempts ≥1 |
| snapshot_cache | 禁用 | — |
| config_poll_interval_ms | 30000 | >0 |
| default_headers | 空 | — |

## 行为要点（均见语义规格）

- **心跳**：注册成功派生 1 个守护线程，间隔默认 ttl/3；失败快速重试（间隔 ≤ 正常间隔）；404 `instance_not_found` → 任务停止（E3 终态），须重新 register。`HeartbeatControl`：pause/resume/set_interval_secs。
- **注销幂等**：本地已注销或服务端 404 → `ALREADY_DEREGISTERED`；重复 register = 新实例（业务应避免）。
- **退出兜底**：`close()` 停全部后台任务（join 有界 5s）并尽力而为注销（限时 2s/实例、结果仅记 E7、不保证成功）；atexit 兜底已注册（映射表口径）；显式 `deregister` 是主 API；未注销退出由 registry TTL 剔除兜底。
- **watch**：首轮缺省 index 立即快照 → 循环长轮询（timeout_secs >300 钳制 300 后发出）→ 响应内 index 纠正游标 → 空转不回调、index 变化才回调 → 失败按读退避重建（E8）并从最后 index 恢复。
- **配置**：429 `too_many_requests` 退避消化（默认 5 次）；`config_poll` 首次立即回调、JSON 语义相等比较、stop() 退出；不依赖服务端 watch。
- **mesh**：URL = `{mesh}/proxy/{service}[/{path}]`；非 2xx 按 `{"code","message"}` 解析 → `Kind.API`（稳定 code），否则 `Kind.UNKNOWN_RESPONSE`（保留状态码）；默认不重试。
- **错误六类**：`ErrorKind` = API / UNKNOWN_RESPONSE / TRANSPORT / INVALID_PARAMETER / NO_SNAPSHOT / CLOSED；`is_retryable()` = Transport + 5xx + 429。
- **事件 E1–E8**：`set_logger` 注入 `ClientLogger`（`event(event, detail)` 方法对象）；默认 no-op。日志红线：鉴权/凭据类 header 值一律脱敏（`redact_header_value`）。

## 交付门槛（02-architecture §6.6 命令矩阵 + N1 venv 守卫修正）

```bash
cd clients/python && python3 -m venv .venv \
  && .venv/bin/pip install -e '.[dev]' -q \
  && .venv/bin/pytest -m "not cons" -q
```

守卫口径（N1 修正）：`command -v python3` 且 `python3 -m venv <临时目录>` 成功即可执行——
**不得**以 `python3 -m pytest --version` 作跳过条件（本机 pyenv python3 无全局 pytest，venv 自装可执行）。

## CONS/e2e（需核心三件套在跑）

```bash
bash clients/python/scripts/e2e.sh   # 三步编排：探测/起核心 → cons 测试 → 按需停核心
# 或手动：.venv/bin/pytest tests/cons -q
```

## 目录

```text
clients/python/
├── pyproject.toml              # velox-client，requires-python>=3.10，deps=[httpx]，dev=[pytest]
├── velox_client/               # client/settings/errors/retry/headers/logger/
│                               #   registry/discovery/watch/configcenter/mesh/snapshot
├── tests/                      # unit 默认 / @pytest.mark.cons 门控（conftest 注入 httpx.MockTransport）
├── examples/basic.py           # 最小可运行示例（FR-12）
├── scripts/e2e.sh              # OP-15 三步编排
└── README.md
```
