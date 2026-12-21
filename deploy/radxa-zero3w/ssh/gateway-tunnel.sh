#!/usr/bin/env bash
# Keep the workstation port stable even when the board selects a fallback port.
set -euo pipefail
host=${1:-radxa@fsq-test.local}
local_port=${LOCAL_PORT:-49271}
case $local_port in
  ''|*[!0-9]*) echo "invalid LOCAL_PORT" >&2; exit 2 ;;
esac
[ "$local_port" -gt 0 ] && [ "$local_port" -le 65535 ] || { echo "invalid LOCAL_PORT" >&2; exit 2; }
exec ssh -N -o ExitOnForwardFailure=yes \
  -L "$local_port:127.0.0.1:$local_port" "$host" \
  "sudo -n LOCAL_PORT=$local_port /usr/local/bin/fsq-gateway-tunnel"
