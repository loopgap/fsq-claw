#!/usr/bin/env bash
# Build a test-only mainline Linux arm64 kernel for QEMU virt full-system boot.
# The image vendor kernel lacks VIRTIO_MMIO/BLK/PCI, PL011 and 9P; this kernel
# is NOT baked into the image and does not replace the vendor kernel.
set -euo pipefail

HERE=$(cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(cd -- "$HERE/../../../.." && pwd)
KERNEL_VERSION=${KERNEL_VERSION:-6.1.84}
WORKDIR=${WORKDIR:-/home/radxa/radxa/qemu-kernel}
OUT=${OUT:-$WORKDIR/out}
TARBALL=${TARBALL:-$WORKDIR/linux-$KERNEL_VERSION.tar.xz}
SRC=${SRC:-$WORKDIR/linux-$KERNEL_VERSION}
URL=${URL:-https://cdn.kernel.org/pub/linux/kernel/v6.x/linux-$KERNEL_VERSION.tar.xz}
TARBALL_SHA256=${TARBALL_SHA256:-af97d2ebe14765d0db3af6560309daf08535da25bfad36e5fb3e436f22a1707a}
CROSS_COMPILE=${CROSS_COMPILE:-aarch64-linux-gnu-}
JOBS=${JOBS:-$(nproc)}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --workdir) WORKDIR="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --tarball) TARBALL="$2"; shift 2 ;;
    --src) SRC="$2"; shift 2 ;;
    --jobs) JOBS="$2"; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

mkdir -p "$WORKDIR" "$OUT"
if [ ! -f "$TARBALL" ]; then
  echo "downloading $URL"
  curl -L --retry 3 --retry-delay 2 -C - -o "$TARBALL" "$URL"
fi
echo "$TARBALL_SHA256  $TARBALL" | sha256sum -c -
if [ ! -d "$SRC" ]; then
  tar -xf "$TARBALL" -C "$WORKDIR"
fi

cd "$SRC"
make ARCH=arm64 CROSS_COMPILE="$CROSS_COMPILE" defconfig
# These options are present in the vendor config as "not set"; enable only
# what the QEMU virt machine needs. Keep the rest of arm64 defconfig.
scripts/config   --enable VIRTIO_MMIO   --enable VIRTIO_BLK   --enable VIRTIO_PCI   --enable PCI_HOST_GENERIC   --enable SERIAL_AMBA_PL011   --enable SERIAL_AMBA_PL011_CONSOLE   --enable VIRTIO_CONSOLE   --enable VIRTIO_NET   --enable NET_9P   --enable NET_9P_VIRTIO   --enable 9P_FS   --enable 9P_FS_POSIX_ACL   --enable 9P_FS_SECURITY   --enable IPV6
make ARCH=arm64 CROSS_COMPILE="$CROSS_COMPILE" olddefconfig

require=${REQUIRE_OPTIONS:-"CONFIG_VIRTIO_MMIO CONFIG_VIRTIO_BLK CONFIG_VIRTIO_PCI CONFIG_PCI_HOST_GENERIC CONFIG_SERIAL_AMBA_PL011 CONFIG_SERIAL_AMBA_PL011_CONSOLE CONFIG_NET_9P CONFIG_NET_9P_VIRTIO CONFIG_9P_FS CONFIG_9P_FS_POSIX_ACL CONFIG_EXT4_FS CONFIG_DEVTMPFS CONFIG_BLK_DEV_INITRD CONFIG_IPV6"}
fail=0
for opt in $require; do
  if ! grep -q "^${opt}=y" .config; then
    echo "CONFIG MISSING: $opt" >&2
    fail=1
  fi
done
[ "$fail" -eq 0 ] || { echo "required QEMU kernel options missing; see .config" >&2; exit 1; }

make ARCH=arm64 CROSS_COMPILE="$CROSS_COMPILE" -j"$JOBS" Image 2>&1 | tee "$OUT/kernel-build.log"
test -f arch/arm64/boot/Image
cp arch/arm64/boot/Image "$OUT/Image"
cp .config "$OUT/kernel.config"
{
  echo "kernel_version=$KERNEL_VERSION"
  echo "source=$SRC"
  echo "image_sha256=$(sha256sum "$OUT/Image" | awk '{print $1}')"
  echo "config_sha256=$(sha256sum "$OUT/kernel.config" | awk '{print $1}')"
  echo "built_at=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
} > "$OUT/kernel-identity.txt"
echo "QEMU_KERNEL_BUILD_PASS"
echo "Image: $OUT/Image"
echo "config: $OUT/kernel.config"
