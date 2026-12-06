#!/usr/bin/env bash
# Python SDK e2e 编排（OP-15 三步）：①探测核心健康（未起则 scripts/run.sh start）→ ②跑本语言 cons 测试（-m "not cons" 反向门控）→ ③仅当本脚本启动过核心才反向 stop。
#
# 用法：bash clients/python/scripts/e2e.sh
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/../../.." && pwd)"
cd "$REPO_ROOT"

source "$REPO_ROOT/scripts/common.sh"

core_up() {
  for port in 8300 8200 8100; do
    if ! curl -fsS -m 1 "http://127.0.0.1:$port/healthz" >/dev/null 2>&1; then
      return 1
    fi
  done
  return 0
}

started_here=0
if core_up; then
  info "核心三件套已在运行，复用现有实例"
else
  info "核心未就绪，执行 scripts/run.sh start（registry → config → mesh）..."
  "$REPO_ROOT/scripts/run.sh" start
  started_here=1
fi

cleanup() {
  if [[ -n "${CHURN_PID:-}" ]]; then
    kill "$CHURN_PID" 2>/dev/null || true
  fi
  if [[ "$started_here" == 1 ]]; then
    info "停止本脚本启动的核心..."
    "$REPO_ROOT/scripts/run.sh" stop || true
  fi
}
trap cleanup EXIT

# cons fixture（S6 依赖）：写固定 namespace 供整读/单键一致断言
if command -v curl >/dev/null 2>&1; then
  curl -fsS -m 2 -X PUT "http://127.0.0.1:8200/api/v1/config/cons-fixture/greeting" \
    -H 'Content-Type: application/json' -d '"hello-cons"' >/dev/null 2>&1 || \
    warn "cons fixture 写入失败（S6 可能跳过断言）"
fi

# S5 变更注入（BUG-5）：后台对 cons-churn 做注册/注销循环，驱动 watch index 变化
# （注册→注销 = 两次 index 变更；循环持续到脚本收尾 kill）。
churn_loop() {
  local resp id
  while :; do
    if resp="$(curl -fsS -m 2 -X POST "http://127.0.0.1:8300/api/v1/registry/services/cons-churn/instances" \
        -H 'Content-Type: application/json' \
        -d '{"address":"127.0.0.1","port":9299,"metadata":{"source":"cons-churn"}}' 2>/dev/null)"; then
      id="$(printf '%s' "$resp" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')"
      sleep 0.6
      if [[ -n "$id" ]]; then
        curl -fsS -m 2 -X DELETE \
          "http://127.0.0.1:8300/api/v1/registry/services/cons-churn/instances/$id" >/dev/null 2>&1 || true
      fi
    fi
    sleep 0.6
  done
}
churn_loop &
CHURN_PID=$!


PYBIN=""
if [[ -x "$REPO_ROOT/clients/python/.venv/bin/python3" ]]; then
  PYBIN="$REPO_ROOT/clients/python/.venv/bin"
elif command -v python3 >/dev/null 2>&1; then
  # 无 venv 时临时建一个（venv 自装 pytest，N1 守卫口径）
  python3 -m venv "$REPO_ROOT/clients/python/.venv"
  "$REPO_ROOT/clients/python/.venv/bin/pip" install -e "$REPO_ROOT/clients/python[dev]" -q
  PYBIN="$REPO_ROOT/clients/python/.venv/bin"
else
  warn "CLIENT_GATE_SKIPPED lang=python reason=python3 not available —— cons 未执行"
  exit 0
fi
info "运行 Python cons 测试（pytest tests/cons）..."
(cd clients/python && "$PYBIN/pytest" tests/cons -q)

ok "Python e2e 完成"
