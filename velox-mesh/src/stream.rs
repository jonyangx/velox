//! 流式体包装：空闲/截止超时 + drain 强制中断 + 在途计数（02-architecture §4.5.3/§4.9）。
//!
//! 两个等价包装：[`TimeoutBody`]（`http_body` 级，h2/h3 出站 body）与
//! [`TimeoutStream`]（`Stream` 级，reqwest `bytes_stream`）。
//! [`InflightGuard`] 持有插件 cell 的在途计数句柄，Drop 时递减并唤醒 drain 任务
//! （drain 收敛依据，§4.9.2）；`cancel` watch 由 drain 到期强制中断置位（§4.9.3）。

use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{ready, Context, Poll};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use futures::Stream;
use http_body::Frame;
use tokio::sync::{watch, Notify};

/// body 帧错误统一形态（axum `Body` 要求 `Into<BoxError>`）。
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// 在途计数 cell（插件 cell 持有；guard Drop 递减并唤醒 drain 等待者）。
#[derive(Debug, Default)]
pub struct InflightCell {
    count: AtomicUsize,
    notify: Arc<Notify>,
}

impl InflightCell {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    /// notify 句柄（Arc：drain 任务跨 await 持有，不跨锁临界区）。
    pub(crate) fn notify_handle(&self) -> Arc<Notify> {
        Arc::clone(&self.notify)
    }
}

/// 在途流/请求计数句柄（RAII）：构造即 +1，Drop 即 -1 并 notify。
#[derive(Debug)]
pub struct InflightGuard {
    cell: Arc<InflightCell>,
}

impl InflightGuard {
    pub fn acquire(cell: &Arc<InflightCell>) -> Self {
        cell.count.fetch_add(1, Ordering::SeqCst);
        Self {
            cell: Arc::clone(cell),
        }
    }

    /// 再取一个等价句柄（fallback 重试期保持应用插件在途计数连续，见 proxy::forward）。
    pub fn fork(&self) -> Self {
        Self::acquire(&self.cell)
    }

    pub fn count(&self) -> usize {
        self.cell.count()
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        let remaining = self.cell.count.fetch_sub(1, Ordering::SeqCst);
        if remaining == 1 {
            // 归零唤醒 drain 任务（无轮询风暴；drain 任务另有 100ms 兜底轮询）
            self.cell.notify.notify_one();
        }
    }
}

/// 超时口径（D-4）：流式请求 = 空闲超时（每帧重置）；普通请求 = 截止时刻（总超时封顶）。
#[derive(Debug, Clone)]
pub enum FlowLimit {
    Idle(Duration),
    Deadline(Instant),
}

/// 包装终止原因（客户端可感知的连接终止；02 §4.9.3「中断可感知」）。
#[derive(Debug)]
pub enum TimeoutError {
    /// 空闲超空闲上界（`stream_idle_timeout_secs`）
    Idle {
        plugin: &'static str,
        idle_secs: u64,
    },
    /// 请求级总超时到期（Normal 分类）
    Deadline { plugin: &'static str },
    /// drain 窗口到期强制中断（cancel watch 置位）
    Cancelled { plugin: &'static str },
}

impl std::fmt::Display for TimeoutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TimeoutError::Idle { plugin, idle_secs } => {
                write!(f, "stream idle timeout ({plugin}, {idle_secs}s)")
            }
            TimeoutError::Deadline { plugin } => write!(f, "request deadline exceeded ({plugin})"),
            TimeoutError::Cancelled { plugin } => {
                write!(f, "stream cancelled by plugin drain ({plugin})")
            }
        }
    }
}

impl std::error::Error for TimeoutError {}

/// 超时 + 中断 + 在途计数的公共控制面（两个包装共用）。
struct TimeoutControl {
    limit: Option<FlowLimit>,
    timer: Option<Pin<Box<tokio::time::Sleep>>>,
    cancel: Option<watch::Receiver<bool>>,
    plugin: &'static str,
    /// 在途计数句柄（RAII 持有至 body 终止；Drop 递减即 drain 收敛信号，非读取字段）
    #[allow(dead_code)]
    guards: Vec<InflightGuard>,
}

