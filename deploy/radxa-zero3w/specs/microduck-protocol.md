# Microduck / robotd 协议、参数与限额规范

> 状态：只读源码盘点。本文件不运行构建、不连接板卡、不修改源码；所有“实测”数字均转引仓库已有证据并标注局限。
> 工作区基线：HEAD `38ceb4c`。任务书写的 `777c4bf` 是其父提交；`777c4bf..HEAD` 只改 `scripts/quality-check.ps1` 与 `tests/quality_test_execution.ps1`，不涉及本规范。
> 上游基线：`d13be2c1a2f4b1e0b0e499b08b92f870518b1384`（`.tmp/microduck-upstream`，工作树干净）。
> 补丁：`integrations/microduck/robotd-agent.patch`，新增 `robotd/src/agent.rs`，并改 `robotd/src/main.rs`、`robotd/src/intents.rs`。
> 引用约定：`文件:行` 均为仓库相对路径；patch 行号是补丁文件行号，不是应用后 `agent.rs` 的行号。
> 覆盖口径：robotd 操作员 socket 的 39 个可服务方法 + agent 通道 8 个方法；清单见附录 A。

---

## 0. 一页结论

| # | 结论 | 性质 | 主要证据 |
|---|---|---|---|
| 1 | 两个 Unix socket：`/run/robotd.sock`（操作员/人工）与 `/run/robotd-agent.sock`（agent 通道）；后者必须与前者不同，且只在 `--fake` 下存在 | 代码事实 | `robotd-agent.patch:28-57`；`.tmp/microduck-upstream/robotd/src/main.rs:236-237` |
| 2 | 换行分隔的 JSON-RPC 2.0，一行一个对象；帧上限 65536 字节（操作员按行负载计，agent 含换行），无批量、无长度前缀 | 代码事实 | `robotd/src/main.rs:69`；`robotd-agent.patch:261-263,742-753,807-809` |
| 3 | 操作员 socket 有 39 个可服务方法（38 个 dispatch 变体 + `head_imu.stream`）；`chorale.heard` 仅通知；`pad.input`/`tof.stream`/`chorale.beacon` 解析后返回未服务 | 代码事实 | `robotd/src/main.rs:5198-5672,4555,4594-4636`；`duck-ipc-proto/src/lib.rs:1793-1913` |
| 4 | agent 通道 7 个方法在 agent socket（`control/observe/applied/acquire/renew/move/stop`），`agent.release_manual` 只在**操作员** socket | 代码事实 | `robotd-agent.patch:774-806,833-985,128-141` |
| 5 | 租约固定 1000 ms；观测与 move deadline 的有效窗口为 250 ms；agent 速度分量上限 0.25（m/s、rad/s），仅 agent 通道检查 | 源码常量 + 代码路径 | `robotd-agent.patch:261-262,922-954` |
| 6 | `agent.renew` 存在，但只能把到期时间延到 `(当前到期, now+1000 ms]`，不能刷新 250 ms 意图窗口；生产代码没有自动续期调用点 | 代码事实 | `robotd-agent.patch:874-905`；`crates/claw-device-bridge/src/microduck_agent.rs:257-289` |
| 7 | 人工接管是粘性的：`MANUAL` 后新 `agent.acquire` 被拒；唯一出口是 `agent.release_manual`。操作员 `robot.stop` 也会把状态推进到 MANUAL | 代码事实 | `robotd-agent.patch:414-439,477-499,143-157,451-475` |
| 8 | 人工 50 Hz（fake、单连接、请求-响应）已测得 8,999/8,999 接受、0 busy、49.99 Hz | 历史实测 | `TEST-REPORT.md:331-332` |
| 9 | agent 50 Hz（fake、无 renew、每 0.9 s 重取租约）只到 47.6–49.0 Hz，每个租约内约 48–49 次接受后出现 1 次拒绝 | 历史实测 | `TEST-REPORT.md:387-401` |
| 10 | “agent 50 Hz 零拒绝”尚未实现/未验证：需要周期 `agent.renew`，源码有接口但无生产循环、无板级证据 | 结论边界 | `TEST-REPORT.md:401`；`docs/specs/2026-11-22-microduck-integrated-design.md:554` |
| 11 | 已部署二进制（2026-11-19，sha256 `d67093b3…`）早于 renew 提交 `0a8a053`（2026-11-27），不含 `invalid expiry` 文本；板上没有 renew | 构建事实 | 见 §11.3 |
| 12 | 当前镜像的 `20-microduck.conf` 只传 `--microduck-socket`，宿主只装配 `microduck_health`；motion 工具需要三个开关同时存在 | 代码/部署事实 | `image/templates/claw-host-microduck.conf:11`；`src/cli.rs:39-43`；`docs/DEV.md:67` |
| 13 | 全部协议证据来自 `--fake`/FakeIo；真实电机、真实急停、物理停止距离均未验证 | 证据边界 | `integrations/microduck/README.md:3,31` |

---

## 1. 传输与套接字

### 1.1 端点与角色

| 路径 | 角色 | 服务的方法 | 创建与权限 | 来源 |
|---|---|---|---|---|
| `/run/robotd.sock` | 操作员/人工通道（手柄、App、健康查询、“可信来源”） | 附录 A 的 39 个方法，加 `agent.release_manual` | `--socket` 默认值；`claim_socket` 绑定并 chmod 0660；目录 0750（systemd） | `robotd/src/main.rs:236-237,67,4277-4320`；`robotd.service:8-14` |
| `/run/robotd-agent.sock` | agent 独占租约通道 | `agent.control`、`agent.observe`、`agent.applied`、`agent.acquire`、`agent.renew`、`agent.move`、`agent.stop` | `--agent-socket`，参数声明 `requires = "fake"`；必须与操作员 socket 不同；同 0660 | `robotd-agent.patch:13-19,28-57,989-1007` |
| `<socket>.lock` | 单实例锁 | 不对外 | 同目录锁文件，`try_lock`；占用时报 `AddrInUse` “another robotd owns this socket” | `robotd/src/main.rs:4238-4273` |

要点：

- socket 是文件系统路径，不是抽象命名空间；客户端必须能穿过父目录权限。systemd 的 `RuntimeDirectory=robotd` 只给 `/run/robotd` 0750，`claw` 通过 `SupplementaryGroups=robot` 取得 0660 访问权（`robotd.service:8-14`）。
- 两个 socket 不提供身份认证；同一 socket 上的所有客户端属于同一信任集合（`integrations/microduck/README.md:20`）。agent 通道“每连接一个 owner”只是仲裁，不是鉴权。
- `--agent-socket` 只在 `--fake` 下被接受；与 `--socket` 相同路径启动即失败，错误文本 `agent socket must differ from operator socket`（`robotd-agent.patch:28-57`）。
- 已部署单元固定为 `ExecStart=/opt/fsq-claw/bin/robotd --fake --no-policy --socket /run/robotd.sock --agent-socket /run/robotd-agent.sock`（`robotd.service:28`）。
- 宿主侧开关：

| 开关 | 装配 | 约束 | 来源 |
|---|---|---|---|
| `--microduck-socket` | 只装配 `microduck_health` | 无 | `docs/DEV.md:67` |
| `--microduck-agent-socket` + `--allow-motion` | 装配 `microduck_motion` | 两者必须同时给，且与操作员 socket 不同；motion 还需 `microduck_socket` | `src/cli.rs:39-43` |

- **部署缺口（事实）**：当前 drop-in 只传 `--microduck-socket`，板上宿主只注册健康工具，不注册 motion 工具；即使 agent socket 已由 robotd 提供，产品路径也没有暴露 move/stop（`image/templates/claw-host-microduck.conf:11`；对照 README:140 的旧说法）。

### 1.2 信封与一行的含义

请求（客户端 → robotd）：

| 字段 | 类型 | 必填 | 说明 |
|---|---|---|---|
| `jsonrpc` | string | 是 | 必须是 `\"2.0\"`；不匹配返回 `-32600 invalid request` |
| `id` | number/string（操作员）；u64（agent） | 否 | 无 `id` = 通知，不回包；agent 通道对非 u64/缺失 `id` **静默丢弃**（无回包） |
| `method` | string | 是 | 见 §3/§4 与附录 A |
| `params` | object | 视方法 | 无参数方法可省略；有参数方法省略会被 serde 当作 `null` 解码失败（`-32602`），`{\"params\":{}}` 才走默认值 |

响应：成功 `{\"jsonrpc\":\"2.0\",\"id\":...,\"result\":...}`，失败 `{\"jsonrpc\":\"2.0\",\"id\":...,\"error\":{\"code\":...,\"message\":...}}`；`id` 原样回显。没有批量数组、没有 `Content-Length`、没有分片。

操作员与 agent 通道的信封差异：

| 项目 | 操作员 socket | agent socket | 来源 |
|---|---|---|---|
| `id` 类型 | `Id` 为 `Number(u64)` 或 `String` | 只接受 `as_u64()`；其他类型/缺失直接 continue，**不回错误** | `duck-ipc-proto/src/lib.rs:1115-1121`；`robotd-agent.patch:767` |
| 解析错误 | `-32700`，message 为 serde 文本 | 固定字面量 `parse error`，`id:null` | `robotd/src/main.rs:4519-4535`；`robotd-agent.patch:763-766` |
| 通知 | 按 `Call` 分发，可改状态，无回包 | **所有通知被忽略**（取不到 u64 id 就 continue） | 同上 |
| 未知方法 | `-32601 unknown method \"<name>\"`（不在 `Call::parse`）或 `<m> is not served by robotd` | `method unavailable` | `duck-ipc-proto/src/lib.rs:1906-1910`；`robotd/src/main.rs:5664-5669`；`robotd-agent.patch:906-908` |

