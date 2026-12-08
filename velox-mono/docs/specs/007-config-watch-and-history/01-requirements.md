# 需求分析：velox-config 长轮询 Watch、版本历史与一键回滚

> 变更身份：CHANGE_ID=007-config-watch-and-history | 风险档=Standard
> 关联 ADR：`velox-mono/docs/adr/0010-config-watch-and-history.md`（已接受）
> 状态：已冻结（v1 定稿）
> 路径约定：遵循宪章 §VIII，全文引用均采用项目相对路径。

---

## 1. 目标

1. 为 `velox-config` 增加持久化全局单调 `revision` 与不可变变更历史表 `config_history`；
2. 新增 `GET /api/v1/config/watch` 长轮询端点（支持全量或单 namespace 订阅，四分支语义对齐 `velox-registry` v0.2）；
3. 新增 `GET /api/v1/config/{namespace}/{key}/history` 与 `POST /api/v1/config/{namespace}/{key}/rollback` 实现审计追溯与一键回滚；
4. 补充 `velox_config_watch_active_connections` 指标与优雅关停唤醒，保证既有配置读写删、缓存、并发限流与 `/metrics` 零回归。

---

## 2. 功能需求

- **FR-1 事务级单调 Revision 与历史记录**：每次 `put`、实际命中的 `delete` 与 `rollback` 在同一 SQLite 事务内原子更新 `config` 表并向 `config_history` 追加记录，生成全局单调递增 `revision`（重启不归零）；无数据变化的 `delete` 不生成历史也不推进 `revision`。
- **FR-2 长轮询 Watch（`GET /api/v1/config/watch`）**：
  - 查询参数：`namespace`（可选，指定时校验合法字符集，非法 400 `invalid_namespace`）、`revision`（可选 `u64`，非法 400 `invalid_parameter`）、`timeout_secs`（可选 `u64`，缺省 30，合法 `1..=300`，越界或非法 400 `invalid_parameter`）；
  - 四分支语义：缺省 `revision` 立即返回快照；`revision != current` 立即返回最新快照纠正游标；`revision == current` 挂起等待至目标变更、超时或优雅关停（均返回 HTTP 200）；
  - 单 namespace 过滤：指定 `namespace` 时，其他 namespace 的写删不得误唤醒挂起订阅者；
  - 独立于 `max_concurrent_requests` 短请求限流池，并通过 `velox_config_watch_active_connections` Gauge 暴露当前挂起数。
- **FR-3 版本历史查询（`GET /api/v1/config/{namespace}/{key}/history`）**：
  - 支持 `?limit={n}`（缺省 20，合法 `1..=200`，越界/非法 400 `invalid_parameter`），按 `revision DESC` 返回历史列表（含 `revision`、`action`、`value`、`updated_at`）；无记录时返回空数组（200）。
- **FR-4 一键回滚（`POST /api/v1/config/{namespace}/{key}/rollback`）**：
  - 请求体 `{"revision": <u64>}`；目标 revision 不属于该 `(namespace, key)` 或不存在时返回 404 `revision_not_found`；
  - 回滚成功时恢复对应值（若目标记录为 `delete` 则删除当前键），追加一条 `action="rollback"` 的新 revision，驱逐缓存并唤醒 watch 订阅者，返回 `200 {"ok": true, "revision": <new>, "rolled_back_to": <target>}`。
- **FR-5 零回归与优雅退出**：既有 API、错误码、并发限流 429 与 `/metrics` 豁免语义完全不变；收到 `SIGINT` 时立即唤醒全部挂起 watch 请求并优雅退出。

---

## 3. 验收标准（AC-1 ~ AC-5）

- **AC-1（Watch 四分支与 namespace 过滤）**：缺省 revision 立即返回；非法参数（`timeout_secs=0/301`、非数字 revision、非法 namespace）返回 400；相等 revision 挂起时，无关 namespace 写入不误唤醒，目标 namespace 写入/删除/回滚在 500ms 内即时唤醒返回新 revision 与新值；过旧/过大 revision 立即纠正；超时空转返回 200；挂起期间 `velox_config_watch_active_connections == 1`，退出后归 0。
- **AC-2（历史与回滚闭环）**：对同一 key 连续写入 v1 → v2 → 删除 → 回滚至 v1，验证 `history` 按 `revision DESC` 完整记录四条（含 `rollback`），`GET` 读回 v1，且重启打开同一 SQLite 后 revision 保持单调续增、历史不丢失；回滚不存在 revision 返回 404 `revision_not_found`。
- **AC-3（限流隔离）**：挂起 watch 不占用业务并发限流池，业务并发池饱和返回 429 期间，已有 watch 仍正常唤醒且 `/metrics` 返回 200。
- **AC-4（优雅退出）**：真实 `velox-config` binary 子进程有挂起 `timeout_secs=30` 的 watch 请求时发送 `SIGINT`，3s 内退出码 0 干净结束。
- **AC-5（零回归）**：四条 Cargo CI 门槛与 `velox-demo/scripts/acceptance.sh` 全绿。
