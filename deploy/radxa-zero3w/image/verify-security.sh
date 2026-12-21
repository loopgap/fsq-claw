#!/usr/bin/env bash
# Read-only security/capability surface checks for a provisioned raw image.
# Requires root (losetup/mount); never writes to the image.
SCRIPT_DIR=$(cd -- "$(dirname -- "$0")" && pwd)
set -u
IMAGE=""
OUT=""
usage() {
  cat <<'EOF'
Usage: verify-security.sh --image <raw.img> [--out <log>]

Mounts partition 3 read-only and checks FILE-COUNT/MANIFEST, enabled services
(Samba/fwupd on capability images; CUPS stays disabled), camera overlay, NPU
overlay/service consistency, boot-permit drop-in path, no entry TLS
certificates, no OTA framework, and fresh data/restart state. Static check only.
EOF
}
die() { printf 'verify-security.sh: %s\n' "$*" >&2; exit 1; }
while [ "$#" -gt 0 ]; do
  case "$1" in
    --image) [ "$#" -ge 2 ] || die "--image needs a value"; IMAGE=$2; shift 2 ;;
    --out) [ "$#" -ge 2 ] || die "--out needs a value"; OUT=$2; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown argument: $1" ;;
  esac
done
[ -n "$IMAGE" ] || die "--image is required"
[ -f "$IMAGE" ] || die "image not found: $IMAGE"
[ "$(id -u)" -eq 0 ] || die "must run as root (losetup/mount)"
OUT=${OUT:-/tmp/verify-security.log}
EXPECTED_FILE_COUNT=${EXPECTED_FILE_COUNT:-29}
IMAGE_VARIANT=${IMAGE_VARIANT:-full}
case "$IMAGE_VARIANT" in full|lean) ;; *) die "IMAGE_VARIANT must be full or lean" ;; esac
: > "$OUT"
echo "IMAGE=$IMAGE" >> "$OUT"
ROOT=$(mktemp -d /tmp/fsq-image-security.XXXXXX)
LOOP=""
FAIL=0
cleanup() {
  mountpoint -q "$ROOT" && umount "$ROOT" 2>/dev/null || true
  [ -n "$LOOP" ] && losetup -d "$LOOP" 2>/dev/null || true
  rmdir "$ROOT" 2>/dev/null || true
}
trap cleanup EXIT
LOOP=$(losetup -fP --show "$IMAGE") || { echo "LOSETUP_FAILED" >> "$OUT"; cat "$OUT"; exit 1; }
echo "LOOP=$LOOP" >> "$OUT"
for _ in $(seq 1 50); do [ -b "${LOOP}p3" ] && break; sleep 0.1; done
[ -b "${LOOP}p3" ] || { echo "PART3_MISSING" >> "$OUT"; cat "$OUT"; exit 1; }
mount -o ro "${LOOP}p3" "$ROOT" || { echo "MOUNT_FAILED" >> "$OUT"; cat "$OUT"; exit 1; }
echo "MOUNT=ok" >> "$OUT"
record() { printf '%s %s\n' "$1" "$2" >> "$OUT"; }
fail_check() { record "$1" "$2"; FAIL=1; }
check_eq() {
  name="$1"; expected="$2"; actual="$3"
  record "$name" "$actual"
  [ "$actual" = "$expected" ] || FAIL=1
}
check_absent() {
  name="$1"; path="$2"
  if [ -e "$path" ]; then fail_check "$name" present; else record "$name" absent; fi
}
if [ -f "$ROOT/opt/fsq-claw/FILE-COUNT.txt" ]; then FILE_COUNT=$(cat "$ROOT/opt/fsq-claw/FILE-COUNT.txt"); else FILE_COUNT=missing; fi
if [ -f "$ROOT/opt/fsq-claw/MANIFEST-sha256.txt" ]; then MANIFEST_LINES=$(wc -l < "$ROOT/opt/fsq-claw/MANIFEST-sha256.txt"); else MANIFEST_LINES=missing; fi
if [ "$IMAGE_VARIANT" = lean ]; then
  record FILE_COUNT "$FILE_COUNT"
  record MANIFEST_LINES "$MANIFEST_LINES"
