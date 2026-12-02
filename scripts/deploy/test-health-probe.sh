#!/usr/bin/env bash
# ============================================================================
# test-health-probe.sh —— health-probe.sh 存储与 WAL 停止线口径回归测试
#
# 覆盖两项已复现误判的 fail-closed 回归（阈值口径出处见 health-probe.sh 文件头）：
#   1. storage_ledger 请求预留漏算：合成台账只含 request_tails 请求尾 1MiB、
#      阈值 512KiB → 修复前探针输出 reserved_bytes=0 并通过，修复后必须退出 1。
#      运行时口径：StorageBudget::status（crates/claw-runtime/src/storage_budget.rs:
#      250-268）调 ledger_usage（:1515-1547）——reservations 全部 demand
#      （:1518-1521）+ request_tails 的 remaining（:1523-1524）与 in_flight 的
#      tail（:1525-1532）及 demands（:1533-1536）+ pending_main_growth
#      （:1542-1545），Usage::total 6 类合计（:1351-1356）。
#   2. wal_db_sizes 漏两库合计限制：两 WAL 各 20MiB（合计 40MiB > 合计软线
#      32MiB）→ 修复前逐文件比 32MiB 误判通过，修复后必须退出 1。四条停止线
#      全部覆盖临界值（恰在线上=通过、恰超=失败，比较符与运行时一致为严格
#      大于，storage_budget.rs:531/544/563/574）：
#        单库软线 24MiB（crates/claw-api/src/budget.rs:52）
#        单库硬线 32MiB（budget.rs:53，探针变量 CLAW_PROBE_MAX_WAL_BYTES）
#        合计软线 32MiB（budget.rs:50）
#        合计硬线 64MiB = wal_soft_bytes + wal_reserve_bytes
#                     （budget.rs:50-51，运行时合成于 storage_budget.rs:489-492）
#
# 运行方式：bash scripts/deploy/test-health-probe.sh（宿主 Git Bash 或 Linux）。
# 另覆盖委托探针回归：S5b（version=3 通过）、P1/P2/P3（stderr 横幅不混入 NDJSON、
# binary_alive 只取 stdout 版本值、空输出补一行），以及文件探针的路径 argv/env 透传。
#
# 依赖：bash、coreutils（mktemp/truncate/wc/grep/cmp）、python3（agent_socket_observe/
# log_tail 需要）、同目录 health-probe.sh。storage_ledger/wal_db_sizes 已委托
# claw probe，不再需要 python3。
# 夹具：在 <仓库根>/.tmp/test-health-probe.XXXXXXXX 下生成合成台账与稀疏 WAL
# 文件（truncate -s），测试结束删除；除该临时目录外不写任何文件。
# 退出语义：全部断言通过 → 0；任一断言失败 → 1。
# ============================================================================
set -u

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
HEALTH_PROBE="$SCRIPT_DIR/health-probe.sh"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

if [ ! -f "$HEALTH_PROBE" ]; then
    printf '缺少 %s\n' "$HEALTH_PROBE" >&2
    exit 1
fi

mkdir -p "$REPO_ROOT/.tmp" || exit 1
FIXTURE_ROOT="$(mktemp -d "$REPO_ROOT/.tmp/test-health-probe.XXXXXXXX")" || exit 1
trap 'rm -rf "$FIXTURE_ROOT"' EXIT

PASS_COUNT=0
FAIL_COUNT=0
OUT=""  # 最近一次探针输出
RC=0    # 最近一次探针退出码

# probe_once <夹具目录> <探测点> [VAR=值...]：以 --json --only 运行一次探针
probe_once() {
    local dir="$1" probe="$2"; shift 2
    OUT="$(env "$@" bash "$HEALTH_PROBE" --json --only "$probe" --data-root "$dir" 2>&1)"
    RC=$?
}

