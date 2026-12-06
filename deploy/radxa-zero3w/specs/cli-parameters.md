# claw / claw-gateway 命令行参数与子命令规范（Radxa Zero 3W）

本文件把板端可执行的命令行参数盘成可测规范：每个参数给出必填/默认/重复语义、源码行号和板上验证方法。只记录源码可判定的事实；无法从源码判定的渲染文案标为“需实测确认”。

- 任务契约基线：`777c4bf`；实际检出：`38ceb4c`。两者差异只有 `scripts/quality-check.ps1` 与 `tests/quality_test_execution.ps1`（`git diff --stat 777c4bf..HEAD`），CLI 相关源码相同，本文件行号按 `38ceb4c`。
- 证据路径偏差：契约要求 `crates/claw-cli/**`，仓库没有该目录；`claw` 的 clap 定义在根包 `src/cli.rs`，分发在 `src/main.rs` 与 `src/commands.rs`，宿主在 `src/host.rs`，网关在 `services/gateway-rust/src/unix.rs`。
- 板上构建口径：`cargo build -p claw --no-default-features --features linux-embedded --profile embedded-release` 与 `cargo build -p claw-gateway --profile embedded-release`（scripts/check-microduck-linux.sh:227-232）。该 profile 含 `headless`、`device-bridge`、`os-resources`，不含 `cloud-providers`、`tui`、`log-env-filter`（Cargo.toml:145-209）。
- 运行约定：令 `B=/opt/fsq-claw/bin/claw`、`G=/opt/fsq-claw/bin/claw-gateway`；除注明外以 `sudo -u claw env HOME=/var/lib/claw-agent` 运行；“退 N”= 进程退出码。
- 覆盖计数：14 个业务顶层子命令（板上 12 个）+ 1 个 clap 自动 `help` 子命令 + 12 个二级动作；33 个参数/旗标实例、23 个唯一旗标名（另有 `--help`/`--version`）、6 个位置参数实例、6 个短旗标；网关 7 个 `FSQ_GATEWAY_*` + `FSQ_RESOURCE_PROFILE`、2 个 CLI 旗标名（4 种拼写）、7 条 HTTP 路由。

## 1. 全局规则

### 1.1 全局旗标

未写短形式的旗标均无短形式；下表及第 2 节的“失败码”统一按 1.7 的规则。嵌入式 profile 下所有子命令启动时都会先向 stderr 打印 `[embedded] tokio worker threads limited to 2`（src/main.rs:94-100），`--help`/`--version` 也不例外；脚本断言 stdout 时不要把它当成版本/帮助内容。

`claw` 没有全局业务选项，只有 clap 自动生成的帮助/版本；没有 `--config`、`--verbose`、`--data-dir` 这类全局参数（src/cli.rs:9-16）。

| 旗标 | 必填 | 默认 | 重复语义 | 源码 | 板上验证（期望；失败） |
|---|---|---|---|---|---|
| `-h` / `--help` | 否 | 无 | 重复无业务意义；命中即退 0 | src/cli.rs:9-12；src/main.rs:130-136 | `$B --help` 退 0 并列出子命令；任何非 0 即失败 |
| `-V` / `--version` | 否 | 无 | 同上 | src/cli.rs:11；src/main.rs:130-136 | `$B --version` 期望 stdout 为 `claw 0.1.0`、退 0（stderr 另有 `[embedded] tokio worker threads limited to 2`，属正常）；版本不符或退 1 即失败 |

### 1.2 退出码总表

| 退出码 | 触发条件 | 源码 | 板上验证 |
|---|---|---|---|
| 0 | 正常完成；`--help`/`--version`；探测全通过；用户取消 tool 确认 | src/main.rs:130-136；src/commands.rs:322-328；src/commands.rs:535 | `$B --help; echo $?` 期望 0 |
| 1 | 运行期错误（配置、IO、权限、重启预算、迁移失败、skill/tool JSON 等）经 `anyhow` 返回 | src/main.rs:152-153；src/commands.rs:120-473 | `$B config set agent.temperature abc` 期望 stderr 带 `invalid agent.temperature` 且退 1 |
| 2 | `claw probe` 至少一个探测点 `unavailable` | src/commands.rs:525-535；crates/claw-probe-core/src/report.rs:43-51 | `$B probe --only storage_ledger --data-root /nonexistent` 期望退 2、status=unavailable |
| 64 | clap 用法错误（未知子命令/旗标、缺必填、重复、类型不符）；`probe --only` 未知探测点；`CLAW_PROBE_*` 非法 | src/main.rs:137-151；src/commands.rs:485-499 | `$B serve --principal operator` 期望退 64；`$B`（无参数）期望退 64（clap 4.6.0 返回 `MissingSubcommand`，Cargo.lock:563-566；src/main.rs:147-150）；`$B probe --only nope` 期望退 64 |
| 124 | 不是程序退出码：板上用 `timeout` 验证常驻进程时的 shell 返回值，表示进程仍在运行 | 验证约定 | `timeout 3 $B serve ...; echo $?` 期望 124 |

### 1.3 重复旗标语义

- 除 `memory store --tags` 外，所有旗标/选项在 clap 4.6.1（Cargo.lock:554-556）下是单次；重复出现触发 `ArgumentConflict`，按 src/main.rs:145-150 退 64。clap 的实际渲染文案为通用模板（约 `the argument '--socket <SOCKET>' cannot be used multiple times`），未在仓库源码中固定，需实机确认。
- `memory store --tags` 是 `Vec<String>` + `value_delimiter=','`（src/cli.rs:217-227），可重复累加且每次按逗号切分：`--tags a,b --tags c` 得到 `[a,b,c]`。
- 位置参数只接受指定个数；多给会触发 `UnknownArgument`（“unexpected argument”），退 64（src/main.rs:137-151）。

### 1.4 配置文件解析层

`claw` 无 `--config`；配置发现按当前工作目录和用户配置目录（crates/claw-config/src/config.rs:1123-1143）。

| 层 | 路径 | 合并顺序 | 源码 |
|---|---|---|---|
| 项目层 | `<cwd>/config.toml`（存在时优先）；否则 `<cwd>/.claw/config.toml` | 后读覆盖先读 | crates/claw-config/src/config.rs:1132-1143 |
| 全局层 | `dirs::config_dir()/claw/config.toml`；板端 claw 用户 `HOME=/var/lib/claw-agent` 时为 `/var/lib/claw-agent/.config/claw/config.toml` | 先读 | crates/claw-config/src/config.rs:1123-1128 |
| 宽松合并 | 两个已存在层叠加到 profile 默认值；已存在但解析失败会显式报错 | global → local | crates/claw-config/src/config.rs:1150-1173 |
| 严格整文件 | `Config::load` 直接反序列化一个文件，缺字段即失败 | 无叠加 | crates/claw-config/src/config.rs:1013-1023 |

各子命令使用的层不同（详见各节与第 7 节陷阱）：`status` 的模型信息只看全局层、存储信息看合并层（src/commands.rs:145-179）；`config set` 只读写全局层（src/commands.rs:187-239）；`storage-migrate --source-config` 只看显式文件且要求完整 schema（src/commands.rs:128-134）。

### 1.5 板端实际存在的顶层子命令（feature gate）