### 1.3 帧上限

| 方向/层 | 上限 | 超限行为 | 来源 |
|---|---|---|---|
| 操作员请求行 | 64 KiB（行负载 ≤65536，换行不计；含换行 ≤65537） | `-32600`；message 以 `request too large` 开头；连接继续 | `robotd/src/main.rs:69,4520-4530` |
| agent 请求行 | 65536，实际 JSON ≤65535 字节 | 读端返回 `frame too large`，连接关闭（无 JSON 回包） | `robotd-agent.patch:263,742-753` |
| agent 响应 | ≤65536 含换行 | 构造失败 `response too large`，连接关闭 | `robotd-agent.patch:807-810` |
| Claw 健康客户端 | 16384 字节响应（含换行），必须看到行尾换行 | `oversized or incomplete robot.health response`；连接只发一次请求 | `crates/claw-api/src/microduck.rs:14`；`crates/claw-device-bridge/src/microduck.rs:55-63` |
| Claw agent 客户端 | `MAX_FRAME` 65536（含换行） | `request frame too large` / `oversized or incomplete response` | `crates/claw-device-bridge/src/microduck_agent.rs:11,376-396` |

补充：没有“零长度行”错误路径；空行在操作员 socket 被跳过，agent socket 读到空行仍当 JSON 解析失败。两边都要求行尾换行；EOF 视为断线，已持有的租约/人工锁由断线处理撤销。

### 1.4 超时

| 层 | 超时 | 覆盖范围/语义 | 来源 |
|---|---|---|---|
| robotd 操作员连接 | **无空闲超时** | `BufReader::lines()` 永久等待；慢请求会阻塞同一连接后续行 | `robotd/src/main.rs:4418-4585` |
| robotd agent 连接 | **无空闲超时** | 同上；无读超时关闭 | `robotd-agent.patch:755-816` |
| `agent.observe` 内部 | 250 ms | 等一帧满足 `t_ns>0` 且 age≤250 ms 的 `robot.state`；超时返回 `observation unavailable` | `robotd-agent.patch:776-795` |
| `agent.move` 截止时间 | `(now, now+250]` | 服务端接收时检查；过期或超出 250 ms 即拒绝 | `robotd-agent.patch:922-932` |
| Claw 健康 RPC | 2000 ms（`HEALTH_TIMEOUT_MS`） | 覆盖 connect+write+read | `crates/claw-api/src/microduck.rs:12`；`crates/claw-device-bridge/src/microduck.rs:39-45` |
| Claw motion 单请求 | 2000 ms（`MOTION_TIMEOUT_MS`） | 覆盖该请求的 write+read；超时使本地租约失效，move 变成 `Uncertain` | `crates/claw-api/src/microduck.rs:23`；`crates/claw-device-bridge/src/microduck_agent.rs:424-442` |
| Claw motion 工具持有 | 350 ms | 250 ms 意图窗口 + 100 ms 余量；连接保持到窗口结束，提前断开等于立刻撤销 | `crates/claw-tools/src/robot.rs:463,938` |
| 测试/探针客户端 | 5 s（full_load）、2 s（探针） | 脚本自己的 socket 超时，不是协议 | `deploy/radxa-zero3w/tests/full-load/full_load.py:297-324` |

结论：robotd 没有“请求超时”错误。客户端必须自己设超时，并在超时后按“结果未知”处理（只有 `agent.stop` 语义上可安全重发，见 §3.9）。

### 1.5 socket 生命周期

- 绑定前查路径：存在且不是 socket → 拒绝覆盖，错误 `the socket path exists and is not a socket; refusing to bind over it`（`robotd/src/main.rs:4277-4320`）。
- 存在且是 socket：先探测 1 s；只有 `ConnectionRefused` 才删陈旧 socket；否则报占用。异常退出的 socket 文件不会静默覆盖。
- 绑定后 chmod 0660；`/run` 是 tmpfs，重启即消失。单实例锁在 `<socket>.lock`。
- agent accept 序号从 1 递增，跳过 `u64::MAX`；连接号是 owner 身份的一部分，重连必然是新号（`robotd-agent.patch:989-1007,279-294`）。

---

## 2. 错误码与错误文本

### 2.1 标准 JSON-RPC 码

| 码 | 名称 | 触发 | 文本示例 | 来源 |
|---:|---|---|---|---|
| -32700 | PARSE_ERROR | 行不是合法 JSON | 操作员：serde 文本；agent：固定 `parse error` | `duck-ipc-proto/src/lib.rs:1074`；`robotd-agent.patch:763-766` |
| -32600 | INVALID_REQUEST | `jsonrpc` 不是 2.0；操作员行 >64 KiB | `invalid request`；`request too large...` | `duck-ipc-proto/src/lib.rs:1075`；`robotd/src/main.rs:4520-4535` |
| -32601 | METHOD_NOT_FOUND | 未知方法；已解析但 robotd 不服务 | `unknown method \"x\"`；`x is not served by robotd`；agent：`method unavailable` | `duck-ipc-proto/src/lib.rs:1076,1906-1910`；`robotd/src/main.rs:5664-5669`；`robotd-agent.patch:906-908` |
| -32602 | INVALID_PARAMS | 参数缺失/类型错；agent expiry/action_id/sequence/deadline | serde 文本；`invalid expiry`、`invalid action_id`、`invalid sequence`、`invalid deadline` | `duck-ipc-proto/src/lib.rs:1077,1794-1797`；`robotd-agent.patch:874-877,909-921` |
| -32603 | INTERNAL_ERROR | 服务端忙/状态不允许 | `busy`（agent 锁竞争、manual 交接未完成、manual 请求并发）；`unavailable`（stop 无法登记、manual 请求不可用） | `duck-ipc-proto/src/lib.rs:1078`；`robotd-agent.patch:659-663,689-740` |

### 2.2 agent 通道专用码

| 码 | 文本（逐字） | 触发 | 来源 |
|---:|---|---|---|
| -32000 | `unavailable` | session 未初始化 | `robotd-agent.patch:827-829` |
| -32000 | `control unavailable` | 已有 owner；gate 有 PENDING/MANUAL；owner_connection 竞争失败 | `robotd-agent.patch:836-873` |
| -32000 | `expired or invalid control` | renew/move/stop 的会话、租约、序号、截止时间、owner、gate 任一条件不满足；race 后再检查失败 | `robotd-agent.patch:884-905,922-932,959-966,975-984` |
| -32000 | `observation or velocity invalid` | move 的 observation 不是本连接最新值、为 0、年龄>250 ms，或速度非有限/绝对值>0.25 | `robotd-agent.patch:933-955` |
| -32602 | `invalid velocity` | 理论兜底（正常不可达） | `robotd-agent.patch:956-958` |
| -32000 | `observation unavailable` | 250 ms 内没有新的、时间戳有效的状态帧 | `robotd-agent.patch:794` |
| -32000 | `busy` | agent 状态锁 try_lock 失败；manual 信号量被占；manual 交接中 gate 变了 | `robotd-agent.patch:791,804,689-740` |
| -32602 | `invalid expiry` | renew 的 `expires_ms` 缺失/不是 u64 | `robotd-agent.patch:874-877` |
| -32602 | `invalid action_id` / `invalid sequence` / `invalid deadline` | 字段缺失、类型错、空串、>128 字节、u64 溢出 | `robotd-agent.patch:909-921` |
| -32601 | `method unavailable` | agent socket 收到非 move/stop 的未知方法（含 hello/robot.health） | `robotd-agent.patch:906-908` |
| -32603 | `busy` | `agent.release_manual` 在 PENDING/IN_FLIGHT、锁竞争或 generation 溢出时 | `robotd-agent.patch:477-499,128-141` |

错误对象只有 `code` 和 `message`，**没有 `data`**（`duck-ipc-proto/src/lib.rs:2313-2320`；agent 的 `error()` 同）。客户端不得依赖 serde 的完整文本（随版本变化）；需要语义时匹配 code + 本表固定短语。

### 2.3 连接层错误

| 文本 | 含义 | 客户端可见性 | 来源 |
|---|---|---|---|
| `frame too large` | agent 请求行超 65536 | 连接直接关闭，读到 EOF/errno | `robotd-agent.patch:748` |
| `response too large` | agent 响应超 65536 | 同上 | `robotd-agent.patch:809` |
| `agent session already initialized` | 启动时重复初始化 | 进程启动失败 | `robotd-agent.patch:332-341` |
| `agent socket must differ from operator socket` | 两个 socket 同路径 | 进程启动失败 | `robotd-agent.patch:28-57` |
| `cannot initialize agent session` / `cannot claim agent socket` | 启动失败 | 进程启动失败 | 同上 |
| `another robotd owns this socket` | 锁被占 | 进程启动失败 | `robotd/src/main.rs:4244-4273` |

---

## 3. agent 通道方法规范

### 3.1 总表

