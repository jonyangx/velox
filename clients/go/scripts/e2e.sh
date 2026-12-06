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
  if [[ "$started_here" == 1 ]]; then
    info "停止本脚本启动的核心..."
    "$REPO_ROOT/scripts/run.sh" stop || true
  fi
}
trap cleanup EXIT

# ---- ② 跑本语言 cons 测试（cons 构建标签门控）----
if ! command -v go >/dev/null 2>&1; then
  # 与 scripts/test.sh 守卫同口径：工具链缺失显式留痕（补验命令见 README）
  warn "CLIENT_GATE_SKIPPED lang=go reason=go toolchain not available（goenv shim 损坏）—— cons 未执行，补验：修复 goenv 后 cd clients/go && go test -tags=cons ./test/cons/"
  exit 0
fi
info "运行 Go cons 测试（S1–S11 可执行子集）..."
(cd clients/go && go test -tags=cons ./test/cons/ -count=1 -timeout 300s -v)

ok "Go e2e 完成"
