# Current Status

本文件是当前工作区状态的权威入口；历史审计、checkpoint、性能记录和设计草案不覆盖本文件。

本文件不手工维护"更新时间"、门禁计数或测试/性能数字。证据的解析规则是：

- 当前证据 = `.sisyphus/evidence/` 中 `runStartedUtc` 最新的 `quality-check-*.json`；`stage` 字段决定它覆盖的阶段范围，partial stage 不是全量证据。
- 报告的 `repository.commit` / `repository.dirty` / `repository.cleanStateStable` 决定它能证明什么。`dirty=true` 或 `cleanStateStable=false` 的报告只能作为历史上下文。
- 当前最新干净树全量报告绑定 `3d15e4e`（attest11，`dirty=false`、`cleanStateStable=true`、VERIFIED 100.0）；`6335661`（attest10）与其前的报告为各自绑定提交的历史证据。引用报告结论时必须连带绑定关系。
- 历史基线提交（如 `732ed08`）的提交记录中列出的"已知偏差"只描述**该提交自身**的状态；已被后续提交修复的偏差必须按后续提交的代码与测试判断，不得据历史提交记录推断当前仍有该偏差。

## 当前结论

当前候选采用 Rust 生产后端与 Python 实验、回放和验证层；Go 网关的对照记录保留在历史证据中，候选源码已改为可选 Rust 网关。Microduck 生产宿主只开放健康读取，接管与动作恢复使用固定官方 API 47 的 FakeIo，默认不连接真实设备。

已收口批次按时间序：任务书（2026-11-13）动作 1 能力审计收口（`513ca19`，attest4 干净树 VERIFIED 100.0）；唯一优先修复把 100 请求存储预约缺陷定位到行并落地（`6c233c3`），反例 `storage_reservation_accumulation` 红转绿。容器复跑（2026-11-13）期间修复两处 cfg(unix) 宿主编译盲区（`484379d`、`9ea10e1`），复跑收口登记实验一 14/14、实验二 15/15、实验三 12 PASS + step5 BLOCKED、实验四 load600 决定性判据转绿（`27d1e28`）。执行书（2026-11-14）完成门禁证据身份链修复、实验脚本最小修正与独立交叉审计（attest6 绑定 `46ef279` 干净树 VERIFIED 100.0）。实验二定向四负载共同窗口复测达成满载紧急停止三组全绿，同时发现取消终态缺陷（`405a79a`）。取消链路诊断修复重测（2026-11-14）以 `abf1c46` 修复取消回执与持久化合同矛盾，`ae98bdc` 登记 ok_but_not_persisted 裁决、三轮迭代修复与 fix1 双实验重测独立核验全链。运行时可靠性轮（2026-11-15）完成取消链路收口：`6aee472` 根除快速失败分支伪造 Failed 终态并重查定性丢失通知，`89c780e` 为取消命令在 graph 存储操作锁满时有界重试（exp2-window-fix2 记录的真实根因 database_lock 1/1），exp2-window-fix3 十二判据全绿（两个 SSE 负载均达 cancelled 终态、取消回复均诚实 Ok），exp4 以新冻结 ELF 重贴 load600 标签。

已收口批次按时间序：任务书（2026-11-13）动作 1 能力审计收口（`513ca19`，attest4 干净树 VERIFIED 100.0）；唯一优先修复把 100 请求存储预约缺陷定位到行并落地（`6c233c3`），反例 `storage_reservation_accumulation` 红转绿。容器复跑（2026-11-13）期间修复两处 cfg(unix) 宿主编译盲区（`484379d`、`9ea10e1`），复跑收口登记实验一 14/14、实验二 15/15、实验三 12 PASS + step5 BLOCKED、实验四 load600 决定性判据转绿（`27d1e28`）。执行书（2026-11-14）完成门禁证据身份链修复、实验脚本最小修正与独立交叉审计（attest6 绑定 `46ef279` 干净树 VERIFIED 100.0）。实验二定向四负载共同窗口复测达成满载紧急停止三组全绿，同时发现取消终态缺陷（`405a79a`）。取消链路诊断修复重测（2026-11-14）以 `abf1c46` 修复取消回执与持久化合同矛盾，`ae98bdc` 登记 ok_but_not_persisted 裁决、三轮迭代修复与 fix1 双实验重测独立核验全链。运行时可靠性轮（2026-11-15）完成取消链路收口：`6aee472` 根除快速失败分支伪造 Failed 终态并重查定性丢失通知，`89c780e` 为取消命令在 graph 存储操作锁满时有界重试（exp2-window-fix2 记录的真实根因 database_lock 1/1），exp2-window-fix3 十二判据全绿（两个 SSE 负载均达 cancelled 终态、取消回复均诚实 Ok），exp4 以新冻结 ELF 重贴 load600 标签。并发收口轮（2026-11-18）：`1a4a7a5` 失败终态摘除失权联动红→绿闭环（直达反例 evid-round5-red-direct）+storage 终态尾巴退役（取消/失败每终态滞留 ~2MiB 根因，双命中 exp4 A 类挂账）+审计窗 2s+四组集成红测 33 项（14 绿+19 登记能力缺口）；`1b563ea` 修复 cfg 盲区第 3/4 例；`3b1843d` 部署预备批次（监控探测协议 12 探测点+robotd aarch64+exp3-r5 12 PASS 绑定新 ELF）；redesign 批次四项修正（探针口径/打包启动检查/版本统一/效率三分 228.5s=编译 12+执行 208+等待 8.7，同运行归因去重落地不新增调度器）；`3d15e4e` gui-audit 豁免机制适配；attest11 VERIFIED 100/100 绑定 `3d15e4e`。两项裁决：并发工作流功能验收=完成；具身执行集成验收=未完成（唯一归因=平台准入 max_provider_calls≤2 使多决策链装配被拒，放宽须独立裁决）。

