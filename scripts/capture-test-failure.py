"""Retain one announced estop fixture before its disposable Linux container exits."""

import argparse
import contextlib
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import socket
import stat
import tempfile
import uuid

PREFIX = "claw-runtime-facade-estop-"
MAX_ENTRIES = 512
MAX_BYTES = 32 * 1024 * 1024


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def preserve_fixture(log_path, output, temporary_root):
    match = re.search(
        r"^preserved failed estop fixture: (.+)$",
        log_path.read_text(errors="replace"),
        re.MULTILINE,
    )
    if match is None:
        return {"state": "NotAvailable", "reason": "the test did not identify a generated fixture"}
    source = Path(match.group(1).strip())
    temporary_root = temporary_root.resolve()
    if (
        source.is_symlink()
        or (os.name == "nt" and source.is_junction())
        or not source.is_dir()
        or source.parent.resolve() != temporary_root
        or not source.name.startswith(PREFIX)
    ):
        raise ValueError("failure source must be the test's native temporary directory")
    uuid.UUID(source.name[len(PREFIX):])
    source = source.resolve(strict=True)
    target = output / "estop-saturation-first"
    if target.exists():
        return {"state": "RetainedExisting", "path": str(target)}
    files, skipped = [], []
    entries = total = 0
    for path in source.rglob("*"):
        entries += 1
        if entries > MAX_ENTRIES:
            raise ValueError("failure fixture exceeds 512 entries")
        mode = path.lstat().st_mode
        if stat.S_ISLNK(mode) or (os.name == "nt" and path.is_junction()):
            raise ValueError("a generated fixture contains a link")
        if stat.S_ISREG(mode):
            length = path.stat().st_size
            total += length
            if total > MAX_BYTES:
                raise ValueError("failure fixture exceeds 32 MiB")
            files.append((path, path.relative_to(source), length, digest(path)))
        elif not stat.S_ISDIR(mode):
            skipped.append(path.relative_to(source).as_posix())
    staging = output / "estop-saturation-first.partial"
    staging.mkdir()
    for path, relative, length, expected in files:
        destination = staging / "fixture" / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(path, destination)
        if (
            destination.stat().st_size != length
            or digest(destination) != expected
            or digest(path) != expected
        ):
            raise ValueError("the failed fixture changed while being retained")
    inventory = [
        {"path": relative.as_posix(), "bytes": length, "sha256": expected}
        for _, relative, length, expected in files
    ]
    manifest = {
        "source": str(source),
        "files": inventory,
        "skipped_nonregular": skipped,
        "logical_bytes": total,
        "product_tests": 0,
    }
    (staging / "capture-manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    staging.rename(target)
    return {
        "state": "Preserved",
        "path": str(target),
        "files": len(files),
        "logical_bytes": total,
        "manifest_sha256": digest(target / "capture-manifest.json"),
    }


def self_test():
    checks = []
    with tempfile.TemporaryDirectory(prefix="estop-cap-") as name:
        temporary = Path(name).resolve()
        output = temporary / "output"
        output.mkdir()
        source = temporary / (PREFIX + str(uuid.uuid4()))
        source.mkdir()
        (source / "memory.db").write_bytes(b"synthetic database")
        (source / "memory.db-wal").write_bytes(b"synthetic WAL")
        peer = socket.socket(socket.AF_UNIX)
        try:
            # The generated fixture can exceed the Unix socket pathname limit.
            with contextlib.chdir(source):
                peer.bind("peer.sock")
        finally:
            peer.close()
        log = temporary / "failure.log"
        log.write_text(f"preserved failed estop fixture: {source}\n")
        result = preserve_fixture(log, output, temporary)
        assert result["state"] == "Preserved" and result["files"] == 2
        assert not (output / "estop-saturation-first/fixture/peer.sock").exists()
        checks.append("regular database/WAL copied and sockets skipped")
        original = digest(output / "estop-saturation-first/capture-manifest.json")
        assert preserve_fixture(log, output, temporary)["state"] == "RetainedExisting"
        assert digest(output / "estop-saturation-first/capture-manifest.json") == original
        checks.append("existing first failure not replaced")

        def rejected(label):
            try:
                preserve_fixture(log, fresh, temporary)
            except (ValueError, FileExistsError):
                checks.append(label)
            else:
                raise AssertionError(label)

        fresh = temporary / "fresh-output"
        fresh.mkdir()
        log.write_text(f"preserved failed estop fixture: {temporary.parent / source.name}\n")
        rejected("foreign source rejected")
        log.write_text("test failed before a fixture was identified\n")
        assert preserve_fixture(log, fresh, temporary)["state"] == "NotAvailable"
        checks.append("absent source does not fabricate a capture")
        nondirectory = temporary / (PREFIX + str(uuid.uuid4()))
        nondirectory.write_bytes(b"not a fixture directory")
        log.write_text(f"preserved failed estop fixture: {nondirectory}\n")
        rejected("nondirectory source rejected")
        log.write_text(f"preserved failed estop fixture: {source}\n")
        (source / "foreign-link").symlink_to(log)
        rejected("linked fixture refused before publication")
        (source / "foreign-link").unlink()
        large = source / "oversized.db"
        with large.open("wb") as file:
            file.truncate(MAX_BYTES + 1)
        rejected("oversized fixture refused before copying")
        assert not (fresh / "estop-saturation-first.partial").exists()
        large.unlink()
        for index in range(MAX_ENTRIES):
            (source / f"empty-{index}").touch()
        rejected("entry count bounded before publication")
        assert not (fresh / "estop-saturation-first.partial").exists()
        for index in range(MAX_ENTRIES):
            (source / f"empty-{index}").unlink()
        (fresh / "estop-saturation-first.partial").mkdir()
        rejected("partial publication preserved without overwrite")
    print(json.dumps({"checks_passed": len(checks), "checks": checks, "product_tests": 0}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--log", type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    if args.self_test:
        if args.log or args.output:
            parser.error("self-test does not accept capture paths")
        self_test()
    else:
        if args.log is None or args.output is None:
            parser.error("capture requires --log and --output")
        print(json.dumps(preserve_fixture(args.log, args.output, Path(tempfile.gettempdir()))))
