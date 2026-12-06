#!/usr/bin/env bash
set -euo pipefail

WORKDIR="${1:-$HOME/radxa}"
fail() { printf 'check-host.sh: FAIL: %s\n' "$*" >&2; exit 1; }
warn() { printf 'check-host.sh: WARN: %s\n' "$*" >&2; }
ok() { printf 'check-host.sh: OK: %s\n' "$*"; }

[ -d "$WORKDIR" ] || fail "workdir does not exist: $WORKDIR"
[[ "$WORKDIR" = /* ]] || fail "workdir must be absolute: $WORKDIR"
case "$WORKDIR" in
    /mnt/*|/media/*|/run/media/*) fail "workdir must be WSL ext4, not $WORKDIR" ;;
esac

[ ! -f /.dockerenv ] || fail "running inside Docker; RSDK requires native WSL"
grep -qi microsoft /proc/version || warn "this does not look like WSL"

FSTYPE=$(findmnt -n -o FSTYPE --target "$WORKDIR" 2>/dev/null || true)
[ -n "$FSTYPE" ] || fail "cannot determine filesystem for $WORKDIR"
case "$FSTYPE" in
    ext4|btrfs|xfs) ok "workdir filesystem: $FSTYPE" ;;
    *) fail "workdir filesystem is $FSTYPE; use ext4/btrfs/xfs, not DrvFs/9p" ;;
esac

for cmd in rsdk kpartx dmsetup systemd-nspawn dpkg-deb envsubst xz sha256sum shellcheck jq; do
    command -v "$cmd" >/dev/null || fail "missing command: $cmd"
    ok "command: $cmd"
done

QEMU=""
if command -v qemu-aarch64-static >/dev/null; then
    QEMU=qemu-aarch64-static
elif command -v qemu-aarch64 >/dev/null; then
    QEMU=qemu-aarch64
else
    fail "missing qemu-aarch64-static/qemu-aarch64"
fi
ok "aarch64 qemu: $QEMU"

if [ -e /proc/sys/fs/binfmt_misc/qemu-aarch64 ]; then
    ok "binfmt qemu-aarch64 registered"
else
    fail "binfmt qemu-aarch64 is not registered; install qemu-user-static and restart systemd-binfmt"
fi

if [ -d /run/systemd/system ]; then
    ok "systemd is available"
else
    warn "systemd is not PID 1; rsdk chroot/systemd-nspawn may not work"
fi

if sudo -n true 2>/dev/null; then
    ok "passwordless sudo available"
else
    warn "passwordless sudo is not available; rsdk may hang on a password prompt"
fi

if systemctl is-system-running >/dev/null 2>&1; then
    ok "systemctl is-system-running: $(systemctl is-system-running 2>/dev/null || true)"
else
    warn "systemctl is-system-running is not healthy; inspect before building"
fi

ok "host check completed"