# probe_stdout_once：只收 stdout，stderr 落到夹具目录；用于 NDJSON 纯度断言
probe_stdout_once() {
    local dir="$1" probe="$2"; shift 2
    OUT="$(env "$@" bash "$HEALTH_PROBE" --json --only "$probe" --data-root "$dir" 2>"$FIXTURE_ROOT/stderr.log")"
    RC=$?
}

pass() {
    PASS_COUNT=$((PASS_COUNT + 1))
    printf 'PASS %s\n' "$1"
}

fail() {
    FAIL_COUNT=$((FAIL_COUNT + 1))
    printf 'FAIL %s\n  退出码=%s\n  输出=%s\n' "$1" "$RC" "$OUT"
}

assert_rc() { # $1=断言名 $2=期望退出码
    if [ "$RC" -eq "$2" ]; then
        pass "$1（退出 $RC）"
    else
        fail "$1（期望退出 $2）"
    fi
}

assert_contains() { # $1=断言名 $2=期望包含的子串
    case "$OUT" in
        *"$2"*) pass "$1" ;;
        *) fail "$1（输出未包含: $2）" ;;
    esac
}

assert_not_contains() { # $1=断言名 $2=禁止出现的子串
    case "$OUT" in
        *"$2"*) fail "$1（输出不应包含: $2）" ;;
        *) pass "$1" ;;
    esac
}

# assert_json_probe：严格核对 --json 探针恰好输出一行完整 NDJSON。
# 使用环境变量传递小型夹具输出，避免 Bash 管道与 heredoc 争用 stdin；
# Python 只解析回归夹具，不承担生产判定。
assert_json_probe() { # $1=断言名 $2=期望 probe $3=期望 status
    local label="$1" expected_probe="$2" expected_status="$3"
    if JSON_PROBE_OUTPUT="$OUT" python3 - "$expected_probe" "$expected_status" <<'PY'
import json
import os
import sys

lines = os.environ.get("JSON_PROBE_OUTPUT", "").splitlines()
if len(lines) != 1:
    raise SystemExit(1)
record = json.loads(lines[0])
if set(("probe", "status", "value", "expected")) - set(record):
    raise SystemExit(1)
if record["probe"] != sys.argv[1] or record["status"] != sys.argv[2]:
    raise SystemExit(1)
PY
    then
        pass "$label"
    else
        fail "$label（期望单行完整 JSON: probe=$expected_probe status=$expected_status）"
    fi
}

# make_case：新建用例夹具目录，造出两个数据库主文件（探针要求存在，空文件即可）
make_case() {
    local dir
    dir="$(mktemp -d "$FIXTURE_ROOT/case.XXXXXXXX")"
    : > "$dir/memory.db"
    : > "$dir/graph-checkpoints.db"
    printf '%s' "$dir"
}

# make_wal <路径> <字节数>：truncate 生成稀疏 WAL 文件（wc -c 读逻辑尺寸，
# 前置实测：truncate -s 20971520 + wc -c → 20971520）
make_wal() { truncate -s "$2" "$1"; }

# write_ledger <目录> <JSON 文本>：写合成台账
write_ledger() { printf '%s' "$2" > "$1/.claw-storage-ledger.json"; }

# 台账 layout 字段按 Ledger 结构补形（storage_budget.rs:32-40）；探针只读
# version/reservations/request_tails/pending_main_growth，其余字段不参与求和。
LEDGER_LAYOUT='{"root":".","memory":"memory.db","graph":"graph-checkpoints.db","memory_backups":"backups/memory","graph_backups":"backups/graph","logs":"logs","limits":{}}'

# ============================================================================
# 一、storage_ledger 回归（运行时口径 reserved_bytes）
# ============================================================================

