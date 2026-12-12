"""Regressions for migrated developer commands and observed stress metrics."""
import argparse
import contextlib
import importlib.util
import io
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[3]


def load(name):
    spec = importlib.util.spec_from_file_location(name.replace('-', '_'), ROOT / 'scripts' / (name + '.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


workspace = load('workspace')
stress = load('stress-test')
icons = load('generate-gui-icons')


class DeveloperToolTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        (ROOT / '.tmp').mkdir(exist_ok=True)

    def test_git_inventory_handles_real_unicode_spaces_and_staging(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as temporary:
            root = Path(temporary)
            subprocess.run(['git', 'init', '-q', str(root)], check=True)
            (root / '含 空格.py').write_text('print(1)\n', encoding='utf-8')
            subprocess.run(['git', '-C', str(root), 'add', '--', '含 空格.py'], check=True)
            self.assertEqual(workspace.status_rows(root), [('A ', '含 空格.py')])
            self.assertIn('含 空格.py', workspace.inventory(root))
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(workspace.preflight(root), 0)
                self.assertEqual(workspace.preflight(root, require_clean=True), 1)
                self.assertEqual(workspace.preflight(root, max_staged_bytes=1), 1)
            (root / '.env.fixture').write_text('fixture\n', encoding='utf-8')
            subprocess.run(['git', '-C', str(root), 'add', '--', '.env.fixture'], check=True)
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(workspace.preflight(root), 1)

    def test_classification_and_hardware_scan(self):
        self.assertEqual(workspace.classify('scripts/quality-check.py')[0], 'governance')
        self.assertEqual(workspace.classify('target/debug/file')[2], 'ignore-or-regenerate')
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as temporary:
            root = Path(temporary)
            (root / 'src').mkdir()
            path = root / 'src/fixture.rs'
            path.write_text('fn main() {}\n', encoding='utf-8')
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(workspace.hardware_isolation(root), 0)
                path.write_text('// ' + 'ra' + 'dxa' + '\n', encoding='utf-8')
                self.assertEqual(workspace.hardware_isolation(root), 1)

    def test_robot_metrics_are_exact_observations(self):
        line = ('robot_simulation_metrics iterations=10 concurrency=2 commands=10 applied=8 rejected=1 timeouts=1 '
                'normal_peak=2 safety_peak=1 physical_calls=8 latency_samples=10 simulation_host_latency_p50_ms=1 '
                'simulation_host_latency_p95_ms=2 simulation_host_latency_p99_ms=3 unexpected_errors=0 permit_leaks=0 safety_starvation=0')
        metric = stress.Metrics()
        metric.add('test robot_simulation_stress ... ' + line)
        self.assertEqual(metric.validate(10, 2, robot=True), [])
        for old, new in (('commands=10', 'commands=11'), ('latency_samples=10', 'latency_samples=9'),
                         ('safety_peak=1', 'safety_peak=2'), ('permit_leaks=0', 'permit_leaks=1'),
                         ('latency_p50_ms=1', 'latency_p50_ms=9'), ('iterations=10', 'iterations=11')):
            with self.subTest(new=new):
                metric = stress.Metrics()
                metric.add(line.replace(old, new))
                self.assertTrue(metric.validate(10, 2, robot=True))
        metric = stress.Metrics()
        metric.add(line)
        metric.add(line)
        self.assertTrue(metric.validate(10, 2, robot=True))
        metric = stress.Metrics()
        metric.add('robot_simulation_metrics invalid')
        self.assertTrue(metric.validate(10, 2, robot=True))

    def test_admission_and_criterion_measurements_are_distinct(self):
        metric = stress.Metrics()
        metric.add('time: [ 1.0 ms 2.0 ms 3.0 ms ]')
        self.assertEqual(metric.medians, [2])
        self.assertEqual(metric.samples, [])
        self.assertTrue(metric.validate(10, 2, admission=True))
        for number in range(10):
            metric.add(f'admission_sample_ms={number}.0')
        metric.add('admission_metrics peak_concurrency=2 outstanding_peak=4 token_batch_peak=10 busy_count=1 accepted=10')
        self.assertEqual(metric.validate(10, 2, admission=True), [])
        metric.add('running 0 tests')
        self.assertTrue(metric.validate(10, 2, admission=True))

    def test_stress_environment_restores_all_values_and_robot_target_is_exact(self):
        with mock.patch.object(os, 'environ', os.environ | {'FSQ_TEST_VALUE': 'before'}):
            with self.assertRaises(RuntimeError):
                with stress.environment({'FSQ_TEST_VALUE': 'during', 'FSQ_TEST_NEW': 'created'}):
                    raise RuntimeError('fixture')
            self.assertEqual(os.environ['FSQ_TEST_VALUE'], 'before')
            self.assertNotIn('FSQ_TEST_NEW', os.environ)
        args = argparse.Namespace(api=False, memory=False, concurrency=False, all=False,
                                  robot_simulation=True, iterations=10, concurrency_level=2)
        rows = stress.commands(args)
        self.assertEqual(len(rows), 1)
        self.assertIn('--exact', rows[0][0])
        self.assertIn('robot_simulation_stress', rows[0][0])

    def test_icon_generation_uses_installed_tauri_for_all_sizes(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as temporary:
            root = Path(temporary)
            gui = root / 'crates/claw-gui'
            for relative in ('public/brand/claw-app-icon.svg', 'node_modules/@tauri-apps/cli/tauri.js', 'src-tauri/icons/icon.png'):
                path = gui / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(b'fixture')

            def run(argv, **options):
                if '--png' in argv:
                    (Path(argv[argv.index('--output') + 1]) / '180x180.png').write_bytes(b'touch')

            with mock.patch.object(icons.subprocess, 'run', side_effect=run) as execute:
                icons.generate(root)
            self.assertEqual(execute.call_count, 2)
            self.assertEqual((gui / 'public/brand/claw-touch-icon.png').read_bytes(), b'touch')
            self.assertNotIn('npx', execute.call_args.args[0])

    def test_engineering_entrypoints_cannot_regress_to_retired_shells(self):
        # Deployment has its own validation domain; this mainline invariant
        # applies only to engineering entrypoints.
        for relative in ('scripts', 'tests'):
            for suffix in ('*.ps1', '*.psm1'):
                self.assertEqual(list((ROOT / relative).rglob(suffix)), [], relative)
        for name in ('gate.sh', 'gate.ps1', 'win-gate-run.cmd'):
            self.assertFalse((ROOT / 'scripts' / name).exists())
        for workflow in (ROOT / '.github/workflows').glob('*.yml'):
            self.assertNotIn('shell: pwsh', workflow.read_text(encoding='utf-8'))
            self.assertNotIn('.ps1', workflow.read_text(encoding='utf-8'))
        for command in ('pwsh', 'powershell.exe', 'retired.ps1'):
            with self.subTest(command=command), self.assertRaises(ValueError):
                stress.PROCESS.execution_command([command])

    def test_deploy_image_hash_and_manual_ollama_failures(self):
        image_checker = next((ROOT / 'deploy').glob('*/tools/check-image.py'))
        spec = importlib.util.spec_from_file_location('image_check_fixture', image_checker)
        checker = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(checker)
        spec = importlib.util.spec_from_file_location('ollama_smoke_fixture', ROOT / 'tests/ollama/run_tests.py')
        ollama = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(ollama)
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as temporary:
            image = Path(temporary) / 'fixture.img.xz'
            image.write_bytes(b'fixture')
            import hashlib
            checksum = hashlib.sha256(b'fixture').hexdigest()
            sidecar = image.with_name(image.name + '.sha256')
            sidecar.write_text(checksum + '  fixture.img.xz\n', encoding='utf-8')
            self.assertEqual(checker.verify(image), checksum)
            sidecar.write_text('0'*64, encoding='utf-8')
            with self.assertRaises(ValueError):
                checker.verify(image)
        with mock.patch.object(ollama, 'request', return_value={'response': 'ok'}):
            self.assertTrue(ollama.run_case('test_basic_chat', 'http://fixture', 'fixture'))
            self.assertFalse(ollama.run_case('test_context', 'http://fixture', 'fixture'))
        with mock.patch.object(ollama, 'request', return_value=[{'response': 'token'}]):
            self.assertFalse(ollama.run_case('test_streaming', 'http://fixture', 'fixture'))
        with mock.patch.object(ollama, 'request', side_effect=[{}, {}, {'response': ''}]), \
             contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(ollama.main(['--test-name', 'test_basic_chat']), 1)


if __name__ == '__main__':
    unittest.main()
