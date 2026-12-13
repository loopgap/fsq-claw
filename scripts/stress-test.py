"""Bounded Criterion/admission/robot stress evidence using the shared executor."""
import argparse
import contextlib
import importlib.util
import json
import math
import os
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]


def sibling(name):
    spec = importlib.util.spec_from_file_location(name.replace('-', '_'), ROOT / 'scripts' / (name + '.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


CHECK = sibling('quality-check')
TARGET = CHECK._TARGET
PROCESS = CHECK._PROCESS


class Metrics:
    def __init__(self):
        self.samples = []
        self.medians = []
        self.admissions = []
        self.robots = []
        self.malformed_robot = False
        self.zero_execution = False

    def add(self, line):
        self.zero_execution |= bool(re.search(r'running 0 tests|0 tests, 0 benchmarks', line))
        match = re.search(r'time:\s*\[\s*[0-9.]+\s*(?:ns|us|µs|ms|s)\s+([0-9.]+)\s*(ns|us|µs|ms|s)', line)
        if match and len(self.medians) < 10000:
            self.medians.append(float(match[1]) * {'ns': 1e-6, 'us': 1e-3, 'µs': 1e-3, 'ms': 1, 's': 1000}[match[2]])
        match = re.search(r'admission_sample_ms\s*(?:=|:)\s*([0-9.]+)', line)
        if match and len(self.samples) < 10000:
            self.samples.append(float(match[1]))
        match = re.search(r'admission_metrics\s+peak_concurrency=(\d+)\s+outstanding_peak=(\d+)\s+token_batch_peak=(\d+)\s+busy_count=(\d+)\s+accepted=(\d+)', line)
        if match and len(self.admissions) < 10000:
            self.admissions.append(dict(zip(('peak_concurrency', 'outstanding_peak', 'token_batch_peak', 'busy_count', 'accepted'), map(int, match.groups()))))
        if 'robot_simulation_metrics' in line:
            text = line[line.index('robot_simulation_metrics'):]
            names = ('iterations', 'concurrency', 'commands', 'applied', 'rejected', 'timeouts', 'normal_peak',
                     'safety_peak', 'physical_calls', 'latency_samples', 'simulation_host_latency_p50_ms',
                     'simulation_host_latency_p95_ms', 'simulation_host_latency_p99_ms',
                     'unexpected_errors', 'permit_leaks', 'safety_starvation')
            pattern = r'^robot_simulation_metrics\s+' + r'\s+'.join(
                re.escape(name) + (r'=([0-9]+(?:\.[0-9]+)?)' if '_latency_' in name else r'=(\d+)') for name in names) + r'\s*$'
            match = re.fullmatch(pattern, text)
            if match and len(self.robots) < 2:
                self.robots.append({name: float(value) if '_latency_' in name else int(value)
                                    for name, value in zip(names, match.groups())})
            else:
                self.malformed_robot = True

    def validate(self, iterations, concurrency, admission=False, robot=False):
        errors = []
        if self.zero_execution:
            errors.append('a command reported zero tests/benchmarks')
        if admission:
            if not self.admissions or len(self.samples) < iterations:
                errors.append('missing admission metrics or insufficient real latency samples')
            if any(row['peak_concurrency'] > concurrency for row in self.admissions):
                errors.append('admission concurrency exceeds the requested limit')
        if robot:
            if self.malformed_robot or len(self.robots) != 1:
                errors.append('expected exactly one well-formed robot_simulation_metrics line')
            else:
                row = self.robots[0]
                if row['iterations'] != iterations or row['concurrency'] != concurrency:
                    errors.append('robot iteration/concurrency mismatch')
                if row['commands'] <= 0 or row['latency_samples'] < iterations:
                    errors.append('robot did not report sufficient real commands/latency samples')
                if row['commands'] != row['applied'] + row['rejected'] + row['timeouts']:
                    errors.append('robot outcomes do not account for all commands')
                if row['normal_peak'] > concurrency or row['safety_peak'] > 1 or row['physical_calls'] > row['commands']:
                    errors.append('robot capacity/physical-call contract failed')
                if any(row[name] for name in ('unexpected_errors', 'permit_leaks', 'safety_starvation')):
                    errors.append('robot errors, permit leak or safety starvation observed')
                if not 0 <= row['simulation_host_latency_p50_ms'] <= row['simulation_host_latency_p95_ms'] <= row['simulation_host_latency_p99_ms']:
                    errors.append('invalid robot host latency percentiles')
        return errors


def commands(args):
    rows = []
    sample = ['--', '--sample-size', str(args.iterations), '--noplot']
    if args.api or args.all:
        rows += [(['cargo', 'bench', '--locked', '--bench', name, *sample], {}) for name in ('dispatch_bench', 'agent_bench')]
    if args.memory or args.all:
        rows.append((['cargo', 'bench', '--locked', '--bench', 'memory_bench', *sample], {}))
    if args.concurrency or args.all:
        env = dict(FSQ_STRESS_METRICS='1', FSQ_ADMISSION_CONCURRENCY=str(args.concurrency_level), FSQ_ADMISSION_ITERATIONS=str(args.iterations))
        for name, extra in (('facade_rejects_at_capacity_without_claim_and_reclaims_slot', []),
                            ('facade_completes_and_reclaims_many_concurrent_runs', ['--test-threads=' + str(args.concurrency_level)])):
            rows.append((['cargo', 'test', '--locked', '-p', 'claw-runtime', '--test', 'runtime_services', name,
                          '--', '--nocapture', *extra], env))
    if args.robot_simulation:
        rows.append((['cargo', 'test', '--locked', '-p', 'claw-runtime', '--features', 'robot', '--test', 'robot_brain',
                      'robot_simulation_stress', '--', '--exact', '--nocapture', '--test-threads=1'],
                     dict(FSQ_ROBOT_SIMULATION_METRICS='1', FSQ_ROBOT_SIMULATION_ITERATIONS=str(args.iterations),
                          FSQ_ROBOT_SIMULATION_CONCURRENCY=str(args.concurrency_level))))
    return rows


@contextlib.contextmanager
def environment(values):
    previous = {name: os.environ.get(name) for name in values}
    try:
        os.environ.update(values)
        yield
    finally:
        for name, value in previous.items():
            if value is None:
                os.environ.pop(name, None)
            else:
                os.environ[name] = value


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ('api', 'memory', 'concurrency', 'robot-simulation', 'all'):
        parser.add_argument('--' + flag, action='store_true')
    parser.add_argument('--iterations', type=int, default=100)
    parser.add_argument('--concurrency-level', type=int, default=10)
    parser.add_argument('--cargo-target-dir')
    parser.add_argument('--cleanup-cargo-target', action='store_true')
    args = parser.parse_args(argv)
    if not 10 <= args.iterations <= 10000 or not 1 <= args.concurrency_level <= 256:
        parser.error('iterations must be 10..10000; concurrency-level must be 1..256')
    selected = commands(args)
    if not selected:
        parser.error('select --api, --memory, --concurrency, --robot-simulation or --all')
    run_id, started = CHECK.new_run_id(), CHECK.now()
    initial = CHECK.snapshot()
    reports = CHECK.resolve_managed_path('.sisyphus/evidence', '.sisyphus/evidence', 'stress evidence')['path']
    logs = CHECK.resolve_managed_path('.tmp/quality', '.tmp/quality', 'stress logs')['path'] / run_id
    reports.mkdir(parents=True, exist_ok=True)
    logs.mkdir(parents=True, exist_ok=False)
    if TARGET.measure(reports) >= CHECK.EVIDENCE_BUDGET_BYTES:
        raise ValueError(f'evidence is at or above the {CHECK.EVIDENCE_BUDGET_MIB} MiB limit')
    lock = next(row['Sha256'] for row in initial['lockfiles'] if row['Path'] == 'Cargo.lock')
    if not initial['stable'] or not lock or any(row['Status'] != 'Present' for row in initial['lockfiles']):
        raise ValueError('repository and both lockfiles must be readable')
    target = TARGET.resolve_target(ROOT, args.cargo_target_dir)
    ownership = TARGET.initialize(target, ROOT, initial['commit'], lock, cleanup=args.cleanup_cargo_target)
    metrics, rows, errors = Metrics(), [], []
    try:
        with environment({'CARGO_TARGET_DIR': str(target)}):
            ownership['initialBytes'] = CHECK.target_usage(ownership)['targetBytes']
            TARGET.assert_budget(ownership['initialBytes'])
            for index, (argv, extra_env) in enumerate(selected):
                step = dict(Stage='stress', Name=f'stress-{index}', Category='Software', Command=argv, Required=True,
                            RequireTestExecution=argv[1] == 'test', TestFramework='Cargo')
                with environment(extra_env):
                    row = CHECK.run_gate(step, logs / f'{index}.log')
                rows.append(row)
                for line in Path(row['LogPath']).read_text(encoding='utf-8').splitlines():
                    metrics.add(line)
                if row['Status'] != 'Pass' or row['LogTruncated']:
                    errors.append('stress command failed or evidence was truncated')
                    break
            usage = CHECK.target_usage(ownership)
            ownership['finalBytes'] = usage['targetBytes']
            TARGET.assert_budget(usage.get('combinedBytes', usage['targetBytes']))
            TARGET.finalize(ownership, ROOT, initial['commit'], lock)
    except (ValueError, OSError, KeyboardInterrupt) as error:
        errors.append(str(error) or 'stress run interrupted')
    final = CHECK.snapshot()
    stability = CHECK.repository_assessment(initial, final, [])['stable']
    if not stability:
        errors.append('repository HEAD, dirty state or lockfile hashes changed')
    errors += metrics.validate(args.iterations, args.concurrency_level, args.concurrency or args.all, args.robot_simulation)
    ordered = sorted(metrics.samples)
    percentiles = {str(p): round(ordered[max(0, math.ceil(p / 100 * len(ordered)) - 1)], 3)
                   for p in (50, 95, 99)} if len(ordered) >= args.iterations else None
    report = dict(schemaVersion=2, completed=True, runId=run_id, runStartedUtc=started,
                  status='FAIL' if errors else 'PASS', repositoryStable=stability, initialRepository=initial,
                  finalRepository=final, cargoTarget=ownership, commands=rows, errors=errors,
                  iterations=args.iterations, concurrency=args.concurrency_level,
                  admissionSamples=len(ordered), admissionPercentilesMs=percentiles, admissionMetrics=metrics.admissions,
                  criterionMediansMs=metrics.medians, robotSimulationMetrics=metrics.robots)
    payload = (json.dumps(report, ensure_ascii=False, indent=2) + '\n').encode('utf-8')
    if TARGET.measure(reports) + len(payload) >= CHECK.EVIDENCE_BUDGET_BYTES:
        raise ValueError('stress report exceeds evidence capacity; logs preserved')
    destination = reports / ('stress-test-' + run_id + '.json')
    with destination.open('xb') as stream:
        stream.write(payload)
    if args.cleanup_cargo_target and not errors:
        TARGET.remove_owned(target, ROOT)
    print('Stress report:', destination)
    return 1 if errors else 0


if __name__ == '__main__':
    try:
        raise SystemExit(main())
    except (ValueError, OSError) as error:
        print(error, file=sys.stderr)
        raise SystemExit(1)
