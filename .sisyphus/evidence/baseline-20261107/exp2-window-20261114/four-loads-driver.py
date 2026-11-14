import json, os, subprocess, sys, time
probe, actor, state_dir = sys.argv[1], sys.argv[2], sys.argv[3]
hold_seconds = int(sys.argv[4])
proc = subprocess.Popen([probe, actor], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                        text=True, bufsize=1, cwd=state_dir)
def read_reply():
    line = proc.stdout.readline()
    if not line:
        raise SystemExit("probe stdout closed")
    return json.loads(line)
# 探针启动即主动输出一行 ready 横幅（id=0）；不消费会让请求-应答整体错位一格。
banner = read_reply()
if not (banner.get("ok") and isinstance(banner.get("result"), dict) and banner["result"].get("ready")):
    raise SystemExit(f"unexpected probe startup banner: {banner}")
next_id = 0
def call(op, **fields):
    global next_id
    next_id += 1
    my_id = next_id
    proc.stdin.write(json.dumps({"id": my_id, "op": op, **fields}) + "\n")
    proc.stdin.flush()
    while True:  # 探针并发处理请求、应答乱序完成（实测 id=4 先于 id=3 返回），必须按 id 匹配
        reply = read_reply()
        if reply.get("id") == my_id:
            return reply
def ok(reply):
    if not reply.get("ok"):
        raise SystemExit(f"{reply}")
    return reply["result"]
state = {"slow_sse_registered": False, "writes_acked": 0, "pcm_full_rejected": 0, "errors": []}
try:
    # 写腿先行（探针初始 held=false）：10 条写落定 completed_pending_ack 并 ack。
    for i in range(10):
        run = ok(call("start", request_id=f"load-write-{i}", message="resource test"))
        deadline = time.monotonic() + 30
        while True:
            snap = ok(call("snapshot", run_id=run["run_id"]))
            if snap["state"] in ("completed_pending_ack", "completed", "failed", "cancelled"):
                break
            if time.monotonic() > deadline:
                raise SystemExit(f"write run {run['run_id']} did not settle: {snap}")
            time.sleep(0.05)
        if snap["state"] == "completed_pending_ack":
            ok(call("ack", run_id=run["run_id"]))
            state["writes_acked"] += 1
    # 挂流：hold 后 2 条 SSE 进入模型并挂起；轮询 model_state 直到 entered-finished>=2 真实登记。
    ok(call("model_hold", held=True))
    stalled = [ok(call("start", request_id=f"load-sse-{i}", message="resource test")) for i in range(2)]
    deadline = time.monotonic() + 30
    while True:
        ms = ok(call("model_state"))
        if ms["entered"] - ms["finished"] >= 2:
            break
        if time.monotonic() > deadline:
            raise SystemExit(f"sse legs never entered the held model: {ms}")
        time.sleep(0.25)
    state["slow_sse_registered"] = ms["entered"] - ms["finished"] >= 2
    ok(call("voice_begin", turn_id=1))
    for seq in range(1, 4097):
        reply = call("voice_frame", turn_id=1, sequence=seq, age_ms=0, lifetime_ms=5000,
                     duration_ms=20, payload="x" * 640)  # 16 kHz/16bit/单声道 20ms = 640 字节
        if not reply.get("ok"):
            state["pcm_full_rejected"] += 1
            break
    state["active"] = (state["slow_sse_registered"] and state["writes_acked"] == 10
                       and state["pcm_full_rejected"] >= 1)
    with open(os.path.join(state_dir, "loads-active.json"), "w") as fh:
        json.dump(state, fh)
    stop_file = os.path.join(state_dir, "loads-stop")
    end = time.monotonic() + hold_seconds
    while time.monotonic() < end and not os.path.exists(stop_file):
        time.sleep(0.5)
    # 取消观测（设计书 §7.1，2026-11-14）：只增加记录，不改取消语义——cancel 仍不检查 ok，
    # 五时刻关联=取消前快照、取消发送、完整原始应答、资源计数、释放后最终查询。
    observations = []
    resources_pre = call("resources")
    for run in stalled:
        pre = call("snapshot", run_id=run["run_id"])
        reply = call("cancel", run_id=run["run_id"])
        observations.append({"phase": "cancel", "ts": time.time(), "run_id": run["run_id"],
                             "pre_snapshot": pre, "cancel_reply": reply})
    obs_path = os.path.join(state_dir, "cancel-observations.json")
    with open(obs_path, "w") as fh:  # 取消应答先落盘：release 阶段若失败也不丢
        json.dump({"resources_pre": resources_pre, "observations": observations},
                  fh, indent=1, ensure_ascii=False)
    mh_reply = call("model_hold", held=False)
    ok(mh_reply)
    vf_reply = call("voice_finish", turn_id=1)
    if not vf_reply.get("ok"):
        state["errors"].append("voice_finish rejected (队列满时的预期路径之一)")
    resources_post = call("resources")
    for run in stalled:
        final = call("snapshot", run_id=run["run_id"])
        observations.append({"phase": "post_release", "ts": time.time(), "run_id": run["run_id"],
                             "final_snapshot": final})
    with open(obs_path, "w") as fh:  # release 后补写完整版（资源计数与最终查询）
        json.dump({"resources_pre": resources_pre, "resources_post": resources_post,
                   "model_hold_release_reply": mh_reply, "voice_finish_reply": vf_reply,
                   "observations": observations}, fh, indent=1, ensure_ascii=False)
    state["loads"] = "done"
    with open(os.path.join(state_dir, "loads-done.json"), "w") as fh:
        json.dump(state, fh)
finally:
    proc.terminate()
