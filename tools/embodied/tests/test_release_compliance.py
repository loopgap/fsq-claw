"""Offline release-compliance contracts without installing generator tools."""

import importlib.util
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[3]
SPEC = importlib.util.spec_from_file_location("release_compliance", ROOT / "scripts/generate-release-compliance.py")
gate = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(gate)


class ReleaseComplianceTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="compliance contracts ", dir=ROOT / ".tmp")
        self.addCleanup(self.temporary.cleanup)
        self.directory = Path(self.temporary.name)
        self.root = self.directory / "repo"
        self.root.mkdir()
        self.staging = self.directory / "output"
        files = {"Cargo.toml": '[workspace]\nmembers=["crates/claw", "services/gateway-rust", "xtask"]\n',
                 "crates/claw/Cargo.toml": '[package]\nname="claw"\nversion="0.1.0"\n',
                 "services/gateway-rust/Cargo.toml": '[package]\nname="gateway"\nversion="0.1.0"\n',
                 "xtask/Cargo.toml": '[package]\nname="xtask"\nversion="0.1.0"\n',
                 "src/main.rs": "fn main() {}\n", "services/gateway-rust/src/lib.rs": "// gateway\n",
                 "xtask/src/main.rs": "fn main() {}\n", ".cargo/config.toml": "[net]\noffline=true\n"}
        files.update({name: "{}" if name.endswith(".json") else "fixture\n" for name in gate.REQUIRED_INPUTS if name != "Cargo.toml"})
        for name, text in files.items():
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")
        self.tools = {}
        tools = self.directory / "tools"
        tools.mkdir()
        for name in ("git", "cargo", "cargo-cyclonedx", "cargo-about", "node", "npm"):
            path = tools / name
            path.write_text(f"fixture {name}\n", encoding="utf-8")
            self.tools[name] = str(path)
        if os.name == "nt":
            cmd = tools / "npm.cmd"
            cmd.write_text("official fixture launcher\n", encoding="utf-8")
            cli = tools / "node_modules/npm/bin/npm-cli.js"
            cli.parent.mkdir(parents=True)
            cli.write_text("// official fixture npm CLI\n", encoding="utf-8")
            self.tools["npm.cmd"] = str(cmd)
        self.calls = []
        self.git_status = ""
        self.bad_json = False
        self.mutate = None
        self.cyclonedx_version = "cargo-cyclonedx 0.5.9"
        self.fail_generation = False

    def run_command(self, command, **options):
        self.calls.append((command, options))
        if Path(command[0]).name == "git":
            if "rev-parse" in command:
                return subprocess.CompletedProcess(command, 0, "a" * 40 + "\n")
            if "status" in command:
                return subprocess.CompletedProcess(command, 0, self.git_status)
            return subprocess.CompletedProcess(command, 0, "1730000000\n")
        if command[-1] == "--version":
            if "cyclonedx" in command:
                output = self.cyclonedx_version
            elif "about" in command:
                output = "cargo-about 0.9.1"
            elif "cyclonedx-npm" in command:
                output = "6.0.0"
            elif Path(command[0]).name == "node" and len(command) == 2:
                output = "v24.14.0"
            else:
                output = "11.10.0"
            return subprocess.CompletedProcess(command, 0, output)
        self.assertEqual(options["env"]["CARGO_NET_OFFLINE"], "true")
        self.assertEqual(options["env"]["BOM_REPRODUCIBLE"], "1")
        self.assertEqual(options["env"]["SOURCE_DATE_EPOCH"], "1730000000")
        if self.fail_generation:
            return subprocess.CompletedProcess(command, 42, "fixture generator failure")
        if "cyclonedx" in command:
            workspace = Path(options["cwd"])
            self.assertTrue((workspace / "services/gateway-rust/Cargo.toml").is_file())
            self.assertTrue((workspace / "xtask/Cargo.toml").is_file())
            self.assertIn("metadata-only", (workspace / "xtask/src/main.rs").read_text(encoding="utf-8"))
            (workspace / "claw.cdx.json").write_text('{"bomFormat":"CycloneDX"}', encoding="utf-8")
        else:
            target = Path(command[command.index("--output-file") + 1])
            target.write_text(("not JSON" if self.bad_json else "{}") if target.suffix == ".json" else "<html>licenses</html>", encoding="utf-8")
            if self.mutate:
                mutation, self.mutate = self.mutate, None
                mutation()
        return subprocess.CompletedProcess(command, 0, "fixture generated\n")

    def generate(self, epoch=None):
        with mock.patch.object(os, "environ", {}):
            return gate.generate(self.root, self.staging, epoch,
                                 runner=self.run_command, resolver=self.tools.get)

    def test_generation_preserves_schema_and_all_workspace_inputs(self):
        index = self.generate()
        self.assertEqual(index["schemaVersion"], 1)
        self.assertTrue(index["repositoryStable"])
        self.assertEqual(index["head"], "a" * 40)
        self.assertEqual(index["sourceDateEpoch"], 1730000000)
        self.assertEqual(index["tools"]["cargoCyclonedx"], "0.5.9")
        self.assertEqual(index["tools"]["binarySha256"], index["tools"]["binarySha256Final"])
        self.assertEqual(index["inputs"]["initial"], index["inputs"]["final"])
        self.assertIn("services/gateway-rust/Cargo.toml", index["inputs"]["initial"])
        self.assertIn("xtask/Cargo.toml", index["inputs"]["initial"])
        self.assertIn(".cargo/config.toml", index["inputs"]["initial"])
        for artifact in index["artifacts"]:
            self.assertEqual(artifact["sha256"], gate.sha(self.staging / artifact["name"]))
        self.assertEqual(json.loads((self.staging / "sbom-index.json").read_text(encoding="utf-8")), index)
        self.assertFalse(any((self.root / ".tmp").iterdir()))
        argv = [command for command, _ in self.calls]
        self.assertTrue(any("--locked" in command and "cyclonedx" in command for command in argv))
        self.assertTrue(all("--offline" in command for command in argv if "cyclonedx-npm" in command))
        self.assertFalse(any("install" in command or "pwsh" in command for command in argv))

    def test_dirty_repository_stops_before_generators(self):
        self.git_status = " M Cargo.toml\n"
        with self.assertRaisesRegex(ValueError, "clean repository before"):
            self.generate()
        self.assertTrue(all(Path(command[0]).name == "git" for command, _ in self.calls))

    def test_existing_output_is_preserved(self):
        self.staging.mkdir()
        output = self.staging / "rust.cdx.json"
        output.write_text("original", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "refusing to overwrite"):
            self.generate()
        self.assertEqual(output.read_text(encoding="utf-8"), "original")
        self.assertEqual(self.calls, [])

    def test_version_mismatch_is_not_prefix_accepted(self):
        self.cyclonedx_version = "cargo-cyclonedx 0.5.90"
        with self.assertRaisesRegex(ValueError, "required version 0.5.9"):
            self.generate()

    def test_negative_or_malformed_epoch_is_rejected(self):
        for value in (-1, "1.0", "abc", 2**63):
            with self.subTest(value=value), self.assertRaisesRegex(ValueError, "SOURCE_DATE_EPOCH"):
                self.generate(value)

    def test_generator_error_preserves_diagnostic_and_removes_owned_outputs(self):
        self.fail_generation = True
        with self.assertRaisesRegex(ValueError, "42.*fixture generator failure"):
            self.generate()
        self.assertEqual(list(self.staging.iterdir()), [])
        self.assertFalse(any((self.root / ".tmp").iterdir()))

    def test_malformed_json_fails_and_cleans_only_own_outputs(self):
        self.staging.mkdir()
        other = self.staging / "notes.txt"
        other.write_text("preserve", encoding="utf-8")
        self.bad_json = True
        with self.assertRaises(ValueError):
            self.generate()
        self.assertEqual(list(self.staging.iterdir()), [other])

    def test_input_content_and_added_manifest_drift_fail(self):
        for name, mutation in (
                ("changed", lambda: (self.root / "Cargo.lock").write_text("changed", encoding="utf-8")),
                ("added", lambda: ((self.root / "crates/new").mkdir(),
                                    (self.root / "crates/new/Cargo.toml").write_text("[package]\nname='new'\n", encoding="utf-8")))):
            with self.subTest(name=name):
                self.mutate = mutation
                with self.assertRaisesRegex(ValueError, "input drift"):
                    self.generate()
                self.assertEqual(list(self.staging.iterdir()), [])

    def test_tool_binary_drift_fails(self):
        self.mutate = lambda: Path(self.tools["cargo-about"]).write_text("changed tool", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "tool binary drift"):
            self.generate()
        self.assertEqual(list(self.staging.iterdir()), [])

    def test_final_repository_change_fails(self):
        self.mutate = lambda: setattr(self, "git_status", "?? unexpected-source.rs\n")
        with self.assertRaisesRegex(ValueError, "repository changed"):
            self.generate()
        self.assertEqual(list(self.staging.iterdir()), [])

    def test_caller_environment_is_unchanged(self):
        with mock.patch.object(os, "environ", {"SOURCE_DATE_EPOCH": "1730000000", "BOM_REPRODUCIBLE": "old",
                                               "CARGO_NET_OFFLINE": "false"}):
            original = dict(os.environ)
            index = gate.generate(self.root, self.staging, runner=self.run_command, resolver=self.tools.get)
            self.assertEqual(index["sourceDateEpoch"], 1730000000)
            self.assertEqual(dict(os.environ), original)
        self.assertFalse(any("show" in command for command, _ in self.calls))

    def test_powershell_tool_fixture_is_rejected_without_launching(self):
        command = self.directory / "fixture.ps1"
        command.write_text("exit 0\n", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "PowerShell entry points"):
            gate.resolve_tool("cargo", resolver=lambda name: str(command))

    def test_metadata_capacity_is_enforced(self):
        with mock.patch.object(gate, "MAX_METADATA_BYTES", 1):
            with self.assertRaisesRegex(ValueError, "16 MiB budget"):
                self.generate()
        self.assertEqual(list(self.staging.iterdir()), [])

    def test_outside_workspace_member_is_rejected(self):
        (self.root / "Cargo.toml").write_text('[workspace]\nmembers=["../outside"]\n', encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "outside repository"):
            self.generate()

    def test_dangling_staging_link_is_rejected_before_write(self):
        self.staging.mkdir()
        path = self.staging / "rust.cdx.json"
        try:
            path.symlink_to(self.directory / "absent")
        except OSError:
            self.skipTest("host does not permit symlinks")
        with self.assertRaisesRegex(ValueError, "refusing to overwrite"):
            self.generate()


if __name__ == "__main__":
    unittest.main()
