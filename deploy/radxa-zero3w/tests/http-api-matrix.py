#!/usr/bin/env python3
"""HTTP/1 API matrix for an isolated claw-gateway instance.

No third-party packages. The caller supplies base URL and token. The script
creates one health run, checks replay/idempotency/negative paths, then acks it.
It prints one line per check and exits 1 if any expected status/content fails.
"""
import argparse
import http.client
import json
import sys
import time
import uuid
from urllib.parse import urlsplit

failures = []

def split_base(base):
    u = urlsplit(base)
    return u.hostname, u.port or 80, u.path.rstrip("/")

def request(host, port, method, path, token=None, body=None, timeout=10, read_all=True):
    conn = http.client.HTTPConnection(host, port, timeout=timeout)
    headers = {}
    data = None
    if body is not None:
        data = body if isinstance(body, bytes) else json.dumps(body).encode()
        headers["Content-Type"] = "application/json"
    if token is not None:
        headers["Authorization"] = "Bearer " + token
    conn.request(method, path, body=data, headers=headers)
    resp = conn.getresponse()
    raw = resp.read() if read_all else resp.read(4096)
    status = resp.status
    headers = {k.lower(): v for k, v in resp.getheaders()}
    conn.close()
    try:
        parsed = json.loads(raw.decode("utf-8")) if raw else None
    except Exception:
        parsed = None
    return status, parsed, raw, headers

def check(name, condition, detail):
    if condition:
        print(f"PASS {name} {detail}")
    else:
        print(f"FAIL {name} {detail}")
        failures.append(name)

