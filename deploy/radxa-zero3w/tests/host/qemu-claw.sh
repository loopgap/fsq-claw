#!/usr/bin/env bash
# qemu wrapper for the aarch64 candidate claw binary (host-side contract tests).
set -u
SCRIPT_DIR=$(cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=${REPO_ROOT:-$(cd "$SCRIPT_DIR/../../../.." && pwd)}
BIN=${CLAW_BUNDLE_BIN:-$REPO_ROOT/.tmp/deploy-candidate-22d01d5/bundle/bin/claw}
QEMU=${QEMU:-/usr/bin/qemu-aarch64-static}
exec "$QEMU" -L /usr/aarch64-linux-gnu "$BIN" "$@"
