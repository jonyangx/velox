//! 客户端设置与地址解析（语义规格 §1 冻结口径）。
//!
//! 地址优先级：构造参数 > 环境变量 `VELOX_CLIENT__*` > 默认值；
//! `build()` 做全量校验，非法参数返回 `InvalidParameter`。

use crate::error::VeloxError;
use crate::retry::RetryPolicy;

/// 快照缓存设置（默认 Disabled）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SnapshotCacheSetting {
    /// 不启用缓存（只读直连 live）。
    #[default]
    Disabled,
    /// 启用缓存：二次读取命中快照；超过 `max_staleness_secs` 触发 live 刷新，失败则降级。
    Enabled {
        /// 后台刷新间隔（秒，可选；Some 时 ≥1）。
        refresh_interval_secs: Option<u64>,
        /// 最大陈旧容忍（秒，默认 30）。
        max_staleness_secs: u64,
    },
}

/// 客户端设置（语义规格 §1.1 设置表）。
#[derive(Debug, Clone)]
pub struct ClientSettings {
    /// velox-registry 地址。
    pub registry_endpoint: String,
    /// velox-config 地址。
    pub config_endpoint: String,
    /// velox-mesh 数据面地址。
    pub mesh_endpoint: String,
    /// 心跳 TTL 秒（对齐 registry 缺省 30）。
    pub heartbeat_ttl_secs: u64,
    /// 心跳间隔秒（默认 ttl/3）。
    pub heartbeat_interval_secs: u64,
    /// 常规请求超时毫秒。
    pub request_timeout_ms: u64,
    /// watch 长轮询超时秒（∈[1,300]）。
    pub watch_timeout_secs: u64,
    /// watch HTTP 超时余量毫秒（HTTP 超时 = watch_timeout_secs*1000 + margin）。
    pub watch_request_margin_ms: u64,
    /// 读操作重试策略。
    pub retry_read: RetryPolicy,
    /// 写操作重试策略。
    pub retry_write: RetryPolicy,
    /// mesh 调用重试策略。
    pub retry_mesh: RetryPolicy,
    /// 快照缓存设置。
    pub snapshot_cache: SnapshotCacheSetting,
    /// 配置轮询默认间隔毫秒。
    pub config_poll_interval_ms: u64,
    /// 默认 header（键值对，按序追加）。
    pub default_headers: Vec<(String, String)>,
}

impl ClientSettings {
    /// 构造构建器。
    pub fn builder() -> ClientSettingsBuilder {
        ClientSettingsBuilder::default()
    }

    /// 快照缓存是否启用。
    pub fn cache_enabled(&self) -> bool {
        matches!(self.snapshot_cache, SnapshotCacheSetting::Enabled { .. })
    }

    /// 最大陈旧容忍毫秒（未启用缓存时为 None）。
    pub(crate) fn max_staleness_ms(&self) -> Option<u64> {
        match &self.snapshot_cache {
            SnapshotCacheSetting::Enabled {
                max_staleness_secs, ..
            } => Some(max_staleness_secs.saturating_mul(1000)),
            SnapshotCacheSetting::Disabled => None,
        }
    }

    /// watch HTTP 读超时毫秒（watch_timeout_secs*1000 + margin；语义规格 §4）。
    pub fn watch_http_timeout_ms(&self) -> u64 {
        self.watch_timeout_secs
            .saturating_mul(1000)
            .saturating_add(self.watch_request_margin_ms)
    }
}

/// 设置构建器（未设置项走 env > 默认）。
#[derive(Debug, Default, Clone)]
pub struct ClientSettingsBuilder {
    registry_endpoint: Option<String>,
    config_endpoint: Option<String>,
    mesh_endpoint: Option<String>,
    heartbeat_ttl_secs: Option<u64>,
    heartbeat_interval_secs: Option<u64>,
    request_timeout_ms: Option<u64>,
    watch_timeout_secs: Option<u64>,
    watch_request_margin_ms: Option<u64>,
    retry_read: Option<RetryPolicy>,
    retry_write: Option<RetryPolicy>,
    retry_mesh: Option<RetryPolicy>,
    snapshot_cache: Option<SnapshotCacheSetting>,
    config_poll_interval_ms: Option<u64>,
    default_headers: Vec<(String, String)>,
}

