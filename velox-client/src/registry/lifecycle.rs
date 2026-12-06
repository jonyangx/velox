//! 注册生命周期（FR-2/AC-2；语义规格 §3）：register → 内置心跳任务 → graceful deregister。
//!
//! 心跳调度 = TTL/3 默认、失败快速重试（间隔 ≤ 正常间隔）、404 即停任务；
//! deregister 幂等（本地已注销/服务端 404 → AlreadyDeregistered）；Drop 尽力而为自动注销兜底。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{watch, Notify};

use super::types::{DeregisterOutcome, RegisterRequest, RegisterResponse};
use crate::error::VeloxError;
use crate::headers::InjectTarget;
use crate::http::HttpLayer;
use crate::logging::ClientEvent;
use crate::settings::ClientSettings;

/// 心跳任务共享状态（pause/resume/set_interval 立即生效于下一轮）。
#[derive(Debug, Default)]
pub(crate) struct HeartbeatState {
    pub(crate) paused: AtomicBool,
    pub(crate) interval_secs: AtomicU64,
}

/// 心跳启停句柄（Q5 启停句柄）。
#[derive(Clone)]
pub struct HeartbeatControl {
    inner: Arc<HandleInner>,
}

impl HeartbeatControl {
    /// 暂停心跳（已在途的一次不受影响，下一轮起生效）。
    pub fn pause(&self) {
        self.inner.state.paused.store(true, Ordering::SeqCst);
        self.inner.notify.notify_waiters();
    }

    /// 恢复心跳。
    pub fn resume(&self) {
        self.inner.state.paused.store(false, Ordering::SeqCst);
        self.inner.notify.notify_waiters();
    }

    /// 设置心跳间隔秒（立即生效于下一轮）。
    pub fn set_interval_secs(&self, secs: u64) {
        if secs >= 1 {
            self.inner.state.interval_secs.store(secs, Ordering::SeqCst);
            self.inner.notify.notify_waiters();
        }
    }

    /// 当前生效的心跳间隔秒。
    pub fn interval_secs(&self) -> u64 {
        self.inner.state.interval_secs.load(Ordering::SeqCst)
    }

    /// 是否暂停中。
    pub fn is_paused(&self) -> bool {
        self.inner.state.paused.load(Ordering::SeqCst)
    }
}

/// 实例句柄内部（心跳任务与注销状态共享）。
pub(crate) struct HandleInner {
    pub(crate) id: String,
    pub(crate) service: String,
    pub(crate) http: Arc<HttpLayer>,
    pub(crate) settings: Arc<ClientSettings>,
    pub(crate) state: Arc<HeartbeatState>,
    pub(crate) notify: Arc<Notify>,
    pub(crate) heartbeat_stop: watch::Sender<bool>,
    pub(crate) deregistered: AtomicBool,
}

/// 已注册实例句柄：`id()` / `heartbeat_control()`；Drop = 尽力而为自动注销兜底。
pub struct InstanceHandle {
    pub(crate) inner: Arc<HandleInner>,
}

impl InstanceHandle {
    /// 实例标识（UUID 字符串形态）。
    pub fn id(&self) -> &str {
        &self.inner.id
    }

    /// 所属服务名。
    pub fn service(&self) -> &str {
        &self.inner.service
    }

    /// 心跳启停句柄。
    pub fn heartbeat_control(&self) -> HeartbeatControl {
        HeartbeatControl {
            inner: self.inner.clone(),
        }
    }

    /// 是否已注销（幂等判定）。
    pub fn is_deregistered(&self) -> bool {
        self.inner.deregistered.load(Ordering::SeqCst)
    }
}

impl std::fmt::Debug for InstanceHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstanceHandle")
            .field("id", &self.inner.id)
            .field("service", &self.inner.service)
            .finish()
    }
}

