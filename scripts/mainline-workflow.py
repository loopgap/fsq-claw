"""Collect mainline receipts once; publish the ledger and its two generated views.

This coordinates independent evidence, never grants full-gate verification.
The existing bounded runner remains the only execution/cache authority.
"""
from __future__ import annotations

import argparse
import contextlib
import copy
import datetime as dt
import hashlib
import io
import json
import os
from pathlib import Path
import re
import runpy
import subprocess
import sys
import time
import uuid
from functools import cache

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_BOARD = '.sisyphus/evidence/mainline-20261130-session/space-management-r3/board.json'
BASELINE_SEED = '.sisyphus/evidence/required-gates-20261207-v2/required-coverage.json'
OWNER = 'scripts/mainline-workflow.py:v1'


@cache
def _quality_module():
    """Share the coordinator's gated-input/lock/pin derivation without starting a gate."""
    return runpy.run_path(str(ROOT / 'scripts/quality-check.py'))


def _current_bound_triple(root):
    """Current gated fingerprint + Cargo.lock hash + image/toolchain pin for the bound comparison."""
    qc = _quality_module()
    gated = qc['gated_snapshot'](root)
    lock_path = Path(root) / 'Cargo.lock'
    lock_hash = qc['sha'](lock_path) if lock_path.is_file() else None
    pin = qc['toolchain_pin']({'embodiedPython': qc['LOCAL_PYTHON_VERSION']})
    return dict(gatedFingerprint=gated['gatedFingerprint'], lockfileHash=lock_hash,
                imageToolchainPin=pin, gatedInputs=gated['gatedInputs'])


def _coverage_triple(coverage):
    return dict(gatedFingerprint=coverage.get('gatedFingerprint'),
                lockfileHash=coverage.get('cargoLockSha256'),
                imageToolchainPin=coverage.get('imageToolchainPin'))
RUNNER_WATCHDOG_SECONDS = 1800
RUNNER_INTERRUPT_GRACE_SECONDS = 120
RUNNER_FINALIZE_SECONDS = 120
RUNNER_KILL_SECONDS = 10
RECEIPT_SOURCE_FILES = (
    'scripts/quality-check.py', 'scripts/quality-process.py', 'scripts/quality-target.py',
    'scripts/quality-container.py', 'scripts/quality-test-evidence.py', 'scripts/quality-verdict.py',
    'scripts/quality-native-gates.py', 'scripts/quality-ci.py',
    'scripts/runtime-contracts.json', 'scripts/quality-gates.json', 'scripts/quality-plan.py',
    'scripts/mainline-required-progress.py', 'scripts/mainline-workflow.py', 'scripts/mainline-run.py',
    'scripts/mainline-test-evidence.py', 'scripts/verification-cache-artifacts.py',
    'scripts/verification-cache.py', 'scripts/verification-image.py',
    'tests/test_mainline_required_progress.py', 'tests/test_mainline_workflow.py',
    'tests/test_mainline_run.py', 'tests/test_mainline_cache_artifacts.py',
    'tools/embodied/tests/test_mainline_automation.py',
    'tools/embodied/tests/test_quality_test_evidence.py',
)
EXECUTION_ROWS = frozenset({
    '完整 required 门与跨平台资格',
    'Rust workspace、runtime robot、headless 与 profile 验收',
    '测试框架、文档事实、源码归属与证据闭环',
})


def encoded(value):
    return (json.dumps(value, ensure_ascii=False, sort_keys=True, indent=2) + '\n').encode('utf-8')


def digest(value):
    return hashlib.sha256(value).hexdigest()


def read(path):
    return json.loads(path.read_bytes())


def file_hash(path):
    return digest(path.read_bytes()) if path.is_file() else None


def checked_path(root, value):
    root = root.resolve()
    path = Path(value)
    path = path if path.is_absolute() else root / path
    path = Path(os.path.abspath(path))
    path.relative_to(root)
    for parent in (path, *path.parents):
        if parent == root:
            break
        if parent.exists() or parent.is_symlink():
            info = parent.lstat()
            if parent.is_symlink() or getattr(info, 'st_file_attributes', 0) & 0x400:
                raise ValueError(f'Linked workflow path: {parent}')
    path.resolve().relative_to(root)
    return path


def relative(root, path):
    return path.relative_to(root).as_posix()


def is_execution_row(row):
    """Only these three board rows receive generated execution summaries."""
    return row.get('name') in EXECUTION_ROWS


def validate_execution_plan(runner, root, plan):
    """Reject registrations that the bounded Docker runner cannot consume.

    Registration is the last safe point before a new evidence directory and
    board snapshot are created.  Keep this structural check here even though
    ``mainline-run.py`` performs the actual argv substitutions: a plan-only
    placeholder must never become an executable registration.
    """
    try:
        argv = runner['execution_argv'](root, root / '.tmp', 'registration-plan-check', plan,
            dict(command=['quality-plan-validation'], extraMounts=[], extraEnvironment=[]),
            '0' * 32, new_baseline=True)
    except (AttributeError, KeyError, ValueError, IndexError, TypeError) as error:
        raise ValueError('registration plan cannot be consumed by the bounded mainline runner') from error
    if argv[-1] != 'quality-plan-validation':
        raise ValueError('registration plan command separator was not replaced by the runner')
    return argv


def atomic_write(path, payload):
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(path.name + '.' + uuid.uuid4().hex + '.pending')
    try:
        with temporary.open('xb') as stream:
            stream.write(payload)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, path)
    finally:
        temporary.unlink(missing_ok=True)


