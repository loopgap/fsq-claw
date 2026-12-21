# 2026-12-18 general-r5 SSH headless 精简镜像（lean 变体）

> 当前唯一交付见 [R5-CONSISTENCY-COMPARISON.md](R5-CONSISTENCY-COMPARISON.md)。本文记录 2026-12-19 headless 精简与后续真板修复，旧 final 已删除。当前 final 为 lean 变体：仅 tests/board 诊断脚本不烘焙；Microduck/robotd/ONNX/模型保留，测试资产经 SSH 注入。实板已重刷上一版 lean final（`77b94914…`）并逐字节验证；当前 netwatch final 新增的 watchdog/camera helper 与 unit 已在 `192.168.137.86` 安装并哈希一致，整盘尚未重刷 `c1c24…`。

## 烧录文件

| 文件 | 大小 | SHA-256 |
| --- | ---: | --- |
| fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.img.xz | 1,551,380,940 bytes | c1c24ce986c803f30f3d9abc81049bf5d78212e0073b53e55c773f101cf8a078 |

raw：8,074,662,912 bytes；SHA-256 `877c757cdfe05f64e774532a124890192d706301d6049ee2dcb1c49a652cee67`。`xz -t`、解压流与 raw 哈希一致，Windows `check-image.py` 通过。

## 范围

从已验证的 r5 SSH pwfix2 raw 复制工作镜像，执行 `image/apply-headless-slim.sh`：

- 显式移除 446 个桌面、KDE/GNOME、Xorg、Chromium/Firefox 及其只被桌面依赖的包；没有执行 `apt autoremove`；
- 保留编译器、内核头文件/DKMS、固件、文档、工具箱、ONNX、相机/NPU、网络/SSH/Samba、PipeWire/WirePlumber、GStreamer、OpenCV/VTK、CUPS 包与字体；
- 删除非中英文 locale catalog，保留 `C/C.utf8`、`en_US.utf8`、`zh_CN.utf8`；基础镜像原本只有 `C.utf8`，本次补齐配置声明的 `en_US.UTF-8` 与中文 locale；
- 保持 `multi-user.target`，不启用桌面或显示管理器。

## 验证

| 项目 | 结果 | 证据 |
| --- | --- | --- |
| apt 预演 | PASS | 446 个实际 `Purg` 与固定预期集合完全一致；无受保护包进入集合 |
| 包与 locale | PASS | `HEADLESS_SLIM_VERIFY_PASS`；446 移除项及 27 个保护项 |
| 文件系统 | PASS | `e2fsck -fn` 无错误 |
| 静态能力面 | PASS | `VERIFY_SECURITY_PASS`；相机/NPU dtbo、服务、Samba、音频 user wants 均保留 |
| QEMU SSH | PASS | `radxa/radxa` 登录成功；SSH、NetworkManager、Host、Gateway、robotd、Samba 全 active |
| Gateway 页面 | PASS | 鉴权后 `GET /` HTTP 200，8,688 bytes，中文 HTML |
| ONNX | PASS | pickup 三个用例、pet_detect 加载与推理通过 |
| locale | PASS | `C/C.utf8/en_US.utf8/zh_CN.utf8` 可用，无默认 locale 警告 |
| rootfs 用量 | PASS | QEMU 中 3.6GiB used / 3.1GiB free；基础为 5.8GiB used / 841MiB free |
| 实板与 LAN 客户端 | PASS | 2026-12-20 重刷：自动 `.80:8443`、401/HTML/CSS/JS/Runtime、Host/Gateway、蓝牙、相机 30 帧、ONNX 通过；真实 DHCP `.80→.97→.80` 通过；NPU YOLOv8n 推理 198.4 ms 通过；相机会话近黑因外壳未开，优化 `exposure=4095,gain=8192` 后抓图可见（平均亮度 69.71/255），Color Bar 正常。证据在 `board-verify` |

证据在 `../../.sisyphus/evidence/radxa-image-20261218-r5/slim-build/` 与 `slim-analysis/`。QEMU 的 `wifi-country.service`、`zramswap.service` 失败是测试内核/虚拟硬件差异，不据此判定板端故障。

## 2026-12-19 实板验收

