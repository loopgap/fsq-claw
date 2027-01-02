"""Cross-platform schema-2 quality gate coordinator.

Consumes the shared catalog and runs each selected command through the common
bounded process/evidence implementation.
"""
from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import platform
import re
import shutil
import signal
import stat
import subprocess
import sys
import uuid

ROOT = Path(__file__).resolve().parents[1]
MAX_LOG_BYTES = 4 * 1024 * 1024
WEIGHTS = {
    "Software": 20, "Recovery": 20, "Security": 20,
    "PortabilitySize": 15, "HardwareContract": 15, "Maintainability": 10,
}
RUN_ID = re.compile(r"^\d{8}-\d{9}-[0-9a-fA-F]{32}$")
IO_REPARSE_TAG_AF_UNIX = 0x80000023
UV_VERSION = "0.13.15"
LOCAL_PYTHON_VERSION = (ROOT / ".python-version").read_text(encoding="utf-8").strip()
CI_PYTHON_VERSION = LOCAL_PYTHON_VERSION


class RunCancelled(Exception):
    def __init__(self, exit_code=130):
        self.exit_code = exit_code
        super().__init__(f"quality run interrupted (exit code {exit_code})")


def _load(name: str):
    path = ROOT / "scripts" / f"{name}.py"
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"unable to load {path}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


_PLAN = _load("quality-plan")
RUST_VERSION = _PLAN.RUST_VERSION
_PROCESS = _load("quality-process")
_EVIDENCE = _load("quality-test-evidence")
_VERDICT = _load("quality-verdict")
_TARGET = _load("quality-target")
CARGO_TARGET_BUDGET = _TARGET.BUDGET
_BUDGETS = _load("quality-budgets")
EVIDENCE_BUDGET_MIB = _BUDGETS.EVIDENCE_BUDGET_MIB
EVIDENCE_BUDGET_BYTES = _BUDGETS.EVIDENCE_BUDGET_BYTES


def now():
    return dt.datetime.now(dt.timezone.utc).isoformat()


def sha(path: Path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def source_snapshot(root):
    """Capture the complete Git/index/source identity shared with mainline receipts."""
    root = Path(root)

    def read_git(*args):
        try:
            return subprocess.check_output(["git", *args], cwd=root, timeout=30)
        except subprocess.SubprocessError as error:
            raise ValueError("unable to capture repository source identity") from error

    names = read_git("ls-files", "--cached", "--others", "--exclude-standard", "-z").decode().split("\0")
    sources = {name: sha(root / name) for name in names if name and (root / name).is_file()}
    return dict(head=read_git("rev-parse", "HEAD").decode().strip(),
                status=read_git("status", "--short", "--branch").decode(),
                indexEntriesSha256=hashlib.sha256(read_git("ls-files", "--stage", "-z")).hexdigest(),
                sources=sources)


def source_snapshot_digest(value):
    """Hash snapshot content independently of JSON indentation or path to its receipt."""
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode("utf-8")).hexdigest()


# Path prefixes that are never consumed by a required gate; they stay out of the
# bound gated-input set even under the conservative full-tree fallback.
GATED_INPUT_EXCLUDED = (".sisyphus/", ".tmp/", ".git/", "target/")


def _load_catalog(root):
    try:
        return json.loads((Path(root) / "scripts" / "quality-gates.json").read_text(encoding="utf-8"))
    except (FileNotFoundError, json.JSONDecodeError, OSError):
        return {"steps": []}


def _is_excluded_gated_path(name):
    return name.startswith(GATED_INPUT_EXCLUDED)


def gated_input_set(root, catalog=None):
    """Declared gated-input globs; a required gate without ``inputs`` falls back to the conservative full tree.

    Advisory gates (``required: false``) are outside the required bound set (proposal §4.7).
    Returns ``(sorted_paths, conservative_full_tree)``.
    """
    root = Path(root)
    catalog = catalog if catalog is not None else _load_catalog(root)
    paths = set()
    seen_patterns = set()
    conservative = False
    for entry in catalog.get("steps", []):
        if not entry.get("name"):
            continue  # reference/non-gate entries are never part of the bound set
        if entry.get("required", True) is False:
            continue
        globs = entry.get("inputs")
        if globs is None:
            conservative = True
            continue
        for pattern in globs:
            if pattern in seen_patterns:
                continue
            seen_patterns.add(pattern)
            for match in root.glob(pattern):
                if match.is_file():
                    paths.add(match.relative_to(root).as_posix())
    if conservative:
        paths = sorted(
            p.relative_to(root).as_posix()
            for p in root.rglob("*")
            if p.is_file() and not _is_excluded_gated_path(p.relative_to(root).as_posix()))
    return sorted(paths), conservative


def gated_snapshot(root, catalog=None):
    """Derive the bound gated-input fingerprint from declared globs (proposal §3)."""
    root = Path(root)
    paths, conservative = gated_input_set(root, catalog)
    sources = {name: sha(root / name) for name in paths}
    fingerprint = source_snapshot_digest({"gatedInputs": sorted(sources.items())})
    return {"gatedInputs": sorted(sources), "gatedFingerprint": fingerprint,
            "conservativeFullTree": conservative, "sources": sources}


def toolchain_pin(context_value, python_version=None):
    """Bound image/toolchain pin; existing rust/python/uv version semantics are preserved."""
    return {"rust": RUST_VERSION,
            "python": (context_value or {}).get("embodiedPython"),
            "uv": UV_VERSION,
            "image": os.environ.get("CLAW_VERIFY_IMAGE") or None}


def gated_dirty_paths(root, gated_inputs):
    """Worktree-dirty gated paths (fail-closed §6.5); non-gated dirty does not affect the bound."""
    root = Path(root)
    try:
        status = subprocess.check_output(["git", "status", "--porcelain=v1", "--untracked-files=normal"],
                                         cwd=root, timeout=30).decode().splitlines()
    except subprocess.SubprocessError:
        return []
    bound = set(gated_inputs)
    dirty = []
    for line in status:
        if not line or line.startswith("## "):
            continue
        name = line[3:].strip().strip('"')
        if name in bound:
            dirty.append(name)
    return sorted(dirty)


def git(*args):
    result = subprocess.run(["git", *args], cwd=ROOT, text=True,
                            encoding="utf-8", errors="replace",
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                            check=False)
    return result.returncode, result.stdout.strip()


def probe(command, runner=subprocess.run):
    try:
        actual = _PROCESS.execution_command(command) if runner is subprocess.run else command
        options = {}
        if runner is subprocess.run and Path(command[0]).stem.lower() == "uv":
            cache = ROOT / ".tmp" / "uv-workflow-probe"
            assert_no_reparse_chain(cache)
            cache.mkdir(parents=True, exist_ok=True)
            assert_no_reparse_chain(cache)
            env = os.environ.copy()
            env["UV_CACHE_DIR"] = str(cache)
            options["env"] = env
        result = runner(actual, cwd=ROOT, text=True, encoding="utf-8", errors="replace",
                        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=False, timeout=30,
                        **options)
        return {"Command": _PROCESS.format_command(command), "ExitCode": result.returncode,
                "Output": result.stdout.strip()}
    except (OSError, subprocess.SubprocessError) as error:
        return {"Command": _PROCESS.format_command(command), "ExitCode": 1, "Output": str(error)}


