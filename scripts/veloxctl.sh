#!/usr/bin/env bash
# veloxctl.sh —— velox 轻量统一运维命令行工具（兼容 macOS bash 3.2 与 Linux bash 4+）。
#
# 封装 registry(:8300) / config(:8200) / mesh 数据面(:8100) 与管理面(:8101)
# 高频运维操作；响应存在 jq 时自动格式化 JSON，HTTP 状态码 >= 400 返回非零退出码。
# 详情运行：scripts/veloxctl.sh --help

set -euo pipefail

# ---- 默认端点与全局配置（环境变量可覆盖，CLI 选项优先级最高） ----
REGISTRY_URL="${VELOX_REGISTRY_URL:-http://127.0.0.1:8300}"
CONFIG_URL="${VELOX_CONFIG_URL:-http://127.0.0.1:8200}"
MESH_URL="${VELOX_MESH_URL:-http://127.0.0.1:8100}"
MESH_ADMIN_URL="${VELOX_MESH_ADMIN_URL:-http://127.0.0.1:8101}"
TOKEN="${VELOX_TOKEN:-}"
TIMEOUT_SECS="${VELOX_TIMEOUT_SECS:-15}"
HEALTH_TIMEOUT_SECS="${VELOX_HEALTH_TIMEOUT_SECS:-5}"

# ---- 终端着色（仅 TTY 生效） ----
if [[ -t 1 ]]; then
  C_OK=$'\033[1;32m'
  C_WARN=$'\033[1;33m'
  C_OFF=$'\033[0m'
else
  C_OK=''
  C_WARN=''
  C_OFF=''
fi

if [[ -t 2 ]]; then
  C_ERR=$'\033[1;31m'
  C_ERR_OFF=$'\033[0m'
else
  C_ERR=''
  C_ERR_OFF=''
fi

die() {
  printf '%s[fail]%s %s\n' "$C_ERR" "$C_ERR_OFF" "$*" >&2
  exit 1
}

