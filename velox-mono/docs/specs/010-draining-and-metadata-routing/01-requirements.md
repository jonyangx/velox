# 需求分析：实例 `DRAINING` 无损上下线、元数据灰度/同区路由与统一运维 CLI

> 变更身份：CHANGE_ID=010-draining-and-metadata-routing | 风险档=Standard
> 关联 ADR：`velox-mono/docs/adr/0013-draining-and-metadata-routing.md`（已接受）
> 状态：已冻结（v1 定稿）
> 路径约定：遵循宪章 §VIII，全文引用均采用项目相对路径。

---

## 1. 功能需求

- **FR-1 `velox-registry` 实例 `DRAINING` 状态与切换端点**：
  - 新增 `PUT /api/v1/registry/services/{name}/instances/{id}/status`（body `{"status": "draining" | "healthy"}`；非法状态值 400 `invalid_parameter`；不存在返回 404 `service_not_found`/`instance_not_found`；受 `[auth]` 写保护）；
  - 切换状态触发写穿落盘（失败 500 `persist_failed`）、递增 `version` 并唤醒挂起中的 `watch`；
  - `InstanceView` 增量返回 `status`（`"healthy" | "draining" | "unhealthy"`），处于 `draining` 时 `healthy == false`（`?healthy=true` 自动排除，mesh 毫秒级摘流）；
  - 心跳续约不改变 `draining` 标记；快照持久化保留 `draining` 字段并向后兼容旧快照文件（缺省 `false`）。
- **FR-2 `velox-mesh` 同区优先（Locality-aware）路由**：
  - `[load_balancer]` 新增 `preferred_zone: String`（默认空，支持 `VELOX_MESH__LOAD_BALANCER__PREFERRED_ZONE`）；
  - 当 `preferred_zone` 非空且存在 `metadata["zone"] == preferred_zone` 的健康候选实例时优先在该子集内选例；同区无可用实例时自动回退至跨区健康实例。
- **FR-3 `velox-mesh` 请求头与声明式元数据灰度路由**：
  - 支持入站请求头 `X-Velox-Route-Version`（匹配 `metadata.version`）、`X-Velox-Route-Zone`（匹配 `metadata.zone`）、`X-Velox-Route-Match`（`k=v,k2=v2`）；
  - 新增 `[routing.services.<name>]`（含 `fallback_to_any` 默认 `true` 与 `rules: [{ header, value, match_labels }]`）并纳入 `DynamicGovernancePolicy` 支持经 `velox-config` Watch 热更新；
  - 路由匹配在 Outlier 过滤后、LB 选例前生效（同区优先与灰度规则均尊重 Outlier 异常摘除）；无匹配实例时按 `fallback_to_any` 决定回退全量健康实例或返回 `404 no_healthy_instance`。
- **FR-4 统一运维 CLI（`scripts/veloxctl.sh`）**：
  - 落位于既有 `scripts/` 目录，支持 `VELOX_TOKEN` / `--token` 自动注入 `Authorization: Bearer` 头与覆盖三件套地址；
  - 覆盖高频命令：`status`、`routes`、`services`、`instances`、`drain`、`undrain`、`config get|put|del|history|rollback`、`protection`、`reset`、`plugins`、`probe`、`metrics`、`help`。
- **FR-5 零回归**：默认配置下所有既有 API、单测、隔离 E2E 与 `velox-demo/scripts/acceptance.sh` 行为完全兼容。

## 2. 验收标准（AC-1 ~ AC-5）

- **AC-1（Registry DRAINING）**：注册实例后切换为 `draining` → `?healthy=true` 不返回该实例、全量列表返回 `status="draining", healthy=false`、唤醒挂起 watch；继续发心跳仍保持 `draining`；重启从快照恢复仍为 `draining`；切回 `healthy` 后恢复接流。
- **AC-2（Mesh 同区优先与回退）**：配置 `preferred_zone="az-a"`，存在 `az-a` 与 `az-b` 实例时连续请求 100% 落入 `az-a`；`az-a` 下线或被摘除后自动无缝回退到 `az-b`。
- **AC-3（Mesh 灰度路由与热更新）**：通过 `X-Velox-Route-Version: v2`、`X-Velox-Route-Match: env=canary` 及经 `velox-config` 动态下发的 `routing` 规则精确命中带对应 metadata 的实例；测试 `fallback_to_any=true`（回退健康实例）与 `fallback_to_any=false`（返 404 `no_healthy_instance`）。
- **AC-4（`scripts/veloxctl.sh`）**：`bash -n scripts/veloxctl.sh` 语法无误，`--help` 正常退出 0，实测命令可正常编排（`status`/`drain`/`config` 等）。
- **AC-5（全仓门槛）**：四条 Cargo CI 门槛 + `velox-demo/scripts/acceptance.sh` 全绿。
