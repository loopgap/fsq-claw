"""Owned external Cargo target lifecycle shared by the Python quality entry points."""
from __future__ import annotations

import datetime as dt
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import tempfile
import uuid

MARKER = ".fsq-claw-cargo-target-owner.json"
TASK_ID = "fsq-claw-action-software"
BUDGET = 28_000_000_000


def _path(value):
    return Path(os.path.abspath(value))


def _reparse(path):
    try:
        info = path.lstat()
    except FileNotFoundError:
        return False
    return stat.S_ISLNK(info.st_mode) or bool(getattr(info, "st_file_attributes", 0) & 0x400)


def _plain_chain(path):
    for part in (path, *path.parents):
        if _reparse(part):
            raise ValueError(f"Cargo target path must not traverse a reparse point: {part}")
        if part.exists() and not part.is_dir():
            raise ValueError(f"Cargo target path is not a directory: {part}")


def resolve_target(repository_root, requested=None, environ=None):
    """Resolve the original external default; explicit arguments precede the environment."""
    environment = os.environ if environ is None else environ
    root = _path(repository_root)
    candidate = requested or environment.get("CARGO_TARGET_DIR") or (
        Path(tempfile.gettempdir()) / "fsq-claw-cargo-target-action-software")
    if "\n" in str(candidate) or "\r" in str(candidate):
        raise ValueError("Cargo target must be a single-line path")
    candidate = _path(candidate if Path(candidate).is_absolute() else root / candidate)
    if (candidate == root or root in candidate.parents or candidate in root.parents or
            candidate.parent == candidate):
        raise ValueError(f"Cargo target directory must be outside the repository: {candidate}")
    _plain_chain(candidate)
    return candidate


def _digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def read_marker(target):
    path = Path(target) / MARKER
    if _reparse(path) or not path.is_file():
        raise ValueError(f"Cargo target directory has no plain ownership marker: {target}")
    if path.stat().st_size > 65536:
        raise ValueError(f"Cargo target ownership marker is unexpectedly large: {path}")
    try:
        value = json.loads(path.read_text(encoding="utf-8-sig"))
    except (ValueError, UnicodeError) as error:
        raise ValueError(f"Cargo target ownership marker is invalid: {path}") from error
    if not isinstance(value, dict):
        raise ValueError(f"Cargo target ownership marker is not an object: {path}")
    return value


def assert_owner(marker, target, repository_root):
    if (marker.get("schemaVersion") != 1 or marker.get("taskId") != TASK_ID or
            any(not isinstance(marker.get(key), str) or not marker[key].strip()
                for key in ("repositoryRoot", "targetPath"))):
        raise ValueError("Cargo target ownership marker has invalid owner fields")
    if (os.path.normcase(str(_path(marker["repositoryRoot"]))) != os.path.normcase(str(_path(repository_root))) or
            os.path.normcase(str(_path(marker["targetPath"]))) != os.path.normcase(str(_path(target)))):
        raise ValueError(f"Cargo target ownership marker does not match this repository/task: {target}")


def assert_run(marker, target, repository_root, head, lock_hash):
    assert_owner(marker, target, repository_root)
    if (not re.fullmatch(r"(?:[0-9a-fA-F]{40}|[0-9a-fA-F]{64})", str(marker.get("initialHead", ""))) or
            not re.fullmatch(r"[0-9a-fA-F]{64}", str(marker.get("cargoLockSha256", "")))):
        raise ValueError("Cargo target ownership marker has invalid HEAD or Cargo.lock evidence")
    if marker["initialHead"] != head or marker["cargoLockSha256"] != lock_hash:
        raise ValueError("Cargo target inputs changed; use --reuse-cargo-target or --cleanup-cargo-target")


def measure(target):
    """Measure logical bytes once, refusing links, junctions and special files."""
    target = Path(target)
    _plain_chain(target)
    if not target.is_dir():
        raise ValueError(f"Cargo target does not exist: {target}")
    total, pending = 0, [target]
    while pending:
        for child in pending.pop().iterdir():
            if _reparse(child):
                raise ValueError(f"Cargo target contains a reparse point: {child}")
            info = child.lstat()
            if stat.S_ISDIR(info.st_mode):
                pending.append(child)
            elif stat.S_ISREG(info.st_mode):
                total += info.st_size
            else:
                raise ValueError(f"Cargo target contains a special file: {child}")
    return total


