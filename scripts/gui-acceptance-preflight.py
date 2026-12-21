"""GUI acceptance preflight / postflight helper.

Shared, standard-library-only checks for GUI artifact acceptance:

- verify a built ``claw-gpui`` executable is newer than its tracked sources
  (no reuse of a stale or previously accepted build artifact);
- read the PE Optional Header Subsystem field without third-party libraries;
- locate processes that run the exact executable path (never kill by name);
- record a single JSONL manifest describing the checked artifact.

The script is importable: :mod:`quality-native-gates` and other scripts may
load it by path with ``importlib``. No third-party dependency, ctypes, or
unsafe call is used. Run with ``python -B``.
"""
from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
from typing import Callable, Optional, Sequence, Tuple

ROOT = Path(__file__).resolve().parents[1]

_DEFAULT_SOURCE_REL = (
    Path('crates/claw-gui/src'),
    Path('crates/claw-gui/Cargo.toml'),
    Path('crates/claw-gui/build.rs'),
    Path('crates/claw-tools/src'),
    Path('crates/claw-tools/Cargo.toml'),
    Path('crates/claw-runtime/src'),
    Path('crates/claw-runtime/Cargo.toml'),
    Path('crates/claw-api/src'),
    Path('crates/claw-api/Cargo.toml'),
    Path('crates/claw-config/src'),
    Path('crates/claw-config/Cargo.toml'),
    Path('crates/claw-providers/src'),
    Path('crates/claw-providers/Cargo.toml'),
    Path('Cargo.toml'),
    Path('Cargo.lock'),
)
_PE32_MAGIC = 0x10B
_PE32_PLUS_MAGIC = 0x20B
_PE_HEADER_LIMIT = 1 << 16


def _console_print(*values, sep=' ', end='\n'):
    """Write text without failing when the active terminal cannot encode it."""
    text = sep.join(str(value) for value in values) + end
    encoding = getattr(sys.stdout, 'encoding', None) or 'utf-8'
    try:
        text = text.encode(encoding, errors='backslashreplace').decode(encoding)
    except LookupError:
        text = text.encode('utf-8', errors='backslashreplace').decode(encoding)
    sys.stdout.write(text)
    sys.stdout.flush()


def file_sha256(path: os.PathLike | str) -> str:
    """Return the hex SHA-256 digest of a regular file."""
    digest = hashlib.sha256()
    with open(path, 'rb') as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b''):
            digest.update(chunk)
    return digest.hexdigest()


def pe_subsystem(path: os.PathLike | str) -> Optional[int]:
    """Parse the PE Optional Header Subsystem (uint16).

    Returns ``None`` when the file is not a readable PE32/PE32+ image.
    Supports PE32 (magic ``0x10b``) and PE32+ (magic ``0x20b``); the
    Subsystem field sits at Optional Header offset 68 in both layouts.
    """
    try:
        with open(path, 'rb') as handle:
            data = handle.read(_PE_HEADER_LIMIT)
    except OSError:
        return None
    if len(data) < 0x40 or data[0:2] != b'MZ':
        return None
    e_lfanew = int.from_bytes(data[0x3C:0x40], 'little')
    if e_lfanew <= 0 or e_lfanew + 24 > len(data):
        return None
    if data[e_lfanew:e_lfanew + 4] != b'PE\0\0':
        return None
    optional_off = e_lfanew + 4 + 20
    if optional_off + 2 > len(data):
        return None
    magic = int.from_bytes(data[optional_off:optional_off + 2], 'little')
    if magic not in (_PE32_MAGIC, _PE32_PLUS_MAGIC):
        return None
    subsystem_off = optional_off + 68
    if subsystem_off + 2 > len(data):
        return None
    return int.from_bytes(data[subsystem_off:subsystem_off + 2], 'little')


