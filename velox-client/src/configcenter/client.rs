//! 配置读取（FR-5/AC-5；语义规格 §5）：429 `too_many_requests` 归可重试退避消化。

use std::sync::Arc;

use super::types::NamespaceValues;
use crate::error::VeloxError;
use crate::headers::InjectTarget;
use crate::http::HttpLayer;
use crate::settings::ClientSettings;

/// 配置读取能力（每客户端一份）。
#[derive(Clone)]
pub(crate) struct ConfigClient {
    pub(crate) http: Arc<HttpLayer>,
    pub(crate) settings: Arc<ClientSettings>,
}

impl ConfigClient {
    /// 构造配置读取能力。
    pub(crate) fn new(http: Arc<HttpLayer>, settings: Arc<ClientSettings>) -> Self {
        Self { http, settings }
    }

    fn validate_namespace(namespace: &str) -> Result<(), VeloxError> {
        if namespace.trim().is_empty() {
            return Err(VeloxError::invalid("namespace", "must not be empty"));
        }
        Ok(())
    }

    /// namespace 整读（`GET /api/v1/config/{ns}`）。
    pub(crate) async fn get_namespace(
        &self,
        namespace: &str,
    ) -> Result<NamespaceValues, VeloxError> {
        Self::validate_namespace(namespace)?;
        let url = format!(
            "{}/api/v1/config/{}",
            self.settings.config_endpoint, namespace
        );
        self.http
            .send_json(
                reqwest::Method::GET,
                url,
                InjectTarget::Config,
                "get_config",
                None,
                &self.settings.retry_read,
                None,
            )
            .await
    }

    /// 单键读取（`GET /api/v1/config/{ns}/{key}`）。
    pub(crate) async fn get_key(
        &self,
        namespace: &str,
        key: &str,
    ) -> Result<serde_json::Value, VeloxError> {
        Self::validate_namespace(namespace)?;
        if key.trim().is_empty() {
            return Err(VeloxError::invalid("key", "must not be empty"));
        }
        let url = format!(
            "{}/api/v1/config/{}/{}",
            self.settings.config_endpoint, namespace, key
        );
        self.http
            .send_json(
                reqwest::Method::GET,
                url,
                InjectTarget::Config,
                "get_config_key",
                None,
                &self.settings.retry_read,
                None,
            )
            .await
    }
}
