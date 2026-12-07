/**
 * velox-client（TypeScript SDK）子系统级隔离 E2E 测试套件（BRD-006：K1–K6）。
 *
 * 隔离边界：SDK 全部出站调用仅指向本地 MockRegistry / MockConfig / MockMesh
 * （真端口 127.0.0.1:0，契约对齐 velox-mono/docs/specs/003-velox-client/semantic-spec.md）；
 * 日志依赖经内存 StubLogger（SDK logger 钩子）断言，无磁盘副作用；不启动任何真实 velox 子系统。
 */
import assert from "node:assert/strict";
import test from "node:test";
import {
  buildSettings,
  ClientEvent,
  createClient,
  DeregisterOutcome,
  ErrorKind,
  InjectTarget,
  registerRequest,
  VeloxError,
  type ClientLogger,
  type ClientOptions,
  type RetryPolicy,
} from "../../src/index.js";
import {MockConfig, mockInstance, MockMesh, MockRegistry} from "./mocks.js";

/** 内存 Stub Logger：记录 SDK 事件（E1–E8）供断言，无磁盘副作用。 */
class StubLogger implements ClientLogger {
  readonly entries: Array<{event: ClientEvent; detail: string}> = [];

  event(event: ClientEvent, detail: string): void {
    this.entries.push({event, detail});
  }

  has(event: ClientEvent): boolean {
    return this.entries.some((e) => e.event === event);
  }

  details(): string[] {
    return this.entries.map((e) => `${e.event} ${e.detail}`);
  }
}

/** 快速确定性重试策略（无 jitter，避免单测/隔离 E2E 秒级退避等待）。 */
function fast(maxAttempts: number): RetryPolicy {
  return {
    maxAttempts,
    baseDelayMs: 10,
    maxDelayMs: 40,
    jitter: false,
  };
}

/** 构造指向本地 Mock 端口的基础客户端选项。 */
function baseOptions(regUrl: string, cfgUrl: string, meshUrl: string): ClientOptions {
  return {
    registryEndpoint: regUrl,
    configEndpoint: cfgUrl,
    meshEndpoint: meshUrl,
    requestTimeoutMs: 2000,
    retryRead: fast(5),
  };
}

/** 简单异步等待辅助。 */
function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** 轮询等待条件成立（超时返回 false 便于附带诊断信息断言）。 */
async function waitUntil(cond: () => boolean, deadlineMs: number): Promise<boolean> {
  const end = Date.now() + deadlineMs;
  while (Date.now() < end) {
    if (cond()) {
      return true;
    }
    await sleep(20);
  }
  return cond();
}

// ============================================================================
// K1：配置与地址解析（构造参数 > 环境变量 > 默认值；非法参数构造期拒绝）
// ============================================================================

test("K1 配置与地址解析优先级及非法参数构造期拒绝", () => {
  const prevReg = process.env.VELOX_CLIENT__REGISTRY_ENDPOINT;
  const prevCfg = process.env.VELOX_CLIENT__CONFIG_ENDPOINT;
  const prevMesh = process.env.VELOX_CLIENT__MESH_ENDPOINT;

  try {
    process.env.VELOX_CLIENT__REGISTRY_ENDPOINT = "http://10.9.9.9:18300";
    delete process.env.VELOX_CLIENT__CONFIG_ENDPOINT;
    delete process.env.VELOX_CLIENT__MESH_ENDPOINT;

    // 环境变量覆盖默认值，缺省项取默认；默认心跳间隔 ttl/3 = 10
    const fromEnv = buildSettings({});
    assert.equal(fromEnv.registryEndpoint, "http://10.9.9.9:18300", "env 应覆盖默认");
    assert.equal(fromEnv.configEndpoint, "http://127.0.0.1:8200", "缺省应取默认 config 端点");
    assert.equal(fromEnv.meshEndpoint, "http://127.0.0.1:8100", "缺省应取默认 mesh 端点");
    assert.equal(fromEnv.heartbeatIntervalSecs, 10, "默认 heartbeatIntervalSecs = ttl/3 = 10");

    // 构造参数优先于环境变量
    const fromOption = buildSettings({registryEndpoint: "http://127.0.0.1:1"});
    assert.equal(fromOption.registryEndpoint, "http://127.0.0.1:1", "构造参数应优先于 env");
  } finally {
    if (prevReg === undefined) {
      delete process.env.VELOX_CLIENT__REGISTRY_ENDPOINT;
    } else {
      process.env.VELOX_CLIENT__REGISTRY_ENDPOINT = prevReg;
    }
    if (prevCfg === undefined) {
      delete process.env.VELOX_CLIENT__CONFIG_ENDPOINT;
    } else {
      process.env.VELOX_CLIENT__CONFIG_ENDPOINT = prevCfg;
    }
    if (prevMesh === undefined) {
      delete process.env.VELOX_CLIENT__MESH_ENDPOINT;
    } else {
      process.env.VELOX_CLIENT__MESH_ENDPOINT = prevMesh;
    }
  }

  // 非法参数构造期必须拒绝为 ErrorKind.InvalidParameter
  const badCases: ClientOptions[] = [
    {registryEndpoint: "not a url"},
    {heartbeatTtlSecs: 3, heartbeatIntervalSecs: 3},
    {watchTimeoutSecs: 301},
    {configPollIntervalMs: 0},
    {retryRead: fast(0)},
  ];
  for (const bad of badCases) {
    assert.throws(
      () => createClient(bad),
      (err: unknown) => err instanceof VeloxError && err.kind === ErrorKind.InvalidParameter,
      `非法参数应构造期拒绝：${JSON.stringify(bad)}`,
    );
  }
});

