package org.velox.client.e2e;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import com.sun.net.httpserver.HttpExchange;
import com.sun.net.httpserver.HttpServer;
import java.io.IOException;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Java SDK 子系统级隔离 E2E 公共本地 Mock Server 集合（BRD-006：K1–K6）。
 *
 * <p>全部绑定本机随机空闲端口 {@code 127.0.0.1:0}，契约严格对齐 {@code velox-mono/docs/subsystems.md}
 * 与 {@code semantic-spec.md}，支持多并发请求（含阻塞 watch 长轮询）与确定性故障注入。
 */
final class E2eMocks {

  private static final ObjectMapper JSON = new ObjectMapper();

  private E2eMocks() {}

  record RecordedRequest(
      String method, String path, String query, Map<String, List<String>> headers, String body) {}

  static void sendJson(HttpExchange ex, int status, Object payload) throws IOException {
    byte[] bytes =
        payload instanceof String s
            ? s.getBytes(StandardCharsets.UTF_8)
            : JSON.writeValueAsBytes(payload);
    ex.getResponseHeaders().set("Content-Type", "application/json");
    ex.sendResponseHeaders(status, bytes.length);
    try (OutputStream os = ex.getResponseBody()) {
      os.write(bytes);
    }
  }

  static void sendRaw(HttpExchange ex, int status, String contentType, String body)
      throws IOException {
    byte[] bytes = body.getBytes(StandardCharsets.UTF_8);
    if (contentType != null && !contentType.isEmpty()) {
      ex.getResponseHeaders().set("Content-Type", contentType);
    }
    ex.sendResponseHeaders(status, bytes.length);
    try (OutputStream os = ex.getResponseBody()) {
      os.write(bytes);
    }
  }

  static Map<String, String> parseQuery(URI uri) {
    Map<String, String> map = new HashMap<>();
    String raw = uri.getRawQuery();
    if (raw == null || raw.isEmpty()) {
      return map;
    }
    for (String pair : raw.split("&")) {
      int eq = pair.indexOf('=');
      if (eq >= 0) {
        map.put(pair.substring(0, eq), pair.substring(eq + 1));
      } else {
        map.put(pair, "");
      }
    }
    return map;
  }

  static Map<String, Object> instance(
      String id, String service, String address, int port, Map<String, String> metadata) {
    Map<String, Object> m = new LinkedHashMap<>();
    m.put("id", id);
    m.put("service", service);
    m.put("address", address);
    m.put("port", port);
    m.put("metadata", metadata == null ? Map.of() : new LinkedHashMap<>(metadata));
    m.put("seconds_since_heartbeat", 0);
    m.put("healthy", true);
    return m;
  }

  // ============================================================================
  // 1. MockRegistryServer
  // ============================================================================

  static final class MockRegistry implements AutoCloseable {
    private final HttpServer server;
    private final ExecutorService executor;
    final String baseUrl;

    private final Object lock = new Object();
    private long version = 0;
    private final AtomicLong seq = new AtomicLong(0);
    private final Map<String, List<Map<String, Object>>> services = new TreeMap<>();
    private volatile boolean unavailable = false;
    private volatile boolean heartbeat404 = false;
    private volatile boolean persistFailed = false;
    private volatile boolean closed = false;
    private final AtomicInteger requests = new AtomicInteger(0);
    private final List<RecordedRequest> recorded = new CopyOnWriteArrayList<>();

    private MockRegistry() throws IOException {
      this.server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
      this.executor = Executors.newCachedThreadPool();
      this.server.setExecutor(executor);
      this.server.createContext("/", this::handle);
      this.server.start();
      this.baseUrl = "http://127.0.0.1:" + server.getAddress().getPort();
    }

    static MockRegistry start() throws IOException {
      return new MockRegistry();
    }

    long setServiceInstances(String service, List<Map<String, Object>> list) {
      synchronized (lock) {
        if (list == null || list.isEmpty()) {
          services.remove(service);
        } else {
          services.put(service, new ArrayList<>(list));
        }
        version++;
        lock.notifyAll();
        return version;
      }
    }

    void setUnavailable(boolean v) {
      this.unavailable = v;
    }

    void setHeartbeat404(boolean v) {
      this.heartbeat404 = v;
    }

