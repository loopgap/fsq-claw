#!/usr/bin/env bash
# Static verification for a staged Radxa test-image package.
set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "$0")" && pwd)
OUT=""

die() { printf 'verify.sh: %s\n' "$*" >&2; exit 1; }
usage() {
    cat <<'EOF'
Usage: verify.sh --out <staging-dir>

Checks rendered Wi-Fi, Avahi, SSH, firstboot, and .deb contents. It does not
mount an image and does not claim that the image boots or that Wi-Fi works.
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --out) [ "$#" -ge 2 ] || die "--out needs a value"; OUT=$2; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown argument: $1" ;;
    esac
done

[ -n "$OUT" ] || die "--out is required"
[ -d "$OUT" ] || die "staging directory not found: $OUT"
[ -f "$OUT/manifest.json" ] || die "missing manifest: $OUT/manifest.json"

DEB=$(find "$OUT" -maxdepth 1 -type f -name '*.deb' -print -quit)
[ -n "$DEB" ] || die "no .deb found in $OUT"
[ -f "$DEB" ] || die "package not found: $DEB"

NET_DIR="$OUT/overlay/etc/NetworkManager/system-connections"
SSHD="$OUT/overlay/etc/ssh/sshd_config.d/10-test.conf"
CONFIG="$OUT/overlay/opt/fsq-claw/config/config.toml"
GATEWAY_ENV="$OUT/overlay/etc/fsq-claw/gateway.env"
BEFORE="$OUT/overlay/usr/lib/fsq-test-image/before.txt"
POSTINST="$OUT/pkgroot/DEBIAN/postinst"
AVAHI_CONF="$OUT/overlay/usr/lib/fsq-test-image/avahi-daemon.conf"
SSH_SERVICE="$OUT/overlay/etc/avahi/services/ssh.service"
CONFLICT="$OUT/overlay/usr/local/sbin/fsq-avahi-conflict-check"
OFFLINE="$OUT/overlay/usr/lib/fsq-test-image/offline/avahi-utils_0.8-10+deb12u1_arm64.deb"
TOOLS_LIST="$OUT/overlay/usr/lib/fsq-test-image/tools.list"
SERVICE_PROFILE="$OUT/overlay/usr/lib/fsq-test-image/service-profile.env"
DISABLE_LIST="$OUT/overlay/usr/lib/fsq-test-image/disable-units.txt"
UNMASK_LIST="$OUT/overlay/usr/lib/fsq-test-image/unmask-units.txt"
DISABLE_SERVICES_LIST="$OUT/overlay/usr/lib/fsq-test-image/disable-services.txt"
DISABLE_USER_SERVICES_LIST="$OUT/overlay/usr/lib/fsq-test-image/disable-user-services.txt"
PROVISION_ENV="$OUT/overlay/usr/lib/fsq-test-image/provision.env"

for f in "$SSHD" "$CONFIG" "$GATEWAY_ENV" "$BEFORE" "$POSTINST" "$AVAHI_CONF" "$SSH_SERVICE" "$CONFLICT" "$OFFLINE" "$TOOLS_LIST" "$SERVICE_PROFILE" "$DISABLE_LIST" "$UNMASK_LIST" "$DISABLE_SERVICES_LIST" "$DISABLE_USER_SERVICES_LIST" "$PROVISION_ENV"; do
    [ -f "$f" ] || die "missing rendered file: $f"
done

# Keep the unit files, optional Microduck drop-in and gateway config aligned
# with one checked-in test-image contract. This does not claim HIL or production safety.
profile_value() {
    key=$1
    value=$(sed -n "s/^${key}=//p" "$SERVICE_PROFILE")
    [ "$(printf '%s\n' "$value" | wc -l | tr -d ' ')" = 1 ] ||
        die "service profile key is missing or duplicated: $key"
    printf '%s' "$value"
}
PROFILE_ID=$(profile_value SERVICE_PROFILE_ID)
[ "$PROFILE_ID" = radxa-zero3w-test ] || die "unsupported service profile: $PROFILE_ID"
[ "$(profile_value SERVICE_PROFILE_KIND)" = test-only ] || die "service profile must be test-only"
SLICE_MEMORY=$(profile_value CLAW_SLICE_MEMORY_MAX)
ROBOTD_MEMORY=$(profile_value ROBOTD_MEMORY_MAX)
HOST_SOCKET=$(profile_value CLAW_HOST_SOCKET)
ROBOTD_SOCKET=$(profile_value ROBOTD_OPERATOR_SOCKET)
ROBOTD_AGENT_SOCKET=$(profile_value ROBOTD_AGENT_SOCKET)
DROPIN_RELATIVE=$(profile_value MICRODUCK_DROPIN)
WAIT_ROBOTD_SOCKET=$(profile_value MICRODUCK_WAIT_SOCKET)
WAIT_GATEWAY_SOCKET=$(profile_value GATEWAY_WAIT_SOCKET)
grep -qx "MemoryMax=$SLICE_MEMORY" "$OUT/overlay/etc/systemd/system/claw-agent.slice" ||
    die "claw-agent.slice MemoryMax disagrees with service profile"
