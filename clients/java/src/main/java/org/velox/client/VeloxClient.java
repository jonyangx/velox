package org.velox.client;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import java.io.IOException;
import java.net.URI;
import java.net.UnknownHostException;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.net.http.HttpTimeoutException;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.atomic.AtomicBoolean;
import org.velox.client.discovery.Discovery;
import org.velox.client.registry.Lifecycle;
import org.velox.client.registry.Lifecycle.InstanceHandle;
import org.velox.client.registry.RegistryTypes;
import org.velox.client.registry.RegistryTypes.DeregisterOutcome;
import org.velox.client.registry.RegistryTypes.RegisterRequest;

/**
 * velox 客户端（进程内库；线程安全，可多线程共享）。
 *
 * <p>SDK 是进程内库：无进程、无端口、无新部署单元（拓扑零变化）。封装三件套既有
 * /api/v1/ HTTP+JSON 业务接入面（服务端零改造）。跨语言语义规格（冻结口径）见
 * velox-mono/docs/specs/003-velox-client/semantic-spec.md。
 *
 * <p>标有 SPI 的成员供 SDK 子包（registry/discovery/watch/configcenter/mesh）内部使用，
 * 业务代码勿直接调用。
 */
public final class VeloxClient implements AutoCloseable {

  /** SPI：共享 ObjectMapper（SDK 子包内部使用）。 */
  public static final ObjectMapper JSON = new ObjectMapper();

  private final VeloxSettings settings;
  private final HttpClient http;
  private final Discovery discovery;
  private volatile HeaderInjector injector;
  private volatile ClientLogger logger = ClientLogger.NOOP;
  private final AtomicBoolean closed = new AtomicBoolean(false);

  /** 后台线程登记（心跳/watch/poll）：close 时统一 interrupt + 有界 join（5s）。 */
  private final CopyOnWriteArrayList<Thread> backgroundThreads = new CopyOnWriteArrayList<>();
  /** 仍注册中的实例（close 时尽力而为兜底注销）。 */
  private final ConcurrentHashMap<String, InstanceHandle> liveHandles = new ConcurrentHashMap<>();

  /** 构造（设置经 builder 全量校验；HTTP 连接池在此初始化）。 */
  VeloxClient(VeloxSettings settings) {
    this.settings = settings;
    this.http =
        HttpClient.newBuilder()
            .connectTimeout(Duration.ofMillis(Math.max(settings.requestTimeoutMs, 1)))
            .build();
    this.discovery = new Discovery(this);
    // 退出兜底（Q6/语义规格 §3.1⑤）：JVM shutdown hook 触发 close → 尽力而为注销；
    // 不保证成功，显式 deregister 是主 API。未注销退出由 registry TTL 剔除兜底。
    Runtime.getRuntime()
        .addShutdownHook(
            new Thread(
                () -> {
                  try {
                    close();
                  } catch (RuntimeException ignored) {
                    // 兜底路径不抛出
                  }
                },
                "velox-client-close-hook"));
  }

  /** VeloxClient.builder()…build()（API 形态映射冻结口径）。 */
  public static VeloxClientBuilder builder() {
    return new VeloxClientBuilder();
  }

  /** 从既有（已校验）设置构造。 */
  public static VeloxClient ofSettings(VeloxSettings settings) {
    return new VeloxClient(settings);
  }

  /** 只读设置视图。 */
  public VeloxSettings settings() {
    return settings;
  }

  /** 设置 header 注入器（作用于全部出站请求；默认不注入任何头，AC-8③）。 */
  public void setHeaderInjector(HeaderInjector injector) {
    this.injector = injector;
  }

  /** 设置日志钩子（默认 no-op；不接管全局日志）。 */
  public void setLogger(ClientLogger logger) {
    this.logger = logger == null ? ClientLogger.NOOP : logger;
  }

  /** SPI：发出事件（无 logger 时 no-op）。 */
  public void emit(ClientLogger.ClientEvent event, String detail) {
    logger.event(event, detail);
  }