# S1 必需回归：台账只有请求尾 1MiB、阈值 512KiB → 必须退出 1（修复前 reserved_bytes=0 误判通过）
S1="$(make_case)"
write_ledger "$S1" "{\"version\":2,\"layout\":$LEDGER_LAYOUT,\"reservations\":{},\"request_tails\":{\"trace-1\":{\"remaining\":{\"memory_bytes\":1048576,\"graph_bytes\":0},\"in_flight\":{}}}}"
probe_once "$S1" storage_ledger CLAW_PROBE_LEDGER_MAX_RESERVED_BYTES=524288
assert_rc "S1 台账请求尾1MiB阈值512KiB判超" 1
assert_contains "S1 判超值给出实际求和与阈值" "RESERVED_EXCEED 1048576 > 524288"

# S2 同一台账阈值 0（不设上限）→ 通过且求和恰为 1048576
probe_once "$S1" storage_ledger CLAW_PROBE_LEDGER_MAX_RESERVED_BYTES=0
assert_rc "S2 同台账阈值0通过" 0
assert_contains "S2 求和含请求尾" "reserved_bytes=1048576 reservations=1 demands=0"

# S3 全组成项合计：reservations demand 1000 + remaining 1048576 + in_flight
#    tail 2000 + in_flight demands 3000 + pending_main_growth 500 = 1055076；
#    reservations 计数按运行时 ledger_entries（storage_budget.rs:1474-1486）：
#    reservations 1 + request_tails 1 + in_flight 1 = 3
S3="$(make_case)"
write_ledger "$S3" "{\"version\":2,\"layout\":$LEDGER_LAYOUT,\"reservations\":{\"alloc-1\":[{\"class\":\"memory_database\",\"bytes\":1000}]},\"request_tails\":{\"trace-1\":{\"remaining\":{\"memory_bytes\":1048576,\"graph_bytes\":0},\"in_flight\":{\"wal-1\":{\"tail\":{\"memory_bytes\":0,\"graph_bytes\":2000},\"demands\":[{\"class\":\"graph_wal\",\"bytes\":3000}],\"initial\":true}}}},\"pending_main_growth\":{\"memory\":500}}"
probe_once "$S3" storage_ledger
assert_rc "S3 全组成项台账通过" 0
assert_contains "S3 求和=五组成项合计" "reserved_bytes=1055076 reservations=3 demands=2"

# S4 台账文件缺失 → 不可用(2)（探测点自身语义不变）
S4="$(make_case)"
probe_once "$S4" storage_ledger
assert_rc "S4 台账缺失判不可用" 2

# S5 版本不在 {2,3} → 期望未满足(1)
S5="$(make_case)"
write_ledger "$S5" "{\"version\":1,\"layout\":$LEDGER_LAYOUT,\"reservations\":{}}"
probe_once "$S5" storage_ledger
assert_rc "S5 版本非2或3判未过阈值" 1
assert_contains "S5 报出版本错误" "LEDGER_VERSION"

# S5b version=3（当前运行时写出版本）→ 通过（D1 回归：修复前只接受 2）
S5B="$(make_case)"
write_ledger "$S5B" "{\"version\":3,\"layout\":$LEDGER_LAYOUT,\"reservations\":{}}"
probe_once "$S5B" storage_ledger
assert_rc "S5b 当前运行时版本3通过" 0

# S6 request_tails 结构损坏（remaining 缺失）→ 运行时 serde 同样拒绝，判 1
S6="$(make_case)"
write_ledger "$S6" "{\"version\":2,\"layout\":$LEDGER_LAYOUT,\"reservations\":{},\"request_tails\":{\"trace-1\":{\"in_flight\":{}}}}"
probe_once "$S6" storage_ledger
assert_rc "S6 请求尾缺remaining判未过阈值" 1
assert_contains "S6 报出结构错误" "TAIL_NOT_OBJECT trace-1/remaining"

