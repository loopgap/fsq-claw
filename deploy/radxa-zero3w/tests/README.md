# tests —— 板卡专属测试

本目录只放**这块板子的**测试；通用 crate 测试仍留在仓库原有位置。测试分三层，不能互相冒充：

| 层 | 命令/文件 | 证明什么 | 不能证明什么 |
|---|---|---|---|
| 静态 | [../image/verify.sh](../image/verify.sh) | 渲染文件、权限、包内容、systemd、firstboot 文本 | 镜像能启动 |
| 模型/模拟 | [test_network_render.py](test_network_render.py)、[test-network-contract.sh](test-network-contract.sh) | 模板生成、优先级、autoconnect-retries=0、特殊 SSID、重复 SSID 拒绝、XML | 无线网卡、DHCP、Avahi 真机行为 |
| 工具链 | image/install-tools.sh、tools.list | gdb/strace/tcpdump/iperf3/sqlite3 等可执行、无编译器进入镜像 | 工具在真实内核上全部可用 |
| Microduck FakeIo | [test_fake_socket.py](../../../integrations/microduck/test_fake_socket.py)、[test_api47_seeded.py](../../../integrations/microduck/test_api47_seeded.py)（构建时复制到板端 `/opt/fsq-claw/tests/`；本批板端 `test_fake_socket.py` 另有版本漂移，详见 TEST-REPORT §20.9） | robotd fake socket 契约/API 47 种子行为 | 真实舵机、HIL、真实总线 |
| CPU ONNX | [test_onnx_models.py](test_onnx_models.py) | 真实 libonnxruntime、pickup/pet 模型加载、50x63 输入、fixture 数值和环缓冲交互 | 摄像头、YOLO/RKNN、NPU、真实机器人视觉 |
| 摄像头前置 | [camera-preflight.sh](camera-preflight.sh) | V4L2 设备、格式、30 帧抓取、GStreamer 30 buffer（UVC 或 MIPI CSI） | 高帧率/画质、ONNX 图像推理、NPU |
| 依赖预检 | [preflight-dependencies.sh](preflight-dependencies.sh) | 二进制库、tools.list 全包、CA、用户/组、配置权限、Claw/Microduck unit、服务状态、ONNX runtime/模型 | 真实 provider 调用、真实硬件、NPU |
| 真机 | [real-board-network.sh](real-board-network.sh) | 当前网络的 NM/Avahi/SSH DNS-SD 快照 | 所有手机关闭/开启场景 |
| 实机 SIL/压测 | [TEST-MATRIX.md](TEST-MATRIX.md) | 50 Hz、六 policy、相机、云端、agent、并发、恢复 | HIL、真实 LLM/公网、8/24 h |
| 全功能并发/agent 准入压测 harness | [full-load/README.md](full-load/README.md) | 5 min 八 worker 并发、Microduck 两条路径、预算/准入探针 | 只测量，不启停服务 |

## 宿主侧

在 WSL 仓库根执行：

```bash
python3 -m unittest discover -s deploy/radxa-zero3w/tests -p 'test_network_render.py' -v
bash deploy/radxa-zero3w/tests/test-network-contract.sh
```

Windows 若没有可直接运行的 `python3`，用 WSL 的 `python3`；不要用 Windows `bash.exe` 冒充 WSL Bash。

## 真机采集

把脚本复制到板子后执行，或通过 SSH 执行。它只读，不重启 NetworkManager，不打印 PSK：

```sh
scp deploy/radxa-zero3w/tests/real-board-network.sh radxa@fsq-test.local:/tmp/
ssh radxa@fsq-test.local 'sh /tmp/real-board-network.sh' | tee evidence-network.txt
```

如果 `.local` 在客户端解析失败，先按 [FLASHING.md](../FLASHING.md) 的恢复入口用实际 DHCP IP 连接，再在板子上执行；不要因此判定 SSH 服务坏了。

镜像已经把测试放在板端，也可以直接运行：

```sh
sh /opt/fsq-claw/tests/preflight-dependencies.sh
python3 -B /opt/fsq-claw/tests/test_fake_socket.py /opt/fsq-claw/bin/robotd
python3 -B /opt/fsq-claw/tests/test_api47_seeded.py /opt/fsq-claw/bin/robotd
python3 -B /opt/fsq-claw/tests/test_onnx_models.py
sh /opt/fsq-claw/tests/real-board-network.sh
sh /opt/fsq-claw/tests/camera-preflight.sh
```

camera-preflight 在没有 `/dev/video*` 时以退出码 2 输出 `NO_CAMERA`；这表示“没有枚举到设备”，不是通过（可能是未接、线/口/供电问题，或 CSI 路径未启用）。设备出现后再运行；它会抓 30 帧并跑 30 个 GStreamer buffer。