| 方法 | socket | 参数（必填/默认） | 成功返回 | 主要拒绝 | 幂等/重试 | 来源 |
|---|---|---|---|---|---|---|
| `agent.control` | agent | 无（忽略 params） | `{session, pending, in_flight, manual}` | 无 | 只读，可重发 | `robotd-agent.patch:441-449,774-776` |
| `agent.observe` | agent | 无 | `{session, observation, captured_ms, state}` | `observation unavailable` / `busy` | 只读但**有副作用**：全局计数 +1，本连接旧观测被新值覆盖 | `robotd-agent.patch:776-795` |
| `agent.applied` | agent | 无 | `{applied: null}` 或最近写记录 | 无 | 只读，可重发 | `robotd-agent.patch:833-835` |
| `agent.acquire` | agent | 无 | `{session, lease, expires_ms}` | `control unavailable` | 不幂等；同一连接本地第二次即拒 | `robotd-agent.patch:836-873`；`microduck_agent.rs:237-248` |
| `agent.renew` | agent | `expires_ms`（u64，必填）、`session`、`lease` | `{session, lease, expires_ms}` | `invalid expiry` / `expired or invalid control` | 不幂等：必须严格递增且 ≤ now+1000 | `robotd-agent.patch:874-905` |
| `agent.move` | agent | `session`、`lease`、`action_id`、`sequence`、`deadline_ms`、`observation`、`vx`、`vy`、`vyaw`（全必填） | `{action_id, accepted:true}` | `expired or invalid control` / `observation or velocity invalid` / 参数类 -32602 | 不幂等：重复 sequence 被拒；action_id 只回显不去重 | `robotd-agent.patch:909-974` |
| `agent.stop` | agent | `session`、`lease`、`action_id`、`sequence`、`deadline_ms` | `{action_id, accepted:true}` | 同上（不含 observation） | 语义幂等，但重发同一 sequence 被拒 | `robotd-agent.patch:909-932,975-986` |
| `agent.release_manual` | **操作员** | 无 | `{released:true}` | `busy`（-32603） | 幂等：无人工锁时也成功 | `robotd-agent.patch:477-499,128-141` |

### 3.2 `agent.acquire`

- 语义：为本连接取得唯一 owner 租约；成功后重置 `sequence=0`、`generation+1`、`expires_ms=now+1000`；lease 字符串为 `<session>-<generation>`。
- 前置：session 已初始化；gate 无 PENDING|MANUAL；`state.owner` 为空；`owner_connection` 可从 0 CAS 到本连接；gate 在 CAS 前后未变。
- 返回：`{\"session\":\"<32 hex>\",\"lease\":\"<session>-<n>\",\"expires_ms\":<monotonic ms>}`。
- 失败：`-32000 control unavailable`。过期租约由 `handle()` 开头先撤销，再走 owner 检查。
- 断开连接 → owner 被撤销；租约到期 → 下一次任何 agent 请求先撤销，再处理。
- 客户端约束：`AgentClient::acquire()` 本地拒绝第二次调用（`lease already held`），一个连接只维护一个 lease（`microduck_agent.rs:237-248`）。

### 3.3 `agent.observe`

- 订阅 `robot.state_tx`，最多等 250 ms，取一帧 `t_ns>0` 且 `now_ms() - t_ns/1e6 ≤ 250` 的状态；然后 `observation += 1`，把 `(observation, captured_ms=t_ns/1e6)` 存进**本连接**的 `observations` map，返回同一帧。
- 关键点：
  - `observation` 是守护进程的**全局递增计数**（`state.observation`，每次 observe +1）；但每个连接只在 `observations` map 里保留自己最近一次的值（以连接号为键）。其他连接 observe 会推进全局计数，但不会使本连接的旧值失效（`robotd-agent.patch:785`）。
  - 状态帧只在 `state_tx.receiver_count() > 0` 时组装/发送（`robotd/src/main.rs:3936-3966`）；observe 自己订阅会产生 receiver。
  - `captured_ms` 是传感器读取时刻的单调时钟毫秒（`robotd/src/main.rs:2458-2472,3988`），不是发送时刻。
  - 每次 observe 都使该连接上一次 observation 失效：随后 move 必须用新值。
  - 得到帧但状态锁被占 → `busy`，且不递增计数（`robotd-agent.patch:780-792`）。
- 失败：`observation unavailable`（无新鲜帧）、`busy`（锁竞争）。
- 客户端：`AgentClient::observe()` 额外拒绝空 session 并断开本地连接（`microduck_agent.rs:206-215`）。

### 3.4 `agent.move`

| 字段 | 类型 | 单位/范围 | 校验 | 来源 |
|---|---|---|---|---|
| `session` | string | 32 个十六进制字符（16 字节随机数） | 必须等于当前 session | `robotd-agent.patch:332-341,925` |
| `lease` | string | `<session>-<gen>` | 必须等于当前 lease | `robotd-agent.patch:867,926` |
| `action_id` | string | 1..128 字节 | 空/超长 → `-32602 invalid action_id` | `robotd-agent.patch:909-915` |
| `sequence` | u64 | 从 1 起严格递增 | `sequence <= state.sequence` → `expired or invalid control` | `robotd-agent.patch:916-918,927` |
| `deadline_ms` | u64 | 单调时钟毫秒 | 必须 `now < deadline ≤ now+250` | `robotd-agent.patch:919-921,928-931` |
| `observation` | u64 | 本连接最近一次 observe 计数 | 相等、非 0、captured 年龄 ≤250 ms | `robotd-agent.patch:933-949` |
| `vx` | f64 | m/s，前向为正 | 有限且 abs ≤0.25 | `robotd-agent.patch:950-955`；`duck-ipc-proto/src/lib.rs:2398-2406` |
| `vy` | f64 | m/s，左为正 | 同上 | 同上 |
| `vyaw` | f64 | rad/s，左转为正 | 同上 | 同上 |

处理顺序（返回第一个命中的错误）：session → 过期 owner 撤销 → 方法名 → action_id/sequence/deadline 形状 → 公共栅栏（gate、owner、session、lease、sequence、deadline）→ observation/速度 → gate CAS 再检查 → `generation+1`、写 twist、记录 command、`active_command=true` → 返回 accepted。

注意：

- **ACK 只表示“已登记意图”**，不表示控制周期已写总线、更不表示物理运动。证明写入必须查 `agent.applied`（fake 专有）。
- 每个成功 move 把 `generation` 再 +1；上一拍控制循环持有的 generation 失效，下一拍才应用新 twist。这把“只应用最新命令”做成栅栏，不改变 lease 字符串。
- 0.25 只在 agent 通道检查，不是设备安全限值；人工 `robot.move` 不检查（`README.md:26`）。
- 同一 sequence 重发（ACK 丢失）会被当旧命令拒绝，故 move **不可自动重试**；客户端把超时/断线映射为 `Uncertain{action_id}`（`microduck_agent.rs:424-442`；`robot.rs:528-539`）。

### 3.5 `agent.stop`

- 参数：`session`、`lease`、`action_id`、`sequence`、`deadline_ms`；不接受 observation/速度。
- 公共栅栏与 move 相同；成功后 `Arbitration::revoke`：清 owner、owner_connection→0、`generation+1`、`active_command=false`、`intents.stop()`（立即把 twist 置零供下一拍使用）。
- **不设置** PENDING/MANUAL；stop 后可立即在同一/新连接 `agent.acquire`（`test_fake_socket.py:104-105`）。
- ACK 只证明停止意图已登记并撤销租约；不证明总线写入、物理静止或急停（README:27）。
- 重发同一请求会因 sequence 或 lease 失效被拒；语义可重复，协议不保证同一请求幂等。

### 3.6 `agent.renew`

- 语义：把当前租约的到期时间改为绝对 `expires_ms`，不改变 lease/sequence，不刷新 move 的 250 ms 意图窗口。
- 参数：`expires_ms` 必填 u64；`session`、`lease` 必填且逐字匹配。
- 约束（全部满足才成功）：非 PENDING/MANUAL；本连接仍是 owner；session/lease 匹配；`expires_ms > state.expires_ms`；`expires_ms > now`；`expires_ms ≤ now+1000`。
- 先撤销“已过 deadline 或观测陈旧”的 active command，再检查；因此 renew **不能复活**已过期/陈旧的命令。
- 失败统一 `-32000 expired or invalid control`（缺字段是 `-32602 invalid expiry`）。
- 客户端：`AgentClient::renew()` 本地先要求严格大于旧值，等待期间先移除本地 lease；成功且回显一致才恢复，拒绝时若连接仍在则恢复旧 lease（`microduck_agent.rs:257-289`）。
- **实现状态**：源码存在；生产路径没有调用点（仅测试），motion 工具不续期；已部署 2026-11-19 二进制没有该路径（§11.3）。

### 3.7 `agent.applied`

- 返回**全局最近一条**成功写入 FakeIo 的控制周期记录，或 null；字段 `{session, lease, action_id, sequence, observation, applied_ms}`，`applied_ms` 是写入后的单调时钟毫秒。
- 只在 `safety.apply` 成功返回后记录；记录条件为 `record.lease != state.lease || record.sequence != state.sequence`，防止同一命令重复覆盖（`robotd-agent.patch:527-579`）。
- 陷阱：记录单槽、会被覆盖；stop 不产生记录；人工接管/换租约不清空记录。必须同时匹配 lease/action_id/sequence/observation 才算“本条被写入”（README:28）。写入的 twist 可能被 safety 门控为零，记录不证明速度生效或物理动作完成。

### 3.8 `agent.control`

- 不取状态锁，返回 `{session, pending, in_flight, manual}`：
  - `pending = gate & PENDING != 0`：人工交接还在等旧控制周期结束；
  - `in_flight = gate & IN_FLIGHT != 0`：受仲裁保护的 `safety.apply` 尚未返回；
  - `manual = gate & (PENDING|MANUAL) == MANUAL`：人工锁已完成。**只有 `pending:false && manual:true` 才算交接完成**（README:29）。
- 其他 agent 方法在状态锁忙时 `busy`；`agent.control` 仍可用，适合排障。

### 3.9 幂等性与重试矩阵

