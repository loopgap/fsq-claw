# general-r2 fixed artifact（2026-12-12）

状态：**HOST-QEMU PASS / BOARD PARTIAL（fixed stage 包原地升级 + 板端服务补测，非 fresh first boot）/ FLASH NOT_RUN / HIL PARTIAL**；不标 VERIFIED。

## 身份

- stage：`candidate-20261212-general-r2-samba-src-test`
- git_head：`9c15e1183a8f220fb2e4a22416d3a0d6c4778861`，dirty=38
- capability_enabled：1
- `.deb` sha256：`b7baf33acf264f8c9713b68cafafd087f5dc89eb38a3a276ab7b172f6488fc65`
- raw：`fsq-camera-20261212-general-r2.img`，8,074,662,912 B，sha256 `f2ca151917a6bf14e539be0c46f565fcf5dc095b79c054d481cd1d68c7b0a989`
- final xz：`D:\Radxa\final\fsq-test-1gb-camera-20261212-general-r2.img.xz`，1,625,129,784 B，sha256 `37dcbb1f83656033a698322090553058c9bf39536302727c2eb45684b9fbeb4c`
- manifest：`fsq-test-1gb-camera-20261212-general-r2.manifest.json`
- 说明：该 xz 是 **in-place 覆盖**旧的 general-r2 产物；旧 raw/final 的 hash 记录保留在历史证据中，不再对应磁盘上的当前文件。

## 源修复

Samba 的 `smbd.service`/`nmbd.service` 在 capability 模式写入
`/etc/systemd/system/{smbd,nmbd}.service.d/50-activation.conf`：

```ini
[Service]
Type=simple
RuntimeDirectory=samba
RuntimeDirectoryMode=0755
```

原因：Debian Samba 4.17.12 的二进制未链接 libsystemd，不发送 `READY=1`；unit 也不创建 `/run/samba`。
修复同时存在于 `provision_image.py`、`packages/fsq-test-image/DEBIAN/postinst`、`verify.sh`、`verify-security.sh`，由 `CAPABILITY_ENABLED=1` 保护。

## 验证

- stage build：`BUILD_RC=0`；`verify.sh: static checks passed`（RC=0）；cap0 回归 stage `BUILD_RC=0`/`VERIFY_RC=0`。
- apply：`APPLY_RC=0`；raw 大小/哈希如上；`claw manifest refreshed: count=29 lines=30`。
- `verify-security.sh`：`VERIFY_SECURITY_PASS`，`SAMBA_ACTIVATION_SMBD_SERVICE=dropin`，`SAMBA_ACTIVATION_NMBD_SERVICE=dropin`，`FILE_COUNT 29`，`NPU_OVERLAY 1`。
- image rootfs suite：`IMAGE_ROOTFS_RUN_ALL_PASS`（`IMAGE_ROOTFS_RUN_ALL_DONE`）。
- QEMU fullboot（fixed raw，test-only mainline 6.1.84 `CONFIG_IPV6=y`）：判定 PASS（`BOOT_MARKER=1`/`PANIC_MARKER=0`；harness 在 login 后 240s 超时结束），serial `Startup finished in 6.289s (kernel) + 1min 36.112s (userspace) = 1min 42.402s`；`Started claw-gateway.service`/`Started cups.service`；无 panic。
- QEMU Samba state probe（同一 fixed raw 的临时副本，额外 timer 只读打印状态）：`Type=simple`、`ActiveState=active`、`SubState=running`，`nmbd` Main PID 340、`smbd` Main PID 364 及工作进程 398/399 均存在；`SAMBA_DEBUG_DONE`。这不是交付镜像里额外的 unit，只是宿主诊断副本。
- 交叉验证：`cross_validate.py` 结果 **184 PASS / 0 FAIL / 0 WARN**，见 `samba-fixed-artifact/cross-validation-general-r2-fixed.md`。
- 最终完整性：`e2fsck -fn` 只读检查 `FSCK_RC=0`；`xz -t`/`check-image.py` `XZ_T_RC=0`/`CHECK_IMAGE_RC=0`；最终证据审计 `30 PASS / 0 FAIL`（`samba-fixed-artifact/final-audit-fixed/audit.out`）。
- 2026-12-13 00:07 板子已上电，`192.168.137.181:22` 密码认证可达；但当时仍是旧 `22d01d5` 镜像（`/opt/fsq-claw/FILE-COUNT.txt`=30，Samba drop-in 不存在），不是 fixed artifact 首启。只读基线见 [`board-online-20261213/README.md`](../../.sisyphus/evidence/deploy-22d01d5-20261211/round-20261212-general-r2/board-online-20261213/README.md)；板端瞬态验证 smbd/nmbd 与 CUPS 均可 `Type=simple`/active，445/631 开放。
- 2026-12-13 01:08 起在同一旧板上原地安装 fixed stage `.deb` 并重启（先备份 `/opt/fsq-claw`、`/etc/systemd`、`/boot` overlays、`/etc/samba`+`/etc/cups`）：`DPKG_RC=0`；重启后 `smbd`/`nmbd`/`cups`/`rknpu2` active，TCP 445/139、UDP 137/138、CUPS 631 监听，health 8/8 PASS（`--data-root /var/lib/claw-agent-v5/runtime`），camera 5 帧 PASS。证据 [`board-fixed-install-20261213/README.md`](../../.sisyphus/evidence/deploy-22d01d5-20261211/round-20261212-general-r2/board-fixed-install-20261213/README.md)。这是旧镜像的 in-place package upgrade，不是 fresh fixed-image first boot；fixed 首启仍需刷 final xz。
- 2026-12-13 02:06-02:26 又在该旧板做服务补测并两次 reboot：Samba 认证账户 + `[homes] read only=no` 后 Windows 写/读 PASS（两次重启后仍 PASS）；音频 persistent WirePlumber profile + 用户 `fsq-hdmi-profile.service` + linger，第二次重启后 HDMI sink 出现（真实可听输出未验证）；BT 解除 `bt_default` soft-block + 重建 `rsetup-hciattach@ttyS1` 后 hci0 `UP RUNNING`（AIC8820，7C:E7:12:05:F7:85），`bluetoothctl scan on` 发现设备（pairing/连接未测），并启用 `fsq-bt-init.service`。证据 [`board-service-probes-20261213/README.md`](../../.sisyphus/evidence/deploy-22d01d5-20261211/round-20261212-general-r2/board-service-probes-20261213/README.md)（29 个文件）；boot_id `303bb08d...`/`fd941d35...`；第二次重启后 health 8/8 PASS（`--data-root /var/lib/claw-agent-v5/runtime`，`CLAW_PROBE_BIN=/opt/fsq-claw/bin/claw`）。仍不是 fresh fixed-image first boot。

## 边界

QEMU 只证明 host test kernel + 真实 rootfs + systemd userspace 启动与 Samba systemd 激活；
**不证明**厂商内核可 QEMU 启动、U-Boot/overlay、板端首启、NPU、摄像头、音频、Wi-Fi/BT、CUPS/Samba 板端文件共享或 HIL。2026-12-13 的板端服务补测只覆盖 Samba 认证写读、音频 sink 持久化、BT hci0/scan；音频可听输出、BT pairing、NPU 推理和 full HIL 仍未验证。
板子 192.168.137.181 已在线并完成 fixed stage 包原地升级；但 final xz 未烧录、未首启，fresh-image HIL 仍未完成。整体状态仍为 **BLOCKED/未烧录**，不能标 VERIFIED。
