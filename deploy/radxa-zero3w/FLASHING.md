# Windows 11 刷写 Radxa Zero 3W 测试镜像

本文只描述把已构建好的 .img.xz 写到 TF 卡并首次启动。构建、改配置、重新打包见 [image/README.md](image/README.md) 和 [wsl/README.md](wsl/README.md)；多网络和 mDNS 细节见 [NETWORKING.md](NETWORKING.md)。

## 0. 先确认三件事

1. **卡容量**：镜像根分区约 7.2 GiB，整盘约 7.52 GiB（8.07 GB）。标称 8 GB 的卡实际可用常常只有 7.4 GiB，不够；请用 16 GB 或更大的 TF 卡。
2. **网络参数**：镜像默认只烘焙一个 NetworkManager profile：SSID=radxa-test，PSK=00000000。Windows/Android/iPhone 热点必须使用这组值；否则板子不会自动连。要换网络，改 secrets/networks.json 后重建。
3. **串口**：B1 调试串口是 ttyFIQ0，参数 1500000n8。没有串口也能靠网络 + SSH，但首次排查建议接 USB-TTL；接线按板子丝印和 Radxa 官方文档，不要凭猜测接 5V。

## 1. 文件清单

| 文件 | 用途 |
| --- | --- |
| D:\Radxa\final\fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.img.xz | 当前最终 TF 卡镜像 |
| D:\Radxa\final\fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.img.xz.sha256 | SHA-256 校验 |
| D:\Radxa\final\fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.manifest.json | 来源、service profile 和验证清单 |
| D:\Radxa\final\fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.tools.txt | 调试工具包清单 |
| deploy/radxa-zero3w/tools/rufus-4.16.exe | 本机 Rufus，二进制不入 git |
| deploy/radxa-zero3w/tools/check-image.py | 刷前校验 |
| deploy/radxa-zero3w/tools/open-rufus.py | 校验后打开 Rufus |

当前压缩镜像 1,551,380,940 bytes；SHA-256 `c1c24ce986c803f30f3d9abc81049bf5d78212e0073b53e55c773f101cf8a078`。这是 lean 变体：仅不烘焙 tests/board 诊断脚本；Microduck/robotd/ONNX/模型保留，测试资产经 SSH 注入。实板已重刷上一版 lean final（`77b94914…`）并逐字节验证；当前 netwatch final 新增的 watchdog/camera helper 与 unit 已在 `192.168.137.86` 安装并哈希一致，整盘尚未重刷 `c1c24…`。`D:/Radxa/final` 只有 headless 精简镜像及三个 sidecar。旧镜像已删除，不在本机 final 保留归档。当前来源、哈希和测试边界见 [R5-HEADLESS-ARTIFACT.md](R5-HEADLESS-ARTIFACT.md)。

## 2. 刷前校验（必做）

在仓库根目录：

    python -B deploy/radxa-zero3w/tools/check-image.py --image "D:/Radxa/final/fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.img.xz"

期望最后一行是 OK: SHA256 matches。如果报 SHA256 mismatch，不要刷，重新下载/重新构建。

也可以手工：

    Get-FileHash D:\Radxa\final\fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.img.xz -Algorithm SHA256
    Get-Content D:\Radxa\final\fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.img.xz.sha256

两者必须一致。

## 3. 准备网络

### 3.1 Windows 移动热点

1. 设置 → 网络和 Internet → 移动热点；
2. 打开“移动热点”；
3. 把 SSID 设为 radxa-test，密码设为 00000000（与镜像内的规范测试 profile 一致）；
4. 频段优先 2.4 GHz（兼容性最好；5 GHz 也可以，但先排除兼容问题）。

当前镜像是固定测试网络：SSID radxa-test，密码 00000000。它不是生产凭据；如果热点必须用别的值，改 secrets/networks.json 后重建镜像。镜像内 profile 设置 `autoconnect-retries=0`，因此热点晚于板子启动时会持续重试；仍要保证 SSID/PSK、信道和射频状态正确。

