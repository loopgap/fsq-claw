#!/usr/bin/env bash
# Compress a prepared work image into a flashable .img.xz and emit its hash.
set -euo pipefail

die() { printf 'pack-image.sh: %s\n' "$*" >&2; exit 1; }
usage() {
    cat <<'EOF'
Usage: pack-image.sh --work-image <work.img> --out <image.img.xz> [--force]

Compresses only. Apply/verify the work image first; this is the final, expensive
step and should run once per candidate. --force replaces the existing image and
its .sha256 instead of keeping timestamped copies.
EOF
}

WORK_IMAGE=""
OUT=""
FORCE=0
while [ "$#" -gt 0 ]; do
    case "$1" in
        --work-image) [ "$#" -ge 2 ] || die "--work-image needs a value"; WORK_IMAGE=$2; shift 2 ;;
        --out) [ "$#" -ge 2 ] || die "--out needs a value"; OUT=$2; shift 2 ;;
        --force) FORCE=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown argument: $1" ;;
    esac
done

[ -n "$WORK_IMAGE" ] || die "--work-image is required"
[ -f "$WORK_IMAGE" ] || die "work image not found: $WORK_IMAGE"
[ -n "$OUT" ] || die "--out is required"
[[ "$OUT" = /* ]] || die "--out must be absolute"
if [ -e "$OUT" ]; then
    [ "$FORCE" -eq 1 ] || die "out already exists; pass --force to overwrite: $OUT"
    rm -f -- "$OUT" "$OUT.sha256"
fi
command -v xz >/dev/null || die "xz is required"
mkdir -p "$(dirname -- "$OUT")"

xz -T0 -6 -c "$WORK_IMAGE" > "$OUT"
xz -t "$OUT"
( cd -- "$(dirname -- "$OUT")" && sha256sum "$(basename -- "$OUT")" ) > "$OUT.sha256"
printf 'final image: %s\n' "$OUT"
printf 'sha256: %s\n' "$(cut -d' ' -f1 "$OUT.sha256")"