def snapshot(runner=subprocess.run):
    root_probe = probe(["git", "rev-parse", "--show-toplevel"], runner)
    commit_probe = probe(["git", "rev-parse", "HEAD"], runner)
    dirty_command = ["git", "status", "--porcelain=v1", "--untracked-files=normal"]
    dirty_probe = probe(dirty_command, runner)
    root_text = root_probe["Output"]
    root_path = Path(root_text).resolve() if root_probe["ExitCode"] == 0 and root_text else None
    dirty_text = dirty_probe["Output"]
    lockfiles = []
    for relative in ("Cargo.lock",):
        path = ROOT / relative
        exists = path.is_file()
        try:
            digest = sha(path) if exists else None
            lock_status = "Present" if exists else "Missing"
        except OSError:
            digest, lock_status = None, "Error"
        lockfiles.append({"Path": relative, "Status": lock_status, "Sha256": digest})
    dirty_lines = dirty_text.splitlines() if dirty_probe["ExitCode"] == 0 else []
    gated = gated_snapshot(root_path) if root_path is not None else {
        "gatedInputs": [], "gatedFingerprint": None, "sources": {}}
    pin = toolchain_pin({"embodiedPython": LOCAL_PYTHON_VERSION})
    return {"root": str(root_path) if root_path else None,
            "rootProbe": root_probe, "commitProbe": commit_probe,
            "dirtyProbe": {"Command": dirty_probe["Command"], "ExitCode": dirty_probe["ExitCode"]},
            "commit": commit_probe["Output"] if commit_probe["ExitCode"] == 0 else None,
            "dirty": bool(dirty_lines) if dirty_probe["ExitCode"] == 0 else None,
            "dirtyEntryCount": len(dirty_lines) if dirty_probe["ExitCode"] == 0 else None,
            "lockfiles": lockfiles,
            "gatedFingerprint": gated["gatedFingerprint"],
            "gatedInputs": gated["gatedInputs"],
            "gatedDirtyPaths": gated_dirty_paths(root_path, gated["gatedInputs"]) if root_path is not None else [],
            "lockfileHash": next((item["Sha256"] for item in lockfiles if item["Path"] == "Cargo.lock"), None),
            "imageToolchainPin": pin,
            "stable": root_probe["ExitCode"] == 0 and commit_probe["ExitCode"] == 0 and
                      dirty_probe["ExitCode"] == 0}


def command_available(command):
    if not command:
        return False
    value = command[0]
    return Path(value).is_file() or shutil.which(value) is not None


def windows_gnu_available(platform=None, rustup=None, runner=probe):
    platform = platform or ("windows" if os.name == "nt" else "linux" if sys.platform.startswith("linux") else "macos")
    if platform != "windows":
        return False
    rustup = rustup or shutil.which("rustup")
    if not rustup:
        return False
    result = runner([rustup, "toolchain", "list"])
    return result["ExitCode"] == 0 and bool(re.search(
        rf"^{re.escape(_PLAN.WINDOWS_GNU_TOOLCHAIN)}(?:\s|\(|$)", result["Output"], re.M))


def context(args, platform=None, runner=probe):
    platform = platform or ("windows" if os.name == "nt" else "linux" if sys.platform.startswith("linux") else "macos")
    return {"platform": platform, "embodiedPython":
            CI_PYTHON_VERSION if os.environ.get("CI", "").lower() == "true" else LOCAL_PYTHON_VERSION,
            "windowsGnu": windows_gnu_available(platform, runner=runner), "advisoryFormat": bool(args.advisory_format),
            "strictGitState": bool(args.strict_git_state),
            "inventoryUntrackedFileLimit": args.inventory_untracked_file_limit,
            "inVerificationContainer": os.environ.get("CLAW_VERIFY") == "1"}


def not_run(step, reason):
    return {"Stage": step["Stage"], "Category": step["Category"], "Name": step["Name"],
            "Command": _PROCESS.format_command(step["Command"]), "Required": step["Required"],
            "Status": "NotRun", "ExitCode": None, "DurationMs": None,
            "StartedUtc": None, "CompletedUtc": None, "LogPath": None,
            "LogSha256": None, "LogBytes": 0, "LogTruncated": False,
            "postRepository": None, "Note": reason}


def with_repository(row, initial):
    final = snapshot()
    row["postRepository"] = {"root": final["root"], "commit": final["commit"],
                              "dirty": final["dirty"], "dirtyEntryCount": final["dirtyEntryCount"],
                              "lockfiles": final["lockfiles"],
                              "stable": final["stable"] and final["commit"] == initial["commit"] and
                              final["lockfiles"] == initial["lockfiles"]}
    return row


def attributed(step, spec, rows, run_id, initial):
    source = next((row for row in rows if row["Name"] == spec["SourceGate"]), None)
    if (source is None or source["Status"] not in ("Pass", "Fail")
            or source.get("LogTruncated") or source.get("postRepository") is None):
        return None
    prefix = f"attributed to {spec['SourceGate']} in the same run (runId {run_id})"
    if source["Status"] == "Fail":
        row = dict(source, Stage=step["Stage"], Category=step["Category"], Name=step["Name"],
                   Command=_PROCESS.format_command(step["Command"]), Required=step["Required"],
                   Note=f"{prefix}: source gate failed, contract fails with it (own command not re-executed)")
        return row
    log_path = source.get("LogPath")
    log_sha256 = source.get("LogSha256")
    if not log_path or not isinstance(log_sha256, str) or not re.fullmatch(r"[0-9a-f]{64}", log_sha256):
        return None
    try:
        source_log = Path(log_path)
        if not source_log.is_file():
            return None
        log_contents = source_log.read_bytes()
    except (OSError, TypeError, ValueError):
        return None
    if hashlib.sha256(log_contents).hexdigest() != log_sha256:
        return None
    lines = log_contents.decode("utf-8", errors="replace").splitlines()
    proof = _EVIDENCE.test_section_evidence(lines, spec["SectionKind"], spec["SectionBin"],
                                             spec.get("Filter"), spec.get("RequiredTests", []))
    if not proof or proof["RunningTests"] <= 0 or proof["ExecutedTests"] <= 0 or proof["MissingTests"]:
        return None
    if spec.get("Filter") and not (proof.get("FilterMatches") or 0):
        return None
    note = f"{prefix}: own command not re-executed; section verified in source log: running={proof['RunningTests']}, passed_or_failed={proof['ExecutedTests']}"
    row = dict(source, Stage=step["Stage"], Category=step["Category"], Name=step["Name"],
               Command=_PROCESS.format_command(step["Command"]), Required=step["Required"], Note=note)
    return row


def run_gate(step, log_path, max_log_bytes=MAX_LOG_BYTES, quiet=False, log_tail_lines=80):
    """Run a catalog command from the repository root regardless of caller CWD."""
    previous = Path.cwd()
    os.chdir(ROOT)
    try:
        return _PROCESS.run_step(step, log_path, max_log_bytes, quiet, log_tail_lines)
    finally:
        os.chdir(previous)


