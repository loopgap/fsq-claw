#!/usr/bin/env bash
# Isolated board runtime restart/recovery test.
#
# Runs a SECOND claw host/gateway on a private socket and loopback port. It does
# not touch the live /run/claw-agent socket, live 8080 listener, or live data
# root. The test deliberately kills the host with SIGKILL, requests the restart
# permit through the product CLI, restarts on a fresh socket, then asserts the
# API and health probe recover.
#
# Run on the board as root:
#   sudo -n bash board-isolated-runtime.sh
#
# Expected: ISO_RUNTIME_PASS; evidence stays in $ROOT/iso.log.
set -u
ROOT=${ROOT:-/tmp/claw-iso-test}
CLAW=${CLAW:-/opt/fsq-claw/bin/claw}
GW=${GW:-/opt/fsq-claw/bin/claw-gateway}
PROBE=${PROBE:-/opt/fsq-claw/board/health-probe.sh}
[ -x "$PROBE" ] || PROBE=/tmp/fsq-tests-r2/health-probe.sh
TOKEN=${TOKEN:-iso-test-token-20261212}
LOG="$ROOT/iso.log"
mkdir -p "$ROOT"
exec > >(tee -a "$LOG") 2>&1
say(){ printf '%s\n' "$*"; }
SERVE_PID=""; GW_PID=""; SERVE_PID2=""; GW_PID2=""
cleanup(){
  for p in "$GW_PID" "$SERVE_PID" "$GW_PID2" "$SERVE_PID2"; do
    [ -n "$p" ] && kill -9 "$p" 2>/dev/null || true
    [ -n "$p" ] && wait "$p" 2>/dev/null || true
  done
}
trap cleanup EXIT HUP INT TERM
rm -rf "$ROOT/run" "$ROOT/run2" "$ROOT/runtime" "${ROOT:?}/home"
mkdir -p "$ROOT/run" "$ROOT/runtime" "$ROOT/home/.config"
chmod 700 "$ROOT/run"
cat > "$ROOT/runtime/config.toml" <<EOF
[workspace]
memory_dir = "$ROOT/runtime"
logs_dir = "$ROOT/runtime/logs"
temp_dir = "$ROOT/runtime/tmp"
EOF
say "ISO_START=$(date -Is) ROOT=$ROOT"
say "== start host"
( cd "$ROOT/runtime" && HOME="$ROOT/home" XDG_CONFIG_HOME="$ROOT/home/.config" FSQ_RESOURCE_PROFILE=diagnostic "$CLAW" serve --socket "$ROOT/run/runtime.sock" --principal operator --microduck-socket /run/robotd.sock ) >> "$LOG" 2>&1 &
SERVE_PID=$!
ok=0
for i in $(seq 1 100); do [ -S "$ROOT/run/runtime.sock" ] && { ok=1; break; }; sleep 0.1; done
say "SERVE_PID=$SERVE_PID SOCKET_READY=$ok"
[ "$ok" = 1 ] || exit 20
say "== start gateway"
FSQ_GATEWAY_SOCKET="$ROOT/run/runtime.sock" FSQ_GATEWAY_PRINCIPAL=operator FSQ_GATEWAY_TOKEN="$TOKEN" FSQ_GATEWAY_LISTEN=127.0.0.1:18080 FSQ_RESOURCE_PROFILE=diagnostic "$GW" >> "$LOG" 2>&1 &
GW_PID=$!
ready=0
for i in $(seq 1 100); do code=$(curl -s -o /dev/null -w '%{http_code}' --max-time 1 http://127.0.0.1:18080/v1/runtime || true); [ "$code" = 401 ] && { ready=1; break; }; sleep 0.1; done
say "GW_PID=$GW_PID GATEWAY_READY=$ready HTTP_CODE=$code"
[ "$ready" = 1 ] || exit 21
say "== runtime"
curl -sS -H "Authorization: Bearer $TOKEN" http://127.0.0.1:18080/v1/runtime > "$ROOT/runtime.json"; RRC=$?
say "RUNTIME_RC=$RRC"
[ "$RRC" = 0 ] || exit 22
python3 - "$ROOT/runtime.json" >> "$LOG" 2>&1 <<'PY'
import json,sys
d=json.load(open(sys.argv[1]))
print("runtime_keys="+",".join(sorted(d.keys())))
print("thread_id="+str(d.get("thread_id")))
print("snapshot_fingerprint="+str(d.get("snapshot_fingerprint")))
print("resource_usage="+str(d.get("resource_usage")))
PY
say "== health (before first run; audit may be empty)"
export CLAW_PROBE_BIN=$CLAW
bash "$PROBE" --json --claw "$CLAW" --gateway-addr 127.0.0.1:18080 --gateway-token "$TOKEN" --data-root "$ROOT/runtime" > "$ROOT/health.log" 2>&1; HRC=$?
say "HEALTH_RC=$HRC"
tail -12 "$ROOT/health.log" | tee -a "$LOG"
say "== submit run"
python3 - "$ROOT/runtime.json" "$ROOT/start.json" <<'PY'
import json,sys,uuid
r=json.load(open(sys.argv[1]))
body={"thread_id":r["thread_id"],"request_id":"iso-"+uuid.uuid4().hex,"user_message":"microduck health","snapshot_fingerprint":r["snapshot_fingerprint"]}
json.dump(body,open(sys.argv[2],"w"))
print(json.dumps(body))
PY
START_CODE=$(curl -sS -o "$ROOT/start.resp.json" -w '%{http_code}' --max-time 10 -X POST -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' --data-binary @"$ROOT/start.json" http://127.0.0.1:18080/v1/runs || true)
say "START_CODE=$START_CODE"
[ "$START_CODE" = 200 ] || exit 23
python3 - "$ROOT/start.resp.json" "$ROOT/run_id" >> "$LOG" 2>&1 <<'PY'
import json,sys
d=json.load(open(sys.argv[1]))
print("start_json="+json.dumps(d,ensure_ascii=False))
open(sys.argv[2],"w").write(d.get("run_id",""))
PY
RID=$(cat "$ROOT/run_id" 2>/dev/null || true)
say "RUN_ID_CAPTURED=$RID"
[ -n "$RID" ] || exit 24
say "== poll"
state=""
for i in $(seq 1 50); do
  curl -sS -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:18080/v1/runs/$RID" -o "$ROOT/snap.json" || true
  state=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1])).get("state",""))' "$ROOT/snap.json" 2>/dev/null || true)
  say "poll_$i state=$state"
  case "$state" in completed|completed_pending_ack|failed|cancelled) break;; esac
  sleep 0.2
