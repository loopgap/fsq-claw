#!/usr/bin/env bash
# Restart-permit fail-closed host simulation with the image's data layout.
# First start registers; restart-permit grants one boot; a third start without
# a permit must fail with "restart permit has not been granted".
set -u
SCRIPT_DIR=$(cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=${REPO_ROOT:-$(cd "$SCRIPT_DIR/../../../.." && pwd)}
BUNDLE_DIR=${BUNDLE_DIR:-$REPO_ROOT/.tmp/deploy-candidate-22d01d5/bundle}
EVIDENCE_DIR=${EVIDENCE_DIR:-$REPO_ROOT/.sisyphus/evidence/deploy-22d01d5-20261211/round-20261211-image}
QEMU=${QEMU:-/usr/bin/qemu-aarch64-static}
CLAW="${CLAW_BIN:-$BUNDLE_DIR/bin/claw}"
LOG=${LOG:-$EVIDENCE_DIR/host-restart-simulation.log}
ROOT=${ROOT:-/tmp/fsq-restart-sim}
mkdir -p "$EVIDENCE_DIR"
: > "$LOG"
rm -rf "$ROOT"
mkdir -p "$ROOT/var/lib/claw-agent"
chmod 700 "$ROOT/var/lib/claw-agent"
cleanup() { [ -n "${pid:-}" ] && kill "$pid" 2>/dev/null || true; [ -n "${pid:-}" ] && wait "$pid" 2>/dev/null || true; }
trap cleanup EXIT
[ -x "$QEMU" ] || { echo "QEMU_MISSING=$QEMU" >> "$LOG"; cat "$LOG"; exit 1; }
[ -f "$CLAW" ] || { echo "CLAW_MISSING=$CLAW" >> "$LOG"; cat "$LOG"; exit 1; }
cd "$ROOT/var/lib/claw-agent" || exit 1
start() {
  label="$1"; sock="$2"
  rm -f "$sock"
  "$QEMU" -L /usr/aarch64-linux-gnu "$CLAW" serve --socket "$sock" --principal operator >> "$LOG" 2>&1 &
  pid=$!
  for _ in $(seq 1 200); do
    if [ -S "$sock" ]; then break; fi
    if ! kill -0 "$pid" 2>/dev/null; then break; fi
    sleep 0.05
  done
  sleep 1
  if kill -0 "$pid" 2>/dev/null; then alive=yes; else alive=no; fi
  echo "RUN=$label ALIVE_AFTER_1S=$alive SOCKET=$(test -S "$sock" && echo yes || echo no)" >> "$LOG"
}
stop() {
  kill "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
  pid=""
  sleep 0.3
}
start first "$ROOT/var/lib/claw-agent/runtime1.sock"
stop
echo "FIRST_RECORD=$(test -f "$ROOT/var/lib/claw-agent/memory/control/restart-budget.json" && echo yes || echo no)" >> "$LOG"
"$QEMU" -L /usr/aarch64-linux-gnu "$CLAW" restart-permit --data-dir "$ROOT/var/lib/claw-agent/memory" >> "$LOG" 2>&1
echo "PERMIT_RC=$?" >> "$LOG"
start second "$ROOT/var/lib/claw-agent/runtime2.sock"
stop
start third "$ROOT/var/lib/claw-agent/runtime3.sock"
stop
echo "RESTART_STATE_FINAL" >> "$LOG"
"$QEMU" -L /usr/aarch64-linux-gnu "$CLAW" restart-state --data-dir "$ROOT/var/lib/claw-agent/memory" >> "$LOG" 2>&1
echo "RESTART_STATE_RC=$?" >> "$LOG"
echo "RESTART_SIM_DONE" >> "$LOG"
cat "$LOG"
if ! grep -q 'RUN=first ALIVE_AFTER_1S=yes' "$LOG"; then exit 1; fi
if ! grep -q 'PERMIT_RC=0' "$LOG"; then exit 1; fi
if ! grep -q 'RUN=second ALIVE_AFTER_1S=yes' "$LOG"; then exit 1; fi
if ! grep -q 'RUN=third ALIVE_AFTER_1S=no' "$LOG"; then exit 1; fi
if ! grep -q 'restart permit has not been granted' "$LOG"; then exit 1; fi
