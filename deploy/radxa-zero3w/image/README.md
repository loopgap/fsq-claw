# Radxa Zero 3W 测试镜像构建层

> 刷写、首启、SSH/串口验收见 [../FLASHING.md](../FLASHING.md)；总览和当前交付物见 [../README.md](../README.md)；跨平台网络见 [../NETWORKING.md](../NETWORKING.md)；能力覆盖与未完成项见 [../tests/CAPABILITY-MATRIX.md](../tests/CAPABILITY-MATRIX.md)。

本目录负责测试镜像的静态配置、包内容和构建入口。目标不是量产安全基线，而是把可确定的配置烘焙进 img，让首启网络与密钥在板端生成，并让构建失败时明确失败。

## 1. 边界

| 内容 | 位置 |
| --- | --- |
| 镜像构建源、模板、overlay、package | deploy/radxa-zero3w/image/ |
| 板卡事实和运行脚本 | deploy/radxa-zero3w/ |
| 构建工作区、B1 原镜像、RSDK、缓存、真实密钥 | WSL ~/radxa/ |
| Windows 烧录交接 | D:\Radxa\（不是构建区） |

本目录不提交：

- `image/out/` 中生成的 overlay、.deb、manifest；`image/overlay/` 是受版本控制的静态输入；
- 真实 test-image.env、networks.json；
- 任何 .img、.img.xz、apt/pip 缓存；CPU ONNX runtime wheel 原位本地保留并精确忽略，pickup/pet 模型及夹具纳入 Git，获取与校验见 [assets/README.md](../assets/README.md)。

## 2. 输入

build.sh 需要：

1. --env 指向 0600 的 test-image.env，模板见 test-image.env.example；
2. NETWORKS_FILE 指向 0600 的 networks.json，且必须在 $WORKDIR/secrets/ 下；
3. deploy/radxa-zero3w/payload/bundle/ 已由 stage-payload.sh 生成；
4. 可选 payload/bundle/bin/robotd，以及对应 runtime 资产；
5. payload/board/ 中的板端脚本。

构建不会读取仓库内的真实 Wi-Fi 配置。networks.example.json 只有占位值。

构建前在 `deploy/radxa-zero3w/` 执行 `sha256sum --check SHA256SUMS`，核对六项固定输入。该检查验证已登记字节，不代替镜像 staging 验证、设备启动或硬件验收。

## 3. Wi-Fi profile 生成

模板/实现：

- render_networks.py：结构化 JSON -> NetworkManager keyfile；
- networks.example.json：默认单网络 radxa-test / 00000000 的示例；结构仍支持多个；
- templates/sshd_config.tmpl：SSH 策略；
- templates/avahi-daemon.conf.tmpl：Avahi 主机名/接口；
- templates/ssh.service.tmpl：_ssh._tcp / 22；
- overlay/usr/local/sbin/fsq-avahi-conflict-check：名称冲突检查；冲突时停止 service 与 socket，避免 socket 再次拉起；
- overlay/etc/systemd/system/avahi-conflict-check.service：oneshot 单元。

渲染器规则：

- 每个 profile 独立 connection.id / 确定性 UUID；
- autoconnect、autoconnect-priority、autoconnect-retries=0（热点晚启动/短暂消失时持续重试）；
- ipv4.method 只允许 auto；IPv6 可 disabled/ignore/dhcp/link-local/auto；
- 默认路由可用 default_route=false 关闭；
- SSID/PSK 中的空格、Unicode、引号、分号、#、反斜杠按 keyfile 规则引用/转义；
- 同名连接、重复 SSID、open、manual IPv4、非法 priority 全部 fail-closed；
- 文件写入 0600；不打印 PSK。

示例真实文件：

    ~/radxa/secrets/networks.json
    ~/radxa/secrets/test-image.env

test-image.env 中：

    BOARD_HOSTNAME=fsq-test
    NETWORKS_FILE=$HOME/radxa/secrets/networks.json
    AVAHI_INTERFACES=wlan0
    SSH_PASSWORD_AUTH=yes

