//! 服务注册与心跳：demo-provider 的注册面已迁移到 velox-client SDK（FR-11 / ADR 0007）。
//!
//! 本模块退化为薄适配层：保留 `Lifecycle::new/instance_id/run` 既有接口（api.rs / main.rs 接线不变），
//! 手写 HTTP 注册/心跳/注销逻辑全部由 SDK 承担（内置心跳任务 TTL/3、退避、优雅注销）。

use std::sync::{Arc, RwLock};

use tokio::sync::watch;
use uuid::Uuid;
use velox_client::{ClientSettings, RegisterRequest, VeloxClient};

use crate::config::RegistryConfig;

/// demo 生命周期适配层（SDK 调用包装；无手写 HTTP 逻辑）。
pub struct Lifecycle {
    /// SDK 客户端（注册生命周期由 SDK 内置心跳任务承担）。
    client: VeloxClient,
    /// 本实例注册配置（供 run 构造注册请求）。
    cfg: RegistryConfig,
    /// 注册成功后的实例 id（注册失败期间为 None）；UUID 字符串形态，对外保持既有 API。
    instance_id: RwLock<Option<Uuid>>,
}

impl Lifecycle {
    /// 构造适配层；保留 `http` 参数仅为兼容既有 main.rs 接线（SDK 自带连接池，不使用该参数）。
    pub fn new(cfg: RegistryConfig, _http: reqwest::Client) -> Self {
        let settings = ClientSettings::builder()
            .registry_endpoint(cfg.endpoint.clone())
            .heartbeat_interval_secs(cfg.heartbeat_interval_secs)
            .build()
            .unwrap_or_else(|e| panic!("demo-provider SDK 设置非法：{e}"));
        // main.rs 装配期构造失败属于启动期配置错误（章程允许带信息的 expect/panic）。
        let client = VeloxClient::new(settings).expect("demo-provider SDK 初始化失败");
        Self {
            client,
            cfg,
            instance_id: RwLock::new(None),
        }
    }

    /// 当前实例 id；注册成功前为 None。
    pub fn instance_id(&self) -> Option<Uuid> {
        *self.instance_id.read().unwrap()
    }

    /// 注册并维持心跳（SDK 内置），等待关停信号后显式注销 + close。
    pub async fn run(self: Arc<Self>, mut shutdown: watch::Receiver<bool>) {
        let req = RegisterRequest::new(
            self.cfg.service_name.clone(),
            self.cfg.advertise_host.clone(),
            self.cfg.advertise_port,
        )
        .with_metadata("role", "provider")
        .with_metadata("version", env!("CARGO_PKG_VERSION"));

        // registry 可能晚于本服务启动：写路径默认 1 次快速失败，业务侧重试（行为不变）。
        let handle = loop {
            match self.client.register(req.clone()).await {
                Ok(handle) => break Some(handle),
                Err(err) => {
                    tracing::warn!(error = %err, "SDK 注册失败，1s 后重试");
                    tokio::select! {
                        _ = shutdown.changed() => break None,
                        _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
                    }
                }
            }
        };
        let Some(handle) = handle else {
            self.client.close().await;
            return;
        };
        if let Ok(id) = Uuid::parse_str(handle.id()) {
            *self.instance_id.write().unwrap() = Some(id);
        }
        // 心跳由 SDK 内置任务按 heartbeat_interval_secs 自动维持；此处仅等待关停信号。
        let _ = shutdown.changed().await;
        match self.client.deregister(&handle).await {
            Ok(outcome) => tracing::info!(?outcome, "SDK 优雅注销完成"),
            Err(err) => tracing::warn!(error = %err, "SDK 注销失败（TTL 兜底）"),
        }
        self.client.close().await;
    }
}