取消回执契约（`abf1c46` 建立，`6aee472` 补全）：`RuntimeFacade::cancel` 的 Ok 回复意味着强制 Cancelling/Cancelled 投影已持久化——cancel_control 在取消 worker 释放生命周期门后有界等待（共享 10 秒截止）；等待超时或通知丢失时按原 request 重查 ledger 定性（记录已推进到 Cancelling/终态且流闩锁干净即视为已提交），盲重试被禁止；重复取消的早接受路径同样落在持久记录与首轮持久化结论上（settle_repeated_cancel），不再无条件 Ok。graph 层对终态竞争的取消拒绝（"cannot be cancelled"/"has no uncertain side effect"）按常量分类落入既有 already-terminal 词汇，所有取消拒绝不再伪造 Failed 终态事件，错误携带 graph 真实原因。

开放工作包与挂账项见"当前明确缺口"，长测准入现状见下节。官方 rootfs 与用户态仿真只证明功能和 ABI，RK3566 的物理周期、温度、媒体并发和停止结果仍须设备实测。Web 和手机端当前交付协议，界面开发继续延后。

## 长测准入现状（阶段四前置）

- 源码门禁绿：绑定 `89c780e` 的最新干净树全量严格门禁通过（VERIFIED 100.0；`6aee472` 亦有同绑定一份）。
- 100 请求存储绿：`6c233c3` 修复后反例红转绿。
- 四批执行书落地（2026-11-16，HEAD 链 9ce3e679→…→51120b6）：①P0 运行时加固——acknowledge_managed 维护/图库闸门 Busy 有界重试（5×100ms，scope 白名单）+千次竞争测试两轮全绿（57/63 竞争全吸收、1000/1000 一致）；失权负例钉死（取消路径现有 fencing 已足零副作用 6.1s 绿；**失败终态摘除路径无失权**登记为下一加固候选）；②具身最小闭环——SkillContract 五件套契约（claw-api skill.rs）+三技能（sitrep/bounded_move/stop-confirm）+skill_run 执行工具（复用 Agent 主循环，恢复计 Recovery 相位）+task_version 时钟+模型异步三门（超时/版本/过期丢弃）；③robotd --sim 兼容——MuJoCo 3.2.6 容器装载（py3.9 上限，4.0.x 成对物理回归 ENV_BLOCKED：需 ≥3.10 + 外部 RL 仓库接触场景），MJCF 结构对照绿（15 njnt=14 policy hinge+free，site 包含关系），守护无体时 IPC 存活实测（回声缺测如实记录）；④治理发布者名单登记 acknowledge_attempt（P0 抽取改名）。exp2-p0r2 十二判据全 PASS（pre_estop 锚点前移修复：基线取负载启动前，0 为合法基线）。- 600 请求绿：load600 决定性判据绿，标签已重贴（2026-11-15）：冻结 ELF 为 `89c780e` 构建（claw sha `8616b6fe…`，含 `6c233c3`+`abf1c46`+`6aee472`+`89c780e`），exp3-89c780e 与 exp4-89c780e 的 ELF sha 逐字一致，旧 11-13 ELF（`14eefcec…`）标签作废。probe_pairing 配对方法学已闭环（2026-11-16）：round1 无数据根因实证为 facade 无条件 5 秒周期维护线程持单槽维护锁、probe 的 ack 闸门获取 fail-closed 撞锁（busy 发生在任何状态变更前，天然可重试）；实验层修复=配对腿外部干扰 busy 一次重试（首试证据留证不覆盖，exp4-cost.sh sha256 `6daabf13…`），exp4-pairfix-89c780e 十判据全绿（本轮零重试命中，干扰为概率性；p99_cost 几何均值 0.9727≤1.05）；生产加固候选（acknowledge_managed 维护闸门有界重试，参照 `89c780e` 先例）登记未实施。
- 并发收口轮落地（2026-11-17，代码提交 `1a4a7a5`）：**失败终态摘除路径失权联动**——failure-marker/Failed 终态落库后、摘除控制块前执行取消路径同一对失权动作（task_budget.cancel+provider_cancel；Cancelled 不重复、Completed ack 不失权），直达反例修复前红（evid-round5-red-direct，facade.rs 失权断言）→修复后绿，补齐四批执行书登记的加固候选；storage 终态尾巴退役（取消/失败运行每终态滞留 ~2MiB 的结算记账根因，双命中 exp4 A 类「终态收缩未生效」挂账）；审计提交窗有界等待 250ms→2s（真实 I/O 方差下 5/150 次落盘 Busy 实测）。四组集成红测 33 项落地（14 绿+19 `#[ignore]` 登记能力缺口：平台准入 max_provider_calls≤2 使具身多决策链装配被拒=**具身执行集成验收未完成的唯一归因**、托管 WAL 无测量后检查点、SSE 事件标识契约等）；全 crate 套件 663 库测+14 集成绿（evid-round5-green）。执行载体：动态并发工作流两度中断如实登记（VS 环境脚本缺陷 Amend 修复续跑、配额 1005 停止后主代理直接收口）。
- ARM64 完整宿主：step5 = BLOCKED。解禁路径认知（2026-11-17 前置核对）：step5 的两个阻塞面（容器无在线 cgroup/swap、无 robotd 在线模型）在真机原生 Linux 天然消失，实机是解禁候选路径——见 `docs/specs/2026-11-17-radxa-zero3w-microduck-preconditions.md`；判定迁移待裁决，BLOCKED 口径不变。
- Linux 资源隔离：BLOCKED——当前 Docker 容器无 cgroup v2 控制器委派，须迁移 Linux VM/原生机。
- 实验二：满载紧急停止共同窗口与停止组达成；exp2-window-fix3 十二判据全绿——两个 SSE 负载均达 cancelled 终态、取消回复均诚实 Ok（`89c780e` 锁重试后收口）。
- 调度与看护：待执行。
- 授权点 2（24 小时挂机长测启动时机）等待用户确认。

