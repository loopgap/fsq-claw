# Radxa Zero 3W 测试镜像排障手册

适用于 [1 GiB 测试镜像](FLASHING.md)。先按“症状 → 三条命令”缩小范围；不要在没有证据时重刷或改板端配置。

> 当前镜像默认单测试 Wi-Fi（radxa-test / 00000000）+ DHCP + mDNS；下文的 192.168.137.10 只是旧的固定 IP 示例。请优先按 [NETWORKING.md](NETWORKING.md) 用实际 DHCP 地址或 fsq-test.local 排障。

## 0. 先收集这组证据

SSH 或串口登录后：

```sh
date
hostname
uname -a
cat /etc/radxa-release 2>/dev/null || cat /etc/os-release
ip -4 addr show
nmcli -t -f NAME,DEVICE,STATE connection show --active
systemctl --failed --no-pager
free -m
df -h /
```

有串口时同时保留完整启动日志：

```sh
journalctl -b -o short-precise --no-pager > /tmp/boot.log
```

## 1. 快速分诊表

| 症状 | 先看 | 常见根因 |
| --- | --- | --- |
| 上电无串口输出 | 供电、卡、Rufus 模式 | 卡未按 raw/DD 写入；卡容量不足；供电不稳 |
| 串口有输出但无 SSH | `ip -4 addr`、`nmcli` | SSID/PSK 不在 profile；热点未开/隔离；DHCP 失败 |
| SSH 提示 host key 冲突 | 停止连接，按 [SSH.md](SSH.md) 经可信控制台核对指纹 | 同 IP 换过板子/重刷过系统，也可能是身份异常 |
| 登录后根分区仍 7.2 GiB | `df -h /`、`journalctl -u rsetup` | 首启 resize 未完成/失败 |
| `claw-host` 红字/重启 | `journalctl -u claw-host` | API key 占位符；配置/权限问题 |
| `robotd` 起不来 | `ldd`、`journalctl -u robotd` | 构建 glibc 过新；二进制缺失/权限 |
| Gateway 端口不通 | `cat /run/claw-agent/gateway-listen`、`ss -lntp`、`systemctl status claw-gateway` | gateway 未起；实际端口漂移；token/env 文件错误 |
| 内存吃紧/OOM | `free -m`、`systemd-cgtop` | 1 GiB 上跑本地视觉；slice 限制被改动 |
| Wi-Fi 很慢/断 | `iw reg get`、`nmcli` | 监管域、2.4/5 GHz、热点省电 |

## 2. 启动与 TF 卡

### 2.1 完全没有串口输出

1. 确认 TF 卡是 **16 GB 或更大**；8 GB 标称卡实际容量可能小于镜像。
2. 确认 Rufus 选择的是 **GPT + UEFI**，镜像是 `.img.xz` 的 **DD/raw** 模式。
3. 重新校验镜像：

   ```text
   python -B deploy/radxa-zero3w/tools/check-image.py --image "D:/Radxa/final/fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.img.xz"
   ```

4. 换卡、换读卡器、换 USB-C 线/电源；不要用仅数据线或劣质供电。
5. 串口接线按板子丝印；参数 **1500000 8N1**，控制台 `ttyFIQ0`。不要接 5V 到 UART。

### 2.2 首启很慢或反复重启

首次启动要扩展 rootfs，7.2 GiB 写满整张卡会花时间；大卡更慢。先等 2–5 分钟，看串口是否还在推进。不要连续断电。

检查：

```sh
systemctl status rsetup --no-pager
journalctl -u rsetup -b --no-pager | tail -100
ls -l /config/before.txt
df -h /
```

正常首启后 `/config/before.txt` 应被 rsetup 消费并删除；如果它还在，说明首启脚本没有执行完。不要手改 `before.txt` 后重启当作修复，先保留日志。

## 3. 网络

### 3.1 板子没有加入任何已保存网络

