# 单测试 Wi-Fi、mDNS 与跨平台接入

本页只描述 **Radxa Zero 3W 测试镜像** 的网络行为。它复用 NetworkManager、Avahi、OpenSSH，不启动自定义扫描守护进程，也不引入第二套发现协议。

> 2026-11-30 已在 fsq-test + Windows 11 Mobile Hotspot 真机完成一轮断连诊断（§9）；Android/iPhone 手机兼容性仍未实测，标 **NOT_TESTED**，不能凭 API 存在就宣称通过。

## 1. 设计边界

- 默认只烘焙一个规范测试 profile（SSID=radxa-test，PSK=00000000）；构建器仍支持在需要时配置多个独立 profile；
- profile 由结构化 JSON 在构建时生成，源文件只放在 WSL 的 ~/radxa/secrets/；
- 默认 ipv4.method=auto，不把 Windows/Android/iPhone 热点的 DHCP 地址写死；
- connection.autoconnect=yes、connection.autoconnect-retries=0；单 profile 直接尝试，多 profile 时由 NetworkManager 选择；0 表示热点晚启动或短暂消失时持续重试，不依赖重启或手工 `nmcli connection up`；
- 不自动连接未加入清单的开放 Wi-Fi；
- 不用脚本强制断开当前正常连接去追更高优先级网络；
- Avahi 只在 AVAHI_INTERFACES（默认 wlan0）发布；
- 系统主机名与 Avahi 主机名都来自 BOARD_HOSTNAME，默认 fsq-test，发布名 fsq-test.local；
- DNS-SD 只发布实际存在的 SSH：_ssh._tcp / 22。

## 2. 配置格式

示例：[networks.example.json](image/networks.example.json)。真实文件：

    ~/radxa/secrets/networks.json       # 0600，真实 SSID/PSK，不进 Git
    ~/radxa/secrets/test-image.env      # 0600，指向上面的文件

最小结构：

    {
      "networks": [
        {
          "name": "radxa-test",
          "ssid": "radxa-test",
          "security": "wpa-psk",
          "psk": "00000000",
          "autoconnect": true,
          "priority": 100,
          "ipv4": { "method": "auto" },
          "ipv6": { "method": "auto" },
          "default_route": true
        }
      ]
    }

字段约束：

| 字段 | 说明 |
| --- | --- |
| name | 唯一连接名，写入 connection.id 和文件名 slug |
| ssid | 1..32 UTF-8 字节；空格、Unicode、引号会按 keyfile 规则转义 |
| security | wpa-psk 或 sae；拒绝 open |
| psk | 8..63 字节；构建日志不打印 |
| autoconnect | 默认 true；false 时保留但不由 NM 自动选 |
| priority | 0..999；越大越优先，仅是候选顺序，不是强制即时切换 |
| ipv4.method | 只接受 auto |
| ipv6.method | auto / disabled / ignore / dhcp / link-local |
| default_route | false 时写 never-default=true |

构建器会**拒绝同名连接、重复 SSID、开放网络、手动 IPv4 和非法优先级**。同名 SSID 的不同密码/认证类型会产生不可预测的选择，因此不生成含糊配置，直接报错。

默认测试 profile：

| 网络 | SSID / PSK | 优先级 |
| --- | --- | ---: |
| 测试热点（Windows/Android/iPhone 都可以） | radxa-test / 00000000 | 100 |

这里只保留一个 profile，避免同一个测试环境里多个热点互相抢连接。确实需要多个网络时，可以在 secrets/networks.json 里追加；NetworkManager 会按自身规则选择，不要把它解释为“新网络一出现就立刻切换”。

### 2.1 开机重试语义

渲染器固定写入：

```ini
[connection]
autoconnect=true
autoconnect-retries=0
```

`autoconnect-retries=0` 表示 NetworkManager 在自动激活失败后持续重试，直到 profile 被禁用、射频被关闭、设备消失或热点出现。它解决“板子先启动、热点后打开”和“热点短暂消失后恢复”的场景，不等同于无限成功地保证连接：SSID/PSK 不匹配、信道被监管域禁止、`wlan0` 不存在、rfkill 阻断或驱动未加载仍会失败。