def new_run_id(moment=None, identifier=None):
    moment = moment or dt.datetime.now(dt.timezone.utc)
    identifier = (identifier or uuid.uuid4().hex).replace("-", "")
    if not re.fullmatch(r"[0-9a-fA-F]{32}", identifier):
        raise ValueError("run identifier must be a 32-digit UUID hex value")
    value = moment.strftime("%Y%m%d-%H%M%S") + f"{moment.microsecond // 1000:03d}-" + identifier
    if not RUN_ID.fullmatch(value):
        raise ValueError("generated quality run identifier is invalid")
    return value


def is_reparse_point(path):
    try:
        info = path.lstat()
    except FileNotFoundError:
        return False
    if path.is_symlink():
        return True
    attributes = getattr(info, "st_file_attributes", 0)
    reparse_flag = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400)
    return bool(attributes & reparse_flag)


def assert_no_reparse_chain(path, repository_root=ROOT, reparse_check=is_reparse_point):
    root = Path(repository_root).resolve()
    candidate = Path(os.path.abspath(path))
    try:
        relative = candidate.relative_to(root)
    except ValueError as error:
        raise ValueError(f"quality path must remain inside repository root: {candidate}") from error
    current = root
    if reparse_check(current):
        raise ValueError(f"quality path traverses a reparse point: {current}")
    for part in relative.parts:
        current = current / part
        if reparse_check(current):
            raise ValueError(f"quality path traverses a reparse point: {current}")


def evidence_bytes(path):
    """Count evidence payloads while preserving historical Unix socket fixtures."""
    path = Path(path)
    assert_no_reparse_chain(path)
    if not path.is_dir():
        raise ValueError(f"Evidence path must be a directory: {path}")
    reparse_flag = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400)
    total, pending = 0, [path]
    while pending:
        for child in pending.pop().iterdir():
            info = child.lstat()
            windows_unix_socket = (
                getattr(info, "st_reparse_tag", None) == IO_REPARSE_TAG_AF_UNIX
                and getattr(info, "st_file_attributes", 0) & reparse_flag
            )
            if (stat.S_ISSOCK(info.st_mode)
                    or windows_unix_socket):
                continue
            if is_reparse_point(child):
                raise ValueError(f"Evidence path contains a reparse point: {child}")
            if stat.S_ISDIR(info.st_mode):
                pending.append(child)
            elif stat.S_ISREG(info.st_mode):
                total += info.st_size
            elif not stat.S_ISSOCK(info.st_mode):
                raise ValueError(f"Evidence path contains an unsupported special file: {child}")
    return total


def resolve_managed_path(requested, managed_relative_root, label, repository_root=ROOT,
                         reparse_check=is_reparse_point):
    root = Path(repository_root).resolve()
    managed = (root / managed_relative_root).absolute()
    candidate = Path(requested)
    if not candidate.is_absolute():
        candidate = root / candidate
    candidate = Path(os.path.abspath(candidate))
    try:
        candidate.relative_to(managed)
    except ValueError as error:
        raise ValueError(f"{label} must remain inside managed repository path '{managed}': {candidate}") from error
    assert_no_reparse_chain(candidate, root, reparse_check)
    if candidate.exists() and not candidate.is_dir():
        raise ValueError(f"{label} must resolve to a directory: {candidate}")
    return {"requestedPath": str(requested), "resolvedPath": str(candidate),
            "managedRoot": str(managed), "path": candidate}


def resolve_pinned_python(version, uv=None, runner=probe):
    uv = uv or shutil.which("uv")
    command = [uv or "uv", "python", "find", "--no-project", "--managed-python",
               "--no-python-downloads", "--offline", version]
    unavailable = {"Command": _PROCESS.format_command(command), "ExitCode": 127,
                   "Output": "uv is unavailable"}
    if not uv:
        return None, unavailable
    version_result = runner([uv, "--version"])
    if version_result["ExitCode"] != 0 or not uv_version_matches(version_result["Output"]):
        return None, dict(version_result, ExitCode=1,
                          Output=f"required uv {UV_VERSION} was not reported: {version_result['Output']}")
    result = runner(command)
    if result["ExitCode"] != 0:
        return None, result
    executable_text = result["Output"].strip()
    executable = Path(executable_text)
    if not executable_text or not executable.is_file():
        return None, dict(result, ExitCode=1, Output="uv did not resolve an existing Python interpreter")
    version_probe = runner([str(executable), "--version"])
    if version_probe["ExitCode"] != 0 or version_probe["Output"].strip() != f"Python {version}":
        return None, dict(version_probe, ExitCode=1,
                           Output=f"resolved interpreter does not match required Python {version}: {version_probe['Output']}")
    return str(executable.resolve()), version_probe


def uv_version_matches(output):
    return bool(re.fullmatch(r"uv\s+" + re.escape(UV_VERSION) + r"(?:\s+\([^\r\n]*\))?", output.strip()))


def pinned_python_command(step, executable, pin):
    command = list(step["Command"])
    if len(command) < 2 or command[0] != "uv" or command[1] != "run":
        return command
    try:
        python_option = command.index("--python")
        command_pin = command[python_option + 1]
        python_token = command.index("python", python_option + 2)
    except (ValueError, IndexError):
        return command
    if command_pin != pin or executable is None:
        return command
    return [executable, *command[python_token + 1:]]


