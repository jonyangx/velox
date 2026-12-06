#!/usr/bin/env bash
# 测试脚本：按开发规范第 1/6 节执行检查（CI 门槛 = fmt + clippy + build + test 全绿）。
#
# 用法：
#   scripts/test.sh            # 完整 CI 门槛：Rust 四命令 + clients 各语言门槛（守卫探测）
#   scripts/test.sh --rust-only# 仅 Rust 四命令（旧行为，CI 兼容逃生口）
#   scripts/test.sh --clients  # 只跑 clients 段（逐语言守卫，工具链缺失显式跳过并留痕）
#   scripts/test.sh --lint     # 只跑静态检查：fmt + clippy
#   scripts/test.sh --fast     # 快速反馈：fmt + test（跳过 clippy 与独立 build）
#   scripts/test.sh --unit     # 只跑 cargo test
#
# clients 门槛（02-architecture §6.6 命令矩阵 + N1 venv 守卫修正）：
#   - go     ：go build ./... && go vet ./... && go test ./...   （守卫：go version）
#   - java   ：mvn -B -ntp verify                                （守卫：mvn + java 存在）
#   - ts     ：npm ci && npm test                                （守卫：node + npm 存在）
#   - python ：python3 -m venv .venv && pip install -e '.[dev]' && pytest -m "not cons"
#              （守卫：python3 存在且 venv 可用性探测成功——N1：不得以全局 pytest 是否
#               存在为跳过条件，pyenv python3 无全局 pytest，venv 自装可执行）
#   工具链缺失 → 打印 CLIENT_GATE_SKIPPED lang=<lang> reason=<探测失败原因> 并计入汇总行
#   （不静默、不 die）；门槛命令失败 → die。
#
# 任何一步失败立即终止并以非零码退出。

source "$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)/common.sh"
require_toolchain

usage() {
  sed -n '2,16p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
  exit 0
}

mode=full
case "${1:-}" in
  "")            mode=full ;;
  --rust-only)   mode=rust-only ;;
  --clients)     mode=clients ;;
  --lint)        mode=lint ;;
  --fast)        mode=fast ;;
  --unit)        mode=unit ;;
  -h|--help)     usage ;;
  *)             die "未知参数 '${1:-}'（可用：--rust-only / --clients / --lint / --fast / --unit）" ;;
