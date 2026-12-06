package org.velox.client;

import java.util.List;
import java.util.Locale;

/**
 * 日志钩子扩展点（NFR-4）与日志红线（NFR-7）。
 *
 * <p>事件清单 E1–E8 冻结（语义规格 §7.2）；默认 no-op 实现，业务可注入惯用日志门面；
 * SDK 不初始化全局日志、不自行实现文件日志（章程硬性规范 7）。
 */
public interface ClientLogger {

  /** 接收事件与脱敏后的详情。 */
  void event(ClientEvent event, String detail);

  /** 默认 no-op 实现。 */
  ClientLogger NOOP = (event, detail) -> {};

  /** SDK 关键事件（E1–E8，语义规格 §7.2 冻结）。 */
  enum ClientEvent {
    /** E1 注册成功。 */
    REGISTER_OK("E1_register_ok"),
    /** E2 注册失败（detail 含 code）。 */
    REGISTER_FAILED("E2_register_failed"),
    /** E3 心跳失败进入退避（detail 含连续失败次数；404 剔除终态亦记）。 */
    HEARTBEAT_FAILED_BACKOFF("E3_heartbeat_failed_backoff"),
    /** E4 只读降级命中快照。 */
    DEGRADED_READ("E4_degraded_read"),
    /** E5 写操作快速失败。 */
    WRITE_FAIL_FAST("E5_write_fail_fast"),
    /** E6 控制面恢复续约成功。 */
    RESUMED_RENEWAL("E6_resumed_renewal"),
    /** E7 自动注销兜底触发（detail 含结果）。 */
    AUTO_DEREGISTER_TRIGGERED("E7_auto_deregister_triggered"),
    /** E8 watch 断线重建。 */
    WATCH_RECONNECT("E8_watch_reconnect");

    private final String stableName;

    ClientEvent(String stableName) {
      this.stableName = stableName;
    }

    /** 事件稳定名称（E1–E8 对照）。 */
    public String stableName() {
      return stableName;
    }
  }

  /** 日志红线（NFR-7 冻结）：鉴权/会话凭据类 header 名（小写）。 */
  List<String> SENSITIVE_HEADER_NAMES =
      List.of(
          "authorization",
          "proxy-authorization",
          "cookie",
          "set-cookie",
          "x-api-key",
          "x-auth-token");

  /** 判断 header 名是否敏感（大小写不敏感）。 */
  static boolean isSensitiveHeader(String name) {
    String lower = name.toLowerCase(Locale.ROOT);
    return SENSITIVE_HEADER_NAMES.contains(lower);
  }

  /** 脱敏 header 值为 &lt;redacted&gt;（header 名保留；语义规格 §7.3）。 */
  static String redactHeaderValue(String name, String value) {
    return isSensitiveHeader(name) ? "<redacted>" : value;
  }
}
