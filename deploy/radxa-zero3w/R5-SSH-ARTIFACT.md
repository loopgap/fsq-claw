# 2026-12-18 general-r5 SSH 镜像（历史基线）

> 当前唯一交付为 [R5-HEADLESS-ARTIFACT.md](R5-HEADLESS-ARTIFACT.md)。本文记录其 pwfix2 父镜像的来源与验证，文件已按只保留一个 final 镜像的要求删除。

## 烧录文件

| 文件 | 大小 | SHA-256 |
| --- | ---: | --- |
| fsq-test-1gb-camera-20261218-general-r5-ssh.img.xz | 1,562,236,284 bytes | d64827999a98d2ebc8633a2d0a5fa8de4035913dfcfcfd77639e07206dc94060 |
| fsq-test-1gb-camera-20261218-general-r5-ssh.img.xz.sha256 | 117 bytes | 与镜像摘要一致 |

raw：8,074,662,912 bytes；SHA-256 `f378f8209af6c4ca5bb58798c7b6d7b1d7eda5d5a86e0b00fa73c4ccd5151cb7`。

```powershell
python -B deploy/radxa-zero3w/tools/check-image.py --image "D:/Radxa/final/fsq-test-1gb-camera-20261218-general-r5-ssh.img.xz"
```

下载、切片合并后的同一校验步骤见 [DISTRIBUTION.md](DISTRIBUTION.md)。

## SSH 首次登录修复（pwfix）

已烧录的旧 r5 在 `192.168.137.105` 可到 SSH 认证阶段，但 `etc/shadow` 中 `radxa` 的 `lastchg=0` 强制改密；无 TTY 时无法建 shell，强制 PTY 后 `passwd` 返回 `Authentication token manipulation error`，两次均为 `password unchanged`。

当前 final 已替换为 pwfix2：`radxa` 的 shadow 为 `lastchg=20805`（构建当天）、`min=0`、`max=99999`，密码仍为 `radxa`；同时修正 `/etc/passwd` 的 GECOS 字段，`radxa` home 为 `/home/radxa`，`claw` home 为 `/var/lib/claw-agent`。raw SHA-256 `f378f820...`，压缩 SHA-256 `d6482799...`；`e2fsck -fn` 和 `xz -t` 通过。QEMU 内已用 `radxa/radxa` 实际 SSH 登录成功，无过期提示，`HOME=/home/radxa`。**旧板必须先重刷当前 final**，不能对旧 shadow 做在线修复；重刷后无需再执行改密。

同级 `image/provision_image.py` 也已改为写构建当天 `lastchg` 并写正确 passwd GECOS 字段，防止后续镜像复发。

## 来源

r5 从 r4 raw 派生，重新构建当前工作树的 `claw-gateway`，重新生成 stage 与 `.deb`。r3 的 `claw`、`robotd` 和通用能力配置继续复用，不是本次重新编译的产物。

- HEAD：`8a2888df2f98ad81c6abde2c818e1993ffc0035e`；构建时 dirty 条目 229。
- ARM64 Gateway SHA-256：`eb8bf076089f32f63a22a7429cb93f5b737620437778f2086bd198fdb64d26ee`。
- `.deb` SHA-256：`cdd8bf3fc18358baa43122dcab6dfc35bedb11ec4b6ae54a37be867f8d25abb7`。
- 主机名：`fsq-test.local`；NetworkManager 持续重试，Avahi 发布在 `wlan0`。
- 保留 NPU、PipeWire/WirePlumber、Samba、fwupd refresh；CUPS 关闭。

## Gateway 行为

- 首选 `127.0.0.1:49271`，只监听 loopback。
- `FSQ_GATEWAY_LISTEN_STATE=/run/claw-agent/gateway-listen` 时，端口占用按 0.2/0.4/0.8/1.6 秒退避，再尝试上次成功端口与 `49272-49367`。
- 实际地址以 `0600` 文件原子发布；先绑定和同步状态文件，再接受 HTTP 连接。
- 电脑端运行 `bash deploy/radxa-zero3w/ssh/gateway-tunnel.sh`。脚本通过板端状态文件发现端口，电脑侧默认固定 `127.0.0.1:49271`。

## 验证记录