## 当前质量证据与体积规则

- 2026-10-05 的历史完整报告在本地证据中使用 `quality-check-20261005-002652763-cada699d5704413ea65dacda5c604de2` 作为 Markdown 和 JSON 的文件名。它绑定的是更早的 HEAD `f0a74e708bbd822b84a6777207263e6f5bf88ada`，初始 `dirty=false`，但门禁结束时工作树已变脏，`cleanStateStable=false`，因此其 `status` 为 `UNVERIFIED`、`score` 为 `null`。该报告与本文件提到的所有更早 `VERIFIED` 报告都只能作为历史上下文；不得用它或它们覆盖当前状态。
- root-hygiene 只维护静态预算，不在本文件记录会随构建变化的占用快照：`target` 7,168 MiB、`.tmp` 1,024 MiB、`crates/claw-gui/node_modules` 512 MiB、`crates/claw-gui/dist` 64 MiB、`.sisyphus/evidence` 64 MiB，managed total 8,192 MiB。前五项是生成/临时 scope；logs、memory、output、audit、checkpoint、backup、recovery/quarantine 等运行时受保护状态不计入。
- 历史失败报告、文档对齐重跑以及全部 `status=VERIFIED` 的历史报告仍保留在 `.sisyphus/evidence/`，但**产物本身没有历史标记**：报告 JSON 无 `historical`/`archived` 字段，`.md` 报告头也没有标记，该目录没有索引或 manifest。历史性只由本文件的这句散文声明。历史报告中的 GUI、shell 或计数摘要不得当作当前状态；`status=VERIFIED` 只对报告自身绑定的那个 HEAD 有效。
- governance 现在还包含 `scripts/check-release-metadata.ps1`：它校验 Rust workspace 的版本/repository 元数据，并对齐 GUI `package.json`、`package-lock.json` 与 Tauri 配置，同时检查根 `LICENSE`、NSIS 打包契约、release-candidate workflow 和 SBOM 工具固定版本；这些是门禁输入检查，不构成外部发布证据。
- 当前候选已加入根目录 MIT `LICENSE`、`scripts/generate-release-compliance.ps1`（固定 cargo-cyclonedx 0.5.9、cyclonedx-npm 6.0.0、cargo-about 0.9.1，工具需预装或缓存）以及手动触发的 `.github/workflows/release-candidate.yml`。workflow 要求同提交 CI `quality_run_id`，定义 unsigned Windows x64 NSIS 构建和 install/start/terminate/uninstall smoke，并只上传未发布 bundle；当前真实 CI、workflow、NSIS smoke、WebView2 原生运行时验证、签名、SBOM/许可证 generator 和 HIL 均未执行，因而没有当前生成的 SBOM/许可证、安装包、签名或 HIL evidence。候选预算仍由脚本守卫：CLI 10/5 MiB、NSIS 64 MiB、合规材料 16 MiB、总包 128 MiB。