```sh
nmcli device status
nmcli connection show
nmcli -t -f NAME,DEVICE,STATE,ACTIVE connection show
nmcli -f GENERAL.STATE,GENERAL.CONNECTION,IP4.ADDRESS device show wlan0
journalctl -u NetworkManager -b --no-pager | tail -120
```

确认：

- 热点/路由器已打开，且 SSID/PSK 与 secrets/networks.json 中某个 profile 一致；
- 板子从该网络获得 DHCP 地址（不一定再是 192.168.137.10）；
- 没有另一个同名 SSID 的含糊 profile；
- 手机热点没有休眠/客户端隔离。

手动拉起指定 profile：

```sh
nmcli -t -f NAME connection show
sudo nmcli connection up "<profile-name>"
ip -4 addr show wlan0
```

如果手动能连、自动不能，检查该 profile：

```sh
nmcli -f connection.autoconnect,connection.autoconnect-priority,connection.autoconnect-retries connection show "<profile-name>"
```

### 3.2 想临时换 Wi-Fi

只用于排障，不作为镜像基线：

```sh
sudo nmcli device wifi list
sudo nmcli device wifi connect "<SSID>" password "<PSK>"
```

长期配置必须改 secrets/networks.json 后重建；否则下次刷机又回到旧值。临时 nmcli 连接只用于排障。

### 3.3 监管域

```sh
iw reg get
systemctl status wifi-country --no-pager
journalctl -u wifi-country -b --no-pager
```

镜像默认 `CN`。如果所在地区不同，改 `WIFI_COUNTRY` 重建；不要在生产环境随意改监管域。

### 3.4 能连 IP，但 fsq-test.local 不解析

先在板子上确认发布端，再查客户端/组播：

```sh
hostname
avahi-resolve -n "$(hostname).local"
avahi-browse -rt _ssh._tcp
systemctl status avahi-daemon avahi-conflict-check --no-pager
journalctl -u avahi-daemon -u avahi-conflict-check -b --no-pager | tail -100
```

如果板子能 resolve，而 Windows/手机不能：检查客户端 mDNS/Bonjour、UDP 5353、客户端隔离和“局域网权限”。先用实际 DHCP IP SSH，确认 SSH 本身正常；不要用普通 DNS 查询失败判定 SSH 故障。

如果 `journalctl -t fsq-avahi` 出现 host-name collision，说明同网有另一块板也用 fsq-test.local；改 BOARD_HOSTNAME 后重建，或隔离网络。

## 4. SSH

### 4.1 连接命令

```text
ssh zero3
# 名称解析失败时用实际 DHCP 地址
ssh radxa-ip
```

`zero3` / `radxa-ip` 必须先按 [密码连接规范](SSH.md) 配置并填写已确认地址。测试镜像的既有默认密码见镜像说明；登录密码只在终端提示中输入，禁用公钥认证。首次或变更指纹须经可信控制台核对。

### 4.2 host key 冲突

```text
# 停止连接，通过串口/物理控制台读取完整指纹：
sudo ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub -E sha256
```

按 [设备身份核对步骤](SSH.md) 验证后，才精确更新对应 known_hosts 记录。不要关闭 `StrictHostKeyChecking`、自动删除旧记录或接受未核对的新指纹。

### 4.3 密码被拒/账号锁定

串口登录后：

```sh
getent passwd radxa
passwd -S radxa
sudo journalctl -u ssh -b --no-pager | tail -80
```

镜像由 postinst 创建 `radxa`，密码 `radxa`；如果密码被改过，重新刷机比在板上猜更可靠。

## 5. systemd 服务

### 5.1 先看失败单元

```sh
systemctl --failed --no-pager
systemctl status ssh NetworkManager avahi-daemon avahi-conflict-check wifi-country claw-host claw-gateway robotd --no-pager
```

### 5.2 `claw-host`

```sh
systemctl cat claw-host
systemctl show claw-host -p ExecStart -p User -p Group -p Slice
journalctl -u claw-host -b --no-pager | tail -120
ls -ld /var/lib/claw-agent /run/claw-agent
```

注意：

