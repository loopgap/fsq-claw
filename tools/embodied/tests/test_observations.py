import hashlib
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import observations
import trials


HEADER = {"schema": "claw.observations.v1", "source": "lab.fixture", "period_ms": 50, "slots": 2}
END = {"end": True}
FIRST = {"slot": 0, "started_us": 0, "latency_us": 400, "session": "s1", "sequence": 12,
         "captured_ms": 345, "signals": {"velocity": [0.4, -2], "force": -1}}
SECOND = {"slot": 1, "started_us": 50000, "latency_us": 100, "session": "s1", "sequence": 16,
          "captured_ms": 393, "signals": {"velocity": [0.1, 1], "force": 0}}
MONITOR_HEADER = {"schema": "claw.monitor.v1", "frames": 2}
MONITOR_FIRST = {"captured_ns": 1000000, "received_ns": 1000100, "ready_ns": 1000140,
                 "loop_hz": 0.0, "loop_missed": 7}
MONITOR_SECOND = {"captured_ns": 2000000, "received_ns": 2000080, "ready_ns": 2000100,
                  "loop_hz": 49.5, "loop_missed": 9}


def analyze(*rows, watch=None):
    data = "".join(json.dumps(row) + "\n" for row in rows)
    return observations.analyze(io.BytesIO(data.encode()), watch)


def analyze_monitor(*rows):
    data = "".join(json.dumps(row) + "\n" for row in rows)
    return observations.analyze_monitor(io.BytesIO(data.encode()))


def contact(slot, value, **changes):
    return FIRST | {"slot": slot, "started_us": slot * 50000, "captured_ms": slot * 50,
                    "sequence": 3 * slot, "signals": {"contacts": value}} | changes


class ObservationTests(unittest.TestCase):
    def test_progress_is_flushed_before_reading_the_next_slot(self):
        def rows():
            yield HEADER
            yield FIRST
            output.assert_called_once()
            self.assertTrue(output.call_args.kwargs["flush"])
            self.assertEqual(json.loads(output.call_args.args[0])["processed_slots"], 1)
            yield SECOND
            yield END

        with patch("builtins.print") as output, patch.object(observations, "records", return_value=rows()):
            report = observations.analyze(None, progress_every=1)
        self.assertEqual(output.call_count, 2)
        self.assertEqual(report, analyze(HEADER, FIRST, SECOND, END))

    def test_progress_coalesces_gaps_and_counts_errors_repeats_and_late_slots(self):
        duplicate = SECOND | {"captured_ms": FIRST["captured_ms"], "latency_us": 50001}
        busy = {"slot": 5, "started_us": 250000, "latency_us": 123, "error": "busy"}
        rows = [HEADER | {"slots": 7}, FIRST, duplicate, busy, END]
        data = b"".join(json.dumps(row).encode() + b"\n" for row in rows)
        events = []
        with patch.object(observations, "emit", events.append):
            report = observations.analyze(io.BytesIO(data), progress_every=2)
        self.assertEqual([e["processed_slots"] for e in events], [2, 6, 7])
        self.assertEqual([e["slot_latency_us"] for e in events], [50001, 123, None])
        self.assertEqual([e["missing_slots"] for e in events], [0, 3, 4])
        self.assertEqual([e["rpc_errors"] for e in events], [0, 1, 1])
        self.assertEqual(events[-1], {
            "event": "progress", "source": "lab.fixture", "session": "s1", "processed_slots": 7,
            "slots": 7, "attempts": 3, "samples": 1, "missing_slots": 4, "rpc_errors": 1,
            "late_slots": 1, "repeated_captures": 1, "slot_latency_us": None,
        })
        self.assertEqual((report["late_rpc_slots"], report["late_offset_slots"]), (1, 0))
        self.assertEqual(report, analyze(*rows))

    def test_progress_cli_preserves_watch_and_interrupted_tail(self):
        command = [sys.executable, "-B", observations.__file__, "-", "--watch", "contacts", "1"]
        rows = [HEADER | {"slots": 3}, contact(0, 1), contact(1, 1)]
        data = "".join(json.dumps(row) + "\n" for row in rows)
        for interval, code in [(3, 1), (0, 2), (4097, 2)]:
            with self.subTest(interval=interval):
                result = subprocess.run([*command, "--progress-every", str(interval)], input=data,
                                        text=True, capture_output=True, timeout=10)
                self.assertEqual(result.returncode, code, result.stderr)
                if code == 2:
                    self.assertEqual(result.stdout, "")
                    continue
                met, progress, report = map(json.loads, result.stdout.splitlines())
                self.assertEqual(met["event"], "met")
                self.assertEqual(progress["processed_slots"], 2)
                self.assertEqual(progress["missing_slots"], 0)
                self.assertEqual(report["status"], "interrupted")
                self.assertEqual(report["missing_slots"], 1)
                self.assertEqual(report["condition"]["state"], "unknown")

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
        self.assertEqual((report["late_rpc_slots"], report["late_offset_slots"]), (0, 1))
        self.assertEqual(report["start_offset_us"], {"p50": 1000, "p95": 48000, "p99": 48000, "max": 48000})
        self.assertEqual(report["missing_slots"], 2)
        self.assertEqual(report["rpc_errors"], 1)
        self.assertEqual(report["latency_us"]["max"], 49000)
        self.assertEqual(report["samples"], 1)
        self.assertIsNone(report["capture_interval_ms"])

    def test_one_period_rpc_is_late_only_with_a_start_offset(self):
        watch = observations.ThresholdWatch("contacts", 1, self.fail)
        on_time = contact(0, 1, latency_us=50000)
        late = contact(1, 1, started_us=50001, latency_us=50000)
        busy = {"slot": 2, "started_us": 100002, "latency_us": 50001, "error": "busy"}
        report = analyze(HEADER | {"slots": 3}, on_time, late, busy, END, watch=watch)
        self.assertEqual(report["start_offset_us"], {"p50": 1, "p95": 2, "p99": 2, "max": 2})
        self.assertEqual(report["late_slots"], 2)
        self.assertEqual((report["late_rpc_slots"], report["late_offset_slots"]), (1, 1))
        self.assertEqual(report["condition"]["state"], "unknown")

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
        empty = analyze(HEADER)
        self.assertIsNone(empty["latency_us"])
        self.assertIsNone(empty["start_offset_us"])
        self.assertEqual((empty["late_rpc_slots"], empty["late_offset_slots"]), (0, 0))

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