else
  check_eq FILE_COUNT "$EXPECTED_FILE_COUNT" "$FILE_COUNT"
  check_eq MANIFEST_LINES "$((EXPECTED_FILE_COUNT + 1))" "$MANIFEST_LINES"
fi
for unit in claw-host claw-gateway robotd; do
  label=$(printf '%s' "$unit" | tr 'a-z-' 'A-Z_')
  if [ -L "$ROOT/etc/systemd/system/multi-user.target.wants/${unit}.service" ]; then
    record "SERVICE_${label}" enabled
  elif [ "$IMAGE_VARIANT" = lean ] && [ "$unit" = robotd ]; then
    record "SERVICE_${label}" not_baked
  else
    fail_check "SERVICE_${label}" missing
  fi
done
for f in rauc swupdate ostree rpm-ostree mender; do
  label=$(printf '%s' "$f" | tr 'a-z-' 'A-Z_')
  check_absent "OTA_${label}" "$ROOT/usr/bin/$f"
done
if [ -e "$ROOT/usr/bin/fwupdmgr" ]; then record OTA_FWUPD present; else record OTA_FWUPD absent; fi
check_absent OPT_UPDATE_DIR "$ROOT/opt/fsq-claw/update"
TLS_COUNT=$(find "$ROOT/etc/fsq-claw" -maxdepth 1 -type f \( -name '*.pem' -o -name '*.crt' -o -name '*.key' \) 2>/dev/null | wc -l)
check_eq TLS_PEM_FILES 0 "$TLS_COUNT"
if [ -f "$ROOT/etc/fsq-claw/gateway.env" ]; then
  GATEWAY_ENV_KEYS=$(awk -F= '/^[A-Z][A-Z0-9_]*=/{printf "%s,",$1}' "$ROOT/etc/fsq-claw/gateway.env")
  record GATEWAY_ENV_KEYS "$GATEWAY_ENV_KEYS"
  GATEWAY_LISTEN=$(awk -F= '$1=="FSQ_GATEWAY_LISTEN"{print $2}' "$ROOT/etc/fsq-claw/gateway.env")
  record GATEWAY_LISTEN "$GATEWAY_LISTEN"
  if [ "$TLS_COUNT" -eq 0 ]; then
    case "$GATEWAY_LISTEN" in
      127.0.0.1:*|"[::1]:"*) record GATEWAY_LISTEN_POLICY loopback ;;
      *) fail_check GATEWAY_LISTEN_POLICY non_loopback_without_tls ;;
    esac
  fi
  LISTEN_STATE=$(awk -F= '$1=="FSQ_GATEWAY_LISTEN_STATE"{print $2}' "$ROOT/etc/fsq-claw/gateway.env")
  check_eq GATEWAY_LISTEN_STATE "/run/claw-agent/gateway-listen" "$LISTEN_STATE"
else
  fail_check GATEWAY_ENV absent
fi
CAMERA_COUNT=$(grep -c 'radxa-camera-8m.dtbo' "$ROOT/boot/extlinux/extlinux.conf" 2>/dev/null || true)
check_eq CAMERA_OVERLAY 1 "$CAMERA_COUNT"
# The NPU is a capability-image option. Old headless images have no NPU
# overlay and no enabled rknpu2 service; capability images must have both.
# Derive the expectation from the overlay so this check cannot silently pass a
# half-enabled image.
NPU_OVERLAY_COUNT=$(grep -c 'fdtoverlays.*rk3568-npu.dtbo' "$ROOT/boot/extlinux/extlinux.conf" 2>/dev/null || true)
NPU_OVERLAY_COUNT="${NPU_OVERLAY_COUNT:-0}"
record NPU_OVERLAY "$NPU_OVERLAY_COUNT"
if [ "$NPU_OVERLAY_COUNT" -gt 0 ]; then
    if [ -L "$ROOT/etc/systemd/system/multi-user.target.wants/rknpu2.service" ]; then
        record NPU_RKNPU2_SERVICE enabled
    else
        fail_check NPU_RKNPU2_SERVICE missing
    fi
