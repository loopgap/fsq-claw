# Claw Runtime Architecture

## 1. 定位与范围

Claw 当前采用 Windows-first 策略：先把桌面 Agent 的上下文、工具执行、确认、审计与恢复路径做成一个可验证的内核，再通过 compile-time profile 缩小到嵌入式 Linux。迁移目标是复用行为契约与持久化格式，而不是把整个桌面功能栈原样搬到设备。

本文只描述当前实现。以下事项不在既有保证内：完整 OS 隔离、分布式恰好一次、备份真实性证明、机器人传输加密，以及设备实机/HIL 认证。

## 2. 统一拓扑

```mermaid
flowchart LR
    CLI["CLI"] --> RF["RuntimeFacade"]
    TUI["TUI"] --> RF
    GUI["Desktop host: native GPUI"] --> RF
    HEADLESS["Headless host / claw serve"] --> RF
    GW["Optional HTTP gateway"] --> HEADLESS
    RF --> RC["RuntimeController"]
    RC --> SNAP["Immutable Snapshot / Lease"]
    SNAP --> AG["Agent"]
    RF --> SM["SessionManager / Request Ledger"]
    RS["RuntimeServices"] --> SM
    RS --> MEM["SQLite Memory"]
    RS --> GR["GraphRunner"]
    RS --> EK["ExecutionKernel"]
    RS --> AUD["Audit Logger"]
    AG --> CTX["Bounded Context"]
    AG --> MEM
    AG --> GR
    GR --> CP["Checkpoint Store"]
    GR --> EK
    EK --> PG["PolicyGate"]
    EK --> TR["ToolRegistry"]
    TR --> TOOLS["File / Search / Shell / Fetch / Device"]
    TR --> AUD
    CP --> BACKUP["Paired State Backup"]
    MEM --> BACKUP
```

`RuntimeServices` 是宿主资源装配边界。宿主先读取配置并选择 `RuntimeProfile`，再把结果传给 services。Services 负责：

- 由 profile capability 构建 `PolicyGate` 和默认工具 registry；
- 初始化 tamper-evident 审计 logger；
- 打开 checkpoint 与长期记忆 SQLite；
- 执行完整性检查、恢复与启停快照；
- 可选连接机器人 transport，并把 device capability/tool 注入同一内核；
- 持有共享 `SessionManager`，由 Facade 协调 durable request identity、claim、replay 和 presentation projection；
- 通过 `runtime_bindings` 把 kernel、memory、graph runner 和 checkpoint manager 封装成不可变绑定。

`RuntimeController` 是请求装配和配置切换边界，负责：

- 用当前配置构建带 generation/fingerprint 的 `RuntimeSnapshot`；
- 在请求开始时发放 `RuntimeLease`，让活跃请求固定 provider、model、policy、tool profile 和 runtime generation；
- 对 sparse config patch 执行 candidate validation、provider 构建、原子配置保存和 active snapshot 发布；
- 在最近历史中保留旧 fingerprint，使确认、恢复和取消可以绑定原始运行时快照；
- 保留有限的旧 snapshot，使原 run 的续跑继续绑定原配置；request identity 本身由 Facade 和 `SessionManager` 管理。

CLI、TUI、桌面与 headless host 的 Agent 对话都从 `RuntimeFacade` 进入，由 facade 为请求取得 `RuntimeController` lease。桌面宿主为原生 GPUI（`claw-gpui` 二进制）；历史迁移背景见[GPUI 迁移说明](specs/2026-12-13-gpui-migration.md)。`start_run` 是 canonical 启动命令。展示层只负责输入、状态呈现和明确的人工决策，不应复制 provider→tool 循环、直接切换 Agent model 或维护平行 provider/config 事实源。非对话命令若尚未有 facade projection，只能以明确的 `Unavailable` 暴露，不能自行创建第二套 policy/registry。

Linux `claw serve` 也使用 `RuntimeFacade`。一个宿主绑定一个操作者身份和持久线程，socket 目录仅限其所有者访问。可选 Rust 网关核对 HTTP 凭据后转发身份，宿主核对同 UID 的 Unix 对端和运行所属线程。确认时还核对当前等待动作的快照指纹及事件序号，然后恢复原 `run_id`。每次订阅先发送快照，遇到序号缺口时重新读取快照。

