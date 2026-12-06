#!/usr/bin/env bash
# Read-only board-side evidence collector for the multi-Wi-Fi/Avahi feature.
# Run it ON the Radxa board (or via ssh).  It does not restart networking and
# does not print Wi-Fi PSKs.  Exit 2 means required evidence tools are absent.
set -u

for cmd in nmcli avahi-resolve avahi-browse ip systemctl; do
    command -v "$cmd" >/dev/null 2>&1 || {
        printf 'NOT_TESTED: missing %s; install the image build with offline avahi-utils\n' "$cmd" >&2
        exit 2
    }
done

name="$(hostname).local"
fail=0
printf 'timestamp=%s\n' "$(date -Is)"
printf 'hostname=%s\n' "$(hostname)"
printf 'target=%s\n' "$name"

printf '\n[NetworkManager]\n'
nmcli -t -f NAME,DEVICE,STATE,ACTIVE connection show || fail=1
printf '\n[IPv4]\n'
ip -4 addr show || fail=1
printf '\n[Routes]\n'
ip route show || fail=1

printf '\n[Avahi resolve]\n'
if avahi-resolve -n "$name"; then
    printf 'PASS: avahi name resolves\n'
else
    printf 'FAIL: avahi name did not resolve\n'
    fail=1
fi

printf '\n[SSH DNS-SD]\n'
if avahi-browse -rt _ssh._tcp; then
    printf 'PASS: _ssh._tcp browse completed\n'
else
    printf 'FAIL: _ssh._tcp browse did not complete\n'
    fail=1
fi

printf '\n[Units]\n'
for unit in NetworkManager avahi-daemon avahi-conflict-check ssh; do
    state=$(systemctl is-active "$unit" 2>/dev/null || true)
    printf '%s=%s\n' "$unit" "$state"
    [ "$state" = active ] || fail=1
done

printf '\n[Recent logs]\n'
journalctl -u NetworkManager -u avahi-daemon -b --no-pager | tail -80 || true

if [ "$fail" -ne 0 ]; then
    printf '\nRESULT=FAIL (see markers above; this is not a pass)\n' >&2
    exit 1
fi
printf '\nRESULT=PASS (board-side snapshot only; repeat on each network scenario)\n'
