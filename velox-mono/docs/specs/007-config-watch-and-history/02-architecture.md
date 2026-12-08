# 架构设计：velox-config 长轮询 Watch、版本历史与一键回滚

> 变更身份：CHANGE_ID=007-config-watch-and-history | 关联：`ADR 0010`、`01-requirements.md`、`03-test-cases.md`
> 状态：v1 定稿（实施基线）
> 路径约定：遵循宪章 §VIII，全文引用均采用项目相对路径。

---

## 1. 模块改动清单

| 路径 | 动作 | 核心职责 |
|------|------|----------|
| `velox-config/src/store.rs` | 修改 | 建表 `config_history` + 索引；`put`/`delete` 同事务追加历史并广播 `(revision, namespace)`；新增 `current_revision()`、`subscribe()`、`watch_snapshot(namespace)`、`history(ns, key, limit)`、`rollback(ns, key, target_rev)`；新增 `StoreError::RevisionNotFound` |
| `velox-config/src/error.rs` | 修改 | `AppError` 扩展 `RevisionNotFound` → 404 `revision_not_found` 及 `InvalidParameter(String)` → 400 `invalid_parameter` |
| `velox-config/src/api.rs` | 修改 | 新增 `GET /api/v1/config/watch`（位于 `limit_routes` 之外，RAII `velox_config_watch_active_connections` Gauge）、`GET /api/v1/config/{namespace}/{key}/history`、`POST /api/v1/config/{namespace}/{key}/rollback`；保留 `router(store, max)` 兼容并新增 `router_with_shutdown(store, max, shutdown)`；`classify_endpoint` 纳入 `"watch"` / `"history"` / `"rollback"` |
| `velox-config/src/main.rs` | 修改 | 使用 `tokio::sync::watch::channel(false)` 串联 `ctrl_c` 与 `api::router_with_shutdown` |
| `velox-config/tests/e2e_isolated.rs` | 修改 | 保持 C1–C6 不动，新增 C7（Watch 四分支 + namespace 过滤 + 并发限流隔离 + 指标）、C8（历史查询 + 一键回滚 + 重启持久 + 挂起 Watch 子进程优雅关停） |

---

## 2. 核心数据模型与接口细节

### 2.1 `Store` 变更广播设计
- 使用 `tokio::sync::watch::Sender<ConfigChange>`，其中：
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct ConfigChange {
      pub revision: u64,
      /// 最近一次变更所属的 namespace（启动初始化为 None）
      pub namespace: Option<String>,
  }
  ```
- 启动期 `Store::open` 在初始化 `config_history` 表后执行 `SELECT COALESCE(MAX(revision), 0) FROM config_history` 初始化 `change_tx`（零冲突、重启不归零）；
- 每次 `put`/`delete`（`affected > 0`）/`rollback` 提交事务后：先 `self.cache.invalidate(namespace)`，再 `let _ = self.change_tx.send(ConfigChange { revision, namespace: Some(namespace.to_string()) });`，保证被唤醒的订阅者读到的必然是最新数据（先驱逐缓存再唤醒，杜绝读到旧缓存！）。

### 2.2 Watch 精确唤醒与无竞态协议
1. 校验 query 参数（`timeout_secs` 缺省 30、非法或 `0`/`>300` → 400 `invalid_parameter`；指定 `namespace` 须满足 `valid_namespace` → 否则 400 `invalid_namespace`）；
2. **先订阅再读快照**：`let mut rx = store.subscribe();` → `let current_rev = store.current_revision();`；
3. 若 `q.revision` 为 `None` 或 `Some(r) != current_rev` → 立即读取快照返回 200；
4. 若 `q.revision == Some(current_rev)` → 增加 RAII `WatchActiveGuard`（`velox_config_watch_active_connections` +1/-1），进入 `tokio::select!` 循环：
   - `rx.changed()`：读取最新 `ConfigChange`；若 `change.revision != watch_rev` 且（`q.namespace.is_none()` 或 `change.namespace.as_deref() == q.namespace.as_deref()`）→ 立即跳出返回最新快照；否则若是无关 namespace 变更，**更新 `watch_rev = change.revision` 并继续等待剩余 deadline**（杜绝无关命名空间误唤醒！）；
   - `shutdown.changed()`（值为 `true` 或发送端关闭）→ 立即跳出返回当前快照；
   - `tokio::time::sleep_until(deadline)` → 跳出返回当前快照 200。

### 2.3 历史与回滚数据结构
```rust
#[derive(Debug, Clone, Serialize)]
pub struct HistoryEntry {
    pub revision: u64,
    pub action: String, // "put" | "delete" | "rollback"
    pub value: Option<Value>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RollbackResult {
    pub ok: bool,
    pub revision: u64,
    pub rolled_back_to: u64,
}
```
- `history(ns, key, limit)`：校验 `valid_namespace`，查询 `SELECT revision, action, value, updated_at FROM config_history WHERE namespace = ?1 AND key = ?2 ORDER BY revision DESC LIMIT ?3`。
- `rollback(ns, key, target_rev)`：校验 `valid_namespace`，单事务查 `config_history WHERE namespace = ?1 AND key = ?2 AND revision = ?3` → 找不到返回 `StoreError::RevisionNotFound` → 找到后若 `value` 为 `Some(raw)` 则 upsert `config`、若为 `None` 则 delete `config`，再插入 `action = 'rollback'` 获取新 `revision` 提交。
