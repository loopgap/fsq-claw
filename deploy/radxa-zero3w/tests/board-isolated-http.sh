#!/usr/bin/env bash
# Isolated HTTP API matrix on a private socket and loopback port.
# Run on the board as root. Expected: HTTP_MATRIX_PASS.
set -u
ROOT=${ROOT:-/tmp/claw-http-test}
CLAW=${CLAW:-/opt/fsq-claw/bin/claw}
GW=${GW:-/opt/fsq-claw/bin/claw-gateway}
PY=${PY:-/tmp/http-api-matrix.py}
TOKEN=${TOKEN:-http-test-token-20261212}
LOG="$ROOT/http.log"
mkdir -p "$ROOT"
exec > >(tee -a "$LOG") 2>&1
say(){ printf '%s\n' "$*"; }
SP=""; GP=""
cleanup(){ [ -n "$GP" ] && kill -9 "$GP" 2>/dev/null || true; [ -n "$SP" ] && kill -9 "$SP" 2>/dev/null || true; [ -n "$GP" ] && wait "$GP" 2>/dev/null || true; [ -n "$SP" ] && wait "$SP" 2>/dev/null || true; }
trap cleanup EXIT HUP INT TERM
rm -rf "$ROOT/run" "$ROOT/runtime" "${ROOT:?}/home"
mkdir -p "$ROOT/run" "$ROOT/runtime" "$ROOT/home/.config"; chmod 700 "$ROOT/run"
cat > "$ROOT/runtime/config.toml" <<EOF
[workspace]
memory_dir = "$ROOT/runtime"
logs_dir = "$ROOT/runtime/logs"
temp_dir = "$ROOT/runtime/tmp"

[[extensions.skills]]
path = "/opt/fsq-claw/skills"
required = false
EOF
say "HTTP_TEST_START=$(date -Is) ROOT=$ROOT"
( cd "$ROOT/runtime" && HOME="$ROOT/home" XDG_CONFIG_HOME="$ROOT/home/.config" FSQ_RESOURCE_PROFILE=diagnostic "$CLAW" serve --socket "$ROOT/run/runtime.sock" --principal operator --microduck-socket /run/robotd.sock ) >> "$LOG" 2>&1 &
SP=$!
for _ in $(seq 1 100); do [ -S "$ROOT/run/runtime.sock" ] && break; sleep 0.1; done
FSQ_GATEWAY_SOCKET="$ROOT/run/runtime.sock" FSQ_GATEWAY_PRINCIPAL=operator FSQ_GATEWAY_TOKEN="$TOKEN" FSQ_GATEWAY_LISTEN=127.0.0.1:18084 FSQ_RESOURCE_PROFILE=diagnostic "$GW" >> "$LOG" 2>&1 &
GP=$!
ok=0
for _ in $(seq 1 100); do c=$(curl -s -o /dev/null -w '%{http_code}' --max-time 1 http://127.0.0.1:18084/v1/runtime || true); [ "$c" = 401 ] && { ok=1; break; }; sleep 0.1; done
say "GATEWAY_READY=$ok HTTP=$c"
[ "$ok" = 1 ] || exit 20
python3 "$PY" --base http://127.0.0.1:18084 --token "$TOKEN" | tee -a "$LOG"; PRC=${PIPESTATUS[0]}
say "HTTP_MATRIX_RC=$PRC"
[ "$PRC" = 0 ] || exit 21
say "HTTP_MATRIX_PASS"