def _iter_source_files(repo: Optional[Path], paths: Sequence[os.PathLike | str]):
    for raw in paths:
        candidate = Path(raw)
        if not candidate.is_absolute() and repo is not None:
            candidate = repo / candidate
        try:
            if candidate.is_dir():
                for child in candidate.rglob('*'):
                    if child.is_file() and not child.is_symlink():
                        yield child
            elif candidate.is_file() and not candidate.is_symlink():
                yield candidate
        except OSError:
            continue


def newest_source(repo: Optional[Path],
                  paths: Sequence[os.PathLike | str]) -> Tuple[Optional[Path], int]:
    """Return the newest source file and its ``mtime_ns`` (``None, 0`` if none)."""
    best: Optional[Path] = None
    best_mtime = 0
    for source in _iter_source_files(repo, paths):
        try:
            mtime = source.stat().st_mtime_ns
        except OSError:
            continue
        if best is None or mtime > best_mtime:
            best, best_mtime = source, mtime
    return best, best_mtime


def sources_for_repo(repo: os.PathLike | str) -> list[Path]:
    """Default tracked GUI sources; missing entries are skipped."""
    root = Path(repo)
    return [root / rel for rel in _DEFAULT_SOURCE_REL if (root / rel).exists()]


def freshness_issues(exe: os.PathLike | str,
                     sources: Sequence[os.PathLike | str]) -> list[str]:
    """Return stale/missing/symlink issues; an empty list means fresh."""
    artifact = Path(exe)
    try:
        if not artifact.is_file():
            return [f'missing: {artifact} is not a regular file']
    except OSError as error:
        return [f'unreadable: {artifact}: {error}']
    issues: list[str] = []
    if artifact.is_symlink():
        issues.append(f'symlink: {artifact} must be a concrete artifact, not a symlink')
    try:
        exe_mtime = artifact.stat().st_mtime_ns
    except OSError as error:
        return [f'unreadable: {artifact}: {error}']
    newest_path, newest_mtime = newest_source(None, sources)
    if newest_path is not None and exe_mtime < newest_mtime:
        issues.append(
            f'stale: {artifact} (mtime {exe_mtime}) is older than source '
            f'{newest_path} (mtime {newest_mtime})')
    return issues


def _normalize_executable(path_text: str) -> str:
    try:
        resolved = str(Path(path_text).resolve())
    except OSError:
        resolved = path_text
    return resolved.casefold() if os.name == 'nt' else resolved


def _windows_processes(runner: Callable) -> list[Tuple[int, str]]:
    script = (
        "Get-CimInstance Win32_Process | "
        "Where-Object { $_.ExecutablePath } | "
        "Select-Object ProcessId,ExecutablePath | ConvertTo-Json")
    try:
        result = runner(['powershell', '-NoProfile', '-Command', script],
                        capture_output=True, timeout=30)
    except (OSError, subprocess.TimeoutExpired):
        return []
    raw = getattr(result, 'stdout', '')
    if isinstance(raw, bytes):
        raw = raw.decode('utf-8', errors='replace')
    raw = (raw or '').strip()
    if not raw:
        return []
    try:
        data = json.loads(raw)
    except json.JSONDecodeError:
        return []
    if isinstance(data, dict):
        data = [data]
    rows: list[Tuple[int, str]] = []
    for item in data:
        try:
            rows.append((int(item['ProcessId']), str(item['ExecutablePath'])))
        except (KeyError, TypeError, ValueError):
            continue
    return rows


def _posix_processes() -> list[Tuple[int, str]]:
    rows: list[Tuple[int, str]] = []
    proc = Path('/proc')
    if not proc.is_dir():
        return rows
    for entry in proc.iterdir():
        if not entry.name.isdigit():
            continue
        try:
            target = os.readlink(entry / 'exe')
        except OSError:
            continue
        rows.append((int(entry.name), target))
    return rows


