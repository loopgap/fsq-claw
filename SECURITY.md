# Security Guarantees and Limitations

本文描述当前代码提供的安全边界，不把计划中的能力写成既有保证。fsq-claw 的主要威胁模型是：LLM 输出、召回记忆、工具参数、网络响应和扩展内容均可能不可信；运行 fsq-claw 的本机账户、操作系统内核和配置目录仍属于可信计算基。

## 核心原则

1. 对话界面不自行放宽工具权限。CLI、TUI 与 GUI 的 Agent 对话路径绑定到同一个 `RuntimeServices`、`Agent` 与 `ExecutionKernel`。
2. 工具先经过 capability 与 policy 判断。低风险操作可自动执行，中高风险操作请求确认，关键风险拒绝。
3. 执行结果只有在审计落盘后才作为成功返回；若审计失败，结果降级为失败并明确提示副作用可能已经发生。
4. 崩溃恢复不等于盲目重试。非幂等动作处于不确定边界时必须由操作者核对外部状态。
5. 所有“沙箱”表述均限定为有界进程执行，不能推导出文件系统、网络或 syscall 隔离。
6. 只有声明并实现持久写入的 graph checkpoint store 才能与 Agent checkpoint manager 绑定为崩溃安全运行时；进程内存 store 会被拒绝。

## 工具授权与确认

`PolicyGate` 同时检查工具所需 capability、工具风险和操作类型。下表是默认 policy path；命令、文件、Fetch 和设备的专用规则是最终判断依据：

| 模式 | 低风险 | 中/高风险 | 关键风险 |
|---|---|---|---|
| `read_only` | 允许只读操作 | 拒绝写入或需确认的操作 | 拒绝 |
| `manual_confirm` | 自动允许 | 请求确认 | 按工具专用规则拒绝或确认 |
| `whitelist_auto` | 自动允许 | 未明确允许时请求确认 | 拒绝 |

专用规则会结合命令 allowlist、文件 action、域名/method 或设备风险给出允许、确认或拒绝，因此不能只凭通用风险等级预测结果。Profile capability 是额外的编译/运行边界：例如 `EmbeddedAgent` 默认只有 `file-read`，不会注册 shell/bash，也不会授予文件写 capability。

确认不是一次新的请求。确认界面携带持久化 `run_id`；批准或拒绝会解析原 graph run，再由同一 Agent checkpoint 继续。主机最多处理有限个连续确认边界，避免异常确认循环无限运行。

### 限制

- policy 依赖工具正确声明风险、capability 与 `ToolSemantics`。自定义工具的声明属于安全关键代码。
- 人工批准表示允许执行指定动作，不保证动作本身安全或可逆。
- CLI `tool test` 通过 RuntimeFacade 既有 admitted 单工具链准入：产生持久化 run 身份与快照，只读探针直接准入，副作用工具等待显式确认（未 resume 不执行），被拒工具 fail-closed。
- CLI `memory clear` 经既有 `facade.clear_memory()` 投影表面；`memory store` 是运维旁路，默认不可达，仅显式 `--allow-maintenance-write` 放行，不经 facade 准入/审计。

## 持久工具执行与不确定副作用

运行时在工具执行前持久化 `Prepared` 动作记录，执行完成后写入 `Committed` 或失败状态。恢复规则如下：

- 已 `Committed`：重放已保存输出，不再次执行工具。
- `Prepared` 且只读或幂等：允许从同一 run 恢复执行。
- `Prepared` 且非幂等：标记为 `Uncertain`，返回 `RecoveryRequired`，禁止自动重试。
- 等待确认：返回 `ConfirmationRequired`，工具尚未获准执行。
- 最终文本：先写入带 final response 的 `Completed` Agent checkpoint；在宿主明确 ACK 前，同一精确 trace 直接返回保存结果而不重放 provider 或工具。ACK 只允许删除 `Completed`，不会删除 pending 或不确定状态。

