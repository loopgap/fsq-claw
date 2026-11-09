"""Drive the real Rust resource_probe; no admission or recovery decisions live here."""

import argparse
import asyncio
from collections import OrderedDict
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import gzip
import hashlib
import json
import math
import os
from pathlib import Path
import random
import re
import select
import signal
import socket
import stat
import struct
import subprocess
import sys
import threading
import time
import tomllib
import urllib.error
import urllib.request
import uuid
import zlib

from soak_microduck import db_rows, db_sample, http as gateway_http, prestarted_pids, process_sample
from smoke_gateway import http as gateway_stream, verify_health


REPO = Path(__file__).resolve().parents[2]
TEMP_ROOT = (REPO / ".tmp").resolve()
PROBE_CONFIGURATION = {"agent.max_concurrent_runs": 8, "runtime.resources.active_tasks": 8,
                       "runtime.resources.waiting_tasks": 16,
                       "runtime.max_terminal_requests": 2, "memory.max_entries": 2}
HTTP_CONFIGURATION = {"runtime": {"max_terminal_requests": 2, "terminal_retention_days": 30},
                      "memory": {"max_entries": 2}, "agent": {"max_concurrent_runs": 8}}


class EvidenceLimitError(RuntimeError):
    pass


class EvidenceJournal:
    """Keep experiment evidence bounded; production audit is stored separately."""

    def __init__(self, output, compact=False, normal_limit=14 * 1024 * 1024,
                 reserve=2 * 1024 * 1024, filename="events.jsonl.gz"):
        self.file = (output / filename).open("xb", buffering=0)
        self.stream = gzip.GzipFile(filename="", mode="wb", compresslevel=6, fileobj=self.file, mtime=0)
        self.compact = compact
        self.normal_limit = normal_limit
        self.limit = normal_limit + reserve
        self.bytes_written = 0
        self.uncompressed_bytes = 0
        self.external_bytes = 0
        self.external_limit = 2 * 1024 * 1024
        self.polls = {}
        self.states = OrderedDict()

    def __enter__(self):
        return self

    def __exit__(self, *_args):
        self.stream.close()
        self.file.close()

    def write(self, line):
        data = line.encode("utf-8")
        event = json.loads(line)
        critical = event.get("kind") in ("first_error", "poll_statistics")
        if len(data) > 1024 * 1024 or self.file.tell() + len(data) + 4096 > self.limit:
            raise EvidenceLimitError("experiment event evidence exceeded its byte limit")
        self.stream.write(data)
        self.stream.flush(zlib.Z_SYNC_FLUSH)
        self.uncompressed_bytes += len(data)
        self.bytes_written = self.file.tell()
        if not critical and self.bytes_written > self.normal_limit:
            raise EvidenceLimitError("experiment event evidence exceeded its byte limit")

    def flush(self):
        self.stream.flush(zlib.Z_SYNC_FLUSH)

    def write_external(self, file, data):
        if self.external_bytes + len(data) > self.external_limit:
            raise EvidenceLimitError("experiment subprocess output exceeded its byte limit")
        file.write(data)
        self.external_bytes += len(data)

    def reply(self, message, operation, identity, elapsed_ns):
        if operation == "voice_pop_playback" and isinstance(message.get("result"), dict):
            result = dict(message["result"])
            result.pop("payload", None)
            message = {**message, "result": {**result, "payload_recorded": False}}
        poll = operation in ("snapshot", "resources", "fixture_state", "recovery_status")
        if poll:
            stats = self.polls.setdefault(operation, {"count": 0, "changes": 0, "total_ns": 0,
                                                       "min_ns": None, "max_ns": 0})
            stats["count"] += 1
            stats["total_ns"] += elapsed_ns
            stats["min_ns"] = elapsed_ns if stats["min_ns"] is None else min(stats["min_ns"], elapsed_ns)
            stats["max_ns"] = max(stats["max_ns"], elapsed_ns)
            result = message.get("result")
            if self.compact and message.get("ok") and isinstance(result, dict):
                if operation == "snapshot":
                    state = {name: result.get(name) for name in ("thread_id", "request_id", "trace_id", "run_id",
                                                                   "agent_id", "snapshot_fingerprint", "state",
                                                                   "ack_required", "recovery_required", "error")}
                elif operation == "recovery_status":
                    state = {name: result.get(name) for name in ("isolated_tools", "isolated_physical_resources",
                                                                 "physical_unavailable", "failures", "timeouts", "restored")}
                elif operation == "fixture_state":
                    state = {name: {key: value.get(key) for key in ("calls", "finished", "queries", "read_fault",
                                                                   "probe_fault", "dropped_effects", "effects")}
                             for name, value in result.items()}
                else:
                    state = result
                key = (operation, identity)
                if self.states.get(key) == state:
                    self.states.move_to_end(key)
                    return
                self.states[key] = state
                self.states.move_to_end(key)
                if len(self.states) > 64:
                    self.states.popitem(last=False)
            stats["changes"] += 1
        self.write(json.dumps({"kind": "probe_reply", "wall_ns": time.time_ns(),
                               "monotonic_ns": time.monotonic_ns(), "message": message}, ensure_ascii=False) + "\n")


class ProbeError(RuntimeError):
    def __init__(self, detail):
        self.detail = detail
        super().__init__(json.dumps(detail, ensure_ascii=False))


class ArrivalLedger:
    """Record each planned request and its observed admission and terminal state."""

    def __init__(self, prefix, count, origin, interval, record, width=8, fingerprint=None):
        self.record = record
        self.fingerprint = fingerprint
        self.requests = {f"{prefix}{index:0{width}d}": {"scheduled": origin + index * interval,
                         "dispatched": False, "sent": False, "admission": None,
                         "terminal": None, "client_timeout": False}
                         for index in range(count)}
        record({"kind": "arrival_plan", "snapshot_fingerprint": fingerprint, "requests": [
            {"request_id": key, "scheduled": value["scheduled"]} for key, value in self.requests.items()]})

    def dispatch(self, request_id, when):
        entry = self.requests[request_id]
        if entry["dispatched"] or type(when) not in (int, float) or not math.isfinite(when):
            raise AssertionError(f"duplicate request dispatch: {request_id}")
        entry.update(dispatched=True, dispatch_at=when)
        self.record({"kind": "arrival_dispatch", "request_id": request_id, "dispatch_at": when})

    def sent(self, request_id, when):
        entry = self.requests[request_id]
        if not entry["dispatched"] or entry["sent"] or when != entry["dispatch_at"]:
            raise AssertionError(f"invalid request send: {request_id}")
        entry.update(sent=True, sent_at=when)
        self.record({"kind": "arrival_sent", "request_id": request_id, "sent": when})

    def delivery_unknown(self, request_id, client_timeout=False):
        entry = self.requests[request_id]
        if (not entry["dispatched"] or entry["sent"] or entry.get("delivery_recorded")
                or type(client_timeout) is not bool):
            raise AssertionError(f"invalid unknown delivery: {request_id}")
        entry.update(client_timeout=client_timeout, delivery_recorded=True)
        self.record({"kind": "arrival_delivery_unknown", "request_id": request_id,
                     "client_timeout": client_timeout})

    def admission(self, request_id, state, run_id=None, client_timeout=False):
        entry = self.requests[request_id]
        if (not entry["sent"] or entry["admission"] is not None or type(client_timeout) is not bool
                or state not in ("accepted", "rejected", "unknown")
                or (state == "accepted" and (not isinstance(run_id, str) or not run_id))
                or (state != "accepted" and run_id is not None)):
            raise AssertionError(f"invalid request admission: {request_id}")
        entry.update(admission=state, run_id=run_id, client_timeout=client_timeout)
        self.record({"kind": "arrival_admission", "request_id": request_id, "admission": state,
                     "run_id": run_id, "client_timeout": client_timeout})

    def terminal(self, request_id, state, when, client_timeout=False):
        entry = self.requests[request_id]
        if (entry["admission"] != "accepted" or entry["terminal"] is not None
                or state not in ("completed", "failed", "cancelled", "unknown")
                or type(client_timeout) is not bool or type(when) not in (int, float)
                or not math.isfinite(when) or when < entry["sent_at"]):
            raise AssertionError(f"invalid request terminal: {request_id}")
        entry.update(terminal=state, terminal_at=when, client_timeout=client_timeout)
        self.record({"kind": "arrival_terminal", "request_id": request_id, "terminal": state,
                     "run_id": entry["run_id"], "terminal_at": when, "client_timeout": client_timeout})

    def counts(self):
        entries = list(self.requests.values())
        sent = [entry for entry in entries if entry["sent"]]
        accepted = [entry for entry in sent if entry["admission"] == "accepted"]
        return {"planned": len(entries), "sent": len(sent),
                "missed": sum(not entry["dispatched"] for entry in entries),
                "delivery_unknown": sum(entry["dispatched"] and not entry["sent"] for entry in entries),
                "accepted": len(accepted),
                "rejected": sum(entry["admission"] == "rejected" for entry in sent),
                "admission_unknown": sum(entry["admission"] in (None, "unknown") for entry in sent),
                "completed": sum(entry["terminal"] == "completed" for entry in accepted),
                "failed": sum(entry["terminal"] == "failed" for entry in accepted),
                "cancelled": sum(entry["terminal"] == "cancelled" for entry in accepted),
                "terminal_unknown": sum(entry["terminal"] == "unknown" for entry in accepted),
                "in_flight": sum(entry["terminal"] is None for entry in accepted),
                "client_timeouts": sum(entry["client_timeout"] for entry in entries)}


def nearest_rank(values, percentile):
    if not values:
        return None
    return sorted(values)[math.ceil(percentile * len(values)) - 1]


def file_sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def read_toml_with_hash(path):
    data = path.read_bytes()
    return tomllib.loads(data.decode("utf-8")), hashlib.sha256(data).hexdigest()


def runtime_deadline_seconds(limits):
    run = limits.get("run") if isinstance(limits, dict) else None
    milliseconds = run.get("max_duration_ms") if isinstance(run, dict) else None
    return milliseconds / 1000 if type(milliseconds) is int and milliseconds > 0 else None


def manifest_lock_sha256(path):
    manifest = json.loads(path.read_text(encoding="utf-8-sig"))
    direct = manifest.get("cargo_lock_sha256")
    files = manifest.get("files")
    if isinstance(files, dict):
        entry = files.get("Cargo.lock", {})
    elif isinstance(files, list):
        entry = next((item for item in files if item.get("path") == "Cargo.lock"), {})
    else:
        entry = {}
    recorded = entry.get("sha256") if isinstance(entry, dict) else None
    if direct and recorded and direct != recorded:
        raise ValueError("source manifest contains conflicting Cargo.lock hashes")
    return direct or recorded


def effect_log_summary(path):
    data = path.read_bytes()
    if len(data) > 4 * 1024 * 1024 or (data and not data.endswith(b"\n")):
        raise ValueError(f"effect log is oversized or has an incomplete record: {path}")
    records = []
    for line in data.splitlines():
        value = json.loads(line)
        if (not isinstance(value, dict) or not isinstance(value.get("action_id"), str)
                or not value["action_id"] or type(value.get("attempt")) is not int or value["attempt"] <= 0
                or value.get("run_id") is not None and not isinstance(value["run_id"], str)):
            raise ValueError(f"invalid effect log record: {path}")
        records.append(value)
    return {"bytes": len(data), "sha256": hashlib.sha256(data).hexdigest(), "records": len(records)}


def new_output(value):
    path = Path(value).resolve()
    if path == TEMP_ROOT or TEMP_ROOT not in path.parents:
        raise ValueError("output must be a new directory inside .tmp")
    path.mkdir(parents=False, exist_ok=False)
    return path


def write_summary(output, summary):
    data = (json.dumps(summary, ensure_ascii=False, indent=2) + "\n").encode("utf-8")
    if len(data) > 1024 * 1024:
        digest = hashlib.sha256(data).hexdigest()
        size = len(data)
        summary.clear()
        summary.update(status="failed", passed=False, error="experiment summary exceeded its byte limit",
                       oversized_summary_bytes=size, oversized_summary_sha256=digest)
        data = (json.dumps(summary, ensure_ascii=False, indent=2) + "\n").encode("utf-8")
    with (output / "summary.json").open("xb") as file:
        file.write(data)


def control_peer(socket_path):
    path = Path(socket_path).resolve(strict=True)
    if TEMP_ROOT not in path.parents or not stat.S_ISSOCK(path.stat().st_mode):
        raise ValueError("control socket must be a local Unix socket under .tmp")
    if not hasattr(socket, "SO_PEERCRED"):
        raise ValueError("Unix peer credentials are unavailable")
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
        connection.settimeout(2)
        connection.connect(str(path))
        credentials = connection.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i"))
    pid, uid, gid = struct.unpack("3i", credentials)
    if pid <= 0:
        raise ValueError("control peer PID is unavailable")
    return {"pid": pid, "uid": uid, "gid": gid, "socket": str(path)}


def filesystem_sample(path, nonce):
    path = Path(path).resolve(strict=True)
    if not nonce or len(nonce) != 48 or any(char not in "0123456789abcdef" for char in nonce):
        raise ValueError("a valid actor filesystem nonce is required")
    device = path.stat().st_dev
    matches = []
    for line in Path("/proc/self/mountinfo").read_text().splitlines():
        left, separator, right = line.partition(" - ")
        fields, tail = left.split(), right.split()
        if not separator or len(fields) < 5 or len(tail) < 2:
            continue
        if fields[2] != f"{os.major(device)}:{os.minor(device)}":
            continue
        mount = Path(re.sub(r"\\([0-7]{3})", lambda item: chr(int(item.group(1), 8)), fields[4]))
        if path == mount or mount in path.parents:
            matches.append((len(mount.parts), mount, tail[0], tail[1]))
    if not matches:
        raise ValueError("actor filesystem mount is not visible")
    _, mount, filesystem, source = max(matches, key=lambda item: item[0])
    if filesystem != "ext4" or (mount / ".actorfs-owner").read_text().strip() != nonce:
        raise ValueError("actor filesystem type or nonce does not match")
    usage = os.statvfs(path)
    total, available = usage.f_blocks * usage.f_frsize, usage.f_bavail * usage.f_frsize
    if total > 1024 * 1024 * 1024 or available < 128 * 1024 * 1024:
        raise ValueError("actor filesystem exceeds 1 GiB or has less than 128 MiB available")
    return {"type": filesystem, "source": source, "mount": str(mount), "device": device,
            "total_bytes": total, "free_bytes": usage.f_bfree * usage.f_frsize,
            "available_bytes": available, "nonce": nonce}


def validate_storage_limits(limits, filesystem):
    fields = ("memory_db_bytes", "graph_db_bytes", "wal_soft_bytes", "wal_reserve_bytes",
              "backup_temp_bytes", "logs_bytes", "reserve_bytes")
    if (not isinstance(limits, dict) or type(limits.get("volume_bytes")) is not int
            or any(type(limits.get(key)) is not int or limits[key] <= 0 for key in fields)
            or limits["reserve_bytes"] < 128 * 1024 * 1024
            or limits["volume_bytes"] > filesystem["total_bytes"]
            or sum(limits[key] for key in fields) > limits["volume_bytes"]):
        raise ValueError("actual storage limits do not fit the verified filesystem and reserve")


def storage_execution_evidence():
    return {"per_database_wal": "unknown", "backup_io": "unknown"}


def checked_storage_status(value):
    fields = ("memory_database_bytes", "graph_database_bytes", "memory_wal_bytes", "graph_wal_bytes",
              "backup_temp_bytes", "logs_bytes", "unknown_bytes", "reserved_bytes", "reservations")
    if not isinstance(value, dict) or any(type(value.get(key)) is not int or value[key] < 0 for key in fields):
        raise ValueError("invalid storage status")
    return {"status": "ok", "value": value}


async def host_storage_status(port):
    try:
        response = await gateway_call(port, "runtime?storage=1")
    except urllib.error.HTTPError as error:
        if error.code == 429:
            body = error.read(65537)
            if len(body) <= 65536:
                detail = json.loads(body)
                if isinstance(detail, dict) and detail.get("code") == "busy":
                    return {"status": "busy", "http_status": error.code, "error": detail}
        raise
    value = response.get("storage_status")
    if value is None:
        return {"status": "unavailable"}
    return checked_storage_status(value)


async def probe_storage_status(client):
    try:
        value = await client.call("storage_status")
    except ProbeError as error:
        if isinstance(error.detail, dict) and error.detail.get("code") == "busy":
            return {"status": "busy", "error": error.detail}
        raise
    return checked_storage_status(value)


class HoldModelServer(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, port, journal):
        super().__init__(("127.0.0.1", port), HoldModelHandler)
        self.journal = journal
        self.script_sha256 = file_sha256(__file__)
        self.lock = threading.Lock()
        self.slots = threading.BoundedSemaphore(4)
        self.started = {"normal": 0, "unhealthy": 0}
        self.finished = {"normal": 0, "unhealthy": 0}
        self.failures = 0

    def event(self, kind, **fields):
        with self.lock:
            self.journal.write(json.dumps({"kind": kind, "wall_ns": time.time_ns(),
                                           "monotonic_ns": time.monotonic_ns(), **fields}) + "\n")
            self.journal.flush()


class HoldModelHandler(BaseHTTPRequestHandler):
    def log_message(self, _format, *_args):
        pass

    def send_json(self, status, value):
        data = json.dumps(value).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
        self.wfile.flush()

    def do_GET(self):
        if self.path != "/status":
            self.send_error(404)
            return
        with self.server.lock:
            status = {"signature": "fsq-resource-hold-v1", "pid": os.getpid(),
                      "script_sha256": self.server.script_sha256, "started": dict(self.server.started),
                      "finished": dict(self.server.finished), "failures": self.server.failures}
        self.send_json(200, status)

    def do_POST(self):
        if not self.server.slots.acquire(blocking=False):
            self.send_error(503)
            return
        marker = "unknown"
        try:
            self.connection.settimeout(2)
            length = int(self.headers.get("Content-Length", "-1"))
            if length < 0 or length > 256 * 1024 or self.headers.get("Content-Encoding", "identity") != "identity":
                raise ValueError("invalid model request length or encoding")
            body = json.loads(self.rfile.read(length))
            marker = body["messages"][-1]["content"]
            parts = marker.split(":") if isinstance(marker, str) else []
            if len(parts) != 3 or parts[0] != "__resource_sse_hold__" or parts[1] not in self.server.started or not parts[2].isdigit():
                raise ValueError("model stub received an unexpected prompt")
            instance = parts[1]
            with self.server.lock:
                self.server.started[instance] += 1
            self.server.event("model_started", marker=marker)
            time.sleep(25)
            self.send_json(200, {"content": "slow-sse-complete", "finish_reason": "stop"})
            with self.server.lock:
                self.server.finished[instance] += 1
            self.server.event("model_finished", marker=marker)
        except Exception as error:
            with self.server.lock:
                self.server.failures += 1
            self.server.event("model_error", marker=marker, error=str(error))
            try:
                self.send_error(400)
            except OSError:
                pass
        finally:
            self.server.slots.release()


