#!/usr/bin/env bash
# ============================================================================
# health-probe.sh —— 多点健康探测（部署包自检 + aarch64 真机运行期）
#
# 本脚本属于通用层：不认知任何具体板卡。机型专属判据与板上测试在 deploy/<board-id>/。
#
# 统一退出语义（每个探测点独立判定）：
#   0 = 通过          探测对象可达，且满足期望/阈值
#   1 = 未过阈值      探测对象可达，但期望或阈值未满足
#   2 = 不可用        探测对象不存在、无法连接、或本机缺探测所需工具
# 脚本整体退出码：任一探测点为 2 → 整体 2；否则任一为 1 → 整体 1；
#                 全部通过 → 整体 0；用法错误 → 64。
#
# 探测点（--only <名称> 可单跑一个）：
#   binary_alive          claw --version 退出 0（claw CLI 声明 --version，src/cli.rs:11）【shell】
#   gateway_tcp           网关端口 TCP 可连接（地址参数化）【shell】
#   agent_socket_observe  agent socket 连接后 agent.observe 往返一次【shell】
#   storage_ledger        台账可解析且按运行时口径求和 reserved_bytes【claw probe】
#   wal_db_sizes          WAL 与数据库文件尺寸对四条停止线【claw probe】
#   log_tail              审计/诊断日志尾部可读【shell】
#   disk_free             数据分区磁盘水位【shell】
#   runtime_recovery      GET /v1/runtime 的 mode/reconciliation_required；有 token 时自动追加【shell】
#
# --json 输出：每个探测点一行 NDJSON，字段 {"probe","status","value","expected"}；
#   status 取值 pass / threshold / unavailable，与退出码 0 / 1 / 2 一一对应。
#   storage_ledger / wal_db_sizes 两行的台账解析、6 类合计（reservations demands、
#   request_tails 的 remaining 与 in_flight tail/demands、pending_main_growth）与
#   四条 WAL 停止线（单库软/硬 + 两库合计软/硬，严格大于判超）由 `claw probe`
#   （claw-probe-core 下沉库）产出，与旧 shell 实现逐字节对拍已定等
#   （.tmp/three-step/equivalence/run2/evidence/verdict.md，2026-11-19：S1-S6、
#   W1-W10、FB 共 17 例 NDJSON 行与退出码逐点一致）；阈值出处口径见
#   crates/claw-probe-core/src/{lib,threshold,ledger}.rs 与
#   docs/deploy/monitor-contract.md 第 3 节。
#
# claw probe 执行体解析顺序（全无则该两探测点如实判 2，不伪造结果）：
#   1. CLAW_PROBE_BIN 环境变量
#   2. 包内相邻 bin/claw：本脚本相邻部署包 ../bundle/bin/claw（payload/上板布局）
#      与安装布局 ../../bin/claw（脚本与 bin/ 共用安装根，monitor-contract 第 4 节）
#   3. PATH 上的 claw
#   4. 仓库工作树 target/debug/claw（仅开发宿主存在）
#
# 阈值环境变量（CLAW_PROBE_*）与 CLAW_DATA_ROOT 原样透传给 claw probe（环境继承）；
#   只有显式 --data-root 才追加同名旗标；无显式根时由 claw probe 读取标准分层配置。
#   CLAW_MEMORY_DB / CLAW_GRAPH_DB 亦经环境继承，优先覆盖各自数据库路径。
#   log_tail / disk_free 仍用 shell 数据根（未设或为空时缺省 memory），不读取配置。
#   Windows Git Bash 宿主上这两个数据库环境变量若给 POSIX 形式路径，原生 claw
#   可执行文件无法解析（MSYS 只转换命令行
#   参数不转换环境变量）——部署目标 Linux 不受影响；宿主验证走 --data-root 旗标。
#
# 覆盖状态（诚实登记）：文件与 TCP 类探测点可在宿主实测；agent_socket_observe
#   依赖 Unix socket，宿主 Windows/Git Bash 无法实测，属真机骨架探测点，
#   首验须在 aarch64 真机完成（integrations/microduck/README.md:3 的 --fake 限制
#   移除前置逐项落实之前，agent socket 探针只对 --fake 实例有意义）。
# ============================================================================
set -u

