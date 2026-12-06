#!/usr/bin/env python3
"""Concurrent full-load runner for the Radxa Zero 3W test board.

One orchestrator process spawns independent worker processes so that native
libraries (GStreamer, RKNN, ONNX Runtime) are not serialised by one GIL:

  camera   real V4L2 capture through GStreamer appsink, frames counted
  npu      RKNN YOLOv8n inference (single core, no core_mask on RK3566)
  onnx     4 CPU ONNX Runtime workers on the staged pickup model
  gateway  8 concurrent HTTP clients against claw-gateway /v1/runtime
  microduck 50 Hz agent.move stream on the robotd agent socket
  agent    periodic 4x microduck health + 4x hello against the gateway

The orchestrator samples memory, thermal and load once per second and writes
summary.json, samples.csv and one JSON file per worker under --outdir.

Nothing here starts, stops or reconfigures a service: it measures a running
board. Sub-commands:

  run      orchestrate a bounded test
  worker   internal worker entry point
"""

from __future__ import annotations

import argparse
import json
import os
import socket
import statistics
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path

TERMINAL = {"completed", "completed_pending_ack", "failed", "cancelled", "recovery_required"}


def now() -> float:
    return time.monotonic()


def percentile(values, fraction):
    if not values:
        return None
    ordered = sorted(values)
    index = max(0, min(len(ordered) - 1, int(round(fraction * (len(ordered) - 1)))))
    return ordered[index]


def latency_summary(seconds):
    if not seconds:
        return {"count": 0}
    ms = [value * 1000.0 for value in seconds]
    return {
        "count": len(ms),
        "min_ms": round(min(ms), 2),
        "avg_ms": round(sum(ms) / len(ms), 2),
        "p95_ms": round(percentile(ms, 0.95), 2),
        "max_ms": round(max(ms), 2),
    }


# ---------------------------------------------------------------- gateway http
class Gateway:
    def __init__(self, base, token, timeout=20.0):
        self.base = base.rstrip("/")
        self.token = token
        self.timeout = timeout

    def call(self, path, data=None, method=None):
        body = None if data is None else json.dumps(data).encode()
        request = urllib.request.Request(
            self.base + path,
            data=body,
            method=method,
            headers={
                "Authorization": "Bearer " + self.token,
                "Content-Type": "application/json",
                "Accept": "application/json",
            },
        )
        try:
            with urllib.request.urlopen(request, timeout=self.timeout) as response:
                return response.status, json.load(response)
        except urllib.error.HTTPError as error:
            raw = error.read()
            try:
                return error.code, json.loads(raw)
            except ValueError:
                return error.code, {"raw": raw.decode("utf-8", "replace")}

    def runtime(self):
        return self.call("/v1/runtime")


def agent_task(gateway, message, deadline):
    """One run request: submit, then poll to a terminal state."""
    entry = {"message": message, "request_id": "fl-" + uuid.uuid4().hex[:18]}
    started = now()
    status, runtime = gateway.runtime()
    if status != 200:
        entry.update(http=status, error=runtime, elapsed_s=round(now() - started, 3))
        return entry
    command = {
        "thread_id": runtime["thread_id"],
        "request_id": entry["request_id"],
        "user_message": message,
        "snapshot_fingerprint": runtime["snapshot_fingerprint"],
        "agent_id": None,
    }
    status, accepted = gateway.call("/v1/runs", command)
    entry["http"] = status
    if status != 200:
        entry["rejected"] = accepted
        entry["elapsed_s"] = round(now() - started, 3)
        return entry
    entry["run_id"] = accepted["run_id"]
    while now() < deadline:
        state_status, snapshot = gateway.call("/v1/runs/" + accepted["run_id"])
        if state_status != 200:
            entry["state_http"] = state_status
            break
        if snapshot.get("state") in TERMINAL:
            entry["state"] = snapshot.get("state")
            entry["messages"] = len(snapshot.get("messages") or [])
            entry["ack_required"] = snapshot.get("ack_required")
            if snapshot.get("error"):
                entry["error"] = snapshot["error"]
            break
        time.sleep(0.1)
    else:
        entry["state"] = "poll_timeout"
    entry["elapsed_s"] = round(now() - started, 3)
    return entry