| 方法 | 重复发送的后果 | 自动重试 | 依据 |
|---|---|---|---|
| `agent.observe` | 产生新 observation，旧值失效，计数继续增长 | 可以（只读语义，但会改变本连接最新 observation） | `robotd-agent.patch:782-785` |
| `agent.applied` / `agent.control` | 无副作用 | 可以 | `robotd-agent.patch:774-776,833-835` |
| `agent.acquire` | 同一连接本地拒绝；换连接被 owner/gate 拒绝 | 不可盲目重试；先 `control`/`release_manual` 判态 | `microduck_agent.rs:237-248` |
| `agent.renew` | 相同 expiry 被拒；必须递增 | 只在能判定连接仍有效时重算新 expiry；丢失回包应先停 | `robotd-agent.patch:889-891` |
| `agent.move` | 旧 sequence 被拒；若已执行则无法判断 | **禁止**自动重试（`Uncertain`） | `robot.rs:528-539` |
| `agent.stop` | 同一请求被拒；新租约下可再发 | 语义可重发，但必须有效租约/新 sequence | `robotd-agent.patch:922-932` |
| `agent.release_manual` | 返回 released:true | 可以 | `robotd-agent.patch:477-499` |

### 3.10 断线与过期

- agent 连接关闭：`disconnect(number)` 移除该连接 observation，若它是 owner 则 revoke（清 owner、速度归零、generation+1），释放 owner_connection。断开是隐式 stop（README:27）。
- 过期：`handle()` 开头若 `owner.is_some() && now >= expires_ms` 就撤销；后续 move/stop 按无 owner 处理，返回 `expired or invalid control`（`robotd-agent.patch:830-832`）。
- 人工接管进行中（PENDING）不会被普通 agent 请求清掉；必须等控制周期 `complete_manual` 或人工 `release_manual`。
- agent 连接结束（EOF/读写错误/响应过大）：`disconnect()` 会先 `register_disconnect`（owner_connection=DISCONNECTING_OWNER，置 PENDING/DISCONNECTED，发布零速度），再在同一调用里完成撤销；窗口内 agent 请求被拒（`robotd-agent.patch:581-649`）。

---

## 4. 操作员 socket 的集成面

清单见附录 A。对集成最重要的分类：

| 类别 | 方法 | 行为 |
|---|---|---|
| 仲裁豁免（只读/查询/订阅） | `hello`、`robot.health`、`robot.modelApi`、`robot.safeToRestart`、`robot.remoteSessionActive`、`robot.model`、`robot.vetbook`、`robot.vetbookTally`、`robot.policies`、`robot.mode`、`robot.skills`、`pad.bindings`、`robot.subscribe`、`chorale.subscribe`、`head_imu.stream` | 直接 dispatch；不触发人工接管，不检查 agent 租约 |
| 人工动作（22 个 manual_call） | `robot.move`、`robot.head`、`robot.look`、`robot.stop`、`robot.enable`、`robot.init`、`robot.relax`、`robot.rebootMotors`、`robot.rest`、`robot.do`、`robot.pose`、`robot.mouth`、`robot.sound`、`robot.theremin`、`robot.chorale`、`chorale.heard`、`robot.shutdown`、`robot.setMode`、`robot.loadPolicy`、`robot.reloadPolicies`、`robot.setSkill`、`robot.removeSkill` | 请求/通知先 begin_manual；成功后 PENDING→MANUAL，并撤销 agent 租约 |
| 解析但不服务 | `pad.input`、`tof.stream`、`chorale.beacon` | `-32601 ... is not served by robotd` |
| 仅通知 | `chorale.heard` | 通知走 apply_intent 记录节拍；带 id 请求落 dispatch 兜底，返回 `chorale.heard is not served by robotd` |

注意：

- `robot.flashlight` **不在** manual_call 列表（`robotd-agent.patch:187-213`）。它直接 dispatch，可在 agent 持租约时改变灯效，不触发人工接管；`pad.bind`、`robot.vetbookNote` 同样绕过仲裁。
- `robot.stop` 在列表里，但在 manual_call 之前就被专门拦截（`robotd-agent.patch:143-157`），不经过 manual_request；接管效果来自 `motion_event(stop)` 置 PENDING，再由控制周期 complete_manual 置 MANUAL。
- `agent.release_manual` 是唯一在操作员 socket 上的 agent 方法，且在 as_call 之前特判（`robotd-agent.patch:128-141`）。

### 4.1 `robot.health`

- 请求：`{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"robot.health\"}`（无参数；`params:{}` 也可）。
- 结果字段：

| 字段 | 类型 | 缺省/含义 | 来源 |
|---|---|---|---|
| `healthy` | bool | 必填；守护进程健康裁决 | `duck-ipc-proto/src/lib.rs:3912-3913` |
| `degraded` | bool | 缺省 false；仅 healthy:false 时有意义，表示原因在板卡 | 同上 :3925-3926 |
| `reason` | string? | 缺失=无说明 | 同上 :3927-3928 |
| `battery` | object? | 缺失=未读到；报告但不参与裁决 | 同上 :3940-3941 |
| `motors` | object? | 最热舵机；同上 | 同上 :3944-3945 |
| `cpu_temp_c` | number? | SoC 温度；缺失=非 Linux/无 thermal | 同上 :3954-3955 |
| `cpu_throttle` | object? | 调频/降频；缺失=无 cpufreq | 同上 :3964-3965 |
| `control_loop` | object? | target_hz、achieved_hz?、ticks、missed、last_tick_age_ms | 同上 :3972-4000 |
| `bus` | object | 总是存在；零值有意义 | 同上 :3976-3977,4007-4015 |
| `imu` | object? | 缺失=旧 daemon | 同上 :3979-3980 |

- Claw 客户端只取 `healthy`、`degraded`、`reason`、`cpu_temp_c`，忽略其余；`degraded` 缺失按 false（`crates/claw-device-bridge/src/microduck.rs:14-25`）。
- 客户端校验：`jsonrpc==\"2.0\"`、`id==1`、恰好一个 result/error、行尾换行、≤16 KiB；每连接只发一次（同上 :53-94）。
- **健康阈值不是 50 Hz**：默认 `UpdateGate.min_achieved_hz=45.0`（50 的 90%），`stall_periods=25`、`boot_deadline_s=60`；`loop.target_hz` 才是 50（`robotd-params/src/lib.rs:2612-2637`）。`healthy:true` 不能证明 50 Hz。
- agent 持租约期间，操作员 socket 仍可查 health（`full_load.py:474-481`）。

### 4.2 `robot.move`（人工路径）

- 通知（无 id）：manual_notification 先匹配 RobotMove，调 `manual_move(..., None)`；motion_event 在 gate 无 MANUAL 时置 PENDING 并发布本次 twist。下一拍 complete_manual 看到 PENDING 且 sequence 匹配 → revoke + `intents.stop()` + gate 置 MANUAL；该拍 snapshot 用 MANUAL 分支把 motion.twist 覆盖到命令上，所以**触发接管的那条 move 会在下一拍被执行**（`robotd-agent.patch:666-681,451-475,501-525`）。
- 请求（有 id）：manual_request 先 begin_manual。首次调用先把 gate 推进到 PENDING；若此时尚未完成接管，条件 `gate & (PENDING|MANUAL) != MANUAL` 成立 → 返回 `-32603 busy`，**该条速度不执行**；调用方必须在接管完成后重发。因此常用一条“预热”请求（例如 `robot.enable`）把 gate 推到 MANUAL；**这条预热请求本身不会被 dispatch**，随后真正的 move 才执行。`TEST-REPORT.md:332` 记录收尾的 `robot.enable{on:false}` 首次 busy、重发成功，即这一窗口。
- 通知不回包；发送方无法知道自己的 move 是否被接受，只能靠后续状态/观察。
- 人工 twist 只保留最新值 + 原接收时间（README:20）；旧值不排队。

### 4.3 `robot.stop`（人工路径）

- 操作员 socket 上的 `robot.stop` 被特判：调用 `intents.agent.stop()`，成功返回 `IntentResult{accepted:true}`，失败返回 `-32603 unavailable`（`robotd-agent.patch:143-157`）。
- 效果：发布零 twist、置 PENDING；下一拍 complete_manual 撤销 agent（如有）并置 MANUAL。因此：
  - 停止意图在控制周期下一拍才完成接管，ACK 不代表总线已写零；
  - stop 后 gate 是 MANUAL，新 `agent.acquire` 被 `control unavailable` 拒绝，直到 `agent.release_manual`；
  - `robot.stop` 是“把控制权交回人工”的动作，不是“暂停 agent 一下”。
- 测试顺序敏感：`test_api47_seeded.py:171-172` 先 release_manual 再 robot.stop；`robot.stop` 之后 gate 会停在 MANUAL，后续若还要 agent 必须再 release 一次。

### 4.4 `robot.enable`

- 参数 `EnableParams{on: bool, toggle: bool=false}`（`duck-ipc-proto/src/lib.rs:3269-3288`）。`toggle=true` 翻转守护进程自己持有的开关，返回 `accepted:false` 是正常结果而非 JSON-RPC 错误（dispatch 注释 `robotd/src/main.rs:5576-5610`）。
- 是 manual_call：首次请求可能因接管未完成返回 busy；重发即可（`TEST-REPORT.md:332`）。
- `on:false` 不等于急停；停止仍应发 stop。

### 4.5 `hello` 与 API 版本

- 参数 `HelloParams{api_version: u32}`，`deny_unknown_fields`（`duck-ipc-proto/src/lib.rs:2386-2388,1800`）。
- 结果 `{api_version, daemon_version?, revision?}`（同上 :3520-3527）。当前 `API_VERSION=47`（:494）。
- 用途：板上确认部署二进制版本/API，是本规范“需实测”的第一条命令。测试期望 `{'api_version': 47}`（`test_api47_seeded.py:74-75`）。

