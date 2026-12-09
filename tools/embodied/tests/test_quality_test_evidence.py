"""Test-output proof contracts and frozen PowerShell parser parity."""

import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import unittest


ROOT = Path(__file__).resolve().parents[3]
SPEC = importlib.util.spec_from_file_location('quality_test_evidence', ROOT / 'scripts/quality-test-evidence.py')
proof = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(proof)
SUMMARY = 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'
HEADER = '    Running tests/parent.rs (target/debug/deps/parent-fixture)'


COUNT_CASES = [
    ('Cargo', ['running 3 tests', 'test result: ok. 2 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out'], 3, 2),
    ('Cargo', ['running 2 tests', 'test result: ok. 0 passed; 0 failed; 2 ignored; 0 measured; 0 filtered out'], 2, 0),
    ('Cargo', ['running 0 tests', 'test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'], 0, 0),
    ('Cargo', ['running 1 test'], 1, 0),
    ('Cargo', ['Ran 3 tests in 0.010s', 'OK', 'Tests 2 passed (2)'], 0, 0),
    ('Unittest', ['Ran 3 tests in 0.010s', 'OK (skipped=1)'], 3, 2),
    ('Unittest', ['Ran 3 tests in 0.010s', 'OK (skipped=3)'], 3, 0),
    ('Unittest', ['Ran 0 tests in 0.000s', 'OK'], 0, 0),
    ('Unittest', ['Ran 3 tests in 0.010s', 'FAILED (errors=1, skipped=1)'], 3, 2),
    ('Unittest', ['OK'], 0, 0),
    ('Unittest', ['Ran 1 test in 0.010s'], 1, 0),
    ('Unittest', ['running 3 tests', 'test result: ok. 3 passed; 0 failed;'], 0, 0),
    ('Vitest', ['Tests 2 passed | 1 skipped (3)'], 3, 2),
    ('Vitest', ['Tests 3 skipped (3)'], 3, 0),
    ('Vitest', ['Tests 1 todo (1)'], 1, 0),
    ('Vitest', ['Test Files 5 passed (5)'], 0, 0),
    ('Vitest', ['Tests 2 passed (3)'], 0, 0),
    ('Vitest', ['\x1b[32mTests\x1b[39m 2 passed (2)'], 2, 2),
    ('Vitest', ['Tests 1 passed | 1 failed | 1 skipped | 1 todo (4)'], 4, 2),
]


def section_cases():
    cases = []
    split_cases = [
        ('diagnostic-output', ['test parent_case ... diagnostic=value', 'diagnostic=next', 'ok'], SUMMARY, True),
        ('empty-prefix', ['test parent_case ...', 'diagnostic=value', 'ok'], SUMMARY, True),
        ('missing-status', ['test parent_case ... diagnostic=value'], SUMMARY, False),
        ('failed-status', ['test parent_case ... diagnostic=value', 'FAILED'],
         'test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out', False),
        ('ignored-status', ['test parent_case ... ignored, unavailable', 'ok'], SUMMARY, False),
        ('wrong-parent', ['test other_case ... diagnostic=value', 'ok'], SUMMARY, False),
        ('standalone-status', ['diagnostic=value', 'ok'], SUMMARY, False),
        ('child-output', ['test parent_case ... diagnostic=value', 'running 1 test', 'test child_case ... ok', SUMMARY, 'ok'], SUMMARY, False),
        ('overlapping-parents', ['test parent_case ... diagnostic=value', 'test other_case ... diagnostic=other', 'ok', 'ok'], SUMMARY, False),
        ('incomplete-summary', ['test parent_case ... diagnostic=value', 'ok'], None, False),
    ]
    for name, lines, summary, accepted in split_cases:
        cases.append(dict(name=name, lines=[HEADER, 'running 1 test', *lines] + ([summary] if summary else []),
                          kind='tests/parent.rs', binary='parent', filter='parent_case', required=['parent_case'],
                          accepted=accepted))
    for artifact, matches in [('claw_gui-0123.exe', True), ('claw-gui-0123', True),
                              ('unrelated-claw_gui-0123.exe', False), ('claw_gui_extra-0123.exe', False)]:
        cases.append(dict(name=artifact, lines=[f'    Running unittests src\\main.rs (D:/target/debug/deps/{artifact})',
            'running 1 test', 'test parent_case ... ok', SUMMARY], kind='unittests src/main.rs',
            binary='claw-gui', filter=None, required=['parent_case'], accepted=matches))
    cases.extend([
        dict(name='duplicate-delayed-summary', lines=[HEADER, 'running 1 test', 'test parent_case ... ok',
            HEADER, SUMMARY, 'running 1 test', 'test unrelated ... ok', SUMMARY],
            kind='tests/parent.rs', binary='parent', filter=None, required=['parent_case'], accepted=True),
        dict(name='duplicate-missing-summary', lines=[HEADER, 'running 1 test', 'test parent_case ... ok',
            HEADER, 'running 1 test', 'test unrelated ... ok', SUMMARY],
            kind='tests/parent.rs', binary='parent', filter=None, required=['parent_case'], accepted=False),
        dict(name='child-matching-parent-count', lines=[HEADER, 'running 1 test', 'running 1 test',
            'test parent_case ... ok', SUMMARY], kind='tests/parent.rs', binary='parent',
            filter='parent_case', required=['parent_case'], accepted=False),
        dict(name='killed-child-distinct-parent-count', lines=[HEADER, 'running 2 tests',
            'test parent_case ... ok', 'running 1 test',
            'test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'],
            kind='tests/parent.rs', binary='parent', filter='parent_case', required=['parent_case'], accepted=True),
        dict(name='doc-test-boundary', lines=[HEADER, 'running 1 test', 'test parent_case ... ok',
            '   Doc-tests parent', SUMMARY], kind='tests/parent.rs', binary='parent',
            filter=None, required=['parent_case'], accepted=False),
    ])
    return cases


