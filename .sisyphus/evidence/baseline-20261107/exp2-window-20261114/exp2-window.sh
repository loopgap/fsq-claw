#!/usr/bin/env bash
# exp2-window.sh — 执行书 §五 定向补测：四合一满载"共同观测窗口" + 满载期间紧急停止组。
# 范围（§十一"实验二独立见证探针"行）：只含四负载与停止的最小定向复测，不含 72 分钟全流程，
# 不含 robotd/api47/计时判据（其历史通过证据保留原样，本脚本不复测）。
# 依据：.tmp/stage3/plan-20261114-审计执行书.md §五（四负载独立观测+共同窗口）。
# 2026-11-14 诊断轮（并发工作流设计书 §7.1）：驱动加取消应答记录（取消语义不变）；
# 本轮证据目录 EVID=exp2-window-diag（新 run 新身份，LAW 8 双侧归档）。
# 与 exp2-api47.sh 的关系：共用同一驱动源文件 .tmp/stage3/four-loads-driver.py（单一事实源）；
# 紧急停止三组判据命令与 exp2 逐字一致。本脚本新增"运行时侧独立观测"——驱动声明（loads-active.json）
# 之外，从三个通道独立取证：
#   通道1  memory.sqlite3 表 runtime_requests（只读连接逐拍采样）：
#          load-sse-0/1 的 in_progress（挂起请求身份+模型持流）、load-write-* 的 completed（写腿终态，修剪前捕获）；
#   通道2  memory.sqlite3/-wal/-shm 文件字节时序（写腿 VFS 事实；WAL 不缩短，爆发页数保留到窗口拍）；
#   通道3  runtime/.claw-storage-ledger.json 逐拍（in_flight 预约总和、pending_main_growth —— 记录不设阈值）。
# 已知限制（如实登记，不静默）：PCM 腿在本构建无运行时侧持久队列深度通道（logs/audit.jsonl 不记 voice 帧、
# 诊断日志无 voice 事件、voice.rs 无痕迹）。进程内活通道存在——resource_probe 的 voice_status 探针操作
# （voice.rs:234 playback_queue_status，返回 queued_playback_frames/queued_playback_bytes）——但只有驱动
# 进程能与探针对话，共享驱动已冻结（sha 相等判据），本轮不采；驱动更新时它是 PCM 腿独立观测的首选项。
# PCM 以驱动声明 + 通道3 序列佐证；窗口判据只对 SSE/写腿要求运行时侧独立事实。
# 写腿语义按批准口径声明：写腿在 held=false 阶段完成 ACK，挂流期间写入无法落定，
# 不声称"模型挂流期间写入仍能完成"。
# 共同窗口定义（按批准语义可实现的形态）：单一连续观测区间 [首拍, 停止组结束]，其中
#   停止前存在拍 T：sse in_progress=2（运行时侧）∧ T 拍 WAL 相对首拍增长 ≥4096B（写腿 VFS 事实，钉在 T 拍）
#   且序列中存在更早拍记录到写腿 completed 行；
#   停止区间 [ESTOP_START, ESTOP_END+5] 内存在拍：sse 仍 in_progress=2（满载未被停止组清场）。
# 容器内执行（Git Bash 宿主必须禁 MSYS 路径改写并指定工作目录）：
#   MSYS_NO_PATHCONV=1 docker exec -w /workspace fsq-claw-stage3 bash /workspace/.tmp/stage3/exp2-window.sh
# 退出码：0=全部判据通过；70=EX_STOP_LOSS（/tmp 16 MiB 止损击穿，立即终止）；其他非 0=红（打印失败判据名）。
set -u

WORKSPACE=/workspace
EVID=/evidence/exp2-window-fix1
SCRATCH=/tmp/exp2-window
CLAW_TARGET=/build-target
EXPECTED_LOCK_SHA=1e02344108241979d1b6485967574ed7d4e5f6343477aa65af34d02d4c6947c7  # fsq-claw 冻结锁（与 exp2 一致）

FAILED=()
pass() { printf 'PASS %s: %s\n' "$1" "$2" | tee -a "$EVID/criteria.log"; }
fail() { printf 'RED %s: %s\n' "$1" "$2" | tee -a "$EVID/criteria.log"; FAILED+=("$1"); }
die()  { fail "$1" "$2"; printf 'failed criteria: %s\n' "${FAILED[*]}"; exit 1; }

tmp_free_mb() { df -m /tmp | awk 'NR==2 {print $4}'; }