def processes_using_exe(exe: os.PathLike | str,
                        runner: Callable = subprocess.run) -> list[int]:
    """Return PIDs whose executable path resolves to exactly ``exe``.

    Matching is path-exact (normalized absolute path, case-insensitive on
    Windows). Processes are never matched by name; other homes or instances
    of the same binary must not be touched.
    """
    target = _normalize_executable(str(Path(exe).resolve()))
    rows = _windows_processes(runner) if os.name == 'nt' else _posix_processes()
    pids: list[int] = []
    for pid, path_text in rows:
        try:
            if _normalize_executable(path_text) == target:
                pids.append(pid)
        except OSError:
            continue
    return sorted(set(pids))


def terminate_pids(pids: Sequence[int],
                   runner: Callable = subprocess.run) -> list[int]:
    """Terminate only the given PIDs; return those that stopped successfully."""
    terminated: list[int] = []
    for pid in pids:
        if os.name == 'nt':
            try:
                result = runner(['taskkill', '/PID', str(pid), '/T', '/F'],
                                capture_output=True, timeout=10)
                if getattr(result, 'returncode', 1) == 0:
                    terminated.append(pid)
            except (OSError, subprocess.TimeoutExpired):
                continue
        else:
            try:
                os.kill(pid, signal.SIGKILL)
                terminated.append(pid)
            except ProcessLookupError:
                continue
            except OSError:
                continue
    return terminated


def _allowed_temp_dir(path: Path, repo: Path) -> bool:
    try:
        resolved = path.resolve()
        root = repo.resolve()
        system_tmp = Path(tempfile.gettempdir()).resolve()
    except OSError:
        return False
    inside_repo_tmp = root / '.tmp' in resolved.parents
    if resolved == root or (root in resolved.parents and not inside_repo_tmp):
        return False
    return inside_repo_tmp or system_tmp in resolved.parents


def _parse_values(values: Optional[Sequence[str]]) -> list[str]:
    items: list[str] = []
    for value in values or []:
        for part in value.split(','):
            part = part.strip()
            if part:
                items.append(part)
    return items


def _manifest_row(exe: Path, repo: Path, sources: list[str], killed: list[int],
                  pe: Optional[int], rc: int, notes: list[str]) -> dict:
    newest_path, newest_mtime = newest_source(repo, sources)
    try:
        stat = exe.stat()
        size = stat.st_size
        mtime_ns = stat.st_mtime_ns
        sha = file_sha256(exe)
    except OSError:
        size = None
        mtime_ns = None
        sha = None
    return {
        'time': dt.datetime.now(dt.timezone.utc).isoformat(),
        'exe': str(exe),
        'size': size,
        'sha256': sha,
        'mtime_ns': mtime_ns,
        'newestSource': {
            'path': str(newest_path) if newest_path is not None else None,
            'mtime_ns': newest_mtime,
        },
        'peSubsystem': pe,
        'killedPids': killed,
        'rc': rc,
        'notes': notes,
    }


def _load_manifest(path: Path) -> list[dict]:
    rows: list[dict] = []
    if not path.exists():
        return rows
    for line in path.read_text(encoding='utf-8').splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            rows.append(json.loads(line))
        except json.JSONDecodeError:
            continue
    return rows


def _append_manifest(path: Path, row: dict) -> int:
    """Append the row; tag an unchanged repeat. Return the new line number."""
    existing = _load_manifest(path)
    for index, prior in enumerate(existing, start=1):
        if (prior.get('rc') == 0 and prior.get('sha256') == row['sha256']
                and prior.get('mtime_ns') == row['mtime_ns']):
            row['notes'].append(f'unchanged since line {index}')
            break
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open('a', encoding='utf-8') as handle:
        handle.write(json.dumps(row, ensure_ascii=False) + '\n')
    return len(existing) + 1


