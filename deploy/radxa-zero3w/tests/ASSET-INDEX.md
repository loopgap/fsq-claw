# Radxa 测试资产索引（2026-12-12）

本文件只列**当前可执行/可复核**的测试资产；历史矩阵已移到 `history/`，不再作为当前结论引用。完整实机记录见 [../TEST-REPORT.md](../TEST-REPORT.md)，证据索引见 [`.sisyphus/evidence/deploy-22d01d5-20261211/README.md`](../../../.sisyphus/evidence/deploy-22d01d5-20261211/README.md)。

## 当前测试脚本

| 资产 | 用途 | 运行入口 |
|---|---|---|
| [preflight-dependencies.sh](preflight-dependencies.sh) | 二进制库、tools.list、CA、用户/组、unit、ONNX runtime/模型 | 板端 `sh /opt/fsq-claw/tests/preflight-dependencies.sh` |
| [camera-preflight.sh](camera-preflight.sh) | V4L2 格式、30 帧抓取、GStreamer buffer | 板端 `sh /opt/fsq-claw/tests/camera-preflight.sh`；无设备退出 2 `NO_CAMERA` |
| [real-board-network.sh](real-board-network.sh) | NetworkManager/Avahi/SSH DNS-SD 只读快照 | 板端 `sh /opt/fsq-claw/tests/real-board-network.sh` |
| [test_network_render.py](test_network_render.py) | 网络模板渲染与优先级 | 宿主/WSL `python3 -m unittest ...` |
| [test-network-contract.sh](test-network-contract.sh) | 网络契约与重复 SSID 拒绝 | 宿主/WSL `bash ...` |
| [test_onnx_models.py](test_onnx_models.py) | CPU ONNX 模型加载、输入/输出/fixture | 板端 `python3 -B /opt/fsq-claw/tests/test_onnx_models.py` |
| [full-load/full_load.py](full-load/full_load.py) | 5 min 八 worker 并发、camera/ONNX/gateway/microduck/agent 采样 | `full_load.py run --duration 300 ...` |
| [full-load/agent_probe.py](full-load/agent_probe.py) | agent HTTP run/ACK/准入探针 | `full-load/README.md` |
| [full-load/microduck_agent_probe.py](full-load/microduck_agent_probe.py) | Microduck agent socket 探针 | `full-load/README.md` |
| [full-load/install-binary.sh](full-load/install-binary.sh) | 二进制备份/替换/校验/自动回滚 harness | 安装前按 `full-load/README.md` 使用 |
| [param-matrix/board_matrix.py](param-matrix/board_matrix.py) | runtime、准入、ACK、storage/WAL 参数矩阵 | `python3 board_matrix.py --seq-runs 30 --burst 3` |
| [cross_validate.py](cross_validate.py) | payload → stage → image → pack → 文档的哈希/计数交叉审计 | WSL `python3 .../cross_validate.py --repo-root ... --stage ... --final-xz ... --evidence ... --out ...` |
| [qemu/README.md](qemu/README.md)、[qemu/build-qemu-kernel.sh](qemu/build-qemu-kernel.sh)、[qemu/boot-image-qemu.sh](qemu/boot-image-qemu.sh)、[qemu/boot-pci-9p.sh](qemu/boot-pci-9p.sh)、[qemu/boot-guest-suite.sh](qemu/boot-guest-suite.sh)、[qemu/guest-suite.sh](qemu/guest-suite.sh) | test-only mainline 6.1.84 kernel 构建（`CONFIG_IPV6=y`）；真实 rootfs 的 QEMU 全系统启动（可选 `--network`/`ip=dhcp`）；PCI virtio-blk + 9P smoke；`init=/bin/sh` guest 运行时套件（manifest/deploy/CLI/config/camera/unit/robotd+claw+gateway HTTP/health/first-boot/service-user uid/gid probe/手工 smbd 445+nmbd 137-138+cupsd+sshd smoke） | WSL root 按 `qemu/README.md` 执行 |
| [CAPABILITY-MATRIX.md](CAPABILITY-MATRIX.md) | 能力覆盖、状态口径、未完成项 | 直接阅读 |
| [image/run-all.sh](image/run-all.sh) | 镜像 rootfs 内测试（chroot+qemu user；manifest/verify/CLI/ONNX/FakeIo/API47/preflight/E2E/health/fsck） | WSL root `bash deploy/radxa-zero3w/tests/image/run-all.sh` |
| [host/run-all.sh](host/run-all.sh) | 宿主全量回归批次（语法/py compile/network/deploy/health/E2E/镜像安全/交叉验证） | WSL root `bash deploy/radxa-zero3w/tests/host/run-all.sh` |
| [host/claw-gateway-e2e.sh](host/claw-gateway-e2e.sh)、[host/claw-freshstart-e2e.sh](host/claw-freshstart-e2e.sh)、[host/restart-simulation.sh](host/restart-simulation.sh) | 真实 claw+gateway、首启布局、restart permit fail-closed；可单独复跑 | 同上目录，`bash ...` |
| [../image/verify-security.sh](../image/verify-security.sh) | 只读挂载镜像检查 TLS/OTA/unit/camera/NPU/CUPS/Samba/fwupd 一致性/drop-in/data 状态 | `sudo bash ... --image <raw.img> --out <log>` |
| [../image/CAPABILITY-PROFILE.md](../image/CAPABILITY-PROFILE.md) | 通用能力型镜像的非桌面能力边界、NPU/音频/CUPS/Samba/fwupd 静态断言和未完成 HIL 清单 | 直接阅读 |