class QualityTestEvidenceTests(unittest.TestCase):
    def test_counts_and_strict_contract_verdict(self):
        for framework, lines, running, executed in COUNT_CASES:
            with self.subTest(framework=framework, lines=lines):
                result = proof.test_execution_evidence(framework, iter(lines), 0)
                self.assertEqual((running, executed), (result['RunningTests'], result['ExecutedTests']))
                self.assertEqual(running > 0 and executed > 0, result['Passed'])
                self.assertFalse(proof.test_execution_evidence(framework, lines, 7)['Passed'])
                self.assertFalse(proof.test_execution_evidence(framework, lines, None)['Passed'])
                self.assertFalse(proof.test_execution_evidence(framework, lines, 0, True)['Passed'])
        with self.assertRaisesRegex(ValueError, 'unsupported test framework'):
            proof.TestExecutionEvidence('Other')

    def test_parent_section_proof(self):
        for case in section_cases():
            with self.subTest(case=case['name']):
                result = proof.test_section_evidence(iter(case['lines']), case['kind'], case['binary'],
                                                     case['filter'], case['required'])
                accepted = bool(result and result['ExecutedTests'] > 0 and not result['MissingTests'] and
                                (case['filter'] is None or result['FilterMatches'] == 1))
                self.assertEqual(case['accepted'], accepted)

    def test_unittest_uses_only_the_last_runner_tally_once(self):
        nested = ['Ran 3 tests in 0.010s', 'OK (skipped=1)']
        cases = [
            (nested + ['Ran 5 tests in 0.020s', 'OK (skipped=1)'], 5, 4, True),
            (nested + ['OK', 'OK (skipped=3)'], 3, 2, True),
            (['OK', 'OK (skipped=1)'], 0, 0, False),
            (nested + ['Ran 0 tests in 0.000s', 'OK'], 0, 0, False),
            (nested + ['Ran 2 tests in 0.010s', 'OK (skipped=2)'], 2, 0, False),
            (nested + ['Ran 2 tests in 0.010s'], 2, 0, False),
            (nested + ['Ran 2 tests in 0.010s', 'incomplete summary'], 2, 0, False),
        ]
        for lines, running, executed, passed in cases:
            with self.subTest(lines=lines):
                result = proof.test_execution_evidence('Unittest', lines, 0)
                self.assertEqual((running, executed), (result['RunningTests'], result['ExecutedTests']))
                self.assertEqual(result['Passed'], passed)

    def test_real_unittest_output_and_child_exit(self):
        command = [sys.executable, '-B', '-c',
            'import unittest\nclass Actual(unittest.TestCase):\n def test_actual(self): self.assertEqual(2 + 2, 4)\nunittest.main()']
        child = subprocess.run(command, capture_output=True, text=True, timeout=10)
        self.assertEqual(0, child.returncode)
        result = proof.test_execution_evidence('Unittest', (child.stdout + child.stderr).splitlines(), child.returncode)
        self.assertTrue(result['Passed'])
        self.assertEqual(1, result['ExecutedTests'])
        child = subprocess.run([sys.executable, '-B', '-c', command[-1].replace('2 + 2, 4', '2 + 2, 5')],
                               capture_output=True, text=True, timeout=10)
        self.assertNotEqual(0, child.returncode)
        result = proof.test_execution_evidence('Unittest', (child.stdout + child.stderr).splitlines(), child.returncode)
        self.assertFalse(result['Passed'])
        self.assertEqual(1, result['ExecutedTests'])

    def test_frozen_parser_parity_without_legacy_processes(self):
        fixture = json.loads((ROOT / 'tests/fixtures/quality-parser-parity.json').read_text(encoding='utf-8'))
        self.assertEqual(fixture['schemaVersion'], 1)
        self.assertEqual(len(COUNT_CASES), len(fixture['counts']))
        self.assertEqual(section_cases(), [case['input'] for case in fixture['sections']])
        for case in fixture['counts']:
            with self.subTest(framework=case['framework'], lines=case['lines']):
                result = proof.test_execution_evidence(case['framework'], iter(case['lines']), 0)
                self.assertEqual(case['expected'], {key: result[key] for key in ('RunningTests', 'ExecutedTests')})
        for case in fixture['sections']:
            data = case['input']
            with self.subTest(section=data['name']):
                self.assertEqual(case['expected'], proof.test_section_evidence(
                    data['lines'], data['kind'], data['binary'], data['filter'], data['required']))


if __name__ == '__main__':
    unittest.main()
