"""Native implementations for catalog gates that used to shell out to PowerShell.

Only the Python standard library and the project's existing native tools are
used. A gate returns non-zero when its required evidence cannot be produced.
"""
from __future__ import annotations

import argparse
import ast
import codecs
import datetime as dt
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import queue
import re
import shutil
import signal
import stat
import subprocess
import sys
import threading
import time
import uuid

ROOT = Path(__file__).resolve().parents[1]
REVIEWED_AUDIT_EXCEPTIONS = {}
FORBIDDEN_DEPENDENCIES = re.compile(
    r'claw-providers|claw-tui|claw-telegram|claw-channels|claw-sandbox|'
    r'reqwest v|keyring v|claw-tools feature "shell"'
)
MAX_CAPTURE_BYTES = 4 * 1024 * 1024


def _console_print(*values, sep=' ', end='\n', file=None, flush=False):
    """Write text without failing when the active terminal cannot encode it."""
    stream = sys.stdout if file is None else file
    text = sep.join(str(value) for value in values) + end
    encoding = getattr(stream, 'encoding', None) or 'utf-8'
    try:
        text = text.encode(encoding, errors='backslashreplace').decode(encoding)
    except LookupError:
        text = text.encode('utf-8', errors='backslashreplace').decode('utf-8')
    stream.write(text)
    if flush:
        stream.flush()