### 4.6 `robot.subscribe` 与状态流

- 参数 `SubscribeParams{hz: Option<u32>}`（`duck-ipc-proto/src/lib.rs:3220-3225`）；hz 缺省/0 表示不降频。结果 `SubscribeResult`（:3237-3267）。
- 订阅后同一连接推送 `robot.state` 通知；只有存在订阅者时才组装状态帧（`robotd/src/main.rs:3936-3966`）。
- 状态帧至少应容忍：`t`、`t_ns`、`move{requested,applied,limited_by}`、`head`、`policy`、`safety`、`loop{hz,missed}`、`joints`、`targets`。测试断言这些键是超集（`test_api47_seeded.py:79-81`）。
- `head_imu.stream` 是另一条流（head_imu 通知），不占用 robot.subscribe（`robotd/src/main.rs:4555-4567`）。

### 4.7 人工交接状态机

~~~text
无锁 (agent 可用)
  ├─ 人工通知/请求(move/head/...) ──► PENDING ──下一拍 complete_manual──► MANUAL
  ├─ 人工 robot.stop ──────────────► PENDING ──下一拍 complete_manual──► MANUAL
  └─ agent.acquire ───────────────► AGENT(owner=连接, lease, expires=now+1000)

MANUAL
  ├─ agent.acquire ───────────────► 拒绝 control unavailable
  ├─ 人工请求 ────────────────────► 正常 dispatch（stop 仍走 stop 路径）
  └─ agent.release_manual ────────► 清 MANUAL + intents.stop()；不授予租约
~~~

- PENDING 期间人工请求 busy（通知不回复但会被处理）；agent.* 被栅栏拒绝；`agent.control` 仍可读。
- 交接完成没有时间上界承诺；正常 50 Hz 下约一拍（20 ms），同步 I/O 卡住时 PENDING 可持续（README:31）。
- `agent.release_manual` 在无人工锁时也返回 released:true，可作幂等清理；但要求 agent 已启用（`--agent-socket`），否则 busy（`robotd-agent.patch:477-499`）。

---

## 5. 控制契约常量与时限

### 5.1 常量

| 名称 | 值 | 作用域/含义 | 来源 |
|---|---:|---|---|
| `LEASE_MS` | 1000 | 租约绝对时长（acquire=now+1000；renew 上限 now+1000） | `robotd-agent.patch:262` |
| `MAX_AGE_MS` | 250 | 观测年龄上限；move deadline 最大前视；observe 内部等待 | `robotd-agent.patch:261` |
| `MAX_LINE` | 65536 | agent 帧/响应上限 65536（含换行）；操作员行负载 65536（换行不计） | `robotd-agent.patch:263`；`robotd/src/main.rs:69` |
| PENDING/IN_FLIGHT/MANUAL/FAILED/DISCONNECTED/EVENT | 1/2/4/8/16/32 | gate 位掩码；FLAGS=EVENT-1；DISCONNECTING_OWNER=u64::MAX | `robotd-agent.patch:264-271` |
| 速度上限 | 0.25 | agent move 的 vx/vy/vyaw 上限（非设备安全限值） | `robotd-agent.patch:950-955`；`README.md:26` |
| action_id 上限 | 128 字节 | agent 通道；Claw 发送前也检查 | `robotd-agent.patch:909-915`；`robot.rs:473` |
| 控制周期 | 50 Hz → 20 ms | 默认 `Control.hz=50` | `robotd-params/src/lib.rs:2612-2621` |
| 死区/看门狗 | 500 ms | `deadman_ms`：意图年龄超过它就把速度置零（不动头） | `robotd-params/src/lib.rs:2474-2483`；`duck-control/src/safety.rs:310-339` |
| 健康门槛 | 45 Hz | `min_achieved_hz=45.0`，非 move 门槛 | `robotd-params/src/lib.rs:2623-2637` |
| `MOTION_DEADLINE_HORIZON_MS` | 250 | Claw 客户端 deadline 前视 | `crates/claw-api/src/microduck.rs:30` |
| `MOTION_HOLD_MARGIN_MS` | 100 | Claw 工具保持连接多 100 ms | `robot.rs:463` |
| `FRESH_LEASE_SEQUENCE` | 1 | 新租约首条命令的 sequence | `robot.rs:468` |

### 5.2 时钟

- 协议内所有“绝对毫秒”是 Linux `CLOCK_MONOTONIC` 毫秒，不是墙上时钟：`proto::clock::monotonic_ns()/1_000_000`（`robotd-agent.patch:327-329`；`duck-ipc-proto/src/lib.rs:4302-4306`）。
- `captured_ms` = 传感器读取时刻（`robotd/src/main.rs:2458-2472,3988`），不是发送时刻；观测年龄 = 客户端当前 monotonic - captured_ms，包含发布/排队/传输。
- `expires_ms`/`deadline_ms` 只能与同一主机 monotonic 比较；跨机器/跨进程重启不可比。客户端用 `time.monotonic()*1000`（`full_load.py:43-44`；`microduck_agent_probe.py:125`）。
- 墙上时钟只用于人工日志/展示，不参与 fence。旧 harness 曾用墙上时钟导致 12 次接受，已修正（`TEST-REPORT.md:395-396`）。

### 5.3 acquire 时序

~~~text
客户端                          服务端
  agent.observe ───────────────► 取新鲜帧（≤250 ms）
  ◄──────── {session, observation, captured_ms, state}
  agent.acquire ───────────────► gate 无 PENDING/MANUAL；owner 空；CAS owner_connection
  ◄──────── {session, lease, expires_ms=now+1000}
  agent.move(sequence=1, deadline=captured+200, observation=上一步值)
~~~

- Claw 工具顺序是 observe → acquire，并在 acquire 后检查 `lease.session == observation.session`，防换会话后发旧观测（`robot.rs:859-868`）。
- acquire 不清空 applied；旧记录仍在，必须靠 lease/sequence/action_id 区分。
- `expires_ms` 是绝对值，不是剩余毫秒。

### 5.4 move 的 deadline 与观测

| 窗口 | 约束 | 检查点 | 失败文本 |
|---|---|---|---|
| 观测年龄 | `now - captured_ms ≤ 250` | move 接收时 | `observation or velocity invalid` |
| 命令 deadline | `now < deadline_ms ≤ now+250` | move 接收时 | `expired or invalid control` |
| 控制周期 | 写入前再检查 deadline 与观测年龄 | snapshot/apply | 该拍被跳过（不通知客户端） |
| 死区 | 意图年龄 >500 ms → 速度置零 | 控制周期 safety.gate | 无 RPC 错误；只能观察状态 |

推荐客户端算法：`deadline_ms = captured_ms + 200`，留 50 ms 余量；压测 harness 与探针如此（`full_load.py:452`；`microduck_agent_probe.py:129-144`）。`microduck_motion` 工具直接用 `captured_ms + MOTION_DEADLINE_HORIZON_MS`（+250，等于零传输余量，`crates/claw-tools/src/robot.rs:874-877`；`crates/claw-api/src/microduck.rs:30`）；跨进程 50 Hz 循环建议 +200。理论上限是 captured+250，但要求请求在该毫秒前到达并被处理，不适合跨进程保证。

### 5.5 stop 时序

- `agent.stop`：与 move 相同的会话/租约/序号/deadline 栅栏，成功后立刻 revoke（清 owner、零速度意图、generation+1），返回 accepted。
- 操作员 `robot.stop`：进入 PENDING，下一拍完成 MANUAL 接管；ACK 只表示意图登记。
- 物理停止时间 = 下一控制周期写入 + 总线/驱动/机械响应，源码无法给出上界；不得把 ACK 当停止距离证据。

### 5.6 renew 时序

- 只能在租约仍有效时续；`expires_ms` 必须落在 `(当前 expires_ms, now+1000]`。
- 续期不改变 lease/sequence/observation，也不延长单条 move 的 250 ms deadline。
- 建议续期点：到期前 200–500 ms 发一次，把 expiry 推到 now+900 左右，留 100 ms 传输余量。该值是工程建议，不是源码规定。
- 丢失 renew 回包时不能假设“可能已续期”：客户端已移除本地 lease，必须重新 control/观察，或直接 stop 后重新 acquire（`microduck_agent.rs:257-289`）。

### 5.7 人工接管/释放时限

| 动作 | 时限 | 可观察量 | 来源 |
|---|---|---|---|
| 人工 notify move 触发接管 | 下一拍（50 Hz 约 20 ms，无硬承诺） | `agent.control.pending/manual` | `robotd-agent.patch:451-475`；README:29 |
| 人工 request 首次 move | 若在接管完成前到达则 busy；完成后重发执行 | 同一连接的响应 | `robotd-agent.patch:683-740` |
| `agent.release_manual` | 立即清 MANUAL；速度意图置零 | `{released:true}`；随后 acquire 可成功 | `robotd-agent.patch:477-499` |
| 断线撤销 | 断开后立即/下一拍 | 新 acquire 成功或 control unavailable | `robotd-agent.patch:620-649` |

### 5.8 一次 motion move 的总时长

工具顺序：observe（≤250 ms 内部等待，通常 ~20 ms）→ acquire → move → move_feedback（最多 3 次，间隔 20 ms）→ 保持到 observed_at+350 ms（`robot.rs:859-945`）。单次工具调用典型 ≈350–420 ms，**上限受 observe/反馈重试影响，不是固定 350 ms**。因此它不适合 50 Hz 连续控制；它每次是一条独立意图，靠“保持连接不立刻断开”让意图活到 deadline。