@contextlib.contextmanager
def workflow_lock(root):
    work = checked_path(root, '.tmp/mainline-workflow')
    work.mkdir(parents=True, exist_ok=True)
    with (work / 'writer.lock').open('a+b') as stream:
        stream.seek(0, 2)
        if stream.tell() == 0:
            stream.write(b'\0')
            stream.flush()
        stream.seek(0)
        if os.name == 'nt':
            import msvcrt
            msvcrt.locking(stream.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
        try:
            yield work
        finally:
            stream.seek(0)
            if os.name == 'nt':
                msvcrt.locking(stream.fileno(), msvcrt.LK_UNLCK, 1)
            else:
                fcntl.flock(stream, fcntl.LOCK_UN)


def quality_report_path(root, selection):
    path = checked_path(root, selection['path'])
    if not selection.get('sha256') or file_hash(path) != selection['sha256']:
        raise ValueError('Quality report hash changed; select a new report path or register a new batch')
    return path


def configuration(root, board_path, board, evidence_dir=None, baseline=None, quality_report=None):
    active = board['activeBatch']
    config = dict(active.get('workflow', {}).get('config', {}))
    coverage_path = checked_path(root, baseline or config.get('baseline') or active['requiredCoverage'])
    coverage = read(coverage_path)
    if 'baselineCoveragePath' in coverage:
        expected = coverage['baselineCoverageSha256']
        coverage_path = checked_path(root, coverage['baselineCoveragePath'])
        if file_hash(coverage_path) != expected:
            raise ValueError('Baseline coverage hash changed')
    expected = config.get('baselineSha256')
    if expected and file_hash(coverage_path) != expected:
        raise ValueError('Configured baseline coverage hash changed')
    result = dict(evidenceDir=relative(root, checked_path(root, evidence_dir or config.get('evidenceDir') or
                '.sisyphus/evidence/' + active['taskId'])), baseline=relative(root, coverage_path),
        baselineSha256=file_hash(coverage_path), view=active['renderedView'],
        current=relative(root, checked_path(root, config.get('current') or board_path.parent.parent / 'CURRENT.md')))
    selected = config.get('qualityReport')
    if quality_report is not None:
        path = checked_path(root, quality_report)
        if selected is None or path != checked_path(root, selected['path']):
            selected = dict(path=relative(root, path), sha256=file_hash(path))
    if selected is not None:
        quality_report_path(root, selected)
        result['qualityReport'] = selected
    return result


def current_head(root):
    return subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=root, text=True).strip()


def head_state(root, board, config, require_match=False, current=None):
    coverage = read(checked_path(root, config['baseline']))
    baseline_head = coverage['head']
    current = current_head(root) if current is None else current
    # HEAD is metadata only: a HEAD advance does not by itself invalidate bound evidence.
    matches = current == baseline_head
    current_triple = _current_bound_triple(root)
    bound_triple = _coverage_triple(coverage)
    triple_matches = (
        isinstance(bound_triple['gatedFingerprint'], str) and
        bound_triple['gatedFingerprint'] == current_triple['gatedFingerprint'] and
        bound_triple['lockfileHash'] == current_triple['lockfileHash'] and
        bound_triple['imageToolchainPin'] == current_triple['imageToolchainPin'])
    carry_receipt = None
    if triple_matches:
        reason = None
        if not matches:
            # HEAD advanced while the gated triple is unchanged: natural carry-forward.
            carry_receipt = dict(baselineHead=baseline_head, currentHead=current,
                                 note='HEAD advanced; gated fingerprint, lockfile hash and toolchain pin unchanged; evidence carried forward.')
    else:
        reason = ('Bound gated inputs, lockfile hash or image/toolchain pin differ from the current tree; '
                  're-run the full gate before run/sync; historical evidence is unchanged.')
    if require_match and not triple_matches:
        raise ValueError(reason)
    return dict(currentHead=current, baselineHead=baseline_head, headMatches=matches,
                canSync=triple_matches, syncBlockedReason=reason, tripleMatches=triple_matches,
                carryForward=carry_receipt, boundTriple=bound_triple, currentTriple=current_triple)


def receipt_inventory(root, config, source_hashes=None):
    directory = checked_path(root, config['evidenceDir'])
    patterns = ('*-result.json', '*.process.json', '*-contract.json', '*-test-evidence.json',
                '*-proof-failure.json', '*-source-*.json', '*-supervisor.json')
    files = {path for pattern in patterns for path in directory.glob(pattern)}
    dependencies = {config['baseline'], 'Cargo.lock', *RECEIPT_SOURCE_FILES}
    if config.get('qualityReport') is not None:
        dependencies.add(relative(root, quality_report_path(root, config['qualityReport'])))
    coverage = read(checked_path(root, config['baseline']))
    references = [coverage[name] for name in ('sourceSnapshot', 'seed', 'history')]
    references.extend(coverage['executionEnvironment'].values())
    dependencies.update(item['path'] for item in references)
    # Bound dependency set is the gated-input manifest; the full-tree snapshot remains an audit reference.
    for item in coverage.get('gatedInputs', []):
        dependencies.add(item['path'] if isinstance(item, dict) else item)
    files.update(checked_path(root, name) for name in dependencies)
    inventory = {}
    for path in sorted(files):
        path = checked_path(root, path)
        name = relative(root, path)
        inventory[name] = source_hashes[name] if source_hashes is not None and name in source_hashes else file_hash(path)
    return inventory


def failure_summary(rows, failed_batches, failed_tests):
    def batch_key(item):
        source = item.get('source') or item.get('log')
        if source:
            normalized = str(source).replace('\\', '/').removeprefix('/repo/')
            return ('source', normalized)
        return ('command', item['index'], tuple(item['command']))

    batches = {batch_key(item) for item in failed_batches}
    return dict(requiredFailRows=sum(bool(row['required'] and row['status'] == 'Fail') for row in rows),
        failedBatchCount=len(batches), failedTestEvents=len(failed_tests))


def validate_mapping(root, board, allowed_missing=()):
    active = board['activeBatch']
    todo = checked_path(root, board['sourceTodo'])
    if file_hash(todo) != active['sourceTodoSha256']:
        raise ValueError('TODO source hash changed')
    lines = todo.read_text(encoding='utf-8-sig').splitlines()
    requirements, rows = active['requirements'], active['rows']
    names = {row['name'] for row in rows}
    unchecked = {i for i, line in enumerate(lines, 1) if re.match(r'^\s*(?:- |\d+\. )\[ \]', line)}
    if len(names) != len(rows) or len(requirements) != len(unchecked) or {r['line'] for r in requirements} != unchecked:
        raise ValueError('Requirement coverage changed')
    for item in requirements:
        if (lines[item['line'] - 1] != item['text'] or digest(item['text'].encode()) != item['sha256'] or
                not item['boardRows'] or not set(item['boardRows']) <= names):
            raise ValueError('Requirement text or ownership changed')
    for row in rows:
        inverse = sorted(item['line'] for item in requirements if row['name'] in item['boardRows'])
        if sorted(row['sourceLines']) != inverse or row['sourceRequirementCount'] != len(inverse):
            raise ValueError('Requirement inverse mapping changed')
        if not set(row.get('dependsOnRows', [])) <= names:
            raise ValueError('Unknown row dependency')
        for value in row['evidence']:
            if not checked_path(root, value).is_file() and value not in allowed_missing:
                raise ValueError(f'Missing row evidence: {value}')