class MonitorTests(unittest.TestCase):
    def test_native_timing_and_cumulative_misses_stay_separate_from_observations(self):
        report = analyze_monitor(MONITOR_HEADER, MONITOR_FIRST, MONITOR_SECOND, END)
        self.assertEqual(report, {
            **MONITOR_HEADER, "status": "complete", "samples": 2, "missing_frames": 0,
            "captured_to_received_ns": {"p50": 80, "p95": 100, "p99": 100, "max": 100},
            "received_to_ready_ns": {"p50": 20, "p95": 40, "p99": 40, "max": 40},
            "captured_to_ready_ns": {"p50": 100, "p95": 140, "p99": 140, "max": 140},
            "capture_interval_ns": {"p50": 1000000, "p95": 1000000, "p99": 1000000, "max": 1000000},
            "loop_hz": {"samples": 2, "min": 0.0, "max": 49.5},
            "loop_missed": {"first": 7, "last": 9, "increase": 2},
        })
        single = analyze_monitor(MONITOR_HEADER | {"frames": 1}, MONITOR_FIRST | {"ready_ns": 1000100}, END)
        self.assertEqual(single["received_to_ready_ns"]["max"], 0)
        self.assertIsNone(single["capture_interval_ns"])
        self.assertEqual(single["loop_missed"]["increase"], 0)

    def test_missing_end_is_interrupted_even_when_all_frames_arrived(self):
        for rows in ([], [MONITOR_FIRST], [MONITOR_FIRST, MONITOR_SECOND]):
            with self.subTest(samples=len(rows)):
                report = analyze_monitor(MONITOR_HEADER, *rows)
                self.assertEqual(report["status"], "interrupted")
                self.assertEqual(report["samples"], len(rows))
                self.assertEqual(report["missing_frames"], 2 - len(rows))
        empty = analyze_monitor(MONITOR_HEADER)
        for field in ("captured_to_received_ns", "received_to_ready_ns", "captured_to_ready_ns",
                      "capture_interval_ns"):
            self.assertIsNone(empty[field])
        self.assertEqual(empty["loop_hz"], {"samples": 0, "min": None, "max": None})
        self.assertEqual(empty["loop_missed"], {"first": None, "last": None, "increase": None})

    def test_reject_wrong_schema_header_fields_and_frame_bounds(self):
        headers = [{}, HEADER, MONITOR_HEADER | {"schema": "claw.monitor.v2"},
                   MONITOR_HEADER | {"source": "microduck.fake_io"}]
        headers.extend(MONITOR_HEADER | {"frames": value} for value in (False, None, 0, -1, 4097, 1.5, "2"))
        for header in headers:
            with self.subTest(header=header), self.assertRaises(ValueError):
                analyze_monitor(header)

    def test_reject_missing_unknown_or_invalid_frame_fields(self):
        frames = [{key: value for key, value in MONITOR_FIRST.items() if key != missing}
                  for missing in MONITOR_FIRST]
        frames.append(MONITOR_FIRST | {"session": "s1"})
        for field in ("captured_ns", "received_ns", "ready_ns", "loop_missed"):
            frames.extend(MONITOR_FIRST | {field: value}
                          for value in (True, None, -1, 2**64, 1.5, "1"))
        frames.extend(MONITOR_FIRST | {"loop_hz": value}
                      for value in (True, None, -1, "50", float("inf"), float("-inf"), float("nan"), 10**400))
        for frame in frames:
            with self.subTest(frame=frame), self.assertRaises(ValueError):
                analyze_monitor(MONITOR_HEADER, frame)

    def test_reject_replayed_out_of_order_or_reset_counters(self):
        for changes in ({"captured_ns": 0}, {"received_ns": 999999}, {"ready_ns": 1000099}):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                analyze_monitor(MONITOR_HEADER, MONITOR_FIRST | changes)
        for changes in ({"captured_ns": 1000000}, {"captured_ns": 999999},
                        {"captured_ns": 1000001, "received_ns": 1000139},
                        {"ready_ns": 2000079}, {"loop_missed": 6}):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                analyze_monitor(MONITOR_HEADER, MONITOR_FIRST, MONITOR_SECOND | changes)

    def test_end_marker_requires_the_exact_frame_count_and_no_tail(self):
        for rows in ([END], [MONITOR_FIRST, END], [MONITOR_FIRST, MONITOR_SECOND, MONITOR_SECOND],
                     [MONITOR_FIRST, MONITOR_SECOND, END, END],
                     [MONITOR_FIRST, MONITOR_SECOND, END, MONITOR_SECOND],
                     [MONITOR_FIRST, MONITOR_SECOND, {"end": 1}],
                     [MONITOR_FIRST, MONITOR_SECOND, {"end": False}],
                     [MONITOR_FIRST, MONITOR_SECOND, {"end": True, "frames": 2}]):
            with self.subTest(rows=rows), self.assertRaises(ValueError):
                analyze_monitor(MONITOR_HEADER, *rows)

    def test_monitor_reuses_bounded_records_and_digest(self):
        data = b"".join(json.dumps(row).encode() + b"\n"
                        for row in (MONITOR_HEADER, MONITOR_FIRST, MONITOR_SECOND, END))
        digest = hashlib.sha256()
        self.assertEqual(observations.analyze_monitor(io.BytesIO(data), digest=digest)["status"], "complete")
        self.assertEqual(digest.hexdigest(), hashlib.sha256(data).hexdigest())
        for data in (b'{"schema":"claw.monitor.v1","frames":1,"frames":2}\n',
                     b" " * (observations.MAX_LINE + 1), b"[]\n", b'{"schema":'):
            with self.subTest(data=data[:80]), self.assertRaises(ValueError):
                observations.analyze_monitor(io.BytesIO(data))

    def test_cli_and_trials_keep_native_monitor_evidence_explicit(self):
        rows = [MONITOR_HEADER, MONITOR_FIRST, MONITOR_SECOND, END]
        command = [sys.executable, "-B", observations.__file__]
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "monitor.ndjson"
            path.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
            result = subprocess.run([*command, str(path), "--monitor"], text=True,
                                    capture_output=True, timeout=10)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(json.loads(result.stdout), analyze_monitor(*rows))
            with self.assertRaisesRegex(ValueError, "claw.observations.v1"):
                trials.read_trace(path)
        for capture, flags, code in ((rows, ["--monitor"], 0), (rows[:-1], ["--monitor"], 1),
                                     (rows, [], 2), ([HEADER, FIRST, SECOND, END], ["--monitor"], 2),
                                     (rows, ["--monitor", "--watch", "loop_hz", "45"], 2),
                                     (rows, ["--monitor", "--progress-every", "1"], 2)):
            with self.subTest(flags=flags, code=code):
                data = "".join(json.dumps(row) + "\n" for row in capture)
                result = subprocess.run([*command, "-", *flags], input=data, text=True,
                                        capture_output=True, timeout=10)
                self.assertEqual(result.returncode, code, result.stderr)
                if code == 2:
                    self.assertEqual(result.stdout, "")
                    self.assertTrue(result.stderr)
                    self.assertNotIn("Traceback", result.stderr)
                else:
                    self.assertEqual(json.loads(result.stdout)["status"], "complete" if code == 0 else "interrupted")


if __name__ == "__main__":
    unittest.main()
