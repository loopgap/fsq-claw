"""Exercise bounded-runner lifecycles without launching Docker or Cargo."""
import importlib.util
import json
from pathlib import Path
import runpy
import shutil
import signal
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location('mainline_run', ROOT / 'scripts/mainline-run.py')
runner = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(runner)


class RunnerTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.out = self.root / '.sisyphus/evidence/task-r1'
        self.out.mkdir(parents=True)
        self.prefix = 'example'
        self.command = ['cargo', 'test', '--locked', '-p', 'claw-runtime', '--lib']
        self.coverage = self.out / 'baseline.json'
        runner.save(self.coverage, dict(rows=[dict(name='runtime-check', registeredCommand=self.command)]))
        self.board_path = self.root / 'board.json'
        runner.save(self.board_path, dict(activeBatch=dict(taskId='task-r1',
            requiredCoverage=self.coverage.relative_to(self.root).as_posix())))
        self.spec_path = self.out / (self.prefix + '.spec.json')
        self.spec = dict(command=self.command, registration=dict(name='runtime-check', command=self.command),
            extraMounts=['type=bind,src=fixture,dst=/fixture,readonly'], extraEnvironment=['HOME=/tmp'])
        self.write_spec()
        self.original_argv = ['docker', '--config', 'fixture-config', 'run', '--rm', '--name', 'old-name',
            '--network', 'none', '--cpus', '2', '--memory', '4g', '--pids-limit', '256', '--read-only',
            '--mount', 'type=bind,src=fixture-cache,dst=/control,readonly',
            '--mount', 'type=volume,src=fixture-verification-cache,dst=/native,readonly,volume-nocopy',
            runner.IMAGE, 'python', '-B', '/repo/scripts/verification-cache.py', 'run', '--control', '/control',
            '--native', '/native', '--', 'cargo', 'check', '--locked']
        runner.save(self.out / 'rust-plan.json', dict(minimal=dict(argv=self.original_argv)))
        runner.save(self.out / 'retirement-completed.json', {})
        self.snapshot = dict(head='test-head', status='dirty', sources={}, indexEntriesSha256='test-index')
        self.measurement = dict(withinBudget=True, actualBytes=runner.STOP - 1,
                                combinedBytes=runner.STOP - 1, budgetBytes=runner.BUDGET)
        self.client = mock.Mock(pid=111)
        self.client.poll.return_value = 0
        self.client.wait.return_value = 0

    def write_spec(self):
        self.spec_path.write_text(json.dumps(self.spec), encoding='utf-8')

    def execute(self, allow_cache_over_budget=False, **patches):
        arguments = dict(baseline=mock.Mock(return_value=self.snapshot),
            outside_measure=mock.Mock(return_value=self.measurement),
            invoke=mock.Mock(return_value=dict(exitCode=0, stdout='', stderr='')),
            publish_test_evidence=mock.Mock(return_value=True))
        arguments.update(patches)
        with mock.patch.multiple(runner, **arguments), mock.patch.object(runner.subprocess, 'Popen',
                return_value=self.client) as start:
            code = runner.run(self.root, self.board_path, self.prefix, allow_cache_over_budget)
            self.start_call = start.call_args
            return code

    def receipt(self, suffix='-result.json'):
        return runner.load(self.out / (self.prefix + suffix))

    def test_baseline_reuses_quality_source_snapshot_without_changing_its_shape(self):
        snapshot = dict(head='current-head', status='## branch\n', sources={'source.py': 'a' * 64},
                        indexEntriesSha256='b' * 64)
        capture = mock.Mock(return_value=snapshot)
        module = mock.Mock(source_snapshot=capture)
        spec = mock.Mock()
        with mock.patch.object(runner.importlib.util, 'spec_from_file_location', return_value=spec) as load, \
                mock.patch.object(runner.importlib.util, 'module_from_spec', return_value=module), \
                mock.patch.object(runner.runpy, 'run_path', side_effect=AssertionError('nested runpy capture')):
            self.assertEqual(runner.baseline(self.root), snapshot)
        load.assert_called_once_with('mainline_source_snapshot', ROOT / 'scripts/quality-check.py')
        spec.loader.exec_module.assert_called_once_with(module)
        capture.assert_called_once_with(self.root)

    def test_prepare_preserves_registered_argv_resources_and_cache(self):
        out, _, spec, argv, owner = runner.prepare(self.root, self.board_path, self.prefix)
        self.assertEqual(self.out, out)
        self.assertEqual(self.command, argv[-len(self.command):])
        for option in ('--network', '--cpus', '--memory', '--pids-limit'):
            self.assertEqual(self.original_argv[self.original_argv.index(option) + 1], argv[argv.index(option) + 1])
        self.assertIn('--read-only', argv)
        self.assertIn(runner.OWNER_LABEL + '=' + owner, argv)
        self.assertEqual(self.spec, spec)
        self.assertEqual(28_000_000_000, runner.BUDGET)
        self.assertEqual(27_932_891_136, runner.STOP)
        self.assertEqual(runner.BUDGET - 64 * 1024**2, runner.STOP)

    def test_quality_and_verification_cache_budgets_match(self):
        quality = runpy.run_path(str(ROOT / 'scripts/quality-check.py'))
        target = runpy.run_path(str(ROOT / 'scripts/quality-target.py'))
        container = runpy.run_path(str(ROOT / 'scripts/quality-container.py'))
        guard = runpy.run_path(str(ROOT / 'scripts/verification-cache.py'))
        budgets = (quality['CARGO_TARGET_BUDGET'], target['BUDGET'],
                   container['CACHE_BUDGET'], guard['BUDGET'], runner.BUDGET)
        self.assertEqual((28_000_000_000,) * len(budgets), budgets)
        target['assert_budget'](28_000_000_000)
        with self.assertRaises(ValueError):
            target['assert_budget'](28_000_000_001)
        guard['within_budget'](28_000_000_000)
        with self.assertRaises(ValueError):
            guard['within_budget'](28_000_000_001)

    def test_execution_argv_defaults_writable_home_without_spec_environment(self):
        spec = dict(self.spec, extraEnvironment=[])
        argv = runner.execution_argv(self.root, self.out, self.prefix,
            dict(minimal=dict(argv=self.original_argv)), spec, 'owner')
        self.assertEqual(1, argv.count('HOME=/tmp'))
        home_index = argv.index('HOME=/tmp')
        self.assertEqual('-e', argv[home_index - 1])

    def test_execution_argv_does_not_duplicate_explicit_writable_home(self):
        argv = runner.execution_argv(self.root, self.out, self.prefix,
            dict(minimal=dict(argv=self.original_argv)), self.spec, 'owner')
        self.assertEqual(1, argv.count('HOME=/tmp'))

    def test_sampler_reuses_registered_cache_mount_sources(self):
        argv = list(self.original_argv)
        argv[argv.index('type=bind,src=fixture-cache,dst=/control,readonly')] = (
            'type=bind,src=D:/explicit-cache,dst=/control,readonly')
        argv[argv.index('type=volume,src=fixture-verification-cache,dst=/native,readonly,volume-nocopy')] = (
            'type=volume,src=explicit-verification-cache,dst=/native,readonly,volume-nocopy')
        argv.extend(['--mount', 'type=bind,src=command-option,dst=/control,readonly'])
        with mock.patch.object(runner, 'invoke', return_value=dict(exitCode=0,
                stdout='{"combinedBytes":1}', stderr='')) as invoke:
            self.assertEqual({'combinedBytes': 1}, runner.outside_measure(self.root, argv))
        measured = invoke.call_args.args[0]
        self.assertEqual(argv[:argv.index('run')], measured[:len(argv[:argv.index('run')])])
        self.assertIn('type=bind,src=D:/explicit-cache,dst=/control,readonly', measured)
        self.assertIn('type=volume,src=explicit-verification-cache,dst=/native,readonly,volume-nocopy', measured)
        self.assertNotIn('type=bind,src=command-option,dst=/control,readonly', measured)
        self.assertNotIn('D:/Destop/test/fsq-claw-build-cache', measured)
        self.assertNotIn('fsq-claw-verify-cache', measured)

    def test_sampler_rejects_ambiguous_or_writable_cache_mounts(self):
        for mounts in (
            ['type=bind,src=one,dst=/control,readonly',
             'type=bind,src=two,dst=/control,readonly',
             'type=volume,src=native,dst=/native,readonly'],
            ['type=bind,src=control,dst=/control',
             'type=volume,src=native,dst=/native,readonly'],
        ):
            with self.subTest(mounts=mounts):
                argv = [value for value in self.original_argv if not (
                    value == '--mount' or value.startswith('type=bind,src=fixture-cache') or
                    value.startswith('type=volume,src=fixture-verification-cache'))]
                image = argv.index(runner.IMAGE)
                argv[image:image] = [argument for mount in mounts for argument in ('--mount', mount)]
                with mock.patch.object(runner, 'invoke') as invoke:
                    with self.assertRaisesRegex(ValueError, 'Registered cache mounts'):
                        runner.outside_measure(self.root, argv)
                invoke.assert_not_called()

    def test_consumer_check_uses_registered_native_cache_volume(self):
        invoke = mock.Mock(return_value=dict(exitCode=0, stdout='', stderr=''))
        self.assertEqual(0, self.execute(invoke=invoke))
        self.assertEqual(self.original_argv[:self.original_argv.index('run')] +
            ['ps', '-a', '--filter', 'volume=fixture-verification-cache',
             '--format', '{{.ID}} {{.Names}}'], invoke.call_args.args[0])

    def test_command_mismatch_is_rejected_before_any_process_or_snapshot(self):
        self.spec['command'] = ['cargo', 'clean']
        self.write_spec()
        with mock.patch.object(runner, 'baseline') as snapshot, mock.patch.object(runner.subprocess, 'Popen') as start:
            with self.assertRaisesRegex(ValueError, 'exact registered command'):
                runner.run(self.root, self.board_path, self.prefix)
        snapshot.assert_not_called()
        start.assert_not_called()
        self.assertFalse((self.out / (self.prefix + '-contract.json')).exists())

    def register_new_baseline(self):
        self.spec['extraMounts'] = ['type=bind,src=' + (self.root / source).as_posix() + ',dst=' + destination
            for source, destination in (
                ('.tmp', '/repo/.tmp'),
                ('.sisyphus/evidence', '/repo/.sisyphus/evidence'))]
        self.write_spec()
        snapshot_path = self.out / 'source-snapshot.json'
        runner.save(snapshot_path, self.snapshot)
        history = self.out / 'history-board.json'
        seed = self.out / 'seed.json'
        runner.save(history, dict(head='old-head'))
        runner.save(seed, {})
        def reference(path):
            return dict(path=path.relative_to(self.root).as_posix(), sha256=runner.sha(path))
        coverage = dict(kind='mainline-baseline', schemaVersion=1, head='test-head',
            rows=[dict(name='runtime-check', registeredCommand=self.command)],
            sourceSnapshot=reference(snapshot_path), seed=reference(seed), history=reference(history),
            executionEnvironment=dict(plan=reference(self.out / 'rust-plan.json'),
                retirement=reference(self.out / 'retirement-completed.json')))
        self.coverage.write_text(json.dumps(coverage), encoding='utf-8')
        board = runner.load(self.board_path)
        board['head'] = 'test-head'
        board['activeBatch']['workflow'] = dict(config=dict(
            evidenceDir=self.out.relative_to(self.root).as_posix(),
            baseline=self.coverage.relative_to(self.root).as_posix(), baselineSha256=runner.sha(self.coverage)))
        self.board_path.write_text(json.dumps(board), encoding='utf-8')
        return coverage

    def test_new_baseline_binds_references_and_keeps_same_source_snapshot(self):
        environment = self.root / '.sisyphus/evidence/environment'
        environment.mkdir()
        argv = list(self.original_argv)
        argv[argv.index(runner.IMAGE):argv.index(runner.IMAGE)] = [
            '--mount', 'type=bind,src=old-evidence,dst=/evidence']
        (environment / 'rust-plan.json').write_text(json.dumps(dict(minimal=dict(argv=argv))), encoding='utf-8')
        (environment / 'retirement-completed.json').write_text('{}', encoding='utf-8')
        coverage = self.register_new_baseline()
        for key, name in (('plan', 'rust-plan.json'), ('retirement', 'retirement-completed.json')):
            (self.out / name).unlink()
            coverage['executionEnvironment'][key] = dict(path=(environment / name).relative_to(self.root).as_posix(),
                sha256=runner.sha(environment / name))
        self.coverage.write_text(json.dumps(coverage), encoding='utf-8')
        board = runner.load(self.board_path)
        board['activeBatch']['workflow']['config']['baselineSha256'] = runner.sha(self.coverage)
        self.board_path.write_text(json.dumps(board), encoding='utf-8')
        old_plan = (environment / 'rust-plan.json').read_bytes()
        with mock.patch.object(runner, 'baseline', return_value=self.snapshot):
            prepared = runner.prepare(self.root, self.board_path, self.prefix)[3]
        self.assertIn('type=bind,src=' + self.out.as_posix() + ',dst=/evidence', prepared)
        self.assertEqual(0, self.execute())
        self.assertEqual(self.snapshot, self.receipt('-source-before.json'))
        self.assertEqual(self.snapshot, self.receipt('-source-after.json'))
        self.assertEqual(runner.sha(self.coverage), self.receipt('-contract.json')['baselineCoverageSha256'])
        self.assertEqual(old_plan, (environment / 'rust-plan.json').read_bytes())
        temp_mount = 'type=bind,src=' + (self.root / '.tmp').as_posix() + ',dst=/repo/.tmp'
        self.assertEqual(1, prepared.count(temp_mount))
        for mount in self.spec['extraMounts']:
            self.assertIn(mount, prepared)
        self.assertIn('HOME=/tmp', prepared)

    def test_new_baseline_adds_writable_workspace_temp_mount(self):
        self.register_new_baseline()
        self.spec['extraMounts'] = [mount for mount in self.spec['extraMounts']
            if not mount.endswith(',dst=/repo/.tmp')]
        self.write_spec()
        with mock.patch.object(runner, 'baseline', return_value=self.snapshot):
            prepared = runner.prepare(self.root, self.board_path, self.prefix)[3]
        temp_mount = 'type=bind,src=' + (self.root / '.tmp').as_posix() + ',dst=/repo/.tmp'
        self.assertEqual(1, prepared.count(temp_mount))

    def test_new_baseline_rejects_source_cache_and_foreign_mount_overrides(self):
        self.register_new_baseline()
        invalid = ['type=bind,src=foreign,dst=' + destination
                   for destination in ('/repo', '/repo/crates', '/repo/scripts', '/cargo', '/target')]
        invalid.extend([self.spec['extraMounts'][0] + ',readonly',
                        self.spec['extraMounts'][0].replace(self.root.as_posix(), '/foreign')])
        for mount in invalid:
            with self.subTest(mount=mount):
                self.spec['extraMounts'] = [mount]
                self.write_spec()
                with self.assertRaisesRegex(ValueError, 'unique registered output overlays'):
                    self.execute()
                self.assertFalse((self.out / (self.prefix + '-source-before.json')).exists())

    def test_new_baseline_rejects_environment_overrides_and_duplicate_overlays(self):
        self.register_new_baseline()
        original_mounts = list(self.spec['extraMounts'])
        cases = [('extraMounts', [original_mounts[0], original_mounts[0]])]
        cases.extend(('extraEnvironment', environment) for environment in (
            ['HOME=/tmp', 'HOME=/tmp'], ['HOME=/other'], ['RUSTFLAGS=--cfg changed'],
            ['RUSTC_WRAPPER=/tmp/wrapper'], ['CARGO_HOME=/other'], ['CARGO_TARGET_DIR=/other'],
            ['PATH=/tmp'], ['LD_PRELOAD=/tmp/library.so']))
        for field, value in cases:
            with self.subTest(field=field, value=value):
                self.spec.update(extraMounts=original_mounts, extraEnvironment=['HOME=/tmp'])
                self.spec[field] = value
                self.write_spec()
                with mock.patch.object(runner, 'baseline', return_value=self.snapshot), \
                        mock.patch.object(runner.subprocess, 'Popen') as start:
                    with self.assertRaisesRegex(ValueError, 'Extra mounts|Extra environment'):
                        runner.run(self.root, self.board_path, self.prefix)
                start.assert_not_called()
                self.assertFalse((self.out / (self.prefix + '-source-before.json')).exists())

    def test_new_baseline_rejects_reference_and_source_drift_before_attempt(self):
        coverage = self.register_new_baseline()
        for name in ('sourceSnapshot', 'seed', 'history', 'plan', 'retirement', 'source'):
            with self.subTest(input=name):
                path = None
                if name != 'source':
                    reference = (coverage['executionEnvironment'][name] if name in ('plan', 'retirement')
                                 else coverage[name])
                    path = self.root / reference['path']
                    original = path.read_bytes()
                    path.write_bytes(b'{"tampered":true}\n')
                try:
                    changed = dict(self.snapshot, status='changed') if name == 'source' else self.snapshot
                    with mock.patch.object(runner, 'baseline', return_value=changed), \
                            mock.patch.object(runner.subprocess, 'Popen') as start:
                        with self.assertRaisesRegex(ValueError, 'reference changed|snapshot differs'):
                            runner.run(self.root, self.board_path, self.prefix)
                    start.assert_not_called()
                    self.assertFalse((self.out / (self.prefix + '-source-before.json')).exists())
                finally:
                    if path is not None:
                        path.write_bytes(original)

    def test_new_baseline_rejects_wrong_config_hash_and_outside_reference(self):
        self.register_new_baseline()
        with self.coverage.open('a', encoding='utf-8') as stream:
            stream.write('\n')
        with self.assertRaisesRegex(ValueError, 'baseline hash'):
            runner.prepare(self.root, self.board_path, self.prefix)
        coverage = runner.load(self.coverage)
        coverage['history']['path'] = '../outside.json'
        self.coverage.write_text(json.dumps(coverage), encoding='utf-8')
        board = runner.load(self.board_path)
        board['activeBatch']['workflow']['config']['baselineSha256'] = runner.sha(self.coverage)
        self.board_path.write_text(json.dumps(board), encoding='utf-8')
        with self.assertRaises(ValueError):
            runner.prepare(self.root, self.board_path, self.prefix)

    def test_forged_registration_does_not_authorize_unregistered_actual_command(self):
        self.spec['registration'] = dict(name='unknown', command=self.command)
        self.write_spec()
        with self.assertRaisesRegex(ValueError, 'exact registered command'):
            runner.prepare(self.root, self.board_path, self.prefix)

    def test_normal_terminal_receipts_keep_original_schema(self):
        self.assertEqual(0, self.execute())
        process, result, contract = self.receipt('-process.json'), self.receipt(), self.receipt('-contract.json')
        self.assertTrue(process['clientTerminated'])
        self.assertTrue(result['sourceStable'])
        self.assertEqual(('Pass', 0, None), (result['result'], result['exitCode'], result['stopReason']))
        self.assertFalse(result['cacheBudgetWaived'])
        self.assertTrue(result['withinBudget'])
        self.assertFalse(contract['cacheBudgetWaived'])
        guard = self.start_call.args[0].index('/repo/scripts/verification-cache.py')
        separator = self.start_call.args[0].index('--', guard + 2)
        self.assertNotIn('--allow-over-budget', self.start_call.args[0][guard + 2:separator])
        self.assertTrue(result['registeredCommandActuallyStarted'])
        self.assertEqual(runner.sha(self.out / (self.prefix + '-source-before.json')), contract['sourceBeforeSha256'])
        self.assertEqual(900, contract['timeLimitSeconds'])
        self.assertEqual(3, contract['sampleIntervalSeconds'])
        self.assertEqual('independent-read-only-container', contract['samplingMode'])
        with self.assertRaisesRegex(ValueError, 'already has an execution attempt'):
            runner.prepare(self.root, self.board_path, self.prefix)

    def test_natural_container_exit_does_not_invalidate_independent_sample(self):
        self.client.poll.side_effect = [None, None, 0]
        measure = mock.Mock(side_effect=[dict(self.measurement), dict(self.measurement), dict(self.measurement)])
        commands = mock.Mock(return_value=dict(exitCode=0, stdout='', stderr=''))
        with mock.patch.object(runner.time, 'sleep') as sleep, mock.patch.object(runner, 'print'), \
                mock.patch.object(runner, 'stop_owned') as stop:
            self.assertEqual(0, self.execute(outside_measure=measure, invoke=commands))
        stop.assert_not_called()
        sleep.assert_called_once_with(3)
        self.assertEqual([mock.call(self.root, self.start_call.args[0])] * 3, measure.call_args_list)
        self.assertTrue(all('exec' not in call.args[0] for call in commands.call_args_list))
        self.assertEqual(1, len(self.receipt()['samples']))
        self.assertEqual([], self.receipt()['sampleFailures'])
        self.assertEqual(('Pass', 0, None), (self.receipt()['result'], self.receipt()['exitCode'], self.receipt()['stopReason']))

    def test_independent_sampler_fault_still_stops_main_task_and_fails(self):
        self.client.poll.return_value = None
        measure = mock.Mock(side_effect=[dict(self.measurement), RuntimeError('measurement exit 137'), dict(self.measurement)])
        with mock.patch.object(runner.time, 'sleep'), \
                mock.patch.object(runner, 'stop_owned', return_value=dict(containerStopped=True)) as stop:
            self.assertEqual(1, self.execute(outside_measure=measure))
        contract = self.receipt('-contract.json')
        stop.assert_called_once_with(self.original_argv[:3], 'fsq-claw-example',
            contract['containerOwner'], immediate=False)
        result = self.receipt()
        self.assertEqual(('Fail', 0, 'SamplerFailed'), (result['result'], result['exitCode'], result['stopReason']))
        self.assertEqual('measurement exit 137', result['sampleFailures'][0]['error'])

    def test_independent_sample_budget_stop_remains_immediate(self):
        self.client.poll.return_value = None
        reached = dict(self.measurement, actualBytes=runner.STOP, combinedBytes=runner.STOP)
        measure = mock.Mock(side_effect=[dict(self.measurement), reached, dict(self.measurement)])
        with mock.patch.object(runner.time, 'sleep'), mock.patch.object(runner, 'print'), \
                mock.patch.object(runner, 'stop_owned', return_value=dict(containerStopped=True)) as stop:
            self.assertEqual(1, self.execute(outside_measure=measure))
        self.assertTrue(stop.call_args.kwargs['immediate'])
        self.assertEqual('StoppedByBudgetObservation', self.receipt()['stopReason'])
        self.assertEqual(runner.STOP, self.receipt()['observedPeakBytes'])

    def test_default_preflight_still_rejects_over_budget_before_container_start(self):
        over_budget = dict(self.measurement, withinBudget=False,
                           actualBytes=runner.BUDGET + 1, combinedBytes=runner.BUDGET + 1,
                           budgetBytes=runner.BUDGET)
        with mock.patch.multiple(runner, baseline=mock.Mock(return_value=self.snapshot),
                                 invoke=mock.Mock(return_value=dict(exitCode=0, stdout='', stderr='')),
                                 outside_measure=mock.Mock(return_value=over_budget)), \
             mock.patch.object(runner.subprocess, 'Popen') as start:
            with self.assertRaisesRegex(ValueError, 'existing stop threshold'):
                runner.run(self.root, self.board_path, self.prefix)
        start.assert_not_called()

    def test_explicit_cache_waiver_records_overage_and_keeps_time_bound_and_pass_scope(self):
        self.client.poll.side_effect = [None, None, 0]
        over_budget = dict(self.measurement, withinBudget=False,
                           actualBytes=runner.BUDGET + 123, combinedBytes=runner.BUDGET + 123,
                           budgetBytes=runner.BUDGET)
        measure = mock.Mock(return_value=over_budget)
        with mock.patch.object(runner.time, 'sleep') as sleep, mock.patch.object(runner, 'print'), \
                mock.patch.object(runner, 'stop_owned') as stop:
            self.assertEqual(0, self.execute(allow_cache_over_budget=True, outside_measure=measure))
        contract = self.receipt('-contract.json')
        process = self.receipt('-process.json')
        result = self.receipt()
        self.assertTrue(contract['cacheBudgetWaived'])
        self.assertEqual(900, contract['timeLimitSeconds'])
        self.assertIsNone(contract['sampleIntervalSeconds'])
        self.assertEqual('preflight-postflight-read-only-container', contract['samplingMode'])
        self.assertIn('does not establish budget compliance', contract['limitation'])
        self.assertIn('not an instantaneous peak guarantee', contract['limitation'])
        self.assertTrue(process['cacheBudgetWaived'])
        self.assertTrue(result['cacheBudgetWaived'])
        self.assertFalse(result['withinBudget'])
        self.assertEqual(over_budget, result['pre'])
        self.assertEqual(over_budget, result['post'])
        self.assertEqual([], result['samples'])
        self.assertEqual(runner.BUDGET + 123, result['pre']['actualBytes'])
        self.assertEqual(runner.BUDGET, result['post']['budgetBytes'])
        self.assertEqual(runner.BUDGET + 123, result['observedPeakBytes'])
        self.assertEqual('Pass', result['result'])
        self.assertIn('UNVERIFIED', result['certification'])
        self.assertIn('budget conformance was not established', result['certification'])
        stop.assert_not_called()
        sleep.assert_called_once_with(3)
        self.assertEqual(2, measure.call_count)
        command = self.start_call.args[0]
        guard = command.index('/repo/scripts/verification-cache.py')
        separator = command.index('--', guard + 2)
        self.assertEqual(['--control', '/control', '--native', '/native', '--allow-over-budget'],
                         command[guard + 2:separator])
        self.assertEqual(['cargo', 'test', '--locked', '-p', 'claw-runtime', '--lib'],
                         command[separator + 1:])

    def test_cache_waiver_keeps_wall_clock_stop_without_periodic_scans(self):
        self.client.poll.return_value = None
        measure = mock.Mock(return_value=self.measurement)
        with mock.patch.object(runner.time, 'sleep') as sleep, \
                mock.patch.object(runner.time, 'monotonic', side_effect=[0, 900, 900, 900]), \
                mock.patch.object(runner, 'stop_owned', return_value=dict(containerStopped=True)) as stop:
            self.assertEqual(1, self.execute(allow_cache_over_budget=True, outside_measure=measure))
        sleep.assert_called_once_with(3)
        stop.assert_called_once()
        self.assertFalse(stop.call_args.kwargs['immediate'])
        self.assertEqual(2, measure.call_count)
        self.assertEqual('StoppedByTimeBound', self.receipt()['stopReason'])
        self.assertEqual([], self.receipt()['samples'])

    def test_cache_waiver_keeps_cancellation_and_real_postflight(self):
        self.client.poll.return_value = None
        self.client.wait.return_value = 137
        measure = mock.Mock(return_value=self.measurement)
        with mock.patch.object(runner.time, 'sleep', side_effect=KeyboardInterrupt), \
                mock.patch.object(runner, 'stop_owned', return_value=dict(containerStopped=True)) as stop:
            self.assertEqual(130, self.execute(allow_cache_over_budget=True, outside_measure=measure))
        stop.assert_called_once()
        self.client.wait.assert_called_once_with(timeout=60)
        self.assertEqual(2, measure.call_count)
        self.assertEqual('Interrupted', self.receipt()['stopReason'])
        self.assertEqual(self.measurement, self.receipt()['post'])
        self.assertEqual([], self.receipt()['samples'])

    def test_budget_waiver_is_off_by_default_and_explicit_at_cli(self):
        with mock.patch.object(runner, 'repository_path', return_value=self.board_path), \
             mock.patch.object(runner, 'run', return_value=0) as run:
            self.assertEqual(0, runner.main(['--board', str(self.board_path),
                                             '--allow-cache-over-budget', self.prefix]))
        self.assertTrue(run.call_args.args[3])
        with mock.patch.object(runner, 'repository_path', return_value=self.board_path), \
             mock.patch.object(runner, 'run', return_value=0) as run:
            self.assertEqual(0, runner.main([self.prefix]))
        self.assertFalse(run.call_args.args[3])

    def test_direct_cargo_merges_at_process_boundary_and_proof_failure_keeps_outer(self):
        producer = mock.Mock(return_value=False)
        self.assertEqual(1, self.execute(publish_test_evidence=producer))
        self.assertEqual(subprocess.STDOUT, self.start_call.kwargs['stderr'])
        self.assertEqual('merged-at-process', self.receipt('-contract.json')['captureMode'])
        producer.assert_called_once_with(self.root, self.out, self.prefix)
        self.assertEqual(('Pass', 0), (self.receipt()['result'], self.receipt()['exitCode']))

    def make_proof_fixture(self, failed=False, missing=False):
        source_names = ('scripts/mainline-run.py', 'scripts/mainline-test-evidence.py',
            'scripts/quality-test-evidence.py', 'scripts/quality-gates.json', 'scripts/quality-plan.py')
        for name in source_names:
            target = self.root / name
            target.parent.mkdir(exist_ok=True)
            shutil.copyfile(ROOT / name, target)
        self.snapshot['sources'] = {name: runner.sha(self.root / name) for name in source_names}
        runner.save(self.out / (self.prefix + '-source-before.json'), self.snapshot)
        runner.save(self.out / (self.prefix + '-source-after.json'), self.snapshot)
        sections = [
            ('tests/runtime_services.rs', 'runtime_services', ['a']),
            ('unittests src/lib.rs', 'claw_runtime', ['graph::tests::a', 'backup::tests::b']),
            ('unittests src/lib.rs', 'claw_config', ['preimage_a']),
            ('unittests src/lib.rs', 'claw_tools', ['overwrite_retains_exact_preimage_backup', 'audit::a']),
            ('tests/anti_regression_test.rs', 'anti_regression_test', ['security_a']),
            ('unittests src/lib.rs', 'claw_sandbox', ['a']),
        ]
        lines = []
        for kind, binary, names in sections:
            if missing and binary == 'claw_sandbox':
                continue
            lines.extend([f'Running {kind} (/target/debug/deps/{binary}-abcd)', f'running {len(names)} tests'])
            lines.extend(f'test {name} ... ok' for name in names)
            lines.append(f'test result: ok. {len(names)} passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s')
        # A next target's stderr header may arrive before the previous stdout tally.
        index = next(i for i, line in enumerate(lines) if 'claw_config-abcd' in line)
        lines[index - 1], lines[index] = lines[index], lines[index - 1]
        (self.out / (self.prefix + '.stdout')).write_text('\n'.join(lines) + '\n', encoding='utf-8')
        (self.out / (self.prefix + '.stderr')).write_bytes(b'')
        outer = dict(registration=dict(name='test-workspace', command=['cargo', 'test', '--locked', '--workspace', '--no-fail-fast']),
            sourceStable=True, stopReason=None, post=dict(withinBudget=True), registeredCommandActuallyStarted=True,
            result='Fail' if failed else 'Pass', exitCode=101 if failed else 0,
            stdoutSha256=runner.sha(self.out / (self.prefix + '.stdout')),
            stderrSha256=runner.sha(self.out / (self.prefix + '.stderr')))
        runner.save(self.out / (self.prefix + '-result.json'), outer)
        runner.save(self.out / (self.prefix + '-contract.json'), dict(captureMode='merged-at-process',
            sourceBeforeSha256=runner.sha(self.out / (self.prefix + '-source-before.json'))))

    def run_python_parser(self):
        return subprocess.run([sys.executable, '-B', str(ROOT / 'scripts/mainline-test-evidence.py'),
            '--root', str(self.root), '--evidence-directory', str(self.out), '--prefix', self.prefix],
            capture_output=True, text=True, encoding='utf-8', timeout=30)

    def test_python_helper_binds_workspace_specs_and_interleaved_sections(self):
        self.make_proof_fixture()
        parsed = self.run_python_parser()
        self.assertEqual(0, parsed.returncode, parsed.stderr)
        proof = json.loads(parsed.stdout)
        self.assertTrue(proof['passed'])
        self.assertEqual(8, proof['executedTests'])
        self.assertEqual(6, proof['completeParentSummaries'])
        self.assertEqual('merged-at-process', proof['captureMode'])
        attribution = proof['workspaceAttribution']
        self.assertEqual('scripts/quality-gates.json', attribution['registrySource'])
        self.assertEqual(self.snapshot['sources']['scripts/quality-gates.json'], attribution['registrySha256'])
        self.assertEqual(self.snapshot['sources']['scripts/quality-plan.py'], attribution['plannerSha256'])
        self.assertEqual(8, len(attribution['rows']))
        self.assertEqual(runner.sha(self.out / (self.prefix + '-result.json')), attribution['runIdentity'])
        self.assertEqual(proof['stdoutSha256'], attribution['logSha256'])
        rows = {row['name']: row for row in attribution['rows']}
        self.assertEqual('graph::tests', rows['graph-recovery-contract']['spec']['Filter'])
        self.assertEqual(2, rows['graph-recovery-contract']['section']['ExecutedTests'])
        self.assertEqual(1, rows['graph-recovery-contract']['section']['FilterMatches'])

    def test_python_helper_preserves_parent_fail_and_missing_section(self):
        self.make_proof_fixture(failed=True, missing=True)
        parsed = self.run_python_parser()
        self.assertEqual(0, parsed.returncode, parsed.stderr)
        proof = json.loads(parsed.stdout)
        self.assertFalse(proof['passed'])
        rows = {row['name']: row for row in proof['workspaceAttribution']['rows']}
        self.assertIsNone(rows['sandbox-boundary-contract']['section'])
        self.assertEqual('Fail', self.receipt()['result'])

    def test_python_helper_rejects_log_tamper_and_unstable_terminal(self):
        self.make_proof_fixture()
        (self.out / (self.prefix + '.stdout')).write_text('changed', encoding='utf-8')
        parsed = self.run_python_parser()
        self.assertNotEqual(0, parsed.returncode)
        self.assertIn('input hash changed', parsed.stderr)

    def test_python_helper_rejects_catalog_source_drift(self):
        self.make_proof_fixture()
        with (self.root / 'scripts/quality-gates.json').open('a', encoding='utf-8') as stream:
            stream.write('\n')
        parsed = self.run_python_parser()
        self.assertNotEqual(0, parsed.returncode)
        self.assertIn('Proof source changed: scripts/quality-gates.json', parsed.stderr)

    def test_python_helper_rejects_planner_source_drift(self):
        self.make_proof_fixture()
        with (self.root / 'scripts/quality-plan.py').open('a', encoding='utf-8') as stream:
            stream.write('\n')
        parsed = self.run_python_parser()
        self.assertNotEqual(0, parsed.returncode)
        self.assertIn('Proof source changed: scripts/quality-plan.py', parsed.stderr)

    def test_python_proof_matches_legacy_helper_schema_and_workspace_attribution(self):
        self.make_proof_fixture()
        python_result = self.run_python_parser()
        self.assertEqual(0, python_result.returncode, python_result.stderr)
        python_proof = json.loads(python_result.stdout)
        outer_sha = runner.sha(self.out / (self.prefix + '-result.json'))
        stdout_sha = runner.sha(self.out / (self.prefix + '.stdout'))
        stderr_sha = runner.sha(self.out / (self.prefix + '.stderr'))
        legacy_schema_fixture = {
            'schemaVersion': 1,
            'name': 'test-workspace',
            'command': ['cargo', 'test', '--locked', '--workspace', '--no-fail-fast'],
            'parser': 'scripts/quality-test-evidence.py:test_execution_evidence',
            'parserSha256': self.snapshot['sources']['scripts/quality-test-evidence.py'],
            'helperSha256': self.snapshot['sources']['scripts/mainline-test-evidence.py'],
            'outerResultSha256': outer_sha,
            'stdoutSha256': stdout_sha,
            'stderrSha256': stderr_sha,
            'captureMode': 'merged-at-process',
            'logPath': '.sisyphus/evidence/task-r1/example.stdout',
            'logSha256': stdout_sha,
            'runningTests': 8,
            'executedTests': 8,
            'completeParentSummaries': 6,
            'testSummaries': [
                'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s',
                'test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s',
                'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s',
                'test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s',
                'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s',
                'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s',
            ],
            'passed': True,
            'scope': 'Python Cargo global nonzero-execution parser on a terminal merged FD log. Global tallies may include child summaries; workspace attribution uses the section parser. No product command rerun.',
        }
        self.assertEqual(legacy_schema_fixture, {key: python_proof[key] for key in legacy_schema_fixture})
        self.assertEqual(set(legacy_schema_fixture) | {'workspaceAttribution'}, set(python_proof))
        attribution = python_proof['workspaceAttribution']
        self.assertEqual({
            'sourceGate': 'test-workspace', 'registrySource': 'scripts/quality-gates.json',
            'registrySha256': self.snapshot['sources']['scripts/quality-gates.json'],
            'plannerSource': 'scripts/quality-plan.py',
            'plannerSha256': self.snapshot['sources']['scripts/quality-plan.py'],
            'runIdentity': outer_sha, 'logPath': legacy_schema_fixture['logPath'],
            'logSha256': stdout_sha,
        }, {key: attribution[key] for key in ('sourceGate', 'registrySource', 'registrySha256',
            'plannerSource', 'plannerSha256', 'runIdentity', 'logPath', 'logSha256')})
        rows = {row['name']: row for row in attribution['rows']}
        self.assertEqual({'graph-recovery-contract', 'state-backup-contract',
            'runtime-services-recovery-contract', 'config-preimage-contract',
            'file-preimage-contract', 'security-boundary-contract',
            'sandbox-boundary-contract', 'audit-chain-contract'}, set(rows))
        self.assertEqual({'SourceGate': 'test-workspace', 'SectionKind': 'unittests src/lib.rs',
            'SectionBin': 'claw_runtime', 'Filter': 'graph::tests', 'RequiredTests': []},
            rows['graph-recovery-contract']['spec'])
        self.assertEqual({'SectionHeader': 'Running unittests src/lib.rs (/target/debug/deps/claw_runtime-abcd)',
            'RunningTests': 2, 'ExecutedTests': 2, 'FilterMatches': 1, 'MissingTests': []},
            rows['graph-recovery-contract']['section'])
        self.assertTrue(runner.publish_test_evidence(self.root, self.out, self.prefix))
        published = self.receipt('-test-evidence.json')
        self.assertEqual(outer_sha, published['outerResultSha256'])

    def test_zero_test_proof_is_retained_without_helper_failure(self):
        self.make_proof_fixture()
        proof = dict(outerResultSha256=runner.sha(self.out / (self.prefix + '-result.json')), passed=False)
        with mock.patch.object(runner, 'invoke', return_value=dict(exitCode=0, stdout=json.dumps(proof), stderr='')):
            self.assertFalse(runner.publish_test_evidence(self.root, self.out, self.prefix))
        self.assertEqual(proof, self.receipt('-test-evidence.json'))
        self.assertFalse((self.out / (self.prefix + '-proof-failure.json')).exists())
        self.assertEqual(('Pass', 0), (self.receipt()['result'], self.receipt()['exitCode']))

    def test_source_drift_skips_consumable_proof(self):
        producer = mock.Mock(return_value=True)
        snapshots = mock.Mock(side_effect=[self.snapshot, dict(self.snapshot, head='changed')])
        self.assertEqual(1, self.execute(baseline=snapshots, publish_test_evidence=producer))
        producer.assert_not_called()
        self.assertFalse(self.receipt()['sourceStable'])

    def test_proof_failure_has_own_receipt_and_does_not_rewrite_product_result(self):
        self.make_proof_fixture()
        original = (self.out / (self.prefix + '-result.json')).read_bytes()
        (self.out / (self.prefix + '-source-after.json')).write_text('{invalid', encoding='utf-8')
        self.assertFalse(runner.publish_test_evidence(self.root, self.out, self.prefix))
        self.assertEqual(original, (self.out / (self.prefix + '-result.json')).read_bytes())
        failure = self.receipt('-proof-failure.json')
        self.assertEqual(1, failure['invocation']['exitCode'])
        self.assertIn('UNVERIFIED', failure['certification'])
        self.assertFalse((self.out / (self.prefix + '-test-evidence.json')).exists())

    def test_unrelated_python_proof_receipt_is_rejected_and_retained_unverified(self):
        self.make_proof_fixture()
        original = (self.out / (self.prefix + '-result.json')).read_bytes()
        unrelated = dict(outerResultSha256='0' * 64, passed=True)
        invocation = dict(argv=['python', 'proof'], exitCode=0,
                          stdout=json.dumps(unrelated), stderr='')
        with mock.patch.object(runner, 'invoke', return_value=invocation):
            self.assertFalse(runner.publish_test_evidence(self.root, self.out, self.prefix))
        self.assertEqual(original, (self.out / (self.prefix + '-result.json')).read_bytes())
        failure = self.receipt('-proof-failure.json')
        self.assertIn('unrelated outer result', failure['error'])
        self.assertIn('UNVERIFIED', failure['certification'])

    def test_ctrl_c_stops_only_owned_container_and_waits_for_client(self):
        self.client.poll.return_value = None
        self.client.wait.return_value = 137
        previous = signal.getsignal(signal.SIGINT)
        with mock.patch.object(runner.time, 'sleep', side_effect=KeyboardInterrupt), \
                mock.patch.object(runner, 'stop_owned', return_value=dict(containerStopped=True)) as stop:
            self.assertEqual(130, self.execute())
        contract = self.receipt('-contract.json')
        stop.assert_called_once_with(self.original_argv[:3], 'fsq-claw-example',
            contract['containerOwner'], immediate=False)
        self.client.wait.assert_called_once_with(timeout=60)
        self.assertEqual(previous, signal.getsignal(signal.SIGINT))
        self.assertEqual(('Fail', 'Interrupted'), (self.receipt()['result'], self.receipt()['stopReason']))

    def test_unconfirmed_container_stop_never_produces_final_result(self):
        self.client.poll.return_value = None
        with mock.patch.object(runner.time, 'sleep', side_effect=KeyboardInterrupt), \
                mock.patch.object(runner, 'stop_owned', return_value=dict(containerStopped=False)):
            self.assertEqual(130, self.execute())
        self.assertTrue(self.receipt('-process.json')['postflightPending'])
        self.assertFalse((self.out / (self.prefix + '-result.json')).exists())
        self.client.wait.assert_called_once_with(timeout=60)

    def test_failed_docker_client_is_not_proof_that_container_exited(self):
        self.client.poll.return_value = 1
        self.client.wait.return_value = 1
        real_signal = signal.signal
        with mock.patch.object(runner, 'stop_owned', return_value=dict(containerStopped=False)) as stop, \
                mock.patch.object(runner.signal, 'signal', wraps=real_signal) as handlers:
            self.assertEqual(1, self.execute())
        stop.assert_called_once()
        self.assertEqual(signal.SIG_IGN, handlers.call_args_list[0].args[1])
        self.assertTrue(self.receipt('-process.json')['clientTerminated'])
        self.assertEqual('DockerClientFailed', self.receipt('-process.json')['stopReason'])
        self.assertFalse((self.out / (self.prefix + '-result.json')).exists())

    def test_ordinary_test_failure_keeps_actual_exit_without_stop_reason(self):
        self.client.poll.return_value = 101
        self.client.wait.return_value = 101
        with mock.patch.object(runner, 'stop_owned', return_value=dict(containerStopped=True)):
            self.assertEqual(1, self.execute())
        result = self.receipt()
        self.assertEqual(('Fail', 101, None), (result['result'], result['exitCode'], result['stopReason']))

    def test_docker_client_wait_timeout_kills_only_exact_client_and_keeps_fail(self):
        self.client.wait.side_effect = [subprocess.TimeoutExpired('docker run', 60), -9]
        with mock.patch.object(runner, 'stop_owned', return_value=dict(containerStopped=True)) as stop:
            self.assertEqual(1, self.execute())
        stop.assert_called_once()
        self.client.kill.assert_called_once_with()
        self.assertEqual([mock.call(timeout=60), mock.call(timeout=10)], self.client.wait.call_args_list)
        self.assertEqual('DockerClientWaitTimedOut', self.receipt()['stopReason'])
        self.assertEqual(-9, self.receipt()['exitCode'])
        self.assertEqual('Fail', self.receipt()['result'])

    def test_client_still_unterminated_never_gets_final_result(self):
        self.client.wait.side_effect = subprocess.TimeoutExpired('docker run', 60)
        with mock.patch.object(runner, 'stop_owned', return_value=dict(containerStopped=True)):
            self.assertEqual(1, self.execute())
        self.assertFalse(self.receipt('-process.json')['clientTerminated'])
        self.assertIsNone(self.receipt('-process.json')['exitCode'])
        self.assertFalse((self.out / (self.prefix + '-result.json')).exists())

    def test_postflight_failure_leaves_only_process_receipt(self):
        measure = mock.Mock(side_effect=[self.measurement, RuntimeError('postflight unavailable')])
        with self.assertRaisesRegex(RuntimeError, 'postflight unavailable'):
            self.execute(outside_measure=measure)
        self.assertTrue(self.receipt('-process.json')['postflightPending'])
        self.assertFalse((self.out / (self.prefix + '-result.json')).exists())

    def test_stop_checks_owner_and_uses_container_id(self):
        responses = [dict(exitCode=0, stdout='abc123 owned running\n'),
            dict(exitCode=0, stdout='abc123\n'), dict(exitCode=0, stdout='')]
        with mock.patch.object(runner, 'invoke', side_effect=responses) as execute:
            self.assertTrue(runner.stop_owned(['docker'], 'test-name', 'owned')['containerStopped'])
        self.assertEqual(['docker', 'stop', '--time', '10', 'abc123'], execute.call_args_list[1].args[0])
        with mock.patch.object(runner, 'invoke', return_value=dict(exitCode=0, stdout='abc123 foreign running')) as execute:
            stopped = runner.stop_owned(['docker'], 'test-name', 'owned')
        self.assertFalse(stopped['containerStopped'])
        self.assertEqual(1, execute.call_count)

    def test_stop_failure_or_query_timeout_does_not_claim_termination(self):
        responses = [dict(exitCode=0, stdout='abc123 owned running'),
            dict(exitCode=1, stdout=''), dict(exitCode=0, stdout='running')]
        with mock.patch.object(runner, 'invoke', side_effect=responses):
            self.assertFalse(runner.stop_owned(['docker'], 'test-name', 'owned')['containerStopped'])
        with mock.patch.object(runner.subprocess, 'run', side_effect=subprocess.TimeoutExpired('docker ps', 30)):
            receipt = runner.stop_owned(['docker'], 'test-name', 'owned')
        self.assertFalse(receipt['containerStopped'])
        self.assertEqual(124, receipt['observation']['exitCode'])

    def test_measurement_timeout_and_interrupt_clean_only_the_owned_helper(self):
        with mock.patch.object(runner, 'invoke', return_value=dict(exitCode=124, stdout='', stderr='timeout')), \
                mock.patch.object(runner, 'stop_owned', return_value=dict(containerStopped=True)) as stop:
            with self.assertRaisesRegex(RuntimeError, 'Cache measurement failed'):
                runner.outside_measure(self.root, self.original_argv)
        self.assertEqual(self.original_argv[:self.original_argv.index('run')], stop.call_args.args[0])
        self.assertEqual('fsq-claw-mainline-measure-' + stop.call_args.args[2], stop.call_args.args[1])
        self.assertTrue(stop.call_args.kwargs['immediate'])
        previous = signal.getsignal(signal.SIGINT)
        with mock.patch.object(runner, 'invoke', side_effect=KeyboardInterrupt), \
                mock.patch.object(runner, 'stop_owned', return_value=dict(containerStopped=True)) as stop, \
                mock.patch.object(runner, 'print'):
            with self.assertRaises(KeyboardInterrupt):
                runner.outside_measure(self.root, self.original_argv)
        stop.assert_called_once()
        self.assertEqual(previous, signal.getsignal(signal.SIGINT))


if __name__ == '__main__':
    unittest.main()
