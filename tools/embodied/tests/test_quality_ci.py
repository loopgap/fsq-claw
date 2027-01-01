"""CI adapters preserve test proof, artifact bindings and failure behavior."""

import argparse
import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import re
import shlex
import struct
import subprocess
import sys
import tempfile
import tarfile
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[3]
SPEC = importlib.util.spec_from_file_location('quality_ci', ROOT / 'scripts/quality-ci.py')
ci = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ci)
CLEAN_CARGO_AUDIT = b'{"vulnerabilities":{"found":false,"count":0,"list":[]}}'


def setUpModule():
    (ROOT / '.tmp').mkdir(exist_ok=True)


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
    def make_binary_evidence(self, root, mutate=None, duplicate=False, package_layout='valid'):
        promotion = ci.load('promote-release-candidate')
        evidence = root / 'binary-evidence'
        environment = {
            'BINARY_EVIDENCE_DIR': str(evidence),
            'GITHUB_SHA': 'a' * 40,
            'GITHUB_RUN_ID': '123',
            'GITHUB_RUN_ATTEMPT': '2',
            'GITHUB_REPOSITORY': 'owner/repo',
            'GITHUB_WORKFLOW_REF': 'owner/repo/.github/workflows/quality.yml@refs/heads/main',
            'GITHUB_REF': 'refs/heads/main',
            'RUST_TOOLCHAIN': ci.RUST_VERSION,
        }
        for spec in promotion.expected_artifacts():
            directory = evidence / spec['EvidenceName']
            directory.mkdir(parents=True)
            artifact = directory / spec['ArtifactFile']
            artifact.write_bytes((spec['EvidenceName'] + ' binary').encode())
            manifest = {
                'schemaVersion': 1, 'variant': spec['Variant'], 'platform': spec['Platform'],
                'target': spec['Target'], 'profile': spec['Profile'], 'profileDir': spec['ProfileDir'],
                'features': spec['Features'], 'rustToolchain': ci.RUST_VERSION,
                'rustcVersion': 'rustc 1.100.1 (fixture)', 'cargoVersion': 'cargo 1.100.1 (fixture)',
                'commit': environment['GITHUB_SHA'], 'headSha': environment['GITHUB_SHA'],
                'runId': 123, 'runAttempt': 2, 'repository': 'owner/repo',
                'workflowPath': '.github/workflows/quality.yml',
                'workflowRef': environment['GITHUB_WORKFLOW_REF'], 'ref': 'refs/heads/main',
                'provenance': {
                    'runId': 123, 'runAttempt': 2, 'repository': 'owner/repo',
                    'workflowPath': '.github/workflows/quality.yml',
                    'workflowRef': environment['GITHUB_WORKFLOW_REF'], 'ref': 'refs/heads/main',
                    'headSha': environment['GITHUB_SHA'],
                },
                'lockfiles': {name: ci.digest(ROOT / name)
                              for name in ('Cargo.lock',)},
                'artifactFile': spec['ArtifactFile'], 'artifactSha256': ci.digest(artifact),
                'sizeBytes': artifact.stat().st_size, 'maxBytes': spec['MaxBytes'],
                'machine': spec['Machine'], 'architecture': spec['Architecture'],
            }
            if spec['Variant'] == 'linux-embedded-aarch64':
                package_name = 'claw-linux-embedded-aarch64-runtime.tar.gz'
                package = directory / package_name
                self.write_runtime_package(package, artifact.read_bytes(), layout=package_layout)
                manifest.update(runtimePackageFile=package_name, runtimePackageSha256=ci.digest(package),
                                runtimePackageSizeBytes=package.stat().st_size)
            if mutate:
                mutate(spec, manifest, artifact, directory)
            (directory / 'artifact-manifest.json').write_text(json.dumps(manifest), encoding='utf-8')
        if duplicate:
            extra = evidence / 'unexpected' / 'artifact-manifest.json'
            extra.parent.mkdir()
            extra.write_text('{}', encoding='utf-8')
        return evidence, environment

    @staticmethod
    def write_runtime_package(path, host_binary, layout='valid'):
        with tarfile.open(path, 'w:gz') as archive:
            files = {
                'bin/claw': host_binary,
                'bin/claw-gateway': b'gateway',
                'lib/claw/libsqlite3.so.0': b'sqlite',
            }
            if layout == 'missing-gateway':
                files.pop('bin/claw-gateway')
            for name, data in files.items():
                member = tarfile.TarInfo(name)
                member.size = len(data)
                member.mode = 0o755 if name.startswith('bin/') else 0o644
                archive.addfile(member, io.BytesIO(data))
            if layout != 'missing-symlink':
                link = tarfile.TarInfo('lib/claw/libsqlite3.so')
                link.type = tarfile.SYMTYPE
                link.linkname = 'libsqlite3.so.0'
                archive.addfile(link)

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

    def test_cargo_receipt_counts_only_the_requested_parent_section(self):
        header = 'Running tests/fixture.rs (target/debug/deps/fixture-12345678)\nrunning 1 test\n'
        tally = 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured;\n'
        child = 'running 1 test\ntest child ... ok\n' + tally
        parent = 'test parent ... ok\n' + tally
        other = header.replace('fixture', 'other') + parent
        cases = (
            ('nested', header + child + parent, 0, 1, 1),
            ('incomplete', header + child, 1, 1, 0),
            ('unrelated', other + header + parent, 0, 1, 1),
            ('absent', other, 1, 0, 0),
        )
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as temporary:
            for name, log, expected_exit, running, executed in cases:
                with self.subTest(name=name):
                    code, receipt = self.run_proof(Path(temporary), name, log,
                        section_kind='tests/fixture.rs', section_bin='fixture')
                    self.assertEqual(code, expected_exit)
                    self.assertEqual((receipt['RunningTests'], receipt['ExecutedTests']), (running, executed))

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
        with patch.object(ci, 'checked', return_value='rustc 1.100.10 (hash date)'):
            with self.assertRaises(ValueError):
                ci.assert_rust()
        with patch.object(ci, 'checked', side_effect=['rustc 1.100.1 (hash date)', '1.100.10-x86_64-pc-windows-msvc (default)']):
            with self.assertRaises(ValueError):
                ci.assert_rust(include_active=True)
        with patch.object(ci, 'checked', side_effect=['rustc 1.100.1 (hash date)', '1.100.1-x86_64-pc-windows-msvc (directory override)']):
            self.assertTrue(ci.assert_rust(include_active=True).startswith('rustc 1.100.1 '))

    def test_rustup_diagnostics_do_not_enter_parsed_tool_output(self):
        probe = [sys.executable, '-c', 'import sys; print("info: syncing", file=sys.stderr); print("rustc 1.100.1")']
        self.assertEqual(ci.checked(probe), 'rustc 1.100.1')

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
            profile='embedded-release', profile_dir='embedded-release', max_bytes=7864320,
            machine='0x8664', architecture='x86-64')
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            report, binary = root / 'report', root / 'claw.exe'
            binary_fixture(binary)
            environment = {'REPORT_DIR': str(report), 'BINARY_PATH': str(binary), 'GITHUB_RUN_ID': '123',
                'GITHUB_RUN_ATTEMPT': '2', 'GITHUB_REPOSITORY': 'owner/repo', 'GITHUB_SHA': 'a' * 40,
                'GITHUB_REF': 'refs/heads/main', 'GITHUB_WORKFLOW_REF': 'owner/repo/.github/workflows/quality.yml@refs/heads/main'}
            with patch.object(os, 'environ', dict(os.environ, **environment)), patch.object(ci, 'assert_rust', return_value='rustc 1.100.1 (test)'), \
                    patch.object(ci, 'checked', return_value='cargo 1.100.1 (test)'):
                self.assertEqual(ci.windows_verify(arguments), 0)
            manifest = json.loads((report / 'artifact-manifest.json').read_text(encoding='utf-8'))
            self.assertEqual(manifest['provenance']['runAttempt'], 2)
            self.assertEqual(manifest['headSha'], 'a' * 40)
            self.assertEqual(manifest['profileDir'], 'embedded-release')
            self.assertEqual(manifest['artifactSha256'], ci.digest(binary))
            self.assertEqual(set(manifest['lockfiles']), {'Cargo.lock'})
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
                with patch.object(ci.shutil, 'copyfile') as copyfile:
                    with self.assertRaisesRegex(ValueError, '^binary exceeds size budget: actual=512 bytes, limit=10 bytes$'):
                        ci.windows_verify(arguments)
                    copyfile.assert_not_called()
                arguments.max_bytes = 7864320
                with patch.object(ci, 'assert_rust'), patch.object(ci, 'checked'):
                    with self.assertRaisesRegex(ValueError, 'stack reserve'):
                        ci.windows_verify(arguments)
            self.assertFalse((root / 'report').exists())

    def test_windows_oversize_records_only_measurements_in_existing_report(self):
        with tempfile.TemporaryDirectory() as temporary:
            report = Path(temporary) / 'report'
            report.mkdir()
            binary = Path(temporary) / 'claw.exe'
            binary_fixture(binary)
            with patch.dict(os.environ, REPORT_DIR=str(report), BINARY_PATH=str(binary)):
                with self.assertRaisesRegex(ValueError, 'binary exceeds size budget'):
                    ci.windows_verify(argparse.Namespace(max_bytes=10))
            self.assertEqual(list(report.iterdir()), [report / 'binary-metadata.txt'])
            self.assertEqual((report / 'binary-metadata.txt').read_text(), 'size_bytes=512\nmax_bytes=10\n')

    def test_linux_manifest_binds_artifact_runtime_package_locks_and_provenance(self):
        arguments = argparse.Namespace(variant='linux-embedded-aarch64',
            target='aarch64-unknown-linux-gnu', profile='embedded-release',
            profile_dir='embedded-release', features='--no-default-features --features linux-embedded',
            machine='AArch64', architecture='aarch64', rust_toolchain='1.100.1',
            rustc_version='rustc 1.100.1 (test)', cargo_version='cargo 1.100.1 (test)',
            artifact_file='claw-linux-embedded-aarch64', max_bytes=7 * 1024 * 1024,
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
            self.assertEqual(set(manifest['lockfiles']), {'Cargo.lock'})

    def test_linux_manifest_rejects_missing_or_oversized_artifact(self):
        arguments = argparse.Namespace(variant='pc-agent', target='x86_64-unknown-linux-gnu',
            profile='release', profile_dir='release', features='--no-default-features --features pc-agent',
            machine='Advanced Micro Devices X86-64', architecture='x86-64', rust_toolchain='1.100.1',
            rustc_version='rustc 1.100.1 (test)', cargo_version='cargo 1.100.1 (test)',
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
                    patch.object(ci, 'checked', side_effect=['rustc 1.100.1 (test)', 'cargo 1.100.1 (test)',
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
                    patch.object(ci, 'checked', side_effect=['rustc 1.100.1 (test)', 'cargo 1.100.1 (test)',
                        'a' * 40, 'b' * 40]), patch.object(ci, 'append_actions') as output, \
                    contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(ci.rustsec_provenance(argparse.Namespace()), 0)
            output.assert_called_once_with('GITHUB_OUTPUT', {'rustc_version': 'rustc 1.100.1 (test)',
                'cargo_version': 'cargo 1.100.1 (test)', 'db_revision': 'a' * 40, 'db_tree_sha256': 'b' * 40})

    def test_cargo_audit_version_keeps_exact_pin_and_raw_reported_value(self):
        for reported in ('cargo-audit 0.22.1', 'cargo-audit-audit 0.22.1'):
            with self.subTest(reported=reported), tempfile.TemporaryDirectory() as temporary, \
                    patch.dict(os.environ, CARGO_AUDIT_VERSION='0.22.1'), \
                    patch.object(ci, 'checked', return_value=reported) as checked, \
                    patch.object(ci, 'append_actions') as output, contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(ci.cargo_audit_version(argparse.Namespace()), 0)
                checked.assert_called_once_with(['cargo', 'audit', '--version'], stderr=None)
                output.assert_called_once_with('GITHUB_OUTPUT', {'version': reported})
                _, summary, _, _ = self.run_ci_summary_fixture(Path(temporary), output_updates=(
                    ('security', 'cargo_audit_version', output.call_args.args[1]['version']),))
                self.assertTrue(summary['releaseEligible'])
                self.assertEqual(summary['audit']['cargoAudit']['version'], reported)

    def test_cargo_audit_rejects_unexpected_tool_version_or_multiline_report(self):
        for reported in ('cargo-audit 0.22.10', 'cargo-audit-audit 0.22.10', 'other 0.22.1',
                         'cargo-audit\n0.22.1', 'cargo-audit-audit 0.22.1\nother 0.22.1'):
            with self.subTest(reported=reported), tempfile.TemporaryDirectory() as temporary, \
                    patch.dict(os.environ, CARGO_AUDIT_VERSION='0.22.1'), \
                    patch.object(ci, 'checked', return_value=reported), patch.object(ci, 'append_actions') as output, \
                    contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaisesRegex(ValueError, 'unexpected cargo-audit version'):
                    ci.cargo_audit_version(argparse.Namespace())
                output.assert_not_called()
                _, summary, _, _ = self.run_ci_summary_fixture(Path(temporary), output_updates=(
                    ('security', 'cargo_audit_version', reported),))
                self.assertEqual(summary['status'], 'UNVERIFIED')
                self.assertFalse(summary['releaseEligible'])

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
                self.assertEqual(ci.cargo_audit_state(args), 0 if expected == 'passed' else 1)
            output.assert_called_once_with('GITHUB_OUTPUT', {'state': expected})

    def test_python_probe_enforces_exact_requested_version_through_cli(self):
        with patch.object(ci, 'checked', return_value='Python 3.15.3') as checked, \
                contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(ci.main(['python-probe', '--expected-version', '3.15.3']), 0)
        checked.assert_called_once_with(['uv', 'run', '--no-project', '--offline', '--no-python-downloads',
                                         '--python', '3.15.3', 'python', '--version'], stderr=None)
        with patch.object(ci, 'checked', return_value='Python 3.15.2'), \
                contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(ci.main(['python-probe', '--expected-version', '3.15.3']), 1)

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
        self.assertIn('name: Upload cargo-audit evidence\n        if: always()', security)
        self.assertNotIn('required cargo-audit gate did not pass', security)
        self.assertNotIn('name: Enforce cargo-audit', security)
        self.assertIn('continue-on-error: true', security)
        self.assertNotIn('cargo audit --no-fetch', security)
        self.assertNotIn('sha256sum', security)

    def test_summary_job_delegates_binary_manifest_validation_to_existing_ci_module(self):
        quality = (ROOT / '.github/workflows/quality.yml').read_text(encoding='utf-8')
        summary = quality.split('\n  evidence-summary:\n', 1)[1]
        self.assertIn('scripts/quality-ci.py ci-summary', summary)
        self.assertIn('--enforce-verified', summary)
        self.assertIn('--binary-evidence-dir', summary)
        self.assertIn('--audit-evidence-dir', summary)
        self.assertIn('--output-dir', summary)
        self.assertNotIn('validate_artifact() {', summary)
        self.assertNotIn('jq ', summary)
        self.assertNotIn('sha256sum', summary)
        self.assertNotIn('find "$BINARY_EVIDENCE_DIR" -type f -name artifact-manifest.json', summary)
        self.assertNotIn('run: test "$EVIDENCE_STATUS" = "VERIFIED"', summary)

    def test_ci_summary_enforces_verified_status_in_python_when_requested(self):
        with tempfile.TemporaryDirectory() as temporary:
            result, summary, output, root = self.run_ci_summary_fixture(
                Path(temporary), enforce_verified=True, job_results={'governance': 'skipped'})
            self.assertEqual(result, 1)
            self.assertEqual(summary['status'], 'UNVERIFIED')
            self.assertEqual((root / 'actions-output.txt').read_text(encoding='utf-8'), 'status=UNVERIFIED\n')
            self.assertTrue((output / 'summary.json').is_file())

    def run_ci_summary_fixture(self, root, *, job_results=None, missing_jobs=(), binary_integrity=True,
                               audit_hash_mismatch=False, missing_audits=False,
                               output_dir=None, git_output=None, output_updates=None, cargo_report=CLEAN_CARGO_AUDIT,
                               job_outputs=None, missing_artifacts=(), run_environment=None,
                               enforce_verified=False):
        binary, audits = root / 'binary', root / 'audits'
        output = Path(output_dir) if output_dir is not None else root / 'quality'
        binary.mkdir()
        audits.mkdir()
        reports = {
            'cargo-audit.json': cargo_report,
        }
        if not missing_audits:
            for name, payload in reports.items():
                (audits / name).write_bytes(payload)
        needs = {
            name: {'result': 'success', 'outputs': {}}
            for name in ('test', 'gui', 'gateway-and-embodied', 'recovery-contracts', 'formal-models', 'security',
                         'binary-size', 'windows-binary-size', 'hardware-contracts', 'fmt', 'clippy',
                         'rustdoc', 'repository-hygiene', 'governance')
        }
        needs['security']['outputs'] = {
            'cargo_audit_state': 'passed', 'cargo_audit_version': 'cargo-audit 0.22.1',
            'cargo_audit_json_sha256': ci.digest(audits / 'cargo-audit.json') if not missing_audits else 'c' * 64,
            'cargo_audit_exit_code': '0', 'rustsec_db_revision': 'a' * 40, 'rustsec_db_tree_sha256': 'b' * 40,
            'rustc_version': 'rustc 1.100.1', 'cargo_version': 'cargo 1.100.1',
        }
        for job, key, value in output_updates or ():
            needs[job]['outputs'][key] = value
        for job, outputs in (job_outputs or {}).items():
            needs[job]['outputs'] = outputs
        if audit_hash_mismatch:
            needs['security']['outputs']['cargo_audit_json_sha256'] = 'f' * 64
        for name, result in (job_results or {}).items():
            needs[name]['result'] = result
        for name in missing_jobs:
            needs.pop(name)
        artifact_row = {
            'evidenceArtifact': 'binary-size-pc-agent', 'platform': 'windows', 'variant': 'pc-agent',
            'profile': 'pc-agent', 'profileDir': 'release', 'downloadedSizeBytes': 128,
            'downloadedSha256': '1' * 64, 'manifestSha256': '2' * 64, 'validated': binary_integrity,
        }
        artifacts = [artifact_row]
        if missing_artifacts:
            artifacts = [dict(artifact_row, evidenceArtifact=spec['EvidenceName'], platform=spec['Platform'])
                         for spec in ci.load('promote-release-candidate').expected_artifacts()
                         if spec['EvidenceName'] not in missing_artifacts]
            binary_integrity = False
        binary_report = {'artifactIntegrity': binary_integrity, 'artifacts': artifacts, 'errors': []}
        env = dict(os.environ, GITHUB_SHA='a' * 40, GITHUB_RUN_ID='123', GITHUB_RUN_ATTEMPT='1',
                   GITHUB_REPOSITORY='owner/repo', GITHUB_WORKFLOW_REF='owner/repo/.github/workflows/quality.yml@refs/heads/main',
                   GITHUB_REF='refs/heads/main', RUST_TOOLCHAIN=ci.RUST_VERSION, CARGO_AUDIT_VERSION='0.22.1',
                   GITHUB_STEP_SUMMARY=str(root / 'actions-summary.md'),
                   GITHUB_OUTPUT=str(root / 'actions-output.txt'))
        for name, value in (run_environment or {}).items():
            if value is None:
                env.pop(name)
            else:
                env[name] = value
        needs_path = root / 'needs.json'
        needs_path.write_text(json.dumps(needs), encoding='utf-8')
        args = argparse.Namespace(needs_json=needs_path, binary_evidence_dir=binary,
                                  audit_evidence_dir=audits, output_dir=output,
                                  enforce_verified=enforce_verified)
        git_responses = git_output or [(0, ''), (0, 'a' * 40)]
        with patch.object(os, 'environ', env), patch.object(ci, '_git_output', side_effect=git_responses), \
                patch.object(ci, 'validate_binary_artifacts', side_effect=lambda call_args: call_args.output.write_text(
                    json.dumps(binary_report), encoding='utf-8')):
            result = ci.ci_summary(args)
        return result, json.loads((output / 'summary.json').read_text(encoding='utf-8')), output, root

    def test_ci_summary_emits_schema_three_and_actions_status(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            result, summary, output, root = self.run_ci_summary_fixture(root)
            self.assertEqual(result, 0)
            self.assertEqual(summary['schemaVersion'], 3)
            self.assertEqual(summary['status'], 'VERIFIED')
            self.assertEqual(summary['score'], 100)
            self.assertEqual(summary['applicableGates'], 14)
            self.assertEqual(summary['evidencedGates'], 14)
            self.assertTrue(summary['releaseEligible'])
            self.assertEqual(summary['audit']['cargoAudit']['status'], 'passed')
            self.assertEqual(summary['jobs']['governance']['result'], 'success')
            self.assertEqual(len(summary['categories']), 6)
            self.assertEqual(summary['categories'][0], {'name': 'Software', 'weight': 20, 'status': 'Pass'})
            markdown = (output / 'summary.md').read_text(encoding='utf-8')
            self.assertIn('Schema version: `3`', markdown)
            self.assertIn('Status: **VERIFIED**', markdown)
            self.assertIn('Score: **100/100**', markdown)
            self.assertIn('| Software | 20 | Pass |', markdown)
            self.assertIn('| binary-size-pc-agent | windows | pc-agent |', markdown)
            self.assertIn('| Lockfile | SHA-256 |', markdown)
            self.assertEqual((root / 'actions-summary.md').read_text(encoding='utf-8'), markdown)
            self.assertEqual((root / 'actions-output.txt').read_text(encoding='utf-8'), 'status=VERIFIED\n')

    def test_ci_summary_maps_failed_skipped_and_missing_jobs(self):
        cases = (
            ('failed gate', {'job_results': {'governance': 'failure'}}, 'FAILED'),
            ('skipped gate', {'job_results': {'governance': 'skipped'}}, 'UNVERIFIED'),
            ('missing gate', {'missing_jobs': ('governance',)}, 'UNVERIFIED'),
        )
        for name, options, expected in cases:
            with self.subTest(case=name), tempfile.TemporaryDirectory() as temporary:
                _, summary, _, _ = self.run_ci_summary_fixture(Path(temporary), **options)
                self.assertEqual(summary['status'], expected)
                self.assertFalse(summary['releaseEligible'])
                if name == 'missing gate':
                    self.assertEqual(summary['applicableGates'], 14)
                    self.assertEqual(summary['evidencedGates'], 13)
                    self.assertEqual(summary['evidenceCoverage'], 92.86)
                if expected == 'UNVERIFIED':
                    self.assertIsNone(summary['score'])
                else:
                    self.assertEqual(summary['score'], 90)

    def test_ci_summary_keeps_coverage_when_only_a_job_is_unverified(self):
        with tempfile.TemporaryDirectory() as temporary:
            _, summary, _, _ = self.run_ci_summary_fixture(
                Path(temporary), job_results={'governance': 'skipped'})
            self.assertEqual(summary['status'], 'UNVERIFIED')
            self.assertIsNone(summary['score'])
            self.assertEqual(summary['evidenceCoverage'], 92.86)
            self.assertEqual(summary['evidencedGates'], 13)
            self.assertEqual(summary['applicableGates'], 14)

    def test_ci_coverage_counts_each_job_with_complete_evidence_once(self):
        linux = 'binary-size-minimal'
        windows = 'binary-size-windows-minimal'
        cases = (
            ('cancelled security', {'job_results': {'security': 'cancelled'}, 'job_outputs': {'security': {}}}, 13),
            ('missing gui', {'missing_jobs': ('gui',)}, 13),
            ('failed before audit', {'job_results': {'security': 'failure'}, 'job_outputs': {'security': {}}}, 13),
            ('cargo audit hash', {'audit_hash_mismatch': True}, 13),
            ('both audit jobs', {'missing_audits': True}, 13),
            ('cancelled gui with both audits missing', {'job_results': {'gui': 'cancelled'}, 'missing_audits': True}, 12),
            ('two linux binaries', {'missing_artifacts': (linux, 'binary-size-pc-agent')}, 13),
            ('both binary jobs', {'missing_artifacts': (linux, windows)}, 12),
            ('cancelled matching binary job', {'job_results': {'binary-size': 'cancelled'},
                                               'missing_artifacts': (linux,)}, 13),
            ('cancelled other binary job', {'job_results': {'binary-size': 'cancelled'},
                                            'missing_artifacts': (windows,)}, 12),
            ('mixed', {'job_results': {'gui': 'cancelled', 'governance': 'skipped'}, 'missing_audits': True,
                       'missing_artifacts': (windows,)}, 10),
            ('dirty', {'git_output': [(0, ' M file'), (0, 'a' * 40)]}, 0),
            ('commit drift', {'git_output': [(0, ''), (0, 'b' * 40)]}, 0),
        )
        for name, options, count in cases:
            with self.subTest(case=name), tempfile.TemporaryDirectory() as temporary:
                _, summary, output, _ = self.run_ci_summary_fixture(Path(temporary), **options)
                self.assertEqual(summary['status'], 'UNVERIFIED')
                self.assertFalse(summary['releaseEligible'])
                self.assertIsNone(summary['score'])
                self.assertEqual(summary['applicableGates'], 14)
                self.assertEqual(summary['evidencedGates'], count)
                coverage = round(100 * count / 14, 2)
                self.assertEqual(summary['evidenceCoverage'], coverage)
                self.assertIn(f'Evidence coverage: **{coverage:.2f}%** ({count}/14 jobs)',
                              (output / 'summary.md').read_text(encoding='utf-8'))

    def test_ci_summary_preserves_invalid_audit_outputs_and_emits_unverified_evidence(self):
        for job in ('security',):
            for value in (None, [], 'invalid', False, 17):
                with self.subTest(job=job, outputs=value), tempfile.TemporaryDirectory() as temporary:
                    result, summary, output, root = self.run_ci_summary_fixture(
                        Path(temporary), job_results={job: 'failure'}, job_outputs={job: value})
                    self.assertEqual(result, 0)
                    self.assertEqual(summary['status'], 'UNVERIFIED')
                    self.assertIsNone(summary['score'])
                    self.assertFalse(summary['releaseEligible'])
                    self.assertFalse(summary['auditProvenanceComplete'])
                    self.assertEqual(summary['jobs'][job], {'result': 'failure', 'outputs': value})
                    self.assertEqual(json.loads((output / 'jobs.json').read_bytes()), summary['jobs'])
                    self.assertIn('Status: **UNVERIFIED**', (output / 'summary.md').read_text(encoding='utf-8'))
                    self.assertEqual((root / 'actions-output.txt').read_text(encoding='utf-8'), 'status=UNVERIFIED\n')

    def test_ci_summary_samples_git_state_before_creating_output_directory(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            output = root / 'artifacts' / 'quality-gate'

            def git_output(*arguments):
                if arguments[0] == 'status':
                    return 0, '?? artifacts/quality-gate' if output.exists() else ''
                return 0, 'a' * 40

            _, summary, _, _ = self.run_ci_summary_fixture(root, output_dir=output, git_output=git_output)
            self.assertTrue(output.is_dir())
            self.assertFalse(summary['dirty'])

    def test_failed_git_probes_cannot_attest_a_clean_matching_commit(self):
        for responses in ([(128, ''), (0, 'a' * 40)], [(0, ''), (1, 'a' * 40)]):
            with self.subTest(responses=responses), tempfile.TemporaryDirectory() as temporary:
                result, summary, _, root = self.run_ci_summary_fixture(Path(temporary), git_output=responses)
                self.assertEqual(result, 0)
                self.assertFalse(summary['repositoryIntegrity'])
                self.assertFalse(summary['releaseEligible'])
                self.assertEqual(summary['status'], 'UNVERIFIED')
                self.assertIsNone(summary['score'])
                self.assertEqual((summary['evidencedGates'], summary['applicableGates'], summary['evidenceCoverage']),
                                 (0, 14, 0.0))
                self.assertEqual((root / 'actions-output.txt').read_text(encoding='utf-8'), 'status=UNVERIFIED\n')

    def test_ci_run_and_attempt_must_be_positive_even_with_matching_binary_manifests(self):
        for name, field in (('GITHUB_RUN_ID', 'runId'), ('GITHUB_RUN_ATTEMPT', 'runAttempt')):
            for value in (None, '0', '-1', 'bad'):
                with self.subTest(name=name, value=value), tempfile.TemporaryDirectory() as temporary:
                    root = Path(temporary)
                    _, summary, _, _ = self.run_ci_summary_fixture(root, run_environment={name: value})
                    self.assertFalse(summary['provenanceIntegrity'])
                    self.assertFalse(summary['releaseEligible'])
                    self.assertEqual(summary['status'], 'UNVERIFIED')
                    self.assertIsNone(summary['score'])
                    self.assertEqual((summary['evidencedGates'], summary['applicableGates'], summary['evidenceCoverage']),
                                     (0, 14, 0.0))

                    def set_zero_identity(spec, manifest, artifact, directory):
                        manifest[field] = manifest['provenance'][field] = 0

                    evidence, environment = self.make_binary_evidence(root, mutate=set_zero_identity)
                    if value is None:
                        environment.pop(name)
                    else:
                        environment[name] = value
                    output = root / 'validation' / 'binary-validation.json'
                    with patch.dict(os.environ, environment, clear=True), contextlib.redirect_stdout(io.StringIO()):
                        with self.assertRaisesRegex(ValueError, 'positive integers'):
                            ci.provenance()
                        self.assertEqual(ci.validate_binary_artifacts(argparse.Namespace(
                            evidence_dir=evidence, output=output)), 0)
                    report = json.loads(output.read_bytes())
                    self.assertFalse(report['artifactIntegrity'])
                    self.assertFalse(any(row['validated'] for row in report['artifacts']))

    def test_ci_summary_fails_closed_for_incomplete_binary_and_audit_evidence(self):
        cases = (
            ('binary integrity', {'binary_integrity': False}),
            ('missing audit files', {'missing_audits': True}),
            ('audit hash mismatch', {'audit_hash_mismatch': True}),
        )
        for name, options in cases:
            with self.subTest(case=name), tempfile.TemporaryDirectory() as temporary:
                _, summary, _, _ = self.run_ci_summary_fixture(Path(temporary), **options)
                self.assertEqual(summary['status'], 'UNVERIFIED')
                self.assertFalse(summary['releaseEligible'])
                self.assertIsNone(summary['score'])

    def test_ci_requires_matching_qualified_workflow_ref(self):
        for ref in ('', 'main', 'refs/heads/', 'refs/heads/other'):
            with self.subTest(ref=ref), tempfile.TemporaryDirectory() as temporary:
                _, summary, _, _ = self.run_ci_summary_fixture(Path(temporary), run_environment={'GITHUB_REF': ref})
                self.assertFalse(summary['provenanceIntegrity'])
                self.assertEqual((summary['status'], summary['evidencedGates']), ('UNVERIFIED', 0))
                self.assertFalse(summary['releaseEligible'])

    def test_ci_summary_rejects_unpinned_toolchains_and_failed_audit_exit_codes(self):
        cases = (
            ('old rustc', ('security', 'rustc_version', 'rustc 1.99.1'), 'UNVERIFIED', 'Unverified'),
            ('old cargo', ('security', 'cargo_version', 'cargo 1.99.1'), 'UNVERIFIED', 'Unverified'),
            ('cargo audit exit mismatch', ('security', 'cargo_audit_exit_code', '17'), 'FAILED', 'Fail'),
            ('malformed cargo state', ('security', 'cargo_audit_state', []), 'UNVERIFIED', 'Unverified'),
        )
        for name, (job, key, value), expected_status, expected_security in cases:
            with self.subTest(case=name), tempfile.TemporaryDirectory() as temporary:
                _, summary, _, _ = self.run_ci_summary_fixture(
                    Path(temporary), output_updates=((job, key, value),))
                self.assertEqual(summary['status'], expected_status)
                self.assertEqual(summary['categories'][2]['status'], expected_security)
                self.assertFalse(summary['releaseEligible'])

    def test_ci_summary_rejects_invalid_hash_matched_cargo_reports(self):
        cases = (
            b'', b'{', b'\xff', b'null', b'{}', b'{"error":"cargo audit produced no JSON output"}',
            b'{"error":"failed","vulnerabilities":{"found":false,"count":0,"list":[]}}',
            b'{"vulnerabilities":[]}', b'{"vulnerabilities":{"count":0,"list":[]}}',
            b'{"vulnerabilities":{"found":false,"list":[]}}',
            b'{"vulnerabilities":{"found":false,"count":0}}',
            b'{"vulnerabilities":{"found":0,"count":0,"list":[]}}',
            b'{"vulnerabilities":{"found":false,"count":false,"list":[]}}',
            b'{"vulnerabilities":{"found":false,"count":0.0,"list":[]}}',
            b'{"vulnerabilities":{"found":false,"count":0,"list":{}}}',
            b'{"vulnerabilities":{"found":false,"count":0,"list":[{}]}}',
            b'{"vulnerabilities":{"found":true,"count":0,"list":[]}}',
            b'{"vulnerabilities":{"found":false,"count":1,"list":[{}]}}',
            b'{"vulnerabilities":{"found":true,"count":1,"list":[null]}}',
            b'{"vulnerabilities":{"found":false,"count":1,"count":0,"list":[]}}',
            b'{"value":NaN,"vulnerabilities":{"found":false,"count":0,"list":[]}}',
        )
        for payload in cases:
            with self.subTest(report=payload), tempfile.TemporaryDirectory() as temporary:
                _, summary, output, _ = self.run_ci_summary_fixture(Path(temporary), cargo_report=payload)
                self.assertEqual(summary['status'], 'UNVERIFIED')
                self.assertFalse(summary['releaseEligible'])
                self.assertFalse(summary['auditProvenanceComplete'])
                self.assertIsNone(summary['score'])
                self.assertEqual(summary['cargoAuditEvidence'], 'unavailable')
                self.assertEqual(summary['audit']['cargoAudit']['status'], 'unavailable')
                self.assertEqual(summary['audit']['conclusion'], 'unavailable')
                self.assertEqual((output / 'audits/cargo-audit.json').read_bytes(), payload)
                errors = (output / 'audit-validation-errors.txt').read_text(encoding='utf-8').splitlines()
                self.assertEqual(errors, summary['auditEvidenceErrors'])
                self.assertIn('cargo-audit.json', errors[0])

    def test_ci_summary_uses_one_cargo_verdict_and_preserves_job_outputs(self):
        positive = b'{"vulnerabilities":{"found":true,"count":1,"list":[{"advisory":{}}]}}'
        for payload, state, code in ((positive, 'passed', '0'), (positive, 'failed', '1'),
                                     (CLEAN_CARGO_AUDIT, 'passed', '17'), (CLEAN_CARGO_AUDIT, 'failed', '0')):
            with self.subTest(state=state, code=code), tempfile.TemporaryDirectory() as temporary:
                _, summary, output, _ = self.run_ci_summary_fixture(Path(temporary), cargo_report=payload,
                    output_updates=(('security', 'cargo_audit_state', state), ('security', 'cargo_audit_exit_code', code)))
                self.assertEqual(summary['status'], 'FAILED')
                self.assertFalse(summary['releaseEligible'])
                self.assertTrue(summary['auditProvenanceComplete'])
                self.assertEqual(summary['categories'][2]['status'], 'Fail')
                self.assertEqual(summary['jobs']['security']['outputs']['cargo_audit_state'], state)
                self.assertEqual(summary['cargoAuditExitCode'], code)
                self.assertEqual(summary['cargoAuditEvidence'], 'failed')
                self.assertEqual(summary['audit']['cargoAuditEvidence'], 'failed')
                self.assertEqual(summary['audit']['cargoAudit']['status'], 'failed')
                self.assertEqual(summary['audit']['cargoAudit']['conclusion'], 'failure')
                self.assertEqual(summary['audit']['conclusion'], 'failure')
                self.assertIn('cargo-audit evidence: **failed**', (output / 'summary.md').read_text(encoding='utf-8'))

    def test_ci_summary_accepts_only_complete_pinned_version_reports(self):
        cases = (
            ('valid build suffix', 'rustc 1.100.1 (a' + 'b' * 40 + ' 2026-12-01)', 'Pass'),
            ('newline suffix injection', 'rustc 1.100.1\nforged', 'Unverified'),
            ('newline before version', 'rustc\n1.100.1', 'Unverified'),
            ('newline before build', 'rustc 1.100.1\r\n(build)', 'Unverified'),
            ('version prefix', 'rustc 1.100.10', 'Unverified'),
        )
        for name, value, expected_security in cases:
            with self.subTest(case=name), tempfile.TemporaryDirectory() as temporary:
                _, summary, _, _ = self.run_ci_summary_fixture(
                    Path(temporary), output_updates=(('security', 'rustc_version', value),))
                if expected_security == 'Pass':
                    self.assertEqual(summary['status'], 'VERIFIED')
                    self.assertTrue(summary['releaseEligible'])
                else:
                    self.assertEqual(summary['status'], 'UNVERIFIED')
                    self.assertFalse(summary['releaseEligible'])
                self.assertEqual(summary['categories'][2]['status'], expected_security)

    def test_binary_artifact_validator_is_reachable_through_existing_cli(self):
        with patch.object(ci, 'validate_binary_artifacts', return_value=0) as validate:
            self.assertEqual(ci.main(['validate-binary-artifacts', '--evidence-dir', 'binary-input',
                                      '--output', 'report/binary-validation.json']), 0)
        self.assertEqual(validate.call_count, 1)
        self.assertEqual(validate.call_args.args[0].evidence_dir, Path('binary-input'))
        self.assertEqual(validate.call_args.args[0].output, Path('report/binary-validation.json'))

    def test_binary_artifact_validation_accepts_complete_provenance_bound_inputs(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            evidence, environment = self.make_binary_evidence(root)
            output = root / 'quality-gate' / 'binary-validation.json'
            with patch.object(os, 'environ', dict(os.environ, **environment)), \
                    contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(ci.validate_binary_artifacts(argparse.Namespace(evidence_dir=evidence, output=output)), 0)
            result = json.loads(output.read_text(encoding='utf-8'))
            self.assertTrue(result['artifactIntegrity'])
            self.assertEqual(len(result['artifacts']), 5)
            self.assertTrue(all(row['validated'] for row in result['artifacts']))
            runtime = next(row for row in result['artifacts'] if row['variant'] == 'linux-embedded-aarch64')
            self.assertEqual(runtime['downloadedRuntimePackageSha256'], runtime['runtimePackageSha256'])
            self.assertEqual((output.parent / 'artifact-validation-errors.txt').read_text(), '')

    def test_missing_manifests_report_only_matching_over_budget_measurements(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            evidence, environment = self.make_binary_evidence(root)
            limits = {}
            for spec in ci.load('promote-release-candidate').expected_artifacts():
                if spec['Variant'] != 'minimal':
                    continue
                directory = evidence / spec['EvidenceName']
                (directory / 'artifact-manifest.json').unlink()
                (directory / spec['ArtifactFile']).unlink()
                fields = dict(variant='minimal', target=spec['Target'], profile=spec['Profile'],
                              profile_dir=spec['ProfileDir'], commit=environment['GITHUB_SHA'], run_id=123,
                              run_attempt=2, repository='owner/repo', workflow_ref=environment['GITHUB_WORKFLOW_REF'])
                (directory / 'toolchain.txt').write_text(''.join(f'{k}={v}\n' for k, v in fields.items()))
                limit = spec['MaxBytes']
                limits[spec['EvidenceName']] = limit
                metadata = f'size_bytes={limit + 1}\nmax_bytes={limit}\n'
                if spec['Platform'] == 'linux':
                    metadata = 'claw: ELF 64-bit\n' + metadata + 'ELF Header:\n'
                (directory / 'binary-metadata.txt').write_text(metadata)

            def validate(case, **overrides):
                output = root / case / 'binary-validation.json'
                with patch.dict(os.environ, {**environment, **overrides}), contextlib.redirect_stdout(io.StringIO()):
                    ci.validate_binary_artifacts(argparse.Namespace(evidence_dir=evidence, output=output))
                result = json.loads(output.read_bytes())
                self.assertFalse(result['artifactIntegrity'])
                self.assertEqual(len(result['artifacts']), 3)
                return [error for error in result['errors'] if 'reported size' in error]

            details = validate('valid')
            self.assertEqual(len(details), 2)
            for name, limit in limits.items():
                self.assertIn(f'{name} is missing artifact-manifest.json (reported size exceeds budget: '
                              f'actual={limit + 1} bytes, limit={limit} bytes, excess=1 B)', details)
            self.assertEqual(validate('stale', GITHUB_RUN_ATTEMPT='3'), [])
            linux = limits['binary-size-minimal']
            windows = limits['binary-size-windows-minimal']
            (evidence / 'binary-size-minimal' / 'binary-metadata.txt').write_text(
                f'size_bytes={linux + 1}\nsize_bytes={linux + 2}\nmax_bytes={linux}\n')
            (evidence / 'binary-size-windows-minimal' / 'binary-metadata.txt').write_text(
                f'size_bytes={windows + 1}\nmax_bytes=10\n')
            self.assertEqual(validate('ambiguous'), [])
            (evidence / 'binary-size-minimal' / 'binary-metadata.txt').write_text(
                f'size_bytes={linux}\nmax_bytes={linux}\n')
            (evidence / 'binary-size-windows-minimal' / 'binary-metadata.txt').write_bytes(b'\xff')
            self.assertEqual(validate('ineligible'), [])

    def test_binary_artifact_validation_rejects_missing_duplicate_and_mutated_inputs(self):
        mutations = {
            'artifact hash': lambda spec, manifest, artifact, directory: manifest.update(artifactSha256='0' * 64)
                if spec['EvidenceName'] == 'binary-size-pc-agent' else None,
            'artifact size': lambda spec, manifest, artifact, directory: manifest.update(sizeBytes=manifest['sizeBytes'] + 1)
                if spec['EvidenceName'] == 'binary-size-pc-agent' else None,
            'run binding': lambda spec, manifest, artifact, directory: manifest.update(runAttempt=9)
                if spec['EvidenceName'] == 'binary-size-pc-agent' else None,
            'run id binding': lambda spec, manifest, artifact, directory: manifest.update(runId=999)
                if spec['EvidenceName'] == 'binary-size-pc-agent' else None,
            'nested run type': lambda spec, manifest, artifact, directory: manifest['provenance'].update(runId=True)
                if spec['EvidenceName'] == 'binary-size-pc-agent' else None,
            'rustc pin': lambda spec, manifest, artifact, directory: manifest.update(rustcVersion='rustc 1.100.10'),
            'cargo pin': lambda spec, manifest, artifact, directory: manifest.update(cargoVersion='cargo 1.99.1'),
            'lock binding': lambda spec, manifest, artifact, directory: manifest['lockfiles'].update({'Cargo.lock': '0' * 64})
                if spec['EvidenceName'] == 'binary-size-pc-agent' else None,
            'architecture': lambda spec, manifest, artifact, directory: manifest.update(architecture='arm64')
                if spec['EvidenceName'] == 'binary-size-pc-agent' else None,
            'runtime package hash': lambda spec, manifest, artifact, directory: manifest.update(runtimePackageSha256='0' * 64)
                if spec['Variant'] == 'linux-embedded-aarch64' else None,
            'artifact over budget': lambda spec, manifest, artifact, directory: (
                artifact.write_bytes(b'x' * (spec['MaxBytes'] + 1)),
                manifest.update(artifactSha256=ci.digest(artifact), sizeBytes=artifact.stat().st_size))
                if spec['EvidenceName'] == 'binary-size-pc-agent' else None,
        }
        cases = [('missing manifest', {}, None), ('missing binary', {'missing_binary': True}, None),
                 ('duplicate manifest', {'duplicate': True}, None)]
        cases.extend((name, {}, mutation) for name, mutation in mutations.items())
        for name, options, mutation in cases:
            with self.subTest(case=name), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                evidence, environment = self.make_binary_evidence(
                    root, mutate=mutation, duplicate=options.get('duplicate', False))
                if name == 'missing manifest':
                    (evidence / 'binary-size-pc-agent' / 'artifact-manifest.json').unlink()
                if name == 'missing binary':
                    (evidence / 'binary-size-pc-agent' / 'claw-pc-agent').unlink()
                output = root / 'quality-gate' / 'binary-validation.json'
                with patch.object(os, 'environ', dict(os.environ, **environment)), \
                        contextlib.redirect_stdout(io.StringIO()):
                    self.assertEqual(ci.validate_binary_artifacts(argparse.Namespace(evidence_dir=evidence, output=output)), 0)
                result = json.loads(output.read_text(encoding='utf-8'))
                self.assertFalse(result['artifactIntegrity'])
                self.assertTrue(result['errors'])
                self.assertTrue((output.parent / 'artifact-validation-errors.txt').is_file())

    def test_binary_artifact_validation_rejects_runtime_archive_layout_and_host_mismatch(self):
        for case, layout in (('missing member', 'missing-gateway'), ('missing symlink', 'missing-symlink')):
            with self.subTest(case=case), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)

                def refresh_package_hash(spec, manifest, _artifact, directory):
                    if spec['Variant'] == 'linux-embedded-aarch64':
                        package = directory / manifest['runtimePackageFile']
                        self.write_runtime_package(package, b'not-the-host', layout=layout)
                        manifest['runtimePackageSha256'] = ci.digest(package)
                        manifest['runtimePackageSizeBytes'] = package.stat().st_size

                evidence, environment = self.make_binary_evidence(root, mutate=refresh_package_hash)
                output = root / 'quality-gate' / 'binary-validation.json'
                with patch.object(os, 'environ', dict(os.environ, **environment)), \
                        contextlib.redirect_stdout(io.StringIO()):
                    self.assertEqual(ci.validate_binary_artifacts(argparse.Namespace(evidence_dir=evidence, output=output)), 0)
                result = json.loads(output.read_text(encoding='utf-8'))
                self.assertFalse(result['artifactIntegrity'])
                self.assertTrue(any('runtime package contents are invalid' in error for error in result['errors']))

    def test_binary_artifact_validation_records_malformed_runtime_archive_without_aborting_summary(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)

            def corrupt_archive(spec, manifest, _artifact, directory):
                if spec['Variant'] == 'linux-embedded-aarch64':
                    package = directory / manifest['runtimePackageFile']
                    package.write_bytes(b'not a gzip tar archive')
                    manifest['runtimePackageSha256'] = ci.digest(package)
                    manifest['runtimePackageSizeBytes'] = package.stat().st_size

            evidence, environment = self.make_binary_evidence(root, mutate=corrupt_archive)
            output = root / 'quality-gate' / 'binary-validation.json'
            with patch.object(os, 'environ', dict(os.environ, **environment)), \
                    contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(ci.validate_binary_artifacts(argparse.Namespace(evidence_dir=evidence, output=output)), 0)
            result = json.loads(output.read_text(encoding='utf-8'))
            self.assertFalse(result['artifactIntegrity'])
            self.assertTrue(any('runtime package contents are invalid' in error for error in result['errors']))

    def test_rc_commands_preserve_validate_only_and_assembly_arguments(self):
        with tempfile.TemporaryDirectory() as temporary:
            env = {'RUNNER_TEMP': temporary, 'QUALITY_RUN_ID': '123', 'EXPECTED_COMMIT': 'a' * 40,
                   'RC_QUALITY_RUN_PROVENANCE': 'provenance.json', 'RC_SBOM_TOOL_VERSIONS': 'tools.json'}
            with patch.object(os, 'environ', dict(os.environ, **env)), patch.object(ci.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0)) as run, \
                    patch.object(ci, 'append_actions') as output:
                self.assertEqual(ci.rc_validate(), 0)
                self.assertIn('--validate-only', run.call_args[0][0])
                self.assertEqual(ci.rc_validate(assemble=True), 0)
                self.assertNotIn('--validate-only', run.call_args[0][0])
                self.assertEqual(output.call_args[0][0], 'GITHUB_ENV')

    def test_sbom_preparation_keeps_pins_cli_hashes_and_runner_environment(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            environment = {'CARGO_HOME': str(directory / 'cargo'), 'RUNNER_TEMP': str(directory)}
            versions = ['cargo-cyclonedx 0.5.9', 'cargo-about 0.9.1']
            with patch.object(os, 'environ', dict(os.environ, **environment)), patch.object(ci, 'checked', side_effect=versions) as checked, \
                    patch.object(ci, 'install') as installed, \
                    patch.object(ci, '_tool_record', side_effect=lambda name: {'command': name, 'path': name, 'sha256': 'a' * 64}), \
                    patch.object(ci, 'append_actions') as actions:
                self.assertEqual(ci.rc_prepare_tools(), 0)
            record = json.loads((directory / 'rc-sbom-tool-versions.json').read_text(encoding='utf-8'))
            self.assertEqual(record['cargoCyclonedx'], 'cargo-cyclonedx 0.5.9')
            self.assertEqual(set(record['binaries']), {'cargo', 'cargoCyclonedx', 'cargoAbout'})
            self.assertIn(['cargo', 'install', '--locked', '--version', '0.5.9', 'cargo-cyclonedx'],
                          [call.args[0] for call in installed.call_args_list])
            self.assertNotIn('NPM_CONFIG_CACHE', actions.call_args[0][1])

    def test_sbom_preparation_rejects_prefix_version_before_tool_receipt(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            environment = {'CARGO_HOME': str(directory / 'cargo'), 'RUNNER_TEMP': str(directory)}
            versions = ['cargo-cyclonedx 0.5.90', 'cargo-about 0.9.1']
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
            self.assertIn('python-version: "3.15.3"', text)
        jobs = re.findall(r'^  ([\w-]+):$', quality.split('\njobs:\n', 1)[1], re.M)
        self.assertEqual(jobs, ['gateway-and-embodied', 'fmt', 'clippy', 'rustdoc', 'repository-hygiene',
            'governance', 'test', 'recovery-contracts', 'formal-models', 'hardware-contracts', 'binary-size',
            'windows-binary-size', 'gui', 'security', 'evidence-summary'])
        needs = quality.split('\n  evidence-summary:\n', 1)[1].split('\n    needs:\n', 1)[1].split('\n    runs-on:', 1)[0]
        self.assertCountEqual(re.findall(r'^      - ([\w-]+)$', needs, re.M),
                              ci.load('promote-release-candidate').CI_REQUIRED_JOBS)
        budgets = []
        for row in quality.split('\n          - variant: ')[1:]:
            variant, _, fields = row.partition('\n')
            values = dict(re.findall(r'^            (target|profile|max_bytes): (\S+)$',
                                     fields.split('\n    env:', 1)[0], re.M))
            budgets.append((variant, values['target'], values['profile'], int(values['max_bytes'])))
        self.assertCountEqual(budgets, [
            (spec['Variant'], spec['Target'], spec['Profile'], spec['MaxBytes'])
            for spec in ci.load('promote-release-candidate').expected_artifacts()])
        for marker in ('profile: linux-embedded', 'variant: linux-embedded-aarch64', 'profile: minimal',
                       'variant: pc-agent', 'variant: minimal',
                       'name: cargo-audit-evidence', 'name: quality-gate-evidence', 'name: binary-size-windows-${{ matrix.variant }}'):
            self.assertIn(marker, quality)
        verifier = (ROOT / 'scripts/rc-provenance.mts').read_text(encoding='utf-8')
        for marker in ('"gh", ["api", "--method", "GET"', '/runs/${runId}', '/workflows/${run.workflow_id}',
                       'run.head_sha', 'run.run_attempt', 'run.conclusion', 'RC_QUALITY_RUN_PROVENANCE'):
            self.assertIn(marker, verifier)
        self.assertNotIn('actions/github-script', release)
        self.assertEqual(release.count('GH_TOKEN:'), 1)
        self.assertEqual(release.count('persist-credentials: false'), 2)
        verify = release.index('GH_TOKEN: ${{ github.token }}\n        run: node scripts/rc-provenance.mts')
        self.assertLess(release.index('ref: refs/heads/${{ github.event.repository.default_branch }}'), verify)
        self.assertLess(verify, release.index('ref: ${{ github.sha }}'))
        self.assertLess(verify, release.index('uses: actions/download-artifact'))
        for marker in ('node-version: "24"', 'if: steps.verifier.outputs.commit != github.sha',
                       'rc-validate', 'rc-prepare-tools', 'rc-resolve-target', 'rc-assemble',
                       'rc-clean-staging', 'pattern: binary-size-*', 'retention-days: 14', 'actions: read',
                       'required: true', 'cancel-in-progress: false'):
            self.assertIn(marker, release)
        fetch = release.index('run: cargo fetch --locked')
        self.assertLess(release.index('run: python -B scripts/quality-ci.py rc-validate'), fetch)
        self.assertLess(fetch, release.index('run: python -B scripts/quality-ci.py rc-assemble'))

    def test_deploy_script_contracts_are_manual_and_outside_mainline_required_jobs(self):
        quality = (ROOT / '.github/workflows/quality.yml').read_text(encoding='utf-8')
        deploy = (ROOT / '.github/workflows/deploy-contracts.yml').read_text(encoding='utf-8')
        catalog = (ROOT / 'scripts/quality-gates.json').read_text(encoding='utf-8')
        self.assertNotIn('deploy-script-contracts', quality)
        self.assertNotIn('Deploy script contracts', quality)
        self.assertNotIn('shared with CI hardware-contracts job', catalog)
        self.assertIn('shared with manual deployment workflow', catalog)
        self.assertRegex(deploy, r'(?m)^  workflow_dispatch:\s*$')
        self.assertIn('deploy-script-contracts:', deploy)
        self.assertIn('${{ runner.os }}-rust-${{ env.RUST_TOOLCHAIN }}-hardware-${{ hashFiles(\'**/Cargo.lock\') }}', deploy)
        self.assertIn('path: .tmp/quality/**', deploy)
        self.assertIn('if: always()', deploy)
        self.assertIn('retention-days: 14', deploy)
        self.assertIn('cargo build --locked -p claw --bin claw', deploy)
        self.assertIn('python3 -B scripts/quality-native-gates.py --gate deploy-script-contracts', deploy)
        self.assertNotRegex(deploy, r'(?m)^  (push|pull_request|schedule):')

    def test_mainline_regressions_have_frozen_git_history_in_ci(self):
        quality = (ROOT / '.github/workflows/quality.yml').read_text(encoding='utf-8')
        embodied = quality.split('\n  gateway-and-embodied:\n', 1)[1].split('\n  fmt:\n', 1)[0]
        self.assertRegex(embodied, r'(?m)^      - uses: actions/checkout@v4\n'
                         r'        with:\n(?:          #[^\n]*\n)*          fetch-depth: 0$')
        self.assertIn('python -B -m unittest discover -s tools/embodied/tests', embodied)
        wrapper = (ROOT / 'tools/embodied/tests/test_mainline_automation.py').read_text(encoding='utf-8')
        self.assertIn('loader.discover(directory, pattern="test_mainline_*.py"', wrapper)

    def test_pc_matrix_proves_the_catalog_native_gui_target_on_both_platforms(self):
        quality = (ROOT / '.github/workflows/quality.yml').read_text(encoding='utf-8')
        matrix = quality.split('\n  test:\n', 1)[1].split('\n  recovery-contracts:\n', 1)[0]
        self.assertCountEqual(re.findall(r'- os: (\S+)\n +profile: pc-agent\n', matrix),
                              ['ubuntu-latest', 'windows-latest'])
        self.assertIn("- uses: actions/setup-python@v6\n        if: matrix.profile == 'pc-agent'", matrix)
        commands = re.findall(r"        if: matrix.profile == 'pc-agent'\n        run: >-\n"
                              r"          python -B scripts/quality-ci.py (test --format Cargo [^\n]+)", matrix)
        self.assertEqual(len(commands), 1)
        catalog = json.loads((ROOT / 'scripts/quality-gates.json').read_text(encoding='utf-8'))
        gate = next(step for step in catalog['steps'] if step.get('name') == 'gui-native-entrypoint')
        with patch.object(ci, 'test_command', return_value=1) as run:
            self.assertEqual(ci.main(shlex.split(commands[0])), 1)
            run.assert_called_once_with(gate['command'], gate['testFramework'],
                                        'unittests src/native/mod.rs', 'claw_gpui', [], None)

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
        ssh_command = ('python -B scripts/quality-ci.py test --format Unittest -- '
                       'python -B deploy/radxa-zero3w/tests/test_password_ssh.py')
        for job, step, selected in ((linux, 'Test Python embodied tools', ssh_command),
                                    (windows, 'Test Python framework on Windows',
                                     ssh_command + ' PasswordSshTests.test_config')):
            with self.subTest(step=step):
                block = job.split('      - name: ' + step + '\n', 1)[1].split('\n      - ', 1)[0]
                self.assertIn('run: >-\n          ' + command + '\n          && ' + selected + '\n', block)
                self.assertNotIn('continue-on-error', block)
                self.assertNotIn('||', block)
        self.assertTrue((ROOT / 'tools/embodied/tests/test_promote_release_candidate.py').is_file())


if __name__ == '__main__':
    unittest.main()
