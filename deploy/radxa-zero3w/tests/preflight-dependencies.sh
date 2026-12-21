#!/bin/sh
# Read-only dependency preflight for the Claw host, gateway and Microduck robotd.
# Run on the board before HIL or after a service-policy change.
set -eu

fail() { printf 'dependency preflight FAIL: %s\n' "$*" >&2; exit 1; }
note() { printf 'dependency preflight: %s\n' "$*"; }

[ "$(id -u)" -eq 0 ] || fail "run as root"

for cmd in ldd getent systemctl python3 dpkg-query runuser timeout; do
    command -v "$cmd" >/dev/null 2>&1 || fail "missing command: $cmd"
done
for cmd in git gdb strace sqlite3 curl jq iperf3 tcpdump rsync; do
    command -v "$cmd" >/dev/null 2>&1 || fail "missing development tool: $cmd"
done
[ -s /etc/ssl/certs/ca-certificates.crt ] || fail "missing CA bundle"
# shellcheck disable=SC2013  # tools.list has one package name per line
for pkg in $(awk '!/^#/ && NF { print $1 }' /usr/lib/fsq-test-image/tools.list); do
    dpkg-query -W -f='${Status}' "$pkg" 2>/dev/null |
        grep -qx 'install ok installed' || fail "toolbox package not installed: $pkg"
done
note "toolbox packages and base tools ok"

for bin in /opt/fsq-claw/bin/claw /opt/fsq-claw/bin/claw-gateway /opt/fsq-claw/bin/robotd; do
    [ -x "$bin" ] || fail "missing executable: $bin"
    if ldd "$bin" 2>&1 | grep -q 'not found'; then
        fail "unresolved shared library: $bin"
    fi
done
note "binary linkage ok"

getent passwd claw >/dev/null || fail "missing user: claw"
getent passwd radxa >/dev/null || fail "missing user: radxa"
getent group robot >/dev/null || fail "missing group: robot"
id -nG claw | tr ' ' '\n' | grep -qx robot || fail "claw is not in robot group"

[ -r /opt/fsq-claw/config/config.toml ] || fail "missing config.toml"
[ -r /etc/fsq-claw/gateway.env ] || fail "missing gateway.env"
runuser -u claw -- test -r /opt/fsq-claw/config/config.toml ||
    fail "claw cannot read config.toml"
runuser -u claw -- test -r /etc/fsq-claw/gateway.env ||
    fail "claw cannot read gateway.env"
[ -r /etc/systemd/system/robotd.service ] || fail "missing robotd.service"
grep -q '^Environment=ORT_DYLIB_PATH=/usr/local/lib/python3.11/dist-packages/onnxruntime/capi/libonnxruntime.so.1.32.0$' \
    /etc/systemd/system/robotd.service || fail "robotd has no ONNX runtime path"
[ -f /usr/local/lib/python3.11/dist-packages/onnxruntime/capi/libonnxruntime.so.1.32.0 ] ||
    fail "missing ONNX Runtime shared library"
[ -r /etc/systemd/system/claw-host.service ] || fail "missing claw-host.service"
[ -r /etc/systemd/system/claw-gateway.service ] || fail "missing claw-gateway.service"
[ -r /etc/systemd/system/claw-host.service.d/20-microduck.conf ] ||
    fail "missing Microduck claw-host drop-in"
grep -q -- '--microduck-socket' /etc/systemd/system/claw-host.service.d/20-microduck.conf ||
    fail "Microduck socket is not wired into claw-host"
grep -q '^Requires=robotd.service$' /etc/systemd/system/claw-host.service.d/20-microduck.conf ||
    fail "claw-host does not require robotd"
grep -q 'ExecStartPre=.*robotd.sock' /etc/systemd/system/claw-host.service.d/20-microduck.conf ||
    fail "claw-host does not wait for robotd.sock"
grep -q 'ExecStartPre=.*claw-agent/runtime.sock' /etc/systemd/system/claw-gateway.service ||
    fail "claw-gateway does not wait for the host socket"
for dir in /var/lib/claw-agent /var/lib/claw-agent/memory \
           /var/lib/claw-agent/logs /var/lib/claw-agent/tmp; do
    [ -d "$dir" ] || fail "missing claw state directory: $dir"
    [ "$(stat -c '%U:%G %a' "$dir")" = "claw:claw 700" ] ||
        fail "bad claw directory ownership/mode: $dir"
    runuser -u claw -- test -w "$dir" ||
        fail "claw cannot write state directory: $dir"
done
if [ -d /opt/fsq-claw/tests ]; then
    for script in test_fake_socket.py test_api47_seeded.py real-board-network.sh \
                  test_onnx_models.py; do
        [ -r "/opt/fsq-claw/tests/$script" ] || fail "missing board test: $script"
    done
    [ -r /opt/fsq-claw/tests/fixtures/pickup_windows.json ] ||
        fail "missing pickup fixture"
else
    note "tests not baked (lean image); injected over SSH"
fi
for model in pickup_detector.onnx pet_detect.onnx; do
    [ -r "/opt/fsq-claw/models/$model" ] || fail "missing ONNX model: $model"
done
python3 -B -c 'import onnxruntime as ort; assert tuple(map(int, ort.__version__.split(".")[:2])) >= (1, 23)' ||
    fail "onnxruntime missing or below 1.23"
python3 -B -c 'import numpy, json, onnxruntime as ort' ||
    fail "onnxruntime/numpy import failed"
note "ONNX runtime and models ok"
grep -q '^FSQ_GATEWAY_PRINCIPAL=operator$' /etc/fsq-claw/gateway.env ||
    fail "gateway principal does not match claw-host --principal"
grep -q '^FSQ_GATEWAY_SOCKET=/run/claw-agent/runtime.sock$' /etc/fsq-claw/gateway.env ||
    fail "gateway socket does not match claw-host socket"
if grep -q '^api_key = "replace-with-test-api-key"$' /opt/fsq-claw/config/config.toml; then
    note "WARN: placeholder API key; real provider call remains unverified"
fi
note "files/users/group ok"

for unit in NetworkManager.service wpa_supplicant.service avahi-daemon.service \
            avahi-conflict-check.service ssh.service claw-host.service \
            claw-gateway.service robotd.service wifi-country.service; do
    state=$(systemctl is-enabled "$unit" 2>/dev/null || true)
    [ "$state" = "enabled" ] || fail "required unit $unit is $state"
done
for unit in accounts-daemon.service drkonqi-coredump-processor@.service; do
    state=$(systemctl is-enabled "$unit" 2>/dev/null || true)
    [ "$state" = "masked" ] || fail "strict-safe unit $unit is $state"
done
for unit in cups.service smbd.service bluetooth.service udisks2.service \
            dnsmasq.service rkaiq_3A.service rknpu2.service; do
    state=$(systemctl is-enabled "$unit" 2>/dev/null || true)
    [ "$state" != "masked" ] || fail "conditional unit $unit was masked"
done
note "service state ok"

python3 -B -c 'import json, socket, subprocess, sys, time' ||
    fail "python3 standard library incomplete"

note "PASS"
