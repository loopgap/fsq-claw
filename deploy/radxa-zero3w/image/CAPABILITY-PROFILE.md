# 通用能力型镜像配置（非桌面）

配置策略首次记录于 2026-12-12；当前交付更新于 2026-12-18。

本文件定义通用能力型镜像（general capability image）与旧 headless 镜像的服务策略边界。它只描述**已静态验证**的镜像内容；板端启动、NPU 推理、音频播放、Samba/fwupd 运行时、桌面缺席等仍需上电后的 HIL 批次确认。打印不属于此镜像能力，CUPS 保持关闭。

## 1. Profile 语义

构建环境变量：

    CAPABILITY_ENABLED=1   # 默认；能力型镜像
    CAPABILITY_ENABLED=0   # 旧 headless 精确复现

- `build.sh` 默认写入 `CAPABILITY_ENABLED=1`，并在 manifest 中记录 `capability_enabled`。
- `provision_image.py` 以 `CAPABILITY_ENABLED=1` 为默认；只有显式设为 0 才回到旧 headless 行为。
- `postinst` 以 `CAPABILITY_ENABLED=0` 为默认，只有新构建的 `provision.env` 明确写入 1 才启用能力栈；这样旧 .deb 不会意外改动旧镜像。
- 桌面/图形会话不属于能力型镜像：`default.target` 固定为 `multi-user.target`，`display-manager.service` 不存在，`gdm3/sddm` 只 disable 不 mask。

## 2. 能力清单

| 能力 | 镜像静态状态 | 说明 |
| --- | --- | --- |
| Wi-Fi / NetworkManager / wpa_supplicant | enabled | 保持既有网络策略，profile 只允许 auto IPv4 |
| Bluetooth | enabled | `bluetooth.service` + `rsetup-hciattach@ttyS1`；不启用 AIC8800 reset 竞态单元 |
| MIPI IMX219 相机 | enabled | `radxa-zero3-radxa-camera-8m.dtbo` 与 camera 行同处一个 `fdtoverlays` |
| NPU（RK3568） | enabled（能力型） | `rk3568-npu.dtbo` 叠加到同一 `fdtoverlays` 行；`rknpu2.service` 启用；overlay 自带 128 MiB shared DMA reserved memory，无需额外 `cma=` |
| 音频用户栈 | enabled（能力型） | `pipewire.socket`、`pipewire-pulse.socket`、`pipewire.service`、`wireplumber.service` 建立全局 user wants；不依赖图形会话 |
| USB OTG / 存储 / zram / 传感器 | enabled | 沿用 B1/Radxa 的 enabled 单元；udisks2、zramswap、lm-sensors 等 |
| SSH / Avahi / 串口控制台 | enabled | 保留 `ssh`、`avahi-daemon`、`avahi-conflict-check`、`serial-getty@ttyFIQ0` |
| 打印（CUPS） | disabled | `cups.service`、`cups.socket`、`cups.path` 和 `cups-browsed.service` 保留在禁用清单，不创建启动链接 |
| Samba 文件共享 | enabled（能力型） | `smbd.service` + `nmbd.service`；`samba-ad-dc` 关闭（standalone，不是 AD DC） |
| fwupd | enabled（能力型，timer） | `fwupd-refresh.timer` 启用；`fwupd.service` 无 `[Install]`，由 D-Bus 激活；`fwupdmgr` 仍可探测设备 |
| dnsmasq | disabled | 通用镜像保留包，但没有 AP/DHCP 配置；默认启用会与 NetworkManager 的 DNS 语义冲突，需先做网络 HIL 再单独决策 |
| upower | disabled | 无电池设备；保留包但不常驻 |
| 桌面（GDM/Plasma/SDDM） | 精简候选中移除 | 无 display-manager、无 graphical target；共享运行库仍按实际依赖保留 |

本表是**能力型默认**：Samba 文件共享与 fwupd-refresh 在 disable 之后显式重开；打印、dnsmasq、upower 和桌面保持关闭。samba-ad-dc 明确关闭，避免与 standalone smbd/nmbd 争抢端口。dnsmasq 没有 AP/DHCP 配置时启用会与 NetworkManager 的 DNS 语义冲突，因此不盲开；需要时先做网络 HIL，再从 disable-services.txt 移出并重新构建、重跑 verify-security.sh，不能只在板端 systemctl enable。

### 2.1 NPU 资源边界