---

## 6. 人工路径与 agent 路径

| 维度 | 人工/操作员路径 | agent 路径 |
|---|---|---|
| socket | `/run/robotd.sock` | `/run/robotd-agent.sock` |
| 方法 | robot.*（22 个动作类触发接管） | 7 个 agent.* |
| 仲裁 | gate MANUAL；粘性，需 release_manual | 单一 owner + lease + sequence + observation + deadline |
| 多客户端 | 同一信任集合；不识别具体客户端；后写覆盖（受 gate sequence 保护） | 同一时刻只有一个连接可持有租约；第二连接 control unavailable |
| 连续控制 | 50 Hz `robot.move` 请求或通知均可；已测路径是请求-响应（先发一条请求如 `robot.enable` 触发接管，该请求自身可能 busy） | 50 Hz observe+move；每请求一回包 |
| 停止 | robot.stop → PENDING→MANUAL | agent.stop → 立即 revoke，不进入 MANUAL |
| 访问控制 | socket 0660 + 组；无鉴权 | 同左；仅 --fake 存在 |
| 适合 | 手柄/调试/人工接管、健康查询、离散动作 | 程序化单条意图、需要“只允许一个控制者”的场景 |

**选择结论**：

- 要持续 50 Hz：当前唯一有实测证据的是人工路径（49.99 Hz、0 busy，fake）；agent 路径需要自己实现 renew 循环，且没有板上 50 Hz 零拒绝证据。
- 要独占与可审计的 fencing：agent 路径（lease+sequence+deadline）比人工路径严格；人工路径是“可信来源集合”，不区分客户端。
- 要急停/人工优先：操作员 robot.stop 或任意 manual_call 动作会抢占并锁住 agent；代价是必须显式 release_manual 才能恢复 agent。
- 要只读健康：任意 socket 都可；生产宿主当前只接了操作员 socket 的健康工具。agent 通道不服务 robot.health。

**边界**：上述“适合”是协议能力判断，不是产品验收。真实设备上的时序、总线阻塞、看门狗和物理停止均未验证。

---

## 7. “50 Hz 需要什么”

### 7.1 硬性条件

| # | 条件 | 代码事实 | 来源 |
|---|---|---|---|
| 1 | 控制周期 20 ms | Control.hz=50；period()=1/hz | `robotd-params/src/lib.rs:2612-2621,2990-2992` |
| 2 | 每条命令的 deadline 在接收时仍有效 | `(now, now+250]` | `robotd-agent.patch:922-932` |
| 3 | 每拍前有 ≤250 ms 的观测 | observation 年龄检查 | `robotd-agent.patch:945-949` |
| 4 | sequence 严格递增 | 从 1 起，重复即拒 | `robotd-agent.patch:916-918,927` |
| 5 | 租约不过期 | 1000 ms；到期即撤销 | `robotd-agent.patch:262,830-832` |
| 6 | 每拍只有一条最新命令生效 | 每拍 generation 栅栏，旧拍跳过 | `robotd-agent.patch:527-579,959-967` |
| 7 | 客户端不被回包串行拖慢 | 同一连接一次只能一个在途请求，RTT 必须远小于 20 ms | `microduck_agent.rs:166-172` |
| 8 | 无人工接管/无 stop | gate 无 PENDING/MANUAL | `robotd-agent.patch:922-932` |

### 7.2 已实现、已测量、未实现

| 项 | 性质 | 证据/说明 |
|---|---|---|
| 人工 50 Hz（fake，请求-响应） | **已实测**：8,999/8,999 接受、0 busy、49.99 Hz、RTT avg 2.50 ms/p95 2.80 ms | `TEST-REPORT.md:331` |
| agent 50 Hz（fake，无 renew，0.9 s 重取） | **已实测但不达标**：60 s 2,942 发/2,857 收/85 拒，47.61 Hz，59 租约；首个拒绝 0.986 s，观测年龄 1.9–6.6 ms | `TEST-REPORT.md:387` |
| agent 50 Hz（fake，180 s） | **已实测但不达标**：8,824/8,589/235，47.72 Hz，177 租约；首个拒绝 0.983 s | `TEST-REPORT.md:388` |
| agent 50 Hz（修正 harness，20 s） | **已实测**：981/972/9，49.0 Hz，20 租约；仍每租约 ~1 拒 | `TEST-REPORT.md:398-400` |
| 每租约容量 | **已实测**：48–49 次接受后到 1 s 边界被拒 | `TEST-REPORT.md:390-393` |
| `agent.renew` | **源码已实现、有界**：expiry 必须严格递增且 ≤ now+1000 | `robotd-agent.patch:874-905` |
| 自动 renew 循环 | **未实现**：生产代码无调用点；只有测试调用 | `microduck_agent.rs` 的 renew 调用均在测试 |
| agent 50 Hz 零拒绝 | **未验证**：需要 renew 循环 + 板上测量 | `TEST-REPORT.md:401`；`docs/specs/2026-11-22-microduck-integrated-design.md:554` |
| 板上 50 Hz（真实电机） | **未验证**：全部证据为 --fake/FakeIo | README:3,31 |
| 生产宿主动作工具 | **未接通**：当前 drop-in 只装配 health | `claw-host-microduck.conf:11`；`src/cli.rs:39-43` |
| 已部署 daemon 的 renew | **不存在**：2026-11-19 二进制无 renew 文本/路径 | §11.3 |

### 7.3 结论（必须按边界引用）

1. **代码事实**：agent 协议允许通过 `agent.renew` 把租约延到 now+1000，且不刷新 250 ms 意图窗口；因此在 50 Hz 下持续持有租约在协议上可行，前提是每个 move 仍有新鲜观测和合法 deadline。
2. **已实现的能力**：单条 move/stop、租约与 generation 栅栏、人工接管、断线撤销、fake 下的写反馈。
3. **未实现的能力**：自动续期循环、生产 motion 工具、任何“50 Hz 零拒绝”的板上验收。
4. **已测数字**：人工路径 49.99 Hz/0 busy；agent 路径 47.6–49.0 Hz、约每租约 1 拒（无 renew）。两者都是 fake，不能外推真实机器人。
5. 因此：**“50 Hz 需要 renew + 每拍 observe + deadline=captured+200 + 单连接单 owner”** 是协议层结论；**“50 Hz 已实现”** 不成立；**“50 Hz 在真机可行”** 未被任何证据支持。

### 7.4 验证 agent 50 Hz 零拒绝的最小实验

- 前置：用 HEAD 补丁重新构建 robotd（当前部署二进制无 renew）；部署到板卡或至少 fake。
- 循环（单连接）：acquire → 每 20 ms：observe → move(sequence++, deadline=captured+200, |v|≤0.25)；每 400–500 ms：renew(now+900)；仅在 now+900 < expires_ms 时跳过。
- 采集：发送数、接受数、拒绝文本分布、首个拒绝相对租约起点的时间、观测年龄 p50/p95/max、RTT p50/p95、agent.control.pending/manual。
- 通过阈值（建议，非现有规范）：≥60 s、accept ≥99.5%、0 次 expired or invalid control、观测年龄 p95 ≤50 ms、RTT p95 ≤10 ms（fake）。
- 失败判据：任何一次 renew 被拒后仍继续发 move（应停止并重新 acquire）。

这些阈值是**待评审建议**，不是源码或既有验收数字。

---

## 8. 每方法实机验证（含阈值）

通用前提：以下“实机”首先指板卡上的 fake robotd（当前部署形态），不是真实电机；真实电机验证必须另有 HIL 任务与急停。若验证 renew，必须换成 HEAD 补丁构建的二进制。

### 8.1 可直接复用的脚本

| 脚本 | 覆盖 | 通过阈值 | 来源 |
|---|---|---|---|
| `integrations/microduck/test_fake_socket.py <robotd>` | observe/acquire/move/stop/applied/control/release_manual/renew、第二连接、陈旧观测 | 退出码 0；所有断言通过 | `test_fake_socket.py:67-210` |
| `integrations/microduck/test_api47_seeded.py <robotd>` | API 47、parse error、jsonrpc 1.0、hello、state 键、租约切换、人工接管、陈旧 stop | 3 个种子（47/4701/4702）全部通过 | `test_api47_seeded.py:42-44,64-172` |
| `deploy/radxa-zero3w/tests/full-load/microduck_agent_probe.py` | 60 s/50 Hz agent 单连接、重取租约、观测年龄、applied | 退出码 0；输出 JSON 的 accepted/rejected/age_ms 可读 | `microduck_agent_probe.py:84-183` |
| `full_load.py work --kind microduck --path manual` | 人工 50 Hz 请求路径 | 0 busy、accept ≥99.5%、p95 RTT <10 ms | `full_load.py:327-372` |
| `full_load.py work --kind agent` | agent 50 Hz（0.9 s 重取） | 仅作对照，不设“零拒绝”通过线 | `full_load.py:397-493` |

### 8.2 逐方法

