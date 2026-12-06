# velox-client（Rust 参考实现）

velox 多语言客户端 SDK 的 **Rust 参考实现**。封装 velox 三件套（registry / config / mesh）既有 `/api/v1/` HTTP+JSON 业务接入面，**服务端零改造**；SDK 是**进程内库**（无进程、无端口、无新部署单元）。

- 跨语言语义规格（冻结 v1.0）：[`velox-mono/docs/specs/003-velox-client/semantic-spec.md`](../../velox-mono/docs/specs/003-velox-client/semantic-spec.md)
- 架构与决策：[`02-architecture.md`](../../velox-mono/docs/specs/003-velox-client/02-architecture.md)、[ADR 0007](../../velox-mono/docs/adr/0007-multi-language-client-sdk.md)

## 能力矩阵

| 能力 | 说明 |
|---|---|
| 注册生命周期（FR-2） | `register` → 内置心跳任务（默认 TTL/3、失败快速重试、404 停任务）→ `deregister`（幂等）；`InstanceHandle` Drop 尽力而为自动注销兜底 |
| 服务发现（FR-3） | `list_services` / `list_instances(healthy_only)`；可选 `list_instances_cached` 快照缓存（staleness 30s + 降级标识 + 显式刷新） |
| 发现订阅（FR-4） | `watch()` 长轮询会话：首轮快照 / 挂起空转不回调 / index 变化回调 / 响应 index 纠正 / timeout 钳制 300 / 断线退避重建 |
| 配置读取（FR-5） | `get_config` / `get_config_key`（429 退避消化）；`config_poll` 轮询 helper（首次立即回调、值变化才回调） |
| mesh 调用（FR-6） | `mesh_invoke(MeshRequest)` 服务名便捷调用；非 2xx 结构化错误（稳定 code 透传，非 velox 契约归一 UnknownResponse） |
| 错误契约（FR-7） | 六类 `VeloxError` + `code()` / `is_retryable()` / `is_degraded()` |
| header 注入点（FR-8） | `HeaderInjector` 扩展点，覆盖 Registry/Config/Mesh 全部出站；默认不注入 |
| 降级语义（FR-9） | 只读快照降级（带 `Snapshot.degraded`）、写快速失败、心跳后台退避续约、无快照明确 `NoSnapshot` |
| 可观测性 / 安全 | `ClientLogger` + E1–E8 事件；日志红线——凭据类 header 值一律脱敏 |

## 安装（v0.x 源码交付，无发布链）

仓库内引用（workspace 成员）：

```toml
[dependencies]
velox-client = { path = "../velox-client" }
```

## 最小示例

```rust
use velox_client::{ClientSettings, MeshRequest, RegisterRequest, VeloxClient};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let settings = ClientSettings::builder()
        .registry_endpoint("http://127.0.0.1:8300") // 构造参数 > VELOX_CLIENT__REGISTRY_ENDPOINT > 默认
        .mesh_endpoint("http://127.0.0.1:8100")
        .heartbeat_interval_secs(10) // 默认 = heartbeat_ttl_secs/3
        .build()?;
    let client = VeloxClient::new(settings)?;

    let handle = client
        .register(RegisterRequest::new("my-service", "127.0.0.1", 9000).with_metadata("role", "api"))
        .await?;
    // 心跳由 SDK 内置任务维持；业务无需自管循环。

    let instances = client.list_instances("demo-provider", true).await?;
    let _ = instances;

    match client.mesh_invoke(MeshRequest::get("demo-provider", "greeting")).await {
        Ok(resp) => println!("{}", resp.text()),
        Err(err) => eprintln!("code={:?} err={err}", err.code()),
    }

    client.deregister(&handle).await?; // 显式主 API；省略也有 Drop + TTL 兜底
    client.close().await;              // 停所有后台任务（幂等）
    Ok(())
}
```

完整可运行版本：[`examples/basic.rs`](examples/basic.rs)（`cargo run -p velox-client --example basic`，需三件套就绪）。

## 门控与测试

| 层 | 命令 | 说明 |
|---|---|---|
| UT/IT（无需核心） | `cargo test -p velox-client` | 含本地 mock 契约边缘（错误归一/429/降级/注入/close） |
| 门槛四命令 | `cargo build --workspace` / `cargo test --workspace` / `cargo fmt --all --check` / `cargo clippy --workspace --all-targets -- -D warnings` | 仓库根执行 |
| CONS（需核心） | `cargo test -p velox-client -- --ignored` | S1–S11 一致断言（`tests/cons_scenarios.rs`，`#[ignore]` 门控） |

## 依赖

零新增外部依赖：复用 workspace 既有 `reqwest 0.12`（rustls/http2/json）、`tokio`、`serde`/`serde_json`、`thiserror`、`tracing`；dev 侧 `axum`（mock server）与 `anyhow`（示例）。
