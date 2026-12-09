"""Regression tests for the deterministic quality verdict adapter."""

from __future__ import annotations

import importlib.util
import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[3]
SPEC = importlib.util.spec_from_file_location("quality_verdict", ROOT / "scripts/quality-verdict.py")
verdict = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(verdict)

WEIGHTS = {
    "Software": 20,
    "Recovery": 20,
    "Security": 20,
    "PortabilitySize": 15,
    "HardwareContract": 15,
    "Maintainability": 10,
}


def row(name, stage, category, status="Pass", required=True):
    return {
        "Name": name,
        "Stage": stage,
        "Category": category,
        "Status": status,
        "Required": required,
    }


def full_rows():
    return [
        row("software", "workspace", "Software"),
        row("recovery", "recovery", "Recovery"),
        row("security", "security", "Security"),
        row("portability", "profiles", "PortabilitySize"),
        row("hardware", "hardware", "HardwareContract"),
        row("maintainability", "hygiene", "Maintainability"),
    ]


def cli_request():
    return {
        "results": full_rows(),
        "categoryWeights": WEIGHTS,
        "selectedStages": ["workspace", "recovery", "security", "profiles", "hardware", "hygiene"],
        "stage": "all",
        "repositoryStable": True,
        "toolchainComplete": True,
        "rustVersionMatches": True,
        "pythonVersionMatches": True,
        "cacheBudgetWaived": False,
    }


