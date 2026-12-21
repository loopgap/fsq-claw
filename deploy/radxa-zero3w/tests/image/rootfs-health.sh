#!/usr/bin/env bash
# Probe the provisioned image's own runtime with its own health-probe.sh.
set -u
IMG=${IMAGE:-/home/radxa/radxa/work/fsq-camera-20261211-camera.img}
OUT=${OUT:-/tmp/image-chroot-health.log}
ROOT=$(mktemp -d /tmp/fsq-image-health.XXXXXX)
LOOP=""; CLAW_PID=""; GW_PID=""; ROBOT_PID=""
cleanup() {
  [ -n "$ROBOT_PID" ] && kill "$ROBOT_PID" 2>/dev/null || true
  [ -n "$GW_PID" ] && kill "$GW_PID" 2>/dev/null || true
  [ -n "$CLAW_PID" ] && kill "$CLAW_PID" 2>/dev/null || true
  wait 2>/dev/null || true
  for d in proc dev run var/lib/claw-agent tmp; do mountpoint -q "$ROOT/$d" && umount "$ROOT/$d" 2>/dev/null || true; done
  mountpoint -q "$ROOT" && umount "$ROOT" 2>/dev/null || true
  [ -n "$LOOP" ] && losetup -d "$LOOP" 2>/dev/null || true
  rmdir "$ROOT" 2>/dev/null || true
}
trap cleanup EXIT
: > "$OUT"
LOOP=$(losetup -fP --show "$IMG") || { echo LOSETUP_FAILED >> "$OUT"; exit 1; }
for _ in $(seq 1 50); do [ -b "${LOOP}p3" ] && break; sleep 0.1; done
mount -o ro "${LOOP}p3" "$ROOT" || { echo MOUNT_FAILED >> "$OUT"; exit 1; }
mount -t tmpfs -o mode=1777 tmpfs "$ROOT/tmp"
mount -t tmpfs -o mode=755 tmpfs "$ROOT/run"
mount -t tmpfs -o mode=700,uid=995,gid=994 tmpfs "$ROOT/var/lib/claw-agent"
mkdir -p "$ROOT/var/lib/claw-agent"/{memory,logs,tmp}
chown -R 995:994 "$ROOT/var/lib/claw-agent"
chmod 700 "$ROOT/var/lib/claw-agent"/{memory,logs,tmp}
mount --bind /dev "$ROOT/dev"
mount --bind /proc "$ROOT/proc"
install -d -m 0700 -o 995 -g 994 "$ROOT/var/lib/claw-agent/.config" "$ROOT/var/lib/claw-agent/.config/claw"
install -m 0600 -o 995 -g 994 "$ROOT/opt/fsq-claw/config/config.toml" "$ROOT/var/lib/claw-agent/.config/claw/config.toml"
mkdir -p "$ROOT/run/claw-agent"
chmod 700 "$ROOT/run/claw-agent"
TOKEN=$(awk -F= '$1=="FSQ_GATEWAY_TOKEN"{print $2}' "$ROOT/etc/fsq-claw/gateway.env")
chroot "$ROOT" /bin/bash -c 'exec /opt/fsq-claw/bin/robotd --fake --no-policy --socket /run/robotd.sock --agent-socket /run/robotd-agent.sock' >> "$OUT" 2>&1 &
ROBOT_PID=$!
for _ in $(seq 1 100); do [ -S "$ROOT/run/robotd-agent.sock" ] && break; sleep 0.1; done
chroot "$ROOT" /bin/bash -c 'cd /var/lib/claw-agent && HOME=/var/lib/claw-agent exec /opt/fsq-claw/bin/claw serve --socket /run/claw-agent/runtime.sock --principal operator' >> "$OUT" 2>&1 &
CLAW_PID=$!
for _ in $(seq 1 100); do [ -S "$ROOT/run/claw-agent/runtime.sock" ] && break; sleep 0.1; done
[ -S "$ROOT/run/claw-agent/runtime.sock" ] || { echo CLAW_SERVE_FAILED >> "$OUT"; exit 1; }
chroot "$ROOT" env HOME=/var/lib/claw-agent FSQ_GATEWAY_TOKEN="$TOKEN" FSQ_GATEWAY_SOCKET=/run/claw-agent/runtime.sock FSQ_GATEWAY_PRINCIPAL=operator FSQ_GATEWAY_LISTEN=127.0.0.1:18085 FSQ_RESOURCE_PROFILE=diagnostic /opt/fsq-claw/bin/claw-gateway >> "$OUT" 2>&1 &
GW_PID=$!
for _ in $(seq 1 100); do (exec 3<>/dev/tcp/127.0.0.1/18085) 2>/dev/null && { exec 3>&-; break; }; sleep 0.1; done
chroot "$ROOT" env PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin HOME=/var/lib/claw-agent CLAW_PROBE_BIN=/opt/fsq-claw/bin/claw /opt/fsq-claw/board/health-probe.sh --json --claw /opt/fsq-claw/bin/claw --gateway-addr 127.0.0.1:18085 --agent-socket /run/robotd-agent.sock --data-root /var/lib/claw-agent > "$OUT.health" 2>&1
RC=$?
echo "HEALTH_RC=$RC" >> "$OUT"
cat "$OUT.health" >> "$OUT"
if [ "$RC" -eq 0 ]; then echo IMAGE_CHROOT_HEALTH_DONE >> "$OUT"; else echo IMAGE_CHROOT_HEALTH_NOT_PASS >> "$OUT"; fi
cat "$OUT"
exit "$RC"
