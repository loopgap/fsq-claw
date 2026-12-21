"""Regression checks for the GUI acceptance preflight helper."""
import importlib.util
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[3]
SPEC = importlib.util.spec_from_file_location(
    'gui_acceptance_preflight', ROOT / 'scripts/gui-acceptance-preflight.py')
preflight = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(preflight)


def _build_pe(magic: int, subsystem: int, size: int = 65536) -> bytes:
    data = bytearray(size)
    data[0:2] = b'MZ'
    e_lfanew = 0x80
    data[0x3C:0x40] = e_lfanew.to_bytes(4, 'little')
    data[e_lfanew:e_lfanew + 4] = b'PE\0\0'
    optional = e_lfanew + 4 + 20
    data[optional:optional + 2] = magic.to_bytes(2, 'little')
    data[optional + 68:optional + 70] = subsystem.to_bytes(2, 'little')
    return bytes(data)


def _write_file(path: Path, data: bytes) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return path


class PeSubsystemTests(unittest.TestCase):
    def test_pe32_and_pe32plus_subsystem(self):
        with tempfile.TemporaryDirectory() as tmp:
            pe32 = _write_file(Path(tmp) / 'pe32.exe', _build_pe(0x10B, 2))
            pe32_plus = _write_file(Path(tmp) / 'pe32plus.exe', _build_pe(0x20B, 3))
            self.assertEqual(preflight.pe_subsystem(pe32), 2)
            self.assertEqual(preflight.pe_subsystem(pe32_plus), 3)

    def test_rejects_non_pe_and_bad_magic(self):
        with tempfile.TemporaryDirectory() as tmp:
            plain = _write_file(Path(tmp) / 'plain.bin', b'not a pe image' * 20)
            bad_magic = _write_file(Path(tmp) / 'bad.exe', _build_pe(0x1234, 2))
            self.assertIsNone(preflight.pe_subsystem(plain))
            self.assertIsNone(preflight.pe_subsystem(bad_magic))
            self.assertIsNone(preflight.pe_subsystem(Path(tmp) / 'missing.exe'))


class FreshnessTests(unittest.TestCase):
    def test_newer_exe_is_fresh(self):
        with tempfile.TemporaryDirectory() as tmp:
            source = _write_file(Path(tmp) / 'app.rs', b'fn main() {}')
            exe = _write_file(Path(tmp) / 'claw-gpui.exe', _build_pe(0x10B, 2))
            old = source.stat().st_mtime_ns - 1_000_000_000
            os.utime(source, ns=(old, old))
            self.assertEqual(preflight.freshness_issues(exe, [source]), [])

    def test_stale_when_source_is_newer(self):
        with tempfile.TemporaryDirectory() as tmp:
            source = _write_file(Path(tmp) / 'app.rs', b'fn main() {}')
            exe = _write_file(Path(tmp) / 'claw-gpui.exe', _build_pe(0x10B, 2))
            new = source.stat().st_mtime_ns + 1_000_000_000
            os.utime(exe, ns=(new - 2_000_000_000, new - 2_000_000_000))
            issues = preflight.freshness_issues(exe, [source])
            self.assertEqual(len(issues), 1)
            self.assertIn('stale', issues[0])

    def test_missing_exe_is_issue(self):
        with tempfile.TemporaryDirectory() as tmp:
            issues = preflight.freshness_issues(Path(tmp) / 'missing.exe', [])
            self.assertEqual(len(issues), 1)
            self.assertIn('missing', issues[0])


