# Radxa Skydive 控制台部署

日期：2026-12-16。此部署说明适用于当前 `claw-gateway` 静态控制台实现。页面由 Gateway 二进制内嵌提供，沿用同源 HTTP API、运行快照与 SSE。

## 目标拓扑

### 主决策：复用 Gateway 与 Runtime

从第一性原理看，控制面只需要一个经授权、可审计、可恢复的动作执行路径，以及可替换的操作界面。因此复用现有 Gateway v1、`claw serve` 与 `RuntimeFacade`；Freefall 作为桌面 Agent 对照项，只用视觉与键鼠操作同一 Skydive Web console，不直接调用 Gateway API、Claw 工具或 Microduck。无需另造 HTTP 动作 API、第二套 Agent loop、权限层或 Microduck 直连；策略、工具注册、确认、审计、checkpoint、恢复与运行状态继续由现有 Runtime 提供。

真实 Radxa 与仿真服务器各自运行同一组服务：`claw serve`（Agent Runtime）、Gateway，以及连接本机 Microduck/`robotd` 的 transport。两套环境使用不同的私有 socket、运行数据目录、凭据和网络端点。仿真服务器上的 Microduck transport 必须连接明确的仿真端；除非单独验收，不得把 `robotd --fake` 的结果称为物理设备验证。

每轮客户端测试选择一个 Gateway 地址，两个服务端实例彼此独立：

```mermaid
flowchart LR
  S[Skydive 浏览器] -->|本轮选择一个 HTTPS 地址| G1[Radxa Gateway]
  S --> G2[仿真 Gateway]
  F[Windows/Linux 上的 Freefall Agent 或连接其 MCP 的外部 GPT] --> B[本机浏览器中的被测 UI]
  B -->|本轮选择同一个目标环境| G1
  B --> G2
  subgraph Real[真实设备环境]
    G1 --> H1[claw serve / RuntimeFacade]
    H1 --> T1[Microduck transport]
    T1 --> R1[robotd 与 Radxa 设备]
  end
  subgraph Sim[仿真环境]
    G2 --> H2[claw serve / RuntimeFacade]
    H2 --> T2[Microduck transport]
    T2 --> S2[指定的仿真端点]
  end
```

客户端每次只选定一个环境。

每个 Gateway 只连接它所在环境的 Host 和 Microduck transport。Skydive 页面由这个 Gateway 提供静态资源，浏览器通过同源 API 与 SSE 访问同一运行时。Freefall 是 Windows/Linux 上的桌面 Agent 对照项，可使用它内置的模型，也可由外部 GPT/Codex 作为 MCP client 连接 `freefall mcp`，观察和操作 Freefall 所在电脑的浏览器。两种方式都通过同一个 Skydive Web console 操作任务；页面再按原有路径向当前选定环境的 Gateway 发送请求。Freefall 的 MCP 是桌面控制服务，不是 Gateway 的 MCP client；它不直接调用 Claw Gateway API 或 Microduck tools。Freefall 和直接使用 Skydive 页面应依次操作同一仿真 console，不得并发控制同一个实例。

所有 Microduck 查询和动作都必须经过 `Gateway → claw serve → RuntimeFacade`，再由共享的 Agent、ExecutionKernel、Policy、audit、checkpoint 和恢复路径执行。客户端不得直连 `robotd`、Microduck socket 或 Host socket，也不得在 Freefall 中配置能绕过这些入口的 shell、任意 HTTP、socket 或其他机器人控制工具。桌面自动化只能操作 Skydive 页面已有的界面；它不提升用户权限。取消 Agent run 不是物理急停，实机仍需要独立、可验证的硬件停止链路。

这是一份部署目标与验收路径说明，不代表两套服务器目前均已安装或通过验收。仿真端点和 Freefall 与当前 Gateway 的实际兼容性尚未本机验证，状态为 **UNVERIFIED**。当前 Gateway 的多模态能力也受下文明确的接口限制。

## GPT 客户端使用的 Gateway 契约

Skydive 浏览器使用 Gateway 提供的同源静态页与原生 Basic challenge；独立 API 客户端可使用 Gateway v1 的 Bearer 凭据。Freefall 的模型接入配置与 Claw Gateway 是不同接口：Responses 或兼容 Chat Completions 模式用于它所连接的模型服务，不能据此推断它能把 Gateway 当成 OpenAI API。Freefall 内置 Agent 或经 Freefall MCP 连接的外部 Agent 都只操作本机 Skydive 页面，页面继续使用原有 Gateway 接口。不要把 Gateway token 交给模型、Freefall MCP 或屏幕识别；不要把凭据写进 URL、浏览器存储、提示词或日志。