| 方法 | 验证动作 | 通过阈值/断言 | 失败表现 |
|---|---|---|---|
| `agent.control` | 独立 agent 连接发 control，与人工接管/agent 租约交错 | 返回 4 键；人工接管后 manual:true 且 pending:false；无锁时 manual:false | 缺键/类型错/一直 pending |
| `agent.observe` | 同一连接连续 20 次，间隔 20 ms | captured_ms 不倒退；客户端算出 age p95 ≤50 ms、max ≤250 ms；observation 严格递增 | observation unavailable 连续出现；age>250 ms |
| `agent.applied` | 每次 move 后 100 ms 内查一次 | 记录同时匹配 session/lease/action_id/sequence/observation；applied_ms ≥ captured_ms 且 ≤ deadline_ms | 返回旧记录/null；action_id 不匹配 |
| `agent.acquire` | A acquire 后 B acquire；A 断开后 B 再 acquire | A 成功且 expires_ms-now∈[900,1000]；B 首次 control unavailable；A 断开后 B 成功 ≤1 s | B 拿到第二个租约（严重） |
| `agent.renew` | acquire 后每 400 ms 续一次共 5 次；再发相同/更小 expiry | 前 5 次成功且 expiry 严格递增、增量 ≤1000；相同/更小 → expired or invalid control | 接受相同 expiry；续期后 sequence 被重置 |
| `agent.move` | 合法包 + 6 类非法包（错 session/lease/sequence/deadline/observation/速度） | 合法 accepted；6 类分别返回 §2.2 固定文本；age≤250 才可接受 | 非法包被接受（严重）；合法包被拒 |
| `agent.stop` | 持租约 move 后 stop；stop 后再 acquire | stop accepted；速度意图清零；agent.acquire 立即可成功 | stop 后 MANUAL/acquire 被拒 |
| `agent.release_manual` | 人工 move 触发接管 → release → acquire | release 返回 released:true；之后 acquire 在 1 s 内成功；无人工锁时 release 也成功 | 返回 busy 且 acquire 一直不可用；release 后仍需人工干预 |
| `robot.health` | 20 次新连接，覆盖空闲/agent 持租约/人工接管 | 20/20 有 result；healthy 为 bool；p95 RTT <200 ms；agent 持租约期间仍可查 | 错误/超时；agent 模式下不可查 |
| `robot.move`（通知） | 50 Hz 发通知 20 s，不等回包 | 状态中 move.applied 跟随；无连接错误；频率 ≥49 Hz | 通知被丢弃/连接阻塞 |
| `robot.move`（请求） | 首次请求（无人工锁）再重发 | 首次 busy(-32603)；接管完成后重发 accepted；后续 50 Hz 0 busy | 首次被接受但未执行；一直 busy |
| `robot.stop` | agent 持租约时发 stop；随后 acquire | accepted；下一拍 gate manual；acquire control unavailable；release_manual 后恢复 | stop 后仍可 acquire（未进入 MANUAL，核对版本） |
| `robot.enable` | 接管前发 on:false 与 on:false,toggle:true | 首次可能 busy；重发成功；accepted 为 bool | 永远 busy |
| `hello` | `{"method":"hello","params":{"api_version":47}}` | result.api_version==47；无 error | 版本不符/方法不存在 |
| `robot.subscribe` | 发 hz:50，读 50 帧 | 1000 ms 内 ≥45 帧；每帧含 t_ns/move/loop | 无帧/键缺失 |

> 表中的 99.5%、50 ms、10 ms、200 ms 是**建议阈值**，来自现有测试判据或工程余量，不是 robotd 源码常量。

---

## 9. 已知陷阱

1. **墙上时钟 vs 单调时钟**：deadline/expiry/age 全部用 monotonic；用 `time.time()*1000` 会随机拒绝或误接受。旧 harness 曾因此只接受 12 次，修正后才有可比性（`TEST-REPORT.md:395-396`）。
2. **观测是全局计数、按连接生效**：`observation` 全局递增，但每个连接只保留自己最近一次的值；用别的连接或旧连接的值会被拒。move 要求 observation 等于本连接最近一次 observe 且非 0（`robotd-agent.patch:940-949`）。
3. **第一次 move 必须 observe**：observation 初值 0，observed==0 会拒绝；Claw 工具正是 observe→acquire→move。
4. **每次 observe 都使**本连接**旧值失效**：即使帧没变，计数也 +1；用上一拍的 observation 会被拒。
5. **deadline 不是“剩余时间”**：它是绝对 monotonic 毫秒，且必须 ≤ now+250；客户端用 captured+200，别用本地“当前+250”。
6. **250 ms 是接收时窗口**：命令被接受后，控制周期写入前还会再查 deadline；晚到的 tick 会被跳过而不通知客户端。
7. **租约 1000 ms 只有约 48–49 条 50 Hz 命令的容量**：不续期时第 49 条左右开始被拒，拒绝点固定在租约边界附近（`TEST-REPORT.md:390-393`）。
8. **renew 不能刷新 250 ms**：它只延长租约；active command 已过 deadline 时 renew 先撤销再失败（`robotd-agent.patch:878-883`）。
9. **renew 必须严格递增**：相同值、更小值都被拒；本地 SDK 还先做 `expires_ms <= old` 检查（`microduck_agent.rs:257-263`）。
10. **人工锁是粘性的**：一次 robot.move/robot.stop 后，agent 必须等 release_manual；robot.stop 也会置 MANUAL，不会“停完就还权”。
11. **接管完成前的人工请求返回 busy 且不执行**：begin_manual 只登记接管；在 gate 仍是 PENDING 时到达的请求不会 dispatch，接管完成后重发才动（`robotd-agent.patch:414-439,683-740`）。
12. **通知与请求的取舍**：通知不等待回包、会在下一拍触发接管并执行，但发送方拿不到 ACK；请求在接管完成前会 busy。50 Hz 已测路径用请求 + 先发一条请求（如 `robot.enable`）触发接管，随后 0 busy；不需要回包时可用通知。
13. **agent 通道忽略通知**：没有 u64 id 的包被静默 continue，不执行也不报错（`robotd-agent.patch:767`）。
14. **ACK 不是物理事实**：move/stop 的 accepted:true 只表示意图登记；applied 只证明 fake 的写周期；都不证明电机/机器人状态。
15. **applied 是单槽**：后续动作会覆盖；stop 不产生记录；换租约不清旧记录。必须 session/lease/action_id/sequence/observation 一起匹配。
16. **错误文本不是稳定 ABI**：serde 的 -32602 文本随版本变化；只有 §2.2 明列的短语是代码常量。匹配优先用 code + 短语。
17. **操作员 socket 没有读超时**：一个慢请求会阻塞该连接后续所有行；robot.stop 建议用独立连接（README:20）。
18. **health 不是 50 Hz 证据**：healthy 的默认门槛是 45 Hz；achieved_hz 缺失表示“尚未统计”，不是 0（`robotd-params/src/lib.rs:2623-2637`；`duck-ipc-proto/src/lib.rs:3989-3992`）。
19. **健康与 motion 是两个 socket**：当前板上 drop-in 只配 health；motion 需要三开关。不要因为 agent socket 存在就以为 motion 工具可用。
20. **已部署二进制早于源码**：2026-11-19 构建不含 renew；照 HEAD 文档测板上行为会失败。先 hello 核对版本，再决定测哪套契约。
21. **断线即撤销**：连接关闭会撤销租约并清零意图；依赖“连接一直开着”的方案必须处理半开连接（代理/转发可能掩盖对端崩溃）。
22. **agent socket 仅 --fake**：试图在真实 robotd/Sim 上开启会在启动或参数解析阶段失败；不要把实验协议当作可上真机的安全接口。

---

## 10. 未在源码找到 / 需实测确认

| 项 | 现状 | 为何不能从源码得出 | 建议确认方法 |
|---|---|---|---|
| 板上 daemon 的精确版本/revision | 只知道部署二进制 mtime 2026-11-19、sha256 d67093b3…；无提交 manifest | 二进制未嵌入可读构建提交；hello 的 revision 可能为空 | 板上发 hello{api_version:47}，记录 daemon_version/revision；对照 robotd.service 与构建记录 |
| agent 路径 50 Hz 零拒绝 | 仅 47.6–49.0 Hz 无 renew 数据 | renew 无生产/板上运行 | 按 §7.4 跑 60 s；阈值见 §7.4 |
| 真实电机下的 250 ms 观测年龄 | fake 下 1.9–6.6 ms | 真实传感器/总线/调度未测 | 板上 60 s probe，记录 age p95/max；p95>50 ms 先查总线周期 |
| 真实 stop 的物理停止时间/距离 | 无 | 源码不建模机械/驱动 | HIL：外部标记 + 高速摄像/编码器；记录 stop 请求到 twist=0 的 tick |
| 同步 I/O 卡住时 PENDING 的持续时间 | 无上界 | 取决于 safety.apply 阻塞 | 注入慢 bus（timing 诊断构建），测 pending 持续时间与 45 Hz 健康门槛 |
| 多操作员客户端并发行为 | 未测 | 代码只保证 gate 顺序，不保证公平/延迟 | 2–3 个连接 50 Hz 交错，记录 busy/拒绝/接管顺序 |
| 全部 39 个操作员方法的行为 | 仅集成面方法被测试 | 上游方法大多与运动无关 | 按附录 A 逐项查询；不属于本集成验收 |
| agent.observe 在真实状态帧上的延迟分布 | 未测 | 只有 fake 的 20 ms 周期 | 板上 probe；记录 observe RTT 与 captured age |
| action_id 去重语义 | 源码只回显，不去重 | 没有幂等缓存 | 重发同一 action_id + 新 sequence：观察是否执行两次（预期是两次，不能依赖去重） |
| 已部署镜像的 20-microduck.conf 是否应加 motion 开关 | 未决 | 需要产品/安全裁决 | 不属于本规范；由 lead 决定并另开任务 |

---

## 11. 核实源码与证据清单

### 11.1 源码/文档