## 4. Avahi 集成

B1 自带 avahi-daemon，但没有 avahi-utils。为避免板端联网下载：

- image/offline/avahi-utils_0.8-10+deb12u1_arm64.deb 保存 Debian 12 arm64 包；
- build.sh 用 dpkg-deb -x 解包到 overlay；
- postinst 不嵌套调用 dpkg（rsdk 安装期间 dpkg 锁已被外层持有）；
- 渲染后的 Avahi 主配置放在 /usr/lib/fsq-test-image/avahi-daemon.conf，由 postinst 复制到 /etc/avahi/avahi-daemon.conf，避免与 avahi-daemon 包的文件冲突；
- postinst enable avahi-daemon 和 avahi-conflict-check；
- NetworkManager-wait-online.service 被 disable（不 mask），网络不可用不阻塞 Linux 启动。

Avahi 只发布 wlan0（AVAHI_INTERFACES）；Gateway 在首启选择一块具有直连 RFC1918 地址的物理接口，使用 `8443` HTTPS。实际地址记录在 `/run/claw-agent/gateway-listen`。`fsq-lan-gateway-setup.service` 在 Gateway 前生成板端证书，NetworkManager dispatcher 在地址变化时重绑；每日 refresh timer 在到期前续期。共享 raw 不包含 TLS 私钥或固定 DHCP 地址。

## 5. SSH

- B1 没有现成普通用户；postinst 预创建 radxa；
- PasswordAuthentication 固定 yes；
- PubkeyAuthentication no；不安装 authorized_keys；
- PermitRootLogin no；
- radxa NOPASSWD sudo，test-only；
- 安装时 ssh-keygen -A；首次启动保留官方 regenerate_ssh_hostkey；
- 目标别名 zero3 -> fsq-test.local，模板见 ../ssh/config.snippet。

## 6. 运行时/调试工具层

镜像不包含编译器、Rust/Cargo 或包管理器，但保留上板排障和 Microduck FakeIo 验证所需的工具：

| 类别 | 工具 |
| --- | --- |
| 调试 | gdb、gdbserver、strace；linux-perf 因版本不匹配未纳入 |
| 网络 | tcpdump、iperf3、ethtool、bind9-dnsutils、socat、netcat-openbsd、net-tools |
| 存储/服务 | sqlite3、rsync、sysstat（默认关闭定时器） |
| 串口/机器人 | minicom、python3-serial、can-utils |
| 终端/文件 | screen、vim-tiny、zip、unzip |

已经由官方 B1 提供、不重复安装：curl、jq、iw、usbutils、i2c-tools、v4l-utils、tmux、htop、lsof、psmisc、less、file、nano。

清单在 tools.list。安装脚本是 install-tools.sh，必须在 `rsdk install` 之后运行：

    sudo image/install-tools.sh --image <work.img>

它只接受 apt 包名，拒绝 gcc、g++、make、cargo、rustc、build-essential；不把编译器带进板端。因为 B1 的 KDE/DKMS 包对 gcc/libc6-dev 有依赖，当前不强行卸载官方编译器，避免连带删除内核包；这条优化需要单独做依赖审计，不能直接 `apt purge`。

Microduck 测试已经放进镜像：

    /opt/fsq-claw/tests/test_fake_socket.py
    /opt/fsq-claw/tests/test_api47_seeded.py
    /opt/fsq-claw/tests/test_onnx_models.py
    /opt/fsq-claw/tests/preflight-dependencies.sh
    /opt/fsq-claw/tests/real-board-network.sh
    /opt/fsq-claw/models/pickup_detector.onnx
    /opt/fsq-claw/models/pet_detect.onnx

FakeIo 测试可在板上直接运行：

    python3 -B /opt/fsq-claw/tests/test_fake_socket.py /opt/fsq-claw/bin/robotd

