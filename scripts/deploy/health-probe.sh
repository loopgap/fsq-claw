#!/usr/bin/env bash
# ============================================================================
# health-probe.sh —— 多点健康探测（部署包自检 + Radxa Zero 3W 真机运行期）
#
# 统一退出语义（每个探测点独立判定）：
#   0 = 通过          探测对象可达，且满足期望/阈值
#   1 = 未过阈值      探测对象可达，但期望或阈值未满足
#   2 = 不可用        探测对象不存在、无法连接、或本机缺探测所需工具
# 脚本整体退出码：任一探测点为 2 → 整体 2；否则任一为 1 → 整体 1；
#                 全部通过 → 整体 0；用法错误 → 64。
#
# 探测点（--only <名称> 可单跑一个）：
#   binary_alive          claw --version 退出 0（claw CLI 声明 --version，src/cli.rs:11）
#   gateway_tcp           网关端口 TCP 可连接（地址参数化）
#   agent_socket_observe  agent socket 连接后 agent.observe 往返一次
#   storage_ledger        .claw-storage-ledger.json 可解析且按运行时口径求和 reserved_bytes
#   wal_db_sizes          WAL 与数据库文件尺寸对阈值（单库软/硬线 + 两库合计软/硬线）
#   log_tail              审计/诊断日志尾部可读
#   disk_free             数据分区磁盘水位
#
# --json 输出：每个探测点一行 NDJSON，字段 {"probe","status","value","expected"}；
#   status 取值 pass / threshold / unavailable，与退出码 0 / 1 / 2 一一对应。
#
# 缺省值出处口径（全部可用环境变量覆盖；命令行旗标优先级最高）：
#   CLAW_BIN=claw
#       claw CLI 支持旗标 --version（src/cli.rs:11）。
#   CLAW_GATEWAY_ADDR=127.0.0.1:8080
#       服务默认监听地址（services/gateway-rust/README.md:5）；部署侧用
#       FSQ_GATEWAY_LISTEN 改监听后须显式传入新地址。
#   CLAW_AGENT_SOCKET=/run/robotd.sock
#       取自既有联调路径（.tmp/stage3/sim-compat.sh:68）；部署配置可改。
#   CLAW_DATA_ROOT=memory
#       workspace.memory_dir 缺省 "memory"（crates/claw-config/src/constants.rs:42），
#       相对部署根目录；不在部署根运行时须显式传参。
#   CLAW_MEMORY_DB=$CLAW_DATA_ROOT/memory.db
#       memory.path 缺省 "memory.db"（constants.rs:36）。注意生产装配里
#       workspace.memory_dir 与 memory.path 是两个独立配置
#       （crates/claw-runtime/src/services.rs:164-175），分离部署须显式传本变量。
#   CLAW_GRAPH_DB=$CLAW_DATA_ROOT/graph-checkpoints.db
#       生产存储布局（services.rs:175）。
#   CLAW_LOGS_DIR=$CLAW_DATA_ROOT/logs
#       workspace.logs_dir 缺省 "logs"（constants.rs:45）。
#   CLAW_PROBE_MIN_FREE_MIB=512
#       本部署任务书预检口径"数据分区空闲 ≥512MiB"，与 preflight.sh 同一水位。
#   CLAW_PROBE_MAX_DB_BYTES=134217728（128 MiB）
#       仓库 StorageLimits.memory_db_bytes / graph_db_bytes 缺省值
#       （crates/claw-api/src/budget.rs:48-49）。探针是外部观察护栏：与运行时
#       内部停止线同一量级，但语义不同——探针只上报，不处置。
#   CLAW_PROBE_WAL_PER_DB_SOFT_BYTES=25165824（24 MiB）
#       单库 WAL 软停止线：StorageLimits.wal_per_database_soft_bytes 缺省值
#       （crates/claw-api/src/budget.rs:52："任一数据库普通 WAL 上限"）。运行时
#       仅对普通写入生效（storage_budget.rs:561-582），恢复写入不受此线限制，
#       恢复窗口内探针会如实上报越线，交裁决者判断。
#   CLAW_PROBE_MAX_WAL_BYTES=33554432（32 MiB）
#       单库 WAL 硬停止线：StorageLimits.wal_per_database_hard_bytes 缺省值
#       （budget.rs:53："任一数据库含恢复预约在内的 WAL 上限"）。运行时判超
#       storage_budget.rs:544-560。（此前文件头误注为 wal_soft_bytes——那是
#       两库合计线不是单库线，数值同为 32 MiB 纯属缺省巧合。）
#   CLAW_PROBE_WAL_COMBINED_SOFT_BYTES=33554432（32 MiB）
#       两库合计 WAL 软停止线：StorageLimits.wal_soft_bytes 缺省值（budget.rs:50
#       "组合 WAL 达到此上限时正常写入停止"）。运行时判超 storage_budget.rs:531/535。
#   CLAW_PROBE_WAL_COMBINED_HARD_BYTES=67108864（64 MiB）
#       两库合计 WAL 硬停止线 = wal_soft_bytes + wal_reserve_bytes
#       （budget.rs:50-51 缺省 32+32 MiB；运行时合成于 storage_budget.rs:489-492、
#       判超于 :531-536，覆盖恢复与清理预留）。
#       四条 WAL 停止线比较符与运行时一致：严格大于判超，恰在线上不判
#       （storage_budget.rs:531/544/563/574 均为 >）。探针只观测实际文件，
#       运行时对 actual+reservation 求值——探针越线则运行时必已越线；
#       探针未越线不代表运行时未越线（预约可能补足差额）。
#   CLAW_PROBE_LEDGER_MAX_RESERVED_BYTES=0
#       0 = 不设 reserved_bytes 上限，只要求台账可解析且按运行时口径可求和；
#       >0 时求和结果超出判 1。求和口径 = 运行时 reserved_bytes
#       （storage_budget.rs:250-268 调 ledger_usage:1515-1547）：reservations
#       全部 demand（:1518-1521）+ request_tails 的 remaining（:1523-1524）与
#       in_flight 的 tail（:1525-1532）及 demands（:1533-1536）+
#       pending_main_growth（:1542-1545）。
#   CLAW_PROBE_TCP_TIMEOUT_SECS=5
#   CLAW_PROBE_AGENT_TIMEOUT_SECS=5
#
# 依赖说明：
#   bash（/dev/tcp 用于 TCP 探测）、coreutils（df/wc/head/tail/sort）。
#   python3 仅三个探测点需要：agent_socket_observe（Unix socket JSON-RPC 往返）、
#   storage_ledger（JSON 解析）、log_tail（审计尾行 JSON 校验）。python3 缺失时
#   这三个探测点如实降级（不可用或仅做可读性检查），不伪造结果。
#
# 覆盖状态（诚实登记）：文件与 TCP 类探测点可在宿主实测；agent_socket_observe
#   依赖 Unix socket，宿主 Windows/Git Bash 无法实测，属真机骨架探测点，
#   首验须在 Radxa 真机完成（integrations/microduck/README.md:3 的 --fake 限制
#   移除前置逐项落实之前，agent socket 探针只对 --fake 实例有意义）。
# ============================================================================
set -u

