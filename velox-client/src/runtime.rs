//! 后台任务监督与统一优雅退出（NFR-3/AC-15）。
//!
//! 每客户端实例的任务拓扑：每已注册实例 1 个心跳任务；每个 watch 会话 1 个长轮询任务；
//! 每个启用的 poll helper 1 个刷新任务。全部任务经 shutdown watch 通道退出，close() 幂等。

use std::future::Future;
use std::sync::Mutex;
use std::time::Duration;

use tokio::sync::watch;

/// 任务监督器（持有 shutdown 广播与任务句柄表）。
pub(crate) struct Runtime {
    shutdown: watch::Sender<bool>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl Runtime {
    /// 创建监督器。
    pub(crate) fn new() -> Self {
        let (shutdown, _) = watch::channel(false);
        Self {
            shutdown,
            tasks: Mutex::new(Vec::new()),
        }
    }

    /// 订阅关停信号（任务侧持有 receiver）。
    pub(crate) fn subscribe(&self) -> watch::Receiver<bool> {
        self.shutdown.subscribe()
    }

    /// 登记并启动后台任务。
    pub(crate) fn spawn<F>(&self, fut: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let handle = tokio::spawn(fut);
        if let Ok(mut tasks) = self.tasks.lock() {
            tasks.push(handle);
        }
    }

    /// 统一关停：广播 + 有界等待（5s）；幂等。
    pub(crate) async fn close(&self) {
        let _ = self.shutdown.send(true);
        let handles: Vec<_> = self
            .tasks
            .lock()
            .map(|mut t| std::mem::take(&mut *t))
            .unwrap_or_default();
        let joined = async {
            for handle in handles {
                let _ = handle.await;
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(5), joined).await;
    }
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new()
    }
}

/// Drop 兜底用：当前 tokio runtime 句柄（无 runtime 时 None，走 TTL 兜底）。
pub(crate) fn current_handle() -> Option<tokio::runtime::Handle> {
    tokio::runtime::Handle::try_current().ok()
}
