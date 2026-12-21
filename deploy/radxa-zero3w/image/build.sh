#!/usr/bin/env bash
# Stage the test-only Radxa Zero 3W image configuration into a .deb.
#
# This script never mutates the B1 image. It renders the overlay, copies the
# staged payload, and builds an arm64 package. The image write is a separate,
# explicit rsdk step documented in README.md.
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
DEPLOY_DIR=$(cd -- "$SCRIPT_DIR/.." && pwd)
REPO_ROOT=$(cd -- "$DEPLOY_DIR/../.." && pwd)
IMAGE_DIR="$SCRIPT_DIR"

WORKDIR="${RADXA_WORKDIR:-$HOME/radxa}"
ENV_FILE=""
OUT=""
FORCE=0
PAYLOAD="$DEPLOY_DIR/payload"
ASSETS="$DEPLOY_DIR/assets"
ONNX_WHEEL="$ASSETS/onnxruntime-1.32.0-cp311-cp311-manylinux_2_28_aarch64.whl"

die() { printf 'build.sh: %s\n' "$*" >&2; exit 1; }
warn() { printf 'build.sh: WARN: %s\n' "$*" >&2; }
usage() {
    cat <<'EOF'
Usage: build.sh --env <test-image.env> [options]

Options:
  --workdir <dir>   WSL ext4 work directory (default: $HOME/radxa)
  --env <file>      test-image.env, mode 0600
  --out <dir>       staging output directory; must not exist unless --force
  --force            replace an existing --out staging directory
  --payload <dir>   staged payload directory (default: deploy/radxa-zero3w/payload)
  -h, --help        show this help

This is a staging step only. It produces an arm64 .deb and manifest; it does
not run rsdk, mount, decompress, or write any .img.
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --workdir) [ "$#" -ge 2 ] || die "--workdir needs a value"; WORKDIR=$2; shift 2 ;;
        --env)     [ "$#" -ge 2 ] || die "--env needs a value"; ENV_FILE=$2; shift 2 ;;
        --out)     [ "$#" -ge 2 ] || die "--out needs a value"; OUT=$2; shift 2 ;;
        --force)   FORCE=1; shift ;;
        --payload) [ "$#" -ge 2 ] || die "--payload needs a value"; PAYLOAD=$2; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown argument: $1" ;;
    esac
done

command -v envsubst >/dev/null || die "envsubst is required (apt-get install gettext-base)"
command -v dpkg-deb >/dev/null || die "dpkg-deb is required"
command -v sha256sum >/dev/null || die "sha256sum is required"
command -v python3 >/dev/null || die "python3 is required for render_networks.py"

