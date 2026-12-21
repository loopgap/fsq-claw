"""Move an owned build cache to native storage and guard its combined quota."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import time


BUDGET = 28_000_000_000
OWNER = ".fsq-claw-verification-cache-owner"
VOLUME = ".fsq-claw-verification-cache-volume"
MIGRATING = ".fsq-claw-verification-cache-migrating"
JOURNAL = ".fsq-claw-verification-cache-migration.jsonl"
TRANSFER = ".fsq-claw-verification-cache-transfer"


def files(root):
    pending = [root]
    while pending:
        directory = pending.pop()
        if not stat.S_ISDIR(directory.lstat().st_mode):
            raise ValueError(f"cache path is not a plain directory: {directory}")
        for entry in directory.iterdir():
            mode = entry.lstat().st_mode
            if stat.S_ISDIR(mode):
                pending.append(entry)
            elif stat.S_ISREG(mode):
                yield entry
            else:
                raise ValueError(f"cache contains a link or special file: {entry}")


def size(*roots):
    return sum(path.stat().st_size for root in roots for path in files(root))


def within_budget(amount):
    if amount > BUDGET:
        raise ValueError(f"verification cache uses {amount} logical bytes, exceeding {BUDGET}")


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def sync_directory(directory):
    descriptor = os.open(directory, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def publish(path, body):
    temporary = path.with_name(path.name + ".tmp")
    if temporary.is_symlink() or (temporary.exists() and not stat.S_ISREG(temporary.lstat().st_mode)):
        raise ValueError(f"invalid cache publication path: {temporary}")
    with temporary.open("wb") as stream:
        stream.write(body)
        stream.flush()
        os.fsync(stream.fileno())
    os.replace(temporary, path)
    sync_directory(path.parent)


def read_plain(path, limit=65536):
    if not stat.S_ISREG(path.lstat().st_mode) or path.stat().st_size > limit:
        raise ValueError(f"invalid cache record: {path}")
    return path.read_text(encoding="utf-8")


def descriptor(control):
    lines = read_plain(control / VOLUME).splitlines()
    if len(lines) != 4 or lines[0] != "fsq-claw-verification-volume-v1":
        raise ValueError("invalid native cache descriptor")
    return lines


def validate_native(control, native):
    lines = descriptor(control)
    expected = f"fsq-claw-verification-cache-v1\n{lines[1]}\n{lines[2]}\n"
    if read_plain(control / OWNER) != expected or read_plain(native / OWNER) != expected:
        raise ValueError("native cache owner differs from the registered control root")
    if (control / MIGRATING).exists():
        raise ValueError("cache migration has not completed")
    if any((control / part).exists() for part in ("cargo", "target")):
        raise ValueError("legacy cache data remains after native cache registration")
    for part in ("cargo", "target"):
        if not stat.S_ISDIR((native / part).lstat().st_mode):
            raise ValueError(f"native cache is missing {part}")


def probe(control, native, control_bytes=None):
    """Check native timestamp fidelity and actual Cargo artifact reuse first."""
    baseline = size(control) if control_bytes is None else control_bytes
    if baseline < 0:
        raise ValueError("negative source cache measurement")
    within_budget(baseline + size(native))
    with tempfile.TemporaryDirectory(prefix=".cache-probe-", dir=native) as destination, \
            tempfile.TemporaryDirectory(prefix=".cache-probe-", dir=control) as source:
        destination, source = Path(destination), Path(source)
        stamp = destination / "timestamp"
        stamp.write_bytes(b"native cache metadata")
        expected = 1700000000123456789
        os.utime(stamp, ns=(expected, expected))
        if stamp.stat().st_mtime_ns != expected:
            raise ValueError("native cache does not preserve sub-second timestamps")
        (source / "src").mkdir()
        (source / "library/src").mkdir(parents=True)
        (source / "Cargo.toml").write_text('[package]\nname="cache-probe"\nversion="0.0.0"\nedition="2024"\n[dependencies]\ncache-library={path="library"}\n[workspace]\n')
        (source / "library/Cargo.toml").write_text('[package]\nname="cache-library"\nversion="0.0.0"\nedition="2024"\n')
        (source / "library/src/lib.rs").write_text("pub fn value() -> u32 { 7 }\n")
        (source / "src/main.rs").write_text("fn main() { assert_eq!(cache_library::value(), 7); }\n")
        command = ["cargo", "check", "--offline", "--message-format=json", "--manifest-path", str(source / "Cargo.toml")]
        environment = dict(os.environ, CARGO_TARGET_DIR=str(destination / "target"), CARGO_BUILD_JOBS="2")
        samples = []
        for attempt in range(4):
            started = time.monotonic_ns()
            result = subprocess.run(command + (["--locked"] if attempt else []), env=environment,
                                    capture_output=True, text=True, timeout=120)
            artifacts = [item for line in result.stdout.splitlines()
                         if (item := json.loads(line)).get("reason") == "compiler-artifact"]
            if result.returncode or len(artifacts) != 2 or (attempt and not all(item["fresh"] for item in artifacts)):
                raise ValueError(f"small Cargo cache probe failed at attempt {attempt}: {result.stderr}")
            within_budget(baseline + size(source, native))
            samples.append({"attempt": attempt, "duration_ms": (time.monotonic_ns() - started) / 1e6,
                            "fresh_artifacts": sum(item["fresh"] for item in artifacts)})
        return {"mtime_ns": stamp.stat().st_mtime_ns, "cargo": samples}


def migrate(control, native, repository, root_identity, volume, receipt):
    expected = f"fsq-claw-verification-cache-v1\n{repository}\n{root_identity}\n"
    if read_plain(control / OWNER) != expected:
        raise ValueError("source cache owner mismatch")
    identity = {"schema": 1, "repository": repository, "root": root_identity, "volume": volume}
    state_path = control / MIGRATING
    registered = (control / VOLUME).exists() and not state_path.exists()
    if state_path.exists():
        state = json.loads(read_plain(state_path))
        if any(state.get(key) != value for key, value in identity.items()):
            raise ValueError("migration belongs to a different cache or volume")
    elif registered:
        if descriptor(control) != ["fsq-claw-verification-volume-v1", repository, root_identity, volume]:
            raise ValueError("registered native cache belongs to a different identity")
        validate_native(control, native)
        state = identity | {"active": None}
    else:
        if any(native.iterdir()) or (control / VOLUME).exists():
            raise ValueError("new native destination must be empty and source unregistered")
        state = identity | {"active": None}
        within_budget(size(control, native) + 8192)
        publish(state_path, json.dumps(state).encode())
        publish(native / OWNER, expected.encode())
    if not (native / OWNER).exists():
        if any(native.iterdir()):
            raise ValueError("native destination has no owner")
        publish(native / OWNER, expected.encode())
    if read_plain(native / OWNER) != expected:
        raise ValueError("native destination owner mismatch")
    recorded = {}
    journal_path = control / JOURNAL
    if not journal_path.exists():
        if registered:
            raise ValueError("registered native cache has no migration journal")
        with journal_path.open("xb") as stream:
            stream.flush()
            os.fsync(stream.fileno())
        sync_directory(control)
    if journal_path.exists():
        for line in read_plain(journal_path, 64 * 1024**2).splitlines():
            item = json.loads(line)
            relative = Path(item["path"])
            if relative.is_absolute() or ".." in relative.parts or relative.parts[0] not in ("cargo", "target"):
                raise ValueError("invalid migration journal path")
            recorded[item["path"]] = item
    for relative, item in recorded.items():
        path = native / relative
        if not path.exists() or not stat.S_ISREG(path.lstat().st_mode) or digest(path) != item["sha256"]:
            raise ValueError(f"previously migrated file changed or is missing: {relative}")
    for path in files(native):
        relative = path.relative_to(native).as_posix()
        if relative == OWNER or relative == TRANSFER:
            continue
        if relative not in recorded and not (control / relative).is_file():
            raise ValueError(f"unrecognized native cache file: {relative}")
    temporary = native / TRANSFER
    if temporary.exists():
        active = state.get("active")
        if not active or digest(control / active["path"]) != active["sha256"]:
            raise ValueError("interrupted transfer has no unchanged recovery source")
        temporary.unlink()
        sync_directory(native)
    used = size(control, native)
    within_budget(used)
    moved = 0
    for part in ("cargo", "target"):
        (native / part).mkdir(exist_ok=True)
        for source in files(control / part) if (control / part).exists() else []:
            relative = source.relative_to(control).as_posix()
            metadata = source.stat()
            item = {"path": relative, "bytes": metadata.st_size, "sha256": digest(source),
                    "mtime_ns": metadata.st_mtime_ns, "mode": stat.S_IMODE(metadata.st_mode)}
            destination = native / relative
            destination.parent.mkdir(parents=True, exist_ok=True)
            if destination.exists():
                if digest(destination) != item["sha256"] or destination.stat().st_size != item["bytes"]:
                    raise ValueError(f"migration copy differs from retained source: {relative}")
            else:
                record = (json.dumps(item, separators=(",", ":")) + "\n").encode()
                within_budget(used + item["bytes"] + len(record) + 8192)
                state["active"] = item
                publish(state_path, json.dumps(state).encode())
                with source.open("rb") as incoming, temporary.open("xb") as outgoing:
                    shutil.copyfileobj(incoming, outgoing, length=1024**2)
                    outgoing.flush()
                    os.fchmod(outgoing.fileno(), item["mode"])
                    os.utime(temporary, ns=(metadata.st_atime_ns, item["mtime_ns"]))
                    os.fsync(outgoing.fileno())
                if digest(temporary) != item["sha256"] or temporary.stat().st_mtime_ns != item["mtime_ns"]:
                    raise ValueError(f"migration bytes or timestamp mismatch: {relative}")
                os.replace(temporary, destination)
                sync_directory(destination.parent)
                used += item["bytes"]
            if digest(source) != item["sha256"] or source.stat().st_mtime_ns != item["mtime_ns"]:
                raise ValueError(f"source changed during migration: {relative}")
            if relative not in recorded:
                record = (json.dumps(item, separators=(",", ":")) + "\n").encode()
                within_budget(used + len(record) + 8192)
                with journal_path.open("ab") as stream:
                    stream.write(record)
                    stream.flush()
                    os.fsync(stream.fileno())
                sync_directory(control)
                recorded[relative] = item
                used += len(record)
            source.unlink()
            sync_directory(source.parent)
            used -= item["bytes"]
            moved += 1
        source_part = control / part
        if source_part.exists():
            directories = [path for path in source_part.rglob("*") if path.is_dir()]
            for directory in sorted(directories, key=lambda path: len(path.parts), reverse=True):
                directory.rmdir()
            source_part.rmdir()
            sync_directory(control)
    registration = f"fsq-claw-verification-volume-v1\n{repository}\n{root_identity}\n{volume}\n"
    within_budget(size(control, native) + len(registration) + 8192)
    if not registered:
        publish(control / VOLUME, registration.encode())
        state_path.unlink()
        sync_directory(control)
    validate_native(control, native)
    total = size(control, native)
    within_budget(total)
    result = identity | {"files": len(recorded), "moved_this_run": moved, "combined_bytes": total,
                         "journal_sha256": digest(journal_path)}
    publish(receipt, json.dumps(result, indent=2).encode())
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("probe", "migrate", "run"))
    parser.add_argument("--control", type=Path, required=True)
    parser.add_argument("--native", type=Path, required=True)
    parser.add_argument("--repository")
    parser.add_argument("--root-identity")
    parser.add_argument("--volume")
    parser.add_argument("--receipt", type=Path)
    parser.add_argument("--control-bytes", type=int)
    parser.add_argument("--allow-over-budget", action="store_true",
                        help="for run mode only, measure cache usage without enforcing the size cap")
    arguments, command = parser.parse_known_args()
    if arguments.mode != "run" and (command or arguments.allow_over_budget):
        parser.error("unexpected command arguments")
    started = arguments.mode != "run"
    try:
        if arguments.mode == "probe":
            print(json.dumps(probe(arguments.control, arguments.native, arguments.control_bytes)))
        elif arguments.mode == "migrate":
            if not all((arguments.repository, arguments.root_identity, arguments.volume, arguments.receipt)):
                raise ValueError("migration requires the exact cache/volume identity and receipt path")
            print(json.dumps(migrate(arguments.control, arguments.native, arguments.repository,
                                     arguments.root_identity, arguments.volume, arguments.receipt)))
        else:
            if command[:1] == ["--"]:
                command = command[1:]
            if not command:
                raise ValueError("cache guard requires a command")
            validate_native(arguments.control, arguments.native)
            before_bytes = size(arguments.control, arguments.native)
            if not arguments.allow_over_budget:
                within_budget(before_bytes)
            started = True
            result = subprocess.run(command, check=False)
            validate_native(arguments.control, arguments.native)
            after_bytes = size(arguments.control, arguments.native)
            if not arguments.allow_over_budget:
                within_budget(after_bytes)
            return result.returncode
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
        print(f"[{'Fail' if started else 'NotRun'}] native verification cache: {error}", file=sys.stderr)
        return 1 if started else 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
