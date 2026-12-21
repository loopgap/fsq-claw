#!/usr/bin/env python3
"""Cross-validate the deploy payload, staged image, packed image and board evidence.

This is a read-only audit.  It does not mount images and does not touch the board.
It answers one question: do the hashes/counts in the artifacts and the numbers in
the report describe the same build?

Usage (inside WSL, root not required):
  python3 deploy/radxa-zero3w/tests/cross_validate.py \
    --repo-root /mnt/d/Destop/test/fsq-claw \
    --stage /home/radxa/radxa/image-out/candidate-20261211-22d01d5 \
    --final-xz /mnt/d/Radxa/final/fsq-test-1gb-camera-20261211.img.xz \
    --evidence /mnt/d/Destop/test/fsq-claw/.sisyphus/evidence/deploy-22d01d5-20261211 \
    --out /mnt/d/Destop/test/fsq-claw/.sisyphus/evidence/deploy-22d01d5-20261211/round-20261211-image/cross-validation.md
"""
from __future__ import annotations

import argparse
import hashlib
from datetime import date
import json
import subprocess
import sys
from pathlib import Path

FAILS: list[str] = []
PASSES: list[str] = []
WARNINGS: list[str] = []


def check(condition: bool, name: str, detail: str = "") -> None:
    if condition:
        PASSES.append(name)
        print(f"PASS {name}" + (f": {detail}" if detail else ""))
    else:
        FAILS.append(name)
        print(f"FAIL {name}" + (f": {detail}" if detail else ""))


def warn(name: str, detail: str = "") -> None:
    WARNINGS.append(name)
    print(f"WARN {name}" + (f": {detail}" if detail else ""))


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def read_manifest(directory: Path) -> tuple[int, int, list[str]]:
    """Return (declared_count, actual_count, manifest_lines)."""
    count_file = directory / "FILE-COUNT.txt"
    manifest_file = directory / "MANIFEST-sha256.txt"
    check(count_file.is_file(), f"{directory.name}: FILE-COUNT.txt exists")
    check(manifest_file.is_file(), f"{directory.name}: MANIFEST-sha256.txt exists")
    declared = int(count_file.read_text(encoding="utf-8").strip()) if count_file.is_file() else -1
    lines = [
        line.strip()
        for line in manifest_file.read_text(encoding="utf-8").splitlines()
        if line.strip()
    ] if manifest_file.is_file() else []
    files = sorted(
        path.relative_to(directory).as_posix()
        for path in directory.rglob("*")
        if path.is_file()
        and path.name not in {"FILE-COUNT.txt", "MANIFEST-sha256.txt"}
        and "__pycache__" not in path.parts
    )
    check(declared == len(files), f"{directory.name}: FILE-COUNT matches data files", f"{declared} vs {len(files)}")
    check(len(lines) == len(files) + 1, f"{directory.name}: MANIFEST line count", f"{len(lines)} vs {len(files) + 1}")
    for line in lines:
        parts = line.split(None, 1)
        if len(parts) != 2:
            check(False, f"{directory.name}: malformed manifest line", line)
            continue
        expected, relative = parts
        target = directory / relative
        check(target.is_file(), f"{directory.name}: manifest target exists", relative)
        if target.is_file():
            check(sha256(target) == expected, f"{directory.name}: hash {relative}")
    return declared, len(files), lines