### 3.2 普通路由器 / Android / iPhone

如果要使用别的 SSID/PSK，改 secrets/networks.json 后重建镜像。iPhone 个人热点只能由手机开启，板子不能主动打开；兼容性差时在 iPhone 开“最大兼容性”。

这是隔离测试网络，不要用公司/家庭主网络密码；测试完关闭热点。

## 4. Rufus 写卡

### 4.1 打开 Rufus

    python -B deploy/radxa-zero3w/tools/open-rufus.py --image "D:/Radxa/final/fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.img.xz"

它会先跑 SHA256 校验，再打开 Rufus；不会自动选盘、不会自动开始写。手工启动也可以：

- 本地：deploy/radxa-zero3w/tools/rufus-4.16.exe
- 官方下载页：<https://rufus.ie/zh/>
- 官方项目：<https://github.com/pbatard/rufus>

### 4.2 Rufus 参数

1. **设备/Device**：选 TF 卡读卡器。核对容量；不要选系统盘、移动硬盘或 USB 安装盘。
2. **引导类型/Boot selection**：选 D:\Radxa\final\fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.img.xz。Rufus 支持压缩磁盘镜像；如弹出 ISO/DD 模式，选 DD/raw。
3. 如果 Rufus 仍显示分区类型/目标系统（通常只在 ISO 模式出现），选 GPT + UEFI；DD/raw 模式下这些项灰显是正常的。
4. 文件系统/簇大小保持自动值；这是整盘 raw 写入，不是普通文件复制。
5. START → 确认清空该设备 → 等待完成。
6. 完成后 CLOSE；在 Windows 资源管理器里“安全删除硬件”弹出读卡器。

不要在写完后用 Windows 格式化这张卡；也不要往里复制文件。

如果 Rufus 版本无法识别 .xz，先在 WSL 解压成 raw .img，再选 .img 写入；解压会产生约 7.5 GiB 临时文件，写完后删除：

    xz -dc /mnt/d/Radxa/final/fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.img.xz > /mnt/d/Radxa/final/fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.img

不要同时长期保留 .img 和 .xz。

## 5. 首次启动

1. 断电插卡，接 USB-C 供电（建议 5V/2A 以上，别用劣质线）。
2. 如果要看串口：USB-TTL 接板子调试 UART，串口工具设 1500000 8N1；B1 控制台是 ttyFIQ0。
3. 上电。首次启动会执行 config 分区的 /config/before.txt：
   - 保留/补齐 radxa 账户；
   - resize_root 扩展 rootfs；
   - regenerate_ssh_hostkey 生成该板主机密钥；
   - disable systemd-networkd / rsetup；
   - 移除 rsetup-config-first-boot。
   不会调用 connect_wi-fi，因此不会创建重复 Wi-Fi profile。
4. 首次启动可能较慢，等待串口出现登录提示或热点里出现板子；不要频繁断电。
5. 确认扩容：

    df -h /
    lsblk

根分区应接近 TF 卡容量，而不是 7.2 GiB。

## 6. 连接板子

### 6.1 先看 DHCP 客户端

Windows 移动热点页面或路由器客户端列表应能看到板子。板子的 IP 由该网络 DHCP 分配，镜像不硬编码固定 IP。记下 IP，或者在同一 LAN 用 mDNS。

Windows 上：

    Test-NetConnection fsq-test.local -Port 22
    # 先按 SSH.md 配置别名、核对设备指纹
    ssh zero3

当前 headless final 继承 pwfix2 账户修复：账号密码仍为 `radxa`，`/etc/shadow` 的 `lastchg=20805`、`min=0`、`max=99999`，不会再强制首次改密；`/etc/passwd` 的 GECOS 已修正，`radxa` home 为 `/home/radxa`。QEMU 内已实际用 `radxa/radxa` SSH 登录通过。**已烧录的旧 r5 必须重刷当前 final**；旧板上的在线改密会失败（`Authentication token manipulation error`）。重刷后直接登录，不需要再执行 `passwd`。