# ---- 缺省值（阈值口径见 claw-probe-core 与 monitor-contract.md；旗标可覆盖）--
CLAW_BIN="${CLAW_BIN:-claw}"
CLAW_GATEWAY_ADDR="${CLAW_GATEWAY_ADDR:-127.0.0.1:8080}"
# 默认取 robotd 的 agent 通道；/run/robotd.sock 是操作员通道，agent.observe 会返回 -32601。
CLAW_AGENT_SOCKET="${CLAW_AGENT_SOCKET:-/run/robotd-agent.sock}"
DATA_ROOT="${CLAW_DATA_ROOT:-memory}"
CLAW_LOGS_DIR="${CLAW_LOGS_DIR:-}"
CLAW_PROBE_MIN_FREE_MIB="${CLAW_PROBE_MIN_FREE_MIB:-512}"
CLAW_PROBE_TCP_TIMEOUT_SECS="${CLAW_PROBE_TCP_TIMEOUT_SECS:-5}"
CLAW_PROBE_AGENT_TIMEOUT_SECS="${CLAW_PROBE_AGENT_TIMEOUT_SECS:-5}"
CLAW_PROBE_RUNTIME_TIMEOUT_SECS="${CLAW_PROBE_RUNTIME_TIMEOUT_SECS:-5}"
CLAW_GATEWAY_TOKEN="${CLAW_GATEWAY_TOKEN:-}"
CLAW_GATEWAY_TOKEN_FILE="${CLAW_GATEWAY_TOKEN_FILE:-/etc/fsq-claw/gateway.env}"
CLAW_RUNTIME_URL="${CLAW_RUNTIME_URL:-}"