| 步骤 | 接口与语义 |
|---|---|
| 读取运行时 | `GET /v1/runtime` 返回当前 `thread_id`、`snapshot_fingerprint` 和运行时快照。`microduck` 字段是配置清单，不代表设备在线或健康。 |
| 提交请求 | `POST /v1/runs` 提交一个新 run；使用当前线程身份和新的 `request_id`。客户端重试同一提交时，必须复用原 `request_id` 和完全相同的请求内容。 |
| 跟踪结果 | `GET /v1/runs/{run_id}` 读取快照；`GET /v1/runs/{run_id}/events` 读取 SSE。断线后按快照和事件序号重新同步，不能假设事件连续。 |
| 确认与收尾 | 确认时继续原 `run_id`，并提交该待确认状态要求的当前快照指纹与序号；不得重新调用模型来模拟续跑。按 run 状态使用确认、取消或 ACK 接口。 |

HTTP 请求体和序列化 Host 帧上限均为 256 KiB；多模态输入还要给运行时 envelope 留出空间。当前 Gateway 没有机器人视频或音频流接口，不能把它们描述成可用输入。图片只在实际部署的请求路径支持并通过大小校验时才能参与测试；缺少能力时返回 `Unavailable`，不能合成分析结果。`/v1/runtime` 的读取是只读的；提交 `microduck health` 虽然是设备侧只读查询，仍会创建一个 durable Agent run。Agent run 的取消也不保证已发出的外部动作停止。

要降低 Radxa 负载，优先让 Mac/外部 GPT 服务承担模型推理与 UI 自动化，板端只运行所需的 Gateway、Agent Runtime 和 Microduck transport；不要把没有对应资源预算和验收的媒体转码或额外模型推理放到板上。按实际服务组、内存和准入状态观察 `/v1/runtime` 的 `resource_status`、`resource_usage` 与 `admission`；配置限额不等于实测容量。图片或视觉任务只传必要且受支持的输入，并遵守 256 KiB 请求限制。

## Freefall 并行 UI 测试边界

Freefall 提供 Windows/Linux preview 客户端。它可以用内置 Agent 操作本机界面，也可将 `freefall mcp` 作为 MCP server 暴露给 Codex/GPT 等外部 Agent，由后者调用屏幕观察、任务与控制工具。两种方式都只作用于运行 Freefall 的电脑屏幕和输入设备；MCP 不直接连接 Claw Gateway，也不把 Microduck 动作工具提供给 Freefall 的模型。将它作为 Skydive 的替代桌面 Agent，通过视觉和键鼠操作同一个 Skydive Web console。Freefall 的上游版本、Windows/Linux 实机表现、具体视觉能力和与指定 Responses 服务的兼容性仍为 **UNVERIFIED**。部署测试时记录客户端模式、模型 API 模式、服务端、模型与版本；相同 Responses backend 可作为模型对照设置，但不能据此认为 Freefall 集成或直连 Gateway。Freefall MCP 的 HTTP listener 若用于远程连接，只绑定 loopback 并配置认证；跨机测试优先由外部 Agent 在 Freefall 主机本地通过 stdio MCP 连接，避免开放桌面控制端口。本文不硬编码未经确认的 `api_format` 名或 Freefall 命令。

直接使用 Skydive 与 Freefall 内置 Agent、或外部 GPT 经 Freefall MCP 操作同一 Skydive console 的对比，应固定可相同的模型与版本、提示词、可见工具说明、Policy/profile、输入、初始仿真状态、时限和 Gateway/Runtime 构建。无法固定的模型或客户端差异应作为实验变量分别报告，不能归因成 UI 性能。每轮依次通过同一个仿真 Skydive console，每次从相同且隔离的初始状态开始，使用独立线程和 run；不得并发控制同一 Microduck 实例。模型凭据与 Gateway 凭据分开管理；Freefall 和其 MCP client 无需持有 Gateway token。由操作者在浏览器会话中手动完成认证；不要让 Freefall 读取或输入 token，并从模型可见的截图/屏幕流中排除认证提示。页面只连接仿真环境。

