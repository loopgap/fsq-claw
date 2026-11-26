import argparse
import base64
import contextlib
import json
import os
import pathlib
import random
import struct
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.request
import uuid
import zlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import openai_bridge


SMOKE_TOKEN = "smoke-test-token"


class Model(BaseHTTPRequestHandler):
    calls = 0
    requests = []
    cancelled = threading.Event()

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        Model.calls += 1
        assert len(Model.requests) < 16, "model fixture exceeded its request bound"
        Model.requests.append(body)
        content = body["messages"][-1]["content"]
        text = content if isinstance(content, str) else content["text"]
        if text == "wait for provider cancellation":
            self.connection.settimeout(5)
            assert self.connection.recv(1) == b"", "gateway did not close the timed-out upstream"
            Model.cancelled.set()
            return
        if text == "empty model result":
            response = {"content": "", "finish_reason": "stop"}
        elif text == "wrong model protocol":
            response = {"choices": [{"message": {"content": "wrong envelope"}}]}
        else:
            cache = openai_bridge.OutputCache()
            projected = openai_bridge.to_responses(body, cache)
            assert projected["max_output_tokens"] == 512, projected
            answer = {
                "exercise gateway": "model socket reached",
                "plan a Microduck inspection": "Observe, choose a bounded intent, observe again, then stop.",
                "inspect the synthetic image": "synthetic image received",
            }[text]
            response = openai_bridge.from_responses({"status": "completed", "output": [{
                "type": "message", "role": "assistant", "status": "completed",
                "content": [{"type": "output_text", "text": answer}],
            }]}, cache)
        result = json.dumps(response).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(result)))
        self.end_headers()
        self.wfile.write(result)


@contextlib.contextmanager
def start(args, cwd, env=None):
    with subprocess.Popen(args, cwd=cwd, env=env) as process:
        try:
            yield process
        finally:
            process.terminate()
            try:
                process.wait(timeout=15)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()


def ready(check, process):
    for _ in range(200):
        assert process.poll() is None, f"process exited with {process.returncode}"
        try:
            if result := check():
                return result
        except OSError:
            pass
        time.sleep(0.05)
    raise RuntimeError("service readiness timed out")


def http(path, data=None, token=None, method=None, port=18585):
    token = SMOKE_TOKEN if token is None else token
    body = None if data is None else json.dumps(data).encode()
    request = urllib.request.Request(
        f"http://127.0.0.1:{port}/v1/" + path,
        data=body,
        method=method,
        headers={"Authorization": "Bearer " + token, "Content-Type": "application/json"},
    )
    return urllib.request.urlopen(request, timeout=15)


def runtime(port=18585):
    with http("runtime", port=port) as response:
        return json.load(response)


def run(message, verify, port=18585, *, input_parts=None, expected_error=None):
    state = runtime(port)
    command = {
        "thread_id": state["thread_id"],
        "request_id": "test-" + uuid.uuid4().hex,
        "user_message": message,
        "snapshot_fingerprint": state["snapshot_fingerprint"],
        "agent_id": None,
    }
    if input_parts is not None:
        command["input_parts"] = input_parts
    with http("runs", command, port=port) as response:
        accepted = json.load(response)
    run_id = accepted["run_id"]
    with http(f"runs/{run_id}", port=port) as response:
        identity = json.load(response)
    assert identity["run_id"] == run_id
    assert identity["request_id"] == command["request_id"] and identity["thread_id"] == command["thread_id"]
    with http(f"runs/{run_id}/events", port=port) as response:
        assert response.headers["Content-Type"].startswith("text/event-stream")
        events = []
        event_bytes = 0
        for line in response:
            if line.startswith(b"data: "):
                event_bytes += len(line)
                assert event_bytes <= 2 * 1024 * 1024 and len(events) < 512, "event proof exceeded its bound"
                events.append(json.loads(line[6:]))
    assert events, "SSE stream contained no events"
    assert all(current["sequence"] >= previous["sequence"] for previous,current in zip(events,events[1:]))
    terminal = "failed" if expected_error else "completed_pending_ack"
    assert events[-1]["state"] == terminal, events[-1]
    with http(f"runs/{run_id}", port=port) as response:
        snapshot = json.load(response)
    for event in events + [snapshot]:
        for key in ("run_id", "request_id", "thread_id", "trace_id", "snapshot_fingerprint"):
            assert event[key] == identity[key], (key, event)
    assert snapshot["state"] == events[-1]["state"]
    assert snapshot["sequence"] >= events[-1]["sequence"]
    if expected_error:
        assert snapshot["error"]["code"] == expected_error, snapshot
        content = snapshot["error"]["code"]
    else:
        content = final_assistant_text(snapshot)
        verify(content)
        with http(f"runs/{run_id}/ack", method="POST", port=port) as response:
            assert response.status < 300
        with http(f"runs/{run_id}", port=port) as response:
            acknowledged = json.load(response)
        assert acknowledged["state"] == "completed" and not acknowledged.get("error"), acknowledged
        assert acknowledged["sequence"] >= snapshot["sequence"], acknowledged
        for key in ("run_id", "request_id", "thread_id", "trace_id", "snapshot_fingerprint"):
            assert acknowledged[key] == identity[key], (key, acknowledged)
    model_calls = Model.calls
    with http("runs", command, port=port) as response:
        replay = json.load(response)
    assert replay["run_id"] == run_id and replay["replay"]
    assert Model.calls == model_calls, "replay called the model again"
    print(f"{message!r} yielded {content!r}; SSE, ACK and replay verified")
    return command, run_id