`test_fake_socket.py` 与 `test_api47_seeded.py` 的维护源在 [`integrations/microduck/`](../../../integrations/microduck/)；板端副本的版本漂移见 [../TEST-REPORT.md §20.9](../TEST-REPORT.md)。新镜像 p3 的 `test_fake_socket.py`/`test_api47_seeded.py`/`test_onnx_models.py` 已与仓库哈希一致（`71d201ec…`/`0434f55e…`/`1674b480…`），旧板副本 `2f3a…` 不再代表新镜像。

## 当前证据

- 证据根：[`.sisyphus/evidence/deploy-22d01d5-20261211/`](../../../.sisyphus/evidence/deploy-22d01d5-20261211/)，共 393 个文件（其中 2026-12-11 晚 `round-20261211-image/` 44 个；2026-12-12 凌晨 `round-20261211-image-r2/` 共 79 个；2026-12-12 13:15 新增 `round-20261212-capability/` 8 个；`round-20261212-general/` 20 个（r1 历史）；`round-20261212-general-r2/` 150 个（当前候选，含 host batch、cap0 回归、cross-validation.md、`cross-validation-general-r2-qemu.md`、`qemu-fullboot` 12 个、`qemu-fullboot-net-dhcp` 3 个、`qemu-fullboot-net-ipv6` 6 个、`qemu-guest` 7 个、`qemu-guest-ipv6` 8 个、`qemu-fullboot-samba-runtime` 4 个、`samba-source-rebuild` 6 个、`final-audit` 2 个、新增 `samba-fixed-artifact` 23 个（fixed raw 的 verify-security/image suite/QEMU fullboot/QEMU Samba state/cross-validation/final manifest/check-image/audit）、`board-online-20261213` 8 个（2026-12-13 旧镜像只读基线）、`board-fixed-install-20261213` 13 个（2026-12-13 fixed stage 包原地升级/重启 HIL）、`board-service-probes-20261213` 29 个（2026-12-13 Samba 认证共享/音频持久化/BT hci0 板端补测）和 `qemu-simulation-summary.md`））。
- 5 分钟压测摘要：`board-full-load-5min-summary.json`，sha256 `1b9149cab7b02c7a58094a68bf592544c720409029ad4d6ddaa128ac429b86b9`。
- 30 次串行 ACK：`board-matrix-30.json`，sha256 `3731ed1c…408f`；完整日志 `board-matrix-30.log`。
- 证据口径：只把同一次运行、同一构建、同一板端配置的结果放在一起；历史结果不得回填当前结论。

## 2026-12-11 晚新增宿主交叉验证（非板端）

