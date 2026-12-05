//! 协议验收假上游（fixture）：h2c echo / SSE 分段流 / A2A card / MCP Streamable 桩。
//!
//! 服务对象：acceptance.sh 段 4.10「插件化与多协议冒烟」（02-architecture §6.3）。
//! 监听 `127.0.0.1:9200`（acceptance 固定端口规划）；hyper-util auto builder 逐连接
//! 服务（h1 + h2c prior-knowledge 均可），上游行为与配置无关、全路径幂等。

use std::net::SocketAddr;

use fixture_protocols::http;
use tracing::info;

fn main() -> anyhow::Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run())
}

async fn run() -> anyhow::Result<()> {
    // 日志初始化（velox-common log 组件；fixture 无文件侧诉求，console 即可）
    let log_cfg = velox_common::LogConfig::default();
    let log_level = velox_common::resolve_level(&log_cfg, None, "FIXTURE")?;
    velox_common::init(env!("CARGO_PKG_NAME"), &log_cfg, &log_level)?;

    let addr: SocketAddr = "127.0.0.1:9200".parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    info!(%addr, "fixture-protocols listening (h1 + h2c)");

    // hyper-util auto 逐连接协商（h1 + h2c prior-knowledge）——与 mesh 出站栈同构，
    // 见 velox-mesh/tests/h2_proxy.rs
    http::serve(listener).await?;
    Ok(())
}
