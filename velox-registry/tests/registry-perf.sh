#!/usr/bin/env bash
# velox-registry 性能专项（AC-13 / TC-38 协议，G2-6/RQ-2 定案）。
#
# 真 v0.1 基线：commit 28c9114（该提交 registry 仍为内存实现），隔离检出 +
# 独立 CARGO_TARGET_DIR，不切当前工作分支、不修改当前代码。
# 判据：注册/心跳/查询每端点 v0.2/v0.1 P99 ≤ 2 才满足 AC-13；
#       enabled=false 对照仅辅助，不得替代 v0.1 基线。
#
# 冻结测量参数（TC-38）与本脚本实现：
#   - 100 服务 × 10 实例 = 1000 实例，任意时刻 ≤1000（BUG-5 修复）：
#       稳定池 = svc-1..98 × 10 = 980 槽（只注册一次，永不注销，接受心跳）；
#       churn 池 = svc-99/100 × 10 = 20 槽（先注销后补同槽，20 对/秒）；
#       churn 期间整池瞬时 ≤1000（对内短暂 999）。稳定池不参加 churn。
#   - 心跳 200/s 均匀排程，仅打稳定池当前 id（每槽 ~4.9s 续约 ≪ TTL60s；
#       不打 churn id，杜绝「旧 id 更新」竞态 → 稳定池 0 预期 404）；
#   - 查询 100/s：services / instances?healthy=true 严格交替（各 50/s）；
#   - 注册 churn 20 对/s：同一槽位的注销→注册对始终由同一 worker 串行执行
#       （注册截止时刻=注销后半个周期），任意时刻不存在双实例槽位；
#   - 预热 ≥30s、采样 ≥60s（单调时钟足额）；每端点有效样本 ≥1000
#       （register/deregister 各 20/s×60s=1200）；
#   - 全部请求无错误（任何非 200/超时 → 本轮无效并记录）；register/deregister
#       不足 1000 时判据不满足（延长采样由调用方传参，不自动降载）。
#
# BUG-6 修复：python3 标准库驱动（本机现有能力，无新增依赖），
#   32 个持久 keep-alive 连接的 worker 线程，按「绝对截止时刻」开环排程
#   （计划时刻与版本无关，两版重放字节相同的计划文件）；计划/实际发起/
#   完成/队列延迟全部留档；结构上并发 = worker 数 = 32。
# BUG-7 修复：time.monotonic_ns 全程单调计时（curl 小数不再被 awk %d 截断）；
#   逐请求 9 列原始样本；无「计划外 GET」；预热/窗口实测时长落档；
#   基线 P99=0 时比值记「不可定义」，不以加常数等方式构造比值。
#
# 原始证据：raw/plan.tsv（两版共用的负载计划）、raw/<tag>/samples.tsv
# （逐请求 9 列）、raw/<tag>/summary.json（分端点统计/吞吐/分位数/自校验）、
# raw/<tag>/{stable,churn}.tsv（槽位-实例 id 台账）。
#
# 依赖：cargo、git、python3（≥3.8，仅标准库）、jq。运行数据写入系统临时目录。
# 用法：bash velox-registry/tests/registry-perf.sh [采样秒数（默认 60，≥60）]
set -euo pipefail

BASELINE_COMMIT="28c91140dd14a29d25dcbc270b2bb23aeb32b2f0"
VELOX_ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
SAMPLE_SECS="${1:-60}"
WARMUP_SECS=30
CLIENT_CONCURRENCY=32
SERVICES=100
INSTANCES_PER_SERVICE=10
CHURN_SERVICES=2                     # svc-99/svc-100 的 20 槽承载全部 churn
V1_PORT=18401
V2_PORT=18402

PERF_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/velox-registry-perf.XXXXXXXX")"
BASELINE_SRC="$PERF_ROOT/baseline"
V1_TARGET="$PERF_ROOT/target-v01"
V1_DATA="$PERF_ROOT/data-v01"
V2_DATA="$PERF_ROOT/data-v02"
RAW="$PERF_ROOT/raw"
mkdir -p "$RAW"