CPU ONNX 运行时使用真实的 aarch64 ONNX Runtime 1.32.0，模型测试使用上游 pickup fixture 的 50x63 输入；它不包含摄像头、YOLO duck_detect、RKNN 模型或 mediad。基础镜像已带 rknn runtime/librknnrt/rknn_server；NPU test image 已通过 driver v0.9.8、rknn_server 2.3.0 和 rknnlite 推理（20 次 198.62 ms）。历史 0a0c 镜像未启用 NPU；2026-12-12 起新构建默认使用能力型 profile（见 [CAPABILITY-PROFILE.md](CAPABILITY-PROFILE.md)），NPU overlay 与 rknpu2.service 会启用，但不内置业务 RKNN/YOLO 模型：

    python3 -B /opt/fsq-claw/tests/test_onnx_models.py

## 6.1 能力型镜像与 headless 兼容策略

严格安全集只 mask：

    accounts-daemon.service
    drkonqi-coredump-processor@.service

disable-units.txt、unmask-units.txt、disable-services.txt 和 disable-user-services.txt 仍是 postinst 与 provision_image.py 共用的保守基线清单。

`CAPABILITY_ENABLED=1`（当前默认）时，provision_image.py 在保守 disable 之后重新启用非桌面硬件/媒体/通用服务能力：

- NPU：保持 `rk3568-npu.dtbo` 与 camera overlay 同一 `fdtoverlays` 行，启用 `rknpu2.service`；overlay 自带 128 MiB shared DMA reserved memory；
- 音频：建立 `pipewire.socket`、`pipewire-pulse.socket`、`pipewire.service`、`wireplumber.service` 的全局 user wants，不依赖图形会话；
- 保留 NetworkManager/wpa_supplicant、Bluetooth/hciattach、Avahi、SSH、claw-host、claw-gateway、robotd、wifi-country、zramswap、udisks2、rkaiq、串口控制台；
- 通用能力：重开 Samba 文件共享（`smbd.service`、`nmbd.service`；`samba-ad-dc` 关闭，避免 standalone 与 AD DC 端口竞争）及 fwupd 刷新（`fwupd-refresh.timer`；`fwupd.service` 无 `[Install]`，由 D-Bus 激活）；CUPS 打印服务保持关闭，不创建 `cups.service`、`cups.socket`、`cups.path` 或 `cups-browsed.service` 的启动链接。并为 `smbd`/`nmbd` 写入 `50-activation.conf`（`Type=simple` + `RuntimeDirectory=samba`），因为 Debian Samba 4.17.12 不发送 systemd `READY=1` 且 unit 不创建 `/run/samba`。

`CAPABILITY_ENABLED=0` 时回到旧 headless 行为：`rknpu2.service` 保持 disabled，PipeWire/wireplumber 用户 wants 被移除，Samba/fwupd 也保持 disabled；`samba-ad-dc` 按旧策略保留 base enabled，只有能力型 profile 会显式移除它。`disable-services.txt` 仍包含 `rknpu2`、音频、打印和这些通用服务，目的是让 postinst/provision 的保守基线可审计；能力型 profile 在 disable 之后只显式重开 NPU、音频、Samba 和 fwupd，不启用 CUPS。

只保留 dnsmasq、upower 关闭：dnsmasq 在没有 AP/DHCP 配置时会与 NetworkManager 的 DNS 语义冲突，需先做网络 HIL；upower 对应无电池设备。桌面 GDM/Plasma/SDDM 始终关闭，`default.target=multi-user.target`，没有 `display-manager.service`。

gdm3/sddm/lightdm、apt-daily 定时器和 NetworkManager-wait-online 只 disable、不 mask。unmask-units.txt 会先修复旧版激进 mask，确保重新安装后不会残留。unit mask 不是删包；资源收益以实机 RSS/available 为准，不能用 unit 数推算。能力型边界和未验证项见 [CAPABILITY-PROFILE.md](CAPABILITY-PROFILE.md)。

