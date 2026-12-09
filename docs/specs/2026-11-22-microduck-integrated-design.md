# Microduck 集成运行时设计与验证（2026-11-22；2026-11-29 收口设计更新）

本文将现有实现、剩余缺口和框架比较收敛为后续实施设计。它不是全部功能通过或发布资格声明。实施清单与历史证据继续保留在 [Microduck TODO](D:/Destop/test/fsq-claw/docs/specs/2026-11-19-microduck-runtime-todo.md)，不复制另一套完成状态。

基线 HEAD 为 `d7e1fdb217da165bfb1cc8a330582e8a42e33036`，工作区存在用户的 staged、unstaged、untracked 和 deleted 改动。当前候选为 `UNVERIFIED`。另一写入者负责 `deploy/`、`src/host.rs`、`src/host/provider.rs` 与 `crates/claw-runtime/src/restart.rs`，本批只读核对这些路径。人工工具、旧调度收敛和六文件记忆修复已按各自提案批准并应用；批准不扩展到后续候选，不切换真实数据，不自动提交或发布。

本次把剩余功能、接口、测试、资源和升级机制作为一套设计冻结，再按依赖串行实现。实施状态只在 [Microduck TODO](2026-11-19-microduck-runtime-todo.md) 维护；本文件规定职责、契约和退出条件。2026-11-26重整第11、12节并核对第7节应用事实，新增30请求ACK/沉降、注册前失败许可复用及默认4096窗口视觉裁决；最新板端输入见 [第二轮负载与重启记录](../../.sisyphus/evidence/npu-20261123/full-load-20261126b/ANALYSIS.md)。最新软件证据引用 [本批汇总](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/scope-validation.json)，板端事实引用 [TEST-REPORT.md](../../.sisyphus/evidence/full-stack-20261122/TEST-REPORT.md)。板端产物没有完整输入等价证明，不能把主线回归通过转记为板端问题已关闭。

用户已于 2026-11-29 明确恢复媒体 GC，并要求所有任务由执行与独立验证子代理配对推进。旧拒绝和冻结候选保留历史归属；本批基于当前源码复现、修复分页公平性及图/请求/媒体生命周期，并验证保护、水位和删除/恢复窗口。实施和测试状态只在原 TODO 与共享契约登记，不能用旧候选结果代替当前后像验收。

## 1. 目标、场景与验收范围

目标是让同一运行时完成任务输入、观测、技能、动作反馈、结果判定、记忆与恢复，所有资源有界，所有入口使用同一权限和持久事实。首轮完成无 GUI 的软件闭环；公共 API 的全部消费者与既有 GUI 门仍须验证。

| 场景 | 首轮交付 | 进一步能力与前置条件 |
| --- | --- | --- |
| 固定位置巡检 | 健康查询、有来源的观测、有限检查、关键帧、结果与异常报告 | 视觉异常识别需真实观测工具、标注夹具及明确错误率；健康 ACK 不能代替环境判定 |
| 受限运动与停止 | opt-in 意图、原确认、匹配写入、新观测、停止意图与未知物理状态的明确报告 | 到达、避障、平衡和静止判定需相应传感器、坐标/校准与控制保证 |
| 人工介入与重启 | 原请求去重、确认、取消、ACK、原 run 恢复、未决动作隔离 | 未知设备状态只允许观测与经核验的停止/恢复，不自动重发运动 |
| 持久视觉与记忆 | 有界媒体引用、关键事件摘要、来源检索、备份和保守回收 | 训练数据导出是独立适配；失败记录不直接修改技能或策略 |
| 导航或接触操作 | 首轮保持明确不可用 | 按实际任务引入定位/导航或动作模型；需模拟场景与独立真机验收 |

不把模型回答、协议接受、graph 结束或模拟器启动作为物理任务成功。真机运动、移除 `--fake`、HIL、24 小时长测、常驻 VLA 与训练流水线保持独立验收。

## 2. Skill 与设计纪律

工程实施使用 [karpathy-guidelines](C:/Users/32806/.agents/skills/karpathy-guidelines/SKILL.md) 与 [Ponytail full](C:/Users/32806/.codex/plugins/cache/ponytail/ponytail/5.3.3/skills/ponytail/SKILL.md)：先确定根因、调用者和反例，再复用共享实现；不增加第二套任务、权限、预算、媒体或调试数据库。

