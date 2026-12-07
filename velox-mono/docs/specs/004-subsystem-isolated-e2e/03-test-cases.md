# 测试用例清单：子系统级隔离 E2E 测试体系（BRD-006）

> 关联需求：`velox-mono/docs/brd/006-subsystem-isolated-e2e.md`（BRD-006，原始需求未跟踪不入库）
> 覆盖子系统：`velox-mesh`、`velox-config`、`velox-registry`、`velox-client`（Rust / Go / Java / TypeScript / Python 五语）
> 互补边界：`velox-common` 保持基础库单测定位并在运行时子系统隔离 E2E 中经内存假 sink 接缝被 Mock/Stub；`velox-demo/scripts/acceptance.sh` 保留作跨子系统真实联调 System E2E。

---

## 1. 共享 Mock 与隔离基础设施（`velox-common` `feature = "test-support"`）

所有跨进程上下游均在本地动态空闲端口（`127.0.0.1:0`）拉起，契约严格对齐 `velox-mono/docs/subsystems.md` 与 `velox-mono/docs/specs/003-velox-client/semantic-spec.md`（防漂移底线 C7），测试进程内零固定端口冲突、零外部子系统进程依赖：

| 组件 | 落位 | 模拟对象与核心能力 |
|------|------|--------------------|
| `MemoryLogSink` / `build_memory_dispatch` / `capture_logs_async` | `velox-common/src/test_support/mod.rs` | `velox-common` 日志组件可测性接缝：复用 `ResolvedLevel` 过滤规则，零磁盘文件/轮转副作用，支持断言 `[vx-probe]` 染色日志、WARN 降级、ERROR 持久化故障 |
| `MockRegistryServer` | `velox-common/src/test_support/mocks.rs` | 模拟 `velox-registry` 全 7 端点（含 watch index 挂起/唤醒/超时 200），支持动态更新快照、503 不可用、单服务 500、心跳 404、`persist_failed` 500 注入及请求记录 |
| `MockConfigServer` | `velox-common/src/test_support/mocks.rs` | 模拟 `velox-config` 全端点（CRUD/list），支持 `fail_next_429(n)` 限流序列、状态覆盖与请求记录；同时作为 `velox-mesh → velox-config` 预留契约桩（不夹带 mesh 业务改造） |
| `MockMeshServer` | `velox-common/src/test_support/mocks.rs` | 模拟 `velox-mesh` 数据面 `/proxy/{service}[/*rest]`，支持按服务返回 2xx、velox JSON 错误、`UnknownResponse` 非 JSON 与延迟超时，并记录路径与请求头 |
| `MockUpstreamServer` | `velox-common/src/test_support/mocks.rs` | 模拟 HTTP/1.1 业务上游，提供精确请求计数器（断言 probe 零上游请求）、路径/query/头/体记录与 500/延迟故障注入 |
| 四语本地 Mock Server | `clients/{go,java,typescript,python}` 各自 `e2e` 目录 | Go (`httptest.NewServer`) / Java (`com.sun.net.httpserver.HttpServer`) / TypeScript (`node:http`) / Python (`ThreadingHTTPServer`)，均绑定 `127.0.0.1:0` 真回环端口 |

---

## 2. `velox-config` 隔离 E2E 用例矩阵（C1–C5）

代码落位：`velox-config/tests/e2e_isolated.rs`（执行命令：`cargo test -p velox-config --test e2e_isolated`）

