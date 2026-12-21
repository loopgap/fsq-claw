#!/usr/bin/env bash
# P0 regression: /v1/runtime storage_recovery must be visible to health-probe.
# Runs a fake HTTP endpoint only on loopback; does not touch live 8080/data.
set -u
ROOT="${ROOT:-/tmp/claw-runtime-recovery-test}"
PROBE="${PROBE:-/opt/fsq-claw/board/health-probe.sh}"
PORT="${PORT:-18086}"
LOG="$ROOT/runtime-recovery.log"
mkdir -p "$ROOT"
exec > >(tee -a "$LOG") 2>&1
say(){ printf '%s\n' "$*"; }
PID=""
cleanup(){ [ -n "$PID" ] && kill -9 "$PID" 2>/dev/null || true; }
trap cleanup EXIT HUP INT TERM
cat > "$ROOT/fake_runtime.py" <<'PY'
import json, sys
from http.server import BaseHTTPRequestHandler, HTTPServer
class H(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/ok":
            body = {"mode": "ok", "reconciliation_required": False}
            self.send_response(200)
        elif self.path == "/recovery":
            body = {"mode": "storage_recovery", "reconciliation_required": True, "startup_error": "paired recovery failed"}
            self.send_response(200)
        else:
            body = {"error": "unauthorized"}
            self.send_response(401)
        data = json.dumps(body).encode()
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
    def log_message(self, *a):
        pass
HTTPServer(("127.0.0.1", int(sys.argv[1])), H).serve_forever()
PY
python3 "$ROOT/fake_runtime.py" "$PORT" > "$ROOT/fake.log" 2>&1 &
PID=$!
sleep 0.5
expect(){ # name expected_rc expected_status
    local name="$1" want_rc="$2" want_status="$3" out rc
    out="$(bash "$PROBE" --json --only runtime_recovery --gateway-token test --runtime-url "http://127.0.0.1:$PORT/$name" 2>&1)"
    rc=$?
    say "CASE=$name RC=$rc OUT=$out"
    [ "$rc" = "$want_rc" ] || return 1
    case "$out" in *'"status":"'"$want_status"'"'*) return 0 ;; *) return 1 ;; esac
}
ok=0
expect ok 0 pass || ok=1
expect recovery 1 threshold || ok=1
expect unauth 2 unavailable || ok=1
out="$(env -u CLAW_GATEWAY_TOKEN bash "$PROBE" --json --only runtime_recovery --gateway-token-file /nonexistent --runtime-url "http://127.0.0.1:$PORT/ok" 2>&1)"
rc=$?
say "CASE=missing_token RC=$rc OUT=$out"
[ "$rc" = 2 ] && case "$out" in *'"status":"unavailable"'*) : ;; *) ok=1 ;; esac || ok=1
if [ "$ok" = 0 ]; then
    say "RUNTIME_RECOVERY_PROBE_PASS"
    exit 0
fi
say "RUNTIME_RECOVERY_PROBE_FAIL"
exit 1