def parse_args(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--stage", default="all")
    parser.add_argument("--list-stages", action="store_true")
    parser.add_argument("--plan-only", action="store_true")
    parser.add_argument("--advisory-format", action="store_true")
    parser.add_argument("--strict-git-state", action="store_true")
    parser.add_argument("--skip-audit", action="store_true")
    parser.add_argument("--report-dir", default=".sisyphus/evidence")
    parser.add_argument("--log-dir", default=".tmp/quality")
    parser.add_argument("--log-tail-lines", type=int, default=80)
    parser.add_argument("--cargo-target-dir")
    parser.add_argument("--allow-cache-over-budget", action="store_true",
                        help="record cache usage above the normal budget without rejecting the run")
    target_options = parser.add_mutually_exclusive_group()
    target_options.add_argument("--reuse-cargo-target", action="store_true")
    target_options.add_argument("--cleanup-cargo-target", action="store_true")
    parser.add_argument("--inventory-untracked-file-limit", type=int, default=25)
    args = parser.parse_args(argv)
    args.stage = args.stage.lower()
    return args


def prune_owned_artifacts(report_root, log_root, current_run_id, now_utc=None):
    """Retain the newest 20 runs union 14 days, within the original owned names.

    Operator evidence and nested ledgers are never reclamation candidates.
    Validate each complete candidate tree before any recursive removal.
    """
    cutoff = (now_utc or dt.datetime.now(dt.timezone.utc)).timestamp() - 14 * 86400
    reports = resolve_managed_path(report_root, '.sisyphus/evidence', 'ReportDir')['path']
    logs = resolve_managed_path(log_root, '.tmp/quality', 'LogDir')['path']
    pattern = re.compile(r'^(?:quality-check-(?P<quality>\d{8}-\d{9}-[0-9a-fA-F]{32})\.(?:json|md)|aborted-(?P<aborted>\d{8}-\d{9}-[0-9a-fA-F]{32})\.json)$')
    for root, directories in ((reports, False), (logs, True)):
        if not root.exists():
            continue
        groups = {}
        for path in root.iterdir():
            match = RUN_ID.fullmatch(path.name) if directories else pattern.fullmatch(path.name)
            if not match:
                continue
            if is_reparse_point(path):
                raise ValueError(f'linked quality artifact cannot be reclaimed: {path}')
            if directories != path.is_dir() or (not directories and not path.is_file()):
                continue
            run_id = path.name if directories else match['quality'] or match['aborted']
            groups.setdefault(run_id, []).append(path)
        newest = sorted(groups, key=lambda key: max(path.stat().st_mtime for path in groups[key]), reverse=True)
        keep = {current_run_id, *newest[:20]}
        keep.update(key for key in groups if any(path.stat().st_mtime >= cutoff for path in groups[key]))
        for key, paths in groups.items():
            if key in keep:
                continue
            for path in paths:
                assert_no_reparse_chain(path)
                if directories:
                    _TARGET.measure(path)
                    shutil.rmtree(path)
                else:
                    path.unlink()


def execution_environment(platform_name=None):
    """Record the current process environment without inferring its physical host."""
    return {"platform": platform_name or ("windows" if os.name == "nt" else
                                         "linux" if sys.platform.startswith("linux") else "macos"),
            "system": platform.system(), "kernelRelease": platform.release(), "machine": platform.machine(),
            "inContainer": os.environ.get("CLAW_VERIFY") == "1",
            "containerImage": os.environ.get("CLAW_VERIFY_IMAGE") or None}


def markdown(report):
    score = "UNVERIFIED" if report["score"] is None else f"{report['score']}/100"
    location = (f"container (CLAW_VERIFY=1, image: {report['options']['containerImage']})"
                if report["options"]["inContainer"] else "host")
    repository = report["repository"]
    execution = report.get("execution", {})
    lines = ["# Claw quality gate report", "", f"- Run ID: `{report['runId']}`",
             f"- Started (UTC): {report['runStartedUtc']}", f"- Generated (UTC): {report['generatedUtc']}",
             f"- Repository: `{repository['root']}`", f"- Commit: `{repository['commit']}`",
             f"- Dirty at start/end: **{repository['dirty']} / {repository['finalDirty']}**",
             f"- Repository state stable: **{repository['stable']}**",
             f"- Stage: `{report['stage']}`", f"- Execution location: {location}",
             f"- Execution platform: `{execution.get('platform', 'unknown')}` ({execution.get('system', 'unknown')}), "
             f"kernel `{execution.get('kernelRelease', 'unknown')}`, machine `{execution.get('machine', 'unknown')}`",
             f"- Status: **{report['status']}**", "- Completed: **True**",
             f"- Score: **{score}**",
             f"- Evidence coverage: **{report['evidenceCoverage']}%** ({report['evidencedGates']}/{report['applicableGates']} hard gates)",
             f"- Local gate verified: **{report['localGateVerified']}**",
             "- Release eligible: **False** (local attestation scope)",
             "- Embedded release eligible: **False** (matching-artifact HIL evidence is NotRun)",
             f"- Cargo target ownership/marker: **{report.get('provenance', {}).get('cargoTarget', {}).get('status', 'NotRun')}**",
             f"- Cache budget enforcement: **{'Waived' if report.get('options', {}).get('allowCacheOverBudget', False) else 'Enforced'}**",
             "", "A score below 100 is never a release threshold. NotRun, skipped gates, policy downgrades, missing evidence, or a dirty tree make the result UNVERIFIED.",
             "", "## Lockfiles", "", "| Path | Initial status | Initial SHA-256 | Final status | Final SHA-256 | Stable |",
             "|---|---|---|---|---|---|"]
    for item in report["lockfileComparisons"]:
        lines.append(f"| {item['Path']} | {item['InitialStatus']} | {item['InitialSha256']} | {item['FinalStatus']} | {item['FinalSha256']} | {item['Stable']} |")
    lines += ["", "## Toolchain", "", "| Tool | Command | Exit | Version |", "|---|---|---:|---|"]
    for name, item in report["toolchain"].items():
        command = str(item["Command"]).replace("|", "\\|")
        output = str(item["Output"]).replace("|", "\\|").replace("\n", " ")
        lines.append(f"| {name} | `{command}` | {item['ExitCode']} | {output} |")
    lines += ["", "## Fixed categories", "", "| Category | Weight | Status | Earned |", "|---|---:|---|---:|"]
    for item in report["categories"]:
        lines.append(f"| {item['Name']} | {item['Weight']} | {item['Status']} | {item['EarnedPoints']} |")
    lines += ["", "## Hard gates", "",
              "| Stage | Category | Gate | Status | Command | Exit | Duration (ms) | Log | Log SHA-256 | Log bytes | Truncated | Note |",
              "|---|---|---|---|---|---:|---:|---|---|---:|---|---|"]
    for row in report["gates"]:
        fields = [row.get(key) for key in ("Stage", "Category", "Name", "Status", "Command", "ExitCode",
                                           "DurationMs", "LogPath", "LogSha256", "LogBytes", "LogTruncated", "Note")]
        escaped = [str(value if value is not None else "").replace("|", "\\|").replace("\n", " ") for value in fields]
        escaped[4] = f"`{escaped[4]}`" if escaped[4] else ""
        lines.append("| " + " | ".join(escaped) + " |")
    lines += ["", "## Per-gate repository snapshots", "",
              "| Stage | Gate | Root | Commit | Dirty | Lockfiles | Stable |", "|---|---|---|---|---|---|---|"]
    for row in report["gates"]:
        snapshot = row.get("postRepository")
        if snapshot is None:
            continue
        locks = "; ".join(f"{lock['Path']}:{lock['Status']}:{lock['Sha256']}" for lock in snapshot["lockfiles"])
        lines.append(f"| {row['Stage']} | {row['Name']} | {snapshot['root']} | {snapshot['commit']} | {snapshot['dirty']} | {locks} | {snapshot['stable']} |")
    lines.append("")
    return "\n".join(lines)


def write_report(report, report_dir, reparse_check=is_reparse_point, publish_link=os.link):
    report_dir = resolve_managed_path(report_dir, ".sisyphus/evidence", "ReportDir",
                                      reparse_check=reparse_check)["path"]
    assert_no_reparse_chain(report_dir, reparse_check=reparse_check)
    report_dir.mkdir(parents=True, exist_ok=True)
    assert_no_reparse_chain(report_dir, reparse_check=reparse_check)
    if not RUN_ID.fullmatch(report["runId"]):
        raise ValueError("refusing to publish an invalid quality run identifier")
    base = report_dir / f"quality-check-{report['runId']}"
    json_path, md_path = base.with_suffix(".json"), base.with_suffix(".md")
    if json_path.exists() or md_path.exists():
        raise FileExistsError(f"quality evidence already exists for run {report['runId']}")
    nonce = uuid.uuid4().hex
    json_tmp = report_dir / f".quality-check-{report['runId']}.{nonce}.json.tmp"
    md_tmp = report_dir / f".quality-check-{report['runId']}.{nonce}.md.tmp"
    published = []
    try:
        payloads = ((json_tmp, json.dumps(report, ensure_ascii=False, indent=2) + "\n"),
                    (md_tmp, markdown(report)))
        occupied_bytes = evidence_bytes(report_dir)
        if occupied_bytes + sum(len(payload.encode("utf-8")) for _, payload in payloads) >= EVIDENCE_BUDGET_BYTES:
            raise ValueError(f"Evidence directory is at or above the {EVIDENCE_BUDGET_MIB} MiB safety limit")
        for path, payload in payloads:
            with path.open("x", encoding="utf-8", newline="\n") as stream:
                stream.write(payload)
                stream.flush()
                os.fsync(stream.fileno())
        # Hard-link publication is atomic and refuses to replace an existing
        # receipt on both POSIX and Windows. If the second link fails, remove
        # the first link so consumers never see a one-file completed report.
        publish_link(json_tmp, json_path)
        published.append(json_path)
        publish_link(md_tmp, md_path)
        published.append(md_path)
        json_tmp.unlink()
        md_tmp.unlink()
    except BaseException:
        for path in published:
            try:
                path.unlink()
            except OSError:
                pass
        for path in (json_tmp, md_tmp):
            try:
                path.unlink()
            except OSError:
                pass
        raise
    return json_path, md_path


def write_aborted(report_dir, run_id, stage, started_utc, rows, reason, target_provenance=None,
                  allow_cache_over_budget=False, platform_name=None):
    if not RUN_ID.fullmatch(run_id):
        raise ValueError("refusing to publish an invalid quality run identifier")
    report_dir = resolve_managed_path(report_dir, ".sisyphus/evidence", "ReportDir")["path"]
    assert_no_reparse_chain(report_dir)
    report_dir.mkdir(parents=True, exist_ok=True)
    assert_no_reparse_chain(report_dir)
    destination = report_dir / f"aborted-{run_id}.json"
    if destination.exists():
        raise FileExistsError(f"aborted quality receipt already exists for run {run_id}")
    payload = {"schemaVersion": 2, "completed": False, "aborted": True,
               "runId": run_id, "runStartedUtc": started_utc, "abortedUtc": now(),
               "stage": stage, "status": "ABORTED", "reason": reason,
               "execution": execution_environment(platform_name),
               "options": {"allowCacheOverBudget": bool(allow_cache_over_budget)},
               "gates": [{key: row.get(key) for key in ("Stage", "Name", "Required", "Status", "ExitCode")}
                         for row in rows]}
    if target_provenance is not None:
        payload["cargoTarget"] = target_provenance
    temporary = report_dir / f".aborted-{run_id}.{uuid.uuid4().hex}.json.tmp"
    try:
        with temporary.open("x", encoding="utf-8", newline="\n") as stream:
            json.dump(payload, stream, ensure_ascii=False, indent=2)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
        os.link(temporary, destination)
        temporary.unlink()
    except BaseException:
        try:
            temporary.unlink()
        except OSError:
            pass
        raise
    return destination


def new_not_run_rows(steps, selected_stages, reason):
    return [not_run(step, reason if step["Stage"] in selected_stages
                     else f"stage '{step['Stage']}' was not selected") for step in steps]


def validate_plan_results(plan, rows):
    """Require a terminal result for every planned gate before qualification."""
    steps = plan["steps"]
    if len(rows) != len(steps):
        raise ValueError("quality result inventory differs from the complete plan")
    identity = ("Name", "Stage", "Category", "Required")
    for step, row in zip(steps, rows, strict=True):
        if (any(row.get(key) != step[key] for key in identity)
                or type(row.get("Required")) is not bool
                or row.get("Status") not in ("Pass", "Fail", "NotRun")):
            raise ValueError(f"quality result does not match planned gate: {step['Name']}")


def run_plan(plan, run_id, initial, log_root, args, python_executable=None):
    rows = getattr(args, "_rows", None)
    if rows is None:
        rows = []
    cancel_code = None
    attributions = plan.get("attributions", {})
    for index, original_step in enumerate(plan["steps"]):
        if original_step["Stage"] not in plan["selectedStages"]:
            rows.append(not_run(original_step, f"stage '{original_step['Stage']}' was not selected"))
            continue
        step = dict(original_step)
        if cancel_code is not None:
            rows.append(not_run(step, "run cancelled before this gate started"))
            continue
        if args.skip_audit and step["Name"] in {"rust-audit-offline", "gui-audit", "gui-audit-production"}:
            rows.append(not_run(step, "audit was explicitly skipped"))
            continue
        if step.get("RequiredPlatform") == "Linux" and not sys.platform.startswith("linux"):
            rows.append(not_run(step, "This contract requires native Linux or the unified Linux container"))
            continue
        if step["Name"] == "deploy-script-contracts" and shutil.which("bash") is None:
            rows.append(not_run(step, "bash is unavailable; deploy script contracts were not executed"))
            continue
        image_proof_supplied = os.environ.get("CLAW_VERIFY") == "1" and any(
            key in os.environ for key in ("CLAW_VERIFY_IMAGE_PROOF", "CLAW_VERIFY_IMAGE_PROOF_SHA256",
                                           "CLAW_VERIFY_RUN_TOKEN"))
        if step["Name"] == "verify-image-pin" and shutil.which("docker") is None and not image_proof_supplied:
            rows.append(not_run(step, "docker command is unavailable; image pin verification was not executed"))
            continue
        if step["Name"] in attributions:
            row = attributed(step, attributions[step["Name"]], rows, run_id, initial)
            if row is not None:
                rows.append(row)
                continue
        if step.get("TestFramework") == "Unittest" and step["Command"][:2] == ["uv", "run"]:
            if python_executable is None:
                rows.append(not_run(step, "registered Python interpreter is unavailable; test gate was not executed"))
                continue
            step["Command"] = pinned_python_command(step, python_executable, args.python_version)
        quiet = bool(args.advisory_format and not step["Required"])
        safe_name = re.sub(r"[^A-Za-z0-9_.-]", "_", f"{step['Stage']}-{step['Name']}")
        log_path = log_root / f"{safe_name}.log"
        assert_no_reparse_chain(log_path)
        row = run_gate(step, log_path, MAX_LOG_BYTES, quiet, args.log_tail_lines)
        rows.append(with_repository(row, initial))
        if row.get("ExitCode") in (130, 143, 149):
            cancel_code = row["ExitCode"]
    return rows, cancel_code


def lockfile_comparisons(initial, final):
    comparisons = []
    for before in initial["lockfiles"]:
        after = next((item for item in final["lockfiles"] if item["Path"] == before["Path"]), None)
        stable = (before["Status"] == "Present" and after is not None and
                  after["Status"] == "Present" and before["Sha256"] == after["Sha256"])
        comparisons.append({"Path": before["Path"], "InitialStatus": before["Status"],
                            "InitialSha256": before["Sha256"],
                            "FinalStatus": after["Status"] if after else "Missing",
                            "FinalSha256": after["Sha256"] if after else None,
                            "Stable": stable})
    return comparisons


def repository_assessment(initial, final, rows):
    root_identity_stable = (initial["rootProbe"]["ExitCode"] == 0 and
                            final["rootProbe"]["ExitCode"] == 0 and
                            initial["root"] is not None and final["root"] is not None and
                            os.path.normcase(initial["root"]) == os.path.normcase(str(ROOT.resolve())) and
                            os.path.normcase(final["root"]) == os.path.normcase(str(ROOT.resolve())))
    commit_stable = (initial["commit"] is not None and initial["commit"] == final["commit"] and
                     final["commitProbe"]["ExitCode"] == 0)
    clean_state_stable = initial["dirty"] is False and final["dirty"] is False
    comparisons = lockfile_comparisons(initial, final)
    locks_stable = bool(comparisons) and all(item["Stable"] for item in comparisons)
    gate_rows = [row for row in rows if row.get("postRepository") is not None]
    gate_states_stable = all(row["postRepository"]["stable"] for row in gate_rows)
    initial_source = initial.get("sourceSnapshotContentSha256")
    source_stable = (isinstance(initial_source, str) and
                     re.fullmatch(r"[0-9a-f]{64}", initial_source) is not None and
                     initial_source == final.get("sourceSnapshotContentSha256"))
    initial_gated = initial.get("gatedFingerprint")
    gated_stable = (isinstance(initial_gated, str) and
                    re.fullmatch(r"[0-9a-f]{64}", initial_gated) is not None and
                    initial_gated == final.get("gatedFingerprint"))
    stable = (root_identity_stable and commit_stable and clean_state_stable and locks_stable and
              gate_states_stable and source_stable and gated_stable and initial["stable"] and final["stable"])
    return {"rootIdentityStable": root_identity_stable, "commitStable": commit_stable,
            "cleanStateStable": clean_state_stable, "lockfilesStable": locks_stable,
            "gateStatesStable": gate_states_stable, "stable": stable,
            "sourceSnapshotStable": source_stable, "gatedFingerprintStable": gated_stable,
            "lockfileComparisons": comparisons}


def toolchain_evidence(context_value, python_executable, python_resolution, selected_stages):
    rustup_prefix = (["rustup", "run", _PLAN.WINDOWS_GNU_TOOLCHAIN]
                     if context_value["windowsGnu"] else [])
    python_version = python_resolution
    toolchain = {
        "uv": probe(["uv", "--version"]),
        "rustc": probe(["rustc", "--version", "--verbose"]),
        "cargo": probe(["cargo", "--version"]),
        "rustfmt": probe([*rustup_prefix, "cargo", "fmt", "--version"]),
        "clippy": probe([*rustup_prefix, "cargo", "clippy", "--version"]),
        "cargoAudit": probe(["cargo", "audit", "--version"]),
        "pythonEmbodied": python_version,
    }
    if not uv_version_matches(toolchain["uv"]["Output"]):
        toolchain["uv"]["ExitCode"] = 1
    rust_output = toolchain["rustc"]["Output"]
    rust_commit_match = re.search(r"(?m)^commit-hash:\s*([0-9a-fA-F]{8,})\s*$", rust_output)
    rust_commit = rust_commit_match.group(1) if rust_commit_match else ""
    cargo_match = re.fullmatch(r"cargo\s+" + re.escape(RUST_VERSION) + r"(?:\s+\([^\r\n]+\))?", toolchain["cargo"]["Output"].strip())
    rustc_match = bool(re.match(r"^rustc\s+" + re.escape(RUST_VERSION) + r"(?:\s|$)", rust_output))
    rustfmt_hash = re.search(r"\(([0-9a-fA-F]{8,})\s", toolchain["rustfmt"]["Output"])
    clippy_hash = re.search(r"\(([0-9a-fA-F]{8,})\s", toolchain["clippy"]["Output"])
    rustfmt_match = bool(rustfmt_hash and rust_commit and rustfmt_hash.group(1).lower().startswith(rust_commit[:8].lower()))
    clippy_match = bool(clippy_hash and rust_commit and clippy_hash.group(1).lower().startswith(rust_commit[:8].lower()))
    rust_versions_match = (rustc_match and cargo_match is not None and rustfmt_match and clippy_match and
                           all(toolchain[name]["ExitCode"] == 0 for name in ("rustc", "cargo", "rustfmt", "clippy")))
    rust_reason = None if rust_versions_match else (
        f"required Rust {RUST_VERSION} and matching rustfmt/clippy toolchain commit were not reported")
    python_matches = (python_executable is not None and python_version["ExitCode"] == 0 and
                      python_version["Output"].strip() == f"Python {context_value['embodiedPython']}")
    python_reason = None if python_matches else (
        f"required embodied Python version {context_value['embodiedPython']} was not resolved and verified")
    complete = all(item["ExitCode"] == 0 for item in toolchain.values())
    return toolchain, rust_versions_match, rust_reason, python_matches, python_reason, complete


def build_report(run_id, started_utc, generated_utc, completed_utc, stage, args,
                 report_info, log_info, log_root, initial, final, repo_assessment,
                 toolchain, rust_matches, rust_reason, python_matches, python_reason,
                 toolchain_complete, assessed, rows, invocation_root, context_value,
                 target_provenance=None):
    report_path = report_info["path"]
    json_path = report_path / f"quality-check-{run_id}.json"
    markdown_path = report_path / f"quality-check-{run_id}.md"
    target_provenance = target_provenance or {"resolvedPath": None, "markerPath": None, "markerSha256": None,
                         "finalMarkerSha256": None, "markerStable": None, "marker": None,
                         "previousMarker": None, "initialBytes": None, "finalBytes": None,
                         "budgetBytes": CARGO_TARGET_BUDGET, "status": "NotRun",
                         "reason": "Cargo target was not prepared"}
    execution = execution_environment(context_value["platform"])
    return {
        "schemaVersion": 2, "completed": True, "runId": run_id,
        "execution": execution,
        "runStartedUtc": started_utc, "generatedUtc": generated_utc,
        "completedUtc": completed_utc, "stage": stage, "status": assessed["status"],
        "score": assessed["score"], "attestationScope": "local",
        "localGateVerified": assessed["localGateVerified"],
        "evidenceCoverage": assessed["evidenceCoverage"],
        "evidencedGates": assessed["evidencedGateCount"],
        "applicableGates": assessed["requiredGateCount"], "releaseEligible": False,
        "embeddedReleaseEligible": False, "hilEvidence": "NotRun",
        "releaseRule": "Local evidence is necessary but not release evidence; matching CI hard gates and artifacts are also required",
        "paths": {"reportDir": report_info["resolvedPath"], "reportMarkdownPath": str(markdown_path),
                  "reportJsonPath": str(json_path), "logDir": log_info["resolvedPath"],
                  "cargoTargetDir": target_provenance["resolvedPath"],
                  "cargoTargetMarkerPath": target_provenance["markerPath"],
                  "cargoTargetMarkerSha256": target_provenance["markerSha256"]},
        "provenance": {
            "report": {"requestedPath": report_info["requestedPath"],
                       "resolvedPath": report_info["resolvedPath"], "managedRoot": report_info["managedRoot"],
                       "markdownPath": str(markdown_path), "jsonPath": str(json_path)},
            "log": {"requestedPath": log_info["requestedPath"],
                    "resolvedPath": log_info["resolvedPath"], "managedRoot": log_info["managedRoot"]},
            "cargoTarget": target_provenance,
        },
        "repository": {
            "root": initial["root"], "invocationRoot": str(invocation_root),
            "rootProbe": initial["rootProbe"], "rootIdentityStable": repo_assessment["rootIdentityStable"],
            "commit": initial["commit"], "dirty": initial["dirty"],
            "dirtyEntryCount": initial["dirtyEntryCount"], "finalCommit": final["commit"],
            "finalDirty": final["dirty"], "finalDirtyEntryCount": final["dirtyEntryCount"],
            "commitStable": repo_assessment["commitStable"], "cleanStateStable": repo_assessment["cleanStateStable"],
            "lockfilesStable": repo_assessment["lockfilesStable"],
            "gateStatesStable": repo_assessment["gateStatesStable"], "stable": repo_assessment["stable"],
            "commitProbe": initial["commitProbe"], "dirtyProbe": initial["dirtyProbe"],
            "finalCommitProbe": final["commitProbe"], "finalDirtyProbe": final["dirtyProbe"],
            "sourceSnapshotContentSha256": initial.get("sourceSnapshotContentSha256"),
            "finalSourceSnapshotContentSha256": final.get("sourceSnapshotContentSha256"),
            "sourceSnapshotStable": repo_assessment.get("sourceSnapshotStable", False),
            "gatedFingerprint": initial.get("gatedFingerprint"),
            "finalGatedFingerprint": final.get("gatedFingerprint"),
            "gatedFingerprintStable": repo_assessment.get("gatedFingerprintStable", False),
            "gatedInputs": initial.get("gatedInputs"),
            "gatedDirtyPaths": final.get("gatedDirtyPaths", []),
            "lockfileHash": next((item["Sha256"] for item in initial["lockfiles"]
                                  if item["Path"] == "Cargo.lock"), None),
            "imageToolchainPin": initial.get("imageToolchainPin"),
        },
        "options": {"advisoryFormat": bool(args.advisory_format),
                    "strictGitState": bool(args.strict_git_state), "skipAudit": bool(args.skip_audit),
                    "inContainer": execution["inContainer"],
                    "containerImage": execution["containerImage"],
                    "allowCacheOverBudget": bool(args.allow_cache_over_budget),
                    "windowsGnuToolchain": context_value["windowsGnu"],
                    "uvVersionMatches": toolchain["uv"]["ExitCode"] == 0},
        "requiredRustVersion": RUST_VERSION, "rustVersionMatches": rust_matches,
        "rustVersionReason": rust_reason, "requiredPythonVersion": args.python_version,
        "pythonVersionMatches": python_matches, "pythonVersionReason": python_reason,
        "toolchain": toolchain, "lockfiles": initial["lockfiles"],
        "finalLockfiles": final["lockfiles"],
        "lockfileComparisons": repo_assessment["lockfileComparisons"],
        "categories": assessed["categories"], "gates": rows,
    }


def target_usage(provenance):
    if os.environ.get("CLAW_VERIFY") == "1" and os.environ.get("CLAW_VERIFY_CACHE_ROOT"):
        usage = _load("quality-container").measure_container_cache()
        return usage
    amount = _TARGET.measure(provenance["resolvedPath"])
    return {"targetBytes": amount}


def target_validation_failure(plan, log_root, reason):
    path = log_root / "cargo-target-budget.log"
    assert_no_reparse_chain(path)
    path.write_text(str(reason) + "\n", encoding="utf-8")
    return {"Stage": plan["selectedStages"][-1], "Category": "Maintainability",
            "Name": "cargo-target-budget", "Command": "Cargo target/cache final validation",
            "Required": True, "Status": "Fail", "ExitCode": 1, "DurationMs": None,
            "StartedUtc": None, "CompletedUtc": now(), "LogPath": str(path),
            "LogSha256": sha(path), "LogBytes": path.stat().st_size,
            "LogTruncated": False, "postRepository": None,
            "Note": f"Internal validation, no subprocess executed. Final cache check failed: {reason}"}


def validate_target_budget(amount, allow_over_budget=False):
    """Keep cache measurements and structural checks while optionally waiving only the size cap."""
    if allow_over_budget:
        if type(amount) is not int or amount < 0:
            raise ValueError(f"verification cache uses invalid logical byte count: {amount!r}")
        return
    _TARGET.assert_budget(amount)


def complete_target(provenance, initial, lock, allow_over_budget=False):
    """Record postflight bytes before enforcing the budget, including failed runs."""
    try:
        usage = target_usage(provenance)
        provenance["finalBytes"] = usage["targetBytes"]
        if "combinedBytes" in usage:
            provenance["verificationCache"]["final"] = usage
        validate_target_budget(usage.get("combinedBytes", usage["targetBytes"]), allow_over_budget)
        _TARGET.finalize(provenance, ROOT, initial["commit"], lock["Sha256"])
    except (ValueError, OSError) as error:
        provenance["status"] = "Fail"
        provenance["reason"] = str(error)
        return str(error)
    return None


def main(argv=None, *, interpreter_resolver=resolve_pinned_python,
         context_factory=context, snapshot_factory=snapshot, source_snapshot_factory=source_snapshot):
    args = parse_args(argv)
    args.stage = args.stage.lower()
    if args.inventory_untracked_file_limit < 1 or args.inventory_untracked_file_limit > 200:
        print("inventory-untracked-file-limit must be between 1 and 200", file=sys.stderr)
        return 2
    if args.log_tail_lines < 0:
        print("log-tail-lines must not be negative", file=sys.stderr)
        return 2
    try:
        context_value = context_factory(args)
        plan = _PLAN.plan(ROOT, args.stage, context_value)
    except (ValueError, OSError, KeyError, TypeError) as error:
        print(f"quality plan failed: {error}", file=sys.stderr)
        return 2
    if args.list_stages:
        for name, stage in plan["stages"].items():
            print(f"{name}: {stage['description']}")
        return 0
    if args.plan_only:
        print(json.dumps(plan, ensure_ascii=False, separators=(",", ":")))
        return 0

    started_utc = now()
    run_id = new_run_id()
    invocation_root = Path.cwd()
    rows = []
    args._rows = rows
    args.python_version = context_value["embodiedPython"]
    report_info = None
    previous_target = os.environ.get("CARGO_TARGET_DIR")
    target_provenance = None
    try:
        report_info = resolve_managed_path(args.report_dir, ".sisyphus/evidence", "ReportDir")
        log_info = resolve_managed_path(args.log_dir, ".tmp/quality", "LogDir")
        report_info["path"].mkdir(parents=True, exist_ok=True)
        log_info["path"].mkdir(parents=True, exist_ok=True)
        assert_no_reparse_chain(report_info["path"])
        assert_no_reparse_chain(log_info["path"])
        prune_owned_artifacts(report_info['path'], log_info['path'], run_id)
        if evidence_bytes(report_info["path"]) >= EVIDENCE_BUDGET_BYTES:
            raise ValueError(f"Evidence directory is at or above the {EVIDENCE_BUDGET_MIB} MiB safety limit")
        log_root = log_info["path"] / run_id
        log_root.mkdir(exist_ok=False)
        assert_no_reparse_chain(log_root)
        gated_initial = gated_snapshot(ROOT)
        initial = dict(snapshot_factory(),
                       sourceSnapshotContentSha256=source_snapshot_digest(source_snapshot_factory(ROOT)),
                       gatedFingerprint=gated_initial["gatedFingerprint"],
                       gatedInputs=gated_initial["gatedInputs"],
                       imageToolchainPin=toolchain_pin(context_value))
        lock = next((item for item in initial["lockfiles"] if item["Path"] == "Cargo.lock"), None)
        if lock is None or lock["Status"] != "Present" or not lock["Sha256"]:
            raise ValueError("Cargo.lock must be present and hashable before preparing the external Cargo target")
        target = _TARGET.resolve_target(ROOT, args.cargo_target_dir)
        target_provenance = _TARGET.initialize(
            target, ROOT, initial["commit"], lock["Sha256"],
            cleanup=args.cleanup_cargo_target, reuse=args.reuse_cargo_target,
            allow_empty=os.environ.get("CLAW_VERIFY") == "1" and target == Path("/target"))
        target_provenance["allowCacheOverBudget"] = bool(args.allow_cache_over_budget)
        os.environ["CARGO_TARGET_DIR"] = str(target)
        usage = target_usage(target_provenance)
        target_provenance["initialBytes"] = usage["targetBytes"]
        if "combinedBytes" in usage:
            target_provenance["verificationCache"] = {"initial": usage, "final": None}
        validate_target_budget(usage.get("combinedBytes", usage["targetBytes"]), args.allow_cache_over_budget)
        python_executable, python_resolution = interpreter_resolver(args.python_version)
        args._rows = rows
        cancel_code = None
        handlers = {}

        def cancel(signum, frame):
            del frame
            code = 149 if hasattr(signal, "SIGBREAK") and signum == signal.SIGBREAK else 143 if signum == signal.SIGTERM else 130
            raise RunCancelled(code)

        if __import__("threading").current_thread() is __import__("threading").main_thread():
            for name in ("SIGINT", "SIGTERM", "SIGBREAK"):
                number = getattr(signal, name, None)
                if number is not None:
                    handlers[number] = signal.signal(number, cancel)
        try:
            rows, cancel_code = run_plan(plan, run_id, initial, log_root, args, python_executable)
            validate_plan_results(plan, rows)
            if cancel_code is not None:
                complete_target(target_provenance, initial, lock, args.allow_cache_over_budget)
                write_aborted(report_info["path"], run_id, args.stage, started_utc, rows,
                              f"gate process returned cancellation exit code {cancel_code}", target_provenance,
                              args.allow_cache_over_budget, context_value["platform"])
                return cancel_code
        except RunCancelled as error:
            remaining_steps = plan["steps"][len(rows):]
            rows.extend(new_not_run_rows(remaining_steps, plan["selectedStages"], "run cancelled before this gate started"))
            complete_target(target_provenance, initial, lock, args.allow_cache_over_budget)
            receipt = write_aborted(report_info["path"], run_id, args.stage, started_utc, rows, str(error),
                                    target_provenance, args.allow_cache_over_budget, context_value["platform"])
            print(f"Quality run aborted; receipt: {receipt}", file=sys.stderr)
            return error.exit_code
        except Exception as error:
            complete_target(target_provenance, initial, lock, args.allow_cache_over_budget)
            receipt = write_aborted(report_info["path"], run_id, args.stage, started_utc, rows, str(error),
                                    target_provenance, args.allow_cache_over_budget, context_value["platform"])
            print(f"Quality run aborted; receipt: {receipt}; {error}", file=sys.stderr)
            return 1
        finally:
            for number, handler in handlers.items():
                signal.signal(number, handler)

        target_error = complete_target(target_provenance, initial, lock, args.allow_cache_over_budget)
        if target_error:
            rows.append(target_validation_failure(plan, log_root, target_error))

        gated_final = gated_snapshot(ROOT)
        final = dict(snapshot_factory(),
                     sourceSnapshotContentSha256=source_snapshot_digest(source_snapshot_factory(ROOT)),
                     gatedFingerprint=gated_final["gatedFingerprint"],
                     gatedInputs=gated_final["gatedInputs"],
                     gatedDirtyPaths=gated_dirty_paths(ROOT, gated_final["gatedInputs"]),
                     imageToolchainPin=toolchain_pin(context_value))
        repo_assessment = repository_assessment(initial, final, rows)
        toolchain, rust_matches, rust_reason, python_matches, python_reason, toolchain_complete = \
            toolchain_evidence(context_value, python_executable, python_resolution, plan["selectedStages"])
        assessed = _VERDICT.assess(rows, WEIGHTS, plan["selectedStages"], args.stage,
                                   repo_assessment["stable"], toolchain_complete, rust_matches,
                                   python_matches, args.advisory_format, args.skip_audit,
                                   cache_budget_waived=args.allow_cache_over_budget)
        generated_utc = now()
        completed_utc = now()
        report = build_report(run_id, started_utc, generated_utc, completed_utc, args.stage, args,
                              report_info, log_info, log_root, initial, final, repo_assessment,
                              toolchain, rust_matches, rust_reason, python_matches, python_reason,
                              toolchain_complete, assessed, rows, invocation_root, context_value, target_provenance)
        write_report(report, report_info["path"])
        if args.cleanup_cargo_target and target_provenance["status"] == "Pass":
            try:
                _TARGET.remove_owned(target, ROOT)
            except (ValueError, OSError) as error:
                print(f"Cargo target cleanup failed; completed gate evidence retained: {error}", file=sys.stderr)
                return 1
        return assessed["exitCode"]
    except (ValueError, OSError) as error:
        if report_info is not None:
            try:
                receipt = write_aborted(report_info["path"], run_id, args.stage, started_utc, rows, str(error),
                                        target_provenance, args.allow_cache_over_budget, context_value["platform"])
                print(f"Quality run aborted; receipt: {receipt}; {error}", file=sys.stderr)
            except Exception as receipt_error:
                print(f"Quality run aborted and receipt publication failed: {receipt_error}; {error}", file=sys.stderr)
        else:
            print(f"quality setup failed: {error}", file=sys.stderr)
        return 1
    finally:
        if previous_target is None:
            os.environ.pop("CARGO_TARGET_DIR", None)
        else:
            os.environ["CARGO_TARGET_DIR"] = previous_target


if __name__ == "__main__":
    raise SystemExit(main())