  void ensureOpen() {
    if (closed.get()) {
      throw VeloxError.closed();
    }
  }

  /** 客户端是否已 close。 */
  public boolean isClosed() {
    return closed.get();
  }

  // —— FR-2 生命周期（写操作默认 max_attempts=1 快速失败） ——

  /** 注册实例并启动内置心跳任务（间隔默认 ttl/3；重复 register = 新实例，业务应避免）。 */
  public InstanceHandle register(RegisterRequest req) {
    ensureOpen();
    if (req.service == null || req.service.isBlank()) {
      throw VeloxError.invalidParameter("service", "must not be empty");
    }
    if (req.address == null || req.address.isBlank()) {
      throw VeloxError.invalidParameter("address", "must not be empty");
    }
    String url =
        settings.registryEndpoint + "/api/v1/registry/services/" + req.service + "/instances";
    JsonNode resp;
    try {
      resp =
          doJson(
              "POST",
              url,
              HeaderInjector.InjectTarget.REGISTRY,
              "register",
              req.body(),
              settings.retryWrite);
    } catch (VeloxError err) {
      emit(
          ClientLogger.ClientEvent.REGISTER_FAILED,
          "service=" + req.service + " error=" + err.describe());
      emit(ClientLogger.ClientEvent.WRITE_FAIL_FAST, "register failed fast");
      throw err;
    }
    String id = resp.path("id").asText("");
    if (id.isEmpty()) {
      throw VeloxError.unknownResponse(200, "register response missing id");
    }
    emit(ClientLogger.ClientEvent.REGISTER_OK, "service=" + req.service);
    InstanceHandle handle = Lifecycle.InstanceHandle.startHandle(this, id, req.service);
    liveHandles.put(id, handle);
    return handle;
  }

  /** 注销实例（幂等：本地已注销 / 服务端 404 均 ALREADY_DEREGISTERED）。 */
  public DeregisterOutcome deregister(InstanceHandle handle) {
    ensureOpen();
    return handle.deregister();
  }

  // —— FR-4 订阅 ——

  /** 新建 watch 会话（单长轮询守护线程；onChange 注册回调）。 */
  public org.velox.client.watch.WatchSession watch(org.velox.client.watch.WatchSession.WatchCallback cb) {
    ensureOpen();
    org.velox.client.watch.WatchSession session = new org.velox.client.watch.WatchSession(this);
    if (cb != null) {
      session.onChange(cb);
    }
    return session;
  }

  // —— FR-5 配置 ——

  /** namespace 整读（GET /api/v1/config/{ns}；JSON 值原样保真）。 */
  public org.velox.client.configcenter.ConfigApi.NamespaceValues getConfig(String namespace) {
    ensureOpen();
    return org.velox.client.configcenter.ConfigApi.getConfig(this, namespace);
  }

  /** 单键读取（GET /api/v1/config/{ns}/{key}）。 */
  public com.fasterxml.jackson.databind.JsonNode getConfigKey(String namespace, String key) {
    ensureOpen();
    return org.velox.client.configcenter.ConfigApi.getConfigKey(this, namespace, key);
  }

  /** 配置轮询 helper（首次立即回调；值变化才再回调；intervalMs > 0）。 */
  public org.velox.client.configcenter.ConfigApi.PollHandle configPoll(
      String namespace, long intervalMs,
      org.velox.client.configcenter.ConfigApi.ConfigPollCallback cb) {
    ensureOpen();
    return org.velox.client.configcenter.ConfigApi.configPoll(this, namespace, intervalMs, cb);
  }

  // —— FR-6 mesh ——

  /** mesh 数据面便捷调用（服务名 → URL；非 2xx 归结构化错误；默认不重试）。 */
  public org.velox.client.mesh.MeshApi.MeshResponse invoke(org.velox.client.mesh.MeshApi.MeshRequest req) {
    ensureOpen();
    return org.velox.client.mesh.MeshApi.invoke(this, req);
  }