SERVER_PID=""
info() { printf '[perf] %s\n' "$*"; }
die()  { printf '[perf] ✘ %s\n' "$*" >&2; exit_with_logs 1; }
exit_with_logs() {
  [[ -n "$SERVER_PID" ]] && { kill -TERM "$SERVER_PID" 2>/dev/null || true; sleep 1; kill -9 "$SERVER_PID" 2>/dev/null || true; }
  info "原始测量记录保留在：$PERF_ROOT（plan/samples/summary + 服务日志），验收报告须引用绝对路径"
  exit "$1"
}

command -v cargo   >/dev/null || die "未找到 cargo"
command -v git     >/dev/null || die "未找到 git"
command -v python3 >/dev/null || die "未找到 python3（≥3.8，负载驱动依赖其标准库）"
command -v jq      >/dev/null || die "未找到 jq"
command -v lsof    >/dev/null || die "未找到 lsof（端口占用预检依赖）"

python3 - <<'PYCHK' || die "python3 版本过低（需 ≥3.8）"
import sys
sys.exit(0 if sys.version_info >= (3, 8) else 1)
PYCHK

# 隔离端口占用预检（同 e2e BUG-3 纪律：外来监听会使测量静默失真）
for p in "$V1_PORT" "$V2_PORT"; do
  if lsof -nP -iTCP:"$p" -sTCP:LISTEN >/dev/null 2>&1; then
    die "隔离端口 $p 已被占用（lsof 检出 LISTEN）：请先清理占用进程再运行"
  fi
done
info "端口预检通过：$V1_PORT/$V2_PORT 空闲"

[[ "$SAMPLE_SECS" =~ ^[0-9]+$ ]] || die "采样秒数必须为正整数"
(( SAMPLE_SECS >= 60 )) || die "采样窗口按冻结协议不得少于 60s（当前 $SAMPLE_SECS）"

# ─── 1. 基线隔离检出（不切当前分支，不修改当前代码） ───
info "检出真 v0.1 基线 $BASELINE_COMMIT → $BASELINE_SRC ..."
git -C "$VELOX_ROOT" cat-file -e "$BASELINE_COMMIT" || die "基线提交不存在：$BASELINE_COMMIT"
mkdir -p "$BASELINE_SRC"
git -C "$VELOX_ROOT" archive "$BASELINE_COMMIT" | tar -x -C "$BASELINE_SRC"
if [[ -f "$BASELINE_SRC/velox-registry/src/store.rs" ]]; then
  die "基线 $BASELINE_COMMIT 非内存 v0.1（存在 store.rs），协议前置不成立"
fi
if grep -q '\[persistence\]' "$BASELINE_SRC/velox-registry/config/velox-registry.toml" 2>/dev/null; then
  die "基线 $BASELINE_COMMIT 已含 [persistence]，非 v0.1"
fi
info "基线自证通过（无 store.rs、无 [persistence]）"

# ─── 2. 构建（同 release profile；基线用独立 CARGO_TARGET_DIR） ───
info "构建 v0.2（当前代码，release）..."
cargo build --release --quiet -p velox-registry
V2_BIN="$VELOX_ROOT/target/release/velox-registry"
info "构建 v0.1 基线（独立 CARGO_TARGET_DIR=$V1_TARGET）..."
CARGO_TARGET_DIR="$V1_TARGET" cargo build --release --quiet \
  --manifest-path "$BASELINE_SRC/Cargo.toml" -p velox-registry
V1_BIN="$V1_TARGET/release/velox-registry"
[[ -x "$V1_BIN" && -x "$V2_BIN" ]] || die "构建产物缺失"