impl Drop for InstanceHandle {
    /// Q6 尽力而为自动注销兜底：限时 2s、结果仅记 E7、不阻塞、不 panic。
    fn drop(&mut self) {
        // 先停心跳任务，避免句柄释放后残留后台任务（NFR-3）。
        let _ = self.inner.heartbeat_stop.send(true);
        if self.inner.deregistered.load(Ordering::SeqCst) {
            return;
        }
        let Some(handle) = crate::runtime::current_handle() else {
            // runtime 已不可用：仅靠 registry TTL 剔除兜底。
            return;
        };
        let inner = self.inner.clone();
        handle.spawn(async move {
            let url = format!(
                "{}/api/v1/registry/services/{}/instances/{}",
                inner.settings.registry_endpoint, inner.service, inner.id
            );
            let outcome = tokio::time::timeout(
                Duration::from_secs(2),
                inner.http.send_ok(
                    reqwest::Method::DELETE,
                    url,
                    InjectTarget::Registry,
                    "auto_deregister",
                    &inner.settings.retry_write,
                ),
            )
            .await;
            let detail = match outcome {
                Ok(Ok(())) => "ok".to_string(),
                Ok(Err(err)) => format!("failed: {}", describe(&err)),
                Err(_) => "timeout".to_string(),
            };
            inner
                .http
                .emit(ClientEvent::AutoDeregisterTriggered, &detail);
        });
    }
}

/// 心跳任务（register 成功后派生）：tokio::select! 监听 tick / shutdown / pause 信号。
pub(crate) async fn heartbeat_loop(inner: Arc<HandleInner>, mut shutdown: watch::Receiver<bool>) {
    let mut consecutive_failures: u32 = 0;
    loop {
        let interval = inner.state.interval_secs.load(Ordering::SeqCst).max(1);
        if inner.state.paused.load(Ordering::SeqCst) {
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = inner.notify.notified() => continue,
            }
        }
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = inner.notify.notified() => continue,
            _ = tokio::time::sleep(Duration::from_secs(interval)) => {}
        }
        let url = format!(
            "{}/api/v1/registry/services/{}/instances/{}/heartbeat",
            inner.settings.registry_endpoint, inner.service, inner.id
        );
        match inner
            .http
            .send_ok(
                reqwest::Method::PUT,
                url,
                InjectTarget::Registry,
                "heartbeat",
                &inner.settings.retry_write,
            )
            .await
        {
            Ok(()) => {
                if consecutive_failures > 0 {
                    inner
                        .http
                        .emit(ClientEvent::ResumedRenewal, "heartbeat recovered");
                    consecutive_failures = 0;
                }
            }
            Err(VeloxError::Api { code, .. }) if code == "instance_not_found" => {
                // 实例已被 TTL 剔除：任务停止并发 E3 终态，业务须重新 register。
                inner.http.emit(
                    ClientEvent::HeartbeatFailedBackoff,
                    "terminal: instance_not_found (task stopped)",
                );
                break;
            }
            Err(err) => {
                consecutive_failures = consecutive_failures.saturating_add(1);
                inner.http.emit(
                    ClientEvent::HeartbeatFailedBackoff,
                    &format!(
                        "consecutive_failures={consecutive_failures} error={}",
                        describe(&err)
                    ),
                );
                // 快速重试模式：退避间隔不超过正常心跳间隔。
                let backoff = inner
                    .settings
                    .retry_read
                    .delay_ms(consecutive_failures)
                    .min(interval.saturating_mul(1000));
                tokio::select! {
                    _ = shutdown.changed() => break,
                    _ = tokio::time::sleep(Duration::from_millis(backoff)) => {}
                }
            }
        }
    }
}