def collect(root, config, destination):
    module = runpy.run_path(str(root / 'scripts/mainline-required-progress.py'))
    argv = ['--evidence-dir', str(root / config['evidenceDir']),
        '--baseline', str(root / config['baseline']), '--baseline-sha256', config['baselineSha256'],
        '--output', str(destination)]
    if config.get('qualityReport') is not None:
        argv += ['--quality-report', str(quality_report_path(root, config['qualityReport']))]
    with contextlib.redirect_stdout(io.StringIO()):
        result = module['main'](argv)
    return result if isinstance(result, dict) else read(destination)


def summarize(root, progress):
    rows = progress['rows']
    failures = [row['name'] for row in rows if row['required'] and row['status'] == 'Fail']
    unverified = [row['name'] for row in rows if row['required'] and row['status'] == 'Unverified']
    stopped = {}
    for row in rows:
        execution = row.get('execution') or {}
        if (row['status'] == 'Fail' and execution.get('failureClass') == 'ExecutionInfrastructureStopped'
                and execution.get('stopReason') and execution.get('evidence')):
            source = execution['evidence'].replace('\\', '/')
            stopped[source] = dict(gate=row['name'], evidence=source, stopReason=execution['stopReason'],
                exitCode=execution.get('exitCode'), requiredRows=[])
    for row in rows:
        execution = row.get('execution') or {}
        source = (execution.get('sourceExecution') or execution.get('evidence') or '').replace('\\', '/')
        if row['required'] and row['status'] == 'Fail' and source in stopped:
            stopped[source]['requiredRows'].append(row['name'])
    infrastructure_stops = [item for item in stopped.values() if item['requiredRows']]
    pending = list(progress.get('unfinishedReceipts', []))
    runtime = next((row for row in rows if row['name'] == 'runtime-all-contracts'), {})
    execution = runtime.get('execution') or {}
    failed_tests, failed_batches, warnings, raw_executions, parsed_executions = [], [], [], 0, 0
    report_name = execution.get('wrapperReport')
    if report_name:
        report_path = checked_path(root, report_name)
        expected = progress['verifiedNewEvidenceSha256'].get(relative(root, report_path))
        if not expected or file_hash(report_path) != expected:
            raise ValueError('Unbound runtime wrapper report')
        for index, batch in enumerate(read(report_path)['results']):
            result = batch['Result']
            log = checked_path(root, result['LogPath'].removeprefix('/repo/'))
            if file_hash(log) != result['LogSha256']:
                raise ValueError('Runtime log hash changed')
            text = log.read_text(encoding='utf-8')
            tests = re.findall(r'^test (.+?) \.\.\. FAILED$', text, re.M)
            failed_tests.extend(tests)
            if not result['Passed'] or result['ExitCode'] != 0:
                failed_batches.append(dict(index=index, package=batch['Package'], contracts=batch['Targets'],
                    command=batch['Command'], tests=tests, log=result['LogPath']))
            raw_executions += sum(int(a) + int(b) for a, b in re.findall(
                r'^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed;', text, re.M))
            parsed_executions += result['ExecutedTests']
            for section in result.get('Sections', []):
                if section and section['RunningTests'] > 0 and section['ExecutedTests'] == 0:
                    warnings.append('Missing section summary: ' + section['SectionHeader'])
    if report_name and raw_executions != parsed_executions:
        warnings.append(f'Raw parent summaries={raw_executions}; wrapper evidence={parsed_executions}; retain original verdict.')
    direct_logs = set()
    for row in rows:
        execution = row.get('execution') or {}
        direct = execution.get('directCargoProof')
        if row['status'] != 'Fail' or execution.get('sourceGate') or not direct:
            continue
        report = checked_path(root, direct['report'])
        expected = progress['verifiedNewEvidenceSha256'].get(relative(root, report))
        if not expected or expected != direct['reportSha256'] or file_hash(report) != expected:
            raise ValueError('Direct Cargo proof is not hash-bound')
        proof = read(report)
        if proof != direct['testEvidence']:
            raise ValueError('Direct Cargo proof content differs from collected evidence')
        log = checked_path(root, proof['logPath'].removeprefix('/repo/'))
        expected = progress['verifiedNewEvidenceSha256'].get(relative(root, log))
        if (log != checked_path(root, execution['stdout']) or not expected or
                expected != proof['logSha256'] or file_hash(log) != expected):
            raise ValueError('Direct Cargo log is not the hash-bound execution stdout')
        if log in direct_logs:
            continue
        direct_logs.add(log)
        tests = re.findall(r'^test (.+?) \.\.\. FAILED$', log.read_text(encoding='utf-8'), re.M)
        failed_tests.extend(tests)
        failed_batches.append(dict(index=None, package=None, contracts=[row['name']],
            command=execution['actualCommand'], tests=tests, log=relative(root, log)))
    unique_failed_tests = sorted(set(failed_tests))
    rollup = failure_summary(rows, failed_batches, failed_tests)
    return dict(required=progress['counts']['requiredRows'], **rollup,
        failedRows=failures, failedBatches=failed_batches, failedTests=unique_failed_tests,
        unverifiedRows=unverified, unverifiedCount=len(unverified),
        infrastructureStops=infrastructure_stops, infrastructureStopCount=len(infrastructure_stops),
        notRun=[row['name'] for row in rows if row['required'] and row['status'] == 'NotRun'],
        pending=pending, runtimeStatus=runtime.get('status', 'NotRun'), rawExecutions=raw_executions,
        wrapperExecutions=parsed_executions, evidenceWarnings=warnings, certification='UNVERIFIED')


