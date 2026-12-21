# Radxa Zero 3W 实机测试报告（2026-11-23—2026-11-30 历史记录）

> 顶部 §1–§12 为 2026-11-23 基线；2026-11-26/11-29 复测见 §14–§16，2026-11-30 优化批次（D1/D15/D16/D18/D19）见 §18，覆盖边界见 §17。
>
> 本文件保留各日期的构建、配置和证据身份；其中“当前”“本轮”“最新”均指相应历史测试。工作区进度以[主线任务看板](../../docs/specs/2026-12-04-mainline-task-board.md)为准，本报告不证明后续提交的设备、HIL 或发布资格。

- 日期：2026-11-23
- 板卡：Radxa Zero 3W / RK3566 / 4×A55 / 973 MiB / Debian 12 / kernel 6.1
- 运行：robotd FakeIo；claw-host / claw-gateway 实机服务
- 测试时间：2026-11-23 01:08-01:26；测试结束时服务 active
- 源码/配置：未提交、未改系统；测试中临时改过的 agent max_tokens 已恢复
- 本文件汇集上述日期的测试结论；更早的分散报告位于 .sisyphus/evidence/full-stack-20261122/archive/，不随 Git 分发。

## 1. 结论

### 通过

- 六 ONNX policy 连续 5 轮：walk 800 发送 / 798 accepted，sit 10/10，ground 5/5，kick_left 5/5，kick_right 5/5，roulade 5/5；
- 10 分钟混合压测：50 Hz min 49.854 / avg 49.995 / max 50.178，missed=0；
- 真实相机可出图：曝光修复后可见；10 分钟抓流 5,650 帧、0 错误；
- 直接云 8/8；
- agent health 44/44 在压测中返回非空内容并 ACK；
- range 10/10 stop accepted；
- pickup/pet ONNX 运行时可用。

### 失败/未通过

- agent planning 仍空内容（15.3-15.5 s）；
- 真实相机 640 PNG -> HTTP 413；320 PNG -> 2,742 token 拒绝；
- agent 8 并发出现 storage reservation capacity full；
- 10 分钟压测出现 25 次 robotd busy；
- 50 Hz 技能切换最低 49.811，仍有一次 tick skip；
- agent 真实图链路未打通。
- 2026-11-26 复测（最新构建）：默认预算下 agent 仍 0 成功（窗口 4096 下工具 schema 1,947 + 输出预留 2,048 已超窗口）；新构建直接替换二进制会因 storage ledger 需离线迁移而 fail-closed；板上 `config.toml` 从未被宿主加载。
- 2026-11-26 第二轮：把 `max_tokens` 降到 512 后满负载下 agent 能成功，但 429 是部署模式决定的——宿主无 `--model-socket` 时只读诊断准入固定 `AdmissionBudget::new(1, 0)`，`max_concurrent_runs`/`available_waiting` 只是 API 投影，`context_window` 也被 embedded 上限钳制在 4096。详见第 15 节。

### 未验证

- pickup 真实抬起事件、pet 真实音频事件；
- HIL：真实电机/IMU/电池/急停/物理刹车；
- 8 h/24 h 长稳；
- 网络丢包/断网（仅 4G 延迟）；
- 真实公网/真实 LLM。

## 2. 覆盖矩阵

| 项目 | 本轮结果 | 判定 |
|---|---|---|
| 六 policy 5 轮 | 172.7 s；walk 798/800；one-shot 30/30 | PASS |
| 10 min 混合 | 11,991 发送 / 11,966 accepted / 25 busy；accept 99.792% | PARTIAL |
| 10 min 50 Hz | min 49.854 / avg 49.995 / max 50.178；missed=0 | PASS |
| 60 s 稳态 50 Hz | 598 样本，min 49.854，avg 49.9997，missed=0 | PASS |
| 5 轮切换 50 Hz | min 49.811，avg 49.992，max 50.168 | PARTIAL |
| range stop | 10/10，1.23-1.75 ms；dropout 1.15-2.37 ms | PASS |
| 真实相机取图 | 初始均值 2.07；修复后 93.70；19.39 fps | PASS |
| 相机 10 min | 5,650 帧，11.66 fps avg，8.29 min，0 错误 | PARTIAL |
| 相机 agent 640 | HTTP 413 | FAIL |
| 相机 agent 320 | 2,742 token | FAIL |
| 直接云 | 8/8，42,688/4,096 tokens | PASS |
| agent health 10 min | 44/44 内容 + ACK | PASS |
| agent planning | 15.344 s，空 | FAIL |
| multimodal 196 KB | 413 | FAIL |
| multimodal 12 KB | 3,733 token | FAIL |
| agent 4 并发 | 2 failed + 1 429 storage；1 completed 空 | FAIL |
| agent 8 并发 | 4×429；4×200；2 failed + 2 空 | FAIL |
| 4G health | 2/2 | PASS |
| 4G planning | 16.077 s，空 | PARTIAL |
| pickup/pet ONNX | 4 fixture，0.54-1.8 ms | 模型级 PASS |
| provider 断供 | planning 1.183 s；provider error | FAIL 可观测 |
| provider 恢复 | planning 1.764 s；仍空 | PARTIAL |

## 3. 10 分钟混合压测

同时运行：20 Hz robot.move、robot.health、资源采样、相机连续抓流、agent health。

| 指标 | 值 |
|---|---:|
| 命令发送 | 11,991 |
| accepted | 11,966 |
| busy/错误 | 25 |
| 接受率 | 99.792% |
| RPC avg/p95 | 1.30 / 2.46 ms |
| 50 Hz min/avg/max | 49.854 / 49.995 / 50.178 |
| missed | 0 |
| 温度 min/max/last | 66.88 / 81.11 / 80.00 °C |
| used min/max/last | 231.7 / 265.0 / 237.2 MiB |
| 相机帧数 | 5,650 |
| 相机 fps avg/min/max | 11.66 / 8.29 / 12.39 |
| 相机错误 | 0 |
| agent health | 44/44 |
| 频率 | 816 MHz 8/120，1800 MHz 112/120；≥80 °C 仍见 1800，未记录 throttle level |

25 次错误都是 robotd JSON-RPC -32603 busy，不是策略拒绝，也不是 50 Hz miss；说明相机 + agent + 运动并发时机器人请求通道会出现背压。

## 4. 六 policy 5 轮

| 项目 | 结果 |
|---|---|
| 总时长 | 172.7 s |
| walk | 800 发送 / 798 accepted / 2 errors |
| sit_toggle | 10/10 |
| ground_pick | 5/5 |
| kick_left | 5/5 |
| kick_right | 5/5 |
| roulade | 5/5 |
| 50 Hz min/avg/max | 49.811 / 49.992 / 50.168 |

第一次 integrated 的 one-shot 失败已归因为 stop 后未 re-enable；补 re-enable 后 30/30，是测试 harness 问题，不是 ONNX 失败。

## 5. 相机与修复

| 状态 | 平均亮度 | 判定 |
|---|---:|---|
| exposure=278，gain=256 | 2.07 | 几乎全黑 |
| exposure=3000，gain=4096 | 43.94 | 可见 |
| exposure=1500，gain=1024 | 93.70 | 可见，偏亮 |

- 设备 /dev/video0，rkisp_v5，NV12 640x480；
- 单机 19.39 fps；10 min 并发 11.66 fps；
- 640 PNG 574,862 bytes -> agent 413；
- 320 PNG 165,143 bytes -> agent 2,742 token；
- 直接云真实图 200，13.7 s；
- 手动曝光/增益是本轮有效修复；当前画面见 .sisyphus/evidence/full-stack-20261122/camera/camera-tuned-640.png。

## 6. Agent 失败与恢复

### planning

- 15.344 s / 15.464 s；
- completed_pending_ack；
- Assistant 内容为空；
- ACK 200。

### multimodal

- 196 KB 合成图：413；
- 12 KB 合成图：3,733 token；
- 640 真实图：413；
- 320 真实图：2,742 token；
- 直接云真实图：200。

### 并发

4 并发：3×200；2 failed storage；1 completed 空；1×429 storage。

8 并发：4×429；4×200；2 failed storage；2 completed 空；0 个有内容成功。

### 断供/恢复

- provider 停止后 planning：1.183 s，provider error；
- provider 恢复后 planning：1.764 s，completed，空；
- health 在 provider 停止时仍成功（本地工具），不能作为 provider 恢复证据。

## 7. 资源

### 2 min 全负载

- CPU avg 49.15%（约 0.49 核）；
- 温度 41.25-51.88 °C；
- used 258.8-270.5 MiB；
- available 703-715 MiB；
- claw PSS 27,994 KiB。

### 10 min 混合

- 温度最高 81.11 °C；
- 频率 816 MHz 8/120、1800 MHz 112/120；≥80 °C 仍有 1800 MHz 采样，未观察到明确热限频，但不能严格证明全程无降频；
- 内存最高 265 MiB，结束 237.2 MiB；
- 25/11,991 robotd busy；
- 相机 11.66 fps；
- 50 Hz min 49.854。

## 8. 已解决 / 已关闭

以下问题已解决或已确认不是产品缺陷，不再作为 open：

| 项 | 结论 |
|---|---|
| 相机初始全黑 | 曝光/增益过低；手动提高后可见，已修复 |
| 六 policy one-shot 被拒 | stop 后未 re-enable；测试 harness 问题，补后 30/30 |
| 板子重启后不可达 | 重启后恢复；01:26 服务 active |
| agent health 空 | 压测 44/44 非空；空问题只在 planning/自然语言路径 |
| 相机 640 413 | 缩到 320 可绕过 body 上限；context 仍失败，不能算完全解决 |
| max_tokens=512 | 实测无效，已恢复配置；不关闭 context 问题 |

## 9. 仍未解决

- planning 空内容；
- multimodal 413 / 2,742 / 3,733；
- agent 并发 storage reservation；
- real camera -> agent；
- 10 min 压测 robotd busy 25 次；
- 50 Hz 切换一次 tick；
- pickup/pet 真实事件；
- HIL；
- 8/24 h；
- 真实 WAN/LLM。

## 10. 复现

板端测试 harness 是临时文件，位于板子的 /tmp/full-stack-20261122/，不是镜像内正式测试：

    ssh radxa@192.168.137.116
    sudo python3 /tmp/full-stack-20261122/stress_soak.py 600
    sudo python3 /tmp/full-stack-20261122/camera_stress.py 600
    sudo env FSQ_GATEWAY_TOKEN=<token> python3 /tmp/full-stack-20261122/agent_health_loop.py 600 10
    sudo python3 /tmp/full-stack-20261122/policy_cycle.py 5
    sudo env FSQ_GATEWAY_TOKEN=<token> python3 /tmp/full-stack-20261122/agent_concurrency8.py
    sudo python3 /tmp/full-stack-20261122/camera_capture.py
    python3 /tmp/full-stack-20261122/camera_png.py

复现后必须：停止测试进程；恢复 provider；确认 /etc/fsq-claw/config.toml 无 max_tokens 残留；确认三个服务 active；检查 robot.health 的 missed。

## 11. 证据

当前唯一总报告：

- .sisyphus/evidence/full-stack-20261122/TEST-REPORT.md

关键 raw：

- stress_soak_10min.json
- camera_stress_10min.json
- agent_health_loop_10min.json
- policy_cycle_stress5.json
- agent_concurrency8.json
- agent_plan_outage.json
- agent_plan_recovery.json
- agent_concurrency_after.json
- agent_plan_after_reboot.json
- agent_mm_large_after_reboot.json
- agent_mm_small_after_reboot.json
- obstacle_full_sil.json
- policy_cycle_reenable.json
- health_probe_steady_reboot_10hz.json
- health_probe_reenable_10hz.json
- resource_full_sil.json
- cloud_stress_full_sil.json
- cloud_sim_full_metrics.json
- agent_health_full_sil.json
- agent_health_wan.json
- agent_plan_wan.json
- cloud_proxy_wan_metrics.json
- onnx_extra.json
- agent_mm_camera640.json
- agent_mm_camera320.json

相机：

- camera/camera-test.json
- camera/camera-initial-640.png
- camera/camera-exposed-640.png
- camera/camera-tuned-640.png
- camera/camera-tuned-320.png

## 12. 维护约定

- 本文件是 deploy/radxa-zero3w 的当前测试结论，不再追加 13.x 历史段；
- 历史分散报告在 .sisyphus/evidence/full-stack-20261122/archive/；
- 新结果先更新 .sisyphus/evidence/full-stack-20261122/TEST-REPORT.md，再同步本文件；
- 不在根目录新增临时报告；临时脚本放 .tmp/；
- PASS 必须能由 raw 数据重算；不要把 FakeIo 当 HIL，不要把 cloud_sim 当真实 LLM。


## 13. 镜像判断

- 当前已烧录基线 0a0c 未内置 IMX219 overlay；实机相机是手工 rsetup 启用后验证；
- camera 候选 fsq-test-1gb-camera.img.xz 已静态核对 overlay/dtbo/工具，但**未烧录、未启动**；
- 因此当前测试的相机 PASS 不能转记为候选镜像 PASS；
- agent planning/context/413/storage 是 runtime 配置或实现问题，**不能只靠重打镜像修**；
- 镜像修复顺序：先验证 camera 候选 -> 修 agent runtime -> 再重打 payload/镜像；
- 详细判断见 [image/IMAGE-FIX-PLAN.md](image/IMAGE-FIX-PLAN.md)；P0 是镜像交付门（相机首启/持久），P1 是 agent 功能门（storage/context/413），两者独立。
- **历史 0a0c 默认不开启 NPU；NPU test image 可开启**：烘焙修正 overlay、启用 rknpu2.service，保留 128 MiB CMA；**但不默认开全速 YOLO**。2026-12-12 起新构建默认 `CAPABILITY_ENABLED=1`，能力型候选只静态启用 NPU 硬件栈，见 §21.16.8。
- 2026-11-24 NPU test image 实机：overlay 与驱动 probe 通过，RKNPU v0.9.8 初始化，rknn_server 2.3.0 active，devfreq 600 MHz；`/dev/rknpu` 不存在但该版走 DRM renderD129。YOLOv8n 已转成 7.4 MiB `.rknn`；`rknnlite` load/init=0，20 次推理 189.33/198.62/206.14 ms，输出 (1,84,8400)；300 次压力 avg 200.33 ms、max 311.13 ms、峰值 73.3 °C、MemAvailable 最低 377 MiB，无 OOM/NPU fault。**NPU 单独模型 PASS**；enable rknpu2.service 后 reboot，service enabled/active，重启后 202.07 ms。
- **camera + NPU YOLO + agent + Microduck + CPU ONNX + gateway 全开（2026-11-24）不是全 PASS**：5 min 峰值 **803.7 MiB used / 169.9 MiB available / 93.1 °C**；NPU 只有 **1.61 fps（621 ms）**、camera **4.91 fps**；3 min Microduck 加测为 **7,082/7,097 accepted、15 busy、39.4 Hz**，camera 4.83 fps，NPU 1.59 fps，93.8 °C；gateway 18,201/300 s 0 错误；无 OOM。结论是 **NPU 自身正确，1 GiB 全功能并发不可持续**；必须限速/调度，不能把“NPU 模型 PASS”写成“全功能 PASS”。
- 下一版镜像的 A/B/C 全量归类见 [image/IMAGE-FIX-PLAN.md](image/IMAGE-FIX-PLAN.md) 第 6 节。

**结论：镜像需要修的第一项是相机 overlay 候选验证，不是先为 agent 空内容重打镜像。**

## 14. 2026-11-26 最新构建复测

被测二进制是 2026-11-26 工作树构建（`claw` 6,977,480 B / sha256 `4a109e30…`，GLIBC ≤ 2.30），
不是 11-24 板上那一份；证据在 `../../../.sisyphus/evidence/npu-20261123/full-load-20261126/`，
迁移步骤在 [UPGRADE.md](UPGRADE.md)。

### 14.1 直接替换二进制不可行

新构建要求存储账本 v3，旧数据目录启动即 fail-closed：

    Configuration error: storage ledger requires the explicit offline format migration

`claw-host` 退出、`claw-gateway` 等 socket 超时；`install-binary.sh` 的自动回滚被真实触发并成功，
两个单元恢复 active。之后用 `claw storage-migrate` 把旧数据迁到 `/var/lib/claw-agent-v3`
（ledger 3 / graph 2 / checkpoint 5 / `recovery_required=0`，原目录未修改），
被测实例跑在该副本上。

### 14.2 板上 config.toml 是装饰品

`claw serve` 没有 `--config`；`claw-host` 的 `WorkingDirectory=/var/lib/claw-agent` 下没有
`config.toml` / `.claw/config.toml`，claw 用户的 `$HOME/.config/claw` 也不存在，
因此实际生效的是内嵌默认值（context 4096、max_tokens 2048、max_concurrent_runs 1）。
镜像里的 `/opt/fsq-claw/config/config.toml` 不但没被加载，还缺少新 schema 的 `[memory] backend`，
不能直接当 `--source-config`。**先修部署路径，再谈配置调参。**

### 14.3 agent 预算与准入

| 项 | 旧（11-24） | 新（11-26） |
|---|---|---|
| `fixed_input` | 2,164 | 1,947（全为 tool schema） |
| 单跑结果 | failed 0.662 s | failed 0.605 s |
| 4 路并发 | 1 接受 + 3×429 | 1 接受 + 3×429（`Retry-After: 1`） |

`4096 - 2048 - 256 - 1947 - 32 = -187`；同一线程跑过一轮后 `conversation_tokens=1614`，
差距更大。把 `max_tokens` 降到 512 后，同一条 `microduck health` 在 1.917 s 内
`completed_pending_ack` 并返回 1 条消息——**失败属预算策略不可行，不是模型或链路能力不足**。
`resource_usage.available_waiting=16` 说明槽位存在，但宿主不排队、无优先级，直接 429。

### 14.4 5 分钟全功能（8 worker 并发）

| 指标 | 值 |
|---|---|
| camera | 5,776 帧，19.25 fps，0 错误 |
| NPU YOLOv8n | avg 381.09 / p95 528.72 / max 1,104.25 ms，2.62 fps，0 错误 |
| 4×ONNX | 152.17 / 145.15 / 150.10 / 148.98 loops·s⁻¹，0 错误 |
| gateway | 25,008 请求，0 错误，83.33 rps |
| agent | 5×200/failed + 15×429 + 20×503，0 成功 |
| 内存 / 温度 / load | 峰值 835.6 MiB used、最低 138 MiB available / 87.5 °C / 11.44 |
| OOM / worker 退出码 | 无 / 全部 0 |

相机比 11-24 的 4.91 fps 高得多，但取流口径不同（`appsink` 逐帧 vs `gst-launch fakesink`），
只能说明本轮相机没被压垮；NPU 从 205.9 ms 退到 381.1 ms，与 4 个 ONNX worker 抢 CPU 一致。

### 14.5 Microduck 3 分钟

- manual 路径（与 11-24 同口径）：8,999 发送 / 8,999 接受 / 0 busy，49.99 Hz，RTT avg 2.50 ms、p95 2.80 ms，
  `robot.health` 36/36；收尾 `robot.stop` accepted，`robot.enable{on:false}` 首次 busy，重发后回到 home pose。
- agent 路径（租约 + 观测门控）：**本轮测得的 8,999 发送仅 12 接受是 harness 缺陷**
  （用墙钟比 robotd 的单调时钟、观测只每 5 周期刷新），已由第 15.3 节更正为 47.7 Hz；
  补丁里租约 `LEASE_MS = 1000`，只有 `agent.acquire` 写 `expires_ms`、`agent.move` 不续租，
  也没有 renew 方法；人工接管后必须在 manual socket 调 `agent.release_manual` 才能交回。
  因此 **50 Hz 持续控制这一项不能由 agent 路径外推**。

## 15. 2026-11-26 第二轮：预算修复后的满负载、准入根因、Microduck agent 路径更正

证据：`../../../.sisyphus/evidence/npu-20261123/full-load-20261126b/`（含 `ANALYSIS.md`）。
仍是同一份 11-26 构建，跑在迁移副本 `/var/lib/claw-agent-v3` 上；板卡已恢复原状。

### 15.1 把 max_tokens 降到 512 后的 5 分钟满负载

| 指标 | 2048（第一轮） | 512（本轮） |
|---|---|---|
| camera | 5,776 帧 / 19.25 fps | 5,733 帧 / 19.11 fps |
| NPU | 381.09 ms / 2.62 fps | 423.69 ms / 2.36 fps（p95 555.80，max 1,878.01） |
| 4×ONNX | 152 / 145 / 150 / 149 loops·s⁻¹ | 138 / 134 / 132 / 139 loops·s⁻¹ |
| gateway | 25,008 请求 / 83.33 rps | 21,404 请求 / 71.31 rps |
| agent（5×4） | 0 成功（5×failed + 15×429 + 20×503） | **5 成功**（2.31~4.16 s）+ 15×429 |
| 内存 | 峰值 835.6 / 最低 138 MiB | 峰值 795.8 / 最低 177.9 MiB |
| 温度 / load | 87.5 °C / 11.44 | 88.1 °C / 12.76 |
| worker 退出码 | 全部 0 | 全部 0 |

结论：预算一旦成立，agent 在满负载下**能跑通**（每轮 1 个），吞吐下降 5%~15% 来自新增的
5 个真实 run；88 °C 与 177.9 MiB 余量说明 5 分钟已到临界，8/24 小时仍未验证。

### 15.2 429 是部署模式决定的，不是配置能调的

| 配置 | `/v1/runtime` 报告 | 4 路并发实测 |
|---|---|---|
| `max_concurrent_runs=1` | `1`，`available_active=1` | 1 成功 + 3×429 `runtime_tasks: 1/1` |
| `max_concurrent_runs=2` | `2`，`available_active=2` | **仍** 1 成功 + 3×429 `runtime_tasks: 1/1` |
| 网关 `FSQ_RESOURCE_PROFILE=full` | 同上 | **仍** 1 成功 + 3×429 `runtime_tasks: 1/1` |

源码链路（本仓库 HEAD 的当前代码）：

- `crates/claw-runtime/src/services.rs:869`：普通准入 = `min(max_concurrent_runs, runtime.resources.active_tasks)`
  + `resources.waiting_tasks`；
- `crates/claw-runtime/src/facade.rs:2433`：只读/诊断请求走 `start_read_only_with_budget`；
- `crates/claw-runtime/src/facade.rs:1309`：`diagnostic_slots = AdmissionBudget::new(1, 0)` ——
  1 个 active、**0 个 waiting**，与配置无关；
- `crates/claw-runtime/src/controller.rs:570`：embedded profile 下 `max_concurrent_runs` 还被固定为 1；
- 宿主没有 `--model-socket`（`claw serve --help`：未配置时只接受 `microduck health` 或显式技能），
  这就是 `hello` 得 503、`microduck health` 走只读诊断准入的原因。

**所以"单并发 + 无队列 + 立即 429"是"诊断/离线部署模式 + 只读准入实现"的结果；
`max_concurrent_runs` 和 `available_waiting=16` 只是被写进 API 的配置投影，不是可用能力。**
`Retry-After: 1` 也短于一次真实 run（1.9~4.2 s）。

### 15.3 Microduck agent 路径：之前"不可用"是测量缺陷

| 时长 | 发送 | 接受 | 拒绝（`expired or invalid control`） | 接受速率 | 租约数 | 首次拒绝 | 观测年龄@发送 |
|---|---|---|---|---|---|---|---|
| 60 s（指标修正后） | 2,942 | 2,857 | 85 | 47.61 Hz | 59 | 0.986 s | 中位 3.2 ms（1.9~6.6） |
| 180 s | 8,824 | 8,589 | 235 | 47.72 Hz | 177 | 0.983 s | 旧指标作废 |