Gateway 首启按板子实际 DHCP 私有地址生成 HTTPS 配置和板端证书，不绑定 `.25` 等固定地址。电脑访问 `https://fsq-test.local:8443`；mDNS 不可用时使用 `https://<实际DHCP地址>:8443`。浏览器会提示自签证书，应只在此前核对该板证书指纹后信任，不能信任来自其他板子的同名证书。

可用 `sudo cat /run/claw-agent/gateway-listen` 核对当前监听。DHCP 地址变化时 dispatcher 会停止旧 Gateway、更新地址及证书，再启动新 Gateway；到期前由每日 timer 续期。不要手工复制证书、修改固定地址或删除 Host 运行状态。

旧 loopback 隧道工具不用于当前 LAN HTTPS 访问；不要用它绕过证书和地址校验。

SSH 连接必须遵循 [密码连接与部署规范](SSH.md)，别名模板见 [ssh/config.snippet](ssh/config.snippet)。

如果 .local 解析失败：

    # 先把已确认 DHCP 地址填入 config.snippet 的 radxa-ip HostName
    ssh radxa-ip

先用 IP 验证 SSH 是否正常，不要把“mDNS 解析失败”直接判定成“SSH 服务没起来”。Windows 的 mDNS/Bonjour 支持、防火墙和组播都会影响名称解析；见 [NETWORKING.md](NETWORKING.md)。

首次连接和刷机后的指纹登记按 [SSH.md](SSH.md) 操作：通过可信控制台核对完整指纹后再确认。指纹冲突立即停止，不因刚刷机就删除 known_hosts 或跳过检查。

当前镜像强制只允许密码登录，公钥认证已关闭；不要添加 authorized_keys。

### 6.2 没有网络时用串口

串口登录同样用 radxa / radxa。登录后：

    nmcli device status
    nmcli connection show
    nmcli -t -f NAME,DEVICE,STATE,ACTIVE connection show
    nmcli device wifi list
    ip -4 addr show
    systemctl is-active NetworkManager avahi-daemon avahi-conflict-check ssh
    journalctl -u NetworkManager -u avahi-daemon -b --no-pager | tail -100

不要在板上长期手改 profile；要改 SSID/PSK 就改 secrets/networks.json 后重建，否则镜像不再是可复现基线。

### 6.3 SSH 不通：先排除主机 Mobile Hotspot 客户端丢失

2026-12-12 凌晨实测：板子持续供电、未重启（SSH 恢复后 `uptime=9:13` 连续），但 Windows 事件日志出现 `WLAN-AutoConfig` Id=11004、`Microsoft Wi-Fi Direct Virtual Adapter #2`、SSID `radxa-test` 的“无线安全功能已停止”；随后板子 `ping` 100% loss、SSH 超时，而 Windows 热点仍显示 `On`、`clients=0`。在主机侧停止/启动 Mobile Hotspot 后，ping 3/3、SSH 恢复，三个服务仍 active。

排查顺序：

1. 先看 Windows 移动热点页面的客户端数；若 `clients=0` 但热点为 `On`，优先在主机侧关闭再打开热点，不要在板上改 NetworkManager。
2. 可用 `deploy/radxa-zero3w/tests/host/recover-mobile-hotspot.ps1`（Windows PowerShell 5.1）循环热点；脚本只在 `clients=0` 时动作，不会重启板子。
3. 只有热点恢复后仍不通，才按 6.1/6.2 检查 IP、SSH 服务与串口；不要把这次事件记为板端 SSH 故障，也不要因此重烧镜像。

本机热点 SSID/PSK、板端镜像的固定测试网络见 6.1；该恢复动作不改变板端网络配置，也不属于“网络加固”。

## 7. 上板验收

