# 架构设计：velox-mesh 动态治理策略同步

> 变更身份：CHANGE_ID=008-mesh-dynamic-policy | 关联：`ADR 0011`、`01-requirements.md`、`03-test-cases.md`
> 状态：v1 定稿（实施基线）
> 路径约定：遵循宪章 §VIII，全文引用均采用项目相对路径。

---

## 1. 模块改动面

| 路径 | 动作 | 核心职责 |
|------|------|----------|
| `velox-common/src/test_support/mocks.rs` | 修改 | 为 `MockConfigServer` 增补 `GET /api/v1/config/watch`（对齐 007 契约：单调 `revision` + `namespace` 过滤 + `watch` 推送） |
| `velox-mesh/src/config.rs` | 修改 | 新增 `ConfigCenterConfig`、`DynamicGovernancePolicy`、`VELOX_MESH__CONFIG_CENTER__*` 覆盖与 `validate()` |
| `velox-mesh/src/protection/mod.rs` | 修改 | 将 `(config, lb_default)` 收敛为 `RwLock<ActivePolicy>`；新增 `reload(...)`、`reload_local_baseline(...)`、`policy_meta()`；`ProtectionSnapshotView` 增量返回 `policy_source`/`policy_revision` |
| `velox-mesh/src/policy_sync.rs` | **新增** | `ConfigSyncState`、`ConfigSyncStatus`、`PolicySyncTracker`、`run_config_watcher`（消费 `velox-config` watch、先校验后切换、坏配置计数、删除回退本地基线、退避重连 + 优雅退出） |
| `velox-mesh/src/lib.rs`、`api.rs`、`main.rs` | 修改 | 导出 `policy_sync`；`MeshRuntime` 挂入 `Arc<PolicySyncTracker>`；`/status` 与 `:8101/metrics` 暴露同步态势；`main.rs` 在 `config_center.enabled=true` 时装配并随 `shutdown` 优雅关停 |
| `velox-mesh/tests/dynamic_policy.rs` | **新增** | 隔离 E2E 覆盖 AC-1 ~ AC-4（本地 `127.0.0.1:0` `MockConfigServer` + `MockRegistryServer` + `MockUpstreamServer`） |
