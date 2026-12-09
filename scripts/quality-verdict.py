"""Schema-independent quality verdict calculation.

This module owns only the deterministic score/status/exit-code calculation.  It
intentionally does not run gates or write evidence; callers keep repository,
toolchain, and schema-2 publication responsibilities.
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path
import sys
from typing import Any, Iterable, Mapping


_MISSING = object()


def _value(row: Mapping[str, Any], name: str, default: Any = _MISSING) -> Any:
    """Read a schema-2 key emitted by the runner (or its camel-case form)."""
    if name in row:
        return row[name]
    snake = name[0].lower() + name[1:]
    if snake in row:
        return row[snake]
    if default is not _MISSING:
        return default
    raise KeyError(name)


def _rows(results: Iterable[Mapping[str, Any]]) -> list[Mapping[str, Any]]:
    return [row for row in results if isinstance(row, Mapping)]


def assess(
    results: Iterable[Mapping[str, Any]],
    category_weights: Mapping[str, int] | Iterable[tuple[str, int]],
    selected_stages: Iterable[str],
    stage: str,
    repository_stable: bool,
    toolchain_complete: bool,
    rust_version_matches: bool,
    python_version_matches: bool,
    advisory_format: bool = False,
    skip_audit: bool = False,
    cache_budget_waived: bool = False,
) -> dict[str, Any]:
    """Return the existing quality verdict semantics for already-run rows.

    ``results`` is deliberately treated as data, rather than an execution
    object.  The coordinator must supply its complete planned gate inventory;
    this pure function checks result states and qualification prerequisites.
    """
    for name, value in (("repository_stable", repository_stable),
                        ("toolchain_complete", toolchain_complete),
                        ("rust_version_matches", rust_version_matches),
                        ("python_version_matches", python_version_matches),
                        ("advisory_format", advisory_format), ("skip_audit", skip_audit),
                        ("cache_budget_waived", cache_budget_waived)):
        if type(value) is not bool:
            raise ValueError(f"{name} must be a boolean")
    rows = _rows(results)
    for row in rows:
        if type(_value(row, "Required", False)) is not bool:
            raise ValueError("gate Required must be a boolean")
    weights = dict(category_weights.items() if isinstance(category_weights, Mapping)
                   else category_weights)
    selected = set(selected_stages)

    categories: list[dict[str, Any]] = []
    for name, weight in weights.items():
        category_rows = [
            row for row in rows
            if _value(row, "Category", "") == name and _value(row, "Required", False)
        ]
        incomplete = not category_rows or any(
            _value(row, "Status", "") not in ("Pass", "Fail") for row in category_rows)
        has_failure = any(_value(row, "Status", "") == "Fail" for row in category_rows)
        status = "Unverified" if incomplete else "Fail" if has_failure else "Pass"
        categories.append({
            "Name": name,
            "Weight": weight,
            "Status": status,
            "EarnedPoints": weight if status == "Pass" else 0,
        })

    required_rows = [row for row in rows if _value(row, "Required", False)]
    has_not_run = any(_value(row, "Status", "") == "NotRun" for row in required_rows)
    has_unknown_state = any(
        _value(row, "Status", "") not in ("Pass", "Fail", "NotRun") for row in required_rows)
    has_failure = any(_value(row, "Status", "") == "Fail" for row in required_rows)
    required_count = len(required_rows)
    evidenced_count = sum(
        1 for row in required_rows if _value(row, "Status", "") in ("Pass", "Fail")
    )
    coverage = round(100 * evidenced_count / required_count, 2) if repository_stable and required_count else 0
    policy_override = advisory_format or skip_audit or cache_budget_waived
    evidence_incomplete = (
        stage != "all"
        or not required_rows
        or any(item["Status"] == "Unverified" for item in categories)
        or has_not_run
        or has_unknown_state
        or not repository_stable
        or not toolchain_complete
        or not rust_version_matches
        or not python_version_matches
        or policy_override
    )
    score = None if evidence_incomplete else sum(item["EarnedPoints"] for item in categories)
    status = (
        "UNVERIFIED" if evidence_incomplete
        else "FAILED" if has_failure or score != 100
        else "VERIFIED"
    )
    local_gate_verified = status == "VERIFIED" and score == 100
    selected_failure = any(
        _value(row, "Stage", "") in selected
        and _value(row, "Status", "") == "Fail"
        and (_value(row, "Required", False) or _value(row, "Stage", "") in ("quick", "core"))
        for row in rows
    )
    exit_code = 1 if (selected_failure or has_not_run or has_unknown_state
                      or (stage == "all" and not local_gate_verified)) else 0
    return {
        "categories": categories,
        "hasNotRun": has_not_run,
        "hasFailure": has_failure,
        "requiredGateCount": required_count,
        "evidencedGateCount": evidenced_count,
        "evidenceCoverage": coverage,
        "toolchainComplete": toolchain_complete,
        "policyOverride": policy_override,
        "evidenceIncomplete": evidence_incomplete,
        "score": score,
        "status": status,
        "localGateVerified": local_gate_verified,
        "selectedFailure": selected_failure,
        "exitCode": exit_code,
    }


def _read_json(path: str) -> Any:
    if path == "-":
        return json.load(sys.stdin)
    return json.loads(Path(path).read_text(encoding="utf-8-sig"))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--request", required=True, help="JSON request path, or '-' for stdin")
    parser.add_argument("--result", required=True, help="JSON result path")
    args = parser.parse_args(argv)
    try:
        request = _read_json(args.request)
        if not isinstance(request, Mapping):
            raise ValueError("request must be a JSON object")
        result = assess(
            results=request.get("results", []),
            category_weights=request["categoryWeights"],
            selected_stages=request["selectedStages"],
            stage=request["stage"],
            repository_stable=request["repositoryStable"],
            toolchain_complete=request["toolchainComplete"],
            rust_version_matches=request["rustVersionMatches"],
            python_version_matches=request["pythonVersionMatches"],
            advisory_format=request.get("advisoryFormat", False),
            skip_audit=request.get("skipAudit", False),
            cache_budget_waived=request.get("cacheBudgetWaived", False),
        )
        output = Path(args.result)
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_text(json.dumps(result, ensure_ascii=False, separators=(",", ":")), encoding="utf-8")
    except (KeyError, OSError, TypeError, ValueError, json.JSONDecodeError) as error:
        print(f"quality verdict failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
