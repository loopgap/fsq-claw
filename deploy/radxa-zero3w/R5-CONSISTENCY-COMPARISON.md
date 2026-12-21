# final 与真板一致性对照

## 唯一发布文件

`D:/Radxa/final/fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.img.xz`

- 压缩大小：1,551,380,940 bytes
- 压缩 SHA-256：`c1c24ce986c803f30f3d9abc81049bf5d78212e0073b53e55c773f101cf8a078`
- raw 大小：8,074,662,912 bytes
- raw SHA-256：`877c757cdfe05f64e774532a124890192d706301d6049ee2dcb1c49a652cee67`
- `xz -t`、解压流对账、`check-image.py`、`e2fsck -fn` 通过；旧 final 已删除。

## 范围

当前 final 由已烧录的 headless 精简 raw 派生，纳入真板验收后的修复。当前 final 进一步切到 lean 变体：仅移除 tests/board 诊断脚本，Microduck/robotd/ONNX/模型保留，并为 `claw` 补 `$ORIGIN/../lib/claw` RUNPATH。实板已重刷上一版 lean final（`77b94914…`）并逐字节验证；当前 netwatch final 新增的 watchdog/camera helper 与 unit 已在 `192.168.137.86` 安装并哈希一致，整盘尚未重刷 `c1c24…`。不是把运行板整个系统目录回拷进镜像：数据库、日志、重启预算、SSH host key、用户运行状态不写回。

| 项目 | final 候选 | 当前真板 | 对照结果 |
| --- | --- | --- | --- |
| Host | `8a2888d` 快照，`--features headless`，兼容 sysroot；lean final `claw` SHA-256 `9f01f613fb5e1b755486cc08b048afece37e9eb2c49985678551865310222395` | lean 板端 `claw` SHA-256 `9f01f613fb5e1b755486cc08b048afece37e9eb2c49985678551865310222395` | 一致 |
| Host 功能 | `claw serve --help` 与 wall-clock 许可 | `claw serve`、正常许可 | 一致 |
| RuntimeDirectory | Host 独占、preserve；Gateway 不拥有目录 | 同规则 | 一致 |
| Gateway 地址等待 | `fsq-gateway-wait-address`，0755，精确地址匹配，60 秒上限 | 同一 helper，SHA-256 `c90684b0138db33d1c040249b4a00dc378bd4865952eb987f67e049b380f3470` | 一致 |
| 模型 | 两个 canonical symlink | 两个 canonical symlink | 一致；pickup 日志监听正常 |
| locale | C/C.utf8/en_US.utf8/zh_CN.utf8 | 同集合 | 一致 |
| Gateway | 首启实际私有 IPv4 + `8443`，板端 HTTPS/SAN；NetworkManager 变化时重绑 | 重刷后自动配置 `192.168.137.80:8443`，SAN 与证书匹配 | 首启、401、页面、CSS/JS、Runtime 通过；无固定 DHCP 地址或共享私钥 |
| 蓝牙 | reset 在 hciattach 前启动 | 重刷后首启自动 `Powered: yes` | 一致；AIC8800 固件已加载 |
| 桌面/locale 精简 | 446 包、保护包 27 | 同基础 | 一致 |

## QEMU 对照

候选以 qcow2 overlay 启动，raw 不预置 LAN 地址、证书或私钥；首启 helper 自动选择 guest `10.0.2.15`。

- SSH 密码登录成功；Host 二进制哈希与真板一致。
- Gateway 鉴权页面 HTTP 200；ONNX pickup/pet 测试通过。
- canonical 模型链接和中英文 locale 与真板一致。
- QEMU `wifi-country`、`zramswap` 失败属于既有虚拟硬件差异；真板这两项正常，蓝牙 controller 已上线。

## 深度复核

重刷前额外修复：蓝牙 reset 的悬空链接、reset 与 hciattach 的 `Wants/After` 顺序、rsetup 删除 reset 的冲突 hook、Gateway 重复 socket 等待、world-writable unit。`before.txt` 与 config 分区字节一致；模型清单、TLS 密钥配对/SAN/权限、Host `serve` 均通过。