root-hygiene 的安全清单与 [`docs/DEV.md`](DEV.md) 保持一致：canonical root 及父路径不能是 reparse point；managed scope 必须解析在 root 内；扫描跳过 reparse point，越界、非目录和扫描错误 fail closed；缺失 scope 按零计量；根目录临时文件模式和未忽略的额外 `target*` 目录会失败；`.sisyphus/evidence` 只计量、不自动清理。预算是守卫，不是当前占用或发布证据。

## 本阶段已完成

- `CommandRequest`、`RuntimeEvent`、`RunSnapshot` 和生命周期枚举已扩展为 CLI/TUI/GUI 共用契约。
- `RuntimeController` 的 lease 计数和 bounded drain 已接入 `RuntimeFacade`；活跃请求继续持有原 snapshot。
- SQLite 增加 Agent profile、Thread 默认 Agent、request/run lifecycle、ACK/recovery 字段和按 sequence 的 runtime event ledger，并保留旧数据迁移兼容。
- GUI/TUI 的对话入口通过 `RuntimeFacade.start`；Tauri 新 UI 使用 `start_run`，旧 `stream_message` 仅保留兼容。确认和取消操作原始 `run_id`；React reducer 使用 canonical `runtime-event` 并在 sequence 缺口时请求 run snapshot。
- GUI 增加 Run Center、真实 Agent projection、生命周期健康 projection；Processes 面板直接展示 RuntimeFacade 的活跃 durable run，并返回真实 capacity/used/available/rejected_total，避免本地 task store。
- GUI Agents 面板支持真实的暂停、恢复、软归档和带 `agent_id` 覆盖的 durable task dispatch；派发结果统一回到 Run Center 的 event/sequence/confirmation/recovery/ACK 闭环。
- GUI Thread 的默认 Agent 选择会持久化；请求未覆盖 Agent 时从 Thread 绑定解析。
- TUI 的聊天确认/恢复不再重新 lease Agent 或重新调用 `process_with_trace`，只转发到原始 facade run。
- CLI `Chat` 已移除旧的本地 Agent/confirmation/request ledger 路径，改为通过 `RuntimeFacade`、canonical `runtime-event`、run snapshot compensation 和 durable ACK 工作；CLI/TUI/GUI 的请求身份与终态语义现在一致。
- Agent 在无可见工具且配置启用 `agent.stream` 时使用 Provider 原生文本流，真实 token 通过 durable event bridge 进入 GUI/TUI/CLI；带工具请求继续使用 GraphRunner 保护的非流式路径，避免伪流式或丢失工具恢复边界。
- TUI 的手工工具、模型切换、内存操作和取消路径也已接入 RuntimeFacade；仅测试/兼容壳保留旧 kernel fallback。
- GUI 工具目录、策略、schema、执行、确认和取消统一通过 RuntimeFacade；Worktree 文件图标不再由后端返回 emoji。
- GUI 的 Thread/History、Memory、Context、Debug、配置快照和诊断查询已统一经 RuntimeFacade；`AppState` 字段不再直接持有 `RuntimeServices`（只有 `facade` 字段）。**这是已知的边界开口**：命令层仍可经 `state.facade.services()` 取到 `&Arc<RuntimeServices>`（`RuntimeFacade::services` 是 `pub`，`crates/claw-runtime/src/facade.rs`），当前调用点集中在 `crates/claw-gui/src-tauri/src/commands/processes.rs`（调用点数会随代码变动，本文件不固定它；核对方式见 `rg -n "services\(\)" -g '*.rs'`）。尚未做到展示层无法触达 `RuntimeServices`。
- Provider-only run 的取消先进入 `Cancelling`，由原始 agent task 返回后再写入 `Cancelled`，不会把 GraphRunner 的 `not found` 误报为终态。
- 深色开发工具视觉语言、Lucide 图标、focus、触控目标、状态播报、ErrorBoundary 和 reduced-motion 约束已应用到新增/修改的 GUI 交互。
- GUI 移动端改为可关闭的 overlay navigation，桌面端保留可折叠 sidebar；导航选择会关闭 drawer，Escape/遮罩关闭会恢复触发按钮焦点。
- App 增加 skip link、主内容 focus transfer、移动端标题栏、滚动锁定和无 Tauri 预览环境的 `Unavailable` 降级。
- 新增 `scripts/check-ui-ux.ps1` 与 `docs/UI_UX_SCORECARD.md`，将自适应布局、焦点、状态、事件归约、motion 和触控目标纳入可重复评分闭环。
- Runtime 增加确定性的 `intelligence` 策略层：分层记忆选择、按模型能力拼接 prompt、自适应上下文压缩，以及带 `review_required` 的反思学习候选；不自动修改代码、权限或工具策略。
- Runtime 增加 `AgentToolProfile`、`PluginManifest` 和 protected core policy：Agent 可按 allow-list/deny-list 裁剪 provider-visible 工具与宿主注册扩展，执行入口再次 fail-closed 校验；插件不能同名替换 builtin，也不能申请 RuntimeController、PolicyGate、GraphRunner、checkpoint、audit、recovery 或配置存储。
- Provider 契约增加显式 `ProviderCapabilities`：OpenAI、Anthropic、Ollama 的工具 schema 会进入真实请求；OpenAI/Anthropic 模型列表通过服务端 discovery 获取；Anthropic 携带工具的流式路径 fail-closed 返回 `ClawError::Provider(...)`（`crates/claw-providers/src/anthropic.rs`），不再静默丢弃 tool-use 事件；对应的能力侧声明是 `ProviderCapabilityReason::AnthropicStreamingToolCallsUnavailable`（`crates/claw-api/src/provider.rs`），它不是 `ClawError` 变体——`ClawError` 没有 `Unavailable` 变体；Ollama 服务不可用时不再返回硬编码模型。
- Provider 路由优先匹配显式 custom/provider 配置与 `api_format`，再使用旧模型前缀兼容路径；OpenAI-compatible 自定义 endpoint 不会仅因模型名不以 `gpt` 开头而被误送到 Ollama。
- Runtime 增加确定性的 ECC（Evidence–Correction–Closure）闭环：终态响应记录质量信号、受约束修正、验证阶段和稳定 fingerprint；反思学习候选携带闭环证据，恢复问题只升级人工处理，不修改 provider、权限、工具 profile 或源码。
- Runtime 增加 durable governance gate：prompt、model、permission、plugin、source 和 workspace rule 只能先进入 `governance_changes` 提案 ledger；人工 reviewer 批准、前后 fingerprint 匹配和审计记录齐全后才能应用。模型切换仍由 RuntimeController 原子激活，Agent tool profile 仅影响新 lease，ECC 审批不会越权代替治理审批。