def render(root, board, board_path, config):
    active, revision = board['activeBatch'], board['revision']
    def link(source, value):
        return '[' + Path(value).name + '](' + os.path.relpath(root / value, source.parent).replace('\\', '/') + ')'
    def clean(value):
        return str(value).replace('|', '\\|').replace('\n', ' ')
    view = root / config['view']
    header = f'revision **{revision}**；HEAD `{board["head"]}`；整体 **UNVERIFIED**。'
    lines = ['# 主线任务看板', '', header, '', '状态源：' + link(view, relative(root, board_path)) +
        '。本页由 mainline-workflow.py 生成；原需求逐字映射保留。', '', active['validationSummary'], '',
        '| 工作项 | 状态 / 负责人 | 依赖与验收 | 当前证据范围 |', '| --- | --- | --- | --- |']
    for row in active['rows']:
        refs = ' '.join(link(view, value) for value in row['evidence'][:2])
        lines.append('| ' + ' | '.join(map(clean, (row['name'], row['status'] + ' / ' + row['owner'],
            '依赖：' + '；'.join(row['dependencies']) + '。验收：' + '；'.join(row['acceptance']), row['currentScope']))) + ' ' + refs + ' |')
    lines.extend(['', active['nextSequence'], '', '同一输入、干净树、全部 required 与适用原生/人工证据齐全才具备完整验收资格。', ''])
    current = root / config['current']
    current_text = '\n'.join(['# 当前主线阶段状态', '', header, '', active['validationSummary'], '',
        active['nextSequence'], '', '任务看板：' + link(current, config['view']),
        '独立 required 收据：' + link(current, active['requiredCoverage']),
        '前次 CURRENT 历史：' + link(current, active['workflow']['currentHistory']), ''])
    return ('\n'.join(lines).encode('utf-8'), current_text.encode('utf-8'))


def clean_stages(root, work, apply=False):
    pending = read(work / 'pending.json')['stage'] if (work / 'pending.json').exists() else None
    eligible = []
    for stage in sorted(work.glob('stage-*')):
        checked_path(root, stage)
        marker = checked_path(root, stage / 'owner.json')
        if relative(root, stage) == pending or not marker.is_file():
            continue
        owner = read(marker)
        if owner.get('owner') != OWNER or owner.get('terminal') is not True:
            continue
        files = owner['files']
        if set(path.name for path in stage.iterdir()) != set(files) | {'owner.json'}:
            raise ValueError(f'Unknown files in owned stage: {stage}')
        for name, expected in files.items():
            if Path(name).name != name or file_hash(checked_path(root, stage / name)) != expected:
                raise ValueError(f'Owned stage changed: {stage / name}')
        eligible.append(relative(root, stage))
        if apply:
            for name in files:
                (stage / name).unlink()
            (stage / 'owner.json').unlink()
            stage.rmdir()
    return eligible


def recover(root, work):
    pending_path = work / 'pending.json'
    if not pending_path.exists():
        return False
    transaction = read(pending_path)
    stage = checked_path(root, transaction['stage'])
    if stage.parent != work or not stage.name.startswith('stage-'):
        raise ValueError('Foreign publication stage')
    marker = checked_path(root, stage / 'owner.json')
    owner = read(marker)
    expected_files = {item['candidate']: item['new'] for item in transaction['files']}
    if (owner.get('owner') != OWNER or not isinstance(owner.get('terminal'), bool) or
            owner.get('files') != expected_files or set(p.name for p in stage.iterdir()) != set(expected_files) | {'owner.json'} or
            transaction['files'][-1]['target'] != transaction['board']):
        raise ValueError('Publication transaction is not bound to its owned stage and board commit point')
    staged_board_path = checked_path(root, stage / transaction['files'][-1]['candidate'])
    staged_board = read(staged_board_path)
    staged_active = staged_board['activeBatch']
    staged_config = staged_active['workflow']['config']
    history_target = staged_active['workflow']['currentHistory']
    snapshot_target = staged_active['requiredCoverage']
    allowed = {transaction['board'], staged_config['view'], staged_config['current']}
    history_entries = [item for item in transaction['files'] if item['target'] == history_target]
    if history_entries and (len(history_entries) != 1 or history_entries[0]['old'] is not None):
        raise ValueError('Publication history is not a first-write candidate')
    if history_entries or not checked_path(root, history_target).exists():
        allowed.add(history_target)
    for item in transaction['files']:
        target, candidate = checked_path(root, item['target']), checked_path(root, stage / item['candidate'])
        if candidate.parent != stage or file_hash(candidate) != item['new']:
            raise ValueError('Publication candidate changed')
        target_name = relative(root, target)
        is_snapshot = target_name == snapshot_target and (
            target.parent == checked_path(root, staged_config['evidenceDir']) / 'progress'
            and target.stem == item['new'] and target.suffix == '.json')
        if target_name not in allowed and not is_snapshot:
            raise ValueError(f'Publication target is outside the workflow outputs: {target_name}')
        if is_snapshot:
            allowed.add(target_name)
        if file_hash(target) not in (item['old'], item['new']):
            raise ValueError(f'Concurrent edit preserved: {target}')
        if owner['terminal'] and file_hash(target) != item['new']:
            raise ValueError('Terminal publication has an unfinished output')
    if {item['target'] for item in transaction['files']} != allowed:
        raise ValueError('Publication transaction is missing a bound output')
    for item in transaction['files']:
        target, candidate = checked_path(root, item['target']), stage / item['candidate']
        if file_hash(target) != item['new']:
            atomic_write(target, candidate.read_bytes())
    owner['terminal'] = True
    atomic_write(stage / 'owner.json', encoded(owner))
    pending_path.unlink()
    clean_stages(root, work, apply=True)
    return True