# ---- 缺省值（文件头已注明出处口径；旗标可覆盖）------------------------------
CLAW_BIN="${CLAW_BIN:-claw}"
CLAW_GATEWAY_ADDR="${CLAW_GATEWAY_ADDR:-127.0.0.1:8080}"
CLAW_AGENT_SOCKET="${CLAW_AGENT_SOCKET:-/run/robotd.sock}"
CLAW_DATA_ROOT="${CLAW_DATA_ROOT:-memory}"
CLAW_MEMORY_DB="${CLAW_MEMORY_DB:-}"
CLAW_GRAPH_DB="${CLAW_GRAPH_DB:-}"
CLAW_LOGS_DIR="${CLAW_LOGS_DIR:-}"
CLAW_PROBE_MIN_FREE_MIB="${CLAW_PROBE_MIN_FREE_MIB:-512}"
CLAW_PROBE_MAX_DB_BYTES="${CLAW_PROBE_MAX_DB_BYTES:-134217728}"
CLAW_PROBE_MAX_WAL_BYTES="${CLAW_PROBE_MAX_WAL_BYTES:-33554432}"
CLAW_PROBE_WAL_PER_DB_SOFT_BYTES="${CLAW_PROBE_WAL_PER_DB_SOFT_BYTES:-25165824}"
CLAW_PROBE_WAL_COMBINED_SOFT_BYTES="${CLAW_PROBE_WAL_COMBINED_SOFT_BYTES:-33554432}"
CLAW_PROBE_WAL_COMBINED_HARD_BYTES="${CLAW_PROBE_WAL_COMBINED_HARD_BYTES:-67108864}"
CLAW_PROBE_LEDGER_MAX_RESERVED_BYTES="${CLAW_PROBE_LEDGER_MAX_RESERVED_BYTES:-0}"
CLAW_PROBE_TCP_TIMEOUT_SECS="${CLAW_PROBE_TCP_TIMEOUT_SECS:-5}"
CLAW_PROBE_AGENT_TIMEOUT_SECS="${CLAW_PROBE_AGENT_TIMEOUT_SECS:-5}"