// ============================================================================
// K2：注册生命周期（register → 自动心跳 → 幂等 deregister → 404 终态 → persist_failed → close）
// ============================================================================

test("K2 注册生命周期全流程（MockRegistry）", async () => {
  const reg = await MockRegistry.start();
  const logger = new StubLogger();
  const client = createClient({
    ...baseOptions(reg.baseUrl, reg.baseUrl, reg.baseUrl),
    heartbeatTtlSecs: 3,
    heartbeatIntervalSecs: 1,
    retryWrite: fast(1),
  });
  client.setLogger(logger);

  try {
    // register：MockRegistry 收到 POST，实例可被查询
    const handle = await client.register({
      service: "k2-svc",
      address: "127.0.0.1",
      port: 9100,
      metadata: {zone: "az1"},
    });
    assert.equal(logger.has(ClientEvent.RegisterOk), true, "注册成功应发 E1");

    const listed = await client.listInstances("k2-svc", true);
    assert.equal(listed.length, 1);
    assert.equal(listed[0].id, handle.id);
    assert.equal(listed[0].metadata.zone, "az1");

    // 自动心跳：>=1 次 PUT .../heartbeat 到达 MockRegistry
    const hbSeen = await waitUntil(
      () =>
        reg.recordedRequests.some(
          (r) => r.method === "PUT" && r.path.endsWith("/heartbeat"),
        ),
      3000,
    );
    assert.equal(hbSeen, true, "SDK 应按心跳间隔自动发送心跳");

    // 显式 deregister 幂等：首次 Deregistered，再次 AlreadyDeregistered 且 0 额外请求
    assert.equal(await client.deregister(handle), DeregisterOutcome.Deregistered);
    const countBeforeSecondDereg = reg.requestCount;
    assert.equal(await client.deregister(handle), DeregisterOutcome.AlreadyDeregistered);
    assert.equal(reg.requestCount, countBeforeSecondDereg, "本地幂等注销不应发出额外请求");

    await assert.rejects(
      () => client.listInstances("k2-svc", true),
      (err: unknown) =>
        err instanceof VeloxError &&
        err.kind === ErrorKind.Api &&
        err.status === 404 &&
        err.code === "service_not_found",
    );

    // 404 instance_not_found 终态：心跳任务停止并发 E3 terminal
    const h2 = await client.register(registerRequest("k2-svc", "127.0.0.1", 9101));
    reg.setHeartbeat404(true);
    const terminalSeen = await waitUntil(
      () =>
        logger.entries.some(
          (e) =>
            e.event === ClientEvent.HeartbeatFailedBackoff &&
            e.detail.includes("terminal: instance_not_found"),
        ),
      3000,
    );
    assert.equal(
      terminalSeen,
      true,
      `心跳 404 应停任务并发 E3 终态，实际事件：${JSON.stringify(logger.details())}`,
    );
    reg.setHeartbeat404(false);

    // 写操作快速失败：persist_failed → 1 次请求立即失败 Api 500 + E5
    reg.setPersistFailed(true);
    const beforePersistFail = reg.requestCount;
    await assert.rejects(
      () => client.register(registerRequest("k2-svc", "127.0.0.1", 9102)),
      (err: unknown) =>
        err instanceof VeloxError &&
        err.kind === ErrorKind.Api &&
        err.status === 500 &&
        err.code === "persist_failed",
    );
    assert.equal(reg.requestCount - beforePersistFail, 1, "写失败应仅发 1 次请求快速失败");
    assert.equal(logger.has(ClientEvent.WriteFailFast), true, "写失败应发 E5");
    reg.setPersistFailed(false);

    await client.deregister(h2);
    await client.close();
    await assert.rejects(
      () => client.listServices(),
      (err: unknown) => err instanceof VeloxError && err.kind === ErrorKind.Closed,
      "close 后再调用应拒绝为 Closed",
    );
  } finally {
    await client.close();
    await reg.close();
  }
});

