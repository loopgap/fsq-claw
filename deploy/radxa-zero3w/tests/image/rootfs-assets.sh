#!/usr/bin/env bash
# Read-only chroot checks of the provisioned image's own assets.
set -u
REPO_ROOT=${REPO_ROOT:-$(cd "$(dirname "$0")/../../../.." && pwd)}
IMG=${IMAGE:-/home/radxa/radxa/work/fsq-camera-20261211-camera.img}
CAMERA_FIXED=${CAMERA_FIXED:-$REPO_ROOT/deploy/radxa-zero3w/tests/camera-preflight.sh}
OUT=${OUT:-/tmp/image-chroot-assets.log}
ROOT=$(mktemp -d /tmp/fsq-image-assets.XXXXXX); LOOP=""
cleanup(){ for d in proc dev run var/lib/claw-agent tmp; do mountpoint -q "$ROOT/$d" && umount "$ROOT/$d" 2>/dev/null || true; done; mountpoint -q "$ROOT" && umount "$ROOT" 2>/dev/null || true; [ -n "$LOOP" ] && losetup -d "$LOOP" 2>/dev/null || true; rmdir "$ROOT" 2>/dev/null || true; }
trap cleanup EXIT
: > "$OUT"
say(){ echo "$*" >> "$OUT"; }
LOOP=$(losetup -fP --show "$IMG") || { say LOSETUP_FAILED; exit 1; }
for _ in $(seq 1 50); do [ -b "${LOOP}p3" ] && break; sleep 0.1; done
mount -o ro "${LOOP}p3" "$ROOT" || { say MOUNT_FAILED; exit 1; }
CLAW_UID=$(awk -F: '$1 == "claw" { print $3; exit }' "$ROOT/etc/passwd")
CLAW_GID=$(awk -F: '$1 == "claw" { print $3; exit }' "$ROOT/etc/group")
: "${CLAW_UID:=995}" "${CLAW_GID:=995}"
XDG="$ROOT/var/lib/claw-agent/.config/claw/config.toml"
if [ -f "$XDG" ] && [ "$(stat -c "%u:%g %a" "$XDG")" = "$CLAW_UID:$CLAW_GID 600" ]; then say "CONFIG_BAKED=yes"; else say "CONFIG_BAKED=no"; fi
mount -t tmpfs -o mode=1777 tmpfs "$ROOT/tmp"
mount -t tmpfs -o mode=755 tmpfs "$ROOT/run"
mount -t tmpfs -o "mode=700,uid=$CLAW_UID,gid=$CLAW_GID" tmpfs "$ROOT/var/lib/claw-agent"
mkdir -p "$ROOT/var/lib/claw-agent"/{memory,logs,tmp}; chown -R "$CLAW_UID:$CLAW_GID" "$ROOT/var/lib/claw-agent"; chmod 700 "$ROOT/var/lib/claw-agent"/{memory,logs,tmp}
mount --bind /dev "$ROOT/dev"; mount --bind /proc "$ROOT/proc"
# Static boot chain facts (not a boot test).
BOOT_RC=0
[ -f "$ROOT/boot/extlinux/extlinux.conf" ] || BOOT_RC=1
grep -q 'fdtoverlays' "$ROOT/boot/extlinux/extlinux.conf" 2>/dev/null || BOOT_RC=1
grep -q 'root=UUID=' "$ROOT/boot/extlinux/extlinux.conf" 2>/dev/null || BOOT_RC=1
grep -q 'radxa-camera-8m' "$ROOT/boot/extlinux/extlinux.conf" 2>/dev/null || BOOT_RC=1
[ -f "$ROOT/etc/fstab" ] || BOOT_RC=1
grep -q ' / ' "$ROOT/etc/fstab" 2>/dev/null || BOOT_RC=1
KERNEL=$(find "$ROOT/boot" -maxdepth 1 -name 'vmlinuz-*' -type f | head -1)
INITRD=$(find "$ROOT/boot" -maxdepth 1 -name 'initrd.img-*' -type f | head -1)
[ -n "$KERNEL" ] || BOOT_RC=1
[ -n "$INITRD" ] || BOOT_RC=1
DTBO="$ROOT/boot/dtbo/radxa-zero3-radxa-camera-8m.dtbo"
[ -f "$DTBO" ] || BOOT_RC=1
say "BOOT_LABELS=$(grep -c '^label ' "$ROOT/boot/extlinux/extlinux.conf" 2>/dev/null || echo 0)"
say "BOOT_KERNEL=$(basename "$KERNEL" 2>/dev/null || echo missing)"
say "BOOT_INITRD=$(basename "$INITRD" 2>/dev/null || echo missing)"
say "BOOT_CAMERA_DTBO=$(basename "$DTBO" 2>/dev/null || echo missing)"
say "BOOT_STATIC_RC=$BOOT_RC"
e2fsck -fn "${LOOP}p3" > "/tmp/image-rootfs-fsck.$" 2>&1; say "FSCK_RC=$?"; rm -f "/tmp/image-rootfs-fsck.$"
CLAW=/opt/fsq-claw/bin/claw
run(){ echo "=== $*" >> "$OUT"; "$@" >> "$OUT" 2>&1; echo "RC=$?" >> "$OUT"; }
say "=== manifest"
(cd "$ROOT/opt/fsq-claw" && sha256sum -c MANIFEST-sha256.txt) >> "$OUT" 2>&1; say "MANIFEST_RC=$?"
say "=== deploy verify pass"
chroot "$ROOT" "$CLAW" deploy verify --bundle-dir /opt/fsq-claw >> "$OUT" 2>&1; say "DEPLOY_VERIFY_RC=$?"
say "=== deploy verify negative"
chroot "$ROOT" "$CLAW" deploy verify --bundle-dir /opt/fsq-claw/tests >> "$OUT" 2>&1; say "DEPLOY_VERIFY_NEG_RC=$?"
say "=== cli help matrix"
cli_rc=0
for c in serve status storage-migrate debug restart-state restart-permit config tool skill memory deploy probe; do
  chroot "$ROOT" "$CLAW" "$c" --help >/dev/null 2>&1 || cli_rc=1
  say "claw $c --help RC=$?"
