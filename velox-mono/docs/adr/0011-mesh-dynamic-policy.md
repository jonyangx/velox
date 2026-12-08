# ADR 0011：velox-mesh 接入 velox-config Watch 动态热更新治理策略

- 状态：已接受
- 日期：2026-12-08
- 决策人：008-mesh-dynamic-policy feature（需求与架构 `velox-mono/docs/specs/008-mesh-dynamic-policy/`）
- 关联：ADR 0008（mesh 流量韧性与 Watch 发现）、ADR 0009（全链路可观测性）、ADR 0010（config Watch 与历史回滚）、`velox-mono/docs/architecture.md`、`velox-mono/docs/subsystems.md`
- 编号说明：按 `velox-mono/docs/adr/` 实际最大编号 `0010` 顺延取 `0011`

## 背景

`velox-mesh` 已具备单机进程内限流、熔断、异常摘除、安全重试与多策略 LB（ADR 0008），`velox-config` 也已具备持久化单调 revision、长轮询 `GET /api/v1/config/watch` 与版本回滚（ADR 0010）。但两者尚未打通：修改限流阈值或熔断参数仍需改动宿主机本地 TOML 并重启 `velox-mesh` daemon，无法形成「配置中心下发 → 网关无停机热生效」的控制闭环。

## 决策（D1～D6）

| # | 决策 | 内容 |
|---|------|------|
| D1 | **默认关闭、零回归开关** | `velox-mesh` 新增 `[config_center]` 配置节，默认 `enabled = false`（零配置启动不连接 `velox-config`，行为与现网逐字节一致）；启用后订阅 `GET {endpoint}/api/v1/config/watch?namespace={ns}&revision={r}&timeout_secs={t}`，默认 `namespace = "velox-mesh"`、`policy_key = "governance"`。 |
| D2 | **复用既有保护 Schema，单一事实源** | 远端 JSON 文档直接反序列化为 `DynamicGovernancePolicy { load_balancer: Option<LoadBalancerConfig>, protection: Option<ProtectionConfig> }`，与本地 TOML 共享同一套 `validate()` 规则，杜绝两套口径漂移。 |
| D3 | **先校验后原子切换 + 坏配置隔离** | 收到新 revision 后先解析并全量 `validate()`：若 JSON 格式错误或任意阈值越界，**拒绝生效、原样保留当前有效策略**，记录 `WARN` 日志、`last_error` 与 `velox_mesh_config_sync_rejections_total` 计数，绝不因误配置拖垮数据面。 |
| D4 | **原子热重建、不中断存量请求** | `ProtectionManager::reload(...)` 原子替换生效策略并清空服务缓存表，新请求按新策略惰性构建，正在途中的存量请求继续安全持有既有 `Arc<ServiceProtection>` 走完，全程零停机。 |
| D5 | **删除回退本地基线 + 控制面降级** | 当远端 `policy_key` 被删除时，自动平滑回退至启动期本地 TOML 基线策略；当 `velox-config` 不可达或返回 5xx 时，状态转 `degraded`、按指数退避 + full jitter 重连，数据面始终保留最后一次有效策略只读降级。 |
| D6 | **全链路可观测与零新增依赖** | 管理面 `GET /api/v1/mesh/status` 增量返回 `config_sync_state`/`config_revision`/`config_last_error`，`GET /api/v1/mesh/protection` 增量返回 `policy_source`/`policy_revision`，`:8101/metrics` 增补 `velox_mesh_config_sync_state` 与 `velox_mesh_config_sync_rejections_total`；零新增外部 workspace 依赖。 |

## 后果

- **正面**：彻底打通「`velox-config` 写入/回滚 → `velox-mesh` 毫秒级无停机热生效」控制闭环；非法配置具备防火墙隔离；支持配置中心宕机只读降级。
- **负面 / 取舍**：策略热更新会重置该服务对应的内存滑动窗口与限流桶状态（按新配置重新起算）；协议插件集合（`[plugins]`）的中心化下发暂不混入本期，保持变更边界聚焦。