| 编号 | 自动化用例函数 | 形态 | Mock / 隔离手段 | 覆盖接口、流程与关键断言 |
|------|----------------|------|-----------------|--------------------------|
| C1 | `c1_full_api_crud_and_error_contract_with_mocked_log_sink` | 进程内 `127.0.0.1:0` | 独立临时 `data_dir` + `velox-common` `build_memory_dispatch` 内存日志假 sink | `GET /healthz`、`PUT/GET/DELETE /api/v1/config/{ns}/{key}`、`GET /api/v1/config/{ns}`、`GET /api/v1/config`；覆盖更新覆盖、删光最后 key 消失（404 `config_not_found`）、重复删除 404、非法 namespace 400 `invalid_namespace`、非法 JSON 4xx；断言内存 sink 捕获写/删日志且未建磁盘日志目录 |
| C2 | `c2_cache_ttl_hit_write_eviction_and_zero_ttl_disabled` | 进程内 `127.0.0.1:0` | 独立临时 SQLite | TTL=60s 写后读回填缓存 → 直连 SQLite 篡改绕过缓存验证读命中旧快照 → PUT 写驱逐后读己之写立即可见；TTL=0 禁用缓存直读 DB |
| C3 | `c3_concurrency_limit_429_healthz_exempt_and_recovery` | 进程内 `127.0.0.1:0` | 门闩路由 + `api::limit_routes(max=2)` | 2 并发占满名额 → 第 3 个业务请求确定性返回 429 `too_many_requests` + `Retry-After: 1`（message 含上限 `2`）；饱和期 `GET /healthz` 豁免仍 200；放行后恢复 200 |
| C4 | `c4_persistence_legacy_migration_and_storage_fault_injection` | 进程内 `127.0.0.1:0` | 独立临时目录 + 内存日志假 sink + SQLite 删表故障注入 | 预置合法 `legacy_ns.json` 与损坏 `broken_ns.json` 启动迁移（断言 `.json.migrated` 重命名与 WARN 日志）；停机重开验证 SQLite 恢复；删除底层 `config` 表注入存储故障，断言 500 `storage_internal_error` |
| C5 | `c5_subprocess_env_override_fail_fast_and_graceful_shutdown` | 真实 binary 子进程 | 独立临时配置/数据/日志目录 | `max_concurrent_requests=0` 与非法 `VELOX_CONFIG__LOG__LEVEL` 启动 fail-fast；`VELOX_CONFIG__*` 环境变量覆盖监听地址/数据目录/限流上限后 HTTP 读写正常；发送 `SIGINT` 优雅退出（退出码 0） |

---

## 3. `velox-registry` 隔离 E2E 用例矩阵（R1–R5）

代码落位：`velox-registry/tests/e2e_isolated.rs`（执行命令：`cargo test -p velox-registry --test e2e_isolated`）

| 编号 | 自动化用例函数 | 形态 | Mock / 隔离手段 | 覆盖接口、流程与关键断言 |
|------|----------------|------|-----------------|--------------------------|
| R1 | `r1_all_seven_endpoints_contract_over_loopback` | 进程内 `127.0.0.1:0` | 内存注册表（无外部依赖） | 全 7 端点：`/healthz`、`POST .../instances`、`GET /services`、`GET .../instances[?healthy=true]`、`PUT .../heartbeat`、`GET /watch`、`DELETE .../instances/{id}`；覆盖未知服务 404 `service_not_found`、存在服务下未知实例心跳/注销 404 `instance_not_found`、删光最后实例后服务清空 |
| R2 | `r2_lifecycle_heartbeat_ttl_expiry_and_sweep` | 进程内 `127.0.0.1:0` | 短 TTL（250ms） | 注册双实例 A/B → 仅续约 A、停止续约 B → 超 TTL 后 `?healthy=true` 仅返回 A → 触发 `sweep_expired()` 精确剔除 B → 对 B 心跳返回 404 `instance_not_found` |
| R3 | `r3_watch_four_branches_validation_fanout_and_shutdown_wakeup` | 进程内 `127.0.0.1:0` | 进程内 `watch` 关停通道 | 缺省 index 立即返回；非法参数（`timeout_secs=0/301`、`index=notanumber`）400 `invalid_parameter`；相等 index 并发两路挂起由注册即时唤醒；过期/过大 index 立即返回并纠正；无变更超时返回 200 空转；`shutdown_tx` 立即唤醒挂起 watch |
| R4 | `r4_persistence_write_through_fault_recovery_and_escape_hatch` | 进程内 `127.0.0.1:0` | 独立临时目录 + 内存日志假 sink + `.tmp` 阻塞写穿故障注入 | 注册即时写穿 `registry-state.json`；阻塞 `.tmp` 触发写穿失败返回 500 `persist_failed`（不泄露内部路径）；重启恢复精确保留鲜活实例并丢弃超 TTL 实例；损坏快照跳过并经内存 sink 断言 WARN；`persistence.enabled=false` 逃生门不加载快照 |
| R5 | `r5_subprocess_config_fail_fast_env_override_and_graceful_shutdown` | 真实 binary 子进程 | 独立临时配置/数据/日志目录 | `flush_interval_secs >= heartbeat_ttl_secs` 与非法日志级别 fail-fast；`VELOX_REGISTRY__*` 环境变量覆盖后注册正常；`SIGINT` 优雅退出（退出码 0）且最终快照存在 |

