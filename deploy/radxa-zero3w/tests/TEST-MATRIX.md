# Radxa Zero 3W 实机测试矩阵（2026-11-23—2026-11-26 历史记录）

本矩阵保留当时构建与配置的观测，文内“当前”“最新”指所注明日期，不证明后续提交。后续工作区进度见[主线任务看板](../../../docs/specs/2026-12-04-mainline-task-board.md)。

- 日期：2026-11-23
- 板卡：Radxa Zero 3W / RK3566 / 4×A55 / 973 MiB / Debian 12 / kernel 6.1
- robotd：FakeIo，六个 ONNX policy 已加载
- 当前事实源：../TEST-REPORT.md（当前 2026-11-23 快照）
- 测试时间：2026-11-23 01:08-01:26
- 证据根：.sisyphus/evidence/full-stack-20261122/
- 最新一轮：2026-11-26 第二轮（512 预算满负载、准入根因、Microduck agent 路径更正），见 T15/T16/T17 与 ../../../.sisyphus/evidence/npu-20261123/full-load-20261126b/

## 1. 判定规则

| 标记 | 含义 |
|---|---|
| PASS | 在本轮实机/模拟条件下通过，数据和证据一致 |
| PARTIAL | 主路径通过，但有背压、掉帧、tick 或未覆盖分支 |
| FAIL | 请求被拒绝、内容为空、契约不满足 |
| NOT_TESTED | 没有硬件、凭据、网络或时长，不能声称通过 |

不要把 PASS 外推到 HIL、真实 LLM、真实公网或 8/24 h。

## 2. 测试层级

| ID | 层 | 证明什么 | 不能证明什么 |
|---|---|---|---|
| T01 | 六 policy | ONNX policy 能加载、walk/sit/ground/kick/roulade 能 accepted | 真实舵机、物理稳定性 |
| T02 | 50 Hz | control_loop 的 achieved_hz 与 tick/missed | 硬实时 deadline |
| T03 | 相机 | V4L2/ISP 能出图、曝光可调、可连续抓流 | 目标检测、画质、HIL |
| T04 | range | robot.move + stop 在命令级能停 | 真实障碍物/刹车距离 |
| T05 | 云端 | OpenAI 兼容云的请求/响应/图片通路 | 真实公网/真实 LLM |
| T06 | agent | HTTP run、poll、ACK、内容、上下文 | 真实业务正确性 |
| T07 | 并发 | 多 run 的资源/存储/队列语义 | 多用户生产负载 |
| T08 | ONNX 感知 | pickup/pet 模型运行时和 fixture | 真实抬起/抚摸事件 |
| T09 | WAN | 代理延迟下的请求行为 | 丢包/断网/真实运营商 |
| T10 | 恢复 | provider 断供后错误可见、服务可继续 | 自动补偿/幂等 |
| T11 | 镜像 | 候选/基线镜像的静态和首启 | 未烧录的候选不能算通过 |
| T12 | NPU | kernel/driver/rknn_server/模型推理 | 未烧录/未推理不算通过 |

## 3. 当前矩阵