// ============================================================================
// K3：服务发现与降级（直连 / 缓存命中 / 控制面故障只读降级 / NoSnapshot / 恢复刷新）
// ============================================================================

test("K3 服务发现、快照缓存降级与恢复刷新（MockRegistry）", async () => {
  const reg = await MockRegistry.start();
  reg.setServices({
    "k3-svc": [mockInstance("k3-svc", "10.0.0.1", 9000)],
  });
  const logger = new StubLogger();
  const client = createClient({
    ...baseOptions(reg.baseUrl, reg.baseUrl, reg.baseUrl),
    retryRead: fast(1),
    snapshotCache: {
      enabled: true,
      maxStalenessSecs: 0,
    },
  });
  client.setLogger(logger);

  try {
    assert.deepEqual(await client.listServices(), ["k3-svc"]);
    const live = await client.listInstancesCached("k3-svc", true);
    assert.equal(live.degraded, false);
    assert.equal(live.data.length, 1);
    assert.equal(live.data[0].address, "10.0.0.1");

    // 控制面故障：等待 ≥5ms 确保 maxStalenessSecs=0 超龄走 live→降级路径
    reg.setUnavailable(true);
    await sleep(5);
    const degraded = await client.listInstancesCached("k3-svc", true);
    assert.equal(degraded.degraded, true);
    assert.equal(degraded.data[0].address, "10.0.0.1");
    assert.equal(logger.has(ClientEvent.DegradedRead), true, "只读降级应发 E4");

    // 未缓存服务应返回 NoSnapshot
    await assert.rejects(
      () => client.listInstancesCached("never-cached", true),
      (err: unknown) => err instanceof VeloxError && err.kind === ErrorKind.NoSnapshot,
    );

    // 控制面恢复后显式刷新：拉取最新实例且不再降级
    reg.setUnavailable(false);
    reg.setServiceInstances("k3-svc", [mockInstance("k3-svc", "10.0.0.2", 9001)]);
    const refreshed = await client.refreshInstances("k3-svc", true);
    assert.equal(refreshed.length, 1);
    assert.equal(refreshed[0].address, "10.0.0.2");

    const after = await client.listInstancesCached("k3-svc", true);
    assert.equal(after.degraded, false);
    assert.equal(after.data[0].address, "10.0.0.2");
  } finally {
    await client.close();
    await reg.close();
  }
});

// ============================================================================
// K4：Watch 订阅（首轮快照 / 空转不回调 / 变更唤醒 / 503 重连 E8 / 故障期间变更恢复送达）
// ============================================================================