def run_model_stub(port, output):
    root = new_output(output)
    with EvidenceJournal(root, normal_limit=960 * 1024, reserve=64 * 1024,
                         filename="model-events.jsonl.gz") as journal:
        with HoldModelServer(port, journal) as server:
            server.event("model_ready", pid=os.getpid(), port=server.server_port,
                         script_sha256=server.script_sha256)
            print(json.dumps({"ready": True, "pid": os.getpid(), "port": server.server_port}), flush=True)
            server.serve_forever(poll_interval=.25)


def cgroup_snapshot(pid):
    """Read the actual process cgroups and their effective ancestor limits."""
    proc = Path("/proc") / str(pid)
    try:
        groups = (proc / "cgroup").read_text().splitlines()
        mounts = (proc / "mountinfo").read_text().splitlines()
    except OSError as error:
        return {"available": False, "error": str(error)}
    result = {"available": True, "groups": groups, "mounts": []}
    memberships = {}
    for line in groups:
        _, controllers, path = line.split(":", 2)
        for controller in controllers.split(","):
            memberships[controller] = path
    for line in mounts:
        left, sep, right = line.partition(" - ")
        if not sep:
            continue
        before, after = left.split(), right.split()
        if len(before) < 5 or len(after) < 3 or after[0] not in ("cgroup", "cgroup2"):
            continue
        options = set(after[2].split(","))
        controller = "" if after[0] == "cgroup2" else next((key for key in memberships if key in options), None)
        if controller is None or controller not in memberships:
            continue
        mount_path = before[4].replace("\\040", " ")
        mount = proc / "root" / mount_path.lstrip("/")
        root = before[3].replace("\\040", " ").rstrip("/")
        membership = memberships[controller]
        if root and membership != root and not membership.startswith(root + "/"):
            continue
        suffix = membership[len(root):].lstrip("/") if root else membership.lstrip("/")
        current = mount / suffix
        fields = ("cpu.max", "memory.max", "memory.swap.max", "memory.current", "memory.peak", "memory.events",
                  "pids.max", "pids.current", "cpuset.cpus.effective") if after[0] == "cgroup2" else (
                  "cpu.cfs_quota_us", "cpu.cfs_period_us", "memory.limit_in_bytes", "memory.usage_in_bytes",
                  "memory.memsw.limit_in_bytes", "memory.max_usage_in_bytes", "memory.failcnt",
                  "pids.max", "pids.current", "cpuset.cpus")
        ancestors = []
        while current == mount or mount in current.parents:
            values = {}
            for field in fields:
                try:
                    values[field] = (current / field).read_text().strip()
                except OSError:
                    pass
            ancestors.append({"path": str(current), "values": values})
            if current == mount:
                break
            current = current.parent
        result["mounts"].append({"version": after[0], "controller": controller, "ancestors": ancestors})
    if not result["mounts"]:
        result["available"] = False
        result["error"] = "no readable cgroup membership and mount"
    return result


def cgroup_memberships(snapshot):
    found = {}
    for line in snapshot["groups"]:
        _, controllers, path = line.split(":", 2)
        for controller in controllers.split(","):
            found[controller] = path
    return found


def check_isolation(agent, control, profile):
    if not agent.get("available") or not control.get("available"):
        raise ValueError("agent or control cgroup information is unavailable")
    agent_groups, control_groups = cgroup_memberships(agent), cgroup_memberships(control)
    for kind in ("cpu", "memory"):
        agent_path = agent_groups.get(kind, agent_groups.get(""))
        control_path = control_groups.get(kind, control_groups.get(""))
        if not agent_path or not control_path or agent_path == control_path:
            raise ValueError(f"{kind} control and agent cgroups are not separate")
    memory_limits = []
    cpu_limits = []
    cpu_quotas = []
    pid_limits = []
    swap_limits = []
    memsw_limits = []
    for mount in agent["mounts"]:
        for ancestor in mount["ancestors"]:
            values = ancestor["values"]
            cpu = {name: values[name] for name in ("cpu.max", "cpu.cfs_quota_us", "cpu.cfs_period_us",
                                                    "cpuset.cpus.effective", "cpuset.cpus") if name in values}
            if cpu:
                cpu_limits.append(cpu)
            if "cpu.max" in values:
                quota, period = values["cpu.max"].split()
                if quota != "max":
                    cpu_quotas.append(int(quota) / int(period))
            if "cpu.cfs_quota_us" in values and "cpu.cfs_period_us" in values:
                quota = int(values["cpu.cfs_quota_us"])
                if quota > 0:
                    cpu_quotas.append(quota / int(values["cpu.cfs_period_us"]))
            for name, target in (("pids.max", pid_limits), ("memory.swap.max", swap_limits),
                                 ("memory.memsw.limit_in_bytes", memsw_limits)):
                value = values.get(name)
                if value is not None and value != "max":
                    target.append(int(value))
            for name in ("memory.max", "memory.limit_in_bytes"):
                value = values.get(name)
                if value is not None and value != "max":
                    memory_limits.append(int(value))
    expected = {"full": 256 * 1024 * 1024, "restricted": 128 * 1024 * 1024}[profile]
    if not memory_limits or min(memory_limits) != expected:
        raise ValueError(f"effective agent memory limit is not {expected} bytes")
    if not cpu_limits:
        raise ValueError("effective agent CPU limits are unavailable")
    if not cpu_quotas or min(cpu_quotas) != 1:
        raise ValueError("effective agent CPU quota is not one CPU")
    if not pid_limits or min(pid_limits) != 64:
        raise ValueError("effective agent process limit is not 64")
    if not ((swap_limits and min(swap_limits) == 0)
            or (memsw_limits and min(memsw_limits) == min(memory_limits))):
        raise ValueError("effective agent swap limit is not zero or is unavailable")
    control_limits = []
    for mount in control["mounts"]:
        for ancestor in mount["ancestors"]:
            values = ancestor["values"]
            limits = {name: values[name] for name in ("cpu.max", "cpu.cfs_quota_us", "cpu.cfs_period_us",
                      "cpuset.cpus.effective", "cpuset.cpus", "memory.max", "memory.limit_in_bytes") if name in values}
            if limits:
                control_limits.append(limits)
    if not control_limits or not any("cpu.max" in item or "cpu.cfs_quota_us" in item for item in control_limits) \
            or not any("memory.max" in item or "memory.limit_in_bytes" in item for item in control_limits):
        raise ValueError("effective control CPU or memory limits are unavailable")
    return {"separate": True, "effective_agent_memory_bytes": min(memory_limits),
            "effective_agent_cpus": min(cpu_quotas), "effective_agent_pids": min(pid_limits),
            "agent_swap_bytes": 0, "cpu_limits": cpu_limits, "control_limits": control_limits}


class ProbeClient:
    def __init__(self, process, journal, stderr, root):
        self.process = process
        self.journal = journal
        self.stderr = stderr
        self.root = Path(root)
        self.pending = {}
        self.pending_meta = {}
        self.output_error = None
        self.probe_pid = None
        self.pidfd = None
        self.binary_sha256 = None
        self.agent_container_id = None
        self.next_id = 1
        self.slots = asyncio.Semaphore(128)
        self.control_slots = asyncio.Semaphore(16)
        self.write_lock = asyncio.Lock()
        self.ready = asyncio.get_running_loop().create_future()
        self.reader = asyncio.create_task(self._read())
        self.stderr_reader = asyncio.create_task(self._read_stderr())

    @classmethod
    async def launch(cls, binary, root, journal, launcher=(), resume=False, sequence=0,
                     binary_sha256=None, agent_container_id=None, stderr_dir=None):
        stderr_name = f"probe-stderr-{sequence:04d}.log"
        stderr = ((stderr_dir or root.parent) / stderr_name).open("xb")
        try:
            process = await asyncio.create_subprocess_exec(
                *launcher, str(binary), *(["--resume"] if resume else []), str(root), stdin=asyncio.subprocess.PIPE,
                stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE, limit=512 * 1024)
            client = cls(process, journal, stderr, root)
            await asyncio.wait_for(client.ready, timeout=30)
            client.bind_identity(binary, binary_sha256, agent_container_id)
            return client
        except BaseException:
            if "process" in locals() and process.returncode is None:
                process.kill()
                await process.wait()
            if "client" in locals():
                await asyncio.gather(client.reader, client.stderr_reader, return_exceptions=True)
            stderr.close()
            raise

    def bind_identity(self, binary, binary_sha256, agent_container_id):
        ready = self.ready.result()
        pid = ready.get("pid")
        if type(pid) is not int or pid <= 0:
            raise ValueError("probe did not report its real process ID")
        expected = binary_sha256 or file_sha256(binary)
        if sys.platform.startswith("linux"):
            if not hasattr(os, "pidfd_open") and pid != self.process.pid:
                raise ValueError("a remote probe requires Linux pidfd support")
            fd = os.pidfd_open(pid, 0) if hasattr(os, "pidfd_open") else None
            try:
                if file_sha256(Path(f"/proc/{pid}/exe")) != expected:
                    raise ValueError("ready PID executable does not match the frozen probe")
                state = ready.get("restart_state")
                last = state.get("last_process") if state else None
                if last and (last["pid"] != pid or last["start_ticks"] != process_start_ticks(pid)
                             or last["pid_namespace"] != os.readlink(f"/proc/{pid}/ns/pid")):
                    raise ValueError("ready PID does not match Rust restart registration")
                if pid != self.process.pid and not agent_container_id:
                    raise ValueError("a Docker launcher requires its full container ID")
                if agent_container_id:
                    if len(agent_container_id) != 64 or any(c not in "0123456789abcdef" for c in agent_container_id):
                        raise ValueError("agent container ID must be a full lowercase Docker ID")
                    if agent_container_id not in Path(f"/proc/{pid}/cgroup").read_text():
                        raise ValueError("ready PID is not in the declared Docker container")
                    if os.readlink("/proc/self/ns/pid") != os.readlink(f"/proc/{pid}/ns/pid"):
                        raise ValueError("controller and agent must share the host PID namespace")
                    inspected = subprocess.run(["docker", "--host", "unix:///var/run/docker.sock", "inspect",
                                                "--format", "{{.Id}} {{.State.Running}}", agent_container_id],
                                               check=True, capture_output=True, text=True, timeout=5)
                    if inspected.stdout.strip() != f"{agent_container_id} true":
                        raise ValueError("declared agent container is not running")
            except BaseException:
                if fd is not None:
                    os.close(fd)
                raise
            self.pidfd = fd
        elif pid != self.process.pid:
            raise ValueError("launcher PID is not the ready probe PID")
        self.probe_pid = pid
        self.binary_sha256 = expected
        self.agent_container_id = agent_container_id

    def kill_process(self):
        if self.pidfd is not None:
            signal.pidfd_send_signal(self.pidfd, signal.SIGKILL)
        elif self.probe_pid in (None, self.process.pid):
            self.process.kill()
        else:
            raise RuntimeError("cannot safely kill an unverified remote probe")

    def close_pidfd(self):
        if self.pidfd is not None:
            os.close(self.pidfd)
            self.pidfd = None

    async def _read_stderr(self):
        try:
            while chunk := await self.process.stderr.read(8192):
                self.journal.write_external(self.stderr, chunk)
        except Exception as error:
            self.output_error = error
            if not self.ready.done():
                self.ready.set_exception(error)
            for future in self.pending.values():
                if not future.done():
                    future.set_exception(error)
            if self.process.returncode is None:
                self.kill_process()

    async def _read(self):
        try:
            while line := await self.process.stdout.readline():
                message = json.loads(line)
                key = message.get("id")
                operation, identity, sent_ns = self.pending_meta.get(key, ("ready", None, time.monotonic_ns()))
                self.journal.reply(message, operation, identity, max(0, time.monotonic_ns() - sent_ns))
                if key == 0 and not self.ready.done():
                    if message.get("ok") and message.get("result", {}).get("ready"):
                        self.ready.set_result(message["result"])
                    else:
                        self.ready.set_exception(ProbeError(message))
                elif future := self.pending.get(key):
                    if not future.done():
                        if message.get("ok"):
                            future.set_result(message["result"])
                        else:
                            future.set_exception(ProbeError(message.get("error")))
                else:
                    raise RuntimeError(f"unexpected probe response id {key}")
            raise RuntimeError("probe closed stdout")
        except Exception as error:
            if not self.ready.done():
                self.ready.set_exception(error)
            for future in self.pending.values():
                if not future.done():
                    future.set_exception(error)

    async def call(self, op, timeout=40, _on_dispatch=None, **fields):
        if self.output_error is not None:
            raise self.output_error
        gate = self.slots if op in ("start", "voice_submit") else self.control_slots
        async with gate:
            key = self.next_id
            self.next_id += 1
            future = asyncio.get_running_loop().create_future()
            self.pending[key] = future
            self.pending_meta[key] = (op, fields.get("run_id"), time.monotonic_ns())
            packet = json.dumps({"id": key, "op": op, **fields}, ensure_ascii=False).encode() + b"\n"
            if len(packet) > 300 * 1024:
                self.pending.pop(key)
                self.pending_meta.pop(key)
                raise ValueError("probe request exceeds line limit")
            try:
                async with self.write_lock:
                    self.process.stdin.write(packet)
                    if _on_dispatch is not None:
                        _on_dispatch(time.monotonic())
                    await self.process.stdin.drain()
                return await asyncio.wait_for(future, timeout)
            finally:
                self.pending.pop(key, None)
                self.pending_meta.pop(key, None)

    async def close(self):
        try:
            if self.process.returncode is None:
                await self.call("shutdown", timeout=20)
                self.process.stdin.close()
                await asyncio.wait_for(self.process.wait(), timeout=20)
        finally:
            if self.process.returncode is None:
                self.kill_process()
                await self.process.wait()
            await self.reader
            await self.stderr_reader
            self.stderr.close()
            self.close_pidfd()
        if self.output_error is not None:
            raise self.output_error
        if self.process.returncode != 0:
            raise RuntimeError(f"probe exited {self.process.returncode}")

    async def kill_for_test(self):
        if self.process.returncode is not None:
            raise RuntimeError(f"probe exited before injected kill: {self.process.returncode}")
        self.kill_process()
        await asyncio.wait_for(self.process.wait(), timeout=10)
        if self.pidfd is not None and not select.select([self.pidfd], [], [], 0)[0]:
            raise RuntimeError("the signalled probe has not exited")
        self.process.stdin.close()
        await self.reader
        await self.stderr_reader
        self.stderr.close()
        self.close_pidfd()
        if self.output_error is not None:
            raise self.output_error
        return self.process.returncode


async def wait_snapshot(client, run_id, deadline):
    while time.monotonic() < deadline:
        snapshot = await client.call("snapshot", run_id=run_id)
        if snapshot["state"] in ("completed_pending_ack", "completed", "cancelled", "failed"):
            return snapshot
        await asyncio.sleep(0.05)
    raise TimeoutError(f"run {run_id} did not reach a terminal state")


async def one_request(client, request_id, scheduled, deadline_seconds=None, ledger=None):
    sent = time.monotonic()
    dispatched = []
    def on_dispatch(when):
        dispatched.append(when)
        if ledger is not None:
            ledger.dispatch(request_id, when)
            ledger.sent(request_id, when)
    try:
        fields = {"request_id": request_id, "message": "resource test"}
        if ledger is not None:
            fields["_on_dispatch"] = on_dispatch
        accepted = await client.call("start", **fields)
    except ProbeError as error:
        if ledger is not None and dispatched:
            ledger.admission(request_id, "rejected")
        if isinstance(error.detail, dict) and error.detail.get("code") == "busy":
            sent = dispatched[0] if dispatched else sent
            return {"request_id": request_id, "accepted": False, "rejection": error.detail,
                    "scheduled": scheduled, "sent": sent,
                    "schedule_lag_seconds": sent - scheduled,
                    "rejection_seconds": time.monotonic() - sent}
        raise
    except BaseException as error:
        if ledger is not None and dispatched:
            ledger.admission(request_id, "unknown", client_timeout=isinstance(error, TimeoutError))
        raise
    sent = dispatched[0] if dispatched else sent
    if (accepted["request_id"] != request_id or accepted["replay"]
            or (ledger is not None and accepted.get("snapshot_fingerprint") != ledger.fingerprint)):
        if ledger is not None:
            ledger.admission(request_id, "unknown")
        raise AssertionError(f"invalid first acceptance: {accepted}")
    accepted_at = time.monotonic()
    run_id = accepted["run_id"]
    if ledger is not None:
        ledger.admission(request_id, "accepted", run_id)
    try:
        if deadline_seconds is None:
            raise ValueError("actual runtime request deadline is unavailable")
        snapshot = await wait_snapshot(client, run_id, sent + deadline_seconds)
        terminal = time.monotonic()
        if (snapshot["request_id"] != request_id or snapshot["run_id"] != run_id
                or (ledger is not None and snapshot.get("snapshot_fingerprint") != ledger.fingerprint)):
            if ledger is not None:
                ledger.terminal(request_id, "unknown", terminal)
            raise AssertionError(f"snapshot identity mismatch: {snapshot}")
        if snapshot["state"] != "completed_pending_ack" or snapshot["messages"][-1]["content"] != "probe-ok":
            if ledger is not None:
                state = snapshot["state"] if snapshot["state"] in ("failed", "cancelled") else "failed"
                ledger.terminal(request_id, state, terminal)
            raise AssertionError(f"unexpected terminal result: {snapshot}")
        if ledger is not None:
            ledger.terminal(request_id, "completed", terminal)
        ack = await client.call("ack", run_id=run_id)
        if not isinstance(ack, dict) or ack.get("acknowledged") is not True:
            raise AssertionError(f"probe did not acknowledge the run: {ack}")
        acknowledged = time.monotonic()
        replay = await client.call("start", request_id=request_id, message="resource test")
        replayed = time.monotonic()
        if (replay["run_id"] != run_id or not replay["replay"]
                or (ledger is not None and replay.get("snapshot_fingerprint") != ledger.fingerprint)):
            raise AssertionError(f"replay did not preserve the run: {replay}")
    except BaseException as error:
        if (ledger is not None and ledger.requests[request_id]["terminal"] is None
                and not isinstance(error, asyncio.CancelledError)):
            ledger.terminal(request_id, "unknown", time.monotonic(), isinstance(error, TimeoutError))
        raise
    return {"request_id": request_id, "run_id": run_id, "trace_id": accepted["trace_id"],
            "snapshot_fingerprint": accepted.get("snapshot_fingerprint"),
            "accepted": True, "scheduled": scheduled, "sent": sent, "terminal": terminal,
            "terminal_content": snapshot["messages"][-1]["content"], "replay_run_id": replay["run_id"],
            "ack_confirmed": True, "replay_confirmed": replay["replay"],
            "acknowledged": acknowledged, "replayed": replayed,
            "latency_seconds": terminal - sent, "schedule_lag_seconds": sent - scheduled,
            "submit_seconds": accepted_at - sent, "terminal_wait_seconds": terminal - accepted_at,
            "ack_seconds": acknowledged - terminal, "replay_seconds": replayed - acknowledged}