/// 执行注册：POST 注册 → 构造句柄并派生心跳任务。
pub(crate) async fn register(
    http: Arc<HttpLayer>,
    settings: Arc<ClientSettings>,
    runtime: &crate::runtime::Runtime,
    req: RegisterRequest,
) -> Result<InstanceHandle, VeloxError> {
    if req.service.trim().is_empty() {
        return Err(VeloxError::invalid("service", "must not be empty"));
    }
    if req.address.trim().is_empty() {
        return Err(VeloxError::invalid("address", "must not be empty"));
    }
    let url = format!(
        "{}/api/v1/registry/services/{}/instances",
        settings.registry_endpoint, req.service
    );
    let resp: RegisterResponse = http
        .send_json(
            reqwest::Method::POST,
            url,
            InjectTarget::Registry,
            "register",
            Some(req.body()),
            &settings.retry_write,
            None,
        )
        .await
        .inspect_err(|err| {
            http.emit(
                ClientEvent::RegisterFailed,
                &format!("service={} error={}", req.service, describe(err)),
            );
            http.emit(ClientEvent::WriteFailFast, "register failed fast");
        })?;
    http.emit(ClientEvent::RegisterOk, &format!("service={}", req.service));

    let state = Arc::new(HeartbeatState::default());
    state
        .interval_secs
        .store(settings.heartbeat_interval_secs, Ordering::SeqCst);
    let notify = Arc::new(Notify::new());
    let (heartbeat_stop, heartbeat_rx) = watch::channel(false);
    let inner = Arc::new(HandleInner {
        id: resp.id,
        service: req.service,
        http,
        settings,
        state,
        notify,
        heartbeat_stop,
        deregistered: AtomicBool::new(false),
    });
    let task_inner = inner.clone();
    let shutdown = runtime.subscribe();
    runtime.spawn(async move {
        tokio::select! {
            _ = heartbeat_loop(task_inner, shutdown) => {}
            _ = async {
                let mut rx = heartbeat_rx;
                let _ = rx.changed().await;
            } => {}
        }
    });
    Ok(InstanceHandle { inner })
}

/// 执行注销（幂等）：本地已注销直接返回；服务端 404 instance_not_found 亦映射为已注销。
pub(crate) async fn deregister(handle: &InstanceHandle) -> Result<DeregisterOutcome, VeloxError> {
    let inner = &handle.inner;
    if inner.deregistered.swap(true, Ordering::SeqCst) {
        return Ok(DeregisterOutcome::AlreadyDeregistered);
    }
    let _ = inner.heartbeat_stop.send(true);
    let url = format!(
        "{}/api/v1/registry/services/{}/instances/{}",
        inner.settings.registry_endpoint, inner.service, inner.id
    );
    match inner
        .http
        .send_ok(
            reqwest::Method::DELETE,
            url,
            InjectTarget::Registry,
            "deregister",
            &inner.settings.retry_write,
        )
        .await
    {
        Ok(()) => Ok(DeregisterOutcome::Deregistered),
        Err(VeloxError::Api { code, .. }) if code == "instance_not_found" => {
            Ok(DeregisterOutcome::AlreadyDeregistered)
        }
        Err(err) => {
            // 注销失败：复位标记，允许显式重试（幂等语义不吞错）。
            inner.deregistered.store(false, Ordering::SeqCst);
            Err(err)
        }
    }
}

/// 错误单行摘要（不含凭据；日志红线）。
pub(crate) fn describe(err: &VeloxError) -> String {
    match err {
        VeloxError::Api {
            code,
            status,
            message,
        } => format!("api code={code} status={status} message={message}"),
        VeloxError::UnknownResponse { status, detail } => {
            format!("unknown_response status={status:?} detail={detail}")
        }
        VeloxError::Transport { kind, endpoint } => {
            format!("transport kind={kind:?} endpoint={endpoint}")
        }
        VeloxError::InvalidParameter { name, reason } => {
            format!("invalid_parameter {name}: {reason}")
        }
        VeloxError::NoSnapshot { endpoint } => format!("no_snapshot endpoint={endpoint}"),
        VeloxError::Closed => "closed".to_string(),
    }
}