JSON_MODE=0
ONLY_PROBE=""

# ---- 探测点名单与用法 -------------------------------------------------------
PROBE_LIST="binary_alive gateway_tcp agent_socket_observe storage_ledger wal_db_sizes log_tail disk_free"

usage() {
    cat <<'USAGE'
用法: health-probe.sh [--json] [--only <探测点>] [旗标...]

探测点: binary_alive gateway_tcp agent_socket_observe storage_ledger wal_db_sizes log_tail disk_free
退出语义: 0=通过 1=未过阈值 2=不可用（脚本整体取最坏级别；用法错误=64）

旗标（覆盖同名环境变量）:
  --claw <路径>                claw 可执行文件路径
  --gateway-addr <host:port>   网关地址
  --agent-socket <路径>        agent socket 路径
  --data-root <目录>           数据根目录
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
        --data-root) [ $# -ge 2 ] && CLAW_DATA_ROOT="$2" && shift ;;
        -h | --help) usage; exit 0 ;;
        *) printf '未知参数: %s\n' "$1" >&2; usage >&2; exit 64 ;;
    esac
    shift
done

# 派生路径（显式环境变量优先于数据根派生）
[ -n "$CLAW_MEMORY_DB" ] || CLAW_MEMORY_DB="$CLAW_DATA_ROOT/memory.db"
[ -n "$CLAW_GRAPH_DB" ] || CLAW_GRAPH_DB="$CLAW_DATA_ROOT/graph-checkpoints.db"
[ -n "$CLAW_LOGS_DIR" ] || CLAW_LOGS_DIR="$CLAW_DATA_ROOT/logs"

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

# json_string：把任意文本转成带引号的 JSON 字符串字面量
# （先转义反斜杠与双引号；再把换行/回车/制表符压成空格保证单行，其余 C0 控制字符
#   与 DEL 也压成空格——探测对象输出 ANSI 转义横幅等控制字符时，若原样进 NDJSON
#   会让下游 json.loads 报 Invalid control character；空串直接输出 ""，否则后续
#   sed 无输入行会产生空输出）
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

# file_size_bytes <路径>：输出字节数，失败输出空串
file_size_bytes() {
    wc -c < "$1" 2>/dev/null | tr -d '[:space:]'
}

# ============================================================================
# 探测点 1：二进制存活（claw --version 退出 0）
# ============================================================================
probe_binary_alive() {
    local ver rc
    if ! command -v "$CLAW_BIN" >/dev/null 2>&1; then
        finish 2 "command not found: $CLAW_BIN" "$CLAW_BIN --version 退出 0"
        return 2
    fi
    ver="$("$CLAW_BIN" --version 2>&1)"
    rc=$?
    if [ "$rc" -eq 0 ]; then
        finish 0 "$(printf '%s' "$ver" | head -n 1)" "$CLAW_BIN --version 退出 0"
        return 0
    fi
    finish 1 "退出码=$rc 输出=$(printf '%s' "$ver" | head -n 1)" "$CLAW_BIN --version 退出 0"
    return 1
}

