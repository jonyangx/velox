/** 设置表 / 退避 / 错误分类 / 红线 单测（语义规格 §1/§2 冻结口径）。 */
import test from "node:test";
import assert from "node:assert/strict";
import {
  buildSettings,
  resolveEndpoint,
  ClientOptions,
  exponentialDelayMs,
  applyFullJitter,
  delayMs,
  readDefault,
  writeDefault,
  meshDefault,
  VeloxError,
  ErrorKind,
  TransportKind,
  isSensitiveHeader,
  redactHeaderValue,
  ClientEvent,
  clampWatchTimeout,
  shouldNotify,
  meshUrl,
  deepEqual,
} from "../../src/index.js";

const noEnv = () => undefined;

function settings(opts: ClientOptions = {}) {
  return buildSettings(opts, noEnv);
}

test("settings defaults（语义规格 §1.1）", () => {
  const s = settings();
  assert.equal(s.registryEndpoint, "http://127.0.0.1:8300");
  assert.equal(s.configEndpoint, "http://127.0.0.1:8200");
  assert.equal(s.meshEndpoint, "http://127.0.0.1:8100");
  assert.equal(s.heartbeatTtlSecs, 30);
  assert.equal(s.heartbeatIntervalSecs, 10); // ttl/3（AC-2⑤）
  assert.equal(s.requestTimeoutMs, 5000);
  assert.equal(s.watchTimeoutSecs, 30);
  assert.equal(s.watchRequestMarginMs, 5000);
  assert.equal(s.configPollIntervalMs, 30000);
  assert.deepEqual(s.retryRead, {maxAttempts: 5, baseDelayMs: 500, maxDelayMs: 8000, jitter: true});
  assert.equal(s.retryWrite.maxAttempts, 1);
  assert.equal(s.retryMesh.maxAttempts, 1);
  assert.equal(watchHttpTimeoutMsLocal(s), 35000);
});

function watchHttpTimeoutMsLocal(s: ReturnType<typeof settings>): number {
  return s.watchTimeoutSecs * 1000 + s.watchRequestMarginMs;
}

test("settings interval defaults（ttl/3，向下取整 min 1）", () => {
  for (const [ttl, want] of [[30, 10], [6, 2], [3, 1], [2, 1], [1, 1]] as Array<[number, number]>) {
    assert.equal(settings({heartbeatTtlSecs: ttl}).heartbeatIntervalSecs, want, `ttl=${ttl}`);
  }
});

test("settings env > default、explicit > env（TC-17 三态）", () => {
  const env = (k: string) => (k === "VELOX_CLIENT__REGISTRY_ENDPOINT" ? "http://10.0.0.1:9000" : undefined);
  assert.equal(buildSettings({}, env).registryEndpoint, "http://10.0.0.1:9000");
  assert.equal(
    buildSettings({registryEndpoint: "http://10.9.9.9:7000"}, env).registryEndpoint,
    "http://10.9.9.9:7000",
  );
  assert.equal(buildSettings({}, noEnv).registryEndpoint, "http://127.0.0.1:8300");
});

test("settings trailing slash trimmed", () => {
  assert.equal(settings({meshEndpoint: "http://127.0.0.1:8100/"}).meshEndpoint,
      "http://127.0.0.1:8100");
});

test("settings invalid params rejected（构造期拒绝 → Kind.InvalidParameter）", () => {
  const cases: ClientOptions[] = [
    {heartbeatTtlSecs: 0},
    {heartbeatTtlSecs: 6, heartbeatIntervalSecs: 6},
    {heartbeatTtlSecs: 6, heartbeatIntervalSecs: 0},
    {requestTimeoutMs: 0},
    {watchTimeoutSecs: 0},
    {watchTimeoutSecs: 301},
    {configPollIntervalMs: 0},
    {registryEndpoint: "not-a-url"},
    {configEndpoint: "ftp://x"},
    {meshEndpoint: "http://"},
    {retryRead: {maxAttempts: 0, baseDelayMs: 1, maxDelayMs: 1, jitter: false}},
  ];
  for (const opts of cases) {
    assert.throws(() => settings(opts), (err: unknown) => {
      return err instanceof VeloxError && err.kind === ErrorKind.InvalidParameter;
    }, JSON.stringify(opts));
  }
});

test("resolveEndpoint invalid URL message", () => {
  assert.throws(() => resolveEndpoint("registry_endpoint", "no-scheme", "K", "http://d", noEnv));
});

test("exponential delay sequence（jitter=off 精确断言，TC-19 口径）", () => {
  const p = {maxAttempts: 8, baseDelayMs: 500, maxDelayMs: 8000, jitter: false};
  assert.deepEqual(
    [1, 2, 3, 4, 5, 6, 7, 8].map((a) => delayMs(p, a)),
    [500, 1000, 2000, 4000, 8000, 8000, 8000, 8000],
  );
  assert.equal(exponentialDelayMs(500, 8000, 0), 500); // attempt < 1 钳为 1
  assert.equal(exponentialDelayMs(3, 8000, 3), 12);
  assert.equal(exponentialDelayMs(500, 700, 2), 700); // min(max, …)
});

test("full jitter bounds（[delay/2, delay]）", () => {
  assert.equal(applyFullJitter(0, 0.5), 0);
  assert.equal(applyFullJitter(500, 0), 250);
  assert.equal(applyFullJitter(500, 0.999), 499);
  for (let i = 0; i < 200; i++) {
    const got = applyFullJitter(8000, (i % 10) / 10);
    assert.ok(got >= 4000 && got <= 8000, `out of bounds: ${got}`);
  }
});