  // —— FR-3 发现 ——

  /** 服务名列表（GET /api/v1/registry/services；读操作重试策略）。 */
  public List<String> listServices() {
    ensureOpen();
    return discovery.listServices();
  }

  /** 实例列表（healthyOnly=true 走服务端 ?healthy=true 过滤）。 */
  public List<RegistryTypes.InstanceView> listInstances(String service, boolean healthyOnly) {
    ensureOpen();
    return discovery.listInstances(service, healthyOnly);
  }

  /** 带缓存的实例列表（需启用 snapshot_cache；降级读带标识）。 */
  public Snapshot<List<RegistryTypes.InstanceView>> listInstancesCached(
      String service, boolean healthyOnly) {
    ensureOpen();
    return discovery.listInstancesCached(service, healthyOnly);
  }

  /** 显式刷新缓存（强制 live 拉取并更新快照）。 */
  public List<RegistryTypes.InstanceView> refreshInstances(String service, boolean healthyOnly) {
    ensureOpen();
    return discovery.refreshInstances(service, healthyOnly);
  }

  // —— NFR-3 统一优雅退出 ——

  /**
   * 关停所有后台任务（心跳/watch/poll；幂等；有界等待 5s），随后对仍注册中的实例做
   * <b>尽力而为</b>兜底注销（限时 2s/实例，结果仅记 E7）。规格明示：兜底不保证成功，
   * 显式 {@link #deregister} 是主 API；未注销退出由 registry TTL 剔除兜底。
   * close 后所有 API 调用抛 KindClosed。
   */
  @Override
  public synchronized void close() {
    if (!closed.compareAndSet(false, true)) {
      return;
    }
    long deadline = System.currentTimeMillis() + 5000;
    for (Thread t : backgroundThreads) {
      t.interrupt();
    }
    for (Thread t : backgroundThreads) {
      long remain = Math.max(deadline - System.currentTimeMillis(), 0);
      try {
        t.join(remain);
      } catch (InterruptedException e) {
        Thread.currentThread().interrupt();
        break;
      }
    }
    // 尽力而为兜底注销（E7；与 Rust Drop 兜底同口径：限时 2s、不阻塞退出、不保证成功）。
    for (InstanceHandle h : liveHandles.values()) {
      if (!h.markAutoDeregistering()) {
        continue;
      }
      String url =
          settings.registryEndpoint
              + "/api/v1/registry/services/"
              + h.service()
              + "/instances/"
              + h.id();
      String detail;
      try {
        executeWithRetry(
            "DELETE",
            url,
            HeaderInjector.InjectTarget.REGISTRY,
            "auto_deregister",
            null,
            null,
            settings.retryWrite,
            Duration.ofSeconds(2));
        detail = "ok";
      } catch (VeloxError err) {
        detail = "failed: " + err.describe();
      }
      emit(
          ClientLogger.ClientEvent.AUTO_DEREGISTER_TRIGGERED,
          "service=" + h.service() + " id=" + h.id() + " result=" + detail);
    }
    liveHandles.clear();
  }

  // —— SPI：SDK 子包内部传输口（业务勿直接使用） ——

  /** SPI：登记后台线程（close 时统一 join）。 */
  public void registerBackgroundThread(Thread t) {
    backgroundThreads.add(t);
  }

  /** SPI：登记仍注册中的实例（close 兜底注销对象）。 */
  public void trackLiveHandle(InstanceHandle h) {
    liveHandles.put(h.id(), h);
  }

  /** SPI：注销完成移除登记。 */
  public void untrackLiveHandle(String id) {
    liveHandles.remove(id);
  }

  /** SPI：传输层执行结果（非 2xx 时仍返回 payload，由调用方归一——mesh 需保留原文）。 */
  public record ExecResult(int status, Map<String, List<String>> headers, byte[] body) {}

