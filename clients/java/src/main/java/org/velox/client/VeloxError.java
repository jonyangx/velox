package org.velox.client;

/**
 * SDK 统一错误（六类，语义规格 §2.1 冻结）。
 *
 * <p>字段按 kind 有效：API 填 code/message/status；UNKNOWN_RESPONSE 填 status/detail；
 * TRANSPORT 填 transport/endpoint；INVALID_PARAMETER 填 paramName/reason；
 * NO_SNAPSHOT 填 endpoint；CLOSED 无附加字段。
 */
public final class VeloxError extends RuntimeException {

  /** 错误类别。 */
  public enum Kind {
    /** 服务端契约错误：code 透传服务端稳定标识。 */
    API,
    /** 非 JSON 响应或缺失 code 字段（保留 HTTP 状态码，不崩溃）。 */
    UNKNOWN_RESPONSE,
    /** 传输层故障（连接拒绝 / 超时 / DNS）。 */
    TRANSPORT,
    /** 构造期/调用期参数校验失败。 */
    INVALID_PARAMETER,
    /** 启用缓存但快照为空时的降级读。 */
    NO_SNAPSHOT,
    /** 客户端已 close 后再调用。 */
    CLOSED
  }

  private final Kind kind;
  private final String code;
  private final String messageText;
  private final int status;
  private final String detail;
  private final TransportKind transport;
  private final String endpoint;
  private final String paramName;
  private final String reason;

  private VeloxError(
      Kind kind,
      String code,
      String messageText,
      int status,
      String detail,
      TransportKind transport,
      String endpoint,
      String paramName,
      String reason) {
    super(display(kind, code, messageText, status, detail, transport, endpoint, paramName, reason));
    this.kind = kind;
    this.code = code;
    this.messageText = messageText;
    this.status = status;
    this.detail = detail;
    this.transport = transport;
    this.endpoint = endpoint;
    this.paramName = paramName;
    this.reason = reason;
  }

  private static String display(
      Kind kind,
      String code,
      String messageText,
      int status,
      String detail,
      TransportKind transport,
      String endpoint,
      String paramName,
      String reason) {
    return switch (kind) {
      case API -> String.format("api error: code=%s, status=%d, message=%s", code, status, messageText);
      case UNKNOWN_RESPONSE ->
          String.format("unknown response: status=%d, detail=%s", status, detail);
      case TRANSPORT -> String.format("transport: %s -> %s", transport, endpoint);
      case INVALID_PARAMETER -> String.format("invalid parameter: %s: %s", paramName, reason);
      case NO_SNAPSHOT -> String.format("no snapshot: %s", endpoint);
      case CLOSED -> "client closed";
    };
  }

  public static VeloxError api(String code, String message, int status) {
    return new VeloxError(Kind.API, code, message, status, null, null, null, null, null);
  }

  public static VeloxError unknownResponse(int status, String detail) {
    return new VeloxError(Kind.UNKNOWN_RESPONSE, null, null, status, detail, null, null, null, null);
  }

  public static VeloxError transport(TransportKind kind, String endpoint) {
    return new VeloxError(Kind.TRANSPORT, null, null, 0, null, kind, endpoint, null, null);
  }

  public static VeloxError invalidParameter(String paramName, String reason) {
    return new VeloxError(
        Kind.INVALID_PARAMETER, null, null, 0, null, null, null, paramName, reason);
  }

  public static VeloxError noSnapshot(String endpoint) {
    return new VeloxError(Kind.NO_SNAPSHOT, null, null, 0, null, null, endpoint, null, null);
  }

  /** 客户端已 close 后再调用的统一错误值。 */
  public static VeloxError closed() {
    return new VeloxError(Kind.CLOSED, null, null, 0, null, null, null, null, null);
  }

  public Kind kind() {
    return kind;
  }

  /** 稳定错误码（仅 API 非空，如 instance_not_found）。 */
  public String code() {
    return code;
  }

  /** 服务端原始消息（不本地化；仅 API）。 */
  public String messageText() {
    return messageText;
  }

  /** HTTP 状态码（API / UNKNOWN_RESPONSE；0 = 无）。 */
  public int status() {
    return status;
  }

  /** 诊断摘要（UNKNOWN_RESPONSE，不含凭据）。 */
  public String detail() {
    return detail;
  }

  public TransportKind transport() {
    return transport;
  }

  public String endpoint() {
    return endpoint;
  }

  public String paramName() {
    return paramName;
  }

  public String reason() {
    return reason;
  }

  /** 冻结的可重试分类（语义规格 §2.2）：Transport + 5xx + 429 可重试，其余不可。 */
  public boolean isRetryable() {
    return switch (kind) {
      case TRANSPORT -> true;
      case API -> status >= 500 || "too_many_requests".equals(code);
      default -> false;
    };
  }

  /** 恒为 false：降级成功不是错误，降级经 Snapshot.degraded 表达（语义规格 §2.1）。 */
  public boolean isDegraded() {
    return false;
  }

  /** 错误单行摘要（不含凭据；日志红线）。 */
  public String describe() {
    return switch (kind) {
      case API -> String.format("api code=%s status=%d message=%s", code, status, messageText);
      case UNKNOWN_RESPONSE -> String.format("unknown_response status=%d detail=%s", status, detail);
      case TRANSPORT -> String.format("transport kind=%s endpoint=%s", transport, endpoint);
      case INVALID_PARAMETER -> String.format("invalid_parameter %s: %s", paramName, reason);
      case NO_SNAPSHOT -> String.format("no_snapshot endpoint=%s", endpoint);
      case CLOSED -> "closed";
    };
  }

  private static final long serialVersionUID = 0L;
}
