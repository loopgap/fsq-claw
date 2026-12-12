"""Execute one registered mainline command with the existing cache and bounds.

The owning workflow holds the writer lock. Receipts are append-only; cancellation
stops only the container carrying this attempt's ownership label.
"""
from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import runpy
import signal
import subprocess
import sys
import time
import uuid

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_BOARD = '.sisyphus/evidence/mainline-20261130-session/space-management-r3/board.json'
BUDGET = 8 * 1024**3
STOP = BUDGET - 64 * 1024**2
IMAGE = 'sha256:50db031416dd304408002449861fb518f4b7b79560c8f8d7e6342849e0b261a8'
OWNER_LABEL = 'fsq-claw.mainline-run'
SAMPLE_CODE = "import runpy; runpy.run_path('/repo/scripts/mainline-run.py')['sample_cache']()"


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def load(path):
    return json.loads(path.read_bytes())


def repository_path(root, value):
    path = Path(value)
    path = (path if path.is_absolute() else root / path).resolve()
    path.relative_to(root.resolve())
    return path


def save(path, value):
    with path.open('x', encoding='utf-8', newline='\n') as stream:
        json.dump(value, stream, ensure_ascii=False, indent=2)
        stream.write('\n')


def baseline(root):
    spec = importlib.util.spec_from_file_location('mainline_source_snapshot', ROOT / 'scripts/quality-check.py')
    if spec is None or spec.loader is None:
        raise RuntimeError('unable to load quality source snapshot owner')
    quality = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(quality)
    return quality.source_snapshot(root)


def sample_cache():
    """Reuse the cache guard, retrying only leaves removed during measurement."""
    guard = runpy.run_path('/repo/scripts/verification-cache.py')
    control, native = Path('/control'), Path('/native')
    guard['validate_native'](control, native)
    missing = []
    for attempt in range(1, 4):
        try:
            amount = guard['size'](control, native)
        except FileNotFoundError as error:
            missing.append(dict(attempt=attempt, type=type(error).__name__, path=error.filename))
            if attempt == 3:
                raise
        else:
            result = dict(actualBytes=amount, combinedBytes=amount, budgetBytes=guard['BUDGET'],
                withinBudget=amount <= guard['BUDGET'], attempts=attempt, transientMissing=missing)
            print(json.dumps(result), flush=True)
            return result


def invoke(argv, timeout=30):
    try:
        child = subprocess.run(argv, capture_output=True, text=True, encoding='utf-8', errors='replace', timeout=timeout)
        return dict(argv=argv, exitCode=child.returncode, stdout=child.stdout, stderr=child.stderr)
    except subprocess.TimeoutExpired as error:
        streams = [value.decode(errors='replace') if isinstance(value, bytes) else value or ''
                   for value in (error.stdout, error.stderr)]
        return dict(argv=argv, exitCode=124, stdout=streams[0], stderr=streams[1], timedOut=True)
    except OSError as error:
        return dict(argv=argv, exitCode=127, stdout='', stderr=f'{type(error).__name__}: {error}')


def sampling_cache_mounts(argv):
    """Reuse the registered cache sources without substituting another cache."""
    selected = {}
    for index, value in enumerate(argv[:argv.index(IMAGE)]):
        if value != '--mount':
            continue
        mount = argv[index + 1]
        fields = mount.split(',')
        options = dict(field.split('=', 1) for field in fields if '=' in field)
        destination = options.get('dst')
        if destination in ('/control', '/native'):
            if destination in selected or 'readonly' not in fields:
                raise ValueError('Registered cache mounts must be unique and read-only')
            selected[destination] = mount
    if set(selected) != {'/control', '/native'}:
        raise ValueError('Registered cache control and native mounts are required')
    return [selected['/control'], selected['/native']]


def outside_measure(root, argv):
    docker = argv[:argv.index('run')]
    owner = uuid.uuid4().hex
    name = 'fsq-claw-mainline-measure-' + owner
    measure_argv = docker + ['run', '--rm', '--name', name, '--label', OWNER_LABEL + '=' + owner,
        '--network', 'none', '--read-only',
        '--mount', f'type=bind,src={root.as_posix()},dst=/repo,readonly',
        *[argument for mount in sampling_cache_mounts(argv) for argument in ('--mount', mount)],
        '--workdir', '/repo', IMAGE, 'python', '-B', '-c', SAMPLE_CODE]
    try:
        result = invoke(measure_argv, timeout=60)
    except KeyboardInterrupt:
        previous_handler = signal.signal(signal.SIGINT, signal.SIG_IGN)
        try:
            cleanup = stop_owned(docker, name, owner, immediate=True)
            print(json.dumps(dict(measurementInterrupted=True, cleanup=cleanup)), file=sys.stderr)
        finally:
            signal.signal(signal.SIGINT, previous_handler)
        raise
    if result['exitCode']:
        result['cleanup'] = stop_owned(docker, name, owner, immediate=True)
        raise RuntimeError('Cache measurement failed: ' + json.dumps(result))
    return json.loads(result['stdout'])