另已核对用户指定的 [poteto-mode](https://github.com/cursor/plugins/blob/main/pstack/skills/poteto-mode/SKILL.md) 与三条具体原则。[Test Behavior, Not Implementation](https://github.com/cursor/plugins/blob/main/pstack/skills/principle-test-behavior-not-implementation/SKILL.md) 要求用可观察行为和独立期望值判断测试；本批验证归属结果与真实跨进程状态。[Fix Root Causes](https://github.com/cursor/plugins/blob/main/pstack/skills/principle-fix-root-causes/SKILL.md) 促使本批在子输出源修复日志混入，而非继续叠加归属猜测。[Sequence work into verifiable units](https://github.com/cursor/plugins/blob/main/pstack/skills/principle-sequence-verifiable-units/SKILL.md) 对应下文六个批次与每批退出条件。外部操作、代理、模型和提交规则仍以本仓库与用户授权为准。

产品技能仍使用 `SkillTemplate`、`SkillExecution`、`SkillExecutableStep` 和 `SkillPredicate`。技能是受约束的数据与提示资产：

- 可执行技能必须同时声明输入、允许工具、实际 capability、固定步骤、有限判据、失败与取消语义，并带回归场景。
- 指导型技能没有执行定义时明确不可执行。空步骤不得成为成功入口。
- 参数仅来自常量、已声明输入或前序结构化字段；缺失、错误或被裁剪的字段拒绝，不增加脚本、表达式执行或通用工作流 DSL。
- 技能 fingerprint 用于计划变化检测；工具来源和权限由宿主核验，数据文件不能自行授予权限。
- 首次执行前冻结完整计划和参数；模板更新仅影响后续 lease。确认、重启或恢复不能重新解释用户请求。
- `structured` 与 `concise` 只改变既有技能提示投影，执行计划、预算和安全检查相同。相关 prompt/config 修改仍需定向审批。
- 技能失败保留 `ToolOutput.is_error` 和结构化中断。自由模型的只读纠错与固定技能的失败终结分别验收；旧 ignored 的实际执行及原混合压力失败以 Microduck TODO 的“当前收口状态”为准，不用历史数量代表当前缺口。

实施还使用 [Stop That Shit](C:/Users/32806/.codex/plugins/cache/stop-that-shit/stop-that-shit/0.2.5/skills/stop-that-shit/SKILL.md) 约束新增机制与重复验证：每项扩展必须关闭具体功能或恢复缺口，已有效的同输入证据直接引用。GUI消费者的错误/恢复/等待交互按 [ui-ux-pro-max](C:/Users/32806/.agents/skills/ui-ux-pro-max/SKILL.md) 的反馈、焦点和可访问性规则验收；本轮只规划，没有声称渲染验证。

## 3. 组件职责与依赖方向

| 组件 | 唯一职责 | 扩展边界 |
| --- | --- | --- |
| `RuntimeFacade` / `RuntimeController` | 请求去重、准入、lease、权限快照、确认、取消、ACK 与对外投影 | CLI/HTTP/TUI/GUI 和人工工具共用；宿主不创建另一个 Agent 或安全执行器 |
| `Agent` / `SkillRunTool` | 原预算内的模型决策或显式执行、冻结技能、消息与 checkpoint | 显式技能和人工单工具零 provider；不读取当前配置替代原快照 |
| `GraphRunner` / `ExecutionKernel` | 持久动作、policy、工具身份、执行、取消和不确定副作用恢复 | 副作用前 durable Prepared；不确定非幂等动作不自动重试 |
| `RuntimeServices` / `MediaStore` / Session / Memory | 装配、唯一存储、引用、备份、维护、检索和资源计量 | 使用现有 SQLite/FTS5、MemoryRouter 与维护 worker；不增加常驻扫描线程 |
| robotd / 设备 HAL | 设备与校准、控制周期、运动平滑、硬件读写、停止和设备故障处理 | 高频连续控制由控制层承担；LLM 不逐脉冲控制机器人 |
| 可选感知/策略适配 | 返回有来源、时效、大小限制的观测事实或动作建议 | 注册到原 ToolRegistry；不能持有 controller、policy、checkpoint 或恢复组件 |

现有共享组件保持同一依赖方向。是否拆文件或抽取 helper 由真实重复、所有权或测试边界决定，不以设计图为由新增层。

## 4. 统一执行与人工工具接口

### 已有路径与缺口

显式技能与人工单工具已进入原 facade 请求及 Agent 执行。`start_tool`、owned `tool_outcome`、持久单工具模式与原消费者已接通，旧 `dispatch_tool`、`dispatch_tool_for_agent`、`resume_tool`、`cancel_tool` 的生产调用已删除。旧无 owner 失败是修复基线；r3 的原八轮满载急停已通过，期限、普通负载与零泄漏断言保持。该结果只证明离线软件行为，不证明真机停止时间。

旧 `Agent::execute_scheduled_tool` 默认新预算与随机身份路径已由获批的旧调度候选删除。临时 Chat FIFO 保留；缺持久请求身份的 Tool/Memory 及宿主绑定旧队列明确拒绝。Linux 34 项、Windows 原七项与 26 项集成回归分别登记，不能相加为一套独立覆盖。2026-11-24历史核对到 `graph.rs` 的七处 `Interrupt::ExternalInput` 误用和普通Execution展平；这些状态传播已由获批r24修复应用，原确认/预算/沉降后验保持。剩余是有明确字段及位置的真实补充输入，不能从调度或r24通过推导已接通。

共享 provider 返回边界已按 `provider-response-proposal.md` 的定向批准拒绝没有有效正文且没有工具调用的 chat，以及完成但没有正文的 stream。检查在原 worker、依赖和终态收尾后执行，不额外调用模型；纯工具调用仍合法。反思 provider 的空 critique 明确失败，后续获批的空 `REVISED:` 修复保留原正文，合法多行改写和最终正文/ACK/重放继续验证。已持久化的历史空回复不重写、不自动执行，新板端结果须由部署所有者重建后复验。

### 人工单工具批次

具体接口和反例沿用 r2；29 文件范围由 [人工工具提案 r3](D:/Destop/test/fsq-claw/.sisyphus/evidence/microduck-integrated-20261119/validation/20261121-direct-tool-design/proposal-r3.md) 冻结，批准指纹为 `B6868CB7F873EE637C61EF17402F047A71C581E009C36AA84F8045E3251689DE`。实现、当前输入与验收进度见 [r3 实施证据](D:/Destop/test/fsq-claw/.sisyphus/evidence/microduck-integrated-20261119/validation/20261122-direct-tool-implementation/)。后续设计不得套用本次批准。

- 增加 `RuntimeFacade::start_tool(request, tool_call)`，复用原根请求和 `RuntimeLease::bind_agent`；不新增 HTTP 路由或第二张任务表。
- 输入为自由对话、显式技能或人工单工具之一。模式混合、空/超限身份、未知工具、非法 JSON/参数及禁用 profile 在 claim 和 I/O 前拒绝。
- ActionKind 来自宿主注册工具，不能由请求伪造。每个根请求仅创建一次预算；子 graph/技能继承 owner、快照、期限、取消和计数。
- 稳定父 run 与子 action 保持原存储身份。参数、工具名、调用 ID 或媒体内容变化必须冲突；同一请求仅重放已提交结果。
- 人工工具使用原 pending ToolCall、消息原子组和 checkpoint，成功/失败报告从真实 ToolOutput 生成；选择、反思、报告及恢复的 provider 调用均为零。
- `tool_outcome(parent_run_id)` 只读取原 owner 的结果；保留真实 metrics 与中断，旧记录缺测量时返回不可用或 Recovered，不补零、不重跑。
- GUI/TUI 保留真实父身份，用原确认/取消/事件/ACK 操作。实际取得结果后才 ACK；断连不得隐式消费恢复资格。

### 调度与等待输入批次

调度收敛不再重复实现。剩余等待输入先冻结各类中断的语义，再扩展原 facade 续跑边界：确认、补充输入、仍在运行和需要恢复不能共用一个 `approved` 布尔。补充输入保留原 run、owner、计划、快照、期限与预算；输入序号和摘要参与去重。等待不刷新 35 秒任务期限；过期后只允许读取/对账，新的任务由操作者明确提交。具体接口与反例见第 11 节，不顺带改变模型路由或长期调度策略。

图中断 r24 已按十八文件定向批准并精确应用，见[本批提案](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/graph-interruption-proposal-r24.md)。原 owner、预算、冻结计划、确认身份和实际工作沉降仍由共享运行路径检查。上下文十文件候选随后批准应用，手动压缩沿原 Session 条件提交；两平台各 50 项应用后合批通过。历史 r5/r6/r9/r22 失败及隔离结果继续保留，当前资格与未决项以原 TODO 为准。有限补充输入仍是独立未接通能力，不能由图中断回归通过推断可用。

## 5. 物理读写、停止与恢复

设备绑定、daemon session、action identity 与 observation sequence 分别核对。宿主规范化端点仅证明离线绑定；真机还需匹配设备、固件、校准和访问控制。

| 状态 | 观测 | 普通写入 | 受信停止 |
| --- | --- | --- | --- |
| 无未决物理动作 | 原权限/预算内允许 | 原写槽与全部检查通过后允许 | 独立有界许可与全部检查通过后允许 |
| 普通运动 Prepared/Uncertain | 不占普通写槽，仍检查来源与时效 | 阻断，不能用新请求抹掉原记录 | 独立执行，不能覆盖原运动身份 |
| 停止 Prepared/Uncertain | 允许核对状态 | 阻断；取得许可后发送前仍复查 | 不自动重发；按原身份查询/人工恢复 |
| 关闭、存储不确定或缺原上下文 | 按既有只读诊断边界 | 拒绝 | 不因“安全”名称绕过持久化、权限或关闭边界 |

kernel 已修复未决停止隔离。facade 已接通一席零等待的停止准入，普通额度保持；它与 kernel 的停止执行许可是两个不同生命周期的资源。来源必须是宿主已核验的实际 builtin，外部工具自报 `safety_action` 不授予资格。第二个活跃停止请求 Busy；许可随真实后台工作和持久终结释放。

Microduck 当前 Agent socket 仅允许 FakeIo。`agent.applied` 匹配记录可能是安全门控后的保持姿态；不能由匹配写入推出物理位移。停止 ACK 与 guard frame 也不能证明物理静止。250 ms 意图期限及 ±0.25 协议限值保持；它们不是经真机验收的安全限值。

副作用保证分开报告：请求接受、匹配写入、后续新鲜观测、有限任务判据。丢 ACK、session 更换、旧观测、错误 action/sequence、审计失败和取消迟到结果不得提升保证。已开始的底层同步 I/O 不能承诺被运行时停止抢占。

## 6. 任务判据、感知与结果

当前 `SkillPredicate` 仅包含 `StepsFinished`、`MicroduckHealth`、`MicroduckMotionObserved` 和 `MicroduckStopIntentCleared`；具身报告的 `physical_target_status` 保持 unknown。

扩展遵循实际任务需要，逐项添加宿主可验证的有限判据，不增加任意布尔表达式。每个判据必须同时定义观测来源、设备/session、时间/序号、输入目标、检查字段、缺失行为和成功/失败/未知夹具。

| 判定对象 | 需要的真实事实 | 不足时的结果 |
| --- | --- | --- |
| 守护进程健康 | 当前实际健康字段、来源和错误原因 | 不可用或健康异常；不推断设备运动安全 |
| 运动执行反馈 | 与原 action/session/sequence 匹配的写入及后续观测 | 未确认/Uncertain；不重发、不宣告到达 |
| 停止意图 | 实际停止响应与同调用的新 guard | 仅报告意图与观测；物理安全保持未确认 |
| 视觉巡检条件 | 受信观测工具的结构化结果、模型/规则来源、时间与场景阈值 | 图像或分类证据不足时未知；模型描述不能自行签发成功 |
| 到达/避障/静止 | 相应传感器、坐标/校准、控制反馈与任务定义 | 能力不可用；不从速度命令或单帧合成位姿 |

新观测工具必须经原 MCP/ToolRegistry 适配，核验 MIME、Base64、isError、内容顺序、真实 capability 和工作生命周期。选择需要的压缩帧和低细节输出；源端不能满足大小限制时显式失败。首次接通不增加主运行时图像转码或常驻模型。

首轮默认有限技能在原两次 provider 内完成选定与读取结果；显式技能无需 provider。跨请求的长程任务使用既有 session 和已终结请求的事件证据；新根请求需明确身份和授权。不能把确认/恢复解释为一个新根请求来绕过原期限。

### 结构化数据、精度与时效核对（2026-11-28）

本次核对源码基线为 `1078d916`，采用 CodeGraph 调用链与当前源码，只读复核既有测量，不构成新一轮产品测试。当前架构适合作为有界的具身任务编排内核；完整任务成功、持续控制、视觉精度和长稳仍须分别验收。沿用现有类型与存储，不为本次核对增加通用观测框架、第二份状态或常驻推理服务。

| 数据与路径 | 当前事实 | 后续实现及验收条件 |
| --- | --- | --- |
| 工具结果与模型输入 | `ToolOutput`、`ToolActionRecord.output`、`MessageContent::Tool` 保持唯一持久结果，provider 使用临时投影；旧工具仍可返回字符串，部分结构值从 JSON 文字解析 | 新观测在原适配器内完成一次类型/范围验证；关键判据只消费宿主核验的字段，不依赖模型文字、展示摘要或任意插件 JSON |
| 观测时钟与身份 | Microduck 观测含 session、序号及 daemon 单调时钟 `captured_ms`；媒体引用仅证明 ID、MIME、长度与摘要 | 在原观测记录关联设备、采集时间域、接收时间及 run/action；不得将媒体创建时间当成采集时间，或将两个未同步进程的单调时钟直接相减。无法证明年龄时拒绝用于动作判定 |
| 单位、坐标与精度 | 现有设备协议提供具体字段；尚无覆盖所有未来观测的通用单位、校准或置信度保证 | 按具体任务声明单位、坐标系、校准版本、有效范围和允许误差；只给真实模型结果保存其可解释置信度，缺值为未知。整数时间/序号/身份保持精确，不用统一降精度或字符串四舍五入节省空间 |
| 图片与结构化事实 | 已有持久引用、工作窗口和编码上限；这些不证明图像内容新鲜或识别准确 | 优先使用源端有界压缩帧与任务需要的 ROI/分辨率；固定成功/失败/模糊/遮挡/旧帧夹具，对比任务漏检、误判、wire 字节、推理耗时及峰值内存后再选参数。缺原图或判断不足保持未知，不以压缩后能传输代替任务精度验收 |
| 控制、技能与持久记录 | 运动工具执行单次有界意图，有限谓词核对写入与新观测；`physical_target_status` 仍为 unknown | 控制器负责连续控制和超期撤销，Agent 负责目标、授权和事件级结果。高频原始遥测不逐帧进入 LLM/SQLite；仅适合替换的状态流采用有界最新值，动作、停止、确认和恢复回执不得丢弃、合并或自动重发 |

精度与实时性必须一起定义。对具体任务先确定最大允许误差、最大观测年龄和安全停止条件，再选择采样率、帧尺寸与表示精度。对依赖位移的任务，可用“传感/量化误差上界 + 有效运动速度上界 × 端到端数据年龄 + 控制误差上界”核对误差预算；该上界超过任务容差时，不能凭此预算验收，须降低误差或年龄，或提供更准确的独立判据。这个保守检查只在坐标、单位和各误差上界真实成立时适用，不构成动力学或碰撞安全证明。缺乏这些参数时保持能力未验收，不填入假定精度。

验收复用原 run/action/observation 身份，分别记录采集、接收、准入、持久准备、发送、反馈及结果提交的可观测时刻。端到端年龄和响应时延从同一有效时间基准及完整样本计算；分段 p99 不能相加冒充端到端 p99。50 Hz 表示名义周期 20 ms，须同时报告实际 tick、间隔分位/最大值、超期次数、队列年龄及停止响应；SDK 有 renew、平均接近 50 Hz 或设置 250 ms 意图上限均不等于实时保证。模型慢、存储竞争、队列满或观测过期时沿原有界取消/撤销/恢复路径退出，不能继续执行旧意图。

测试并入原 `microduck_action_recovery`、`concurrent_workflow_matrix`、`storage_reservation_accumulation`、Agent/media 与 FakeIo/API47 目标：先覆盖乱序/重复/跨 session/时钟重置/非有限数拒绝/单位和坐标不符，再覆盖慢模型、慢提交、背压、取消后迟到结果及恢复后合法请求。故障通过原测试专用协议/存储夹具注入，不新增生产故障开关。资源验收同时观察任务正确性、真实模型调用及完整 wire、RSS/CPU/线程、WAL/媒体/备份和回收后的占用；短 health、无模型 RSS 或一次吞吐成功都不关闭视觉、并发或长稳验收。

## 7. 媒体、记忆与一次迁移

`ToolOutput`、`MessageContent`、MediaRef、MediaStore、MCP/provider 投影及用户图片已有实现。继续扩展唯一表示与原存储，不恢复 String-only 媒体旁路或伪造 User 消息。

- 媒体引用带宿主签发的 ID、MIME、长度和 SHA-256；来源/run/action/session/observation 在可信记录关联。用户输入与工具输出分别核对 owner。
- ≤64 KiB 内联；更大文件位于受管数据根。图数据库与文件媒体共享 128 MiB 类别预算，文件子上限最多四分之一，默认 32 MiB；不能重复计费或挤占 WAL/备份/恢复预留。
- 默认工作窗口 8 个引用，保留关键事件帧。最新用户请求及工具原子组不可因裁剪被误认为不同输入。
- 文件写入先预约、写临时对象、校验和同步、原子发布，再在数据库事务中登记引用与动作结果。数据库失败仅留下可识别孤儿；已提交结果不得指向未发布媒体。
- 备份保护所需 live 引用，复制独立媒体并校验；数据库、媒体和 manifest 完整发布后解除保护。GC 不在备份复制期间破坏来源。
- 复用现有每 5 秒维护 worker；当前实现各水位都会有界回收，不为实现 90%/75% 验收另加滞回状态或扫描线程。用实际占用验证从 90% 以上经中间水位持续降至 75% 以下，且保护不变、后续发布成功；不能通过缩短定时器或手动调用 collect 代替真实 worker。当前任务、未决动作、收藏和有效恢复证据受保护。
- 数据库页未实际缩小或保护内容占满时，允许达不到低水位；拒绝新增媒体，不能强删恢复证据或在活跃任务中做无预约大型压缩。
- 记忆复用 FTS5/bm25、MemoryRouter 和事件摘要；有界标签只保存可追溯事实。失败经验是待审候选，不能自动改变技能、prompt、policy 或模型路由。

六文件记忆修复已批准并应用：自然语言按字面 FTS 查询，Agent/KGR 在数据库 LIMIT 前排除待审和拒绝候选，完整证据消息使用同一 TokenEstimator，KGR 保留来源。Linux 419 项、Windows 418 项均零失败；各有两个由父测试实际调用的 process helper 保持原 ignored 声明，Linux 专项已非零执行。当前没有增加中文分词、语义模型或 Hindsight 服务，不能把这些能力写成已交付。

GC 的两路工作量分别有界：数据库每轮最多读取 32 条原始对象记录，孤儿文件另最多删除 32 个；孤儿目录每轮最多评估 512 项。这不是全轮合计最多 32 对象，也不是操作系统预读硬上限。旧数据库查询先取最旧 32 条再判断保护，旧目录每次截断同一前缀，两者饥饿均已在本批真实红测复现。历史分页候选的通过和暂缓不代表当前实现状态。当前方案同时覆盖两路游标、页尾回绕、稀疏资格、持续新增、保护变更和重开；保持上限及保护规则，另核图/请求退休后的媒体资格，不用一次成功回收宣告整体完成。

2026-11-28核对发现，当前内置配对备份尚无生产按代数轮替：`StateBackupManager::enforce_retention` 仅在测试构建存在，生产 `create_pair/publish_pair` 不执行该清理器。已有 `existing_pair_can_prevent_next_reservation_and_remains_restorable` 反例验证旧pair阻止下一次预约时原备份仍可恢复；这证明保护性拒绝，不证明长期备份自愈。关停备份失败会保留store并返回错误，累计备份因此可能阻断干净关闭。默认复制速率及60秒期限也会拒绝较大快照，不能由两库额度推断满额均可备份。

后续在原配对备份批次补整代生命周期，不直接启用单库测试删除器：先核验完整pair、两库、媒体及恢复/在用引用，再决定可退休代；新一代完整发布前不得删除最后有效恢复源。新旧代同时占用所需空间继续预约，空间不足且没有安全可退代时明确拒绝，不能先删唯一备份为新备份腾位。验证并入原backup/services目标，覆盖超过保留代数的连续启动/关闭、轮替与备份/恢复竞争、发布及退休边界中断、损坏新代、媒体引用、满盘，以及清理后真实备份与再次恢复。媒体GC现由同一执行/验证对推进，备份轮替和GC分别取得证据；尚未删除真实备份、启用生产轮替或新增格式。

配对恢复继续拒绝跨代引用，保留 live 数据与待恢复现场。单库 status 的 latest_valid 不能证明整个 pair 可恢复；不得据此把最新代损坏统一改成自动恢复较旧状态。需要显式选择旧完整代时，必须保持现有恢复锁、身份核对和外部效果隔离，作为原恢复接口的一项独立验收，不通过自动回退隐含授权续跑。

持久格式继续按原 graph v2、AgentCheckpoint v5、ledger v3 目标核对实际读写者与兼容矩阵；新增输入等待不能未经检查继续升版或让旧读取者误执行。实施仅用新库和旧库副本；包含新执行模式的记录必须让不支持的读取者明确拒绝，不能转自由对话。

真实迁移另行批准：排空任务、独占写入、保存一次可恢复 preimage，转换并检查数据库/引用/重启后切换。缺原预算、owner 或权限快照进入 RecoveryRequired；失败保留现场和只读诊断，不创建空库、不回退旧执行器。

### 恢复窗口与验证顺序（2026-11-24）

本表按2026-11-26当前应用事实核对原窗口。历史红测、候选和应用后结果分别引用原证据，不把两个强杀或错误注入当作所有窗口通过。后续父进程必须核对实际 `RuntimeServices::data_root()`、原owner/run/action、nonce与真实提交边界，再强杀自己的Child并wait/reap；两次重开同一账本，成功数据收尾，首错仅保留一份。

| 原共享入口 | 当前已验证范围 | 剩余验收 |
| --- | --- | --- |
| `StorageBudget::new`、`StateBackupManager::create_pair` | 同账本强杀暴露的269221888 B本地预约滞留已定向修复并应用；备份/ACK两平台原合批通过 | 共享writer、WAL/request/混合媒体与实际部分文件保护；不据此关闭D15或其他提交窗口 |
| `sqlite_backup`、`publish_pair` | 新快照DELETE journal自包含修复已批准应用，源库保持WAL；两平台原备份/恢复/存储回归通过 | DB/媒体同步、共同manifest发布的真实强杀；原有效pair与旁文件保护 |
| 原camera输入、Agent/context、provider/桥 | 原图及受控输入已有持久引用、预算、ACK/重放目标证据；r24、context和ACK均已应用 | 宿主设备来源/session/sequence/时效、最终真实wire与有限视觉判据；原640图仍超帧，动作前后聚合单独验 |
| 媒体发布与graph事务 | 元数据/引用、缺失/损坏和中断删除已有目标回归 | 临时同步、原子发布、引用/action提交前后真实强杀；提交后媒体完整、重启零重拍/动作 |
| `restore_latest_pair_inner` | 激活失败、旁文件隔离和跨代拒绝已有回归 | pending标记、媒体副本、原件隔离、两DB依次激活之间强杀；两次重开及人工对账 |
| 原迁移/输入格式读取 | 失败候选保留一次preimage和pending，未知原scope隔离已有回归 | 文字/图片/技能/新输入版本矩阵、转换/提交/切换强杀；真实数据切换另批授权 |
| 原GC/维护 | 两路有界分页、保护与图/请求退休顺序沿原实现推进；当前验收状态见 Microduck TODO | 分别验证公平性、512项扫描进度、水位/预约不足、备份复制保护及删除强杀，不能由局部回收通过覆盖其余窗口 |

执行细节和独立判据见第11节媒体批次。原r42库与板端D15的等价输入缺失继续保留；独立原100请求通过不代替旧根因。RequiredTests使用原框架当前定义，不在设计长期维护静态总数。

## 8. 功能与调试接口清单

诊断复用已存在的 HostOperation、HTTP 与 facade 入口，不按字段增加路由。补充输入属于当前缺失的功能操作，确需独立输入契约，不能借诊断或确认布尔执行；其路由与版本在对应批次冻结。所有新增信息必须有 owner 校验、分页和真实编码大小约束。

| 入口/组件 | 当前可复用内容 | 待补与验证 |
| --- | --- | --- |
| `POST /v1/runs` / `CommandRequest` | 自由对话、显式技能、去重与根任务 | 人工工具首先通过内部 facade 接入；调度缺上下文拒绝 |
| snapshot / events / confirm / cancel / ack | 原运行状态、事件游标和恢复操作 | 全入口保留父子身份、原确认与 ACK；等待输入结构化续跑另行冻结 |
| `run_diagnostics` / `RunDiagnostics` | 原预算与持久预算、取消、worker 沉降、动作、计划、媒体 | context 分项、预约类别/写入阶段、物理隔离原因和停止占用；读取不得刷新预算或触发工具 |
| `RuntimeProjectionService::diagnostics` | uptime、快照、存储、维护、日志与恢复 | `metrics=None` 保持真实缺测状态；接真实有界计数后再提供聚合 |
| `RuntimeFacade::read_logs` | 有界日志与关联身份 | 错误原因保留，验证分页、读取失败、截断及 owner；不泄露凭据或模型私有推理 |
| 技能计划预览 | 既有冻结计划、参数绑定和指纹 | 前序未知结果不编造；预览零 provider、零 I/O，不授予执行许可 |
| `tool_outcome` | 原请求与 owned graph/action，已接通人工工具消费者 | 查询零执行；缺测量保留不可用；无权子 run 拒绝；完整门仍需收口 |
| `examples/resource_probe.rs` | 测试用真实装配与 NDJSON 故障接口 | 仅验收使用，不成为生产后门；固定输入、原结果、RSS/线程与存储测量 |

诊断是投影。它不创建第二张任务表，也不成为权限、物理状态或配置的事实源。运行时计数、模型返回 usage 与 OS 测量分别标明来源；估计值不填入缺失实测字段。

部署旧 503 连接现场继续保留；[AGENT-DESIGN-DEFECTS.md](D:/Destop/test/fsq-claw/.sisyphus/evidence/full-stack-20261122/archive/AGENT-DESIGN-DEFECTS.md) 的 D1 是 HTTP 200 且 Assistant 为空。共享非空结果、持久消息、ACK/重启与图片预算已有目标回归，仍不能代替新板端产物的完整模型链。D2 单席配置和 D3 原锁/准入慢分别核对；D4 新订阅补丁的主 policy 长时复验仍待收齐，D5 人工归还方法是 `agent.release_manual`。D8 与构建/部署保持原文件责任人。D10 的 `Retry-After: 1` 仅用于可重试 429。HTTP body 和封装宿主帧超限现在均返回 413；原网关目标强化为 18 个边界场景，Linux 31 项及严格 Clippy 通过，GUI 处理和合法图片完整链仍未验收。文字路径已有一次原生 Linux x86_64 资源采样；当前视觉增量、板端等价产物和完整门尚未收齐。

## 9. 配套测试与验证框架

### 共用入口与执行精度

继续使用 `scripts/quality-gates.json`、`scripts/runtime-contracts.json` 的定义表与 `scripts/quality-plan.py` 的计划投影；`scripts/quality-native-gates.py` 负责原生门和 runtime 合批，`scripts/quality-test-evidence.py` 负责证据解析，`scripts/quality-ci.py` 复用同一解析器承接 CI，`scripts/quality-check.py` 负责全阶段和同运行归属。不新增 runner、测试数据库或常驻评测服务。

| 内容 | 既有位置与生命周期 | 独立验收要求 |
| --- | --- | --- |
| 产品回归 | 各 crate 的 `src` 单元与 `tests` 集成目标 | 真实消费者、平台及 feature 匹配；跨进程辅助入口不算父覆盖 |
| 门禁自身回归 | `tools/embodied/tests/test_quality_*.py`，复用同一解析器和定义表 | 故障样例必须让父断言验证拒绝，不能把其中的 Fail 当产品失败 |
| 执行日志 | 受管 `.tmp/quality/` 的任务目录与 `QualityRunId` 子目录 | 含最终容量拒绝在内的每次日志独立归属，报告保存真实 hash/长度，后轮不得覆盖 |
| 测试夹具 | 原 `.tmp/<test>-<uuid>` 或隔离容器临时根 | 仅清理本次精确创建路径，finally 收尾；保留唯一失败状态 |
| 长期证据 | `.sisyphus/evidence/` 中既有批次摘要、输入与哈希 | 原失败不覆盖；不复制整份构建目录或重复日志充当证据 |
| 缓存与 GUI 生成物 | 已登记外部 Cargo cache；每平台独占 `node_modules`、`dist`、Tauri `gen` | 缓存单写者并前后计量；生成物有再生入口、无消费者才可退休，不能借搬移绕容量门 |

实现与独立审阅可按互不重叠的文件契约并行；性能采样独占 CPU/缓存时段。先确认已有父阶段是否覆盖同一输入与精确用例，再决定是否补跑。原门失败分别处理网络、容量、产品行为与他人文件，不因局部后验通过而提升整体验收状态。

- 同一包、features、profile、平台和兼容 selector 的目标合并 Cargo 调用；纯库专项可精确执行必需用例，混合批次和 workspace 保留完整范围。
- 同运行归属引用同一次命令、日志和 hash。跨运行、不同 feature/profile、平台零执行和缺少必需用例不能互相代替。
- 进程成功与非零实际执行均必需。ignored、skipped、todo、子进程统计和仅 doctest 不能满足父目标的执行证据。
- 过滤器和必需用例只能由已完成父测试结果证明；同名子进程、ignored 行和未完成输出必须拒绝归属或回退实际执行。
- 源门失败联动所有归属门失败；截断、损坏、缺少父汇总及输入变化显式登记，不能从日志片段推导通过。
- 所有 Unix 专项在统一 Linux 镜像实际执行。Windows 零测试仅登记缺失证据；默认 workspace 成功不覆盖 robot/network/headless 路径。

本批发现并修复过滤器将 ignored 行当作执行、同名子测试可满足父必需用例的问题。真实旧日志同时证明并发子输出不能靠嵌套顺序识别；五个原跨进程测试改为捕获子 stdout/stderr，保留真实退出码与失败诊断，原恢复、锁与容量断言不变。解析器仅接受可归属父测试的完整结果。旧含交错输出的日志不重新解释为本批通过；新的两平台真实回归分别验证六项，并记录一次父汇总。

非空provider结果、合法纯工具调用和空critique错误并入原 `failure-race-unit-contract`；单席突发准入并入原 `direct-tool-request-contract`。框架自测验证这些必需用例不能丢失，不新增runner。当前Windows执行16项provider/反思和12项人工工具，Linux执行16项和13项；Linux多出的停止耗尽用例实际执行。旧红测、消费者冲突和本次修正均保留在同一证据目录，完整门仍须独立登记。

### 功能与测试共同交付

| 功能/风险 | 最小回归与独立判据 | 跨层入口 | 静态与资源核对 |
| --- | --- | --- | --- |
| 人工工具统一 | 旧无 owner 反例；零 provider、非法参数零 I/O、去重与原预算 | 新 `facade_tool_request`、原 `facade_estop_under_load`、host/GUI/TUI 消费者 | 旧四旁路调用归零；不增加默认预算；停止与普通占用分别测量 |
| 技能上下文 | 禁用工具拒绝、预算不充值、冻结计划与确认原 child | `skill_scope`、`facade_skill_sequence`、`cli_integration` | 无新执行器、当前快照替代或随机子身份；两提示投影执行等价 |
| 物理动作/停止 | 错 session/action、旧观测、仅 ACK、丢 ACK 和未决停止 | `microduck_health`、`microduck_action_recovery`、`robot_brain`、physical permit | 来源与许可真实；观测不占写槽；不跨 await 持物理状态锁 |
| 等待/取消/恢复 | 输入等待不转普通失败；迟到结果不复活；确认不调用模型续跑 | `execution_recovery_contract`、`failure_terminal_revoke`、`resource_settlement` | 原身份与 durable 顺序、锁顺序和许可随实际工作释放 |
| 媒体与 provider | MIME/Base64/isError/多工具、真实编码边界、错 owner/损坏/缺失 | 原 media 四包批次、Responses 桥、真实 graph/Agent 重开 | ToolOutput 唯一表示；工具原子组、最新请求与媒体窗口保持 |
| 存储/备份/GC | 发布/提交/删除崩溃、备份期间 GC、保护满额和 reservation 失败 | `storage_acceptance`、`storage_growth`、原 100 请求 accumulation、backup/VFS | 实际 DB/WAL/文件计量、无重复收费、受保护恢复源不删 |
| 场景结果 | 健康异常、运动未知、停止未知、成功/失败/未知巡检夹具 | 真实 CLI/HTTP 与隔离 daemon 的有界场景 | 判据来源独立于模型文字、协议 ACK 和测试数量 |
| 框架自身 | 零执行、全跳过、错误汇总、子进程误归属、filter/必需用例丢失 | `quality-native-gates.py` 的 `runtime-test-evidence-contract`、`test-execution-contract`、`cargo-target-reuse-contract` 自测 | 同运行与 feature 绑定；日志 hash/容量与临时夹具清理 |

### 故障注入与退出条件

每个存储/并发/外部副作用功能先定义会实际触发的故障位置和屏障。关键边界包括：claim 前、Prepared 提交前、发送后、结果提交后、父终态投影、媒体发布/引用提交、备份 manifest 发布和 GC 删除。用真实 SQLite、graph、socket 或受控 provider 计数证明故障发生；测试替身只替换外部边界，不重写被测实现。

并发测试使用通知、屏障和 join 来验证进入指定窗口。时间限制是验收条件，不能用延长超时、独立单跑成功或删除原反例掩盖失败。失败后解除测试屏障、abort/join 模拟任务并关闭真实装配，保存唯一必要现场；不循环整树备份与重置。

每批按 BASELINE、CONTRACT_FROZEN、IMPLEMENTED、TARGETED_VERIFIED、INTEGRATION_VERIFIED、FULL_GATE_VERIFIED、CLEAN_EVIDENCE 推进。任何失败继续列出；dirty、授权缺失或 required 未运行保持 UNVERIFIED。测试自测通过只证明框架行为，不代表产品或发布通过。

### 测试清理与执行开销

删除前逐项核对调用/动态入口、fixture 来源和恢复方式。同一风险由真实目标验证后可删除只验证自写 Mock 的旧用例；不同平台、feature、信任边界与故障窗口的回归保留。共享断言、父进程 helper、真实密钥环和外部能力反例不因“没有直接 assert”删除。

不新增镜像或把压力矩阵全部重复执行。局部迭代先运行受影响反例；批次边界执行跨层；输入冻结后再跑完整 required 门。全库逐项语义审查仍需按当前 inventory 检查断言触达产品、独立期望值、故障实际发生和跳过归属；词法/AST 候选清单不能证明无缺漏。

## 10. 轻量与性能验收

| 资源 | 当前约束/验收方式 |
| --- | --- |
| 根任务准入 | ResourceLimits 默认及合法上限为 active 8、waiting 16；实际准入仍受 profile、运行槽及配置约束，单席配置不能承诺八并发。各夹具记录生效值；急停压力夹具普通六席不是默认上限 |
| 模型/工具/期限 | provider≤2、tools≤12、总工具输出≤256 KiB、单项≤256 KiB、retained≤2 MiB、期限35秒；恢复预留5秒和2次工具，子步骤不得充值 |
| 序列化/传输 | HTTP body、宿主请求帧、checkpoint 各自检查 256 KiB，宿主请求帧包括包装和末尾换行，宿主响应帧独立为 1 MiB；Python 模型桥的中立 JSON 为 262144 B、stdio 完整行为 263168 B、Responses 请求/响应 JSON 为 1048576 B；MCP 响应 4 MiB。保留各自真实限值，不把桥外壳或响应余量当宿主请求额度。引用不视为零字节，body 能容纳不等于封装请求帧能容纳 |
| 存储 | 保留总1 GiB、图/媒体联合128 MiB、文件媒体默认32 MiB及既有 WAL/备份/审计/恢复预算 |
| OS | 继续原 OS/profile 限制；记录实际 RSS、线程、CPU/延迟、DB/WAL/媒体/备份，不从 Rust 包体推导运行占用 |
| 门禁耗时 | 容器静态层≤2秒、自证层≤8秒保持；全路径约8.5秒继续实测，不创设新硬门 |
| 发布产物 | 8 MiB 历史任务门与现行 CI 5 MiB host 门分开；现有 AArch64 5 MiB 失败保持，完整 runtime 包还需 gateway 与私有 SQLite |
| Docker | 只使用 `docker/verify.Dockerfile` 登记并钉住 ID 的唯一镜像，验证容器 `--rm`；逻辑回收与 VHDX 实际释放分开，不重复已验收压缩 |

纯文字、显式技能、视觉三条路径分别记录增量。性能比较使用同口径一次预热、三次实测中位；冷/热缓存、架构、profile、输入与产物 hash 分开。新功能没有旧基线时登记绝对值，不虚构加速或跨框架资源排名。

上述provider次数是主请求的既有预算契约，不足以证明KGR/反思等辅助路径及恢复usage全部受同一计数器覆盖；完整覆盖未核清前，不承诺整个进程最多调用模型两次。`retained`限制受计量的payload所有权，并不等于进程RSS上限；provider网络缓冲、SQLite、daemon、模型及网关须分别计量，服务组OS限制也须验证实际生效。图像token启发式估算、真实wire字节和厂商usage分开记录，不能用其中一项代替另外两项。

2026-11-22实测的embedded依赖 `opt-level=z` 候选缩小465,048B，但同口径qemu probe中位数从193.246ms升到248.875ms，仍超过独立5MiB守卫。候选未保留，Cargo.toml精确恢复原摘要；记录在 `profile-evaluation-r31.json`。qemu结果不代替板端性能，后续体积优化应按实际产物/feature定位依赖和热点，不能仅降低全依赖优化级别。

### 门限触发、回退与有界自愈（2026-11-23）

触发门限先分类，再决定修复位置。诊断复用原预算、owner、ledger、运行事件和 OS 采样，记录生效参数、实际占用、持有者及失败阶段；不通过增加第二计数器或放宽门禁消除错误。

| 原因 | 判别证据 | 处理与恢复条件 |
| --- | --- | --- |
| 设计或实现缺陷 | 足够容量下重复预约、写入沉降后记录滞留、上下文遗漏完整包装成本，或新预算改变原期限 | 在共享责任点修复；同一红测转绿，原容量及故障反例保持。精确 patch 绑定前像，失败只撤销本批差异 |
| 配置与工作负载不匹配 | 原 lease 的窗口、输出上限、实际生成速率或单席配置不能容纳目标 | 使用明确且已验证的参数创建后续 lease；活动任务保持原快照和期限。4096 token 在 40 token/s 下需要约102.4秒，不能由35秒任务承诺；仿真 usage 不能当真实生成量 |
| 真实容量极限 | 64条仍有效的普通预约、request tail及in-flight allocation，受保护内容占满联合存储，或实际编码超过262144字节宿主帧 | 明确拒绝新增且不修改现存 owner/证据；在真实写入沉降、合法 ACK/释放或已批准源端缩减后再准入。返回限制层级；超大原请求不自动循环提交 |
| 可恢复的暂时故障 | 已知写入尚未开始的锁争用、服务断供，且原预算还有余量 | 只复用原有有界等待、维护及恢复路径；等待计入原期限。能力恢复还需非空结果及持久提交验证，端口连通不足以证明恢复 |
| 外部效果未知或恢复源异常 | Prepared/Uncertain、发送后丢ACK、恢复记录损坏、媒体缺失或审计失败 | 保留原身份并阻断普通写入；已提交结果只重放。受信观测和停止仍遵守原许可。无法证明结果时进入RecoveryRequired，不自动重发、删证据或创建空库 |

自愈由既有维护 worker、取消结算和恢复状态机完成。每次处理有工作量、空间与原期限界限；一次未恢复继续报告实际原因，不能无限重试、连续重启或自动提高额度。GC达到90%高水位后以75%为目标，但保护内容或未缩小的SQLite页允许目标不可达；此时拒绝新增媒体，原数据仍须可读和可恢复。

同批验收必须包含故障发生、保护保持、资源恢复和恢复后真实请求四个阶段：饱和拒绝前后ledger不变；实际持有者释放后合法请求成功；旧请求重放不再调用provider/工具；取消及关闭按真实工作沉降释放许可。恢复不能刷新原期限或提升能力，未知动作仍保留原记录。已有64条容量边界、100请求累积/取消、备份取消和关闭回归复用原目标，不另建自愈测试服务。

代码回退与数据恢复分别处理。本批无格式变更的候选仅按前像核验反向精确patch；格式升级仍先排空、独占并保存一次可恢复preimage，验证迁移后重开与引用完整性。新格式不支持旧二进制时明确拒绝回退；恢复旧数据前核对快照后的外部效果，不能只换旧程序宣称恢复。GUI、deploy及restart由既有文件责任人推进。

验证环境也按此规则分类。GC 红测初次在 1 GiB、两个编译任务下发生编译器 SIGKILL，属于构建失败；后续红/绿均使用 2 GiB、2 CPU、一个编译任务。其他目标记录各自实际编译限值，不能合并成产品 RSS 要求。复用唯一镜像和 8 GiB 联合 Cargo 缓存；运行内存、编译峰值、Docker 镜像层及 Windows VHDX 分别计量，不重复已验收压缩。

2026-11-24 正式源码消费者检查曾读到共享 Windows target 内的候选 API 元数据，报 `String` 与 `Option<&str>` 不匹配；生产 API 实际仍返回 `&str`，冻结源码摘要保持。仅用原生 Cargo 退休 Windows dev 的 claw-runtime/claw-api 后，原命令、原输入全库 check 退出 0，未修改 graph 以适应错误缓存。清理后 target 为 6,225,589,257 B，已回到 7 GiB 内；外置缓存仍在 8 GiB 内，evidence 及 `.tmp` 继续超原门。原失败、缓存来源、清理范围和成功凭据保留在[原收口报告](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/report.md)。后续隔离候选复用既有缓存时保留真实输入和新源码时间戳，不整体重置或重跑已通过的同输入编译。

## 11. 剩余实施批次与严谨 TODO

存储框架提交 `ef93145` 已把无ACK沉降与WAL截断容量两项原反例设为必需；两平台各执行同一6项目标，10个缺失用例自检复用原parser。[过期报告归档](../../.tmp/closure-20261123/production-closure-20261127/expired-reports-application.json)只处理超过14天且不在最新20轮的12份报告，原失败与索引前像在单一ZIP中可恢复；不改变媒体/数据库回收。

2026-11-27 当前源码已本地提交：`e643514`保存依赖完整基础，`0a8a053`保存原连接停止/owner/续期，`48fa758`保存启动预算与输出完成整合。[应用绑定](../../.tmp/closure-20261123/production-closure-20261127/startup-output-application.json)和[两平台验收凭据](../../.tmp/closure-20261123/production-closure-20261127/startup-output-commit.json)保留精确输入、合并冲突及首次Linux框架失败。本批冻结和实施直接推进，历史提案不再作为待答复阻塞；真实数据切换、外部发布与其他所有者文件仍不在本批范围。

本节于 2026-11-26 按当前源码、原失败和最新板端记录重整。它规定实现与验收，勾选状态只在 [Microduck TODO](2026-11-19-microduck-runtime-todo.md) 维护。既有六批继续串行交付；共享文件由同一写入者负责。一个批次等待审批或设备条件时，可以推进后续的只读设计、夹具核对和独立测试，不能提前应用依赖它的候选。

### 当前缺口与依赖裁决

| 工作 | 当前事实 | 本轮裁决与前置条件 |
| --- | --- | --- |
| 启动预算与准入投影 | 已与运动后像合并应用并完成两平台后验；动态上下文分项和受控 Unix model socket 等待已有软件后验 | 复用原固定/动态预算与生命周期；继续验按 run 的模型工具目录和真实长回答，不重做已有软件接口 |
| 输出完成语义 | 已与启动修复合并提交为 `48fa758`，原截断及重启回归通过 | 保留明确Failed、零派发/重放；真实长回答和512上限仍需另验 |
| 图中断、上下文、ACK、本地备份、WAL | 已定向批准应用，各有范围内后验 | 复用这些共享实现；旧文档的“待批”不再作为当前状态 |
| context 分项与按 run 工具投影 | `39f957a` 已保存原组装的动态 context 分项，成功和拒绝均可从原 run 读取；`48974cb` 已裁剪离线巡检目录 | 复用 `ContextBudgetSnapshot` 和原工具 profile；继续补自由目标的显式目录选择、实际 wire 与长回答验收，不增加第二估算器或按关键词隐藏必需工具 |
| 相机、输入等待、任务经验 | 图片持久链及现有技能已接通；真实相机来源、有限补充输入和事件摘要尚未完整交付 | 补真正缺失的接口；预览、确认、压缩和备份已有路径只扩展回归 |
| 原 r42/D15、未 ACK 连续请求 | 原 facade 普通/诊断无 ACK 软件回归及 `11cd2a2` 的 Linux 完整契约组通过；之后原急停复测在停止提交前发生普通准备超时，原 r42/D15 仍缺匹配证据 | 区分准入、许可和尚未提交的 Prepared 写入；复用已有诊断及原一秒准备断言，不用预热通过覆盖首错，不把 ACK 纪律当作统一根因 |
| WAL截断后的容量恢复 | 两函数共享修复已应用并完成Windows后验，Linux同输入原证据保持 | 零WAL恢复合法容量，真实在途预约/owner及越界拒绝保持；不清空账本或扩大额度 |
| 媒体 GC | 两路前缀饥饿已真实复现；旧暂缓已于2026-11-29撤销 | 执行与验证配对完成公平分页、稀疏资格、图/请求退休、孤儿和删除/恢复窗口；仅按本批后像验收 |
| 升级、GUI、资源与发布 | profile 同库事务、模型 Applied 对账及受控 GUI 消费者已有后验；当前双架构包和文字/技能 RSS 已测，5 MiB、容量、原生 GUI 与完整门仍未通过 | 不重复已收口的治理接口；继续补升级/迁移编排和剩余资源场景，复用当前产物与失败记录；真机、长稳和发布资格分别登记 |

启动与输出两份提案继续使用 [启动预算提案](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/runtime-readiness-proposal-20261126.md) 和 [输出完成提案](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/provider-completion-proposal-20261126.md)。本设计不替代其 fingerprint、文件范围或授权。宿主、provider、restart、deploy、NPU 的交接须以当前文件所有权为准；不能复制另一个写入者的旧文件覆盖其工作。

### 功能和调试接口契约

以下“新增”是待实现契约，不能当作现有 API。优先扩展已有类型和操作，公共变更同步所有序列化、错误适配、CLI/HTTP/TUI/GUI 与旧记录读取者。

| 共享入口 | 必须补齐的契约 | 读取与写入边界 |
| --- | --- | --- |
| `Agent::build_request`、`RunDiagnostics` | 保存同一次组装的配置/生效窗口、output/headroom、system/pinned、schema、User/工具原子组、历史/记忆/媒体、裁剪及最终上界 | 数字与来源分类进入原 run/checkpoint 投影；读诊断不重建 prompt、不刷新预算，不输出 Base64、凭据或私有推理 |
| `RuntimeFacade::admission_snapshot`、`StorageStatus` | 区分 ordinary、diagnostic、stop 通道、运行槽、64 条预约记录、WAL 承诺及实际磁盘；原 owner 明细保留写入阶段 | 读取同一实例；全局计数和本 owner 明细分开，分页及真实编码受限 |
| `RuntimeErrorInfo`、原网关 | 413 指明限制层级与可得的观测字节；429 指明实际瓶颈；截断保留 finish reason 和生效输出上限 | 截断流只有实际已读下界；仅可重试 429 可带等待提示，不能自动重发未知动作 |
| `RuntimeFacade::resume`、新增输入提交 | 确认只批准原动作；输入只消费明确等待位置；运行中、未沉降和恢复状态分别投影 | 新输入含 submission_id、期待序号、原快照、有限值/媒体及摘要；跨 owner、旧序号、冲突内容拒绝 |
| `preview_skills`、`SkillPredicate`、`tool_outcome` | 预览未知前序值保持未知；结果区分接受、写入、新观测、判据与物理目标 | 预览/查询零执行；数据技能不能签发物理成功，既有四项判据保持原保证 |
| 宿主观测适配、`ToolOutput`、`MediaStore` | 来源、设备/session、sequence、同域采集时间、run/action、MIME/长度/hash 与帧绑定 | 宿主核实端点和 capability；插件 JSON 自报来源及上传旧图不能变为实时观测 |
| `AgentClient`、robotd agent 仲裁 | 在停止、取消和人工接管契约成立后增加 `agent.renew` | 原连接/owner/session/lease，单次仍有界 1000 ms；不延长 250 ms 意图或原任务预算 |
| 原 Memory/ECC/维护 worker | 已提交事件形成来源可回查的摘要；明确时间/设备过滤、冲突/过期与待审状态 | ACK/重放不重复抽取，不增加模型调用、向量库或 Hindsight 常驻服务 |
| 原备份/迁移/维护、治理应用 | 同代媒体和数据库、pending 恢复、实际占用/回收原因；Applied 与实际配置一致 | 不提供任意路径删除、force-clear、SQL 写入或未知动作重发入口 |

### 预算与诊断批次

目标是把“能否启动”“本次请求能否容纳”“回答是否完整”分开证明。范围为 Agent/context、controller、facade/projection、API 诊断/错误及原测试；宿主适配先交接。保持第 10 节的调用、期限和资源限制。

1. 启动与输出候选已经应用、提交并完成两平台软件后验，复用原后像与验证，不再作为待批工作。启动检查使用生效 window、output/headroom 和固定输入；显式技能/人工工具继续零 provider，不因未使用的模型预留失去离线能力。
2. 原 `build_request` 的动态分项已经持久化，成功与拒绝沿原 run 读取，不能重新估算替代。继续核对工具 schema 的实际 JSON 字节、既有 token 预留、消息 framing、媒体估算与最终 wire 字节；分项与真实传输成本分别验收。`ContextItem` 仍是元数据，不为裁剪再造一套消息结构。
3. 工具投影从原 `AgentToolProfile` 和冻结技能需要的已注册 catalog 取得。显式请求不调用模型；模型选技能时优先提供必要的技能入口及真实能力。投影只能缩减原 allow-list，执行仍核对原权限。自由目标不能靠关键词猜测隐藏必需工具；需要新请求字段时在本批冻结并持久保存，不临时改 Agent 默认 profile。
4. 把 512 作为受测参数而非能力结论。短报告、合法纯工具调用、真实需求超过 512、`length`/`max_tokens`、不完整工具参数、空结果、流中断及慢生成分别验收。截断 preview 可以展示，最终必须 Failed，零成功 ACK、零自动续写、零截断工具派发；重启重放仍为原 Failed。
5. 在同线程持续请求中核对实际上下文、裁剪原因、用户目标和最终正文。板端 `messages=1` 是单 run 投影，不证明线程历史仅一条；没有正文与 wire 的 30 次健康记录不证明长回答或完整语义保留。

| 固定反例 | 必须观察的结果 | 原目标 |
| --- | --- | --- |
| `4096/2048` 固定成本无余量、零边界、合法余量、配置8192仍钳制4096 | 模型 I/O 前拒绝；配置/生效值和原因一致；离线健康不受阻 | Agent、controller、`microduck_health`、原 Unix CLI |
| 最新 User、pinned、工具组、召回与多图挤占预算 | 必需集合不能被裁掉；分项可重算；完整 JSON 不超各自上限 | Agent/context、原 media/provider 目标 |
| 输出截断、流式中断、Ollama/Responses 不完整结果 | provider 工作已结算，持久 Failed，唯一终态，原 ID 重放零调用 | Agent、providers、facade、原桥测试 |
| 两种 guidance、不同 catalog 和配置重载 | 执行等价；只影响后续 lease；不充值、不扩权 | `skill_scope`、`facade_skill_sequence`、原消费者 |

退出条件：固定与动态预算都可解释，诊断来源与实际执行一致，输出完成反例及全部消费者通过。真实模型长回答、生成速率和资源证据未取得时，模型能力验收继续开放；不能用仿真 usage 或短 health 关闭。

### 预约、取消与恢复生命周期批次

目标是在足够容量时正常工作，在真实饱和时准确拒绝，并在实际沉降后恢复可用。范围为原 storage/session/dependency/checkpoint/services/facade、队列和错误消费者；已应用 WAL/SHM/尾退休、ACK 与本地备份修复作为前置，不重复实现。

1. 原第94/96请求终态与取消失败继续关联原累积用例；沿原 r42 的 native TMPDIR、六普通席、四持有者、八轮、一秒准备/停止窗口和35秒期限定位。记录每请求的准入等待、durable claim、预约/授权、graph/Prepared、叶工具进入、结果提交、终态和 ACK，以及锁持有者/active_work。最新反例停止尚未提交，不能算停止耗时超限。文件同步累计、mutex 等待和阶段墙钟不能相加。

   2026-11-28 的同 Rust 输入首份复测再次在普通准备阶段失败，之后只有一次原测试程序的同步诊断。诊断八轮通过，测得 2,822 次账本文件同步及 2,828 次 runtime 目录同步；逐次配对分析未通过，不能宣称一一匹配。持久发布是应继续量化的实际成本，但这些计数不证明原失败的唯一原因。`GraphRunner::advance` 在保存 `AuthorizeTool` 后才取得工具许可，`ExecuteTool` 与 Prepared 预算/动作由 `save_prepared_action` 合并提交，因此旧节点和空 action phase 无法单独区分许可等待与尚未提交的写入。下一项候选先用既有持久写入屏障区分 graph 写锁、账本预约/结算与 SQLite 提交，只有真实反例支持时才收窄锁范围或合并原子转换；保留原 owner、回执、取消收尾及 durable-before-I/O，不增加超时、额度或盲重试。原样本、诊断入口拒绝及实际采样统一引用 [当前证据](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/release-gate-targeted-20261127.json)，不新建测试框架或另一份完成清单。
2. 足够字节、允许 active=8、无遗留未决工作的原夹具，用 provider/持久写入屏障证明实际八请求重叠。区分 ordinary/tail/allocation/WAL 峰值与唯一退休条件；AckPending 是保护数据，拒绝 ACK 不算泄漏。若64条不足，先在原分配入口消除重复承诺或无用转换；任何有界等待必须证明不持写锁等待、终态/停止不饥饿，不直接扩额。

   已结算的主库增长承诺必须同时受主库实际增长和剩余WAL约束；WAL截断或覆盖不能留下永久容量占用。原 `realize_main_growth` 是普通预约、请求尾分配、收尾和维护的共享入口，已按本批定向批准承接已有对账逻辑，保持一次实际计量和原持久发布顺序。失败预约不得写入候选账本；所有在途普通/尾分配、WAL owner及回执另行保留。测试先建立真实WAL承诺，再关闭连接、验证两库零WAL及原身份，检查合法容量恢复、真实主库加WAL预约的隔离、越界拒绝与失败前后账本一致。单独WAL预约保障总磁盘余量，不应被误写成主库配额占用。[冻结提案](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/main-growth-proposal-20261126.md)保留审批前历史；[应用及Windows后验](../../.tmp/closure-20261123/no-ack-validation-20261126/windows-post-approval-summary.json)记录原六项集成、64项单元和严格Clippy通过。框架登记、板端D15、原r42及完整门仍各自验收。
3. 复验板端同线程30次有/无 ACK 的两组输入。阶段采样诊断槽、event/agent worker、终态序列、retention caller、request tail 与 ACK 返回。执行槽随真实工作释放，未 ACK 结果按原持久保留；不能用“所有完成态都持槽”或“客户端必须立刻 ACK”遮掩实际沉降缺陷。

   原facade在普通和只读诊断准入中的无ACK连续请求、工作沉降、结果保护、ACK退休及零调用回放已有软件证据；复用该集成目标，不再建立同义Mock测试。板端HTTP/model socket、OS/profile与D15归属仍独立采样，历史相关性不能替代实际许可观察。
4. 普通队列分两层测试。先用 `provider::selected`/HostProvider 与真实 Unix model socket 验1 active/1 waiting、第三拒绝、FIFO、等待取消/过期、断供与原ID重放；再验完整 `Host::request` 的 PID/UID、fresh nonce、共同 memory/pids cgroup、独立 robotd、swap及内存预留。active许可前等待、许可后claim；入口满时重放拒绝不意味着重新执行。诊断和停止仍各1 active/0 waiting，不借普通队列。
5. `Retry-After` 只在顶层 retryable 的429生成。从原持久起止、实际持有者与剩余期限取得可解释提示，至少1秒且受原剩余期限限制；没有可靠时长来源时保留原提示并标明估计，不承诺到期可用。原1秒和板端1.9–4.2秒均保留；客户端只显式重试已证明未执行的操作，不能重发 Prepared/Uncertain。
6. 终态/ACK 时延先按同输入拆解，不预设清理为根因。取消、迟到结果、未沉降 worker、关闭补偿、同/不同run ACK与重开交叉验证；恢复使用原健康连续60秒机制和实际资源，不新增恢复计数表。

退出条件：原100请求、八并发、真实饱和/保护、ACK/取消/关闭及原r42组合通过，记录回到合理基线；解除故障后旧ID零执行、新合法请求非空并完成持久终态。D15缺原账本或等价产物、r42缺原现场时明确保留证据缺口；机制测试可以发现和修复缺陷，不能倒推旧失败的唯一原因。

### 图写入阻塞、急停与完整门收口（2026-11-28）

本节的原计划以 `2f804330ff9461d0e77a933ad1e54db81a90ea10` 为基线，细化原一秒准备反例及 r42/D15 待办；当时的只读核对与计划更新不代表生产修复或测试通过。继续使用 Karpathy、Ponytail 和 Stop That Shit 的最小共享修复原则，当前阶段实现和未收齐的验收分别登记。

2026-11-28 的阶段实现以 `4ece2bdec52f7b9324f5286ed17a880d7ae6843e` 为前像，复用 `RunCancellation`、`GraphWriteGuard` 和 managed graph 写入链，新增 `RunDiagnostics.graph_writes`。每个原图运行保留一个当前写入或末次摘要，每页 16 条、每条 9 段；弱引用及 generation 保持任务生命周期和迟到更新隔离。无活跃观测返回空页，`finished` 表示作用域结束。原图锁与预约取消屏障、真实 SQLite BEGIN 竞争、owner/预算继承及原 Prepared 回执在 Windows/Linux 五项回归中实际执行；更细的账本发布阶段、COMMIT 阻塞与完整性能根因继续按下表验收，不能以这些通过关闭历史一秒准备失败。

**已证实的边界与仍缺的证据。** 原失败样本的前三轮普通准备为 852、857、885 ms，第四轮 1,001 ms 时只进入三个工具，停止尚未提交。之后读取的第四请求快照中 `tool_calls=1`、`active_work=1`，保存节点仍为 `AuthorizeTool`、动作 phase 为空。`ExecutionKernel::acquire_selected_tool_permit` 在取得全局、工具及适用的物理许可后才调用 `charge_tool`；因此在该诊断读数形成时许可已取得，Prepared 尚未在读取的图中可见。诊断发生在一秒期限之后，且各请求顺序读取，不能反推超时瞬间的阶段或排除更早的许可等待。

`GraphRunner::advance` 的 `ExecuteTool` 与 Prepared 预算/动作由同一提交保存；`SqliteCheckpointStore::save_with_prepared_action` 的图写锁覆盖账本预约、SQLite 工作及回执结算。当前累计同步日志和旧节点不足以区分图锁排队、账本锁/发布与 SQLite 提交。原通过的同步诊断、完整契约组与后续失败分别保留，不合成新的通过结论。

#### 功能与诊断契约

- 原请求、GraphOwner、run/action、快照、图 sequence 与 TaskBudget 始终关联；不创建另一张任务表、配置表、许可表或诊断执行器。普通准备、停止、结果提交、终态投影及 ACK 是不同阶段，分别报告是否提交和是否实际进入。
- 在原 `GraphWriteGuard`/`RunCancellation` 的工作生命周期与既有 tracing 装配点记录操作锁等待、图写锁等待、账本预约、SQLite 连接/事务、回执结算及 Prepared 可见时刻。每个现有图运行只保留一条活跃写入记录；结束时清除或留下一个有界摘要，不持有新强引用延长任务。`RunDiagnostics.graph_writes` 使用非 `Option` 的只读 `GraphWriteDiagnosticPage`，无观测返回空页，超出每页 16 条时明确 `truncated`；记录缺失不填阶段耗时零值。全部消费者同步验证，不改变 graph v2、checkpoint v5 或 ledger v3。
- 阶段记录使用单调时钟，带原身份、sequence、阶段进入/结束及观测时间。写锁持有与等待分别计量；嵌套阶段、不同线程或不同请求的累计时间不得相加当作墙钟。由受信代码记录的阶段用于定位，不能成为授权、恢复或成功判据。
- 账本内部的本地 mutex、OS 锁、序列化、文件同步、rename 与目录同步从原写入函数记录，使用原调用上下文关联。SQLite 的连接获取、BEGIN/写入/COMMIT、WAL 解绑与实际回执分别确认；没有原身份的维护写入明确标记为维护，不猜测所属请求。
- 诊断不得预约写入、调用 provider/工具、刷新期限或导出 prompt、SQL 参数、Base64 和其他 owner 的数据。常态不连续保存逐次同步日志；细粒度采样只在原诊断开关或测试中启用，并验证关闭时的开销。记录缺失、截断或并发变化明确显示，不能填零或以旧节点冒充当前阻塞点。

#### 串行实施与退出条件

| 工作 | 原实现与文件责任 | 同批验证及退出条件 |
| --- | --- | --- |
| 固定失败与输入 | 原 `facade_estop_under_load`、捕获 manifest、原质量 registry；复用已提交源码和锁文件 | 保存原首错；六普通席、四普通持有者、两 provider、零 waiting、八轮和一秒断言不变。按原 UTC/单调时钟区分期限与后续诊断，不把停止未提交计作停止延迟 |
| 补齐阶段观测 | `graph.rs`、`checkpoint.rs`、`storage_budget.rs`、原 `ManagedWalConnection`；需要时扩展 `projection.rs` 与 `facade.rs` 只读投影 | 可定位许可取得后至 Prepared 可见间的阶段；同 run 两次写入、取消后的迟到写入不能相互覆盖。诊断读取零写入、零新许可和零外部调用；旧消费者、字段缺失及日志截断明确处理 |
| 建立确定性反例 | 原 checkpoint/graph、storage、VFS 和 facade 目标，复用现有通知与写入屏障 | 每个故障先证明屏障实际到达、真实 SQLite/账本或 socket 发生预期行为。失败时解除屏障、abort/join 模拟任务并排空实际工作，保留必要现场；不新增测试 runner 或重写被测存储器 |
| 共享根因修复 | 只修改反例证实的共享函数及其调用者，先核对 CodeGraph 影响面与当前源码 | 红测转绿且原成功路径保持；保留原 owner、容量、回执、durable-before-I/O、取消沉降和未决隔离。改锁范围、合并转换或调度前均证明其资源和恢复后果 |
| 跨层闭环 | 原存储累积、八并发、动作恢复、robot_brain、关闭及 ACK 目标 | 成功/失败/取消、迟到结算、显式 ACK 重试、强杀/重开各有真实结果；Prepared/Uncertain 零自动重发。ACKPending 与未沉降工作继续保护；只在 ACK 及真实工作结束后要求可退休记录归零 |
| 性能与完整门 | 唯一 Linux 镜像、Windows 原生入口、profile/包、`scripts/quality-check.py` | 局部和跨层通过后，按同输入一次预热及三次原八轮样本验收；首次失败保留并停止剩余性能重复。最后固定同 HEAD/锁、处理文件归属和容量，再实际执行全部 required stage；任一 Fail/NotRun 不关闭全局状态 |

#### 必须落入原目标的故障矩阵

| 故障位置 | 必须观察的行为 |
| --- | --- |
| 等待图写锁或操作锁时取消 | 未开始写入的任务不新增 leaf I/O；已经由工作者持有的原许可直到实际沉降才释放；后续合法请求可用 |
| 账本预约发布前失败 | 不向 VFS 返回新授权、不派发工具；原账本及已有 owner/未决记录保持 |
| 文件同步、rename 或目录同步失败 | 不把失败发布解释为已成功预约；原临时/发布状态可以诊断，显式恢复不丢失已承诺容量 |
| 授权已发布、SQLite 尚未写入时丢弃等待者 | 原预约、owner 和工作仍受保护；实际未绑定路径按原规则结算，不能提前制造零增长回执 |
| SQLite 工作或 COMMIT 被阻塞、取消及返回错误 | 区分尚未开始、已回滚、已提交与未知；未知状态保留，取消不能释放仍由 SQLite 工作者持有的 grant/写锁 |
| COMMIT 后回执解绑或结算失败 | 已提交数据仍存在，原回执可用于显式结算；不重复 SQL、重新申请身份或重执行工具 |
| Prepared 提交前强杀 | 重开读取原图/预算/账本，按真实持久边界恢复；不能将仅已获得许可误判为动作已发送 |
| Prepared 后、发送后丢 ACK 或强杀 | 原动作继续 Uncertain/恢复隔离；停止与普通动作分别保存，零自动重发，停止 ACK 不宣称物理静止 |
| 结果已提交、终态或 ACK 投影受压 | 原结果可读，原 ID 显式重试只完成投影/ACK；正文、附件和调用次数保持 |
| 关闭与迟到提交竞争 | 控制记录、lease、graph guard、WAL 预约随实际工作沉降；关闭失败明确报告，不能清空记录掩盖剩余许可 |

`GraphRequestLimiter` 能控制预约入口，不能替代真实账本发布；`WalWritePublishBarrier` 能控制账本发布后窗口，不能替代 SQLite 写入；VFS 的 `pause_next_write` 能控制真实 WAL 写入，不能证明图写锁排队。该 VFS hook 仅在 claw-memory 的 crate 内 cfg(test) 可用，不能假设 runtime 测试可直接调用。原 `managed_checkpoint_request_uses_original_trace_and_keeps_work_until_cancelled`、`managed_graph_runner_uses_original_trace_for_actions_and_cancel` 与 `managed_prepared_action_and_budget_share_one_actual_wal_receipt` 分别保留并扩展缺失窗口，不能用一个替身通过覆盖整条链。跨进程故障由父进程握手确认边界后强杀，最多保存一份必要输入与首错，不循环复制整树。

#### 修复选择、资源与验收

先量化实际阻塞再选择改法：图锁排队占主因时评估缩短临界区或原受信停止/终态的有界调度，不能把所有预约提前到锁外造成新的容量饱和；账本成本占主因时仅合并有证据证明等价的转换或消除真正无状态变化的重复发布，不能省掉必需同步；SQLite 等待占主因时核对原池、事务、维护锁和 worker 生命周期，不直接增加池、busy_timeout 或重试。必要持久成本或外部 I/O 没有安全优化空间时如实保留门失败，不牺牲稳定性与恢复来达标。

2026-11-28 对原 `graph-write-linux-console-r6.log` 的只读分析覆盖 32 个成功诊断样本、128 个唯一完整写作用域和 1,024 段观测；偶数样本中位取两个中间值平均。图写锁等待中位 5 µs、预约 15,127 µs、COMMIT 5,290 µs、WAL 结算 9,226.5 µs，完整来源和哈希见原统一证据的 `build_input_cache_20261128.codegraph_review`。成功且未截断的样本不能证明失败窗口；预约包含 checkpoint 校验/编码，`finished` 也不证明提交成功。当前 `StorageBudget::lock` 的本地 mutex 等待先于 100 ms OS 文件锁期限，不能把该期限称作整次锁等待上限；`status` 持同一锁读取并扫描但不发布账本。`reserve_wal_write_sync` 已单次发布预约和 VFS 授权，不再次提出相同合并。

本批随后用实际账本的硬链接检测文件替换，在原生产实现上复现无状态对账仍发布；该反例不依赖 mtime 精度或替身计数。最小实现只在原锁内保存两个增长承诺表的前值，继续测量文件和检查全部容量，只有 `pending_main_growth` 或 `main_growth_baseline` 改变才调用原 `write_ledger`。有状态转换保留原文件/目录同步、owner 与恢复要求；锁顺序、100 ms OS 锁期限、额度、格式、线程和依赖不变。新增回归同时覆盖空增长承诺、仍未实现的承诺、实际主库增长、WAL 减少和容量拒绝。Windows 原库/存储集成、严格 Clippy 和两平台框架自检已通过；真实红测及新容量夹具未初始化账本的首错保留，最终候选与命令绑定见统一证据的 `checkpoint_accounting_20261128`。

该修复只关闭无状态对账重复发布的已验证软件路径，未测得原 Linux 准备窗口的性能增益。原生 Linux Rust 后验、细分账本锁/同步成本及 COMMIT/回执故障仍按上表推进。Rust 已变化，旧 r6 canonical、CLI/RSS 仅保留历史来源；新候选须在原生缓存路径通过后重新构建及测量，不能继续复用为当前发布证据。

编译前运行原受管缓存容量检查。`a7d3531` 发布后 Linux 缓存实测 8,386,587,019 B，Windows 消费者后 8,177,081,970 B，各自保留原 8 GiB 上限；这些末次读数不证明中途峰值或 `.tmp`、evidence 及合计容量通过。新编译须先确认增量及可退休的本批生成物，不另设缓存目录隐藏超额，保护数据与其他所有者文件不作为可删除缓存。Rust 改动后只重测受影响资源场景，旧发布包/RSS不能代替新源码；真实发布/CI profile 的 5 MiB 守卫与本轮 8 MiB 对照分别运行。

本阶段按原 932 项 runtime 加 3 项真实 SQLite worker 故障日志的哈希复用产品证据，另执行 runtime_services、两平台共享消费者和原八轮急停的一次预热及三次实测。普通准备实测 442–510 ms，停止 p50 的三次中位为 301.539 ms，未见许可泄漏或停止饥饿；更细的账本、COMMIT 窗口和历史间歇根因仍开放。双架构当前包及无 model socket 的文字/固定技能 RSS 已重测，完整门、其他资源场景和原输入缺失项不能由这些局部结果关闭。日志只保留一份，摘要和哈希合并到原统一收口证据。

缓存统计沿用 `Get-CargoTargetBytes`、所有权/链接拒绝及原 8 GiB 断言；Docker bind 内同一次统计实测 53,140 ms，宿主对同一受管源为 863 ms。因此发布入口在宿主执行子进程前后检查，原生失败和末次容量错误均保留，不在每个 selector 后重复扫描。`e90da6f` 已稳定 SDK/SQLite/host 编译输入并接入四项真实脚本回归；但同输入 repeat 仍因 Windows bind 的亚秒 mtime 取整重新编译 43 个 Rust 单元，热缓存断言失败。后端元数据探针已在无编译条件下证实差异，原三个产物 inventory 与 canonical r6 一致；未到达的新 CLI 对拍不记作执行。后续不在已知不兼容后端盲目重试，不删除 SDK、减少装载验证、伪造 mtime 或整体清空依赖缓存。

#### 原生 Linux 缓存迁移与验证效率

| 步骤 | 实现边界与验收 |
| --- | --- |
| 入口与分区 | 核对 `quality-target.py` 的 target 归属、`verification-cache.py` 的联合计量、`python -B scripts/quality-container.py -- --stage quick` 与同一 `quality-check.py` 协调器，以及 `xtask/src/runner.rs`；容器内仍使用 `/cargo`、`/target`、`/verify-cache`。Linux 缓存采用显式登记的原生卷；Windows 原生 target 及其他所有者文件保持 |
| 元数据先验 | 创建卷前记录具体归属和恢复路径，启动前 inspect 已存在的卷；缺失或 owner 不符明确停止。先用小文件验证时间精度、链接拒绝和原缓存契约，不先跑发布编译；仅有卷或文件系统名称不能证明兼容 |
| 有界迁移 | 排空缓存消费者后计量旧根与新卷的联合逻辑字节，保留 8 GiB。按剩余额度逐文件或小批复制、校验普通文件 SHA-256 与所需元数据，再退休匹配源件；单文件超过余量则停止并保留两端状态，不先复制完整 8 GiB，也不创建第二完整备份 |
| 恢复与切换 | 迁移记录保留每个已验证文件所在端，发布配置前证明中断可恢复、两端合计无漏计。复制、校验或发布失败不启动空缓存替代；全部入口使用同一后端和计量，再退休已匹配的旧目录与标记 |
| 验证与复用 | 先验 metadata、小 Cargo 目标和原脚本契约，再验失败/恢复及包字节等价，之后才运行一次预热、三次同输入热测。任何一次零编译断言失败停止剩余性能重复，保留首错；常规 selector 合批只在子进程前后统计容量，不重复全量扫描 |

2026-11-28 原生缓存已登记到 `fsq-claw-verify-cache`，仍使用唯一镜像 `fsq-claw-verify:20261119`（ID `sha256:f3044990bbc364c3472ac25b14e2eba5d52b8890d39ac26c3574a7ddbccfd779`）。逐文件迁移并校验 60,368 项后退休旧 `cargo`/`target`，控制根与卷合计 8,351,372,878 B；随后仅退休四个已核对消费者的 Cargo 生成件，退休 317,516,266 B，合计降至 8,033,856,612 B。后续构建可以合法更新缓存，迁移 journal 保留为历史凭据，不再重跑迁移。该计量不证明 Windows VHDX 已压缩，也不关闭仓库 `.tmp`/evidence/总容量门。

最终 Linux 缓存回归 14 项、Windows xtask 26 项及严格 Clippy、两平台原缓存框架按冻结哈希通过。L0、L1 的真实阶段列表及当前 Windows xtask 经 ContainerRunner 的帮助探针均退出 0；这些入口探针的产品测试数为零。小 Cargo 探针首轮 497.33 ms，三次热测 85.64/86.54/83.19 ms，两个 artifact 均 fresh，只证明该目标复用。当前产品的重编次数、包等价、RSS 及完整门仍须后验，统一证据登记于 `release-gate-targeted-20261127.json` 的本次原生缓存记录。

既有四项脚本回归、静态检查和两平台框架自检按对应文件 SHA 复用；源码、锁、工具链、feature/profile、夹具或后端变化时，只重验受影响部分。元数据探针、日志分析、框架合成自检与产品执行分别计数。已经退休的 22 个重复包文件只保留原凭据，唯一 canonical、失败日志及输入 manifest 不重复复制或清理。更细的账本/COMMIT 反例继续由原待办约束，局部通过不覆盖完整门的 Fail/NotRun。

本批复用 `managed_graph_fixture` 增加真实故障回归，生产 checkpoint 前缀保持逐字一致。deferred foreign key 将失败固定在真实 COMMIT；回执替身只让结算返回 Busy，并用 SQLite trigger 验证 SQL 执行次数，不以 ACK 或 `finished` 证明成功。COMMIT、结算和原锁等待契约进入原 required 清单及逐个缺名自检，Windows/Linux 后验分别登记；框架变更后的后验只重跑受影响用例和自检，不重复已通过的大批次。

后续两项取消回归同样进入原清单。预约屏障期间尚无 Prepared；原普通期限耗尽后不启动工具，owner、期限及限值不刷新。Resume 首次受管写入同时提交 Prepared 和已计费预算；COMMIT 后处于 WalSettlement 时，取消等待者保留 active_work/retained_work，实际写入结算后才归零，并保存 FailedBeforeEffect、空 ToolOutput 与真实 Denied/Cancelled 元数据。不能把这一边界误写成“没有动作记录”或“output 必须为 None”。期限夹具使用 8,000 ms 总期限和原 5,000 ms 恢复预留，生产限值不变。Windows/Linux 各 5 项精确回归、严格 Clippy 和框架自检通过；原断言错误及 Linux 驱动零执行失败保留。修正模块加载元数据时只重验探针，不重跑产品。

`StorageBudget::lock` 的现有本地 mutex 等待允许慢写者结束后继续成功；OS 文件锁另有 100 ms 期限。CodeGraph 与原三项测试共同确认这项兼容保证，不能将二者误合为同一个 100 ms 拒绝机制。后续内部观测区分本地等待、文件锁、编码、同步、rename 与目录同步，并核对原任务期限和真实工作沉降；只有故障证据支持时才改变共享责任点，不放宽急停一秒门或丢弃未决记录。

账本发布已补真实强杀边界，新增常量、两个暂停调用、暂停方法与父回归全部为 cfg(test)，去掉这些新增块后的非测试前缀与原 HEAD 一致。同步临时文件后、rename 前强杀保留旧账本，孤儿内容不被认领；rename 后、目录同步及返回前强杀保留原 owner 的未交付 WAL allocation，不能用无 receipt 的 rollback 退休。两窗口各重开两次，Windows/Linux 各 5 项回归、严格 Clippy 与框架通过。子进程退出不代替断电或文件系统持久性验收。

本批以 `51423f3` 为父提交，将真实 `StorageBudget` accounting mutex 接入既有受管图写夹具，分别覆盖等待者 abort/join 和原普通期限耗尽。持锁时图与账本未变、无 Prepared、零工具调用，工作许可仍由实际 worker 持有。取消分支在释放屏障前读取原预算的自动取消状态，不以手工 cancel 替代；释放后等待 worker 沉降，验证原 owner、期限和额度，持久动作分别为 FailedBeforeEffect/Cancelled 或 Denied，普通预约与在途分配归零，原尾仅在显式释放后退休。新增 accessor 只在 cfg(test)，checkpoint 非测试前缀和 storage 去除该 accessor 后均与父提交一致。两平台各 9 项精确回归、严格 Clippy、两份原框架自检通过；最终 Windows 只对测试 helper 作同类型的全限定，复用未变行为证据并补全目标 Clippy。原故障组实际为 77 项，新名称唯一，元数据探针不算产品执行。

本次 Linux 原八轮急停保持一秒准备及停止断言，普通准备 516–633 ms、停止 p50/p95 为 383.878/433.361 ms，零饥饿及许可泄漏。32 个唯一 Prepared 写入的 256 段观测与原身份匹配，预约中位/最大 16,967.5/44,037 µs，COMMIT 为 5,723.5/15,835 µs，WAL 结算为 11,111.5/25,967 µs；重叠分段不相加，也不据成功样本断言旧间歇准备超时已修复。来源、哈希与原失败链合并到统一证据的 `real_ledger_graph_cancellation_20261128`。本次只读清理审查没有新增满足归属、可再生、无消费者及原生缓存副本条件的文件，可回收量为 0 B；不重复统计已退休产物。

下一批按以下共享责任点推进；已有通过的窗口不重新制造一套夹具或执行入口。

| 共享函数或原用例 | 已有证据与保留约束 | 下一项精确验证和退出条件 |
| --- | --- | --- |
| `StorageBudget::lock` | 本地慢写者继续成功；OS 文件锁 100 ms 后返回结构化 Busy；真实本地锁中的 GraphRunner 取消/期限及沉降两平台通过 | 分开记录本地等待、OS 锁等待和持有时间，关联原 graph owner、期限及未决工作；继续补内部发布 I/O 故障。不能强制解锁或刷新预算 |
| StorageBudget::write_ledger | rename 前后强杀保留正确 canonical 状态和 WAL owner；原 Reservation 的真实 VFS 回执红测及恢复接口发布/取消矩阵在 Windows/Linux 通过 | 原许可与实际 worker 共享有界结算进度；先验证回执，再固定 outcome 与可选增长量。rename 成功立即记录发布；仅同一调用可在原锁内核对现存有效 canonical 和已退休分配，再补目录同步，保留其他写者。recover_request_tail_step 在原恢复集合保存 owner 与共享 attempt，首次冻结前核验资格及无需回执，释放 accounting/recovery 锁后复用结算器；仅成功 await 的调用方退休身份，错误和取消保留。无回执、不同 outcome/growth、未知缺失记录继续拒绝；故障注入不证明真实磁盘故障或断电 |
| `SqliteCheckpointStore` 与 `GraphRunner::command_with_owner_and_budget` | Prepared 和预算同事务；COMMIT 失败、结算 Busy、真实账本锁下取消/期限及沉降已有回归 | 复用原场景核对终态、ACK 与控制记录；继续验证剩余发布/取消窗口，不能由旧 checkpoint 推断正在执行的下一阶段 |
| `facade_emergency_stop_is_not_queued_behind_ordinary_load` | 原一秒普通准备反例保留，停止尚未提交时的失败不能算停止饥饿 | 前述观测能关联工作后再执行原八轮组合；首错保留并停止性能重复，确认具体共享阶段后只修该责任点，再验原组合与无泄漏，不延长一秒断言 |
| `quality-plan.py` 的 `runtime_definitions` 与 `quality-native-gates.py` 的 `run_runtime` | 必需名称、完整父汇总、退出码与非零执行一起判定 | 新可靠反例并入原组和缺名自检；兼容 feature/profile 合批，文档/元数据变化复用未变产品输入。容量由整批前后 guard 检查，不逐用例扫描 |

验证顺序继续使用统一入口，先运行新反例的精确 selector，转绿后按兼容 feature/profile 合批；新必需用例并入 `scripts/runtime-contracts.json` 和原框架自检：

```text
cargo test --locked -p claw-runtime --features robot --lib checkpoint::tests
cargo test --locked -p claw-runtime --features robot --lib storage_budget::tests
cargo test --locked -p claw-memory sqlite_vfs
cargo test --locked -p claw-runtime --features robot --test facade_estop_under_load --test execution_recovery_contract --test microduck_action_recovery --test robot_brain
cargo test --locked -p claw-runtime --features robot --test storage_reservation_accumulation --test embodied_concurrency_contract
```

批次边界补原备份/服务关闭、严格 Clippy、共享消费者与框架自检；输入最终固定后执行 `cargo fmt --all -- --check`、workspace Clippy/check/test 及 `python -B scripts/quality-container.py -- --stage all --strict-git-state --reuse-cargo-target`，保留既有 GUI required 要求。Unix 专项必须在唯一镜像的原生 Linux `/tmp` 实际非零执行，Windows 原生存储/SHM/恢复证据另验；不能用两平台不同输入相互替代。性能诊断与产品执行数量分别记录，阶段耗时不累加为墙钟。

收口必须同时具备根因反例、共享修复、故障与恢复结果、原一秒组合、无泄漏及同 HEAD 完整门。r42/D15 缺少原库或 model socket 输入时，只能登记可核对的等价验证及缺失项，不能标记原问题已复现或关闭。真机/HIL、长稳与物理急停仍为独立验收；媒体GC按2026-11-29要求恢复推进，其他Agent所有权、真实数据和外部发布边界保持。

### context、传输与持久视觉批次

目标是让有来源的观测进入同一请求、图、结果和恢复链，并明确哪些视觉输入实际可用。范围为原媒体/API/MCP/provider/桥、Agent/context、观测装配及网关；`src/host/provider.rs` 与 GUI 适配先交接。

| Microduck视觉路径 | 设计裁决 | 验收条件 |
| --- | --- | --- |
| 默认4096窗口的轻量监督 | 使用宿主核实的结构化感知事实，关键帧留在原MediaStore；事实与原帧、模型/规则版本和置信/未知状态关联 | 有限规则验成功/失败/未知，零额外常驻模型；不能声称具备任意视觉理解 |
| 必需原图交给视觉provider | 先证明尺寸/detail与选定provider的实际协议成本。未知provider保留现有保守估算；如有效4096窗口不能容纳，明确不可用并提出有资源证据的适配方案 | 必需图片不能静默改成文字或删掉；窗口/估算改变单独冻结审批，测试完整wire、实际usage与RSS |
| 动作前后两帧 | 保存各自session/sequence/capture及action关联，按完整聚合帧和context判定 | 两份77128 B受控帧只证明对应输入；两份165143 B原图不能由各自单帧通过推定聚合通过 |

原估算在Base64达到16384 B后固定5120 token，缩小165143 B图片并不必然降低token成本；这是默认4096窗口下必须解决的能力设计问题。原320彩色PNG、640PNG和受控灰度帧的来源分别保存，不引入运行时转码器来掩盖帧超限。

1. 在原 ToolRegistry 注册宿主选择的观测适配，真实声明 read capability、risk、来源和 local_work/completion。核验当前端点、session、单调sequence和同时间域采集年龄；run/action来自ToolExecutionContext。外部JSON字段与MediaRef hash只证明内容，不能自行认证设备或时间。
2. Binary经过原验证/存储再转MediaRef，文字与媒体顺序、MIME/Base64/isError完整保存。Anthropic原tool_result、OpenAI关联观察与Responses桥保持工具来源；临时provider观察不写回最新User历史。文本模型遇必需图片明确拒绝。
3. 复验原五相机场景和动作前后观测：图引用、checkpoint、实际wire、正文、ACK、关闭/两次重开与同ID重放一致。缺失/同长损坏、旧session/sequence、错owner/action、过期及超聚合上限分别失败；恢复不重拍、不重执行，修复文件后用新合法ID验证可用。
4. context复用原保护与条件保存，以同一请求装配冻结工具目录、媒体预留和完整消息估算，供预览、手动压缩及发送使用。净输入额度 B 为窗口扣除 system、schema、输出、headroom 与不重复新媒体；受保护消息成本 P 超过 B 时在 provider I/O 与 Session 保存前拒绝。软触发为 P + floor(0.85×(B−P))，目标为 P + floor(0.68×(B−P))；默认只保留原始完整消息组，不生成信任更高的摘要。显式 compressor 的兼容路径独立保留，不能声称其具备默认裁剪的全部保证。覆盖长线程、多轮工具、最新 User、pinned、原子组、8引用窗口及完整记忆成本；真实成本下降才计压缩，无收益不写 Session，版本冲突拒绝。
5. HTTP、封装宿主帧、checkpoint、MCP、模型桥各按真实payload/JSON/Base64开销检查。测试262143/262144/262145 B、chunked、Unicode/转义、多图和封装新增字段。413显示限制及源端处理办法，草稿可编辑；已受理context失败保留run。修改后新request_id，不同内容不能覆写旧ID，不自动重试超大请求。

响应失败在 provider 来源保持类型：400/413、完整非法 JSON 为永久错误，可确认的 5xx/传输中断才为瞬态，认证/限流/超时保留原类型；不得解析正文关键词决定重试。包装器转发原 context、取消、有界读取和资源身份，每次尝试及退避受原绝对期限约束。主运行时仍零重试，瞬态标记不授予工具或未知副作用重放权限，已建立流不重放。

截至2026-11-29，上述核心实现与框架登记已按[十五文件联合提案](../../.sisyphus/evidence/runtime-context-20261128/proposal.md)批准、精确应用并提交 `b379e1b`，十五后像与两锁匹配。Windows核心后验通过；Linux原合批并发11项、技能13项通过，动作恢复6过/1败/2原有忽略、缓存超51,953,502 B及框架NotRun仍保留。后续诊断加强后的原恢复目标7过/2原有忽略，但调整了重放起点，不能据此关闭原间歇失败根因。

GUI在早期 `f34391b` 的真实线协议与跨线程修复上接通 `session_context_preview`，展示受检查的预算、净输入额度、拒绝原因及实际压缩结果；同线程迟到压缩和预览以易失generation隔离，不取消或回滚已发出的后端压缩。当前全量前端312项、Tauri预算投影3项、GUI严格Clippy、全库fmt与原框架自检通过，来源见[本批验证汇总](../../.sisyphus/evidence/runtime-context-20261128/validation.json)。原290/307项记录保持各自输入归属；未变化组件的375/1440px渲染证据只作条件复用，原生WebView、真实模型和完整门分别验收。预览仅表示新lease下的前瞻Session，不冒充活动run固定快照；Session no-op只证明读取时匹配，不授予后续执行互斥。缓存精确退休与后验低于8GiB只证明阶段容量，未关闭完整门工作集、独立.tmp容量或VHDX物理回收。

退出条件：原图与受控图各自得到准确的接受/拒绝结果，有来源观测的有限任务完成，视觉provider和纯文字路径分别验收；持久与重启不丢来源。GUI消费者、原生WebView2/Tauri与真实模型证据分别登记，前端夹具不当作外部模型或原生后端通过。

### 等待输入、技能与观测判据批次

目标是补真正的输入等待及场景闭环，同时保证持续租约不会扩大未知动作的风险。范围为现有API/事件、graph/Agent/facade/skill、AgentClient/robotd兼容补丁及原场景；共用原执行器，不新增工作流DSL或另一lease manager。

当前源码尚无 `RunLifecycleState::WaitingInput`、输入提交的 `HostOperation` 或 `GraphCommand`。旧 `Interrupt::ExternalInput` 只有提示文字，`into_error` 将其转为 `ContextRecoveryRequired`，`GraphRunner::resume` 不推进它；这是对缺失原上下文的保护，不是可用的补充输入接口。新批次必须同时覆盖 [API 状态](../../crates/claw-api/src/runtime.rs)、[宿主操作](../../crates/claw-api/src/host.rs)、[技能声明](../../crates/claw-api/src/skill.rs)、原 graph/checkpoint/session/facade 与全部消费者。旧提示不能经字符串识别自动升级为可执行等待。

1. r24已修复的运行、未沉降、确认缺元数据与恢复状态保持。真正等待输入仅由受信技能位置声明有限字段、类型/大小、消费步骤和等待序号；普通参数非法仍在I/O前拒绝。原 `resume(run_id, approved)` 只处理WaitingConfirmation。
2. 新 `/v1/runs/{id}/input`、私有HostOperation及必要CLI/TUI/GUI进入同一个facade方法。提交包含 `submission_id`、原 `snapshot_fingerprint`、期望 `sequence` 与有限 `values`；owner、原child及等待位置从宿主持久记录取得，客户端不能指定新的动作或身份。复用原JSON大小检查及技能字段校验，完整宿主包装仍不得超过262144 B；不接受任意路径或客户端签发的MediaRef。服务端在原graph事务中持久保存submission摘要和消费位置，再推进原child。先核对原owner及已有submission：相同内容返回原回执且零执行，不同内容冲突；没有回执的新输入再检查等待状态、序号、快照、取消及原预算。已持久接收的回执在期限后仍可读取，不能因此刷新期限或重执行；迟到的新输入拒绝。输入不修改 `FrozenSkillPlan` 的原invocation/fingerprint，也不批准物理动作。
3. 输入等待释放可释放的执行资源，保留原预算、计划、媒体与恢复证据。35秒原期限不刷新；无未知副作用的耗尽按原预算错误终结，已有Prepared/Uncertain继续恢复隔离。跨小时任务由session中的明确新根请求关联原已提交结果，不能借分段自动重发未知动作。

   回执查询与继续执行必须分开：已提交输入的精确重放只读返回原回执，即使期限已过或普通准入已满也不重新派发。首次提交后的调度，以及提交已落盘但 worker 尚未启动就崩溃的恢复，使用明确的原 run 继续执行分支，继承剩余预算、lease、快照与确定性 child；不能借现有 `approved` 布尔将输入解释成动作批准。`RuntimeServices::restore_startup_quarantine` 必须从原 owned graph、等待位置及 receipt 判断合法输入等待和已接受待继续，不能只信滞后的 Session 状态，也不能放行真正的 Prepared/Uncertain。故障验收既要证明回执可读，也要证明后续 child 实际只执行一次；仅能读回回执但无法恢复推进仍为未完成。

   提交入口返回有类型的输入回执，保留 `IdempotencyConflict`、`Unavailable` 等结构化错误；回执不得伪装成 `ToolOutput` 或动作完成。共享 worker 内部可用 `Result` 保留新操作的错误，既有 command 返回及旧错误适配保持兼容，不为新增输入复制调度器。现有 `GraphOutcome` 可克隆、`ClawError` 不可克隆，不能直接增加携带该错误的变体而忽略消费者。GUI 工具投影、停止及技能等现存分支遇到输入回执必须明确拒绝，不能将其计为成功。新增枚举分支须随全部消费者编译，静态影响面清单不能代替编译证据。

4. 预览已有 `preview_skills`，未知前序值不编造。模板更新不改变等待中的原计划；structured/concise只改投影、执行等价。健康、运动写入观测、停止意图及视觉有限判据各自列成功/失败/unknown；StepsFinished只证明软件步骤，物理到达/避障/静止仍需真实传感与校准。

   输入等待整批落地时按下表检查共享实现。当前 `SkillExecutableStep.action` 是工具字符串，`SkillArgument` 已有 `Literal/Input/StepField`，`predicate_outcome` 按 builtin 工具及 `StepRecord.action` 取证；这些是现有事实，新增输入分支仍待实现。

   | 实现位置 | 最小接口与持久行为 | 同批反例 |
   | --- | --- | --- |
   | `claw-api/skill.rs`、原 skill loader | 明确区分注册工具调用与有限输入等待声明；不能把名为 `await_input` 的普通工具或提示文字当作等待。保留旧工具字符串读取与原计划指纹；字段类型、必填、枚举、数值/长度和总编码界限使用原验证器 | 未知声明、额外字段、前向引用、超大计划和非法初始参数在 I/O 前拒绝；旧技能序列化及指纹不变 |
   | `FrozenSkillPlan`、`bound_arguments`、`StepRecord` | 原 invocation/模板不改；后续字段复用 `StepField`，仅消费已持久接收的输入步骤。输入结果带独立来源，不能用客户端的 `action/healthy/application_status` 匹配 builtin 观测判据 | 伪造健康/运动 JSON 仍为 unknown；原字段消费一次、同值重放零执行；预览保留未绑定状态 |
   | 原 graph、checkpoint、Session | 原事务保存等待位置、sequence、submission 摘要与输入步骤结果；接收提交后才推进原 child。输入回执表示持久接收，后续动作仍按原 Prepared/Uncertain 规则执行。候选 graph v2/checkpoint v5 的新增字段与完整迁移一起验收，真实数据不切换 | 提交前崩溃无回执；提交后、父 checkpoint 前崩溃保留同一回执；恢复不重收、不重拍、不重发未知动作 |
   | `RuntimeFacade`、HostOperation、网关 | 原 owner/child/位置由服务端取得；先查已提交回执，再核对新输入的等待状态、原快照、序号、取消与预算。两个不同 submission_id 争同一位置时只有一个可被接受；相同 ID 的不同内容冲突 | 迟到旧回执可读；迟到新输入拒绝；取消和提交竞争分别证明提交前/后结果，零新预算及零配置重载 |
   | CLI/TUI/GUI、错误适配与原质量框架 | 同一 WaitingInput/schema/回执投影；输入、确认、恢复分别调用各自后端操作。所有消费者和旧记录读取者同步，新增必需用例并入原 `skill_scope`、`facade_skill_sequence` 与恢复目标 | 运行中及未沉降不能提交；确认不能替代输入；断流后从原快照恢复表单；空测试、缺必需用例和任何未执行平台证据均失败 |

   已接收输入的媒体随后缺失或损坏时，保留输入回执和恢复证据，后续执行明确失败或进入恢复；不能以再次提交同一输入重新采集。图锁和写许可不跨人工等待持有，原35秒期限及实际 `active_work` 沉降继续检查。上述表是待实现契约，不把旧 `ExternalInput` 转为可执行状态。
5. 原真实Tool/Kernel两连接反例覆盖move持有连接时，stop另一连接的acquire、同owner停止、取消、过期、丢ACK和人工接管。当前 [MicroduckMotionTool](../../crates/claw-tools/src/robot.rs) 的 `run_move` 新建并持有原连接；活跃move的合法 `run_stop` 核对原owner后复用该连接、session/lease及下一sequence，无活跃move时才另行observe/acquire。[AgentClient](../../crates/claw-device-bridge/src/microduck_agent.rs) 同一连接最多一个在途请求，成功stop撤销本地lease。Kernel许可、第二连接的daemon拒绝、原持有者停止、未决ACK及连接关闭仍分别验证；独立facade停止槽不保证daemon接受。不能借用其他连接lease或凭safety_action绕过仲裁；确需改变跨连接仲裁时单独冻结设备协议与身份契约。

   CodeGraph已核对 `ToolRegistry::execution_context`：当前只传trace、action、run及快照/动作指纹，没有操作者身份；`CommandRequest` 也没有principal，`GraphOwner`只绑定namespace/thread/request/trace。[私有宿主](../../src/host.rs)已核对peer UID和固定principal，并由宿主选择 `headless:{principal}` 线程。跨run停止不能把相同指纹、可指定的trace或线程字符串当principal，也不能从当前配置推断原owner。实现须复用原宿主已验证的身份绑定，再与facade的原control及完整GraphOwner对账；不新增客户端可签发的身份字段。身份不足时只允许原控制范围内有据可查的停止，跨run操作明确拒绝或进入恢复。原注册装配点只维护同设备的活跃连接位置，不另建任务、预算或配置表。停止仍先通过新动作的原durable checkpoint、能力及预算检查，再交给匹配操作者和原快照的既有持有者；其他操作者、人工接管或来源不明的连接明确拒绝或保持恢复隔离。

   活跃连接应继续由原工具future拥有，共享位置只保留弱引用及原身份；不能因工具对象保存强引用而让取消后的意图继续存活。RPC锁不跨意图等待持有，停止使用该连接的后续单调sequence，不能重新使用fresh sequence或重新acquire。每次清理比较原lease/session/action身份，旧future迟到退出不能清掉新持有者；取消与停止竞争、丢ACK、过期、人工归还及关闭排空在原motion/recovery目标联合验证。原move与stop记录分别提交，停止ACK仍不证明物理安全状态。

   | 原目标内的场景 | 必须观察的事实 |
   | --- | --- |
   | 相同指纹、不同原owner；伪造principal/线程；缺宿主绑定 | 原权限和身份检查拒绝，零socket写入，不能借用活跃连接 |
   | move保持原连接，另一连接stop/acquire；同绑定的已授权停止 | 原daemon拒绝第二连接；合法停止由原持有者发送后续sequence，move与stop各自保留durable记录 |
   | move取消与stop竞争、旧future迟到退出、停止丢ACK及新lease | 连接生命周期与实际work沉降一致；旧身份不能删除新持有者；未知停止不重发，后续普通写仍按未决状态隔离 |
   | 意图/lease过期、人工接管和归还、session更换及renew | 过期资格不能复活；归还后显式重新取得资格；不重置250ms意图、sequence或任务预算；观察与物理unknown保持 |

    上述行为已在11文件整批修复中实现、应用并本地提交 `0a8a053`，分别并入 `claw-tools` 的motion目标、原 `microduck_action_recovery` 和实际FakeIo socket/固定种子；同Mock成功不能替代真实两连接交换。[冻结提案](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/motion-owner-proposal-20261126.md)核对宿主一次绑定的已验证principal/peer UID、原facade control、完整GraphOwner、lease/profile、预算、动作参数与Prepared。共享位置仅存Weak引用，future Drop撤销资格，旧收尾不得清除新连接；跨owner、相同指纹、缺宿主绑定和错误快照均拒绝。停止使用原连接的后续sequence，move/stop分别持久化；停止ACK仍为unconfirmed。当前实施与原应用后验见统一TODO；本轮只读源码核对不等于当前HEAD重跑该整批。
6. 原停止/归还/关闭矩阵与 `agent.renew` 已在同一批实施；当前生产SDK与[daemon补丁](../../integrations/microduck/robotd-agent.patch)均有该方法。续期绑定原连接/owner/session/lease；`expires_ms` 是daemon时钟上的绝对期限，新的期限最多为接收时刻加1000 ms，且必须严格增加，不能在旧期限上累加。过期或已撤销lease不得复活，不重置动作sequence、观测或250 ms意图期限，也不延长任务期限或预算。即使控制 tick 尚未处理超期意图，续期入口也检查原意图期限及观测年龄，保持过期控制撤销。续期丢ACK或请求取消前先失效本地资格，不自动重发move/stop。覆盖同/异连接、错session/lease、停止后续期、临界过期及请求取消；未来持续控制的高频renew应在既有控制持有者处理，不由LLM逐周期调用，不新增常驻运行时线程。当前普通运动工具仍为单次有界意图，没有自动续租循环；SDK/daemon方法存在不等于持续控制或50Hz验收。

    以下保留2026-11-26隔离候选的历史验证归属，当前已应用状态以上段与统一TODO为准。[冻结契约](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/motion-owner-contract-20261126.json)绑定11个前后像和实际执行来源：原恢复7项、装配9项、scope/health37项、stop/robot23项、SDK14项、显式FakeIo facade1项，运动工具23项按完整输入哈希复用；较早SDK27项不追加到当前覆盖。原停止丢ACK用例实际shutdown/drop并重开runtime，再按原请求重放，保持run_id/Uncertain且零新socket、零provider调用。强杀辅助入口改为由父测试显式运行，缺少隔离数据根拒绝；默认ignored不计功能通过。原两连接红测、closure-12未沉降失败、closure-13编译失败及早期环境失败全部保留。隔离批严格Clippy、消费者、范围格式和两平台框架通过；当时精确补丁在11份源副本匹配后像，生产前像与index保持。随后已完成应用、Windows后验及本地提交；facade等文件又有后续变更，原整文件摘要不能冒充当前HEAD全量重跑。客户端取消、丢回复、过期意图及daemon原仲裁锁下的身份/期限契约继续保留；持续控制与50Hz仍独立验收。
7. FakeIo/API47固定种子覆盖busy、切换skip、错action/session、旧观测和迟到结果。分别测命令尝试/接受Hz、robotd实际tick、抖动、租约边界及停止可用；47.72 Hz、49.854 Hz等不同输入不互相替代，消除235次拒绝不直接证明50 Hz。

退出条件：输入/确认/恢复各操作可用且原身份不变，重复/重启零重复动作；巡检、受限意图、动作后观测和停止都有有限结果。续期若未证明停止与接管保证则保持不可用；真机身份/校准、50 Hz控制与物理急停另验，不伪造成功。

### 媒体、备份、迁移与事件记忆批次

目标是保证已提交结果可读、满额可诊断、恢复源完整，并让历史数据具有明确生命周期。复用MediaStore、原维护worker、SQLite/FTS5/MemoryRouter及现有备份/迁移，不增加服务栈。媒体GC已恢复实施；完整存储验收仍须取得本批公平分页、引用保护、事务故障和恢复证据。

| 对象 | 回收责任与保护 | 待补的精确契约 |
| --- | --- | --- |
| 媒体对象/受管临时文件 | MediaStore；当前任务、session窗口、checkpoint、未决动作、尾记录、收藏及备份引用保护 | 对象分页、孤儿扫描进度、pending_delete与实际删除恢复，不能按扩展名删除 |
| request/graph/终态事件 | 原session retention/checkpoint；有真实工作或未决恢复不收集 | 原TTL/数量和CollectionBudget，ACK后最小receipt保持去重；不按终态文字提前清理 |
| 配对DB/媒体备份 | StateBackupManager；完整同代manifest和独立媒体副本 | 最近有效代与恢复使用者保护，旧代按原retention实际删除；半成品不能挤掉唯一有效代 |
| FileTool/config前像 | 既有写入receipt及配置保留规则 | FileTool相邻前像当前无集中catalog，不全工作区扫描删除；先证实owner、精确路径、当前恢复使用者再冻结受管回收。来源不明保留 |
| 运行诊断/审计 | 原各自log manager与审计链 | 只回收精确受管命名与合格截止项；保留链锚、未决与恢复引用，普通日志不清审计 |
| 构建缓存/测试临时文件 | 工作区所有者维护，属于第六批 | 与运行媒体GC分开；无消费者且可重建才精确清理，唯一失败现场不作缓存 |

GC完整候选需同时解决两种饥饿，并约束查询本身的工作量。对象复用既有 `id` 主键做稳定keyset分页，每次先读取至多32条原始记录，再判断资格及保护；游标按原始页末行推进，即使整页均不合格也能继续，页尾回绕，重开可安全重复。此处显式替代原 `created_at,id` 候选顺序，年龄/retention和保护条件不变；不新增索引、schema或持久任务表。独立隔离SQLite对比已证明先在WHERE筛资格再LIMIT会在稀疏资格下全表扫描；该实验不代替产品测试或性能保证。目录不能每轮只取read_dir的相同前512项；在既有维护持有者中保留一个ReadDir进度，每轮最多评估512项，覆盖目录变化、提前达到32删除上限、EOF和重开。游标不授予删除权，删除前重新核对真实引用和原操作锁；无法取得恢复写入预约时不删文件。

90%高水位、75%目标低水位按联合128 MiB和文件32 MiB实际占用验收；SQLite未缩页或保护内容占满时可达不到低水位，明确拒绝新增媒体并保持现存可读。恢复预留不可挪用；离线压缩如确有必要，先计算临时空间、排空和独占，不在活跃任务中无预约VACUUM。GC完整设计和删除/恢复故障验收仍未收齐；当前不应用旧单文件候选。后续按整批可恢复证据推进，不再以本批再次确认为阻塞。

| 真实窗口 | 子进程握手与故障后结果 | 原测试归属 |
| --- | --- | --- |
| 媒体临时写/同步/发布、graph引用/action事务前后 | 握手确认原data_root/owner/run/action/nonce及事务到达；提交前可辨孤儿，提交后原长度/hash媒体完整 | media/graph、原camera与storage_acceptance |
| 备份DB/媒体同步、目录与共同manifest发布 | 上一有效pair保留；只有完整同代可选；取消等待者不提前释放worker锁 | backup、sqlite_backup、原恢复窗口 |
| restore隔离原件、媒体复制、两DB激活之间 | 替换前pending标记已持久；跨代/损坏标记阻断；原件和旁文件可回查 | backup/runtime_services |
| 迁移转换、提交、切换与重启 | 只用旧库副本与一次preimage；未知原scope进入RecoveryRequired，失败不换空库 | migration、原恢复契约 |
| pending_delete、unlink、目录sync及对象退休 | 已保护引用不删，中断删除可完成或保留明确状态，第二次重开仍一致 | 原media/CollectionBudget；本批GC执行者与独立验证者共同验收 |

每个窗口先使用原测试可执行文件和固定cfg(test)钩子，父进程只强杀自己的Child并wait/reap；超时/断言失败也收尾。两次重开同一 `RuntimeServices::data_root()`，核对quick_check、引用、哈希、原快照/预算、锁释放和零重拍/重执行。现有错误注入或PairSnapshotPause只证明实际暂停位置，不替代全部真实强杀。首错沿原512文件/32 MiB上限保存一份，成功数据收尾，不重复整库备份。

事件摘要只从已提交的结果/观测生成，原event/run/action身份去重，失败与unknown保留来源。时间/设备过滤先复用metadata/source和有界标签；记录timestamp不冒充事实有效期，旧session、冲突、过期和待审经验不作为当前动作依据。中文短词、多义词和LIMIT前过滤用明确场景验；无实证需求不加分词/向量服务。摘要不消耗额外模型额度，ACK/重放不再抽取。

退出条件：上述窗口各有实际故障和两次重开证据，备份含媒体且旧代retention有效，版本/读取者与graph v2、AgentCheckpoint v5、ledger v3原目标核对一致。新输入形状如不兼容须先冻结读取拒绝与迁移矩阵，不能盲目继续升版本。真实数据切换另批授权；暂缓GC的公平性/删除验收保持开放。

### 测试框架、资源、清理与集成批次

本批先收口治理与客户端，再测候选资源、升级和完整门。测试审查贯穿前五批；此处收齐全库未审范围。文件所有权先交接，不能为追求干净树覆盖其他Agent或自动暂存/提交。

1. 治理工具profile的持久更新与Applied优先放在原同库事务，随后在原agent_state_gate内发布内存投影；模型配置与governance不在同一存储，沿现有ledger记录本次应用位置/候选指纹，复用activation mutex和generation CAS。强杀后仅在原意图、配置及后像均可证明时补记Applied，不重复activate；前像未动为未应用，其他状态明确待恢复。metadata不足才提出最小兼容扩展，不建立第二执行器或保存敏感候选正文。
2. GUI/TUI/CLI/HTTP统一错误：413保留可编辑草稿，ACK Busy保留正文与原ID，确认/输入/恢复分别提供合法操作，gap回到真实snapshot。接通已有Tauri应用命令时显示实际候选、审批与Applied结果；活跃lease保持。按ui-ux-pro-max复用语义token、可见焦点、键盘/44px目标、loading/error/empty与reduced-motion；五项npm检查、桌面/移动渲染、原生Tauri证据分别验。
3. T13先核对camera/NPU/ONNX/模型进程及其生命周期，不把 `suspend_optional_work` 等同于停止独立工作者。源端一处最新帧、每适配器一次在途推理，丢弃过期结果，关键帧另入原持久链。降载由原持有者暂停并等待沉降；恢复仅启用新工作，连续健康60秒机制复用。实际热阈值/滞回、内存预留及控制参数从板卡规格、thermal trip和当前配置冻结；88.1°C/177.9 MiB与93.8°C记录不改成未经证明的85°C/250 MiB门。先短时故障/恢复，再8h/24h；始终区分RPC发送率与robotd tick，真机控制单独验。
4. 文字、显式技能、视觉、八并发/故障恢复分别量当前release产物RSS/PSS、线程、CPU、调用、wire/序列化、DB/WAL/媒体/备份/预约峰值。一次预热三次中位，冷/热分开；压力保留p95/p99及采样数。旧dev/robot的60.012 MiB不能冒充当前release或视觉开销。
5. 按实际linked feature/依赖和link map定位5 MiB差额，再决定最小可选模块/重复实现收敛。保留unwind、恢复、安全及serve/gateway；已strip产物不再次strip，旧z全依赖实验不重做，不改变5 MiB守卫。双架构loader、私有SQLite、manifest未覆盖/FILE-COUNT溢出、真实包probe和serve帮助均验。
6. 先盘点原capacity、活跃Cargo/npm/测试消费者与各目录所有者；每项缓存/死脚本有精确路径、生成来源、静态/动态引用和恢复方式。可重建且无人使用的产物直接清理，不造全量备份；用户数据、唯一失败、未决和别人的NPU/wheel保留。唯一镜像及原Cargo缓存复用，预估本轮增量容不下时不启动构建；不全局prune、不重做已验收VHDX压缩。
7. 全库按API/存储、runtime、providers/MCP/device、host/gateway/CLI、GUI/TUI、shell/profile的真实模块依次审查测试。每项记录产品路径、独立断言、故障是否发生、平台/feature、保留/合并/删除原因；同Mock自证用例合入产品目标，独立信任边界/时序/helper保留。复用现有inventory及quality-contracts，兼容批次执行一次；零测试、全跳过、必需用例缺失、子输出混入、截断、输入漂移都失败。静态库存不宣称全库语义已审完。
8. 输入稳定后执行全部required门；原完整门失败逐项关联修复，不用新局部通过覆盖。最后检查untracked功能源码归属、README/DEV/架构/SECURITY事实、锁文件及dirty。完整门、干净树和适用原生/人工证据一致才具备VERIFIED资格；真机条件缺失不补假通过。升级执行按第12节。

本地提交和文件管理纳入同一收口批次。当前分支为 `codex/workspace-closure-20261127`，依赖完整基础、原连接停止/owner/续期、启动预算/输出完成及存储必需回归已分批提交，文档状态保存至 `d874c0d`。[工作树规范化凭据](../../.tmp/closure-20261123/production-closure-20261127/workspace-normalization.json)确认177个已提交路径归位、dirty从270降为93；main引用、范围外397个index条目和全部工作文件字节保持。仍保留另一所有者的暂存删除与GUI、deploy等剩余改动；后续只提交经审查和验证的精确范围。容量、完整门与适用外部证据未收齐，当前不具备发布资格。继续复用该分支，不按测试轮次创建分支或全量源码备份。

| 源码提交的顺序与范围 | 入库前必须满足的依赖和检查 |
| --- | --- |
| 部署/探测基础：`claw-deploy-core`、`claw-probe-core`、`xtask`和唯一镜像/门禁入口 | 先确认原暂存文件归属；Cargo workspace注册、lock及脚本调用链一并核对，manifest只纳入本批依赖变化。原产物逐字节回归、ShellCheck/自证及Docker契约通过；`deploy/`另一所有者内容继续单独交接。 |
| 统一API与已批准运行时：`claw-api`、runtime/tool/graph/checkpoint/session/storage/media和受影响消费者 | 从批准和应用凭据提取精确差异；共享API的所有构造者、序列化及CLI/TUI/GUI消费者必须随同编译。先把前置实现纳入可编译内容树，再提交依赖它们的设备候选。媒体GC按本批后像及独立验证单独集成，不混入历史未验候选。 |
| 原连接停止、受信owner与续期11文件候选 | 11前像/后像、Windows后验及Linux原输入核对成立，原停止/恢复/取消和FakeIo框架实际执行。原35秒任务预算、250ms意图、停止unconfirmed及Uncertain零重发保持；不把原helper空跑计成功。 |
| 启动可行性/实际准入及provider输出完成候选 | [启动/准入提案](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/runtime-readiness-proposal-20261126.md)和[输出完成提案](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/provider-completion-proposal-20261126.md)已在运动后像上三方合并应用、两平台后验并提交 `48fa758`。合并绑定 `924afa9d5c6c6df7708c8ab105f1b34f2f96382f517dce65552ba676fec495c1`；保留原owner和恢复用例，旧候选未直接覆盖。 |
| 测试/消费者与发布资格收口 | GUI、provider、restart、NPU与部署修改先取得所有者交接；真实待提交内容树经独立验证副本执行适用门，记录feature/profile、锁和输入。全库未追踪源码及夹具归属明确后才入库；先修失败，不绕过hook、静态门或required门。 |

每笔源码提交须列出精确路径和必要hunk、原作者/当前写入者、前后像、依赖、命令/退出码、证据引用和撤销方法。暂存的内容树必须等于已验候选，任何未归属、未批准或后续写入都保留在原树并列为未解决项。专用分支上的commit只记录当前批次，main整合留到依赖与文件交接完成；本地提交授权不包含push、发布、切换真实数据或删除其他所有者文件。回退新增提交采用精确revert；提交前的错误只撤销本任务匹配的差异，不reset或覆盖原暂存区。

文件按实际用途管理：功能源码/测试/config及合法夹具纳入Git；一次构建缓存由原所有权marker和容量守卫管理；`.tmp`仅保存一份必要输入、实际过程结果和可复现首错；`.sisyphus/evidence`集中保留摘要、输入/日志哈希、审批和恢复引用，不重复复制完整日志。runtime数据库、WAL、媒体、审计、备份与未决状态按原生命周期保护；根目录ONNX、GUI字体/图标和`deploy/`当前归属未交接，不能归为普通缓存。

2026-11-27 已按[精确清理凭据](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/generated-retirement-20261127.json)退休一份可重建编译缓存与11份补丁校验副本，逻辑279,567,198 B；D盘可用空间增加279,584,768 B。路径、SHA-256、生成来源、重建入口、零消费者和独占文件检查均登记，原缓存receipt、候选、红测与失败/恢复证据保留。[原容量门复验](../../.tmp/closure-20261123/workspace-management-20261127/capacity.json)仍退出1，target、`.tmp`、evidence及受管总量各自超限；它与2026-11-25历史测量不属同一状态，本批未重新测外置缓存。媒体 GC 保持整批设计未完成状态；此前容量批未批准历史报告归档，本次12份过期报告已按最新直接推进授权统一归档；后续先核对超限目录的当前所有者及实际消费者，保留来源不明与受保护内容，不通过扩大额度或删除保护内容获得整洁状态。

阶段验证复用原命令，新增场景并入这些目标及原host/gateway/GUI测试，以下名称不是新增完成数量：

```text
cargo test --locked -p claw-runtime --features robot --lib agent::tests
cargo test --locked -p claw-runtime --features robot --test storage_reservation_accumulation --test facade_estop_under_load --test embodied_concurrency_contract
cargo test --locked -p claw-runtime --features robot --test microduck_health --test microduck_action_recovery --test skill_scope --test facade_skill_sequence
cargo test --locked -p claw-runtime --features robot --lib media::tests
cargo test --locked -p claw-runtime --features robot --lib backup::tests
cargo test --locked -p claw-providers
python -B scripts/quality-native-gates.py --gate runtime-test-evidence-contract
python -B scripts/quality-native-gates.py --gate test-execution-contract
```

Windows经已可用的MSVC入口执行；Unix目标必须在唯一Linux镜像非零运行。先跑受影响红测，转绿后跑同批消费者/故障，阶段边界扩大集成；只有源码、锁、配置、工具链、平台/features/profile、夹具及对应产物均未变的证据可复用。缓存污染时仅退休已证明受影响的本批产物，不整体重置。

退出条件：六批软件场景、恢复、消费者、性能和容量分别有事实依据；全部适用门、当前产物与源码归属收齐。计划中的外部验收和明确暂缓不会因checkbox数量减少而自动关闭。

## 12. 部署后的升级、回退与迭代

升级复用原bundle/manifest、Config、RuntimeFacade生命周期、RestartRegistry、备份及storage-migrate，不增加常驻升级守护。以下是待执行契约；本次没有部署、烧录、切换真实数据或申请新的重启许可。deploy/host/restart的写入先交接。

最新重启空窗与当前机制要分别核对。`request_restart`要求旧进程已退出，并计入2次/15分钟、4次/小时；不能在旧宿主运行时先申请。`register_current_process`可消费已有有效permit_pending，并取得原owner锁；配置或socket导致注册前失败时，不应由脚本再次申请相同许可、反复消耗次数。先在对应旧/新产物上复现，再决定是否存在核心机制缺陷；源码当前行为不能倒推旧板唯一根因。

| 顺序 | 操作与明确前置条件 | 失败/回退语义及验收 |
| --- | --- | --- |
| 候选准备 | 同一源码/锁、features/profile/架构、5MiB及完整包、私有SQLite/loader、manifest/FILE-COUNT、协议和数据读取矩阵 | 缺文件、未覆盖文件、错误库/架构、未知格式或不匹配证据拒绝；保留唯一当前有效包 |
| 运行中预检 | 读取真实config路径/优先级/来源，验证window/output/schema和端点；核对restart-state、当前PID/boot/owner、次数与pending、磁盘/备份容量 | 预检失败保持旧服务运行；读取不计重启、不消费任务预算。余量预检不能代替停止后的原锁校验 |
| 排空 | 原Quiescing拒绝新准入，取消/结算实际工作，保留未决动作/ACK；确认active_work、worker和文件句柄已沉降 | 排空失败保持隔离与可读诊断；不强杀后声称已排空，不删除恢复/控制记录 |
| 许可与socket | 确認旧PID已退出并关闭，使用原owner锁。已有本次有效pending直接留给register；没有pending才按原限额申请一次。socket仅在证明原服务停、路径/owner匹配后处理 | 不重复计数、不清空ledger、不伪造旧PID已退出。竞争者、PID复用、clock rollback、权限或不明pending明确拒绝 |
| 数据与迁移 | 原受管根取得独占写权限；预约一次可恢复preimage，校验pair/媒体/manifest；用旧库副本先验storage-migrate | 满盘、其他writer、缺媒体或未知原scope不迁移；Prepared/Uncertain保持RecoveryRequired；不创建空库 |
| 安装与切换 | 新包置于候选运行目录；配置发现路径与模板按真实预算验证，不统一填512。迁移完整验证后切换既有服务目录 | 切换前保留旧有效目录；跨文件发布有原待恢复记录。数据不兼容旧程序时拒绝二进制回退，不重打镜像替代runtime修复 |
| 首启与就绪 | 注册消费原许可，验证产物/config快照、PID/cgroup、boot/设备session、只读health、模型非空结果、原媒体/待ACK/重放、恢复投影 | 端口/runtime200或health不单独代表模型可用；未知动作仍隔离。首启失败保存原许可/错误和一份现场 |
| 一次兼容回退 | 仅在旧二进制可读当前数据、无未对账新效果、原pending仍有效或有合法新许可时执行；核对与停止候选相同的owner边界 | 注册前失败可复用原pending，不再次申请；注册后失败没有该pending，仍受原限额。条件不成立保留只读恢复，不无限重启或恢复快照抹掉外部效果 |
| 后续迭代 | 同session关联有界新请求与原已提交结果；配置/profile/技能变更只影响新lease，记录候选/源码/锁/产物与缺陷证据 | 原确认/输入/恢复不刷新35秒期限。下一段明确新根身份和授权，不能借分段重发未知动作或重新解释旧checkpoint |

软件故障演练至少覆盖：预检无余量而旧服务仍可用；旧进程活跃/复用PID/错误boot拒绝；permit写入后强杀；配置或socket在注册前失败后pending只消费一次；注册后失败仍受限；服务切换/迁移每个提交边界强杀；模型断供后恢复、新请求成功及旧ID零执行。原socket冲突和“停旧后无法启动”记录保留，不通过扩大重启次数或删除状态绕过。

模型/工具profile治理与bundle升级分别验收。优先让profile及Applied在原SQLite事务一致；模型应用沿原activation CAS与governance应用位置对账，只有相同原意图和已验证后像才能补记Applied，不重复激活。审批拒绝、stale fingerprint、并发变更、保存失败、Applied失败、重启与旧lease均在前端接通前验证；其他domain不提供任意源码自动更新。

运行后升级的可用性、兼容性和自愈必须有实际结果。首轮软件闭环为巡检、受限意图、动作后观测、停止、持久视觉、确认/输入续跑及重启恢复；有限判据的物理unknown保持。真机身份/校准、HIL、真实模型/WAN、50Hz控制与8h/24h长稳是独立资格，不能用软件演练或5分钟成功替代。

## 13. 框架借鉴、证据与交付

本轮于 2026-11-24 只读抓取七个仓库的默认分支 HEAD，并将 README 钉到该 commit。下表日期为上游 commit 的 UTC 日期，短 SHA 仅用于阅读，完整 SHA、正文哈希与抓取时间见[本轮设计对照登记](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/recovery-validation.json)。公开文档与仓库实现分别记录，不能假定发布页等于该 commit。

| 一手参考与版本 | 本轮核实的设计思想 | 本仓库裁决及验证归属 |
| --- | --- | --- |
| [LangGraph c6335a4](https://github.com/langchain-ai/langgraph/blob/c6335a4255dc1d8abc25a7677f9c072c7ab27b9c/README.md)，2026-11-20；[中断](https://docs.langchain.com/oss/python/langgraph/interrupts)、[checkpointers](https://docs.langchain.com/oss/python/langgraph/checkpointers) | 有状态执行、checkpoint 与明确中断。文档说明恢复会从中断节点开头重跑，历史 replay 可重执行后续节点；JSON Schema 字典本身不验证恢复输入 | 采用结构化等待、原身份和宿主输入校验；本仓库的结果重放仍为零执行。并入 graph/skill/facade 原确认、重复输入、Prepared/Uncertain 与重启反例，不移植无限等待或历史再执行 |
| [Agents SDK 96b2799](https://github.com/openai/openai-agents-python/blob/96b27992a8aaf8cb29244f5e0d90a5b6c7d2373f/docs/human_in_the_loop.md)，2026-11-23 | 持久 RunState、服务器保存批准、绑定 pending call、定义版本。文档明确反序列化不认证所有者，批准不保证外部副作用 exactly-once | 复用原 owner、sequence、快照和 durable Prepared；客户端不替换执行状态。覆盖跨 owner、重放决定、审批后强杀及旧定义恢复；目的端没有有效去重/权威对账时保持 Uncertain |
| [RPent c5876ae](https://github.com/RLinf/RPent/blob/c5876ae37835013b5fc85c48321830ad54352f02/README.md)，2026-11-20 | 感知、推理、记忆、执行组织为工具；两层任务记忆按需读取。README 明确公开 memory 随分支且没有固定 data revision | 采用真实观测、有限任务判据和按需技能投影，保留原两次模型预算；本地技能、任务输入与证据须冻结版本。上传旧图、工具 ACK、模型总结都不能签发物理成功 |
| [Hindsight 065b164](https://github.com/vectorize-io/hindsight/blob/065b1642dce1d8ffb5d3e87d5092ac173038b191/README.md)，2026-11-23 | retain/recall/reflect；语义、BM25、图和时间检索；带支持证据的 observations 与后台 mental models。完整栈采用 PostgreSQL/pgvector 或 Oracle，并有独立模型 | 采用事件摘要、来源回查、时效与冲突处理，复用 SQLite/FTS5、MemoryRouter 和现有维护 worker。待审、预算、中文词面和重复事件分别验收；不把完整服务栈装入约 1 GiB 板端 |
| [Deep Agents efba634](https://github.com/langchain-ai/deepagents/blob/efba634640e75a901d35d85e05c8f2f7c91909de/README.md)，2026-11-23 | harness 提供按需 skills、context offload、持久记忆和 subagents；工具与 sandbox 才是实际执行边界 | 复用原技能目录和媒体引用的有界投影；来源、权限、取消与预算仍由原 kernel/facade 执行。先完成需要的单运行闭环，不默认新增多 Agent、任意文件旁路或另一张任务表 |
| [LeRobot c2a086e](https://github.com/huggingface/lerobot/blob/c2a086e24fa20911bf060ee5cffbc0e1dbfd96ad/README.md)，2026-11-23；[官方异步指南](https://huggingface.co/docs/lerobot/main/en/async) | README 定义机器人 observation/action 接口与数据/评估链；官方 main 指南讨论动作队列和异步推理，原钉值文档路径返回 404，不能据指南断言该 commit 的实现保证 | 借鉴控制和感知分层，首轮采用最新帧与一次在途推理；动作队列须另有控制契约才能接入。T13 按同产物验证陈旧结果、取消沉降、实际控制 tick、热保护及停止 |
| [OpenPI 215abfb](https://github.com/Physical-Intelligence/openpi/blob/215abfb217dbac7d5f1273282331b9b1866c0479/README.md)，2026-08-24 | 策略模型与可选远端推理；README 的推理资源要求为 NVIDIA GPU 显存大于 8 GB | 保留后续远端策略适配方向，控制期限和实际反馈由板端负责。首轮不增加常驻 VLA；将来接入须验协议、延迟、失联及 stale action，不以 GPU 指标推导板端收益 |

既有 [RLinf](https://github.com/RLinf/RLinf)、[ros2_control](https://control.ros.org/rolling/doc/ros2_control/controller_manager/doc/userdoc.html)、[Nav2](https://docs.nav2.org/)、[GR00T](https://github.com/NVIDIA/Isaac-GR00T)、[Isaac ROS](https://nvidia-isaac-ros.github.io/getting_started/index.html) 和 [OM1](https://github.com/OpenMind/OM1) 继续作为可选控制、导航与平台参考，本轮未更新它们的实现对照。没有定位/导航场景或硬件资源依据时不增加相关服务。

收敛顺序继续沿用第11节依赖：本地备份预约与ACK r5已按定向批准应用，两平台原合并命令各8条退出0、各104项产品测试通过，记录见原批次的`recovery-validation.json`。图中断r24和上下文候选已有对应后验；当前媒体生命周期、停止/恢复/有限输入、context/持久视觉三组按文件所有权并行，事件记忆和剩余强杀窗口按相同配对接续，再做原负载和完整门。媒体GC已恢复推进，其他通过不能关闭完整存储验收。每种新功能合并入现有Cargo/GUI/协议目标；独立验证者定义期望并核同次实际执行，合并共享输入避免重复编译，不新增只重复原成功路径的测试或镜像。

原始资料复用 `.tmp/closure-20261123/agent-design-reference*-20261124.json` 的有界抓取；durable-execution 文档已重定向 persistence，GitHub docs 目录请求的限流和缺失页保留为未取得资料，不继续重复请求。比较没有外部框架部署、同设备性能对拍或跨框架安全审计；上述性能方向均是待测设计，不能转记为本板收益。

旧验证继续引用 [统一镜像证据](D:/Destop/test/fsq-claw/.sisyphus/evidence/microduck-integrated-20261119/validation/20261121-unified-image/report.md)。Linux runtime robot 库729/0/0仅代表该次稳定输入；全库required、真机、5 MiB发布资格和上述待办保持独立。

2026-11-22 设计与框架修复证据保留于 [原设计批次](D:/Destop/test/fsq-claw/.sisyphus/evidence/microduck-integrated-20261119/validation/20261122-integrated-design/)。2026-11-23 整批修订、已应用链和暂缓决定见 [当前批次记录](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/report.md)。每批只记录一份输入、必要失败现场和执行日志，引用已有证据而不复制。新库与旧库副本由隔离 fixture 管理；测试结束清理临时日志，不清理用户数据或唯一失败现场。

交付登记必须包含目标、范围/不修改、HEAD/dirty、锁文件、命令/退出码、平台/features/profile、输入与产物hash、风险和下一步。声明功能或发布通过前必须有独立执行证据。

## 图中断与前像归档深审续验（2026-11-24 历史记录）

图中断当前为隔离 r10，原 owner/额度/旧 API 取消反例及确认位置、子动作身份已核对，10 项针对性用例通过；扩大原库回归 95 passed / 1 failed，ECC shutdown 的四个运行槽仍有一个占用而控制已清空。r9 的既有通过不能覆盖此失败；最终应用审批暂停，继续在原期限下定位实际持有者和关闭排空。历史前像归档已补发布前进程终止恢复，16 项 Windows 临时副本自检全过，真实数据仍待定向批准。详细事实和下一步集中在 `.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/graph-interruption-review-20261124.md`；当前机器状态登记于同目录 `recovery-validation.json`，不增加另一份 TODO。媒体 GC 继续暂缓，完整门、真机和 VHDX 压缩未完成。


## 原持久写入与急停准备的优化约束（2026-11-26）

下面是WAL应用前的设计约束和诊断历史。九文件WAL预约/授权合并已按原定向批准应用并有Windows后验，当前事实见 [原应用凭据](../../.tmp/closure-20261123/wal-write-application-20261126.json)；本段不再表示候选待批。原一秒准备反例及D15匹配输入仍未关闭，后续验收使用第11节。

原 Linux 失败发生在停止提交前：运行槽已满，但第四个普通工具仍在 `authorize_tool`。有效诊断显示原八轮 4,059 次账本发布，文件和目录同步累计约 26.9 秒，扫描约 0.44 秒，本地 mutex 等待约 11.46 秒；阶段嵌套且等待可重叠，不能相加。此次通过不消除原失败，也不证明板端 D15 的唯一根因。

沿共享 `StorageBudget` 和 `StorageReservation` 审查一次写入的完整转换：`reserve_sync`/`reserve_tail_sync`/`consume_tail_sync` 先发布空间承诺，`issue_wal_allocation_sync` 再发布 receipt_required，最终 `finish_sync`/`finish_tail_sync` 凭实际 WAL 回执结算。优先评估同一 writer 的预约与 WAL 授权能否合成一次原子持久转换。取消发生在预约返回、allocation 取得及实际 SQLite 写入之间时，仍须证明原许可归属、零未授权 I/O、未沉降保护和重启恢复；不能以提前制造零增长回执、移除同步或默认重试换取耗时下降。没有完整反例和具体提案之前，生产写入协议保持。

优化候选复用原压力、原 `storage_reservation_accumulation`、VFS/尾记录故障、跨进程强杀和停止目标；验证正常路径、取消与失效回执，量化每笔实际写入的持久发布次数、持锁时间和总墙钟。源端协议、额度、格式、线程及发布守卫保持既有约束。真实一秒反例持续保留，完成后先审查匹配输入与未决状态，再提出对应范围的定向审批，不另建账本或测试执行框架。

本阶段的新旧超时对照、原八轮及严格 Clippy 已通过，停止不回复时仍保留真实失败状态，同时证明原停止任务 abort/join、关闭与资源归零。当前正常路径停止 p95 为 459.162 ms；该单次原生软件结果不关闭旧准备失败，也不证明真机停止。共享调用面已核对：`reserve_managed_graph_request`、Session 的受管记忆写入、`ManagedWalReservation::new/add` 及同步保留清理均使用原预约和 WAL 授权。不采用预约时无条件预签发 allocation 的单点改法：调用者可能仅预约后取消，原 `commit/release` 与真正交给 VFS 的 receipt 必须仍可区分。若合并这两个持久转换，应在受信 writer 的入口一次持久发布原 owner、额度与 receipt_required，并在返回前保持同一工作许可；未使用、已绑定和状态未知的授权必须分别验证，未知路径继续保护原预约。在具体候选与取消/崩溃反例冻结前，仅更新设计和验证记录，不改变生产预约接口、配置或额度。
