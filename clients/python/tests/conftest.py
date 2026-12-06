"""测试公共夹具：httpx.MockTransport 注入（零真实网络）+ 请求记录。"""
from __future__ import annotations

from typing import Any, Callable

import httpx
import pytest

from velox_client.client import VeloxClient
from velox_client.retry import RetryPolicy

Handler = Callable[[httpx.Request, list[dict[str, Any]]], httpx.Response]


class MockCore:
    """mock 核心：路由表 + 请求记录（path → handler(method, body, headers)）。"""

    def __init__(self) -> None:
        self.requests: list[dict[str, Any]] = []
        self.routes: dict[str, Callable[..., httpx.Response]] = {}

    def route(self, path: str, handler: Callable[..., httpx.Response]) -> None:
        self.routes[path] = handler

    def hits(self, method: str, path: str) -> int:
        return sum(1 for r in self.requests
                   if r["method"] == method and r["path"] == path)

    def transport(self) -> httpx.BaseTransport:
        def handler(request: httpx.Request) -> httpx.Response:
            body = request.read().decode("utf-8") if request.read() else ""
            query = request.url.query.decode("utf-8") if request.url.query else ""
            self.requests.append({
                "method": request.method,
                "path": request.url.path,
                "query": query,
                "body": body,
                "headers": dict(request.headers),
            })
            route = self.routes.get(request.url.path)
            if route is None:
                return httpx.Response(404, json={
                    "code": "service_not_found", "message": "no route"})
            headers = dict(request.headers)
            # 测试专用伪 header：query 字符串透传给路由处理器（httpx headers 不含 query）
            headers["x-mock-query"] = query
            return route(request.method, body, headers)

        return httpx.MockTransport(handler)


def fast_read() -> RetryPolicy:
    return RetryPolicy(max_attempts=1, base_delay_ms=1, max_delay_ms=2, jitter=False)


class RecordingLogger:
    """测试用 logger（ClientLogger 协议：对象 .event(event, detail)）。"""

    def __init__(self) -> None:
        self.events: list[tuple[str, str]] = []

    def event(self, event, detail: str) -> None:
        self.events.append((event.value, detail))

    def has(self, name: str) -> bool:
        return any(name == n for n, _ in self.events)


def make_client(core: MockCore, **options: Any) -> VeloxClient:
    options.setdefault("retry_read", fast_read())
    return VeloxClient(**options, _transport=core.transport())


@pytest.fixture
def core() -> MockCore:
    return MockCore()
