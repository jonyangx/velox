# AGENTS.md —— velox-mesh（服务网关）

> 全局上下文见仓库根 `../AGENTS.md`。职责边界权威来源：`../velox-mono/docs/subsystems.md`。

## 定位与硬约束

宿主机级数据面网关（**per-host sidecar daemon**）。三条不可违反的约束：

1. **禁止打进业务容器镜像** —— 以宿主机 daemon 运行（systemd / 裸进程，`Restart=always`）；
2. 一台宿主机**一个** mesh 进程，服务该机**全部**业务容器（容器经 `localhost:8100` 接入）；
3. 数据面热路径**不依赖控制面存活** —— registry 不可达时用最后一次成功快照只读降级（WARN），启动时首拉失败仅告警、poller 持续重试。

**不做**：业务逻辑、registry 数据管理、配置存储分发、复杂路由（灰度/熔断属 v0.3+）、跨宿主机全局调度。

## 关键事实

- 端口：数据面 `0.0.0.0:8100`，管理面 `127.0.0.1:8101`（仅本机）；
- API（v0.1）：`GET /healthz`、`ANY /proxy/{service}[/...]`（轮询 LB）、管理面 `GET /api/v1/mesh/routes`、`GET /api/v1/mesh/status`；
- 发现：每 5s 从 registry 全量拉快照（`[registry].poll_secs`）；目标服务无健康实例 → `404 no_healthy_instance`；上游失败 → `502 upstream_error`；
- 配置：`config/velox-mesh.toml`，环境变量前缀 `VELOX_MESH__`；日志经 velox-common log 组件（`logs/velox-mesh.log`，默认 warn）；
- 源码布局：`src/main.rs`（装配）/ `config.rs` / `api.rs` / `discovery.rs`（快照轮询）/ `proxy.rs`（转发）。无 `tests/` 目录 —— 改动 discovery/proxy 逻辑时优先补集成测试（`tests/` 起真实服务，参照 velox-registry 的做法）。

## 项目记忆（截至 2026-11-27，动态信息，过时请更新）

- 本 crate 尚未经历独立 feature 流水（F1-F3 未改 mesh 代码，F2 明确"mesh 零改"；F4 仅机械替换日志依赖接入点 velox-log → velox-common，业务逻辑零改动）；
- 演进路线（勿跳跃实现）：v0.2 降级策略完善/最少连接 → v0.3 mTLS、路由热更新 → v0.4+ gRPC 代理、灰度；
- F4 已落地（2026-11-27）：`velox-log` 依赖已更名 velox-common（`velox_common::init` 接入方式不变）；
- 已知注意事项：`README.md` 的 API 示例必须有对应集成测试佐证（development.md §6）。
