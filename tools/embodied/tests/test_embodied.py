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


class ReplayTests(unittest.TestCase):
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