async def open_loop(client, count, interval, record, deadline_seconds=None):
    if count <= 0 or interval <= 0:
        raise ValueError("count and interval must be positive")
    origin = time.monotonic()
    fingerprint = client.ready.result()["fingerprint"] if client is not None else None
    ledger = ArrivalLedger("load-", count, origin, interval, record, fingerprint=fingerprint)
    active = set()
    results = []
    first_error = []

    async def attempt(index, due):
        try:
            result = await one_request(client, f"load-{index:08d}", due, deadline_seconds, ledger)
            results.append(result)
            record({"kind": "request", **result})
        except Exception as error:
            if not first_error:
                first_error.append(error)
                record({"kind": "first_error", "request_id": f"load-{index:08d}", "error": str(error)})

    try:
        for index in range(count):
            if first_error:
                break
            due = origin + index * interval
            await asyncio.sleep(max(0, due - time.monotonic()))
            if first_error:
                break
            if len(active) >= 128:
                first_error.append(RuntimeError("load generator reached its own 128-request limit"))
                record({"kind": "first_error", "error": str(first_error[0])})
                break
            task = asyncio.create_task(attempt(index, due))
            active.add(task)
            task.add_done_callback(active.discard)
        if not first_error:
            await asyncio.sleep(max(0, origin + count * interval - time.monotonic()))
        if active:
            await asyncio.gather(*active)
    except BaseException:
        for task in active:
            task.cancel()
        await asyncio.gather(*active, return_exceptions=True)
        record({"kind": "arrival_counts", **ledger.counts()})
        raise
    record({"kind": "arrival_counts", **ledger.counts()})
    if first_error:
        raise first_error[0]
    return results, time.monotonic() - origin, ledger


def check_sample_clock(previous, current):
    if previous is not None:
        monotonic, wall = current
        previous_monotonic, previous_wall = previous
        wall_delta = (wall - previous_wall) / 1_000_000_000
        if abs(wall_delta - (monotonic - previous_monotonic)) >= 10:
            raise AssertionError("wall and monotonic clocks differ by at least one sampling interval")


async def sample_resources(get_client, gate, data_root, control_pid, profile, isolation, stop, record,
                           fs_nonce=None, storage_observations=None):
    samples = 0
    due = time.monotonic()
    previous_clock = None
    while not stop.is_set():
        async with gate:
            started = time.monotonic()
            wall_started = time.time_ns()
            if started - due >= 10:
                raise AssertionError("resource sampler fell at least one interval behind")
            check_sample_clock(previous_clock, (started, wall_started))
            previous_clock = (started, wall_started)
            client = get_client()
            process = process_sample(client.probe_pid)
            process["open_fds"] = len(list((Path("/proc") / str(client.probe_pid) / "fd").iterdir()))
            agent_cgroup = cgroup_snapshot(client.probe_pid)
            control_cgroup = cgroup_snapshot(control_pid)
            if check_isolation(agent_cgroup, control_cgroup, profile) != isolation:
                raise AssertionError("effective CPU or memory isolation changed during the run")
            try:
                files = db_sample(data_root)
            except FileNotFoundError:
                files = db_sample(data_root)
            admission = await client.call("resources")
            filesystem = filesystem_sample(data_root, fs_nonce) if fs_nonce else None
            storage = None
            if storage_observations is not None and samples % 6 == 0:
                storage = await probe_storage_status(client)
                storage_observations[storage["status"]] += 1
        samples += 1
        record({"kind": "resource_sample", "monotonic": started, "sample_wall_ns": wall_started, "process": process,
                "admission": admission, "database_files": files, "agent_cgroup": agent_cgroup,
                "control_cgroup": control_cgroup, "filesystem": filesystem, "storage_status": storage,
                "sample_seconds": time.monotonic() - started})
        due += 10
        try:
            await asyncio.wait_for(stop.wait(), timeout=max(.001, due - time.monotonic()))
        except TimeoutError:
            pass
    return samples


async def measured_load(client, data_root, control_pid, profile, isolation, record, fs_nonce=None,
                        deadline_seconds=None):
    stop = asyncio.Event()
    gate = asyncio.Lock()
    storage_observations = {"ok": 0, "busy": 0}
    sampler = asyncio.create_task(sample_resources(lambda: client, gate, data_root, control_pid, profile, isolation,
                                                   stop, record, fs_nonce, storage_observations))
    workload = asyncio.create_task(open_loop(client, 600, 1.0, record, deadline_seconds))
    done, _ = await asyncio.wait((sampler, workload), return_when=asyncio.FIRST_COMPLETED)
    if sampler in done:
        try:
            sampler.result()
            raise RuntimeError("resource sampler stopped before the workload")
        except Exception as error:
            record({"kind": "first_error", "error": str(error)})
            workload.cancel()
            await asyncio.gather(workload, return_exceptions=True)
            raise
    failure = None
    try:
        results, elapsed, ledger = workload.result()
    except BaseException as error:
        failure = error
        record({"kind": "first_error", "error": str(error)})
    stop.set()
    try:
        samples = await sampler
    except Exception as error:
        if failure is None:
            failure = error
            record({"kind": "first_error", "error": str(error)})
    if failure is not None:
        raise failure
    if samples < 60:
        raise AssertionError(f"only {samples} resource samples were recorded")
    if not storage_observations["ok"]:
        raise AssertionError(f"no actual probe storage status was read: {storage_observations}")
    rows = db_rows(data_root)
    if (not rows or any("error" in value for value in rows.values())
            or not any("runtime_requests" in value for value in rows.values())
            or not any("memories" in value for value in rows.values())):
        raise AssertionError(f"database row sampling failed: {rows}")
    return results, elapsed, samples, rows, storage_observations, ledger


def summarize(results, planned, interval, elapsed, ledger, deadline_seconds=None):
    if planned <= 0 or interval <= 0:
        raise ValueError("planned requests and interval must be positive")
    counts = ledger.counts()
    identities = [item["request_id"] for item in results]
    if len(identities) != len(set(identities)) or any(identity not in ledger.requests for identity in identities):
        raise ValueError("request results contain duplicate or unplanned identities")
    accepted = [item for item in results if item["accepted"]]
    runs = [item["run_id"] for item in accepted]
    if len(runs) != len(set(runs)):
        raise ValueError("accepted requests contain duplicate run identities")
    if any(ledger.requests[item["request_id"]]["admission"] != ("accepted" if item["accepted"] else "rejected")
           for item in results):
        raise ValueError("request result contradicts recorded admission")
    latencies = [item["latency_seconds"] for item in accepted]
    completed = len(accepted)
    stages = {}
    for field in ("submit_seconds", "terminal_wait_seconds", "ack_seconds", "replay_seconds"):
        values = [item[field] for item in accepted]
        stages[field] = {"count": len(values), "p50": nearest_rank(values, .50),
                         "p95": nearest_rank(values, .95), "p99": nearest_rank(values, .99),
                         "max": max(values, default=None)}
    deadline = {"source": "unavailable", "seconds": None, "completed": None, "planned": planned, "ratio": None}
    if deadline_seconds is not None:
        if not math.isfinite(deadline_seconds) or deadline_seconds <= 0:
            raise ValueError("actual runtime request deadline is invalid")
        within = sum(entry["terminal"] == "completed"
                     and entry["terminal_at"] - entry["scheduled"] <= deadline_seconds
                     for entry in ledger.requests.values())
        deadline = {"source": "runtime.resource_limits.run.max_duration_ms", "seconds": deadline_seconds,
                    "completed": within, "planned": planned, "ratio": within / planned}
    return {"planned": planned, "sent": counts["sent"], "missed": counts["missed"],
            "accepted": completed, "rejected": counts["rejected"], "completed": completed,
            "acknowledged": completed, "replayed": completed, "interval_seconds": interval,
            "elapsed_seconds": elapsed, "p50_seconds": nearest_rank(latencies, .50),
            "p95_seconds": nearest_rank(latencies, .95), "p99_seconds": nearest_rank(latencies, .99),
            "max_seconds": max(latencies, default=None),
            "max_schedule_lag_seconds": max((item["schedule_lag_seconds"] for item in results), default=None),
            "stages": stages, "arrival_counts": counts, "deadline_completion": deadline,
            "passed": (counts["planned"] == planned and counts["missed"] == 0
                       and counts["sent"] == len(results) == planned and counts["accepted"] == completed
                       and counts["completed"] == completed and counts["rejected"] == planned - completed
                       and not any(counts[key] for key in ("delivery_unknown", "admission_unknown", "failed", "cancelled",
                                                          "terminal_unknown", "in_flight"))
                       and completed >= math.ceil(planned * .95))}


def read_comparison_run(path, http):
    with path.open("rb") as summary_file:
        summary_bytes = summary_file.read(1024 * 1024 + 1)
    if len(summary_bytes) > 1024 * 1024:
        raise ValueError("comparison summary is oversized")
    run = json.loads(summary_bytes)
    trace = path.with_name("events.jsonl.gz")
    if not trace.is_file():
        raise ValueError("comparison trace is missing")
    class HashedReader:
        def __init__(self, source):
            self.source = source
            self.digest = hashlib.sha256()
            self.bytes_read = 0
        def read(self, size=-1):
            data = self.source.read(65536 if size < 0 else min(size, 65536))
            self.bytes_read += len(data)
            if self.bytes_read > 16 * 1024 * 1024:
                raise ValueError("comparison trace is oversized")
            self.digest.update(data)
            return data
    ledger = None
    results = []
    recorded_counts = None
    counts_at = None
    runtime_observed = False
    with trace.open("rb") as raw:
        hashed = HashedReader(raw)
        source = gzip.GzipFile(fileobj=hashed, mode="rb")
        while line := source.readline(1024 * 1024 + 1):
            if len(line) > 1024 * 1024 or not line.endswith(b"\n"):
                raise ValueError("comparison trace contains an oversized or incomplete event")
            event = json.loads(line)
            kind = event.get("kind")
            if http and kind == "http_load_started":
                if (runtime_observed or event.get("snapshot_fingerprint") != run.get("snapshot_fingerprint")
                        or event.get("resource_limits") != run.get("resource_limits")):
                    raise ValueError("comparison trace has different observed runtime limits")
                runtime_observed = True
            elif not http and kind == "probe_reply":
                message = event.get("message") or {}
                ready = message.get("result") or {}
                if message.get("id") == 0:
                    if (runtime_observed or not message.get("ok") or ready.get("ready") is not True
                            or ready.get("fingerprint") != run.get("snapshot_fingerprint")
                            or ready.get("resource_limits") != run.get("resource_limits")):
                        raise ValueError("comparison trace has different observed probe limits")
                    runtime_observed = True
            if kind == "arrival_plan":
                if ledger is not None or run.get("planned") != 600 or run.get("interval_seconds") != 1.0:
                    raise ValueError("comparison trace has an invalid arrival plan")
                if (not isinstance(run.get("snapshot_fingerprint"), str) or not run["snapshot_fingerprint"]
                        or event.get("snapshot_fingerprint") != run["snapshot_fingerprint"]):
                    raise ValueError("comparison trace has a different runtime snapshot")
                requests = event.get("requests")
                if not isinstance(requests, list) or len(requests) != 600:
                    raise ValueError("comparison trace lacks 600 planned request identities")
                origin = requests[0].get("scheduled")
                if type(origin) not in (int, float) or not math.isfinite(origin):
                    raise ValueError("comparison trace has an invalid start time")
                ledger = ArrivalLedger("soak-normal-" if http else "load-", 600, origin, 1.0,
                                       lambda _event: None, width=4 if http else 8)
                expected = [{"request_id": key, "scheduled": value["scheduled"]}
                            for key, value in ledger.requests.items()]
                if requests != expected:
                    raise ValueError("comparison trace has duplicate, missing, or rescheduled identities")
            elif kind in ("arrival_dispatch", "arrival_sent", "arrival_delivery_unknown",
                          "arrival_admission", "arrival_terminal", "arrival_counts"):
                if ledger is None or recorded_counts is not None:
                    raise ValueError("comparison trace has out-of-order arrival evidence")
                if kind == "arrival_counts":
                    recorded_counts = {key: event.get(key) for key in ledger.counts()}
                    counts_at = event.get("monotonic_ns")
                else:
                    identity = event.get("request_id")
                    if identity not in ledger.requests:
                        raise ValueError("comparison trace contains an unplanned identity")
                    if kind == "arrival_dispatch":
                        ledger.dispatch(identity, event["dispatch_at"])
                    elif kind == "arrival_sent":
                        ledger.sent(identity, event["sent"])
                    elif kind == "arrival_delivery_unknown":
                        ledger.delivery_unknown(identity, event.get("client_timeout", False))
                    elif kind == "arrival_admission":
                        ledger.admission(identity, event["admission"], event.get("run_id"),
                                         event.get("client_timeout", False))
                    else:
                        if ledger.requests[identity].get("run_id") != event.get("run_id"):
                            raise ValueError("comparison trace changed the accepted run identity")
                        ledger.terminal(identity, event["terminal"], event["terminal_at"],
                                        event.get("client_timeout", False))
            elif kind == ("soak_request" if http else "request"):
                if ledger is None or recorded_counts is not None:
                    raise ValueError("comparison trace has an out-of-order result")
                entry = ledger.requests.get(event.get("request_id"))
                if (entry is None or (event.get("accepted") is True and entry["terminal"] != "completed")
                        or (event.get("accepted") is False and entry["admission"] != "rejected")
                        or type(event.get("accepted")) is not bool):
                    raise ValueError("comparison result precedes its observed terminal state")
                results.append(event)
        source.close()
    if hashed.digest.hexdigest() != run.get("trace_sha256"):
        raise ValueError("comparison trace does not match its SHA-256")
    if not runtime_observed:
        raise ValueError("comparison trace lacks the observed runtime snapshot and limits")
    if ledger is None or recorded_counts != ledger.counts() or recorded_counts != run.get("arrival_counts"):
        raise ValueError("comparison trace and summary have different arrival counts")
    elapsed = run.get("elapsed_seconds")
    observed = counts_at / 1_000_000_000 - origin if type(counts_at) is int else None
    if (type(elapsed) not in (int, float) or not math.isfinite(elapsed) or observed is None
            or observed < 600 or elapsed < observed):
        raise ValueError("comparison trace does not contain a full 600-second workload")
    for item in results:
        entry = ledger.requests.get(item.get("request_id"))
        if (entry is None or item.get("scheduled") != entry["scheduled"]
                or item.get("sent") != entry.get("sent_at")
                or (item.get("accepted") and (item.get("run_id") != entry.get("run_id")
                    or item.get("terminal") != entry.get("terminal_at")
                    or item.get("latency_seconds") != entry["terminal_at"] - entry["sent_at"]))):
            raise ValueError("comparison request result does not match its trace")
        if item["accepted"]:
            if (item.get("snapshot_fingerprint") != run["snapshot_fingerprint"]
                    or item.get("ack_confirmed") is not True or item.get("replay_confirmed") is not True
                    or item.get("replay_run_id") != item["run_id"]):
                raise ValueError("comparison request lacks its ACK or replay identity")
            if http:
                verify_health(item["terminal_content"], False)
            elif item.get("terminal_content") != "probe-ok":
                raise ValueError("comparison request has an incorrect terminal result")
            if (not math.isclose(item["submit_seconds"] + item["terminal_wait_seconds"],
                                 item["latency_seconds"], abs_tol=1e-7)
                    or not math.isclose(item["acknowledged"] - item["terminal"],
                                        item["ack_seconds"], abs_tol=1e-7)
                    or not math.isclose(item["replayed"] - item["acknowledged"],
                                        item["replay_seconds"], abs_tol=1e-7)):
                raise ValueError("comparison stage timings disagree with the request trace")
    limits = run.get("resource_limits")
    deadline = runtime_deadline_seconds(limits)
    if not http and deadline is None:
        raise ValueError("probe comparison lacks the actual runtime deadline")
    if http and run.get("role") == "candidate" and deadline is None:
        raise ValueError("candidate comparison lacks the actual runtime deadline")
    computed = summarize(results, 600, 1.0, run["elapsed_seconds"], ledger, deadline)
    for key in ("planned", "sent", "missed", "accepted", "rejected", "completed", "acknowledged", "replayed",
                "p50_seconds", "p95_seconds", "p99_seconds", "max_seconds", "max_schedule_lag_seconds",
                "stages", "arrival_counts", "deadline_completion", "passed"):
        if run.get(key) != computed[key]:
            raise ValueError(f"comparison summary disagrees with its trace: {key}")
    if not computed["passed"]:
        raise ValueError("comparison trace did not pass request accounting")
    return run


def compare_pairs(baseline, candidate):
    if len(baseline) != 3 or len(candidate) != 3:
        raise ValueError("exactly three baseline and three candidate results are required")
    pairs = []
    for old, new in zip(baseline, candidate):
        if any(not run.get("passed") or run.get("status") != "passed" for run in (old, new)):
            raise ValueError("each run must pass its own correctness and admission requirements")
        for run in (old, new):
            if run.get("control_fake") is not True:
                raise ValueError("pair lacks a verified fake control daemon")
            if run.get("configuration") != PROBE_CONFIGURATION:
                raise ValueError("pair does not use the declared pressure configuration")
            accepted = run.get("accepted")
            if (type(accepted) is not int or accepted < 570 or accepted > 600 or run.get("sent") != 600
                    or run.get("rejected") != 600 - accepted
                    or any(run.get(field) != accepted for field in ("completed", "acknowledged", "replayed"))):
                raise ValueError("pair has an incomplete request or incorrect admission denominator")
            if run.get("initial_resources") != {"active": 0, "waiting": 0,
                                                "available_active": 8, "available_waiting": 16}:
                raise ValueError("pair lacks the observed 8/16 admission configuration")
            for field in ("binary_sha256", "manifest_sha256", "lock_sha256", "control_binary_sha256"):
                digest = run.get(field)
                if not isinstance(digest, str) or len(digest) != 64 or any(c not in "0123456789abcdef" for c in digest):
                    raise ValueError(f"missing or invalid {field}")
        if any(run.get("planned") != 600 or run.get("interval_seconds") != 1.0
               or run.get("elapsed_seconds", 0) < 600 or not run.get("isolation", {}).get("separate")
               for run in (old, new)):
            raise ValueError("pair must contain full ten-minute isolated load runs")
        for field in ("planned", "interval_seconds", "configuration", "initial_resources",
                      "profile", "isolation", "lock_sha256", "control_binary_sha256"):
            if old.get(field) != new.get(field):
                raise ValueError(f"pair differs in {field}")
        before, after = old.get("p99_seconds"), new.get("p99_seconds")
        if (not isinstance(before, (int, float)) or not math.isfinite(before) or before <= 0
                or not isinstance(after, (int, float)) or not math.isfinite(after) or after < 0):
            raise ValueError("missing or zero p99")
        old_deadline, new_deadline = old.get("deadline_completion"), new.get("deadline_completion")
        comparable = (isinstance(old_deadline, dict) and isinstance(new_deadline, dict)
                      and old_deadline.get("source") == "runtime.resource_limits.run.max_duration_ms"
                      and new_deadline.get("source") == "runtime.resource_limits.run.max_duration_ms"
                      and old_deadline.get("seconds") == new_deadline.get("seconds"))
        pairs.append({"baseline_p99": before, "candidate_p99": after,
                      "ratio": after / before, "passed": after <= before * 1.1,
                      "deadline_comparison": ({"status": "available", "baseline": old_deadline,
                                               "candidate": new_deadline} if comparable
                                              else {"status": "unavailable"})})
    relative_checks_passed = all(pair["passed"] for pair in pairs)
    return {"pairs": pairs, "relative_checks_passed": relative_checks_passed,
            "storage_execution_evidence": storage_execution_evidence(),
            "absolute_p99_target": {"status": "unavailable"},
            "status": "unverified" if relative_checks_passed else "failed", "passed": False}


