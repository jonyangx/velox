/** watch 四分支（S5/AC-4）、配置轮询（S6/AC-5）、mesh（S7/AC-6）、降级（S4/AC-9）单测。 */
import test from "node:test";
import assert from "node:assert/strict";
import {TestServer, waitFor, type Handler} from "./helpers.js";
import {
  VeloxClient,
  createClient,
  VeloxError,
  ErrorKind,
  ClientEvent,
  clampWatchTimeout,
  shouldNotify,
  meshUrl,
  deepEqual,
  type ClientOptions,
  type RetryPolicy,
} from "../../src/index.js";

const fastRead: RetryPolicy = {maxAttempts: 1, baseDelayMs: 1, maxDelayMs: 2, jitter: false};

async function client(srv: TestServer, extra: ClientOptions = {}): Promise<VeloxClient> {
  return createClient({
    registryEndpoint: srv.baseUrl,
    configEndpoint: srv.baseUrl,
    meshEndpoint: srv.baseUrl,
    retryRead: fastRead,
    ...extra,
  });
}

/** watch mock：脚本驱动应答（fail/index），脚本耗尽后空转 spin index。 */
class WatchMock {
  readonly requests: string[] = [];
  constructor(
    private readonly script: Array<{fail?: boolean; index: number}>,
    private readonly spin: number,
  ) {}

  handle: Handler = async (q, res) => {
    await new Promise((r) => setTimeout(r, 120)); // 模拟长轮询挂起节奏
    this.requests.push(q.url ?? "");
    const step = this.requests.length - 1 < this.script.length
      ? this.script[this.requests.length - 1]
      : {index: this.spin};
    if (step.fail) {
      srvOf(this).json(res, 500, `{"code":"persist_failed","message":"down"}`);
      return;
    }
    const instance =
      `{"id":"i1","service":"svc","address":"127.0.0.1","port":9001,"metadata":{},` +
      `"seconds_since_heartbeat":1,"healthy":true}`;
    srvOf(this).json(res, 200, `{"index":${step.index},"services":{"svc":[${instance}]}}`);
  };
}

// WatchMock 需要访问 srv 发送响应：以模块级 WeakMap 绑定
const srvMap = new WeakMap<WatchMock, TestServer>();
function srvOf(m: WatchMock): TestServer {
  return srvMap.get(m)!;
}

test("S5①③ watch 会话流：首轮快照 → index 纠正 → 空转不回调", async () => {
  const srv = await TestServer.start();
  const mock = new WatchMock([{index: 1}, {index: 2}], 2);
  srvMap.set(mock, srv);
  srv.route("/api/v1/registry/watch", mock.handle);
  const c = await client(srv, {watchTimeoutSecs: 1});
  try {
    const got: number[] = [];
    c.watch((e) => got.push(e.index));
    await waitFor(() => got.length >= 2, 3000);
    await new Promise((r) => setTimeout(r, 700)); // 空转窗口
    assert.deepEqual(got, [1, 2], `空转 index=2 不再回调：${got}`);
    assert.ok(mock.requests.length >= 3, String(mock.requests));
    assert.equal(mock.requests[0], "/api/v1/registry/watch?timeout_secs=1");
    assert.equal(mock.requests[1], "/api/v1/registry/watch?timeout_secs=1&index=1");
    assert.equal(mock.requests[2], "/api/v1/registry/watch?timeout_secs=1&index=2");
  } finally {
    await c.close();
    await srv.close();
  }
});

test("S5④/E8 断线按退避重建 + 从最后已知 index 恢复", async () => {
  const srv = await TestServer.start();
  const mock = new WatchMock([{index: 1}, {fail: true, index: 0}, {index: 2}], 2);
  srvMap.set(mock, srv);
  srv.route("/api/v1/registry/watch", mock.handle);
  const c = await client(srv, {watchTimeoutSecs: 1});
  try {
    const events: string[] = [];
    c.setLogger({event: (e) => events.push(e)});
    const got: number[] = [];
    c.watch((e) => got.push(e.index));
    await waitFor(() => got.length >= 2, 3000);
    assert.ok(events.includes(ClientEvent.WatchReconnect), events.join(","));
    assert.equal(mock.requests[2], "/api/v1/registry/watch?timeout_secs=1&index=1",
        "失败恢复后从最后已知 index 续传");
    assert.deepEqual(got, [1, 2]);
  } finally {
    await c.close();
    await srv.close();
  }
});

test("watch stop() 幂等且停止轮询", async () => {
  const srv = await TestServer.start();
  const mock = new WatchMock([{index: 1}], 1);
  srvMap.set(mock, srv);
  srv.route("/api/v1/registry/watch", mock.handle);
  const c = await client(srv, {watchTimeoutSecs: 1});
  try {
    const handle = c.watch(() => {});
    await waitFor(() => mock.requests.length >= 1, 1500);
    handle.stop();
    handle.stop(); // 幂等
    await new Promise((r) => setTimeout(r, 400)); // 在途一次收尾
    const n = mock.requests.length;
    await new Promise((r) => setTimeout(r, 600));
    assert.equal(mock.requests.length, n, "stop 后不应再有新请求");
  } finally {
    await c.close();
    await srv.close();
  }
});

