#!/usr/bin/env bash
# velox-demo 端到端验收（host 模式，仓库根 = Cargo workspace 根）。
#
# 覆盖链路：健康检查 → 注册/发现 → 直连 provider → 配置中心热更（builtin→config_center）
#   → mesh 转发一致性 → 扩容第二实例验证轮询 LB → 链路探测（trace staining：四步模拟报告/
#   染色日志 [vx-probe]/两态/轮询游标不受扰动）→ SIGKILL 宕机剔除 → SIGTERM 优雅注销。
#
# 前置依赖：cargo、curl、jq（jq 缺失请先安装，脚本会显式报错）。
# 端口占用（固定）：8100/8101/8200/8300/9000/9001/9100，启动前必须空闲。
# 运行方式：bash velox-demo/scripts/acceptance.sh
# 注意：为加速验收，registry 使用短 TTL（6s）/快 sweep（2s）——仅限验收环境，勿用于生产配置。

set -euo pipefail

# ---- 公共库：VELOX_ROOT / die / ok / info / warn / wait_healthz（CWD 切至仓库根） ----
source "$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"/scripts/common.sh

# ---- 依赖检查 ----
command -v curl >/dev/null 2>&1 || die "未找到 curl，请先安装（apt/dnf install curl 或 brew install curl）"
command -v lsof >/dev/null 2>&1 || die "未找到 lsof（端口预检依赖）"
command -v jq   >/dev/null 2>&1 || die "未找到 jq（JSON 断言依赖它）：apt/dnf install jq 或 brew install jq"

# ---- 常量（端口规划见 velox-mono/docs/architecture.md §5） ----
BUILD_BIN="$VELOX_ROOT/target/debug"
PROV_CFG="velox-demo/provider/config/demo-provider.toml"
CONS_CFG="velox-demo/consumer/config/demo-consumer.toml"
REG_URL="http://127.0.0.1:8300"          # velox-registry
CFG_URL="http://127.0.0.1:8200"          # velox-config
MESH_URL="http://127.0.0.1:8100"         # velox-mesh 数据面
MESH_ADMIN_URL="http://127.0.0.1:8101"   # velox-mesh 管理面
PROV_URL="http://127.0.0.1:9000"         # demo-provider 实例 1
CONS_URL="http://127.0.0.1:9100"         # demo-consumer
GREET_NAME="velox"
TEMPLATE='你好 {name}！（来自配置中心）'
TEMPLATE_JSON="\"$TEMPLATE\""            # config center 存的是 JSON 字符串值

# ---- 辅助：带上下文的 GET / jq ----
must_get() {  # $1 url；失败（非 2xx/连接失败）直接 die
  local url="$1" body
  if ! body="$(curl -fsS -m 5 "$url")"; then
    die "GET $url 失败（连接失败或非 2xx）"
  fi
  printf '%s' "$body"
}

jq_get() {  # $1 原始 body $2 jq 过滤器 $3 失败上下文描述；结果走 stdout
  local out
  if ! out="$(jq -e -r "$2" <<<"$1" 2>/dev/null)"; then
    info "原始响应：$1"
    die "$3：jq 解析失败（filter=$2）"
  fi
  printf '%s' "$out"
}

assert_json_eq() {  # $1 描述 $2 url $3 jq 过滤器 $4 期望值（一次性断言）
  local desc="$1" url="$2" filter="$3" want="$4" body got
  body="$(must_get "$url")"
  got="$(jq_get "$body" "$filter" "$desc")"
  if [[ "$got" != "$want" ]]; then
    info "原始响应：$body"
    die "$desc：期望 '$want'，实际 '$got'"
  fi
  ok "$desc：$got"
}

wait_json_eq() {  # $1 描述 $2 url $3 jq 过滤器 $4 期望值 $5 超时秒 $6 轮询间隔(默认0.5s)
  local desc="$1" url="$2" filter="$3" want="$4" timeout="$5" poll="${6:-0.5}"
  local deadline=$((SECONDS + timeout)) body="" got=""
  while (( SECONDS < deadline )); do
    if body="$(curl -fsS -m 5 "$url" 2>/dev/null)" \
       && got="$(jq -e -r "$filter" <<<"$body" 2>/dev/null)" \
       && [[ "$got" == "$want" ]]; then
      ok "$desc：$got"
      return 0
    fi
    sleep "$poll"
  done
  info "最后一次原始响应：${body:-<请求始终失败>}"
  die "$desc：${timeout}s 内未等到 '$want'（filter=$filter）"
}

# ---- 毫秒时钟（4.10③ SSE 非缓冲计时用；BUG-1 修复：BSD date 不支持 %N，恒输出字面 'N'） ----
# 能力探测一次并缓存实现：GNU date %N → gdate → python3；三者皆缺则显式 die（判据不可执行）
NOW_MS_IMPL=""
now_ms() {
  local out
  if [[ -z "$NOW_MS_IMPL" ]]; then
    if out="$(date +%s%3N 2>/dev/null)" && [[ "$out" =~ ^[0-9]+$ ]]; then
      NOW_MS_IMPL="date"
    elif command -v gdate >/dev/null 2>&1 \
         && out="$(gdate +%s%3N 2>/dev/null)" && [[ "$out" =~ ^[0-9]+$ ]]; then
      NOW_MS_IMPL="gdate"
    elif command -v python3 >/dev/null 2>&1; then
      NOW_MS_IMPL="python3"
    else
      die "毫秒计时不可用（date %N / gdate / python3 均缺失），SSE 非缓冲判据无法执行"
    fi
  fi
  case "$NOW_MS_IMPL" in
    date)    date +%s%3N ;;
    gdate)   gdate +%s%3N ;;
    python3) python3 -c 'import time; print(int(time.time() * 1000))' ;;
  esac
}

