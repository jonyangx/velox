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

use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION};
use tracing::info;
use velox_common::{AuthGuard, AuthScope};

use velox_mesh::{
    api,
    config::{Config, DiscoveryMode},
    discovery::{self, Discovery, WatchOptions},
    policy_sync::{self, PolicySyncTracker},
    protection::ProtectionManager,
    serve, MeshRuntime, MeshState,
};

fn main() -> anyhow::Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run())
}

fn build_control_client(
    connect_timeout: Duration,
    timeout: Duration,
    auth_token: &str,
) -> anyhow::Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(connect_timeout)
        .timeout(timeout);
    if !auth_token.is_empty() {
        let mut headers = HeaderMap::new();
        let mut val = HeaderValue::from_str(&format!("Bearer {auth_token}"))
            .map_err(|_| anyhow::anyhow!("控制面 auth_token 包含非法 HTTP Header 字符"))?;
        val.set_sensitive(true);
        headers.insert(AUTHORIZATION, val);
        builder = builder.default_headers(headers);
    }
    Ok(builder.build()?)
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

    // 控制面 client：registry 拉取，短超时快速失败走降级；配置了 auth_token 时自动附带 Bearer 头
    let control_http = build_control_client(
        Duration::from_secs(3),
        Duration::from_secs(5),
        &cfg.registry.auth_token,
    )?;
    // 数据面 client：代理转发（legacy h1 通道；既有构建参数逐字节不动，FR-13）
    let proxy_http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(cfg.proxy.connect_timeout_secs))
        .timeout(Duration::from_secs(cfg.proxy.request_timeout_secs))
        .build()?;

    let discovery = Arc::new(Discovery::new(cfg.registry.endpoint.clone(), control_http));
    discovery.set_discovery_mode(cfg.registry.discovery_mode);

    let state = Arc::new(MeshState {
        discovery: Arc::clone(&discovery),
        http: proxy_http,
        started_at: Instant::now(),
    });

    // 流量韧性保护管理器（005）+ 动态策略同步状态（008）+ 插件注册表（002）：
    // assemble_full 自动注册快照清理钩子至 discovery；
    // h3 等插件 start 失败 → Failed 带原因（进程仍启动，管理面可见，§4.9.1）
    let protection = Arc::new(ProtectionManager::with_routing(
        cfg.protection.clone(),
        cfg.load_balancer.strategy,
        cfg.load_balancer.preferred_zone.clone(),
        cfg.routing.clone(),
    ));
    let policy_sync = if cfg.config_center.enabled {
        PolicySyncTracker::enabled_initial()
    } else {
        PolicySyncTracker::disabled()
    };
    let rt = MeshRuntime::assemble_full(
        Arc::clone(&state),
        &cfg.plugins,
        Arc::clone(&protection),
        Arc::clone(&policy_sync),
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

    // 启动首拉（短超时 5s 快速首拉）：失败不阻断启动（降级语义），由 watcher/poller 持续重试
    match discovery.refresh().await {
        Ok(n) => info!(instances = n, "initial registry snapshot loaded"),
        Err(e) => tracing::warn!(error = %e, "initial registry snapshot failed, will retry"),
    }

    // 关停广播通道：ctrl_c 后通知后台任务、入站 accept 循环与管理面 server 优雅退出
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    // drain 任务同通道收敛（§4.9.2）
    rt.plugins.attach_shutdown(shutdown_rx.clone());

    // 后台服务发现任务：按 discovery_mode 选择 Watch 长轮询或 Poll 周期刷新（带优雅退出通道）
    let discovery_task = match cfg.registry.discovery_mode {
        DiscoveryMode::Watch => {
            // watch 专用 client：超时 = watch_timeout_secs + 10s，防止 5s 短超时误掐断长轮询
            let watch_http = build_control_client(
                Duration::from_secs(3),
                Duration::from_secs(cfg.registry.watch_timeout_secs + 10),
                &cfg.registry.auth_token,
            )?;
            let opts = WatchOptions {
                timeout: Duration::from_secs(cfg.registry.watch_timeout_secs),
                backoff_base: Duration::from_millis(cfg.registry.watch_backoff_base_ms),
                backoff_max: Duration::from_millis(cfg.registry.watch_backoff_max_ms),
            };
            let discovery = Arc::clone(&discovery);
            tokio::spawn(discovery::run_watcher(
                discovery,
                watch_http,
                opts,
                shutdown_rx.clone(),
            ))
        }
        DiscoveryMode::Poll => {
            let discovery = Arc::clone(&discovery);
            let interval = Duration::from_secs(cfg.registry.poll_secs);
            tokio::spawn(discovery::run_poller(
                discovery,
                interval,
                shutdown_rx.clone(),
            ))
        }
    };

    // 后台动态治理策略 Watch 任务（008）：仅 config_center.enabled=true 时创建独立长超时 client 并启动
    let config_watch_task = if cfg.config_center.enabled {
        let config_watch_http = build_control_client(
            Duration::from_secs(3),
            Duration::from_secs(cfg.config_center.watch_timeout_secs + 10),
            &cfg.config_center.auth_token,
        )?;
        Some(tokio::spawn(policy_sync::run_config_watcher(
            cfg.config_center.clone(),
            config_watch_http,
            protection,
            policy_sync,
            shutdown_rx.clone(),
        )))
    } else {
        None
    };

    let admin_guard = AuthGuard::from_config(&cfg.auth, AuthScope::AllExceptHealthz);
    let admin_app = api::admin_router_with_auth(Arc::clone(&rt), admin_guard);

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
        discovery_mode = cfg.registry.discovery_mode.as_str(),
        poll_secs = cfg.registry.poll_secs,
        lb_strategy = ?cfg.load_balancer.strategy,
        preferred_zone = %cfg.load_balancer.preferred_zone,
        config_center_enabled = cfg.config_center.enabled,
        admin_auth_enabled = cfg.auth.enabled,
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
    // 广播关停：入站循环停止 accept、存量连接排空；管理面优雅排空；发现任务退出；
    // drain 任务同通道收敛；等全部任务确认退出后再结束进程
    let _ = shutdown_tx.send(true);
    let _ = discovery_task.await;
    if let Some(task) = config_watch_task {
        let _ = task.await;
    }
    let _ = inbound.await;
    let _ = admin.await;
    Ok(())
}
