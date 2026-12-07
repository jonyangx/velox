//! velox-config 库入口。
//!
//! 职责：导出各模块供隔离 E2E 集成测试（`tests/`）在进程内 `127.0.0.1:0` 装配与断言
//! （与 `velox-registry/src/lib.rs`、`velox-mesh/src/lib.rs` 保持同一约定）；
//! 进程入口装配仍留在 `src/main.rs`。

pub mod api;
pub mod cache;
pub mod config;
pub mod error;
pub mod limit;
pub mod store;
