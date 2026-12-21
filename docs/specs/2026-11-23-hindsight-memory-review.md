# Hindsight 与 Microduck 记忆集成核对（2026-11-23）

> 状态（2026-12-19）：历史核对记录（结论已落地为现有 SQLite/FTS5 + MemoryRouter/ECC 设计；Hindsight 仅为可选外部服务）。当前事实以 [STATUS.md](../STATUS.md) 与 [CLAW_RUNTIME_ARCHITECTURE.md](../CLAW_RUNTIME_ARCHITECTURE.md) 为准。

结论：采用其可追溯证据、有界召回和从已验证事件形成经验的设计思路，继续完善现有 SQLite/FTS5、MemoryRouter 和 ECC。当前不把 Hindsight 完整服务、自动 LLM wrapper 或本地模型加入 Microduck 默认运行时和统一验证镜像。外部 Hindsight 仅作为后续有独立需求及验收的可选知识服务。

本轮六文件读路径候选已定向批准并应用，Linux 419 项、Windows 418 项零失败，两平台三包严格 Clippy通过；应用链和输入/日志摘要见 [当前汇总](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/scope-validation.json)。后文的前置 SQLite 探针和早期计数是历史证据；完整事件记忆、中文语义检索、视觉链及发布资格仍未验收。剩余工作按 [整批设计](2026-11-22-microduck-integrated-design.md) 的依赖顺序推进，不另建 Hindsight 实施栈。