- `claw-host` 用 `claw` 用户运行；
- 它在 `claw-agent.slice` 内，1 GiB 板限制 512M；
- 当前 `AGENT_API_KEY` 是占位符，DeepSeek 调用会失败，但进程本身可以正常启动；
- 如果配置里出现未替换的 `${...}`，说明镜像构建/渲染有问题，重新构建，不要手改；
- 若日志出现 `restart budget exhausted`：旧实现会把上一 boot 的 attempt 按新 boot uptime 计算，重启后误判为 0 秒；含 wall-clock 修复的镜像已通过两次 attempt + 旧 wall clock 冷启动验证。旧卡不要靠反复 restart 绕过，应换修复镜像；当前 `/var/lib/claw-agent/memory/control/restart-budget.json` 是预算状态，不要手工伪造或删除来“修复”生产问题。

### 5.3 `claw-gateway`

```sh
systemctl cat claw-gateway
cat /etc/fsq-claw/gateway.env
cat /run/claw-agent/gateway-listen
ss -lntp | grep -E ':492[7-9][0-9]|:493[0-6][0-9]'
journalctl -u claw-gateway -b --no-pager | tail -120
```

`gateway.env` 权限是 `0640 root:claw`。首选 `127.0.0.1:49271`，占用时回退到 `49272-49367`，实际地址写在 `/run/claw-agent/gateway-listen`。不要用固定 `8080` 判断 Gateway 是否工作。当前 `FSQ_GATEWAY_TOKEN` 是测试占位符；测试 HTTP 时用文件里的值，不要把真实 token 写进 shell history。

### 5.4 `robotd`

```sh
systemctl cat robotd
systemctl status robotd -l --no-pager
journalctl -u robotd -b --no-pager | tail -120
/opt/fsq-claw/bin/robotd --version
ldd /opt/fsq-claw/bin/robotd
ls -l /run/robotd.sock /run/robotd-agent.sock
```

本镜像固定 `--fake --no-policy`。如果二进制报 `GLIBC_2.3x not found`，说明构建机 glibc 太新；用 glibc <= 2.31 的交叉环境重打，不要换板子。

### 5.5 摄像头未出现

先判断接口，不要直接改内核参数：

```sh
lsusb
ls -l /dev/video* /dev/media*
printf 'radxa\n' | sudo -S -p '' dmesg | grep -iE 'usb|uvc|csi|isp|sensor|imx219'
ls /sys/bus/i2c/devices
sh /opt/fsq-claw/tests/camera-preflight.sh
```

**Radxa 8M 219（IMX219）MIPI：**

B1 的 overlay 默认是 `*.dtbo.disabled`；未启用时 `mipi-csi2`/`rkisp` 为 disabled，I2C 没有 `2-0010`，不会出现 `/dev/video0`。执行：

```sh
printf 'radxa\n' | sudo -S -p '' rsetup enable_overlays \
  /boot/dtbo/radxa-zero3-radxa-camera-8m.dtbo.disabled
sudo reboot
```

重启后应看到 `imx219 2-0010: Model ID 0x0219`、`rkisp_mainpath`、`/dev/media0`、`/dev/video0`，`rkaiq_3A` active；`camera-preflight.sh` 应 PASS。

- 没有 `imx219`、I2C 没有 `2-0010`：先查 FPC 方向/接触/供电和 overlay 是否真的启用。
- 有 `/dev/video*` 但没有 GStreamer 输出：看 `v4l2-ctl --list-formats-ext` 和 `dmesg`，不要先假定 1080p30；本机 IMX219 实测约 19.4 fps，1080p30 会 `not-negotiated`，用 20/1。
- `camera-preflight.sh` 退出 2 且输出 `NO_CAMERA` 表示没有设备，不是通过。

**USB 摄像头：** `lsusb` 只有 `1d6b:` root hub 表示没有枚举。优先换 USB-A 数据口、确认不是只充电线、必要时用有源 hub；USB-C 口要确认 host/OTG 供电。

