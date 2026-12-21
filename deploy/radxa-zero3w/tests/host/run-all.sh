#!/usr/bin/env bash
# Host regression batch for the Radxa deploy/image layer.
# Run as root in WSL: sudo bash deploy/radxa-zero3w/tests/host/run-all.sh
set -u
HOST_DIR=$(cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=${REPO_ROOT:-$(cd "$HOST_DIR/../../../.." && pwd)}
BUNDLE_DIR=${BUNDLE_DIR:-$REPO_ROOT/.tmp/deploy-candidate-22d01d5/bundle}
EVIDENCE_DIR=${EVIDENCE_DIR:-$REPO_ROOT/.sisyphus/evidence/deploy-22d01d5-20261211}
ROUND_DIR=${ROUND_DIR:-$EVIDENCE_DIR/round-20261211-image}
STAGE_DIR=${STAGE_DIR:-/home/radxa/radxa/image-out/candidate-20261211-22d01d5}
FINAL_XZ=${FINAL_XZ:-/mnt/d/Radxa/final/fsq-test-1gb-camera-20261211-r2.img.xz}
FINAL_MANIFEST=${FINAL_MANIFEST:-/mnt/d/Radxa/final/fsq-test-1gb-camera-20261211-r2.manifest.json}
IMAGE_RAW=${IMAGE_RAW:-/home/radxa/radxa/work/fsq-camera-20261211-camera.img}
LOG=${LOG:-$ROUND_DIR/host-comprehensive-20261211.log}
QEMU=${QEMU:-/usr/bin/qemu-aarch64-static}
export REPO_ROOT BUNDLE_DIR QEMU
export CLAW_BIN=${CLAW_BIN:-$BUNDLE_DIR/bin/claw}
export CLAW_PROBE_BIN=${CLAW_PROBE_BIN:-$HOST_DIR/qemu-claw.sh}
export CLAW_BUNDLE_BIN=${CLAW_BUNDLE_BIN:-$BUNDLE_DIR/bin/claw}
export CLAW_XTASK_BIN=${CLAW_XTASK_BIN:-$REPO_ROOT/target/release/xtask}
export DEPLOY_BUNDLE_TEST_QEMU=${DEPLOY_BUNDLE_TEST_QEMU:-$QEMU}
mkdir -p "$ROUND_DIR"
cd "$REPO_ROOT" || exit 1
: > "$LOG"
run() {
  name="$1"; shift
  echo "=== $name ===" >> "$LOG"
  "$@" >> "$LOG" 2>&1
  rc=$?
  echo "RC_$name=$rc" >> "$LOG"
  return 0
}
echo "=== shell syntax ===" >> "$LOG"
find deploy/radxa-zero3w scripts/deploy -name '*.sh' -type f -print0 | LC_ALL=C sort -z | while IFS= read -r -d '' f; do
  if bash -n "$f" 2>> "$LOG"; then echo "SYNTAX_OK $f" >> "$LOG"; else echo "SYNTAX_FAIL $f" >> "$LOG"; fi
done
echo "=== python compile ===" >> "$LOG"
find deploy/radxa-zero3w/tests deploy/radxa-zero3w/image -name '*.py' -type f -print0 | xargs -0 python3 -m py_compile >> "$LOG" 2>&1
echo "RC_py_compile=$?" >> "$LOG"
run network_render python3 -m unittest discover -s deploy/radxa-zero3w/tests -p 'test_network_render.py' -v
run network_contract bash deploy/radxa-zero3w/tests/test-network-contract.sh
run deploy_bundle bash scripts/deploy/test-deploy-bundle.sh
run health_probe bash scripts/deploy/test-health-probe.sh
run claw_gateway_e2e bash "$HOST_DIR/claw-gateway-e2e.sh"
run claw_freshstart_e2e bash "$HOST_DIR/claw-freshstart-e2e.sh"
run restart_simulation bash "$HOST_DIR/restart-simulation.sh"
run image_static_security bash deploy/radxa-zero3w/image/verify-security.sh --image "$IMAGE_RAW" --out "$ROUND_DIR/image-static-security-surface.log"
run image_verify bash deploy/radxa-zero3w/image/verify.sh --out "$STAGE_DIR"
run cross_validate python3 deploy/radxa-zero3w/tests/cross_validate.py --repo-root "$REPO_ROOT" --stage "$STAGE_DIR" --final-xz "$FINAL_XZ" --final-manifest "$FINAL_MANIFEST" --evidence "$EVIDENCE_DIR" --out "$ROUND_DIR/cross-validation.md"
echo "BATCH_DONE" >> "$LOG"
