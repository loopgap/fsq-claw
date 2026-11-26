"""Bounded, offline FakeIo soak. Run inside a Linux container with no network."""
import argparse
import contextlib
import hashlib
import json
import math
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.request
import uuid

import smoke_gateway

TOKEN = 'smoke-test-token'


def positive_seconds(value):
    value = float(value)
    if not math.isfinite(value) or value <= 0:
        raise argparse.ArgumentTypeError('must be a finite positive number')
    return value


def percentile(values, p):
    values = sorted(values)
    return values[max(0, (len(values) * p + 99) // 100 - 1)] if values else None


def percentile_summary(values):
    return {f'p{p}': percentile(values, p) if p != 99 or len(values) >= 100 else None for p in (50, 95, 99)}


def http(port, path, data=None, method=None):
    body = None if data is None else json.dumps(data).encode()
    req = urllib.request.Request(f'http://127.0.0.1:{port}/v1/{path}', data=body, method=method,
                                 headers={'Authorization': 'Bearer ' + TOKEN, 'Content-Type': 'application/json'})
    with urllib.request.urlopen(req, timeout=15) as response:
        return json.load(response)


def health_run(port, forced, context=None):
    state = http(port, 'runtime')
    command = {'thread_id': state['thread_id'], 'request_id': 'soak-' + uuid.uuid4().hex,
               'user_message': 'microduck health', 'snapshot_fingerprint': state['snapshot_fingerprint'], 'agent_id': None}
    if context is None:
        context = {}
    context.update(port=port, request_id=command['request_id'], phase='submit')
    start = time.monotonic()
    accepted = http(port, 'runs', command)
    submitted = time.monotonic()
    run_id = accepted['run_id']
    context.update(run_id=run_id, phase='terminal')
    deadline = time.monotonic() + 15
    while True:
        snapshot = http(port, f'runs/{run_id}')
        if snapshot['state'] == 'completed_pending_ack':
            break
        assert snapshot['state'] in ('accepted', 'running'), snapshot
        assert time.monotonic() < deadline, snapshot
        time.sleep(0.05)
    terminal = time.monotonic()
    content = smoke_gateway.final_assistant_text(snapshot)
    context['phase'] = 'health'
    smoke_gateway.verify_health(content, forced)
    health = json.loads(content)
    context['phase'] = 'ack'
    ack_start = time.monotonic()
    http(port, f'runs/{run_id}/ack', method='POST')
    acked = time.monotonic()
    context['phase'] = 'replay'
    replay = http(port, 'runs', command)
    replayed = time.monotonic()
    assert replay['run_id'] == run_id and replay['replay'], replay
    context['phase'] = 'complete'
    return replayed - start, {'health': health, 'run_id': run_id, 'replay': replay['replay'],
                              'timing_seconds': {'submit': submitted - start, 'terminal': terminal - submitted,
                                                 'ack': acked - ack_start, 'replay': replayed - acked}}


def process_sample(pid):
    stat = Path(f'/proc/{pid}/stat').read_text().rsplit(')', 1)[1].split()
    if stat[0] == 'Z':
        raise ProcessLookupError(f'process {pid} is a zombie')
    status = Path(f'/proc/{pid}/status').read_text().splitlines()
    peak = next((int(line.split()[1]) * 1024 for line in status if line.startswith('VmHWM:')), None)
    return {'rss_bytes': int(stat[21]) * os.sysconf('SC_PAGE_SIZE'),
            'peak_rss_bytes': peak, 'threads': int(stat[17]),
            'cpu_seconds': (int(stat[11]) + int(stat[12])) / os.sysconf('SC_CLK_TCK')}


def db_sample(root):
    files = {}
    for path in root.rglob('*'):
        if path.is_file() and (path.suffix in ('.db', '.sqlite', '.sqlite3') or path.name.endswith(('-wal', '-shm', '.manifest.json'))):
            files[str(path.relative_to(root))] = path.stat().st_size
    return files


def db_rows(root):
    counts = {}
    for path in sorted(root.rglob('*')):
        if not path.is_file() or path.suffix not in ('.db', '.sqlite', '.sqlite3'):
            continue
        name = str(path.relative_to(root))
        try:
            with contextlib.closing(sqlite3.connect(path.resolve().as_uri() + '?mode=ro', uri=True, timeout=1)) as db:
                tables = {row[0] for row in db.execute("SELECT name FROM sqlite_schema WHERE type='table'")}
                counts[name] = {table: db.execute(f'SELECT count(*) FROM "{table}"').fetchone()[0]
                                for table in ('runtime_requests', 'graph_runs', 'graph_steps', 'tool_actions', 'memories')
                                if table in tables}
        except sqlite3.Error as error:
            counts[name] = {'error': str(error)}
    return counts


def prestarted_pids(path):
    pids = json.loads(Path(path).read_text())
    expected = {name + '.' + label for name in ('normal', 'unhealthy') for label in ('robotd', 'host', 'gateway')}
    if not isinstance(pids, dict) or set(pids) != expected or any(type(pid) is not int or pid <= 0 for pid in pids.values()):
        raise ValueError('prestarted PID file must contain the six distinct positive process IDs')
    if len(set(pids.values())) != len(pids):
        raise ValueError('prestarted process IDs must be distinct')
    return pids


def run(args):
    output_root = Path(args.output).resolve()
    output_root.mkdir(parents=True, exist_ok=False)
    started = time.monotonic()
    try:
        if bool(args.prestarted_pids) != bool(args.data_root):
            raise ValueError('--prestarted-pids and --data-root must be provided together')
        pids = prestarted_pids(args.prestarted_pids) if args.prestarted_pids else None
        data_root = Path(args.data_root).resolve(strict=True) if args.data_root else None
        if data_root is not None and not data_root.is_dir():
            raise ValueError('--data-root must be a directory')
        binaries = {name: str(Path(path).resolve()) for name, path in [('claw', args.claw), ('gateway', args.gateway), ('robotd', args.robotd)]}
        manifest = {'binaries': {name: {'path': path, 'sha256': hashlib.sha256(Path(path).read_bytes()).hexdigest()} for name, path in binaries.items()},
                    'duration_seconds': args.duration, 'interval_seconds': args.interval, 'clock': 'monotonic',
                    'clock_resolution_seconds': time.get_clock_info('monotonic').resolution,
                    'python_version': sys.version, 'script_sha256': hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
                    'smoke_helper_sha256': hashlib.sha256(Path(smoke_gateway.__file__).read_bytes()).hexdigest(),
                    'fake_control_loop': 'not measured; health request latency does not measure the control loop',
                    'process_resources': 'Linux /proc values include emulator overhead when emulated',
                    'prestarted': pids is not None, 'started_unix': time.time()}
        (output_root / 'manifest.json').write_text(json.dumps(manifest, indent=2))
    except Exception as error:
        (output_root / 'summary.json').write_text(json.dumps({'status': 'failed', 'error': repr(error)}, indent=2))
        raise
    samples = {'normal': [], 'unhealthy': []}
    phases = {'normal': [], 'unhealthy': []}
    processes = pids or {}
    launched = []
    initial_db = {}
    current = {}
    instance = None
    status = {'status': 'failed'}
    with contextlib.ExitStack() as stack, (output_root / 'samples.jsonl').open('w', buffering=1) as output:
        root = data_root if data_root is not None else Path(stack.enter_context(tempfile.TemporaryDirectory(prefix='fsq-soak-')))
        try:
            for index, name in enumerate(samples):
                instance = name
                if pids is None:
                    home = root / name
                    home.mkdir(mode=0o700)
                    env = dict(os.environ, HOME=str(home), XDG_DATA_HOME=str(home / 'data'), XDG_CONFIG_HOME=str(home / 'config'),
                               FSQ_GATEWAY_SOCKET=str(home / 'claw.sock'), FSQ_GATEWAY_PRINCIPAL='soak',
                               FSQ_GATEWAY_TOKEN=TOKEN, FSQ_GATEWAY_LISTEN=f'127.0.0.1:{18585 + index}')
                    log = stack.enter_context((output_root / (name + '.log')).open('w'))
                    def launch(label, argv):
                        proc = subprocess.Popen(argv, cwd=home, env=env, stdout=log, stderr=subprocess.STDOUT)
                        stack.callback(stop, proc)
                        launched.append((name + '.' + label, proc))
                        processes[name + '.' + label] = proc.pid
                        return proc
                    robot = launch('robotd', [binaries['robotd'], '--fake', '--no-policy', '--socket', str(home / 'robot.sock')] + (['--unhealthy'] if index else []))
                    smoke_gateway.ready((home / 'robot.sock').exists, robot)
                    host = launch('host', [binaries['claw'], 'serve', '--socket', str(home / 'claw.sock'), '--principal', 'soak', '--microduck-socket', str(home / 'robot.sock')])
                    gateway = launch('gateway', [binaries['gateway']])
                    state = smoke_gateway.ready(lambda: http(18585 + index, 'runtime'), host)
                    assert gateway.poll() is None
                else:
                    state = http(18585 + index, 'runtime')
                microduck = state['microduck']
                assert microduck['reference_api_version'] == 47 and microduck['motion_available'] is False, microduck
                (output_root / (name + '-microduck.json')).write_text(json.dumps(microduck, indent=2))
            manifest['processes'] = processes
            (output_root / 'manifest.json').write_text(json.dumps(manifest, indent=2))
            active_started = time.monotonic()
            initial_db = db_sample(root)
            initial_rows = db_rows(root)
            if any('error' in value for value in initial_rows.values()):
                raise RuntimeError(f'initial database row sampling failed: {initial_rows}')
            while True:
                cycle_start = time.monotonic()
                checks = {}
                for index, name in enumerate(samples):
                    instance = name
                    for label, proc in launched:
                        assert proc.poll() is None, f'{label} exited {proc.returncode}'
                    current = {}
                    latency, checks[name] = health_run(18585 + index, bool(index), current)
                    samples[name].append(latency)
                    phases[name].append(checks[name]['timing_seconds'])
                now = time.monotonic()
                output.write(json.dumps({'elapsed_seconds': now - started, 'active_elapsed_seconds': now - active_started, 'latency_seconds': {name: values[-1] for name, values in samples.items()}, 'checks': checks,
                                         'processes': {label: process_sample(pid) for label, pid in processes.items()},
                                         'database_bytes': db_sample(root)}) + '\n')
                if now - active_started >= args.duration:
                    break
                time.sleep(max(0, min(args.interval - (now - cycle_start), args.duration - (now - active_started))))
            final_db = db_sample(root)
            active_elapsed = time.monotonic() - active_started
            assert active_elapsed >= args.duration, active_elapsed
            status = {'status': 'passed', 'elapsed_seconds': time.monotonic() - started,
                      'active_elapsed_seconds': active_elapsed,
                      'health_and_replay_samples': {name: len(values) for name, values in samples.items()},
                      'latency_seconds': {name: percentile_summary(values) for name, values in samples.items()},
                      'phase_latency_seconds': {name: {phase: percentile_summary([sample[phase] for sample in values])
                                                       for phase in ('submit', 'terminal', 'ack', 'replay')}
                                                for name, values in phases.items()},
                      'initial_database_rows': initial_rows,
                      'initial_database_bytes': initial_db, 'final_database_bytes': final_db,
                      'database_delta_bytes': {key: final_db.get(key, 0) - initial_db.get(key, 0) for key in initial_db.keys() | final_db.keys()}}
        except BaseException as error:
            status = {'status': 'failed', 'elapsed_seconds': time.monotonic() - started, 'error': repr(error),
                      'instance': instance, 'run': current,
                      'health_and_replay_samples': {name: len(values) for name, values in samples.items()}}
            raise
        finally:
            finish_error = None
            try:
                status['final_active_database_bytes'] = db_sample(root)
                status['final_active_database_rows'] = db_rows(root)
                if any('error' in value for value in status['final_active_database_rows'].values()):
                    finish_error = RuntimeError('final active database row sampling failed')
                status['final_processes'] = {}
                for label, pid in processes.items():
                    try:
                        status['final_processes'][label] = process_sample(pid)
                    except (OSError, ValueError, IndexError) as error:
                        status['final_processes'][label] = {'error': repr(error)}
            except Exception as error:
                finish_error = error
            for label, proc in reversed(launched):
                try:
                    stop(proc)
                except Exception as error:
                    status.setdefault('shutdown_errors', {})[label] = repr(error)
                    finish_error = finish_error or error
            if launched:
                try:
                    status['post_shutdown_database_bytes'] = db_sample(root)
                    status['post_shutdown_database_rows'] = db_rows(root)
                    if any('error' in value for value in status['post_shutdown_database_rows'].values()):
                        finish_error = finish_error or RuntimeError('post-shutdown database row sampling failed')
                except Exception as error:
                    finish_error = finish_error or error
            if finish_error is not None:
                status['final_sample_error'] = repr(finish_error)
                if status['status'] == 'passed':
                    status['status'] = 'failed'
            (output_root / 'summary.json').write_text(json.dumps(status, indent=2))
            if finish_error is not None and 'error' not in status:
                raise RuntimeError('final sampling or shutdown failed') from finish_error


def stop(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=15)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('claw')
    parser.add_argument('gateway')
    parser.add_argument('robotd')
    parser.add_argument('output')
    parser.add_argument('--duration', type=positive_seconds, default=3600)
    parser.add_argument('--interval', type=positive_seconds, default=10)
    parser.add_argument('--prestarted-pids')
    parser.add_argument('--data-root')
    args = parser.parse_args()
    run(args)
