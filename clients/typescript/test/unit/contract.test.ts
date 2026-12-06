/** 错误归一与重试行为（S8/AC-7/AC-5② 口径；mock HTTP 服务，零网络依赖）。 */
import test from "node:test";
import assert from "node:assert/strict";
import {TestServer, waitFor} from "./helpers.js";
import {
  VeloxClient,
  createClient,
  VeloxError,
  ErrorKind,
  ClientEvent,
  registerRequest,
  type ClientOptions,
} from "../../src/index.js";

async function withClient(
  srv: TestServer,
  opts: ClientOptions = {},
  fn: (c: VeloxClient) => Promise<void>,
): Promise<void> {
  const c = createClient({
    registryEndpoint: srv.baseUrl,
    configEndpoint: srv.baseUrl,
    meshEndpoint: srv.baseUrl,
    ...opts,
  });
  try {
    await fn(c);
  } finally {
    await c.close();
  }
}

const fastRead = {maxAttempts: 5, baseDelayMs: 1, maxDelayMs: 2, jitter: false};

test("S8① 稳定 code 透传可分支", async () => {
  const cases = [
    [400, `{"code":"invalid_parameter","message":"bad request"}`, "invalid_parameter"],
    [404, `{"code":"instance_not_found","message":"no such instance"}`, "instance_not_found"],
    [404, `{"code":"service_not_found","message":"no such service"}`, "service_not_found"],
    [404, `{"code":"config_not_found","message":"missing"}`, "config_not_found"],
    [429, `{"code":"too_many_requests","message":"limited"}`, "too_many_requests"],
    [500, `{"code":"persist_failed","message":"disk"}`, "persist_failed"],
  ] as Array<[number, string, string]>;
  for (const [status, body, code] of cases) {
    const srv = await TestServer.start();
    try {
      srv.route("/api/v1/registry/services", (_q, res) => srv.json(res, status, body));
      await withClient(srv, {retryRead: fastRead}, async (c) => {
        await assert.rejects(c.listServices(), (err: unknown) => {
          const ve = err as VeloxError;
          return ve instanceof VeloxError && ve.kind === ErrorKind.Api && ve.code === code &&
            ve.status === status;
        }, `status=${status}`);
      });
    } finally {
      await srv.close();
    }
  }
});

test("S8② 非 JSON / 缺 code → UnknownResponse 保留状态码", async () => {
  for (const body of ["<html>oops</html>", `{"message":"no code field"}`, "42"]) {
    const srv = await TestServer.start();
    try {
      srv.route("/api/v1/registry/services", (_q, res) => srv.json(res, 502, body));
      await withClient(srv, {retryRead: fastRead}, async (c) => {
        await assert.rejects(c.listServices(), (err: unknown) => {
          const ve = err as VeloxError;
          return ve instanceof VeloxError && ve.kind === ErrorKind.UnknownResponse &&
            ve.status === 502;
        }, body);
      });
    } finally {
      await srv.close();
    }
  }
});

test("AC-5② 429 归可重试退避消化，不抛业务", async () => {
  const srv = await TestServer.start();
  try {
    let hits = 0;
    srv.route("/api/v1/config/app", (_q, res) => {
      hits++;
      if (hits <= 2) {
        srv.json(res, 429, `{"code":"too_many_requests","message":"limited"}`);
      } else {
        srv.json(res, 200, `{"greeting":"hi"}`);
      }
    });
    await withClient(srv, {retryRead: fastRead}, async (c) => {
      const vals = await c.getConfig("app");
      assert.equal(vals["greeting"], "hi");
      assert.equal(hits, 3, "两次 429 退避后第三次成功");
    });
  } finally {
    await srv.close();
  }
});

test("读默认 5 次后返回最后一个错误，不无限重试", async () => {
  const srv = await TestServer.start();
  try {
    let hits = 0;
    srv.route("/api/v1/registry/services", (_q, res) => {
      hits++;
      srv.json(res, 503, `{"code":"storage_internal_error","message":"down"}`);
    });
    await withClient(srv, {retryRead: fastRead}, async (c) => {
      await assert.rejects(c.listServices(), (err: unknown) => {
        const ve = err as VeloxError;
        return ve instanceof VeloxError && ve.code === "storage_internal_error";
      });
      assert.equal(hits, 5, "读默认 max_attempts=5");
    });
  } finally {
    await srv.close();
  }
});

test("业务性 4xx 不重试，立即返回业务", async () => {
  const srv = await TestServer.start();
  try {
    let hits = 0;
    srv.route("/api/v1/config/nope", (_q, res) => {
      hits++;
      srv.json(res, 404, `{"code":"config_not_found","message":"missing"}`);
    });
    await withClient(srv, {retryRead: fastRead}, async (c) => {
      await assert.rejects(c.getConfig("nope"), (err: unknown) => {
        const ve = err as VeloxError;
        return ve instanceof VeloxError && ve.code === "config_not_found";
      });
      assert.equal(hits, 1, "不可重试类别立即返回");
    });
  } finally {
    await srv.close();
  }
});

