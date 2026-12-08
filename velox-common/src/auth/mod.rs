//! 三件套统一 API Token 鉴权基础组件（009-control-plane-auth / ADR 0012）。
//!
//! 设计要点：
//! - 零新增外部依赖，纯标准库常量时间比对防时序侧信道；
//! - 支持多 Token 并存以实现零停机平滑轮换；
//! - 同时识别 `Authorization: Bearer <token>`（前缀大小写不敏感）与 `X-Velox-Token: <token>`；
//! - 凭据脱敏红线：[`AuthConfig`] 自定义 `Debug` 绝不打印 Token 原文，401 告警仅记方法与路径。

use std::fmt;
use std::sync::Arc;

use serde::Deserialize;

/// 自定义 Token 请求头名（小写）。
pub const VELOX_TOKEN_HEADER: &str = "x-velox-token";

/// 统一 API Token 鉴权配置（可直接嵌入各子系统 `[auth]` 配置节）。
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct AuthConfig {
    /// 是否启用鉴权；默认 false（零回归）
    pub enabled: bool,
    /// 合法 Token 列表（支持多 Token 平滑轮换；生产推荐经环境变量注入，不入库）
    pub tokens: Vec<String>,
    /// 对控制面（config/registry）是否同时保护只读接口与 `/metrics`；默认 false（仅保护写变更面）
    pub protect_reads: bool,
}

/// 凭据脱敏 `Debug`：严禁把 Token 原文输出至日志或错误堆栈。
impl fmt::Debug for AuthConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthConfig")
            .field("enabled", &self.enabled)
            .field("tokens_count", &self.tokens.len())
            .field("protect_reads", &self.protect_reads)
            .finish()
    }
}

impl AuthConfig {
    /// 启动期 fail-fast 校验：
    /// - 任一 Token 不得为空或含首尾空白（防止配置失误）；
    /// - `enabled = true` 时必须至少配置 1 个合法 Token。
    pub fn validate(&self) -> Result<(), String> {
        for (idx, tok) in self.tokens.iter().enumerate() {
            if tok.is_empty() || tok.trim() != tok {
                return Err(format!(
                    "auth.tokens[{idx}] 非法：Token 不得为空或包含首尾空白"
                ));
            }
        }
        if self.enabled && self.tokens.is_empty() {
            return Err(
                "auth.enabled=true 但 auth.tokens 为空：至少需配置一个非空 API Token".to_string(),
            );
        }
        Ok(())
    }
}

/// 解析逗号分隔的 Token 列表（用于 `VELOX_<CRATE>__AUTH__TOKENS` 环境变量覆盖）。
pub fn parse_token_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// 按统一命名约定从环境变量覆盖 [`AuthConfig`]：
/// - `VELOX_<CRATE>__AUTH__ENABLED`（`"true"`/`"false"`/`"1"`/`"0"`）
/// - `VELOX_<CRATE>__AUTH__TOKENS`（逗号分隔）
/// - `VELOX_<CRATE>__AUTH__PROTECT_READS`（`"true"`/`"false"`/`"1"`/`"0"`）
pub fn apply_auth_env(cfg: &mut AuthConfig, crate_upper: &str) -> Result<(), String> {
    apply_auth_env_with(cfg, crate_upper, |k| std::env::var(k).ok())
}

/// 可注入读取源的 ENV 覆盖实现（供并发安全单测使用）。
pub fn apply_auth_env_with<F>(
    cfg: &mut AuthConfig,
    crate_upper: &str,
    mut get_env: F,
) -> Result<(), String>
where
    F: FnMut(&str) -> Option<String>,
{
    let k_enabled = format!("VELOX_{crate_upper}__AUTH__ENABLED");
    if let Some(raw) = get_env(&k_enabled).filter(|v| !v.is_empty()) {
        cfg.enabled = parse_bool(&k_enabled, &raw)?;
    }
    let k_tokens = format!("VELOX_{crate_upper}__AUTH__TOKENS");
    if let Some(raw) = get_env(&k_tokens) {
        // 显式设置（含空串）直接覆写，由 validate() 统一把关 fail-fast
        cfg.tokens = parse_token_list(&raw);
    }
    let k_reads = format!("VELOX_{crate_upper}__AUTH__PROTECT_READS");
    if let Some(raw) = get_env(&k_reads).filter(|v| !v.is_empty()) {
        cfg.protect_reads = parse_bool(&k_reads, &raw)?;
    }
    Ok(())
}

fn parse_bool(key: &str, raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => Err(format!("非法 {key}：'{raw}'（期望 true/false/1/0）")),
    }
}