# ─── 3. 负载驱动（python3 标准库；先写 driver 与计划，再由两版重放） ───
DRIVER="$PERF_ROOT/driver.py"
cat >"$DRIVER" <<'PYEOF'
#!/usr/bin/env python3
"""TC-38 负载驱动（BUG-5/6/7 修复）。

- 绝对截止时刻开环排程：计划(速率/序号/目标)与执行解耦，两版重放同一计划文件；
- python3 标准库 http.client 持久 keep-alive 连接，32 worker 线程（无 fork 开销）；
- 稳定池 980 槽（svc-1..98 ×10）+ churn 池 20 槽（svc-99/100 ×10），总 ≤1000；
- 心跳仅打稳定池当前 id；同一 churn 槽的注销→注册由同一 worker 串行执行；
- monotonic_ns 全程计时；逐请求记录 计划/发起/完成/时延/状态/错误/worker。
"""
import argparse
import http.client
import json
import os
import sys
import threading
import time
from urllib.parse import urlparse

STABLE_SERVICES = 98
PER_SERVICE = 10
STABLE_SLOTS = STABLE_SERVICES * PER_SERVICE          # 980
CHURN_SLOTS = 20                                       # svc-99/100 ×10
CHURN_RATE = 20.0                                      # 对/秒（注销、注册各 20/s）
HB_RATE = 200.0
QUERY_RATE = 100.0

def now_ns():
    return time.monotonic_ns()

class Worker:
    """一个 worker = 一条持久 keep-alive 连接 + 串行请求队列。"""
    def __init__(self, wid, host, port, records, errors):
        self.wid = wid
        self.host, self.port = host, port
        self.conn = None
        self.records = records
        self.errors = errors
        self.queue = []          # (deadline_rel_ns, kind, target)

    def _conn(self):
        if self.conn is None:
            self.conn = http.client.HTTPConnection(self.host, self.port, timeout=5)
        return self.conn

    def request(self, method, path, body=None):
        last = None
        for attempt in (0, 1):
            try:
                c = self._conn()
                headers = {"Content-Type": "application/json"} if body is not None else {}
                c.request(method, path, body=body, headers=headers)
                resp = c.getresponse()
                data = resp.read()
                return resp.status, data
            except Exception as e:            # 连接级失败：重建一次，仍失败则抛出
                last = e
                try:
                    if self.conn is not None:
                        self.conn.close()
                except Exception:
                    pass
                self.conn = None
        raise last

    @staticmethod
    def service_of(target):
        """槽位键 svc-S-I → 服务名 svc-S（实例归属服务，键的尾段是槽位号）。"""
        return "-".join(target.split("-")[:2])

    def run(self, start_ns):
        for d_rel, kind, target in self.queue:
            deadline = start_ns + d_rel
            now = now_ns()
            if deadline > now:
                time.sleep((deadline - now) / 1e9)
            send = now_ns()
            status, err, resp_body = -1, "", b""
            try:
                if kind == "heartbeat":
                    iid = stable_ids[target]
                    status, resp_body = self.request(
                        "PUT", f"/api/v1/registry/services/{self.service_of(target)}/instances/{iid}/heartbeat")
                elif kind == "services":
                    status, resp_body = self.request("GET", "/api/v1/registry/services")
                elif kind == "healthy":
                    status, resp_body = self.request(
                        "GET", f"/api/v1/registry/services/{target}/instances?healthy=true")
                elif kind == "deregister":
                    iid = churn_ids[target]
                    status, resp_body = self.request(
                        "DELETE", f"/api/v1/registry/services/{self.service_of(target)}/instances/{iid}")
                elif kind == "register":
                    parts = target.split("-")          # ["svc", "99", "3"]
                    ist = int(parts[2])
                    addr = f"10.{int(parts[1]) % 250}.99.{ist}"
                    body = json.dumps({"address": addr, "port": 7000 + ist})
                    status, resp_body = self.request(
                        "POST", f"/api/v1/registry/services/{self.service_of(target)}/instances", body=body)
                    if status == 200:
                        churn_ids[target] = json.loads(resp_body)["id"]
                else:
                    raise RuntimeError(f"unknown kind {kind}")
                if status != 200:
                    err = f"http_{status}"
            except Exception as e:
                err = f"exc:{type(e).__name__}"
            done = now_ns()
            rec = (self.wid, kind, target, d_rel / 1e6, (send - start_ns) / 1e6,
                   (done - start_ns) / 1e6, (done - send) / 1e6,
                   status if status > 0 else 0, err)
            self.records.append(rec)
            if err:
                self.errors.append(rec)