| 顶层子命令 | 门控 | 板端 `linux-embedded` 是否存在 | 源码 |
|---|---|---|---|
| `serve` | `all(unix, headless)` | 是 | src/cli.rs:20-44 |
| `chat` | `cloud-providers` | 否 | src/cli.rs:45-51 |
| `status` | 无 | 是 | src/cli.rs:52-53 |
| `storage-migrate` | 无 | 是 | src/cli.rs:54-62 |
| `debug` | `all(unix, headless)` | 是 | src/cli.rs:63-72 |
| `restart-state` | 无 | 是 | src/cli.rs:73-81 |
| `restart-permit` | 无 | 是 | src/cli.rs:82-90 |
| `config` | 无 | 是 | src/cli.rs:91-95 |
| `tool` | 无 | 是 | src/cli.rs:96-100 |
| `skill` | 无；`preview` 额外 `all(unix, headless)`，运动旗标额外 `all(unix, device-bridge)` | 是（preview、run 均在） | src/cli.rs:101-105,178-215 |
| `memory` | 无 | 是 | src/cli.rs:106-110 |
| `deploy` | 无 | 是 | src/cli.rs:111-115 |
| `probe` | 无 | 是 | src/cli.rs:116-131 |
| `tui` | `tui` | 否 | src/cli.rs:132-134 |
| `help`（clap 自动生成，非业务） | 无 | 是 | src/cli.rs:9-16 未禁用 help 子命令；`$B help` / `$B help serve` 退 0 并打印对应帮助 |

板端 `$B --help` 应列出 12 个业务子命令加自动生成的 `help`（上表“是”的项）。`chat`、`tui` 在板上应报“未知子命令”并退 64（src/main.rs:137-150）。

### 1.6 源码中不存在的命令

| 命令 | 结论 | 源码依据 | 板上验证 |
|---|---|---|---|
| `claw doctor` | 不存在 | src/cli.rs:18-135 的 `Commands` 无该变体 | `$B doctor` 期望退 64 并含未知子命令文案 |
| `claw health` | 不存在 | 同上；健康检查由 `claw probe`（文件类）和设备侧 `microduck health`（经宿主）承担 | `$B health` 期望退 64；文件类检查用 `$B probe`，设备只读检查用网关/宿主链路 |

### 1.7 参数与退出码的对应规则

- 所有子命令的用法错误（未知子命令/旗标、缺必填参数、重复参数、类型不符）统一退 64（src/main.rs:137-151）。
- 运行期失败统一退 1；`probe` 例外，按探测结果退 0/1/2；`--help`/`--version` 退 0（src/main.rs:130-153；src/commands.rs:525-535）。
- 下表每个参数行给出该参数的主要失败路径；未写“退 N”的失败情形按本规则套用。

## 2. claw 子命令参数

### 2.1 `claw serve`

无界面宿主；绑定普通 socket 与控制 socket（同目录、0700），校验操作者；启动时登记重启记录并持有进程锁。参数定义 src/cli.rs:25-44，实现 src/host.rs:191-417。

| 参数 | 必填 | 默认 | 重复语义 | 源码 | 板上验证（期望；失败） |
|---|---|---|---|---|---|
| `--socket <PATH>`（无短旗标） | 是 | 无 | 重复退 64 | src/cli.rs:26-28；src/host.rs:436-465 | `$B serve --socket /run/claw-agent/runtime.sock --principal operator` 期望驻留且 `ss -xl` 可见 socket；父目录非 0700 时 stderr `socket directory must be private (mode 0700)` 退 1；已有同名路径时 `bind socket` 退 1 |
| `--principal <STRING>` | 是 | 无 | 重复退 64 | src/cli.rs:29-31；src/host.rs:205-212 | `$B serve --socket ... --principal bad!` 期望 stderr `principal must have 1 to 64 ASCII letters, digits, dots, underscores or hyphens` 退 1；合法值 `operator` 启动成功 |
| `--model-socket <PATH>` | 否 | 未设置 = 离线 | 重复退 64 | src/cli.rs:32-34；src/host.rs:306-311 | `FSQ_RESOURCE_PROFILE=full $B serve ... --model-socket /run/claw-agent/model.sock` 后 `GET /v1/runtime` 期望 `resource_usage_mode:"ordinary"`；省略该旗标时同请求为 `"diagnostic"`。socket 不存在本身不阻止启动，模型请求才失败 |
| `--microduck-socket <PATH>` | 否 | 未设置 = 不装配设备 | 重复退 64 | src/cli.rs:35-37；src/host.rs:255-270 | `$B serve ... --microduck-socket /run/robotd.sock` 后 `GET /v1/runtime` 期望响应含 `microduck` 对象；省略时字段省略。路径非私有无效时 Runtime 装配失败退 1 |
| `--microduck-agent-socket <PATH>` | 否 | 未设置 = 无运动 | 重复退 64 | src/cli.rs:38-40；src/host.rs:199-203,238-242 | 只给该旗标时期望 clap 退 64（requires `--microduck-socket`、`--allow-motion`）；三旗标齐全后 `GET /v1/runtime` 期望 `microduck.motion_available:true`；两个 socket 相同则装配失败退 1 |
| `--allow-motion`（布尔） | 否 | `false` | 重复退 64 | src/cli.rs:41-43；src/host.rs:199-203 | 单独出现期望 clap 退 64（requires `--microduck-agent-socket`）；与 `--microduck-socket`、`--microduck-agent-socket` 三者齐全时启动成功且 `motion_available:true` |

补充判定：

- 运动 opt-in 的运行时校验：`microduck_agent_socket.is_some() != allow_motion` 或 `allow_motion && microduck_socket.is_none()` 时错误 `motion requires explicit opt-in and both Microduck sockets`（src/host.rs:199-203）。
- 配置含 `[robot]` 时无界面宿主拒绝启动：`headless mode requires an inspection-only configuration`（src/host.rs:220-223）。
- 启动顺序：解析参数 → 校验运动/principal → 绑定普通与 `.control.sock` → 读配置与只读存储 → 创建数据根并登记重启记录 → 装配 RuntimeServices → 进入监听（src/host.rs:200-353）。登记发生在 RuntimeServices 之前，后续失败也会消耗一次 permit（见第 3 节）。
- `$B serve --help` 的 after_help 给出 0700 私有目录和“未配置 --model-socket 时只接受 microduck health 或显式技能”（src/cli.rs:22-24）。

### 2.2 `claw chat`（仅 desktop/cloud-providers 构建）

| 参数 | 必填 | 默认 | 重复语义 | 源码 | 板上验证（期望；失败） |
|---|---|---|---|---|---|
| `-m` / `--model <MODEL>` | 否 | 未设置 = 用配置默认模型 | 重复退 64 | src/cli.rs:45-51；src/chat.rs:538 | 板上不在 feature 内：`$B chat` 期望退 64“未知子命令”；desktop 构建上 `--model <名称>` 覆盖模型，未知模型应报 provider 错误退 1 |

### 2.3 `claw status`

无参数（src/cli.rs:53）。输出顺序固定：`Claw v<版本>`、`Status: Unavailable (CLI is not connected to a live runtime)`、模型/provider/内存（只从全局层），最后 `Storage: <JSON>`（合并层）（src/commands.rs:145-179）。

| 验证 | 期望；失败 |
|---|---|
| `$B status` | 退 0，首行 `Claw v0.1.0`，第三段出现 `Model:` 或 `Config: not found`；全局层存在但非法时退 1 且 stderr 含 `configuration at` |
| 全局层放一个 malformed TOML 后 `$B status` | 退 1；若把同一文件放到 `<cwd>/config.toml`，模型段仍显示全局值/默认，但命令随后因合并层解析失败退 1（说明两段来源不同，陷阱见第 7 节） |

### 2.4 `claw storage-migrate`