grep -qx "MemoryMax=$ROBOTD_MEMORY" "$OUT/overlay/etc/systemd/system/robotd.service" ||
    die "robotd.service MemoryMax disagrees with service profile"
grep -qx "FSQ_GATEWAY_SOCKET=$HOST_SOCKET" "$GATEWAY_ENV" ||
    die "gateway socket disagrees with service profile"
grep -q "ExecStartPre=.*$WAIT_GATEWAY_SOCKET" "$OUT/overlay/etc/systemd/system/claw-gateway.service" ||
    die "gateway service does not wait for its host socket"
if grep -q '"robotd_required": 1' "$OUT/manifest.json"; then
    DROPIN="$OUT/overlay/etc/systemd/system/$DROPIN_RELATIVE"
    [ -f "$DROPIN" ] || die "missing Microduck service drop-in"
    grep -qx "Requires=$(profile_value MICRODUCK_REQUIRES)" "$DROPIN" ||
        die "Microduck drop-in Requires disagrees with service profile"
    grep -qx "After=$(profile_value MICRODUCK_AFTER)" "$DROPIN" ||
        die "Microduck drop-in After disagrees with service profile"
    grep -q -- "--microduck-socket $ROBOTD_SOCKET" "$DROPIN" ||
        die "Microduck operator socket disagrees with service profile"
    grep -q "ExecStartPre=.*$WAIT_ROBOTD_SOCKET" "$DROPIN" ||
        die "Microduck drop-in does not wait for robotd socket"
    grep -q -- "--agent-socket $ROBOTD_AGENT_SOCKET" "$OUT/overlay/etc/systemd/system/robotd.service" ||
        die "robotd agent socket disagrees with service profile"
fi
SERVICE_PROFILE_SHA=$(sha256sum "$SERVICE_PROFILE" | awk '{print $1}')
grep -q "\"service_profile_sha256\": \"$SERVICE_PROFILE_SHA\"" "$OUT/manifest.json" ||
    die "manifest service profile hash mismatch"

# The service policy must never mask the connectivity/Claw/Microduck path.
for unit in NetworkManager.service wpa_supplicant.service avahi-daemon.service \
            avahi-conflict-check.service ssh.service claw-host.service \
            claw-gateway.service robotd.service wifi-country.service \
            rsetup-hciattach@ttyS1.service zramswap.service rsetup.service fstrim.timer; do
    if grep -Fxq "$unit" "$DISABLE_LIST"; then
        die "service policy masks required unit: $unit"
    fi
done
for unit in accounts-daemon.service drkonqi-coredump-processor@.service; do
    grep -Fxq "$unit" "$DISABLE_LIST" || die "strict-safe mask is missing: $unit"
done
grep -q 'rsetup-hciattach@ttyS1.service' "$POSTINST" ||
    die "postinst does not independently enable rsetup-hciattach@ttyS1"
grep -q 'disable-services.txt' "$POSTINST" ||
    die "postinst does not consume disable-services.txt"
grep -q 'disable-user-services.txt' "$POSTINST" ||
    die "postinst does not consume disable-user-services.txt"
for unit in NetworkManager.service wpa_supplicant.service avahi-daemon.service \
            avahi-conflict-check.service ssh.service claw-host.service \
            claw-gateway.service robotd.service wifi-country.service \
            rsetup-hciattach@ttyS1.service zramswap.service; do
    if grep -Fxq "$unit" "$DISABLE_SERVICES_LIST"; then
        die "disable-services policy contains required unit: $unit"
    fi
done
grep -Fxq fwupd.service "$DISABLE_SERVICES_LIST" ||
    die "disable-services policy is missing fwupd.service"
grep -Fxq fwupd-refresh.timer "$DISABLE_SERVICES_LIST" ||
    die "disable-services policy is missing fwupd-refresh.timer"