# ============================================================================
# 探测点 2：网关端口可达（TCP 连接探测，地址参数化）
# bash 内建 /dev/tcp 建立 TCP 连接，外层 coreutils timeout 控制总时长。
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
# 探测点 3：agent socket IPC 存活（连接后 agent.observe 往返一次）
# 协议（integrations/microduck/README.md:22-29）：每行一个 JSON-RPC 2.0 对象、
# 请求 id 为非负整数、响应原样返回 id、帧上限 65536 字节；agent.observe 的
# result 含 session、observation、captured_ms。实现模式参照无体 IPC 探针
# （.tmp/stage3/sim-compat.sh:71-118：python3 AF_UNIX + sendall + 按行收帧）。
# 真机骨架探测点：宿主 Git Bash 无 AF_UNIX，本函数只能在 Linux 实测；
# agent socket 仅供受控测试环境（--fake 限制未移除前，README.md:3/:31）。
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
# 连接层失败（无法建立连接/连接超时）→ 退出 5，bash 判不可用(2)。
try:
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.settimeout(timeout)
    sock.connect(path)
except Exception as exc:
    print("CONNECT_FAIL " + repr(exc))
    raise SystemExit(5)
# 连接已建立：之后任何不合规都属"可达但期望未满足"→ 退出 6，bash 判未过阈值(1)。
# 覆盖：发送/接收 I/O 故障、响应超 65536 字节帧上限、无响应行、响应非 JSON、
# 响应 id≠1；服务端 JSON-RPC error(3) 与 result 缺字段(4) 同判未过阈值。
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
# 探测点 4：存储台账快照（.claw-storage-ledger.json 可解析且按运行时口径求和
# reserved_bytes）
# 事实依据：台账文件不含顶层 reserved_bytes 字段——运行时的 reserved_bytes 是
# 计算值：StorageBudget::status（crates/claw-runtime/src/storage_budget.rs:250-268）
# 先 ledger_usage(Usage::default(), &ledger)（:256）再 Usage::total()（:257，
# 6 类合计 :1351-1356）。ledger_usage（storage_budget.rs:1515-1547）对台账求和的
# 组成项：reservations 全部 StorageDemand.bytes（:1518-1521）；request_tails 每条
# TailRecord 的 remaining.memory_bytes/graph_bytes（:1523-1524）与 in_flight 每个
# 分配的 tail.memory_bytes/graph_bytes（:1525-1532）及 demands[].bytes
# （:1533-1536）；pending_main_growth 全部值（:1542-1545）。
# 本探测点按同一口径求和——此前只累加 reservations 漏算请求预留（已复现误判：
# 台账含 1MiB 请求尾、阈值 512KiB 时输出 reserved_bytes=0 并通过），现补齐
# 全口径。台账结构（storage_budget.rs:44-62）：request_tails（:48-49）与
# pending_main_growth（:52-53）为 serde 缺省空、可缺席；TailRecord 见 :76-92、
# TailSlice 见 :94-103、RequestWalTail 见 crates/claw-api/src/storage_budget.rs:30-36
# （memory_bytes/graph_bytes 必填 u64）。version≠2 时运行时要求 exclusive
# migration（storage_budget.rs:441-444），台账自身硬上限 256 KiB
# （storage_budget.rs:452-454）。
# ============================================================================
probe_storage_ledger() {
    local ledger="$CLAW_DATA_ROOT/.claw-storage-ledger.json"
    local expected="$ledger 可解析、version=2 且 reserved_bytes 组成项（reservations demands、request_tails 的 remaining 与 in_flight tail/demands、pending_main_growth）均为非负整数"
    if ! command -v python3 >/dev/null 2>&1; then
        finish 2 "python3 不可用（台账 JSON 解析需要 python3）" "$expected"
        return 2
    fi
    if [ ! -f "$ledger" ]; then
        finish 2 "台账文件不存在: $ledger（运行时尚未运行过或数据根配置不符）" "$expected"
        return 2
    fi
    local out rc
    out="$(python3 - "$ledger" "$CLAW_PROBE_LEDGER_MAX_RESERVED_BYTES" <<'LEDGER_PY' 2>&1
import json, sys

path, max_reserved = sys.argv[1], int(sys.argv[2])

def fail(code, message):
    print(message)
    raise SystemExit(code)

def nonneg_int(value):
    # 运行时这些字段全是 u64（serde 拒绝负数/布尔/浮点），探针按同口径校验
    return isinstance(value, int) and not isinstance(value, bool) and value >= 0

def tail_bytes(value, where):
    # RequestWalTail = {"memory_bytes","graph_bytes"}，两字段必填非负整数
    # （crates/claw-api/src/storage_budget.rs:30-36）
    if not isinstance(value, dict):
        fail(8, "TAIL_NOT_OBJECT " + where)
    memory = value.get("memory_bytes")
    graph = value.get("graph_bytes")
    if not nonneg_int(memory) or not nonneg_int(graph):
        fail(8, "TAIL_BYTES_INVALID " + where)
    return memory + graph

try:
    raw = open(path, "rb").read()
except OSError as exc:
    fail(5, "READ_FAIL " + repr(exc))
if len(raw) > 256 * 1024:
    fail(6, "LEDGER_OVERSIZE " + str(len(raw)) + " > 262144")
try:
    ledger = json.loads(raw.decode("utf-8"))
except Exception as exc:
    fail(7, "PARSE_FAIL " + repr(exc))
version = ledger.get("version")
if version != 2:
    fail(8, "LEDGER_VERSION " + str(version) + "（运行时要求 version=2）")
reservations = ledger.get("reservations")
if not isinstance(reservations, dict):
    fail(8, "RESERVATIONS_NOT_OBJECT")

total = 0       # 运行时 reserved_bytes 口径（storage_budget.rs:1515-1547 → total:1351-1356）
demand_count = 0
entry_count = 0 # 运行时 StorageStatus.reservations 口径（ledger_entries:1474-1486）

for db, demands in sorted(reservations.items()):
    if not isinstance(demands, list):
        fail(8, "DEMANDS_NOT_LIST " + db)
    for demand in demands:
        b = demand.get("bytes") if isinstance(demand, dict) else None
        if not nonneg_int(b):
            fail(8, "DEMAND_BYTES_INVALID " + db)
        total += b
        demand_count += 1
entry_count += len(reservations)

# request_tails：serde 缺省空、可缺席（storage_budget.rs:48-49）；求和见
# ledger_usage（storage_budget.rs:1522-1538）
request_tails = ledger.get("request_tails", {})
if not isinstance(request_tails, dict):
    fail(8, "REQUEST_TAILS_NOT_OBJECT")
for trace, record in sorted(request_tails.items()):
    if not isinstance(record, dict):
        fail(8, "TAIL_RECORD_NOT_OBJECT " + trace)
    total += tail_bytes(record.get("remaining"), trace + "/remaining")
    in_flight = record.get("in_flight")
    if not isinstance(in_flight, dict):
        fail(8, "IN_FLIGHT_NOT_OBJECT " + trace)
    for alloc_id, allocation in sorted(in_flight.items()):
        where = trace + "/" + alloc_id
        if not isinstance(allocation, dict):
            fail(8, "ALLOCATION_NOT_OBJECT " + where)
        total += tail_bytes(allocation.get("tail"), where + "/tail")
        demands = allocation.get("demands")
        if not isinstance(demands, list):
            fail(8, "DEMANDS_NOT_LIST " + where)
        for demand in demands:
            b = demand.get("bytes") if isinstance(demand, dict) else None
            if not nonneg_int(b):
                fail(8, "DEMAND_BYTES_INVALID " + where)
            total += b
            demand_count += 1
    entry_count += 1 + len(in_flight)

# pending_main_growth：serde 缺省空、可缺席（storage_budget.rs:52-53）；
# 求和见 ledger_usage（storage_budget.rs:1542-1545）
pending_main_growth = ledger.get("pending_main_growth", {})
if not isinstance(pending_main_growth, dict):
    fail(8, "PENDING_MAIN_GROWTH_NOT_OBJECT")
for key, value in sorted(pending_main_growth.items()):
    if not nonneg_int(value):
        fail(8, "PENDING_GROWTH_INVALID " + key)
    total += value

if max_reserved > 0 and total > max_reserved:
    fail(9, "RESERVED_EXCEED " + str(total) + " > " + str(max_reserved))
print(
    "reserved_bytes=" + str(total)
    + " reservations=" + str(entry_count)
    + " demands=" + str(demand_count)
)
LEDGER_PY
)"
    rc=$?
    case "$rc" in
        0) finish 0 "$out" "$expected"; return 0 ;;
        5) finish 2 "$out" "$expected"; return 2 ;; # 文件存在但读取失败 = 不可用
        9) finish 1 "$out（超过 CLAW_PROBE_LEDGER_MAX_RESERVED_BYTES 上限）" "$expected（reserved_bytes ≤ ${CLAW_PROBE_LEDGER_MAX_RESERVED_BYTES}）"; return 1 ;;
        *) finish 1 "$out" "$expected"; return 1 ;; # 超尺寸/解析失败/版本错/结构错 = 触及对象但期望未满足
    esac
}

