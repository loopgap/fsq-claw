# Rust 网关

网关是 Linux 上的可选进程。它把 HTTP 和 SSE 请求转给同一用户运行的 `claw serve`。Rust 宿主负责运行状态、权限、确认、审计和恢复。网关通过配置绑定一个宿主和操作者。

在仓库根构建并运行 `cargo run --locked -p claw-gateway`。先设置 `FSQ_GATEWAY_SOCKET` 为宿主 socket 路径，`FSQ_GATEWAY_PRINCIPAL` 为宿主的 `--principal`，再设置 `FSQ_GATEWAY_TOKEN`。HTTP 客户端发送 `Authorization: Bearer <token>`。服务默认监听 `127.0.0.1:8080`。使用 `FSQ_GATEWAY_LISTEN` 改变监听地址时，由部署端提供 HTTPS 和访问限制。

宿主会在同一私有目录为 `runtime.sock` 创建 `runtime.control.sock`；网关从 `FSQ_GATEWAY_SOCKET` 自动推导该路径。控制 socket 接受查询、事件、确认、取消和 ACK，不接受新任务。两条 socket 均限制连接数并校验本地用户。启动失败时先确认旧进程已经停止，再检查是否存在遗留 socket；程序不会覆盖已有路径。

旧版 v1 直连保留健康查询和控制操作，计时从宿主收到连接开始；在线任务需要支持预算协议和活性检查的当前网关。网关不会在宿主不支持新协议时自动放宽期限重发。

网关最多同时保持 64 个 HTTP 连接，其中最多 32 个可占用提交入口；请求头最长等待 2 秒。32 个慢提交不会占用宿主控制 socket 的独立名额。请求头尚未完整时，64 个 HTTP 连接仍可能被暂时占满，直到超时或断开；紧急控制应使用设备官方控制路径。

`FSQ_RESOURCE_PROFILE` 可设为 `diagnostic`、`full` 或 `restricted`，宿主和网关必须一致；未设置时为 `diagnostic`，只允许 `microduck health` 等只读诊断。`full` 和 `restricted` 需要已配置的系统服务组实际满足内存、进程数、交换空间、可用内存和 robotd 控制域隔离检查；程序只读取这些状态，不替操作者安装或修改系统限制。部署时必须限制对 cgroup 成员和限制文件的写权限，避免运行中的进程被移出已核查的服务组。检查不通过或无法确认时，在线模型不可用，诊断仍可使用。故障解除后须持续观测健康条件 60 秒才能重新允许在线任务。`GET /v1/runtime` 的 `resource_limits` 是配置快照，`resource_status` 是当前检查结果，`null` 表示未知而非零；`resource_usage` 是运行时实际准入计数。这些信息不是设备实测或板上容量证明。

进程检查要求宿主、网关和 robotd 均为受信进程，且不向其他进程转交已连接的 socket。检查使用进程启动标识和同一连接的活性往返，结果是当时的观测；运行中每秒复核。它不提供针对恶意同 UID 进程、root 或 socket 转交的原子身份保证。

在线检查还要求 socket 所有者与连接的对端 UID 一致；使用系统服务的 socket 激活时，若所有者或对端凭据不匹配，在线任务会保持不可用。请核对服务启动方式和 socket 权限，仍可使用只读健康查询。

修改资源限制需要重启宿主和网关。已经建立的事件连接保留建立时的限制；当前宿主给出更严格的限制时，读取页会采用较小值。

若存储恢复等待核对，`GET /v1/runtime` 返回 `mode: "storage_recovery"` 和真实 `storage_diagnostic`；此时不提供线程、快照指纹或设备健康结果，也不接受新任务。启动时发现损坏存储且没有可用成对备份时，同一分支会附上 `startup_error`。

无需设置这些变量即可查看 `claw-gateway --help` 和 `claw-gateway --version`；从源码运行时使用 `cargo run --locked -p claw-gateway -- --help`。可复制的 FakeIo 启动、健康查询和 ACK 示例见 [Microduck 离线入门](../../README.md#microduck-离线入门)。

启动时出现 `FSQ_GATEWAY_SOCKET is required`、`FSQ_GATEWAY_PRINCIPAL is required` 或 `FSQ_GATEWAY_TOKEN is required`，请填写对应环境变量；身份仅允许 1 至 64 个 ASCII 字母、数字、点、下划线或连字符。HTTP 401 表示 token 不匹配；403 请核对操作者身份；502 `unavailable` 表示网关无法得到宿主响应，请检查宿主是否运行、两个进程是否使用同一账户，以及 socket 路径是否一致。`GET /v1/runtime` 返回 `microduck` 只表示宿主配置了该能力，实际健康状态须运行 `microduck health` 并查看结果。

如果宿主报告 `headless mode requires an inspection-only configuration`，请检查全局配置和当前目录配置中的 `[robot]`；无界面宿主只接受不含该配置的巡检模式。

先用 `GET /v1/runtime` 获取线程和当前快照指纹，再提交 `POST /v1/runs`。重试提交时使用同一 `request_id` 和请求内容。确认必须携带当前等待动作的 `snapshot_fingerprint` 和 `sequence`。SSE 建连先发快照；序号缺口时按页读取，先结束数据库事务再发送，无法保证连续时刷新快照或关闭连接。活跃任务的页及发送副本共预留两倍页字节；历史任务或没有活跃额度时直接发送快照，其内存由服务组总限制约束。重连后使用新快照。运行请求、事件及错误见 [HTTP OpenAPI](../../docs/specs/claw-http-v1.openapi.json)。

宿主会登记进程并持有运行期间的重启许可。重新启动前先停止旧宿主，在同一配置目录运行 `claw restart-state` 查看状态，并按提示使用 `claw restart-permit`。登记或许可不可用时，启动会报错；可使用只读诊断检查状态。

可选模型转发同时设置 `FSQ_GATEWAY_MODEL_SOCKET` 与 `FSQ_GATEWAY_MODEL_URL`。宿主通过 `--model-socket` 连接该 socket；处理 HTTP 请求和提供模型 socket 的必须是同一个网关进程。上游接收 `claw_api::ChatRequest` JSON，返回未压缩的 `claw_api::Response` JSON。`FSQ_GATEWAY_MODEL_TOKEN` 设置可选上游 Bearer 凭据。地址使用 HTTPS，开发替身可使用回环 IP 的 HTTP。转发以完整响应为单位，宿主断开会关闭本地上游连接。模型 socket 使用私有父目录，程序启动时保留已存在的路径以供操作者检查。

上游连接关闭只表示本地请求停止，不能证明远端模型计算已经结束。结果不明时请保留原 `request_id`，查询原运行；不要通过创建新请求绕过隔离。模型接口是否支持查询或确认取消，必须由接入方提供证据。

在 Linux 运行 `cargo test --locked -p claw-gateway` 和 `cargo clippy --locked -p claw-gateway --all-targets -- -D warnings`。使用 [离线联调脚本](../../tools/embodied/README.md) 验证网关、宿主和固定 Microduck FakeIo。