  /** SPI：出站请求构造（注入点单一出口：默认头 + 调用方显式头 + 注入器；AC-8②）。 */
  public HttpRequest buildRequest(
      String method,
      String url,
      HeaderInjector.InjectTarget target,
      String operation,
      Map<String, String> explicit,
      byte[] body,
      Duration timeout) {
    Map<String, String> headers = HeaderInjector.newHeaders();
    for (Map.Entry<String, String> h : settings.defaultHeadersMap().entrySet()) {
      headers.put(h.getKey(), h.getValue());
    }
    if (explicit != null) {
      headers.putAll(explicit);
    }
    HeaderInjector inj = injector;
    if (inj != null) {
      inj.inject(new HeaderInjector.InjectContext(target, operation), headers);
    }
    boolean hasBody = body != null && body.length > 0;
    if (hasBody && !headers.containsKey("Content-Type")) {
      // JSON 请求体必须带 content-type（真实 registry 的 axum Json 提取器按 content-type 判定）。
      headers.put("Content-Type", "application/json");
    }
    HttpRequest.Builder b =
        HttpRequest.newBuilder(URI.create(url)).header("User-Agent", "velox-client-java/0.1");
    for (Map.Entry<String, String> h : headers.entrySet()) {
      b.header(h.getKey(), h.getValue());
    }
    b.timeout(timeout);
    b.method(
        method,
        hasBody
            ? HttpRequest.BodyPublishers.ofByteArray(body)
            : HttpRequest.BodyPublishers.noBody());
    return b.build();
  }

  /** SPI：单次尝试（传输错误抛 VeloxError，可重试性由调用方按冻结分类判定）。 */
  public ExecResult singleAttempt(
      String method,
      String url,
      HeaderInjector.InjectTarget target,
      String operation,
      Map<String, String> explicit,
      byte[] body,
      Duration timeout) {
    Duration t = timeout != null ? timeout : Duration.ofMillis(settings.requestTimeoutMs);
    try {
      HttpRequest req = buildRequest(method, url, target, operation, explicit, body, t);
      HttpResponse<byte[]> resp = http.send(req, HttpResponse.BodyHandlers.ofByteArray());
      return new ExecResult(resp.statusCode(), resp.headers().map(), resp.body());
    } catch (HttpTimeoutException e) {
      throw VeloxError.transport(TransportKind.TIMEOUT, url);
    } catch (UnknownHostException e) {
      throw VeloxError.transport(TransportKind.DNS_FAILURE, url);
    } catch (IOException e) {
      throw VeloxError.transport(classifyIo(e), url);
    } catch (InterruptedException e) {
      Thread.currentThread().interrupt();
      throw VeloxError.transport(TransportKind.OTHER, url);
    }
  }

  /** Go 传输层错误 → TransportKind 分类（语义规格 §2.1；沿 cause 链判定）。 */
  private static TransportKind classifyIo(IOException e) {
    Throwable cur = e;
    while (cur != null) {
      if (cur instanceof java.net.ConnectException || cur instanceof java.net.BindException) {
        return TransportKind.CONNECTION_REFUSED;
      }
      if (cur instanceof UnknownHostException) {
        return TransportKind.DNS_FAILURE;
      }
      cur = cur.getCause();
    }
    return TransportKind.OTHER;
  }

  /**
   * SPI：带重试的执行（语义规格 §2.2/§2.3 冻结循环；与 Rust execute 等价）：
   * 非 2xx 的可重试类别（429/5xx）在传输层消化，次数用尽或不可重试时原样返回 payload。
   */
  public ExecResult executeWithRetry(
      String method,
      String url,
      HeaderInjector.InjectTarget target,
      String operation,
      Map<String, String> explicit,
      byte[] body,
      RetryPolicy policy,
      Duration timeout) {
    int attempt = 1;
    while (true) {
      ExecResult resp;
      try {
        resp = singleAttempt(method, url, target, operation, explicit, body, timeout);
      } catch (VeloxError err) {
        if (!err.isRetryable() || attempt >= Math.max(policy.maxAttempts, 1)) {
          throw err;
        }
        sleepBackoff(policy.delayMs(attempt));
        attempt++;
        continue;
      }
      if (isSuccess(resp.status())) {
        return resp;
      }
      VeloxError verr = normalizeError(resp.status(), resp.body());
      if (!verr.isRetryable() || attempt >= Math.max(policy.maxAttempts, 1)) {
        return resp;
      }
      sleepBackoff(policy.delayMs(attempt));
      attempt++;
    }
  }