Freefall 的本机权限按测试最小化：只授予目标应用/浏览器所需的屏幕读取和鼠标键盘控制；明确检查截图、OCR、辅助功能、剪贴板、文件、终端、浏览器 DevTools 与网络访问权限。默认关闭不需要的能力，尤其禁止 shell/任意脚本、直连 HTTP、Host 或 Microduck socket。确认屏幕帧、截图、OCR 文本和剪贴板内容是否会发送给配置的外部模型服务、保存多久、是否进入日志；屏幕可能包含令牌、IP、个人数据或设备状态，测试前清理敏感信息并使用仿真专用账号。若无法确认屏幕数据流向或权限范围，停止 Freefall 对比测试并标为 **UNVERIFIED**。Freefall 的 MCP 只通过 Skydive 页面操作；由页面触发的 run 才进入 Gateway → `claw serve` → RuntimeFacade 和既有策略检查。Freefall 本身不直接访问这些接口，不提供动作授权，也不能绕过确认、审计、checkpoint 或恢复约束。

## Zero-shot 最小实测定义

Zero-shot 在此仅指：评测用例不向模型提供该任务的示例、演示轨迹或事先调优答案；每个用例从新的线程和预先固定的仿真状态开始。通用系统提示、工具说明、Policy/profile 与模型已有知识仍需记录，不能把“零样例”表述成“没有任何上下文”。文本、图片等输入按实际 Gateway 能力分别标记；当前未提供的视频/音频通道不计作已完成的多模态用例。

对预先冻结的用例集，逐项定义可观察的成功状态、允许的动作、时限和安全条件。最小报告包括：成功且无策略违规的用例数/总尝试数（zero-shot 成功率）、安全违规与误动作数、无效工具调用数、人工介入/确认数，以及端到端延迟的中位数和 P95。附上模型/模式、提示与工具配置摘要、输入类型、Gateway/Runtime 构建、仿真版本、用例集版本和每个 run 的 ID。若任务结果不符合预先定义的状态，或需要人工补充指令才能完成，该用例不计成功；安全违规必须单独报告，不能被平均成功率掩盖。本文不预置任何通过分数或性能数字。

## 两种服务端的部署与验收路径

| 环境 | 部署边界 | 必要验收 |
|---|---|---|
| Radxa 实机 | 以板端固定版本运行 Host、Agent Runtime、Gateway 和已核验的 Microduck transport/`robotd`；使用专属数据目录和服务凭据。局域网使用固定 RFC1918/ULA 地址与 HTTPS。 | 核对服务状态、Gateway 实际监听地址和证书 SAN；无凭据访问静态页应得到 401 与 Basic challenge，无凭据访问运行时接口应得到 401。Mac 信任证书后，认证 `GET /v1/runtime` 验证 Gateway 到 Host 的只读连接。该结果只证明运行快照可读；`microduck` 配置清单不证明实机健康。任何真实动作验证都必须另行按硬件、限位和物理停止验收流程进行。 |
| 仿真服务器 | 使用相同 Host、Agent Runtime、Gateway/API 与独立配置、数据、凭据；Microduck transport 必须指向指定仿真端点。与实机网络隔离，不能复用实机凭据或 socket。 | 先核实仿真端点身份和初始状态，再让 Skydive console 与 Freefall 视觉/键鼠操作该 console 依次运行同一冻结用例集，保存 Gateway/Runtime 与仿真器版本、run ID 和指标。`--fake` 只证明 fake runtime 的结果；仿真 backend 当前部署和兼容性 **UNVERIFIED**，未核实前不能声称通过仿真验收。 |

共同顺序是先检查服务和监听边界，再验证 TLS/认证，再用认证 `GET /v1/runtime` 做只读连通性检查。若要验证 Microduck health 或端到端 Agent 请求，需显式提交 run 并保存 run ID；即使动作本身只读，提交仍会写入 durable run 状态。Freefall/Skydive 的任务、健康检查按钮和动作请求都不属于无写入探测。未经过仿真与硬件安全验收前，不在实机上测试会产生运动的任务。

## 局域网访问

为 Radxa 在路由器上配置固定 DHCP 租约，并记录私有 IPv4 地址。将 `FSQ_GATEWAY_LISTEN` 设置为该明确地址，例如 `192.168.1.40:8443`。不要使用 `0.0.0.0`、`::` 或公网地址。Gateway 会拒绝通配和非私有监听；非 loopback 地址必须使用 HTTPS。