这能避免本地恢复逻辑无条件重复非幂等工具，但不是分布式“恰好一次”保证。进程可能在外部系统接受动作后、fsq-claw 写入 `Committed` 前崩溃；此时只有外部系统的幂等键、事务或人工对账才能判定真实状态。

ACK 位于实际交付之后：CLI 在写出并 flush stdout 后 ACK；TUI 在完成响应成为当前界面/上下文的规范状态后释放交付回执并 ACK；GUI 在前端状态安装 assistant 消息后调用 ACK，ACK 失败时保留消息并显示警告。持久请求和 ACK 均经过 `RuntimeFacade`；遗留 `AgentPool` 绑定 graph 或 checkpoint 后明确拒绝执行和 ACK，仅保留无持久运行资源的兼容对话。进程在交付前崩溃或 ACK 失败时，回执保留，相同请求重放保存的响应。

启动错误中的 `request_not_admitted` 只描述当前尝试，不能证明此前同身份请求未产生持久记录或外部效果。超时、任务异常及持久化不完整保持不确定；GUI 保留原身份和输入，匹配回复或事件/快照可以结算该身份，后一次明确拒绝不能覆盖前一次不确定性。首次明确未接纳时草稿才允许编辑后显式使用新身份；不根据错误文字或可重试标志自动重发。HTTP 413 在宿主 I/O 前返回对应传输层及真实可测的字节上限，既有上下文与持久写入检查继续独立执行。

`get_failed_run_input` 仅为原线程的 `context`/`resource_limit` 终态 Failed chat 提供只读编辑投影；活跃、恢复中及显式工具/技能请求明确拒绝。持久图片必须匹配原 request/trace、输入位置、`user-input` 来源与非删除状态，并通过 MIME、长度和 SHA-256 校验；完整编码回复超限时在读取图片之前拒绝。GUI 只在空草稿中显式恢复，保护读取期间的新编辑，提交修改使用新身份。此读取不撤销原记录或重执行任务，也不证明原运行没有产生工具副作用。

未 ACK 的 `Completed` 回执、待确认和不确定动作保持保护，不按终态 TTL 或容量提前淘汰。`runtime.max_outstanding_runs` 默认 256，达到上限时拒绝新增请求；宿主应在完成交付后及时 ACK。可回收终态细节使用 `terminal_retention_days`（默认 30 天）和 `max_terminal_requests`（默认 10,000 条），去重期限内仍保留原请求身份与摘要，容量满时拒绝新请求。因此响应交付和本地恢复仍有明确容量边界，不构成端到端“恰好一次”保证。

## 上下文与记忆信任边界

- Provider 请求使用硬预算。系统提示、工具定义、协议开销、输出预留和安全余量都计入边界；必需消息无法容纳时在网络调用前失败。
- Assistant 工具调用及其对应 Tool 结果作为原子组选择或淘汰，避免产生孤立的 tool result。
- 当前用户请求与 pinned 消息受到保护；旧的非 pinned 消息从最早处淘汰。
- 长期记忆召回内容被包装为不可信 `User` 数据，不会变成 `System` 消息。
- 反思/ECC 候选进入隔离 candidate lane，普通 recall 不可检索；只有人工批准并提炼后的规则才可成为可召回知识。
- token 估算器使用保守的 UTF-8 字节上界，不是 provider 官方 tokenizer；目标是拒绝超预算请求，而不是精确计费。

`ContextItem` 是 `claw-api`/`WorkspaceMap` 的可序列化选择与诊断元数据，不是 Agent 执行裁剪的统一中间层；实际运行仍使用 `Message` 序列，并由 pinned 消息和 Assistant/Tool 原子组规则负责裁剪。`UntrustedRetrieved` 与 `Candidate` 只能留在可淘汰的非 pinned lane。