准备隔离迁移候选，不修改源数据；源运行时必须已停止并排空。参数 src/cli.rs:54-62，实现 src/commands.rs:128-134 与 crates/claw-runtime/src/migration.rs:36-130。

| 参数 | 必填 | 默认 | 重复语义 | 源码 | 板上验证（期望；失败） |
|---|---|---|---|---|---|
| `--source-config <PATH>` | 是 | 无 | 重复退 64 | src/cli.rs:57-59；src/commands.rs:132 | 用完整 schema 的配置（可由 `$B config show > /tmp/full.toml` 再改路径）执行，期望退 0 并打印候选 JSON；用缺字段的旧配置（如板镜像模板缺 `[memory] backend`）期望退 1，stderr 含 `missing field` |
| `--destination <PATH>` | 是 | 无 | 重复退 64 | src/cli.rs:60-61；migration.rs:69-87,123-124 | 目标父目录已存在且目标不存在、与源根分离时成功创建并打印 `candidate_config`、`original_*_sha256`、`candidate_*_sha256` 等字段（定义见 migration.rs:20-33）；父目录不存在退 1 `migration destination needs an existing parent`；目标已存在或与源根重叠退 1（`separate roots` / create 错误） |

补充判定：`--source-config` 走 `Config::load`，要求完整配置，不做默认值叠加（crates/claw-config/src/config.rs:1013-1023）；源存储必须已有 `.claw-storage-ledger.json`，否则错误 `migration source has no original storage ledger`（migration.rs:45-56）。失败会保留候选，便于检查（migration.rs:34-35）。

### 2.5 `claw debug`

读取已有宿主的原运行诊断；要求 `all(unix, headless)`。参数 src/cli.rs:63-72，实现 src/host.rs:49-110。

| 参数 | 必填 | 默认 | 重复语义 | 源码 | 板上验证（期望；失败） |
|---|---|---|---|---|---|
| `--socket <PATH>` | 是 | 无 | 重复退 64 | src/cli.rs:66-68；src/host.rs:54-55 | 传普通宿主 socket `/run/claw-agent/runtime.sock` 时自动推导 `runtime.control.sock`，期望 pretty JSON 诊断退 0；传控制 socket 或不存在路径会因推导/读取失败退 1 |
| `--principal <STRING>` | 是 | 无 | 重复退 64 | src/cli.rs:69-70；src/host.rs:105-107 | 与宿主 `--principal` 一致时成功；不一致时期望退 1，stderr 含 `private host query refused` 与 `unrecognized protocol or principal` |
| `--run-id <STRING>` | 是 | 无 | 重复退 64 | src/cli.rs:71-72；src/host.rs:56-63 | 已知 run_id 返回诊断 JSON 退 0；未知 run_id 期望退 1，帧错误含 `not_found`（宿主侧 “run was not found for this principal”） |

补充判定：`query_private_host` 要求父目录非符号链接、权限不带 group/other 位、socket 文件类型为 socket、socket 与目录同 UID（src/host.rs:73-83）；2 秒 IO 超时（src/host.rs:96-112）。

### 2.6 `claw restart-state`

只读查看登记与滚动计数；返回一行 JSON。参数 src/cli.rs:73-81，实现 src/commands.rs:67-100。

| 参数 | 必填 | 默认 | 重复语义 | 源码 | 板上验证（期望；失败） |
|---|---|---|---|---|---|
| `--data-dir <PATH>` | 否 | 当前配置的运行时数据根（`workspace.memory_dir` 的规范化结果，默认 `<cwd>/memory`） | 重复退 64 | src/cli.rs:79-80；src/commands.rs:68-71,44-59 | `$B restart-state --data-dir /var/lib/claw-agent/memory` 期望单行 JSON，键 `initialized/last_process/last_15_minutes/last_hour/permit_pending`；数据根不存在期望退 1，stderr 含 `data root must already exist as a directory`；误传工作区根 `/var/lib/claw-agent` 会得到未登记/全 0 的误导结果（陷阱见第 7 节） |

补充判定：读取会在数据根下创建 `control/` 并在读取时创建 `restart-budget.lock`（restart.rs:374-396），但不授予许可、不改记录（src/cli.rs:74-76）。默认路径要求 `graph_path` 以 `graph-checkpoints.db` 结尾，否则提示用 `--data-dir`（src/commands.rs:44-59）。

### 2.7 `claw restart-permit`

在确认旧宿主退出后申请一次重启许可；返回一行 JSON。参数 src/cli.rs:82-90，实现 src/commands.rs:67-100 与 restart.rs:399-426。

| 参数 | 必填 | 默认 | 重复语义 | 源码 | 板上验证（期望；失败） |
|---|---|---|---|---|---|
| `--data-dir <PATH>` | 否 | 同 `restart-state` | 重复退 64 | src/cli.rs:88-89；src/commands.rs:68-71 | 未登记时 `$B restart-permit --data-dir /var/lib/claw-agent/memory` 期望退 1，stderr 含 `首次部署尚未登记`；首次宿主启动后再执行期望退 0 且 `permit_pending:true`、`last_15_minutes` 增加；旧宿主仍存活时期望退 1，记录错误含 `previous PID ... has not exited`；预算用尽时期望退 1，含 `restart budget exhausted` |

补充判定：许可申请顺序为加锁 → 读记录 → 计算窗口计数 → 确认旧 owner 已退出 → 检查 `quarter >= 2 || hour >= 4` → 裁剪一小时外 attempt → 追加本次 → 置 `permit_pending=true`（restart.rs:399-425）。许可在宿主启动早期被消费，后续初始化失败不退还（见第 3 节）。

### 2.8 `claw config`

| 子命令 / 位置参数 | 必填 | 默认 | 重复语义 | 源码 | 板上验证（期望；失败） |
|---|---|---|---|---|---|
| `show`（无参数） | — | — | 无 | src/cli.rs:152-157；src/commands.rs:181-185 | `$B config show` 期望输出合并层 TOML 退 0；API key 显示为 `[REDACTED]`；层内非法 TOML 期望退 1 并带解析错误 |
| `set <KEY> <VALUE>`（两个位置参数） | 是 | 无 | 多给位置参数退 64 | src/cli.rs:156；src/commands.rs:187-239 | `$B config set agent.name board` 期望打印 `Saved agent.name = board` 并写 `$HOME/.config/claw/config.toml`；未知 key 期望退 1 `unknown config key`；`agent.model` 期望退 1 `agent.model is governed`；`agent.temperature abc` 期望退 1 `invalid agent.temperature` |

`set` 支持键（src/commands.rs:197-236）：`agent.name`、`agent.temperature`（f32）、`agent.max_tokens`（u32）、`memory.backend`、`memory.max_entries`（usize）、`security.sandbox_enabled`（`true/false/1/0`）；`agent.model` 被治理链拒绝。`set` 只读写全局层（src/commands.rs:188-193）。

### 2.9 `claw tool`

