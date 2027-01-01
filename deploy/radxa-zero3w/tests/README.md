# tests —— 板卡专属测试

> 当前资产清单、入口与历史归档边界见 [ASSET-INDEX.md](ASSET-INDEX.md)；能力状态与未完成项见 [CAPABILITY-MATRIX.md](CAPABILITY-MATRIX.md)；2026-11 的旧矩阵/记录已移到 [history/](history/)，不再作为当前结论。

本目录只放**这块板子的**测试；通用 crate 测试仍留在仓库原有位置。默认交付镜像不烘焙本目录资产：测试脚本在 SSH 会话中从仓库注入，避免把一次性调试面固化进镜像。测试分三层，不能互相冒充：

| 层 | 命令/文件 | 证明什么 | 不能证明什么 |
|---|---|---|---|
| 静态 | [../image/verify.sh](../image/verify.sh) | 渲染文件、权限、包内容、systemd、firstboot 文本 | 镜像能启动 |
| 镜像静态安全面 | [../image/verify-security.sh](../image/verify-security.sh) | 只读挂载 p3：TLS 证书/OTA 框架/服务 enabled/camera overlay/NPU overlay 与 rknpu2 一致性/capability 音频 user wants/CUPS/Samba/fwupd 服务 wants/default target/boot-permit drop-in/data 空布局 | 镜像能启动、TLS/OTA 运行行为、NPU probe、音频输出、CUPS/Samba/fwupd 运行时 |
| 能力型 profile 边界 | [../image/CAPABILITY-PROFILE.md](../image/CAPABILITY-PROFILE.md) | 非桌面能力清单、`CAPABILITY_ENABLED` 语义、NPU 资源边界和 HIL 未完成项 | 实机能力验收 |
| 模型/模拟 | [test_network_render.py](test_network_render.py)、[test-network-contract.sh](test-network-contract.sh) | 模板生成、优先级、autoconnect-retries=0、特殊 SSID、重复 SSID 拒绝、XML | 无线网卡、DHCP、Avahi 真机行为 |
| 工具链 | image/install-tools.sh、tools.list | gdb/strace/tcpdump/iperf3/sqlite3 等可执行、无编译器进入镜像 | 工具在真实内核上全部可用 |
| Microduck FakeIo | [test_fake_socket.py](../../../integrations/microduck/tests/test_fake_socket.py)、[test_api47_seeded.py](../../../integrations/microduck/tests/test_api47_seeded.py)（构建时复制到板端 `/opt/fsq-claw/tests/`；本批板端 `test_fake_socket.py` 另有版本漂移，详见 TEST-REPORT §20.9；新镜像 baked 副本已与仓库哈希一致（`71d201ec…`）） | robotd fake socket 契约/API 47 种子行为 | 真实舵机、HIL、真实总线 |
| CPU ONNX | [test_onnx_models.py](test_onnx_models.py) | 真实 libonnxruntime、pickup/pet 模型加载、50x63 输入、fixture 数值和环缓冲交互 | 摄像头、YOLO/RKNN、NPU、真实机器人视觉 |
| 摄像头前置 | [camera-preflight.sh](camera-preflight.sh) | V4L2 设备、格式、30 帧抓取、GStreamer 30 buffer（UVC 或 MIPI CSI） | 高帧率/画质、ONNX 图像推理、NPU |
| 依赖预检 | [preflight-dependencies.sh](preflight-dependencies.sh) | 二进制库、tools.list 全包、CA、用户/组、配置权限、Claw/Microduck unit、服务状态、ONNX runtime/模型 | 真实 provider 调用、真实硬件、NPU |
| 镜像 rootfs | [image/run-all.sh](image/run-all.sh) | 只读挂载 p3 + chroot：镜像内 manifest、deploy verify、CLI、ONNX/FakeIo/API47、dependency preflight、gateway E2E、health、fsck | 内核启动、U-Boot、真实相机/无线/NPU/HIL |
| QEMU 全系统 rootfs | [qemu/README.md](qemu/README.md)、[qemu/boot-image-qemu.sh](qemu/boot-image-qemu.sh)、[qemu/boot-pci-9p.sh](qemu/boot-pci-9p.sh)、[qemu/boot-guest-suite.sh](qemu/boot-guest-suite.sh)、[qemu/guest-suite.sh](qemu/guest-suite.sh) | test-only mainline 6.1.84 kernel（`CONFIG_IPV6=y`）+ qcow2 overlay 启动真实 rootfs 到 systemd/`ttyAMA0` login；PCI virtio-blk + 9P mount/file read；可选 `--network`/`ip=dhcp`；`init=/bin/sh` guest 运行时套件（manifest/deploy/CLI/config/camera/unit/robotd+claw+gateway HTTP/health/first-boot，以及 testparm/smbd 445/nmbd 137-138/cupsd/sshd 22 手工 smoke、service-user uid/gid probe） | 厂商内核、U-Boot、板端首启、NPU/相机/音频/无线运行时、HIL；QEMU 内 systemd 的 nmbd/smbd 激活仍只作边界观察（`claw-gateway` 在 IPv6 内核下已到 Started） |
| 真机 | [real-board-network.sh](real-board-network.sh) | 当前网络的 NM/Avahi/SSH DNS-SD 快照 | 所有手机关闭/开启场景 |
| 全功能并发/agent 准入压测 harness | [full-load/README.md](full-load/README.md) | 5 min 八 worker 并发、Microduck 两条路径、预算/准入探针 | 只测量，不启停服务 |
| 隔离运行/重启 | [board-isolated-runtime.sh](board-isolated-runtime.sh) | 独立 host+gateway 的提交/ACK、kill -9、restart permit 与重启 health | 不能证明 live 8080 或镜像首启 |
| 隔离安装失败注入 | [board-isolated-install.sh](board-isolated-install.sh) | 正常安装、损坏/缺文件 bundle fail-closed、安装根不变 | 不能证明在线替换 `/opt` |
| 运行时恢复探针 | [board-runtime-recovery.sh](board-runtime-recovery.sh) | `/v1/runtime` 的 ok/storage_recovery/401/无 token 四态与 health 退出码 | 不能替代实际损坏库的恢复演练 |
| 隔离 HTTP 矩阵 | [board-isolated-http.sh](board-isolated-http.sh)、[http-api-matrix.py](http-api-matrix.py) | auth/routing/start/replay/ack/SSE/413/429/409/preview 的隔离实例断言 | 不覆盖 waiting_confirmation 成功路径；idempotency_conflict 在 diagnostic profile 为 SKIP |