else
    check_absent NPU_RKNPU2_SERVICE "$ROOT/etc/systemd/system/rknpu2.service"
fi
# Printing is not part of either image profile. Require its activation links to
# stay absent even when the broader capability profile is enabled.
check_absent PRINTING_CUPS_SERVICE "$ROOT/etc/systemd/system/multi-user.target.wants/cups.service"
check_absent PRINTING_CUPS_SOCKET "$ROOT/etc/systemd/system/sockets.target.wants/cups.socket"
check_absent PRINTING_CUPS_PATH "$ROOT/etc/systemd/system/paths.target.wants/cups.path"
check_absent PRINTING_CUPS_BROWSED "$ROOT/etc/systemd/system/multi-user.target.wants/cups-browsed.service"
# Capability image must also carry the audio user wants; headless images are
# allowed to lack them. Do not infer success from package installation.
if [ "$NPU_OVERLAY_COUNT" -gt 0 ]; then
    for unit in pipewire.socket pipewire-pulse.socket pipewire.service wireplumber.service; do
        label=$(printf 'AUDIO_USER_%s' "$unit" | tr 'a-z.-' 'A-Z__')
        case "$unit" in
            *.socket) wants=sockets.target.wants ;;
            *) wants=default.target.wants ;;
        esac
        if [ -L "$ROOT/etc/systemd/user/$wants/$unit" ]; then
            record "$label" enabled
        else
            fail_check "$label" missing
        fi
    done
fi
# Capability image also enables file sharing and firmware refresh after the
# headless disable pass. Printing remains off. Missing package units are skipped
# by provision/postinst; this verifier requires the core units that exist in B1.
if [ "$NPU_OVERLAY_COUNT" -gt 0 ]; then
    for unit in smbd.service nmbd.service fwupd-refresh.timer; do
        label=$(printf 'SERVICE_%s' "$unit" | tr 'a-z.-' 'A-Z__')
        case "$unit" in
            *.socket) wants=sockets.target.wants ;;
            *.timer) wants=timers.target.wants ;;
            *) wants=multi-user.target.wants ;;
        esac
        if [ -L "$ROOT/etc/systemd/system/$wants/$unit" ]; then
            record "$label" enabled
        else
            fail_check "$label" missing
        fi
    done
    # General capability images use standalone Samba (smbd/nmbd). A leftover
    # samba-ad-dc.service would race for the same ports and is not needed.
    check_absent SERVICE_SAMBA_AD_DC "$ROOT/etc/systemd/system/multi-user.target.wants/samba-ad-dc.service"
    # Debian Samba 4.17.12 smbd/nmbd are Type=notify but do not link
    # libsystemd and never send READY=1; the unit also has no /run/samba.
    # The capability profile adds Type=simple and RuntimeDirectory=samba.
    for unit in smbd.service nmbd.service; do
        dropin="$ROOT/etc/systemd/system/$unit.d/50-activation.conf"
        label=$(printf 'SAMBA_ACTIVATION_%s' "$unit" | tr 'a-z.-' 'A-Z__')
        if [ -f "$dropin" ] && grep -qx 'Type=simple' "$dropin" && grep -qx 'RuntimeDirectory=samba' "$dropin"; then
            record "$label" dropin
        else
            fail_check "$label" missing-or-incomplete
        fi
    done
