# claw 配置参数实机测试规格（Radxa Zero 3W）

- 用途：把 claw 的**全部配置参数**盘点成可直接执行的实机测试矩阵。每一行都给出键路径、类型/单位、默认值、校验、热更新状态和板上观测点。
- 基线：分支 codex/workspace-closure-20261127，HEAD 777c4bf。文中所有行号都以该提交为准。
- 只读声明：本文件是唯一新增产物，未修改任何源码、Cargo 清单、配置或部署脚本。配置值均取自当前源码，未凭经验补默认值。
- 适用对象：lead 的板端实机验证；不适用于 claw chat / TUI / GUI 的桌面交互测试（差异在 §3、§5.3 标注）。

## 0. 三条先行结论

1. **镜像里的 /opt/fsq-claw/config/config.toml 不会被 claw 读取**。claw serve 没有 --config 参数，配置发现只看进程 cwd 下的 config.toml、cwd/.claw/config.toml 和用户全局层（src/cli.rs:20-44、src/commands.rs:34-42、crates/claw-config/src/config.rs:1132-1143）。镜像单元 WorkingDirectory=/var/lib/claw-agent（deploy/radxa-zero3w/image/overlay/etc/systemd/system/claw-host.service:15），所以实际 local 路径是 /var/lib/claw-agent/config.toml；global 是 /var/lib/claw-agent/.config/claw/config.toml（User=claw 且 HOME=/var/lib/claw-agent，deploy/radxa-zero3w/image/provision_image.py:327）。
2. **配置值 ≠ 生效值**。179 个叶子键里，只有约 76 个在当前无界面宿主装配路径被读取；其余 103 个（providers 全部、memory.embedding_model、security.sandbox_enabled、robot 全部、tui 全部、gui 全部）在板端不改变任何行为。另有 9 个键会被 embedded profile 静默钳制（§3.2）。
3. 任何一行的实机验证都先做 V0（确认 cwd 与层文件），再做 V1/V2（§6）。不要把 claw config show 的输出当成"生效值"：它只回放文件层合并结果，不含 profile 钳制。

## 1. 配置来源、发现顺序与优先级

### 1.1 层与优先级

| 顺序 | 层 | 默认路径 | 缺失时行为 | 出处 |
|---|---|---|---|---|
| 1（最低） | 编译期默认层 | 无文件；pc-agent 构建用 Config::default()，linux-embedded 构建用 Config::embedded_default() | 永远存在 | crates/claw-config/src/config.rs:1176-1185、1387-1458、1464-1544；Cargo.toml:145-209 |
| 2 | 全局文件层 | dirs::config_dir()/claw/config.toml；Linux 即 $XDG_CONFIG_HOME/claw/config.toml 或 $HOME/.config/claw/config.toml；dirs 返回 None 时退回 ./claw/config.toml | 跳过，不报错 | crates/claw-config/src/config.rs:1123-1128、1267-1269 |
| 3（最高） | 本地文件层 | cwd/config.toml；若它不存在但存在 .config.toml.claw-backup-*，仍取 cwd/config.toml 这个位置；否则用 cwd/.claw/config.toml | 跳过，不报错 | crates/claw-config/src/config.rs:1132-1143 |

合并顺序：全局层先、本地层后，深合并、后者覆盖前者（crates/claw-config/src/config.rs:1150-1173、1370-1385）。合并起点是"序列化后的编译期默认配置"，所以稀疏文件只覆盖出现的键（行为测试：crates/claw-config/src/config.rs:2310-2326）。

### 1.2 解析、备份与写回

| 行为 | 事实 | 出处 |
|---|---|---|
| 缺失配置 | 两层都不存在 = 纯编译期默认，不报错 | crates/claw-config/src/config.rs:1267-1269；crates/claw-runtime/src/services.rs:232-233 |
| 损坏主文件 | 主文件解析失败时，按修改时间从新到旧找 .config.toml.claw-backup-*，取第一个能解析的；跳过时只记 warn | crates/claw-config/src/config.rs:1199-1265 |
| 备份保留 | 每次原子保存写一份备份，保留最近 5 份 | crates/claw-config/src/config.rs:1271-1326、1349-1367 |
| 备份不掩盖错误 | 若存在主文件且没有可用备份，非法配置直接失败，不静默回退默认 | crates/claw-config/src/config.rs:2590-2602 |
| 严格解析入口 | Config::load 是完整配置解析，不接受稀疏文件；claw storage-migrate --source-config 与 claw status 用它 | crates/claw-config/src/config.rs:1013-1023；src/commands.rs:130-149 |
| 宽松解析入口 | serve / config show / config set / RuntimeServices 用 try_load_with_fallback（默认层 + 两层叠加） | src/commands.rs:34-42；crates/claw-runtime/src/services.rs:232-233；crates/claw-gui/src-tauri/src/main.rs:45 |
| 写目标 | 本地层文件存在则写本地，否则写全局层；ConfigPatch 持久化同规则 | crates/claw-config/src/config.rs:470-480、1101-1118 |
| CLI 写配置 | claw config set 只写 Config::default_path()（即全局层），且只支持 agent.name、agent.temperature、agent.max_tokens、memory.backend、memory.max_entries、security.sandbox_enabled；agent.model 被明确拒绝 | src/commands.rs:182-241 |
| 环境变量 | claw-config 不读取任何环境变量覆盖配置值（全文件仅出现 current_dir 与临时目录构造） | crates/claw-config/src/config.rs 全文；反证见 deploy/radxa-zero3w/payload/bundle/config/config.example.toml:4 的错误声明 |
| 未知键 | Config 及其子结构未加 deny_unknown_fields，拼写错的键静默忽略；但 runtime.resources、runtime.resources.storage、runtime.resources.os_memory 加了 deny_unknown_fields（runtime.resources.run 没有），这些子树里的未知键会报错 | crates/claw-config/src/config.rs:23-47；crates/claw-api/src/budget.rs:47、151、188 |

### 1.3 两种部署形态的真实路径

| 形态 | 单元 WorkingDirectory | 实际 local 层 | 实际 global 层 | 镜像/脚本投放文件 | 是否被读 |
|---|---|---|---|---|---|
| 测试镜像（deploy/radxa-zero3w/image） | /var/lib/claw-agent | /var/lib/claw-agent/config.toml | /var/lib/claw-agent/.config/claw/config.toml | /opt/fsq-claw/config/config.toml（config.toml.tmpl 渲染） | **否** |
| 交付包（deploy/radxa-zero3w/payload） | /opt/fsq-claw | /opt/fsq-claw/config.toml | 取决于 claw 账户 HOME | $data_root/config/config.example.toml（仅示例） | **否** |