## 宿主侧

在 WSL 仓库根执行：

```bash
# 需要 root + qemu-aarch64-static + candidate bundle；默认使用当前 artifact 路径
bash deploy/radxa-zero3w/tests/host/run-all.sh
# 或逐个复跑
bash deploy/radxa-zero3w/tests/host/claw-gateway-e2e.sh
bash deploy/radxa-zero3w/tests/host/claw-freshstart-e2e.sh
bash deploy/radxa-zero3w/tests/host/restart-simulation.sh
# Windows 主机：热点客户端丢失时循环热点（仅 clients=0 才动作）
powershell.exe -NoProfile -ExecutionPolicy Bypass -File deploy/radxa-zero3w/tests/host/recover-mobile-hotspot.ps1
bash deploy/radxa-zero3w/image/verify-security.sh --image <raw.img> --out <log>
python3 -m unittest discover -s deploy/radxa-zero3w/tests -p 'test_network_render.py' -v
bash deploy/radxa-zero3w/tests/test-network-contract.sh
# 跨层合同（需要 qemu-aarch64-static + candidate bundle；路径按环境替换）
CLAW_XTASK_BIN=target/release/xtask DEPLOY_BUNDLE_TEST_QEMU=/usr/bin/qemu-aarch64-static bash scripts/deploy/test-deploy-bundle.sh
CLAW_PROBE_BIN=<qemu-claw-wrapper> CLAW_BIN=<qemu-claw-wrapper> bash scripts/deploy/test-health-probe.sh
# 交叉验证（payload→stage→image→pack→文档）
python3 deploy/radxa-zero3w/tests/cross_validate.py --help
```

```bash
# QEMU 全系统 rootfs 启动（test-only kernel；不替代板端）
bash deploy/radxa-zero3w/tests/qemu/build-qemu-kernel.sh --workdir /home/radxa/radxa/qemu-kernel --out /home/radxa/radxa/qemu-kernel/out
bash deploy/radxa-zero3w/tests/qemu/boot-image-qemu.sh --image /home/radxa/radxa/work/fsq-camera-20261212-general-r2.img --kernel /home/radxa/radxa/qemu-kernel/out-ipv6/Image --out .sisyphus/evidence/deploy-22d01d5-20261211/round-20261212-general-r2/qemu-fullboot-net-ipv6 --timeout 240 --network
bash deploy/radxa-zero3w/tests/qemu/boot-pci-9p.sh --image /home/radxa/radxa/work/fsq-camera-20261212-general-r2.img --kernel /home/radxa/radxa/qemu-kernel/out-ipv6/Image --out .sisyphus/evidence/deploy-22d01d5-20261211/round-20261212-general-r2/qemu-fullboot --hostshare /home/radxa/radxa/qemu-kernel/out-ipv6
bash deploy/radxa-zero3w/tests/qemu/boot-guest-suite.sh --image /home/radxa/radxa/work/fsq-camera-20261212-general-r2.img --kernel /home/radxa/radxa/qemu-kernel/out-ipv6/Image --out .sisyphus/evidence/deploy-22d01d5-20261211/round-20261212-general-r2/qemu-guest-ipv6 --timeout 180
```