# ============================================================================
# 一b、输出纯度回归（stderr 启动横幅不得混入 --json 的 NDJSON 流/探测值）
# ============================================================================
cat > "$FIXTURE_ROOT/fake-claw-probe" <<'FAKE'
#!/usr/bin/env bash
printf '%s\n' '[embedded] tokio worker threads limited to 2' >&2
printf '%s\n' '{"probe":"storage_ledger","status":"pass","value":"reserved_bytes=1 reservations=0 demands=0","expected":"fake"}'
exit 0
FAKE
chmod 0755 "$FIXTURE_ROOT/fake-claw-probe"
cat > "$FIXTURE_ROOT/fake-claw-bin" <<'FAKE'
#!/usr/bin/env bash
printf '%s\n' '[embedded] tokio worker threads limited to 2' >&2
printf '%s\n' 'claw 9.9.9'
exit 0
FAKE
chmod 0755 "$FIXTURE_ROOT/fake-claw-bin"
P1="$(make_case)"
probe_stdout_once "$P1" storage_ledger CLAW_PROBE_BIN="$FIXTURE_ROOT/fake-claw-probe"
assert_rc "P1 假探针带stderr横幅仍退出0" 0
assert_json_probe "P1 输出是单行完整 NDJSON" storage_ledger pass
assert_not_contains "P1 NDJSON流不含stderr横幅" "embedded"
if grep -q 'embedded' "$FIXTURE_ROOT/stderr.log" 2>/dev/null; then
    pass "P1 stderr保留启动横幅（未吞诊断）"
else
    fail "P1 stderr保留启动横幅（未吞诊断）"
fi
assert_contains "P1 NDJSON流保留探测行" '{"probe":"storage_ledger"'
P2="$(make_case)"
probe_once "$P2" binary_alive CLAW_BIN="$FIXTURE_ROOT/fake-claw-bin"
assert_rc "P2 binary_alive假claw退出0" 0
assert_json_probe "P2 输出是单行完整 NDJSON" binary_alive pass
assert_contains "P2 版本值取stdout" "claw 9.9.9"
assert_not_contains "P2 版本值不含stderr横幅" "embedded"
P3="$(make_case)"
cat > "$FIXTURE_ROOT/fake-empty-probe" <<'FAKE'
#!/usr/bin/env bash
exit 0
FAKE
chmod 0755 "$FIXTURE_ROOT/fake-empty-probe"
probe_stdout_once "$P3" storage_ledger CLAW_PROBE_BIN="$FIXTURE_ROOT/fake-empty-probe"
assert_rc "P3 假探针空输出判不可用" 2
assert_json_probe "P3 输出是单行不可用 NDJSON" storage_ledger unavailable
assert_contains "P3 空输出仍补一行探测结果" '"probe":"storage_ledger"'

cat > "$FIXTURE_ROOT/fake-multiline-probe" <<'FAKE'
#!/usr/bin/env bash
printf '%s\n' 'multiline-stderr-sentinel' >&2
json=0
for argument in "$@"; do
    [ "$argument" = --json ] && json=1
done
case "$CLAW_PROBE_FAKE_EXIT" in
    0) status=pass; tag=PASS ;;
    1) status=threshold; tag=THRESHOLD ;;
    2) status=unavailable; tag=UNAVAILABLE ;;
esac
for value in first second; do
    if [ "$json" -eq 1 ]; then
        printf '{"probe":"storage_ledger","status":"%s","value":"%s","expected":"fake"}\n' "$status" "$value"
    else
        printf '%s storage_ledger: %s（期望: fake）\n' "$tag" "$value"
    fi