出处：deploy/radxa-zero3w/image/overlay/etc/systemd/system/claw-host.service:15、deploy/radxa-zero3w/image/build.sh:288-291、deploy/radxa-zero3w/image/provision_image.py:327、deploy/radxa-zero3w/payload/board/systemd/claw-host.service:14、deploy/radxa-zero3w/install-board.sh:77-81、deploy/radxa-zero3w/UPGRADE.md:25-34、deploy/radxa-zero3w/TEST-REPORT.md:293-299。

推论：板上要改配置，必须把完整文件放到单元 WorkingDirectory 下，或改单元 WorkingDirectory；改 /opt/fsq-claw/config/config.toml 或用 --config 都无效。

## 2. 启动期与热更新边界

| 问题 | 事实 | 出处 |
|---|---|---|
| 启动时读几次配置 | 一次。host 在 serve 启动时 load_config 并把 Config 交给 RuntimeController；没有文件监听器 | src/host.rs:220、313-319；crates/claw-runtime/src/controller.rs:311-347 |
| 文件改动何时生效 | 下次进程启动。没有任何运行时 reload 入口 | 同上；网关路由表无配置端点（services/gateway-rust/src/unix.rs:159-187） |
| 进程内热更新 | 只有 ConfigPatch 路径，作用于"后续 lease"，且只有 changed_fields 列出的键可报告；其余键被静默忽略或拒绝 | crates/claw-runtime/src/controller.rs:659-732 |
| 重启敏感键 | runtime.max_outstanding_runs、agent.max_concurrent_runs 标注 restart-required | crates/claw-runtime/src/controller.rs:662-664、700-703；crates/claw-config/src/config.rs:53-58、107-110 |
| 网关 | claw-gateway 只读宿主快照，不读写配置文件 | services/gateway-rust/src/main.rs:1-70；services/gateway-rust/src/unix.rs:159-187 |

## 3. 运行时装配：profile、钳制与准入

### 3.1 profile 如何选择

| 构建/参数 | 结果 profile | Provider | 在线/离线 | 出处 |
|---|---|---|---|---|
| linux-embedded 构建，claw serve 不带 --model-socket | EmbeddedAgent | local-inspection | 离线 | src/host.rs:237-242、306-311；src/host/provider.rs:21-35 |
| 同上，带 --model-socket | EmbeddedAgent | gateway-socket | 在线 | 同上 |
| 同上，带 --microduck-agent-socket（且同时给 --microduck-socket 与 --allow-motion） | PcAgent | gateway-socket 或 local-inspection | 由 model-socket 决定 | src/host.rs:237-242；src/cli.rs:25-44 |
| 只带 --microduck-socket | **仍是 EmbeddedAgent**（只装配 microduck_health） | local-inspection | 离线 | src/host.rs:238-242；docs/DEV.md:67 |
| pc-agent 构建（默认 feature） | PcAgent | 由调用方装配 | — | src/commands.rs:15-32 |
| FSQ_RESOURCE_PROFILE=diagnostic（默认）/full/restricted | 决定资源档，不改变 profile；diagnostic 视为离线 | — | 离线 | crates/claw-api/src/host.rs:41-49；src/host.rs:306-311 |

非 serve 命令（chat/tool/memory）用 src/commands.rs:15-32 的 runtime_profile()：只有编译了 embedded 且未编译桌面 feature 才是 Embedded。

### 3.2 embedded profile 的静默钳制（全部是 min，无告警）

| 配置键 | 钳制规则 | 钳后上限 | 出处 |
|---|---|---|---|
| agent.max_tokens | min(配置值, 2048) | 2048 | crates/claw-runtime/src/agent/mod.rs:458-463 |
| agent.request_timeout_secs | min(配置值, 30) | 30 s | 同上 |
| agent.max_retries | min(配置值, 1) | 1 | 同上 |
| agent.temperature | min(配置值, 0.3) | 0.3 | 同上 468-473 |
| agent.max_concurrent_runs | 强制 = 1 | 1 | 同上 465-467 |
| agent.context_window | 0 → 4096；非 0 → min(值, 4096) | 4096 | 同上 507-513；crates/claw-runtime/src/controller.rs:613-617 |
| tools.max_concurrency | min(值, 2) | 2 | 同上 474-477；crates/claw-runtime/src/controller.rs:580-589 |
| run.max_tool_calls（Agent 内部） | min(值, 4) | 4 | 同上 487-491 |
| run.max_duration_ms（Agent 内部） | min(值, 60 000) | 60 s | 同上 497-501 |

另外：EmbeddedAgent 的 AgentConfig::for_embedded 本身是 max_iterations=5、timeout=60s、max_tokens=2048、temperature=0.3、request_timeout=30s、max_retries=1、tool 并发=2、tool calls/turn=4、max_context_tokens=4096，且关闭 reflection 与 KGR（crates/claw-runtime/src/agent/mod.rs:144-172）。

### 3.3 准入并发不等于 max_concurrent_runs

| 事实 | 数值 | 出处 |
|---|---|---|
| 普通请求闸门 | min(agent.max_concurrent_runs, runtime.resources.active_tasks) 个 active + runtime.resources.waiting_tasks 个 waiting | crates/claw-runtime/src/services.rs:877-891 |
| 诊断请求闸门 | 固定 AdmissionBudget::new(1, 0)，**与配置无关** | crates/claw-runtime/src/facade.rs:1517-1528、2774-2783 |
| 诊断模式判定 | 请求走 start_read_only_with_budget（如 microduck health） | crates/claw-runtime/src/facade.rs:2774-2783 |
| 板上实测现象 | 4 路并发 = 1 成功 + 3 个 429 "runtime is busy (runtime_tasks: 1/1)"，Retry-After: 1 | deploy/radxa-zero3w/TEST-REPORT.md:360-381 |
| gateway 报错映射 | busy → HTTP 429；unavailable → 503；offline 拒绝启动 run | services/gateway-rust/src/unix.rs:140-156；src/host.rs:776-811 |

## 4. 预算公式与 "配置值 ≠ 生效值"

### 4.1 模型输入预算

每一轮请求前按下列公式计算（单位：token 估算值，不是字节）：

    window        = context_window > 0 ? context_window : profile 默认（PC 120000 / Embedded 4096）
    output_reserve = max_tokens（经 §3.2 钳制后的值）
    headroom      = clamp(window / 20, 256, window / 4)
    tool_schema   = serde_json 序列化后的工具定义字节数 + 32
    system_tokens = 系统提示的估算 token 数（system_prompt 为空且无 reflection/KGR 时为 0）
    fixed_input   = system_tokens + tool_schema
    reserved      = output_reserve + headroom + fixed_input
    input_budget  = window - reserved
    请求期 reserved = reserved + input_parts_tokens（图片/媒体）

