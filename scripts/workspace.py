"""Read-only workspace inventory, Git preflight and hardware isolation checks."""
import argparse
import csv
import importlib.util
import io
import os
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]


def git(root, *arguments, allow_failure=False):
    result = subprocess.run(['git', '-C', str(root), *arguments], capture_output=True, check=False)
    if result.returncode and not allow_failure:
        raise ValueError(f'git {arguments[0]} failed: {result.stderr.decode("utf-8", "replace")}')
    return result


def status_rows(root):
    """NUL-delimited Git paths also handle spaces, Unicode, quotes and renames."""
    parts = git(root, 'status', '--porcelain=v1', '-z', '--untracked-files=all').stdout.split(b'\0')
    rows, index = [], 0
    while index < len(parts) and parts[index]:
        value = parts[index].decode('utf-8', 'surrogateescape')
        rows.append((value[:2], value[3:]))
        index += 2 if 'R' in value[:2] or 'C' in value[:2] else 1
    return rows


def preflight(root, max_staged_bytes=10 * 1024**2, require_clean=False):
    violations = []
    rows = status_rows(root)
    ignored = git(root, 'ls-files', '-ci', '--exclude-standard', '-z').stdout
    if ignored:
        violations.append('tracked files are ignored: ' + ignored.decode('utf-8', 'replace').replace('\0', ', '))
    for arguments in (('diff', '--check'), ('diff', '--cached', '--check')):
        result = git(root, *arguments, allow_failure=True)
        if result.returncode:
            violations.append(result.stdout.decode('utf-8', 'replace'))
    staged = git(root, 'diff', '--cached', '--name-only', '--diff-filter=ACMR', '-z').stdout
    generated = re.compile(r'(^|/)(\.tmp|target[^/]*|node_modules|logs|memory|output|onnxruntime|\.claw|\.sisyphus/evidence)(/|$)')
    secret = re.compile(r'(^|/)(\.env(\..*)?|.*(secret|credential|token|apikey|api[_-]?key).*)$|\.(pem|p12|pfx|key)$', re.I)
    for raw in filter(None, staged.split(b'\0')):
        path = raw.decode('utf-8', 'surrogateescape')
        if generated.search(path):
            violations.append('generated/runtime path staged: ' + path)
        if secret.search(path):
            violations.append('possible secret path staged: ' + path)
        result = git(root, 'cat-file', '-s', ':' + path)
        size = int(result.stdout.strip())
        if size > max_staged_bytes:
            violations.append(f'staged file exceeds {max_staged_bytes} bytes: {path} ({size})')
    if require_clean and rows:
        violations.append('working tree is not clean')
    print(f'Git preflight: {root}; changed={len(rows)}; staged={sum(s[0] not in " ?" for s, _ in rows)}; '
          f'unstaged={sum(s[1] not in " ?" for s, _ in rows)}; untracked={sum(s == "??" for s, _ in rows)}')
    for message in violations:
        print('FAIL:', message)
    print('Git preflight:', 'FAILED' if violations else 'PASSED')
    return 1 if violations else 0


def classify(path):
    if re.search(r'(^|/)(target|node_modules|\.fastembed_cache|\.playwright-cli|\.omo|\.tmp|\.cache)(/|$)', path):
        kind = 'generated-or-temporary'
    elif re.search(r'(^|/)gen/schemas/|\.lock$|Cargo\.lock$|package-lock\.json$', path):
        kind = 'generated-or-locked'
    elif Path(path).suffix in ('.rs', '.ts', '.tsx', '.js', '.jsx', '.toml', '.py', '.css', '.html', '.json', '.yml', '.yaml'):
        kind = 'handwritten-source-or-config'
    elif Path(path).suffix in ('.md', '.mdc'):
        kind = 'documentation-or-policy'
    else:
        kind = 'other'
    if re.match(r'^(AGENTS\.md|CLAUDE\.md|CONTRIBUTING\.md|\.github/|\.cursor/|\.gitattributes|\.gitignore|scripts/)', path):
        batch = 'governance'
    elif re.match(r'^crates/(claw-runtime|claw-api|claw-memory|claw-tools|claw-device-bridge)/', path):
        batch = 'runtime'
    elif path.startswith('crates/claw-gui/'):
        batch = 'gui'
    elif re.match(r'^(docs/|README\.md|SECURITY\.md|deny\.toml|Cargo\.lock|.*package-lock\.json|.*schema)', path):
        batch = 'evidence'
    else:
        batch = 'review'
    decision = ('ignore-or-regenerate' if kind == 'generated-or-temporary' else
                'retain-and-adopt' if batch in ('runtime', 'gui') else
                'retain-or-archive-after-reference-check' if kind == 'documentation-or-policy' else 'review-before-adoption')
    return batch, kind, decision