## 7. 构建流程

build.sh 只做 staging：

1. 校验 env、NETWORKS_FILE 权限/路径、payload、架构、目录边界；
2. 渲染 Wi-Fi profile 到 overlay（默认一个 radxa-test）；
3. 复制 bundle、skills、board、systemd unit；
4. 解包离线 avahi-utils；
5. 渲染 SSH、Avahi、gateway、claw 配置；
6. 生成 provision.env 和 postinst 所需的包；
7. 把 CPU ONNX runtime/模型、Microduck fake-socket/API 47/ONNX 测试、板端网络测试和 camera-preflight.sh 放进 /opt/fsq-claw/；
8. dpkg-deb --root-owner-group 打 arm64 .deb；
9. 写 manifest.json。

`apply-image.sh` 的 `provision_image.py` 路径和 `rsdk install` 的 postinst 都会启用 `radxa-zero3-radxa-camera-8m.dtbo`（Radxa 8M 219 / IMX219）：把 `.dtbo.disabled` 改名，并在 `/boot/extlinux/extlinux.conf` 的 `fdtdir` 后插入 `fdtoverlays`。`CAPABILITY_ENABLED=1` 时还会把 `rk3568-npu.dtbo` 追加到同一行并启用 `rknpu2.service`；`CAPABILITY_ENABLED=0` 时只新增 camera overlay。两者都不改内核。provision 末尾还会重建 `/opt/fsq-claw/FILE-COUNT.txt` 与 `MANIFEST-sha256.txt`（overlay 可能带 bundle 的 7 文件清单），并删除旧 work image 残留的 `tests/__pycache__`，否则会得到“清单条数与实际文件数不一致”的假失败。

当前 headless 精简交付基于已验证 r5（2026-12-18）；它烘焙摄像头与 NPU overlay，并重新构建 Gateway、stage 和 `.deb`。静态检查、QEMU guest suite、真实 systemd 和最终镜像哈希通过；实板 HIL 已于 2026-12-20 通过。完整交付事实见 [../R5-HEADLESS-ARTIFACT.md](../R5-HEADLESS-ARTIFACT.md)。以下早期 camera/general-r2 记录仅作历史，不是当前候选。

历史：2026-12-12 通用能力型 fixed 静态候选 fsq-camera-20261212-general-r2.img（8,074,662,912 B，sha256 f2ca151917a6bf14e539be0c46f565fcf5dc095b79c054d481cd1d68c7b0a989）使用同一 camera raw 重新 apply `CAPABILITY_ENABLED=1` stage；宿主 QEMU fullboot 与 Samba state probe 通过，但实板未烧录/未启动，对应 final 已删除。能力边界见 [CAPABILITY-PROFILE.md](CAPABILITY-PROFILE.md) 和 [../R2-FIXED-ARTIFACT.md](../R2-FIXED-ARTIFACT.md)。

它不修改 B1 镜像。写入镜像后再安装运行时/调试工具层：

    rsdk install <work.img> <out>/fsq-test-image_0.1.0_arm64.deb
    sudo image/install-tools.sh --image <work.img>
    image/pack-image.sh --work-image <work.img> --out <image.img.xz>

`install-tools.sh` 在构建主机联网下载 Debian 12 arm64 包并写入工作镜像；板端不执行 apt/pip/网络安装。它默认删除 apt lists 以控制镜像体积，并生成 `<work.img>.tools.txt` 版本清单。

安装后检查：

    rsdk chroot <work.img> systemctl is-enabled ssh NetworkManager avahi-daemon avahi-conflict-check
    # 或挂载 rootfs 检查 /etc/NetworkManager/system-connections 和 /config/before.txt

