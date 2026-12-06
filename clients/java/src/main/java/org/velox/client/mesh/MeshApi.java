package org.velox.client.mesh;

import com.fasterxml.jackson.databind.JsonNode;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.Map;
import org.velox.client.HeaderInjector;
import org.velox.client.VeloxClient;
import org.velox.client.VeloxError;

/**
 * mesh 调用封装（FR-6/AC-6；语义规格 §6 冻结口径）：服务名 → URL 便捷调用 + 非 2xx 结构化错误。
 * 默认 max_attempts=1（代理业务调用不自动重试，避免副作用重复）；
 * SDK 不实现负载均衡/熔断/编排（mesh 已承担）。
 */
public final class MeshApi {

  private MeshApi() {}

  /** mesh 调用请求（path 不含 /proxy 前缀，如 "greeting"）。 */
  public static final class MeshRequest {
    /** 目标服务名。 */
    public final String service;
    /** HTTP 方法。 */
    public final String method;
    /** 相对路径（可空 = 仅 /proxy/{service}）。 */
    public final String path;
    /** 显式请求头（保序）。 */
    public final Map<String, String> headers;
    /** 请求体（可空）。 */
    public final byte[] body;

    private MeshRequest(
        String service, String method, String path, Map<String, String> headers, byte[] body) {
      this.service = service;
      this.method = method;
      this.path = path;
      this.headers = headers;
      this.body = body;
    }

    /** 便捷构造（GET，无 body）。 */
    public static MeshRequest get(String service, String path) {
      return new MeshRequest(
          service, "GET", path, HeaderInjector.newHeaders(), null);
    }

    /** 便捷构造（POST + JSON body，自动带 content-type: application/json）。 */
    public static MeshRequest postJson(String service, String path, Object body) {
      Map<String, String> headers = HeaderInjector.newHeaders();
      headers.put("Content-Type", "application/json");
      try {
        return new MeshRequest(
            service, "POST", path, headers, VeloxClient.JSON.writeValueAsBytes(body));
      } catch (IOException e) {
        throw VeloxError.invalidParameter("request_body", e.getMessage());
      }
    }
  }

  /** mesh 调用响应（透传上游）。 */
  public static final class MeshResponse {
    /** 上游 HTTP 状态码。 */
    public final int status;
    /** 上游响应头。 */
    public final Map<String, java.util.List<String>> headers;
    /** 上游响应体。 */
    public final byte[] body;

    MeshResponse(int status, Map<String, java.util.List<String>> headers, byte[] body) {
      this.status = status;
      this.headers = headers;
      this.body = body;
    }

    /** 按 JSON 解析上游响应体（2xx 语义；失败归 UNKNOWN_RESPONSE 不崩溃）。 */
    public JsonNode json() {
      try {
        return VeloxClient.JSON.readTree(body);
      } catch (IOException e) {
        throw VeloxError.unknownResponse(status, "invalid JSON response: " + e.getMessage());
      }
    }

    /** 响应体文本。 */
    public String text() {
      return new String(body, StandardCharsets.UTF_8);
    }
  }

  /** 执行 mesh 调用（默认 1 次尝试；非 2xx 按语义规格 §2.4 解析）。 */
  public static MeshResponse invoke(VeloxClient client, MeshRequest req) {
    if (req.service == null || req.service.isBlank()) {
      throw VeloxError.invalidParameter("service", "must not be empty");
    }
    String method = req.method == null || req.method.isBlank() ? "GET" : req.method;
    String url = VeloxClient.meshUrl(client.settings().meshEndpoint, req.service, req.path);
    VeloxClient.ExecResult resp =
        client.executeWithRetry(
            method,
            url,
            HeaderInjector.InjectTarget.MESH,
            "mesh_invoke",
            req.headers,
            req.body,
            client.settings().retryMesh,
            null);
    if (!VeloxClient.isSuccess(resp.status())) {
      throw VeloxClient.normalizeError(resp.status(), resp.body());
    }
    return new MeshResponse(resp.status(), resp.headers(), resp.body());
  }
}