impl TimeoutControl {
    fn new(
        limit: Option<FlowLimit>,
        cancel: Option<watch::Receiver<bool>>,
        plugin: &'static str,
        guards: Vec<InflightGuard>,
    ) -> Self {
        let timer = limit.as_ref().map(|limit| match limit {
            FlowLimit::Idle(d) => {
                Box::pin(tokio::time::sleep_until(tokio::time::Instant::now() + *d))
            }
            FlowLimit::Deadline(t) => {
                Box::pin(tokio::time::sleep_until(tokio::time::Instant::from_std(*t)))
            }
        });
        Self {
            limit,
            timer,
            cancel,
            plugin,
            guards,
        }
    }

    /// 一帧到达后的口径处理：Idle 重置计时，Deadline 不变。
    fn on_frame(&mut self) {
        if let Some(FlowLimit::Idle(d)) = self.limit {
            self.timer = Some(Box::pin(tokio::time::sleep_until(
                tokio::time::Instant::now() + d,
            )));
        }
    }

    /// Pending 期判定：Ready(Ok) = 继续等待；Ready(Err) = 终止；Pending = 已注册唤醒。
    fn check_pending(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), TimeoutError>> {
        use std::future::Future;
        if let Some(cancel) = self.cancel.as_mut() {
            if *cancel.borrow_and_update() {
                tracing::warn!(plugin = self.plugin, "stream cancelled by drain");
                return Poll::Ready(Err(TimeoutError::Cancelled {
                    plugin: self.plugin,
                }));
            }
        }
        if let Some(timer) = self.timer.as_mut() {
            // timer: &mut Pin<Box<Sleep>>；Pin<Box<F>> 恒 Unpin，poll 直接可用
            let () = ready!(timer.as_mut().poll(cx));
            match self.limit {
                Some(FlowLimit::Idle(d)) => {
                    let idle_secs = d.as_secs();
                    tracing::warn!(plugin = self.plugin, idle_secs, "stream idle timeout");
                    return Poll::Ready(Err(TimeoutError::Idle {
                        plugin: self.plugin,
                        idle_secs,
                    }));
                }
                Some(FlowLimit::Deadline(_)) => {
                    tracing::warn!(plugin = self.plugin, "request deadline exceeded");
                    return Poll::Ready(Err(TimeoutError::Deadline {
                        plugin: self.plugin,
                    }));
                }
                None => unreachable!("timer 存在则 limit 存在"),
            }
        }
        Poll::Ready(Ok(()))
    }
}

/// `http_body` 级包装（h2 `Incoming` / h3 帧流）：trailers 帧原样透传
/// （仅对 trailer 名做 hop-by-hop 过滤由调用方在头层处理，此处不过滤帧）。
pub struct TimeoutBody<B> {
    inner: B,
    control: TimeoutControl,
}

impl<B> TimeoutBody<B> {
    pub fn new(
        inner: B,
        limit: Option<FlowLimit>,
        cancel: Option<watch::Receiver<bool>>,
        plugin: &'static str,
        guards: Vec<InflightGuard>,
    ) -> Self {
        Self {
            inner,
            control: TimeoutControl::new(limit, cancel, plugin, guards),
        }
    }
}

impl<B> http_body::Body for TimeoutBody<B>
where
    B: http_body::Body<Data = Bytes> + Unpin,
    B::Error: Into<BoxError>,
{
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = &mut *self;
        match Pin::new(&mut this.inner).poll_frame(cx) {
            Poll::Pending => {
                if let Err(e) = ready!(this.control.check_pending(cx)) {
                    return Poll::Ready(Some(Err(e.into())));
                }
                Poll::Pending
            }
            Poll::Ready(Some(Ok(frame))) => {
                this.control.on_frame();
                // trailers 名 hop-by-hop 过滤（§4.3.2：仅过滤 trailer 名，其余原样）
                let frame = match frame.into_trailers() {
                    Ok(trailers) => {
                        http_body::Frame::trailers(filter_hop_by_hop_trailers(&trailers))
                    }
                    Err(frame) => frame,
                };
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(other) => {
                // 错误统一包装为 BoxError（B::Error → BoxError；Frame 本体不动）
                Poll::Ready(other.map(|res| res.map_err(std::convert::Into::into)))
            }
        }
    }
}

