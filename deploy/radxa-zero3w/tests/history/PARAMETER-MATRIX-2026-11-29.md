# Radxa Zero 3W 参数矩阵（2026-11-29 新构建）

- 目的：给出本轮「777c4bf 新构建 + 参数矩阵」的**可复核参数矩阵**。每一行按“配置值 → 生效值 → 观测途径”记录，不把 qemu 结果当成板端结果。
- 构建树：`777c4bf85524404d4d1dedf0298dbeb6c6e42c6d`；**工作区 HEAD：`38ceb4c7a7d338194ded793d63581a6f7dc7d21e`**（相对 777c4bf 仅 `scripts/quality-check.ps1` 与 `tests/quality_test_execution.ps1` 共 +11 行，不涉 Rust）→ 全文统一写作「构建树 777c4bf → 工作区 HEAD 38ceb4c（仅质量脚本差异）」。
- 构建环境：docker 镜像 `sha256:f3044990bbc364c3472ac25b14e2eba5d52b8890d39ac26c3574a7ddbccfd779`（与 `fsq-claw-verify:20261119` 同 image id），入口 `scripts/check-microduck-linux.sh`，target `aarch64-unknown-linux-gnu`。
- 产物（板端 `/tmp/claw-777c4bf` 与构建产物 sha256 一致）：

| 文件 | 字节 | sha256 |
|---|---:|---|
| `bin/claw` | 6,596,440 | `97dc5328205a393b6c1ad6b00c0e8aa6f29230ce4462e41a4b8133a23d065b6c` |
| `bin/claw-gateway` | 2,045,792 | `ff2516781b7c55b2093d6d8e2b286b5736d7f3d0c60c84aa77c674b135930f98` |
| `lib/claw/libsqlite3.so.0` | 1,207,616 | `4fda8e0414064fa05be13cd5f77318210cff368a7775856893bb08aef51ba069` |

- 板端部署与启动：第一轮（2026-11-29T04:53Z）`/tmp/claw-777c4bf/{bin,lib/claw}`；`claw` 用户在 `/var/lib/claw-agent-v3` 下 `claw serve --socket /run/claw-agent/runtime.sock --principal operator --microduck-socket /run/robotd.sock`，启动前申请过一次 `restart-permit`（`permit_pending=true`、`last_15_minutes=1`）。
- 板端第二轮（2026-11-29T11:30Z 恢复后）：重新上传同 sha256 产物到 `/tmp/claw-777c4bf`，改用全新数据根 `/var/lib/claw-agent-v4`（首启不消耗重启许可）启动 host + gateway（`FSQ_RESOURCE_PROFILE=diagnostic`，`0.0.0.0:8080`）；矩阵跑完后停新构建，恢复 `claw-host`/`claw-gateway`/`robotd` 为旧构建运行。
- 证据目录：`.sisyphus/evidence/npu-20261129-param-matrix/`。该目录被 `.gitignore` 忽略，**不在 Git 中**；文中所有 `.sisyphus/evidence/...` 路径均指本机证据文件，不是仓库跟踪内容。源码行号以工作区 HEAD 38ceb4c 为准。

## 0. 阅读约定

### 0.1 环境标签

| 标签 | 含义 |
|---|---|
| 板卡 | Radxa Zero 3W（RK3566，Debian 12，kernel 6.1.84-10-rk2410-nocsf，Mem 973 MiB，robotd **FakeIo**）；只有该环境的结果可称为实机结果 |
| board（新构建） | **Radxa 实机 + 新构建**：777c4bf 三件产物（sha256 与构建一致）运行在 `/tmp/claw-777c4bf`，数据根 `/var/lib/claw-agent-v4`；本轮 2026-11-29T11:30Z 恢复后的实机矩阵即该环境 |
| qemu-aarch64 | 同一容器内 `qemu-aarch64 -L /opt/fsq-deploy-sdk/usr/aarch64-linux-gnu` 运行同一 sha256 的 aarch64 产物；**不是板卡** |
| 本机容器 | x86_64 容器内的工具/脚本（如 `curl`、`claw config`） |

### 0.2 状态词表（全文只用这四个）

| 词 | 含义 |
|---|---|
| PASS | 在本轮指定环境实际观测到，且观测值与规范/期望一致 |
| PARTIAL | 实际观测到一部分，或行为与规范存在差异/口径缺陷，尚不能定案 |
| BLOCKED | 依赖板卡或 robotd 真实设备，本轮无法执行 |
| 未测（缺证） | 没有本轮证据；给出复测命令，**不得**按默认值或源码推断为通过 |

> 不使用 `VERIFIED`、`已完成`、`通过` 等升级表述；qemu 行一律标注环境，板端行以 `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json`、`runtime-v4-board.json` 等板端证据为准。**`board` 环境 = Radxa 实机 + 新构建**；`board` 的 PASS 不能回填成 qemu 的结论，qemu 的结论也不得升级为 board。

### 0.3 本轮测试用例与环境

| 用例集 | 环境 | 内容 | 证据 |
|---|---|---|---|
| 板端快照 | 板卡 | `/v1/runtime` 全量快照（04:53Z） | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json` |
| 板端 health | 板卡 | 1 次 `microduck health` run + ack | `.sisyphus/evidence/npu-20261129-param-matrix/probe-health-1.json` |
| qemu 矩阵 1 | qemu-aarch64 | 10 个配置用例，逐例读 `/v1/runtime`、HTTP 状态、并发准入 | `.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json` |
| qemu 校验 2 | qemu-aarch64 | 9 个配置校验/类型/缺段用例 | `.sisyphus/evidence/npu-20261129-param-matrix/matrix2-results-qemu.json` |
| qemu 校验 3 | qemu-aarch64 | 5 个 connect 判活用例（含未知键） | `.sisyphus/evidence/npu-20261129-param-matrix/matrix3-results-qemu.json` |
| CLI 矩阵 | qemu-aarch64 | 22 段子命令/错误路径 | `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` |
| 429/preview | qemu-aarch64 | 原始 header 与 preview body 形状复测 | `.sisyphus/evidence/npu-20261129-param-matrix/retry-after-and-preview-qemu.md` |
| board 矩阵 v4 | 板卡（新构建） | `board_matrix.py` 8 项判定 + 20 次串行 + burst 3 + probes | `.sisyphus/evidence/npu-20261129-param-matrix/board-matrix-v4.json`、`board-matrix-v4.log` |
| board 快照 v4 | 板卡（新构建） | 启动时与重启后 `/v1/runtime` 全量 | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-v4-board.json`、`runtime-v4-after-restart.json` |
| board 重启许可 | 板卡（新构建） | 运行中拒绝 / 退出后授予 / 启动后消费三段 | `.sisyphus/evidence/npu-20261129-param-matrix/board-restart-permit.txt` |
| board Microduck | 板卡（新构建） | robotd FakeIo agent socket 60 s/50 Hz 租约探针 | `.sisyphus/evidence/npu-20261129-param-matrix/agent-probe-v4.json` |
| board 恢复与摘要 | 板卡 | 恢复过程、8 项判定、数据根布局、持久化缺口 | `.sisyphus/evidence/npu-20261129-param-matrix/board-retest-summary.md`、`board-final-verify.txt` |

---

## 1. 配置参数层（agent / runtime / resources / workspace / memory / security / tools）

### 1.1 配置来源、优先级与生效管线

规范：`deploy/radxa-zero3w/specs/config-parameters.md` §1、§3、§4；源码：`crates/claw-config/src/config.rs:1150-1197`（合并）、`:944-994`（校验）、`crates/claw-runtime/src/controller.rs:559-625`（映射）、`crates/claw-runtime/src/agent/mod.rs:458-516`（嵌入式钳制）。