当前 2026-11-21 实机：启用 `radxa-zero3-radxa-camera-8m.dtbo` 后 IMX219 正常，`camera-preflight` PASS；640×480 到 3280×2464 均能抓取，约 19.4 fps。0a0c 镜像本身未内置 overlay，需按上面的命令启用或使用重新构建的新镜像。

### 5.6 Wi-Fi 热点消失后不自动重连

先看板端是否还活着，再看 AP 是否真的在 beacon：

```sh
uptime
nmcli device status
nmcli -f connection.autoconnect,connection.autoconnect-retries,802-11-wireless.ssid connection show radxa-test
printf 'radxa\n' | sudo -S -p '' journalctl -u NetworkManager -b --no-pager | tail -120
printf 'radxa\n' | sudo -S -p '' journalctl -u wpa_supplicant -b --no-pager | tail -80
```

2026-11-21 的实例：22:26:41 `wpa_supplicant` 收到热点 BSSID `9a:5f:41:db:c4:73` 的 `reason=1` 断开；22:26:56 NetworkManager 报 `link timed out` / `ssid-not-found`；板子 uptime 持续增长，证明没有断电。23:04:06 同一 BSSID、2437 MHz/ch6 重新出现后，NetworkManager 自动完成关联、4-way 和 DHCP。`autoconnect-retries=0` 在 nmcli 显示为 `0 (forever)`；这不是密码或 AIC8800 固件错误。

如果确认热点正在广播但板子仍不连：

```sh
nmcli device wifi rescan
nmcli connection up radxa-test
```

仍然失败再查 `iw dev wlan0 link`、`rfkill list` 和串口 dmesg；不要在未取证前改 SSID/PSK 或重烧镜像。

### 5.7 NPU 没有 /dev/rknpu

先查三件事：

    cat /proc/device-tree/npu@fde40000/status
    cat /sys/kernel/debug/rknpu/version
    dmesg | grep -iE 'rknpu|npu_irq|fde40000'

默认镜像的 NPU 节点是 disabled，rk3568-npu-enable.dtbo 被改名为 .disabled；这不是硬件缺失。

**注意：/dev/rknpu 不是唯一判据。** 2026-11-24 的 NPU test image 使用 v0.9.8 驱动，实际通过 DRM 的 card1/renderD129 工作，/dev/rknpu 仍不存在；只要 dmesg 初始化无 can't request region / IRQ npu_irq not found，debugfs version 可读，rknnlite 能 load/init，就已经可用。

2026-11-21 的原 vendor overlay 只改 status，reg 0x10000 与 fde4b000.iommu 重叠，且缺 interrupt-names，所以会报：

    RKNPU fde40000.npu: can't request region for resource [mem 0xfde40000-0xfde4ffff]
    RKNPU fde40000.npu: error -ENXIO: IRQ npu_irq not found

修正版 rk3568-npu-test.dtbo：

- reg = <0xfde40000 0xb000>，避开 IOMMU；
- interrupt-names = "npu_irq"；
- 保留 128 MiB CMA。

2026-11-24 实机结果：

    /proc/device-tree/npu@fde40000/status = okay
    /sys/kernel/debug/rknpu/version = RKNPU driver: v0.9.8
    /dev/dri/card1 + renderD129 存在
    devfreq cur_freq = 600000000
    rknpu2.service active，rknn_server 2.3.0
    rknnlite load=0, init=0
    YOLOv8n 20 次 189.33/198.62/206.14 ms；300 次 avg 200.33 ms、max 311.13 ms
    300 次压力峰值 73.3 °C，MemAvailable 最低 377 MiB，无 OOM/NPU fault

RK3566 调 rknnlite 时不要传 core_mask：

    r.init_runtime()  # 正确；init 0
    # r.init_runtime(core_mask=RKNNLite.NPU_CORE_0)  # RK3566 不支持，init -1

如果看到旧报错，说明还在用只改 status 的 rk3568-npu-enable.dtbo，不是 test overlay；换 overlay 后重启，不要继续追 /dev/rknpu。

