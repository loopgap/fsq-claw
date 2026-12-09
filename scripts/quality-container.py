"""Cross-platform Docker host wrapper for the single Claw verification image.

The host starts one container. Its entry validates the registered cache and
starts the Python coordinator; target ownership and gate verdicts stay there.
All cache checks reuse the existing verification-cache file contract.
"""
from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path, PurePosixPath, PureWindowsPath
import re
import shutil
import signal
import stat
import subprocess
import sys
import threading
import uuid
from typing import Sequence

ROOT = Path(__file__).resolve().parents[1]
CACHE_BUDGET = 8 * 1024**3
CACHE_OWNER = ".fsq-claw-verification-cache-owner"
CACHE_VOLUME = ".fsq-claw-verification-cache-volume"
CACHE_MIGRATING = ".fsq-claw-verification-cache-migrating"
CACHE_MIGRATION = ".fsq-claw-verification-cache-migration.jsonl"
VOLUME_RE = re.compile(r"^[a-z0-9][a-z0-9_.-]{0,127}$")
OWNER_LABEL = "io.fsq.claw.quality-run"


class ContainerNotRun(RuntimeError):
    """The host cannot prove that a containerized gate was executed."""


class ContainerCancelled(Exception):
    def __init__(self, exit_code: int):
        super().__init__(f"verification container cancelled ({exit_code})")
        self.exit_code = exit_code


_CACHE_SPEC = importlib.util.spec_from_file_location(
    "verification_cache", Path(__file__).with_name("verification-cache.py")
)
_CACHE = importlib.util.module_from_spec(_CACHE_SPEC)
assert _CACHE_SPEC.loader is not None
_CACHE_SPEC.loader.exec_module(_CACHE)


def owner_path(path: Path) -> str:
    value = str(path.absolute()).rstrip("\\/").replace("\\", "/")
    return value.lower() if os.name == "nt" else value


