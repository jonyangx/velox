# ADR 0013：实例 `DRAINING` 无损上下线、元数据灰度/同区优先路由与统一运维 CLI

- 状态：已接受
- 日期：2026-12-09
- 决策人：010-draining-and-metadata-routing feature（规格 `velox-mono/docs/specs/010-draining-and-metadata-routing/`）
- 关联：ADR 0008（mesh 流量韧性与 Watch 发现）、ADR 0011（mesh 动态策略热更新）、ADR 0012（三件套统一 API Token 鉴权）、`velox-mono/docs/subsystems.md`、`velox-mono/docs/architecture.md`
- 编号说明：按 `velox-mono/docs/adr/` 实际最大编号 `0012` 顺延取 `0013`

## 背景

阶段一与阶段二已补齐流量保护、可观测性、配置 Watch 与控制面鉴权，但日常发布运维仍有三处体验断层：

1. **发版缺摘流态**：`velox-registry` 实例只有 `HEALTHY / REMOVED` 两态；优雅发版需要先停止新流量切入、等待存量请求处理完再注销进程。
2. **缺灰度与同区优先路由**：`velox-mesh` 尚未利用 `velox-registry` 已存的实例 `metadata`（`version`、`zone`、`env` 等），无法按请求头或声明规则做灰度分流，多宿主机场景下也缺少同区优先（Locality-aware）路由。
3. **运维分散手敲 `curl`**：日常查路由、摘流、改配置、回滚、查保护/复位与发起链路探测分散在 `:8100/:8101/:8200/:8300` 四个端口，缺乏统一命令行入口。

## 决策（D1～D6）

| # | 决策 | 内容 |
|---|------|------|
| D1 | **Registry 三态生命周期与向后兼容** | `velox-registry` 实例新增 `draining: bool`（默认 `false`），生命周期升级为 `HEALTHY ↔ DRAINING → REMOVED`；新增 `PUT /api/v1/registry/services/{name}/instances/{id}/status`（body `{"status": "draining" \| "healthy"}`，走写穿落盘、递增 `version` 并唤醒 watch）；`InstanceView` 增量返回 `status`（`"healthy" \| "draining" \| "unhealthy"`），且 `draining == true` 时 `healthy = false`——**既有 `?healthy=true` 与 `watch` 消费者天然兼容、立刻停止给摘流实例派发新流量**；心跳续约保持 `draining` 态不变，重启恢复的 `PersistedInstance` 以 `#[serde(default)] draining: bool` 兼容旧快照。 |
| D2 | **Mesh 零破坏保存实例元数据** | 保持 `Endpoint { instance_id, address, port }` 零字段变更；`Discovery` 内部新增 `metadata: RwLock<HashMap<Uuid, BTreeMap<String, String>>>`（随 `refresh()` / `run_watcher()` 同步更新并清理离线实例，提供 `#[doc(hidden)] set_instance_metadata` 测试缝）。 |
| D3 | **同区优先（Locality-aware）与兜底回退** | `[load_balancer]` 新增可选 `preferred_zone: String`（默认空，支持 `VELOX_MESH__LOAD_BALANCER__PREFERRED_ZONE`）；非空时在候选健康实例中优先筛选 `metadata["zone"] == preferred_zone`，若同区无可用实例则自动回退至其他区域健康实例（零中断兜底）。 |
| D4 | **请求头灰度与声明式路由规则** | `velox-mesh` 支持两层元数据路由（均支持 `velox-config` `DynamicGovernancePolicy` 热更新）：① 显式请求头匹配：`X-Velox-Route-Version`（匹配 `metadata.version`）、`X-Velox-Route-Zone`（匹配 `metadata.zone`）、`X-Velox-Route-Match`（`k=v,k2=v2` 精确匹配）；② 声明式 `[routing.services.<name>]`（`header_rules` 按请求头匹配目标标签集合；`fallback_to_any` 默认 `true`，无匹配健康实例时回退全量健康实例防雪崩，设为 `false` 时返回 `404 no_healthy_instance`）。 |
| D5 | **零新增外部依赖 + 符合宪章目录布局** | 不新增顶层 crate 目录（严守宪章 Clarifications #5），统一运维 CLI 以 `scripts/veloxctl.sh` 落位于既有 `scripts/` 目录（封装 `curl` + `jq`，原生支持 `VELOX_TOKEN` / `--token` 鉴权头），零新增 Rust 依赖。 |
| D6 | **全量零回归** | 默认未配置 `preferred_zone` / `[routing]` 且实例未摘流时，行为与现网逐字节一致；001 探测与 002 多协议零影响。 |

## 后果

- **正面**：支持标准无损发版（`drain` → 等待排空 → `deregister`）；多宿主机可开箱启用同区优先与灰度路由并经 `velox-config` 实时热更新；`scripts/veloxctl.sh` 统一全部日常运维操作。
- **负面 / 取舍**：`scripts/veloxctl.sh` 依赖宿主常见工具 `curl` 与 `jq`（与 `velox-demo/scripts/acceptance.sh` 一致）；复杂百分比流量拆分权重路由后续按需扩展 `DynamicGovernancePolicy`。
