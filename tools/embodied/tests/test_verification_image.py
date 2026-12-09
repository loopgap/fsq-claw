"""Image-gate regressions run in the existing cross-platform unittest discovery."""
import contextlib
import copy
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[3]
SPEC = importlib.util.spec_from_file_location('verification_image', ROOT / 'scripts/verification-image.py')
gate = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(gate)
QUALITY_SPEC = importlib.util.spec_from_file_location('image_test_quality_check', ROOT / 'scripts/quality-check.py')
quality = importlib.util.module_from_spec(QUALITY_SPEC)
QUALITY_SPEC.loader.exec_module(quality)


class VerificationImageTests(unittest.TestCase):
    def setUp(self):
        clean_environment = {key: value for key, value in os.environ.items() if not key.startswith('CLAW_VERIFY')}
        self.environment = mock.patch.object(os, 'environ', clean_environment)
        self.environment.start()
        self.addCleanup(self.environment.stop)
        self.directory = tempfile.TemporaryDirectory(prefix='image gate ', dir=ROOT / '.tmp')
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        for name in ('docker/verify.Dockerfile', '.github/workflows/quality.yml',
                     'scripts/verification-image.py', 'scripts/quality-container.py'):
            target = self.root / name
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes((ROOT / name).read_bytes())
        self.tag, self.pin = gate.image_contract(self.root)
        repository, tag = self.tag.rsplit(':', 1)
        self.row = dict(Repository=repository, Tag=tag, ID=self.pin)

    def edit(self, name, transform):
        path = self.root / name
        path.write_text(transform(path.read_text(encoding='utf-8')), encoding='utf-8')

    def test_existing_tag_and_pin_have_one_owner(self):
        self.assertEqual(gate.image_contract(ROOT), (self.tag, self.pin))
        self.edit('docker/verify.Dockerfile', lambda text: text + f'\n# IMAGE-REF: {self.tag}\n')
        with self.assertRaisesRegex(ValueError, 'one registered'):
            gate.image_contract(self.root)

    def test_image_recipe_and_capability_contract_do_not_require_powershell(self):
        self.assertNotIn('pwsh', gate.CAPABILITY_PROBE)
        self.assertNotIn('powershell', (ROOT / 'docker/verify.Dockerfile').read_text(encoding='utf-8').lower())
        self.assertIn('/opt/fsq-mujoco4/venv/bin/python -c', gate.CAPABILITY_PROBE)

    def test_duplicate_or_missing_pin_is_rejected(self):
        for replacement in ('', f'# IMAGE-ID-PIN: {self.pin}\n# IMAGE-ID-PIN: {self.pin}'):
            with self.subTest(replacement=replacement):
                source = (ROOT / 'docker/verify.Dockerfile').read_text(encoding='utf-8')
                lines = [line for line in source.splitlines() if 'IMAGE-ID-PIN:' not in line]
                (self.root / 'docker/verify.Dockerfile').write_text('\n'.join(lines) + '\n' + replacement,
                                                                  encoding='utf-8')
                with self.assertRaisesRegex(ValueError, 'one Dockerfile'):
                    gate.image_contract(self.root)

    def test_from_and_copy_cannot_depend_on_retired_local_images(self):
        for line in ('FROM fsq-claw-old:tag AS old', ' COPY --from=fsq-claw-old:tag /bin/tool /bin/tool'):
            with self.subTest(line=line):
                source = (ROOT / 'docker/verify.Dockerfile').read_text(encoding='utf-8')
                (self.root / 'docker/verify.Dockerfile').write_text(source + '\n' + line, encoding='utf-8')
                with self.assertRaisesRegex(ValueError, 'self-contained'):
                    gate.image_contract(self.root)

    def test_missing_build_selfcheck_and_duplicate_recipe_are_rejected(self):
        self.edit('docker/verify.Dockerfile', lambda text: text.replace(
            'RUN python /opt/fsq-mujoco4/test_mujoco4.py', 'RUN true'))
        with self.assertRaisesRegex(ValueError, 'self-check'):
            gate.image_contract(self.root)
        (self.root / 'docker/verify.Dockerfile').write_bytes((ROOT / 'docker/verify.Dockerfile').read_bytes())
        target = self.root / 'integrations/microduck/embedded-builder.Dockerfile'
        target.parent.mkdir(parents=True)
        target.write_text('FROM retired', encoding='utf-8')
        with self.assertRaisesRegex(ValueError, 'redundant Dockerfile'):
            gate.image_contract(self.root)

    def test_ci_cannot_keep_a_second_recipe(self):
        self.edit('.github/workflows/quality.yml', lambda text: text + '\n# embedded-builder.Dockerfile\n')
        with self.assertRaisesRegex(ValueError, 'CI must use'):
            gate.image_contract(self.root)

    def test_inventory_accepts_only_the_single_full_canonical_identity(self):
        gate.single_image_inventory(json.dumps(self.row), self.tag, self.pin)
        invalid = ['', '{}', 'not-json', '[]', json.dumps(self.row) + '\n' + json.dumps(self.row)]
        for field, value in (('Repository', 'unrelated'), ('Tag', 'candidate'), ('ID', self.pin[7:19])):
            invalid.append(json.dumps(dict(self.row, **{field: value})))
        for value in invalid:
            with self.subTest(value=value), self.assertRaises(ValueError):
                gate.single_image_inventory(value, self.tag, self.pin)

    def test_both_aliases_and_distinct_old_images_block_official_acceptance(self):
        for old_id in (self.pin, 'sha256:' + 'a' * 64):
            with self.subTest(old_id=old_id):
                old = dict(self.row, Tag='retired', ID=old_id)
                with self.assertRaisesRegex(ValueError, 'keep only'):
                    gate.single_image_inventory(json.dumps(self.row) + '\n' + json.dumps(old), self.tag, self.pin)

    def test_legacy_project_repositories_and_external_aliases_are_rejected(self):
        for repository, image_id in (
                ('fsq-claw-builder', 'sha256:' + 'a' * 64),
                ('fsq-claw-stage3', 'sha256:' + 'a' * 64),
                ('fsq-microduck-builder', 'sha256:' + 'a' * 64),
                ('registry.example/team/fsq-claw-builder', 'sha256:' + 'a' * 64),
                ('another-name', self.pin)):
            with self.subTest(repository=repository):
                old = dict(self.row, Repository=repository, Tag='retired', ID=image_id)
                with self.assertRaisesRegex(ValueError, 'keep only'):
                    gate.single_image_inventory(json.dumps(self.row) + '\n' + json.dumps(old), self.tag, self.pin)

    def test_unrelated_images_do_not_affect_project_retirement(self):
        unrelated = [dict(Repository=name, Tag='unrelated', ID='sha256:' + 'c' * 64)
                     for name in ('node', 'deepseek-pp', '<none>')]
        gate.single_image_inventory('\n'.join(json.dumps(row) for row in [*unrelated, self.row]),
                                    self.tag, self.pin)

    def test_malformed_inventory_rows_cannot_be_filtered_away(self):
        for invalid in ([], None, {}, {'Repository': 'node', 'Tag': 'latest', 'ID': None}):
            with self.subTest(invalid=invalid), self.assertRaisesRegex(ValueError, 'invalid Docker inventory'):
                gate.single_image_inventory(json.dumps(self.row) + '\n' + json.dumps(invalid), self.tag, self.pin)

    def execute(self, argv=(), results=None):
        defaults = [subprocess.CompletedProcess([], 0, '', ''),
                    subprocess.CompletedProcess([], 0, self.pin + '\n', ''),
                    subprocess.CompletedProcess([], 0, json.dumps(self.row) + '\n', ''),
                    subprocess.CompletedProcess([], 0, 'capabilities', '')]
        with mock.patch.object(gate, 'ROOT', self.root), \
                mock.patch.object(gate.shutil, 'which', return_value='path with spaces/docker') as which, \
                mock.patch.object(gate.subprocess, 'run', side_effect=results or defaults) as run, \
                contextlib.redirect_stdout(io.StringIO()) as output:
            code = gate.main(list(argv))
        return code, output.getvalue(), run.call_args_list, which.call_count

    def test_official_gate_uses_one_offline_container_and_never_mutates_images(self):
        code, output, calls, _ = self.execute()
        self.assertEqual(code, 0, output)
        arguments = [call.args[0] for call in calls]
        self.assertEqual(arguments[-1], ['path with spaces/docker', 'run', '--rm', '--network', 'none',
                         '--entrypoint', 'sh', self.pin, '-c', gate.CAPABILITY_PROBE])
        self.assertEqual(sum(argv[1] == 'run' for argv in arguments), 1)
        self.assertEqual([argv[1:3] for argv in arguments[:-1]], [['version'], ['image', 'inspect'], ['image', 'ls']])
        self.assertEqual(arguments[2][3:], ['--all', '--no-trunc', '--format', '{{json .}}'])
        for call in calls:
            self.assertEqual(call.kwargs, dict(capture_output=True, encoding='utf-8', check=False))

    def test_extra_tag_stops_before_capability_container(self):
        rows = json.dumps(self.row) + '\n' + json.dumps(dict(self.row, Tag='candidate'))
        results = [subprocess.CompletedProcess([], 0, '', ''),
                   subprocess.CompletedProcess([], 0, self.pin, ''),
                   subprocess.CompletedProcess([], 0, rows, '')]
        code, output, calls, _ = self.execute(results=results)
        self.assertEqual(code, 1)
        self.assertIn('keep only', output)
        self.assertEqual(len(calls), 3)

    def test_explicit_candidate_checks_capabilities_without_claiming_retirement(self):
        results = [subprocess.CompletedProcess([], 0, '', ''),
                   subprocess.CompletedProcess([], 0, 'sha256:' + 'b' * 64, ''),
                   subprocess.CompletedProcess([], 0, '', '')]
        code, output, calls, _ = self.execute(('--candidate', '--image', 'fsq-claw-verify:candidate'), results)
        self.assertEqual(code, 0, output)
        self.assertIn('candidate image', output)
        self.assertNotIn('single official', output)
        self.assertEqual(len(calls), 3)

    def test_reference_misuse_fails_before_docker(self):
        for argv in (('--candidate', '--image', self.tag), ('--candidate',), ('--image', 'other'), ('--image', ' ')):
            with self.subTest(argv=argv):
                code, _, calls, which_calls = self.execute(argv)
                self.assertEqual((code, len(calls), which_calls), (1, 0, 0))

    def test_missing_docker_and_unavailable_daemon_are_not_run(self):
        with mock.patch.object(gate.shutil, 'which', return_value=None), contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(gate.check(self.root), 2)
        for response in (OSError('pipe unavailable'), subprocess.CompletedProcess([], 1, '', 'denied')):
            code, output, calls, _ = self.execute(results=[response])
            self.assertEqual(code, 2)
            self.assertIn('[NotRun]', output)
            self.assertEqual(len(calls), 1)

    def test_command_errors_and_malformed_ids_never_pass(self):
        success = [subprocess.CompletedProcess([], 0, '', ''),
                   subprocess.CompletedProcess([], 0, self.pin, ''),
                   subprocess.CompletedProcess([], 0, json.dumps(self.row), ''),
                   subprocess.CompletedProcess([], 0, '', '')]
        for index in (1, 2, 3):
            with self.subTest(index=index):
                results = copy.deepcopy(success)
                results[index] = subprocess.CompletedProcess([], 9, '', '故障 ✓')
                code, output, _, _ = self.execute(results=results)
                self.assertEqual(code, 1)
                self.assertIn('故障 ✓', output)
        for inspected in ('', self.pin[7:19], 'sha256:' + 'f' * 64):
            results = [success[0], subprocess.CompletedProcess([], 0, inspected, '')]
            self.assertEqual(self.execute(results=results)[0], 1)

    def image_proof(self):
        path = self.root / 'proof.json'
        proof = dict(schema=1, runToken='a' * 32, image=self.tag, imageId=self.pin,
                     inventory=json.dumps(self.row), sourceHashes=gate.source_hashes(self.root))
        raw = json.dumps(proof).encode('utf-8')
        path.write_bytes(raw)
        environment = dict(CLAW_VERIFY='1', CLAW_VERIFY_IMAGE=self.tag,
                           CLAW_VERIFY_IMAGE_PROOF=str(path),
                           CLAW_VERIFY_IMAGE_PROOF_SHA256=hashlib.sha256(raw).hexdigest(),
                           CLAW_VERIFY_RUN_TOKEN='a' * 32)
        return path, proof, environment

    def test_container_proof_runs_current_capabilities_without_docker(self):
        path, _, environment = self.image_proof()
        with mock.patch.object(gate, 'IMAGE_PROOF_PATH', str(path)), \
             mock.patch.object(os, 'environ', environment), \
             mock.patch.object(gate.shutil, 'which') as docker, \
             mock.patch.object(gate.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0, '', '')) as run:
            self.assertEqual(gate.check(self.root), 0)
        docker.assert_not_called()
        run.assert_called_once_with(['sh', '-c', gate.CAPABILITY_PROBE],
                                    capture_output=True, text=True, check=False)

    def test_container_absent_proof_is_notrun_and_partial_is_failure(self):
        with mock.patch.object(os, 'environ', {'CLAW_VERIFY': '1', 'CLAW_VERIFY_IMAGE': self.tag}), \
             mock.patch.object(gate.subprocess, 'run') as run:
            self.assertEqual(gate.check(self.root), 2)
        run.assert_not_called()
        for field in ('CLAW_VERIFY_IMAGE_PROOF', 'CLAW_VERIFY_IMAGE_PROOF_SHA256', 'CLAW_VERIFY_RUN_TOKEN'):
            with self.subTest(field=field), mock.patch.object(os, 'environ',
                    {'CLAW_VERIFY': '1', 'CLAW_VERIFY_IMAGE': self.tag, field: 'present'}):
                with self.assertRaisesRegex(ValueError, 'incomplete'):
                    gate.check(self.root)

    def test_proof_tampering_is_rejected_before_capability_probe(self):
        mutations = (
            lambda proof: proof.update(schema=True),
            lambda proof: proof.update(runToken='b' * 32),
            lambda proof: proof.update(image='fsq-claw-verify:other'),
            lambda proof: proof.update(imageId='sha256:' + 'b' * 64),
            lambda proof: proof.update(imageId=None),
            lambda proof: proof.update(inventory=json.dumps(dict(self.row, Tag='other'))),
            lambda proof: proof.update(inventory=[]),
            lambda proof: proof.update(sourceHashes={}),
        )
        for mutation in mutations:
            path, proof, environment = self.image_proof()
            mutation(proof)
            raw = json.dumps(proof).encode('utf-8')
            path.write_bytes(raw)
            environment['CLAW_VERIFY_IMAGE_PROOF_SHA256'] = hashlib.sha256(raw).hexdigest()
            with self.subTest(proof=proof), mock.patch.object(gate, 'IMAGE_PROOF_PATH', str(path)), \
                 mock.patch.object(gate.subprocess, 'run') as run, self.assertRaises(ValueError):
                gate.verify_image_proof(self.root, environment)
            run.assert_not_called()

    def test_proof_wrong_path_digest_size_and_source_drift_fail(self):
        for invalid in ('path', 'hash', 'size', 'source'):
            path, _, environment = self.image_proof()
            if invalid == 'path':
                environment['CLAW_VERIFY_IMAGE_PROOF'] = str(self.root / 'other.json')
            elif invalid == 'hash':
                environment['CLAW_VERIFY_IMAGE_PROOF_SHA256'] = 'f' * 64
            elif invalid == 'size':
                path.write_bytes(b'x' * 65537)
            else:
                self.edit('scripts/quality-container.py', lambda source: source + '\n# changed\n')
            with self.subTest(invalid=invalid), mock.patch.object(gate, 'IMAGE_PROOF_PATH', str(path)), \
                 mock.patch.object(gate.subprocess, 'run') as run, self.assertRaises(ValueError):
                gate.verify_image_proof(self.root, environment)
            run.assert_not_called()

    def test_valid_proof_never_masks_capability_failure(self):
        path, _, environment = self.image_proof()
        with mock.patch.object(gate, 'IMAGE_PROOF_PATH', str(path)), \
             mock.patch.object(gate.subprocess, 'run', return_value=subprocess.CompletedProcess([], 9, '', 'failed')), \
             self.assertRaisesRegex(ValueError, 'capability probe failed'):
            gate.verify_image_proof(self.root, environment)

    def test_proof_requires_plain_file(self):
        path, _, environment = self.image_proof()
        target = self.root / 'actual.json'
        path.rename(target)
        try:
            path.symlink_to(target)
        except (OSError, NotImplementedError):
            self.skipTest('symlink creation unavailable')
        with mock.patch.object(gate, 'IMAGE_PROOF_PATH', str(path)), \
             mock.patch.object(gate.subprocess, 'run') as run, \
             self.assertRaisesRegex(ValueError, 'regular file'):
            gate.verify_image_proof(self.root, environment)
        run.assert_not_called()

    def gui_audit_proof(self):
        temporary = self.root / '.tmp'
        temporary.mkdir()
        (self.root / '.gitignore').write_text('.tmp/\n', encoding='utf-8')
        for arguments in (('init', '--quiet'), ('add', '.'),
                          ('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                           'commit', '--quiet', '-m', 'fixture')):
            subprocess.run(['git', *arguments], cwd=self.root, check=True, capture_output=True)
        path, proof, environment = self.image_proof()
        path.unlink()
        path = temporary / 'proof.json'
        environment['CLAW_VERIFY_IMAGE_PROOF'] = str(path)
        paths = {name: str(temporary / (name + '.json')) for name in ('full', 'production')}
        for name, filename in paths.items():
            Path(filename).write_bytes((name + '\noriginal npm output\n').encode('utf-8'))
        proof['guiAudits'] = dict(
            sourceSnapshotContentSha256=quality.source_snapshot_digest(quality.source_snapshot(self.root)),
            reports={name: dict(processExitCode=0, sha256=hashlib.sha256(Path(filename).read_bytes()).hexdigest())
                     for name, filename in paths.items()})
        self.publish_proof(path, proof, environment)
        return path, proof, environment, paths

    @staticmethod
    def publish_proof(path, proof, environment):
        raw = json.dumps(proof).encode('utf-8')
        path.write_bytes(raw)
        environment['CLAW_VERIFY_IMAGE_PROOF_SHA256'] = hashlib.sha256(raw).hexdigest()

    def read_audit(self, path, environment, paths, production=False):
        with mock.patch.object(gate, 'IMAGE_PROOF_PATH', str(path)), \
             mock.patch.object(gate, 'GUI_AUDIT_PATHS', paths):
            return gate.read_gui_audit(production, self.root, environment)

    def test_image_proof_reader_retains_identity_checks_without_capability_execution(self):
        path, proof, environment = self.image_proof()
        with mock.patch.object(gate, 'IMAGE_PROOF_PATH', str(path)), \
             mock.patch.object(gate.subprocess, 'run') as run:
            self.assertEqual(gate.read_image_proof(self.root, environment), proof)
        run.assert_not_called()

    def test_gui_audit_absent_is_none_and_partial_image_identity_fails(self):
        self.assertIsNone(gate.read_gui_audit(root=self.root, environ={}))
        path, _, environment = self.image_proof()
        self.assertIsNone(self.read_audit(path, environment, {}))
        with self.assertRaisesRegex(ValueError, 'incomplete'):
            gate.read_gui_audit(root=self.root, environ={'CLAW_VERIFY_RUN_TOKEN': 'a' * 32})

    def test_gui_audit_reads_both_fixed_raw_reports_and_preserves_original_exit(self):
        path, proof, environment, paths = self.gui_audit_proof()
        for code in (0, 1, 2):
            for production in (False, True):
                name = 'production' if production else 'full'
                proof['guiAudits']['reports'][name]['processExitCode'] = code
                self.publish_proof(path, proof, environment)
                with self.subTest(code=code, production=production):
                    self.assertEqual(self.read_audit(path, environment, paths, production),
                                     (code, Path(paths[name]).read_text(encoding='utf-8')))

    def test_gui_audit_metadata_requires_both_exact_descriptors(self):
        path, proof, environment, paths = self.gui_audit_proof()
        original = copy.deepcopy(proof)
        mutations = (
            lambda item: item.update(guiAudits=None),
            lambda item: item['guiAudits'].update(extra=True),
            lambda item: item['guiAudits'].update(sourceSnapshotContentSha256=None),
            lambda item: item['guiAudits'].update(reports={}),
            lambda item: item['guiAudits']['reports'].update(production=None),
            lambda item: item['guiAudits']['reports']['production'].update(extra=True),
            lambda item: item['guiAudits']['reports']['production'].update(processExitCode=True),
            lambda item: item['guiAudits']['reports']['production'].update(processExitCode=-1),
            lambda item: item['guiAudits']['reports']['production'].update(sha256=None),
        )
        for mutation in mutations:
            candidate = copy.deepcopy(original)
            mutation(candidate)
            self.publish_proof(path, candidate, environment)
            with self.subTest(proof=candidate), self.assertRaises(ValueError):
                self.read_audit(path, environment, paths)

    def test_gui_audit_token_and_actual_source_drift_fail(self):
        path, proof, environment, paths = self.gui_audit_proof()
        bad_environment = dict(environment, CLAW_VERIFY_RUN_TOKEN='b' * 32)
        with self.assertRaisesRegex(ValueError, 'run token'):
            self.read_audit(path, bad_environment, paths)
        (self.root / 'new-source.rs').write_text('fn changed() {}\n', encoding='utf-8')
        with self.assertRaisesRegex(ValueError, 'source snapshot'):
            self.read_audit(path, environment, paths)

    def test_gui_audit_raw_hash_empty_size_and_utf8_fail(self):
        path, proof, environment, paths = self.gui_audit_proof()
        raw_path = Path(paths['full'])
        for kind, raw in (('hash', b'tampered'), ('empty', b''),
                          ('large', b'x' * (4 * 1024 * 1024 + 1)), ('utf8', b'\xff')):
            raw_path.write_bytes(raw)
            if kind != 'hash':
                proof['guiAudits']['reports']['full']['sha256'] = hashlib.sha256(raw).hexdigest()
                self.publish_proof(path, proof, environment)
            with self.subTest(kind=kind), self.assertRaises(ValueError):
                self.read_audit(path, environment, paths)
        raw_path.write_bytes(b' ' * (4 * 1024 * 1024))
        proof['guiAudits']['reports']['full']['sha256'] = hashlib.sha256(raw_path.read_bytes()).hexdigest()
        self.publish_proof(path, proof, environment)
        self.assertEqual(len(self.read_audit(path, environment, paths)[1]), 4 * 1024 * 1024)

    def test_gui_audit_missing_or_linked_fixed_report_fails(self):
        path, _, environment, paths = self.gui_audit_proof()
        raw_path = Path(paths['full'])
        target = raw_path.with_suffix('.actual')
        raw_path.rename(target)
        with self.assertRaises(FileNotFoundError):
            self.read_audit(path, environment, paths)
        try:
            raw_path.symlink_to(target)
        except (OSError, NotImplementedError):
            self.skipTest('symlink creation unavailable')
        with self.assertRaisesRegex(ValueError, 'regular file'):
            self.read_audit(path, environment, paths)


if __name__ == '__main__':
    unittest.main()