    void setPersistFailed(boolean v) {
      this.persistFailed = v;
    }

    int requestCount() {
      return requests.get();
    }

    List<RecordedRequest> recordedRequests() {
      return List.copyOf(recorded);
    }

    private void handle(HttpExchange ex) throws IOException {
      String method = ex.getRequestMethod();
      URI uri = ex.getRequestURI();
      String path = uri.getPath();
      String body = new String(ex.getRequestBody().readAllBytes(), StandardCharsets.UTF_8);
      requests.incrementAndGet();
      Map<String, List<String>> hdrs = new LinkedHashMap<>();
      ex.getRequestHeaders().forEach((k, v) -> hdrs.put(k, List.copyOf(v)));
      recorded.add(new RecordedRequest(method, path, uri.getRawQuery(), hdrs, body));

      if (unavailable) {
        sendJson(
            ex,
            503,
            Map.of("code", "service_unavailable", "message", "mock registry unavailable"));
        return;
      }

      if ("/healthz".equals(path) && "GET".equals(method)) {
        sendJson(ex, 200, Map.of("status", "ok", "service", "velox-registry"));
        return;
      }
      if ("/api/v1/registry/services".equals(path) && "GET".equals(method)) {
        List<String> names;
        synchronized (lock) {
          names = new ArrayList<>(services.keySet());
        }
        sendJson(ex, 200, names);
        return;
      }
      if ("/api/v1/registry/watch".equals(path) && "GET".equals(method)) {
        handleWatch(ex, uri);
        return;
      }
      if (path.startsWith("/api/v1/registry/services/")) {
        handleService(ex, method, path.substring("/api/v1/registry/services/".length()), uri, body);
        return;
      }
      sendJson(ex, 404, Map.of("code", "not_found", "message", "not found"));
    }

    private void handleService(
        HttpExchange ex, String method, String tail, URI uri, String body) throws IOException {
      String[] parts = tail.split("/");
      if (parts.length == 2 && "instances".equals(parts[1])) {
        String service = parts[0];
        if ("POST".equals(method)) {
          if (persistFailed) {
            sendJson(ex, 500, Map.of("code", "persist_failed", "message", "mock persist failure"));
            return;
          }
          JsonNode node = JSON.readTree(body);
          String address = node.path("address").asText();
          int port = node.path("port").asInt();
          Map<String, String> md = new LinkedHashMap<>();
          if (node.has("metadata") && node.get("metadata").isObject()) {
            node.get("metadata")
                .fields()
                .forEachRemaining(e -> md.put(e.getKey(), e.getValue().asText()));
          }
          String id = "inst-" + seq.incrementAndGet();
          Map<String, Object> inst = instance(id, service, address, port, md);
          synchronized (lock) {
            services.computeIfAbsent(service, k -> new ArrayList<>()).add(inst);
            version++;
            lock.notifyAll();
          }
          sendJson(ex, 200, inst);
          return;
        }
        if ("GET".equals(method)) {
          boolean healthyOnly = "true".equals(parseQuery(uri).get("healthy"));
          List<Map<String, Object>> out;
          synchronized (lock) {
            List<Map<String, Object>> list = services.get(service);
            if (list == null) {
              sendJson(
                  ex,
                  404,
                  Map.of("code", "service_not_found", "message", "service not found: " + service));
              return;
            }
            out = new ArrayList<>();
            for (Map<String, Object> item : list) {
              if (!healthyOnly || Boolean.TRUE.equals(item.get("healthy"))) {
                out.add(item);
              }
            }
          }
          sendJson(ex, 200, out);
          return;
        }
      }
      if (parts.length == 4
          && "instances".equals(parts[1])
          && "heartbeat".equals(parts[3])
          && "PUT".equals(method)) {
        String service = parts[0];
        String id = parts[2];
        if (heartbeat404) {
          sendJson(ex, 404, Map.of("code", "instance_not_found", "message", "mock heartbeat 404"));
          return;
        }
        boolean found = false;
        synchronized (lock) {
          List<Map<String, Object>> list = services.get(service);
          if (list != null) {
            for (Map<String, Object> item : list) {
              if (id.equals(item.get("id"))) {
                found = true;
                break;
              }
            }
          }
        }
        if (!found) {
          sendJson(ex, 404, Map.of("code", "instance_not_found", "message", "instance not found"));
          return;
        }
        sendJson(ex, 200, Map.of("ok", true));
        return;
      }
      if (parts.length == 3 && "instances".equals(parts[1]) && "DELETE".equals(method)) {
        String service = parts[0];
        String id = parts[2];
        if (persistFailed) {
          sendJson(ex, 500, Map.of("code", "persist_failed", "message", "mock persist failure"));
          return;
        }
        synchronized (lock) {
          List<Map<String, Object>> list = services.get(service);
          if (list == null) {
            sendJson(ex, 404, Map.of("code", "service_not_found", "message", "service not found"));
            return;
          }
          boolean removed = list.removeIf(item -> id.equals(item.get("id")));
          if (!removed) {
            sendJson(
                ex, 404, Map.of("code", "instance_not_found", "message", "instance not found"));
            return;
          }
          if (list.isEmpty()) {
            services.remove(service);
          }
          version++;
          lock.notifyAll();
        }
        sendJson(ex, 200, Map.of("ok", true));
        return;
      }
      sendJson(ex, 404, Map.of("code", "not_found", "message", "not found"));
    }