def _load_sibling(name: str):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), ROOT / "scripts" / f"{name}.py")
    if spec is None or spec.loader is None:
        raise ContainerNotRun(f"unable to load registered helper: {name}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def canonical_image(root: Path = ROOT) -> tuple[str, str]:
    """Use the repository's existing image tag and immutable ID owners."""
    try:
        return _load_sibling("verification-image").image_contract(root)
    except (OSError, ValueError, UnicodeError) as error:
        raise ContainerNotRun(f"registered verification image contract is invalid: {error}") from error


def _docker(docker: str, *args: str, timeout: int = 30) -> subprocess.CompletedProcess:
    try:
        return subprocess.run([docker, *args], capture_output=True, text=True, encoding="utf-8",
                              errors="replace", check=False, timeout=timeout)
    except (OSError, subprocess.SubprocessError) as error:
        raise ContainerNotRun(f"docker {' '.join(args[:2])} could not run: {error}") from error


def _verify_official_image(docker: str, image: str, pinned_id: str) -> dict:
    inspected = _docker(docker, "image", "inspect", "--format", "{{.Id}}", image)
    if inspected.returncode:
        raise ContainerNotRun(f"official verification image is unavailable: {image}")
    actual_id = inspected.stdout.strip().lower()
    if actual_id != pinned_id:
        raise ValueError(f"official verification image ID mismatch: {actual_id} != {pinned_id}")
    inventory = _docker(docker, "image", "ls", "--all", "--no-trunc", "--format", "{{json .}}")
    if inventory.returncode:
        raise ContainerNotRun("Docker image inventory could not be inspected")
    try:
        _load_sibling("verification-image").single_image_inventory(inventory.stdout, image, pinned_id)
    except (ValueError, json.JSONDecodeError) as error:
        raise ValueError(f"verification image inventory is not canonical: {error}") from error
    return {"image": image, "imageId": actual_id, "inventory": inventory.stdout}


def _quality_log_root(repo_root: Path, quality_args: Sequence[str] | None = None) -> Path:
    """Resolve the managed log root used by the in-container coordinator."""
    repo_root = Path(repo_root).absolute()
    relative = PurePosixPath(".tmp/quality")
    args = list(quality_args or ())
    index = 0
    while index < len(args):
        value = args[index]
        option, separator, inline = value.partition("=")
        if option == "--log-dir":
            requested = inline if separator else (args[index + 1] if index + 1 < len(args) else "")
            if not separator:
                index += 1
            portable = requested.replace("\\", "/")
            candidate = PurePosixPath(portable)
            if (not requested or any(ord(char) < 32 for char in requested)
                    or PureWindowsPath(requested).drive or candidate.is_absolute()
                    or ".." in candidate.parts
                    or not candidate.is_relative_to(PurePosixPath(".tmp/quality"))):
                raise ContainerNotRun("--log-dir must be a managed relative path inside .tmp/quality")
            relative = candidate
        index += 1
    path = repo_root / Path(*relative.parts)
    _assert_plain_chain(path)
    path.mkdir(parents=True, exist_ok=True)
    _assert_plain_chain(path)
    return path


def write_image_proof(repo_root: Path, token: str, inspected: dict,
                      quality_args: Sequence[str] | None = None, *, gui_audits: bool = False) -> tuple[Path, str]:
    """Freeze the host's actual inspect result in the coordinator's retained log tree."""
    if not re.fullmatch(r"[0-9a-f]{32}", token):
        raise ValueError("invalid image proof run token")
    verifier = _load_sibling("verification-image")
    quality = _load_sibling("quality-check")
    log_root = _quality_log_root(repo_root, quality_args)
    for existing in log_root.glob(f"*-{token}"):
        _assert_plain_chain(existing)
        raise FileExistsError(existing)
    directory = log_root / quality.new_run_id(identifier=token)
    _assert_plain_chain(directory)
    directory.mkdir(parents=True, exist_ok=False)
    _assert_plain_chain(directory)
    receipt = {"schema": verifier.IMAGE_PROOF_SCHEMA, "runToken": token, **inspected,
               "sourceHashes": verifier.source_hashes(repo_root)}
    if gui_audits:
        native = _load_sibling("quality-native-gates")
        initial = quality.source_snapshot(repo_root)
        reports = {}
        for name, production in (("full", False), ("production", True)):
            result = native.capture_gui_audit(production=production, quiet=True, root=repo_root)
            if result is None:
                raise ContainerNotRun("host npm audit is unavailable")
            code, output = result
            if type(code) is not int or code not in (0, 1, 2):
                raise ValueError("host npm audit process exit code is invalid")
            payload = output.encode("utf-8")
            if not 0 < len(payload) <= native.MAX_CAPTURE_BYTES:
                raise ValueError("host npm audit report size is invalid")
            filename = "npm-audit-production.json" if production else "npm-audit.json"
            with (directory / filename).open("xb") as stream:
                stream.write(payload)
                stream.flush()
                os.fsync(stream.fileno())
            reports[name] = {"processExitCode": code, "sha256": hashlib.sha256(payload).hexdigest()}
        if initial != quality.source_snapshot(repo_root):
            raise ValueError("repository source changed during host npm audit")
        receipt["guiAudits"] = {"sourceSnapshotContentSha256": quality.source_snapshot_digest(initial),
                                "reports": reports}
    raw = (json.dumps(receipt, sort_keys=True, separators=(",", ":")) + "\n").encode("utf-8")
    if len(raw) > 65536:
        raise ValueError("image proof exceeds metadata bound")
    path = directory / f"{token}.json"
    with path.open("xb") as stream:
        stream.write(raw)
        stream.flush()
        os.fsync(stream.fileno())
    return path, hashlib.sha256(raw).hexdigest()


def _is_reparse(path: Path) -> bool:
    is_junction = getattr(path, "is_junction", None)
    if path.is_symlink() or (callable(is_junction) and is_junction()):
        return True
    try:
        return bool(getattr(path.lstat(), "st_file_attributes", 0) &
                    getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400))
    except FileNotFoundError:
        return False


def _assert_plain_chain(path: Path) -> None:
    for current in reversed((path, *path.parents)):
        if _is_reparse(current):
            raise ContainerNotRun(f"path contains a link or reparse point: {current}")
        if current.exists() and not current.is_dir():
            raise ContainerNotRun(f"path contains a non-directory: {current}")


def _assert_plain_directory(path: Path, label: str) -> None:
    if _is_reparse(path) or not path.is_dir():
        raise ContainerNotRun(f"{label} must be a plain directory: {path}")


def _has_parent_component(path: Path) -> bool:
    return any(part == ".." for part in path.parts)