def stop_owned(docker, name, owner, immediate=False):
    """Resolve the exact owner label before stopping by container ID."""
    query = docker + ['ps', '-a', '--filter', 'name=^/' + name + '$', '--format',
        '{{.ID}} {{.Label "' + OWNER_LABEL + '"}} {{.State}}']
    observed = invoke(query)
    receipt = dict(observation=observed, containerStopped=False)
    if observed['exitCode']:
        return receipt
    rows = [line.split() for line in observed['stdout'].splitlines() if line.strip()]
    if not rows:
        receipt['containerStopped'] = True
        return receipt
    if len(rows) != 1 or len(rows[0]) != 3 or rows[0][1] != owner:
        receipt['error'] = 'Container identity does not match this attempt; no stop issued'
        return receipt
    identity, _, state = rows[0]
    if state in ('exited', 'dead'):
        receipt['containerStopped'] = True
        return receipt
    receipt['stop'] = invoke(docker + ['stop', '--time', '0' if immediate else '10', identity])
    receipt['verification'] = invoke(docker + ['ps', '-a', '--filter', 'id=' + identity,
        '--format', '{{.State}}'])
    verification = receipt['verification']
    receipt['containerStopped'] = (verification['exitCode'] == 0 and
        verification['stdout'].strip() in ('', 'exited', 'dead'))
    return receipt


def execution_argv(root, out, prefix, plan, spec, owner, new_baseline=False):
    """Build the exact process argv, restricting unbound overlays for new batches."""
    mounts, environment = spec.get('extraMounts', []), spec.get('extraEnvironment', [])
    if new_baseline:
        temp_mount = 'type=bind,src=' + (root / '.tmp').as_posix() + ',dst=/repo/.tmp'
        allowed_mounts = {'type=bind,src=' + (root / source).as_posix() + ',dst=' + destination
            for source, destination in (
                ('.tmp', '/repo/.tmp'),
                ('.sisyphus/evidence', '/repo/.sisyphus/evidence'),
                ('.tmp/container-gui/node_modules', '/repo/crates/claw-gui/node_modules'),
                ('.tmp/container-gui/dist', '/repo/crates/claw-gui/dist'),
                ('.tmp/container-gui/gen', '/repo/crates/claw-gui/src-tauri/gen'))}
        if (not isinstance(mounts, list) or any(mount not in allowed_mounts for mount in mounts)
                or len(mounts) != len(set(mounts))):
            raise ValueError('Extra mounts must be unique registered output overlays')
        if environment not in ([], ['HOME=/tmp']):
            raise ValueError('Extra environment permits only one HOME=/tmp setting')
        if temp_mount not in mounts:
            mounts = [temp_mount, *mounts]
    argv = list(plan['minimal']['argv'])
    if new_baseline:
        for index, value in enumerate(argv):
            if value.startswith('type=bind,src=') and value.endswith(',dst=/evidence'):
                argv[index] = 'type=bind,src=' + out.as_posix() + ',dst=/evidence'
    argv[argv.index('--') + 1:] = spec['command']
    # The receipt prefix is already unique within the registered batch. The
    # retired revision suffix made container names depend on an old mainline
    # generation and could collide with a prefix that already carried a
    # revision marker.
    argv[argv.index('--name') + 1] = 'fsq-claw-' + prefix
    extra = ['--label', OWNER_LABEL + '=' + owner]
    for mount in mounts:
        extra.extend(['--mount', mount])
    effective_environment = list(environment)
    if not any(setting.partition('=')[0] == 'HOME' for setting in effective_environment):
        effective_environment.insert(0, 'HOME=/tmp')
    for setting in effective_environment:
        extra.extend(['-e', setting])
    argv[argv.index(IMAGE):argv.index(IMAGE)] = extra
    return argv


