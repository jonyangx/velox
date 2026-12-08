# 架构设计：三件套统一 API Token 鉴权中间件

> 变更身份：CHANGE_ID=009-control-plane-auth | 关联：`ADR 0012`、`01-requirements.md`、`03-test-cases.md`
> 状态：v1 定稿（实施基线）
> 路径约定：遵循宪章 §VIII，全文引用均采用项目相对路径。

---

## 1. 模块清单与零破坏兼容策略

| 路径 | 动作 | 核心职责 |
|------|------|----------|
| `velox-common/src/auth/mod.rs`、`lib.rs` | **新增/修改** | `AuthConfig`（脱敏 `Debug`）、`AuthGuard`、`AuthScope::{WriteOnly, AllExceptHealthz}`、`apply_auth_env`、`constant_time_eq`、`#[cfg(feature = "http-obs")] auth_middleware` |
| `velox-mesh/src/{config,api,main}.rs`、`tests/auth.rs` | 修改/新增 | `Config.auth`、`RegistryConfig.auth_token`、`ConfigCenterConfig.auth_token`；保留 `api::admin_router(rt)` 兼容，新增 `api::admin_router_with_auth(rt, auth_guard)`；`main.rs` 装配管理面鉴权与控制面出站 `Authorization: Bearer` 头 |
| `velox-registry/src/{config,api,main}.rs`、`tests/e2e_isolated.rs` | 修改 | `Config.auth`；保留 `api::router(state)` 兼容，新增 `api::router_with_auth(state, auth_guard)`；`main.rs` 装配；新增 R7 隔离 E2E |
| `velox-config/src/{config,api,main}.rs`、`tests/e2e_isolated.rs` | 修改 | `Config.auth`；保留 `api::router` / `router_with_shutdown` 兼容，新增 `api::router_with_shutdown_and_auth(store, max, shutdown, auth_guard)`；`main.rs` 装配；新增 C9 隔离 E2E |

## 2. 中间件叠层顺序

三件套均将 `auth_middleware` 置于 `trace_middleware` **之内**（`trace` 最外层）：
- 401 响应同样携带 `traceparent` 与 `x-request-id`，且 401 告警日志自动关联 `trace_id`；
- 在 `velox-config` 中，`auth_middleware` 置于 `limit_routes` **之外**（未授权请求直接 401 拦截，不消耗业务并发信号量！）。
