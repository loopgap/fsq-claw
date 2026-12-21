#!/usr/bin/env bash
set -u
IMG=${IMAGE:-/home/radxa/radxa/work/fsq-camera-20261211-camera.img}
OUT=${OUT:-/tmp/image-chroot-config.log}
ROOT=$(mktemp -d /tmp/fsq-image-config.XXXXXX); LOOP=""
cleanup(){ for d in proc dev run var/lib/claw-agent tmp; do mountpoint -q "$ROOT/$d" && umount "$ROOT/$d" 2>/dev/null || true; done; mountpoint -q "$ROOT" && umount "$ROOT" 2>/dev/null || true; [ -n "$LOOP" ] && losetup -d "$LOOP" 2>/dev/null || true; rmdir "$ROOT" 2>/dev/null || true; }
trap cleanup EXIT
: > "$OUT"
LOOP=$(losetup -fP --show "$IMG") || { echo LOSETUP_FAILED >> "$OUT"; exit 1; }
for _ in $(seq 1 50); do [ -b "${LOOP}p3" ] && break; sleep 0.1; done
mount -o ro "${LOOP}p3" "$ROOT" || { echo MOUNT_FAILED >> "$OUT"; exit 1; }
CLAW_UID=$(awk -F: '$1 == "claw" { print $3; exit }' "$ROOT/etc/passwd")
CLAW_GID=$(awk -F: '$1 == "claw" { print $3; exit }' "$ROOT/etc/group")
: "${CLAW_UID:=995}" "${CLAW_GID:=995}"
mount -t tmpfs -o mode=1777 tmpfs "$ROOT/tmp"
mount -t tmpfs -o mode=755 tmpfs "$ROOT/run"
mount -t tmpfs -o "mode=700,uid=$CLAW_UID,gid=$CLAW_GID" tmpfs "$ROOT/var/lib/claw-agent"
mkdir -p "$ROOT/var/lib/claw-agent"/{memory,logs,tmp}; chown -R "$CLAW_UID:$CLAW_GID" "$ROOT/var/lib/claw-agent"; chmod 700 "$ROOT/var/lib/claw-agent"/{memory,logs,tmp}
mount --bind /dev "$ROOT/dev"; mount --bind /proc "$ROOT/proc"
install -d -m 0700 -o "$CLAW_UID" -g "$CLAW_GID" "$ROOT/var/lib/claw-agent/.config" "$ROOT/var/lib/claw-agent/.config/claw"
install -m 0600 -o "$CLAW_UID" -g "$CLAW_GID" "$ROOT/opt/fsq-claw/config/config.toml" "$ROOT/var/lib/claw-agent/.config/claw/config.toml"
for cmd in "status" "config show"; do echo "=== $cmd" >> "$OUT"; chroot "$ROOT" /bin/bash -c 'cd /var/lib/claw-agent && HOME=/var/lib/claw-agent exec /opt/fsq-claw/bin/claw '"$cmd" >> "$OUT" 2>&1; echo "RC=$?" >> "$OUT"; done
echo "=== config file mode" >> "$OUT"; echo "CONFIG_STAT=$(stat -c '%u:%g %a' "$ROOT/var/lib/claw-agent/.config/claw/config.toml")" >> "$OUT"; stat -c '%U:%G %a %n' "$ROOT/var/lib/claw-agent/.config/claw/config.toml" >> "$OUT"
if grep -q "^Model: deepseek-chat" "$OUT" && grep -q "Memory: sqlite (/var/lib/claw-agent/memory.db)" "$OUT"; then echo "CONFIG_LOADED=yes" >> "$OUT"; else echo "CONFIG_LOADED=no" >> "$OUT"; echo "IMAGE_CHROOT_CONFIG_FAIL" >> "$OUT"; cat "$OUT"; exit 1; fi
echo IMAGE_CHROOT_CONFIG_DONE >> "$OUT"
cat "$OUT"
