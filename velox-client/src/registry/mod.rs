//! registry 域（注册生命周期 / 发现 / watch 订阅）。

pub(crate) mod discovery;
pub(crate) mod lifecycle;
pub(crate) mod types;
pub mod watch;

pub use lifecycle::{HeartbeatControl, InstanceHandle};
pub use types::{DeregisterOutcome, InstanceView, RegisterRequest, WatchResponse};
pub use watch::{
    clamp_watch_timeout, should_notify, ChangeEvent, WatchCallback, WatchGuard, WatchSession,
};
