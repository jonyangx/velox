# 测试用例（v1 定稿）：velox-config 长轮询 Watch、版本历史与一键回滚

> 变更身份：CHANGE_ID=007-config-watch-and-history | 对齐：`01-requirements.md`（AC-1~AC-5）、`02-architecture.md`
> 状态：v1 定稿（冻结基线）
> 路径约定：遵循宪章 §VIII，全文引用均采用项目相对路径。

---

## 1. 用例清单

| TC | 落位 | AC | 类型 | 核心断言 |
|----|------|----|------|----------|
| TC-1.1 | `velox-config/src/store.rs` | AC-2 | 单测 | `put` → `put` → `delete` → `rollback(v1)` → `rollback(delete_rev)` 全流程验证 `revision` 严格递增、`history` 倒序完整、不存在 revision 返回 `RevisionNotFound`、重开 SQLite 后 revision 续增不断档 |
| TC-2.1 | `velox-config/tests/e2e_isolated.rs`（C7） | AC-1 / AC-3 | 隔离 E2E | `GET /api/v1/config/watch` 四分支（缺省 revision 立即返、非法参数 400、相等挂起时无关 namespace 写入不误唤醒、目标 namespace 写入 500ms 内唤醒并返回新值、过旧/过大 revision 立即纠正、超时空转 200）；挂起期间 `velox_config_watch_active_connections == 1` 且唤醒后归 0；业务限流 429 饱和期间 watch 正常唤醒且不占业务信号量 |
| TC-3.1 | `velox-config/tests/e2e_isolated.rs`（C8） | AC-2 / AC-4 | 隔离 E2E + 子进程 | `GET .../history?limit=2` 与非法 limit 400；`POST .../rollback` 恢复旧值并唤醒挂起 watch；回滚未知 revision 返回 404 `revision_not_found`；真实 `velox-config` binary 子进程存在挂起 `timeout_secs=30` 的 watch 请求时发送 `SIGINT`，3s 内退出码 0 干净结束 |
| TC-4.1 | 全仓 CI + System E2E | AC-5 | 全量 | 四条 Cargo CI 门槛 + `velox-demo/scripts/acceptance.sh` 零回归 |