`rk3568-npu.dtbo` 的 `rknpu` reserved memory 为 `0x8000000`（128 MiB），属性 `shared-dma-pool` + `reusable`。旧 2026-11-24 全并发测试在 803.7 MiB / 93.1°C 下失败，因此本能力型镜像只**烘焙 NPU 硬件栈**，不默认跑 YOLO/RKNN 业务模型，也不承诺 1 GiB 板上的 NPU+全相机+全 agent 并发。NPU 推理、温度、内存准入必须在上电 HIL 中单独测。

## 3. 静态验证

已经执行并通过：

    image/verify.sh --out <stage>
    image/verify-security.sh --image <raw> --out <log>

关键静态断言：

- `FILE_COUNT 29`、`MANIFEST_LINES 30`；
- `CAMERA_OVERLAY 1`、`NPU_OVERLAY 1`、`NPU_RKNPU2_SERVICE enabled`；
- `/etc/systemd/system/multi-user.target.wants/rknpu2.service -> /lib/systemd/system/rknpu2.service`；
- `/etc/systemd/user/sockets.target.wants/pipewire.socket`、`pipewire-pulse.socket`，`/etc/systemd/user/default.target.wants/pipewire.service`、`wireplumber.service`；verify-security 逐项输出 `AUDIO_USER_* enabled`；
- `cups.service`、`cups.socket`、`cups.path`、`cups-browsed.service` 均无启动链接；`smbd.service`、`nmbd.service` 在 `multi-user.target.wants`，`fwupd-refresh.timer` 在 `timers.target.wants`；verify-security 输出 `PRINTING_* absent`、`SERVICE_SMBD_SERVICE`、`SERVICE_NMBD_SERVICE`、`SERVICE_FWUPD_REFRESH_TIMER enabled` 和 `SERVICE_SAMBA_AD_DC absent`；
- 能力型 profile 还写入 `etc/systemd/system/{smbd,nmbd}.service.d/50-activation.conf`：`Type=simple` + `RuntimeDirectory=samba` + `RuntimeDirectoryMode=0755`。原因是 Debian Samba 4.17.12 的 `smbd/nmbd` 未链接 libsystemd、从不发送 `READY=1`，且 unit 未创建 `/run/samba`；`verify.sh` 在 `CAPABILITY_ENABLED=1` 时检查 postinst 写入，`verify-security.sh` 在 raw 上检查 drop-in 内容。**当前 fixed general-r2 artifact 已包含该修复**（QEMU state probe 实测 nmbd/smbd active）；旧 general-r2 artifact 早于修复，仅作历史；
- `DNSMASQ_WANTS absent`、`UPOWER_WANTS absent`：通用镜像仍不为省资源策略打开 dnsmasq/upower；
- `default.target -> /lib/systemd/system/multi-user.target`，无 `display-manager.service`；
- `boot/extlinux/extlinux.conf` 单行：`fdtoverlays  /boot/dtbo/radxa-zero3-radxa-camera-8m.dtbo /boot/dtbo/rk3568-npu.dtbo`。

这些是**静态**证据，不证明内核能启动、NPU 设备节点能 probe、PipeWire 能在 SSH 会话启动、音频硬件有输出。

## 4. 构建命令

    CAPABILITY_ENABLED=1 build.sh --env <env> --out <stage>
    image/apply-image.sh --image <base.img> --work-image <work.img> \
        --env <env> --overlay <stage>/overlay --no-compress --reset

`.env` 可显式写 `CAPABILITY_ENABLED=1`；即使不写，当前默认也是 1。复现旧 headless 行为必须显式写 0 并使用旧 stage 的 `disable-services.txt` / `disable-user-services.txt`。

## 5. 当前交付与候选历史

2026-12-20 当前唯一烧录候选为 D:/Radxa/final/fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.img.xz。r5 从 general-r4 raw 派生，重新构建 Gateway、stage 和 `.deb`；`claw`、`robotd` 与通用能力配置沿用已验证的 r3 payload。service profile SHA-256 为 `7e985829338dd6ac15ecec39694a88f0237a44cc8710aeff57bccd306f284630`。当前一致镜像的哈希、逐项验证和 HIL 边界见 [R5-CONSISTENCY-COMPARISON.md](../R5-CONSISTENCY-COMPARISON.md)。以下 2026-12-12 general-r2 记录是历史，不是当前烧录目标。

