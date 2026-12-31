# Rust 网关

Linux 上的 `claw-gateway` 用同一个端口提供内嵌控制台、HTTP API 和服务器发送事件（SSE）。每个网关绑定一个宿主和操作者，通过私有 Unix socket 把请求转给同一用户运行的 `claw serve`。宿主的 `RuntimeFacade` 负责运行状态、权限、确认、审计和恢复。

## 连接和认证

先设置 `FSQ_GATEWAY_SOCKET` 为宿主 socket 的绝对路径，`FSQ_GATEWAY_PRINCIPAL` 为宿主的 `--principal`，再设置 `FSQ_GATEWAY_TOKEN`。在仓库根目录运行 `cargo run --locked -p claw-gateway`。本机开发默认打开 `http://127.0.0.1:49271/`。Radxa 默认测试镜像使用 `https://fsq-test.local:8443/`，实际端口和证书指纹按 [Radxa 控制台部署说明](../../deploy/radxa-zero3w/SKYDIVE-CONSOLE.md#连接和认证)核对。

局域网部署将 `FSQ_GATEWAY_LISTEN` 设为明确的 RFC1918 IPv4 或 IPv6 ULA 地址及端口，同时设置 `FSQ_GATEWAY_TLS_CERT` 与 `FSQ_GATEWAY_TLS_KEY`，由网关提供 HTTPS。证书 SAN 要匹配访问时的 IP 或主机名，客户端须信任该证书。私钥必须是常规文件且组和其他用户无权限。网关拒绝通配地址、公网地址和缺少 TLS 的非回环监听。回环监听可选 TLS。

设置 `FSQ_GATEWAY_LISTEN_STATE` 才启用端口回退。Radxa 使用 `/run/claw-agent/gateway-listen`。状态文件须使用绝对路径，放在可信的私有目录中。网关在同一 IP 上先尝试配置端口，再尝试状态文件里上次成功的端口，然后顺序尝试 `49272-49367`。遇到占用时依次退避 0.2、0.4、0.8 秒，此后每次退避 1.6 秒，其他绑定错误立即失败。绑定成功后，网关原子替换权限为 0600 的状态文件，同步文件及父目录后才接受连接。客户端按该文件中的实际地址连接。

在浏览器原生 Basic 登录框中用 `FSQ_GATEWAY_PRINCIPAL` 作用户名、`FSQ_GATEWAY_TOKEN` 作密码。浏览器管理凭据，页面脚本只访问同源资源。网关关闭跨域访问，浏览器写请求须来自同源并携带 `X-Claw-Console: 1` 和 `Content-Type: application/json`。独立 API 客户端发送 `Authorization: Bearer <token>`。

## 单端口控制台

打开页面后先核对网关地址和宿主状态。控制台从 `GET /v1/runtime` 读取线程、配置指纹和资源状态。页面可见时，每次读取结束后等待 5 秒再刷新。存储占用按需请求 `GET /v1/runtime?storage=1`，返回的 `storage_status` 对应本次扫描。旧宿主未提供测量结果时该字段为 `null`，扫描失败则返回错误。

| 操作 | 请求与核对方法 |
| --- | --- |
| 只读健康巡检 | `microduck` 描述宿主配置。接入 Microduck 后，用 `POST /v1/runs` 单独提交固定的 `microduck health`，查看该次运行的设备观测。巡检会生成运行记录，保留输入区草稿和附件。 |
| 提交任务 | `resource_status.online_allowed` 为 `true` 时，可提交文字及一张本机图片。浏览器接受最大 12 MiB 的 JPEG、PNG 或 WebP，压缩为至多 160 KiB 的 JPEG。页面将序列化请求体限制在 240 KiB，为宿主封装预留空间。网关对 HTTP 请求体和封装后的宿主请求分别执行 256 KiB 上限检查。 |
| 找回任务 | 已取得 `run_id` 时查询 `GET /v1/runs/{run_id}`。若提交结果未知且尚未取得编号，用当前页面的“用原请求找回任务”复用原 `request_id` 和完全相同的内容。刷新或关闭页面会丢失内存中的待重试请求。 |
| 跟踪与诊断 | `GET /v1/runs/{run_id}/events` 以 SSE 提供快照和后续事件。页面最多保留 100 条事件，标出缺口和已移除的记录。断流时刷新原回执。按需读取 `GET /v1/runs/{run_id}/diagnostics`，运行变化后重新核对诊断。 |
| 批准或拒绝 | 核对待确认动作、参数和原因。向 `POST /v1/runs/{run_id}/confirm` 提交 `approved`、当前运行的 `snapshot_fingerprint` 和 `sequence`。遇到 `recovery_required` 时，按宿主恢复流程核对可能已发生的外部效果。 |
| 签收结果 | 在 `completed_pending_ack` 且 `ack_required=true` 时核对输出，通过 `POST /v1/runs/{run_id}/ack` 签收。刷新后核对 `completed` 和 `ack_required=false`。签收只记录软件结果的送达。 |

**取消运行只请求终止软件任务。** `POST /v1/runs/{run_id}/cancel` 返回后，已发出的动作可能继续。紧急停止请使用设备上的急停装置。网关当前未接入物理急停、实时相机或音频。附图来自操作端。使用 `robotd --fake` 时，健康结果仅代表 FakeIo。设备运动、标定和停止效果须在实机单独验收。

API 客户端还可用 `POST /v1/skills/preview` 预览技能步骤。预览只读，实际执行须经宿主准入。接口字段及错误见 [HTTP OpenAPI](../../docs/specs/claw-http-v1.openapi.json)。

## 宿主连接和资源限制

宿主会在同一私有目录为 `runtime.sock` 创建 `runtime.control.sock`；网关从 `FSQ_GATEWAY_SOCKET` 自动推导该路径。控制 socket 接受查询、事件、确认、取消和 ACK，不接受新任务。两条 socket 均限制连接数并校验本地用户。启动失败时先确认旧进程已经停止，再检查是否存在遗留 socket；程序不会覆盖已有路径。

旧版 v1 直连保留健康查询和控制操作，计时从宿主收到连接开始；在线任务需要支持预算协议和活性检查的当前网关。网关不会在宿主不支持新协议时自动放宽期限重发。

网关最多同时保持 64 个 HTTP 连接，其中最多 32 个可占用提交入口；请求头最长等待 2 秒。32 个慢提交不会占用宿主控制 socket 的独立名额。请求头尚未完整时，64 个 HTTP 连接仍可能被暂时占满，直到超时或断开；紧急控制应使用设备官方控制路径。

`FSQ_RESOURCE_PROFILE` 可设为 `diagnostic`、`full` 或 `restricted`，宿主和网关必须一致；未设置时为 `diagnostic`，只允许 `microduck health` 等只读诊断。`full` 和 `restricted` 需要已配置的系统服务组实际满足内存、进程数、交换空间、可用内存和 robotd 控制域隔离检查；程序只读取这些状态，不替操作者安装或修改系统限制。部署时必须限制对 cgroup 成员和限制文件的写权限，避免运行中的进程被移出已核查的服务组。检查不通过或无法确认时，在线模型不可用，诊断仍可使用。故障解除后须持续观测健康条件 60 秒才能重新允许在线任务。`GET /v1/runtime` 的 `resource_limits` 是配置快照，`resource_status` 是当前检查结果，`null` 表示未知而非零；`resource_usage` 是运行时实际准入计数。这些信息不是设备实测或板上容量证明。

进程检查要求宿主、网关和 robotd 均为受信进程，且不向其他进程转交已连接的 socket。检查使用进程启动标识和同一连接的活性往返，结果是当时的观测；运行中每秒复核。它不提供针对恶意同 UID 进程、root 或 socket 转交的原子身份保证。

在线检查还要求 socket 所有者与连接的对端 UID 一致；使用系统服务的 socket 激活时，若所有者或对端凭据不匹配，在线任务会保持不可用。请核对服务启动方式和 socket 权限，仍可使用只读健康查询。

修改资源限制需要重启宿主和网关。已经建立的事件连接保留建立时的限制；当前宿主给出更严格的限制时，读取页会采用较小值。

若存储恢复等待核对，`GET /v1/runtime` 返回 `mode: "storage_recovery"` 和真实 `storage_diagnostic`；此时不提供线程、快照指纹或设备健康结果，也不接受新任务。启动时发现损坏存储且没有可用成对备份时，同一分支会附上 `startup_error`。

## 运行与排查

无需设置这些变量即可查看 `claw-gateway --help` 和 `claw-gateway --version`。从源码运行时使用 `cargo run --locked -p claw-gateway -- --help`。可复制的 FakeIo 启动、健康查询和 ACK 示例见 [Microduck 离线入门](../../docs/microduck-offline-quickstart.md)。

启动时出现 `FSQ_GATEWAY_SOCKET is required`、`FSQ_GATEWAY_PRINCIPAL is required` 或 `FSQ_GATEWAY_TOKEN is required`，请填写对应环境变量。身份仅允许 1 至 64 个 ASCII 字母、数字、点、下划线或连字符。

- HTTP 401 首次打开页面时触发浏览器登录。反复出现时核对 Basic 用户名和密码，或 API 客户端的 Bearer 凭据。
- HTTP 403 检查浏览器请求来源及写请求头，并核对宿主操作者和线程归属。
- HTTP 502 `unavailable` 表示网关无法得到宿主响应。检查宿主是否运行、两个进程是否使用同一账户，以及 socket 路径是否一致。

如果宿主报告 `headless mode requires an inspection-only configuration`，请检查全局配置和当前目录配置。无界面宿主拒绝包含 `[robot]` 的配置。Microduck 巡检需要启用 `microduck` feature 并在启动宿主时指定 `--microduck-socket`。

SSE 建连先发快照。序号缺口时按页读取，先结束数据库事务再发送，无法保证连续时刷新快照或关闭连接。活跃任务的页及发送副本共预留两倍页字节。历史任务或没有活跃额度时直接发送快照，其内存由服务组总限制约束。重连后使用新快照。

宿主会登记进程并持有运行期间的重启许可。重新启动前先停止旧宿主，在同一配置目录运行 `claw restart-state` 查看状态，并按提示使用 `claw restart-permit`。登记或许可不可用时，启动会报错；可使用只读诊断检查状态。

## 可选模型转发

同时设置 `FSQ_GATEWAY_MODEL_SOCKET` 与 `FSQ_GATEWAY_MODEL_URL`。宿主通过 `--model-socket` 连接该 socket。处理 HTTP 请求和提供模型 socket 的必须是同一个网关进程。上游接收 `claw_api::ChatRequest` JSON，返回未压缩的 `claw_api::Response` JSON。`FSQ_GATEWAY_MODEL_TOKEN` 设置可选上游 Bearer 凭据。地址使用 HTTPS，开发替身可使用回环 IP 的 HTTP。转发以完整响应为单位，宿主断开会关闭本地上游连接。模型 socket 使用私有父目录，程序启动时保留已存在的路径以供操作者检查。

上游连接关闭只表示本地请求停止，不能证明远端模型计算已经结束。结果不明时请保留原 `request_id`，查询原运行；不要通过创建新请求绕过隔离。模型接口是否支持查询或确认取消，必须由接入方提供证据。

## 构建与验证

修改 [app.ts](ui/app.ts) 后按[开发工具链](../../docs/DEV.md#开发工具链)生成并核对 [app.js](ui/app.js)，运行类型检查和浏览器回归。Cargo 将 [HTML](ui/index.html)、[样式](ui/styles.css)和生成的 JavaScript 嵌入网关，板端只需部署构建产物。交互要求和手工验收见[跨端设计规范](../../DESIGN.md#机器人与嵌入式控制台)及[界面评审表](../../docs/UI_UX_SCORECARD.md)。

在 Linux 运行 `cargo test --locked -p claw-gateway` 和 `cargo clippy --locked -p claw-gateway --all-targets -- -D warnings`。使用[离线联调脚本](../../tools/embodied/README.md)验证网关、宿主和固定 Microduck FakeIo。