impl ClientSettingsBuilder {
    /// 设置 registry 地址。
    pub fn registry_endpoint(mut self, v: impl Into<String>) -> Self {
        self.registry_endpoint = Some(v.into());
        self
    }
    /// 设置 config 地址。
    pub fn config_endpoint(mut self, v: impl Into<String>) -> Self {
        self.config_endpoint = Some(v.into());
        self
    }
    /// 设置 mesh 地址。
    pub fn mesh_endpoint(mut self, v: impl Into<String>) -> Self {
        self.mesh_endpoint = Some(v.into());
        self
    }
    /// 设置心跳 TTL 秒。
    pub fn heartbeat_ttl_secs(mut self, v: u64) -> Self {
        self.heartbeat_ttl_secs = Some(v);
        self
    }
    /// 显式设置心跳间隔秒（默认 ttl/3）。
    pub fn heartbeat_interval_secs(mut self, v: u64) -> Self {
        self.heartbeat_interval_secs = Some(v);
        self
    }
    /// 设置常规请求超时毫秒。
    pub fn request_timeout_ms(mut self, v: u64) -> Self {
        self.request_timeout_ms = Some(v);
        self
    }
    /// 设置 watch 超时秒。
    pub fn watch_timeout_secs(mut self, v: u64) -> Self {
        self.watch_timeout_secs = Some(v);
        self
    }
    /// 设置 watch HTTP 超时余量毫秒。
    pub fn watch_request_margin_ms(mut self, v: u64) -> Self {
        self.watch_request_margin_ms = Some(v);
        self
    }
    /// 设置读操作重试策略。
    pub fn retry_read(mut self, v: RetryPolicy) -> Self {
        self.retry_read = Some(v);
        self
    }
    /// 设置写操作重试策略。
    pub fn retry_write(mut self, v: RetryPolicy) -> Self {
        self.retry_write = Some(v);
        self
    }
    /// 设置 mesh 调用重试策略。
    pub fn retry_mesh(mut self, v: RetryPolicy) -> Self {
        self.retry_mesh = Some(v);
        self
    }
    /// 设置快照缓存。
    pub fn snapshot_cache(mut self, v: SnapshotCacheSetting) -> Self {
        self.snapshot_cache = Some(v);
        self
    }
    /// 设置配置轮询默认间隔毫秒。
    pub fn config_poll_interval_ms(mut self, v: u64) -> Self {
        self.config_poll_interval_ms = Some(v);
        self
    }
    /// 追加默认 header。
    pub fn default_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.default_headers.push((name.into(), value.into()));
        self
    }

    /// 构建并全量校验（语义规格 §1.1 校验列）。
    pub fn build(self) -> Result<ClientSettings, VeloxError> {
        let registry_endpoint = resolve_endpoint(
            "registry_endpoint",
            self.registry_endpoint,
            "VELOX_CLIENT__REGISTRY_ENDPOINT",
            "http://127.0.0.1:8300",
        )?;
        let config_endpoint = resolve_endpoint(
            "config_endpoint",
            self.config_endpoint,
            "VELOX_CLIENT__CONFIG_ENDPOINT",
            "http://127.0.0.1:8200",
        )?;
        let mesh_endpoint = resolve_endpoint(
            "mesh_endpoint",
            self.mesh_endpoint,
            "VELOX_CLIENT__MESH_ENDPOINT",
            "http://127.0.0.1:8100",
        )?;

        let heartbeat_ttl_secs = self.heartbeat_ttl_secs.unwrap_or(30);
        if heartbeat_ttl_secs < 1 {
            return Err(VeloxError::invalid("heartbeat_ttl_secs", "must be >= 1"));
        }
        let heartbeat_interval_secs = match self.heartbeat_interval_secs {
            Some(v) => {
                if v < 1 || v >= heartbeat_ttl_secs {
                    return Err(VeloxError::invalid(
                        "heartbeat_interval_secs",
                        format!("must satisfy 1 <= x < heartbeat_ttl_secs({heartbeat_ttl_secs}), got {v}"),
                    ));
                }
                v
            }
            None => (heartbeat_ttl_secs / 3).max(1),
        };

        let request_timeout_ms = self.request_timeout_ms.unwrap_or(5000);
        if request_timeout_ms < 1 {
            return Err(VeloxError::invalid("request_timeout_ms", "must be >= 1"));
        }
        let watch_timeout_secs = self.watch_timeout_secs.unwrap_or(30);
        if !(1..=300).contains(&watch_timeout_secs) {
            return Err(VeloxError::invalid(
                "watch_timeout_secs",
                format!("must satisfy 1 <= x <= 300, got {watch_timeout_secs}"),
            ));
        }
        let watch_request_margin_ms = self.watch_request_margin_ms.unwrap_or(5000);

        let retry_read = self.retry_read.unwrap_or_else(RetryPolicy::read_default);
        let retry_write = self.retry_write.unwrap_or_else(RetryPolicy::write_default);
        let retry_mesh = self.retry_mesh.unwrap_or_else(RetryPolicy::mesh_default);
        for (name, policy) in [
            ("retry_read", &retry_read),
            ("retry_write", &retry_write),
            ("retry_mesh", &retry_mesh),
        ] {
            if policy.max_attempts < 1 {
                return Err(VeloxError::invalid(name, "max_attempts must be >= 1"));
            }
        }

        let snapshot_cache = self.snapshot_cache.unwrap_or_default();
        if let SnapshotCacheSetting::Enabled {
            refresh_interval_secs: Some(v),
            ..
        } = &snapshot_cache
        {
            if *v < 1 {
                return Err(VeloxError::invalid(
                    "snapshot_cache.refresh_interval_secs",
                    "must be >= 1",
                ));
            }
        }

        let config_poll_interval_ms = self.config_poll_interval_ms.unwrap_or(30000);
        if config_poll_interval_ms == 0 {
            return Err(VeloxError::invalid(
                "config_poll_interval_ms",
                "must be > 0",
            ));
        }

        Ok(ClientSettings {
            registry_endpoint,
            config_endpoint,
            mesh_endpoint,
            heartbeat_ttl_secs,
            heartbeat_interval_secs,
            request_timeout_ms,
            watch_timeout_secs,
            watch_request_margin_ms,
            retry_read,
            retry_write,
            retry_mesh,
            snapshot_cache,
            config_poll_interval_ms,
            default_headers: self.default_headers,
        })
    }
}

/// 地址解析：构造参数 > 环境变量 > 默认值；解析失败返回 InvalidParameter。
fn resolve_endpoint(
    name: &str,
    explicit: Option<String>,
    env_key: &str,
    default: &str,
) -> Result<String, VeloxError> {
    let raw = explicit
        .or_else(|| std::env::var(env_key).ok().filter(|v| !v.is_empty()))
        .unwrap_or_else(|| default.to_string());
    let url = reqwest::Url::parse(&raw)
        .map_err(|e| VeloxError::invalid(name, format!("invalid URL '{raw}': {e}")))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(VeloxError::invalid(
            name,
            format!("must be absolute http(s) URL, got '{raw}'"),
        ));
    }
    Ok(raw.trim_end_matches('/').to_string())
}