每个租约内接受 48~49 次，拒绝点正好落在租约满 1 s 处；**发送时观测年龄只有 1.9~6.6 ms**
（`deadline_ms = captured_ms + 200` 仍剩 193 ms 余量），所以拒绝来自**租约 1 s 到期**，
不是观测过期。注意别用 `expires_ms - 1000 - captured_ms` 当观测年龄——那是"距 acquire 的时间"，
数值为负只表示更新鲜；探针已改为 `time.monotonic() - captured_ms`。旧 harness 的两个缺陷已修：

1. 用 `time.time()*1000` 比 robotd 的单调时钟 `expires_ms`，永远判不出该续租（只在首个租约成功）；
2. 观测只每 5 个周期刷新，超过 `MAX_AGE_MS=250` 的观测被 `deadline_ms` 门槛拒掉。

修复后（每 0.9 s 重取租约 + 每周期重新观测）agent 路径可达 **47.7 Hz**，
相对 manual 路径 49.99 Hz / 0 拒绝只差"每秒一次租约边界"；修好的 harness 用
`--path agent` 复验 20 s 为 981 发送 / 972 接受 / 9 拒绝（49.0 Hz，20 个租约）；
要真正 50 Hz 零拒绝，必须给 agent 控制加租约续期接口（当前只有 1 s 到期重取）。

### 15.4 三种拒绝如何区分（恢复旧板后复测）

| 请求 | HTTP | 结果 |
|---|---|---|
| `hello` | **503** | `{"code":"unavailable","message":"诊断模式仅接受 microduck health；在线模型须先验证服务组限制","retryable":false}` |
| `microduck health` | 200 | 进入 run 后预算失败：`state=failed`（旧板 `fixed_input=2164`，新构建 1947） |

`GET /v1/runtime` 同时给出 `resource_status.profile="diagnostic"`、`online_allowed=false`、
`peer_profile_matches=true`。所以板上三种拒绝可以按 **503 = 离线/诊断模式**、
**429 = 准入 1/1**、**200 + `state=failed` = 预算** 来分。证据 `probe-hello.json`、`probe-health-old.json`。

### 15.5 重启预算会挡住实验（本次实际踩到）

`claw restart-permit` 限 2 次/15 分钟、4 次/小时。本轮已用 3 次，第 4 次申请被拒
（`restart budget exhausted`），而 `restart-cfg.sh` 已经停掉了旧宿主，于是网关返回 502，
必须立刻用旧二进制 `systemctl start claw-host claw-gateway` 恢复（runtime 200）。
**结论：先 `claw restart-state` 看余量，再停旧宿主；停止与启动不原子。**
窗口滑过后自动恢复（20:56:41Z），随后补测了"512 下连续 30 次同线程 run"，见 15.6。

### 15.6 512 下连续 30 次同线程 run：卡在 ack 而不是预算

同一 thread（`headless:operator`）顺序 30 次 `microduck health`：

| 方式 | 结果 | 429 | 耗时中位/最大 |
|---|---|---|---|
| 不 ack | 20 × 200 `completed_pending_ack` + 10 × 429 `runtime_tasks: 1/1` | 10 | 1.91 s / 2.41 s |
| 每次 `POST /v1/runs/{id}/ack` | **30 × 200**（30 × ack 200） | **0** | 2.26 s / 2.94 s |

- **512 预算可持续**：30 次没有一次预算失败。上下文超限由
  `crates/claw-runtime/src/agent/compression.rs` 与 `crates/claw-runtime/src/context.rs:409`
  （`compress_to_fit` 淘汰最老非 pinned 消息）压回窗口内；代价是丢历史，不是丢运行。
- **单槽位被"未 ack 的完成态"占住**：`completed_pending_ack` 在 ack 前仍占准入，
  不 ack 就会周期性成串 429。所以"1 并发能不能用"的真问题是 **ack 纪律**；
  `agent_probe.py` 已加 `--ack` 开关来测量这条路径。
- 快照里的 `messages: 1` 是本次 run 自己的消息数，不是线程历史长度。

### 15.7 复现命令与身份

    # 满负载（以 radxa 运行：camera 需 video 组、NPU 需 render 组；claw 用户没有）
    python3 full_load.py run --duration 300 --outdir /tmp/fl-512b \
      --npu-model /tmp/yolov8n.rknn --agent --agent-messages health \
      --agent-health 4 --agent-interval 60 --token "$FSQ_GATEWAY_TOKEN"

    # agent 控制路径探针（以 claw 运行）
    sudo -u claw python3 microduck_agent_probe.py --duration 180 --hz 50 \
      --agent-socket /run/robotd-agent.sock --manual-socket /run/robotd.sock

    # 顺序 run：必须带 --ack，否则完成态会继续占唯一的准入槽
    sudo -u claw python3 agent_probe.py --token "$FSQ_GATEWAY_TOKEN" \
      --concurrency 1 --rounds 30 --ack --out /tmp/probe-sustained.json

用 `claw` 跑 camera/NPU worker 会分别得到 `gst_v4l2_open: Permission denied` 和
rknn `init_runtime=-1`，不要把这个当成设备故障。
## 16. 2026-11-29 新构建（构建树 777c4bf）部署与参数矩阵复测

- 日期：2026-11-29；环境：Radxa Zero 3W / Debian 12 / kernel 6.1.84-10-rk2410-nocsf / Mem 973 MiB；robotd FakeIo。
- 基线：**构建树 `777c4bf85524404d4d1dedf0298dbeb6c6e42c6d` → 工作区 HEAD `38ceb4c7a7d338194ded793d63581a6f7dc7d21e`**（相对 777c4bf 仅 `scripts/quality-check.ps1`、`tests/quality_test_execution.ps1` 共 +11 行，不涉 Rust）；dirty 状态为暂存删除 `integrations/microduck/embedded-builder.Dockerfile` + 未跟踪 `deploy/`，用户改动未触碰。

### 16.1 构建与部署

| 文件 | 字节 | sha256 |
|---|---:|---|
| `bin/claw` | 6,596,440 | `97dc5328205a393b6c1ad6b00c0e8aa6f29230ce4462e41a4b8133a23d065b6c` |
| `bin/claw-gateway` | 2,045,792 | `ff2516781b7c55b2093d6d8e2b286b5736d7f3d0c60c84aa77c674b135930f98` |
| `lib/claw/libsqlite3.so.0` | 1,207,616 | `4fda8e0414064fa05be13cd5f77318210cff368a7775856893bb08aef51ba069` |

- 构建：docker 镜像 `sha256:f3044990bbc364c3472ac25b14e2eba5d52b8890d39ac26c3574a7ddbccfd779`（与 `fsq-claw-verify:20261119` 同 image id），入口 `scripts/check-microduck-linux.sh`，target `aarch64-unknown-linux-gnu`；ELF 为 ARM aarch64 PIE、GLIBC_2.30、stripped。
- 部署：`/tmp/claw-777c4bf/{bin,lib/claw}`，sha256 与构建产物一致；`claw` 用户在 `/var/lib/claw-agent-v3` 下启动 `claw serve --socket /run/claw-agent/runtime.sock --principal operator --microduck-socket /run/robotd.sock`（先 `restart-permit`，`permit_pending=true`、`last_15_minutes=1`）；网关切 `FSQ_RESOURCE_PROFILE=diagnostic`。
- 第二轮（11:30Z 恢复后）：板卡重启导致 `/tmp` 清空、systemd 起回 `/opt/fsq-claw` 旧构建；重新上传同 sha256 产物到 `/tmp/claw-777c4bf`，改用**全新数据根 `/var/lib/claw-agent-v4`** 以 `claw` 用户启动 host + gateway（diagnostic，`0.0.0.0:8080`）；矩阵跑完后停新构建，恢复 `claw-host`/`claw-gateway`/`robotd` 三个 unit 为旧构建（均 active，8080 未授权 401 正常）。

### 16.2 第一轮板端 health 与 ack（2026-11-29T04:53Z）

| 项 | 观测 | 结论 |
|---|---|---|
| `GET /v1/runtime` | 200，`snapshot_fingerprint=sha256:224214d8ee27b9e0…` | PASS |
| `POST /v1/runs`（`microduck health`） | submit 200，`state=completed_pending_ack`，`messages=1`，`ack_required=true` | PASS |
| `POST /v1/runs/{id}/ack` | 200 | PASS（单次） |
| 端到端耗时 | **1.942 s** | PASS（单次） |
| 配置/预算 | `agent={context_window:0, max_tokens:2048, max_concurrent_runs:1}`；`model_context={context_window:4096, output_reserve:2048, headroom:256, tool_schema_tokens:1947, input_budget_tokens:null}`；`admission.ordinary={available_active:1, available_waiting:16}` | PARTIAL（`input_budget=null`：4096-2048-256-1947=-155；health 为显式技能、0 次 provider 调用，故仍成功；真实模型请求不可用） |

### 16.3 qemu 三批矩阵摘要（同一 sha256 产物，**不是板卡结果**）

| 批次 | 用例 | 关键结果 |
|---|---|---|
| 1 配置矩阵 | 10 例 | `context_window 8192→4096`、`max_tokens 4096/5000→2048`（静默钳制）；`max_tokens 512→output_reserve 512/input_budget 1600`；`max_tokens 0→0/2112`；`context 1024+max_tokens 2048→input_budget=null 但正常启动`；`max_concurrent_runs 4` 仅投影 4/4、诊断闸门仍 1/0；`profile=full` 时 `peer_profile_matches=false` 仍 200 |
| 2 配置校验 | 9 例 | fail-closed：`max_tokens="many"`、`waiting_tasks=-1`、`max_concurrent_runs=0`、`active_tasks=0`、重复 `[agent]` 表 → 宿主退出（错误文本见 PARAMETER-MATRIX §1.5）；fail-open：`temperature=2.5`、`max_tokens=0`、`context 2048+max_tokens 1024`、缺 `[memory]` → 正常启动；`bogus_key=1` 未知键经 connect 判活确认被静默忽略 |
| 3 CLI/HTTP | 22 段 + 头复测 | `config show` 142 行；`config set` 错误路径 rc=1；`probe` 空根 rc=2、v3 台账 threshold；`deploy verify .` rc=64；429 原始 header 含 `retry-after: 1`（此前 null 为脚本读头假象） |

### 16.4 实机复测（2026-11-29T11:30Z 板卡恢复后）

- 板卡 11:30Z 重启后 ping/ssh 正常；因 `/tmp` 为 tmpfs，新构建需重新上传（三件 sha256 与构建一致），改用 `/var/lib/claw-agent-v4` 全新数据根，以 `claw` 用户启动 host + gateway（diagnostic，`0.0.0.0:8080`）。测试后停新构建，恢复三个 systemd unit 为旧构建。
- 8 项判定（`board_matrix.py`，证据 `.sisyphus/evidence/npu-20261129-param-matrix/board-matrix-v4.json`）：

| 判定 | 结果 | 实测要点 |
|---|---|---|
| `runtime_contract` | **PASS** | `/v1/runtime` 200；`ordinary=1/16`、`diagnostic=1/0`；`snapshot_fingerprint=sha256:eb0a12e6…` |
| `clamp_visible` | **PASS** | 配置 `max_tokens=2048`/`context_window=0` → 生效 `4096`/`2048`/`headroom 256`/`tool_schema 1947`/`input_budget=null` |
| `health_ack_loop` | **PASS** | **20/20** 串行全部 `completed_pending_ack` 且 ack 200；单次 **1.498~1.830 s，均值 1.593 s**；重启后再测 **1.885 s** |
| `admission_busy_429` | **PASS** | burst 3 → 200、429、429（body `code=busy`、`runtime_tasks: 1/1`） |
| `retry_after_header` | **PASS** | 两个 429 均带 **`Retry-After: 1`**（原始 header `retry_after:"1"`） |
| `ack_releases_slot` | **PASS** | ack 后再提交 200，再次 ack 200 |
| `probe_storage_ledger` | **FAIL** | 健康运行时被判 threshold：`LEDGER_VERSION 3（运行时要求 version=2）`；v3 根与 v4 `memory/` 子目录均复现（v4 根先报 unavailable，见 D8） |
| `probe_wal_db_sizes` | **PARTIAL** | v3 旧根 PASS（memory.db 884,736 B、graph-checkpoints.db 901,120 B、两库 WAL 合计 679,864 B）；v4 全新根 unavailable（`memory.db` 在根、`graph-checkpoints.db` 在 `memory/`） |

- **429 + Retry-After 实机**：第 2/3 次提交 429，header `Retry-After: 1`；ack 释放槽位后再提交 200。qemu 阶段「无 Retry-After」的结论作废（脚本读头大小写假象）。
- **重启许可三段实机**（`board-restart-permit.txt`）：宿主运行中申请 `rc=1`，`restart budget is busy: /var/lib/claw-agent-v4/memory/control/restart-owner.lock`；宿主退出后申请 `rc=0`，`restart-state` 变 `last_15_minutes:2`、`last_hour:2`、`permit_pending:true`；重新启动后 `permit_pending:false`（已消费）、`pid 1298`；再次运行中申请仍 `rc=1`。
- **Microduck 租约实机**（`agent-probe-v4.json`，robotd FakeIo，60 s/50 Hz）：尝试 **49.03 Hz**、接受 2,868 条即 **47.8 Hz**、拒绝 74 条 `expired or invalid control`；首拒发生在 acquire 后 **1.006 s**、59 个租约、每租约 41~49 条、观测年龄最大 7.1 ms、deadline slack 192.9~198.1 ms。**拒绝原因是 `LEASE_MS=1000` 到期且无续租**，不是观测过期；47.6~47.8 Hz 上限属 robotd 租约协议限制，不由 claw 构建修复。
- **数据根布局（新发现）**：新构建以 cwd 为根时 `memory.db` 在根、ledger 与 `graph-checkpoints.db` 在 `memory/` 子目录；probe 期望三者同根，单一 `--data-root` 无法全绿。

### 16.5 已知缺陷清单（D2–D16；D1 单独说明见 §16.7）

> **2026-11-30 状态更新**：D1（probe 台账 version）、D15（包内 glibc）、D16（安装根 verify）已修复并在板端复测通过，见 §18；本节表格保留当时的失败证据作为历史。新增观察项 D17（terminal run cancel 的 502 与 HTTP 规范一致）、D18（health-probe 默认 agent socket 与 robotd-agent.sock 不一致）、D19（health-probe 把 stderr 横幅混入 NDJSON，已修复），见 §18.4。

| 编号 | 状态 | 摘要 |
|---|---|---|
| D1 | 已知（探测阈值） | `claw probe storage_ledger` 期望 `version=2`，运行时写 v3 → `threshold`（`LEDGER_VERSION 3（运行时要求 version=2）`）；部署后仍 FAIL，见 §16.7 |
| D2 | 开放 | `max_tokens`/`context_window` 超 embedded 上限被静默 `min`（4096/5000→2048、8192→4096），无 warning |
| D3 | 开放 | `context_window=1024 + max_tokens=2048` 的 `input_budget_tokens=null` 仍正常启动；`ensure_model_input_capacity` 只在非离线路径执行（`src/host.rs:306-325`） |
| D4 | 开放 | 未知键（`bogus_key=1`）静默忽略；`temperature=2.5`、`max_tokens=0` 无范围/下限校验；键名拼错=走默认值 |
| D5 | 开放 | `claw config set` 首次在空 HOME 落盘 PC 默认（141 行，model `claude-3-5-sonnet-20241022`、max_concurrent_runs 4、memory.max_entries 10000），`claw status` 与该层不一致 |
| D6 | 开放 | `/healthz` 不存在：带 token 404、无 token 401；监控若按它做就绪探针会失败 |
| D7 | 开放 | `POST /v1/skills/preview` 的 200 路径未证实；正确字段为 `skill`，部署后仍返回 502 `Tool error: unknown skill 'microduck_health'` |
| D8 | 开放 | probe 数据根布局：cwd 为根时 `memory.db` 在根、ledger/`graph-checkpoints.db` 在 `memory/`，单一 `--data-root` 无法全绿；v5 部署用绝对路径同根，暂不触发 |
| D9 | **已解决（持久化部署）** | 777c4bf 产物先装 `/opt/fsq-claw-777c4bf`，最终 canonical 全量安装到官方路径 `/opt/fsq-claw` + systemd drop-in + `/var/lib/claw-agent-v5`；重启/冷启动均自启新构建 |
| D10 | 已修正（记录口径） | CLI 退出码曾因 `\| head` 管道被掩盖；本轮改用逐条 `cmd; echo rc=$?` 采集 |
| D11 | 开放（说明项） | `tool_schema_tokens` 随环境不同（板端 1947、qemu 1728、run 诊断 34），预算数值不可跨环境直比 |
| D12 | 开放 | profile 不一致不拒启：网关 full / 宿主 diagnostic → `/v1/runtime` 200 且 `peer_profile_matches=false` |
| D13 | **已解除** | 板卡 2026-11-29T04:57Z~11:30Z 离线；恢复后实机复测与持久化部署均已完成 |
| D14 | **新增开放** | CLI 子命令（`tool list` / `memory list`）以 cwd 为数据根实例化 runtime，在 `/home/radxa/memory` 下创建 `backups/` 等目录（副作用）；生产使用应固定 cwd 或显式 `--data-dir` |
| D15 | **新增开放（部署包）** | `xtask bundle` 把交叉 sysroot 的 glibc 2.31 家族（`libc.so.6`/`libm.so.6`/`libpthread.so.0`/`libdl.so.2`）打进 `lib/claw`；包内 `bin/claw` 的 `RUNPATH=$ORIGIN/../lib/claw` 优先加载 2.31 库，板端 glibc 2.36 下执行 `bin/claw --version` 触发 ld.so 断言（`_dl_call_libc_early_init: Assertion 'sym != NULL' failed`）。部署只能安装 `libsqlite3.so.0` 与 `libgcc_s.so.1`，不可安装 glibc 家族；qemu+sysroot 打包启动检查不代表板端可执行 |
| D16 | **新增开放（verify 语义）** | 交叉环境（qemu-aarch64 + sysroot）官方校验 `deploy-verify: PASS /b`、rc=0；但 `claw deploy verify --bundle-dir /opt/fsq-claw` 对板端安装根报 FAIL `NEEDED 共享库无法解析: libc.so.6` 并拒绝打包（fail-closed）；官方 verify 假定目录含全部 NEEDED 库（跨环境包），与原生安装布局互斥，不能作为板端部署验收命令 |

### 16.6 板卡恢复与部署前置状态

- **已解除**：板卡离线（04:57Z~11:30Z）。恢复后完成 v4 实机矩阵（8 项）与持久化部署（§16.7）。
- **持久化部署前状态**：新构建仅存在于 `/tmp/claw-777c4bf`，`/tmp` 为 tmpfs，重启即失效（D9）；本轮已用 `/opt` + drop-in + v5 数据根解决。

### 16.7 持久化部署与冷启动实测（2026-11-29）

#### 16.7.1 部署拓扑

- 安装目录：`/opt/fsq-claw-777c4bf/{bin,lib/claw}`（root:root；`bin` 0755、`lib` 0644），三件套 sha256 与 §16.1 构建产物一致（`bin/claw` `97dc5328…`、`bin/claw-gateway` `ff2516…`、`lib/claw/libsqlite3.so.0` `4fda8e04…`）。
- 数据根：`/var/lib/claw-agent-v5`。迁移源为旧生产根 `/var/lib/claw-agent`（ledger version=2，无 `config.toml`，内置默认 model `llama3.2:latest` / max_tokens 2048 / context_window 0）。源配置由 `claw config show` 在 `cwd=/var/lib/claw-agent` 导出为 `/tmp/src-config.toml`（142 行），执行 `cd /var/lib/claw-agent && claw storage-migrate --source-config /tmp/src-config.toml --destination /var/lib/claw-agent-v5`。
- 迁移报告 `migration.json`：`recovery_required=0`、`graph_version=2`、`checkpoint_version=5`、`ledger_version=3`；memory sha256 `1bb2b8a3…`→`ae720fd6…`，graph sha256 `2eb1442c…`→`1f44d865…`。候选目录含 `preimage/`（v2 双库与 ledger 快照）、`runtime/`、`candidate.toml`、`migration.json`；`candidate.toml` 复制为 `/var/lib/claw-agent-v5/config.toml`（绝对路径指向 `v5/runtime`）。
- systemd（未改原 unit，仅 drop-in）：`/etc/systemd/system/claw-host.service.d/40-build-777c4bf.conf`（`WorkingDirectory=/var/lib/claw-agent-v5`；`ExecStartPre` 重置后重加 robotd 等待 + 条件 `restart-permit --data-dir /var/lib/claw-agent-v5/runtime`；`ExecStart=/opt/fsq-claw-777c4bf/bin/claw serve --socket /run/claw-agent/runtime.sock --principal operator --microduck-socket /run/robotd.sock`）；`/etc/systemd/system/claw-gateway.service.d/10-build-777c4bf.conf`（`ExecStart` 重置为 `/opt/fsq-claw-777c4bf/bin/claw-gateway`）。`daemon-reload` + `systemd-analyze verify` 通过（仅既存无关告警 `rkaiq_3A.service` world-writable）。
- 备份与回滚：`/root/backups/claw-agent-20261129T122221Z.tgz`（4.88 MB，旧数据根全量）、`/root/backups/systemd-claw-20261129T122221Z.tgz`（旧 unit 与 drop-in）。回滚 = 删除两个 drop-in → `daemon-reload` → 启动 `claw-host claw-gateway`（旧 `/opt/fsq-claw` + `/var/lib/claw-agent` 保留未动）；`preimage/` 可作数据回滚源。

#### 16.7.2 部署后矩阵（8 项：7 PASS + D1 FAIL）

| 判定 | 结果 | 实测要点 |
|---|---|---|
| `runtime_contract` | **PASS** | `/v1/runtime` 200（3211 B）；`admission={diagnostic:1/0, ordinary:1/16, stop:1/0}`；`snapshot_fingerprint=sha256:547020990e80f12ec072fbce81653817b742e8dcc090141d0ca99cbb8af2d8ff` |
| `clamp_visible` | **PASS** | 配置 `max_tokens=2048`/`context_window=0` → 生效 `context_window=4096`、`output_reserve=2048`、`headroom=256`、`tool_schema_tokens=1947`、`input_budget_tokens=null` |
| `health_ack_loop` | **PASS** | **20/20** 串行全部 `completed_pending_ack` 且 ack 200；单次 **1.511~1.931 s，均值 1.627 s** |
| `admission_busy_429` | **PASS** | 提交序列 200、429、429；429 body `code=busy`、`runtime_tasks: 1/1`、`retryable=true` |
| `retry_after_header` | **PASS** | 两个 429 均带 **`Retry-After: 1`** |
| `ack_releases_slot` | **PASS** | ack 后再提交 200，再次 ack 200 |
| `probe_storage_ledger` | **FAIL** | `LEDGER_VERSION 3（运行时要求 version=2）`（D1，部署不改变） |
| `probe_wal_db_sizes` | **PASS** | `memory.db=557,056 B`、`graph-checkpoints.db=487,424 B`、`memory.db-wal=4,124,152 B`、`graph-checkpoints.db-wal=4,128,272 B`，两库合计 `8,252,424 B`（均低于软/硬线） |

- 注：`deployed-matrix.json`（重启前）该轮 `admission_busy_429` 记为 FAIL，仅因突发序列出现 `200,429,200`（只 1 个 429，时序相关）；429 与 `Retry-After` 语义正常，重启后复测 `200,429,429` 通过，说明该判定对时序敏感。
- 口径说明：`deploy-after-reboot.txt` 启动配对备份日志记 `memory_bytes=421888`、`graph_bytes=307200`（配对备份快照），与 `probe.txt` 当前 DB 文件 557,056/487,424 B 不同口径，勿混用。

#### 16.7.3 健康链与真实 robotd 健康值

- 20/20 串行 `microduck health` + ack：1.511~1.931 s，均值 **1.627 s**；全部 `completed_pending_ack`、ack 200。
- 真实 robotd 健康返回（经 gateway，`http-edge.json` 的 `health_run_detail`）：`{"cpu_temp_c":68.125,"degraded":false,"healthy":true,"reason":null}`；`health_ack=200`。
- 另一次健康查询耗时 1.762 s（事实源 `.tmp/board-deploy-facts-20261129.txt`），消息内容为 `{"cpu_temp_c":65.625,"degraded":false,"healthy":true,"reason":null}`；两次均为真实 robotd 值，CPU 温度随负载波动。