重试是有限资源消耗：错误 PSK 会持续扫描和记录失败日志。排障时先检查 `journalctl -u NetworkManager -u wpa_supplicant`，不要用反复重启代替。

## 3. Avahi 与 DNS-SD

镜像中的关键文件：

- /etc/avahi/avahi-daemon.conf：host-name=fsq-test、allow-interfaces=wlan0、关闭 wide-area/reflector；
- /etc/avahi/services/ssh.service：_ssh._tcp、端口 22；
- /usr/local/sbin/fsq-avahi-conflict-check：一次性检查 fsq-test.local 是否解析到本机；发现冲突时记录日志并停止 Avahi，避免继续提供含糊名称；
- avahi-conflict-check.service：上述检查的 oneshot 单元。

Avahi 的配置由构建器从 templates/avahi-daemon.conf.tmpl 渲染，但**不直接打包覆盖** /etc/avahi/avahi-daemon.conf，因为该文件属于 avahi-daemon 包，dpkg 不允许跨包覆盖。构建把渲染结果放到 /usr/lib/fsq-test-image/avahi-daemon.conf，由 postinst 复制到目标路径。

avahi-utils 不在 B1 基础镜像中。仓库在 image/offline/ 保存了 Debian 12 arm64 的 avahi-utils .deb；构建时用 dpkg-deb -x 解包到 rootfs，**不在 postinst 里嵌套调用 dpkg**（rsdk 安装时 dpkg 锁已被外层持有）。

### 名称冲突

两块板在同一 LAN 都使用 fsq-test 时，Avahi 自身可能临时重命名。avahi-conflict-check 会检测并停止发布，但：

- 这不能把两块板变成两个可用名称；
- 必须改其中一块的 BOARD_HOSTNAME 并重建，或隔离网络；
- 不要依赖自动 <name>-2.local 作为稳定地址。

### mDNS 的边界

- mDNS 是链路本地组播发现，不保证跨子网；
- 客户端必须支持 mDNS/Bonjour；Windows 是否解析 .local 取决于是安装/启用了 mDNS 解析器；
- 组播被阻断时，SSH 本身仍可用，但 .local 名称发现会失败；
- 任何“所有手机都能用域名访问”的说法都需要逐客户端实测，不能从协议存在推导。

## 4. Windows 11

前提：Windows 移动热点已开启，SSID/PSK 为 radxa-test / 00000000；板子已连接。

Windows 客户端按 [密码连接与部署规范](SSH.md) 核对并登记设备指纹，再使用完整的 [ssh/config.snippet](ssh/config.snippet)。只允许密码与 keyboard-interactive，公钥认证关闭。

检查：

    Test-NetConnection fsq-test.local -Port 22
    ssh zero3

`ssh zero3` 默认走密码认证，会提示输入 `radxa` 的密码；OpenSSH 配置不能直接存明文密码。mDNS 负责把名称解析到当前 DHCP 地址，不改变 SSH 认证方式。

如果名称解析失败：

1. 先在 Windows 热点页面/路由器里看板子的 DHCP 地址；
2. 把已确认的 DHCP 地址填入 `radxa-ip` 别名后运行 `ssh radxa-ip`，或使用 [固定参数直连](SSH.md)；
3. 不要把“mDNS 解析失败”直接判定为“SSH 服务没起来”；
4. 如果要继续用名称，安装/启用可信的 Bonjour/mDNS 解析器，或改用 IP；
5. 确认 Windows 防火墙没有阻断 mDNS（UDP 5353）和 SSH（TCP 22）。

本镜像不修改 Windows 的 hosts 文件，也不要求安装第三方客户端。

## 5. Android

### 板子连 Android 热点

