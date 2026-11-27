# AGENTS.md —— velox-registry（服务注册中心）

> 全局上下文见仓库根 `../AGENTS.md`。职责边界权威来源：`../velox-mono/docs/subsystems.md`。

## 定位与边界

服务实例的**唯一事实来源**：注册、心跳续约、TTL 超时自动剔除、健康/全量查询（供 mesh 拉快照）、实例元数据存储。

**不做**：流量转发（mesh 的事）、配置存储、调用链追踪、复杂治理规则、Raft/etcd/zone（v0.3+/范围外）。

## 关键事实

- 端口 `0.0.0.0:8300`；`config/velox-registry.toml`，环境变量前缀 `VELOX_REGISTRY__`；
- API（v0.2）：`GET /healthz`、`POST .../services/{name}/instances`（注册 → instance_id）、`PUT .../instances/{id}/heartbeat`、`DELETE .../instances/{id}`、`GET /api/v1/registry/services`、`GET .../instances?healthy=true`；
- **watch 长轮询（v0.2，F2 落地）**：`GET /api/v1/registry/watch?index={n}&timeout_secs={t}`；全局版本号单调递增（查询不触发、重启归零）；index 相等 → 挂起等变更/超时 200；不等 → 立即回快照并由响应内 index 纠正；timeout 缺省 30 上限 300，`0`/`301` → 400；优雅关停唤醒全部挂起请求；客户端断开即弃、重携原 index 重入；
- **持久化（v0.2）**：注册/注销/剔除**写穿**（失败 500 `persist_failed`，内存已生效）；心跳置脏标记、每 `flush_interval_secs` 合并刷盘；启动接客前从 `{data_dir}/registry/registry-state.json` 恢复，按本次配置 TTL 严格大于判定丢弃超时实例；
- 心跳：`heartbeat_ttl_secs` 默认 30，后台剔除扫描 `sweep_interval_secs` 默认 5；生命周期状态机见 `../velox-mono/docs/subsystems.md` registry 节；
- 源码布局：`src/main.rs`（装配）/ `config.rs` / `api.rs` / `registry.rs`（领域）/ `store.rs`（持久化）/ `error.rs` / `lib.rs`；
- 测试：`tests/`（`common/mod.rs` 夹具 + `persistence.rs` / `watch.rs` / `compat.rs`，起真实 HTTP 服务）—— 新 API 行为必须有集成测试佐证。

## 项目记忆（截至 2026-11-27，动态信息，过时请更新）

- F2 registry-persistence-watch 终态 **CONDITIONAL-DONE**（05-acceptance CONDITIONAL）：留痕未闭项①（e2e D 场景强杀兜底+端口预检）②（perf 心跳跨步轮转、稳定池零 404、样本 ≥1000）③（按冻结协议重跑 TC-38 交付 RQ-2 证据、阈值不降）——**均已结转上游决策，不要自行执行**；
- 历史提交：`af28e65`（F2 主实现）→ `d78061d`（e2e 端口注入与测试环境竞态修复）；
- 演进路线：v0.3 多节点仲裁（Raft）/ etcd 后端适配 → v0.4+ 多机房 zone 感知；push 模式按 architecture.md §3.3 留待 v0.3+；
- F4 log-to-common 已 DONE（2026-11-27）：日志依赖已更名 velox-common（`velox_common::init` 接入方式不变；tests 夹具同步经 `velox_common::LogConfig/ResolvedLevel`）。