def final_assistant_text(snapshot):
    assert snapshot["state"] == "completed_pending_ack" and not snapshot.get("error"), snapshot
    assert snapshot["messages"], "completed Agent reply contained no message"
    assistant = snapshot["messages"][-1]
    assert assistant["role"] == "Assistant", assistant
    content = assistant["content"]
    assert isinstance(content, str) and content.strip(), "completed Agent reply was empty"
    return content


def image_input(side):
    rng = random.Random(0)
    rows = b"".join(b"\0" + rng.randbytes(side * 3) for _ in range(side))

    def chunk(kind, data):
        return struct.pack("!I", len(data)) + kind + data + struct.pack("!I", zlib.crc32(kind + data))

    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack("!IIBBBBB", side, side, 8, 2, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b"")
    return {"type": "image_base64", "media_type": "image/png",
            "data": base64.b64encode(png).decode("ascii"), "detail": "low"}


def verify_user_input(request, message, parts):
    assert not request.get("input_parts"), "persistent user input was also sent through the legacy field"
    latest = request["messages"][-1]
    assert latest["role"] == "User", latest
    content = latest["content"]
    if isinstance(content, str):
        assert content == message and not parts, content
        return
    assert content["type"] == "user", content
    text = content["text"] + "".join(part["text"] for part in content["parts"] if part["type"] == "text")
    images = [part for part in content["parts"] if part["type"] != "text"]
    assert text == message and images == (parts or []), content


def configure(directory, *, stream=False):
    def quoted(relative):
        return json.dumps(str(directory / relative))

    (directory / "config.toml").write_text(
        '[agent]\nmodel="gpt-6.1-sol"\nstream=' + str(stream).lower()
        + '\nmax_tokens=512\ncontext_window=32768\nrequest_timeout_secs=2\n'
        + '[workspace]\nroot=' + quoted("") + '\nmemory_dir=' + quoted("runtime")
        + '\nlogs_dir=' + quoted("logs") + '\ntemp_dir=' + quoted("tmp")
        + '\n[memory]\npath=' + quoted("runtime/memory.db") + '\n'
    )