1. Android 开启热点，SSID/PSK 写入 networks.json；
2. 板子上电后由 NetworkManager 自动连接；
3. 在支持 mDNS 的 SSH/网络浏览客户端中查找 _ssh._tcp 或 fsq-test.local；
4. 若客户端只支持 IP，先从热点客户端列表找到 DHCP 地址；按 [密码连接规范](SSH.md) 禁用公钥并核对设备指纹，再连接该地址。不支持这些认证/指纹设置的客户端不能用于部署。

### Android 作为普通 Wi-Fi 客户端

板子加入同一路由器后，Android 端的发现取决于：

- 系统/应用是否实现 mDNS/NSD；
- 应用是否获得局域网/组播权限；
- 路由器是否隔离客户端或阻断组播。

Android NSD API 存在不等于所有 SSH 客户端都能解析 .local；必须记录具体 App 和系统版本。没有实测就标 **NOT_TESTED**。

## 6. iPhone / iPad

iPhone 个人热点只能由手机开启，**板子不能主动打开手机热点**。热点开启后，板子作为客户端加入；热点关闭后，NetworkManager 会回到其他已保存网络。

- 兼容性差时，在 iPhone 打开“最大兼容性”（2.4 GHz / WPA2）；
- iOS 端用支持 Bonjour 的客户端浏览 _ssh._tcp 或解析 .local；
- 应用需要局域网权限；权限/组播被限制时，使用 DHCP IP；
- 不把 iPhone 热点的 DHCP 地址硬编码进镜像。

同样，iPhone 实测未执行时不能标记为兼容。

## 7. 板端验收命令

SSH 登录后：

    hostname
    nmcli -t -f NAME,DEVICE,STATE,ACTIVE connection show
    nmcli -f GENERAL.STATE,GENERAL.CONNECTION,IP4.ADDRESS device show wlan0
    ip -4 addr show wlan0
    ip route show
    avahi-resolve -n "$(hostname).local"
    avahi-browse -rt _ssh._tcp
    systemctl is-active NetworkManager avahi-daemon avahi-conflict-check ssh
    journalctl -u NetworkManager -u avahi-daemon -b --no-pager | tail -100

先按 [密码连接规范](SSH.md) 配好 `zero3` 并取得本次 `/tmp` 传入脚本的授权。以下为 Bash 采集命令：

    scp deploy/radxa-zero3w/tests/real-board-network.sh zero3:/tmp/
    ssh zero3 'sh /tmp/real-board-network.sh' | tee .sisyphus/evidence/evidence-network.txt

## 8. 故障恢复

| 现象 | 首选检查 | 恢复 |
| --- | --- | --- |
| 完全没有 Wi-Fi | 串口 nmcli device status；rfkill list | 串口登录，检查 SSID/PSK/监管域 |
| 连上但没有 .local | avahi-resolve、systemctl status avahi-daemon | 用 IP SSH；查 5353/组播/冲突日志 |
| Windows 不能解析 .local | Test-NetConnection 实际IP -Port 22 | 用 IP；修 mDNS 客户端 |
| Android 看不到服务 | 确认同一子网、无客户端隔离 | 用 IP；换支持 mDNS 的客户端 |
| iPhone 热点连不上 | 开“最大兼容性”，确认热点未休眠 | 用其他已保存网络；串口恢复 |
| 两块板同名 | journalctl -t fsq-avahi | 改 BOARD_HOSTNAME 后重建 |

网络失败不会阻止 Linux 启动或 UART 登录；NetworkManager-wait-online.service 已在镜像中 mask，避免无网络时阻塞启动。

## 9. 2026-11-30 Windows 11 Mobile Hotspot 断连诊断

真机：Radxa ZERO 3W（`fsq-test`，192.168.137.181）+ Windows 11 Mobile Hotspot（承载网络 `radxa-test`，主机侧 `Microsoft Wi-Fi Direct Virtual Adapter #2`，192.168.137.1/24）。原始证据见 [.sisyphus/evidence/npu-20261130-network/README.md](../../.sisyphus/evidence/npu-20261130-network/README.md)。

### 9.1 已确认事件