for unit in cups.service cups.socket cups.path cups-browsed.service; do
    grep -Fxq "$unit" "$DISABLE_SERVICES_LIST" || die "printing policy is missing $unit"
done
for unit in cups.service cups.socket cups.path smbd.service nmbd.service \
            samba-ad-dc.service bluetooth.service udisks2.service dnsmasq.service \
            rkaiq_3A.service rknpu2.service fwupd-refresh.timer man-db.timer \
            e2scrub_all.timer; do
    if grep -Fxq "$unit" "$DISABLE_LIST"; then
        die "conditional unit must not be masked without board evidence: $unit"
    fi
done
grep -q 'disable-units.txt' "$POSTINST" || die "postinst does not consume disable-units.txt"
grep -q 'unmask-units.txt' "$POSTINST" || die "postinst does not consume unmask-units.txt"
for unit in cups.service smbd.service bluetooth.service udisks2.service dnsmasq.service \
            rkaiq_3A.service rknpu2.service fwupd-refresh.timer man-db.timer e2scrub_all.timer; do
    grep -Fxq "$unit" "$UNMASK_LIST" || die "migration list is missing conditional unit: $unit"
done
DISABLE_SHA=$(sha256sum "$DISABLE_LIST" | awk '{print $1}')
UNMASK_SHA=$(sha256sum "$UNMASK_LIST" | awk '{print $1}')
grep -q "\"disable_units_sha256\": \"$DISABLE_SHA\"" "$OUT/manifest.json" || die "manifest disable_units_sha256 mismatch"
grep -q "\"unmask_units_sha256\": \"$UNMASK_SHA\"" "$OUT/manifest.json" || die "manifest unmask_units_sha256 mismatch"
CAPABILITY_FLAG=$(sed -n -e 's/^CAPABILITY_ENABLED=//p' "$PROVISION_ENV" | head -n 1)
if [ -n "$CAPABILITY_FLAG" ]; then
    grep -q "\"capability_enabled\": $CAPABILITY_FLAG" "$OUT/manifest.json" || die "manifest capability_enabled mismatch"
fi
if [ "$CAPABILITY_FLAG" = "1" ]; then
    # build.sh only stages the postinst; the drop-in itself is written when the
    # package is applied. Verify the executable postinst carries the same fix.
    grep -q '50-activation.conf' "$POSTINST" || die "postinst does not create the Samba activation drop-in"
    grep -qx 'Type=simple' "$POSTINST" || die "Samba activation drop-in must force Type=simple"
    grep -qx 'RuntimeDirectory=samba' "$POSTINST" || die "Samba activation drop-in must create /run/samba"
    grep -Eq '^[[:space:]]*for unit in smbd.service nmbd.service fwupd-refresh.timer; do$' "$POSTINST" ||
        die "capability postinst must enable Samba and fwupd without printing"
fi
[ -d "$NET_DIR" ] || die "missing NetworkManager profile directory"
[ "$(stat -c '%a' "$CONFIG")" = "600" ] || die "config.toml must be 0600"
[ "$(stat -c '%a' "$GATEWAY_ENV")" = "600" ] || die "gateway.env must be 0600"
[ -x "$CONFLICT" ] || die "Avahi conflict check must be executable"
[ -x "$OUT/overlay/usr/bin/avahi-resolve" ] || die "avahi-resolve must be executable"

NETWORK_COUNT=$(find "$NET_DIR" -maxdepth 1 -type f -name '*.nmconnection' | wc -l | tr -d ' ')
[ "$NETWORK_COUNT" -gt 0 ] || die "no NetworkManager profiles were rendered"
grep -q "\"network_count\": $NETWORK_COUNT" "$OUT/manifest.json" || die "manifest network_count does not match rendered profiles"