# ============================================================================
# 探测点 5：WAL 与数据库文件尺寸对阈值（单库软/硬线 + 两库合计软/硬线）
# 数据库路径为生产布局（services.rs:164-191）：memory db = config.memory.path、
# graph db = <数据根>/graph-checkpoints.db、WAL sidecar = <db>-wal。
# 数据库主文件缺失 = 运行时尚未初始化 = 不可用(2)；WAL sidecar 缺失属正常
# （SQLite 干净关闭时可删除），按 0 字节计。
# 停止线口径与运行时 check_capacity（storage_budget.rs:480-645）一致，四条线
# 全部为"严格大于判超、恰在线上不判"（:531/544/563/574 均为 >）：
#   单库软线 wal_per_database_soft_bytes（budget.rs:52）——普通写入对单库的
#     停止线（:561-582，仅对普通写入生效，恢复写入不受限）；
#   单库硬线 wal_per_database_hard_bytes（budget.rs:53）——含恢复预约的单库
#     停止线（:544-560）；
#   合计软线 wal_soft_bytes（budget.rs:50）——两库合计越线时正常写入停止
#     （:531/535）；合计硬线 = wal_soft_bytes + wal_reserve_bytes
#     （budget.rs:50-51，运行时合成于 :489-492、判超于 :531-536）——覆盖
#     恢复与清理预留。此前本探测点只逐文件比 32MiB、漏掉两库合计限制
#     （已复现误判：两 WAL 各 20MiB 合计 40MiB > 合计软线 32MiB 仍通过）。
# 探针只观测实际文件，运行时对 actual+reservation 求值（usage ≥ actual）：
# 探针越线则运行时必已越线；探针未越线不代表运行时未越线。探针只上报不处置。
# ============================================================================
probe_wal_db_sizes() {
    local summary="" crossed="" bad=0 missing_db="" size f
    local mem_wal=0 graph_wal=0 total_wal
    local expected="每个数据库文件 ≤ ${CLAW_PROBE_MAX_DB_BYTES} 字节；每个 WAL ≤ ${CLAW_PROBE_WAL_PER_DB_SOFT_BYTES} 字节（单库软线）且 ≤ ${CLAW_PROBE_MAX_WAL_BYTES} 字节（单库硬线）；两库合计 ≤ ${CLAW_PROBE_WAL_COMBINED_SOFT_BYTES} 字节（合计软线）且 ≤ ${CLAW_PROBE_WAL_COMBINED_HARD_BYTES} 字节（合计硬线）"
    for f in "$CLAW_MEMORY_DB" "$CLAW_GRAPH_DB"; do
        if [ ! -f "$f" ]; then
            missing_db="$missing_db $f"
            continue
        fi
        size="$(file_size_bytes "$f")"
        if [ -z "$size" ]; then
            finish 2 "文件尺寸不可读: $f" "$expected"
            return 2
        fi
        summary="$summary $(basename "$f")=${size}B"
        [ "$size" -gt "$CLAW_PROBE_MAX_DB_BYTES" ] && bad=1
    done
    if [ -n "$missing_db" ]; then
        finish 2 "数据库文件缺失:$missing_db（运行时尚未初始化或路径配置不符）" "$expected"
        return 2
    fi
    for f in "$CLAW_MEMORY_DB-wal" "$CLAW_GRAPH_DB-wal"; do
        if [ -f "$f" ]; then
            size="$(file_size_bytes "$f")"
            if [ -z "$size" ]; then
                finish 2 "文件尺寸不可读: $f" "$expected"
                return 2
            fi
            summary="$summary $(basename "$f")=${size}B"
            if [ "$f" = "$CLAW_MEMORY_DB-wal" ]; then
                mem_wal="$size"
            else
                graph_wal="$size"
            fi
            if [ "$size" -gt "$CLAW_PROBE_WAL_PER_DB_SOFT_BYTES" ]; then
                bad=1
                crossed="$crossed $(basename "$f")=${size}B>单库软线${CLAW_PROBE_WAL_PER_DB_SOFT_BYTES}"
            fi
            if [ "$size" -gt "$CLAW_PROBE_MAX_WAL_BYTES" ]; then
                bad=1
                crossed="$crossed $(basename "$f")=${size}B>单库硬线${CLAW_PROBE_MAX_WAL_BYTES}"
            fi
        else
            summary="$summary $(basename "$f")=0B(缺失)"
        fi
    done
    total_wal=$((mem_wal + graph_wal))
    summary="$summary 两库合计=${total_wal}B"
    if [ "$total_wal" -gt "$CLAW_PROBE_WAL_COMBINED_SOFT_BYTES" ]; then
        bad=1
        crossed="$crossed 两库合计${total_wal}B>合计软线${CLAW_PROBE_WAL_COMBINED_SOFT_BYTES}"
    fi
    if [ "$total_wal" -gt "$CLAW_PROBE_WAL_COMBINED_HARD_BYTES" ]; then
        bad=1
        crossed="$crossed 两库合计${total_wal}B>合计硬线${CLAW_PROBE_WAL_COMBINED_HARD_BYTES}"
    fi
    if [ "$bad" -eq 1 ]; then
        finish 1 "超限:$crossed（$summary）" "$expected"
        return 1
    fi
    finish 0 "$summary" "$expected"
    return 0
}