- headroom 常量：MIN_PROVIDER_HEADROOM_TOKENS=256、PROVIDER_HEADROOM_DIVISOR=20（crates/claw-runtime/src/agent/process.rs:50-52）。
- 公式实现：crates/claw-runtime/src/agent/process.rs:1519-1548；ensure_model_input_capacity 在启动期预检（同文件 82-98），仅在非离线时执行（src/host.rs:320-325）。
- 请求期不足的报错文本固定为 "Provider context budget exhausted before conversation messages: window=…, output_reserve=…, headroom=…, fixed_input=…, system_tokens=…, tool_schema_tokens=…, input_parts_tokens=…, conversation_tokens=…, pinned_messages=…"（crates/claw-runtime/src/agent/process.rs:1712-1722）。
- 媒体估算：图片按 1024 + min(字节数, 16384)/4 计（crates/claw-api/src/types.rs:220-250）；单条媒体上限由 runtime.resources.max_item_bytes 约束（默认 256 KiB，§5.1）。
- 压缩阈值：上下文用量到 85% 触发、压到 68%（crates/claw-runtime/src/context.rs:410-426；crates/claw-runtime/src/intelligence.rs:327-334）。

### 4.2 板上实测算例（必须复现）

| 场景 | window | max_tokens | headroom | tool_schema | input_budget | 结果 |
|---|---|---|---|---|---|---|
| TEST-REPORT 实测（embedded 默认 + 实测工具目录） | 4096 | 2048 | 256 | 1947 + 32 = 1979 | 4096-2048-256-1979 = **-187** | 每个 run 请求期失败；日志出现上面的固定报错 |
| 镜像 config.toml.tmpl（max_tokens=4096） | 4096 | 4096（被钳到 2048） | 256 | 1979 | 若按模板字面 4096-4096-256-1979 = -2235；实际 max_tokens 先被钳成 2048，故仍是 -187 | 同上 |
| 把 max_tokens 调到 512 | 4096 | 512 | 256 | 1979 | 4096-512-256-1979 = **1349** | 可完成 microduck health（实测 1.917 s） |

出处：deploy/radxa-zero3w/TEST-REPORT.md:301-312；crates/claw-runtime/src/agent/process.rs:1519-1548。

结论：在板上（embedded、工具目录固定的前提下），**max_tokens 必须 ≤ 4096-256-1979 = 1861** 才有正预算；推荐 512～1024。这不是"建议值"，是硬约束。

### 4.3 GET /v1/runtime 报什么（以及不报什么）

| JSON 路径 | 含义 | 是配置值还是生效值 | 出处 |
|---|---|---|---|
| .configuration.agent.context_window / .max_tokens / .max_concurrent_runs | 合并后的原始配置（钳制前） | **配置值** | src/host.rs:761-772 |
| .configuration.memory.max_entries | 原始配置 | 配置值 | 同上 |
| .configuration.runtime.max_terminal_requests / .terminal_retention_days | 原始配置 | 配置值 | 同上 |
| .model_context.context_window / .output_reserve / .headroom / .system_tokens / .tool_schema_tokens / .input_parts_tokens / .conversation_tokens / .protected_tokens / .selected_tokens / .request_upper_bound / .outcome | 最近一次主 Agent 请求的预算账本 | **生效值** | crates/claw-api/src/budget.rs:319-339；crates/claw-runtime/src/controller.rs:160-215 |
| .admission.diagnostic / .admission.ordinary | 实际闸门与普通闸门的 active/waiting 限额 | 生效值 | src/host.rs:740-774；crates/claw-runtime/src/facade.rs:1517-1528 |
| .resource_limits / .resource_usage / .resource_usage_mode | 冻结的 ResourceLimits 与用量；mode=diagnostic 或 ordinary | 生效值（快照） | src/host.rs:740-746 |
| .maintenance | 维护任务窗口（terminal 保留/清理） | 生效值 | src/host.rs:751-760 |
| ?storage=1 时的 .storage_status | 存储台账（volume/各库/WAL/备份配额） | 生效值 | src/host.rs:729-737、773；services/gateway-rust/src/unix.rs:323-327 |

不报：agent.temperature、top_p、penalties、stop_sequences、request_timeout_secs、max_retries、providers.*、memory.backend/path/embedding_model、security.*、tools.*、extensions.*、robot.*、workspace.*、tui.*、gui.*。这些只能用 V1（文件层）或行为实验验证。

## 5. 逐键参数矩阵

