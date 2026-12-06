//! # velox-client —— velox 多语言客户端 SDK 的 Rust 参考实现
//!
//! 封装 velox 三件套既有 `/api/v1/` HTTP+JSON 业务接入面（服务端零改造）：
//! 注册生命周期（内置心跳 TTL/3、退避、优雅注销）、服务发现（可选快照缓存降级）、
//! watch 长轮询订阅、配置读取与轮询、mesh 服务名便捷调用、统一错误契约与 header 注入点。
//!
//! SDK 是进程内库：无进程、无端口、无新部署单元（拓扑零变化）。
//! 跨语言语义规格（冻结口径）：`velox-mono/docs/specs/003-velox-client/semantic-spec.md`。
//!
//! ## 最小示例
//!
//! ```no_run
//! use std::collections::BTreeMap;
//! use velox_client::{ClientSettings, RegisterRequest, VeloxClient};
//!
//! # async fn demo() -> Result<(), Box<dyn std::error::Error>> {
//! let settings = ClientSettings::builder()
//!     .registry_endpoint("http://127.0.0.1:8300")
//!     .mesh_endpoint("http://127.0.0.1:8100")
//!     .build()?;
//! let client = VeloxClient::new(settings)?;
//! let handle = client
//!     .register(RegisterRequest::new("demo-consumer", "127.0.0.1", 9100).with_metadata("role", "consumer"))
//!     .await?;
//! // ...（心跳由 SDK 内置任务维持，间隔默认 ttl/3）
//! let instances = client.list_instances("demo-provider", true).await?;
//! let _ = instances;
//! client.deregister(&handle).await?;
//! client.close().await;
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]

pub mod configcenter;
pub mod degrade;
pub mod error;
pub mod headers;
pub mod http;
pub mod logging;
pub mod mesh;
pub mod registry;
pub mod retry;
pub mod runtime;
pub mod settings;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

// 公开 API 扁平命名空间（crate 根 re-export）。
pub use configcenter::poll::{ConfigPollCallback, PollHandle};
pub use configcenter::types::NamespaceValues;
pub use degrade::Snapshot;
pub use error::TransportKind;
pub use headers::{HeaderInjector, InjectContext, InjectTarget};
pub use logging::{ClientEvent, ClientLogger};
pub use mesh::{MeshRequest, MeshResponse};
pub use registry::{
    clamp_watch_timeout, ChangeEvent, DeregisterOutcome, HeartbeatControl, InstanceHandle,
    InstanceView, RegisterRequest, WatchCallback, WatchGuard, WatchResponse, WatchSession,
};
pub use retry::RetryPolicy;
pub use settings::{ClientSettings, ClientSettingsBuilder, SnapshotCacheSetting};

use configcenter::client::ConfigClient;
use configcenter::poll::start_poll;
use error::VeloxError;
use http::HttpLayer;
use registry::discovery::Discovery;
use registry::lifecycle::{deregister as lifecycle_deregister, register as lifecycle_register};
use registry::watch::start_session;

/// velox 客户端（进程内库；可 Clone 供多任务共享）。
#[derive(Clone)]
pub struct VeloxClient {
    inner: Arc<Inner>,
}

pub(crate) struct Inner {
    settings: Arc<ClientSettings>,
    http: Arc<HttpLayer>,
    runtime: runtime::Runtime,
    discovery: Discovery,
    config: ConfigClient,
    closed: AtomicBool,
}

impl VeloxClient {
    /// 构造客户端（设置已由 builder 校验；reqwest 连接池在此初始化）。
    pub fn new(settings: ClientSettings) -> Result<Self, VeloxError> {
        let settings = Arc::new(settings);
        let http = Arc::new(HttpLayer::new(settings.clone())?);
        let runtime = runtime::Runtime::new();
        let discovery = Discovery::new(http.clone(), settings.clone());
        let config = ConfigClient::new(http.clone(), settings.clone());
        Ok(Self {
            inner: Arc::new(Inner {
                settings,
                http,
                runtime,
                discovery,
                config,
                closed: AtomicBool::new(false),
            }),
        })
    }

    /// 只读设置视图。
    pub fn settings(&self) -> &ClientSettings {
        &self.inner.settings
    }