核对版本为 [vectorize-io/hindsight@62a03bfc96f175e9ac155acc72f292bed9ac4449](https://github.com/vectorize-io/hindsight/tree/62a03bfc96f175e9ac155acc72f292bed9ac4449)，对应 Python 包声明版本 1.2.3、MIT 许可。源文件 URL、字节数及 SHA-256 登记在 `.tmp/closure-20261123/hindsight/snapshot.json`；本报告以该提交为依据，不跟随浮动 latest。

## 已核对的实现与成本

| 机制 | 上游依据 | 对本仓库的裁决 |
| --- | --- | --- |
| retain | `retain_async` 复用 `retain_batch_async`，传递 bank、document、event date 及认证 RequestContext；文档明确描述 LLM 事实抽取 | 复用当前请求内的 memory 写入与原 trace，不在每次模型调用后另起未计费的抽取任务 |
| recall | memories store 的 `recall_unified` 聚合语义、关键词、关系与时间检索；之后融合及重排 | 先保持现有 FTS5 与 MemoryRouter。出现可复现的词面遗漏后，才比较额外检索的增益与成本 |
| observations | 文档描述整合事实并保存引用、原文与证明数量 | 借鉴来源和事件证据；历史记忆不能签发当前设备观测、动作完成或物理目标成功 |
| reflect / mental models | reflect 进行分析；mental model 可持久化后直接读取，刷新仍需后台工作 | 优先复用 ECC 待审候选和已保存摘要；不让反思自动改变 skill、prompt、权限或恢复记录 |
| banks / tags | bank 和 RequestContext 贯穿 API；检索有标签与时间过滤 | bank 名称和远端标签不能替代本地 owner、capability 或审批。外部学习内容进入未信任、待审范围 |
| 部署 | PostgreSQL/pgvector 或 Oracle；Python embedded 使用 pg0，不是无数据库的 Rust 库 | 不替换原 SQLite，也不将业务记忆库兼作执行 graph、ledger 或 checkpoint |
| Python 成本 | `hindsight-api-slim` 声明 53 项直接基础依赖；`hindsight-api` 与 `hindsight-all` 默认依赖 slim 的 `[all]`，包含 local-ml、local-onnx、embedded-db | 默认包会引入模型与数据库依赖，不能用“embedded”一词推断符合板端轻量要求 |
| 模型 | README 声明 decision 0.8B、reranker 114M、embedding 112M 参数，许可分别为 Apache 2.0、MIT、MIT | 参数数来自上游，尚无本设备 RSS、延迟或耗电实测，不能列为轻量验收通过 |

上游 LongMemEval 等结果用于衡量长期记忆问答，不能证明 Microduck 的动作闭环、50 Hz 控制、恢复正确性或当前请求的时限。上游 README 的性能及隔离声明也不能代替本仓库的执行测试。

## 与现有运行时的接点

现有 `Agent::recall_memories` 每请求调用原 Memory 搜索，最多请求八条结果，再用 MemoryRouter 的当前预算筛选。结果以带来源的 JSON 和明确警告进入普通 User evidence 消息，名称为 `retrieved_memory`，在实际用户请求之前；它不进入 pinned/system 区。

MemoryRouter 已按 procedural、semantic、episodic 分层，过滤 `review_required` 和 `rejected_candidate`。ECC 经验候选须有环境结果及人工审查，不能仅由模型自述产生可执行知识。此次复验这些既有机制，并增加来源序列化、有界去重及真实 SQLite 到路由器的跨层测试。

核对中发现实际检索缺陷：SQLite FTS5 的 `bm25` 为负数，原 `1 / (1 + rank)` 产生超过 1 的分数，两个真实命中为 1.0000019 与 1.0000006；MemoryRouter 将它们都裁为 1，失去相关性差异。`SqliteMemory::search` 现在以负 rank 的非负相关度作有界归一化。真实数据库红测先以 exit 101 失败，修复后两平台原 memory 库通过，跨层测试验证同一重要度与类别下较强命中仍优先。该首个分数修复没有改变 SQL、格式、写入或路由权重；后续六文件候选另修复字面查询和 LIMIT 前过滤，不混用两批范围，也没有测得检索延迟改善。

该分数用于词面相关性排序，不表示事实置信度、记忆已被审查或当前任务成功概率。

当前 token 选择采用估算，完整 provider 请求仍须通过上下文和编码帧上限；引用和元数据不会免除最终大小检查。`source` 字符串是历史出处，不是设备身份凭证；source 中出现 run/action 也不自动授予可信度。

Microduck 默认限制继续是 provider ≤2、tools ≤12、任务35秒且保留5秒恢复时间；工具输出256 KiB、retained 2 MiB、图/媒体联合128 MiB及总存储1 GiB保持。Hindsight 的 retain、reflect、后台刷新及模型重排不受这些本地计数器自动约束，因此不能通过 wrapper 隐式接入。

## 推进与测试

以现有 Microduck TODO 为总表，本报告不建立第二套完成状态。

| 顺序 | 必要工作 | 验收条件 |
| --- | --- | --- |
| 当前 | 修复 FTS5 分数并复验本地记忆的来源、预算、去重、候选过滤及 ECC | 真实数据库相关性经路由仍可区分；原来源与中文/引号/换行往返不变；待审和拒绝内容不能召回；零预算返回空；输入顺序及重复 ID 不扩大证据 |
| 本地事件记忆 | 仅从已提交的任务事实提炼摘要，引用原 run/action/观测；保留失败与未知 | 同一次动作不重复保存；ACK 不被记为物理成功；恢复只读取原证据；容量失败不增加任务权限或执行次数 |
| 精确查询 | 若巡检需要跨日期/设备查证，先在原 Memory 查询与索引上增加具体过滤 | 时间边界、设备/session 与查询归属明确；旧观测不能满足当前判据；查询计划和同口径延迟实测 |
| 经验整合 | 在原维护 worker 中按事件或容量触发，保留支持与矛盾来源 | 不重复全量抽取、不增加常驻线程；原证据丢失时经验不可升级；保护当前任务、未决动作、收藏与恢复数据 |
| 可选外部服务 | 只有本地方案出现已测不足后，冻结只读 recall 适配及预算/来源范围 | 禁用时零网络；跨 owner 拒绝；超时/空结果/损坏响应明确处理；取消收尾、编码超限及 remote bank mismatch 覆盖；原执行恢复不依赖该服务 |
| 外部 retain / reflect | 分别作为有副作用和有模型成本的操作提出定向方案 | 数据外发需明确授权；原 trace、幂等身份、持久顺序与预算可核对；失败不得假成功，不能从远端“已保存”推出本地任务已完成 |

本轮在原 `sqlite.rs` 和 `intelligence.rs` 目标内补充回归；上层测试使用真实 SqliteMemory，下层分数测试独立检查有限范围，来源及预算测试复用既有 result 夹具。它们分别验证存储返回契约、实际消费者和数据投影，不复制同一模拟实现。原 workspace Cargo 测试会执行这些用例，不增加重复 runner、provider、memory backend、模型、线程、依赖或 Docker 镜像。

本次 memory 库两平台各 172 passed；包含来源、预算、真实数据库路由和 ECC 的 intelligence 组两平台各 19 passed；原 Agent 记忆消费者两平台各 3 passed，KGR 消费者 Linux 20 passed，均为零 failed/ignored。memory/runtime 全目标严格 Clippy 两平台通过。较早四项路由过滤运行包含于当前 19 项，不累加为另一套覆盖数量。原日志位于 `.tmp/closure-20261123/`，本批汇总及 SHA-256 登记于 `.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-closure/`；完整门禁的失败保持独立。

复现入口：

```text
cargo test --locked -p claw-memory --lib
cargo test --locked -p claw-runtime --features robot --lib memory_router_
cargo test --locked -p claw-runtime --features robot --lib intelligence::tests
cargo test --locked -p claw-runtime --features robot --lib test_agent_memory
cargo clippy --locked -p claw-memory -p claw-runtime --all-targets --features robot -- -D warnings
```

Linux 使用统一镜像及同一受管 Cargo 缓存；编译资源与产品运行资源分开登记。完整门禁和纯文字性能验收仍按 Microduck 收口计划执行。

另复用原 `resource_probe` 和 `soak_microduck` 采样器测了当前原生 Linux x86_64 文字链路：一次预热、三次实测，完整请求中位数 33.73 ms，最大观测 RSS 27,209,728 B（25.95 MiB），线程 10–11。四次请求都返回非空正文、完成 ACK 并按原身份重放；实际 provider 进入与结束均为四次，工具结果请求为零。使用原 PcAgent 软件夹具、合成 provider、active=8/waiting=16、memory.max_entries=2 和 1 GiB 容器；编译为 dev profile。该测量不涉及 Hindsight 服务、真实模型、图像或板端，不能与旧板端 health/PSS 或 release 包体直接比较，也不证明长期内存稳定。原私有夹具已排空退出并删除，只保留有界摘要与日志。

详细命令、当前差异、日志哈希、原生配置及未决门统一见 [本批收口记录](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-closure/report.md) 和同目录 `validation.json`。本报告不建立另一套待办。

## 2026-11-23 深评：检索范围、整包预算与生命周期

以下结论仍绑定上述固定上游提交。本轮使用已校验的九份公开源码与文档缓存，不另装服务，也不把依赖数当作运行资源测量。

| 核对项 | 上游实际行为 | 本地设计要求与验证 |
| --- | --- | --- |
| 召回深度 | `recall_async` 的 low/mid/high 为 100/300/600 个候选单位，与输出 token 数是两个参数 | Microduck 保持原有界召回；记录扫描、过滤、截断和实际返回数，不能仅以返回八条推断上游工作有界 |
| 返回内容 | `max_tokens=4096` 只计事实的 `text`；entity、chunk、source facts 独立预算分别默认 500、8192、4096 token。`max_tokens=0` 仍可能返回 chunks | 宿主重新核算完整 JSON、出处、实体、原文与桥帧；零预算、组合超限、多字节与转义分别做反例。远端 token 预算不能替代本地 256 KiB 编码帧 |
| 时间过滤 | `recall_async` 的 `created_after/before` 实际约束 `updated_at`，两边 exclusive；`temporal_window` 提高窗口内记录排序，不排除窗口外记录，且关闭 temporal retrieval 后无效 | 历史更新窗口、事件发生时间与设备观测新鲜度分别核对。不能把此窗口作为 Microduck 的 session/sequence、动作后观测或新鲜度证明；后续精确查询必须在本地受信事实字段上显式过滤 |
| 融合与重排 | RRF 使用排名与 k=60；默认 `cross_encoder`，也可选择 `rrf`。后者可省去神经重排这一阶段，不代表整个服务无需嵌入或数据库 | 先用本地检索质量夹具核对相关性与重要度。当前 70%/30% 混合遇到约 1e-6 的 FTS 分数时存在尺度差异；本轮不修改权重，也不引入模型 |
| 授权范围 | `_tag_scope` 在未配置 validator 或 internal context 下返回 `None`；外部认证、bank 读权限和标签范围有独立路径 | bank/tag 不是本地 owner 或能力凭证。可选接入须由宿主绑定原身份、快照与授权；用跨 owner、bank mismatch 和无验证器配置测试拒绝路径 |
| 并发、取消与重试 | recall 有有界并发入口、连接重试和阶段取消；这些机制独立于本地 TaskBudget | 适配器继承原 35 s 总期限及恢复预留，不因重试重建预算；延迟响应、取消后返回与连接重试须在本地截止时间内沉降 |
| 写入与收尾 | `retain_batch_async` 使用 operation ID/outbox、批量嵌入与数据库事务；`close` 依次停止维护与任务 backend，排空 audit/trace，再关闭数据库、模型客户端与 pg0 | 远端接受不等于本地 durable 完成。读、写和关闭分别验收；不让任务恢复依赖未核对的后台工作或远端保存状态 |

上游的 observations 是从历史事实归纳的记忆，不能与 Microduck 的实时物理观测混用。可选远端服务适合跨设备知识库或已有 PostgreSQL 服务的场景；完整服务的 RSS、并发延迟、WAN 与真实模型费用尚未测量，不能仅凭默认依赖决定所有部署的价值。

前置隔离 SQLite 3.50.4 契约探针复用了当时 Rust SQL 与 FTS5 schema，得到以下反例。它不执行 Rust runtime 或 Hindsight 服务；下表保留修复前事实，后续生产修复和两平台 Rust 验证单独登记。

| 已核对问题 | 修复前复现行为 | 共享修复与验收范围 |
| --- | --- | --- |
| 自然语言标点进入 FTS 语法 | `microduck?` 和 `agent.observe` 分别报 `?`、`.` 语法错误 | 在原 Memory 查询入口明确字面文本语义，转义每个输入词；多词保持 AND，OR/NEAR/列名、引号、括号、点号及纯标点不能执行 FTS 指令。真实 SQLite 与 Agent、KGR、GUI 消费者均需回归 |
| 中文短词遗漏 | “电池过热”能命中“Microduck 电池过热，需要停止运动并等待冷却。”，而“电池”不能 | 默认 unicode61 不提供中文分词。先用 Microduck 术语、已有标签及 prefix 的任务夹具比较召回；词中匹配或额外 tokenizer/索引另行冻结迁移与资源验收。标点转义不能声称补齐中文语义检索 |
| 截断后过滤挤空召回 | 八条 `REVIEW_REQUIRED` 占满 `limit=8`，Router 过滤后为空；第九条 approved 实际可匹配 | Agent/KGR 的专用召回在数据库 LIMIT 前排除待审及拒绝标签；GUI 检索继续展示它们。Rust 和 SQL 的 ASCII 大小写语义一致，Router 继续复查，不以扩大候选数掩盖位置错误 |
| 来源没有计入选择预算 | 仅有 `stop ACK` 正文的记录估算为 50 token；长来源使 JSON 达 6,126 B，超过 512 token 的选择额度。当前完整消息的 TokenEstimator 按每个 UTF-8 字节加协议开销估算，而该选择函数仍为正文 chars/4 | 使用同一完整 JSON 和实际 Message 投影，复用 TokenEstimator 核算 ID、tier、source、tags、分数、正文、转义、集合、警告、name 与协议开销；不再增加另一种 bytes/4 或 chars/4 口径。超额记录不能通过裁掉出处入选；最终 provider 硬预算继续独立检查。此项是选择估算失真，不能称为硬额度绕过 |

固定探针及结果位于 `.tmp/closure-20261123/hindsight-gui/memory-technical-eval.py` 与同目录 `memory-technical-eval.json`。涉及核心召回边界和模型证据预算的生产修改按 AGENTS.md §8.3 冻结具体方案；中文索引、排序策略与外部服务保持独立，不扩大本批修复。

上述共享读路径问题已形成并应用[六文件候选](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-memory-recall-closure/memory-recall-proposal.md)，fingerprint `A0533A73E186B5A5953C466BB240399826594BD63C450D4D651FE6BB36709EDA`；旧提案和探针保留为历史。四项 Rust/Agent/SQLite 红测实际失败，批准后六个后像匹配冻结契约，Linux 419 项、Windows 418 项均零失败，两平台三包全目标 robot 严格 Clippy通过。两平台各两个 process helper 保持原 ignored 声明并由父测试执行；数量差异来自已在 Linux 实际执行的停止耗尽专项。全库消费者check、非零空壳检测及框架自检通过，Windows source_drift 为空，index/锁文件未改。此范围只补字面查询、LIMIT 前过滤、完整消息估算和 KGR 出处，不包含中文分词、排序权重、事件记忆、外部服务、预约或视觉/413链；状态合入原 Microduck TODO，不新增 runner 或重复运行已通过长组。

## GUI 记忆投影与验证

GUI 复用现存 `MemorySearchResult`，展示 durable ID、历史出处和记录时间。缺失出处显示不可用，来源按 React 文字渲染；实际检索为 FTS5，界面改用“记忆搜索”。相关性使用三位有效数字，保留 0.00000189 等小值，不显示概率百分比。

结果标注实际提交的查询；编辑输入不会改写旧结果归属。中文输入法确认 Enter 不提交，正常 Enter 仍提交一次。原单飞、过期响应与按原查询重试的行为保持。

新增两项反例并入原组件测试，旧实现实际失败。最终 GUI 的 typecheck、lint、build、完整 Vitest 和原 UI 静态门均 exit 0；Vitest 为六个目标、273 passed、零 skipped。锁定安装未更改 package-lock，未增加依赖或 runner。构建中的原 plugin-dialog 混合静态/动态导入提示仍存在，所属文件保持。

实际 Edge 检查使用受控、只读 IPC 夹具验证结果显示，未运行原生 Tauri；未知命令明确 Unavailable。375/768/1024/1440 深浅色布局、长来源、缺失出处、44px 操作目标、键盘焦点、横屏与 200% 字号纳入检查。浏览器发现暗色分数字体对比度为 3.58:1，已在同一组件改用原有次要文本 token；候选约为暗色 9.55:1、浅色 9.91:1。测量通过浏览器 canvas 转成 sRGB，未把 OKLCH 数值当 RGB。

本批结果和源码/日志摘要登记于 `.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-hindsight-gui/`，TODO 仍以原 Microduck 总表为准。GUI 局部验证不覆盖调度、完整门禁、原生 WebView2、板端与长期资源验收。

## 边界与证据

本次未向 Hindsight 写入仓库、任务、媒体、凭据或用户记忆，也未安装其服务、技能或自动 wrapper。仅读取公开源码与文档；文件内的安装建议不构成执行授权。

工作区 HEAD 为 d7e1fdb217da165bfb1cc8a330582e8a42e33036，存在其他写入者的改动，当前资格仍为 UNVERIFIED。没有 Hindsight 在 Microduck 上的服务实测、LongMemEval 对拍、真实模型成本或运行资源基线；本次结论是依赖/架构核对及本仓库回归，不能表述为外部集成已验收。
