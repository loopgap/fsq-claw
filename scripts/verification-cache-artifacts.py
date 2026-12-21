"""Compress and retire exact generated test ELFs from the owned verification cache.

The caller must hold the sole cache-writer role and prove there are no consumers.
Archives remain inside the jointly measured control/native 28 GB budget.
"""
from __future__ import annotations

import argparse
import gzip
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import stat
import tarfile

GUARD = runpy.run_path(str(Path(__file__).with_name("verification-cache.py")))
RESERVE = 64 * 1024


def require(condition, message):
    if not condition:
        raise ValueError(message)


def plain(path, directory=False):
    require(path.is_absolute(), "absolute paths required")
    for ancestor in reversed((path, *path.parents)):
        info = ancestor.lstat()
        require(not stat.S_ISLNK(info.st_mode) and not getattr(info, "st_file_attributes", 0) & 0x400,
                f"linked path refused: {ancestor}")
        expected = stat.S_ISDIR if directory or ancestor != path else stat.S_ISREG
        require(expected(info.st_mode), f"wrong file type: {ancestor}")
    require(path == path.resolve(strict=True), "resolved canonical paths required")
    return path.lstat()


def identity(info):
    return tuple(getattr(info, field) for field in
                 ("st_dev", "st_ino", "st_nlink", "st_size", "st_mtime_ns", "st_mode"))


def sync_directory(path):
    if os.name != "nt":
        GUARD["sync_directory"](path)


def write_new(path, value):
    with path.open("xb") as output:
        output.write(json.dumps(value, ensure_ascii=False, sort_keys=True).encode() + b"\n")
        output.flush()
        os.fsync(output.fileno())
    sync_directory(path.parent)


class LimitedWriter:
    def __init__(self, stream, limit):
        self.stream, self.limit, self.amount = stream, limit, 0

    def write(self, data):
        require(self.amount + len(data) <= self.limit, "compressed archive exceeds its byte cap")
        count = self.stream.write(data)
        self.amount += count
        return count

    def flush(self):
        self.stream.flush()


def verify_archive(archive, record):
    with tarfile.open(archive, "r:gz") as stored:
        members = stored.getmembers()
        require(len(members) == 1, "archive must contain exactly one member")
        member = members[0]
        seconds, nanos = divmod(record["mtimeNs"], 1_000_000_000)
        require(member.isfile() and member.name == record["path"]
                and member.size == record["bytes"] and member.mode == record["mode"]
                and member.pax_headers.get("FSQ.mtimeNs") == str(record["mtimeNs"])
                and member.pax_headers.get("mtime") == f"{seconds}.{nanos:09d}",
                "archive metadata mismatch")
        with stored.extractfile(member) as stream:
            require(hashlib.file_digest(stream, "sha256").hexdigest() == record["sha256"],
                    "archive readback hash mismatch")


def checked_source(native, record):
    relative = record["path"]
    require(isinstance(relative, str) and len(relative) <= 255
            and re.fullmatch(r"target/debug/deps/[A-Za-z_][A-Za-z0-9_-]*-[0-9a-f]{16}", relative),
            "only explicit generated test ELF paths are allowed")
    path = native / relative
    info = plain(path)
    require(info.st_nlink == 1 and info.st_size == record["bytes"]
            and info.st_mtime_ns == record["mtimeNs"] and stat.S_IMODE(info.st_mode) == record["mode"],
            "source metadata mismatch")
    with path.open("rb") as stream:
        require(identity(os.fstat(stream.fileno())) == identity(info), "source identity changed")
        require(stream.read(4) == b"\x7fELF", "source is not an ELF")
        stream.seek(0)
        require(hashlib.file_digest(stream, "sha256").hexdigest() == record["sha256"],
                "source hash mismatch")
    require(identity(plain(path)) == identity(info), "source changed during validation")
    return path, info