  void sleepBackoff(long ms) {
    try {
      Thread.sleep(ms);
    } catch (InterruptedException e) {
      Thread.currentThread().interrupt();
    }
  }

  /** SPI：发送并解析 JSON 响应（2xx；语义规格 §2.4）。 */
  public JsonNode doJson(
      String method,
      String url,
      HeaderInjector.InjectTarget target,
      String operation,
      Object bodyObj,
      RetryPolicy policy) {
    byte[] raw = null;
    if (bodyObj != null) {
      try {
        raw = JSON.writeValueAsBytes(bodyObj);
      } catch (IOException e) {
        throw VeloxError.invalidParameter("request_body", e.getMessage());
      }
    }
    ExecResult resp = executeWithRetry(method, url, target, operation, null, raw, policy, null);
    if (!isSuccess(resp.status())) {
      throw normalizeError(resp.status(), resp.body());
    }
    try {
      return JSON.readTree(resp.body());
    } catch (IOException e) {
      throw VeloxError.unknownResponse(resp.status(), "invalid JSON response: " + e.getMessage());
    }
  }

  /** SPI：发送并断言成功（{"ok":true} 类响应，body 解析失败忽略）。 */
  public void doOk(
      String method, String url, HeaderInjector.InjectTarget target, String operation,
      RetryPolicy policy) {
    ExecResult resp = executeWithRetry(method, url, target, operation, null, null, policy, null);
    if (!isSuccess(resp.status())) {
      throw normalizeError(resp.status(), resp.body());
    }
  }

  /** SPI：2xx 判定。 */
  public static boolean isSuccess(int status) {
    return status >= 200 && status < 300;
  }

  /**
   * SPI：状态码与 body 归一为错误（语义规格 §2.4 冻结）：
   * {"code","message"} JSON → API 透传稳定 code；否则 UNKNOWN_RESPONSE 保留状态码。
   */
  public static VeloxError normalizeError(int status, byte[] body) {
    String text = new String(body == null ? new byte[0] : body, StandardCharsets.UTF_8).trim();
    if (!text.isEmpty()) {
      try {
        JsonNode tree = JSON.readTree(text);
        if (tree.isObject() && tree.has("code") && tree.get("code").isTextual()) {
          String message =
              tree.has("message") && tree.get("message").isTextual()
                  ? tree.get("message").asText()
                  : "";
          return VeloxError.api(tree.get("code").asText(), message, status);
        }
      } catch (IOException ignored) {
        // 非 JSON → UNKNOWN_RESPONSE
      }
    }
    return VeloxError.unknownResponse(status, truncateDetail(text));
  }

  static String truncateDetail(String s) {
    if (s.codePointCount(0, s.length()) <= 256) {
      return s;
    }
    return s.substring(0, s.offsetByCodePoints(0, 256));
  }

  /** SPI：URL 拼装（纯函数可测）：{mesh}/proxy/{service} +（path 非空时）/{path}。 */
  public static String meshUrl(String endpoint, String service, String path) {
    String base = endpoint;
    while (base.endsWith("/")) {
      base = base.substring(0, base.length() - 1);
    }
    StringBuilder sb = new StringBuilder(base).append("/proxy/").append(service);
    if (path != null && !path.isEmpty()) {
      if (path.charAt(0) != '/') {
        sb.append('/');
      }
      sb.append(path);
    }
    return sb.toString();
  }

  /** SPI：后台守护线程便捷构造。 */
  public static Thread daemonThread(String name, Runnable r) {
    Thread t = new Thread(r, name);
    t.setDaemon(true);
    return t;
  }
}