# LAW 8：证据目录绝不覆盖——已存在即拒绝执行（历史证据不可被新一轮抹掉）。
if [ -e "$EVID" ]; then
  printf 'refusing to start: %s already exists (LAW 8: evidence never overwritten)\n' "$EVID" >&2
  exit 2
fi
mkdir -p "$EVID" "$SCRATCH"
: > "$EVID/criteria.log"

# /tmp 16 MiB 止损看护（与 exp2 同语义：每 2 秒采样；击穿即 SIGTERM 主进程，EX_STOP_LOSS=70 终止）。
EX_STOP_LOSS=70
MAIN_PID=$$
FG_PID=""
DRIVER_PID=""
OBSERVER_PID=""
MONITOR_PID="" # 先于 TERM trap 初始化（复审发现：trap 安装与赋值之间的信号会触发 set -u 未绑定）
FLOOR_LOG="$EVID/tmp-floor.log"
stop_loss_exit() { # stop_loss_exit [场景说明]
  local free reason="${1:-止损看护采样}"
  free=$(tmp_free_mb)
  printf '%s %s\n' "$(date +%s)" "$free" >> "$FLOOR_LOG"
  fail tmpfs_floor_16mib "free=${free}MiB ≤16MiB（${reason}）— immediate stop-loss termination"
  printf 'EX_STOP_LOSS: /tmp 空闲 %s MiB 低于止损线 16 MiB，立即终止\n' "$free" >&2
  [ -n "$FG_PID" ] && kill "$FG_PID" 2>/dev/null
  [ -n "$DRIVER_PID" ] && kill "$DRIVER_PID" 2>/dev/null
  [ -n "$OBSERVER_PID" ] && kill "$OBSERVER_PID" 2>/dev/null
  kill "$MONITOR_PID" 2>/dev/null
  exit "$EX_STOP_LOSS"
}
trap stop_loss_exit TERM
( while :; do
    free=$(tmp_free_mb)
    printf '%s %s\n' "$(date +%s)" "$free" >> "$FLOOR_LOG"
    [ "${free:-0}" -gt 16 ] || kill -TERM "$MAIN_PID"
    sleep 2
  done ) &
MONITOR_PID=$!
trap 'kill "$MONITOR_PID" "$DRIVER_PID" "$OBSERVER_PID" "$FG_PID" 2>/dev/null' EXIT

# 前台等价执行器（wait 可被 trap 打断；与 exp2 同语义）。
run_fg() { # run_fg <命令...>
  "$@" &
  FG_PID=$!
  wait "$FG_PID"
  local rc=$?
  FG_PID=""
  return "$rc"
}

# 判据 tmpfs_start_gate：/tmp 空闲 >100 MiB 才开跑。
FREE_START=$(tmp_free_mb)
[ "${FREE_START:-0}" -gt 100 ] || die tmpfs_start_gate "/tmp free=${FREE_START}MiB, need >100MiB"
pass tmpfs_start_gate "/tmp free=${FREE_START}MiB > 100MiB"

# 工具链与冻结锁身份（与 exp2 同值；无 robotd/patch 依赖——定向窗口不含 api47 判据）。
command -v cargo >/dev/null 2>&1 || export PATH="/usr/local/cargo/bin:$PATH"
command -v cargo >/dev/null 2>&1 || die toolchain_missing "cargo not in PATH"
command -v rustc >/dev/null 2>&1 || die toolchain_missing "rustc not in PATH"
command -v python3 >/dev/null 2>&1 || die python3_missing "python3 not in PATH"
LOCK_SHA=$(sha256sum "$WORKSPACE/Cargo.lock" | awk '{print $1}')
[ "$LOCK_SHA" = "$EXPECTED_LOCK_SHA" ] || die lockfile_identity "fsq-claw Cargo.lock sha256=$LOCK_SHA"
pass lockfile_identity "fsq-claw Cargo.lock matches frozen value"
# HEAD 身份由启动器注入（容器无 git，/workspace 只读挂载）；缺省时身份由锁 sha + 二进制 sha 承载。
if [ -n "${HEAD_SHA:-}" ]; then
  printf 'HEAD_SHA=%s (supplied by launcher; container has no git)\n' "$HEAD_SHA" > "$EVID/head.txt"
else
  printf 'HEAD_SHA=not-supplied; identity via lockfile sha + binary shas\n' > "$EVID/head.txt"
fi

