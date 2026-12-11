"""CI adapters preserve test proof, artifact bindings and failure behavior."""

import argparse
import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[3]
SPEC = importlib.util.spec_from_file_location('quality_ci', ROOT / 'scripts/quality-ci.py')
ci = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ci)


def binary_fixture(path, machine=0x8664, stack=2 * 1024 * 1024):
    data = bytearray(512)
    data[:2] = b'MZ'
    struct.pack_into('<I', data, 0x3c, 64)
    data[64:68] = b'PE\0\0'
    struct.pack_into('<H', data, 68, machine)
    struct.pack_into('<H', data, 84, 240)
    struct.pack_into('<H', data, 88, 0x20b)
    struct.pack_into('<Q', data, 160, stack)
    struct.pack_into('<I', data, 196, 16)
    path.write_bytes(data)


class CiTests(unittest.TestCase):
    def run_proof(self, root, name, output, framework='Cargo', exit_code=0, **options):
        argv = [sys.executable, '-B', '-c', 'import sys; print(' + repr(output) + '); sys.exit(' + str(exit_code) + ')']
        with contextlib.redirect_stdout(io.StringIO()):
            code = ci.test_command(argv, framework, log_root=root / name, **options)
        receipt = json.loads((root / name / 'result.json').read_text(encoding='utf-8'))
        return code, receipt

    def test_command_can_leave_stderr_inherited_for_stdout_only_pins(self):
        completed = subprocess.CompletedProcess(['git', '--version'], 0, stdout='git version test\n')
        with patch.object(ci.load('quality-process'), 'execution_command', side_effect=lambda argv: argv), \
                patch.object(ci.subprocess, 'run', return_value=completed) as run:
            self.assertIs(ci.command(['git', '--version'], stderr=None), completed)
        self.assertIsNone(run.call_args.kwargs['stderr'])
        with patch.object(ci.load('quality-process'), 'execution_command', side_effect=lambda argv: argv), \
                patch.object(ci.subprocess, 'run', return_value=completed) as run:
            self.assertIs(ci.command(['git', '--version']), completed)
        self.assertIs(run.call_args.kwargs['stderr'], subprocess.STDOUT)

    def test_real_test_proof_rejects_empty_partial_failure_and_wrong_section(self):
        header = '     Running tests/fixture.rs (target/debug/deps/fixture-12345678)\n'
        successful = header + 'running 1 test\ntest expected ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured;\n'
        cases = [
            ('pass', successful, 0, 'fixture', 0),
            ('empty', 'running 0 tests\ntest result: ok. 0 passed; 0 failed;', 0, 'fixture', 1),
            ('partial', header + 'running 1 test\ntest expected ...', 0, 'fixture', 1),
            ('wrong-section', successful, 0, 'other', 1),
            ('failed', successful, 1, 'fixture', 1),
        ]
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as temporary:
            root = Path(temporary)
            for name, output, child_exit, section, expected in cases:
                with self.subTest(name=name):
                    code, receipt = self.run_proof(root, name, output, exit_code=child_exit,
                        section_kind='tests/fixture.rs', section_bin=section, required_tests=['expected'])
                    self.assertEqual(code, expected)
                    self.assertEqual(receipt['Passed'], expected == 0)
                    self.assertEqual(ci.digest(root / name / 'test.log'), receipt['LogSha256'])

    def test_unittest_skips_do_not_count_as_execution(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as temporary:
            root = Path(temporary)
            code, receipt = self.run_proof(root, 'skipped', 'Ran 2 tests in 0.001s\nOK (skipped=2)', framework='Unittest')
            self.assertEqual(code, 1)
            self.assertEqual(receipt['ExecutedTests'], 0)
            code, receipt = self.run_proof(root, 'executed', 'Ran 2 tests in 0.001s\nOK (skipped=1)', framework='Unittest')
            self.assertEqual(code, 0)
            self.assertEqual(receipt['ExecutedTests'], 1)

    def test_real_nested_unittest_receipt_counts_only_outer_runner(self):
        source = (
            'import unittest\n'
            'class Inner(unittest.TestCase):\n'
            ' def test_one(self): pass\n'
            ' def test_two(self): pass\n'
            'class Outer(unittest.TestCase):\n'
            ' def test_nested(self):\n'
            '  result = unittest.TextTestRunner().run(unittest.defaultTestLoader.loadTestsFromTestCase(Inner))\n'
            '  self.assertTrue(result.wasSuccessful())\n'
            'unittest.main(defaultTest="Outer")\n'
        )
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as temporary:
            log_root = Path(temporary) / 'nested'
            with contextlib.redirect_stdout(io.StringIO()):
                code = ci.test_command([sys.executable, '-B', '-c', source], 'Unittest', log_root=log_root)
            receipt = json.loads((log_root / 'result.json').read_text(encoding='utf-8'))
            self.assertEqual(code, 0)
            self.assertEqual((receipt['RunningTests'], receipt['ExecutedTests']), (1, 1))
            log = (log_root / 'test.log').read_text(encoding='utf-8')
            self.assertIn('Ran 2 tests', log)
            self.assertIn('Ran 1 test', log)
            self.assertEqual(ci.digest(log_root / 'test.log'), receipt['LogSha256'])

    def test_proof_rejects_mismatched_section_arguments_before_start(self):
        with patch.object(ci, 'load') as loader:
            with self.assertRaises(ValueError):
                ci.test_command(['unused'], 'Cargo', section_kind='only-kind')
            loader.assert_not_called()

    def test_exact_rust_pin_rejects_prefix_version(self):
        with patch.object(ci, 'checked', return_value='rustc 1.99.10 (hash date)'):
            with self.assertRaises(ValueError):
                ci.assert_rust()
        with patch.object(ci, 'checked', side_effect=['rustc 1.99.1 (hash date)', '1.99.10-x86_64-pc-windows-msvc (default)']):
            with self.assertRaises(ValueError):
                ci.assert_rust(include_active=True)
        with patch.object(ci, 'checked', side_effect=['rustc 1.99.1 (hash date)', '1.99.1-x86_64-pc-windows-msvc (directory override)']):
            self.assertTrue(ci.assert_rust(include_active=True).startswith('rustc 1.99.1 '))

    def test_pe_validation_reuses_release_parser(self):
        with tempfile.TemporaryDirectory() as temporary:
            binary = Path(temporary) / 'claw.exe'
            binary_fixture(binary)
            info = ci.pe_info(binary)
            self.assertEqual(info, {'machine': '0x8664', 'architecture': 'x86-64',
                                    'stackReserveBytes': 2097152, 'signed': False})
            binary_fixture(binary, machine=0xaa64)
            with self.assertRaises(ValueError):
                ci.pe_info(binary)
            binary.write_bytes(b'MZ')
            with self.assertRaises(ValueError):
                ci.pe_info(binary)

    def test_windows_artifact_manifest_binds_both_locks_and_workflow(self):
        arguments = argparse.Namespace(variant='minimal', features='minimal', target='x86_64-pc-windows-msvc',
            profile='embedded-release', profile_dir='embedded-release', max_bytes=5242880,
            machine='0x8664', architecture='x86-64')
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            report, binary = root / 'report', root / 'claw.exe'
            binary_fixture(binary)
            environment = {'REPORT_DIR': str(report), 'BINARY_PATH': str(binary), 'GITHUB_RUN_ID': '123',
                'GITHUB_RUN_ATTEMPT': '2', 'GITHUB_REPOSITORY': 'owner/repo', 'GITHUB_SHA': 'a' * 40,
                'GITHUB_REF': 'refs/heads/main', 'GITHUB_WORKFLOW_REF': 'owner/repo/.github/workflows/quality.yml@refs/heads/main'}
            with patch.object(os, 'environ', dict(os.environ, **environment)), patch.object(ci, 'assert_rust', return_value='rustc 1.99.1 (test)'), \
                    patch.object(ci, 'checked', return_value='cargo 1.99.1 (test)'):
                self.assertEqual(ci.windows_verify(arguments), 0)
            manifest = json.loads((report / 'artifact-manifest.json').read_text(encoding='utf-8'))
            self.assertEqual(manifest['provenance']['runAttempt'], 2)
            self.assertEqual(manifest['headSha'], 'a' * 40)
            self.assertEqual(manifest['profileDir'], 'embedded-release')
            self.assertEqual(manifest['artifactSha256'], ci.digest(binary))
            self.assertEqual(set(manifest['lockfiles']), {'Cargo.lock', 'crates/claw-gui/package-lock.json'})
            self.assertEqual(manifest['features'], '--no-default-features --features minimal')

    def test_windows_size_and_stack_contracts_fail_before_copy(self):
        arguments = argparse.Namespace(variant='minimal', features='minimal', target='x86_64-pc-windows-msvc',
            profile='embedded-release', profile_dir='embedded-release', max_bytes=10,
            machine='0x8664', architecture='x86-64')
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            binary = root / 'claw.exe'
            binary_fixture(binary, stack=1024)
            with patch.object(os, 'environ', dict(os.environ, REPORT_DIR=str(root / 'report'), BINARY_PATH=str(binary))):
                with self.assertRaisesRegex(ValueError, 'size budget'):
                    ci.windows_verify(arguments)
                arguments.max_bytes = 5242880
                with patch.object(ci, 'assert_rust'), patch.object(ci, 'checked'):
                    with self.assertRaisesRegex(ValueError, 'stack reserve'):
                        ci.windows_verify(arguments)
            self.assertFalse((root / 'report').exists())

    def test_linux_manifest_binds_artifact_runtime_package_locks_and_provenance(self):
        arguments = argparse.Namespace(variant='linux-embedded-aarch64',
            target='aarch64-unknown-linux-gnu', profile='embedded-release',
            profile_dir='embedded-release', features='--no-default-features --features linux-embedded',
            machine='AArch64', architecture='aarch64', rust_toolchain='1.99.1',
            rustc_version='rustc 1.99.1 (test)', cargo_version='cargo 1.99.1 (test)',
            artifact_file='claw-linux-embedded-aarch64', max_bytes=5 * 1024 * 1024,
            runtime_package_file='claw-linux-embedded-aarch64-runtime.tar.gz')
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            report = root / 'report'
            report.mkdir()
            artifact = report / arguments.artifact_file
            artifact.write_bytes(b'linux executable')
            package = report / arguments.runtime_package_file
            package.write_bytes(b'runtime package')
            environment = {'REPORT_DIR': str(report), 'GITHUB_RUN_ID': '123',
                'GITHUB_RUN_ATTEMPT': '2', 'GITHUB_REPOSITORY': 'owner/repo',
                'GITHUB_SHA': 'a' * 40, 'GITHUB_REF': 'refs/heads/main',
                'GITHUB_WORKFLOW_REF': 'owner/repo/.github/workflows/quality.yml@refs/heads/main'}
            with patch.object(os, 'environ', dict(os.environ, **environment)):
                self.assertEqual(ci.linux_manifest(arguments), 0)
            manifest = json.loads((report / 'artifact-manifest.json').read_text(encoding='utf-8'))
            self.assertEqual(manifest['schemaVersion'], 1)
            self.assertEqual(manifest['variant'], arguments.variant)
            self.assertEqual(manifest['platform'], 'linux')
            self.assertEqual(manifest['features'], arguments.features)
            self.assertEqual(manifest['commit'], 'a' * 40)
            self.assertEqual(manifest['provenance']['runAttempt'], 2)
            self.assertEqual(manifest['artifactFile'], arguments.artifact_file)
            self.assertEqual(manifest['artifactSha256'], ci.digest(artifact))
            self.assertEqual(manifest['sizeBytes'], artifact.stat().st_size)
            self.assertEqual(manifest['runtimePackageFile'], arguments.runtime_package_file)
            self.assertEqual(manifest['runtimePackageSha256'], ci.digest(package))
            self.assertEqual(manifest['runtimePackageSizeBytes'], package.stat().st_size)
            self.assertEqual(set(manifest['lockfiles']), {'Cargo.lock', 'crates/claw-gui/package-lock.json'})

    def test_linux_manifest_rejects_missing_or_oversized_artifact(self):
        arguments = argparse.Namespace(variant='pc-agent', target='x86_64-unknown-linux-gnu',
            profile='release', profile_dir='release', features='--no-default-features --features pc-agent',
            machine='Advanced Micro Devices X86-64', architecture='x86-64', rust_toolchain='1.99.1',
            rustc_version='rustc 1.99.1 (test)', cargo_version='cargo 1.99.1 (test)',
            artifact_file='claw-pc-agent', max_bytes=1, runtime_package_file='')
        with tempfile.TemporaryDirectory() as temporary:
            report = Path(temporary) / 'report'
            report.mkdir()
            environment = {'REPORT_DIR': str(report), 'GITHUB_RUN_ID': '123',
                'GITHUB_RUN_ATTEMPT': '1', 'GITHUB_REPOSITORY': 'owner/repo',
                'GITHUB_SHA': 'a' * 40, 'GITHUB_REF': 'refs/heads/main',
                'GITHUB_WORKFLOW_REF': 'owner/repo/.github/workflows/quality.yml@refs/heads/main'}
            with patch.object(os, 'environ', dict(os.environ, **environment)):
                with self.assertRaisesRegex(ValueError, 'artifact is missing'):
                    ci.linux_manifest(arguments)
                (report / arguments.artifact_file).write_bytes(b'too large')
                with self.assertRaisesRegex(ValueError, 'size budget'):
                    ci.linux_manifest(arguments)
                arguments.max_bytes = 100
                for field, filename, error in (
                    ('artifact_file', '../claw-pc-agent', 'artifact file must be a report-local name'),
                    ('runtime_package_file', '../runtime.tar.gz', 'runtime package file must be a report-local name'),
                    ('runtime_package_file', 'missing-runtime.tar.gz', 'runtime package is missing'),
                ):
                    with self.subTest(field=field, filename=filename):
                        original = getattr(arguments, field)
                        setattr(arguments, field, filename)
                        with self.assertRaisesRegex(ValueError, error):
                            ci.linux_manifest(arguments)
                        self.assertFalse((report / 'artifact-manifest.json').exists())
                        setattr(arguments, field, original)
                self.assertEqual(ci.linux_manifest(arguments), 0)
            manifest = json.loads((report / 'artifact-manifest.json').read_text(encoding='utf-8'))
            self.assertNotIn('runtimePackageFile', manifest)
            self.assertNotIn('runtimePackageSha256', manifest)
            self.assertNotIn('runtimePackageSizeBytes', manifest)

    def test_rustsec_provenance_requires_exact_database_revision_before_outputs(self):
        with tempfile.TemporaryDirectory() as temporary:
            database = Path(temporary) / 'rustsec-advisory-db'
            (database / '.git').mkdir(parents=True)
            environment = {'RUSTSEC_DB_PATH': str(database), 'RUSTSEC_DB_REVISION': 'a' * 40}
            with patch.object(os, 'environ', dict(os.environ, **environment)), \
                    patch.object(ci, 'checked', side_effect=['rustc 1.99.1 (test)', 'cargo 1.99.1 (test)',
                        'b' * 40, 'c' * 40]) as checked, patch.object(ci, 'append_actions') as output:
                with self.assertRaisesRegex(ValueError, 'RustSec advisory DB revision'):
                    ci.rustsec_provenance(argparse.Namespace())
            self.assertEqual([call.args[0][0] for call in checked.call_args_list],
                             ['rustc', 'cargo', 'git', 'git'])
            self.assertTrue(all(call.kwargs == {'stderr': None} for call in checked.call_args_list))
            output.assert_not_called()
            self.assertEqual(checked.call_args_list[2].args[0],
                             ['git', '-C', str(database), 'rev-parse', 'HEAD'])
            self.assertEqual(checked.call_args_list[3].args[0],
                             ['git', '-C', str(database), 'rev-parse', 'HEAD^{tree}'])
            with patch.object(os, 'environ', dict(os.environ, **environment)), \
                    patch.object(ci, 'checked', side_effect=['rustc 1.99.1 (test)', 'cargo 1.99.1 (test)',
                        'a' * 40, 'b' * 40]), patch.object(ci, 'append_actions') as output, \
                    contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(ci.rustsec_provenance(argparse.Namespace()), 0)
            output.assert_called_once_with('GITHUB_OUTPUT', {'rustc_version': 'rustc 1.99.1 (test)',
                'cargo_version': 'cargo 1.99.1 (test)', 'db_revision': 'a' * 40, 'db_tree_sha256': 'b' * 40})

    def test_cargo_audit_version_keeps_exact_pin_and_raw_reported_value(self):
        environment = {'CARGO_AUDIT_VERSION': '0.21.2'}
        with patch.object(os, 'environ', dict(os.environ, **environment)), \
                    patch.object(ci, 'checked', return_value='cargo-audit 0.21.2') as checked, \
                patch.object(ci, 'append_actions') as output, contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(ci.cargo_audit_version(argparse.Namespace()), 0)
        checked.assert_called_once_with(['cargo', 'audit', '--version'], stderr=None)
        output.assert_called_once_with('GITHUB_OUTPUT', {'version': 'cargo-audit 0.21.2'})
        with patch.object(os, 'environ', dict(os.environ, **environment)), \
                patch.object(ci, 'checked', return_value='cargo-audit 0.21.20'), \
                patch.object(ci, 'append_actions') as output:
            with self.assertRaisesRegex(ValueError, 'unexpected cargo-audit version'):
                ci.cargo_audit_version(argparse.Namespace())
            output.assert_not_called()

    def test_cargo_audit_run_preserves_raw_json_exit_code_hash_and_empty_fallback(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary) / 'security-audit'
            environment = {'SECURITY_AUDIT_DIR': str(directory),
                           'RUSTSEC_DB_PATH': str(Path(temporary) / 'rustsec-advisory-db')}
            audit = b'{"vulnerabilities":[]}'

            def run(argv, **options):
                options['stdout'].write(audit)
                return subprocess.CompletedProcess(argv, 17)

            with patch.object(os, 'environ', dict(os.environ, **environment)), \
                    patch.object(ci.subprocess, 'run', side_effect=run) as process, \
                    patch.object(ci.load('quality-process'), 'execution_command', side_effect=lambda argv: argv), \
                    patch.object(ci, 'append_actions') as output, contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(ci.cargo_audit_run(argparse.Namespace()), 17)
            raw = directory / 'cargo-audit.json'
            self.assertEqual(raw.read_bytes(), audit)
            self.assertEqual(process.call_args.args[0], ['cargo', 'audit', '--no-fetch', '--db',
                str(Path(temporary) / 'rustsec-advisory-db'), '--json'])
            self.assertEqual(output.call_args.args[1], {'json_sha256': ci.digest(raw), 'exit_code': 17})

            def empty_run(argv, **options):
                return subprocess.CompletedProcess(argv, 0)

            directory = Path(temporary) / 'empty-audit'
            with patch.object(os, 'environ', dict(os.environ, SECURITY_AUDIT_DIR=str(directory),
                    RUSTSEC_DB_PATH=environment['RUSTSEC_DB_PATH'])), \
                    patch.object(ci.subprocess, 'run', side_effect=empty_run), \
                    patch.object(ci.load('quality-process'), 'execution_command', side_effect=lambda argv: argv), \
                    patch.object(ci, 'append_actions') as output, contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(ci.cargo_audit_run(argparse.Namespace()), 0)
            raw = directory / 'cargo-audit.json'
            self.assertEqual(raw.read_bytes(), b'{"error":"cargo audit produced no JSON output"}\n')
            self.assertEqual(output.call_args.args[1], {'json_sha256': ci.digest(raw), 'exit_code': 0})

    def test_cargo_audit_state_classifies_missing_failure_and_success_fail_closed(self):
        for outcomes, expected in ((('failure', 'skipped', 'skipped'), 'unavailable'),
                                   (('success', 'success', 'failure'), 'failed'),
                                   (('success', 'success', 'success'), 'passed')):
            with self.subTest(outcomes=outcomes), patch.object(ci, 'append_actions') as output, \
                    contextlib.redirect_stdout(io.StringIO()):
                args = argparse.Namespace(install_outcome=outcomes[0], version_outcome=outcomes[1],
                                          audit_outcome=outcomes[2])
                self.assertEqual(ci.cargo_audit_state(args), 0)
            output.assert_called_once_with('GITHUB_OUTPUT', {'state': expected})

    def test_security_ci_subcommands_dispatch_through_existing_cli(self):
        cases = (
            (['rustsec-provenance'], 'rustsec_provenance'),
            (['cargo-audit-version'], 'cargo_audit_version'),
            (['cargo-audit-run'], 'cargo_audit_run'),
            (['cargo-audit-state', '--install-outcome', 'success', '--version-outcome', 'success',
              '--audit-outcome', 'failure'], 'cargo_audit_state'),
        )
        for argv, function in cases:
            with self.subTest(argv=argv), patch.object(ci, function, return_value=0) as dispatch:
                self.assertEqual(ci.main(argv), 0)
            self.assertEqual(dispatch.call_count, 1)

    def test_security_job_delegates_rustsec_and_audit_logic_to_python(self):
        quality = (ROOT / '.github/workflows/quality.yml').read_text(encoding='utf-8')
        security = quality.split('\n  security:\n', 1)[1].split('\n  evidence-summary:\n', 1)[0]
        for action in ('rustsec-provenance', 'cargo-audit-version', 'cargo-audit-run', 'cargo-audit-state'):
            self.assertIn('scripts/quality-ci.py ' + action, security)
        for marker in ('name: cargo-audit-evidence', 'required cargo-audit gate did not pass',
                       'if: always()', "continue-on-error: true"):
            self.assertIn(marker, security)
        self.assertNotIn('cargo audit --no-fetch', security)
        self.assertNotIn('sha256sum', security)

    def test_gui_raw_audits_survive_malformed_full_and_failing_production(self):
        native = ci.load('quality-native-gates')
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            production = json.dumps({'auditReportVersion': 2, 'vulnerabilities': {},
                                     'metadata': {'vulnerabilities': {'info': 0, 'low': 0, 'moderate': 0,
                                                                     'high': 0, 'critical': 0, 'total': 0}}})
            results = [(0, 'malformed'), (2, production)]
            with patch.object(os, 'environ', dict(os.environ, CLAW_VERIFY='0')), \
                    patch.object(native.shutil, 'which', return_value='npm'), \
                    patch.object(native, 'command', side_effect=results) as command, \
                    patch.object(native, 'gui_audit', wraps=native.gui_audit) as audit, \
                    patch.object(ci, 'command', side_effect=AssertionError('CI must use the shared audit runner')), \
                    patch.object(ci, 'append_actions') as output, \
                    contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(ci.gui_audits(root), 1)
            self.assertEqual(audit.call_args_list, [
                unittest.mock.call(production=False, json_path=root / 'npm-audit.json', quiet=True),
                unittest.mock.call(production=True, json_path=root / 'npm-audit-production.json', quiet=True)])
            self.assertEqual(command.call_count, 2)
            self.assertEqual((root / 'npm-audit.json').read_text(encoding='utf-8'), 'malformed')
            self.assertEqual((root / 'npm-audit-production.json').read_text(encoding='utf-8'), production)
            values = output.call_args[0][1]
            self.assertEqual(values['full_outcome'], 'failure')
            self.assertEqual(values['production_outcome'], 'failure')
            self.assertEqual(values['json_sha256'], ci.digest(root / 'npm-audit.json'))
            self.assertEqual(values['production_json_sha256'], ci.digest(root / 'npm-audit-production.json'))

    def test_gui_shared_audits_publish_successful_raw_evidence_and_hashes(self):
        native = ci.load('quality-native-gates')
        report = json.dumps({'auditReportVersion': 2, 'vulnerabilities': {},
                             'metadata': {'vulnerabilities': {'info': 0, 'low': 0, 'moderate': 0,
                                                             'high': 0, 'critical': 0, 'total': 0}}})
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            with patch.object(os, 'environ', dict(os.environ, CLAW_VERIFY='0')), \
                    patch.object(native.shutil, 'which', return_value='npm'), \
                    patch.object(native, 'command', return_value=(0, report)) as command, \
                    patch.object(ci, 'command', side_effect=AssertionError('CI must use the shared audit runner')), \
                    patch.object(ci, 'append_actions') as output, \
                    contextlib.redirect_stdout(io.StringIO()) as stdout:
                self.assertEqual(ci.gui_audits(root), 0)
            self.assertEqual(command.call_count, 2)
            self.assertTrue(all(call.kwargs['quiet'] for call in command.call_args_list))
            self.assertNotIn(report, stdout.getvalue())
            self.assertNotIn('--omit=dev', command.call_args_list[0].args[0])
            self.assertIn('--omit=dev', command.call_args_list[1].args[0])
            self.assertEqual(output.call_args.args[1], {
                'json_sha256': ci.digest(root / 'npm-audit.json'),
                'exit_code': 0, 'full_outcome': 'success',
                'production_json_sha256': ci.digest(root / 'npm-audit-production.json'),
                'production_exit_code': 0, 'production_outcome': 'success'})
            for filename in ('npm-audit.json', 'npm-audit-production.json'):
                self.assertEqual((root / filename).read_bytes(), report.encode('utf-8'))

    def test_gui_allowlist_error_preserves_raw_evidence_and_continues_production_audit(self):
        native = ci.load('quality-native-gates')
        report = json.dumps({'auditReportVersion': 2, 'vulnerabilities': {},
                             'metadata': {'vulnerabilities': {'info': 0, 'low': 0, 'moderate': 0,
                                                             'high': 0, 'critical': 0, 'total': 0}}})
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            with patch.object(os, 'environ', dict(os.environ, CLAW_VERIFY='0')), \
                    patch.object(native.shutil, 'which', return_value='npm'), \
                    patch.object(native, 'command', return_value=(0, report)) as command, \
                    patch.object(native, 'load_json', return_value={}), \
                    patch.object(ci, 'append_actions') as output, \
                    contextlib.redirect_stdout(io.StringIO()) as stdout:
                self.assertEqual(ci.gui_audits(root), 1)
            self.assertEqual(command.call_count, 2)
            self.assertNotIn(report, stdout.getvalue())
            self.assertIn('npm audit evidence rejected: GUI audit exception file must contain an array',
                          stdout.getvalue())
            self.assertEqual(output.call_args.args[1]['full_outcome'], 'failure')
            self.assertEqual(output.call_args.args[1]['production_outcome'], 'success')
            for filename in ('npm-audit.json', 'npm-audit-production.json'):
                self.assertEqual((root / filename).read_bytes(), report.encode('utf-8'))

    def test_gui_missing_npm_preserves_not_run_outcomes_without_fabricated_json(self):
        native = ci.load('quality-native-gates')
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            with patch.object(native, 'gui_audit', return_value=2) as audit, \
                    patch.object(ci, 'append_actions') as output:
                self.assertEqual(ci.gui_audits(root), 2)
            self.assertEqual(audit.call_count, 2)
            self.assertEqual(output.call_args.args[1], {
                'json_sha256': '', 'exit_code': 2, 'full_outcome': 'failure',
                'production_json_sha256': '', 'production_exit_code': 2,
                'production_outcome': 'failure'})
            self.assertEqual(list(root.iterdir()), [])

    def test_rc_commands_preserve_validate_only_and_assembly_arguments(self):
        with tempfile.TemporaryDirectory() as temporary:
            env = {'RUNNER_TEMP': temporary, 'QUALITY_RUN_ID': '123', 'EXPECTED_COMMIT': 'a' * 40,
                   'RC_QUALITY_RUN_PROVENANCE': 'provenance.json', 'RC_SBOM_TOOL_VERSIONS': 'tools.json',
                   'NSIS_PATH': 'installer.exe'}
            with patch.object(os, 'environ', dict(os.environ, **env)), patch.object(ci.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0)) as run, \
                    patch.object(ci, 'append_actions') as output:
                self.assertEqual(ci.rc_validate(), 0)
                self.assertIn('--validate-only', run.call_args[0][0])
                self.assertNotIn('--nsis-path', run.call_args[0][0])
                self.assertEqual(ci.rc_validate(assemble=True), 0)
                self.assertNotIn('--validate-only', run.call_args[0][0])
                self.assertIn('--nsis-path', run.call_args[0][0])
                self.assertEqual(output.call_args[0][0], 'GITHUB_ENV')

    def test_npm_binary_record_hashes_the_executed_cli(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            launcher = directory / 'npm.cmd'
            launcher.write_text('launcher')
            cli = directory / 'node_modules/npm/bin/npm-cli.js'
            cli.parent.mkdir(parents=True)
            cli.write_text('actual npm program')
            with patch.object(ci.shutil, 'which', return_value=str(launcher)):
                record = ci.binary_record('npm.cmd')
            self.assertEqual(record['command'], 'npm.cmd')
            self.assertEqual(Path(record['path']), cli)
            self.assertEqual(record['sha256'], ci.digest(cli))

    def test_sbom_preparation_keeps_pins_cli_hashes_and_runner_environment(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            environment = {'CARGO_HOME': str(directory / 'cargo'), 'NPM_CONFIG_CACHE': str(directory / 'npm'),
                           'RUNNER_TEMP': str(directory)}
            versions = ['cargo-cyclonedx 0.5.9', 'cargo-about 0.9.1', '6.0.0', 'v24.14.0', '11.10.0']
            with patch.object(os, 'environ', dict(os.environ, **environment)), patch.object(ci, 'checked', side_effect=versions) as checked, \
                    patch.object(ci, 'install') as installed, \
                    patch.object(ci, 'binary_record', side_effect=lambda name: {'command': name, 'path': name, 'sha256': 'a' * 64}), \
                    patch.object(ci, 'append_actions') as actions:
                self.assertEqual(ci.rc_prepare_tools(), 0)
            record = json.loads((directory / 'rc-sbom-tool-versions.json').read_text(encoding='utf-8'))
            self.assertEqual(record['cargoCyclonedx'], 'cargo-cyclonedx 0.5.9')
            self.assertEqual(set(record['binaries']), {'cargo', 'cargoCyclonedx', 'cargoAbout', 'node', 'npm', 'npx'})
            self.assertIn(['cargo', 'install', '--locked', '--version', '0.5.9', 'cargo-cyclonedx'],
                          [call.args[0] for call in installed.call_args_list])
            self.assertEqual(actions.call_args[0][1]['NPM_CONFIG_CACHE'], directory / 'npm')

    def test_sbom_preparation_rejects_prefix_version_before_tool_receipt(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            environment = {'CARGO_HOME': str(directory / 'cargo'), 'NPM_CONFIG_CACHE': str(directory / 'npm'),
                           'RUNNER_TEMP': str(directory)}
            versions = ['cargo-cyclonedx 0.5.90', 'cargo-about 0.9.1', '6.0.0', 'v24.14.0', '11.10.0']
            with patch.object(os, 'environ', dict(os.environ, **environment)), patch.object(ci, 'install'), patch.object(ci, 'checked', side_effect=versions):
                with self.assertRaisesRegex(ValueError, 'cargoCyclonedx'):
                    ci.rc_prepare_tools()
            self.assertFalse((directory / 'rc-sbom-tool-versions.json').exists())

    def test_installer_streams_and_rejects_failed_exit(self):
        process = ci.load('quality-process')
        with patch.object(process, 'execution_command', return_value=['resolved-tool']), \
                patch.object(ci.subprocess, 'run', return_value=subprocess.CompletedProcess([], 9)) as run:
            with self.assertRaisesRegex(ValueError, 'failed'):
                ci.install(['tool', 'install'])
        self.assertEqual(run.call_args[0][0], ['resolved-tool'])
        self.assertNotIn('stdout', run.call_args.kwargs)
        self.assertNotIn('stderr', run.call_args.kwargs)

    def test_cleanup_is_confined_to_generated_staging(self):
        with tempfile.TemporaryDirectory() as temporary:
            temporary = Path(temporary)
            output = temporary / '.tmp/rc-candidate-123'
            staging = output / '.staging'
            staging.mkdir(parents=True)
            (staging / 'generated').write_text('generated')
            (output / 'keep').write_text('keep')
            with patch.object(os, 'environ', dict(os.environ, RUNNER_TEMP=str(temporary), QUALITY_RUN_ID='123')):
                self.assertEqual(ci.rc_clean_staging(), 0)
            self.assertFalse(staging.exists())
            self.assertEqual((output / 'keep').read_text(), 'keep')
            with patch.object(os, 'environ', dict(os.environ, RUNNER_TEMP=str(temporary), QUALITY_RUN_ID='../escape')):
                with self.assertRaises(ValueError):
                    ci.rc_clean_staging()

    def test_actions_values_reject_newline_injection(self):
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary) / 'outputs'
            with patch.object(os, 'environ', dict(os.environ, GITHUB_OUTPUT=str(output))):
                with self.assertRaises(ValueError):
                    ci.append_actions('GITHUB_OUTPUT', {'value': 'first\nforged=true'})
            self.assertEqual(output.read_text(), '')

    def test_workflows_have_no_powershell_and_preserve_jobs_matrices_artifacts(self):
        quality = (ROOT / '.github/workflows/quality.yml').read_text(encoding='utf-8')
        release = (ROOT / '.github/workflows/release-candidate.yml').read_text(encoding='utf-8')
        for text in (quality, release):
            self.assertNotRegex(text, r'(?i)pwsh|\.ps1\b|\.psm1\b')
            self.assertIn('python-version: "3.15.2"', text)
        jobs = re.findall(r'^  ([\w-]+):$', quality.split('\njobs:\n', 1)[1], re.M)
        self.assertEqual(jobs, ['gateway-and-embodied', 'fmt', 'clippy', 'rustdoc', 'repository-hygiene',
            'governance', 'test', 'recovery-contracts', 'hardware-contracts', 'binary-size',
            'windows-binary-size', 'gui', 'security', 'evidence-summary'])
        for marker in ('profile: linux-embedded', 'variant: linux-embedded-aarch64', 'profile: minimal',
                       'variant: pc-agent', 'variant: minimal', 'name: npm-audit-evidence',
                       'name: cargo-audit-evidence', 'name: quality-gate-evidence', 'name: binary-size-windows-${{ matrix.variant }}'):
            self.assertIn(marker, quality)
        for marker in ('getWorkflowRun', 'getWorkflow', 'run.head_sha', 'run.run_attempt', 'run.conclusion',
                       'rc-validate', 'rc-prepare-tools', 'rc-resolve-target', 'rc-smoke', 'rc-assemble',
                       'rc-clean-staging', 'pattern: binary-size-*', 'retention-days: 14', 'actions: read',
                       'required: true', 'cancel-in-progress: false'):
            self.assertIn(marker, release)

    def test_mainline_regressions_have_frozen_git_history_in_ci(self):
        quality = (ROOT / '.github/workflows/quality.yml').read_text(encoding='utf-8')
        embodied = quality.split('\n  gateway-and-embodied:\n', 1)[1].split('\n  fmt:\n', 1)[0]
        self.assertRegex(embodied, r'(?m)^      - uses: actions/checkout@v4\n'
                         r'        with:\n(?:          #[^\n]*\n)*          fetch-depth: 0$')
        self.assertIn('python -B -m unittest discover -s tools/embodied/tests', embodied)
        wrapper = (ROOT / 'tools/embodied/tests/test_mainline_automation.py').read_text(encoding='utf-8')
        self.assertIn('loader.discover(directory, pattern="test_mainline_*.py"', wrapper)

    def test_windows_and_linux_run_the_complete_python_framework(self):
        quality = (ROOT / '.github/workflows/quality.yml').read_text(encoding='utf-8')
        linux = quality.split('\n  gateway-and-embodied:\n', 1)[1].split('\n  fmt:\n', 1)[0]
        windows = quality.split('\n  test:\n', 1)[1].split('\n  recovery-contracts:\n', 1)[0]
        command = 'python -B scripts/quality-ci.py test --format Unittest -- python -B -m unittest discover -s tools/embodied/tests'
        self.assertIn('runs-on: ubuntu-latest', linux)
        self.assertIn(command, linux)
        self.assertIn("fetch-depth: ${{ matrix.os == 'windows-latest' && matrix.profile == 'pc-agent' && '0' || '1' }}", windows)
        self.assertRegex(windows, r"- name: Test Python framework on Windows\n"
                         r"        if: matrix.os == 'windows-latest' && matrix.profile == 'pc-agent'\n"
                         r"        run: >-\n          " + re.escape(command))
        self.assertTrue((ROOT / 'tools/embodied/tests/test_promote_release_candidate.py').is_file())


if __name__ == '__main__':
    unittest.main()