def agent_burst(gateway, count, health, deadline_s):
    deadline = now() + deadline_s
    entries = []
    threads = []

    def collect(index, message):
        entries.append(agent_task(gateway, message, deadline))

    for index in range(count):
        message = "microduck health" if index < health else "hello"
        thread = threading.Thread(target=collect, args=(index, message))
        thread.start()
        threads.append(thread)
    for thread in threads:
        thread.join()
    return entries


# ------------------------------------------------------------------- workers
def worker_camera(args):
    import gi

    gi.require_version("Gst", "1.0")
    from gi.repository import Gst

    Gst.init(None)
    pipeline = Gst.parse_launch(
        "v4l2src device=%s ! videoconvert ! appsink name=sink max-buffers=2 drop=true sync=false"
        % args.device
    )
    sink = pipeline.get_by_name("sink")
    frames = 0
    errors = []
    bus = pipeline.get_bus()
    pipeline.set_state(Gst.State.PLAYING)
    started = now()
    try:
        while now() - started < args.duration:
            sample = sink.emit("pull-sample")
            if sample is None:
                message = bus.pop_filtered(Gst.MessageType.ERROR | Gst.MessageType.EOS)
                if message is not None:
                    errors.append(str(message.type))
                    break
                time.sleep(0.005)
                continue
            frames += 1
        elapsed = now() - started
    finally:
        pipeline.set_state(Gst.State.NULL)
    return {
        "device": args.device,
        "frames": frames,
        "elapsed_s": round(elapsed, 3),
        "fps": round(frames / elapsed, 2) if elapsed > 0 else 0.0,
        "errors": errors,
    }


def worker_npu(args):
    import numpy as np
    from rknnlite.api import RKNNLite

    runtime = RKNNLite()
    loaded = runtime.load_rknn(args.model)
    initialised = runtime.init_runtime()
    latencies = []
    errors = []
    started = now()
    input_tensor = np.random.rand(1, 3, 640, 640).astype(np.float32)
    try:
        while now() - started < args.duration:
            begin = now()
            try:
                output = runtime.inference(inputs=[input_tensor])
                if not output or output[0] is None:
                    errors.append("empty output")
            except Exception as error:  # noqa: BLE001 - worker reports, never crashes the run
                errors.append(repr(error))
            latencies.append(now() - begin)
    finally:
        runtime.release()
    elapsed = now() - started
    summary = latency_summary(latencies)
    summary.update(
        frames=len(latencies),
        fps=round(len(latencies) / elapsed, 2) if elapsed > 0 else 0.0,
        elapsed_s=round(elapsed, 3),
        load_rknn=loaded,
        init_runtime=initialised,
        errors=len(errors),
        error_samples=errors[:5],
    )
    return summary


def worker_onnx(args):
    import numpy as np
    import onnxruntime as ort

    options = ort.SessionOptions()
    options.intra_op_num_threads = 1
    options.inter_op_num_threads = 1
    options.log_severity_level = 3
    session = ort.InferenceSession(
        args.model, sess_options=options, providers=["CPUExecutionProvider"]
    )
    name = session.get_inputs()[0].name
    window = np.random.rand(1, 50, 63).astype(np.float32)
    loops = 0
    errors = 0
    started = now()
    while now() - started < args.duration:
        try:
            session.run(None, {name: window})
            loops += 1
        except Exception:  # noqa: BLE001 - count, do not abort the load
            errors += 1
        window = np.roll(window, -1, axis=1)
        window[0, -1, :] = np.random.rand(63).astype(np.float32)
    elapsed = now() - started
    return {
        "model": args.model,
        "loops": loops,
        "errors": errors,
        "elapsed_s": round(elapsed, 3),
        "loops_per_s": round(loops / elapsed, 2) if elapsed > 0 else 0.0,
    }


