"""Native migration host contracts; all transfers use isolated small fixtures."""
import contextlib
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
SPEC = importlib.util.spec_from_file_location("verification_cache_migration", ROOT / "scripts/migrate-verification-cache.py")
module = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(module)


class VerificationCacheMigrationTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix="cache migration ", dir=ROOT / ".tmp")
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name) / "repo"
        (self.root / ".tmp").mkdir(parents=True)
        self.cache = Path(self.directory.name) / "repo-build-cache"
        module._CONTAINER.prepare_cache(self.root, self.cache)
        self.receipt = self.root / ".tmp/migration.json"
        self.volume = "fsq-claw-verify-cache"
        self.repository_id = module._CONTAINER.owner_path(self.root)
        self.cache_id = module._CONTAINER.owner_path(self.cache)

    def write_fixture(self, path, content):
        path.write_bytes(content)
        # Keep fixture metadata representable on both NTFS bind mounts and ext4.
        # The production transfer must still reject every timestamp mismatch.
        os.utime(path, ns=(1700000000123456000, 1700000000123456000))

    def test_receipt_stays_in_managed_plain_directory_and_never_overwrites(self):
        self.assertEqual(module.managed_receipt(self.root, ".tmp/migration.json"), self.receipt)
        for value in (self.root / "outside.json", self.root / ".tmp", ".tmp/../outside.json"):
            with self.subTest(value=value), self.assertRaises(ValueError):
                module.managed_receipt(self.root, value)
        self.receipt.write_text("existing evidence", encoding="utf-8")
        with self.assertRaises(FileExistsError):
            module.managed_receipt(self.root, self.receipt)

    def test_receipt_rejects_reparse_ancestor(self):
        original = module._CONTAINER._is_reparse
        with mock.patch.object(module._CONTAINER, "_is_reparse", side_effect=lambda path: path == self.root / ".tmp" or original(path)):
            with self.assertRaisesRegex(module._CONTAINER.ContainerNotRun, "reparse"):
                module.managed_receipt(self.root, self.receipt)

    def test_consumer_inventory_uses_native_tools_on_both_platforms(self):
        for windows, output, expected in ((True, '"python.exe","123","Console","1","1 K"\n', "tasklist"),
                                          (False, "/usr/bin/python3\n/usr/bin/ps\n", "ps")):
            with self.subTest(windows=windows), \
                 mock.patch.object(module._CONTAINER, "_docker", return_value=subprocess.CompletedProcess([], 0, "", "")):
                runner = mock.Mock(return_value=subprocess.CompletedProcess([], 0, output, ""))
                module.assert_no_consumers("docker", windows=windows, runner=runner)
                self.assertEqual(runner.call_args.args[0][0], expected)
                self.assertNotIn("pwsh", runner.call_args.args[0])

    def test_active_and_unreadable_consumers_are_rejected(self):
        for result in (subprocess.CompletedProcess([], 0, "active-container", ""),
                       subprocess.CompletedProcess([], 1, "", "denied")):
            with mock.patch.object(module._CONTAINER, "_docker", return_value=result):
                with self.assertRaisesRegex(ValueError, "Docker cache consumers"):
                    module.assert_no_consumers("docker")
        for windows, output in ((True, '"cargo.exe","123","Console","1","1 K"\n'),
                                (False, "/usr/bin/rustc\n"), (True, "unrecognized inventory"), (False, "")):
            with self.subTest(windows=windows, output=output), \
                 mock.patch.object(module._CONTAINER, "_docker", return_value=subprocess.CompletedProcess([], 0, "", "")):
                runner = mock.Mock(return_value=subprocess.CompletedProcess([], 0, output, ""))
                with self.assertRaises(ValueError):
                    module.assert_no_consumers("docker", windows=windows, runner=runner)

    def test_container_command_preserves_mounts_identity_and_one_python_entry(self):
        command = module.migration_argv(self.root, self.cache, self.volume, "official:image", self.receipt, 123,
                                        token="a" * 32, windows=True)
        self.assertIn("none", command)
        self.assertIn(f"{self.root.as_posix()}:/repo:ro", command)
        self.assertIn(f"{self.cache.as_posix()}:/source", command)
        self.assertIn("type=volume,source=fsq-claw-verify-cache,target=/native,volume-nocopy", command)
        self.assertIn("/repo/scripts/migrate-verification-cache.py", command)
        self.assertIn("--container-entry", command)
        self.assertIn(self.repository_id, command)
        self.assertIn(self.cache_id, command)
        self.assertEqual(command.count("run"), 1)
        self.assertNotIn("pwsh", command)

    def test_missing_cache_does_not_create_a_new_cache_or_volume(self):
        missing = Path(self.directory.name) / "missing"
        with mock.patch.object(module._CONTAINER, "_docker") as docker:
            with self.assertRaisesRegex(ValueError, "existing owned"):
                module.migrate(self.root, self.volume, self.receipt, missing)
        self.assertFalse(missing.exists())
        docker.assert_not_called()

    def test_wrong_owner_and_resume_volume_fail_before_docker(self):
        owner = self.cache / module._CACHE.OWNER
        owner.write_text("foreign", encoding="utf-8")
        with mock.patch.object(module._CONTAINER, "_docker") as docker:
            with self.assertRaisesRegex(ValueError, "ownership"):
                module.migrate(self.root, self.volume, self.receipt, self.cache)
        docker.assert_not_called()
        owner.write_text(f"fsq-claw-verification-cache-v1\n{self.repository_id}\n{self.cache_id}\n", encoding="utf-8")
        (self.cache / module._CACHE.MIGRATING).write_text(json.dumps(
            dict(repository=self.repository_id, root=self.cache_id, volume="other-volume")), encoding="utf-8")
        with mock.patch.object(module._CONTAINER, "_docker") as docker:
            with self.assertRaisesRegex(ValueError, "original cache"):
                module.migrate(self.root, self.volume, self.receipt, self.cache)
        docker.assert_not_called()

    def test_over_budget_source_is_retained_and_never_launches_docker(self):
        with mock.patch.object(module._CACHE, "size", return_value=module._CACHE.BUDGET + 1), \
             mock.patch.object(module._CONTAINER, "_docker") as docker:
            with self.assertRaisesRegex(ValueError, "exceeding"):
                module.migrate(self.root, self.volume, self.receipt, self.cache)
        docker.assert_not_called()
        self.assertTrue((self.cache / "cargo").is_dir())
        self.assertTrue((self.cache / "target").is_dir())

    def test_real_fixture_transfer_and_registered_resume_reuse_same_journal(self):
        # The real migration runs on Linux in Docker. Windows lacks directory
        # fsync, so keep that platform syscall separate from the transfer proof.
        if os.name == "nt":
            sync = mock.patch.object(module._CACHE, "sync_directory")
            sync.start()
            self.addCleanup(sync.stop)
        native = Path(self.directory.name) / "native"
        native.mkdir()
        self.write_fixture(self.cache / "cargo/input", b"Cargo source fixture")
        self.write_fixture(self.cache / "target/output", b"compiled fixture")
        with mock.patch.object(module._CACHE, "probe") as probe, contextlib.redirect_stdout(io.StringIO()):
            code = module.container_entry(self.cache, native, self.repository_id, self.cache_id,
                                           self.volume, self.receipt, module._CACHE.size(self.cache))
        self.assertEqual(code, 0)
        probe.assert_called_once()
        self.assertEqual((native / "target/output").read_bytes(), b"compiled fixture")
        self.assertFalse((self.cache / "target").exists())
        first = json.loads(self.receipt.read_text(encoding="utf-8"))
        self.assertEqual(first["journal_sha256"], module._CACHE.digest(self.cache / module._CACHE.JOURNAL))
        second_receipt = self.root / ".tmp/resumed.json"
        with mock.patch.object(module._CACHE, "probe") as probe, contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(module.container_entry(self.cache, native, self.repository_id, self.cache_id,
                                                    self.volume, second_receipt, module._CACHE.size(self.cache)), 0)
        probe.assert_not_called()
        second = json.loads(second_receipt.read_text(encoding="utf-8"))
        self.assertEqual(first["journal_sha256"], second["journal_sha256"])
        self.assertEqual(second["moved_this_run"], 0)

    def test_failed_probe_does_not_start_transfer(self):
        native = Path(self.directory.name) / "native"
        native.mkdir()
        (self.cache / "target/evidence").write_bytes(b"retain on failure")
        with mock.patch.object(module._CACHE, "probe", side_effect=ValueError("timestamp mismatch")), \
             mock.patch.object(module._CACHE, "migrate") as transfer:
            with self.assertRaisesRegex(ValueError, "timestamp"):
                module.container_entry(self.cache, native, self.repository_id, self.cache_id,
                                       self.volume, self.receipt, module._CACHE.size(self.cache))
        transfer.assert_not_called()
        self.assertEqual((self.cache / "target/evidence").read_bytes(), b"retain on failure")

    def test_host_runs_one_transfer_and_checks_actual_fixture_receipt(self):
        native = Path(self.directory.name) / "native"
        native.mkdir()
        self.write_fixture(self.cache / "target/output", b"fixture output")
        process = mock.Mock()

        def transfer():
            with contextlib.ExitStack() as stack:
                if os.name == "nt":
                    stack.enter_context(mock.patch.object(module._CACHE, "sync_directory"))
                module._CACHE.migrate(self.cache, native, self.repository_id, self.cache_id,
                                      self.volume, self.receipt)
            return 0

        process.wait.side_effect = transfer
        with mock.patch.object(module._CONTAINER, "canonical_image", return_value=("official:image", "sha256:" + "a" * 64)), \
             mock.patch.object(module.shutil, "which", return_value="docker"), \
             mock.patch.object(module._CONTAINER, "_verify_official_image"), \
             mock.patch.object(module, "assert_no_consumers"), \
             mock.patch.object(module._CONTAINER, "_docker", return_value=subprocess.CompletedProcess([], 0, self.volume + "\n", "")), \
             mock.patch.object(module._CONTAINER, "_docker_volume_inspect"), \
             mock.patch.object(module.subprocess, "Popen", return_value=process) as start, \
             contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(module.migrate(self.root, self.volume, self.receipt, self.cache), 0)
        self.assertEqual(start.call_count, 1)
        self.assertEqual((native / "target/output").read_bytes(), b"fixture output")
        self.assertNotIn("pwsh", start.call_args.args[0])

    def test_failed_container_keeps_endpoints_for_resume(self):
        (self.cache / "target/evidence").write_bytes(b"keep")
        process = mock.Mock()
        process.wait.return_value = 1
        with mock.patch.object(module._CONTAINER, "canonical_image", return_value=("official:image", "sha256:" + "a" * 64)), \
             mock.patch.object(module.shutil, "which", return_value="docker"), \
             mock.patch.object(module._CONTAINER, "_verify_official_image"), \
             mock.patch.object(module, "assert_no_consumers"), \
             mock.patch.object(module._CONTAINER, "_docker", return_value=subprocess.CompletedProcess([], 0, self.volume + "\n", "")), \
             mock.patch.object(module._CONTAINER, "_docker_volume_inspect"), \
             mock.patch.object(module.subprocess, "Popen", return_value=process):
            with self.assertRaisesRegex(ValueError, "both endpoints preserved"):
                module.migrate(self.root, self.volume, self.receipt, self.cache)
        self.assertEqual((self.cache / "target/evidence").read_bytes(), b"keep")
        self.assertFalse(self.receipt.exists())

    def test_timestamp_mismatch_retains_source_and_unfinished_journal(self):
        native = Path(self.directory.name) / "native"
        native.mkdir()
        source = self.cache / "target/output"
        self.write_fixture(source, b"retain on timestamp failure")
        original_utime = os.utime

        def changed_timestamp(path, *, ns):
            if Path(path).name == module._CACHE.TRANSFER:
                ns = (ns[0], ns[1] + 2000000000)
            return original_utime(path, ns=ns)

        with contextlib.ExitStack() as stack:
            if os.name == "nt":
                stack.enter_context(mock.patch.object(module._CACHE, "sync_directory"))
            stack.enter_context(mock.patch.object(module._CACHE.os, "utime", side_effect=changed_timestamp))
            with self.assertRaisesRegex(ValueError, "timestamp mismatch"):
                module._CACHE.migrate(self.cache, native, self.repository_id, self.cache_id,
                                      self.volume, self.receipt)
        self.assertEqual(source.read_bytes(), b"retain on timestamp failure")
        self.assertTrue((self.cache / module._CACHE.MIGRATING).is_file())
        self.assertFalse(self.receipt.exists())

    def test_invalid_volume_is_rejected_before_inspection(self):
        for name in ("../volume", "UpperCase", "with space", ""):
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, "volume name"):
                module.migrate(self.root, name, self.receipt, self.cache)


if __name__ == "__main__":
    unittest.main()
