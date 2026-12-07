//! 隔离 E2E 共享测试支撑（`feature = "test-support"`，仅供各子系统 `[dev-dependencies]` 启用）。
//!
//! 职责（对应 BRD-006 A2/C3/Q1/Q3）：
//! - **内存日志假 sink 接缝**：在不触发磁盘写入与文件轮转的前提下，承接 `tracing` 与
//!   `velox_common::ResolvedLevel`，支持隔离断言染色日志（如 `[vx-probe]`）、WARN 降级、
//!   ERROR 持久化故障等埋点；
//! - **公共本地 Mock Server（`mocks`）**：按 `velox-mono/docs/subsystems.md` 与
//!   `semantic-spec.md` 权威契约实现 Mock Registry / Mock Config / Mock Mesh / Mock Upstream，
//!   统一绑定 `127.0.0.1:0`，Drop 时优雅关闭，零固定端口冲突；
//! - **临时目录与端口工具**：UUID 隔离临时目录（Drop 自动清理）与子进程黑盒测试辅助。

pub mod mocks;

use std::future::Future;
use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, Once};

use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::Layer;
use uuid::Uuid;

use crate::log::ResolvedLevel;

/// 内存日志捕获缓冲（实现 `tracing_subscriber::fmt::MakeWriter`）。
///
/// 替代生产文件轮转 sink，零磁盘 IO、线程安全、可随时读取快照行。
#[derive(Clone, Default)]
pub struct MemoryLogSink {
    buf: Arc<Mutex<Vec<u8>>>,
}

/// 写锁守卫（供 `MakeWriter` 每次事件格式化写入）。
pub struct MemoryLogWriter<'a>(MutexGuard<'a, Vec<u8>>);

impl MemoryLogSink {
    pub fn new() -> Self {
        Self::default()
    }

    /// 读取当前已捕获的全部日志行。
    pub fn lines(&self) -> Vec<String> {
        let guard = self.buf.lock().unwrap_or_else(|e| e.into_inner());
        String::from_utf8_lossy(&guard)
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// 是否存在包含指定子串的日志行。
    pub fn contains(&self, needle: &str) -> bool {
        self.lines().iter().any(|l| l.contains(needle))
    }

    /// 过滤返回包含指定子串的所有日志行。
    pub fn lines_matching(&self, needle: &str) -> Vec<String> {
        self.lines()
            .into_iter()
            .filter(|l| l.contains(needle))
            .collect()
    }

    /// 清空已捕获日志（供多阶段用例分段断言）。
    pub fn clear(&self) {
        let mut guard = self.buf.lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for MemoryLogSink {
    type Writer = MemoryLogWriter<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        MemoryLogWriter(self.buf.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

impl Write for MemoryLogWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

/// 进程内一次性安装全局兜底订阅者（`io::sink`，max_level = TRACE）。
///
/// 避免并发测试中某个 callsite 在无订阅者时被缓存为 `Interest::never()`，导致后续
/// scoped 捕获用例收不到事件。
pub fn init_test_tracing() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let _ = tracing::subscriber::set_global_default(
            tracing_subscriber::fmt()
                .with_writer(std::io::sink)
                .with_max_level(tracing::Level::TRACE)
                .with_ansi(false)
                .finish(),
        );
    });
}

/// 按给定 [`ResolvedLevel`] 构造内存日志 `tracing::Dispatch` 与捕获句柄。
///
/// 这是 `velox_common::init` 的轻量可测性接缝：复用同一等级过滤器，不创建磁盘目录、
/// 不写轮转文件、不安装全局默认订阅者（测试通过 `tracing::dispatcher::with_default`
/// 或 `set_default` 局部生效）。
pub fn build_memory_dispatch(level: &ResolvedLevel) -> (tracing::Dispatch, MemoryLogSink) {
    let sink = MemoryLogSink::new();
    let layer = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_writer(sink.clone())
        .with_filter(level.filter().clone());
    let subscriber = tracing_subscriber::registry().with(layer);
    (tracing::Dispatch::new(subscriber), sink)
}

/// 在全量（INFO 及以上）内存日志 sink 下运行异步测试块，返回 `(结果, 日志行)`。
///
/// 使用 `tracing::instrument::WithSubscriber` 绑定局部 Dispatch，即使在多线程 tokio
/// runtime（跨线程 poll）中也能可靠捕获被测 Future 及其内部逻辑发出的日志。
pub async fn capture_logs_async<F, T>(fut: F) -> (T, Vec<String>)
where
    F: Future<Output = T>,
{
    init_test_tracing();
    let sink = MemoryLogSink::new();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(sink.clone())
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .finish();
    let dispatch = tracing::Dispatch::new(subscriber);
    let out = tracing::instrument::WithSubscriber::with_subscriber(fut, dispatch).await;
    (out, sink.lines())
}

/// 按给定 [`ResolvedLevel`] 捕获异步块日志（验证等级链与过滤效果）。
pub async fn capture_logs_with_level_async<F, T>(
    level: &ResolvedLevel,
    fut: F,
) -> (T, MemoryLogSink)
where
    F: Future<Output = T>,
{
    init_test_tracing();
    let (dispatch, sink) = build_memory_dispatch(level);
    let out = tracing::instrument::WithSubscriber::with_subscriber(fut, dispatch).await;
    (out, sink)
}

/// UUID 隔离临时目录守卫：Drop 时自动递归清理，防止测试残留文件。
#[derive(Debug)]
pub struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    pub fn new(prefix: &str) -> std::io::Result<Self> {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// 申请一个本机空闲 TCP 端口（供子进程黑盒测试配置使用）。
pub fn pick_free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1:0 失败");
    listener.local_addr().expect("读取 local_addr 失败").port()
}

/// 子进程 RAII 守卫：Drop 时确保 kill + wait，彻底避免测试失败路径残留孤儿/僵尸进程。
pub struct ChildGuard {
    child: std::process::Child,
}

impl ChildGuard {
    pub fn new(child: std::process::Child) -> Self {
        Self { child }
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.child.try_wait()
    }

    /// 发送 SIGINT 并在超时内等待进程退出；超时则强杀回收并返回 None。
    pub async fn sigint_and_wait(
        &mut self,
        timeout: std::time::Duration,
    ) -> Option<std::process::ExitStatus> {
        let pid = self.child.id().to_string();
        let _ = std::process::Command::new("kill")
            .args(["-INT", &pid])
            .status();
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            if let Ok(Some(st)) = self.child.try_wait() {
                return Some(st);
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        None
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}
