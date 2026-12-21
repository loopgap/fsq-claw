#!/usr/bin/env bash
# Remove the explicitly audited desktop/browser set and non-Chinese/English
# locale catalogs from a copied test image. Never run apt autoremove.
set -euo pipefail
SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
IMAGE=""
MNT=$(mktemp -d /mnt/fsq-headless-slim.XXXXXX)
LOOP=""
POLICY=0
cleanup() {
  rc=$?
  trap - EXIT
  set +e
  if [[ "$POLICY" -eq 1 && -n "$LOOP" ]]; then rm -f "$MNT/usr/sbin/policy-rc.d"; fi
  for path in "$MNT/proc" "$MNT/sys" "$MNT/dev/pts" "$MNT/dev" "$MNT"; do
    if mountpoint -q "$path"; then umount "$path" || { echo "CLEANUP_UNMOUNT_FAILED $path" >&2; rc=1; }; fi
  done
  if [[ -n "$LOOP" ]]; then losetup -d "$LOOP" || { echo "CLEANUP_LOOP_FAILED $LOOP" >&2; rc=1; }; fi
  rmdir "$MNT" 2>/dev/null || true
  exit "$rc"
}
trap cleanup EXIT
while [ "$#" -gt 0 ]; do
  case "$1" in
    --image) [[ "$#" -ge 2 ]] || { echo "missing --image value" >&2; exit 2; }; IMAGE=$2; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
[[ -n "$IMAGE" && -f "$IMAGE" ]] || { echo "raw image required" >&2; exit 2; }
[[ "$(id -u)" -eq 0 ]] || { echo "must run as root" >&2; exit 2; }
command -v qemu-aarch64-static >/dev/null || { echo "aarch64 emulator required" >&2; exit 2; }
[[ -r /proc/sys/fs/binfmt_misc/qemu-aarch64 ]] || { echo "aarch64 binfmt registration required" >&2; exit 2; }
LOOP=$(losetup --find --show --partscan "$IMAGE")
for _ in $(seq 1 50); do [[ -b "${LOOP}p3" ]] && break; sleep 0.1; done
[[ -b "${LOOP}p3" ]] || { echo "PART3_MISSING ${LOOP}p3" >&2; exit 2; }
mount "${LOOP}p3" "$MNT"
chroot "$MNT" /bin/true || { echo "AARCH64_CHROOT_PROBE_FAILED; discard this work image" >&2; exit 2; }
mount --bind /dev "$MNT/dev"
mount --bind /dev/pts "$MNT/dev/pts"
mount -t proc proc "$MNT/proc"
mount -t sysfs sys "$MNT/sys"
if [[ ! -e "$MNT/usr/sbin/policy-rc.d" ]]; then
  printf '#!/bin/sh\nexit 101\n' > "$MNT/usr/sbin/policy-rc.d"
  chmod 0755 "$MNT/usr/sbin/policy-rc.d"
  POLICY=1
fi
mapfile -t PACKAGES < <(sed 's/\r$//' "$SCRIPT_DIR/headless-slim-packages.list")
export DEBIAN_FRONTEND=noninteractive
chroot "$MNT" apt-get purge -y --no-install-recommends "${PACKAGES[@]}"
chroot "$MNT" apt-get clean
# Keep base aliases, English and Simplified Chinese; leave locale binaries and
# /usr/share/i18n sources intact for later regeneration if needed.
find "$MNT/usr/share/locale" -mindepth 1 -maxdepth 1 \
  ! -name 'C' ! -name 'en*' ! -name 'zh_CN*' ! -name 'locale.alias' -exec rm -rf -- {} +
# The B1 image declares en_US.UTF-8 but only ships C.utf8. Generate the
# declared locale plus Simplified Chinese without installing locale packages.
chroot "$MNT" localedef -i en_US -f UTF-8 en_US.UTF-8
chroot "$MNT" localedef -i zh_CN -f UTF-8 zh_CN.UTF-8
if [[ "$POLICY" -eq 1 ]]; then rm -f "$MNT/usr/sbin/policy-rc.d"; POLICY=0; fi
umount "$MNT/proc" "$MNT/sys" "$MNT/dev/pts" "$MNT/dev"
umount "$MNT"
losetup -d "$LOOP"
LOOP=""
printf 'HEADLESS_SLIM_DONE image=%s\n' "$IMAGE"