fi
DEFAULT_TARGET=$(readlink "$ROOT/etc/systemd/system/default.target" 2>/dev/null || true)
check_eq DEFAULT_TARGET "/lib/systemd/system/multi-user.target" "$DEFAULT_TARGET"
check_absent DISPLAY_MANAGER "$ROOT/etc/systemd/system/display-manager.service"
# dnsmasq/upower stay disabled in the general capability profile: dnsmasq
# conflicts with NetworkManager DNS semantics without an AP/DHCP config, and
# there is no battery. Printing also remains disabled in this image profile.
check_absent DNSMASQ_WANTS "$ROOT/etc/systemd/system/multi-user.target.wants/dnsmasq.service"
check_absent UPOWER_WANTS "$ROOT/etc/systemd/system/multi-user.target.wants/upower.service"
PERMIT_COUNT=$(grep -c '^ExecStartPre=.*claw restart-permit.*--data-dir /var/lib/claw-agent/memory' "$ROOT/etc/systemd/system/claw-host.service.d/30-boot-permit.conf" 2>/dev/null || true)
check_eq PERMIT_DROPIN_PATH 1 "$PERMIT_COUNT"
check_absent RESTART_BUDGET "$ROOT/var/lib/claw-agent/memory/control/restart-budget.json"
DATA_ENTRIES=$(find "$ROOT/var/lib/claw-agent/memory" -mindepth 1 -maxdepth 1 2>/dev/null | wc -l)
check_eq DATA_ROOT_LAYOUT 0 "$DATA_ENTRIES"
HOST_EXEC=$(grep -c '^ExecStart=.*claw serve' "$ROOT/etc/systemd/system/claw-host.service" 2>/dev/null || true)
GATEWAY_EXEC=$(grep -c '^ExecStart=.*claw-gateway' "$ROOT/etc/systemd/system/claw-gateway.service" 2>/dev/null || true)
check_eq UNIT_HOST_EXEC 1 "$HOST_EXEC"
check_eq UNIT_GATEWAY_EXEC 1 "$GATEWAY_EXEC"
if command -v qemu-aarch64-static >/dev/null && [ -r /proc/sys/fs/binfmt_misc/qemu-aarch64 ]; then
    chroot "$ROOT" /opt/fsq-claw/bin/claw serve --help >/dev/null 2>&1 || fail_check HOST_HEADLESS_FEATURE missing
fi
check_eq HOST_RUNTIME_DIR "claw-agent" "$(awk -F= '$1=="RuntimeDirectory"{print $2}' "$ROOT/etc/systemd/system/claw-host.service")"
check_eq HOST_RUNTIME_PRESERVE "yes" "$(awk -F= '$1=="RuntimeDirectoryPreserve"{print $2}' "$ROOT/etc/systemd/system/claw-host.service")"
check_eq HOST_RESTART_POLICY "on-failure" "$(awk -F= '$1=="Restart"{print $2}' "$ROOT/etc/systemd/system/claw-host.service")"

if grep -q '^RuntimeDirectory=claw-agent' "$ROOT/etc/systemd/system/claw-gateway.service"; then
  fail_check GATEWAY_RUNTIME_OWNERSHIP shared
else
  record GATEWAY_RUNTIME_OWNERSHIP host_only
fi
if [ -x "$ROOT/usr/local/sbin/fsq-gateway-wait-address" ]; then record GATEWAY_ADDRESS_WAIT executable; else fail_check GATEWAY_ADDRESS_WAIT missing; fi
if [ -x "$ROOT/usr/local/sbin/fsq-lan-gateway-setup" ]; then record LAN_ADDRESS_SETUP executable; else fail_check LAN_ADDRESS_SETUP missing; fi
if [ -L "$ROOT/etc/systemd/system/multi-user.target.wants/fsq-lan-gateway-setup.service" ]; then record LAN_ADDRESS_SETUP enabled; else fail_check LAN_ADDRESS_SETUP disabled; fi
if [ -x "$ROOT/etc/NetworkManager/dispatcher.d/90-fsq-lan-gateway" ]; then record LAN_ADDRESS_DISPATCHER executable; else fail_check LAN_ADDRESS_DISPATCHER missing; fi
if [ -f "$ROOT/etc/systemd/system/fsq-lan-gateway-refresh.service" ] && grep -qx 'ExecStart=/usr/local/sbin/fsq-lan-gateway-setup --refresh' "$ROOT/etc/systemd/system/fsq-lan-gateway-refresh.service"; then
  record LAN_ADDRESS_REFRESH oneshot