| 子命令 / 参数 | 必填 | 默认 | 重复语义 | 源码 | 板上验证（期望；失败） |
|---|---|---|---|---|---|
| `list`（无参数） | — | — | 无 | src/cli.rs:161-162；src/commands.rs:258-268 | `$B tool list` 期望 `Available tools:` 表头与工具行退 0；板端 embedded profile 不应出现 `shell`/`bash`（src/commands.rs:663-673） |
| `info <NAME>`（位置参数） | 是 | 无 | 多给退 64 | src/cli.rs:163-167；src/commands.rs:269-290 | `$B tool info file` 期望详情退 0；`$B tool info nope` 期望 stderr `Tool 'nope' not found` 但退出码仍为 0（陷阱） |
| `test <NAME>`（位置参数） | 是 | 无 | 多给退 64 | src/cli.rs:168-171；src/commands.rs:292-359 | `$B tool test nope` 期望 stderr not found 且退 0；`$B tool test file --args '{'` 期望退 1 `invalid tool arguments JSON`；有副作用的工具期望退 1 `state-changing tool tests must use the durable RuntimeFacade execution path` |
| `-a` / `--args <JSON>` | 否 | 未给 = `{}` | 重复退 64 | src/cli.rs:172-174；src/commands.rs:243-252 | 给合法 JSON 时按参数执行；未给时按 `{}`；非法 JSON 在加载运行时之前即退 1 |

补充判定：`tool` 通过 `RuntimeServices::load` 读取合并层配置（src/commands.rs:253；crates/claw-runtime/src/services.rs:229-236）。确认提示只在策略返回 `Confirm` 时出现，输入仅 `y`（不区分大小写）才执行（src/commands.rs:306-329）。

### 2.10 `claw skill`

#### `skill preview`（仅 `all(unix, headless)`）

| 参数 | 必填 | 默认 | 重复语义 | 源码 | 板上验证（期望；失败） |
|---|---|---|---|---|---|
| `<NAME>`（位置参数） | 是 | 无 | 多给退 64 | src/cli.rs:182-183；src/host.rs:33-47 | `$B skill preview <已注册技能> --socket /run/claw-agent/runtime.sock --principal operator` 期望输出计划/指纹 JSON 退 0；未知技能期望退 1（宿主校验错误） |
| `--args <JSON>` | 否 | `{}` | 重复退 64 | src/cli.rs:184-185；src/skill.rs:59-69 | 合法 JSON 正常预览；非法 JSON 期望退 1；参数串长度 > `HOST_REQUEST_BYTES`（256 KiB）期望退 1 `skill arguments exceed the request limit` |
| `--agent-id <ID>` | 否 | `default-agent` | 重复退 64 | src/cli.rs:186-187；src/skill.rs:62-64 | 传已存在 agent id 成功；不存在期望宿主返回错误退 1 |
| `--socket <PATH>` | 是 | 无 | 重复退 64 | src/cli.rs:188-190；src/host.rs:39-46 | 传普通宿主 socket 成功；传控制 socket 会被宿主拒绝（控制接口不接受新任务）退 1；父目录非私有退 1 |
| `--principal <STRING>` | 是 | 无 | 重复退 64 | src/cli.rs:191-192；src/host.rs:66-107 | 与宿主一致成功；不一致退 1，含 `unrecognized protocol or principal` |

#### `skill run`

| 参数 | 必填 | 默认 | 重复语义 | 源码 | 板上验证（期望；失败） |
|---|---|---|---|---|---|
| `<NAME>`（位置参数） | 是 | 无 | 多给退 64 | src/cli.rs:195-196；src/skill.rs:105-109 | `$B skill run <已注册技能>` 期望 stderr 打印 `thread=cli-skills request=<uuid>` 并执行退 0；未知技能期望 `validate_invocations` 错误退 1 |
| `--args <JSON>` | 否 | `{}` | 重复退 64 | src/cli.rs:197-198；src/skill.rs:102-108 | 合法 JSON 执行；非法 JSON 退 1；超过 `256 KiB` 退 1 `skill arguments exceed 256 KiB` |
| `--thread-id <ID>` | 否 | `cli-skills` | 重复退 64 | src/cli.rs:199-200；src/skill.rs:136-142 | 传固定值时期望 stderr 对应线程、多次运行落在同一线程；传空字符串是否被接受未在源码限制，需实测 |
| `--request-id <ID>` | 否 | 未给 = 生成 UUID | 重复退 64 | src/cli.rs:201-203；src/skill.rs:142 | 同线程同 request-id 重跑期望返回原结果而不新建 run；同 id 改 args 的拒绝文案未在源码定位，需实测（帮助文本声明会被拒绝） |
| `--microduck-socket <PATH>` | 否 | 未设置 | 重复退 64 | src/cli.rs:204-206；src/skill.rs:113-122 | 只装配健康工具；带该旗标运行时 `microduck_health` 可用，不带时设备工具不可用（运行错误） |
| `--microduck-agent-socket <PATH>` | 否 | 未设置 | 重复退 64 | src/cli.rs:207-209；src/skill.rs:113-122 | 缺 `--microduck-socket` 或 `--allow-motion` 期望 clap 退 64；齐全时运动技能可用 |
| `--allow-motion`（布尔） | 否 | `false` | 重复退 64 | src/cli.rs:210-213；src/skill.rs:112-122 | 单独出现退 64；与 agent socket 成对启用受限运动；缺 socket 组合的运行时兜底错误 `motion requires explicit opt-in and both Microduck sockets` |

补充判定：`skill run` 使用 `NoModelProvider`，只执行显式技能，不调用模型（src/skill.rs:10-47,126）；从合并层读配置（src/skill.rs:110）。`skill preview` 不读取本地配置，而是查询已有宿主的原始 registry/snapshot（src/skill.rs:50-69；docs/DEV.md:69）。

### 2.11 `claw memory`

| 子命令 / 参数 | 必填 | 默认 | 重复语义 | 源码 | 板上验证（期望；失败） |
|---|---|---|---|---|---|
| `store --content <TEXT>` / `-c` | 是 | 无 | 重复退 64 | src/cli.rs:220-223；src/commands.rs:371-379 | 在迁移副本或临时数据根执行 `$B memory store --content hello` 期望 `Stored memory with ID: ...` 退 0；缺 `--content` 期望 clap 退 64 |
| `store --tags <LIST>` / `-t` | 否 | 空 | 可重复、按逗号切分累加 | src/cli.rs:224-226；src/commands.rs:371-377 | `$B memory store --content x --tags a,b --tags c` 后用 `memory list` 期望该条 tags 为 `a, b, c`；非法重复文本不会被拒绝（按原样存） |
| `search --query <TEXT>` / `-q` | 是 | 无 | 重复退 64 | src/cli.rs:228-232；src/commands.rs:381-398 | `$B memory search --query hello` 期望命中或 `No memories found.` 退 0；缺 query 期望 clap 退 64 |
| `search --limit <N>` / `-l` | 否 | `10` | 重复退 64 | src/cli.rs:233-235；src/commands.rs:381-386 | `--limit 1` 期望至多 1 条结果；`--limit abc` 期望 clap 退 64；`--limit 0` 在源码中可解析，实际返回条数需实测 |
| `list`（无参数） | — | — | 无 | src/cli.rs:237-238；src/commands.rs:400-409 | `$B memory list` 期望先打印总数，再列最多 100 条（内部固定 `search("",100)`）；超过 100 条时不会全部列出（陷阱） |
| `clear`（无参数） | — | — | 无 | src/cli.rs:239-240；src/commands.rs:410-413 | 在一次性数据根执行 `$B memory clear` 期望 `All memories cleared.` 退 0；该命令没有确认提示（陷阱），不要在生产库直接验证 |

补充判定：`memory` 从合并层读配置并启动完整 RuntimeServices（src/commands.rs:364-367）；存储路径由 `memory.path` / `workspace.memory_dir` 决定，验证前先备份或使用迁移候选目录。

### 2.12 `claw deploy verify`