- 全量宿主批次：`round-20261211-image/host-comprehensive-20261211.log`。shell 语法全部 OK、Python 编译 OK、network render 7/7、network contract PASS、deploy-bundle 6/6、health-probe **95/0**、image verify PASS、cross-validate **183/0/1 WARN**。
- 健康探针单独日志：`host-health-probe-20261211b.log`（95/0；使用 `CLAW_PROBE_BIN` + qemu 包装后复跑，旧 70/25 是缺 qemu 包装的环境失败，不写入结论）。
- Gateway 宿主 qemu：`host-gateway-http.log`（`/healthz`、`/v1/health` 无 token 401、带 token 404；`/v1/runtime` 无 token 401、无宿主 502；TLS 000）。
- Gateway → live claw E2E：`host-claw-gateway-e2e.log`（真实 `claw serve` + gateway；`/v1/runtime` 无/错 token 401、正确 token 200；health 端点 404）。
- 首次启动布局模拟：`host-claw-freshstart-e2e.log`（无预置 data root/restart record；首次 `claw serve` 创建 memory/control/restart-budget；runtime 200）。
- 重启许可 fail-closed：`host-restart-simulation.log`（首启登记；permit 后二启；无 permit 三启被拒绝并报 `restart permit has not been granted`）。
- 新镜像静态安全面：`image-static-security-surface.log`（无 TLS 证书、无 OTA 框架、服务 enabled、camera overlay、memory 目录为空且 restart-budget 未生成；baked fake/API47/ONNX 测试哈希与仓库一致）；负测 `image-static-security-negative.log`（错误期望值 RC=1、`VERIFY_SECURITY_FAIL`）。
- 身份漂移：artifact HEAD `34f0545`，当前 HEAD `f85e6d9`；后者仅改 CI 3 文件，交叉验证记 1 WARN。
- CLI 面：`host-cli-smoke-20261211.log`（14 个 claw 子命令 help + version，claw-gateway/robotd --help，全部 RC=0）。
- Microduck：`host-fake-socket.log`（fake socket integration passed）、`host-api47.log`（3 seeds passed）。
- CPU ONNX 宿主尝试：`host-onnx-smoke.log` **BLOCKED**（WSL 无 onnxruntime；板端历史 `board-test-onnx.log` PASS，不能把宿主缺失写成模型失败）。
- 交叉验证：`cross-validation.md` / `cross-validation.log`，**183 PASS / 0 FAIL / 1 WARN**。

## 历史归档

- [history/TEST-MATRIX-2026-11-23-26.md](history/TEST-MATRIX-2026-11-23-26.md)：2026-11-23—26 实机 SIL 矩阵。
- [history/PARAMETER-MATRIX-2026-11-29.md](history/PARAMETER-MATRIX-2026-11-29.md)：2026-11-29 参数矩阵。
- [history/README-2026-11-21-23.md](history/README-2026-11-21-23.md)：2026-11-21—23 镜像、相机与早期板端记录。

历史文件保留用于审计和复现，不作为当前版本的 PASS 证据。

## 资产规则

- `payload/` 只保留当前 `bundle/`、`board/` 和最近一份 `previous-*`；更旧的 payload 已移到 `.tmp/deploy-payload-archive-20261211-1445/`，不进入交付。
- `tests/` 不放入构建产物、二进制或旧 payload；历史内容只能进入 `history/` 并带日期。
- 任何新测试必须在这里登记用途、入口和证据路径；没有证据的测试不能写成 PASS。


## 2026-12-11 晚间补充资产

- 宿主回归日志：`round-20261211-image/host-network-render.log`（7/7）、`host-network-contract.log`（PASS）、`host-deploy-bundle.log`（6/6）、`host-health-probe.log`（95/95）。
- 镜像静态：`round-20261211-image/image-static-verify.log`（FILE-COUNT=29、MANIFEST 30 行、deploy verify PASS）、`image-verify.log`（staging PASS）。
- 板端：`round-20261211-image/board-camera-preflight.log`（PASS，30 帧/19.39 fps/363,686,400 B）；`board-full-load-attempt.log`（5 分钟尝试为 BLOCKED，SSH reset 后板卡不可达）。
- 本批部署工具修复与镜像边界见 [../TEST-REPORT.md §21](../TEST-REPORT.md)。

## 2026-12-11 镜像 rootfs 内测试（chroot + qemu user）

- 入口：[image/run-all.sh](image/run-all.sh)；说明：[image/README.md](image/README.md)。
- 证据：`round-20261211-image/image-rootfs/` 下 9 个文件：`run-all.log`、`image-rootfs-assets.log`、`image-rootfs-cli.log`、`image-rootfs-config.log`、`image-rootfs-e2e.log`、`image-rootfs-health.log`、`image-rootfs-health.log.health`、`image-rootfs-manifest.log`、`image-rootfs-fsck.log`。
- 结论：`IMAGE_ROOTFS_RUN_ALL_PASS`（含静态启动链 `BOOT_STATIC_RC=0`、fsck `FSCK_RC=0`）。health 的 storage/WAL/audit 为**首启空数据**语义（4/7 点 PASS，整体 RC=2）；camera raw 旧脚本在无 USB 总线 chroot 为 RC=1，仓库修复源验证 RC=2；网络采集需真实 NM/Avahi daemon，只能板端判；内核/U-Boot/实机首启仍不覆盖。

## 2026-12-11 r2 镜像修复迭代（当前）