for net in "$NET_DIR"/*.nmconnection; do
    [ -f "$net" ] || continue
    [ "$(stat -c '%a' "$net")" = "600" ] || die "profile must be 0600: $net"
    grep -q '^id=.' "$net" || die "profile has no connection id: $net"
    grep -q '^uuid=.' "$net" || die "profile has no UUID: $net"
    grep -q '^ssid=.' "$net" || die "profile has no SSID: $net"
    grep -q '^psk=.' "$net" || die "profile has no PSK: $net"
    grep -q '^autoconnect=true$\|^autoconnect=false$' "$net" || die "profile has no autoconnect: $net"
    grep -q '^autoconnect-priority=[0-9][0-9]*$' "$net" || die "profile has no autoconnect priority: $net"
    grep -q '^method=auto$' "$net" || die "profile has no IPv4 automatic method: $net"
done

# Duplicate IDs, UUIDs, or SSIDs are ambiguous for NetworkManager; refuse them.
for field in id uuid ssid; do
    duplicates=$(for net in "$NET_DIR"/*.nmconnection; do
        [ -f "$net" ] || continue
        sed -n "s/^$field=//p" "$net"
    done | sort | uniq -d)
    [ -z "$duplicates" ] || die "duplicate $field values in profiles: $duplicates"
done

grep -q '^PasswordAuthentication yes$' "$SSHD" || die "SSH password authentication must be enabled"
grep -q '^PubkeyAuthentication no$' "$SSHD" || die "SSH public-key authentication must be disabled"
if [ -e "$OUT/overlay/home/radxa/.ssh/authorized_keys" ]; then
    die "authorized_keys must not be shipped in a password-only image"
fi
grep -q '^PermitRootLogin no$' "$SSHD" || die "root login must be disabled"
grep -q '^FSQ_GATEWAY_SOCKET=' "$GATEWAY_ENV" || die "gateway socket missing"
grep -q '^FSQ_GATEWAY_TOKEN=' "$GATEWAY_ENV" || die "gateway token missing"

HOST_NAME=$(sed -n 's/.*"hostname": "\([^"]*\)".*/\1/p' "$OUT/manifest.json")
AVAHI_IF=$(sed -n 's/.*"avahi_interfaces": "\([^"]*\)".*/\1/p' "$OUT/manifest.json")
[ -n "$HOST_NAME" ] || die "manifest has no hostname"
[ -n "$AVAHI_IF" ] || die "manifest has no Avahi interface list"
grep -q "^host-name=$HOST_NAME$" "$AVAHI_CONF" || die "Avahi host-name does not match manifest"
grep -q "^allow-interfaces=$AVAHI_IF$" "$AVAHI_CONF" || die "Avahi interface list does not match manifest"
grep -q '<type>_ssh._tcp</type>' "$SSH_SERVICE" || die "SSH DNS-SD type missing"
grep -q '<port>22</port>' "$SSH_SERVICE" || die "SSH DNS-SD port missing"
grep -q '^ExecStart=/usr/local/sbin/fsq-avahi-conflict-check$' \
    "$OUT/overlay/etc/systemd/system/avahi-conflict-check.service" || die "Avahi conflict unit is not wired"

grep -q '^add_user radxa radxa$' "$BEFORE" || die "firstboot no longer retains Radxa account creation"
grep -q '^resize_root$' "$BEFORE" || die "firstboot no longer retains rootfs resize"
grep -q '^regenerate_ssh_hostkey$' "$BEFORE" || die "firstboot no longer retains SSH host-key generation"
if grep -q '^connect_wi-fi' "$BEFORE"; then
    die "firstboot must not call connect_wi-fi when profiles are baked"
fi

WIFI_UNIT="$OUT/overlay/etc/systemd/system/wifi-country.service"
[ -f "$WIFI_UNIT" ] || die "missing wifi-country service"
grep -q '^ExecStart=/usr/sbin/iw reg set ' "$WIFI_UNIT" || die "wifi-country has no iw command"

# No unresolved template placeholders in rendered files.
if grep -R -n '[$][{][A-Za-z_][A-Za-z0-9_]*[}]' "$OUT/overlay/etc" "$OUT/overlay/opt/fsq-claw/config" 2>/dev/null; then
    die "unresolved template placeholder in rendered overlay"
fi

bash -n "$SCRIPT_DIR/build.sh"
bash -n "$SCRIPT_DIR/verify.sh"
bash -n "$SCRIPT_DIR/apply-image.sh"
bash -n "$SCRIPT_DIR/pack-image.sh"
bash -n "$SCRIPT_DIR/install-tools.sh"
bash -n "$SCRIPT_DIR/../wsl/check-host.sh"
bash -n "$SCRIPT_DIR/../wsl/setup-host.sh"
sh -n "$POSTINST"
sh -n "$CONFLICT"
sh -n "$SCRIPT_DIR/../tests/preflight-dependencies.sh"
python3 -c "compile(open('$SCRIPT_DIR/render_networks.py', encoding='utf-8').read(), 'render_networks.py', 'exec')"
python3 -c "compile(open('$SCRIPT_DIR/provision_image.py', encoding='utf-8').read(), 'provision_image.py', 'exec')"

