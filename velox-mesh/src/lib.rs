//! velox-mesh 库入口。
//!
//! 职责：导出各模块与共享状态，供集成测试（`tests/`）直接 import——bin crate
//! 私有模块无法从 `tests/` 引用（与 velox-registry/src/lib.rs 同一定案，本 feature
//! 首个 mesh 集成套件落位的前置，见 02-architecture §6.2）；进程装配 `run()`
//! 留在 main.rs（main 只装配，禁业务逻辑）。

pub mod api;
pub mod config;
pub mod discovery;
pub mod probe;
pub mod proxy;

use std::sync::Arc;
use std::time::Instant;

use crate::discovery::Discovery;

/// mesh 共享状态（数据面与管理面共用）。
pub struct MeshState {
    pub discovery: Arc<Discovery>,
    /// 数据面转发 client（独立于控制面，超时参数独立）
    pub http: reqwest::Client,
    pub started_at: Instant,
}