esac
(( $# <= 1 )) || die "只支持一个模式参数"

run_stage() {  # $1 = 阶段名，其余 = 命令
  local stage="$1"; shift
  info "── $stage：$* ..."
  if "$@"; then
    ok "$stage 通过"
  else
    die "$stage 失败，请修复后重试"
  fi
}

# ---- Rust 门槛（四命令，语义不变；full/rust-only/lint/fast/unit 均按原档位执行） ----
if [[ "$mode" == full || "$mode" == rust-only || "$mode" == lint || "$mode" == fast ]]; then
  run_stage "格式检查" cargo fmt --all -- --check
fi
if [[ "$mode" == full || "$mode" == rust-only || "$mode" == lint ]]; then
  run_stage "静态检查" cargo clippy --workspace --all-targets -- -D warnings
fi
if [[ "$mode" == full || "$mode" == rust-only ]]; then
  run_stage "编译" cargo build --workspace
fi
if [[ "$mode" == full || "$mode" == rust-only || "$mode" == fast || "$mode" == unit ]]; then
  run_stage "测试" cargo test --workspace
fi

# ---- clients 门槛（02 §6.6 命令矩阵；full 或 --clients 执行） ----
declare -A CLIENT_RESULT=()   # lang → PASS / SKIPPED(reason=…)

run_client_gate() {  # $1 = lang；其余 = 逐条门槛命令（在 clients/<lang> 下顺序执行，任一失败即 fail）
  local lang="$1"; shift
  info "── clients/$lang 门槛：$* ..."
  local cmd
  for cmd in "$@"; do
    if ! (cd "clients/$lang" && eval "$cmd"); then
      die "clients/$lang 门槛失败（$cmd），请修复后重试"
    fi
  done
  ok "clients/$lang 门槛通过"
  CLIENT_RESULT[$lang]="PASS"
}

skip_client_gate() {  # $1 = lang，$2 = 探测失败原因（留痕，不 die、不静默）
  local lang="$1" reason="$2"
  warn "CLIENT_GATE_SKIPPED lang=$lang reason=$reason"
  CLIENT_RESULT[$lang]="SKIPPED(reason=$reason)"
}

if [[ "$mode" == full || "$mode" == clients ]]; then
  # Go：守卫 = go version（本机 goenv shim 损坏时显式跳过留痕，不伪造通过）。
  if command -v go >/dev/null 2>&1 && go version >/dev/null 2>&1; then
    run_client_gate go "go build ./..." "go vet ./..." "go test ./..."
  else
    go_probe_reason="go 命令不可用"
    if command -v go >/dev/null 2>&1; then
      # set -e/pipefail 下须兜住探测命令的非零退出（127 = shim 损坏等）
      go_probe_reason="go version 失败: $(go version 2>&1 | head -1)" || true
    fi
    skip_client_gate go "$go_probe_reason"
    # 补验命令（GATE3 前须补验，或在遗留问题清单注明）：
    #   修复 goenv（brew reinstall goenv && goenv rehash）或直装 Go ≥1.22 使 `go version` 可用，
    #   然后 cd clients/go && go build ./... && go vet ./... && go test ./...
  fi

  # Java：守卫 = mvn + java 存在。
  if command -v mvn >/dev/null 2>&1 && command -v java >/dev/null 2>&1; then
    run_client_gate java "mvn -B -ntp verify"
  else
    skip_client_gate java "mvn/java 命令不可用"
  fi

  # TypeScript：守卫 = node + npm 存在。
  if command -v node >/dev/null 2>&1 && command -v npm >/dev/null 2>&1; then
    run_client_gate typescript "npm ci" "npm test"
  else
    skip_client_gate typescript "node/npm 命令不可用"
  fi

  # Python：守卫 = python3 存在 且 venv 可用性探测成功（N1 修正：venv 自装 pytest 可执行）。
  python_probe_ok=0
  python_probe_reason="python3 命令不可用"
  if command -v python3 >/dev/null 2>&1; then
    probe_dir="$(mktemp -d "${TMPDIR:-/tmp}/velox-py-venv-probe.XXXXXXXX")"
    if python3 -m venv "$probe_dir/probe-venv" >/dev/null 2>&1; then
      python_probe_ok=1
    else
      python_probe_reason="python3 -m venv 探测失败"
    fi
    rm -rf "$probe_dir"
  fi
  if [[ "$python_probe_ok" == 1 ]]; then
    info "── clients/python 门槛：venv + pip install -e '.[dev]' + pytest -m \"not cons\" ..."
    if (cd clients/python && python3 -m venv .venv \
        && .venv/bin/pip install -e '.[dev]' -q \
        && .venv/bin/pytest -m "not cons" -q); then
      ok "clients/python 门槛通过"
      CLIENT_RESULT[python]="PASS"
    else
      die "clients/python 门槛失败，请修复后重试"
    fi
  else
    skip_client_gate python "$python_probe_reason"
  fi

  # 汇总行（形如：clients: go=SKIPPED(reason=…) java=PASS ts=PASS python=PASS）
  summary="clients: go=${CLIENT_RESULT[go]:-NOT_RUN} java=${CLIENT_RESULT[java]:-NOT_RUN} "
  summary+="ts=${CLIENT_RESULT[typescript]:-NOT_RUN} python=${CLIENT_RESULT[python]:-NOT_RUN}"
  ok "$summary"
fi

if [[ "$mode" == full ]]; then
  ok "全部检查通过（模式：$mode；Rust 四命令 + clients 门槛）"
else
  ok "全部检查通过（模式：$mode）"
fi
