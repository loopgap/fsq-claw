#!/usr/bin/env bash
set -u
IMG=${IMAGE:-/home/radxa/radxa/work/fsq-camera-20261211-camera.img}
OUT=${OUT:-/tmp/image-chroot-cli.log}
ROOT=$(mktemp -d /tmp/fsq-image-cli.XXXXXX); LOOP=""
cleanup(){ for d in proc dev run var/lib/claw-agent tmp; do mountpoint -q "$ROOT/$d" && umount "$ROOT/$d" 2>/dev/null || true; done; mountpoint -q "$ROOT" && umount "$ROOT" 2>/dev/null || true; [ -n "$LOOP" ] && losetup -d "$LOOP" 2>/dev/null || true; rmdir "$ROOT" 2>/dev/null || true; }
trap cleanup EXIT
: > "$OUT"
LOOP=$(losetup -fP --show "$IMG") || { echo LOSETUP_FAILED >> "$OUT"; exit 1; }
for _ in $(seq 1 50); do [ -b "${LOOP}p3" ] && break; sleep 0.1; done
mount -o ro "${LOOP}p3" "$ROOT" || { echo MOUNT_FAILED >> "$OUT"; exit 1; }
mount -t tmpfs -o mode=1777 tmpfs "$ROOT/tmp"
mount -t tmpfs -o mode=755 tmpfs "$ROOT/run"
mount -t tmpfs -o mode=700,uid=995,gid=994 tmpfs "$ROOT/var/lib/claw-agent"
mkdir -p "$ROOT/var/lib/claw-agent"/{memory,logs,tmp}; chown -R 995:994 "$ROOT/var/lib/claw-agent"; chmod 700 "$ROOT/var/lib/claw-agent"/{memory,logs,tmp}
mount --bind /dev "$ROOT/dev"; mount --bind /proc "$ROOT/proc"
run(){ echo "=== CLI $*" >> "$OUT"; chroot "$ROOT" /bin/bash -c 'cd /var/lib/claw-agent && HOME=/var/lib/claw-agent exec /opt/fsq-claw/bin/claw "$@"' -- "$@" >> "$OUT" 2>&1; echo "RC=$?" >> "$OUT"; }
run status
run config show
run tool list
run memory list
run restart-state --data-dir /var/lib/claw-agent/memory
run restart-permit --data-dir /var/lib/claw-agent/memory
run probe --json --data-root /var/lib/claw-agent
echo IMAGE_CHROOT_CLI_DONE >> "$OUT"
cat "$OUT"