- stage：candidate-20261212-general-r2-samba-src-test（git_head=9c15e1183a8f220fb2e4a22416d3a0d6c4778861，dirty=38，capability_enabled=1，.deb sha256 b7baf33acf264f8c9713b68cafafd087f5dc89eb38a3a276ab7b172f6488fc65）；旧 candidate-20261212-general-r2（9cef2bb3.../dirty=37，.deb 78b1daa6...）仅作历史。
- raw：fsq-camera-20261212-general-r2.img，8,074,662,912 B，sha256 f2ca151917a6bf14e539be0c46f565fcf5dc095b79c054d481cd1d68c7b0a989；由 fsq-camera-20261211-camera.img + source-fixed capability overlay 重新 apply，并 in-place 覆盖旧 r2 raw。
- QEMU host boot（test-only kernel）：vendor kernel 缺 VIRTIO/PL011/9P，不能直接启动；独立 mainline 6.1.84 内核 + qcow2 overlay 启动本 fixed raw：BOOT_MARKER=1/PANIC_MARKER=0，serial Startup finished in 6.289s (kernel) + 1min 36.112s (userspace) = 1min 42.402s；Started claw-gateway.service/Started cups.service；Samba state probe 记录 Type=simple、ActiveState=active、SubState=running（nmbd/smbd）。旧 IPv6 诊断证据保留为历史；这是 host kernel/rootfs 验证，不是板端/厂商内核/U-Boot/HIL。
- 历史 final xz（文件已删除）：D:/Radxa/final/fsq-test-1gb-camera-20261212-general-r2.img.xz，1,625,129,784 B，sha256 37dcbb1f83656033a698322090553058c9bf39536302727c2eb45684b9fbeb4c；manifest 同目录 fsq-test-1gb-camera-20261212-general-r2.manifest.json；xz -t PASS，未烧录。
- 交叉验证：fixed stage + final manifest/xz 为 184 PASS / 0 FAIL / 0 WARN（samba-fixed-artifact/cross-validation-general-r2-fixed.md；实际值以该文件为准）。
- 镜像 rootfs 套件：fixed raw 上 IMAGE_ROOTFS_RUN_ALL_PASS；HEALTH_RC=2 是 chroot 无运行时的已知限制（samba-fixed-artifact/image-rootfs-run-all.log）。
- 总核对：verify-security.sh 输出 VERIFY_SECURITY_PASS + SAMBA_ACTIVATION_* dropin；image/verify.sh 在 fixed stage 为 RC=0；QEMU state probe 的 Type=simple/ActiveState=active 已写入 samba-fixed-artifact/。
- 静态结果：verify-security.sh 的 VERIFY_SECURITY_PASS；NPU overlay/service 与 camera overlay 同文件；音频 user wants 存在；CUPS/Samba/fwupd 服务 wants 存在；无 display-manager；verify.sh 的 capability 分支检查 smbd/nmbd activation drop-in（fixed stage 已包含）。
- 前一个 candidate-20261212-capability / fsq-camera-20261212-capability.img 只含 NPU/音频，作为更早静态候选保留，不作为当前通用候选。
- 未做：板端烧录/启动、NPU probe/推理、PipeWire 启动/音频输出、CUPS/Samba/fwupd 板端运行时、相机/Wi-Fi/BT 实机回归；QEMU host-only 启动/Samba 激活已通过，不能替代这些 HIL。

## 6. 未完成 / 上电后 HIL

- 内核启动、U-Boot overlay 合并、NPU `/dev/rknpu` probe、`rknpu2.service` 启动与 `rknn_server` 版本；
- NPU 128 MiB reserved memory 对 1 GiB 板可用内存的实际影响；
- PipeWire 在 SSH 登录会话中的启动、音频设备枚举与实际输出；
- CUPS（`cups.socket`/631 监听、`lpstat -p`）、Samba（`smbd/nmbd` active、`samba-ad-dc` inactive、共享目录访问）、fwupd（`fwupdmgr get-devices`）的运行时行为与 RSS；Samba 的 `Type=simple`+`RuntimeDirectory=samba` 源修复需在下次镜像重建后用板端/系统启动复验；
- Bluetooth 重连、Wi-Fi 关联、相机取图与旧 headless 镜像的回归；
- 最终 raw 的 `image/run-all.sh` chroot 镜像测试（需要可执行的 aarch64 环境，当前主机只能做静态/数据面检查）。