def smoke_agent(root, claw, gateway, robot_socket):
    """Run the actual host/gateway in an already constrained group beside a separate FakeIo daemon."""
    global SMOKE_TOKEN
    SMOKE_TOKEN = "smoke-" + uuid.uuid4().hex
    for stream in (False, True):
        directory = root / ("stream" if stream else "chat")
        directory.mkdir(mode=0o700)
        configure(directory, stream=stream)
        Model.calls, Model.requests = 0, []
        Model.cancelled.clear()
        with ThreadingHTTPServer(("127.0.0.1", 0), Model) as model:
            worker = threading.Thread(target=model.serve_forever, daemon=True)
            worker.start()
            env = dict(os.environ, FSQ_GATEWAY_SOCKET=str(directory / "claw.sock"),
                       FSQ_GATEWAY_PRINCIPAL="smoke", FSQ_GATEWAY_TOKEN=SMOKE_TOKEN,
                       FSQ_GATEWAY_LISTEN="127.0.0.1:18585", FSQ_GATEWAY_MODEL_SOCKET=str(directory / "model.sock"),
                       FSQ_GATEWAY_MODEL_URL=f"http://127.0.0.1:{model.server_port}")
            try:
                with start([gateway], directory, env), start([claw, "serve", "--socket", str(directory / "claw.sock"),
                           "--principal", "smoke", "--microduck-socket", str(robot_socket),
                           "--model-socket", str(directory / "model.sock")], directory, env) as host:
                    state = ready(runtime, host)
                    assert state["resource_status"]["online_allowed"], state["resource_status"]
                    verify_rejected_auth()
                    for message, answer, parts, code in [
                        ("exercise gateway", "model socket reached", None, None),
                        ("plan a Microduck inspection", "Observe, choose a bounded intent, observe again, then stop.", None, None),
                        ("inspect the synthetic image", "synthetic image received", [image_input(64)], None),
                        ("inspect the synthetic image", "synthetic image received", [image_input(128)], None),
                        ("empty model result", None, None, "provider"),
                        ("wrong model protocol", None, None, "provider"),
                        ("wait for provider cancellation", None, None, "resource_limit"),
                    ]:
                        before = Model.calls

                        def verify_answer(content):
                            assert content == answer, content

                        run(message, verify_answer, input_parts=parts, expected_error=code)
                        assert Model.calls == before + 1, "one logical turn called the model more than once"
                        received = Model.requests[-1]
                        assert received["max_tokens"] == 512 and 0 < received["request_timeout_secs"] <= 2
                        verify_user_input(received, message, parts)
                    assert Model.cancelled.wait(5), "provider timeout did not close the local upstream"
                    before = Model.calls
                    for change, status, code in [({"input_parts": [image_input(256)]}, 413, "invalid_request"),
                                                  ({"thread_id": "another-owner"}, 403, "forbidden")]:
                        command = {"thread_id": state["thread_id"], "request_id": uuid.uuid4().hex,
                                   "user_message": "inspect the synthetic image",
                                   "snapshot_fingerprint": state["snapshot_fingerprint"], "agent_id": None, **change}
                        try:
                            http("runs", command)
                        except urllib.error.HTTPError as error:
                            assert error.code == status and json.load(error)["code"] == code
                        else:
                            raise AssertionError("invalid frame or unowned thread was accepted")
                    assert Model.calls == before, "rejected input reached the provider"
                    print(json.dumps({"agent_model_smoke": "passed", "agent_stream": stream,
                                      "model_requests": Model.calls, "max_tokens": 512, "context_window": 32768,
                                      "request_timeout_secs": 2, "synthetic_image_sides": [64, 128],
                                      "rejected_image_side": 256, "resource_status": state["resource_status"]}), flush=True)
            finally:
                model.shutdown()
                worker.join(timeout=5)
                assert not worker.is_alive(), "model fixture did not stop"


def verify_health(content, forced):
    status = json.loads(content)
    assert isinstance(status["healthy"], bool) and isinstance(status["degraded"], bool)
    reason = status["reason"] or ""
    assert ("forced unhealthy" in reason) == forced, status
    assert status["healthy"] is not forced, status


def verify_manifest(manifest):
    assert manifest["reference_api_version"] == 47, manifest
    assert manifest["reference_commit"] == "d13be2c1a2f4b1e0b0e499b08b92f870518b1384", manifest
    assert manifest["health"]["tool"] == "microduck_health", manifest
    assert manifest["health"]["method"] == "robot.health", manifest
    assert manifest["health"]["timeout_ms"] == 2_000, manifest
    assert manifest["health"]["max_response_frame_bytes"] == 16_384, manifest
    assert manifest["motion_available"] is False, manifest
    assert manifest["physical_motion_limits"] is None, manifest
    assert set(manifest["evidence"]) == {"source", "fake_io", "physical"}, manifest


def verify_rejected_auth(port=18585):
    try:
        http("runtime", token="invalid-token", port=port)
    except urllib.error.HTTPError as error:
        assert error.code == 401
    else:
        raise AssertionError("unauthenticated request was accepted")


