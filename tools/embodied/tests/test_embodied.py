import contextlib
import io
import json
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import embodied


EVENTS = Path(__file__).resolve().parents[3] / "tests/fixtures/embodied/events.ndjson"
OPENAPI = Path(__file__).resolve().parents[3] / "docs/specs/claw-http-v1.openapi.json"


class ReplayTests(unittest.TestCase):
    def test_shared_events_match_openapi_runtime_event(self):
        schema = json.loads(OPENAPI.read_text(encoding="utf-8"))["components"]["schemas"]["RuntimeEvent"]
        properties = schema["properties"]
        self.assertEqual(set(properties["state"]["enum"]), embodied.STATES)
        self.assertEqual(properties["sequence"], {"type": "integer", "format": "uint64", "minimum": 0})
        kind = properties["kind"]
        self.assertEqual(kind["type"], "object")
        self.assertIn("type", kind["required"])
        self.assertEqual(kind["properties"]["type"]["type"], "string")
        for event in embodied.read_events(EVENTS):
            with self.subTest(sequence=event["sequence"]):
                self.assertEqual(set(schema["required"]), set(event))
                self.assertIn(event["state"], properties["state"]["enum"])
                self.assertGreaterEqual(event["sequence"], properties["sequence"]["minimum"])
                self.assertLessEqual(set(kind["required"]), set(event["kind"]))
                self.assertIsInstance(event["kind"]["type"], str)

    def test_gap_actions_and_completion_are_not_device_safety(self):
        report = embodied.evaluate(embodied.read_events(EVENTS))
        run = report["runs"][0]
        self.assertEqual(run["gaps"], [[3, 3]])
        self.assertEqual([action["type"] for action in run["actions"]],
                         ["tool_started", "tool_completed"])
        self.assertIn('"healthy":false', run["actions"][1]["output"])
        self.assertEqual(run["state"], "completed_pending_ack")
        self.assertTrue(run["terminal"])
        self.assertEqual(report["device_safety"], "unknown")

    def test_cancel_event_can_still_be_cancelling_and_duplicate_is_visible(self):
        event = embodied.read_events(EVENTS)[0]
        event.update(sequence=1, state="cancelling", kind={"type": "cancelled", "reason": "requested"})
        run = embodied.evaluate([event, event])["runs"][0]
        self.assertFalse(run["terminal"])
        self.assertEqual(run["out_of_order"], [1])

    def test_streams_have_separate_sequences_and_snapshots_are_not_ledger_entries(self):
        first = embodied.read_events(EVENTS)[0]
        second = {**first, "request_id": "other"}
        snapshot = {**first, "kind": {"type": "snapshot", "snapshot": {}}, "sequence": 4}
        runs = embodied.evaluate([first, second, snapshot])["runs"]
        self.assertEqual(len(runs), 2)
        self.assertEqual(runs[0]["snapshots"], 1)
        self.assertEqual(runs[0]["gaps"], [])

    def test_late_and_duplicate_events_do_not_roll_back_or_repeat_actions(self):
        first, started, finished, completed = embodied.read_events(EVENTS)
        run = embodied.evaluate([first, started, finished, completed, started, finished])["runs"][0]
        self.assertEqual(run["state"], "completed_pending_ack")
        self.assertEqual(run["state_observed_at_sequence"], 5)
        self.assertEqual([action["sequence"] for action in run["actions"]], [2, 4])
        self.assertEqual(run["duplicates"], [2, 4])
        later_running = {**started, "sequence": 6}
        self.assertEqual(embodied.evaluate([completed, later_running])["runs"][0]["state"],
                         "completed_pending_ack")

    def test_late_unseen_actions_are_counted_once_in_sequence_order(self):
        first, started, finished, completed = embodied.read_events(EVENTS)
        run = embodied.evaluate([first, finished, completed, started, started])["runs"][0]
        self.assertEqual([action["sequence"] for action in run["actions"]], [2, 4])
        self.assertEqual(run["out_of_order"], [2, 2])
        self.assertEqual(run["duplicates"], [2])
        self.assertEqual(run["gaps"], [[2, 3]])
        self.assertEqual(run["state"], "completed_pending_ack")

    def test_snapshot_resynchronizes_cursor_and_same_sequence_ack(self):
        first, started, finished, completed = embodied.read_events(EVENTS)
        snapshot = {**completed, "kind": {"type": "snapshot", "snapshot": {}}}
        acknowledged = {**snapshot, "state": "completed"}
        stale = {**snapshot, "state": "running"}
        run = embodied.evaluate([first, snapshot, acknowledged, stale, finished])["runs"][0]
        self.assertEqual(run["state"], "completed")
        self.assertEqual(run["state_observed_at_sequence"], 5)
        self.assertEqual(run["gaps"], [])
        self.assertEqual(run["snapshots"], 3)
        next_event = {**started, "sequence": 7}
        self.assertEqual(embodied.evaluate([first, snapshot, next_event])["runs"][0]["gaps"], [[6, 6]])
        run = embodied.evaluate([first, finished, snapshot, {**started, "sequence": 6}])["runs"][0]
        self.assertEqual(run["gaps"], [[2, 3]])
        self.assertEqual(run["duplicates"], [])
        self.assertEqual(run["last_sequence"], 6)

    def test_optional_run_identity_can_be_filled_but_not_changed(self):
        event = embodied.read_events(EVENTS)[0]
        old = {**event, "run_id": None, "agent_id": None}
        run = embodied.evaluate([old, event])["runs"][0]
        self.assertEqual((run["run_id"], run["agent_id"]), ("run-1", "default"))
        for field in ("run_id", "agent_id"):
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, "inconsistent identity"):
                embodied.evaluate([event, {**event, field: "other"}])

    def test_rejects_malformed_and_inconsistent_records(self):
        with patch("pathlib.Path.open", return_value=io.StringIO('{"sequence":true}\n')):
            with self.assertRaisesRegex(ValueError, "line 1"):
                embodied.read_events("ignored")
        event = embodied.read_events(EVENTS)[0]
        with patch("pathlib.Path.open", return_value=io.StringIO(json.dumps({**event, "state": []}))):
            with self.assertRaisesRegex(ValueError, "invalid state"):
                embodied.read_events("ignored")
        with self.assertRaisesRegex(ValueError, "inconsistent identity"):
            embodied.evaluate([event, {**event, "trace_id": "other"}])

    def test_cli_and_skill_draft_include_source_without_frontmatter_extensions(self):
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            self.assertEqual(embodied.main(["evaluate", str(EVENTS)]), 0)
        self.assertEqual(json.loads(output.getvalue())["device_safety"], "unknown")
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            self.assertEqual(embodied.main(["skill-draft", str(EVENTS), "--device", "duck",
                                            "--version", "1", "--result-source", "bench"]), 0)
        draft = output.getvalue()
        frontmatter = draft.split("---", 2)[1]
        self.assertNotIn("review_required", frontmatter)
        self.assertIn('"review_required": true', draft)
        self.assertIn('"result_source": "bench"', draft)
        self.assertIn(str(EVENTS).replace("\\", "\\\\"), draft)


if __name__ == "__main__":
    unittest.main()