Windows 若没有可直接运行的 `python3`，用 WSL 的 `python3`；不要用 Windows `bash.exe` 冒充 WSL Bash。

## 镜像 rootfs 内测试（无需板卡）

```bash
IMAGE=/home/radxa/radxa/work/fsq-camera-20261211-camera.img \
  bash deploy/radxa-zero3w/tests/image/run-all.sh
```

需要 root + WSL binfmt；只读挂载，状态写 tmpfs。证据写到 `round-20261211-image/image-rootfs/`；2026-12-12 通用候选写到 `round-20261212-general-r2/image-rootfs/`。`IMAGE_ROOTFS_RUN_ALL_PASS` 表示 静态启动链/manifest/verify/CLI/ONNX/FakeIo/API47/preflight/E2E/health 必需点与 fsck 均符合预期；health 整体 RC=2 是首启无 ledger/audit 的预期语义。详见 [image/README.md](image/README.md)。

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

camera-preflight 在没有 `/dev/video*` 时以退出码 2 输出 `NO_CAMERA`；这表示“没有枚举到设备”，不是通过（可能是未接、线/口/供电问题，或 CSI 路径未启用）。设备出现后再运行；它会抓 30 帧并跑 30 个 GStreamer buffer。当前 2026-12-11 镜像 baked 的旧脚本在无 USB 总线的 chroot 中会因 `lsusb` 返回 1 提前退出；仓库源已修为 `lsusb || true`（无相机时稳定退出 2），需下一次镜像构建固化。

## 历史记录

2026-11-21—2026-11-23 的镜像、相机、SIL 与早期实机记录已归档到 [history/README-2026-11-21-23.md](history/README-2026-11-21-23.md)；2026-11-23—26 的矩阵见 [history/TEST-MATRIX-2026-11-23-26.md](history/TEST-MATRIX-2026-11-23-26.md)，2026-11-29 参数矩阵见 [history/PARAMETER-MATRIX-2026-11-29.md](history/PARAMETER-MATRIX-2026-11-29.md)。当前测试资产索引见 [ASSET-INDEX.md](ASSET-INDEX.md)。


## 2026-12-11 晚间补充

