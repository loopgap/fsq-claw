#!/usr/bin/env bash
# Boot the actual image rootfs in QEMU virt via a test-only mainline kernel.
# The raw image is used as a qcow2 backing file and is never written.
set -euo pipefail

HERE=$(cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(cd -- "$HERE/../../../.." && pwd)
IMAGE=""
KERNEL=""
OUT=""
TIMEOUT=240
HOSTSHARE=""
KEEP_OVERLAY=0
NETWORK=0

while [ "$#" -gt 0 ]; do
  case "$1" in
    --image) IMAGE="$2"; shift 2 ;;
    --kernel) KERNEL="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --hostshare) HOSTSHARE="$2"; shift 2 ;;
    --keep-overlay) KEEP_OVERLAY=1; shift ;;
    --network) NETWORK=1; shift ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
[ -n "$IMAGE" ] && [ -n "$KERNEL" ] && [ -n "$OUT" ] || {
  echo "usage: $0 --image <raw> --kernel <Image> --out <dir> [--timeout N] [--hostshare <dir>] [--network] [--keep-overlay]" >&2
  exit 2
}
for f in "$IMAGE" "$KERNEL"; do
  [ -f "$f" ] || { echo "missing file: $f" >&2; exit 2; }
done
for bin in qemu-system-aarch64 qemu-img timeout; do
  command -v "$bin" >/dev/null || { echo "missing command: $bin" >&2; exit 2; }
done
mkdir -p "$OUT"
SERIAL="$OUT/serial.log"
STDOUT="$OUT/qemu-stdout.log"
CHECK="$OUT/boot-check.log"
OVERLAY="$OUT/image-overlay.qcow2"
rm -f "$SERIAL" "$STDOUT" "$CHECK" "$OVERLAY"
qemu-img create -f qcow2 -b "$IMAGE" -F raw "$OVERLAY" >/dev/null

APPEND="console=ttyAMA0 earlycon=pl011,0x09000000 root=/dev/vda3 rw rootwait rootfstype=ext4 loglevel=7 systemd.unit=multi-user.target systemd.show_status=1 systemd.log_target=console"
if [ "$NETWORK" -eq 1 ]; then
  APPEND="$APPEND ip=dhcp"
fi
QEMU_ARGS=(
  -machine virt,accel=tcg
  -cpu max
  -smp 4
  -m 2048
  -kernel "$KERNEL"
  -append "$APPEND"
  -drive "if=none,file=$OVERLAY,format=qcow2,id=hd0"
  -device virtio-blk-device,drive=hd0
  -display none
  -monitor none
  -serial "file:$SERIAL"
  -no-reboot
)
if [ "$NETWORK" -eq 1 ]; then
  QEMU_ARGS+=(
    -netdev "user,id=net0"
    -device "virtio-net-device,netdev=net0"
  )
fi
if [ -n "$HOSTSHARE" ] && [ -d "$HOSTSHARE" ]; then
  QEMU_ARGS+=(
    -fsdev "local,id=fs9p,path=$HOSTSHARE,security_model=none"
    -device "virtio-9p-device,fsdev=fs9p,mount_tag=host0"
  )
fi

set +e
timeout --foreground "$TIMEOUT" qemu-system-aarch64 "${QEMU_ARGS[@]}" >"$STDOUT" 2>&1
QEMU_RC=$?
set -e

BOOT=0
if grep -Eq "Reached target .*Multi-User System|Reached target multi-user.target|Welcome to Debian|login:" "$SERIAL" 2>/dev/null; then
  BOOT=1
fi
PANIC=0
if grep -Eq "Kernel panic|VFS: Unable to mount root|No working init found|Unable to mount root fs" "$SERIAL" 2>/dev/null; then
  PANIC=1
fi
{
  echo "QEMU_RC=$QEMU_RC"
  echo "BOOT_MARKER=$BOOT"
  echo "PANIC_MARKER=$PANIC"
  echo "SERIAL_BYTES=$(wc -c < "$SERIAL" 2>/dev/null || echo 0)"
  echo "SERIAL_LAST_LINES:"
  tail -40 "$SERIAL" 2>/dev/null || true
  echo "---"
  tail -20 "$STDOUT" 2>/dev/null || true
} > "$CHECK"

if [ "$BOOT" -eq 1 ] && [ "$PANIC" -eq 0 ]; then
  echo "QEMU_BOOT_PASS"
  echo "serial: $SERIAL"
  echo "check: $CHECK"
  RC=0
else
  echo "QEMU_BOOT_FAIL"
  echo "serial: $SERIAL"
  echo "check: $CHECK"
  RC=1
fi

if [ "$KEEP_OVERLAY" -eq 0 ]; then
  rm -f "$OVERLAY"
fi
exit "$RC"