if command -v shellcheck >/dev/null; then
    shellcheck -x "$SCRIPT_DIR/build.sh" "$SCRIPT_DIR/verify.sh" \
        "$SCRIPT_DIR/apply-image.sh" "$SCRIPT_DIR/pack-image.sh" "$SCRIPT_DIR/install-tools.sh" \
        "$SCRIPT_DIR/../wsl/check-host.sh" "$SCRIPT_DIR/../wsl/setup-host.sh"
    shellcheck -s sh "$POSTINST" "$CONFLICT" "$SCRIPT_DIR/../tests/preflight-dependencies.sh"
else
    printf 'verify.sh: WARN: shellcheck not installed; static shell checks limited to bash/sh -n\n' >&2
fi

grep -q 'disable NetworkManager-wait-online.service' "$POSTINST" || die "postinst must disable NetworkManager-wait-online"
for unit in gdm3.service lightdm.service sddm.service apt-daily.timer apt-daily-upgrade.timer unattended-upgrades.service; do
    if [ -L "$OUT/overlay/etc/systemd/system/$unit" ] && [ "$(readlink "$OUT/overlay/etc/systemd/system/$unit")" = /dev/null ]; then
        die "only the two strict-safe units may be masked: $unit"
    fi
done
if grep -q 'systemctl start' "$POSTINST"; then
    die "postinst must not start services"
fi
if grep -q 'systemctl enable' "$POSTINST"; then
    printf 'verify.sh: WARN: postinst uses non-root-aware systemctl enable; expected --root=/\n' >&2
fi

if command -v file >/dev/null; then
    CLAW_FILE=$(file "$OUT/overlay/opt/fsq-claw/bin/claw")
    case "$CLAW_FILE" in *"ARM aarch64"*) ;; *) die "claw is not an aarch64 binary" ;; esac
    GATEWAY_FILE=$(file "$OUT/overlay/opt/fsq-claw/bin/claw-gateway")
    case "$GATEWAY_FILE" in *"ARM aarch64"*) ;; *) die "claw-gateway is not an aarch64 binary" ;; esac
    if grep -q '"robotd_required": 1' "$OUT/manifest.json"; then
        ROBOTD_FILE=$(file "$OUT/overlay/opt/fsq-claw/bin/robotd")
        case "$ROBOTD_FILE" in *"ARM aarch64"*) ;; *) die "robotd is not an aarch64 binary" ;; esac
        [ -f "$OUT/overlay/etc/systemd/system/claw-host.service.d/20-microduck.conf" ] || die "missing Microduck drop-in"
    fi
fi
if command -v readelf >/dev/null; then
    CLAW_DYNAMIC=$(readelf -d "$OUT/overlay/opt/fsq-claw/bin/claw")
    case "$CLAW_DYNAMIC" in *RUNPATH*) ;; *) die "claw has no RUNPATH" ;; esac
fi

CONTENTS=$(mktemp)
trap 'rm -f "$CONTENTS"' EXIT
dpkg-deb --info "$DEB" >/dev/null
dpkg-deb --contents "$DEB" > "$CONTENTS"
grep -q './opt/fsq-claw/bin/claw' "$CONTENTS" || die "package is missing claw"
grep -q './etc/ssh/sshd_config.d/10-test.conf' "$CONTENTS" || die "package is missing sshd config"
grep -q './usr/lib/fsq-test-image/avahi-daemon.conf' "$CONTENTS" || die "package is missing staged Avahi config"
grep -q './etc/avahi/services/ssh.service' "$CONTENTS" || die "package is missing SSH DNS-SD declaration"
grep -q 'install -m 0644 /usr/lib/fsq-test-image/avahi-daemon.conf /etc/avahi/avahi-daemon.conf' "$POSTINST" || die "postinst does not install the staged Avahi config"
grep -q './usr/local/sbin/fsq-avahi-conflict-check' "$CONTENTS" || die "package is missing conflict check"
grep -q './usr/bin/avahi-resolve' "$CONTENTS" || die "package is missing extracted avahi-resolve"
grep -q './usr/lib/fsq-test-image/offline/avahi-utils_0.8-10+deb12u1_arm64.deb' "$CONTENTS" || die "package is missing offline avahi-utils"
grep -q './usr/lib/fsq-test-image/before.txt' "$CONTENTS" || die "package is missing firstboot before.txt"
grep -q './usr/lib/fsq-test-image/tools.list' "$CONTENTS" || die "package is missing debug toolbox manifest"
grep -q './usr/lib/fsq-test-image/service-profile.env' "$CONTENTS" || die "package is missing service profile manifest"
grep -q './opt/fsq-claw/tests/test_fake_socket.py' "$CONTENTS" || die "package is missing Microduck fake-socket test"
grep -q './opt/fsq-claw/tests/test_api47_seeded.py' "$CONTENTS" || die "package is missing Microduck API 47 test"
grep -q './opt/fsq-claw/tests/real-board-network.sh' "$CONTENTS" || die "package is missing board network test"
[ -x "$OUT/overlay/opt/fsq-claw/tests/real-board-network.sh" ] || die "board network test is not executable"
grep -q '^FSQ_RESOURCE_PROFILE=diagnostic$\|^FSQ_RESOURCE_PROFILE=full$\|^FSQ_RESOURCE_PROFILE=restricted$' "$GATEWAY_ENV" ||
    die "gateway.env has an unsupported FSQ_RESOURCE_PROFILE"