`ModelRolePlan` 和 `RunBudget` 在 Agent lease 创建时冻结。当前 `ModelRolePlan` 主要作为默认 primary 的 metadata/lease 配置，并不表示 planner/executor 等多角色执行路由已接通。主 Agent 循环的 `RunBudget` 覆盖 provider/tool/output/并发/压缩及主路径时限；KGR/反思辅助 provider 路径和恢复后的完整 usage 持久化尚未进入同一完整预算执行器，因此 `run_budget_exceeded` 只应解释为主路径已覆盖维度的结构化中断。

召回内容、工具输出和 HTTP 内容仍可能包含 prompt injection。信任角色隔离降低其权限，但不能替代 provider 侧安全设计和工具 policy。

## 文件系统操作

`FileTool` 将路径锚定在 workspace capability 下，拒绝 `..`、越界绝对路径和不安全的符号链接路径。读写均有 10 MiB 上限，写入/编辑使用以下事务：

1. 在同目录创建唯一临时文件；
2. 写完整内容并 `sync_all`；
3. 若目标存在，将原文件重命名为相邻的 `.claw-backup-*` preimage；
4. 将临时文件重命名为目标；激活失败时尝试回滚原文件。

### 限制

- 相邻 preimage 不会形成跨多个文件的事务，也没有统一自动清理策略。
- 文件系统或硬件不支持可靠 rename/fsync 时，持久性上限由底层平台决定。
- workspace 内其他同权限进程仍可并发修改文件；fsq-claw 不提供跨进程锁或恶意本地用户隔离。
- preimage 可能包含敏感旧内容，应使用 OS ACL 保护 workspace，并按保留策略审慎归档或清理。

## 子进程约束

`claw-sandbox` 执行子进程时：

- 清空继承环境，只恢复必要的 `PATH` 和平台运行变量；
- 拒绝空字节以及超过 1 MiB 的脚本/参数；
- 对 stdout 与 stderr 分别设置有界读取，并按 UTF-8 边界截断；
- 设置墙钟超时并在取消/退出时终止进程树；
- Windows 使用 Job Object 设置进程/作业内存限制和 `KILL_ON_JOB_CLOSE`；
- Unix 创建独立进程组，并设置 `RLIMIT_AS` 与 `RLIMIT_CPU`。

未编入 `claw-sandbox` 的 shell 路径（例如 `win-dev`）仍有 30s 墙钟超时与超时后的进程树终止（Unix 独立进程组 SIGKILL；Windows `taskkill /T /F`，并以直接 kill 子进程兜底），但不提供内存/CPU 限制、环境清理或沙箱隔离；该路径只用于开发/受信环境。

### 明确不提供

- 文件系统隔离（无 AppContainer、chroot、mount namespace）；
- 网络隔离或 egress firewall；
- syscall 过滤、seccomp 或 capability dropping；
- Windows 完整低权限 token/ACL 隔离；
- WASM fuel 执行；内存上限由实际执行的 OS resource limit（Unix `RLIMIT_AS` / Windows Job Object）承担。

因此，子进程能访问 fsq-claw 账户可访问的文件与网络。不要用它运行面向敌手的任意代码；高风险部署需在外层使用容器、VM、Windows Sandbox/AppContainer 或受限服务账户。

### Hosted native plugin boundary

当前插件 manifest 主要提供元数据形状和资源限制字段；`AgentToolProfile::resolve` 会做版本、ABI、哈希、资源字段和工具名等元数据校验，但不会加载插件或把 manifest descriptor/资源限制自动绑定到激活实例，因此现有检查不能证明来源、语义完整 descriptor、ABI 或 manifest 限制已绑定到实际激活。源码提供的 `HostedPluginTool`（非默认 `claw-tools/hosted-plugin` feature）只有在宿主显式提供 `HostedPluginClient` 并注册 proxy 时才会通过版本化 JSON envelope 调用外部 host；生产运行时没有可用的宿主客户端时，`UnavailableHostedPluginClient` 会明确返回 `NotFound`（测试 mock 不代表生产 host）。调用要求非空 plugin/tool/trace/action/capability-token；构造时仅检查 timeout、输出字节和并发字段为正，调用时强制 timeout 与输出字节上限，`max_concurrency` 目前不构成 proxy 自身的并发闸门。capability token 目前不是一次性或 action-bound token。协议不匹配、超时或输出超限 fail closed。代理本身不加载 DLL，也不持有 protected core；若被宿主接入执行链，副作用仍必须回到宿主 `ExecutionKernel`、`PolicyGate`、checkpoint 和 audit。