- 地址 `192.168.137.25`，`fsq-test.local` mDNS 可解析；SSH `radxa/radxa` 登录通过，rootfs 扩容到 57GiB、3.6GiB used；zram、NTP 正常。
- `systemd --failed` 为空；SSH、NetworkManager、wpa_supplicant、Avahi、Host、Gateway、robotd、Samba、rkaiq、rknpu2 均 active，依赖 preflight PASS。
- 相机 IMX219 V4L2 采集 30 帧与 GStreamer 30-buffer 通过；CPU ONNX 和 fake socket 测试通过。图像内容仍需人工确认，不能仅凭帧数证明无黑帧/花屏。
- LAN Gateway 按文档绑定 `192.168.137.25:8443`，自签证书 SAN 为 `fsq-test.local` 与该 IP。Windows 客户端验证未认证 401、证书校验、鉴权 HTML/CSS/JS 和 `/v1/runtime` 全通过。浏览器使用前须信任该测试 CA；后续固定 DHCP 或重建证书，不能把当前 IP 当作跨网络永久配置。
- 未认证 Samba 客户端工具未安装；homes 需要有效用户，不能把 Samba 端口开放视为匿名可写。音频 PipeWire/WirePlumber 和 Pulse socket 正常，未接实际音频外设，不能宣称播放通过。
- Bluetooth 初次启动 `hci0` DOWN，命令超时。执行既有 AIC8800 reset、重启 hciattach/bluetooth 后 controller `7C:E7:12:05:F7:85` 上线且 `Powered: yes`；冷启动持久性已于 2026-12-20 复测通过。
- robotd 固定模型路径已通过符号链接补齐，日志确认 `pickup detection watching model=...`；永久规则已写入 postinst 与 `provision_image.py`。
- 单独重启 Gateway 时 `PartOf=claw-host` 会连带停止 Host；共享 RuntimeDirectory 被清理后 socket 丢失。最终修复是 Host 独占并 `RuntimeDirectoryPreserve=yes`，Gateway 不再声明该目录；板上独立重启与 LAN 复测通过，永久 unit/postinst 已同步。
- NPU 按用户要求搁置；未宣称 RKNN 推理通过。

- 冷启动后蓝牙、Host/Gateway、robotd pickup 均自动恢复，Windows LAN 页面再次通过。Gateway 在 DHCP 地址出现前有两次 `Cannot assign requested address`，第三次自动成功；已新增 `fsq-gateway-wait-address` 和 unit `ExecStartPre`，板上已应用。
- 连续测试触发 Host 重启许可上限后，确认旧 payload 的跨启动时钟计算存在缺陷。最终从 `8a2888d` 快照以 `--features headless` 和兼容 sysroot 构建 Host，最高 GLIBC 2.30；预算正常发放，`claw serve` 正常，Host/Gateway active，Gateway `NRestarts=0`。
- 2026-12-20 最终复测：LAN HTTPS HTML、CSS、JS 和 `/v1/runtime` 全通过；蓝牙 `Powered: yes`；robotd pickup 正常监听；无新增 failed unit。旧 `claw` 保存为 `/opt/fsq-claw/bin/claw.pre-wallclock`，不进入 final 镜像。

证据：[`../../.sisyphus/evidence/radxa-image-20261218-r5/board-headless/`](../../.sisyphus/evidence/radxa-image-20261218-r5/board-headless/)。真实机器人运动、真实 provider、完整 LAN 浏览器交互仍未验收。

删除 Chromium/Firefox 不影响电脑或手机通过浏览器访问 Gateway，也不影响 SSH、串口、gdb/gdbserver、strace、tcpdump 等调试工具。它仅取消板端本地 GUI 浏览器、Chromium 自动化与板端浏览器硬件解码测试；需要时可重新安装。

Gateway 继续内嵌 Skydive 前端。新版首启自动选择具有直连路由的私有 IPv4，使用 `8443` 和板端 SAN 证书；不使用固定 DHCP 地址、共享私钥或 `0.0.0.0`。NetworkManager 地址变化会重绑，每 6 小时检查续期；QEMU 已验证首启、HTTPS、DHCP 重绑和 Host 独立性，真板新 raw 已于 2026-12-20 验证通过。也可使用 `python3 -m http.server <port> --bind <LAN_IP>` 提供无认证的纯静态站点。详见 [SKYDIVE-CONSOLE.md](SKYDIVE-CONSOLE.md)。