test("S6① ns 整读 + 单键一致；404 config_not_found 透传（TC-14①）", async () => {
  const srv = await TestServer.start();
  const c = await client(srv);
  try {
    srv.route("/api/v1/config/app", (_q, res) =>
      srv.json(res, 200, `{"str":"hello","num":42,"obj":{"a":1},"bool":true}`));
    srv.route("/api/v1/config/app/num", (_q, res) => srv.json(res, 200, `42`));
    srv.route("/api/v1/config/nope", (_q, res) =>
      srv.json(res, 404, `{"code":"config_not_found","message":"missing"}`));
    const vals = await c.getConfig("app");
    assert.equal(vals["str"], "hello");
    assert.deepEqual(vals["obj"], {a: 1});
    assert.equal(await c.getConfigKey("app", "num"), 42);
    await assert.rejects(c.getConfig("nope"), (err: unknown) => {
      const ve = err as VeloxError;
      return ve instanceof VeloxError && ve.code === "config_not_found";
    });
    await assert.rejects(c.getConfig(" "));
    await assert.rejects(c.getConfigKey("app", " "));
  } finally {
    await c.close();
    await srv.close();
  }
});

test("S6② poll 首次立即回调 + 值变化才回调 + stop", async () => {
  const srv = await TestServer.start();
  const c = await client(srv);
  try {
    let version = 0;
    srv.route("/api/v1/config/app", (_q, res) => srv.json(res, 200, `{"v":${version}}`));
    const values: number[] = [];
    const h = c.configPoll("app", 50, (_ns, vals) => values.push(vals["v"] as number));
    await waitFor(() => values.length >= 1, 1500);
    version = 1; // 值变化 → 下一轮触发回调
    await waitFor(() => values.length >= 2 && values[values.length - 1] === 1, 1500);
    await new Promise((r) => setTimeout(r, 200));
    const last = values[values.length - 1];
    assert.equal(values.filter((v) => v === last).length, 1, `值不变不回调 ${values}`);
    h.stop();
    h.stop(); // 幂等
  } finally {
    await c.close();
    await srv.close();
  }
});

test("TC-14② poll 间隔 ≤0 构造期拒绝", async () => {
  const srv = await TestServer.start();
  const c = await client(srv);
  try {
    assert.throws(() => c.configPoll("app", 0, () => {}),
      (err: unknown) => err instanceof VeloxError);
  } finally {
    await c.close();
    await srv.close();
  }
});

test("S7/AC-6 mesh 2xx 透传 / 契约错误 / UnknownResponse / 默认不重试", async () => {
  const srv = await TestServer.start();
  const c = await client(srv);
  try {
    let counted = 0;
    srv.route("/proxy/greeting", (_q, res) => srv.json(res, 200, `{"msg":"hi"}`));
    srv.route("/proxy/veloxerr", (_q, res) =>
      srv.json(res, 502, `{"code":"service_not_found","message":"no healthy"}`));
    srv.route("/proxy/raw", (_q, res) => srv.json(res, 503, `upstream html crash`));
    srv.route("/proxy/counted", (_q, res) => {
      counted++;
      srv.json(res, 500, `{"code":"storage_internal_error","message":"down"}`);
    });
    const resp = await c.invoke({service: "greeting", path: ""});
    assert.equal(resp.status, 200);
    assert.equal(resp.text, `{"msg":"hi"}`);
    assert.equal((resp.json<{msg: string}>()).msg, "hi");
    await assert.rejects(c.invoke({service: "veloxerr", path: ""}), (err: unknown) => {
      const ve = err as VeloxError;
      return ve instanceof VeloxError && ve.kind === ErrorKind.Api &&
        ve.code === "service_not_found" && ve.status === 502;
    });
    await assert.rejects(c.invoke({service: "raw", path: ""}), (err: unknown) => {
      const ve = err as VeloxError;
      return ve instanceof VeloxError && ve.kind === ErrorKind.UnknownResponse &&
        ve.status === 503;
    });
    await assert.rejects(c.invoke({service: "counted", path: ""}));
    assert.equal(counted, 1, "mesh 默认不重试");
    await assert.rejects(c.invoke({service: "", path: ""}));
  } finally {
    await c.close();
    await srv.close();
  }
});

test("mesh 策略可调大（设置表「构造参数可调大」）", async () => {
  const srv = await TestServer.start();
  try {
    let hits = 0;
    srv.route("/proxy/counted", (_q, res) => {
      hits++;
      if (hits <= 2) {
        srv.json(res, 500, `{"code":"storage_internal_error","message":"down"}`);
      } else {
        srv.json(res, 200, `ok`);
      }
    });
    const c = createClient({
      meshEndpoint: srv.baseUrl,
      retryMesh: {maxAttempts: 3, baseDelayMs: 1, maxDelayMs: 2, jitter: false},
    });
    try {
      const resp = await c.invoke({service: "counted", path: ""});
      assert.equal(resp.status, 200);
      assert.equal(hits, 3);
    } finally {
      await c.close();
    }
  } finally {
    await srv.close();
  }
});