# 离线 cargo 环境（只读挂载 + 可写 CARGO_HOME，与 exp2 同布局）。
export CARGO_NET_OFFLINE=true
export CARGO_HOME=/tmp/cargo-home
mkdir -p "$CARGO_HOME"
[ -e "$CARGO_HOME/registry" ] || ln -s /usr/local/cargo/registry "$CARGO_HOME/registry"
[ -e "$CARGO_HOME/git" ] || ln -s /usr/local/cargo/git "$CARGO_HOME/git"

# 编译：claw 测试二进制单次 --no-run + resource_probe（与 exp2 同一目标目录 /build-target）。
# 产物身份选级（执行书 §四优先项落地，2026-11-14 第三轮替换 mtime 两级锚点）：
#   cargo --message-format=json 的 compiler-artifact 记录直接给出每个目标本次调用确保的 executable
#   路径与 fresh 标志（内容指纹判定，权威）。mtime 启发式在该场景会产生假红——第二轮实验实测：
#   cargo 对 robot_controller 判 fresh（9ea10e1 的 services.rs 改动全在 cfg(test) 模块，不进入
#   依赖构建的指纹），而 mtime 锚点因文件落盘时刻晚于二进制误判"不新鲜"致 fail-closed 死亡。
#   JSON 身份下不再按名/按 mtime 猜测；所需目标缺失或不可执行即 die，绝不回落。
export CARGO_TARGET_DIR="$CLAW_TARGET"
COMPILE_START=$(date +%s)
printf 'COMPILE_START=%s\n' "$COMPILE_START" > "$EVID/identity.txt"
run_fg cargo test --locked --offline -p claw-runtime --features robot -p claw-device-bridge --no-run --message-format=json \
  > "$EVID/claw-compile-no-run.jsonl" 2> "$EVID/claw-compile-no-run.log"
RC=$?
[ "$RC" -eq 0 ] || die claw_estop_compile "cargo test --no-run exit=$RC (see claw-compile-no-run.log)"
cat > "$SCRATCH/pick-bins.py" <<'PYEOF'
import json, sys
want = set(sys.argv[1].split(","))
bins, fresh = {}, {}
for line in open(sys.argv[2], encoding="utf-8"):
    line = line.strip()
    if not line:
        continue
    try:
        rec = json.loads(line)
    except json.JSONDecodeError:
        continue
    if rec.get("reason") != "compiler-artifact":
        continue
    exe = rec.get("executable")
    name = (rec.get("target") or {}).get("name")
    if exe and name in want:
        bins[name] = exe
        fresh[name] = bool(rec.get("fresh"))
missing = sorted(want - set(bins))
print(json.dumps({"bins": bins, "fresh": fresh, "missing": missing}))
PYEOF
PICK=$(python3 "$SCRATCH/pick-bins.py" "robot_brain,robot_controller" "$EVID/claw-compile-no-run.jsonl") || die claw_estop_compile "pick-bins.py failed on test artifacts"
RBRAIN_BIN=$(printf '%s' "$PICK" | python3 -c "import json,sys;print(json.load(sys.stdin)['bins'].get('robot_brain',''))")
RCTRL_BIN=$(printf '%s' "$PICK" | python3 -c "import json,sys;print(json.load(sys.stdin)['bins'].get('robot_controller',''))")
[ -n "$RBRAIN_BIN" ] && [ -x "$RBRAIN_BIN" ] || die claw_estop_compile "robot_brain executable missing from cargo JSON artifacts: $PICK"
[ -n "$RCTRL_BIN" ] && [ -x "$RCTRL_BIN" ] || die claw_estop_compile "robot_controller executable missing from cargo JSON artifacts: $PICK"
run_fg cargo build --locked --offline -p claw-runtime --example resource_probe --message-format=json \
  > "$EVID/probe-build.jsonl" 2> "$EVID/probe-build.log"
RC=$?
[ "$RC" -eq 0 ] || die probe_binary_build "resource_probe example build exit=$RC (see probe-build.log)"
PICKP=$(python3 "$SCRATCH/pick-bins.py" "resource_probe" "$EVID/probe-build.jsonl") || die probe_binary_build "pick-bins.py failed on probe artifacts"
PROBE_BIN=$(printf '%s' "$PICKP" | python3 -c "import json,sys;print(json.load(sys.stdin)['bins'].get('resource_probe',''))")
[ -n "$PROBE_BIN" ] && [ -x "$PROBE_BIN" ] || die probe_binary_build "resource_probe executable missing from cargo JSON artifacts: $PICKP"
pass claw_estop_compile "cargo test --no-run exit=0; executables taken from compiler-artifact records (fresh fingerprint authoritative; no mtime guessing)"
{
  printf 'COMPILE_START=%s\n' "$COMPILE_START"
  printf 'selection=cargo-message-format-json (executive-plan §四; mtime heuristics retired after attempt-2 false-red)\n'
  printf 'pick_tests=%s\n' "$PICK"
  printf 'pick_probe=%s\n' "$PICKP"
  sha256sum "$RBRAIN_BIN" "$RCTRL_BIN" "$PROBE_BIN"
} > "$EVID/test-binary-sha256.txt"

