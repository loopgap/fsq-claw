"""Record, inspect and compare offline Microduck and MuJoCo trials as JSON."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import sys
import tempfile

from observations import ThresholdWatch, analyze, emit, integer, label, unique_fields


SUFFIX = ".trial.json"
SIMULATION = "mujoco.sphere_plane"
HARDWARE = "microduck.hardware"


def read_json(path):
    with path.open("rb") as stream:
        data = stream.read(65537)
    if len(data) > 65536:
        raise ValueError(f"{path}: metadata exceeds 64 KiB")
    value = json.loads(data.decode("utf-8"), object_pairs_hook=unique_fields)
    if not isinstance(value, dict):
        raise ValueError(f"{path}: expected a JSON object")
    return value, hashlib.sha256(data).hexdigest()


def file_hash(path):
    with path.open("rb") as stream:
        if not os.fstat(stream.fileno()).st_size:
            raise ValueError(f"{path}: empty file")
        return hashlib.file_digest(stream, "sha256").hexdigest()


def hex_field(row, key, length=64):
    value = row.get(key)
    if not isinstance(value, str) or not re.fullmatch(rf"[0-9a-f]{{{length}}}", value):
        raise ValueError(f"invalid {key}")
    return value


def build_identity(args, capture):
    manifest, digest = read_json(args.build)
    build = {"manifest_sha256": digest}
    if capture["source"] == SIMULATION:
        contact = manifest.get("contact_trace")
        if (args.artifact is not None or not isinstance(contact, dict)
                or contact.get("sha256") != capture["trace_sha256"]
                or contact.get("session") != capture["session"]
                or "lift_at_ms" not in contact
                or manifest.get("mujoco") != manifest.get("native_engine")):
            raise ValueError("expected the MuJoCo JSON result for this trace, without --artifact")
        return {**build, "mujoco": manifest.get("mujoco"), "python": manifest.get("python"),
                "lift_at_ms": contact["lift_at_ms"]}

    if args.artifact is None:
        raise ValueError("Microduck requires --artifact matching --build")
    integer(manifest, "schemaVersion", 1, 1)
    build.update(target=manifest.get("target"), profile=manifest.get("profile"))
    if "sourceCommit" in manifest:
        artifact = manifest.get("artifact")
        if not isinstance(artifact, dict) or "artifactFile" in manifest:
            raise ValueError("expected a robotd build manifest")
        build.update(variant="robotd", commit=manifest.get("sourceCommit"),
                     source_tree=manifest.get("sourceTree"), lock_sha256=manifest.get("originalCargoLockSha256"),
                     patch_sha256=manifest.get("agentPatchSha256"), archive_sha256=manifest.get("archiveSha256"))
        name, size, expected = "robotd", integer(artifact, "bytes", 1), hex_field(artifact, "sha256")
    else:
        commit = manifest.get("commit")
        provenance, locks = manifest.get("provenance"), manifest.get("lockfiles")
        if (not isinstance(provenance, dict) or not isinstance(locks, dict)
                or commit != manifest.get("headSha") or commit != provenance.get("headSha")):
            raise ValueError("inconsistent build provenance")
        build.update(variant=manifest.get("variant"), commit=commit, lock_sha256=locks.get("Cargo.lock"))
        name = manifest.get("artifactFile")
        size, expected = integer(manifest, "sizeBytes", 1), hex_field(manifest, "artifactSha256")
    if (args.artifact.name != name or args.artifact.stat().st_size != size
            or file_hash(args.artifact) != expected):
        raise ValueError(f"{args.artifact}: artifact differs from build manifest")
    return {**build, "artifact_sha256": expected}


def read_trace(path, watch=None):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        report = analyze(stream, watch, digest=digest)
    if report["source"] not in ("microduck.fake_io", HARDWARE, SIMULATION):
        raise ValueError(f"{path}: unsupported observation source")
    if report["session"] is None:
        raise ValueError(f"{path}: no observation session")
    fields = ("source", "session", "period_ms", "slots", "samples", "status", "capture_interval_ms")
    summary = {key: report[key] for key in fields}
    if watch:
        summary["condition"] = report["condition"]
    return {"trace": path.name, "trace_sha256": digest.hexdigest(), **summary}


def checksum(record):
    return hashlib.sha256(json.dumps(record, sort_keys=True, allow_nan=False).encode()).hexdigest()


def validate_metadata(trial):
    label(trial.get("scenario"), "scenario")
    label(trial.get("environment"), "environment")
    build = trial.get("build")
    if not isinstance(build, dict):
        raise ValueError("expected trial build metadata")
    hex_field(build, "manifest_sha256")
    if trial["source"] == HARDWARE:
        label(trial.get("device"), "device")
        hex_field(trial, "calibration_sha256")
    elif "device" in trial or "calibration_sha256" in trial:
        raise ValueError("device and calibration are for hardware only")
    if trial["source"] == SIMULATION:
        label(build.get("mujoco"), "mujoco")
        label(build.get("python"), "python")
        if "lift_at_ms" not in build or build["lift_at_ms"] not in (None, 500):
            raise ValueError("invalid MuJoCo lift_at_ms")
        return
    for key in ("variant", "target", "profile"):
        label(build.get(key), key)
    hex_field(build, "commit", 40)
    hex_field(build, "lock_sha256")
    hex_field(build, "artifact_sha256")
    if build["variant"] == "robotd":
        hex_field(build, "source_tree", 40)
        hex_field(build, "patch_sha256")
        hex_field(build, "archive_sha256")


def record(args):
    capture = read_trace(args.trace)
    trial = {"schema": "claw.trial.v1", "scenario": args.scenario, "environment": args.environment, **capture,
             "build": build_identity(args, capture)}
    if capture["source"] == HARDWARE:
        if args.calibration is None or args.device is None:
            raise ValueError("hardware requires --device and --calibration")
        trial.update(device=args.device, calibration_sha256=file_hash(args.calibration))
    elif args.calibration is not None or args.device is not None:
        raise ValueError("--device and --calibration are for hardware only")

    validate_metadata(trial)
    # Publish only a complete receipt. A competing writer cannot replace the first one.
    destination = args.trace.with_name(args.trace.name + SUFFIX)
    with tempfile.NamedTemporaryFile(dir=destination.parent, delete_on_close=False) as temp:
        temp.write(json.dumps({**trial, "receipt_sha256": checksum(trial)}, indent=2).encode() + b"\n")
        temp.close()
        try:
            os.link(temp.name, destination)
        except FileExistsError as error:
            raise ValueError(f"{destination}: trial already recorded, use a new trace") from error
    return trial


def load_trial(path, watch=None):
    receipt = path.with_name(path.name + SUFFIX)
    trial, _ = read_json(receipt)
    stored = trial.pop("receipt_sha256", None)
    if stored != checksum(trial) or trial.get("schema") != "claw.trial.v1":
        raise ValueError(f"{receipt}: invalid trial receipt")
    capture = read_trace(path, watch)
    if any(trial.get(k) != v for k, v in capture.items() if k != "condition"):
        raise ValueError(f"{path}: trace differs from trial receipt")
    validate_metadata(trial)
    return {**trial, **capture}


def compare(args):
    signal, minimum = args.watch

    def replay(path):
        return load_trial(path, ThresholdWatch(signal, json.loads(minimum), lambda event: None))

    baseline, candidate = replay(args.baseline), replay(args.candidate)
    mismatches = [key for key in ("scenario", "environment", "period_ms", "slots")
                  if baseline[key] != candidate[key]]
    if baseline["source"] == candidate["source"] == HARDWARE:
        mismatches.extend(k for k in ("device", "calibration_sha256") if baseline[k] != candidate[k])
    if baseline["session"] == candidate["session"]:
        mismatches.append("same_session")
    if (baseline["source"] == SIMULATION) != (candidate["source"] == SIMULATION):
        mismatches.append("different_signal_domains")
    for role, trial in (("baseline", baseline), ("candidate", candidate)):
        if trial["status"] != "complete" or trial["condition"]["state"] == "unknown":
            mismatches.append(f"{role}_incomplete")
        elif trial["capture_interval_ms"]["max"] >= 2 * trial["period_ms"]:
            mismatches.append(f"{role}_capture_gap")
    result = {"baseline": baseline, "candidate": candidate, "reasons": mismatches}
    if mismatches:
        return {**result, "status": "incompatible", "delta": None}
    delta = {k: candidate["condition"][k] - baseline["condition"][k] for k in ("losses", "recoveries")}
    return {**result, "status": "comparable", "delta": delta}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    add = commands.add_parser("record", help="create a new .trial.json next to a trace")
    add.add_argument("trace", type=Path)
    add.add_argument("--scenario", required=True, help="shared experiment name")
    add.add_argument("--environment", required=True, help="shared test conditions")
    add.add_argument("--build", required=True, type=Path, help="build manifest or MuJoCo result JSON")
    add.add_argument("--artifact", type=Path, help="Microduck binary named by the build manifest")
    add.add_argument("--device", help="hardware device ID")
    add.add_argument("--calibration", type=Path, help="hardware calibration file")
    listing = commands.add_parser("list", help="validate all recorded trials in one directory")
    listing.add_argument("directory", type=Path)
    diff = commands.add_parser("compare", help="compare candidate minus baseline, exit 1 if incompatible")
    diff.add_argument("baseline", type=Path)
    diff.add_argument("candidate", type=Path)
    diff.add_argument("--watch", required=True, nargs=2, metavar=("SIGNAL", "MINIMUM"))
    args = parser.parse_args(argv)
    try:
        if args.command == "record":
            emit(record(args))
        elif args.command == "list":
            emit([load_trial(path.with_name(path.name.removesuffix(SUFFIX)))
                  for path in sorted(args.directory.iterdir()) if path.name.endswith(SUFFIX)])
        else:
            result = compare(args)
            emit(result)
            return 1 if result["status"] == "incompatible" else 0
    except (OSError, ValueError, OverflowError, RecursionError) as error:
        parser.error(str(error))
    return 0


if __name__ == "__main__":
    sys.exit(main())