/// trailers 名单 hop-by-hop 过滤（h2 响应 trailers 保真透传的边界，§4.3.2）。
fn filter_hop_by_hop_trailers(map: &axum::http::HeaderMap) -> axum::http::HeaderMap {
    let mut out = axum::http::HeaderMap::with_capacity(map.len());
    for (name, value) in map {
        if crate::proxy::is_hop_by_hop(name) {
            continue;
        }
        out.append(name.clone(), value.clone());
    }
    out
}

/// `Stream` 级包装（reqwest `bytes_stream`，h1 通道）。
pub struct TimeoutStream<S> {
    inner: S,
    control: TimeoutControl,
}

impl<S> TimeoutStream<S> {
    pub fn new(
        inner: S,
        limit: Option<FlowLimit>,
        cancel: Option<watch::Receiver<bool>>,
        plugin: &'static str,
        guards: Vec<InflightGuard>,
    ) -> Self {
        Self {
            inner,
            control: TimeoutControl::new(limit, cancel, plugin, guards),
        }
    }
}

impl<S> Stream for TimeoutStream<S>
where
    S: Stream<Item = Result<Bytes, BoxError>> + Unpin,
{
    type Item = Result<Bytes, BoxError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        match Pin::new(&mut this.inner).poll_next(cx) {
            Poll::Pending => {
                if let Err(e) = ready!(this.control.check_pending(cx)) {
                    return Poll::Ready(Some(Err(e.into())));
                }
                Poll::Pending
            }
            Poll::Ready(Some(Ok(item))) => {
                this.control.on_frame();
                Poll::Ready(Some(Ok(item)))
            }
            Poll::Ready(other) => {
                // 错误统一包装为 BoxError（源错误已是 BoxError，直透）
                Poll::Ready(other)
            }
        }
    }
}

/// 响应体租约包装：将服务级限流并发租约（[`crate::protection::RateLimitLease`]）
/// 绑定至响应体完整生命周期，读完或客户端提前断连导致 Body Drop 时自动归还并发名额。
struct LeaseBody {
    inner: axum::body::Body,
    _lease: crate::protection::RateLimitLease,
}

impl http_body::Body for LeaseBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        http_body::Body::is_end_stream(&self.inner)
    }

    fn size_hint(&self) -> http_body::SizeHint {
        http_body::Body::size_hint(&self.inner)
    }
}