# 共享驱动落盘（单一事实源；执行身份 sha 记入判据日志）。
EXPECTED_DRIVER_SHA=2c12102330250a32d135b63f3a39f14ead815161558fdf8c07695d7c26d958a0  # 观测修订版（设计书 §7.1）：+取消应答/资源/快照记录，取消语义不变
cp "$WORKSPACE/.tmp/stage3/four-loads-driver.py" "$SCRATCH/four-loads-driver.py" \
  || die four_loads_driver_shared "driver copy from shared source failed"
DRIVER_SHA=$(sha256sum "$SCRATCH/four-loads-driver.py" | awk '{print $1}')
[ "$DRIVER_SHA" = "$EXPECTED_DRIVER_SHA" ] || die four_loads_driver_shared "driver sha drift: $DRIVER_SHA (expected $EXPECTED_DRIVER_SHA)"
printf 'four-loads-driver.py sha256: %s\n' "$DRIVER_SHA" >> "$EVID/criteria.log"

# 观察器：先于驱动启动（捕捉写腿爆发前的 WAL 基线；§五禁止事后总量冒充并发）。
# 每 ~0.5s 一拍；单拍失败如实记 err 不中断；每拍新开只读连接并立即关闭（不长期持读锁阻断 checkpoint）。
cat > "$SCRATCH/window-observer.py" <<'PYEOF'
import json, os, sqlite3, sys, time
data_root, out_path, stop_path = sys.argv[1], sys.argv[2], sys.argv[3]
def one_tick():
    rec = {"ts": int(time.time()), "wal": None, "db": None, "shm": None,
           "sse_in_progress": None, "sse_states": None, "write_rows": None,
           "events_sse_count": None,
           "ledger_in_flight_mem": None, "ledger_pending_main": None, "err": None}
    try:
        for key, name in (("db", "memory.sqlite3"), ("wal", "memory.sqlite3-wal"),
                          ("shm", "memory.sqlite3-shm")):
            p = os.path.join(data_root, name)
            rec[key] = os.stat(p).st_size if os.path.exists(p) else None
        db_path = os.path.join(data_root, "memory.sqlite3")
        if os.path.exists(db_path):
            con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=2)
            try:
                con.execute("PRAGMA busy_timeout=2000")
                rows = con.execute(
                    "SELECT request_id, state FROM runtime_requests "
                    "WHERE request_id LIKE 'load-%'").fetchall()
                sse = [r for r in rows if r[0].startswith("load-sse-")]
                rec["sse_in_progress"] = sum(1 for r in sse if r[1] == "in_progress")
                rec["sse_states"] = {r[0]: r[1] for r in sse}
                rec["write_rows"] = {r[0]: r[1] for r in rows if r[0].startswith("load-write-")}
                rec["events_sse_count"] = con.execute(
                    "SELECT COUNT(*) FROM runtime_events WHERE request_id LIKE 'load-sse-%'").fetchone()[0]
            finally:
                con.close()
        led = os.path.join(data_root, "runtime", ".claw-storage-ledger.json")
        if os.path.exists(led):
            with open(led) as fh:
                d = json.load(fh)
            inflight = 0
            for t in (d.get("request_tails") or {}).values():
                for e in (t.get("in_flight") or {}).values():
                    inflight += (e.get("tail") or {}).get("memory_bytes", 0)
            rec["ledger_in_flight_mem"] = inflight
            rec["ledger_pending_main"] = (d.get("pending_main_growth") or {}).get("memory")
    except Exception as exc:  # 单拍失败如实记录，采样不中断
        rec["err"] = f"{type(exc).__name__}: {exc}"
    return rec
with open(out_path, "a") as out:
    while not os.path.exists(stop_path):
        out.write(json.dumps(one_tick()) + "\n")
        out.flush()
        time.sleep(0.5)
    out.write(json.dumps(one_tick()) + "\n")  # 收尾补一拍
    out.flush()
PYEOF