def retire(control, native, plan_path):
    plain(control, directory=True)
    plain(native, directory=True)
    require(control != native and not control.is_relative_to(native) and not native.is_relative_to(control),
            "cache roots must be disjoint")
    GUARD["validate_native"](control, native)
    plain(plan_path)
    raw = plan_path.read_bytes()
    require(len(raw) <= 16 * 1024, "plan exceeds metadata bound")
    plan = json.loads(raw)
    records, cap = plan["records"], plan["maxArchiveBytes"]
    require(isinstance(cap, int) and not isinstance(cap, bool) and cap > 0, "invalid archive cap")
    require(0 < len(records) <= 16 and len({row["path"] for row in records}) == len(records),
            "empty, oversized or duplicate plan")
    require(all(set(row) <= {"path", "bytes", "mtimeNs", "mode", "sha256", "namespace"}
                and re.fullmatch(r"[0-9a-f]{64}", row["sha256"]) for row in records),
            "invalid record fields")
    for record in records:
        checked_source(native, record)
    used = GUARD["size"](control, native)
    require(used + cap + RESERVE <= GUARD["BUDGET"], "insufficient budget for archive and metadata")
    parent = control / "retired-test-artifacts"
    if parent.exists():
        plain(parent, directory=True)
    else:
        parent.mkdir()
        sync_directory(control)
    destination = parent / hashlib.sha256(raw).hexdigest()
    destination.mkdir()  # Existing attempts, including failed ones, cannot replay.
    sync_directory(parent)
    write_new(destination / "plan.json", plan)
    journal = destination / "journal.jsonl"
    journal.touch(exist_ok=False)
    retired = []
    try:
        for index, record in enumerate(records):
            require(GUARD["size"](control, native) + cap + RESERVE <= GUARD["BUDGET"],
                    "insufficient budget before next archive")
            source, before = checked_source(native, record)
            archive = destination / f"{index:02d}.tar.gz"
            with source.open("rb") as incoming, archive.open("xb") as output:
                require(identity(os.fstat(incoming.fileno())) == identity(before), "source identity changed")
                with gzip.GzipFile(fileobj=LimitedWriter(output, cap), mode="wb", mtime=0) as compressed:
                    with tarfile.open(fileobj=compressed, mode="w|", format=tarfile.PAX_FORMAT) as bundle:
                        member = tarfile.TarInfo(record["path"])
                        member.size, member.mode = record["bytes"], record["mode"]
                        seconds, nanos = divmod(record["mtimeNs"], 1_000_000_000)
                        member.mtime = seconds
                        member.pax_headers = {"mtime": f"{seconds}.{nanos:09d}",
                                              "FSQ.mtimeNs": str(record["mtimeNs"])}
                        bundle.addfile(member, incoming)
                output.flush()
                os.fsync(output.fileno())
            sync_directory(destination)
            verify_archive(archive, record)
            restore = {"record": record, "archive": archive.name,
                       "archiveSha256": GUARD["digest"](archive),
                       "rollback": "Stop consumers; restore only absent paths from this verified archive. "
                                   "Verify SHA-256, mode and nanosecond mtime; reject conflicting newer files."}
            write_new(destination / f"{index:02d}.restore.json", restore)
            _, final = checked_source(native, record)
            require(identity(final) == identity(before), "source replaced before retirement")
            with journal.open("ab") as log:
                log.write((json.dumps({"state": "prepared", "path": record["path"]}) + "\n").encode())
                log.flush()
                os.fsync(log.fileno())
                source.unlink()
                retired.append(record["path"])
                sync_directory(source.parent)
                log.write((json.dumps({"state": "retired", "path": record["path"]}) + "\n").encode())
                log.flush()
                os.fsync(log.fileno())
        result = {"status": "Pass", "retired": retired, "beforeBytes": used,
                  "afterBytes": GUARD["size"](control, native), "planSha256": destination.name}
        require(result["afterBytes"] + RESERVE <= GUARD["BUDGET"], "postflight exceeds budget")
    except BaseException as error:
        write_new(destination / "receipt.json", {"status": "Fail", "retired": retired,
                                                 "error": f"{type(error).__name__}: {error}"})
        raise
    write_new(destination / "receipt.json", result)
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for argument in ("control", "native", "plan"):
        parser.add_argument("--" + argument, type=Path, required=True)
    args = parser.parse_args()
    print(json.dumps(retire(args.control, args.native, args.plan)))
