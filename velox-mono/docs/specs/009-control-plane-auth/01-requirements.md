# 需求分析：三件套统一 API Token 鉴权中间件

> 变更身份：CHANGE_ID=009-control-plane-auth | 风险档=Standard
> 关联 ADR：`velox-mono/docs/adr/0012-control-plane-auth.md`（已接受）
> 状态：已冻结（v1 定稿）
> 路径约定：遵循宪章 §VIII，全文引用均采用项目相对路径。

---

## 1. 功能需求

- **FR-1 `velox-common` 统一鉴权组件**：提供 `AuthConfig`（`enabled=false`、`tokens=[]`、`protect_reads=false`，自定义脱敏 `Debug`）、`validate()`（`enabled=true` 且无有效非空 Token 时 fail-fast）、`apply_auth_env`（支持 `VELOX_<CRATE>__AUTH__{ENABLED,TOKENS,PROTECT_READS}`）、`AuthGuard`（常量时间比对、多 Token 平滑轮换、支持 `Authorization: Bearer <t>` 与 `X-Velox-Token: <t>`）与 axum `auth_middleware`。
- **FR-2 统一 401 错误契约与日志脱敏**：鉴权失败一律返回 HTTP `401 Unauthorized`、`WWW-Authenticate: Bearer`、`{"code": "unauthorized", "message": "missing or invalid authentication token"}`；任何日志/Debug 严禁泄露 Token 原文。
- **FR-3 `velox-mesh` 管理面鉴权与控制面出站携带**：管理面（`:8101`）启用 `[auth]` 后保护除 `/healthz` 外全部端点（含 `/metrics`、`/routes`、`/status`、`/plugins`、`/protection`）；数据面（`:8100`）不受管理面鉴权影响；`[registry].auth_token` 与 `[config_center].auth_token` 非空时出站请求自动附加 `Authorization: Bearer <token>`。
- **FR-4 `velox-config` 与 `velox-registry` 控制面鉴权**：默认 `protect_reads = false` 时仅拦截 `POST/PUT/DELETE/PATCH` 写操作（放行 `GET/HEAD/OPTIONS`、`/healthz`、`/metrics`、`/watch`）；`protect_reads = true` 时保护除 `/healthz` 外全部端点。
- **FR-5 零回归**：默认 `auth.enabled = false` 时所有既有 API 签名、单测、隔离 E2E 与 `velox-demo/scripts/acceptance.sh` 完全零变更。

## 2. 验收标准（AC-1 ~ AC-5）

- **AC-1（`velox-common::auth` 单测）**：常量时间比对正确、多 Token 轮换均通过、`Bearer`（大小写不敏感）与 `X-Velox-Token` 均支持、空串/含空白/缺失 Token 拒绝、`AuthConfig::validate` fail-fast、`Debug` 输出不含 Token 原文。
- **AC-2（`velox-mesh` 鉴权）**：开启后 `:8101/healthz` 仍 200，`:8101/api/v1/mesh/status` / `/protection` / `/plugins/.../enable` / `/metrics` 无 Token 或错 Token 返回 401 `unauthorized`、带任一合法 Token 返回 200，且数据面 `:8100/proxy/...` 正常转发不受影响；出站连开启 `protect_reads` 的 Mock Registry/Config 时携带 `auth_token` 正常同步。
- **AC-3（`velox-registry` 鉴权）**：默认 `WriteOnly` 模式下注册/心跳/注销无 Token 返 401、带合法 Token 成功，只读 `/services`、`/watch`、`/metrics`、`/healthz` 放行；开启 `protect_reads = true` 后 `/services` 与 `/metrics` 无 Token 返 401、仅 `/healthz` 放行。
- **AC-4（`velox-config` 鉴权）**：默认 `WriteOnly` 模式下 `PUT`/`DELETE`/`POST .../rollback` 无 Token 返 401、带合法 Token 成功，`GET` 与 `/metrics` 放行；开启 `protect_reads = true` 后 `GET` 与 `/metrics` 无 Token 返 401、仅 `/healthz` 放行。
- **AC-5（全仓门槛）**：四条 Cargo CI 门槛 + `velox-demo/scripts/acceptance.sh` 全绿。