# 探针测试根（与 exp2 同布局）：temp_root=<探针 cwd>/.tmp 必须已存在；清四类哨兵防残留伪造
# （cancel-observations.json 为诊断轮新增——复审[3]：长驻容器 /tmp 跨 run 共享，不清会被证据保全收录旧 run 残留）。
rm -rf "$SCRATCH/.tmp"
mkdir -p "$SCRATCH/.tmp"
rm -f "$SCRATCH/loads-active.json" "$SCRATCH/loads-done.json" "$SCRATCH/loads-stop" "$SCRATCH/cancel-observations.json"

OBSERVER_STOP="$SCRATCH/observer-stop"
rm -f "$OBSERVER_STOP"
python3 "$SCRATCH/window-observer.py" "$SCRATCH/.tmp/actor" "$EVID/window-observations.jsonl" "$OBSERVER_STOP" &
OBSERVER_PID=$!

python3 "$SCRATCH/four-loads-driver.py" "$PROBE_BIN" "$SCRATCH/.tmp/actor" "$SCRATCH" 1800 \
  > "$EVID/four-loads-driver.log" 2>&1 &
DRIVER_PID=$!

# 判据 four_loads_active：等三腿活跃（超时 120s）——驱动声明（次级证据；运行时侧独立事实由观察器时序承载）。
LOADS_ACTIVE=0
for _ in $(seq 1 240); do
  [ -f "$SCRATCH/loads-active.json" ] && { LOADS_ACTIVE=1; break; }
  [ "$(tmp_free_mb)" -gt 16 ] || stop_loss_exit "等负载活跃期间"
  sleep 0.5
done
if [ "$LOADS_ACTIVE" -eq 1 ]; then
  ACTIVE_STATE=$(python3 -c "import json;print(json.load(open('$SCRATCH/loads-active.json')).get('active'))" 2>/dev/null || echo unreadable)
  # 驱动单次写 loads-active.json 的微秒级写窗竞态兜底（第四轮复审[2]）：非 True 等待 1 秒重读一次再判。
  if [ "$ACTIVE_STATE" != "True" ]; then
    sleep 1
    ACTIVE_STATE=$(python3 -c "import json;print(json.load(open('$SCRATCH/loads-active.json')).get('active'))" 2>/dev/null || echo unreadable)
  fi
  if [ "$ACTIVE_STATE" = "True" ]; then
    pass four_loads_active "driver declares all three legs registered (active=true: slow SSE + 10 acked writes + PCM queue full); estop group starts under load"
  else
    fail four_loads_active "loads-active.json exists but active=${ACTIVE_STATE} (declaration content checked, not existence only; see four-loads-driver.log)"
  fi
else
  fail four_loads_active "loads did not reach active state within 120s (see four-loads-driver.log)"
fi

# ── 满载期间紧急停止组（命令与 exp2-api47.sh 逐字一致）─────────────────────
ESTOP_START=$(date +%s)
run_fg env FSQ_ROBOT_SIMULATION_METRICS=1 "$RBRAIN_BIN" --exact robot_simulation_stress --nocapture \
  > "$EVID/estop-stress.log" 2>&1
RC=$?
if [ "$RC" -eq 0 ] && grep -o 'safety_starvation=[0-9]*' "$EVID/estop-stress.log" | tail -1 | grep -q '=0$'; then
  pass estop_not_queued "robot_simulation_stress metrics: safety_starvation=0"
else
  fail estop_not_queued "robot_simulation_stress exit=$RC or safety_starvation missing/nonzero (see estop-stress.log)"
fi

run_fg "$RCTRL_BIN" --exact \
  emergency_stop_latches_before_a_later_motion \
  emergency_stop_cannot_be_overtaken_by_an_older_motion_write \
  motion_waiting_behind_emergency_stop_is_rechecked_and_rejected \
  stop_is_global_and_releases_control_lease > "$EVID/estop-latch.log" 2>&1
RC=$?
[ "$RC" -eq 0 ] && pass estop_latch_order "4 estop ordering tests passed" \
  || fail estop_latch_order "exit=$RC (see estop-latch.log)"

run_fg "$RCTRL_BIN" --exact \
  v2_envelope_rejects_epoch_mismatch_before_sending_stop \
  v2_envelope_still_rejects_zero_epoch_motion > "$EVID/lease-epoch.log" 2>&1
RC=$?
[ "$RC" -eq 0 ] && pass lease_epoch_increment "epoch mismatch/zero-epoch rejection tests passed" \
  || fail lease_epoch_increment "exit=$RC (see lease-epoch.log)"