| 层/环节 | 规范 | 本轮配置值 → 生效值 → 观测途径 | 结论 | 证据 |
|---|---|---|---|---|
| 嵌入默认（`feature=embedded`） | `Config::embedded_default()`：model `llama3.2:latest`、max_tokens 2048、context_window 0、memory.max_entries 500、resources 全默认（`crates/claw-config/src/config.rs:1464-1530`） | 无配置文件时：板端 `/v1/runtime.configuration` 报 `max_tokens=2048, context_window=0, max_concurrent_runs=1, memory.max_entries=500`；`claw config show` 142 行含 `active_tasks=8`、`waiting_tasks=16`、`max_tokens=2048`、`context_window=0` | PASS | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json`（`configuration`）；`.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` §1；`.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/config-default.toml` |
| 全局层 | `dirs::config_dir()/claw/config.toml`（`crates/claw-config/src/config.rs:1123-1128`） | qemu 中 `claw config set agent.max_tokens 512` 生成 **141 行 PC 基线文件**（model `claude-3-5-sonnet-20241022`、temperature 0.7、request_timeout 120、max_retries 3、max_concurrent_runs 4、memory.max_entries 10000）；`claw status` 只读该层并显示 `Model/Provider: claude-3-5-sonnet-20241022` | PARTIAL（写回基线错位，见 §5 D5） | `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` §2/§5/§15；`.tmp/param-build-777c4bf/work/home/.config/claw/config.toml`（临时产物，不入 Git） |
| 本地层 | `<cwd>/config.toml`，否则 `<cwd>/.claw/config.toml`（`crates/claw-config/src/config.rs:1132-1143`） | qemu 矩阵把每个用例写入 `<cwd>/config.toml`：`context_window=8192` → `/v1/runtime.model_context.context_window=4096`；`max_tokens=5000` → `output_reserve=2048` | PASS（本地层被加载，钳制生效） | `.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（`window8192`、`tokens5000`） |
| 合并顺序 | 嵌入默认 → 全局 → 本地，后层覆盖前层；每次合并后重新 `try_into::<Config>` 并校验（`crates/claw-config/src/config.rs:1150-1172`） | qemu 先用默认启动（max_tokens 2048），set 后再 `config show` 得 512；矩阵用例本地层值覆盖默认 | PASS | `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` §1/§2/§5；`.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json` |
| 嵌入式硬钳制 | `constrain_for_embedded()`：max_tokens `min(2048)`、context_window 非 0 时 `min(4096)`、max_concurrent_runs 固定 1、temperature `min(0.3)`、tool 并发 `min(2)`（`crates/claw-runtime/src/agent/mod.rs:458-516`） | 配置 `context_window=8192` → 生效 4096；`max_tokens=4096/5000` → output_reserve 2048；`max_tokens=512` → 512；全部**无 warning** | PASS（钳制可观测）/ PARTIAL（无告警，见 §5 D2） | `.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（`window8192`、`tokens4096`、`tokens5000`、`tokens512`） |
| 离线 fail-open | 启动期 `ensure_model_input_capacity()` 仅在 `!offline` 时执行（`src/host.rs:306-325`）；`offline = model_socket.is_none() \|\| profile==Diagnostic` | 配置 `context_window=2048 + max_tokens=1024`：`model_context={context_window:2048, output_reserve:1024, input_budget_tokens:null}`，宿主仍启动并 `/v1/runtime` 200；`max_tokens=0` 也正常启动（`output_reserve=0`、`input_budget=2112`） | PASS（观测）/ 风险（预算不可用仍运行，见 §5 D3/D4） | `.sisyphus/evidence/npu-20261129-param-matrix/matrix2-results-qemu.json`（`window_lt_fixed`、`tokens_zero`）；`.sisyphus/evidence/npu-20261129-param-matrix/matrix3-results-qemu.json`（`window_lt_fixed`、`tokens_zero` live=true） |

### 1.2 agent（15 键）

规范：`deploy/radxa-zero3w/specs/config-parameters.md` §5.2。生效映射：`crates/claw-runtime/src/controller.rs:559-625`；钳制：`crates/claw-runtime/src/agent/mod.rs:458-516`。

| 键 | 配置值（本轮用例） | 生效值（实测） | 观测途径 | 规范要点（默认/范围/钳制） | 结论 | 证据 |
|---|---|---|---|---|---|---|
| `agent.name` | 默认 `Claw` | 未单独投影 | `claw config show` | 无校验，仅状态投影 | 未测（缺证） | `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` §1；`.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/config-default.toml:50` |
| `agent.model` | 默认 `llama3.2:latest`；`config set` 后全局层写 `claude-3-5-sonnet-20241022` | `/v1/runtime` 不投影；`claw status` 显示 `claude-3-5-sonnet-20241022` | `config show` / `status` | PC 默认 claude，嵌入默认 llama3.2；`claw config set` 拒绝改 model（`src/commands.rs:203-208`） | PARTIAL（展示/写回缺陷，D5） | `.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/config-default.toml:51`；`.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` §15 |
| `agent.temperature` | 用例 2.5 | 启动成功；API 不投影 | `/v1/runtime` 200 + host_log 无错误 | 加载无范围校验；嵌入式 `min(0.3)` | PARTIAL（fail-open，D4） | `.sisyphus/evidence/npu-20261129-param-matrix/matrix2-results-qemu.json`（`temp_range`）；`.sisyphus/evidence/npu-20261129-param-matrix/matrix3-results-qemu.json`（live=true） |
| `agent.max_tokens` | 512 / 2048 / 4096 / 5000 / 0 | output_reserve：512 / 2048 / **2048（4096 被钳）** / **2048（5000 被钳）** / 0 | `/v1/runtime.model_context.output_reserve` | 无加载校验；嵌入式 `min(2048)`；0 无下限 | PASS（钳制与 0 均可观测）；0 的下限缺失见 D4 | `.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（`tokens512/4096/5000`）；`.sisyphus/evidence/npu-20261129-param-matrix/matrix2-results-qemu.json`（`tokens_zero`） |
| `agent.system_prompt` | 默认 null | `system_tokens=0` | `/v1/runtime.model_context.system_tokens` | 空串按 None；默认无提示时 0 | PASS（仅默认路径；自定义未测） | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json`（`model_context`） |
| `agent.top_p` | 默认 1.0 | 未单独投影 | `config show` | 0..=1（`config.rs:944-949`）；=1 不发 | 未测（缺证） | `.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/config-default.toml:54` |
| `agent.frequency_penalty` | 默认 0.0 | 未单独投影 | `config show` | -2..=2（`config.rs:950-957`） | 未测（缺证） | `.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/config-default.toml:55` |
| `agent.presence_penalty` | 默认 0.0 | 未单独投影 | `config show` | -2..=2（`config.rs:950-957`） | 未测（缺证） | `.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/config-default.toml:56` |
| `agent.context_window` | 0 / 1024 / 2048 / 8192 | 4096 / 1024 / 2048 / **4096（8192 被钳）** | `/v1/runtime.configuration.agent.context_window` + `.model_context.context_window` | 无加载校验；0→4096、非 0→`min(4096)` | PASS | `.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（`window0`、`smallwin`、`window_lt_fixed` 同类、`window8192`）；`.sisyphus/evidence/npu-20261129-param-matrix/matrix2-results-qemu.json`（`window_lt_fixed`） |
| `agent.stop_sequences` | 默认 [] | 未单独投影 | `config show` | ≤4 条、每条 1-256 字节（`config.rs:958-967`） | 未测（缺证） | `.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/config-default.toml:58` |
| `agent.request_timeout_secs` | 嵌入默认 30 | 未单独投影 | `config show` | 无加载校验；0=不超时；嵌入式 `min(30)` | 未测（缺证） | `.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/config-default.toml:59` |
| `agent.max_retries` | 嵌入默认 1 | 未单独投影 | `config show` | ≤10（`config.rs:968-974`） | 未测（缺证） | `.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/config-default.toml:60` |
| `agent.max_concurrent_runs` | 0 / 1 / 4 | 0：启动期硬失败；4：`admission.ordinary.available_active=4`、`available_waiting=4`，但 `admission.diagnostic` 仍 1/0 | `/v1/runtime.admission` | >0（`config.rs:975-979`）；嵌入式强制 1；诊断闸门固定 `AdmissionBudget::new(1,0)` | PARTIAL（配置投影 ≠ 实际可用并发，见 §5/§3.3） | `.sisyphus/evidence/npu-20261129-param-matrix/matrix2-results-qemu.json`（`conc_zero`）；`.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（`maxconc4`） |
| `agent.stream` | 默认 true | 未单独投影 | `config show` | 无校验 | 未测（缺证） | `.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/config-default.toml:62` |
| `agent.skill_guidance` | 默认 structured | 未单独投影 | `config show` | 枚举 structured/concise，非法值反序列化报错 | 未测（缺证） | `.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/config-default.toml:63` |

### 1.3 runtime（37 键）

规范：`deploy/radxa-zero3w/specs/config-parameters.md` §5.1；校验实现 `crates/claw-api/src/budget.rs:226-276`。下列「生效值」均为板端 `/v1/runtime.resource_limits` 的实测投影（2026-11-29T04:53Z），等于默认值；**边界/越界行为**见 §1.6 与 §5。

#### 1.3.1 runtime 顶层（3 键）

| 键 | 默认（嵌入/PC） | 生效值（板端实测） | 观测途径 | 规范 | 结论 | 证据 |
|---|---:|---:|---|---|---|---|
| `runtime.max_outstanding_runs` | 256 | 256（`config show`） | `claw config show` | >0，无上限 | PASS（默认回显） | `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` §1 |
| `runtime.terminal_retention_days` | 30 | 30 | `/v1/runtime.configuration.runtime.terminal_retention_days` | 无范围校验 | PASS | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json`（`configuration.runtime`） |
| `runtime.max_terminal_requests` | 10000 | 10000 | 同上 | >0 | PASS | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json`（`configuration.runtime`） |

#### 1.3.2 runtime.resources 直系（8 键）

| 键 | 默认 | 生效值（板端） | 观测途径 | 规范（校验/上限） | 结论 | 证据 |
|---|---:|---:|---|---|---|---|
| `runtime.resources.active_tasks` | 8 | 8 | `/v1/runtime.resource_limits.active_tasks` | 1..=8 | PASS（默认值）；0 硬失败见 §1.6 | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json`（`resource_limits`）；`.sisyphus/evidence/npu-20261129-param-matrix/matrix2-results-qemu.json`（`active_zero`） |
| `runtime.resources.waiting_tasks` | 16 | 16；用例 0 → `admission.ordinary.available_waiting=0` | `.resource_limits` / `.admission.ordinary` | 0..=16；0 允许 | PASS | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json`；`.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（`waiting0`） |
| `runtime.resources.recovery_reserved_ms` | 5000 | 5000 | `.resource_limits` | >0 且 < run.max_duration_ms，差 ≤30000 | PASS（默认） | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json` |
| `runtime.resources.recovery_reserved_tools` | 2 | 2 | `.resource_limits` | >0 且 < run.max_tool_calls，差 ≤10 | PASS（默认） | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json` |
| `runtime.resources.max_item_bytes` | 262144 | 262144 | `.resource_limits` | 1..=262144 | PASS（默认） | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json` |
| `runtime.resources.max_retained_bytes` | 2097152 | 2097152 | `.resource_limits` | ≤2 MiB，且 ≥ max_item/run.max_tool_output/event_page_bytes | PASS（默认） | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json` |
| `runtime.resources.event_page_rows` | 64 | 64 | `.resource_limits` | 1..=64 | PASS（默认） | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json` |
| `runtime.resources.event_page_bytes` | 524288 | 524288 | `.resource_limits` | 1..=524288，且 ≤ max_retained | PASS（默认） | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json` |

#### 1.3.3 runtime.resources.run（7 键）

| 键 | 默认 | 生效值（板端） | 观测途径 | 规范（校验/上限） | 结论 | 证据 |
|---|---:|---:|---|---|---|---|
| `...run.max_provider_calls` | 2 | 2 | `.resource_limits.run` | >0；≤2 | PASS（默认） | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json` |
| `...run.max_tool_calls` | 12 | 12 | `.resource_limits.run` | >0；≤12；减 recovery ≤10 | PASS（默认） | 同上 |
| `...run.max_tool_output_bytes` | 262144 | 262144 | `.resource_limits.run` | >0；≤262144 | PASS（默认） | 同上 |
| `...run.max_concurrent_tools` | 4 | 4；嵌入式传给 Agent 时 `min(2)` | `.resource_limits.run` + `crates/claw-runtime/src/controller.rs:580-589` | >0；嵌入式 ≤2 | PASS（投影）；嵌入式 2 为源码静态，运行期未单独观测 | 同上 |
| `...run.max_reflection_rounds` | 8 | 8 | `.resource_limits.run` | 无校验（0 允许） | PASS（默认） | 同上 |
| `...run.max_compactions` | 8 | 8 | `.resource_limits.run` | 无校验（0 允许） | PASS（默认） | 同上 |
| `...run.max_duration_ms` | 35000 | 35000 | `.resource_limits.run` | >0；≤35000；减 recovery ≤30000 | PASS（默认） | 同上 |

#### 1.3.4 runtime.resources.storage（16 键）

说明：16 项板端 `resource_limits.storage` 全部与默认值一致，逐项列于下表；「规范」列引用 `specs/config-parameters.md` §5.1 的配额关系（任何 0、各库相加超 volume、WAL soft/hard 关系、backup_temp ≤ volume 等）。

| 键 | 默认/板端生效值 |  | 键 | 默认/板端生效值 |
|---|---:|---|---|---:|
| `...storage.volume_bytes` | 1073741824 |  | `...storage.memory_db_bytes` | 134217728 |
| `...storage.graph_db_bytes` | 134217728 |  | `...storage.wal_soft_bytes` | 33554432 |
| `...storage.wal_reserve_bytes` | 33554432 |  | `...storage.wal_per_database_soft_bytes` | 25165824 |
| `...storage.wal_per_database_hard_bytes` | 33554432 |  | `...storage.wal_transaction_growth_bytes` | 2097152 |
| `...storage.backup_temp_bytes` | 536870912 |  | `...storage.backup_read_bytes_per_second` | 4194304 |
| `...storage.backup_write_bytes_per_second` | 4194304 |  | `...storage.backup_deadline_ms` | 60000 |
| `...storage.backup_burst_bytes` | 262144 |  | `...storage.logs_bytes` | 67108864 |
| `...storage.reserve_bytes` | 134217728 |  | `...storage.max_dedup_entries` | 65536 |

结论：16 键均为 **PASS（默认值投影一致）**；越界拒绝行为未测。证据：`.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json`（`resource_limits.storage`）。

#### 1.3.5 runtime.resources.os_memory（3 键）

| 键 | 默认 | 生效值（板端） | 观测途径 | 规范 | 结论 | 证据 |
|---|---:|---:|---|---|---|---|
| `...os_memory.full_group_bytes` | 268435456 | 268435456 | `.resource_limits.os_memory` | >0；limited≤full；full+reserve 不溢出；**仅声明，不安装 cgroup** | PASS（投影） | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json` |
| `...os_memory.limited_group_bytes` | 134217728 | 134217728 | 同上 | 同上 | PASS（投影） | 同上 |
| `...os_memory.system_reserve_bytes` | 134217728 | 134217728 | 同上 | 同上 | PASS（投影） | 同上 |

