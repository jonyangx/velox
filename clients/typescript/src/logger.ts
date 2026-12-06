/**
 * 日志钩子扩展点（NFR-4）与日志红线（NFR-7）。
 * 事件清单 E1–E8 冻结（语义规格 §7.2）；默认 no-op；业务注入惯用 logger。
 */

/** SDK 关键事件（E1–E8，语义规格 §7.2 冻结）。 */
export enum ClientEvent {
  /** E1 注册成功。 */
  RegisterOk = "E1_register_ok",
  /** E2 注册失败（detail 含 code）。 */
  RegisterFailed = "E2_register_failed",
  /** E3 心跳失败进入退避（detail 含连续失败次数；404 剔除终态亦记）。 */
  HeartbeatFailedBackoff = "E3_heartbeat_failed_backoff",
  /** E4 只读降级命中快照。 */
  DegradedRead = "E4_degraded_read",
  /** E5 写操作快速失败。 */
  WriteFailFast = "E5_write_fail_fast",
  /** E6 控制面恢复续约成功。 */
  ResumedRenewal = "E6_resumed_renewal",
  /** E7 自动注销兜底触发（detail 含结果）。 */
  AutoDeregisterTriggered = "E7_auto_deregister_triggered",
  /** E8 watch 断线重建。 */
  WatchReconnect = "E8_watch_reconnect",
}

/** 日志钩子扩展点：默认 no-op；SDK 不强制日志框架。 */
export interface ClientLogger {
  /** 接收事件与脱敏后的详情。 */
  event(event: ClientEvent, detail: string): void;
}

/** no-op 默认实现。 */
export const noopLogger: ClientLogger = {event: () => {}};

/** 日志红线（NFR-7 冻结）：鉴权/会话凭据类 header 名（小写）。 */
export const SENSITIVE_HEADER_NAMES: readonly string[] = [
  "authorization",
  "proxy-authorization",
  "cookie",
  "set-cookie",
  "x-api-key",
  "x-auth-token",
];

/** 判断 header 名是否敏感（大小写不敏感）。 */
export function isSensitiveHeader(name: string): boolean {
  return SENSITIVE_HEADER_NAMES.includes(name.toLowerCase());
}

/** 脱敏 header 值为 <redacted>（header 名保留；语义规格 §7.3）。 */
export function redactHeaderValue(name: string, value: string): string {
  return isSensitiveHeader(name) ? "<redacted>" : value;
}