def resolve_cache_root(repo_root: Path, requested: str | os.PathLike[str] | None = None) -> Path:
    """Resolve an absolute cache root outside the repository without links."""
    repo_root = Path(repo_root).absolute()
    raw = Path(requested) if requested else Path(str(repo_root) + "-build-cache")
    if not raw.is_absolute() or _has_parent_component(raw) or "\n" in str(raw) or "\r" in str(raw):
        raise ContainerNotRun("CLAW_VERIFY_CACHE_ROOT must be an absolute single-line path")
    resolved = Path(os.path.abspath(raw))
    repo_name = owner_path(repo_root)
    cache_name = owner_path(resolved)
    if cache_name == repo_name or cache_name.startswith(repo_name + "/"):
        raise ContainerNotRun("verification cache must be outside the repository")
    current = resolved
    missing: list[Path] = []
    while True:
        try:
            item = current.lstat()
        except FileNotFoundError:
            missing.append(current)
        else:
            if _is_reparse(current) or not current.is_dir():
                raise ContainerNotRun(f"verification cache path contains a link or non-directory: {current}")
        if current.parent == current:
            break
        current = current.parent
    for path in reversed(missing):
        path.mkdir(exist_ok=True)
    return resolved


def _plain_marker(path: Path, body: str) -> None:
    if _is_reparse(path) or (path.exists() and not path.is_file()):
        raise ContainerNotRun(f"cache marker is not a plain file: {path}")
    if path.exists():
        if path.read_text(encoding="utf-8") != body:
            raise ContainerNotRun(f"cache ownership does not match: {path}")
        return
    if any(path.parent.iterdir()):
        raise ContainerNotRun(f"cache is non-empty without an ownership marker: {path.parent}")
    temporary = path.with_name(path.name + ".tmp")
    with temporary.open("x", encoding="utf-8", newline="") as stream:
        stream.write(body)
        stream.flush()
        os.fsync(stream.fileno())
    os.replace(temporary, path)


def volume_name(cache_root: Path, repo_root: Path) -> str | None:
    marker = cache_root / CACHE_VOLUME
    if not marker.exists():
        return None
    if _is_reparse(marker) or not marker.is_file() or marker.stat().st_size > 65536:
        raise ContainerNotRun("native verification cache descriptor is invalid")
    lines = marker.read_text(encoding="utf-8").splitlines()
    if len(lines) != 4 or lines[0] != "fsq-claw-verification-volume-v1":
        raise ContainerNotRun("native verification cache descriptor is invalid")
    if lines[1] != owner_path(repo_root) or lines[2] != owner_path(cache_root) or not VOLUME_RE.fullmatch(lines[3]):
        raise ContainerNotRun("native verification cache descriptor does not match repository/path")
    if any((cache_root / part).exists() for part in ("cargo", "target")):
        raise ContainerNotRun("legacy cache data remains after native volume registration")
    return lines[3]


def prepare_cache(repo_root: Path, cache_root: Path) -> None:
    """Create or validate the bind-side cache ownership contract."""
    repo_root = Path(repo_root).absolute()
    cache_root = resolve_cache_root(repo_root, cache_root)
    if (cache_root / CACHE_MIGRATING).exists():
        raise ContainerNotRun("verification cache migration is incomplete")
    if (cache_root / CACHE_MIGRATION).exists() and not (cache_root / CACHE_VOLUME).exists():
        raise ContainerNotRun("native cache registration is missing")
    for legacy in ("container-cargo", "container-target"):
        if (repo_root / ".tmp" / legacy).exists():
            raise ContainerNotRun(f"legacy verification cache remains: .tmp/{legacy}")
    expected = f"fsq-claw-verification-cache-v1\n{owner_path(repo_root)}\n{owner_path(cache_root)}\n"
    _plain_marker(cache_root / CACHE_OWNER, expected)
    if volume_name(cache_root, repo_root) is None:
        for part in ("cargo", "target"):
            directory = cache_root / part
            if _is_reparse(directory) or (directory.exists() and not directory.is_dir()):
                raise ContainerNotRun(f"cache directory is invalid: {directory}")
            directory.mkdir(exist_ok=True)


def ensure_mount_sources(repo_root: Path) -> None:
    _assert_plain_chain(repo_root)
    for relative in (".tmp", ".sisyphus/evidence", ".tmp/container-gui/node_modules",
                     ".tmp/container-gui/dist", ".tmp/container-gui/gen"):
        path = repo_root / relative
        _assert_plain_chain(path)
        path.mkdir(parents=True, exist_ok=True)
        _assert_plain_chain(path)


