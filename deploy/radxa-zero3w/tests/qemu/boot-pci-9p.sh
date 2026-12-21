#!/usr/bin/env bash
# PCI virtio-blk + 9P smoke for the QEMU test kernel.
# Boots the actual image rootfs with init=/bin/sh, mounts a host 9P share,
# and reads a known file. Uses a qcow2 overlay; base raw is never written.
set -euo pipefail

HERE=$(cd -- "$(dirname -- "$0")" && pwd)
IMAGE=""
KERNEL=""
OUT=""
HOSTSHARE=""
TIMEOUT=90

while [ "$#" -gt 0 ]; do
  case "$1" in
    --image) IMAGE="$2"; shift 2 ;;
    --kernel) KERNEL="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --hostshare) HOSTSHARE="$2"; shift 2 ;;
    --timeout) TIMEOUT="$2"; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
[ -n "$IMAGE" ] && [ -n "$KERNEL" ] && [ -n "$OUT" ] || {
  echo "usage: $0 --image <raw> --kernel <Image> --out <dir> [--hostshare <dir>]" >&2
  exit 2
}
for f in "$IMAGE" "$KERNEL"; do
  [ -f "$f" ] || { echo "missing file: $f" >&2; exit 2; }
done
[ -n "$HOSTSHARE" ] || HOSTSHARE=$(cd -- "$(dirname -- "$KERNEL")" && pwd)
[ -d "$HOSTSHARE" ] || { echo "missing hostshare: $HOSTSHARE" >&2; exit 2; }
[ -f "$HOSTSHARE/kernel-identity.txt" ] || {
  echo "hostshare must contain kernel-identity.txt: $HOSTSHARE" >&2; exit 2;
}
for bin in qemu-system-aarch64 qemu-img timeout; do
  command -v "$bin" >/dev/null || { echo "missing command: $bin" >&2; exit 2; }
done
mkdir -p "$OUT"
OVERLAY="$OUT/pci-9p-overlay.qcow2"
LOG="$OUT/pci-9p.log"
rm -f "$OVERLAY" "$LOG"
qemu-img create -f qcow2 -b "$IMAGE" -F raw "$OVERLAY" >/dev/null

set +e
{
  sleep 12
  echo
  echo "mount -t proc proc /proc"
  echo "mount -t sysfs sys /sys"
  echo "mkdir -p /mnt/host9p"
  echo "mount -t 9p -o trans=virtio,version=9p2000.L host0 /mnt/host9p && echo QEMU_9P_MOUNT_PASS"
  echo "test -r /mnt/host9p/kernel-identity.txt && echo QEMU_9P_FILE_PASS"
  echo "cat /mnt/host9p/kernel-identity.txt"
  echo "echo QEMU_PCI_BLK_PASS"
  echo "poweroff -f"
  sleep 2
} | timeout "$TIMEOUT" qemu-system-aarch64   -machine virt,accel=tcg -cpu max -smp 4 -m 2048   -kernel "$KERNEL"   -append "console=ttyAMA0 earlycon=pl011,0x09000000 root=/dev/vda3 rw rootwait rootfstype=ext4 init=/bin/sh"   -drive "if=none,file=$OVERLAY,format=qcow2,id=hd0"   -device virtio-blk-pci,drive=hd0   -fsdev "local,id=fs9p,path=$HOSTSHARE,security_model=none"   -device "virtio-9p-pci,fsdev=fs9p,mount_tag=host0"   -display none -monitor none -serial stdio -no-reboot >"$LOG" 2>&1
RC=$?
set -e
rm -f "$OVERLAY"

PCI=0; MOUNT=0; FILE=0
grep -q "QEMU_PCI_BLK_PASS" "$LOG" && PCI=1
grep -q "QEMU_9P_MOUNT_PASS" "$LOG" && MOUNT=1
grep -q "QEMU_9P_FILE_PASS" "$LOG" && FILE=1
echo "QEMU_PCI_9P_RC=$RC"
echo "QEMU_PCI_BLK_PASS=$PCI"
echo "QEMU_9P_MOUNT_PASS=$MOUNT"
echo "QEMU_9P_FILE_PASS=$FILE"
if [ "$PCI" -eq 1 ] && [ "$MOUNT" -eq 1 ] && [ "$FILE" -eq 1 ]; then
  echo "QEMU_PCI_9P_PASS"
  exit 0
fi
echo "QEMU_PCI_9P_FAIL"
exit 1
