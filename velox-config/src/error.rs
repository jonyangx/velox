//! 领域错误到 HTTP 响应的映射（统一错误结构见开发规范第 4 节）。

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

use crate::store::StoreError;

/// HTTP 层错误包装：handler 返回 `Result<_, AppError>`。
#[derive(Debug)]
pub enum AppError {
    Store(StoreError),
    InvalidParameter(String),
}

impl AppError {
    pub fn invalid_param(msg: impl Into<String>) -> Self {
        Self::InvalidParameter(msg.into())
    }
}

impl From<StoreError> for AppError {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

/// 限流拒绝：由 `limit::guard` 在 handler 之前直接产生，不经过 `StoreError`/`AppError`。
/// 错误 → HTTP 响应的构造仍收敛在本文件（Q3 默认方案：Retry-After: 1）。
#[derive(Debug, Clone, Copy)]
pub struct TooManyRequests {
    pub limit: usize,
}

impl IntoResponse for TooManyRequests {
    fn into_response(self) -> Response {
        (
            StatusCode::TOO_MANY_REQUESTS,
            [(axum::http::header::RETRY_AFTER, "1")],
            Json(json!({
                "code": "too_many_requests",
                "message": format!("并发请求已达上限 {}，请稍后重试", self.limit), // message 含上限（AC-3）
            })),
        )
            .into_response()
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, code, message) = match self {
            AppError::InvalidParameter(msg) => (StatusCode::BAD_REQUEST, "invalid_parameter", msg),
            AppError::Store(err) => {
                let (status, code) = match &err {
                    StoreError::InvalidNamespace(_) => {
                        (StatusCode::BAD_REQUEST, "invalid_namespace")
                    }
                    StoreError::NotFound { .. } => (StatusCode::NOT_FOUND, "config_not_found"),
                    StoreError::RevisionNotFound { .. } => {
                        (StatusCode::NOT_FOUND, "revision_not_found")
                    }
                    // 存储层内部故障：对外收敛为统一 message，细节留在日志
                    StoreError::Io(_) | StoreError::Json(_) | StoreError::Sqlite(_) => {
                        tracing::error!(error = %err, "config store internal error");
                        (StatusCode::INTERNAL_SERVER_ERROR, "storage_internal_error")
                    }
                };
                (status, code, err.to_string())
            }
        };
        (status, Json(json!({ "code": code, "message": message }))).into_response()
    }
}
