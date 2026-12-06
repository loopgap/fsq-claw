#!/usr/bin/env bash
# Install the runtime/debug/test toolbox into an already-provisioned work image.
#
# The package download happens on the build host.  The board image only carries
# the resulting packages; no target-side apt/pip/network install is performed.
#
# This is intentionally not part of build.sh: build.sh produces a deterministic
# .deb.  Run this after `rsdk install` and before pack-image.sh.
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
LIST="$SCRIPT_DIR/tools.list"
IMAGE=""
UPDATE=1
KEEP_LISTS=0
MANIFEST=""

die() { printf 'install-tools.sh: %s\n' "$*" >&2; exit 1; }
usage() {
    cat <<'EOF'
Usage: install-tools.sh --image <work.img> [options]

Options:
  --image <file>       target work image (required)
  --list <file>        package list (default: tools.list next to this script)
  --no-update          skip apt-get update
  --keep-apt-lists     keep /var/lib/apt/lists after installation
  --manifest <file>    write package versions/sizes here
  -h, --help           show this help

Requires rsdk and a Linux host with network access for package download.
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --image) [ "$#" -ge 2 ] || die "--image needs a value"; IMAGE=$2; shift 2 ;;
        --list) [ "$#" -ge 2 ] || die "--list needs a value"; LIST=$2; shift 2 ;;
        --no-update) UPDATE=0; shift ;;
        --keep-apt-lists) KEEP_LISTS=1; shift ;;
        --manifest) [ "$#" -ge 2 ] || die "--manifest needs a value"; MANIFEST=$2; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown argument: $1" ;;
    esac
done

[ -n "$IMAGE" ] || die "--image is required"
[ -f "$IMAGE" ] || die "image not found: $IMAGE"
[ -f "$LIST" ] || die "package list not found: $LIST"
command -v rsdk >/dev/null || die "rsdk is required"
[ "$(id -u)" -eq 0 ] || die "run as root (rsdk uses systemd-nspawn and loop mounts)"

mapfile -t packages < <(sed -e 's/#.*//' -e 's/[[:space:]]//g' "$LIST" | sed '/^$/d')
[ "${#packages[@]}" -gt 0 ] || die "no packages in $LIST"
for pkg in "${packages[@]}"; do
    case "$pkg" in
        *[!A-Za-z0-9+.-]*) die "invalid package name: $pkg" ;;
        gcc|g++|make|cargo|rustc|build-essential)
            die "compiler/toolchain package is forbidden in the board image: $pkg" ;;
    esac
done

if [ "$UPDATE" -eq 1 ]; then
    rsdk chroot "$IMAGE" apt-get update
fi
rsdk chroot "$IMAGE" env DEBIAN_FRONTEND=noninteractive \
    apt-get install -y --no-install-recommends "${packages[@]}"

# sysstat enables two timers during package installation.  They are useful only
# when explicitly sampled on the test bench, not as a permanent boot service.
rsdk chroot "$IMAGE" systemctl disable sysstat.service sysstat-collect.timer sysstat-summary.timer 2>/dev/null || true

rsdk chroot "$IMAGE" apt-get clean
if [ "$KEEP_LISTS" -eq 0 ]; then
    rsdk chroot "$IMAGE" sh -c 'rm -rf /var/lib/apt/lists/*'
fi

if [ -z "$MANIFEST" ]; then
    MANIFEST="${IMAGE}.tools.txt"
fi
{
    printf '# image: %s\n' "$IMAGE"
    printf '# packages: %s\n' "${#packages[@]}"
    printf '# generated: %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    rsdk chroot "$IMAGE" dpkg-query -W -f="\${Package}\t\${Version}\t\${Installed-Size}\n" "${packages[@]}" | grep -v '^Target is a file'
} > "$MANIFEST"
printf 'toolbox installed: %s\n' "$IMAGE"
printf 'manifest: %s\n' "$MANIFEST"
