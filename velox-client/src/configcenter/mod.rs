//! config 域（显式拉取 + 应用层轮询 helper；服务端零改造，语义规格 §5）。

pub(crate) mod client;
pub mod poll;
pub mod types;