## 当前明确缺口

- Robot contract now has backward-compatible Legacy/Auto defaults, shared assurance/protocol/operating-state diagnostics, a bounded V2 envelope/ACK path, trusted runtime/action fingerprints, a deterministic conservative SafetyEnvelope, and a fixed-capacity safety-action lane selected from argument-sensitive tool semantics. GUI robot status is an optional backend projection and does not invent a healthy state. Guarded production motion remains `ROBOT_DEPLOYMENT_BLOCKED / HIL_UNVERIFIED` until protective stop is confirmed by `SafeState` across watchdog/shutdown paths, Rust integration gates pass, and device-matched HIL evidence exists.
- `RuntimeFacade.resume/cancel` 已能从 durable request 按 snapshot fingerprint 重建 in-memory Agent control；新增测试覆盖 WaitingConfirmation 与 Committed/ACK 的进程重建、sequence、fingerprint 和 provider 调用次数。RecoveryRequired/Uncertain 的 facade 级重启证据仍需补齐。
- Agent registry 已持久化 identity/status/model 与工具 profile；新 run 的 profile、sampling、timeout、retry 和容量配置由 RuntimeController 快照兑现，容量变更标记为 restart-required。
- TUI 仍保留部分历史 presentation 字段和测试兼容 builder；生产聊天、工具、模型、内存和取消路径已走 facade。
- GUI Worktree 仍是独立的只读文件系统 projection；其写操作未授权时返回明确拒绝，不持有 RuntimeServices 事实副本。
- 归档快照仍主要依托 session archive/checkpoint；thread tombstone、摘要、audit 引用和最小恢复清单的独立 schema 尚未完成。
- 关闭流程已有 quiesce、lease drain、取消和 services flush；shutdown 期间的 ACK 语义已实现（`crates/claw-runtime/src/facade.rs` 计算 `ack_required`、持久化并写回 snapshot），且 `crates/claw-runtime/tests/runtime_services.rs` 的跨进程测试覆盖 `RecoveryRequired` run 的重建、以及 resume 对 recovery run 必须被拒绝。仍缺端到端覆盖的是 GUI 侧的 shutdown projection —— 目前没有对应的 GUI 测试。独立 recovery manifest schema 尚不存在（全仓无该符号）；不确定副作用当前由 graph action record 的 `Uncertain` phase 与 `pending_action` 承载。
- evidence 目录中标记为 `VERIFIED` 的本地报告仅是其各自绑定提交的历史证据；最新干净树全量门禁绑定 `89c780e`（见上文），仍不能据此宣称外部发布、签名、SBOM、NSIS smoke、WebView2 原生运行时验证或 HIL 完成。最新 VERIFIED 报告的分项事实（2026-11-15 复算）：2 个 Fail 均为 `Required=false` 的 hardware 契约步（microduck-health/microduck-action-recovery，unix-only 测试在 Windows 编译为 0 tests，属设备/服务器发布范围而非 Rust 回归）；6 个 NotRun 均为 `Required=false` 的 quick/core 步（`all` 阶段序不含 quick/core，其内容已被 workspace 段覆盖）；两者均不影响 VERIFIED 判定，但发布声明必须分项表述，不得以总分替代。
- 真实 Provider、原生 Tauri event bridge 的人工交互、屏幕阅读器、对比度人工审查和硬件 HIL 仍需独立证据，不能由静态 UI scorecard 或启动烟测代替。
- 分层记忆和自进化候选当前复用既有 Memory API 与 metadata 标签；程序性候选的人工审核、批准后 skill 发布和跨会话效果评估仍未形成独立 durable ledger。
- Provider 已接通请求级文本、图片 URL 和图片 base64 的统一输入契约：OpenAI-compatible 与 Anthropic 映射两种图片格式，Ollama 仅接受 base64（远程 URL 明确 `Unavailable`）。输入会写入 durable request/checkpoint 并参与上下文预算；GUI composer 现在支持受限图片选择、8 张/8 MiB 预算校验、双语附件状态和 `start_multimodal_run` 事件链。真实厂商 endpoint 仍需独立 smoke/conformance 证据，wiremock 不能替代线上协议验证；structured output 与 Anthropic streaming tool calls 仍不可用。
- ECC 当前是确定性运行时策略和可审查 memory candidate：候选先以 `review_required` 标签写入并从 recall 排除，人工审批通过 facade 后才转为 `approved_candidate`；它仍不是自动批准/发布系统，效果回测和跨请求闭环指标尚未接入。
- 高风险治理当前已形成 proposal/review/apply ledger 与 fail-closed runtime path；源码、规则和通用 prompt 的自动候选生产者尚未接入独立生成器，默认仍只能由宿主显式创建提案。
- TUI 新增 `:agent [id]` 选择下一次请求的 Agent 并通过 RuntimeFacade 校验；目前仍是轻量显式选择，不提供未经持久化配额与优先级的后台自动调度。
- GUI 模型选择和 Agent 工具 profile 变更已接入原生确认、durable proposal 与 reviewer；Debug 面板提供待处理治理提案的批准/拒绝入口。**fingerprint apply 这一段尚未接通**：`apply_model_change` / `apply_agent_tool_profile` 已注册为 Tauri 命令，但没有任何宿主调用它们，且 durable 提案只存指纹、不存候选，因此当前治理链止于 `Approved`，任何已批准的提案都不会真正生效。
- 取消链路开放工作包已收口（2026-11-15，`6aee472`+`89c780e`）：sse-1 快速失败分支根因实证为 graph 存储单槽操作锁在满载下被持续写入占用（exp2-window-fix2 原始回复逐字记录 database_lock 1/1），修复=终态竞争拒绝按常量分类落入 already-terminal 词汇且不伪造 Failed 终态、Err 路径排空持久化 waiter、丢失通知按账本重查定性、重复取消早接受落于持久事实、取消命令锁满有界重试。新挂账：取消租约沉降竞争（worker 终态停止移除 control 与 agent 控制器租约释放竞争，shutdown 租约排空可超时，测试按 9718 先例收尾）；门禁政策记账张力（VERIFIED 报告内含 Required=false 的 2 Fail 硬件契约步与 6 NotRun quick/core 步，政策文本与判定逻辑表述不一致，属 quality-check.ps1 表述澄清项）。
- 实验四 load600 标签已重贴（2026-11-15）：新冻结 ARM64 claw sha `8616b6fe…`（含 `6c233c3`+`abf1c46`+`6aee472`+`89c780e`），exp4-89c780e 判据 7 PASS + 3 RED（红全部为 probe_pairing* round1 fail-closed）；load600 决定性判据 PASS（两角色 600/600、守恒四项全 holds、p99 438324/340438us）。**配对方法学闭环（2026-11-16）**：根因=facade 5 秒周期维护线程与 probe ack 的单槽维护闸门竞争（非时序方差），实验层重试修复后 exp4-pairfix-89c780e 十判据全绿（p99_cost 0.9727、rss/cpu/threads 增量成本全在阈值内、本轮零重试）；生产加固候选（ack 闸门有界重试）登记未实施；load600-candidate-obs.jsonl 0 字节与末尾 ConnectionRefused 为取态失败非数据腿失败（timeline 601 行完整、600/600、p99 与判据行一致），已如实登记。