| 参数 | 必填 | 默认 | 重复语义 | 源码 | 板上验证（期望；失败） |
|---|---|---|---|---|---|
| `--bundle-dir <PATH>` | 是 | 无 | 重复退 64 | src/cli.rs:137-148；src/commands.rs:430-449 | `$B deploy verify --bundle-dir /opt/fsq-claw` 期望 `deploy-verify: PASS ...` 退 0；目录不存在/清单不符/缺运行库期望退 1。2026-11-30 起 glibc 家族按宿主解析（汇总 `host-provided (glibc family): …`），包目录与安装根同一语义（D15/D16 修复） |

### 2.13 `claw probe`

文件类健康探测；网络/进程类探测点仍归 `scripts/deploy/health-probe.sh`（src/commands.rs:475-536）。

| 参数 | 必填 | 默认 | 重复语义 | 源码 | 板上验证（期望；失败） |
|---|---|---|---|---|---|
| `--json`（布尔） | 否 | `false`（人读文本） | 重复退 64 | src/cli.rs:121-124；src/commands.rs:511-533 | `$B probe --json` 期望每探测点一行 NDJSON，字段恰为 `probe/status/value/expected` 退 0/1/2；不带时为带标题的文本 |
| `--only <NAME>` | 否 | 两个都跑 | 重复退 64 | src/cli.rs:125-127；src/commands.rs:484-510 | `--only storage_ledger` 或 `--only wal_db_sizes` 只跑一个；`--only nope` 期望 stderr `未知探测点: nope` 与可选列表，退 64。注意：运行时写 ledger version=3；2026-11-30 起 `storage_ledger` 接受 version 2/3（D1 修复），健康运行时正常为 `pass`（陷阱 9 已更新） |
| `--data-root <PATH>` | 否 | `memory`（相对当前目录） | 重复退 64 | src/cli.rs:128-130；crates/claw-probe-core/src/lib.rs:34-59,99-118 | `$B probe --data-root /var/lib/claw-agent/memory` 读取该根下的 ledger 与数据库；缺数据库时对应探测点 `unavailable` 退 2；`CLAW_MEMORY_DB` / `CLAW_GRAPH_DB` 显式设置时优先于 `--data-root` 派生路径（lib.rs:97-112） |

补充判定：阈值环境变量 `CLAW_PROBE_MAX_DB_BYTES`（默认 134217728）、`CLAW_PROBE_WAL_PER_DB_SOFT_BYTES`（25165824）、`CLAW_PROBE_MAX_WAL_BYTES`（33554432）、`CLAW_PROBE_WAL_COMBINED_SOFT_BYTES`（33554432）、`CLAW_PROBE_WAL_COMBINED_HARD_BYTES`（67108864）、`CLAW_PROBE_LEDGER_MAX_RESERVED_BYTES`（0=不限）（crates/claw-probe-core/src/threshold.rs:18-42；lib.rs:67-95）。非负整数之外的取值期望退 64，stderr 含 `环境变量 <NAME>='<VALUE>' 不是非负整数`（lib.rs:20-28,121-129；src/commands.rs:494-500）。CLI `--data-root` 覆盖 `CLAW_DATA_ROOT`，但显式 `CLAW_MEMORY_DB`/`CLAW_GRAPH_DB` 仍优先（lib.rs:69-73,99-112）。

### 2.14 `claw tui`（仅 tui 构建）

无参数（src/cli.rs:133-134）；板上不在 feature 内，`$B tui` 期望退 64。desktop 构建验证：进入 TUI，首次运行若全局配置不存在显示 setup wizard（src/main.rs:239-241）。

## 3. 重启预算与 `permit_pending` 语义

事实源：crates/claw-runtime/src/restart.rs。板上状态文件 `/var/lib/claw-agent/memory/control/restart-budget.json`，登记标记 `restart-initialized`，锁 `restart-budget.lock`/`restart-owner.lock`（restart.rs:247-288,393-402；deploy/radxa-zero3w/TROUBLESHOOTING.md:203）。

### 3.1 状态 JSON 字段

`restart-state` / `restart-permit` 都打印同一个 5 键 JSON（src/commands.rs:93-99）：

| 键 | 类型 | 含义 | 源码 |
|---|---|---|---|
| `initialized` | bool | 宿主是否已登记初始进程（标记文件存在且记录存在） | restart.rs:50-51,169-189,210-232 |
| `last_process` | null 或对象 | 最后登记的进程；仅记录，不证明仍存活 | restart.rs:34-45,52-53 |
| `last_15_minutes` | usize | 最近 15 分钟内签发的 permit 数 | restart.rs:54-55,159-166 |
| `last_hour` | usize | 最近 1 小时内签发的 permit 数 | restart.rs:56-57,159-166 |
| `permit_pending` | bool | 已签发但尚未被宿主启动消费的 permit | restart.rs:58-59,169-189,423,439-449 |

### 3.2 窗口与上限

| 规则 | 值 | 判定 | 源码 |
|---|---|---|---|
| 15 分钟窗口 | `15 * 60 * 1000` ms | `age < 窗口` 才计数 | restart.rs:86,159-165 |
| 1 小时窗口 | `60 * 60 * 1000` ms | `age < 窗口` 才计数 | restart.rs:87,159-165 |
| 上限 | `quarter >= 2` 或 `hour >= 4` 即拒绝 | 先计数、后拒绝；因此滚动窗口内最多签发 2 次/15 分钟、4 次/小时 | restart.rs:408-412 |
| 计数保留 | 只保留 1 小时内的 attempt | 旧 attempt 被裁剪 | restart.rs:413-420 |
| 跨 boot | 用 wall clock 与 boot id 共同判定；同一 boot 用 uptime | 时钟倒退返回 `RestartError::ClockRollback` | restart.rs:150-158；restart.rs:485-529 测试 |
| 记录损坏 | `invalid restart record` / `initialized restart record is missing` / `restart initialization marker is missing` | fail-closed，不自动重建 | restart.rs:210-245 |

### 3.3 permit 生命周期

| 阶段 | 行为 | `permit_pending` | 源码 |
|---|---|---|---|
| 首次启动 | 无记录时创建 `restart-initialized` 与记录，登记当前进程 | `false` | restart.rs:430-465 |
| 后续启动 | 记录存在时必须 `permit_pending=true`，否则 `restart permit has not been granted` | 消费后 `false` | restart.rs:436-449 |
| `restart-state` | 只读；创建 control 与锁文件，不改记录 | 不变 | restart.rs:393-397 |
| `restart-permit` | 校验旧 owner 已退出、未超上限后追加 attempt 并置 true | 置 `true` | restart.rs:399-425 |
| 重复 `restart-permit` | 不检查已有 pending，仍会再追加 attempt；每次都可能消耗预算 | 仍 `true` | restart.rs:400-425 |
| 启动早期失败 | `serve` 在装配 RuntimeServices 前登记；登记成功后若后续失败，permit 已消费且不退还 | 消费后 `false` | src/host.rs:243-291 |

### 3.4 板上验收步骤（不依赖猜测）

