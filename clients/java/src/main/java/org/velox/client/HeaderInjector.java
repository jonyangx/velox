package org.velox.client;

import java.util.LinkedHashMap;
import java.util.Map;

/**
 * 可编程 header 注入点（FR-8/AC-8）：所有出站请求统一经过注入点；默认不注入任何头。
 *
 * <p>语义规格 §7.1；注入上下文含 target（Registry/Config/Mesh）与操作标识。
 */
public interface HeaderInjector {

  /**
   * 在出站请求 header 上注入内容（headers 已含 SDK 默认头与调用方显式头）。
   *
   * @param ctx 注入上下文（target + operation）
   * @param headers 有序 header 容器，注入器可读可写
   */
  void inject(InjectContext ctx, Map<String, String> headers);

  /** 出站请求目标分类（覆盖三类调用面）。 */
  enum InjectTarget {
    /** velox-registry（注册/心跳/注销/发现/watch）。 */
    REGISTRY("registry"),
    /** velox-config（配置读取）。 */
    CONFIG("config"),
    /** velox-mesh 数据面（/proxy）。 */
    MESH("mesh");

    private final String name;

    InjectTarget(String name) {
      this.name = name;
    }

    /** 目标名称（日志/诊断用）。 */
    @Override
    public String toString() {
      return name;
    }
  }

  /** 注入上下文：target + 操作标识（如 register / heartbeat / get_config）。 */
  record InjectContext(InjectTarget target, String operation) {}

  /** 有序 header 容器便捷构造（保持插入序；单值语义与 Go/Rust 参考实现一致）。 */
  static Map<String, String> newHeaders() {
    return new LinkedHashMap<>();
  }
}