### 1.4 memory / security / tools / workspace / extensions

规范：`deploy/radxa-zero3w/specs/config-parameters.md` §5.4-§5.9。默认值来自 `.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/config-default.toml:74-118`（板端 claw 用户空 HOME 的 `config show`）。本轮对行为验证很少，未测项一律保留。

| 分组 | 键 | 默认（板端 `config show`） | 生效/观测 | 结论 | 证据 |
|---|---|---|---|---|---|
| memory | `memory.backend` | `sqlite` | 运行存储为 sqlite（status Storage 有 memory.db）；缺 `[memory]` 段用例正常启动走默认 | PASS（默认/缺段）；非 sqlite 拒绝未测 | `.sisyphus/evidence/npu-20261129-param-matrix/matrix2-results-qemu.json`（`no_memory`）；`.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` §15 |
| memory | `memory.path` | `memory.db` | `status` Storage 路径 `memory.db`；与 workspace.memory_dir 一致性校验未触发 | PASS（默认） | `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` §15 |
| memory | `memory.max_entries` | 500（嵌入） | `/v1/runtime.configuration.memory.max_entries=500`；`config set` 把全局层写成 10000（D5） | PASS（投影）/ PARTIAL（写回） | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json`（`configuration.memory`）；`.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` §2 |
| memory | `memory.embedding_model` | null | 无读取点 | 未测（缺证） | `specs/config-parameters.md` §5.4 |
| security | `security.allowed_commands` | `ls,cat,grep,find` | 仅 `config show` 回显；shell 行为未测 | 未测（缺证） | `.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/config-default.toml:80-85` |
| security | `security.blocked_commands` | `rm -rf /,mkfs,dd` | 同上 | 未测（缺证） | `...config-default.toml:86-90` |
| security | `security.allowed_paths` | `[]`（不限制路径） | 同上 | 未测（缺证） | `...config-default.toml:91` |
| security | `security.blocked_paths` | `/etc,/sys,/proc` | 同上 | 未测（缺证） | `...config-default.toml:92-96` |
| security | `security.sandbox_enabled` | true | 无读取点（crates 下仅定义/测试） | 未测（缺证） | `specs/config-parameters.md` §5.5 |
| security | `security.policy_mode` | `whitelist_auto` | 仅回显；manual_confirm/read_only 行为未测 | 未测（缺证） | `...config-default.toml:98` |
| security | `security.allowed_domains` | `[]` | 同上 | 未测（缺证） | `...config-default.toml:99` |
| security | `security.allowed_methods` | `["GET"]` | 同上 | 未测（缺证） | `...config-default.toml:100` |
| tools | `tools.default_timeout_ms` | 15000（嵌入） | 仅回显 | 未测（缺证） | `...config-default.toml:103` |
| tools | `tools.max_output_bytes` | 1048576 | 仅回显 | 未测（缺证） | `...config-default.toml:104` |
| tools | `tools.max_concurrency` | 2（嵌入） | 仅回显；`controller.rs:580-589` 另 min(2) | 未测（缺证） | `...config-default.toml:105` |
| workspace | `workspace.root/managed_roots/memory_dir/logs_dir/temp_dir/log_retention_days/log_cleanup_interval_hours/log_queue_capacity`（8 键） | `.` / `["."]` / `memory` / `logs` / `tmp` / 30 / 24 / 512 | 仅 `config show`；运行证据间接显示 memory 目录为 `memory/`（probe 默认路径） | 未测（缺证；`memory_dir` 为间接旁证） | `.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/config-default.toml:110-118`；`.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` §22 |
| extensions | `extensions.skills[]`（3 键/元素） | `[]` | 未加载任何扩展技能 | 未测（缺证） | `...config-default.toml:107-108` |

### 1.5 配置校验实测（启动期 fail-closed 与 fail-open）

**判定方法（重要）**：socket 文件可能先于配置校验出现，仅凭文件存在会误判“已启动”；matrix3 改为 connect 成功才算 live。下表中 `matrix2` 的 `host_started=true` 是旧脚本的文件存在判据，**不能当作启动成功**；以 `gateway=false` + `host_log` 的 Error 行定性为启动期退出。

| 用例（qemu） | 配置值 | 结果（实测） | 错误文本/观测 | 结论 | 证据 |
|---|---|---|---|---|---|
| `bad_type` | `agent.max_tokens="many"` | host 退出；gateway 未启动 | `merged configuration is invalid: invalid type: string "many", expected u32 in `agent.max_tokens``（原文） | PASS（fail-closed） | `.sisyphus/evidence/npu-20261129-param-matrix/matrix2-results-qemu.json`（`bad_type.host_log`） |
| `waiting_negative` | `runtime.resources.waiting_tasks=-1` | host 退出；gateway 未启动 | `merged configuration is invalid: invalid value: integer `-1`, expected usize in `runtime.resources.waiting_tasks`` | PASS（fail-closed） | 同上（`waiting_negative.host_log`） |
| `conc_zero` | `agent.max_concurrent_runs=0` | host 退出；gateway 未启动 | `Configuration error: agent.max_concurrent_runs must be greater than zero` | PASS（fail-closed） | 同上（`conc_zero.host_log`） |
| `active_zero` | `runtime.resources.active_tasks=0` | host 退出；gateway 未启动 | `Configuration error: invalid task resource limits` | PASS（fail-closed） | 同上（`active_zero.host_log`） |
| `unknown_key`（重复 `[agent]` 表） | 文档中第二次 `[agent]` | host 退出 | `TOML parse error at line 144, column 1 ... invalid table header duplicate key `agent` in document root`；`host_rc=1` | PASS（fail-closed） | 同上（`unknown_key.host_log`/`host_rc`） |
| `unknown_key_inline` | `[agent]` 下加 `bogus_key = 1`（未知键名） | **正常启动**（connect 成功，startup 1.02 s） | 无错误；未知键被静默忽略 | PARTIAL（fail-open，D4） | `.sisyphus/evidence/npu-20261129-param-matrix/matrix3-results-qemu.json`（`unknown_key_inline`） |
| `window_lt_fixed` | `context_window=2048`、`max_tokens=1024` | **正常启动**（connect 成功）；`/v1/runtime` 200 | `model_context={context_window:2048,output_reserve:1024,input_budget_tokens:null}`；fixed=3008>2048；离线启动未执行 `ensure_model_input_capacity` | PARTIAL（fail-open，D3） | `.sisyphus/evidence/npu-20261129-param-matrix/matrix2-results-qemu.json`（`window_lt_fixed`）；`.sisyphus/evidence/npu-20261129-param-matrix/matrix3-results-qemu.json`（live=true） |
| `tokens_zero` | `max_tokens=0` | **正常启动**；`/v1/runtime` 200 | `output_reserve=0`、`input_budget_tokens=2112`；无下限校验 | PARTIAL（fail-open，D4） | 同上（`tokens_zero`） |
| `temp_range` | `temperature=2.5` | **正常启动**（connect 成功） | 无错误 | PARTIAL（fail-open，D4） | 同上（`temp_range`） |
| `no_memory` | 缺 `[memory]` 段 | **正常启动**；`/v1/runtime` 200 | 采用默认 500 条等 | PASS（默认回落） | `.sisyphus/evidence/npu-20261129-param-matrix/matrix2-results-qemu.json`（`no_memory`） |

> 口径缺陷：除 `unknown_key` 记录 `host_rc=1` 外，`matrix2` 其余硬失败用例因“socket 文件存在即判活”未采集到退出码；因此**不要把“rc=1”写成所有用例的实测值**。板端复测见 §6。

### 1.6 关键配置结论

1. 合并与钳制链路可复现：`context_window=8192 → 4096`、`max_tokens=4096/5000 → 2048`，且 `/v1/runtime.configuration` 保留“配置值”、`.model_context` 给出“生效值”，两列可对读（§1.1/§1.2）。
2. 预算公式实测：`input_budget = context_window - output_reserve - headroom(256) - tool_schema_tokens`。qemu 工具目录 `tool_schema_tokens=1728`：默认 4096-2048-256-1728=64；板端工具目录 `1947`：4096-2048-256-1947=**-155**（`input_budget_tokens=null`）。同一份配置因环境工具目录不同得到不同预算，**跨环境不能直接比预算数值**（§5 D11）。
3. `max_tokens=512` 时 qemu `input_budget=1600`（4096-512-256-1728），不是矩阵脚本期望列的 1381（按 1947 工具 schema 算）；期望列按板端目录写死，qemu 实际以 1728 为准，结论（输出预留 512）不变。

---

## 2. CLI 子命令与关键旗标

规范：`deploy/radxa-zero3w/specs/cli-parameters.md` §1-§2；二进制 `claw 0.1.0`（aarch64，GLIBC_2.30，stripped）。证据为 qemu 下的 `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log`（22 段）。

### 2.1 顶层与子命令

| 子命令/旗标 | 规范（调用形状/退出码） | 本轮实测（qemu） | 结论 | 证据 |
|---|---|---|---|---|
| `claw serve` | `--socket <SOCKET> --principal <PRINCIPAL>` 必填；`--model-socket`、`--microduck-socket`、`--microduck-agent-socket`、`--allow-motion` 可选；缺参退 64 | 板端以 `--socket/--principal/--microduck-socket` 启动，`GET /v1/runtime=200`；`--help` 可见全部旗标 | PASS（基础启动）；后两个 Microduck 旗标未单独执行 | `.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/sub-help.txt`（serve）；`.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json` |
| `claw status` | 无参；只打印 CLI 侧状态（不连宿主） | `Status: Unavailable`、`Model/Provider: claude-3-5-sonnet-20241022`、`Storage` JSON；rc=0 | PARTIAL（展示只读全局层，D5） | `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` §15 |
| `claw config show` | 无参；打印合并后（含默认层）TOML | 142 行；`active_tasks=8`、`waiting_tasks=16`、`max_tokens=2048`、`context_window=0`、`max_concurrent_runs=1` | PASS | `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` §1 |
| `claw config set <key> <value>` | 仅 `agent.*`、`memory.*`、`security.sandbox_enabled`；未知键 rc=1；值类型错误 rc=1 | `agent.max_tokens 512` → `Saved agent.max_tokens = 512`；`agent.nope` → `unknown config key ...` rc=1；`notanumber` → `invalid agent.max_tokens ... invalid digit found in string` rc=1 | PASS（错误路径）/ PARTIAL（首次写回 PC 默认，D5） | `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` §2-§4 |
| `claw tool list` / `info` / `test` | `list` 无参；`info <name>`；`test <name> [--args JSON]` | `tool list`：4 个工具 `file/glob/grep/skill_run`；`tool info microduck_health` → `Tool 'microduck_health' not found`（qemu 无 robotd 注册） | PASS（list）/ 未测（info 在板端 robotd 注册时的结果） | `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` §12-§13 |
| `claw skill preview` | `--socket <SOCKET> --principal <PRINCIPAL> <NAME>`；`--args`、`--agent-id` | `--help` 输出正常；空参数时 clap 报缺参（但 rc 被 `head` 管道掩盖为 0，**不是真实退出码**） | PARTIAL（形状 PASS；rc 未测） | `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` §18-§19 |
| `claw skill run` | `<NAME>`；`--args`、`--thread-id`、`--request-id`、`--microduck-socket`、`--microduck-agent-socket`、`--allow-motion` | `--help` 输出全部旗标；实际执行未测 | 未测（缺证） | `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` §18 |
| `claw memory store/list/search/clear` | `store -c <content> -t <tags>`；`search --query <QUERY>`；`list`；`clear` | `store` 返回 ID、`list` 显示 1 条；`memory search hello` 报 `unexpected argument 'hello' found`（位置参数错误，应 `--query`） | PARTIAL（store/list PASS；search 调用形状错误） | `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` §14 |
| `claw restart-state` | `[--data-dir]`；JSON | scratch 返回 `{"initialized":false,"last_15_minutes":0,...,"permit_pending":false}` rc=0 | PASS | `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` §16 |
| `claw restart-permit` | `[--data-dir]`；首次部署拒绝 | 返回 `首次部署尚未登记...` | PASS（拒绝路径） | 同上 §17 |
| `claw deploy verify` | `--bundle-dir <BUNDLE_DIR>`；缺参/位置参数退 64 | `deploy verify --help` 正常；`deploy verify .` → `unexpected argument '.' found` rc=64 | PASS | 同上 §10-§11 |
| `claw probe` | `--json`、`--only storage_ledger\|wal_db_sizes`、`--data-root`；0/1/2 最坏级别，用法错误 64 | 空数据根：两探测点 `unavailable`，rc=2；v3 fixture：旧版 `storage_ledger` `threshold` 且文本 `LEDGER_VERSION 3（运行时要求 version=2）`（D1，2026-11-30 已修）；默认数据根：旧版 ledger threshold + wal unavailable，但 rc 被 `head` 管道掩盖为 0 | PARTIAL（历史 D1；2026-11-30 复测 v3 PASS，见 §6.9/§18） | `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` §6-§9/§22 |
| `claw storage-migrate` | `--source-config <FILE> --destination <DIR>` | 坏 source → `读取配置文件 /nonexistent.toml 失败...`；rc 被 `head` 掩盖为 0（未测真实退码） | 未测（缺证） | 同上 §21 |
| `claw debug` | `--socket <SOCKET> --principal <PRINCIPAL> --run-id <ID>` | 无宿主 → `Error: No such file or directory (os error 2)`；rc 被 `head` 掩盖为 0 | 未测（缺证） | 同上 §20 |

### 2.2 退出码总表（规范 vs 本轮）

| 退出码 | 规范含义 | 本轮实测 | 结论 |
|---|---|---|---|
| 0 | 正常完成/help/version/探测全通过 | `config show`、`config set`、`tool list`、`memory store/list`、`status` 均 rc=0 | PASS |
| 1 | 运行期错误（配置、IO、权限、重启预算、迁移、JSON） | `config set` 未知键/坏值 rc=1；`unknown_key` 校验用例 host_rc=1 | PASS（有限样例） |
| 2 | `claw probe` 至少一个探测点 `unavailable` | 空数据根 rc=2 | PASS |
| 64 | clap 用法错误/未知子命令/缺必填 | `deploy verify .` rc=64 | PASS |
| 124 | 仅 shell `timeout` 验证常驻进程的返回值，不是程序退出码 | 本轮未用 | 未测（缺证） |

> 口径提醒：cli-matrix 多个段把命令输出接 `head`，`$?` 取到的是 `head` 的退出码（0），不是 claw 的。§19-§22 的 rc=0 均无效；真实退出码需按 §6 的无管道命令复测。

---

## 3. HTTP 端点、状态码与错误码

规范：`deploy/radxa-zero3w/specs/http-api.md` §2-§5；实现：`services/gateway-rust/src/unix.rs`（路由 `:159-187`、错误码映射 `:139-157`、响应/Retry-After `:94-108`）。板端证据：`baseline-20261129/http-codes.txt`；qemu 证据：`matrix-results-qemu.json` 各用例 `http` 字段。

### 3.1 端点矩阵

| 端点（方法） | 鉴权 | 规范状态 | 本轮实测（板卡 / qemu） | 结论 | 证据 |
|---|---|---|---|---|---|
| `GET /v1/runtime` | Bearer | 200；未授权 401 | 板卡 200；qemu 全部 10 用例 200；no_auth 401；bad_token 401 | PASS | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json`；`.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（`default.http`）；`.sisyphus/evidence/npu-20261129-param-matrix/baseline-20261129/http-codes.txt` |
| `POST /v1/runs` | Bearer | 200 受理；400 body 错；429 busy；503 offline | 板卡 health：submit 200 → `completed_pending_ack`；qemu：200（health 进入后 failed provider，无 robotd）；非 health 503 `unavailable`；坏 body 400 `invalid operation body`；并发 1×200 + 2×429 `busy` | PASS（状态码）；业务结果受环境限制 | `.sisyphus/evidence/npu-20261129-param-matrix/probe-health-1.json`；`.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（`runs`、`http.bad_body_detail`、`concurrency`）；`.sisyphus/evidence/npu-20261129-param-matrix/matrix2-results-qemu.json`（`tokens_zero.http.non_health`） |
| `GET /v1/runs/{run_id}` | Bearer | 200 快照；404 未知 | qemu：health run state 200；缺 run 404 | PASS | `.sisyphus/evidence/npu-20261129-param-matrix/probe-health-1.json`（`state_status=200`）；`.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（`http.missing_run=404`） |
| `GET /v1/runs/{run_id}/events` | Bearer | 200 事件流 | 未调用 | 未测（缺证） | `specs/http-api.md` §4.4 |
| `GET /v1/runs/{run_id}/diagnostics` | Bearer | 200 诊断；404 未知 | qemu：200，含 `agent_context_budget`（context 4096、output 2048、headroom 256、tool_schema 34、outcome fits、request_upper_bound 2370）；缺 run 404 | PASS | `.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（`runs.diagnostics_status`/`diagnostics_body`） |
| `POST /v1/runs/{run_id}/confirm` | Bearer | 200/409 确认语义 | 仅缺 run 404；合法确认未测 | 未测（缺证） | 同上（`http.confirm_missing=404`） |
| `POST /v1/runs/{run_id}/cancel` | Bearer | 200/409 | 仅缺 run 404；合法取消未测 | 未测（缺证） | 同上（`http.cancel_missing=404`） |
| `POST /v1/runs/{run_id}/ack` | Bearer | 200；404 未知 | 板卡 1 次 ack 200；qemu 缺 run 404 | PASS（板卡单次）；30 次 ack 循环 BLOCKED | `.sisyphus/evidence/npu-20261129-param-matrix/probe-health-1.json`；`.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（`http.ack_missing=404`） |
| `POST /v1/skills/preview` | Bearer | 200 SkillPlanPreview；400 body 错；502 工具错 | 错误字段 `name` → 400 `invalid request body`；正确字段 `skill` → 502 `{"code":"tool","message":"Tool error: unknown skill 'microduck_health'"}`（qemu 无 robotd）；200 路径未达 | PARTIAL（形状已证；200 路径 BLOCKED） | `.sisyphus/evidence/npu-20261129-param-matrix/retry-after-and-preview-qemu.md` §2；`.sisyphus/evidence/npu-20261129-param-matrix/matrix2-results-qemu.json`（`preview_microduck_health`） |
| `/healthz` | 无（但鉴权先于路由） | 规范：不存在（404） | 板卡：无 token 401、有 token 404；qemu：404 | PARTIAL（监控契约风险，D7；不是 200 健康端点） | `.sisyphus/evidence/npu-20261129-param-matrix/baseline-20261129/http-codes.txt`；`.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（`http.healthz=404`） |
| 未知路由 | Bearer | 404 `not_found` | `GET /v1/nope` → 404；`OPTIONS` 路由 → 404 | PASS | 同上（`http.unknown_route=404`、`matrix2.http.options_route=404`） |