当前仓库尚未交付用于该插件边界的 Windows `claw-plugin-host` 进程、AppContainer/restricted-token、Job Object 或私有 ACL named pipe，因此不能把 Hosted proxy 描述为完成的 OS 隔离。生产部署不能把当前 manifest/envelope 检查当作原生插件隔离；InProcess 仍是带 `SecurityDegraded` 标记的兼容模式，并受现有治理与元数据校验约束。

## Shell 与命令注入

Shell/Bash 工具在注册、capability、policy、允许/阻止命令列表和危险语法检测上有多层检查。命令参数会按 shell 运算符与包装形式进行检查，嵌入式 profile 不编入 shell 工具。

这些检查不是 shell 语言的形式化验证器。允许的解释器、编译器、包管理器或能加载插件的程序都可能扩展能力。`allowed_commands` 应保持最小，且 shell 工具应只在可信 workspace 和受限 OS 账户中启用。

## SSRF 防护

`FetchTool` 的当前边界包括：

- 只允许 HTTP/HTTPS；
- 拒绝 loopback、私网、link-local、共享地址、文档/基准地址、组播和保留地址；
- 阻止 localhost 与常见云 metadata 主机名；
- 解析 DNS 后检查所有返回地址，并把请求固定到已检查的公共地址；
- 禁用客户端自动重定向，对每一跳重新验证，最多 10 跳；
- 限制连接/请求时间和响应体大小；
- 非 2xx 响应只保留状态码与有限前缀的长度/SHA-256 摘要，不把响应体拼入错误、日志或审计；
- policy 可进一步限制域名和 HTTP method。

### 限制

- 这些规则仅覆盖 `FetchTool`。Shell、插件、自定义 provider 和设备 transport 的网络流量不经过该验证器。
- 公共服务自身可以代理、转发或泄露请求内容；IP 分类无法判断业务可信度。
- DNS 与网络栈、代理配置、证书根和上游服务仍属于外部信任边界。生产环境应配合 egress firewall、显式域名 allowlist 和受控代理。
- 返回内容是不可信数据，不应被当作系统指令。

## 凭据

启用 `config-keyring` 时，`CredentialStore` 使用 keyring crate 的平台原生后端：Windows Credential Manager、Linux Secret Service 和 Apple Keychain。运行时凭据按 **环境变量 > OS 凭据库（keyring）> 配置文件** 解析，高优先级命中即覆盖配置既有 key；两者皆无则保留配置值。keyring 读取失败或不可用时回退到配置凭据继续启动，不阻塞进程。写入、删除失败仍返回错误，不会静默伪造成功；配置类型的 `Debug` 输出会遮蔽 API key，日志只记 provider 名不记秘密。

### 限制

- 未启用 keyring 的构建不能安全存取 keyring；嵌入式 profile 默认禁用该 feature。
- provider 凭据解析已接入 `CredentialStore`（env > keyring > 配置文件，高覆盖低）；env/keyring 解析得到的密钥是运行时瞬态，不写回持久化配置层。桌面 profile 才编入 `config-keyring`，headless/嵌入式构建不编译 keyring。
- TOML 仍能反序列化兼容用 `api_key`，保存含有该字段的配置会写出明文。迁移到 keyring 后应保存已清除 key 的配置。
- 配置 preimage 可能保留迁移前的旧密钥；需要检查并使用受控方式处理这些副本。
- 系统 keyring 的保护强度取决于登录会话、OS 策略和本机账户安全。

## 自主迭代与高风险变更审批

