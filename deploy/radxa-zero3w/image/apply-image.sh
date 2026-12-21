#!/usr/bin/env bash
# Apply the staged test-image overlay to a copy of the B1 image.
#
# This is the bootstrap path for hosts where rsdk cannot run (for example the
# current Docker-only environment). It edits the mounted rootfs as data and
# never executes aarch64 binaries. Prefer rsdk install on a native WSL host once
# that path is available.
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
IMAGE_DIR="$SCRIPT_DIR"
WORKDIR="${RADXA_WORKDIR:-$HOME/radxa}"
IMAGE=""
WORK_IMAGE=""
RESET=0
NO_COMPRESS=0
ENV_FILE=""
OVERLAY=""
BEFORE="$IMAGE_DIR/firstboot/before.txt"
OUT=""
FORCE=0
MOUNT_ROOT=""
LOOP=""
KPARTX_USED=0

die() { printf 'apply-image.sh: %s\n' "$*" >&2; exit 1; }
warn() { printf 'apply-image.sh: WARN: %s\n' "$*" >&2; }
usage() {
    cat <<'EOF'
Usage: apply-image.sh [--image <b1.img|b1.img.xz>] --env <test-image.env> --overlay <staged/overlay> [options]

Options:
  --image <file>       source image; required on first run or with --reset
  --work-image <file>  persistent work copy (default: <workdir>/work/fsq-b1-work.img)
  --reset              discard the work copy and copy/decompress --image again
  --no-compress        apply only; leave the uncompressed work image in place
  --workdir <dir>      work directory (default: $HOME/radxa)
  --out <file>         output .img.xz for the compressing path
  --force              replace an existing --out image and .sha256
  --before <file>      first-boot before.txt (default: image/firstboot/before.txt)
  -h, --help           show this help

Requires root, losetup, mount, python3, xz. The input image is never modified.
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --image) [ "$#" -ge 2 ] || die "--image needs a value"; IMAGE=$2; shift 2 ;;
        --work-image) [ "$#" -ge 2 ] || die "--work-image needs a value"; WORK_IMAGE=$2; shift 2 ;;
        --reset) RESET=1; shift ;;
        --no-compress) NO_COMPRESS=1; shift ;;
        --env) [ "$#" -ge 2 ] || die "--env needs a value"; ENV_FILE=$2; shift 2 ;;
        --overlay) [ "$#" -ge 2 ] || die "--overlay needs a value"; OVERLAY=$2; shift 2 ;;
        --before) [ "$#" -ge 2 ] || die "--before needs a value"; BEFORE=$2; shift 2 ;;
        --workdir) [ "$#" -ge 2 ] || die "--workdir needs a value"; WORKDIR=$2; shift 2 ;;
        --out) [ "$#" -ge 2 ] || die "--out needs a value"; OUT=$2; shift 2 ;;
        --force) FORCE=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown argument: $1" ;;
    esac
done

[ "$(id -u)" -eq 0 ] || die "must run as root"
for cmd in losetup mount umount python3 dpkg-deb xz sha256sum; do
    command -v "$cmd" >/dev/null || die "missing command: $cmd"
done
if [ -z "$WORK_IMAGE" ]; then
    WORK_IMAGE="$WORKDIR/work/fsq-b1-work.img"