def build_manifest(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo-root", type=Path, required=True)
    parser.add_argument("--stage", type=Path, required=True)
    parser.add_argument("--final-xz", type=Path, required=True)
    parser.add_argument("--final-manifest", type=Path, default=None)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()

    repo = args.repo_root.resolve()
    payload = repo / "deploy" / "radxa-zero3w" / "payload"
    stage = args.stage.resolve()
    stage_manifest = build_manifest(stage / "manifest.json")
    final_manifest_path = args.final_manifest or args.final_xz.with_name(args.final_xz.name.replace(".img.xz", ".manifest.json"))
    final_manifest = json.loads(final_manifest_path.read_text(encoding="utf-8"))

    # 1. Source identity
    head = subprocess.check_output(
        ["git", "-c", f"safe.directory={repo}", "-C", str(repo), "rev-parse", "HEAD"],
        text=True,
    ).strip()
    artifact_head = stage_manifest.get("git_head")
    check(artifact_head == final_manifest.get("git_head"), "stage/final artifact git_head agree", f"{artifact_head} vs {final_manifest.get('git_head')}")
    if artifact_head == head:
        check(True, "artifact git_head == current HEAD", head)
    else:
        warn("artifact git_head differs from current HEAD", f"artifact={artifact_head} current={head}")

    # 2. Payload index and bundle manifest
    index = payload / "SHA256-INDEX.txt"
    check(index.is_file(), "payload SHA256-INDEX exists")
    index_hash = sha256(index) if index.is_file() else ""
    bundle_manifest_hash = sha256(payload / "bundle" / "MANIFEST-sha256.txt")
    check(stage_manifest.get("payload_manifest_sha256") == bundle_manifest_hash, "stage payload_manifest_sha256 == bundle MANIFEST", f"{stage_manifest.get('payload_manifest_sha256')} vs {bundle_manifest_hash}")
    check(final_manifest.get("payload_manifest_sha256") == bundle_manifest_hash, "final manifest payload_manifest_sha256 == bundle MANIFEST")
    index_lines = [line.strip() for line in index.read_text(encoding="utf-8").splitlines() if line.strip()]
    check(len(index_lines) == 17, "payload SHA256-INDEX has 17 entries", str(len(index_lines)))
    for line in index_lines:
        parts = line.split(None, 1)
        if len(parts) != 2:
            check(False, "payload index line malformed", line)
            continue
        expected, relative = parts
        target = payload / relative
        check(target.is_file(), "payload index target exists", relative)
        if target.is_file():
            check(sha256(target) == expected, "payload index hash", relative)

    bundle_count, bundle_actual, bundle_lines = read_manifest(payload / "bundle")
    check(bundle_count == 7 and bundle_actual == 7 and len(bundle_lines) == 8, "bundle manifest 7 data files / 8 lines")

    # 3. Stage overlay manifest and cross-payload identity
    # The staging overlay still carries the bundle's 7-file manifest; provision_image.py refreshes it only inside the image.
    stage_claw = stage / "overlay" / "opt" / "fsq-claw"
    stage_files = [p for p in stage_claw.rglob("*") if p.is_file()]
    check(len(stage_files) == 31, "stage overlay contains 31 files (29 payload + 2 manifest)")
    static_log = (args.evidence / "round-20261211-image" / "image-static-verify.log").read_text(encoding="utf-8")
    check("file_count=29" in static_log and "manifest_lines=30" in static_log, "applied image static log has 29/30 manifest")
    for relative in ["bin/claw", "bin/claw-gateway", "bin/robotd", "config/config.example.toml", "docs/monitor-contract.md", "lib/claw/libgcc_s.so.1", "lib/claw/libsqlite3.so.0"]:
        payload_file = payload / "bundle" / relative
        overlay_file = stage / "overlay" / "opt" / "fsq-claw" / relative
        check(overlay_file.is_file(), "stage overlay contains bundle file", relative)
        if overlay_file.is_file():
            check(sha256(payload_file) == sha256(overlay_file), "bundle -> stage hash", relative)
    for relative in ["board.env", "health-probe.sh", "install-board.sh", "preflight-board.sh", "preflight.sh", "README.md", "systemd/claw-agent.slice", "systemd/claw-host.service"]:
        payload_file = payload / "board" / relative
        overlay_file = stage / "overlay" / "opt" / "fsq-claw" / "board" / relative
        check(payload_file.is_file() and overlay_file.is_file(), "payload board -> stage present", relative)
        if payload_file.is_file() and overlay_file.is_file():
            check(sha256(payload_file) == sha256(overlay_file), "board -> stage hash", relative)

    # 4. Final pack identity
    check(args.final_xz.is_file(), "final xz exists", str(args.final_xz))
    if args.final_xz.is_file():
        actual_size = args.final_xz.stat().st_size
        actual_hash = sha256(args.final_xz)
        check(actual_size == final_manifest.get("image_xz_bytes"), "final xz size == manifest", f"{actual_size} vs {final_manifest.get('image_xz_bytes')}")
        check(actual_hash == final_manifest.get("image_xz_sha256"), "final xz sha256 == manifest", actual_hash)
        check(final_manifest.get("raw_image_bytes") == 8074662912, "final raw image size == 8,074,662,912")
    npu_text = final_manifest.get("npu", "")
    if final_manifest.get("capability_enabled") == 1:
        check(npu_text.startswith("static-enabled"), "final capability manifest records NPU static-enabled", npu_text)
    else:
        check(npu_text.startswith("disabled"), "final headless manifest records NPU disabled", npu_text)

    # 5. Documentation must quote the same final identity
    docs = {
        "README.md": repo / "deploy" / "radxa-zero3w" / "README.md",
        "TEST-REPORT.md": repo / "deploy" / "radxa-zero3w" / "TEST-REPORT.md",
        "FLASHING.md": repo / "deploy" / "radxa-zero3w" / "FLASHING.md",
    }
    expected_hash = final_manifest.get("image_xz_sha256")
    expected_bytes = final_manifest.get("image_xz_bytes")
    for name, path in docs.items():
        text = path.read_text(encoding="utf-8")
        check(expected_hash in text, f"{name} contains final xz sha256")
        check(f"{expected_bytes:,}" in text or str(expected_bytes) in text, f"{name} contains final xz bytes")

    # 6. Historical board evidence cross-check (still valuable, but explicitly dated)
    summary = json.loads((args.evidence / "board-full-load-5min-summary.json").read_text(encoding="utf-8"))
    check(summary.get("duration_s") == 316.63, "board 5min duration 316.63 s")
    check(all(code == 0 for code in summary.get("exit_codes", {}).values()), "board 5min all 8 workers exit 0")
    check(summary.get("workers", {}).get("camera", {}).get("frames") == 5810, "board camera 5,810 frames")
    check(summary.get("workers", {}).get("gateway", {}).get("requests") == 38721, "board gateway 38,721 requests")
    check(summary.get("workers", {}).get("microduck", {}).get("sent") == 14999, "board microduck 14,999 sent")
    check(summary.get("workers", {}).get("microduck", {}).get("accepted") == 14997, "board microduck 14,997 accepted")

    matrix = json.loads((args.evidence / "board-matrix-30.json").read_text(encoding="utf-8"))
    check(len(matrix.get("sequential", [])) == 30, "board matrix 30 sequential runs")
    check(all(item.get("state") == "completed_pending_ack" for item in matrix.get("sequential", [])), "board matrix all runs completed_pending_ack")
    check([item.get("submit_status") for item in matrix.get("burst", [])] == [200, 429, 429], "board matrix burst 200/429/429")
    check(all(item.get("retry_after") == "1" for item in matrix.get("burst", [])[1:]), "board matrix Retry-After: 1")
    check(all(value == "PASS" for value in matrix.get("verdicts", {}).values()), "board matrix all 8 verdicts PASS")
    report = (repo / "deploy" / "radxa-zero3w" / "TEST-REPORT.md").read_text(encoding="utf-8")
    board_tls = (args.evidence / "board-health-tls.log").read_text(encoding="utf-8")
    check("GET /healthz noauth=401" in board_tls, "board /healthz no-token = 401")
    check("GET /healthz token=404" in board_tls, "board /healthz token = 404")
    check("GET /v1/health noauth=401" in board_tls, "board /v1/health no-token = 401")
    check("GET /v1/health token=404" in board_tls, "board /v1/health token = 404")

    round_dir = args.evidence / "round-20261211-image"
    host_gateway = (round_dir / "host-gateway-http.log").read_text(encoding="utf-8")
    check("GET /healthz token=no code=401" in host_gateway, "host qemu /healthz no-token = 401")
    check("GET /healthz token=yes code=404" in host_gateway, "host qemu /healthz token = 404")
    check("GET /v1/health token=no code=401" in host_gateway, "host qemu /v1/health no-token = 401")
    check("GET /v1/health token=yes code=404" in host_gateway, "host qemu /v1/health token = 404")
    check("GET /v1/runtime token=no code=401" in host_gateway, "host qemu /v1/runtime no-token = 401")
    check("GET /v1/runtime token=yes code=502" in host_gateway, "host qemu /v1/runtime token without host = 502")
    check("TLS_PROBE code=000" in host_gateway, "host qemu TLS absent")
    check("通过 95 / 失败 0" in (round_dir / "host-health-probe-20261211b.log").read_text(encoding="utf-8"), "host health-probe 95/0")
    cli_log = (round_dir / "host-cli-smoke-20261211.log").read_text(encoding="utf-8")
    check(cli_log.count("RC_") >= 15 and "CLI_SMOKE_DONE" in cli_log, "CLI help/version surface 15 rc checks")
    check("fake socket integration passed" in (round_dir / "host-fake-socket.log").read_text(encoding="utf-8"), "host qemu fake socket contract")
    e2e = (round_dir / "host-claw-gateway-e2e.log").read_text(encoding="utf-8")
    check("CLAW_SOCKET_READY=1" in e2e, "host claw serve socket ready")
    check("GATEWAY_READY=1" in e2e, "host gateway ready")
    check("code=200 probe=runtime-token" in e2e, "host gateway -> live claw /v1/runtime 200")
    check("code=401 probe=runtime-noauth" in e2e, "host gateway /v1/runtime no token 401")
    check("code=401 probe=runtime-badtoken" in e2e, "host gateway /v1/runtime bad token 401")
    check("code=404 probe=v1health-token" in e2e, "host gateway /v1/health token 404")
    check("code=404 probe=health-token" in e2e, "host gateway /health token 404")
    fresh = (round_dir / "host-claw-freshstart-e2e.log").read_text(encoding="utf-8")
    check("CLAW_SOCKET_READY=1" in fresh, "fresh-start claw serve socket ready")
    check("MEMORY_DIR_PRESENT=yes" in fresh, "fresh-start memory dir created")
    check("CONTROL_DIR_PRESENT=yes" in fresh, "fresh-start control dir created")
    check("RESTART_RECORD_PRESENT=yes" in fresh, "fresh-start restart record created")
    check("code=200 probe=runtime-token" in fresh, "fresh-start gateway -> live claw /v1/runtime 200")
    check("code=401 probe=runtime-noauth" in fresh, "fresh-start /v1/runtime no token 401")
    static_security = (round_dir / "image-static-security-surface.log").read_text(encoding="utf-8")
    check("FILE_COUNT 29" in static_security, "image static FILE-COUNT 29")
    check("TLS_PEM_FILES 0" in static_security, "image static TLS PEM files 0")
    check("OTA_RAUC absent" in static_security and "OTA_SWUPDATE absent" in static_security, "image static OTA rauc/swupdate absent")
    check("RESTART_BUDGET absent" in static_security, "image static restart budget not pre-seeded")
    check("SERVICE_CLAW_HOST enabled" in static_security, "image static claw-host enabled")
    check("CAMERA_OVERLAY 1" in static_security, "image static camera overlay")
    check("PERMIT_DROPIN_PATH 1" in static_security, "image static boot-permit drop-in path")
    check("DATA_ROOT_LAYOUT 0" in static_security, "image static data layout empty")
    check("VERIFY_SECURITY_PASS" in static_security, "image static verifier verdict pass")
    check("TEST_FAKE_SOCKET_SHA 71d201ec" in static_security and "TEST_API47_SHA 0434f55e" in static_security, "image baked microduck test hashes match repo")
    sec_negative = (round_dir / "image-static-security-negative.log").read_text(encoding="utf-8")
    check("VERIFY_SECURITY_FAIL" in sec_negative, "image static verifier fail-closed on wrong expectation")
    restart = (round_dir / "host-restart-simulation.log").read_text(encoding="utf-8")
    check("RUN=first ALIVE_AFTER_1S=yes" in restart and "FIRST_RECORD=yes" in restart, "restart first start registered")
    check("PERMIT_RC=0" in restart, "restart permit granted")
    check("RUN=second ALIVE_AFTER_1S=yes" in restart, "restart second start after permit")
    check("RUN=third ALIVE_AFTER_1S=no" in restart, "restart third start without permit fails closed")
    check("restart permit has not been granted" in restart, "restart deny reason explicit")
    check((repo / "deploy" / "radxa-zero3w" / "tests" / "host" / "run-all.sh").is_file(), "canonical host batch exists")
    check((repo / "deploy" / "radxa-zero3w" / "image" / "verify-security.sh").is_file(), "canonical image security verifier exists")
    image_rootfs = args.evidence / "round-20261211-image-r2" / "image-rootfs"
    check((repo / "deploy" / "radxa-zero3w" / "tests" / "image" / "run-all.sh").is_file(), "canonical image rootfs suite exists")
    image_run = (image_rootfs / "run-all.log").read_text(encoding="utf-8")
    check("IMAGE_ROOTFS_RUN_ALL_PASS" in image_run and "IMAGE_ROOTFS_RUN_ALL_DONE" in image_run, "image rootfs run-all PASS/DONE")
    image_assets = (image_rootfs / "image-rootfs-assets.log").read_text(encoding="utf-8")
    check("BOOT_STATIC_RC=0" in image_assets and "CONFIG_BAKED=yes" in image_assets, "image rootfs static boot chain/baked config")
    check("MANIFEST_RC=0" in image_assets and "DEPLOY_VERIFY_RC=0" in image_assets and "DEPLOY_VERIFY_NEG_RC=1" in image_assets, "image rootfs manifest + deploy verify positive/negative")
    check("ONNX_RC=0" in image_assets and "FAKE_SOCKET_RC=0" in image_assets and "API47_RC=0" in image_assets, "image rootfs ONNX/FakeIo/API47")
    check("DEP_PREFLIGHT_RC=0" in image_assets, "image rootfs dependency preflight")
    check("CAMERA_IMAGE_RC=2" in image_assets and "CAMERA_FIXED_RC=2" in image_assets and "CONFIG_IMAGE_LOADED=yes" in image_assets and "RESTART_PERMIT_RC=1" in image_assets, "image rootfs camera baked fix/config/restart fail-closed")
    check("CONFIG_LOADED=yes" in (image_rootfs / "image-rootfs-config.log").read_text(encoding="utf-8"), "image rootfs config loaded from XDG path")
    image_e2e = (image_rootfs / "image-rootfs-e2e.log").read_text(encoding="utf-8")
    check("code=200 probe=runtime-token" in image_e2e and "code=401 probe=runtime-badtoken" in image_e2e and "code=404 probe=healthz-token" in image_e2e and "code=404 probe=v1health-token" in image_e2e, "image rootfs gateway auth/routes")
    image_health = (image_rootfs / "image-rootfs-health.log").read_text(encoding="utf-8")
    check(all(f'"probe":"{name}","status":"pass"' in image_health for name in ("binary_alive", "gateway_tcp", "agent_socket_observe", "disk_free")), "image rootfs health required probes")
    check("FSCK_RC=0" in image_assets and "MANIFEST_RC=0" in image_assets, "image rootfs ext4 clean/manifest")
    api_log = (round_dir / "host-api47.log").read_text(encoding="utf-8")
    check(api_log.count("passed") == 3, "host qemu API 47 three seeds")
    for token in ["316.63 s", "5,810", "38,721", "14,999 sent / 14,997 accepted", "489.2 MiB", "484.5 MiB", "85.6°C", "30/30", "200/429/429"]:
        check(token in report, "TEST-REPORT contains board metric", token)
    capability = (repo / "deploy" / "radxa-zero3w" / "tests" / "CAPABILITY-MATRIX.md").read_text(encoding="utf-8")
    check("183 PASS / 0 FAIL / 1 WARN" in capability, "CAPABILITY-MATRIX records cross-validation 183/0/1 WARN")
    check("BLOCKED" in capability and "NOT_RUN" in capability, "CAPABILITY-MATRIX keeps blocked/not-run states")
    evidence_readme = (args.evidence / "README.md").read_text(encoding="utf-8")
    check(index_hash in evidence_readme, "evidence README current payload index")

    out_lines = [
        f"# Cross-validation result ({date.today().isoformat()})",
        "",
        f"- current HEAD: `{head}`",
        f"- artifact git_head: `{artifact_head}`",
        f"- stage: `{stage}`",
        f"- final xz: `{args.final_xz}`",
        f"- checks: **{len(PASSES)} PASS / {len(FAILS)} FAIL / {len(WARNINGS)} WARN**",
        "",
        "## PASS",
        "",
        *[f"- {item}" for item in PASSES],
        "",
        "## WARN",
        "",
        *([f"- {item}" for item in WARNINGS] if WARNINGS else ["- (none)"]),
        "",
        "## FAIL",
        "",
        *([f"- {item}" for item in FAILS] if FAILS else ["- (none)"]),
        "",
    ]
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text("\n".join(out_lines), encoding="utf-8")
    print(f"\nSUMMARY: {len(PASSES)} PASS / {len(FAILS)} FAIL / {len(WARNINGS)} WARN -> {args.out}")
    return 1 if FAILS else 0


if __name__ == "__main__":
    sys.exit(main())