fsq-claw 将自动生成与自动生效严格分开。任何 prompt、model、permission、plugin、source 或 workspace rule 变更都必须先记录为 metadata-only governance proposal，并经过人工 reviewer 明确批准；未审批、已拒绝或指纹不匹配的候选一律 fail-closed。审批写入 `governance-review:<proposal_id>` audit reference，实际应用的持久回执写入 `governance-apply:<proposal_id>`。GUI 已注册模型和工具 profile 应用命令，均接通显式应用及持久回读。模型候选限制为 1–256 UTF-8 字节；GUI 不自动批准、不从命令成功直接推断生效，必须核对配置、provider 快照与 Applied。丢回复仍回读真实投影并报告原错误，重试保留原提案；迟到旧 generation 不覆盖较新状态。原生 GUI 的端到端验收仍独立进行。

治理 ledger 不保存原始提示词、模型回答、源码内容或密钥，只保存目标、摘要和候选前后 fingerprint。工具 profile 与 Applied 在同一 SQLite 事务提交，只影响新 Agent lease。模型提案绑定完整配置前后像，经 `RuntimeController` 原子保存并激活后另行写 Applied；回执失败不证明配置未改变。原提案重试仅在当前完整后像匹配时补回执，不再次激活；其他配置变化及模型名旧指纹明确拒绝，不能绕过重新审查。插件不能替换 builtin 或取得 PolicyGate、GraphRunner、Checkpoint、Audit、Recovery、Event Ledger、ConfigStore 等 protected core。ECC 的学习候选审批不等同于治理审批，也不会自动发布技能或修改权限。

桌面 GUI 的确认对话框是人工操作入口，Debug/治理面板可审查待处理提案；TUI/CLI 只能转发结构化治理结果。无凭据的浏览器预览和自动化任务不会伪造 reviewer。真实安全保证仍受本地账户、外部 provider、插件宿主和操作系统边界限制，参见本文其他限制章节。

## 配置与数据库恢复

### 配置

配置保存先写入并同步临时文件，再把旧配置重命名为 preimage、激活新文件，并保留最近 5 份 preimage。`Config::load` 和严格合并入口会在 primary 无法读取或解析时，从新到旧选择能通过同一解析器的 preimage；损坏 primary 保留为证据。

兼容用宽松加载入口允许在加载失败后使用默认配置。安全关键宿主应使用 `Config::try_load_with_fallback` 或 `RuntimeServices::load`，并把“已有配置损坏且无有效 preimage”视为启动失败；全局与项目配置都不存在时仍可使用内置默认值。

### Checkpoint 与长期记忆

两个数据库使用独立 SQLite 文件，均启用 WAL、`synchronous=FULL`、busy timeout 和 foreign keys。`RuntimeServices` 在启动时执行 `PRAGMA quick_check`，并在正常启动与关闭边界通过 `VACUUM INTO` 创建一致的独立快照。每个快照带大小和 SHA-256 manifest，各保留最近 3 份。