| ID | 场景 | 结果 | 判定 | 证据 |
|---|---|---|---|---|
| T01 | 六 policy 5 轮 | 172.7 s；walk 800/798；one-shot 30/30 | PASS | raw/policy_cycle_stress5.json |
| T02 | 10 min 混合 50 Hz | min 49.854 / avg 49.995 / max 50.178；missed=0 | PASS | raw/stress_soak_10min.json |
| T02 | 六 policy 切换 50 Hz | min 49.811 / avg 49.992 | PARTIAL | raw/policy_cycle_stress5.json |
| T02 | 60 s 稳态 50 Hz | min 49.854 / avg 49.9997 | PASS | raw/health_probe_steady_reboot_10hz.json |
| T03 | 相机单机 | 19.39 fps；曝光 278/256 黑，1500/1024/1024 可见 | PASS | camera/camera-test.json |
| T03 | 相机 10 min 并发 | 5,650 帧；11.66 fps avg；8.29 min；0 错误 | PARTIAL | raw/camera_stress_10min.json |
| T03 | 相机 -> agent 640 | HTTP 413，256 KiB body | FAIL | raw/agent_mm_camera640.json |
| T03 | 相机 -> agent 320 | 2,742 token 拒绝 | FAIL | raw/agent_mm_camera320.json |
| T04 | range/stop 10 次 | 10/10 accepted；stop 1.23-1.75 ms | PASS | raw/obstacle_full_sil.json |
| T05 | 直接云 8 请求 | 8/8；42,688 input / 4,096 output | PASS | raw/cloud_stress_full_sil.json |
| T06 | agent health 10 min | 44/44 内容 + ACK；2.997-4.442 s | PASS | raw/agent_health_loop_10min.json |
| T06 | planning 512 | 15.344 s；completed；内容空 | FAIL | raw/agent_plan_after_reboot.json |
| T06 | multimodal 196 KB | 413 | FAIL | raw/agent_mm_large_after_reboot.json |
| T06 | multimodal 12 KB | 3,733 token | FAIL | raw/agent_mm_small_after_reboot.json |
| T07 | 4 并发 | 3×200；2 failed + 1 429 storage；1 空 | FAIL | raw/agent_concurrency_after.json |
| T07 | 8 并发 | 4×429；4×200；2 failed + 2 空 | FAIL | raw/agent_concurrency8.json |
| T08 | pickup ONNX | 4 fixture；0.54-1.28 ms | PASS（模型级） | raw/onnx_extra.json |
| T08 | pet ONNX | 4 fixture；1.0-1.8 ms；均 class 1 | PASS（仅运行时） | raw/onnx_extra.json |
| T09 | 4G health | 2/2；2.778-3.107 s | PASS | raw/agent_health_wan.json |
| T09 | 4G planning | 16.077 s；空 | PARTIAL | raw/agent_plan_wan.json |
| T10 | provider 断供 | planning 1.183 s；provider error | FAIL 可观测 | raw/agent_plan_outage.json |
| T10 | provider 恢复 | planning 1.764 s；仍空 | PARTIAL | raw/agent_plan_recovery.json |
| T11 | camera 候选镜像 | static-only；未烧录/未启动 | NOT_TESTED | image/IMAGE-FIX-PLAN.md |
| T12 | NPU test image | 驱动 v0.9.8 + rknn_server 2.3.0 active；rknnlite load/init=0；单独 198.62 ms；reboot 后 202.07 ms | PASS（模型级 + reboot） | ../../../.sisyphus/evidence/npu-20261123/ |
| T13 | NPU + YOLO + agent + Microduck + camera + gateway 全开（2026-11-24 旧二进制） | 5 min：803.7 MiB used / 169.9 available / 93.1 °C；NPU 1.61 fps；camera 4.91 fps；3 min Microduck 7,082/7,097、15 busy、39.4 Hz；gateway 0 错误；无 OOM | **FAIL（实时/热/内存）** | ../../../.sisyphus/evidence/npu-20261123/full-load-20261124/ |
| T13 | 同一全功能场景（2026-11-26 最新构建，跑在 ledger v3 迁移副本上） | 5 min：835.6 MiB used / 138 available / 87.5 °C；NPU avg 381 ms → 2.62 fps；camera 19.25 fps；4×ONNX ≈596 loops·s⁻¹；8 路 gateway 25,008 请求 0 错误；3 min Microduck manual 路径 8,999/8,999、49.99 Hz、0 busy；agent 0 成功（5 次预算失败 + 15×429 + 20×503）；无 OOM | **PARTIAL（吞吐/热仍不满足；agent 仍 FAIL）** | ../../../.sisyphus/evidence/npu-20261123/full-load-20261126/ |
| T14 | 新构建直接替换二进制（不迁移数据） | 启动 fail-closed：storage ledger 需显式离线迁移；install-binary.sh 自动回滚成功，服务恢复 active | FAIL → 需运维步骤（见 UPGRADE.md） | ../../../.sisyphus/evidence/npu-20261123/full-load-20261126/migration.json |
| T15 | 同一全功能场景 + `max_tokens=512`（2026-11-26，满负载） | 5 min：795.8 MiB used / 177.9 available / 88.1 °C / load 12.76；camera 19.11 fps；NPU 423.69 ms → 2.36 fps；4×ONNX 542.9 loops·s⁻¹；gateway 21,404 请求 0 错误；agent 5×4 并发中 5 次成功（2.31~4.16 s）+ 15×429 | PARTIAL（预算可修，热/内存仍临界） | ../../../.sisyphus/evidence/npu-20261123/full-load-20261126b/ |
| T16 | agent 准入与预算旋钮（同宿主改配置对照） | `max_concurrent_runs=2`、`FSQ_RESOURCE_PROFILE=full` 均仍 1 成功 + 3×429 `runtime_tasks: 1/1`；`context_window=8192` 仍报 `window=4096`（embedded 上限钳制）；只有 `max_tokens` 生效 | **FAIL（设计/部署缺陷）**：API 报告 2 并发、实际准入固定 `AdmissionBudget::new(1,0)` | ../../../.sisyphus/evidence/npu-20261123/full-load-20261126b/probe-*.json |
| T17 | Microduck agent 控制路径（租约 + 观测门控） | 60 s（指标修正后）：2,857/2,942 接受、47.61 Hz、59 租约、首次拒绝 0.986 s、发送时观测年龄中位 3.2 ms；180 s：8,589/8,824 接受、47.72 Hz、177 租约 | PARTIAL（可用但每秒丢 1 次；无 renew 方法） | ../../../.sisyphus/evidence/npu-20261123/full-load-20261126b/agent-path-*.json |
| T18 | 板上三种拒绝的区分（诊断 profile、无 model socket） | `hello` → 503 `unavailable`（诊断模式仅接受 microduck health）；`microduck health` → 200 入 run 后 `state=failed`（旧板 fixed_input 2164）；并发 → 429 `runtime_tasks: 1/1` | PASS（判读口径成立） | ../../../.sisyphus/evidence/npu-20261123/full-load-20261126b/probe-hello.json |
| T19 | 重启预算上限（运维约束） | 2 次/15 分钟、4 次/小时；本次第 4 次申请被拒 `restart budget exhausted`，旧宿主已停 → 网关 502，需用旧二进制恢复 | PASS（限流生效）/ 操作风险已记录 | ../../../.sisyphus/evidence/npu-20261123/full-load-20261126b/ANALYSIS.md（第 6 节） |
| T20 | 512 下连续 30 次同线程 run（ack 语义） | 不 ack：20 × 200 + 10 × 429 `runtime_tasks: 1/1`（1.91 s）；每次 ack：**30 × 200、0 × 429**（2.26 s）；无预算失败 | PASS（512 可持续；单槽位需 ack 才释放） | ../../../.sisyphus/evidence/npu-20261123/full-load-20261126b/probe-sustained-512*.json |