class SourcesForRepoTests(unittest.TestCase):
    def test_includes_gui_and_direct_dep_sources(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            src_dirs = [
                'crates/claw-gui/src', 'crates/claw-tools/src', 'crates/claw-runtime/src',
                'crates/claw-api/src', 'crates/claw-config/src', 'crates/claw-providers/src',
            ]
            files = [
                'crates/claw-gui/Cargo.toml', 'crates/claw-gui/build.rs',
                'crates/claw-tools/Cargo.toml', 'crates/claw-runtime/Cargo.toml',
                'crates/claw-api/Cargo.toml', 'crates/claw-config/Cargo.toml',
                'crates/claw-providers/Cargo.toml', 'Cargo.toml', 'Cargo.lock',
            ]
            for directory in src_dirs:
                _write_file(root / directory / 'lib.rs', b'x')
            for file in files:
                _write_file(root / file, b'x')
            expected = [*src_dirs, *files]
            sources = [s.relative_to(root).as_posix() for s in preflight.sources_for_repo(root)]
            self.assertEqual(sorted(sources), sorted(expected))

    def test_missing_dep_is_skipped(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_file(root / 'crates/claw-gui/src/app.rs', b'x')
            sources = preflight.sources_for_repo(root)
            self.assertTrue(all('claw-tools' not in str(s) for s in sources))


class CliPreflightTests(unittest.TestCase):
    def _layout(self, root: Path):
        source = _write_file(root / 'crates/claw-gui/src/app.rs', b'fn main() {}')
        exe = _write_file(root / 'target/release/claw-gpui.exe', _build_pe(0x10B, 2))
        return exe, source

    def test_manifest_append_and_unchanged_note(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            exe, source = self._layout(root)
            manifest = root / 'manifest.jsonl'
            first = preflight.main([
                'preflight', '--exe', str(exe), '--repo', str(root),
                '--manifest', str(manifest)])
            self.assertEqual(first, 0)
            second = preflight.main([
                'preflight', '--exe', str(exe), '--repo', str(root),
                '--manifest', str(manifest)])
            self.assertEqual(second, 0)
            rows = [json.loads(line) for line in manifest.read_text(encoding='utf-8').splitlines()]
            self.assertEqual(len(rows), 2)
            self.assertEqual(rows[0]['notes'], [])
            self.assertEqual(rows[1]['notes'], ['unchanged since line 1'])
            self.assertEqual(rows[1]['sha256'], preflight.file_sha256(exe))
            self.assertEqual(rows[1]['peSubsystem'], 2)

    def test_stale_exe_fails_preflight(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            exe, source = self._layout(root)
            new = source.stat().st_mtime_ns + 1_000_000_000
            os.utime(exe, ns=(new - 2_000_000_000, new - 2_000_000_000))
            manifest = root / 'manifest.jsonl'
            rc = preflight.main([
                'preflight', '--exe', str(exe), '--repo', str(root),
                '--manifest', str(manifest)])
            self.assertEqual(rc, 1)
            row = json.loads(manifest.read_text(encoding='utf-8').splitlines()[-1])
            self.assertEqual(row['rc'], 1)


class CliPostflightTests(unittest.TestCase):
    def test_refuses_outside_temp_and_removes_repo_tmp(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            safe_dir = root / '.tmp/clean-me'
            _write_file(safe_dir / 'stale.bin', b'x')
            exe = root / 'target/release/claw-gpui.exe'
            with patch.object(preflight, 'processes_using_exe', return_value=[]):
                refused = preflight.main([
                    'postflight', '--exe', str(exe), '--repo', str(root),
                    '--remove-dir', str(root)])
                self.assertEqual(refused, 1)
                self.assertTrue(root.exists())
                removed = preflight.main([
                    'postflight', '--exe', str(exe), '--repo', str(root),
                    '--remove-dir', str(safe_dir)])
                self.assertEqual(removed, 0)
                self.assertFalse(safe_dir.exists())


class ProcessMatchTests(unittest.TestCase):
    @unittest.skipUnless(os.name == 'nt', 'Windows executable paths and case folding')
    def test_matches_exact_path_only(self):
        payload = [
            {'ProcessId': 101, 'ExecutablePath': r'C:\app\claw-gpui.exe'},
            {'ProcessId': 102, 'ExecutablePath': r'c:\APP\claw-gpui.EXE'},
            {'ProcessId': 103, 'ExecutablePath': r'D:\other\claw-gpui.exe'},
        ]

        def fake_runner(command, capture_output=False, timeout=None):
            return Mock(returncode=0, stdout=json.dumps(payload))

        pids = preflight.processes_using_exe(r'C:\app\claw-gpui.exe', runner=fake_runner)
        self.assertEqual(pids, [101, 102])

    @unittest.skipIf(os.name == 'nt', 'POSIX /proc executable matching')
    def test_posix_matches_exact_path_only(self):
        with tempfile.TemporaryDirectory() as tmp:
            matching = Path(tmp) / 'claw-gpui'
            other = Path(tmp) / 'other' / 'claw-gpui'
            other.parent.mkdir()
            rows = [(101, str(matching)), (102, str(other))]
            with patch.object(preflight, '_posix_processes', return_value=rows):
                pids = preflight.processes_using_exe(matching)
            self.assertEqual(pids, [101])


if __name__ == '__main__':
    unittest.main()
