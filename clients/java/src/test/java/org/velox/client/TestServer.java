package org.velox.client;

import com.sun.net.httpserver.HttpExchange;
import com.sun.net.httpserver.HttpServer;
import java.io.IOException;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.function.BiConsumer;

/** 测试辅助：进程内 mock HTTP 服务（com.sun.net.httpserver，零额外依赖）。 */
public final class TestServer implements AutoCloseable {

  /** 路由记录：path → handler(method, exchange)。 */
  private final Map<String, BiConsumer<String, HttpExchange>> routes = new ConcurrentHashMap<>();
  /** 请求记录（method + path + query）。 */
  public final List<String> requests = new CopyOnWriteArrayList<>();
  private final HttpServer server;
  public final String baseUrl;

  private TestServer(HttpServer server) throws IOException {
    this.server = server;
    this.baseUrl = "http://127.0.0.1:" + server.getAddress().getPort();
  }

  /** 启动 mock 服务（并发 executor）。 */
  public static TestServer start() throws IOException {
    HttpServer server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
    TestServer ts = new TestServer(server);
    server.createContext(
        "/",
        exchange -> {
          String path = exchange.getRequestURI().getPath();
          String query = exchange.getRequestURI().getRawQuery();
          ts.requests.add(
              exchange.getRequestMethod() + " " + path + (query == null ? "" : "?" + query));
          try {
            BiConsumer<String, HttpExchange> handler = ts.routes.get(path);
            if (handler == null) {
              send(exchange, 404, "{\"code\":\"service_not_found\",\"message\":\"no route " + path + "\"}");
              return;
            }
            handler.accept(exchange.getRequestMethod(), exchange);
          } catch (RuntimeException e) {
            send(exchange, 500, "{\"code\":\"persist_failed\",\"message\":\"mock handler error: " + e + "\"}");
          }
        });
    server.setExecutor(Executors.newCachedThreadPool());
    server.start();
    return ts;
  }

  /** 注册路由。 */
  public TestServer route(String path, BiConsumer<String, HttpExchange> handler) {
    routes.put(path, handler);
    return this;
  }

  /** 读请求体（UTF-8；unchecked 便于 lambda 路由使用）。 */
  public static String readBody(HttpExchange exchange) {
    try {
      return new String(exchange.getRequestBody().readAllBytes(), StandardCharsets.UTF_8);
    } catch (IOException e) {
      throw new RuntimeException(e);
    }
  }

  /** 读请求头（单值）。 */
  public static String header(HttpExchange exchange, String name) {
    return exchange.getRequestHeaders().getFirst(name);
  }

  /** 发送 JSON 响应（unchecked 便于 lambda 路由使用）。 */
  public static void send(HttpExchange exchange, int status, String body) {
    byte[] bytes = body.getBytes(StandardCharsets.UTF_8);
    try {
      exchange.getResponseHeaders().set("Content-Type", "application/json");
      exchange.sendResponseHeaders(status, bytes.length);
      try (OutputStream os = exchange.getResponseBody()) {
        os.write(bytes);
      }
    } catch (IOException e) {
      throw new RuntimeException(e);
    }
  }

  /** 挂起响应（模拟长轮询/超时）。 */
  public static void hang(HttpExchange exchange, long ms) {
    try {
      Thread.sleep(ms);
    } catch (InterruptedException e) {
      Thread.currentThread().interrupt();
    }
    send(exchange, 200, "{}");
  }

  /** 计数器便捷构造。 */
  public static AtomicInteger counter() {
    return new AtomicInteger(0);
  }

  /** 清空请求记录。 */
  public void clearRequests() {
    requests.clear();
  }

  /** method+path 记录数。 */
  public long countRequests(String method, String path) {
    return requests.stream().filter(r -> r.startsWith(method + " " + path)).count();
  }

  @Override
  public void close() {
    server.stop(0);
  }

  /** 路由清单（诊断用）。 */
  public List<String> routeNames() {
    return new ArrayList<>(routes.keySet());
  }
}
