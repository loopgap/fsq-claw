#!/usr/bin/env bash
# Read-only verification of the conservative slimming operation.
set -euo pipefail
SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
IMAGE=${1:?Usage: verify-headless-slim.sh <raw.img>}
MNT=$(mktemp -d /mnt/fsq-headless-slim-check.XXXXXX)
LOOP=""
cleanup() {
  rc=$?
  trap - EXIT
  set +e
  if mountpoint -q "$MNT"; then umount "$MNT" || rc=1; fi
  if [[ -n "$LOOP" ]]; then losetup -d "$LOOP" || rc=1; fi
  rmdir "$MNT" 2>/dev/null || true
  exit "$rc"
}
trap cleanup EXIT
[[ "$(id -u)" -eq 0 ]] || { echo "must run as root" >&2; exit 2; }
[[ -r /proc/sys/fs/binfmt_misc/qemu-aarch64 ]] || { echo "aarch64 binfmt registration required" >&2; exit 2; }
LOOP=$(losetup --find --show --partscan --read-only "$IMAGE")
for _ in $(seq 1 50); do [[ -b "${LOOP}p3" ]] && break; sleep 0.1; done
[[ -b "${LOOP}p3" ]] || { echo "PART3_MISSING ${LOOP}p3" >&2; exit 2; }
mount -o ro "${LOOP}p3" "$MNT"
chroot "$MNT" /bin/true || { echo "AARCH64_CHROOT_PROBE_FAILED" >&2; exit 2; }
mapfile -t REMOVED < <(sed 's/\r$//' "$SCRIPT_DIR/headless-slim-expected.list")
mapfile -t PROTECTED <<'EOF'
camera-engine-rkaiq
rockchip-iqfiles-rk356x
rknpu2-rk356x
gstreamer1.0-rockchip1
gstreamer1.0-plugins-base
gstreamer1.0-plugins-good
gstreamer1.0-plugins-bad
v4l-utils
python3-numpy
python3-rknnlite2
pipewire
wireplumber
network-manager
wpasupplicant
bluez
avahi-daemon
openssh-server
samba
udisks2
gcc
make
libopencv-dev
libopencv-contrib-dev
libvtk9.1
cups
ghostscript
fonts-urw-base35
EOF
for package in "${REMOVED[@]}"; do
  if chroot "$MNT" dpkg-query -W -f='${db:Status-Abbrev}' "$package" 2>/dev/null | grep -q '^ii'; then
    echo "PACKAGE_STILL_INSTALLED $package" >&2; exit 1
  fi
done
for package in "${PROTECTED[@]}"; do
  if ! chroot "$MNT" dpkg-query -W -f='${Package}\n' "$package" >/dev/null 2>&1; then
    printf 'PROTECTED_PACKAGE_NOT_IN_BASE %s\n' "$package"
    continue
  fi
  chroot "$MNT" dpkg-query -W -f='${db:Status-Abbrev}' "$package" 2>/dev/null | grep -q '^ii' || {
    echo "PROTECTED_PACKAGE_MISSING $package" >&2; exit 1
  }
done
find "$MNT/usr/share/locale" -mindepth 1 -maxdepth 1 \
  ! -name 'C' ! -name 'en*' ! -name 'zh_CN*' ! -name 'locale.alias' -print -quit | grep -q . && {
  echo 'NON_TARGET_LOCALE_REMAINS' >&2; exit 1
}
for path in /usr/bin/python3 /usr/lib/python3.11/http/server.py /opt/fsq-claw/bin/claw-gateway /usr/bin/v4l2-ctl; do
  [[ -e "$MNT$path" ]] || { echo "REQUIRED_FILE_MISSING $path" >&2; exit 1; }
done
for locale in C.utf8 en_US.utf8 zh_CN.utf8; do
  chroot "$MNT" locale -a | grep -Fqx "$locale" || { echo "LOCALE_MISSING $locale" >&2; exit 1; }
done
printf 'HEADLESS_SLIM_VERIFY_PASS removed=%d protected=%d\n' "${#REMOVED[@]}" "${#PROTECTED[@]}"