---

## 4. `velox-mesh` 隔离 E2E 用例矩阵（M1–M6）

代码落位：`velox-mesh/tests/e2e_isolated.rs`（执行命令：`cargo test -p velox-mesh --test e2e_isolated`）

| 编号 | 自动化用例函数 | 形态 | Mock / 隔离手段 | 覆盖接口、流程与关键断言 |
|------|----------------|------|-----------------|--------------------------|
| M1 | `m1_health_and_admin_endpoints_with_mock_registry` | 进程内 `127.0.0.1:0`（数据面+管理面） | `MockRegistryServer` + `MockUpstreamServer` | 数据面与管理面 `GET /healthz`、`GET /api/v1/mesh/routes`、`GET /api/v1/mesh/status`、`GET /api/v1/mesh/plugins`（5 插件同构，h1 默认 enabled）、`POST .../plugins/{name}/{enable,disable}`、未知插件 404 `plugin_not_found` |
| M2 | `m2_proxy_forwarding_round_robin_passthrough_and_errors` | 进程内 `127.0.0.1:0` | `MockRegistryServer` + 多 `MockUpstreamServer` | `/proxy/{service}/*rest` 轮询负载均衡（A/B/A/B）、POST body / query / 自定义头透传；未知服务 404 `no_healthy_instance`；上游 500 透传；上游连接拒绝 502 `upstream_error` |
| M3 | `m3_multi_protocol_a2a_mcp_h3_fallback_and_runtime_toggle` | 进程内 `127.0.0.1:0` | `MockRegistryServer` + 本地 A2A/MCP SSE 假上游 + h1-only `MockUpstreamServer` | 未启 h2 时 A2A 管理面 `degradations` 标注；A2A Agent Card 与 `application/a2a+json` MIME 透传；MCP `2026-07-28` 无状态 POST 与 SSE 分片流透传；h3 面向 h1-only 上游连接失败回退 h1 成功；运行时 `disable a2a` 返回 503 `protocol_disabled` 且 h1 转发零影响 |
| M4 | `m4_trace_probe_zero_upstream_and_memory_log_sink_assertion` | 进程内 `127.0.0.1:0` | `MockRegistryServer` + `MockUpstreamServer` + `velox-common` 内存日志假 sink | `X-Velox-Trace-Probe: 1` 四步模拟 JSON 报告（`result=ok`、`preview=true`、敏感头脱敏）；假上游请求计数严格为 0；经内存假 sink 断言 ≥4 条含 `[vx-probe]` 与同 `probe_id` 染色日志（零磁盘文件） |
| M5 | `m5_discovery_refresh_degradation_recovery_and_reserved_config_stub` | 进程内 `127.0.0.1:0` + `run_poller` | `MockRegistryServer` + 双 `MockUpstreamServer` + 预留 `MockConfigServer` 契约桩 | 初始拉取命中 V1 → Mock Registry 切流 V2 自动刷新 → 注入 503 不可用维持最后快照只读降级 → 恢复后切回 V1 自动追平；同步校验预留 `MockConfigServer` `/api/v1/config/velox-mesh/plugins` 契约桩就绪 |
| M6 | `m6_subprocess_with_mock_registry_fail_fast_and_graceful_shutdown` | 真实 binary 子进程 | `MockRegistryServer` + `MockUpstreamServer` | `VELOX_MESH__PLUGINS__VERSIONS__H2` 版本失配与非法日志级别 fail-fast；真实 `velox-mesh` binary 经 ENV 指向本地 MockRegistryServer 启动并转发命中 MockUpstreamServer；`SIGINT` 优雅退出（退出码 0） |

