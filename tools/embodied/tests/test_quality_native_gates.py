"""Regression checks for native quality-gate adapters."""
import importlib.util
import contextlib
import copy
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
SPEC = importlib.util.spec_from_file_location('quality_native_gates', ROOT / 'scripts/quality-native-gates.py')
native = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(native)

FORBIDDEN_SPEC = importlib.util.spec_from_file_location('forbidden_dependencies', ROOT / 'scripts/forbidden-dependencies.py')
forbidden = importlib.util.module_from_spec(FORBIDDEN_SPEC)
assert FORBIDDEN_SPEC.loader is not None
FORBIDDEN_SPEC.loader.exec_module(forbidden)


def setUpModule():
    (ROOT / '.tmp').mkdir(exist_ok=True)


class NativeGateTests(unittest.TestCase):
    def test_catalog_and_generated_runtime_commands_do_not_use_powershell(self):
        catalog = json.loads((ROOT / 'scripts/quality-gates.json').read_text(encoding='utf-8'))
        for step in catalog['steps']:
            if 'runtimeContracts' in step:
                continue
            self.assertNotIn('pwsh', [value.lower() for value in step['command']], step.get('name'))
            self.assertFalse(any(value.lower().endswith('.ps1') for value in step['command']), step.get('name'))
        planner_spec = importlib.util.spec_from_file_location('quality_plan', ROOT / 'scripts/quality-plan.py')
        planner = importlib.util.module_from_spec(planner_spec)
        planner_spec.loader.exec_module(planner)
        for platform in ('windows', 'linux', 'macos'):
            plan = planner.plan(ROOT, 'all', dict(platform=platform,
                embodiedPython='3.15.3',
                windowsGnu=False, advisoryFormat=False, strictGitState=False,
                inventoryUntrackedFileLimit=25, inVerificationContainer=False))
            for step in plan['steps']:
                self.assertNotIn('pwsh', [value.lower() for value in step['Command']], step['Name'])
                self.assertFalse(any(value.lower().endswith('.ps1') for value in step['Command']), step['Name'])

    def test_dependency_boundary_fails_on_forbidden_features(self):
        with patch.object(native, 'command', return_value=(0, 'claw v0.1.0\n└── reqwest v0.12')):
            self.assertEqual(native.dependency_boundary('minimal'), 1)
        with patch.object(native, 'command', return_value=(0, 'claw v0.1.0\n└── serde v1')):
            self.assertEqual(native.dependency_boundary('minimal'), 0)
        with patch.object(native, 'command', return_value=(2, 'cargo unavailable')):
            self.assertEqual(native.dependency_boundary('minimal'), 2)

    def test_embedded_profile_keeps_its_distinct_dependency_boundary(self):
        with patch.object(native, 'command', return_value=(0, 'claw-platform v1\nclaw-device-bridge v1')):
            self.assertEqual(native.dependency_boundary('linux-embedded'), 0)
            self.assertEqual(native.dependency_boundary('minimal'), 1)
        with patch.object(native, 'command', return_value=(0, 'claw-tools feature "shell"')):
            self.assertEqual(native.dependency_boundary('linux-embedded'), 1)

    def test_forbidden_registry_has_frozen_term_counts_and_profile_matrix(self):
        self.assertEqual(len(forbidden.FORBIDDEN_BASE), 8)
        self.assertEqual(len(forbidden.FORBIDDEN_PLATFORM_BRIDGE), 2)
        self.assertEqual(forbidden.FORBIDDEN_BY_PROFILE, {
            'minimal': frozenset({'base', 'platform_bridge'}),
            'linux-embedded': frozenset({'base'}),
            'linux-embedded-aarch64': frozenset({'base'}),
            'pc-agent': frozenset(),
        })
        self.assertFalse(set(forbidden.FORBIDDEN_BASE) & set(forbidden.FORBIDDEN_PLATFORM_BRIDGE))

    def test_forbidden_hits_apply_per_profile_group(self):
        extra_only = 'claw v0.1.0\n└── claw-device-bridge v1\n'
        self.assertEqual(forbidden.forbidden_hits('minimal', extra_only), ['claw-device-bridge'])
        self.assertEqual(forbidden.forbidden_hits('linux-embedded', extra_only), [])
        self.assertEqual(forbidden.forbidden_hits('linux-embedded-aarch64', extra_only), [])
        self.assertEqual(forbidden.forbidden_hits('pc-agent', 'claw-providers v1'), [])

    def test_forbidden_cli_exits_one_on_hit_and_zero_on_clean_tree(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
            hit = Path(directory) / 'hit.txt'
            hit.write_text('claw v0.1.0\n└── claw-providers v1\n', encoding='utf-8')
            clean = Path(directory) / 'clean.txt'
            clean.write_text('claw v0.1.0\n└── serde v1\n', encoding='utf-8')
            cli = [sys.executable, '-B', str(ROOT / 'scripts/forbidden-dependencies.py')]
            hit_run = subprocess.run([*cli, '--variant', 'minimal', '--tree', str(hit)],
                                     capture_output=True, text=True)
            self.assertEqual(hit_run.returncode, 1)
            self.assertIn('claw-providers', hit_run.stdout)
            clean_run = subprocess.run([*cli, '--variant', 'minimal', '--tree', str(clean)],
                                       capture_output=True, text=True)
            self.assertEqual(clean_run.returncode, 0)
            pc_run = subprocess.run([*cli, '--variant', 'pc-agent', '--tree', str(hit)],
                                   capture_output=True, text=True)
            self.assertEqual(pc_run.returncode, 0)

    def test_runtime_batch_deduplicates_library_and_retains_exact_required_tests(self):
        entries = [
            dict(Name='one', Package='claw-runtime', SectionKind='unittests src/lib.rs',
                 SectionBin='claw_runtime', Command=['cargo', 'test', '-p', 'claw-runtime', '--lib'],
                 RequiredTests=['module::first']),
            dict(Name='two', Package='claw-runtime', SectionKind='unittests src/lib.rs',
                 SectionBin='claw_runtime', Command=['cargo', 'test', '-p', 'claw-runtime', '--lib'],
                 RequiredTests=['module::second']),
        ]
        batches = native.runtime_batches(entries)
        self.assertEqual(len(batches), 1)
        self.assertEqual(batches[0]['command'], ['cargo', 'test', '-p', 'claw-runtime', '--lib',
                                                   '--', '--exact', 'module::first', 'module::second'])
        self.assertEqual([entry['Name'] for entry in batches[0]['sections']], ['one', 'two'])

    def test_entrypoints_are_python_owned(self):
        with contextlib.redirect_stdout(io.StringIO()):
            code, _ = native.command([sys.executable, '-B', str(ROOT / 'scripts/quality-check.py'),
                                      '--stage', 'quick', '--plan-only'])
        self.assertEqual(code, 0)

    def test_native_command_streams_before_exit_and_bounds_capture(self):
        observed = threading.Event()
        result = []

        class Sink(io.StringIO):
            def write(self, text):
                if 'first' in text:
                    observed.set()
                return super().write(text)

        with contextlib.redirect_stdout(Sink()):
            worker = threading.Thread(target=lambda: result.append(native.command(
                [sys.executable, '-B', '-c', 'import time; print("first", flush=True); time.sleep(0.8); print("last")'])))
            worker.start()
            try:
                self.assertTrue(observed.wait(5), 'child output was not streamed')
                self.assertTrue(worker.is_alive(), 'output appeared only after process exit')
            finally:
                worker.join(10)
        self.assertFalse(worker.is_alive())
        self.assertEqual(result[0], (0, 'first\r\nlast\r\n') if os.name == 'nt' else (0, 'first\nlast\n'))
        with contextlib.redirect_stdout(io.StringIO()), patch.object(native, 'MAX_CAPTURE_BYTES', 64):
            code, output = native.command([sys.executable, '-B', '-c', 'print("x"*10000)'])
        self.assertEqual(code, 1)
        self.assertEqual(len(output), 64)

    def test_native_command_escapes_terminal_encoding_and_keeps_utf8_capture(self):
        class AsciiSink(io.StringIO):
            encoding = 'ascii'

            def write(self, text):
                text.encode(self.encoding)
                return super().write(text)

        sink = AsciiSink()
        code, output = None, None
        with contextlib.redirect_stdout(sink):
            code, output = native.command([
                sys.executable, '-B', '-c',
                'import sys; sys.stdout.buffer.write("café ☃".encode("utf-8"))'])

        self.assertEqual(code, 0)
        self.assertEqual(output, 'café ☃')
        self.assertIn(r'caf\xe9 \u2603', sink.getvalue())

    def test_native_command_timeout_stops_child(self):
        started = time.monotonic()
        with contextlib.redirect_stdout(io.StringIO()):
            code, _ = native.command([sys.executable, '-B', '-c', 'import time; time.sleep(10)'], timeout=0.2)
        self.assertEqual(code, 1)
        self.assertLess(time.monotonic() - started, 8)

    def test_quiet_native_command_keeps_utf8_and_failure_diagnostics(self):
        with contextlib.redirect_stdout(io.StringIO()) as output:
            result = native.command([sys.executable, '-B', '-c',
                'import sys; sys.stdout.buffer.write("café ☃".encode("utf-8")); sys.exit(1)'], quiet=True)
        self.assertEqual(result, (1, 'café ☃'))
        self.assertEqual(output.getvalue(), '')
        with contextlib.redirect_stdout(io.StringIO()) as output, \
                patch.object(native, 'MAX_CAPTURE_BYTES', 64):
            code, captured = native.command([sys.executable, '-B', '-c', 'print("x"*1000)'], quiet=True)
        self.assertEqual(code, 1)
        self.assertEqual(len(captured), 64)
        self.assertIn('[truncated]', output.getvalue())
        self.assertNotIn('x' * 64, output.getvalue())

    def test_governance_gate_always_requests_original_strict_inventory(self):
        catalog = json.loads((ROOT / 'scripts/quality-gates.json').read_text(encoding='utf-8'))
        row = next(item for item in catalog['steps'] if item.get('name') == 'governance-contract')
        self.assertEqual(row['command'][-1], '--strict-git-state')
        with patch.object(native, 'governance', return_value=1) as check:
            self.assertEqual(native.main(['--gate', 'governance-contract', '--strict-git-state']), 1)
        check.assert_called_once_with(True)

    def test_governance_scans_git_owned_sources_once_and_ignores_generated_trees(self):
        required = ('AGENTS.md', 'CLAUDE.md', '.github/copilot-instructions.md', 'CONTRIBUTING.md',
                    'README.md', 'docs/DEV.md', 'docs/CLAW_RUNTIME_ARCHITECTURE.md',
                    'docs/QUALITY_GATES.md', 'docs/UI_UX_SCORECARD.md', 'docs/STATUS.md',
                    'SECURITY.md', 'LICENSE', 'about.toml', '.github/workflows/release-candidate.yml',
                    'scripts/quality-native-gates.py', 'scripts/generate-release-compliance.py',
                    'crates/claw-api/src/governance.rs', 'crates/claw-runtime/src/governance.rs',
                    'crates/claw-gui/src/native/settings.rs', 'crates/claw-gui/src/native/agents.rs',
                    'crates/claw-gui/src/desktop.rs',
                    'crates/claw-runtime/src/session.rs', 'crates/claw-runtime/src/facade.rs')
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
            root = Path(directory)
            subprocess.run(['git', 'init', '--quiet', str(root)], check=True)
            for relative in required:
                path = root / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text('AGENTS.md 唯一规范源\n', encoding='utf-8')
            for relative, text in {
                'crates/claw-runtime/src/session.rs': 'governance_changes',
                'crates/claw-runtime/src/facade.rs': 'apply_approved_model_change GovernanceApprovalRequired',
                'crates/claw-gui/src/native/settings.rs':
                    'async fn apply_model() { let facade = runtime.facade(); '
                    'facade.apply_approved_model_change(proposal_id, candidate.to_owned()).await }',
                'crates/claw-gui/src/native/agents.rs':
                    'async fn execute() { let facade = runtime.facade(); '
                    'facade.propose_agent_tool_profile(agent_id, candidate, requester).await; '
                    'facade.review_governance_change(proposal_id, decision, reviewer).await; '
                    'facade.apply_approved_agent_tool_profile(proposal_id, agent_id, candidate).await }',
                'crates/claw-gui/src/desktop.rs':
                    'async fn start_run() { self.facade.start_with_admission(request).await }',
                '.gitignore': 'ignored/\n',
            }.items():
                (root / relative).write_text(text, encoding='utf-8')
            forbidden = 'auto_apply model\nautomatically grant permission\ndownload plugin execute\n'
            for relative in ('crates/demo/ignored/third_party.rs', 'crates/demo/tests/helper.rs'):
                path = root / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(forbidden, encoding='utf-8')
            with patch.object(native, 'ROOT', root), patch.object(native, 'verify_release_metadata', return_value=0), \
                    patch.object(native, 'git', wraps=native.git) as inventory, \
                    contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(native.governance(), 0)
                source_calls = [call for call in inventory.call_args_list if '--cached' in call.args]
                self.assertEqual(len(source_calls), 1)
                self.assertEqual(source_calls[0].args,
                                 ('ls-files', '--cached', '--others', '--exclude-standard', '-z', '--', 'crates'))
                source = root / 'crates/demo/src/untracked.rs'
                source.parent.mkdir(parents=True, exist_ok=True)
                source.write_text(forbidden, encoding='utf-8')
                settings = root / 'crates/claw-gui/src/native/settings.rs'
                settings.write_text('//! RuntimeFacade adapter\n', encoding='utf-8')
                agents = root / 'crates/claw-gui/src/native/agents.rs'
                agents.write_text('//! RuntimeFacade adapter\n', encoding='utf-8')
                # Negative case: a presentation file calling the controller directly must fail.
                composer = root / 'crates/claw-gui/src/native/composer.rs'
                composer.parent.mkdir(parents=True, exist_ok=True)
                composer.write_text('fn bypass(controller: &RuntimeController) { '
                                    'controller.activate(agent_id).await }', encoding='utf-8')
                output = io.StringIO()
                with contextlib.redirect_stdout(output):
                    self.assertEqual(native.governance(), 1)
                self.assertEqual(output.getvalue().count('unsafe autonomous mutation pattern'), 3)
                self.assertIn('crates/demo/src/untracked.rs', output.getvalue())
                self.assertIn('presentation boundary missing apply_model call to '
                              'facade.apply_approved_model_change', output.getvalue())
                self.assertIn('presentation boundary missing execute call to '
                              'facade.apply_approved_agent_tool_profile', output.getvalue())
                self.assertIn('presentation layer contains a direct high-risk mutation: '
                              'crates/claw-gui/src/native/composer.rs', output.getvalue())

    def test_gui_boundary_ignores_decoys_in_comments_strings_and_unrelated_functions(self):
        read = native._read
        cases = [
            ('native/settings.rs', 'apply_model', ['facade.apply_approved_model_change']),
            ('desktop.rs', 'start_run', ['self.facade.start_with_admission']),
            ('native/agents.rs', 'execute', ['facade.propose_agent_tool_profile',
                                              'facade.review_governance_change',
                                              'facade.apply_approved_agent_tool_profile']),
        ]
        for filename, function, calls in cases:
            decoys = '\n'.join(
                f'// {call}().await\n/* {call}().await */\nlet example = r#"{call}().await"#;'
                f' let message = "{call}().await";' for call in calls)
            broken = (f'async fn {function}() {{ {decoys} }}\n'
                      f'async fn unrelated() {{ {calls[0]}().await }}')
            with self.subTest(filename=filename), patch.object(native, '_read', side_effect=lambda path:
                    broken if path.endswith(filename) else read(path)):
                failures = '\n'.join(native._gui_boundary_failures())
                for call in calls:
                    self.assertIn(f'{function} call to {call}:', failures)

    def test_gui_boundary_rejects_missing_or_test_only_gui_services(self):
        read = native._read

        def missing(relative, target):
            if relative.endswith(target):
                raise FileNotFoundError(relative)
            return read(relative)

        for target in ('/desktop.rs', '/native/settings.rs', '/native/agents.rs'):
            with self.subTest(target=target), patch.object(native, '_read',
                    side_effect=lambda path, target=target: missing(path, target)):
                self.assertIn(target.lstrip('/'), '\n'.join(native._gui_boundary_failures()))
        with patch.object(native, '_read', side_effect=lambda path: '#[cfg(test)]\n' + read(path)):
            failures = '\n'.join(native._gui_boundary_failures())
            self.assertIn('desktop.rs', failures)
            self.assertIn('native/settings.rs', failures)
            self.assertIn('native/agents.rs', failures)

    def test_governance_fails_when_git_source_inventory_is_unavailable(self):
        original = native.git

        def unavailable(*args):
            if '--cached' in args:
                return subprocess.CompletedProcess(['git', *args], 2, b'', b'unavailable')
            return original(*args)

        with patch.object(native, 'verify_release_metadata', return_value=0), \
                patch.object(native, 'git', side_effect=unavailable), \
                contextlib.redirect_stdout(io.StringIO()) as output:
            self.assertEqual(native.governance(), 1)
        self.assertIn('cannot enumerate governed crate sources', output.getvalue())

    def test_hygiene_rejects_intermediate_reparse_before_scanning_scope(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
            root = Path(directory)
            (root / 'target').mkdir()
            with patch.object(native, 'ROOT', root), patch.object(native, '_is_link',
                    side_effect=lambda path: path == root / 'target'), \
                    patch.object(native, '_directory_bytes') as scan:
                self.assertEqual(native.root_hygiene(), 1)
            scan.assert_not_called()

    def test_hygiene_uses_shared_capacity_budgets_at_the_scope_boundary(self):
        budgets = dict(native._BUDGETS.ROOT_HYGIENE_SCOPE_BUDGETS_MIB)
        self.assertEqual(budgets['.tmp'], 1536)
        self.assertEqual(budgets['.sisyphus/evidence'], native._BUDGETS.EVIDENCE_BUDGET_MIB)
        self.assertEqual(native._BUDGETS.ROOT_HYGIENE_TOTAL_BUDGET_MIB, 8192)
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
            root = Path(directory)
            for relative, _ in native._BUDGETS.ROOT_HYGIENE_SCOPE_BUDGETS_MIB:
                (root / relative).mkdir(parents=True)

            def measure(path, errors=None):
                return budgets['.tmp'] * 1024**2 if path == root / '.tmp' else 0

            with patch.object(native, 'ROOT', root), \
                    patch.object(native, '_directory_bytes', side_effect=measure), \
                    contextlib.redirect_stdout(io.StringIO()) as output:
                self.assertEqual(native.root_hygiene(), 0)
            self.assertIn('.tmp: 1536.00 MiB / 1536 MiB', output.getvalue())

            def over_budget(path, errors=None):
                return budgets['.tmp'] * 1024**2 + 1 if path == root / '.tmp' else 0

            with patch.object(native, 'ROOT', root), \
                    patch.object(native, '_directory_bytes', side_effect=over_budget), \
                    contextlib.redirect_stdout(io.StringIO()) as output:
                self.assertEqual(native.root_hygiene(), 1)
            self.assertIn('volume budget exceeded: .tmp', output.getvalue())

    def test_directory_bytes_counts_nested_regular_files(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
            root = Path(directory)
            (root / 'top.bin').write_bytes(b'123')
            nested = root / 'nested'
            nested.mkdir()
            (nested / 'child.bin').write_bytes(b'12345')
            self.assertEqual(native._directory_bytes(root), 8)

    def test_directory_bytes_counts_accessible_siblings_when_a_subtree_is_unreadable(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
            root = Path(directory)
            blocked = root / 'blocked'
            blocked.mkdir()
            (blocked / 'hidden.bin').write_bytes(b'ignored')
            (root / 'visible.bin').write_bytes(b'123')
            nested = root / 'nested'
            nested.mkdir()
            (nested / 'child.bin').write_bytes(b'12345')
            original_scandir = os.scandir

            def deny_one(path):
                if Path(path) == blocked:
                    raise PermissionError('fixture denied')
                return original_scandir(path)

            errors = []
            with patch.object(native.os, 'scandir', side_effect=deny_one):
                self.assertEqual(native._directory_bytes(root, errors), 8)
            self.assertEqual(len(errors), 1)
            self.assertEqual(errors[0][0], str(blocked))
            self.assertIsInstance(errors[0][1], PermissionError)

    def test_directory_bytes_skips_file_and_directory_symlinks(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
            root = Path(directory)
            target = root / 'target.bin'
            target.write_bytes(b'12345')
            nested = root / 'nested'
            nested.mkdir()
            (nested / 'child.bin').write_bytes(b'1234567')
            try:
                (root / 'target-link').symlink_to(target)
                (root / 'nested-link').symlink_to(nested, target_is_directory=True)
            except (NotImplementedError, OSError) as error:
                self.skipTest(f'symlinks are unavailable: {error}')
            self.assertEqual(native._directory_bytes(root), 12)

    def test_hygiene_reports_unreadable_scope_and_continues(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
            root = Path(directory)
            (root / '.tmp').mkdir()
            for relative in ('.tmp', '.sisyphus/evidence'):
                (root / relative).mkdir(parents=True, exist_ok=True)

            def measure(path, errors=None):
                if path == root / '.tmp':
                    raise PermissionError('fixture denied')
                return 0

            with patch.object(native, 'ROOT', root), \
                    patch.object(native, '_directory_bytes', side_effect=measure), \
                    contextlib.redirect_stdout(io.StringIO()) as output:
                self.assertEqual(native.root_hygiene(), 1)
            self.assertIn('unable to measure managed scope .tmp at .tmp: PermissionError', output.getvalue())
            self.assertIn('Workspace volume guard: incomplete', output.getvalue())
            self.assertIn('.sisyphus/evidence: 0.00 MiB', output.getvalue())

    def test_strict_inventory_rejects_untracked_owned_workspace_sources(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
            root = Path(directory)
            manifest = root / 'crates/demo/Cargo.toml'
            manifest.parent.mkdir(parents=True)
            manifest.write_text('[package]\nname="demo"\n', encoding='utf-8')
            metadata = json.dumps({'packages': [{'name': 'demo', 'manifest_path': str(manifest)}]})

            def git(*args):
                return subprocess.CompletedProcess(['git', *args], 1 if args[0] == 'check-ignore' else 0,
                    b'?? crates/demo/src/new.rs\n' if args[0] == 'status' else b'', b'')

            with patch.object(native, 'ROOT', root), patch.object(native, 'git', side_effect=git), \
                    patch.object(native.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0, metadata)) as run, \
                    contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(native.workspace_inventory(strict=False), 0)
                self.assertEqual(native.workspace_inventory(strict=True), 1)
                self.assertIsNot(run.call_args.kwargs.get('stderr'), subprocess.STDOUT)

    def test_release_workflow_requires_the_correct_mapping_scope(self):
        source = '''name: Release
on:
  workflow_dispatch:
    inputs:
      quality_run_id:
        required: true
permissions:
  contents: read
  actions: read
jobs:
  fixture:
    inputs:
      quality_run_id:
        required: true
'''
        native.verify_release_workflow(source)
        native.verify_release_workflow(source.replace('permissions:\n  contents: read\n  actions: read',
                                                        'permissions: {contents: read, actions: read}'))
        for changed in (source.replace('required: true', 'required: false', 1),
                        source.replace('  workflow_dispatch:', '  push:'),
                        source.replace('      quality_run_id:', '      unrelated:', 1),
                        source.replace('permissions:\n  contents: read\n  actions: read',
                                       'permissions:\n  unrelated:\n    contents: read\n    actions: read')):
            with self.subTest(source=changed), self.assertRaises(ValueError):
                native.verify_release_workflow(changed)

    def test_sbom_ast_contract_rejects_drift_and_comments_cannot_replace_guards(self):
        source = (ROOT / 'scripts/generate-release-compliance.py').read_text(encoding='utf-8')
        native.verify_sbom_contract(source)
        mutations = [('"cargoCyclonedx": "0.5.9"', '"cargoCyclonedx": "0.5.10"'),
                     ('final_inputs == initial_inputs', 'True'),
                     ('final_tools == initial_tools', 'True'),
                     ('CARGO_NET_OFFLINE="true"', 'CARGO_NET_OFFLINE="false"'),
                     ('"--locked"', '"--not-locked"'),
                     ('"--untracked-files=all"', '"--untracked-files=no"')]
        for old, new in mutations:
            self.assertIn(old, source)
            changed = source.replace(old, new) + '\n# ' + old + '\n'
            with self.subTest(mutation=old), self.assertRaises(ValueError):
                native.verify_sbom_contract(changed)

    def test_release_metadata_rejects_workspace_packaging_and_license_drift(self):
        sources = ('Cargo.toml', 'LICENSE', 'about.toml', '.github/workflows/release-candidate.yml',
                   'scripts/generate-release-compliance.py')
        originals = {name: (ROOT / name).read_bytes() for name in sources}
        cargo = native.load_toml(ROOT / 'Cargo.toml')['workspace']['package']
        packages = [dict(id=f'package-{index}', name='claw' if index == 0 else f'helper-{index}',
                         version=cargo['version'], license=None, license_file=cargo['license-file'],
                         manifest_path=str(ROOT / 'Cargo.toml'), repository='https://example.invalid/repo')
                    for index in range(17)]
        baseline = dict(packages=packages, workspace_members=[item['id'] for item in packages])

        mutations = [
            ('package-count', lambda root, meta: meta['packages'].pop()),
            ('duplicate-id', lambda root, meta: meta['packages'][1].update(id='package-0')),
            ('root-name', lambda root, meta: meta['packages'][0].update(name='wrong')),
            ('missing-member', lambda root, meta: meta['workspace_members'].__setitem__(1, 'unknown')),
            ('rust-version', lambda root, meta: meta['packages'][1].update(version='999.0.0')),
            ('rust-license', lambda root, meta: meta['packages'][1].update(license='GPL-3.0')),
            ('rust-license-file', lambda root, meta: meta['packages'][1].update(license_file='docs/LICENSE')),
            ('rust-repository', lambda root, meta: meta['packages'][1].update(repository='')),
            ('license', lambda root, meta: (root / 'LICENSE').write_text('MIT-ish\n', encoding='utf-8')),
        ]
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
            root = Path(directory)
            for label, mutate in [('baseline', None), *mutations]:
                for relative, contents in originals.items():
                    path = root / relative
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_bytes(contents)
                metadata = copy.deepcopy(baseline)
                for item in metadata['packages']:
                    item['manifest_path'] = str(root / 'Cargo.toml')
                if mutate is not None:
                    mutate(root, metadata)
                with self.subTest(case=label), patch.object(native, 'ROOT', root), \
                        patch.object(native.subprocess, 'check_output', return_value=json.dumps(metadata)), \
                        contextlib.redirect_stdout(io.StringIO()):
                    self.assertEqual(native.verify_release_metadata(), int(mutate is not None))

    def test_ui_scorecard_mutations(self):
        # Real presentation boundary: the GUI entrypoint and governance apply path
        # must route through the facade/admission chain.
        self.assertEqual(list(native._gui_boundary_failures()), [])
        read = native._read
        broken_cases = {
            'desktop.rs': ('async fn start_run() { self.runtime.start_run(request).await }',
                           'desktop.rs'),
            'native/settings.rs': ('async fn apply_model() { let facade = runtime.facade(); '
                                   'facade.set_model(candidate).await }', 'native/settings.rs'),
            'native/agents.rs': ('async fn execute() { let controller = runtime.controller(); '
                                 'controller.apply_approved_agent_tool_profile(proposal_id, agent_id, candidate).await }',
                                 'native/agents.rs'),
        }
        for filename, (broken, expected) in broken_cases.items():
            with self.subTest(filename=filename), patch.object(native, '_read', side_effect=lambda path, broken=broken:
                    broken if path.endswith(filename) else read(path)):
                failures = native._gui_boundary_failures()
                self.assertTrue(any(expected in failure for failure in failures), failures)


class DeployEntrypointTests(unittest.TestCase):
    def test_xtask_freshness_rejects_stale_and_unavailable_inputs(self):
        inputs = ['Cargo.toml', 'Cargo.lock', 'xtask/Cargo.toml',
                  'crates/claw-deploy-core/Cargo.toml', 'crates/claw-probe-core/Cargo.toml',
                  'xtask/src/main.rs', 'crates/claw-deploy-core/src/lib.rs',
                  'crates/claw-probe-core/src/lib.rs']
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
            root = Path(directory)
            stamp = 1_730_000_000
            for relative in inputs:
                path = root / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text('fixture', encoding='utf-8')
                os.utime(path, (stamp, stamp))
            binary = root / 'xtask.exe'
            binary.write_text('fixture', encoding='utf-8')
            os.utime(binary, (stamp + 2, stamp + 2))
            with patch.object(native, 'ROOT', root):
                self.assertTrue(native.xtask_binary_fresh(binary))
                for relative in ('Cargo.toml', 'Cargo.lock', 'xtask/src/main.rs'):
                    path = root / relative
                    os.utime(path, (stamp + 4, stamp + 4))
                    self.assertFalse(native.xtask_binary_fresh(binary), relative)
                    os.utime(path, (stamp, stamp))
                source = root / 'crates/claw-probe-core/src'
                (source / 'lib.rs').unlink()
                self.assertFalse(native.xtask_binary_fresh(binary))
                source.rmdir()
                self.assertFalse(native.xtask_binary_fresh(binary))
                source.write_text('not a directory', encoding='utf-8')
                self.assertFalse(native.xtask_binary_fresh(binary))

    def test_offline_audit_uses_image_database_only_inside_container(self):
        spec = importlib.util.spec_from_file_location('quality_plan', ROOT / 'scripts/quality-plan.py')
        planner = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(planner)
        context = dict(platform='linux', embodiedPython='3.15.3', windowsGnu=False,
                       advisoryFormat=False, strictGitState=False, inventoryUntrackedFileLimit=25,
                       inVerificationContainer=False)
        for inside in (False, True):
            context['inVerificationContainer'] = inside
            plan = planner.plan(ROOT, 'hygiene', context)
            audit = next(row for row in plan['selectedSteps'] if row['Name'] == 'rust-audit-offline')
            self.assertEqual(audit['Command'], ['cargo', 'audit', '--no-fetch'] +
                             (['--db', '/opt/fsq-verification/advisory-db'] if inside else []))
            self.assertTrue(audit['Required'])


class RuntimeContractTests(unittest.TestCase):
    def test_runtime_group_order_matches_frozen_registry(self):
        definitions = native.runtime_definitions('nonWindows')
        expected = {
            'execution': ['claw-api', 'claw-device-bridge', 'claw-gateway', 'claw-microduck',
                          'claw-providers', 'claw-runtime', 'claw-tools', 'claw'],
            'skills': ['claw-runtime', 'claw'],
            'media': ['claw-api', 'claw-memory', 'claw-providers', 'claw-runtime', 'claw-tools'],
            'storage': ['claw-runtime'],
            'all': ['claw-api', 'claw-device-bridge', 'claw-gateway', 'claw-memory', 'claw-microduck',
                    'claw-providers', 'claw-runtime', 'claw-tools', 'claw-tools', 'claw'],
        }
        for group, packages in expected.items():
            selected = definitions if group == 'all' else [item for item in definitions if item['Group'] == group]
            batches = native.runtime_batches(selected, exact_libraries=False)
            self.assertEqual([batch['package'] for batch in batches], packages, group)
            if group == 'all':
                tools = [batch for batch in batches if batch['package'] == 'claw-tools']
                self.assertIn('network', tools[0]['command'])
                self.assertNotIn('network', tools[1]['command'])

    # 冻结于 2026-12-21（B6 重冻）：依据为 B1 claw-microduck 契约落位、mcp feature 新增、
    # compression 契约更名；当前 36 个 runtime 契约，与 HEAD 等量。digest 由同一构造逻辑程序重算，禁手改魔数。
    def test_historical_runtime_projection_retains_the_complete_frozen_digest(self):
        metadata = {}
        for platform in ('windows', 'nonWindows'):
            definitions = copy.deepcopy(native.runtime_definitions(platform))
            groups = []
            for group in ('execution', 'skills', 'media', 'storage', 'all'):
                selected = [item for item in definitions if group == 'all' or item['Group'] == group]
                for item in selected:
                    item['RequiredTests'] = sorted(item['RequiredTests'])
                groups.append(dict(Group=group, Definitions=selected, Commands=[dict(
                    Package=batch['package'], Command=batch['command'],
                    Contracts=[item['Name'] for item in batch['sections']])
                    for batch in native.runtime_batches(selected, exact_libraries=False)]))
            metadata[platform] = groups
        encoded = json.dumps(metadata, sort_keys=True, separators=(',', ':')).encode('utf-8')
        self.assertEqual(hashlib.sha256(encoded).hexdigest(),
                         '08214df97647da9a250482f3464124a56155fb713d1a37fa55fe29140fc1639a')

    def test_current_runtime_batches_cover_each_contract_without_mixing_exact_filters(self):
        for platform in ('windows', 'nonWindows'):
            definitions = native.runtime_definitions(platform)
            original = copy.deepcopy(definitions)
            for group in ('execution', 'skills', 'media', 'storage', 'all'):
                selected = [item for item in definitions if group == 'all' or item['Group'] == group]
                batches = native.runtime_batches(selected)
                self.assertEqual(batches, native.runtime_batches(selected))
                covered = [item['Name'] for batch in batches for item in batch['sections']]
                self.assertEqual(sorted(covered), sorted(item['Name'] for item in selected))
                self.assertEqual(len(covered), len(set(covered)))
                for batch in batches:
                    named_libraries = [item for item in batch['sections']
                                       if item['SectionKind'] == 'unittests src/lib.rs' and item['RequiredTests']]
                    if named_libraries:
                        self.assertEqual(named_libraries, batch['sections'])
                        names = sorted({name for item in named_libraries for name in item['RequiredTests']})
                        separator = batch['command'].index('--')
                        self.assertEqual(batch['command'][separator:], ['--', '--exact', *names])
                        self.assertEqual(batch['command'].count('--lib'), 1)
                    else:
                        self.assertNotIn('--exact', batch['command'])
                    for item in batch['sections']:
                        count = 1 if item['SectionKind'] == 'unittests src/lib.rs' else 2
                        self.assertEqual(batch['command'][:len(item['Command']) - count], item['Command'][:-count])
            self.assertEqual(definitions, original)
        runtime = [batch for batch in native.runtime_batches(native.runtime_definitions('nonWindows'))
                   if batch['package'] == 'claw-runtime']
        self.assertEqual(len(runtime), 2)
        self.assertEqual(runtime[0]['command'].count('--exact'), 1)
        self.assertEqual(len(runtime[0]['command'][runtime[0]['command'].index('--exact') + 1:]), 146)
        self.assertNotIn('--lib', runtime[1]['command'])
        self.assertNotIn('--exact', runtime[1]['command'])

    def test_runtime_rejects_unsupported_host_before_starting_processes(self):
        with patch.object(native.sys, 'platform', 'win32'), patch.object(native._PROCESS, 'run_step') as run:
            self.assertEqual(native.run_runtime('all'), 2)
        run.assert_not_called()

    def runtime_fixture(self, root, *, code=0, missing=False, truncated=False):
        definitions = [dict(Name=name + '-contract', Group='execution', Package='claw-' + name,
                            SectionKind='tests/' + name + '.rs', SectionBin=name,
                            RequiredTests=['module::' + name],
                            Command=['cargo', 'test', '-p', 'claw-' + name, '--test', name])
                       for name in ('first', 'second')]

        def run(step, path, *, cwd):
            self.assertEqual(cwd, root)
            name = step['Command'][-1]
            test = 'unrelated' if missing else name
            output = (f'Running tests/{name}.rs (target/debug/deps/{name}-abcd)\n'
                      f'running 1 test\ntest module::{test} ... ok\n'
                      'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;\n')
            path.write_text(output, encoding='utf-8')
            return dict(Status='Pass' if code == 0 else 'Fail', ExitCode=code, DurationMs=1,
                        StartedUtc='2026-12-07T00:00:00Z', CompletedUtc='2026-12-07T00:00:01Z',
                        LogPath=str(path), LogSha256=native.hashlib.sha256(path.read_bytes()).hexdigest(),
                        LogTruncated=truncated, CargoObservation=None)
        return definitions, run

    def test_runtime_receipts_prove_each_section_and_stable_full_group(self):
        for missing, truncated, drift in ((False, False, False), (True, False, False),
                                          (False, True, False), (False, False, True)):
            with self.subTest(missing=missing, truncated=truncated, drift=drift), \
                    tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
                root = Path(directory)
                definitions, run = self.runtime_fixture(root, missing=missing, truncated=truncated)
                with patch.object(native, 'ROOT', root), patch.object(native.sys, 'platform', 'linux'), \
                        patch.object(native, 'runtime_definitions', return_value=definitions), \
                        patch.object(native, 'contract_input', side_effect=[{'snapshot': 1}, {'snapshot': 2 if drift else 1}]), \
                        patch.object(native._PROCESS, 'run_step', side_effect=run):
                    code = native.run_runtime('execution')
                self.assertEqual(code, int(missing or truncated or drift))
                output = next((root / '.tmp/quality').iterdir())
                receipt = json.loads((output / 'result.json').read_text(encoding='utf-8'))
                batch = json.loads((output / 'batch-0000.json').read_text(encoding='utf-8'))
                self.assertTrue(receipt['fullGroupCompleted'])
                self.assertEqual(receipt['inputStable'], not drift)
                self.assertEqual(len(receipt['results']), 2)
                self.assertEqual(batch['inputSha256'], native.hashlib.sha256((output / 'input.json').read_bytes()).hexdigest())
                self.assertFalse(batch['fullGroupCompleted'])
                self.assertEqual(receipt['results'][0]['Result']['Passed'], not (missing or truncated))

    def test_runtime_cancellation_stops_scheduling_and_keeps_partial_receipt(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
            root = Path(directory)
            definitions, run = self.runtime_fixture(root, code=143)
            with patch.object(native, 'ROOT', root), patch.object(native.sys, 'platform', 'linux'), \
                    patch.object(native, 'runtime_definitions', return_value=definitions), \
                    patch.object(native, 'contract_input', return_value={'snapshot': 1}), \
                    patch.object(native._PROCESS, 'run_step', side_effect=run) as execute:
                self.assertEqual(native.run_runtime('execution'), 143)
            self.assertEqual(execute.call_count, 1)
            output = next((root / '.tmp/quality').iterdir())
            receipt = json.loads((output / 'result.json').read_text(encoding='utf-8'))
            self.assertFalse(receipt['fullGroupCompleted'])
            self.assertEqual(len(receipt['results']), 1)
            self.assertFalse(receipt['results'][0]['Result']['Passed'])

    def test_runtime_native_failure_retains_logs_and_fixture_capture(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
            root = Path(directory)
            definitions, run = self.runtime_fixture(root, code=101)
            with patch.object(native, 'ROOT', root), patch.object(native.sys, 'platform', 'linux'), \
                    patch.object(native, 'runtime_definitions', return_value=definitions), \
                    patch.object(native, 'contract_input', return_value={'snapshot': 1}), \
                    patch.object(native._PROCESS, 'run_step', side_effect=run), \
                    patch.object(native, 'command', return_value=(0, '{"state":"Captured"}')) as capture:
                self.assertEqual(native.run_runtime('execution'), 1)
            self.assertEqual(capture.call_count, 2)
            output = next((root / '.tmp/quality').iterdir())
            receipt = json.loads((output / 'result.json').read_text(encoding='utf-8'))
            self.assertEqual(len(receipt['results']), 2, 'no-fail-fast must preserve subsequent evidence')
            for item in receipt['results']:
                self.assertFalse(item['Result']['Passed'])
                self.assertEqual(item['Result']['FailureFixture']['state'], 'Captured')
                self.assertTrue(Path(item['Result']['LogPath']).is_file())

    def test_shared_runtime_process_uses_explicit_repository_cwd(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
            root = Path(directory)
            step = dict(Name='cwd-regression', Stage='recovery', Category='Recovery', Required=True,
                        Command=[sys.executable, '-B', '-c', 'import os; print(os.getcwd())'])
            with contextlib.redirect_stdout(io.StringIO()):
                result = native._PROCESS.run_step(step, root / 'cwd.log', cwd=root)
            self.assertEqual(result['ExitCode'], 0)
            self.assertEqual((root / 'cwd.log').read_text(encoding='utf-8').strip(), str(root))


if __name__ == '__main__':
    unittest.main()
