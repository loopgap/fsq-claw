import asyncio
import gzip
import hashlib
import io
import json
import os
import socket
import sys
import tempfile
import threading
import time
import types
import unittest
import urllib.request
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import resource_suite as suite


class SummaryTests(unittest.TestCase):
    def test_config_hash_matches_the_bytes_that_were_parsed(self):
        first = b"[agent]\nmax_concurrent_runs = 8\n"
        with patch.object(Path, "read_bytes", side_effect=[first, b"invalid after first read"]) as read:
            config, digest = suite.read_toml_with_hash(Path("config.toml"))
        self.assertEqual(config["agent"]["max_concurrent_runs"], 8)
        self.assertEqual(digest, hashlib.sha256(first).hexdigest())
        self.assertEqual(read.call_count, 1)

    def test_runtime_deadline_must_come_from_the_loaded_limits(self):
        self.assertEqual(suite.runtime_deadline_seconds({"run": {"max_duration_ms": 35000}}), 35)
        for limits in (None, {}, {"run": {}}, {"run": {"max_duration_ms": 0}},
                       {"run": {"max_duration_ms": True}}):
            with self.subTest(limits=limits):
                self.assertIsNone(suite.runtime_deadline_seconds(limits))

    def test_poll_log_keeps_state_and_identity_changes_and_counts_all(self):
        with tempfile.TemporaryDirectory(dir=suite.TEMP_ROOT) as directory:
            root = Path(directory)
            with suite.EvidenceJournal(root, compact=True) as journal:
                base = {"ok": True, "id": 1, "result": {"run_id": "r", "request_id": "q",
                        "state": "running", "ack_required": False, "recovery_required": False,
                        "remaining_ms": 3000}}
                journal.reply(base, "snapshot", "r", 10)
                journal.reply({**base, "id": 2, "result": {**base["result"], "remaining_ms": 2000}},
                              "snapshot", "r", 20)
                journal.reply({**base, "id": 3, "result": {**base["result"], "request_id": "other"}},
                              "snapshot", "r", 30)
                self.assertEqual(journal.polls["snapshot"]["count"], 3)
                self.assertEqual(journal.polls["snapshot"]["changes"], 2)
                self.assertEqual(journal.polls["snapshot"]["total_ns"], 60)
            with gzip.open(root / "events.jsonl.gz", "rt", encoding="utf-8") as file:
                replies = [json.loads(line) for line in file]
            self.assertEqual(len(replies), 2)
            self.assertEqual(replies[-1]["message"]["result"]["request_id"], "other")

    def test_log_limit_fails_and_leaves_room_for_first_error(self):
        with tempfile.TemporaryDirectory(dir=suite.TEMP_ROOT) as directory:
            root = Path(directory)
            with suite.EvidenceJournal(root, normal_limit=1, reserve=8192) as journal:
                with self.assertRaises(suite.EvidenceLimitError):
                    journal.write(json.dumps({"kind": "sample", "value": "sample"}) + "\n")
                journal.write(json.dumps({"kind": "first_error", "error": "evidence limit"}) + "\n")
                journal.external_limit = 4
                with self.assertRaises(suite.EvidenceLimitError):
                    journal.write_external(io.BytesIO(), b"12345")
            with gzip.open(root / "events.jsonl.gz", "rt", encoding="utf-8") as file:
                events = [json.loads(line) for line in file]
            self.assertEqual(events[-1]["kind"], "first_error")

    def test_playback_payload_is_not_persisted(self):
        with tempfile.TemporaryDirectory(dir=suite.TEMP_ROOT) as directory:
            root = Path(directory)
            message = {"ok": True, "id": 1, "result": {"turn_id": 1, "sequence": 0,
                       "bytes": 6, "payload": "secret"}}
            with suite.EvidenceJournal(root) as journal:
                journal.reply(message, "voice_pop_playback", None, 1)
            with gzip.open(root / "events.jsonl.gz", "rt", encoding="utf-8") as file:
                recorded = json.loads(file.readline())
            self.assertEqual(message["result"]["payload"], "secret")
            self.assertNotIn("payload", recorded["message"]["result"])
            self.assertFalse(recorded["message"]["result"]["payload_recorded"])

    def test_nearest_rank_and_acceptance_denominator(self):
        self.assertEqual(suite.nearest_rank(list(range(600, 0, -1)), .99), 594)
        self.assertEqual(suite.nearest_rank([4, 1, 3, 2], .99), 4)
        ledger = suite.ArrivalLedger("load-", 600, 0, 1, lambda _event: None)
        results = []
        for index, request_id in enumerate(ledger.requests):
            ledger.dispatch(request_id, index)
            ledger.sent(request_id, index)
            if index < 570:
                ledger.admission(request_id, "accepted", f"run-{index}")
                ledger.terminal(request_id, "completed", index + 1)
                results.append({"request_id": request_id, "run_id": f"run-{index}", "accepted": True,
                                "latency_seconds": 1.0, "schedule_lag_seconds": 0.0,
                                "submit_seconds": .1, "terminal_wait_seconds": .9, "ack_seconds": .1,
                                "replay_seconds": .1})
            else:
                ledger.admission(request_id, "rejected")
                results.append({"request_id": request_id, "accepted": False, "schedule_lag_seconds": 0.0})
        summary = suite.summarize(results, 600, 1.0, 600, ledger, 35)
        self.assertTrue(summary["passed"])
        self.assertEqual(summary["deadline_completion"]["completed"], 570)
        self.assertEqual(summary["deadline_completion"]["planned"], 600)
        changed = ledger.requests["load-00000569"]
        changed["terminal"] = "failed"
        self.assertFalse(suite.summarize(results, 600, 1.0, 600, ledger, 35)["passed"])
        changed.update(admission="rejected", terminal=None, run_id=None)
        results[569] = {"request_id": "load-00000569", "accepted": False, "schedule_lag_seconds": 0.0}
        self.assertFalse(suite.summarize(results, 600, 1.0, 600, ledger, 35)["passed"])
        results.pop()
        self.assertFalse(suite.summarize(results, 600, 1.0, 600, ledger, 35)["passed"])

    def test_arrival_accounting_distinguishes_missing_and_unknown_delivery(self):
        events = []
        ledger = suite.ArrivalLedger("load-", 3, 0, 1, events.append)
        first, second, _third = ledger.requests
        ledger.dispatch(first, 0)
        ledger.delivery_unknown(first, client_timeout=True)
        ledger.dispatch(second, 1)
        ledger.sent(second, 1)
        ledger.admission(second, "accepted", "run-2")
        ledger.terminal(second, "unknown", 2, client_timeout=True)
        counts = ledger.counts()
        self.assertEqual((counts["planned"], counts["sent"], counts["missed"], counts["delivery_unknown"]),
                         (3, 1, 1, 1))
        self.assertEqual((counts["accepted"], counts["terminal_unknown"], counts["client_timeouts"]), (1, 1, 2))
        self.assertFalse(suite.summarize([], 3, 1, 3, ledger, 35)["passed"])
        with self.assertRaisesRegex(AssertionError, "duplicate request dispatch"):
            ledger.dispatch(second, 1)

    def test_recovery_schedule_is_fixed_without_advancing_time(self):
        for seed in (47, 4701, 4702):
            with self.subTest(seed=seed):
                plan = suite.recovery_plan(seed)
                self.assertEqual(plan, suite.recovery_plan(seed))
                self.assertEqual(len(plan), 6)
                self.assertEqual({name: plan.count(name) for name in set(plan)},
                                 {"queryable": 3, "unqueryable": 3})
        self.assertNotEqual(suite.recovery_plan(4701), suite.recovery_plan(4702))
        with self.assertRaisesRegex(ValueError, "seed"):
            suite.recovery_plan(48)
        spacing = 86400 / len(suite.recovery_plan(47))
        restarts = [index * spacing for index in range(2, 7, 2)]
        self.assertTrue(all(restarts[index] - restarts[index - 1] >= 2160
                            for index in range(1, len(restarts))))

    def test_recovery_workload_rejects_short_or_discontinuous_evidence(self):
        billion = 1_000_000_000
        plan = suite.recovery_plan(47)
        counts = {"queryable": 3, "unqueryable": 3}
        self.assertEqual(suite.recovery_workload_elapsed(0, 86400, 0, 86400 * billion,
                                                         plan, counts, counts, [1, 2, 3]),
                         (86400, 86400))
        for end, wall_end, faults, recovered, restarts in (
                (28800, 28800, counts, counts, [1, 2, 3]),
                (28800, 86400, counts, counts, [1, 2, 3]),
                (86400, 86410, counts, counts, [1, 2, 3]),
                (86400, 86400, {"queryable": 2, "unqueryable": 3}, counts, [1, 2, 3]),
                (86400, 86400, {"queryable": 1000, "unqueryable": 0}, counts, [1, 2, 3]),
                (86400, 86400, {"queryable": 3.0, "unqueryable": 3}, counts, [1, 2, 3]),
                (86400, 86400, counts, {"queryable": 3, "unqueryable": 2}, [1, 2, 3]),
                (86400, 86400, counts, counts, [1, 3]),
                (86400, 86400, counts, counts, [True, 2, 3])):
            with self.subTest(end=end, wall_end=wall_end, faults=faults, recovered=recovered, restarts=restarts):
                with self.assertRaisesRegex(AssertionError, "incomplete real-time recovery run"):
                    suite.recovery_workload_elapsed(0, end, 0, wall_end * billion,
                                                   plan, faults, recovered, restarts)
        short_plan = plan[:-1]
        short_counts = {fixture: short_plan.count(fixture) for fixture in ("queryable", "unqueryable")}
        with self.assertRaisesRegex(AssertionError, "incomplete real-time recovery run"):
            suite.recovery_workload_elapsed(0, 86400, 0, 86400 * billion,
                                           short_plan, short_counts, short_counts, [1, 2])

    def test_recovery24_keeps_missing_stages_unverified(self):
        summary = {"status": "passed", "passed": True}
        suite.mark_recovery24_scope(summary)
        self.assertEqual(summary["status"], "unverified")
        self.assertFalse(summary["passed"])
        self.assertEqual(summary["validation_scope"]["read_dependency_recovery_24h"], "passed")
        self.assertEqual(summary["validation_scope"]["combined_24h"], "unverified")
        self.assertEqual(summary["validation_scope"]["deterministic_1000_cycles"], "not_run")
        self.assertEqual(summary["missing_evidence"], ["normal_load_stage", "overload_stage", "maintenance_stage"])

    def test_recovery_sampler_detects_a_wall_clock_gap(self):
        suite.check_sample_clock((0, 0), (10, 10_000_000_000))
        with self.assertRaisesRegex(AssertionError, "sampling interval"):
            suite.check_sample_clock((0, 0), (10, 20_000_000_000))

    def test_recovery_stability_starts_after_the_second_fault(self):
        current = {"isolated_tools": 0}
        cleared, observed = {"probes": 3}, {"probes": 4}
        suite.check_recovery_stability(current, observed, cleared, 10, 70)
        with self.assertRaisesRegex(AssertionError, "full observed stability period"):
            suite.check_recovery_stability(current, observed, cleared, 10, 60)
        with self.assertRaisesRegex(AssertionError, "full observed stability period"):
            suite.check_recovery_stability(current, cleared, cleared, 10, 70)

    def test_voice_queue_check_rejects_uncleared_audio(self):
        cleared = {"turn_id": 1, "queued_playback_frames": 0, "queued_playback_bytes": 0, "stopping": True}
        suite.check_playback_queue(cleared, 0, 0, True)
        for changed in ({"queued_playback_frames": 1}, {"queued_playback_bytes": 640}, {"stopping": False}):
            with self.subTest(changed=changed):
                with self.assertRaisesRegex(AssertionError, "playback queue state"):
                    suite.check_playback_queue({**cleared, **changed}, 0, 0, True)

    def test_comparison_recomputes_request_evidence_and_rejects_mutations(self):
        events = [{"kind": "probe_reply", "message": {"id": 0, "ok": True,
                   "result": {"ready": True, "fingerprint": "snapshot",
                              "resource_limits": {"run": {"max_duration_ms": 35000}}}}}]
        ledger = suite.ArrivalLedger("load-", 600, 0, 1, events.append, fingerprint="snapshot")
        results = []
        for index, request_id in enumerate(ledger.requests):
            sent = float(index)
            ledger.dispatch(request_id, sent)
            ledger.sent(request_id, sent)
            if index < 570:
                run_id = f"run-{index}"
                ledger.admission(request_id, "accepted", run_id)
                ledger.terminal(request_id, "completed", sent + .5)
                result = {"request_id": request_id, "run_id": run_id, "accepted": True,
                          "snapshot_fingerprint": "snapshot",
                          "scheduled": sent, "sent": sent, "terminal": sent + .5,
                          "terminal_content": "probe-ok", "ack_confirmed": True, "replay_confirmed": True,
                          "replay_run_id": run_id, "acknowledged": sent + .625, "replayed": sent + .75,
                          "latency_seconds": .5, "schedule_lag_seconds": 0.0, "submit_seconds": .25,
                          "terminal_wait_seconds": .25, "ack_seconds": .125, "replay_seconds": .125}
            else:
                ledger.admission(request_id, "rejected")
                result = {"request_id": request_id, "accepted": False, "scheduled": sent,
                          "sent": sent, "schedule_lag_seconds": 0.0}
            results.append(result)
            events.append({"kind": "request", **result})
        events.append({"kind": "arrival_counts", "monotonic_ns": 600_000_000_000, **ledger.counts()})
        summary = suite.summarize(results, 600, 1, 600, ledger, 35)
        summary.update(status="passed", snapshot_fingerprint="snapshot",
                       resource_limits={"run": {"max_duration_ms": 35000}})
        with tempfile.TemporaryDirectory(dir=suite.TEMP_ROOT) as directory:
            root = Path(directory)
            trace = root / "events.jsonl.gz"
            path = root / "summary.json"
            def write_evidence(trace_events, report):
                with gzip.open(trace, "wt", encoding="utf-8", newline="\n") as stream:
                    for event in trace_events:
                        stream.write(json.dumps(event) + "\n")
                report = {**report, "trace_sha256": suite.file_sha256(trace)}
                path.write_text(json.dumps(report), encoding="utf-8")
                return report
            valid = write_evidence(events, summary)
            self.assertTrue(suite.read_comparison_run(path, False)["passed"])
            path.write_text(json.dumps({**valid, "accepted": 571}), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "summary disagrees"):
                suite.read_comparison_run(path, False)
            path.write_text(json.dumps({**valid, "p99_seconds": 0}), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "summary disagrees"):
                suite.read_comparison_run(path, False)
            path.write_text(json.dumps({**valid, "trace_sha256": "0" * 64}), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "SHA-256"):
                suite.read_comparison_run(path, False)
            duplicate = list(events)
            duplicate.insert(4, duplicate[3])
            write_evidence(duplicate, summary)
            with self.assertRaises((ValueError, AssertionError)):
                suite.read_comparison_run(path, False)
            plan = dict(events[1])
            plan["requests"] = list(plan["requests"])
            plan["requests"][1] = plan["requests"][0]
            write_evidence([events[0], plan, *events[2:]], summary)
            with self.assertRaisesRegex(ValueError, "duplicate, missing, or rescheduled"):
                suite.read_comparison_run(path, False)
            trace.unlink()
            path.write_text(json.dumps({"passed": True, "trace_sha256": "a" * 64}), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "trace is missing"):
                suite.read_comparison_run(path, False)
            with gzip.open(trace, "wt", encoding="utf-8") as stream:
                stream.write('{"kind":"unrelated"}\n')
            path.write_text(json.dumps({"passed": True, "trace_sha256": suite.file_sha256(trace)}),
                            encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "lacks the observed runtime snapshot"):
                suite.read_comparison_run(path, False)
            http_events = json.loads(json.dumps(events))
            http_events[0] = {"kind": "http_load_started", "snapshot_fingerprint": "snapshot",
                              "resource_limits": summary["resource_limits"]}
            for event in http_events:
                if event["kind"] == "arrival_plan":
                    for index, request in enumerate(event["requests"]):
                        request["request_id"] = f"soak-normal-{index:04d}"
                if "request_id" in event:
                    index = int(event["request_id"].rsplit("-", 1)[1])
                    event["request_id"] = f"soak-normal-{index:04d}"
                if event["kind"] == "request":
                    event["kind"] = "soak_request"
                    if event["accepted"]:
                        event["terminal_content"] = json.dumps({"healthy": True, "degraded": False, "reason": None})
            candidate = {**summary, "role": "candidate"}
            write_evidence(http_events, candidate)
            self.assertTrue(suite.read_comparison_run(path, True)["passed"])
            http_events[0]["resource_limits"] = None
            baseline = suite.summarize(results, 600, 1, 600, ledger)
            baseline.update(status="passed", role="baseline", snapshot_fingerprint="snapshot", resource_limits=None)
            write_evidence(http_events, baseline)
            self.assertEqual(suite.read_comparison_run(path, True)["deadline_completion"]["source"], "unavailable")

    def test_live_counts_require_real_rows_and_ignore_backups(self):
        rows = {"memory.db": {"memories": 2, "runtime_requests": 2},
                "memory/graph-checkpoints.db": {"graph_runs": 2},
                "memory/backups/old.db": {"graph_runs": 900}}
        self.assertEqual(len(suite.check_live_rows(rows)), 2)
        with self.assertRaisesRegex(AssertionError, "exactly two"):
            suite.check_live_rows({**rows, "memory.db": {"memories": 0, "runtime_requests": 2}})
        with self.assertRaisesRegex(AssertionError, "row sampling failed"):
            suite.check_live_rows({**rows, "memory.db": {"error": "locked"}})

    def test_storage_limits_fit_the_measured_filesystem_and_reserve(self):
        limits = {"volume_bytes": 1003896832, "memory_db_bytes": 134217728,
                  "graph_db_bytes": 134217728, "wal_soft_bytes": 33554432, "wal_reserve_bytes": 33554432,
                  "backup_temp_bytes": 467025920, "logs_bytes": 67108864, "reserve_bytes": 134217728}
        filesystem = {"total_bytes": 1020702720}
        suite.validate_storage_limits(limits, filesystem)
        expanded = {**limits, "wal_per_database_soft_bytes": 24 * 1024 * 1024,
                    "wal_per_database_hard_bytes": 32 * 1024 * 1024,
                    "backup_read_bytes_per_second": 4 * 1024 * 1024,
                    "backup_write_bytes_per_second": 4 * 1024 * 1024,
                    "backup_deadline_ms": 60000, "backup_burst_bytes": 256 * 1024}
        original = dict(expanded)
        suite.validate_storage_limits(expanded, filesystem)
        self.assertEqual(expanded, original)
        self.assertNotIn("wal_per_database_soft_bytes", limits)
        with self.assertRaisesRegex(ValueError, "storage limits"):
            suite.validate_storage_limits({**limits, "backup_temp_bytes": limits["backup_temp_bytes"] + 1}, filesystem)
        with self.assertRaisesRegex(ValueError, "storage limits"):
            suite.validate_storage_limits({**expanded, "backup_temp_bytes": expanded["backup_temp_bytes"] + 1}, filesystem)
        with self.assertRaisesRegex(ValueError, "storage limits"):
            suite.validate_storage_limits({**limits, "reserve_bytes": 134217727}, filesystem)

    def test_model_stub_counts_actual_local_requests(self):
        journal = io.StringIO()
        server = suite.HoldModelServer(0, journal)
        worker = threading.Thread(target=server.serve_forever)
        worker.start()
        try:
            payload = json.dumps({"messages": [{"content": "__resource_sse_hold__:normal:0"}]}).encode()
            request = urllib.request.Request(f"http://127.0.0.1:{server.server_port}/model", data=payload,
                                             headers={"Content-Type": "application/json"})
            with patch.object(suite.time, "sleep", return_value=None):
                with urllib.request.urlopen(request, timeout=2) as response:
                    self.assertEqual(json.load(response)["content"], "slow-sse-complete")
            status = suite.model_status(server.server_port)
            self.assertEqual(status["started"]["normal"], 1)
            self.assertEqual(status["finished"]["normal"], 1)
            self.assertEqual(status["failures"], 0)
            self.assertIn("model_finished", journal.getvalue())
        finally:
            server.shutdown()
            worker.join(timeout=2)
            server.server_close()
        self.assertFalse(worker.is_alive())

    def test_all_three_pairs_must_pass(self):
        old = {"passed": True, "status": "passed", "planned": 600, "interval_seconds": 1.0,
               "elapsed_seconds": 600, "profile": "full", "isolation": {"separate": True},
               "configuration": suite.PROBE_CONFIGURATION, "p99_seconds": 1.0,
               "binary_sha256": "a" * 64, "manifest_sha256": "b" * 64, "lock_sha256": "c" * 64,
               "control_binary_sha256": "d" * 64,
               "control_fake": True,
               "initial_resources": {"active": 0, "waiting": 0, "available_active": 8, "available_waiting": 16},
               "sent": 600, "accepted": 570, "rejected": 30, "completed": 570,
               "acknowledged": 570, "replayed": 570}
        new = dict(old, p99_seconds=1.1)
        result = suite.compare_pairs([old] * 3, [new] * 3)
        self.assertTrue(result["relative_checks_passed"])
        self.assertEqual(result["storage_execution_evidence"], {"per_database_wal": "unknown", "backup_io": "unknown"})
        self.assertEqual(result["status"], "unverified")
        self.assertEqual(result["absolute_p99_target"]["status"], "unavailable")
        self.assertFalse(result["passed"])
        bad_result = suite.compare_pairs([old] * 3, [new, dict(new, p99_seconds=1.101), new])
        self.assertFalse(bad_result["relative_checks_passed"])
        self.assertEqual(bad_result["status"], "failed")
        self.assertFalse(bad_result["passed"])
        with self.assertRaisesRegex(ValueError, "differs in lock_sha256"):
            suite.compare_pairs([old] * 3, [dict(new, lock_sha256="e" * 64)] * 3)
        with self.assertRaises(ValueError):
            suite.compare_pairs([dict(old, p99_seconds=float("nan"))] * 3, [new] * 3)
        with self.assertRaises(ValueError):
            suite.compare_pairs([old] * 3, [dict(new, planned=599)] * 3)
        with self.assertRaisesRegex(ValueError, "denominator"):
            suite.compare_pairs([old] * 3, [dict(new, completed=569)] * 3)

    def test_http_pairs_compare_each_stage_with_different_real_locks(self):
        stage = {"count": 570, "p99": 1.0}
        old = {"role": "baseline", "workload": "http-microduck-health-600", "passed": True,
               "status": "passed", "planned": 600, "sent": 600, "accepted": 570, "rejected": 30,
               "completed": 570, "acknowledged": 570, "replayed": 570, "interval_seconds": 1.0,
               "elapsed_seconds": 600, "profile": "full", "isolation": {"separate": True},
               "control_fake": True, "manifest_sha256": "a" * 64, "lock_sha256": "b" * 64,
               "script_sha256": "c" * 64, "control_binary_sha256": "d" * 64,
               "config_file_sha256": "e" * 64, "config_file_settings": suite.HTTP_CONFIGURATION,
               "binary_sha256": {"host": "f" * 64, "gateway": "0" * 64}, "p99_seconds": 1.0,
               "filesystem_at_start": {"type": "ext4", "total_bytes": 1020702720, "available_bytes": 1003896832},
               "configuration": None, "resource_limits": None, "maintenance_before": None,
               "deadline_completion": {"source": "unavailable", "seconds": None,
                                       "completed": None, "planned": 600, "ratio": None},
               "stages": {key: dict(stage) for key in ("submit_seconds", "terminal_wait_seconds",
                                                        "ack_seconds", "replay_seconds")}}
        new = {**old, "role": "candidate", "lock_sha256": "1" * 64, "config_file_sha256": "2" * 64,
               "configuration": suite.HTTP_CONFIGURATION,
               "resource_limits": {"active_tasks": 8, "waiting_tasks": 16,
                   "run": {"max_duration_ms": 35000}, "storage": {
                   "volume_bytes": 1003896832, "memory_db_bytes": 134217728, "graph_db_bytes": 134217728,
                   "wal_soft_bytes": 33554432, "wal_reserve_bytes": 33554432, "backup_temp_bytes": 467025920,
                   "logs_bytes": 67108864, "reserve_bytes": 134217728}},
               "storage_observations": {"ok": 1, "busy": 0},
               "maintenance_before": {"attempts": 0, "completed": 0, "failures": 0},
               "deadline_completion": {"source": "runtime.resource_limits.run.max_duration_ms",
                                       "seconds": 35, "completed": 570, "planned": 600, "ratio": .95},
               "p99_seconds": 1.1}
        result = suite.compare_http_pairs([old] * 3, [new] * 3)
        self.assertTrue(result["relative_checks_passed"])
        self.assertEqual(result["storage_execution_evidence"], {"per_database_wal": "unknown", "backup_io": "unknown"})
        self.assertEqual(result["status"], "unverified")
        self.assertEqual(result["absolute_p99_target"]["status"], "unavailable")
        self.assertFalse(result["passed"])
        self.assertEqual(result["pairs"][0]["deadline_comparison"]["status"], "unavailable")
        expanded_limits = {**new["resource_limits"], "storage": {**new["resource_limits"]["storage"],
            "wal_per_database_soft_bytes": 24 * 1024 * 1024, "wal_per_database_hard_bytes": 32 * 1024 * 1024,
            "backup_read_bytes_per_second": 4 * 1024 * 1024, "backup_write_bytes_per_second": 4 * 1024 * 1024,
            "backup_deadline_ms": 60000, "backup_burst_bytes": 256 * 1024}}
        expanded = suite.compare_http_pairs([old] * 3, [{**new, "resource_limits": expanded_limits}] * 3)
        self.assertTrue(expanded["relative_checks_passed"])
        self.assertEqual(expanded["storage_execution_evidence"], {"per_database_wal": "unknown", "backup_io": "unknown"})
        bad = {**new, "stages": {**new["stages"], "ack_seconds": {"count": 570, "p99": 1.101}}}
        bad_result = suite.compare_http_pairs([old] * 3, [new, bad, new])
        self.assertFalse(bad_result["relative_checks_passed"])
        self.assertEqual(bad_result["status"], "failed")
        self.assertFalse(bad_result["passed"])
        with self.assertRaisesRegex(ValueError, "differs in control_binary_sha256"):
            suite.compare_http_pairs([old] * 3, [{**new, "control_binary_sha256": "e" * 64}] * 3)
        with self.assertRaisesRegex(ValueError, "resource limits"):
            suite.compare_http_pairs([old] * 3, [{**new, "resource_limits": None}] * 3)

    def test_manifest_lock_accepts_historical_and_current_shapes(self):
        with tempfile.TemporaryDirectory(dir=suite.TEMP_ROOT) as directory:
            path = Path(directory) / "manifest.json"
            path.write_text(json.dumps({"files": {"Cargo.lock": {"sha256": "a" * 64}}}), encoding="utf-8")
            self.assertEqual(suite.manifest_lock_sha256(path), "a" * 64)
            path.write_text(json.dumps({"cargo_lock_sha256": "b" * 64,
                                        "files": [{"path": "Cargo.lock", "sha256": "b" * 64}]}), encoding="utf-8")
            self.assertEqual(suite.manifest_lock_sha256(path), "b" * 64)
            path.write_text(json.dumps({"cargo_lock_sha256": "b" * 64,
                                        "files": [{"path": "Cargo.lock", "sha256": "a" * 64}]}), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "conflicting"):
                suite.manifest_lock_sha256(path)

    def test_output_is_new_and_stays_under_temp_root(self):
        with tempfile.TemporaryDirectory(dir=suite.TEMP_ROOT) as directory:
            root = Path(directory).resolve()
            with patch.object(suite, "TEMP_ROOT", root):
                self.assertEqual(suite.new_output(root / "run"), root / "run")
                with self.assertRaises(FileExistsError):
                    suite.new_output(root / "run")
                with self.assertRaises(ValueError):
                    suite.new_output(root.parent / "outside")

    def test_effect_log_rejects_torn_or_invalid_records(self):
        with tempfile.TemporaryDirectory(dir=suite.TEMP_ROOT) as directory:
            path = Path(directory) / "effects.ndjson"
            path.write_bytes(b'{"run_id":"r","action_id":"a","attempt":1}\n')
            self.assertEqual(suite.effect_log_summary(path)["records"], 1)
            path.write_bytes(b'{"run_id":"r"')
            with self.assertRaisesRegex(ValueError, "incomplete"):
                suite.effect_log_summary(path)
            path.write_bytes(b'{"run_id":"r","action_id":"a","attempt":0}\n')
            with self.assertRaisesRegex(ValueError, "invalid"):
                suite.effect_log_summary(path)

    def test_isolation_uses_effective_limits_and_real_membership(self):
        def group(path, limit):
            return {"available": True, "groups": [f"0::{path}"],
                    "mounts": [{"ancestors": [{"values": {"memory.max": str(limit),
                                                           "memory.swap.max": "0", "pids.max": "64",
                                                           "cpu.max": "100000 100000"}}]}]}

        agent = group("/agent", 256 * 1024 * 1024)
        control = group("/control", 1024 * 1024 * 1024)
        self.assertEqual(suite.check_isolation(agent, control, "full")["effective_agent_memory_bytes"],
                         256 * 1024 * 1024)
        with self.assertRaisesRegex(ValueError, "not separate"):
            suite.check_isolation(agent, group("/agent", 256 * 1024 * 1024), "full")
        with self.assertRaisesRegex(ValueError, "memory limit"):
            suite.check_isolation(agent, control, "restricted")
        agent["mounts"][0]["ancestors"][0]["values"]["pids.max"] = "128"
        with self.assertRaisesRegex(ValueError, "process limit"):
            suite.check_isolation(agent, control, "full")

    @unittest.skipUnless(sys.platform.startswith("linux"), "requires Linux Unix peer credentials")
    def test_control_peer_comes_from_unix_socket(self):
        with tempfile.TemporaryDirectory(dir=suite.TEMP_ROOT) as directory:
            path = Path(directory) / "control.sock"
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
                listener.bind(str(path))
                listener.listen(1)
                worker = threading.Thread(target=lambda: listener.accept()[0].close())
                worker.start()
                try:
                    self.assertEqual(suite.control_peer(path)["pid"], os.getpid())
                finally:
                    worker.join(timeout=2)
                self.assertFalse(worker.is_alive())


