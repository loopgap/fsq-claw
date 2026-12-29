# Radxa Zero 3W 1 GiB 测试镜像与部署包

本目录管理具身版（Embodied）Microduck 在 Radxa Zero 3W（RK3566 / AArch64 / 1 GiB RAM）上的板级支持与交付。镜像、系统服务、网络、刷写和板端验收归这里维护。机器人协议与 FakeIo 约束见 [Microduck 适配](../../integrations/microduck/README.md)，构建、观测和对照实验复用[具身实验工具](../../tools/embodied/README.md)。

复验一个版本时，先核对镜像版本、板端实际安装的 Host、Gateway、robotd 与配置摘要，再关联该次启动的系统、服务、内存、温度和时序记录。仅更新运行包时单独登记包版本。仿真、板上 FakeIo、真实硬件在环分别保留证据。当前实验 Agent socket 只允许 FakeIo。

SSH、传包和隧道必须遵循 [密码连接与部署规范](SSH.md)：只用密码，显式禁用公钥认证，不生成或安装登录密钥。客户端、AI 代理和外部 SSH 技能都使用这份规范；设备指纹继续严格核对。

> 当前唯一交付（2026-12-21）：[general-r5 SSH headless 一致镜像](R5-CONSISTENCY-COMPARISON.md)，网盘发布层见 [releases/2026-12-21-1g/](releases/2026-12-21-1g/README.md)。已纳入 Host、模型、服务、locale 和 LAN 修复。LAN 首启自动选择实际私有地址并生成板端证书，无固定 DHCP 地址或共享私钥。它从已验证的 pwfix2 派生，保守移除桌面/浏览器和非中英文 locale，保留硬件、媒体、开发工具与通用能力。最终哈希以 `D:/Radxa/final/` 的 `.sha256` 为准。2026-12-20 已重刷实板，LAN 首启、HTTPS 页面与运行时、蓝牙、相机采集、ONNX 和 NPU 推理通过；真实 DHCP 漂移 `.80→.97→.80` 已验证。相机近黑因外壳未开，优化 `exposure=4095,gain=8192` 后实板抓图可见，链路正常。当前 `c1c24…` netwatch final 尚未整盘重刷，实板验证对象为上一版 `77b94914…` 加同等 helper 资产哈希一致。证据见 `.sisyphus/evidence/radxa-image-20261220-board-verify/` 和 `.sisyphus/evidence/radxa-image-20261221-new-board/`。

> 文档分层：当前镜像事实与验证结果以 [R5-CONSISTENCY-COMPARISON.md](R5-CONSISTENCY-COMPARISON.md) 为准；操作步骤以 [FLASHING.md](FLASHING.md) 为准；本文件提供概览和入口；`tests/`、`TEST-REPORT.md`、`R2/R3/R4-*.md` 与 `image/IMAGE-FIX-PLAN.md` 是历史记录，不覆盖当前镜像结论；发布事实按版本放 [releases/](releases/README.md)。镜像哈希冲突时以 `.sha256` 和实测值为准。