def compare_http_pairs(baseline, candidate):
    if len(baseline) != 3 or len(candidate) != 3:
        raise ValueError("exactly three baseline and three candidate results are required")
    pairs = []
    for old, new in zip(baseline, candidate):
        for role, run in (("baseline", old), ("candidate", new)):
            accepted = run.get("accepted")
            if (run.get("role") != role or run.get("workload") != "http-microduck-health-600"
                    or not run.get("passed") or run.get("status") != "passed"
                    or run.get("planned") != 600 or run.get("sent") != 600
                    or run.get("interval_seconds") != 1.0 or run.get("elapsed_seconds", 0) < 600
                    or type(accepted) is not int or not 570 <= accepted <= 600
                    or run.get("rejected") != 600 - accepted
                    or any(run.get(field) != accepted for field in ("completed", "acknowledged", "replayed"))
                    or not run.get("isolation", {}).get("separate") or run.get("control_fake") is not True):
                raise ValueError(f"{role} has incomplete HTTP load evidence")
            for field in ("manifest_sha256", "lock_sha256", "script_sha256", "control_binary_sha256",
                          "config_file_sha256"):
                value = run.get(field)
                if not isinstance(value, str) or len(value) != 64 or any(c not in "0123456789abcdef" for c in value):
                    raise ValueError(f"{role} lacks {field}")
            if any(run.get("stages", {}).get(field, {}).get("count") != accepted
                   for field in ("submit_seconds", "terminal_wait_seconds", "ack_seconds", "replay_seconds")):
                raise ValueError(f"{role} has incomplete stage measurements")
            filesystem = run.get("filesystem_at_start") or {}
            if (filesystem.get("type") != "ext4" or type(filesystem.get("total_bytes")) is not int
                    or filesystem["total_bytes"] > 1024 * 1024 * 1024
                    or type(filesystem.get("available_bytes")) is not int
                    or filesystem["available_bytes"] < 128 * 1024 * 1024):
                raise ValueError(f"{role} lacks the verified actor filesystem")
            binaries = run.get("binary_sha256")
            if not isinstance(binaries, dict):
                raise ValueError(f"{role} lacks binary SHA-256 values")
            for binary in ("host", "gateway"):
                value = binaries.get(binary)
                if not isinstance(value, str) or len(value) != 64 or any(c not in "0123456789abcdef" for c in value):
                    raise ValueError(f"{role} lacks {binary} binary SHA-256")
        for field in ("profile", "isolation", "script_sha256", "control_binary_sha256", "config_file_settings"):
            if old.get(field) != new.get(field):
                raise ValueError(f"HTTP pair differs in {field}")
        if new.get("configuration") != HTTP_CONFIGURATION:
            raise ValueError("candidate lacks the actual loaded configuration")
        limits = new.get("resource_limits") or {}
        if limits.get("active_tasks") != 8 or limits.get("waiting_tasks") != 16:
            raise ValueError("candidate lacks the actual resource limits")
        validate_storage_limits(limits.get("storage"), new["filesystem_at_start"])
        if (new.get("storage_observations") or {}).get("ok", 0) < 1:
            raise ValueError("candidate lacks actual storage observations")
        maintenance = new.get("maintenance_before") or {}
        if any(type(maintenance.get(key)) is not int for key in ("attempts", "completed", "failures")):
            raise ValueError("candidate lacks actual maintenance counters")
        measurements = {
            "submit": (old["stages"]["submit_seconds"]["p99"], new["stages"]["submit_seconds"]["p99"]),
            "terminal_visible": (old["p99_seconds"], new["p99_seconds"]),
            "ack": (old["stages"]["ack_seconds"]["p99"], new["stages"]["ack_seconds"]["p99"]),
            "replay": (old["stages"]["replay_seconds"]["p99"], new["stages"]["replay_seconds"]["p99"]),
        }
        stages = {}
        for name, (before, after) in measurements.items():
            if (type(before) not in (int, float) or not math.isfinite(before) or before <= 0
                    or type(after) not in (int, float) or not math.isfinite(after) or after < 0):
                raise ValueError(f"invalid {name} p99")
            stages[name] = {"baseline_p99": before, "candidate_p99": after,
                            "ratio": after / before, "passed": after <= before * 1.1}
        old_deadline, new_deadline = old.get("deadline_completion"), new.get("deadline_completion")
        comparable = (isinstance(old_deadline, dict) and isinstance(new_deadline, dict)
                      and old_deadline.get("source") == "runtime.resource_limits.run.max_duration_ms"
                      and new_deadline.get("source") == "runtime.resource_limits.run.max_duration_ms"
                      and old_deadline.get("seconds") == new_deadline.get("seconds"))
        pairs.append({"stages": stages, "passed": all(item["passed"] for item in stages.values()),
                      "deadline_comparison": ({"status": "available", "baseline": old_deadline,
                                               "candidate": new_deadline} if comparable
                                              else {"status": "unavailable"})})
    relative_checks_passed = all(pair["passed"] for pair in pairs)
    return {"workload": "http-microduck-health-600", "pairs": pairs,
            "relative_checks_passed": relative_checks_passed, "storage_execution_evidence": storage_execution_evidence(),
            "absolute_p99_target": {"status": "unavailable"},
            "status": "unverified" if relative_checks_passed else "failed", "passed": False}


class PlaybackStub:
    """A blocked local consumer; it acknowledges only after its worker exits."""
    def __init__(self):
        self.queue = asyncio.Queue(maxsize=2)
        self.started = asyncio.Event()
        self.release = asyncio.Event()
        self.stopping = False
        self.received = []
        self.played = []
        self.worker = asyncio.create_task(self._run())

    async def _run(self):
        item = await self.queue.get()
        self.received.append({key: item[key] for key in ("turn_id", "sequence", "bytes")})
        self.started.set()
        await self.release.wait()
        if not self.stopping:
            self.played.append({key: item[key] for key in ("turn_id", "sequence", "bytes")})
        self.queue.task_done()

    async def receive(self, item):
        await self.queue.put(item)
        await asyncio.wait_for(self.started.wait(), timeout=2)

    async def stop(self):
        self.stopping = True
        while not self.queue.empty():
            self.queue.get_nowait()
            self.queue.task_done()
        self.release.set()
        await asyncio.wait_for(self.worker, timeout=2)
        return {"worker_exited": self.worker.done(), "queue_empty": self.queue.empty(),
                "received": self.received, "played": self.played}


def check_playback_queue(status, frames, byte_count, stopping):
    if (not status or status.get("turn_id") != 1 or status.get("queued_playback_frames") != frames
            or status.get("queued_playback_bytes") != byte_count or status.get("stopping") is not stopping):
        raise AssertionError(f"unexpected playback queue state: {status}")


async def reject_stale_voice(client, operation, **fields):
    try:
        await client.call(operation, **fields)
    except ProbeError:
        return
    raise AssertionError(f"old voice {operation} was accepted")


async def voice_check(client):
    before = await client.call("model_hold", held=True)
    fixture_before = (await client.call("fixture_state"))["queryable"]
    await client.call("voice_begin", turn_id=1)
    frame = {"turn_id": 1, "sequence": 0, "age_ms": 0, "lifetime_ms": 10000,
             "duration_ms": 20, "payload": "\x00" * 640}
    try:
        await client.call("voice_frame", **{**frame, "age_ms": 20, "lifetime_ms": 1})
        raise AssertionError("expired input was accepted")
    except ProbeError:
        pass
    await client.call("voice_frame", **frame)
    try:
        await client.call("voice_frame", **frame)
        raise AssertionError("duplicate frame was accepted")
    except ProbeError:
        pass
    try:
        await client.call("voice_frame", **{**frame, "sequence": 2})
        raise AssertionError("out-of-order input was accepted")
    except ProbeError:
        pass
    try:
        await client.call("voice_frame", **{**frame, "sequence": 1, "payload": "x" * (256 * 1024 + 1)})
        raise AssertionError("oversized input was accepted")
    except ProbeError:
        pass
    await client.call("voice_recognize", turn_id=1, sequence=0, age_ms=0,
                      lifetime_ms=10000, text="partial", **{"final": False})
    try:
        await client.call("voice_submit", turn_id=1, request_id="voice-partial")
        raise AssertionError("partial recognition was submitted")
    except ProbeError:
        pass
    await client.call("voice_recognize", turn_id=1, sequence=1, age_ms=0,
                      lifetime_ms=10000, text="probe-effect-queryable", **{"final": True})
    accepted = await client.call("voice_submit", turn_id=1, request_id="voice-final")
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        state = await client.call("model_state")
        if state["entered"] > before["entered"]:
            break
        await asyncio.sleep(.02)
    else:
        raise AssertionError("model hold was not reached")
    await client.call("voice_playback", **frame)
    delivered = await client.call("voice_pop_playback", turn_id=1)
    if (not delivered or delivered["turn_id"] != 1 or delivered["sequence"] != 0
            or delivered["payload"] != frame["payload"]):
        metadata = {key: value for key, value in (delivered or {}).items() if key != "payload"}
        raise AssertionError(f"playback substitute did not receive the frame: {metadata}")
    player = PlaybackStub()
    await player.receive(delivered)
    await client.call("voice_playback", **{**frame, "sequence": 1})
    await player.receive(await client.call("voice_pop_playback", turn_id=1))
    await client.call("voice_playback", **{**frame, "sequence": 2})
    queued = await client.call("voice_status")
    check_playback_queue(queued, 1, 640, False)
    stopped = await client.call("voice_interrupt", turn_id=1)
    if stopped["run_id"] != accepted["run_id"] or not stopped["playback_stop_required"]:
        raise AssertionError(f"interruption did not identify both operations: {stopped}")
    if not stopped["cancellation"] or not stopped["cancellation"]["requested"]:
        raise AssertionError(f"runtime cancellation was not requested: {stopped}")
    cleared = await client.call("voice_status")
    check_playback_queue(cleared, 0, 0, True)
    held = await client.call("model_state")
    if held["entered"] <= held["finished"]:
        raise AssertionError(f"held model work was not present after cancellation: {held}")
    await client.call("voice_begin", turn_id=2)
    await reject_stale_voice(client, "voice_recognize", turn_id=1, sequence=0, age_ms=0, lifetime_ms=10000,
                             text="late old recognition", **{"final": True})
    await reject_stale_voice(client, "voice_playback", **{**frame, "sequence": 3})
    player_ack = await player.stop()
    if not player_ack["worker_exited"] or not player_ack["queue_empty"] or player_ack["played"]:
        raise AssertionError(f"playback substitute did not actually stop: {player_ack}")
    for stage in ("synthesis", "sending", "buffer"):
        if (await client.call("voice_stop", turn_id=1, stage=stage))["complete"]:
            raise AssertionError("playback stopped before the player acknowledged")
    if not (await client.call("voice_stop", turn_id=1, stage="playback"))["complete"]:
        raise AssertionError("all playback stop acknowledgements did not complete")
    if await client.call("voice_status") is not None:
        raise AssertionError("playback remained after all stop acknowledgements")
    await client.call("model_hold", held=False)
    snapshot = await wait_snapshot(client, accepted["run_id"], time.monotonic() + 10)
    if snapshot["state"] != "cancelled":
        raise AssertionError(f"interrupted run was not cancelled: {snapshot}")
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        returned = await client.call("model_state")
        if returned["tool_responses"] > before["tool_responses"]:
            break
        await asyncio.sleep(.02)
    else:
        raise AssertionError("held model never produced its late tool response")
    resources_after_late = await client.call("resources")
    if resources_after_late["active"] or resources_after_late["waiting"]:
        raise AssertionError(f"interrupted model work did not actually stop: {resources_after_late}")
    fixture_late = (await client.call("fixture_state"))["queryable"]
    if (fixture_late["calls"] != fixture_before["calls"]
            or fixture_late["effects"] != fixture_before["effects"]
            or fixture_late["dropped_effects"] != 0):
        raise AssertionError(f"late model response reached the executor: {fixture_late}")
    second = {**frame, "turn_id": 2}
    await client.call("voice_frame", **second)
    await client.call("voice_recognize", turn_id=2, sequence=0, age_ms=0,
                      lifetime_ms=10000, text="probe-read-queryable", **{"final": True})
    normal = await client.call("voice_submit", turn_id=2, request_id="voice-normal")
    normal_snapshot = await wait_snapshot(client, normal["run_id"], time.monotonic() + 10)
    if (normal_snapshot["state"] != "completed_pending_ack"
            or normal_snapshot["messages"][-1]["content"] != "probe-ok"):
        raise AssertionError(f"normal voice run did not complete: {normal_snapshot}")
    fixture_normal = (await client.call("fixture_state"))["queryable"]
    if fixture_normal["calls"] != fixture_before["calls"] + 1 or fixture_normal["dropped_effects"]:
        raise AssertionError(f"positive control did not reach the executor once: {fixture_normal}")
    await client.call("ack", run_id=normal["run_id"])
    await client.call("voice_complete", turn_id=2)
    await client.call("voice_finish", turn_id=2)
    await client.call("voice_begin", turn_id=3)
    return {"accepted_run_id": accepted["run_id"], "interruption": stopped,
            "held_model_state": held, "terminal_state": snapshot["state"],
            "late_tool_response": returned, "fixture_after_late": fixture_late,
            "queued_playback_before": queued, "queued_playback_after": cleared,
            "player_ack": player_ack, "normal_run_id": normal["run_id"],
            "fixture_after_normal": fixture_normal}


async def check_held_runs(client, accepted):
    for run in accepted:
        snapshot = await client.call("snapshot", run_id=run["run_id"])
        if snapshot["state"] not in ("accepted", "running"):
            raise AssertionError(f"accepted overload run ended while the model was held: {snapshot}")


async def overload_check(client, record):
    before = await client.call("model_hold", held=True)
    attempts = [asyncio.create_task(client.call("start", request_id=f"overload-{index}",
                                                message="resource test")) for index in range(25)]
    first = None
    failure = None
    try:
        deadline = time.monotonic() + 20
        next_terminal_check = time.monotonic()
        while time.monotonic() < deadline:
            resources = await client.call("resources")
            state = await client.call("model_state")
            for task in attempts:
                if not task.done() or task.cancelled():
                    continue
                error = task.exception()
                if error is not None and not (isinstance(error, ProbeError) and isinstance(error.detail, dict)
                        and error.detail.get("code") == "busy"
                        and isinstance(error.detail.get("message"), str)
                        and "runtime_tasks" in error.detail["message"]):
                    raise AssertionError(f"unexpected overload admission failure: {error}") from error
            completed = [task for task in attempts if task.done() and not task.cancelled()
                         and task.exception() is None]
            if time.monotonic() >= next_terminal_check:
                await check_held_runs(client, [task.result() for task in completed])
                next_terminal_check = time.monotonic() + .5
            if (resources["active"] == 8 and resources["waiting"] == 16 and completed
                    and state["entered"] - before["entered"] >= 8):
                first = completed[0].result()
                break
            await asyncio.sleep(.05)
        if first is None:
            raise AssertionError(f"8 active and 16 waiting were not reached: {resources}, {state}")
        try:
            await client.call("start", request_id=first["request_id"], message="resource test")
            raise AssertionError("saturated replay bypassed the bounded entrance")
        except ProbeError as error:
            if not isinstance(error.detail, dict) or error.detail.get("code") != "busy":
                raise
        await client.call("cancel", run_id=first["run_id"])
        await client.call("cancel", run_id=first["run_id"])
        await asyncio.sleep(.1)
        after = await client.call("resources")
        held = await client.call("model_state")
        if (held["entered"] != state["entered"] or held["finished"] != state["finished"]
                or held["entered"] <= held["finished"] or after["active"] != 8):
            raise AssertionError(f"cancellation released an active slot before work ended: {after}, {held}")
    except BaseException as error:
        failure = error
        record({"kind": "first_error", "error": str(error)})
    finally:
        try:
            await client.call("model_hold", held=False)
        except Exception as error:
            if failure is None:
                failure = error
        outcomes = await asyncio.gather(*attempts, return_exceptions=True)
    if failure is not None:
        raise failure
    accepted = [item for item in outcomes if isinstance(item, dict)]
    rejected = [item for item in outcomes if isinstance(item, ProbeError)
                and isinstance(item.detail, dict) and item.detail.get("code") == "busy"]
    unexpected = [item for item in outcomes if not isinstance(item, dict) and item not in rejected]
    if unexpected or not rejected or len(accepted) + len(rejected) != 25:
        raise AssertionError(f"unexpected overload outcomes: {outcomes}")
    for run in accepted:
        snapshot = await wait_snapshot(client, run["run_id"], time.monotonic() + 35)
        if run["run_id"] == first["run_id"]:
            if snapshot["state"] != "cancelled":
                raise AssertionError(f"cancelled overload run did not stop: {snapshot}")
            replay = await client.call("start", request_id=run["request_id"], message="resource test")
            if not replay["replay"] or replay["run_id"] != run["run_id"]:
                raise AssertionError(f"replay changed the original identity: {replay}")
        elif snapshot["state"] == "completed_pending_ack":
            await client.call("ack", run_id=run["run_id"])
        else:
            raise AssertionError(f"overload run did not complete: {snapshot}")
    final = await client.call("resources")
    if final["active"] or final["waiting"]:
        raise AssertionError(f"resources remain occupied after workers stopped: {final}")
    return {"accepted": len(accepted), "rejected": len(rejected),
            "saturated": resources, "cancelled_while_held": after, "final": final}


def check_recovery_stability(current, observed, cleared, cleared_at, restored_at):
    if (restored_at - cleared_at < 60 or current["isolated_tools"]
            or observed["probes"] <= cleared["probes"]):
        raise AssertionError(f"recovery lacked the full observed stability period: {current}, {observed}")