ESTOP_END=$(date +%s)
printf 'ESTOP_START=%s\nESTOP_END=%s\n' "$ESTOP_START" "$ESTOP_END" > "$EVID/estop-window.txt"

# 停止组结束后补两拍满载侧状态，然后收尾负载（取消挂流、关 model_hold、结算语音轮）。
sleep 2
touch "$SCRATCH/loads-stop"
wait "$DRIVER_PID"; DRIVER_RC=$?
[ "$DRIVER_RC" -eq 0 ] && pass driver_exit_clean "four-loads-driver exit=0" \
  || fail driver_exit_clean "four-loads-driver exit=$DRIVER_RC (see four-loads-driver.log)"
[ -f "$SCRATCH/loads-done.json" ] && pass loads_done_recorded "loads-done.json written by driver" \
  || fail loads_done_recorded "loads-done.json missing after driver exit=$DRIVER_RC"

# 收掉观察器（补最终一拍）并进入验证。
sleep 2
touch "$OBSERVER_STOP"
wait "$OBSERVER_PID" 2>/dev/null
OBSERVER_PID=""

# ── 窗口验证器：对观察器时序切片核验（共同窗口定义见文件头），并核对停止后账本终态 ──
cat > "$SCRATCH/window-verify.py" <<'PYEOF'
import json, os, shutil, sqlite3, sys, time
data_root, evid, scratch = sys.argv[1], sys.argv[2], sys.argv[3]
estop_start, estop_end = int(sys.argv[4]), int(sys.argv[5])
verdict = {"window_common_pre_estop": False, "window_common_post_estop": False,
           "sse_all_terminal": False, "detail": {}, "notes": []}
ticks = []
with open(os.path.join(evid, "window-observations.jsonl")) as fh:
    for line in fh:
        line = line.strip()
        if line:
            try:
                ticks.append(json.loads(line))
            except json.JSONDecodeError:
                pass
good = [t for t in ticks if t.get("err") is None]
verdict["detail"]["ticks_total"] = len(ticks)
verdict["detail"]["ticks_clean"] = len(good)
wal_series = [t["wal"] for t in good if t.get("wal") is not None]
first_wal = wal_series[0] if wal_series else None
max_wal = max(wal_series) if wal_series else None
verdict["detail"]["wal_first_tick"] = first_wal
verdict["detail"]["wal_max"] = max_wal
# 停止前拍：sse in_progress=2（运行时侧事实）
pre_sse = [t for t in good if t["ts"] < estop_start and t.get("sse_in_progress", 0) == 2]
# 写腿事实：序列中存在更早拍记录到 load-write-* 行（completed 终态，修剪前捕获）
write_seen = [t for t in good if t["ts"] < estop_start
              and any(v == "completed" for v in (t.get("write_rows") or {}).values())]
verdict["detail"]["write_completed_rows_seen"] = len(write_seen)
verdict["detail"]["write_rows_example"] = write_seen[0].get("write_rows") if write_seen else None
# WAL 同期增长钉在停止前的 sse 拍上（复审[2]：全程 max−first 存在"停止后写入凑满"的假通过通道）。
# 单调性守卫：任一拍 wal 低于更早拍时记录 shrink 事实，判据不依赖"WAL 不缩短"前提。
wal_shrink = any(wal_series[i] < wal_series[i - 1] for i in range(1, len(wal_series)))
verdict["detail"]["wal_shrink_detected"] = wal_shrink
pre_wal = pre_sse[-1].get("wal") if pre_sse else None
wal_growth_at_pre = (pre_wal - first_wal) if (first_wal is not None and pre_wal is not None) else None
verdict["detail"]["wal_growth_at_pre_bytes"] = wal_growth_at_pre
verdict["detail"]["wal_growth_total_bytes"] = (max_wal - first_wal) if (first_wal is not None and max_wal is not None) else None
if pre_sse and write_seen and wal_growth_at_pre is not None and wal_growth_at_pre >= 4096:
    verdict["window_common_pre_estop"] = True
    verdict["detail"]["pre_tick"] = pre_sse[-1]
# 停止区间内满载仍成立的拍（sse 仍 in_progress=2 —— 停止组未清场满载）
post = [t for t in good
        if estop_start <= t["ts"] <= estop_end + 5 and t.get("sse_in_progress", 0) == 2]
if post:
    verdict["window_common_post_estop"] = True
    verdict["detail"]["post_tick"] = post[-1]
# PCM 佐证（非判据）：窗口内存储账本 in_flight 预约峰值与 pending_main_growth 末值
inflight = [t["ledger_in_flight_mem"] for t in good if t.get("ledger_in_flight_mem") is not None]
if inflight:
    verdict["detail"]["ledger_in_flight_peak"] = max(inflight)