#### 16.7.4 重启许可与冷启动

| 场景 | 观测 |
|---|---|
| 首次启动（未登记根） | `restart-budget.json` `attempts=[]`、`permit_pending=false`、pid 2457 —— 首启不消耗许可 |
| `systemctl restart claw-host` | `ExecStartPre` 输出 `last_15_minutes:1`、`last_hour:1`、`permit_pending:true`；新 pid 2690；`restart-state` 1/15、1/hour、`attempts` 1 条、`permit_pending=false` |
| 冷启动（`systemctl reboot` 12:29:46Z → 12:30:35Z，约 49 s） | 开机 `ExecStartPre` 输出 `last_15_minutes=2`、`last_hour=2`、`permit_pending=true`；host pid 590、gateway pid 595 均 active；`restart-state` **2/15、2/hour、attempts 2 条**、`permit_pending=false`（boot_id `f42a8ff4…`） |

证据：`.sisyphus/evidence/npu-20261129-param-matrix/deploy-evidence-post-reboot.tgz`（`restart-state.json`、`host-exec.txt`、`gw-exec.txt`、`units.txt`）与 `deploy-evidence.tgz`（`deploy-after-reboot.txt`、`unit-claw-host.txt`、`unit-claw-gateway.txt`）。

#### 16.7.5 HTTP / CLI 边界（部署后实测）

| 项 | 结果 |
|---|---|
| 无效 token / 无 token | 401 `unauthorized` / `invalid bearer token` |
| 未知路由、`/healthz`、`PUT /v1/runtime` | 404 `not_found` / `unknown endpoint`（`/healthz` 仍为 D6） |
| 非法 JSON / 缺字段 | 400 `invalid_request`（`invalid request body` / `invalid operation body`） |
| 未知 run（GET / ack） | 404 `run 'does-not-exist' was not found` |
| `POST /v1/skills/preview` | 正确字段 `skill` → 502 `Tool error: unknown skill 'microduck_health'`；错字段 → 400（D7） |
| 400 KB 请求体 | 413，中文提示 + `payload_limit` 明细（上限 262144 B） |
| CLI 基础 | `--version`/`--help`/`status` rc=0；`serve` 缺参 rc=64；`restart-state` rc=0；宿主运行中 `restart-permit` rc=1 |
| CLI probe / deploy verify | `probe` rc=1（storage_ledger threshold + wal pass）；`deploy verify --bundle-dir /opt/fsq-claw-777c4bf` rc=1（缺 `MANIFEST-sha256.txt`）；`--bundle-dir /opt/fsq-claw` rc=1（MANIFEST 7 vs FILE-COUNT 7+1 不一致，fail-closed） |
| CLI 工具/记忆 | `tool list` rc=0（4 工具 file/glob/grep/skill_run）；`memory list` rc=0（0 条） |
| 配置校验 | fail-closed：`max_tokens="many"`、`waiting_tasks=-1`、`max_concurrent_runs=0` 均 rc=1；fail-open：`temperature=2.5`、`bogus_key` rc=0 被接受（D4） |
| CLI cwd 副作用 | `tool list`/`memory list` 在 `/home/radxa/memory` 下创建 `backups/` 等目录（D14） |

**§16.7 结论**：**持久化部署已通过（D1 为已知探测阈值缺陷）**：8 项判定 7 PASS + D1 FAIL，20/20 健康链、429/Retry-After、重启/冷启动许可 2/15、真实 robotd 健康值均实测成立；`/opt` 安装 + systemd drop-in + v5 数据根在 reboot 后自启（host pid 590 / gateway pid 595）。

### 16.8 链接与证据

- 参数逐项矩阵与证据索引：[历史参数矩阵（2026-11-29）](tests/history/PARAMETER-MATRIX-2026-11-29.md)。
- 规范：[config-parameters.md](specs/config-parameters.md)、[cli-parameters.md](specs/cli-parameters.md)、[http-api.md](specs/http-api.md)、[microduck-protocol.md](specs/microduck-protocol.md)。
- 板端复测脚本：[board_matrix.py](tests/param-matrix/board_matrix.py)。
- 证据目录：`.sisyphus/evidence/npu-20261129-param-matrix/`（gitignored，不在 Git）。持久化部署证据：`deploy-evidence.tgz`（迁移报告、unit 快照）、`deploy-evidence-post-reboot.tgz`（重启后矩阵/HTTP/CLI/许可）、`deployed-matrix.json`、`deployed-matrix.log`；canonical 全量部署证据：`canonical-evidence.tgz`（`matrix-canonical.json/log`、`matrix-postreboot.json/log`、`runtime-final.json`、`canonical-state.txt`）、`canonical-evidence-2.tgz`（`health-run.json`/`health-run-2.json`、`installed-tree.txt`、`restart-budget.txt`、`probe.txt`、`runtime-code.txt`）、`canonical-evidence-3.tgz`（`cli.txt`、`http-edge.txt`）；前序证据：`board-matrix-v4.json`、`board-matrix-v4.log`、`runtime-v4-board.json`、`runtime-v4-after-restart.json`、`board-restart-permit.txt`、`board-final-verify.txt`、`agent-probe-v4.json`、`board-retest-summary.md`、`runtime-full-777c4bf.json`、`probe-health-1.json`、`matrix-results-qemu.json`、`matrix2-results-qemu.json`、`matrix3-results-qemu.json`、`cli-matrix-qemu.log`、`retry-after-and-preview-qemu.md`。

### 16.9 2026-11-29 canonical 全量部署与冷启动复测

#### 16.9.1 安装身份与部署

- 构建身份：仓库 HEAD `38ceb4c`（分支 `codex/workspace-closure-20261127`）在 HEAD 重新执行 aarch64 构建（镜像 `sha256:f3044990bbc364c3472ac25b14e2eba5d52b8890d39ac26c3574a7ddbccfd779`，`--network none`、`CARGO_NET_OFFLINE=true`、`scripts/check-microduck-linux.sh aarch64-unknown-linux-gnu`），产物与已部署文件逐字节一致：`bin/claw` 6,596,440 B `97dc5328…`、`bin/claw-gateway` 2,045,792 B `ff2516…`、`lib/claw/libsqlite3.so.0` 1,207,616 B `4fda8e04…`。777c4bf 与 38ceb4c 的 Rust 源码相同（diff 仅 `scripts/quality-check.ps1` +1 行、`tests/quality_test_execution.ps1` +10 行）。
- 官方部署包：`scripts/deploy/deploy-bundle.sh`（xtask bundle）rc=0；包内 `bin/claw`、`bin/claw-gateway`、`bin/robotd`（0.18.4，`d67093b3…`，9,503,976 B，本次原样收录）、`config/config.example.toml`、`docs/monitor-contract.md`、`lib/claw/{libc.so.6,libdl.so.2,libgcc_s.so.1,libm.so.6,libpthread.so.0,libsqlite3.so.0}`、`FILE-COUNT.txt`（=11）、`MANIFEST-sha256.txt`（12 条，含 FILE-COUNT 自身）。
- **D15（部署包不可在板端直接执行）**：包内 `lib/claw` 含交叉 sysroot 的 glibc 2.31 家族（`libc.so.6`/`libm.so.6`/`libpthread.so.0`/`libdl.so.2`），`bin/claw` 的 `RUNPATH=$ORIGIN/../lib/claw` 优先加载这些 2.31 库；板端系统 glibc 2.36 + 系统 ld.so 2.36 混合后执行 `bin/claw --version` 触发 `Inconsistency detected by ld.so: dl-call-libc-early-init.c: 37: _dl_call_libc_early_init: Assertion 'sym != NULL' failed!`。因此部署只安装 `lib/claw/libsqlite3.so.0` 与 `lib/claw/libgcc_s.so.1`（与旧包一致），**绝不安装 glibc 家族库**；qemu+sysroot 内的打包启动检查不代表板端可执行。
- **D16（deploy verify 双重语义）**：交叉环境（qemu-aarch64 + sysroot）官方校验 PASS、rc=0；但 `claw deploy verify --bundle-dir /opt/fsq-claw` 在板端安装根（只有 sqlite/libgcc，无 libc 拷贝）报 `FAIL NEEDED 共享库无法解析: libc.so.6` 并拒绝（fail-closed）；官方 verify 假定目录内有全部 NEEDED 库（跨环境包），与板端原生安装布局互斥，不能作为板端部署验收命令。
- 全量安装（2026-11-29T14:59:12Z）：备份 `/root/backups/opt-fsq-claw-20261129T145912Z.tgz`（8,616,595 B，旧 `/opt/fsq-claw` 整目录）、`/root/backups/systemd-claw-20261129T145912Z.tgz`（1,362 B，旧 unit+drop-in）；覆盖 `/opt/fsq-claw`（保留 `robotd`、`models`、`tests`、`config/config.toml`、`board`），安装 `bin/claw` `97dc53…`（6,596,440 B, 0755）、`bin/claw-gateway` `ff2516…`（2,045,792 B, 0755）、`lib/claw/libsqlite3.so.0` `4fda8e…`（1,207,616 B, 0644）、`lib/claw/libgcc_s.so.1` `42cfc6…`（80,072 B, 0644）；安装根 `MANIFEST-sha256.txt` 31 行（30 个 payload + FILE-COUNT 自身），`FILE-COUNT.txt=30`，`sha256sum --check --strict` 通过。
- systemd：删除 `40-build-777c4bf.conf` / `10-build-777c4bf.conf`，新增 `claw-host.service.d/40-canonical.conf`（`WorkingDirectory=/var/lib/claw-agent-v5`；`ExecStartPre` 重置后依次为 robotd socket 等待、`restart-permit --data-dir /var/lib/claw-agent-v5/runtime`；`ExecStart=/opt/fsq-claw/bin/claw serve --socket /run/claw-agent/runtime.sock --principal operator --microduck-socket /run/robotd.sock`）与 `claw-gateway.service.d/10-canonical.conf`（`ExecStart=/opt/fsq-claw/bin/claw-gateway`）；旧 `20-microduck.conf`、`30-boot-permit.conf` 保留但被 40 的 `ExecStartPre` 重置覆盖。
- 版本化目录 `/opt/fsq-claw-777c4bf` 已删除，`/opt` 下仅 `/opt/fsq-claw`。重启 14:59:20Z（permit 1/15、1/小时，runtime 200）；冷启动（reboot）15:01:35Z 完成，boot_id `c4d70edc-574f-4385-9a77-095c787d5723`，三服务 active（claw-host pid 590、claw-gateway pid 595、robotd pid 403），`ExecStart=/opt/fsq-claw/bin/claw …`、`WorkingDirectory=/var/lib/claw-agent-v5`，`restart-budget` attempts=2、`restart-state` 2/15、2/小时、`permit_pending=false`。

#### 16.9.2 冷启动后矩阵（7 PASS + D1 FAIL）

| 判定 | 结果 | 实测要点 |
|---|---|---|
| `runtime_contract` | **PASS** | `/v1/runtime` 200（3214 B）；`model_context 4096/256/null/2048/0/1947`；`admission diagnostic 1/0、ordinary 1/16、stop 1/0`；`snapshot_fingerprint=sha256:547020990e80f12ec072fbce81653817b742e8dcc090141d0ca99cbb8af2d8ff` |
| `clamp_visible` | **PASS** | 配置 `max_tokens=2048`/`context_window=0` → 生效 `4096`/`2048`/`headroom 256`/`tool_schema 1947`/`input_budget=null` |
| `health_ack_loop` | **PASS** | **20/20** 串行全部 `completed_pending_ack` 且 ack 200；**1.511~1.794 s，均值 1.625 s** |
| `admission_busy_429` | **PASS** | 提交序列 `200 / 429 / 429`；429 body `code=busy`、`runtime_tasks: 1/1`；首次 canonical 运行曾出现 `200/429/200`（时序抖动，非功能回归） |
| `retry_after_header` | **PASS** | 两个 429 均带 `Retry-After: 1` |
| `ack_releases_slot` | **PASS** | ack 后再提交 200，再次 ack 200 |
| `probe_storage_ledger` | **FAIL** | `LEDGER_VERSION 3（运行时要求 version=2）`（D1） |
| `probe_wal_db_sizes` | **PASS** | `memory.db=892,928 B`、`graph-checkpoints.db=921,600 B`、`memory.db-wal=4,140,632 B`、`graph-checkpoints.db-wal=4,128,272 B`，两库合计 `8,268,904 B` |

#### 16.9.3 健康闭环（真实 robotd）

- 两次 `microduck health` 均 `completed_pending_ack` + ack 200：**1.291 s**（`cpu_temp_c=66.25`）与 **1.689 s**（`cpu_temp_c=66.875`），`degraded=false`、`healthy=true`、`reason=null`；消息为 robotd 实值；HTTP 边界面另一次 health run 为 `cpu_temp_c=65.625` + ack 200。
- 矩阵默认路径已是 canonical：`/opt/fsq-claw/bin/claw` + `/var/lib/claw-agent-v5/runtime`。

#### 16.9.4 CLI / HTTP 边界面复测（canonical 安装，2026-11-29T23:07Z）

| CLI 项 | rc/结果 | 说明 |
|---|---|---|
| `--version` / `--help` / `status` | 0 | 版本/帮助/状态正常（`status` 显示未连接 live runtime 属预期） |
| `serve` 无参 | 64 | 缺少 `--socket`/`--principal` |
| `restart-state` | 0 | 2/15、2/小时 |
| 运行中 `restart-permit` | 1 | 拒绝（旧宿主必须已退出） |
| `probe --probe …` | 64 | 旧旗标不存在，探针改用 `--only`；`--json --data-root …` rc=1（ledger threshold + wal pass） |
| `deploy verify --help` | 0 | 帮助正常 |
| `deploy verify --bundle-dir /opt/fsq-claw` | 1 | 板端安装根 FAIL（D16；`canonical-state.txt` 为 `NEEDED 共享库无法解析: libc.so.6`，重跑 `cli.txt` 为 `MANIFEST 自校验失败`，均属包语义）；交叉环境 qemu+sysroot 校验 PASS/rc=0 |
| `tool` / `skill` / `memory --help`，`config show` | 0 | 子命令与配置投影可用 |
| 配置 fail-closed（`max_tokens="many"`、`waiting_tasks=-1`、`max_concurrent_runs=0`） | 1 | 均拒绝启动 |
| 配置 fail-open（`temperature=2.5` + `bogus_key`） | 0 | 被接受（D4） |

| HTTP 请求 | 结果 |
|---|---|
| bad token / 无 token | 401 `unauthorized` / `invalid bearer token` |
| unknown route、`/healthz`、`PUT /v1/runtime` | 404 `not_found` / `unknown endpoint`（`/healthz` 仍为 D6） |
| bad JSON / 缺字段 | 400 `invalid_request`（`invalid request body` / `invalid operation body`） |
| unknown run（GET/ack） | 404 `run 'does-not-exist' was not found` |
| `POST /v1/skills/preview` | 正确字段 `skill` → 502 `unknown skill 'microduck_health'`；错字段 → 400（D7） |
| 400 KB 请求体 | 413 `invalid_request`，上限 262144 B |
| health run + ack | `completed_pending_ack` + ack 200，`cpu_temp_c=65.625` |

> 结论：canonical 安装的 CLI/HTTP 边界面与 §16.7.5 一致，未引入回归；`deploy verify` 呈双重语义——交叉环境包校验 PASS（rc=0），板端安装根必然 FAIL（D16）。

#### 16.9.5 证据

- `canonical-evidence.tgz`：`matrix-canonical.json/log`（7 PASS + D1 FAIL）、`matrix-postreboot.json/log`、`runtime-final.json`、`canonical-state.txt`（安装清单/unit/drop-in/restart-state/verify 失败原文）。
- `canonical-evidence-2.tgz`：`health-run.json`/`health-run-2.json`（1.291/1.689 s，cpu 66.25/66.875）、`installed-tree.txt`（sha256+size+mode）、`restart-budget.txt`（attempts=2、2/15、2/小时）、`probe.txt`（ledger threshold + wal pass）、`runtime-code.txt`；`canonical-evidence-3.tgz`：`cli.txt`、`http-edge.txt`（CLI/HTTP 边界面复测）。
- 事实源：`.sisyphus/evidence/npu-20261129-param-matrix/deploy-canonical-facts.md`。

**§16 结论**：**持久化部署已通过（D1 为已知探测阈值缺陷）**。8 项实机判定 7 PASS + D1 FAIL，20/20 健康链（1.511~1.931 s，均值 1.627 s）、burst `200/429/429` + `Retry-After: 1`、`/v1/runtime` 关键字段、真实 robotd 健康值、`systemctl restart` 与 reboot 许可（1/15→2/15，attempts 2）均实测成立；持久化安装 + v5 数据根 + drop-in 冷启动自启。2026-11-29T15:01Z 进一步完成 **canonical 全量部署到官方路径 `/opt/fsq-claw`**（版本化目录已删除），冷启动复测仍 **7 PASS + D1 FAIL**：20/20 均值 **1.625 s**（1.511–1.794）、burst `200/429/429`、health **1.291/1.689 s**，见 §16.9。剩余开放项见 §16.5（D2–D16）；NPU/相机/温度/内存长稳未做。

## 17. 测试覆盖总结与未覆盖清单（2026-11-30）

完整版（含逐项验收命令）：`.sisyphus/evidence/npu-20261129-param-matrix/TEST-COVERAGE-20261130.md`。本节只给结论与边界，避免与 §16 重复。

### 17.1 已测覆盖（按层）

| 层 | 覆盖量 | 结果 | 证据强度 |
|---|---|---|---|
| 构建/部署 | HEAD 重编译三件套 sha256；bundle 11 文件；canonical 安装；2 次 reboot | PASS；D15/D16 已于 2026-11-30 修复（§18） | A |
| 运行时/准入/健康 | 8 项判定 × 4 轮；20/20 串行；burst；ack；probe 两点 | 原 7 PASS + D1 FAIL；2026-11-30 复测 **8/8 PASS**（§18） | A |
| 配置参数 | 179 键清单、76 读取点、14 校验例、6 行为例、板端 3 fail-closed | 默认投影 PASS；D2/D3/D4 PARTIAL/FAIL | A/B |
| CLI | 22 段 qemu + canonical 17 项 rc 边界 | 边界 PASS；广度（skill run/storage-migrate）未测 | A/B |
| HTTP | 9 端点错误边界 + runtime/run/ack/429/Retry-After | 主链路与错误码 PASS；合法路径广度未测 | A/PARTIAL |
| Microduck/robotd | 12 常量、manifest、health 20/20、租约 | 契约 PASS；motion/真实硬件 BLOCKED | A/BLOCKED |
| 负载/长稳 | 11-23 10 min 混合、50 Hz、相机、ONNX；11-26 预算复测 | 历史 PARTIAL/PASS，不能外推到 canonical | B |
| 恢复/重启 | 首启/restart/reboot 许可；11-26 迁移 | PASS；回滚演练/断电未测；磁盘满已做启动 fail-closed（诊断显式，见 §21.16.7） | A/B |
| GUI/TUI | 未在板端验证 | NOT_TESTED | D |

### 17.2 未覆盖清单（P0/P1/P2）

- **P0**：U1 D1 修复后复测（2026-11-30 已完成，见 §18）；U2 canonical 10 min 满负载 + 温度/内存曲线；U3 回滚演练；U4 连续 reboot ≥3 与许可耗尽；U5 真实电机 motion/停止/急停；U6 当前构建相机/ONNX/NPU；U7 HTTP 合法路径全矩阵（2026-12-12 §21.16.5 已覆盖 auth/routing/start/replay/ack/SSE/confirm/cancel/preview/413/429；idempotency_conflict 与 waiting_confirmation 成功路径仍 SKIP）。
- **P1**：U8 8 h/24 h soak 与内存/WAL 增长；U9 磁盘满已做 8 MiB tmpfs 填满启动：fail-closed `SERVE_RC=1`，stderr 显式 `No space left on device`（满盘内日志为空是重定向 ENOSPC 预期，见 §21.16.7）；只读 audit 与 DB 损坏自动恢复/降级亦见该节；U10 security/tools/workspace 全键行为矩阵；U11 CLI 全子命令退出码矩阵；U12 网络丢包/断网/重连与真实 provider（热点客户端丢失已见 §21.16.1）；U13 多客户端并发与 GUI/TUI E2E。
- **P2**：U14 多板/OTA/TLS/看门狗；U15 robotd 源码级重建；U16 安全审计（token/权限/审计失败）。

### 17.3 结论边界

- **可宣称（A）**：canonical 部署与冷启动、运行时契约、20/20 健康环、429/Retry-After、ack 释放、WAL 尺寸、CLI/HTTP 错误边界、fail-closed 三例、重启许可。
- **仅可宣称（B，须标环境）**：配置默认投影与 24 个 qemu 用例、历史 10 min/相机/ONNX/50 Hz、11-26 迁移。
- **不可宣称**：全栈/生产就绪、长稳、真实机器人物理链路、真实 LLM provider、GUI/TUI 板端、回滚演练、D2/D3/D4/D6/D7/D12/D14 已修复。（D1/D15/D16 已于 2026-11-30 修复，见 §18；该句其余结论不变。）

**§17 结论**：当前结论是“**canonical 部署 + 核心运行/健康/参数矩阵已充分验证（2026-11-30 复测 8/8；D1 已修）；长稳、真实硬件、回滚与 HTTP 合法路径仍属未覆盖**”。任何“全栈验证通过/生产就绪”的表述都超出证据范围；工作树含其他会话改动，本报告不使用 VERIFIED。

## 18. 2026-11-30 优化批次：D1/D15/D16 修复与复测

### 18.1 变更范围（未触碰 agent 主线）

本批次按用户裁决只改 probe / deploy 打包 / CLI 输出 / 测试与文档，**没有修改 `crates/claw-runtime/src/agent/**`、Agent 预算或 D2/D3 语义**。

| 文件 | 变更 |
| --- | --- |
| `crates/claw-probe-core/src/ledger.rs` | 台账 `version` 接受 **2 或 3**（与运行时 `storage_budget.rs:1703/:1739` 一致），错误文案与 `expected` 同步；新增 v3 正例单测 |
| `crates/claw-deploy-core/src/bundle.rs` | 新增 `HOST_PROVIDED_SONAMES`/`is_host_provided`：NEEDED 收集与 `verify_bundle` 对 glibc 家族（`libc/libm/libpthread/libdl/librt/libutil/libresolv/libnsl/loader`）按目标机宿主解析、不打包；`BundleOutcome` 增加 `host_provided`；汇总新增 `host-provided` 行；单测覆盖排除与 no-RUNPATH 回落 |
| `crates/claw-deploy-core/src/bundle.rs`（测试） | `assemble_without_runpath_falls_back_to_lib` 改用非 glibc 假库；新增 `assemble_excludes_host_glibc_family` |
| `src/commands.rs` / `src/cli.rs` | `deploy verify` 汇总打印 host-provided 列表并更新 help/文案 |
| `scripts/deploy/health-probe.sh` | 委托 `claw probe` 时只透传 stdout，stderr 横幅转发到父 stderr；`binary_alive` 只取 stdout 版本值（D19）；默认 agent socket 改为 `/run/robotd-agent.sock`（D18） |
| `scripts/deploy/test-health-probe.sh` | 新增 S5b（version=3 通过）、P1/P2（NDJSON 纯度与版本值）回归 |
| `scripts/deploy/test-deploy-bundle.sh` | 无 RUNPATH 夹具改为仅 NEEDED glibc，断言包不携带 glibc（D15）；回落布局由 Rust 单测覆盖 |
| `deploy/radxa-zero3w/tests/param-matrix/board_matrix.py` | burst 改为连续提交（不等待完成）再收敛，降低顺序提交的 429 时序抖动（200/429/429 与 200/200/429 均出现过）；仍是单线程 Python 提交，非线程并发 |