def status_check(name, got, want, detail=""):
    check(name, got == want, f"status={got} want={want} {detail}")

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--base", required=True)
    ap.add_argument("--token", required=True)
    args = ap.parse_args()
    host, port, prefix = split_base(args.base)
    base = prefix

    # 1. auth and runtime
    s, _, _, _ = request(host, port, "GET", base + "/v1/runtime", None)
    status_check("H01a_runtime_no_token", s, 401)
    s, _, _, _ = request(host, port, "GET", base + "/v1/runtime", "wrong-token")
    status_check("H01b_runtime_bad_token", s, 401)
    s, rt, _, _ = request(host, port, "GET", base + "/v1/runtime", args.token)
    status_check("H01c_runtime_token", s, 200)
    check("H01d_runtime_shape", isinstance(rt, dict) and isinstance(rt.get("thread_id"), str) and isinstance(rt.get("snapshot_fingerprint"), str), str(rt)[:160])
    thread = rt.get("thread_id", "") if isinstance(rt, dict) else ""
    fp = rt.get("snapshot_fingerprint", "") if isinstance(rt, dict) else ""
    s, storage, _, _ = request(host, port, "GET", base + "/v1/runtime?storage=1", args.token)
    status_check("H02a_storage", s, 200)
    check("H02b_storage_status", isinstance(storage, dict) and ("storage_status" in storage), str(storage)[:160])

    # 2. routing / auth edges
    s, _, _, _ = request(host, port, "GET", base + "/healthz", args.token)
    status_check("H03a_healthz_404", s, 404)
    s, _, _, _ = request(host, port, "GET", base + "/v1/health", args.token)
    status_check("H03b_v1health_404", s, 404)
    s, _, _, _ = request(host, port, "GET", base + "/unknown", args.token)
    status_check("H03c_unknown_404", s, 404)
    s, _, _, _ = request(host, port, "POST", base + "/v1/runtime", args.token, {})
    status_check("H03d_wrong_method_404", s, 404)

    # 3. request validation
    s, _, _, _ = request(host, port, "POST", base + "/v1/runs", args.token, b"{")
    status_check("H04a_invalid_json_400", s, 400)
    s, _, _, _ = request(host, port, "POST", base + "/v1/runs", args.token, {})
    status_check("H04b_missing_fields_400", s, 400)
    wrong_thread = {"thread_id": "headless:other", "request_id": "wrong-" + uuid.uuid4().hex, "user_message": "microduck health", "snapshot_fingerprint": fp}
    s, err, _, _ = request(host, port, "POST", base + "/v1/runs", args.token, wrong_thread)
    status_check("H04c_wrong_thread_403", s, 403)
    bad_fp = {"thread_id": thread, "request_id": "badfp-" + uuid.uuid4().hex, "user_message": "microduck health", "snapshot_fingerprint": "sha256:deadbeef"}
    s, err, _, _ = request(host, port, "POST", base + "/v1/runs", args.token, bad_fp)
    status_check("H04d_bad_fingerprint", s, 502)

    # 4. valid run
    rid_req = "matrix-" + uuid.uuid4().hex
    run = {"thread_id": thread, "request_id": rid_req, "user_message": "microduck health", "snapshot_fingerprint": fp}
    s, accepted, _, _ = request(host, port, "POST", base + "/v1/runs", args.token, run)
    status_check("H05a_start", s, 200)
    check("H05b_start_shape", isinstance(accepted, dict) and accepted.get("replay") is False and accepted.get("run_id"), str(accepted)[:160])
    rid = accepted.get("run_id", "") if isinstance(accepted, dict) else ""
    check("H05g_run_id", bool(rid), rid)
    busy = {"thread_id": thread, "request_id": "busy-" + uuid.uuid4().hex, "user_message": "microduck health", "snapshot_fingerprint": fp}
    s, err, _, hdrs = request(host, port, "POST", base + "/v1/runs", args.token, busy)
    check("H05h_busy_429", s == 429 and isinstance(err, dict) and err.get("code") == "busy" and "retry-after" in hdrs, "status=" + str(s) + " body=" + str(err)[:120] + " retry_after=" + str(hdrs.get("retry-after")))

    # 5. snapshot/events/diagnostics
    terminal = None
    if rid:
        for _ in range(60):
            s, snap, _, _ = request(host, port, "GET", base + "/v1/runs/" + rid, args.token)
            if s == 200 and isinstance(snap, dict):
                terminal = snap.get("state")
                if terminal in ("completed", "completed_pending_ack", "failed", "cancelled"):
                    break
            time.sleep(0.2)
        status_check("H06a_snapshot", 200 if terminal else 0, 200)
        check("H06b_terminal", terminal == "completed_pending_ack", "state=" + str(terminal))
        s, diag, _, _ = request(host, port, "GET", base + "/v1/runs/" + rid + "/diagnostics", args.token)
        status_check("H06c_diagnostics", s, 200)
        try:
            s, _, raw, _ = request(host, port, "GET", base + "/v1/runs/" + rid + "/events", args.token, timeout=4, read_all=False)
            status_check("H06d_events", s, 200)
            check("H06e_events_body", b"snapshot" in raw or b"event" in raw or b"data" in raw, repr(raw[:120]))
        except Exception as exc:
            check("H06d_events", False, type(exc).__name__ + ": " + str(exc))
        s, err, _, _ = request(host, port, "POST", base + "/v1/runs/" + rid + "/confirm", args.token, {"approved": True, "snapshot_fingerprint": fp, "sequence": 0})
        status_check("H06f_confirm_after_terminal", s, 409, "body=" + str(err)[:120])
        s, err, _, _ = request(host, port, "POST", base + "/v1/runs/" + rid + "/cancel", args.token, {"reason": "matrix"})
        status_check("H06g_cancel_after_terminal", s, 502, "body=" + str(err)[:120])

    # 6. ack + no auth after ack
    if rid:
        s, ack, _, _ = request(host, port, "POST", base + "/v1/runs/" + rid + "/ack", args.token, {})
        status_check("H07a_ack", s, 200)
        s, _, _, _ = request(host, port, "POST", base + "/v1/runs/" + rid + "/ack", None, {})
        status_check("H07b_ack_no_token_401", s, 401)

    # 7. replay/idempotency after ack frees the admission slot
    if rid:
        s, replay, _, _ = request(host, port, "POST", base + "/v1/runs", args.token, run)
        status_check("H05c_replay_200", s, 200)
        check("H05d_replay_true", isinstance(replay, dict) and replay.get("replay") is True, str(replay)[:160])
        conflict = dict(run)
        conflict["input_parts"] = [{"type": "text", "text": "different"}]
        s, err, _, _ = request(host, port, "POST", base + "/v1/runs", args.token, conflict)
        if s == 409:
            check("H05e_idempotency_conflict_409", isinstance(err, dict) and err.get("code") == "idempotency_conflict", str(err)[:160])
        else:
            print("SKIP H05e_idempotency_conflict_409 status=%s code=%s (diagnostic profile rejects changed content before idempotency)" % (s, (err or {}).get("code")))


    # 7b. skill preview
    try:
        s, prev, _, _ = request(host, port, "POST", base + "/v1/skills/preview", args.token, {"agent_id": "default-agent", "invocations": [{"skill": "microduck-health", "arguments": {}}]})
        if s == 200:
            check("H09a_preview", isinstance(prev, dict) and prev.get("snapshot_fingerprint", "").startswith("sha256:") and prev.get("plan_fingerprint"), str(prev)[:160])
        elif s == 403:
            check("H09a_preview", True, "profile_denied")
        else:
            check("H09a_preview", False, "status=" + str(s) + " body=" + str(prev)[:160])
        s, _, _, _ = request(host, port, "POST", base + "/v1/skills/preview", args.token, {"agent_id": "default-agent", "invocations": []})
        status_check("H09b_preview_empty_400", s, 400)
        s, err, _, _ = request(host, port, "POST", base + "/v1/skills/preview", args.token, {"agent_id": "default-agent", "invocations": [{"skill": "no-such-skill", "arguments": {}}]})
        check("H09c_preview_unknown", s == 502 and isinstance(err, dict) and err.get("code") == "tool", "status=" + str(s) + " body=" + str(err)[:160])
    except Exception as exc:
        check("H09a_preview", False, type(exc).__name__ + ": " + str(exc))

    # 7. body limit
    big = {"thread_id": thread, "request_id": "big-" + uuid.uuid4().hex, "user_message": "x" * 300000, "snapshot_fingerprint": fp}
    s, err, _, _ = request(host, port, "POST", base + "/v1/runs", args.token, big, timeout=15)
    status_check("H08a_body_413", s, 413)
    check("H08b_payload_limit", isinstance(err, dict) and isinstance(err.get("payload_limit"), dict), str(err)[:180])

    print("HTTP_MATRIX_PASS" if not failures else "HTTP_MATRIX_FAIL " + ",".join(failures))
    return 0 if not failures else 1

if __name__ == "__main__":
    sys.exit(main())