跨启动预算单测通过：旧 boot 的 attempt 按 wall clock 到期衰减，时钟回拨拒绝。没有清空预算或绕过许可。

最终 QEMU：未手工配置地址或证书的 raw 首启自动生成 `10.0.2.15:8443` 和 SAN；未认证 401、鉴权页面、CSS/JS、Runtime 200 通过。模拟地址切换到 `10.0.2.16` 后新 Gateway PID 和证书通过；Gateway 独立重启不改变 Host PID；ONNX pickup/pet 通过。证据：`.sisyphus/evidence/radxa-image-20261218-r5/final-consistent/qemu/lan-qemu-check.txt`。

## 2026-12-20 重刷实板复验

- 新 final 重刷后，mDNS `fsq-test.local` 解析到 `192.168.137.80`；SSH `radxa/radxa` 通过。
- Host SHA-256 `9f01f613...2395`、Gateway SHA-256 `eb8bf076...d26ee`，以及 LAN/setup/dispatcher 三个 helper 哈希均与 final 源码一致。
- SSH、NetworkManager、wpa_supplicant、Avahi、wifi-country、Host、Gateway、LAN setup、refresh timer、robotd、Bluetooth、smbd/nmbd、rknpu2、rkaiq、zramswap 全 active；`systemctl --failed` 为空。
- Gateway 首启自动选择 `.80`，证书 SAN 为 `DNS:fsq-test.local, IP Address:192.168.137.80`，密钥配对、`claw:claw 0600`、监听 `192.168.137.80:8443` 正确。
- LAN 客户端：未认证 401；鉴权 HTML 200、`styles.css` 200、`app.js` 200、`/v1/runtime` 200。
- Gateway 独立重启：Host PID 保持 `609`，Gateway PID `1277→1481`；无变化 `--refresh` 保持 PID 和证书序列号，页面复验仍通过。
- Bluetooth controller `7C:E7:12:05:F7:85`，`Powered: yes`；AIC8800 固件加载日志存在。
- IMX219 驱动 probe；`/dev/video0` 采集 30 帧成功，19.39 fps；抓拍使用 `exposure=4095,gain=8192`（2026-12-21 新板同型号相机）。此前近黑因设备外壳未开，非相机故障；优化曝光/增益后实板抓图可见（平均亮度 69.71/255，最大 255），采集/ISP/jpegenc 链路有效。高增益在暗环境会增加噪声，真实业务光照仍需现场微调。
- 真实 DHCP 漂移：临时随机 MAC 后从 `.80` 变为 `.136`，Gateway 自动监听 `192.168.137.97:8443` 且本机 HTTPS `/v1/runtime` 200；恢复原 MAC 后回到 `.80`、SAN 与页面复验通过。
- NPU：临时上传的验证模型 `yolov8n.rknn`（SHA-256 `e6109cf8...c70c179a`）load/init 0，输出 `(1,84,8400)`，10 次 190.71/198.4/204.3 ms；驱动 0.9.8、runtime 2.3.0。该模型不烘焙进 final，也不冒充业务检测。
- `iw`、`zramctl` CLI 不在精简镜像内，但 wifi-country 和 zramswap 服务 active；未据此宣称额外工具可用。

## 边界

新版不烘焙固定地址或 TLS 私钥。首启从具有直连路由的物理接口选择 RFC1918 地址，生成对应 SAN；NetworkManager 地址变化后重绑，每 6 小时检查续期。失败恢复通过 8 项 Linux 回归；真实 DHCP 租约漂移已在板端验证 `.80→.97→.80`，多物理接口未做板端切换。

本对照不证明真实机器人运动、真实 provider、完整浏览器人工交互或 NPU 业务检测；相机近黑因外壳未开，优化曝光/增益后抓图可见，非相机故障；链路与 Color Bar 正常。证据：`.sisyphus/evidence/radxa-image-20261220-board-verify/`、`.sisyphus/evidence/radxa-image-20261221-new-board/`。