done
say "FINAL_STATE=$state"
case "$state" in completed_pending_ack) : ;; *) exit 25;; esac
say "== ack"
ACK_CODE=$(curl -sS -o "$ROOT/ack.json" -w '%{http_code}' --max-time 5 -X POST -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' -d '{}' "http://127.0.0.1:18080/v1/runs/$RID/ack" || true)
say "ACK_CODE=$ACK_CODE"
[ "$ACK_CODE" = 200 ] || exit 26
say "== kill host/gateway hard"
kill -9 "$GW_PID" "$SERVE_PID" 2>/dev/null || true
wait "$GW_PID" 2>/dev/null || true
wait "$SERVE_PID" 2>/dev/null || true
sleep 1
say "== restart permit"
"$CLAW" restart-permit --data-dir "$ROOT/runtime" > "$ROOT/restart-permit.log" 2>&1; PRC=$?
say "RESTART_PERMIT_RC=$PRC"
cat "$ROOT/restart-permit.log" | tee -a "$LOG"
"$CLAW" restart-state --data-dir "$ROOT/runtime" > "$ROOT/restart-state.log" 2>&1; SRC=$?
say "RESTART_STATE_RC=$SRC"
cat "$ROOT/restart-state.log" | tee -a "$LOG"
say "== restart host/gateway"
mkdir -p "$ROOT/run2" && chmod 700 "$ROOT/run2"
( cd "$ROOT/runtime" && HOME="$ROOT/home" XDG_CONFIG_HOME="$ROOT/home/.config" FSQ_RESOURCE_PROFILE=diagnostic "$CLAW" serve --socket "$ROOT/run2/runtime.sock" --principal operator --microduck-socket /run/robotd.sock ) >> "$LOG" 2>&1 &
SERVE_PID2=$!
ok2=0
for i in $(seq 1 100); do [ -S "$ROOT/run2/runtime.sock" ] && { ok2=1; break; }; sleep 0.1; done
FSQ_GATEWAY_SOCKET="$ROOT/run2/runtime.sock" FSQ_GATEWAY_PRINCIPAL=operator FSQ_GATEWAY_TOKEN="$TOKEN" FSQ_GATEWAY_LISTEN=127.0.0.1:18080 FSQ_RESOURCE_PROFILE=diagnostic "$GW" >> "$LOG" 2>&1 &
GW_PID2=$!
ready2=0
for i in $(seq 1 100); do code2=$(curl -s -o /dev/null -w '%{http_code}' --max-time 1 http://127.0.0.1:18080/v1/runtime || true); [ "$code2" = 401 ] && { ready2=1; break; }; sleep 0.1; done
say "RESTART_SOCKET_READY=$ok2 GATEWAY_READY=$ready2"
[ "$ok2" = 1 ] && [ "$ready2" = 1 ] || exit 27
say "== post-restart health"
bash "$PROBE" --json --claw "$CLAW" --gateway-addr 127.0.0.1:18080 --gateway-token "$TOKEN" --data-root "$ROOT/runtime" > "$ROOT/health2.log" 2>&1; HRC2=$?
say "HEALTH2_RC=$HRC2"
tail -12 "$ROOT/health2.log" | tee -a "$LOG"
[ "$HRC2" = 0 ] || exit 28
say "== post-restart runtime"
curl -sS -H "Authorization: Bearer $TOKEN" http://127.0.0.1:18080/v1/runtime > "$ROOT/runtime2.json"; RRC2=$?
say "RUNTIME2_RC=$RRC2"
[ "$RRC2" = 0 ] || exit 29
python3 - "$ROOT/runtime2.json" >> "$LOG" 2>&1 <<'PY'
import json,sys
d=json.load(open(sys.argv[1]))
print("runtime2_thread_id="+str(d.get("thread_id")))
PY
say "ISO_RUNTIME_PASS"