---

## 5. `velox-client` 五语言隔离 E2E 用例矩阵（K1–K6）

五语 SDK 均在本地回环真端口（`127.0.0.1:0`）上独立 Mock `velox-registry`、`velox-config`、`velox-mesh` 三类服务，并用内存 Stub Logger 断言事件 `E1–E8`，行为严格对齐 `velox-mono/docs/specs/003-velox-client/semantic-spec.md`：

| 编号 | 覆盖维度 | Rust (`velox-client/tests/e2e_isolated.rs`) | Go (`clients/go/test/e2e/e2e_isolated_test.go`) | Java (`clients/java/.../e2e/E2eIsolatedTest.java`) | TypeScript (`clients/typescript/test/e2e/e2e_isolated.test.ts`) | Python (`clients/python/tests/e2e/test_e2e_isolated.py`) |
|------|----------|---------------------------------------------|------------------------------------------------|-----------------------------------------------------|------------------------------------------------------------------|----------------------------------------------------------|
| K1 | 地址解析优先级（参数 > ENV > 默认）与非法参数构造期拒绝 | `k1_settings_resolution_priority_and_invalid_parameter` | `TestK1_SettingsResolutionAndValidation` | `k1SettingsResolutionPriorityAndValidation` | `K1 ...` | `test_k1_...` |
| K2 | 注册生命周期（register/自动心跳/幂等 deregister/404 终态 E3/persist_failed E5/close 后 Closed） | `k2_lifecycle_against_mock_registry` | `TestK2_LifecycleAgainstMockRegistry` | `k2LifecycleAgainstMockRegistry` | `K2 ...` | `test_k2_...` |
| K3 | 服务发现与只读降级（缓存命中/503 降级 E4/NoSnapshot/恢复刷新） | `k3_discovery_cache_degrade_and_recovery` | `TestK3_DiscoveryCacheDegradeAndRecovery` | `k3DiscoveryCacheDegradeAndRecovery` | `K3 ...` | `test_k3_...` |
| K4 | Watch 长轮询四分支与断线重连（首轮快照/空转不回调/变更回调/503 E8 重连无缝恢复） | `k4_watch_session_against_mock_registry` | `TestK4_WatchSessionAgainstMockRegistry` | `k4WatchSessionAgainstMockRegistry` | `K4 ...` | `test_k4_...` |
| K5 | 配置读取、限流 429 退避与轮询（整读/单键/404/429×2 消化/429×10 上限/poll 首回调+去重+变更+停止） | `k5_config_read_rate_limit_and_poll_against_mock_config` | `TestK5_ConfigReadRateLimitAndPoll` | `k5ConfigReadRateLimitAndPoll` | `K5 ...` | `test_k5_...` |
| K6 | Mesh 代理、错误模型与扩展点（路径拼接/默认头+注入头/不重试/Api vs UnknownResponse/超时 Transport） | `k6_mesh_invoke_error_model_and_header_injection` | `TestK6_MeshInvokeErrorModelAndHeaderInjection` | `k6MeshInvokeErrorModelAndHeaderInjection` | `K6 ...` | `test_k6_...` |

---

## 6. 执行与 CI 门槛

- **Rust 全量（含四个 Rust 子系统隔离 E2E）**：仓库根执行 `cargo test --workspace`（或 `bash scripts/test.sh --rust-only`）
- **非 Rust 四语 SDK 门槛（含 Go/Java/TS/Python 隔离 E2E）**：仓库根执行 `bash scripts/test.sh --clients`
- **完整双门槛（Rust + Clients）**：仓库根执行 `bash scripts/test.sh`
- **跨子系统真实联调 System E2E（互补保留）**：仓库根执行 `bash velox-demo/scripts/acceptance.sh`