- 宿主回归：`scripts/deploy/test-health-probe.sh` 95 通过 / 0 失败（用 qemu-aarch64-static + candidate `bin/claw` 作为 `CLAW_PROBE_BIN`/`CLAW_BIN`）；`test-deploy-bundle.sh` 6/6（当前 xtask + qemu）；`test_network_render.py` 7/7；`test-network-contract.sh` PASS。
- 镜像静态：`../image/verify.sh` PASS；`../image/verify-security.sh` PASS（`VERIFY_SECURITY_PASS`；`FILE-COUNT=29`、MANIFEST 30 行、无 TLS/OTA、memory 空、restart-budget 未生成）；fixed artifact 的 verify-security 已包含 Samba activation drop-in 校验（`SAMBA_ACTIVATION_SMBD_SERVICE=dropin`/`SAMBA_ACTIVATION_NMBD_SERVICE=dropin`）；旧 artifact 的该 PASS 仅作历史。
- 宿主 E2E：`host/run-all.sh` 的 gateway/首启/restart 三段 PASS；交叉验证含 canonical 脚本存在性与静态 verdict 检查；镜像 rootfs 套件 **IMAGE_ROOTFS_RUN_ALL_PASS**、交叉验证 **183/0/1 WARN**。
- QEMU guest 运行时（2026-12-12，IPv6 内核复跑）：`QEMU_GUEST_SUITE_PASS`（`GUEST_SUITE_RC=0`）——真实 rootfs + `CONFIG_IPV6=y` test-only kernel 下 manifest/deploy/CLI 12/12、baked config、camera RC=2、unit 静态、robotd+claw+gateway 401/200/404、`HEALTH_PASS=5`、首启 status/permit fail-closed；service-user probe `CLAW_USER_SOCKET=1`；手工 smoke 中 `testparm` RC=0、`smbd` 监听 445、`nmbd` 监听 UDP 137/138、`cupsd` 启动、`sshd` 监听 22，镜像无 `smbclient`（informational）。历史旧 artifact 的 `qemu-fullboot-net-ipv6` 中 `claw-gateway` 已到 `Started`，但 `nmbd` 停在 `Starting`、`smbd` 未启动；fixed artifact 的 `samba-fixed-artifact/qemu-samba-state-serial.log` 已实测 `Type=simple`、`ActiveState=active`（nmbd/smbd），该旧残留不再是当前交付镜像状态。全系统 boot 仍不证明 vendor kernel/U-Boot/首启/NPU/相机/音频/无线/HIL。证据 `round-20261212-general-r2/qemu-guest-ipv6/`、`qemu-fullboot-net-ipv6/`、`qemu-simulation-summary.md`。
- 镜像 r2：`IMAGE` 内 config 改到 `/var/lib/claw-agent/.config/claw/config.toml`（995:render、0600；新增 `CONFIG_STAT` 断言）并由 `claw` 真实加载；camera 修复固化 p3；r2 套件 `CAMERA_IMAGE_RC=2`/`CONFIG_BAKED=yes`/`CONFIG_IMAGE_LOADED=yes`，交叉验证 **183/0/1 WARN**，证据 `round-20261211-image-r2/`；镜像仍未烧录/启动。
- 板端 live（22d01d5）：health **7/7**、gateway 401/200/404、camera 30 帧/19.39 fps、网络 PASS、参数矩阵 30/30 ACK + 8/8、非 live 备份恢复 PASS；5 分钟混合负载 315.13 s（相机 5,809 帧、gateway 41,132/0、4×ONNX 0 错误、峰值 85°C/483.9 MiB），负载后 health 仍 7/7；证据同 `round-20261211-image-r2/`。 直接新开 SSH 会话复跑 r3：deploy/manifest、health 7/7、HTTP、TLS、camera、network、矩阵 5/5、agent 1×200+3×429；60 s full-load 66.27 s、1,157 帧、gateway 11,409/0、4×ONNX 0 错误、峰值 83.9°C/462.9 MiB。
- 板端：camera-preflight PASS（30 帧/19.39 fps/363,686,400 B）；5 分钟 health-only 压测因 SSH reset/板卡不可达 **BLOCKED**，不能用历史 §20 结果替代。详见 [../TEST-REPORT.md §21](../TEST-REPORT.md)、[ASSET-INDEX.md](ASSET-INDEX.md)。


## 2026-12-12 凌晨补充（22d01d5 既有 SD，非 r2 首启）

- 隔离运行/重启：[board-isolated-runtime.sh](board-isolated-runtime.sh) → `ISO_RUNTIME_PASS`；证据 `round-20261211-image-r2/board-iso-runtime-test.log`。
- 安装失败注入：[board-isolated-install.sh](board-isolated-install.sh) → `ISOLATED_INSTALL_PASS`（损坏/缺文件均 RC=1、安装根 hash 不变）；证据 `board-isolated-install.log`。
- HTTP 矩阵：[board-isolated-http.sh](board-isolated-http.sh) + [http-api-matrix.py](http-api-matrix.py) → `HTTP_MATRIX_PASS`（34 PASS / 1 SKIP：diagnostic profile 下 idempotency_conflict 不可达）；证据 `board-http-matrix.log`。
- 磁盘满：8 MiB tmpfs 填满后 host `SERVE_RC=1`、`OUTSIDE_LOG_SIZE=251`，stderr 显式 `No space left on device`；满盘内 `serve.log` 为空是 ENOSPC 重定向预期，不是静默失败（`round-20261211-image-r2/board-diskfull.log`）。
- 存储/审计故障：有 backup/WAL 的 DB 损坏自动恢复 PASS（`board-corrupt-db-run.log`）；无 backup/WAL 时 runtime 暴露 `storage_recovery`，旧 health 7/7 是历史盲区（`board-corrupt-db-run-nobackup.log`）；新增 `runtime_recovery` 探针覆盖该状态（`board-runtime-recovery.log`、`board-health-8probe.log`，TEST-REPORT §21.16.6）；audit 日志目录只读时 host 初始化 fail-closed（`board-audit-readonly.log`）。
- SSH/热点：主机 Mobile Hotspot 的 Wi-Fi Direct 客户端关联丢失（WLAN-AutoConfig Id=11004），板子未重启；热点循环后 ping/SSH 恢复。恢复脚本 [host/recover-mobile-hotspot.ps1](host/recover-mobile-hotspot.ps1)；证据 `board-hotspot-recovery.log`。