## 本轮运行时优化

- 运行时新增有界诊断日志管线：可配置日志目录、30 天默认保留、清理间隔和队列容量；单写线程按日期写入精确命名的 JSONL，队列满时丢弃并计数，不阻塞请求；`audit.jsonl`、checkpoint、backup 和 recovery 文件永不由该策略删除。
- GUI Tauri 不再初始化终端格式化输出，改由共享 Runtime 日志管理器接收结构化 tracing 事件；Debug projection 可读取近期诊断日志、日志队列健康与备份校验状态。
- SQLite memory 默认连接池从 10 收敛到 4，并统一 busy timeout 与 1..8 的硬上限；TaskPool 移除没有查询者的全局任务索引，保留有界优先级队列、取消和延迟指标，降低每次提交的锁与 Arc 开销。
- Recovery projection 暴露 checkpoint/memory 最近备份数量、最新校验摘要和 `latest_verified`；恢复仍使用 checksum、quarantine 和 SQLite quick check，失败不覆盖原始数据库。
- Runtime admission 现在同时受 run semaphore 与 durable `runtime.max_outstanding_runs`（默认 256）约束；终态墓碑按 30 天/10,000 条双限维护，ACK 只保留紧凑 receipt，非终态 operator backlog 不自动删除。
- Runtime event token 采用 64 KiB/4 KiB/16 ms 有界 volatile accumulator，token chunk 不写 SQLite；生命周期事件仍 persist-before-publish，sequence gap 通过 snapshot resync。
- Ollama 配置拥有独立 `OllamaProviderConfig`：缺省 `api_format` 保持 native `/api/chat`，显式 `openai` 走兼容 endpoint；retry wrapper 暴露 logical/physical/stream setup 只读指标。
- Audit logger 支持 64 MiB 分段、180 天/1 GiB 双限和 manifest；达到上限且旧段无法删除时 fail-closed 拒绝继续执行。