### 快速迭代

    build.sh --workdir "$HOME/radxa" --env "$HOME/radxa/secrets/test-image.env" \
      --out "$HOME/radxa/image-out/current" --force
    verify.sh --out "$HOME/radxa/image-out/current"

    apply-image.sh --image "$HOME/radxa/work/b1.img" \
      --work-image "$HOME/radxa/work/fsq-b1-work.img" \
      --env "$HOME/radxa/secrets/test-image.env" \
      --overlay "$HOME/radxa/image-out/current/overlay" \
      --no-compress

固定 `image-out/current` 和最终镜像路径，使用 `--force` 覆盖；不要为每次构建保留时间戳副本。未加 `--force` 时脚本仍 fail-closed，避免误覆盖。

默认构建是 lean 测试镜像：`ROBOTD_REQUIRED=1`、`BAKE_TEST_ASSETS=0`，保留 Microduck/robotd、models、ONNX wheel、skills；不携带 tests/board 诊断脚本。测试脚本通过 SSH 从仓库注入；需要复现完整诊断镜像时显式传 `BAKE_TEST_ASSETS=1`。镜像还包含 `fsq-network-watchdog.timer`（30 秒周期；仅在 `disconnected/unavailable/unknown/asleep` 时尝试恢复，`connected/connecting` 不动作；未做真实断网注入，避免验证时丢失 SSH）和 `fsq-camera-snapshot`（IMX219 `exposure=4095,gain=8192` 抓拍）。边界见 [../AGENT-IMAGE-BOUNDARY.md](../AGENT-IMAGE-BOUNDARY.md)。

后续只改配置时，复用 work image；只有候选通过静态检查后才 pack-image.sh。apply-image.sh 会把 before.txt 复制到 config 分区，并解包 avahi-utils、复制 Avahi 配置、enable 单元；它不自动安装工具层，使用它时仍需在之后运行 `sudo image/install-tools.sh --image <work.img>`。

## 7.1 保守 headless 精简

`apply-headless-slim.sh --image <work.img>` 对已应用完整 overlay 的**工作副本**执行保守精简，不修改输入基础镜像。它只处理 `headless-slim-packages.list` 中经过依赖闭包审计的桌面/浏览器包，以及 `/usr/share/locale` 中非中英文目录。`headless-slim-expected.list` 记录 apt 应移除的完整集合，`verify-headless-slim.sh` 逐项验证，禁止用 autoremove 扩大删除范围。

```bash
cp --reflink=auto <verified-base.img> <work.img>
image/apply-headless-slim.sh --image <work.img>
image/verify-headless-slim.sh <work.img>
image/verify-security.sh --image <work.img> --out <security.log>
# lean 镜像（不烘焙 tests/robotd）：
IMAGE_VARIANT=lean image/verify-security.sh --image <work.img> --out <security.log>
```

保留编译器、内核头文件/DKMS、固件、工具箱、文档、ONNX/GStreamer 系统依赖、相机/NPU、PipeWire/WirePlumber、OpenCV/VTK、CUPS 包和字体；ONNX Python wheel、模型和 fixture 属于测试资产，默认走 SSH 注入。CUPS 仍不启用。删除 Chromium/Firefox 不影响远程浏览器访问 Gateway 前端、SSH/串口或常规命令行调试；仅失去板端本地浏览器、GUI 和 Chromium 自动化/硬件解码测试，必要时可重新安装。共享 Qt/GStreamer/WebKit 运行库只要仍被保留组件依赖，就不因桌面删除而扩大移除。

网站托管不依赖桌面：`claw-gateway` 内嵌 Skydive 静态页；也可运行 `python3 -m http.server <port> --bind <LAN_IP>` 提供纯静态站点。非 loopback 的 Gateway 监听必须配置带访问 IP/主机名 SAN 的 HTTPS 证书，详见 [../SKYDIVE-CONSOLE.md](../SKYDIVE-CONSOLE.md)。

## 8. 验证

    image/verify.sh --out <stage>
    python3 -m unittest discover -s tests -p 'test_network_render.py' -v
    bash tests/test-network-contract.sh