SSH 登录后：

    hostname
    ip -4 addr show
    nmcli -t -f NAME,DEVICE,STATE,ACTIVE connection show
    avahi-resolve -n "$(hostname).local"
    avahi-browse -rt _ssh._tcp
    systemctl is-active ssh NetworkManager avahi-daemon avahi-conflict-check wifi-country claw-host claw-gateway robotd
    systemctl --no-pager --full status robotd claw-host claw-gateway | sed -n '1,80p'
    /opt/fsq-claw/bin/claw --version
    /opt/fsq-claw/bin/robotd --version
    free -m
    df -h /

期望：

- NetworkManager 有一个活动 Wi-Fi profile；IP 来自 DHCP；
- avahi-resolve 返回本机当前地址；avahi-browse 能看到 _ssh._tcp；
- ssh、NetworkManager、avahi-daemon、avahi-conflict-check、claw-host、claw-gateway、robotd 为 active；
- claw 0.1.0、robotd 0.18.4；
- free -m 的 total 约 1 GiB；根分区已扩展到卡容量。

注意：wifi-country 在没有 Wi-Fi 硬件/没有 iw 的极端情况下可能失败；先看 journalctl -u wifi-country，不要把它的失败误判成整机失败。

### 7.1 MIPI 摄像头（Radxa 8M 219 / IMX219）

r5 已烘焙摄像头和 NPU overlay，启动配置中的 `fdtoverlays` 指向 `radxa-zero3-radxa-camera-8m.dtbo` 与 `rk3568-npu.dtbo`。直接接 MIPI 摄像头后不要再手工 `rsetup enable_overlays`；先确认 `/boot/extlinux/extlinux.conf` 的 `fdtoverlays` 行存在。若使用更早的 0a0c 基线，才需要手工启用 Radxa 8M 219 overlay。

重启后确认：

    dmesg | grep -i imx219
    v4l2-ctl --list-devices
    ls -l /dev/video* /dev/media*
    systemctl is-active rkaiq_3A
    sh /opt/fsq-claw/tests/camera-preflight.sh

实测结果（2026-11-21）：`imx219 2-0010` Model ID 0x0219，`rkisp_mainpath` 生成 `/dev/video0`，`rkaiq_3A` active，`camera-preflight.sh` PASS。640×480、1280×720、1920×1080、3280×2464 均能抓取，约 19.35–19.46 fps；GStreamer 1080p30 会因 sensor/ISP 上限约 21 fps 而 `not-negotiated`，请用 `framerate=20/1`。

`lsusb` 只有 root hub 是正常的，MIPI 摄像头不是 USB 设备。USB 摄像头才需要检查 USB-A/数据线/有源 hub。

NPU/通用服务边界：历史 0a0c/r2 镜像的 `npu@fde40000` 为 `disabled`，`/dev/rknpu` 不存在，不能用 CPU ONNX 结果冒充 NPU。历史 2026-12-12 的 `fsq-camera-20261212-general-r2.img` 已删除；它只做过静态验证，不能当作 r5 实板 NPU 结果。r5 已烘焙 `rk3568-npu.dtbo` 与 camera overlay，并静态启用 `rknpu2.service`、PipeWire/wireplumber 用户 wants、CUPS/Samba/fwupd-refresh；上电后需用 `dmesg | grep -i rknpu`、`systemctl status rknpu2`、`rknn_server` 版本和一次显式推理确认，另测 `systemctl status cups smbd nmbd`、`samba-ad-dc inactive` 与 `fwupdmgr get-devices`；NPU+全相机+agent 全速并发仍有 2026-11-24 的 803.7 MiB/93.1°C 失败记录，不能默认全速。

## 8. 服务与端口

| 服务 | 作用 | 检查 |
| --- | --- | --- |
| ssh.service | 远程登录，22/tcp | ss -lntp | grep :22 |
| NetworkManager | Wi-Fi/DHCP | nmcli |
| avahi-daemon | mDNS fsq-test.local | systemctl status avahi-daemon |
| avahi-conflict-check | 名称冲突检查 | systemctl status avahi-conflict-check |
| wifi-country.service | iw reg set CN | systemctl status wifi-country |
| robotd.service | Microduck fake daemon | systemctl status robotd |
| claw-host.service | Claw headless host | systemctl status claw-host |
| claw-gateway.service | LAN HTTPS Gateway，实际 DHCP 地址的 8443 端口 | cat /run/claw-agent/gateway-listen |