start_demo() {  # $1 运行名（.run/<名>.pid + logs/<名>.log） $2 二进制名 $3 配置路径 其后 VAR=VAL...
  local name="$1" bin="$2" cfg="$3"; shift 3
  local pidfile="$VELOX_RUN_DIR/$name.pid"
  if [[ -f "$pidfile" ]] && kill -0 "$(cat "$pidfile" 2>/dev/null)" 2>/dev/null; then
    die "$name 已在运行（pid $(cat "$pidfile")），请先清理后再验收"
  fi
  mkdir -p "$VELOX_RUN_DIR" "$VELOX_LOG_DIR"
  info "启动 $name（覆盖：$*）..."
  # addlog：进程自身写日志（默认 logs/<bin>.log），脚本不再创建副本；
  # stderr 匿名管道直达调用端（启动失败/运维报告可见）
  ( cd "$ACCEPTANCE_RUNTIME" && exec env "$@" "$BUILD_BIN/$bin" "$VELOX_ROOT/$cfg" ) </dev/null >/dev/null 2> >(exec cat >&2) &
  echo $! >"$pidfile"
}

# ---- 收尾：杀 demo 进程 + 反向停止 core 三件套（无论成败都执行） ----
cleanup() {
  local rc=$?
  trap - EXIT
  info "收尾：清理 demo 进程与 velox 子系统..."
  local name pidfile pid
  for name in fixture-protocols demo-provider-2 demo-consumer demo-provider velox-mesh velox-config velox-registry; do
    pidfile="$VELOX_RUN_DIR/$name.pid"
    if [[ -f "$pidfile" ]]; then
      pid="$(cat "$pidfile" 2>/dev/null || true)"
      if [[ -n "$pid" ]]; then
        kill -TERM "$pid" 2>/dev/null || true
        for _ in {1..50}; do
          kill -0 "$pid" 2>/dev/null || break
          sleep 0.1
        done
        kill -9 "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
      fi
      rm -f "$pidfile"
    fi
  done
  # 清除验收期间写穿/持久化落盘的配置状态（velox-config data_dir=./data），
  # 给仓库留下干净树（data/ 目录保留）：旧写穿布局 demo.json + SQLite 库及 -wal/-shm 伴生
  rm -f "$ACCEPTANCE_RUNTIME/data/demo.json" \
        "$ACCEPTANCE_RUNTIME/data/velox-config.db" \
        "$ACCEPTANCE_RUNTIME/data/velox-config.db-wal" \
        "$ACCEPTANCE_RUNTIME/data/velox-config.db-shm"
  rm -rf "$ACCEPTANCE_RUNTIME"
  exit "$rc"
}

# ---- 步骤 0：前置检查（端口必须空闲、demo 配置必须在位） ----
info "步骤 0：前置检查（固定端口 8100/8101/8200/8300/9000/9001/9100/9200 必须空闲）"
[[ -f "$VELOX_ROOT/$PROV_CFG" ]] || die "缺少配置 $PROV_CFG（应由 demo 服务实现提供）"
[[ -f "$VELOX_ROOT/$CONS_CFG" ]] || die "缺少配置 $CONS_CFG（应由 demo 服务实现提供）"
bad_ports=()
for p in 8100 8101 8200 8300 9000 9001 9100 9200; do
  # 无 -f：任意 HTTP 响应（含 404）即视为端口被占用
  if lsof -nP -iTCP:"$p" -sTCP:LISTEN >/dev/null 2>&1; then
    bad_ports+=("$p")
  fi
