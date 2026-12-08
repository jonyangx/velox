# ADR 0012：三件套统一 API Token 鉴权中间件（velox-common::auth）

- 状态：已接受
- 日期：2026-12-08
- 决策人：009-control-plane-auth feature（规格 `velox-mono/docs/specs/009-control-plane-auth/`）
- 关联：ADR 0003（velox-common 通用基础库）、ADR 0007（velox-client 预留 header 注入点）、ADR 0009（全链路可观测性）、`velox-mono/docs/subsystems.md`、`velox-mono/docs/development.md`
- 编号说明：按 `velox-mono/docs/adr/` 实际最大编号 `0011` 顺延取 `0012`

## 背景

目前 `velox-config`（配置写删回滚）、`velox-registry`（服务注册/心跳/注销）与 `velox-mesh` 管理面（`:8101` 插件启停/保护态势/熔断复位）均未启用鉴权。在多业务容器或少量宿主机内网部署中，误操作或越权调用即可篡改全局配置、伪造服务实例或停用网关插件。同时，`velox-client` 五语 SDK 在 ADR 0007 中已预留自定义 Header 注入点与凭据脱敏日志红线，服务端只需沉淀一套轻量、统一、零回归的 API Token 鉴权基建即可闭环。

## 决策（D1～D6）

| # | 决策 | 内容 |
|---|------|------|
| D1 | **Common-First 沉淀至 `velox-common/src/auth/`** | 新增共享 `AuthConfig`（自定义 `Debug` 脱敏防日志泄露）、ENV 覆盖辅助 `apply_auth_env`、常量时间比对 `constant_time_eq`、`AuthGuard`、`AuthScope` 与 axum 中间件 `auth_middleware`（复用既有 `http-obs` 特性，**零新增外部依赖**）。 |
| D2 | **默认关闭零回归 + 生产 ENV 注入** | 各子系统新增 `[auth]` 节（`enabled = false`、`tokens = []`、`protect_reads = false`），支持 `VELOX_<CRATE>__AUTH__{ENABLED,TOKENS,PROTECT_READS}` 覆盖；遵循开发规范 6，生产 Token 走环境变量注入不入库；`enabled = true` 但无有效非空 Token 时启动期 fail-fast。 |
| D3 | **双标准 Header + 多 Token 平滑轮换 + 常量时间比对** | 同时支持 `Authorization: Bearer <token>`（大小写不敏感 `Bearer ` 前缀）与 `X-Velox-Token: <token>`；配置支持多个 Token 同时有效，便于零停机平滑轮换；使用无分支异或累加常量时间比对防时序侧信道；失败统一返回 `401 Unauthorized` + `WWW-Authenticate: Bearer` + `{"code": "unauthorized", "message": "missing or invalid authentication token"}`。 |
| D4 | **分面保护范围与 `/healthz` 豁免** | `velox-mesh` 管理面（`:8101`）采用 `AllExceptHealthz`（除 `/healthz` 外全部运维接口与 `/metrics` 均鉴权；数据面 `:8100` 不受影响）；`velox-config`（`:8200`）与 `velox-registry`（`:8300`）默认 `WriteOnly`（保护 `POST/PUT/DELETE/PATCH` 写变更面，放行只读拉取、`/watch`、`/metrics` 与 `/healthz`），并可通过 `protect_reads = true` 一键升级为 `AllExceptHealthz`。 |
| D5 | **Mesh 控制面客户端可选 Token 携带** | `velox-mesh` 的 `[registry]` 与 `[config_center]` 新增可选 `auth_token`（默认空，自定义脱敏，支持 `VELOX_MESH__REGISTRY__AUTH_TOKEN` / `VELOX_MESH__CONFIG_CENTER__AUTH_TOKEN`），非空时出站请求自动附加 `Authorization: Bearer <token>`，确保控制面开启 `protect_reads = true` 时三件套无缝互通。 |
| D6 | **凭据日志红线** | `AuthConfig` 与 `auth_token` 禁止以明文出现在任何 `Debug` 输出、启动日志或 401 拒绝告警日志中；401 日志仅记方法与路径。 |

## 后果

- **正面**：三件套补齐基础安全防线；多 Token 平滑轮换免停机；完全兼容 `velox-client` 预留的 Header 注入点；零新增外部依赖、零回归。
- **负面 / 取舍**：静态多 Token 面向单机/少量宿主机轻量化场景，不包含多租户 RBAC、JWT 签发与跨机 mTLS（mTLS 仍归后续传输层安全演进）。
