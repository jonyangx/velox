//! 非探测请求回归组（AC-4/E-5/NFR-2）：不带带头 / 值 0 / 任意非触发值 → 普通转发
//! 语义零变化；info 级下普通转发路径无染色事件（scoped subscriber 断言）。

mod common;

use std::sync::atomic::Ordering;

use velox_mesh::api::inbound_router;
use velox_mesh::proxy::PROBE_LOG_KEYWORD;

use common::{fake_upstream, get, send_body, state_with_instances, with_header};

/// AC-4/E-5：不带头 / 值 0 / 任意非触发值三态——均按普通转发语义执行（行为零变化）。
#[tokio::test]
async fn non_probe_requests_forward_as_before() {
    common::init_test_tracing();
    let (address, port, counter) = fake_upstream("upstream-A").await;
    let state = state_with_instances("svc", &[(address.as_str(), port)]);
    let app = inbound_router(state);

    let cases = [None, Some("0"), Some("on")];
    for value in cases {
        let before = counter.load(Ordering::SeqCst);
        let req = match value {
            Some(v) => with_header(get("/proxy/svc/api/v1/ping"), "x-velox-trace-probe", v),
            None => get("/proxy/svc/api/v1/ping"),
        };
        let (status, body) = send_body(&app, req).await;
        assert_eq!(status, 200);
        // 响应为业务响应（假上游 tag 的 JSON），非探测报告
        assert!(
            body.contains("upstream-A") && !body.contains("probe_id"),
            "普通请求应返回业务响应而非报告：{body}"
        );
        assert_eq!(
            counter.load(Ordering::SeqCst),
            before + 1,
            "普通请求应真实转发到上游（值 {value:?}）"
        );
    }
}

/// AC-4（info 级增强）：普通转发路径不发射任何染色事件。
#[tokio::test]
async fn non_probe_requests_emit_no_dyed_logs() {
    common::init_test_tracing();
    let (address, port, _counter) = fake_upstream("U").await;
    let state = state_with_instances("svc", &[(address.as_str(), port)]);
    let app = inbound_router(state);

    let ((), lines) = common::capture_logs_async(async {
        // 三态各发一次普通转发
        let _ = send_body(&app, get("/proxy/svc/ping")).await;
        let _ = send_body(
            &app,
            with_header(get("/proxy/svc/ping"), "x-velox-trace-probe", "0"),
        )
        .await;
        let _ = send_body(
            &app,
            with_header(get("/proxy/svc/ping"), "x-velox-trace-probe", "on"),
        )
        .await;
    })
    .await;

    let dyed: Vec<&String> = lines
        .iter()
        .filter(|line| line.contains(PROBE_LOG_KEYWORD))
        .collect();
    assert!(dyed.is_empty(), "普通转发不得发射染色事件：{dyed:#?}");
}