pend = [t["ledger_pending_main"] for t in good if t.get("ledger_pending_main") is not None]
if pend:
    verdict["detail"]["ledger_pending_main_last"] = pend[-1]
# 停止后终态：sse 请求应到达终态；10 秒短轮询区分"取消失效"与"验证器读取竞态"（复审[5]）。
# 终态集合对齐 state 列词表（session.rs RequestState：accepted/in_progress/completed/cancelled/
# recovery_required/failed）；completed_pending_ack 属 lifecycle_state 列，不会出现在本列；
# recovery_required 不算干净释放，判红（复审[4]）。
TERMINAL = {"cancelled", "failed", "completed"}
db_path = os.path.join(data_root, "memory.sqlite3")
settle_deadline = time.monotonic() + 10.0

def read_sse_states():
    # 只读打开在探针被 SIGTERM 后可能撞上 WAL 恢复（只读连接无法恢复 WAL，第四轮复审[1]）；
    # 此时把 db+wal+shm 拷到 scratch 副本，用可写连接在副本上恢复后读取，原件不动。
    try:
        con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=2)
        con.execute("PRAGMA busy_timeout=2000")
        rows = con.execute(
            "SELECT request_id, state FROM runtime_requests WHERE request_id LIKE 'load-sse-%'").fetchall()
        con.close()
        return rows, "ro"
    except sqlite3.Error:
        pass
    snap_dir = os.path.join(scratch, "db-final-snapshot")
    os.makedirs(snap_dir, exist_ok=True)
    for suffix in ("", "-wal", "-shm"):
        src = db_path + suffix
        if os.path.exists(src):
            shutil.copy2(src, os.path.join(snap_dir, "memory.sqlite3" + suffix))
    con = sqlite3.connect(os.path.join(snap_dir, "memory.sqlite3"), timeout=5)
    con.execute("PRAGMA busy_timeout=5000")
    rows = con.execute(
        "SELECT request_id, state FROM runtime_requests WHERE request_id LIKE 'load-sse-%'").fetchall()
    con.close()
    return rows, "rw-copy-recovered"

try:
    rows = []
    read_mode = "ro"
    while True:
        rows, read_mode = read_sse_states()
        if rows and all(r[1] in TERMINAL for r in rows):
            break
        if time.monotonic() >= settle_deadline:
            break
        time.sleep(0.5)
    verdict["detail"]["sse_terminal_states"] = {r[0]: r[1] for r in rows}
    verdict["detail"]["sse_settle_wait_seconds"] = round(10.0 - (settle_deadline - time.monotonic()), 1)
    verdict["detail"]["sse_final_read_mode"] = read_mode
    verdict["sse_all_terminal"] = bool(rows) and all(r[1] in TERMINAL for r in rows)
except Exception as exc:
    verdict["notes"].append(f"final db read failed: {type(exc).__name__}: {exc}")
# 驱动声明（次级证据，原样记录）
for name in ("loads-active.json", "loads-done.json"):
    p = os.path.join(scratch, name)
    if os.path.exists(p):
        try:
            verdict["detail"][name] = json.load(open(p))
        except Exception as exc:
            verdict["notes"].append(f"{name} unreadable: {exc}")
    else:
        verdict["notes"].append(f"{name} missing at verify time")
# 语义与限制声明（批准口径如实落盘）
verdict["notes"].append("writes settled in held=false phase (pre-hold); writes during model hold cannot "
                        "settle (approved semantic, resource_probe model calls block) — not claimed concurrent")
verdict["notes"].append("PCM leg: no runtime-side persistent queue-depth channel in this build; driver "
                        "declaration + storage-ledger in-flight series recorded as corroboration; "
                        "in-process live channel exists (resource_probe voice_status op) but the frozen "
                        "shared driver cannot be extended this round")
with open(os.path.join(evid, "window-verdict.json"), "w") as fh:
    json.dump(verdict, fh, indent=1, ensure_ascii=False)
print(json.dumps({k: verdict[k] for k in
                  ("window_common_pre_estop", "window_common_post_estop", "sse_all_terminal")}))
PYEOF
python3 "$SCRATCH/window-verify.py" "$SCRATCH/.tmp/actor" "$EVID" "$SCRATCH" "$ESTOP_START" "$ESTOP_END" \
  > "$EVID/window-verify.out" 2>&1