def smoke_prestarted():
    for index in range(2):
        port = 18585 + index
        verify_rejected_auth(port)
        verify_manifest(runtime(port)["microduck"])
        run("microduck health", lambda content: verify_health(content, bool(index)), port)


def smoke(root, claw, gateway, robotd):
    global SMOKE_TOKEN
    SMOKE_TOKEN = "smoke-" + uuid.uuid4().hex
    Model.calls = 0
    Model.requests = []
    env = dict(os.environ, FSQ_GATEWAY_SOCKET=str(root / "claw.sock"),
               FSQ_GATEWAY_PRINCIPAL="smoke", FSQ_GATEWAY_TOKEN=SMOKE_TOKEN,
               FSQ_GATEWAY_LISTEN="127.0.0.1:18585")
    env["FSQ_RESOURCE_PROFILE"] = "diagnostic"

    for name, flags in [("normal", []), ("unhealthy", ["--unhealthy"])]:
        instance_root = root / name
        instance_root.mkdir(mode=0o700)
        configure(instance_root)
        device = instance_root / f"{name}.sock"
        socket = instance_root / "claw.sock"
        instance_env = {key: val for key, val in env.items() if not key.startswith("FSQ_GATEWAY_MODEL_")}
        instance_env["FSQ_GATEWAY_SOCKET"] = str(socket)
        instance_base = [claw, "serve", "--socket", str(socket), "--principal", "smoke"]
        with start([robotd, "--fake", "--no-policy", "--socket", str(device), *flags], instance_root) as daemon:
            ready(device.exists, daemon)
            with start([gateway], instance_root, instance_env), start(instance_base + ["--microduck-socket", str(device)], instance_root, instance_env) as rust:
                ready(runtime, rust)
                verify_manifest(runtime()["microduck"])
                run("microduck health", lambda content: verify_health(content, bool(flags)))
                state = runtime()
                rejected = {"thread_id":state["thread_id"], "request_id":"blocked-"+uuid.uuid4().hex, "user_message":"exercise gateway", "snapshot_fingerprint":state["snapshot_fingerprint"], "agent_id":None}
                try:
                    http("runs", rejected)
                except urllib.error.HTTPError as error:
                    assert error.code == 503 and json.load(error)["code"] == "unavailable"
                else:
                    raise AssertionError("diagnostic profile accepted an online model request")
                assert Model.calls == 0
                print("diagnostic profile rejected online model; no model call")
            assert not socket.exists(), "graceful shutdown left a socket"


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--prestarted", action="store_true")
    parser.add_argument("--inspection-only", action="store_true", help="compatibility flag for the default diagnostic HTTP smoke")
    parser.add_argument("--agent-robot-socket", type=pathlib.Path,
                        help="test bounded model/vision turns with an already isolated FakeIo daemon and real OS group limits")
    parser.add_argument("claw", nargs="?")
    parser.add_argument("gateway", nargs="?")
    parser.add_argument("robotd", nargs="?")
    args = parser.parse_args()
    binaries = (args.claw, args.gateway, args.robotd)
    if args.agent_robot_socket and (args.prestarted or args.inspection_only or args.robotd or not all(binaries[:2])):
        parser.error("--agent-robot-socket requires claw and gateway only, with a full/restricted resource group")
    if args.prestarted:
        if any(binaries):
            parser.error("--prestarted does not accept binary paths")
        smoke_prestarted()
    else:
        if not args.agent_robot_socket and not all(binaries):
            parser.error("claw, gateway and robotd paths are required")
        holder = tempfile.TemporaryDirectory(prefix="fsq-", delete=False)
        with holder as temporary:
            try:
                if args.agent_robot_socket:
                    smoke_agent(pathlib.Path(temporary), args.claw, args.gateway, args.agent_robot_socket)
                else:
                    smoke(pathlib.Path(temporary), *binaries)
            except urllib.error.HTTPError as error:
                print(json.dumps({"http_status":error.code, "response":error.read(65536).decode("utf-8","replace"), "failure_root":temporary}), flush=True)
                raise
            except Exception:
                print(json.dumps({"failure_root":temporary}), flush=True)
                raise
            else:
                holder.cleanup()