| 项目 | 结果 | 证据/边界 |
| --- | --- | --- |
| Gateway 原生 Linux 单测 | PASS | 47 个单测与 1 个 HTTP 测试。 |
| Clippy / rustfmt | PASS | 严格 Clippy 和 `cargo fmt --all -- --check`。 |
| ARM64 payload | PASS | 私有 RUNPATH、QEMU 启动自证、共享库检查。 |
| raw 静态安全 | PASS | `VERIFY_SECURITY_PASS`；loopback、状态文件、隧道权限和 CUPS profile 已核验。 |
| systemd | PASS | qcow2 overlay 中 Host/Gateway `active`，Gateway `running`，`NRestarts=0`，`49271` 状态文件 `0600`，鉴权 HTTP 200。 |
| 端口回退 | PASS | 占用 `49271` 后实际选到 `49272`，状态文件 `0600`。 |
| 隧道 | PASS | 同 `claw` UID 下直连、socat 和回退端口隧道均为 HTTP 200；先前 502 是 root 测试进程与私有 Host socket 身份不一致。 |
| 完整 guest suite | PASS | `QEMU_GUEST_SUITE_PASS`；同 UID 直连、隧道、端口回退与恢复均通过。 |
| QEMU full boot | PASS | `BOOT_MARKER=1`、`PANIC_MARKER=0`；runner 超时 124 为预期。 |
| QEMU SSH 密码登录 | PASS | `radxa/radxa` 登录成功，无强制改密；`HOME=/home/radxa`；`PasswordAuthentication yes`、`PermitRootLogin no`、`PubkeyAuthentication no`。 |
| 实板 SSH 首次登录 | RETEST PENDING | 旧 r5 的 `radxa` shadow `lastchg=0` 导致强制改密；当前 final 已修复，待重刷后实板复测。 |
| 唯一 final 镜像 | PASS | 旧镜像及 sidecar 已永久删除 27 个文件；final 仅保留 r5 `.img.xz`、`.sha256`、manifest 和 tools 清单。 |
| Radxa 实板 HIL | NOT RUN | 未烧录；冷启动、Wi-Fi 重连、mDNS、摄像头/NPU/音频和长稳需上板验证。 |

apply 的 provisioning 返回，但 WSL `sync` 曾长期阻塞，因此该步骤不标完整 PASS。完整 workspace 质量门禁、干净树和真实硬件验证未完成。

## 证据索引

以下日志位于本机仓库，不随镜像分发。路径相对本文件：

- [`../../.sisyphus/evidence/radxa-image-20261218-r5/verify-security-final.log`](../../.sisyphus/evidence/radxa-image-20261218-r5/verify-security-final.log)：`VERIFY_SECURITY_PASS`
- [`../../.sisyphus/evidence/radxa-image-20261218-r5/qemu-guest-verified-v7/`](../../.sisyphus/evidence/radxa-image-20261218-r5/qemu-guest-verified-v7/)：完整 guest suite，`QEMU_GUEST_SUITE_PASS`
- [`../../.sisyphus/evidence/radxa-image-20261218-r5/qemu-systemd-unit/`](../../.sisyphus/evidence/radxa-image-20261218-r5/qemu-systemd-unit/)：真实 systemd 状态、监听文件和 HTTP 200
- [`../../.sisyphus/evidence/radxa-image-20261218-r5/qemu-fullboot-final/`](../../.sisyphus/evidence/radxa-image-20261218-r5/qemu-fullboot-final/)：`BOOT_MARKER=1`、`PANIC_MARKER=0`
- [`../../.sisyphus/evidence/radxa-image-20261218-r5/pwfix-raw-sha256.txt`](../../.sisyphus/evidence/radxa-image-20261218-r5/pwfix-raw-sha256.txt)：pwfix raw 哈希
- [`../../.sisyphus/evidence/radxa-image-20261218-r5/pwfix-decompressed-sha256.txt`](../../.sisyphus/evidence/radxa-image-20261218-r5/pwfix-decompressed-sha256.txt)：解压流对账
- [`../../.sisyphus/evidence/radxa-image-20261218-r5/pwfix-fsck.log`](../../.sisyphus/evidence/radxa-image-20261218-r5/pwfix-fsck.log)：`e2fsck -fn` 干净
- [`../../.sisyphus/evidence/radxa-image-20261218-r5/pwfix-artifact-sizes.txt`](../../.sisyphus/evidence/radxa-image-20261218-r5/pwfix-artifact-sizes.txt)：raw/压缩大小
- [`../../.sisyphus/evidence/radxa-image-20261218-r5/qemu-ssh-postcheck.log`](../../.sisyphus/evidence/radxa-image-20261218-r5/qemu-ssh-postcheck.log)：QEMU SSH 登录后的用户、Gateway 端口、SSH 策略与 dtbo 检查
- [`../../.sisyphus/evidence/radxa-image-20261218-r5/stage-manifest.json`](../../.sisyphus/evidence/radxa-image-20261218-r5/stage-manifest.json)：stage 来源和输入哈希
- [`../../.sisyphus/evidence/radxa-image-20261218-r5/stage-final-build.log`](../../.sisyphus/evidence/radxa-image-20261218-r5/stage-final-build.log)：最终 stage 与 `.deb` 构建

最终 sha256 与 manifest 在 `D:/Radxa/final/`；证据目录不包含 Wi-Fi PSK、Gateway token 或 API key 明文。
