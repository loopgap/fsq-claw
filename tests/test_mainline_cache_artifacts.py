"""Regression checks for cache-budget guardrails and exact test-artifact retirement."""
import hashlib
import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("cache_artifacts", ROOT / "scripts/verification-cache-artifacts.py")
ARTIFACTS = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ARTIFACTS)
GUARD_SPEC = importlib.util.spec_from_file_location("verification_cache_guard", ROOT / "scripts/verification-cache.py")
GUARD = importlib.util.module_from_spec(GUARD_SPEC)
GUARD_SPEC.loader.exec_module(GUARD)


class CacheArtifactTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        self.control, self.native = self.root / "control", self.root / "native"
        self.control.mkdir()
        self.native.mkdir()
        owner = "fsq-claw-verification-cache-v1\nrepository\nidentity\n"
        (self.control / ARTIFACTS.GUARD["OWNER"]).write_text(owner)
        (self.native / ARTIFACTS.GUARD["OWNER"]).write_text(owner)
        (self.control / ARTIFACTS.GUARD["VOLUME"]).write_text(
            "fsq-claw-verification-volume-v1\nrepository\nidentity\nvolume\n")
        (self.native / "cargo").mkdir()
        self.source = self.native / "target/debug/deps/claw_runtime-0123456789abcdef"
        self.source.parent.mkdir(parents=True)
        self.source.write_bytes(b"\x7fELF" + b"fixture" * 1000)
        os.chmod(self.source, 0o755)
        os.utime(self.source, ns=(1700000000123456789, 1700000000123456789))
        info = self.source.stat()
        self.record = {"path": self.source.relative_to(self.native).as_posix(),
                       "bytes": info.st_size, "mtimeNs": info.st_mtime_ns,
                       "mode": stat.S_IMODE(info.st_mode),
                       "sha256": hashlib.sha256(self.source.read_bytes()).hexdigest()}
        self.plan = self.root / "plan.json"
        self.plan_value = {"records": [self.record], "maxArchiveBytes": 1024 * 1024}
        self.save_plan()

    def save_plan(self):
        self.plan.write_text(json.dumps(self.plan_value), encoding="utf-8")

    def run_retire(self):
        return ARTIFACTS.retire(self.control, self.native, self.plan)

    def destination(self):
        return self.control / "retired-test-artifacts" / hashlib.sha256(self.plan.read_bytes()).hexdigest()

    def test_success_preserves_exact_bytes_and_metadata_before_retirement(self):
        result = self.run_retire()
        self.assertEqual(result["status"], "Pass")
        self.assertEqual(result["retired"], [self.record["path"]])
        self.assertFalse(self.source.exists())
        destination = self.destination()
        restore = json.loads((destination / "00.restore.json").read_bytes())
        self.assertEqual(restore["record"], self.record)
        archive = destination / restore["archive"]
        self.assertEqual(ARTIFACTS.GUARD["digest"](archive), restore["archiveSha256"])
        ARTIFACTS.verify_archive(archive, self.record)
        self.assertIn("reject conflicting newer files", restore["rollback"])
        self.assertEqual([json.loads(row)["state"] for row in
                          (destination / "journal.jsonl").read_text().splitlines()], ["prepared", "retired"])

    def test_wrong_source_hash_keeps_source(self):
        self.record["sha256"] = "0" * 64
        self.save_plan()
        with self.assertRaisesRegex(ValueError, "source hash mismatch"):
            self.run_retire()
        self.assertTrue(self.source.is_file())
        self.assertFalse((self.control / "retired-test-artifacts").exists())

    def test_archive_directory_entries_are_synced_before_source_unlink(self):
        synced = []
        real_unlink = Path.unlink

        def check_unlink(path, *args, **kwargs):
            if path == self.source:
                parent = self.control / "retired-test-artifacts"
                self.assertLess(synced.index(self.control), synced.index(parent))
                self.assertLess(synced.index(parent), synced.index(self.destination()))
                self.assertTrue((self.destination() / "00.restore.json").is_file())
            return real_unlink(path, *args, **kwargs)

        with patch.object(ARTIFACTS, "sync_directory", side_effect=synced.append), \
                patch.object(Path, "unlink", autospec=True, side_effect=check_unlink):
            self.run_retire()

    def test_changed_source_metadata_keeps_source(self):
        self.record["mtimeNs"] -= 1000
        self.save_plan()
        with self.assertRaisesRegex(ValueError, "metadata mismatch"):
            self.run_retire()
        self.assertTrue(self.source.exists())

    def test_unsafe_path_and_non_elf_extension_are_refused(self):
        for relative in ("../outside", "/outside", "target/debug/deps/library.rlib",
                         "target/debug/.fingerprint/claw_runtime-0123456789abcdef"):
            with self.subTest(relative=relative):
                self.record["path"] = relative
                self.save_plan()
                with self.assertRaisesRegex(ValueError, "generated test ELF paths"):
                    self.run_retire()
                self.assertTrue(self.source.exists())

    def test_non_elf_source_is_refused(self):
        self.source.write_bytes(b"not an ELF")
        info = self.source.stat()
        self.record.update(bytes=info.st_size, mtimeNs=info.st_mtime_ns)
        self.save_plan()
        with self.assertRaisesRegex(ValueError, "not an ELF"):
            self.run_retire()

    def test_hardlinked_source_is_refused(self):
        os.link(self.source, self.root / "extra-link")
        with self.assertRaisesRegex(ValueError, "metadata mismatch"):
            self.run_retire()
        self.assertTrue(self.source.exists())

    def test_symbolic_source_is_refused(self):
        moved = self.root / "moved-elf"
        self.source.rename(moved)
        try:
            self.source.symlink_to(moved)
        except OSError as error:
            self.skipTest(f"symbolic link creation unavailable: {error}")
        with self.assertRaisesRegex(ValueError, "linked path refused"):
            self.run_retire()
        self.assertTrue(moved.exists())

    def test_budget_preflight_keeps_source(self):
        used = ARTIFACTS.GUARD["size"](self.control, self.native)
        with patch.dict(ARTIFACTS.GUARD, BUDGET=used + self.plan_value["maxArchiveBytes"] + ARTIFACTS.RESERVE - 1):
            with self.assertRaisesRegex(ValueError, "insufficient budget"):
                self.run_retire()
        self.assertTrue(self.source.exists())

    def test_noncanonical_control_root_is_refused(self):
        with self.assertRaisesRegex(ValueError, "canonical paths"):
            ARTIFACTS.retire(self.control / ".." / "control", self.native, self.plan)
        self.assertTrue(self.source.exists())

    def test_archive_cap_failure_keeps_source_and_records_failure(self):
        self.plan_value["maxArchiveBytes"] = 20
        self.save_plan()
        with self.assertRaisesRegex(ValueError, "archive exceeds its byte cap"):
            self.run_retire()
        self.assertTrue(self.source.exists())
        receipt = json.loads((self.destination() / "receipt.json").read_bytes())
        self.assertEqual((receipt["status"], receipt["retired"]), ("Fail", []))

    def test_readback_failure_keeps_source(self):
        with patch.object(ARTIFACTS, "verify_archive", side_effect=ValueError("readback failed")):
            with self.assertRaisesRegex(ValueError, "readback failed"):
                self.run_retire()
        self.assertTrue(self.source.exists())
        self.assertFalse((self.destination() / "00.restore.json").exists())

    def test_existing_plan_cannot_replay_against_recreated_artifact(self):
        original = self.source.read_bytes()
        self.run_retire()
        self.source.write_bytes(original)
        os.chmod(self.source, self.record["mode"])
        os.utime(self.source, ns=(self.record["mtimeNs"], self.record["mtimeNs"]))
        with self.assertRaises(FileExistsError):
            self.run_retire()
        self.assertTrue(self.source.exists())

    def test_partial_failure_receipt_identifies_already_retired_source(self):
        other = self.source.with_name("another_test-fedcba9876543210")
        other.write_bytes(self.source.read_bytes())
        info = other.stat()
        row = {**self.record, "path": other.relative_to(self.native).as_posix(),
               "mode": stat.S_IMODE(info.st_mode), "mtimeNs": info.st_mtime_ns}
        self.plan_value["records"].append(row)
        self.save_plan()
        original_verify = ARTIFACTS.verify_archive

        def fail_second(archive, record):
            if record["path"] == row["path"]:
                raise ValueError("second readback failed")
            original_verify(archive, record)

        with patch.object(ARTIFACTS, "verify_archive", side_effect=fail_second):
            with self.assertRaisesRegex(ValueError, "second readback failed"):
                self.run_retire()
        self.assertFalse(self.source.exists())
        self.assertTrue(other.exists())
        receipt = json.loads((self.destination() / "receipt.json").read_bytes())
        self.assertEqual(receipt["retired"], [self.record["path"]])


class VerificationCacheBudgetTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        root = Path(self.temporary.name)
        self.control, self.native = root / "control", root / "native"
        self.control.mkdir()
        self.native.mkdir()
        owner = "fsq-claw-verification-cache-v1\nrepository\nidentity\n"
        (self.control / GUARD.OWNER).write_text(owner, encoding="utf-8")
        (self.native / GUARD.OWNER).write_text(owner, encoding="utf-8")
        (self.control / GUARD.VOLUME).write_text(
            "fsq-claw-verification-volume-v1\nrepository\nidentity\nvolume\n", encoding="utf-8")
        (self.native / "cargo").mkdir()
        (self.native / "target").mkdir()

    def argv(self, *options):
        return ["verification-cache.py", "run", "--control", str(self.control),
                "--native", str(self.native), *options, "--", sys.executable,
                "-B", "-c", "print('guarded command executed')"]

    def invoke(self, argv):
        with patch.object(GUARD.sys, "argv", argv):
            return GUARD.main()

    def test_default_run_rejects_over_budget_before_command(self):
        with patch.object(GUARD, "size", return_value=GUARD.BUDGET + 1), \
             patch.object(GUARD.subprocess, "run") as run, \
             contextlib.redirect_stderr(io.StringIO()) as error:
            result = self.invoke(self.argv())
        self.assertEqual(result, 2)
        self.assertIn("exceeding", error.getvalue())
        run.assert_not_called()

    def test_run_only_waiver_measures_both_boundaries_and_executes_command(self):
        real_run = subprocess.run
        completed = []

        def run_child(command, check=False):
            result = real_run(command, check=check, capture_output=True, text=True)
            completed.append(result)
            return result

        with patch.object(GUARD, "size", return_value=GUARD.BUDGET + 123) as measure, \
             patch.object(GUARD.subprocess, "run", side_effect=run_child):
            result = self.invoke(self.argv("--allow-over-budget"))
        self.assertEqual(result, 0)
        self.assertEqual(measure.call_count, 2)
        self.assertEqual(len(completed), 1)
        self.assertIn("guarded command executed", completed[0].stdout)

    def test_waiver_does_not_bypass_owner_validation(self):
        (self.native / GUARD.OWNER).write_text("foreign", encoding="utf-8")
        with patch.object(GUARD, "size") as measure, \
             patch.object(GUARD.subprocess, "run") as run, \
             contextlib.redirect_stderr(io.StringIO()):
            result = self.invoke(self.argv("--allow-over-budget"))
        self.assertEqual(result, 2)
        measure.assert_not_called()
        run.assert_not_called()

    def test_probe_cannot_use_run_budget_waiver(self):
        argv = ["verification-cache.py", "probe", "--control", str(self.control),
                "--native", str(self.native), "--allow-over-budget"]
        with patch.object(GUARD.sys, "argv", argv), contextlib.redirect_stderr(io.StringIO()):
            with self.assertRaises(SystemExit) as error:
                GUARD.main()
        self.assertEqual(error.exception.code, 2)


if __name__ == "__main__":
    unittest.main()