def sync(root, board_path, work, evidence_dir=None, baseline=None, collector=collect,
         registered_board=None, expected_board_sha=None, quality_report=None):
    # Finish an already bound historical publication before considering new evidence.
    recover(root, work)
    board_bytes = board_path.read_bytes()
    if expected_board_sha is not None and digest(board_bytes) != expected_board_sha:
        raise ValueError('Concurrent edit preserved: registration board changed')
    board = copy.deepcopy(registered_board) if registered_board is not None else json.loads(board_bytes)
    config = configuration(root, board_path, board, evidence_dir, baseline, quality_report)
    head = head_state(root, board, config, require_match=True)
    validate_mapping(root, board)
    publication_before = {board_path: digest(board_bytes)}
    for name in ('view', 'current'):
        target = checked_path(root, config[name])
        publication_before[target] = file_hash(target)
    inventory = receipt_inventory(root, config)
    previous = board['activeBatch'].get('workflow', {})
    stage = work / ('stage-' + uuid.uuid4().hex)
    stage.mkdir()
    owner = dict(owner=OWNER, terminal=False, files={})
    atomic_write(stage / 'owner.json', encoded(owner))
    try:
        mapper_output = stage / 'mapper-output.json'
        progress = collector(root, config, mapper_output)
        mapper_output.unlink(missing_ok=True)
        progress.pop('createdUtc', None)
        payload = encoded(progress)
        fingerprint = digest(payload)
        summary = summarize(root, progress)
        proof_files = progress.get('verifiedNewEvidenceSha256', {})
        for name, expected in proof_files.items():
            if file_hash(checked_path(root, name)) != expected:
                raise ValueError(f'Mapper evidence hash changed: {name}')
        if receipt_inventory(root, config) != inventory:
            raise ValueError('Receipt inputs changed during collection')
        unchanged = (previous.get('fingerprint') == fingerprint and previous.get('inventory') == inventory
                     and previous.get('proofFiles') == proof_files)
        previous_status = status(root, board_path) if unchanged else None
        if previous_status is not None and not previous_status['needsSync']:
            owner.update(terminal=True, files={p.name: file_hash(p) for p in stage.iterdir() if p.name != 'owner.json'})
            atomic_write(stage / 'owner.json', encoded(owner))
            clean_stages(root, work, apply=True)
            result = previous_status
            result.update(changed=False, revision=board['revision'])
            return result
        snapshot = checked_path(root, Path(config['evidenceDir']) / 'progress' / (fingerprint + '.json'))
        if snapshot.exists() and snapshot.read_bytes() != payload:
            raise ValueError('Immutable progress snapshot changed')
        active = board['activeBatch']
        history = previous.get('currentHistory') or relative(root, checked_path(root,
            Path(config['evidenceDir']) / ('CURRENT-before-workflow-' + str(board['revision']) + '.md')))
        history_path = checked_path(root, history)
        if history_path.exists() and previous.get('currentHistory') != history:
            raise ValueError('Current history path already exists')
        board['revision'] += 1
        board['updatedAt'] = dt.datetime.now(dt.timezone.utc).isoformat()
        active['requiredCoverage'] = relative(root, snapshot)
        counts = summary['required']
        text = (f'独立 required 映射：{counts.get("Pass", 0)} Pass / {counts.get("Fail", 0)} Fail / '
                f'{counts.get("Unverified", 0)} Unverified / {counts.get("NotRun", 0)} NotRun。')
        text += '原 runtime-all：' + summary['runtimeStatus'] + '。'
        if summary['requiredFailRows'] or summary['failedBatchCount']:
            text += (f"{summary['requiredFailRows']} 个 required 行标记 Fail；"
                     f"已绑定日志中失败 Cargo 批次 {summary['failedBatchCount']} 个、失败测试事件 {summary['failedTestEvents']} 个。")
        if summary['infrastructureStops']:
            text += f"基础设施停止执行 {summary['infrastructureStopCount']} 个：" + '；'.join(
                f"{item['gate']}（{item['stopReason']}，关联 {len(item['requiredRows'])} 个 required 行；证据 {item['evidence']}）"
                for item in summary['infrastructureStops']) + '。'
        if summary['failedTests']:
            text += '失败用例：' + '；'.join(summary['failedTests']) + '。'
        if summary['evidenceWarnings']:
            text += '测试执行摘要与section证据有差异，原始判定保留；详见自动化状态。'
        text += '各执行范围和输入可能重叠，不能累计为唯一测试总数或完整门禁通过；整体 UNVERIFIED。'
        active['validationSummary'] = text
        if summary['infrastructureStops']:
            stopped = summary['infrastructureStops'][0]
            active['nextSequence'] = (f"先处理基础设施停止：{stopped['gate']}（{stopped['stopReason']}；证据：{stopped['evidence']}）；"
                '解除停止条件并核实执行前提后，再以新唯一前缀运行原门；关联 required Fail 保留。'
                '单 Cargo、原缓存预算与门禁不变；整体 UNVERIFIED。')
        elif summary['failedTests']:
            active['nextSequence'] = ('定向复现并定位：' + summary['failedTests'][0] +
                '；根因确认后只运行受影响范围，再推进未运行的原 required。单 Cargo、原缓存预算与门禁不变；整体 UNVERIFIED。')
        elif summary['failedRows'] == ['root-hygiene'] and summary['notRun']:
            active['nextSequence'] = (f"继续未运行的 required：{summary['notRun'][0]}；"
                'root-hygiene 的 Fail 保留，完整验收仍为 UNVERIFIED；容量问题单独处理。')
        elif summary['failedRows']:
            active['nextSequence'] = ('先定位原 required 失败：' + summary['failedRows'][0] +
                '；读取其绑定回执并确认根因后，只运行受影响范围。单 Cargo、原缓存预算与门禁不变；整体 UNVERIFIED。')
        elif summary['unverifiedRows']:
            waived = '、'.join(summary['unverifiedRows'][:3])
            if summary['notRun']:
                active['nextSequence'] = (f"优先继续未运行的 required：{summary['notRun'][0]}；"
                    f"缓存豁免执行 {waived} 保持 Unverified，不计为 Pass 或 Fail；后续再评估容量。")
            else:
                active['nextSequence'] = (f"缓存豁免执行 {waived} 保持 Unverified，不计为 Pass 或 Fail；"
                    '后续再评估容量并按原 required 清单继续验证。')
        else:
            active['nextSequence'] = ('按原 required 清单从最小尚未运行范围继续；复用输入和源码哈希匹配的既有回执。'
                '单 Cargo、原缓存预算与门禁不变；D14/WaitingInput、原生/设备资格仍独立。')
        found_execution_rows = set()
        previous_snapshot = None
        if previous.get('fingerprint'):
            candidate = checked_path(root, Path(previous['config']['evidenceDir']) /
                'progress' / (previous['fingerprint'] + '.json'))
            if file_hash(candidate) == previous['fingerprint']:
                previous_snapshot = relative(root, candidate)
        for row in active['rows']:
            if is_execution_row(row):
                found_execution_rows.add(row['name'])
                row.update(currentScope=text,
                    evidence=list(dict.fromkeys([relative(root, snapshot)] +
                        [value for value in row['evidence'] if value != previous_snapshot])))
        if found_execution_rows != EXECUTION_ROWS:
            raise ValueError('Board execution rows changed; refusing guessed status mapping')
        execution = [item for item in active['execution'] if item.get('task') != '自动归并与状态发布']
        execution.append(dict(task='自动归并与状态发布', owner='mainline-workflow.py',
            reviewer='原收据绑定校验；主代理处理新失败和范围决策', result=text))
        active['execution'] = execution
        active['workflow'] = dict(config=config, fingerprint=fingerprint, inventory=inventory,
            proofFiles=proof_files, summary=summary, currentHistory=history, viewSha256=None, currentSha256=None,
            carryForward=head.get('carryForward'))
        snapshot_rel = relative(root, snapshot)
        validate_mapping(root, board, allowed_missing=(snapshot_rel,))
        view, current = render(root, board, board_path, config)
        active['workflow'].update(viewSha256=digest(view), currentSha256=digest(current))
        candidates = [('view.md', root / config['view'], view), ('CURRENT.md', root / config['current'], current)]
        if not history_path.exists():
            candidates.append(('history.md', history_path, checked_path(root, config['current']).read_bytes()))
        if not snapshot.exists():
            candidates.append(('required.json', snapshot, payload))
        candidates.append(('board.json', board_path, encoded(board)))
        candidate_targets = [relative(root, checked_path(root, target)) for _, target, _ in candidates]
        if len(candidate_targets) != len(set(candidate_targets)) or len({name for name, _, _ in candidates}) != len(candidates):
            raise ValueError('Publication candidates collide')
        for target, expected in publication_before.items():
            if file_hash(target) != expected:
                raise ValueError(f'Concurrent edit preserved: {target}')
        transaction = dict(stage=relative(root, stage), board=relative(root, board_path), files=[])
        for name, target, content in candidates:
            target = checked_path(root, target)
            atomic_write(stage / name, content)
            previous_hash = publication_before[target] if target in publication_before else file_hash(target)
            transaction['files'].append(dict(target=relative(root, target), candidate=name, old=previous_hash, new=digest(content)))
        owner['files'] = {p.name: file_hash(p) for p in stage.iterdir() if p.name != 'owner.json'}
        atomic_write(stage / 'owner.json', encoded(owner))
        atomic_write(work / 'pending.json', encoded(transaction))
        recover(root, work)
        result = status(root, board_path)
        result.update(changed=True, revision=board['revision'])
        return result
    except Exception:
        if stage.exists() and not (work / 'pending.json').exists():
            owner.update(terminal=True, files={p.name: file_hash(p) for p in stage.iterdir() if p.name != 'owner.json'})
            atomic_write(stage / 'owner.json', encoded(owner))
        raise