done
exit "$CLAW_PROBE_FAKE_EXIT"
FAKE
chmod 0755 "$FIXTURE_ROOT/fake-multiline-probe"
P4="$(make_case)"
for multiline_mode in json human; do
    for multiline_exit in 0 1 2; do
        mode_args=()
        [ "$multiline_mode" = json ] && mode_args=(--json)
        OUT="$(CLAW_PROBE_BIN="$FIXTURE_ROOT/fake-multiline-probe" CLAW_PROBE_FAKE_EXIT="$multiline_exit" \
            bash "$HEALTH_PROBE" "${mode_args[@]+"${mode_args[@]}"}" --only storage_ledger --data-root "$P4" \
                2>"$FIXTURE_ROOT/stderr.log")"
        RC=$?
        assert_rc "P4 $multiline_mode 子退出$multiline_exit 的多行输出判不可用" 2
        if [ "$multiline_mode" = json ]; then
            assert_json_probe "P4 $multiline_mode 子退出$multiline_exit 仅输出一行不可用" storage_ledger unavailable
        else
            case "$OUT" in
                *$'\n'*) fail "P4 $multiline_mode 子退出$multiline_exit 仅输出一行不可用" ;;
                "UNAVAILABLE storage_ledger: "*) pass "P4 $multiline_mode 子退出$multiline_exit 仅输出一行不可用" ;;
                *) fail "P4 $multiline_mode 子退出$multiline_exit 仅输出一行不可用" ;;
            esac
        fi
        assert_contains "P4 $multiline_mode 子退出$multiline_exit 报告多行原因" "claw probe 输出多行"
        if grep -Fxq 'multiline-stderr-sentinel' "$FIXTURE_ROOT/stderr.log"; then
            pass "P4 $multiline_mode 子退出$multiline_exit 保留原stderr"
        else
            fail "P4 $multiline_mode 子退出$multiline_exit 保留原stderr"
        fi
    done
done

# ============================================================================
# 一c、路径委托：只验证 argv/env 原样传递，不代替真实 claw 的配置读取验收
# ============================================================================
cat > "$FIXTURE_ROOT/fake-forwarding-probe" <<'FAKE'
#!/usr/bin/env bash
printf '%s\0' "$@" > "$CLAW_PROBE_CAPTURE/argv"
printf '%s\0' "${CLAW_DATA_ROOT+x}" "${CLAW_DATA_ROOT-}" \
    "${CLAW_MEMORY_DB+x}" "${CLAW_MEMORY_DB-}" \
    "${CLAW_GRAPH_DB+x}" "${CLAW_GRAPH_DB-}" > "$CLAW_PROBE_CAPTURE/environment"
json=0
probe=""
while [ $# -gt 0 ]; do
    case "$1" in
        --json) json=1 ;;
        --only) probe="$2"; shift ;;
    esac
    shift
done
if [ "$json" -eq 1 ]; then
    printf '{"probe":"%s","status":"pass","value":"forwarding-fixture","expected":"fake"}\n' "$probe"
else
    printf 'PASS %s: forwarding-fixture（期望: fake）\n' "$probe"
fi
FAKE
chmod 0755 "$FIXTURE_ROOT/fake-forwarding-probe"