    private Map<String, Object> snapshotLocked() {
      Map<String, List<Map<String, Object>>> cp = new TreeMap<>();
      services.forEach((k, v) -> cp.put(k, new ArrayList<>(v)));
      Map<String, Object> resp = new LinkedHashMap<>();
      resp.put("index", version);
      resp.put("services", cp);
      return resp;
    }

    private void handleWatch(HttpExchange ex, URI uri) throws IOException {
      Map<String, String> q = parseQuery(uri);
      long timeoutSecs = 30;
      if (q.containsKey("timeout_secs")) {
        try {
          timeoutSecs = Long.parseLong(q.get("timeout_secs"));
          if (timeoutSecs < 1 || timeoutSecs > 300) {
            sendJson(ex, 400, Map.of("code", "invalid_parameter", "message", "invalid timeout"));
            return;
          }
        } catch (NumberFormatException e) {
          sendJson(ex, 400, Map.of("code", "invalid_parameter", "message", "invalid timeout"));
          return;
        }
      }
      Long reqIndex = null;
      if (q.containsKey("index")) {
        try {
          reqIndex = Long.parseLong(q.get("index"));
        } catch (NumberFormatException e) {
          sendJson(ex, 400, Map.of("code", "invalid_parameter", "message", "invalid index"));
          return;
        }
      }

      Map<String, Object> resp;
      synchronized (lock) {
        if (reqIndex == null || reqIndex != version) {
          resp = snapshotLocked();
        } else {
          long baseVer = version;
          long deadline = System.currentTimeMillis() + timeoutSecs * 1000L;
          while (!closed && version == baseVer) {
            long rem = deadline - System.currentTimeMillis();
            if (rem <= 0) {
              break;
            }
            try {
              lock.wait(rem);
            } catch (InterruptedException e) {
              Thread.currentThread().interrupt();
              break;
            }
          }
          resp = snapshotLocked();
        }
      }
      sendJson(ex, 200, resp);
    }

    @Override
    public void close() {
      synchronized (lock) {
        closed = true;
        lock.notifyAll();
      }
      server.stop(0);
      executor.shutdownNow();
    }
  }

  // ============================================================================
  // 2. MockConfigServer
  // ============================================================================

  static final class MockConfig implements AutoCloseable {
    private final HttpServer server;
    private final ExecutorService executor;
    final String baseUrl;

    private final Map<String, Map<String, JsonNode>> data = new ConcurrentHashMap<>();
    private final AtomicInteger fail429Remaining = new AtomicInteger(0);
    private final AtomicInteger requests = new AtomicInteger(0);

    private MockConfig() throws IOException {
      this.server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
      this.executor = Executors.newCachedThreadPool();
      this.server.setExecutor(executor);
      this.server.createContext("/", this::handle);
      this.server.start();
      this.baseUrl = "http://127.0.0.1:" + server.getAddress().getPort();
    }

    static MockConfig start() throws IOException {
      return new MockConfig();
    }

    void setValue(String ns, String key, String rawJson) throws IOException {
      data.computeIfAbsent(ns, k -> new ConcurrentHashMap<>()).put(key, JSON.readTree(rawJson));
    }