RC=$?
[ "$RC" -eq 0 ] || fail window_verifier "window-verify.py exit=$RC (see window-verify.out)"
grep -q '"window_common_pre_estop": true' "$EVID/window-verify.out" \
  && pass window_common_pre_estop "pre-estop facts: sse in_progress=2 (runtime_requests) + write completed rows + WAL growth ≥1 page" \
  || fail window_common_pre_estop "no pre-estop runtime-side window (see window-verdict.json detail)"
grep -q '"window_common_post_estop": true' "$EVID/window-verify.out" \
  && pass window_common_post_estop "tick within estop interval: loads still held (sse in_progress=2)" \
  || fail window_common_post_estop "no tick in estop interval with sse in_progress=2 (see window-verdict.json)"
grep -q '"sse_all_terminal": true' "$EVID/window-verify.out" \
  && pass loads_release_terminal "sse requests reached terminal states after release (see window-verdict.json)" \
  || fail loads_release_terminal "sse requests not all terminal after release (see window-verdict.json sse_terminal_states)"

# 全程止损复核（击穿即立即终止；此处为前景点检后备）。
[ "$(tmp_free_mb)" -gt 16 ] || stop_loss_exit "收尾检查"
kill "$MONITOR_PID" 2>/dev/null
FLOOR_BREACHES=$(awk '$2 <= 16 {c++} END {print c+0}' "$FLOOR_LOG")
[ "$FLOOR_BREACHES" -eq 0 ] || fail tmpfs_floor_16mib "monitor recorded $FLOOR_BREACHES samples at/below 16MiB"

# 证据保全：负载状态快照 + 存储账本 + 日志复制进证据目录（LAW 8：只新增，不覆盖；缺失如实登记）。
{
  printf 'script_version=exp2-window.sh+20261114 (targeted four-load common window)\n'
  printf 'copy_time_utc=%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  for f in loads-active.json loads-done.json cancel-observations.json; do
    if [ -f "$SCRATCH/$f" ]; then
      if cp "$SCRATCH/$f" "$EVID/$f"; then
        printf '%s_source_sha256=%s\n' "$f" "$(sha256sum "$SCRATCH/$f" | awk '{print $1}')"
        printf '%s_copy_sha256=%s\n' "$f" "$(sha256sum "$EVID/$f" | awk '{print $1}')"
      else
        printf '%s: COPY FAILED (registered honestly, not faked)\n' "$f"
      fi
    else
      printf '%s: MISSING in %s at copy time (registered honestly, not faked)\n' "$f" "$SCRATCH"
    fi
  done
  if [ -f "$SCRATCH/.tmp/actor/runtime/.claw-storage-ledger.json" ]; then
    cp "$SCRATCH/.tmp/actor/runtime/.claw-storage-ledger.json" "$EVID/storage-ledger-final.json" \
      && printf 'storage-ledger-final copied sha256=%s\n' \
         "$(sha256sum "$EVID/storage-ledger-final.json" | awk '{print $1}')"
  else
    printf 'storage ledger MISSING at copy time (registered honestly)\n'
  fi
  for lg in "$SCRATCH/.tmp/actor/logs/"*.jsonl; do
    [ -f "$lg" ] && cp "$lg" "$EVID/actor-$(basename "$lg")"
  done
  # 挂流请求终态与取消事件的持久证据（设计书 §7.1）：db+wal+shm 三件套成组复制，副本上可恢复读取。
  mkdir -p "$EVID/db-final"
  for dbf in memory.sqlite3 memory.sqlite3-wal memory.sqlite3-shm; do
    if [ -f "$SCRATCH/.tmp/actor/$dbf" ]; then
      if cp "$SCRATCH/.tmp/actor/$dbf" "$EVID/db-final/$dbf"; then
        printf '%s copied sha256=%s\n' "$dbf" "$(sha256sum "$EVID/db-final/$dbf" | awk '{print $1}')"
      else
        printf '%s: COPY FAILED (registered honestly, not faked)\n' "$dbf"
      fi
    else
      printf '%s: MISSING (registered honestly, not faked)\n' "$dbf"
    fi
  done
} > "$EVID/loads-evidence.txt" 2>&1
sha256sum "$EVID/window-observations.jsonl" "$EVID/window-verdict.json" \
  > "$EVID/window-sha256.txt" 2> "$EVID/window-sha256.errors.log"

if [ "${#FAILED[@]}" -gt 0 ]; then
  printf 'failed criteria: %s\n' "${FAILED[*]}"
  exit 1
fi
printf 'exp2-window: all criteria passed\n'
exit 0
