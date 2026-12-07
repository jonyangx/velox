//! velox-common：velox 通用基础库。本期含 log 组件；
//! 启用 `test-support` 特性时额外导出隔离 E2E 共享测试支撑（内存日志 fake sink + 本地 Mock Server）。
//! 后续公共组件以 `src/<component>/mod.rs` 平级挂入，顶层按需再导出。

pub mod log;

#[cfg(feature = "test-support")]
pub mod test_support;

pub use log::{
    absolutize, init, resolve_level, LevelSource, LogConfig, LogGuard, ResolvedLevel, KEEP_FILES,
    MAX_EVENT_BYTES, MAX_FILE_BYTES, QUEUE_EVENTS,
};
