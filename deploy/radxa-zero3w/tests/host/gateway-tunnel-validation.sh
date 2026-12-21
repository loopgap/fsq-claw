#!/bin/sh
set -eu
script=${1:?board tunnel helper required}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/run"
cp "$script" "$work/helper"
for port in 0 not-a-port 65536; do
  if LOCAL_PORT="$port" sh "$work/helper" >/dev/null 2>&1; then
    echo "accepted invalid LOCAL_PORT=$port" >&2
    exit 1
  fi
done
echo GATEWAY_TUNNEL_VALIDATION_PASS
