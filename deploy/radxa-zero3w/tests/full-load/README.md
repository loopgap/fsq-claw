# 全功能并发测试 harness（Radxa Zero 3W）

本目录是 2026-11-26 复测时把板上临时脚本沉淀下来的可复现入口。被测服务须预先运行；压测会发送机器人控制命令及 run/ACK，并更新运行时状态，只能在 FakeIo 或已明确授权的设备环境执行。

压测入口不负责安装和启停服务；独立的 `install-binary.sh` 会备份、替换二进制并重启服务，运行前须另行确认部署范围。

## 文件

| 文件 | 作用 |
|---|---|
| `full_load.py` | 编排器 + 六种 worker：camera / npu / onnx / gateway / microduck / agent |
| `agent_probe.py` | 单点 agent 准入与预算探针：`GET /v1/runtime`、N 路并发 `POST /v1/runs`、轮询终态 |
| `microduck_agent_probe.py` | agent 控制路径探针：分离租约过期与观测过期，报告每个租约内的接受数 |
| `install-binary.sh` | 板上二进制替换（备份 + 重启 + 失败回滚），仅在需要换被测二进制时使用 |

## full_load.py

5 分钟全功能（真实相机 + NPU YOLO + 4 个 CPU ONNX + 8 路 gateway + agent 突发）：

    python3 full_load.py run --duration 300 --outdir /tmp/fl-full \
        --npu-model /tmp/yolov8n.rknn --agent --agent-messages health --token "$FSQ_GATEWAY_TOKEN"

3 分钟 Microduck 控制流，manual 路径（与 2026-11-24 同口径）：

    sudo -u claw python3 full_load.py worker --kind microduck --path manual --duration 180 \
        --socket /run/robotd.sock --hz 50 --out /tmp/md-manual.json

同一流程走 agent socket（租约 + 观测门控）。注意 1 s 租约没有续期方法，必须每 0.9 s 重取一次租约、
每个周期重新 observe，否则会像 2026-11-26 第一轮那样只剩第一个租约的成功：

    sudo -u claw python3 full_load.py worker --kind microduck --path agent --duration 180 \
        --socket /run/robotd-agent.sock --hz 50 --out /tmp/md-agent.json

**运行身份**：camera 需要 /dev/video0（组 video）、npu 需要 /dev/dri/renderD129（组 render）。
板上 claw 用户只属于 claw/robot 组，用它跑会得到
"gst_v4l2_open: Permission denied" 和 rknn `init_runtime=-1`；用 radxa 或 root 运行编排器，
只有 microduck worker 需要 sudo -u claw（agent socket 属于 claw）。

每个 worker 是独立进程，避免 GIL 串行化原生库调用。输出：

- `summary.json`：时长、峰值内存、最低可用内存、最高温、最高 load、各 worker 结果、退出码；
- `samples.csv`：1 Hz 采样（MemTotal/MemUsed/MemAvailable/MemFree/Cached/temp/load1/claw PSS）；
- `worker-<name>.json|log`：单 worker 结果与原始日志。

### 各 worker 测量口径

| worker | 口径 |
|---|---|
| camera | GStreamer `v4l2src ! videoconvert ! appsink` 逐帧拉取，统计帧数与 fps |
| npu | `rknnlite` 加载 yolov8n，固定随机输入循环推理，统计 min/avg/p95/max 与 fps |
| onnx | `onnxruntime` CPU，`pickup_detector.onnx`，单线程 session，统计每秒循环数 |
| gateway | 8 条并发连接循环 `GET /v1/runtime`，统计请求数/错误码 |
| microduck（manual） | `robot.enable{on:true}` → 50 Hz `robot.move` → `robot.stop` → `robot.enable{on:false}`，5 s 一次 `robot.health` |
| microduck（agent） | `agent.acquire` → 每周期 `agent.observe` → `agent.move`；租约 `LEASE_MS=1000` 且 `agent.move` 不续租，所以每 0.9 s 重取；实测接受率 47.7 Hz（每租约 48~49 次） |
| agent | 每隔固定间隔发起 N 路 `microduck health` + N 路 `hello`，记录 HTTP 状态、终态与错误文本 |

### 判读注意

- camera/npu 的绝对值依赖 harness 的取流与输入方式，只用于**同一 harness 内的横向对比**，
  不要和 2026-11-24 的 `gst-launch` 口径直接相减；
- microduck manual 路径的 `busy` 是 robotd 控制锁竞争（JSON-RPC -32603），不是策略拒绝；
- agent 路径的 `expired or invalid control` 由会话/租约/序号/`deadline_ms`/观测年龄共同决定：
  `expires_ms` 是 robotd 的单调时钟，不能用 `time.time()*1000` 比较；
  `deadline_ms` 必须落在 `(now, now+250]` 且观测年龄 ≤250 ms，租约 1000 ms 到期不续租；
  出现该错误先区分“参数不对”和“没拿到新观测”，不能直接当设备缺陷；
- 人工接管后想交回 agent，必须在 **manual socket** 调 `agent.release_manual`
  （agent socket 上该方法返回 `method unavailable`）；
- agent 的 429 带 `Retry-After: 1`，但宿主不会排队：被拒请求没有等到任何执行机会；
- `--agent-messages health` 只发 `microduck health`，用于把预算/准入失败和离线模式 503 分开；
- 网关必须用 `claw` 用户启动，否则所有请求都会得到 `宿主连接不可用`。

## agent_probe.py

    python3 agent_probe.py --token "$FSQ_GATEWAY_TOKEN" --concurrency 4 --rounds 1 --out /tmp/probe.json
    # 顺序路径要加 --ack：完成态不 ack 会继续占唯一的准入槽
    python3 agent_probe.py --token "$FSQ_GATEWAY_TOKEN" --concurrency 1 --rounds 30 --ack --out /tmp/probe.json

输出包含 `runtime.configuration.agent.max_concurrent_runs`、`resource_usage`，
以及每个请求的 `submit_status`、终态 `state`、`error.message`。
用于区分三种失败：预算拒绝（HTTP 200 + `state=failed`）、准入拒绝（HTTP 429）与
离线模式拒绝（HTTP 503，`code=unavailable`、`诊断模式仅接受 microduck health`）。

`--ack` 会在每个 `completed_pending_ack` 之后 `POST /v1/runs/{id}/ack`。
2026-11-26 实测同一线程顺序 30 次：不 ack 20 成功 + 10 × 429（`runtime_tasks: 1/1`，完成态仍占槽）；
每次 ack 则 30/30 成功、0 × 429，且 512 预算连续 30 次没有一次失败。

## microduck_agent_probe.py

    sudo -u claw python3 microduck_agent_probe.py --duration 180 --hz 50 --agent-socket /run/robotd-agent.sock --manual-socket /run/robotd.sock --out /tmp/agent-path.json

输出 `accepted/rejected/errors`、`accepted_per_lease`（每个租约接受多少条）、
`first_reject_after_acquire_s`、`observation_age_at_send_ms`（发送时的观测年龄，
用 `time.monotonic()` 与 robotd 的 `captured_ms` 同域相减）和 `deadline_slack_ms`
（`captured_ms + 200` 还剩多少余量）。
2026-11-26 实测：60 s 2,857/2,942（47.61 Hz，59 个租约，发送时观测年龄中位 3.2 ms）、
180 s 8,589/8,824（47.72 Hz，177 个租约），首次拒绝稳定落在 1.0 s 附近，即租约到期；
要 50 Hz 零丢包必须给 agent 控制加续租接口。