async def recovery_cycle(client, index, fixture, record, interrupt_stability=False):
    before = await client.call("recovery_status")
    fixture_before = (await client.call("fixture_state"))[fixture]
    if before["isolated_tools"] or before["isolated_physical_resources"] or before["physical_unavailable"]:
        raise AssertionError(f"recovery cycle started while isolated: {before}")
    if fixture_before["dropped_effects"]:
        raise AssertionError(f"fixture effect log lost entries: {fixture_before}")
    changed = (await client.call("fixture_fault", fixture=fixture, read_fault=True, probe_fault=True))[fixture]
    if not changed["read_fault"] or not changed["probe_fault"]:
        raise AssertionError(f"fault switches were not set: {changed}")
    record({"kind": "recovery_fault_set", "cycle": index, "fixture": fixture})
    failure = None
    try:
        fault = await client.call("start", request_id=f"recovery-fault-{index}",
                                  message=f"probe-read-{fixture}")
        limit = time.monotonic() + 15
        while time.monotonic() < limit:
            isolated = await client.call("recovery_status")
            hit = (await client.call("fixture_state"))[fixture]
            if (isolated["isolated_tools"] > before["isolated_tools"]
                    and isolated["failures"] > before["failures"]
                    and hit["calls"] > fixture_before["calls"]):
                break
            await asyncio.sleep(.1)
        else:
            raise AssertionError(f"fault did not reach the real tool and kernel: {isolated}, {hit}")
        record({"kind": "recovery_isolated", "cycle": index, "run_id": fault["run_id"],
                "kernel": isolated, "fixture": hit})
    except BaseException as error:
        failure = error
        record({"kind": "first_error", "cycle": index, "error": str(error)})
    finally:
        try:
            cleared = (await client.call("fixture_fault", fixture=fixture, read_fault=False, probe_fault=False))[fixture]
            cleared_at = time.monotonic()
            record({"kind": "recovery_fault_cleared", "cycle": index, "fixture": cleared})
        except Exception as error:
            if failure is None:
                failure = error
                record({"kind": "first_error", "cycle": index, "error": str(error)})
    if failure is not None:
        raise failure
    if cleared["read_fault"] or cleared["probe_fault"]:
        raise AssertionError(f"fault switches were not cleared: {cleared}")
    fault_snapshot = await wait_snapshot(client, fault["run_id"], time.monotonic() + 35)
    if fault_snapshot["state"] == "completed_pending_ack":
        await client.call("ack", run_id=fault["run_id"])
    elif fault_snapshot["state"] not in ("failed", "cancelled"):
        raise AssertionError(f"fault run did not settle: {fault_snapshot}")
    if interrupt_stability:
        stable_before = await client.call("recovery_status")
        limit = time.monotonic() + 15
        while time.monotonic() < limit:
            stable = await client.call("recovery_status")
            observed = (await client.call("fixture_state"))[fixture]
            if stable["restored"] != before["restored"] or stable["failures"] != stable_before["failures"]:
                raise AssertionError(f"unexpected recovery before the second fault: {stable}")
            if observed["probes"] > cleared["probes"]:
                break
            await asyncio.sleep(.1)
        else:
            raise AssertionError("no successful probe was observed before the second fault")
        changed = (await client.call("fixture_fault", fixture=fixture, probe_fault=True))[fixture]
        if not changed["probe_fault"]:
            raise AssertionError("second probe fault was not enabled")
        try:
            limit = time.monotonic() + 15
            while time.monotonic() < limit:
                failed = await client.call("recovery_status")
                hit = (await client.call("fixture_state"))[fixture]
                if failed["restored"] != before["restored"]:
                    raise AssertionError(f"recovered while a probe fault was active: {failed}")
                if failed["failures"] > stable["failures"] and hit["probes"] > observed["probes"]:
                    record({"kind": "recovery_stability_interrupted", "cycle": index,
                            "kernel": failed, "fixture": hit})
                    break
                await asyncio.sleep(.1)
            else:
                raise AssertionError("second fault did not reach a real recovery probe")
        finally:
            cleared = (await client.call("fixture_fault", fixture=fixture, probe_fault=False))[fixture]
            cleared_at = time.monotonic()
            record({"kind": "recovery_second_fault_cleared", "cycle": index, "fixture": cleared})
        if cleared["probe_fault"]:
            raise AssertionError("second probe fault was not cleared")
    stability_failures = (await client.call("recovery_status"))["failures"]
    deadline = cleared_at + 80
    while time.monotonic() < deadline:
        current = await client.call("recovery_status")
        observed = (await client.call("fixture_state"))[fixture]
        if current["failures"] != stability_failures:
            raise AssertionError(f"unexpected probe failure during the stability interval: {current}")
        if current["restored"] > before["restored"]:
            restored_at = time.monotonic()
            check_recovery_stability(current, observed, cleared, cleared_at, restored_at)
            break
        await asyncio.sleep(1)
    else:
        raise TimeoutError(f"automatic recovery did not complete: {current}, {observed}")
    post = await client.call("start", request_id=f"recovery-post-{index}", message=f"probe-read-{fixture}")
    snapshot = await wait_snapshot(client, post["run_id"], time.monotonic() + 35)
    if snapshot["state"] != "completed_pending_ack" or snapshot["messages"][-1]["content"] != "probe-ok":
        raise AssertionError(f"post-recovery request failed: {snapshot}")
    await client.call("ack", run_id=post["run_id"])
    replay = await client.call("start", request_id=f"recovery-post-{index}", message=f"probe-read-{fixture}")
    if not replay["replay"] or replay["run_id"] != post["run_id"]:
        raise AssertionError(f"post-recovery replay changed identity: {replay}")
    final = (await client.call("fixture_state"))[fixture]
    if (final["calls"] != observed["calls"] + 1 or final["effects"] != fixture_before["effects"]
            or final["dropped_effects"]):
        raise AssertionError(f"post-recovery action count or effect log is incorrect: {final}")
    result = {"cycle": index, "fixture": fixture, "fault_run_id": fault["run_id"],
              "post_run_id": post["run_id"], "fault_cleared_monotonic": cleared_at,
              "restored_after_seconds": restored_at - cleared_at,
              "kernel_before": before, "kernel_after": current, "fixture_after": final}
    record({"kind": "recovery_complete", **result})
    return result


async def grant_restart(binary, root, output, launcher, sequence, record, journal):
    permit_process = await asyncio.create_subprocess_exec(
        *launcher, str(binary), "--restart-permit", str(root),
        stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE)
    async def copy_stream(source, file):
        size = 0
        while chunk := await source.read(8192):
            size += len(chunk)
            if size > 64 * 1024:
                raise EvidenceLimitError("restart permit output exceeded its byte limit")
            journal.write_external(file, chunk)

    try:
        with (output / f"restart-permit-{sequence:04d}.stdout").open("xb") as stdout, \
                (output / f"restart-permit-{sequence:04d}.stderr").open("xb") as stderr:
            tasks = [asyncio.create_task(copy_stream(permit_process.stdout, stdout)),
                     asyncio.create_task(copy_stream(permit_process.stderr, stderr)),
                     asyncio.create_task(permit_process.wait())]
            try:
                await asyncio.wait_for(asyncio.gather(*tasks), timeout=10)
            except BaseException:
                for task in tasks:
                    task.cancel()
                await asyncio.gather(*tasks, return_exceptions=True)
                raise
    except BaseException:
        if permit_process.returncode is None:
            permit_process.kill()
            await permit_process.wait()
        raise
    permit_stdout = (output / f"restart-permit-{sequence:04d}.stdout").read_bytes()
    permit_stderr = (output / f"restart-permit-{sequence:04d}.stderr").read_bytes()
    if permit_process.returncode != 0:
        raise RuntimeError(f"Rust restart permit failed with {permit_process.returncode}: {permit_stderr.decode(errors='replace')}")
    permit = json.loads(permit_stdout)
    record({"kind": "restart_permit", "sequence": sequence, "state": permit})
    if not permit["permit_pending"] or permit["last_15_minutes"] > 2 or permit["last_hour"] > 4:
        raise AssertionError(f"invalid Rust restart permit state: {permit}")
    return permit


async def restart_check(client, binary, output, journal, launcher, fixture_name, record):
    root = client.root
    path = root / f"effects-{fixture_name}.ndjson"
    request_id = f"restart-{fixture_name}"
    message = f"probe-effect-{fixture_name}"
    ready_before = client.ready.result()
    restart_before = ready_before.get("restart_state")
    if (not restart_before or not restart_before["initialized"] or restart_before["permit_pending"]
            or restart_before["last_process"]["pid"] != client.probe_pid):
        raise RuntimeError("real Linux restart registration is unavailable")
    request_started = time.monotonic()
    accepted = await client.call("start", request_id=request_id, message=message)
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        fixture = (await client.call("fixture_state"))[fixture_name]
        if fixture["effects"]:
            break
        await asyncio.sleep(.02)
    else:
        raise AssertionError(f"the real executor did not start before the kill: {fixture}")
    if fixture["calls"] != 1 or len(fixture["effects"]) != 1 or fixture["dropped_effects"]:
        raise AssertionError(f"unexpected initial action count: {fixture}")
    if time.monotonic() - request_started >= 4:
        raise AssertionError("did not reach the real action early enough to inject a timely kill")
    before = effect_log_summary(path)
    if before["records"] != 1:
        raise AssertionError(f"effect was not durable before process kill: {before}")
    record({"kind": "restart_before_kill", "run_id": accepted["run_id"], "fixture": fixture, "effect_log": before})
    killed_exit = await client.kill_for_test()
    record({"kind": "restart_injected_kill", "exit_code": killed_exit})
    if killed_exit == 0:
        raise AssertionError("the injected kill produced a successful process exit")
    permit = await grant_restart(binary, root, output, launcher, 1, record, journal)
    resumed = None
    try:
        resumed = await ProbeClient.launch(binary, root, journal, launcher, resume=True, sequence=1,
                                           binary_sha256=client.binary_sha256,
                                           agent_container_id=client.agent_container_id, stderr_dir=output)
        if resumed.ready.result()["configuration"] != PROBE_CONFIGURATION:
            raise AssertionError("resumed probe did not load the same pressure configuration")
        restart_after = resumed.ready.result().get("restart_state")
        if (not restart_after or restart_after["permit_pending"]
                or restart_after["last_process"]["pid"] != resumed.probe_pid):
            raise AssertionError(f"resumed process did not consume its restart permit: {restart_after}")
        snapshot = await resumed.call("snapshot", run_id=accepted["run_id"])
        replay = await resumed.call("start", request_id=request_id, message=message)
        if (not replay["replay"] or replay["run_id"] != accepted["run_id"]
                or replay.get("snapshot_fingerprint") != ready_before["fingerprint"]):
            raise AssertionError(f"restart replay changed original identity: {replay}")
        if snapshot["state"] != "recovery_required" or not snapshot["recovery_required"]:
            raise AssertionError(f"unknown action was not explicitly isolated after restart: {snapshot}")
        after_fixture = (await resumed.call("fixture_state"))[fixture_name]
        after = effect_log_summary(path)
        if after != before or after_fixture["calls"] != 0 or after_fixture["dropped_effects"]:
            raise AssertionError(f"action was resent or its durable log changed: {after}, {after_fixture}")
        result = {"run_id": accepted["run_id"], "fixture": fixture_name, "killed_exit": killed_exit,
                  "resumed_pid": resumed.probe_pid, "snapshot": snapshot,
                  "restart_before": restart_before, "restart_permit": permit, "restart_after": restart_after,
                  "effect_log_before": before, "effect_log_after": after,
                  "fixture_after_restart": after_fixture}
        record({"kind": "restart_complete", **result})
        return result, resumed
    except BaseException as error:
        record({"kind": "first_error", "error": str(error)})
        if resumed is not None:
            try:
                await resumed.close()
            except Exception as cleanup_error:
                record({"kind": "cleanup_error", "error": str(cleanup_error)})
        raise


async def restart_idle(client_holder, gate, binary, output, journal, launcher, sequence, record):
    root = client_holder[0].root
    async with gate:
        client = client_holder[0]
        before = await client.call("restart_state")
        resources = await client.call("resources")
        if (not before["initialized"] or before["permit_pending"]
                or before["last_process"]["pid"] != client.probe_pid
                or resources["active"] or resources["waiting"]):
            raise AssertionError(f"restart was not quiescent: {before}, {resources}")
        old_pid = client.probe_pid
        killed_exit = await client.kill_for_test()
        record({"kind": "restart_injected_kill", "sequence": sequence,
                "pid": old_pid, "exit_code": killed_exit, "state": before})
        if killed_exit == 0:
            raise AssertionError("the injected kill produced a successful process exit")
        permit = await grant_restart(binary, root, output, launcher, sequence, record, journal)
        resumed = await ProbeClient.launch(binary, root, journal, launcher, resume=True, sequence=sequence,
                                           binary_sha256=client.binary_sha256,
                                           agent_container_id=client.agent_container_id, stderr_dir=output)
        client_holder[0] = resumed
        after = resumed.ready.result().get("restart_state")
        if (resumed.ready.result()["configuration"] != PROBE_CONFIGURATION or not after
                or after["permit_pending"] or after["last_process"]["pid"] != resumed.probe_pid
                or after["last_15_minutes"] > 2 or after["last_hour"] > 4):
            raise AssertionError(f"resumed process did not consume its real restart permit: {after}")
        result = {"sequence": sequence, "old_pid": old_pid, "new_pid": resumed.probe_pid,
                  "killed_exit": killed_exit, "before": before, "permit": permit, "after": after}
        record({"kind": "restart_complete", **result})
        return result


def recovery_plan(seed=47):
    if type(seed) is not int or seed not in (47, 4701, 4702):
        raise ValueError("recovery seed must be 47, 4701, or 4702")
    plan = [fixture for fixture in ("queryable", "unqueryable") for _ in range(3)]
    random.Random(seed).shuffle(plan)
    return plan


