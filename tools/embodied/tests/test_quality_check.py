"""Focused contract tests for the Python quality coordinator."""
import importlib.util
import datetime as dt
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import socket
import stat
import subprocess
import sys
import tempfile
import unittest
from types import SimpleNamespace
from unittest import mock

ROOT = Path(__file__).resolve().parents[3]
SPEC = importlib.util.spec_from_file_location("quality_check", ROOT / "scripts/quality-check.py")
quality_check = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(quality_check)


class QualityCheckTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        # A standalone test run can precede the coordinator's directory setup.
        for parent in (ROOT / ".tmp/quality", ROOT / ".sisyphus/evidence"):
            quality_check.assert_no_reparse_chain(parent)
            parent.mkdir(parents=True, exist_ok=True)

    def test_source_snapshot_preserves_mainline_shape_and_detects_same_status_content_drift(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / 'source.py'
            source.write_text('first', encoding='utf-8')
            responses = {
                ('ls-files', '--cached', '--others', '--exclude-standard', '-z'): b'source.py\0',
                ('rev-parse', 'HEAD'): b'current-head\n',
                ('status', '--short', '--branch'): b'## branch\n M source.py\n',
                ('ls-files', '--stage', '-z'): b'index-record\0',
            }
            with mock.patch.object(quality_check.subprocess, 'check_output',
                                   side_effect=lambda command, **_: responses[tuple(command[1:])]):
                before = quality_check.source_snapshot(root)
                source.write_text('second', encoding='utf-8')
                after = quality_check.source_snapshot(root)
            self.assertEqual(set(before), {'head', 'status', 'indexEntriesSha256', 'sources'})
            self.assertEqual(before['head'], 'current-head')
            self.assertEqual(before['status'], after['status'])
            self.assertEqual(before['indexEntriesSha256'], after['indexEntriesSha256'])
            self.assertNotEqual(quality_check.source_snapshot_digest(before), quality_check.source_snapshot_digest(after))
            self.assertEqual(quality_check.source_snapshot_digest(before),
                             quality_check.source_snapshot_digest(dict(reversed(list(before.items())))))

    def test_repository_assessment_requires_complete_stable_source_snapshots(self):
        initial = quality_check.snapshot()
        initial.update(dirty=False, dirtyEntryCount=0, stable=True, sourceSnapshotContentSha256='a' * 64)
        self.assertTrue(quality_check.repository_assessment(initial, dict(initial), [])['stable'])
        for digest in (None, '', 'not-a-hash', 'b' * 64):
            with self.subTest(digest=digest):
                assessment = quality_check.repository_assessment(
                    initial, dict(initial, sourceSnapshotContentSha256=digest), [])
                self.assertFalse(assessment['stable'])
                self.assertFalse(assessment['sourceSnapshotStable'])

    def test_source_snapshot_rejects_failed_git_capture(self):
        with mock.patch.object(quality_check.subprocess, 'check_output',
                               side_effect=subprocess.CalledProcessError(1, ['git', 'ls-files'])):
            with self.assertRaisesRegex(ValueError, 'repository source identity'):
                quality_check.source_snapshot(ROOT)

    def test_evidence_capacity_counts_payload_and_rejects_links_and_scan_errors(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.sisyphus/evidence') as directory:
            root = Path(directory)
            (root / 'nested').mkdir()
            payload = root / 'nested' / 'receipt.json'
            payload.write_bytes(b'12345')
            self.assertEqual(quality_check.evidence_bytes(root), 5)
            with mock.patch.object(quality_check, 'is_reparse_point',
                                   side_effect=lambda path: Path(path) == payload):
                with self.assertRaisesRegex(ValueError, 'reparse point'):
                    quality_check.evidence_bytes(root)
            with mock.patch.object(Path, 'iterdir', side_effect=OSError('scan failed')):
                with self.assertRaisesRegex(OSError, 'scan failed'):
                    quality_check.evidence_bytes(root)
            original = Path.lstat
            with mock.patch.object(quality_check, 'is_reparse_point', return_value=False), \
                 mock.patch.object(Path, 'lstat', autospec=True, side_effect=lambda path: (
                    os.stat_result((stat.S_IFIFO, 0, 0, 0, 0, 0, 0, 0, 0, 0))
                    if path == payload else original(path))):
                with self.assertRaisesRegex(ValueError, 'unsupported special file'):
                    quality_check.evidence_bytes(root)

    def test_evidence_capacity_ignores_socket_reparse_nodes_before_link_checks(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.sisyphus/evidence') as directory:
            root = Path(directory)
            (root / 'receipt.json').write_bytes(b'12345')
            unix_socket = root / 'agent.sock'
            windows_socket = root / 'agent-windows.sock'
            unix_socket.touch()
            windows_socket.touch()
            original_lstat = Path.lstat
            socket_info = os.stat_result((stat.S_IFSOCK, 0, 0, 0, 0, 0, 0, 0, 0, 0))
            reparse_flag = getattr(stat, 'FILE_ATTRIBUTE_REPARSE_POINT', 0x400)
            windows_socket_info = SimpleNamespace(
                st_mode=stat.S_IFREG | 0o666,
                st_file_attributes=reparse_flag,
                st_reparse_tag=quality_check.IO_REPARSE_TAG_AF_UNIX)

            def lstat(path):
                if path == unix_socket:
                    return socket_info
                if path == windows_socket:
                    return windows_socket_info
                return original_lstat(path)

            with mock.patch.object(Path, 'lstat', autospec=True, side_effect=lstat), \
                 mock.patch.object(quality_check, 'is_reparse_point',
                                   side_effect=lambda path: Path(path) in (unix_socket, windows_socket)) as reparse_check:
                self.assertEqual(quality_check.evidence_bytes(root), 5)
            checked_paths = [call.args[0] for call in reparse_check.call_args_list]
            self.assertNotIn(unix_socket, checked_paths)
            self.assertNotIn(windows_socket, checked_paths)

            other_reparse = root / 'other-reparse.sock'
            other_reparse.touch()
            other_reparse_info = SimpleNamespace(
                st_mode=stat.S_IFREG | 0o666,
                st_file_attributes=reparse_flag,
                st_reparse_tag=quality_check.IO_REPARSE_TAG_AF_UNIX ^ 1)

            def lstat_with_other_tag(path):
                if path == other_reparse:
                    return other_reparse_info
                return lstat(path)

            with mock.patch.object(Path, 'lstat', autospec=True, side_effect=lstat_with_other_tag), \
                 mock.patch.object(quality_check, 'is_reparse_point',
                                   side_effect=lambda path: Path(path) in (unix_socket, windows_socket,
                                                                          other_reparse)) as reparse_check:
                with self.assertRaisesRegex(ValueError, 'reparse point'):
                    quality_check.evidence_bytes(root)
            self.assertIn(other_reparse, [call.args[0] for call in reparse_check.call_args_list])

    def test_evidence_capacity_requires_reparse_flag_for_windows_socket_tag(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.sisyphus/evidence') as directory:
            root = Path(directory)
            tagged_file = root / 'regular-file-without-reparse-attribute'
            tagged_file.touch()
            original_lstat = Path.lstat
            tag_only_info = SimpleNamespace(
                st_mode=stat.S_IFREG | 0o666,
                st_size=7,
                st_reparse_tag=quality_check.IO_REPARSE_TAG_AF_UNIX)

            def lstat(path):
                if path == tagged_file:
                    return tag_only_info
                return original_lstat(path)

            with mock.patch.object(Path, 'lstat', autospec=True, side_effect=lstat):
                self.assertEqual(quality_check.evidence_bytes(root), 7)

    @unittest.skipUnless(sys.platform.startswith('linux'), 'historical Unix socket fixture')
    def test_evidence_capacity_preserves_socket_and_cargo_target_remains_strict(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.sisyphus/evidence') as directory:
            root = Path(directory)
            (root / 'receipt.json').write_bytes(b'12345')
            address = root / 'agent.sock'
            with socket.socket(socket.AF_UNIX) as fixture:
                fixture.bind(str(address))
                self.assertEqual(quality_check.evidence_bytes(root), 5)
                with self.assertRaisesRegex(ValueError, 'special file'):
                    quality_check._TARGET.measure(root)
                report = {'runId': '20261208-123456123-0123456789abcdef0123456789abcdef'}
                with mock.patch.object(quality_check, 'markdown', return_value='report\n'):
                    paths = quality_check.write_report(report, root)
                self.assertTrue(all(path.is_file() for path in paths))
                self.assertTrue(stat.S_ISSOCK(address.lstat().st_mode))
            with tempfile.TemporaryDirectory() as external:
                destination = root / 'linked'
                destination.symlink_to(external, target_is_directory=True)
                with self.assertRaisesRegex(ValueError, 'reparse point'):
                    quality_check.evidence_bytes(root)

    def test_evidence_publication_enforces_payload_capacity(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.sisyphus/evidence') as directory:
            root = Path(directory)
            report = {'runId': '20261208-123456123-0123456789abcdef0123456789abcdef'}
            with mock.patch.object(quality_check, 'markdown', return_value='report\n'), \
                 mock.patch.object(quality_check, 'evidence_bytes',
                                   return_value=quality_check.EVIDENCE_BUDGET_BYTES):
                with self.assertRaisesRegex(ValueError, f'{quality_check.EVIDENCE_BUDGET_MIB} MiB'):
                    quality_check.write_report(report, root)
            self.assertEqual(list(root.iterdir()), [])

    def test_plan_results_preserve_exact_inventory_and_terminal_statuses(self):
        steps = [
            {"Name": "first", "Stage": "quick", "Category": "Software", "Required": True},
            {"Name": "second", "Stage": "workspace", "Category": "Maintainability", "Required": False},
        ]
        plan = {"steps": steps}
        rows = [dict(steps[0], Status="Pass"), dict(steps[1], Status="NotRun")]
        quality_check.validate_plan_results(plan, rows)
        quality_check.validate_plan_results(plan, [dict(rows[0], Status="Fail"), rows[1]])
        invalid = {
            "missing": rows[:1],
            "duplicate": [rows[0], rows[0]],
            "extra": [*rows, rows[1]],
            "reordered": list(reversed(rows)),
            "name": [dict(rows[0], Name="replacement"), rows[1]],
            "stage": [dict(rows[0], Stage="core"), rows[1]],
            "category": [dict(rows[0], Category="Security"), rows[1]],
            "required": [dict(rows[0], Required=False), rows[1]],
            "non_boolean_required": [dict(rows[0], Required=1), rows[1]],
            "running": [dict(rows[0], Status="Running"), rows[1]],
        }
        for case, actual in invalid.items():
            with self.subTest(case=case), self.assertRaises(ValueError):
                quality_check.validate_plan_results(plan, actual)

    def test_plan_only_uses_catalog_without_running_gates(self):
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(quality_check.main(["--stage", "quick", "--plan-only"]), 0)
        plan = quality_check._PLAN.plan(ROOT, "quick", quality_check.context(quality_check.parse_args(["--stage", "quick"])))
        self.assertEqual(plan["selectedStages"], ["quick"])
        self.assertEqual([item["Name"] for item in plan["selectedSteps"]], ["check-runtime", "check-tui"])

    def test_list_stages(self):
        self.assertEqual(quality_check.main(["--stage", "quick", "--list-stages"]), 0)

    def test_not_run_row_is_explicit(self):
        row = quality_check.not_run({"Stage": "workspace", "Category": "Software", "Name": "gate",
                                     "Command": ["true"], "Required": True}, "stage not selected")
        self.assertEqual(row["Status"], "NotRun")
        self.assertEqual(row["ExitCode"], None)
        self.assertEqual(row["Note"], "stage not selected")

    def test_cli_plan_only_json(self):
        python = Path(sys.executable)
        result = subprocess.run([str(python), "-B", str(ROOT / "scripts/quality-check.py"),
                                 "--stage", "quick", "--plan-only"], cwd=ROOT,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                text=True, encoding="utf-8", check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        payload = json.loads(result.stdout)
        self.assertEqual(payload["selectedStages"], ["quick"])

    def test_from_external_directory_plan_and_gate_use_repository_root(self):
        python = Path(sys.executable)
        with tempfile.TemporaryDirectory(dir=ROOT / ".tmp") as directory:
            work = Path(directory)
            plan = subprocess.run(
                [str(python), "-B", str(ROOT / "scripts/quality-check.py"), "--stage", "quick", "--plan-only"],
                cwd=work, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                text=True, encoding="utf-8", check=False,
            )
            self.assertEqual(plan.returncode, 0, plan.stderr)
            self.assertEqual(json.loads(plan.stdout)["selectedStages"], ["quick"])

            log = work / "gate.log"
            fixture = [sys.executable, "-B", "-c", "import os; print(os.getcwd())"]
            previous = Path.cwd()
            try:
                os.chdir(work)
                row = quality_check.run_gate(
                    {"Stage": "hygiene", "Category": "Maintainability", "Name": "cwd-fixture",
                     "Command": fixture, "Required": False, "RequireTestExecution": False,
                     "TestFramework": "Unittest", "Note": ""}, log,
                )
            finally:
                os.chdir(previous)
            self.assertEqual(row["Status"], "Pass")
            self.assertEqual(Path(log).read_text(encoding="utf-8").strip(), str(ROOT))

    def test_removed_report_switch_is_rejected(self):
        with self.assertRaises(SystemExit):
            quality_check.parse_args(["--report"])

    def test_stage_is_normalized_before_planning_and_verdict(self):
        self.assertEqual(quality_check.parse_args(["--stage", "ALL"]).stage, "all")

    def test_run_id_matches_existing_retention_and_evidence_pattern(self):
        value = quality_check.new_run_id(
            dt.datetime(2026, 12, 7, 12, 34, 56, 123456, tzinfo=dt.timezone.utc),
            "0123456789abcdef0123456789abcdef",
        )
        self.assertEqual(value, "20261207-123456123-0123456789abcdef0123456789abcdef")
        self.assertRegex(value, quality_check.RUN_ID)

    def test_managed_paths_reject_escape_and_reparse_components(self):
        with self.assertRaisesRegex(ValueError, "managed repository path"):
            quality_check.resolve_managed_path(ROOT.parent / "outside", ".sisyphus/evidence", "ReportDir")
        linked = ROOT / ".tmp" / "quality" / "linked"
        with self.assertRaisesRegex(ValueError, "reparse point"):
            quality_check.resolve_managed_path(
                linked, ".tmp/quality", "LogDir",
                reparse_check=lambda path: Path(path) == linked,
            )

    def test_second_report_publish_failure_rolls_back_first_file_and_temps(self):
        with tempfile.TemporaryDirectory(dir=ROOT / ".sisyphus/evidence") as directory:
            target = Path(directory)
            report = {"schemaVersion": 2, "runId": "20261207-123456123-0123456789abcdef0123456789abcdef",
                      "status": "UNVERIFIED", "stage": "all", "score": None,
                      "runStartedUtc": "2026-12-07T00:00:00Z", "generatedUtc": "2026-12-07T00:01:00Z",
                      "repository": {"stable": False, "root": "", "commit": "", "dirty": True,
                                     "finalDirty": True},
                      "options": {"inContainer": False, "containerImage": None},
                      "evidenceCoverage": 0, "evidencedGates": 0, "applicableGates": 1,
                      "localGateVerified": False, "lockfileComparisons": [], "categories": [],
                      "gates": [], "toolchain": {}}
            real_link = os.link
            calls = 0

            def fail_second(source, destination):
                nonlocal calls
                calls += 1
                if calls == 2:
                    raise OSError("injected second publish failure")
                return real_link(source, destination)

            with self.assertRaisesRegex(OSError, "second publish"):
                quality_check.write_report(report, target, publish_link=fail_second)
            self.assertEqual(list(target.glob("quality-check-*.json")), [])
            self.assertEqual(list(target.glob("quality-check-*.md")), [])
            self.assertEqual(list(target.glob("*.tmp")), [])

    def test_report_publisher_refuses_to_replace_existing_receipt(self):
        with tempfile.TemporaryDirectory(dir=ROOT / ".sisyphus/evidence") as directory:
            target = Path(directory)
            run_id = "20261207-123456123-0123456789abcdef0123456789abcdef"
            existing = target / f"quality-check-{run_id}.json"
            existing.write_text("preserve", encoding="utf-8")
            report = {"runId": run_id, "status": "UNVERIFIED", "stage": "all", "score": None,
                      "runStartedUtc": "2026-12-07T00:00:00Z", "generatedUtc": "2026-12-07T00:01:00Z",
                      "repository": {"stable": False, "root": "", "commit": "", "dirty": True,
                                     "finalDirty": True},
                      "options": {"inContainer": False, "containerImage": None},
                      "evidenceCoverage": 0, "evidencedGates": 0, "applicableGates": 1,
                      "localGateVerified": False, "lockfileComparisons": [], "categories": [],
                      "gates": [], "toolchain": {}}
            with self.assertRaises(FileExistsError):
                quality_check.write_report(report, target)
            self.assertEqual(existing.read_text(encoding="utf-8"), "preserve")

    def test_windows_gnu_context_requires_exact_installed_toolchain(self):
        def installed(command):
            return {"Command": "rustup toolchain list", "ExitCode": 0,
                    "Output": "stable-x86_64-pc-windows-msvc\n1.100.1-x86_64-pc-windows-gnu (default)"}

        args = quality_check.parse_args(["--stage", "quick"])
        self.assertTrue(quality_check.context(args, platform="windows", runner=installed)["windowsGnu"])

        def nearby_version(command):
            return {"Command": "rustup toolchain list", "ExitCode": 0,
                    "Output": "1.100.10-x86_64-pc-windows-gnu"}

        self.assertFalse(quality_check.context(args, platform="windows", runner=nearby_version)["windowsGnu"])
        self.assertFalse(quality_check.context(args, platform="linux", runner=installed)["windowsGnu"])

        def retired_toolchain(command):
            return {"Command": "rustup toolchain list", "ExitCode": 0,
                    "Output": "1.99.1-x86_64-pc-windows-gnu (default)"}

        self.assertFalse(quality_check.context(args, platform="windows", runner=retired_toolchain)["windowsGnu"])

    def test_fixed_python_resolver_validates_actual_interpreter_version(self):
        with tempfile.TemporaryDirectory(dir=ROOT / ".tmp") as directory:
            executable = Path(directory) / "python.exe"
            executable.write_bytes(b"fixture")
            calls = []

            def runner(command):
                calls.append(command)
                if command == ["uv", "--version"]:
                    return {"Command": "uv --version", "ExitCode": 0,
                            "Output": "uv 0.13.15 (316c827e0 2026-11-03 x86_64-pc-windows-msvc)"}
                if command[1:3] == ["python", "find"]:
                    return {"Command": "uv python find", "ExitCode": 0, "Output": str(executable)}
                return {"Command": "python --version", "ExitCode": 0, "Output": "Python 3.15.3"}

            resolved, evidence = quality_check.resolve_pinned_python("3.15.3", uv="uv", runner=runner)
            self.assertEqual(resolved, str(executable.resolve()))
            self.assertEqual(evidence["Output"], "Python 3.15.3")
            self.assertEqual(calls[0], ["uv", "--version"])
            self.assertEqual(calls[1], ["uv", "python", "find", "--no-project", "--managed-python",
                                        "--no-python-downloads", "--offline", "3.15.3"])

            def wrong_version(command):
                if command == ["uv", "--version"]:
                    return {"Command": "uv --version", "ExitCode": 0, "Output": "uv 0.13.15"}
                if command[1:3] == ["python", "find"]:
                    return {"Command": "uv python find", "ExitCode": 0, "Output": str(executable)}
                return {"Command": "python --version", "ExitCode": 0, "Output": "Python 3.15.10"}

            resolved, evidence = quality_check.resolve_pinned_python("3.15.3", uv="uv", runner=wrong_version)
            self.assertIsNone(resolved)
            self.assertEqual(evidence["ExitCode"], 1)

        with mock.patch.object(quality_check.shutil, "which", return_value=None):
            resolved, evidence = quality_check.resolve_pinned_python("3.15.3", uv=None)
        self.assertIsNone(resolved)
        self.assertEqual(evidence["ExitCode"], 127)

    def test_uv_pin_accepts_official_build_suffix_but_rejects_patch_prefix(self):
        self.assertTrue(quality_check.uv_version_matches("uv 0.13.15 (hash 2026-11-03 x86_64-pc-windows-msvc)"))
        self.assertFalse(quality_check.uv_version_matches("uv 0.13.150"))
        self.assertFalse(quality_check.uv_version_matches("uv 0.13.15\nother output"))

    def test_python_embodied_command_uses_one_resolved_interpreter(self):
        step = {"Command": ["uv", "run", "--no-project", "--offline", "--no-python-downloads",
                             "--python", "3.15.3", "python", "-B", "-m", "unittest"]}
        self.assertEqual(quality_check.pinned_python_command(step, "C:/uv/python.exe", "3.15.3"),
                         ["C:/uv/python.exe", "-B", "-m", "unittest"])
        self.assertEqual(quality_check.pinned_python_command(step, None, "3.15.3"), step["Command"])

    def test_cancelled_gate_stops_following_selected_gates(self):
        plan = {"steps": [
            {"Stage": "hygiene", "Category": "Maintainability", "Name": f"gate-{index}",
             "Command": ["python", "-c", "pass"], "Required": True,
             "RequireTestExecution": False, "TestFramework": "Unittest", "Note": ""}
            for index in range(3)], "selectedStages": ["hygiene"], "attributions": {}}
        args = quality_check.parse_args(["--stage", "hygiene"])
        initial = quality_check.snapshot()
        row = {"Stage": "hygiene", "Category": "Maintainability", "Name": "gate-0",
               "Required": True, "Status": "Fail", "ExitCode": 130, "LogTruncated": False}
        with mock.patch.object(quality_check, "run_gate", return_value=row) as run_gate, \
             mock.patch.object(quality_check, "with_repository", side_effect=lambda value, _: value):
            rows, cancelled = quality_check.run_plan(plan, "20261207-123456123-0123456789abcdef0123456789abcdef",
                                                     initial, ROOT / ".tmp", args)
        self.assertEqual(run_gate.call_count, 1)
        self.assertEqual(cancelled, 130)
        self.assertEqual([value["Status"] for value in rows], ["Fail", "NotRun", "NotRun"])
        self.assertTrue(all(value["Note"] == "run cancelled before this gate started" for value in rows[1:]))

    def test_container_image_proof_reaches_verifier_without_docker(self):
        step = dict(Stage="hygiene", Category="Maintainability", Name="verify-image-pin",
                    Command=[sys.executable, "-B", "scripts/verification-image.py"],
                    Required=True)
        plan = dict(steps=[step], selectedStages=["hygiene"], attributions={})
        args = quality_check.parse_args(["--stage", "hygiene"])
        keys = ("CLAW_VERIFY_IMAGE_PROOF", "CLAW_VERIFY_IMAGE_PROOF_SHA256", "CLAW_VERIFY_RUN_TOKEN")
        for supplied, status in (({}, "NotRun"), ({keys[0]: "/run/fsq-claw-image-proof.json"}, "Fail"),
                                 (dict(zip(keys, ("/run/fsq-claw-image-proof.json", "a" * 64, "b" * 32))), "Pass")):
            environment = {key: value for key, value in os.environ.items() if key not in keys}
            environment.update(CLAW_VERIFY="1", **supplied)
            result = dict(step, Status=status, ExitCode=0 if status == "Pass" else 1)
            with self.subTest(supplied=supplied), mock.patch.object(os, "environ", environment), \
                    mock.patch.object(quality_check.shutil, "which", return_value=None), \
                    mock.patch.object(quality_check, "run_gate", return_value=result) as run_gate, \
                    mock.patch.object(quality_check, "with_repository", side_effect=lambda row, _: row):
                rows, _ = quality_check.run_plan(plan, "image-proof-test", {}, ROOT / ".tmp", args)
            self.assertEqual(rows[0]["Status"], status)
            self.assertEqual(run_gate.call_count, int(bool(supplied)))

    def test_attribution_propagates_failure_and_refuses_truncated_or_unproven_logs(self):
        step = {"Stage": "hardware", "Category": "HardwareContract", "Name": "contract",
                "Command": ["cargo", "test", "-p", "demo"], "Required": True}
        spec = {"SourceGate": "source", "SectionKind": "unittests src/lib.rs",
                "SectionBin": "demo", "Filter": None, "RequiredTests": []}
        initial = quality_check.snapshot()
        source_repository = {"root": str(ROOT), "commit": "a" * 40, "dirty": False,
                             "dirtyEntryCount": 0, "lockfiles": [], "stable": True}
        failed_source = {"Name": "source", "Status": "Fail", "ExitCode": 1, "DurationMs": 10,
                         "LogTruncated": False, "LogPath": "unused", "LogSha256": "x", "LogBytes": 1,
                         "postRepository": source_repository}
        with mock.patch.object(quality_check, "with_repository",
                               side_effect=AssertionError("attribution must reuse source snapshot")):
            failed = quality_check.attributed(step, spec, [failed_source], "run", initial)
            self.assertEqual(failed["Status"], "Fail")
            self.assertIn("source gate failed", failed["Note"])
            self.assertIs(failed["postRepository"], source_repository)
            truncated = dict(failed_source, Status="Pass", LogTruncated=True)
            self.assertIsNone(quality_check.attributed(step, spec, [truncated], "run", initial))

            missing_snapshot = dict(failed_source, postRepository=None)
            self.assertIsNone(quality_check.attributed(step, spec, [missing_snapshot], "run", initial))

            with tempfile.TemporaryDirectory(dir=ROOT / ".tmp") as directory:
                log = Path(directory) / "source.log"
                log.write_text("unrelated output\n", encoding="utf-8")
                unproven = dict(failed_source, Status="Pass", LogTruncated=False, LogPath=str(log))
                self.assertIsNone(quality_check.attributed(step, spec, [unproven], "run", initial))

    def test_attribution_runs_contract_when_source_log_sha256_has_drifted(self):
        source_step = {"Stage": "workspace", "Category": "Software", "Name": "source",
                       "Command": ["cargo", "test", "-p", "demo"], "Required": True,
                       "RequireTestExecution": True, "TestFramework": "Cargo"}
        contract_step = {"Stage": "recovery", "Category": "Recovery", "Name": "contract",
                         "Command": ["cargo", "test", "-p", "demo", "--lib", "parent_case"],
                         "Required": True, "RequireTestExecution": True, "TestFramework": "Cargo"}
        plan = {"steps": [source_step, contract_step], "selectedStages": ["workspace", "recovery"],
                "attributions": {"contract": {"SourceGate": "source", "SectionKind": "tests/parent.rs",
                                                "SectionBin": "parent", "Filter": None,
                                                "RequiredTests": ["parent_case"]}}}
        args = quality_check.parse_args(["--stage", "all"])
        source_repository = {"root": str(ROOT), "commit": "a" * 40, "dirty": False,
                             "dirtyEntryCount": 0, "lockfiles": [], "stable": True}
        original_log = b"registered source log before mutation\n"
        changed_log = ("    Running tests/parent.rs (target/debug/deps/parent-fixture)\n"
                       "running 1 test\n"
                       "test parent_case ... diagnostic=value\n"
                       "ok\n"
                       "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n").encode()

        with tempfile.TemporaryDirectory(dir=ROOT / ".tmp") as directory:
            log = Path(directory) / "source.log"
            log.write_bytes(original_log)
            recorded_sha256 = hashlib.sha256(log.read_bytes()).hexdigest()
            log.write_bytes(changed_log)
            self.assertEqual(quality_check._EVIDENCE.test_section_evidence(
                changed_log.decode().splitlines(), "tests/parent.rs", "parent",
                required_tests=["parent_case"])["MissingTests"], [])

            source_row = dict(source_step, Status="Pass", ExitCode=0, LogTruncated=False,
                              LogPath=str(log), LogSha256=recorded_sha256, LogBytes=len(original_log),
                              postRepository=source_repository)
            contract_row = dict(contract_step, Status="Pass", ExitCode=0, LogTruncated=False,
                                LogPath=str(log), LogSha256=hashlib.sha256(changed_log).hexdigest(),
                                LogBytes=len(changed_log), postRepository=source_repository)
            with mock.patch.object(quality_check, "run_gate", side_effect=[source_row, contract_row]) as run_gate, \
                    mock.patch.object(quality_check, "with_repository", side_effect=lambda row, _: row):
                rows, cancelled = quality_check.run_plan(
                    plan, "20261212-123456123-0123456789abcdef0123456789abcdef",
                    quality_check.snapshot(), ROOT / ".tmp", args)

        self.assertIsNone(cancelled)
        self.assertEqual([row["Name"] for row in rows], ["source", "contract"])
        self.assertEqual([call.args[0]["Name"] for call in run_gate.call_args_list], ["source", "contract"])
        self.assertEqual(rows[1]["Status"], "Pass")
        self.assertNotIn("own command not re-executed", rows[1].get("Note", ""))

    def test_aborted_receipt_records_remaining_not_run_gates(self):
        for name, system, release, machine in (("windows", "Windows", "11", "AMD64"),
                    ("linux", "Linux", "6.6.87.2-microsoft-standard-WSL2", "x86_64"),
                    ("macos", "Darwin", "25.0.0", "arm64")):
            with self.subTest(platform=name), \
                 tempfile.TemporaryDirectory(dir=ROOT / ".sisyphus/evidence") as directory, \
                 mock.patch("platform.system", return_value=system), \
                 mock.patch("platform.release", return_value=release), \
                 mock.patch("platform.machine", return_value=machine), \
                 mock.patch.dict(os.environ, {"CLAW_VERIFY": "0", "CLAW_VERIFY_IMAGE": ""}):
                run_id = "20261207-123456123-0123456789abcdef0123456789abcdef"
                row = {"Stage": "hygiene", "Name": "gate", "Required": True,
                       "Status": "NotRun", "ExitCode": None}
                receipt = quality_check.write_aborted(Path(directory), run_id, "all", "2026-12-07T00:00:00Z",
                                                      [row], "interrupted", platform_name=name)
                result = json.loads(receipt.read_text(encoding="utf-8"))
                self.assertFalse(result["completed"])
                self.assertTrue(result["aborted"])
                self.assertEqual(result["status"], "ABORTED")
                self.assertEqual(result["gates"][0]["Status"], "NotRun")
                self.assertEqual(result["execution"], {"platform": name, "system": system,
                                 "kernelRelease": release, "machine": machine,
                                 "inContainer": False, "containerImage": None})

    def test_schema2_report_preserves_existing_fixture_fields_and_unavailable_cache_is_not_run(self):
        fixture_path = ROOT / "tests/fixtures/quality-report-schema2.json"
        fixture = json.loads(fixture_path.read_text(encoding="utf-8"))
        args = quality_check.parse_args(["--stage", "all"])
        args.python_version = "3.15.3"
        report_info = {"requestedPath": ".sisyphus/evidence", "resolvedPath": str(ROOT / ".sisyphus/evidence"),
                       "managedRoot": str(ROOT / ".sisyphus/evidence"), "path": ROOT / ".sisyphus/evidence"}
        log_info = {"requestedPath": ".tmp/quality", "resolvedPath": str(ROOT / ".tmp/quality"),
                    "managedRoot": str(ROOT / ".tmp/quality"), "path": ROOT / ".tmp/quality"}
        sample = quality_check.snapshot()
        assessment = {"rootIdentityStable": True, "commitStable": True, "cleanStateStable": True,
                      "lockfilesStable": True, "gateStatesStable": True, "stable": True,
                      "lockfileComparisons": quality_check.lockfile_comparisons(sample, sample)}
        assessed = {"status": "UNVERIFIED", "score": None, "localGateVerified": False,
                    "evidenceCoverage": 100, "evidencedGateCount": 1, "requiredGateCount": 1,
                    "categories": []}
        ctx = {"platform": "linux", "windowsGnu": False}
        with mock.patch("platform.system", return_value="Linux"), \
             mock.patch("platform.release", return_value="6.6.87.2-microsoft-standard-WSL2"), \
             mock.patch("platform.machine", return_value="x86_64"), \
             mock.patch.dict(os.environ, {"CLAW_VERIFY": "1", "CLAW_VERIFY_IMAGE": "fixture-image"}):
            report = quality_check.build_report("20261207-123456123-0123456789abcdef0123456789abcdef",
                    "2026-12-07T00:00:00Z", "2026-12-07T00:01:00Z", "2026-12-07T00:01:01Z",
                    "all", args, report_info, log_info, log_info["path"], sample, sample,
                    assessment, {"uv": {"Command": "uv --version", "ExitCode": 127, "Output": "unavailable"}},
                    False, "rust mismatch", False, "python mismatch", False,
                    assessed, [], ROOT, ctx)
        self.assertEqual(set(report), set(fixture['requiredTopLevelKeys']) | {'execution'})
        self.assertEqual(report["execution"], {"platform": "linux", "system": "Linux",
                         "kernelRelease": "6.6.87.2-microsoft-standard-WSL2", "machine": "x86_64",
                         "inContainer": True, "containerImage": "fixture-image"})
        rendered = quality_check.markdown(report)
        self.assertIn("Execution location: container (CLAW_VERIFY=1, image: fixture-image)", rendered)
        self.assertIn("Execution platform: `linux` (Linux), kernel `6.6.87.2-microsoft-standard-WSL2`, machine `x86_64`",
                      rendered)
        for name, keys in fixture['requiredObjectKeys'].items():
            additions = ({'uvVersionMatches', 'windowsGnuToolchain', 'allowCacheOverBudget'} if name == 'options'
                         else {'sourceSnapshotContentSha256', 'finalSourceSnapshotContentSha256', 'sourceSnapshotStable',
                               'gatedFingerprint', 'finalGatedFingerprint', 'gatedFingerprintStable', 'gatedInputs',
                               'gatedDirtyPaths', 'lockfileHash', 'imageToolchainPin'}
                         if name == 'repository' else set())
            self.assertEqual(set(report[name]), set(keys) | additions, name)
        self.assertFalse(report['repository']['sourceSnapshotStable'])
        self.assertIsNone(report['repository']['sourceSnapshotContentSha256'])
        self.assertIs(report['options']['uvVersionMatches'], False)
        self.assertIs(report['options']['windowsGnuToolchain'], False)
        self.assertEqual(report["provenance"]["cargoTarget"]["status"], "NotRun")
        self.assertIsNone(report["paths"]["cargoTargetDir"])

    def test_retention_preserves_operator_files_newest_twenty_and_recent_union(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.sisyphus/evidence') as report_directory, \
             tempfile.TemporaryDirectory(dir=ROOT / '.tmp/quality') as log_directory:
            reports, logs = Path(report_directory), Path(log_directory)
            current = dt.datetime(2026, 12, 7, tzinfo=dt.timezone.utc)
            old_time = (current - dt.timedelta(days=30)).timestamp()
            for number in range(23):
                run_id = f'20261101-123456123-{number:032x}'
                for suffix in ('json', 'md'):
                    path = reports / f'quality-check-{run_id}.{suffix}'
                    path.write_text('{}', encoding='utf-8')
                    os.utime(path, (old_time + number, old_time + number))
                path = logs / run_id
                path.mkdir()
                (path / 'gate.log').write_text('fixture', encoding='utf-8')
                os.utime(path, (old_time + number, old_time + number))
            operator = reports / 'operator-report.json'
            operator.write_text('{}', encoding='utf-8')
            os.utime(operator, (old_time, old_time))
            quality_check.prune_owned_artifacts(reports, logs, 'unused', current)
            self.assertEqual(len(list(reports.glob('quality-check-*.json'))), 20)
            self.assertEqual(len(list(logs.iterdir())), 20)
            self.assertTrue(operator.exists())

    def test_toolchain_version_match_rejects_rust_patch_prefix_collision(self):
        valid = {
            "uv": {"Command": "uv --version", "ExitCode": 0, "Output": "uv 0.13.15"},
            "rustc": {"Command": "rustc --version --verbose", "ExitCode": 0,
                      "Output": "rustc 1.100.1 (abc12345 2026-01-01)\ncommit-hash: abc123456789"},
            "cargo": {"Command": "cargo --version", "ExitCode": 0, "Output": "cargo 1.100.1 (abc12345 2026-01-01)"},
            "rustfmt": {"Command": "cargo fmt --version", "ExitCode": 0, "Output": "rustfmt 1.10.0-stable (abc123456789 2026-01-01)"},
            "clippy": {"Command": "cargo clippy --version", "ExitCode": 0, "Output": "clippy 0.1.99 (abc123456789 2026-01-01)"},
            "cargoAudit": {"Command": "cargo audit --version", "ExitCode": 0, "Output": "cargo-audit 0.22.1"},
            "pythonEmbodied": {"Command": "uv python find", "ExitCode": 0, "Output": "Python 3.15.3"},
        }
        ctx = {"windowsGnu": False, "embodiedPython": "3.15.3"}
        def result_for(command, values):
            key = command[0]
            if key == "cargo":
                key = {"--version": "cargo", "fmt": "rustfmt", "clippy": "clippy", "audit": "cargoAudit"}[command[1]]
            return values[key]

        with mock.patch.object(quality_check, "probe", side_effect=lambda command: result_for(command, valid)):
            result = quality_check.toolchain_evidence(ctx, "python.exe", valid["pythonEmbodied"], ["gui"])
            self.assertTrue(result[1])
            self.assertTrue(result[5])
            self.assertNotIn("powershell", result[0])
        invalid = dict(valid)
        invalid["rustc"] = dict(valid["rustc"], Output=valid["rustc"]["Output"].replace("1.100.1", "1.100.10"))
        with mock.patch.object(quality_check, "probe", side_effect=lambda command: result_for(command, invalid)):
            result = quality_check.toolchain_evidence(ctx, "python.exe", valid["pythonEmbodied"], ["gui"])
        self.assertFalse(result[1])

    def test_main_runs_gate_and_publishes_schema2_report_from_external_cwd(self):
        args = quality_check.parse_args(["--stage", "hygiene"])
        context_value = {"platform": "windows", "embodiedPython": "3.15.3",
                         "windowsGnu": False, "advisoryFormat": False, "strictGitState": False,
                         "inventoryUntrackedFileLimit": 25, "inVerificationContainer": False}
        gate = {"Stage": "hygiene", "Category": "Maintainability", "Name": "fixture-gate",
                "Command": [sys.executable, "-B", "-c", "print('fixture')"],
                "Required": True, "RequireTestExecution": False, "TestFramework": "Unittest", "Note": ""}
        skipped = dict(gate, Stage="workspace", Name="unselected-gate")
        plan = {"steps": [gate, skipped], "selectedStages": ["hygiene"], "attributions": {},
                "stages": {"hygiene": {"description": "fixture"}}}
        fake_state = {"root": str(ROOT.resolve()), "rootProbe": {"Command": "git root", "ExitCode": 0, "Output": str(ROOT)},
                      "commitProbe": {"Command": "git head", "ExitCode": 0, "Output": "a" * 40},
                      "dirtyProbe": {"Command": "git status", "ExitCode": 0}, "commit": "a" * 40,
                      "dirty": False, "dirtyEntryCount": 0, "lockfiles": [
                          {"Path": "Cargo.lock", "Status": "Present", "Sha256": "a" * 64}],
                      "stable": True}
        python_evidence = {"Command": "uv python find", "ExitCode": 0, "Output": "Python 3.15.3"}
        sources = {"head": fake_state["commit"], "status": "## branch\n", "indexEntriesSha256": "c" * 64,
                   "sources": {"source.py": "d" * 64}}
        source_factory = mock.Mock(return_value=sources)
        toolchain = {"uv": {"Command": "uv", "ExitCode": 0, "Output": "uv 0.13.15"},
                     "rustc": {"Command": "rustc", "ExitCode": 0, "Output": "rustc 1.100.1 (abc12345)\ncommit-hash: abc12345"},
                     "cargo": {"Command": "cargo", "ExitCode": 0, "Output": "cargo 1.100.1"},
                     "rustfmt": {"Command": "rustfmt", "ExitCode": 0, "Output": "rustfmt (abc12345)"},
                     "clippy": {"Command": "clippy", "ExitCode": 0, "Output": "clippy (abc12345)"},
                     "cargoAudit": {"Command": "cargo audit", "ExitCode": 0, "Output": "cargo-audit 0.22.1"},
                     "pythonEmbodied": python_evidence}

        with tempfile.TemporaryDirectory(dir=ROOT / ".sisyphus/evidence") as report_dir, \
             tempfile.TemporaryDirectory(dir=ROOT / ".tmp/quality") as log_dir, \
             tempfile.TemporaryDirectory() as cache_dir, \
             tempfile.TemporaryDirectory() as external:
            report_arg = Path(report_dir).relative_to(ROOT).as_posix()
            log_arg = Path(log_dir).relative_to(ROOT).as_posix()
            command = ["--stage", "HYGIENE", "--report-dir", report_arg, "--log-dir", log_arg,
                       "--cargo-target-dir", str(Path(cache_dir) / "target")]
            with mock.patch.object(quality_check._PLAN, "plan", return_value=plan), \
                 mock.patch.object(os, "environ", {key: value for key, value in os.environ.items()
                                                   if not key.startswith("CLAW_VERIFY")}), \
                 mock.patch.object(quality_check, "context", return_value=context_value), \
                 mock.patch.object(quality_check, "snapshot", return_value=fake_state), \
                 mock.patch.object(quality_check, "toolchain_evidence",
                                   return_value=(toolchain, True, None, True, None, True)) as evidence, \
                 mock.patch.object(quality_check, "resolve_pinned_python",
                                   return_value=(sys.executable, python_evidence)):
                previous = Path.cwd()
                try:
                    os.chdir(external)
                    exit_code = quality_check.main(
                        command,
                        interpreter_resolver=lambda _: (sys.executable, python_evidence),
                        context_factory=lambda _: context_value,
                        snapshot_factory=lambda: fake_state,
                        source_snapshot_factory=source_factory,
                    )
                finally:
                    os.chdir(previous)

            self.assertEqual(exit_code, 1)  # The unselected required gate remains NotRun.
            evidence.assert_called_once_with(context_value, sys.executable, python_evidence, ["hygiene"])
            reports = list(Path(report_dir).glob("quality-check-*.json"))
            markdown = list(Path(report_dir).glob("quality-check-*.md"))
            self.assertEqual(len(reports), 1)
            self.assertEqual(len(markdown), 1)
            payload = json.loads(reports[0].read_text(encoding="utf-8"))
            self.assertEqual(payload["stage"], "hygiene")
            self.assertEqual(payload["status"], "UNVERIFIED")
            self.assertTrue(payload["runId"].split("-")[1].isdigit())
            self.assertEqual([item["Status"] for item in payload["gates"]], ["Pass", "NotRun"])
            self.assertEqual(payload["gates"][1]["Note"], "stage 'workspace' was not selected")
            self.assertEqual(payload["provenance"]["cargoTarget"]["status"], "Pass")
            self.assertTrue(payload["provenance"]["cargoTarget"]["markerStable"])
            self.assertEqual(source_factory.call_args_list, [mock.call(ROOT), mock.call(ROOT)])
            self.assertEqual(payload['repository']['sourceSnapshotContentSha256'],
                             quality_check.source_snapshot_digest(sources))
            self.assertEqual(payload['repository']['finalSourceSnapshotContentSha256'],
                             payload['repository']['sourceSnapshotContentSha256'])
            self.assertTrue(payload['repository']['sourceSnapshotStable'])

    def test_main_cancellation_publishes_aborted_receipt_and_skips_remaining_gate(self):
        context_value = {"platform": "windows", "embodiedPython": "3.15.3",
                         "windowsGnu": False, "advisoryFormat": False, "strictGitState": False,
                         "inventoryUntrackedFileLimit": 25, "inVerificationContainer": False}
        gates = [{"Stage": "hygiene", "Category": "Maintainability", "Name": f"fixture-{index}",
                  "Command": [sys.executable, "-B", "-c", "pass"],
                  "Required": True, "RequireTestExecution": False, "TestFramework": "Unittest", "Note": ""}
                 for index in range(2)]
        plan = {"steps": gates, "selectedStages": ["hygiene"], "attributions": {},
                "stages": {"hygiene": {"description": "fixture"}}}
        state = quality_check.snapshot()
        row = dict(gates[0], Command="fixture", Status="Fail", ExitCode=130, LogTruncated=False,
                   DurationMs=1, StartedUtc="2026-12-07T00:00:00Z", CompletedUtc="2026-12-07T00:00:01Z",
                   LogPath="", LogSha256="", LogBytes=0, postRepository=None, Note="interrupted")
        with tempfile.TemporaryDirectory(dir=ROOT / ".sisyphus/evidence") as report_dir, \
             tempfile.TemporaryDirectory(dir=ROOT / ".tmp/quality") as log_dir, \
             tempfile.TemporaryDirectory() as cache_dir, \
             mock.patch.object(os, "environ", {key: value for key, value in os.environ.items()
                                               if not key.startswith("CLAW_VERIFY")}), \
             mock.patch.object(quality_check._PLAN, "plan", return_value=plan), \
             mock.patch.object(quality_check, "run_gate", return_value=row) as execute, \
             mock.patch.object(quality_check, "snapshot", return_value=state):
            code = quality_check.main(
                ["--stage", "hygiene", "--report-dir", Path(report_dir).relative_to(ROOT).as_posix(),
                 "--log-dir", Path(log_dir).relative_to(ROOT).as_posix(),
                 "--cargo-target-dir", str(Path(cache_dir) / "target")],
                interpreter_resolver=lambda _: (sys.executable, {"Command": "uv python find", "ExitCode": 1,
                                                                   "Output": "unavailable"}),
                context_factory=lambda _: context_value,
                snapshot_factory=lambda: state,
            )
            self.assertEqual(code, 130)
            self.assertEqual(execute.call_count, 1)
            receipts = list(Path(report_dir).glob("aborted-*.json"))
            self.assertEqual(len(receipts), 1)
            self.assertEqual(list(Path(report_dir).glob("quality-check-*.json")), [])
            receipt = json.loads(receipts[0].read_text(encoding="utf-8"))
            self.assertEqual([item["Status"] for item in receipt["gates"]], ["Fail", "NotRun"])
            self.assertEqual(receipt["execution"]["platform"], context_value["platform"])
            self.assertTrue(receipt["cargoTarget"]["markerStable"])
            self.assertTrue((Path(cache_dir) / "target").is_dir())

    def test_budget_failure_preserves_completed_gate_and_blocks_cleanup(self):
        context_value = {"platform": "windows", "embodiedPython": "3.15.3",
                         "windowsGnu": False, "advisoryFormat": False, "strictGitState": False,
                         "inventoryUntrackedFileLimit": 25, "inVerificationContainer": False}
        gate = {"Stage": "hygiene", "Category": "Maintainability", "Name": "fixture",
                "Command": [sys.executable, "-B", "-c", "print('fixture')"],
                "Required": True, "RequireTestExecution": False, "TestFramework": "Unittest", "Note": ""}
        plan = {"steps": [gate], "selectedStages": ["hygiene"], "attributions": {}, "stages": {}}
        state = quality_check.snapshot()
        state.update(dirty=False, dirtyEntryCount=0, stable=True)
        python = {"Command": "python --version", "ExitCode": 0, "Output": "Python 3.15.3"}
        for phase in ("preflight", "postflight"):
            with self.subTest(phase=phase), \
                 tempfile.TemporaryDirectory(dir=ROOT / ".sisyphus/evidence") as report_dir, \
                 tempfile.TemporaryDirectory(dir=ROOT / ".tmp/quality") as log_dir, \
                 tempfile.TemporaryDirectory() as cache_dir, \
                 mock.patch.object(quality_check._PLAN, "plan", return_value=plan), \
                 mock.patch.object(quality_check, "WEIGHTS", {"Maintainability": 100}), \
                 mock.patch.object(quality_check, "snapshot", return_value=state), \
                 mock.patch.object(quality_check, "toolchain_evidence",
                                   return_value=({"uv": {"Command": "uv --version", "ExitCode": 0,
                                                         "Output": "uv 0.13.15"}}, True, None, True, None, True)), \
                 mock.patch.object(quality_check._TARGET, "remove_owned") as cleanup, \
                 mock.patch.object(quality_check, "run_gate", wraps=quality_check.run_gate) as execute, \
                 mock.patch.object(quality_check, "target_usage", side_effect=(
                     [{"targetBytes": quality_check.CARGO_TARGET_BUDGET + 1}] if phase == "preflight" else
                     [{"targetBytes": 500}, {"targetBytes": quality_check.CARGO_TARGET_BUDGET + 1}])):
                code = quality_check.main(
                    ["--stage", "all", "--cleanup-cargo-target", "--cargo-target-dir", str(Path(cache_dir) / "target"),
                     "--report-dir", Path(report_dir).relative_to(ROOT).as_posix(),
                     "--log-dir", Path(log_dir).relative_to(ROOT).as_posix()],
                    interpreter_resolver=lambda _: (sys.executable, python),
                    context_factory=lambda _: context_value, snapshot_factory=lambda: state)
                self.assertEqual(code, 1)
                cleanup.assert_not_called()
                self.assertTrue((Path(cache_dir) / "target" / quality_check._TARGET.MARKER).exists())
                if phase == "preflight":
                    execute.assert_not_called()
                    payload = json.loads(next(Path(report_dir).glob("aborted-*.json")).read_text())
                    self.assertEqual(payload["cargoTarget"]["initialBytes"], quality_check.CARGO_TARGET_BUDGET + 1)
                else:
                    self.assertEqual(execute.call_count, 1)
                    payload = json.loads(next(Path(report_dir).glob("quality-check-*.json")).read_text())
                    self.assertEqual([row["Status"] for row in payload["gates"]], ["Pass", "Fail"])
                    self.assertEqual(payload["status"], "FAILED")
                    self.assertEqual(payload["provenance"]["cargoTarget"]["finalBytes"], quality_check.CARGO_TARGET_BUDGET + 1)

    def test_cache_budget_waiver_is_explicit_and_rejects_invalid_measurements(self):
        amount = quality_check.CARGO_TARGET_BUDGET + 1
        with self.assertRaisesRegex(ValueError, "budget"):
            quality_check.validate_target_budget(amount)
        quality_check.validate_target_budget(amount, allow_over_budget=True)
        for invalid in (-1, 1.5, True):
            with self.subTest(invalid=invalid), self.assertRaisesRegex(ValueError, "invalid"):
                quality_check.validate_target_budget(invalid, allow_over_budget=True)
        self.assertFalse(quality_check.parse_args([]).allow_cache_over_budget)
        self.assertTrue(quality_check.parse_args(["--allow-cache-over-budget"]).allow_cache_over_budget)

    def test_cache_budget_waiver_records_usage_and_runs_gates(self):
        context_value = {"platform": "windows", "embodiedPython": "3.15.3",
                         "windowsGnu": False, "advisoryFormat": False, "strictGitState": False,
                         "inventoryUntrackedFileLimit": 25, "inVerificationContainer": False}
        gate = {"Stage": "hygiene", "Category": "Maintainability", "Name": "fixture",
                "Command": [sys.executable, "-B", "-c", "print('fixture')"],
                "Required": True, "RequireTestExecution": False, "TestFramework": "Unittest", "Note": ""}
        plan = {"steps": [gate], "selectedStages": ["hygiene"], "attributions": {}, "stages": {}}
        state = quality_check.snapshot()
        state.update(dirty=False, dirtyEntryCount=0, stable=True)
        python = {"Command": "python --version", "ExitCode": 0, "Output": "Python 3.15.3"}
        amount = quality_check.CARGO_TARGET_BUDGET + 1
        with tempfile.TemporaryDirectory(dir=ROOT / ".sisyphus/evidence") as report_dir, \
             tempfile.TemporaryDirectory(dir=ROOT / ".tmp/quality") as log_dir, \
             tempfile.TemporaryDirectory() as cache_dir, \
             mock.patch.object(quality_check._PLAN, "plan", return_value=plan), \
             mock.patch.object(quality_check, "WEIGHTS", {"Maintainability": 100}), \
             mock.patch.object(quality_check, "snapshot", return_value=state), \
             mock.patch.object(quality_check, "toolchain_evidence",
                               return_value=({"uv": {"Command": "uv --version", "ExitCode": 0,
                                                     "Output": "uv 0.13.15"}}, True, None, True, None, True)), \
             mock.patch.object(quality_check, "run_gate", wraps=quality_check.run_gate) as execute, \
             mock.patch.object(quality_check, "target_usage", side_effect=(
                 [{"targetBytes": 500}, {"targetBytes": amount}])):
            code = quality_check.main(
                ["--stage", "all", "--allow-cache-over-budget", "--cargo-target-dir",
                 str(Path(cache_dir) / "target"),
                 "--report-dir", Path(report_dir).relative_to(ROOT).as_posix(),
                 "--log-dir", Path(log_dir).relative_to(ROOT).as_posix()],
                interpreter_resolver=lambda _: (sys.executable, python),
                context_factory=lambda _: context_value, snapshot_factory=lambda: state)
            self.assertEqual(execute.call_count, 1)
            self.assertEqual(code, 1)
            payload = json.loads(next(Path(report_dir).glob("quality-check-*.json")).read_text())
            markdown = next(Path(report_dir).glob("quality-check-*.md")).read_text(encoding="utf-8")
        self.assertTrue(payload["options"]["allowCacheOverBudget"])
        self.assertTrue(payload["provenance"]["cargoTarget"]["allowCacheOverBudget"])
        self.assertEqual(payload["provenance"]["cargoTarget"]["initialBytes"], 500)
        self.assertEqual(payload["provenance"]["cargoTarget"]["finalBytes"], amount)
        self.assertEqual([row["Status"] for row in payload["gates"]], ["Pass"])
        self.assertEqual(payload["status"], "UNVERIFIED")
        self.assertIsNone(payload["score"])
        self.assertFalse(payload["localGateVerified"])
        self.assertIn("Cache budget enforcement: **Waived**", markdown)
        self.assertIn("Cargo target ownership/marker: **Pass**", markdown)


if __name__ == "__main__":
    unittest.main()