def add_cache_budget_waiver(argv):
    """Pass the explicit waiver to the inner cache guard, never to Cargo itself."""
    try:
        guard = argv.index('/repo/scripts/verification-cache.py')
        if argv[guard + 1] != 'run':
            raise ValueError('registered cache guard is not in run mode')
        separator = argv.index('--', guard + 2)
    except (ValueError, IndexError) as error:
        raise ValueError('registered command has no recognized verification-cache run boundary') from error
    if '--allow-over-budget' in argv[guard + 2:separator]:
        raise ValueError('registered cache guard already contains a budget override')
    return [*argv[:separator], '--allow-over-budget', *argv[separator:]]


def prepare(root, board_path, prefix):
    if not re.fullmatch(r'[a-z0-9][a-z0-9-]{0,100}', prefix):
        raise ValueError('A safe, unique receipt prefix is required')
    active = load(board_path)['activeBatch']
    task = active['taskId']
    if not re.fullmatch(r'[a-z0-9][a-z0-9-]{0,100}', task):
        raise ValueError('Invalid mainline task directory')
    config = active.get('workflow', {}).get('config', {})
    out = repository_path(root, config.get('evidenceDir', '.sisyphus/evidence/' + task))
    spec_path = out / (prefix + '.spec.json')
    spec = load(spec_path)
    coverage_path = repository_path(root, config.get('baseline', active['requiredCoverage']))
    coverage = load(coverage_path)
    if 'baselineCoveragePath' in coverage:
        coverage_path = repository_path(root, coverage['baselineCoveragePath'])
        if sha(coverage_path) != coverage['baselineCoverageSha256']:
            raise ValueError('Baseline coverage hash changed')
        coverage = load(coverage_path)
    if coverage.get('kind') == 'mainline-baseline':
        if coverage['schemaVersion'] != 1 or sha(coverage_path) != config.get('baselineSha256'):
            raise ValueError('Registered baseline hash or schema changed')
        references = [coverage[name] for name in ('sourceSnapshot', 'seed', 'history')]
        if set(coverage['executionEnvironment']) != {'plan', 'retirement'}:
            raise ValueError('Registered execution environment changed')
        references.extend(coverage['executionEnvironment'].values())
        for reference in references:
            path = repository_path(root, reference['path'])
            if sha(path) != reference['sha256']:
                raise ValueError('Registered baseline reference changed: ' + reference['path'])
        snapshot = load(repository_path(root, coverage['sourceSnapshot']['path']))
        if snapshot['head'] != coverage['head'] or snapshot != baseline(root):
            raise ValueError('Registered source snapshot differs from current inputs')
        plan = load(repository_path(root, coverage['executionEnvironment']['plan']['path']))
    else:
        plan = load(out / 'rust-plan.json')
    registration = spec['registration']
    if (spec['command'] != registration['command'] or not any(
            row['name'] == registration['name'] and row['registeredCommand'] == spec['command']
            for row in coverage['rows'])):
        raise ValueError('Actual command is not the exact registered command')
    suffixes = ('-result.json', '-contract.json', '-process.json', '.stdout', '.stderr',
        '-source-before.json', '-source-after.json', '-test-evidence.json', '-proof-failure.json',
        '-supervisor.json')
    if any((out / (prefix + suffix)).exists() for suffix in suffixes):
        raise ValueError('Receipt prefix already has an execution attempt')
    owner = uuid.uuid4().hex
    argv = execution_argv(root, out, prefix, plan, spec, owner,
        new_baseline=coverage.get('kind') == 'mainline-baseline')
    return out, spec_path, spec, argv, owner


def publish_test_evidence(root, out, prefix):
    """Delegate proof to the Python parser; never rerun Cargo."""
    helper = repository_path(root, 'scripts/mainline-test-evidence.py')
    command = [sys.executable, '-B', str(helper), '--root', str(root),
        '--evidence-directory', str(out), '--prefix', prefix]
    parsed = invoke(command, timeout=60)
    try:
        if parsed['exitCode']:
            raise ValueError('Python proof helper failed')
        proof = json.loads(parsed['stdout'])
        outer_path = out / (prefix + '-result.json')
        if proof['outerResultSha256'] != sha(outer_path):
            raise ValueError('Proof helper returned an unrelated outer result')
        save(out / (prefix + '-test-evidence.json'), proof)
        return proof['passed'] is True
    except (ValueError, KeyError) as error:
        save(out / (prefix + '-proof-failure.json'), dict(error=str(error), helper=command,
            helperSha256=sha(helper) if helper.exists() else None,
            outerResultSha256=sha(out / (prefix + '-result.json')),
            invocation=parsed, certification='UNVERIFIED; product result retained; proof unavailable'))
        return False