class QualityVerdictTests(unittest.TestCase):
    def assess(self, results, **changes):
        values = dict(
            results=results,
            category_weights=WEIGHTS,
            selected_stages={"workspace", "recovery", "security", "profiles", "hardware", "hygiene"},
            stage="all",
            repository_stable=True,
            toolchain_complete=True,
            rust_version_matches=True,
            python_version_matches=True,
        )
        values.update(changes)
        return verdict.assess(**values)

    def test_clean_all_pass_is_verified(self):
        result = self.assess(full_rows())
        self.assertEqual(result["status"], "VERIFIED")
        self.assertTrue(result["localGateVerified"])
        self.assertEqual(result["score"], 100)
        self.assertEqual(result["evidenceCoverage"], 100.0)
        self.assertEqual(result["exitCode"], 0)
        self.assertFalse(result["hasNotRun"])
        self.assertFalse(result["hasFailure"])

    def test_required_failure_is_failed_but_executed(self):
        rows = full_rows()
        rows[2]["Status"] = "Fail"
        result = self.assess(rows)
        self.assertEqual(result["status"], "FAILED")
        self.assertFalse(result["localGateVerified"])
        self.assertEqual(result["score"], 80)
        self.assertEqual(result["evidenceCoverage"], 100.0)
        self.assertTrue(result["hasFailure"])
        self.assertEqual(result["exitCode"], 1)

    def test_required_not_run_has_priority_over_failure(self):
        rows = full_rows()
        rows[0]["Status"] = "Fail"
        rows[1]["Status"] = "NotRun"
        result = self.assess(rows)
        self.assertEqual(result["status"], "UNVERIFIED")
        self.assertIsNone(result["score"])
        self.assertTrue(result["hasNotRun"])
        self.assertTrue(result["hasFailure"])
        self.assertEqual(result["exitCode"], 1)
        self.assertEqual(
            {item["Name"]: item["Status"] for item in result["categories"]}["Recovery"],
            "Unverified",
        )

    def test_partial_required_not_run_and_selected_quick_failure(self):
        rows = [
            row("quick-fail", "quick", "Software", status="Fail", required=False),
            row("workspace-not-run", "workspace", "Software", status="NotRun", required=True),
        ]
        result = verdict.assess(
            rows, WEIGHTS, {"quick"}, "workspace", True, True, True, True
        )
        self.assertEqual(result["status"], "UNVERIFIED")
        self.assertTrue(result["selectedFailure"])
        self.assertEqual(result["exitCode"], 1)

    def test_quick_pass_can_exit_zero_without_release_verdict(self):
        result = verdict.assess(
            [row("quick", "quick", "Software", required=False)],
            WEIGHTS,
            {"quick"},
            "quick",
            True,
            True,
            True,
            True,
        )
        self.assertEqual(result["status"], "UNVERIFIED")
        self.assertFalse(result["localGateVerified"])
        self.assertIsNone(result["score"])
        self.assertEqual(result["exitCode"], 0)

    def test_absent_or_unknown_required_evidence_cannot_qualify(self):
        cases = {"empty": [], "advisory-only": [row("advisory", "quick", "Software", required=False)],
                 "missing-category": full_rows()[:-1]}
        for state in ("Running", "", None):
            rows = full_rows()
            rows[0]["Status"] = state
            cases[f"unknown-{state}"] = rows
        rows = full_rows()
        del rows[0]["Status"]
        cases["absent-status"] = rows
        for name, rows in cases.items():
            with self.subTest(case=name):
                result = self.assess(rows)
                self.assertEqual(result["status"], "UNVERIFIED")
                self.assertFalse(result["localGateVerified"])
                self.assertIsNone(result["score"])
                self.assertEqual(result["exitCode"], 1)

    def test_partial_pass_with_all_rows_still_cannot_qualify(self):
        result = self.assess(full_rows(), stage="workspace")
        self.assertEqual(result["status"], "UNVERIFIED")
        self.assertFalse(result["localGateVerified"])
        self.assertIsNone(result["score"])
        self.assertEqual(result["exitCode"], 0)

    def test_unstable_or_toolchain_or_policy_is_unverified(self):
        base = full_rows()
        for changes in (
            {"repository_stable": False},
            {"toolchain_complete": False},
            {"rust_version_matches": False},
            {"python_version_matches": False},
            {"advisory_format": True},
            {"skip_audit": True},
            {"cache_budget_waived": True},
        ):
            with self.subTest(changes=changes):
                result = self.assess(base, **changes)
                self.assertEqual(result["status"], "UNVERIFIED")
                self.assertIsNone(result["score"])
                self.assertEqual(result["exitCode"], 1)

    def test_qualification_flags_require_boolean_values(self):
        for field in ("repository_stable", "toolchain_complete", "rust_version_matches",
                      "python_version_matches", "advisory_format", "skip_audit", "cache_budget_waived"):
            for value in ("false", "true", 0, 1, None, [], {}):
                with self.subTest(field=field, value=value):
                    with self.assertRaisesRegex(ValueError, f"{field} must be a boolean"):
                        self.assess(full_rows(), **{field: value})

    def test_required_flags_require_boolean_values(self):
        for field in ("Required", "required"):
            for value in ("false", "true", 0, 1, None, [], {}):
                with self.subTest(field=field, value=value):
                    rows = full_rows()
                    del rows[0]["Required"]
                    rows[0][field] = value
                    with self.assertRaisesRegex(ValueError, "gate Required must be a boolean"):
                        self.assess(rows)

    def test_advisory_rows_do_not_affect_required_verdict(self):
        rows = full_rows() + [row("advisory", "hardware", "HardwareContract", "Fail", False)]
        result = self.assess(rows)
        self.assertEqual(result["status"], "VERIFIED")
        self.assertEqual(result["score"], 100)
        self.assertFalse(result["hasFailure"])
        self.assertEqual(result["exitCode"], 0)

    def test_complete_required_state_space_matches_qualification_specification(self):
        # Exhaust the supplied finite gate set, not processes or arbitrary input.
        # Qualification requires every required result plus all six premises;
        # an advisory failure never substitutes for required evidence.
        weights = {"Software": 40, "Security": 60}
        premises = ("repository_stable", "toolchain_complete", "rust_version_matches",
                    "python_version_matches", "advisory_format", "skip_audit", "cache_budget_waived")
        checked = 0
        for states in itertools.product(("Pass", "Fail", "NotRun"), repeat=3):
            rows = [row("software", "workspace", "Software", states[0]),
                    row("security-a", "security", "Security", states[1]),
                    row("security-b", "security", "Security", states[2]),
                    row("advisory", "hardware", "Security", "Fail", False)]
            for stage, values in itertools.product(
                    ("all", "workspace"), itertools.product((False, True), repeat=len(premises))):
                repository, tools, rust, python, advisory, audit_skipped, cache_waived = values
                result = verdict.assess(
                    rows, weights, {"workspace", "security", "hardware"}, stage,
                    **dict(zip(premises, values, strict=True)))
                complete = (stage == "all" and repository and tools and rust and python
                            and not advisory and not audit_skipped and not cache_waived
                            and "NotRun" not in states)
                expected_status = ("UNVERIFIED" if not complete else
                                   "VERIFIED" if set(states) == {"Pass"} else "FAILED")
                expected_score = None if not complete else (
                    (40 if states[0] == "Pass" else 0)
                    + (60 if states[1:] == ("Pass", "Pass") else 0))
                expected_coverage = round(100 * sum(state != "NotRun" for state in states) / 3, 2)
                if not repository:
                    expected_coverage = 0
                observed = (result["status"], result["localGateVerified"], result["score"],
                            result["exitCode"], result["evidenceCoverage"],
                            result["requiredGateCount"], result["evidencedGateCount"])
                execution_succeeded = (set(states) == {"Pass"}
                                       and (stage != "all" or expected_status == "VERIFIED"))
                expected = (expected_status, expected_status == "VERIFIED", expected_score,
                            0 if execution_succeeded else 1, expected_coverage,
                            3, sum(state != "NotRun" for state in states))
                if observed != expected:
                    self.fail(f"counterexample stage={stage}, states={states}, premises={values}: "
                              f"{observed!r} != {expected!r}")
                checked += 1
        self.assertEqual(checked, 6912)

    def test_cli_round_trip(self):
        with tempfile.TemporaryDirectory(dir=ROOT / ".tmp") as directory:
            directory = Path(directory)
            request = directory / "request.json"
            output = directory / "nested" / "result.json"
            request.write_text(json.dumps(cli_request()), encoding="utf-8")
            completed = subprocess.run(
                [sys.executable, "-B", str(ROOT / "scripts/quality-verdict.py"),
                 "--request", str(request), "--result", str(output)],
                cwd=ROOT, capture_output=True, text=True, check=False,
            )
            self.assertEqual(completed.returncode, 0, completed.stderr)
            self.assertEqual(json.loads(output.read_text(encoding="utf-8"))["status"], "VERIFIED")

    def test_cli_cache_budget_waiver_cannot_qualify(self):
        request_value = cli_request()
        request_value["cacheBudgetWaived"] = True
        with tempfile.TemporaryDirectory(dir=ROOT / ".tmp") as directory:
            directory = Path(directory)
            request = directory / "request.json"
            output = directory / "result.json"
            request.write_text(json.dumps(request_value), encoding="utf-8")
            completed = subprocess.run(
                [sys.executable, "-B", str(ROOT / "scripts/quality-verdict.py"),
                 "--request", str(request), "--result", str(output)],
                cwd=ROOT, capture_output=True, text=True, check=False,
            )
            self.assertEqual(completed.returncode, 0, completed.stderr)
            result = json.loads(output.read_text(encoding="utf-8"))
            self.assertEqual(result["status"], "UNVERIFIED")
            self.assertTrue(result["policyOverride"])
            self.assertFalse(result["localGateVerified"])
            self.assertIsNone(result["score"])

    def test_cli_rejects_non_boolean_qualification_without_publishing(self):
        cases = {}
        for field in ("repositoryStable", "toolchainComplete", "rustVersionMatches",
                      "pythonVersionMatches", "advisoryFormat", "skipAudit", "cacheBudgetWaived"):
            request = cli_request()
            request[field] = "false"
            cases[field] = request
        for value in ("false", 1):
            request = cli_request()
            request["results"][0]["Required"] = value
            cases[f"required-{value}"] = request
        with tempfile.TemporaryDirectory(dir=ROOT / ".tmp") as directory:
            directory = Path(directory)
            for name, data in cases.items():
                with self.subTest(case=name):
                    request = directory / f"{name}.json"
                    output = directory / f"{name}-result.json"
                    request.write_text(json.dumps(data), encoding="utf-8")
                    completed = subprocess.run(
                        [sys.executable, "-B", str(ROOT / "scripts/quality-verdict.py"),
                         "--request", str(request), "--result", str(output)],
                        cwd=ROOT, capture_output=True, text=True, check=False)
                    self.assertEqual(completed.returncode, 1, completed.stderr)
                    self.assertIn("must be a boolean", completed.stderr)
                    self.assertFalse(output.exists())

    def test_frozen_verdict_outcomes_without_legacy_processes(self):
        # Explicit historical outcomes keep this independent of assess().
        cases = [
            ('pass', {}, ('VERIFIED', 100, False, False, False, 0)),
            ('fail', {'statuses': ['Fail', 'Pass', 'Pass', 'Pass', 'Pass', 'Pass']},
             ('FAILED', 80, False, True, True, 1)),
            ('notrun', {'statuses': ['Pass', 'NotRun', 'Pass', 'Pass', 'Pass', 'Pass']},
             ('UNVERIFIED', None, True, False, False, 1)),
            ('unstable', {'repository_stable': False}, ('UNVERIFIED', None, False, False, False, 1)),
            ('policy', {'advisory_format': True}, ('UNVERIFIED', None, False, False, False, 1)),
            ('cache-budget-waived', {'cache_budget_waived': True},
             ('UNVERIFIED', None, False, False, False, 1)),
            ('quick', {'stage': 'quick', 'selected_stages': {'quick'}, 'quick_fail': True},
             ('UNVERIFIED', None, False, False, True, 1)),
        ]
        fields = ('status', 'score', 'hasNotRun', 'hasFailure', 'selectedFailure', 'exitCode')
        for name, values, expected in cases:
            with self.subTest(case=name):
                values = dict(values)
                rows = full_rows()
                for item, state in zip(rows, values.pop('statuses', ['Pass'] * 6), strict=True):
                    item['Status'] = state
                if values.pop('quick_fail', False):
                    rows.append(row('quick-fail', 'quick', 'Software', 'Fail', False))
                observed = self.assess(rows, **values)
                self.assertEqual(expected, tuple(observed[field] for field in fields))


if __name__ == "__main__":
    unittest.main()
