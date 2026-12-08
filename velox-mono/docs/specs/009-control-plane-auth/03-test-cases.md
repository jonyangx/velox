# 测试用例（v1 定稿）：三件套统一 API Token 鉴权中间件

> 变更身份：CHANGE_ID=009-control-plane-auth | 对齐：`01-requirements.md`（AC-1~AC-5）、`02-architecture.md`
> 状态：v1 定稿（冻结基线）
> 路径约定：遵循宪章 §VIII，全文引用均采用项目相对路径。

---

## 1. 用例清单

| TC | 落位 | AC | 类型 | 核心断言 |
|----|------|----|------|----------|
| TC-1.1 | `velox-common/src/auth/mod.rs` | AC-1 | 单测 | 常量时间比对、多 Token 平滑轮换、`Bearer`/`bearer` 与 `X-Velox-Token` 提取、`validate()` fail-fast、`apply_auth_env` 解析、`Debug` 脱敏不含原文 |
| TC-2.1 | `velox-mesh/tests/auth.rs` | AC-2 | 隔离 E2E | 管理面启用多 Token 鉴权：`/healthz` 豁免 200，`/status`/`/protection`/`/metrics`/`POST .../reset` 无 Token 或错 Token 返 401 `unauthorized` + `WWW-Authenticate: Bearer`，带任一合法 Token（`Bearer` 或 `X-Velox-Token`）返 200；数据面 `/proxy` 正常不受影响；内存日志确认不泄露 Token 原文；`auth_token` 正确附带至出站 Registry/Config 请求 |
| TC-3.1 | `velox-registry/tests/e2e_isolated.rs`（R7） | AC-3 | 隔离 E2E | `WriteOnly` 拦截注册/心跳/注销 401、放行只读与 `/metrics`/`/healthz`；多 Token 轮换均 200；`protect_reads=true` 时 `/services`/`/metrics` 也返 401、仅 `/healthz` 放行；子进程 `enabled=true` 无 Token 启动 fail-fast |
| TC-4.1 | `velox-config/tests/e2e_isolated.rs`（C9） | AC-4 | 隔离 E2E | `WriteOnly` 拦截 `PUT`/`DELETE`/`POST .../rollback` 401、放行 `GET`/`/watch`/`/metrics`/`/healthz`；`protect_reads=true` 时 `GET`/`/metrics` 返 401、仅 `/healthz` 放行；子进程 `enabled=true` 无 Token 启动 fail-fast |
| TC-5.1 | 全仓 CI + System E2E | AC-5 | 全量 | 四条 Cargo CI 门槛 + `velox-demo/scripts/acceptance.sh` 全绿 |