def filter_quality_args(args: Sequence[str]) -> list[str]:
    """Keep managed relative evidence paths; remove host target/image overrides."""
    result: list[str] = []
    managed = {"--report-dir": PurePosixPath(".sisyphus/evidence"),
               "--log-dir": PurePosixPath(".tmp/quality")}
    index = 0
    while index < len(args):
        value = args[index]
        option, separator, inline = value.partition("=")
        if option in managed:
            if separator:
                requested = inline
            else:
                index += 1
                if index >= len(args) or args[index].startswith("-"):
                    raise ValueError(f"{option} requires a value")
                requested = args[index]
            portable = requested.replace("\\", "/")
            path = PurePosixPath(portable)
            if (not requested or any(ord(char) < 32 for char in requested)
                    or PureWindowsPath(requested).drive or path.is_absolute()
                    or ".." in path.parts or not path.is_relative_to(managed[option])):
                raise ValueError(f"{option} must be a managed relative path inside {managed[option]}")
            result.extend((option, path.as_posix()))
            index += 1
            continue
        if value in ("-ReportDir", "-LogDir", "-CargoTargetDir", "-Image",
                     "--cargo-target-dir", "--image"):
            index += 2
            continue
        if any(value.startswith(prefix + ":") for prefix in
               ("-ReportDir", "-LogDir", "-CargoTargetDir", "-Image")):
            index += 1
            continue
        if any(value.startswith(prefix + "=") for prefix in
               ("--cargo-target-dir", "--image")):
            index += 1
            continue
        result.append(value)
        index += 1
    return result


def gui_audit_selected(repo_root: Path, quality_args: Sequence[str]) -> bool:
    """Use the actual Linux gate plan to avoid online work for unrelated stages."""
    quality = _load_sibling("quality-check")
    args = quality.parse_args(filter_quality_args(quality_args))
    if args.plan_only or args.list_stages or args.skip_audit:
        return False
    plan = quality._PLAN.plan(repo_root, args.stage.lower(), quality.context(args, platform="linux"))
    return any(step["Name"] in ("gui-audit", "gui-audit-production") for step in plan["selectedSteps"])


def _docker_volume_inspect(docker: str, volume: str, repo_root: Path, cache_root: Path) -> None:
    template = '{{printf "%s\\n%s\\n%s\\n%s\\n" .Driver (index .Labels "io.fsq.claw.verify-cache.schema") (index .Labels "io.fsq.claw.verify-cache.repository") (index .Labels "io.fsq.claw.verify-cache.root")}}'
    result = _docker(docker, "volume", "inspect", "--format", template, volume)
    expected = "local\n1\n{}\n{}".format(owner_path(repo_root), owner_path(cache_root))
    if result.returncode != 0 or result.stdout.strip() != expected:
        raise ContainerNotRun("native verification volume is missing or has a different owner")