    fn ensure_open(&self) -> Result<(), VeloxError> {
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(VeloxError::Closed);
        }
        Ok(())
    }

    // —— FR-2 生命周期（写操作默认 max_attempts=1 快速失败） ——

    /// 注册实例并启动内置心跳任务（间隔默认 ttl/3；重复 register = 新实例，业务应避免）。
    pub async fn register(
        &self,
        req: RegisterRequest,
    ) -> Result<registry::InstanceHandle, VeloxError> {
        self.ensure_open()?;
        lifecycle_register(
            self.inner.http.clone(),
            self.inner.settings.clone(),
            &self.inner.runtime,
            req,
        )
        .await
    }

    /// 注销实例（幂等：本地已注销 / 服务端 404 均 `AlreadyDeregistered`）。
    pub async fn deregister(
        &self,
        handle: &registry::InstanceHandle,
    ) -> Result<DeregisterOutcome, VeloxError> {
        lifecycle_deregister(handle).await
    }

    // —— FR-3 发现 ——

    /// 服务名列表。
    pub async fn list_services(&self) -> Result<Vec<String>, VeloxError> {
        self.ensure_open()?;
        self.inner.discovery.list_services().await
    }

    /// 实例列表（`healthy_only=true` 走服务端 `?healthy=true` 过滤）。
    pub async fn list_instances(
        &self,
        service: &str,
        healthy_only: bool,
    ) -> Result<Vec<InstanceView>, VeloxError> {
        self.ensure_open()?;
        self.inner
            .discovery
            .list_instances(service, healthy_only)
            .await
    }

    /// 带缓存的实例列表（需启用 snapshot_cache；降级读带标识）。
    pub async fn list_instances_cached(
        &self,
        service: &str,
        healthy_only: bool,
    ) -> Result<Snapshot<Vec<InstanceView>>, VeloxError> {
        self.ensure_open()?;
        self.inner
            .discovery
            .list_instances_cached(service, healthy_only)
            .await
    }

    /// 显式刷新缓存（强制 live 拉取并更新快照）。
    pub async fn refresh_instances(
        &self,
        service: &str,
        healthy_only: bool,
    ) -> Result<Vec<InstanceView>, VeloxError> {
        self.ensure_open()?;
        self.inner
            .discovery
            .refresh_instances(service, healthy_only)
            .await
    }

    // —— FR-4 订阅 ——

    /// 新建 watch 会话（单长轮询任务；on_change/subscribe_stream/stop 三形态）。
    pub fn watch(&self) -> registry::WatchSession {
        let shutdown = self.inner.runtime.subscribe();
        start_session(
            self.inner.http.clone(),
            self.inner.settings.clone(),
            shutdown,
            &self.inner.runtime,
        )
    }

    // —— FR-5 配置 ——

    /// namespace 整读（`GET /api/v1/config/{ns}`；JSON 值原样保真）。
    pub async fn get_config(
        &self,
        namespace: &str,
    ) -> Result<configcenter::types::NamespaceValues, VeloxError> {
        self.ensure_open()?;
        self.inner.config.get_namespace(namespace).await
    }

    /// 单键读取（`GET /api/v1/config/{ns}/{key}`）。
    pub async fn get_config_key(
        &self,
        namespace: &str,
        key: &str,
    ) -> Result<serde_json::Value, VeloxError> {
        self.ensure_open()?;
        self.inner.config.get_key(namespace, key).await
    }

    /// 配置轮询 helper（首次立即回调；值变化才再回调；interval > 0）。
    pub fn config_poll(
        &self,
        namespace: &str,
        interval: Duration,
        callback: Arc<dyn configcenter::poll::ConfigPollCallback>,
    ) -> Result<PollHandle, VeloxError> {
        self.ensure_open()?;
        let interval_ms = interval.as_millis().min(u128::from(u64::MAX)) as u64;
        start_poll(
            Arc::new(self.inner.config.clone()),
            namespace.to_string(),
            interval_ms,
            callback,
            &self.inner.runtime,
        )
    }

    // —— FR-6 mesh ——

    /// mesh 数据面便捷调用（服务名 → URL；非 2xx 归结构化错误）。
    pub async fn mesh_invoke(&self, req: MeshRequest) -> Result<MeshResponse, VeloxError> {
        self.ensure_open()?;
        mesh::invoke(self.inner.http.clone(), self.inner.settings.clone(), req).await
    }

    // —— FR-8 / NFR-4 扩展点 ——

    /// 设置 header 注入器（作用于全部出站请求；默认不注入任何头）。
    pub fn set_header_injector(&self, injector: Arc<dyn HeaderInjector>) {
        self.inner.http.set_injector(injector);
    }

    /// 设置日志钩子（默认 no-op；不初始化全局 subscriber）。
    pub fn set_logger(&self, logger: Arc<dyn ClientLogger>) {
        self.inner.http.set_logger(logger);
    }

    // —— NFR-3 统一优雅退出 ——

    /// 关停所有后台任务（心跳/watch/poll；幂等，有界等待）；close 后 API 返回 Closed。
    pub async fn close(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        self.inner.runtime.close().await;
    }
}

impl std::fmt::Debug for VeloxClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VeloxClient")
            .field("closed", &self.inner.closed.load(Ordering::SeqCst))
            .finish()
    }
}