stable_ids = {}    # "svc-S-I" -> instance_id（填充后只读）
churn_ids = {}     # "svc-S-I" -> 当前实例 id（churn worker 独占写）
fill_lock = threading.Lock()

def fill_slot(host, port, svc, ist, churn, out):
    """注册一个槽位并登记 id；churn 槽地址独立段（10.x.99.p），稳定槽 10.a.b.1。"""
    if churn:
        addr = f"10.{svc % 250}.99.{ist}"
        portn = 7000 + ist
    else:
        addr = f"10.{svc % 250}.{ist % 250}.1"
        portn = 9000 + ist
    body = json.dumps({"address": addr, "port": portn})
    c = http.client.HTTPConnection(host, port, timeout=10)
    c.request("POST", f"/api/v1/registry/services/svc-{svc}/instances", body=body,
              headers={"Content-Type": "application/json"})
    r = c.getresponse()
    data = r.read()
    c.close()
    if r.status != 200:
        raise RuntimeError(f"fill {svc}-{ist} -> {r.status} {data[:200]}")
    iid = json.loads(data)["id"]
    key = f"svc-{svc}-{ist}"
    with fill_lock:
        out[key] = iid

def fill_pool(host, port, rawdir):
    threads = []
    def batch(pairs):
        for svc, ist, churn in pairs:
            fill_slot(host, port, svc, ist, churn, churn_ids if churn else stable_ids)
    jobs = []
    for svc in range(1, STABLE_SERVICES + 1):
        for ist in range(1, PER_SERVICE + 1):
            jobs.append((svc, ist, False))
    for svc in (99, 100):
        for ist in range(1, PER_SERVICE + 1):
            jobs.append((svc, ist, True))
    per = (len(jobs) + 7) // 8
    for i in range(8):
        t = threading.Thread(target=batch, args=(jobs[i * per:(i + 1) * per],))
        t.start(); threads.append(t)
    for t in threads:
        t.join()
    assert len(stable_ids) == STABLE_SLOTS and len(churn_ids) == CHURN_SLOTS
    with open(os.path.join(rawdir, "stable.tsv"), "w") as f:
        for k in sorted(stable_ids):
            f.write(f"{k}\t{stable_ids[k]}\n")
    with open(os.path.join(rawdir, "churn.tsv"), "w") as f:
        for k in sorted(churn_ids):
            f.write(f"{k}\t{churn_ids[k]}\n")