class AsyncDriverTests(unittest.IsolatedAsyncioTestCase):
    async def test_recovery24_counts_only_observed_faults_and_recoveries(self):
        class Clock:
            now = 0.0
            def monotonic(self):
                return self.now
            def time_ns(self):
                return int(self.now * 1_000_000_000)
            async def sleep(self, seconds):
                self.now += seconds

        class Client:
            probe_pid = 101
            root = Path("unused-test-root")
            binary_sha256 = "a" * 64
            ready = types.SimpleNamespace(result=lambda: {"fingerprint": "snapshot", "restart_state": {
                "initialized": True, "permit_pending": False, "last_process": {"pid": 101}}})

        async def sampler(*args):
            args[9]["ok"] = 1
            await args[6].wait()
            return 8640

        async def restart(_holder, _gate, _binary, _output, _journal, _launcher, sequence, _record):
            return {"sequence": sequence}

        for missing in (None, "fault", "recovery"):
            with self.subTest(missing=missing):
                clock, events = Clock(), []
                async def cycle(_client, index, fixture, record):
                    if missing != "fault" or index != 0:
                        record({"kind": "recovery_isolated", "cycle": index})
                    if missing != "recovery" or index != 0:
                        record({"kind": "recovery_complete", "cycle": index, "fixture": fixture})
                    return {"fixture": fixture}
                with patch.object(suite, "time", types.SimpleNamespace(monotonic=clock.monotonic,
                                                                        time_ns=clock.time_ns)), \
                        patch.object(suite.asyncio, "sleep", side_effect=clock.sleep), \
                        patch.object(suite, "sample_resources", side_effect=sampler), \
                        patch.object(suite, "recovery_cycle", side_effect=cycle), \
                        patch.object(suite, "restart_idle", side_effect=restart), \
                        patch.object(suite, "db_rows", return_value={"memory.db": {
                            "runtime_requests": 1, "memories": 1}}):
                    work = suite.recovery_24_hours([Client()], Path("unused-probe"), Path("unused-output"),
                                                   object(), (), 202, "full", {}, events.append, "unused-nonce")
                    if missing is None:
                        result = await work
                        self.assertEqual(result["fault_hits"], {"queryable": 3, "unqueryable": 3})
                        self.assertEqual(result["recovered"], {"queryable": 3, "unqueryable": 3})
                        self.assertEqual(result["restart_count"], 3)
                        self.assertEqual(result["elapsed_seconds"], 86400)
                    else:
                        with self.assertRaisesRegex(AssertionError, "fault|completion"):
                            await work

    async def test_restart_replay_preserves_identity_and_unknown_action(self):
        class FakeClient:
            def __init__(self, resumed=False, **changes):
                self.resumed = resumed
                self.changes = changes
                self.root = Path("unused-test-root")
                self.probe_pid = 202 if resumed else 101
                self.binary_sha256 = "a" * 64
                self.agent_container_id = None
                self.closed = False
                self.calls = []
                state = {"initialized": True, "permit_pending": False,
                         "last_process": {"pid": self.probe_pid}}
                self.ready = types.SimpleNamespace(result=lambda: {"restart_state": state,
                    "fingerprint": "original-fingerprint", "configuration": suite.PROBE_CONFIGURATION})

            async def call(self, operation, **fields):
                self.calls.append((operation, fields))
                if operation == "start":
                    if fields != {"request_id": "restart-unqueryable", "message": "probe-effect-unqueryable"}:
                        raise AssertionError("restart changed the original request")
                    if not self.resumed:
                        return {"run_id": "original-run"}
                    replay = {"run_id": self.changes.get("replay_run", "original-run"),
                              "replay": self.changes.get("replay", True)}
                    fingerprint = self.changes.get("fingerprint", "original-fingerprint")
                    if fingerprint is not None:
                        replay["snapshot_fingerprint"] = fingerprint
                    return replay
                if operation == "snapshot" and self.resumed:
                    if fields != {"run_id": "original-run"}:
                        raise AssertionError("restart queried another run")
                    return {"run_id": "original-run", "state": self.changes.get("state", "recovery_required"),
                            "recovery_required": self.changes.get("recovery_required", True)}
                if operation == "fixture_state":
                    return {"unqueryable": ({"calls": self.changes.get("effect_calls", 0), "dropped_effects": 0}
                                             if self.resumed else
                                             {"calls": 1, "effects": [{"action_id": "effect"}], "dropped_effects": 0})}
                raise AssertionError(f"unexpected fake operation: {operation}")

            async def kill_for_test(self):
                return -9

            async def close(self):
                self.closed = True

        cases = (({}, None),
                 ({"replay_run": "different-run"}, "restart replay changed original identity"),
                 ({"replay": False}, "restart replay changed original identity"),
                 ({"fingerprint": "different-fingerprint"}, "restart replay changed original identity"),
                 ({"fingerprint": None}, "restart replay changed original identity"),
                 ({"state": "completed"}, "unknown action was not explicitly isolated"),
                 ({"recovery_required": False}, "unknown action was not explicitly isolated"),
                 ({"effect_calls": 1}, "action was resent or its durable log changed"),
                 ({"effect_changed": True}, "action was resent or its durable log changed"))
        for changes, expected_error in cases:
            with self.subTest(changes=changes):
                original, resumed = FakeClient(), FakeClient(True, **changes)
                before = {"bytes": 42, "sha256": "b" * 64, "records": 1}
                after = {**before, "sha256": "c" * 64} if changes.get("effect_changed") else before
                events = []
                with patch.object(suite, "effect_log_summary", side_effect=[before, after]) as effects, \
                        patch.object(suite, "grant_restart", return_value={"granted": True}), \
                        patch.object(suite.ProbeClient, "launch", return_value=resumed):
                    if expected_error is None:
                        result, returned = await suite.restart_check(original, Path("unused-probe"),
                                                                     Path("unused-output"), object(), (),
                                                                     "unqueryable", events.append)
                        self.assertIs(returned, resumed)
                        self.assertEqual(result["run_id"], "original-run")
                        self.assertEqual(result["snapshot"]["state"], "recovery_required")
                        self.assertTrue(result["snapshot"]["recovery_required"])
                        self.assertEqual(result["effect_log_before"], before)
                        self.assertEqual(result["effect_log_after"], before)
                        self.assertEqual(result["effect_log_after"]["records"], 1)
                        self.assertEqual(result["fixture_after_restart"]["calls"], 0)
                        self.assertEqual(effects.call_count, 2)
                        self.assertTrue(any(event["kind"] == "restart_complete" for event in events))
                    else:
                        with self.assertRaisesRegex(AssertionError, expected_error):
                            await suite.restart_check(original, Path("unused-probe"), Path("unused-output"),
                                                      object(), (), "unqueryable", events.append)
                        self.assertTrue(resumed.closed)
                        self.assertTrue(any(event["kind"] == "first_error" for event in events))

    async def test_http_dispatch_and_unknown_delivery_are_distinct(self):
        request_id = "soak-normal-0000"
        ledger = suite.ArrivalLedger("soak-normal-", 1, time.monotonic(), 1, lambda _event: None,
                                     width=4, fingerprint="snapshot")
        state = {"thread_id": "thread", "snapshot_fingerprint": "snapshot"}
        calls = []
        def http(_port, path, data=None, method=None):
            calls.append((path, method))
            if path.endswith("/ack"):
                return None
            if len(calls) == 1:
                return {"request_id": data["request_id"], "run_id": "run", "trace_id": "trace",
                        "snapshot_fingerprint": "snapshot", "replay": False}
            return {"run_id": "run", "snapshot_fingerprint": "snapshot", "replay": True}
        async def terminal(_port, _run_id, _deadline):
            return {"request_id": request_id, "run_id": "run", "snapshot_fingerprint": "snapshot",
                    "state": "completed_pending_ack",
                    "messages": [{"content": json.dumps({"healthy": True, "degraded": False, "reason": None})}]}
        with patch.object(suite, "gateway_http", side_effect=http), \
                patch.object(suite, "gateway_terminal", side_effect=terminal):
            result = await suite.gateway_health_request(1, state, False, request_id,
                                                        ledger.requests[request_id]["scheduled"], 35, None, ledger)
        self.assertTrue(result["ack_confirmed"] and result["replay_confirmed"])
        self.assertEqual((ledger.counts()["sent"], ledger.counts()["completed"]), (1, 1))

        unknown = suite.ArrivalLedger("soak-normal-", 1, time.monotonic(), 1, lambda _event: None, width=4)
        with patch.object(suite, "gateway_http", side_effect=TimeoutError("connection status unknown")):
            with self.assertRaises(TimeoutError):
                await suite.gateway_health_request(1, state, False, request_id,
                                                   unknown.requests[request_id]["scheduled"], 35, None, unknown)
        self.assertEqual((unknown.counts()["sent"], unknown.counts()["missed"],
                          unknown.counts()["delivery_unknown"], unknown.counts()["client_timeouts"]), (0, 0, 1, 1))

    async def test_second_real_probe_failure_restarts_the_stability_window(self):
        class Clock:
            now = 0.0
            def monotonic(self):
                return self.now
            async def sleep(self, seconds):
                self.now += max(seconds, 1)

        class Client:
            def __init__(self, clock, restore_at):
                self.clock, self.restore_at = clock, restore_at
                self.read_fault = self.probe_fault = False
                self.calls = self.probes = self.failures = 0
                self.injected = self.cleared_again = False
            def fixture(self):
                return {"read_fault": self.read_fault, "probe_fault": self.probe_fault,
                        "calls": self.calls, "probes": self.probes, "effects": 0, "dropped_effects": 0}
            async def call(self, operation, **fields):
                if operation == "fixture_fault":
                    self.read_fault = fields.get("read_fault", self.read_fault)
                    self.probe_fault = fields.get("probe_fault", self.probe_fault)
                    if self.probe_fault and self.calls and not self.injected:
                        self.injected = True
                        self.clock.now = 10
                    elif self.injected and not self.probe_fault:
                        self.cleared_again = True
                    return {"queryable": self.fixture()}
                if operation == "fixture_state":
                    if self.calls and not self.probe_fault:
                        self.probes += 1
                    elif self.injected and self.probe_fault:
                        self.probes += 1
                    return {"queryable": self.fixture()}
                if operation == "recovery_status":
                    if self.injected and self.probe_fault and self.failures == 1:
                        self.failures = 2
                    restored = int(self.cleared_again and self.clock.now >= self.restore_at)
                    return {"isolated_tools": int(bool(self.calls) and not restored),
                            "isolated_physical_resources": 0, "physical_unavailable": False,
                            "failures": self.failures, "restored": restored}
                if operation == "start":
                    if fields["request_id"].startswith("recovery-fault"):
                        self.calls += 1
                        self.failures = 1
                        return {"run_id": "fault"}
                    if self.calls == 1:
                        self.calls += 1
                        return {"run_id": "post"}
                    return {"run_id": "post", "replay": True}
                if operation == "ack":
                    return {"acknowledged": True}
                raise AssertionError(operation)

        async def snapshot(_client, run_id, _deadline):
            return ({"state": "failed"} if run_id == "fault" else
                    {"state": "completed_pending_ack", "messages": [{"content": "probe-ok"}]})

        for restore_at, should_pass in ((60, False), (70, True), (1000, None)):
            with self.subTest(restore_at=restore_at):
                clock = Clock()
                client = Client(clock, restore_at)
                events = []
                with patch.object(suite, "time", types.SimpleNamespace(monotonic=clock.monotonic)), \
                        patch.object(suite.asyncio, "sleep", side_effect=clock.sleep), \
                        patch.object(suite, "wait_snapshot", side_effect=snapshot):
                    if should_pass:
                        result = await suite.recovery_cycle(client, 0, "queryable", events.append, True)
                        self.assertEqual(result["restored_after_seconds"], 60)
                        self.assertTrue(any(event["kind"] == "recovery_stability_interrupted" for event in events))
                    elif should_pass is False:
                        with self.assertRaisesRegex(AssertionError, "full observed stability period"):
                            await suite.recovery_cycle(client, 0, "queryable", events.append, True)
                    else:
                        client.probes = 1000
                        with self.assertRaisesRegex(TimeoutError, "automatic recovery did not complete"):
                            await suite.recovery_cycle(client, 0, "queryable", events.append, True)

    async def test_voice_rejection_check_catches_an_accepted_old_result(self):
        class Client:
            def __init__(self, accept):
                self.accept = accept
            async def call(self, _operation, **_fields):
                if self.accept:
                    return {"recognized": True}
                raise suite.ProbeError({"code": "old_turn"})

        await suite.reject_stale_voice(Client(False), "voice_recognize", turn_id=1)
        with self.assertRaisesRegex(AssertionError, "old voice"):
            await suite.reject_stale_voice(Client(True), "voice_recognize", turn_id=1)

    async def test_busy_storage_status_is_not_reported_as_zero(self):
        class Busy:
            async def call(self, _operation):
                raise suite.ProbeError({"code": "busy", "message": "accounting is busy"})

        result = await suite.probe_storage_status(Busy())
        self.assertEqual(result["status"], "busy")
        self.assertNotIn("value", result)

    async def test_held_overload_detects_an_accepted_run_that_failed(self):
        class FailedRun:
            async def call(self, operation, **fields):
                self.asserted = (operation, fields["run_id"])
                return {"state": "failed", "error": {"code": "busy", "message": "storage accounting"}}

        client = FailedRun()
        with self.assertRaisesRegex(AssertionError, "storage accounting"):
            await suite.check_held_runs(client, [{"run_id": "run"}])
        self.assertEqual(client.asserted, ("snapshot", "run"))

    async def test_soak_arrivals_are_independent_and_keep_first_failure(self):
        active = 0
        maximum = 0
        events = []
        stop = asyncio.Event()

        async def request(_port, _state, _forced, request_id, scheduled, _deadline, _end, ledger):
            nonlocal active, maximum
            sent = time.monotonic()
            ledger.dispatch(request_id, sent)
            ledger.sent(request_id, sent)
            ledger.admission(request_id, "accepted", request_id)
            active += 1
            maximum = max(maximum, active)
            await asyncio.sleep(.6)
            active -= 1
            ledger.terminal(request_id, "completed", time.monotonic())
            return {"request_id": request_id, "accepted": True, "scheduled": scheduled}

        with patch.object(suite, "gateway_health_request", side_effect=request):
            results, ledger = await suite.soak_arrivals("normal", {"port": 1, "state": {}}, time.monotonic(),
                                                       stop, events.append, lambda error, where: self.fail(str(error)),
                                                       count=4, interval=.2)
        self.assertEqual(len(results), 4)
        self.assertEqual(ledger.counts()["completed"], 4)
        self.assertGreater(maximum, 1)

        async def fail(_port, _state, _forced, _request_id, _scheduled, _deadline, _end, _ledger):
            raise RuntimeError("first request failed")

        errors = []
        stop = asyncio.Event()
        with patch.object(suite, "gateway_health_request", side_effect=fail):
            await suite.soak_arrivals("normal", {"port": 1, "state": {}}, time.monotonic(), stop,
                                     events.append, lambda error, where: (errors.append(str(error)), stop.set()),
                                     count=20, interval=.2)
        self.assertEqual(errors, ["first request failed"])

    async def test_playback_ack_requires_actual_worker_exit(self):
        player = suite.PlaybackStub()
        await player.receive({"turn_id": 1, "sequence": 0, "bytes": 16, "payload": "synthetic audio"})
        self.assertFalse(player.worker.done())
        result = await player.stop()
        self.assertTrue(result["worker_exited"])
        self.assertTrue(result["queue_empty"])
        self.assertEqual(result["played"], [])

    async def test_played_audio_records_only_metadata(self):
        player = suite.PlaybackStub()
        await player.receive({"turn_id": 1, "sequence": 0, "bytes": 6, "payload": "secret"})
        player.release.set()
        await player.worker
        result = await player.stop()
        self.assertEqual(result["played"], [{"turn_id": 1, "sequence": 0, "bytes": 6}])

    async def test_open_loop_does_not_wait_for_previous_completion(self):
        active = 0
        maximum = 0
        all_arrived = asyncio.Event()

        async def stub(_client, request_id, scheduled, _deadline, ledger):
            nonlocal active, maximum
            arrived = time.monotonic()
            ledger.dispatch(request_id, arrived)
            ledger.sent(request_id, arrived)
            ledger.admission(request_id, "accepted", request_id)
            active += 1
            maximum = max(maximum, active)
            if active == 4:
                all_arrived.set()
            try:
                await all_arrived.wait()
            finally:
                active -= 1
            completed = time.monotonic()
            ledger.terminal(request_id, "completed", completed)
            return {"accepted": True, "request_id": request_id,
                    "latency_seconds": completed - arrived,
                    "schedule_lag_seconds": arrived - scheduled}

        with patch.object(suite, "one_request", side_effect=stub):
            results, elapsed, _ledger = await asyncio.wait_for(
                suite.open_loop(None, 4, .01, lambda _event: None), timeout=10,
            )
        self.assertEqual(len(results), 4)
        self.assertEqual(maximum, 4)
        self.assertEqual(active, 0)
        self.assertGreaterEqual(elapsed, .04)

    async def test_failure_keeps_first_error_and_stops_new_arrivals(self):
        events = []

        async def fail(_client, request_id, _scheduled, _deadline, _ledger):
            raise RuntimeError(request_id)

        with patch.object(suite, "one_request", side_effect=fail):
            with self.assertRaisesRegex(RuntimeError, "load-00000000"):
                await suite.open_loop(None, 20, .01, events.append)
        self.assertEqual(sum(event["kind"] == "first_error" for event in events), 1)

    async def test_one_request_rejects_wrong_replay(self):
        class Scripted:
            async def call(self, op, **kwargs):
                if op == "start" and not hasattr(self, "accepted"):
                    self.accepted = True
                    return {"request_id": kwargs["request_id"], "run_id": "run", "trace_id": "trace", "replay": False}
                if op == "snapshot":
                    return {"request_id": "request", "run_id": "run", "state": "completed_pending_ack",
                            "messages": [{"content": "probe-ok"}]}
                if op == "ack":
                    return {"acknowledged": True}
                return {"run_id": "different", "replay": True}

        with self.assertRaisesRegex(AssertionError, "replay"):
            await suite.one_request(Scripted(), "request", time.monotonic(), 35)

    async def test_busy_outcome_retains_schedule_for_denominator(self):
        class Busy:
            async def call(self, _op, **_kwargs):
                _kwargs["_on_dispatch"](time.monotonic())
                raise suite.ProbeError({"code": "busy"})

        ledger = suite.ArrivalLedger("request-", 1, time.monotonic(), 1, lambda _event: None)
        request_id = next(iter(ledger.requests))
        result = await suite.one_request(Busy(), request_id, time.monotonic(), 35, ledger)
        self.assertFalse(result["accepted"])
        self.assertIn("schedule_lag_seconds", result)
        self.assertEqual(suite.summarize([result], 1, 1, 1, ledger)["rejected"], 1)

    async def test_sampler_failure_stops_workload_and_preserves_first_error(self):
        events = []
        cancelled = asyncio.Event()

        async def failed_sampler(*_args):
            raise RuntimeError("sample failed")

        async def unfinished_workload(*_args):
            try:
                await asyncio.Future()
            finally:
                cancelled.set()

        with patch.object(suite, "sample_resources", side_effect=failed_sampler), \
                patch.object(suite, "open_loop", side_effect=unfinished_workload):
            with self.assertRaisesRegex(RuntimeError, "sample failed"):
                await suite.measured_load(None, None, None, None, None, events.append)
        self.assertTrue(cancelled.is_set())
        self.assertEqual(events[0]["kind"], "first_error")


if __name__ == "__main__":
    unittest.main()
