"""mesh 调用封装（FR-6/AC-6；语义规格 §6 冻结口径）：服务名 → URL 便捷调用 + 非 2xx 结构化错误。

默认 max_attempts=1（代理业务调用不自动重试，避免副作用重复）；
SDK 不实现负载均衡/熔断/编排（mesh 已承担）。
"""
from __future__ import annotations

import json
from dataclasses import dataclass, field
from typing import TYPE_CHECKING, Any

from .errors import VeloxError, normalize_error
from .headers import InjectTarget

if TYPE_CHECKING:  # pragma: no cover
    from .client import VeloxClient


@dataclass
class MeshRequest:
    """mesh 调用请求（path 不含 /proxy 前缀，如 "greeting"）。"""

    service: str
    method: str = "GET"
    path: str = ""
    headers: dict[str, str] = field(default_factory=dict)
    body: Any = None

    @staticmethod
    def get(service: str, path: str = "") -> "MeshRequest":
        """便捷构造（GET，无 body）。"""
        return MeshRequest(service=service, method="GET", path=path)

    @staticmethod
    def post_json(service: str, path: str, body: Any) -> "MeshRequest":
        """便捷构造（POST + JSON body，自动带 content-type: application/json）。"""
        return MeshRequest(service=service, method="POST", path=path,
                           headers={"Content-Type": "application/json"}, body=body)


@dataclass(frozen=True)
class MeshResponse:
    """mesh 调用响应（透传上游）。"""

    status: int
    headers: dict[str, str]
    text: str

    def json(self) -> Any:
        """按 JSON 解析上游响应体（失败归 UNKNOWN_RESPONSE 不崩溃）。"""
        try:
            return json.loads(self.text)
        except ValueError as err:
            raise VeloxError.unknown_response(
                self.status, f"invalid JSON response: {self.text[:120]}") from err


def mesh_url(endpoint: str, service: str, path: str) -> str:
    """URL 拼装（纯函数可测）：{mesh}/proxy/{service} +（path 非空时）/{path}。"""
    url = f"{endpoint.rstrip('/')}/proxy/{service}"
    if path:
        if not path.startswith("/"):
            url += "/"
        url += path
    return url


def invoke(c: "VeloxClient", req: MeshRequest) -> MeshResponse:
    """执行 mesh 调用（默认 1 次尝试；非 2xx 按语义规格 §2.4 解析）。"""
    if not req.service or not req.service.strip():
        raise VeloxError.invalid_parameter("service", "must not be empty")
    method = req.method or "GET"
    url = mesh_url(c.settings.mesh_endpoint, req.service, req.path)
    headers = dict(req.headers)
    body: bytes | None = None
    if req.body is not None:
        body = (req.body if isinstance(req.body, str) else json.dumps(req.body)).encode("utf-8")
        if "Content-Type" not in headers and "content-type" not in headers:
            headers["Content-Type"] = "application/json"
    status, resp_headers, text = c.execute_with_retry(
        method, url, InjectTarget.MESH, "mesh_invoke", headers, body,
        c.settings.retry_mesh, 0)
    if not (200 <= status < 300):
        raise normalize_error(status, text)
    return MeshResponse(status=status, headers=resp_headers, text=text)