# ============================================================================
# 探测点 6：审计/诊断日志尾部可读
# 审计日志 = logs_dir/audit.jsonl（services.rs:642-643，结构化 JSONL）；
# 诊断日志 = logs_dir/claw-diagnostic-YYYY-MM-DD.jsonl（logging.rs:217）。
# audit.jsonl 缺失 = 运行时从未运行过 = 不可用(2)；诊断日志按日期滚动，
# 当天没有属正常，缺失时如实上报 diagnostic=none 不判失败。
# python3 可用时对 audit.jsonl 尾行做 JSON 校验（尾行损坏判 1），
# 缺失时只做可读性检查（如实降级，不伪造 JSON 校验结论）。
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
# 探测点 7：磁盘水位（数据分区空闲 ≥ CLAW_PROBE_MIN_FREE_MIB）
# 与 preflight.sh 同一口径（512 MiB），探测对象是数据根所在分区。
# ============================================================================
probe_disk_free() {
    local expected="$CLAW_DATA_ROOT 所在分区空闲 ≥ ${CLAW_PROBE_MIN_FREE_MIB}MiB"
    if [ ! -e "$CLAW_DATA_ROOT" ]; then
        finish 2 "数据根不存在: $CLAW_DATA_ROOT" "$expected"
        return 2
    fi
    local free_mib
    free_mib="$(df -Pm -- "$CLAW_DATA_ROOT" 2>/dev/null | awk 'NR==2 {print $4}')"
    case "$free_mib" in
        '' | *[!0-9]*)
            finish 2 "df 输出不可解析（分区: $CLAW_DATA_ROOT，得到: '${free_mib:-空}'）" "$expected"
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
        storage_ledger) probe_storage_ledger ;;
        wal_db_sizes) probe_wal_db_sizes ;;
        log_tail) probe_log_tail ;;
        disk_free) probe_disk_free ;;
        *) return 0 ;; # 名单合法性已在入口校验，此分支不应到达
    esac
    local rc=$?
    emit_result "$1" "$rc"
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