def build_docker_argv(repo_root: Path, image: str, quality_args: Sequence[str], cache_root: Path,
                      docker: str = "docker", windows_host: bool | None = None,
                      run_token: str | None = None, image_id: str | None = None,
                      image_proof: tuple[Path, str] | None = None) -> list[str]:
    """Build one deterministic docker argv; no shell and no PowerShell entrypoint."""
    quality_args = filter_quality_args(quality_args)
    if not image or not image.strip():
        raise ContainerNotRun("verification image reference is required")
    repo_root = Path(repo_root).absolute()
    cache_root = Path(cache_root).absolute()
    if windows_host is None:
        windows_host = os.name == "nt"
    repo = repo_root.as_posix()
    cache = cache_root.as_posix()
    run_token = run_token or uuid.uuid4().hex
    if not re.fullmatch(r"[0-9a-f]{32}", run_token):
        raise ValueError("invalid container ownership token")
    argv = [docker, "run", "--rm", "--init", "--name", f"fsq-claw-quality-{run_token}",
            "--label", f"{OWNER_LABEL}={run_token}", "--network", "none", "-w", "/repo",
            "--cpus", "2", "--memory", "4g", "--pids-limit", "256",
            "--tmpfs", "/tmp:rw,exec,nosuid,nodev,size=256m",
            "-v", f"{repo}:/repo:ro",
            "-v", f"{repo}/.tmp:/repo/.tmp",
            "-v", f"{repo}/.sisyphus/evidence:/repo/.sisyphus/evidence",
            "-v", f"{repo}/.tmp/container-gui/node_modules:/repo/crates/claw-gui/node_modules",
            "-v", f"{repo}/.tmp/container-gui/dist:/repo/crates/claw-gui/dist",
            "-v", f"{repo}/.tmp/container-gui/gen:/repo/crates/claw-gui/src-tauri/gen",
            "-e", "LANG=C.UTF-8", "-e", "TZ=UTC", "-e", "CLAW_VERIFY=1",
            "-e", f"CLAW_VERIFY_IMAGE={image}", "-e", "CLAW_VERIFY_CACHE_ROOT=/verify-cache",
            "-e", f"CLAW_VERIFY_REPOSITORY_ID={owner_path(repo_root)}",
            "-e", f"CLAW_VERIFY_CACHE_ID={owner_path(cache_root)}",
            "-e", "CARGO_HOME=/cargo", "-e", "CARGO_TARGET_DIR=/target", "-e", "CARGO_NET_OFFLINE=true",
            "-e", "CARGO_BUILD_JOBS=2",
            "-e", "npm_config_fetch_retries=0"]
    if image_proof is not None:
        proof_path, proof_sha = image_proof
        if not image_id or not re.fullmatch(r"sha256:[0-9a-f]{64}", image_id):
            raise ValueError("image proof requires the inspected immutable image ID")
        if not re.fullmatch(r"[0-9a-f]{64}", proof_sha):
            raise ValueError("invalid image proof digest")
        fixed_path = "/run/fsq-claw-image-proof.json"
        argv += ["--mount", f"type=bind,source={proof_path.as_posix()},target={fixed_path},readonly",
                 "-e", f"CLAW_VERIFY_IMAGE_PROOF={fixed_path}",
                 "-e", f"CLAW_VERIFY_IMAGE_PROOF_SHA256={proof_sha}",
                 "-e", f"CLAW_VERIFY_RUN_TOKEN={run_token}"]
        _assert_plain_chain(proof_path.parent)
        if _is_reparse(proof_path) or not proof_path.is_file():
            raise ValueError("host image proof is not a regular file")
        with proof_path.open("rb") as stream:
            raw = stream.read(65537)
        if len(raw) > 65536:
            raise ValueError("host image proof exceeds metadata bound")
        if hashlib.sha256(raw).hexdigest() != proof_sha:
            raise ValueError("host image proof hash changed before launch")
        proof = json.loads(raw)
        if proof.get("runToken") != run_token:
            raise ValueError("host image proof run token differs from launch")
        if "guiAudits" in proof:
            verifier = _load_sibling("verification-image")
            for name, target in verifier.GUI_AUDIT_PATHS.items():
                filename = "npm-audit-production.json" if name == "production" else "npm-audit.json"
                source = proof_path.parent / filename
                _assert_plain_chain(source.parent)
                if _is_reparse(source) or not source.is_file():
                    raise ValueError("host npm audit report is not a regular file")
                with source.open("rb") as stream:
                    payload = stream.read(4 * 1024 * 1024 + 1)
                if not 0 < len(payload) <= 4 * 1024 * 1024:
                    raise ValueError("host npm audit report size is invalid")
                if hashlib.sha256(payload).hexdigest() != proof["guiAudits"]["reports"][name]["sha256"]:
                    raise ValueError("host npm audit report hash changed before launch")
                argv += ["--mount", f"type=bind,source={source.as_posix()},target={target},readonly"]
    volume = volume_name(cache_root, repo_root)
    if volume:
        _docker_volume_inspect(docker, volume, repo_root, cache_root)
        argv += ["--mount", f"type=volume,source={volume},target=/verify-cache,readonly,volume-nocopy",
                 "--mount", f"type=volume,source={volume},target=/cargo,volume-subpath=cargo,volume-nocopy",
                 "--mount", f"type=volume,source={volume},target=/target,volume-subpath=target,volume-nocopy",
                 "-v", f"{cache}:/verify-cache-control:ro", "-e", "CLAW_VERIFY_CACHE_CONTROL=/verify-cache-control"]
    else:
        argv += ["-v", f"{cache}:/verify-cache:ro", "-v", f"{cache}/cargo:/cargo", "-v", f"{cache}/target:/target"]
    if not windows_host:
        try:
            uid, gid = os.getuid(), os.getgid()
        except AttributeError as error:
            raise ContainerNotRun("host identity mapping is unavailable") from error
        argv += ["--user", f"{uid}:{gid}", "-e", "HOME=/tmp"]
    python_pin = _load_sibling("quality-check").LOCAL_PYTHON_VERSION
    argv += [image_id or image, "uv", "run", "--no-project", "--offline", "--no-python-downloads", "--managed-python",
             "--python", python_pin, "python", "-B", "/repo/scripts/quality-container.py", "--container-entry", "--"]
    argv += quality_args
    return argv