## 2026-11-21—2026-11-23 历史状态

本节与下方 SIL 记录保留原构建、配置及日期身份，不表示后续提交通过。当前工作区状态见[主线任务看板](../../../docs/specs/2026-12-04-mainline-task-board.md)。

- 2026-11-21 21:50 最终镜像 `0a0c253c...` 已烧录并启动：首次启动、二次启动、Wi-Fi、mDNS、SSH、CPU ONNX、GStreamer 合成 1080p、gateway（带 token）200、两次 restart 后 reboot、hciattach 二次启动均 PASS；`systemctl --failed` 为空，音频栈未见。
- 23:18 warm reboot 后 Wi-Fi、overlay、IMX219、ssh、NetworkManager、avahi、claw-host/gateway、robotd、rkaiq_3A、hciattach 全部恢复；failed 为空；gateway 200；camera-preflight 再次 PASS。
- 22:26–23:04 板端 Wi-Fi 失联，但 `uptime` 证明板子未断电/未重启；日志是 AP 停止 beacon，23:04 同一 BSSID 自动重连。详见 TEST-REPORT 13.9。
- 摄像头：Radxa Zero 3W 8M 219（IMX219）通过 `radxa-zero3-radxa-camera-8m.dtbo` 启用；`imx219 2-0010`、`rkisp_mainpath`、`rkaiq_3A` 正常，`/dev/video0` 可采。`camera-preflight.sh` PASS（30 帧 + 30 个 GStreamer buffer）。
- 实测 640×480、1280×720、1920×1080、3280×2464 均可抓取，约 19.35–19.46 fps；GStreamer 1920×1080@30 因 sensor/ISP 上限约 21 fps 而 `not-negotiated`，改用 20/1 可过。
- 5 分钟 1080p20 soak：6000 帧、312 s、19.23 fps，max used 226 MiB，max 67°C，无 OOM；摄像头 + 4 CPU：2400 帧、124 s、19.35 fps，83.9°C，无 failed。
- 真实相机帧 CPU YOLOv8n **PASS**：SSH 传输模型/runner，`onnxruntime 1.32.0`，输入 [1,3,640,640]，输出 [1,84,8400]，891.9 ms/帧；暗画面 top confidence 仅 0.0677，`detections>=0.25=0`。这是 CPU，不是 NPU；模型只在 `/tmp`，未写入镜像。
- 上述 PASS 是**当前板手工启用 overlay** 的结果；0a0c 镜像本身未内置 `radxa-zero3-radxa-camera-8m.dtbo`。已生成 `fsq-test-1gb-camera.img.xz`，静态核对 overlay 行/dtbo/工具均存在，但**尚未烧录/启动**；不能把当前板的 PASS 转记为候选镜像的 PASS。
- NPU：默认 0a0c 为 disabled、无 `/dev/rknpu`；NPU test image 已通过 driver v0.9.8 + rknn_server 2.3.0 + rknnlite 推理（20 次 198.62 ms），见 ../../../.sisyphus/evidence/npu-20261123/。`/dev/rknpu` 不存在不是失败，v0.9.8 走 DRM。
- YOLO `duck_detect`、RKNN/NPU、mediad：未装入或未验证；YOLO 可选模型 SKIP。
- `mmc1` 首次启动出现一次 `error -5`，随后 50 MHz 重新识别 58.2 GiB SDXC；二次启动未再出现，未观察到 I/O 错误。
- Android/iPhone 客户端兼容性不能仅凭 NSD API 存在就标记通过。

## 2026-11-23 历史实机 SIL

当前完整矩阵、判定和复现入口见 [TEST-MATRIX.md](TEST-MATRIX.md)，总报告见 [../TEST-REPORT.md](../TEST-REPORT.md)，镜像修复判断见 [../image/IMAGE-FIX-PLAN.md](../image/IMAGE-FIX-PLAN.md)。

- 10 min 混合：11,991 发送 / 11,966 accepted / 25 busy；50 Hz min 49.854，missed=0；
- 六 policy 5 轮：walk 800/798，one-shot 30/30；50 Hz min 49.811；
- 相机：5,650 帧 / 11.66 fps / 0 错误；640 图 agent 413，320 图 2,742 token；
- agent health：44/44 内容 + ACK；planning 空；8 并发 storage reservation failed；
- 当前板：服务 active，fake provider，无测试进程。

历史结论保留在本文件上半部分和 TEST-REPORT 的 13.x；不要把历史 PASS 当成 2026-11-23 的新通过。