阅读约定：
- 默认列：PC / 嵌入式。嵌入式指 linux-embedded 构建的 claw serve（实际板上形态）。
- 热更新列：不可 = 无 ConfigPatch 字段，只能改文件后重启；patch = 有 ConfigPatch 字段且出现在 changed_fields；patch(重启) = 可写层但仍标 restart-required。
- 观测列：V1=claw config show 的 TOML 选择器；V2=/v1/runtime 的 jq 路径；V3=journalctl 关键字；V4=restart-state；命令模板见 §6。
- "读取点" 指实际消费该键的代码；"无读取点" 表示在当前 HEAD 的 crates/* 中只有定义、默认和测试，改它不会改变行为。

### 5.1 runtime（37 键）

| 键 | 类型/单位 | 默认（PC/嵌入） | 校验/上限 | 热更新 | 观测 |
|---|---|---|---|---|---|
| runtime.max_outstanding_runs | usize/个 | 256 / 256 | >0；无上限（validate_runtime_config，config.rs:983-994） | patch(重启) | V1 [runtime].max_outstanding_runs |
| runtime.terminal_retention_days | u32/天 | 30 / 30 | 无范围校验；0 的语义未在源码找到，需实测 | patch | V2 .configuration.runtime.terminal_retention_days |
| runtime.max_terminal_requests | usize/条 | 10000 / 10000 | >0 | patch | V2 .configuration.runtime.max_terminal_requests |
| runtime.resources.active_tasks | usize/并发 | 8 / 8 | 1..=8（budget.rs:233-235） | 不可 | V2 .admission.ordinary.available_active（配置投影）+ V1 |
| runtime.resources.waiting_tasks | usize/排队 | 16 / 16 | 0..=16；0 允许，效果是立即 429 | 不可 | V2 .admission.ordinary.available_waiting |
| runtime.resources.recovery_reserved_ms | u64/ms | 5000 / 5000 | >0 且 < run.max_duration_ms，且 max_duration-它 ≤30000（budget.rs:237-259） | 不可 | V1 |
| runtime.resources.recovery_reserved_tools | usize/次 | 2 / 2 | >0 且 < run.max_tool_calls，且差 ≤10 | 不可 | V1 |
| runtime.resources.max_item_bytes | usize/字节 | 262144 / 262144 | 1..=262144 | 不可 | V1 |
| runtime.resources.max_retained_bytes | usize/字节 | 2097152 / 2097152 | ≤2MiB，且 ≥max_item_bytes、≥run.max_tool_output_bytes、≥event_page_bytes | 不可 | V1 |
| runtime.resources.event_page_rows | usize/行 | 64 / 64 | 1..=64 | 不可 | V1 |
| runtime.resources.event_page_bytes | usize/字节 | 524288 / 524288 | 1..=524288，且 ≤max_retained_bytes | 不可 | V1 |
| runtime.resources.run.max_provider_calls | u32/次 | 2 / 2 | >0；≤2（budget.rs:237-238） | 不可 | V1 |
| runtime.resources.run.max_tool_calls | usize/次 | 12 / 12 | >0；≤12；且减 recovery ≤10 | 不可 | V1 |
| runtime.resources.run.max_tool_output_bytes | usize/字节 | 262144 / 262144 | >0；≤262144 | 不可 | V1 |
| runtime.resources.run.max_concurrent_tools | usize/并发 | 4 / 4 | >0；嵌入式再被 min(2) | 不可 | V1 |
| runtime.resources.run.max_reflection_rounds | u32/轮 | 8 / 8 | 无校验（0 允许） | 不可 | V1 |
| runtime.resources.run.max_compactions | u32/次 | 8 / 8 | 无校验（0 允许） | 不可 | V1 |
| runtime.resources.run.max_duration_ms | u64/ms | 35000 / 35000 | >0；≤35000；且减 recovery ≤30000；嵌入式 Agent 内部另被 min(60000) | 不可 | V1 + V3（deadline 报错） |
| runtime.resources.storage.volume_bytes | u64/字节 | 1073741824 / 同 | >0；≤1GiB；其余配额之和 ≤ 它 | 不可 | V5 .storage 段 volume |
| runtime.resources.storage.memory_db_bytes | u64/字节 | 134217728 / 同 | >0；≤128MiB | 不可 | V5 .storage |
| runtime.resources.storage.graph_db_bytes | u64/字节 | 134217728 / 同 | >0；≤128MiB | 不可 | V5 .storage |
| runtime.resources.storage.wal_soft_bytes | u64/字节 | 33554432 / 同 | >0；≤32MiB | 不可 | V5 .storage |
| runtime.resources.storage.wal_reserve_bytes | u64/字节 | 33554432 / 同 | >0；≤32MiB | 不可 | V5 .storage |
| runtime.resources.storage.wal_per_database_soft_bytes | u64/字节 | 25165824 / 同 | >0；≤24MiB | 不可 | V5 .storage |
| runtime.resources.storage.wal_per_database_hard_bytes | u64/字节 | 33554432 / 同 | >soft；≤32MiB | 不可 | V5 .storage |
| runtime.resources.storage.wal_transaction_growth_bytes | u64/字节 | 2097152 / 同 | >0；≤2MiB | 不可 | V5 .storage |
| runtime.resources.storage.backup_temp_bytes | u64/字节 | 536870912 / 同 | >0；≤512MiB | 不可 | V5 .storage |
| runtime.resources.storage.backup_read_bytes_per_second | u64/字节/秒 | 4194304 / 同 | >0；≤4MiB | 不可 | V5 .storage |
| runtime.resources.storage.backup_write_bytes_per_second | u64/字节/秒 | 4194304 / 同 | >0；≤4MiB | 不可 | V5 .storage |
| runtime.resources.storage.backup_deadline_ms | u64/ms | 60000 / 同 | >0；≤60000 | 不可 | V5 .storage |
| runtime.resources.storage.backup_burst_bytes | u64/字节 | 262144 / 同 | >0；≤256KiB | 不可 | V5 .storage |
| runtime.resources.storage.logs_bytes | u64/字节 | 67108864 / 同 | >0；≤64MiB | 不可 | V5 .storage |
| runtime.resources.storage.reserve_bytes | u64/字节 | 134217728 / 同 | >0；≤128MiB | 不可 | V5 .storage |
| runtime.resources.storage.max_dedup_entries | usize/条 | 65536 / 同 | >0；≤65536 | 不可 | V5 .storage |
| runtime.resources.os_memory.full_group_bytes | u64/字节 | 268435456 / 同 | >0；limited ≤ full；full+reserve 不溢出（budget.rs:169-184） | 不可 | V1（**仅声明，不安装 cgroup**，见 budget.rs:148-149） |
| runtime.resources.os_memory.limited_group_bytes | u64/字节 | 134217728 / 同 | 同上 | 不可 | 同上 |
| runtime.resources.os_memory.system_reserve_bytes | u64/字节 | 134217728 / 同 | 同上 | 不可 | 同上 |

存储校验额外规则（全部来自 crates/claw-api/src/budget.rs:100-145）：任何配额为 0 报错；各库配额相加超出 volume 报错；WAL 分层 soft/hard 关系必须满足；backup_temp 不得超过 volume 等。错误文本为 "storage limits must be positive and fit within the volume"（budget.rs:142）；os_memory 的错误文本为 "invalid OS memory limits"（budget.rs:180）。

### 5.2 agent（15 键）

| 键 | 类型/单位 | 默认（PC/嵌入） | 校验/上限 | 生效说明 | 热更新 | 观测 |
|---|---|---|---|---|---|---|
| agent.name | String | Claw / Claw | 无校验 | 仅用于运行时 agent 状态投影（crates/claw-runtime/src/facade.rs:5600-5605） | 不可 | V1 [agent].name |
| agent.model | String | claude-3-5-sonnet-20241022 / llama3.2:latest | 严格解析必填；patch 时 1-256 字节且非空（config.rs:516-525）；claw config set 拒绝 | 仅作为请求 model 字段透传；板上无 model socket 时不产生实际模型调用 | patch | V1；V3 启动报错 |
| agent.temperature | f32 | 0.7 / 0.3 | 无加载校验；嵌入式 min(0.3) | 透传 provider | 不可 | V1；V2 不报 |
| agent.max_tokens | u32 | 4096 / 2048 | 无加载校验；嵌入式 min(2048) | 决定 output_reserve，直接参与 §4 预算 | 不可 | V2 .model_context.output_reserve |
| agent.system_prompt | Option<String> | null / null | 无 | 空串按 None 处理（crates/claw-runtime/src/intelligence.rs:281）；反射/KGR 关闭时 system_tokens=0 | 不可 | V1；V2 .model_context.system_tokens |
| agent.top_p | f32 | 1.0 / 1.0 | 0..=1（config.rs:944-949） | =1.0 时不发给 provider（controller.rs:599-603） | patch | V1 |
| agent.frequency_penalty | f32 | 0.0 / 0.0 | -2..=2（config.rs:950-957） | =0 时不发 | patch | V1 |
| agent.presence_penalty | f32 | 0.0 / 0.0 | -2..=2 | =0 时不发 | patch | V1 |
| agent.context_window | u32 | 0 / 0 | 无加载校验；嵌入式 0→4096、非 0→min(4096) | 决定 §4 的 window | 不可 | V2 .configuration.agent.context_window 与 .model_context.context_window 对比 |
| agent.stop_sequences | [String] | [] / [] | ≤4 条、每条 1-256 字节（config.rs:958-967） | 透传 provider | patch | V1 |
| agent.request_timeout_secs | u64/秒 | 120 / 30 | 无加载校验；0=不超时；嵌入式 min(30) | 单次 provider 请求超时 | patch | V1 |
| agent.max_retries | u32/次 | 3 / 1 | ≤10（config.rs:968-974） | provider 重试次数 | patch | V1 |
| agent.max_concurrent_runs | usize/个 | 4 / 1 | >0（config.rs:975-979）；嵌入式强制 1 | 只影响普通闸门；诊断闸门固定 1/0 | patch(重启) | V2 .admission.ordinary 与 .admission.diagnostic |
| agent.stream | bool | true / true | 无 | 请求 stream 开关 | patch | V1 |
| agent.skill_guidance | enum structured/concise | structured / structured | 反序列化枚举，非法值报错（claw-api/src/skill.rs:16-19） | 只影响技能目录展示，不影响执行许可（docs/DEV.md:71） | patch | V1 |

### 5.3 providers（62 键；板端全部无读取点）

事实：无界面宿主固定使用 HostProvider（src/host/provider.rs:21-35），配置里的 providers.* 仅在 src/chat.rs:23 调用的 provider_from_config（crates/claw-providers/src/lib.rs:148-190）中使用。因此板上 providers.* 不改变任何行为；agent.model 也只透传。实机验证只需确认"存在但不生效"。

9 个具名 provider × 6 个键 = 54 键。键路径为 providers.<name>.<key>，name ∈ {anthropic, openai, google, azure, groq, deepseek, together, fireworks, ollama}。

| 键（对每个 name） | 类型 | 缺省 | 校验 | 说明 |
|---|---|---|---|---|
| providers.<name>.api_key | Option<String> | None | 无 | claw config show 显示 [REDACTED]（config.rs:1029-1056）；板端无读取点 |
| providers.<name>.base_url | Option<String> | None；ollama 默认 http://localhost:11434 | 无 | 同上 |
| providers.<name>.model | String | 具名 provider 无默认（未配置时整段 None）；ollama 为 llama3.2:latest | 无 | 同上 |
| providers.<name>.enabled | bool | 具名 provider 无默认；ollama true | 无 | 同上 |
| providers.<name>.api_format | String | openai；ollama 为 ollama | 无 | 支持 openai/anthropic/google（注释），非法值在构造 provider 时才报错 |
| providers.<name>.display_name | Option<String> | None | 无 | 仅展示 |

默认实例：PC 构建只预置 providers.anthropic（model=claude-3-5-sonnet-20241022、enabled=true、api_format=anthropic）；嵌入式构建只预置 providers.ollama（base_url=http://localhost:11434、model=llama3.2:latest、enabled=true、api_format=ollama）（config.rs:1408-1418、1484-1496）。其余 provider 段默认 None。

providers.custom[]（8 键，数组元素）：

| 键 | 类型 | 默认 | 校验/说明 |
|---|---|---|---|
| providers.custom[].name | String | 必填 | 无 |
| providers.custom[].display_name | String | 必填 | 无 |
| providers.custom[].base_url | String | 必填 | 无 |
| providers.custom[].api_key | Option<String> | None | 可省略 |
| providers.custom[].model | String | 必填 | 无 |
| providers.custom[].api_format | String | openai | 无 |
| providers.custom[].enabled | bool | true | 无 |
| providers.custom[].models | [String] | [] | 仅向导用 |

（结构定义：crates/claw-config/src/config.rs:120-146、151-161、183-195、215-236。）

### 5.4 memory（4 键）

| 键 | 类型 | 默认（PC/嵌入） | 校验 | 生效说明 | 热更新 | 观测 |
|---|---|---|---|---|---|---|
| memory.backend | String | sqlite / sqlite | 仅接受 sqlite（大小写不敏感），否则启动失败 | 非 sqlite 直接拒绝："unsupported long-term memory backend '<x>'; only sqlite is durable" | 不可 | V3 启动日志 |
| memory.path | PathBuf | memory.db / memory.db | 非空；必须与 workspace.memory_dir 一致（docs/DEV.md:61） | 记忆库实际路径；相对路径按进程 cwd 解析（services.rs:1594） | 不可 | V1；V3 冲突报错 |
| memory.max_entries | usize/条 | 10000 / 500 | 无加载校验；0=拒绝新增（不是无限制） | 启动时固定，需重启（docs/DEV.md:63）；容量错误 "memory capacity N exceeded" | 不可 | V1；V2 .configuration.memory.max_entries |
| memory.embedding_model | Option<String> | None / None | 无 | **无读取点**（crates 下仅定义与测试） | 不可 | V1 |

### 5.5 security（8 键）

| 键 | 类型 | 默认 | 校验 | 生效说明（读取点） | 热更新 | 观测 |
|---|---|---|---|---|---|---|
| security.allowed_commands | [String] | ls, cat, grep, find | 无 | shell 工具命令白名单（claw-tools/src/registry.rs:365-392） | 不可 | V1 |
| security.blocked_commands | [String] | rm -rf /, mkfs, dd | 无 | 命令黑名单，优先于白名单（registry.rs:365-392） | 不可 | V1 |
| security.allowed_paths | [PathBuf] | [] | 无 | 空数组语义为"不限制路径"（registry.rs:564-579、2283） | 不可 | V1 |
| security.blocked_paths | [PathBuf] | /etc, /sys, /proc | 无 | 路径拒绝表（registry.rs:579） | 不可 | V1 |
| security.sandbox_enabled | bool | true | 无 | **无读取点**（crates 下仅 claw-config 定义/默认/测试） | 不可 | V1 |
| security.policy_mode | String | whitelist_auto | 仅识别 manual_confirm、read_only；其他值静默回退 whitelist_auto（registry.rs:183-186） | 工具策略模式 | 不可 | V1 + 行为实验 |
| security.allowed_domains | [String] | [] | 无 | 空=不限制域名；非空=仅允许列表（registry.rs:464-492） | 不可 | V1 |
| security.allowed_methods | [String] | ["GET"] | 无 | HTTP 方法白名单（registry.rs:460-470） | 不可 | V1 |

### 5.6 tools（3 键）

| 键 | 类型/单位 | 默认（PC/嵌入） | 校验 | 生效说明 | 热更新 | 观测 |
|---|---|---|---|---|---|---|
| tools.default_timeout_ms | u64/ms | 30000 / 15000 | 无 | 工具默认超时（registry.rs:169-175） | 不可 | V1 |
| tools.max_output_bytes | usize/字节 | 1048576 / 1048576 | 无 | 单次工具输出截断上限（registry.rs:1253、1501-1503） | 不可 | V1 |
| tools.max_concurrency | usize/并发 | 4 / 2 | 无 | 工具并发；嵌入式 min(2) 传入 run_budget（controller.rs:580-589） | 不可 | V1 |

### 5.7 extensions.skills[]（3 键/元素）

| 键 | 类型 | 默认 | 校验 | 说明 | 观测 |
|---|---|---|---|---|---|
| extensions.skills[].path | PathBuf | 必填 | 无 | 技能目录；镜像模板指向 /opt/fsq-claw/skills | V1 |
| extensions.skills[].required | bool | false | 无 | 缺失技能目录是否致命 | V1 |
| extensions.skills[].timeout_ms | Option<u64> | None | 无 | 单技能超时；None 用全局 | V1 |

### 5.8 robot（20 键；headless 下存在即拒启）

host 在 config.robot.is_some() 时直接失败："headless mode requires an inspection-only configuration"（src/host.rs:221-223）。robot.* 只在 RobotBrain 装配时由 claw-runtime robot feature 读取并校验（crates/claw-runtime/src/robot.rs:333）。板上 robotd 使用自己的 --fake --no-policy 参数，不读本文件（deploy/radxa-zero3w/image/overlay/etc/systemd/system/robotd.service）。

| 键 | 类型 | 默认 | 校验 |
|---|---|---|---|
| robot.transport.type | 枚举 tcp | 无默认（必填） | 只支持 tcp（config.rs:763-768） |
| robot.transport.addr | String | 无默认（必填） | 无 |
| robot.owner | String | claw | 无 |
| robot.robot_id | Option<String> | None | 无 |
| robot.max_linear_mm_s | i32 | 1000 | RobotBrain::validate_config |
| robot.max_angular_mdeg_s | i32 | 180000 | 同上 |
| robot.max_motion_duration_ms | u64 | 10000 | 同上 |
| robot.lease_duration_ms | u64 | 5000 | 同上 |
| robot.telemetry_timeout_ms | u64 | 1000 | 同上 |
| robot.command_timeout_ms | u64 | 1000 | 同上 |
| robot.assurance_mode | enum guarded | guarded | 仅 guarded 被接受；显式 legacy 在加载时 fail-closed 拒绝；guarded 需设备能力证明（claw-api/src/runtime.rs） |
| robot.protocol_mode | enum | auto | 同上；具体变体见 claw-api/src/runtime.rs:262-269 |
| robot.max_acceleration_mm_s2 | Option<i32> | None | 仅 guarded 使用 |
| robot.max_deceleration_mm_s2 | Option<i32> | None | 同上 |
| robot.max_jerk_mm_s3 | Option<i32> | None | 同上 |
| robot.min_clearance_mm | Option<i32> | None | 同上 |
| robot.safety_margin_mm | Option<i32> | None | 同上 |
| robot.max_telemetry_age_ms | Option<u64> | None | 同上 |
| robot.max_device_timestamp_age_ms | Option<u64> | None | 同上 |

（字段定义：crates/claw-config/src/config.rs:763-824；全部 robot 键在 headless 下不可达，改动只会导致启动失败。）

### 5.9 workspace（8 键）

| 键 | 类型 | 默认 | 校验 | 生效说明 | 热更新 | 观测 |
|---|---|---|---|---|---|---|
| workspace.root | PathBuf | "." | 仅 ConfigPatch：必须存在且为目录、会 canonicalize、必须在 managed_roots 内或把 root 加入；文件层加载无此校验 | 数据根；memory.path 应位于其 memory_dir（docs/DEV.md:61） | patch | V1 |
| workspace.managed_roots | [PathBuf] | ["."] | 仅 ConfigPatch：≤32 个、去重、canonicalize、每个必须存在（config.rs:606-630）；文件层加载无此校验 | 允许工作的根集合 | patch | V1 |
| workspace.memory_dir | PathBuf | memory | 无加载校验 | 记忆/图库/备份的实际目录（services.rs:160-173） | 不可 | V1 |
| workspace.logs_dir | PathBuf | logs | 无 | 日志目录（services.rs:684-695） | 不可 | V1 |
| workspace.temp_dir | PathBuf | tmp | 无 | 临时目录 | 不可 | V1 |
| workspace.log_retention_days | u32/天 | 30 | 无 | 日志保留天数（services.rs:690） | 不可 | V1 |
| workspace.log_cleanup_interval_hours | u32/小时 | 24 | 无 | 清理周期（services.rs:691） | 不可 | V1 |
| workspace.log_queue_capacity | usize/条 | 512 | 加载期无校验（仅测试断言 ≥64，config.rs:1642） | 日志队列容量（services.rs:692） | 不可 | V1 |

### 5.10 tui（17 键；板端无 tui feature，全部无读取点）

| 键 | 类型 | 默认 | 校验 | 热更新 |
|---|---|---|---|---|
| tui.theme | String | catppuccin_mocha | patch 时枚举六个值（config.rs:555-572） | patch |
| tui.sidebar_visible | bool | true | 无 | 不可 |
| tui.sidebar_width | u16/% | 20 | 注释称 10-40，无加载校验 | 不可 |
| tui.header_height | u16/行 | 3 | 无 | 不可 |
| tui.show_welcome | bool | true | 无 | 不可 |
| tui.mouse_enabled | bool | true | 无 | 不可 |
| tui.split_mode | String | single | 无枚举校验 | 不可 |
| tui.active_panel | String | chat | 无枚举校验 | 不可 |
| tui.tick_rate_ms | u64/ms | 50 | 注释称 16-200，无加载校验 | 不可 |
| tui.code_line_numbers | bool | true | 无 | 不可 |
| tui.word_wrap | bool | true | 无 | 不可 |
| tui.max_chat_lines | usize/行 | 0（0=不限） | 无 | 不可 |
| tui.smooth_scroll | bool | true（嵌入式 false） | 无 | 不可 |
| tui.show_timestamps | bool | false | 无 | patch |
| tui.compact_mode | bool | false（嵌入式 true） | 无 | patch |
| tui.notification_sound | bool | false | 无 | 不可 |
| tui.keybindings | map<String,String> | {} | 无 | 不可 |

### 5.11 gui（2 键；板端无 GUI，全部无读取点）

| 键 | 类型/单位 | 默认 | 校验 | 热更新 |
|---|---|---|---|---|
| gui.font_size | u16/px | 14 | patch 时 10..=24（config.rs:580-588） | patch |
| gui.sidebar_width | u16/px | 256 | patch 时 200..=400（config.rs:589-596） | patch |

### 5.12 键数核对

| 分组 | 键数 |
|---|---|
| runtime（含 resources/run/storage/os_memory） | 37 |
| agent | 15 |
| providers（9 具名 ×6 + custom ×8） | 62 |
| memory | 4 |
| security | 8 |
| tools | 3 |
| extensions.skills[] | 3 |
| robot | 20 |
| workspace | 8 |
| tui | 17 |
| gui | 2 |
| **合计** | **179** |

板端有读取点的键：agent 15（全部至少被 controller 映射）+ runtime 顶层 3 + resources 直系 8 + run 7 + storage 16 + os_memory 3（仅声明）+ memory 3（embedding_model 除外）+ security 7（sandbox_enabled 除外）+ tools 3 + workspace 8 + extensions 3 = 76。其余 103 键在板端无行为影响（见各表"无读取点"标注）。

## 6. 实机观测命令模板（全部只读）

统一前置：所有命令在板上执行；GATEWAY_TOKEN 从 /etc/fsq-claw/gateway.env 读取，不要回显到终端历史。

    # V0 确认 cwd、用户与三层文件是否存在
    systemctl show claw-host.service -p WorkingDirectory -p User -p ExecStart
    sudo -u claw sh -c 'pwd; ls -la /var/lib/claw-agent/config.toml /var/lib/claw-agent/.claw/config.toml /var/lib/claw-agent/.config/claw/config.toml 2>&1'

    # V1 合并后的文件层配置（TOML；只反映默认层+global+local，不含钳制）
    sudo -u claw sh -c 'cd "$(systemctl show -p WorkingDirectory --value claw-host.service)" && /opt/fsq-claw/bin/claw config show'

    # V2 生效预算与准入快照
    TOKEN=$(sudo sed -n 's/^FSQ_GATEWAY_TOKEN=//p' /etc/fsq-claw/gateway.env)
    curl -s -H "Authorization: Bearer $TOKEN" http://127.0.0.1:8080/v1/runtime \
      | jq '{configuration, model_context, admission, resource_limits, resource_usage, resource_usage_mode}'

    # V3 启动与运行错误（含预算/后端/解析失败）
    sudo journalctl -u claw-host.service -n 100 --no-pager | grep -E 'context budget|unsupported long-term memory backend|missing field|invalid task resource limits|config'

    # V4 重启预算（2/15min，4/hour）
    sudo -u claw /opt/fsq-claw/bin/claw restart-state --data-dir /var/lib/claw-agent/memory

    # V5 存储台账（在 V2 的 URL 后加 ?storage=1）
    curl -s -H "Authorization: Bearer $TOKEN" 'http://127.0.0.1:8080/v1/runtime?storage=1' | jq '.storage_status'

    # V6 直接看网关环境（确认端口/主体/socket，不打印 token）
    sudo sed -e 's/^FSQ_GATEWAY_TOKEN=.*/FSQ_GATEWAY_TOKEN=<redacted>/' /etc/fsq-claw/gateway.env