## 2026-12-12 general-r2 source-fixed artifact（host-only）

- 身份：stage `candidate-20261212-general-r2-samba-src-test`（`9c15e118`/dirty=38），raw `fsq-camera-20261212-general-r2.img`（8,074,662,912 B，`f2ca1519…`），final xz `fsq-test-1gb-camera-20261212-general-r2.img.xz`（1,625,129,784 B，`37dcbb1f…`）。
- 验证：`BUILD_RC=0`、`VERIFY_RC=0`、`APPLY_RC=0`、`VERIFY_SECURITY_PASS`（含 `SAMBA_ACTIVATION_SMBD_SERVICE=dropin`/`SAMBA_ACTIVATION_NMBD_SERVICE=dropin`）、`IMAGE_ROOTFS_RUN_ALL_PASS`、QEMU fullboot 判定 PASS（`BOOT_MARKER=1`/`PANIC_MARKER=0`）、QEMU Samba state probe `Type=simple`/`ActiveState=active`（nmbd/smbd）、`cross_validate.py` 184 PASS / 0 FAIL / 0 WARN、final audit 30 PASS / 0 FAIL、`xz -t` RC=0、`check-image.py` SHA256 OK。
- 证据：`round-20261212-general-r2/samba-fixed-artifact/`（README 与 23 个文件）。
- 边界：未烧录/未首启；NPU/音频/CUPS/Samba 板端共享/fwupd/相机/Wi-Fi/BT/HIL 未跑，整体 BLOCKED/未烧录，不能标 VERIFIED。后续 2026-12-13 板端补测仅覆盖 Samba 认证共享/音频持久化/BT hci0 的板端可逆验证，不改变 fixed artifact 首启/HIL 结论。
- 2026-12-13 板端已上电但仍是旧 `22d01d5` 镜像（`FILE-COUNT=30`，无 Samba drop-in）；只读基线（preflight PASS、health 5 PASS/2 UNAVAILABLE/1 THRESHOLD【当时 data-root 误用，非有效运行时结论】、camera 5 帧 PASS、NPU 服务 active、CUPS 配置 OK、Samba testparm OK）及 Samba/CUPS 瞬态 systemd 探测（smbd/nmbd Type=simple、active，445 端口开放；CUPS Type=simple、active，631 端口开放；均已停止并清理）见 `round-20261212-general-r2/board-online-20261213/README.md`；该基线不是 fixed artifact 首启，fixed 首启仍需刷 final xz。
- 2026-12-13 随后在旧板原地安装 fixed stage `.deb` 并重启（先备份 `/opt/fsq-claw`、`/etc/systemd`、`/boot` overlays、`/etc/samba`+`/etc/cups`）：`DPKG_RC=0`、`smbd`/`nmbd`/`cups`/`rknpu2` active、445/139/137/138/631 监听、camera 5 帧 PASS、health 8/8 PASS（`--data-root /var/lib/claw-agent-v5/runtime`）；证据 `round-20261212-general-r2/board-fixed-install-20261213/`（13 个文件）。仍不是 fresh fixed-image 首启。
- 2026-12-13 板端服务补测（可逆配置，均先备份）：Samba `smbpasswd -a -s radxa` + `[homes] read only=no`（`systemctl restart smbd` 后 Windows `net use`/写/读 PASS，两次重启后仍 PASS）；音频 `pw-cli set-param ... save:true` 持久化 + 用户服务 `fsq-hdmi-profile.service` + `loginctl enable-linger radxa`（第二次重启后 HDMI sink 存在；可听输出未验证）；BT `rfkill unblock bluetooth` + `rsetup-hciattach@ttyS1` 重建（hci0 UP RUNNING、AIC8820、`bluetoothctl scan on` 发现设备；pairing 未测），并启用 `fsq-bt-init.service` 供重启恢复。证据 `round-20261212-general-r2/board-service-probes-20261213/`（29 个文件）；板端 boot_id `303bb08d...`/`fd941d35...`；第二次重启后 health 8/8 PASS（`--data-root /var/lib/claw-agent-v5/runtime`，`CLAW_PROBE_BIN=/opt/fsq-claw/bin/claw`）。仍不是 fresh fixed-image 首启。
