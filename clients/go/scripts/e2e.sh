#!/usr/bin/env bash
# Go SDK e2e 编排（OP-15 三步）：①探测核心健康（未起则 scripts/run.sh start）→ ②跑本语言 cons 测试（S1–S11 可执行子集）→ ③仅当本脚本启动过核心才反向 stop。
#
# 用法：bash clients/go/scripts/e2e.sh
# 前置：仓库根 scripts/build.sh 已产出核心可执行文件（或允许 run.sh 自动构建）。
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/../../.." && pwd)"
cd "$REPO_ROOT"

source "$REPO_ROOT/scripts/common.sh"

# ---- ① 探测核心健康：三件套全部健康才视为已就绪 ----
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

# ---- ② cons fixture 与变更注入编排（S6 依赖 fixture；S5 依赖 cons-churn 注入，BUG-5）----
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

# ---- ③ 跑本语言 cons 测试（cons 构建标签门控）----
if ! command -v go >/dev/null 2>&1; then
  # 与 scripts/test.sh 守卫同口径：工具链缺失显式留痕（补验命令见 README）
  warn "CLIENT_GATE_SKIPPED lang=go reason=go toolchain not available（goenv shim 损坏）—— cons 未执行，补验：修复 goenv 后 cd clients/go && go test -tags=cons ./test/cons/"
  exit 0
fi
info "运行 Go cons 测试（S1–S11 可执行子集）..."
(cd clients/go && go test -tags=cons ./test/cons/ -count=1 -timeout 300s -v)

ok "Go e2e 完成"