/// 常量时间字节比较（防时序侧信道，零外部依赖）。
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// 保护范围策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthScope {
    /// 仅保护写/变更类方法（`POST`/`PUT`/`DELETE`/`PATCH`）；放行 `GET`/`HEAD`/`OPTIONS` 与 `/healthz`
    WriteOnly,
    /// 保护除 `/healthz` 外的全部接口与方法（含 `/metrics` 与只读查询）
    AllExceptHealthz,
}

/// 运行时鉴权守卫（可克隆/共享，脱敏 `Debug`）。
#[derive(Clone)]
pub struct AuthGuard {
    enabled: bool,
    tokens: Arc<Vec<Vec<u8>>>,
    scope: AuthScope,
}

impl fmt::Debug for AuthGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthGuard")
            .field("enabled", &self.enabled)
            .field("tokens_count", &self.tokens.len())
            .field("scope", &self.scope)
            .finish()
    }
}

impl AuthGuard {
    /// 关闭态守卫（零开销直通）。
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            tokens: Arc::new(Vec::new()),
            scope: AuthScope::WriteOnly,
        }
    }

    /// 由已校验的 [`AuthConfig`] 与默认 [`AuthScope`] 构造守卫。
    /// 当 `cfg.protect_reads == true` 时自动升级为 [`AuthScope::AllExceptHealthz`]。
    pub fn from_config(cfg: &AuthConfig, default_scope: AuthScope) -> Self {
        let scope = if cfg.protect_reads {
            AuthScope::AllExceptHealthz
        } else {
            default_scope
        };
        let tokens = cfg
            .tokens
            .iter()
            .map(|t| t.as_bytes().to_vec())
            .collect::<Vec<_>>();
        Self {
            enabled: cfg.enabled,
            tokens: Arc::new(tokens),
            scope,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn scope(&self) -> AuthScope {
        self.scope
    }

    /// 校验提供的候选 Token 是否匹配任一合法 Token（遍历全部候选以减少长度之外的时序差异）。
    pub fn verify_token(&self, candidate: &str) -> bool {
        if !self.enabled {
            return true;
        }
        if candidate.is_empty() {
            return false;
        }
        let cand = candidate.as_bytes();
        let mut matched = false;
        for expected in self.tokens.iter() {
            if constant_time_eq(cand, expected) {
                matched = true;
            }
        }
        matched
    }

    /// 判定某 `(method, path)` 是否需要鉴权。
    pub fn requires_auth(&self, method: &str, path: &str) -> bool {
        if !self.enabled || path == "/healthz" {
            return false;
        }
        match self.scope {
            AuthScope::AllExceptHealthz => true,
            AuthScope::WriteOnly => !matches!(method, "GET" | "HEAD" | "OPTIONS"),
        }
    }
}

/// 从原始头字符串提取 Token：优先 `Authorization: Bearer <token>`，其次 `X-Velox-Token: <token>`。
pub fn extract_token_raw<'a>(
    authorization: Option<&'a str>,
    velox_token: Option<&'a str>,
) -> Option<&'a str> {
    if let Some(auth) = authorization {
        let trimmed = auth.trim();
        if trimmed.len() > 7 && trimmed[..7].eq_ignore_ascii_case("bearer ") {
            let tok = trimmed[7..].trim();
            if !tok.is_empty() {
                return Some(tok);
            }
        }
    }
    velox_token.map(str::trim).filter(|s| !s.is_empty())
}