## 已验证的局部结果

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo check -p claw-api -p claw-runtime -p claw-gui --all-targets`
- `cargo check --features tui`
- `cargo test --locked -p claw-runtime --lib`
- `npm ci --ignore-scripts`
- `npm run typecheck`
- `npm run lint`
- `npm test -- --run`
- `npm run build`
- `pwsh -NoProfile -File scripts/check-ui-ux.ps1 -Root .`
- `cargo test --locked -p claw-tui --lib`
- 历史完整本地质量证据：`.sisyphus/evidence/` 中标记 `VERIFIED` 的 Markdown/JSON 报告；其得分、门禁计数、commit、锁哈希和日志 SHA-256 只能从该报告自身的 JSON 读取，不能代表当前工作树，也不得手工复制到本文件。
- targeted shell fail-closed 证据：`cargo test --locked -p claw-tools --features shell --lib test_windows_fail_closed_for_posix_injection_shapes` 通过；security anti-regression 证据：`cargo test --locked -p claw --test anti_regression_test security` 通过。
- GUI `npm ci --ignore-scripts`、`npm run typecheck`、`npm run lint`、`npm test -- --run`、`npm run build`
- `cargo test --locked -p claw-runtime --all-targets` 与 `cargo clippy -p claw-runtime --all-targets -- -D warnings`
- 本轮 `cargo fmt --all -- --check`、`cargo check --locked --workspace --all-targets`、`cargo clippy --locked --workspace --all-targets -- -D warnings` 与 `cargo test --locked --workspace` 曾通过；runtime facade/session、GUI store、Provider contract、audit chain 和 admission stress 的定向回归也曾通过。以上是当时工作树未收口时的局部基线；此后已在干净树重跑全量严格门禁（最新绑定 `89c780e`，见"当前结论"），当前证据以本文件头部解析规则所指的最新报告为准。
- 历史 PASS 的 dirty-tree targeted `-RobotSimulation` run（报告时间戳 `2026-09-10T16:31:41Z`，HEAD `a43f1b76…`，dirty=true）已生成 `stress-test-20260910-163141537-85f66b876db74a82a6d9e34723237fe5.md`：8,448 条 mock transport 命令全部 `Applied`，普通/safety 峰值为 4/1，物理动作 256 次，permit 泄漏和 safety starvation 均为 0。evidence 目录中时间戳更新的 `stress-test-*.md` 为 `status: FAIL` 的负向运行，不构成更新的正面证据。该结果只证明 `ExecutionKernel → ToolRegistry → RobotTool → RobotController` 软件子路径；`simulation_host_latency_*` 不代表停止时间或 HIL。Busy/replay、GUI/store ring 和 SQLite token/raw-telemetry 仍由各自 targeted tests 证明，不合成延迟、容量或 HIL 数字。
- 当前候选没有绑定同一提交的原生 Windows Tauri 启动/窗口交互证据；旧日志或静态 UI scorecard 不能替代该人工/原生证据。
- 历史完整质量报告保存在 `.sisyphus/evidence/`，并绑定其各自执行时的 HEAD、锁文件 hash 和 dirty 状态；这些报告不覆盖后续提交的状态。新文档或代码变更后必须重新生成适用 evidence。

诊断日志当前按保留策略清理普通 `claw-diagnostic-YYYY-MM-DD.jsonl`；审计链按分段 manifest 与双限策略轮转，失败时 fail-closed。历史 GUI、治理、恢复、profile、hardware、maintainability 和 UI scorecard 结果只作追溯，当前门禁状态必须读取同提交生成的 evidence。原生 Tauri、真实 Provider、日志写入/关闭 flush 持久化和人工可访问性审查仍需独立证据。

## 下一步

1. 实机综合运行评估（Radxa Zero 3W × Microduck）：前置条件核对已完成（`docs/specs/2026-11-17-radxa-zero3w-microduck-preconditions.md`，代码提交链 `1a4a7a5`→`9dc822c`），待用户裁决：部署拓扑（同机全载/robotd 在机/宿主在机）、Radxa RAM 档位、舵机套件身份与标定（官方 Dynamixel 或飞特 HD1910——后者全仓零记录）、daemon 版本策略、microduck_agent 补丁 --fake 限制移除的审批节奏（独立审查/控制环评估/设备 ACL/匹配 HIL 四条件）。实机同时是 QEMU step5 与长测环境（原生机 cgroup v2）的解禁候选路径；授权点 2 仍单独约束 24h 长测启动时机。
2. 等待用户确认授权点 2（24 小时挂机长测启动时机）；确认后按"长测准入现状"推进阶段四。调度与看护项待执行；ARM64 完整宿主 step5 与 Linux 资源隔离两个 BLOCKED 项须先迁移到具备 cgroup v2 控制器委派的环境（Linux VM/原生机——Radxa 实机为候选）。
2. 定位并修复 sse-1 快速失败分支背后的事件 worker 停转根因（undetermined，见"当前明确缺口"）。
3. 实验三重建冻结二进制后，重贴实验四 load600 的 ELF 标签（见"长测准入现状"注记）。
4. 为 durable `RecoveryRequired`/`Uncertain` run 增加 facade 级重启 control 重建与原始 run resume/cancel 证据，并将关闭 drain、ACK 和 recovery manifest 纳入集成测试。
5. 在不自动删除用户数据的前提下，人工归档重复质量目录；运行压力和完整门禁时复用仓库外的共享 Cargo target，并先执行 evidence 容量预检，不记录动态 target 占用快照。
