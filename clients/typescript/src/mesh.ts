/**
 * mesh 调用封装（FR-6/AC-6；语义规格 §6 冻结口径）：服务名 → URL 便捷调用 + 非 2xx 结构化错误。
 * 默认 max_attempts=1（代理业务调用不自动重试，避免副作用重复）；
 * SDK 不实现负载均衡/熔断/编排（mesh 已承担）。
 */
import {normalizeError, VeloxError} from "./errors.js";
import {InjectTarget} from "./headers.js";
import type {VeloxClient} from "./client.js";

/** mesh 调用请求（path 不含 /proxy 前缀，如 "greeting"）。 */
export interface MeshRequest {
  /** 目标服务名。 */
  service: string;
  /** HTTP 方法（默认 GET）。 */
  method?: string;
  /** 相对路径（可空 = 仅 /proxy/{service}）。 */
  path?: string;
  /** 显式请求头。 */
  headers?: Record<string, string>;
  /** 请求体（JSON 序列化对象或原样字符串）。 */
  body?: unknown;
}

/** mesh 调用响应（透传上游）。 */
export interface MeshResponse {
  /** 上游 HTTP 状态码。 */
  readonly status: number;
  /** 上游响应头。 */
  readonly headers: Record<string, string>;
  /** 上游响应体文本。 */
  readonly text: string;
  /** 按 JSON 解析上游响应体（失败归 UnknownResponse 不崩溃）。 */
  json<T>(): T;
}

/** URL 拼装（纯函数可测）：{mesh}/proxy/{service} +（path 非空时）/{path}。 */
export function meshUrl(endpoint: string, service: string, path: string): string {
  let url = `${endpoint.replace(/\/+$/, "")}/proxy/${service}`;
  if (path !== "") {
    if (!path.startsWith("/")) {
      url += "/";
    }
    url += path;
  }
  return url;
}

/** 执行 mesh 调用（默认 1 次尝试；非 2xx 按语义规格 §2.4 解析）。 */
export async function invoke(c: VeloxClient, req: MeshRequest): Promise<MeshResponse> {
  if (!req.service || req.service.trim() === "") {
    throw VeloxError.invalidParameter("service", "must not be empty");
  }
  const method = req.method ?? "GET";
  const url = meshUrl(c.settings.meshEndpoint, req.service, req.path ?? "");
  let body: string | undefined;
  const headers: Record<string, string> = {...(req.headers ?? {})};
  if (req.body !== undefined) {
    body = typeof req.body === "string" ? req.body : JSON.stringify(req.body);
    if (headers["Content-Type"] === undefined && headers["content-type"] === undefined) {
      headers["Content-Type"] = "application/json";
    }
  }
  const resp = await c.executeWithRetry(method, url, InjectTarget.Mesh, "mesh_invoke",
      headers, body, c.settings.retryMesh, 0, c.masterSignal());
  if (!(resp.status >= 200 && resp.status < 300)) {
    throw normalizeError(resp.status, resp.body);
  }
  const status = resp.status;
  const text = resp.body;
  const respHeaders = resp.headers;
  return {
    status,
    headers: respHeaders,
    text,
    json<T>(): T {
      try {
        return JSON.parse(text) as T;
      } catch {
        throw VeloxError.unknownResponse(status,
            `invalid JSON response: ${text.slice(0, 120)}`);
      }
    },
  };
}