> 当前网盘发布层：[2026-12-21-1g — Radxa Zero 3W 1G + Microduck](releases/2026-12-21-1g/README.md)，20 个 zip 分片，蓝奏云 [发布目录](https://wwbmu.lanzoue.com/b01giko03e) / 密码 `gufq`。

> 历史快照：本文既有镜像与板端结果记录于 2026-11-21—2026-11-30，保留原构建与配置身份，不证明后续提交；2026-12-11 的部署、实机与镜像固化测试作为独立附录记录在 [TEST-REPORT.md §19–§21](TEST-REPORT.md)。工作区进度见[主线任务看板](../../docs/specs/2026-12-04-mainline-task-board.md)。**以下历史段落中列出的 `D:/Radxa/final` 旧文件均已删除；只保留测试结论和哈希审计，不代表当前可下载文件。**

> 2026-12-11 晚复核：宿主全量批次通过（入口 `tests/host/run-all.sh`）：network 7/7、deploy-bundle 6/6、health-probe 95/0、image verify PASS；真实 `claw serve` + gateway 宿主 qemu E2E `/v1/runtime` 正确 token **200**；新镜像静态面无 TLS/OTA、服务 enabled；首次启动布局宿主模拟 PASS；重启许可 fail-closed 宿主模拟 PASS（首启登记/permit 二启/无 permit 拒绝）。交叉验证 **183 PASS / 0 FAIL / 1 WARN**；另有镜像 rootfs 套件 **IMAGE_ROOTFS_RUN_ALL_PASS**（chroot+qemu user，证据 `tests/image/`）；1 WARN 是 artifact HEAD `34f0545` 与当时 HEAD `f85e6d9` 的漂移；当前 HEAD 见 [tests/CAPABILITY-MATRIX.md](tests/CAPABILITY-MATRIX.md)。gateway 在宿主 qemu 下复现 `/healthz`、`/v1/health` 无 token 401 / 带 token 404，TLS 不可用。板端 live（22d01d5）已通过密码 SSH 复核：deploy verify/PASS、health **7/7**、gateway 401/200/404、camera 30 帧/19.39 fps、网络 PASS、参数矩阵 30/30 ACK + 8/8、5 分钟混合负载 315.13 s（所有 worker exit 0，gateway 41,132/0、4×ONNX 0 错误、峰值 85°C/483.9 MiB），负载后 health 仍 7/7；非 live 备份恢复 PASS；23:09 又直接新开 SSH 会话复跑 deploy/manifest、health 7/7、HTTP、TLS、camera、network、矩阵 5/5、agent 1×200+3×429，60 s full-load 66.27 s/1,157 帧/gateway 11,409/0/峰值 83.9°C。新镜像仍未烧录/启动。证据与状态见 [tests/CAPABILITY-MATRIX.md](tests/CAPABILITY-MATRIX.md)。

> 2026-12-12 P0 修复：`board/health-probe.sh` 新增 `runtime_recovery`（有网关 token 时自动作为第八点，`storage_recovery`/`reconciliation_required=true` 判 threshold），板端 live **8/8 PASS**；磁盘满启动复核为显式 fail-closed（stderr 有 `No space left on device`），此前“静默退出”是 stderr 重定向到满盘的观测假象，已撤销。详见 [TEST-REPORT.md §21.16.6/§21.16.7](TEST-REPORT.md)。

> 历史（文件已删除）：2026-12-11 晚 camera-only r2 测试候选 `D:/Radxa/final/fsq-test-1gb-camera-20261211-r2.img.xz`，1,624,217,196 B，sha256 `1205644517430926cf311ecaf0f03ccc21c60d3f6c8b47f94c50b197add1f205`；同目录有 `.sha256` 与 `.manifest.json`。r2 修复并固化 camera preflight（无相机 RC=2）与合法 XDG config（`/var/lib/claw-agent/.config/claw/config.toml`，CLI 可发现）；镜像静态验证 PASS（FILE-COUNT=29、MANIFEST 30 行、deploy verify PASS、NPU disabled），**未烧录/未启动**；详细边界见 [TEST-REPORT.md §21](TEST-REPORT.md)。

> 当时镜像是测试候选，不是量产固件。固定测试密码、NOPASSWD sudo、测试 token 和 Wi-Fi PSK 只允许在隔离热点使用。最终镜像已烧录并启动；Radxa 8M 219 MIPI 摄像头已通过手工 overlay 验证，但该 overlay 尚未烘焙进 0a0c 镜像；NPU 硬件存在，默认 DT 关闭；2026-11-24 NPU test image 已让驱动 v0.9.8 初始化、rknn_server 2.3.0 启动，`/dev/rknpu` 不存在但该版走 DRM renderD129；YOLOv8n `.rknn` 已转换并在板上跑通：rknnlite load/init=0，20 次 198.62 ms，300 次压力无 fault/OOM；NPU 单独模型为 PASS；enable rknpu2.service 后 reboot 仍 active；但 2026-11-24 全功能并发压测（camera+NPU YOLO+agent+Microduck+CPU ONNX+gateway）**不是全 PASS**：5 min 803.7 MiB used / 169.9 available / 93.1 °C，NPU 仅 1.61 fps、camera 4.91 fps；不能把 NPU 模型 PASS 写成全功能 PASS；真实 API key 仍未闭合。2026-11-21 22:26–23:04 热点停止 beacon，板子未断电、23:04 自动重连；随后完成 5 分钟 soak、CPU YOLO 测试和 warm reboot。详见第 6 节。

2026-12-12 能力型 general-r2 fixed artifact（源修复已重建，仍未烧录）：CAPABILITY_ENABLED=1 默认开启 NPU 硬件栈、音频用户栈、CUPS/Samba 文件共享与 fwupd 刷新，桌面仍关闭。历史产物（文件已删除）D:/Radxa/final/fsq-test-1gb-camera-20261212-general-r2.img.xz（1,625,129,784 B，sha256 37dcbb1f83656033a698322090553058c9bf39536302727c2eb45684b9fbeb4c，xz -t PASS；manifest 同目录）；raw fsq-camera-20261212-general-r2.img（8,074,662,912 B，sha256 f2ca151917a6bf14e539be0c46f565fcf5dc095b79c054d481cd1d68c7b0a989）；stage candidate-20261212-general-r2-samba-src-test（9c15e118.../dirty=38，.deb sha256 b7baf33acf264f8c9713b68cafafd087f5dc89eb38a3a276ab7b172f6488fc65）。verify-security.sh 输出 VERIFY_SECURITY_PASS、SAMBA_ACTIVATION_SMBD_SERVICE=dropin、SAMBA_ACTIVATION_NMBD_SERVICE=dropin；image rootfs suite IMAGE_ROOTFS_RUN_ALL_PASS；QEMU fullboot 判定 PASS（BOOT_MARKER=1/PANIC_MARKER=0），QEMU Samba state probe Type=simple/ActiveState=active（nmbd/smbd）。以上 host-only QEMU/rootfs 证据不是板端/厂商内核/U-Boot/HIL；2026-12-13 板子已上线，并在旧 22d01d5 上原地安装 fixed stage `.deb`（in-place，非 fresh fixed-image 首启），随后完成 Samba 认证共享、音频持久化、BT hci0 板端补测（见 [R2-FIXED-ARTIFACT.md](R2-FIXED-ARTIFACT.md) 与 `tests/README.md`）；final xz 仍未烧录/首启，完整 HIL 未完成。旧 candidate-20261212-general-r2（9cef2bb3.../dirty=37，旧 final xz sha256 3815a0a0...）仅作历史，已被本次 in-place 覆盖。详见 [R2-FIXED-ARTIFACT.md](R2-FIXED-ARTIFACT.md)。

## 1. 先看哪份文档

| 你要做什么 | 看这份 |
| --- | --- |
| 把镜像写到 TF 卡、首次启动、SSH/串口连接 | [FLASHING.md](FLASHING.md) |
| 本地产物、切片、云盘上传和下载校验 | [DISTRIBUTION.md](DISTRIBUTION.md) |
| 当前网盘发布（Radxa 1G + Microduck） | [releases/2026-12-21-1g/README.md](releases/2026-12-21-1g/README.md) |
| 单测试 Wi-Fi、mDNS、Windows/Android/iPhone 接入 | [NETWORKING.md](NETWORKING.md) |
| 起不来、没 IP、服务红字、OOM、日志收集 | [TROUBLESHOOTING.md](TROUBLESHOOTING.md) |
| 改配置、重新 staging、RSDK 写入、压缩 | [image/README.md](image/README.md) |
| 配 WSL、RSDK、qemu、Rust、robotd 交叉构建 | [wsl/README.md](wsl/README.md) |
| Rufus、本地工具、刷前校验脚本 | [tools/README.md](tools/README.md) |
| 板端手工覆盖安装（旧路径） | [payload/README.md](payload/README.md) |
| 板卡事实、硬件未核验项、出处 | [materials/README.md](materials/README.md) |
| SSH 客户端片段 | [ssh/config.snippet](ssh/config.snippet) |
| 静态/模型/真机测试分层 | [tests/README.md](tests/README.md) |
| 能力覆盖、交叉验证状态与未完成项 | [tests/CAPABILITY-MATRIX.md](tests/CAPABILITY-MATRIX.md) |
| 2026-12-11 部署与实机测试报告 | [TEST-REPORT.md §19–§20](TEST-REPORT.md)；证据索引 [deploy-22d01d5-20261211](../../.sisyphus/evidence/deploy-22d01d5-20261211/README.md) |
| 历史 PASS/FAIL/NOT_TESTED 报告 | [TEST-REPORT.md](TEST-REPORT.md)（2026-11-23 快照 + 2026-11-26/11-29 复测段） |
| 测试覆盖总结：已测/未测清单、结论强度、P0–P2 补测顺序（2026-11-30） | [TEST-REPORT.md §17](TEST-REPORT.md) |
| 2026-11-30 优化批次：D1/D15/D16/D18/D19 修复、板端 8/8 复测与开放项 | [TEST-REPORT.md §18](TEST-REPORT.md) |
| 历史实机 SIL 矩阵/复现（2026-11-23—26） | [tests/history/TEST-MATRIX-2026-11-23-26.md](tests/history/TEST-MATRIX-2026-11-23-26.md) |
| 配置参数全量清单、校验与板上验证点 | [specs/config-parameters.md](specs/config-parameters.md) |
| claw / claw-gateway 子命令与参数 | [specs/cli-parameters.md](specs/cli-parameters.md) |
| HTTP API 与错误/准入契约 | [specs/http-api.md](specs/http-api.md) |
| Microduck 协议与能力边界 | [specs/microduck-protocol.md](specs/microduck-protocol.md) |
| 历史参数矩阵与 qemu/板端/canonical 部署证据（2026-11-29） | [tests/history/PARAMETER-MATRIX-2026-11-29.md](tests/history/PARAMETER-MATRIX-2026-11-29.md) |
| 把板上数据升到新构建（2026-11-29 HEAD 38ceb4c + 2026-11-30 优化批次；canonical `/opt/fsq-claw`；D1/D15/D16/D18/D19 已闭合见 §1.10） | [UPGRADE.md](UPGRADE.md) |
| 全功能并发/agent 准入压测脚本 | [tests/full-load/README.md](tests/full-load/README.md) |
| 镜像是否需要修/修复顺序 | [image/IMAGE-FIX-PLAN.md](image/IMAGE-FIX-PLAN.md) |

> 现状边界（2026-11-30 01:58 +08）：canonical `/opt/fsq-claw` 已装入 2026-11-30 优化批次构建（`bin/claw` sha256 `a3bc0245…84a0`，基线 HEAD 38ceb4c + 未提交修复）；数据根 `/var/lib/claw-agent-v5`；板端 01:54 重启后三项服务 active，`restart-state` 1/15、2/hour、`permit_pending=false`。8 项参数矩阵 **8/8 PASS**（含 `probe_storage_ledger`），`test-health-probe.sh` **36/36 PASS**，`health-probe.sh --json` **7/7 且 7 行纯 NDJSON**（原始文件已取回），安装根 `deploy verify` PASS（docs 与 `board/health-probe.sh` 回灌后 MANIFEST **31/31 OK**、file-count=30）。D1/D15/D16/D18/D19 已修复；D17（terminal cancel 502，文档既定）为观察项；D2/D3/D4/D5/D6/D7/D8/D12/D14 仍开放。本批次未提交，dirty 树含其他会话文件，不能宣称 VERIFIED。备份：`/root/backups/opt-fsq-claw-20261130T0105Z.tgz`、docs 旧副本 `/root/backups/monitor-contract-20261130T0155Z.md`；细节 [TEST-REPORT.md §18](TEST-REPORT.md)、[UPGRADE.md §1.10](UPGRADE.md)。**板端 02:08 复查 SSH 再次超时**（重启后 01:54–02:01 窗口内全部证据已取回）；**qemu/单次板端结果不等于长稳或物理安全**；板端矩阵入口 [tests/param-matrix/README.md](tests/param-matrix/README.md)。

## 2. 30 秒快速开始

当前镜像：1,551,380,940 bytes；SHA-256 `c1c24ce986c803f30f3d9abc81049bf5d78212e0073b53e55c773f101cf8a078`。lean 变体：仅不烘焙 tests/board 诊断脚本；Microduck/robotd/ONNX/模型保留，测试资产经 SSH 注入。实板已重刷上一版 lean final（`77b94914…`）并逐字节验证；当前 netwatch final 新增的 watchdog/camera helper 与 unit 已在 `192.168.137.86` 安装，文件哈希与镜像内一致，整盘尚未重刷 `c1c24…`。仅本地，未上传云盘。

在仓库根目录：

    # 1) 校验最终镜像
    python -B deploy/radxa-zero3w/tools/check-image.py --image "D:/Radxa/final/fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.img.xz"

    # 2) 校验通过后打开 Rufus（不会自动选盘/写盘）
    python -B deploy/radxa-zero3w/tools/open-rufus.py --image "D:/Radxa/final/fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.img.xz"

Rufus 内：

1. 设备选 TF 卡（核对容量，别选系统盘）；
2. 选择 D:\Radxa\final\fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.img.xz；
3. 如询问 ISO/DD 模式，选 DD/raw；raw 模式下 Rufus 可能把分区类型/目标系统置灰，这是正常的；
4. 如果 Rufus 仍要求分区方案（ISO 模式），选 GPT + UEFI；
5. START → 确认清空该卡 → 等待完成 → 安全弹出。

上板后：

    # 镜像默认主机名 fsq-test；LAN 支持 mDNS 时：
    ssh zero3

    # 如果客户端不能解析 .local，先用实际 DHCP IP（从热点/路由器客户端列表获取）：
    ssh radxa-ip

先按 [密码连接规范](SSH.md) 配置别名并填写已确认地址、核对设备指纹，再运行上述命令。测试镜像的登录密码在原生提示中输入；SSH 别名模板见 [ssh/config.snippet](ssh/config.snippet)。

热点/路由器必须命中 ~/radxa/secrets/networks.json。当前只烘焙一个规范测试网络：SSID=radxa-test，PSK=00000000；热点端必须设成相同值。要换网络就改这个文件后重建。profile 使用 `autoconnect-retries=0`：热点晚开或短暂消失时 NetworkManager 会持续重试，不需要靠反复开关机触发。

更完整的刷写/首启/验收步骤见 [FLASHING.md](FLASHING.md)，网络行为见 [NETWORKING.md](NETWORKING.md)。

## 3. 历史交付物（文件已永久删除）

`D:/Radxa/final` 中的旧压缩镜像和 sidecar 已于 2026-12-19 按用户要求永久删除。下表只保留审计哈希，不对应现存文件；不要在 final 中查找这些文件。当前唯一交付见 [R5-HEADLESS-ARTIFACT.md](R5-HEADLESS-ARTIFACT.md)。

| 版本 | 压缩镜像 SHA-256 | 状态 |
| --- | --- | --- |
| general-r4 | `97af404e6559f322983c0484f8380717ae95256e03302776ed6057ac94e94f88` | 已删除，r5 的父镜像来源 |
| general-r3 | `60b0e5b6b511ff1982c92585d627e02675df0cd244804966c387a33a523baabc` | 已删除，r4 的父镜像来源 |
| 0a0c tools | `0a0c253c74b0fc148ac4fcffe5c6bc2f20ff868d36fe7bee7d76ca2835c81e03` | 已删除，曾用于板上手工启用摄像头 overlay |
| camera | `c420ca6f672acedce0f830cd2b2bad77e304076f14b03b6a6e811c0ea42c4926` | 已删除，static-only 历史候选 |

同目录的 `.sha256` 和 `.manifest.json` 必须与 `.img.xz` 一起使用；manifest 记录 hostname、network_count、Avahi 接口和输入哈希，不包含 SSID/PSK。分发、切片和云盘上传规则见 [DISTRIBUTION.md](DISTRIBUTION.md)。

基础 rootfs 来自官方 radxa-zero3_bookworm_kde_b1.output_512.img.xz；r5 不重编译内核、不替换 bootloader，但额外重新构建了 Gateway、stage 和 `.deb`，并从 r4 raw 派生最终镜像。r5 的完整来源和验证见 [R5-SSH-ARTIFACT.md](R5-SSH-ARTIFACT.md) 与 [R5-HEADLESS-ARTIFACT.md](R5-HEADLESS-ARTIFACT.md)。

## 4. 镜像里已经烘焙什么

### 4.1 系统

- Debian 12 Bookworm，B1 基线；Linux 6.1；
- multi-user.target，无桌面；
- disable gdm3/sddm/lightdm（不 mask）；
- Asia/Shanghai，systemd-timesyncd；
- persistent journald；
- 串口 ttyFIQ0，1500000n8；不使用 ttyS2；
- disable NetworkManager-wait-online.service（不 mask），网络失败不阻塞启动。

### 4.2 账户与 SSH

- 用户 radxa / 密码 radxa（UID/GID 1000）；
- NOPASSWD sudo；
- PermitRootLogin no；
- PasswordAuthentication yes；
- PubkeyAuthentication no；不安装 authorized_keys；
- AllowUsers radxa；
- 安装时 ssh-keygen -A；首次启动保留 Radxa 的 regenerate_ssh_hostkey；
- `ssh zero3` 使用 fsq-test.local；恢复时先把已确认 DHCP 地址填入 `radxa-ip`，再用 `ssh radxa-ip`，遵循 [密码连接规范](SSH.md)。

### 4.3 网络

- 一个规范测试 NetworkManager profile（radxa-test），来自 ~/radxa/secrets/networks.json；渲染器仍支持需要时配置多个 profile；
- 每个 profile 有 connection.id、稳定 UUID、SSID、security、PSK、autoconnect、priority；`autoconnect-retries=0`，热点晚于板子启动时持续重试；
- 默认 ipv4.method=auto（DHCP）；IPv6 可配；
- 默认 priority=100；单 profile 不需要靠优先级抢网，热点/路由器名称保持 radxa-test 即可；
- 不自动连接未授权开放网络；不运行扫描守护进程；
- 当前网络断开后由 NetworkManager 选择其他已保存 profile；
- 2026-11-30 真机诊断：一次可确认断连由 Windows Mobile Hotspot 关闭/重开触发，板端 `powersave=2`/自动重连已生效；结论与主机侧设置见 [NETWORKING.md §9](NETWORKING.md#9-2026-11-30-windows-11-mobile-hotspot-断连诊断)。
- 真实 .nmconnection 由 root 拥有、0600；源 JSON 0600 且不入 Git；
- 系统主机名和 Avahi 主机名来自 BOARD_HOSTNAME，默认 fsq-test；
- 不再使用固定 IP 192.168.137.10 作为唯一地址；板子从各热点/路由器获取 DHCP 地址，并通过 mDNS 发布 fsq-test.local。

### 4.4 Avahi / DNS-SD

- avahi-daemon 已安装并 enable；
- 只允许 wlan0（AVAHI_INTERFACES 可改）；
- 发布 fsq-test.local；
- 发布 _ssh._tcp / 22；
- 一次性检测 fsq-test.local 是否解析到本机；发现冲突时记录并停止 Avahi；
- 不发布不存在的 Agent Gateway；gateway 的动态 loopback 端口和 token 不作为 DNS-SD 服务发布。

### 4.5 Claw / gateway / Microduck

| 单元 | 作用 | 约束 |
| --- | --- | --- |
| claw-host.service | Claw headless host，PcAgent 完整 runtime | 用户 claw，claw-agent.slice 512M（当前 test-only profile） |
| claw-gateway.service | HTTP gateway，首选 49271 | loopback；实际地址见 /run/claw-agent/gateway-listen |
| robotd.service | Microduck fake daemon | 固定 --fake --no-policy，上限 256M |
| wifi-country.service | 监管域 | iw reg set CN |
| avahi-daemon.service | mDNS | 只发布 wlan0 |
| avahi-conflict-check.service | 名称冲突检查 | 一次性，失败不阻塞启动 |

- claw 加入 robot 组，可访问 operator socket；
- robotd 同时开 /run/robotd.sock 与 /run/robotd-agent.sock；
- claw-host 通过 drop-in 使用 --microduck-socket /run/robotd.sock、--microduck-agent-socket /run/robotd-agent.sock、--model-socket /run/claw-agent/model.sock 和 --allow-motion；
- claw-host Requires/After robotd，并在 ExecStartPre 等待 /run/robotd.sock；避免 Type=exec 的 socket 创建竞态；
- claw-gateway 在 ExecStartPre 等待 /run/claw-agent/runtime.sock，避免宿主 socket 尚未就绪；
- restart-permit 不预置；首次启动由 host 自己登记；后续启动（含冷启动）由 canonical drop-in 的 `ExecStartPre` 在确认旧 owner 退出后申请一次许可，仍受 2/15 分钟、4/小时预算约束；上一 boot 的 attempt 按 wall clock 计算，避免重启后 uptime=0 把历史 attempt 误算成 0 秒并耗尽预算；**部署后短时间内多次启停会耗尽窗口，cold boot 至少等待 15 分钟（见 TEST-REPORT §19.3、§20.2）**；
- AIC8800 reset 的 status 2 被容忍，rsetup 首启后移除该 instance；hciattach 继续负责 hci0。
- 本轮实机把 gateway/host 统一为 full，host 使用 PcAgent，gateway 通过 /run/claw-agent/model.sock 转发到本地 fake provider；/v1/runs 已可执行真实 run。当前 test-only 镜像的 FSQ_RESOURCE_PROFILE=full 与 claw-agent.slice 512M 上限由 image/service-profile.env 和 image/verify.sh 一起校验；这只是测试档位，不是板端容量或生产资源保证。
- 2026-11-30 历史：测试数据根 `memory/control` 曾因旧 30-boot-permit 预算耗尽而失败；当时把 `30-boot-permit.conf` 替换为 `30-full-permit.conf`，permit 数据根指向 `/var/lib/claw-agent-full/memory`，重启测试通过。当前 canonical 以 `40-canonical.conf` 为准（`--data-dir /var/lib/claw-agent-v5/runtime`），并见 §19.3 的 2026-12-11 重启预算时序风险。

### 4.6 1 GiB 资源边界

- 只允许 Claw + fake robotd + 远程视觉；
- 内置 CPU ONNX Runtime 1.32.0 与 pickup/pet 模型，用于 CPU 输入/输出契约测试；不包含 YOLO 图像检测模型、RKNN 模型；基础镜像已带 rknn runtime/librknnrt/rknn_server，但 NPU overlay 默认关闭；
- 不创建空的 vision-api.service；不创建 mediad/摄像头服务；
- 已删除不合适的 1G vision.slice；
- 系统 + 512M Claw slice + 256M robotd 必须留出内核/网络余量；1 GiB 板上的真实余量仍需同一镜像和同一负载下实测。
- 2026-11-22 非 GUI 全功能压测（历史）：峰值 **433.6 MiB used / 540.1 MiB available / 85.6 °C**；PSS 合计 **280.1 MiB**。当时 4 并发 hello 全部 503；后续 30 min 深压（历史）重启后 4 并发 hello 4/4 200，但内容为空，4 并发 health 只有 1/4 成功，3 个 429 runtime_tasks 1/1。原始日志在 `.sisyphus/evidence/full-function-20261122/`。
- 2026-11-22 30 min 深压（历史）：峰值 **397.8 MiB used / 575.9 MiB available / 85.0 °C**，PSS **276.3 MiB**，无 OOM；**71.3% 采样在 816 MHz（最高频的 45.3%）**；官方 operator robot.move 20 Hz 命令接受；agent 持续运动仅 0.42 Hz；IMX219 probe 失败，本轮不含 camera/YOLO。原始日志在 `.sisyphus/evidence/deep-20261122/`；当前报告见 [TEST-REPORT.md](TEST-REPORT.md)。
- 注意：上述 4 个 ONNX worker 是 **pickup_detector + pet_detect 感知/检测**，不是运动控制；robotd 仍是 `--fake --no-policy`，没有加载 walking/standing ONNX policy。上游 `duck-control/src/policy.rs` 支持 ONNX motion policy，但当前镜像未部署这些 policy 文件。

### 4.7 调试与测试工具层

镜像额外带一套运行/排障工具，板端不需要联网安装：

- gdb、gdbserver、strace；linux-perf 因与 B1 内核版本不匹配未纳入；
- tcpdump、iperf3、ethtool、dig/nslookup、socat、nc、netstat；
- sqlite3、rsync、sysstat（定时器默认关闭）；
- minicom、python3-serial、can-utils；
- screen、vim-tiny、zip、unzip。

Microduck FakeIo 测试、CPU ONNX 模型测试、板端网络测试和摄像头预检放在：

    /opt/fsq-claw/tests/test_fake_socket.py
    /opt/fsq-claw/tests/test_api47_seeded.py
    /opt/fsq-claw/tests/test_onnx_models.py
    /opt/fsq-claw/tests/preflight-dependencies.sh
    /opt/fsq-claw/tests/real-board-network.sh
    /opt/fsq-claw/tests/camera-preflight.sh
    /opt/fsq-claw/tests/fixtures/pickup_windows.json
    /opt/fsq-claw/models/pickup_detector.onnx
    /opt/fsq-claw/models/pet_detect.onnx

上板先运行依赖预检；它只读检查二进制动态库、claw/robot 用户组、配置文件、Claw/Microduck unit 和服务状态，并核对 `tools.list` 里的全部工具包、CA 证书、claw 对配置/状态目录的读写权限：

    sh /opt/fsq-claw/tests/preflight-dependencies.sh

工具清单和安装脚本只在构建侧使用，板端不跑 apt/pip，也不需要联网补环境。编译器、Cargo、Rust 工具链不写入镜像；官方 B1 已有的 gcc/libc6-dev 因 KDE/DKMS 依赖未强行卸载。

镜像内的 Claw/Microduck 运行时依赖已经随镜像带入：动态库、SQLite、CPU ONNX Runtime 1.32.0、pickup/pet 模型、测试脚本、Trace/调试工具、串口/CAN/网络工具和 Python 标准库。

CPU ONNX 路径可用下面的真实模型测试验证；它使用 50x63 的 pickup 窗口和上游 fixture，不模拟摄像头：

    python3 -B /opt/fsq-claw/tests/test_onnx_models.py

仍然没有装入：

- YOLO `duck_detect.onnx` / `duck_detect.rknn`：模型来自 Hugging Face 的 detector 仓库，当前未随镜像分发；
- RKNN vendor runtime/驱动：基础镜像已带 librknnrt/rknn_server，内核 CONFIG_ROCKCHIP_RKNPU=y；仍需要修 NPU overlay/probe 和 .rknn 模型，不能把 runtime 存在当成 NPU 可用；
- `mediad` 和摄像头服务：当前 `robotd --fake --no-policy`，不产生图像；Radxa 8M 219（IMX219）MIPI 摄像头已验证，但依赖 `radxa-zero3-radxa-camera-8m.dtbo`，0a0c 镜像本身未内置该 overlay。

因此这里证明的是 CPU ONNX runtime 与模型输入/输出契约，不证明实时视觉、NPU 或麦克风/摄像头链路。

### 4.8 Headless 服务裁剪

只 mask 两个当前没有功能依赖的 unit：

    accounts-daemon.service
    drkonqi-coredump-processor@.service

这是严格安全集，不是按“看起来像桌面”批量关闭。

disable-services.txt 只 disable、不 mask 以下非核心服务：

    fwupd.service / fwupd-refresh.timer
    smbd / nmbd
    cups / cups.socket / cups.path / cups-browsed
    dnsmasq / upower / rknpu2

用户会话还通过 disable-user-services.txt 移除 pipewire/wireplumber/pulse 的 wants 链接。新最终镜像本次两次启动及 SSH 登录后均未见这三个进程；旧 rootfs 曾出现约 13 MiB 音频栈，不能把旧结果套到新镜像。仍建议在每轮验收中检查 `ps`，不要把一次未出现当成永久保证。2026-12-12 能力型 profile 中这些清单仍是保守基线；provision/postinst 会在 disable 之后重开 `rknpu2.service`、PipeWire/wireplumber 用户 wants、CUPS/Samba 文件共享与 fwupd-refresh，并额外关闭 standalone 不需要的 `samba-ad-dc.service`，桌面仍关闭，详见 [image/CAPABILITY-PROFILE.md](image/CAPABILITY-PROFILE.md)。

保留 NetworkManager、wpa_supplicant、avahi、ssh、claw-host、claw-gateway、robotd、wifi-country、zramswap；bluetooth、udisks2、rkaiq_3A 也保留；rsetup 留给首次启动关闭。

gdm3/sddm/lightdm、apt-daily 定时器和 NetworkManager-wait-online 只 disable，不加入 mask 集；它们仍可在需要时手工 enable。

image/unmask-units.txt 会在安装时先清掉旧版激进 mask，防止升级后残留；disable-units.txt、unmask-units.txt、disable-services.txt 和 disable-user-services.txt 由 postinst、apply-image.sh 共用。unit mask 不是删包；资源收益以实机 RSS/available 为准，不能用 unit 数推算。

## 5. 首次启动做了什么

B1 的 rsetup.service 会读取 config 分区的 /config/before.txt。镜像保留官方流程的关键部分：

    no_fail
    add_user radxa radxa          # 已有用户时 no_fail，不会重置密码
    user_append_group ...
    resize_root
    regenerate_ssh_hostkey
    disable_service systemd-networkd
    disable_service rsetup
    if headless enable_service ssh
    remove_packages rsetup-config-first-boot

没有 connect_wi-fi：镜像已经预置规范 profile，再调用会创建重复连接。首次启动可能较慢，完成后 config 分区的 before.txt 会被消费；不要手工改它来“修复”启动。

## 6. 已知占位符与未闭合项

当前网络是固定测试值，不是你的真实热点凭据；至少需要按实际环境替换：

| 变量/文件 | 当前值 | 影响 |
| --- | --- | --- |
| ~/radxa/secrets/networks.json | radxa-test / 00000000（测试值） | 热点必须使用同一 SSID/PSK；换真实网络需替换后重建 |
| AGENT_API_KEY | 占位/测试 key | DeepSeek 调用可能认证失败 |
| GATEWAY_TOKEN | 测试占位 token | 只是测试 token |
| SSH_PUBKEY | 禁止 | 镜像强制密码登录；非空会拒绝构建 |
| SSH_PASSWORD_AUTH | yes | 固定密码登录；设为 no 会拒绝构建 |

最终镜像 `0a0c253c...` 已烧录并启动；本次实测：

- 首次启动、NTP 校时、mDNS、SSH 密码登录正常；
- claw-host/claw-gateway/robotd、avahi、ssh、NetworkManager、`rsetup-hciattach@ttyS1` active；第二次启动 hciattach 仍 active，`systemctl --failed` 为空；
- restart budget 两次 attempt 后 reboot 成功，claw 二进制为 `671a58bc...`；
- gateway 未带 token 返回 401，带 `Authorization: Bearer <FSQ_GATEWAY_TOKEN>` 返回 200；
- 音频 wants 移除后本次实机未见 pipewire/wireplumber/pulse 进程；
- CPU ONNX pickup/pet PASS；GStreamer videotestsrc 1080p 300 帧约 24 秒（约 12.5 fps，合成帧，不是摄像头）；
- `mmc1` 首次启动出现一次 `error -5`，重新识别 58.2 GiB SDXC；本次第二次启动未再出现，未观察到 I/O 错误。

摄像头是 Radxa Zero 3W 8M 219（IMX219，MIPI CSI）。启用 `radxa-zero3-radxa-camera-8m.dtbo` 后，`imx219 2-0010`、`rkisp_mainpath`、`rkaiq_3A` 正常，`/dev/video0` 可采；`camera-preflight.sh` PASS（30 帧 + 30 个 GStreamer buffer）。实测 640×480、1280×720、1920×1080、3280×2464 均可抓取，约 19.35–19.46 fps；GStreamer 1920×1080@30 因 sensor/ISP 上限约 21 fps 而 `not-negotiated`，改用 20/1 可过。

补充实机：5 分钟 1080p20 soak 完成（6000 帧、312 s、19.23 fps、max used 226 MiB、max 67°C）；摄像头 + 4 CPU 仍 19.35 fps（2400 帧、124 s、83.9°C）；warm reboot 后 overlay、IMX219、Wi-Fi 和全部服务恢复。通过 SSH 传输 YOLOv8n 并用 CPU ONNX 跑通真实相机帧（891.9 ms/帧），但没有 NPU，也没有检测到目标（画面过暗，top confidence 0.0677）。组合压力（1080p20 摄像头 1200 帧 + YOLO 10 帧 + pickup/pet + gateway 500 请求）峰值 **326 MiB used / 647 MiB available / 83°C**，摄像头仍 19.35 fps，但 YOLO 降到 **1466.5 ms/帧（0.68 fps）**；无 OOM、failed 为空。camera→agent 仍没有真实链路，agent 未做真实 LLM run。实时 GStreamer 640×640→YOLO 补测 10 帧：摄像头消费 1.13 fps、YOLO 865.5 ms/帧、CPU 391.6% 单核、maxRSS 134.5 MiB；同步消费不丢帧时会被 YOLO 背压到约 1 fps。Microduck fake 协议测试通过（约 1.05 s）；Wi-Fi 上 gateway 50/50 200，约 9.5 rps。5 分钟持续 live 组合（camera→YOLO + gateway + pickup/pet）峰值 **337 MiB used / 636 MiB available / 85°C**，YOLO **127.4 MiB PSS**，live 从 0.97 降到 **0.53 fps**；无 OOM、failed 为空。非 NPU 全负载（4 个控制 worker + 8 路 gateway + Microduck 107457 loops + live YOLO）峰值 **437 MiB used / 535 MiB available / 85°C**：YOLO 104.1 MiB PSS，4 个控制 worker 合计 **137.3 MiB PSS**，Microduck 23.7 MiB，agent 8.6 MiB；live 降到 0.11 fps，无 OOM。

注意：r5 已烘焙 `radxa-zero3-radxa-camera-8m.dtbo` 和 `rk3568-npu.dtbo`，静态启动引用已核验。以下摄像头实测来自早期 0a0c 板手工启用 overlay，可作为硬件能力参考，但不是 r5 实板结果。r5 的摄像头实机验证仍属于烧录后的 HIL。

尚未完成：

- 摄像头 overlay 新候选的烧录/首启验证；1080p30（当前不支持，最高约 21 fps）、热插拔、真实目标检测精度；
- 真实 NPU：硬件存在；默认 DT disabled。2026-11-24 NPU test image 已让驱动 v0.9.8 初始化、rknn_server 2.3.0 active；`/dev/rknpu` 不存在但该版走 DRM renderD129；YOLOv8n 已转成 `.rknn` 并完成板端推理：20 次 198.62 ms，300 次压力无 fault/OOM；
- 物理断电冷启动（只做了 warm reboot）；
- NPU overlay 的 `interrupt-names`/`reg` 资源修复和 `.rknn` 模型：test image 已完成；剩下 rknnlite 推理、latency、热/内存验证；
- 真实 DeepSeek key 的 Agent 端到端调用；
- Windows/Android/iPhone 的真实热点和客户端兼容性；
- 两块板同名冲突的真实演练。

因此当前板可称为首启/二次启动、MIPI 摄像头 V4L2 采集、5 分钟采集、摄像头+4CPU、CPU YOLOv8n 传输/推理、warm reboot 持久性和 gateway 鉴权验证通过；不能称为新镜像自带摄像头、1080p30、真实目标检测、NPU 或完整在线实机验证。

## 7. 本机环境

- Windows 11 + WSL2；
- WSL 发行版：D:\WSL\radxa-build（Ubuntu 24.04.3 LTS，systemd，用户 radxa / radxa）；
- RSDK：/home/radxa/radxa/rsdk，固定 commit 912ae8a7a798acbd09cc2f65db7ff683deb191e3；
- /usr/local/bin/rsdk 已加入 PATH；
- aarch64 qemu binfmt、systemd-nspawn、kpartx、dmsetup、shellcheck、jq、xz、python3 可用；
- WSL `radxa` 用户已有 Rust 1.99.1 和 aarch64 target；payload 仍是预编译产物。修改 Rust 源码后必须按 [wsl/README.md](wsl/README.md) 使用匹配的 glibc/SDK 重建，不能直接把 Ubuntu 24.04 的 glibc 2.39 二进制带进 B1（glibc 2.36）。

配置步骤和检查命令见 [wsl/README.md](wsl/README.md)。

## 8. 构建 / 修改配置

不要在板上改完再当作基线。正确流程：

1. 复制 image/networks.example.json 为 $HOME/radxa/secrets/networks.json，替换 SSID/PSK；
2. 复制 image/test-image.env.example 为 $HOME/radxa/secrets/test-image.env，设置 BOARD_HOSTNAME、NETWORKS_FILE、SSH；
3. WSL 内 build.sh staging；
4. verify.sh 静态检查；
5. rsdk install 写入工作镜像；
6. sudo image/install-tools.sh --image <work.img> 安装调试/测试工具；
7. 实机验证（Wi-Fi/DHCP/Avahi/SSH、工具和 FakeIo）；
8. pack-image.sh 压缩；
9. 更新本文、FLASHING.md 和 tools/README.md 的 SHA256。

构建产物使用固定路径，不再按时间戳保留多份：

    ~/radxa/image-out/current       # staging，--force 覆盖
    ~/radxa/work/b1-tools.img       # 当前工作镜像
    D:\Radxa\final\fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.img.xz  # 当前最终镜像

需要重建时使用 `build.sh ... --force` 和 `pack-image.sh ... --force`；脚本在未加 `--force` 时仍会拒绝覆盖，避免误删。

构建时真实网络配置只能来自 $HOME/radxa/secrets/，build.sh 会拒绝仓库内路径和非 0600 文件。完整命令和边界见 [image/README.md](image/README.md)。

## 9. 板端手工覆盖安装（旧路径）

payload/ + install-board.sh 是镜像之外的板端覆盖安装路径，适合已经启动的测试板做增量验证。它不是当前镜像的主路径；当前镜像已经把 Claw/robotd/systemd 配置烘焙进去。

> 2026-12-11T16:50+08 已用 22d01d5 candidate 重新生成 payload：`bundle` 7 文件（含 robotd）、MANIFEST 8 行；`SHA256-INDEX` 哈希 `39cf75addc8ccebb4e0e5266a3fa48c9aaa095a4822231dad5993ff25568ffb7`（17 文件、20,120,147 B）；旧产物归档在 `payload/previous-*`。candidate 的 claw/gateway/robotd 哈希与板端安装后一致，详见 [TEST-REPORT.md §19–§21](TEST-REPORT.md) 和 [`.sisyphus/evidence/deploy-22d01d5-20261211/README.md`](../../.sisyphus/evidence/deploy-22d01d5-20261211/README.md)。

如果确实要用，先按 [密码连接规范](SSH.md) 配好 `zero3` 别名、核对设备指纹，并取得本次传包、安装范围的授权。以下为 Bash 命令：

    bash deploy/radxa-zero3w/stage-payload.sh \
      --bin-dir .tmp/microduck-linux-build/aarch64-unknown-linux-gnu/bin \
      --lib-src .tmp/microduck-linux-build/aarch64-unknown-linux-gnu \
      --robotd /path/to/robotd

    scp -r deploy/radxa-zero3w/payload/{bundle,board,SHA256-INDEX.txt} zero3:/tmp/
    ssh zero3 'cd /tmp && sha256sum --check SHA256-INDEX.txt'
    ssh zero3 'bash /tmp/board/preflight-board.sh'

    ssh zero3 'bash /tmp/board/install-board.sh --bundle /tmp/bundle'

> 2026-12-11 更新：`install-board.sh` 已支持 `--board`，会把整个 `board/` 投放到 `$data_root/board/`（脚本 0755），并在安装后重新生成 canonical `FILE-COUNT.txt`/`MANIFEST-sha256.txt`；`bin/`+`lib/` 逐文件原子替换，避免运行中 `ETXTBSY`。canonical `/opt/fsq-claw/board/preflight-board.sh` 实测 PASS（通用 4 + 板卡 4），安装根 `claw deploy verify` PASS（file-count=30、MANIFEST 31 行）。详见 [TEST-REPORT.md §21](TEST-REPORT.md)。

注意：stage-payload.sh 会在替换前保存并校验完整旧 payload（bundle、board 和 SHA256-INDEX）到 `payload/previous-*`，用于中断后的本地恢复；这些生成物不应提交，当前镜像构建也不依赖它们。脚本不会清理 previous；所有 staging 与验证结束后，再保留最新可验证的一份并将更旧快照移到 `.tmp/deploy-payload-archive-<时间戳>/`。

> 2026-12-17 工作区检查（历史检查）：本机被忽略的 `payload/board/install-board.sh` SHA-256 `D3DF92E0C4AC037D54BA652AC511EF079A4F4989F19E9CDC9944FF77EE9D86F3` 与当前源码 `6303AF37DAE50FEEF43898819505858C1AE39A0389035E342F26335A84559CF9` 不同；旧副本的安装后健康探针路径无效。其 `SHA256-INDEX.txt` 只证明旧 payload 内部字节一致，不证明它对应当前源码或构建。这个 ignored payload 未从当前构建重新生成，不得作为本工作区的当前部署候选；恢复板端验证前，应使用同一组构建产物与当前源码重新 staging 并检查新索引。

## 10. Test-only 声明

以下内容只允许隔离测试：

- SSH 密码 radxa；
- NOPASSWD sudo；
- 测试 Wi-Fi PSK、API key、gateway token 烘焙进镜像；
- fake robotd 和 --no-policy。

量产前必须改为 per-device 密钥、首启生成、独立网络、真实安全策略；不要把本镜像直接作为生产固件。

## 11. 目录速查

    deploy/radxa-zero3w/
    ├── README.md                 # 本文件：入口/总览
    ├── FLASHING.md               # Windows + Rufus + 首启 + SSH
    ├── NETWORKING.md             # 单测试 Wi-Fi、mDNS、Windows/Android/iPhone
    ├── TROUBLESHOOTING.md        # 排障手册
    ├── UPGRADE.md                # 升到新构建：2026-11-29 HEAD 38ceb4c + 2026-11-30 优化批次；canonical /opt/fsq-claw、D1/D15/D16/D19、历史 11-26 迁移
    ├── board.env                 # 板卡事实源
    ├── image/                    # 镜像 staging/overlay/unit/templates
    ├── wsl/                      # WSL 环境脚本与说明
    ├── tools/                    # Rufus、校验脚本（exe 不入 git）
    ├── payload/                  # 板端 bundle/board（含本地归档）
    ├── systemd/                  # 板端旧路径单元
    ├── ssh/                      # SSH 片段
    ├── materials/                # 板卡资料与出处
    ├── specs/                    # 配置/CLI/HTTP/Microduck 参数规范（777c4bf）
    └── tests/                    # 当前静态/模型/真机测试（历史矩阵在 tests/history/）

\r\n