快照不保证包含最近的外部副作用。数据库替换前必须持久写入待核对记录，恢复完成和再次重启都不能自动执行请求；只有人工核对动作并在原记录填写身份、说明和 `reconciled` 状态后才允许启动。缺失 live 文件且存在旧备份或替换现场时也不初始化空库。操作锁协调 graph、备份与回收，生命周期锁防止其他连接仍使用数据库时替换文件；这些文件锁要求各宿主遵守同一目录布局，不能防御同账户绕过程序直接改写文件。[恢复操作](docs/DEV.md#linux-无界面宿主)

当数据库无法打开或 quick check 失败时，运行时从新到旧选择 checksum 有效的快照。损坏 live DB 以及现有 WAL/SHM 会被隔离，不会直接删除；恢复文件在激活前再次校验。Windows rename 的短暂 sharing violation 会有限重试。没有有效快照时启动明确失败。

### 限制

- 快照发生在启停边界，不是每次记忆写入后的连续备份；恢复可能丢失最近一次快照后的提交。
- SHA-256 manifest 检测意外损坏，不验证作者身份。能同时改写快照和 manifest 的本地攻击者可重算哈希。
- 快照未加密；目录权限与整盘加密由部署方负责。
- 进程被强制终止时不会执行正常 shutdown 快照，但 WAL/FULL 与先前启动快照仍提供恢复层。

## 审计日志

每条 JSONL 记录包含前一条哈希和本条 SHA-256 哈希，输入只记录完整 SHA-256，而不是原始参数。打开既有日志时会流式验证整条链、规范 JSON 编码与结尾换行；修改、插入、中间删除或截断记录会使初始化失败。每次写入会 flush 并 `sync_data`，一次持久化失败后 logger 保持 fail-closed。

旧版无哈希链日志不会被自动接受或迁移。升级时应先在受保护位置归档旧 `audit.jsonl`，再让新版创建新的链；不要为了启动而覆盖证据。

### 限制

- 这是 tamper-evident，不是 tamper-proof。完整删除尾部记录、删除整份日志，或由有写权限者重算整条链，无法仅靠文件自身识别。
- 抵抗上述攻击需要把链头/周期检查点写到受保护的外部存储、签名或远程日志服务。
- 日志未加密。参数哈希不会泄露原文，但低熵输入可能被字典猜测。
- 工具副作用可能发生在执行成功与审计写入失败之间；此时返回失败并明确要求先核对状态，不能假设已回滚。

## 分发与供应链边界

完整本地质量证据保存在 `.sisyphus/evidence/` 。本文件不固定日期、得分或门禁计数：当前证据是该目录中 `runStartedUtc` 最新的 `quality-check-*.json`，其 `status`、`score`、`applicableGates`、commit、锁文件 hash 与 `repository.cleanStateStable` 只能从报告自身读取，解析规则见 [`docs/STATUS.md`](docs/STATUS.md)。历史 `VERIFIED` 报告只对它自身绑定的那个提交有效。本地 attestation 的 `releaseEligible=false` 只证明源码与本地门禁输入一致，不证明外部发布。治理阶段的 `scripts/quality-native-gates.py --gate governance-contract`（内调 `verify_release_metadata`）还 fail-closed 校验根目录 `LICENSE`（MITNC-1.0）、Rust workspace 版本/license-file/repository 元数据、`about.toml`、release-candidate workflow 和 SBOM 工具版本固定（旧 GUI npm 清单校验已退役）。`scripts/generate-release-compliance.py` 提供离线本地 SBOM/第三方许可证材料生成入口，但不安装工具或联网，且要求 cargo-cyclonedx 0.5.9、cargo-about 0.9.1 已预装或缓存；合规生成入口已有干净源码上的完整运行证据，执行结果须以匹配提交的 sbom-index.json 和原始生成日志为准。`.github/workflows/release-candidate.yml` 是手动触发的未发布候选流程，必须绑定同提交 CI `quality_run_id`，并在实际运行时校验质量与 CLI 二进制证据、组装未发布 CLI 包/SBOM/许可证材料与严格 manifest，不绑定安装包产物；真实 CI 与合规生成入口已执行，但当前候选尚未取得匹配的完整 CI 产物与发布验收证据，整体保持 UNVERIFIED。该 workflow、二进制安装/启动/卸载 smoke、签名和 HIL 的匹配证据仍待取得，不能由合规生成通过替代。上述检查与生成入口不等于外部发布，版权主体（`fsq-claw contributors`）、许可（MITNC-1.0）与发布渠道（GitHub Releases，见 [docs/RELEASING.md](docs/RELEASING.md)）已确定；外部发布仍需要维护者明确目标平台、密钥策略和匹配的 artifact/HIL 证据。

## 仓库体积守卫与证据安全

`scripts/quality-native-gates.py --gate root-hygiene` 只测量生成/临时 scope，不触碰运行时数据。受管目录和静态预算为：

| Scope | 用途 | 单项预算 |
|---|---|---:|
| `target` | Rust 构建产物 | 7,168 MiB（7 GiB） |
| `.tmp` | 测试、质量门禁和其他临时输出 | 1,024 MiB（1 GiB） |
| `.sisyphus/evidence` | 质量与协作证据（只计量、不自动清理） | 64 MiB |

三个 scope 共享 8,192 MiB（8 GiB）managed total 硬上限；单项预算之和可以高于合计上限。logs、memory、output、audit、checkpoint、backup、recovery/quarantine 等运行时受保护状态被排除，不能借体积守卫执行清理。

安全清单要求 canonical root 存在且自身及父路径不是 reparse point；每个 scope 必须解析在 root 内；递归扫描跳过 reparse point 并拒绝越界、非目录或扫描错误；缺失 scope 按零计量；根目录临时文件模式和未忽略的额外 `target*` 目录会使检查失败；`.sisyphus/evidence` 永不由该 guard 自动删除。预算是静态守卫，不是当前占用或发布证据；清理前仍须确认没有消费者并针对精确路径执行可恢复操作。

## 机器人与设备 transport

机器人控制器提供命令范围限制、控制 lease、遥测新鲜度、单调 sequence、故障/急停锁存、watchdog stop 和命令超时。这些是控制安全措施，不是传输安全措施。

当前机器人 TCP transport 以及通用 UDP telemetry transport 没有身份认证、加密、消息签名或网络级抗重放。UDP 不允许配置为机器人执行器命令通道。TCP 写超时、写错误、EOF、不可恢复的读错误或非法超长帧会 poison 当前会话并要求显式重连；普通读超时保留已接收的部分帧，可继续读取。每次 connect 使用新的连接 generation，poison/disconnect 会使旧 generation 失效；旧连接上的在途读即使随后收到完整帧也不能向上层返回数据或污染新连接。这能避免半帧或失效连接被后续命令继续使用，但不能提供传输认证。遥测 sequence 只能在已建立的控制状态内拒绝旧帧，不能证明发送者身份。生产部署必须使用受信网络、认证加密隧道或安全网关，并在独立硬件层保留急停、速度/力矩限位和失效安全控制。

## 嵌入式边界

`linux-embedded` / `minimal` 通过 feature graph 移除 shell、云 provider、TUI、网络工具、进程 sandbox 与 keyring，并收紧默认并发、会话和输出限制。CI 对 `linux-embedded` 使用 AArch64 GNU linker 构建、检查 ELF machine，并执行 5 MiB 二进制门禁；`minimal` 则分别在 Linux x86_64 与 Windows x86_64 上执行 5 MiB 门禁，并额外验证不引入 platform 或 device bridge。

这不是目标设备认证或 HIL 证明，也不验证内核配置、驱动、闪存掉电行为、实时性、热设计或电气安全。参见 [运行时架构中的迁移门禁](docs/CLAW_RUNTIME_ARCHITECTURE.md#9-windowsembedded-linux-迁移路径)。

## Microduck 共享资源候选的保证范围

任务限制由 Rust 运行时校验，OS 服务组由部署者安装并由宿主读取实际限制；配置文件中的内存数值不代表内核已执行。只读诊断没有副作用工具资格，恢复在线准入不恢复旧任务的取消资格。存储待核对时仅提供现有文件的真实诊断，不启动新对话，不用空库伪装正常。数据库与工作线程真正退出前保留资源占额，自动恢复不重放不明非幂等动作。

本机 socket 的身份、权限和进程活性检查用于受信宿主与官方 daemon，假设它们不向其他进程转交 socket；恶意同 UID 程序或 root 不在该进程观测保证范围。机器人 capability、PolicyGate、daemon 会话/租约及人工停止仍分别校验，不以 OS 资源检查替代动作授权。新候选的离线测量也不能证明 RK3566 的实时性、热余量或物理停止效果。
