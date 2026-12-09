"""Move an explicitly named, idle verification cache to its registered Docker volume.

The journal, transfer checks and 8 GiB budget remain in verification-cache.py.
This host adapter validates consumers and mounts; it never prunes or removes a
volume and failed migration keeps both endpoints available for the same resume.
"""
from __future__ import annotations

import argparse
import csv
import importlib.util
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import uuid


ROOT = Path(__file__).resolve().parents[1]


def sibling(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), ROOT / "scripts" / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


_CONTAINER = sibling("quality-container")
_CACHE = _CONTAINER._CACHE


def managed_receipt(repository, requested):
    requested = Path(requested)
    if ".." in requested.parts:
        raise ValueError("migration receipt cannot contain a parent path")
    path = requested if requested.is_absolute() else repository / requested
    path = Path(os.path.abspath(path))
    try:
        path.relative_to(repository / ".tmp")
    except ValueError as error:
        raise ValueError("migration receipt must remain inside the managed .tmp directory") from error
    if path == repository / ".tmp":
        raise ValueError("migration receipt must be a file inside .tmp")
    _CONTAINER._assert_plain_chain(path.parent)
    if path.exists() or _CONTAINER._is_reparse(path):
        raise FileExistsError(f"migration receipt already exists: {path}")
    return path


def assert_no_consumers(docker, *, runner=subprocess.run, windows=None):
    active = _CONTAINER._docker(docker, "ps", "--quiet")
    if active.returncode or active.stdout.strip():
        raise ValueError("stop Docker cache consumers before migration")
    windows = os.name == "nt" if windows is None else windows
    command = ["tasklist", "/FO", "CSV", "/NH"] if windows else ["ps", "-A", "-o", "comm="]
    result = runner(command, capture_output=True, text=True, encoding="utf-8", errors="replace",
                    check=False, timeout=30)
    if result.returncode:
        raise ValueError("could not inspect Cargo cache consumers")
    if windows:
        rows = list(csv.reader(io.StringIO(result.stdout)))
        if not rows or any(len(row) < 2 or not row[1].isdigit() for row in rows):
            raise ValueError("invalid native process inventory")
        names = [row[0] for row in rows]
    else:
        names = result.stdout.splitlines()
        if not names:
            raise ValueError("empty native process inventory")
    if any(Path(name.strip()).name.lower() in ("cargo", "rustc", "cargo.exe", "rustc.exe") for name in names):
        raise ValueError("stop Cargo consumers before migration")


def migration_argv(repository, cache, volume, image, receipt, source_bytes,
                   *, docker="docker", token=None, windows=None):
    token = token or uuid.uuid4().hex
    windows = os.name == "nt" if windows is None else windows
    command = [docker, "run", "--rm", "--init", "--name", f"fsq-claw-quality-{token}",
               "--label", f"{_CONTAINER.OWNER_LABEL}={token}", "--network", "none",
               "--cpus", "2", "--memory", "4g", "-w", "/repo",
               "-v", f"{repository.as_posix()}:/repo:ro",
               "-v", f"{repository.as_posix()}/.tmp:/repo/.tmp",
               "-v", f"{cache.as_posix()}:/source",
               "--mount", f"type=volume,source={volume},target=/native,volume-nocopy",
               "-e", "CARGO_HOME=/source/cargo"]
    if not windows:
        command += ["--user", f"{os.getuid()}:{os.getgid()}", "-e", "HOME=/tmp"]
    command += [image, "python3", "-B", "/repo/scripts/migrate-verification-cache.py", "--container-entry",
                "--cache-root", "/source", "--native-root", "/native", "--volume-name", volume,
                "--repository-identity", _CONTAINER.owner_path(repository),
                "--cache-identity", _CONTAINER.owner_path(cache),
                "--receipt-path", "/repo/" + receipt.relative_to(repository).as_posix(),
                "--source-bytes", str(source_bytes)]
    return command


def container_entry(cache, native, repository_identity, cache_identity, volume, receipt, source_bytes):
    """Probe and migrate in one container; resumed work keeps its original journal."""
    if not (cache / _CACHE.MIGRATING).exists() and not (cache / _CACHE.VOLUME).exists():
        _CACHE.probe(cache, native, source_bytes)
    result = _CACHE.migrate(cache, native, repository_identity, cache_identity, volume, receipt)
    print(json.dumps(result, ensure_ascii=False))
    return 0