def worker_gateway(args):
    gateway = Gateway(args.base, args.token)
    counters = {"requests": 0, "errors": 0, "statuses": {}}
    lock = threading.Lock()
    started = now()

    def client():
        while now() - started < args.duration:
            status, _ = gateway.runtime()
            with lock:
                counters["requests"] += 1
                counters["errors"] += 0 if status == 200 else 1
                counters["statuses"][str(status)] = counters["statuses"].get(str(status), 0) + 1

    threads = [threading.Thread(target=client) for _ in range(args.clients)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    elapsed = now() - started
    counters["elapsed_s"] = round(elapsed, 3)
    counters["requests_per_s"] = round(counters["requests"] / elapsed, 2) if elapsed > 0 else 0.0
    return counters


class Rpc:
    """Line-delimited JSON-RPC over one unix socket."""

    def __init__(self, path):
        self.socket = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.socket.settimeout(5)
        self.socket.connect(str(path))
        self.stream = self.socket.makefile("rb")
        self.counter = 0

    def send(self, method, params):
        self.counter += 1
        payload = {"jsonrpc": "2.0", "id": self.counter, "method": method, "params": params}
        self.socket.sendall((json.dumps(payload) + "\n").encode())
        return self.counter

    def call(self, method, params):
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


def worker_microduck_manual(args):
    """50 Hz robot.move on the trusted manual socket, the same path as the 2026-11-24 run."""
    manual = Rpc(args.socket)
    enable = manual.call("robot.enable", {"on": True})
    health_ok = 0
    health_errors = 0
    sent = 0
    accepted = 0
    busy = 0
    rejected = 0
    rtts = []
    error_samples = []
    disable = None
    started = now()
    next_slot = started
    next_health = started
    try:
        while now() - started < args.duration:
            next_slot += 1.0 / args.hz
            delay = next_slot - now()
            if delay > 0:
                time.sleep(delay)
            if now() - started >= args.duration:
                break
            begin = now()
            reply = manual.call("robot.move", {"vx": 0.05, "vy": 0.0, "vyaw": 0.0})
            rtts.append(now() - begin)
            sent += 1
            error = reply.get("error")
            if error is None:
                accepted += 1
            elif error.get("message") == "busy":
                busy += 1
                if len(error_samples) < 8:
                    error_samples.append(reply)
            else:
                rejected += 1
                if len(error_samples) < 8:
                    error_samples.append(reply)
            if now() >= next_health:
                next_health += args.health_interval
                reply = manual.call("robot.health", {})
                if reply.get("result", {}).get("healthy") is not None:
                    health_ok += 1
                else:
                    health_errors += 1
        stop_reply = manual.call("robot.stop", {})
        disable = manual.call("robot.enable", {"on": False})
    finally:
        manual.close()
    elapsed = now() - started
    summary = latency_summary(rtts)
    summary.update(
        duration_s=round(elapsed, 3),
        target_hz=args.hz,
        achieved_hz=round(sent / elapsed, 2) if elapsed > 0 else 0.0,
        sent=sent,
        accepted=accepted,
        busy=busy,
        rejected=rejected,
        health_ok=health_ok,
        health_errors=health_errors,
        enable=enable,
        disable=disable,
        stop_reply=stop_reply,
        error_samples=error_samples,
    )
    return summary


def worker_microduck_agent(args):
    """Agent-socket control. The lease lives LEASE_MS=1000 ms and has no renewal call."""
    control = Rpc(args.socket)
    manual = Rpc(args.socket.replace("-agent.sock", ".sock"))
    health_ok = 0
    health_errors = 0
    sent = 0
    accepted = 0
    busy = 0
    rejected = 0
    rtts = []
    error_samples = []
    init_reply = control.call("agent.acquire", {})
    if "result" not in init_reply:
        return {"fatal": init_reply}
    lease = init_reply["result"]
    leases = 1
    lease_renewals = 0
    lease_acquired = now()
    observe = control.call("agent.observe", {"session": lease["session"]})
    observation = observe.get("result", {})
    sequence = 0
    started = now()
    next_slot = started
    next_health = started
    try:
        while now() - started < args.duration:
            next_slot += 1.0 / args.hz
            delay = next_slot - now()
            if delay > 0:
                time.sleep(delay)
            if now() - started >= args.duration:
                break
            # expires_ms is robotd's monotonic clock, so the age is tracked locally
            # instead of comparing it with time.time(). The lease is re-taken at 0.9 s,
            # below LEASE_MS=1000; without a renewal call an expired lease rejects the
            # move with "expired or invalid control".
            if now() - lease_acquired >= 0.9:
                renewed = control.call("agent.acquire", {})
                if "result" in renewed:
                    lease = renewed["result"]
                    leases += 1
                    lease_renewals += 1
                    sequence = 0
                    lease_acquired = now()
                    observation = control.call("agent.observe", {"session": lease["session"]}).get("result", {})
            # The advisory gate also bounds the observation age (MAX_AGE_MS=250), so
            # every move carries a freshly observed frame.
            observe = control.call("agent.observe", {"session": lease["session"]})
            observation = observe.get("result", observation)
            sequence += 1
            params = {
                "session": lease["session"],
                "lease": lease["lease"],
                "sequence": sequence,
                "deadline_ms": observation.get("captured_ms", 0) + 200,
                "observation": observation.get("observation"),
                "action_id": "load-%d" % sequence,
                "vx": 0.05,
                "vy": 0.0,
                "vyaw": 0.0,
            }
            begin = now()
            reply = control.call("agent.move", params)
            rtts.append(now() - begin)
            sent += 1
            error = reply.get("error")
            if error is None and reply.get("result", {}).get("accepted"):
                accepted += 1
            elif error is not None and error.get("message") == "busy":
                busy += 1
                if len(error_samples) < 8:
                    error_samples.append(reply)
            else:
                rejected += 1
                if len(error_samples) < 8:
                    error_samples.append(reply)
            if now() >= next_health:
                next_health += args.health_interval
                reply = manual.call("robot.health", {})
                if reply.get("result", {}).get("healthy") is not None:
                    health_ok += 1
                else:
                    health_errors += 1
        fresh = control.call("agent.observe", {"session": lease["session"]})
        observation = fresh.get("result", observation)
        stop = {
            "session": lease["session"],
            "lease": lease["lease"],
            "sequence": sequence + 1,
            "deadline_ms": observation.get("captured_ms", 0) + 200,
            "action_id": "load-stop",
        }
        stop_reply = control.call("agent.stop", stop)
    finally:
        control.close()
        manual.close()
    elapsed = now() - started
    summary = latency_summary(rtts)
    summary.update(
        duration_s=round(elapsed, 3),
        target_hz=args.hz,
        achieved_hz=round(sent / elapsed, 2) if elapsed > 0 else 0.0,
        sent=sent,
        accepted=accepted,
        busy=busy,
        rejected=rejected,
        health_ok=health_ok,
        health_errors=health_errors,
        stop_reply=stop_reply,
        leases=leases,
        lease_renewals=lease_renewals,
        error_samples=error_samples,
    )
    return summary


def worker_agent(args):
    gateway = Gateway(args.base, args.token)
    status, runtime = gateway.runtime()
    result = {
        "runtime_http": status,
        "configuration": (runtime.get("configuration") or {}) if status == 200 else None,
        "resource_usage": runtime.get("resource_usage") if status == 200 else None,
        "bursts": [],
    }
    if status != 200:
        result["runtime_error"] = runtime
        return result
    started = now()
    while now() - started < args.duration:
        entries = agent_burst(
            gateway,
            args.health if args.messages == "health" else args.health * 2,
            args.health,
            args.deadline,
        )
        result["bursts"].append({"at_s": round(now() - started, 2), "entries": entries})
        time.sleep(max(1.0, args.interval))
    return result


WORKERS = {
    "camera": worker_camera,
    "npu": worker_npu,
    "onnx": worker_onnx,
    "gateway": worker_gateway,
    "microduck": worker_microduck_manual,
    "agent": worker_agent,
}


def worker_main(args):
    if args.kind == "microduck":
        result = (
            worker_microduck_manual(args) if args.path == "manual" else worker_microduck_agent(args)
        )
    else:
        result = WORKERS[args.kind](args)
    if args.out:
        Path(args.out).write_text(json.dumps(result, indent=2), encoding="utf-8")
    print(json.dumps(result))


# -------------------------------------------------------------- orchestrator
def read_meminfo():
    values = {}
    for line in Path("/proc/meminfo").read_text().splitlines():
        key, _, rest = line.partition(":")
        values[key] = int(rest.split()[0])
    return values


def sample(board):
    meminfo = read_meminfo()
    thermal = board / "thermal"
    temp = None
    zone = Path("/sys/class/thermal/thermal_zone0/temp")
    if zone.is_file():
        temp = round(int(zone.read_text().strip()) / 1000.0, 1)
    load = os.getloadavg()
    return {
        "t": round(now(), 3),
        "mem_total_mib": round(meminfo["MemTotal"] / 1024.0, 1),
        "mem_used_mib": round((meminfo["MemTotal"] - meminfo["MemAvailable"]) / 1024.0, 1),
        "mem_available_mib": round(meminfo["MemAvailable"] / 1024.0, 1),
        "mem_free_mib": round(meminfo["MemFree"] / 1024.0, 1),
        "cached_mib": round(meminfo["Cached"] / 1024.0, 1),
        "temp_c": temp,
        "load1": round(load[0], 2),
    }


def pss_mib(pid):
    path = Path("/proc/%d/smaps_rollup" % pid)
    if not path.is_file():
        return None
    for line in path.read_text().splitlines():
        if line.startswith("Pss:"):
            return round(int(line.split()[1]) / 1024.0, 1)
    return None


def spawn(name, kind, outdir, duration, extra):
    out = outdir / ("worker-%s.json" % name)
    command = [sys.executable, os.path.abspath(__file__), "worker", "--kind", kind,
               "--duration", str(duration), "--out", str(out)] + extra
    log = open(outdir / ("worker-%s.log" % name), "wb")
    process = subprocess.Popen(command, stdout=log, stderr=subprocess.STDOUT)
    return {"name": name, "kind": kind, "process": process, "out": out, "log": log}


def run_main(args):
    outdir = Path(args.outdir)
    outdir.mkdir(parents=True, exist_ok=True)
    started = now()
    children = []

    common = ["--base", args.base, "--token", args.token]
    if args.camera_device:
        children.append(spawn("camera", "camera", outdir, args.duration, ["--device", args.camera_device]))
    if args.npu_model:
        children.append(spawn("npu", "npu", outdir, args.duration, ["--model", args.npu_model]))
    for index in range(args.onnx_workers):
        children.append(
            spawn("onnx-%d" % (index + 1), "onnx", outdir, args.duration, ["--model", args.onnx_model])
        )
    children.append(
        spawn("gateway", "gateway", outdir, args.duration, common + ["--clients", str(args.gateway_clients)])
    )
    if args.agent:
        children.append(
            spawn("agent", "agent", outdir, args.duration,
                  common
                  + ["--health", str(args.agent_health), "--interval", str(args.agent_interval),
                     "--messages", args.agent_messages])
        )
    if args.microduck_socket:
        children.append(
            spawn("microduck", "microduck", outdir, args.duration,
                  ["--socket", args.microduck_socket, "--hz", str(args.microduck_hz)])
        )

    samples = []
    while now() - started < args.duration + 2:
        entry = sample(outdir)
        entry["claw_pss_mib"] = pss_mib(args.claw_pid) if args.claw_pid else None
        samples.append(entry)
        time.sleep(args.sample_interval)

    for child in children:
        try:
            child["process"].wait(timeout=30)
        except subprocess.TimeoutExpired:
            child["process"].terminate()
            child["process"].wait(timeout=10)
        child["log"].close()
        child["exit_code"] = child["process"].returncode

    elapsed = now() - started
    worker_results = {}
    for child in children:
        key = child["name"]
        try:
            worker_results[key] = json.loads(child["out"].read_text())
        except Exception as error:  # noqa: BLE001 - missing worker output is data
            worker_results[key] = {"missing": repr(error), "exit_code": child.get("exit_code")}

    summary = {
        "duration_s": round(elapsed, 2),
        "max_used_mib": max(item["mem_used_mib"] for item in samples),
        "min_available_mib": min(item["mem_available_mib"] for item in samples),
        "max_temp_c": max(item["temp_c"] for item in samples if item["temp_c"] is not None),
        "max_load": max(item["load1"] for item in samples),
        "max_claw_pss_mib": max(
            (item["claw_pss_mib"] for item in samples if item["claw_pss_mib"] is not None),
            default=None,
        ),
        "exit_codes": {child["name"]: child.get("exit_code") for child in children},
        "workers": worker_results,
    }
    (outdir / "summary.json").write_text(json.dumps(summary, indent=2), encoding="utf-8")
    with (outdir / "samples.csv").open("w", encoding="utf-8") as handle:
        handle.write("t,mem_total_mib,mem_used_mib,mem_available_mib,mem_free_mib,cached_mib,temp_c,load1,claw_pss_mib\n")
        for item in samples:
            handle.write(",".join(str(item[key]) for key in
                                  ("t", "mem_total_mib", "mem_used_mib", "mem_available_mib",
                                   "mem_free_mib", "cached_mib", "temp_c", "load1", "claw_pss_mib")) + "\n")
    print(json.dumps(summary, indent=2))
    return 0


def build_parser():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    run = sub.add_parser("run")
    run.add_argument("--duration", type=float, default=300.0)
    run.add_argument("--outdir", required=True)
    run.add_argument("--base", default="http://127.0.0.1:8080")
    run.add_argument("--token", default=os.environ.get("FSQ_GATEWAY_TOKEN", ""))
    run.add_argument("--camera-device", default="/dev/video0")
    run.add_argument("--npu-model", default="")
    run.add_argument("--onnx-model", default="/opt/fsq-claw/models/pickup_detector.onnx")
    run.add_argument("--onnx-workers", type=int, default=4)
    run.add_argument("--gateway-clients", type=int, default=8)
    run.add_argument("--agent", action="store_true")
    run.add_argument("--agent-health", type=int, default=4)
    run.add_argument("--agent-messages", default="both", choices=["both", "health"])
    run.add_argument("--agent-interval", type=float, default=60.0)
    run.add_argument("--microduck-socket", default="")
    run.add_argument("--microduck-hz", type=float, default=50.0)
    run.add_argument("--claw-pid", type=int, default=0)
    run.add_argument("--sample-interval", type=float, default=1.0)

    work = sub.add_parser("worker")
    work.add_argument("--kind", required=True, choices=sorted(WORKERS))
    work.add_argument("--duration", type=float, required=True)
    work.add_argument("--out", default="")
    work.add_argument("--device", default="/dev/video0")
    work.add_argument("--model", default="")
    work.add_argument("--base", default="http://127.0.0.1:8080")
    work.add_argument("--token", default="")
    work.add_argument("--clients", type=int, default=8)
    work.add_argument("--socket", default="/run/robotd.sock")
    work.add_argument("--path", default="manual", choices=["manual", "agent"])
    work.add_argument("--hz", type=float, default=50.0)
    work.add_argument("--health", type=int, default=4)
    work.add_argument("--messages", default="both", choices=["both", "health"])
    work.add_argument("--interval", type=float, default=60.0)
    work.add_argument("--deadline", type=float, default=90.0)
    work.add_argument("--health-interval", type=float, default=5.0)
    return parser


def main():
    args = build_parser().parse_args()
    if args.command == "worker":
        worker_main(args)
        return 0
    return run_main(args)


if __name__ == "__main__":
    sys.exit(main())