#!/usr/bin/env bash
# exp2-api47.sh — 阶段三实验二：官方 API 47 FakeIo（robotd 0.18.4）+ 四合一满载紧急停止
# 依据：docs/specs/2026-11-07-fsq-claw-execution-plan.md 第 57 行；
#       integrations/microduck/README.md（恢复与计时补丁配方，第 5-14、39-48 行）；
#       docs/specs/2026-11-05-rust-backend-python-validation.md 第 140 行（50 Hz/20 ms）、第 168 行（种子 47/4701/4702）、第 242 行（640 字节 PCM 块）。
# 容器内执行（宿主为 Git Bash 时必须禁 MSYS 路径改写并指定工作目录，否则 cargo 无 manifest、探针 cwd 错误）：
#   MSYS_NO_PATHCONV=1 docker exec -w /workspace fsq-claw-stage3 bash /workspace/.tmp/stage3/exp2-api47.sh
# 退出码：0=全部判据通过；70=EX_STOP_LOSS（/tmp 16 MiB 止损击穿，立即终止）；
#         其他非 0=红（打印失败判据名）。
set -u

WORKSPACE=/workspace
EVID=/evidence/exp2
SCRATCH=/tmp/exp2
ROBOTD_SRC=/tmp/robotd-src
ROBOTD_TARGET=/robotd-target
CLAW_TARGET=/build-target
ROBOTD_COMMIT=microduck-d13be2c1a2f4b1e0b0e499b08b92f870518b1384
SRC_BASE="$WORKSPACE/.tmp/microduck-fake-takeover/$ROBOTD_COMMIT"
PATCH_DIR="$WORKSPACE/integrations/microduck"
TEST_DIR="$WORKSPACE/integrations/microduck"
EXPECTED_LOCK_SHA=1e02344108241979d1b6485967574ed7d4e5f6343477aa65af34d02d4c6947c7  # fsq-claw 冻结锁（执行计划 §1.1）

FAILED=()
pass() { printf 'PASS %s: %s\n' "$1" "$2" | tee -a "$EVID/criteria.log"; }
fail() { printf 'RED %s: %s\n' "$1" "$2" | tee -a "$EVID/criteria.log"; FAILED+=("$1"); }
die()  { fail "$1" "$2"; printf 'failed criteria: %s\n' "${FAILED[*]}"; exit 1; }

tmp_free_mb() { df -m /tmp | awk 'NR==2 {print $4}'; }

# LAW 8 护栏（2026-11-14 补，第二轮复审发现）：/evidence/exp2 已存在即拒绝执行——
# 重跑必须先人工归档旧证据目录，绝不截断历史 criteria.log 或覆盖历史 loads-json 副本（§九）。
if [ -e "$EVID" ]; then
  printf 'refusing to start: %s already exists (LAW 8: archive it first, never overwrite)\n' "$EVID" >&2
  exit 2
fi
mkdir -p "$EVID" "$SCRATCH"
: > "$EVID/criteria.log"

# /tmp 16 MiB 止损看护：后台采样每 2 秒记录一次空闲值；一旦 ≤16 MiB 立即对主进程
# 发 SIGTERM，主进程以 EX_STOP_LOSS=70 终止（与阶段四 fault-timeline.sh 语义一致），
# 不再等到实验结束才事后判红。
EX_STOP_LOSS=70
MAIN_PID=$$
FG_PID=""     # 当前以前台等价方式（后台+wait）在跑的长时子进程 PID（见 run_fg）
DRIVER_PID="" # 四合一负载驱动（后台长驻，见主流程）
MONITOR_PID="" # 先于 TERM trap 初始化（复审发现：trap 安装与赋值之间的信号会触发 set -u 未绑定）
FLOOR_LOG="$EVID/tmp-floor.log"
stop_loss_exit() { # stop_loss_exit [场景说明] — /tmp 止损击穿：立即终止
  local free reason="${1:-止损看护采样}"
  free=$(tmp_free_mb)
  printf '%s %s\n' "$(date +%s)" "$free" >> "$FLOOR_LOG"
  fail tmpfs_floor_16mib "free=${free}MiB ≤16MiB（${reason}）— immediate stop-loss termination"
  printf 'EX_STOP_LOSS: /tmp 空闲 %s MiB 低于止损线 16 MiB，立即终止\n' "$free" >&2
  [ -n "$FG_PID" ] && kill "$FG_PID" 2>/dev/null
  [ -n "$DRIVER_PID" ] && kill "$DRIVER_PID" 2>/dev/null
  kill "$MONITOR_PID" 2>/dev/null
  exit "$EX_STOP_LOSS"
}
trap stop_loss_exit TERM
( while :; do
    free=$(tmp_free_mb)
    printf '%s %s\n' "$(date +%s)" "$free" >> "$FLOOR_LOG"
    [ "${free:-999999}" -gt 16 ] || kill -TERM "$MAIN_PID"
    sleep 2
  done ) &