def recovery_workload_elapsed(start, end, wall_start, wall_end, plan, fault_hits, recovered, restarts):
    elapsed = end - start
    wall_elapsed = (wall_end - wall_start) / 1_000_000_000
    planned = {fixture: plan.count(fixture) for fixture in ("queryable", "unqueryable")}
    if (len(plan) != sum(planned.values()) or min(planned.values()) < 3
            or not isinstance(fault_hits, dict) or not isinstance(recovered, dict)
            or any(type(count) is not int for count in (*fault_hits.values(), *recovered.values()))
            or not isinstance(restarts, list) or any(type(sequence) is not int for sequence in restarts)
            or fault_hits != planned or recovered != planned
            or restarts != list(range(1, len(plan) // 2 + 1)) or not math.isfinite(elapsed)
            or not math.isfinite(wall_elapsed)
            or elapsed < 86400 or wall_elapsed < 86400
            or abs(wall_elapsed - elapsed) >= 10):
        raise AssertionError(f"incomplete real-time recovery run: {fault_hits}, {recovered}, {restarts}, {elapsed}, {wall_elapsed}")
    return elapsed, wall_elapsed


def mark_recovery24_scope(summary):
    summary["status"] = "unverified"
    summary["passed"] = False
    summary["validation_scope"] = {"read_dependency_recovery_24h": "passed",
                                   "combined_24h": "unverified",
                                   "deterministic_1000_cycles": "not_run"}
    summary["missing_evidence"] = ["normal_load_stage", "overload_stage", "maintenance_stage"]


async def recovery_24_hours(client_holder, binary, output, journal, launcher, control_pid, profile, isolation, record,
                            fs_nonce):
    initial = client_holder[0].ready.result().get("restart_state")
    if (not initial or not initial["initialized"] or initial["permit_pending"]
            or initial["last_process"]["pid"] != client_holder[0].probe_pid):
        raise RuntimeError("real Linux restart registration is unavailable")
    plan = recovery_plan(47)
    spacing = 86400 / len(plan)
    restart_after = list(range(2, len(plan) + 1, 2))
    plan_details = {"seed": 47, "fixtures": plan, "spacing_seconds": spacing,
                    "restart_after_cycles": restart_after}
    plan_bytes = json.dumps(plan_details, sort_keys=True, separators=(",", ":")).encode()
    record({"kind": "recovery_plan", **plan_details, "sha256": hashlib.sha256(plan_bytes).hexdigest()})
    stop = asyncio.Event()
    gate = asyncio.Lock()
    storage_observations = {"ok": 0, "busy": 0}
    sampler = asyncio.create_task(sample_resources(lambda: client_holder[0], gate, client_holder[0].root,
                                                   control_pid, profile, isolation, stop, record,
                                                   fs_nonce, storage_observations))

    async def workload():
        origin = time.monotonic()
        wall_start = time.time_ns()
        record({"kind": "recovery_workload_started", "started_monotonic": origin, "started_wall_ns": wall_start,
                "probe_pid": client_holder[0].probe_pid,
                "snapshot_fingerprint": client_holder[0].ready.result()["fingerprint"],
                "binary_sha256": client_holder[0].binary_sha256})
        restarts = []
        fault_hits = dict.fromkeys(plan, 0)
        recovered = dict.fromkeys(plan, 0)
        for index, fixture in enumerate(plan):
            due = origin + index * spacing
            end = origin + (index + 1) * spacing
            await asyncio.sleep(max(0, due - time.monotonic()))
            remaining = end - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(f"recovery cycle {index} missed its scheduled slot")
            hit = completed = False
            def record_cycle(event):
                nonlocal hit, completed
                record(event)
                if event.get("kind") == "recovery_isolated":
                    if hit or event.get("cycle") != index:
                        raise AssertionError("duplicate or mismatched recovery fault evidence")
                    hit = True
                    fault_hits[fixture] += 1
                elif event.get("kind") == "recovery_complete":
                    if not hit or completed or event.get("cycle") != index or event.get("fixture") != fixture:
                        raise AssertionError("recovery completion lacks its matching fault")
                    completed = True
                    recovered[fixture] += 1
            cycle = await asyncio.wait_for(recovery_cycle(client_holder[0], index, fixture, record_cycle),
                                           timeout=remaining)
            if not hit or not completed or cycle.get("fixture") != fixture:
                raise AssertionError(f"recovery cycle lacks observed fault or completion: {index}, {fixture}")
            if index + 1 in restart_after:
                remaining = end - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError(f"restart {len(restarts) + 1} missed its scheduled slot")
                restarts.append(await asyncio.wait_for(
                    restart_idle(client_holder, gate, binary, output, journal, launcher, len(restarts) + 1, record),
                    timeout=remaining))
            if time.monotonic() > end:
                raise TimeoutError(f"recovery cycle {index} exceeded its scheduled slot")
        await asyncio.sleep(max(0, origin + 86400 - time.monotonic()))
        ended = time.monotonic()
        wall_end = time.time_ns()
        elapsed, wall_elapsed = recovery_workload_elapsed(origin, ended, wall_start, wall_end,
                                                          plan, fault_hits, recovered,
                                                          [item["sequence"] for item in restarts])
        record({"kind": "recovery_workload_finished", "ended_monotonic": ended, "ended_wall_ns": wall_end,
                "fault_hits": fault_hits, "recovered": recovered, "completed_restarts": len(restarts)})
        return {"seed": 47, "planned_cycles": len(plan), "fault_hits": fault_hits,
                "recovered": recovered, "completed_cycles": sum(recovered.values()),
                "restart_count": len(restarts), "restarts": restarts,
                "elapsed_seconds": elapsed, "wall_elapsed_seconds": wall_elapsed,
                "started_monotonic": origin, "ended_monotonic": ended,
                "started_wall_ns": wall_start, "ended_wall_ns": wall_end,
                "clock_gap_resolution_seconds": 10,
                "plan_sha256": hashlib.sha256(plan_bytes).hexdigest()}

    task = asyncio.create_task(workload())
    try:
        done, _ = await asyncio.wait((sampler, task), return_when=asyncio.FIRST_COMPLETED)
    except BaseException as error:
        record({"kind": "first_error", "error": str(error)})
        stop.set()
        task.cancel()
        await asyncio.gather(task, sampler, return_exceptions=True)
        raise
    if sampler in done:
        try:
            sampler.result()
            raise RuntimeError("resource sampler stopped before the recovery run")
        except Exception as error:
            record({"kind": "first_error", "error": str(error)})
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)
            raise
    failure = None
    try:
        result = task.result()
    except BaseException as error:
        failure = error
        record({"kind": "first_error", "error": str(error)})
    stop.set()
    try:
        samples = await sampler
    except Exception as error:
        if failure is None:
            failure = error
            record({"kind": "first_error", "error": str(error)})
    if failure is not None:
        raise failure
    if samples < 8640:
        raise AssertionError(f"only {samples} resource samples were recorded")
    if not storage_observations["ok"]:
        raise AssertionError(f"no actual probe storage status was read: {storage_observations}")
    rows = db_rows(client_holder[0].root)
    if (not rows or any("error" in value for value in rows.values())
            or not any("runtime_requests" in value for value in rows.values())
            or not any("memories" in value for value in rows.values())):
        raise AssertionError(f"database row sampling failed: {rows}")
    result["resource_samples"] = samples
    result["storage_observations"] = storage_observations
    result["final_database_rows"] = rows
    return result


async def gateway_call(port, path, data=None, method=None, _on_dispatch=None):
    if _on_dispatch is None:
        return await asyncio.to_thread(gateway_http, port, path, data, method)
    loop = asyncio.get_running_loop()
    reported = loop.create_future()
    def report(when):
        try:
            _on_dispatch(when)
        except Exception as error:
            reported.set_exception(error)
        else:
            reported.set_result(None)
    def send():
        loop.call_soon_threadsafe(report, time.monotonic())
        return gateway_http(port, path, data, method)
    try:
        result = await asyncio.to_thread(send)
    except asyncio.CancelledError:
        raise
    except Exception:
        await reported
        raise
    await reported
    return result


async def gateway_terminal(port, run_id, deadline):
    while time.monotonic() < deadline:
        snapshot = await gateway_call(port, f"runs/{run_id}")
        if snapshot["state"] in ("completed_pending_ack", "completed", "cancelled", "failed"):
            return snapshot
        if snapshot["state"] not in ("accepted", "running"):
            raise AssertionError(f"unexpected gateway run state: {snapshot}")
        await asyncio.sleep(.05)
    raise TimeoutError(f"gateway run {run_id} did not complete within its original deadline")


async def gateway_health_request(port, state, forced, request_id, scheduled, deadline_seconds=None,
                                 observation_end=None, ledger=None):
    command = {"thread_id": state["thread_id"], "request_id": request_id,
               "user_message": "microduck health", "snapshot_fingerprint": state["snapshot_fingerprint"],
               "agent_id": None}
    sent = time.monotonic()
    dispatched = []
    def on_dispatch(when):
        dispatched.append(when)
        if ledger is not None:
            ledger.dispatch(request_id, when)
    try:
        accepted = await gateway_call(port, "runs", command, _on_dispatch=on_dispatch if ledger else None)
    except urllib.error.HTTPError as error:
        if ledger is not None and dispatched:
            sent = dispatched[0]
            ledger.sent(request_id, sent)
            ledger.admission(request_id, "rejected")
        if error.code == 429:
            return {"request_id": request_id, "accepted": False, "scheduled": scheduled,
                    "sent": sent, "schedule_lag_seconds": sent - scheduled,
                    "rejection_seconds": time.monotonic() - sent}
        raise
    except BaseException as error:
        if ledger is not None and dispatched:
            timed_out = isinstance(error, TimeoutError) or (isinstance(error, urllib.error.URLError)
                                                            and isinstance(error.reason, TimeoutError))
            ledger.delivery_unknown(request_id, timed_out)
        raise
    if ledger is not None:
        if not dispatched:
            raise AssertionError("gateway did not report its transport dispatch")
        sent = dispatched[0]
        ledger.sent(request_id, sent)
    submitted = time.monotonic()
    if (accepted["request_id"] != request_id or accepted["replay"]
            or (ledger is not None and accepted.get("snapshot_fingerprint") != ledger.fingerprint)):
        if ledger is not None:
            ledger.admission(request_id, "unknown")
        raise AssertionError(f"invalid gateway acceptance: {accepted}")
    if ledger is not None:
        ledger.admission(request_id, "accepted", accepted["run_id"])
    try:
        deadline = sent + deadline_seconds if deadline_seconds is not None else observation_end
        if deadline is None:
            raise ValueError("runtime deadline and observation window are unavailable")
        snapshot = await gateway_terminal(port, accepted["run_id"], deadline)
        terminal = time.monotonic()
        if (snapshot["run_id"] != accepted["run_id"] or snapshot["request_id"] != request_id
                or (ledger is not None and snapshot.get("snapshot_fingerprint") != ledger.fingerprint)):
            if ledger is not None:
                ledger.terminal(request_id, "unknown", terminal)
            raise AssertionError(f"gateway snapshot identity mismatch: {snapshot}")
        if snapshot["state"] != "completed_pending_ack":
            if ledger is not None:
                status = snapshot["state"] if snapshot["state"] in ("failed", "cancelled") else "failed"
                ledger.terminal(request_id, status, terminal)
            raise AssertionError(f"gateway run did not complete correctly: {snapshot}")
        try:
            verify_health(snapshot["messages"][-1]["content"], forced)
        except (AssertionError, ValueError, KeyError, IndexError, TypeError):
            if ledger is not None:
                ledger.terminal(request_id, "failed", terminal)
            raise
        if ledger is not None:
            ledger.terminal(request_id, "completed", terminal)
        await gateway_call(port, f"runs/{accepted['run_id']}/ack", method="POST")
        acknowledged = time.monotonic()
        replay = await gateway_call(port, "runs", command)
        replayed = time.monotonic()
        if not replay["replay"] or replay["run_id"] != accepted["run_id"]:
            raise AssertionError(f"gateway replay changed identity: {replay}")
    except BaseException as error:
        if (ledger is not None and ledger.requests[request_id]["terminal"] is None
                and not isinstance(error, asyncio.CancelledError)):
            ledger.terminal(request_id, "unknown", time.monotonic(), isinstance(error, TimeoutError))
        raise
    return {"request_id": request_id, "run_id": accepted["run_id"], "trace_id": accepted["trace_id"],
            "snapshot_fingerprint": accepted.get("snapshot_fingerprint"),
            "accepted": True, "scheduled": scheduled, "sent": sent, "terminal": terminal,
            "terminal_content": snapshot["messages"][-1]["content"], "replay_run_id": replay["run_id"],
            "ack_confirmed": True, "replay_confirmed": replay["replay"],
            "acknowledged": acknowledged, "replayed": replayed, "latency_seconds": terminal - sent,
            "schedule_lag_seconds": sent - scheduled, "submit_seconds": submitted - sent,
            "terminal_wait_seconds": terminal - submitted, "ack_seconds": acknowledged - terminal,
            "replay_seconds": replayed - acknowledged}


def read_robot_health(path):
    deadline = time.monotonic() + 2
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
        def remaining():
            seconds = deadline - time.monotonic()
            if seconds <= 0:
                raise TimeoutError("robot.health exceeded its two-second deadline")
            connection.settimeout(seconds)
        remaining()
        connection.connect(str(path))
        remaining()
        connection.sendall(b'{"jsonrpc":"2.0","id":1,"method":"robot.health","params":{}}\n')
        frame = bytearray()
        while b"\n" not in frame:
            remaining()
            chunk = connection.recv(min(4096, 16385 - len(frame)))
            if not chunk:
                raise ValueError("robot.health ended before its newline")
            frame.extend(chunk)
            if len(frame) > 16384:
                raise ValueError("robot.health exceeded its frame limit")
        if not frame.endswith(b"\n"):
            raise ValueError("robot.health returned extra bytes")
    def reject_constant(value):
        raise ValueError(f"non-finite JSON number: {value}")
    response = json.loads(frame, parse_constant=reject_constant)
    if response.get("jsonrpc") != "2.0" or response.get("id") != 1 or "error" in response or not isinstance(response.get("result"), dict):
        raise ValueError(f"invalid robot.health frame: {response!r}")
    return response["result"]


def read_resync_snapshot(port, run_id):
    with gateway_stream(f"runs/{run_id}/events", port=port) as response:
        if not response.headers.get("Content-Type", "").startswith("text/event-stream"):
            raise ValueError("event stream content type is invalid")
        for _ in range(8):
            line = response.readline(512 * 1024 + 1)
            if len(line) > 512 * 1024:
                raise ValueError("event stream frame exceeded its byte limit")
            if line.startswith(b"data: "):
                return json.loads(line[6:])
            if not line:
                break
    raise ValueError("event stream did not return a snapshot")


async def slow_sse_cycle(port, state, instance, index):
    marker = f"__resource_sse_hold__:{instance}:{index}"
    command = {"thread_id": state["thread_id"], "request_id": f"slow-{instance}-{index}-{uuid.uuid4().hex}",
               "user_message": marker, "snapshot_fingerprint": state["snapshot_fingerprint"], "agent_id": None}
    sent = time.monotonic()
    accepted = await gateway_call(port, "runs", command)
    run_id = accepted["run_id"]
    if not run_id or any(char not in "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789:_-" for char in run_id):
        raise ValueError("run identity is not safe in an event path")
    reader, writer = await asyncio.wait_for(asyncio.open_connection("127.0.0.1", port, limit=16 * 1024), timeout=3)
    try:
        writer.get_extra_info("socket").setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 1024)
        writer.write((f"GET /v1/runs/{run_id}/events HTTP/1.1\r\nHost: 127.0.0.1\r\n"
                      "Authorization: Bearer smoke-test-token\r\nAccept: text/event-stream\r\nConnection: close\r\n\r\n").encode())
        await writer.drain()
        headers = await asyncio.wait_for(reader.readuntil(b"\r\n\r\n"), timeout=3)
        if not headers.startswith(b"HTTP/1.1 200") or b"content-type: text/event-stream" not in headers.lower():
            raise ValueError(f"slow event stream was rejected: {headers[:256]!r}")
        opened = time.monotonic()
        bytes_read = 0
        for _ in range(4):
            snapshot = await gateway_call(port, f"runs/{run_id}")
            if snapshot["state"] not in ("accepted", "running"):
                raise AssertionError(f"model hold did not keep the run active: {snapshot}")
            byte = await asyncio.wait_for(reader.read(1), timeout=3)
            if not byte:
                raise AssertionError("slow event stream closed before the hold ended")
            bytes_read += 1
            await asyncio.sleep(5)
        closed = time.monotonic()
        if closed - opened < 20:
            raise AssertionError("slow event stream was not held for 20 real seconds")
    finally:
        writer.close()
        try:
            await asyncio.wait_for(writer.wait_closed(), timeout=2)
        except (OSError, TimeoutError):
            pass
    snapshot = await gateway_terminal(port, run_id, sent + 35)
    if snapshot["state"] != "completed_pending_ack" or snapshot["messages"][-1]["content"] != "slow-sse-complete":
        raise AssertionError(f"slow run failed after subscriber disconnected: {snapshot}")
    resync = await asyncio.to_thread(read_resync_snapshot, port, run_id)
    if (resync.get("run_id") != run_id or resync.get("sequence", -1) < snapshot["sequence"]
            or resync.get("state") != snapshot["state"]):
        raise AssertionError(f"event snapshot did not resynchronize: {resync}")
    await gateway_call(port, f"runs/{run_id}/ack", method="POST")
    replay = await gateway_call(port, "runs", command)
    if not replay["replay"] or replay["run_id"] != run_id:
        raise AssertionError(f"slow run replay changed identity: {replay}")
    return {"instance": instance, "run_id": run_id, "request_id": command["request_id"],
            "opened": opened, "closed": closed, "bytes_consumed": bytes_read,
            "resync_sequence": resync["sequence"], "resync_state": resync["state"]}


def model_status(port):
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/status", timeout=3) as response:
        return json.load(response)


def same_agent_groups(first, second):
    if not first.get("available") or not second.get("available"):
        return False
    left, right = cgroup_memberships(first), cgroup_memberships(second)
    return all(left.get(kind, left.get("")) is not None
               and left.get(kind, left.get("")) == right.get(kind, right.get(""))
               for kind in ("cpu", "memory"))


def process_start_ticks(pid):
    return int((Path("/proc") / str(pid) / "stat").read_text().rsplit(")", 1)[1].split()[19])


async def soak_preflight(args):
    data_root = args.data_root.resolve(strict=True)
    pid_file = args.pids_json.resolve(strict=True)
    if TEMP_ROOT not in data_root.parents or TEMP_ROOT not in pid_file.parents:
        raise ValueError("prestarted data and PID file must be inside .tmp")
    pids = prestarted_pids(pid_file)
    expected_hashes = {"host": args.host_sha256, "gateway": args.gateway_sha256, "robotd": args.robotd_sha256}
    for digest in expected_hashes.values():
        if len(digest) != 64 or any(char not in "0123456789abcdef" for char in digest):
            raise ValueError("binary identities must be lowercase SHA-256 values")
    model = await asyncio.to_thread(model_status, args.model_port)
    if (model.get("signature") != "fsq-resource-hold-v1" or model.get("script_sha256") != file_sha256(__file__)
            or type(model.get("pid")) is not int or model.get("failures") != 0):
        raise ValueError(f"controlled model stub is unavailable: {model}")
    model_group = cgroup_snapshot(model["pid"])
    driver_group = cgroup_snapshot(os.getpid())
    instances = {}
    for index, name in enumerate(("normal", "unhealthy")):
        root = (data_root / name).resolve(strict=True)
        if data_root not in root.parents:
            raise ValueError("instance data escaped its root")
        nonce = args.normal_fs_nonce if name == "normal" else args.unhealthy_fs_nonce
        filesystem = filesystem_sample(root, nonce)
        if os.stat(Path(args.output).resolve()).st_dev == filesystem["device"]:
            raise ValueError("controller trace must be outside the actor filesystem")
        port = args.normal_port if index == 0 else args.unhealthy_port
        state = await gateway_call(port, "runtime")
        configuration = state.get("configuration", {})
        if configuration != HTTP_CONFIGURATION:
            raise AssertionError(f"{name} did not load the required configuration: {configuration}")
        limits = state.get("resource_limits") or {}
        status = state.get("resource_status") or {}
        if (limits.get("active_tasks") != 8 or limits.get("waiting_tasks") != 16
                or status.get("profile") != args.profile or status.get("online_allowed") is not True):
            raise AssertionError(f"{name} resource profile is not ready: {limits}, {status}")
        deadline_seconds = runtime_deadline_seconds(limits)
        if deadline_seconds is None:
            raise AssertionError(f"{name} actual request deadline is unavailable")
        storage_limits = limits.get("storage")
        validate_storage_limits(storage_limits, filesystem)
        if (storage_limits["volume_bytes"] != args.storage_volume_bytes
                or storage_limits["backup_temp_bytes"] != args.storage_backup_bytes):
            raise AssertionError(f"{name} did not load the requested tighter storage limits")
        maintenance = state.get("maintenance") or {}
        if any(type(maintenance.get(key)) is not int for key in ("attempts", "completed", "failures")):
            raise AssertionError(f"{name} has no actual maintenance counters: {maintenance}")
        daemon = control_peer(root / "robot.sock")
        if daemon["pid"] != pids[f"{name}.robotd"]:
            raise AssertionError(f"{name} robot socket belongs to another process")
        for role in ("host", "gateway", "robotd"):
            pid = pids[f"{name}.{role}"]
            if file_sha256(Path(f"/proc/{pid}/exe")) != expected_hashes[role]:
                raise AssertionError(f"{name}.{role} executable does not match the frozen hash")
        daemon_args = Path(f"/proc/{daemon['pid']}/cmdline").read_bytes().split(b"\0")
        if b"--fake" not in daemon_args or (b"--unhealthy" in daemon_args) != (name == "unhealthy"):
            raise AssertionError(f"{name} is not the intended FakeIo daemon")
        host_pid = pids[f"{name}.host"]
        host_args = Path(f"/proc/{host_pid}/cmdline").read_bytes().split(b"\0")
        if b"--model-socket" not in host_args or b"--microduck-socket" not in host_args:
            raise AssertionError(f"{name} host lacks the test model or fake daemon socket")
        if Path(os.readlink(f"/proc/{host_pid}/cwd")).resolve() != root:
            raise AssertionError(f"{name} host has an unexpected data working directory")
        host_group = cgroup_snapshot(host_pid)
        gateway_group = cgroup_snapshot(pids[f"{name}.gateway"])
        daemon_group = cgroup_snapshot(daemon["pid"])
        if not same_agent_groups(host_group, gateway_group):
            raise AssertionError(f"{name} host and gateway are not in the same resource group")
        isolation = check_isolation(host_group, daemon_group, args.profile)
        check_isolation(host_group, driver_group, args.profile)
        check_isolation(host_group, model_group, args.profile)
        instances[name] = {"root": root, "port": port, "state": state, "daemon": daemon,
                           "deadline_seconds": deadline_seconds,
                           "isolation": isolation, "fs_nonce": nonce, "filesystem_at_start": filesystem,
                           "storage_observations": {"ok": 0, "busy": 0},
                           "pids": {role: pids[f"{name}.{role}"]
                                                             for role in ("host", "gateway", "robotd")},
                           "start_ticks": {role: process_start_ticks(pids[f"{name}.{role}"])
                                           for role in ("host", "gateway", "robotd")}}
    if instances["normal"]["filesystem_at_start"]["device"] == instances["unhealthy"]["filesystem_at_start"]["device"]:
        raise ValueError("the two actor data roots must use separate 1 GiB filesystems")
    return instances, model