def inventory(root):
    rows = []
    for status, path in status_rows(root):
        batch, kind, decision = classify(path)
        rows.append(dict(path=path, status='untracked' if status == '??' else f'staged={status[0]};unstaged={status[1]}',
                         batch=batch, classification=kind, decision=decision,
                         reference_check='inspect callers with CodeGraph before archive or removal'))
    stream = io.StringIO(newline='')
    writer = csv.DictWriter(stream, fieldnames=('path', 'status', 'batch', 'classification', 'decision', 'reference_check'))
    writer.writeheader()
    writer.writerows(sorted(rows, key=lambda row: (row['batch'], row['path'])))
    return stream.getvalue()


def hardware_isolation(root):
    scopes = [Path(root) / name for name in ('crates', 'src', 'tools', 'tests', 'scripts') if (Path(root) / name).is_dir()]
    if not scopes:
        raise ValueError('no hardware-isolation scopes exist')
    vendors = '|'.join(('ra' + 'dxa', r'ro' + r'ck\s*pi', r'rasp' + r'berry\s*pi', 'jet' + 'son', r'ban' + r'ana\s*pi'))
    rules = [re.compile(pattern, re.I) for pattern in (rf'\b({vendors})\b', r'\b(rk3[0-9]{3}|bcm27[0-9]{2}|rk35[0-9]{2})\b',
                                                         r'zero\s*3\s*w', '/opt/' + 'fsq' + '-claw')]
    extensions = {'.rs', '.sh', '.py', '.toml', '.yml', '.yaml', '.json', '.ts', '.tsx', '.js', '.service', '.slice', '.cmd', '.bat'}
    skipped = {'target', 'node_modules', 'dist', 'bin', 'obj', '.git', '.tmp', '.sisyphus'}
    failures, scanned = [], 0
    for scope in scopes:
        for directory, dirs, files in os.walk(scope, followlinks=False):
            dirs[:] = [name for name in dirs if name not in skipped and not linked(Path(directory) / name)]
            for name in files:
                path = Path(directory) / name
                if path.suffix.lower() not in extensions or linked(path):
                    continue
                scanned += 1
                for number, line in enumerate(path.read_text(encoding='utf-8-sig').splitlines(), 1):
                    if any(rule.search(line) for rule in rules):
                        failures.append(f'{path.relative_to(root).as_posix()}:{number}: {line.strip()[:160]}')
    print(f'isolation check: scanned {scanned} files')
    for failure in failures:
        print(failure)
    return 1 if failures else 0


def linked(path):
    return path.is_symlink() or bool(getattr(path.lstat(), 'st_file_attributes', 0) & 0x400)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=('preflight', 'inventory', 'hardware-isolation'))
    parser.add_argument('--root', type=Path, default=ROOT)
    parser.add_argument('--max-staged-bytes', type=int, default=10 * 1024**2)
    parser.add_argument('--require-clean', action='store_true')
    parser.add_argument('--output', type=Path)
    args = parser.parse_args(argv)
    if not 1 <= args.max_staged_bytes <= 107374182400:
        parser.error('max-staged-bytes must be between 1 and 107374182400')
    root = args.root.resolve(strict=True)
    if args.action == 'preflight':
        return preflight(root, args.max_staged_bytes, args.require_clean)
    if args.action == 'hardware-isolation':
        return hardware_isolation(root)
    text = inventory(root)
    if args.output:
        # Reuse managed-path validation rather than permitting arbitrary writes.
        spec = importlib.util.spec_from_file_location('mainline_workflow', ROOT / 'scripts/mainline-workflow.py')
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        output = module.checked_path(root, args.output)
        if not any(output.is_relative_to(root / name) for name in ('.tmp', '.sisyphus/evidence')):
            raise ValueError('inventory output must be in .tmp or .sisyphus/evidence')
        output.parent.mkdir(parents=True, exist_ok=True)
        with output.open('x', encoding='utf-8', newline='') as stream:
            stream.write(text)
    else:
        print(text, end='')
    return 0


if __name__ == '__main__':
    try:
        raise SystemExit(main())
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(error, file=sys.stderr)
        raise SystemExit(1)
