//! 服务发现（FR-3/AC-3；语义规格 §8）：单次查询 + 可选快照缓存与降级读。

use std::sync::Arc;

use super::types::InstanceView;
use crate::degrade::{now_ms, Snapshot, SnapshotCache};
use crate::error::VeloxError;
use crate::headers::InjectTarget;
use crate::http::HttpLayer;
use crate::logging::ClientEvent;
use crate::settings::ClientSettings;

/// 发现能力（每客户端一份）。
pub(crate) struct Discovery {
    pub(crate) http: Arc<HttpLayer>,
    pub(crate) settings: Arc<ClientSettings>,
    pub(crate) cache: SnapshotCache<Vec<InstanceView>>,
}

impl Discovery {
    /// 构造发现能力。
    pub(crate) fn new(http: Arc<HttpLayer>, settings: Arc<ClientSettings>) -> Self {
        Self {
            http,
            settings,
            cache: SnapshotCache::default(),
        }
    }

    /// 服务名列表（`GET /api/v1/registry/services`）。
    pub(crate) async fn list_services(&self) -> Result<Vec<String>, VeloxError> {
        let url = format!(
            "{}/api/v1/registry/services",
            self.settings.registry_endpoint
        );
        self.http
            .send_json(
                reqwest::Method::GET,
                url,
                InjectTarget::Registry,
                "list_services",
                None,
                &self.settings.retry_read,
                None,
            )
            .await
    }

    /// 实例列表（`GET .../instances?healthy=true` 过滤可选）。
    pub(crate) async fn list_instances(
        &self,
        service: &str,
        healthy_only: bool,
    ) -> Result<Vec<InstanceView>, VeloxError> {
        if service.trim().is_empty() {
            return Err(VeloxError::invalid("service", "must not be empty"));
        }
        let mut url = format!(
            "{}/api/v1/registry/services/{}/instances",
            self.settings.registry_endpoint, service
        );
        if healthy_only {
            url.push_str("?healthy=true");
        }
        self.http
            .send_json(
                reqwest::Method::GET,
                url,
                InjectTarget::Registry,
                "list_instances",
                None,
                &self.settings.retry_read,
                None,
            )
            .await
    }

    /// 带缓存的实例列表（AC-3③ / AC-9① 降级语义；需启用 snapshot_cache）。
    ///
    /// 年龄 ≤ max_staleness → 命中快照（degraded=false）；超龄先试 live 刷新，
    /// live 失败且有缓存 → 降级快照（degraded=true + E4）；无缓存 → NoSnapshot。
    pub(crate) async fn list_instances_cached(
        &self,
        service: &str,
        healthy_only: bool,
    ) -> Result<Snapshot<Vec<InstanceView>>, VeloxError> {
        let cache_key = format!("{service}?healthy={healthy_only}");
        let Some(max_staleness_ms) = self.settings.max_staleness_ms() else {
            return Err(VeloxError::invalid(
                "snapshot_cache",
                "cache disabled: use list_instances instead",
            ));
        };
        if let Some(entry) = self.cache.get(&cache_key) {
            if entry.age_ms(now_ms()) <= max_staleness_ms {
                return Ok(Snapshot {
                    data: entry.data,
                    degraded: false,
                    fetched_at_ms: entry.fetched_at_ms,
                });
            }
        }
        match self.list_instances(service, healthy_only).await {
            Ok(data) => {
                self.cache.put(cache_key, data.clone());
                Ok(Snapshot {
                    data,
                    degraded: false,
                    fetched_at_ms: now_ms(),
                })
            }
            Err(err) => {
                if let Some(entry) = self.cache.get(&cache_key) {
                    self.http.emit(
                        ClientEvent::DegradedRead,
                        &format!(
                            "service={service} age_ms={} trigger={}",
                            entry.age_ms(now_ms()),
                            super::lifecycle::describe(&err)
                        ),
                    );
                    Ok(Snapshot {
                        data: entry.data,
                        degraded: true,
                        fetched_at_ms: entry.fetched_at_ms,
                    })
                } else {
                    Err(VeloxError::NoSnapshot {
                        endpoint: self.settings.registry_endpoint.clone(),
                    })
                }
            }
        }
    }

    /// 显式刷新（AC-3③「可显式刷新」）：强制 live 拉取并更新缓存。
    pub(crate) async fn refresh_instances(
        &self,
        service: &str,
        healthy_only: bool,
    ) -> Result<Vec<InstanceView>, VeloxError> {
        let data = self.list_instances(service, healthy_only).await?;
        if self.settings.cache_enabled() {
            self.cache
                .put(format!("{service}?healthy={healthy_only}"), data.clone());
        }
        Ok(data)
    }
}