def migrate(repository, volume, receipt, cache_root=None, image=None, *, docker="docker"):
    if not _CONTAINER.VOLUME_RE.fullmatch(volume):
        raise ValueError("invalid explicitly requested native volume name")
    repository = Path(repository).absolute()
    _CONTAINER._assert_plain_chain(repository)
    cache = Path(cache_root or os.environ.get("CLAW_VERIFY_CACHE_ROOT") or (str(repository) + "-build-cache"))
    if not cache.is_absolute() or not cache.is_dir():
        raise ValueError("only an existing owned verification cache may be migrated")
    cache = _CONTAINER.resolve_cache_root(repository, cache)
    repository_id, cache_id = _CONTAINER.owner_path(repository), _CONTAINER.owner_path(cache)
    expected_owner = f"fsq-claw-verification-cache-v1\n{repository_id}\n{cache_id}\n"
    if _CACHE.read_plain(cache / _CACHE.OWNER) != expected_owner:
        raise ValueError("source cache ownership mismatch")
    if (cache / _CACHE.VOLUME).exists() and _CACHE.descriptor(cache)[3] != volume:
        raise ValueError("resume must use the already registered native cache volume")
    if (cache / _CACHE.MIGRATING).exists():
        state = json.loads(_CACHE.read_plain(cache / _CACHE.MIGRATING))
        if any(state.get(key) != value for key, value in
               (("repository", repository_id), ("root", cache_id), ("volume", volume))):
            raise ValueError("resume must use the original cache and native volume")
    receipt = managed_receipt(repository, receipt)
    source_bytes = _CACHE.size(cache)
    _CACHE.within_budget(source_bytes)
    canonical, pin = _CONTAINER.canonical_image(repository)
    if image is not None and image != canonical:
        raise ValueError("cache migration requires the registered official verification image")
    executable = shutil.which(docker) if not Path(docker).is_file() else docker
    if not executable:
        raise _CONTAINER.ContainerNotRun("docker is unavailable")
    _CONTAINER._verify_official_image(executable, canonical, pin)
    assert_no_consumers(executable)
    listing = _CONTAINER._docker(executable, "volume", "ls", "--format", "{{.Name}}")
    if listing.returncode:
        raise ValueError("Docker volumes are unavailable")
    created = volume not in listing.stdout.splitlines()
    if created:
        result = _CONTAINER._docker(executable, "volume", "create", "--driver", "local",
                                    "--label", "io.fsq.claw.verify-cache.schema=1",
                                    "--label", f"io.fsq.claw.verify-cache.repository={repository_id}",
                                    "--label", f"io.fsq.claw.verify-cache.root={cache_id}", volume)
        if result.returncode:
            raise ValueError("could not create the explicitly requested native cache volume")
    _CONTAINER._docker_volume_inspect(executable, volume, repository, cache)
    if created and os.name != "nt":
        assigned = _CONTAINER._docker(executable, "run", "--rm", "--network", "none", "--cpus", "2", "--memory", "4g",
                                      "--mount", f"type=volume,source={volume},target=/native,volume-nocopy",
                                      canonical, "chown", f"{os.getuid()}:{os.getgid()}", "/native")
        if assigned.returncode:
            raise ValueError("could not assign the empty native volume to the calling user")
    receipt.parent.mkdir(parents=True, exist_ok=True)
    _CONTAINER._assert_plain_chain(receipt.parent)
    token = uuid.uuid4().hex
    command = migration_argv(repository, cache, volume, canonical, receipt, source_bytes,
                             docker=executable, token=token)
    handlers = _CONTAINER._install_cancel_handlers()
    process = None
    try:
        process = subprocess.Popen(command, cwd=repository)
        code = process.wait()
    except (_CONTAINER.ContainerCancelled, KeyboardInterrupt) as error:
        _CONTAINER._restore_handlers(handlers)
        handlers = {}
        try:
            _CONTAINER._stop_owned_container(executable, token)
        finally:
            if process is not None:
                _CONTAINER._stop_process(process)
        return error.exit_code if isinstance(error, _CONTAINER.ContainerCancelled) else 130
    finally:
        _CONTAINER._restore_handlers(handlers)
    if code:
        raise ValueError("migration stopped with both endpoints preserved; resume the same volume")
    payload = json.loads(_CACHE.read_plain(receipt, 1024 * 1024))
    if any(payload.get(key) != value for key, value in
           (("repository", repository_id), ("root", cache_id), ("volume", volume))):
        raise ValueError("migration receipt does not match the requested cache identity")
    if payload.get("journal_sha256") != _CACHE.digest(cache / _CACHE.JOURNAL):
        raise ValueError("migration receipt journal hash mismatch")
    _CACHE.within_budget(payload["combined_bytes"])
    if _CONTAINER.volume_name(cache, repository) != volume:
        raise ValueError("native cache registration does not match the requested volume")
    print(f"Native cache registered: {volume}; receipt: {receipt}")
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--volume-name", required=True)
    parser.add_argument("--cache-root", type=Path)
    parser.add_argument("--image")
    parser.add_argument("--receipt-path", type=Path, required=True)
    parser.add_argument("--container-entry", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--native-root", type=Path, help=argparse.SUPPRESS)
    parser.add_argument("--repository-identity", help=argparse.SUPPRESS)
    parser.add_argument("--cache-identity", help=argparse.SUPPRESS)
    parser.add_argument("--source-bytes", type=int, help=argparse.SUPPRESS)
    args = parser.parse_args(argv)
    try:
        if args.container_entry:
            if not all((args.cache_root, args.native_root, args.repository_identity, args.cache_identity)) or args.source_bytes is None:
                raise ValueError("container migration requires complete registered identity and mounted paths")
            return container_entry(args.cache_root, args.native_root, args.repository_identity,
                                   args.cache_identity, args.volume_name, args.receipt_path, args.source_bytes)
        return migrate(ROOT, args.volume_name, args.receipt_path, args.cache_root, args.image)
    except _CONTAINER.ContainerNotRun as error:
        print(f"[NotRun] {error}", file=sys.stderr)
        return 2
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        print(f"[Fail] native verification cache (preserved): {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