### 3.2 错误码 → HTTP 映射（实现表）

| `code` | HTTP | 本轮观测 | 证据 |
|---|---|---|---|
| `invalid_request` | 400 | `invalid operation body`（POST /v1/runs 坏 JSON）；`invalid request body`（preview 错字段） | `.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`；`.sisyphus/evidence/npu-20261129-param-matrix/retry-after-and-preview-qemu.md` |
| `unauthorized` | 401 | 无 token/坏 token | `.sisyphus/evidence/npu-20261129-param-matrix/baseline-20261129/http-codes.txt` |
| `forbidden`/`permission_denied` | 403 | 未测 | `specs/http-api.md` §3 |
| `not_found` | 404 | 缺 run/未知路由/healthz | qemu `http` 字段 |
| `conflict`/`idempotency_conflict`/`confirmation_required`/`recovery_required`/`governance_stale` | 409 | 未测 | `specs/http-api.md` §3 |
| `busy`/`rate_limit`/`resource_limit` | 429 | 并发第 2/3 个提交：`runtime is busy (runtime_tasks: 1/1)`、`retryable:true` | `.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（`concurrency`）；`.sisyphus/evidence/npu-20261129-param-matrix/retry-after-and-preview-qemu.md` §1 |
| `unavailable` | 503 | 诊断/离线模式非 health 消息：`离线模式接受 microduck health 或显式技能；在线模型须先验证服务组限制` | `.sisyphus/evidence/npu-20261129-param-matrix/matrix2-results-qemu.json`（`tokens_zero.http.non_health`） |
| `timeout` | 504 | 未测 | `specs/http-api.md` §3 |
| 其他 | 502 | preview 正确 body 的 `tool` 错误 502 | `.sisyphus/evidence/npu-20261129-param-matrix/retry-after-and-preview-qemu.md` §2 |

### 3.3 429 与 Retry-After（已澄清）

| 项 | 观测 | 结论 | 证据 |
|---|---|---|---|
| 并发准入 | 1×200 + 2×429；429 body `code=busy`、`runtime_tasks: 1/1`、`retryable=true` | PASS（qemu 本机容器/网关；板端同一语义见 §15.2 历史数据，新构建未重测） | `.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（`concurrency`）；`.sisyphus/evidence/npu-20261129-param-matrix/retry-after-and-preview-qemu.md` §1 |
| `Retry-After` 响应头 | 用 `http.client` 读原始 header：第 2/3 个 429 均含 `retry-after: 1` | **PASS（qemu）**；此前 `matrix-results-qemu.json` 的 `retry_after:null` 是 `dict(r.headers).get('Retry-After')` 大小写敏感造成的测量假象，不是网关缺陷 | `.sisyphus/evidence/npu-20261129-param-matrix/retry-after-and-preview-qemu.md` §1；`.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（`concurrency[*].retry_after`） |
| 板端复测 | 未执行（板卡离线） | BLOCKED | 见 §6 `retry_after_header` |

### 3.4 资源状态与 profile 投影

| 字段 | 板端值 | qemu 值 | 结论 | 证据 |
|---|---|---|---|---|
| `resource_status.profile` | `diagnostic` | `diagnostic`（`profile_full` 用例网关侧 full → `peer_profile_matches=false`） | PASS（投影）；profile 不一致不拒启 → 风险 | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json`（`resource_status`）；`.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（`profile_full`） |
| `resource_status.online_allowed` | false | false | PASS（诊断模式只读） | 同上 |
| `resource_status.message` | `诊断模式只允许只读健康查询；服务组限制尚未验证` | 同 | PASS | 同上 |
| `resource_usage` | active 0 / available_active 1 / available_waiting 0（诊断闸门 1/0） | 同 | PASS（与 `admission.ordinary` 的 1/16 投影分列，说明“投影≠实际”） | 同上 |
| `maintenance.last_media` | `{busy:false,database_scan_deferred:false,orphan_scan_deferred:false,removed_file_bytes:0,removed_objects:0,removed_orphan_files:0}`；`last_report_at=2026-11-29T04:53:18.642474705+00:00`；`attempts=7, completed=7, failures=0` | 未采集 | PASS（板端维护投影） | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json`（`maintenance`） |
| `snapshot_fingerprint` | `sha256:224214d8ee27b9e0…`（截断） | 未记录 | PASS（存在） | 同上 |