def register(root, board_path, work, evidence_dir, plan, retirement, collector=collect):
    """Register current inputs in a new directory, then use the board-last publisher."""
    recover(root, work)
    directory = checked_path(root, evidence_dir)
    if (directory.parent != checked_path(root, '.sisyphus/evidence') or
            not re.fullmatch(r'[a-z0-9][a-z0-9-]{0,100}', directory.name)):
        raise ValueError('register requires a unique direct evidence subdirectory')
    if directory.exists():
        raise ValueError('Registration directory already exists; use a new unique directory')
    board_bytes = board_path.read_bytes()
    board = json.loads(board_bytes)
    validate_mapping(root, board)
    board['activeBatch'].get('workflow', {}).get('config', {}).pop('qualityReport', None)
    old_config = configuration(root, board_path, board)
    references = {}
    for key, value in (('plan', plan), ('retirement', retirement)):
        path = checked_path(root, value)
        if not path.is_file():
            raise ValueError(f'Missing registration {key}: {path}')
        references[key] = dict(path=relative(root, path), sha256=file_hash(path))
    runner = runpy.run_path(str(root / 'scripts/mainline-run.py'))
    mapper = runpy.run_path(str(root / 'scripts/mainline-required-progress.py'))
    try:
        plan_value = read(checked_path(root, plan))
    except (OSError, ValueError, TypeError) as error:
        raise ValueError('registration plan is not valid JSON') from error
    validate_execution_plan(runner, root, plan_value)
    snapshot = runner['baseline'](root)
    directory.mkdir()
    snapshot_path, history_path = directory / 'source-snapshot.json', directory / 'history-board.json'
    atomic_write(snapshot_path, encoded(snapshot))
    atomic_write(history_path, board_bytes)
    baseline_path = directory / 'baseline.json'
    coverage = mapper['create_baseline'](checked_path(root, BASELINE_SEED), snapshot_path, references,
        dict(path=relative(root, history_path), sha256=digest(board_bytes)))
    atomic_write(baseline_path, encoded(coverage))
    if board_path.read_bytes() != board_bytes:
        raise ValueError('Concurrent edit preserved: registration board changed')
    board['head'] = coverage['head']
    active = board['activeBatch']
    active.update(taskId=directory.name, requiredCoverage=relative(root, baseline_path),
        renderedView=relative(root, directory / 'board.md'), execution=[])
    active['workflow'] = dict(config=dict(evidenceDir=relative(root, directory),
        baseline=relative(root, baseline_path), baselineSha256=file_hash(baseline_path),
        view=active['renderedView'], current=old_config['current']),
        currentHistory=relative(root, directory / 'CURRENT-before-registration.md'))
    for row in active['rows']:
        if is_execution_row(row):
            row['evidence'] = []
    return sync(root, board_path, work, collector=collector, registered_board=board,
                expected_board_sha=digest(board_bytes))


