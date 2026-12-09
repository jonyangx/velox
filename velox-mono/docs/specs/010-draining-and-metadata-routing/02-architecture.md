# 架构设计：实例 `DRAINING` 无损上下线、元数据灰度/同区路由与统一运维 CLI

> 变更身份：CHANGE_ID=010-draining-and-metadata-routing | 关联：`ADR 0013`、`01-requirements.md`、`03-test-cases.md`
> 状态：v1 定稿（实施基线）
> 路径约定：遵循宪章 §VIII，全文引用均采用项目相对路径。

---

## 1. 模块改动清单

| 路径 | 动作 | 核心职责 |
|------|------|----------|
| `velox-registry/src/store.rs` | 修改 | `PersistedInstance` 新增 `#[serde(default)] pub draining: bool`（兼容旧快照） |
| `velox-registry/src/registry.rs` | 修改 | `Instance` 新增 `draining: bool`；`InstanceView` 增量新增 `pub status: &'static str`（`"healthy" \| "draining" \| "unhealthy"`）；`draining == true` 时 `healthy = false`；新增 `set_draining(service, id, draining) -> Result<InstanceView, RegistryError>`（更新状态、标脏、推进 `version` 唤醒 watch）；`heartbeat` 保持 `draining` 不变 |
| `velox-registry/src/api.rs` | 修改 | 新增 `PUT /api/v1/registry/services/{name}/instances/{id}/status`（走 `persist_after_change` 写穿 + 自动受 `[auth]` 写保护）；`classify_endpoint` 归类 `"instance_status"` |
| `velox-common/src/test_support/mocks.rs` | 修改 | `MockRegistryServer` 同步支持 `PUT /api/v1/registry/services/{name}/instances/{id}/status`（含 `status` 字段与唤醒 watch） |
| `velox-mesh/src/config.rs` | 修改 | `LoadBalancerConfig` 新增 `pub preferred_zone: String`（+ `VELOX_MESH__LOAD_BALANCER__PREFERRED_ZONE`）；新增 `RoutingConfig` / `ServiceRoutingConfig` / `HeaderRouteRule`（+ `validate()`）；`DynamicGovernancePolicy` 扩展 `pub routing: Option<RoutingConfig>` |
| `velox-mesh/src/discovery.rs` | 修改 | 保持 `Endpoint`/`Snapshot` 零字段变更；新增 `metadata: RwLock<HashMap<Uuid, BTreeMap<String, String>>>`（随 `refresh`/`run_watcher` 更新清理，提供 `#[doc(hidden)] set_instance_metadata`）与 `instance_metadata(&self, id: Uuid)` |
| `velox-mesh/src/protection/mod.rs`、`proxy.rs`、`policy_sync.rs` | 修改 | `ProtectionManager` 同步持有并热更新 `preferred_zone` 与 `RoutingConfig`；`proxy::forward()` 在 Outlier 过滤后叠加「灰度元数据匹配 → 同区优先筛选（带回退）」，再交 LB 选例；兼容 `X-Velox-Route-Version`/`X-Velox-Route-Zone`/`X-Velox-Route-Match` |
| `scripts/veloxctl.sh`、`scripts/README.md` | 新增/修改 | 统一运维 CLI（覆盖三件套高频查询/摘流/配置/回滚/保护/探测/指标 + Token 鉴权支持） |
| `velox-registry/tests/e2e_isolated.rs`（R8）、`velox-mesh/tests/routing.rs` | 修改/新增 | 完整覆盖 AC-1 ~ AC-3 |
