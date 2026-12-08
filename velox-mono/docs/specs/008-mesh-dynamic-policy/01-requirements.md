# 需求分析：velox-mesh 动态治理策略同步（订阅 velox-config Watch）

> 变更身份：CHANGE_ID=008-mesh-dynamic-policy | 风险档=Standard
> 关联 ADR：`velox-mono/docs/adr/0011-mesh-dynamic-policy.md`（已接受）
> 状态：已冻结（v1 定稿）
> 路径约定：遵循宪章 §VIII，全文引用均采用项目相对路径。

---

## 1. 功能需求

- **FR-1 `[config_center]` 配置与 fail-fast**：新增 `[config_center]`（`enabled=false`、`endpoint="http://127.0.0.1:8200"`、`namespace="velox-mesh"`、`policy_key="governance"`、`watch_timeout_secs=30`、`watch_backoff_base_ms=500`、`watch_backoff_max_ms=8000`），支持 `VELOX_MESH__CONFIG_CENTER__*` 环境变量覆盖与启动期 fail-fast 校验。
- **FR-2 Watch 热更新闭环**：启用后 `velox-mesh` 启动后台 `policy_sync::run_config_watcher` 任务消费 `velox-config` `GET /api/v1/config/watch?namespace={ns}&revision={r}&timeout_secs={t}`（独立长超时 HTTP 客户端），收到新 revision 时解析 `items[policy_key]` 并热更新 `ProtectionManager` 的 `protection` 与 `load_balancer`。
- **FR-3 坏配置防火墙与删除回退**：远端 JSON 非法或 `validate()` 失败时拒绝切换、保留当前生效策略并记录 `WARN` 日志、`last_error` 与拒绝计数；当 `policy_key` 被删除时平滑回退至本地 TOML 基线策略。
- **FR-4 控制面降级与优雅退出**：`velox-config` 不可达或返回 5xx 时，状态切为 `degraded` 并按指数退避 + full jitter 重连，数据面沿用最后有效策略；收到 `shutdown` 广播立即取消挂起长轮询并退出。
- **FR-5 管理面与 Metrics 可观测**：`/api/v1/mesh/status` 增量返回 `config_sync_state`（`"disabled"|"connected"|"degraded"`）、`config_revision`、`config_last_error`；`/api/v1/mesh/protection` 增量返回 `policy_source`（`"local"|"config_center"`）、`policy_revision`；`:8101/metrics` 导出 `velox_mesh_config_sync_state` 与 `velox_mesh_config_sync_rejections_total`。

## 2. 验收标准（AC-1 ~ AC-5）

- **AC-1（默认零回归）**：未开启 `[config_center]` 时 `config_sync_state="disabled"`、`policy_source="local"`，不向 `velox-config` 发起任何请求。
- **AC-2（毫秒热更新）**：开启后向 Mock/真实 `velox-config` 写入限流/熔断/LB 策略，500ms 内数据面立即按新策略拦截或分流，`policy_source="config_center"`、`policy_revision` 更新。
- **AC-3（坏配置隔离与删除回退）**：写入非法阈值（如 `failure_rate_threshold=2.0`）→ 拒绝生效、保留旧策略、`config_last_error` 非空、`velox_mesh_config_sync_rejections_total >= 1`；删除 `policy_key` → 自动回退本地 TOML 基线、`policy_source="local"`。
- **AC-4（控制面降级与恢复 + 优雅退出）**：`velox-config` 注入 503 → `config_sync_state="degraded"` 且最后策略持续生效；恢复后自动重连同步；挂起 watch 收到 `shutdown` 立即退出。
- **AC-5（全仓门槛）**：四条 Cargo CI 门槛 + `velox-demo/scripts/acceptance.sh` 全绿。
