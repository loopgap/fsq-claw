"""Focused tests for the Python Docker/cache host adapter."""
from __future__ import annotations

import importlib.util
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[3]
SPEC = importlib.util.spec_from_file_location("quality_container", ROOT / "scripts/quality-container.py")
module = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(module)


class QualityContainerTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(dir=ROOT / ".tmp")
        self.root = Path(self.temp.name) / "repo"
        self.root.mkdir()
        (self.root / ".tmp").mkdir()
        (self.root / ".sisyphus/evidence").mkdir(parents=True)
        self.cache = Path(self.temp.name) / "repo-build-cache"
        self.tag = "fsq-claw-verify:20261207"
        self.pin = "sha256:" + "b" * 64
        self.inspected = {"image": self.tag, "imageId": self.pin,
                          "inventory": json.dumps(dict(Repository="fsq-claw-verify", Tag="20261207", ID=self.pin))}
        for name in ("docker/verify.Dockerfile", "scripts/verification-image.py", "scripts/quality-container.py",
                     "scripts/quality-gates.json", "scripts/runtime-contracts.json"):
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes((ROOT / name).read_bytes())

    def tearDown(self):
        self.temp.cleanup()

    def test_cache_root_is_external_and_marker_is_idempotent(self):
        resolved = module.resolve_cache_root(self.root, self.cache)
        self.assertEqual(resolved, self.cache)
        module.prepare_cache(self.root, self.cache)
        marker = self.cache / module.CACHE_OWNER
        first = marker.read_text(encoding="utf-8")
        module.prepare_cache(self.root, self.cache)
        self.assertEqual(first, marker.read_text(encoding="utf-8"))
        self.assertTrue((self.cache / "cargo").is_dir())
        self.assertTrue((self.cache / "target").is_dir())

    def test_cache_root_rejects_inside_and_parent_paths(self):
        for value in (self.root / "cache", self.root / ".." / "outside", Path("relative-cache")):
            with self.subTest(value=value):
                with self.assertRaises(module.ContainerNotRun):
                    module.resolve_cache_root(self.root, value)

    def test_cache_root_rejects_symlink_component(self):
        link = Path(self.temp.name) / "linked"
        try:
            link.symlink_to(Path(self.temp.name), target_is_directory=True)
        except (OSError, NotImplementedError):
            self.skipTest("symlink creation unavailable")
        with self.assertRaises(module.ContainerNotRun):
            module.resolve_cache_root(self.root, link / "cache")

    def test_filter_removes_host_paths_and_image(self):
        values = ["--stage", "quick", "-ReportDir", "C:/host", "-LogDir:C:/log",
                  "--image=tag", "-StrictGitState"]
        self.assertEqual(module.filter_quality_args(values), ["--stage", "quick", "-StrictGitState"])

    def test_filter_preserves_explicit_cache_budget_waiver(self):
        self.assertEqual(module.filter_quality_args(
            ["--stage", "all", "--allow-cache-over-budget"]),
            ["--stage", "all", "--allow-cache-over-budget"])

    def test_managed_report_and_log_paths_survive_both_container_filters(self):
        module.prepare_cache(self.root, self.cache)
        report = ".sisyphus/evidence/quality-executor-20261207/full-docker-r1"
        log = ".tmp/quality/full-docker-r1"
        argv = module.build_docker_argv(self.root, self.tag,
            ["--stage", "all", "--reuse-cargo-target", "--report-dir", report, "--log-dir=" + log],
            self.cache, windows_host=True)
        entry_args = argv[argv.index("--container-entry") + 2:]
        process = mock.Mock()
        process.wait.return_value = 1
        with mock.patch.object(module, "validate_container_cache"), \
             mock.patch.object(module.subprocess, "Popen", return_value=process) as start:
            module.container_entry(entry_args)
        command = start.call_args.args[0]
        self.assertIn("--report-dir", command)
        self.assertIn("--log-dir", command)
        self.assertEqual(command[command.index("--report-dir") + 1], report)
        self.assertEqual(command[command.index("--log-dir") + 1], log)
        self.assertEqual(command.count("--report-dir"), 1)
        self.assertEqual(command.count("--log-dir"), 1)
        self.assertEqual(command[-2:], ["--cargo-target-dir", "/target"])

    def test_managed_paths_are_portable_and_filtering_is_idempotent(self):
        values = ["--report-dir=.sisyphus/evidence/run with spaces", "--log-dir", r".tmp\quality\run"]
        expected = ["--report-dir", ".sisyphus/evidence/run with spaces", "--log-dir", ".tmp/quality/run"]
        filtered = module.filter_quality_args(values)
        self.assertEqual(filtered, expected)
        self.assertEqual(module.filter_quality_args(filtered), filtered)
        self.assertEqual(module.filter_quality_args(["--report-dir", ".sisyphus/evidence", "--log-dir=.tmp/quality"]),
                         ["--report-dir", ".sisyphus/evidence", "--log-dir", ".tmp/quality"])

    def test_new_report_and_log_options_reject_unmanaged_or_host_paths(self):
        bad = {
            "--report-dir": ["/repo/.sisyphus/evidence/run", "C:/host/evidence", r"C:relative", r"\\host\share\run",
                             ".sisyphus/evidence/../run", ".sisyphus/evidence-other/run", ".tmp/quality/run", "", "bad\npath"],
            "--log-dir": ["/tmp/quality", r"\host-root", "D:/logs", ".tmp/quality/../../escape", ".tmp/quality-old/run",
                          ".sisyphus/evidence/run", "", "bad\x00path"],
        }
        for option, values in bad.items():
            for value in values:
                for args in ([option, value], [option + "=" + value]):
                    with self.subTest(args=args), self.assertRaisesRegex(ValueError, "managed relative"):
                        module.filter_quality_args(args)

    def test_managed_path_options_require_a_value(self):
        for values in (["--report-dir"], ["--log-dir"], ["--report-dir", "--stage", "all"]):
            with self.subTest(values=values), self.assertRaisesRegex(ValueError, "requires a value"):
                module.filter_quality_args(values)

    def test_build_argv_uses_python_coordinator_and_isolated_mounts(self):
        module.prepare_cache(self.root, self.cache)
        argv = module.build_docker_argv(self.root, "fsq-claw-verify:20261207",
                                        ["--stage", "quick", "-ReportDir", "C:/host"], self.cache,
                                        docker="docker", windows_host=True)
        self.assertIn("--network", argv)
        self.assertIn("none", argv)
        self.assertEqual(argv.count("CARGO_NET_OFFLINE=true"), 1)
        self.assertEqual(argv[argv.index("CARGO_NET_OFFLINE=true") - 1], "-e")
        self.assertNotIn("python3", argv)
        self.assertIn("python", argv)
        self.assertEqual(argv[argv.index(self.tag) + 1:argv.index("/repo/scripts/quality-container.py")],
                         ["uv", "run", "--no-project", "--offline", "--no-python-downloads", "--managed-python",
                          "--python", module._load_sibling("quality-check").LOCAL_PYTHON_VERSION, "python", "-B"])
        self.assertIn("/repo/scripts/quality-container.py", argv)
        self.assertIn("--container-entry", argv)
        self.assertIn("--init", argv)
        self.assertEqual(argv[:2], ["docker", "run"])
        self.assertEqual(argv.count("docker"), 1)
        self.assertNotIn("pwsh", argv)
        self.assertNotIn("C:/host", argv)
        self.assertNotIn("-ReportDir", argv)
        self.assertIn(f"{self.root.as_posix()}:/repo:ro", argv)

    def test_build_argv_preserves_fixed_execution_conditions_on_both_hosts(self):
        module.prepare_cache(self.root, self.cache)
        for windows_host in (True, False):
            with self.subTest(windows_host=windows_host), \
                 mock.patch.object(os, "getuid", return_value=1000, create=True), \
                 mock.patch.object(os, "getgid", return_value=1001, create=True):
                argv = module.build_docker_argv(self.root, self.tag, ["--stage", "quick"],
                                                self.cache, windows_host=windows_host)
                for option, value in (("--cpus", "2"), ("--memory", "4g"),
                                      ("--pids-limit", "256"),
                                      ("--tmpfs", "/tmp:rw,exec,nosuid,nodev,size=256m")):
                    self.assertEqual(argv.count(option), 1)
                    self.assertEqual(argv[argv.index(option) + 1], value)
                    self.assertLess(argv.index(option), argv.index(self.tag))
                self.assertEqual(argv.count("CARGO_BUILD_JOBS=2"), 1)
                self.assertEqual(argv[argv.index("CARGO_BUILD_JOBS=2") - 1], "-e")

    def test_container_python_pin_comes_from_quality_coordinator(self):
        module.prepare_cache(self.root, self.cache)
        with mock.patch.object(module, "_load_sibling", return_value=SimpleNamespace(LOCAL_PYTHON_VERSION="3.15.99")) as source:
            argv = module.build_docker_argv(self.root, self.tag, ["--stage", "quick"], self.cache, windows_host=True)
        source.assert_called_once_with("quality-check")
        self.assertEqual(argv[argv.index("--python") + 1], "3.15.99")

    def test_run_container_maps_daemon_and_docker_failures_to_notrun(self):
        with mock.patch.object(module, "canonical_image", return_value=(self.tag, self.pin)), \
             mock.patch.object(os, "environ", os.environ | {"CLAW_VERIFY": "0"}), \
             mock.patch.object(module.shutil, "which", return_value=None):
            with self.assertRaisesRegex(module.ContainerNotRun, "unavailable"):
                module.run_container(self.root, None, [])
        with mock.patch.object(module, "canonical_image", return_value=(self.tag, self.pin)), \
             mock.patch.object(os, "environ", os.environ | {"CLAW_VERIFY": "0"}), \
             mock.patch.object(module.shutil, "which", return_value="docker"), \
             mock.patch.object(module, "_docker", return_value=subprocess.CompletedProcess([], 1, "", "pipe denied")):
            with self.assertRaisesRegex(module.ContainerNotRun, "pipe denied"):
                module.run_container(self.root, None, [], cache_root=str(self.cache))

    def test_run_container_passes_only_supported_docker_exit_codes(self):
        for exit_code in (0, 1, 2, 7, 125, 130, 143, 149):
            with self.subTest(exit_code=exit_code):
                process = mock.Mock()
                process.wait.return_value = exit_code
                with mock.patch.object(module, "canonical_image", return_value=(self.tag, self.pin)), \
                     mock.patch.object(os, "environ", os.environ | {"CLAW_VERIFY": "0"}), \
                     mock.patch.object(module.shutil, "which", return_value="docker"), \
                     mock.patch.object(module, "_docker", return_value=subprocess.CompletedProcess([], 0, "", "")), \
                     mock.patch.object(module, "_verify_official_image", return_value=self.inspected) as image_check, \
                     mock.patch.object(module.subprocess, "Popen", return_value=process) as start:
                    code = module.run_container(self.root, None, ["--stage", "quick"], cache_root=str(self.cache))
                self.assertEqual(code, exit_code if exit_code in (0, 1, 2, 130, 143, 149) else 2)
                self.assertEqual(start.call_args.args[0][1], "run")
                self.assertEqual(start.call_count, 1)
                self.assertEqual(start.call_args.args[0][start.call_args.args[0].index("uv") - 1], self.pin)
                image_check.assert_called_once_with("docker", self.tag, self.pin)

    def environment(self, native=None, control=None):
        result = {"CLAW_VERIFY": "1", "CLAW_VERIFY_CACHE_ROOT": str(native or self.cache),
                  "CLAW_VERIFY_REPOSITORY_ID": module.owner_path(self.root),
                  "CLAW_VERIFY_CACHE_ID": module.owner_path(self.cache)}
        if control is not None:
            result["CLAW_VERIFY_CACHE_CONTROL"] = str(control)
        return result

    def test_bind_cache_measurement_includes_cargo_and_target(self):
        module.prepare_cache(self.root, self.cache)
        (self.cache / "target/example").write_bytes(b"target")
        (self.cache / "cargo/example").write_bytes(b"cargo")
        value = module.measure_container_cache(self.environment())
        self.assertEqual(value["targetBytes"], 6)
        self.assertEqual(value["nativeBytes"], module._CACHE.size(self.cache))
        self.assertEqual(value["combinedBytes"], value["nativeBytes"])
        self.assertEqual(value["controlBytes"], 0)

    def test_native_cache_measurement_includes_control_and_volume_once(self):
        module.prepare_cache(self.root, self.cache)
        (self.cache / "cargo").rmdir()
        (self.cache / "target").rmdir()
        (self.cache / module.CACHE_VOLUME).write_text(
            f"fsq-claw-verification-volume-v1\n{module.owner_path(self.root)}\n"
            f"{module.owner_path(self.cache)}\nfsq-claw-verify-cache\n", encoding="utf-8")
        native = Path(self.temp.name) / "native"
        native.mkdir()
        for part in ("cargo", "target"):
            (native / part).mkdir()
        (native / module.CACHE_OWNER).write_bytes((self.cache / module.CACHE_OWNER).read_bytes())
        (native / "target/example").write_bytes(b"target")
        value = module.measure_container_cache(self.environment(native, self.cache))
        self.assertEqual(value["combinedBytes"], module._CACHE.size(self.cache, native))
        self.assertEqual(value["targetBytes"], 6)
        self.assertEqual(value["controlBytes"], module._CACHE.size(self.cache))

    def test_wrong_owner_and_incomplete_migration_are_rejected(self):
        module.prepare_cache(self.root, self.cache)
        with self.assertRaisesRegex(ValueError, "identity"):
            module.validate_container_cache(dict(self.environment(), CLAW_VERIFY_REPOSITORY_ID="foreign"))
        (self.cache / module.CACHE_MIGRATING).write_text("incomplete", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "incomplete"):
            module.validate_container_cache(self.environment())

    def test_budget_measurement_retains_overflow_amount_for_coordinator_report(self):
        path = mock.Mock()
        path.stat.return_value = SimpleNamespace(st_size=module.CACHE_BUDGET + 1)
        path.relative_to.return_value = Path("target/example")
        with mock.patch.object(module, "validate_container_cache", return_value=(self.cache, None)), \
             mock.patch.object(module._CACHE, "files", return_value=[path]):
            value = module.measure_container_cache()
        self.assertEqual(value["combinedBytes"], module.CACHE_BUDGET + 1)
        with self.assertRaisesRegex(ValueError, "exceeding"):
            module._CACHE.within_budget(value["combinedBytes"])

    def test_container_entry_uses_one_coordinator_with_fixed_target_and_preserved_flags(self):
        process = mock.Mock()
        process.wait.return_value = 1
        with mock.patch.object(module, "validate_container_cache"), \
             mock.patch.object(module, "measure_container_cache") as measure, \
             mock.patch.object(module.subprocess, "Popen", return_value=process) as start:
            code = module.container_entry(["--stage", "all", "--reuse-cargo-target", "--cleanup-cargo-target",
                                           "--cargo-target-dir", "host/target"])
        self.assertEqual(code, 1)
        command = start.call_args.args[0]
        self.assertEqual(command[0], module.sys.executable)
        self.assertEqual(command[-2:], ["--cargo-target-dir", "/target"])
        self.assertIn("--reuse-cargo-target", command)
        self.assertIn("--cleanup-cargo-target", command)
        self.assertNotIn("host/target", command)
        self.assertEqual(start.call_count, 1)
        measure.assert_not_called()

    def test_container_entry_abort_measures_budget_and_preserves_cache(self):
        process = mock.Mock()
        process.wait.side_effect = [module.ContainerCancelled(143), 143]
        process.poll.return_value = None
        with mock.patch.object(module, "validate_container_cache"), \
             mock.patch.object(module, "measure_container_cache", return_value={"combinedBytes": 1}) as measure, \
             mock.patch.object(module.subprocess, "Popen", return_value=process):
            self.assertEqual(module.container_entry([]), 143)
        process.terminate.assert_called_once()
        measure.assert_called_once()

    def test_container_entry_abort_keeps_measurement_but_skips_only_waived_size_rejection(self):
        process = mock.Mock()
        process.wait.side_effect = [module.ContainerCancelled(143), 143]
        process.poll.return_value = None
        usage = {"combinedBytes": module.CACHE_BUDGET + 1}
        with mock.patch.object(module, "validate_container_cache"), \
             mock.patch.object(module, "measure_container_cache", return_value=usage) as measure, \
             mock.patch.object(module._CACHE, "within_budget") as within_budget, \
             mock.patch.object(module.subprocess, "Popen", return_value=process) as start:
            self.assertEqual(module.container_entry(["--allow-cache-over-budget"]), 143)
        self.assertEqual(measure.call_count, 1)
        within_budget.assert_not_called()
        self.assertIn("--allow-cache-over-budget", start.call_args.args[0])

    def test_cancellation_stops_only_container_with_matching_label(self):
        token = "c" * 32
        with mock.patch.object(module, "_docker", side_effect=[subprocess.CompletedProcess([], 0, token, ""),
                                                               subprocess.CompletedProcess([], 0, "", "")]) as docker:
            module._stop_owned_container("docker", token)
        self.assertEqual(docker.call_args_list[1].args[1:4], ("stop", "--time", "15"))
        with mock.patch.object(module, "_docker", return_value=subprocess.CompletedProcess([], 0, "foreign", "")) as docker:
            with self.assertRaisesRegex(ValueError, "ownership"):
                module._stop_owned_container("docker", token)
        self.assertEqual(docker.call_count, 1)

    def test_mount_source_rejects_intermediate_reparse_point(self):
        original = module._is_reparse
        intermediate = self.root / ".tmp"
        with mock.patch.object(module, "_is_reparse", side_effect=lambda path: path == intermediate or original(path)):
            with self.assertRaisesRegex(module.ContainerNotRun, "reparse"):
                module.ensure_mount_sources(self.root)

    def test_canonical_image_mismatch_stops_before_cache_or_execution(self):
        with mock.patch.object(os, "environ", os.environ | {"CLAW_VERIFY": "0"}), \
             mock.patch.object(module, "canonical_image", return_value=(self.tag, self.pin)), \
             mock.patch.object(module, "prepare_cache") as prepare, \
             mock.patch.object(module.subprocess, "Popen") as start:
            with self.assertRaisesRegex(ValueError, "official"):
                module.run_container(self.root, "other:image", [])
        prepare.assert_not_called()
        start.assert_not_called()

    def test_official_image_identity_checks_include_single_inventory(self):
        row = dict(Repository="fsq-claw-verify", Tag="20261207", ID=self.pin)
        with mock.patch.object(module, "_docker", side_effect=[
                subprocess.CompletedProcess([], 0, self.pin, ""),
                subprocess.CompletedProcess([], 0, json.dumps(row), "")]) as docker:
            inspected = module._verify_official_image("docker", self.tag, self.pin)
        self.assertEqual(docker.call_count, 2)
        self.assertEqual(inspected, self.inspected)

    def test_proof_receipt_is_exclusive_and_bound_to_sources(self):
        token = "a" * 32
        path, digest = module.write_image_proof(self.root, token, self.inspected)
        self.assertRegex(path.parent.name, r"^\d{8}-\d{9}-[0-9a-f]{32}$")
        self.assertEqual(path.parent.parent, self.root / ".tmp/quality")
        raw = path.read_bytes()
        self.assertEqual(hashlib.sha256(raw).hexdigest(), digest)
        receipt = json.loads(raw)
        self.assertEqual(receipt["runToken"], token)
        self.assertEqual(receipt["imageId"], self.pin)
        self.assertEqual(receipt["inventory"], self.inspected["inventory"])
        self.assertEqual(set(receipt["sourceHashes"]),
                         {"docker/verify.Dockerfile", "scripts/verification-image.py", "scripts/quality-container.py"})
        with self.assertRaises(FileExistsError):
            module.write_image_proof(self.root, token, self.inspected)

    def test_proof_uses_requested_managed_log_root(self):
        token = "d" * 32
        path, _ = module.write_image_proof(
            self.root, token, self.inspected,
            ["--log-dir", ".tmp/quality/container-r1"],
        )
        self.assertEqual(path.parent.parent, self.root / ".tmp/quality/container-r1")

    def test_host_audit_selection_uses_the_container_plan(self):
        cases = [([], True), (["--stage", "gui"], True), (["--stage=all"], True),
                 (["--stage", "hygiene"], False), (["--stage", "quick"], False),
                 (["--stage", "all", "--plan-only"], False),
                 (["--stage", "all", "--list-stages"], False),
                 (["--stage", "all", "--skip-audit"], False)]
        for args, expected in cases:
            with self.subTest(args=args):
                self.assertEqual(module.gui_audit_selected(self.root, args), expected)

    def test_host_audits_bind_original_codes_bytes_and_source_before_launch(self):
        quality = module._load_sibling("quality-check")
        loader = module._load_sibling
        outputs = [(1, '{"full": "café"}\n'), (0, '{"production": true}\n')]
        native = SimpleNamespace(ROOT=self.root, MAX_CAPTURE_BYTES=4 * 1024 * 1024, capture_gui_audit=mock.Mock(side_effect=outputs))
        source = {"head": "a" * 40, "content": "same"}
        with mock.patch.object(module, "_load_sibling", side_effect=lambda name:
                quality if name == "quality-check" else native if name == "quality-native-gates" else loader(name)), \
             mock.patch.object(quality, "source_snapshot", return_value=source) as snapshot:
            path, digest = module.write_image_proof(self.root, "f" * 32, self.inspected, gui_audits=True)
        receipt = json.loads(path.read_bytes())
        self.assertEqual(hashlib.sha256(path.read_bytes()).hexdigest(), digest)
        self.assertEqual(snapshot.call_count, 2)
        self.assertEqual(receipt["guiAudits"]["sourceSnapshotContentSha256"], quality.source_snapshot_digest(source))
        self.assertEqual(native.capture_gui_audit.call_args_list,
                         [mock.call(production=False, quiet=True, root=self.root), mock.call(production=True, quiet=True, root=self.root)])
        for name, filename, result in (("full", "npm-audit.json", outputs[0]),
                                       ("production", "npm-audit-production.json", outputs[1])):
            raw = (path.parent / filename).read_bytes()
            self.assertEqual(raw, result[1].encode("utf-8"))
            self.assertEqual(receipt["guiAudits"]["reports"][name],
                             {"processExitCode": result[0], "sha256": hashlib.sha256(raw).hexdigest()})
        with self.assertRaises(FileExistsError):
            module.write_image_proof(self.root, "f" * 32, self.inspected, gui_audits=True)

    def test_host_audit_source_drift_and_missing_tool_do_not_publish_proof(self):
        quality = module._load_sibling("quality-check")
        loader = module._load_sibling
        for token, outputs, snapshots, error, text in (
                ("1" * 32, [(0, "{}"), (0, "{}")], [{"head": 1}, {"head": 2}], ValueError, "changed"),
                ("2" * 32, [None], [{"head": 1}], module.ContainerNotRun, "unavailable"),
                ("3" * 32, [(0, "")], [{"head": 1}], ValueError, "size"),
                ("5" * 32, [(True, "{}")], [{"head": 1}], ValueError, "exit code"),
                ("6" * 32, [(0, "x" * (4 * 1024 * 1024 + 1))], [{"head": 1}], ValueError, "size")):
            native = SimpleNamespace(ROOT=self.root, MAX_CAPTURE_BYTES=4 * 1024 * 1024, capture_gui_audit=mock.Mock(side_effect=outputs))
            with self.subTest(token=token), \
                 mock.patch.object(module, "_load_sibling", side_effect=lambda name:
                    quality if name == "quality-check" else native if name == "quality-native-gates" else loader(name)), \
                 mock.patch.object(quality, "source_snapshot", side_effect=snapshots), \
                 self.assertRaisesRegex(error, text):
                module.write_image_proof(self.root, token, self.inspected, gui_audits=True)
            self.assertFalse(list((self.root / ".tmp/quality").glob(f"*/{token}.json")))
            with self.assertRaises(FileExistsError):
                module.write_image_proof(self.root, token, self.inspected, gui_audits=True)

    def test_selected_gui_stages_capture_once_and_mount_raw_reports_readonly(self):
        quality = module._load_sibling("quality-check")
        loader = module._load_sibling
        native = SimpleNamespace(ROOT=self.root, MAX_CAPTURE_BYTES=4 * 1024 * 1024, capture_gui_audit=mock.Mock(return_value=(0, "{}\n")))
        process = mock.Mock()
        process.wait.return_value = 0
        cases = [(["--stage", "gui"], True), (["--stage", "all"], True),
                 (["--stage", "hygiene"], False), (["--stage", "all", "--plan-only"], False),
                 (["--stage", "all", "--list-stages"], False), (["--stage", "all", "--skip-audit"], False)]
        for args, selected in cases:
            native.capture_gui_audit.reset_mock()
            with self.subTest(args=args), \
                 mock.patch.object(module, "_load_sibling", side_effect=lambda name:
                    quality if name == "quality-check" else native if name == "quality-native-gates" else loader(name)), \
                 mock.patch.object(quality, "source_snapshot", return_value={"source": "stable"}), \
                 mock.patch.object(module, "canonical_image", return_value=(self.tag, self.pin)), \
                 mock.patch.object(os, "environ", os.environ | {"CLAW_VERIFY": "0"}), \
                 mock.patch.object(module.shutil, "which", return_value="docker"), \
                 mock.patch.object(module, "_docker", return_value=subprocess.CompletedProcess([], 0, "", "")), \
                 mock.patch.object(module, "_verify_official_image", return_value=self.inspected), \
                 mock.patch.object(module.subprocess, "Popen", return_value=process) as start:
                self.assertEqual(module.run_container(self.root, None, args, str(self.cache)), 0)
            self.assertEqual(native.capture_gui_audit.call_count, 2 if selected else 0)
            start.assert_called_once()
            argv = start.call_args.args[0]
            self.assertEqual(argv[argv.index("--network") + 1], "none")
            for target in ("/run/fsq-claw-npm-audit.json", "/run/fsq-claw-npm-audit-production.json"):
                mounts = [item for item in argv if f"target={target}," in item]
                self.assertEqual(len(mounts), 1 if selected else 0)
                if selected:
                    self.assertTrue(mounts[0].endswith(",readonly"))

    def test_host_audit_tampering_is_rejected_before_mount(self):
        module.prepare_cache(self.root, self.cache)
        quality = module._load_sibling("quality-check")
        loader = module._load_sibling
        native = SimpleNamespace(ROOT=self.root, MAX_CAPTURE_BYTES=4 * 1024 * 1024, capture_gui_audit=mock.Mock(return_value=(0, "{}")))
        token = "4" * 32
        with mock.patch.object(module, "_load_sibling", side_effect=lambda name:
                quality if name == "quality-check" else native if name == "quality-native-gates" else loader(name)), \
             mock.patch.object(quality, "source_snapshot", return_value={"source": "stable"}):
            proof = module.write_image_proof(self.root, token, self.inspected, gui_audits=True)
        (proof[0].parent / "npm-audit.json").write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "hash"):
            module.build_docker_argv(self.root, self.tag, [], self.cache, windows_host=True,
                                     run_token=token, image_id=self.pin, image_proof=proof)

    def test_proof_rejects_unmanaged_log_root(self):
        with self.assertRaisesRegex(module.ContainerNotRun, "managed relative path"):
            module.write_image_proof(
                self.root, "e" * 32, self.inspected,
                ["--log-dir", ".tmp/other"],
            )

    def test_image_proof_mount_is_readonly_and_launches_immutable_id(self):
        module.prepare_cache(self.root, self.cache)
        token = "b" * 32
        proof = module.write_image_proof(self.root, token, self.inspected)
        argv = module.build_docker_argv(self.root, self.tag, [], self.cache, windows_host=True,
                                       run_token=token, image_id=self.pin, image_proof=proof)
        self.assertIn(f"type=bind,source={proof[0].as_posix()},target=/run/fsq-claw-image-proof.json,readonly", argv)
        self.assertIn("CLAW_VERIFY_IMAGE_PROOF=/run/fsq-claw-image-proof.json", argv)
        self.assertIn(f"CLAW_VERIFY_IMAGE_PROOF_SHA256={proof[1]}", argv)
        self.assertIn(f"CLAW_VERIFY_RUN_TOKEN={token}", argv)
        self.assertIn(f"CLAW_VERIFY_IMAGE={self.tag}", argv)
        self.assertIn("npm_config_fetch_retries=0", argv)
        self.assertEqual(argv[argv.index("uv") - 1], self.pin)
        self.assertNotIn(self.tag, argv)
        with self.assertRaisesRegex(ValueError, "immutable"):
            module.build_docker_argv(self.root, self.tag, [], self.cache, windows_host=True,
                                     run_token=token, image_proof=proof)

    def test_host_cancellation_stops_owned_container_then_client(self):
        process = mock.Mock()
        process.wait.side_effect = [module.ContainerCancelled(130), 130]
        process.poll.return_value = None
        with mock.patch.object(os, "environ", os.environ | {"CLAW_VERIFY": "0"}), \
             mock.patch.object(module, "canonical_image", return_value=(self.tag, self.pin)), \
             mock.patch.object(module.shutil, "which", return_value="docker"), \
             mock.patch.object(module, "_docker", return_value=subprocess.CompletedProcess([], 0, "", "")), \
             mock.patch.object(module, "_verify_official_image", return_value=self.inspected), \
             mock.patch.object(module, "_stop_owned_container") as stop, \
             mock.patch.object(module.subprocess, "Popen", return_value=process):
            code = module.run_container(self.root, None, ["--stage", "quick"], cache_root=str(self.cache))
        self.assertEqual(code, 130)
        stop.assert_called_once()
        process.terminate.assert_called_once()

    def test_native_volume_owner_rejected_before_any_container_launch(self):
        with mock.patch.object(module, "_docker", return_value=subprocess.CompletedProcess([], 0, "local\n1\nforeign\nroot", "")):
            with self.assertRaisesRegex(module.ContainerNotRun, "different owner"):
                module._docker_volume_inspect("docker", "owned", self.root, self.cache)

    def test_docker_id_mismatch_rejected_before_inventory(self):
        with mock.patch.object(module, "_docker", return_value=subprocess.CompletedProcess([], 0, "sha256:" + "f" * 64, "")) as docker:
            with self.assertRaisesRegex(ValueError, "ID mismatch"):
                module._verify_official_image("docker", self.tag, self.pin)
        self.assertEqual(docker.call_count, 1)


if __name__ == "__main__":
    unittest.main()