| 路径 | 用途 | 版本/备注 |
|---|---|---|
| `.tmp/microduck-upstream/robotd/src/main.rs` | 操作员 socket、dispatch、socket 生命周期、状态帧 | upstream d13be2c1… |
| `.tmp/microduck-upstream/duck-ipc-proto/src/lib.rs` | JSON-RPC 类型、方法名、错误码、参数/结果结构、时钟 | 同上 |
| `.tmp/microduck-upstream/robotd-params/src/lib.rs` | 控制周期、UpdateGate、SafetyParams | 同上 |
| `.tmp/microduck-upstream/duck-control/src/safety.rs` | deadman 门控 | 同上 |
| `integrations/microduck/robotd-agent.patch` | agent 通道全部实现 | 工作区 HEAD |
| `integrations/microduck/README.md` | 设计意图与实验边界 | 部分描述早于 renew（22-29 行未列 renew） |
| `crates/claw-api/src/microduck.rs` | 工具名、方法名、超时、上限、capability | HEAD |
| `crates/claw-device-bridge/src/microduck.rs` | health 客户端帧校验 | HEAD |
| `crates/claw-device-bridge/src/microduck_agent.rs` | agent 客户端、lease、超时/Uncertain | HEAD |
| `crates/claw-tools/src/robot.rs` | motion 参数、deadline、hold、applied 校验、risk | HEAD |
| `src/cli.rs` | motion 三开关装配约束 | HEAD |
| `deploy/radxa-zero3w/image/overlay/etc/systemd/system/robotd.service` | 板上启动参数 | HEAD |
| `deploy/radxa-zero3w/image/templates/claw-host-microduck.conf` | 板上宿主 drop-in | HEAD |
| `deploy/radxa-zero3w/TEST-REPORT.md` | 历史 fake 测量 | 早于 renew 合入 |
| `integrations/microduck/test_fake_socket.py` | fake 协议回归 | HEAD（含 renew 测试） |
| `integrations/microduck/test_api47_seeded.py` | API 47/仲裁回归 | HEAD |
| `deploy/radxa-zero3w/tests/full-load/full_load.py` | 50 Hz 压测 harness | HEAD |
| `deploy/radxa-zero3w/tests/full-load/microduck_agent_probe.py` | agent 单连接探针 | HEAD |
| `docs/DEV.md:67` | 宿主装配权威说明 | HEAD |
| `docs/specs/2026-11-22-microduck-integrated-design.md:551-554` | renew 设计约束（上下位文档） | HEAD；只引用，不重复论证 |
| `docs/specs/2026-11-19-microduck-runtime-todo.md:86,226` | “有接口≠验收”的历史提醒 | HEAD |

### 11.2 未修改声明

本任务只新增 `deploy/radxa-zero3w/specs/microduck-protocol.md` 及其父目录；未修改源码、Cargo 文件、配置、部署脚本、测试或其他文档；未运行 cargo/docker/npm/ssh，未连板卡。工作区用户改动（staged 删除 `integrations/microduck/embedded-builder.Dockerfile`、untracked `deploy/`）保持原状。

### 11.3 已部署二进制证据

| 项 | 值 | 方法 |
|---|---|---|
| 路径 | `deploy/radxa-zero3w/payload/bundle/bin/robotd` | 文件存在 |
| 大小/时间 | 9,503,976 字节；2026-11-19 03:38:21 | Get-ChildItem |
| sha256 | `d67093b3a7c9f005ea2e85bfc5ba999a27009a9ec23fcb1460ff35dde4de0e18` | Get-FileHash |
| 含 expired or invalid control | 是 | 字符串扫描 |
| 含 observation or velocity invalid | 是 | 同上 |
| 含 invalid expiry | **否** | 同上 |
| 含 renew 子串 | **否** | 同上 |
| 结论 | 该构建早于 0a8a053（2026-11-27，新增 renew）；板上契约应按“无 renew”测 | git log -S 'invalid expiry'；git show --stat 0a8a053 |

局限：方法名短字符串可能被编译为指令立即数，不能仅凭“找不到 agent.renew 文本”下结论；本项目用更长的错误文本 invalid expiry（必然在 rodata）和提交时间线交叉确认，仍是构建推断，精确版本需板上 hello/构建记录。

---

## 附录 A：robotd 操作员方法覆盖（39）

“manual”列为 `robotd-agent.patch:187-213` 的 manual_call 分类；stop 虽在列表但被前置特判。来源列为 `robotd/src/main.rs` 的 dispatch/pre-dispatch 行。

| # | wire method | 参数结构（proto） | manual | 来源 |
|---:|---|---|:--:|---|
| 1 | `hello` | HelloParams{api_version} | — | 5654 |
| 2 | `robot.safeToRestart` | 无 | — | 5641 |
| 3 | `robot.health` | 无 | — | 5640 |
| 4 | `robot.modelApi` | 无 | — | 5642 |
| 5 | `robot.remoteSessionActive` | 无 | — | 5651 |
| 6 | `robot.move` | MoveParams{vx,vy,vyaw} | Y | 5205 |
| 7 | `robot.head` | HeadParams{neck_pitch,head_pitch,head_yaw,head_roll} | Y | 5205 |
| 8 | `robot.look` | LookParams{x,y,z,neck_pitch} | Y | 5218 |
| 9 | `robot.stop` | 无 | Y（特判） | 5568 |
| 10 | `robot.enable` | EnableParams{on,toggle} | Y | 5576 |
| 11 | `robot.init` | 无 | Y | 5610 |
| 12 | `robot.relax` | 无 | Y | 5622 |
| 13 | `robot.rebootMotors` | RebootMotorsParams | Y | 5635 |
| 14 | `robot.rest` | 无 | Y | 5629 |
| 15 | `robot.do` | DoParams | Y | 5242 |
| 16 | `robot.pose` | PoseParams | Y | 5205 |
| 17 | `robot.mouth` | MouthParams | Y | 5205 |
| 18 | `robot.sound` | SoundParams | Y | 5327 |
| 19 | `robot.flashlight` | FlashlightParams | — | 5341 |
| 20 | `robot.theremin` | ThereminParams | Y | 5286 |
| 21 | `robot.chorale` | ChoraleParams | Y | 5499 |
| 22 | `chorale.subscribe` | 无 | — | 5537 |
| 23 | `robot.shutdown` | 无 | Y | 5358 |
| 24 | `robot.mode` | 无 | — | 5481 |
| 25 | `robot.setMode` | SetModeParams | Y | 5369 |
| 26 | `robot.policies` | 无 | — | 5412 |
| 27 | `robot.model` | 无 | — | 5394 |
| 28 | `robot.vetbook` | 无 | — | 5397 |
| 29 | `robot.vetbookNote` | VetbookNoteParams | — | 5404 |
| 30 | `robot.vetbookTally` | VetbookTallyParams | — | 5400 |
| 31 | `robot.loadPolicy` | LoadPolicyParams{slot?,path?} | Y | 5451 |
| 32 | `robot.reloadPolicies` | 无 | Y | 5469 |
| 33 | `robot.subscribe` | SubscribeParams{hz?} | — | 5545 |
| 34 | `pad.bindings` | 无 | — | 5435 |
| 35 | `pad.bind` | PadBindParams | — | 5439 |
| 36 | `robot.skills` | 无 | — | 5441 |
| 37 | `robot.setSkill` | SkillParams | Y | 5443 |
| 38 | `robot.removeSkill` | SkillParams | Y | 5447 |
| 39 | `head_imu.stream` | 无 | — | 4555（pre-dispatch） |

补充（不属于 39）：

| wire method | 行为 | 来源 |
|---|---|---|
| `chorale.heard` | 通知：apply_intent 记录节拍；请求：dispatch 兜底 `-32601 chorale.heard is not served by robotd` | `robotd/src/main.rs:4617-4620,5664-5669` |
| `pad.input` / `tof.stream` / `chorale.beacon` | Call::parse 可解析，但 robotd 不服务 | `duck-ipc-proto/src/lib.rs:1833,1903-1905`；`robotd/src/main.rs:5664-5669` |
| 其他 updater/policy/system/net 方法 | Call::parse 可解析，robotd 返回未服务 | 同上 |

## 附录 B：Claw 工具与客户端常量

| 常量 | 值 | 用途 | 来源 |
|---|---:|---|---|
| `HEALTH_TOOL` | microduck_health | 工具名 | `crates/claw-api/src/microduck.rs:6` |
| `HEALTH_METHOD` | robot.health | 方法名 | 同上 :8 |
| `HEALTH_TIMEOUT_MS` | 2000 | 健康 RPC 总预算 | 同上 :12 |
| `MAX_HEALTH_FRAME_BYTES` | 16384 | 健康响应上限 | 同上 :14 |
| `MOTION_TOOL` | microduck_motion | 工具名 | 同上 :17 |
| `MOTION_TIMEOUT_MS` | 2000 | 单次 agent 请求预算 | 同上 :23 |
| `MOTION_DEADLINE_HORIZON_MS` | 250 | deadline 前视 | 同上 :30 |
| `MOTION_MAX_VELOCITY` | 0.25 | 本地预检（与服务端一致） | 同上 :36 |
| `MOTION_OBSERVE/ACQUIRE/MOVE/STOP_METHOD` | agent.observe/acquire/move/stop | 客户端方法名 | 同上 :42-48 |
| `MAX_FRAME` | 65536 | agent 客户端帧上限 | `microduck_agent.rs:11` |
| `MOTION_HOLD_MARGIN_MS` | 100 | 保持余量 | `robot.rs:463` |
| `FRESH_LEASE_SEQUENCE` | 1 | 新租约首条 sequence | `robot.rs:468` |
| `MAX_ACTION_ID_BYTES` | 128 | action_id 上限 | `robot.rs:473` |