verify.sh 检查：profile 0600、id/uuid/ssid/psk、优先级、重复 SSID、Avahi XML、冲突单元、SSH 策略、firstboot 文本、包内容、shell/Python 语法。它不挂载镜像，也不声称启动或无线成功。

### `verify-security.sh`

`verify-security.sh` 是只读的**原始镜像安全面**检查，需要 root 和 loop 设备；它挂载 p3，不写镜像：

```bash
sudo image/verify-security.sh --image /path/to/work.img --out /tmp/image-security.log
```

检查 FILE-COUNT/MANIFEST、claw-host/gateway/robotd enabled、camera overlay、NPU overlay 与 `rknpu2.service` 的一致性（有 NPU overlay 时 service 必须 enabled；无 overlay 时 unit 必须不存在）、capability 镜像的 PipeWire/wireplumber user wants、CUPS 启动链接缺席、Samba/fwupd 启动链接、`default.target=multi-user.target` 且无 display-manager、`30-boot-permit.conf` 的 `memory` 路径、无 TLS PEM、无 RAUC/SWUpdate/OSTree/RPM-OSTree/Mender、`memory/logs/tmp` 为空且 `restart-budget.json` 未生成。输出 `VERIFY_SECURITY_PASS` 才返回 0；`fwupd` 存在但无设备是当前镜像的静态事实，不算失败。该脚本同样**不证明镜像可启动、NPU probe 或音频输出**。

本轮额外校验：`FSQ_RESOURCE_PROFILE` 只允许 `diagnostic`、`full`、`restricted`；`claw-host.service.d/30-boot-permit.conf` 必须存在并指向 `/var/lib/claw-agent/memory`；`rsetup-aic8800-reset@ttyS1.service` 的 status 2 容错和 rsetup 后移除 instance 的 drop-in 必须存在；`rsetup-hciattach@ttyS1.service` 必须独立 enable，不能只依赖 reset 的 Wants（否则第二启动 hci0 不启动）。`build.sh` 对非法值 fail-closed，避免再次把 `minimal` 写进 gateway。

`claw` 必须以 `--features headless` 构建；不带该 feature 的 CLI 没有 `serve`，即使 restart-permit 正常也不能作为 Host。发布前须在目标环境运行 `claw serve --help`，并保留兼容 glibc 的 sysroot。当前实板修复使用 `8a2888d` 快照与 headless feature，含跨启动 wall-clock 预算计算。

## 9. 运行产物清单

payload/bundle 已包含：

- bin/claw
- bin/claw-gateway
- bin/robotd（aarch64，glibc 2.31 构建，兼容 B1 的 2.36）
- lib/claw/{libgcc_s,libsqlite3}（不捆绑旧 glibc）
- config/config.example.toml
- docs/monitor-contract.md

本目录补齐：config/config.toml、skills、board、systemd units、env、SSH、NetworkManager、Avahi、journald。

1 GiB 远程视觉档内置 CPU ONNX Runtime 1.32.0 和 pickup/pet 模型，用于输入/输出契约模拟；YOLO duck_detect、RKNN 模型、mediad 和 policy 模型仍不内置，robotd 以 --fake --no-policy 运行，避免 OOM 和伪造能力。基础镜像已带 rknn runtime/librknnrt/rknn_server；NPU test image 已通过 rknnlite 推理，默认 0a0c 镜像仍未启用 NPU。MIPI IMX219 摄像头通过 `radxa-zero3-radxa-camera-8m.dtbo` 启用；当前只有 V4L2 采集，没有图像检测模型。

## 10. Test-only 声明

以下只允许隔离测试：

- radxa/radxa 密码 SSH；
- radxa NOPASSWD sudo；
- 测试 Wi-Fi PSK、API key、gateway token 烘焙在镜像内；
- fake robotd 和 --no-policy；
- SSH_PASSWORD_AUTH 固定 yes；公钥认证关闭。

量产前必须改为 per-device 密钥、首启生成、独立网络和配置工具。
