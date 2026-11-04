"""Offline inspection of serialized claw RuntimeEvent records."""

import argparse
import json
import sys
from pathlib import Path


TERMINAL = {"cancelled", "completed_pending_ack", "completed", "failed"}
STATES = TERMINAL | {"accepted", "running", "waiting_confirmation", "recovery_required", "cancelling"}


def read_events(path):
    events = []
    with Path(path).open(encoding="utf-8") as source:
        for line_number, line in enumerate(source, 1):
            if not line.strip():
                continue
            try:
                event = json.loads(line)
            except json.JSONDecodeError as error:
                raise ValueError(f"line {line_number}: invalid JSON: {error.msg}") from error
            if not isinstance(event, dict):
                raise ValueError(f"line {line_number}: expected an event object")
            for field in ("thread_id", "request_id", "trace_id", "snapshot_fingerprint"):
                if not isinstance(event.get(field), str) or not event[field]:
                    raise ValueError(f"line {line_number}: invalid {field}")
            if any(field not in event or (event[field] is not None and not isinstance(event[field], str))
                   for field in ("run_id", "agent_id")):
                raise ValueError(f"line {line_number}: invalid run_id or agent_id")
            sequence = event.get("sequence")
            if type(sequence) is not int or not 0 <= sequence <= 2**64 - 1:
                raise ValueError(f"line {line_number}: invalid sequence")
            if not isinstance(event.get("state"), str) or event["state"] not in STATES:
                raise ValueError(f"line {line_number}: invalid state")
            kind = event.get("kind")
            if not isinstance(kind, dict) or not isinstance(kind.get("type"), str) or not kind["type"]:
                raise ValueError(f"line {line_number}: invalid kind")
            events.append(event)
    if not events:
        raise ValueError("input contains no events")
    return events


def evaluate(events):
    runs = {}
    for event in events:
        key = (event["thread_id"], event["request_id"])
        run = runs.setdefault(key, {
            "thread_id": key[0], "request_id": key[1], "trace_id": event["trace_id"],
            "snapshot_fingerprint": event["snapshot_fingerprint"], "last_sequence": 0,
            "gaps": [], "out_of_order": [], "actions": [], "snapshots": 0,
        })
        if (event["trace_id"] != run["trace_id"] or
                event["snapshot_fingerprint"] != run["snapshot_fingerprint"]):
            raise ValueError(f"inconsistent identity for thread {key[0]!r}, request {key[1]!r}")
        sequence = event["sequence"]
        kind = event["kind"]
        if kind["type"] == "snapshot":
            # Snapshots are transport projections, not durable ledger entries.
            run["snapshots"] += 1
        elif sequence > run["last_sequence"]:
            if sequence > run["last_sequence"] + 1:
                run["gaps"].append([run["last_sequence"] + 1, sequence - 1])
            run["last_sequence"] = sequence
        else:
            run["out_of_order"].append(sequence)
        if kind["type"] in {"tool_started", "tool_completed", "confirmation_required", "recovery_required"}:
            run["actions"].append({**kind, "sequence": sequence})
        run["state"] = event["state"]
        run["state_observed_at_sequence"] = sequence
        run["terminal"] = event["state"] in TERMINAL
    return {"runs": list(runs.values()), "device_safety": "unknown"}


def skill_draft(report, device, version, result_source, event_source):
    provenance = json.dumps({
        "review_required": True, "device": device, "version": version,
        "result_source": result_source, "event_source": event_source, "evaluation": report,
    }, ensure_ascii=True, indent=2).replace("`", "\\u0060")
    return ("---\nname: embodied-review-draft\n"
            "description: Offline event review draft; human review required\n"
            "allowed_tools: []\nrequired_capabilities: []\nrequire_confirmation: true\n---\n"
            "# Review required\n\n"
            "This is an unreviewed draft, not evidence that the device is safe. "
            "Review the source events and device observations before using it.\n\n"
            f"```json\n{provenance}\n```\n")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("replay", "evaluate", "skill-draft"):
        command = commands.add_parser(name)
        command.add_argument("events", help="local RuntimeEvent NDJSON file")
        if name == "skill-draft":
            command.add_argument("--device", required=True)
            command.add_argument("--version", required=True)
            command.add_argument("--result-source", required=True)
    args = parser.parse_args(argv)
    try:
        events = read_events(args.events)
        report = evaluate(events)
        if args.command == "replay":
            for event in events:
                print(json.dumps(event, ensure_ascii=True))
            print(json.dumps({"evaluation": report}, ensure_ascii=True))
        elif args.command == "evaluate":
            print(json.dumps(report, ensure_ascii=True, indent=2))
        else:
            if any(not value.strip() for value in (args.device, args.version, args.result_source)):
                raise ValueError("device, version, and result source must be non-empty")
            print(skill_draft(report, args.device, args.version, args.result_source, args.events), end="")
    except (OSError, UnicodeError, ValueError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