JSON_MODE=0
ONLY_PROBE=""
PROBE_DATA_ROOT_ARGS=()
# 脚本自身目录与仓库根：纯 bash 参数展开推导，不调用外部 dirname——受限 PATH
# 通道（如未经 /etc/profile 初始化的 Git Bash）里 coreutils 不可用，基线版本
# 的 health-probe.sh 无 dirname 依赖，瘦身版不得新增外部命令依赖。
# 语义与 dirname 一致：无斜杠（cwd 下裸文件名调用）取 "."，否则剥去末段。
case "${BASH_SOURCE[0]}" in
    */*) SCRIPT_DIR="${BASH_SOURCE[0]%/*}" ;;
    *) SCRIPT_DIR="." ;;
esac
SCRIPT_DIR="$(cd "$SCRIPT_DIR" 2>/dev/null && pwd)" || SCRIPT_DIR=""
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." 2>/dev/null && pwd)" || REPO_ROOT=""

# ---- 探测点名单与用法 -------------------------------------------------------
PROBE_LIST="binary_alive gateway_tcp agent_socket_observe storage_ledger wal_db_sizes log_tail disk_free"
BASE_PROBE_LIST="$PROBE_LIST"

usage() {
    cat <<'USAGE'
用法: health-probe.sh [--json] [--only <探测点>] [旗标...]

探测点: binary_alive gateway_tcp agent_socket_observe storage_ledger wal_db_sizes log_tail disk_free runtime_recovery
  runtime_recovery 仅在 CLAW_GATEWAY_TOKEN/--gateway-token/--gateway-token-file 可用时自动追加；也可 --only 单跑
退出语义: 0=通过 1=未过阈值 2=不可用（脚本整体取最坏级别；用法错误=64）

旗标（覆盖同名环境变量）:
  --claw <路径>                claw 可执行文件路径
  --gateway-addr <host:port>   网关地址
  --agent-socket <路径>        agent socket 路径
  --data-root <目录>           数据根目录
  --gateway-token <token>      网关 bearer token（也可用 CLAW_GATEWAY_TOKEN 环境变量）
  --gateway-token-file <文件>  从 FSQ_GATEWAY_TOKEN= 行读取 token（缺省 /etc/fsq-claw/gateway.env，存在且可读时）
  --runtime-url <URL>          /v1/runtime 地址（缺省 http://<gateway-addr>/v1/runtime）
  --json                       NDJSON 输出 {"probe","status","value","expected"}
  --only <探测点>              只跑一个探测点
  -h | --help                  本帮助
其余阈值与环境变量见文件头注释。
USAGE
}

while [ $# -gt 0 ]; do
    case "$1" in
        --json) JSON_MODE=1 ;;
        --only)
            [ $# -ge 2 ] || { printf '--only 需要探测点名称\n' >&2; usage >&2; exit 64; }
            ONLY_PROBE="$2"
            shift
            ;;
        --claw) [ $# -ge 2 ] && CLAW_BIN="$2" && shift ;;
        --gateway-addr) [ $# -ge 2 ] && CLAW_GATEWAY_ADDR="$2" && shift ;;
        --agent-socket) [ $# -ge 2 ] && CLAW_AGENT_SOCKET="$2" && shift ;;
        --data-root) [ $# -ge 2 ] && DATA_ROOT="$2" && PROBE_DATA_ROOT_ARGS=(--data-root "$2") && shift ;;
        --gateway-token) [ $# -ge 2 ] && CLAW_GATEWAY_TOKEN="$2" && shift ;;
        --gateway-token-file) [ $# -ge 2 ] && CLAW_GATEWAY_TOKEN_FILE="$2" && shift ;;
        --runtime-url) [ $# -ge 2 ] && CLAW_RUNTIME_URL="$2" && shift ;;
        -h | --help) usage; exit 0 ;;
        *) printf '未知参数: %s\n' "$1" >&2; usage >&2; exit 64 ;;
    esac
    shift
done

# shell 探针的日志路径；文件探针的配置与数据库覆盖由 claw probe 解析。
[ -n "$CLAW_LOGS_DIR" ] || CLAW_LOGS_DIR="$DATA_ROOT/logs"

# runtime_recovery 的 token 只从环境/文件读取，不打印；文件缺省路径仅在本机可读时生效。
if [ -z "$CLAW_GATEWAY_TOKEN" ] && [ -r "$CLAW_GATEWAY_TOKEN_FILE" ]; then
    CLAW_GATEWAY_TOKEN="$(sed -n -e 's/^[[:space:]]*FSQ_GATEWAY_TOKEN=//p' -e 's/^[[:space:]]*export[[:space:]]*FSQ_GATEWAY_TOKEN=//p' "$CLAW_GATEWAY_TOKEN_FILE" 2>/dev/null | head -n 1 | tr -d '\r\"')"
fi
if [ -n "$CLAW_GATEWAY_TOKEN" ] || [ "$ONLY_PROBE" = "runtime_recovery" ]; then
    PROBE_LIST="$BASE_PROBE_LIST runtime_recovery"
fi

# ---- 统一出口与 NDJSON 输出 -------------------------------------------------
RESULT_STATUS="" # pass | threshold | unavailable
RESULT_VALUE=""
RESULT_EXPECTED=""

# finish <退出码> <value> <expected>：设置结果全局变量并返回约定退出码
finish() {
    local code="$1"
    RESULT_VALUE="$2"
    RESULT_EXPECTED="$3"
    case "$code" in
        0) RESULT_STATUS="pass"; return 0 ;;
        1) RESULT_STATUS="threshold"; return 1 ;;
        *) RESULT_STATUS="unavailable"; return 2 ;;
    esac
}

# json_string：把任意文本转成带引号的 JSON 字符串字面量（控制字符压成空格，
#   反斜杠与双引号转义；空串输出 ""；与 claw-probe-core report::json_string 同口径）
json_string() {
    if [ -z "$1" ]; then
        printf '""'
        return
    fi
    printf '%s' "$1" |
        sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' |
        tr '\n\r\t' '   ' |
        sed -e 's/[[:cntrl:]]/ /g' -e 's/.*/"&"/'
}