done
say "CLI_HELP_RC=$cli_rc"
say "=== python tests"
chroot "$ROOT" env PYTHONDONTWRITEBYTECODE=1 python3 -B /opt/fsq-claw/tests/test_onnx_models.py >> "$OUT" 2>&1; say "ONNX_RC=$?"
chroot "$ROOT" env PYTHONDONTWRITEBYTECODE=1 python3 -B /opt/fsq-claw/tests/test_fake_socket.py /opt/fsq-claw/bin/robotd >> "$OUT" 2>&1; say "FAKE_SOCKET_RC=$?"
chroot "$ROOT" env PYTHONDONTWRITEBYTECODE=1 python3 -B /opt/fsq-claw/tests/test_api47_seeded.py /opt/fsq-claw/bin/robotd >> "$OUT" 2>&1; say "API47_RC=$?"
say "=== dependency preflight"
chroot "$ROOT" env PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin /opt/fsq-claw/tests/preflight-dependencies.sh >> "$OUT" 2>&1; say "DEP_PREFLIGHT_RC=$?"
say "=== camera raw image script"
chroot "$ROOT" env PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin /opt/fsq-claw/tests/camera-preflight.sh >> "$OUT" 2>&1; say "CAMERA_IMAGE_RC=$?"
say "=== camera patched source"
cp "$CAMERA_FIXED" "$ROOT/tmp/camera-preflight.sh"
chroot "$ROOT" /bin/sh /tmp/camera-preflight.sh >> "$OUT" 2>&1; say "CAMERA_FIXED_RC=$?"
say "=== network collector"
chroot "$ROOT" env PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin timeout 20 /opt/fsq-claw/tests/real-board-network.sh >> "$OUT" 2>&1; say "NETWORK_RC=$?"
say "=== config default"
chroot "$ROOT" /bin/bash -c 'cd /var/lib/claw-agent && HOME=/var/lib/claw-agent /opt/fsq-claw/bin/claw config show' >> "$OUT" 2>&1; say "CONFIG_DEFAULT_RC=$?"
say "=== config with image copy"
install -d -m 0700 -o "$CLAW_UID" -g "$CLAW_GID" "$ROOT/var/lib/claw-agent/.config" "$ROOT/var/lib/claw-agent/.config/claw"
install -m 0600 -o "$CLAW_UID" -g "$CLAW_GID" "$ROOT/opt/fsq-claw/config/config.toml" "$ROOT/var/lib/claw-agent/.config/claw/config.toml"
chroot "$ROOT" /bin/bash -c 'cd /var/lib/claw-agent && HOME=/var/lib/claw-agent /opt/fsq-claw/bin/claw status' >> "$OUT" 2>&1; say "CONFIG_IMAGE_STATUS_RC=$?"
chroot "$ROOT" /bin/bash -c 'cd /var/lib/claw-agent && HOME=/var/lib/claw-agent /opt/fsq-claw/bin/claw config show' >> "$OUT" 2>&1; say "CONFIG_IMAGE_RC=$?"
grep -q "^Model: deepseek-chat" "$OUT" && grep -q "Memory: sqlite (/var/lib/claw-agent/memory.db)" "$OUT" && say "CONFIG_IMAGE_LOADED=yes" || say "CONFIG_IMAGE_LOADED=no"
grep -q '^model = "deepseek-chat"' "$OUT" && say "CONFIG_IMAGE_DEEPSEEK=yes" || say "CONFIG_IMAGE_DEEPSEEK=no"
rm -rf "$ROOT/var/lib/claw-agent/.config"
say "=== restart state fresh"
chroot "$ROOT" /bin/bash -c 'cd /var/lib/claw-agent && HOME=/var/lib/claw-agent /opt/fsq-claw/bin/claw restart-state --data-dir /var/lib/claw-agent/memory' >> "$OUT" 2>&1; say "RESTART_STATE_RC=$?"
say "=== restart permit before registration"
chroot "$ROOT" /bin/bash -c 'cd /var/lib/claw-agent && HOME=/var/lib/claw-agent /opt/fsq-claw/bin/claw restart-permit --data-dir /var/lib/claw-agent/memory' >> "$OUT" 2>&1; say "RESTART_PERMIT_RC=$?"
say "IMAGE_CHROOT_ASSETS_DONE"
cat "$OUT"