def validate_container_cache(environ=None) -> tuple[Path, Path | None]:
    """Validate mounted bind/native identities without rescanning cached artifacts."""
    environ = os.environ if environ is None else environ
    if environ.get("CLAW_VERIFY") != "1":
        raise ValueError("container cache validation requires CLAW_VERIFY=1")
    raw = environ.get("CLAW_VERIFY_CACHE_ROOT")
    if not raw or not Path(raw).is_absolute():
        raise ValueError("container cache root is missing or not absolute")
    native = Path(raw)
    _assert_plain_chain(native)
    _assert_plain_directory(native, "verification cache")
    control_value = environ.get("CLAW_VERIFY_CACHE_CONTROL")
    control = Path(control_value) if control_value else native
    if not control.is_absolute():
        raise ValueError("container cache control root must be absolute")
    _assert_plain_chain(control)
    _assert_plain_directory(control, "verification cache control")
    owner = _CACHE.read_plain(control / CACHE_OWNER).splitlines()
    if len(owner) != 3 or owner[0] != "fsq-claw-verification-cache-v1":
        raise ValueError("invalid verification cache owner")
    for key, expected in (("CLAW_VERIFY_REPOSITORY_ID", owner[1]), ("CLAW_VERIFY_CACHE_ID", owner[2])):
        if environ.get(key) != expected:
            raise ValueError(f"container cache identity differs from {key}")
    if control_value:
        _CACHE.validate_native(control, native)
    else:
        if any((native / name).exists() for name in (CACHE_MIGRATING, CACHE_VOLUME, CACHE_MIGRATION)):
            raise ValueError("bind cache has incomplete or unmounted native registration")
        for name in ("cargo", "target"):
            _assert_plain_directory(native / name, f"cache {name}")
    return native, control if control_value else None


def measure_container_cache(environ=None) -> dict:
    """Measure combined registered caches once; called by the coordinator at both boundaries."""
    native, control = validate_container_cache(environ)
    totals = {"combinedBytes": 0, "targetBytes": 0, "controlBytes": 0, "nativeBytes": 0,
              "budgetBytes": CACHE_BUDGET}
    roots = [(native, "nativeBytes")]
    if control is not None:
        roots.append((control, "controlBytes"))
    for root, key in roots:
        for path in _CACHE.files(root):
            amount = path.stat().st_size
            totals[key] += amount
            if root == native and path.relative_to(native).parts[0] == "target":
                totals["targetBytes"] += amount
    totals["combinedBytes"] = totals["nativeBytes"] + totals["controlBytes"]
    return totals


def _install_cancel_handlers():
    handlers = {}
    if threading.current_thread() is not threading.main_thread():
        return handlers

    def cancel(signum, frame):
        del frame
        code = 130 if signum == signal.SIGINT else 149 if signum == getattr(signal, "SIGBREAK", None) else 143
        raise ContainerCancelled(code)

    for name in ("SIGINT", "SIGTERM", "SIGBREAK"):
        number = getattr(signal, name, None)
        if number is not None:
            handlers[number] = signal.signal(number, cancel)
    return handlers


def _restore_handlers(handlers):
    for number, handler in handlers.items():
        signal.signal(number, handler)


def _stop_process(process):
    if process.poll() is not None:
        return
    process.terminate()
    try:
        process.wait(timeout=15)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait(timeout=5)


def _stop_owned_container(docker: str, token: str) -> None:
    name = f"fsq-claw-quality-{token}"
    inspected = _docker(docker, "container", "inspect", "--format",
                        '{{index .Config.Labels "' + OWNER_LABEL + '"}}', name)
    if inspected.returncode:
        return
    if inspected.stdout.strip() != token:
        raise ValueError("refusing to stop a container with a different ownership label")
    stopped = _docker(docker, "stop", "--time", "15", name, timeout=25)
    if stopped.returncode:
        raise ContainerNotRun("could not stop the owned verification container")