gateway 的 `/v1/runtime` 需要 `Authorization: Bearer <FSQ_GATEWAY_TOKEN>`；无 token 返回 401 是正常的鉴权拒绝，不是服务故障。token 在 `/etc/fsq-claw/gateway.env`，不要把它写进命令历史或截图。

本镜像的 robotd 固定为：

    /opt/fsq-claw/bin/robotd --fake --no-policy --socket /run/robotd.sock --agent-socket /run/robotd-agent.sock

这是测试用 fake 模式，不是物理机器人控制，也不是安全急停。

## 9. 常见问题

### 9.1 Rufus 写完后板子不启动

- 确认写的是 .img.xz 的 DD/raw 模式，不是把压缩包当文件复制；
- 换一张 16 GB 卡排除容量/坏卡；
- 接串口看是否有输出；没有输出先查供电和卡座；
- 重新用 Rufus 写一次，写前再跑 check-image.py。

### 9.2 有串口输出但 SSH 连不上

    ip -4 addr
    nmcli device status
    nmcli connection show
    journalctl -u NetworkManager -b --no-pager | tail -100

常见原因：热点 SSID/PSK 不在 profile 列表；手机热点未开/休眠；路由器客户端隔离；首次启动未完成；防火墙。

### 9.3 能 ping 通但 fsq-test.local 不解析

    nslookup fsq-test.local
    Test-NetConnection <实际IP> -Port 22
    # 先把已确认 DHCP 地址填入 radxa-ip 别名
    ssh radxa-ip

如果 IP SSH 正常，问题在 mDNS 客户端/防火墙/组播，不是 SSH 本身。Windows 可安装可信 Bonjour/mDNS 解析器，或改用 IP；不要用普通 DNS 查询失败断定板子没起来。

### 9.4 claw-host 反复重启或 API 报错

    systemctl status claw-host -l --no-pager
    journalctl -u claw-host -b --no-pager | tail -100
    sed -n '1,80p' /opt/fsq-claw/config/config.toml

当前 AGENT_API_KEY 是占位/测试值，DeepSeek 请求可能失败；需要真实测试 key 时重建镜像。

### 9.5 robotd 起不来

    systemctl status robotd -l --no-pager
    journalctl -u robotd -b --no-pager | tail -100
    /opt/fsq-claw/bin/robotd --version
    ldd /opt/fsq-claw/bin/robotd

B1 是 glibc 2.36；robotd 必须用 glibc <= 2.31 的构建环境产出。GLIBC_2.3x not found 说明用错构建机。

更多排障见 [TROUBLESHOOTING.md](TROUBLESHOOTING.md)。

## 10. 重刷与回滚

- 重刷：Rufus 重新选同一镜像，确认清空卡；不需要先格式化。
- 回滚：本机旧压缩镜像已永久删除，当前没有可直接回刷的上一版文件。需要回滚时从父 raw 或对应 stage 重建，并使用该版本的 `.deb`、manifest 和哈希；不要伪造成当前 r5 哈希。分发归档见 [DISTRIBUTION.md](DISTRIBUTION.md)。
- 不要用 dd 直接写 Windows 物理盘；不要按盘符猜 PhysicalDriveN。

## 11. 构建与改配置

不要在板上改完再当作镜像基线。正确路径：

1. 复制 image/networks.example.json 为 $HOME/radxa/secrets/networks.json，替换真实 SSID/PSK；
2. 复制 image/test-image.env.example 为 $HOME/radxa/secrets/test-image.env，设置 BOARD_HOSTNAME、NETWORKS_FILE、SSH；
3. WSL 内 build.sh → verify.sh；
4. rsdk install 写入工作镜像；
5. 实机验证 Wi-Fi/DHCP/Avahi/SSH；
6. pack-image.sh 压缩，更新 SHA256。