def load_sibling(name):
    spec = importlib.util.spec_from_file_location(name.replace('-', '_'),
                                                Path(__file__).with_name(name + '.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


_PROCESS = load_sibling('quality-process')
_EVIDENCE = load_sibling('quality-test-evidence')
_BUDGETS = load_sibling('quality-budgets')


def command(argv, *, cwd=ROOT, env=None, timeout=None, quiet=False):
    """Stream a native process while retaining at most the evidence log limit."""
    process = None
    handlers = {}
    chunks = []
    captured = 0
    truncated = False
    deadline = None if timeout is None else time.monotonic() + timeout

    def interrupt(number, frame):
        raise _PROCESS.Interrupted(number)

    try:
        actual = _PROCESS.execution_command(argv)
        if threading.current_thread() is threading.main_thread():
            for number in (signal.SIGTERM, getattr(signal, 'SIGBREAK', signal.SIGINT)):
                handlers[number] = signal.signal(number, interrupt)
        options = (dict(creationflags=subprocess.CREATE_NEW_PROCESS_GROUP)
                   if os.name == 'nt' else dict(start_new_session=True))
        process = subprocess.Popen(actual, cwd=cwd, env=env, stdout=subprocess.PIPE,
                                   stderr=subprocess.STDOUT, **options)
        output = queue.Queue(maxsize=32)

        def read_output():
            try:
                for block in iter(lambda: process.stdout.read1(8192), b''):
                    output.put(block)
            finally:
                output.put(None)

        reader = threading.Thread(target=read_output, daemon=True)
        reader.start()
        decoder = codecs.getincrementaldecoder('utf-8')(errors='replace')
        while True:
            if deadline is not None and time.monotonic() >= deadline:
                raise subprocess.TimeoutExpired(actual, timeout)
            try:
                block = output.get(timeout=0.1)
            except queue.Empty:
                continue
            if block is None:
                tail = decoder.decode(b'', final=True)
                if tail and not quiet:
                    _console_print(tail, end='', flush=True)
                break
            text = decoder.decode(block)
            if not quiet:
                _console_print(text, end='', flush=True)
            available = MAX_CAPTURE_BYTES - captured
            if available > 0:
                chunks.append(block[:available])
            captured += min(len(block), max(available, 0))
            truncated |= len(block) > available
        code = process.wait(timeout=None if deadline is None else max(0.01, deadline - time.monotonic()))
        if truncated:
            _console_print(f'\n[truncated] native command exceeded {MAX_CAPTURE_BYTES} captured bytes', flush=True)
            code = code or 1
        return code, b''.join(chunks).decode('utf-8', errors='replace')
    except (KeyboardInterrupt, _PROCESS.Interrupted):
        raise
    except subprocess.TimeoutExpired:
        _console_print(f'\ncommand timed out after {timeout} seconds', flush=True)
        return 1, b''.join(chunks).decode('utf-8', errors='replace')
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        _console_print(f"[NotRun] could not execute {argv[0]}: {error}")
        return 2, ''
    finally:
        if process is not None:
            if process.poll() is None:
                for number in handlers:
                    signal.signal(number, signal.SIG_IGN)
                _PROCESS.stop_process_tree(process)
            process.stdout.close()
        for number, handler in handlers.items():
            signal.signal(number, handler)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def dependency_boundary(profile):
    args = ['cargo', 'tree', '--locked', '-p', 'claw', '--no-default-features',
            '--features', profile, '-e', 'features,no-dev']
    code, output = command(args)
    if code:
        return code
    matches = FORBIDDEN_DEPENDENCIES.findall(output)
    if profile == 'minimal':
        matches += re.findall(r'claw-device-bridge|claw-platform', output)
    if matches:
        _console_print(f'{profile} contains a forbidden dependency or feature: {matches[0]}')
        return 1
    return 0


def rustdoc():
    env = os.environ.copy()
    env['RUSTDOCFLAGS'] = '-D warnings'
    return command(['cargo', 'doc', '--locked', '--workspace', '--no-deps'], env=env)[0]


def load_json(path):
    return json.loads(path.read_text(encoding='utf-8-sig'))


def runtime_definitions(platform):
    spec = importlib.util.spec_from_file_location('quality_plan', ROOT / 'scripts/quality-plan.py')
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module.runtime_definitions(ROOT, platform)


def runtime_batches(contracts, *, exact_libraries=True):
    """Keep named library tests separate from complete integration targets.

    ``exact_libraries=False`` projects frozen historical metadata only; runtime
    execution always uses the current default.
    """
    batches = {}
    for item in contracts:
        selector_length = 1 if item['SectionKind'] == 'unittests src/lib.rs' else 2
        prefix = tuple(item['Command'][:-selector_length])
        exact_library = bool(exact_libraries and item['SectionKind'] == 'unittests src/lib.rs'
                             and item['RequiredTests'])
        key = (prefix, exact_library)
        batch = batches.setdefault(key, {'package': item['Package'], 'command': list(prefix), 'sections': []})
        batch['sections'].append(item)
    # The former Group-Object compared serialized argv, sorting longer token
    # prefixes before their terminator. Keep that historical, locale-free order.
    # Within an unchanged package/feature prefix, run the exact library first.
    ordered = [batch for key, batch in sorted(batches.items(),
        key=lambda item: (tuple(token + '\uffff' for token in item[0][0]) + ('\uffff',),
                          not item[0][1]))]
    for batch in ordered:
        command_line = batch['command']
        sections = batch['sections']
        for item in sections:
            if item['SectionKind'] == 'unittests src/lib.rs':
                if '--lib' not in command_line:
                    command_line.append('--lib')
            elif item['SectionKind'] == 'unittests src/main.rs':
                command_line.extend(['--bin', item['SectionBin']])
            else:
                command_line.extend(['--test', item['SectionBin']])
        if all(item['SectionKind'] == 'unittests src/lib.rs' and item['RequiredTests']
               for item in sections):
            names = sorted({name for item in sections for name in item['RequiredTests']})
            command_line.extend(['--', '--exact', *names])
    return ordered


def check_runtime_batch(batch, output):
    lines = output.splitlines()
    failures = []
    for item in batch['sections']:
        proof = _EVIDENCE.test_section_evidence(lines, item['SectionKind'], item['SectionBin'],
                                             required_tests=item['RequiredTests'])
        if (not proof or proof['RunningTests'] <= 0 or proof['ExecutedTests'] <= 0 or
                proof['MissingTests']):
            failures.append(item['Name'])
    if failures:
        _console_print('Incomplete runtime target evidence: ' + ', '.join(failures))
        return False
    return True


def contract_input():
    """Bind a targeted run to HEAD, dirty bytes, untracked sources and locks."""
    def checked(*args):
        result = git(*args)
        require(result.returncode == 0, 'cannot snapshot contract inputs: git ' + ' '.join(args))
        return result.stdout

    untracked = checked('ls-files', '--others', '--exclude-standard', '-z').split(b'\0')
    paths = sorted(os.fsdecode(value) for value in untracked if value)
    return dict(head=checked('rev-parse', 'HEAD').decode('utf-8').strip(),
                dirty=checked('status', '--porcelain=v1').decode('utf-8').splitlines(),
                diffHashes=[hashlib.sha256(checked(*args)).hexdigest()
                            for args in (('diff', '--binary'), ('diff', '--cached', '--binary'))],
                untracked=[dict(Path=path, Hash=hashlib.sha256((ROOT / path).read_bytes()).hexdigest())
                           for path in paths],
                locks=[dict(Path=str(ROOT / path), Hash=hashlib.sha256((ROOT / path).read_bytes()).hexdigest())
                       for path in ('Cargo.lock', 'crates/claw-gui/package-lock.json')])


def write_receipt(path, value):
    """Publish a new receipt without replacing another run's evidence."""
    pending = path.with_name(path.name + '.pending')
    with pending.open('x', encoding='utf-8', newline='\n') as stream:
        json.dump(value, stream, ensure_ascii=False, indent=2)
        stream.write('\n')
        stream.flush()
        os.fsync(stream.fileno())
    try:
        os.link(pending, path)
    finally:
        pending.unlink()


def runtime_log_root(log_base=None):
    base = Path(os.path.abspath(log_base or ROOT / '.tmp/quality'))
    require(any(base.is_relative_to(ROOT / relative) for relative in ('.tmp', '.sisyphus/evidence')),
            'runtime evidence must be inside managed workspace output roots')
    require(_no_link_components(base), 'runtime evidence path traverses a symbolic link or reparse point')
    base.mkdir(parents=True, exist_ok=True)
    started = dt.datetime.now(dt.timezone.utc)
    run_id = 'contracts-' + started.strftime('%Y%m%d-%H%M%S') + f'{started.microsecond // 1000:03}-' + uuid.uuid4().hex
    directory = base / run_id
    directory.mkdir()
    return run_id, directory


def run_runtime(group=None, name=None, log_base=None):
    if not sys.platform.startswith('linux'):
        _console_print('[NotRun] runtime contract groups require Linux')
        return 2
    selected = runtime_definitions('windows' if os.name == 'nt' else 'nonWindows')
    if name:
        selected = [item for item in selected if item['Name'] == name]
        require(selected, f'unknown runtime contract: {name}')
    elif group and group != 'all':
        selected = [item for item in selected if item['Group'] == group]
    require(selected, f'no runtime contract targets for {group or name}')
    run_id, log_root = runtime_log_root(log_base)
    before = contract_input()
    input_path = log_root / 'input.json'
    write_receipt(input_path, before)
    input_sha = hashlib.sha256(input_path.read_bytes()).hexdigest()
    results = []
    interrupted = False
    batches = runtime_batches(selected)
    for index, batch in enumerate(batches):
        _console_print(f"Runtime batch {batch['package']}: {' '.join(batch['command'])}", flush=True)
        step = dict(Name='runtime-' + batch['package'], Stage='recovery', Category='Recovery',
                    Required=True, Command=batch['command'], TestFramework='Cargo', RequireTestExecution=True)
        row = _PROCESS.run_step(step, log_root / f"{batch['package']}-{index}.log", cwd=ROOT)
        output = Path(row['LogPath']).read_text(encoding='utf-8', errors='replace')
        proof = _EVIDENCE.test_execution_evidence('Cargo', output.splitlines(), row['ExitCode'], row['LogTruncated'])
        sections = [_EVIDENCE.test_section_evidence(output.splitlines(), item['SectionKind'], item['SectionBin'],
                                                   required_tests=item['RequiredTests']) for item in batch['sections']]
        passed = row['Status'] == 'Pass' and proof['Passed'] and check_runtime_batch(batch, output)
        counted = {section['SectionHeader']: section for section in sections if section is not None}
        fixture = None
        if row['ExitCode'] not in (None, 0, 130, 143, 149):
            code, captured = command([sys.executable, '-B', str(ROOT / 'scripts/capture-test-failure.py'),
                                      '--log', row['LogPath'], '--output', str(log_root)])
            try:
                require(code == 0, 'failed fixture capture command')
                fixture = json.loads(captured)
            except (ValueError, json.JSONDecodeError) as error:
                fixture = dict(state='Failed', reason=str(error))
        result = dict(Passed=bool(passed), ExitCode=row['ExitCode'], DurationMs=row['DurationMs'],
                      StartedUtc=row['StartedUtc'], CompletedUtc=row['CompletedUtc'],
                      RunningTests=sum(item['RunningTests'] for item in counted.values()),
                      ExecutedTests=sum(item['ExecutedTests'] for item in counted.values()),
                      Sections=sections, LogPath=row['LogPath'], LogSha256=row['LogSha256'],
                      LogTruncated=row['LogTruncated'], FailureFixture=fixture,
                      CargoObservation=row.get('CargoObservation'))
        batch_result = dict(Package=batch['package'], Targets=[item['Name'] for item in batch['sections']],
                            Command=batch['command'], Result=result)
        write_receipt(log_root / f'batch-{index:04}.json', dict(runId=run_id, scope='targeted-batch',
            group=group, name=name, batchIndex=index, inputPath=str(input_path), inputSha256=input_sha,
            inputStable=None, fullGroupCompleted=False, batch=batch_result))
        results.append(batch_result)
        if row['ExitCode'] in (130, 143, 149):
            interrupted = True
            break
    after = contract_input()
    stable = before == after
    complete = len(results) == len(batches) and not interrupted
    write_receipt(log_root / 'result.json', dict(runId=run_id, scope='targeted', group=group, name=name,
        input=before, finalInput=after, inputStable=stable, fullGroupCompleted=complete, results=results))
    _console_print(f'Targeted contract evidence: {log_root}', flush=True)
    if interrupted:
        return results[-1]['Result']['ExitCode']
    return 0 if stable and complete and all(item['Result']['Passed'] for item in results) else 1


def git(*args):
    return subprocess.run(['git', *args], cwd=ROOT, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, check=False)


def workspace_inventory(strict=False, list_untracked=False, maximum=25):
    metadata = subprocess.run(['cargo', 'metadata', '--locked', '--no-deps', '--format-version', '1'],
                              cwd=ROOT, text=True, encoding='utf-8', errors='replace',
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=False)
    if metadata.returncode:
        _console_print(metadata.stdout)
        return metadata.returncode or 1
    try:
        packages = json.loads(metadata.stdout)['packages']
    except (json.JSONDecodeError, KeyError, TypeError) as error:
        _console_print(f'cargo metadata returned invalid workspace inventory: {error}')
        return 1
    failures = []
    warnings = []
    for package in packages:
        manifest = Path(package['manifest_path']).resolve()
        try:
            manifest_relative = manifest.relative_to(ROOT).as_posix()
            package_relative = manifest.parent.relative_to(ROOT).as_posix()
            owner = manifest.parent.parent if manifest.parent.name == 'src-tauri' and (manifest.parent.parent / 'package.json').is_file() else manifest.parent
            owner_relative = owner.relative_to(ROOT).as_posix()
        except ValueError:
            failures.append(f"workspace path outside repository: {package.get('name')}")
            continue
        for relative in dict.fromkeys((manifest_relative, package_relative, owner_relative)):
            ignored = git('check-ignore', '-q', '--', relative)
            if ignored.returncode == 0:
                failures.append(f'workspace path is ignored by git: {relative}')
            elif ignored.returncode not in (1,):
                failures.append(f'git check-ignore failed for {relative}')
        tracked = git('ls-files', '--error-unmatch', '--', manifest_relative)
        if tracked.returncode:
            (failures if strict else warnings).append(f'workspace manifest is not tracked: {manifest_relative}')
        if owner_relative != '.':
            status = git('status', '--porcelain', '--untracked-files=all', '--', owner_relative)
            if status.returncode:
                failures.append(f'git status failed for workspace package: {owner_relative}')
            else:
                untracked = [line.decode('utf-8', 'replace') for line in status.stdout.splitlines()
                             if line.startswith(b'??')]
                if untracked:
                    target = failures if strict else warnings
                    target.append(f'workspace ownership root has untracked files: {owner_relative} ({len(untracked)})')
                    if list_untracked:
                        target.extend('  ' + line for line in untracked[:maximum])
                        if len(untracked) > maximum:
                            target.append(f'  ... {len(untracked) - maximum} more untracked files omitted')
    for warning in warnings:
        _console_print('WARNING: ' + warning)
    for failure in failures:
        _console_print('FAIL: ' + failure)
    if not failures:
        _console_print(f'Workspace inventory check passed for {len(packages)} packages.')
    return 1 if failures else 0


def _is_link(path):
    if path.is_symlink():
        return True
    is_junction = getattr(path, 'is_junction', None)
    if callable(is_junction) and is_junction():
        return True
    if os.name == 'nt':
        try:
            attributes = getattr(path.stat(follow_symlinks=False), 'st_file_attributes', 0)
        except FileNotFoundError:
            return False
        return bool(attributes & 0x400)  # FILE_ATTRIBUTE_REPARSE_POINT
    return False


def _no_link_components(path):
    current = Path(path.anchor)
    for part in path.parts[1:]:
        current /= part
        if _is_link(current):
            return False
    return True


def _directory_bytes(root, errors=None):
    total = 0
    pending = [root]
    reparse_point = getattr(stat, 'FILE_ATTRIBUTE_REPARSE_POINT', 0x400)

    def report(path, error):
        if errors is None:
            raise error
        errors.append((str(path), error))

    while pending:
        current = pending.pop()
        try:
            with os.scandir(current) as children:
                for child in children:
                    try:
                        metadata = child.stat(follow_symlinks=False)
                    except OSError as error:
                        report(child.path, error)
                        continue
                    if stat.S_ISLNK(metadata.st_mode) or getattr(metadata, 'st_file_attributes', 0) & reparse_point:
                        continue
                    if stat.S_ISDIR(metadata.st_mode):
                        pending.append(child.path)
                    elif stat.S_ISREG(metadata.st_mode):
                        total += metadata.st_size
        except OSError as error:
            report(current, error)
    return total


def root_hygiene():
    scopes = _BUDGETS.ROOT_HYGIENE_SCOPE_BUDGETS_MIB
    violations = []
    if not _no_link_components(ROOT):
        _console_print('[NotRun] repository path contains a reparse-point component')
        return 2
    for path in ROOT.iterdir():
        if path.is_file() and any(path.match(pattern) for pattern in
                ('clippy*.log', 'clippy_output.txt', '*_output.txt', '*_results.txt', '*_report.txt', '*.tmp')):
            violations.append(f'temporary root file: {path.name}')
        if path.is_dir() and path.name.startswith('target') and path.name != 'target':
            ignored = git('check-ignore', '-q', '--', path.name)
            if ignored.returncode != 0:
                violations.append(f'unignored build artifact directory: {path.name}')
    total = 0
    incomplete = False
    for relative, budget_mib in scopes:
        path = ROOT / relative
        if not _no_link_components(path):
            violations.append(f'managed scope traverses a symbolic link or reparse point: {relative}')
            continue
        if not path.exists():
            continue
        if _is_link(path):
            violations.append(f'managed scope is a symbolic link: {relative}')
            continue
        if not path.is_dir():
            violations.append(f'managed scope is not a directory: {relative}')
            continue
        errors = []
        try:
            amount = _directory_bytes(path, errors)
        except OSError as error:
            errors.append((str(path), error))
            amount = 0
        if errors:
            incomplete = True
            total += amount
            for failed_path, error in errors:
                try:
                    failed_relative = Path(failed_path).relative_to(ROOT).as_posix()
                except ValueError:
                    failed_relative = failed_path
                violations.append(f'unable to measure managed scope {relative} at {failed_relative}: '
                                  f'{type(error).__name__}: {error}')
            _console_print(f'{relative}: incomplete ({amount / 1048576:.2f} MiB measured before read error)')
            continue
        total += amount
        _console_print(f'{relative}: {amount / 1048576:.2f} MiB / {budget_mib} MiB')
        if amount > budget_mib * 1048576:
            violations.append(f'volume budget exceeded: {relative}')
    if incomplete:
        _console_print(f'Workspace volume guard: incomplete ({total / 1048576:.2f} MiB measured; scope unreadable)')
    else:
        budget_mib = _BUDGETS.ROOT_HYGIENE_TOTAL_BUDGET_MIB
        _console_print(f'Workspace volume guard: {total / 1048576:.2f} MiB / {budget_mib} MiB')
    if not incomplete and total > _BUDGETS.ROOT_HYGIENE_TOTAL_BUDGET_MIB * 1048576:
        violations.append('managed total volume budget exceeded')
    for violation in violations:
        _console_print('FAIL: ' + violation)
    return 1 if violations else 0


def _read(relative):
    return (ROOT / relative).read_text(encoding='utf-8')


def event_snapshot_contract(store, tauri, store_tests):
    return (re.search(r'invoke<string>\(\s*request\.inputParts\.length\s*>\s*0\s*\?\s*"start_multimodal_run"\s*:\s*"start_run"\s*,', store) is not None
            and 'commands::chat::start_run' in tauri and 'commands::chat::start_multimodal_run' in tauri
            and 'runtime-event' in store_tests and 'type: "snapshot"' in store_tests
            and 'stale or identity-mismatched' in store_tests)


def ui_ux_score():
    app = _read('crates/claw-gui/src/App.tsx')
    sidebar = _read('crates/claw-gui/src/components/sidebar/Sidebar.tsx')
    keyboard = _read('crates/claw-gui/src/hooks/useKeyboard.ts')
    store = _read('crates/claw-gui/src/store/appStore.ts')
    styles = _read('crates/claw-gui/src/styles/globals.css')
    run_center = _read('crates/claw-gui/src/components/run-center/RunCenterPanel.tsx')
    components = _read('crates/claw-gui/src/__tests__/components.test.tsx')
    store_tests = _read('crates/claw-gui/src/__tests__/store.test.ts')
    tauri = _read('crates/claw-gui/src-tauri/src/main.rs')
    gui_sources = '\n'.join(path.read_text(encoding='utf-8') for path in (ROOT / 'crates/claw-gui/src').rglob('*')
                           if path.is_file() and path.suffix in ('.ts', '.tsx', '.css'))
    checks = [
        ('skip-link-and-main-target', 10, all(re.search(pattern, app) for pattern in
            (r'href="#main-content"', r'id="main-content"', r'tabIndex=\{-1\}')), True),
        ('route-focus-transfer', 10, re.search(r'focus\(\{\s*preventScroll:\s*true\s*\}\)', app) is not None and 'activePanel' in app, True),
        ('mobile-drawer-and-desktop-sidebar', 15, all(re.search(p, sidebar) for p in
            (r'fixed inset-y-0 left-0', r'md:static', r'md:translate-x-0', r'w-\[min\(18rem,85vw\)\]')), False),
        ('navigation-labels-and-controls', 10, ('aria-label="Primary navigation"' in sidebar or 'aria-label={t("nav.primary")}' in sidebar) and 'aria-current' in sidebar and 'min-h-11' in sidebar and 'aria-controls="primary-navigation"' in app, True),
        ('escape-and-editing-guard', 10, 'e.key === "Escape"' in keyboard and 'isContentEditable' in keyboard and 'setMobileNavOpen(false)' in keyboard, False),
        ('reduced-motion-and-touch-action', 10, 'prefers-reduced-motion' in styles and re.search(r'touch-action:\s*manipulation', styles) is not None, True),
        ('nonlinear-motion-tokens', 10, all(re.search(p, styles) for p in (r'--ease-standard:\s*cubic-bezier', r'--ease-enter:\s*cubic-bezier', r'--motion-duration-base', r'\.motion-surface', r'\.motion-progress')) and 'var(--ease-enter)' in styles, False),
        ('layout-animation-discipline', 10, 'transition-all' not in gui_sources and 'transition-[width]' not in gui_sources and 'motion-progress' in gui_sources, False),
        ('projection-status-model', 10, all(s in store for s in ('"loading" | "ready" | "empty" | "error" | "unavailable"')) and ('Loading durable run state' in run_center or 't("panel.loadingDurableRuns")' in run_center) and ('Run Center is unavailable' in run_center or 't("panel.runUnavailable")' in run_center), True),
        ('event-and-snapshot-regression-tests', 10, event_snapshot_contract(store, tauri, store_tests), False),
        ('error-boundary-and-suspense', 5, '<ErrorBoundary>' in app and '<Suspense' in app, False),
        ('overflow-guardrails', 5, 'min-w-0 overflow-hidden' in app and 'overflow-y-auto' in sidebar, False),
        ('minimum-target-coverage', 5, len(re.findall(r'min-h-11|min-w-11', app + sidebar + run_center)) >= 10, False),
    ]
    total = sum(weight for _, weight, _, _ in checks)
    passed = sum(weight for _, weight, okay, _ in checks if okay)
    score = round(passed / total * 100)
    for name, weight, okay, critical in checks:
        _console_print(f"{'PASS' if okay else 'FAIL'} {name} weight={weight} critical={critical}")
    _console_print(f'UI/UX score: {score}/100 (minimum 90)')
    return 1 if score < 90 or any(critical and not okay for _, _, okay, critical in checks) else 0


def parse_npm_audit(output):
    report = json.loads(output)
    require(isinstance(report, dict) and report.get('auditReportVersion') == 2,
            'unsupported npm audit report schema')
    vulnerabilities, metadata = report.get('vulnerabilities'), report.get('metadata')
    require(isinstance(vulnerabilities, dict) and isinstance(metadata, dict),
            'npm audit report is missing vulnerabilities or metadata')
    counts = metadata.get('vulnerabilities')
    require(isinstance(counts, dict), 'npm audit metadata.vulnerabilities is missing')
    required_counts = ('info', 'low', 'moderate', 'high', 'critical', 'total')
    require(all(type(counts.get(key)) is int and counts[key] >= 0 for key in required_counts),
            'npm audit vulnerability counts are invalid')
    require(sum(counts[key] for key in required_counts[:-1]) == counts['total'],
            'npm audit vulnerability counts do not add up')
    ids, unidentified, records = set(), [], []
    ghsa = re.compile(r'GHSA-[0-9A-Z-]+', re.I)
    def resolve_via(package_name, visited):
        """Resolve npm's string ``via`` references transitively.

        npm emits advisory objects for direct findings and package-name strings
        for transitive findings. The old gate followed the latter recursively;
        keeping the traversal here prevents a transitive GHSA from being
        mistaken for an unidentified advisory.
        """
        if not package_name or package_name in visited:
            return set()
        visited.add(package_name)
        referenced = vulnerabilities.get(package_name)
        if not isinstance(referenced, dict) or not isinstance(referenced.get('via'), list):
            return set()
        resolved = set()
        for reference in referenced['via']:
            if isinstance(reference, str):
                resolved.update(resolve_via(reference, visited))
            elif isinstance(reference, dict):
                resolved.update(match.upper() for match in ghsa.findall(json.dumps(reference)))
            elif reference is not None:
                raise ValueError(f'invalid via entry: {package_name}')
        return resolved

    for package, record in vulnerabilities.items():
        require(isinstance(record, dict) and record.get('severity') in
                ('info', 'low', 'moderate', 'high', 'critical'), f'invalid vulnerability record: {package}')
        via = record.get('via')
        require(isinstance(via, list), f'invalid via list: {package}')
        found = set()
        for entry in via:
            if isinstance(entry, dict):
                found.update(match.upper() for match in ghsa.findall(json.dumps(entry)))
            elif isinstance(entry, str):
                found.update(resolve_via(entry, set()))
            else:
                raise ValueError(f'invalid via entry: {package}')
        if not found:
            unidentified.append(package)
        ids.update(found)
        records.append((package, record['severity']))
    require(not unidentified, 'npm audit vulnerabilities lack GHSA IDs: ' + ', '.join(unidentified))
    require(bool(counts['total']) == bool(records), 'npm audit vulnerability total is inconsistent')
    return counts, ids, records


def capture_gui_audit(production=False, json_path=None, quiet=False, *, root=None):
    """Retain npm's original process result for local, CI and container evidence."""
    root = ROOT if root is None else Path(root)
    npm = shutil.which('npm.cmd') if os.name == 'nt' else shutil.which('npm')
    if not npm:
        _console_print('[NotRun] npm is unavailable')
        return None
    args = [npm, '--prefix', str(root / 'crates/claw-gui'), 'audit', '--audit-level=moderate',
            '--json', '--registry=https://registry.npmjs.org']
    if production:
        args.append('--omit=dev')
    code, output = command(args, cwd=root, timeout=300, quiet=quiet)
    if json_path is not None:
        Path(json_path).write_text(output, encoding='utf-8', newline='\n')
    return code, output


def gui_audit(production=False, json_path=None, quiet=False):
    if os.environ.get('CLAW_VERIFY') == '1':
        result = load_sibling('verification-image').read_gui_audit(production, ROOT)
        if result is None:
            _console_print('[NotRun] this container has no host npm audit evidence')
            return 2
        if json_path is not None:
            Path(json_path).write_text(result[1], encoding='utf-8', newline='\n')
    else:
        result = capture_gui_audit(production, json_path, quiet)
        if result is None:
            return 2
    code, output = result
    return evaluate_gui_audit(output, production, code)


def evaluate_gui_audit(output, production=False, process_exit_code=0):
    """Use the same reviewed advisory policy for local and CI raw audit JSON."""
    code = process_exit_code
    try:
        counts, found, records = parse_npm_audit(output)
    except (ValueError, json.JSONDecodeError) as error:
        _console_print(f'npm audit evidence rejected: {error}')
        return 1
    moderate_plus = counts['moderate'] + counts['high'] + counts['critical']
    if production:
        if moderate_plus or any(level in ('moderate', 'high', 'critical') for _, level in records) or code:
            _console_print('Production npm audit found moderate-or-higher vulnerabilities or failed.')
            return 1
        return 0
    allowlist = load_json(ROOT / 'scripts/gui-audit-exceptions.json')
    require(isinstance(allowlist, list), 'GUI audit exception file must contain an array')
    reviewed = {}
    for item in allowlist:
        require(isinstance(item, dict) and re.fullmatch(r'GHSA-[0-9A-Z-]+', item.get('id', ''), re.I)
                and re.fullmatch(r'\d{4}-\d{2}-\d{2}', item.get('expires', '')),
                'invalid GUI audit exception')
        expiry = dt.date.fromisoformat(item['expires'])
        require(expiry >= dt.datetime.now(dt.timezone.utc).date(), 'GUI audit exception expired: ' + item['id'])
        require(item['id'].upper() not in reviewed, 'duplicate GUI audit exception: ' + item['id'])
        reviewed[item['id'].upper()] = item['expires']
    require(reviewed == REVIEWED_AUDIT_EXCEPTIONS,
            'GUI audit exceptions differ from the source-reviewed allowlist')
    if found != set(reviewed) or code not in (0, 1) or (code == 1 and counts['total'] == 0):
        _console_print(f'Full GUI audit advisory set differs from reviewed exceptions: found={sorted(found)} expected={sorted(reviewed)}')
        return 1
    return 0


def _yaml_entry(lines, key):
    """Read a direct mapping child in the workflow's supported YAML subset."""
    active = [line for line in lines if line.strip() and not line.lstrip().startswith('#')]
    require(active, 'workflow mapping is empty: ' + key)
    indentation = min(len(line) - len(line.lstrip()) for line in active)
    matches = [index for index, line in enumerate(active)
               if re.match(r'^' + ' ' * indentation + r'(?:' + re.escape(key) + r"|'" + re.escape(key) +
                           r"'|\"" + re.escape(key) + r'\")\s*:', line)]
    require(len(matches) == 1, 'workflow mapping must contain one direct key: ' + key)
    index = matches[0]
    value = active[index].split(':', 1)[1].strip()
    block = []
    for line in active[index + 1:]:
        if len(line) - len(line.lstrip()) <= indentation:
            break
        block.append(line)
    return value, block


def verify_release_workflow(source):
    """Do not let a similarly named job input satisfy a release trigger guard."""
    _, on = _yaml_entry(source.splitlines(), 'on')
    _, dispatch = _yaml_entry(on, 'workflow_dispatch')
    _, inputs = _yaml_entry(dispatch, 'inputs')
    _, quality = _yaml_entry(inputs, 'quality_run_id')
    value, _ = _yaml_entry(quality, 'required')
    require(re.fullmatch(r'true\s*(?:#.*)?', value) is not None,
            'workflow_dispatch.inputs.quality_run_id.required must be true')
    value, permissions = _yaml_entry(source.splitlines(), 'permissions')
    if value.startswith('{'):
        require(re.fullmatch(r'\{[^{}]*\}\s*(?:#.*)?', value), 'unsupported permissions mapping')
        permissions = [item.strip() for item in value.split('}', 1)[0][1:].split(',')]
    for key in ('contents', 'actions'):
        value, _ = _yaml_entry(permissions, key)
        require(re.fullmatch(r'read\s*(?:#.*)?', value) is not None,
                f'workflow top-level permissions.{key} must be read')


def verify_sbom_contract(source):
    """Inspect executable Python nodes; comments cannot satisfy these guards."""
    tree = ast.parse(source)
    assignments = {target.id: node.value for node in tree.body if isinstance(node, ast.Assign)
                   for target in node.targets if isinstance(target, ast.Name)}
    require(ast.literal_eval(assignments.get('TOOL_VERSIONS')) ==
            dict(cargoCyclonedx='0.5.9', cyclonedxNpm='6.0.0', cargoAbout='0.9.1'),
            'release compliance tool pins differ from reviewed versions')
    require(ast.literal_eval(assignments.get('NPM_PACKAGE')) == '@cyclonedx/cyclonedx-npm@6.0.0',
            'release compliance must invoke the pinned npm package')
    required_inputs = ast.literal_eval(assignments.get('REQUIRED_INPUTS'))
    require(set(required_inputs) >= {'Cargo.toml', 'Cargo.lock', 'crates/claw-gui/package.json',
            'crates/claw-gui/package-lock.json', 'about.toml', 'LICENSE'},
            'release compliance required inputs are incomplete')
    functions = {node.name: node for node in tree.body if isinstance(node, ast.FunctionDef)}
    for name in ('discover_inputs', 'input_summary', 'repository_snapshot', 'source_date_epoch', 'generate'):
        require(name in functions, 'release compliance function is missing: ' + name)
    generate = functions['generate']
    calls = [node for node in ast.walk(generate) if isinstance(node, ast.Call)]
    for function in ('repository_snapshot', 'input_summary', 'discover_inputs'):
        require(sum(isinstance(call.func, ast.Name) and call.func.id == function for call in calls) >= 2,
                'release compliance must snapshot before and after: ' + function)
    guards = [ast.unparse(call.args[0]) for call in calls
              if isinstance(call.func, ast.Name) and call.func.id == 'require' and call.args]
    for comparison in ('final_inputs == initial_inputs', 'final_tools == initial_tools',
                       "final_repository['clean']", "final_repository['head'] == head"):
        require(any(comparison in guard for guard in guards),
                'release compliance stability assertion is missing: ' + comparison)
    strings = {node.value for node in ast.walk(generate) if isinstance(node, ast.Constant)
               and isinstance(node.value, str)}
    require({'--offline', '--locked', '--frozen', 'nodeVersion', 'npmVersion', 'sourceDateEpoch',
             'initialRepository', 'finalRepository', 'repositoryStable', 'inputs', 'toolBinaries',
             'toolBinarySummary', 'binarySha256', 'binarySha256Final'} <= strings,
            'release compliance command or evidence fields are incomplete')
    updates = [call for call in calls if isinstance(call.func, ast.Attribute) and call.func.attr == 'update']
    require(any({keyword.arg: ast.literal_eval(keyword.value) for keyword in call.keywords
                 if isinstance(keyword.value, ast.Constant)}.get('CARGO_NET_OFFLINE') == 'true'
                and any(keyword.arg == 'SOURCE_DATE_EPOCH' for keyword in call.keywords)
                for call in updates), 'release compliance must set Cargo offline and SOURCE_DATE_EPOCH')
    discovery = functions['discover_inputs']
    discovery_strings = {node.value for node in ast.walk(discovery)
                         if isinstance(node, ast.Constant) and isinstance(node.value, str)}
    require({'workspace', 'members', '.cargo/config.toml', 'Cargo.toml'} <= discovery_strings
            and any(isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
                    and ast.unparse(node.func) == 'tomllib.load' for node in ast.walk(discovery)),
            'release compliance must discover complete workspace manifests and optional Cargo config')
    snapshot_strings = {node.value for node in ast.walk(functions['repository_snapshot'])
                        if isinstance(node, ast.Constant) and isinstance(node.value, str)}
    require({'rev-parse', 'HEAD', '--porcelain=v1', '--untracked-files=all'} <= snapshot_strings,
            'release compliance must probe clean HEAD and all untracked inputs')


def verify_release_metadata():
    """Validate release metadata without a shell-specific implementation."""
    failures = []
    try:
        cargo = load_toml(ROOT / 'Cargo.toml')
        metadata = json.loads(subprocess.check_output(
            ['cargo', 'metadata', '--locked', '--no-deps', '--format-version', '1'], cwd=ROOT,
            text=True, encoding='utf-8', errors='replace'))
    except (OSError, subprocess.CalledProcessError, json.JSONDecodeError, ValueError) as error:
        _console_print(f'release metadata preflight failed: {error}')
        return 1
    packages = metadata.get('packages', [])
    members = metadata.get('workspace_members', [])
    if len(packages) != 18 or len(members) != 18:
        failures.append(f'Rust workspace package count must be 18 (packages={len(packages)}, members={len(members)})')
    root_package = cargo.get('workspace', {}).get('package', cargo.get('package', {}))
    expected_version = str(root_package.get('version', '')).strip()
    expected_license = str(root_package.get('license', '')).strip()
    seen_versions, seen_repositories = set(), set()
    package_ids = set()
    packages_by_id = {}
    for package in packages:
        package_id = package.get('id')
        if not package_id or package_id in package_ids:
            failures.append(f"workspace package has an empty or duplicate metadata ID: {package.get('name')}")
        package_ids.add(package_id)
        packages_by_id[package_id] = package
        package_version = str(package.get('version', '')).strip()
        package_repository = str(package.get('repository', '')).strip()
        if not package_version:
            failures.append(f"{package.get('name')} version metadata is missing")
        if not expected_version or package_version != expected_version:
            failures.append(f"{package.get('name')} version differs from root workspace version")
        if not expected_license or package.get('license') != expected_license:
            failures.append(f"{package.get('name')} license differs from root workspace license")
        if not package_repository:
            failures.append(f"{package.get('name')} has no repository metadata")
        seen_versions.add(package_version)
        seen_repositories.add(package_repository)
    workspace_packages = []
    for member in members:
        if member not in packages_by_id:
            failures.append(f'workspace member is missing from cargo metadata packages: {member}')
            continue
        workspace_packages.append(packages_by_id[member])
    root_packages = [package for package in workspace_packages if package.get('name') == 'claw']
    if len(root_packages) != 1:
        failures.append(f"canonical root package 'claw' count is {len(root_packages)}; expected exactly one")
    if len(seen_versions) > 1:
        failures.append('Rust workspace package versions are not identical')
    if len(seen_repositories) > 1:
        failures.append('Rust workspace package repositories are not identical')
    gui = ROOT / 'crates/claw-gui'
    package_json = load_json(gui / 'package.json')
    package_lock = load_json(gui / 'package-lock.json')
    tauri = load_json(gui / 'src-tauri/tauri.conf.json')
    capability = load_json(gui / 'src-tauri/capabilities/default.json')
    if package_json.get('version') != expected_version:
        failures.append('GUI package version differs from root Cargo version')
    if tauri.get('version') != expected_version:
        failures.append('GUI Tauri version differs from root Cargo version')
    if package_lock.get('version') != package_json.get('version'):
        failures.append('GUI lockfile package version differs from package.json')
    lock_root = package_lock.get('packages', {}).get('', {})
    for key in ('name', 'version'):
        if lock_root.get(key) != package_json.get(key):
            failures.append(f'GUI root lock package {key} differs from package.json')
    lock_license = lock_root.get('license')
    if lock_license is not None and lock_license != package_json.get('license'):
        failures.append('GUI root lock package license differs from package.json')
    bundle = tauri.get('bundle', {})
    windows = bundle.get('windows', {})
    nsis = windows.get('nsis', {})
    webview = windows.get('webviewInstallMode', {})
    if bundle.get('targets') not in ('nsis', ['nsis']):
        failures.append("GUI Tauri bundle.targets must be exactly 'nsis'")
    if webview.get('type') != 'downloadBootstrapper':
        failures.append("GUI Windows WebView install mode must be 'downloadBootstrapper'")
    if nsis.get('installMode') != 'currentUser':
        failures.append("GUI NSIS install mode must be 'currentUser'")
    windows_capability = capability.get('windows', [])
    if windows_capability != ['main'] or capability.get('remote') is not None:
        failures.append('GUI default capability must target only the main window')
    if any('remote' in str(permission).lower() for permission in capability.get('permissions', [])):
        failures.append('GUI default capability must not grant remote permissions')
    license_path = ROOT / 'LICENSE'
    license_lines = license_path.read_text(encoding='utf-8').splitlines() if license_path.is_file() else []
    if not license_lines or license_lines[0] != 'MIT License':
        failures.append("root LICENSE first line must be exactly 'MIT License'")
    if license_lines.count('Copyright (c) 2026 fsq-claw contributors') != 1:
        failures.append('root LICENSE must contain exactly one required copyright line')
    if not (ROOT / 'about.toml').is_file():
        failures.append('cargo-about configuration is missing')
    workflow = (ROOT / '.github/workflows/release-candidate.yml').read_text(encoding='utf-8')
    try:
        verify_release_workflow(workflow)
        verify_sbom_contract(_read('scripts/generate-release-compliance.py'))
    except (ValueError, SyntaxError, TypeError) as error:
        failures.append(str(error))
    for failure in failures:
        _console_print('FAIL: ' + failure)
    return 1 if failures else 0


def load_toml(path):
    import tomllib
    with path.open('rb') as stream:
        return tomllib.load(stream)


def governance(strict=False):
    failures = []
    required = ['AGENTS.md', 'CLAUDE.md', '.github/copilot-instructions.md', 'CONTRIBUTING.md',
        'docs/DEV.md', 'docs/CLAW_RUNTIME_ARCHITECTURE.md', 'docs/QUALITY_GATES.md',
        'docs/UI_UX_SCORECARD.md', 'docs/STATUS.md', 'SECURITY.md', 'LICENSE', 'about.toml',
        '.github/workflows/release-candidate.yml', 'crates/claw-gui/src-tauri/capabilities/default.json',
        'scripts/quality-native-gates.py', 'scripts/generate-release-compliance.py']
    for relative in required:
        if not (ROOT / relative).is_file():
            failures.append('required governance file is missing: ' + relative)
    for relative in ('crates/claw-api/src/governance.rs', 'crates/claw-runtime/src/governance.rs',
                     'crates/claw-gui/src-tauri/src/commands/governance.rs'):
        if not (ROOT / relative).is_file():
            failures.append('governance implementation is missing: ' + relative)
    patterns = {
        'crates/claw-runtime/src/session.rs': [r'governance_changes'],
        'crates/claw-runtime/src/facade.rs': [r'apply_approved_model_change', r'GovernanceApprovalRequired'],
        'AGENTS.md': [r'唯一规范源'],
    }
    for relative, checks in patterns.items():
        text = (ROOT / relative).read_text(encoding='utf-8') if (ROOT / relative).is_file() else ''
        for check in checks:
            if not re.search(check, text):
                failures.append(f'governance contract missing from {relative}: {check}')
    for document in ('README.md', 'docs/DEV.md', 'docs/CLAW_RUNTIME_ARCHITECTURE.md',
                     'docs/QUALITY_GATES.md', 'docs/STATUS.md', 'SECURITY.md'):
        path = ROOT / document
        if not path.is_file():
            continue
        text = path.read_text(encoding='utf-8')
        for target in re.findall(r'\]\(([^)]+)\)', text):
            if re.match(r'^(https?://|mailto:|#)', target):
                continue
            target = target.split('#', 1)[0]
            if target and not (path.parent / target).exists():
                failures.append(f'broken canonical document link: {document} -> {target}')
    for relative in ('CLAUDE.md', '.github/copilot-instructions.md', 'CONTRIBUTING.md'):
        path = ROOT / relative
        if path.is_file() and 'AGENTS.md' not in path.read_text(encoding='utf-8'):
            failures.append(f'governance adapter does not point to AGENTS.md: {relative}')
    ignore = (ROOT / '.gitignore').read_text(encoding='utf-8')
    if re.search(r'(?m)^\.\*/\s*$', ignore) or re.search(r'(?m)^CLAUDE\.md\s*$', ignore):
        failures.append('broad ignore rule hides governed source')
    tracked_daemon = git('ls-files', '--', '.codegraph/daemon.pid')
    if tracked_daemon.returncode or tracked_daemon.stdout.strip():
        failures.append('generated CodeGraph daemon state must not be tracked')
    source_rules = [
        ('crates/claw-gui/src-tauri/src/commands/governance.rs', r'\.facade\s*\.apply_approved_model_change'),
        ('crates/claw-gui/src-tauri/src/commands/chat.rs', r'RuntimeFacade'),
    ]
    for relative, pattern in source_rules:
        path = ROOT / relative
        if path.is_file() and not re.search(pattern, path.read_text(encoding='utf-8')):
            failures.append(f'presentation boundary missing {pattern}: {relative}')
    # Keep the high-risk source guards from the canonical governance checker.
    stub_patterns = [r'implementation would go here', r'Search results for:',
                     r'GUI initialized successfully', r'uptime_seconds:\s*0',
                     r'compression_ratio:\s*1\.0', r'format!\("Search results']
    for relative in ('crates/claw-gui/src-tauri/src', 'crates/claw-gui/src',
                     'crates/claw-runtime/src', 'crates/claw-api/src'):
        base = ROOT / relative
        if not base.is_dir():
            continue
        for path in base.rglob('*'):
            if not path.is_file() or path.suffix not in ('.rs', '.ts', '.tsx'):
                continue
            if any(part in ('tests', '__tests__') for part in path.relative_to(base).parts):
                continue
            try:
                content = path.read_text(encoding='utf-8')
            except (OSError, UnicodeError):
                failures.append(f'cannot read governed source file: {path.relative_to(ROOT).as_posix()}')
                continue
            for pattern in stub_patterns:
                if re.search(pattern, content, re.I):
                    failures.append(f'production stub pattern {pattern!r} found in {path.relative_to(ROOT).as_posix()}')
    command_root = ROOT / 'crates/claw-gui/src-tauri/src/commands'
    if command_root.is_dir():
        for path in command_root.rglob('*.rs'):
            content = path.read_text(encoding='utf-8')
            production = re.split(r'^\s*#\[cfg\(test\)\]', content, maxsplit=1, flags=re.M)[0]
            if re.search(r'kernel\.dispatch(?:_confirmed)?\(', production):
                failures.append(f'GUI command bypasses GraphRunner: {path.relative_to(ROOT).as_posix()}')
    facade_path = ROOT / 'crates/claw-runtime/src/facade.rs'
    facade = facade_path.read_text(encoding='utf-8') if facade_path.is_file() else ''
    owned_fields = ('state', 'sequence', 'messages', 'pending_action', 'error',
                    'recovery_required', 'ack_required', 'ecc', 'updated_at')
    owner_functions = {'acknowledge', 'acknowledge_managed', 'acknowledge_attempt',
                       'finish_acknowledged_control', 'enter_event_recovery',
                       'persist_runtime_event', 'shutdown_control_after_grace',
                       'spawn_agent_run', 'spawn_event_worker'}
    facade_lines = facade.splitlines()
    production_end = len(facade_lines)
    for index, line in enumerate(facade_lines[:-1]):
        if re.fullmatch(r'\s*#\[cfg\(test\)\]\s*', line) and re.match(
                r'^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s', facade_lines[index + 1]):
            production_end = index
            break
    current_function = None
    for line_number, line in enumerate(facade_lines[:production_end], 1):
        function = re.match(r'^\s*(?:pub(?:\([^)]*\))?\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?fn\s+([A-Za-z0-9_]+)', line)
        if function:
            current_function = function.group(1)
        if re.search(r'&mut\s+[\w.]*\bsnapshot\b', line):
            failures.append(f'live RunSnapshot aliased through &mut at facade.rs:{line_number}')
        for field in owned_fields:
            if re.search(rf'snapshot\.{field}\s*=(?!=)|\.snapshot\.lock\(\)\.await\.{field}\s*=(?!=)', line):
                if current_function not in owner_functions:
                    failures.append(f'unowned RunSnapshot field write at facade.rs:{line_number}: {field}')
    for relative in ('crates/claw-gui/src-tauri/src', 'crates/claw-gui/src', 'crates/claw-tui/src'):
        base = ROOT / relative
        if not base.is_dir():
            continue
        for path in base.rglob('*'):
            if not path.is_file() or path.suffix not in ('.rs', '.ts', '.tsx'):
                continue
            if any(part in ('tests', '__tests__') for part in path.relative_to(base).parts):
                continue
            if (path.name in ('facade.rs', 'controller.rs', 'governance.rs') or
                    path.name in ('config.rs', 'tools.rs') and path.parent.name == 'commands'):
                continue
            if re.search(r'controller\.activate\(|\.set_model\(|\.set_agent_tool_profile\(',
                         path.read_text(encoding='utf-8')):
                failures.append(f'presentation layer contains a direct high-risk mutation: {path.relative_to(ROOT).as_posix()}')
    autonomous_patterns = (r'auto[_ -]?apply.*(prompt|model|permission|plugin|source)',
                           r'automatically.*(enable|grant|activate).*permission',
                           r'download.*(plugin|script).*execute')
    inventory = git('ls-files', '--cached', '--others', '--exclude-standard', '-z', '--', 'crates')
    if inventory.returncode:
        failures.append('cannot enumerate governed crate sources')
    else:
        matched_patterns = set()
        for relative in sorted(set(os.fsdecode(value) for value in inventory.stdout.split(b'\0') if value)):
            path = ROOT / relative
            if (path.suffix not in ('.rs', '.ts', '.tsx')
                    or any(part in ('tests', '__tests__') for part in Path(relative).parts)
                    or not path.exists()):
                continue
            try:
                content = path.read_text(encoding='utf-8')
            except (OSError, UnicodeError):
                failures.append(f'cannot read governed source file: {relative}')
                continue
            for pattern in autonomous_patterns:
                if pattern not in matched_patterns and re.search(pattern, content, re.I):
                    failures.append(f'unsafe autonomous mutation pattern {pattern!r} found in {relative}')
                    matched_patterns.add(pattern)
    if strict:
        inventory_code = workspace_inventory(strict=True, list_untracked=True, maximum=200)
        if inventory_code:
            failures.append('strict workspace inventory failed')
    metadata_result = verify_release_metadata()
    if metadata_result:
        failures.append('release metadata contract failed')
    for failure in failures:
        _console_print('FAIL: ' + failure)
    return 1 if failures else 0


def xtask_binary_fresh(candidate):
    """A cached xtask is usable only when every domain input is available and older."""
    inputs = ['Cargo.toml', 'Cargo.lock', 'xtask/Cargo.toml',
              'crates/claw-deploy-core/Cargo.toml', 'crates/claw-probe-core/Cargo.toml']
    source_dirs = ['xtask/src', 'crates/claw-deploy-core/src', 'crates/claw-probe-core/src']
    try:
        binary_time = candidate.stat().st_mtime_ns
        if not candidate.is_file():
            return False
        newest = max((ROOT / name).stat().st_mtime_ns for name in inputs)
        for relative in source_dirs:
            directory = ROOT / relative
            if not directory.is_dir():
                return False
            sources = [path for path in directory.rglob('*.rs') if path.is_file()]
            if not sources:
                return False
            newest = max(newest, *(path.stat().st_mtime_ns for path in sources))
        return binary_time >= newest
    except OSError:
        return False


def deploy_script_contracts():
    binary = os.environ.get('CLAW_XTASK_BIN')
    if binary:
        candidate = Path(binary)
        if not candidate.is_file():
            _console_print(f'[NotRun] CLAW_XTASK_BIN points to a missing file: {candidate}')
            return 2
        return command([str(candidate), 'shell-static'])[0]
    target = Path(os.environ.get('CARGO_TARGET_DIR', ROOT / 'target'))
    exe = 'xtask.exe' if os.name == 'nt' else 'xtask'
    for candidate in (target / 'release' / exe, target / 'debug' / exe):
        if xtask_binary_fresh(candidate):
            return command([str(candidate), 'shell-static'])[0]
    return command(['cargo', 'run', '--quiet', '--locked', '-p', 'xtask', '--', 'shell-static'])[0]


def run_unittests(module_names):
    return command([sys.executable, '-B', '-m', 'unittest', *module_names], timeout=300)[0]


def dispatch(gate, group=None, name=None, strict=False, list_untracked=False, maximum=25, log_base=None):
    if gate == 'minimal-dependency-boundary':
        return dependency_boundary('minimal')
    if gate == 'embedded-dependency-boundary':
        return dependency_boundary('linux-embedded')
    if gate == 'rustdoc-workspace':
        return rustdoc()
    if gate == 'workspace-inventory':
        return workspace_inventory(strict, list_untracked, maximum)
    if gate == 'root-hygiene':
        return root_hygiene()
    if gate == 'governance-contract':
        return governance(strict)
    if gate == 'release-metadata':
        return verify_release_metadata()
    if gate == 'ui-ux-score':
        return ui_ux_score()
    if gate == 'gui-audit':
        return gui_audit(False)
    if gate == 'gui-audit-production':
        return gui_audit(True)
    if gate == 'verify-image-pin':
        return command([sys.executable, '-B', str(ROOT / 'scripts/verification-image.py')])[0]
    if gate == 'deploy-script-contracts':
        return deploy_script_contracts()
    if gate == 'runtime-all-contracts':
        return run_runtime('all', log_base=log_base)
    if gate.startswith('runtime-') and gate.endswith('-contracts'):
        return run_runtime(gate[len('runtime-'):-len('-contracts')], log_base=log_base)
    if gate == 'runtime-contract':
        return run_runtime(name=name, log_base=log_base)
    if gate == 'cargo-target-reuse-contract':
        return run_unittests(['tools.embodied.tests.test_quality_target'])
    if gate == 'runtime-test-evidence-contract':
        return run_unittests(['tools.embodied.tests.test_quality_test_evidence',
                              'tools.embodied.tests.test_quality_native_gates.RuntimeContractTests'])
    if gate == 'test-execution-contract':
        return run_unittests(['tools.embodied.tests.test_quality_process',
                              'tools.embodied.tests.test_quality_test_evidence',
                              'tools.embodied.tests.test_quality_check',
                              'tools.embodied.tests.test_quality_ci',
                              'tools.embodied.tests.test_release_compliance',
                              'tools.embodied.tests.test_promote_release_candidate'])
    if gate == 'deploy-entrypoints-contract':
        return run_unittests(['tools.embodied.tests.test_quality_container',
                              'tools.embodied.tests.test_verification_image',
                              'tools.embodied.tests.test_verification_cache_migration',
                              'tools.embodied.tests.test_quality_native_gates.DeployEntrypointTests'])
    if gate == 'ui-ux-scorecard-contract':
        return run_unittests(['tools.embodied.tests.test_quality_native_gates.NativeGateTests.test_ui_scorecard_mutations'])
    raise ValueError('unsupported native quality gate: ' + gate)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--gate')
    parser.add_argument('--group', choices=('execution', 'skills', 'media', 'storage', 'all'))
    parser.add_argument('--name')
    parser.add_argument('--log-dir', type=Path)
    parser.add_argument('--StrictGitState', '--strict-git-state', action='store_true')
    parser.add_argument('--ListUntrackedFiles', '--list-untracked-files', action='store_true')
    parser.add_argument('--MaxUntrackedFiles', '--max-untracked-files', type=int, default=25)
    args = parser.parse_args(argv)
    if not 1 <= args.MaxUntrackedFiles <= 200:
        _console_print('MaxUntrackedFiles must be between 1 and 200')
        return 2
    try:
        return dispatch(args.gate or ('runtime-' + args.group + '-contracts' if args.group else 'runtime-contract'),
                        args.group, args.name, args.StrictGitState,
                        args.ListUntrackedFiles, args.MaxUntrackedFiles, args.log_dir)
    except KeyboardInterrupt:
        return 130
    except _PROCESS.Interrupted as error:
        return 128 + int(error.number)
    except (OSError, ValueError, KeyError, TypeError, json.JSONDecodeError) as error:
        _console_print(f'quality gate failed closed: {error}')
        return 1


if __name__ == '__main__':
    raise SystemExit(main())
