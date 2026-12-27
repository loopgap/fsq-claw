import io
import json
from pathlib import Path
import subprocess
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import observations


HEADER = {"schema": "claw.observations.v1", "source": "lab.fixture", "period_ms": 50, "slots": 2}
END = {"end": True}
FIRST = {"slot": 0, "started_us": 0, "latency_us": 400, "session": "s1", "sequence": 12,
         "captured_ms": 345, "signals": {"velocity": [0.4, -2], "force": -1}}
SECOND = {"slot": 1, "started_us": 50000, "latency_us": 100, "session": "s1", "sequence": 16,
          "captured_ms": 393, "signals": {"velocity": [0.1, 1], "force": 0}}


def analyze(*rows, watch=None):
    data = "".join(json.dumps(row) + "\n" for row in rows)
    return observations.analyze(io.BytesIO(data.encode()), watch)


def contact(slot, value, **changes):
    return FIRST | {"slot": slot, "started_us": slot * 50000, "captured_ms": slot * 50,
                    "sequence": 3 * slot, "signals": {"contacts": value}} | changes


class ObservationTests(unittest.TestCase):
    def test_fake_io_loop_rate_waits_for_the_first_measurement(self):
        header = HEADER | {"source": "microduck.fake_io"}
        events = []

        def replay(rates, minimum):
            rows = [contact(i, 0, signals={"loop_hz": rate, "loop_missed": 0})
                    for i, rate in enumerate(rates)]
            watch = observations.ThresholdWatch("loop_hz", minimum, events.append)
            return analyze(header | {"slots": len(rows)}, *rows, END, watch=watch)

        cold = replay([0, 0], 0)
        self.assertEqual(events, [])
        self.assertEqual(cold["status"], "complete")
        self.assertEqual(cold["condition"]["state"], "unknown")
        self.assertEqual(cold["signals"]["loop_hz"],
                         {"samples": 0, "warmup_samples": 2, "min": None, "max": None})
        self.assertEqual(cold["signals"]["loop_missed"]["samples"], 2)

        missing = replay([0, None, 0, 0], 45)
        self.assertEqual(missing["status"], "degraded")
        self.assertEqual(missing["condition"]["state"], "unknown")
        self.assertEqual(missing["signals"]["loop_hz"]["warmup_samples"], 3)

        report = replay([0, 0, 50, 50, 0, 0, 49, 49], 45)
        self.assertEqual(report["status"], "complete")
        self.assertEqual(report["signals"]["loop_hz"],
                         {"samples": 6, "warmup_samples": 2, "min": 0, "max": 50})
        self.assertEqual([(e["event"], e["slot"]) for e in events],
                         [("met", 3), ("lost", 5), ("restored", 7)])

    def test_watch_cli_keeps_capture_quality_separate_from_final_condition(self):
        command = [sys.executable, "-B", observations.__file__, "-", "--watch", "contacts", "1"]
        for values, state, code in [([1, 1], "met", 0), ([0, 0], "unmet", 1), ([1, 0], "unknown", 1)]:
            rows = [HEADER, contact(0, values[0]), contact(1, values[1]), END]
            data = "".join(json.dumps(row) + "\n" for row in rows)
            with self.subTest(values=values):
                result = subprocess.run(command, input=data, text=True, capture_output=True, timeout=10)
                self.assertEqual(result.returncode, code, result.stderr)
                *events, report = map(json.loads, result.stdout.splitlines())
                self.assertEqual(report["status"], "complete")
                self.assertEqual(report["condition"]["state"], state)
                self.assertEqual([e["event"] for e in events], [] if state == "unknown" else [state])

    def test_contact_loss_and_recovery_require_two_fresh_frames_each(self):
        events = []
        watch = observations.ThresholdWatch("contacts", 1, events.append)
        values = [0, 0, 1, 1, 1, 0, 1, 1, 0, 0, 1, 1]
        rows = [contact(i, value) for i, value in enumerate(values)]
        report = analyze(HEADER | {"slots": len(rows)}, *rows, END, watch=watch)
        self.assertEqual([(e["event"], e["slot"], e["captured_ms"]) for e in events], [
            ("unmet", 1, 50), ("met", 3, 150), ("lost", 9, 450), ("restored", 11, 550)])
        self.assertEqual((events[2]["first_slot"], events[2]["first_captured_ms"]), (8, 400))
        self.assertEqual(report["condition"], {"signal": "contacts", "at_least": 1, "state": "met",
                                              "confirmed_slot": 11, "losses": 1, "recoveries": 1})
        self.assertEqual(report["status"], "complete")

    def test_incomplete_evidence_cannot_confirm_or_extend_a_condition(self):
        for middle in ([], [contact(1, None)], [contact(1, 1, captured_ms=0)],
                       [contact(1, 1, latency_us=50001)],
                       [{"slot": 1, "started_us": 50000, "latency_us": 1, "error": "busy"}]):
            events = []
            watch = observations.ThresholdWatch("contacts", 1, events.append)
            with self.subTest(middle=middle):
                report = analyze(HEADER | {"slots": 3}, contact(0, 1), *middle,
                                 contact(2, 1, started_us=100010), END, watch=watch)
                self.assertEqual(events, [])
                self.assertEqual(report["condition"]["state"], "unknown")
        for tail in ([], [END], [contact(2, 0), END], [contact(2, 1, captured_ms=150), END],
                     [contact(2, 1, latency_us=50001), END], [contact(2, 1)]):
            with self.subTest(tail=tail):
                events = []
                watch = observations.ThresholdWatch("contacts", 1, events.append)
                report = analyze(HEADER | {"slots": 3}, contact(0, 1), contact(1, 1), *tail, watch=watch)
                self.assertEqual(events[0]["event"], "met")
                self.assertEqual(report["condition"]["losses"], 0)
                self.assertEqual(report["condition"]["state"], "unknown")

    def test_watch_validates_threshold_and_rejects_vectors(self):
        for value in (True, None, float("inf"), float("nan"), "1"):
            with self.subTest(value=value), self.assertRaises(ValueError):
                observations.ThresholdWatch("contacts", value, self.fail)
        for latency in (400, 50001):
            watch = observations.ThresholdWatch("velocity", 0, self.fail)
            with self.subTest(latency=latency), self.assertRaisesRegex(ValueError, "scalar"):
                analyze(HEADER, FIRST | {"latency_us": latency}, END, watch=watch)

    def test_distinct_clocks_and_axes_despite_shared_sequence_gaps(self):
        report = analyze(HEADER, FIRST, SECOND, END)
        self.assertEqual(report["status"], "complete")
        self.assertEqual(report["missing_slots"], 0)
        self.assertEqual(report["samples"], 2)
        self.assertEqual(report["latency_us"], {"p50": 100, "p95": 400, "p99": 400, "max": 400})
        self.assertEqual(report["capture_interval_ms"]["max"], 48)
        self.assertEqual(report["signals"]["velocity"], {"samples": 2, "min": [0.1, -2], "max": [0.4, 1]})
        self.assertEqual(report["signals"]["force"], {"samples": 2, "min": -1, "max": 0})

    def test_skipped_schedules_rpc_errors_and_late_replies_are_separate(self):
        busy = {"slot": 2, "started_us": 101000, "latency_us": 49000, "error": "busy"}
        report = analyze(HEADER | {"slots": 4}, FIRST | {"started_us": 48000, "latency_us": 3000}, busy, END)
        self.assertEqual(report["status"], "degraded")
        self.assertEqual(report["late_slots"], 1)
        self.assertEqual(report["missing_slots"], 2)
        self.assertEqual(report["rpc_errors"], 1)
        self.assertEqual(report["latency_us"]["max"], 49000)
        self.assertEqual(report["samples"], 1)
        self.assertIsNone(report["capture_interval_ms"])

    def test_duplicate_capture_is_not_fresh(self):
        report = analyze(HEADER, FIRST, SECOND | {"captured_ms": 345}, END)
        self.assertEqual(report["status"], "degraded")
        self.assertEqual(report["repeated_captures"], 1)
        self.assertEqual(report["samples"], 1)
        self.assertEqual(report["signals"]["velocity"]["min"], [0.4, -2])

    def test_first_nonempty_value_on_a_duplicate_still_fixes_the_shape(self):
        first = contact(0, None)
        duplicate = contact(1, [4], captured_ms=0)
        for changed in (4, [4, 5]):
            with self.subTest(value=changed), self.assertRaisesRegex(ValueError, "shape changed"):
                analyze(HEADER | {"slots": 3}, first, duplicate, contact(2, changed), END)
        report = analyze(HEADER | {"slots": 3}, first, duplicate, contact(2, [2]), END)
        self.assertEqual(report["signals"]["contacts"], {"samples": 1, "min": [2], "max": [2]})

    def test_missing_data_is_not_zero(self):
        for signals in ({}, {"velocity": [], "force": None}):
            with self.subTest(signals=signals):
                report = analyze(HEADER, FIRST | {"signals": signals}, SECOND | {"signals": signals}, END)
                self.assertEqual(report["status"], "degraded")
                for stat in report["signals"].values():
                    self.assertEqual(stat, {"samples": 0, "min": None, "max": None})
                report = analyze(HEADER, FIRST, SECOND | {"signals": signals}, END)
                self.assertEqual(report["status"], "degraded")
                self.assertEqual(report["signals"]["force"], {"samples": 1, "min": -1, "max": -1})

    def test_missing_end_marker_preserves_partial_evidence(self):
        report = analyze(HEADER, FIRST, SECOND)
        self.assertEqual(report["status"], "interrupted")
        self.assertEqual(report["samples"], 2)
        self.assertIsNone(analyze(HEADER)["latency_us"])

    def test_reject_ambiguous_identity_timing_or_signal_shapes(self):
        for change in ({"slot": 0}, {"slot": 2}, {"sequence": 12}, {"sequence": False}, {"captured_ms": 344},
                       {"started_us": 49999}, {"latency_us": -1}, {"session": "s2"}, {"error": "busy"},
                       {"signals": {"velocity": [1]}}, {"signals": {"force": [1]}}, {"signals": {"a": True}},
                       {"signals": {"a": [float("inf")]}}, {"signals": {"a": float("nan")}},
                       {"signals": {"a": [0] * 129}}, {"signals": {str(i): i for i in range(64)}}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                analyze(HEADER, FIRST, SECOND | change, END)
        with self.assertRaises(ValueError):
            analyze(HEADER, FIRST | {"latency_us": 50001}, SECOND, END)

    def test_bound_input_and_reject_unexpected_frames(self):
        for change in ({"slots": 4097}, {"slots": True}, {"period_ms": 0}, {"source": " "}, {"schema": "v2"}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                analyze(HEADER | change, FIRST, END)
        for suffix in ([END, END], [{"end": 1}], [END, SECOND]):
            with self.subTest(suffix=suffix), self.assertRaises(ValueError):
                analyze(HEADER, FIRST, *suffix)
        stream = io.BytesIO(b" " * 100000)
        with self.assertRaisesRegex(ValueError, "16 KiB"):
            observations.analyze(stream)
        self.assertEqual(stream.tell(), observations.MAX_LINE + 1)
        with self.assertRaisesRegex(ValueError, "duplicate"):
            observations.analyze(io.BytesIO(b'{"slots":1,"slots":2}'))


if __name__ == "__main__":
    unittest.main()