test("retry defaults（读 5 / 写 1 / mesh 1）", () => {
  assert.equal(readDefault().maxAttempts, 5);
  assert.equal(writeDefault().maxAttempts, 1);
  assert.equal(meshDefault().maxAttempts, 1);
});

function ve(kind: ErrorKind, fields: Partial<VeloxError> = {}): VeloxError {
  switch (kind) {
    case ErrorKind.Api:
      return VeloxError.api(fields.code ?? "", fields.messageText ?? "", fields.status ?? 0);
    case ErrorKind.UnknownResponse:
      return VeloxError.unknownResponse(fields.status ?? 0, fields.detail ?? "");
    case ErrorKind.Transport:
      return VeloxError.transport(fields.transport ?? TransportKind.Other, fields.endpoint ?? "");
    case ErrorKind.InvalidParameter:
      return VeloxError.invalidParameter(fields.paramName ?? "", fields.reason ?? "");
    case ErrorKind.NoSnapshot:
      return VeloxError.noSnapshot(fields.endpoint ?? "");
    default:
      return VeloxError.closed();
  }
}

test("retryable classification（§2.2 冻结表逐行）", () => {
  const cases: Array<[VeloxError, boolean]> = [
    [ve(ErrorKind.Transport, {transport: TransportKind.Timeout}), true],
    [ve(ErrorKind.Api, {code: "persist_failed", status: 500}), true],
    [ve(ErrorKind.Api, {code: "too_many_requests", status: 429}), true],
    [ve(ErrorKind.Api, {code: "instance_not_found", status: 404}), false],
    [ve(ErrorKind.Api, {code: "invalid_parameter", status: 400}), false],
    [ve(ErrorKind.Api, {code: "config_not_found", status: 404}), false],
    [ve(ErrorKind.UnknownResponse, {status: 502}), false],
    [ve(ErrorKind.InvalidParameter, {}), false],
    [ve(ErrorKind.NoSnapshot, {}), false],
    [ve(ErrorKind.Closed, {}), false],
  ];
  for (const [err, want] of cases) {
    assert.equal(err.isRetryable(), want, err.describe());
  }
});

test("error invariants（IsDegraded 恒 false；message 不本地化）", () => {
  const e = VeloxError.api("instance_not_found", "原始消息原文", 404);
  assert.equal(e.code, "instance_not_found");
  assert.equal(e.status, 404);
  assert.equal(e.messageText, "原始消息原文");
  assert.equal(e.isDegraded(), false);
  assert.equal(VeloxError.closed().message, "client closed");
  assert.match(e.describe(), /api code=instance_not_found/);
});

test("log redaction（NFR-7 红线）", () => {
  assert.equal(redactHeaderValue("Authorization", "Bearer secret"), "<redacted>");
  assert.equal(redactHeaderValue("x-api-key", "k-123"), "<redacted>");
  assert.equal(redactHeaderValue("X-Trace-Id", "t-1"), "t-1");
  assert.ok(isSensitiveHeader("SET-COOKIE"));
  assert.ok(!isSensitiveHeader("content-type"));
});

test("client events stable names（E1–E8）", () => {
  assert.equal(ClientEvent.RegisterOk, "E1_register_ok");
  assert.equal(ClientEvent.RegisterFailed, "E2_register_failed");
  assert.equal(ClientEvent.HeartbeatFailedBackoff, "E3_heartbeat_failed_backoff");
  assert.equal(ClientEvent.DegradedRead, "E4_degraded_read");
  assert.equal(ClientEvent.WriteFailFast, "E5_write_fail_fast");
  assert.equal(ClientEvent.ResumedRenewal, "E6_resumed_renewal");
  assert.equal(ClientEvent.AutoDeregisterTriggered, "E7_auto_deregister_triggered");
  assert.equal(ClientEvent.WatchReconnect, "E8_watch_reconnect");
});

test("clamp watch timeout（TC-09④：>300 钳制 300）", () => {
  assert.equal(clampWatchTimeout(0), 1);
  assert.equal(clampWatchTimeout(1), 1);
  assert.equal(clampWatchTimeout(30), 30);
  assert.equal(clampWatchTimeout(301), 300);
  assert.equal(clampWatchTimeout(10240), 300);
});

test("should notify（index 变化才回调）", () => {
  assert.equal(shouldNotify(false, 0, 7), true);
  assert.equal(shouldNotify(true, 7, 7), false);
  assert.equal(shouldNotify(true, 7, 8), true);
});

test("mesh url（纯函数）", () => {
  assert.equal(meshUrl("http://127.0.0.1:8100", "svc", ""), "http://127.0.0.1:8100/proxy/svc");
  assert.equal(meshUrl("http://127.0.0.1:8100/", "svc", ""), "http://127.0.0.1:8100/proxy/svc");
  assert.equal(meshUrl("http://127.0.0.1:8100", "svc", "greeting"),
      "http://127.0.0.1:8100/proxy/svc/greeting");
  assert.equal(meshUrl("http://127.0.0.1:8100", "svc", "/greeting"),
      "http://127.0.0.1:8100/proxy/svc/greeting");
  assert.equal(meshUrl("http://127.0.0.1:8100", "svc", "echo/deep"),
      "http://127.0.0.1:8100/proxy/svc/echo/deep");
});

test("deepEqual（JSON 语义相等：对象键序无关）", () => {
  assert.equal(deepEqual({a: 1, b: 2}, {b: 2, a: 1}), true);
  assert.equal(deepEqual({a: {x: [1, 2]}}, {a: {x: [1, 2]}}), true);
  assert.equal(deepEqual({a: 1}, {a: 2}), false);
  assert.equal(deepEqual({a: 1}, {a: 1, b: 2}), false);
  assert.equal(deepEqual([1, 2], [2, 1]), false);
});