- 产物：`D:/Radxa/final/fsq-test-1gb-camera-20261211-r2.img.xz`，1,624,217,196 B，sha256 `1205644517430926cf311ecaf0f03ccc21c60d3f6c8b47f94c50b197add1f205`；raw sha256 `114354c7…ca327`；`xz -t` PASS；旧 20261211 候选保留。
- 入口：[image/run-all.sh](image/run-all.sh)；r2 证据：`.sisyphus/evidence/deploy-22d01d5-20261211/round-20261211-image-r2/`。
- 关键结果：`IMAGE_ROOTFS_RUN_ALL_PASS`；`CAMERA_IMAGE_RC=2`（camera 修复已固化）；`CONFIG_BAKED=yes`/`CONFIG_IMAGE_LOADED=yes`/`CONFIG_LOADED=yes`（合法 XDG config `995:render 0600`）；E2E/health 在加载 config 下 PASS；`image-security/verify.log` `VERIFY_SECURITY_PASS`；交叉验证 **183 PASS / 0 FAIL / 1 WARN**。
- 板端 live 复核（22d01d5）：`board-r2-suite.log`、`board-r2-health.log`（7/7）、`board-r2-http.log`、`board-r2-tls.log`、`board-r2-camera.log`、`board-r2-network.log`、`board-r2-rollback-verify.log`、`board-param-matrix-30.json/.log`（30/30 ACK、8/8 PASS）。
- 板端 5 分钟混合负载：`board-full-load-5min/summary.json`（315.13 s、相机 5,809 帧/19.36 fps、gateway 41,132/0、4×ONNX 0 错误、峰值 483.9 MiB/85°C、所有 worker exit 0）、`board-full-load-5min.log`、`board-r2-health-postload.log`（7/7）、`board-agent-probe.json`（1×200+3×429）。
- 直接 SSH r3：`board-direct-ssh.log`（deploy/manifest、health 7/7、HTTP、TLS、camera、network、矩阵 5/5、agent 1×200+3×429）、`board-direct-full-load-60s/summary.json`（66.27 s、1,157 帧/19.27 fps、gateway 11,409/0、4×ONNX 0 错误、峰值 83.9°C/462.9 MiB）、`board-direct-full-load-60s.log`。
- 旧 `round-20261211-image/image-rootfs/`（9 文件、camera raw RC=1、config 未加载）保留为历史，不覆盖、不混用。


## 2026-12-12 新增资产与证据（凌晨批次 + 午后 P0 修复）

- 隔离运行/重启：[board-isolated-runtime.sh](board-isolated-runtime.sh) → `ISO_RUNTIME_PASS`；证据 `round-20261211-image-r2/board-iso-runtime-test.log`。
- 隔离安装失败注入：[board-isolated-install.sh](board-isolated-install.sh) → `ISOLATED_INSTALL_PASS`；证据 `board-isolated-install.log`。
- 隔离 HTTP 矩阵：[board-isolated-http.sh](board-isolated-http.sh)、[http-api-matrix.py](http-api-matrix.py) → `HTTP_MATRIX_PASS`（34 PASS / 1 SKIP）；证据 `board-http-matrix.log`。
- 运行时恢复探针：[board-runtime-recovery.sh](board-runtime-recovery.sh) → `RUNTIME_RECOVERY_PROBE_PASS`（ok/recovery/401/无 token 四态）；证据 `board-runtime-recovery.log`。
- 磁盘满启动：`board-diskfull.log`（`SERVE_RC=1`、`OUTSIDE_LOG_SIZE=251`，stderr 显式 `No space left on device`；满盘内 `serve.log` 0 字节是 ENOSPC 重定向预期，不是静默失败）。
- 存储/审计故障：`board-corrupt-db-run.log`（自动恢复 PASS）、`board-corrupt-db-run-nobackup.log`（storage_recovery 的旧 health 7/7 历史盲区）、`board-runtime-recovery.log`（新 `runtime_recovery` 四态回归）、`board-health-8probe.log`（live 8/8）、`board-health-probe-install.log`（安装/verify）、`board-audit-readonly.log`（audit 初始化 fail-closed）。
- SSH/热点恢复：[host/recover-mobile-hotspot.ps1](host/recover-mobile-hotspot.ps1)；证据 `board-hotspot-recovery.log`；板子未重启（uptime 连续）。
- 结论边界：均为 22d01d5 既有 SD/隔离实例，不是 r2 镜像首启；详见 [../TEST-REPORT.md §21.16](../TEST-REPORT.md)。