else
  fail_check LAN_ADDRESS_REFRESH missing
fi
if [ -L "$ROOT/etc/systemd/system/timers.target.wants/fsq-lan-gateway-refresh.timer" ]; then record LAN_CERT_RENEWAL enabled; else fail_check LAN_CERT_RENEWAL disabled; fi

if [ -x "$ROOT/usr/local/bin/fsq-gateway-tunnel" ]; then record GATEWAY_TUNNEL_HELPER executable; else fail_check GATEWAY_TUNNEL_HELPER missing; fi
check_absent GATEWAY_STALE_LISTEN "$ROOT/run/claw-agent/gateway-listen"
AIC_DROPIN="$ROOT/etc/systemd/system/rsetup-hciattach@ttyS1.service.d/50-aic8800-order.conf"
if [ -f "$AIC_DROPIN" ] && grep -qx 'Wants=rsetup-aic8800-reset@ttyS1.service' "$AIC_DROPIN" && grep -qx 'After=rsetup-aic8800-reset@ttyS1.service' "$AIC_DROPIN"; then
  record AIC8800_RESET_ORDER wants_after
else
  fail_check AIC8800_RESET_ORDER missing
fi
check_absent AIC8800_RESET_REMOVAL "$ROOT/etc/systemd/system/rsetup.service.d/30-remove-aic8800-reset.conf"

REPO_ROOT=${REPO_ROOT:-$(cd "$SCRIPT_DIR/../../.." && pwd)}
# Test assets are injected over SSH for lean images. Either all three are baked
# with matching repo hashes, or none are baked; a partial set is an error.
IMAGE_TEST_COUNT=0
for name in test_fake_socket.py test_api47_seeded.py test_onnx_models.py; do
  [ -f "$ROOT/opt/fsq-claw/tests/$name" ] && IMAGE_TEST_COUNT=$((IMAGE_TEST_COUNT + 1))
done
if [ "$IMAGE_TEST_COUNT" -eq 3 ]; then
  IMAGE_FAKE=$(sha256sum "$ROOT/opt/fsq-claw/tests/test_fake_socket.py" | awk '{print $1}')
  IMAGE_API47=$(sha256sum "$ROOT/opt/fsq-claw/tests/test_api47_seeded.py" | awk '{print $1}')
  IMAGE_ONNX=$(sha256sum "$ROOT/opt/fsq-claw/tests/test_onnx_models.py" | awk '{print $1}')
  REPO_FAKE=$(sha256sum "$REPO_ROOT/integrations/microduck/test_fake_socket.py" 2>/dev/null | awk '{print $1}'); REPO_FAKE=${REPO_FAKE:-missing}
  REPO_API47=$(sha256sum "$REPO_ROOT/integrations/microduck/test_api47_seeded.py" 2>/dev/null | awk '{print $1}'); REPO_API47=${REPO_API47:-missing}
  REPO_ONNX=$(sha256sum "$REPO_ROOT/deploy/radxa-zero3w/tests/test_onnx_models.py" 2>/dev/null | awk '{print $1}'); REPO_ONNX=${REPO_ONNX:-missing}
  check_eq TEST_FAKE_SOCKET_SHA "$REPO_FAKE" "$IMAGE_FAKE"
  check_eq TEST_API47_SHA "$REPO_API47" "$IMAGE_API47"
  check_eq TEST_ONNX_SHA "$REPO_ONNX" "$IMAGE_ONNX"
elif [ "$IMAGE_TEST_COUNT" -eq 0 ] && [ "$IMAGE_VARIANT" = lean ]; then
  record TEST_ASSETS not_baked
else
  fail_check TEST_ASSETS partial
fi
if [ "$FAIL" -eq 0 ]; then
  echo "VERIFY_SECURITY_PASS" >> "$OUT"
else
  echo "VERIFY_SECURITY_FAIL" >> "$OUT"
fi
cat "$OUT"
[ "$FAIL" -eq 0 ]
