import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


CLI = Path(__file__).resolve().parents[1] / "trials.py"
WATCH = ("--watch", "loop_hz", "45")


class TrialTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.host = self.root / "claw-pc-agent"
        self.host.write_bytes(b"host")
        self.manifest = self.root / "artifact-manifest.json"
        self.manifest.write_text(json.dumps({
            "schemaVersion": 1, "variant": "pc-agent", "target": "x86_64-unknown-linux-gnu",
            "platform": "linux", "profile": "release", "commit": "a" * 40, "headSha": "a" * 40,
            "provenance": {"headSha": "a" * 40}, "lockfiles": {"Cargo.lock": "b" * 64},
            "artifactFile": self.host.name, "sizeBytes": self.host.stat().st_size,
            "artifactSha256": hashlib.sha256(self.host.read_bytes()).hexdigest(),
        }), encoding="utf-8")
        self.build = ("--build", self.manifest, "--artifact", self.host)

    def cli(self, *args, code=0):
        result = subprocess.run([sys.executable, "-B", CLI, *args], capture_output=True,
                                encoding="utf-8", timeout=10)
        self.assertEqual(result.returncode, code, result.stderr or result.stdout)
        if code == 2:
            self.assertTrue(result.stderr)
            self.assertNotIn("Traceback", result.stderr)
            self.assertEqual(result.stdout, "")
            return
        return json.loads(result.stdout)

    def trace(self, name, source="microduck.fake_io", period=20, rates=(50,) * 6):
        path = self.root / f"{name}.ndjson"
        rows = [{"schema": "claw.observations.v1", "source": source, "slots": len(rates), "period_ms": period}]
        for slot, rate in enumerate(rates):
            rows.append({"slot": slot, "started_us": slot * period * 1000, "latency_us": 100,
                         "session": name, "sequence": slot + 1, "captured_ms": slot * period,
                         "signals": {"loop_hz": rate}})
        rows.append({"end": True})
        path.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
        return path

    def record(self, path, *args, scenario="idle", code=0):
        return self.cli("record", path, "--scenario", scenario, "--environment", "fixture", *args, code=code)

    def test_compare_preserves_transitions_even_when_both_end_met(self):
        baseline = self.trace("baseline")
        self.record(baseline, *self.build)
        candidate = self.trace("candidate", "microduck.hardware", rates=(50, 50, 40, 40, 50, 50))
        daemon = self.root / "robotd"
        daemon.write_bytes(b"daemon")
        build = self.root / "build.json"
        build.write_text(json.dumps({
            "schemaVersion": 1, "sourceCommit": "c" * 40, "sourceTree": "d" * 40,
            "originalCargoLockSha256": "e" * 64, "agentPatchSha256": "f" * 64, "archiveSha256": "a" * 64,
            "target": "aarch64-unknown-linux-gnu", "profile": "release",
            "artifact": {"bytes": daemon.stat().st_size, "sha256": hashlib.sha256(daemon.read_bytes()).hexdigest()},
        }), encoding="utf-8")
        calibration = self.root / "calibration.json"
        calibration.write_bytes(b'{"offset": 0.1}')
        self.record(candidate, "--build", build, "--artifact", daemon,
                    "--device", "bench", "--calibration", calibration)
        self.assertEqual(len(self.cli("list", self.root)), 2)
        result = self.cli("compare", baseline, candidate, *WATCH)
        self.assertEqual(result["status"], "comparable")
        for role, source in (("baseline", "microduck.fake_io"), ("candidate", "microduck.hardware")):
            self.assertEqual(result[role]["source"], source)
            self.assertEqual(result[role]["condition"]["state"], "met")
            self.assertTrue(result[role]["build"])
        self.assertEqual((result["delta"]["losses"], result["delta"]["recoveries"]), (1, 1))

    def test_hardware_comparison_requires_same_device_and_calibration(self):
        calibration = self.root / "calibration.json"
        calibration.write_bytes(b'{"offset": 0.1}')
        baseline = self.trace("baseline", "microduck.hardware")
        self.record(baseline, *self.build, "--device", "bench", "--calibration", calibration)
        for reason, device, offset in (("device", "other", 0.1), ("calibration_sha256", "bench", 0.2)):
            with self.subTest(reason=reason):
                calibration.write_text(json.dumps({"offset": offset}), encoding="utf-8")
                candidate = self.trace(reason, "microduck.hardware")
                self.record(candidate, *self.build, "--device", device, "--calibration", calibration)
                result = self.cli("compare", baseline, candidate, *WATCH, code=1)
                self.assertEqual(result["reasons"], [reason])
                self.assertIsNone(result["delta"])

    def test_incompatible_traces_never_produce_deltas(self):
        baseline = self.trace("baseline")
        self.record(baseline, *self.build)
        for name, scenario, options in (("other", "walk", {}), ("slow", "idle", {"period": 40}),
                                       ("gap", "idle", {"rates": (50, None, 50, 50, 50, 50)})):
            candidate = self.trace(name, **options)
            self.record(candidate, *self.build, scenario=scenario)
            with self.subTest(name=name):
                report = self.cli("compare", baseline, candidate, *WATCH, code=1)
                self.assertEqual(report["status"], "incompatible")
                self.assertIsNone(report["delta"])
        self.cli("compare", baseline, baseline, *WATCH, code=1)

    def test_reject_unbound_inputs_overwrite_and_changed_trace(self):
        self.record(self.trace("unknown", "lab.unknown"), *self.build, code=2)
        hardware = self.trace("hardware", "microduck.hardware")
        self.record(hardware, *self.build, "--device", "bench", code=2)
        empty = self.root / "empty.json"
        empty.touch()
        self.record(hardware, *self.build, "--device", "bench", "--calibration", empty, code=2)
        trace = self.trace("test")
        receipt = self.root / "test.ndjson.trial.json"
        self.host.write_bytes(b"edit")
        self.record(trace, *self.build, code=2)
        self.assertFalse(receipt.exists())
        self.host.write_bytes(b"host")
        self.record(trace, *self.build)
        original = receipt.read_bytes()
        self.record(trace, *self.build, scenario="other", code=2)
        self.assertEqual(receipt.read_bytes(), original)
        self.assertEqual(len(self.cli("list", self.root)), 1)
        self.trace("test", rates=(49,) * 6)
        self.cli("list", self.root, code=2)

    def test_mujoco_result_binds_the_session_and_raw_trace(self):
        path = self.trace("drop", "mujoco.sphere_plane")
        result = self.root / "drop.json"
        contact = {"sha256": hashlib.sha256(path.read_bytes()).hexdigest(), "session": "other", "lift_at_ms": 500}
        for session, code in (("other", 2), ("drop", 0)):
            contact["session"] = session
            result.write_text(json.dumps({"mujoco": "4.0.0", "native_engine": "4.0.0", "python": "3.12.16",
                                          "contact_trace": contact}), encoding="utf-8")
            self.record(path, "--build", result, code=code)
        [trial] = self.cli("list", self.root)
        self.assertEqual(trial["build"]["lift_at_ms"], 500)
        self.assertEqual(trial["trace_sha256"], contact["sha256"])
        path.write_bytes(path.read_bytes().replace(b"\r\n", b"\n").replace(b"\n", b" \n"))
        self.cli("list", self.root, code=2)

    def test_rejects_drift_in_build_identity_and_receipt(self):
        path = self.trace("handoff")
        original = self.manifest.read_bytes()
        manifest = json.loads(original)
        manifest["provenance"]["headSha"] = "d" * 40
        self.manifest.write_text(json.dumps(manifest), encoding="utf-8")
        self.record(path, *self.build, code=2)
        self.manifest.write_bytes(original)
        self.record(path, *self.build)
        receipt = self.root / "handoff.ndjson.trial.json"
        receipt.write_bytes(receipt.read_bytes().replace(b'"idle"', b'"walk"'))
        self.cli("list", self.root, code=2)
        self.cli("compare", path, path, *WATCH, code=2)

    def test_time_gap_before_a_confirmed_tail_invalidates_comparison(self):
        baseline, late = self.trace("base"), self.trace("late")
        rows = [json.loads(line) for line in late.read_bytes().splitlines()]
        for row in rows[3:-1]:
            row["captured_ms"] += 20
        late.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
        for path in (baseline, late):
            self.record(path, *self.build)
        report = self.cli("compare", baseline, late, *WATCH, code=1)
        self.assertEqual(report["candidate"]["condition"]["state"], "met")
        self.assertEqual(report["reasons"], ["candidate_capture_gap"])
        self.assertIsNone(report["delta"])

    def test_checksum_alone_cannot_replace_required_metadata(self):
        path = self.trace("base")
        trial = self.record(path, *self.build)
        receipt = self.root / "base.ndjson.trial.json"
        for key in ("scenario", "environment", "build"):
            with self.subTest(key=key):
                damaged = {k: v for k, v in trial.items() if k != key}
                digest = hashlib.sha256(json.dumps(damaged, sort_keys=True).encode()).hexdigest()
                receipt.write_text(json.dumps({**damaged, "receipt_sha256": digest}), encoding="utf-8")
                self.cli("list", self.root, code=2)
                self.cli("compare", path, path, *WATCH, code=2)