V1 的选择器写法：TOML 段 + 键名，例如 [runtime].max_outstanding_runs、[agent].max_tokens、[workspace].memory_dir。V2 的 jq 路径见 §4.3。V2/V5 的端口取 gateway.env 里的 FSQ_GATEWAY_LISTEN；该变量缺省为 127.0.0.1:8080（services/gateway-rust/src/main.rs:13、unix.rs:862-863）。

注意：V1 在 claw 用户下运行；若文件权限是 root:claw 0640（postinst 的设置，deploy/radxa-zero3w/image/packages/fsq-test-image/DEBIAN/postinst:48-50），claw 可读；若按 verify.sh 的 0600 则只有 root 可读，需 sudo -u root。这是两个脚本的口径冲突（残留风险 R5）。

## 7. 已知陷阱

1. **镜像配置是装饰品**。claw serve 无 --config；WorkingDirectory=/var/lib/claw-agent 下没有 config.toml，claw 的 $HOME 也是 /var/lib/claw-agent，$HOME/.config/claw/config.toml 不存在；因此板上实际是 Config::embedded_default()（deploy/radxa-zero3w/TEST-REPORT.md:293-299）。改 /opt/fsq-claw/config/config.toml 不产生任何效果。
2. **配置模板本身解析不了**。config.toml.tmpl 的 [memory] 只有 path、缺 backend，用 Config::load（storage-migrate --source-config）会报 "missing field backend"（deploy/radxa-zero3w/UPGRADE.md:25-34、image/templates/config.toml.tmpl:23-24）。
3. **context_window=0 不是"自动"**。嵌入式一律变 4096，且大于 4096 的值被静默压到 4096（agent/mod.rs:507-513、controller.rs:613-617）。
4. **max_tokens 与工具 schema 共同决定成败**。4096 窗口下固定开销 256+1979=2235，max_tokens 必须 ≤1861；默认 2048 时 input_budget=-187，所有 run 在请求期失败（TEST-REPORT.md:301-312）。
5. **准入不是配置项**。诊断路径固定 1/0；改 max_concurrent_runs、active_tasks 或 FSQ_RESOURCE_PROFILE 都不会让 4 路并发变多；第 2 个并发请求立即 429（facade.rs:1517-1528、TEST-REPORT.md:360-381）。
6. **waiting_tasks=0 立即 Busy**。留空队列会让第 2 个请求不等候而直接 429 "runtime is busy (runtime_tasks: 1/1)"（services.rs:877-891）。
7. **robot 段存在即拒启**。配置 [robot] 后 host 报 "headless mode requires an inspection-only configuration"（src/host.rs:221-223）。
8. **环境变量不覆盖配置**。config.example.toml 头部声称 "Environment variables override config file values" 是错误说明；claw-config 无任何 env 覆盖（deploy/radxa-zero3w/payload/bundle/config/config.example.toml:4）。
9. **policy_mode 非法值静默降级**。只有 manual_confirm、read_only 有专门分支，其余一律 whitelist_auto，不报错（claw-tools/src/registry.rs:183-186）。
10. **run 预算上限会拒绝"看似合理"的值**。RunBudget::default 的 max_tool_output_bytes=16MiB，但 ResourceLimits::validate 要求 ≤256KiB，直接抄默认会报 "invalid task resource limits"（crates/claw-api/src/model_roles.rs:116-139；budget.rs:240）。
11. **os_memory 只是声明**。注释明确 "platform cgroup enforcement is installed outside this process"；三个 os_memory 值不控制 cgroup（budget.rs:148-149）。
12. **配置修改只能重启生效**。无文件监听、无 HTTP 配置路由（controller.rs:311-347；gateway unix.rs:159-187）；且重启受 2/15min、4/hour 预算限制（UPGRADE.md:84-89、137-153；restart-state 输出）。
13. **备份回退是静默的**。主文件损坏时用最新有效备份，只有 warn 日志（RUST_LOG=info 才看得到）；实机验证必须比对备份时间（config.rs:1199-1265）。
14. **storage-migrate --source-config 用严格解析**。稀疏配置文件会因缺少必填字段被拒绝；先 claw config show 导出一份完整 TOML 作为 source-config（UPGRADE.md:25-34；config.rs:1013-1023）。
15. **providers 在板上完全无效**。无界面 host 用 HostProvider，不构造云端 provider；模板里的 providers.deepseek 只是占位（src/host/provider.rs:21-35；src/chat.rs:23）。
16. **三个 claw-host.service 变体不一致**。镜像版 WorkingDirectory=/var/lib/claw-agent、LimitNOFILE=1024:4096；payload 版 /opt/fsq-claw、LimitNOFILE=256:256；deploy/radxa-zero3w/systemd 下还有第三个。改配置前先 V0 确认实际单元（image/overlay/...:15-22；payload/board/systemd/...:14）。
17. **配置键拼错多数不报错**。Config/agent/memory/security/workspace 没有 deny_unknown_fields，写 context_windows 会静默忽略；只有 runtime.resources 及其 storage/os_memory 子树会拒绝，runtime.resources.run 也不拒绝（config.rs:23-47；budget.rs:47、151、188）。
18. **文档行号漂移**。UPGRADE.md/TEST-REPORT.md 引用的 facade.rs:1309/2433、services.rs:869、controller.rs:570 在当前 HEAD 已分别移到 1517-1528、2774、877、591；排障时按本文件行号，不要按旧报告（本文件全部按 HEAD 777c4bf 重取）。