test("S4①② 二次读取命中快照 + 显式刷新生效（AC-3③）", async () => {
  const srv = await TestServer.start();
  const c = createClient({
    registryEndpoint: srv.baseUrl,
    retryRead: fastRead,
    snapshotCache: {enabled: true, maxStalenessSecs: 30},
  });
  try {
    let hits = 0;
    srv.route("/api/v1/registry/services/svc/instances", (_q, res) => {
      hits++;
      srv.json(res, 200,
        `[{"id":"i1","service":"svc","address":"127.0.0.1","port":9001,"metadata":{},` +
        `"seconds_since_heartbeat":1,"healthy":true}]`);
    });
    const first = await c.listInstancesCached("svc", true);
    assert.equal(first.degraded, false);
    assert.equal(first.data.length, 1);
    const second = await c.listInstancesCached("svc", true);
    assert.equal(second.degraded, false);
    assert.equal(second.fetchedAtMs, first.fetchedAtMs, "二次读命中快照");
    assert.equal(hits, 1, "live 只打 1 次");
    await c.refreshInstances("svc", true);
    assert.equal(hits, 2, "显式刷新强制 live");
  } finally {
    await c.close();
    await srv.close();
  }
});

test("S4③/AC-9① live 失败且有缓存 → 降级快照带标识 + E4", async () => {
  const srv = await TestServer.start();
  const c = createClient({
    registryEndpoint: srv.baseUrl,
    retryRead: fastRead,
    snapshotCache: {enabled: true, maxStalenessSecs: 0}, // 仅「拉取时刻」内命中 → 必触发 live
  });
  try {
    const events: string[] = [];
    c.setLogger({event: (e) => events.push(e)});
    let hits = 0;
    srv.route("/api/v1/registry/services/svc/instances", (_q, res) => {
      hits++;
      if (hits > 1) {
        srv.json(res, 500, `{"code":"persist_failed","message":"down"}`);
        return;
      }
      srv.json(res, 200,
        `[{"id":"i1","service":"svc","address":"127.0.0.1","port":9001,"metadata":{},` +
        `"seconds_since_heartbeat":1,"healthy":true}]`);
    });
    await c.listInstancesCached("svc", true);
    await new Promise((r) => setTimeout(r, 10)); // 确保缓存条目年龄 > 0
    const got = await c.listInstancesCached("svc", true);
    assert.equal(got.degraded, true, "降级标识必须为 true");
    assert.equal(got.data.length, 1);
    assert.ok(events.includes(ClientEvent.DegradedRead), events.join(","));
  } finally {
    await c.close();
    await srv.close();
  }
});

test("TC-22 live 失败且无缓存 → NoSnapshot 明确错误", async () => {
  const srv = await TestServer.start();
  const c = createClient({
    registryEndpoint: srv.baseUrl,
    retryRead: fastRead,
    snapshotCache: {enabled: true, maxStalenessSecs: 30},
  });
  try {
    srv.route("/api/v1/registry/services/svc/instances", (_q, res) =>
      srv.json(res, 500, `{"code":"persist_failed","message":"down"}`));
    await assert.rejects(c.listInstancesCached("svc", true), (err: unknown) => {
      const ve = err as VeloxError;
      return ve instanceof VeloxError && ve.kind === ErrorKind.NoSnapshot;
    });
  } finally {
    await c.close();
    await srv.close();
  }
});

test("未启用缓存时 cached API 拒绝（§8②）+ healthy 过滤参数（S3 契约口径）", async () => {
  const srv = await TestServer.start();
  const c = createClient({registryEndpoint: srv.baseUrl, retryRead: fastRead});
  try {
    await assert.rejects(c.listInstancesCached("svc", true), (err: unknown) => {
      const ve = err as VeloxError;
      return ve instanceof VeloxError && ve.kind === ErrorKind.InvalidParameter;
    });
    const queries: Array<string | null> = [];
    srv.route("/api/v1/registry/services/svc/instances", (q, res) => {
      queries.push(q.url?.split("?")[1] ?? null);
      srv.json(res, 200, `[]`);
    });
    await c.listInstances("svc", true);
    await c.listInstances("svc", false);
    assert.equal(queries[0], "healthy=true");
    assert.equal(queries[1] ?? "", "");
  } finally {
    await c.close();
    await srv.close();
  }
});

test("纯函数 sanity（clamp/shouldNotify/meshUrl/deepEqual）", () => {
  assert.equal(clampWatchTimeout(301), 300);
  assert.equal(shouldNotify(false, 0, 7), true);
  assert.equal(meshUrl("http://m/", "svc", "p"), "http://m/proxy/svc/p");
  assert.equal(deepEqual({a: 1}, {a: 1}), true);
});