1. 停止服务：`sudo systemctl stop claw-gateway.service claw-host.service`。
2. 首次部署状态：`sudo -u claw env HOME=/var/lib/claw-agent $B restart-state --data-dir /var/lib/claw-agent/memory`；期望 `{"initialized":false,...,"permit_pending":false}` 退 0（此时直接 `restart-permit` 期望退 1“首次部署尚未登记”）。
3. 首次启动：`sudo systemctl start claw-host.service`；再查 `restart-state`，期望 `initialized:true`、`permit_pending:false`、计数 0。
4. 停宿主后申请：`sudo -u claw ... $B restart-permit --data-dir /var/lib/claw-agent/memory`；期望 JSON `permit_pending:true`、`last_15_minutes` 至少 1。
5. 启动消费：`sudo systemctl start claw-host.service`；再查状态，期望 `permit_pending:false`、`last_process` 为新 PID。
6. 预算耗尽：在 15 分钟内连续 stop/permit/start 到第 3 次申请，期望退 1 且 stderr 含 `restart budget exhausted`；不要靠反复 restart 绕过（预算按 wall clock 计数）。板上实测记录见 deploy/radxa-zero3w/TEST-REPORT.md:416-419：停旧宿主后 permit 被拒，网关立即 502，必须用旧二进制恢复。
7. 旧 owner 未退出：宿主仍 active 时执行 `restart-permit`，期望退 1，错误含 `previous PID <pid> has not exited`。

## 4. claw-gateway

网关是手写参数解析，不是 clap。启动前只读环境变量；HTTP 请求鉴权后才转发给宿主。

### 4.1 CLI 旗标

| 旗标 | 必填 | 默认 | 重复/多余参数语义 | 源码 | 板上验证（期望；失败） |
|---|---|---|---|---|---|
| `-h` / `--help` | 否 | 无 | 只识别“恰好一个参数”的情形；`--help extra` 或其他未知参数不会报错，会继续启动服务 | services/gateway-rust/src/main.rs:21-32 | `$G --help` 期望打印用法退 0；`$G --help extra` 期望不打印帮助而进入 run（未配环境变量时退 1 `FSQ_GATEWAY_SOCKET is required`；已配时监听）——这是陷阱，不是 help |
| `-V` / `--version` | 否 | 无 | 同上 | main.rs:27-29 | `$G --version` 期望 `claw-gateway 0.1.0` 退 0；`-v` 不被识别，会进入 run（通常先因缺环境变量退 1） |

网关没有其他 CLI 旗标；未识别参数被忽略（main.rs:35-40）。

### 4.2 环境变量（共 7 个 `FSQ_GATEWAY_*`）

| 变量 | 必填 | 默认 | 合法值 / 依赖 | 非法时错误文本 | 源码 | 板上验证（期望；失败） |
|---|---|---|---|---|---|---|
| `FSQ_GATEWAY_SOCKET` | 是 | 无 | 非空路径；与 `claw serve --socket` 同一路径；不要求启动时存在 | `FSQ_GATEWAY_SOCKET is required` | unix.rs:823,904-909 | 设置且宿主已启动后 `$G` 启动、`GET /v1/runtime` 200；未设置期望退 1 并打印该文本 |
| `FSQ_GATEWAY_PRINCIPAL` | 是 | 无 | 非空；≤64 字节；仅 ASCII 字母、数字、`.`、`_`、`-`；必须等于宿主 `--principal` | `FSQ_GATEWAY_PRINCIPAL is required`；格式错误 `invalid FSQ_GATEWAY_PRINCIPAL`；不匹配宿主时 HTTP 403 `unrecognized protocol or principal` | unix.rs:824-831；src/host.rs:615-621 | 设成 `operator` 与宿主一致时 200；设成 `operator2` 时期望 403；设成 `bad!` 期望退 1 invalid |
| `FSQ_GATEWAY_TOKEN` | 是 | 无 | 非空；源码未限制长度；HTTP 端用 `Authorization: Bearer <token>` 精确比较 | `FSQ_GATEWAY_TOKEN is required`；请求不带/错 token → HTTP 401 `invalid bearer token` | unix.rs:832,904-909；unix.rs:301-319 | 无 token `curl` 期望 401；正确 token 期望 200；错误 token 期望 401 |
| `FSQ_GATEWAY_LISTEN` | 否 | `127.0.0.1:8080` | 可被 `TcpListener::bind` 解析的地址；空字符串不回落默认值 | 绑定失败由 OS 错误给出，具体文案随环境（如 `Address already in use`） | unix.rs:862-863 | 默认时 `ss -lntp` 见 `127.0.0.1:8080`；改为 `127.0.0.1:18080` 后期望新端口监听；非法地址期望退 1 |
| `FSQ_GATEWAY_MODEL_SOCKET` | 否 | 空 = 不提供模型转发 | 必须与 `FSQ_GATEWAY_MODEL_URL` 同时设置；父目录已存在且权限 0700、与 socket 同 UID；路径不得预先存在 | 只设置其一时 `FSQ_GATEWAY_MODEL_SOCKET and FSQ_GATEWAY_MODEL_URL must be configured together`；目录不私有 `model socket directory must be private (mode 0700)`；已存在路径 `bind model socket; inspect any existing path` | unix.rs:840-861,944-968 | 成对设置后 `test -S <socket>` 为真；只设 socket 期望退 1 并打印配对错误；父目录 0755 期望退 1 |
| `FSQ_GATEWAY_MODEL_URL` | 否 | 空 = 不提供模型转发 | 必须与 socket 成对；`https://` 任意主机，或 `http://` 且主机是回环 IP 字面量（`127.0.0.1`、`::1`）；不允许 userinfo 或 fragment | 配对错误同上；非法地址 `model URL must use HTTPS or loopback HTTP and contain no credentials or fragment`（URL 解析失败另有 parse 错误） | unix.rs:912-926 | `https://example.invalid` + socket 期望启动成功（请求时才连上游）；`http://localhost` 期望退 1 该文本（localhost 不是 IP 字面量，即使解析到回环） |
| `FSQ_GATEWAY_MODEL_TOKEN` | 否 | 空 = 不发 Authorization | 仅当模型 socket 配置时读取；非空时对上游加 `Authorization: Bearer` | 无专门校验；空值等于关闭 | unix.rs:851,1279-1281 | 用回环假上游验证：设置后收到 Bearer 头；不设置时无该头；网关本身不因该变量缺失而失败 |

### 4.3 共享变量 `FSQ_RESOURCE_PROFILE`

| 变量 | 必填 | 默认 | 合法值 | 语义 | 源码 |
|---|---|---|---|---|---|
| `FSQ_RESOURCE_PROFILE` | 否 | `diagnostic` | `diagnostic`、`full`、`restricted` | 宿主和网关必须一致；`diagnostic` 只允许只读诊断；`full`/`restricted` 才允许在线模型与普通任务 | crates/claw-api/src/host.rs:32-61；services/gateway-rust/src/unix.rs:821-822,234 |

非法值分别报 `FSQ_RESOURCE_PROFILE 必须是 diagnostic、full 或 restricted` 或 `FSQ_RESOURCE_PROFILE 必须是有效文本`（claw-api/src/host.rs:48-58）。网关把该值随 `Runtime` 请求带给宿主；不一致时宿主响应 `resource_status.message = 网关与宿主的 FSQ_RESOURCE_PROFILE 不一致`（src/host.rs:1008）。

### 4.4 启动顺序与退出码

启动顺序（unix.rs:821-863）：读 `FSQ_RESOURCE_PROFILE` → 必填 `SOCKET` → 校验 `PRINCIPAL` → 必填 `TOKEN` → 校验模型 socket/url 配对 → 校验 URL → 绑定模型 socket → 解析并绑定 `LISTEN`。多个错误同时存在时，先命中的先报。

| 退出码 | 触发 | 源码 |
|---|---|---|
| 0 | `--help`/`--version`；收到 SIGINT/SIGTERM 后的正常收尾 | main.rs:34-39；unix.rs:865-901 |
| 1 | 环境变量缺失/非法、模型配置非法、绑定失败、非 Unix 平台 | main.rs:34-40；unix.rs:821-968；main.rs:48-51 |

