//! velox-common：velox 通用基础库。本期仅含 log 组件；
//! 后续公共组件以 `src/<component>/mod.rs` 平级挂入，顶层按需再导出。

pub mod log;

pub use log::{
    absolutize, init, resolve_level, LevelSource, LogConfig, LogGuard, ResolvedLevel, KEEP_FILES,
    MAX_EVENT_BYTES, MAX_FILE_BYTES, QUEUE_EVENTS,
};