test("写操作默认 max_attempts=1 快速失败（S10③/E2/E5）", async () => {
  const srv = await TestServer.start();
  try {
    let hits = 0;
    srv.route("/api/v1/registry/services/demo/instances", (_q, res) => {
      hits++;
      srv.json(res, 500, `{"code":"persist_failed","message":"down"}`);
    });
    const c = createClient({registryEndpoint: srv.baseUrl});
    const events: string[] = [];
    c.setLogger({event: (e) => events.push(e)});
    await assert.rejects(
      c.register(registerRequest("demo", "127.0.0.1", 9100)),
      (err: unknown) => (err as VeloxError).code === "persist_failed",
    );
    assert.equal(hits, 1, "写默认不重试");
    assert.ok(events.includes(ClientEvent.RegisterFailed));
    assert.ok(events.includes(ClientEvent.WriteFailFast));
    await c.close();
  } finally {
    await srv.close();
  }
});

test("close 后 API 抛 Kind.Closed（幂等 close）", async () => {
  const srv = await TestServer.start();
  try {
    srv.route("/api/v1/registry/services", (_q, res) => srv.json(res, 200, `[]`));
    const c = createClient({registryEndpoint: srv.baseUrl});
    await c.close();
    await c.close(); // 幂等
    await assert.rejects(c.listServices(), (err: unknown) => {
      const ve = err as VeloxError;
      return ve instanceof VeloxError && ve.kind === ErrorKind.Closed;
    });
  } finally {
    await srv.close();
  }
});

test("注册请求体形态与空 metadata（{}）+ JSON content-type", async () => {
  const srv = await TestServer.start();
  try {
    let body = "";
    let contentType = "";
    srv.route("/api/v1/registry/services/demo/instances", (q, res, bodyText) => {
      body = bodyText;
      contentType = srv.header(q, "content-type") ?? "";
      srv.json(res, 200, `{"id":"id-1"}`);
    });
    await withClient(srv, {}, async (c) => {
      const h = await c.register(registerRequest("demo", "127.0.0.1", 9100));
      assert.equal(h.id, "id-1");
      assert.equal(h.service, "demo");
    });
    const parsed = JSON.parse(body) as Record<string, unknown>;
    assert.equal(parsed["address"], "127.0.0.1");
    assert.equal(parsed["port"], 9100);
    assert.deepEqual(parsed["metadata"], {}, "空 map 须为 {} 而非 null");
    assert.match(contentType, /application\/json/, "axum Json 提取器必需");
  } finally {
    await srv.close();
  }
});

test("注入点覆盖三类 target（S9/AC-8②）", async () => {
  const srv = await TestServer.start();
  try {
    const targets: string[] = [];
    srv.route("/api/v1/registry/services", (q, res) => {
      assert.equal(srv.header(q, "x-injected"), "yes");
      srv.json(res, 200, `[]`);
    });
    srv.route("/api/v1/config/app", (q, res) => {
      assert.equal(srv.header(q, "x-injected"), "yes");
      srv.json(res, 200, `{"k":1}`);
    });
    srv.route("/proxy/svc", (q, res) => {
      assert.equal(srv.header(q, "x-injected"), "yes");
      srv.json(res, 200, `pong`);
    });
    await withClient(srv, {}, async (c) => {
      c.setHeaderInjector((ctx, headers) => {
        targets.push(`${ctx.target}/${ctx.operation}`);
        headers["x-injected"] = "yes";
      });
      await c.listServices();
      await c.getConfig("app");
      await c.invoke({service: "svc", path: ""});
    });
    for (const want of ["registry/list_services", "config/get_config", "mesh/mesh_invoke"]) {
      assert.ok(targets.includes(want), `missing ${want} in ${targets}`);
    }
  } finally {
    await srv.close();
  }
});

test("默认零注入（AC-8③）+ 默认 header 生效", async () => {
  const srv = await TestServer.start();
  try {
    let injected = 0;
    let tenant = 0;
    srv.route("/api/v1/registry/services", (q, res) => {
      if (srv.header(q, "x-injected") !== undefined) injected++;
      if (srv.header(q, "x-tenant") === "acme") tenant++;
      srv.json(res, 200, `[]`);
    });
    const c = createClient({
      registryEndpoint: srv.baseUrl,
      defaultHeaders: [["x-tenant", "acme"]],
    });
    try {
      await c.listServices();
      assert.equal(injected, 0, "默认零注入");
      assert.equal(tenant, 1, "默认 header 生效");
    } finally {
      await c.close();
    }
  } finally {
    await srv.close();
  }
});

test("连接拒绝 → Transport.ConnectionRefused", async () => {
  // 占用后立即关闭的端口：dial 必然连接拒绝
  const net = await import("node:net");
  const port = await new Promise<number>((resolve) => {
    const s = net.createServer();
    s.listen(0, "127.0.0.1", () => {
      const addr = s.address() as {port: number};
      s.close(() => resolve(addr.port));
    });
  });
  const c = createClient({registryEndpoint: `http://127.0.0.1:${port}`});
  try {
    await assert.rejects(c.listServices(), (err: unknown) => {
      const ve = err as VeloxError;
      return ve instanceof VeloxError && ve.kind === ErrorKind.Transport;
    });
  } finally {
    await c.close();
  }
});

test("waitFor 辅助可用（sanity）", async () => {
  let flag = false;
  setTimeout(() => {
    flag = true;
  }, 50);
  await waitFor(() => flag, 1000);
  assert.ok(flag);
});
