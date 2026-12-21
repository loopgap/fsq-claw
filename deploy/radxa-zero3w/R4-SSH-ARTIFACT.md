# 2026-12-18 general-r4 SSH 镜像

这是历史交付记录，当前烧录目标为 [general-r5 headless](R5-HEADLESS-ARTIFACT.md)。r4 保留作为父镜像来源和回滚依据。

## 烧录文件

旧 final 压缩镜像及 sidecar 已按用户要求永久删除，没有 final 归档恢复路径。WSL raw 工作镜像不作为 final 交付文件；下文保留历史哈希和来源记录。

| 历史文件（已删除，仅记录） | 大小 | SHA-256 |
| --- | ---: | --- |
| D:/Radxa/final/fsq-test-1gb-camera-20261218-general-r4-ssh.img.xz | 1,564,825,096 bytes | 97af404e6559f322983c0484f8380717ae95256e03302776ed6057ac94e94f88 |
| D:/Radxa/final/fsq-test-1gb-camera-20261218-general-r4-ssh.img.xz.sha256 | — | 与镜像摘要一致 |
| D:/Radxa/final/fsq-test-1gb-camera-20261218-general-r4-ssh.manifest.json | — | 来源与逐项验证记录 |
| D:/Radxa/final/fsq-test-1gb-camera-20261218-general-r4-ssh.tools.txt | 629 bytes | 工具包版本清单 |

以下命令只保留历史操作格式；对应文件已删除，不能直接执行。当前烧录命令见 [FLASHING.md](FLASHING.md)。

```powershell
python -B deploy/radxa-zero3w/tools/check-image.py --image "D:/Radxa/final/fsq-test-1gb-camera-20261218-general-r4-ssh.img.xz"
xz -t "D:/Radxa/final/fsq-test-1gb-camera-20261218-general-r4-ssh.img.xz"
```

两项都通过后，将镜像以 raw/DD 模式写入至少 16 GB 的 TF 卡。刷写步骤见 [FLASHING.md](FLASHING.md)。

## 来源和边界

r4 从 general-r3 raw 镜像派生。保留了 r3 的 AArch64 程序、工具包、service profile 和其余镜像内容；直接在 raw rootfs 中将 Gateway 监听值改为 loopback，并将 claw-host.service 更新为 Restart=on-abnormal、RestartSec=5s。因此，r4 **没有重新构建 stage 或 .deb**；r3 的 stage/deb 验证只描述父产物，不能当作 r4 重建证据。

- r3 raw 父镜像 SHA-256：5aa8ca797600206a340f83771ce7525e076a1edcc5a12b63642a42b26472a6e3
- r3 压缩父镜像 SHA-256：60b0e5b6b511ff1982c92585d627e02675df0cd244804966c387a33a523baabc
- r4 raw SHA-256：1b764e8c226273d07f42a6e3b3f22b29335e06757a34458d5f0cd56bb702987a
- service profile：radxa-zero3w-test，SHA-256 7e985829338dd6ac15ecec39694a88f0237a44cc8710aeff57bccd306f284630
- 网络输入 SHA-256：6a3ace3f1fca748b0c6985e87bf667fcc710079d835973e4fc64341c06038d15。清单不保存热点 SSID 或密码。

## 启动后的连接和服务

- 主机名与 mDNS：fsq-test / fsq-test.local；Avahi 绑定 wlan0。
- Wi-Fi：自动连接启用；autoconnect-retries=0 让 NetworkManager 持续重试；profile 权限为 0600。镜像只含一个预设网络，输入不匹配时需要通过维护流程更新网络配置。
- SSH：radxa@fsq-test.local，密码登录启用，root SSH 禁止，公钥登录关闭。该镜像是测试镜像，请只放在受控测试网络中。
- Gateway：127.0.0.1:8080，镜像未配置 TLS。电脑通过 SSH 隧道访问：

  ```powershell
  ssh -N -L 127.0.0.1:8080:127.0.0.1:8080 radxa@fsq-test.local
  ```

- 自愈：claw-host.service 对异常退出由 systemd 在 5 秒后重启；启动许可沿用已有 durable restart permit，限制为每 15 分钟最多 2 次、每小时最多 4 次。没有新增常驻重连 daemon 或 timer。
- 保留并启用的能力包括 NPU、PipeWire/WirePlumber、Samba 和 fwupd refresh。CUPS 打印、桌面启动、sysstat timers、iperf3/rsync 服务端、dnsmasq 与 upower 关闭；iperf3/rsync 客户端工具仍可用于手动诊断。服务策略细节见 [image/CAPABILITY-PROFILE.md](image/CAPABILITY-PROFILE.md)。
- 调试工具清单保存在随镜像交付的 .tools.txt：包含 gdb/gdbserver/strace、tcpdump、iperf3、netcat、socat、DNS 工具、sqlite3、CAN/串口工具及归档工具。不包含编译器、Rust/Cargo 或构建工具链，避免把构建负担放到板端。

## 验证记录

| 项目 | 结果 | 说明 |
| --- | --- | --- |
| final 压缩镜像 SHA-256 | PASS | 对实际交付文件流式计算，结果与 sidecar 一致。 |
| xz/LZMA 完整数据流 | PASS | 完整解码到 EOF；解压长度 8,074,662,912 bytes。 |
| check-image.py | PASS | 输出 OK: SHA-256 matches。 |
| verify-security.sh | PASS | Gateway 监听 loopback；CUPS 未启用；NPU、音频、Samba 和 fwupd-refresh 配置符合 profile。 |
| QEMU full boot | PASS | BOOT_MARKER=1、PANIC_MARKER=0；观察到 claw-host.service Started。 |
| QEMU guest runtime suite | PASS | 带 token HTTP 200、无 token HTTP 401，并通过部署清单、CLI 与 health probe 检查。 |
| r4 完整 rootfs 套件 | NOT RUN | 完整 corrected-GID 套件的 PASS 属于 r3 父镜像；r4 只运行了 guest runtime suite。 |
| Gateway systemd 启动状态 | UNCONFIRMED | QEMU 看到 Starting claw-gateway，未取得 Started；guest suite 手动启动 Gateway 的 HTTP/API 检查通过。 |
| Radxa 实板 HIL | NOT RUN | 尚未烧录并启动这份镜像；热点、mDNS、无线重连、Gateway systemd、摄像头/NPU/音频和长稳都需上板确认。 |

## 烧录后 SSH 验收

```sh
hostnamectl
nmcli device status
systemctl --no-pager --full status NetworkManager avahi-daemon ssh claw-host claw-gateway robotd
systemctl is-enabled NetworkManager avahi-daemon ssh claw-host claw-gateway robotd
ss -lntp
journalctl -b -u NetworkManager -u avahi-daemon -u ssh -u claw-host -u claw-gateway
```

先确认热点客户端列表出现 fsq-test，再从电脑连接 ssh radxa@fsq-test.local。随后在不重启板子的情况下让热点短暂离线再恢复，确认板端重新联网并且 .local 可解析。Gateway 的 systemd 激活状态、鉴权 HTTP、首次冷启动、重启后恢复和硬件能力通过 SSH 留存日志；收集入口见 [TROUBLESHOOTING.md](TROUBLESHOOTING.md)。