emit_result() { # $1=探测点名  $2=退出码
    local tag=""
    case "$RESULT_STATUS" in
        pass) tag="PASS" ;;
        threshold) tag="THRESHOLD" ;;
        *) tag="UNAVAILABLE" ;;
    esac
    if [ "$JSON_MODE" -eq 1 ]; then
        printf '{"probe":"%s","status":"%s","value":%s,"expected":%s}\n' \
            "$1" "$RESULT_STATUS" "$(json_string "$RESULT_VALUE")" "$(json_string "$RESULT_EXPECTED")"
    else
        printf '%s %s: %s（期望: %s）\n' "$tag" "$1" "$RESULT_VALUE" "$RESULT_EXPECTED"
    fi
}

# ============================================================================
# 探测点：二进制存活（claw --version 退出 0）
# ============================================================================
probe_binary_alive() {
    local ver rc
    if ! command -v "$CLAW_BIN" >/dev/null 2>&1; then
        finish 2 "command not found: $CLAW_BIN" "$CLAW_BIN --version 退出 0"
        return 2
    fi
    # 只看 stdout：stderr 的 `[embedded]` 启动横幅不属于版本值（NDJSON value 保持纯事实）。
    ver="$("$CLAW_BIN" --version 2>/dev/null)"
    rc=$?
    if [ "$rc" -eq 0 ]; then
        finish 0 "$(printf '%s' "$ver" | head -n 1)" "$CLAW_BIN --version 退出 0"
        return 0
    fi
    finish 1 "退出码=$rc 输出=$(printf '%s' "$ver" | head -n 1)" "$CLAW_BIN --version 退出 0"
    return 1
}

# ============================================================================
# 探测点：网关端口可达（bash 内建 /dev/tcp，coreutils timeout 控制总时长）
# ============================================================================
probe_gateway_tcp() {
    local host port
    host="${CLAW_GATEWAY_ADDR%:*}"
    port="${CLAW_GATEWAY_ADDR##*:}"
    host="${host#\[}"; host="${host%\]}" # IPv6 字面量 [::1]:8080 去方括号
    if [ -z "$host" ] || [ -z "$port" ] || ! [ "$port" -gt 0 ] 2>/dev/null || ! [ "$port" -lt 65536 ] 2>/dev/null; then
        finish 2 "地址不可解析: '$CLAW_GATEWAY_ADDR'" "TCP connect $CLAW_GATEWAY_ADDR 成功"
        return 2
    fi
    if command -v timeout >/dev/null 2>&1; then
        timeout "$CLAW_PROBE_TCP_TIMEOUT_SECS" bash -c 'exec 3<>/dev/tcp/$1/$2' _ "$host" "$port" 2>/dev/null
    else
        # 无 timeout 时直连（可能长时间阻塞）；Linux 部署机与 Git Bash 均自带 timeout，
        # 此分支仅为不满足前置时的兜底。
        bash -c 'exec 3<>/dev/tcp/$1/$2' _ "$host" "$port" 2>/dev/null
    fi
    if [ $? -eq 0 ]; then
        finish 0 "connected" "TCP connect $CLAW_GATEWAY_ADDR 成功（超时 ${CLAW_PROBE_TCP_TIMEOUT_SECS}s）"
        return 0
    fi
    finish 2 "connect failed 或超时（${CLAW_PROBE_TCP_TIMEOUT_SECS}s）" "TCP connect $CLAW_GATEWAY_ADDR 成功（超时 ${CLAW_PROBE_TCP_TIMEOUT_SECS}s）"
    return 2
}

