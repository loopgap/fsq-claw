#!/usr/bin/env bash
# Host-side static/model contract checks for the canonical Wi-Fi profile and Avahi.
# This does NOT touch a radio or a Radxa board.  It proves only the generated
# artifacts and templates; real Wi-Fi/DHCP/mDNS remains a board test.
set -euo pipefail

ROOT=$(cd -- "$(dirname -- "$0")/.." && pwd)
IMAGE="$ROOT/image"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

python3 "$IMAGE/render_networks.py" --input "$IMAGE/networks.example.json" --out "$TMP/profiles"
[ "$(find "$TMP/profiles" -name '*.nmconnection' | wc -l)" -eq 1 ]
grep -q '^id=radxa-test$' "$TMP/profiles/fsq-radxa-test.nmconnection"
grep -q '^ssid=radxa-test$' "$TMP/profiles/fsq-radxa-test.nmconnection"
grep -q '^autoconnect-priority=100$' "$TMP/profiles/fsq-radxa-test.nmconnection"
grep -q '^autoconnect-retries=0$' "$TMP/profiles/fsq-radxa-test.nmconnection"
grep -q '^method=auto$' "$TMP/profiles/fsq-radxa-test.nmconnection"

# Duplicate SSIDs are refused rather than delegated to NetworkManager's
# undocumented tie-breaking.
cat > "$TMP/duplicate.json" <<'JSON'
{"networks": [
  {"name":"a","ssid":"SAME","security":"wpa-psk","psk":"password-123","priority":100},
  {"name":"b","ssid":"SAME","security":"wpa-psk","psk":"password-456","priority":80}
]}
JSON
if python3 "$IMAGE/render_networks.py" --input "$TMP/duplicate.json" --out "$TMP/duplicate-out" >/dev/null 2>&1; then
    echo "duplicate SSID unexpectedly accepted" >&2
    exit 1
fi
[ ! -e "$TMP/duplicate-out/fsq-a.nmconnection" ] || {
    echo "partial profile was left after validation failure" >&2
    exit 1
}

# XML and firstboot contracts.
python3 - "$IMAGE/templates/ssh.service.tmpl" <<'PY'
import sys
import xml.etree.ElementTree as ET
root = ET.parse(sys.argv[1]).getroot()
assert root.findtext("service/type") == "_ssh._tcp"
assert root.findtext("service/port") == "22"
PY
grep -q '^host-name=' "$IMAGE/templates/avahi-daemon.conf.tmpl"
grep -q '^allow-interfaces=' "$IMAGE/templates/avahi-daemon.conf.tmpl"
grep -q '^add_user radxa radxa$' "$IMAGE/firstboot/before.txt"
grep -q '^resize_root$' "$IMAGE/firstboot/before.txt"
grep -q '^regenerate_ssh_hostkey$' "$IMAGE/firstboot/before.txt"
if grep -q '^connect_wi-fi' "$IMAGE/firstboot/before.txt"; then
    echo "firstboot still calls connect_wi-fi" >&2
    exit 1
fi

bash -n "$IMAGE/build.sh"
bash -n "$IMAGE/verify.sh"
sh -n "$IMAGE/packages/fsq-test-image/DEBIAN/postinst"
sh -n "$IMAGE/overlay/usr/local/sbin/fsq-avahi-conflict-check"
python3 -c "compile(open(\"$IMAGE/render_networks.py\", encoding=\"utf-8\").read(), \"render_networks.py\", \"exec\")"
python3 -c "compile(open(\"$ROOT/tests/test_network_render.py\", encoding=\"utf-8\").read(), \"test_network_render.py\", \"exec\")"

echo "network contract checks passed (host/model only; no radio exercised)"