## 8. 未在源码中找到 / 需实测确认

| 项 | 现状 | 实机确认方法 |
|---|---|---|
| runtime.terminal_retention_days=0 的语义 | 源码只把它透传给维护窗口，无 0 特判 | 设 0 后 V2 .maintenance 与 V3 观察是否立即清理 |
| workspace.log_queue_capacity 的真实下限 | 仅测试断言 ≥64；加载期无校验 | 设 1 后启动，V3 看是否 panic 或阻塞 |
| os_memory.* 是否有平台侧 cgroup 执行 | 源码注释称不安装 | 比对 /sys/fs/cgroup 的 memory.max 与配置值（V0 同级） |
| memory.embedding_model | 无任何读取点 | 改值后 V1 与行为不变即证明装饰 |
| security.sandbox_enabled | 无任何读取点 | 同上 |
| providers.* 在板端的实际效果 | 静态判定无读取点 | 改 api_key 后 V2 无变化、V3 无 provider 初始化日志即证明 |
| 中文提示下的 token 估算精度 | 估算按字节长度，中文会高估 | 用固定中文 prompt 跑 V2，对比 conversation_tokens 与实际 token |
| gateway 五个 FSQ_GATEWAY_* 环境变量 | 不属于 claw-config；实际值在 /etc/fsq-claw/gateway.env | V6 + gateway 日志 |
| robotd 的参数 | robotd 自有 CLI，不读 claw config | systemctl cat robotd.service |
| 两个文件权限口径（0640 vs 0600） | postinst 与 verify.sh 冲突 | V0 的 ls -l 结果 |
| DEV.md:17 提到的 load_with_fallback | 当前源码不存在该函数，只有 try_load_with_fallback | 以源码为准；文档漂移记录 |
| 板上重启预算的具体剩余次数 | 由二进制状态文件维护，不是配置项 | V4 |

