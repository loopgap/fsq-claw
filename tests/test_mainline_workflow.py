"""Fast publication, recovery and cleanup checks; never invokes Docker/Cargo."""
import importlib.util
import json
import os
from pathlib import Path
import runpy
import subprocess
import tempfile
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location('mainline_workflow', ROOT / 'scripts/mainline-workflow.py')
workflow = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(workflow)


class WorkflowTests(unittest.TestCase):
    def setUp(self):
        self.head_probe = mock.patch.object(workflow, 'current_head', return_value='test-head')
        self.current_head = self.head_probe.start()
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name).resolve()
        self.board_path = self.root / workflow.DEFAULT_BOARD
        self.board_path.parent.mkdir(parents=True)
        self.evidence = self.root / '.sisyphus/evidence/task-r1'
        self.evidence.mkdir(parents=True)
        self.baseline = self.evidence / 'baseline.json'
        (self.root / 'crates/claw-gui').mkdir(parents=True)
        for name in ('Cargo.lock',):
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text('{}', encoding='utf-8')
        (self.root / 'scripts').mkdir()
        sources = ('quality-check.py', 'quality-process.py', 'quality-target.py',
            'runtime-contracts.json', 'quality-gates.json', 'quality-plan.py',
            'mainline-required-progress.py', 'mainline-workflow.py', 'mainline-run.py',
            'mainline-test-evidence.py', 'quality-test-evidence.py', 'verification-cache-artifacts.py')
        for name in sources:
            (self.root / 'scripts' / name).write_text('# fixture\n', encoding='utf-8')
        # Minimal valid gate catalog: one declared gate binds the fixture gated source.
        (self.root / 'scripts' / 'quality-gates.json').write_text(json.dumps(
            {"steps": [{"name": "test-execution-contract", "stage": "workspace", "category": "Software",
                        "required": True, "inputs": ["scripts/quality-test-evidence.py"]}]}),
            encoding='utf-8')
        tests_dir = self.root / 'tests'
        tests_dir.mkdir()
        for name in ('test_mainline_required_progress.py',
                     'test_mainline_workflow.py', 'test_mainline_run.py', 'test_mainline_cache_artifacts.py'):
            (tests_dir / name).write_text('# fixture\n', encoding='utf-8')
        bridge = self.root / 'tools/embodied/tests/test_mainline_automation.py'
        bridge.parent.mkdir(parents=True)
        bridge.write_text('# fixture\n', encoding='utf-8')
        proof_tests = self.root / 'tools/embodied/tests/test_quality_test_evidence.py'
        proof_tests.write_text('# fixture\n', encoding='utf-8')
        for relative in workflow.RECEIPT_SOURCE_FILES:
            path = self.root / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            if not path.exists():
                path.write_text('# fixture\n', encoding='utf-8')
        for name in ('runtime-batch-receipts-linux.process.json', 'runtime-batch-receipts-linux.stdout',
                     'runtime-batch-receipts-linux.stderr'):
            path = self.evidence / name
            path.write_text('{}', encoding='utf-8')
        plan_sources = {f'scripts/{name}': workflow.file_hash(self.root / 'scripts' / name) for name in sources[:3]}
        plan_sources.update({name: workflow.file_hash(self.root / name) for name in ('Cargo.lock',)})
        snapshot = self.evidence / 'source-snapshot.json'
        snapshot.write_bytes(workflow.encoded(dict(head='test-head', status='## branch\n',
            indexEntriesSha256='index-sha', sources=plan_sources)))
        seed = self.evidence / 'seed.json'
        seed.write_bytes(workflow.encoded(dict(head='test-head')))
        history = self.evidence / 'history.json'
        history.write_bytes(workflow.encoded(dict(head='historical-head', rows=[])))
        def reference(name):
            path = self.evidence / (name + '.json')
            path.write_bytes(workflow.encoded({}))
            return dict(path=workflow.relative(self.root, path), sha256=workflow.file_hash(path))
        execution_environment = dict(plan=reference('plan'), retirement=reference('retirement'))
        fixture_triple = workflow._current_bound_triple(self.root)
        self.baseline.write_bytes(workflow.encoded(dict(
            kind='mainline-baseline', head='test-head',
            gatedFingerprint=fixture_triple['gatedFingerprint'],
            cargoLockSha256=fixture_triple['lockfileHash'],
            imageToolchainPin=fixture_triple['imageToolchainPin'],
            gatedInputs=fixture_triple['gatedInputs'],
            sourceSnapshot=dict(path=workflow.relative(self.root, snapshot), sha256=workflow.file_hash(snapshot)),
            seed=dict(path=workflow.relative(self.root, seed), sha256=workflow.file_hash(seed)),
            history=dict(path=workflow.relative(self.root, history), sha256=workflow.file_hash(history)),
            executionEnvironment=execution_environment, rows=[],
            counts=dict(requiredRows=dict(Pass=0, Fail=0, NotRun=0)))))
        runner_spec = importlib.util.spec_from_file_location('fixture_runner', ROOT / 'scripts/mainline-run.py')
        self.fixture_runner = importlib.util.module_from_spec(runner_spec)
        runner_spec.loader.exec_module(self.fixture_runner)
        def observed_baseline(root):
            sources = {name: workflow.file_hash(root / name)
                       for name in plan_sources if (root / name).is_file()}
            return dict(head=workflow.current_head(root), status='## branch\n',
                        indexEntriesSha256='index-sha', sources=sources)
        real_run_path = workflow.runpy.run_path
        def runpy_dispatch(path):
            if str(path).endswith('mainline-run.py'):
                return dict(baseline=observed_baseline)
            return real_run_path(path)
        self.runpy_patch = mock.patch.object(workflow.runpy, 'run_path', side_effect=runpy_dispatch)
        self.runpy_patch.start()
        self.addCleanup(self.runpy_patch.stop)
        self.todo = self.root / 'requirements.md'
        self.todo.write_text('- [ ] first\n- [ ] second\n', encoding='utf-8')
        self.view = self.root / 'docs/board.md'
        self.current = self.board_path.parent.parent / 'CURRENT.md'
        self.view.parent.mkdir(parents=True)
        self.current.write_text('# old current\n', encoding='utf-8')
        names = tuple(workflow.EXECUTION_ROWS) + ('approval-candidate', 'unsafe-boundary', 'deferred-item', 'device-acceptance')
        protected = ('NEEDS_APPROVAL', 'FAILED', 'DEFERRED_BY_USER', 'NEEDS_DEVICE_AUTHORIZATION')
        rows = [dict(name=name, owner='root', status='PARTIAL' if i < 3 else protected[i-3], currentScope='old', evidence=[],
            sourceLines=[i+1] if i < 2 else [], sourceRequirementCount=1 if i < 2 else 0,
            dependencies=[], acceptance=[])
            for i, name in enumerate(names)]
        requirements = [dict(line=i, text=f'- [ ] {name}', sha256=workflow.digest(f'- [ ] {name}'.encode()),
            boardRows=[names[i - 1]]) for i, name in enumerate(('first', 'second'), 1)]
        self.board = dict(revision=4, head='test-head', sourceTodo='requirements.md', activeBatch=dict(
            taskId='task-r1', requiredCoverage='.sisyphus/evidence/task-r1/baseline.json',
            renderedView='docs/board.md', sourceTodoSha256=workflow.file_hash(self.todo),
            rows=rows, requirements=requirements, execution=[], validationSummary='old', nextSequence='old'))
        self.write_board()

    def tearDown(self):
        self.temp.cleanup()
        self.head_probe.stop()

    def write_board(self):
        workflow.atomic_write(self.board_path, workflow.encoded(self.board))

    def coverage_baseline(self, rows):
        base = workflow.read(self.baseline)
        base['rows'] = rows
        return base

    def collect(self, root, config, destination, state='Fail'):
        rows = [dict(name='required-mainline', required=True, status='Pass'),
            dict(name='runtime-all-contracts', required=True, status=state,
                 execution=dict(status=state, wrapperReport=None))]
        result = dict(createdUtc='volatile', rows=rows, unfinishedReceipts=[],
            counts=dict(requiredRows=dict(Pass=1, Fail=int(state == 'Fail'), NotRun=int(state == 'NotRun'))),
            verifiedNewEvidenceSha256={})
        destination.write_bytes(workflow.encoded(result))
        return result

    def publish(self, collector=None, quality_report=None):
        with workflow.workflow_lock(self.root) as work:
            return workflow.sync(self.root, self.board_path, work, collector=collector or self.collect,
                quality_report=quality_report)

    def quality_report(self, name='quality-all.json', stage='all'):
        path = self.evidence / name
        path.write_bytes(workflow.encoded(dict(schemaVersion=2, completed=True, stage=stage)))
        return path

    def test_quality_report_collect_forwards_only_the_hash_bound_selection(self):
        report = self.quality_report()
        config = workflow.configuration(self.root, self.board_path, self.board, quality_report=str(report))
        destination = self.evidence / 'collected.json'
        mapper = mock.Mock(return_value=dict(collected=True))
        with mock.patch.object(workflow.runpy, 'run_path', return_value=dict(main=mapper)):
            self.assertEqual(dict(collected=True), workflow.collect(self.root, config, destination))
            argv = mapper.call_args.args[0]
            self.assertEqual(str(report), argv[argv.index('--quality-report') + 1])
            mapper.reset_mock()
            config.pop('qualityReport')
            workflow.collect(self.root, config, destination)
            self.assertNotIn('--quality-report', mapper.call_args.args[0])

    def test_quality_report_selection_persists_and_reuses_without_republishing(self):
        report = self.quality_report()
        first = self.publish(quality_report=str(report))
        active = workflow.read(self.board_path)['activeBatch']
        selection = dict(path=workflow.relative(self.root, report), sha256=workflow.file_hash(report))
        self.assertEqual(selection, active['workflow']['config']['qualityReport'])
        self.assertEqual(selection['sha256'], active['workflow']['inventory'][selection['path']])
        self.assertFalse(workflow.status(self.root, self.board_path)['needsSync'])
        self.assertFalse(self.publish()['changed'])
        self.assertEqual(first['revision'], workflow.read(self.board_path)['revision'])

    def test_changed_quality_report_rejects_sync_status_and_same_path_rebinding(self):
        report = self.quality_report()
        self.publish(quality_report=str(report))
        before = {path: path.read_bytes() for path in (self.board_path, self.view, self.current)}
        report.write_bytes(b'{"replaced":true}\n')
        actions = [lambda: self.publish(), lambda: self.publish(quality_report=str(report)),
                   lambda: workflow.status(self.root, self.board_path)]
        if os.name == 'nt':
            actions.append(lambda: self.publish(quality_report=str(report).upper()))
        for action in actions:
            with self.subTest(action=action), self.assertRaisesRegex(ValueError, 'Quality report hash changed'):
                action()
            self.assertEqual(before, {path: path.read_bytes() for path in before})
        replacement = self.quality_report('quality-replacement.json')
        self.assertTrue(self.publish(quality_report=str(replacement))['changed'])
        selected = workflow.read(self.board_path)['activeBatch']['workflow']['config']['qualityReport']
        self.assertEqual(workflow.relative(self.root, replacement), selected['path'])

    def test_quality_report_change_during_collection_keeps_publication_unchanged(self):
        self.publish()
        report = self.quality_report()
        before = {path: path.read_bytes() for path in (self.board_path, self.view, self.current)}
        def mutate(root, config, destination):
            progress = self.collect(root, config, destination)
            report.write_bytes(b'{"changedDuringCollection":true}\n')
            return progress
        with self.assertRaisesRegex(ValueError, 'Quality report hash changed|Receipt inputs changed'):
            self.publish(mutate, quality_report=str(report))
        self.assertEqual(before, {path: path.read_bytes() for path in before})
        self.assertFalse((self.root / '.tmp/mainline-workflow/pending.json').exists())

    def test_partial_quality_report_is_rejected_by_existing_mapper_before_publication(self):
        self.publish()
        report = self.quality_report(stage='hardware')
        before = {path: path.read_bytes() for path in (self.board_path, self.view, self.current)}
        mapper = runpy.run_path(str(ROOT / 'scripts/mainline-required-progress.py'))
        def collect(argv):
            selected = Path(argv[argv.index('--quality-report') + 1])
            with mock.patch.dict(mapper['quality_report_overlay'].__globals__, {'ROOT': self.root}):
                return mapper['quality_report_overlay'](selected, {}, lambda path: workflow.file_hash(path))
        with mock.patch.object(workflow.runpy, 'run_path', return_value=dict(main=collect)), \
                self.assertRaisesRegex(AssertionError, 'all-stage'):
            self.publish(workflow.collect, quality_report=str(report))
        self.assertEqual(before, {path: path.read_bytes() for path in before})

    def test_quality_report_cli_is_sync_only_and_forwards_the_path(self):
        report = self.quality_report()
        with mock.patch.object(workflow, 'ROOT', self.root), \
                mock.patch.object(workflow, 'sync', return_value={}) as sync:
            self.assertEqual(0, workflow.main(['sync', '--quality-report', str(report)]))
            self.assertEqual(str(report), sync.call_args.kwargs['quality_report'])
            for action in ('status', 'clean', 'run', 'register'):
                with self.subTest(action=action), self.assertRaisesRegex(ValueError, 'only.*sync'):
                    workflow.main([action, '--quality-report', str(report)])

    def test_sync_is_idempotent_and_status_only_tracks_new_inputs(self):
        first = self.publish()
        first_bytes = self.board_path.read_bytes()
        first_view = self.view.read_bytes()
        self.assertTrue(first['changed'])
        self.assertTrue(first['headMatches'])
        self.assertTrue(first['canSync'])
        self.assertIsNone(first['syncBlockedReason'])
        published_rows = workflow.read(self.board_path)['activeBatch']['rows']
        self.assertEqual(['NEEDS_APPROVAL', 'FAILED', 'DEFERRED_BY_USER', 'NEEDS_DEVICE_AUTHORIZATION'],
            [row['status'] for row in published_rows[3:]])
        self.assertEqual(['old'] * 4, [row['currentScope'] for row in published_rows[3:]])
        self.assertFalse(self.publish()['changed'])
        (self.root / 'scripts/quality-test-evidence.py').write_text('# updated parser source\n', encoding='utf-8')
        self.assertTrue(workflow.status(self.root, self.board_path)['needsSync'])
        # Gated-source drift invalidates bound evidence: sync must refuse until a full gate re-registers.
        with self.assertRaisesRegex(ValueError, 'gated inputs|lockfile hash|toolchain pin'):
            self.publish()
        self.assertTrue(workflow.status(self.root, self.board_path)['needsSync'])
        (self.evidence / 'new-terminal-result.json').write_text('{}', encoding='utf-8')
        self.assertTrue(workflow.status(self.root, self.board_path)['needsSync'])

    def test_sync_and_status_publish_unverified_separately_and_prioritize_not_run(self):
        def collect_unverified(root, config, destination):
            progress = self.collect(root, config, destination, state='Unverified')
            progress['rows'].append(dict(name='not-run-required', required=True, status='NotRun'))
            progress['counts']['requiredRows']['NotRun'] = 1
            progress['counts']['requiredRows']['Unverified'] = 1
            destination.write_bytes(workflow.encoded(progress))
            return progress

        published = self.publish(collect_unverified)
        active = workflow.read(self.board_path)['activeBatch']
        summary = active['workflow']['summary']
        self.assertEqual(summary['unverifiedRows'], ['runtime-all-contracts'])
        self.assertEqual(summary['unverifiedCount'], 1)
        self.assertEqual(summary['required']['Unverified'], 1)
        self.assertEqual(summary['required']['Fail'], 0)
        self.assertEqual(summary['required']['NotRun'], 1)
        self.assertIn('1 Unverified / 1 NotRun', active['validationSummary'])
        self.assertIn('not-run-required', active['nextSequence'])
        self.assertIn('runtime-all-contracts', active['nextSequence'])
        self.assertEqual(published['unverifiedRows'], ['runtime-all-contracts'])
        self.assertEqual(published['unverifiedCount'], 1)
        current = workflow.status(self.root, self.board_path)
        self.assertEqual(current['unverifiedRows'], ['runtime-all-contracts'])
        self.assertEqual(current['unverifiedCount'], 1)

    def test_head_advance_with_unchanged_gated_triple_carries_forward(self):
        self.publish()
        before = {path: path.read_bytes() for path in (self.board_path, self.view, self.current)}
        original = workflow.status(self.root, self.board_path)
        self.current_head.return_value = 'new-head'
        historical = workflow.status(self.root, self.board_path)
        self.assertEqual(('new-head', 'test-head'), (historical['currentHead'], historical['baselineHead']))
        self.assertFalse(historical['headMatches'])
        self.assertTrue(historical['canSync'])
        self.assertTrue(historical['sourceMatches'])
        self.assertFalse(historical['registrationRequired'])
        self.assertIsNotNone(historical['carryForward'])
        self.assertEqual(historical['carryForward']['baselineHead'], 'test-head')
        self.assertFalse(historical['needsSync'])
        self.assertEqual('UNVERIFIED', historical['certification'])
        self.assertEqual(original['required'], historical['required'])
        self.assertEqual(before, {path: path.read_bytes() for path in before})

    def test_gated_triple_mismatch_rejects_before_collector_runner_or_attempt_files(self):
        # A gated source changes; the bound fingerprint/lock/pin no longer match, so sync refuses.
        (self.root / 'scripts/quality-test-evidence.py').write_text('# later source\n', encoding='utf-8')
        collector = mock.Mock()
        before = {path: path.read_bytes() for path in (self.board_path, self.current)}
        with self.assertRaisesRegex(ValueError, 'gated inputs|lockfile hash|toolchain pin'):
            self.publish(collector)
        collector.assert_not_called()
        with mock.patch.object(workflow, 'ROOT', self.root), \
             mock.patch.object(workflow.subprocess, 'Popen') as runner, \
             mock.patch.object(workflow, 'sync') as sync:
            with self.assertRaisesRegex(ValueError, 'gated inputs|lockfile hash|toolchain pin'):
                workflow.main(['run', 'new-attempt', '--board', str(self.board_path)])
        runner.assert_not_called()
        sync.assert_not_called()
        self.assertEqual(before, {path: path.read_bytes() for path in before})
        self.assertEqual([], list((self.root / '.tmp/mainline-workflow').glob('stage-*')))
        self.assertEqual([], list(self.evidence.glob('new-attempt*')))

    def test_gated_mismatch_allows_only_preexisting_publication_recovery(self):
        recover = workflow.recover
        calls = 0
        def interrupt(root, work):
            nonlocal calls
            calls += 1
            if calls == 2:
                raise OSError('interrupted before publication')
            return recover(root, work)
        with mock.patch.object(workflow, 'recover', side_effect=interrupt):
            with self.assertRaisesRegex(OSError, 'interrupted'):
                self.publish()
        work = self.root / '.tmp/mainline-workflow'
        self.assertTrue((work / 'pending.json').exists())
        (self.root / 'scripts/quality-test-evidence.py').write_text('# later source\n', encoding='utf-8')
        collector = mock.Mock()
        with self.assertRaisesRegex(ValueError, 'gated inputs|lockfile hash|toolchain pin'):
            self.publish(collector)
        collector.assert_not_called()
        self.assertFalse((work / 'pending.json').exists())
        self.assertEqual([], list(work.glob('stage-*')))
        self.assertEqual('test-head', workflow.read(self.board_path)['head'])
        historical = workflow.status(self.root, self.board_path)
        self.assertFalse(historical['canSync'])
        self.assertTrue(historical['registrationRequired'])
        # Gated drift leaves the board's head and historical receipt untouched; pending work was cleaned.
        self.assertEqual('test-head', workflow.read(self.board_path)['head'])

    def registration_fixture(self):
        runner_spec = importlib.util.spec_from_file_location('registration_runner', ROOT / 'scripts/mainline-run.py')
        runner = importlib.util.module_from_spec(runner_spec)
        runner_spec.loader.exec_module(runner)
        subprocess.run(['git', 'init', '-q', str(self.root)], check=True, capture_output=True)
        subprocess.run(['git', '-C', str(self.root), 'config', 'user.name', 'Workflow fixture'], check=True)
        subprocess.run(['git', '-C', str(self.root), 'config', 'user.email', 'fixture@example.invalid'], check=True)
        (self.root / '.gitignore').write_text('.sisyphus/\n.tmp/\n', encoding='utf-8')
        self.view.write_text('# historical generated view\n', encoding='utf-8')
        subprocess.run(['git', '-C', str(self.root), 'add', '.'], check=True, capture_output=True)
        subprocess.run(['git', '-C', str(self.root), 'commit', '-qm', 'fixture'], check=True, capture_output=True)
        (self.root / 'scripts/quality-test-evidence.py').write_text('# retained user change\n', encoding='utf-8')
        self.current_head.return_value = runner.baseline(self.root)['head']
        self.new_evidence = self.root / '.sisyphus/evidence/task-r2'
        self.seed = self.root / workflow.BASELINE_SEED
        self.seed.parent.mkdir(parents=True)
        self.seed.write_bytes(workflow.encoded(dict(head='historical', rows=[dict(status='Pass')])))
        for name in ('rust-plan.json', 'retirement-completed.json'):
            if name == 'rust-plan.json':
                plan = dict(minimal=dict(argv=[
                    'docker', 'run', '--rm', '--name', 'fixture',
                    runner.IMAGE, '--', 'cargo', 'check']))
                (self.evidence / name).write_bytes(workflow.encoded(plan))
            else:
                (self.evidence / name).write_bytes(b'{}\n')
        self.registration_runner = runner
        def create(seed_path, source_path, environment, history):
            self.assertEqual(self.seed, seed_path)
            rows = [dict(name='runtime-all-contracts' if i == 0 else f'gate-{i}', required=i < 79,
                         status='NotRun', execution=None, previousAttempts=[]) for i in range(80)]
            triple = workflow._current_bound_triple(self.root)
            return dict(kind='mainline-baseline', schemaVersion=1, head=workflow.read(source_path)['head'],
                rows=rows, gatedFingerprint=triple['gatedFingerprint'],
                cargoLockSha256=triple['lockfileHash'], imageToolchainPin=triple['imageToolchainPin'],
                gatedInputs=triple['gatedInputs'],
                sourceSnapshot=dict(path=workflow.relative(self.root, source_path),
                    sha256=workflow.file_hash(source_path)), history=dict(history, head='test-head'),
                executionEnvironment=environment, seed=dict(path=workflow.relative(self.root, seed_path),
                    sha256=workflow.file_hash(seed_path)), counts=dict(allRows=dict(Pass=0, Fail=0, NotRun=80),
                    requiredRows=dict(Pass=0, Fail=0, NotRun=79)))
        self.registration_mapper = mock.Mock(side_effect=create)
        self.module_patch = mock.patch.object(workflow.runpy, 'run_path', side_effect=lambda path:
            dict(baseline=runner.baseline, execution_argv=runner.execution_argv)
            if path.endswith('mainline-run.py') else dict(create_baseline=self.registration_mapper))
        self.module_patch.start()
        self.addCleanup(self.module_patch.stop)

    def collect_registered(self, root, config, destination):
        coverage = workflow.read(root / config['baseline'])
        snapshot = workflow.read(root / coverage['sourceSnapshot']['path'])
        if snapshot != self.registration_runner.baseline(root):
            raise ValueError('registered source snapshot differs from current inputs')
        result = dict(rows=coverage['rows'], counts=coverage['counts'], verifiedNewEvidenceSha256={},
                      unfinishedReceipts=[])
        destination.write_bytes(workflow.encoded(result))
        return result

    def register(self):
        with workflow.workflow_lock(self.root) as work:
            return workflow.register(self.root, self.board_path, work, str(self.new_evidence),
                str(self.evidence / 'rust-plan.json'), str(self.evidence / 'retirement-completed.json'),
                collector=self.collect_registered)

    def test_register_starts_all_notrun_preserves_history_and_snapshot_across_sync(self):
        self.registration_fixture()
        old_board, old_view, old_seed = self.board_path.read_bytes(), self.view.read_bytes(), self.seed.read_bytes()
        before = self.registration_runner.baseline(self.root)
        first = self.register()
        baseline = workflow.read(self.new_evidence / 'baseline.json')
        self.assertTrue(first['changed'])
        self.assertEqual(dict(Pass=0, Fail=0, NotRun=79), first['required'])
        self.assertEqual(80, len(baseline['rows']))
        self.assertTrue(all(row['status'] == 'NotRun' and row['execution'] is None and row['previousAttempts'] == []
                            for row in baseline['rows']))
        self.assertEqual(old_board, (self.new_evidence / 'history-board.json').read_bytes())
        self.assertEqual(old_view, self.view.read_bytes())
        self.assertEqual(old_seed, self.seed.read_bytes())
        self.assertTrue((self.new_evidence / 'board.md').is_file())
        self.assertEqual(before, self.registration_runner.baseline(self.root))
        for _ in range(2):
            result = self.publish(self.collect_registered)
            self.assertFalse(result['changed'])
            self.assertEqual(first['revision'], result['revision'])
            self.assertEqual(before, self.registration_runner.baseline(self.root))
        with self.assertRaisesRegex(ValueError, 'already exists'):
            self.register()

    def test_register_clears_quality_report_selection_and_keeps_its_history(self):
        report = self.quality_report()
        self.publish(quality_report=str(report))
        self.registration_fixture()
        report.write_bytes(b'{"changedAfterPreviousBatch":true}\n')
        self.register()
        active = workflow.read(self.board_path)['activeBatch']
        self.assertNotIn('qualityReport', active['workflow']['config'])
        historical = workflow.read(self.new_evidence / 'history-board.json')
        self.assertIn('qualityReport', historical['activeBatch']['workflow']['config'])

    def test_register_rejects_plan_only_placeholder_before_creating_registration(self):
        self.registration_fixture()
        before = self.board_path.read_bytes()
        (self.evidence / 'rust-plan.json').write_bytes(b'{"status":"PLAN_ONLY"}\n')
        with self.assertRaisesRegex(ValueError, 'registration plan cannot be consumed'):
            self.register()
        self.assertFalse(self.new_evidence.exists())
        self.assertEqual(before, self.board_path.read_bytes())

    def test_register_failures_preserve_old_publication_and_never_reuse_directory(self):
        self.registration_fixture()
        before = {path: path.read_bytes() for path in (self.board_path, self.current, self.view)}
        self.registration_mapper.side_effect = ValueError('quality registry changed')
        with self.assertRaisesRegex(ValueError, 'quality registry changed'):
            self.register()
        self.assertEqual(before, {path: path.read_bytes() for path in before})
        self.assertTrue(self.new_evidence.is_dir())
        self.assertFalse((self.root / '.tmp/mainline-workflow/pending.json').exists())
        with self.assertRaisesRegex(ValueError, 'already exists'):
            self.register()

    def test_register_recovery_and_source_drift_preserve_published_state(self):
        self.registration_fixture()
        recover = workflow.recover
        calls = 0
        def interrupt(root, work):
            nonlocal calls
            calls += 1
            if calls == 3:
                raise OSError('register interrupted before board commit')
            return recover(root, work)
        with mock.patch.object(workflow, 'recover', side_effect=interrupt):
            with self.assertRaisesRegex(OSError, 'register interrupted'):
                self.register()
        self.assertEqual('test-head', workflow.read(self.board_path)['head'])
        work = self.root / '.tmp/mainline-workflow'
        self.assertTrue(recover(self.root, work))
        self.assertFalse(workflow.status(self.root, self.board_path)['needsSync'])
        before = {path: path.read_bytes() for path in (self.board_path, self.current, self.new_evidence / 'board.md')}
        (self.root / 'scripts/quality-test-evidence.py').write_text('# later change\n', encoding='utf-8')
        with self.assertRaisesRegex(ValueError, 'gated inputs|lockfile hash|toolchain pin|snapshot differs'):
            self.publish(self.collect_registered)
        self.assertEqual(before, {path: path.read_bytes() for path in before})

    def test_register_rejects_concurrent_board_change_after_baseline_creation(self):
        self.registration_fixture()
        create = self.registration_mapper.side_effect
        def edit(*args):
            result = create(*args)
            self.board_path.write_bytes(b'operator change\n')
            return result
        self.registration_mapper.side_effect = edit
        with self.assertRaisesRegex(ValueError, 'Concurrent edit preserved'):
            self.register()
        self.assertEqual(b'operator change\n', self.board_path.read_bytes())

    def test_status_untracked_nongated_source_does_not_require_registration(self):
        self.registration_fixture()
        self.register()
        before = {path: path.read_bytes() for path in (self.board_path, self.current, self.new_evidence / 'board.md')}
        path = self.root / 'new-source.py'
        path.write_text('value = 1\n', encoding='utf-8')
        state = workflow.status(self.root, self.board_path)
        self.assertTrue(state['headMatches'])
        self.assertTrue(state['sourceMatches'])
        self.assertTrue(state['canSync'])
        self.assertFalse(state['registrationRequired'])
        self.assertEqual({}, state['sourceDrift'])
        self.assertEqual(before, {path: path.read_bytes() for path in before})
        path.unlink()
        restored = workflow.status(self.root, self.board_path)
        self.assertTrue(restored['sourceMatches'])
        self.assertTrue(restored['canSync'])
        self.assertFalse(restored['registrationRequired'])

    def test_status_index_only_change_with_identical_gated_inputs_stays_matched(self):
        self.registration_fixture()
        self.register()
        before = self.registration_runner.baseline(self.root)
        subprocess.run(['git', '-C', str(self.root), 'add', 'scripts/quality-test-evidence.py'], check=True)
        after = self.registration_runner.baseline(self.root)
        self.assertEqual(before['head'], after['head'])
        self.assertEqual(before['sources'], after['sources'])
        state = workflow.status(self.root, self.board_path)
        self.assertTrue(state['sourceMatches'])
        self.assertTrue(state['canSync'])
        self.assertFalse(state['registrationRequired'])
        self.assertEqual({}, state['sourceDrift'])

    def test_status_reports_gated_input_fingerprint_change_from_one_observation(self):
        self.registration_fixture()
        self.register()
        name = 'scripts/quality-test-evidence.py'
        board_now = workflow.read(self.board_path)
        bound = workflow.read(self.root / board_now['activeBatch']['workflow']['config']['baseline'])
        (self.root / name).write_text('# later source\n', encoding='utf-8')
        state = workflow.status(self.root, self.board_path)
        self.assertFalse(state['sourceMatches'])
        self.assertFalse(state['canSync'])
        self.assertTrue(state['registrationRequired'])
        self.assertEqual(bound['gatedFingerprint'], state['sourceDrift']['gatedFingerprint']['registered'])
        self.assertEqual(state['currentTriple']['gatedFingerprint'],
                         state['sourceDrift']['gatedFingerprint']['current'])
        self.assertTrue(state['needsSync'])
        subprocess.run(['git', '-C', str(self.root), 'commit', '--allow-empty', '-qm', 'new head'], check=True)
        state = workflow.status(self.root, self.board_path)
        self.assertFalse(state['headMatches'])
        self.assertNotEqual(state['currentHead'], state['baselineHead'])
        self.assertNotIn('head', state['sourceDrift'])

    def test_status_reuses_single_snapshot_and_ignored_evidence_does_not_drift(self):
        self.registration_fixture()
        self.register()
        (self.new_evidence / 'audit.md').write_text('# ignored evidence\n', encoding='utf-8')
        original = self.registration_runner.baseline
        observed = mock.Mock(side_effect=original)
        self.current_head.reset_mock()
        with mock.patch.object(workflow.runpy, 'run_path', return_value=dict(baseline=observed)), \
                mock.patch.object(workflow, 'file_hash', wraps=workflow.file_hash) as hashed:
            state = workflow.status(self.root, self.board_path)
        observed.assert_called_once_with(self.root)
        self.current_head.assert_not_called()
        self.assertTrue(state['sourceMatches'])
        self.assertEqual({}, state['sourceDrift'])
        self.assertFalse(state['registrationRequired'])
        self.assertTrue(state['canSync'])
        self.assertFalse(state['needsSync'])
        source_names = set(original(self.root)['sources'])
        hashed_sources = {workflow.relative(self.root, call.args[0]) for call in hashed.call_args_list
                          if workflow.relative(self.root, call.args[0]) in source_names}
        self.assertEqual(set(), hashed_sources)
        with mock.patch.object(workflow, 'status', wraps=workflow.status) as inspect:
            self.assertFalse(self.publish(self.collect_registered)['changed'])
        inspect.assert_called_once_with(self.root, self.board_path)

    def test_mapper_failure_keeps_published_files_untouched(self):
        self.publish()
        before = {path: path.read_bytes() for path in (self.board_path, self.view, self.current)}
        def fail(*_):
            raise ValueError('latest execution is not terminal')
        with self.assertRaisesRegex(ValueError, 'not terminal'):
            self.publish(fail)
        self.assertEqual(before, {path: path.read_bytes() for path in before})
        self.assertTrue(list((self.root / '.tmp/mainline-workflow').glob('stage-*')))

    def test_many_required_fail_rows_collapse_to_one_failed_batch(self):
        rows = [dict(required=True, status='Fail') for _ in range(20)]
        command = ('cargo', 'test', '--test', 'shared')
        batches = [dict(index=3, command=command, tests=['one_case'])]
        result = workflow.failure_summary(rows, batches, ['one_case'])
        self.assertEqual(dict(requiredFailRows=20, failedBatchCount=1, failedTestEvents=1), result)

    def test_failure_batch_uses_one_normalized_log_across_aliases(self):
        batches = [dict(index=0, command=['cargo', 'test'], log='/repo/run\\output.log'),
                   dict(index=None, command=['cargo', 'test', '--lib'], log='run/output.log')]
        result = workflow.failure_summary([], batches, ['same_case'])
        self.assertEqual(1, result['failedBatchCount'])

    def test_failure_batch_keeps_distinct_sources_with_the_same_command(self):
        command = ['cargo', 'test', '--workspace']
        batches = [dict(index=None, command=command, log='run/first.log'),
                   dict(index=None, command=command, log='run/second.log')]
        result = workflow.failure_summary([], batches, ['first_case', 'second_case'])
        self.assertEqual(2, result['failedBatchCount'])

    def collect_workspace(self, root, config, destination, state='Fail'):
        result = self.collect(root, config, destination, state='Pass')
        source = '.sisyphus/evidence/task-r1/workspace-result.json'
        stopped = dict(status='Fail', evidence=source.replace('/', '\\'), exitCode=137,
            failureClass='ExecutionInfrastructureStopped', stopReason='StoppedByBudgetObservation')
        execution = stopped if state == 'Fail' else dict(status=state, evidence=source, exitCode=0,
            failureClass=None, stopReason=None)
        result['rows'].append(dict(name='test-workspace', required=True, status=state,
            execution=execution, previousAttempts=[stopped]))
        result['rows'].extend(dict(name=f'workspace-contract-{index}', required=True, status=state,
            execution=dict(status=state, sourceGate='test-workspace', sourceExecution=source,
                evidence=source.replace('-result', '-test-evidence')))
            for index in range(8))
        result['counts']['requiredRows'] = {status: sum(row['status'] == status for row in result['rows'])
            for status in ('Pass', 'Fail', 'NotRun')}
        destination.write_bytes(workflow.encoded(result))
        return result

    def test_workspace_stop_groups_nine_fail_rows_as_one_execution(self):
        result = self.publish(self.collect_workspace)
        self.assertEqual(9, result['required']['Fail'])
        self.assertEqual(0, result['failedBatchCount'])
        self.assertEqual([], result['failedTests'])
        self.assertEqual(1, result['infrastructureStopCount'])
        stopped = result['infrastructureStops'][0]
        self.assertEqual('test-workspace', stopped['gate'])
        self.assertEqual('StoppedByBudgetObservation', stopped['stopReason'])
        self.assertEqual(137, stopped['exitCode'])
        self.assertEqual('.sisyphus/evidence/task-r1/workspace-result.json', stopped['evidence'])
        self.assertEqual(['test-workspace'] + [f'workspace-contract-{index}' for index in range(8)],
            stopped['requiredRows'])
        active = workflow.read(self.board_path)['activeBatch']
        self.assertIn('基础设施停止执行 1 个', active['validationSummary'])
        self.assertIn('先处理基础设施停止：test-workspace', active['nextSequence'])
        self.assertIn(stopped['evidence'], active['nextSequence'])
        self.assertIn(stopped['stopReason'], self.current.read_text(encoding='utf-8'))

    def test_non_stopped_failure_still_precedes_unrun_work(self):
        result = self.publish()
        self.assertEqual(0, result['infrastructureStopCount'])
        self.assertEqual([], result['infrastructureStops'])
        active = workflow.read(self.board_path)['activeBatch']
        self.assertIn('先定位原 required 失败：runtime-all-contracts', active['nextSequence'])

    def test_root_hygiene_failure_does_not_delay_unrun_required_gates(self):
        def collect_hygiene_only_failure(root, config, destination):
            progress = self.collect(root, config, destination, state='Pass')
            progress['rows'] = [
                dict(name='test-workspace', required=True, status='NotRun'),
                dict(name='root-hygiene', required=True, status='Fail'),
                dict(name='runtime-all-contracts', required=True, status='Pass'),
            ]
            progress['counts']['requiredRows'] = dict(Pass=1, Fail=1, NotRun=1)
            destination.write_bytes(workflow.encoded(progress))
            return progress

        result = self.publish(collect_hygiene_only_failure)
        self.assertEqual(1, result['required']['Fail'])
        self.assertEqual(1, result['requiredFailRows'])
        active = workflow.read(self.board_path)['activeBatch']
        summary = active['workflow']['summary']
        self.assertEqual(['root-hygiene'], summary['failedRows'])
        self.assertEqual('UNVERIFIED', summary['certification'])
        self.assertIn('继续未运行的 required：test-workspace', active['nextSequence'])
        self.assertIn('root-hygiene 的 Fail 保留', active['nextSequence'])
        self.assertIn('UNVERIFIED', active['nextSequence'])

    def test_workspace_success_drops_historical_infrastructure_stop(self):
        self.publish(self.collect_workspace)
        result = self.publish(lambda *args: self.collect_workspace(*args, state='Pass'))
        self.assertEqual(0, result['required']['Fail'])
        self.assertEqual(0, result['infrastructureStopCount'])
        self.assertEqual([], result['infrastructureStops'])
        active = workflow.read(self.board_path)['activeBatch']
        self.assertNotIn('基础设施停止', active['nextSequence'])
        self.assertNotIn('StoppedByBudgetObservation', self.current.read_text(encoding='utf-8'))

    def collect_workspace_failure(self, root, config, destination, text=None):
        result = self.collect_workspace(root, config, destination)
        log = self.evidence / 'workspace.stdout'
        log.write_text(text if text is not None else
            'test graph::tests::preserves_original_run ... FAILED\n'
            'test result: FAILED. 2 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out;\n',
            encoding='utf-8')
        proof = dict(logPath=workflow.relative(root, log), logSha256=workflow.file_hash(log), passed=False)
        report = self.evidence / 'workspace-test-evidence.json'
        report.write_bytes(workflow.encoded(proof))
        execution = result['rows'][2]['execution']
        execution.update(exitCode=101, failureClass=None, stopReason=None,
            actualCommand=['cargo', 'test', '--locked', '--workspace', '--no-fail-fast'],
            stdout=workflow.relative(root, log), directCargoProof=dict(
                report=workflow.relative(root, report), reportSha256=workflow.file_hash(report),
                testEvidence=proof))
        result['verifiedNewEvidenceSha256'] = {workflow.relative(root, path): workflow.file_hash(path)
            for path in (report, log)}
        destination.write_bytes(workflow.encoded(result))
        return result

    def test_workspace_failure_names_the_exact_test_without_counting_attributions_twice(self):
        progress = self.collect_workspace_failure(self.root, {}, self.evidence / 'fixture.json')
        result = self.publish(lambda *_: progress)
        self.assertEqual(9, result['required']['Fail'])
        self.assertEqual(['graph::tests::preserves_original_run'], result['failedTests'])
        self.assertEqual(1, result['failedTestEvents'])
        self.assertEqual(1, result['failedBatchCount'])
        self.assertEqual(0, result['infrastructureStopCount'])
        self.assertEqual('UNVERIFIED', result['certification'])
        self.assertIn('定向复现并定位：graph::tests::preserves_original_run',
            workflow.read(self.board_path)['activeBatch']['nextSequence'])

    def test_direct_cargo_failure_counts_sources_instead_of_repeated_commands(self):
        for shared_log in (False, True):
            with self.subTest(shared_log=shared_log):
                progress = self.collect_workspace_failure(self.root, {}, self.evidence / 'fixture.json')
                execution = dict(progress['rows'][2]['execution'])
                if not shared_log:
                    log = self.evidence / 'second.stdout'
                    log.write_bytes((self.root / execution['stdout']).read_bytes())
                    proof = dict(execution['directCargoProof']['testEvidence'],
                        logPath=workflow.relative(self.root, log), logSha256=workflow.file_hash(log))
                    report = self.evidence / 'second-test-evidence.json'
                    report.write_bytes(workflow.encoded(proof))
                    execution.update(stdout=workflow.relative(self.root, log), directCargoProof=dict(
                        report=workflow.relative(self.root, report), reportSha256=workflow.file_hash(report),
                        testEvidence=proof))
                    progress['verifiedNewEvidenceSha256'].update(
                        (workflow.relative(self.root, path), workflow.file_hash(path)) for path in (report, log))
                progress['rows'].append(dict(name='second-cargo-gate', required=True, status='Fail',
                    execution=execution))
                progress['counts']['requiredRows']['Fail'] += 1
                result = self.publish(lambda *_: progress)
                expected = 1 if shared_log else 2
                self.assertEqual(expected, result['failedBatchCount'])
                self.assertEqual(expected, result['failedTestEvents'])
                self.assertEqual(['graph::tests::preserves_original_run'], result['failedTests'])

    def test_workspace_compilation_failure_keeps_fail_without_inventing_a_test(self):
        progress = self.collect_workspace_failure(self.root, {}, self.evidence / 'fixture.json',
            text='error[E0308]: mismatched types\nerror: could not compile claw-runtime\n')
        result = self.publish(lambda *_: progress)
        self.assertEqual(9, result['required']['Fail'])
        self.assertEqual([], result['failedTests'])
        self.assertEqual(0, result['failedTestEvents'])
        self.assertEqual(1, result['failedBatchCount'])
        self.assertIn('先定位原 required 失败：test-workspace',
            workflow.read(self.board_path)['activeBatch']['nextSequence'])

    def test_workspace_failure_without_proof_does_not_parse_unbound_stdout(self):
        progress = self.collect_workspace_failure(self.root, {}, self.evidence / 'fixture.json')
        progress['rows'][2]['execution']['directCargoProof'] = None
        result = self.publish(lambda *_: progress)
        self.assertEqual(9, result['required']['Fail'])
        self.assertEqual([], result['failedTests'])
        self.assertEqual(0, result['failedBatchCount'])

    def test_workspace_failure_rejects_unbound_or_changed_proof_and_log_before_publication(self):
        for changed in ('report-unbound', 'report-hash', 'proof-content', 'log-unbound', 'log-hash', 'log-path'):
            with self.subTest(changed=changed):
                progress = self.collect_workspace_failure(self.root, {}, self.evidence / 'fixture.json')
                direct = progress['rows'][2]['execution']['directCargoProof']
                proof = direct['testEvidence']
                if changed == 'report-unbound':
                    progress['verifiedNewEvidenceSha256'].pop(direct['report'])
                elif changed == 'report-hash':
                    (self.root / direct['report']).write_bytes(b'{}\n')
                elif changed == 'proof-content':
                    proof['logSha256'] = 'other-log'
                elif changed == 'log-unbound':
                    progress['verifiedNewEvidenceSha256'].pop(proof['logPath'])
                elif changed == 'log-hash':
                    (self.root / proof['logPath']).write_text('replacement\n', encoding='utf-8')
                else:
                    progress['rows'][2]['execution']['stdout'] = 'other.stdout'
                before = {path: path.read_bytes() for path in (self.board_path, self.current)}
                with self.assertRaisesRegex(ValueError, 'Direct Cargo'):
                    self.publish(lambda *_: progress)
                self.assertEqual(before, {path: path.read_bytes() for path in before})

    def test_manual_board_edit_marks_generated_view_stale(self):
        self.publish()
        board = workflow.read(self.board_path)
        board['activeBatch']['rows'][0]['currentScope'] = 'operator amendment'
        workflow.atomic_write(self.board_path, workflow.encoded(board))
        state = workflow.status(self.root, self.board_path)
        self.assertTrue(state['needsSync'])
        self.assertIn('view', state['viewMismatches'])

    def test_tampered_content_addressed_snapshot_requires_sync(self):
        self.publish()
        snapshot = self.root / workflow.read(self.board_path)['activeBatch']['requiredCoverage']
        snapshot.write_text('{}\n', encoding='utf-8')
        state = workflow.status(self.root, self.board_path)
        self.assertTrue(state['needsSync'])
        self.assertIn('requiredCoverage', state['viewMismatches'])
        with self.assertRaisesRegex(ValueError, 'Immutable progress snapshot changed'):
            self.publish()
        self.assertEqual('{}\n', snapshot.read_text(encoding='utf-8'))
        self.assertTrue(workflow.status(self.root, self.board_path)['needsSync'])

    def test_generated_row_evidence_keeps_only_current_snapshot_and_original_evidence(self):
        original = self.evidence / 'original-proof.json'
        original.write_text('{}', encoding='utf-8')
        original_name = workflow.relative(self.root, original)
        for row in self.board['activeBatch']['rows'][:3]:
            row['evidence'] = [original_name]
        self.write_board()
        self.publish()
        old_snapshot = workflow.read(self.board_path)['activeBatch']['requiredCoverage']
        self.publish(lambda root, config, output: self.collect(root, config, output, state='NotRun'))
        active = workflow.read(self.board_path)['activeBatch']
        self.assertNotEqual(old_snapshot, active['requiredCoverage'])
        for row in active['rows'][:3]:
            self.assertEqual([active['requiredCoverage'], original_name], row['evidence'])
        self.assertTrue((self.root / old_snapshot).is_file())

    def test_external_output_edit_during_collection_is_preserved(self):
        for name in ('board', 'view', 'current'):
            with self.subTest(output=name):
                fixture = WorkflowTests()
                fixture.setUp()
                try:
                    target = {'board': fixture.board_path, 'view': fixture.view,
                              'current': fixture.current}[name]
                    def edited_collect(root, config, output):
                        target.write_text('operator edit', encoding='utf-8')
                        return fixture.collect(root, config, output)
                    with self.assertRaisesRegex(ValueError, 'Concurrent edit preserved'):
                        fixture.publish(edited_collect)
                    self.assertEqual('operator edit', target.read_text(encoding='utf-8'))
                    self.assertFalse((fixture.root / '.tmp/mainline-workflow/pending.json').exists())
                finally:
                    fixture.tearDown()

    def test_recovery_after_each_published_output_and_terminal_marker(self):
        # First publication writes view, CURRENT, history, snapshot, board, then the terminal marker.
        for interrupted_write in range(1, 7):
            with self.subTest(write=interrupted_write):
                fixture = WorkflowTests()
                fixture.setUp()
                try:
                    original_write = workflow.atomic_write
                    writes = 0
                    work = fixture.root / '.tmp/mainline-workflow'
                    def interrupt(path, payload):
                        nonlocal writes
                        original_write(path, payload)
                        if not (work / 'pending.json').exists() or path == work / 'pending.json':
                            return
                        writes += 1
                        if writes == interrupted_write:
                            raise OSError('simulated post-write interruption')
                    with mock.patch.object(workflow, 'atomic_write', side_effect=interrupt):
                        with self.assertRaisesRegex(OSError, 'post-write interruption'):
                            fixture.publish()
                    self.assertTrue((work / 'pending.json').exists())
                    self.assertTrue(workflow.recover(fixture.root, work))
                    self.assertFalse((work / 'pending.json').exists())
                    self.assertFalse(workflow.status(fixture.root, fixture.board_path)['needsSync'])
                    self.assertEqual([], list(work.glob('stage-*')))
                finally:
                    fixture.tearDown()

    def test_interrupted_publish_recovers_only_old_or_new_hashes(self):
        work = self.root / '.tmp/mainline-workflow'
        original = workflow.recover
        calls = 0
        def interrupt(root, directory):
            nonlocal calls
            calls += 1
            if calls == 2:
                raise OSError('simulated process interruption')
            return original(root, directory)
        with mock.patch.object(workflow, 'recover', side_effect=interrupt):
            with self.assertRaisesRegex(OSError, 'interruption'):
                self.publish()
        self.assertTrue((work / 'pending.json').exists())
        self.assertTrue(workflow.status(self.root, self.board_path)['pendingPublication'])
        self.assertTrue(original(self.root, work))
        self.assertFalse((work / 'pending.json').exists())
        self.assertFalse(workflow.status(self.root, self.board_path)['needsSync'])

    def test_external_edit_during_recovery_is_preserved(self):
        work = self.root / '.tmp/mainline-workflow'
        stage = work / 'stage-fixture'
        stage.mkdir(parents=True)
        target = self.view
        candidate = stage / 'view.md'
        candidate.write_text('candidate', encoding='utf-8')
        board_candidate = stage / 'board.json'
        staged_board = workflow.read(self.board_path)
        staged_board['activeBatch']['workflow'] = dict(config=dict(view='docs/board.md', current='CURRENT.md',
            evidenceDir='.sisyphus/evidence/task-r1'), currentHistory='.sisyphus/evidence/task-r1/history.md')
        board_candidate.write_bytes(workflow.encoded(staged_board))
        files = [dict(target=workflow.relative(self.root, target), candidate='view.md', old='0' * 64,
            new=workflow.file_hash(candidate)), dict(target='.sisyphus/evidence/task-r1/history.md',
            candidate='history.md', old=None, new=workflow.digest(b'history')),
            dict(target=workflow.relative(self.root, self.board_path), candidate='board.json',
            old=workflow.file_hash(self.board_path), new=workflow.file_hash(board_candidate))]
        (stage / 'history.md').write_bytes(b'history')
        owner = dict(owner=workflow.OWNER, terminal=False,
            files={item['candidate']: item['new'] for item in files})
        (stage / 'owner.json').write_bytes(workflow.encoded(owner))
        transaction = dict(stage=workflow.relative(self.root, stage),
            board=workflow.relative(self.root, self.board_path), files=files)
        workflow.atomic_write(work / 'pending.json', workflow.encoded(transaction))
        target.write_text('operator edit', encoding='utf-8')
        with self.assertRaisesRegex(ValueError, 'Concurrent edit preserved'):
            workflow.recover(self.root, work)
        self.assertEqual('operator edit', target.read_text(encoding='utf-8'))

    def test_writer_lock_rejects_second_writer(self):
        with workflow.workflow_lock(self.root):
            with self.assertRaises((BlockingIOError, OSError)):
                with workflow.workflow_lock(self.root):
                    pass

    def test_clean_only_removes_hash_bound_owned_terminal_stage(self):
        with workflow.workflow_lock(self.root) as work:
            owned = work / 'stage-owned'
            owned.mkdir()
            payload = owned / 'candidate.json'
            payload.write_text('{}', encoding='utf-8')
            owner = dict(owner=workflow.OWNER, terminal=True, files={'candidate.json': workflow.file_hash(payload)})
            (owned / 'owner.json').write_bytes(workflow.encoded(owner))
            foreign = work / 'stage-foreign'
            foreign.mkdir()
            (foreign / 'user.txt').write_text('keep', encoding='utf-8')
            self.assertEqual(['.tmp/mainline-workflow/stage-owned'], workflow.clean_stages(self.root, work))
            self.assertTrue(payload.exists())
            workflow.clean_stages(self.root, work, apply=True)
            self.assertFalse(owned.exists())
            self.assertTrue((foreign / 'user.txt').exists())

    def test_run_rejects_unpublished_configuration_override(self):
        with mock.patch.object(workflow, 'ROOT', self.root), \
             mock.patch.object(workflow.subprocess, 'Popen') as start, \
             mock.patch.object(workflow, 'sync') as publish:
            with self.assertRaisesRegex(ValueError, 'board-configured'):
                workflow.main(['run', 'run-one', '--board', str(self.board_path),
                    '--evidence-dir', '.sisyphus/evidence/different-attempt'])
        start.assert_not_called()
        publish.assert_not_called()

    def test_run_preserves_test_exit_and_always_syncs(self):
        spec = dict(command=['cargo', 'test'],
                    registration=dict(name='runtime-all-contracts', command=['cargo', 'test']))
        (self.evidence / 'run-one.spec.json').write_bytes(workflow.encoded(spec))
        self.baseline.write_bytes(workflow.encoded(self.coverage_baseline([dict(
            name='runtime-all-contracts', registeredCommand=['cargo', 'test'])])))
        runner = self.root / 'scripts/mainline-run.py'
        runner.write_text('# fixture\n', encoding='utf-8')
        child = mock.Mock()
        child.wait.return_value = 7
        with mock.patch.object(workflow, 'ROOT', self.root), \
             mock.patch.object(workflow.subprocess, 'Popen', return_value=child) as run, \
             mock.patch.object(workflow, 'sync', return_value={'changed': True}) as sync:
            code = workflow.main(['run', 'run-one', '--board', str(self.board_path),
                '--evidence-dir', str(self.evidence), '--baseline', str(self.evidence / 'baseline.json')])
        self.assertEqual(7, code)
        run.assert_called_once()
        self.assertEqual(['--board', str(self.board_path), 'run-one'], run.call_args.args[0][-3:])
        sync.assert_called_once()
        run.reset_mock()
        child.wait.return_value = 0
        with mock.patch.object(workflow, 'ROOT', self.root), \
             mock.patch.object(workflow.subprocess, 'Popen', return_value=child) as waived_run, \
             mock.patch.object(workflow, 'sync', return_value={'changed': True}):
            self.assertEqual(0, workflow.main(['run', 'run-one', '--board', str(self.board_path),
                '--evidence-dir', str(self.evidence), '--baseline', str(self.evidence / 'baseline.json'),
                '--allow-cache-over-budget']))
        waived_run.assert_called_once()
        self.assertEqual(['--board', str(self.board_path), '--allow-cache-over-budget', 'run-one'],
                         waived_run.call_args.args[0][-4:])
        with mock.patch.object(workflow, 'ROOT', self.root):
            with self.assertRaisesRegex(ValueError, 'only accepted by run'):
                workflow.main(['status', '--board', str(self.board_path), '--allow-cache-over-budget'])
        spec['command'] = ['cargo', 'test', '--ignored']
        (self.evidence / 'wrong-command.spec.json').write_bytes(workflow.encoded(spec))
        with mock.patch.object(workflow, 'ROOT', self.root), \
             mock.patch.object(workflow.subprocess, 'Popen') as rejected:
            with self.assertRaisesRegex(ValueError, 'not an exact registered command'):
                workflow.main(['run', 'wrong-command', '--board', str(self.board_path),
                    '--evidence-dir', str(self.evidence), '--baseline', str(self.evidence / 'baseline.json')])
        rejected.assert_not_called()
        child.wait.side_effect = [KeyboardInterrupt(), 130]
        def after_terminal(*_):
            self.assertEqual(3, child.wait.call_count)
            return dict(changed=True)
        with mock.patch.object(workflow, 'ROOT', self.root), \
             mock.patch.object(workflow.subprocess, 'Popen', return_value=child), \
             mock.patch.object(workflow, 'sync', side_effect=after_terminal) as sync:
            self.assertEqual(130, workflow.main(['run', 'run-one', '--board', str(self.board_path),
                '--evidence-dir', str(self.evidence), '--baseline', str(self.evidence / 'baseline.json')]))
        sync.assert_called_once()
        child.wait.side_effect = OSError('wait failed')
        child.poll.return_value = None
        with mock.patch.object(workflow, 'ROOT', self.root), \
             mock.patch.object(workflow.subprocess, 'Popen', return_value=child), \
             mock.patch.object(workflow, 'sync') as withheld:
            self.assertEqual(1, workflow.main(['run', 'run-one', '--board', str(self.board_path),
                '--evidence-dir', str(self.evidence), '--baseline', str(self.evidence / 'baseline.json')]))
        withheld.assert_not_called()
        (self.evidence / 'run-one-result.json').write_text('{}', encoding='utf-8')
        with mock.patch.object(workflow, 'ROOT', self.root), \
             mock.patch.object(workflow.subprocess, 'Popen') as repeated:
            with self.assertRaisesRegex(ValueError, 'already has an execution attempt'):
                workflow.main(['run', 'run-one', '--board', str(self.board_path),
                    '--evidence-dir', str(self.evidence), '--baseline', str(self.evidence / 'baseline.json')])
        repeated.assert_not_called()

    def test_run_watchdog_stops_only_owned_container_and_records_unverified_receipt(self):
        spec = dict(command=['cargo', 'test'],
                    registration=dict(name='runtime-all-contracts', command=['cargo', 'test']))
        spec_path = self.evidence / 'run-one.spec.json'
        spec_path.write_bytes(workflow.encoded(spec))
        self.baseline.write_bytes(workflow.encoded(self.coverage_baseline([dict(
            name='runtime-all-contracts', registeredCommand=['cargo', 'test'])])))
        runner_path = self.root / 'scripts/mainline-run.py'
        runner_path.write_text('# fixture\n', encoding='utf-8')
        contract = dict(specSha256=workflow.file_hash(spec_path), registration=spec['registration'],
            containerOwner='owner-token', argv=['docker', '--context', 'desktop-linux', 'run',
                '--name', 'fsq-claw-run-one', '--label', 'fsq-claw.mainline-run=owner-token',
                '--', 'cargo', 'test'])
        child = mock.Mock()
        child.wait.side_effect = [subprocess.TimeoutExpired(['python', 'runner'], 1), 7]
        stop = mock.Mock(return_value=dict(containerStopped=True))
        def start_runner(*_args, **_kwargs):
            (self.evidence / 'run-one-contract.json').write_bytes(workflow.encoded(contract))
            return child
        with mock.patch.object(workflow, 'ROOT', self.root), \
             mock.patch.object(workflow, 'RUNNER_WATCHDOG_SECONDS', 1), \
             mock.patch.object(workflow, 'RUNNER_FINALIZE_SECONDS', 1), \
             mock.patch.object(workflow.subprocess, 'Popen', side_effect=start_runner), \
             mock.patch.object(workflow.runpy, 'run_path', return_value=dict(stop_owned=stop)), \
             mock.patch.object(workflow, 'sync', return_value={'changed': True}) as sync:
            code = workflow.main(['run', 'run-one', '--board', str(self.board_path),
                '--evidence-dir', str(self.evidence), '--baseline', str(self.evidence / 'baseline.json')])
        self.assertEqual(124, code)
        stop.assert_called_once_with(['docker', '--context', 'desktop-linux'],
            'fsq-claw-run-one', 'owner-token', immediate=True)
        child.kill.assert_not_called()
        sync.assert_called_once()
        receipt = workflow.read(self.evidence / 'run-one-supervisor.json')
        self.assertEqual('WatchdogTimeout', receipt['trigger'])
        self.assertTrue(receipt['runnerTerminated'])
        self.assertEqual(7, receipt['runnerExitCode'])
        self.assertTrue(receipt['receiptWritten'])
        self.assertEqual('UNVERIFIED; runner supervision ended without a gate pass', receipt['certification'])
        self.assertIn('.sisyphus/evidence/task-r1/run-one-supervisor.json',
            workflow.receipt_inventory(self.root, dict(evidenceDir='.sisyphus/evidence/task-r1',
                baseline='.sisyphus/evidence/task-r1/baseline.json')))
        with mock.patch.object(workflow, 'ROOT', self.root), \
             mock.patch.object(workflow.subprocess, 'Popen') as repeated:
            with self.assertRaisesRegex(ValueError, 'already has an execution attempt'):
                workflow.main(['run', 'run-one', '--board', str(self.board_path),
                    '--evidence-dir', str(self.evidence), '--baseline', str(self.evidence / 'baseline.json')])
        repeated.assert_not_called()

    def test_runner_supervisor_preserves_contract_mismatch_and_bounds_interrupt_retries(self):
        spec_path = self.evidence / 'run-one.spec.json'
        spec = dict(command=['cargo', 'test'],
            registration=dict(name='runtime-all-contracts', command=['cargo', 'test']))
        spec_path.write_bytes(workflow.encoded(spec))
        contract_path = self.evidence / 'run-one-contract.json'
        contract_path.write_bytes(workflow.encoded(dict(specSha256='wrong', registration=spec['registration'],
            containerOwner='owner-token', argv=['docker', 'run', '--name', 'fsq-claw-run-one'])))
        with mock.patch.object(workflow.runpy, 'run_path') as load_runner:
            result = workflow.stop_registered_container(self.root, '.sisyphus/evidence/task-r1',
                'run-one', spec_path, spec)
        self.assertFalse(result['attempted'])
        self.assertIn('does not match', result['error'])
        load_runner.assert_not_called()
        child = mock.Mock()
        child.wait.side_effect = [KeyboardInterrupt(), KeyboardInterrupt()]
        child.poll.return_value = None
        with mock.patch.object(workflow.time, 'monotonic', side_effect=[0, 1, 2, 3, 4]), \
             mock.patch.object(workflow, 'RUNNER_INTERRUPT_GRACE_SECONDS', 2):
            code, interrupted, timed_out = workflow.wait_bounded(child, 20)
        self.assertIsNone(code)
        self.assertTrue(interrupted)
        self.assertTrue(timed_out)
        self.assertEqual(2, child.wait.call_count)
        child = mock.Mock()
        child.wait.return_value = 0
        with mock.patch.object(workflow.time, 'monotonic', side_effect=[0, 0, 2]):
            code, interrupted, timed_out = workflow.wait_bounded(child, 1)
        self.assertEqual(0, code)
        self.assertFalse(interrupted)
        self.assertTrue(timed_out)
        child.wait.assert_called_once()
        child = mock.Mock()
        child.wait.return_value = 0
        with mock.patch.object(workflow.time, 'monotonic', side_effect=[0, 0, 1]):
            code, interrupted, timed_out = workflow.wait_bounded(child, 1)
        self.assertEqual(0, code)
        self.assertFalse(interrupted)
        self.assertTrue(timed_out)

    def test_watchdog_finalization_exception_with_exited_runner_withholds_publication(self):
        spec = dict(command=['cargo', 'test'],
            registration=dict(name='runtime-all-contracts', command=['cargo', 'test']))
        spec_path = self.evidence / 'run-three.spec.json'
        spec_path.write_bytes(workflow.encoded(spec))
        self.baseline.write_bytes(workflow.encoded(self.coverage_baseline([dict(
            name='runtime-all-contracts', registeredCommand=['cargo', 'test'])])))
        child = mock.Mock()
        child.poll.return_value = 0
        with mock.patch.object(workflow, 'ROOT', self.root), \
             mock.patch.object(workflow, 'RUNNER_WATCHDOG_SECONDS', 1), \
             mock.patch.object(workflow.subprocess, 'Popen', return_value=child), \
             mock.patch.object(workflow, 'wait_bounded', return_value=(None, False, True)), \
             mock.patch.object(workflow, 'finalize_runner', side_effect=RuntimeError('receipt path failed')), \
             mock.patch.object(workflow, 'sync') as sync:
            code = workflow.main(['run', 'run-three', '--board', str(self.board_path),
                '--evidence-dir', str(self.evidence), '--baseline', str(self.evidence / 'baseline.json')])
        self.assertEqual(124, code)
        sync.assert_not_called()

    def test_runner_supervisor_marks_unproven_cleanup_unverified_after_bounded_kill(self):
        spec = dict(command=['cargo', 'test'],
            registration=dict(name='runtime-all-contracts', command=['cargo', 'test']))
        spec_path = self.evidence / 'run-two.spec.json'
        spec_path.write_bytes(workflow.encoded(spec))
        child = mock.Mock()
        child.wait.side_effect = [
            subprocess.TimeoutExpired(['python', 'runner'], 1),
            137,
        ]
        with mock.patch.object(workflow, 'RUNNER_FINALIZE_SECONDS', 1), \
             mock.patch.object(workflow, 'RUNNER_KILL_SECONDS', 1):
            code, terminated, receipt = workflow.finalize_runner(self.root, child,
                '.sisyphus/evidence/task-r1', 'run-two', spec_path, spec,
                'WatchdogTimeout', '2026-12-12T00:00:00+00:00')
        self.assertEqual(137, code)
        self.assertTrue(terminated)
        child.kill.assert_called_once()
        self.assertFalse(receipt['containerCleanup']['attempted'])
        self.assertTrue(receipt['runnerTerminated'])
        self.assertTrue(receipt['receiptWritten'])
        self.assertEqual('UNVERIFIED; runner supervision ended without a gate pass', receipt['certification'])
        self.assertFalse((self.evidence / 'run-two-result.json').exists())
        self.assertTrue((self.evidence / 'run-two-supervisor.json').is_file())


if __name__ == '__main__':
    unittest.main()