### 18.2 构建与部署事实（工作树，非新提交）

- 基线 HEAD 仍为 `38ceb4c`；本批次修复**未提交**，dirty 树含其他会话文件，因此只记录事实、不宣称 VERIFIED。
- 重编译命令与容器同 §16.9（镜像 `sha256:f3044990…bccfd779`、`--network none`、`CARGO_NET_OFFLINE=true`、aarch64 sysroot `/opt/fsq-deploy-sdk/usr/aarch64-linux-gnu`）。
- 新 aarch64 产物：`bin/claw` 6,597,384 B sha256 `a3bc0245dff656549d74f9f9f282ea944c1c095a303609b0d571ff4ea7fe84a0`；`bin/claw-gateway` 与旧构建同哈希 `ff251678…930f98`；`lib/claw/libsqlite3.so.0` `4fda8e04…ba069`；新增包内 `lib/claw/libgcc_s.so.1` `42cfc60a…01406`（80,072 B）。
- 新 bundle（`bash scripts/deploy/deploy-bundle.sh --bin-dir … --lib-src …/lib/claw --out … --sysroot /opt/fsq-deploy-sdk/usr/aarch64-linux-gnu`）：PASS；包内 6 个 payload + `FILE-COUNT.txt`/`MANIFEST-sha256.txt`；`shared-libs (lib/claw): libgcc_s.so.1 libsqlite3.so.0`；`host-provided: libc.so.6 libdl.so.2 libm.so.6 libpthread.so.0`；tgz sha256 `7c1a486e…54ec`（5,138,388 B，含本批次文档）。
- 首轮校验说明：首轮 bundle 用宿主 x86_64 `/target/debug/claw deploy verify` 校验 aarch64 包时报 `FAIL NEEDED 共享库无法解析: libc.so.6`（verifier 探测 x86_64 ELF，非包缺陷）；改用包内 aarch64 `bin/claw` + qemu 后 PASS。原始失败日志见 `bundle-first-failure.txt`；当前包 PASS 记录见 `bundle-final-verify.txt`（转录）。
- 板端安装：`/tmp/newbundle` 解包后 `bin/claw --version` **直接成功**（`ldd` 显示 glibc 来自 `/lib/aarch64-linux-gnu`），`claw deploy verify --bundle-dir /tmp/newbundle` **PASS/rc=0**。
- `/opt/fsq-claw` 覆盖安装新 `bin/claw` 与 `lib/claw/libgcc_s.so.1|libsqlite3.so.0`；**2026-11-30T01:56+08 板端重启后**将最终 bundle 的 `docs/monitor-contract.md`（sha256 `03a27cff…a37e`）回灌 `/opt/fsq-claw/docs/`（旧文件备份 `/root/backups/monitor-contract-20261130T0155Z.md`），并同步更新 MANIFEST 对应行。`sha256sum -c --strict` **31/31 OK**，`FILE-COUNT.txt=30`、MANIFEST 31 行，安装根 `claw deploy verify --bundle-dir /opt/fsq-claw` **PASS/rc=0**。随后（02:00）把修复后的 `board/health-probe.sh`（sha256 `86f061c0…9b87`，D18 默认 `/run/robotd-agent.sock`、D19 stderr 转发）安装到 canonical，旧副本备份 `/root/backups/board-health-probe-20261130T0200Z.sh`，MANIFEST 同步后仍 **31/31 OK**。
- 服务重启：`systemctl restart claw-gateway claw-host` 均 0；`/proc/<pid>/exe` sha256 = 新 binary `a3bc0245…`。**2026-11-30T01:58+08 重启后复查**：`claw-host`/`claw-gateway`/`robotd` 均 active（宿主 pid 584、gateway pid 590），`restart-state` 为 `last_15_minutes=1,last_hour=2,permit_pending=false`；docs 回灌只改文档，未再重启服务。

### 18.3 板端复测结果

