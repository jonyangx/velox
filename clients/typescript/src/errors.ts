/** 传输层故障类别（语义规格 §2.1）。 */
export enum TransportKind {
  ConnectionRefused = "connection refused",
  Timeout = "timeout",
  DnsFailure = "dns failure",
  Other = "transport error",
}

/** 错误类别（六类，语义规格 §2.1）。 */
export enum ErrorKind {
  /** 服务端契约错误：code 透传服务端稳定标识。 */
  Api = "api",
  /** 非 JSON 响应或缺失 code 字段（保留 HTTP 状态码）。 */
  UnknownResponse = "unknown_response",
  /** 传输层故障（连接拒绝 / 超时 / DNS）。 */
  Transport = "transport",
  /** 构造期/调用期参数校验失败。 */
  InvalidParameter = "invalid_parameter",
  /** 启用缓存但快照为空时的降级读。 */
  NoSnapshot = "no_snapshot",
  /** 客户端已 close 后再调用。 */
  Closed = "closed",
}

/** SDK 统一错误（语义规格 §2.1；字段按 kind 有效）。 */
export class VeloxError extends Error {
  readonly kind: ErrorKind;
  /** 稳定错误码（仅 Kind.Api 非空）。 */
  readonly code: string;
  /** 服务端原始消息（不本地化；仅 Kind.Api）。 */
  readonly messageText: string;
  /** HTTP 状态码（Api / UnknownResponse；0 = 无）。 */
  readonly status: number;
  /** 诊断摘要（UnknownResponse，不含凭据）。 */
  readonly detail: string;
  /** 故障类别（Transport）。 */
  readonly transport?: TransportKind;
  /** 目标端点（Transport / NoSnapshot）。 */
  readonly endpoint: string;
  /** 参数名（InvalidParameter）。 */
  readonly paramName: string;
  /** 失败原因（InvalidParameter）。 */
  readonly reason: string;

  private constructor(fields: {
    kind: ErrorKind;
    code?: string;
    messageText?: string;
    status?: number;
    detail?: string;
    transport?: TransportKind;
    endpoint?: string;
    paramName?: string;
    reason?: string;
  }) {
    super(VeloxError.display(fields));
    this.name = "VeloxError";
    this.kind = fields.kind;
    this.code = fields.code ?? "";
    this.messageText = fields.messageText ?? "";
    this.status = fields.status ?? 0;
    this.detail = fields.detail ?? "";
    this.transport = fields.transport;
    this.endpoint = fields.endpoint ?? "";
    this.paramName = fields.paramName ?? "";
    this.reason = fields.reason ?? "";
  }

  private static display(f: {
    kind: ErrorKind;
    code?: string;
    messageText?: string;
    status?: number;
    detail?: string;
    transport?: TransportKind;
    endpoint?: string;
    paramName?: string;
    reason?: string;
  }): string {
    switch (f.kind) {
      case ErrorKind.Api:
        return `api error: code=${f.code}, status=${f.status}, message=${f.messageText}`;
      case ErrorKind.UnknownResponse:
        return `unknown response: status=${f.status}, detail=${f.detail}`;
      case ErrorKind.Transport:
        return `transport: ${f.transport} -> ${f.endpoint}`;
      case ErrorKind.InvalidParameter:
        return `invalid parameter: ${f.paramName}: ${f.reason}`;
      case ErrorKind.NoSnapshot:
        return `no snapshot: ${f.endpoint}`;
      default:
        return "client closed";
    }
  }

  static api(code: string, message: string, status: number): VeloxError {
    return new VeloxError({kind: ErrorKind.Api, code, messageText: message, status});
  }

  static unknownResponse(status: number, detail: string): VeloxError {
    return new VeloxError({kind: ErrorKind.UnknownResponse, status, detail});
  }

  static transport(kind: TransportKind, endpoint: string): VeloxError {
    return new VeloxError({kind: ErrorKind.Transport, transport: kind, endpoint});
  }

  static invalidParameter(paramName: string, reason: string): VeloxError {
    return new VeloxError({kind: ErrorKind.InvalidParameter, paramName, reason});
  }

  static noSnapshot(endpoint: string): VeloxError {
    return new VeloxError({kind: ErrorKind.NoSnapshot, endpoint});
  }

  /** 客户端已 close 后再调用的统一错误值。 */
  static closed(): VeloxError {
    return new VeloxError({kind: ErrorKind.Closed});
  }

  /** 冻结的可重试分类（语义规格 §2.2）：Transport + 5xx + 429 可重试，其余不可。 */
  isRetryable(): boolean {
    if (this.kind === ErrorKind.Transport) {
      return true;
    }
    if (this.kind === ErrorKind.Api) {
      return this.status >= 500 || this.code === "too_many_requests";
    }
    return false;
  }

  /** 恒为 false：降级成功不是错误，降级经 Snapshot.degraded 表达。 */
  isDegraded(): boolean {
    return false;
  }

  /** 错误单行摘要（不含凭据；日志红线）。 */
  describe(): string {
    switch (this.kind) {
      case ErrorKind.Api:
        return `api code=${this.code} status=${this.status} message=${this.messageText}`;
      case ErrorKind.UnknownResponse:
        return `unknown_response status=${this.status} detail=${this.detail}`;
      case ErrorKind.Transport:
        return `transport kind=${this.transport} endpoint=${this.endpoint}`;
      case ErrorKind.InvalidParameter:
        return `invalid_parameter ${this.paramName}: ${this.reason}`;
      case ErrorKind.NoSnapshot:
        return `no_snapshot endpoint=${this.endpoint}`;
      default:
        return "closed";
    }
  }
}

/** 状态码与 body 归一为错误（语义规格 §2.4 冻结）。 */
export function normalizeError(status: number, body: string): VeloxError {
  const text = (body ?? "").trim();
  if (text.length > 0) {
    try {
      const parsed = JSON.parse(text);
      if (
        parsed !== null &&
        typeof parsed === "object" &&
        typeof (parsed as Record<string, unknown>).code === "string"
      ) {
        const obj = parsed as Record<string, unknown>;
        const message = typeof obj.message === "string" ? obj.message : "";
        return VeloxError.api(obj.code as string, message, status);
      }
    } catch {
      // 非 JSON → UnknownResponse
    }
  }
  return VeloxError.unknownResponse(status, truncateDetail(text));
}

function truncateDetail(s: string): string {
  return Array.from(s).slice(0, 256).join("");
}

/** Go 传输层错误 → TransportKind 分类（语义规格 §2.1）。 */
export function classifyFetchError(err: unknown): TransportKind {
  if (err instanceof Error) {
    const name = err.name;
    const message = err.message.toLowerCase();
    // fetch 超时（AbortSignal/undici TimeoutError）与 DNS/连接拒绝判定
    if (name === "TimeoutError" || name === "AbortError" || message.includes("timeout")) {
      return TransportKind.Timeout;
    }
    if (message.includes("getaddrinfo") || message.includes("dns") ||
        message.includes("enotfound") || message.includes("eai_again")) {
      return TransportKind.DnsFailure;
    }
    if (message.includes("econnrefused") || message.includes("connection refused")) {
      return TransportKind.ConnectionRefused;
    }
  }
  return TransportKind.Other;
}