def _run_preflight(args: argparse.Namespace) -> int:
    exe = Path(args.exe)
    repo = Path(args.repo)
    source_values = _parse_values(args.sources) or [
        str(source) for source in sources_for_repo(repo)]
    notes: list[str] = []
    killed: list[int] = []

    if args.kill_stale:
        pids = processes_using_exe(exe)
        if pids:
            _console_print(f'processes using {exe}: {pids}')
            killed = terminate_pids(pids)
            _console_print(f'terminated: {killed}')
        else:
            _console_print(f'no process using {exe}')

    issues = freshness_issues(exe, source_values)
    pe: Optional[int] = None
    if exe.is_file():
        pe = pe_subsystem(exe)
        if os.name == 'nt' and args.expect_pe_subsystem != 0:
            if pe is None:
                issues.append(f'not a PE32/PE32+ image: {exe}')
            elif pe != args.expect_pe_subsystem:
                issues.append(
                    f'PE subsystem {pe} does not match expected '
                    f'{args.expect_pe_subsystem}: {exe}')

    rc = 1 if issues else 0
    for issue in issues:
        _console_print('FAIL: ' + issue)
    row = _manifest_row(exe, repo, source_values, killed, pe, rc, notes)
    line_no = _append_manifest(Path(args.manifest), row) if args.manifest else None
    _console_print(json.dumps({
        'exe': row['exe'], 'size': row['size'], 'sha256': row['sha256'],
        'peSubsystem': row['peSubsystem'], 'rc': rc}))
    if line_no is not None:
        _console_print(f'manifest 行 {line_no}')
    return rc


def _run_postflight(args: argparse.Namespace) -> int:
    exe = Path(args.exe)
    repo = Path(args.repo)
    pids = processes_using_exe(exe)
    killed = terminate_pids(pids) if pids else []
    if pids:
        _console_print(f'processes using {exe}: {pids}; terminated: {killed}')
    else:
        _console_print(f'no process using {exe}')

    rc = 0
    for raw in _parse_values(args.remove_dir):
        target = Path(raw)
        if not target.is_absolute():
            target = repo / target
        if not _allowed_temp_dir(target, repo):
            _console_print(f'FAIL: refused to remove non-temp directory: {target}')
            rc = 1
            continue
        if not target.exists():
            _console_print(f'not found, nothing to remove: {target}')
            continue
        try:
            shutil.rmtree(target)
            _console_print(f'removed: {target}')
        except OSError as error:
            _console_print(f'FAIL: could not remove {target}: {error}')
            rc = 1
    return rc


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='command', required=True)
    common = argparse.ArgumentParser(add_help=False)
    common.add_argument('--repo', type=Path, default=ROOT,
                        help='repository root (default: derived from this script)')

    pre = sub.add_parser('preflight', parents=[common],
                         help='check a built GUI artifact before acceptance')
    pre.add_argument('--exe', required=True, help='built GUI executable path')
    pre.add_argument('--sources', action='append',
                     help='tracked source path; repeat or comma-separated; overrides defaults')
    pre.add_argument('--expect-pe-subsystem', type=int, default=2,
                     help='expected PE subsystem (2=GUI); 0 skips the check')
    pre.add_argument('--kill-stale', action='store_true',
                     help='terminate processes running the exact exe before checks')
    pre.add_argument('--manifest', help='append a JSONL manifest row to this file')

    post = sub.add_parser('postflight', parents=[common],
                          help='release processes and clean temp dirs')
    post.add_argument('--exe', required=True, help='built GUI executable path')
    post.add_argument('--remove-dir', action='append',
                      help='temp directory to remove; repeat or comma-separated')
    return parser


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = _build_parser()
    args = parser.parse_args(argv)
    try:
        if args.command == 'preflight':
            return _run_preflight(args)
        if args.command == 'postflight':
            return _run_postflight(args)
        parser.error('unknown command')
        return 2
    except KeyboardInterrupt:
        return 130
    except (OSError, ValueError, json.JSONDecodeError) as error:
        _console_print(f'preflight failed closed: {error}')
        return 1


if __name__ == '__main__':
    raise SystemExit(main())