async def sample_soak(instances, model_port, profile, origin, done, stop, record):
    due = origin
    samples = 0
    while not done.is_set() and not stop.is_set():
        await asyncio.sleep(max(0, due - time.monotonic()))
        if done.is_set() or stop.is_set():
            break
        started = time.monotonic()
        if started - due >= 10:
            raise AssertionError("one-hour resource sampler fell behind")
        model = await asyncio.to_thread(model_status, model_port)
        if model.get("failures") != 0:
            raise AssertionError(f"controlled model failed: {model}")
        for name, instance in instances.items():
            health = await asyncio.to_thread(read_robot_health, instance["root"] / "robot.sock")
            loop = health.get("control_loop")
            hz = loop.get("achieved_hz") if isinstance(loop, dict) else None
            missed = loop.get("missed") if isinstance(loop, dict) else None
            if (health.get("healthy") is not (name == "normal") or type(hz) not in (int, float)
                    or not math.isfinite(hz) or hz < 45 or type(missed) is not int):
                raise AssertionError(f"{name} raw health failed: {health}")
            state = await gateway_call(instance["port"], "runtime")
            if (state.get("snapshot_fingerprint") != instance["state"]["snapshot_fingerprint"]
                    or state.get("configuration") != instance["state"]["configuration"]
                    or state.get("resource_limits") != instance["state"].get("resource_limits")
                    or not state.get("resource_status", {}).get("online_allowed")):
                raise AssertionError(f"{name} runtime configuration or resource status changed: {state}")
            maintenance = state.get("maintenance") or {}
            if maintenance.get("failures") != instance["state"]["maintenance"]["failures"]:
                raise AssertionError(f"{name} maintenance failed: {maintenance}")
            processes = {}
            for role, pid in instance["pids"].items():
                if process_start_ticks(pid) != instance["start_ticks"][role]:
                    raise AssertionError(f"{name}.{role} process identity changed")
                processes[role] = process_sample(pid)
                processes[role]["open_fds"] = len(list((Path("/proc") / str(pid) / "fd").iterdir()))
            host_group = cgroup_snapshot(instance["pids"]["host"])
            daemon_group = cgroup_snapshot(instance["pids"]["robotd"])
            if check_isolation(host_group, daemon_group, profile) != instance["isolation"]:
                raise AssertionError(f"{name} resource isolation changed")
            try:
                files = db_sample(instance["root"])
            except FileNotFoundError:
                files = db_sample(instance["root"])
            filesystem = filesystem_sample(instance["root"], instance["fs_nonce"])
            storage = None
            if samples % 6 == 0:
                storage = await host_storage_status(instance["port"])
                if storage["status"] == "unavailable":
                    raise AssertionError(f"{name} host storage status is unavailable")
                instance["storage_observations"][storage["status"]] += 1
            instance["last_maintenance"] = maintenance
            record({"kind": "soak_sample", "instance": name, "monotonic": started,
                    "raw_health": health, "maintenance": maintenance, "processes": processes,
                    "database_files": files, "filesystem": filesystem, "storage_status": storage,
                    "host_cgroup": host_group, "daemon_cgroup": daemon_group,
                    "sample_seconds": time.monotonic() - started})
        samples += 1
        due += 10
    return samples


async def soak_arrivals(name, instance, origin, stop, record, fail, count=3600, interval=1.0):
    pending = set()
    results = []
    ledger = ArrivalLedger(f"soak-{name}-", count, origin, interval, record, width=4,
                           fingerprint=instance["state"].get("snapshot_fingerprint"))

    async def attempt(index, due):
        result = await gateway_health_request(instance["port"], instance["state"], name == "unhealthy",
                                              f"soak-{name}-{index:04d}", due,
                                              instance.get("deadline_seconds"), origin + count * interval, ledger)
        results.append(result)
        record({"kind": "soak_request", "instance": name, **result})

    async def wait_until(due):
        try:
            await asyncio.wait_for(stop.wait(), timeout=max(0.001, due - time.monotonic()))
        except TimeoutError:
            pass

    try:
        for index in range(count):
            due = origin + index * interval
            await wait_until(due)
            if stop.is_set():
                break
            if time.monotonic() - due >= interval:
                raise AssertionError(f"{name} arrivals fell at least one interval behind")
            if len(pending) >= 128:
                raise RuntimeError(f"{name} load generator reached its 128-request limit")
            task = asyncio.create_task(attempt(index, due))
            pending.add(task)
            def completed(done):
                pending.discard(done)
                if not done.cancelled() and done.exception() is not None:
                    fail(done.exception(), f"{name} request")
            task.add_done_callback(completed)
        if not stop.is_set():
            await wait_until(origin + count * interval)
    finally:
        if pending:
            await asyncio.gather(*pending, return_exceptions=True)
        record({"kind": "arrival_counts", **ledger.counts()})
    return results, ledger


async def soak_slow_streams(name, instance, origin, stop, record):
    completed = []
    for index in range(60):
        due = origin + index * 60
        try:
            await asyncio.wait_for(stop.wait(), timeout=max(0.001, due - time.monotonic()))
        except TimeoutError:
            pass
        if stop.is_set():
            break
        if time.monotonic() - due >= 1:
            raise AssertionError(f"{name} slow event subscription started late")
        result = await slow_sse_cycle(instance["port"], instance["state"], name, index)
        completed.append(result)
        record({"kind": "slow_sse", **result})
    return completed


def check_live_rows(rows):
    live = {name: counts for name, counts in rows.items()
            if not any("backup" in part.lower() for part in Path(name).parts)}
    if not live or any("error" in counts for counts in live.values()):
        raise AssertionError(f"live database row sampling failed: {live}")
    memories = [counts for counts in live.values() if "memories" in counts and "runtime_requests" in counts]
    graphs = [counts for counts in live.values() if "graph_runs" in counts]
    if (len(memories) != 1 or len(graphs) != 1 or memories[0]["memories"] != 2
            or memories[0]["runtime_requests"] != 2 or graphs[0]["graph_runs"] != 2):
        raise AssertionError(f"live memory, request or graph count is not exactly two: {live}")
    return live


async def http_load_preflight(args):
    root = args.data_root.resolve(strict=True)
    pid_file = args.pids_json.resolve(strict=True)
    if TEMP_ROOT not in root.parents or TEMP_ROOT not in pid_file.parents:
        raise ValueError("prestarted data and PID file must be inside .tmp")
    filesystem = filesystem_sample(root, args.fs_nonce)
    if os.stat(Path(args.output).resolve()).st_dev == filesystem["device"]:
        raise ValueError("HTTP controller trace must be outside the actor filesystem")
    pids = json.loads(pid_file.read_text(encoding="utf-8"))
    if (not isinstance(pids, dict) or set(pids) != {"host", "gateway", "robotd"}
            or any(type(pid) is not int or pid <= 0 for pid in pids.values())
            or len(set(pids.values())) != 3):
        raise ValueError("PID file must contain three distinct positive host, gateway and robotd PIDs")
    expected_hashes = {"host": args.host_sha256, "gateway": args.gateway_sha256, "robotd": args.robotd_sha256}
    for role, digest in expected_hashes.items():
        if len(digest) != 64 or any(char not in "0123456789abcdef" for char in digest):
            raise ValueError(f"invalid {role} binary SHA-256")
        if file_sha256(Path(f"/proc/{pids[role]}/exe")) != digest:
            raise ValueError(f"{role} process does not match its supplied binary SHA-256")
    for role in ("host", "gateway"):
        if Path(os.readlink(f"/proc/{pids[role]}/cwd")).resolve() != root:
            raise ValueError(f"{role} is not running in the instance data directory")
    daemon = control_peer(root / "robot.sock")
    daemon_args = Path(f"/proc/{daemon['pid']}/cmdline").read_bytes().split(b"\0")
    if daemon["pid"] != pids["robotd"] or b"--fake" not in daemon_args or b"--unhealthy" in daemon_args:
        raise ValueError("the control socket is not the expected healthy FakeIo daemon")
    config_path = root / "config.toml"
    config, config_hash = read_toml_with_hash(config_path)
    for section, values in HTTP_CONFIGURATION.items():
        if any(config.get(section, {}).get(key) != value for key, value in values.items()):
            raise ValueError(f"local configuration file has unexpected {section} settings")
    state = await gateway_call(args.port, "runtime")
    if not state.get("thread_id") or not state.get("snapshot_fingerprint"):
        raise ValueError("gateway did not provide a real runtime identity")
    configuration = state.get("configuration")
    limits = state.get("resource_limits")
    maintenance = state.get("maintenance")
    if args.role == "candidate":
        status = state.get("resource_status") or {}
        if (configuration != HTTP_CONFIGURATION or not isinstance(limits, dict)
                or limits.get("active_tasks") != 8 or limits.get("waiting_tasks") != 16
                or status.get("profile") != args.profile or status.get("online_allowed") is not True
                or not isinstance(maintenance, dict)
                or any(type(maintenance.get(key)) is not int for key in ("attempts", "completed", "failures"))):
            raise ValueError("candidate did not expose its loaded limits, resource status and maintenance counters")
        if runtime_deadline_seconds(limits) is None:
            raise ValueError("candidate actual request deadline is unavailable")
        storage_limits = limits.get("storage")
        validate_storage_limits(storage_limits, filesystem)
        if (args.storage_volume_bytes is None or args.storage_backup_bytes is None
                or storage_limits["volume_bytes"] != args.storage_volume_bytes
                or storage_limits["backup_temp_bytes"] != args.storage_backup_bytes):
            raise ValueError("candidate did not load the requested tighter storage limits")
    host_group = cgroup_snapshot(pids["host"])
    gateway_group = cgroup_snapshot(pids["gateway"])
    daemon_group = cgroup_snapshot(pids["robotd"])
    driver_group = cgroup_snapshot(os.getpid())
    if not same_agent_groups(host_group, gateway_group):
        raise ValueError("host and gateway do not share the same resource group")
    isolation = check_isolation(host_group, daemon_group, args.profile)
    check_isolation(host_group, driver_group, args.profile)
    return {"root": root, "port": args.port, "state": state, "pids": pids, "daemon": daemon,
            "deadline_seconds": runtime_deadline_seconds(limits),
            "start_ticks": {role: process_start_ticks(pid) for role, pid in pids.items()},
            "isolation": isolation, "configuration": configuration, "resource_limits": limits,
            "maintenance": maintenance, "fs_nonce": args.fs_nonce, "filesystem_at_start": filesystem,
            "storage_observations": {"ok": 0, "busy": 0},
            "config_file_sha256": config_hash,
            "config_file_settings": HTTP_CONFIGURATION}


async def sample_http_load(instance, role, profile, origin, done, stop, record):
    samples = 0
    due = origin
    while not done.is_set() and not stop.is_set():
        try:
            await asyncio.wait_for(stop.wait(), timeout=max(0.001, due - time.monotonic()))
        except TimeoutError:
            pass
        if done.is_set() or stop.is_set():
            break
        started = time.monotonic()
        if started - due >= 10:
            raise AssertionError("HTTP resource sampler fell at least one interval behind")
        state = await gateway_call(instance["port"], "runtime")
        if state.get("snapshot_fingerprint") != instance["state"]["snapshot_fingerprint"]:
            raise AssertionError("runtime snapshot changed during HTTP load")
        if role == "candidate" and (state.get("configuration") != instance["configuration"]
                or state.get("resource_limits") != instance["resource_limits"]
                or not state.get("resource_status", {}).get("online_allowed")
                or (state.get("maintenance") or {}).get("failures") != instance["maintenance"]["failures"]):
            raise AssertionError("candidate configuration, resource status or maintenance changed unexpectedly")
        processes = {}
        for process_role, pid in instance["pids"].items():
            if process_start_ticks(pid) != instance["start_ticks"][process_role]:
                raise AssertionError(f"{process_role} process identity changed")
            processes[process_role] = process_sample(pid)
            processes[process_role]["open_fds"] = len(list((Path("/proc") / str(pid) / "fd").iterdir()))
        agent = cgroup_snapshot(instance["pids"]["host"])
        control = cgroup_snapshot(instance["pids"]["robotd"])
        if check_isolation(agent, control, profile) != instance["isolation"]:
            raise AssertionError("effective HTTP load isolation changed")
        files = db_sample(instance["root"])
        filesystem = filesystem_sample(instance["root"], instance["fs_nonce"])
        storage = None
        if role == "candidate" and samples % 6 == 0:
            storage = await host_storage_status(instance["port"])
            if storage["status"] == "unavailable":
                raise AssertionError("candidate host storage status is unavailable")
            instance["storage_observations"][storage["status"]] += 1
        instance["last_maintenance"] = state.get("maintenance")
        record({"kind": "http_sample", "monotonic": started, "processes": processes,
                "resource_usage": state.get("resource_usage"), "maintenance": state.get("maintenance"),
                "database_files": files, "filesystem": filesystem, "storage_status": storage,
                "agent_cgroup": agent, "control_cgroup": control,
                "sample_seconds": time.monotonic() - started})
        samples += 1
        due += 10
    return samples


async def run_http_load(args):
    output = new_output(args.output)
    stop = asyncio.Event()
    done = asyncio.Event()
    first_error = []
    summary = {"status": "failed", "passed": False, "role": args.role,
               "storage_execution_evidence": storage_execution_evidence(),
               "workload": "http-microduck-health-600", "profile": args.profile,
               "script_sha256": file_sha256(__file__), "started_wall_ns": time.time_ns()}
    with EvidenceJournal(output) as journal:
        def record(event):
            journal.write(json.dumps({"wall_ns": time.time_ns(), "monotonic_ns": time.monotonic_ns(),
                                      **event}, ensure_ascii=False) + "\n")

        def fail(error, where):
            stop.set()
            if not first_error:
                first_error.append(error)
                record({"kind": "first_error", "where": where, "error": str(error)})

        async def guard(awaitable, where):
            try:
                return await awaitable
            except Exception as error:
                fail(error, where)
                return None

        try:
            summary["manifest_sha256"] = file_sha256(args.manifest)
            summary["lock_sha256"] = file_sha256(args.lock)
            if manifest_lock_sha256(args.manifest) != summary["lock_sha256"]:
                raise ValueError("source manifest and supplied Cargo.lock do not match")
            instance = await http_load_preflight(args)
            summary.update(configuration=instance["configuration"], resource_limits=instance["resource_limits"],
                           maintenance_before=instance["maintenance"], config_file_sha256=instance["config_file_sha256"],
                           config_file_settings=instance["config_file_settings"], isolation=instance["isolation"],
                           pids=instance["pids"], control_binary_sha256=args.robotd_sha256, control_fake=True,
                           binary_sha256={"host": args.host_sha256, "gateway": args.gateway_sha256},
                           snapshot_fingerprint=instance["state"]["snapshot_fingerprint"],
                           filesystem_at_start=instance["filesystem_at_start"])
            origin = time.monotonic()
            wall_origin = time.time_ns()
            record({"kind": "http_load_started", "role": args.role, "pids": instance["pids"],
                    "configuration": instance["configuration"], "resource_limits": instance["resource_limits"],
                    "snapshot_fingerprint": instance["state"]["snapshot_fingerprint"],
                    "maintenance": instance["maintenance"]})
            sampler = asyncio.create_task(guard(sample_http_load(instance, args.role, args.profile,
                                                                origin, done, stop, record), "sampler"))
            arrivals = asyncio.create_task(guard(soak_arrivals("normal", instance, origin, stop, record, fail,
                                                               count=600, interval=1.0), "arrivals"))
            arrival_result = await arrivals
            done.set()
            samples = await sampler
            elapsed = time.monotonic() - origin
            wall_elapsed = (time.time_ns() - wall_origin) / 1_000_000_000
            if first_error:
                raise first_error[0]
            if arrival_result is None or samples is None or samples < 60 or elapsed < 600 or wall_elapsed < 600:
                raise AssertionError(f"HTTP load timing or sampling incomplete: {elapsed}, {wall_elapsed}, {samples}")
            results, ledger = arrival_result
            summary.update(summarize(results, 600, 1.0, elapsed, ledger, instance["deadline_seconds"]))
            rows = db_rows(instance["root"])
            live = {name: counts for name, counts in rows.items()
                    if not any("backup" in part.lower() for part in Path(name).parts)}
            if (not live or any("error" in counts for counts in live.values())
                    or not any("runtime_requests" in counts for counts in live.values())
                    or not any("graph_runs" in counts for counts in live.values())):
                raise AssertionError(f"live HTTP load database row sampling failed: {live}")
            summary.update(wall_elapsed_seconds=wall_elapsed, resource_samples=samples,
                           maintenance_after=instance.get("last_maintenance"), database_rows=rows,
                           filesystem_at_end=filesystem_sample(instance["root"], instance["fs_nonce"]))
            if args.role == "candidate":
                final_storage = await host_storage_status(instance["port"])
                if final_storage["status"] == "unavailable":
                    raise AssertionError("candidate final storage status is unavailable")
                instance["storage_observations"][final_storage["status"]] += 1
                if not instance["storage_observations"]["ok"]:
                    raise AssertionError("candidate never returned actual storage status")
                summary.update(storage_status_at_end=final_storage,
                               storage_observations=instance["storage_observations"])
            else:
                summary.update(storage_status_at_end=None, storage_observations=None)
            if not summary["passed"] or summary["max_schedule_lag_seconds"] >= 1:
                raise AssertionError("HTTP load did not meet its admission or scheduling threshold")
            summary["status"] = "passed"
        except Exception as error:
            fail(error, "HTTP load")
            summary["status"] = "failed"
            summary["passed"] = False
            summary["error"] = str(first_error[0])
        finally:
            done.set()
            stop.set()
            summary["ended_wall_ns"] = time.time_ns()
            summary["event_uncompressed_bytes"] = journal.uncompressed_bytes
    trace = output / "events.jsonl.gz"
    summary["event_evidence_bytes"] = trace.stat().st_size
    summary["trace_sha256"] = file_sha256(trace)
    write_summary(output, summary)
    print(json.dumps(summary, ensure_ascii=False))
    return 0 if summary["passed"] else 1