### 4.5 HTTP 端点（仅用于验证环境变量生效，不展开 API 语义）

| 方法 + 路径 | 转发操作 | 正确配置下的最小验证 | 源码 |
|---|---|---|---|
| `GET /v1/runtime`（可加 `?storage=1`） | `Runtime` | 带 token 期望 200 且含 `thread_id`、`resource_status`、`resource_usage_mode`（响应字段见 src/host.rs:119-136） | unix.rs:162 |
| `POST /v1/runs` | `Start` | 带 token 与合法 body 才进入任务；未带 token 一律 401 | unix.rs:163,297-327 |
| `POST /v1/skills/preview` | `SkillPreview` | 带 token 与合法 preview body 期望 200 | unix.rs:164-166,193-205 |
| `GET /v1/runs/{id}` | `Snapshot` | 已知 run 期望 200；未知 run 期望 404 | unix.rs:167-169,139-157 |
| `GET /v1/runs/{id}/events` | `Events` | 建连先发快照，再发事件流 | unix.rs:170-172 |
| `GET /v1/runs/{id}/diagnostics` | `RunDiagnostics` | 已知 run 期望 200 | unix.rs:173-175 |
| `POST /v1/runs/{id}/confirm`、`/cancel`、`/ack` | `Confirm`/`Cancel`/`Ack` | 动作白名单只收这三个 | unix.rs:176-184 |

鉴权在所有路由之前执行：缺 token 或 token 不匹配一律 401 `invalid bearer token`；宿主返回 `forbidden` 映射 403，`not_found` 映射 404，`unavailable` 映射 502，`busy`/`rate_limit`/`resource_limit` 映射 429，`timeout` 映射 504（unix.rs:139-157,301-322）。

## 5. 未在源码中找到、需实测确认

| 项 | 现状 | 探测方法 |
|---|---|---|
| 重复旗标的完整渲染文案 | clap 4.6.1 通用模板，源码未固定 | `$B serve --principal a --principal b` 看 stderr 与退出码 64 |
| `skill run --request-id` 同 id 改 args 的拒绝文案 | 帮助文本声明会拒绝（src/cli.rs:201-203），具体错误文本未定位 | 同 thread 用同 request-id、不同 args 跑两次，记录 stderr 与退出码 |
| `FSQ_GATEWAY_LISTEN` 空值/非法值的具体文案 | 由 `TcpListener::bind` 的 OS 错误透传 | 设 `FSQ_GATEWAY_LISTEN=` 或 `not-an-addr` 启动，记录 stderr 与退出码 1 |
| `FSQ_GATEWAY_TOKEN` 最小长度/字符集 | 源码只检查非空，无长度/字符集限制 | 设 1 字符 token，请求能否 200（应能）；设只含空格的 token，请求预期 401（Bearer 解析要求 token 不以空格开头） |
| `claw status` 对非 anthropic provider 的展示 | 源码只读 `providers.anthropic` | 配 `[providers.deepseek]` 后 `$B status`，观察 Provider 行仍为 `none` |
| `memory list` 的排序与第 101 条之后的可见性 | 只固定取前 100 条，未定义排序 | 造 101 条后比较 `memory list` 与 `memory search` 结果 |
| `claw serve` 相对 socket 路径是否可用 | 帮助要求绝对路径（src/cli.rs:26），实现只 canonicalize 父目录（src/host.rs:443-450） | 在 `/run/claw-agent` 下用 `--socket runtime.sock` 启动，检查实际创建路径 |
| `claw` 子命令的失败码是否符合 1.7 | 用法错误 64、运行期 1 由源码分类决定，但个别 clap 分支可能走 DisplayHelp | 对每个子命令各跑一次缺必填参数与一次非法值，记录退出码 |

## 6. 出处清单

| 文件 | 关键行 | 用途 |
|---|---|---|
| src/cli.rs | 9-16,18-135,137-241 | `claw` 全部 clap 定义：子命令、旗标、默认值、feature 门控 |
| src/main.rs | 75-87,106-155,157-280 | 退出码分类、全局分发、chat/tui/serve 入口、tracing 门控 |
| src/commands.rs | 15-32,34-59,67-100,120-473,475-536 | 配置层选择、status/config/tool/memory/deploy/probe/restart 实现 |
| src/host.rs | 33-110,191-417,436-465,788-793,1008 | serve/debug/preview 行为、socket 私有性、离线语义、profile 不一致 |
| src/host/provider.rs | 21-35 | `--model-socket` 决定的 provider 名字（`gateway-socket` vs `local-inspection`） |
| src/skill.rs | 49-160 | skill preview/run 参数消费、无模型执行、request-id 处理 |
| crates/claw-config/src/config.rs | 1013-1023,1123-1143,1150-1173 | 严格/宽松配置加载、全局层与项目层路径 |
| crates/claw-api/src/host.rs | 24-30,32-61 | control socket 推导、`ResourceProfile::from_environment` |
| crates/claw-runtime/src/restart.rs | 10-31,47-60,86-88,150-189,210-245,372-466 | 重启错误、状态、窗口计数、permit 生命周期 |
| crates/claw-runtime/src/services.rs | 157-236,1594-1611 | 只读存储检查、配置加载、相对路径规范化 |
| crates/claw-runtime/src/migration.rs | 36-130 | storage-migrate 的路径/锁/目标目录约束 |
| crates/claw-probe-core/src/lib.rs | 20-138 | `CLAW_PROBE_*` 默认值与环境装配 |
| crates/claw-probe-core/src/threshold.rs | 18-42 | 阈值缺省值与严格大于语义 |
| crates/claw-probe-core/src/report.rs | 11-51 | 三态与退出码 0/1/2 |
| services/gateway-rust/src/main.rs | 4-51 | 网关帮助/版本、未知参数忽略、非 Unix 错误 |
| services/gateway-rust/src/unix.rs | 139-187,301-327,821-968,1279-1281 | 路由、鉴权、环境变量装配、模型 URL/socket、上游 token |
| Cargo.toml | 145-209 | `linux-embedded` / `headless` / `device-bridge` / 无 `log-env-filter` 等 feature 口径 |
| Cargo.lock | 554-556 | clap 4.6.1 版本 |
| deploy/radxa-zero3w/image/overlay/etc/systemd/system/claw-host.service | 15,19-22 | 板上 WorkingDirectory、ExecStart、无 model socket |
| deploy/radxa-zero3w/image/overlay/etc/systemd/system/claw-host.service.d/30-boot-permit.conf | 5 | 板上 permit 数据根 |
| deploy/radxa-zero3w/image/overlay/etc/systemd/system/claw-gateway.service | 12,18-19 | 网关 EnvironmentFile 与 ExecStart |
| deploy/radxa-zero3w/image/templates/gateway.env.tmpl | 1-5 | 板端网关环境变量清单 |
| deploy/radxa-zero3w/image/build.sh | 290-291 | 配置被放到 /opt 而非 claw 搜索路径 |
| deploy/radxa-zero3w/TEST-REPORT.md | 293-299 | “板上 config.toml 是装饰品”的实测记录 |
| deploy/radxa-zero3w/UPGRADE.md | 27-36,46-51 | strict config 与迁移目标目录的实测约束 |
| scripts/check-microduck-linux.sh | 227-232 | 板端 claw/claw-gateway 构建命令与 profile |

## 7. 已知陷阱