def run(root, board_path, prefix, allow_cache_over_budget=False):
    out, spec_path, spec, argv, owner = prepare(root, board_path, prefix)
    if allow_cache_over_budget:
        argv = add_cache_budget_waiver(argv)
    docker, name = argv[:argv.index('run')], argv[argv.index('--name') + 1]
    before = baseline(root)
    active = load(board_path)['activeBatch']
    config = active.get('workflow', {}).get('config', {})
    coverage_path = repository_path(root, config.get('baseline', active['requiredCoverage']))
    coverage = load(coverage_path)
    new_baseline = coverage.get('kind') == 'mainline-baseline'
    if new_baseline and before != load(repository_path(root, coverage['sourceSnapshot']['path'])):
        raise ValueError('Registered source snapshot differs from current inputs')
    save(out / (prefix + '-source-before.json'), before)
    if not new_baseline and not (out / 'retirement-completed.json').is_file():
        raise ValueError('Original cache retirement precondition is missing')
    native = dict(field.split('=', 1) for field in sampling_cache_mounts(argv)[1].split(',') if '=' in field)
    if native.get('type') != 'volume' or not native.get('src'):
        raise ValueError('Registered native cache must name a volume source')
    consumers = invoke(docker + ['ps', '-a', '--filter', 'volume=' + native['src'],
        '--format', '{{.ID}} {{.Names}}'])
    if consumers['exitCode'] or consumers['stdout'].strip():
        raise ValueError('Cache consumer check failed: ' + json.dumps(consumers))
    pre = outside_measure(root, argv)
    if not allow_cache_over_budget and (not pre['withinBudget'] or pre['combinedBytes'] >= STOP):
        raise ValueError('Cache has no measured space below the existing stop threshold')
    contract_path = out / (prefix + '-contract.json')
    direct_test = spec['command'][:2] == ['cargo', 'test']
    contract = dict(argv=argv, registration=spec['registration'], image=IMAGE,
        driverSha256=sha(Path(__file__)), specSha256=sha(spec_path), samplerSha256=sha(Path(__file__)),
        samplerSource='scripts/mainline-run.py:sample_cache', containerOwner=owner,
        formalBudgetBytes=BUDGET, observationStopThresholdBytes=STOP,
        sampleIntervalSeconds=None if allow_cache_over_budget else 3,
        samplingMode=('preflight-postflight-read-only-container' if allow_cache_over_budget else
            'independent-read-only-container'),
        captureMode='merged-at-process' if direct_test else 'separate-streams',
        timeLimitSeconds=900, cacheBudgetWaived=bool(allow_cache_over_budget), pre=pre,
        sourceBeforeSha256=sha(out / (prefix + '-source-before.json')),
        limitation=('Cache budget waived for this invocation; this does not establish budget compliance. '
            'Only preflight and postflight observations; not an instantaneous peak guarantee. No alternate target.'
            if allow_cache_over_budget else
            'Periodic observations are not an instantaneous peak guarantee. No allowance or alternate target.'))
    if new_baseline:
        contract['baselineCoverageSha256'] = sha(coverage_path)
    save(contract_path, contract)
    stdout, stderr = out / (prefix + '.stdout'), out / (prefix + '.stderr')
    samples, failures, stop_reason, stop_receipt, runner_error = [], [], None, None, None
    process, code, terminated = None, None, False
    clock, started = time.monotonic(), dt.datetime.now(dt.timezone.utc).isoformat()
    with stdout.open('xb') as output, stderr.open('xb') as error_output:
        try:
            process = subprocess.Popen(argv, cwd=root, stdout=output,
                stderr=subprocess.STDOUT if direct_test else error_output)
            while process.poll() is None:
                time.sleep(3)
                if process.poll() is not None:
                    break
                if not allow_cache_over_budget:
                    try:
                        # Cache observation must outlive the tested container's exit.
                        observed = outside_measure(root, argv)
                    except Exception as error:
                        failures.append(dict(type=type(error).__name__, error=str(error),
                            seconds=time.monotonic() - clock))
                        stop_reason = 'SamplerFailed'
                    else:
                        observed['seconds'] = time.monotonic() - clock
                        samples.append(observed)
                        print(json.dumps(observed), flush=True)
                        if observed['combinedBytes'] >= STOP:
                            stop_reason = 'StoppedByBudgetObservation'
                if time.monotonic() - clock >= 900:
                    stop_reason = 'StoppedByTimeBound'
                if stop_reason:
                    break
        except KeyboardInterrupt:
            stop_reason = 'Interrupted'
        except Exception as error:
            stop_reason, runner_error = 'RunnerFailed', f'{type(error).__name__}: {error}'
        finally:
            # A second Ctrl-C must not abandon error, budget or interrupt cleanup.
            previous_handler = signal.signal(signal.SIGINT, signal.SIG_IGN)
            try:
                if process is not None:
                    if stop_reason:
                        stop_receipt = stop_owned(docker, name, owner,
                            immediate=stop_reason == 'StoppedByBudgetObservation')
                    try:
                        code = process.wait(timeout=60)
                        terminated = True
                    except subprocess.TimeoutExpired:
                        stop_reason = stop_reason or 'DockerClientWaitTimedOut'
                        if stop_receipt is None:
                            stop_receipt = stop_owned(docker, name, owner)
                        process.kill()
                        try:
                            code = process.wait(timeout=10)
                            terminated = True
                        except subprocess.TimeoutExpired:
                            runner_error = 'Docker client did not terminate after its exact process was killed'
                    if code != 0 and stop_receipt is None:
                        stop_receipt = stop_owned(docker, name, owner)
                        if not stop_receipt['containerStopped'] or 'stop' in stop_receipt:
                            stop_reason = stop_reason or 'DockerClientFailed'
            finally:
                signal.signal(signal.SIGINT, previous_handler)
    process_path = out / (prefix + '-process.json')
    save(process_path, dict(registration=spec['registration'], dockerClientPid=process.pid if process else None,
        containerName=name, argv=argv, startedUtc=started, finishedUtc=dt.datetime.now(dt.timezone.utc).isoformat(),
        seconds=time.monotonic() - clock, exitCode=code, stopReason=stop_reason, stopReceipt=stop_receipt,
        cacheBudgetWaived=bool(allow_cache_over_budget),
        runnerError=runner_error, clientTerminated=terminated, samples=samples, sampleFailures=failures,
        stdoutSha256=sha(stdout), stderrSha256=sha(stderr), contractSha256=sha(contract_path),
        postflightPending=True, certification='UNVERIFIED; process termination evidence only'))
    if not terminated or (stop_receipt and not stop_receipt['containerStopped']):
        return 130 if stop_reason == 'Interrupted' else 1
    # Failure here leaves only a process receipt; incomplete postflight is never Pass.
    post = outside_measure(root, argv)
    after = baseline(root)
    save(out / (prefix + '-source-after.json'), after)
    stable = before == after
    within_budget = all(item['withinBudget'] for item in [pre, post, *samples])
    status = ('Pass' if code == 0 and stop_reason is None and stable and
              (within_budget or allow_cache_over_budget) else 'Fail')
    save(out / (prefix + '-result.json'), dict(registration=spec['registration'], startedUtc=started,
        finishedUtc=dt.datetime.now(dt.timezone.utc).isoformat(), seconds=time.monotonic() - clock,
        exitCode=code, result=status, stopReason=stop_reason, stopReceipt=stop_receipt,
        cacheBudgetWaived=bool(allow_cache_over_budget), withinBudget=within_budget, pre=pre, post=post,
        samples=samples, sampleFailures=failures,
        observedPeakBytes=max([pre['combinedBytes'], post['combinedBytes']] + [s['combinedBytes'] for s in samples]),
        sourceStable=stable, stdoutSha256=sha(stdout), stderrSha256=sha(stderr),
        registeredCommandActuallyStarted=True,
        certification=('UNVERIFIED; cache budget waived for this invocation; budget conformance was not established'
            if allow_cache_over_budget else
            'UNVERIFIED; one bounded command; see registration for exact evidence scope')))
    if direct_test and stable and stop_reason is None:
        if not publish_test_evidence(root, out, prefix):
            return 1
    return 130 if stop_reason == 'Interrupted' else 0 if status == 'Pass' else 1


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--board', default=DEFAULT_BOARD)
    parser.add_argument('--allow-cache-over-budget', action='store_true',
                        help='record cache usage above the normal budget without stopping for size')
    parser.add_argument('prefix')
    args = parser.parse_args(argv)
    return run(ROOT, repository_path(ROOT, args.board), args.prefix, args.allow_cache_over_budget)


if __name__ == '__main__':
    raise SystemExit(main())