fi
[[ "$WORK_IMAGE" = /* ]] || die "work-image must be absolute"
if [ "$RESET" = 1 ] || [ ! -f "$WORK_IMAGE" ]; then
    [ -n "$IMAGE" ] || die "--image is required on first run or with --reset"
    [ -f "$IMAGE" ] || die "image not found: $IMAGE"
else
    [ -z "$IMAGE" ] || warn "reusing $WORK_IMAGE; --image is ignored without --reset"
fi
[ -n "$ENV_FILE" ] || die "--env is required"
[ -f "$ENV_FILE" ] || die "env not found: $ENV_FILE"
[ "$(stat -c '%a' "$ENV_FILE")" = "600" ] || die "env must be mode 0600"
[ -n "$OVERLAY" ] || die "--overlay is required"
[ -d "$OVERLAY" ] || die "overlay not found: $OVERLAY"
[ -f "$BEFORE" ] || die "before.txt not found: $BEFORE"
[ -d "$WORKDIR" ] || die "workdir not found: $WORKDIR"

[[ "$WORKDIR" = /* ]] || die "workdir must be absolute"
[[ "$OUT" = /* ]] || [ -z "$OUT" ] || die "out must be absolute"
mkdir -p "$WORKDIR/work"
if [ "$NO_COMPRESS" = 0 ]; then
    if [ -z "$OUT" ]; then
        OUT="$WORKDIR/output/fsq-test-radxa-zero3w.img.xz"
    fi
    if [ -e "$OUT" ]; then
        [ "$FORCE" -eq 1 ] || die "out already exists; pass --force to overwrite: $OUT"
        rm -f -- "$OUT" "$OUT.sha256"
    fi
    mkdir -p "$(dirname -- "$OUT")"
fi

if [ "$RESET" = 1 ] || [ ! -f "$WORK_IMAGE" ]; then
    rm -f "$WORK_IMAGE"
    case "$IMAGE" in
        *.xz) xz -dc "$IMAGE" > "$WORK_IMAGE" ;;
        *) cp --reflink=auto "$IMAGE" "$WORK_IMAGE" ;;
    esac
else
    printf 'reusing work image: %s\n' "$WORK_IMAGE"
fi
chmod 0600 "$WORK_IMAGE"

cleanup() {
    set +e
    if [ -n "$MOUNT_ROOT" ]; then
        umount "$MOUNT_ROOT/config" 2>/dev/null || true
        umount "$MOUNT_ROOT/efi" 2>/dev/null || true
        umount "$MOUNT_ROOT/root" 2>/dev/null || true
        rmdir "$MOUNT_ROOT/config" "$MOUNT_ROOT/efi" "$MOUNT_ROOT/root" "$MOUNT_ROOT" 2>/dev/null || true
    fi
    if [ -n "$LOOP" ]; then
        losetup -d "$LOOP" 2>/dev/null || true
    fi
    if [ "$KPARTX_USED" = 1 ]; then
        kpartx -d "$WORK_IMAGE" 2>/dev/null || true
    fi
}
trap cleanup EXIT

if losetup -P -f --show "$WORK_IMAGE" >/tmp/fsq-loop 2>/dev/null; then
    LOOP=$(cat /tmp/fsq-loop)
    # Partition nodes are created asynchronously by udev.  A bare -b test can
    # race with the first mount (observed as "special device loop0p3 does not
    # exist" on a fast WSL host), so wait for the two required partitions
    # before accepting the losetup path.
    for _ in $(seq 1 100); do
        [ -b "${LOOP}p3" ] && [ -b "${LOOP}p1" ] && break
        sleep 0.05
    done
    if [ ! -b "${LOOP}p3" ] || [ ! -b "${LOOP}p1" ]; then
        losetup -d "$LOOP" 2>/dev/null || true
        LOOP=""
    fi
fi
if [ -z "$LOOP" ]; then
    command -v kpartx >/dev/null || die "kpartx is required when losetup -P is unavailable"
    KP3=$(kpartx -l "$WORK_IMAGE" | awk '$1 ~ /p3$/ {print $1; exit}')
    [ -n "$KP3" ] || die "cannot identify p3 in $WORK_IMAGE"
    kpartx -a "$WORK_IMAGE"
    KPARTX_USED=1
    ROOT_PART="/dev/mapper/$KP3"
    EFI_PART="/dev/mapper/${KP3%p3}p2"
    CONFIG_PART="/dev/mapper/${KP3%p3}p1"
else
    ROOT_PART="${LOOP}p3"
    EFI_PART="${LOOP}p2"
    CONFIG_PART="${LOOP}p1"
fi
[ -b "$ROOT_PART" ] || die "root partition not found: $ROOT_PART"
[ -b "$CONFIG_PART" ] || die "config partition not found: $CONFIG_PART"

MOUNT_ROOT=$(mktemp -d "$WORKDIR/work/mnt.XXXXXX")
mkdir -p "$MOUNT_ROOT/root" "$MOUNT_ROOT/config" "$MOUNT_ROOT/efi"
# Retry mounts after the partition wait: udev may still be settling even
# after the block node exists.  Fail closed if the root/config mount does not
# become a mountpoint.
for _ in $(seq 1 20); do
    mount "$ROOT_PART" "$MOUNT_ROOT/root" 2>/dev/null && break
    sleep 0.1
done
mountpoint -q "$MOUNT_ROOT/root" || die "failed to mount root partition: $ROOT_PART"
for _ in $(seq 1 20); do
    mount "$CONFIG_PART" "$MOUNT_ROOT/config" 2>/dev/null && break
    sleep 0.1
done
mountpoint -q "$MOUNT_ROOT/config" || die "failed to mount config partition: $CONFIG_PART"
mount -o ro "$EFI_PART" "$MOUNT_ROOT/efi" 2>/dev/null || true

python3 "$IMAGE_DIR/provision_image.py" \
    --root "$MOUNT_ROOT/root" \
    --overlay "$OVERLAY" \
    --config "$MOUNT_ROOT/config" \
    --before "$BEFORE" \
    --env "$ENV_FILE"

sync
umount "$MOUNT_ROOT/efi" 2>/dev/null || true
umount "$MOUNT_ROOT/config"
umount "$MOUNT_ROOT/root"
rmdir "$MOUNT_ROOT/efi" "$MOUNT_ROOT/config" "$MOUNT_ROOT/root" "$MOUNT_ROOT"
MOUNT_ROOT=""
if [ -n "$LOOP" ]; then
    losetup -d "$LOOP"
    LOOP=""
fi
if [ "$KPARTX_USED" = 1 ]; then
    kpartx -d "$WORK_IMAGE"
    KPARTX_USED=0
fi

if [ "$NO_COMPRESS" = 1 ]; then
    printf 'work image: %s\n' "$WORK_IMAGE"
    exit 0
fi

xz -T0 -6 -c "$WORK_IMAGE" > "$OUT"
xz -t "$OUT"
( cd -- "$(dirname -- "$OUT")" && sha256sum "$(basename -- "$OUT")" ) > "$OUT.sha256"
printf 'final image: %s\n' "$OUT"
printf 'sha256: %s\n' "$(cut -d' ' -f1 "$OUT.sha256")"