test("K4 Watch 长轮询订阅与断线重连恢复（MockRegistry）", async () => {
  const reg = await MockRegistry.start();
  reg.setServiceInstances("k4-svc", [mockInstance("k4-svc", "10.0.0.1", 9000)]); // index=1
  const logger = new StubLogger();
  const client = createClient({
    ...baseOptions(reg.baseUrl, reg.baseUrl, reg.baseUrl),
    watchTimeoutSecs: 1,
    watchRequestMarginMs: 1000,
  });
  client.setLogger(logger);

  const receivedIndices: number[] = [];
  const session = client.watch((event) => {
    receivedIndices.push(event.index);
  });

  try {
    assert.equal(
      await waitUntil(() => receivedIndices.includes(1), 3000),
      true,
      "首轮应立即回调快照 index=1",
    );

    // 空转（超时 200 同 index）不额外回调：等待 >1 个 watch 超时窗口
    await sleep(1300);
    assert.equal(receivedIndices.length, 1, "空转 200 同 index 不应重复回调");

    // 挂起期间发生变更 → 即时唤醒回调 index=2
    reg.setServiceInstances("k4-svc", [
      mockInstance("k4-svc", "10.0.0.1", 9000),
      mockInstance("k4-svc", "10.0.0.2", 9001),
    ]);
    assert.equal(
      await waitUntil(() => receivedIndices.includes(2), 2000),
      true,
      "变更应即时唤醒回调 index=2",
    );

    // 控制面 503：触发 E8 WatchReconnect；故障期间变更恢复后无缝送达
    reg.setUnavailable(true);
    assert.equal(
      await waitUntil(() => logger.has(ClientEvent.WatchReconnect), 3000),
      true,
      `控制面 503 应触发 E8 WatchReconnect，实际事件：${JSON.stringify(logger.details())}`,
    );

    reg.setServiceInstances("k4-svc", []); // index=3（故障期间发生的变更）
    reg.setUnavailable(false);
    assert.equal(
      await waitUntil(() => receivedIndices.includes(3), 3000),
      true,
      `恢复后应送达故障期间变更 index=3，实际收到：${JSON.stringify(receivedIndices)}`,
    );

    // 请求参数口径：全部 watch 请求均带合法 timeout_secs=1
    const watchReqs = reg.recordedRequests.filter((r) => r.path === "/api/v1/registry/watch");
    assert.ok(watchReqs.length > 0, "应至少发出一次 watch 请求");
    for (const req of watchReqs) {
      assert.equal(
        req.query.includes("timeout_secs=1"),
        true,
        `watch 请求应携带 timeout_secs=1，实际 query=${req.query}`,
      );
    }
  } finally {
    session.stop();
    await client.close();
    await reg.close();
  }
});

// ============================================================================
// K5：配置读取与轮询（整读/单键/404/429 退避消化与超限/poll 首回调+去重+变更+停止+非法间隔）
// ============================================================================

test("K5 配置读取、429 退避消化与轮询 helper（MockConfig）", async () => {
  const cfg = await MockConfig.start();
  cfg.setValue("app", "timeout", {ms: 500});
  cfg.setValue("app", "flag", true);
  const client = createClient(baseOptions(cfg.baseUrl, cfg.baseUrl, cfg.baseUrl));

  let pollHandle: ReturnType<typeof client.configPoll> | undefined;
  try {
    // 整读 / 单键 / 404 config_not_found
    const all = await client.getConfig("app");
    assert.deepEqual(all.timeout, {ms: 500});
    assert.equal(await client.getConfigKey("app", "flag"), true);

    await assert.rejects(
      () => client.getConfigKey("app", "missing"),
      (err: unknown) =>
        err instanceof VeloxError &&
        err.kind === ErrorKind.Api &&
        err.status === 404 &&
        err.code === "config_not_found",
    );

    // 429 ×2 → 退避重试消化成功（共 3 次请求）
    const before2 = cfg.requestCount;
    cfg.failNext429(2);
    assert.equal(await client.getConfigKey("app", "flag"), true);
    assert.equal(cfg.requestCount - before2, 3, "429 ×2 应在 3 次请求内消化成功");

    // 429 ×10 → 耗尽 5 次尝试返回 429 too_many_requests（不无限重试）
    const before10 = cfg.requestCount;
    cfg.failNext429(10);
    await assert.rejects(
      () => client.getConfig("app"),
      (err: unknown) =>
        err instanceof VeloxError &&
        err.kind === ErrorKind.Api &&
        err.status === 429 &&
        err.code === "too_many_requests",
    );
    assert.equal(cfg.requestCount - before10, 5, "429 ×10 应在 5 次请求后返回末错");
    cfg.failNext429(0);

    // configPoll：首次立即回调 → 相同值去重 → 变更触发 → stop 停止请求 → interval<=0 拒绝
    const collected: Array<Record<string, unknown>> = [];
    pollHandle = client.configPoll("app", 100, (_ns, values) => {
      collected.push(values);
    });
    assert.equal(
      await waitUntil(() => collected.length >= 1, 2000),
      true,
      "configPoll 应立即完成首轮回调",
    );

    await sleep(350);
    assert.equal(collected.length, 1, "配置未变更时不应重复回调");

    cfg.setValue("app", "flag", false);
    assert.equal(
      await waitUntil(() => collected.length === 2, 2000),
      true,
      "配置变更后应触发新回调",
    );
    assert.equal(collected[1].flag, false);

    pollHandle.stop();
    pollHandle = undefined;
    await sleep(150);
    const stoppedAt = cfg.requestCount;
    await sleep(350);
    assert.equal(cfg.requestCount, stoppedAt, "stop 后不应再发轮询请求");

    for (const badInterval of [0, -10]) {
      assert.throws(
        () => client.configPoll("app", badInterval, () => {}),
        (err: unknown) => err instanceof VeloxError && err.kind === ErrorKind.InvalidParameter,
        `非法轮询间隔 ${badInterval} 应拒绝为 InvalidParameter`,
      );
    }
  } finally {
    pollHandle?.stop();
    await client.close();
    await cfg.close();
  }
});

