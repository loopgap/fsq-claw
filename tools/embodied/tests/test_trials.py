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

    def trace(self, name, source="microduck.fake_io", period=20, rates=(50,) * 6, signal="loop_hz"):
        path = self.root / f"{name}.ndjson"
        rows = [{"schema": "claw.observations.v1", "source": source, "slots": len(rates), "period_ms": period}]
        for slot, rate in enumerate(rates):
            rows.append({"slot": slot, "started_us": slot * period * 1000, "latency_us": 100,
                         "session": name, "sequence": slot + 1, "captured_ms": slot * period,
                         "signals": {signal: rate}})
        rows.append({"end": True})
        path.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
        return path

    def record(self, path, *args, scenario="idle", code=0):
        return self.cli("record", path, "--scenario", scenario, "--environment", "fixture", *args, code=code)

    def goal(self, events, **changes):
        spec = {"schema": "claw.goal.v1", "scenario": "idle", "source": "microduck.fake_io",
                "period_ms": 20, "slots": 6, "signal": "loop_hz", "at_least": 45,
                "events": [{"event": name, "earliest_slot": low, "latest_slot": high}
                           for name, low, high in events]}
        path = self.root / "goal.json"
        path.write_text(json.dumps(spec | changes), encoding="utf-8")
        return path

    def test_goal_checks_the_whole_sequence_at_confirmation_time(self):
        path = self.trace("dip", rates=(50, 50, 40, 40, 50, 50))
        self.record(path, *self.build)
        sequence = [("met", 1, 1), ("lost", 2, 3), ("restored", 5, 5)]
        spec = self.goal(sequence)
        result = self.cli("check", path, "--goal", spec)
        self.assertEqual(result["status"], "matched")
        self.assertEqual(result["goal_sha256"], hashlib.sha256(spec.read_bytes()).hexdigest())
        self.assertEqual([(event["event"], event["slot"]) for event in result["events"]],
                         [("met", 1), ("lost", 3), ("restored", 5)])
        for events, reason, index in ((sequence[:1], "unexpected_event", 1),
                                      ([("unmet", 1, 1)], "wrong_event", 0)):
            with self.subTest(reason=reason):
                result = self.cli("check", path, "--goal", self.goal(events), code=1)
                self.assertEqual((result["status"], result["reason"], result["index"]),
                                 ("mismatch", reason, index))
        steady = self.trace("steady")
        self.record(steady, *self.build)
        result = self.cli("check", steady, "--goal", self.goal(sequence), code=1)
        self.assertEqual((result["reason"], result["index"]), ("missing_event", 1))

    def test_packaged_idle_goal_requires_a_warm_start(self):
        goal = CLI.parent / "goals/fake-io-idle.json"
        for name, first, code in (("warm", 50, 0), ("cold", 0, 1)):
            path = self.trace(name, period=100, rates=(first,) + (50,) * 19)
            self.record(path, *self.build)
            result = self.cli("check", path, "--goal", goal, code=code)
            self.assertEqual(result.get("reason", result["status"]), "outside_window" if code else "matched")

    def test_goal_detects_late_recovery_with_equal_counts(self):
        early = self.trace("early", rates=(50, 50, 40, 40, 50, 50, 50, 50))
        late = self.trace("late", rates=(50, 50, 40, 40, 40, 50, 50, 50))
        for path in (early, late):
            self.record(path, *self.build)
        self.assertEqual(self.cli("compare", early, late, *WATCH)["delta"], {"losses": 0, "recoveries": 0})
        spec = self.goal([("met", 1, 1), ("lost", 3, 3), ("restored", 5, 5)], slots=8)
        self.assertEqual(self.cli("check", early, "--goal", spec)["status"], "matched")
        report = self.cli("check", late, "--goal", spec, code=1)
        self.assertEqual((report["reason"], report["index"]), ("outside_window", 2))
        self.assertEqual(report["events"][2]["slot"], 6)

    def test_check_and_compare_distinguish_insufficient_evidence(self):
        baseline = self.trace("base")
        self.record(baseline, *self.build)
        for reason, rates, signal in (("warmup", (0,) * 6, "loop_hz"),
                                      ("signal_missing", (50,) * 6, "loop_freq"),
                                      ("unconfirmed_tail", (50,) * 5 + (40,), "loop_hz"),
                                      ("incomplete", (None,) + (50,) * 5, "loop_hz")):
            with self.subTest(reason=reason):
                path = self.trace(reason, rates=rates)
                self.record(path, *self.build)
                spec = self.goal([("met", 1, 1)], signal=signal)
                result = self.cli("check", path, "--goal", spec, code=1)
                self.assertEqual((result["status"], result["reason"]), ("inconclusive", reason))
                comparison = self.cli("compare", baseline, path, "--watch", signal, "45", code=1)
                self.assertIn("candidate_" + reason, comparison["reasons"])
                self.assertIsNone(comparison["delta"])

    def test_check_rejects_invalid_or_unrelated_goals_and_modified_traces(self):
        path = self.trace("steady")
        events = [("met", 1, 1)]
        self.cli("check", path, "--goal", self.goal(events), code=2)
        self.record(path, *self.build)
        for changes in ({"scenario": "walk"}, {"source": "microduck.hardware"}, {"period_ms": 20.0},
                        {"slots": 4}, {"extra": 1}, {"at_least": True}, {"schema": "unknown"}):
            with self.subTest(changes=changes):
                self.cli("check", path, "--goal", self.goal(events, **changes), code=2)
        for invalid in ([], [("met", 0, 1)], [("met", 1, 6)], [("met", True, 2)], [("met", 3, 2)],
                        [("other", 1, 1)], [("lost", 1, 1)], [("met", 1, 1), ("lost", 2, 2)]):
            with self.subTest(invalid=invalid):
                self.cli("check", path, "--goal", self.goal(invalid), code=2)
        self.trace("steady", rates=(48,) * 6)
        self.cli("check", path, "--goal", self.goal(events), code=2)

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
        contacts = (0,) * 11 + (1,) * 39 + (0,) * 20 + (1,) * 30
        path = self.trace("drop", "mujoco.sphere_plane", period=10, rates=contacts, signal="contacts")
        result = self.root / "drop.json"
        contact = {"sha256": hashlib.sha256(path.read_bytes()).hexdigest(), "session": "other", "lift_at_ms": 500}
        for session, code in (("other", 2), ("drop", 0)):
            contact["session"] = session
            result.write_text(json.dumps({"mujoco": "4.0.0", "native_engine": "4.0.0", "python": "3.12.16",
                                          "contact_trace": contact}), encoding="utf-8")
            self.record(path, "--build", result, scenario="sphere-drop", code=code)
        check = self.cli("check", path, "--goal", CLI.parent / "goals/sphere-lift.json")
        self.assertEqual(check["status"], "matched")
        [trial] = self.cli("list", self.root)
        self.assertEqual(trial["build"]["lift_at_ms"], 500)
        self.assertEqual(trial["trace_sha256"], contact["sha256"])
        path.write_bytes(path.read_bytes().replace(b"\r\n", b"\n").replace(b"\n", b" \n"))
        self.cli("list", self.root, code=2)

    def test_offline_package_binds_runtime_and_build_reports_before_recording(self):
        manifest = json.loads(self.manifest.read_bytes())
        target = manifest["target"]
        package = self.root / target
        host = package / "bin/claw"
        host.parent.mkdir(parents=True)
        host.write_bytes(self.host.read_bytes())
        manifest.update(variant="microduck", edition="embodied", artifactFile="claw",
                        features="--no-default-features --features microduck", profileDir="release",
                        adapter={"crate": "claw-microduck", "sourceTree": "c" * 40},
                        configTemplateSha256="d" * 64, runtimeFiles={}, evidence={})
        runtime = ("bin/claw-gateway", "lib/claw/libsqlite3.so.0", "bin/microduck_observe")
        reports = ("tree", "sqlite-features", "sqlite-symbols", "loader", "serve-help", "gateway-help", "gateway-version")
        for key, base, names in (("runtimeFiles", package, runtime),
                                 ("evidence", self.root, [f"{name}-{target}.txt" for name in reports])):
            for name in names:
                path = base / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(name.encode())
                manifest[key][name] = hashlib.sha256(path.read_bytes()).hexdigest()

        metadata = package / "artifact-manifest.json"
        build = ("--build", metadata, "--artifact", host)
        trace = self.trace("package")
        metadata.write_text(json.dumps(manifest))
        for changed in [*(package / name for name in runtime), self.root / f"loader-{target}.txt"]:
            with self.subTest(changed=changed):
                original = changed.read_bytes()
                changed.write_bytes(b"replacement")
                self.record(trace, *build, code=2)
                changed.write_bytes(original)
        for patch in ({"adapter": None}, {"features": "linux-embedded"}, {"runtimeFiles": {}},
                      {"evidence": {}}, {"target": "../other"}, {"profileDir": "embedded-release"}):
            with self.subTest(patch=patch):
                metadata.write_text(json.dumps({**manifest, **patch}))
                self.record(trace, *build, code=2)
        stripped = {k: v for k, v in manifest.items() if k not in ("runtimeFiles", "configTemplateSha256", "evidence")}
        metadata.write_text(json.dumps(stripped))
        self.record(trace, *build, code=2)
        metadata.write_text(json.dumps(manifest))
        trial = self.record(trace, *build)
        self.assertEqual(trial["build"]["variant"], "microduck")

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