NPU 默认开启会预留 128 MiB CMA（CmaTotal 144 MiB），1 GiB 板 MemTotal 约 973 MiB；这是下一版 A 类镜像项，最终仍需 camera + NPU + CPU 混合热验收。

恢复默认（仅当确实要关闭 NPU）：

    sudo cp -a /boot/extlinux/extlinux.conf.pre-npu /boot/extlinux/extlinux.conf
    sudo mv /boot/dtbo/rk3568-npu-test.dtbo /boot/dtbo/rk3568-npu-test.dtbo.disabled
    sudo reboot

## 6. 内存与 1 GiB 边界

```sh
free -m
systemd-cgtop -b -n1 | head -20
systemctl status claw-agent.slice --no-pager
systemctl show robotd -p MemoryMax -p MemoryCurrent
```

预期：

- 总内存约 1 GiB；
- `claw-agent.slice` 上限 512M；
- `robotd` 上限 256M；
- 默认镜像没有本地 ONNX/RKNN 视觉进程；NPU test image 运行 rknn_server 时，看到 rknn_server 属正常。

如果看到 `rknn_server`/`librknnrt`，说明是已启用 NPU 的 test image，不是旧镜像；`onnxruntime` 仍只用于 CPU 契约测试。

## 7. 日志与证据

一次收集：

```sh
mkdir -p /tmp/radxa-evidence
{
  date
  uname -a
  cat /etc/os-release
  ip -4 addr
  nmcli -t -f NAME,DEVICE,STATE connection show --active
  systemctl --failed --no-pager
  systemctl status ssh NetworkManager avahi-daemon avahi-conflict-check wifi-country claw-host claw-gateway robotd --no-pager
  free -m
  df -h /
  journalctl -b --no-pager
} > /tmp/radxa-evidence/summary.txt 2>&1
```

需要带回 Windows 时：

```text
scp -r radxa-ip:/tmp/radxa-evidence .sisyphus/evidence/
```

`radxa-ip` 须先按 [密码连接规范](SSH.md) 配置并核对目标。证据只用于排障；不要把它提交到仓库，里面可能含 token、SSID、日志路径。

## 8. WSL 构建侧排障

### 8.1 `rsdk: command not found`

```sh
ls -l /usr/local/bin/rsdk
readlink -f /usr/local/bin/rsdk
```

应为 `/home/radxa/radxa/rsdk/src/bin/rsdk`。如果 WSL 重建过，按 [wsl/README.md](wsl/README.md) 重新建软链。

### 8.2 `rsdk install` 报 read-only / 找不到 rootfs

通常是旧的 loop/device-mapper 残留。先看：

```sh
losetup -a
dmsetup ls
mount | grep -E 'b1|tmp\.'
```

确认没有旧镜像挂载后再重试；不要在不确认设备归属时 `dmsetup remove` 或 `losetup -d`，Docker 也使用 loop 设备。

### 8.3 robotd `GLIBC_2.39 not found`

Ubuntu 24.04 直接编译会引用 2.39；B1 是 2.36。用 glibc 2.31 的 Debian bullseye builder 交叉构建，并检查：

```sh
aarch64-linux-gnu-objdump -T robotd | grep GLIBC_ | sort -u | tail
```

### 8.4 磁盘空间

```sh
df -h / /mnt/d
du -sh ~/radxa/*
```

工作镜像、stage、旧 payload 归档都会占空间；确认不是当前候选后再删。不要删除 `~/radxa/rsdk` 和最终 `.img.xz`。

## 9. 仍然无法定位时

带上以下信息再问：

- 镜像 SHA256；
- 板子内存档位（本镜像目标 1 GiB）；
- Rufus 版本和写卡模式（GPT/UEFI、DD）；
- 串口启动日志最后 100 行；
- `systemctl --failed` 和 `journalctl -u <unit> -b`；
- 是否改过 `test-image.env`，以及改了什么（不要贴真实 key/token）。

不要提供真实 API key、Wi-Fi 密码或 gateway token 的明文；用占位符替换。
