#!/usr/bin/env bash
# Canonical chroot+qemu suite for the provisioned Radxa image.
# Run as root in WSL.  The image is mounted read-only; all state is tmpfs.
set -u
HERE=$(cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=${REPO_ROOT:-$(cd "$HERE/../../../.." && pwd)}
IMAGE=${IMAGE:-/home/radxa/radxa/work/fsq-camera-20261211-camera.img}
OUT_DIR=${OUT_DIR:-$REPO_ROOT/.sisyphus/evidence/deploy-22d01d5-20261211/round-20261211-image-r2/image-rootfs}
LOG=${LOG:-$OUT_DIR/run-all.log}
mkdir -p "$OUT_DIR"
: > "$LOG"
say(){ echo "$*" >> "$LOG"; }
for f in rootfs-assets.sh rootfs-cli.sh rootfs-config.sh rootfs-e2e.sh rootfs-health.sh; do
  [ -r "$HERE/$f" ] || { say "MISSING_SCRIPT=$f"; exit 1; }
done
if [ "${IMAGE_VARIANT:-full}" = lean ]; then
  # Lean images do not bake tests/board/robotd; verify runtime core only.
  status=0
  for name in cli config e2e; do
    OUT="$OUT_DIR/lean-$name.log" bash "$HERE/rootfs-$name.sh" >/dev/null 2>&1
    rc=$?
    say "LEAN_${name^^}_RC=$rc"
    [ "$rc" -eq 0 ] || status=1
  done
  grep -q '^E2E_PASS=1$' "$OUT_DIR/lean-e2e.log" && say CHECK_OK=lean_e2e || { say CHECK_FAIL=lean_e2e; status=1; }
  [ "$status" -eq 0 ] && say "IMAGE_LEAN_RUN_ALL_PASS" || say "IMAGE_LEAN_RUN_ALL_FAIL"
  say "IMAGE_LEAN_RUN_ALL_DONE"
  cat "$LOG"
  exit "$status"
fi
say "IMAGE=$IMAGE"
say "REPO_ROOT=$REPO_ROOT"
OUT="$OUT_DIR/image-rootfs-assets.log" bash "$HERE/rootfs-assets.sh" >/dev/null 2>&1
ASSETS_RC=$?
OUT="$OUT_DIR/image-rootfs-cli.log" bash "$HERE/rootfs-cli.sh" >/dev/null 2>&1
CLI_RC=$?
OUT="$OUT_DIR/image-rootfs-config.log" bash "$HERE/rootfs-config.sh" >/dev/null 2>&1
CONFIG_RC=$?
OUT="$OUT_DIR/image-rootfs-e2e.log" bash "$HERE/rootfs-e2e.sh" >/dev/null 2>&1
E2E_RC=$?
OUT="$OUT_DIR/image-rootfs-health.log" bash "$HERE/rootfs-health.sh" >/dev/null 2>&1
HEALTH_RC=$?
status=0
check(){ if grep -q -- "$2" "$1"; then say "CHECK_OK=$3"; else say "CHECK_FAIL=$3"; status=1; fi; }
[ "$ASSETS_RC" -eq 0 ] && say ASSETS_RC=0 || { say ASSETS_RC=$ASSETS_RC; status=1; }
check "$OUT_DIR/image-rootfs-assets.log" '^FSCK_RC=0$' assets_fsck
check "$OUT_DIR/image-rootfs-assets.log" '^BOOT_STATIC_RC=0$' assets_boot_static
check "$OUT_DIR/image-rootfs-assets.log" '^MANIFEST_RC=0$' assets_manifest
check "$OUT_DIR/image-rootfs-assets.log" '^DEPLOY_VERIFY_RC=0$' assets_deploy_verify
check "$OUT_DIR/image-rootfs-assets.log" '^DEPLOY_VERIFY_NEG_RC=1$' assets_deploy_verify_negative
check "$OUT_DIR/image-rootfs-assets.log" '^CLI_HELP_RC=0$' assets_cli_help
check "$OUT_DIR/image-rootfs-assets.log" '^ONNX_RC=0$' assets_onnx
check "$OUT_DIR/image-rootfs-assets.log" '^FAKE_SOCKET_RC=0$' assets_fake_socket
check "$OUT_DIR/image-rootfs-assets.log" '^API47_RC=0$' assets_api47
check "$OUT_DIR/image-rootfs-assets.log" '^DEP_PREFLIGHT_RC=0$' assets_dep_preflight
check "$OUT_DIR/image-rootfs-assets.log" "^CONFIG_IMAGE_LOADED=yes$" assets_config_image
check "$OUT_DIR/image-rootfs-assets.log" '^RESTART_STATE_RC=0$' assets_restart_state
check "$OUT_DIR/image-rootfs-assets.log" '^RESTART_PERMIT_RC=1$' assets_restart_permit_fail_closed
check "$OUT_DIR/image-rootfs-assets.log" '^CAMERA_FIXED_RC=2$' assets_camera_fixed_no_camera
[ "$CLI_RC" -eq 0 ] && say CLI_RC=0 || { say CLI_RC=$CLI_RC; status=1; }
check "$OUT_DIR/image-rootfs-cli.log" '^IMAGE_CHROOT_CLI_DONE$' cli_done
[ "$CONFIG_RC" -eq 0 ] && say CONFIG_RC=0 || { say CONFIG_RC=$CONFIG_RC; status=1; }
check "$OUT_DIR/image-rootfs-config.log" '^IMAGE_CHROOT_CONFIG_DONE$' config_done
check "$OUT_DIR/image-rootfs-config.log" '^CONFIG_STAT=995:[0-9][0-9]* 600$' config_mode_owner
[ "$E2E_RC" -eq 0 ] && say E2E_RC=0 || { say E2E_RC=$E2E_RC; status=1; }
check "$OUT_DIR/image-rootfs-e2e.log" '^E2E_PASS=1$' e2e_pass
check "$OUT_DIR/image-rootfs-e2e.log" 'code=401 probe=runtime-badtoken' e2e_bad_token
check "$OUT_DIR/image-rootfs-e2e.log" 'code=200 probe=runtime-token' e2e_token
check "$OUT_DIR/image-rootfs-e2e.log" 'code=401 probe=runtime-noauth' e2e_noauth
check "$OUT_DIR/image-rootfs-e2e.log" 'code=404 probe=healthz-token' e2e_healthz_absent
check "$OUT_DIR/image-rootfs-e2e.log" 'code=404 probe=v1health-token' e2e_v1health_absent
say "HEALTH_RC=$HEALTH_RC"
check "$OUT_DIR/image-rootfs-health.log" '"probe":"binary_alive","status":"pass"' health_binary
check "$OUT_DIR/image-rootfs-health.log" '"probe":"gateway_tcp","status":"pass"' health_gateway
check "$OUT_DIR/image-rootfs-health.log" '"probe":"agent_socket_observe","status":"pass"' health_agent
check "$OUT_DIR/image-rootfs-health.log" '"probe":"disk_free","status":"pass"' health_disk
if [ "$status" -eq 0 ]; then say "IMAGE_ROOTFS_RUN_ALL_PASS"; else say "IMAGE_ROOTFS_RUN_ALL_FAIL"; fi
say "IMAGE_ROOTFS_RUN_ALL_DONE"
cat "$LOG"
exit "$status"
