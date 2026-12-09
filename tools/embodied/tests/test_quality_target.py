"""Cargo cache ownership, handoff, cleanup and budget contracts without a shell."""
import importlib.util
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[3]
SPEC = importlib.util.spec_from_file_location("quality_target", ROOT / "scripts/quality-target.py")
target = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(target)
HEAD, LOCK = "a" * 40, "b" * 64


class QualityTargetTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name) / "repo"
        self.root.mkdir()
        self.cache = Path(self.directory.name) / "target"

    def initialize(self, **kwargs):
        return target.initialize(self.cache, self.root, HEAD, LOCK, **kwargs)

    def test_initialize_preserves_schema_and_final_marker_identity(self):
        proof = self.initialize()
        marker = target.read_marker(self.cache)
        self.assertEqual(marker["schemaVersion"], 1)
        self.assertEqual(marker["taskId"], "fsq-claw-action-software")
        self.assertEqual(marker["repositoryRoot"], str(self.root))
        self.assertEqual(marker["targetPath"], str(self.cache))
        (self.cache / "artifact").write_bytes(b"object")
        self.assertGreater(target.measure(self.cache), 6)
        target.finalize(proof, self.root, HEAD, LOCK)
        self.assertTrue(proof["markerStable"])
        self.assertEqual(proof["status"], "Pass")

    def test_existing_owned_cache_keeps_artifacts_and_marker(self):
        first = self.initialize()
        (self.cache / "artifact").write_bytes(b"object")
        second = self.initialize()
        self.assertEqual(first["markerSha256"], second["markerSha256"])
        self.assertEqual((self.cache / "artifact").read_bytes(), b"object")

    def test_changed_head_and_lock_require_explicit_reuse(self):
        self.initialize()
        (self.cache / "artifact").write_bytes(b"object")
        with self.assertRaisesRegex(ValueError, "inputs changed"):
            target.initialize(self.cache, self.root, "c" * 40, "d" * 64)
        proof = target.initialize(self.cache, self.root, "c" * 40, "d" * 64, reuse=True)
        self.assertEqual(proof["previousMarker"]["initialHead"], HEAD)
        self.assertEqual(proof["marker"]["cargoLockSha256"], "d" * 64)
        self.assertTrue((self.cache / "artifact").exists())
        self.assertEqual(list(self.cache.glob("*.tmp")), [])

    def test_explicit_cleanup_rebuilds_only_owned_target(self):
        self.initialize()
        (self.cache / "artifact").write_text("cached")
        sibling = self.cache.parent / "unrelated"
        sibling.write_text("preserve")
        self.initialize(cleanup=True)
        self.assertFalse((self.cache / "artifact").exists())
        self.assertEqual(sibling.read_text(), "preserve")
        target.remove_owned(self.cache, self.root)
        self.assertFalse(self.cache.exists())

    def test_container_mount_cleanup_keeps_mount_root(self):
        self.initialize()
        (self.cache / "artifact").write_text("cached")
        with mock.patch.object(target.os.path, "ismount", return_value=True):
            target.remove_owned(self.cache, self.root)
        self.assertTrue(self.cache.is_dir())
        self.assertEqual(list(self.cache.iterdir()), [])
        self.initialize(allow_empty=True)
        self.assertTrue((self.cache / target.MARKER).is_file())

    def test_unowned_existing_directory_is_never_adopted(self):
        self.cache.mkdir()
        with self.assertRaisesRegex(ValueError, "ownership marker"):
            self.initialize()
        (self.cache / "user-data").write_text("preserve")
        with self.assertRaisesRegex(ValueError, "ownership marker"):
            self.initialize(cleanup=True)
        self.assertTrue((self.cache / "user-data").exists())

    def test_container_empty_exception_never_adopts_nonempty_directory(self):
        self.cache.mkdir()
        (self.cache / "user-data").write_text("preserve")
        with self.assertRaisesRegex(ValueError, "ownership marker"):
            self.initialize(allow_empty=True)

    def test_foreign_owner_cannot_be_reused_or_cleaned(self):
        self.initialize()
        path = self.cache / target.MARKER
        marker = json.loads(path.read_text())
        for field, invalid in (("schemaVersion", 2), ("taskId", "another-task"),
                               ("targetPath", str(self.cache.parent / "other")),
                               ("repositoryRoot", str(self.root.parent / "other"))):
            with self.subTest(field=field):
                path.write_text(json.dumps(dict(marker, **{field: invalid})))
                with self.assertRaises(ValueError):
                    self.initialize(reuse=True)
                with self.assertRaises(ValueError):
                    target.remove_owned(self.cache, self.root)

    def test_malformed_marker_and_invalid_input_hash_are_rejected(self):
        self.initialize()
        path = self.cache / target.MARKER
        path.write_text("{}")
        with self.assertRaises(ValueError):
            self.initialize()
        path.write_text("not json")
        with self.assertRaisesRegex(ValueError, "marker is invalid"):
            self.initialize()
        path.write_text("x" * 65537)
        with self.assertRaisesRegex(ValueError, "large"):
            self.initialize()

    def test_workspace_descendants_ancestors_and_root_are_rejected(self):
        for candidate in (self.root, self.root / "target", self.root.parent, Path(self.root.anchor)):
            with self.subTest(path=candidate), self.assertRaisesRegex(ValueError, "outside the repository"):
                target.resolve_target(self.root, candidate)

    def test_environment_target_is_used_but_explicit_argument_wins(self):
        other = self.cache.with_name("environment-target")
        self.assertEqual(target.resolve_target(self.root, environ={"CARGO_TARGET_DIR": str(other)}), other)
        self.assertEqual(target.resolve_target(self.root, self.cache, {"CARGO_TARGET_DIR": str(other)}), self.cache)

    def test_reparse_ancestor_and_descendant_are_rejected(self):
        self.initialize()
        with mock.patch.object(target, "_reparse", side_effect=lambda path: path == self.cache.parent):
            with self.assertRaisesRegex(ValueError, "reparse point"):
                target.resolve_target(self.root, self.cache)
        child = self.cache / "artifact"
        child.write_text("object")
        with mock.patch.object(target, "_reparse", side_effect=lambda path: path == child):
            with self.assertRaisesRegex(ValueError, "reparse point"):
                target.measure(self.cache)
            with self.assertRaisesRegex(ValueError, "reparse point"):
                target.remove_owned(self.cache, self.root)
        self.assertTrue(child.exists())

    def test_final_marker_drift_is_detected(self):
        proof = self.initialize()
        path = self.cache / target.MARKER
        path.write_text(path.read_text() + "\n")
        with self.assertRaisesRegex(ValueError, "changed during"):
            target.finalize(proof, self.root, HEAD, LOCK)

    def test_budget_boundary_and_failure_preserve_cache(self):
        self.initialize()
        target.assert_budget(target.BUDGET)
        for amount in (-1, target.BUDGET + 1):
            with self.subTest(amount=amount), self.assertRaisesRegex(ValueError, "budget"):
                target.assert_budget(amount)
        self.assertTrue((self.cache / target.MARKER).exists())

    def test_cleanup_and_reuse_are_mutually_exclusive(self):
        with self.assertRaisesRegex(ValueError, "either"):
            self.initialize(cleanup=True, reuse=True)


if __name__ == "__main__":
    unittest.main()
