# ADR 0010：velox-config 长轮询 Watch、持久化版本历史与一键回滚

- 状态：已接受
- 日期：2026-12-08
- 决策人：007-config-watch-and-history feature（需求与架构 `velox-mono/docs/specs/007-config-watch-and-history/`）
- 关联：ADR 0004（config SQLite 存储）、ADR 0009（全链路可观测性）、`velox-mono/docs/subsystems.md`、`velox-mono/docs/architecture.md`
- 编号说明：按 `velox-mono/docs/adr/` 实际最大编号 `0009` 顺延取 `0010`

## 背景

`velox-config` 已具备 SQLite 单文件存储、namespace 快照 TTL 缓存、并发限流与 Prometheus `/metrics`，但作为微服务体系的权威配置中心仍存在两项关键断层：

1. **无变更推送（Watch）**：消费方（业务服务与后续 `velox-mesh` 动态策略加载）只能周期轮询，既增加无效读负载，又存在配置生效延迟。
2. **无版本历史与回滚**：写错或误删关键配置后无法追溯历史变更，也无法一键回滚至指定 revision。

## 决策（D1～D6）

| # | 决策 | 内容 |
|---|------|------|
| D1 | **同库不可变历史表 `config_history`** | 既有 `config(namespace, key, value, updated_at) WITHOUT ROWID` 表结构保持不变（零迁移风险）；新增同库表 `config_history(revision INTEGER PRIMARY KEY AUTOINCREMENT, namespace, key, action, value, updated_at)`，每次 `put`/`delete`/`rollback` 在同一 SQLite 事务内原子写入 `config` 并追加一条历史记录，以 `last_insert_rowid()` 作为全局单调递增且跨重启持久的 `revision`。 |
| D2 | **Watch 四分支语义对齐 `velox-registry`** | 新增 `GET /api/v1/config/watch?namespace={ns}&revision={r}&timeout_secs={t}`：`timeout_secs` 缺省 30、合法域 `1..=300`；缺省 `revision` 立即返回快照；`revision != current` 立即返回最新快照纠正游标；`revision == current` 挂起等待（`tokio::sync::watch` 广播唤醒 / 超时 200 / 优雅关停唤醒）。指定 `namespace` 时仅当该命名空间确有变更才唤醒，过滤无关命名空间的噪音更新。 |
| D3 | **Watch 独立于短请求并发限流池** | 长轮询连接会挂起至多 300s，若计入 `max_concurrent_requests`（默认 10）会饿死普通读写请求；故 `/api/v1/config/watch` 注册在 `limit_routes` 之外，并通过 Prometheus Gauge `velox_config_watch_active_connections`（RAII 计数）进行独立可观测监控。 |
| D4 | **回滚即前向追加（不可变审计链）** | `POST /api/v1/config/{namespace}/{key}/rollback`（`{"revision": N}`）将目标历史版本的 `value` 恢复（或当目标记录为 `delete` 时删除该 key），并在 `config_history` 中追加一条 `action = "rollback"` 的新 revision，不删改既有历史记录，同时驱逐缓存并唤醒 watch 订阅者。 |
| D5 | **优雅关停唤醒挂起 Watch** | 保留 `api::router(store, max_concurrent_requests)` 向后兼容签名；新增 `api::router_with_shutdown(store, max_concurrent_requests, shutdown)` 供 `main.rs` 接入 `ctrl_c` 广播，收到关停信号立即返回当前快照 200，不阻塞退出。 |
| D6 | **零新增外部依赖** | 完全复用既有 `rusqlite`、`tokio::sync::watch`、`axum`、`velox-common`，不新增任何 `[workspace.dependencies]` 条目。 |

## 备选方案（已否决）

| 备选 | 否决理由 |
|------|----------|
| 仅在内存中维护 revision（重启归零） | 客户端持旧 revision 在服务端重启后可能发生版本号碰撞，且无法与历史回滚版本号对齐；复用 SQLite `AUTOINCREMENT` 天然单调持久化。 |
| 使用 SSE / WebSocket 推送变更 | 违背控制面统一 HTTP+JSON 契约与 `velox-registry` v0.2 长轮询范式，增加代理/客户端适配成本。 |
| 让 watch 共享业务 `max_concurrent_requests` 信号量 | 少量长轮询订阅者即可占满默认 10 并发池，导致所有配置读写返回 429。 |

## 后果

- **正面**：配置中心具备毫秒级变更推送与完整审计回滚能力，为下一阶段 `velox-mesh` 动态热加载治理策略奠定基础；老库零迁移成本；既有 6 端点契约零变更。
- **负面 / 取舍**：长运行高写频场景下 `config_history` 会随写入线性增长（轻量单机场景可控，后续如需裁剪可另增按条数/天数保留策略）。

## 参考

- 规格套件：`velox-mono/docs/specs/007-config-watch-and-history/01-requirements.md`、`02-architecture.md`、`03-test-cases.md`
- 前置 ADR：`velox-mono/docs/adr/0004-config-sqlite-storage.md`、`velox-mono/docs/adr/0009-observability-metrics-trace.md`