def gen_plan(sample_secs, path):
    """生成两版共用的负载计划：kind / rate / idx / target。

    截止时刻在重放侧计算：t = start + idx/rate（reg 再 +半周期 0.5/rate，
    保证同槽 注销→注册 序列由同一 worker 串行完成）。目标序列确定性循环，
    心跳按 k % 980 全覆盖稳定池（每槽 4.9s 续约）。
    条目数按 sample+0.1s 尾量生成：最后一条截止时刻 ≈ sample+0.1，
    使实测完成窗口（首条 0 至末条 done）≥ 采样标称值，满足「采样 ≥60s」。
    """
    lines = ["kind\trate\tidx\ttarget"]
    n_hb = int(HB_RATE * (sample_secs + 0.1))
    for k in range(n_hb):
        slot = k % STABLE_SLOTS
        lines.append(f"heartbeat\t{HB_RATE}\t{k}\tsvc-{slot // PER_SERVICE + 1}-{slot % PER_SERVICE + 1}")
    n_q = int(QUERY_RATE * (sample_secs + 0.1))
    for k in range(n_q):
        kind = "services" if k % 2 == 0 else "healthy"
        svc = (k // 2) % STABLE_SERVICES + 1
        lines.append(f"{kind}\t{QUERY_RATE}\t{k}\tsvc-{svc}")
    n_c = int(CHURN_RATE * (sample_secs + 0.1))
    for k in range(n_c):
        s = k % CHURN_SLOTS
        svc = 99 + s // PER_SERVICE
        ist = s % PER_SERVICE + 1
        lines.append(f"deregister\t{CHURN_RATE}\t{k}\tsvc-{svc}-{ist}")
        lines.append(f"register\t{CHURN_RATE}\t{k}\tsvc-{svc}-{ist}")
    with open(path, "w") as f:
        f.write("\n".join(lines) + "\n")
    return {"heartbeat": n_hb, "services": n_q // 2 + n_q % 2, "healthy": n_q // 2,
            "deregister": n_c, "register": n_c}

def nearest(values, q):
    if not values:
        return None
    xs = sorted(values)
    n = len(xs)
    rank = -(-n * q // 100)          # ceil(n*q/100)
    return xs[max(1, rank) - 1]

def run_phase(seconds, workers, records):
    """一个负载阶段：重放 entries（计划相对时刻），返回实测窗口。"""
    start = now_ns() + 500_000_000        # 0.5s 余量统一发车基准
    threads = []
    for w in workers:
        t = threading.Thread(target=w.run, args=(start,))
        t.start(); threads.append(t)
    end_deadline = start + int(seconds * 1e9)
    margin = 5.0
    while now_ns() < end_deadline + int(margin * 1e9):
        if all(not t.is_alive() for t in threads):
            break
        time.sleep(0.05)
    for t in threads:
        t.join(timeout=30)
    window = max((r[5] for r in records), default=0.0) / 1e3   # ms → s
    return window

def summarize(records, errors, planned, warm_actual, sample_planned, sample_actual,
              workers, rawdir):
    def rd(x):
        return round(x, 3)
    eps = {}
    for kind, (rate, cnt) in planned.items():
        rs = [r for r in records if r[1] == kind]
        ok = [r for r in rs if r[7] == 200]
        lat = [r[6] for r in ok]
        qmax = max((r[4] - r[3] for r in rs), default=0.0)
        eps[kind] = {
            "planned_count": cnt, "planned_rate": rate,
            "ok": len(ok), "err": len(rs) - len(ok),
            "rate_actual": round(len(ok) / sample_actual, 2) if sample_actual else 0.0,
            "p50_ms": rd(nearest(lat, 50)) if lat else None,
            "p99_ms": rd(nearest(lat, 99)) if lat else None,
            "max_queue_ms": rd(qmax),
        }
    summary = {
        "workers": workers,
        "warmup_planned_s": WARM, "warmup_actual_s": rd(warm_actual),
        "sample_planned_s": sample_planned, "window_actual_s": rd(sample_actual),
        "scheduled": sum(c for _, c in planned.values()), "recorded": len(records),
        "dropped": sum(c for _, c in planned.values()) - len(records),
        "errors_total": len(errors),
        "endpoints": eps,
        "ok": (sum(c for _, c in planned.values()) == len(records)) and len(errors) == 0,
    }
    with open(os.path.join(rawdir, "summary.json"), "w") as f:
        json.dump(summary, f, ensure_ascii=False, indent=1)
    return summary

WARM = 30.0

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--mode", choices=["plan", "run"], required=True)
    ap.add_argument("--url", default="http://127.0.0.1:18401")
    ap.add_argument("--rawdir", default="raw")
    ap.add_argument("--plan", default="plan.tsv")
    ap.add_argument("--warmup", type=float, default=30.0)
    ap.add_argument("--sample", type=float, default=60.0)
    ap.add_argument("--workers", type=int, default=32)
    a = ap.parse_args()
    global WARM
    WARM = a.warmup
    host, port = urlparse(a.url).hostname, urlparse(a.url).port

    if a.mode == "plan":
        cnt = gen_plan(a.sample, a.plan)
        print(json.dumps(cnt))
        return 0

    os.makedirs(a.rawdir, exist_ok=True)
    records, errors = [], []
    info = lambda m: print(f"[driver] {m}", flush=True)

    info("填充 1000 槽（980 稳定 + 20 churn）...")
    fill_pool(host, port, a.rawdir)
    info(f"填充完成：stable={len(stable_ids)} churn={len(churn_ids)}")

    # 解析计划 → (deadline_rel_ns, kind, target)，并分配 worker：
    # churn 对（同槽 dereg+reg 全部 idx）固定给 worker = slot_global % n_workers；
    # 其余按 deadline 序 round-robin。worker 队列内按截止时刻排序（串行执行）。
    entries = []
    slot_worker = {}
    rr = 0
    with open(a.plan) as f:
        next(f)
        for line in f:
            kind, rate, idx, target = line.rstrip("\n").split("\t")
            rate, idx = float(rate), int(idx)
            off = 0.5 / rate if kind == "register" else 0.0
            d_rel = int((idx / rate + off) * 1e9)
            e = (d_rel, kind, target)
            if kind in ("deregister", "register"):
                s = int(target.split("-")[1]) - 99
                ist = int(target.split("-")[2]) - 1
                gslot = s * PER_SERVICE + ist
                if gslot not in slot_worker:
                    slot_worker[gslot] = gslot % a.workers
                entries.append((slot_worker[gslot], e))
            else:
                entries.append((rr % a.workers, e))
                rr += 1
    queues = [[] for _ in range(a.workers)]
    for wid, e in entries:
        queues[wid].append(e)
    workers = []
    for wid in range(a.workers):
        w = Worker(wid, host, port, records, errors)
        w.queue = queues[wid]                 # 挂载该 worker 的计划条目
        w.queue.sort(key=lambda x: x[0])      # 截止时刻升序（串行执行）
        workers.append(w)
    info(f"计划解析：entries={len(entries)} workers={a.workers}")

    warm_rec = []
    warm_err = []
    # 预热：独立 records 容器（不计入采样证据），同样足额单调窗口
    warm_workers = []
    for wid in range(a.workers):
        w = Worker(wid, host, port, warm_rec, warm_err)
        w.queue = workers[wid].queue
        warm_workers.append(w)
    # 注意：预热与采样共用同一计划（同速率同目标序列），预热后池状态延续到采样
    warm_start = now_ns() + 500_000_000
    wthreads = []
    for w in warm_workers:
        t = threading.Thread(target=w.run, args=(warm_start,))
        t.start(); wthreads.append(t)
    warm_end = warm_start + int(a.warmup * 1e9)
    margin = 5.0
    while now_ns() < warm_end + int(margin * 1e9):
        if all(not t.is_alive() for t in wthreads):
            break
        time.sleep(0.05)
    for t in wthreads:
        t.join(timeout=30)
    warm_actual = a.warmup if len(warm_rec) == 0 else max(r[5] for r in warm_rec) / 1e3
    info(f"预热完成：requests={len(warm_rec)} err={len(warm_err)} actual={warm_actual:.3f}s")
    if warm_err:
        info("预热阶段存在错误（计入自校验，不并入采样样本）")

    sample_actual = run_phase(a.sample, workers, records)
    info(f"采样完成：requests={len(records)} err={len(errors)} window={sample_actual:.3f}s")

    counts = {"heartbeat": 0, "services": 0, "healthy": 0, "deregister": 0, "register": 0}
    with open(a.plan) as f:
        next(f)
        for line in f:
            counts[line.split("\t")[0]] += 1
    planned = {"heartbeat": (HB_RATE, counts["heartbeat"]),
               "services": (QUERY_RATE / 2, counts["services"]),
               "healthy": (QUERY_RATE / 2, counts["healthy"]),
               "deregister": (CHURN_RATE, counts["deregister"]),
               "register": (CHURN_RATE, counts["register"])}

    with open(os.path.join(a.rawdir, "samples.tsv"), "w") as f:
        f.write("worker\tendpoint\ttarget\tplan_ms\tsend_ms\tdone_ms\tlatency_ms\tstatus\terr\n")
        for r in sorted(records, key=lambda x: x[4]):
            f.write("\t".join(str(x) for x in r) + "\n")

    s = summarize(records, errors, planned, warm_actual, a.sample, sample_actual,
                  a.workers, a.rawdir)
    print(json.dumps(s))
    return 0 if s["ok"] else 1

if __name__ == "__main__":
    sys.exit(main())
PYEOF

# 生成两版共用的负载计划（同参数 → 字节相同 → 计划完全一致）
info "生成负载计划（warmup=${WARMUP_SECS}s sample=${SAMPLE_SECS}s workers=${CLIENT_CONCURRENCY}）..."
PLAN="$RAW/plan.tsv"
PLAN_COUNTS="$(python3 "$DRIVER" --mode plan --plan "$PLAN" --sample "$SAMPLE_SECS")"
info "计划端点条数：$PLAN_COUNTS"

start_server() { # $1 bin $2 port $3 data_dir $4 日志名 → 回显 pid
  local bin=$1 port=$2 data=$3
  local log="$PERF_ROOT/$4.log"
  VELOX_REGISTRY__SERVER__ADDR="127.0.0.1:$port" \
  VELOX_REGISTRY__REGISTRY__HEARTBEAT_TTL_SECS=60 \
  VELOX_REGISTRY__REGISTRY__SWEEP_INTERVAL_SECS=5 \
  VELOX_REGISTRY__PERSISTENCE__ENABLED=true \
  VELOX_REGISTRY__PERSISTENCE__DATA_DIR="$data" \
  VELOX_REGISTRY__PERSISTENCE__FLUSH_INTERVAL_SECS=5 \
  VELOX_REGISTRY__LOG__DIR="$PERF_ROOT/logs-$4" \
  nohup "$bin" >>"$log" 2>&1 &
  echo $!
}

wait_ready() { # $1 url
  local deadline=$((SECONDS + 20))
  while (( SECONDS < deadline )); do
    curl -fsS -m 2 "$1/healthz" >/dev/null 2>&1 && return 0
    sleep 0.2
  done
  return 1
}

run_version() { # $1 bin $2 port $3 data_dir $4 tag
  local bin=$1 port=$2 data=$3 tag=$4
  local url="http://127.0.0.1:$port"
  local rawdir="$RAW/$tag"
  info "═══ $tag 启动（$url，persistence enabled）═══"
  SERVER_PID=$(start_server "$bin" "$port" "$data" "$tag")
  wait_ready "$url" || { info "$tag 未就绪，日志：$PERF_ROOT/$tag.log"; exit_with_logs 1; }
  info "$tag 预热 ${WARMUP_SECS}s + 采样 ${SAMPLE_SECS}s（重放统一计划）..."
  set +e
  python3 "$DRIVER" --mode run --url "$url" --rawdir "$rawdir" --plan "$PLAN" \
    --warmup "$WARMUP_SECS" --sample "$SAMPLE_SECS" --workers "$CLIENT_CONCURRENCY" \
    >"$rawdir.driver.log" 2>&1
  local drc=$?
  set -e
  if [[ $drc -ne 0 ]]; then
    info "$tag 驱动自校验未通过（rc=$drc）：存在错误/丢任务，详见 $rawdir.driver.log 与 summary.json"
  fi
  info "$tag 摘要："
  jq . "$rawdir/summary.json"
  kill -TERM "$SERVER_PID" 2>/dev/null || true
  sleep 1
  kill -9 "$SERVER_PID" 2>/dev/null || true
  SERVER_PID=""
}

# ─── 4. 双版本执行（同机、同 release profile、同一负载计划与客户端） ───
run_version "$V1_BIN" "$V1_PORT" "$V1_DATA" "v01"
run_version "$V2_BIN" "$V2_PORT" "$V2_DATA" "v02"

# ─── 5. 判定（冻结协议：无错误、规模/预热/窗口合规、样本≥1000、nearest-rank P99 每端点 ≤2） ───
info "═══ AC-13 判定（TC-38：每端点 v0.2/v0.1 P99 ≤ 2；基线 P99=0 → 比值不可定义）═══"
pass="yes"
invalid=""
for tag in v01 v02; do
  w=$(jq -r '.warmup_actual_s' "$RAW/$tag/summary.json")
  win=$(jq -r '.window_actual_s' "$RAW/$tag/summary.json")
  dropped=$(jq -r '.dropped' "$RAW/$tag/summary.json")
  errs=$(jq -r '.errors_total' "$RAW/$tag/summary.json")
  if (( $(echo "$w < $WARMUP_SECS" | bc -l) )); then invalid+=" $tag:预热${w}s<${WARMUP_SECS}s"; fi
  if (( $(echo "$win < $SAMPLE_SECS" | bc -l) )); then invalid+=" $tag:窗口${win}s<${SAMPLE_SECS}s"; fi
  if (( dropped != 0 )); then invalid+=" $tag:丢任务${dropped}"; fi
  if (( errs != 0 )); then invalid+=" $tag:请求错误${errs}"; fi
done
if [[ -n "$invalid" ]]; then
  info "协议前置不成立：$invalid → 本轮无效（AC-13 无法验证）"
  pass="no"
fi
if (( $(jq -r '.endpoints.register.ok' "$RAW/v01/summary.json") < 1000 )) || \
   (( $(jq -r '.endpoints.deregister.ok' "$RAW/v01/summary.json") < 1000 )) || \
   (( $(jq -r '.endpoints.register.ok' "$RAW/v02/summary.json") < 1000 )) || \
   (( $(jq -r '.endpoints.deregister.ok' "$RAW/v02/summary.json") < 1000 )); then
  info "register/deregister 有效样本 <1000 → 判据不满足（需延长采样）"
  pass="no"
fi

header="endpoint\tv1_ok\tv1_err\tv1_p50\tv1_p99\tv2_ok\tv2_err\tv2_p50\tv2_p99\tratio\tmax_queue_ms_v2"
printf '%b\n' "$header"
for ep in heartbeat services healthy register deregister; do
  v1=$(jq -r --arg ep "$ep" '.endpoints[$ep]' "$RAW/v01/summary.json")
  v2=$(jq -r --arg ep "$ep" '.endpoints[$ep]' "$RAW/v02/summary.json")
  p1=$(jq -r '.p99_ms // -1' <<<"$v1"); p2=$(jq -r '.p99_ms // -1' <<<"$v2")
  q2=$(jq -r '.max_queue_ms' <<<"$v2")
  ratio="UNDEF(base0)"
  if (( $(echo "$p1 > 0" | bc -l) )); then
    ratio=$(awk -v a="$p2" -v b="$p1" 'BEGIN{printf "%.3f", a / b}')
    if awk -v r="$ratio" 'BEGIN{exit !(r <= 2)}'; then
      info "$ep：v0.1 P99=${p1}ms，v0.2 P99=${p2}ms，比值=$ratio → 满足"
    else
      info "$ep：v0.1 P99=${p1}ms，v0.2 P99=${p2}ms，比值=$ratio → 超出（交 TA/GATE3 裁决，不静默通过）"
      pass="no"
    fi
  else
    info "$ep：基线 P99=${p1}ms → 比值不可定义（协议：不得加常数构造），本端点无法验证"
    pass="no"
  fi
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$ep" \
    "$(jq -r '.ok' <<<"$v1")" "$(jq -r '.err' <<<"$v1")" \
    "$(jq -r '.p50_ms' <<<"$v1")" "$p1" \
    "$(jq -r '.ok' <<<"$v2")" "$(jq -r '.err' <<<"$v2")" \
    "$(jq -r '.p50_ms' <<<"$v2")" "$p2" "$ratio" "$q2"
done

if [[ "$pass" == "yes" ]]; then
  info "════════ AC-13 性能专项 PASS（无错误、计划合规、样本充足、每端点比值 ≤2）════════"
  exit 0
fi
info "════════ AC-13 判据未全部满足（诚实记录；正式判定由 TA/GATE3 依冻结协议裁决）════════"
exit_with_logs 1
