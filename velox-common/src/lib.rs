//! velox-common：velox 通用基础库。
//!
//! 包含四个平级组件：
//! - [`log`]：本地文件轮转、等级链解析、无反馈运维报告（ADR 0002/0003）；
//! - [`metrics`]：轻量 Prometheus Exposition 0.0.4 指标引擎（ADR 0009）；
//! - [`trace`]：W3C `traceparent` 与 `X-Request-Id` 追踪上下文与中间件（ADR 0009）；
//! - [`auth`]：三件套统一 API Token 鉴权中间件与脱敏配置（ADR 0012）。
//!
//! 启用 `test-support` 特性时额外导出隔离 E2E 共享测试支撑（内存日志 fake sink + 本地 Mock Server）。

pub mod auth;
pub mod log;
pub mod metrics;
pub mod trace;

#[cfg(feature = "test-support")]
pub mod test_support;

pub use auth::{AuthConfig, AuthGuard, AuthScope};
pub use log::{
    absolutize, init, resolve_level, LevelSource, LogConfig, LogGuard, ResolvedLevel, KEEP_FILES,
    MAX_EVENT_BYTES, MAX_FILE_BYTES, QUEUE_EVENTS,
};