for forwarding_case in unset empty environment cli-over-environment databases cli-without-environment cli-empty cli-spaces; do
    for forwarding_probe in storage_ledger wal_db_sizes; do
        for forwarding_mode in json human; do
            capture="$FIXTURE_ROOT/forwarding-$forwarding_case-$forwarding_probe-$forwarding_mode"
            mkdir "$capture"
            mode_args=()
            root_args=()
            root_set="" root_value="" memory_set="" memory_value="" graph_set="" graph_value=""
            case "$forwarding_case" in
                empty) root_set=x ;;
                environment | cli-over-environment)
                    root_set=x; root_value="$FIXTURE_ROOT/environment data root" ;;
                databases)
                    memory_set=x; memory_value="$FIXTURE_ROOT/database overrides/long term.db"
                    graph_set=x; graph_value="$FIXTURE_ROOT/database overrides/graph state.db" ;;
            esac
            case "$forwarding_case" in
                cli-over-environment | cli-without-environment)
                    root_args=(--data-root "$FIXTURE_ROOT/CLI data root") ;;
                cli-empty) root_args=(--data-root "") ;;
                cli-spaces) root_args=(--data-root "   ") ;;
            esac
            [ "$forwarding_mode" = json ] && mode_args=(--json)
            printf '%s\0' probe "${mode_args[@]+"${mode_args[@]}"}" --only "$forwarding_probe" \
                "${root_args[@]+"${root_args[@]}"}" > "$capture/expected-argv"
            printf '%s\0' "$root_set" "$root_value" "$memory_set" "$memory_value" \
                "$graph_set" "$graph_value" > "$capture/expected-environment"
            OUT="$(
                unset CLAW_DATA_ROOT CLAW_MEMORY_DB CLAW_GRAPH_DB
                [ "$root_set" = x ] && export CLAW_DATA_ROOT="$root_value"
                [ "$memory_set" = x ] && export CLAW_MEMORY_DB="$memory_value"
                [ "$graph_set" = x ] && export CLAW_GRAPH_DB="$graph_value"
                export CLAW_PROBE_BIN="$FIXTURE_ROOT/fake-forwarding-probe" CLAW_PROBE_CAPTURE="$capture"
                bash "$HEALTH_PROBE" "${mode_args[@]+"${mode_args[@]}"}" --only "$forwarding_probe" \
                    "${root_args[@]+"${root_args[@]}"}" 2>"$capture/stderr"
            )"
            RC=$?
            if [ "$forwarding_mode" = json ]; then
                expected_output="{\"probe\":\"$forwarding_probe\",\"status\":\"pass\",\"value\":\"forwarding-fixture\",\"expected\":\"fake\"}"
            else
                expected_output="PASS $forwarding_probe: forwarding-fixture（期望: fake）"
            fi
            if [ "$RC" -eq 0 ] && [ "$OUT" = "$expected_output" ] \
                && cmp -s "$capture/argv" "$capture/expected-argv" \
                && cmp -s "$capture/environment" "$capture/expected-environment"; then
                pass "路径委托 $forwarding_case $forwarding_probe $forwarding_mode 保留argv/env"
            else
                fail "路径委托 $forwarding_case $forwarding_probe $forwarding_mode 保留argv/env"
            fi
        done
    done
done

# ============================================================================
# 二、wal_db_sizes 回归（单库软/硬线 + 两库合计软/硬线，缺省阈值）
# ============================================================================

# W1 必需回归：两 WAL 各 20MiB（合计 40MiB > 合计软线 32MiB）→ 必须退出 1
#    （修复前逐文件比 32MiB 误判通过）
W1="$(make_case)"
make_wal "$W1/memory.db-wal" 20971520
make_wal "$W1/graph-checkpoints.db-wal" 20971520
probe_once "$W1" wal_db_sizes
assert_rc "W1 两WAL各20MiB合计40MiB判超" 1
assert_contains "W1 判超归因合计软线" "两库合计41943040B>合计软线33554432"

# W2 合计恰在软线上（16MiB+16MiB=32MiB）→ 严格大于比较，恰在线上不判，退出 0
W2="$(make_case)"
make_wal "$W2/memory.db-wal" 16777216
make_wal "$W2/graph-checkpoints.db-wal" 16777216
probe_once "$W2" wal_db_sizes
assert_rc "W2 合计恰在软线上通过" 0

# W3 合计恰超软线 1 字节 → 退出 1（单库 16777217 仍低于全部单库线，越线只来自合计）
W3="$(make_case)"
make_wal "$W3/memory.db-wal" 16777217
make_wal "$W3/graph-checkpoints.db-wal" 16777216
probe_once "$W3" wal_db_sizes
assert_rc "W3 合计恰超软线1字节判超" 1
assert_contains "W3 判超归因合计软线" "两库合计33554433B>合计软线33554432"

# W4 单库恰在软线上（24MiB，另一 WAL 缺失按 0 计）→ 退出 0
W4="$(make_case)"
make_wal "$W4/memory.db-wal" 25165824
probe_once "$W4" wal_db_sizes
assert_rc "W4 单库恰在软线上通过" 0