# ============================================================================
# 探测点：agent socket IPC 存活（连接后 agent.observe 往返一次）
# 协议（integrations/microduck/README.md:22-29）：每行一个 JSON-RPC 2.0 对象、
# 帧上限 65536 字节。真机骨架探测点（Git Bash 无 AF_UNIX），实现模式参照
# .tmp/stage3/sim-compat.sh:71-118。
# ============================================================================
probe_agent_socket() {
    local expected="agent.observe 往返一次且响应 id=1、无 error、result 含 session/observation/captured_ms（协议见 integrations/microduck/README.md:24）"
    if ! command -v python3 >/dev/null 2>&1; then
        finish 2 "python3 不可用（agent socket JSON-RPC 往返需要 python3）" "$expected"
        return 2
    fi
    if [ ! -S "$CLAW_AGENT_SOCKET" ]; then
        finish 2 "socket 文件不存在: $CLAW_AGENT_SOCKET" "$expected"
        return 2
    fi
    local out rc
    out="$(python3 - "$CLAW_AGENT_SOCKET" "$CLAW_PROBE_AGENT_TIMEOUT_SECS" <<'PROBE_PY' 2>&1
import json, socket, sys

path, timeout = sys.argv[1], float(sys.argv[2])
request = {"jsonrpc": "2.0", "id": 1, "method": "agent.observe"}
# 连接层失败 → 退出 5（判不可用 2）；连接已建立后任何不合规 → 退出 6/3/4（判 1）。
try:
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.settimeout(timeout)
    sock.connect(path)
except Exception as exc:
    print("CONNECT_FAIL " + repr(exc))
    raise SystemExit(5)
try:
    sock.sendall((json.dumps(request) + "\n").encode())
    buf = b""
    while b"\n" not in buf:
        chunk = sock.recv(65536)  # 帧上限 65536 字节（README.md:22）
        if not chunk:
            break
        buf += chunk
        if len(buf) > 65536:
            print("RESPONSE_OVERSIZE 响应超过 65536 字节帧上限")
            raise SystemExit(6)
finally:
    sock.close()
if not buf.strip():
    print("NO_RESPONSE 连接建立后无响应行")
    raise SystemExit(6)
try:
    reply = json.loads(buf.decode("utf-8", "replace").splitlines()[0])
except Exception as exc:
    print("RESPONSE_NOT_JSON " + repr(exc))
    raise SystemExit(6)
if reply.get("id") != 1:
    print("RESPONSE_ID_MISMATCH id=" + repr(reply.get("id")))
    raise SystemExit(6)
if "error" in reply:
    print("RPC_ERROR " + json.dumps(reply["error"], ensure_ascii=False))
    raise SystemExit(3)
result = reply.get("result") or {}
missing = [k for k in ("session", "observation", "captured_ms") if k not in result]
if missing:
    print("MISSING_FIELDS " + ",".join(missing))
    raise SystemExit(4)
print("captured_ms=" + str(result.get("captured_ms")))
PROBE_PY
)"
    rc=$?
    case "$rc" in
        0) finish 0 "$out" "$expected"; return 0 ;;
        5) finish 2 "$out（连接失败或超时：探测对象不可达）" "$expected"; return 2 ;;
        3) finish 1 "$out（服务端返回 JSON-RPC error：观测可能读取失败或已过期）" "$expected"; return 1 ;;
        4) finish 1 "$out（result 字段不完整）" "$expected"; return 1 ;;
        *) finish 1 "$out（连接已建立但响应不合规）" "$expected"; return 1 ;;
    esac
}

# ============================================================================
# 探测点 storage_ledger / wal_db_sizes：委托 `claw probe` 执行
# 台账解析、6 类合计（reservations demands、request_tails 的 remaining 与
# in_flight tail/demands、pending_main_growth）、四条 WAL 停止线与
# NDJSON/人读行全部由 claw-probe-core 产出（对拍已定等，见文件头）。
# 执行体解析顺序见文件头；全不可得时如实判 2，不伪造结果。
# ============================================================================
CLAW_PROBE_CMD=""
CLAW_PROBE_LINE_EMITTED=0

resolve_claw_probe() {
    local candidate
    for candidate in \
        "${CLAW_PROBE_BIN:-}" \
        "$SCRIPT_DIR/../bundle/bin/claw" \
        "$SCRIPT_DIR/../../bin/claw"; do
        if [ -n "$candidate" ] && [ -x "$candidate" ]; then
            CLAW_PROBE_CMD="$candidate"
            return 0
        fi
    done
    candidate="$(command -v claw 2>/dev/null || true)"
    if [ -n "$candidate" ] && [ -x "$candidate" ]; then
        CLAW_PROBE_CMD="$candidate"
        return 0
    fi
    if [ -n "$REPO_ROOT" ] && [ -x "$REPO_ROOT/target/debug/claw" ]; then
        CLAW_PROBE_CMD="$REPO_ROOT/target/debug/claw"
        return 0
    fi
    return 1
}

