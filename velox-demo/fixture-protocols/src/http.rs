//! HTTP 层：协议桩路由（协议转换，不含业务逻辑——开发规范 3）。

use std::convert::Infallible;

use bytes::Bytes;
use futures::StreamExt as _;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::Incoming;
use hyper::http::header::HeaderValue;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use serde_json::json;
use tokio::net::TcpListener;

/// 统一响应 body（hyper 1.x 无具体 Body 类型：http_body_util 组合 + 装箱）。
type BoxBody = UnsyncBoxBody<Bytes, BoxError>;
type BoxError = Box<dyn std::error::Error + Send + Sync>;

fn full_body(bytes: Bytes) -> BoxBody {
    let mapped =
        Full::new(bytes).map_err(|never: std::convert::Infallible| -> BoxError { match never {} });
    UnsyncBoxBody::new(mapped)
}

fn stream_body(
    stream: impl futures::Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static,
) -> BoxBody {
    // 流内直接产出 Frame（Error 统一 BoxError），StreamBody 装箱
    let frames = stream.map(|item| {
        item.map(http_body::Frame::data)
            .map_err(|e| -> BoxError { Box::new(e) })
    });
    UnsyncBoxBody::new(StreamBody::new(frames))
}

fn response(status: u16, mime: &str, body: BoxBody) -> hyper::Response<BoxBody> {
    hyper::Response::builder()
        .status(status)
        .header(
            "content-type",
            HeaderValue::from_str(mime).unwrap_or(HeaderValue::from_static("application/json")),
        )
        .body(body)
        .unwrap_or_else(|e| internal_error_response(e.to_string()))
}

fn internal_error_response(err: String) -> hyper::Response<BoxBody> {
    // 兜底构造（Response::new 无失败路径；请求路径禁 unwrap/expect，开发规范 4）
    hyper::Response::new(full_body(Bytes::from(err)))
}

/// 逐连接 accept 循环：hyper-util auto builder（h1 + h2c prior-knowledge 均可）。
pub async fn serve(listener: TcpListener) -> Result<(), std::io::Error> {
    loop {
        let Ok((tcp, _)) = listener.accept().await else {
            break;
        };
        tokio::spawn(async move {
            let builder = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new());
            let conn =
                builder.serve_connection_with_upgrades(TokioIo::new(tcp), service_fn(handle));
            tokio::pin!(conn);
            let _ = conn.await;
        });
    }
    Ok(())
}

/// 协议桩路由：全路径幂等、无状态（acceptance 断言对象）。
async fn handle(req: hyper::Request<Incoming>) -> Result<hyper::Response<BoxBody>, Infallible> {
    use hyper::http::header::CONTENT_TYPE;

    let method = req.method().clone();
    let query = req.uri().query().unwrap_or_default().to_string();
    let path = req.uri().path().to_string();
    let session = req
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .unwrap_or_default();
    let echo_header = req
        .headers()
        .get("x-echo")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .unwrap_or_default();
    let req_mime = req
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .unwrap_or_else(|| "application/json".to_string());
    // 请求体整体读入（桩语义：echo 所需；与 mesh 请求侧整体读入边界一致，02 §4.5.4）
    let body_bytes = BodyExt::collect(req.into_body())
        .await
        .map(|c| c.to_bytes())
        .unwrap_or_default();

    let response = match (method, path.as_str()) {
        (_, "/healthz") => json_response(200, &json!({"status": "ok"}), "application/json"),
        (_, "/echo") => json_response(
            200,
            &json!({"echo": true, "path": path, "seen": echo_header}),
            "application/json",
        ),
        (_, "/json") => json_response(200, &json!({"ok": true}), "application/json"),
        (_, "/.well-known/agent-card.json") => json_response(
            200,
            &json!({
                "protocolVersion": "1.0",
                "name": "fixture-a2a-agent",
                "url": "http://127.0.0.1:9200/a2a/rpc",
            }),
            "application/json",
        ),
        // A2A 1.0.1 HTTP 绑定优先 `application/a2a+json`：原样回显请求 MIME（透传口径）
        (hyper::Method::POST, "/a2a/rpc") => {
            let resp = json_response(
                200,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "result": {"mime": req_mime, "echo": String::from_utf8_lossy(&body_bytes)},
                }),
                req_mime.as_str(),
            );
            resp
        }
        // MCP Streamable 桩：POST → SSE 单事件（透传 session 头语义回显）
        (hyper::Method::POST, "/mcp/stream") => {
            let payload = format!(
                "event: message\ndata: {{\"session\":\"{session}\",\"echo\":\"{}\"}}\n\n",
                String::from_utf8_lossy(&body_bytes)
            );
            sse_response(payload)
        }
        // SSE 分段流：/sse?events=N&interval_ms=M
        (_, "/sse") => {
            let query = query.as_str();
            let events = parse_query_param(query, "events").unwrap_or(5).min(50) as usize;
            let interval_ms = parse_query_param(query, "interval_ms")
                .unwrap_or(100)
                .min(1000);
            let chunks = (0..events)
                .map(|i| format!("event: tick\ndata: {{\"i\":{i}}}\n\n"))
                .collect::<Vec<_>>();
            sse_stream_response(events, interval_ms, chunks)
        }
        _ => json_response(
            404,
            &json!({"code": "not_found", "path": path}),
            "application/json",
        ),
    };
    Ok(response)
}

/// SSE 单块响应（MCP Streamable 桩）。
fn sse_response(payload: String) -> hyper::Response<BoxBody> {
    let body = stream_body(futures::stream::once(async move {
        Ok::<Bytes, std::io::Error>(Bytes::from(payload))
    }));
    response(200, "text/event-stream", body)
}

/// SSE 分段流响应（逐帧 sleep，供非缓冲断言计时）。
fn sse_stream_response(
    events: usize,
    interval_ms: u64,
    chunks: Vec<String>,
) -> hyper::Response<BoxBody> {
    let stream = futures::stream::unfold(
        (0usize, events, interval_ms, chunks),
        |(i, events, interval_ms, mut chunks)| async move {
            if i >= events {
                return None;
            }
            tokio::time::sleep(std::time::Duration::from_millis(interval_ms)).await;
            let chunk = chunks.remove(0);
            Some((
                Ok::<Bytes, std::io::Error>(Bytes::from(chunk)),
                (i + 1, events, interval_ms, chunks),
            ))
        },
    );
    response(200, "text/event-stream", stream_body(stream))
}

fn json_response(status: u16, value: &serde_json::Value, mime: &str) -> hyper::Response<BoxBody> {
    response(status, mime, full_body(Bytes::from(value.to_string())))
}

fn parse_query_param(query: &str, key: &str) -> Option<u64> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key).then(|| v.parse().ok())?
    })
}
