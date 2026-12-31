# Radxa 上的 FSQ-Claw Gateway 控制台

使用默认测试镜像时，在同一局域网打开 `https://fsq-test.local:8443/`。控制台由 `claw-gateway` 内嵌提供，浏览器通过同源 HTTP 和 SSE 访问 `claw serve`。主机上的 `RuntimeFacade` 负责策略、动作确认、审计和恢复。每次只操作一个环境，先核对地址和宿主状态。

## 连接和认证

[首启脚本](image/overlay/usr/local/sbin/fsq-lan-gateway-setup)选择直连的私有 IPv4 地址，为 `fsq-test.local` 和当前地址签发板端证书。DHCP 地址变化时，镜像会重新配置监听和证书。用[密码 SSH](SSH.md)登录后，在板端查看实际端口与证书指纹。

```sh
systemctl is-active claw-host.service claw-gateway.service robotd.service
sudo cat /run/claw-agent/gateway-listen
sudo openssl x509 -in /etc/fsq-claw/gateway.crt -noout -fingerprint -sha256 -ext subjectAltName
```

若监听端口有变化，保留 mDNS 名并使用状态文件中的端口。浏览器应访问证书列出的名称。核对当前板子的 SHA-256 指纹后再信任自签证书。证书更新后重新核对。自定义部署的监听范围、TLS 文件权限和端口回退见 [Rust 网关说明](../../services/gateway-rust/README.md)。

浏览器首次访问会收到 `401` 和 Basic 登录提示。用户名填 `FSQ_GATEWAY_PRINCIPAL`（镜像模板为 `operator`），密码填 `FSQ_GATEWAY_TOKEN`。SSH 登录和网页登录使用各自的凭据。请在浏览器原生提示中输入，避免在 URL、日志、截图、模型输入或浏览器存储中保留令牌。

认证成功后，核对 `GET /v1/runtime` 返回的宿主快照、线程和在线请求准入状态。若反复出现 `401`，核对目标网关与登录凭据。若网关连接失败，先检查上面的服务与监听状态。其他首启问题见[刷机与连通性检查](FLASHING.md)。

## 从巡检到结果签收

| 操作 | 核对内容 |
|---|---|
| 查看状态 | `resource_status.online_allowed` 表示宿主是否允许在线请求。`microduck` 列出配置能力。设备实时健康需要单独查询。 |
| 健康巡检 | 在接入 Microduck 的宿主上运行固定的 `microduck health`。这项操作只读取设备状态，在宿主创建持久化运行记录。检查回执中的健康状态、降级原因和 `run_id`。 |
| 提交任务 | 在线请求获准后输入任务。可附加本地 JPEG、PNG 或 WebP，源文件上限 12 MiB。浏览器压缩图片，序列化后的请求上限为 240 KiB，给宿主 256 KiB 帧预留封装空间。 |
| 跟踪运行 | 按 `run_id` 打开回执。事件按序号排列，页面最多保留 100 条。断流或缺号时用原运行快照核对进度。需要排查时手动读取运行诊断。 |
| 确认动作 | 核对待执行的动作、目标和参数，再批准或拒绝。决定必须带原 `run_id`、当前快照指纹与事件序号。 |
| 签收结果 | 运行处于 `completed_pending_ack` 且要求签收时，核对输出后对原运行发送 ACK。刷新后确认状态为 `completed`、`ack_required=false`。 |

提交结果未知时，已取得 `run_id` 就先查询原运行。若需重试原提交，复用同一个 `request_id` 和完全相同的请求体。出现 `recovery_required` 时先核对可能已产生的外部效果，再按宿主恢复流程处理。

独立程序按 [HTTP 契约](../../docs/specs/claw-http-v1.openapi.json)使用 Bearer 认证。浏览器写请求要求同源、JSON 和 `X-Claw-Console: 1`。网关关闭跨域访问。客户端通过网关操作，禁止绕过宿主直接控制 `robotd` 或访问私有 socket。

## 设备与仿真证据

- Gateway 当前未接入实时相机、麦克风或硬件急停。上传的图片来自操作端。取消只请求终止软件运行，已经发出的动作可能继续。实机运动需要独立验证驱动、标定、限位和物理停止链路。RobotDuck 的 FEETECH 舵机与当前 XL330/Dynamixel 驱动尚未匹配。
- 使用 `robotd --fake` 时，即使程序运行在 Radxa 上，健康结果也只覆盖 FakeIo。记录镜像、实际运行的二进制摘要、启动标识、设备模式与运行编号。实机与仿真各自使用独立的 socket、数据目录、凭据和网络端点。验收范围见[板端测试](tests/README.md)。
- 对照实验先固定仿真初态、模型、策略、工具、输入、成功条件和时限。逐次记录运行编号、结果、误动作、策略违规、无效调用、人工介入及延迟。零样例测试使用新线程，省去示例和演示轨迹。成功率按无需人工补充且无违规的成功次数除以总尝试数计算，另列安全事件和端到端延迟中位数、P95。
- 若用 Freefall 等桌面自动化做对照，只在隔离仿真环境中依次操作同一浏览器页面。仅授予必要的屏幕和键鼠权限，关闭终端、任意脚本、直连 API 和 socket 等旁路。先核实截图、OCR、剪贴板的数据流向和保存策略。桌面 MCP 限本机受控连接。第三方客户端兼容性需单独验证。

## 仅供旧版回环监听的 SSH 隧道

先检查 `/run/claw-agent/gateway-listen`。仅当板端 Gateway 使用回环 HTTP 时才使用[隧道脚本](ssh/gateway-tunnel.sh)。[板端转发程序](image/overlay/usr/local/bin/fsq-gateway-tunnel)会拒绝局域网监听。当前 LAN HTTPS 镜像直接使用上面的 mDNS 地址。

在工作站仓库根目录运行以下命令。示例选用两端均空闲、且与板上 Gateway 实际端口不同的 `49273`。脚本默认连接 `radxa@fsq-test.local`，使用 SSH 密码认证，自动读取板端目标端口。

```sh
LOCAL_PORT=49273 bash deploy/radxa-zero3w/ssh/gateway-tunnel.sh
```

保持终端打开，在本机浏览器访问 `http://localhost:49273/`，使用 Gateway 的 Basic 凭据登录。