def status(root, board_path):
    board = read(board_path)
    workflow = board['activeBatch'].get('workflow', {})
    config = configuration(root, board_path, board)
    coverage = read(checked_path(root, config['baseline']))
    source_state, source_hashes, observed_head = {}, None, None
    if coverage.get('kind') == 'mainline-baseline':
        runner = runpy.run_path(str(root / 'scripts/mainline-run.py'))
        observed = runner['baseline'](root)
        source_hashes, observed_head = observed['sources'], observed['head']
    heads = head_state(root, board, config, current=observed_head)
    # Registration is required only when the bound gated triple differs (proposal §2);
    # non-gated docs/untracked drift does not invalidate carried evidence.
    source_state = dict(sourceMatches=heads['tripleMatches'],
                        sourceDrift={} if heads['tripleMatches'] else
                        dict(gatedFingerprint=dict(registered=heads['boundTriple']['gatedFingerprint'],
                                                   current=heads['currentTriple']['gatedFingerprint'])),
                        registrationRequired=not heads['tripleMatches'])
    pending_publication = checked_path(root, '.tmp/mainline-workflow/pending.json').exists()
    if not workflow:
        return dict(needsSync=True, pendingPublication=pending_publication,
                    certification='UNVERIFIED', reason='No automated publication', **heads, **source_state)
    config = workflow['config']
    rendered = render(root, board, board_path, config)
    mismatches = [name for name, field in (('view', 'viewSha256'), ('current', 'currentSha256'))
        if file_hash(checked_path(root, config[name])) != workflow[field]
        or digest(rendered[0 if name == 'view' else 1]) != workflow[field]]
    summary = workflow['summary']
    proof_drift = []
    for name, expected in workflow.get('proofFiles', {}).items():
        path = checked_path(root, name)
        actual = source_hashes[name] if source_hashes is not None and name in source_hashes else file_hash(path)
        if actual != expected:
            proof_drift.append(name)
    snapshot = checked_path(root, board['activeBatch']['requiredCoverage'])
    if not snapshot.is_file() or snapshot.stem != file_hash(snapshot):
        mismatches.append('requiredCoverage')
    return dict(needsSync=receipt_inventory(root, config, source_hashes) != workflow['inventory']
        or bool(mismatches) or bool(proof_drift) or pending_publication,
        revision=board['revision'], required=summary['required'], failedTests=summary['failedTests'],
        requiredFailRows=summary['requiredFailRows'], failedBatchCount=summary['failedBatchCount'],
        failedTestEvents=summary['failedTestEvents'],
        unverifiedRows=summary.get('unverifiedRows', []),
        unverifiedCount=summary.get('unverifiedCount', 0),
        infrastructureStops=summary.get('infrastructureStops', []),
        infrastructureStopCount=summary.get('infrastructureStopCount', 0),
        notRun=summary['notRun'], pending=summary['pending'], evidenceWarnings=summary['evidenceWarnings'],
        viewMismatches=mismatches, proofDrift=proof_drift, pendingPublication=pending_publication,
        certification='UNVERIFIED', **heads, **source_state)


def wait_bounded(process, timeout_seconds):
    """Wait for a runner without extending the deadline on repeated interrupts."""
    deadline = time.monotonic() + timeout_seconds
    interrupted = False
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return None, interrupted, True
        try:
            code = process.wait(timeout=remaining)
            return code, interrupted, time.monotonic() >= deadline
        except KeyboardInterrupt:
            if not interrupted:
                interrupted = True
                deadline = min(deadline, time.monotonic() + RUNNER_INTERRUPT_GRACE_SECONDS)
        except subprocess.TimeoutExpired:
            return None, interrupted, True


def stop_registered_container(root, evidence_dir, prefix, spec_path, spec):
    """Stop only the runner container proven by its matching attempt contract."""
    contract_path = checked_path(root, Path(evidence_dir) / (prefix + '-contract.json'))
    if not contract_path.is_file():
        return dict(attempted=False, reason='Runner contract was not written')
    try:
        contract = read(contract_path)
        if contract.get('specSha256') != file_hash(spec_path) or contract.get('registration') != spec['registration']:
            raise ValueError('Runner contract does not match the registered spec')
        argv = contract['argv']
        if not isinstance(argv, list) or not all(isinstance(value, str) for value in argv):
            raise ValueError('Runner contract has no valid argv')
        command = spec.get('command')
        if not argv or argv[0] != 'docker' or not command or argv[-len(command):] != command:
            raise ValueError('Runner contract does not preserve the registered Docker command')
        run_index = argv.index('run')
        name_index = argv.index('--name', run_index)
        expected_name = 'fsq-claw-' + prefix
        if name_index + 1 >= len(argv) or argv[name_index + 1] != expected_name:
            raise ValueError('Runner contract container name does not match its prefix')
        owner = contract['containerOwner']
        if not isinstance(owner, str) or not owner:
            raise ValueError('Runner contract has no container owner')
        runner = runpy.run_path(str(checked_path(root, 'scripts/mainline-run.py')))
        cleanup = runner['stop_owned'](argv[:run_index], expected_name, owner, immediate=True)
        return dict(attempted=True, containerName=expected_name, cleanup=cleanup)
    except (KeyError, OSError, TypeError, ValueError) as error:
        return dict(attempted=False, error=f'{type(error).__name__}: {error}')