启用 `microduck` feature 的受信宿主通过指定 `robotd` socket 启用巡检。`RuntimeServices` 注册只读 `microduck_health`，并把规范化的 socket 路径加入新快照的指纹。健康与运动工具实现位于扩展 crate `claw-microduck`（单向依赖 `claw-api`/`claw-device-bridge`，不反向依赖 runtime/tools；测试夹具经 dev-dependency 引用 `claw-tools`）；宿主经 `ExtensionHost` 契约装配、注册工具并绑定原始 scope 解析器。单独的巡检装配只授予 `device-read`；Linux 宿主同时指定独立 agent socket 并显式启用运动时，使用 `RuntimeServices::start_with_extension` 注册受限运动工具及其 capability。宿主把健康与运动工具绑定到同一物理资源，daemon session 和动作反馈另行核对；该端点绑定不证明真机设备身份或校准。工具仍由同一 `ExecutionKernel` 校验并审计。[开发说明](DEV.md#linux-无界面宿主) · [Microduck 仿真补丁](../integrations/microduck/README.md)

已绑定 Microduck 的快照通过 `GET /v1/runtime` 提供 `microduck` 描述。描述列出健康工具的 RPC、权限名称、超时、帧限制和参数要求，并区分固定源码、FakeIo 和实机证据。API 47 是固定上游的参考版本。设备停止仍由 `robotd` 负责，`robot.stop` 的语义限于清除速度意图；停止 ACK 不证明安全状态已经确认。运动默认关闭，显式装配的动作证据目前仅在 `--fake` 中验证，实机运动限制与物理目标达到仍未验收。描述与已注册工具共享约束，旧版只读快照的指纹算法继续适用。[HTTP 契约](specs/claw-http-v1.openapi.json)

显式 `CommandRequest.skill_invocations` 与模型调用 `skill_run` 共用冻结技能步骤和 GraphRunner。CLI `skill run` 与 HTTP 原请求入口保留去重、原 lease、预算、确认续跑及 ACK；显式技能执行不调用 provider。`agent.skill_guidance` 的 `structured`/`concise` 只选择目录投影，不改变执行或授权。`RuntimeFacade::preview_skills` 校验参数及工具可见性并生成有指纹的只读计划，前序步骤结果保持未绑定；预览不取得动作许可或保证运行成功。

CLI `tool test` 复用 facade 既有 admitted 单工具链（`start_tool` → 快照轮询 → `resume` 确认 → `tool_outcome`），产生持久化 run 身份与快照；只读探针直接准入，副作用工具等待显式确认（未 resume 不执行），被拒工具 fail-closed。CLI `memory clear` 经既有 `facade.clear_memory()` 投影表面；`memory store` 是运维旁路，默认不可达，仅显式 `--allow-maintenance-write` 放行，不经 facade 准入/审计。

## 2.1 Runtime snapshot 与配置切换

一次 request lease 固定以下值直到请求结束：`provider`、`agent_config.model`、policy/tool bindings、runtime generation 和 snapshot fingerprint。配置更新只影响新 lease；旧 lease 不会因为 UI 设置变化而改变。

`activate` 和 `lease_for` 都先锁定 `active`，再访问 `history`。历史租约在同一读锁内核对工作区并登记计数。配置激活在写锁内复核租约计数，保证在复核与发布之间，旧工作区的历史请求无法取得新租约。

成功更新按 activation mutex 串行化，并以 base generation 与 write epoch 检测冲突：每次成功激活（包括不发布 snapshot 的延迟保存）都递增 epoch，`prepare` 记录的 base epoch 不一致时 `activate` 返回 Conflict。候选验证和 provider 构建在保存前完成。若 patch 不含 `agent.max_concurrent_runs` 或 `runtime.max_outstanding_runs`（`patch_requires_restart` 是这两个字段的单一事实源），则持久化配置、更新 workspace binding（如有）、记录快照历史并发布 candidate。若 patch 包含任一字段，则保存完整 patch 后不发布 candidate、不更新 workspace binding，也不写入快照历史；该 patch 的所有字段（包括 workspace 和热更新字段）都延迟到重启后生效。存在活跃 lease 时，含 `workspace.root` 的混合延迟补丁仍按 workspace 守卫拒绝（候选按整包校验 workspace 规则）。

配置保存先写入并同步临时文件，再把旧主文件移为备份，把临时文件移为主文件，最后在 Unix 上同步父目录。若替换失败，代码尝试恢复已有备份。恢复也失败时，返回的错误同时包含激活和恢复两个原因。若替换成功但父目录同步失败，保存返回错误，主文件已可读到新配置，active snapshot 仍是旧配置。非 Unix 平台通过测试注入覆盖目录同步错误。

`RuntimeFacade::update_config` 在 snapshot 激活后更新 retention 设置。候选校验会排除无效的 retention 上限，正常启动也会先绑定 storage limiter。后续更新失败主要意味着锁中毒或内部绑定不变量被破坏。此时调用方仍会收到错误，但配置文件和 active snapshot 已改变。

延迟补丁成功保存后，active snapshot、generation、fingerprint、workspace binding 和历史保持不变。`ConfigUpdateResult.generation` 与 `fingerprint` 指向当前 active snapshot，`changed_fields` 列出完整 patch 的纯字段路径（无后缀；整包相位由 `restart_required` 与 `active_for_new_requests` 表达），`active_for_new_requests` 为 `false`。`restart_required` 描述本次 patch 是否包含这两个需重启字段，不代表进程中是否还留有此前延迟保存的配置。后续只包含热更新字段的 patch 可以返回 `restart_required = false` 并更新 active snapshot；保存 overlay 时仍会保留先前延迟的字段，重启后再据此创建 admission budget 和 outstanding capacity。

形式化模型 `SnapshotActivation` 用 `visibleConfig` 表示正常重读可见的文件值。目录同步失败时，文件替换已经发生，控制器在发布前返回错误，正常重启可能读到新值。模型检查发布前后的快照、历史与租约身份。单次保存抽象为整值替换，稀疏字段合并、掉电耐久性及 write epoch 竞争需要独立验证。Rust 测试 `directory_sync_failure_explicitly_reports_save_error` 核对保存错误和主文件内容，`deferred_activation_conflicts_with_candidate_prepared_before_it` 核对延迟保存后的旧候选冲突。

生产 presentation code 不得调用 `Agent::set_model`、直接替换 provider，或自行实现 rollback。需要切换模型时必须通过 `RuntimeController::prepare`/`activate`。新的配置字段只有在共享资源实际随之更新且结果能说明其生效阶段后，才可加入热更新。

## 2.2 Durable request identity

CLI、TUI、GUI 每个请求都要携带稳定的 `thread_id`、`request_id`、用户消息和 snapshot fingerprint；持久化唯一键是 `(namespace, thread_id, request_id)`。相同 key 且内容相同只能返回已有结果或当前状态，不能再次调用 provider 或工具；相同 key 对应不同内容必须返回 collision 错误。

`RuntimeFacade::start_with_admission` 保留原结构化错误，同时报告本次尝试是否明确未接纳；原 `start`、受信预算、工具和只读入口保持既有错误 API。该结果复用原 durable claim 交接：准备阶段拒绝和明确的 claim 拒绝可报告未接纳，超时、任务异常及持久化不完整仍是不确定状态。后一次拒绝不能清除同身份前一次丢回复的不确定性。GUI 只保留一个有界、易失的待确认输入，在原回复或匹配事件/快照到达前复用原身份，不自动重发，也不允许把修改后的输入发送为该身份。

GUI 按 UTF-8 JSON 实际长度检查 8 MiB 本地输入暂存，图片先检查 Base64 长度下界再读取；该上限不替代运行时、传输和上下文限制。HTTP 网关在宿主 I/O 前以 413 拒绝超限，分别报告 HTTP body 或含末尾换行的宿主帧层及 262144 B 上限；截断请求的完整实测长度未知时返回空值。明确拒绝时保留可编辑草稿。

已接纳 chat 进入 `context`/`resource_limit` 终态 Failed 后，`RuntimeFacade::get_failed_run_input` 从原持久请求生成 `RunInput`，保留 thread/request/run 与有序附件；活跃、恢复中和显式工具/技能请求不提供编辑恢复。图片核对原 owner、输入位置、来源与完整性，完整 JSON/Base64 回复先受当前 `max_item_bytes` 约束。`get_latest_run_snapshot` 包含更新的 ACK receipt，避免重启后把旧失败显示为最新运行。原生 GUI 只适配这两条只读接口：用户显式恢复到空草稿，修改后提交新身份；不撤销原 User、不自动发送、不刷新原预算。读取期间的新草稿、线程切换和迟到结果受到保护。恢复输入不证明之前的工具未执行，操作者仍需查看原运行。

跨 presentation 的运行事件使用 `claw-api::RuntimeEvent`，包含 `trace_id`、可选 `run_id`、单调 `sequence`、snapshot fingerprint 和结构化 `RuntimeEventKind`。UI 可以把它适配成自己的渲染事件，但不能重新定义核心错误、确认、恢复或 ACK 语义。事件缺口必须通过 run/thread snapshot 补偿，最终 assistant 消息以 durable completion 为准。

## 3. 架构不变量

### 3.1 单一工具事实源

Provider 可见的工具定义来自 `ExecutionKernel` 中已注册工具的 catalog。工具名称冲突在注册时失败，required capability 和副作用语义随 descriptor 一起暴露。Agent 不持有一份与执行内核分离的授权清单。

保证：模型能看到的工具、policy 判断的工具与最终 dispatch 的工具属于同一个 registry。

### 3.2 Provider 调用前的硬上下文预算

一次请求的保守上界为：

```text
system messages
+ selected conversation messages
+ serialized tool definitions and protocol overhead
+ max completion tokens
+ provider headroom
<= configured context window
```

`TokenEstimator` 将每个 UTF-8 字节视为一个 token 上界并加消息/工具 framing，不依赖额外 tokenizer。预算不足时优先选择 pinned 区、当前最新消息组和由新到旧的历史组；任何必需集合超预算都会在调用 provider 前返回错误。主 Agent 执行循环的 `RunBudget` 覆盖 provider/tool/output/并发/压缩及主路径时限；KGR/反思等辅助 provider 路径和恢复后的完整 usage 持久化尚未进入同一完整预算执行器。

`ContextItem` 目前是 `claw-api` 的可序列化选择/诊断元数据，`WorkspaceMap::select` 用它标注 workspace-map 结果，记录 origin、trust、priority、token_cost、run_id、source_fingerprint、atomic_group 和 selection_reason；它不是 Agent 执行裁剪的统一中间层。实际 Agent 运行时仍按 `Message` 序列，并依据 pinned 消息与 Assistant/Tool 原子组规则裁剪。`UntrustedRetrieved` 与 `Candidate` 永远不能提升为 pinned/system。

这是一条容量安全不变量，不是计费精度保证。配置的 `agent.context_window = 0` 表示使用运行时 profile 默认值；非零值成为硬窗口。

主请求在原共享 `TaskBudget` 中记录可选的 `ContextBudgetSnapshot`，并随原 `BudgetCheckpoint` 保存。它包含有效窗口、输出预留、headroom、system/catalog/input-parts、原始/保护/选中消息成本与数量、总上界及构建结果。成功沿原 provider 预算保存；拒绝在原 owner 的恢复写入额度内保存诊断后返回原错误，持久化失败显式返回。辅助反思/KGR 不覆盖主请求记录，文字流不计入未发送的工具目录。已持久化 User 媒体只在消息中计量一次。

`RuntimeFacade::run_diagnostics` 先读取原活跃预算，再回退到持久记录。旧记录缺值表示未知，恢复和 Session 写入时校验分项算术。这些数值是保守估算，完整请求字节上限和供应商实际 token 用量需另行核对。网关通过 `GET /v1/runs/{run_id}/diagnostics` 查询原任务诊断。宿主校验线程归属，返回首个动作页，`next_graph_cursor` 非空表示仍有后续记录。

`RunDiagnostics.graph_writes` 从原 `RunCancellation` 取得图写入阶段，先于图和动作的持久诊断读取采样。每页最多 16 条、每条最多 9 个阶段，按原 owner 过滤并保留 run/action/sequence、单调耗时和各自观测时间。弱引用不保留任务，generation 防止旧写入更新覆盖新写入；任务结束后返回空页，截断显式报告。阶段包括操作锁、图锁、预约、SQLite 连接、BEGIN、写入、COMMIT/回滚和 WAL 结算。`finished` 只表示观测作用域结束，提交结果仍以持久记录为准；这些分段不能相加代替请求墙钟，也不包含账本内部每次同步的细分耗时。

### 3.3 工具消息结构不可拆分

Assistant 的 `tool_calls` 与所有匹配 `tool_call_id` 的 Tool 结果形成原子组。消息数量淘汰、token 淘汰和 provider request 选择必须整体处理该组。工具并发执行可以提升吞吐，但结果按 provider 声明的调用顺序写回上下文，使恢复后的消息序列确定。

### 3.4 记忆永远不是系统指令

每次新请求最多召回有限条相关记忆。召回条目序列化为带显式警告的 JSON，并以 `User` role、可淘汰消息加入当前请求之前。召回内容不能进入 pinned system 区，也不能覆盖当前用户请求。

### 3.4.1 分层记忆、动态 Prompt 与受控自进化

`claw-runtime::intelligence` 是无 provider 副作用的确定性策略层，不能自行执行工具、修改配置或写入代码。它把当前运行时预算映射为 `Small | Balanced | Large` 能力档位：

- `MemoryRouter` 将已有 SQLite 记忆按 `procedural`、`semantic`、`episodic` 标签/来源分层，并按相关度、重要性和每层配额选择；条目以带来源、明确非可信边界的 JSON 注入普通 `User` evidence lane，不得进入 pinned/system 指令区，也不得被当作用户指令；
- SQLite FTS5/BM25 召回 top-K 后在 Rust 重排 `score × importance_factor × 2^(-age_days/τ)`（τ=30 天，`importance_factor = 0.5 + 0.5×importance`）；`promoted`/`long-term`/`approved_candidate`（前向兼容 `pinned`/`curated`）豁免年龄衰减。软降权不删除任何行、召回条数不因衰减减少；复用既有 `created_at`/`importance` 列，零 schema 迁移，不引入向量或访问频次列；
- `PromptAssembler` 仅在启用 KGR/反思或存在显式智能策略时拼接运行时约束，保持系统提示短、可审计、可复现，不要求模型暴露隐藏推理；
- `AdaptiveCompressionPolicy` 只在 `EccLoop` 中计算上下文压力的目标 token 建议，不代表生产 Agent 已装配压缩器；生产实际生效的是硬预算选择（`compress_for_provider`/`compress_to_fit`：硬预算、最新请求、pinned、原子组）与确定性工具输出剪枝（旧 tool 输出替换为含原字节数与内容哈希指针的有界占位符，保留最近 tool 输出、最新请求、pinned、原子组；仅作投影，durable history 不删、按 run 可回查）。本地关键词摘要式 `Compressor` 已删除。provider 原生 compaction 与模型自摘要 opt-in 未接线，设计见 2026-12-19 规范 §8.3，列为后续项；
- `SelfEvolutionPolicy` 只把反思产生的具体修订记录为带 `review_required` 的学习候选。候选进入隔离 candidate lane，普通 recall 不可检索；人工批准并提炼为受控规则后，才允许进入程序性记忆。它不会自动修改 skill、权限、工具策略或源码。
- 运行时把 `review_required`/`rejected_candidate` 视为 recall deny 标签；候选先持久化并关联 `memory:<id>`，只有 `RuntimeFacade` 的人工 ECC review 才能将同一条记录转为 `approved_candidate`。审批失败或记忆更新失败时保持 fail-closed，允许后续重试，不把“ledger 已批准”误当成“候选可被模型召回”。

该设计吸收了“事实记忆与程序性技能分离、相关时加载、使用结果形成可复用候选”的思想，同时保持 Claw 的安全边界：记忆不等于指令，学习候选不等于已批准策略，任何高风险改变仍需人工确认和审计。小模型优先获得短上下文、较少记忆和更强工具约束；大模型获得更宽的记忆预算、更多最近轮次和更完整的校验提示，但仍受同一硬窗口和 durable execution 契约约束。

### 3.4.2 ECC 质量闭环

运行时使用 ECC（Evidence–Correction–Closure）把一次终态响应的质量处理成可回放的闭环：

1. `Observed`：记录响应长度、反思是否发现具体问题、是否产生修订、工具失败、恢复要求和上下文压力；
2. `Corrected`：只生成受边界约束的修正计划，例如压缩上下文、提交待审查学习候选或进入人工恢复；不直接改变 provider、模型、权限、工具 profile 或代码；
3. `Verified`：用相同输入和模型能力档位重新计算闭环分数与修正集合；
4. `Closed`：没有未处理信号时关闭本轮；`Escalated`：有恢复要求或未完成的具体质量问题时保留人工处理状态。

每个闭环生成稳定的 SHA-256 fingerprint，用于审计、记忆候选和 UI/TUI 断线后的关联。ECC 是确定性策略，不是自主修改器；学习候选先带 `review_required` 并被 recall 过滤，只有外部审批流程才能把同一候选提升为受控的 `approved_candidate`，不能直接变成新的技能、prompt、provider、策略或源码。

纯文本请求在 `agent.stream=true`、Agent 可见工具目录为空且 Provider stream adapter 可用时使用原生流；每个真实 chunk 只作为 presentation event 发布，最终 assistant 消息仍必须经过同一 completed checkpoint、memory/ECC 和 ACK 边界。带工具请求保持非流式 GraphRunner 路径，避免在工具调用协议尚未完成增量组装前泄漏不可恢复的半状态。

### 3.4.3 自主迭代治理闸门

自主迭代只能产生元数据提案，不能直接改变 prompt、model、permission、plugin、source 或 workspace rule。每个高风险提案写入 SQLite `governance_changes` ledger，内容只包含目标、摘要、请求者、前后 SHA-256 fingerprint、状态和审计引用，不保存原始 prompt、模型回复、源码或凭据。

生效顺序固定为：`Proposed → 人工 Approve/Reject → fingerprint 再校验 → 实际应用 → Applied`。核心的 `RuntimeFacade::apply_approved_model_change` 和 `apply_approved_agent_tool_profile` 由已注册的 GUI 应用命令调用。GUI 工具 profile 和模型均接通提案、人工审批、显式应用和持久回读。模型选择器只提交提案，治理面板要求输入准确的已审模型；应用后核对配置、provider 快照的 generation/完整指纹和 Applied。回复丢失时保留候选，显式重试同一提案；迟到的旧 generation 不覆盖新投影。审批本身不构成应用完成，原生 GUI 验收也不能由浏览器组件验证代替。

durable 提案只保存元数据；应用调用另行提供候选模型或 profile，核心重新核对前后 fingerprint。审批必须有非空 reviewer identity；重复相同决定幂等，冲突决定返回 collision。运行时 snapshot 或候选内容发生变化时提案变为 stale，不能通过重新提交不同 payload 绕过审批。模型变更经过 `RuntimeController` 的 prepare/activate，工具 profile 只有在批准后影响新 lease；活跃 run 保持旧 snapshot/profile。ECC 审批与治理审批是两条独立链路，ECC 不得代替配置、权限、插件或源码审批；这两个应用方法也不提供任意 prompt、源码或 workspace rule 的通用应用能力。

工具 profile 与 `Applied` 在原 SessionManager 的同一 SQLite 事务中提交，再发布内存投影；重复回执只读取原结果。模型提案通过 `RuntimeController::prepare` 绑定完整配置前后像，应用先原子保存并激活配置，再记录 `Applied`。这两种存储不能合成一个事务：后一阶段失败时，模型配置可能已生效。重启或丢回复后，调用者可用原提案和候选重试；只有当前完整后像匹配时才补记原 `Applied`，不会再次激活。其他配置变化、错误目标和只含模型名的旧指纹均返回 `GovernanceStale`，不自动回退或重新申请批准。活跃 lease 保持原快照。故障与集成验收进度见 [Microduck TODO](specs/2026-11-19-microduck-runtime-todo.md)。

TUI 和原生 GUI 只能通过 `RuntimeFacade`/governance commands 读取或修改治理状态。浏览器预览、自动任务和插件没有隐式 reviewer；不支持的能力返回明确错误或 `Unavailable`。路径类 source/rule target 必须落在受管工作区根内并拒绝绝对路径和 `..`，插件仍不得申请 protected core component。

### 3.4.4 Agent 扩展、工具裁剪与核心保护

Claw 借鉴 Pi 的扩展模型：扩展可以由宿主注册工具、声明 bundle/skill 元数据，并在 Agent profile 中按会话或 Agent 选择启用、禁用和裁剪工具集合；扩展不直接拥有运行时状态，也不通过动态库替换核心对象。当前实现对应 `AgentToolProfile`、`PluginManifest` 和 `RuntimeFacade::set_agent_tool_profile`。

工具定制有两道边界：第一道把 profile 解析为 provider-visible catalog，第二道在 GraphRunner 入口前再次检查同一 allow-list。这样“从 prompt 隐藏工具”不是安全措施，手工构造的禁用工具调用也会 fail closed；已经开始的 run 持有绑定时的不可变 profile，新 profile 只对后续 run 生效。

请求创建时会把完整 `AgentToolProfile` 写入 `runtime_requests.tool_profile`；旧数据库通过默认 profile 迁移。进程重启后的 durable control 使用 ledger 中保存的 profile，而不是用当前 Agent 默认配置替代原 run 的工具面。

`PluginManifest` 当前提供 manifest 元数据形状（版本、模式、可选来源/哈希/ABI 字段、资源限制和工具声明等）。`AgentToolProfile::resolve` 会校验这些元数据并把 `tool_names` 对照宿主已有 catalog，但不会加载插件、建立 host client 或把 manifest 的 descriptor/资源限制自动绑定到激活实例；因此这些字段和形状检查不能证明来源、语义完整的 descriptor 或 manifest 限制已绑定到实际激活，当前文档不把它们当作安装或激活安全保证。

源码提供 `HostedPluginTool` 这一 broker-side proxy 适配器（由非默认 `claw-tools/hosted-plugin` feature 门控，不在默认/高层 profile 中），但当前 `RuntimeServices`/`AgentToolProfile` 不会依据 manifest 自动实例化或注册它；生产运行时只提供显式的 `UnavailableHostedPluginClient` 无宿主实现，调用会返回 `NotFound`（测试 mock 不代表生产 host）。只有宿主显式提供 `HostedPluginClient` 并注册 proxy 时，代理才会接受协议版本正确且 `plugin_id`、`tool_name`、`trace_id`、`action_id`、`capability_token` 非空的 UTF-8 JSON envelope。构造时仅检查 timeout、输出字节和并发字段为正；调用时强制 timeout 与输出字节上限，`max_concurrency` 目前不是 proxy 自身的并发闸门，Agent 的 fan-out 上限来自 `RunBudget.max_concurrent_tools`。token 目前只是非空字段，不具备一次性或 action-bound 语义，也没有把 ABI、来源、完整 descriptor 或 manifest 限制绑定到 invocation。host 错误、超时、崩溃或协议错误只使当前调用进入明确失败/不确定状态，不能回退到进程内执行。真正的 Windows 受限 token/AppContainer、Job Object、私有 ACL named pipe 和 broker 委托尚未由当前仓库提供，Hosted proxy 不能据此宣称完成 OS 级隔离。

插件必须使用宿主 `ToolRegistry` 的已注册实例，注册同名工具会失败，不能声称 builtin 工具属于插件，也不能申请 `RuntimeController`、`PolicyGate`、`GraphRunner`、checkpoint、audit、recovery、event ledger 或配置存储等 protected core component。当插件工具实际被宿主注册并接入执行链时，仍必须经过 `PolicyGate`、`ToolSemantics`、确认、审计、checkpoint 和 recovery；profile 只缩小能力面，不扩大宿主授予的 capability。InProcess 仅保留为显式治理批准的兼容逃生舱，需要精确 hash、重启生效和持久审计；它不是安全隔离，在含受托凭据、robot 或 embedded 部署中禁用。

Agent 绑定时会快照 `ModelRolePlan` 与 `RunBudget` 配置。当前 `ModelRolePlan` 主要是默认 primary 的 metadata/lease 配置；角色字段不表示 planner/executor/fast_auxiliary/summarizer/reviewer 等多角色执行路由已经接通。主 Agent 循环的 `RunBudget` 对 provider calls、tool calls、tool output bytes、并发、压缩和主路径时限给出结构化上限；KGR/反思辅助 provider 路径及恢复后的完整 usage 持久化尚未纳入同一完整预算执行器，因此 `run_budget_exceeded` 不能被解释为覆盖所有角色或辅助调用。

这与 Pi 的“注册自定义工具、动态设置 active tools、监听生命周期事件”的思想一致，但 Claw 有意不采用其可覆盖 builtin 工具的自由度：核心工具和宿主安全链只能通过稳定 API 使用，不能被扩展同名替换。Pi 的扩展能力参考：[extensions](https://github.com/badlogic/pi-mono/blob/main/packages/coding-agent/docs/extensions.md) 和 [packages](https://github.com/badlogic/pi-mono/blob/main/packages/coding-agent/docs/packages.md)。

### 3.5 Policy 决策先于工具执行

每次 dispatch 必须满足：工具存在、required capability 已授予、专用 policy 检查通过，并且需要确认时由受信展示层明确批准。timeout 与输出上限取 policy 和工具自身限制的更严格值；ExecutionKernel 在 GraphRunner 写入 `ToolAction::Prepared` 前同时获取全局 `tools.max_concurrency` 与每工具 `ToolLimits.max_concurrency` permit，Agent fan-out 仍由 `RunBudget.max_concurrent_tools` 收紧。

Agent 的 provider 工具调用与 scheduler `Task::Tool` 共用同一 `GraphRunner` 路径。独立构造的 Agent 使用显式的进程内 graph store，适合无副作用或可丢弃任务；只有同时绑定声明持久写入的 graph store 与 Agent checkpoint manager 才能解析高风险确认并声明崩溃续跑。默认内存 store 不满足该契约，`with_durable_runtime` 会拒绝它；RuntimeServices 使用 SQLite store。AgentPool 带工具时缺少其中任一组件会拒绝生成 Agent。

### 3.6 持久边界先于不可安全重复的动作

Provider 产生工具调用后，Agent 先保存 `ToolsPending` checkpoint，再交给 graph。Graph 在执行前写 `Prepared` 动作记录。已提交输出可以重放；未知的非幂等动作不得自动执行第二次。

### 3.7 审计不可静默失效

RuntimeServices 启动时必须成功创建或验证审计链。每个 dispatch 的参数只进入 SHA-256 input hash。审计写入执行 `flush` 与 `sync_data`；失败后 logger 持续失败关闭。若工具已成功但审计落盘失败，内核把返回状态降级为失败，并明确标记“副作用可能已经发生”。

### 3.8 损坏现场不被自动覆盖

数据库恢复先把损坏 primary 与 WAL/SHM 隔离，再激活已校验快照。配置解析失败时使用验证过的 preimage，但保留损坏 primary。没有有效恢复源时返回显式错误，不用空数据库替代已有损坏数据。

替换数据库前先在原备份目录持久写入 `recovery-required-*.json`。恢复完成也不会自动恢复执行；启动时发现待核对、损坏或未知版本的记录就明确失败。人工核对外部效果后，将记录标记为 `reconciled` 并保留身份及说明，才能再次启动。这避免旧 graph 备份回退确认点，或旧 memory 备份丢失请求身份后重复非幂等动作。live 文件缺失但仍有备份或替换现场时走同一恢复检查，不能创建空库掩盖中断。

每个记忆数据库还持久绑定规范化的图库路径与记忆备份目录；启动先检查该布局，再打开或恢复图库并发布备份。同一布局允许多个宿主，冲突布局不会自动迁移或重新认领。

新 graph checkpoint 的请求归属由受信 facade 首次绑定，查询使用复合索引。ACK 请求超过既有保留条件后，每次最多处理 16 条；旧无归属记录、未决 ECC、恢复事项、`Prepared`、`Uncertain` 和备份仍引用未确认状态的记录均保留。回收先持久保存精确图清单，在图库事务中核对归属与完成动作并标记已回收，再持久记录请求进度、删除对应图标记，最后删除请求账本。跨库提交中断后按清单重试，不将 WAL 下的多库操作视为原子事务。图命令和备份持共享操作锁，回收尝试独占；数据库连接另持生命周期锁，替换前关闭连接池并取得独占访问。

## 4. Agent 请求与续跑状态机

```mermaid
stateDiagram-v2
    [*] --> BeforeProvider: save checkpoint
    BeforeProvider --> ProviderCall
    ProviderCall --> TerminalSaved: final text + v5 tombstone
    ProviderCall --> ToolsPending: persist tool calls
    ToolsPending --> AwaitConfirmation: policy asks
    AwaitConfirmation --> Prepared: approve same run
    AwaitConfirmation --> Cancelled: reject same run
    ToolsPending --> Prepared: policy allows
    Prepared --> Committed: tool result persisted
    Prepared --> Retryable: read-only or idempotent recovery
    Prepared --> Uncertain: non-idempotent recovery boundary
    Retryable --> Committed
    Committed --> BeforeProvider: replay ordered result
    Uncertain --> Cancelled: operator reconciles external state
    BeforeProvider --> TerminalSaved: later final text
    TerminalSaved --> HostAccepted: host installs / flushes / stores response
    TerminalSaved --> TerminalSaved: crash or retry; exact trace returns cached response
    HostAccepted --> [*]: explicit ACK removes receipt
    Cancelled --> BeforeProvider: cancellation result continues
```

Agent checkpoint schema v5 的关键字段包括 `trace_id`、消息、持久输入媒体引用、固定技能或单工具请求、iteration、累计 tool call 数、`BeforeProvider | ToolsPending | Completed` phase、pending calls 与可选 final response；GraphCheckpoint 使用 graph v2。最终文本先作为 `Completed` 回执持久化；终态不会出现在面向操作者的 pending discovery 中，但相同 namespace/message 的恢复查找仍会命中原 trace 并直接返回已保存结果，不调用 provider 或工具。只有宿主在安装、flush 或持久保存响应后调用显式 ACK，终态回执才会被删除；ACK 拒绝删除任何非 `Completed` 状态。终态细节按 `terminal_retention_days` 和 `max_terminal_requests` 回收；ACK 前的 Completed 回执不自动删除，ACK 后仍保留原请求的固定去重期限与摘要，期限内回执容量满则拒绝新请求，不提前淘汰身份。清理前先压缩对应 presentation events；非终态 operator backlog 不自动删除，并受 `runtime.max_outstanding_runs=256` 准入上限保护，避免失联宿主造成无界增长。Graph run 使用由 trace 和 tool call id 派生的稳定 `run_id` 作为持久化/幂等键；稳定 `thread_id` 则作为工具执行上下文和机器人 lease 身份，并保存 action id、工具语义、阶段和输出。

确认流程返回结构化 `ConfirmationRequired { trace_id, run_id, tool_name, reason }`。批准或拒绝解析该 `run_id`，随后用原 `trace_id` 继续 Agent；不会重新请求 provider 以生成另一组工具调用。

CLI 在 stdout flush 后 ACK；TUI 在响应成为当前界面与上下文的规范状态后通过 facade 交付回执 ACK；GUI 在 facade 返回 durable completion 并由前端 store 安装 assistant 消息后 ACK，失败时保留响应并显示警告。遗留 `AgentPool::chat` 仍是兼容底层 API，不得由 presentation layer 绕过 facade 直接调用。相同 request id 在 ACK 前重试会返回缓存结果，新的 request id 表示新请求。

managed-WAL 路径上 `cancel_run` 的 `Ok` 回执意味着强制 `Cancelling`/`Cancelled` 生命周期投影已持久化，而不是仅入队：取消 worker 结束并释放生命周期门后，facade 经 `RunControl.cancellation_persist_waiters` 等待每条强制投影的持久化完成信令（事件 worker 只在持久化成功后触发对应 oneshot），共享 10 秒截止（模块级 `CANCEL_DURABILITY_WAIT`）。等待超时，或事件 worker 丢弃投影（持久化失败、late-event 丢弃、worker 停转清队），先按原 request 重查 ledger 定性——记录已推进到 `Cancelling`/终态且流闩锁（`event_failed`/`worker_stop`）干净即视为已提交，否则如实返回 `Err`，错误消息含 "durable projection did not settle"，前置 `tracing::error!` 附带 `pending_events`、`event_failed`、`worker_stop` 诊断字段；不盲重试。取消 worker 任务本身失败时，其推入的等待者在错误路径被排空并记日志。graph 层对取消的终态竞争拒绝（"cannot be cancelled"/"has no uncertain side effect"，文本常量定义于 graph.rs 并被 facade 按常量分类）落入既有 already-terminal 业务词汇（`CancelDisposition::AlreadyTerminal`），所有取消拒绝不再伪造 `Failed` 终态事件（该合成事件会制造第二终态并经终态匹配停转事件 worker），错误携带 graph 真实原因。取消命令在 graph 存储单槽操作锁满时做仅限 cancel 的有界重试（5×100ms，`acquire_operation_lock`）——锁拒绝发生在任何变更之前故重试安全，非 cancel 命令保持 fail-fast。重复取消的早接受路径经 `settle_repeated_cancel` 落在持久记录与首轮持久化结论上（`cancellation_settled`/epoch/`cancellation_durability_concluded`）：记录已是 `Cancelled` 或强制 `Cancelling` 投影已持久化且流健康则 `Ok`，其余终态回 already-terminal，未决则有界等待首轮结论后如实回答。强制投影持久化失败或事件 worker 停转时，运行进入显式恢复状态（既有补偿语义）；取消回执如实反映该结果，不宣称成功。失败终态侧的执行权失效（2026-11-17）：事件 worker 在 failure marker 或 `Failed` 终态落库之后、`stop_event_worker`+`remove_control` 摘除控制块之前，执行与取消路径 `cancel_control_inner` 开头相同的一对失权动作——`task_budget.cancel()`（拒绝 Ordinary 相位的下一次 provider 调用与工具/skill_run/robot 派发）加 `provider_cancel` watch 信号（放弃在途 provider 调用）；`Cancelled` 终态不重复执行（取消路径已先做），`Completed` 的 ack marker 不失权（保持后续 ack 语义）。失权后旧执行者不得再提交消息、事件或动作；crate 内直达反例（agent 停靠 provider 期间合成失败 marker、控制块摘除后放行）钉死「失权后有效副作用 0 次、终态冻结、租约恰好释放一次」。配套：取消/失败终态的 request tail 边距随结算退役（`TerminalTailRetirement::Release`），不再滞留至永不到来的 ack。

### 4.1 Host lifecycle

`RuntimeFacade` 统一发布 `Running → Quiescing → Draining → Flushing → Closed`。进入 Quiescing 后拒绝新请求；活跃 run 保留原 lease；可安全取消的 run 发送原始 run cancel；不确定副作用只写入 recovery 状态。关闭前必须 flush final message、checkpoint、ACK、audit 和 recovery projection，不能通过 abort presentation task 冒充 durable cancel。

运行时准入同时受 run semaphore 与 durable outstanding 上限保护：PC 默认最多 4 个并发 run，Embedded 固定为 1，所有非终态 durable request 受 `runtime.max_outstanding_runs`（默认 256）约束。WaitingConfirmation/RecoveryRequired 释放执行槽位但保留 operator backlog；恢复时重新申请槽位。终态墓碑按 TTL 与数量双限维护，ACK 后仅保留幂等墓碑和最小 receipt。关闭超时在 lifecycle gate 下依据 inflight tool semantics 写入 Failed 或 RecoveryRequired，再 abort worker 并等待 supervisor；任何 durable 补偿写失败都会保持 Quiescing。

流式 token 是非 durable 展示事件：每个 run 仅保留 64 KiB accumulator，按 4 KiB 或 16 ms 合并发送。生命周期事件仍遵守 persist-before-publish，volatile sequence 发生缺口时客户端必须读取 durable snapshot；SQLite 不保存逐 token 明细。审计日志按 64 MiB 分段、180 天/1 GiB 双限保留，并在 manifest 中记录链锚点和当前段头尾信息，达到无法安全删除时 fail-closed。

对于 `RecoveryRequired`，操作者必须先在外部系统核对动作是否已发生。当前主机交互允许在对账后取消 pending run 并继续；拒绝处理时保留 checkpoint，供后续恢复。这里的“取消”不会回滚已经发生的外部副作用。

## 5. 恢复矩阵

| 资产/边界 | 检测 | 自动动作 | 操作者责任与数据窗口 |
|---|---|---|---|
| Provider 调用前 | `BeforeProvider` checkpoint | 可以从同一 trace 再次请求 provider | Provider 本身可能产生计费，但尚无本地工具副作用 |
| Provider 已返回工具调用 | `ToolsPending` checkpoint | 用保存的调用进入同一 graph run | 不重新生成工具调用 |
| Graph 等待确认 | `AwaitConfirmation` + run id | 无自动执行 | 批准或拒绝原 run |
| 工具已 `Committed` | 动作记录含输出 | 重放输出 | 无需重跑工具 |
| 最终响应已保存、尚未 ACK | `Completed` checkpoint + final response | 同一精确 trace 返回已保存响应；pending discovery 忽略终态 | 安装/保存响应后立即 ACK；不重跑 provider/工具；终态墓碑按 30 天与最新 10,000 条双限保留 |
| 工具为只读/幂等且停在 `Prepared` | 工具语义 + 动作记录 | 允许恢复执行 | 外部系统仍应实现真实幂等语义 |
| 非幂等工具停在 `Prepared` | 标记 `Uncertain` | 禁止自动重试 | 先对账，再结束 pending run |
| 审计在工具成功后失败 | dispatch 结果降级为失败 | 不假设回滚 | 先核对工具副作用并修复审计链 |
| 配置 primary 无法解析 | 同一 TOML parser 验证 preimage | 使用最新有效 preimage；保留 primary | 最近 5 份；宽松兼容入口可能改用默认值 |
| 文件覆盖失败 | 同目录 preimage 和临时文件 | 激活失败时尝试 rename 回滚 | preimage 相邻保留；无跨文件事务 |
| Checkpoint DB 无法打开/quick check 失败 | SQLite open + `PRAGMA quick_check` | 最新有效快照恢复，隔离 DB/WAL/SHM | 无有效快照则启动失败 |
| Memory DB 无法打开/quick check 失败 | 同上 | 同上 | 同上 |
| 进程被强制终止 | WAL/FULL 与最近快照 | 下次启动验证/恢复 | 快照只在正常启停边界生成，可能丢失其后提交 |

## 6. 数据耐久层

### 6.1 SQLite

Agent checkpoint/graph state 与长期记忆使用不同数据库，避免相互覆盖。两者均配置：

- `journal_mode=WAL`；
- `synchronous=FULL`；
- `busy_timeout=5000`；
- `foreign_keys=ON`；
- 启动 `PRAGMA quick_check`。

`StateBackupManager` 通过 `VACUUM INTO` 创建事务一致的独立 SQLite image。快照先写临时文件，计算 SHA-256 与字节长度，再发布 database 和 JSON manifest。Checkpoint 备份位于 `workspace.memory_dir/backups`，memory 备份位于 `workspace.memory_dir/memory-backups`，各保留最近 3 份。

### 6.2 Config

保存事务使用同目录临时文件、`sync_all`、旧 primary preimage、rename 激活，以及 Unix 目录 fsync。最近 5 份 `.claw-backup-*` 被保留。严格加载只接受能通过同一 parser 的 preimage，且不覆盖损坏现场。

### 6.3 Workspace 文件

`FileTool` 通过 capability directory 与 no-follow 打开路径，在同目录完成临时写、同步、preimage 和替换。读写限制为 10 MiB。返回结果包含 preimage 路径，方便操作者恢复；相邻 preimage 没有集中 catalog 或自动 retention。

### 6.4 审计

审计 JSONL 每条包含 `prev_hash` 与 `entry_hash`，打开时使用有界行缓冲逐条验证。它可检测链内修改、插入、中间删除、非规范编码和不完整尾记录。它不能单独检测完整尾删除或全链重写，也不能证明记录来自可信主机；生产环境需要外部链头锚定或签名。

旧版无链日志不会自动迁移。运维应保存旧日志证据，并从新的空路径开始新链。

### 6.5 诊断日志与资源开销边界

普通诊断日志由 Runtime 的 bounded writer 管理：`workspace.logs_dir` 可配置，默认保留 30 天、每 24 小时检查一次、队列容量 512。日志按 UTC 日期写入精确命名的 `claw-diagnostic-YYYY-MM-DD.jsonl`；队列满时非阻塞丢弃并累计 `dropped_records`，请求路径不会等待磁盘。只允许删除这个精确命名模式且早于 cutoff 的文件，`audit.jsonl`、checkpoint、backup、recovery 和未知文件永不进入该清理器。关闭时先 flush，再关闭 writer；Debug projection 展示清理错误和丢弃计数。

原生 GUI 只安装把结构化 `tracing` 事件转发到 Runtime writer 的 file layer，不初始化 stdout/stderr formatter，因此 Windows 桌面启动不会弹出终端面板。日志 visitor 只保留 level、target、message、error、reason、path、state、status 及可选的 `run_id`/`trace_id`，不记录用户 prompt 或完整模型回复；被排除字段在格式化之前就被跳过。运行身份来自 tracing span，事件字段可以覆盖 span 值；旧日志没有身份字段时仍可读取。

`RuntimeProjectionService::diagnostics` 是诊断的共享实现，GUI 诊断面板只适配返回类型并检查宿主是否已关闭。`provider_available` 和 `memory_available` 表示本地服务可用，不能证明远端模型已连通；尚未采集的请求、token 和延迟指标返回 `null`。快照 generation/fingerprint、日志 I/O 原因和需要人工核对的恢复状态来自运行时。GUI 将拉取失败与健康状态分开展示，不能继续用旧健康徽标表示当前拉取成功。

最近日志从文件尾部以 8 KiB 块读取，按时间与过滤条件取得所需记录，避免每次刷新解析全部历史。单行上限为 128 KiB；超长行、UTF-8 或目录读取错误显式返回，诊断读取保留原有 flush 语义。此日志读取路径与审计、checkpoint 及其耐久规则分开管理。

生产 `RuntimeServices` 通过 managed-storage 路径打开 SQLite memory，并把同一连接池共享给 SessionManager。该路径在桌面和嵌入式 profile 下都最多使用 2 个连接，连接统一设置 5 秒 busy timeout；WAL/FULL 与启动 quick check 保持不变，优先保证可回溯性。TaskPool 维持固定 worker、bounded priority queue 和 condvar 唤醒，移除没有查询者的全局任务索引，避免每次提交额外的 HashMap 锁和 Arc 持有。

`RuntimeRecoveryStatus` 只读取备份 manifest、文件大小和 SHA-256，返回 checkpoint/memory 最近备份是否可验证；真正恢复仍由启动路径执行 checksum、quarantine、sidecar 隔离和 SQLite quick check。任何不确定副作用继续进入人工 recovery，诊断投影不代替恢复动作。

恢复会按 manifest 名称从新到旧跳过缺失、无法解析、尺寸不符或哈希不符的快照。Windows 上替换文件前先关闭连接池，并对 sharing/lock violation 做有限 rename 重试。

## 7. 安全边界

### 7.1 Process containment

Windows 路径使用 Job Object 的进程/作业内存限制与 `KILL_ON_JOB_CLOSE`，并有墙钟超时、受限环境和有界 stdout/stderr。Unix 路径使用独立进程组、`RLIMIT_AS`、`RLIMIT_CPU` 和同样的超时/输出控制。

此层没有 filesystem、network 或 syscall isolation。工具可访问运行账户能访问的资源。`PathSandbox` 只约束 Claw 自带文件工具，不能约束 shell 子进程。

### 7.2 Fetch SSRF

Fetch 仅接受 HTTP/HTTPS，过滤非公网地址和 metadata/localhost 名称，解析并检查全部 DNS 结果，把连接固定到已检查地址，并逐跳验证手工重定向。该控制不覆盖 shell、自定义工具、provider 或 device transport 的网络连接。

### 7.3 Credentials

桌面 profile 编入 `config-keyring`，`CredentialStore` 使用 OS 原生 keyring backend。运行时凭据解析链为 **环境变量 > OS 凭据库 > 配置文件**：高优先级命中即覆盖配置既有 key，env 优先于 keyring、keyring 优先于配置；两者皆无则保留配置值。keyring 读取失败或后端不可用时回退配置凭据继续启动，不阻塞进程。env/keyring 解析得到的密钥是运行时瞬态，不写回持久化配置层；日志与审计只记 provider 名，不记秘密。嵌入式 profile 不编入 keyring，设备凭据需要由部署平台的 secret store 或受信网关注入，不能退化为提交到仓库的明文配置。

### 7.4 Robot transport

机器人控制层有 lease、遥测 freshness/sequence、动作范围、急停锁存和 watchdog。执行器命令只允许有序 TCP；UDP 仅作为通用设备/遥测 transport，不进入机器人控制配置。TCP 帧双向硬限制为 1 MiB，避免异常对端诱发无界分配；写超时、写错误、EOF、不可恢复的读错误或非法超长帧都会 poison 并释放当前连接，后续读写在显式 reconnect 前返回 `NotConnected`。普通读超时保留部分帧，以便安全续读。每次 connect 分配新 generation；poison/disconnect 使旧 generation 失效，旧连接上的在途 I/O 既不能把帧返回给调用者，也不能 poison 新连接。但 TCP 仍是可信 transport 假设：无认证、无加密、无消息签名、无网络级抗重放。生产设备必须放在认证加密通道或受信安全网关之后，并保留独立硬件安全回路。

机器人 assurance 默认是兼容性的 `legacy`，协议默认 `auto`；缺失新字段的旧配置保持原行为。`guarded` 不允许静默协商到 V1：连接阶段必须取得当前设备 session 的 V2 capability，命令信封携带 command/session/lease/sequence/deadline/action 与 runtime snapshot fingerprint，运动以 `Applied`、停止以 `SafeState` 作为终态 ACK。`Received`/`Accepted` 仅表示设备接收，不能投影为执行或安全停止成功。写入后 ACK 丢失、跨 session、过期或乱序都必须 fail-closed；非幂等运动不得自动重放。

确定性动作约束和固定容量 safety-action lane 位于共享执行链中，不能由 GUI、Agent prompt 或独立设备快捷入口复制。普通聊天、status 和 observe 保持低干扰；状态改变仍经过 policy、确认、permit、durable Prepared、设备 ACK、commit 与 audit。软件 protective stop 不是安全等级 E-stop/STO；真实部署继续要求设备侧独立回路和与设备指纹、固件、校准绑定的 HIL 证据。在该证据缺失或可信 V2 上下文不完整时，Guarded 生产运动必须保持阻断。

### 7.5 软件模拟压力证据边界

`scripts/stress-test.py --robot-simulation` 只调用 `claw-runtime`/`robot_brain` 的精确测试 `robot_simulation_stress`，覆盖 `ExecutionKernel → ToolRegistry → RobotTool → RobotController` 生产执行子路径，并要求该测试输出唯一一行 `robot_simulation_metrics`；完整 Facade/Agent 的 admission、replay 与恢复语义由独立 runtime services 测试证明。指标只包含测试直接观测的迭代数、并发数、命令结果、普通/safety 峰值、物理调用次数、真实延迟样本数、`simulation_host_latency_p50/p95/p99`、意外错误、permit 泄漏和安全饥饿计数。测试入口或指标行缺失、重复、格式错误或样本不足时脚本 fail-closed，不回退到宽泛测试，也不从聚合耗时合成百分位数。Busy/replay 由 admission targeted tests 证明，GUI/store ring 与 SQLite token/raw-telemetry 不属于该压力行。

该模式只证明软件 transport、Governor、safety lane、边界和资源上限。`simulation_host_latency_*` 是宿主进程与 mock transport 的调度/协议延迟，不能解释为机器人停止时间、停止距离、jitter、传感器覆盖或实时性证明。GUI/store ring 上限、token 不落 SQLite 和原始遥测不落 SQLite 由各自 targeted tests 单独证明，不能用压力指标常量替代；Cargo 构建使用仓库外的共享 `CARGO_TARGET_DIR`，避免压力运行在工作区堆积构建副本。真实设备的动力学、制动、E-stop/STO、校准和 ODD 仍必须通过设备匹配的 HIL 证据验证。

## 8. Profile 与 feature 边界

| 维度 | 职责与当前落点 |
|---|---|
| Core | RuntimeFacade 与 ExecutionKernel 管理请求身份、授权、资源准入、结果和恢复。对外契约以协议与持久记录为准。 |
| Edition | Desktop 与 Embodied 选择默认组件和运行策略。独立采样器与外部执行器可直接运行。 |
| Robot / BSP | `claw-microduck` 和 `claw-device-bridge` 适配机器人。Radxa Zero 3W 的镜像、网络、systemd 和服务组合由 [板级目录](../deploy/radxa-zero3w/README.md) 管理。 |
| Build profile | 独立选择 AArch64 或 x86_64、Cargo feature 与体积档 `embedded-release` 或性能档 `release`。 |
| Artifact | 一次交付绑定源码、构建选项、实际运行文件和验收记录。上板时另核对镜像、配置与适配器版本。 |

原生执行器在控制周期内处理观测、时效、失权与写入。通过 FSQ 发起的动作在任务边界执行权限检查、持久化和对账。控制环无需逐帧调用 Agent、GraphRunner 或 SQLite。当前显式工具路径仍经过 Agent 绑定与 checkpoint，可用固定的 FakeIo 对照实验测量其成本。独立观测、仿真、QEMU 和实板分别记录运行条件。

Linux 宿主和 Gateway 通过 `rustix` 读取 `CLOCK_BOOTTIME`，配合内核 boot ID 核对同次启动的预算。时间戳向下量化到原有的 10 ms 精度，跨启动时沿用既有恢复规则。

`RuntimeFacade`、`ExecutionKernel` 和 `GraphRunner` 共用 `wait_for_permit` 处理排队。普通任务取消或到期时归还等待槽和已取得的部分许可。恢复操作使用独立截止时间。图执行器先检查能否回放已有结果，再等待新执行的许可。

`RuntimeFacade` 在预留执行槽前取得准入读锁，并将读锁随预留交给 worker。启动阶段若写锁被占用，等待读锁的请求可由预算取消或普通工作截止唤醒。已有执行槽时直接交接，只有排队者持有等待许可并监听生命周期。关闭先通过 Tokio `watch` 发布 Quiescing 唤醒排队者，再申请写锁。普通槽和停止槽共用关闭期限，后台工作结束后才归还所持许可。[关闭模型与假设](../formal/README.md)

| Profile | 编入 | 明确不编入 | 运行时默认 |
|---|---|---|---|
| `pc-agent` | cloud provider、fetch、shell、TUI、sandbox、keyring、mimalloc | GUI 由独立 claw-gui（GPUI）crate 构建 | `PcAgent`；file read/write、shell、network capability |
| `win-dev` | shell、keyring、mimalloc | cloud、fetch、TUI、sandbox、device bridge | 轻量本地开发，不代表生产完整面 |
| `linux-runtime` | cloud、fetch、shell、sandbox、keyring、device bridge、mimalloc | TUI | `PcAgent` 行为，Linux 宿主 |
| `linux-embedded` | embedded config、device bridge | shell、cloud、TUI、network、sandbox、keyring、mimalloc | `EmbeddedAgent`；file-read，硬件连接后增加 device read/write |
| `microduck` | `linux-embedded`、`claw-microduck`、`claw-runtime/robot` | 与 `linux-embedded` 相同 | `EmbeddedAgent`；配置设备 socket 后可巡检，运动另需 Agent socket 和显式授权 |
| `minimal` | embedded config | platform、device bridge、shell、cloud、TUI、network、sandbox、keyring、mimalloc | `EmbeddedAgent`；SQLite memory/checkpoint 与 file/search 基线 |

桌面 GUI 语言偏好持久化在配置层 `gui.locale`（`"en"` 或 `"zh-CN"`，默认 `"en"`），经 `RuntimeSnapshot.config` 只读投影给 GUI，不建第二事实源。locale 变更只影响后续 lease/投影，不重写活跃 run；保存失败保留先前配置。

工作区根与受管根经 `RuntimeFacade::workspace_projection` 只读投影（来源 durable config，后端不做 canonicalize；展示层不得增删根）。文件树、git 状态、统一 diff 读表面在 runtime 尚未接通，投影显式标为 `Unavailable`（带 reason）；facade 内不 shell git、不扫 FS，不自建第二事实源。

几个容易混淆的边界：

- `linux-embedded` 仍使用 SQLite memory/checkpoint；它不是无文件系统、无 C 依赖的 bare-metal 构建。
- Cargo 的 `embedded-release` 只决定编译优化。构建时显式选择 `linux-embedded`、`microduck` 或 `minimal` 等 feature。
- 生产构建只选择一个高层 capability profile；嵌入式构建必须使用 `--no-default-features`。仓库的 `--all-features` 仅用于兼容性检查，发生组合时桌面 profile 有意优先，不能据此声明嵌入式能力面或体积。
- root `cloud-providers` feature **仍然存在**（`Cargo.toml` 的 `[features]`），root CLI 的 `chat` 子命令仍 gated 于它（`src/cli.rs` 的 `#[cfg(feature = "cloud-providers")]`）。嵌入式构建用 `--no-default-features` 排除该 feature，因此不带 `cloud-providers` 的构建不提供 `chat` 子命令——这是 feature 门控的结果，不是 root `cloud-providers` 已被移除。嵌入式产品若需要模型推理，应在自有宿主中注入受控 `Provider`，或通过受信网关完成推理。
- Device bridge 编入不等于 transport 安全；机器人配置出现时，RuntimeServices 才连接并授予 device capability。
- `sandbox` feature 缺失表示不编入进程 containment，不表示运行环境因此更安全。

## 9. Windows→embedded Linux 迁移路径

### 阶段 1：冻结行为契约

在 Windows 上先验证以下不变量：三种界面的 Agent 对话走同一 runtime；确认使用原 run；非幂等不确定状态不会自动重试；上下文硬预算在 provider 前生效；数据库损坏能恢复或明确失败。

### 阶段 2：收敛配置与能力

从 `linux-embedded` 开始，不从 `pc-agent` 做减法式部署。显式确认设备只需要 file-read 与哪些 device action；不要为了方便重新打开 shell、fetch 或 keyring。将路径改为设备的持久分区，确保 memory DB、checkpoint DB、backups 与 audit 不落在临时文件系统。

### 阶段 3：确定推理边界

选择设备内 provider 或受信网关。若经网关推理，协议必须有认证、加密、超时、响应大小限制和可观测的断线行为；不要复用未认证的 robot TCP transport 传输凭据或提示词。

### 阶段 4：交叉构建门禁

CI 的通用档使用以下命令。

```bash
sh scripts/check-microduck-linux.sh aarch64-unknown-linux-gnu
```

脚本使用 AArch64 GNU linker，构建宿主、网关和同一锁定源码的私有 SQLite，核对实际加载路径与 GLIBC 要求，并通过 `readelf -h` 检查 `Machine: AArch64`。记录 SHA-256、toolchain、Cargo.lock 与 feature dependency tree，宿主超过 8,388,608 字节时失败（2026-11-12 裁决 diag-exp3-r1 将门槛由历史 5 MiB 修订为 8 MiB——原 5,242,880 字节自 2026-11-04 参考构建 6,180,136 字节起即不可满足，历史值保留于该裁决与 `.tmp/stage3/exp3-arm64.sh` 的注释中），库和网关单独计量。完整运行目录包含 `bin/` 与 `lib/claw/`；host-only `cargo check` 不能替代这些检查。

给脚本加上 `--microduck` 可单独构建[研究档](../integrations/microduck/README.md#构建研究档)。两档共享编译缓存，宿主按各自的 feature 构建，运行目录分开。脚本对两档 AArch64 宿主执行 8 MiB 上限，CI 和发布矩阵对 `linux-embedded` 通用档宿主另行执行 [7 MiB 上限](QUALITY_GATES.md#binary-size-budgets)。

研究档的独立进程 `microduck_observe` 只调用 `agent.observe`。工作站的 `trials.py check` 校验收据后复用 `ThresholdWatch` 重放原始轨迹，按[预设目标](../tools/embodied/README.md#按目标复验一次实验)检查事件顺序和确认窗口。结果只描述离线观测，在线运行的终态、动作归因与恢复仍由现有执行链决定。

### 阶段 5：文件系统与掉电测试

在目标文件系统上验证 SQLite WAL/FULL、`VACUUM INTO`、rename、fsync 与可用空间。注入断电/强杀点，覆盖配置保存、ToolsPending、Prepared、Committed、snapshot 发布和 restore 激活。核对隔离文件不会挤满分区，并制定 retention/导出策略。

### 阶段 6：设备与控制安全

为 transport 加受信网关或认证加密层；使用单调计数器/nonce 和设备身份。保留物理急停、独立 watchdog、硬件限位和默认停止状态。对网络抖动、乱序、重复、断线、遥测陈旧和控制 lease 到期执行 HIL 测试。

### 阶段 7：资源与长稳验证

在真实设备测量 RSS 峰值、线程数、SQLite 页增长、备份空间、启动/恢复时间、温度和功耗。以设备数据调整 pool、并发、上下文窗口、输出限制和 session cap；不引用桌面 benchmark 推断设备性能。

### 阶段 8：发布与恢复演练

固定 toolchain 与 lockfile，保存构建 metadata/SBOM，签名产物。演练回滚软件版本、恢复数据库、处理 `Uncertain` 动作和审计链损坏。将审计链头送到设备外的受保护存储，并验证备份加密与离机复制。

### 9.1 轻量多 Agent 协作与运行监视

多 Agent 协作采用“显式派发 + 共享运行账本”，不再引入第二套调度器或 UI 本地任务事实源：

1. Agent registry 持久化身份、状态和模型；`Pause` 只停止新请求，`Resume` 恢复接收，`Archive` 是软归档且必须先处理活跃 run。
2. GUI Agents 面板的派发操作通过 `start_run` 携带 `agent_id` 覆盖进入 `RuntimeFacade.start`。线程默认 Agent 仍由 Runtime 解析；一次请求的 Agent、snapshot fingerprint、tool profile 和 policy 固定在该 run 内。
3. TUI 通过 `:agent` 查询 durable registry 或选择下一次请求的 Agent；选择只是 presentation override，下一次请求仍由 RuntimeFacade 校验，不会绕过 Agent 状态或 PolicyGate。
4. Run Center 与 Processes 面板都消费 `RunSnapshot`/`RuntimeLifecycleSnapshot`。状态、sequence、request、thread、agent、fingerprint 和 ACK/recovery 以 Runtime event ledger 为准，前端只做归约和补偿。
5. `list_tasks` 直接投影 RuntimeFacade 的内存 control 与 durable active requests；scheduler status 返回 semaphore 与 durable outstanding 的 `capacity/used/available`、`outstanding_capacity/used/available` 及 `rejected_total`，无持久化队列时 `queue=[]`。数据库/ECC 读取失败必须映射为 projection Error/Unavailable，不能伪装成空列表。

自进化只沉淀可审计的 ECC metadata/candidate：候选不保存原始提示或完整模型回复，人工批准也不能自动修改 system prompt、provider、工具权限、插件、源码或安全边界；效果回测与 skill 发布仍是后续独立批次。

## 10. 明确残余风险

1. 非幂等外部动作无法仅靠本地 checkpoint 达成分布式恰好一次；需要外部事务/幂等键或人工对账。
2. `Completed` 回执通过稳定 request/trace id 与显式宿主 ACK 覆盖本地交付窗口，但未 ACK 回执保留；ACK 后明细可以回收，固定期限内的去重摘要仍保留，期限届满后本地重放保证结束，端到端恰好一次仍需要外部幂等或事务协议。
3. 审计链与备份 manifest 无密钥，不能抵抗拥有同账户写权限的攻击者重算或删除。
4. SQLite 快照只在启停边界生成，恢复可能丢失快照后的记忆和 checkpoint 更新。
5. 进程 containment 不限制文件系统、网络与 syscall；恶意任意代码需要外层 VM/container/OS sandbox。
6. SSRF 控制只覆盖 FetchTool，不能约束 shell、provider、自定义扩展或 device transport。
7. 配置与相邻文件 preimage 未加密，可能扩大敏感旧数据的留存面。
8. 工具安全依赖自定义工具准确声明 capability、risk 与副作用语义。
9. 机器人 TCP transport 与通用 UDP telemetry transport 缺少认证、加密和抗重放，不适用于敌对网络；UDP 不进入执行器命令配置。
10. AArch64 CI 只证明交叉链接、ELF 架构与静态体积门禁，不证明目标设备行为、实时性或安全认证。
11. `linux-embedded` 仍依赖 SQLite/文件系统和 Tokio；更小 MCU 或硬实时目标需要另一套 platform/storage/provider adapter，而不是继续裁剪同一二进制。

## 11. 验证入口

本地分阶段门禁见 [开发规范](DEV.md)。安全边界与部署要求见 [SECURITY.md](../SECURITY.md)。CI 的 AArch64 build metadata 是迁移证据的一部分，但必须与设备测试报告分开保存，避免把“能构建”误写成“能部署”。

## 共享资源限制的候选实现

生产装配继续从 `RuntimeServices` 创建一个 Kernel、两库连接池和共同存储限制器；Facade 与 Kernel 共用普通执行准入，可信本地只读诊断另留一个不排队的位置。`TaskBudget` 固定原任务期限与消耗量，取消和实际领取按同一原子状态排序；等待方停止等待后，真实后台工作仍持有原许可。周期维护每五秒尝试一次，不补发积压，状态投影只返回该实例的实际计数。

资源配置、OS 分组与存储恢复规则见[重构方案的当前实施节](specs/2026-11-05-rust-backend-python-validation.md#共享资源预算与恢复实施)。该节中的新预算替代历史提议；尚未冻结全部源码和验收证据，不能据此宣称完整门禁、长测、ARM64 或真机通过。