    void failNext429(int n) {
      fail429Remaining.set(n);
    }

    int requestCount() {
      return requests.get();
    }

    private void handle(HttpExchange ex) throws IOException {
      requests.incrementAndGet();
      if (fail429Remaining.getAndUpdate(v -> v > 0 ? v - 1 : 0) > 0) {
        ex.getResponseHeaders().set("Retry-After", "1");
        sendJson(ex, 429, Map.of("code", "too_many_requests", "message", "rate limited"));
        return;
      }
      String path = ex.getRequestURI().getPath();
      String tail = path.startsWith("/api/v1/config/") ? path.substring("/api/v1/config/".length()) : "";
      String[] parts = tail.split("/");
      if (parts.length == 1 && !parts[0].isEmpty()) {
        Map<String, JsonNode> ns = data.get(parts[0]);
        if (ns == null) {
          sendJson(ex, 404, Map.of("code", "config_not_found", "message", "namespace not found"));
          return;
        }
        sendJson(ex, 200, ns);
        return;
      }
      if (parts.length == 2) {
        Map<String, JsonNode> ns = data.get(parts[0]);
        if (ns == null || !ns.containsKey(parts[1])) {
          sendJson(ex, 404, Map.of("code", "config_not_found", "message", "key not found"));
          return;
        }
        sendJson(ex, 200, ns.get(parts[1]));
        return;
      }
      sendJson(ex, 404, Map.of("code", "config_not_found", "message", "not found"));
    }

    @Override
    public void close() {
      server.stop(0);
      executor.shutdownNow();
    }
  }

  // ============================================================================
  // 3. MockMeshServer
  // ============================================================================

  record MeshSpec(int status, String contentType, String body, long delayMs) {}

  static final class MockMesh implements AutoCloseable {
    private final HttpServer server;
    private final ExecutorService executor;
    final String baseUrl;

    private volatile MeshSpec defaultSpec = new MeshSpec(200, "application/json", "{\"ok\":true}", 0);
    private final Map<String, MeshSpec> perService = new ConcurrentHashMap<>();
    private final AtomicInteger requests = new AtomicInteger(0);
    private final List<RecordedRequest> recorded = new CopyOnWriteArrayList<>();

    private MockMesh() throws IOException {
      this.server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
      this.executor = Executors.newCachedThreadPool();
      this.server.setExecutor(executor);
      this.server.createContext("/", this::handle);
      this.server.start();
      this.baseUrl = "http://127.0.0.1:" + server.getAddress().getPort();
    }

    static MockMesh start() throws IOException {
      return new MockMesh();
    }

    void setDefault(MeshSpec spec) {
      this.defaultSpec = spec;
    }

    void setService(String service, MeshSpec spec) {
      this.perService.put(service, spec);
    }

    int requestCount() {
      return requests.get();
    }

    List<RecordedRequest> recordedRequests() {
      return Collections.unmodifiableList(recorded);
    }

    private void handle(HttpExchange ex) throws IOException {
      String method = ex.getRequestMethod();
      URI uri = ex.getRequestURI();
      String path = uri.getPath();
      String body = new String(ex.getRequestBody().readAllBytes(), StandardCharsets.UTF_8);
      requests.incrementAndGet();
      Map<String, List<String>> hdrs = new LinkedHashMap<>();
      ex.getRequestHeaders().forEach((k, v) -> hdrs.put(k, List.copyOf(v)));
      recorded.add(new RecordedRequest(method, path, uri.getRawQuery(), hdrs, body));

      String tail = path.startsWith("/proxy/") ? path.substring("/proxy/".length()) : "";
      String service = tail.contains("/") ? tail.substring(0, tail.indexOf('/')) : tail;
      MeshSpec spec = perService.getOrDefault(service, defaultSpec);
      if (spec.delayMs() > 0) {
        try {
          Thread.sleep(spec.delayMs());
        } catch (InterruptedException e) {
          Thread.currentThread().interrupt();
          return;
        }
      }
      sendRaw(ex, spec.status(), spec.contentType(), spec.body());
    }

    @Override
    public void close() {
      server.stop(0);
      executor.shutdownNow();
    }
  }
}
