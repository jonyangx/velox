//! watch 长轮询订阅（FR-4/AC-4，四分支；语义规格 §4）。
//!
//! 状态机：首轮缺省 index 立即快照 → 循环带 index 长轮询 → 响应 index 纠正本地游标 →
//! 空转不回调、index 变化才回调 → 断线按退避重建、从最后 index 恢复 → stop/close 退出。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::watch;

use super::types::{InstanceView, WatchResponse};
use crate::error::VeloxError;
use crate::headers::InjectTarget;
use crate::http::HttpLayer;
use crate::logging::ClientEvent;
use crate::settings::ClientSettings;

/// 变更事件（响应内 index + 全量服务快照）。
#[derive(Debug, Clone)]
pub struct ChangeEvent {
    /// 服务端全局版本号。
    pub index: u64,
    /// 服务名 → 实例列表。
    pub services: BTreeMap<String, Vec<InstanceView>>,
}

/// watch 回调（消费形态 A，跨语言主形态）。
pub trait WatchCallback: Send + Sync {
    /// 收到变更事件（index 变化才触发）。
    fn on_change(&self, event: &ChangeEvent);
}

type CallbackSlot = Mutex<Vec<(u64, Arc<dyn WatchCallback>)>>;

/// watch 会话（单长轮询任务）。
pub struct WatchSession {
    pub(crate) inner: Arc<SessionInner>,
}

pub(crate) struct SessionInner {
    pub(crate) http: Arc<HttpLayer>,
    pub(crate) settings: Arc<ClientSettings>,
    pub(crate) runtime_shutdown: watch::Receiver<bool>,
    pub(crate) stop: watch::Sender<bool>,
    pub(crate) stopped: AtomicBool,
    pub(crate) callbacks: CallbackSlot,
    pub(crate) next_callback_id: AtomicU64,
    pub(crate) events: tokio::sync::broadcast::Sender<ChangeEvent>,
}

impl WatchSession {
    /// 注册回调（返回 guard，drop 即取消注册）。
    pub fn on_change(&self, cb: Arc<dyn WatchCallback>) -> WatchGuard {
        let id = self.inner.next_callback_id.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut list) = self.inner.callbacks.lock() {
            list.push((id, cb));
        }
        WatchGuard {
            inner: self.inner.clone(),
            id,
        }
    }

    /// 订阅变更流（消费形态 B，Rust 惯用）。
    pub fn subscribe_stream(&self) -> tokio::sync::broadcast::Receiver<ChangeEvent> {
        self.inner.events.subscribe()
    }

    /// 优雅退出长轮询任务（幂等）。
    pub fn stop(&self) {
        self.inner.stopped.store(true, Ordering::SeqCst);
        let _ = self.inner.stop.send(true);
    }
}

/// 回调注册 guard：drop 时取消注册。
pub struct WatchGuard {
    inner: Arc<SessionInner>,
    id: u64,
}

impl Drop for WatchGuard {
    fn drop(&mut self) {
        if let Ok(mut list) = self.inner.callbacks.lock() {
            list.retain(|(id, _)| *id != self.id);
        }
    }
}

/// 纯函数：watch timeout 钳制（>300 → 300；<1 → 1；语义规格 §4 冻结）。
pub fn clamp_watch_timeout(requested_secs: u64) -> u64 {
    requested_secs.clamp(1, 300)
}

/// 纯函数：是否回调（index 变化才回调；首轮 None → 有值回调）。
pub fn should_notify(last_notified: Option<u64>, resp_index: u64) -> bool {
    last_notified != Some(resp_index)
}

/// 构造并启动 watch 会话任务。
pub(crate) fn start_session(
    http: Arc<HttpLayer>,
    settings: Arc<ClientSettings>,
    runtime_shutdown: watch::Receiver<bool>,
    runtime: &crate::runtime::Runtime,
) -> WatchSession {
    let (stop, stop_rx) = watch::channel(false);
    let (events, _) = tokio::sync::broadcast::channel(16);
    let inner = Arc::new(SessionInner {
        http,
        settings,
        runtime_shutdown,
        stop,
        stopped: AtomicBool::new(false),
        callbacks: Mutex::new(Vec::new()),
        next_callback_id: AtomicU64::new(0),
        events,
    });
    let task_inner = inner.clone();
    runtime.spawn(async move {
        session_loop(task_inner, stop_rx).await;
    });
    WatchSession { inner }
}

/// 会话主循环（reset 后从最后 index 恢复；空转不回调）。
async fn session_loop(inner: Arc<SessionInner>, mut stop_rx: watch::Receiver<bool>) {
    let mut cursor: Option<u64> = None;
    let mut last_notified: Option<u64> = None;
    let mut shutdown = inner.runtime_shutdown.clone();
    let timeout_secs = clamp_watch_timeout(inner.settings.watch_timeout_secs);
    let http_timeout = Duration::from_millis(
        timeout_secs
            .saturating_mul(1000)
            .saturating_add(inner.settings.watch_request_margin_ms),
    );
    let mut attempt: u32 = 0;
    loop {
        if inner.stopped.load(Ordering::SeqCst) || *shutdown.borrow() {
            break;
        }
        let mut url = format!("{}/api/v1/registry/watch", inner.settings.registry_endpoint);
        let sep = if url.contains('?') { '&' } else { '?' };
        match cursor {
            Some(i) => {
                url.push(sep);
                url.push_str(&format!("index={i}&timeout_secs={timeout_secs}"));
            }
            None => {
                url.push(sep);
                url.push_str(&format!("timeout_secs={timeout_secs}"));
            }
        }
        let result: Result<WatchResponse, VeloxError> = tokio::select! {
            _ = stop_rx.changed() => break,
            _ = shutdown.changed() => break,
            r = inner.http.send_json(
                reqwest::Method::GET,
                url,
                InjectTarget::Registry,
                "watch",
                None,
                &inner.settings.retry_read,
                Some(http_timeout),
            ) => r,
        };
        match result {
            Ok(resp) => {
                attempt = 0;
                // 以响应内 index 纠正本地游标（无窗口丢失）。
                cursor = Some(resp.index);
                if should_notify(last_notified, resp.index) {
                    let event = ChangeEvent {
                        index: resp.index,
                        services: resp.services,
                    };
                    last_notified = Some(event.index);
                    let _ = inner.events.send(event.clone());
                    if let Ok(list) = inner.callbacks.lock() {
                        for (_, cb) in list.iter() {
                            cb.on_change(&event);
                        }
                    }
                }
                // 空转 200：不回调，回到循环下一轮。
            }
            Err(err) => {
                attempt = attempt.saturating_add(1);
                inner.http.emit(
                    ClientEvent::WatchReconnect,
                    &format!(
                        "attempt={attempt} cursor={cursor:?} error={}",
                        super::lifecycle::describe(&err)
                    ),
                );
                let backoff = inner.settings.retry_read.delay_ms(attempt);
                tokio::select! {
                    _ = stop_rx.changed() => break,
                    _ = shutdown.changed() => break,
                    _ = tokio::time::sleep(Duration::from_millis(backoff)) => {}
                }
            }
        }
    }
}