probe_via_claw() { # $1=探测点名（storage_ledger | wal_db_sizes）
    local probe_name="$1"
    local expected="storage_ledger / wal_db_sizes 由 claw probe（claw-probe-core）执行并判定"
    if [ -z "$CLAW_PROBE_CMD" ] && ! resolve_claw_probe; then
        finish 2 "claw probe 不可得（CLAW_PROBE_BIN 未设，包内相邻 bin/claw、PATH、target/debug/claw 均不存在）：台账解析与四条停止线无法判定" "$expected"
        return 2
    fi
    local out rc err_file=""
    local json_flag=()
    [ "$JSON_MODE" -eq 1 ] && json_flag+=(--json)
    # stdout 是探测结果（--json 时必须是纯 NDJSON）；stderr 只含启动横幅等诊断，
    # 转发到父进程 stderr，绝不并入探测值或 NDJSON 流。
    err_file="$(mktemp "${TMPDIR:-/tmp}/claw-probe-stderr.XXXXXX" 2>/dev/null || true)"
    if [ -n "$err_file" ]; then
        out="$("$CLAW_PROBE_CMD" probe "${json_flag[@]+"${json_flag[@]}"}" --only "$probe_name" "${PROBE_DATA_ROOT_ARGS[@]+"${PROBE_DATA_ROOT_ARGS[@]}"}" 2>"$err_file")"
    else
        # mktemp 不可用时不能吞掉 stderr 诊断：让子进程 stderr 直接继承父进程。
        out="$("$CLAW_PROBE_CMD" probe "${json_flag[@]+"${json_flag[@]}"}" --only "$probe_name" "${PROBE_DATA_ROOT_ARGS[@]+"${PROBE_DATA_ROOT_ARGS[@]}"}")"
    fi
    rc=$?
    case "$rc" in
        0 | 1 | 2)
            # 行格式（NDJSON / 人读）由 claw probe 按 --json 产出，原样透传；
            # 必须恰好一行，否则下游 --json 合同被破坏。
            if [ -z "$out" ] || [[ "$out" == *$'\n'* ]]; then
                [ -n "$err_file" ] && [ -s "$err_file" ] && cat "$err_file" >&2
                [ -n "$err_file" ] && rm -f "$err_file"
                if [ -z "$out" ]; then
                    finish 2 "claw probe 无输出（退出码 $rc）" "$expected"
                else
                    finish 2 "claw probe 输出多行（退出码 $rc）" "$expected"
                fi
                return 2
            fi
            CLAW_PROBE_LINE_EMITTED=1
            printf '%s\n' "$out"
            [ -n "$err_file" ] && [ -s "$err_file" ] && cat "$err_file" >&2
            [ -n "$err_file" ] && rm -f "$err_file"
            return "$rc"
            ;;
        *)
            # 用法错/执行体自身失败（退出码非 0/1/2）：显式判不可用，不静默降级
            local err_text=""
            [ -n "$err_file" ] && [ -s "$err_file" ] && err_text="$(cat "$err_file")"
            [ -n "$err_file" ] && rm -f "$err_file"
            finish 2 "claw probe 执行异常（退出码 $rc）: $out ${err_text:+stderr=$err_text}" "$expected"
            return 2
            ;;
    esac
}

