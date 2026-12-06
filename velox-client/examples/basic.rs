//! 最小可运行示例（FR-12）：注册 → 心跳 → mesh 调用 → graceful 注销。
//!
//! 运行前需三件套就绪（`bash scripts/run.sh start core`）；默认地址见语义规格 §1。
//!
//! ```bash
//! cargo run -p velox-client --example basic
//! ```

use velox_client::{MeshRequest, RegisterRequest, VeloxClient};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // 地址优先级：构造参数 > 环境变量 VELOX_CLIENT__* > 默认（语义规格 §1.2）。
    let settings = velox_client::ClientSettings::builder()
        .registry_endpoint("http://127.0.0.1:8300")
        .mesh_endpoint("http://127.0.0.1:8100")
        .build()?;
    let client = VeloxClient::new(settings)?;

    // 注册本实例：SDK 内置心跳任务（间隔默认 ttl/3 = 10s）。
    let handle = client
        .register(
            RegisterRequest::new("demo-client-example", "127.0.0.1", 19100)
                .with_metadata("role", "example"),
        )
        .await?;
    println!(
        "registered: id={} service={}",
        handle.id(),
        handle.service()
    );

    // 服务发现：healthy 过滤（AC-3）。
    let instances = client.list_instances("demo-provider", true).await?;
    println!("healthy demo-provider instances: {}", instances.len());

    // mesh 数据面调用（AC-6）：服务名 → URL，非 2xx 得结构化错误。
    match client
        .mesh_invoke(MeshRequest::get("demo-provider", "greeting/example"))
        .await
    {
        Ok(resp) => println!("mesh status={} body={}", resp.status, resp.text()),
        Err(err) => println!("mesh call failed: {err}"),
    }

    // 优雅注销：显式主 API（幂等；即使省略也由 Drop + TTL 兜底）。
    let outcome = client.deregister(&handle).await?;
    println!("deregister: {outcome:?}");
    client.close().await;
    Ok(())
}