## 9. 验证过的出处清单

- crates/claw-config/src/config.rs：24-47（Config）、51-76（RuntimeConfig）、79-117（AgentConfig）、120-146（ProvidersConfig）、151-161（Ollama）、183-195（ProviderConfig）、215-236（Custom）、253-307（Tui）、333-342（Gui）、353-660（ConfigPatch/apply）、470-480（write_target）、677-760（default_* 函数）、709-733（Memory/Security）、735-761（Tools/Extensions）、763-824（Robot）、826-848（Workspace）、944-994（validate_*）、1013-1023（load）、1029-1056（redacted）、1101-1185（patch/save/paths/profile）、1187-1269（overlay/备份）、1271-1385（原子保存/合并）、1387-1544（两套默认）。
- crates/claw-api/src/budget.rs：40-97（StorageLimits）、100-145（storage validate）、148-184（OsMemoryLimits）、186-276（ResourceLimits）、319-339（ContextBudgetSnapshot）。
- crates/claw-api/src/model_roles.rs：116-155（RunBudget 默认与校验）。
- crates/claw-runtime/src/agent/process.rs：50-52、82-98、1519-1548、1682-1722。
- crates/claw-runtime/src/agent/mod.rs：106-172（Default/for_embedded）、333-336（Context）、453-517（constrain_for_embedded）。
- crates/claw-runtime/src/controller.rs：160-215（RuntimeSnapshot）、560-625（agent_config_for）、659-732（changed_fields）。
- crates/claw-runtime/src/services.rs：232-233、384-394、690-692、720、877-891、1594（路径解析）。
- crates/claw-runtime/src/facade.rs：1463-1542、1517-1528、2774-2783、2800-2810。
- crates/claw-runtime/src/context.rs：18-20、127-141、410-426；crates/claw-runtime/src/intelligence.rs：274-315、327-334。
- crates/claw-tools/src/registry.rs：169-201、365-392、437-492、564-579。
- crates/claw-providers/src/lib.rs：148-190。
- src/cli.rs：20-44、152-157；src/commands.rs：15-42、130-149、182-241；src/host.rs：191-372、740-774、776-811；src/host/provider.rs：21-35；src/main.rs：75-109。
- services/gateway-rust/src/main.rs：1-70；unix.rs：140-156、159-187、323-327。
- deploy/radxa-zero3w：image/templates/config.toml.tmpl、image/templates/gateway.env.tmpl、image/overlay/etc/systemd/system/claw-host.service、image/build.sh:288-291、image/provision_image.py:327、image/packages/fsq-test-image/DEBIAN/postinst:48-50、payload/board/systemd/claw-host.service:14、payload/bundle/config/config.example.toml:4、install-board.sh:77-81、UPGRADE.md:25-34、84-89、137-153、TEST-REPORT.md:293-312、360-381、payload/board/board.env。
- docs/DEV.md：17、57、61、63、67、71。

## 10. 覆盖统计与残留风险

- 覆盖：claw-config 的 11 个顶层配置段、179 个叶子键、100% 覆盖（逐键给出来源与观测点）。端点数：GET /v1/runtime（含 ?storage=1）1 个；CLI 配置入口 3 个（serve 的配置发现、config show、config set）；持久化写入口 2 个（ConfigPatch、Config::save）。
- 残留风险：
  - R1 板端实际配置仍需 lead 在实机确认（本文件只能静态证明路径与读取点）。
  - R2 本文件按 HEAD 行号引用；分支再前进后行号会漂移。
  - R3 providers/security.sandbox_enabled/memory.embedding_model 的"无读取点"是当前 crates 的静态结论，不代表未来 feature 组合（如 tui/gui/robot）不使用。
  - R4 os_memory 的 cgroup 行为依赖镜像/平台，不在 claw 源码内。
  - R5 postinst 0640 与 verify.sh 0600 的权限口径冲突，可能导致 claw 用户读不到配置文件；需实机确认。
  - R6 三个 claw-host.service 变体的 WorkingDirectory 不同；实机必须先 V0，否则所有路径结论都错位。
