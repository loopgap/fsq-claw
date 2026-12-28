"""Record, inspect, compare and check offline Microduck and MuJoCo trials as JSON."""
import argparse
import hashlib
from itertools import zip_longest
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


def verify_offline_package(manifest, package, artifact):
    variant = manifest.get("variant")
    target = manifest.get("target")
    if (variant not in ("linux-embedded", "microduck") or manifest.get("platform") != "linux"
            or target not in ("aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu")
            or manifest.get("profile") not in ("embedded-release", "release")
            or manifest.get("profileDir") != manifest["profile"]
            or manifest.get("features") != f"--no-default-features --features {variant}"
            or not artifact.samefile(package / "bin/claw")):
        raise ValueError("inconsistent Linux package identity")
    hex_field(manifest, "configTemplateSha256")
    runtime = {"bin/claw-gateway", "lib/claw/libsqlite3.so.0"}
    if variant == "microduck":
        adapter = manifest.get("adapter")
        if (manifest.get("edition") != "embodied" or not isinstance(adapter, dict)
                or adapter.get("crate") != "claw-microduck"):
            raise ValueError("expected the Embodied Microduck adapter")
        hex_field(adapter, "sourceTree", 40)
        runtime.add("bin/microduck_observe")
    elif "adapter" in manifest or "edition" in manifest:
        raise ValueError("unexpected adapter in generic Linux package")

    # Read only the fixed package layout, never paths supplied by a manifest.
    reports = ("tree", "sqlite-features", "sqlite-symbols", "loader", "serve-help", "gateway-help", "gateway-version")
    evidence = {f"{name}-{target}.txt" for name in reports}
    for key, base, names in (("runtimeFiles", package, runtime), ("evidence", package.parent, evidence)):
        hashes = manifest.get(key)
        if not isinstance(hashes, dict) or hashes.keys() != names:
            raise ValueError(f"unexpected package file set in {key}")
        for name in sorted(names):
            path = base / name
            if not path.is_file() or not path.resolve().is_relative_to(base.resolve()) or file_hash(path) != hashes[name]:
                raise ValueError(f"{path}: file differs from build manifest")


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
        if (manifest.get("variant") in ("linux-embedded", "microduck")
                or any(field in manifest for field in ("runtimeFiles", "configTemplateSha256", "evidence"))):
            verify_offline_package(manifest, args.build.parent, args.artifact)
        build.update(variant=manifest.get("variant"), commit=commit, lock_sha256=locks.get("Cargo.lock"))
        name = manifest.get("artifactFile")
        size, expected = integer(manifest, "sizeBytes", 1), hex_field(manifest, "artifactSha256")
    if (args.artifact.name != name or args.artifact.stat().st_size != size
            or file_hash(args.artifact) != expected):
        raise ValueError(f"{args.artifact}: artifact differs from build manifest")
    return {**build, "artifact_sha256": expected}


def evidence_issue(report, signal):
    if report["status"] != "complete":
        return "incomplete"
    if signal not in report["signals"]:
        return "signal_missing"
    if not report["signals"][signal]["samples"]:
        return "warmup"
    intervals = report["capture_interval_ms"]
    if intervals and intervals["max"] >= 2 * report["period_ms"]:
        return "capture_gap"
    if report["condition"]["state"] == "unknown":
        return "unconfirmed_tail"
    return None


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
        if issue := evidence_issue(report, watch.signal):
            summary["condition"]["reason"] = issue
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
        if reason := trial["condition"].get("reason"):
            mismatches.append(f"{role}_{reason}")
    result = {"baseline": baseline, "candidate": candidate, "reasons": mismatches}
    if mismatches:
        return {**result, "status": "incompatible", "delta": None}
    delta = {k: candidate["condition"][k] - baseline["condition"][k] for k in ("losses", "recoveries")}
    return {**result, "status": "comparable", "delta": delta}


def validate_goal(goal):
    fields = {"schema", "source", "scenario", "period_ms", "slots", "signal", "at_least", "events"}
    if goal.keys() != fields or goal["schema"] != "claw.goal.v1":
        raise ValueError("expected claw.goal.v1 with source, scenario, period_ms, slots, signal, at_least and events")
    integer(goal, "period_ms", 1, 60000)
    slots = integer(goal, "slots", 2, 4096)
    events = goal["events"]
    if not isinstance(events, list) or not events:
        raise ValueError("expected a nonempty list of confirmation events")
    successors = {None: ("met", "unmet"), "unmet": ("met",), "met": ("lost",),
                  "lost": ("restored",), "restored": ("lost",)}
    previous = None
    earliest = 1
    for index, step in enumerate(events):
        if (not isinstance(step, dict) or step.keys() != {"event", "earliest_slot", "latest_slot"}
                or step["event"] not in successors[previous]):
            raise ValueError(f"invalid confirmation event at index {index}, expected {successors[previous]}")
        low = integer(step, "earliest_slot", 1, slots - 1)
        high = integer(step, "latest_slot", low, slots - 1)
        if earliest > high:
            raise ValueError(f"event at index {index} leaves too few slots for two-frame confirmation")
        # Each transition needs two new frames after the preceding confirmation.
        earliest = max(earliest, low) + 2
        previous = step["event"]


def check(args):
    goal, digest = read_json(args.goal)
    validate_goal(goal)
    events = []
    trial = load_trial(args.trace, ThresholdWatch(goal["signal"], goal["at_least"], events.append))
    for key in ("source", "scenario", "period_ms", "slots"):
        if goal[key] != trial[key]:
            raise ValueError(f"goal {key} differs from trial: expected {goal[key]!r}, got {trial[key]!r}")
    result = {"goal_sha256": digest, "trial": trial, "events": events}
    if issue := trial["condition"].get("reason"):
        return {**result, "status": "inconclusive", "reason": issue}
    for index, (expected, observed) in enumerate(zip_longest(goal["events"], events)):
        if expected is None:
            reason = "unexpected_event"
        elif observed is None:
            reason = "missing_event"
        elif observed["event"] != expected["event"]:
            reason = "wrong_event"
        elif not expected["earliest_slot"] <= observed["slot"] <= expected["latest_slot"]:
            reason = "outside_window"
        else:
            continue
        return {**result, "status": "mismatch", "reason": reason, "index": index,
                "expected": expected, "observed": observed}
    return {**result, "status": "matched"}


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
    verify = commands.add_parser("check", help="check a recorded trace against ordered confirmation windows")
    verify.add_argument("trace", type=Path)
    verify.add_argument("--goal", required=True, type=Path, help="claw.goal.v1 JSON file")
    args = parser.parse_args(argv)
    try:
        if args.command == "record":
            emit(record(args))
        elif args.command == "list":
            emit([load_trial(path.with_name(path.name.removesuffix(SUFFIX)))
                  for path in sorted(args.directory.iterdir()) if path.name.endswith(SUFFIX)])
        else:
            result = check(args) if args.command == "check" else compare(args)
            emit(result)
            return 0 if result["status"] in ("matched", "comparable") else 1
    except (OSError, ValueError, OverflowError, RecursionError) as error:
        parser.error(str(error))
    return 0


if __name__ == "__main__":
    sys.exit(main())