---

## 4. Microduck / robotd 契约常量

规范：`deploy/radxa-zero3w/specs/microduck-protocol.md`（常量 §5、错误码 §2、50 Hz §7）；源码：`crates/claw-api/src/microduck.rs`。

| 常量/参数 | 值 | 生效方式 | 本轮实测 | 结论 | 证据 |
|---|---|---|---|---|---|
| `reference_commit` | `d13be2c1a2f4b1e0b0e499b08b92f870518b1384` | 仅“参考源”标识，非设备握手 | 板端 `/v1/runtime.microduck.reference_commit` 一致 | PASS（投影） | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json`（`microduck`） |
| `reference_api_version` | 47 | 静态常量；不协商 | 板端投影 47 | PASS（投影） | 同上 |
| `health.tool` | `microduck_health` | 唯一可执行 Microduck 工具 | `tool info microduck_health` 在 qemu 无 robotd 时不存在；板端 health run 200 | PASS（板端 health）；tool info 未测 | `.sisyphus/evidence/npu-20261129-param-matrix/probe-health-1.json`；`.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` §13 |
| `health.method` | `robot.health` | 操作员 socket | 板端 health run 完成（FakeIo） | PASS（FakeIo） | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json`（`microduck.health`）；`.sisyphus/evidence/npu-20261129-param-matrix/probe-health-1.json` |
| `health.capability` | `device-read` | policy 仅读 | 未单独触发拒绝 | 未测（缺证） | `crates/claw-api/src/microduck.rs:10` |
| `health.timeout_ms` | 2000 | 单次连接+请求+响应 | 板端 health 1.942 s（在 2 s 内） | PASS（单次） | `.sisyphus/evidence/npu-20261129-param-matrix/probe-health-1.json` |
| `health.max_response_frame_bytes` | 16384（16 KiB，含换行） | 响应帧上限 | 板端投影 16384 | PASS（投影） | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json` |
| `health.arguments` | `empty object only` | 只接受空对象 | 未测（未构造非法参数） | 未测（缺证） | `crates/claw-api/src/microduck.rs:146` |
| `motion_available` | false（本部署） | 未配置 `--microduck-agent-socket/--allow-motion` | 板端投影 false、`motion=null` | PASS（投影） | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json` |
| `MOTION_TIMEOUT_MS` | 2000 | agent socket 单次调用 | 未启用运动 | 未测（缺证） | `crates/claw-api/src/microduck.rs:23` |
| `MOTION_DEADLINE_HORIZON_MS` | 250 | move deadline 上限（`MAX_AGE_MS=250`） | 未启用运动 | 未测（缺证） | `crates/claw-api/src/microduck.rs:30` |
| `MOTION_MAX_VELOCITY` | 0.25 | 本地+守护进程双重限速 | 未启用运动 | 未测（缺证） | `crates/claw-api/src/microduck.rs:36` |
| agent 方法序列 | `agent.observe` → `agent.acquire` → `agent.move` → `agent.stop`；反馈 `agent.applied` | 仅 `--microduck-agent-socket` 时装配 | 未启用运动 | BLOCKED（需真实 robotd agent socket） | `crates/claw-api/src/microduck.rs:42-55,167-188`；`specs/microduck-protocol.md` §3 |
| stop 责任 | `robotd is responsible for stopping; robot.stop clears velocity intent only and does not prove physical stopping` | 静态声明 | 板端投影一致 | PASS（投影） | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-full-777c4bf.json`（`microduck.stop`） |
| 物理限制 | `physical_motion_limits=null`；`evidence.physical="not validated on physical hardware"` | 尚未标定 | 板端一致 | PASS（如实声明）；物理验证 BLOCKED | 同上 |

> 历史数据：TEST-REPORT §15.3 的 Microduck agent 47.6/49.0 Hz 属于 2026-11-26 旧构建 + 旧 harness 修复后的实测，**不是**本轮 777c4bf 新构建结果；本轮未重测，见 §6。

---

## 5. 已知缺陷 / 风险

| 编号 | 现象 | 规范/期望 | 本轮证据 | 结论/影响 | 复测命令（板端或本机） |
|---|---|---|---|---|---|
| D1 | `claw probe storage_ledger` 对健康运行时写出的 v3 台账判 `threshold`：`LEDGER_VERSION 3（运行时要求 version=2）`；板端 v3/v4/v5 数据根均复现（v4 根目录曾因 D8 布局先报 unavailable）。**2026-11-30 已修复**：探针现接受 version 2/3，板端 canonical 矩阵 `probe_storage_ledger=PASS`（`TEST-REPORT.md` §18） | probe 应匹配运行时实际写出的 ledger 版本 | 历史失败证据同上；修复后证据 `.sisyphus/evidence/npu-20261130-optimize/matrix-opt31b.json`、`board-probe-neg.txt`（2026-11-30 01:57 原始输出） | **已修复（2026-11-30）**：v3 实根 pass、v2 合成 pass、v1/v4 threshold；根因（probe 只接受 2）已改 | `sudo /opt/fsq-claw/bin/claw probe --json --only storage_ledger --data-root /var/lib/claw-agent-v5/runtime` 期望 rc=0 |
| D2 | `max_tokens`/`context_window` 静默钳制：4096/5000→2048、8192→4096，无 warning；`/v1/runtime` 只能对读两列发现 | 超上限应告警或拒绝 | `.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（`tokens4096`、`tokens5000`、`window8192`）；`.sisyphus/evidence/npu-20261129-param-matrix/board-matrix-v4.json`（`clamp_visible` PASS：配置 2048/0 → 生效 4096/2048）；`crates/claw-runtime/src/agent/mod.rs:458-516` | PARTIAL：行为可观测但无提示，用户可能误以为配置已生效（板端仅证默认值钳制可见） | `claw serve` 后 `curl /v1/runtime \| jq '.configuration.agent, .model_context'` |
| D3 | `context_window=1024 + max_tokens=2048` 启动 fail-open：`input_budget_tokens=null` 仍正常启动；离线/无模型 socket 时启动期不执行 `ensure_model_input_capacity` | 无输入预算应拒绝启动或降级告警 | `.sisyphus/evidence/npu-20261129-param-matrix/matrix2-results-qemu.json`（`window_lt_fixed`）；`.sisyphus/evidence/npu-20261129-param-matrix/matrix3-results-qemu.json`；`src/host.rs:306-325` | PARTIAL：只有在线模型路径才预检；板端默认配置 `input_budget_tokens=null`（4096-2048-256-1947=-155），health 因 0 次 provider 调用仍成功 | 板端以临时 cwd 写 `[agent] context_window=1024 max_tokens=2048` 启动，检查 `/v1/runtime.model_context.input_budget_tokens` 是否为 null |
| D4 | 配置校验 fail-open：未知键 `bogus_key=1` 静默忽略；`temperature=2.5` 正常启动；`max_tokens=0` 无下限（output_reserve=0）；缺 `[memory]` 段走默认 | 未知键/越界值应报错 | `.sisyphus/evidence/npu-20261129-param-matrix/matrix3-results-qemu.json`（`unknown_key_inline`）；`.sisyphus/evidence/npu-20261129-param-matrix/matrix2-results-qemu.json`（`temp_range`、`tokens_zero`、`no_memory`）；`crates/claw-config/src/config.rs:944-994` | PARTIAL：键名拼写错误=静默走默认值，属配置漂移风险（板端未重跑） | `printf '[agent]\nbogus_key = 1\n' > /tmp/pm/config.toml && cd /tmp/pm && /tmp/claw-777c4bf/bin/claw serve --socket /tmp/pm/rt.sock --principal operator; echo rc=$?` |
| D5 | `claw config set` 首次在空 HOME 落盘 **PC 默认**（141 行）：model `claude-3-5-sonnet-20241022`、temperature 0.7、request_timeout 120、max_retries 3、max_concurrent_runs 4、memory.max_entries 10000；`claw status` 只读该全局层并显示 `Model/Provider: claude-3-5-sonnet-20241022`，与设备默认 `llama3.2:latest` 不一致 | 写回应以嵌入默认为基线、只写被改键；status 应反映宿主实际配置 | `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` §2/§5/§15；`.sisyphus/evidence/npu-20261129-param-matrix/newbin-verify/config-default.toml:51`；`src/commands.rs:187-193,238`；`.tmp/param-build-777c4bf/work/home/.config/claw/config.toml`（141 行） | PARTIAL：一次 `config set` 即整体覆盖嵌入默认（模型/超时/并发/记忆条数），板端若使用将改变运行行为；属高风险写回缺陷（板端未执行 config set，未复测） | `HOME=/tmp/empty /tmp/claw-777c4bf/bin/claw status`（应无 Model 行）；`HOME=/tmp/empty ... claw config set agent.max_tokens 512 && sed -n '1,80p' /tmp/empty/.config/claw/config.toml` |
| D6 | `/healthz` 在诊断 profile 为 404（无 token 时 401，鉴权先于路由） | 监控若按 `/healthz` 就绪探针会永远失败 | `.sisyphus/evidence/npu-20261129-param-matrix/baseline-20261129/http-codes.txt`；`services/gateway-rust/src/unix.rs:159-187` | PARTIAL：不是健康端点；建议改用 `/v1/runtime`（Bearer）；本轮板端 8 项未含 `/healthz` | `curl -s -o /dev/null -w '%{http_code}\n' -H "Authorization: Bearer $FSQ_GATEWAY_TOKEN" http://127.0.0.1:8080/healthz` |
| D7 | `POST /v1/skills/preview` 的 200 路径未证实：字段名是 `skill`（不是 `name`）；qemu 正确 body 得 502 `Tool error: unknown skill 'microduck_health'` | 200 返回 SkillPlanPreview（snapshot/plan fingerprints、invocations） | `.sisyphus/evidence/npu-20261129-param-matrix/retry-after-and-preview-qemu.md` §2；`.sisyphus/evidence/npu-20261129-param-matrix/matrix2-results-qemu.json`（`preview_microduck_health`） | PARTIAL：形状已证；本轮板端 8 项未覆盖 200 路径，未做 | 板端：`curl -s -X POST -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' -d '{"agent_id":"default-agent","invocations":[{"skill":"microduck_health","arguments":{}}]}' http://127.0.0.1:8080/v1/skills/preview` |
| D8 | **probe 数据根布局冲突（新）**：新构建以 cwd 为根时 `memory.db` 在根目录，`.claw-storage-ledger.json` 与 `graph-checkpoints.db` 在 `memory/` 子目录；probe 期望三者同根，单一 `--data-root` 无法全部覆盖 | probe 应能分别指定 ledger/WAL/DB 路径，或运行时把三者放同根 | `.sisyphus/evidence/npu-20261129-param-matrix/board-matrix-v4.json`（`probes`：v4 根缺 ledger、缺 `graph-checkpoints.db`）；`.sisyphus/evidence/npu-20261129-param-matrix/board-retest-summary.md`（布局发现）；`.sisyphus/evidence/npu-20261129-param-matrix/baseline2-20261129/storage.txt`（v3 布局：ledger+graph 均在 root） | **开放（口径缺陷）**：全新 cwd 根上必然至少一个 probe 报 unavailable；v3 旧根与 v5 部署（显式同根）可通过 | `sudo -u claw sh -c 'find /var/lib/claw-agent-v4 -maxdepth 2 \( -name "*.db" -o -name ".claw-storage-ledger.json" \) -type f -printf "%p %s\n"'`，再对根与 `memory/` 分别跑 `claw probe --json --data-root` |
| D9 | **/tmp 部署不持久**：新构建曾部署在 `/tmp/claw-777c4bf`，板卡 2026-11-29T11:30Z 重启后 `/tmp` 被清空、systemd 起回 `/opt/fsq-claw` 旧构建 | 持久化部署应把产物放 `/opt` + systemd drop-in，并决定数据目录迁移 | `.sisyphus/evidence/npu-20261129-param-matrix/deploy-evidence.tgz`（`migration.json`、`unit-claw-host.txt`、`unit-claw-gateway.txt`）；`.sisyphus/evidence/npu-20261129-param-matrix/deploy-evidence-post-reboot.tgz`（`restart-state.json`、`host-exec.txt`） | **已解决（canonical 全量部署）**：777c4bf/38ceb4c 产物最终全量安装到官方路径 `/opt/fsq-claw`（版本化 `/opt/fsq-claw-777c4bf` 已删除），systemd drop-in 指向新二进制，数据根 `/var/lib/claw-agent-v5`；重启/冷启动均自启新构建（attempts 1→2） | `ls -l /opt/fsq-claw-777c4bf/bin`；`systemctl cat claw-host claw-gateway`（确认 drop-in）；`systemctl restart claw-host && systemctl is-active claw-host claw-gateway` |
| D10 | CLI rc 证据污染：多个段 `... \| head` 使 `$?` 为 `head` 的退出码（0）；启动校验除 `unknown_key` 外未采集 rc | 每条命令应独立取 `$?` | `.sisyphus/evidence/npu-20261129-param-matrix/cli-matrix-qemu.log` §19-§22；`.tmp/param-build-777c4bf/cli-matrix.sh` | PARTIAL：不能据此判断真实退出码；已在本文件标注为未测 | 复跑时去掉所有 `\| head`，逐条 `cmd; echo rc=$?` |
| D11 | `tool_schema_tokens` 随环境不同：板端 1947、qemu 1728、run 诊断 34（不同投影/窗口） | 预算公式必须用同一工具目录的投影值 | `.sisyphus/evidence/npu-20261129-param-matrix/runtime-v4-board.json`（`model_context.tool_schema_tokens=1947`）；`.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（`default` 1728）；`runs.diagnostics_body.agent_context_budget`（34） | PARTIAL：跨环境直接比较 `input_budget` 会误判；报告必须标明环境与工具目录 | 同一环境同时读 `/v1/runtime.model_context.tool_schema_tokens` 与 run diagnostics 的 `agent_context_budget.tool_schema_tokens` |
| D12 | profile 不一致不拒启：网关 `FSQ_RESOURCE_PROFILE=full`、宿主 diagnostic → `/v1/runtime` 200 且 `peer_profile_matches=false` | 服务组 profile 不一致应拒绝启动或降级告警 | `.sisyphus/evidence/npu-20261129-param-matrix/matrix-results-qemu.json`（`profile_full`）；`crates/claw-api/src/host.rs:63-76` | PARTIAL：可观测但不阻断；诊断模式下仍只读（板端未重跑 profile 组合） | 板端分别以 diagnostic/full 启动宿主与网关，读 `/v1/runtime.resource_status.peer_profile_matches` |
| D13 | 板卡自 2026-11-29T04:57Z 起 ping/22/mDNS 全不可达 | 需持续在线才能做板端复测 | §6；`.sisyphus/evidence/npu-20261129-param-matrix/board-retest-summary.md` | **已解除**：2026-11-29T11:30Z 板卡恢复，实机复测结果见 §6；旧「BLOCKED」条目不删除以免丢失时间线 | `ping 192.168.137.181; ssh radxa@192.168.137.181 'uptime'` |
| D14 | **CLI cwd 副作用（新）**：`tool list` / `memory list` 以 cwd 为数据根实例化 runtime，在 `/home/radxa/memory` 下创建 `backups/` 等目录 | CLI 只读子命令不应产生数据目录副作用；应固定 cwd 或要求显式 `--data-dir` | `.sisyphus/evidence/npu-20261129-param-matrix/deploy-evidence-post-reboot.tgz`（`cli.txt`/`cli2.txt`；`.tmp/board-deploy-facts-20261129.txt` §7） | **开放（PARTIAL）**：生产若在任意 cwd 运行只读命令会污染目录；使用 `/opt` 二进制 + 固定 cwd 可规避 | `cd /tmp && /opt/fsq-claw-777c4bf/bin/claw tool list; find /tmp/memory -maxdepth 2 -type d 2>/dev/null` |
| D15 | **部署包不可在板端直接执行（新）**：`xtask bundle` 把交叉 sysroot 的 glibc 2.31 家族（`libc.so.6`/`libm.so.6`/`libpthread.so.0`/`libdl.so.2`）打进 `lib/claw`；`bin/claw` 的 `RUNPATH=$ORIGIN/../lib/claw` 优先加载 2.31 库，板端 glibc 2.36 + 系统 ld.so 下 `bin/claw --version` 触发 `Inconsistency detected by ld.so: dl-call-libc-early-init.c: 37: _dl_call_libc_early_init: Assertion 'sym != NULL' failed!` | 包内只应带 `libsqlite3.so.0`、`libgcc_s.so.1` 等非 glibc 库；glibc 使用系统版本 | `.sisyphus/evidence/npu-20261129-param-matrix/deploy-canonical-facts.md` §3；`.tmp/deploy-bundle-38ceb4c/bundle`（官方包，含 glibc 2.31 家族）；`.sisyphus/evidence/npu-20261129-param-matrix/canonical-evidence.tgz`（`canonical-state.txt` 安装清单） | **已修复（2026-11-30，§18）**：`HOST_PROVIDED_SONAMES` 不再收集/打包 glibc；板端直接执行 `bin/claw --version` 成功，`deploy verify` PASS | `readelf -d /opt/fsq-claw/bin/claw \| grep RUNPATH`；`/opt/fsq-claw/bin/claw --version`（安装根不应含 glibc 家族库） |
| D16 | **deploy verify 只适用于“包”，不适用于“安装根”（新）**：交叉环境（qemu-aarch64 + sysroot）官方校验 `deploy-verify: PASS /b`、rc=0；但 `claw deploy verify --bundle-dir /opt/fsq-claw` 报 `FAIL NEEDED 共享库无法解析: libc.so.6`，拒绝打包（fail-closed）；官方便携包假定目录内有全部 NEEDED 库，与板端原生安装布局互斥 | 板端验收应使用运行态健康检查或安装清单自校验，而不是 `deploy verify` 的包语义 | `.sisyphus/evidence/npu-20261129-param-matrix/canonical-evidence.tgz`（`canonical-state.txt` verify 失败原文）；`.sisyphus/evidence/npu-20261129-param-matrix/deploy-canonical-facts.md` §3 | **已修复（2026-11-30，§18）**：`deploy verify` 对安装根按宿主 glibc 解析；`/opt/fsq-claw` PASS rc=0，不再要求安装根携带 glibc | `sudo -u claw /opt/fsq-claw/bin/claw deploy verify --bundle-dir /opt/fsq-claw; echo rc=$?` |

---

## 6. 板端实机复测（持久化部署与 canonical 全量部署，2026-11-29）

**canonical 状态（2026-11-29T15:01Z 冷启动后）**：官方路径 `/opt/fsq-claw/{bin,lib/claw}` 已全量覆盖为 38ceb4c 构建（sha256 与构建产物一致），版本化 `/opt/fsq-claw-777c4bf` 已删除；默认路径为 `/opt/fsq-claw/bin/claw` + 数据根 `/var/lib/claw-agent-v5/runtime`（canonical 复测数据见 §6.7）。

**部署状态**：构建树 777c4bf 产物已持久化安装到 `/opt/fsq-claw-777c4bf/{bin,lib/claw}`（root:root；三件套 sha256 与构建一致），数据根为 `/var/lib/claw-agent-v5`（由旧 `/var/lib/claw-agent` 经 `claw storage-migrate` 迁移，`migration.json`：`recovery_required=0`、`graph_version=2`、`checkpoint_version=5`、`ledger_version=3`）。systemd 仅加 drop-in：`claw-host.service.d/40-build-777c4bf.conf`（WorkingDirectory=`/var/lib/claw-agent-v5`、ExecStartPre 条件 `restart-permit --data-dir /var/lib/claw-agent-v5/runtime`、ExecStart 新 host）与 `claw-gateway.service.d/10-build-777c4bf.conf`（新 gateway）；`daemon-reload` + `systemd-analyze verify` 通过。备份：`/root/backups/claw-agent-20261129T122221Z.tgz`（4.88 MB）、`/root/backups/systemd-claw-20261129T122221Z.tgz`；回滚 = 删两个 drop-in → daemon-reload → 启动旧 unit（旧 `/opt/fsq-claw` + `/var/lib/claw-agent` 未动）。证据：`.sisyphus/evidence/npu-20261129-param-matrix/deploy-evidence.tgz`、`deploy-evidence-post-reboot.tgz`、`deployed-matrix.json`、`deployed-matrix.log`。

### 6.1 8 项判定结果（`board_matrix.py --seq-runs 20`，部署后）

| 判定 | 结果 | 实测 | 证据 |
|---|---|---|---|
| `runtime_contract` | **PASS** | `/v1/runtime` 200（3211 B）；`admission.ordinary=1/16`、`diagnostic=1/0`、`stop=1/0`；`snapshot_fingerprint=sha256:547020990e80f12ec072fbce81653817b742e8dcc090141d0ca99cbb8af2d8ff` | `deploy-evidence-post-reboot.tgz`（`deployed-matrix.json`） |
| `clamp_visible` | **PASS** | 配置 `max_tokens=2048`、`context_window=0` → 生效 `context_window=4096`、`output_reserve=2048`、`headroom=256`、`tool_schema_tokens=1947`、`input_budget_tokens=null` | 同上 |
| `health_ack_loop` | **PASS** | 20/20 串行全部 `completed_pending_ack` 且 ack 200；单次 **1.511~1.931 s，均值 1.627 s** | 同上（`sequential` 20 条） |
| `admission_busy_429` | **PASS** | 提交序列 200、429、429；429 body `code=busy`、`runtime_tasks: 1/1`、`retryable=true` | 同上（`burst`） |
| `retry_after_header` | **PASS** | 两个 429 均带 `Retry-After: 1` | 同上（`burst[*].retry_after`） |
| `ack_releases_slot` | **PASS** | ack 后再提交 200，并再次 ack 200 | 同上（`after_release`） |
| `probe_storage_ledger` | **FAIL** | `LEDGER_VERSION 3（运行时要求 version=2）`（D1；v5 部署不改变） | 同上（`probes`、`probe.txt`） |
| `probe_wal_db_sizes` | **PASS** | `memory.db=557,056 B`、`graph-checkpoints.db=487,424 B`、`memory.db-wal=4,124,152 B`、`graph-checkpoints.db-wal=4,128,272 B`，两库合计 `8,252,424 B`（均低于软/硬线） | 同上（`probes`、`probe.txt`） |

> 部署后首轮（重启前）同样 20/20、均值 1.580 s；该轮 `deployed-matrix.json` 的 `admission_busy_429` 记 FAIL，仅因突发序列为 `200,429,200`（只 1 个 429，时序相关），429/Retry-After 语义正常；重启后复测 `200,429,429` 通过，判定应看 3 次提交窗口。
>
> 口径说明：`deploy-after-reboot.txt` 的启动配对备份日志记 `memory_bytes=421888`、`graph_bytes=307200`（配对备份快照），与 `probe.txt` 当前 DB 文件 557,056/487,424 B 为不同口径，勿混用。

### 6.2 20/20 串行 ack 与重启/冷启动

- 同线程 `headless:operator` 顺序 20 次 `microduck health`，每次完成后立即 `POST /v1/runs/{id}/ack`：**20/20 submit 200 + `completed_pending_ack` + ack 200**，无 429、无预算失败。
- 单次 1.511~1.931 s，均值 **1.627 s**；重启前首轮同 20/20、均值 1.580 s。
- `systemctl restart claw-host`：`restart-state` 1/15、1/hour、`attempts` 1、`permit_pending=false`（pid 2690）；冷启动 `systemctl reboot`（12:29:46Z → 12:30:35Z，约 49 s）后 **2/15、2/hour、attempts 2**、`permit_pending=false`，host pid 590、gateway pid 595 均 active（boot_id `f42a8ff4…`）。

### 6.3 429 与 Retry-After（部署后定案）

- burst 3：第 1 次 200；第 2/3 次 **429**，body `{"code":"busy","message":"runtime is busy (runtime_tasks: 1/1)","retryable":true}`，响应头 **`Retry-After: 1`**。
- ack 之后再提交 → **200**，再次 ack → **200**，槽位释放语义实机成立。
- qemu 阶段「429 无 Retry-After」的结论作废：那是 `urllib HTTPError.headers` 大小写敏感造成的测量假象。

### 6.4 重启许可三段（持久化部署，实机）

| 场景 | 观测 |
|---|---|
| 首次启动（未登记根） | `restart-budget.json` `attempts=[]`、`permit_pending=false`、pid 2457 —— 首启不消耗许可 |
| `systemctl restart claw-host` | `ExecStartPre` 输出 `last_15_minutes:1`、`last_hour:1`、`permit_pending:true`；新 pid 2690；`restart-state` 1/15、1/hour、attempts 1 条、`permit_pending=false` |
| 冷启动 `systemctl reboot` | 开机 `ExecStartPre` 输出 `last_15_minutes=2`、`last_hour=2`、`permit_pending=true`；host pid 590 / gateway pid 595 active；`restart-state` **2/15、2/hour、attempts 2 条**、`permit_pending=false` |

证据：`.sisyphus/evidence/npu-20261129-param-matrix/deploy-evidence.tgz`（`deploy-after-reboot.txt`、`unit-claw-host.txt`、`unit-claw-gateway.txt`）、`deploy-evidence-post-reboot.tgz`（`restart-state.json`、`host-exec.txt`、`gw-exec.txt`）。

### 6.5 Microduck 租约上限（此前 v4 实机，robotd FakeIo + `/run/robotd-agent.sock`，60 s / 50 Hz）

| 指标 | 实测 |
|---|---|
| 尝试速率 | 49.03 Hz |
| 接受 | 2,868 条，**47.8 Hz** |
| 拒绝 | 74 条，`expired or invalid control` |
| 首个拒绝 | acquire 后 **1.006 s** |
| 租约 | 59 个，每租约 41~49 条（多数 48~49） |
| observation_age@send | min 1.9 / median 3.2 / **max 7.1 ms** |
| deadline_slack | 192.9~198.1 ms |

**原因判定**：拒绝来自 `LEASE_MS=1000` 到期且协议无续租接口，不是观测过期（观测年龄远小于 `MAX_AGE_MS=250`）。47.6~47.8 Hz 上限属 robotd 租约协议限制，不由 claw 构建修复。证据：`.sisyphus/evidence/npu-20261129-param-matrix/agent-probe-v4.json`（持久化部署轮未重跑该探针）。

### 6.6 数据根布局与部署持久性

- v5 部署把 `memory.db`、`graph-checkpoints.db`、`.claw-storage-ledger.json` 统一放在 `/var/lib/claw-agent-v5/runtime`（迁移报告与 probe 均按该路径），`probe_wal_db_sizes` PASS；`probe_storage_ledger` 仍因 D1 判 threshold。
- 新构建以任意 cwd 为根启动时仍可能生成 `memory.db` 在根、ledger/graph 在 `memory/` 的布局（D8 根因未改），部署时必须以显式 `config.toml` 固定路径。
- `/tmp` 部署不持久（D9）已由 `/opt` + systemd drop-in + `/var/lib/claw-agent-v5` 解决；重启/冷启动均自启新构建。

### 6.7 canonical 全量部署（2026-11-29T15:01Z 冷启动后）

- 安装身份：HEAD `38ceb4c` 在 HEAD 重建的 aarch64 产物与部署文件逐字节一致——`bin/claw` 6,596,440 B `97dc5328…`、`bin/claw-gateway` 2,045,792 B `ff2516…`、`lib/claw/libsqlite3.so.0` 1,207,616 B `4fda8e04…`；777c4bf 与 38ceb4c 的 Rust 源码相同。
- 官方包：`deploy-bundle.sh` rc=0；`FILE-COUNT.txt=11`、`MANIFEST-sha256.txt` 12 条；robotd 0.18.4 `d67093b3…`（9,503,976 B）原样收录。安装根 `MANIFEST-sha256.txt` 31 行（30 个 payload + 自身），`sha256sum --check --strict` 通过。
- 部署：2026-11-29T14:59:12Z 备份后覆盖 `/opt/fsq-claw`（保留 robotd/models/tests/config/board）；只装 `lib/claw/libsqlite3.so.0` 与 `lib/claw/libgcc_s.so.1`，**不装包内 glibc 家族**（D15）。systemd 改用 `40-canonical.conf`/`10-canonical.conf`；`/opt` 下仅 `/opt/fsq-claw`。
- 冷启动：reboot 15:01:35Z 完成，boot_id `c4d70edc-574f-4385-9a77-095c787d5723`；三服务 active（host pid 590、gateway 595、robotd 403），`WorkingDirectory=/var/lib/claw-agent-v5`；`restart-budget` attempts=2、`restart-state` 2/15、2/小时、`permit_pending=false`。
- **D15**：包内 glibc 2.31 家族 + `RUNPATH=$ORIGIN/../lib/claw` 会在板端 glibc 2.36 下触发 ld.so 断言（`_dl_call_libc_early_init: Assertion 'sym != NULL' failed`），故安装时剔除；**D16**：交叉环境（qemu+sysroot）官方校验 PASS/rc=0，但 `deploy verify --bundle-dir /opt/fsq-claw` 对板端安装根报 `FAIL NEEDED 共享库无法解析: libc.so.6`（verify 双重语义，包 PASS / 安装根 FAIL，不可作板端验收）。

| 判定 | 结果 | 实测 |
|---|---|---|
| `runtime_contract` | **PASS** | `/v1/runtime` 200（3214 B）；`model_context 4096/256/null/2048/0/1947`；`admission diagnostic 1/0、ordinary 1/16、stop 1/0`；`snapshot_fingerprint=sha256:54702099…` |
| `clamp_visible` | **PASS** | `max_tokens=2048`/`context_window=0` → 生效 `4096`/`2048`/`headroom 256`/`tool_schema 1947`/`input_budget=null` |
| `health_ack_loop` | **PASS** | 20/20 `completed_pending_ack` + ack 200；**1.511~1.794 s，均值 1.625 s** |
| `admission_busy_429` | **PASS** | `200 / 429 / 429`；429 `code=busy`、`runtime_tasks: 1/1`；首次 canonical 运行曾 `200/429/200`（时序抖动） |
| `retry_after_header` | **PASS** | 两个 429 均带 `Retry-After: 1` |
| `ack_releases_slot` | **PASS** | ack 后再提交 200，再次 ack 200 |
| `probe_storage_ledger` | **FAIL** | `LEDGER_VERSION 3（运行时要求 version=2）`（D1） |
| `probe_wal_db_sizes` | **PASS** | `memory.db=892,928 B`、`graph-checkpoints.db=921,600 B`、`memory.db-wal=4,140,632 B`、`graph-checkpoints.db-wal=4,128,272 B`，两库合计 `8,268,904 B` |

- 健康闭环：两次 `microduck health` 均 `completed_pending_ack` + ack 200，**1.291 s**（`cpu_temp_c=66.25`）与 **1.689 s**（`cpu_temp_c=66.875`），`degraded=false`、`healthy=true`。
- CLI（canonical `/opt/fsq-claw/bin/claw`）：`--version`/`--help`/`status` rc=0；`serve` 无参 rc=64；`restart-state` rc=0（2/15、2/小时）；运行中 `restart-permit` rc=1；`probe --probe` rc=64（旧旗标不存在，改用 `--only`）；`deploy verify --help` rc=0；`deploy verify --bundle-dir /opt/fsq-claw` rc=1（D16；`canonical-state.txt` 报 `NEEDED 共享库无法解析: libc.so.6`，重跑 `cli.txt` 报 `MANIFEST 自校验失败`，均属包语义）；`tool/skill/memory --help`、`config show` rc=0；配置 fail-closed 三例（`max_tokens="many"`、`waiting_tasks=-1`、`max_concurrent_runs=0`）均 rc=1，fail-open（`temperature=2.5`+`bogus_key`）rc=0。
- HTTP 边界：bad token 401 `unauthorized`；unknown route、`/healthz`、`PUT /v1/runtime` 404 `not_found`；bad JSON 400 `invalid request body`；缺字段 400 `invalid operation body`；unknown run GET/ack 404；preview 正确字段 502 `unknown skill 'microduck_health'`、错字段 400；400 KB 请求体 413（上限 262144 B）；health run `completed_pending_ack`+ack 200，`cpu_temp_c=65.625`。
- canonical CLI/HTTP 复测证据：`.sisyphus/evidence/npu-20261129-param-matrix/canonical-evidence-3.tgz`（`cli.txt`、`http-edge.txt`）；结论：与 §6.1/§6.3 一致，未引入回归。
- 证据：`.sisyphus/evidence/npu-20261129-param-matrix/canonical-evidence.tgz`（`matrix-canonical.json/log`、`canonical-state.txt`、`runtime-final.json`）、`canonical-evidence-2.tgz`（`health-run*.json`、`installed-tree.txt`、`restart-budget.txt`、`probe.txt`、`runtime-code.txt`）；事实源 `deploy-canonical-facts.md`。

### 6.8 仍未做（本轮不做）

1. **NPU / camera / 温度 / 内存长稳**：真实负载长稳曲线（`full_load.py`）未在本轮执行。
2. **D1/D8 修复**：D1（ledger 版本）已于 2026-11-30 修复并板端复测（`TEST-REPORT.md` §18）；D8（数据根布局）仍未修，仅以部署路径规避/记录。

其余原 BLOCKED 项（30 次串行、ack 释放、burst 429、Retry-After、probe 两点、Microduck 租约）已由 §6.1~§6.5 的实机结果覆盖或转为具体缺陷。

### 6.9 2026-11-30 优化批次复测（追加）

- 参数矩阵（新 binary `a3bc0245…`，`--seq-runs 20`）：**8/8 PASS**；20/20 `completed_pending_ack` + ack 200，均值 1.673 s（1.534–1.965 s）；burst 连续提交 200/429/429 + `Retry-After: 1`（单线程不等待完成，非线程并发）；`probe_storage_ledger`/`probe_wal_db_sizes` 均 pass。
- 重启后复跑（2026-11-30T01:56–01:58）：`test-health-probe.sh` **36/36 PASS**；`health-probe.sh --json` 7/7、7 行纯 NDJSON、rc=0，原始 `.ndjson`/`.stderr` 已取回。
- 探针负例（01:57 复跑并取回原始输出）：v1/v4、坏 JSON、负 `pending_main_growth`、**oversized_limit** 均 `threshold` rc=1；缺失台账/数据库 `unavailable` rc=2；v2/v3 合成台账 pass。
- HTTP 9 端点全量：runtime/start/snapshot/events/diagnostics/ack 200；confirm 409；unknown ids 404；`/healthz` 404；preview 502（未知 skill）；**cancel terminal 502（D17 新发现）**。
- 文档回灌：最终 bundle 的 `docs/monitor-contract.md` `03a27cff…a37e` 写入 `/opt/fsq-claw/docs/`，MANIFEST 同步；`sha256sum -c --strict` 31/31 OK，安装根 `deploy verify` PASS rc=0。
- CLI 28 项：`deploy verify --bundle-dir /opt/fsq-claw` **PASS rc=0**（D16 闭合）；`restart-state` rc=0；`restart-permit` 运行中 rc=1（lock busy）；`skill list/info` 子命令不存在（实为 preview/run）；`tool list`/`memory list` 仍在 cwd 生成 `logs/`、`memory.db`（D14）。
- 证据：`.sisyphus/evidence/npu-20261130-optimize/`；详见 [TEST-REPORT.md §18](../../TEST-REPORT.md)。

## 7. 覆盖统计与残余风险

> 完整“已测/未测/结论强度”汇总见 [TEST-REPORT.md §17](../../TEST-REPORT.md) 与 `.sisyphus/evidence/npu-20261129-param-matrix/TEST-COVERAGE-20261130.md`；本节只列本文件范围内的统计与残余风险。

| 层 | 规范条目 | 本轮实测 | 结论分布（本文件） |
|---|---|---|---|
| 配置键 | 179（板端有读取点 76；`specs/config-parameters.md` §5.12） | 默认投影：runtime 37 全量、agent 关键 10、memory 3；校验 14 例；板端 v4/v5 默认配置确认 clamp/runtime_contract；行为边界 6 例（qemu） | PASS：默认投影与板端默认配置（部署后 8 项判定见 §6.1：7 PASS）；PARTIAL：D2-D5、D11、D12；未测：security/tools/workspace 行为 |
| CLI | 13 个子命令（嵌入式可用集合） | 22 段 qemu + 部署后边界（version/help/status/serve 缺参/restart-state/restart-permit/probe/deploy verify/tool list/memory list/config 校验） | PASS：版本/帮助/状态/重启状态/工具列表/记忆列表/fail-closed 校验；PARTIAL：probe（D1/D8）、D10 记录口径、D14 cwd 副作用；未测：skill run、storage-migrate rc |
| HTTP | 9 个已实现端点 + `/healthz`（不存在） | 板端：`GET /v1/runtime`、`POST /v1/runs`（20+3 次）、ack、burst 429 + Retry-After、ack 释放；部署后 HTTP 边界（401/404/400/404/502/400/413）；qemu：diagnostics、preview 400/502 | PASS：runtime/runs/ack/429/Retry-After/diagnostics/错误码/边界；PARTIAL：preview 200、healthz；未测：events/confirm/cancel 合法路径 |
| Microduck 常量 | 12 项契约常量 + 方法序列 | manifest 投影全量（板端 v4）；health 20/20（部署后）；agent 租约 60 s（板端 v4） | PASS：manifest + health + 租约行为；BLOCKED：motion/真实电机物理停止（motion 未启用） |

**残余风险**：
1. **probe 口径（D1 已修复 / D8 开放）**：D1（ledger 版本）已于 2026-11-30 修复；D8（数据根布局）仍开放。历史描述：ledger 版本 v2/v3 不一致导致健康运行时 FAIL；cwd 数据根布局使全新根无法一次全绿。监控接入前必须先修。
2. **配置漂移（D4/D5）**：未知键静默、`config set` 首次落盘 PC 默认，都可能整体改变模型/超时/并发/记忆上限；部署脚本应避免在板端调用 `config set`。
3. **跨环境比较（D11）**：板端 `tool_schema_tokens=1947`、qemu 1728；`input_budget` 必须同环境同工具目录比较。板端默认 `input_budget_tokens=null`（-155），真实模型请求仍不可用，仅显式 health/技能可用。
4. **Microduck 47.8 Hz 上限**：受 `LEASE_MS=1000` 且无续租接口限制，属 robotd 协议；要 50 Hz 需协议层续租改造（未做）。
5. **CLI cwd 副作用（D14）**：`tool list`/`memory list` 会在 cwd 下创建 `memory/backups` 等目录；生产须固定 cwd 或显式 `--data-dir`。
6. **部署包陷阱（D15/D16）**：官方包内 glibc 2.31 家族会使板端二进制 ld.so 断言失败，安装时必须剔除；`deploy verify` 呈双重语义（qemu+sysroot 包校验 PASS/rc=0，板端安装根必 FAIL），不能作为板端验收。
7. **未做长稳**：NPU/camera/温度/内存长稳曲线未在本轮执行；不能由 20 次短测推断长稳。
## 8. 证据索引

| 证据（相对仓库根，`.sisyphus/evidence/npu-20261129-param-matrix/…`） | 大小/时间（UTC） | 支撑内容 |
|---|---|---|
| `runtime-full-777c4bf.json` | 3,211 B / 2026-11-29T04:53:31Z | 第一轮板端 `/v1/runtime` 全量（v3 数据根、旧启动） |
| `probe-health-1.json` | 1,515 B / 04:53:33Z | 第一轮板端 1 次 `microduck health`：submit 200、`completed_pending_ack`、messages 1、ack 200、1.942 s |
| `matrix-results-qemu.json` | 59,696 B / 05:03:41Z | qemu 10 用例：配置值/钳制/准入/HTTP/并发/diagnostics |
| `matrix2-results-qemu.json` | 9,145 B / 05:09:14Z | qemu 9 用例：类型错、负值、0 值、重复 TOML、缺 memory、temp 2.5、max_tokens 0、小窗口、preview 400 |
| `matrix3-results-qemu.json` | 567 B / 05:10:02Z | connect 判活的 5 用例（unknown_key_inline、window_lt_fixed、tokens_zero、temp_range、microduck_socket_flag） |
| `cli-matrix-qemu.log` | 11,291 B / 05:00:29Z | 22 段 CLI：config/tool/memory/status/restart/deploy/probe 及错误路径 |
| `retry-after-and-preview-qemu.md` | 1,195 B / 05:11:56Z | 429 `retry-after: 1` 原始 header；preview `skill` 字段与 502 |
| `board-matrix-v4.json` | 22,113 B / 11:36:41Z | 板端 v4 实机矩阵：8 项 verdicts + checks + runtime + 20 串行 + burst + probes |
| `board-matrix-v4.log` | 1,219 B / 11:36:43Z | 同一矩阵的 stdout：verdicts/checks JSON（含首个 restart-state 报错） |
| `runtime-v4-board.json` | 3,213 B / 11:39:20Z | 板端 v4 `/v1/runtime`：`model_context`（1947/null）、admission 1/16、maintenance 79/74 |
| `runtime-v4-after-restart.json` | 3,211 B / 11:43:10Z | 板端重启后 `/v1/runtime`：同 fingerprint、`input_budget_tokens=null`、maintenance 5/5 |
| `board-restart-permit.txt` | 1,249 B / 11:43:07Z | 重启许可三段：运行中 rc=1（lock）、退出后 rc=0（2/15min）、启动后 permit 消费 + pid 1298 |
| `board-final-verify.txt` | 336 B / 11:43:09Z | 重启后 runtime 200 + health 1.885 s/ack 200；恢复旧构建后 `claw 0.1.0`、8080 监听 |
| `agent-probe-v4.json` | 1,542 B / 11:39:18Z | Microduck 租约：49.03 Hz 尝试、2868 接受/47.8 Hz、74 拒绝、59 lease、首拒 1.006 s |
| `board-retest-summary.md` | —（11:39Z 后） | 板端恢复过程、8 项判定、数据根布局、重启许可、Microduck、持久化缺口 |
| `deploy-evidence.tgz` | 2,724 B / 12:31:13Z | 迁移报告 `migration.json`、部署阶段 `deploy-after-reboot.txt`、`unit-claw-host.txt`/`unit-claw-gateway.txt` 快照 |
| `deploy-evidence-post-reboot.tgz` | 8,015 B / 12:33:15Z | 重启后 `deployed-matrix.json`/`matrix.log`、`http-edge.json`、`cli.txt`/`cli2.txt`、`probe.txt`、`restart-state.json`、`units.txt`、host/gw exec |
| `deployed-matrix.json` | 22,490 B / 12:28:04Z | 部署后（重启前）矩阵：20 串行 + burst；该轮 `admission_busy_429` 因序列 `200,429,200` 记 FAIL（时序敏感） |
| `deployed-matrix.log` | 894 B / 12:28:05Z | 同上 stdout：verdicts/checks JSON |
| `canonical-evidence.tgz` | 8,095 B / 15:04:59Z | canonical 矩阵 `matrix-canonical.json/log`（7 PASS + D1）、`matrix-postreboot.*`、`runtime-final.json`、`canonical-state.txt`（安装清单/unit/drop-in/许可/verify 失败） |
| `canonical-evidence-2.tgz` | 3,467 B / 15:06:07Z | `health-run.json`/`health-run-2.json`（1.291/1.689 s，cpu 66.25/66.875）、`installed-tree.txt`、`restart-budget.txt`（attempts=2、2/15）、`probe.txt`、`runtime-code.txt` |
| `canonical-evidence-3.tgz` | 2,270 B / 15:09:03Z | `cli.txt`、`http-edge.txt`：canonical CLI rc 表与 HTTP 边界面（401/404/400/413、health 65.625、preview 502） |
| `newbin-verify/sha.txt`、`version.txt`、`gw-version.txt` | — | 产物 sha256、ELF/GLIBC、版本；`config-default.toml` 为板端空 HOME 默认配置（144 行） |
| `baseline-20261129/http-codes.txt` | — | 第一轮板端 HTTP 状态（healthz 401/404、runtime 401 等） |
| `baseline-20261129/meta.txt`、`restart-state.txt`、`gateway-env.txt` | — | 第一轮板端环境、重启预算、网关环境（profile=diagnostic） |
| `baseline2-20261129/storage.txt` | — | v3 数据根布局（ledger + graph-checkpoints 同根），对照 D8 |

> 上述 `.sisyphus/evidence/...` 均在 `.gitignore` 忽略范围内，**不进入 Git**；交付/复核请从本机证据目录读取。