# ---- 临时文件回收 ----
_TMP_FILES=()
_LAST_TMP_FILE=""
cleanup() {
  if (( ${#_TMP_FILES[@]} > 0 )); then
    rm -f "${_TMP_FILES[@]}" 2>/dev/null || true
  fi
}
trap cleanup EXIT

new_tmp_file() {
  _LAST_TMP_FILE="$(mktemp "${TMPDIR:-/tmp}/veloxctl.XXXXXX")"
  _TMP_FILES+=("$_LAST_TMP_FILE")
}

require_curl() {
  command -v curl >/dev/null 2>&1 || die "未找到 curl，请先安装 curl"
}

usage() {
  cat <<'EOF'
veloxctl.sh —— velox 轻量统一运维命令行工具

用法：
  scripts/veloxctl.sh [全局选项] <子命令> [参数...]

全局选项与环境变量（CLI 选项优先于环境变量）：
  --registry <url>      注册中心地址      （VELOX_REGISTRY_URL，默认 http://127.0.0.1:8300）
  --config <url>        配置中心地址      （VELOX_CONFIG_URL，默认 http://127.0.0.1:8200）
  --mesh <url>          网关数据面地址    （VELOX_MESH_URL，默认 http://127.0.0.1:8100）
  --mesh-admin <url>    网关管理面地址    （VELOX_MESH_ADMIN_URL，默认 http://127.0.0.1:8101）
  --token <tok>         API Bearer Token （VELOX_TOKEN，非空时自动附加 Authorization 头）
  -h, --help            显示本帮助手册

子命令：
  健康检查与网关观测：
    health                                   探测三件套全部 /healthz（registry/config/mesh-inbound/mesh-admin）
    status                                   查询网关运行状态与 watch 发现态（:8101/api/v1/mesh/status）
    routes                                   查询网关当前路由快照（:8101/api/v1/mesh/routes）
    protection                               查询流量韧性保护态势与摘除表（:8101/api/v1/mesh/protection）
    reset <service>                          人工复位指定服务熔断器与异常摘除表
    plugins [enable <name> | disable <name>] 查看协议插件清单，或启用/停用指定插件
    probe <service> [path]                   向 :8100/proxy/{service}/{path} 发送 X-Velox-Trace-Probe: 1 探测
    metrics <mesh|registry|config>           抓取指定子系统 Prometheus /metrics 原始指标

  服务发现与无损摘流：
    services                                 列出全部已注册服务名
    instances <service> [--healthy]          列出服务实例（加 --healthy 仅显示健康实例）
    drain <service> <instance_id>            将实例状态切为 draining（无损摘流）
    undrain <service> <instance_id>          将实例状态恢复为 healthy

  配置中心管理：
    config list [namespace]                  列出全部命名空间，或指定命名空间下的全部配置项
    config get <namespace> <key>             读取单项配置
    config put <namespace> <key> <json>      写入配置（value 须为合法 JSON）
    config del <namespace> <key>             删除配置
    config history <namespace> <key> [limit] 查询配置变更历史
    config rollback <namespace> <key> <rev>  一键回滚至指定 revision

  帮助：
    help                                     显示本帮助手册

输出与退出码约定：
  - 系统存在 jq 时自动美化 JSON 输出，否则原样输出；metrics 始终原样输出 Prometheus 文本。
  - HTTP 状态码 >= 400、网络异常或 health 任一探测失败时返回非零退出码。
  - Token 不会出现在任何日志或报错输出中。

常用示例：
  # 1. 一次性检查三件套健康状态
  scripts/veloxctl.sh health

  # 2. 查看网关状态、路由表与流量保护态势
  scripts/veloxctl.sh status
  scripts/veloxctl.sh routes
  scripts/veloxctl.sh protection

  # 3. 查询服务健康实例并执行无损摘流 / 恢复
  scripts/veloxctl.sh services
  scripts/veloxctl.sh instances demo-provider --healthy
  scripts/veloxctl.sh drain demo-provider <instance_id>
  scripts/veloxctl.sh undrain demo-provider <instance_id>

  # 4. 配置读写、历史审计与版本回滚（开启鉴权时传入 --token 或 VELOX_TOKEN）
  VELOX_TOKEN=my-secret scripts/veloxctl.sh config put app feature '{"enabled":true}'
  scripts/veloxctl.sh config list app
  scripts/veloxctl.sh config get app feature
  scripts/veloxctl.sh config history app feature 10
  scripts/veloxctl.sh --token my-secret config rollback app feature 1
  scripts/veloxctl.sh --token my-secret config del app feature

  # 5. 熔断人工复位、插件启停、链路探测与指标抓取
  scripts/veloxctl.sh reset demo-provider
  scripts/veloxctl.sh plugins
  scripts/veloxctl.sh plugins enable h2
  scripts/veloxctl.sh probe demo-provider /hello
  scripts/veloxctl.sh metrics mesh
EOF
  exit 0
}

# ---- 响应输出（JSON 自动经 jq 美化，raw 原样输出） ----
print_body() {
  local file="$1"
  local mode="${2:-json}"
  local stream="${3:-stdout}"

  [[ -s "$file" ]] || return 0

  if [[ "$mode" == "json" ]] && command -v jq >/dev/null 2>&1 && jq . "$file" >/dev/null 2>&1; then
    if [[ "$stream" == "stderr" ]]; then
      jq . "$file" >&2
    else
      jq . "$file"
    fi
    return 0
  fi

  local need_nl=0
  if [[ -n "$(tail -c 1 "$file")" ]]; then
    need_nl=1
  fi

  if [[ "$stream" == "stderr" ]]; then
    cat "$file" >&2
    if (( need_nl )); then printf '\n' >&2; fi
  else
    cat "$file"
    if (( need_nl )); then printf '\n'; fi
  fi
}

# ---- 统一 HTTP 请求封装（绝不回显 Token） ----
# 参数：$1=method $2=url $3=mode(json|raw) $4=json_body(可空) [$5...=额外请求头]
http_request() {
  local method="$1"
  local url="$2"
  local mode="${3:-json}"
  local body="${4:-}"
  shift 4 || true

  require_curl

  new_tmp_file
  local tmp_body="$_LAST_TMP_FILE"

  local curl_args=(-sS -m "$TIMEOUT_SECS" -X "$method" -o "$tmp_body" -w '%{http_code}')
  if [[ -n "$TOKEN" ]]; then
    curl_args+=(-H "Authorization: Bearer ${TOKEN}")
  fi
  if [[ -n "$body" ]]; then
    curl_args+=(-H "Content-Type: application/json" --data-raw "$body")
  fi
  while (( $# > 0 )); do
    curl_args+=(-H "$1")
    shift
  done
  curl_args+=("$url")

  local http_code=""
  local rc=0
  http_code="$(curl "${curl_args[@]}")" || rc=$?

  if (( rc != 0 )); then
    rm -f "$tmp_body"
    die "请求失败：${method} ${url}（curl 退出码 ${rc}）"
  fi

  if [[ ! "$http_code" =~ ^[0-9]{3}$ ]]; then
    rm -f "$tmp_body"
    die "请求失败：${method} ${url}（无法解析 HTTP 状态码）"
  fi

  if (( 10#$http_code >= 400 )); then
    printf '%s[fail]%s HTTP %s %s %s\n' "$C_ERR" "$C_ERR_OFF" "$http_code" "$method" "$url" >&2
    print_body "$tmp_body" "$mode" "stderr"
    rm -f "$tmp_body"
    return 1
  fi

  print_body "$tmp_body" "$mode" "stdout"
  rm -f "$tmp_body"
  return 0
}

# ---- 子命令实现 ----

probe_one_health() {
  local name="$1"
  local url="$2"
  new_tmp_file
  local tmp_body="$_LAST_TMP_FILE"

  local curl_args=(-sS -m "$HEALTH_TIMEOUT_SECS" -X GET -o "$tmp_body" -w '%{http_code}')
  if [[ -n "$TOKEN" ]]; then
    curl_args+=(-H "Authorization: Bearer ${TOKEN}")
  fi
  curl_args+=("$url")

  local http_code=""
  local rc=0
  http_code="$(curl "${curl_args[@]}" 2>/dev/null)" || rc=$?

  if (( rc != 0 )); then
    printf '%-14s %sFAIL%s  (连接失败, curl=%s)  %s\n' "$name" "$C_WARN" "$C_OFF" "$rc" "$url"
    rm -f "$tmp_body"
    return 1
  fi

  if [[ "$http_code" =~ ^[0-9]{3}$ ]] && (( 10#$http_code < 400 )); then
    printf '%-14s %sOK%s    (HTTP %s)  %s\n' "$name" "$C_OK" "$C_OFF" "$http_code" "$url"
    rm -f "$tmp_body"
    return 0
  fi

  local snippet=""
  if [[ -s "$tmp_body" ]]; then
    snippet="$(tr '\n' ' ' < "$tmp_body" | cut -c 1-160)"
  fi
  if [[ -n "$snippet" ]]; then
    printf '%-14s %sFAIL%s  (HTTP %s)  %s  %s\n' "$name" "$C_WARN" "$C_OFF" "$http_code" "$url" "$snippet"
  else
    printf '%-14s %sFAIL%s  (HTTP %s)  %s\n' "$name" "$C_WARN" "$C_OFF" "$http_code" "$url"
  fi
  rm -f "$tmp_body"
  return 1
}

cmd_health() {
  (( $# == 0 )) || die "health 不接受额外参数"
  require_curl

  local failed=0
  probe_one_health "registry"     "${REGISTRY_URL}/healthz"   || failed=$((failed + 1))
  probe_one_health "config"       "${CONFIG_URL}/healthz"     || failed=$((failed + 1))
  probe_one_health "mesh-inbound" "${MESH_URL}/healthz"       || failed=$((failed + 1))
  probe_one_health "mesh-admin"   "${MESH_ADMIN_URL}/healthz" || failed=$((failed + 1))

  if (( failed > 0 )); then
    return 1
  fi
  return 0
}

cmd_status() {
  (( $# == 0 )) || die "status 不接受额外参数"
  http_request GET "${MESH_ADMIN_URL}/api/v1/mesh/status" json ""
}

cmd_routes() {
  (( $# == 0 )) || die "routes 不接受额外参数"
  http_request GET "${MESH_ADMIN_URL}/api/v1/mesh/routes" json ""
}

cmd_services() {
  (( $# == 0 )) || die "services 不接受额外参数"
  http_request GET "${REGISTRY_URL}/api/v1/registry/services" json ""
}

cmd_instances() {
  local service=""
  local healthy_only=0
  while (( $# > 0 )); do
    case "$1" in
      --healthy)
        healthy_only=1
        ;;
      -*)
        die "instances 未知选项 '$1'（用法：veloxctl.sh instances <service> [--healthy]）"
        ;;
      *)
        if [[ -z "$service" ]]; then
          service="$1"
        else
          die "instances 参数过多：'$1'（用法：veloxctl.sh instances <service> [--healthy]）"
        fi
        ;;
    esac
    shift
  done

  [[ -n "$service" ]] || die "用法：veloxctl.sh instances <service> [--healthy]"

  local url="${REGISTRY_URL}/api/v1/registry/services/${service}/instances"
  if (( healthy_only )); then
    url="${url}?healthy=true"
  fi
  http_request GET "$url" json ""
}

cmd_drain() {
  (( $# == 2 )) && [[ -n "$1" && -n "$2" ]] || die "用法：veloxctl.sh drain <service> <instance_id>"
  local service="$1"
  local instance_id="$2"
  http_request PUT \
    "${REGISTRY_URL}/api/v1/registry/services/${service}/instances/${instance_id}/status" \
    json '{"status":"draining"}'
}

cmd_undrain() {
  (( $# == 2 )) && [[ -n "$1" && -n "$2" ]] || die "用法：veloxctl.sh undrain <service> <instance_id>"
  local service="$1"
  local instance_id="$2"
  http_request PUT \
    "${REGISTRY_URL}/api/v1/registry/services/${service}/instances/${instance_id}/status" \
    json '{"status":"healthy"}'
}

cmd_config() {
  (( $# >= 1 )) || die "用法：veloxctl.sh config <list|get|put|del|history|rollback> ..."
  local sub="$1"
  shift

  case "$sub" in
    list)
      if (( $# == 0 )); then
        http_request GET "${CONFIG_URL}/api/v1/config" json ""
      elif (( $# == 1 )) && [[ -n "$1" ]]; then
        http_request GET "${CONFIG_URL}/api/v1/config/$1" json ""
      else
        die "用法：veloxctl.sh config list [namespace]"
      fi
      ;;
    get)
      (( $# == 2 )) && [[ -n "$1" && -n "$2" ]] || die "用法：veloxctl.sh config get <namespace> <key>"
      http_request GET "${CONFIG_URL}/api/v1/config/$1/$2" json ""
      ;;
    put)
      (( $# == 3 )) && [[ -n "$1" && -n "$2" ]] || die "用法：veloxctl.sh config put <namespace> <key> <json_value>"
      [[ -n "$3" ]] || die "config put 的 <json_value> 不能为空"
      http_request PUT "${CONFIG_URL}/api/v1/config/$1/$2" json "$3"
      ;;
    del|delete)
      (( $# == 2 )) && [[ -n "$1" && -n "$2" ]] || die "用法：veloxctl.sh config del <namespace> <key>"
      http_request DELETE "${CONFIG_URL}/api/v1/config/$1/$2" json ""
      ;;
    history)
      if (( $# == 2 )) && [[ -n "$1" && -n "$2" ]]; then
        http_request GET "${CONFIG_URL}/api/v1/config/$1/$2/history" json ""
      elif (( $# == 3 )) && [[ -n "$1" && -n "$2" ]]; then
        [[ "$3" =~ ^[0-9]+$ ]] || die "config history 的 limit 必须为整数，实际：'$3'"
        http_request GET "${CONFIG_URL}/api/v1/config/$1/$2/history?limit=$3" json ""
      else
        die "用法：veloxctl.sh config history <namespace> <key> [limit]"
      fi
      ;;
    rollback)
      (( $# == 3 )) && [[ -n "$1" && -n "$2" ]] || die "用法：veloxctl.sh config rollback <namespace> <key> <revision>"
      [[ "$3" =~ ^[0-9]+$ ]] || die "config rollback 的 revision 必须为非负整数，实际：'$3'"
      http_request POST "${CONFIG_URL}/api/v1/config/$1/$2/rollback" json "{\"revision\":$3}"
      ;;
    help|-h|--help)
      usage
      ;;
    *)
      die "未知 config 子命令 '$sub'（可用：list / get / put / del / history / rollback）"
      ;;
  esac
}

cmd_protection() {
  (( $# == 0 )) || die "protection 不接受额外参数"
  http_request GET "${MESH_ADMIN_URL}/api/v1/mesh/protection" json ""
}

cmd_reset() {
  (( $# == 1 )) && [[ -n "$1" ]] || die "用法：veloxctl.sh reset <service>"
  http_request POST "${MESH_ADMIN_URL}/api/v1/mesh/protection/$1/reset" json ""
}

cmd_plugins() {
  if (( $# == 0 )); then
    http_request GET "${MESH_ADMIN_URL}/api/v1/mesh/plugins" json ""
    return
  fi

  local action="$1"
  shift
  case "$action" in
    list)
      (( $# == 0 )) || die "用法：veloxctl.sh plugins [enable <name> | disable <name>]"
      http_request GET "${MESH_ADMIN_URL}/api/v1/mesh/plugins" json ""
      ;;
    enable)
      (( $# == 1 )) && [[ -n "$1" ]] || die "用法：veloxctl.sh plugins enable <name>"
      http_request POST "${MESH_ADMIN_URL}/api/v1/mesh/plugins/$1/enable" json ""
      ;;
    disable)
      (( $# == 1 )) && [[ -n "$1" ]] || die "用法：veloxctl.sh plugins disable <name>"
      http_request POST "${MESH_ADMIN_URL}/api/v1/mesh/plugins/$1/disable" json ""
      ;;
    *)
      die "用法：veloxctl.sh plugins [enable <name> | disable <name>]"
      ;;
  esac
}

cmd_probe() {
  (( $# == 1 || $# == 2 )) && [[ -n "$1" ]] || die "用法：veloxctl.sh probe <service> [path]"
  local service="$1"
  local raw_path="${2:-}"
  local rel_path="${raw_path#/}"
  local url
  if [[ -n "$rel_path" ]]; then
    url="${MESH_URL}/proxy/${service}/${rel_path}"
  else
    url="${MESH_URL}/proxy/${service}"
  fi
  http_request GET "$url" json "" "X-Velox-Trace-Probe: 1"
}

cmd_metrics() {
  (( $# == 1 )) || die "用法：veloxctl.sh metrics <mesh|registry|config>"
  case "$1" in
    mesh|velox-mesh)
      http_request GET "${MESH_ADMIN_URL}/metrics" raw ""
      ;;
    registry|velox-registry)
      http_request GET "${REGISTRY_URL}/metrics" raw ""
      ;;
    config|velox-config)
      http_request GET "${CONFIG_URL}/metrics" raw ""
      ;;
    *)
      die "未知 metrics 目标 '$1'（可选：mesh / registry / config）"
      ;;
  esac
}

# ---- 全局参数解析与命令分发 ----
ARGS=()
parsing_opts=1
while (( $# > 0 )); do
  if (( parsing_opts )); then
    case "$1" in
      --)
        parsing_opts=0
        shift
        continue
        ;;
      --registry)
        (( $# >= 2 )) || die "--registry 需要提供 URL 参数"
        REGISTRY_URL="$2"
        shift 2
        continue
        ;;
      --registry=*)
        REGISTRY_URL="${1#--registry=}"
        shift
        continue
        ;;
      --config)
        (( $# >= 2 )) || die "--config 需要提供 URL 参数"
        CONFIG_URL="$2"
        shift 2
        continue
        ;;
      --config=*)
        CONFIG_URL="${1#--config=}"
        shift
        continue
        ;;
      --mesh)
        (( $# >= 2 )) || die "--mesh 需要提供 URL 参数"
        MESH_URL="$2"
        shift 2
        continue
        ;;
      --mesh=*)
        MESH_URL="${1#--mesh=}"
        shift
        continue
        ;;
      --mesh-admin)
        (( $# >= 2 )) || die "--mesh-admin 需要提供 URL 参数"
        MESH_ADMIN_URL="$2"
        shift 2
        continue
        ;;
      --mesh-admin=*)
        MESH_ADMIN_URL="${1#--mesh-admin=}"
        shift
        continue
        ;;
      --token)
        (( $# >= 2 )) || die "--token 需要提供值"
        TOKEN="$2"
        shift 2
        continue
        ;;
      --token=*)
        TOKEN="${1#--token=}"
        shift
        continue
        ;;
      -h|--help)
        usage
        ;;
    esac
  fi
  ARGS+=("$1")
  shift
done

# 规范化端点 URL（去掉尾随斜杠并校验非空）
REGISTRY_URL="${REGISTRY_URL%/}"
CONFIG_URL="${CONFIG_URL%/}"
MESH_URL="${MESH_URL%/}"
MESH_ADMIN_URL="${MESH_ADMIN_URL%/}"
[[ -n "$REGISTRY_URL" ]]   || die "注册中心地址（--registry / VELOX_REGISTRY_URL）不能为空"
[[ -n "$CONFIG_URL" ]]     || die "配置中心地址（--config / VELOX_CONFIG_URL）不能为空"
[[ -n "$MESH_URL" ]]       || die "网关数据面地址（--mesh / VELOX_MESH_URL）不能为空"
[[ -n "$MESH_ADMIN_URL" ]] || die "网关管理面地址（--mesh-admin / VELOX_MESH_ADMIN_URL）不能为空"

if (( ${#ARGS[@]} == 0 )); then
  usage
fi

set -- "${ARGS[@]}"
cmd="$1"
shift

case "$cmd" in
  health)     cmd_health "$@" ;;
  status)     cmd_status "$@" ;;
  routes)     cmd_routes "$@" ;;
  services)   cmd_services "$@" ;;
  instances)  cmd_instances "$@" ;;
  drain)      cmd_drain "$@" ;;
  undrain)    cmd_undrain "$@" ;;
  config)     cmd_config "$@" ;;
  protection) cmd_protection "$@" ;;
  reset)      cmd_reset "$@" ;;
  plugins)    cmd_plugins "$@" ;;
  probe)      cmd_probe "$@" ;;
  metrics)    cmd_metrics "$@" ;;
  help)       usage ;;
  *)          die "未知命令 '$cmd'（运行 scripts/veloxctl.sh --help 查看全部子命令）" ;;
esac
