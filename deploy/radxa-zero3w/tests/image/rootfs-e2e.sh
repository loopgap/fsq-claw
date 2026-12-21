#!/usr/bin/env bash
# Run the provisioned image's own claw/claw-gateway binaries inside a chroot of
# the read-only image root, with writable tmpfs state/run dirs.  Never writes to
# the image.  Writes evidence to the path in OUT.
set -u
IMG=${IMAGE:-/home/radxa/radxa/work/fsq-camera-20261211-camera.img}
OUT=${OUT:-/tmp/image-chroot-e2e.log}
ROOT=$(mktemp -d /tmp/fsq-image-chroot.XXXXXX)
LOOP=""
CLAW_PID=""
GW_PID=""
cleanup() {
  [ -n "$GW_PID" ] && kill "$GW_PID" 2>/dev/null || true
  [ -n "$CLAW_PID" ] && kill "$CLAW_PID" 2>/dev/null || true
  wait 2>/dev/null || true
  for d in proc dev run var/lib/claw-agent tmp; do
    mountpoint -q "$ROOT/$d" && umount "$ROOT/$d" 2>/dev/null || true
  done
  mountpoint -q "$ROOT" && umount "$ROOT" 2>/dev/null || true
  [ -n "$LOOP" ] && losetup -d "$LOOP" 2>/dev/null || true
  rmdir "$ROOT" 2>/dev/null || true
}
trap cleanup EXIT
: > "$OUT"
LOOP=$(losetup -fP --show "$IMG") || { echo LOSETUP_FAILED >> "$OUT"; cat "$OUT"; exit 1; }
echo "LOOP=$LOOP" >> "$OUT"
for _ in $(seq 1 50); do [ -b "${LOOP}p3" ] && break; sleep 0.1; done
mount -o ro "${LOOP}p3" "$ROOT" || { echo MOUNT_FAILED >> "$OUT"; exit 1; }
echo MOUNT=ok >> "$OUT"
mount -t tmpfs -o mode=1777 tmpfs "$ROOT/tmp"
mount -t tmpfs -o mode=755 tmpfs "$ROOT/run"
mount -t tmpfs -o mode=700,uid=995,gid=995 tmpfs "$ROOT/var/lib/claw-agent"
mount --bind /dev "$ROOT/dev"
mount --bind /proc "$ROOT/proc"
install -d -m 0700 -o 995 -g 994 "$ROOT/var/lib/claw-agent/.config" "$ROOT/var/lib/claw-agent/.config/claw"
install -m 0600 -o 995 -g 994 "$ROOT/opt/fsq-claw/config/config.toml" "$ROOT/var/lib/claw-agent/.config/claw/config.toml"
mkdir -p "$ROOT/run/claw-agent"
chmod 700 "$ROOT/run/claw-agent"
TOKEN=$(awk -F= '$1=="FSQ_GATEWAY_TOKEN"{print $2}' "$ROOT/etc/fsq-claw/gateway.env")
[ -n "$TOKEN" ] || { echo TOKEN_MISSING >> "$OUT"; exit 1; }
chroot "$ROOT" /bin/bash -c 'cd /var/lib/claw-agent && HOME=/var/lib/claw-agent exec /opt/fsq-claw/bin/claw serve --socket /run/claw-agent/runtime.sock --principal operator' >> "$OUT" 2>&1 &
CLAW_PID=$!
for _ in $(seq 1 100); do [ -S "$ROOT/run/claw-agent/runtime.sock" ] && break; sleep 0.1; done
if [ ! -S "$ROOT/run/claw-agent/runtime.sock" ]; then echo CLAW_SOCKET_READY=0 >> "$OUT"; echo CLAW_SERVE_FAILED >> "$OUT"; cat "$OUT"; exit 1; fi
echo "CLAW_SOCKET_READY=1 CLAW_PID=$CLAW_PID" >> "$OUT"
chroot "$ROOT" env HOME=/var/lib/claw-agent FSQ_GATEWAY_TOKEN="$TOKEN" FSQ_GATEWAY_SOCKET=/run/claw-agent/runtime.sock FSQ_GATEWAY_PRINCIPAL=operator FSQ_GATEWAY_LISTEN=127.0.0.1:18084 FSQ_RESOURCE_PROFILE=diagnostic /opt/fsq-claw/bin/claw-gateway >> "$OUT" 2>&1 &
GW_PID=$!
for _ in $(seq 1 100); do (exec 3<>/dev/tcp/127.0.0.1/18084) 2>/dev/null && { exec 3>&-; break; }; sleep 0.1; done
if ! (exec 3<>/dev/tcp/127.0.0.1/18084) 2>/dev/null; then echo GATEWAY_READY=0 >> "$OUT"; exit 1; fi
echo "GATEWAY_READY=1 GATEWAY_PID=$GW_PID" >> "$OUT"
probe() {
  path="$1"; auth="$2"; label="$3"
  if [ "$auth" = yes ]; then
    code=$(curl -sS -o /tmp/probe-body.$$ -w '%{http_code}' -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:18084$path" 2>/dev/null || echo 000)
  else
    code=$(curl -sS -o /tmp/probe-body.$$ -w '%{http_code}' "http://127.0.0.1:18084$path" 2>/dev/null || echo 000)
  fi
  body=$(cat /tmp/probe-body.$$ 2>/dev/null || true); rm -f /tmp/probe-body.$$
  echo "GET $path auth=$auth code=$code probe=$label body=$body" >> "$OUT"
}
probe /v1/runtime no runtime-noauth
BAD=$(curl -sS -o /tmp/bad-body.$ -w '%{http_code}' -H "Authorization: Bearer wrong-token" "http://127.0.0.1:18084/v1/runtime" 2>/dev/null || echo 000)
echo "GET /v1/runtime auth=bad code=$BAD probe=runtime-badtoken" >> "$OUT"
rm -f /tmp/bad-body.$
probe /v1/runtime yes runtime-token
probe /healthz no healthz-noauth
probe /v1/health no v1health-noauth
probe /health no health-noauth
probe /healthz yes healthz-token
probe /v1/health yes v1health-token
probe /health yes health-token
if grep -q 'code=200 probe=runtime-token' "$OUT" && grep -q 'code=401 probe=runtime-badtoken' "$OUT" && grep -q 'code=401 probe=healthz-noauth' "$OUT"; then echo IMAGE_CHROOT_E2E_DONE >> "$OUT"; echo "E2E_PASS=1" >> "$OUT"; else echo IMAGE_CHROOT_E2E_FAILED >> "$OUT"; exit 1; fi
cat "$OUT"
