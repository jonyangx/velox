//! velox-mesh 服务网关入口（宿主机 daemon，per-host sidecar）。
//!
//! 职责边界（见 velox-mono/docs/subsystems.md）：只做流量转发与服务发现接入，
//! 不做注册数据管理、不做配置存储。main 只负责装配；
//! 模块导出与共享状态定义见 src/lib.rs。
//!
//! 002 装配变化（ADR 0006）：插件注册表（配置声明初始集合，fail-fast）→
//! 数据面入站替换为 serve.rs 逐连接协商循环（h2c/h1）；管理面保持 axum::serve。

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tracing::info;

use velox_mesh::{
    api, config::Config, discovery, discovery::Discovery, serve, MeshRuntime, MeshState,
};

fn main() -> anyhow::Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run())
}

async fn run() -> anyhow::Result<()> {
    let cfg = Config::load(std::env::args().nth(1).as_deref())?;

    // 日志初始化（addlog）：spawn_blocking 执行启动期同步 IO，不占用 tokio worker；
    // poller/两个 server 的 JoinHandle 已在下方保存，ctrl_c 路径统一 await 后释放 guard
    let log_cfg = cfg.log.clone();
    let log_level = cfg.log_level.clone();
    let _log_guard = tokio::task::spawn_blocking(move || {
        velox_common::init(env!("CARGO_PKG_NAME"), &log_cfg, &log_level)
    })
    .await
    .map_err(|e| anyhow::anyhow!("日志初始化任务失败：{e}"))??;

    // 控制面 client：registry 拉取，短超时快速失败走降级
    let control_http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(5))
        .build()?;
    // 数据面 client：代理转发（legacy h1 通道；既有构建参数逐字节不动，FR-13）
    let proxy_http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(cfg.proxy.connect_timeout_secs))
        .timeout(Duration::from_secs(cfg.proxy.request_timeout_secs))
        .build()?;

    let discovery = Arc::new(Discovery::new(cfg.registry.endpoint.clone(), control_http));

    // 启动首拉：失败不阻断启动（降级语义），由 poller 持续重试
    match discovery.refresh().await {
        Ok(n) => info!(instances = n, "initial registry snapshot loaded"),
        Err(e) => tracing::warn!(error = %e, "initial registry snapshot failed, will retry"),
    }

    let state = Arc::new(MeshState {
        discovery: Arc::clone(&discovery),
        http: proxy_http,
        started_at: Instant::now(),
    });

    // 插件注册表（002）：TOML `[plugins]` 声明初始集合（Config::load 已 fail-fast 校验）；
    // h3 等插件 start 失败 → Failed 带原因（进程仍启动，管理面可见，§4.9.1）
    let rt = MeshRuntime::assemble(
        Arc::clone(&state),
        &cfg.plugins,
        Duration::from_secs(cfg.proxy.request_timeout_secs),
        Duration::from_secs(cfg.proxy.stream_idle_timeout_secs),
    )?;
    for view in rt.plugins.snapshot() {
        info!(
            plugin = %view.name,
            protocol = %view.protocol,
            spec_version = %view.spec_version,
            state = %view.state,
            "plugin loaded"
        );
    }

    // 关停广播通道：ctrl_c 后通知后台任务、入站 accept 循环与管理面 server 优雅退出
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    // drain 任务同通道收敛（§4.9.2）
    rt.plugins.attach_shutdown(shutdown_rx.clone());

    // 后台任务：周期刷新服务快照（带优雅退出通道）
    let poller = {
        let discovery = Arc::clone(&discovery);
        let interval = Duration::from_secs(cfg.registry.poll_secs);
        tokio::spawn(discovery::run_poller(
            discovery,
            interval,
            shutdown_rx.clone(),
        ))
    };

    let admin_app = api::admin_router(Arc::clone(&rt));

    let inbound_addr: SocketAddr = cfg
        .server
        .inbound_addr
        .parse()
        .map_err(|e| anyhow::anyhow!("非法数据面地址 '{}'：{e}", cfg.server.inbound_addr))?;
    let admin_addr: SocketAddr = cfg
        .server
        .admin_addr
        .parse()
        .map_err(|e| anyhow::anyhow!("非法管理面地址 '{}'：{e}", cfg.server.admin_addr))?;

    let inbound_listener = tokio::net::TcpListener::bind(inbound_addr).await?;
    let admin_listener = tokio::net::TcpListener::bind(admin_addr).await?;
    info!(
        version = env!("CARGO_PKG_VERSION"),
        inbound = %inbound_addr,
        admin = %admin_addr,
        registry = discovery.endpoint(),
        poll_secs = cfg.registry.poll_secs,
        "velox-mesh started (per-host daemon)"
    );

    // 数据面：逐连接协商 accept 循环（002 §4.6，替代 axum::serve）；
    // 管理面：axum::serve + h1（口径不变）。
    // 收到关停信号后停止 accept 并排空存量连接/在途请求。
    let inbound = {
        let rt = Arc::clone(&rt);
        let shutdown = shutdown_rx.clone();
        tokio::spawn(async move {
            serve::serve_inbound(inbound_listener, rt, shutdown).await;
        })
    };
    let admin = {
        let mut shutdown = shutdown_rx.clone();
        tokio::spawn(async move {
            if let Err(e) = axum::serve(admin_listener, admin_app)
                .with_graceful_shutdown(async move {
                    // 关停信号到达（或发送端关闭）即开始排空
                    let _ = shutdown.changed().await;
                })
                .await
            {
                tracing::error!(error = %e, "admin server exited with error");
            }
        })
    };

    tokio::signal::ctrl_c().await?;
    info!("shutdown signal received");
    // 广播关停：入站循环停止 accept、存量连接排空；管理面优雅排空；poller 退出；
    // drain 任务同通道收敛；等全部任务确认退出后再结束进程
    let _ = shutdown_tx.send(true);
    let _ = poller.await;
    let _ = inbound.await;
    let _ = admin.await;
    Ok(())
}
