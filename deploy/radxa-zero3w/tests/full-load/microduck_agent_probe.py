#!/usr/bin/env python3
"""Probe the Microduck agent control path and explain its rejections.

The patched robotd gates every `agent.move` on session, lease, sequence,
`deadline_ms` and observation age, and the lease lives `LEASE_MS = 1000`
without any renewal call. This probe separates the two possible causes of a
rejection:

* lease expiry - the rejection happens at least `LEASE_MS` after
  `agent.acquire` returned;
* observation staleness - the rejection happens earlier and the observation
  age at send time (`observation_age_at_send_ms`) is already above
  `MAX_AGE_MS` (250 ms). The deadline is built as `captured_ms + 200`, so
  `deadline_slack_ms` stays positive exactly while the observation is fresh.

It refreshes the observation every cycle and re-acquires whenever the lease is
gone, so the numbers describe what a real controller can achieve on this build.

Usage on the board (as `claw`):

    sudo -u claw python3 microduck_agent_probe.py --duration 60 \
        --agent-socket /run/robotd-agent.sock --manual-socket /run/robotd.sock \
        --hz 50 --out /tmp/agent-probe.json
"""

import argparse
import json
import socket
import statistics
import time


class Rpc:
    """Minimal newline-delimited JSON-RPC client for a robotd unix socket."""

    def __init__(self, path):
        self.path = path
        self.socket = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.socket.settimeout(5.0)
        self.socket.connect(path)
        self.stream = self.socket.makefile("rb")
        self.counter = 0

    def send(self, method, params=None):
        self.counter += 1
        payload = {"jsonrpc": "2.0", "id": self.counter, "method": method}
        if params is not None:
            payload["params"] = params
        self.socket.sendall((json.dumps(payload) + "\n").encode())
        return self.counter

    def call(self, method, params=None):
        expected = self.send(method, params)
        reply = json.loads(self.stream.readline())
        if reply.get("id") != expected:
            raise RuntimeError("mismatched jsonrpc id: %r" % (reply,))
        return reply

    def close(self):
        try:
            self.stream.close()
        finally:
            self.socket.close()


def acquire(agent):
    """Take the control lease."""
    reply = agent.call("agent.acquire", {})
    if "result" not in reply:
        return None, reply
    return reply["result"], None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--duration", type=float, default=60.0)
    parser.add_argument("--hz", type=float, default=50.0)
    parser.add_argument("--agent-socket", default="/run/robotd-agent.sock")
    parser.add_argument("--manual-socket", default="/run/robotd.sock")
    parser.add_argument("--velocity", type=float, default=0.0)
    parser.add_argument("--out", default="")
    args = parser.parse_args()

    manual = Rpc(args.manual_socket)
    released = manual.call("agent.release_manual", {})
    agent = Rpc(args.agent_socket)

    lease, failure = acquire(agent)
    if lease is None:
        print(json.dumps({"stage": "acquire", "reply": failure, "released": released}, indent=2))
        return 1

    accepted = 0
    rejected = 0
    errors = {}
    leases = 1
    first_reject_after_acquire_s = None
    accepted_per_lease = []
    this_lease_accepted = 0
    attempt_latency_ms = []
    observation_ages_ms = []
    deadline_slack_ms = []
    sequence = 0
    observation = agent.call("agent.observe", {"session": lease["session"]}).get("result")
    lease_started = time.monotonic()
    started = lease_started
    next_slot = started

    while time.monotonic() - started < args.duration:
        next_slot += 1.0 / args.hz
        delay = next_slot - time.monotonic()
        if delay > 0:
            time.sleep(delay)
        if time.monotonic() - started >= args.duration:
            break

        fresh = agent.call("agent.observe", {"session": lease["session"]})
        if "result" in fresh:
            observation = fresh["result"]
        if not observation:
            continue
        # robotd stamps captured_ms on CLOCK_MONOTONIC, the same clock as
        # time.monotonic(), so the age at send is the quantity that decides
        # whether the observation is accepted (MAX_AGE_MS = 250).
        age_ms = time.monotonic() * 1000.0 - observation["captured_ms"]
        observation_ages_ms.append(age_ms)
        deadline_slack_ms.append(200.0 - age_ms)

        sequence += 1
        begin = time.monotonic()
        reply = agent.call(
            "agent.move",
            {
                "session": lease["session"],
                "lease": lease["lease"],
                "sequence": sequence,
                "deadline_ms": observation["captured_ms"] + 200,
                "observation": observation.get("observation"),
                "action_id": "probe-%d" % sequence,
                "vx": args.velocity,
                "vy": 0.0,
                "vyaw": 0.0,
            },
        )
        attempt_latency_ms.append((time.monotonic() - begin) * 1000.0)

        if reply.get("result", {}).get("accepted"):
            accepted += 1
            this_lease_accepted += 1
            continue

        rejected += 1
        message = (reply.get("error") or {}).get("message", "unknown")
        errors[message] = errors.get(message, 0) + 1
        if first_reject_after_acquire_s is None:
            first_reject_after_acquire_s = round(time.monotonic() - lease_started, 3)

        if time.monotonic() - lease_started >= 1.0:
            accepted_per_lease.append(this_lease_accepted)
            renewed, renewal_failure = acquire(agent)
            if renewed is None:
                key = "reacquire:%s" % ((renewal_failure.get("error") or {}).get("message", "unknown"))
                errors[key] = errors.get(key, 0) + 1
                break
            leases += 1
            lease = renewed
            observation = agent.call("agent.observe", {"session": lease["session"]}).get("result")
            sequence = 0
            this_lease_accepted = 0
            lease_started = time.monotonic()

    accepted_per_lease.append(this_lease_accepted)
    stop = agent.call(
        "agent.stop",
        {
            "session": lease["session"],
            "lease": lease["lease"],
            "sequence": sequence + 1,
            "deadline_ms": (observation or {}).get("captured_ms", 0) + 200,
            "action_id": "probe-stop",
        },
    )
    applied = agent.call("agent.applied", {"session": lease["session"]})

    elapsed = time.monotonic() - started
    summary = {
        "duration_s": round(elapsed, 3),
        "target_hz": args.hz,
        "attempt_hz": round((accepted + rejected) / elapsed, 2),
        "accepted": accepted,
        "rejected": rejected,
        "accepted_hz": round(accepted / elapsed, 2),
        "errors": errors,
        "leases": leases,
        "accepted_per_lease": accepted_per_lease,
        "first_reject_after_acquire_s": first_reject_after_acquire_s,
        "observation_age_at_send_ms": {
            "min": round(min(observation_ages_ms), 1) if observation_ages_ms else None,
            "median": round(statistics.median(observation_ages_ms), 1) if observation_ages_ms else None,
            "max": round(max(observation_ages_ms), 1) if observation_ages_ms else None,
        },
        "deadline_slack_ms": {
            "min": round(min(deadline_slack_ms), 1) if deadline_slack_ms else None,
            "max": round(max(deadline_slack_ms), 1) if deadline_slack_ms else None,
        },
        "attempt_latency_ms": {
            "median": round(statistics.median(attempt_latency_ms), 2) if attempt_latency_ms else None,
            "max": round(max(attempt_latency_ms), 2) if attempt_latency_ms else None,
        },
        "release_manual": released,
        "stop": stop,
        "applied": applied,
    }
    if args.out:
        with open(args.out, "w", encoding="utf-8") as handle:
            json.dump(summary, handle, indent=2)
    print(json.dumps(summary, indent=2))
    agent.close()
    manual.close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())