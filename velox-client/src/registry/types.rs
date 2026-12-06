//! registry 契约类型（服务端事实的类型化，语义规格 §3 / 02 §5.1）。

use std::collections::BTreeMap;

/// 注册请求（`POST /api/v1/registry/services/{name}/instances`）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RegisterRequest {
    /// 服务名（URL 路径段）。
    pub service: String,
    /// 通告地址。
    pub address: String,
    /// 通告端口。
    pub port: u16,
    /// 自由元数据。
    pub metadata: BTreeMap<String, String>,
}

impl RegisterRequest {
    /// 便捷构造（metadata 为空）。
    pub fn new(service: impl Into<String>, address: impl Into<String>, port: u16) -> Self {
        Self {
            service: service.into(),
            address: address.into(),
            port,
            metadata: BTreeMap::new(),
        }
    }

    /// 追加一条元数据。
    pub fn with_metadata(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.metadata.insert(key.into(), value.into());
        self
    }

    /// 请求体（不含 service 路径段）。
    pub(crate) fn body(&self) -> serde_json::Value {
        serde_json::json!({
            "address": self.address,
            "port": self.port,
            "metadata": self.metadata,
        })
    }
}

/// 实例视图（registry 返回，全语言字段一致，snake_case）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InstanceView {
    /// 实例标识（UUID 字符串形态）。
    pub id: String,
    /// 服务名。
    pub service: String,
    /// 通告地址。
    pub address: String,
    /// 通告端口。
    pub port: u16,
    /// 自由元数据。
    pub metadata: BTreeMap<String, String>,
    /// 距上次心跳秒数。
    pub seconds_since_heartbeat: u64,
    /// TTL 内有心跳。
    pub healthy: bool,
}

/// watch 长轮询响应（`{"index":u64,"services":{...}}`）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WatchResponse {
    /// 服务端全局版本号（响应内 index 纠正本地游标）。
    pub index: u64,
    /// 服务名 → 实例列表。
    pub services: BTreeMap<String, Vec<InstanceView>>,
}

/// 注册响应（`{id}`）。
#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct RegisterResponse {
    pub(crate) id: String,
}

/// 注销结果（幂等口径，语义规格 §3.1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeregisterOutcome {
    /// 本次调用完成注销。
    Deregistered,
    /// 已注销（本地已注销或服务端 404 `instance_not_found`）。
    AlreadyDeregistered,
}
