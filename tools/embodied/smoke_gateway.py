import argparse
import contextlib
import json
import os
import pathlib
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.request
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class Model(BaseHTTPRequestHandler):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert body["messages"][-1]["content"] == "exercise gateway"
        result = json.dumps({"content": "model socket reached", "finish_reason": "stop"}).encode()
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


def http(path, data=None, token="smoke-test-token", method=None, port=18585):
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


def run(message, verify, port=18585):
    state = runtime(port)
    command = {
        "thread_id": state["thread_id"],
        "request_id": "test-" + uuid.uuid4().hex,
        "user_message": message,
        "snapshot_fingerprint": state["snapshot_fingerprint"],
        "agent_id": None,
    }
    with http("runs", command, port=port) as response:
        accepted = json.load(response)
    run_id = accepted["run_id"]
    with http(f"runs/{run_id}/events", port=port) as response:
        assert response.headers["Content-Type"].startswith("text/event-stream")
        events = [json.loads(line[6:]) for line in response if line.startswith(b"data: ")]
    assert events[0]["run_id"] == run_id
    assert events[-1]["state"] == "completed_pending_ack", events[-1]
    with http(f"runs/{run_id}", port=port) as response:
        snapshot = json.load(response)
    assert snapshot["run_id"] == run_id
    assert snapshot["state"] == events[-1]["state"]
    assert snapshot["sequence"] >= events[-1]["sequence"]
    content = snapshot["messages"][-1]["content"]
    verify(content)
    with http(f"runs/{run_id}/ack", method="POST", port=port) as response:
        assert response.status < 300
    with http("runs", command, port=port) as response:
        replay = json.load(response)
    assert replay["run_id"] == run_id and replay["replay"]
    print(f"{message!r} yielded {content!r}; SSE, ACK and replay verified")
    return command, run_id


def verify_model(content):
    assert content == "model socket reached", content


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
    env = dict(os.environ, FSQ_GATEWAY_SOCKET=str(root / "claw.sock"),
               FSQ_GATEWAY_PRINCIPAL="smoke", FSQ_GATEWAY_TOKEN="smoke-test-token",
               FSQ_GATEWAY_LISTEN="127.0.0.1:18585")
    base = [claw, "serve", "--socket", str(root / "claw.sock"), "--principal", "smoke"]
    model = ThreadingHTTPServer(("127.0.0.1", 0), Model)
    threading.Thread(target=model.serve_forever, daemon=True).start()
    env.update(FSQ_GATEWAY_MODEL_SOCKET=str(root / "model.sock"),
               FSQ_GATEWAY_MODEL_URL=f"http://127.0.0.1:{model.server_port}")
    with start([gateway], root, env) as gateway_process, start(base + ["--model-socket", str(root / "model.sock")], root) as rust:
        ready(runtime, rust)
        assert gateway_process.poll() is None
        assert "microduck" not in runtime()
        verify_rejected_auth()
        run("exercise gateway", verify_model)
    assert not (root / "model.sock").exists(), "graceful gateway shutdown left a model socket"
    model.shutdown()
    model.server_close()

    for name, flags in [("normal", []), ("unhealthy", ["--unhealthy"])]:
        device = root / f"{name}.sock"
        socket = root / "claw.sock"
        with start([robotd, "--fake", "--no-policy", "--socket", str(device), *flags], root) as daemon:
            ready(device.exists, daemon)
            with start([gateway], root, {key: val for key, val in env.items() if not key.startswith("FSQ_GATEWAY_MODEL_")}), start(base + ["--microduck-socket", str(device)], root) as rust:
                ready(runtime, rust)
                verify_manifest(runtime()["microduck"])
                run("microduck health", lambda content: verify_health(content, bool(flags)))
            assert not socket.exists(), "graceful shutdown left a socket"


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--prestarted", action="store_true")
    parser.add_argument("claw", nargs="?")
    parser.add_argument("gateway", nargs="?")
    parser.add_argument("robotd", nargs="?")
    args = parser.parse_args()
    binaries = (args.claw, args.gateway, args.robotd)
    if args.prestarted:
        if any(binaries):
            parser.error("--prestarted does not accept binary paths")
        smoke_prestarted()
    else:
        if not all(binaries):
            parser.error("claw, gateway and robotd paths are required")
        with tempfile.TemporaryDirectory(prefix="fsq-") as temporary:
            smoke(pathlib.Path(temporary), *binaries)
