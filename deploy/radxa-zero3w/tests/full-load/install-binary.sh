#!/usr/bin/env bash
# Install a cross-built claw host binary pair on the Radxa test board.
#
# Contract:
#   * both files must be AArch64 executables;
#   * the current binaries are copied to a timestamped rollback directory first;
#   * a restart that leaves the host or the gateway inactive restores the
#     previous binaries and restarts again, then exits non-zero;
#   * the script prints the sha256 of every installed and backed-up file so the
#     evidence record can bind exactly what ran.
#
# Usage (as root on the board):
#   install-binary.sh --bin-dir /tmp/claw-new [--prefix /opt/fsq-claw]
#                     [--rollback-root /var/lib/claw-agent/rollback]
#
# Exit codes: 0 installed and verified, 1 verification/restart failed (rolled
# back), 2 usage or input error.
set -euo pipefail

bin_dir=
prefix=/opt/fsq-claw
rollback_root=/var/lib/claw-agent/rollback

usage() {
    sed -n '2,20p' "$0"
    exit 2
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --bin-dir) bin_dir=${2:-}; shift 2 ;;
        --prefix) prefix=${2:-}; shift 2 ;;
        --rollback-root) rollback_root=${2:-}; shift 2 ;;
        -h|--help) usage ;;
        *) printf 'unknown argument: %s\n' "$1" >&2; exit 2 ;;
    esac
done

[ -n "$bin_dir" ] || { echo '--bin-dir is required' >&2; exit 2; }
[ "$(id -u)" -eq 0 ] || { echo 'must run as root' >&2; exit 2; }
for name in claw claw-gateway; do
    [ -f "$bin_dir/$name" ] || { printf 'missing %s in %s\n' "$name" "$bin_dir" >&2; exit 2; }
    readelf -h "$bin_dir/$name" | grep -q 'Machine:.*AArch64' || {
        printf '%s is not an AArch64 executable\n' "$name" >&2; exit 2;
    }
done

stamp=$(date +%Y%m%d-%H%M%S)
rollback_dir=$rollback_root/$stamp
mkdir -p "$rollback_dir"
for name in claw claw-gateway; do
    cp -p "$prefix/bin/$name" "$rollback_dir/$name"
done
{
    printf 'rollback_dir=%s\n' "$rollback_dir"
    printf 'previous_claw_sha256=%s\n' "$(sha256sum "$prefix/bin/claw" | cut -d' ' -f1)"
    printf 'previous_gateway_sha256=%s\n' "$(sha256sum "$prefix/bin/claw-gateway" | cut -d' ' -f1)"
    printf 'new_claw_sha256=%s\n' "$(sha256sum "$bin_dir/claw" | cut -d' ' -f1)"
    printf 'new_gateway_sha256=%s\n' "$(sha256sum "$bin_dir/claw-gateway" | cut -d' ' -f1)"
} | tee "$rollback_dir/record.txt"

install -m 755 "$bin_dir/claw" "$prefix/bin/claw"
install -m 755 "$bin_dir/claw-gateway" "$prefix/bin/claw-gateway"
"$prefix/bin/claw" --version

restart_units() {
    systemctl restart claw-host.service
    systemctl restart claw-gateway.service
}

rollback() {
    echo 'install failed verification: restoring previous binaries' >&2
    install -m 755 "$rollback_dir/claw" "$prefix/bin/claw"
    install -m 755 "$rollback_dir/claw-gateway" "$prefix/bin/claw-gateway"
    systemctl restart claw-host.service || true
    systemctl restart claw-gateway.service || true
}

if ! restart_units; then
    rollback
    exit 1
fi

sleep 3
failed=0
for unit in claw-host.service claw-gateway.service; do
    state=$(systemctl is-active "$unit" || true)
    printf '%s=%s\n' "$unit" "$state"
    [ "$state" = active ] || failed=1
done
if [ "$failed" -ne 0 ]; then
    rollback
    exit 1
fi

echo 'INSTALL_OK'