MONITOR_PID=$!
trap 'kill "$MONITOR_PID" 2>/dev/null' EXIT

# 前台等价执行器（复核修复）：bash 在前台子进程运行期间会推迟 TERM trap 执行，
# 止损信号退化为"当前前台命令结束后才终止"。把长时子进程放后台并用 wait 等待
# （wait 可被 trap 打断），止损 SIGTERM 即可立即进入 stop_loss_exit；
# stop_loss_exit 会同时终止在跑的子进程与负载驱动，避免止损退出后继续占用 /tmp。
run_fg() { # run_fg <命令...> — 前台语义（继承调用处的重定向与退出码）
  "$@" &
  FG_PID=$!
  wait "$FG_PID"
  local rc=$?
  FG_PID=""
  return "$rc"
}
run_fg_in() { # run_fg_in <目录> <命令...> — cd 到目录后以前台等价执行
  local dir="$1"; shift
  ( cd "$dir" && "$@" ) &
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

# 前置工具链：robotd 与 claw 侧编译需要 cargo/rustc；api47 与计时脚本需要 python3；补丁需要 patch。
# 登录壳（bash -l/-lc）会 source /etc/profile 重置 PATH，丢掉镜像 Dockerfile 第 6 行
# 注入的 /usr/local/cargo/bin；按镜像自身布局恢复。cargo 真缺失时下方判定仍会记红终止。
command -v cargo >/dev/null 2>&1 || export PATH="/usr/local/cargo/bin:$PATH"
command -v cargo >/dev/null 2>&1 || die toolchain_missing "cargo not in PATH"
command -v rustc >/dev/null 2>&1 || die toolchain_missing "rustc not in PATH"
command -v python3 >/dev/null 2>&1 || die python3_missing "python3 not in PATH (test_fake_socket.py/test_api47_seeded.py/test_timing_binary.py 需要)"
command -v patch >/dev/null 2>&1 || die patch_missing "patch(1) not in PATH"
LOCK_SHA=$(sha256sum "$WORKSPACE/Cargo.lock" | awk '{print $1}')
[ "$LOCK_SHA" = "$EXPECTED_LOCK_SHA" ] || die lockfile_identity "fsq-claw Cargo.lock sha256=$LOCK_SHA"
pass lockfile_identity "fsq-claw Cargo.lock matches frozen value"

# 判据 robotd_source_recovery：卷 fsq-microduck-fake-takeover-20261105 已不存在（docker volume ls 为空，2026-11-10 勘察），
# 从勘察源码恢复：agent 补丁已应用的工作区副本（robotd 0.18.4，commit d13be2c1）。
[ -f "$SRC_BASE/Cargo.toml" ] || die robotd_source_recovery "$SRC_BASE not found"
grep -q '^version = "0.18.4"' "$SRC_BASE/Cargo.toml" || die robotd_source_recovery "robotd workspace version is not 0.18.4"
rm -rf "$ROBOTD_SRC"
run_fg cp -a "$SRC_BASE" "$ROBOTD_SRC" || die robotd_source_recovery "copy to $ROBOTD_SRC failed"
if grep -q '^mod agent;' "$ROBOTD_SRC/robotd/src/main.rs" && [ -f "$ROBOTD_SRC/robotd/src/agent.rs" ]; then
  pass robotd_source_recovery "agent patch already applied in recovered source (robotd 0.18.4)"
else
  patch -s -p1 -d "$ROBOTD_SRC" < "$PATCH_DIR/robotd-agent.patch" \
    || die robotd_source_recovery "robotd-agent.patch failed to apply"
  pass robotd_source_recovery "robotd-agent.patch applied to clean source"
fi

# 判据 robotd_timing_patch_applied：按 README 第 40-42 行，计时补丁在接管补丁之后应用（独立诊断构建）。
if grep -q '^mod timing;' "$ROBOTD_SRC/robotd/src/main.rs"; then
  pass robotd_timing_patch_applied "timing patch already present"
else
  patch --dry-run -s -p1 -d "$ROBOTD_SRC" < "$PATCH_DIR/robotd-timing.patch" \
    && patch -s -p1 -d "$ROBOTD_SRC" < "$PATCH_DIR/robotd-timing.patch" \
    || die robotd_timing_patch_applied "robotd-timing.patch failed to apply after agent patch"
  pass robotd_timing_patch_applied "robotd-timing.patch applied"
fi

# 离线 cargo 环境（只读挂载 + 可写 CARGO_HOME）。
export CARGO_NET_OFFLINE=true
export CARGO_HOME=/tmp/cargo-home
mkdir -p "$CARGO_HOME"
[ -e "$CARGO_HOME/registry" ] || ln -s /usr/local/cargo/registry "$CARGO_HOME/registry"
[ -e "$CARGO_HOME/git" ] || ln -s /usr/local/cargo/git "$CARGO_HOME/git"

# 判据 robotd_offline_deps：离线依赖解析（registry 挂载内含 robotd 依赖）。
cargo tree --locked --offline -p robotd --manifest-path "$ROBOTD_SRC/Cargo.toml" > "$EVID/robotd-tree.txt" 2>&1 \
  || die robotd_offline_deps "cargo tree --locked --offline -p robotd failed (see robotd-tree.txt)"
pass robotd_offline_deps "cargo tree --locked --offline -p robotd resolved"

# 判据 robotd_rebuild：容器内按 timing patch 重建（独立 CARGO_TARGET_DIR，README 第 43 行）。
export CARGO_TARGET_DIR="$ROBOTD_TARGET"
run_fg cargo build --locked --offline -p robotd --manifest-path "$ROBOTD_SRC/Cargo.toml" \
  > "$EVID/robotd-build.log" 2>&1
RC=$?
[ "$RC" -eq 0 ] || die robotd_rebuild "cargo build -p robotd exit=$RC (see robotd-build.log)"
ROBOTD_BIN="$ROBOTD_TARGET/debug/robotd"
[ -x "$ROBOTD_BIN" ] || die robotd_rebuild "$ROBOTD_BIN missing after build"
sha256sum "$ROBOTD_BIN" > "$EVID/robotd-sha256.txt"
pass robotd_rebuild "exit=0; $(cat "$EVID/robotd-sha256.txt")"

# 判据 robotd_agent_unit_tests：cargo test -p robotd --bin robotd agent::tests（4 例）。
run_fg cargo test --locked --offline -p robotd --manifest-path "$ROBOTD_SRC/Cargo.toml" \
  --bin robotd agent::tests > "$EVID/robotd-agent-tests.log" 2>&1
RC=$?
[ "$RC" -eq 0 ] || die robotd_agent_unit_tests "exit=$RC (see robotd-agent-tests.log)"
pass robotd_agent_unit_tests "$(grep -o '[0-9]* passed; [0-9]* failed' "$EVID/robotd-agent-tests.log" | tail -1)"

# 判据 api47_fake_socket：test_fake_socket.py（FakeIo 假体全流程，README 第 12 行）。
run_fg_in "$TEST_DIR" python3 -B test_fake_socket.py "$ROBOTD_BIN" > "$EVID/fake-socket.log" 2>&1
RC=$?
[ "$RC" -eq 0 ] || die api47_fake_socket "exit=$RC (see fake-socket.log)"
pass api47_fake_socket "test_fake_socket.py exit=0"

# 判据 api47_seeded_47_4701_4702：固定种子 47/4701/4702（脚本主入口内置三种子，README 第 13 行、主规格第 168 行）。
run_fg_in "$TEST_DIR" python3 -B test_api47_seeded.py "$ROBOTD_BIN" > "$EVID/api47-seeded.log" 2>&1
RC=$?
[ "$RC" -eq 0 ] || die api47_seeded_47_4701_4702 "exit=$RC (see api47-seeded.log)"
grep -c 'seed.*passed' "$EVID/api47-seeded.log" | grep -q '^3$' \
  || die api47_seeded_47_4701_4702 "expected 3 seed-passed lines, see api47-seeded.log"
pass api47_seeded_47_4701_4702 "seeds 47/4701/4702 all passed"

# ── 四合一满载：慢 SSE + 持续写 + 20ms 阻塞 + PCM 占满 ─────────────────────
# 判据 blocking_20ms_miss_registered：test_timing_binary.py 注入 40000us（>20ms 截止）已知阻塞，
# 自证 late_completed_periods ≥1 且 coverage_status=counts_available（失守被登记而非丢弃，README 第 35-50 行）。
run_fg_in "$TEST_DIR" python3 -B test_timing_probe.py > "$EVID/timing-probe.log" 2>&1
RC=$?
[ "$RC" -eq 0 ] || fail timing_probe_selfcheck "test_timing_probe.py exit=$RC"
run_fg_in "$TEST_DIR" python3 -B test_timing_binary.py "$ROBOTD_BIN" /tmp/exp2 > "$EVID/timing-binary.log" 2>&1
RC=$?
[ "$RC" -eq 0 ] && pass blocking_20ms_miss_registered "injected 40ms blocking registered as late periods (≥1), coverage counts_available" \
  || fail blocking_20ms_miss_registered "test_timing_binary.py exit=$RC (see timing-binary.log)"
[ "$(tmp_free_mb)" -gt 16 ] || stop_loss_exit "计时探针后检查"

# 空间错峰：claw 测试编译前清理 robotd 编译中间产物（保留 robotd 二进制本体供后续实验使用）。
rm -rf "$ROBOTD_TARGET/debug/deps" "$ROBOTD_TARGET/debug/build" \
       "$ROBOTD_TARGET/debug/.fingerprint" "$ROBOTD_TARGET/debug/incremental" 2>/dev/null
[ -x "$ROBOTD_BIN" ] || die robotd_rebuild "robotd binary lost during intermediate cleanup"
printf 'robotd intermediates cleaned; /tmp free=%s MiB\n' "$(tmp_free_mb)" | tee -a "$EVID/criteria.log"

# claw 侧单次 --no-run（claw-runtime robot 特性 + claw-device-bridge），随后按名称过滤复用。
export CARGO_TARGET_DIR="$CLAW_TARGET"
run_fg cargo test --locked --offline -p claw-runtime --features robot -p claw-device-bridge --no-run \
  > "$EVID/claw-compile-no-run.log" 2>&1
RC=$?
[ "$RC" -eq 0 ] || die claw_estop_compile "cargo test --no-run exit=$RC (see claw-compile-no-run.log)"
DEPS="$CLAW_TARGET/debug/deps"
find_bin() { local f; for f in "$DEPS/$1"-*; do [ -x "$f" ] && [ -f "$f" ] && { printf '%s' "$f"; return 0; }; done; return 1; }
RBRAIN_BIN=$(find_bin robot_brain)          || die claw_estop_compile "robot_brain test binary not found"
RCTRL_BIN=$(find_bin robot_controller)      || die claw_estop_compile "robot_controller test binary not found"
run_fg cargo build --locked --offline -p claw-runtime --example resource_probe > "$EVID/probe-build.log" 2>&1
RC=$?
[ "$RC" -eq 0 ] || die probe_binary_build "resource_probe example build exit=$RC"
PROBE_BIN="$CLAW_TARGET/debug/examples/resource_probe"
[ -x "$PROBE_BIN" ] || die probe_binary_build "$PROBE_BIN missing"
pass claw_estop_compile "single --no-run exit=0; estop/probe binaries reused by filter"

# 四合一负载驱动：慢 SSE（model_hold 挂流）+ 持续写（start/ack 循环）+ PCM 占满）640B/20ms 块注满队列）。
# 写腿在挂流前建载 ack——model_hold 持有期间模型调用不返回（resource_probe.rs:146-154），写腿无法落定（实测）；
# 随后挂流 + PCM 占满。三腿登记后写 loads-active.json 并保持，等紧急停止测试完成后收尾写 loads-done.json。
# 2026-11-14 定向复测轮（执行书 §五）：驱动体提取为共享源文件 .tmp/stage3/four-loads-driver.py，
# 与 exp2-window.sh 单一事实源（两份驱动副本漂移会使定向窗口证据对 exp2 失效）。提取在容器内完成，
# 提取时点驱动 sha256 为 f9c83894…（历史值）；现行驱动为观测修订版 2c121023…（设计书 §7.1），运行时身份以下方 EXPECTED_DRIVER_SHA 实测为准；
# 每次执行把实际驱动 sha 记入判据日志，负载语义未变（§十一：判据与负载生成规则未改，无需重跑历史实验）。
EXPECTED_DRIVER_SHA=2c12102330250a32d135b63f3a39f14ead815161558fdf8c07695d7c26d958a0  # 观测修订版（设计书 §7.1）：+取消应答记录，取消语义不变
cp "$WORKSPACE/.tmp/stage3/four-loads-driver.py" "$SCRATCH/four-loads-driver.py" \
  || die four_loads_driver_shared "driver copy from shared source failed"
DRIVER_SHA=$(sha256sum "$SCRATCH/four-loads-driver.py" | awk '{print $1}')
[ "$DRIVER_SHA" = "$EXPECTED_DRIVER_SHA" ] || die four_loads_driver_shared "driver sha drift: $DRIVER_SHA (expected $EXPECTED_DRIVER_SHA)"
printf 'four-loads-driver.py sha256: %s\n' "$DRIVER_SHA" >> "$EVID/criteria.log"
# 探针测试根：resource_probe 要求 temp_root=<探针 cwd>/.tmp 必须已存在，且数据目录位于其下
# （crates/claw-runtime/examples/resource_probe.rs:599-609），探针自行 create_dir 叶子目录。
# 驱动以 cwd=$SCRATCH 启动探针，故此处备好干净可写的 $SCRATCH/.tmp；并清除三类哨兵文件：
# loads-stop 残留会让驱动立即收尾（紧急停止组空载空转），active/done 残留会让下方判据伪造 PASS。
rm -rf "$SCRATCH/.tmp"
mkdir -p "$SCRATCH/.tmp"
rm -f "$SCRATCH/loads-active.json" "$SCRATCH/loads-done.json" "$SCRATCH/loads-stop"
python3 "$SCRATCH/four-loads-driver.py" "$PROBE_BIN" "$SCRATCH/.tmp/actor" "$SCRATCH" 1800 \
  > "$EVID/four-loads-driver.log" 2>&1 &
DRIVER_PID=$!

# 等三腿活跃（超时 120s），随后满载期间运行紧急停止组。
LOADS_ACTIVE=0
for _ in $(seq 1 240); do
  [ -f "$SCRATCH/loads-active.json" ] && { LOADS_ACTIVE=1; break; }
  sleep 0.5
done
if [ "$LOADS_ACTIVE" -eq 1 ]; then
  pass four_loads_active "slow SSE + 10 persistent writes + PCM queue full all registered; estop group starts under load"
else
  fail four_loads_active "loads did not reach active state within 120s (see four-loads-driver.log)"
fi

# 判据 estop_not_queued：满载下紧急停止走保留安全道不被普通队列阻塞/饥饿。
run_fg env FSQ_ROBOT_SIMULATION_METRICS=1 "$RBRAIN_BIN" --exact robot_simulation_stress --nocapture \
  > "$EVID/estop-stress.log" 2>&1
RC=$?
[ "$RC" -eq 0 ] || fail estop_not_queued "robot_simulation_stress exit=$RC (see estop-stress.log)"
grep -o 'safety_starvation=[0-9]*' "$EVID/estop-stress.log" | tail -1 | grep -q '=0$' \
  && pass estop_not_queued "robot_simulation_stress metrics: safety_starvation=0" \
  || fail estop_not_queued "safety_starvation metric missing/nonzero (see estop-stress.log)"

# 判据 estop_latch_order：设备桥紧急停止不被旧写超越/不重排（robot_controller estop 组）。
run_fg "$RCTRL_BIN" --exact \
  emergency_stop_latches_before_a_later_motion \
  emergency_stop_cannot_be_overtaken_by_an_older_motion_write \
  motion_waiting_behind_emergency_stop_is_rechecked_and_rejected \
  stop_is_global_and_releases_control_lease > "$EVID/estop-latch.log" 2>&1
RC=$?
[ "$RC" -eq 0 ] && pass estop_latch_order "4 estop ordering tests passed" \
  || fail estop_latch_order "exit=$RC (see estop-latch.log)"

# 判据 lease_epoch_increment：停止释放租约后再取租约 epoch 递增，旧 epoch 信封在发送前被拒。
run_fg "$RCTRL_BIN" --exact \
  v2_envelope_rejects_epoch_mismatch_before_sending_stop \
  v2_envelope_still_rejects_zero_epoch_motion > "$EVID/lease-epoch.log" 2>&1
RC=$?
[ "$RC" -eq 0 ] && pass lease_epoch_increment "epoch mismatch/zero-epoch rejection tests passed" \
  || fail lease_epoch_increment "exit=$RC (see lease-epoch.log)"

# 负载保持结束：通知驱动收尾（取消挂流、关 model_hold、结算语音轮）。
touch "$SCRATCH/loads-stop"

# 收尾：等负载驱动退出并核对三腿登记。
wait "$DRIVER_PID"; DRIVER_RC=$?
[ -f "$SCRATCH/loads-done.json" ] || fail four_loads_active "loads-done.json missing after driver exit=$DRIVER_RC"

# 证据保全（执行书 §五 2026-11-14）：把驱动写出的两个负载状态快照复制进证据目录，
# 供事后审计核对四合一满载各腿状态。判据不改（上方 loads-active/done 存在性检查原样保留），
# 驱动写入逻辑不动；文件缺失或复制失败时在 loads-evidence.txt 如实登记，绝不伪造。
LOADS_EVID_TXT="$EVID/loads-evidence.txt"
LOADS_COPY_TS=$(date -u +%Y-%m-%dT%H:%M:%SZ)
{
  printf 'script_version=exp2-api47.sh+evidfix-20261114 (loads-json preservation insert)\n'
  printf 'copy_time_utc=%s\n' "$LOADS_COPY_TS"
  for loads_file in loads-active.json loads-done.json; do
    if [ -f "$SCRATCH/$loads_file" ]; then
      if cp "$SCRATCH/$loads_file" "$EVID/$loads_file"; then
        printf '%s: copied %s -> %s\n' "$loads_file" "$SCRATCH/$loads_file" "$EVID/$loads_file"
        printf '%s_source_sha256=%s\n' "$loads_file" "$(sha256sum "$SCRATCH/$loads_file" | awk '{print $1}')"
        printf '%s_copy_sha256=%s\n' "$loads_file" "$(sha256sum "$EVID/$loads_file" | awk '{print $1}')"
      else
        printf '%s: COPY FAILED from %s to %s (registered honestly, not faked)\n' \
          "$loads_file" "$SCRATCH/$loads_file" "$EVID/$loads_file"
      fi
    else
      printf '%s: MISSING in %s at copy time (registered honestly, not faked)\n' \
        "$loads_file" "$SCRATCH"
    fi
  done
} > "$LOADS_EVID_TXT"

# 全程止损复核（击穿即立即终止；此处为前景点检后备）。
[ "$(tmp_free_mb)" -gt 16 ] || stop_loss_exit "收尾检查"
kill "$MONITOR_PID" 2>/dev/null
FLOOR_BREACHES=$(awk '$2 <= 16 {c++} END {print c+0}' "$FLOOR_LOG")
[ "$FLOOR_BREACHES" -eq 0 ] || fail tmpfs_floor_16mib "monitor recorded $FLOOR_BREACHES samples at/below 16MiB"

if [ "${#FAILED[@]}" -gt 0 ]; then
  printf 'failed criteria: %s\n' "${FAILED[*]}"
  exit 1
fi
printf 'exp2-api47: all criteria passed\n'
exit 0
