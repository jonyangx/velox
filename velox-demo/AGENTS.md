# AGENTS.md —— velox-demo（示例与验收环境）

> 全局上下文见仓库根 `../AGENTS.md`。整体拓扑见 `README.md` 与 `../velox-mono/docs/architecture.md`。

## 定位

两个示例业务服务 + 单机容器化编排 + 端到端验收脚本，验证 mesh / registry / config 协同。**demo-provider / demo-consumer 是示例（非 velox 子系统）**：它们演示的是"业务服务如何接入 velox"（注册 + 心跳 + 经 mesh 转发 + 从 config 拉配置）。

- **demo-provider**（:9000）：问候语服务；注册并心跳（2~5s）；问候语模板优先从 config（`demo/greeting-template`）周期拉取，未配置用内置默认；
- **demo-consumer**（:9100）：不直连 provider，出口流量统一走 mesh `localhost:8100/proxy/demo-provider/*`。

## 关键命令（端口 8100/8101/8200/8300/9000/9001/9100 必须空闲）

```bash
bash velox-demo/scripts/acceptance.sh    # 一键端到端验收（编译+启动+全链路断言+自动收尾）
docker compose -f velox-demo/docker-compose.yml up --build -d   # 五容器单镜像，host 网络
```

- host 模式前置：Linux（host 网络模式）、`cargo`/`curl`/`jq`；core 三件套用 `scripts/run.sh start|stop`（registry → config → mesh 顺序）；
- docker 构建上下文 = **仓库根**（`Dockerfile` 在 velox-demo/，需 BuildKit）；五服务共用镜像、全部 `network_mode: host`，健康检查依赖 service_healthy 顺序；
- demo 服务均以**位置参数**传配置文件路径（如 `./target/debug/demo-provider velox-demo/provider/config/demo-provider.toml`）。

## 项目记忆（截至 2026-11-27，动态信息，过时请更新）

- demo-consumer 测试 `defaults_match_contract` 历史 flaky **已根治**（`434f0c1`，2026-11-27：配置测试统一 with_env_cleaned env 清理夹具；自验 demo-consumer 10 轮 + workspace 3 轮全绿）。若再见该测试失败，按新回归排查，不再按"既有 flaky"豁免；
- F1（addlog）在此落地：两个 demo 二进制接入日志库（F4 起为 velox-common log 组件；provider 默认 `logs/demo-provider.log`；同机第二实例须 `VELOX_PROVIDER__LOG__DIR=logs/demo-provider-2` 分目录）；
- dev-pipeline 纪律：demo 的既有 e2e/验收脚本**只运行不改**（F2 约束）——改 `acceptance.sh`/`run.sh` 属独立变更，需说明理由（先例：demo-hygiene 整备轮 `04dc9b1` 修 QA-1 SQLite 清理残留）；
- F4 已落地（2026-11-27）：demo 二进制日志依赖已更名 velox-common（`velox_common::init` 接入方式不变）。
