#!/usr/bin/env bash
# Live host E2E: real claw serve + claw-gateway over HTTP (WSL qemu).
# Requires: qemu-aarch64-static, candidate bundle, curl; run as root in WSL.
set -u
SCRIPT_DIR=$(cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=${REPO_ROOT:-$(cd "$SCRIPT_DIR/../../../.." && pwd)}
BUNDLE_DIR=${BUNDLE_DIR:-$REPO_ROOT/.tmp/deploy-candidate-22d01d5/bundle}
EVIDENCE_DIR=${EVIDENCE_DIR:-$REPO_ROOT/.sisyphus/evidence/deploy-22d01d5-20261211/round-20261211-image}
QEMU=${QEMU:-/usr/bin/qemu-aarch64-static}
CLAW="${CLAW_BIN:-$BUNDLE_DIR/bin/claw}"
GW="${GATEWAY_BIN:-$BUNDLE_DIR/bin/claw-gateway}"
PORT=${GATEWAY_PORT:-18081}
LOG=${LOG:-$EVIDENCE_DIR/host-claw-gateway-e2e.log}
ROOT=${ROOT:-/tmp/fsq-host-claw-e2e}
mkdir -p "$EVIDENCE_DIR"
: > "$LOG"
rm -rf "$ROOT"
mkdir -p "$ROOT/data" "$ROOT/.claw"
chmod 700 "$ROOT"
printf '[workspace]\nmemory_dir = "%s"\n' "$ROOT/data" > "$ROOT/.claw/config.toml"
cleanup() {
  [ -n "${gwpid:-}" ] && kill "$gwpid" 2>/dev/null || true
  [ -n "${clawpid:-}" ] && kill "$clawpid" 2>/dev/null || true
  [ -n "${gwpid:-}" ] && wait "$gwpid" 2>/dev/null || true
  [ -n "${clawpid:-}" ] && wait "$clawpid" 2>/dev/null || true
  rm -f "$ROOT/body.$$"
}
trap cleanup EXIT
[ -x "$QEMU" ] || { echo "QEMU_MISSING=$QEMU" >> "$LOG"; cat "$LOG"; exit 1; }
[ -f "$CLAW" ] || { echo "CLAW_MISSING=$CLAW" >> "$LOG"; cat "$LOG"; exit 1; }
[ -f "$GW" ] || { echo "GATEWAY_BIN_MISSING=$GW" >> "$LOG"; cat "$LOG"; exit 1; }
cd "$ROOT" || exit 1
"$QEMU" -L /usr/aarch64-linux-gnu "$CLAW" serve --socket "$ROOT/runtime.sock" --principal operator >> "$LOG" 2>&1 &
clawpid=$!
ready=0
for _ in $(seq 1 200); do
  if [ -S "$ROOT/runtime.sock" ]; then ready=1; break; fi
  if ! kill -0 "$clawpid" 2>/dev/null; then break; fi
  sleep 0.05
done
echo "CLAW_SOCKET_READY=$ready CLAW_PID=$clawpid" >> "$LOG"
if [ "$ready" != 1 ]; then echo "CLAW_SERVE_FAILED" >> "$LOG"; cat "$LOG"; exit 1; fi
export FSQ_GATEWAY_TOKEN=${FSQ_GATEWAY_TOKEN:-host-e2e-token}
export FSQ_GATEWAY_SOCKET="$ROOT/runtime.sock"
export FSQ_GATEWAY_PRINCIPAL=operator
export FSQ_GATEWAY_LISTEN="127.0.0.1:$PORT"
export FSQ_RESOURCE_PROFILE=diagnostic
"$QEMU" -L /usr/aarch64-linux-gnu "$GW" >> "$LOG" 2>&1 &
gwpid=$!
gready=0
for _ in $(seq 1 200); do
  if curl -s -o /dev/null --max-time 1 "http://127.0.0.1:$PORT/healthz"; then gready=1; break; fi
  if ! kill -0 "$gwpid" 2>/dev/null; then break; fi
  sleep 0.05
done
echo "GATEWAY_READY=$gready GATEWAY_PID=$gwpid" >> "$LOG"
probe() {
  name="$1"; token="$2"; path="$3"
  if [ -n "$token" ]; then
    code=$(curl -s -o "$ROOT/body.$$" -w '%{http_code}' --max-time 5 -H "Authorization: Bearer $token" "http://127.0.0.1:$PORT$path" || true)
  else
    code=$(curl -s -o "$ROOT/body.$$" -w '%{http_code}' --max-time 5 "http://127.0.0.1:$PORT$path" || true)
  fi
  body=$(head -c 500 "$ROOT/body.$$" | tr '\n' ' ')
  echo "GET $path token=$([ -n "$token" ] && echo yes || echo no) code=$code probe=$name body=$body" >> "$LOG"
}
probe runtime-noauth "" /v1/runtime
probe runtime-token "$FSQ_GATEWAY_TOKEN" /v1/runtime
probe runtime-badtoken "wrong-token" /v1/runtime
probe healthz-noauth "" /healthz
probe healthz-token "$FSQ_GATEWAY_TOKEN" /healthz
probe v1health-noauth "" /v1/health
probe v1health-token "$FSQ_GATEWAY_TOKEN" /v1/health
probe health-token "$FSQ_GATEWAY_TOKEN" /health
echo "HOST_E2E_DONE" >> "$LOG"
cat "$LOG"
if [ "$gready" != 1 ]; then exit 1; fi
if ! grep -q 'code=200 probe=runtime-token' "$LOG"; then exit 1; fi