async def run_soak1h(args):
    output = new_output(args.output)
    stop = asyncio.Event()
    done = asyncio.Event()
    first_error = []
    summary = {"status": "failed", "passed": False, "profile": args.profile,
               "storage_execution_evidence": storage_execution_evidence(),
               "script_sha256": file_sha256(__file__), "started_wall_ns": time.time_ns(),
               "duration_seconds": 3600, "interval_seconds": 1,
               "source": "prestarted Rust host and gateway with FakeIo daemon",
               "scope": "slow subscriber and snapshot resync; TCP backpressure is not proven"}
    with EvidenceJournal(output) as journal:
        def record(event):
            journal.write(json.dumps({"wall_ns": time.time_ns(), "monotonic_ns": time.monotonic_ns(),
                                      **event}, ensure_ascii=False) + "\n")

        def fail(error, where):
            stop.set()
            if not first_error:
                first_error.append(error)
                record({"kind": "first_error", "where": where, "error": str(error)})

        async def guard(awaitable, where):
            try:
                return await awaitable
            except Exception as error:
                fail(error, where)
                return None

        try:
            summary["manifest_sha256"] = file_sha256(args.manifest)
            summary["lock_sha256"] = file_sha256(args.lock)
            if manifest_lock_sha256(args.manifest) != summary["lock_sha256"]:
                raise ValueError("source manifest and supplied Cargo.lock do not match")
            instances, model_before = await soak_preflight(args)
            summary["configuration"] = {name: value["state"]["configuration"] for name, value in instances.items()}
            summary["resource_limits"] = {name: value["state"]["resource_limits"] for name, value in instances.items()}
            summary["pids"] = {name: value["pids"] for name, value in instances.items()}
            summary["binary_sha256"] = {"host": args.host_sha256, "gateway": args.gateway_sha256,
                                         "robotd": args.robotd_sha256}
            summary["isolation"] = {name: value["isolation"] for name, value in instances.items()}
            origin = time.monotonic()
            wall_origin = time.time_ns()
            record({"kind": "soak_started", "instances": summary["pids"], "configuration": summary["configuration"],
                    "model": model_before})
            sampler = asyncio.create_task(guard(sample_soak(instances, args.model_port, args.profile,
                                                           origin, done, stop, record), "sampler"))
            arrivals = {name: asyncio.create_task(guard(soak_arrivals(name, value, origin, stop, record, fail),
                                                        f"{name} arrivals"))
                        for name, value in instances.items()}
            streams = {name: asyncio.create_task(guard(soak_slow_streams(name, value, origin, stop, record),
                                                       f"{name} slow SSE"))
                       for name, value in instances.items()}
            await asyncio.gather(*arrivals.values(), *streams.values())
            done.set()
            samples = await sampler
            elapsed = time.monotonic() - origin
            wall_elapsed = (time.time_ns() - wall_origin) / 1_000_000_000
            summary.update(elapsed_seconds=elapsed, wall_elapsed_seconds=wall_elapsed,
                           resource_samples=samples)
            if first_error:
                raise first_error[0]
            if elapsed < 3600 or wall_elapsed < 3600 or samples is None or samples < 360:
                raise AssertionError(f"one-hour timing or sampling incomplete: {elapsed}, {wall_elapsed}, {samples}")
            model_after = await asyncio.to_thread(model_status, args.model_port)
            summary["instances"] = {}
            for name, instance in instances.items():
                results, ledger = arrivals[name].result()
                result = summarize(results, 3600, 1.0, elapsed, ledger, instance["deadline_seconds"])
                slow = streams[name].result()
                maintenance = instance.get("last_maintenance", {})
                initial = instance["state"]["maintenance"]
                rows = db_rows(instance["root"])
                live = check_live_rows(rows)
                final_storage = await host_storage_status(instance["port"])
                if final_storage["status"] == "unavailable":
                    raise AssertionError(f"{name} final host storage status is unavailable")
                instance["storage_observations"][final_storage["status"]] += 1
                if (not result["passed"] or result["max_schedule_lag_seconds"] >= 1
                        or len(slow) != 60 or maintenance.get("completed", 0) <= initial["completed"]
                        or maintenance.get("failures") != initial["failures"]
                        or not instance["storage_observations"]["ok"]
                        or model_after["started"][name] - model_before["started"][name] != len(slow)
                        or model_after["finished"][name] - model_before["finished"][name] != len(slow)):
                    raise AssertionError(f"{name} load, slow stream, model or maintenance check failed")
                summary["instances"][name] = {"requests": result, "slow_streams": len(slow),
                                                "maintenance_before": initial, "maintenance_after": maintenance,
                                                "database_rows": rows, "live_database_rows": live,
                                                "filesystem_at_start": instance["filesystem_at_start"],
                                                "filesystem_at_end": filesystem_sample(instance["root"], instance["fs_nonce"]),
                                                "storage_observations": instance["storage_observations"],
                                                "storage_status_at_end": final_storage}
            if model_after.get("failures") != model_before.get("failures"):
                raise AssertionError(f"controlled model failed: {model_after}")
            summary.update(status="passed", passed=True, model_before=model_before, model_after=model_after)
        except Exception as error:
            fail(error, "one-hour run")
            summary["error"] = str(first_error[0])
        finally:
            done.set()
            stop.set()
            summary["ended_wall_ns"] = time.time_ns()
            summary["event_evidence_bytes"] = journal.bytes_written
            summary["event_uncompressed_bytes"] = journal.uncompressed_bytes
            summary["subprocess_evidence_bytes"] = journal.external_bytes
    trace = output / "events.jsonl.gz"
    summary["event_evidence_bytes"] = trace.stat().st_size
    summary["trace_sha256"] = file_sha256(trace)
    write_summary(output, summary)
    print(json.dumps(summary, ensure_ascii=False))
    return 0 if summary["passed"] else 1


async def run_probe(args):
    binary = Path(args.binary).resolve(strict=True)
    launcher = json.loads(args.launcher_json)
    if not isinstance(launcher, list) or any(not isinstance(part, str) or not part for part in launcher):
        raise ValueError("launcher must be a JSON array of nonempty strings")
    if bool(args.control_socket) != bool(args.control_sha256):
        raise ValueError("control socket and daemon hash must be supplied together")
    if args.command in ("load", "recovery24") and (not args.manifest or not args.lock or not args.control_socket or not args.control_sha256):
        raise ValueError("load and recovery24 require a frozen source manifest, lock file, control socket and daemon hash")
    if args.control_sha256 and (len(args.control_sha256) != 64 or any(c not in "0123456789abcdef" for c in args.control_sha256)):
        raise ValueError("control daemon hash must be a lowercase SHA-256")
    manifest_sha = file_sha256(args.manifest) if args.manifest else None
    lock_path = args.lock or REPO / "Cargo.lock"
    lock_sha = file_sha256(lock_path)
    if args.command in ("load", "recovery24"):
        if manifest_lock_sha256(args.manifest) != lock_sha:
            raise ValueError("source manifest and supplied Cargo.lock do not match")
    binary_sha = file_sha256(binary)
    output = new_output(args.output)
    data_root = (Path(args.data_root).resolve() if args.data_root else output / "probe-data")
    started_wall = time.time_ns()
    with EvidenceJournal(output, compact=args.command in ("load", "recovery24")) as journal:
        first_error_written = False
        progress_at = time.monotonic()
        finished_requests = 0
        def record(event):
            nonlocal first_error_written, progress_at, finished_requests
            if event.get("kind") == "first_error":
                if first_error_written:
                    return
                first_error_written = True
            if event.get("kind") == "request":
                finished_requests += 1
            journal.write(json.dumps({"wall_ns": time.time_ns(), "monotonic_ns": time.monotonic_ns(),
                                      **event}, ensure_ascii=False) + "\n")
            journal.flush()
            if event.get("kind") == "resource_sample" and time.monotonic() - progress_at >= 60:
                progress_at = time.monotonic()
                print(json.dumps({"progress": "running", "request_outcomes": finished_requests,
                                  "rss_bytes": event["process"]["rss_bytes"],
                                  "admission": event["admission"]}), flush=True)
        summary = {"status": "failed", "started_wall_ns": started_wall, "binary_sha256": binary_sha,
                   "storage_execution_evidence": storage_execution_evidence(),
                   "manifest_path": str(args.manifest) if args.manifest else None,
                   "manifest_sha256": manifest_sha, "lock_path": str(lock_path),
                   "lock_sha256": lock_sha,
                   "script_sha256": file_sha256(__file__),
                   "clock_resolution_seconds": time.get_clock_info("monotonic").resolution,
                   "launcher": launcher, "driver_cgroup": cgroup_snapshot(os.getpid())}
        client = None
        client_holder = []
        try:
            if data_root == TEMP_ROOT or TEMP_ROOT not in data_root.parents or data_root.exists() or not data_root.parent.is_dir():
                raise ValueError("probe data root must be a new directory inside .tmp")
            if args.command in ("load", "recovery24"):
                if (not args.data_root or not args.fs_nonce or args.storage_volume_bytes is None
                        or args.storage_backup_bytes is None):
                    raise ValueError("formal probe load needs an actor filesystem, nonce and explicit storage limits")
                if os.stat(output).st_dev == os.stat(data_root.parent).st_dev:
                    raise ValueError("probe trace must be outside the actor filesystem")
                filesystem_sample(data_root.parent, args.fs_nonce)
            client = await ProbeClient.launch(binary, data_root, journal, launcher,
                                               binary_sha256=binary_sha,
                                               agent_container_id=args.agent_container_id, stderr_dir=output)
            client_holder.append(client)
            limits = client.ready.result().get("resource_limits")
            deadline_seconds = runtime_deadline_seconds(limits)
            if args.command in ("smoke", "load", "recovery24") and deadline_seconds is None:
                raise ValueError("probe actual request deadline is unavailable")
            summary.update({"probe_pid": client.probe_pid, "launcher_pid": client.process.pid,
                            "agent_container_id": client.agent_container_id,
                            "probe_cgroup": cgroup_snapshot(client.probe_pid),
                            "configuration": client.ready.result()["configuration"],
                            "snapshot_fingerprint": client.ready.result()["fingerprint"],
                            "restart_state_at_start": client.ready.result()["restart_state"],
                            "storage_limits": client.ready.result()["storage_limits"], "resource_limits": limits})
            if args.command in ("load", "recovery24"):
                filesystem = filesystem_sample(data_root, args.fs_nonce)
                limits = summary["storage_limits"]
                validate_storage_limits(limits, filesystem)
                if (limits["volume_bytes"] != args.storage_volume_bytes
                        or limits["backup_temp_bytes"] != args.storage_backup_bytes):
                    raise ValueError("probe did not load the requested tighter storage limits")
                summary["filesystem_at_start"] = filesystem
            if args.command in ("load", "recovery24") or args.control_socket:
                live_executable = Path(f"/proc/{client.probe_pid}/exe")
                if file_sha256(live_executable) != binary_sha:
                    raise ValueError("ready PID is not the measured probe executable")
                summary["control_peer"] = control_peer(args.control_socket)
                control_pid = summary["control_peer"]["pid"]
                summary["control_binary_sha256"] = file_sha256(Path(f"/proc/{control_pid}/exe"))
                if summary["control_binary_sha256"] != args.control_sha256:
                    raise ValueError("control peer executable hash does not match the frozen daemon")
                control_args = Path(f"/proc/{control_pid}/cmdline").read_bytes().split(b"\0")
                if b"--fake" not in control_args:
                    raise ValueError("control peer was not started with --fake")
                summary["control_fake"] = True
                summary["control_cgroup"] = cgroup_snapshot(control_pid)
                summary["isolation"] = check_isolation(summary["probe_cgroup"], summary["control_cgroup"], args.profile)
                check_isolation(summary["probe_cgroup"], summary["driver_cgroup"], args.profile)
                summary["profile"] = args.profile
            if summary["configuration"] != PROBE_CONFIGURATION:
                raise AssertionError(f"unexpected loaded configuration: {summary['configuration']}")
            summary["initial_resources"] = await client.call("resources")
            if summary["initial_resources"] != {"active": 0, "waiting": 0,
                                                 "available_active": 8, "available_waiting": 16}:
                raise AssertionError(f"unexpected admission limits: {summary['initial_resources']}")
            if args.command == "voice":
                summary["voice"] = await voice_check(client)
                summary["passed"] = True
            elif args.command == "overload":
                summary["overload"] = await overload_check(client, record)
                summary["passed"] = True
            elif args.command == "recovery":
                summary["recovery"] = await recovery_cycle(client, 0, args.fixture, record,
                                                            interrupt_stability=True)
                summary["passed"] = True
            elif args.command == "restart":
                summary["restart"], client = await restart_check(client, binary, output, journal, launcher, args.fixture, record)
                client_holder[0] = client
                summary["passed"] = True
            elif args.command == "recovery24":
                summary["recovery24"] = await recovery_24_hours(client_holder, binary, output, journal, launcher,
                                                               control_pid, args.profile, summary["isolation"], record,
                                                               args.fs_nonce)
                mark_recovery24_scope(summary)
            else:
                count, interval = (600, 1.0) if args.command == "load" else (3, 0.01)
                if args.command == "load":
                    results, elapsed, samples, rows, storage_observations, ledger = await measured_load(
                        client, data_root, control_pid, args.profile, summary["isolation"], record,
                        args.fs_nonce, deadline_seconds)
                    summary["resource_samples"] = samples
                    summary["storage_observations"] = storage_observations
                    summary["final_database_rows"] = rows
                else:
                    results, elapsed, ledger = await open_loop(client, count, interval, record, deadline_seconds)
                summary.update(summarize(results, count, interval, elapsed, ledger, deadline_seconds))
                if args.command == "load" and summary["max_schedule_lag_seconds"] >= interval:
                    raise AssertionError("load generator fell at least one full interval behind")
            if summary["status"] != "unverified":
                summary["status"] = "passed" if summary.get("passed") else "failed"
        except Exception as error:
            summary["error"] = str(error)
            summary["passed"] = False
            record({"kind": "first_error", "error": str(error)})
        finally:
            if client_holder:
                client = client_holder[0]
            try:
                if client is not None:
                    await client.close()
            except Exception as error:
                summary["status"] = "failed"
                summary["passed"] = False
                summary.setdefault("error", str(error))
                record({"kind": "first_error", "error": str(error)})
            if client is not None:
                try:
                    effects = {}
                    for name in ("effects-queryable.ndjson", "effects-unqueryable.ndjson"):
                        path = data_root / name
                        effects[name] = effect_log_summary(path)
                    summary["effect_logs_after_exit"] = effects
                    summary["database_files_after_exit"] = db_sample(data_root)
                except Exception as error:
                    summary["status"] = "failed"
                    summary["passed"] = False
                    summary.setdefault("error", str(error))
                    record({"kind": "first_error", "error": str(error)})
            summary["poll_statistics"] = journal.polls
            try:
                record({"kind": "poll_statistics", "polls": journal.polls})
            except EvidenceLimitError as error:
                summary["status"] = "failed"
                summary["passed"] = False
                summary.setdefault("error", str(error))
            summary["event_evidence_bytes"] = journal.bytes_written
            summary["event_uncompressed_bytes"] = journal.uncompressed_bytes
            summary["subprocess_evidence_bytes"] = journal.external_bytes
            summary["ended_wall_ns"] = time.time_ns()
    trace = output / "events.jsonl.gz"
    summary["event_evidence_bytes"] = trace.stat().st_size
    summary["trace_sha256"] = file_sha256(trace)
    write_summary(output, summary)
    print(json.dumps(summary, ensure_ascii=False))
    return 0 if summary["status"] == "passed" else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("smoke", "load", "voice", "overload", "recovery", "restart", "recovery24"):
        sub = commands.add_parser(name)
        sub.add_argument("--binary", required=True, help="compiled Rust resource_probe executable")
        sub.add_argument("--output", required=True, help="new directory under .tmp; parent must exist")
        sub.add_argument("--data-root", type=Path, help="new actor directory under a verified filesystem")
        sub.add_argument("--fs-nonce", help="nonce of the actor ext4 filesystem")
        sub.add_argument("--storage-volume-bytes", type=int)
        sub.add_argument("--storage-backup-bytes", type=int)
        sub.add_argument("--launcher-json", default="[]", help="JSON array of exec-style cgroup launcher arguments")
        sub.add_argument("--agent-container-id", help="full Docker ID when launcher PID differs from the probe PID")
        sub.add_argument("--manifest", type=Path, help="frozen source manifest; required for load")
        sub.add_argument("--lock", type=Path, help="frozen Cargo.lock; required for load")
        sub.add_argument("--control-socket", type=Path, help="local control Unix socket; required for load")
        sub.add_argument("--control-sha256", help="frozen control daemon SHA-256; required for load")
        sub.add_argument("--profile", choices=("full", "restricted"), default="full")
        if name in ("recovery", "restart"):
            sub.add_argument("--fixture", choices=("queryable", "unqueryable"),
                             default="queryable" if name == "recovery" else "unqueryable")
    compare = commands.add_parser("compare")
    compare.add_argument("--baseline", nargs=3, required=True, type=Path)
    compare.add_argument("--candidate", nargs=3, required=True, type=Path)
    compare_http = commands.add_parser("compare-http")
    compare_http.add_argument("--baseline", nargs=3, required=True, type=Path)
    compare_http.add_argument("--candidate", nargs=3, required=True, type=Path)
    http_load = commands.add_parser("http600")
    http_load.add_argument("--role", required=True, choices=("baseline", "candidate"))
    http_load.add_argument("--pids-json", required=True, type=Path)
    http_load.add_argument("--data-root", required=True, type=Path)
    http_load.add_argument("--port", required=True, type=int)
    http_load.add_argument("--host-sha256", required=True)
    http_load.add_argument("--gateway-sha256", required=True)
    http_load.add_argument("--robotd-sha256", required=True)
    http_load.add_argument("--manifest", required=True, type=Path)
    http_load.add_argument("--lock", required=True, type=Path)
    http_load.add_argument("--profile", required=True, choices=("full", "restricted"))
    http_load.add_argument("--fs-nonce", required=True)
    http_load.add_argument("--storage-volume-bytes", type=int)
    http_load.add_argument("--storage-backup-bytes", type=int)
    http_load.add_argument("--output", required=True)
    model = commands.add_parser("model-stub")
    model.add_argument("--port", required=True, type=int)
    model.add_argument("--output", required=True)
    soak = commands.add_parser("soak1h")
    soak.add_argument("--pids-json", required=True, type=Path)
    soak.add_argument("--data-root", required=True, type=Path)
    soak.add_argument("--normal-port", required=True, type=int)
    soak.add_argument("--unhealthy-port", required=True, type=int)
    soak.add_argument("--model-port", required=True, type=int)
    soak.add_argument("--host-sha256", required=True)
    soak.add_argument("--gateway-sha256", required=True)
    soak.add_argument("--robotd-sha256", required=True)
    soak.add_argument("--manifest", required=True, type=Path)
    soak.add_argument("--lock", required=True, type=Path)
    soak.add_argument("--profile", required=True, choices=("full", "restricted"))
    soak.add_argument("--normal-fs-nonce", required=True)
    soak.add_argument("--unhealthy-fs-nonce", required=True)
    soak.add_argument("--storage-volume-bytes", required=True, type=int)
    soak.add_argument("--storage-backup-bytes", required=True, type=int)
    soak.add_argument("--output", required=True)
    args = parser.parse_args()
    if args.command == "model-stub":
        run_model_stub(args.port, args.output)
        return 0
    if args.command == "soak1h":
        return asyncio.run(run_soak1h(args))
    if args.command == "http600":
        return asyncio.run(run_http_load(args))
    if args.command in ("compare", "compare-http"):
        read = lambda paths: [read_comparison_run(path, args.command == "compare-http") for path in paths]
        compare_function = compare_pairs if args.command == "compare" else compare_http_pairs
        result = compare_function(read(args.baseline), read(args.candidate))
        print(json.dumps(result, ensure_ascii=False, indent=2))
        return 0 if result["passed"] else 1
    return asyncio.run(run_probe(args))


if __name__ == "__main__":
    raise SystemExit(main())