/// 将限流并发租约附加到响应体生命周期（RAII）：响应体读完或客户端提前断开 Drop 后释放租约。
pub fn attach_lease(
    resp: axum::response::Response,
    lease: crate::protection::RateLimitLease,
) -> axum::response::Response {
    let (parts, body) = resp.into_parts();
    axum::response::Response::from_parts(
        parts,
        axum::body::Body::new(LeaseBody {
            inner: body,
            _lease: lease,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt; // Stream::next 扩展方法（测试侧消费 TimeoutStream）
    use std::task::Poll;
    use std::time::Duration;

    /// 恒 Pending 的最小 body（空闲超时触发用）。
    struct PendingBody;
    impl http_body::Body for PendingBody {
        type Data = Bytes;
        type Error = BoxError;
        fn poll_frame(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
            Poll::Pending
        }
    }

    /// 固定序列的流（持续数据不误杀用例）。
    fn seq_stream<I>(items: I) -> futures::stream::Iter<I::IntoIter>
    where
        I: IntoIterator<Item = Result<Bytes, BoxError>>,
    {
        futures::stream::iter(items)
    }

    fn b(s: &str) -> Result<Bytes, BoxError> {
        Ok(Bytes::from(s.to_string()))
    }

    #[tokio::test]
    async fn stream_idle_timeout_errors_when_no_data() {
        let mut s = TimeoutStream::new(
            futures::stream::pending::<Result<Bytes, BoxError>>(),
            Some(FlowLimit::Idle(Duration::from_millis(20))),
            None,
            "h1",
            vec![],
        );
        let out = tokio::time::timeout(Duration::from_secs(2), s.next()).await;
        let item = out.expect("不应挂死");
        assert!(matches!(item, Some(Err(_))), "空闲超时应产出错误帧");
        if let Some(Err(e)) = item {
            assert!(e.to_string().contains("idle timeout"), "{e}");
        }
    }

    #[tokio::test]
    async fn stream_with_continuous_data_is_not_killed() {
        // 10 项 × 10ms 间隔 < idle 500ms：空闲重置口径下全部送达
        let inner = seq_stream((0..10).map(|i| b(&format!("e{i}"))));
        let mut s = TimeoutStream::new(
            inner,
            Some(FlowLimit::Idle(Duration::from_millis(500))),
            None,
            "h1",
            vec![],
        );
        let mut count = 0;
        while let Some(item) = s.next().await {
            assert!(item.is_ok(), "持续数据不应被误杀：{item:?}");
            count += 1;
        }
        assert_eq!(count, 10);
    }

    #[tokio::test]
    async fn stream_cancel_watch_forces_termination() {
        let (tx, rx) = watch::channel(false);
        let mut s = TimeoutStream::new(
            futures::stream::pending::<Result<Bytes, BoxError>>(),
            None,
            Some(rx),
            "h2",
            vec![],
        );
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let _ = tx.send(true);
        });
        let item = tokio::time::timeout(Duration::from_secs(2), s.next())
            .await
            .expect("不应挂死");
        assert!(matches!(item, Some(Err(_))));
        if let Some(Err(e)) = item {
            assert!(e.to_string().contains("cancelled"), "{e}");
        }
    }

    #[tokio::test]
    async fn body_deadline_limits_normal_streaming() {
        let mut body = TimeoutBody::new(
            PendingBody,
            Some(FlowLimit::Deadline(
                Instant::now() + Duration::from_millis(20),
            )),
            None,
            "h2",
            vec![],
        );
        use http_body_util::BodyExt;
        let out = tokio::time::timeout(Duration::from_secs(2), body.frame()).await;
        let item = out.expect("不应挂死");
        assert!(matches!(item, Some(Err(_))));
        if let Some(Err(e)) = item {
            assert!(e.to_string().contains("deadline"), "{e}");
        }
    }

    #[tokio::test]
    async fn inflight_guard_counts_and_notifies() {
        let cell = Arc::new(InflightCell::new());
        let g1 = InflightGuard::acquire(&cell);
        let g2 = g1.fork();
        assert_eq!(cell.count(), 2);
        assert_eq!(g1.count(), 2);

        // Drop 归零唤醒等待者（drain 任务收敛依据）
        let waiter = {
            let cell = Arc::clone(&cell);
            tokio::spawn(async move { cell.notify.notified().await })
        };
        drop(g2);
        drop(g1);
        tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("归零应唤醒 notify 等待者")
            .expect("waiter 不应 panic");
        assert_eq!(cell.count(), 0);
    }

    #[tokio::test]
    async fn attach_lease_holds_until_body_dropped() {
        use http_body_util::BodyExt;

        let clock = Arc::new(crate::protection::MockClock::new());
        let limiter = crate::protection::ServiceRateLimiter::new(
            &crate::config::RateLimitConfig {
                enabled: true,
                qps: 0,
                burst: 0,
                max_concurrent: 1,
            },
            clock,
        );

        let lease = limiter.try_acquire().expect("首个并发租约应成功获取");
        assert_eq!(limiter.view().inflight, 1);

        let resp = axum::response::Response::new(axum::body::Body::from("hello-stream"));
        let resp = attach_lease(resp, lease);

        // 响应体未消费/Drop 前租约保持持有
        assert_eq!(limiter.view().inflight, 1);
        assert!(limiter.try_acquire().is_err());

        let mut body = resp.into_body();
        let frame = body
            .frame()
            .await
            .expect("应产出数据帧")
            .expect("数据帧不应出错");
        assert_eq!(
            frame.into_data().expect("应为 data 帧"),
            Bytes::from_static(b"hello-stream")
        );
        assert_eq!(limiter.view().inflight, 1);

        // Body Drop 后租约自动释放，并发名额立即恢复
        drop(body);
        assert_eq!(limiter.view().inflight, 0);

        // 提前断开场景（未消费直接 Drop 响应）同样确定性释放
        let lease2 = limiter.try_acquire().expect("释放后应可再次获取租约");
        assert_eq!(limiter.view().inflight, 1);
        let resp2 = attach_lease(
            axum::response::Response::new(axum::body::Body::from("early-drop")),
            lease2,
        );
        assert_eq!(limiter.view().inflight, 1);
        drop(resp2);
        assert_eq!(limiter.view().inflight, 0);
        assert!(limiter.try_acquire().is_ok());
    }

    #[allow(unused)]
    fn poll_is_used(p: Poll<()>) -> Poll<()> {
        p
    }
}