/// axum 鉴权中间件（启用 `http-obs` 特性时可用）。
///
/// 校验失败返回 `401 Unauthorized` + `WWW-Authenticate: Bearer` +
/// `{"code": "unauthorized", "message": "missing or invalid authentication token"}`。
#[cfg(feature = "http-obs")]
pub async fn auth_middleware(
    guard: AuthGuard,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::http::{header, HeaderValue, StatusCode};
    use axum::response::IntoResponse;

    let method = req.method().as_str();
    let path = req.uri().path();
    if !guard.requires_auth(method, path) {
        return next.run(req).await;
    }

    let auth_header = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    let custom_header = req
        .headers()
        .get(VELOX_TOKEN_HEADER)
        .and_then(|v| v.to_str().ok());

    let candidate = extract_token_raw(auth_header, custom_header);
    if candidate.is_some_and(|tok| guard.verify_token(tok)) {
        return next.run(req).await;
    }

    // 凭据日志红线：仅记方法与路径，严禁记录 Token 原文
    tracing::warn!(method = %method, path = %path, "unauthorized control/admin request rejected");
    let body = r#"{"code":"unauthorized","message":"missing or invalid authentication token"}"#;
    (
        StatusCode::UNAUTHORIZED,
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            ),
            (header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer")),
        ],
        body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_eq_and_multi_token_rotation() {
        assert!(constant_time_eq(b"secret-1", b"secret-1"));
        assert!(!constant_time_eq(b"secret-1", b"secret-2"));
        assert!(!constant_time_eq(b"short", b"longer"));

        let cfg = AuthConfig {
            enabled: true,
            tokens: vec!["tok-old".to_string(), "tok-new".to_string()],
            protect_reads: false,
        };
        assert!(cfg.validate().is_ok());
        let guard = AuthGuard::from_config(&cfg, AuthScope::WriteOnly);
        assert!(guard.verify_token("tok-old"));
        assert!(guard.verify_token("tok-new"));
        assert!(!guard.verify_token("tok-bad"));
        assert!(!guard.verify_token(""));
    }

    #[test]
    fn debug_redacts_tokens_completely() {
        let cfg = AuthConfig {
            enabled: true,
            tokens: vec!["super-secret-value-999".to_string()],
            protect_reads: true,
        };
        let cfg_dbg = format!("{cfg:?}");
        assert!(!cfg_dbg.contains("super-secret-value-999"), "{cfg_dbg}");
        assert!(cfg_dbg.contains("tokens_count: 1"), "{cfg_dbg}");

        let guard = AuthGuard::from_config(&cfg, AuthScope::AllExceptHealthz);
        let guard_dbg = format!("{guard:?}");
        assert!(!guard_dbg.contains("super-secret-value-999"), "{guard_dbg}");
    }

    #[test]
    fn extract_token_supports_bearer_case_insensitive_and_custom_header() {
        assert_eq!(
            extract_token_raw(Some("Bearer abc123"), None),
            Some("abc123")
        );
        assert_eq!(extract_token_raw(Some("bearer xyz"), None), Some("xyz"));
        assert_eq!(
            extract_token_raw(None, Some("custom-tok")),
            Some("custom-tok")
        );
        assert_eq!(
            extract_token_raw(Some("Bearer pri"), Some("sec")),
            Some("pri")
        );
        assert_eq!(extract_token_raw(Some("Basic dXNlcjpwYXNz"), None), None);
        assert_eq!(extract_token_raw(Some("Bearer   "), None), None);
    }

    #[test]
    fn scope_rules_exempt_healthz_and_handle_write_only() {
        let cfg_write = AuthConfig {
            enabled: true,
            tokens: vec!["t".to_string()],
            protect_reads: false,
        };
        let g_write = AuthGuard::from_config(&cfg_write, AuthScope::WriteOnly);
        assert!(!g_write.requires_auth("GET", "/healthz"));
        assert!(!g_write.requires_auth("GET", "/metrics"));
        assert!(!g_write.requires_auth("GET", "/api/v1/config/ns/k"));
        assert!(g_write.requires_auth("PUT", "/api/v1/config/ns/k"));
        assert!(g_write.requires_auth("DELETE", "/api/v1/config/ns/k"));
        assert!(g_write.requires_auth("POST", "/api/v1/config/ns/k/rollback"));

        let cfg_all = AuthConfig {
            enabled: true,
            tokens: vec!["t".to_string()],
            protect_reads: true,
        };
        let g_all = AuthGuard::from_config(&cfg_all, AuthScope::WriteOnly);
        assert!(!g_all.requires_auth("GET", "/healthz"));
        assert!(g_all.requires_auth("GET", "/metrics"));
        assert!(g_all.requires_auth("GET", "/api/v1/config/ns/k"));
    }

    #[test]
    fn validate_and_env_override_fail_fast() {
        let bad_empty = AuthConfig {
            enabled: true,
            tokens: vec![],
            protect_reads: false,
        };
        assert!(bad_empty.validate().is_err());

        let bad_ws = AuthConfig {
            enabled: false,
            tokens: vec![" bad ".to_string()],
            protect_reads: false,
        };
        assert!(bad_ws.validate().is_err());

        let mut cfg = AuthConfig::default();
        apply_auth_env_with(&mut cfg, "CONFIG", |k| match k {
            "VELOX_CONFIG__AUTH__ENABLED" => Some("true".to_string()),
            "VELOX_CONFIG__AUTH__TOKENS" => Some("t1, t2 ,, t3".to_string()),
            "VELOX_CONFIG__AUTH__PROTECT_READS" => Some("1".to_string()),
            _ => None,
        })
        .unwrap();
        assert!(cfg.enabled);
        assert!(cfg.protect_reads);
        assert_eq!(cfg.tokens, vec!["t1", "t2", "t3"]);
        assert!(cfg.validate().is_ok());

        let mut bad_bool = AuthConfig::default();
        assert!(apply_auth_env_with(&mut bad_bool, "CONFIG", |k| match k {
            "VELOX_CONFIG__AUTH__ENABLED" => Some("maybe".to_string()),
            _ => None,
        })
        .is_err());
    }
}
