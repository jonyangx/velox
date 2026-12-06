//! 配置轮询 helper（FR-5；语义规格 §5.2）：显式拉取 + 应用层轮询，不依赖服务端 watch。
//!
//! 首次立即回调一次（便于业务初始化）；值与上次不同（JSON 相等比较）才回调；stop() 优雅退出。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;

use super::client::ConfigClient;
use super::types::NamespaceValues;
use crate::error::VeloxError;

/// 轮询回调（值变化时触发；首次立即触发一次）。
pub trait ConfigPollCallback: Send + Sync {
    /// 收到 namespace 当前值。
    fn on_change(&self, namespace: &str, values: &NamespaceValues);
}

/// 轮询句柄（stop() 优雅退出；幂等）。
pub struct PollHandle {
    stop: watch::Sender<bool>,
    stopped: Arc<AtomicBool>,
}

impl PollHandle {
    /// 停止轮询任务。
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        let _ = self.stop.send(true);
    }
}

/// 纯函数：轮询间隔校验（≤0 构造期拒绝，语义规格 §5.2）。
pub fn validate_poll_interval_ms(interval_ms: u64) -> Result<(), VeloxError> {
    if interval_ms == 0 {
        return Err(VeloxError::invalid(
            "config_poll_interval_ms",
            "must be > 0",
        ));
    }
    Ok(())
}

/// 启动轮询任务（首次立即回调；间隔可配）。
pub(crate) fn start_poll(
    client: Arc<ConfigClient>,
    namespace: String,
    interval_ms: u64,
    callback: Arc<dyn ConfigPollCallback>,
    runtime: &crate::runtime::Runtime,
) -> Result<PollHandle, VeloxError> {
    validate_poll_interval_ms(interval_ms)?;
    let (stop, stop_rx) = watch::channel(false);
    let stopped = Arc::new(AtomicBool::new(false));
    let runtime_shutdown = runtime.subscribe();
    let handle = PollHandle {
        stop,
        stopped: stopped.clone(),
    };
    let task_ns = namespace.clone();
    let task_stopped = stopped.clone();
    runtime.spawn(async move {
        poll_loop(PollLoop {
            client,
            namespace: task_ns,
            interval_ms,
            callback,
            stop_rx,
            runtime_shutdown,
            stopped: task_stopped,
            last: None,
        })
        .await;
    });
    Ok(handle)
}

struct PollLoop {
    client: Arc<ConfigClient>,
    namespace: String,
    interval_ms: u64,
    callback: Arc<dyn ConfigPollCallback>,
    stop_rx: watch::Receiver<bool>,
    runtime_shutdown: watch::Receiver<bool>,
    stopped: Arc<AtomicBool>,
    last: Option<NamespaceValues>,
}

async fn poll_loop(mut state: PollLoop) {
    // 首次立即拉取并回调一次。
    loop {
        if state.stopped.load(Ordering::SeqCst) || *state.runtime_shutdown.borrow() {
            break;
        }
        match state.client.get_namespace(&state.namespace).await {
            Ok(values) => {
                let changed = match &state.last {
                    Some(prev) => prev != &values,
                    None => true,
                };
                if changed {
                    state.last = Some(values.clone());
                    state.callback.on_change(&state.namespace, &values);
                }
            }
            Err(err) => {
                // 拉取失败按读重试策略已在传输层消化；仍失败则本轮放弃，下轮再试。
                let _ = err;
            }
        }
        let delay = Duration::from_millis(state.interval_ms);
        tokio::select! {
            _ = state.stop_rx.changed() => break,
            _ = state.runtime_shutdown.changed() => break,
            _ = tokio::time::sleep(delay) => {}
        }
    }
}