def finalize_runner(root, process, evidence_dir, prefix, spec_path, spec, trigger, started_utc):
    try:
        cleanup = stop_registered_container(root, evidence_dir, prefix, spec_path, spec)
    except Exception as error:
        cleanup = dict(attempted=False, error=f'{type(error).__name__}: {error}')
    code, _, timed_out = wait_bounded(process, RUNNER_FINALIZE_SECONDS)
    if timed_out:
        try:
            process.kill()
        except OSError as error:
            cleanup['runnerKillError'] = f'{type(error).__name__}: {error}'
        code, _, timed_out = wait_bounded(process, RUNNER_KILL_SECONDS)
    terminated = code is not None
    receipt = dict(registration=spec['registration'], trigger=trigger,
        startedUtc=started_utc, finishedUtc=dt.datetime.now(dt.timezone.utc).isoformat(),
        watchdogSeconds=RUNNER_WATCHDOG_SECONDS,
        interruptGraceSeconds=RUNNER_INTERRUPT_GRACE_SECONDS,
        finalizeGraceSeconds=RUNNER_FINALIZE_SECONDS,
        runnerExitCode=code, runnerTerminated=terminated, containerCleanup=cleanup,
        certification='UNVERIFIED; runner supervision ended without a gate pass')
    receipt_path = checked_path(root, Path(evidence_dir) / (prefix + '-supervisor.json'))
    receipt['receiptWritten'] = True
    try:
        with receipt_path.open('xb') as stream:
            stream.write(encoded(receipt))
            stream.flush()
            os.fsync(stream.fileno())
    except OSError as error:
        receipt['receiptWritten'] = False
        receipt['receiptError'] = f'{type(error).__name__}: {error}'
    return code, terminated, receipt


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=('sync', 'status', 'run', 'clean', 'register'))
    parser.add_argument('prefix', nargs='?')
    parser.add_argument('--board', default=DEFAULT_BOARD)
    parser.add_argument('--evidence-dir')
    parser.add_argument('--baseline')
    parser.add_argument('--plan')
    parser.add_argument('--retirement')
    parser.add_argument('--quality-report')
    parser.add_argument('--allow-cache-over-budget', action='store_true',
                        help='pass the explicit cache-budget waiver to the bounded runner')
    parser.add_argument('--apply', action='store_true')
    args = parser.parse_args(argv)
    if args.quality_report is not None and args.action != 'sync':
        raise ValueError('--quality-report is only accepted by sync')
    if args.allow_cache_over_budget and args.action != 'run':
        raise ValueError('--allow-cache-over-budget is only accepted by run')
    board_path = checked_path(ROOT, args.board)
    with workflow_lock(ROOT) as work:
        if args.action == 'status':
            result = status(ROOT, board_path)
        elif args.action == 'clean':
            result = dict(applied=args.apply, eligible=clean_stages(ROOT, work, args.apply))
        elif args.action == 'register':
            if not args.evidence_dir or not args.plan or not args.retirement or args.baseline:
                raise ValueError('register requires --evidence-dir, --plan and --retirement, using the fixed seed')
            result = register(ROOT, board_path, work, args.evidence_dir, args.plan, args.retirement)
        else:
            code = 0
            if args.action == 'run':
                if not args.prefix or not re.fullmatch(r'[a-z0-9][a-z0-9-]{0,100}', args.prefix):
                    raise ValueError('run requires a safe, unique receipt prefix')
                recover(ROOT, work)
                board = read(board_path)
                config = configuration(ROOT, board_path, board, args.evidence_dir, args.baseline)
                if config != configuration(ROOT, board_path, board):
                    raise ValueError('run requires the board-configured evidence and baseline; freeze changes with sync first')
                head_state(ROOT, board, config, require_match=True)
                spec_path = checked_path(ROOT, Path(config['evidenceDir']) / (args.prefix + '.spec.json'))
                spec = read(spec_path)
                coverage = read(checked_path(ROOT, config['baseline']))
                registration = spec['registration']
                if (spec.get('command') != registration['command'] or
                        not any(row['name'] == registration['name'] and row['registeredCommand'] == registration['command']
                                for row in coverage['rows'])):
                    raise ValueError('Spec is not an exact registered command')
                suffixes = ('-result.json', '-contract.json', '-process.json', '-supervisor.json', '.stdout', '.stderr',
                            '-source-before.json', '-source-after.json')
                if any(checked_path(ROOT, Path(config['evidenceDir']) / (args.prefix + suffix)).exists()
                       for suffix in suffixes):
                    raise ValueError('Receipt prefix already has an execution attempt')
                runner = checked_path(ROOT, 'scripts/mainline-run.py')
                if not runner.is_file():
                    raise ValueError('Registered bounded runner is missing')
                process = None
                try:
                    runner_args = [sys.executable, '-u', '-B', str(runner),
                        '--board', str(board_path)]
                    if args.allow_cache_over_budget:
                        runner_args.append('--allow-cache-over-budget')
                    runner_args.append(args.prefix)
                    process = subprocess.Popen(runner_args, cwd=ROOT)
                    watchdog_started = dt.datetime.now(dt.timezone.utc).isoformat()
                    code, interrupted, timed_out = wait_bounded(process, RUNNER_WATCHDOG_SECONDS)
                    run_error = None
                    if timed_out:
                        trigger = 'WatchdogTimeout' if not interrupted else 'InterruptGraceExpired'
                        try:
                            code, terminated, supervisor = finalize_runner(ROOT, process, config['evidenceDir'],
                                args.prefix, spec_path, spec, trigger, watchdog_started)
                        except Exception as error:
                            run_error = f'{trigger}; runner finalization failed: {error}'
                            print(json.dumps(dict(testExitCode=124 if not interrupted else 130,
                                runError=run_error,
                                publicationError='Runner finalization raised; publication withheld'),
                                ensure_ascii=False), file=sys.stderr)
                            return 130 if interrupted else 124
                        code = 130 if interrupted else 124
                        run_error = f'{trigger}; bounded runner did not finish within its deadline'
                        if not terminated or not supervisor.get('receiptWritten'):
                            print(json.dumps(dict(testExitCode=code, runError=run_error,
                                supervisor=supervisor,
                                publicationError='Runner is not terminal or supervisor receipt is unavailable; publication withheld'),
                                ensure_ascii=False), file=sys.stderr)
                            return code
                    elif interrupted:
                        run_error = 'KeyboardInterrupt; bounded runner exited'
                    if interrupted and code == 0:
                        code = 130
                except Exception as error:
                    code = 1
                    run_error = str(error)
                    if process is not None and process.poll() is None:
                        print(json.dumps(dict(testExitCode=code, runError=run_error,
                            publicationError='Bounded runner is not terminal; publication withheld'),
                            ensure_ascii=False), file=sys.stderr)
                        return code
            try:
                selection = dict(quality_report=args.quality_report) if args.quality_report is not None else {}
                result = sync(ROOT, board_path, work, args.evidence_dir, args.baseline,
                    **selection)
            except Exception as error:
                print(json.dumps(dict(testExitCode=code, runError=locals().get('run_error'),
                    publicationError=str(error)), ensure_ascii=False), file=sys.stderr)
                return code if code else 1
            if args.action == 'run' and run_error:
                result['runError'] = run_error
            print(json.dumps(result, ensure_ascii=False))
            return code
    print(json.dumps(result, ensure_ascii=False))
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