# W5 单库恰超软线 1 字节 → 退出 1
W5="$(make_case)"
make_wal "$W5/memory.db-wal" 25165825
probe_once "$W5" wal_db_sizes
assert_rc "W5 单库恰超软线1字节判超" 1
assert_contains "W5 判超归因单库软线" "memory.db-wal=25165825B>单库软线25165824"

# W6 单库恰在硬线上（32MiB）→ 退出 0。软线置 1GiB 禁用，隔离单库硬线判据；
#    合计 32MiB 低于合计硬线 64MiB
W6="$(make_case)"
make_wal "$W6/memory.db-wal" 33554432
probe_once "$W6" wal_db_sizes \
    CLAW_PROBE_WAL_PER_DB_SOFT_BYTES=1073741824 \
    CLAW_PROBE_WAL_COMBINED_SOFT_BYTES=1073741824
assert_rc "W6 单库恰在硬线上通过" 0

# W7 单库恰超硬线 1 字节 → 退出 1（合计 33554433 低于合计硬线，越线只来自单库硬线）
W7="$(make_case)"
make_wal "$W7/memory.db-wal" 33554433
probe_once "$W7" wal_db_sizes \
    CLAW_PROBE_WAL_PER_DB_SOFT_BYTES=1073741824 \
    CLAW_PROBE_WAL_COMBINED_SOFT_BYTES=1073741824
assert_rc "W7 单库恰超硬线1字节判超" 1
assert_contains "W7 判超归因单库硬线" "memory.db-wal=33554433B>单库硬线33554432"

# W8 合计恰在硬线上（32MiB+32MiB=64MiB）→ 退出 0。其余三线置 1GiB 禁用，
#    隔离合计硬线判据（单库 32MiB 同时恰在硬线上，同样不判）
W8="$(make_case)"
make_wal "$W8/memory.db-wal" 33554432
make_wal "$W8/graph-checkpoints.db-wal" 33554432
probe_once "$W8" wal_db_sizes \
    CLAW_PROBE_WAL_PER_DB_SOFT_BYTES=1073741824 \
    CLAW_PROBE_MAX_WAL_BYTES=1073741824 \
    CLAW_PROBE_WAL_COMBINED_SOFT_BYTES=1073741824
assert_rc "W8 合计恰在硬线上通过" 0

# W9 合计恰超硬线 1 字节（各 33554433B，合计 67108866 > 67108864）→ 退出 1。
#    其余三线禁用，越线只来自合计硬线
W9="$(make_case)"
make_wal "$W9/memory.db-wal" 33554433
make_wal "$W9/graph-checkpoints.db-wal" 33554433
probe_once "$W9" wal_db_sizes \
    CLAW_PROBE_WAL_PER_DB_SOFT_BYTES=1073741824 \
    CLAW_PROBE_MAX_WAL_BYTES=1073741824 \
    CLAW_PROBE_WAL_COMBINED_SOFT_BYTES=1073741824
assert_rc "W9 合计恰超硬线1字节判超" 1
assert_contains "W9 判超归因合计硬线" "两库合计67108866B>合计硬线67108864"

# W10 数据库主文件缺失 → 不可用(2)（探测点自身语义不变）。
# 注意不能用 make_case（它会造出两个空数据库主文件），这里手工建裸目录
W10="$(mktemp -d "$FIXTURE_ROOT/case.XXXXXXXX")"
make_wal "$W10/memory.db-wal" 20971520
probe_once "$W10" wal_db_sizes
assert_rc "W10 数据库缺失判不可用" 2

# ============================================================================
# 汇总
# ============================================================================
printf '%s\n' "== 汇总：通过 $PASS_COUNT / 失败 $FAIL_COUNT =="
if [ "$FAIL_COUNT" -eq 0 ]; then
    exit 0
fi
exit 1