# ============================================================================
# 探测点：运行时存储恢复状态（/v1/runtime 的 mode/reconciliation_required）
# P0 修复：storage_recovery 时其它七点仍可能全 PASS，必须显式把
# reconciliation_required=true 判为 threshold，不能把“需要人工恢复”报健康。
# ============================================================================
probe_runtime_recovery() {
    local expected="GET /v1/runtime 200 且 mode != storage_recovery、reconciliation_required=false"
    if ! command -v python3 >/dev/null 2>&1; then
        finish 2 "python3 不可用（runtime_recovery 需要 python3）" "$expected"
        return 2
    fi
    if [ -z "$CLAW_GATEWAY_TOKEN" ]; then
        finish 2 "无网关 token（设置 CLAW_GATEWAY_TOKEN 或 --gateway-token-file）" "$expected"
        return 2
    fi
    local url="${CLAW_RUNTIME_URL:-http://${CLAW_GATEWAY_ADDR}/v1/runtime}"
    local out rc
    out="$(CLAW_RUNTIME_URL="$url" CLAW_GATEWAY_TOKEN="$CLAW_GATEWAY_TOKEN" CLAW_PROBE_RUNTIME_TIMEOUT_SECS="$CLAW_PROBE_RUNTIME_TIMEOUT_SECS" python3 - <<'PROBE_PY' 2>/dev/null
import json, os, sys, urllib.error, urllib.request
url = os.environ["CLAW_RUNTIME_URL"]
token = os.environ["CLAW_GATEWAY_TOKEN"]
try:
    timeout = float(os.environ.get("CLAW_PROBE_RUNTIME_TIMEOUT_SECS", "5"))
except ValueError:
    timeout = 5.0
request = urllib.request.Request(url, headers={"Authorization": "Bearer " + token})
try:
    with urllib.request.urlopen(request, timeout=timeout) as response:
        code = response.status
        body = response.read(65536).decode("utf-8", "replace")
except urllib.error.HTTPError as error:
    print("HTTP_%s" % error.code)
    sys.exit(2)
except Exception as error:
    print("UNAVAILABLE %s" % error.__class__.__name__)
    sys.exit(2)
if code != 200:
    print("HTTP_%s" % code)
    sys.exit(2)
try:
    data = json.loads(body)
except Exception:
    print("INVALID_JSON")
    sys.exit(2)
mode = str(data.get("mode", ""))
reconciliation = data.get("reconciliation_required")
if mode == "storage_recovery" or reconciliation is True:
    print("RECOVERY_REQUIRED mode=%s reconciliation_required=%s" % (mode or "-", str(reconciliation).lower()))
    sys.exit(1)
print("runtime mode=%s reconciliation_required=%s" % (mode or "ok", str(reconciliation).lower()))
sys.exit(0)
PROBE_PY
)"; rc=$?
    case "$rc" in
        0) finish 0 "$out" "$expected"; return 0 ;;
        1) finish 1 "$out" "$expected"; return 1 ;;
        *) finish 2 "$out" "$expected"; return 2 ;;
    esac
}

# ============================================================================
# 探测点：审计/诊断日志尾部可读
# audit.jsonl 缺失 = 运行时尚未运行过 = 不可用(2)；诊断日志按日期滚动，缺失时
# 如实上报 diagnostic=none 不判失败。python3 缺失时只做可读性检查（如实降级）。
# ============================================================================
probe_log_tail() {
    local audit="$CLAW_LOGS_DIR/audit.jsonl"
    local expected="audit.jsonl 存在、尾部可读且尾行为合法 JSON；最新诊断日志尾部可读（诊断日志缺失如实上报 none）"
    if [ ! -f "$audit" ]; then
        finish 2 "审计日志不存在: $audit（运行时尚未运行过或日志目录配置不符）" "$expected"
        return 2
    fi
    local summary="" worst=0
    if [ ! -s "$audit" ]; then
        summary="audit.jsonl 空文件"
        worst=1
    elif command -v python3 >/dev/null 2>&1; then
        if python3 -c '
import json, sys
lines = [l for l in open(sys.argv[1], "r", encoding="utf-8", errors="replace") if l.strip()]
if not lines:
    raise SystemExit(1)
json.loads(lines[-1])
' "$audit" 2>/dev/null; then
            summary="audit.jsonl 尾行 JSON 合法"
        else
            summary="audit.jsonl 尾行不是合法 JSON"
            worst=1
        fi
    else
        summary="audit.jsonl 尾部可读（python3 缺失，未做尾行 JSON 校验）"
    fi
    local latest_diag
    latest_diag="$(find "$CLAW_LOGS_DIR" -maxdepth 1 -name 'claw-diagnostic-*.jsonl' -type f 2>/dev/null | sort | tail -n 1)"
    if [ -n "$latest_diag" ]; then
        if [ -s "$latest_diag" ] && [ -r "$latest_diag" ]; then
            summary="$summary；诊断日志 $(basename "$latest_diag") 尾部可读"
        else
            summary="$summary；诊断日志 $(basename "$latest_diag") 空或不可读"
            [ "$worst" -eq 0 ] && worst=1
        fi
    else
        summary="$summary；诊断日志=none（目录下暂无 claw-diagnostic-*.jsonl）"
    fi
    finish "$worst" "$summary" "$expected"
    return "$worst"
}