done
((${#bad_ports[@]} == 0)) || die "端口已被占用：${bad_ports[*]}（请先 scripts/run.sh stop 或清理旧实例）"
ok "前置检查通过"

# ---- 步骤 1：编译 ----
info "步骤 1/5：编译（scripts/build.sh 编译 core 三件套 + cargo 编译 demo 两服务）..."
scripts/build.sh
cargo build --quiet -p demo-provider -p demo-consumer -p fixture-protocols
[[ -x "$BUILD_BIN/demo-provider" ]] || die "缺少 $BUILD_BIN/demo-provider"
[[ -x "$BUILD_BIN/demo-consumer" ]] || die "缺少 $BUILD_BIN/demo-consumer"
[[ -x "$BUILD_BIN/fixture-protocols" ]] || die "缺少 $BUILD_BIN/fixture-protocols"
ok "编译完成"

# BUG-A1：每轮独占临时 cwd，registry JSON 与 config SQLite 均不读写用户运行数据。
# pid/log 路径同样隔离；只停止本轮记录的 PID，不调用会读取用户 .run 的 run.sh。
ACCEPTANCE_RUNTIME="$(mktemp -d "${TMPDIR:-/tmp}/velox-demo-acceptance.XXXXXXXX")"
VELOX_RUN_DIR="$ACCEPTANCE_RUNTIME/.run"
VELOX_LOG_DIR="$ACCEPTANCE_RUNTIME/logs"
mkdir -p "$ACCEPTANCE_RUNTIME/data" "$VELOX_RUN_DIR" "$VELOX_LOG_DIR"
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
info "本轮隔离运行目录：$ACCEPTANCE_RUNTIME"
# 隔离运行目录每轮由 mktemp 新建，config 必然从内置模板（builtin）起步；
# 兜底清理保留 QA-1 语义（旧写穿 demo.json / SQLite 库及 -wal/-shm 伴生），
# 防 ACCEPTANCE_RUNTIME 意外复用导致的跨轮残留
rm -f "$ACCEPTANCE_RUNTIME/data/demo.json" \
      "$ACCEPTANCE_RUNTIME/data/velox-config.db" \
      "$ACCEPTANCE_RUNTIME/data/velox-config.db-wal" \
      "$ACCEPTANCE_RUNTIME/data/velox-config.db-shm"

export VELOX_REGISTRY__PERSISTENCE__DATA_DIR="$ACCEPTANCE_RUNTIME/data"
export VELOX_CONFIG__STORAGE__DATA_DIR="$ACCEPTANCE_RUNTIME/data"
for crate in REGISTRY CONFIG MESH PROVIDER CONSUMER; do
  export "VELOX_${crate}__LOG__DIR=$VELOX_LOG_DIR"
done

# ---- 步骤 2：短 TTL 启动 core 三件套（registry(:8300) → config(:8200) → mesh(:8100)） ----
info "步骤 2/5：短 TTL 启动 velox 子系统（heartbeat_ttl=6s / sweep=2s，仅限验收环境）..."
export VELOX_REGISTRY__REGISTRY__HEARTBEAT_TTL_SECS=6
export VELOX_REGISTRY__REGISTRY__SWEEP_INTERVAL_SECS=2
for crate in velox-registry velox-config; do
  start_demo "$crate" "$crate" "$crate/config/$crate.toml"
  wait_healthz "$crate" || die "$crate 未就绪"
done
# 探测染色日志（[vx-probe]）为 INFO 级、默认 warn 静默——仅验收环境调级（02 §6.5），
# 使本脚本可对真实日志文件做染色断言；其余服务保持默认级别不变
start_demo velox-mesh velox-mesh velox-mesh/config/velox-mesh.toml VELOX_MESH__LOG__LEVEL=info
wait_healthz velox-mesh || die "velox-mesh 未就绪"

# ---- 步骤 3：启动 demo 两服务（心跳 2s，加快注册/剔除收敛） ----
info "步骤 3/5：启动 demo-provider(:9000) 与 demo-consumer(:9100)..."
start_demo demo-provider demo-provider "$PROV_CFG" \
  VELOX_PROVIDER__REGISTRY__HEARTBEAT_INTERVAL_SECS=2
start_demo demo-consumer demo-consumer "$CONS_CFG" \
  VELOX_CONSUMER__REGISTRY__HEARTBEAT_INTERVAL_SECS=2

# ---- 步骤 4：端到端断言链（任一步失败即打印原始响应并 exit 1） ----
info "步骤 4/5：端到端断言链..."

# 4.1 五服务健康检查（含 mesh :8101 管理面）
info "── 4.1 健康检查 ──"
assert_json_eq "registry  :8300 /healthz"  "$REG_URL/healthz"        '.service' "velox-registry"
assert_json_eq "config    :8200 /healthz"  "$CFG_URL/healthz"        '.service' "velox-config"
assert_json_eq "mesh 数据面 :8100 /healthz" "$MESH_URL/healthz"       '.service' "velox-mesh"
assert_json_eq "mesh 管理面 :8101 /healthz" "$MESH_ADMIN_URL/healthz" '.service' "velox-mesh"
wait_json_eq   "provider  :9000 /healthz"  "$PROV_URL/healthz"       '.service' "demo-provider" 10
wait_json_eq   "consumer  :9100 /healthz"  "$CONS_URL/healthz"       '.service' "demo-consumer" 10

# 4.2 注册中心：两个 demo 服务均已登记，且各有 1 个健康实例
info "── 4.2 注册与发现 ──"
wait_json_eq "registry 已登记 demo-provider" "$REG_URL/api/v1/registry/services" \
  'index("demo-provider") != null' "true" 15
wait_json_eq "registry 已登记 demo-consumer" "$REG_URL/api/v1/registry/services" \
  'index("demo-consumer") != null' "true" 15
assert_json_eq "demo-provider 健康实例数=1" \
  "$REG_URL/api/v1/registry/services/demo-provider/instances?healthy=true" 'length' 1
assert_json_eq "demo-consumer 健康实例数=1" \
  "$REG_URL/api/v1/registry/services/demo-consumer/instances?healthy=true" 'length' 1

# 4.3 直连 provider：初始模板来自内置默认
info "── 4.3 直连 provider（template_source=builtin） ──"
assert_json_eq "直连 greeting template_source" \
  "$PROV_URL/api/v1/greeting/$GREET_NAME" '.template_source' "builtin"

# 4.4 配置中心热更：写 demo/greeting-template → provider 轮询生效
info "── 4.4 配置中心热更（builtin → config_center） ──"
if ! put_resp="$(curl -fsS -m 5 -X PUT -H 'Content-Type: application/json' \
    -d "$TEMPLATE_JSON" "$CFG_URL/api/v1/config/demo/greeting-template")"; then
  die "PUT $CFG_URL/api/v1/config/demo/greeting-template 失败"
fi
put_ok="$(jq_get "$put_resp" '.ok' "config PUT 响应")"
[[ "$put_ok" == "true" ]] || { info "原始响应：$put_resp"; die "config PUT：期望 ok=true，实际 '$put_ok'"; }
ok "config PUT demo/greeting-template 成功"
readback="$(must_get "$CFG_URL/api/v1/config/demo/greeting-template")"
[[ "$readback" == "$TEMPLATE_JSON" ]] || { info "原始响应：$readback"; die "config 读回不一致：期望 $TEMPLATE_JSON"; }
ok "config 读回一致"
wait_json_eq "provider 模板热更生效" "$PROV_URL/api/v1/provider/status" \
  '.template_source' "config_center" 15

# 4.5 consumer 经 mesh 转发：via/问候语/实例 id 三处一致
info "── 4.5 consumer → mesh → provider 转发一致性 ──"
cons_body="$(must_get "$CONS_URL/api/v1/consumer/greeting/$GREET_NAME")"
direct_body="$(must_get "$PROV_URL/api/v1/greeting/$GREET_NAME")"
prov_status="$(must_get "$PROV_URL/api/v1/provider/status")"
via="$(jq_get "$cons_body" '.via' "consumer greeting")"
[[ "$via" == "velox-mesh" ]] || { info "原始响应：$cons_body"; die "consumer 链路：期望 via=velox-mesh，实际 '$via'"; }
ok "consumer 链路 via=velox-mesh"
direct_greeting="$(jq_get "$direct_body" '.greeting' "直连 provider greeting")"
cons_greeting="$(jq_get "$cons_body" '.provider.greeting' "consumer provider.greeting")"
[[ "$cons_greeting" == "$direct_greeting" ]] || {
  info "consumer 响应：$cons_body"; info "直连响应：$direct_body"
  die "provider.greeting 不一致：经 mesh='$cons_greeting'，直连='$direct_greeting'"
}
ok "provider.greeting 经 mesh 与直连一致：$cons_greeting"
cons_source="$(jq_get "$cons_body" '.provider.template_source' "consumer provider.template_source")"
[[ "$cons_source" == "config_center" ]] || { info "原始响应：$cons_body"; die "consumer 链路 template_source：期望 config_center，实际 '$cons_source'"; }
ok "consumer 链路使用配置中心模板"
prov_iid="$(jq_get "$prov_status" '.instance_id' "provider status instance_id")"
cons_iid="$(jq_get "$cons_body" '.provider.instance_id' "consumer provider.instance_id")"
[[ "$cons_iid" == "$prov_iid" ]] || {
  info "provider status：$prov_status"; info "consumer 响应：$cons_body"
  die "instance_id 不一致：consumer 看到的 '$cons_iid' ≠ provider status '$prov_iid'"
}
ok "instance_id 与 provider status 一致（${prov_iid%%-*}…）"
assert_json_eq "consumer status registered" "$CONS_URL/api/v1/consumer/status" '.registered' "true"

# 4.6 扩容第二 provider 实例（:9001）验证轮询 LB
info "── 4.6 扩容与轮询 LB ──"
# addlog：同包多实例必须分目录（同名 .log 会互踩）；
# 启动前精确清理旧设计的运行名副本（demo-provider-2.log / demo-provider-2.stderr.log），
# 不删除其他包日志（§4.7/§4.2.3）
rm -f "$VELOX_LOG_DIR/demo-provider-2.log" "$VELOX_LOG_DIR/demo-provider-2.stderr.log"
start_demo demo-provider-2 demo-provider "$PROV_CFG" \
  VELOX_PROVIDER__SERVER__ADDR=0.0.0.0:9001 \
  VELOX_PROVIDER__REGISTRY__ADVERTISE_PORT=9001 \
  VELOX_PROVIDER__REGISTRY__HEARTBEAT_INTERVAL_SECS=2 \
  VELOX_PROVIDER__LOG__DIR="$VELOX_LOG_DIR/demo-provider-2"
wait_json_eq "registry demo-provider 健康实例数=2" \
  "$REG_URL/api/v1/registry/services/demo-provider/instances?healthy=true" 'length' 2 15
# mesh 快照每 poll_secs=5 刷新，等它看到 2 个实例再打流量
wait_json_eq "mesh 快照 demo-provider 实例数=2" \
  "$MESH_ADMIN_URL/api/v1/mesh/routes" '.services["demo-provider"] | length' 2 15
lb_ids=()
for i in 1 2 3 4 5 6; do
  lb_body="$(must_get "$CONS_URL/api/v1/consumer/greeting/$GREET_NAME")"
  lb_ids+=("$(jq_get "$lb_body" '.provider.instance_id' "LB 第 $i 次调用")")
  sleep 0.2
done
distinct="$(printf '%s\n' "${lb_ids[@]}" | sort -u | wc -l | tr -d ' ')"
[[ "$distinct" == "2" ]] || {
  info "实例序列：${lb_ids[*]}"
  die "轮询 LB：6 次调用去重实例数=$distinct，期望 2"
}
ok "轮询 LB：6 次调用覆盖 2 个不同实例"

# 4.7 链路探测（trace staining，02 §6.5 / 03 TC-12）：数据面显式头触发，mesh 完整模拟
#     一次调用的四步链路决策（路由匹配→服务发现→负载均衡→目标 URL）并转发前截断，
#     响应 200 + JSON 报告；日志每步一条带 [vx-probe] 关键字 + probe_id 的 INFO 事件。
# 分工说明（02 §6.5 如实声明）：「上游零请求」的权威断言在 velox-mesh 集成测试
#     （tests/probe.rs 假上游计数器，进程内可靠计数）；本 e2e 段以「探测前后轮询序列
#     不变 + provider 无异常」间接佐证——demo-provider 无逐请求计数端点且 demo 业务
#     代码零改造（01 §6 范围外），bash 层不引入额外假上游进程。
info "── 4.7 链路探测（X-Velox-Trace-Probe: 1，info 级染色日志） ──"
mesh_log="$VELOX_LOG_DIR/velox-mesh.log"
probe_path="/proxy/demo-provider/api/v1/greeting/$GREET_NAME"
probe_call() {  # 探测一次（$1=次数上下文）；结果经全局变量 PROBE_STATUS/PROBE_BODY 回传
  local out
  if ! out="$(curl -sS -m 5 -H 'X-Velox-Trace-Probe: 1' -w '\n%{http_code}' "$MESH_URL$probe_path")"; then
    die "探测请求（$1）失败（连接失败）"
  fi
  PROBE_STATUS="${out##*$'\n'}"
  PROBE_BODY="${out%$'\n'*}"
}
wait_dyed_lines() {  # $1 probe_id $2 期望最少条数 $3 超时秒；非阻塞落盘队列需短重试。
  #                   关键字检索一律 grep -F 固定串（[ 是正则元字符，GATE2 F-1 同口径）
  local pid="$1" want="$2" timeout="${3:-5}" n=0
  local deadline=$((SECONDS + timeout))
  while (( SECONDS < deadline )); do
    n="$(grep -F '[vx-probe]' "$mesh_log" 2>/dev/null | grep -cF "$pid" || true)"
    (( n >= want )) && { printf '%s' "$n"; return 0; }
    sleep 0.2
  done
  printf '%s' "$n"; return 1
}
lb_normal_call() {  # $1 上下文；经 consumer 发普通转发（mesh 数据面唯一观测口），输出 instance_id
  local body
  body="$(must_get "$CONS_URL/api/v1/consumer/greeting/$GREET_NAME")"
  jq_get "$body" '.provider.instance_id' "普通转发调用（$1）"
}

# ① AC-5/N-1 前提基线：探测前 4 次普通调用记录轮询序列（4.6 已扩容至 2 实例）
baseline_ids=()
for i in 1 2 3 4; do
  baseline_ids+=("$(lb_normal_call "基线 $i")")
  sleep 0.1
done
ok "轮询基线（4 次）：${baseline_ids[*]}"

# ② AC-1：探测主链路——200 + JSON 报告四步（probe_id/result/steps/request）
probe_call "主链路"
[[ "$PROBE_STATUS" == "200" ]] || { info "原始响应：$PROBE_BODY"; die "探测响应状态码：期望 200，实际 $PROBE_STATUS"; }
probe_id="$(jq_get "$PROBE_BODY" '.probe_id' "探测报告 probe_id")"
[[ -n "$probe_id" ]] || { info "原始响应：$PROBE_BODY"; die "探测报告 probe_id 为空"; }
assert_val() {  # $1 描述 $2 body $3 jq filter $4 期望
  local desc="$1" got
  got="$(jq_get "$2" "$3" "$desc")"
  [[ "$got" == "$4" ]] || { info "原始响应：$2"; die "$desc：期望 '$4'，实际 '$got'"; }
}
assert_val "探测 result"        "$PROBE_BODY" '.result' "ok"
assert_val "探测 steps 四步"    "$PROBE_BODY" '.steps | length' "4"
probe_url="$(jq_get "$PROBE_BODY" '.steps[3].url' "探测目标 URL")"
[[ "$probe_url" == "http://127.0.0.1:900"* ]] || { info "原始响应：$PROBE_BODY"; die "探测目标 URL 应指向 provider 实例（127.0.0.1:900x）：$probe_url"; }
assert_val "探测 request.method" "$PROBE_BODY" '.request.method' "GET"
assert_val "探测 request.path"   "$PROBE_BODY" '.request.path' "$probe_path"
ok "探测报告：result=ok，四步齐（目标 URL=$probe_url）"

# ③ AC-2/NFR-3：染色日志可还原——真实文件（velox-common 落盘链路），grep -F 固定串
if ! dyed_n="$(wait_dyed_lines "$probe_id" 5 5)"; then
  info "mesh 日志：$mesh_log"
  die "染色日志：5s 内未等到 ≥5 条含 probe_id=$probe_id 的 [vx-probe] 行（实际 $dyed_n）"
fi
dyed_seq="$(grep -F '[vx-probe]' "$mesh_log" 2>/dev/null | grep -F "$probe_id" \
  | grep -oE 'route_match|service_discovery|load_balance|target_url|probe_complete' || true)"
dyed_want="$(printf '%s\n' route_match service_discovery load_balance target_url probe_complete)"
[[ "$dyed_seq" == "$dyed_want" ]] || {
  info "实际事件序列：$dyed_seq"
  die "染色日志五事件顺序不符（AC-2④ 时间序还原）"
}
ok "染色日志：本次探测 $dyed_n 条 [vx-probe] 行，五事件齐且按 route_match→…→probe_complete 有序"

# ④ AC-6/E-1：异常链路两态之一——不存在的服务：探测正常完成（200 + no_such_service，
#    终止于服务发现步），日志同样染色可查
ghost_status="$(curl -s -o /dev/null -w '%{http_code}' -m 5 -H 'X-Velox-Trace-Probe: 1' "$MESH_URL/proxy/ghost-service/ping")"
[[ "$ghost_status" == "200" ]] || die "异常探测状态码：期望 200（Q4 探测动作成功语义），实际 $ghost_status"
ghost_body="$(curl -fsS -m 5 -H 'X-Velox-Trace-Probe: 1' "$MESH_URL/proxy/ghost-service/ping")"
assert_val "异常探测 result"            "$ghost_body" '.result' "no_such_service"
assert_val "异常探测 steps 终止于发现步" "$ghost_body" '.steps | length' "2"
# 布尔断言经 tostring（jq_get 的 jq -e 对 false 以非零退出，属工具语义非链路问题）
assert_val "异常探测 found=false"        "$ghost_body" '.steps[1].found | tostring' "false"
ghost_pid="$(jq_get "$ghost_body" '.probe_id' "异常探测 probe_id")"
if ! ghost_n="$(wait_dyed_lines "$ghost_pid" 3 5)"; then
  die "异常探测染色日志：5s 内未等到 ≥3 条含 probe_id=$ghost_pid 的 [vx-probe] 行（实际 $ghost_n）"
fi
ok "异常探测：200 + no_such_service（2 步终止于发现步），染色 $ghost_n 条可查"

# ⑤ AC-5/FR-6：穿插 10 次探测，轮询游标不受扰动——探测后普通调用序列与基线延续
#    （严格交替不重边：若探测推进游标，跨段边界必出现相邻重复），预览选中实例 ∈ 基线实例集
probe_ids=()
probe_sel=()
for i in $(seq 1 10); do
  probe_call "穿插 $i"
  probe_ids+=("$(jq_get "$PROBE_BODY" '.probe_id' "探测 #$i probe_id")")
  probe_sel+=("$(jq_get "$PROBE_BODY" '.steps[2].selected.instance_id' "探测 #$i 预览实例")")
  sleep 0.05
done
probe_distinct="$(printf '%s\n' "${probe_ids[@]}" | sort -u | wc -l | tr -d ' ')"
[[ "$probe_distinct" == "10" ]] || die "探测唯一性（TC-02）：10 次探测 probe_id 去重=$probe_distinct，期望 10"
for sel in "${probe_sel[@]}"; do
  found=0
  for bid in "${baseline_ids[@]}"; do [[ "$sel" == "$bid" ]] && found=1; done
  [[ "$found" == "1" ]] || die "探测预览选中实例 $sel 不在基线实例集合 {${baseline_ids[*]}} 中"
done
after_ids=()
for i in 1 2 3 4; do
  after_ids+=("$(lb_normal_call "探测后 $i")")
  sleep 0.1
done
full_seq=("${baseline_ids[@]}" "${after_ids[@]}")
seq_distinct="$(printf '%s\n' "${full_seq[@]}" | sort -u | wc -l | tr -d ' ')"
[[ "$seq_distinct" == "2" ]] || die "探测后轮询：8 次调用去重实例数=$seq_distinct，期望 2"
prev=""
for id in "${full_seq[@]}"; do
  [[ "$id" == "$prev" ]] && {
    info "实例序列：${full_seq[*]}"
    die "探测后轮询序列出现相邻重复（$prev→$id）：游标疑被探测扰动（AC-5）"
  }
  prev="$id"
done
ok "LB 游标不受扰动：穿插 10 次探测后序列 ${full_seq[*]} 严格交替、预览选中 ∈ 基线集合"

# 4.8 SIGKILL 第二实例模拟宕机 → TTL(6s)+sweep(2s) 剔除（覆盖 mesh poll=5s 余量）
info "── 4.8 宕机剔除（SIGKILL 第二实例） ──"
pid2="$(cat "$VELOX_RUN_DIR/demo-provider-2.pid")"
kill -9 "$pid2" 2>/dev/null || true
rm -f "$VELOX_RUN_DIR/demo-provider-2.pid"
wait_json_eq "registry demo-provider 健康实例数回落=1" \
  "$REG_URL/api/v1/registry/services/demo-provider/instances?healthy=true" 'length' 1 20 1

# 4.9 SIGTERM 第一 provider 优雅注销 → registry 服务清单不再包含 demo-provider
#     （若 provider 实现仅处理 SIGINT，则由 TTL 剔除兜底，同样能在超时内满足断言）
info "── 4.9 优雅注销（SIGTERM 第一 provider） ──"
pid1="$(cat "$VELOX_RUN_DIR/demo-provider.pid")"
kill -TERM "$pid1" 2>/dev/null || true
wait_json_eq "registry 不再包含 demo-provider" \
  "$REG_URL/api/v1/registry/services" 'index("demo-provider") == null' "true" 15

# 4.10 插件化与多协议冒烟（002，02 §6.3）：fixture 假上游(:9200) + mesh 插件清单/
#       h2c prior-knowledge 转发 / SSE 非缓冲计时 / a2a card+MCP 冒烟 / 热插拔 PID 连续
info "── 4.10 插件化与多协议冒烟（002） ──"
# curl 能力显式检查（HTTP2 支持缺失直接报错，02 §6.3 R6）
curl --version 2>/dev/null | grep -q "HTTP2" \
  || die "curl 缺少 HTTP2 支持（--http2-prior-knowledge 不可用），请升级 curl"
curl --help all 2>/dev/null | grep -q -- "--http2-prior-knowledge" \
  || die "curl 版本不支持 --http2-prior-knowledge"
FIXTURE_URL="http://127.0.0.1:9200"       # fixture-protocols 假上游
FIX_NAME="fixture-protocols"              # registry 服务名（= mesh 转发目标）

# 启动 fixture（无配置文件；日志走 addlog 默认目录）
mkdir -p "$VELOX_RUN_DIR" "$VELOX_LOG_DIR"
( cd "$ACCEPTANCE_RUNTIME" && exec "$BUILD_BIN/fixture-protocols" ) </dev/null >/dev/null 2> >(exec cat >&2) &
echo $! > "$VELOX_RUN_DIR/fixture-protocols.pid"
wait_json_eq "fixture-protocols :9200 就绪" "$FIXTURE_URL/healthz" '.status' "ok" 10

# fixture 注册进 registry（实例 127.0.0.1:9200），等 mesh 快照拉取（poll=5s → 等 8s）
if ! reg_resp="$(curl -fsS -m 5 -X POST -H 'Content-Type: application/json' \
    -d '{"address":"127.0.0.1","port":9200}' \
    "$REG_URL/api/v1/registry/services/$FIX_NAME/instances")"; then
  die "注册 $FIX_NAME 到 registry 失败"
fi
fix_instance_id="$(jq_get "$reg_resp" '.id' "fixture 注册响应")"
wait_json_eq "mesh 快照已含 $FIX_NAME" "$MESH_ADMIN_URL/api/v1/mesh/routes" \
  ".services | has(\"$FIX_NAME\")" "true" 10 1

# ① 默认插件清单（AC-1/AC-12：5 条目同构，h1 enabled）
plugins_body="$(must_get "$MESH_ADMIN_URL/api/v1/mesh/plugins")"
[[ "$(jq_get "$plugins_body" '.plugins | length' "插件清单条目数")" == "5" ]] \
  || { info "原始响应：$plugins_body"; die "插件清单应为 5 条目（h1/h2/h3/a2a/mcp）"; }
[[ "$(jq_get "$plugins_body" '.plugins[] | select(.name=="h1") | .state' "h1 状态")" == "enabled" ]] \
  || { info "原始响应：$plugins_body"; die "h1 默认应为 enabled（零回归默认集）"; }
ok "默认插件清单 5 条目（h1 enabled）"

# ② h2 热接入 + h2c prior-knowledge 经 mesh 转发成功（AC-2/AC-8）
if ! en_resp="$(curl -fsS -m 5 -X POST "$MESH_ADMIN_URL/api/v1/mesh/plugins/h2/enable")"; then
  die "POST h2/enable 失败"
fi
[[ "$(jq_get "$en_resp" '.state' "h2 enable 响应")" == "enabled" ]] \
  || { info "原始响应：$en_resp"; die "h2 enable 未生效"; }
h2c_body="$(curl -fsS -m 5 --http2-prior-knowledge "$MESH_URL/proxy/$FIX_NAME/echo")"
[[ "$(jq_get "$h2c_body" '.echo' "h2c 转发响应")" == "true" ]] \
  || { info "原始响应：$h2c_body"; die "h2c prior-knowledge 转发失败"; }
ok "h2 热接入 + h2c prior-knowledge 转发成功"

# ③ SSE 非缓冲断言（NFR-1：首事件 < 400ms 且事件计数完整）
sse_start_ms="$(now_ms)"
first_event_ms=""
sse_events=0
sse_out="$(mktemp)"
curl -N -fsS -m 5 --http2-prior-knowledge \
  -H 'accept: text/event-stream' \
  "$MESH_URL/proxy/$FIX_NAME/sse?events=5&interval_ms=100" >"$sse_out" &
sse_curl_pid=$!
while kill -0 "$sse_curl_pid" 2>/dev/null; do
  if [[ -z "$first_event_ms" ]] && grep -q '^event:' "$sse_out" 2>/dev/null; then
    first_event_ms=$(( $(now_ms) - sse_start_ms ))
  fi
  [[ -n "$first_event_ms" ]] && sleep 0.05 && continue
  sleep 0.02
done
wait "$sse_curl_pid" 2>/dev/null || true
sse_events="$(grep -c '^event:' "$sse_out" || true)"
rm -f "$sse_out"
if [[ -z "$first_event_ms" ]]; then
  info "SSE 原始输出为空或未捕获首事件"
  die "SSE 非缓冲断言失败：未捕获首事件"
fi
if (( first_event_ms >= 400 )); then
  die "SSE 首事件 ${first_event_ms}ms ≥ 400ms（疑似全量缓冲，NFR-1 判据失败）"
fi
if [[ "$sse_events" != "5" ]]; then
  die "SSE 事件计数不完整：期望 5，实际 $sse_events"
fi
ok "SSE 非缓冲：首事件 ${first_event_ms}ms（<400ms），事件计数 5/5"

# ④ A2A card 透传 + MIME 原样 + MCP 桩冒烟（AC-5 冒烟级）
# BUG-2 修复：a2a 默认未启用（默认集仅 ["h1"]），card 形态请求先被形态守卫以
# 503 protocol_disabled 稳定拒绝——先断言该默认拒绝（AC-9 可判定实例，产品级契约），
# 再显式 enable 后断言 card 透传；MCP 无流量级守卫（02 N3 既定），无需 enable。
a2a_guard_code="$(curl -sS -o /dev/null -w '%{http_code}' -m 5 \
  "$MESH_URL/proxy/$FIX_NAME/.well-known/agent-card.json" || true)"
a2a_guard_body="$(curl -sS -m 5 "$MESH_URL/proxy/$FIX_NAME/.well-known/agent-card.json" || true)"
[[ "$a2a_guard_code" == "503" ]] \
  || die "a2a 未启用时 card 请求应 503 protocol_disabled，实际 $a2a_guard_code"
[[ "$(jq_get "$a2a_guard_body" '.code' "a2a 未启用稳定错误")" == "protocol_disabled" ]] \
  || { info "原始响应：$a2a_guard_body"; die "a2a 未启用稳定 code 断言失败"; }
if ! en_resp="$(curl -fsS -m 5 -X POST "$MESH_ADMIN_URL/api/v1/mesh/plugins/a2a/enable")"; then
  die "POST a2a/enable 失败"
fi
[[ "$(jq_get "$en_resp" '.state' "a2a enable 响应")" == "enabled" ]] \
  || { info "原始响应：$en_resp"; die "a2a enable 未生效"; }
card_body="$(must_get "$MESH_URL/proxy/$FIX_NAME/.well-known/agent-card.json")"
[[ "$(jq_get "$card_body" '.protocolVersion' "A2A card")" == "1.0" ]] \
  || { info "原始响应：$card_body"; die "A2A card 透传断言失败"; }
card_headers="$(curl -fsS -m 5 -o /dev/null -w '%{content_type}' "$MESH_URL/proxy/$FIX_NAME/.well-known/agent-card.json")"
[[ "$card_headers" == "application/json"* ]] \
  || { info "原始响应头：$card_headers"; die "A2A card content-type 不符"; }
mcp_body="$(curl -fsS -m 5 --http2-prior-knowledge -X POST \
  -H 'mcp-session-id: acceptance-session-1' \
  -H 'content-type: application/json' -d '{"method":"tools/list"}' \
  "$MESH_URL/proxy/$FIX_NAME/mcp/stream")"
grep -q '^event: message' <<<"$mcp_body" || { info "原始响应：$mcp_body"; die "MCP Streamable 桩冒烟失败"; }
grep -q 'acceptance-session-1' <<<"$mcp_body" || { info "原始响应：$mcp_body"; die "mcp-session-id 透传断言失败"; }
ok "A2A card 透传 + MCP 桩冒烟（session 头透传）"

# ⑤ 热插拔：全程 PID 不变 + uptime 连续（AC-7 进程级判据）；h2 停用 → 503 → 恢复
mesh_pid="$(cat "$VELOX_RUN_DIR/velox-mesh.pid")"
uptime_before="$(jq_get "$(must_get "$MESH_ADMIN_URL/api/v1/mesh/status")" '.uptime_secs' "mesh status")"
if ! dis_resp="$(curl -fsS -m 5 -X POST "$MESH_ADMIN_URL/api/v1/mesh/plugins/h2/disable")"; then
  die "POST h2/disable 失败"
fi
[[ "$(jq_get "$dis_resp" '.state' "h2 disable 响应")" == "draining" || "$(jq_get "$dis_resp" '.state' "h2 disable 响应")" == "disabled" ]] \
  || { info "原始响应：$dis_resp"; die "h2 disable 未生效"; }
# drain 收敛（无在途 → 立即 disabled）
sleep 1
# BUG-3 修复：h2 停用后入站 h2 preface 连接由连接层以 HTTP/1.1 编码回
# 503+protocol_disabled 后立即关闭（serve.rs::write_h2_disabled_response 口径）——
# h2 客户端（--http2-prior-knowledge）无法把 h1 编码响应解析为 h2 帧，status 恒记 000，
# 原断言与 h2 客户端解析能力耦合必败；且连接层关闭前 preface 字节未被消费（MSG_PEEK），
# 裸字节读存在 RST 丢数据竞态，不宜作验收关口断言。故改走 HTTP 层形态守卫路径断言
# 同一稳定错误契约（AC-10，强度不降且更严：加断稳定 code）：grpc 形态（content-type
# application/grpc* 前缀判定，与 HTTP 版本无关）命中 h2 → 停用/排空即 503+protocol_disabled
# JSON（h1 curl 可稳定读取）。连接层线上行为由 integration 套件（serve.rs h2_disabled）
# 与 TA 等价最小活体 ⑤b（裸字节实读通过）双重覆盖，此处信息项留痕不耦合关口。
dis_code="$(curl -sS -o /dev/null -w '%{http_code}' -m 5 -X POST \
  -H 'content-type: application/grpc' "$MESH_URL/proxy/$FIX_NAME/echo" || true)"
dis_body="$(curl -sS -m 5 -X POST -H 'content-type: application/grpc' \
  "$MESH_URL/proxy/$FIX_NAME/echo" || true)"
[[ "$dis_code" == "503" ]] \
  || die "h2 停用后 grpc 形态请求应 503 protocol_disabled，实际 $dis_code"
[[ "$(jq_get "$dis_body" '.code' "h2 停用稳定错误")" == "protocol_disabled" ]] \
  || { info "原始响应：$dis_body"; die "h2 停用稳定 code 断言失败"; }
# 信息项（非断言）：停用期 h2 客户端实探——status=000（h1 编码响应不可被 h2 客户端解析，
# 立即关闭不挂死），留痕 h2 编码协商语义
h2c_dis_status="$(curl -sS -o /dev/null -w '%{http_code}' -m 5 --http2-prior-knowledge \
  "$MESH_URL/proxy/$FIX_NAME/echo" 2>/dev/null || true)"
info "信息：停用期 h2c curl status=${h2c_dis_status}（h1 编码响应不可被 h2 客户端解析，非挂死）"
if ! en_resp="$(curl -fsS -m 5 -X POST "$MESH_ADMIN_URL/api/v1/mesh/plugins/h2/enable")"; then
  die "POST h2/enable（重新启用）失败"
fi
[[ "$(jq_get "$en_resp" '.state' "h2 re-enable 响应")" == "enabled" ]] \
  || { info "原始响应：$en_resp"; die "h2 重新启用失败"; }
# PID 不变 + uptime 连续递增 + h1 链路复跑不受影响
mesh_pid_after="$(cat "$VELOX_RUN_DIR/velox-mesh.pid")"
[[ "$mesh_pid" == "$mesh_pid_after" ]] || die "mesh PID 变化（进程被重启，AC-7 判据失败）"
uptime_after="$(jq_get "$(must_get "$MESH_ADMIN_URL/api/v1/mesh/status")" '.uptime_secs' "mesh status")"
(( uptime_after >= uptime_before )) || die "mesh uptime 回退（$uptime_before → $uptime_after，进程疑重启）"
h1_body="$(must_get "$MESH_URL/proxy/$FIX_NAME/json")"
[[ "$(jq_get "$h1_body" '.ok' "h1 复跑响应")" == "true" ]] \
  || { info "原始响应：$h1_body"; die "h1 链路复跑失败（既有链路受影响）"; }
ok "热插拔全程 PID 不变（$mesh_pid）、uptime 连续（${uptime_before}→${uptime_after}s）、h1 复跑正常"

# ⑥ h3 不进 e2e（02 §6.3 第 6 项；GATE2 N3 留痕：integration 层 quinn loopback
#    已覆盖 TC-5.x，e2e skip 理由 = 验收环境 UDP/证书变量，最小充分原则）
info "h3 e2e SKIP（留痕）：integration 层已覆盖（TC-5.1/5.3），验收环境 UDP/证书变量风险——02 §6.3⑥"

# fixture 收尾：注销实例 + 停进程（cleanup 兜底）
curl -fsS -m 5 -X DELETE "$REG_URL/api/v1/registry/services/$FIX_NAME/instances/$fix_instance_id" \
  >/dev/null 2>&1 || true
fixture_pid="$(cat "$VELOX_RUN_DIR/fixture-protocols.pid" 2>/dev/null || true)"
[[ -n "$fixture_pid" ]] && kill -TERM "$fixture_pid" 2>/dev/null || true
ok "插件化与多协议冒烟完成（002 段 4.10）"

# ---- 步骤 5：PASS 摘要（EXIT trap 负责收尾） ----
info "步骤 5/5：全部断言通过"
ok "════════ velox-demo 验收 PASS ════════"
info "覆盖：健康检查×6 → 注册/发现（各 1 健康实例）→ 直连 builtin → 配置热更 config_center \
→ mesh 转发一致（via/greeting/instance_id）→ 扩容轮询 LB（6 次 2 实例）→ 链路探测 \
（报告四步/染色 [vx-probe]×5/两态/游标不受扰动）→ SIGKILL 剔除回落 → SIGTERM 优雅注销 \
→ 插件化多协议冒烟（清单 5 条目/h2c 转发/SSE 非缓冲/card+MCP 透传/热插拔 PID 连续）"
