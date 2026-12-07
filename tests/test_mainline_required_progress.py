"""Fast in-memory regressions for the independent required-progress mapper."""
from pathlib import Path
import argparse
import ast
import copy
import hashlib
import json
import runpy
import shutil
import sys
import tempfile
import unittest
from unittest.mock import patch

UPDATER = Path(__file__).resolve().parents[1] / 'scripts/mainline-required-progress.py'


class RequiredProgressTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        # Importing helpers must never parse CLI arguments or invoke mapper main.
        with patch.object(argparse.ArgumentParser, 'parse_args', side_effect=AssertionError('main invoked')):
            cls.helpers = runpy.run_path(str(UPDATER), run_name='required_progress_fixture')
            cls.runner = runpy.run_path(str(UPDATER.with_name('mainline-run.py')), run_name='runner_fixture')
            cls.workflow = runpy.run_path(str(UPDATER.with_name('mainline-workflow.py')),
                                          run_name='mainline_workflow_fixture')

    @staticmethod
    def successful_receipt():
        return dict(result='Pass', exitCode=0, stopReason=None, post={'withinBudget': True})

    @staticmethod
    def rows():
        return {
            'required': dict(name='required', required=True, status='Fail',
                             registeredCommand=['cargo', 'check'],
                             execution={'status': 'Fail', 'evidence': 'old-receipt'}, previousAttempts=[]),
            'other-required': dict(name='other-required', required=True, status='NotRun'),
            'advisory': dict(name='advisory', required=False, status='NotRun'),
        }

    @staticmethod
    def execution(state='Pass', platform='Windows host pwsh'):
        return dict(status=state, actualCommand=['cargo', 'check'], platform=platform)

    def test_updater_parses_and_import_exposes_helpers_without_main(self):
        ast.parse(UPDATER.read_text(encoding='utf-8'))
        self.assertEqual(self.helpers['__name__'], 'required_progress_fixture')
        for name in ('outcome', 'section_complete', 'overlay', 'main'):
            self.assertTrue(callable(self.helpers[name]), name)

    def test_successful_stable_in_budget_receipt_passes(self):
        self.assertEqual(self.helpers['outcome'](self.successful_receipt(), True), 'Pass')

    def test_source_drift_prevents_pass_even_with_zero_exit(self):
        self.assertEqual(self.helpers['outcome'](self.successful_receipt(), False), 'Fail')

    def test_nonzero_child_exit_prevents_pass(self):
        receipt = self.successful_receipt()
        receipt['exitCode'] = 101
        self.assertEqual(self.helpers['outcome'](receipt, True), 'Fail')

    def test_recorded_failure_prevents_pass_even_with_zero_exit(self):
        receipt = self.successful_receipt()
        receipt['result'] = 'Fail'
        self.assertEqual(self.helpers['outcome'](receipt, True), 'Fail')

    def test_sampler_and_time_stops_prevent_pass(self):
        for reason in ('SamplerFailed', 'SamplerStateUncertain', 'StoppedByTimeBound', 'StoppedByBudgetObservation'):
            with self.subTest(reason=reason):
                receipt = self.successful_receipt()
                receipt['stopReason'] = reason
                self.assertEqual(self.helpers['outcome'](receipt, True), 'Fail')

    def test_postflight_budget_failure_or_missing_proof_prevents_pass(self):
        for post in ({'withinBudget': False}, {}):
            with self.subTest(post=post):
                receipt = self.successful_receipt()
                receipt['post'] = post
                self.assertEqual(self.helpers['outcome'](receipt, True), 'Fail')

    def test_complete_nonzero_section_is_accepted(self):
        section = dict(RunningTests=1, ExecutedTests=1, MissingTests=[], SectionHeader='Running tests/wanted.rs')
        self.assertTrue(self.helpers['section_complete'](section))

    def test_missing_zero_or_incomplete_section_is_rejected(self):
        section = dict(RunningTests=1, ExecutedTests=1, MissingTests=[], SectionHeader='Running tests/wanted.rs')
        self.assertFalse(self.helpers['section_complete'](None))
        for key, value in (('RunningTests', 0), ('ExecutedTests', 0),
                           ('MissingTests', ['required_case']), ('SectionHeader', '')):
            with self.subTest(field=key):
                changed = dict(section)
                changed[key] = value
                self.assertFalse(self.helpers['section_complete'](changed))

    def test_overlay_rejects_different_argv_before_mutation(self):
        rows = self.rows()
        initial = copy.deepcopy(rows)
        execution = self.execution()
        execution['actualCommand'] = ['cargo', 'check', '--different']
        with self.assertRaises(AssertionError):
            self.helpers['overlay'](rows, 'required', execution)
        self.assertEqual(rows, initial)

    def test_overlay_preserves_the_exact_previous_execution(self):
        rows = self.rows()
        previous = copy.deepcopy(rows['required']['execution'])
        self.helpers['overlay'](rows, 'required', self.execution())
        self.assertEqual(rows['required']['previousAttempts'], [previous])
        self.assertFalse(rows['required']['fullGateExecution'])
        self.assertEqual(rows['required']['certification'], 'UNVERIFIED')

    def test_latest_failure_replaces_pass_without_adding_rows(self):
        rows = self.rows()
        original_names = set(rows)
        required_count = sum(row['required'] for row in rows.values())
        passed = self.execution()
        self.helpers['overlay'](rows, 'required', passed)
        self.helpers['overlay'](rows, 'required', self.execution('Fail'))
        self.assertEqual(rows['required']['status'], 'Fail')
        self.assertEqual(rows['required']['previousAttempts'][-1], passed)
        self.assertEqual(set(rows), original_names)
        self.assertEqual(sum(row['required'] for row in rows.values()), required_count)
        self.assertEqual(rows['other-required']['status'], 'NotRun')

    def test_platform_projection_does_not_relabel_host_execution(self):
        rows = self.rows()
        self.helpers['overlay'](rows, 'required', self.execution())
        self.assertFalse(rows['required']['linuxContainerExecution'])
        self.helpers['overlay'](rows, 'required', self.execution(platform='Linux unified candidate container'))
        self.assertTrue(rows['required']['linuxContainerExecution'])

    @staticmethod
    def source_bindings():
        legacy = {'scripts/check-test-execution.ps1': 'old-wrapper',
                  'tests/quality_runtime_contracts.ps1': 'old-tests', 'unchanged-module': 'module-sha'}
        current = dict(legacy, **{'scripts/check-test-execution.ps1': 'current-wrapper',
                                  'tests/quality_runtime_contracts.ps1': 'current-tests'})
        return legacy, {'sourceSha256': dict(current)}, {'sourceSha256': dict(current)}, current

    def test_current_sources_accept_only_fixture_and_review_bound_changes(self):
        self.helpers['compatible_sources'](*self.source_bindings())

    def test_current_sources_reject_unreviewed_wrapper_or_test(self):
        for name in ('scripts/check-test-execution.ps1', 'tests/quality_runtime_contracts.ps1'):
            with self.subTest(source=name):
                legacy, fixture, review, observed = self.source_bindings()
                review['sourceSha256'][name] = 'unreviewed-source'
                with self.assertRaises(AssertionError):
                    self.helpers['compatible_sources'](legacy, fixture, review, observed)

    def test_current_sources_reject_other_drift_and_old_wrapper_replay(self):
        for name in ('unchanged-module', 'scripts/check-test-execution.ps1'):
            with self.subTest(source=name):
                legacy, fixture, review, observed = self.source_bindings()
                observed[name] = 'unexpected-sha' if name == 'unchanged-module' else legacy[name]
                with self.assertRaises(AssertionError):
                    self.helpers['compatible_sources'](legacy, fixture, review, observed)

    def test_parser_replay_compatibility_is_limited_to_exact_parser_and_test_sources(self):
        legacy, fixture, review, observed = self.source_bindings()
        legacy['scripts/quality-contracts.psm1'] = 'historical-parser'
        replay = {'scripts/quality-contracts.psm1': 'replayed-parser',
                  'tests/quality_runtime_contracts.ps1': 'replayed-tests'}
        observed.update(replay)
        self.helpers['compatible_sources'](legacy, fixture, review, observed, replay)
        for name in ('unchanged-module', 'scripts/check-test-execution.ps1', 'scripts/quality-contracts.psm1'):
            with self.subTest(source=name):
                different = dict(observed, **{name: 'unbound-source'})
                with self.assertRaises(AssertionError):
                    self.helpers['compatible_sources'](legacy, fixture, review, different, replay)
        with self.assertRaises(AssertionError):
            self.helpers['compatible_sources'](legacy, fixture, review, observed,
                                               dict(replay, **{'unchanged-module': 'unreviewed'}))

    def parser_replay_fixture(self, root):
        """A sealed replay and its six real file bindings, with no product execution."""
        def write(name, value):
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(json.dumps(value), encoding='utf-8')
            return dict(path=name, sha256=self.helpers['sha'](path))

        parser = write('scripts/quality-contracts.psm1', 'parser')
        tests = write('tests/quality_runtime_contracts.ps1', 'tests')
        log = write('run/runtime.log', 'failure log')
        log.update(batchExitCode=101, batchPassed=False)
        outer = write('run/outer.json', dict(result='Fail', exitCode=1,
                      registration=dict(name='runtime-all-contracts')))
        outer.update(result='Fail', exitCode=1)
        report = write('run/report.json', dict(group='all', input=dict(head='head'), results=[
            dict(Result=dict(LogPath=log['path'], LogSha256=log['sha256'], Passed=False, ExitCode=101))]))
        replay = dict(schemaVersion=1, head='head', parserSource=parser, selfCheckTestSource=tests,
                      selfCheck=dict(exitCode=0, productTests=0), parserReplayInvocation=dict(exitCode=0),
                      historicalExecution=dict(outerResult=outer, wrapperReport=report, runtimeBatchLog=log,
                                               failure=dict(stillFailing=True)))
        path = root / 'replay.json'
        path.write_text(json.dumps(replay), encoding='utf-8')
        return path, replay

    def validate_parser_replay(self, root, path, expected_sha, head='head'):
        bound = {}
        def bind(candidate, expected):
            actual = self.helpers['sha'](candidate)
            self.assertEqual(actual, expected, str(candidate))
            bound[candidate.relative_to(root).as_posix()] = actual
        with patch.dict(self.helpers['parser_replay_sources'].__globals__,
                        {'ROOT': root, 'PARSER_REPLAY_SHA': expected_sha}):
            sources = self.helpers['parser_replay_sources'](path, bind, head)
        return sources, bound

    def test_bound_parser_replay_preserves_historical_failed_files(self):
        with tempfile.TemporaryDirectory(dir=self.helpers['ROOT'] / '.tmp') as name:
            root = Path(name)
            path, replay = self.parser_replay_fixture(root)
            before = {item: item.read_bytes() for item in root.rglob('*') if item.is_file()}
            sources, bound = self.validate_parser_replay(root, path, self.helpers['sha'](path))
            self.assertEqual(sources, {replay[key]['path']: replay[key]['sha256']
                                     for key in ('parserSource', 'selfCheckTestSource')})
            self.assertEqual(len(bound), 6)
            self.assertEqual(before, {item: item.read_bytes() for item in before})

    def test_parser_replay_rejects_receipt_or_bound_file_drift(self):
        for changed in ('replay.json', 'scripts/quality-contracts.psm1',
                        'tests/quality_runtime_contracts.ps1', 'run/outer.json',
                        'run/report.json', 'run/runtime.log'):
            with self.subTest(changed=changed), tempfile.TemporaryDirectory(dir=self.helpers['ROOT'] / '.tmp') as name:
                root = Path(name)
                path, _ = self.parser_replay_fixture(root)
                expected = self.helpers['sha'](path)
                target = root / changed
                target.write_bytes(target.read_bytes() + b' ')
                with self.assertRaises(AssertionError):
                    self.validate_parser_replay(root, path, expected)

    def test_parser_replay_rejects_head_mismatch(self):
        with tempfile.TemporaryDirectory(dir=self.helpers['ROOT'] / '.tmp') as name:
            root = Path(name)
            path, _ = self.parser_replay_fixture(root)
            with self.assertRaises(AssertionError):
                self.validate_parser_replay(root, path, self.helpers['sha'](path), 'other-head')

    def test_parser_replay_cannot_relabel_historical_failure_as_pass(self):
        with tempfile.TemporaryDirectory(dir=self.helpers['ROOT'] / '.tmp') as name:
            root = Path(name)
            path, replay = self.parser_replay_fixture(root)
            replay['historicalExecution']['outerResult']['result'] = 'Pass'
            path.write_text(json.dumps(replay), encoding='utf-8')
            with self.assertRaises(AssertionError):
                self.validate_parser_replay(root, path, self.helpers['sha'](path))

    @staticmethod
    def root_binding():
        binding = dict(runId='contracts-20261204-120001000-' + 'a' * 32,
                       containerId='b' * 64, wrapperPid=23, wrapperStartTicks='12345')
        identity = {key: binding[key] for key in ('containerId', 'wrapperPid', 'wrapperStartTicks')}
        identity['singleWrapper'] = True
        return binding, {'directories': ['older-run']}, {'directories': ['older-run', binding['runId']]}, identity

    def test_exact_root_directory_difference_and_process_identity_are_accepted(self):
        self.helpers['bound_directory'](*self.root_binding())

    def test_root_binding_rejects_cross_run_or_multiple_new_directories(self):
        for extra in ('different-run', 'second-new-run'):
            with self.subTest(directory=extra):
                binding, before, after, identity = self.root_binding()
                after['directories'] = [extra] if extra == 'different-run' else after['directories'] + [extra]
                with self.assertRaises(AssertionError):
                    self.helpers['bound_directory'](binding, before, after, identity)

    def test_root_binding_rejects_changed_or_nonexclusive_process(self):
        for field in ('containerId', 'wrapperPid', 'wrapperStartTicks', 'singleWrapper'):
            with self.subTest(field=field):
                binding, before, after, identity = self.root_binding()
                identity[field] = False if field == 'singleWrapper' else 'changed'
                with self.assertRaises(AssertionError):
                    self.helpers['bound_directory'](binding, before, after, identity)

    def test_missing_completed_batches_return_no_attribution_candidates(self):
        self.assertEqual(self.helpers['batch_names']({'batchReceiptSha256': {}}, []), [])
        for bound, observed in (({'batch-0000.json': 'sha'}, []), ({}, ['batch-0000.json'])):
            with self.subTest(bound=bound, observed=observed):
                with self.assertRaises(AssertionError):
                    self.helpers['batch_names']({'batchReceiptSha256': bound}, observed)

    @staticmethod
    def completed_batch():
        return dict(runId='current-run', batchIndex=0, scope='targeted-batch', group='all',
                    inputStable=None, fullGroupCompleted=False, inputSha256='input-sha',
                    batch={'Result': {'LogSha256': 'log-sha'}})

    def test_complete_receipt_keeps_its_exact_batch_payload(self):
        receipt = self.completed_batch()
        self.assertIs(self.helpers['checked_batch'](receipt, 0, 'current-run', 'input-sha', 'log-sha'), receipt['batch'])

    def test_batch_receipt_rejects_wrong_run_index_input_or_log_hash(self):
        for field, value in (('runId', 'old-run'), ('batchIndex', 1), ('inputSha256', 'wrong-input')):
            with self.subTest(field=field):
                receipt = self.completed_batch()
                receipt[field] = value
                with self.assertRaises(AssertionError):
                    self.helpers['checked_batch'](receipt, 0, 'current-run', 'input-sha', 'log-sha')
        with self.assertRaises(AssertionError):
            self.helpers['checked_batch'](self.completed_batch(), 0, 'current-run', 'input-sha', 'wrong-log')

    def test_batch_receipt_rejects_global_or_other_group_claim(self):
        for field, value in (('scope', 'full-gate'), ('group', 'skills'), ('inputStable', True), ('fullGroupCompleted', True)):
            with self.subTest(field=field):
                receipt = self.completed_batch()
                receipt[field] = value
                with self.assertRaises(AssertionError):
                    self.helpers['checked_batch'](receipt, 0, 'current-run', 'input-sha', 'log-sha')

    def named_report(self):
        locks = ('Cargo.lock', 'crates/claw-gui/package-lock.json')
        before = dict(head='fixture-head', status='## fixture\n M test\n',
                      sources={name: 'sha-' + str(index) for index, name in enumerate(locks)})
        inputs = dict(head=before['head'], dirty=[' M test'], locks=[
            dict(Path=str(self.helpers['ROOT'] / name), Hash=before['sources'][name]) for name in locks])
        result = dict(Passed=True, ExitCode=0, LogTruncated=False, RunningTests=87, ExecutedTests=87,
                      Sections=[dict(RunningTests=87, ExecutedTests=87, MissingTests=[], SectionHeader='Running unittests src/lib.rs')])
        report = dict(scope='targeted', name='named-contract', group='', inputStable=True,
                      input=inputs, finalInput=copy.deepcopy(inputs),
                      results=[dict(Targets='named-contract', Result=result)])
        return report, before

    def test_named_complete_stable_single_target_report_is_accepted(self):
        report, before = self.named_report()
        self.assertIs(self.helpers['named_batch'](report, 'named-contract', before), report['results'][0])

    def test_named_report_rejects_wrong_name_group_or_changed_inputs(self):
        for field, value in (('name', 'another-contract'), ('group', 'all'), ('inputStable', False)):
            with self.subTest(field=field):
                report, before = self.named_report(); report[field] = value
                with self.assertRaises(AssertionError):
                    self.helpers['named_batch'](report, 'named-contract', before)
        report, before = self.named_report(); report['finalInput']['dirty'] = []
        with self.assertRaises(AssertionError):
            self.helpers['named_batch'](report, 'named-contract', before)

    def test_named_report_rejects_duplicate_targets_and_incomplete_test_proof(self):
        for field, value in (('Targets', ['named-contract', 'extra']), ('ExecutedTests', 0),
                             ('RunningTests', 0), ('ExitCode', 1), ('LogTruncated', True),
                             ('Passed', False), ('MissingTests', ['required_case'])):
            with self.subTest(field=field):
                report, before = self.named_report(); batch = report['results'][0]
                if field == 'Targets': batch[field] = value
                elif field == 'MissingTests': batch['Result']['Sections'][0][field] = value
                else: batch['Result'][field] = value
                with self.assertRaises(AssertionError):
                    self.helpers['named_batch'](report, 'named-contract', before)
        report, before = self.named_report(); report['results'] *= 2
        with self.assertRaises(AssertionError):
            self.helpers['named_batch'](report, 'named-contract', before)

    def test_named_report_rejects_wrong_head_or_lock_binding(self):
        for field in ('head', 'locks'):
            with self.subTest(field=field):
                report, before = self.named_report()
                if field == 'head': report['input']['head'] = 'other-head'
                else: report['input']['locks'][0]['Hash'] = 'other-lock'
                report['finalInput'] = copy.deepcopy(report['input'])
                with self.assertRaises(AssertionError):
                    self.helpers['named_batch'](report, 'named-contract', before)

    @staticmethod
    def cargo_proof():
        command = ['cargo', 'test', '--locked', '--features', 'minimal']
        proof = dict(schemaVersion=1, name='test-minimal-profile', command=command,
                     parser='scripts/quality-contracts.psm1:Update-TestExecutionEvidence',
                     parserSha256='parser-sha', outerResultSha256='outer-sha',
                     stdoutSha256='stdout-sha', stderrSha256='stderr-sha',
                     passed=True, runningTests=107, executedTests=107, completeParentSummaries=9)
        before = {'sources': {'scripts/quality-contracts.psm1': 'parser-sha'}}
        receipt = dict(stdoutSha256='stdout-sha', stderrSha256='stderr-sha')
        return proof, 'test-minimal-profile', command, before, receipt, 'outer-sha'

    def test_direct_cargo_proof_accepts_exact_parser_input_result_and_logs(self):
        values = self.cargo_proof()
        self.assertIs(self.helpers['direct_cargo_proof'](*values), values[0])

    def test_direct_cargo_proof_rejects_wrong_registration_or_parser(self):
        for field, value in (('schemaVersion', 2), ('name', 'other-profile'),
                             ('command', ['cargo', 'test', '--different']),
                             ('parser', 'other-parser'), ('parserSha256', 'other-source')):
            with self.subTest(field=field):
                values = self.cargo_proof(); values[0][field] = value
                with self.assertRaises(AssertionError):
                    self.helpers['direct_cargo_proof'](*values)
        values = self.cargo_proof(); values[2][1] = 'check'
        with self.assertRaises(AssertionError):
            self.helpers['direct_cargo_proof'](*values)

    def test_direct_cargo_proof_rejects_unbound_outer_or_streams(self):
        for field in ('outerResultSha256', 'stdoutSha256', 'stderrSha256'):
            with self.subTest(field=field):
                values = self.cargo_proof(); values[0][field] = 'another-run'
                with self.assertRaises(AssertionError):
                    self.helpers['direct_cargo_proof'](*values)

    def test_direct_cargo_proof_rejects_failed_zero_or_incomplete_execution(self):
        for field, value in (('passed', False), ('runningTests', 0), ('executedTests', 0),
                             ('completeParentSummaries', 0)):
            with self.subTest(field=field):
                values = self.cargo_proof(); values[0][field] = value
                with self.assertRaises(AssertionError):
                    self.helpers['direct_cargo_proof'](*values)

    def test_workspace_failed_direct_proof_is_descriptive_and_cannot_be_pass(self):
        values = self.cargo_proof()
        proof, _, command, _, receipt, _ = values
        proof.update(name='test-workspace', passed=False, runningTests=0, executedTests=0,
                     completeParentSummaries=0, helperSha256='helper-sha', captureMode='merged-at-process')
        values[3]['sources']['scripts/mainline-test-evidence.ps1'] = 'helper-sha'
        receipt.update(result='Fail', exitCode=101)
        values = (proof, 'test-workspace', command, values[3], receipt, values[5],
                  dict(captureMode='merged-at-process'))
        self.assertIs(self.helpers['direct_cargo_proof'](*values), proof)
        proof.update(passed=True, runningTests=1, executedTests=1, completeParentSummaries=1)
        with self.assertRaises(AssertionError):
            self.helpers['direct_cargo_proof'](*values)

    def test_workspace_direct_proof_rejects_helper_and_process_capture_drift(self):
        for changed in ('helper', 'proof-capture', 'contract-capture', 'missing-contract'):
            with self.subTest(changed=changed):
                values = list(self.cargo_proof())
                values[0].update(name='test-workspace', helperSha256='helper-sha', captureMode='merged-at-process')
                values[1] = 'test-workspace'
                values[3]['sources']['scripts/mainline-test-evidence.ps1'] = 'helper-sha'
                values[4].update(result='Pass', exitCode=0)
                values.append(dict(captureMode='merged-at-process'))
                self.helpers['direct_cargo_proof'](*values)
                if changed == 'helper': values[0]['helperSha256'] = 'other-helper'
                elif changed == 'proof-capture': values[0]['captureMode'] = 'concatenated'
                elif changed == 'contract-capture': values[-1]['captureMode'] = 'separate-pipes'
                else: values[-1] = None
                with self.assertRaises(AssertionError):
                    self.helpers['direct_cargo_proof'](*values)

    @staticmethod
    def workspace_proof():
        registry = {
            'whole-contract': dict(SourceGate='test-workspace', SectionKind='tests/whole.rs',
                                   SectionBin='whole', Filter=None, RequiredTests=[]),
            'filtered-contract': dict(SourceGate='test-workspace', SectionKind='unittests src/lib.rs',
                                      SectionBin='crate', Filter='required', RequiredTests=[]),
        }
        sections = [dict(SectionHeader='Running whole', RunningTests=2, ExecutedTests=2,
                         MissingTests=[], FilterMatches=None),
                    dict(SectionHeader='Running crate', RunningTests=4, ExecutedTests=4,
                         MissingTests=[], FilterMatches=1)]
        proof = dict(captureMode='merged-at-process', logPath='workspace.stdout',
                     logSha256='log-sha', stdoutSha256='log-sha', workspaceAttribution=dict(
                         sourceGate='test-workspace', registrySource='scripts/quality-check.ps1',
                         registrySha256='registry-sha', runIdentity='outer-sha',
                         logPath='workspace.stdout', logSha256='log-sha',
                         rows=[dict(name=name, spec=copy.deepcopy(spec), section=section)
                               for (name, spec), section in zip(registry.items(), sections)]))
        before = {'sources': {'scripts/quality-check.ps1': 'registry-sha'}}
        return proof, before, 'outer-sha', registry, set(registry), 'Pass'

    def test_workspace_attribution_accepts_shared_parser_sections_without_new_execution(self):
        values = self.workspace_proof()
        before = copy.deepcopy(values)
        self.assertEqual(self.helpers['workspace_attributions'](*values),
                         {'whole-contract': 'Pass', 'filtered-contract': 'Pass'})
        self.assertEqual(values, before)

    def test_workspace_failed_parent_propagates_even_when_sections_are_missing(self):
        values = self.workspace_proof()
        for row in values[0]['workspaceAttribution']['rows']:
            row['section'] = None
        self.assertEqual(self.helpers['workspace_attributions'](*values[:-1], 'Fail'),
                         {'whole-contract': 'Fail', 'filtered-contract': 'Fail'})

    def test_new_workspace_failure_or_missing_proof_invalidates_previous_reference_pass(self):
        for source_state, expected in (('Fail', 'Fail'), ('Pass', 'NotRun')):
            with self.subTest(source_state=source_state):
                values = self.workspace_proof()
                rows = {name: dict(name=name, required=True, status='NotRun',
                                   registeredCommand=['cargo', 'test', name]) for name in values[4]}
                previous = self.helpers['workspace_attributions'](*values)
                for name, state in previous.items():
                    self.helpers['overlay'](rows, name, dict(status=state,
                        actualCommand=rows[name]['registeredCommand'], platform='Linux container',
                        sourceExecution='older-workspace'))
                current = self.helpers['workspace_attributions'](None, values[1], 'new-source', None,
                                                                  values[4], source_state)
                for name, state in current.items():
                    self.helpers['overlay'](rows, name, dict(status=state,
                        actualCommand=rows[name]['registeredCommand'], platform='Linux container',
                        sourceExecution='newer-workspace'))
                self.assertTrue(all(row['status'] == expected for row in rows.values()))
                self.assertTrue(all(row['previousAttempts'][-1]['status'] == 'Pass' for row in rows.values()))

    def test_workspace_pass_parent_cannot_borrow_missing_or_incomplete_section(self):
        for section in (None, dict(SectionHeader='Running whole', RunningTests=0,
                                   ExecutedTests=0, MissingTests=[], FilterMatches=None),
                        dict(SectionHeader='Running whole', RunningTests=2,
                             ExecutedTests=0, MissingTests=[], FilterMatches=None),
                        dict(SectionHeader='Running whole', RunningTests=2,
                             ExecutedTests=2, MissingTests=['missing-required'], FilterMatches=None)):
            with self.subTest(section=section):
                values = self.workspace_proof()
                values[0]['workspaceAttribution']['rows'][0]['section'] = section
                self.assertEqual(self.helpers['workspace_attributions'](*values)['whole-contract'], 'NotRun')

    def test_workspace_filter_requires_a_real_positive_match(self):
        for matches in (None, 0, -1):
            with self.subTest(matches=matches):
                values = self.workspace_proof()
                values[0]['workspaceAttribution']['rows'][1]['section']['FilterMatches'] = matches
                self.assertEqual(self.helpers['workspace_attributions'](*values)['filtered-contract'], 'NotRun')

    def test_workspace_attribution_rejects_wrong_source_run_registry_or_capture(self):
        for field, value in (('sourceGate', 'other-gate'), ('runIdentity', 'other-run'),
                             ('registrySource', 'other-registry'), ('registrySha256', 'other-source'),
                             ('logPath', 'other.stdout'), ('logSha256', 'other-log')):
            with self.subTest(field=field):
                values = self.workspace_proof()
                values[0]['workspaceAttribution'][field] = value
                with self.assertRaises(AssertionError):
                    self.helpers['workspace_attributions'](*values)
        for field, value in (('captureMode', 'concatenated'), ('stdoutSha256', 'other-log')):
            with self.subTest(field=field):
                values = self.workspace_proof(); values[0][field] = value
                with self.assertRaises(AssertionError):
                    self.helpers['workspace_attributions'](*values)

    def test_workspace_attribution_rejects_spec_drift_duplicate_or_missing_rows(self):
        for field, value in (('SourceGate', 'other-gate'), ('SectionKind', 'tests/other.rs'),
                             ('SectionBin', 'other'), ('Filter', 'easier'), ('RequiredTests', ['different'])):
            with self.subTest(field=field):
                values = self.workspace_proof()
                values[0]['workspaceAttribution']['rows'][0]['spec'][field] = value
                with self.assertRaises(AssertionError):
                    self.helpers['workspace_attributions'](*values)
        for change in ('duplicate', 'missing', 'coverage-mismatch'):
            with self.subTest(change=change):
                values = self.workspace_proof(); rows = values[0]['workspaceAttribution']['rows']
                if change == 'duplicate': rows[1] = rows[0]
                elif change == 'missing': rows.pop()
                else: values[4].add('missing-contract')
                with self.assertRaises(AssertionError):
                    self.helpers['workspace_attributions'](*values)

    def test_workspace_registry_projects_shared_catalog_without_powershell(self):
        values = self.workspace_proof()
        entries = dict(values[3], runtime=dict(SourceGate='runtime-all-contracts'))
        with patch.dict(self.helpers['workspace_registry'].__globals__,
                        {'current_quality_plan': lambda: dict(attributions=entries)}), \
                patch.object(self.helpers['subprocess'], 'run', side_effect=AssertionError('process started')):
            self.assertEqual(self.helpers['workspace_registry'](), values[3])

    def test_workspace_attribution_binds_shared_catalog_source(self):
        values = self.workspace_proof()
        attribution = values[0]['workspaceAttribution']
        attribution.update(registrySource='scripts/quality-gates.json', registrySha256='catalog-sha')
        values[1]['sources']['scripts/quality-gates.json'] = 'catalog-sha'
        attribution.update(plannerSource='scripts/quality-plan.py', plannerSha256='planner-sha')
        values[1]['sources']['scripts/quality-plan.py'] = 'planner-sha'
        self.assertTrue(all(state == 'Pass' for state in self.helpers['workspace_attributions'](*values).values()))
        values[1]['sources']['scripts/quality-gates.json'] = 'changed'
        with self.assertRaises(AssertionError):
            self.helpers['workspace_attributions'](*values)
        values[1]['sources']['scripts/quality-gates.json'] = 'catalog-sha'
        values[1]['sources']['scripts/quality-plan.py'] = 'changed'
        with self.assertRaises(AssertionError):
            self.helpers['workspace_attributions'](*values)

    @staticmethod
    def selector_batch():
        prefix = ['cargo', 'test', '--locked', '--no-fail-fast', '--color', 'never', '-p', 'claw',
                  '--no-default-features', '--features', 'linux-embedded']
        expected = dict(Command=prefix + ['--test', 'cli_integration', '--bin', 'claw', '--test', 'headless_host'],
                        Contracts=['explicit-skill-cli-contract', 'model-socket-admission-contract', 'headless-inspection-contract'])
        actual = dict(Command=prefix + ['--bin', 'claw', '--test', 'headless_host', '--test', 'cli_integration'],
                      Targets=['model-socket-admission-contract', 'headless-inspection-contract', 'explicit-skill-cli-contract'],
                      Result={'Sections': ['model-section', 'headless-section', 'cli-section']})
        return actual, expected

    def test_batch_accepts_selector_and_target_permutation_without_reordering_sections(self):
        actual, expected = self.selector_batch(); original = copy.deepcopy(actual)
        self.helpers['compatible_batch'](actual, expected)
        self.assertEqual(actual, original)
        actual['Command'] = list(expected['Command'])
        self.helpers['compatible_batch'](actual, expected)

    def test_batch_rejects_changed_package_feature_flags_or_selector_values(self):
        for position, value in ((7, 'other-package'), (10, 'minimal'), (8, '--all-features'),
                                (12, 'other-bin'), (14, 'other-test')):
            with self.subTest(position=position):
                actual, expected = self.selector_batch(); actual['Command'][position] = value
                with self.assertRaises(AssertionError):
                    self.helpers['compatible_batch'](actual, expected)

    def test_batch_rejects_missing_duplicate_odd_or_extra_selector_flags(self):
        for suffix in ([], ['--bin', 'claw', '--test', 'headless_host'],
                       ['--bin', 'claw', '--test', 'headless_host', '--test', 'cli_integration', '--test', 'cli_integration'],
                       ['--bin', 'claw', '--test', 'headless_host', '--test'],
                       ['--bin', 'claw', '--test', 'headless_host', '--test', 'cli_integration', '--lib'],
                       ['--bin', 'claw', '--test', 'headless_host', '--test', '--all-targets']):
            with self.subTest(suffix=suffix):
                actual, expected = self.selector_batch(); actual['Command'] = actual['Command'][:11] + suffix
                with self.assertRaises(AssertionError):
                    self.helpers['compatible_batch'](actual, expected)

    def test_batch_rejects_missing_extra_or_duplicate_contract_names(self):
        for names in ([], ['model-socket-admission-contract', 'headless-inspection-contract'],
                      ['model-socket-admission-contract', 'headless-inspection-contract', 'extra-contract'],
                      ['model-socket-admission-contract', 'headless-inspection-contract', 'explicit-skill-cli-contract', 'explicit-skill-cli-contract']):
            with self.subTest(names=names):
                actual, expected = self.selector_batch(); actual['Targets'] = names
                with self.assertRaises(AssertionError):
                    self.helpers['compatible_batch'](actual, expected)

    def test_latest_outer_discovers_only_its_hash_bound_report(self):
        root = self.helpers['ROOT']
        with tempfile.TemporaryDirectory(dir=root / '.tmp') as name:
            directory = Path(name)
            old = directory / 'runtime-old-result.json'
            latest = directory / 'runtime-new-result.json'
            old_report = directory / 'old' / 'result.json'
            new_report = directory / 'new' / 'result.json'
            old_report.parent.mkdir()
            new_report.parent.mkdir()
            old_report.write_text('{}', encoding='utf-8')
            new_report.write_text('{}', encoding='utf-8')
            for outer, report in ((old, old_report), (latest, new_report)):
                stdout = outer.with_name(outer.name.removesuffix('-result.json') + '.stdout')
                stdout.write_text(f'Targeted contract evidence: {report.parent}\n', encoding='utf-8')
                outer.write_text('{}', encoding='utf-8')
                outer_receipt = dict(registration=dict(name='runtime-all-contracts'),
                                     stdoutSha256=self.helpers['sha'](stdout))
                if outer == latest:
                    latest_receipt = outer_receipt
            self.assertEqual(self.helpers['discover_runtime_report'](
                [('2026-12-01', old, latest_receipt), ('2026-12-02', latest, latest_receipt)],
                []), new_report)

    def test_old_explicit_report_cannot_replace_latest_outer_report(self):
        root = self.helpers['ROOT']
        with tempfile.TemporaryDirectory(dir=root / '.tmp') as name:
            directory = Path(name)
            outer = directory / 'runtime-result.json'
            report = directory / 'new' / 'result.json'
            report.parent.mkdir()
            report.write_text('{}', encoding='utf-8')
            stdout = directory / 'runtime.stdout'
            stdout.write_text(f'Targeted contract evidence: {report.parent}\n', encoding='utf-8')
            outer.write_text('{}', encoding='utf-8')
            receipt = dict(registration=dict(name='runtime-all-contracts'),
                           stdoutSha256=self.helpers['sha'](stdout))
            with self.assertRaises(AssertionError):
                self.helpers['discover_runtime_report'](
                    [('2026-12-02', outer, receipt)], [], directory / 'old' / 'result.json')

    def test_unfinished_runtime_contract_prevents_fallback_to_old_success(self):
        root = self.helpers['ROOT']
        with tempfile.TemporaryDirectory(dir=root / '.tmp') as name:
            pending = Path(name) / 'runtime-pending-contract.json'
            pending.write_text(json.dumps(dict(registration=dict(name='runtime-all-contracts'))), encoding='utf-8')
            with self.assertRaisesRegex(AssertionError, 'not terminal'):
                self.helpers['discover_runtime_report']([], [pending])

    def test_cli_path_resolution_rejects_paths_outside_repository(self):
        outside = Path(tempfile.gettempdir()) / 'outside-mainline-evidence'
        with self.assertRaises(AssertionError):
            self.helpers['repo_path'](outside)

    def test_main_keeps_identical_candidate_bytes_without_rewriting(self):
        root = self.helpers['ROOT']
        with tempfile.TemporaryDirectory(dir=root / '.tmp') as name:
            output = Path(name) / 'required-progress.json'
            argv = ['--evidence-dir', str(root / '.sisyphus/evidence'),
                    '--baseline', str(root / 'required-coverage.json'),
                    '--baseline-sha256', self.helpers['main'].__globals__['FROZEN_BASE_SHA'],
                    '--output', str(output)]
            result = dict(counts=dict(requiredRows=dict(Pass=1, Fail=0, NotRun=0)),
                          sourceUpdatedUtc='2026-12-05T00:00:00+00:00')
            with patch.dict(self.helpers['main'].__globals__, {'collect_progress': lambda args: result}):
                self.helpers['main'](argv)
                before = output.stat().st_mtime_ns
                self.helpers['main'](argv)
                self.assertEqual(output.stat().st_mtime_ns, before)

    def baseline_inputs(self, root):
        def write(name, value):
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(json.dumps(value), encoding='utf-8')
            return path
        seed = self.helpers['load'](self.helpers['ROOT'] / self.workflow['BASELINE_SEED'])
        seed_path = write('seed.json', seed)
        snapshot = dict(head='current-head', status='## branch\n M user.rs\n', indexEntriesSha256='index-sha',
                        sources={'Cargo.lock': 'cargo-lock', 'crates/claw-gui/package-lock.json': 'gui-lock',
                                 'scripts/quality-check.ps1': 'quality-sha',
                                 'scripts/quality-contracts.psm1': 'module-sha'})
        snapshot['sources'].update({name: 'catalog-input-sha' for name in self.helpers['REGISTRY_SOURCES']
                                    if name not in snapshot['sources']})
        source = write('snapshot.json', snapshot)
        plan = dict(minimal=dict(argv=['docker', 'run', '--rm', '--name', 'old-name',
            '--network', 'none', '--cpus', '2', '--memory', '4g', '--read-only',
            '--mount', 'type=bind,src=registered-source,dst=/repo,readonly',
            '--mount', 'type=bind,src=old-evidence,dst=/evidence', self.runner['IMAGE'],
            'python', '-B', '/repo/scripts/verification-cache.py', 'run', '--', 'cargo', 'check']))
        refs = {name: dict(path=str(write(name + '.json', plan if name == 'plan' else {})),
                           sha256=self.helpers['sha'](root / (name + '.json')))
                for name in ('plan', 'retirement')}
        history = write('history.json', dict(head='historical-head', rows=[dict(status='Pass')]))
        history_ref = dict(path=str(history), sha256=self.helpers['sha'](history))
        compatibility = dict(seedModuleSha256='old-module', currentModuleSha256='module-sha',
                             qualityRegistrySha256='quality-sha', functions={'first': 'proof'})
        return seed_path, source, refs, history_ref, snapshot, compatibility

    def test_create_baseline_discards_all_old_results_and_uses_registration_whitelist(self):
        with tempfile.TemporaryDirectory(dir=self.helpers['ROOT'] / '.tmp') as name:
            root = Path(name)
            seed, source, refs, history, snapshot, compatibility = self.baseline_inputs(root)
            original = seed.read_bytes()
            with patch.dict(self.helpers['create_baseline'].__globals__, {'FROZEN_BASE_SHA': self.helpers['sha'](seed),
                    'source_snapshot_matches': lambda value: self.assertEqual(value, snapshot),
                    'registry_compatibility': lambda value: (compatibility, [])}):
                baseline = self.helpers['create_baseline'](seed, source, refs, history)
            self.assertEqual(baseline['head'], 'current-head')
            self.assertEqual(baseline['counts']['requiredRows'], dict(Pass=0, Fail=0, NotRun=79))
            self.assertEqual(baseline['history']['head'], 'historical-head')
            self.assertEqual(seed.read_bytes(), original)
            self.assertTrue(all(row['status'] == 'NotRun' and row['execution'] is None and
                                row['previousAttempts'] == [] for row in baseline['rows']))
            self.assertTrue(all('log' not in row and 'actualCommand' not in row for row in baseline['rows']))
            self.assertIsNone(baseline['formalAttempt'])

    def test_create_baseline_rejects_unfrozen_seed_before_reusing_rows(self):
        with tempfile.TemporaryDirectory(dir=self.helpers['ROOT'] / '.tmp') as name:
            seed, source, refs, history, _, _ = self.baseline_inputs(Path(name))
            with self.assertRaisesRegex(AssertionError, 'frozen coverage'):
                self.helpers['create_baseline'](seed, source, refs, history)

    def test_create_baseline_rejects_environment_or_history_hash_drift(self):
        for target in ('plan', 'retirement', 'history'):
            with self.subTest(target=target), tempfile.TemporaryDirectory(dir=self.helpers['ROOT'] / '.tmp') as name:
                root = Path(name)
                seed, source, refs, history, _, compatibility = self.baseline_inputs(root)
                (history if target == 'history' else refs[target])['sha256'] = 'wrong'
                with patch.dict(self.helpers['create_baseline'].__globals__, {'FROZEN_BASE_SHA': self.helpers['sha'](seed),
                        'source_snapshot_matches': lambda value: None,
                        'registry_compatibility': lambda value: (compatibility, [])}):
                    with self.assertRaisesRegex(AssertionError, 'bound input changed'):
                        self.helpers['create_baseline'](seed, source, refs, history)

    def test_new_receipt_requires_baseline_head_sources_status_index_and_locks(self):
        snapshot = dict(head='new-head', status='dirty', indexEntriesSha256='index',
                        sources={'src/a.rs': 'source', 'Cargo.lock': 'lock'})
        contract = dict(baselineCoverageSha256='baseline-sha')
        check = self.helpers['receipt_matches_baseline']
        check(contract, snapshot, snapshot, snapshot, 'baseline-sha')
        for field in ('head', 'status', 'indexEntriesSha256', 'sources'):
            for position in ('before', 'after', 'both'):
                with self.subTest(field=field, position=position):
                    changed = copy.deepcopy(snapshot)
                    changed[field] = {'src/a.rs': 'other', 'Cargo.lock': 'lock'} if field == 'sources' else 'other'
                    with self.assertRaises(AssertionError):
                        check(contract, changed if position in ('before', 'both') else snapshot,
                              changed if position in ('after', 'both') else snapshot, snapshot, 'baseline-sha')
        with self.assertRaises(AssertionError):
            check(contract, snapshot, snapshot, snapshot, 'other-baseline')

    def test_source_snapshot_check_uses_complete_runner_snapshot(self):
        snapshot = dict(head='head', status='dirty', sources={'Cargo.lock': 'lock'})
        with patch('runpy.run_path', return_value={'baseline': lambda root: snapshot}):
            self.helpers['source_snapshot_matches'](snapshot)
            with self.assertRaises(AssertionError):
                self.helpers['source_snapshot_matches'](dict(snapshot, head='other'))

    def test_new_execution_contract_binds_entire_argv_spec_and_plan(self):
        root = self.helpers['ROOT']
        with tempfile.TemporaryDirectory(dir=root / '.tmp') as name:
            directory = Path(name)
            _, _, refs, _, _, _ = self.baseline_inputs(directory)
            baseline = dict(executionEnvironment=refs)
            prefix, owner = 'new-check', 'current-owner'
            command = ['cargo', 'check', '--locked', '--workspace']
            spec_path = directory / (prefix + '.spec.json')
            spec = dict(command=command, registration=dict(name='check-workspace', command=command),
                        extraEnvironment=['HOME=/tmp'])
            def write_spec(value):
                spec_path.write_text(json.dumps(value), encoding='utf-8')
            write_spec(spec)
            plan_path = Path(refs['plan']['path'])
            plan = self.helpers['load'](plan_path)
            contract = dict(registration=spec['registration'], specSha256=self.helpers['sha'](spec_path),
                containerOwner=owner, argv=self.runner['execution_argv'](
                    root, directory, prefix, plan, spec, owner, new_baseline=True))
            bound = {}
            def bind(path, expected):
                observed = self.helpers['sha'](path)
                self.assertEqual(observed, expected, 'spec SHA differs')
                bound[path] = observed
            with patch.dict(self.helpers['execution_matches_baseline'].__globals__, {'OUT': directory}):
                check = self.helpers['execution_matches_baseline']
                check(contract, baseline, prefix, bind)
                self.assertIn(spec_path, bound)
                for option, value in (('--network', 'host'), ('--cpus', '8'), ('--memory', '8g'),
                                      ('--name', 'another-container'), ('--mount',
                                       'type=bind,src=other-source,dst=/repo,readonly')):
                    with self.subTest(option=option):
                        changed = copy.deepcopy(contract)
                        changed['argv'][changed['argv'].index(option) + 1] = value
                        self.assertEqual(changed['argv'][-len(command):], command)
                        with self.assertRaisesRegex(AssertionError, 'container argv differs'):
                            check(changed, baseline, prefix, bind)
                changed = copy.deepcopy(contract)
                changed['containerOwner'] = 'another-owner'
                with self.assertRaisesRegex(AssertionError, 'container argv differs'):
                    check(changed, baseline, prefix, bind)
                changed = copy.deepcopy(contract)
                changed['specSha256'] = 'other-spec'
                with self.assertRaisesRegex(AssertionError, 'spec SHA differs'):
                    check(changed, baseline, prefix, bind)
                write_spec(dict(spec, extraEnvironment=['RUSTFLAGS=--cfg changed']))
                with self.assertRaisesRegex(AssertionError, 'spec SHA differs'):
                    check(contract, baseline, prefix, bind)
                for field, value in (('extraEnvironment', ['RUSTFLAGS=--cfg changed']),
                                     ('extraMounts', ['type=bind,src=other-source,dst=/repo'])):
                    with self.subTest(field=field):
                        write_spec(dict(spec, **{field: value}))
                        changed = dict(contract, specSha256=self.helpers['sha'](spec_path))
                        with self.assertRaisesRegex(ValueError, 'Extra mounts|Extra environment'):
                            check(changed, baseline, prefix, bind)
                write_spec(spec)
                plan_path.write_text('{}', encoding='utf-8')
                with self.assertRaisesRegex(AssertionError, 'bound input changed'):
                    check(contract, baseline, prefix, bind)

    def test_registry_compatibility_rejects_quality_or_seed_module_drift(self):
        quality = b'frozen quality'
        seed = dict(head='seed-head', registryExtraction=dict(sourceSha256={
            'scripts/quality-check.ps1': hashlib.sha256(quality).hexdigest(),
            'scripts/quality-contracts.psm1': 'seed-module'}))
        with patch.object(self.helpers['subprocess'], 'check_output', return_value=b'changed-quality'):
            with self.assertRaisesRegex(AssertionError, 'quality registry changed'):
                self.helpers['registry_compatibility'](seed)
        with patch.object(self.helpers['subprocess'], 'check_output', side_effect=[quality, b'changed-module']):
            with self.assertRaises(AssertionError):
                self.helpers['registry_compatibility'](seed)

    @staticmethod
    def quality_metadata():
        projection = dict(steps=[dict(Name='contract', Command=['cargo', 'test'], Required=True,
            RequiredPlatform='Linux', RequireTestExecution=True)], selectedStages=['hardware'],
            attributions={'contract': dict(SourceGate='runtime-all-contracts', SectionKind='tests/contract.rs',
                SectionBin='contract', Filter=None, RequiredTests=['first', 'second'])})
        return {platform: {'all': copy.deepcopy(projection)} for platform in ('windows', 'linux', 'macos')}

    def test_quality_metadata_requires_exact_command_platform_coverage_and_attribution(self):
        original = self.quality_metadata()
        for field, value in (('Command', ['cargo', 'test', '--ignored']), ('Required', False),
                             ('RequiredPlatform', 'Any'), ('RequireTestExecution', False), ('Name', 'other')):
            with self.subTest(field=field):
                changed = copy.deepcopy(original)
                changed['linux']['all']['steps'][0][field] = value
                with self.assertRaisesRegex(AssertionError, 'quality metadata changed'):
                    self.helpers['compare_quality_metadata'](original, changed)
        for field, value in (('SourceGate', 'test-workspace'), ('SectionKind', 'tests/other.rs'),
                             ('SectionBin', 'other'), ('Filter', 'easier'), ('RequiredTests', ['first'])):
            with self.subTest(field=field):
                changed = copy.deepcopy(original)
                changed['linux']['all']['attributions']['contract'][field] = value
                with self.assertRaises(AssertionError):
                    self.helpers['compare_quality_metadata'](original, changed)
        changed = copy.deepcopy(original)
        changed['linux']['all']['attributions']['contract']['RequiredTests'].reverse()
        self.assertEqual(self.helpers['compare_quality_metadata'](original, changed), original)
        changed['linux']['all']['attributions']['contract']['RequiredTests'].append('first')
        with self.assertRaisesRegex(AssertionError, 'duplicate'):
            self.helpers['compare_quality_metadata'](original, changed)
        for platform in ('windows', 'linux', 'macos'):
            changed = copy.deepcopy(original); changed.pop(platform)
            with self.assertRaisesRegex(AssertionError, 'platform set changed'):
                self.helpers['compare_quality_metadata'](original, changed)

    @staticmethod
    def runtime_metadata():
        definition = dict(Name='contract', Group='execution', Package='claw-api',
            Command=['cargo', 'test', '--locked', '-p', 'claw-api', '--lib'],
            Stage='recovery', Category='Recovery', SectionKind='unittests src/lib.rs',
            SectionBin='claw_api', RequiredTests=['first', 'second'])
        groups = [dict(Group=group, Definitions=[copy.deepcopy(definition)], Commands=[dict(
            Package='claw-api', Command=definition['Command'] + ['--', '--exact', 'first', 'second'],
            Contracts=['contract'])]) for group in ('execution', 'skills', 'media', 'storage', 'all')]
        return dict(windows=copy.deepcopy(groups), nonWindows=copy.deepcopy(groups))

    def test_runtime_compatibility_allows_required_test_order_without_mutating_inputs(self):
        historical = self.runtime_metadata()
        current = copy.deepcopy(historical)
        current['nonWindows'][0]['Definitions'][0]['RequiredTests'].reverse()
        before = copy.deepcopy(current)
        compared = self.helpers['compare_runtime_metadata'](historical, current)
        self.assertEqual(compared, historical)
        self.assertEqual(current, before)

    def test_runtime_compatibility_rejects_definition_and_batch_drift(self):
        historical = self.runtime_metadata()
        for platform in ('windows', 'nonWindows'):
            for field, value in (
                ('Name', 'other'), ('Group', 'storage'), ('Package', 'claw-runtime'),
                ('Command', ['cargo', 'test', '-p', 'claw-api', '--locked', '--lib']),
                ('Stage', 'hardware'), ('Category', 'HardwareContract'),
                ('SectionKind', 'tests/other.rs'), ('SectionBin', 'other'),
                ('RequiredTests', ['first']), ('RequiredTests', ['first', 'second', 'second'])):
                with self.subTest(platform=platform, field=field, value=value):
                    current = copy.deepcopy(historical)
                    current[platform][0]['Definitions'][0][field] = value
                    with self.assertRaises(AssertionError):
                        self.helpers['compare_runtime_metadata'](historical, current)
            for change in ('platform', 'group-order', 'definition', 'batch', 'command', 'sections', 'package'):
                with self.subTest(platform=platform, change=change):
                    current = copy.deepcopy(historical)
                    groups = current[platform]
                    if change == 'platform': current.pop(platform)
                    elif change == 'group-order': groups.reverse()
                    elif change == 'definition': groups[0]['Definitions'].append(copy.deepcopy(groups[0]['Definitions'][0]))
                    elif change == 'batch': groups[0]['Commands'].clear()
                    elif change == 'command': groups[0]['Commands'][0]['Command'].reverse()
                    elif change == 'sections': groups[0]['Commands'][0]['Contracts'].append('other')
                    else: groups[0]['Commands'][0]['Package'] = 'other'
                    with self.assertRaises(AssertionError):
                        self.helpers['compare_runtime_metadata'](historical, current)

    def test_powershell_json_uses_strict_utf8_and_preserves_process_failures(self):
        payload = {'value': '\u4e2d\u6587 \u2713'}
        result = type('Result', (), {'stdout': json.dumps(payload, ensure_ascii=False)})()
        with patch.object(self.helpers['subprocess'], 'run', return_value=result) as invoke:
            self.assertEqual(self.helpers['powershell_json']('script', payload), payload)
        options = invoke.call_args.kwargs
        self.assertEqual(options['input'], json.dumps(payload, ensure_ascii=False))
        self.assertEqual(options['encoding'], 'utf-8')
        self.assertNotIn('errors', options)
        self.assertTrue(options['check'])
        script = invoke.call_args.args[0][-1]
        self.assertIn('[Console]::InputEncoding=$utf8', script)
        self.assertIn('[Console]::OutputEncoding=$utf8', script)
        self.assertIn('$OutputEncoding=$utf8', script)
        error = self.helpers['subprocess'].CalledProcessError(1, ['pwsh'], stderr='failure')
        with patch.object(self.helpers['subprocess'], 'run', side_effect=error):
            with self.assertRaises(self.helpers['subprocess'].CalledProcessError):
                self.helpers['powershell_json']('script')

    @unittest.skipUnless(shutil.which('pwsh'), 'PowerShell JSON boundary requires pwsh')
    def test_powershell_json_roundtrips_non_ascii_through_real_pipes(self):
        payload = {'value': '\u4e2d\u6587 \u2713'}
        self.assertEqual(self.helpers['powershell_json'](
            '[Console]::In.ReadToEnd() | ConvertFrom-Json | ConvertTo-Json -Compress', payload), payload)

    def test_registry_compatibility_ast_selects_only_metadata_and_binds_manifest(self):
        module = b'historical module'
        quality = b'historical quality'
        seed = dict(head='seed-head', registryExtraction=dict(sourceSha256={
            'scripts/quality-check.ps1': hashlib.sha256(quality).hexdigest(),
            'scripts/quality-contracts.psm1': hashlib.sha256(module).hexdigest()}))
        metadata = self.runtime_metadata()
        quality_metadata = self.quality_metadata()
        result = type('Result', (), {'stdout': json.dumps(dict(functions={'proof': 'sha'},
            historical=metadata, current=metadata, quality=quality_metadata))})()
        with patch.dict(self.helpers['registry_compatibility'].__globals__, {'sha': lambda path: 'quality-sha',
                'current_quality_plan': lambda stage, platform: quality_metadata[platform][stage]}), \
                patch.object(self.helpers['subprocess'], 'check_output', side_effect=[quality, module]), \
                patch.object(self.helpers['subprocess'], 'run', return_value=result) as invoke:
            proof, groups = self.helpers['registry_compatibility'](seed)
        self.assertEqual(proof['runtimeManifestSha256'], 'quality-sha')
        self.assertEqual(proof['catalogSha256'], 'quality-sha')
        self.assertEqual(proof['plannerSha256'], 'quality-sha')
        self.assertEqual(proof['seedQualitySha256'], hashlib.sha256(quality).hexdigest())
        self.assertEqual(len(proof['metadataSha256']), 64)
        self.assertEqual(len(proof['qualityMetadataSha256']), 64)
        self.assertEqual(groups[0], dict(Group='execution', Commands=[dict(
            Command=metadata['nonWindows'][0]['Commands'][0]['Command'], Contracts=['contract'])]))
        script = invoke.call_args.args[0][-1]
        self.assertIn('FunctionDefinitionAst', script)
        self.assertIn('$nodes.Count -ne 1', script)
        self.assertNotIn('$functions[$name] -cne $text', script)
        self.assertIn("@('windows','nonWindows')", script)
        self.assertIn('Get-RuntimeContractDefinitions', script)
        self.assertIn('Get-RuntimeContractBatches', script)
        self.assertNotIn('Invoke-ContractTest', script)

    def test_new_kind_collect_starts_empty_then_accepts_only_exact_bound_receipt(self):
        root = self.helpers['ROOT']
        with tempfile.TemporaryDirectory(dir=root / '.tmp') as name:
            directory = Path(name)
            seed_path, source, refs, history, snapshot, compatibility = self.baseline_inputs(directory)
            with patch.dict(self.helpers['create_baseline'].__globals__, {'FROZEN_BASE_SHA': self.helpers['sha'](seed_path),
                    'source_snapshot_matches': lambda value: None,
                    'registry_compatibility': lambda value: (compatibility, [])}):
                baseline = self.helpers['create_baseline'](seed_path, source, refs, history)
            baseline_path = directory / 'baseline.json'
            baseline_path.write_text(json.dumps(baseline), encoding='utf-8')
            baseline_sha = self.helpers['sha'](baseline_path)
            args = argparse.Namespace(evidence_dir=directory, baseline=baseline_path,
                baseline_sha256=baseline_sha, runtime_report=None, runtime_batch_dir=None, run_binding=None)
            names = baseline['registryExtraction']['sourceSha256']
            with patch.dict(self.helpers['collect_progress'].__globals__, {'validate_new_baseline': lambda value, bind: snapshot}), \
                    patch.object(self.helpers['subprocess'], 'check_output', return_value='current-head\n'):
                empty = self.helpers['collect_progress'](copy.copy(args))
                self.assertEqual(empty['counts']['requiredRows'], dict(Pass=0, Fail=0, NotRun=79))
                self.assertTrue(all(row['execution'] is None for row in empty['rows']))
                target = next(row for row in baseline['rows'] if row['name'] == 'check-workspace')
                command = target['registeredCommand']
                prefix = 'new-check'
                def write(suffix, value):
                    path = directory / (prefix + suffix)
                    path.write_text(json.dumps(value), encoding='utf-8')
                    return path
                before = write('-source-before.json', snapshot)
                write('-source-after.json', snapshot)
                spec = dict(command=command, registration=dict(name=target['name'], command=command),
                            extraEnvironment=['HOME=/tmp'])
                spec_path = write('.spec.json', spec)
                contract = dict(registration=spec['registration'], containerOwner='current-owner',
                    specSha256=self.helpers['sha'](spec_path), argv=self.runner['execution_argv'](
                        root, directory, prefix, self.helpers['load'](Path(refs['plan']['path'])), spec,
                        'current-owner', new_baseline=True),
                    sourceBeforeSha256=self.helpers['sha'](before), baselineCoverageSha256=baseline_sha)
                write('-contract.json', contract)
                for stream in ('stdout', 'stderr'):
                    (directory / (prefix + '.' + stream)).write_bytes(b'')
                receipt = dict(registration=dict(name=target['name'], command=command),
                    finishedUtc='2026-12-06T00:00:00Z', result='Pass', exitCode=0, stopReason=None,
                    seconds=1, sourceStable=True, post=dict(withinBudget=True), registeredCommandActuallyStarted=True,
                    stdoutSha256=self.helpers['sha'](directory / (prefix + '.stdout')),
                    stderrSha256=self.helpers['sha'](directory / (prefix + '.stderr')))
                write('-result.json', receipt)
                current = self.helpers['collect_progress'](copy.copy(args))
                self.assertEqual(current['counts']['requiredRows'], dict(Pass=1, Fail=0, NotRun=78))
                self.assertEqual([row['name'] for row in current['rows'] if row['status'] == 'Pass'], [target['name']])
                contract['baselineCoverageSha256'] = 'historical-baseline'
                write('-contract.json', contract)
                with self.assertRaisesRegex(AssertionError, 'different baseline'):
                    self.helpers['collect_progress'](copy.copy(args))

    def test_validate_new_baseline_rejects_inherited_pass_or_changed_registration(self):
        with tempfile.TemporaryDirectory(dir=self.helpers['ROOT'] / '.tmp') as name:
            root = Path(name)
            seed, source, refs, history, snapshot, compatibility = self.baseline_inputs(root)
            frozen = self.helpers['sha'](seed)
            with patch.dict(self.helpers['create_baseline'].__globals__, {'FROZEN_BASE_SHA': frozen,
                    'source_snapshot_matches': lambda value: None,
                    'registry_compatibility': lambda value: (compatibility, [])}):
                baseline = self.helpers['create_baseline'](seed, source, refs, history)
                def bind(path, expected=None):
                    if expected: self.assertEqual(self.helpers['sha'](path), expected)
                self.helpers['validate_new_baseline'](baseline, bind)
                for changed in ('status', 'execution', 'previousAttempts', 'command', 'counts', 'releaseEligible'):
                    with self.subTest(changed=changed):
                        candidate = copy.deepcopy(baseline)
                        if changed == 'status': candidate['rows'][0]['status'] = 'Pass'
                        elif changed == 'execution': candidate['rows'][0]['execution'] = {'status': 'Pass'}
                        elif changed == 'previousAttempts': candidate['rows'][0]['previousAttempts'] = [{'status': 'Pass'}]
                        elif changed == 'command': candidate['rows'][0]['registeredCommand'] = ['true']
                        elif changed == 'counts': candidate['counts']['requiredRows']['Pass'] = 1
                        else: candidate['releaseEligible'] = True
                        with self.assertRaises(AssertionError):
                            self.helpers['validate_new_baseline'](candidate, bind)


if __name__ == '__main__':
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(RequiredProgressTests)
    result = unittest.TextTestRunner(stream=sys.stdout, verbosity=2).run(suite)
    print(json.dumps(dict(testsRun=result.testsRun, failures=len(result.failures), errors=len(result.errors),
                          skipped=len(result.skipped), mainInvoked=False, productTests=0,
                          updaterSha256=hashlib.sha256(UPDATER.read_bytes()).hexdigest(),
                          python=sys.version)))
    raise SystemExit(0 if result.wasSuccessful() else 1)
