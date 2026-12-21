#!/usr/bin/env bash
# QEMU full-system guest simulation: test-only kernel + real image rootfs,
# init=/bin/sh, guest suite from a 9P host share.  qcow2 overlay only; the base
# raw image is never written.  This is host-only and does not replace HIL.
set -euo pipefail

HERE=$(cd -- "$(dirname -- "$0")" && pwd)
IMAGE=""
KERNEL=""
OUT=""
TIMEOUT=180

while [ "$#" -gt 0 ]; do
  case "$1" in
    --image) IMAGE="$2"; shift 2 ;;
    --kernel) KERNEL="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --timeout) TIMEOUT="$2"; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
[ -n "$IMAGE" ] && [ -n "$KERNEL" ] && [ -n "$OUT" ] || {
  echo "usage: $0 --image <raw> --kernel <Image> --out <dir> [--timeout 180]" >&2
  exit 2
}
for f in "$IMAGE" "$KERNEL" "$HERE/guest-suite.sh"; do
  [ -f "$f" ] || { echo "missing file: $f" >&2; exit 2; }
done
for bin in qemu-system-aarch64 qemu-img timeout; do
  command -v "$bin" >/dev/null || { echo "missing command: $bin" >&2; exit 2; }
done

mkdir -p "$OUT"
SHARE="$OUT/guest-share"
GUESTOUT="$SHARE/guest-output"
rm -rf "$SHARE"
mkdir -p "$GUESTOUT"
chmod 777 "$GUESTOUT"
cp "$HERE/guest-suite.sh" "$SHARE/guest-suite.sh"
chmod 755 "$SHARE/guest-suite.sh" 2>/dev/null || true
OVERLAY="$OUT/guest-overlay.qcow2"
LOG="$OUT/guest-suite-console.log"
HOSTCHECK="$OUT/guest-suite-check.log"
rm -f "$OVERLAY" "$LOG" "$HOSTCHECK" "$GUESTOUT/guest-suite.log"
qemu-img create -f qcow2 -b "$IMAGE" -F raw "$OVERLAY" >/dev/null

set +e
{
  sleep 12
  echo
  echo "until [ -r /proc/cmdline ]; do mount -t proc proc /proc 2>/dev/null || sleep 0.1; done"
  echo "mount -t sysfs sys /sys"
  echo "mount -t devtmpfs devtmpfs /dev"
  echo "mkdir -p /mnt/host9p /run/claw-agent"
  echo "until mountpoint -q /mnt/host9p 2>/dev/null; do mount -t 9p -o trans=virtio,version=9p2000.L host0 /mnt/host9p 2>/dev/null || sleep 0.1; done && echo GUEST_9P_MOUNT_PASS"
  echo "mkdir -p /mnt/host9p/guest-output"
  echo "/bin/bash /mnt/host9p/guest-suite.sh"
  echo "echo GUEST_HOST_SUITE_RC=\$?"
  echo "poweroff -f"
  sleep 2
} | timeout "$TIMEOUT" qemu-system-aarch64   -machine virt,accel=tcg -cpu max -smp 4 -m 2048   -kernel "$KERNEL"   -append "console=ttyAMA0 earlycon=pl011,0x09000000 root=/dev/vda3 rw rootwait rootfstype=ext4 init=/bin/sh"   -drive "if=none,file=$OVERLAY,format=qcow2,id=hd0"   -device virtio-blk-pci,drive=hd0   -fsdev "local,id=fs9p,path=$SHARE,security_model=none"   -device "virtio-9p-pci,fsdev=fs9p,mount_tag=host0"   -display none -monitor none -serial stdio -no-reboot >"$LOG" 2>&1
RC=$?
set -e
rm -f "$OVERLAY"

SUITE_LOG="$GUESTOUT/guest-suite.log"
check=0
say(){ echo "$*" | tee -a "$HOSTCHECK"; }
say "GUEST_HARNESS_RC=$RC"
if grep -q "Kernel panic" "$LOG"; then say "PANIC_MARKER=1"; check=1; else say "PANIC_MARKER=0"; fi
if [ -f "$SUITE_LOG" ]; then
  say "SUITE_LOG_PRESENT=1"
  grep -q "GUEST_SUITE_RC=0" "$SUITE_LOG" && say "GUEST_SUITE_RC_0=1" || { say "GUEST_SUITE_RC_0=0"; check=1; }
  grep -q "GUEST_SUITE_DONE" "$SUITE_LOG" && say "GUEST_SUITE_DONE=1" || { say "GUEST_SUITE_DONE=0"; check=1; }
else
  say "SUITE_LOG_PRESENT=0"; check=1
fi
for marker in "KERNEL=6.1.84" "PASS test kernel 6.1.84" "BOOT_STATIC_RC=0" "MANIFEST_RC=0" "DEPLOY_VERIFY_RC=0" "CLI_HELP_RC=0" "CAMERA_FIXED_RC=2" "HTTP_AUTH=200" "HTTP_NOAUTH=401" "HEALTH_MIN_PASS=1"; do
  if grep -Fq "$marker" "$SUITE_LOG" 2>/dev/null || grep -Fq "$marker" "$LOG" 2>/dev/null; then
    say "MARKER_OK=$marker"
  else
    say "MARKER_MISSING=$marker"; check=1
  fi
done
grep -q "GUEST_9P_MOUNT_PASS" "$LOG" && say "GUEST_9P_MOUNT_PASS=1" || { say "GUEST_9P_MOUNT_PASS=0"; check=1; }

if [ "$check" -eq 0 ]; then
  say "QEMU_GUEST_SUITE_PASS"
  exit 0
fi
say "QEMU_GUEST_SUITE_FAIL"
exit 1