// ============================================================================
// K6：Mesh 代理、错误模型与扩展点（路径拼接 / header 注入 / 不重试 / Api vs UnknownResponse / 超时）
// ============================================================================

test("K6 Mesh 代理调用、错误模型与 header 注入（MockMesh）", async () => {
  const mesh = await MockMesh.start();
  mesh.setDefaultResponse({
    status: 200,
    contentType: "application/json",
    body: JSON.stringify({hello: "world"}),
  });
  mesh.setServiceResponse("bad", {
    status: 404,
    contentType: "application/json",
    body: JSON.stringify({code: "no_healthy_instance", message: "no healthy instance"}),
  });
  mesh.setServiceResponse("raw", {
    status: 502,
    contentType: "text/html",
    body: "<html>bad gateway</html>",
  });
  mesh.setServiceResponse("slow", {
    status: 200,
    contentType: "application/json",
    body: JSON.stringify({ok: true}),
    delayMs: 800,
  });

  const client = createClient({
    ...baseOptions(mesh.baseUrl, mesh.baseUrl, mesh.baseUrl),
    defaultHeaders: [["x-tenant", "t1"]],
  });
  client.setHeaderInjector((ctx, headers) => {
    headers["traceparent"] = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
    headers["x-inject-target"] = ctx.target;
  });

  const slowClient = createClient({
    ...baseOptions(mesh.baseUrl, mesh.baseUrl, mesh.baseUrl),
    requestTimeoutMs: 200,
  });

  try {
    // 路径拼接 + 2xx 透传 + defaultHeaders + headerInjector（target="mesh"）
    const resp = await client.invoke({service: "greeter", path: "api/v1/hello"});
    assert.equal(resp.status, 200);
    assert.equal(resp.json<{hello: string}>().hello, "world");

    const first = mesh.recordedRequests[0];
    assert.ok(first, "MockMesh 应记录到代理请求");
    assert.equal(first.path, "/proxy/greeter/api/v1/hello");
    assert.equal(first.headers["x-tenant"], "t1");
    assert.equal(
      first.headers["traceparent"],
      "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
    );
    assert.equal(first.headers["x-inject-target"], InjectTarget.Mesh);

    // velox JSON 错误 → Api 稳定 code；mesh 默认不重试（仅 1 次请求）
    const beforeBad = mesh.requestCount;
    await assert.rejects(
      () => client.invoke({service: "bad", path: ""}),
      (err: unknown) =>
        err instanceof VeloxError &&
        err.kind === ErrorKind.Api &&
        err.status === 404 &&
        err.code === "no_healthy_instance",
    );
    assert.equal(mesh.requestCount - beforeBad, 1, "mesh 默认 max_attempts=1 不应重试");

    // 非 JSON 响应 → UnknownResponse 且保留 HTTP 状态码 502
    await assert.rejects(
      () => client.invoke({service: "raw", path: "x"}),
      (err: unknown) =>
        err instanceof VeloxError &&
        err.kind === ErrorKind.UnknownResponse &&
        err.status === 502,
    );

    // 慢响应 + 短 requestTimeoutMs → Transport 错误
    await assert.rejects(
      () => slowClient.invoke({service: "slow", path: ""}),
      (err: unknown) => err instanceof VeloxError && err.kind === ErrorKind.Transport,
    );
  } finally {
    await client.close();
    await slowClient.close();
    await mesh.close();
  }
});
