#!/usr/bin/env python3
"""Agent admission/budget probe for a live claw gateway.

Measures, against one running host, only observable API facts:
  * GET /v1/runtime   -> effective agent configuration, resource usage, status
  * POST /v1/runs     -> HTTP status per concurrent request (429 means rejected)
  * GET /v1/runs/{id} -> terminal state, error text, message count
  * POST /v1/runs/{id}/ack (optional) -> releases a completed_pending_ack run

It does not start/stop services and does not infer internal state.
"""

import argparse
import json
import sys
import threading
import time
import urllib.error
import urllib.request
import uuid

TERMINAL = {
    "completed",
    "completed_pending_ack",
    "failed",
    "cancelled",
    "recovery_required",
}


def http_json(base, path, token, data=None, method=None, timeout=30):
    body = None if data is None else json.dumps(data).encode()
    request = urllib.request.Request(
        base.rstrip("/") + path,
        data=body,
        method=method,
        headers={
            "Authorization": "Bearer " + token,
            "Content-Type": "application/json",
            "Accept": "application/json",
        },
    )
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            return response.status, json.load(response)
    except urllib.error.HTTPError as error:
        raw = error.read()
        try:
            payload = json.loads(raw)
        except ValueError:
            payload = {"raw": raw.decode("utf-8", "replace")}
        return error.code, payload


def wait_terminal(base, token, run_id, deadline_s):
    deadline = time.monotonic() + deadline_s
    last = None
    while time.monotonic() < deadline:
        status, snapshot = http_json(base, "/v1/runs/" + run_id, token)
        if status != 200:
            return status, snapshot
        last = snapshot
        if snapshot.get("state") in TERMINAL:
            return 200, snapshot
        time.sleep(0.25)
    return 0, {"state": "timeout", "last": last}


def acknowledge(base, token, run_id):
    return http_json(base, "/v1/runs/" + run_id + "/ack", token, {})


def one_run(base, token, index, message, results, deadline_s, ack=False):
    started = time.monotonic()
    entry = {"index": index, "started_offset_s": round(started - results["t0"], 3)}
    try:
        status, runtime = http_json(base, "/v1/runtime", token)
        entry["runtime_status"] = status
        if status != 200:
            entry["error"] = runtime
            results["entries"].append(entry)
            return
        request_id = "probe-" + uuid.uuid4().hex[:20]
        command = {
            "thread_id": runtime["thread_id"],
            "request_id": request_id,
            "user_message": message,
            "snapshot_fingerprint": runtime["snapshot_fingerprint"],
            "agent_id": None,
        }
        submit_status, accepted = http_json(base, "/v1/runs", token, command)
        entry["submit_status"] = submit_status
        entry["request_id"] = request_id
        if submit_status != 200:
            entry["submit_error"] = accepted
            entry["elapsed_s"] = round(time.monotonic() - started, 3)
            results["entries"].append(entry)
            return
        entry["run_id"] = accepted["run_id"]
        entry["replay"] = accepted.get("replay")
        state_status, snapshot = wait_terminal(base, token, accepted["run_id"], deadline_s)
        entry["state_status"] = state_status
        entry["state"] = snapshot.get("state")
        if snapshot.get("error"):
            entry["error"] = snapshot["error"]
        entry["messages"] = len(snapshot.get("messages") or [])
        entry["ack_required"] = snapshot.get("ack_required")
        if ack and snapshot.get("ack_required"):
            # The one admission slot stays occupied by a completed_pending_ack
            # run until it is acknowledged, so a sequential client that never
            # acks sees periodic 429s.
            ack_status, ack_body = acknowledge(base, token, accepted["run_id"])
            entry["ack_status"] = ack_status
            entry["ack_body"] = ack_body
            if ack_status != 200:
                entry["ack_error"] = ack_body
        entry["elapsed_s"] = round(time.monotonic() - started, 3)
        results["entries"].append(entry)
    except Exception as error:  # noqa: BLE001 - probe must report, not crash
        entry["exception"] = repr(error)
        entry["elapsed_s"] = round(time.monotonic() - started, 3)
        results["entries"].append(entry)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--base", default="http://127.0.0.1:8080")
    parser.add_argument("--token", required=True)
    parser.add_argument("--message", default="microduck health")
    parser.add_argument("--concurrency", type=int, default=1)
    parser.add_argument("--rounds", type=int, default=1)
    parser.add_argument("--deadline", type=float, default=90.0)
    parser.add_argument(
        "--ack",
        action="store_true",
        help="acknowledge each completed_pending_ack run to release the admission slot",
    )
    parser.add_argument("--out", default="-")
    args = parser.parse_args()

    summary = {
        "base": args.base,
        "message": args.message,
        "concurrency": args.concurrency,
        "rounds": args.rounds,
        "runtime": None,
        "entries": [],
    }
    status, runtime = http_json(args.base, "/v1/runtime", args.token)
    summary["runtime_status"] = status
    if status == 200:
        summary["runtime"] = {
            "thread_id": runtime.get("thread_id"),
            "agent": (runtime.get("configuration") or {}).get("agent"),
            "resource_usage": runtime.get("resource_usage"),
            "resource_status": runtime.get("resource_status"),
        }
    else:
        summary["runtime_error"] = runtime
        print(json.dumps(summary, indent=2))
        return 1

    for round_index in range(args.rounds):
        results = {"t0": time.monotonic(), "entries": []}
        threads = [
            threading.Thread(
                target=one_run,
                args=(
                    args.base,
                    args.token,
                    index,
                    args.message,
                    results,
                    args.deadline,
                    args.ack,
                ),
            )
            for index in range(args.concurrency)
        ]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join()
        results["entries"].sort(key=lambda item: item["index"])
        summary.setdefault("rounds_data", []).append(
            {"round": round_index, "entries": results["entries"]}
        )

    rendered = json.dumps(summary, indent=2)
    if args.out == "-":
        print(rendered)
    else:
        with open(args.out, "w", encoding="utf-8") as handle:
            handle.write(rendered + "\n")
        print(args.out)
    return 0


if __name__ == "__main__":
    sys.exit(main())