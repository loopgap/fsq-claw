#!/usr/bin/env bash
set -euo pipefail

if [ "$(id -u)" -eq 0 ]; then
    SUDO=()
else
    SUDO=(sudo)
fi

"${SUDO[@]}" apt-get update
"${SUDO[@]}" apt-get install -y --no-install-recommends \
    git curl ca-certificates xz-utils \
    kpartx multipath-tools util-linux parted gdisk dosfstools e2fsprogs \
    systemd-container qemu-user-static binfmt-support \
    dpkg-dev gettext-base shellcheck rsync python3 python3-venv jq

if command -v systemctl >/dev/null && [ -d /run/systemd/system ]; then
    "${SUDO[@]}" systemctl restart systemd-binfmt || true
fi
if command -v update-binfmts >/dev/null; then
    "${SUDO[@]}" update-binfmts --enable qemu-aarch64 || true
fi

if [ -e /proc/sys/fs/binfmt_misc/qemu-aarch64 ]; then
    printf 'setup-host.sh: qemu-aarch64 binfmt registered\n'
else
    printf 'setup-host.sh: WARN: qemu-aarch64 binfmt is not registered; run check-host.sh and inspect systemd-binfmt\n' >&2
fi

printf 'setup-host.sh: host packages installed; RSDK is still a pinned external clone\n'