def assert_budget(amount, budget=BUDGET):
    if not isinstance(amount, int) or amount < 0 or amount > budget:
        raise ValueError(f"Cargo target uses {amount} logical bytes, exceeding the {budget}-byte budget")


def remove_owned(target, repository_root, keep_root=False):
    """Remove only the exact, external, marker-owned directory after a plain-tree check."""
    target = resolve_target(repository_root, target, {})
    if not target.exists():
        return
    assert_owner(read_marker(target), target, repository_root)
    measure(target)
    if keep_root or os.path.ismount(target):
        for child in target.iterdir():
            if child.is_dir():
                shutil.rmtree(child)
            else:
                child.unlink()
    else:
        shutil.rmtree(target)


def _publish_marker(target, marker, previous_hash=None):
    path = target / MARKER
    temporary = target / f".{MARKER}.{uuid.uuid4().hex}.tmp"
    try:
        with temporary.open("x", encoding="utf-8", newline="\n") as stream:
            json.dump(marker, stream, ensure_ascii=False, indent=2)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
        if previous_hash is None:
            os.link(temporary, path)
        else:
            if _reparse(path) or _digest(path) != previous_hash:
                raise ValueError("Cargo target marker changed during cache handoff")
            os.replace(temporary, path)
    finally:
        temporary.unlink(missing_ok=True)


def initialize(target, repository_root, head, lock_hash, cleanup=False, reuse=False, allow_empty=False):
    """Preserve schema-1 ownership and explicit cache handoff/cleanup behavior."""
    if cleanup and reuse:
        raise ValueError("Choose either --reuse-cargo-target or --cleanup-cargo-target, not both")
    target = resolve_target(repository_root, target, {})
    previous = None
    if target.exists() and (not allow_empty or any(target.iterdir())):
        marker = read_marker(target)
        assert_owner(marker, target, repository_root)
        if cleanup:
            remove_owned(target, repository_root)
        else:
            if reuse:
                assert_run(marker, target, repository_root, marker.get("initialHead"), marker.get("cargoLockSha256"))
                if marker["initialHead"] != head or marker["cargoLockSha256"] != lock_hash:
                    before_hash = _digest(target / MARKER)
                    previous = dict(marker)
                    marker = dict(marker, initialHead=head, cargoLockSha256=lock_hash)
                    assert_run(marker, target, repository_root, head, lock_hash)
                    _publish_marker(target, marker, before_hash)
            assert_run(marker, target, repository_root, head, lock_hash)
            return _provenance(target, marker, previous)
    target.mkdir(parents=True, exist_ok=True)
    _plain_chain(target)
    marker = {"schemaVersion": 1, "repositoryRoot": str(_path(repository_root)), "taskId": TASK_ID,
              "targetPath": str(target), "initialHead": head, "cargoLockSha256": lock_hash,
              "createdUtc": dt.datetime.now(dt.timezone.utc).isoformat()}
    assert_run(marker, target, repository_root, head, lock_hash)
    _publish_marker(target, marker)
    return _provenance(target, marker, previous)


def _provenance(target, marker, previous):
    return {"resolvedPath": str(target), "markerPath": str(target / MARKER),
            "markerSha256": _digest(target / MARKER), "finalMarkerSha256": None,
            "markerStable": None, "marker": marker, "previousMarker": previous,
            "initialBytes": None, "finalBytes": None, "budgetBytes": BUDGET, "status": "Prepared"}


def finalize(provenance, repository_root, head, lock_hash):
    target = resolve_target(repository_root, provenance["resolvedPath"], {})
    assert_run(read_marker(target), target, repository_root, head, lock_hash)
    provenance["finalMarkerSha256"] = _digest(target / MARKER)
    provenance["markerStable"] = provenance["markerSha256"] == provenance["finalMarkerSha256"]
    if not provenance["markerStable"]:
        raise ValueError("Cargo target ownership marker changed during the quality run")
    provenance["status"] = "Pass"
    return provenance