## 4. 10 分钟混合压测细节

| 指标 | 结果 |
|---|---:|
| 运动命令 | 11,991 |
| accepted | 11,966 |
| busy | 25 |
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

busy 是 robotd JSON-RPC -32603，不是策略拒绝，也不是 50 Hz miss；不能把它算成策略失败。

## 5. 当前缺陷

| ID | 严重度 | 问题 | 状态 |
|---|---|---|---|
| D1 | 高 | planning 完成但 Assistant 空 | open |
| D12 | 高 | multimodal 413 / 2,742 / 3,733 | open |
| D15 | 高 | 并发 storage reservation capacity full | open |
| D16 | 中 | 相机 + agent + 运动并发时 robotd busy 25/11,991 | open |
| D17 | 中 | 50 Hz 切换一次 tick skip（min 49.811） | open |
| D18 | 中 | 相机并发 19.39 -> 11.66 fps（-40%） | open |
| D19 | 中 | 真实相机图不能进 agent | open |

已关闭：相机黑图（曝光）、policy one-shot（re-enable）、重启不可达、health 空（仅 planning 路径）。max_tokens=512 尝试无效，已回滚，不关闭 D12。

## 6. 复现入口

板端脚本是临时 harness，位于板子的 /tmp/full-stack-20261122/，不是镜像内正式测试；本节记录命令语义，不把临时路径当成已交付产品。

    ssh radxa@192.168.137.116
    sudo python3 /tmp/full-stack-20261122/stress_soak.py 600
    sudo python3 /tmp/full-stack-20261122/camera_stress.py 600
    sudo env FSQ_GATEWAY_TOKEN=<token> python3 /tmp/full-stack-20261122/agent_health_loop.py 600 10
    sudo python3 /tmp/full-stack-20261122/policy_cycle.py 5
    sudo env FSQ_GATEWAY_TOKEN=<token> python3 /tmp/full-stack-20261122/agent_concurrency8.py
    sudo python3 /tmp/full-stack-20261122/camera_capture.py
    python3 /tmp/full-stack-20261122/camera_png.py

复现后必须恢复：

- 停止测试进程；
- 恢复 fake provider 或真实 provider；
- 检查 /etc/fsq-claw/config.toml 没有残留 max_tokens；
- 确认 systemctl is-active robotd claw-host claw-gateway；
- 检查 robot.health 的 missed。

## 7. 当前边界

- FakeIo，不是真实电机/IMU/电池/急停；
- 相机是真实 V4L2，但无目标检测模型；
- 云端是本地 cloud_sim/fake provider，不是真实 LLM/公网；
- 10 分钟不是 8/24 h；
- 没有网络丢包/断网；
- 没有 pickup/pet 真实事件。

## 8. 镜像

- 0a0c 基线未内置 IMX219 overlay；当前板是手工 enable；
- camera 候选 fsq-test-1gb-camera.img.xz 已静态核对，但未烧录/启动；
- **不能把当前板的手工 overlay PASS 算作候选镜像 PASS**；
- agent storage/context/413 不是靠重打镜像解决；先修 runtime；
- 下一版镜像只烘焙 A 类（overlay、修复后二进制、稳定配置、systemd）；曝光、六 policy、ledger 运行态走 SSH；storage/context/413 先修代码；
- 详细判断：[../image/IMAGE-FIX-PLAN.md](../image/IMAGE-FIX-PLAN.md) 第 6 节。

## 9. 证据与链接

- ../TEST-REPORT.md（当前总报告）
- ../../../.sisyphus/evidence/full-stack-20261122/TEST-REPORT.md（证据侧总文件）
- ../../../.sisyphus/evidence/full-stack-20261122/raw/（原始 JSON）
- ../../../.sisyphus/evidence/full-stack-20261122/camera/（真实相机图）

历史报告已归档在 .sisyphus/evidence/full-stack-20261122/archive/，不作为当前事实源。
