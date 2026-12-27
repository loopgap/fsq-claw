"""Focused regression tests for the Python single-gate executor."""

import importlib.util
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest


ROOT = Path(__file__).resolve().parents[3]
SPEC = importlib.util.spec_from_file_location('quality_process', ROOT / 'scripts/quality-process.py')
quality_process = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(quality_process)


def step(command, framework='Unittest', require=True):
    return dict(Stage='hygiene', Category='Maintainability', Name='fixture', Command=command,
                Required=True, RequireTestExecution=require, TestFramework=framework, Note='')


class QualityProcessTests(unittest.TestCase):
    def run_fixture(self, code, **kwargs):
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
            log = Path(directory) / 'step.log'
            result = quality_process.run_step(
                step([sys.executable, '-B', '-c', code], **kwargs), log)
            result['_log_text'] = log.read_text(encoding='utf-8')
            return result

    def test_unittest_success_counts_and_utf8_log(self):
        output = "''.join(map(chr, (20013, 25991, 9731)))"
        code = f"import sys; sys.stdout.reconfigure(encoding='utf-8'); print({output}); print('Ran 2 tests in 0.01s'); print('OK')"
        result = self.run_fixture(code)
        self.assertEqual(result['Status'], 'Pass')
        self.assertEqual(result['ExitCode'], 0)
        self.assertFalse(result['LogTruncated'])
        expected = ''.join(map(chr, (20013, 25991, 9731)))
        self.assertIn(expected, result['_log_text'])

    def test_unrepresentable_terminal_output_is_escaped_without_changing_log(self):
        class AsciiConsole(io.StringIO):
            encoding = 'ascii'

            def write(self, value):
                value.encode(self.encoding)
                return super().write(value)

        console = AsciiConsole()
        previous = sys.stdout
        sys.stdout = console
        try:
            output = "''.join(map(chr, (20013, 25991, 9731)))"
            code = f"import sys; sys.stdout.reconfigure(encoding='utf-8'); print({output}); print('Ran 2 tests in 0.01s'); print('OK')"
            result = self.run_fixture(code)
        finally:
            sys.stdout = previous

        self.assertEqual(result['Status'], 'Pass', result)
        self.assertIn(r'\u4e2d\u6587\u2603', console.getvalue())
        self.assertIn(''.join(map(chr, (20013, 25991, 9731))), result['_log_text'])

    def test_nonzero_child_is_failure_even_with_summary(self):
        result = self.run_fixture("print('Ran 1 test in 0.01s'); print('FAILED'); raise SystemExit(7)")
        self.assertEqual(result['Status'], 'Fail')
        self.assertEqual(result['ExitCode'], 7)

    def test_zero_and_all_skipped_are_rejected(self):
        zero = self.run_fixture("print('Ran 0 tests in 0.01s'); print('OK')")
        skipped = self.run_fixture("print('Ran 2 tests in 0.01s'); print('OK (skipped=2)')")
        self.assertEqual(zero['Status'], 'Fail')
        self.assertEqual(skipped['Status'], 'Fail')

    def test_log_is_bounded_and_marked(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
            log = Path(directory) / 'step.log'
            result = quality_process.run_step(
                step([sys.executable, '-B', '-c',
                      "print('Ran 1 test in 0.01s'); print('OK'); print('x' * 200)"], require=False),
                log, max_log_bytes=128)
            self.assertTrue(result['LogTruncated'])
            self.assertEqual(result['LogBytes'], 128)
            self.assertEqual(log.stat().st_size, 128)
            self.assertIn('[truncated]', log.read_text(encoding='utf-8'))

    def test_missing_executable_is_recorded_as_failure(self):
        # Replace the resolved interpreter with an unavailable command.
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
            log = Path(directory) / 'step.log'
            result = quality_process.run_step(step(['quality-command-does-not-exist']), log)
        self.assertEqual(result['Status'], 'Fail')
        self.assertIsNone(result['ExitCode'])

    def test_cargo_observation_keeps_event_contract(self):
        previous = quality_process.os.environ.get('CLAW_VERIFY_OBSERVE_CARGO')
        quality_process.os.environ['CLAW_VERIFY_OBSERVE_CARGO'] = '1'
        try:
            observation = quality_process.CargoObservation.create(['cargo', 'test', '-p', 'demo'])
            self.assertEqual(observation.actual_command[-1], '--message-format=json-render-diagnostics')
            observation.add_line(json.dumps(dict(reason='compiler-artifact', fresh=True, filenames=[],
                                                  package_id='demo', target={})))
            observation.add_line(json.dumps(dict(reason='build-finished', success=True)))
            self.assertEqual(observation.result(0, False)['Status'], 'Observed')
        finally:
            if previous is None:
                quality_process.os.environ.pop('CLAW_VERIFY_OBSERVE_CARGO', None)
            else:
                quality_process.os.environ['CLAW_VERIFY_OBSERVE_CARGO'] = previous

    def test_absolute_python_fixture_is_resolved(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
            fixture = Path(directory) / 'fixture.py'
            fixture.write_text("print('Ran 1 test in 0.01s'); print('OK')", encoding='utf-8')
            result = quality_process.run_step(step([sys.executable, '-B', str(fixture)]),
                                              Path(directory) / 'step.log')
            self.assertEqual(result['Status'], 'Pass')
            self.assertEqual(result['ExitCode'], 0)

    def test_retired_powershell_commands_are_rejected_before_discovery(self):
        for command in (['pwsh', '-NoProfile'], ['powershell.exe'], ['C:/retired/check.ps1']):
            with self.subTest(command=command):
                with self.assertRaisesRegex(ValueError, 'PowerShell'):
                    quality_process.execution_command(command)

    def test_cli_round_trip_writes_schema_row(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
            directory = Path(directory)
            request = directory / 'request.json'
            result_path = directory / 'result.json'
            log = directory / 'step.log'
            request.write_text(json.dumps(dict(step=step(
                [sys.executable, '-B', '-c', "print('Ran 1 test in 0.01s'); print('OK')"]),
                logPath=str(log), maxLogBytes=4096, quiet=True, logTailLines=5)), encoding='utf-8')
            completed = subprocess.run([sys.executable, '-B', str(ROOT / 'scripts/quality-process.py'),
                                        '--request', str(request), '--result', str(result_path)],
                                       cwd=ROOT, capture_output=True, text=True, check=False)
            self.assertEqual(completed.returncode, 0, completed.stderr)
            row = json.loads(result_path.read_text(encoding='utf-8'))
            self.assertEqual(row['Status'], 'Pass')
            self.assertEqual(row['LogPath'], str(log))

    def test_stop_process_tree_reaps_started_child(self):
        options = (dict(creationflags=subprocess.CREATE_NEW_PROCESS_GROUP)
                   if quality_process.os.name == 'nt' else dict(start_new_session=True))
        process = subprocess.Popen([sys.executable, '-B', '-c', 'import time; time.sleep(30)'],
                                   **options)
        try:
            quality_process.stop_process_tree(process)
            self.assertIsNotNone(process.returncode)
        finally:
            if process.poll() is None:
                process.kill()
                process.wait(timeout=5)


if __name__ == '__main__':
    unittest.main()