1. **板上镜像的配置文件不会被 claw 加载。** `claw serve` 没有 `--config`；它只搜索 `<cwd>/config.toml`、`<cwd>/.claw/config.toml` 和全局层（crates/claw-config/src/config.rs:1132-1143）。板镜像把配置放在 `/opt/fsq-claw/config/config.toml`（deploy/radxa-zero3w/image/build.sh:290-291），而 `claw-host.service` 的 `WorkingDirectory=/var/lib/claw-agent`（deploy/radxa-zero3w/image/overlay/etc/systemd/system/claw-host.service:15），所以该文件从未被加载；实测记录见 deploy/radxa-zero3w/TEST-REPORT.md:293-299 与 UPGRADE.md:27-36。判定：`$B status` 的 `Config: not found` 或 `$B config show` 与 `/opt/fsq-claw/config/config.toml` 内容不同。

2. **缺 `--model-socket` 即诊断/离线模式。** `offline = model_socket.is_none() || FSQ_RESOURCE_PROFILE == diagnostic`（src/host.rs:306-311）。离线时普通任务被拒：`离线模式接受 microduck health 或显式技能；在线模型须先验证服务组限制`（src/host.rs:788-793）；`GET /v1/runtime` 的 `resource_usage_mode` 为 `diagnostic`。板上 `claw-host.service` 的 ExecStart 确实没有 `--model-socket`（unit:22），所以默认就是诊断模式。

3. **重启许可预算会耗尽，且 permit 不是幂等的。** 上限 2 次/15 分钟、4 次/小时（restart.rs:408-412）；重复执行 `restart-permit` 每次都追加 attempt，即使前一个 permit 还没被消费（restart.rs:399-425）。`serve` 在装配 RuntimeServices 之前登记（src/host.rs:243-291），登记后的启动失败（配置、存储、数据根变化等）已经消耗 permit，下一次启动还要再申请一次；不要用失败重启循环试探。板上 `30-boot-permit.conf:5` 在预算文件已存在时每次启动都会先跑 `restart-permit`；预算耗尽或旧 owner 未退出会让 `ExecStartPre` 非零、systemd 直接拒绝启动宿主（网关若仍在运行则对请求返回 502）。

4. **`--data-dir` 必须是运行时数据根（`graph-checkpoints.db` 的父目录），不是工作区根。** 默认值由 `workspace.memory_dir` 规范化得到（src/commands.rs:44-59）；板上正确值是 `/var/lib/claw-agent/memory`（30-boot-permit.conf:5）。传 `/var/lib/claw-agent` 会得到“未登记/全 0”的假状态，因为 control 记录建在了错误层级。

5. **`status` 与 `config set` 只认全局层。** `status` 的 Model/Provider/Memory 读 `Config::default_path`（src/commands.rs:148-177），存储行才用合并层（:178-179）；`config set` 读写全局层（:188-193）。项目层 `config.toml` 存在时，`status` 可能显示与运行宿主不同的模型；`config set` 也不会编辑项目层。

6. **`status` 的 Provider 行只检查 anthropic。** 代码只读 `config.providers.anthropic`（src/commands.rs:152-162）；板镜像用 `deepseek` 时该行显示 `none`，不能据此判断 provider 未配置。判定时以 `config show` 或配置文件为准。

7. **`tool info` / `tool test` 找不到工具时退出码仍为 0。** 只 `eprintln`，不返回错误（src/commands.rs:280-290,349-359）；`tool test` 执行失败也只打印 `Error:` 并继续（:336-348）。脚本验收必须检查 stdout/stderr，不能只看退出码。

8. **`memory list` 最多列 100 条。** 内部固定 `search("",100)`（src/commands.rs:400-409），总数可能更大；自动化断言不要用“列出条数 == 总数”。`memory clear` 无确认（:410-413），只能对一次性数据根执行。

9. **`probe` 的用法/环境错误退 64，阈值/不可用退 1/2。** `--only` 未知探测点与非法 `CLAW_PROBE_*` 都直接 `exit(64)`（src/commands.rs:485-500）；数据库缺失返回 `unavailable` 退 2（crates/claw-probe-core/src/threshold.rs:7-8；crates/claw-probe-core/src/report.rs:17-20）。另外 `--data-root` 不能覆盖显式 `CLAW_MEMORY_DB`/`CLAW_GRAPH_DB`（lib.rs:69-73,99-112）。当前运行时写 ledger 为 version=3（crates/claw-runtime/src/storage_budget.rs:1652）；2026-11-30 起 `storage_ledger` 接受 version 2/3（crates/claw-probe-core/src/ledger.rs），健康新运行时正常 `pass`；若仍退 1 需按真实台账/结构错误排查，不能直接当成版本不兼容。

10. **`claw-gateway` 会忽略未知 CLI 参数并继续启动。** 只有“恰好一个 `--help`/`-h`/`--version`/`-V`”被识别；其他参数组合返回 None，main 直接进入 run（main.rs:21-40）。脚本不要把多余参数当成会被拒绝。

11. **网关模型转发要求成对变量，且 HTTP 只接受回环 IP 字面量。** 只设 `FSQ_GATEWAY_MODEL_SOCKET` 或只设 `FSQ_GATEWAY_MODEL_URL` 直接退 1（unix.rs:842-844）；`http://localhost` 会被拒，必须写 `http://127.0.0.1` 或 `http://[::1]`；HTTPS 才允许外部主机，且禁止 userinfo/fragment（unix.rs:912-926）。

12. **网关与宿主 `FSQ_RESOURCE_PROFILE` 必须一致。** 宿主的服务单元没有设置该变量（claw-host.service:19 只有 RUST_LOG），而网关从 /etc/fsq-claw/gateway.env 读取（gateway.env.tmpl:1-5）；只改网关会让 `resource_status.message` 出现不一致，在线任务不可用（src/host.rs:1008）。修改后两侧同时重启。

13. **socket 目录必须 0700 且路径不能被复用。** `serve` 父目录非 0700 直接失败；已存在的 socket 不会被覆盖，需要先确认旧进程停止再删除遗留文件（src/host.rs:446-452）；网关模型 socket 同理（unix.rs:949-955）。

14. **`claw debug` 要传普通 socket。** 它自己会推导 `<stem>.control.sock`（src/host.rs:54-55；crates/claw-api/src/host.rs:24-30）；传控制 socket 会导致推导出 `.control.control.sock` 并失败。

15. **`storage-migrate --source-config` 拒绝稀疏配置。** 它走 `Config::load` 完整反序列化（src/commands.rs:132；crates/claw-config/src/config.rs:1013-1023），板镜像模板缺 `[memory] backend` 时直接 `missing field`（UPGRADE.md:27-36）。先用 `config show` 导出完整默认配置再改路径。

16. **`serve` 拒绝带 `[robot]` 的配置。** `headless mode requires an inspection-only configuration`（src/host.rs:220-223）；如果为了设备桥接往配置里加了 `[robot]`，宿主将无法启动。

17. **`RUST_LOG` 在 linux-embedded 构建不生效。** `init_tracing` 只在 `log-env-filter` feature 下读环境变量（src/main.rs:75-87），该 feature 不在 `linux-embedded` 列表中（Cargo.toml:188-193）；claw-host.service 的 `Environment=RUST_LOG=info`（unit:19）不会改变过滤级别。判定日志行为时以默认 subscriber 为准。

> 本文件为只读源码盘点，未运行 cargo、docker 或板上命令；所有“期望”均需主代理在实机按第 2-4 节步骤逐项确认后才可视为实测证据。
