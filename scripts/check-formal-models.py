#!/usr/bin/env python3
"""Run the pinned TLC models for core runtime protocols."""

from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import re
import shutil
import subprocess
import sys
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
FORMAL_DIR = ROOT / "formal"
DEFAULT_JAR = ROOT / ".tmp" / "formal-tools" / "tla2tools-1.7.3.jar"
EXPECTED_JAR_SHA256 = "ae7a33bbe99e5a3783c28d826d20e0028fc87f5a8cc8f9520afab00eabbc0bb1"
PASS_MARKER = "Model checking completed. No error has been found."
MODELS = (
    "ActivationDiagnostics",
    "AdmissionSafety",
    "AdmissionDrain",
    "ActionRecovery",
    "RequestLifecycle",
    "SnapshotActivation",
)

# Advisory tier (B14.3, spec 13.9.1/13.9.5). These models are NOT required:
# promoting them to MODELS depends on P0 approval (B14.4) and must not be
# done in this advisory round. They only run when --include-advisory is
# passed; the default gate still checks MODELS only.
ADVISORY_MODELS = (
    "PolicyFailClosed",
    "AuditAppendOnly",
    "CheckpointDurability",
    "GovernanceFingerprint",
    "ContextCompaction",
)


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jar", type=Path, default=DEFAULT_JAR, help="pinned tla2tools.jar path")
    parser.add_argument(
        "--output-dir",
        type=Path,
        help="new report directory under .tmp/formal-models",
    )
    parser.add_argument(
        "--include-advisory",
        action="store_true",
        help="also run the advisory-tier models (B14.3); required MODELS still run by default",
    )
    return parser.parse_args()


def report_directory(requested: Path | None) -> Path:
    if requested is None:
        run_id = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
        requested = Path(".tmp") / "formal-models" / ("run-" + run_id)
    destination = (ROOT / requested).resolve() if not requested.is_absolute() else requested.resolve()
    base = (ROOT / ".tmp" / "formal-models").resolve()
    if not destination.is_relative_to(base):
        raise ValueError("report directory must stay under .tmp/formal-models")
    destination.mkdir(parents=True, exist_ok=False)
    return destination


def run_model(java: str, jar: Path, output_dir: Path, name: str, tier: str) -> dict[str, object]:
    meta_dir = output_dir / name
    tla_path = FORMAL_DIR / (name + ".tla")
    cfg_path = FORMAL_DIR / (name + ".cfg")
    tla_hash = sha256(tla_path)
    cfg_hash = sha256(cfg_path)
    command = [
        java,
        "-XX:+UseParallelGC",
        "-cp",
        str(jar),
        "tlc2.TLC",
        "-config",
        name + ".cfg",
        name + ".tla",
        "-metadir",
        str(meta_dir),
    ]
    result = subprocess.run(
        command,
        cwd=FORMAL_DIR,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    log_path = output_dir / (name + ".log")
    log_path.write_text(result.stdout, encoding="utf-8", newline="\n")
    state_matches = re.findall(
        r"(?<![\d,])(\d{1,3}(?:,\d{3})+|\d+) distinct states found\b",
        result.stdout,
    )
    depth_match = re.search(r"complete state graph search is (\d+)", result.stdout)
    passed = result.returncode == 0 and PASS_MARKER in result.stdout
    return {
        "model": name,
        "tier": tier,
        "tlaSha256": tla_hash,
        "cfgSha256": cfg_hash,
        "passed": passed,
        "exitCode": result.returncode,
        "distinctStates": int(state_matches[-1].replace(",", "")) if state_matches else None,
        "searchDepth": int(depth_match.group(1)) if depth_match else None,
        "log": log_path.relative_to(ROOT).as_posix(),
        "command": command,
    }


def main() -> int:
    args = parse_args()
    jar = args.jar if args.jar.is_absolute() else ROOT / args.jar
    jar = jar.resolve()
    if not jar.is_file():
        print(f"pinned TLC jar is missing: {jar}", file=sys.stderr)
        return 2
    jar_hash = sha256(jar)
    if jar_hash != EXPECTED_JAR_SHA256:
        print(f"TLC jar SHA-256 mismatch: {jar_hash}", file=sys.stderr)
        return 2
    java = shutil.which("java")
    if java is None:
        print("Java is required to run the formal models", file=sys.stderr)
        return 2

    try:
        output_dir = report_directory(args.output_dir)
    except (OSError, ValueError) as error:
        print(str(error), file=sys.stderr)
        return 2

    head = subprocess.run(
        ["git", "rev-parse", "HEAD"],
        cwd=ROOT,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    if head.returncode != 0:
        print(head.stderr, file=sys.stderr)
        return 2

    selected = list(MODELS)
    if args.include_advisory:
        selected += list(ADVISORY_MODELS)
    models = [
        run_model(java, jar, output_dir, name, "advisory" if name in ADVISORY_MODELS else "required")
        for name in selected
    ]
    required_models = [model for model in models if model["tier"] == "required"]
    advisory_models = [model for model in models if model["tier"] == "advisory"]
    required_passed = all(model["passed"] for model in required_models)
    advisory_passed = all(model["passed"] for model in advisory_models)
    report = {
        "schemaVersion": 1,
        "generatedUtc": dt.datetime.now(dt.timezone.utc).isoformat(),
        "head": head.stdout.strip(),
        "toolSha256": jar_hash,
        "includeAdvisory": args.include_advisory,
        "models": models,
        "passed": required_passed,
        "advisoryPassed": advisory_passed,
    }
    (output_dir / "report.json").write_text(
        json.dumps(report, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
    )
    required_count = sum(model["passed"] for model in required_models)
    print(
        f"Required formal models passed {required_count}/{len(required_models)}"
    )
    if args.include_advisory:
        advisory_count = sum(model["passed"] for model in advisory_models)
        print(
            f"Advisory formal models passed {advisory_count}/{len(advisory_models)}"
        )
    print(f"Report: {output_dir.relative_to(ROOT)}")
    # Required failures gate the run; advisory tier is non-blocking feedback
    # until B14.4 promotes it (depends on P0 approval).
    return 0 if required_passed else 1


if __name__ == "__main__":
    raise SystemExit(main())