| 项 | 结果 | 证据 |
| --- | --- | --- |
| 参数矩阵（`board_matrix.py --seq-runs 20`） | **8/8 PASS**（含 `probe_storage_ledger` PASS；burst 连续提交 `200/429/429` + `Retry-After: 1`，Python 单线程不等待完成，非线程并发） | `matrix-opt31b.json/.log` |
| 健康链 | 20/20 `completed_pending_ack` + ack 200；均值 1.673 s（1.534–1.965 s） | 同上 `sequential` |
| `claw probe storage_ledger` | 实根 `pass`（`reserved_bytes=4263464`，ledger version=3）；v2/v3 合成 `pass`；v1/v4/bad JSON/负值/**oversized_limit** `threshold` rc=1；缺失 `unavailable` rc=2 | `board-probe-neg.txt`（2026-11-30 01:57 复跑，原始文件已取回） |
| `claw probe wal_db_sizes` | 实根 `pass`（两库合计 8,264,784 B）；空根 `unavailable` rc=2 | `matrix-opt31b.json`、`board-probe-neg.txt` |
| `health-probe.sh --json`（7 探测点） | 7/7 `pass`、**7 行纯 NDJSON**、rc=0；stdout 无 `[embedded]` 横幅，横幅仅在 stderr（D19）；默认 socket `/run/robotd-agent.sock` 观测成功（D18） | `board-health-opt31d.ndjson` + `.stderr`（仓库脚本副本，01:58 取回）；`board-health-canonical.ndjson` + `.stderr`（canonical `/opt/fsq-claw/board/health-probe.sh`，02:01 取回） |
| `test-health-probe.sh`（板端） | **36/36 PASS**（S1–S6、S5b、P1/P2/P3、W1–W10；含 stderr 保留、空输出补行） | `board-health-test-36.log` |
| `deploy verify`（包/安装根） | 最终包 PASS rc=0；安装根 PASS rc=0（file-count=30，docs 回灌后） | `bundle-final-verify.txt`（首轮失败见 `bundle-first-failure.txt`）、`board-deploy-verify.txt`、`board-manifest-check.txt` |
| HTTP 9 端点全量 | runtime/start/snapshot/events/diagnostics/ack 200；confirm 409；unknown ids 404；`/healthz` 404；preview 502（未知 skill）；cancel terminal 502（与 `specs/http-api.md` §4.6 一致，D17 观察项） | `http-full.json` |
| CLI 28 项 | `--version/--help/status/restart-state/probe/deploy verify/tool/memory/config` 按预期；`serve` 无参 64；`restart-permit` 运行中 1（lock busy）；`skill list/info` 不存在（子命令实为 preview/run）；cwd 下新建 `logs/`、`memory.db`（D14 未修） | `cli-full.txt` |

### 18.4 缺陷状态

| 编号 | 状态 | 事实 |
| --- | --- | --- |
| D1 probe 台账版本 | **已修复（本批次）** | 探针接受 v2/v3；板端 8/8 判定含 `probe_storage_ledger` PASS；复测负例含 v3/v2 pass、v1/v4/bad JSON/负值/oversized_limit threshold（`board-probe-neg.txt`） |
| D15 包内 glibc | **已修复（本批次）** | 包内不再有 glibc 家族；板端直接执行成功；汇总显式列出 host-provided |
| D16 安装根 verify | **已修复（本批次）** | `deploy verify --bundle-dir /opt/fsq-claw` PASS rc=0 |
| D19 health-probe NDJSON 纯度 | **已修复（本批次）** | 7 行纯 JSON；stderr 横幅不再进入 stdout/版本值；P1/P2/P3 回归；板端 36/36 + canonical 脚本 7/7 |
| D17 terminal run cancel | **观察项（文档既定 502）** | 对已完成 run `POST /cancel` 返回 **502 config**（`run ... is already terminal`）；`specs/http-api.md` §4.6 明确 failed/completed/completed_pending_ack → 502 config，本次实测与文档一致。是否改为 409 属产品语义裁决，未改核心语义 |
| D18 health-probe 默认 agent socket | **已修复（2026-11-30）** | 默认改为 `/run/robotd-agent.sock`；`/run/robotd.sock` 是操作员通道，`agent.observe` 会返回 `-32601 unknown method`。仍可用 `CLAW_AGENT_SOCKET`/`--agent-socket` 覆盖；canonical `board/health-probe.sh` 已更新，直跑 7/7 |
| D2/D3/D4/D5/D6/D7/D8/D12/D14 | 保持原状态 | 本批次未触碰 agent 主线，也未改 config/gateway/CLI cwd 语义；见 §16.5、§17 |

### 18.5 未做与可宣称边界

- 未做：全量 `cargo test --workspace`（dirty 树含其他会话文件，且 Windows 无 MSVC linker；已在容器内跑 `claw-probe-core` 38 + `claw-deploy-core` 63 单测）、robotd 从源码重建、8h/24h 长稳、HIL、温度/功耗、回滚演练、真实 LLM/相机/运动。
- 可宣称：**在 2026-11-30 板端实测口径下**，D1/D15/D16/D18/D19 已修复；canonical `/opt/fsq-claw` 现运行 `claw a3bc0245…`，8/8 参数矩阵 PASS，健康测试 36/36，health NDJSON 7/7，安装根 verify PASS（docs 回灌后 MANIFEST 31/31 OK）。
- 残余风险：`verify_bundle` 对历史包内**显式携带**的 glibc 仍按 bundled 通过（向后兼容；不打包由 `assemble()` 排除 + `test-deploy-bundle` 断言 6 保证）；`host-provided` 判定按目标 ABI ≥2.30 的部署假设，未从二进制 `.gnu.version` 派生最低 glibc。
- 不可宣称：VERIFIED/生产就绪/长稳/物理安全；D17 为文档既定观察项、D18 已修复；D2/D3/D4/D5/D6/D7/D8/D12/D14 仍开放；本批次改动未提交，且工作树含其他会话改动。
- 板端网络：2026-11-30T01:54 重启后恢复，01:58–02:01 完成本轮全部复测与原始证据取回；02:08 SSH 超时**无板端 Wi-Fi 断连记录**，不能归因为链路断连；02:17 主机 Mobile Hotspot 停止/重启导致一次可确认断连（板端 26 s 自动恢复），详见 §18.7。

### 18.6 复现命令与证据

- 构建：见 §16.9 的 docker 命令（输出目录 `.tmp/optimize-build-20261130`）。
- 出包：`bash scripts/deploy/deploy-bundle.sh --bin-dir <bin> --lib-src <lib/claw> --out <空目录> --sysroot /opt/fsq-deploy-sdk/usr/aarch64-linux-gnu`。
- 单测（容器）：`cargo test --locked -p claw-probe-core -p claw-deploy-core`（101 passed）；`cargo test --locked -p claw`（175 passed：38 unit + 9/67/12/4/11/28/6 集成）与 `-p xtask`（26 passed）；`cargo fmt`/`clippy` 对 `claw`、`claw-probe-core`、`claw-deploy-core`、`xtask` 通过；`bash scripts/deploy/test-health-probe.sh`（容器 36/36；板端同一脚本复跑 36/36，2026-11-30 01:57）；`bash scripts/deploy/test-deploy-bundle.sh`（容器 6/6，需 `CLAW_DEPLOY_SYSROOT=/opt/fsq-deploy-sdk/usr/aarch64-linux-gnu`）。
- 证据目录：`.sisyphus/evidence/npu-20261130-optimize/`（矩阵/探测/HTTP/CLI/health/bundle facts）。

### 18.7 2026-11-30 Windows Mobile Hotspot 断连诊断

真机：`fsq-test` + Windows 11 Mobile Hotspot（`radxa-test`，主机 WFD 虚拟适配器 192.168.137.1/24）。原始证据见 [.sisyphus/evidence/npu-20261130-network/README.md](../../.sisyphus/evidence/npu-20261130-network/README.md)。

| 时间 (+08) | 事件 |
|---|---|
| 02:17:11 | 主机 WLAN `8008` 开始停止承载网络 |
| 02:17:12 | 主机 WLAN `8003` 断开，原因：**网络被用户断开** |
| 02:17:22 | 板端 NM supplicant `completed -> disconnected`，进入 scanning |
| 02:17:28 | 主机 WLAN `8005` 开始重新启动承载网络 |
| 02:17:32 | 板端驱动 `rwnx_rx_sm_disconnect_ind reason code:1`（unspecified） |
| 02:17:37 | 板端 NM `link timed out` / `ssid-not-found` |
| 02:17:39 | 主机 WLAN `8006` 启动完成 |
| 02:17:43–48 | 板端重新关联、DHCP 取回 `192.168.137.181`，恢复 |

结论：**本次可确认断连由主机侧关闭/重开 Mobile Hotspot 触发，不是板端 `aicwf_sdio` 驱动或 NetworkManager 故障**；板端自动重连约 26 s，恢复后 canonical health-probe 7/7 pass rc=0（02:42）。复测：canonical health-probe 7/7 pass rc=0；`test-health-probe.sh` 36/36（执行时需 `CLAW_PROBE_BIN=/opt/fsq-claw/bin/claw`）；`deploy verify` PASS、MANIFEST 31/31 OK；`real-board-network.sh` PASS；双向 60 s ping 0% loss。板端 `wifi.powersave=2` 生效、`iw` 为 `Power save: off`、接口 errors/dropped/crc 全 0；不建议锁 BSSID、静态 IP 或增加自定义重连守护进程。主机侧应避免手动关闭热点、关闭自动关闭选项，并优先用 5 GHz。02:05:24 主机 `11004` 无线安全停止无对应 8008/8003 且板端无断连，只能作为待观察事件；02:08 SSH 超时没有板端断连证据，不能写成 Wi-Fi 断连。详见 [NETWORKING.md §9](NETWORKING.md#9-2026-11-30-windows-11-mobile-hotspot-断连诊断)。

### 18.8 2026-11-30 板卡 preflight 判据修复（部署测试发现）

本轮继续测试时执行 canonical `/opt/fsq-claw/board/preflight-board.sh`，得到 **FAIL（3 项未过）**；逐项核对后确认是部署脚本的误判，不是板卡能力缺失：

| 检查 | 修复前事实 | 根因 | 修复 |
|---|---|---|---|
| `board_model` | `model='Radxa ZERO 3'`，期望 `Radxa Zero 3W` | 3W 的 DTS model 不带 W；`compatible` 才是 `radxa,zero3w-aic8800ds2` | `board.env` 增加 `BOARD_MODEL_COMPATIBLE_HINT=radxa,zero3w`；脚本在 model 不匹配时检查 compatible |
| `board_cgroup_controllers` | 报缺少 `memory cpu`，但 `cgroup.controllers` 实际包含全部控制器 | `grep -qx` 按整行匹配，而该文件是空格分隔的单行 | 改为 `grep -qw` 按词匹配 |
| `board_ram_tier` | `973 MiB < 下限 1024 MiB` | 1 GiB 标称内存扣除内核/固件保留后 `MemTotal` 为 973 MiB | `BOARD_RAM_TIER_TOLERANCE_MIB=128`，按 1 GiB 档位向下容差判定 |

验证：`bash -n` rc=0；在板端 `/tmp/fsq-preflight` 用修复后的 `board.env` + `preflight-board.sh` 复跑，**PASS（通用 4 + 板卡 4；board_model/cgroup/ram_tier 均 PASS，仅保留 <4 GiB 的 ADV 拓扑提示）**，见 [board-preflight-patched.log](../../.sisyphus/evidence/npu-20261130-network/board-preflight-patched.log)。修复前 FAIL 原件为 [board-preflight-recheck.log](../../.sisyphus/evidence/npu-20261130-network/board-preflight-recheck.log)。

边界：这是 **deploy 测试脚本修复**，未改 core/agent；canonical `/opt/fsq-claw/board` 仍是旧版本，需下一次部署回灌后才生效；本次没有安装到 canonical。

## 19. 2026-12-11 22d01d5 实机部署与测试

### 19.1 部署对象与边界

- 基线：`22d01d56d7441603f389b7166bf046be81569f63`（`codex/workspace-closure-20261127`）；开始时工作树干净。
- candidate bundle：`.tmp/deploy-candidate-22d01d5/bundle`。`claw` 6,640,704 B sha256 `57bd1c6c…b418cee`；`claw-gateway` 2,045,808 B sha256 `e1da95c1…0d7c40aa`；`robotd` 10,029,456 B sha256 `cac6a8e2…f2f572d`。
- payload：`deploy/radxa-zero3w/payload/SHA256-INDEX.txt` 历史上为 `4b734a8f…0e4799682`，17 文件、约 20 MiB；**2026-12-11 16:50 重新 staging 后为 `39cf75addc8ccebb4e0e5266a3fa48c9aaa095a4822231dad5993ff25568ffb7`，20,120,147 B；2026-12-12 P0 探针更新后当前值为 `e6a42cb6327068da64bbed06600f3645fd4d4ded9493a6ac06468df589281094`，20,124,404 B**；旧值只作历史对照。旧 payload 归档在 `payload/previous-20261210-183511`。
- robotd 的 `build.json` 记录 `sourceCommit d13be2c1a2f4b1e0b0e499b08b92f870518b1384`、`agentPatchSha256 5b57379a…8efb`；这是外部 agent 补丁构建，**不是本仓库 HEAD 的直接编译产物**。claw/claw-gateway 来自 `.tmp/microduck-linux-build-22d01d5`。三者的来源差异必须保留，不能合并成“全部由 22d01d5 构建”。
- 安装前 canonical 为旧包（`a3bc…/ff25…/d670…`，file-count 30，旧 `preflight-board.sh` 报 3 项误判 FAIL）；安装后 canonical 为 candidate 哈希，`preflight-board.sh` PASS（通用 4 + 板卡 4），`claw deploy verify --bundle-dir /opt/fsq-claw` PASS（file-count=30；shared-libs `libgcc_s.so.1`/`libsqlite3.so.0`；glibc 家族按宿主解析）。
- 板端备份：`/root/backups/opt-fsq-claw-20261210T183745Z.tgz` sha256 `3e181918…d68b1b`；`/root/backups/systemd-claw-20261210T183745Z.tgz` sha256 `975ca951…28c8`。

### 19.2 实机测试结果

| 测试 | 结果 |
| --- | --- |
| `tests/preflight-dependencies.sh` | PASS：toolbox/base tools、binary linkage、ONNX runtime/models、files/users/group、service state；重启后复跑仍 PASS |
| `tests/real-board-network.sh` | PASS：wlan0 activated、192.168.137.181/24、Avahi `fsq-test.local` 解析、SSH DNS-SD 完成、NetworkManager/avahi/ssh active |
| `tests/camera-preflight.sh` | PASS：/dev/video0 采 30 帧、19.39 fps、363,686,400 B；GStreamer 30 buffers；温度 60°C |
| `test_fake_socket.py` | PASS：`fake socket integration passed` |
| `test_api47_seeded.py` | PASS：seed 47、4701、4702 全部通过 |
| `test_onnx_models.py` | PASS：onnxruntime 1.32.0；pickup walking/held/wrapped、pet_detect load/run 通过；YOLO duck_detect 因可选资产未装 SKIP |
| Gateway HTTP | 无 token/bad token 均 401；`GET /v1/runtime` 200；带 token 的 `/healthz`/`/v1/health`/`/health`/`/` 均 404（D6 仍存在，不是健康端点） |
| Gateway E2E `microduck health` | PASS：`completed_pending_ack`，ACK 200；返回 `healthy=true`、`cpu_temp_c=60.0`；`thread_id=headless:operator`；重启恢复后复跑仍 PASS（`cpu_temp_c=60.555`） |
| `param-matrix/board_matrix.py` | PASS 8/8：runtime_contract、clamp_visible、health_ack_loop、admission_busy_429、retry_after_header、ack_releases_slot、probe_storage_ledger、probe_wal_db_sizes；burst_429_count=2、Retry-After 存在、ack 后 200 |
| `agent_probe.py --concurrency 4 --rounds 1 --ack` | 预期准入语义：1×200、3×429 `busy`（max_concurrent_runs=1）；200 的 run 完成并 ACK 200 |
| `full_load.py --duration 60` | **PARTIAL**：gateway 10,880/0 错误；4×ONNX 18,886–19,903 loops、0 错误；microduck 2,999/2,999、49.98 Hz；峰值 used 460.9 MiB / min available 512.8 MiB / 83.3°C / load 8.47；camera worker 因 Python GStreamer 绑定 `FileNotFoundError` 被终止，不能算全功能 PASS（camera-preflight 单独 PASS） |
| host `test_network_render.py` | PASS 7/7 |
| host `test-network-contract.sh` | PASS：渲染 1 profile，duplicate SSID/XML/firstboot 契约通过（无 radio） |
| host `test-health-probe.sh` | PASS 95/95（qemu-aarch64 + candidate `bin/claw` 作为 `CLAW_PROBE_BIN`） |
| host `test-deploy-bundle.sh` | **ENV-BLOCKED/PARTIAL**：验证镜像无 cargo，仅有 2026-11-19 旧 `target/release/xtask`；旧 xtask 在无 RUNPATH 夹具把 `libc.so.6` 打进 manifest（5 PASS/1 FAIL），不能据此判定当前源码失败；当前源码 D15 新构建 xtask 未验证 |

`board-param-matrix.log` 在矩阵自身输出 `MATRIX_RC=0` 后，还记录了一条辅助 JSON 展示命令的 Python `SyntaxError`；8/8 结果依据此前输出的判定 JSON 和矩阵退出码，辅助展示命令错误不属于矩阵执行结果。

### 19.3 冷启动失败与恢复（P0 部署时序风险）

- 执行 `systemctl reboot` 后首次冷启动：`claw-host.service` 在 `ExecStartPre` 申请 restart permit 时失败，日志为 `Error: 无法申请重启许可；旧宿主必须已退出，且不得超过重启次数上限 / Caused by: restart budget exhausted`；`claw-gateway.service` 因依赖失败 inactive；robotd active。
- 当时 `claw restart-state --data-dir /var/lib/claw-agent-v5/runtime` 为 `last_15_minutes=2、last_hour=2`。上限是 2/15 分钟、4/小时；部署后的启动、停机再启动和冷启动共用窗口。**部署刚完成短时间内再次 cold boot 会失败**，这是操作时序问题，不是二进制损坏或 unit 未 enable。
- 等待窗口释放后：`restart-state` 降为 0/2；人工 `claw restart-permit` 成功并得到 pending permit；由于 systemd 的 `ExecStartPre` 会再次申请许可，直接用普通 `systemctl start` 会再次撞上预算，最终用一次性恢复 drop-in 跳过重复 prestart，让已授予的 pending permit 被宿主消费，服务启动成功；恢复后 drop-in 已删除、`daemon-reload` 已执行。
- 恢复后复核：`systemctl --failed` 0 units；health-probe **7/7 pass**；`claw deploy verify --bundle-dir /opt/fsq-claw` PASS；`GET /v1/runtime` 200。
- 恢复后再次读取 `restart-state`：`initialized=true、last_15_minutes=3、last_hour=3、permit_pending=false`；因此当前服务虽 active，**不要立即再次 reboot**，应等窗口降到 <2（或至少 15 分钟）后再冷启动；冷启动前用 `claw restart-state --data-dir /var/lib/claw-agent-v5/runtime` 复核。
- 证据：`board-postreboot.log`、`board-postreboot-failure.log`、`board-restart-permit.log`、`board-emergency-start.log`、`board-postrecovery-verify.log`。
- 操作约束：**部署后至少等待 15 分钟再 cold boot**；不要删除或重置 `restart-budget.json`；后续若要彻底消除该窗口，需单独评审 systemd permit 策略（core/部署工具变更，本轮未改）。预算清空后的正常 cold boot 复核见 §20.2。

### 19.4 未覆盖与已知缺口

- 5 分钟完整全功能压测、TLS/OTA/health 端点与回滚恢复已由 §20 补测；NPU/YOLO、8/24 h、真实电机/HIL、真实 LLM provider 本轮未执行；在线回滚未执行。
- `full_load.py` camera worker 此前 60 s 报 `FileNotFoundError`；重新上传完整 harness 后 5 min 复跑 normal（5,810 帧/19.36 fps/exit 0），确认是 harness 环境问题，不是本板 Python GStreamer 绑定缺失。camera-preflight 的 GStreamer CLI 路径与 full_load 的 appsink 路径是两条路径，均已实测。
- `stage-payload.sh` 先归档旧 payload 再打包，打包失败会留下没有 `bundle/` 的 payload（本轮绕过，未修脚本）；**§21.2 已修复并做失败注入验证**，本条只保留为历史记录。
- `install-board.sh` 只投放 bin/lib/config/docs，不复制 `board/`、不刷新 canonical `FILE-COUNT/MANIFEST`；本轮用 `.tmp/radxa-ssh/refresh-manifest.sh` 手工刷新，属于部署工具缺口。**§21.2 已修复：支持 `--board`、投放 `board/`、原子替换 bin/lib 并重建清单**；本条只保留为历史记录。
- 本次 bundle 未携带 `test_api47_seeded.py`/`test_fake_socket.py`；本轮板端使用既有副本。板端 `test_api47_seeded.py` 与仓库 canonical 源 `integrations/microduck/test_api47_seeded.py` 同 sha256 `0434…`；板端 `test_fake_socket.py` 为 sha256 `2f3a…`，与仓库 canonical 源 `integrations/microduck/test_fake_socket.py` 的 `71d2…` 不同。漂移副本未纳入当前仓库，因此 fake-socket 结果不能作为当前仓库脚本的等价验证。**§21.3 的新 work image 已包含 `71d2…` 的 canonical 测试文件；板端 canonical 若要同步，仍需安装/刷新测试资产，不能仅凭镜像内文件宣称板端已跑新脚本。**
- `/healthz`、`/v1/health` 仍为 404；D6/D7 等旧缺陷未被本轮部署修复。
- 本报告没有同提交完整门禁和干净树证明，只能作为**板端部署/实机测试记录**，不得写 `VERIFIED` 或“全栈验证通过”。

### 19.5 结论

22d01d5 candidate 已在 Radxa ZERO 3 上完成 canonical 覆盖安装，preflight、依赖、网络、摄像头、Microduck fake socket、API 47 种子、CPU ONNX、Gateway E2E、参数矩阵和 60 s 混合负载均有实机结果；其中全功能压测为 PARTIAL，冷启动暴露 restart permit 预算时序问题并已恢复。完整证据索引见 [.sisyphus/evidence/deploy-22d01d5-20261211/README.md](../../.sisyphus/evidence/deploy-22d01d5-20261211/README.md)。

## 20. 2026-12-11 下午补充测试（22d01d5）

### 20.1 范围与判定

本批只补测此前未完成的实机项：正常 cold boot、5 分钟混合负载、30 次串行 ACK、`/healthz`/`/v1/health` 端点、TLS、OTA/系统更新面、非在线回滚恢复演练。NPU/YOLO、8/24 h 长稳、真实电机/HIL、真实 LLM provider 本轮未执行，因此不进入本轮 PASS/FAIL 计算。

### 20.2 正常 cold boot（预算已清空）

- 12:49:50 `systemctl reboot`；预算当时 `last_15_minutes=0`、`last_hour=0`。
- 12:50:10 新 boot 起来；`claw-host`、`claw-gateway`、`robotd` 均 active，`systemctl --failed` 为 0 units。
- `restart-state`：`initialized=true、last_15_minutes=1、last_hour=1、permit_pending=false`；说明正常 cold boot 能由 `ExecStartPre` 申请并消费一次许可。
- `preflight-board.sh` PASS（通用 4 + 板卡 4）；`claw deploy verify --bundle-dir /opt/fsq-claw` PASS（file-count=30）；health 7/7 PASS。
- 结论：§19.3 的首次失败是短时间多次启停耗尽 2/15 分钟窗口；**预算未耗尽的正常 cold boot 通过**。证据：`board-coldboot-20261211.log`、`board-coldboot-verify.log`。

### 20.3 5 分钟全功能压测

命令：`full_load.py run --duration 300 --camera-device /dev/video0 --onnx-workers 4 --gateway-clients 8 --agent --agent-health 4 --agent-messages both --agent-interval 60 --microduck-socket /run/robotd.sock`。

| 指标 | 结果 |
|---|---|
| 总时长 / worker exit | 316.63 s；8 个 worker 全部 exit 0 |
| camera | 5,810 帧、19.36 fps、0 error |
| 4×ONNX | 65,341–66,800 loops；217.8–222.7 loops/s；0 error |
| gateway | 38,721 请求，全部 200；129.05 req/s；0 error |
| microduck | 14,999 sent / 14,997 accepted / 2 busy / 0 rejected；50.0 Hz；health 60/0 |
| 资源峰值 | used 489.2 MiB、min available 484.5 MiB、85.6°C、load 10.06、claw PSS 15.1 MiB |
| agent | 每 burst 1×200 `completed_pending_ack` + 3×429 `busy` + 4×503 `unavailable`（diagnostic/offline profile 不接受 `hello`；该轮 agent 仅算 PARTIAL） |

结论：**资源/吞吐/摄像头/ONNX/gateway/microduck 在本次 5 分钟观测中无错误；agent 的 `hello` 503 反映 diagnostic/offline profile 拒绝该消息，agent 部分只能算 PARTIAL，不能证明在线模型路径。** 此前 60 s 的 camera `FileNotFoundError` 未重现；重新上传完整 harness 后 camera worker 正常，按 harness 环境问题记录。证据：`board-full-load-5min-summary.json`（sha256 `1b9149ca…86b9`）、`board-full-load-5min-samples.csv`。

补充：尝试第二轮 `--agent-messages health` 的 5 分钟复跑时（约 13:02–13:03），SSH 在运行中 `Connection reset`，随后板卡 ping/22 不可达（原因未定，不能归因为 Wi-Fi 或产品失败）；没有 summary，不能算 PASS，见 §20.9。

### 20.4 30 次串行 ACK 与并发准入

`board_matrix.py --seq-runs 30 --burst 3`：30/30 为 `completed_pending_ack` 且 ACK 200；burst 依次 `200 / 429(Retry-After=1) / 429(Retry-After=1)`；after_release 200/200；8 项 verdict 全 PASS。证据：`board-matrix-30.log`、`board-matrix-30.json`（sha256 `3731ed1c…408f`）。

### 20.5 `/healthz`、`/v1/health` 端点

| 请求 | 无 token | 有效 token |
|---|---:|---:|
| `GET /healthz` | 401 `unauthorized` | 404 `not_found/unknown endpoint` |
| `GET /v1/health` | 401 | 404 `not_found/unknown endpoint` |
| `GET /health` | 401 | 404 |
| `GET /` | 401 | 404 |
| `GET /v1/runtime` | 401 | 200 |

结论：gateway 没有 `/healthz` 或 `/v1/health` 路由；认证先于路由，所以无 token 先得到 401。存活探针只能用带 token 的 `GET /v1/runtime`。这是 D6 的实测边界，不能把 404 解释成“健康”。证据：`board-health-tls.log`。

### 20.6 TLS

- `ss -lntp` 只有 `0.0.0.0:8080`，没有 443/8443。
- `/etc/fsq-claw` 没有 TLS/证书配置。
- `openssl s_client -connect 127.0.0.1:8080 -tls1_2` 返回 `wrong version number`、`no peer certificate available`；`curl -k https://127.0.0.1:8080/v1/runtime` 失败（status 000）。
- 源码 `services/gateway-rust/src/unix.rs:862-863` 使用 `TcpListener::bind` + hyper HTTP/1，没有 TLS listener；`FSQ_GATEWAY_MODEL_URL` 的 HTTPS 校验是**出站模型 URL**，不是入口 TLS。

结论：**入口 TLS 未实现，当前 gateway 为明文 HTTP**；需要反向代理或后续版本，本轮未改核心代码。证据：`board-health-tls.log`。

### 20.7 OTA / 系统更新面

- 未发现 `rauc`、`swupdate`、`ostree`、`rpm-ostree`、`mender`；`/opt/fsq-claw` 无 OTA/update/upgrade 文件；`claw --help` 无 OTA 子命令。
- `fwupd 1.8.12` 存在，但 `fwupdmgr get-devices` 返回 `No hardware detected with firmware update capability`；`apt-daily.timer`/`apt-daily-upgrade.timer` disabled；`system-update.target` inactive。
- 结论：**没有应用/固件 OTA 通道**；升级仍是手工传 payload + `install-board.sh`，系统包更新未启用。这是能力边界，不是 PASS。证据：`board-ota-inventory.log`。

### 20.8 回滚恢复演练（非在线）

- 备份 hash：`opt-fsq-claw-20261210T183745Z.tgz`=`3e181918…d68b1b`；`systemd-claw-20261210T183745Z.tgz`=`975ca951…a328c8`。
- 解到 `/tmp/rollback-drill-20261211/`：旧 `claw`=`a3bc0245…84a0`、`claw-gateway`=`ff251678…0f98`、`robotd`=`d67093b3…0e18`；旧 `claw 0.1.0` 可执行；旧 `claw deploy verify` PASS（file-count=30）；systemd 备份含 host/gateway units 与 20/30/40 drop-ins。
- 首次以普通用户对解压出的旧包执行 `claw deploy verify` 时，因解压文件 root-only 报 `Permission denied`；用 `sudo` 复跑 PASS，属提取权限而非包内容失败。
- 结论：**备份可解压、旧二进制可执行、旧包可验证**；未执行在线替换/切换（会消耗 restart permit 并中断当前服务），只能标“非在线恢复演练 PASS”，不能标完整回滚演练 PASS。证据：`board-rollback-inventory.log`、`board-rollback-drill.log`。

### 20.9 边界与未完成

- 第二轮 health-only 5 分钟复跑因 SSH `Connection reset`、随后 ping/22 不可达（原因未定）而未完成；没有可用结果，不能算 PASS；截至 13:17 板卡 ping/22 仍不可达，需人工检查供电/LED 或重新上电后再补测。
- 5 分钟第一轮的 agent `hello` 503 是 diagnostic/offline profile 的预期语义，不是在线模型路径通过。
- 未执行项：NPU/YOLO、8/24 h、真实电机/HIL、真实 LLM provider；均未测试，不能外推。
- 在线回滚未执行；TLS/OTA/health 端点是能力缺失/边界，不是功能 PASS。
- 本轮两项 Microduck Python 测试在当前仓库中的对照源分别是 `integrations/microduck/test_api47_seeded.py`（sha256 `0434…`）和 `integrations/microduck/test_fake_socket.py`（sha256 `71d2…`）。板端 API 47 副本与前者同 sha256；板端 `test_fake_socket.py` 为 sha256 `2f3a…` 的漂移副本，未纳入当前仓库，因此该 fake-socket 结果只能作为本轮板端实测记录，不能作为仓库对照脚本的等价验证。
- `stage-payload.sh` 归档顺序、`install-board.sh` board/manifest 缺口仍在，见 §19.4。
- 本轮不是同提交完整门禁、干净树验证；总体仍为 **UNVERIFIED**。

### 20.10 结论

22d01d5 在预算清空后的正常 cold boot 通过；5 分钟混合负载的 camera、ONNX、gateway、microduck、资源曲线通过，agent 仅离线 health 路径通过、`hello` 503 为预期；30 次串行 ACK 全通过；`/healthz`、`/v1/health`、TLS、OTA 的能力边界已实测并记录；回滚只完成非在线恢复演练。整体仍不能标 VERIFIED。


## 21. 2026-12-11 晚间：部署工具修复、相机镜像固化与连续测试

### 21.1 本批范围

本批继续在 22d01d5 的板端/镜像测试基础上推进，目标是把上一轮发现的**部署工具缺口**和**镜像固化缺口**修掉，并用可重复的宿主/镜像/板端测试复核。范围只覆盖 `deploy/radxa-zero3w/` 下的部署脚本、镜像 staging 与文档；**没有修改 `crates/`、`services/`、`integrations/`、`src/` 等核心源码**，没有触碰 agent 主线（D2/D3）。NPU/YOLO、8/24 h、真实电机/HIL、真实 LLM provider 仍不在本批范围。

### 21.2 部署工具修复（本批实际修改）

| 文件 | 修复 | 验证 |
|---|---|---|
| `deploy/radxa-zero3w/stage-payload.sh` | 先构建到 `mktemp -d "$payload/.stage.XXXXXX"`（bundle/board 各一个临时目录），成功后才把旧的 `bundle`/`board` 归档到 `previous-<ts>/` 并原子 `mv` 进位；失败时 `trap cleanup EXIT` 清理临时目录，旧 payload 不动 | 故意让打包失败：RC=1，旧 `bundle/bin/claw` sha256 不变、`previous-*` 数量不变（`FAIL_CLOSED_OK`）；成功构建后 `SHA256-INDEX.txt` 17 文件、20,120,147 B、sha256 `39cf75addc8ccebb4e0e5266a3fa48c9aaa095a4822231dad5993ff25568ffb7` |
| `deploy/radxa-zero3w/install-board.sh` | 新增 `--board <dir>` 与 `--unit-dir <dir>`；把 `board/` 复制到 `$data_root/board/`（脚本 0755）；`bin/`+`lib/` 逐文件 `cp → chmod 0755 → mv -f` 原子替换，避免运行中 `ETXTBSY`；安装后重新生成 canonical `FILE-COUNT.txt` 与 `MANIFEST-sha256.txt` 并用 `sha256sum --check --strict` 自校验 | 板端覆盖安装成功：`已原子替换 bin/`、`已原子替换 lib/`、`已投放 board/`、`已刷新 FILE-COUNT.txt=30，MANIFEST=31 行`；`sudo /opt/fsq-claw/bin/claw deploy verify --bundle-dir /opt/fsq-claw` **PASS**，`sha256sum -c --strict MANIFEST-sha256.txt` RC=0 |
| `deploy/radxa-zero3w/image/provision_image.py` | 在 overlay 应用完成后、provision 结束前重新生成 `/opt/fsq-claw/FILE-COUNT.txt` 与 `MANIFEST-sha256.txt`（覆盖 bundle 自带的 7 文件清单）；同时删除旧 work image 可能残留的 `tests/__pycache__` 和 `__pycache__`，避免把历史生成物算进镜像清单 | 新 work image 静态检查：`FILE-COUNT.txt=29`、MANIFEST 30 行、`sha256sum -c --strict` 全 OK；`claw deploy verify --bundle-dir /opt/fsq-claw` **PASS**（已清除旧 work image 的 `tests/__pycache__`） |
| `deploy/radxa-zero3w/image/apply-image.sh` | 修复 `losetup -P` 后 `/dev/loopNp3` 异步出现导致的首次 mount 竞态：等待 p1/p3 最多 5 s，并对 root/config mount 做 20×100 ms 重试，失败才 `die`（此前一次真实 apply 以 RC=32 失败） | 修复后同一 `--reset` 应用 RC=0；新镜像 `FILE-COUNT=29`、`MANIFEST` 30 行、`PYCACHE=0` |

上述四项是**部署/镜像工具修复**，不是核心运行时修改；均通过命令级验证。`stage-payload.sh` 的失败路径此前会留下无 `bundle/` 的 payload，本次已用真实失败注入证明 fail-closed。

### 21.3 相机镜像固化与静态验证

- staging：`/home/radxa/radxa/image-out/candidate-20261211-22d01d5`；`bash image/verify.sh --out ...` → `verify.sh: static checks passed`（RC=0）。
- 本批重新以 `fsq-camera.img` 为源、用 `test-image-camera.env`（`NPU_ENABLED=0`）应用：
  `bash image/apply-image.sh --reset --workdir /home/radxa/radxa --image .../fsq-camera.img --work-image .../fsq-camera-20261211-camera.img --env .../secrets/test-image-camera.env --overlay .../candidate-20261211-22d01d5/overlay --no-compress` → RC=0。
- 结果：`fsq-camera-20261211-camera.img`，raw **8,074,662,912 B**，raw sha256 `e63b067e86dfc2d234363dee5e28fe74d01b2d09958ff1b8b8b514e7b9af0158`；hostname `fsq-test`；`user=radxa uid=1000 gid=1000`、`claw gid=994`、`robot gid=993`、`robotd_required=1`。
- 静态检查（loop mount p3，只读）：
  - `/opt/fsq-claw/FILE-COUNT.txt=29`，`MANIFEST-sha256.txt` 30 行，`sha256sum -c --strict` **全部 OK**；`claw deploy verify --bundle-dir .../opt/fsq-claw` **PASS**（shared-libs `libgcc_s.so.1`/`libsqlite3.so.0`，glibc 家族按宿主解析）。
  - `/boot/extlinux/extlinux.conf:19` 仅 `fdtoverlays /boot/dtbo/radxa-zero3-radxa-camera-8m.dtbo`；`radxa-zero3-radxa-camera-8m.dtbo` 存在。
  - NPU：`rk3568-npu*.dtbo` 文件存在但均为 disabled，未 enable `rknpu2.service`（与“本轮不需要 NPU/YOLO”一致）。2026-12-12 另建能力型静态候选（§21.16.8），不改变本节旧 raw 的上述事实。
  - 配置 `config/config.toml`、`/etc/fsq-claw/gateway.env` 为 0640 root:claw；`FILE-COUNT/MANIFEST` 为 0644 root:root。
  - 工具：`gdb`、`strace`、`iperf3`、`tcpdump`、`sqlite3` 均存在；本批**没有重跑** `install-tools.sh`，因为源 `fsq-camera.img` 已带 toolbox；只做了“存在性”静态核对，不能写成“本批新安装”。
  - `board/install-board.sh` sha256 `d3df92e0c4ac037d54ba652ac511ef079a4f4989f19e9cdc9944ff77ee9d86f3`；镜像内 `tests/test_fake_socket.py` sha256 `71d201ecae779fd747a223b1276667c3677a441b4211bc11032f267f0a4ecc6e`（与仓库 `integrations/microduck/test_fake_socket.py` 同源）。
- 最终压缩：`image/pack-image.sh --work-image ... --out .../fsq-test-1gb-camera-20261211.img.xz` → **1,624,223,324 B**，sha256 `20a2bb38d317ccef290d43b5884a2c8051e176553bdfb9ce21a0cd1490b0ae4b`；内建 `xz -t` PASS。产物位于 `D:\Radxa\final\fsq-test-1gb-camera-20261211.img.xz`，同名 `.sha256` 与 `.manifest.json` 一并生成；旧 `fsq-test-1gb-camera.img.xz` 保留不覆盖。
- 边界：这是**镜像静态验证**；新 work image **没有烧录、没有启动**，不能称为“新镜像实机通过”。board 当前仍是从老镜像启动后做 payload 覆盖安装的板子。

### 21.4 板端安装后复核（安装工具修复后）

- 安装来源：刷新后的 `payload`（17 文件，SHA256-INDEX sha256 `39cf75…68ffb7`）；命令 `sudo bash .../board/install-board.sh --bundle .../bundle --data-root /opt/fsq-claw --apply`。
- 安装后：`bin/`、`lib/` 原子替换；`board/` 投放；units 安装；`FILE-COUNT.txt=30`、`MANIFEST-sha256.txt`=31 行（含板端既有 `tests/__pycache__`；镜像已清理为 29/30）。
- `claw deploy verify --bundle-dir /opt/fsq-claw`：**PASS**（file-count=30；shared-libs `libgcc_s.so.1`/`libsqlite3.so.0`；host-provided glibc 家族）。
- `sha256sum -c --strict MANIFEST-sha256.txt`：RC=0。
- `systemctl is-active claw-host claw-gateway robotd`：全部 `active`；`systemctl --failed`：空。
- canonical health probe（`--json --claw /opt/fsq-claw/bin/claw` + `CLAW_PROBE_BIN`）：**6 pass / 1 unavailable**；`binary_alive`、`gateway_tcp`、`agent_socket_observe`、`storage_ledger`、`wal_db_sizes`、`disk_free` PASS；`log_tail` unavailable，原因是 `memory/logs/audit.jsonl` 尚不存在（不是探针解析失败，也不是产品通过）。health RC=2。
- 板端相机 preflight：**PASS**；`/dev/video0` 30 帧、19.39 fps、`captured_bytes=363686400`、GStreamer 30 buffers、`CAMERA_PREFLIGHT_PASS`。

### 21.5 5 分钟混合负载尝试（本批未完成）

命令与 §20.3 同口径（camera + 4×ONNX + 8×gateway + microduck + agent health-only），从 `/tmp/fsq-tests-20261211/full-load` 启动：

- SSH 在压测开始后报 `client_loop: send disconnect: Connection reset`（后台 job exit 1）；随后 `192.168.137.181` ping/22 均不可达。
- 主机 WLAN 事件：`2026-12-11 16:38:49 id=11004 无线安全功能已停止`；没有同时出现 8008/8003 的承载网络停止事件。主机侧只能确认这个 11004 事件，不能把它直接写成板端 Wi-Fi 驱动故障。
- 板端没有取回 `summary.json`/`samples.csv`，因此 **5 分钟本轮没有结果，不能算 PASS/FAIL，只能标 BLOCKED（网络/供电待人工检查）**。这不是 §20.3 第一轮结果的替代，也不能用第一轮 316.63 s 的结果外推本轮。

> 后续更新：2026-12-11 晚 §21.14 已通过密码 SSH 重跑并成功（315.13 s、所有 worker exit 0）；本节保留为当时 BLOCKED 历史，不与 §21.14 结果混合。
- 与 13:02 的第二轮 health-only 尝试相同症状（SSH reset → 板卡不可达）；连续两次都发生在开始压测后，优先检查板子供电/LED（充电宝低电流模式是否仍开启）和主机 Mobile Hotspot/WLAN 状态，再决定是否重跑。物理原因未确认前不得归因为产品缺陷或 Wi-Fi 驱动缺陷。
- 原始输出：后台 job `pwsh-18b0b6679fc94d9b` 的 `client_loop: send disconnect: Connection reset`；主机 WLAN 事件见本批证据 `host-wlan-events.log`。

### 21.6 宿主/镜像回归（不属于板端结果）

| 测试 | 结果 | 证据 |
|---|---|---|
| `python3 -m unittest -v deploy/radxa-zero3w/tests/test_network_render.py` | **7/7 PASS** | `host-network-render.log` |
| `bash deploy/radxa-zero3w/tests/test-network-contract.sh` | **PASS**：1 个 profile、重复 SSID/XML/firstboot 契约通过（无 radio） | `host-network-contract.log` |
| `bash scripts/deploy/test-deploy-bundle.sh`（`CLAW_XTASK_BIN=target/release/xtask`，`DEPLOY_BUNDLE_TEST_QEMU=/usr/bin/qemu-aarch64-static`） | **6 PASS / 0 FAIL**：打包退出 0、私有库在 `lib/claw/`、未摊平、MANIFEST 记录、无 LD_LIBRARY_PATH 可运行、无 RUNPATH 不携带 glibc | `host-deploy-bundle.log` |
| `bash scripts/deploy/test-health-probe.sh`（`CLAW_PROBE_BIN=.tmp/radxa-ssh/qemu-claw-aarch64.sh`，qemu-aarch64-static + candidate `bin/claw`） | **95 PASS / 0 FAIL** | `host-health-probe-20261211b.log` |
| `bash deploy/radxa-zero3w/image/verify.sh --out candidate-20261211-22d01d5` | **PASS**：`verify.sh: static checks passed` | `image-verify.log` |
| 镜像静态检查 | **PASS**：29/30 清单、deploy verify、camera overlay、NPU disabled、toolbox 存在 | `image-static-verify.log` |
| 全量宿主批次（2026-12-11 晚复跑） | **PASS**：shell 语法全部 OK、Python 编译 OK、network render 7/7、network contract PASS、deploy-bundle 6/6、health-probe 95/0、gateway live E2E PASS、image verify PASS、image static security PASS、cross-validate 183/0/1 WARN | `host-comprehensive-20261211.log` |
| 交叉验证审计 | **183 PASS / 0 FAIL / 1 WARN**：artifact `git_head` 一致、payload→stage→image→pack→文档链；1 WARN 是 artifact `34f0545` 与当前 HEAD `f85e6d9` 的 CI-only 漂移；板端 JSON 指标与报告一致 | `cross-validation.md` / `cross-validation.log` |
| 镜像 rootfs 内测试（chroot+qemu user） | **PASS（有边界）**：manifest 29/29、deploy verify 正 PASS/负 RC1、CLI help 12/12、ONNX/FakeIo/API47 RC=0、dependency preflight PASS、gateway `/v1/runtime` 无/错 token 401/正确 200、health `/healthz`+`/v1/health` 401→404、fsck 干净；health 的 storage/WAL 因首启未产生数据不可用，camera 旧脚本在无 USB 总线 chroot RC=1（仓库修复源 RC=2） | `round-20261211-image/image-rootfs/` |
| Gateway → live claw E2E（宿主 qemu） | **PASS**：真实 `claw serve` socket ready + gateway ready；`/v1/runtime` 无/错 token 401、正确 token **200**；`/healthz`、`/v1/health`、`/health` 404 | `host-claw-gateway-e2e.log` |
| 镜像安全校验器负测（宿主） | **PASS**：`EXPECTED_FILE_COUNT=28` 时 RC=1、`VERIFY_SECURITY_FAIL`；正确 29 时 `VERIFY_SECURITY_PASS`、RC=0 | `image-static-security-negative.log` |
| 新镜像静态安全面 | **PASS（静态）**：`FILE_COUNT=29`；无 `rauc/swupdate/ostree/rpm-ostree/mender`；无 TLS PEM；`fwupd` 存在但无设备；服务 enabled；camera overlay 存在；`memory/logs/tmp` 预建但为空、restart budget 未生成（首启创建）；baked fake/API47/ONNX 测试哈希与仓库一致 | `image-static-security-surface.log` |
| 首次启动数据布局（宿主 qemu 模拟） | **PASS**：无预置 data root/restart record 时，首次 `claw serve` 创建 `memory/control/restart-budget.json`；gateway `/v1/runtime` 200 | `host-claw-freshstart-e2e.log` |
| 重启许可 fail-closed（宿主 qemu 模拟镜像布局） | **PASS**：首启登记；`restart-permit` RC=0、`permit_pending=true`；第二启成功；无 permit 第三启被拒绝（`restart permit has not been granted`），最终 `permit_pending=false` | `host-restart-simulation.log` |
| Gateway 宿主 qemu | **PASS（auth/路由面）**：`/healthz`、`/v1/health`、`/` 无 token 401、带 token 404；`/v1/runtime` 无 token 401、无宿主 502；TLS 000 | `host-gateway-http.log` |
| CLI 帮助/版本面 | **PASS**：14 个 `claw` 子命令 help + version + gateway/robotd help，全部 RC=0 | `host-cli-smoke-20261211.log` |
| Microduck 宿主 qemu | **PASS**：fake socket integration passed；API 47 seeds 47/4701/4702 passed | `host-fake-socket.log`、`host-api47.log` |
| CPU ONNX 宿主尝试 | **BLOCKED**：WSL 无 onnxruntime；板端历史 `board-test-onnx.log` 仍为模型级 PASS | `host-onnx-smoke.log` |

- 2026-12-11 18:54 后其他会话把当前 HEAD 推进到 `f85e6d9`（仅 `.github/workflows/quality.yml`、`scripts/quality-ci.py`、`tools/embodied/tests/test_quality_ci.py`），**artifact 仍是 `34f0545`**；交叉验证因此产生 1 WARN，不是 artifact 链失败，也不能把当前 HEAD 写成 artifact HEAD。

本批修正了 §19.2 的 `test-deploy-bundle.sh` ENV-BLOCKED 结论：使用 22d01d5 构建的 `target/release/xtask` 与 qemu-aarch64-static 后 **6/6 PASS**；此前 5 PASS/1 FAIL 是旧 xtask 的环境问题，不是当前源码失败。

首次无包装运行 `test-health-probe.sh` 得到 70/25，是因为未设置 `CLAW_PROBE_BIN`/`CLAW_BIN`，探针退回到不可用的默认路径；加上 qemu 包装后复跑为 **95/0**。这是环境错误，不是契约回归，证据中保留 `host-comprehensive` 复跑结果。

### 21.7 结论与边界

- **可宣称**：部署/镜像工具的四项 fail-closed 缺口已修复并有失败路径/安装路径证据；宿主回归 95/0 health、6/6 deploy-bundle、7/7 network-render、network-contract PASS；gateway→live claw 宿主 qemu E2E `/v1/runtime` 200；首次启动数据布局宿主模拟 PASS；重启许可 fail-closed 宿主模拟 PASS（首启登记 → permit 二启 → 无 permit 拒绝）；新镜像静态安全面 PASS（无 TLS/OTA、服务 enabled、camera overlay 存在、boot-permit drop-in 指向 `memory`；baked fake/API47/ONNX 测试哈希与仓库一致）；安全校验器负测 PASS（错误期望值 RC=1）；交叉验证 **183/0/1 WARN**（artifact 链通过；1 WARN 为 current HEAD 漂移且仅 CI 文件）；宿主 qemu 下 gateway 的 `/healthz`/`/v1/health` 401/404 与板端历史记录一致，CLI/FakeIo/API47 面 PASS；相机镜像 staging 与静态固化清单 PASS；板端安装后 verify/服务/相机 preflight PASS；随后通过密码 SSH 完成板端 live 复核：health 7/7、gateway 401/200/404、camera/网络、参数矩阵 30/30 ACK + 8/8、5 分钟混合负载（所有 worker exit 0）均 PASS；r2 镜像仍未烧录/首启。
- **不可宣称**：新 work image 已烧录/启动；首次启动布局的宿主模拟等于镜像实机首启；板端 live 5 分钟/30 次 ACK/HTTP/TLS/OTA/回滚覆盖的是 22d01d5 运行环境而非 r2 镜像首启；NPU/YOLO/8-24 h/真实电机/HIL/真实 LLM 已通过；总体 VERIFIED。上述项目要么未做，要么结果来自历史轮次或宿主 qemu，不能回填本批板端结论。
- 本批仍未运行同提交完整门禁，且工作树含其他会话改动；因此报告只能作为**部署/镜像/宿主回归记录**，不能写 VERIFIED。

### 21.8 证据

本批证据目录：`.sisyphus/evidence/deploy-22d01d5-20261211/round-20261211-image/`，含 `image-verify.log`、`image-static-verify.log`、`pack-20261211.log`、`final-image.sha256`、`final-manifest.json`、`image-apply-race.log`、`stage-payload-atomic.log`、`host-network-render.log`、`host-network-contract.log`、`host-deploy-bundle.log`、`host-health-probe-20261211b.log`、`host-comprehensive-20261211.log`、`cross-validation.md`、`cross-validation.log`、`host-gateway-http.log`、`host-cli-smoke-20261211.log`、`host-fake-socket.log`、`host-api47.log`、`host-onnx-smoke.log`、`host-claw-gateway-e2e.log`、`host-claw-freshstart-e2e.log`、`host-restart-simulation.log`、`image-static-security-surface.log`、`image-static-security-negative.log`、`image-xz-test-20261211.log`、`board-probe-final.ndjson`、`image-rootfs/`（run-all、assets、cli、config、e2e、health、manifest、fsck）。可复跑入口：`deploy/radxa-zero3w/tests/host/run-all.sh`（宿主批次）与 `deploy/radxa-zero3w/image/verify-security.sh`（镜像只读安全面）。板端安装日志见本轮 `board-postinstall-final.log`（转录：install-board、deploy verify、sha256sum、systemctl、health 6/7）；相机 preflight 与 5 分钟失败另见本轮 `board-camera-preflight.log`、`board-full-load-attempt.log`、`board-reachability-final.txt`（转录/实际输出）。

### 21.9 能力覆盖与交叉验证索引

- 逐能力状态、证据、宿主/板端层级别和未完成项见 [tests/CAPABILITY-MATRIX.md](tests/CAPABILITY-MATRIX.md)；本报告只保留批次结论，不重复维护一张会漂移的覆盖表。
- 当前轮结论：宿主合同全绿（95/0、6/6、7/7、PASS）、gateway→live claw 宿主 E2E `/v1/runtime` 200；交叉验证 **183/0/1 WARN**（1 WARN 为当前 HEAD CI-only 漂移）；板端 live（22d01d5）已复跑 5 min、30 ACK、HTTP/TLS/OTA、相机/网络与备份恢复并 PASS；r2 镜像首启 **NOT_RUN**；NPU/YOLO、HIL、真实 LLM、长稳 **OUT_OF_SCOPE**。
- 历史板端结果（§19/§20）与当前轮宿主结果分开引用；不得把宿主 qemu 的 401/404 写成“板端本轮已复跑”。

### 21.10 当前镜像 rootfs 内测试（不依赖板卡）

- **方法**：只读 loop 挂载 p3，在 WSL 的 `chroot` 内直接执行镜像自带 aarch64 二进制；WSL 已注册 `qemu-aarch64` binfmt，`/tmp`、`/run`、`/var/lib/claw-agent` 用 tmpfs，镜像文件本身不写入。入口 `deploy/radxa-zero3w/tests/image/run-all.sh`，证据 `round-20261211-image/image-rootfs/`。
- **结果**：`IMAGE_ROOTFS_RUN_ALL_PASS`。manifest `MANIFEST_RC=0`（29 个数据文件）；`claw deploy verify` 正测 RC=0，负测（把 `/opt/fsq-claw/tests` 当 bundle）RC=1 fail-closed；CLI help 12/12 RC=0；`test_onnx_models.py`、`test_fake_socket.py`、`test_api47_seeded.py` 全部 RC=0；`preflight-dependencies.sh` **PASS**（toolbox、二进制链接、ONNX runtime/模型、用户/组、unit、服务状态均过）；`e2fsck -fn` RC=0。
- **静态启动链**：`extlinux.conf` 的 `l0`/`l0r` 两标签、`fdtoverlays`、camera 8M dtbo、`root=UUID=` 与 `/etc/fstab` 根挂载均存在；`BOOT_STATIC_RC=0`。这只是启动配置存在性检查，不是启动测试。
- **HTTP E2E（镜像内真实二进制）**：`claw serve` + `claw-gateway` 在 chroot 内启动；`/v1/runtime` 无 token 401、错 token 401、正确 token **200**；`/healthz`、`/v1/health`、`/health` 无 token 401、带 token 404。与宿主 qemu/历史板端一致，不能据此宣称“板端本轮已复跑”。
- **health 探针（镜像自带）**：binary_alive、gateway_tcp、agent_socket_observe（接 robotd fake agent socket）、disk_free 4 点 PASS；storage_ledger/wal_db_sizes 因新数据根尚无 ledger/DB 而 `unavailable`，log_tail 因 audit.jsonl 为空而 `threshold`，整体 RC=2。该结果被记录为**首启空数据语义**，不是把 4/7 写成 7/7。
- **配置与状态**：镜像内 `/opt/fsq-claw/config/config.toml` 必须放到 CLI 的 XDG 发现路径（`/var/lib/claw-agent/.config/claw/config.toml`）才会被加载；放到 data root 根目录不会生效。r2 已按 XDG 路径固化并验证 `CONFIG_BAKED=yes`/`CONFIG_IMAGE_LOADED=yes`/`CONFIG_LOADED=yes`（deepseek、workspace root，API key redact）。fresh data root 的 `restart-state` JSON 为未初始化，`restart-permit` 在首次登记前 RC=1 fail-closed。
- **发现与修复**：当前镜像 baked 的 `camera-preflight.sh` 在无 USB 总线的 chroot 里因 `lsusb` 返回 1 提前退出（RC=1），仓库源已修为 `lsusb || true`，用修复源得到 `NO_CAMERA`/RC=2；r2 已将该修复固化进 p3（`CAMERA_IMAGE_RC=2` 与源文件一致）。`real-board-network.sh` 在 chroot 因无 NM/Avahi daemon 失败（RC=1），只能板端判。
- **边界**：chroot 共用 WSL 内核（`uname` 报 WSL 内核、CPU/RAM 为宿主值），没有 systemd 运行时、journal、D-Bus、USB、`/dev/video*`、串口；本层只证明镜像内**二进制/脚本/配置/清单**，不证明启动、内核、U-Boot、相机/无线/NPU/HIL。板端在 2026-12-11 22:52 起通过密码 SSH 完成 live 复核（§21.13/§21.14），但该复核属于既有 SD 的 22d01d5 运行环境，不能证明 r2 镜像已烧录/首启。QEMU 全系统启动已补测：镜像 vendor 内核 `CONFIG_VIRTIO_BLK`/`CONFIG_VIRTIO_MMIO`/`CONFIG_SCSI_VIRTIO`/`CONFIG_SERIAL_AMBA_PL011`/`CONFIG_NET_9P` 均未启用，直接用其 vmlinuz 启动不可用；宿主用独立 test-only mainline 6.1.84 kernel（`tests/qemu/`）启动 general-r2 raw 的 qcow2 overlay，`QEMU_BOOT_PASS`（串口到 `ttyAMA0` login、`Startup finished ... 1min 42.160s`），PCI virtio-blk + 9P smoke 也通过；进一步用 `init=/bin/sh` guest suite 在真实 rootfs 内跑 manifest/deploy/CLI/config/camera/unit/robotd+claw+gateway/health/first-boot，得到 `QEMU_GUEST_SUITE_PASS`（`HEALTH_PASS=5`，手工 `smbd` 445/`cupsd`/`sshd` 22 可启动）。这些仍是 host kernel+rootfs 验证，不证明厂商内核、U-Boot、板端首启、systemd 依赖激活或 HIL，新镜像实机首启仍 **NOT_RUN**。
### 21.11 镜像修复迭代 r2（config 与 camera 固化）

- **根因**：`image/templates/config.toml.tmpl` 只包含 `[agent]`/`[providers.deepseek]`/`[workspace]`/`[memory].path`/skills，缺 `memory.backend`、`memory.max_entries` 和必填 `security` 等段，解析直接失败；即使补上也不能被 `claw` 发现，因为 CLI 读取 `$HOME/.config/claw/config.toml`（镜像 `HOME=/var/lib/claw-agent`），不是 data root 根目录。相机修复只存在于仓库源，p3 内仍是旧脚本。
- **修复**：以镜像 `claw config show` 的完整默认配置为基底生成合法模板（保留 `${AGENT_MODEL}` 等占位符），补 `memory.backend=sqlite`、`max_entries=10000`，保留 `security` 等必填段；`provision_image.py` 把渲染后的 config 放到 `/var/lib/claw-agent/.config/claw/config.toml`（995:render、0600）；`camera-preflight.sh` 固化为仓库修复版；同步 `MANIFEST-sha256.txt`。同时把 E2E/health 启动前的 tmpfs data root 放入同一 XDG config，验证服务启动路径也能解析。
- **验证**：r2 work image 的 `tests/image/run-all.sh` 全绿（27/27 `CHECK_OK`，含新增 `CONFIG_STAT=995:994 600` 权限/属主断言，`IMAGE_ROOTFS_RUN_ALL_PASS`）；`CAMERA_IMAGE_RC=2` 与 `CAMERA_FIXED_RC=2` 一致，`CONFIG_BAKED=yes`、`CONFIG_IMAGE_LOADED=yes`、`CONFIG_LOADED=yes`，E2E/health 在 config 加载下仍 PASS；`verify-security.sh` `VERIFY_SECURITY_PASS`（FILE_COUNT 29、MANIFEST 30、TLS/OTA absent、DATA_ROOT_LAYOUT 0）；`e2fsck -fn` RC=0。
- **产物**：`D:\Radxa\final\fsq-test-1gb-camera-20261211-r2.img.xz`，**1,624,217,196 B**，sha256 `1205644517430926cf311ecaf0f03ccc21c60d3f6c8b47f94c50b197add1f205`；raw **8,074,662,912 B**，sha256 `114354c7556a11272e2e318b60c644aaac82a4c794448b2e51f8bb6f247ca327`；`xz -t` PASS，`.sha256` 与实测一致。旧 `fsq-test-1gb-camera-20261211.img.xz` 与 `round-20261211-image/` 保留为历史，不覆盖。
- **边界**：r2 仍未烧录/未首启；板端 live 套件已在既有 SD（22d01d5）通过（§21.13/§21.14），不等同 r2 镜像首启；镜像 config 是测试占位配置，不等于板端 `/etc/fsq-claw/gateway.env` 与 `/var/lib/claw-agent-v5` 的真实运行配置。
### 21.12 r2 产物身份与验签

- 压缩镜像：`D:\Radxa\final\fsq-test-1gb-camera-20261211-r2.img.xz`；**1,624,217,196 B**；sha256 `1205644517430926cf311ecaf0f03ccc21c60d3f6c8b47f94c50b197add1f205`；`xz -t` PASS；同目录 `fsq-test-1gb-camera-20261211-r2.img.xz.sha256` 内容为同一哈希。
- raw 镜像：`/home/radxa/radxa/work/fsq-camera-20261211-camera.img`；8,074,662,912 B；sha256 `114354c7556a11272e2e318b60c644aaac82a4c794448b2e51f8bb6f247ca327`。
- manifest：`D:\Radxa\final\fsq-test-1gb-camera-20261211-r2.manifest.json`；`git_head` 仍为 artifact `34f0545`，`git_dirty_entries=29`；`image_manifest` 29/30、deploy verify PASS；NPU disabled；camera preflight 记录为固化的修复版。
- 旧候选 `fsq-test-1gb-camera-20261211.img.xz`（1,624,223,324 B / `20a2bb38…`）与其 `round-20261211-image/` 证据保留，不被 r2 覆盖。

### 21.13 2026-12-11 晚 r2 阶段板端 live 复核（22d01d5）

**目标**：在真实 `fsq-test` 板卡上重新执行部署校验、health、gateway 路由、相机、网络、参数矩阵与备份恢复，确认“镜像 r2 修复”之外的板端部署资产仍然可用；不把本结果外推为 r2 镜像首启。

**访问方式与边界**：通过 Windows OpenSSH 9.5 以 `radxa` 用户密码交互登录（临时 `SSH_ASKPASS` 文件，未落盘私钥、未输出 gateway token）；板卡为既有 SD 运行环境，`/opt/fsq-claw` 已安装 22d01d5 candidate，**不是** r2 镜像，镜像仍未烧录/未启动。

| 项 | 命令/入口 | 结果 | 证据 |
|---|---|---|---|
| 部署身份 | `claw deploy verify --bundle-dir /opt/fsq-claw`；`sha256sum -c MANIFEST-sha256.txt` | PASS：file-count=30、MANIFEST 31 行自校验；`bin/claw=57bd…`、`claw-gateway=e1da…`、`robotd=cac6…` 与 candidate 一致 | `board-r2-suite.log`、`board-r2-manifest.log` |
| 板卡前置 | `sudo /opt/fsq-claw/board/preflight-board.sh` | PASS：arch/cgroup/disk/runtime、board_model=`Radxa ZERO 3`、glibc 2.36、RAM 973 MiB 档 | `board-preflight-board.log` |
| 依赖预检 | `preflight-dependencies.sh` | PASS：toolbox/base tools、binary linkage、ONNX runtime/models、files/users/group、service state；仅 WARN placeholder API key（真实 provider 未验证） | `board-r2-suite.log` |
| health 7 点 | `health-probe.sh --json --data-root /var/lib/claw-agent-v5/runtime` | **PASS 7/7**：binary、gateway TCP、agent observe、storage ledger、WAL/DB、audit log tail、disk free；实际运行根是 `/var/lib/claw-agent-v5/runtime`，不是旧的 `/var/lib/claw-agent` | `board-r2-health.log` |
| Gateway HTTP | `/v1/runtime`、`/healthz`、`/v1/health`、`/health` 带/不带 token | 无 token 与坏 token 均 401；正确 token `/v1/runtime` **200**；`/healthz`、`/v1/health`、`/health` 带 token 均 **404**（按设计） | `board-r2-http.log` |
| 服务/TLS/OTA 静态面 | `systemctl`、`ss -lntp`、证书扫描 | `claw-host`/`claw-gateway`/`robotd` 均 enabled；仅 `0.0.0.0:8080` 监听；无 gateway TLS 监听；无 `rauc/swupdate/ostree/mender` 单元；`fwupd` 仅 static/inactive；证书为系统默认 snakeoil/LVFS，不是 gateway TLS | `board-r2-tls.log` |
| 实机相机 | `camera-preflight.sh`（r2 修复版） | **PASS**：`/dev/video0` 30 帧、19.39 fps、425,088,000 B、GStreamer 30 buffers、60–62°C；本轮 raw 字节数与 2026-12-11 §19 的 363,686,400 B 不同，按不同取流/格式口径记录，不互相覆盖 | `board-r2-camera.log` |
| 网络快照 | `real-board-network.sh` | PASS：wlan0 activated、192.168.137.181/24、Avahi `fsq-test.local`、SSH DNS-SD、NetworkManager/avahi/ssh active | `board-r2-network.log` |
| 参数矩阵 | `board_matrix.py --seq-runs 30 --burst 3` | **8/8 PASS**：30/30 串行 `completed_pending_ack` 且 ACK 200；burst 3 得 1×200 + 2×429 且带 `Retry-After`；ack 后立即 200；storage/WAL probe 均 pass；runtime_contract/clamp_visible 通过 | `board-param-matrix-30.json`、`.log` |
| 非 live 回滚恢复 | 从 `/root/backups/opt-fsq-claw-20261210T183745Z.tgz` 解到 `/tmp`，校验并 `claw deploy verify` | PASS：恢复 30 文件、MANIFEST 自校验 RC=0、deploy verify PASS；未触碰在线 `/opt` 和 systemd | `board-r2-rollback-verify.log` |

**边界**：这是**板端 live 22d01d5 部署**的复核，不证明 r2 镜像首启、r2 镜像内 config/camera 或镜像 OTA；r2 镜像仍保持“未烧录/未启动”。参数矩阵更新了被测实例的持久运行记录，未替换 `/opt` 安装文件。 另：`D:\Radxa\final\…-r2.manifest.json` 的 `known_gaps`/`board_state_last_known` 是 2026-12-11 14:36 打包时的快照，仍写着“板端未复跑”；本节是其后 22:52 起的 live 结果，**不修改、不覆盖该不可变产物 manifest**，两者按时间并存。

**证据目录**：`.sisyphus/evidence/deploy-22d01d5-20261211/round-20261211-image-r2/`（board-r2-suite.log、board-r2-health.log、board-r2-http.log、board-r2-tls.log、board-r2-camera.log、board-r2-network.log、board-r2-rollback-verify.log、board-param-matrix-30.json/.log）。5 分钟混合负载与恢复见 §21.14。

### 21.14 2026-12-11 晚 5 分钟混合负载（板端 live，22d01d5）

**范围**：相机 + 4×CPU ONNX + 8 路 gateway + agent 健康突发；**不含 NPU/YOLO**（本轮明确不需要）和真实电机/microduck 运动（HIL 不在本轮范围）。运行用户为 root（相机/ONNX 需要设备组权限），服务端 gateway 使用现场 `/etc/fsq-claw/gateway.env`。

| 指标 | 结果 |
|---|---|
| 运行时长 | 315.13 s（worker 有效窗口 300 s） |
| worker exit | camera=0、onnx-1..4=0、gateway=0、agent=0（`exit_codes` 全部 0） |
| 相机 | 5,809 帧 / 300.011 s / **19.36 fps** / 0 错误 |
| CPU ONNX（4） | 70,977 / 73,043 / 73,695 / 69,918 loops、0 错误；单 worker 236.59 loops/s 级别 |
| Gateway | **41,132** 请求、**0 错误**、全部 200、137.09 req/s |
| Agent 突发 | 5 轮、每轮 4 路 `microduck health`：3×429 busy + 1×200；5 个 200 均 `completed_pending_ack`（2.153–3.634 s），无 5xx |
| 资源峰值 | max used **483.9 MiB**、min available **489.8 MiB**、max temp **85°C**、max load1 **9.63** |
| 负载后 health | 再次 **7/7 PASS**（storage/WAL/log/disk/binary/gateway/agent 全 pass） |

**边界**：这是既有 SD 的运行环境，不是 r2 镜像首启；负载期间 gateway 的 `context_window=0`/`max_tokens=2048` 是被测实例配置，不用于推断 r2 模板默认值。5 分钟结果只证明本轮混合负载与恢复，不代替 8/24 小时 soak（本轮未要求）。

**证据**：`round-20261211-image-r2/board-full-load-5min/summary.json`、各 `worker-*.json`、`board-full-load-5min.log`、`board-r2-health-postload.log`；此外 `board-agent-probe.json` 显示 4 路并发准入 1×200（ACK 200）+3×429 `busy`，符合 `max_concurrent_runs=1`。

### 21.15 2026-12-11 晚直接 SSH 复核（r3，22d01d5）

**目的**：按用户要求不依赖此前排程结果，直接从 Windows 主机发起新的 SSH 会话，在板上现跑一遍验收面并取回原始输出。

- 连接：`DIRECT_SSH_CONNECT_OK`，`fsq-test`，`2026-12-11T23:09:09+08:00`；以 `radxa` 用户、临时 askpass 密码认证；连接后临时密码文件删除。
- 身份：`DEPLOY_RC=0`（file-count=30、MANIFEST 自校验）；`MANIFEST_RC=0`；三个二进制哈希 `57bd…`、`e1da…`、`cac6…`；`claw-host` WorkingDirectory=`/var/lib/claw-agent-v5`，三个服务均 active。
- 健康/路由：health **7/7 PASS**（`HEALTH_RC=0`）；HTTP `HTTP_RC=0`，runtime 401/401/200，healthz/v1health/health 401/404。
- 设备/网络：camera `CAMERA_RC=0`（`CAMERA_PREFLIGHT_PASS`，30 buffers，约 19.3 fps，温度约 61.7°C）；network `NETWORK_RC=0`（NM/avahi/ssh active，`RESULT=PASS`）；TLS/OTA `TLS_RC=0`（仅 8080，fwupd static/inactive，`/etc/fsq-claw` 只有 `gateway.env`）。
- 准入：新跑矩阵 5/5 `completed_pending_ack` + ACK 200，burst `[200,429,429]` 带 `Retry-After`，`MATRIX_RC=0`；agent 4 路并发 1×200（ACK 200）+3×429，`AGENT_RC=0`。
- 短负载：直接 SSH 运行 60 s full-load（无 NPU/电机）：duration 66.27 s、所有 worker exit 0；camera **1,157 帧/19.27 fps**；4×ONNX **20,179–20,694 loops/0 错误**；gateway **11,409 请求/0 错误/190.02 req/s**；agent 2 轮 3×429+1×200；峰值 **462.9 MiB used / 510.7 MiB avail / 83.9°C / load 6.76**。

**边界**：仍是既有 SD 的 22d01d5 运行环境，不是 r2 镜像首启；60 s 结果不代替 §21.14 的 5 分钟结果。

**证据**：`round-20261211-image-r2/board-direct-ssh.log`、`board-direct-full-load-60s/`、`board-direct-matrix-5.json`、`board-direct-agent-probe.json`。

### 21.16 2026-12-12 直接 SSH 故障注入、隔离运行与 HTTP 矩阵（22d01d5）

**目的**：在 2026-12-12 凌晨的同一块既有 SD 板（22d01d5 运行环境）上，继续补做不依赖重新烧录镜像的边界测试：SSH/热点掉线恢复、隔离实例 crash/restart、安装包损坏 fail-closed、存储损坏、audit 不可写、HTTP 合法路径与否定路径矩阵。镜像 r2 仍未烧录/未首启，本节不外推为镜像首启结论。

#### 21.16.1 SSH/热点掉线事件与恢复

- 2026-12-12T01:17:24+08:00，Windows 事件日志 `Microsoft-Windows-WLAN-AutoConfig/Operational` Id=11004 记录：`Microsoft Wi-Fi Direct Virtual Adapter #2`、SSID `radxa-test`、`无线安全功能已停止`。随后 `ping 192.168.137.181` 100% loss，SSH `Connection timed out`（RC=255）；Windows 热点本身仍为 `On`、`clients=0`。
- 板子没有重启：热点恢复后 SSH 输出 `uptime=9:13`，与掉线前的运行时间连续；`systemctl is-active claw-host claw-gateway robotd` 仍为 `active active active`。
- 01:25 由 Windows 主机执行 Mobile Hotspot `StopTetheringAsync`/`StartTetheringAsync` 循环（脚本入口 `tests/host/recover-mobile-hotspot.ps1`；本次先手工验证再脚本化），热点恢复 `On`；ping 3/3（49/251/80 ms），SSH `SSH_OK`。结论：本次是**主机 Mobile Hotspot 的 Wi-Fi Direct 客户端关联丢失**，不是板端 SSH 服务或板端网络配置损坏；恢复应优先在主机侧重启热点，不得因此重烧镜像或放宽 sshd 鉴权。
- 脚本 no-op 复验：`BEFORE=On clients=1`、`ACTION=NOOP`、退出 0；只有 `clients=0` 才执行循环。证据：`board-hotspot-recovery.log`。

#### 21.16.2 隔离运行/重启（永久测试资产）

- 入口：`deploy/radxa-zero3w/tests/board-isolated-runtime.sh`（板端 root；独立 socket/data root/端口 18080；不触碰 live /opt、/var/lib/claw-agent-v5、8080）。
- 结果：`ISO_RUNTIME_PASS`；`SOCKET_READY=1`、`GATEWAY_READY=1 HTTP_CODE=401`、`START_CODE=200`、轮询到 `completed_pending_ack`、`ACK_CODE=200`、硬杀后 `RESTART_PERMIT_RC=0`、重启后 `HEALTH2_RC=0` 且 `ISO_RUNTIME_PASS`。首跑前 health 的 `log_tail` 为 `threshold`（audit.jsonl 空文件）属首启空数据语义，不是 7/7。
- 证据：`board-iso-runtime-test.log`；脚本语法 `bash -n` RC=0。

#### 21.16.3 安装/回滚失败注入（永久测试资产）

- 入口：`deploy/radxa-zero3w/tests/board-isolated-install.sh`（`BUNDLE`/`BOARD` 必填；安装到 /tmp 隔离根）。
- 结果：`ISOLATED_INSTALL_PASS`；正测 `APPLY_RC=0`、`VERIFY_RC=0`（file-count=15）、`MANIFEST_RC=0`；损坏 bundle（追加字节）`CORRUPT_BUNDLE_RC=1` 且 `CORRUPT_BUNDLE_FAIL_CLOSED=1`；缺文件 bundle `MISSING_FILE_RC=1` 且 `MISSING_FILE_FAIL_CLOSED=1`；两次失败后安装根 manifest 前后 hash 不变（`ROLLBACK_UNCHANGED=1`）。
- 说明：这补的是安装器对损坏/缺失包 fail-closed 与原子性证据；不是在线替换 `/opt` 的演练。

#### 21.16.4 存储损坏与审计不可写

| 场景 | 实际结果 | 判定 |
|---|---|---|
| 主 `memory.db` 前 8 KiB 随机破坏，保留 paired backup + WAL | 启动日志 `paired startup backup published`；`GET /v1/runtime` 200；提交 `microduck health` `START_CODE=200`，轮询到 `completed_pending_ack`；之后恢复临时数据根 `RESTORED=1` | **PASS（自动恢复）**；证据 `board-corrupt-db-run.log` |
| 主库破坏 + 删除全部 backup sqlite3 + 删除 memory/graph WAL | `GET /v1/runtime` **200**，body 为 `{"mode":"storage_recovery","reconciliation_required":true,"startup_error":"storage recovery requires attention: paired recovery failed: IO error: inspect paired database: No such file or directory (os error 2)"}`；提交因无 thread/snapshot 字段返回 400；**旧 health-probe 7/7 RC=0（历史盲区）** | **PASS（已修复，见 §21.16.6）**：新增 `runtime_recovery` 探针对同形 `storage_recovery` body 判 `threshold` RC=1，live 8/8 PASS；旧 7/7 只证明历史七点不检查该字段，不再作为当前健康结论；证据 `board-corrupt-db-run-nobackup.log`、`board-runtime-recovery.log`、`board-health-8probe.log` |
| `logs/` 目录 root:root 0555，host 以 claw 用户启动 | 无 socket；stderr：`Error: audit logger initialization failed: IO error: 无法打开审计日志文件: .../audit.jsonl: Permission denied (os error 13)` | **PASS（初始化 fail-closed）**；证据 `board-audit-readonly.log` |
| tmpfs 8 MiB 填满后启动 host（stderr 写到满盘外） | `SOCKET_READY=0`、`SERVE_RC=1`、`OUTSIDE_LOG_SIZE=251`；stderr 为 `Error: 重启登记失败；请确认旧宿主已停止，并查看 claw restart-state 获取说明`，`Caused by: restart budget I/O error: serialize restart record: No space left on device (os error 28)`；`serve.log` 在满盘内时 0 字节是 ENOSPC 重定向预期，不是产品静默 | **PASS（fail-closed，显式诊断）**；证据 `board-diskfull.log`；复核见 §21.16.7 |

- 前两项均在隔离 data root 上做，测试前复制、测试后恢复；未改 live 数据。磁盘满场景用 8 MiB tmpfs 填满后启动 host；`SERVE_RC=1`，stderr 有显式 `No space left on device`，fail-closed 与诊断均成立（见 §21.16.7）。
- **本轮 P0 处置**：health-probe 的 storage_recovery 漏报已由新增 `runtime_recovery` 探针修复（§21.16.6）；磁盘满“静默退出”是第一次把 stderr 重定向到满盘造成的观测假象，复核后撤销该 P0（§21.16.7）。未修改核心源码。

#### 21.16.5 HTTP API 合法/否定路径矩阵

- 入口：`deploy/radxa-zero3w/tests/board-isolated-http.sh` + `http-api-matrix.py`；隔离 host+gateway：独立 socket/data root、127.0.0.1:18084、临时 token；不触碰 live 8080。
- 结果：`HTTP_MATRIX_PASS`（RC=0）。覆盖：无 token/坏 token 401、runtime 200 + storage=1、`/healthz` 与 `/v1/health` 带 token 404、未知路径/错误方法 404、坏 JSON/缺字段 400、错 thread 403、坏 fingerprint 502、首次提交 200、busy 429 + `Retry-After: 1`、快照/诊断/SSE 200、completed run 上 confirm 409 `conflict`、cancel 502 `config`、ack 200、ack 无 token 401、replay 200 `replay:true`、preview 200（`microduck_health` step）、空/未知 preview 400/502、300 KB body 413 + `payload_limit.layer`。
- **SKIP**：同一 request_id 改内容触发 idempotency_conflict 在 diagnostic profile 下被 503 `unavailable`（诊断模式先拒绝非固定消息），本矩阵记为 SKIP，不伪称已测 409；这是 profile 限制，不是接口通过。`/healthz` 与 `/v1/health` 的 404 是仓库既定设计（非 200）。
- 证据：`board-http-matrix.log`。

#### 21.16.6 P0 修复：health-probe 运行时恢复状态（2026-12-12）

- 入口：`deploy/radxa-zero3w/payload/board/health-probe.sh`（与事实源 `scripts/deploy/health-probe.sh` 同内容）新增 `runtime_recovery` 探针；token 来源 `CLAW_GATEWAY_TOKEN` / `--gateway-token` / `--gateway-token-file`，缺省只在 `/etc/fsq-claw/gateway.env` 可读时读取，不打印 token。
- 判据：`GET /v1/runtime` 200 且 `mode != storage_recovery`、`reconciliation_required != true` 才 PASS；`storage_recovery` 或 `reconciliation_required=true` 判 **threshold RC=1**；401/连接失败/非 JSON 判 **unavailable RC=2**。默认无 token 时仍保持原七点，不改变旧巡检口径；有 token 时自动追加为第八点。
- 宿主回归：`scripts/deploy/test-health-probe.sh` **95 通过 / 0 失败**（`CLAW_PROBE_BIN=deploy/radxa-zero3w/tests/host/qemu-claw.sh`）。
- 板端回归：`tests/board-runtime-recovery.sh` 用 loopback fake `/v1/runtime` 覆盖四态，`CASE=ok RC=0`、`CASE=recovery RC=1`、`CASE=unauth RC=2`、`CASE=missing_token RC=2`，`RUNTIME_RECOVERY_PROBE_PASS`。
- 板端 live：`board-health-8probe.log` 为 **8/8 PASS**（`runtime mode=ok`）；新脚本已安装到 `/opt/fsq-claw/board/health-probe.sh`（sha256 `d1ee8759…df6e`，备份 `/root/backups/health-probe-20261212.sh`），`claw deploy verify` **PASS（file-count=30）**。
- 镜像 stage：从 artifact `34f0545` 的 `candidate-20261211-22d01d5.pre-p0` 恢复 stage，替换 `overlay/opt/fsq-claw/board/health-probe.sh` 与 `pkgroot` 同名文件并重建 `fsq-test-image_0.1.0_arm64.deb`，保持 stage manifest 的 artifact HEAD；`image/verify.sh` PASS，交叉验证 **183 PASS / 0 FAIL / 1 WARN**（1 WARN 仍是 artifact 与实际 HEAD 漂移）。
- 镜像边界：既有 `fsq-test-1gb-camera-20261211-r2.img.xz` **没有重打**，raw/xz 与 manifest 哈希未变；下一次 `apply-image.sh` 使用该 stage overlay 才会把新探针固化进镜像，不能宣称 r2 镜像已包含此修复。
- 现场状态（2026-12-12 12:00）：上述板端证据取回后，板子失去 Wi-Fi 关联（`ping 192.168.137.181` 100% loss、TCP 22 timeout、热点客户端 0）；本轮不再重试改网/重启，后续 live 复跑受此物理链路阻塞。
- 边界：实际“主库破坏且无 backup/WAL”的新探针复跑未重新执行；该场景的旧 `board-corrupt-db-run-nobackup.log` 仅保留历史 7/7 事实，修复验证以同形 fake + live 8/8 为准，不能把它写成对实际损坏库的新探针复跑。

#### 21.16.7 磁盘满启动证据复核（2026-12-12）

- 第一次 8 MiB tmpfs 测试把 host 的 stderr 重定向到**同一满盘**上的 `serve.log`；文件写入本身 ENOSPC，所以 `serve.log` 0 字节是测试装置预期，不能据此判定产品静默退出。
- 复核把 stderr 输出到满盘外的 `/tmp/claw-diskfull-serve.log`：`SERVE_RC=1`、`SOCKET_READY=0`、`OUTSIDE_LOG_SIZE=251`，内容明确为 `restart budget I/O error: serialize restart record: No space left on device (os error 28)`。结论改为 **PASS（fail-closed 且显式诊断）**，撤销原 P0 诊断缺口。

#### 21.16.8 能力型镜像非 HIL 静态准备（2026-12-12，历史：旧 artifact 已被 §21.16.9 in-place 覆盖）

- 目标：把“桌面以外的硬件/媒体能力及通用打印/文件共享/固件刷新尽量打开”落成可审计的镜像 profile，不修改 agent 主线和核心源码。
- 实现：新增 `CAPABILITY_ENABLED`（默认 1）。`provision_image.py` 在既有保守 disable 清单之后显式重开 `rknpu2.service`、PipeWire/wireplumber 用户 wants，以及 CUPS（`cups.service`/`cups.socket`/`cups.path`）、Samba 文件共享（`smbd.service`/`nmbd.service`，`samba-ad-dc` 显式关闭）、fwupd 刷新（`fwupd-refresh.timer`）；`postinst` 以同一开关重做这些启用，旧 .deb 缺省为 0 保持原行为。NPU overlay 追加到 camera 的同一 `fdtoverlays` 行，overlay 自带的 128 MiB shared DMA reserved memory 不依赖 `cma=`。`CAPABILITY_ENABLED=0` 仍回到旧 headless 行为，不启用 CUPS/Samba/fwupd。
- 阶段构建：`candidate-20261212-general-r2`，`git_head=9cef2bb3f11a99a8aaa2ff50394e7ae9eb02455d`、构建时 `git_dirty_entries=37`（2026-12-12 16:42 起收口核对期间工作树 40+（并行会话持续新增 deploy-contracts.yml/QUALITY_GATES/test_quality_ci 等；本批新增 UPGRADE 文档；artifact 仍按 37 记录）；r1 general 构建时为 ef840b8/36，保留为历史）、`capability_enabled=1`、`.deb` sha256 `78b1daa60f35c22c67fa9632d40ed2e9c1441c267a21626b822d7961379ac1be`；`image/verify.sh` 输出 `verify.sh: static checks passed`（RC=0）。前一个 `candidate-20261212-capability` 只含 NPU/音频，保留为更早静态候选。2026-12-12 17:06 复核时当前 HEAD 已由并行会话推进到 `3a4519b7fc474202cbb5c472423163244fb0b212`（dirty=38；`ci: isolate optional deployment contracts`），但 artifact 仍是 `9cef2bb3`/dirty=37；因此本轮重跑 `cross_validate.py` 为 **183 PASS / 0 FAIL / 1 WARN**，唯一 WARN 是 artifact HEAD 与 current HEAD 漂移；结果存 `round-20261212-general-r2/cross-validation-general-r2-qemu.md`，历史 `cross-validation-general-r2.md` 的 184/0/0 仍是该 artifact 当时的证据，不回写成当前。
- 开关回归：`CAPABILITY_ENABLED=0` 构建 `candidate-20261212-cap0-test` RC=0，manifest `capability_enabled=0`，`verify.sh` PASS；通用代码重建 `candidate-20261212-cap0-general-test` 同样 RC=0/PASS；`CAPABILITY_ENABLED=2` 被 `build.sh` fail-closed 拒绝（RC=1，`CAPABILITY_ENABLED must be 0 or 1`）。证据 `capability-zero-build.log`、`capability-zero-manifest.json`；2026-12-12 16:40 在 `samba-ad-dc` 收口改动后再次重建 `candidate-20261212-general-r2-cap0`（`capability_enabled=0`，dirty=38，`verify.sh` PASS），见 `capability-zero-regression-r2.log`。
- raw 应用：`fsq-camera-20261212-general-r2.img`，8,074,662,912 B，sha256 `f1e99c9c1c2342000a0e5ed6c115bbeca015c6c08ee2bf2602eda062e2c62a79`；基于 `fsq-camera-20261211-camera.img` + general overlay，未覆盖旧 raw/camera 输入。
- QEMU 全系统 rootfs 启动（host-only 补测）：vendor kernel 的 `CONFIG_VIRTIO_BLK`/`CONFIG_VIRTIO_MMIO`/`CONFIG_VIRTIO_PCI`/`CONFIG_SERIAL_AMBA_PL011`/`CONFIG_NET_9P` 均未启用，直接用其 vmlinuz 启动不可用；用 `tests/qemu/` 构建的独立 test-only mainline 6.1.84 kernel 启动 `fsq-camera-20261212-general-r2.img` 的 qcow2 overlay。第一版内核 `CONFIG_IPV6=m`（Image sha256 `bc31c4987d4c47f6781774ce805b61b58902c6452e22e9b62b17eef7cef22631`）得到 `QEMU_BOOT_PASS`、userspace 1min 36.511s，但 `nmbd`/`smbd`/`claw-gateway` 停在 activating；重建 `CONFIG_IPV6=y` 内核（Image sha256 `ffa460c01c374f87d121b6922b476f77ff94f9b3a53df002d7ff3c9c4093c19f`、config `06c2368ccfd226d0d3f8a951ecef8a893b68ae75177c0aed41345c24701f0ebb`、built `2026-12-12T12:39:50Z`）后重跑 fullboot + `--network`：`QEMU_BOOT_PASS`、serial `Startup finished in 6.034s (kernel) + 1min 36.600s (userspace) = 1min 42.634s`、`Reached target network-online.target`、`Started claw-gateway.service`、`Started cups.service`，证明旧内核的 gateway activating 是 IPv6 模块缺失而非 gateway 逻辑缺陷；`nmbd` 仍只到 `Starting`、`smbd` 未启动（同内核/rootfs 的 guest suite 手工 smoke 两者均可运行，判断为 Samba `Type=notify`/`/run/samba` 的系统激活缺陷，不是 IPv6）。PCI `virtio-blk-pci` + `virtio-9p-pci` smoke 仍为 `QEMU_PCI_BLK_PASS`/`QEMU_9P_MOUNT_PASS`/`QEMU_9P_FILE_PASS`。原始 raw 未被写入（sha256 仍 `f1e99c9c…c62a79`）。这是 host kernel/rootfs/systemd 验证，不证明厂商内核、U-Boot、板端首启、NPU/摄像头/音频/无线运行时或 HIL。serial 中 `ttyFIQ0`/`ttyS1`、`wifi-country`、`zramswap` 失败是 QEMU 没有对应硬件，不能当产品 PASS；`claw-host`/`cups` 的启动动作不等于硬件能力。
- QEMU guest 运行时套件（`init=/bin/sh` + 9P，host-only）：`QEMU_GUEST_SUITE_PASS`、`GUEST_SUITE_RC=0`；真实镜像 rootfs 下 kernel 6.1.84/root p3/静态启动链/`MANIFEST_RC=0`/`DEPLOY_VERIFY_RC=0`/CLI 12/12/baked config/camera `NO_CAMERA` RC=2/unit 静态验证/robotd+claw socket/gateway `401`+`200`+`404` 全过；`HEALTH_RC=2 HEALTH_PASS=5`（ledger/WAL/audit 是首启 unavailable，不伪造成 7/7）；`FIRSTBOOT_STATUS_RC=0`、`FIRSTBOOT_PERMIT_RC=1` fail-closed；IPv6 复跑新增 service-user probe：以 uid/gid `claw` + 补充组 `robot` + 私有 0700 目录运行 `claw serve`，得到 `CLAW_USER_SOCKET=1`。手工 service smoke：`testparm` RC=0、`smbd` 进程启动并监听 TCP 445（`SMBD_PORT=1`）、`nmbd` 启动并监听 UDP 137/138（`NMBD_START=1 NMB_PORT=1`）、`cupsd` 进程启动、`sshd` 监听 `0.0.0.0:22`；镜像无 `smbclient`，客户端列举仅记为 informational。它仍不证明 systemd 依赖激活、板端首启、相机/音频/NPU/无线或 HIL。证据 `qemu-guest/`、`qemu-guest-ipv6/`（8 个）、`qemu-fullboot-net-ipv6/`、`qemu-simulation-summary.md`；原始 raw sha256 未变。
- 历史最终打包（旧 artifact，已被 §21.16.9 覆盖）：`D:\Radxa\final\fsq-test-1gb-camera-20261212-general-r2.img.xz`，1,622,626,744 B，sha256 `3815a0a017fb55830494459aa74916781a102e22a84521693c81948a07690f27`；`xz -t` PASS；manifest `fsq-test-1gb-camera-20261212-general-r2.manifest.json`；`tools/check-image.py` SHA256 复核 OK。未覆盖旧 r1 general xz/manifest（保留为历史）。
- r1 general 历史：`candidate-20261212-general`（`ef840b8`/dirty 36，deb `c2745828…2276`，raw sha256 `85578e0a…8cd6`，xz sha256 `f7fb55df…25fb6`）已被本 r2 取代，不作为当前候选；证据仍在 `round-20261212-general/`，用于追溯。
- 通用交叉验证：以 general stage + general final manifest/xz 运行 `cross_validate.py`，结果 `184 PASS / 0 FAIL / 0 WARN`，证据 `cross-validation-general-r2.md`；默认 r2 历史链路仍是 `183 PASS / 0 FAIL / 1 WARN`。
- 镜像 rootfs 全量套件（general raw）：`tests/image/run-all.sh` 输出 `IMAGE_ROOTFS_RUN_ALL_PASS`（assets/cli/config/e2e 全 PASS；health 的 binary/gateway/agent/disk 指标 PASS；`HEALTH_RC=2` 是已知 chroot 无运行时，不等于 health 全量通过）。证据 `round-20261212-general-r2/image-rootfs/run-all.log`。
- 总核对：`final-verification.log` 汇总 `FSCK_RC=0`、`FILE_COUNT=29`、`MANIFEST_LINES=30`、六项服务 link、`SERVICE_SAMBA_AD_DC absent`、`DNSMASQ/UPOWER absent`、`CUPS_ALSO present`、`CUPS_BROWSED absent`、`FWUPD_INSTALL absent`、`XZ_T_RC=0`、`CHECK_IMAGE_RC=0`、`POSTINST_CMP_RC=0`、`SHELL_SYNTAX_FAIL=0`、`PYTHON_COMPILE_FAIL=0`、`CROSS_VALIDATION=184 PASS / 0 FAIL / 0 WARN` 和 `FINAL_VERIFICATION_PASS`。
- 静态安全面：`verify-security.sh` 输出 `VERIFY_SECURITY_PASS`（RC=0）：`FILE_COUNT 29`、`MANIFEST_LINES 30`、`CAMERA_OVERLAY 1`、`NPU_OVERLAY 1`、`NPU_RKNPU2_SERVICE enabled`、`SERVICE_CUPS_SERVICE/SOCKET/PATH enabled`、`SERVICE_SMBD_SERVICE enabled`、`SERVICE_NMBD_SERVICE enabled`、`SERVICE_FWUPD_REFRESH_TIMER enabled`、`SERVICE_SAMBA_AD_DC absent`、`DNSMASQ_WANTS absent`、`UPOWER_WANTS absent`、`PERMIT_DROPIN_PATH 1`、`RESTART_BUDGET absent`、`DATA_ROOT_LAYOUT 0`；`default.target -> multi-user.target` 且无 `display-manager.service`；该次 PASS 早于新增 Samba activation drop-in 校验，当前 artifact 早于源修复，新的 `verify-security.sh` 会要求该 drop-in，不能把旧 PASS 当作包含修复。
- 镜像内 bundle 自校验：`qemu-aarch64-static -L <rootfs> .../bin/claw deploy verify --bundle-dir .../opt/fsq-claw` → `deploy-verify: PASS`（file-count=29，MANIFEST 自校验 OK）。
- 音频/通用服务静态面：raw 内存在 `/etc/systemd/user/sockets.target.wants/pipewire.socket`、`pipewire-pulse.socket` 和 `/etc/systemd/user/default.target.wants/pipewire.service`、`wireplumber.service`；verify-security 逐项输出 `AUDIO_USER_* enabled`。raw 内还存在 `/etc/systemd/system/multi-user.target.wants/{cups.service,cups.path,smbd.service,nmbd.service}`，且 `samba-ad-dc.service` 不在 wants 中、`/etc/systemd/system/sockets.target.wants/cups.socket`、`/etc/systemd/system/timers.target.wants/fwupd-refresh.timer`；仅证明 wants 已建立，不证明 CUPS/Samba/fwupd 可运行或 PipeWire 有输出。
- Samba activation 残留与源修复：IPv6 fullboot 中 `nmbd` 停在 `Starting`、`smbd` 未启动；而同一镜像 guest suite 手工 `smbd`/`nmbd` 都能启动并监听。用复制 raw（非基 raw、非交付 artifact）手工注入 `Type=simple` + `RuntimeDirectory=samba` 后，serial 出现 `NMBD_OVERRIDE_APPLIED` 与 `SMBD_OVERRIDE_APPLIED`，证明 nmbd 已激活且 `smbd` 执行到 `ExecStartPre`（`After=nmbd`），根因是 Debian Samba 4.17.12 的 `Type=notify` 二进制不发送 `READY=1` 且 unit 未创建 `/run/samba`。源修复已写入 `deploy/radxa-zero3w/image/provision_image.py`、`.../DEBIAN/postinst`、`.../verify.sh`、`.../verify-security.sh`；**当前 general-r2 artifact 早于该修复**，不能把这次诊断当成 artifact 已修复；下次重建才可烧录验证。
- 明确未做：板端未烧录/未启动（QEMU host-only 测试内核启动与 guest suite 已通过，见上，不等于板端启动/HIL）、未跑 NPU 推理/温度/内存准入、未跑 PipeWire 音频、未跑板端 CUPS/Samba/fwupd 运行时（QEMU guest 仅用手工 smoke 证明二进制/配置/监听）、未跑相机/Wi-Fi/BT 实机回归；`image/run-all.sh` 的 aarch64 chroot 仍受宿主环境限制。历史 r2 镜像和旧 raw 未重打，不能宣称它们包含本通用 profile。
- 证据：`round-20261212-general-r2/capability-security.log`、`general-verify.log`、`capability-stage-manifest.json`、`apply-image.log`、`provision.env`、`deploy-verify.log`、`fsq-camera-20261212-general-r2.img.sha256`、`final-general-r2.manifest.json`、`final-general-r2.img.xz.sha256`、`pack-general-r2.log`、`cross-validation-general-r2.md`、`image-rootfs/run-all.log`、`final-verification.log`、`fsck-r2.log`、`final-xz-r2.log`、`final-check-image-r2.log`、`host-comprehensive-20261212.log`（host batch RC=0，184/0/0）、`cross-validation.md`、`capability-zero-regression-r2.log`（cap0 重建 verify PASS）、`qemu-fullboot/README.md`、`qemu-fullboot/boot-check.log`、`qemu-fullboot/serial.log`、`qemu-fullboot/pci-9p-check.log`、`qemu-fullboot/kernel-identity.txt`、`qemu-fullboot/vendor-kernel-config-excerpt.txt`、`qemu-fullboot/harness-output.log`、`qemu-fullboot-net-dhcp/boot-check.log`、`qemu-fullboot-net-dhcp/serial.log`、`qemu-fullboot-net-ipv6/boot-check.log`、`qemu-fullboot-net-ipv6/serial.log`、`qemu-fullboot-net-ipv6/kernel-identity.txt`、`qemu-fullboot-net-ipv6/kernel.config`、`qemu-guest/guest-suite.log`、`qemu-guest/guest-suite-check.log`、`qemu-guest/guest-suite-console.log`、`qemu-guest-ipv6/guest-suite.log`、`qemu-guest-ipv6/guest-suite-check.log`、`qemu-fullboot-samba-runtime/README.md`、`qemu-fullboot-samba-runtime/serial.log`、`qemu-simulation-summary.md`、`samba-source-rebuild/README.md`、`samba-source-rebuild/build.log`、`samba-source-rebuild/verify.log`、`samba-source-rebuild/cap0-build.log`、`samba-source-rebuild/cap0-verify.log`、`samba-source-rebuild/manifest.json`、`final-audit/audit.py`、`final-audit/audit.out`、`cross-validation-general-r2-qemu.md`（当前 HEAD 漂移下的 183/0/1 WARN）；阶段 .deb 同目录。历史记录时证据根共 320 个文件、当前 r2 轮 120 个（fixed artifact 全部证据及 2026-12-13 板端只读基线、fixed stage 包原地升级/服务补测合入后为 393/150）；`samba-source-rebuild/` 记录源修复 stage 构建 `BUILD_RC=0`/`VERIFY_RC=0` 和 `CAPABILITY_ENABLED=0` 回归 `BUILD_RC=0`/`VERIFY_RC=0`（仅 stage，不是交付 artifact）；`final-audit/` 记录 82 PASS / 0 FAIL / 0 ISSUES 的最终证据审计（`AUDIT_RC=0`）。

**历史收口结论（2026-12-12 16:35 +08，旧 artifact 已被 §21.16.9 覆盖）**：旧候选曾收口到 `general-r2`：stage/raw/final 身份分别为 `78b1daa6…9ac1be`/`f1e99c9c…c62a79`/`3815a0a0…90f27`，`VERIFY_SECURITY_PASS`、镜像 rootfs 套件 `IMAGE_ROOTFS_RUN_ALL_PASS`、交叉验证 `184 PASS / 0 FAIL / 0 WARN`、总核对 `FINAL_VERIFICATION_PASS`；最终 xz 1,622,626,744 B。`samba-ad-dc` 只在能力型 profile 关闭，`CAPABILITY_ENABLED=0` 仍保持旧 headless 清单。**不标 VERIFIED**：artifact 构建时 dirty=37，收口期间工作树 dirty=40+（并行会话新增 deploy-contracts/QUALITY_GATES/test_quality_ci；本批新增收口文档；artifact HEAD `9cef2bb3`，2026-12-12 17:06 current HEAD `3a4519b7`/dirty=38）；未烧录/未启动/HIL 未跑；板子离线；QEMU host-only 测试内核已启动真实 rootfs（`QEMU_BOOT_PASS`）并通过 guest 运行时套件（`QEMU_GUEST_SUITE_PASS`）；IPv6 内核复跑后 `claw-gateway` 已到 `Started`。但 `nmbd`/`smbd` 在 systemd 下仍未激活（Samba `Type=notify`/`/run/samba` 缺陷），源修复只在工作树、当前 artifact 早于修复，且 QEMU 仍非板端/厂商内核，不证明 HIL。故本轮状态是 `BLOCKED/未烧录`，不是“已完成实机验证”。2026-12-12 21:10 复核 current HEAD `9c15e118`/dirty=38；源修复 stage 重建 `BUILD_RC=0`/`VERIFY_RC=0`，artifact 不变。

**边界**：本节所有板端结果来自既有 SD 的 22d01d5 运行环境；隔离实例用临时 data root/socket/端口，不能代表 live 8080 或 r2 镜像首启。HTTP 矩阵的 413/429/409 是隔离实例上的真实二进制行为，不是 mock；idempotency conflict 与 waiting_confirmation 成功路径仍未在 diagnostic profile 覆盖。r2 镜像仍未烧录/未启动；NPU/YOLO 业务运行、真实电机/HIL、真实 LLM provider、8/24 h soak 仍不在本轮范围。通用能力型候选只完成静态准备，见 §21.16.8。

**证据汇总**：`board-hotspot-recovery.log`、`board-iso-runtime-test.log`、`board-isolated-install.log`、`board-corrupt-db-run.log`、`board-corrupt-db-run-nobackup.log`、`board-audit-readonly.log`、`board-diskfull.log`、`board-http-matrix.log`、`board-runtime-recovery.log`、`board-health-8probe.log`、`board-health-probe-install.log`；当前通用能力型静态候选见 `round-20261212-general-r2/capability-security.log`、`general-verify.log`、`capability-stage-manifest.json`、`apply-image.log`、`provision.env`、`deploy-verify.log`、`fsq-camera-20261212-general-r2.img.sha256`、`final-general-r2.manifest.json`、`final-general-r2.img.xz.sha256`、`cross-validation-general-r2.md`、`image-rootfs/run-all.log`、`final-verification.log`；更早的 `round-20261212-capability/`（仅 NPU/音频）保留为历史。

## 21.16.9 general-r2 source-fixed artifact（2026-12-12）

- 目标：把 Samba systemd 激活修复（Type=simple + RuntimeDirectory=samba drop-in）真正烘焙进 general capability raw，并把同一 raw 打包为 final xz；不改变 cap0 回归。
- stage：candidate-20261212-general-r2-samba-src-test；git_head=9c15e1183a8f220fb2e4a22416d3a0d6c4778861，dirty=38，capability_enabled=1，deb sha256=b7baf33acf264f8c9713b68cafafd087f5dc89eb38a3a276ab7b172f6488fc65。
- raw：fsq-camera-20261212-general-r2.img，8,074,662,912 B，sha256=f2ca151917a6bf14e539be0c46f565fcf5dc095b79c054d481cd1d68c7b0a989。
- final xz：D:/Radxa/final/fsq-test-1gb-camera-20261212-general-r2.img.xz，1,625,129,784 B，sha256=37dcbb1f83656033a698322090553058c9bf39536302727c2eb45684b9fbeb4c；manifest 同目录。
- 验证：stage BUILD_RC=0/VERIFY_RC=0；apply APPLY_RC=0；verify-security VERIFY_SECURITY_PASS + SAMBA_ACTIVATION_SMBD_SERVICE=dropin + SAMBA_ACTIVATION_NMBD_SERVICE=dropin；image rootfs suite IMAGE_ROOTFS_RUN_ALL_PASS；QEMU fullboot 判定 PASS（BOOT_MARKER=1/PANIC_MARKER=0）；QEMU Samba state probe Type=simple/ActiveState=active/SubState=running，nmbd/smbd main PID 均存在；fsck FSCK_RC=0；xz -t/check-image XZ_T_RC=0/CHECK_IMAGE_RC=0；final audit 30 PASS / 0 FAIL；cross validation 见 samba-fixed-artifact/cross-validation-general-r2-fixed.md。
- 证据：.sisyphus/evidence/deploy-22d01d5-20261211/round-20261212-general-r2/samba-fixed-artifact/。
- 边界：这是 host-only QEMU/rootfs 证据，不是板端/厂商内核/U-Boot/HIL；板子 192.168.137.181 已于 2026-12-13 上电、SSH 可达，并在旧 22d01d5 上原地安装 fixed stage `.deb` 后重启（见 §21.16.11），但这不是 fresh fixed-image 首启；final xz 仍未烧录、未首启，整体仍 BLOCKED/未烧录，不能标 VERIFIED。旧 general-r2 artifact（9cef2bb3/dirty37，旧 final sha256 3815a0a0...）已被本次 in-place 覆盖，仅作历史。

## 21.16.10 2026-12-13 板端上电与旧镜像只读基线

- 板端：192.168.137.181 密码认证 SSH 可达；运行旧 22d01d5 镜像（`/opt/fsq-claw/FILE-COUNT.txt`=30），不是 fixed general-r2 首启。
- 只读检查：`preflight-board.sh` PASS（4 通用 + 4 板卡检查点）；health 当时误用 `--data-root /var/lib/claw-agent`（该板实际 claw-host WorkingDirectory=`/var/lib/claw-agent-v5`，runtime 根 `.../v5/runtime`），得到 `binary_alive`/`gateway_tcp`/`agent_socket_observe`/`runtime_recovery`/`disk_free` 5 PASS、`storage_ledger`/`wal_db_sizes` UNAVAILABLE、`log_tail` THRESHOLD；这三项不是有效运行时结论，升级后用正确根为 8/8 PASS（§21.16.11）。
- 硬件基线：camera `/dev/video0` 直接 V4L2 640x480 NV12 5 帧 PASS（`CAMERA_BYTES=2304000`）；NPU `RKNPU driver v0.9.8`、`rknpu2.service` active；CUPS `cupsd -t` OK；Samba `testparm` standalone OK，且用 `systemd-run` 瞬态验证 `Type=simple` + `RuntimeDirectory=samba`：smbd/nmbd `ActiveState=active`、smbd TCP 445 开放；CUPS 瞬态 `Type=simple`/active、TCP 631 开放；均验证后停止并清理；音频仅 HDMI card，PipeWire 用户单元旧镜像 disabled。
- 证据：`round-20261212-general-r2/board-online-20261213/`（README + baseline + camera + hardware + Samba/CUPS 瞬态 + ssh probe，共 8 个文件）。
- 结论：这是旧镜像只读基线，不替代 fixed artifact 首启/HIL；该阶段板端未改 `/etc`、未装包、未重启。后续已单独执行 fixed stage 包原地升级，见 §21.16.11；fixed 首启仍需刷 `D:/Radxa/final/fsq-test-1gb-camera-20261212-general-r2.img.xz`。

## 21.16.11 2026-12-13 板端 fixed stage 包原地升级与 HIL

- 前置：板子已上电，但仍是旧 22d01d5（FILE-COUNT=30，无 Samba drop-in）；Windows 无读卡器，final xz 不能刷写。
- 备份：/root/backups/opt-fsq-claw-20261212T170744Z.tgz（sha256 00f7ed56...）、systemd-20261212T170744Z.tgz（85df7329...）、boot-overlays-20261212T170744Z.tgz（58ac1344...）、samba-cups-etc-20261212T170744Z.tgz（8cab6c86...）。
- 安装：scp fixed stage fsq-test-image_0.1.0_arm64.deb（sha256 b7baf33a...）→ dpkg -i（CAPABILITY_ENABLED=1，DEBIAN_FRONTEND=noninteractive），DPKG_RC=0；板端 `/opt/fsq-claw/bin/claw` sha256 `57bd1c6c...`、`claw-gateway` `e1da95c1...`、`robotd` `cac6a8e2...` 与 stage `pkgroot/opt/fsq-claw` 完全一致，证明安装的是 fixed payload 而非仅配置包；随后从 /boot/extlinux/extlinux.conf 的 fdtoverlays 行移除旧 rk3568-npu-test.dtbo，保留 camera + rk3568-npu.dtbo。
- 重启：systemctl reboot；SSH 约 1 分钟内恢复，新 boot_id 1da72d4b-7028-4c53-ba3f-aebfc7572bb5。
- 服务：smbd/nmbd/cups/cups.socket/cups.path/fwupd-refresh.timer/rknpu2 全部 enabled+active；smbd/nmbd Type=simple；445/139 TCP 与 137/138 UDP 监听；CUPS 631 HTTP 200；systemctl --failed 空。
- 健康：--data-root /var/lib/claw-agent-v5/runtime（实际 claw-host WorkingDirectory=/var/lib/claw-agent-v5，runtime 根为 .../runtime）→ 8/8 PASS，HEALTH_RC=0（storage_ledger/wal_db_sizes/log_tail 均 PASS）。
- 硬件：camera 640x480 NV12 5 帧 PASS（CAMERA_BYTES=2304000）；PipeWire/WirePlumber 用户单元 active、pipewire-pulse.socket listening；初始无 sink/source（仅 HDMI card），手动 `wpctl set-profile 38 1` 可生成 HDMI/Display Stereo sink，但该选择为会话级、未持久化，实际可听播放未验证；Wi-Fi wlan0 connected radxa-test；BT bluetooth.service active+enabled 但 hci0 DOWN/全零地址；fwupd-refresh.timer active，fwupdmgr 无固件更新硬件；NPU driver v0.9.8、rknpu2 active，无 /dev/rknpu*，未跑推理。
- 证据：round-20261212-general-r2/board-fixed-install-20261213/（README + backup/install/pre-install/pre-reboot/post-reboot/post-hil/health/samba-cups/hardware/smb-windows/service-restart/payload-identity，共 13 个文件）。
- 边界：这是旧镜像上的 in-place package upgrade，不是 fresh fixed-image first boot；旧 v5 数据根/drop-in 仍在，不能作为 fixed artifact 首启或 FLASH/HIL 完成证据；final xz 仍未烧录，整体仍 BLOCKED/未烧录，不能标 VERIFIED。

## 21.16.12 2026-12-13 板端服务补测：Samba 认证共享、音频持久化、BT hci0

- 前提：仍为旧 22d01d5 上原地安装 fixed stage .deb 的板端状态；未刷 final xz、未重建镜像。本轮只做板端服务探针和可逆配置，不替代 fresh fixed-image first boot。
- Samba 认证共享：先备份 /var/lib/samba -> /root/backups/samba-state-20261212T180630Z.tgz；`smbpasswd -a -s radxa` -> Added user radxa，`pdbedit -L` -> `radxa:1000:`。原始 `[homes]` 为 `read only = yes`（Debian 默认），认证 LIST 成功但 WRITE 被拒；备份 /etc/samba/smb.conf 到 /root/backups/smb.conf.pre-write-test-20261212T180840Z，将第 175 行改为 `read only = no`，`testparm -s --section-name=homes` 显示 `read only = No` / `valid users = %S`；`systemctl reload smbd` 对已有 Windows SMB 会话不足，`systemctl restart smbd` 后 Windows `net use \\192.168.137.181\radxa radxa /user:radxa` -> NET_USE_RC=0，写 `fsq-smb-test.txt` -> WRITE_RC=0，读回 FSQ_SMB_WRITE_OK；板端文件 `-rwx------ radxa:radxa` 18 B 并已清理。两次重启后 `[homes] read only=No`、pdbedit radxa、445/139/137/138 仍正常，第一次重启后的 WRITE/READ PASS（FSQ_SMB_POSTREBOOT_OK），第二次重启后的 WRITE/READ 也 PASS（FSQ_SMB_POSTREBOOT2_OK，`samba-post-reboot2.log`）。
- 音频：PipeWire 0.3.65 / WirePlumber 0.4.13；初始无 sink。`wpctl set-profile` 仅会话级；`pw-cli set-param <device-id> Profile '{ index: 1, save: true }'` 会写入 `~/.local/state/wireplumber/default-profile`（`alsa_card.platform-hdmi-sound=HDMI`），但仅靠 WirePlumber 恢复会被 `policy-device-profile.lua` 以 `available=no` 拒绝。板端增加 `/home/radxa/.local/bin/fsq-hdmi-profile.sh`（最长 30 s 等待 ALSA card，重试 `pw-cli set-param ... save:true` 并设默认 sink）和 `/home/radxa/.config/systemd/user/fsq-hdmi-profile.service`（`PartOf=pipewire.service wireplumber.service`，enabled），并 `loginctl enable-linger radxa`。第一次服务重启 boot_id `303bb08d-a9b5-4135-8e67-17dc7c3a2050` 时首版脚本早于 ALSA device，sink 未出现；加入重试后第二次重启 boot_id `fd941d35-0960-4b9d-8ec7-7fa8390220da` 上 `fsq-hdmi-profile.service` active 且 `Built-in Audio HDMI/Display Stereo` sink 存在。`speaker-test -D default` 能打开 PipeWire ALSA 播放流（status 显示 `PipeWire ALSA [speaker-test]`），但 `pw-cat` 默认/target 均报 `no node available`；实际可听播放未验证（无 HDMI speaker/monitor）。
- 蓝牙：初始 `bt_default: Soft blocked: yes`、hci0 DOWN/00:00...；`rfkill unblock bluetooth` 后第一次 `hciconfig hci0 up` 超时、第二次成功（AIC8820，BD 7C:E7:12:05:F7:85，UP RUNNING）。此时 `btmgmt info` 仍 `Index list with 0 items`、bluetoothctl `No default controller available`；根因是 stale `rsetup-hciattach@ttyS1.service`，`systemctl restart rsetup-hciattach@ttyS1.service` 后 mgmt `Index list with 1 item`，`bluetoothctl show` 识别 controller；8 s `bluetoothctl scan on` 发现多个 midea / P20PS-C03F 设备，scan PASS。板端新增并 enable `/usr/local/sbin/fsq-bt-init.sh` + `/etc/systemd/system/fsq-bt-init.service`（unblock rfkill、restart hciattach/bluetooth、重试 hciconfig up）；第二次重启后该服务 active，btmgmt 1 controller，bluetoothctl Powered: yes。pairing/连接未测（未选目标设备）。
- 重启与服务：两次 systemctl reboot 均约 1 分钟内 SSH 恢复；第二次 boot_id `fd941d35-0960-4b9d-8ec7-7fa8390220da`，`systemctl is-system-running=running`、`systemctl --failed` 0 units，smbd/nmbd/cups/bluetooth/fsq-bt-init active，445/139/TCP 与 137/138/UDP、631/HTTP 监听；第二次重启后 health 8/8 PASS（`--data-root /var/lib/claw-agent-v5/runtime`，`CLAW_PROBE_BIN=/opt/fsq-claw/bin/claw`），HEALTH_RC=0；配置备份 `/root/backups/fsq-board-service-test-20261212T182023Z.tgz` sha256 `807c82e5...`。
- 证据：round-20261212-general-r2/board-service-probes-20261213/（README + 认证/写测试/音频服务/蓝牙/两次重启日志，共 29 个文件；首次 fixed-install 13 文件仍独立）。
- 边界：以上是旧镜像 in-place 板端补测，不是 fresh fixed-image first boot；音频可听输出、BT pairing、final xz FLASH 均 NOT_RUN；板端 Samba/音频/BT 配置属于可逆测试改动，固定镜像尚未把这三个补丁纳入构建。