| 时间 (+08) | 侧 | 事件 |
|---|---|---|
| 02:17:11 | 主机 WLAN | `8008` 开始停止承载网络 |
| 02:17:12 | 主机 WLAN | `8003` 断开，原因：**网络被用户断开** |
| 02:17:22 | 板端 NM | supplicant `completed -> disconnected`，进入 scanning |
| 02:17:28 | 主机 WLAN | `8005` 开始重新启动承载网络 |
| 02:17:32 | 板端驱动 | `rwnx_rx_sm_disconnect_ind reason code:1`（reason 1 = unspecified） |
| 02:17:37 | 板端 NM | `link timed out`，`activated -> failed (reason 'ssid-not-found')` |
| 02:17:39 | 主机 WLAN | `8006` 承载网络启动完成 |
| 02:17:43–48 | 板端 NM | 重新关联、4-way handshake、DHCP 取回 `192.168.137.181` |

结论：**本次可确认的完整断连由主机侧关闭/重开 Mobile Hotspot 触发，不是板端 Wi-Fi 驱动或 NetworkManager 故障。** 板端在主机热点恢复后约 26 s 自动恢复；恢复后 canonical `health-probe.sh --json` **7/7 pass、rc=0**（02:42，见证据目录）。02:05:24 主机 `11004` 无线安全停止没有对应的 8008/8003，也没有板端断连记录，只能作为待观察事件；02:08 SSH 超时没有板端断连证据，不能归因为 Wi-Fi。复测：canonical health-probe **7/7 pass**、`test-health-probe.sh` **36/36**（需 `CLAW_PROBE_BIN=/opt/fsq-claw/bin/claw`）、`deploy verify` **PASS**、MANIFEST **31/31 OK**、`real-board-network.sh` **PASS**、主机↔板/板↔网关各 60 s ping **0% loss**。

### 9.2 板端配置核查

- `wifi.powersave=2`（镜像 overlay `/etc/NetworkManager/conf.d/99-test.conf`），运行时 `iw dev wlan0 get power_save` = `Power save: off`；
- `connection.autoconnect-retries=0`（forever）、`autoconnect-priority=100`；
- `ipv4.method=auto`，DHCP 租约约 7 天；
- 链路 `2412 MHz`、`-38 dBm`、RX `121.8 Mbit/s`、TX `68.8 Mbit/s`；接口 errors/dropped/crc 全为 0；`aicwf_sdio`/`aicbsp_sdio` 的 `power/control=auto`，但 `runtime_enabled=disabled`、`runtime_status=unsupported`，无 runtime suspend。

因此本页原先的电源管理/自动重连默认项已经生效，**不建议**再锁 BSSID、写静态 IPv4 或增加自定义重连守护进程；这些会降低热点重启后的适应性。

### 9.3 主机侧建议（根因优先）

1. 确认 02:17:11 是否有人手动关闭/重开热点；若是，这是本次断连的直接原因；
2. 关闭 Windows 移动热点的自动关闭选项，保持 `icssvc` / `SharedAccess` 运行；
3. 热点优先使用 **5 GHz**（板端支持 5 GHz；当前 2.4 GHz channel 1 的主机↔板端 ping 抖动 2–80 ms）；
4. 主机 AC/DC 无线适配器节能设为最高性能（当前 AC=0，DC=2），并确认设备管理器未允许关闭 Wi-Fi 适配器；
5. 若主机睡眠/切换 Wi-Fi，热点会跟随断开，需保持主机网络与电源稳定。

### 9.4 复测命令

    PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin iw dev wlan0 link
    PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin iw dev wlan0 get power_save
    nmcli -f GENERAL.STATE,GENERAL.CONNECTION,IP4.ADDRESS device show wlan0
    journalctl -b -u NetworkManager --no-pager | grep -E 'supplicant interface state|link timed out|activated ->'

Windows 事件日志：`Microsoft-Windows-WLAN-AutoConfig/Operational` 的 8003/8005/8006/8008。