为访问名称或 IP 签发证书，证书 SAN 必须包含 Mac 实际访问的名称或 IP。Mac 必须信任该证书的签发 CA。将证书链和私钥分别放在 Radxa，例如 `/etc/fsq-claw/gateway.crt` 与 `/etc/fsq-claw/gateway.key`。让 `claw` 用户可读证书；私钥须为 `claw:claw` 所有、权限 `0600` 的普通文件。

镜像模板默认留空 TLS 文件路径。用 `sudoedit /etc/fsq-claw/gateway.env` 设置以下项目，再重启 `claw-gateway.service`：

    FSQ_GATEWAY_LISTEN=192.168.1.40:8443
    FSQ_GATEWAY_TLS_CERT=/etc/fsq-claw/gateway.crt
    FSQ_GATEWAY_TLS_KEY=/etc/fsq-claw/gateway.key

检查 `systemctl status claw-gateway.service` 和 `ss -lntp`。如证书、私钥或绑定地址不符合要求，Gateway 会拒绝启动。路由器应只允许可信局域网访问该端口。

## 从 Mac 打开

在 Mac 上使用 Safari、Chrome 等现代浏览器打开 `https://192.168.1.40:8443/`，先完成证书信任，再在浏览器原生 Basic 登录框输入 Gateway principal 与 token。镜像模板的 principal 为 `operator`。页面脚本不会读取凭据，也不会写入浏览器存储。API 程序继续使用 `Authorization: Bearer <token>`。不要把 token 放进 URL、截图或 shell 历史。

Gateway 不提供 CORS。浏览器同源写请求由页面附加 `X-Claw-Console: 1` 和 JSON Content-Type；Basic 写请求还会被 Gateway 的同源与 Fetch Metadata 检查约束。

## 可选：Mac SSH 本地隧道

如果不想在 Mac 安装并信任 CA，可让 Gateway 只监听 Radxa 本机回环地址，再通过 SSH 隧道访问。该方式使用 Gateway 的 loopback HTTP；Mac 与 Radxa 之间的连接由 SSH 加密。不要把未加密的通配监听当作隧道配置。

r5 默认 `FSQ_GATEWAY_LISTEN=127.0.0.1:49271`，被占用时会退避到 `49272-49367`，实际地址写入 `/run/claw-agent/gateway-listen`。先在 Radxa 确认：

    cat /run/claw-agent/gateway-listen
    ss -lntp | grep -E ':492[7-9][0-9]|:493[0-6][0-9]'

然后在 Mac 配置 [ssh/config.snippet](ssh/config.snippet) 中的 `zero3` 别名，并使用随附隧道脚本；脚本会从板端状态文件发现实际端口，Mac 侧默认固定 `49271`：

    bash deploy/radxa-zero3w/ssh/gateway-tunnel.sh zero3

保持终端运行，在 Mac 浏览器打开 `http://localhost:49271/`，并在浏览器原生 Basic 登录框输入 Gateway principal 与 token。若 Mac 本机 `49271` 已被占用，可用 `LOCAL_PORT=49272 bash deploy/radxa-zero3w/ssh/gateway-tunnel.sh zero3`，访问 `http://localhost:49272/`。不要猜测板端端口，也不要把旧 `8080` 写进隧道。该路径已在 r5 QEMU systemd/隧道验证中通过；Mac 实机端到端仍待 r5 上板后复核。

## 能力边界

页面读取的 `microduck` 字段只是宿主配置清单；实时健康要运行固定的 `microduck health` 只读请求。当前 Gateway 没有机器人视频或音频流接口，页面会显示 `Unavailable`。本地附加图片代表操作员输入。页面上的取消只取消 Agent run，不是物理急停。

当前 Radxa 测试镜像的 `robotd` 使用 `--fake`，因此健康巡检也只描述 fake runtime，不能作为实机动作或停止的验证。RobotDuck 的 FEETECH 舵机协议尚未与当前 XL330/Dynamixel 运行时驱动匹配；接入真实运动前必须单独完成正确设备驱动、限位与物理停止链路的板端验收。

请求沿用 Gateway 与 Host 256 KiB 请求帧上限。页面在发送前检查序列化 JSON 大小，并为 Host envelope 留出空间。