[ -n "$WORKDIR" ] || die "workdir is empty"
[[ "$WORKDIR" = /* ]] || die "workdir must be absolute: $WORKDIR"
case "$WORKDIR" in
    /mnt/*|/media/*|/run/media/*) die "workdir must be WSL ext4, not $WORKDIR" ;;
esac
case "$WORKDIR" in
    "$REPO_ROOT"|"$REPO_ROOT"/*) die "workdir must be outside the repository: $WORKDIR" ;;
esac
[ -d "$WORKDIR" ] || die "workdir does not exist: $WORKDIR"

if [ -z "$ENV_FILE" ]; then
    ENV_FILE="$WORKDIR/secrets/test-image.env"
fi
[ -f "$ENV_FILE" ] || die "env file not found: $ENV_FILE"
[ "$(stat -c '%a' "$ENV_FILE")" = "600" ] || die "env file must be mode 0600: $ENV_FILE"

set -a
# shellcheck disable=SC1090
. <(tr -d '\r' < "$ENV_FILE")
set +a

: "${BOARD_HOSTNAME:?BOARD_HOSTNAME is required}"
: "${SSH_USER:?SSH_USER is required}"
: "${SSH_PASSWORD:?SSH_PASSWORD is required}"
: "${AGENT_MODEL:?AGENT_MODEL is required}"
: "${AGENT_BASE_URL:?AGENT_BASE_URL is required}"
: "${AGENT_API_KEY:?AGENT_API_KEY is required}"
: "${GATEWAY_TOKEN:?GATEWAY_TOKEN is required}"
export GATEWAY_LISTEN=127.0.0.1:49271
: "${FSQ_RESOURCE_PROFILE:?FSQ_RESOURCE_PROFILE is required}"
case "$FSQ_RESOURCE_PROFILE" in
    diagnostic|full|restricted) ;;
    *) die "FSQ_RESOURCE_PROFILE must be diagnostic, full, or restricted" ;;
esac

ROBOTD_REQUIRED="${ROBOTD_REQUIRED:-1}"
# Diagnosis-only test/board scripts are injected over SSH by default. Microduck
# runtime, models and ONNX stay baked because they are product surface.
BAKE_TEST_ASSETS="${BAKE_TEST_ASSETS:-0}"
case "$BAKE_TEST_ASSETS" in
    0|1) ;;
    *) die "BAKE_TEST_ASSETS must be 0 or 1" ;;
esac
CAPABILITY_ENABLED="${CAPABILITY_ENABLED:-1}"
case "$CAPABILITY_ENABLED" in
    0|1) ;;
    *) die "CAPABILITY_ENABLED must be 0 or 1" ;;
esac
VISION_MODE="${VISION_MODE:-none}"
REQUESTED_SSH_PASSWORD_AUTH="${SSH_PASSWORD_AUTH:-yes}"
SSH_PASSWORD_AUTH=yes
[ -z "${SSH_PUBKEY:-}" ] || die "SSH_PUBKEY is not supported: this image is password-only"
AVAHI_INTERFACES="${AVAHI_INTERFACES:-wlan0}"
WIFI_COUNTRY="${WIFI_COUNTRY:-CN}"
case "$VISION_MODE" in remote|local|none) ;; *) die "VISION_MODE must be remote, local, or none" ;; esac
[ "$REQUESTED_SSH_PASSWORD_AUTH" = yes ] || die "password-only SSH requires SSH_PASSWORD_AUTH=yes"
case "$BOARD_HOSTNAME" in
    [a-z0-9]|[a-z0-9][a-z0-9-]*[a-z0-9]) ;;
    *) die "BOARD_HOSTNAME must be a lower-case DNS label without .local" ;;
esac
case "$AVAHI_INTERFACES" in
    ""|*[!a-z0-9.,-]*) die "AVAHI_INTERFACES must be a comma-separated interface list" ;;
esac
export BOARD_HOSTNAME SSH_PASSWORD_AUTH AVAHI_INTERFACES WIFI_COUNTRY

[ "${#BOARD_HOSTNAME}" -le 63 ] || die "BOARD_HOSTNAME is longer than 63 characters"
if [ -z "${NETWORKS_FILE:-}" ]; then
    NETWORKS_FILE="$WORKDIR/secrets/networks.json"
fi
[[ "$NETWORKS_FILE" = /* ]] || die "NETWORKS_FILE must be absolute"
case "$NETWORKS_FILE" in
    "$WORKDIR"/secrets/*) ;;
    *) die "NETWORKS_FILE must live under $WORKDIR/secrets (outside the repository)" ;;
esac
[ -f "$NETWORKS_FILE" ] || die "network file not found: $NETWORKS_FILE"
[ "$(stat -c '%a' "$NETWORKS_FILE")" = "600" ] || die "network file must be mode 0600: $NETWORKS_FILE"
export NETWORKS_FILE

[ -x "$PAYLOAD/bundle/bin/claw" ] || die "missing payload binary: $PAYLOAD/bundle/bin/claw"
[ -x "$PAYLOAD/bundle/bin/claw-gateway" ] || die "missing payload binary: $PAYLOAD/bundle/bin/claw-gateway"
if [ "$ROBOTD_REQUIRED" = 1 ]; then
    [ -x "$PAYLOAD/bundle/bin/robotd" ] || die "ROBOTD_REQUIRED=1 but $PAYLOAD/bundle/bin/robotd is missing"
else
    warn "ROBOTD_REQUIRED=0: staging a Claw-only image; Microduck drop-in and robotd enablement will be omitted"
fi

if [ -z "$OUT" ]; then
    OUT="$WORKDIR/image-out/$(date +%Y%m%d-%H%M%S)"
fi
[[ "$OUT" = /* ]] || die "out must be absolute: $OUT"
case "$OUT" in
    /mnt/*|/media/*|/run/media/*) die "out must be WSL ext4, not $OUT" ;;
esac
case "$OUT" in
    "$REPO_ROOT"|"$REPO_ROOT"/*) die "out must be outside the repository: $OUT" ;;
esac
if [ -e "$OUT" ]; then
    [ "$FORCE" -eq 1 ] || die "out already exists; choose a new path or pass --force: $OUT"
    rm -rf -- "$OUT"
fi
mkdir -p "$OUT/overlay" "$OUT/pkgroot/DEBIAN"

render() {
    local src=$1 dst=$2 mode=$3
    install -d -m 0755 "$(dirname -- "$dst")"
    envsubst < "$src" > "$dst"
    chmod "$mode" "$dst"
}

cp -a "$IMAGE_DIR/overlay/." "$OUT/overlay/"

install -d -m 0755 "$OUT/overlay/opt/fsq-claw"
cp -a "$PAYLOAD/bundle/." "$OUT/overlay/opt/fsq-claw/"

# CPU ONNX runtime and models are product surface (Microduck vision).
for asset in \
    "$ONNX_WHEEL" \
    "$ASSETS/pickup_detector.onnx" \
    "$ASSETS/pet_detect.onnx" \
    "$ASSETS/pickup_windows.json"; do
    [ -f "$asset" ] || die "missing ONNX asset: $asset"
done
ORT_SITE="$OUT/overlay/usr/local/lib/python3.11/dist-packages"
install -d -m 0755 "$ORT_SITE"
python3 -m zipfile -e "$ONNX_WHEEL" "$ORT_SITE"
install -d -m 0755 "$OUT/overlay/opt/fsq-claw/models"
install -m 0644 "$ASSETS/pickup_detector.onnx" "$OUT/overlay/opt/fsq-claw/models/"
install -m 0644 "$ASSETS/pet_detect.onnx" "$OUT/overlay/opt/fsq-claw/models/"
if [ "$BAKE_TEST_ASSETS" = 1 ]; then
    install -d -m 0755 "$OUT/overlay/opt/fsq-claw/tests/fixtures"
    install -m 0644 "$ASSETS/pickup_windows.json" "$OUT/overlay/opt/fsq-claw/tests/fixtures/"
fi

install -d -m 0755 "$OUT/overlay/usr/lib/fsq-test-image/offline"
cp -a "$IMAGE_DIR/offline/." "$OUT/overlay/usr/lib/fsq-test-image/offline/"
find "$OUT/overlay/usr/lib/fsq-test-image/offline" -type f -exec chmod 0644 {} +
# Do not call dpkg from the package postinst: rsdk install already holds the
# dpkg lock.  Extract the small utility package into the same rootfs instead.
dpkg-deb -x "$IMAGE_DIR/offline/avahi-utils_0.8-10+deb12u1_arm64.deb" "$OUT/overlay"
find "$OUT/overlay/usr/bin" -maxdepth 1 -type f -name 'avahi-*' -exec chmod 0755 {} +

# B1 is glibc 2.36. Bundling the old claw-builder glibc (2.30) makes the
# B1 loader trip dl-call-libc-early-init; keep only libgcc_s/libsqlite3 and
# let the board's system glibc provide libc/libdl/libpthread/libm.
find "$OUT/overlay/opt/fsq-claw/lib" -type f \
    \( -name 'libc.so.6' -o -name 'libdl.so.2' -o -name 'libpthread.so.0' -o -name 'libm.so.6' \) \
    -delete 2>/dev/null || true

install -d -m 0755 "$OUT/overlay/opt/fsq-claw/skills"
if [ -d "$REPO_ROOT/skills" ]; then
    cp -a "$REPO_ROOT/skills/." "$OUT/overlay/opt/fsq-claw/skills/"
fi
if [ "$BAKE_TEST_ASSETS" = 1 ]; then
    if [ -d "$PAYLOAD/board" ]; then
        install -d -m 0755 "$OUT/overlay/opt/fsq-claw/board"
        cp -a "$PAYLOAD/board/." "$OUT/overlay/opt/fsq-claw/board/"
    fi
    # Fake-only Microduck tests stay opt-in; run them over SSH from the repo.
    if [ -d "$REPO_ROOT/integrations/microduck" ]; then
        install -d -m 0755 "$OUT/overlay/opt/fsq-claw/tests"
        for test_file in test_fake_socket.py test_api47_seeded.py README.md; do
            if [ -f "$REPO_ROOT/integrations/microduck/$test_file" ]; then
                install -m 0644 "$REPO_ROOT/integrations/microduck/$test_file" \
                    "$OUT/overlay/opt/fsq-claw/tests/$test_file"
            fi
        done
    fi
    if [ -f "$DEPLOY_DIR/tests/real-board-network.sh" ]; then
        install -D -m 0755 "$DEPLOY_DIR/tests/real-board-network.sh" \
            "$OUT/overlay/opt/fsq-claw/tests/real-board-network.sh"
    fi
    if [ -f "$DEPLOY_DIR/tests/preflight-dependencies.sh" ]; then
        install -D -m 0755 "$DEPLOY_DIR/tests/preflight-dependencies.sh" \
            "$OUT/overlay/opt/fsq-claw/tests/preflight-dependencies.sh"
    fi
    if [ -f "$DEPLOY_DIR/tests/test_onnx_models.py" ]; then
        install -D -m 0755 "$DEPLOY_DIR/tests/test_onnx_models.py" \
            "$OUT/overlay/opt/fsq-claw/tests/test_onnx_models.py"
    fi
    if [ -f "$DEPLOY_DIR/tests/camera-preflight.sh" ]; then
        install -D -m 0755 "$DEPLOY_DIR/tests/camera-preflight.sh" \
            "$OUT/overlay/opt/fsq-claw/tests/camera-preflight.sh"
    fi
fi
install -D -m 0644 "$IMAGE_DIR/tools.list" \
    "$OUT/overlay/usr/lib/fsq-test-image/tools.list"
install -D -m 0644 "$IMAGE_DIR/service-profile.env" \
    "$OUT/overlay/usr/lib/fsq-test-image/service-profile.env"
install -D -m 0644 "$IMAGE_DIR/disable-units.txt" \
    "$OUT/overlay/usr/lib/fsq-test-image/disable-units.txt"
install -D -m 0644 "$IMAGE_DIR/unmask-units.txt" \
    "$OUT/overlay/usr/lib/fsq-test-image/unmask-units.txt"
install -D -m 0644 "$IMAGE_DIR/disable-services.txt" \
    "$OUT/overlay/usr/lib/fsq-test-image/disable-services.txt"
install -D -m 0644 "$IMAGE_DIR/disable-user-services.txt" \
    "$OUT/overlay/usr/lib/fsq-test-image/disable-user-services.txt"
if [ "$ROBOTD_REQUIRED" = 1 ]; then
    install -D -m 0644 "$IMAGE_DIR/templates/claw-host-microduck.conf" \
        "$OUT/overlay/etc/systemd/system/claw-host.service.d/20-microduck.conf"
fi

# NTFS/DrvFs and cp -a can preserve 0777. Normalize before rendering and packaging.
find "$OUT/overlay" -type d -exec chmod 0755 {} +
find "$OUT/overlay" -type f -exec chmod 0644 {} +
if [ -d "$OUT/overlay/opt/fsq-claw/bin" ]; then
    find "$OUT/overlay/opt/fsq-claw/bin" -type f -exec chmod 0755 {} +
fi
find "$OUT/overlay/usr/local/lib/python3.11/dist-packages" -type f -name '*.so' \
    -exec chmod 0755 {} + 2>/dev/null || true
if [ -d "$OUT/overlay/opt/fsq-claw/board" ]; then
    find "$OUT/overlay/opt/fsq-claw/board" -type f -name '*.sh' -exec chmod 0755 {} +
fi
# The extraction above happens before the global 0644 normalization.
find "$OUT/overlay/usr/bin" -maxdepth 1 -type f -name 'avahi-*' -exec chmod 0755 {} +
chmod 0755 "$OUT/overlay/usr/local/sbin/fsq-avahi-conflict-check"
chmod 0755 "$OUT/overlay/usr/local/bin/fsq-gateway-tunnel"
chmod 0755 "$OUT/overlay/usr/local/sbin/fsq-gateway-wait-address"
chmod 0755 "$OUT/overlay/usr/local/sbin/fsq-lan-gateway-setup"
chmod 0755 "$OUT/overlay/etc/NetworkManager/dispatcher.d/90-fsq-lan-gateway"
if [ -f "$OUT/overlay/opt/fsq-claw/tests/real-board-network.sh" ]; then
    chmod 0755 "$OUT/overlay/opt/fsq-claw/tests/real-board-network.sh"
fi
if [ -f "$OUT/overlay/opt/fsq-claw/tests/preflight-dependencies.sh" ]; then
    chmod 0755 "$OUT/overlay/opt/fsq-claw/tests/preflight-dependencies.sh"
fi
if [ -f "$OUT/overlay/opt/fsq-claw/tests/test_onnx_models.py" ]; then
    chmod 0755 "$OUT/overlay/opt/fsq-claw/tests/test_onnx_models.py"
fi
if [ -f "$OUT/overlay/opt/fsq-claw/tests/camera-preflight.sh" ]; then
    chmod 0755 "$OUT/overlay/opt/fsq-claw/tests/camera-preflight.sh"
fi

# Structured profiles.  The renderer rejects duplicate SSIDs/names and writes
# mode 0600 files; it never prints the PSKs.
NETWORK_OUTPUT=$(python3 "$IMAGE_DIR/render_networks.py" \
    --input "$NETWORKS_FILE" \
    --out "$OUT/overlay/etc/NetworkManager/system-connections")
printf '%s\n' "$NETWORK_OUTPUT"
NETWORK_COUNT=$(printf '%s\n' "$NETWORK_OUTPUT" | awk '{print $2}')
[ "$NETWORK_COUNT" -gt 0 ] || die "renderer produced no network profiles"
[ -f "$IMAGE_DIR/offline/avahi-utils_0.8-10+deb12u1_arm64.deb" ] || die "missing offline avahi-utils package"

# Do not package /etc/avahi/avahi-daemon.conf: it is owned by avahi-daemon
# and dpkg refuses a cross-package overwrite.  Stage it and let postinst
# install it over the package-owned default.
render "$IMAGE_DIR/templates/avahi-daemon.conf.tmpl" \
    "$OUT/overlay/usr/lib/fsq-test-image/avahi-daemon.conf" 0644
render "$IMAGE_DIR/templates/ssh.service.tmpl" \
    "$OUT/overlay/etc/avahi/services/ssh.service" 0644

render "$IMAGE_DIR/templates/sshd_config.tmpl" \
    "$OUT/overlay/etc/ssh/sshd_config.d/10-test.conf" 0644
render "$IMAGE_DIR/templates/config.toml.tmpl" \
    "$OUT/overlay/opt/fsq-claw/config/config.toml" 0600
render "$IMAGE_DIR/templates/gateway.env.tmpl" \
    "$OUT/overlay/etc/fsq-claw/gateway.env" 0600
render "$IMAGE_DIR/templates/wifi-country.service.tmpl" \
    "$OUT/overlay/etc/systemd/system/wifi-country.service" 0644

install -d -m 0755 "$OUT/overlay/usr/lib/fsq-test-image"
install -D -m 0644 "$IMAGE_DIR/firstboot/before.txt" \
    "$OUT/overlay/usr/lib/fsq-test-image/before.txt"
PROVISION="$OUT/overlay/usr/lib/fsq-test-image/provision.env"
{
    printf 'SSH_USER=%q\n' "$SSH_USER"
    printf 'SSH_PASSWORD=%q\n' "$SSH_PASSWORD"
    printf 'SSH_PASSWORD_AUTH=%q\n' "$SSH_PASSWORD_AUTH"
    printf 'BOARD_HOSTNAME=%q\n' "$BOARD_HOSTNAME"
    printf 'HOSTNAME=%q\n' "$BOARD_HOSTNAME"
    printf 'AVAHI_INTERFACES=%q\n' "$AVAHI_INTERFACES"
    printf 'ROBOTD_REQUIRED=%q\n' "$ROBOTD_REQUIRED"
    printf 'CAPABILITY_ENABLED=%q\n' "$CAPABILITY_ENABLED"
} > "$PROVISION"
chmod 0600 "$PROVISION"

if [ "$ROBOTD_REQUIRED" = 0 ]; then
    rm -f "$OUT/overlay/opt/fsq-claw/bin/robotd" \
          "$OUT/overlay/etc/systemd/system/robotd.service" \
          "$OUT/overlay/etc/systemd/system/claw-host.service.d/20-microduck.conf"
fi
# Rebuild the payload manifest from the final overlay; optional test assets and
# robotd are absent in lean images and must not leave stale hashes behind.
python3 - "$OUT/overlay/opt/fsq-claw" <<'PY'
from pathlib import Path
import hashlib, sys
payload = Path(sys.argv[1])
manifest = payload / 'MANIFEST-sha256.txt'
if manifest.is_file():
    files = [p.relative_to(payload).as_posix() for p in sorted(payload.rglob('*'))
             if p.is_file() and p.name != manifest.name]
    (payload / 'FILE-COUNT.txt').write_text(f'{len(files)-1}\n', encoding='utf-8')
    lines = [f'{hashlib.sha256((payload / rel).read_bytes()).hexdigest()}  {rel}' for rel in files]
    manifest.write_text('\n'.join(lines) + '\n', encoding='utf-8')
PY
cp -a "$OUT/overlay/." "$OUT/pkgroot/"
chmod 0755 "$OUT/pkgroot"
find "$OUT/pkgroot" -type d -exec chmod 0755 {} +
cp "$IMAGE_DIR/packages/fsq-test-image/DEBIAN/control" "$OUT/pkgroot/DEBIAN/control"
cp "$IMAGE_DIR/packages/fsq-test-image/DEBIAN/postinst" "$OUT/pkgroot/DEBIAN/postinst"
chmod 0755 "$OUT/pkgroot/DEBIAN/postinst"

DEB="$OUT/fsq-test-image_0.1.0_arm64.deb"
if dpkg-deb --help 2>&1 | grep -q -- '--root-owner-group'; then
    dpkg-deb --root-owner-group --build "$OUT/pkgroot" "$DEB"
else
    warn "dpkg-deb lacks --root-owner-group; package ownership will follow the build user"
    dpkg-deb --build "$OUT/pkgroot" "$DEB"
fi

ENV_SHA=$(sha256sum "$ENV_FILE" | awk '{print $1}')
NETWORKS_SHA=$(sha256sum "$NETWORKS_FILE" | awk '{print $1}')
PAYLOAD_SHA=$(sha256sum "$PAYLOAD/bundle/MANIFEST-sha256.txt" 2>/dev/null | awk '{print $1}')
DISABLE_SHA=$(sha256sum "$IMAGE_DIR/disable-units.txt" | awk '{print $1}')
UNMASK_SHA=$(sha256sum "$IMAGE_DIR/unmask-units.txt" | awk '{print $1}')
ONNX_SHA=$(sha256sum "$ONNX_WHEEL" | awk '{print $1}')
PICKUP_SHA=$(sha256sum "$ASSETS/pickup_detector.onnx" | awk '{print $1}')
PICKUP_FIXTURE_SHA=$(sha256sum "$ASSETS/pickup_windows.json" | awk '{print $1}')
SERVICE_PROFILE_SHA=$(sha256sum "$IMAGE_DIR/service-profile.env" | awk '{print $1}')
DEB_SHA=$(sha256sum "$DEB" | awk '{print $1}')
GIT_HEAD=$(git -C "$REPO_ROOT" rev-parse HEAD 2>/dev/null || printf 'unknown')
GIT_DIRTY=$(git -C "$REPO_ROOT" status --porcelain 2>/dev/null | wc -l | tr -d ' ')

cat > "$OUT/manifest.json" <<EOF
{
  "kind": "radxa-zero3w-test-image-stage",
  "built_at": "$(date -u +%Y-%m-%dT%H:%M:%SZ)",
  "git_head": "$GIT_HEAD",
  "git_dirty_entries": $GIT_DIRTY,
  "test_only": true,
  "hostname": "$BOARD_HOSTNAME",
  "avahi_name": "$BOARD_HOSTNAME.local",
  "avahi_interfaces": "$AVAHI_INTERFACES",
  "network_count": $NETWORK_COUNT,
  "ssh_password_auth": "$SSH_PASSWORD_AUTH",
  "robotd_required": $ROBOTD_REQUIRED,
  "test_assets_baked": $BAKE_TEST_ASSETS,
  "onnx_runtime_baked": true,
  "microduck_skills_baked": true,
  "capability_enabled": $CAPABILITY_ENABLED,
  "vision_mode": "$VISION_MODE",
  "service_profile": "radxa-zero3w-test",
  "service_profile_sha256": "$SERVICE_PROFILE_SHA",
  "env_sha256": "$ENV_SHA",
  "networks_sha256": "$NETWORKS_SHA",
  "payload_manifest_sha256": "$PAYLOAD_SHA",
  "disable_units_sha256": "$DISABLE_SHA",
  "unmask_units_sha256": "$UNMASK_SHA",
  "onnxruntime_wheel_sha256": "$ONNX_SHA",
  "pickup_model_sha256": "$PICKUP_SHA",
  "pickup_fixture_sha256": "$PICKUP_FIXTURE_SHA",
  "deb_sha256": "$DEB_SHA"
}
EOF

printf 'staged overlay: %s\n' "$OUT/overlay"
printf 'package:       %s\n' "$DEB"
printf 'manifest:      %s\n' "$OUT/manifest.json"
printf 'next: rsdk install <work.img> %s\n' "$DEB"