def run_container(repo_root: Path, image: str | None, quality_args: Sequence[str], cache_root: str | None = None,
                  docker: str = "docker") -> int:
    if os.environ.get("CLAW_VERIFY") == "1":
        print("[NotRun] CLAW_VERIFY=1: refusing nested verification container")
        return 2
    root = Path(repo_root).absolute()
    canonical, pin = canonical_image(root)
    selected = image or os.environ.get("FSQ_CLAW_VERIFY_IMAGE") or canonical
    if selected != canonical:
        raise ValueError("quality execution requires the registered official verification image")
    docker_path = shutil.which(docker) if not Path(docker).is_file() else docker
    if not docker_path:
        raise ContainerNotRun("docker command is unavailable")
    probe = _docker(docker_path, "version")
    if probe.returncode:
        raise ContainerNotRun(f"docker daemon is unavailable: {(probe.stderr or probe.stdout).strip()[-1000:]}")
    inspected = _verify_official_image(docker_path, selected, pin)
    cache = resolve_cache_root(root, cache_root or os.environ.get("CLAW_VERIFY_CACHE_ROOT"))
    prepare_cache(root, cache)
    ensure_mount_sources(root)
    token = uuid.uuid4().hex
    proof = write_image_proof(root, token, inspected, quality_args,
                              gui_audits=gui_audit_selected(root, quality_args))
    argv = build_docker_argv(root, selected, quality_args, cache, docker=docker_path, run_token=token,
                             image_id=inspected["imageId"], image_proof=proof)
    handlers = _install_cancel_handlers()
    process = None
    try:
        process = subprocess.Popen(argv, cwd=root)
        code = process.wait()
        return code if code in (0, 1, 2, 130, 143, 149) else 2
    except (ContainerCancelled, KeyboardInterrupt) as error:
        _restore_handlers(handlers)
        handlers = {}
        # Check the unguessable run label before stopping this run's container.
        try:
            _stop_owned_container(docker_path, token)
        finally:
            if process is not None:
                _stop_process(process)
        return error.exit_code if isinstance(error, ContainerCancelled) else 130
    except OSError as error:
        raise ContainerNotRun(f"docker run could not start: {error}") from error
    finally:
        _restore_handlers(handlers)


def container_entry(quality_args: Sequence[str]) -> int:
    """Run the one coordinator in the existing mounts, retaining cache on all failures."""
    quality_args = filter_quality_args(quality_args)
    validate_container_cache()
    command = [sys.executable, "-B", str(ROOT / "scripts/quality-check.py"),
               *quality_args, "--cargo-target-dir", "/target"]
    handlers = _install_cancel_handlers()
    process = None
    abnormal = False
    try:
        process = subprocess.Popen(command, cwd=ROOT)
        code = process.wait()
        abnormal = code not in (0, 1, 2)
        return code if code >= 0 else 128 - code
    except (ContainerCancelled, KeyboardInterrupt) as error:
        abnormal = True
        _restore_handlers(handlers)
        handlers = {}
        if process is not None:
            _stop_process(process)
        return error.exit_code if isinstance(error, ContainerCancelled) else 130
    finally:
        _restore_handlers(handlers)
        if abnormal:
            # Normal pre/post measurement is recorded in the coordinator report.
            # On abort, still enforce the shared budget without removing data unless
            # the caller explicitly requested the temporary, auditable waiver.
            try:
                usage = measure_container_cache()
                if "--allow-cache-over-budget" not in quality_args:
                    _CACHE.within_budget(usage["combinedBytes"])
            except (ValueError, OSError, ContainerNotRun) as error:
                print(f"[Fail] verification cache after aborted run (preserved): {error}", file=sys.stderr)


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo-root", type=Path, default=ROOT)
    parser.add_argument("--image")
    parser.add_argument("--cache-root")
    parser.add_argument("--container-entry", action="store_true")
    parser.add_argument("quality_args", nargs=argparse.REMAINDER)
    args = parser.parse_args(argv)
    quality_args = list(args.quality_args)
    if quality_args[:1] == ["--"]:
        quality_args = quality_args[1:]
    try:
        if args.container_entry:
            return container_entry(quality_args)
        return run_container(args.repo_root, args.image, quality_args, args.cache_root)
    except ContainerNotRun as error:
        print(f"[NotRun] {error}", file=sys.stderr)
        return 2
    except (OSError, ValueError) as error:
        print(f"[Fail] {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