BOOT_PERMIT="$OUT/overlay/etc/systemd/system/claw-host.service.d/30-boot-permit.conf"
[ -f "$BOOT_PERMIT" ] || die "missing cold-boot restart-permit drop-in"
grep -q 'restart-permit --data-dir /var/lib/claw-agent/memory' "$BOOT_PERMIT" ||
    die "cold-boot restart-permit drop-in is not wired to the state directory"
RESET_TOLERATE="$OUT/overlay/etc/systemd/system/rsetup-aic8800-reset@ttyS1.service.d/40-tolerate.conf"
[ -f "$RESET_TOLERATE" ] || die "missing AIC8800 reset tolerance drop-in"
grep -q '^SuccessExitStatus=2$' "$RESET_TOLERATE" || die "AIC8800 reset tolerance is not configured"
[ -f "$OUT/overlay/etc/systemd/system/rsetup.service.d/30-remove-aic8800-reset.conf" ] ||
    die "missing rsetup reset cleanup drop-in"
grep -q './opt/fsq-claw/tests/preflight-dependencies.sh' "$CONTENTS" || die "package is missing dependency preflight"
[ -x "$OUT/overlay/opt/fsq-claw/tests/preflight-dependencies.sh" ] || die "dependency preflight is not executable"
grep -q './opt/fsq-claw/tests/test_onnx_models.py' "$CONTENTS" || die "package is missing ONNX model smoke test"
[ -x "$OUT/overlay/opt/fsq-claw/tests/test_onnx_models.py" ] || die "ONNX model smoke test is not executable"
for model in pickup_detector.onnx pet_detect.onnx; do
    grep -q "./opt/fsq-claw/models/$model" "$CONTENTS" || die "package is missing ONNX model: $model"
done
grep -q './opt/fsq-claw/tests/fixtures/pickup_windows.json' "$CONTENTS" ||
    die "package is missing pickup fixture"
grep -q './usr/local/lib/python3.11/dist-packages/onnxruntime/capi/libonnxruntime.so.1.32.0' "$CONTENTS" ||
    die "package is missing ONNX Runtime shared library"
[ -f "$OUT/overlay/usr/local/lib/python3.11/dist-packages/onnxruntime/capi/libonnxruntime.so.1.32.0" ] ||
    die "staged ONNX Runtime shared library is missing"
python3 -c "compile(open('$SCRIPT_DIR/../tests/test_onnx_models.py', encoding='utf-8').read(), 'test_onnx_models.py', 'exec')"
for forbidden in gcc g++ make cargo rustc build-essential; do
    if grep -Eq "^${forbidden}([[:space:]]|$)" "$TOOLS_LIST"; then
        die "compiler/toolchain package listed in tools.list: $forbidden"
    fi
done
for required in gdb tcpdump strace iperf3 sqlite3; do
    grep -Eq "^${required}([[:space:]]|$)" "$TOOLS_LIST" || die "debug toolbox missing $required"
done
for net in "$NET_DIR"/*.nmconnection; do
    [ -f "$net" ] || continue
    grep -q "./etc/NetworkManager/system-connections/$(basename "$net")" "$CONTENTS" || die "package is missing profile: $net"
done
if grep -q '"robotd_required": 1' "$OUT/manifest.json"; then
    grep -q './opt/fsq-claw/bin/robotd' "$CONTENTS" || die "package is missing robotd"
    grep -q './etc/systemd/system/robotd.service' "$CONTENTS" || die "package is missing robotd.service"
fi

printf 'verify.sh: static checks passed\n'
printf 'package: %s\n' "$DEB"