# ============================================================================
# 探测点：磁盘水位（数据分区空闲 ≥ CLAW_PROBE_MIN_FREE_MIB，与 preflight.sh 同口径）
# ============================================================================
probe_disk_free() {
    local expected="$DATA_ROOT 所在分区空闲 ≥ ${CLAW_PROBE_MIN_FREE_MIB}MiB"
    if [ ! -e "$DATA_ROOT" ]; then
        finish 2 "数据根不存在: $DATA_ROOT" "$expected"
        return 2
    fi
    local free_mib
    free_mib="$(df -Pm -- "$DATA_ROOT" 2>/dev/null | awk 'NR==2 {print $4}')"
    case "$free_mib" in
        '' | *[!0-9]*)
            finish 2 "df 输出不可解析（分区: $DATA_ROOT，得到: '${free_mib:-空}'）" "$expected"
            return 2
            ;;
    esac
    if [ "$free_mib" -ge "$CLAW_PROBE_MIN_FREE_MIB" ]; then
        finish 0 "空闲 ${free_mib}MiB ≥ ${CLAW_PROBE_MIN_FREE_MIB}MiB" "$expected"
        return 0
    fi
    finish 1 "空闲 ${free_mib}MiB < ${CLAW_PROBE_MIN_FREE_MIB}MiB" "$expected"
    return 1
}

# ---- 调度器 -----------------------------------------------------------------
WORST=0 # 0=全通过 1=有 threshold 2=有 unavailable

run_probe() { # $1=探测点名
    case "$1" in
        binary_alive) probe_binary_alive ;;
        gateway_tcp) probe_gateway_tcp ;;
        agent_socket_observe) probe_agent_socket ;;
        storage_ledger) probe_via_claw "$1" ;;
        wal_db_sizes) probe_via_claw "$1" ;;
        log_tail) probe_log_tail ;;
        disk_free) probe_disk_free ;;
        runtime_recovery) probe_runtime_recovery ;;
        *) return 0 ;; # 名单合法性已在入口校验，此分支不应到达
    esac
    local rc=$?
    if [ "$CLAW_PROBE_LINE_EMITTED" -eq 1 ]; then
        CLAW_PROBE_LINE_EMITTED=0 # 行已由 claw probe 原样透传，不再 emit_result
    else
        emit_result "$1" "$rc"
    fi
    if [ "$rc" -eq 2 ]; then
        WORST=2
    elif [ "$rc" -eq 1 ] && [ "$WORST" -lt 2 ]; then
        WORST=1
    fi
    return 0
}

# ---- 入口校验与主流程 -------------------------------------------------------
if [ -n "$ONLY_PROBE" ]; then
    case " $PROBE_LIST " in
        *" $ONLY_PROBE "*) ;;
        *) printf '未知探测点: %s\n可选: %s\n' "$ONLY_PROBE" "$PROBE_LIST" >&2; exit 64 ;;
    esac
    run_probe "$ONLY_PROBE"
else
    # --json 模式输出纯 NDJSON：人读标题/汇总行只在人读模式下输出，避免污染 NDJSON 流
    if [ "$JSON_MODE" -ne 1 ]; then
        printf '== 多点健康探测（缺省口径见文件头出处注释）==\n'
    fi
    for probe_name in $PROBE_LIST; do
        run_probe "$probe_name"
    done
    if [ "$JSON_MODE" -ne 1 ]; then
        printf '== 汇总 ==\n'
    fi
fi

exit "$WORST"
