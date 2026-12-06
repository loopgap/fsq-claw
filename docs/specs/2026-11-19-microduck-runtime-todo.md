# Microduck 集成运行时功能与调试接口 TODO（2026-11-19）

当前执行状态统一由[主线任务看板](2026-12-04-mainline-task-board.md)维护；本文件保留需求与历史验收依据，不再追加日常待办。实施设计见 [Microduck 集成运行时设计与验证](2026-11-22-microduck-integrated-design.md)。看板逐字映射原未勾选记录，设计继续约束验收；旧复选框不代表当前功能全部缺失。

本清单覆盖用户已批准的六批软件闭环计划，以及支撑实现、调试和验收所需的接口。当前结果以任务看板为准，后文“当前收口状态”及日期条目按原输入保留，人工工具细节见后续实施节。初始未勾选列表和日期条目保留批次验收与历史状态，不能据此判断对应源码仍全部缺失。勾选只证明注明的实现或目标验证，不代表完整门或发布资格；接口已经存在时只扩展共享实现，不另建执行器。

2026-11-30 对话续接的最新范围与证据边界见[对话进度与板端覆盖分流](#对话进度与板端覆盖分流2026-11-30)。该节将板端报告的缺陷和未测项归入本文件既有执行清单；下方较早提交、包体和资源测量仍保留原输入身份。

2026-12-04 续接核验：在 `3f646656db894d4e1eabde1ce2b3b8ab2c218a2a` 的 594 项冻结输入上，当前 AArch64 `claw`/gateway/私有 SQLite 生产构建及三轮同树热测均退出 0，后三轮 Cargo artifact 全部 fresh，四轮包哈希一致。修正了过程驱动的源码时间戳、计数与最终容量判定，并补齐 global/local 同载、整夹具只读和真实 shell 委托验收；历史产物红基线保留，当前包严格验收 11 用例、179 断言、0 失败（包含原 95 项健康套件，不重复累计）。独立盘点联合缓存为 8,589,253,080 B，正式余量 681,512 B；临时 +384 MiB 窗口已到期，观测值未超过正式门。当前 `claw` 为 6,605,936 B，仍超 5 MiB 门 1,363,056 B；末轮 root hygiene 退出 1，`.tmp` 4,512.35/1,024 MiB、evidence 90.13/64 MiB、受管合计 8,333.74/8,192 MiB。这些是本次计量，后续证据写入不改变失败结论。格式、两脚本语法和原 warning 级 ShellCheck 通过。未应用 WaitingInput 保护候选，未执行完整 required 门、原生 ARM/HIL 或设备操作；整体仍 **UNVERIFIED**。输入审计发生在本状态文字追加之前，原暂存删除、`deploy/`、两锁与产品源码保留。[本批交付与证据](../../.sisyphus/evidence/mainline-followup-20261204/delivery.md)是当前包的归属记录，较早测量保持历史身份。

2026-12-04 required 后续验收：按用户要求暂缓体积优化，实际运行原 `all -StrictGitState -InContainer`，退出 1，停在 evidence 64 MiB 前置检查，注册步骤尚未执行。独立清单映射 79 个 required 为 25 Pass、1 Fail、53 NotRun，平台与输入分别留证，不拼成完整门。修复本次真实 npm 全量审计发现的五个 GHSA：仅更新四个既有开发依赖锁节点及三个既有 minimatch override；新锁 `d3d9c34f880c6171f5ee4d7c312aa96e10f20fac5cae23e7bee924891e10616d` 下 GUI 安装、build、typecheck、lint 与 362 项 Vitest 均退出 0，两项真实 npm 审计均 0 漏洞；例外和 Rust 锁保持。Python 85 项、build-cache 18 项、五项门禁自证、格式/离线 Rust audit/依赖边界/治理/归属/镜像钉值独立通过；原过程挂载失败与 ANSI 计数误判完整保留并校正。D14 当前 ARM 包八场景均返回正确正文，但全因新增备份/日志等未满足零写；未更改正常恢复或生命周期，缺库退出契约仍需冻结。原镜像离线 npm 缓存缺新锁依赖，候选按原配方构建时 SDK 安装持续无输出，650 秒时有界停止，原标签与钉值未切换；离线刷新尚未验收。Cargo 联合缓存只读后验仍为 8,589,253,080 B；不清理、不增额，root hygiene 仍失败。整体仍 **UNVERIFIED**；本批原始失败、逐项覆盖、审阅及九字段交付见[本轮证据](../../.sisyphus/evidence/required-gates-20261204/delivery.md)。

目标：无 GUI 的巡检、受限运动、动作后观测、停止、持久视觉、确认续跑和重启恢复。真机运动、移除 `--fake`、HIL、24 小时长测、常驻 VLA、训练流水线另行验收。公共类型变更仍验证 GUI/TUI 等全部消费者，完整门禁保留既有 GUI 要求。

基线：HEAD `d7e1fdb217da165bfb1cc8a330582e8a42e33036`，工作树包含原有 staged、unstaged、untracked 改动。不得重置用户改动、推送或切换真实数据库。本地分批 commit 已授权；先核对文件归属及依赖，保留其他 Agent 在途内容和原暂存区。初始规划前 dirty 为360项：staged40、unstaged228、untracked102、deleted2，分类有重叠；2026-11-27 初始盘点为270项、staged40、unstaged228、untracked12、deleted2。来源为当前源码、调用链与已有失败日志；其他 Agent 的结论只作为核对线索。

## 当前收口状态（2026-11-29）

当前核心十五文件已提交 `b379e1b`，停止诊断加强已提交 `c975cb2`，七文件GUI预算预览与乱序修复已提交 `97233fa`；早期 GUI 提交 `f34391b` 与父提交 `1f8e2d7` 保留历史归属。最新 GUI 消费真实预算预览，并隔离同线程压缩与读取的乱序完成；当前后验及提交记录见[本批验证汇总](../../.sisyphus/evidence/runtime-context-20261128/validation.json)。`a9da542` 的 grep 断言和 `b28a139` 的普通进度落盘证据保持。下表聚合、发布包与 RSS 实测仍绑定实际执行输入 `a6875d169d7495bb2abd6234af6463a5cd417a56`；后续提交不改变原测量归属，也不代表新 HEAD 完整门通过。统一发布记录继续使用 [release-gate-targeted-20261127.json](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/release-gate-targeted-20261127.json)，不新增另一份 TODO。

| 收口项 | 当前证据 | 尚未满足的条件 |
| --- | --- | --- |
| 两平台完整门 | 原 Windows `all -StrictGitState` 已结束：required 39 Pass/2 Fail；原 Linux 已结束：required 74 Pass/3 Fail/1 NotRun，全部冻结输入保持 | 两者均退出 1。Windows 为 `.tmp`/target 超限，另有他人 deploy 脚本 advisory 失败；Linux 为 target 超限、两项 npm 审计 DNS 失败，image pin 未执行。不得改写原报告或跨平台拼成 VERIFIED |
| 运行时与故障验证 | 原 Linux workspace 与 Group all 均实际执行，历史 Group all 父汇总 1,333 项、退出 0；本轮 `a6875d1` 聚合完整 lib 为 817 passed/0 failed/0 ignored，457.11 s | 本轮临时外层 900 s 到期，退出 124，matrix 无完整持久汇总且内层 result.json 缺失，整组未通过。900 s 不是仓库 required CI 限制；不补造终态或用旧轮通过覆盖，也不累加重叠覆盖 |
| 账本、图写与取消 | 锁等待、rename 前后强杀、真实 COMMIT/receipt、客户端取消、结算重试与恢复回执反例已合入原框架；边界同步图写诊断已提交 `f5bd9bd` | 历史 r42 是聚合测试的一秒普通准备失败；D15 是另一板端 HTTP/model 八并发容量与空终态场景，不是同一个超时。r44 在后续修复前已用相同测试和生产输入隔离通过，不能将当前成功归因于后来修复。原时点 DB/WAL/ledger 及部分外层输入缺失，不新增症状补丁或延长期限 |
| 当前发布包 | `a6875d1` 的 AArch64 为 6,587,040 B、x86_64 linux-embedded 为 8,052,984 B；双架构构建及依赖、RUNPATH、loader、版本和 probe 对拍均退出 0，24 项包文件已独立重核 | AArch64 超正式 5 MiB 守卫 1,344,160 B；8 MiB 实验限制和 x86 embedded 产物不代替正式适用门。没有可安全删除该差额的已证实候选 |
| 当前原生 RSS | `a6875d1` x86_64 原包、4096 窗口/2048 输出、2 席配置、无模型 socket；普通健康与显式技能各预热一次、测三次，中位 454.724/425.370 ms；204 次、20 ms 采样，峰值 RSS 13,524,992 B、PSS 13,358,080 B、10线程 | 仅为串行短诊断；不代表 ARM、模型推理、视觉、八并发、恢复或长稳。结束时预约记录为零，但 `reserved_bytes=3,250,712` 仍反映存活 WAL 计量，不能写成所有存储预留归零。458 项输入仅在原执行前后稳定，不与事后测试/框架修改混同 |
| 容量与文件归属 | 原完整门超额计量保留；Windows 精确退休后快照为 8,567,119,320 B。本轮聚合后独立只读核得 Linux 联合 cache 为 8,260,192,759 B；后续发布构建通过原 8 GiB 前后守卫，但未导出新的精确字节快照 | 各次快照不证明完整门长期工作集闭合。独立 `.tmp` 1 GiB 仍受其他所有者的有引用 NPU 镜像单项 1,625,196,860 B 阻塞；不移动到不计费目录、删未知项或放宽预算 |

最终缓存失败日志的跨轮覆盖已由真实反例复现：固定 stage 路径会使历史报告哈希失效。修复只复用 `Get-StepLogPath`，并在原 `quality_target_reuse.ps1` 验证两轮路径、归属目录、哈希和长度；Windows/Linux 的原三份框架自检均退出 0，独立审阅通过，精确本地提交为 `c77fa72c16b207c25a9681b6fbf1cb69afc5a89f`。框架自检不计产品覆盖，原始完整门保留在修改前输入上，本修复不会把它们转换为通过。

原两项 Linux npm 审计已用四个只读输入和 bridge 网络分别补验，原完整/生产命令均退出 0，各级漏洞数和总数均为 0；没有安装或更新依赖、改例外或挂载生成目录。原离线 `all` 的 Fail 保持，本次仅补相应目标证据。原门退出且无运行中容器后，精确退休本轮 `linux-integration-20261128/gui/` 下的 `node_modules`、`dist` 和 `gen`，逻辑释放 236,454,317 B（约 225.50 MiB）；22 个内部文件链接先核对目标再移除。源副本、原日志/报告、发布包及其他所有者数据保持，不宣称容量门或 VHDX 物理释放通过。

`46c67fd7` 及其六代理分工属于 2026-11-28 的历史阶段，保留原记录归属。当前按用户要求以三对、共六个子代理推进，每个任务由唯一执行者及独立验证者配对；主代理负责范围裁决、共享缓存时隙、原 TODO 整合和精确本地提交。媒体/文件回收与备份生命周期、停止/恢复与等待输入、上下文/持久视觉与资源三组同时推进设计和实现。Cargo 缓存保持单写者，RSS/严格时序测量独占；不通过增加 target 或放宽 8 GiB 门槛换取并行。各组文件范围、动态验证和交接见[共享契约](../../.sisyphus/evidence/runtime-context-20261128/parallel-contract.md)。

阶段验收由主代理逐对裁决。媒体生命周期及视觉整目标的通过只接受其冻结输入内的范围，备份代际、真实相机/模型、当前包体/RSS和完整门不能随之勾选；定时回收按下方单独证据验收。WaitingInput 基础隔离候选已实际完成 API 三项、tools 两项和 runtime 十二项精确回归，编译、测试、原生及 Docker 退出均为 0，并经独审核对；runtime 十二项分别通过同一 ELF 的唯一名称检查，各实际一项通过且零失败、零忽略，386 项冻结源前后一致。这些结果仍绑定原候选，尚未应用生产，也不代表 facade/CLI/HTTP 用户提交链、强杀重启和原预算续跑已经可用。用户链继续验证首次提交、原回执只读重放和显式继续，启动不得自动派发。严格 `claw-runtime --features robot --tests` Clippy、当前发布/资源及同 HEAD 完整门由 `release_rss` 执行、`embedded_size` 独立验证，和另外两对轮用同一缓存；该包的严格检查不等于全 workspace `--all-targets` 通过。原备份跨代身份校验继续 fail-closed，不采用“坏最新代自动恢复旧状态”的替代方案。具体接受、驳回及退出条件在原共享契约的阶段裁决表登记。

本阶段持久视觉测试及 required 映射已提交 `f4de143`，媒体夹具的单行 lint 修正已提交 `ac118a9`；原失败与启动前审批超时记录保留。其后原集成输入的严格 `claw-runtime --features robot --tests` Clippy 已实际通过并获独审，不能替代全库检查。当时 401 源隔离候选的 workspace `--all-targets` Clippy 实际执行一次、35.752 秒，因控制候选的一个 `large_enum_variant` 和三处 `collapsible_if` 退出 101；`cargo check` 按原规则未运行。三文件最小等价修复及对应行为复验由同一执行／验证配对推进，旧失败不覆盖。Docker engine 首次未启动造成的前置失败与恢复后的 Cargo 失败分开登记。四项资源 probe 仍未执行，不据此报告新 RSS；原 8 GiB 缓存门保持，边界余量不代表链接峰值可容纳。

技能目录首轮在构建阶段退出 101，没有实际测试或目标 ELF，不能作为功能反例。冻结源中的 `SkillExecutableStep` 是 struct，编译日志却使用另一隔离候选的 enum 依赖并报告 `claw_api`、`claw_tools` 为 fresh；隔离解包器恢复归档旧时间戳，固定 `/workspace` 又复用同一缓存，导致 Cargo 错误复用。修正入口逐项核验 394 个输入、刷新 scratch 时间戳、复核内容不变，并要求实际本地编译记录 `fresh=false`。修正后的原描述反例实际失败一项；候选随后 7 项单元与 7 项真实 scope 回归均逐项通过、零失败及忽略，经独立审阅接受。四个生产与测试后像已按冻结哈希应用，目录投影复用执行端同一可见性谓词；原 lease、模板、预算及执行拒绝保持。三项新增回归已登记原 required 清单及缺名自检，原 PowerShell 自检退出 0，56 个合成缺名反例不计产品测试。严格 Clippy 另以实际集成输入验收，旧构建失败保留，不能由源码哈希单独证明缓存产物来源。

WaitingInput 用户链的隔离候选继续未应用生产。最终控制输入 `bb1ae283` 的五个竞争与缺图回归已实际逐项通过，构建、产品、原生、包装器及 Docker 均退出 0，394 个输入前后稳定；此前 13 过／4 败及 1 过／4 败的结果保留。四个 facade 测试的 shutdown 失败来自夹具持有 `RunControl` 强引用，修正夹具释放后仍保留正常关闭、许可归零和弱引用失效断言，没有修改生产退休语义。剩余覆盖映射经独审核对，明确区分输入提交前后、动作 Prepared／未知效果，以及子动作已提交而父图尚未推进的进程窗口；宿主／网关、完整 UTF-8 envelope／413 和 ACK 后实际保留清理仍开放。旧 13 项按原输入保留，不拼成最终后像整组通过；最新 lint 修正后仍需同源行为证据。

媒体发布后、数据库登记前的真实进程中断测试仍未运行。早期平台在调用前中止的记录保留；本轮原测试已一次绑定已接受的控制输入，最终计划 `0a704eb1` 经独审接受，未改变强杀、等待退出、两次重开、原动作保持 `Uncertain` 及零重拍／重派发断言。workspace 检查暴露新的控制候选 lint 后，实际媒体运行等待该最小修正的最终输入和缓存时隙，不将旧静态接受当作新后像产品通过。原 PowerShell required 映射自检属于合成夹具，不计产品测试。

媒体数据库分页延期报告已形成从当前五个前像生成的最小补丁，并在独审后应用；三个 Rust 后像与实际绿色测试逐字一致。报告回归先实际执行一项并在指定边界失败，修正后报告与原五秒维护 worker 各执行一项并通过，均无失败或忽略；worker 跨两个原周期继续回收并验证随后 80 KiB 媒体发布成功。原零测试选择器错误保留为被驳回的证据，不能冒充红测；校正后复用同一 ELF，不为名称错误重新编译。新增 `database_scan_deferred` 只修正维护报告及计数，不改变回收、保护、配额、频率或恢复决策；原框架登记完整测试名。应用后五个后像匹配，三文件格式检查、范围 diff 检查和原 Windows 框架自检均退出 0；框架使用夹具，不计新的产品测试，适用消费者检查仍为 NotRun。精确范围及证据见[当前前像提案](../../.sisyphus/evidence/runtime-context-20261128/media-gc/reporting-current-proposal-20261129.md)。受控红测与绿测的两个测试 ELF 分别精确退休 141,150,040 B 和 141,152,024 B，源档和全部日志保留，唯一历史失败 ELF 的哈希保持；最终联合缓存边界为 8,399,889,192 B，余 190,045,400 B，不代表链接峰值或 VHDX 物理释放。

本轮停止原序回归已保存为本地提交 `4d29331`：丢 ACK 后在 holder 沉降前、沉降后分别重放，Linux 两条实际通过，均核对原停止帧、身份、重开及零新增 I/O。三条独立准入/终态/ACK 库测试另以已构建 ELF 实际通过，不重复构建或累加为全库覆盖。最终框架自检两平台退出 0；其中缺名反例为合成日志，不计产品执行。实际输入为冻结归档加明确 overlay，并非当前 HEAD 的完整干净树；原停止批次 Docker 外层收据缺失、后续缓存计量与产品退出码分别登记，不能互相替代。详见[停止独审收据](../../.tmp/runtime-context-20261128/control-review/stop-readback.json)和[框架结果](../../.sisyphus/evidence/runtime-context-20261128/control-closure/framework-joint-verification.json)。

媒体回收与保留生命周期已应用并本地提交 `caad788`。数据库按原主键每轮扫描最多 32 行，目录游标每轮检查最多 512 项、另最多删除 32 个孤儿文件；每次删除重核实时保护。已确认请求先按原 ACK 摘要形态释放载荷引用，存在媒体行时保留 collected 图，后续维护再清除，不把跨库顺序声称为原子事务。最终冻结输入的八组共 20 项实际通过、无失败或忽略，Docker 外层退出 0，包含六项独立编写反例；三文件读回及全库格式检查通过。首轮夹具编译失败、有效行为红测、17 项中 16 过 1 败的夹具装配失败均保留；新的通过不覆盖它们。证据见[应用与验证](../../.sisyphus/evidence/runtime-context-20261128/media-gc/lifecycle-green-r2-application.json)和[独立审阅](../../.sisyphus/evidence/runtime-context-20261128/media-gc/independent-review.md)。这不代表水位、备份轮替、完整门或发布资格均已收口。

同一最终媒体后像的 `facade_tool_request` 完整目标实际 27 过、0 败、0 忽略，编译 24.99 秒、测试 80.59 秒，外层退出 0。新增回归验证 80 KiB 工具图片经受管引用进入 provider、保留原 tool-call 身份，ACK 和重开不重新执行；缺失及同长度损坏媒体明确失败，恢复文件后不能重执行旧请求。386 个冻结源文件前后匹配；[外层观察记录](../../.sisyphus/evidence/runtime-context-20261128/context-vision/wrapper-observation.json)明确区分主代理工具观察与原产品日志。该夹具使用 16k 窗口和 512 输出，不证明默认 4096 窗口、真实相机身份/新鲜度、远端模型协议、识图质量或视觉 RSS。

- [ ] 普通准备超时：`RuntimeFacade::try_run_graph_writes` 及原契约已提交 `f5bd9bd`，在原一秒边界首次 durable await 前同步采集原 owner 的请求、工具进入和图写状态；锁忙或无 live control 明确为不可采集，不伪造空集合。Windows 原 graph 两项、facade 一项及原框架自检通过；Linux 精确四项（含原八轮急停）及两份原框架通过，交叉三目标实际 69 项通过、两项原进程 helper 为 ignored；严格 robot all-targets Clippy、workspace 消费者、独立审阅和 fmt 通过。八轮准备为 459–504 ms，32/32 现场可采集，采集为 184–217 µs；停止接纳为 18–20 ms，完整停止 p95 为 350.904 ms，原日志不提供完整停止样本的最小/最大值。时限、执行和权限不变；这些成功现场不证明历史 r42/D15 的唯一根因。
- [ ] ARM 发布体积：历史同输入 safe ICF 实验及七组 CLI/probe 对拍收益为 0 B；本轮 `a6875d1` 实包为 6,587,040 B，超 5 MiB 守卫 1,344,160 B。消息转换与有界编码已共享，其余局部重复没有可量化收益。grep 的取消所有权已核对，未证实预算早释放漏洞，不新增取消框架；嵌套正则测试现明确检查工具成功及精确空结果，原5秒与负载不变。精简 regex 特性尚未实施，不能预先承诺足以缩减差额；不剥除恢复、诊断及 unwind。
- [ ] native target 容量：已核验并退休无消费者的 `resource_probe.exe` 与 PDB，回收 84,160,512 B；早前 Windows 三项验证后 target 为 8,567,119,320 B，低于 8 GiB。Linux 已精确退休 90 项可再生产物，回收 3,503,088,832 B；联合 cache 由 11,429,034,918 B 降至 7,925,946,086 B，10 项保护对象身份保持，两个历史预检拒绝均为零删除。两阶段后验后联合 cache 为 7,927,260,367 B，原 8 GiB 守卫通过，余 662,674,225 B。原 `all` 会重建部分产物，临时余量不能关闭长期工作集问题；原 `Invoke-Step` 与 `Invoke-ContractTest` 已接通真实 Cargo 事件观察，本轮已实际采集；这些历史容量快照不代替上表后续计量。继续先观察、不删除，不凭时间戳、相同 features 或事件缺席认定库可退休。
- [ ] `.tmp` 容量：继续保留有引用的 NPU 镜像、wheels、板端产物及唯一失败现场；将“受保护镜像单项已超过 1 GiB”与本任务可退休生成物分开裁决。没有可执行的合规处置时保留红门，不移到不计费目录或放宽预算。
- [x] Cargo 事件观察与容器透传已接通原 `Invoke-Step`/`Invoke-ContractTest`：仅精确环境值 `1` 启用，默认命令不变，已有输出格式不覆盖；复用原有界日志，不改变退出码、实际测试或 section 判定，不授予 GC 权限。两平台原三份框架通过；Linux 真实 cold/fresh/编译失败矩阵的原 18 项契约通过，Windows 原 18 项由保留输出离线核验满足，两个驱动自身 rc1 仍保留，不记作整组 rc0。容器透传仅改变 wrapper，复用未变函数的协议证据，两平台原入口 mock 均退出 0；这些均不计产品覆盖或完整门通过。
- [ ] 缓存生命周期：原聚合已在预检后执行一次，586 项有效输入前后匹配；外层退出124，仅完整保存817项lib结果，matrix和整组终态不完整，无自动重试。原日志的188条 artifact、23条 build-script 及 build-finished 只证明编译事件，不构成完整 use-set、缓存删除闭包或测试终态。900秒来自临时外层监督，不修改 required CI、删测试或扩大产品期限。后续若按可执行程序补证，须另列执行契约、保留完整lib与原七个完整集成程序，缺任一段仍失败，不能冒充原单Cargo聚合复现。边界同步JSON与收尾后导出的DB/WAL/ledger继续区分。
- [x] 普通进度落盘：两份原框架新增summary之前普通行可读的5秒握手，Windows tests-only两项红测均命中目标断言；共享 `Add-BoundedLogRecord` 在正常和截断写入后各加一处普通 `Flush()`，Windows/Linux两套原自检均退出0。256-byte回归确认Dispose之前可见、截断后不增长；独立审阅核实日志hash、实际后像和退出码。未改4MiB上限、解析、执行命令、调度或退出语义，不证明掉电持久性，不计产品覆盖。
- [x] grep断言补强：Linux原 `grep::tests::` 实际21项通过，嵌套正则用例同时断言timeout、内层工具成功和精确 `[]`；各集成程序的过滤零执行不算覆盖。只改原测试，未改regex依赖或生产执行。
- [ ] 集成验收：诊断五文件已在两阶段 Linux 后验后精确本地提交 `f5bd9bd`；原结果绑定父 HEAD `46c67fd7` 及冻结后像，不改写为新提交的完整门通过。该2026-11-28历史批次由主代理独占产品应用、精确清理和提交；子代理分别独占协议fixture、Linux 后验、缓存预检、清理清单和独立审阅文件。文件所有权变更须先交回，Cargo 共享缓存单写者，性能测量不与构建并行；无新产品改动不重跑已验相同函数。完整门仅在容量、正式包体、输入及其他所有者归属等真实阻塞处理后重跑，原完整门失败保持。

媒体 GC 已按用户 2026-11-29 的要求恢复推进。两路前缀饥饿的真实红测、跨轮游标及图/请求退休修复已按上方 `caad788` 范围验收，数据库延期报告与真实定时 worker 后验按本节对应证据单独登记，不再作为尚未动工事项。备份代际、真实强杀窗口、迁移和完整门仍按原未完成条目推进。原六份旧报告已包含于正式退休的十二份可恢复归档，不重复归档或删除；真机/HIL/长稳、原生 GUI 和同 HEAD 干净树完整资格仍开放。VHDX 已有 2026-11-21 获准压缩与恢复自检记录，净释放 17,354,981,376 B，本批不重复压缩。

- [ ] 结构化数据、精度与时效联合验收：2026-11-28在 `1078d916` 上只读核对控制、数据/上下文、持久化和资源四条链；当前是有界任务编排内核，不把数据可存、SDK有renew、平均控制频率或短health的低RSS等同完整具身能力。具体字段、误差与数据年龄、端到端时延、负载及故障用例并入[原设计的联合验收契约](2026-11-22-microduck-integrated-design.md#结构化数据精度与时效核对2026-11-28)，复用原测试目标，不另建框架。优先补真实观测与有限任务判据、慢模型/存储竞争下的停止及新鲜度、视觉/实际准入负载的资源增量；等待输入、事件记忆、迁移/崩溃窗口和正式门仍按各自批次推进。当前SDK/daemon续期与原连接停止已应用，普通运动仍是单次意图；2026-11-28只读核对时GC两路上界与前缀饥饿尚未核清，本批已实际复现两路饥饿并进入修复验证；图片token估算及辅助provider预算的完整覆盖仍按对应证据验收。只读审查不计新产品测试或性能证据。

- [ ] 内置配对备份轮替：当前 `retention` 展示值不等于生产自动回收；`enforce_retention` 为测试专用，启动/关停的pair创建与原维护链没有整代轮替。原反例源码证明容量不足时旧pair仍可恢复，本轮未执行该测试。按[原媒体/备份设计](2026-11-22-microduck-integrated-design.md#7-媒体记忆与一次迁移)补两库、共同manifest、媒体及恢复引用的整代生命周期，验证连续启动/关闭超过保留数后占用有界、退休中断和再次恢复；同时核对默认速率/期限可支持的实际快照大小。不得先删唯一有效备份换空间，不启用单库测试删除器；本轮仅登记设计，没有删除或修改真实数据。

### 已提交批次与历史追溯

以下日期和各轮结果保留其历史输入身份；出现的“当前”“本批”只指对应记录时点，不能覆盖上表。

本轮已分批提交 embedded 依赖体积优化（`d669616`）、Linux 失败夹具自检（`8d6dec5`）、离线巡检工具目录裁剪（`48974cb`）和启动恢复探测收尾（`b00074e`）。原并行宿主的启动失败已取得真实回复并定位：记忆布局探测遇到 SQLite 损坏时提前返回，后台连接仍持有共享生命周期锁，导致配对恢复误报维护忙。原反例在 Windows/Linux 均测得锁引用为 2；修复后只读探测返回前实际关闭连接，原损坏字节保持，原三项宿主目标及 Linux embedded profile 的 123 项均退出 0。两平台服务、备份、恢复集成、框架自检和严格 Clippy 通过；针对性用例与整组存在重叠，不累加覆盖。当前本任务源码范围已提交，他人暂存删除及未跟踪 `deploy/` 保持；整体工作树及发布资格仍为 UNVERIFIED。[本轮统一记录](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/release-gate-targeted-20261127.json)保留原失败、输入和后验，当前产物/RSS及完整门继续验收。

已接纳失败输入的只读恢复已接通：原 thread/request/run、文字、文件和图片可在重开后恢复到空草稿，编辑后使用新身份；原 User 和已执行工作保留。事件先于启动回复、迟到快照、线程切换和读取期间编辑均由原 store/组件回归覆盖。两平台原 Facade、存储压力、Agent、Tauri chat 回归与严格静态/消费者、框架自检通过；GUI 五项检查、审计、治理及受控桌面/375px/键盘验收通过。Linux 首轮证据只读挂载失败和 Windows 的 WinGet rg 启动失败均保留，后验仅修正执行环境。[本批输入核对](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/gui-input-closure-20261127.json)追加当前阶段，完整门、容量、原生 GUI、发布和外部验收仍为 UNVERIFIED。

治理工具 profile 已完成同库原子应用及两平台后验，见[本批证据](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/profile-atomic-closure-20261127.json)。真实 SQL 拒绝会同时回滚 profile 与 Applied；提交前后强杀各重开两次，客户端丢弃等待仍完成原写入及投影，原回执重复读取不再次更新。原工具/技能、claim、管理写入、VFS、严格 Clippy、消费者与框架通过；Linux 原八轮急停许可泄漏为零。模型跨存储软件对账已通过本批验证；GUI 模型应用已接通并通过受控组件验收；错误适配与原生 Tauri 继续验收。压缩/预览已复用原持久 profile 读取：原缓存缺失反例真实失败，候选 Windows 的 25 项上下文/媒体及 33 项工具/技能、Linux 的对应 25 项及 34 项均通过；严格 Clippy、全库消费者、框架、fmt 和输入稳定性通过，见[持久读取证据](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/profile-binding-closure-20261127.json)。这些结果不替代完整门或发布资格。

真实 Unix 模型 socket 已完成本批软件后验，见[准入与断供证据](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/model-socket-closure-20261127.json)。共享 Facade 在 durable claim 前保留客户端生命周期，取消、丢弃和过期等待释放原槽位；claim 开始后继续原持久写入与收尾。Linux 原 binary 35项、CLI 13项、原取消/claim 53项及八轮急停通过，Windows 原53项和两平台严格 Clippy、框架自检与格式通过；各平台与框架自检不累加为独立产品覆盖。EOF 的远端工作仍为 Uncertain，重启保持原身份和隔离，新请求不能绕过；可信终止对账与其后恢复接口仍待实现。本批不改变额度、期限、权限或路由，不涉及真机、媒体GC和另一所有者文件。

本次追加[存储框架后验](../../.tmp/closure-20261123/production-closure-20261127/closure-commits.json)：原6项集成两平台通过，297个Linux输入保持；两份框架后像相对12文件应用绑定已明确更新，其余十文件保持。[过期报告归档](../../.tmp/closure-20261123/production-closure-20261127/expired-reports-application.json)及[恢复验证](../../.tmp/closure-20261123/production-closure-20261127/expired-reports-validation.json)保留首个错误发布路径反例。源码已按功能/测试分批commit；[工作树规范化](../../.tmp/closure-20261123/production-closure-20261127/workspace-normalization.json)已完成精确索引转换，保留其他所有者条目。提交数量不代表完整验收。

动态上下文诊断已提交为 `39f957af5b78eb249133df9bb116a98329927d0e`。原共享 `TaskBudget`/checkpoint 保存有效窗口、输出、headroom、system、catalog、输入及保护/选择消息成本；成功与拒绝都持久化，读取不重建 prompt 或刷新任务时钟。Windows/Linux 原预算、Agent、Session、存储集成和 graph 回归及严格 Clippy、消费者检查通过，详见[本批证据](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/context-budget-closure-20261127.json)。这只关闭数字诊断的软件缺口，真实长回答、按 run 目录选择、完整门及部署验收仍开放。

本轮源码进度已保存于单一本地分支 `codex/workspace-closure-20261127`：依赖完整基础为 `e643514`，原连接停止/owner/续期为 `0a8a053`，启动预算/输出完成为 `48fa758`。[源码提交凭据](../../.tmp/closure-20261123/production-closure-20261127/source-commits.json)、[12文件提交凭据](../../.tmp/closure-20261123/production-closure-20261127/startup-output-commit.json)和[应用绑定](../../.tmp/closure-20261123/production-closure-20261127/startup-output-application.json)可复核。[Windows](../../.tmp/closure-20261123/production-closure-20261127/startup-native.json)49项与[桥](../../.tmp/closure-20261123/production-closure-20261127/startup-native-bridge.json)21项通过；[Linux](../../.tmp/closure-20261123/production-closure-20261127/linux-startup-output/summary.json)61项及严格Clippy通过，首次框架自检漏带依赖失败由[同命令后验](../../.tmp/closure-20261123/production-closure-20261127/linux-framework-followup/receipt.json)解决，299个产品输入保持。两平台与重跑不叠加为独立覆盖。全库fmt和Rust消费者通过；main引用保持；[工作树规范化凭据](../../.tmp/closure-20261123/production-closure-20261127/workspace-normalization.json)确认177个已提交路径归位、dirty从270降为93、其余397个index条目及工作文件字节保持。容量、完整门和外部验收仍未收齐，整体UNVERIFIED。冻结和实施不再等待本批用户确认。

本轮在原存储集成目标追加了无ACK许可沉降和WAL截断后的容量回归。无ACK用例分别通过普通与只读诊断准入各30请求，检查真实工作沉降、尾记录和结果保护、ACK退休、原身份回放及零新增provider调用；加入容量反例前的Windows原五项目标和Linux原29项回归通过，见[原验证](../../.tmp/closure-20261123/no-ack-validation-20261126/linux-final/summary.json)。这证明该软件夹具不要求立即ACK来释放执行许可，不能代替板端普通model socket与D15实测。

新增容量反例在Windows/Linux均实际复现：WAL与写入预约归零后，历史 `pending_main_growth` 仍让硬额度内申请被拒绝。已按本批“仅批准容量修复”将已有WAL对账移入共享 `realize_main_growth`；[应用凭据](../../.tmp/closure-20261123/no-ack-validation-20261126/main-growth-application-20261126.json)核对两函数冻结后像，[Windows后验](../../.tmp/closure-20261123/no-ack-validation-20261126/windows-post-approval-summary.json)原六项集成、64项存储/检查点单元及严格robot Clippy、范围格式均通过。Linux原63项单元、六项集成和八轮急停按构建输入一致性复用，[原候选验证](../../.tmp/closure-20261123/no-ack-validation-20261126/linux-main-growth-r2/summary.json)的停止p95为335.257ms。原红测和首轮测试预约类型错误保留；本次通过不关闭原r42，此前容量批仅批准容量修复，报告归档本次按最新直接推进授权完成。

原连接停止、受信 owner 与 SDK/daemon 续期的 **11 文件整批修复已应用**，并提交为 `0a8a053fc231a01e19db268534145bf1bff31b25`。[精确提案](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/motion-owner-proposal-20261126.md)与[冻结契约](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/motion-owner-contract-20261126.json)绑定 fingerprint `d6e5f97ff3dadbdbc097c524a263c67a6e209348bf12670d5ab2764c2ccbafca`、11 个前后像、锁文件、镜像及证据。候选复用原 facade controls、完整 GraphOwner 和预算，宿主只绑定已核验 principal/peer UID；合法 stop 使用原 move 连接、session/lease 和下一 sequence，move/stop 各自持久化，停止 ACK 仍为 `safe_state=unconfirmed`。future Drop 撤销资格，旧收尾不能清掉新连接；`agent.renew` 不复活过期控制、不延长250ms意图或原任务预算。

[最终原恢复回归](../../.tmp/closure-20261123/motion-owner-20261126/linux-closure-15/summary.json)为 **7 passed / 2 ignored**；强杀辅助入口只由父测试显式启动，缺隔离数据根明确失败，不再默认空跑计通过。[原协议交叉](../../.tmp/closure-20261123/motion-owner-20261126/linux-closure-14/summary.json)实际执行装配9项、scope/health37项、stop/robot23项、SDK14项及显式FakeIo facade1项；运动工具23项按完整输入哈希复用。原停止丢ACK用例重开runtime后保持原run_id和Uncertain，零新socket、零provider调用。robot三包all-targets严格Clippy、runtime和embedded消费者、7 Rust文件格式及两平台框架通过；框架自检、ignored入口和旧SDK27项不叠加为当前功能覆盖。closure-12 的真实许可未沉降失败、closure-13 的私有接口编译失败及全部早期环境失败保留。原两连接红测仍字节一致；分连接缺口已修复，Windows 应用后验与 Linux 原输入核对通过；50Hz、真机及完整门继续开放。历史[草案副本清理](../../.tmp/closure-20261123/lease-renewal-20261126/draft-patch-validation.json)为536,123B，保持原凭据，不重复删除。

本轮精确删除三份无消费引用、逐字节相同的生成日志副本，共594,215B，保留原日志、结果和失败现场；[日志清理凭据](../../.tmp/closure-20261123/no-ack-validation-20261126/duplicate-log-retirement.json)。另精确退休本任务两处历史候选中的六份ONNX输入副本，共77,037,288B；逐字节匹配的根目录原件、其SHA-256及恢复方式保留，无源码/脚本消费引用或相关运行者，见[重复输入清理凭据](../../.tmp/closure-20261123/no-ack-validation-20261126/duplicate-model-copy-retirement.json)。证据目录仍略超64MiB；[历史门禁报告归档](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/old-quality-reports-proposal-20261126.md)原六文件预案已扩为12份过期报告及一份可恢复索引前像，统一ZIP已发布、校验并退休匹配原件，历史失败和索引行数保持。整体继续 **UNVERIFIED**；其他所有者产物及媒体GC保持。

r24 图中断和上下文管理候选均已按本批定向批准精确应用，见 [r24 应用凭据](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/graph-r24-application.json) 与 [上下文应用凭据](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/context-management-application.json)。上下文修复保护最新真实 User、pinned 和工具原子组，统一完整消息估算，压缩须有实际收益，手动压缩按原 Session 条件保存；额度、期限、格式和媒体 GC 保持。应用后 Windows/Linux 各 50 项合批回归通过，复用与新增执行分别登记，不能相加为独立功能覆盖。Linux 同字节候选的原 r24 单元 18 项和集成 58 项通过，原完整格式检查仍仅另一所有者 `restart.rs:77` 失败。

原急停仍开放：[Linux 应用后诊断](../../.tmp/closure-20261123/context-closure-verification/stage-diagnostic-r2/summary.json) 在第 5 轮准备普通负载时复现一秒仅 3/4 工具进入，尚未提交停止；23 文件、2,315,694 B 的现场由原框架导出。首次阶段统计因账本根过滤错误为空，只能保留为测试失败，不能当作耗时零。[修正后的统计](../../.tmp/closure-20261123/context-closure-verification/stage-diagnostic-r3/summary.json) 有效：原八轮一次通过、停止 p95 463.440 ms，普通准备 713–747 ms；4,059 次账本发布中，文件与目录同步累计 26,923.694 ms，目录计量累计 438.663 ms。各阶段重叠，不能相加为墙钟或由独立通过关闭原失败。下一步核对每笔写入的预约、WAL 授权与结算转换，先证明取消和崩溃边界再优化事务次数。

WAL 预约/授权优化已按 fingerprint `b991272ab4dcba7ca1bf87ee5e3c42b19ec2951ab8ab994fd2f7c3bd2ab6fc3a` 定向批准并应用[九文件候选](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/wal-write-proposal-20261126.md)，[应用凭据](../../.tmp/closure-20261123/wal-write-application-20261126.json)记录应用时九个前后像全部匹配。[Windows 后验](../../.tmp/closure-20261123/wal-write-native-20261126/summary.json)六阶段通过：存储 57、Memory 180、恢复/并发 38，共 275 个实际执行用例，以及严格 Clippy、全 workspace 消费者编译和原框架自检；Windows 的 Unix 恢复目标零执行不计通过，保留冻结候选的四项 Linux 证据。当前七个 Rust 后像仍匹配批准候选，两份框架随后补入健康契约，不能再称当前九文件全部等于冻结后像。隔离性能中位由 45.25976 降至 37.95345 s、账本发布 4,059 降至 2,822，仍只归属原输入；原一秒断言、额度及历史失败保持。原板端 r42/D15、相机、当前 WAL 产物 RSS/发布包、容量与完整门继续开放，媒体 GC 继续暂缓。

本轮健康回归已在原 `microduck_health.rs` 与原框架沉淀：Linux 6/6 与严格 Clippy 通过，显式健康成功/失败均零 provider 调用，原模型路径仍核对两次调用和公开工具结果；显式结果从父请求的结构化步骤报告读取。超时 abort/join 模拟服务。FakeIo 补齐自然租约过期、旧租约拒绝、显式重新 acquire 后单次 stop及另一连接不能借用租约；人工交接复用原等待沉降后通过。两平台框架自检通过，产品结果与框架自检不合计；[健康及首次协议失败](../../.tmp/closure-20261123/board-runtime-20261126-retest/summary.json)和[协议修正后结果](../../.tmp/closure-20261123/board-runtime-20261126-protocol/summary.json)分别保留，前两轮健康失败目录也不删除。这些软件结果不证明真机、普通模型排队或活跃 move 与另一连接 stop 的并发接口已收口。

急停测试的超时收尾已在原 `facade_estop_under_load.rs` 补齐并完成 Linux 后验：保留原 JoinHandle、超时 abort/join，共用失败收尾，以 RAII 归还活动计数；原六席、四持有者、八轮及一秒断言保持。[新旧故障对照及正常路径](../../.tmp/closure-20261123/context-closure-verification/cleanup-verification/summary.json)四阶段通过：旧测试停止不回复时缺少收尾；新测试同故障下 shutdown 成功，工具与 active/waiting 均归零；原八轮测试退出 0（33.01 秒，停止 p95 459.162 ms），严格 Clippy 退出 0。两个故障子测试按预期非零退出，不计为产品通过；原准备阶段间歇失败继续开放。[选择性清理](../../.tmp/closure-20261123/context-cleanup-receipt.json)已删除四份可再生 bytecode 与两个空目录，共 71,592 B；原 Windows 前像与所有失败/恢复现场保留。整体继续 **UNVERIFIED**。

2026-11-25 历史容量门退出 1：`.tmp` 为 2,969.47/1,024 MiB，受管总量为 10,230.28/8,192 MiB；外置 Cargo 缓存当时为 8,007,512,388/8,589,934,592 B，仍在原限值内。其他所有者产物与保护数据保持，[历史容量凭据](../../.tmp/closure-20261123/estop-cleanup-final-capacity.json)保留原退出码。2026-11-27 选择性清理后按原参数复验仍退出1：target 7,356.09/7,168 MiB、`.tmp` 3,504.85/1,024 MiB、evidence 64.39/64 MiB、受管总量11,108.91/8,192 MiB，见[本批容量检查](../../.tmp/closure-20261123/workspace-management-20261127/capacity.json)。两次测量属于不同日期的完整状态，不把本批退休量当作两者差值；本次未重新测外置缓存。小范围清理不能代替容量验收，不扩大额度或清除其他所有者/保护内容，整体继续 **UNVERIFIED**。

2026-11-27 已核对270项dirty、40项原暂存内容、两份锁文件与11文件候选前像；本轮早段只修改本任务的TODO/设计文档。文档状态记录已提交为 `030a452ca17f78c154255909c786e6e2effc93db`，使用单一本地分支 `codex/workspace-closure-20261127` 和独立Git索引，main HEAD与原暂存区保持，未推送。[选择性清理凭据](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/generated-retirement-20261127.json)记录12个生成文件、14个空目录退休：逻辑279,567,198 B，D盘可用空间增加279,584,768 B；只涉及一份可重建编译缓存和11份匹配后像的补丁校验副本，候选源码、缓存receipt、原红测及全部失败/恢复现场保留。Docker实测只有钉值统一镜像、零容器/卷，未执行VHDX压缩。源码提交须先确认归属、整合已批准依赖并验证实际待提交树；详见设计第11节的工作区和提交规则，不能把文档提交视为产品收口。


当前仍为 **UNVERIFIED**。最新实测汇总为 [TEST-REPORT.md（2026-11-23）](../../.sisyphus/evidence/full-stack-20261122/TEST-REPORT.md)，本轮只读核对了 10 分钟混合压力、相机、八并发与 provider 断供/恢复的原始记录。旧 [板端 D1–D15](../../.sisyphus/evidence/full-stack-20261122/archive/AGENT-DESIGN-DEFECTS.md) 及相关报告由另一任务移入 archive；八份旧文档与两份原始记录的 SHA-256 保持。板端 `b2e4884` 与本次冻结软件候选分别登记；目前缺该板端产物的完整源码输入摘要，不能推断包含后续全部修复。最新反例、精确候选和审批范围见 [r49 跟进契约](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261122-direct-tool-implementation/evidence-followup-contract-r49.md)，既有通过证据见 [主线收口记录](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261122-direct-tool-implementation/full-stack-mainline-summary.md)。

| 问题 | 当前主线证据与实际边界 | 剩余验收 |
| --- | --- | --- |
| D1 空 Assistant | 已批准的 provider 空结果拒绝及 r47 正文/ACK/重启回归保持。r49 空 `REVISED:` 擦除正文缺陷已按定向批准修复；普通/流式四个反例转绿，合法多行改写、持久最终正文、唯一 Completed 和共享预算保持 | 用新产物逐字关联同一 run 的 provider、反思、最终消息、ACK 和重放。软件反例不能证明板端 D1 的唯一根因；当前完整模型隔离仍被共同 cgroup 祖先边界阻断 |
| D2 并发差异 | 原四请求屏障证明单席真实工具占用期间仅一个进入，拒绝项零 claim。最新板端诊断路径实际仍为 1 active/0 waiting，但配置 `max_concurrent_runs=2` 时 API 报告 `available_active=2/available_waiting=16`；这是报告与执行不一致，不能归为用户配置错误 | 先报告所选准入通道及生效值，再以带 model socket 的隔离宿主验证普通队列、重放和许可沉降；归入下节准入任务，不从诊断结果扩大槽位 |
| D3 database_lock | 获批 WAL 预约压力、尾部分配及 Windows SHM 修复保持；r46 原工作流 11 项实际通过 | 原板端锁竞争与组合准入慢的持有者、锁阶段及等待时间仍需实证，不能以一次通过宣告根因已修复 |
| D4 观测积压 | 获批补丁在每次 `agent.observe` 时新建订阅，避免沿用闲置连接的旧积压；旧单次观测红测、候选 FakeIo、三个固定种子、13 项 daemon 单测及严格 Clippy 已登记 | 用匹配补丁的部署产物复测长时/切换场景；250 ms 等待与新鲜度不变，仍不承诺连续运动频率 |
| D5 人工接管 | 实际人工 socket 方法是 `agent.release_manual`，不是 `robot.release_manual`；交接和未决动作继续阻断释放 | 在主 policy 下验证人工接管、显式归还、再次 acquire、断连与过期；不自动替操作者解除所有权 |
| D6 health 延迟 | 原板端约 2.7–3.4 s 与深压 13–16 s 均保留；最新 10 分钟混合压力 health 44/44 非空并 ACK，延迟 2.997–4.442 s。这是监督查询，不能作为 50 Hz 安全回路，也不能证明 provider 已恢复 | 新产物按准入、持久写入、RPC、终态拆分计时；一次预热、三次同口径实测，不增加常驻计时线程 |
| D7 成功边界 | 非空结果与纯工具调用分开验证；已接受、待 ACK、Failed、Uncertain 和物理目标 unknown 保持区分 | 客户端检查终态、错误和完整正文，HTTP 200/ACK/模型文字不能单独满足任务判据 |
| D8 重启记录 | 由 `restart.rs` 与 deploy 的另一写入者负责，本轮只读；缺失记录、耗尽与掉电恢复不通过删除控制目录处理 | 对冻结候选验证同 boot、换 boot、旧活动 owner、损坏/缺失记录、额度耗尽及明确的人工对账路径 |
| D9 构建缺 serve | 使用固定 feature/profile 的完整运行目录；默认 CLI 构建与 headless 部署不能混用 | 包内实际执行 `serve --help` 与 gateway 帮助，核对 feature、ELF、私有 SQLite、manifest 与产物 hash；不改变默认 feature |
| D10 ACK 与重试 | 原 pending ACK 不占单席执行槽回归保持；r47 验证 ACK 不丢正文、不再次调用模型。网关仅在 HTTP 429 且顶层 `retryable=true` 时返回 `Retry-After: 1`；本次 Linux 网关 31 项及严格 Clippy通过，包含强化后的传输边界 | 部署复验未 ACK 后仍可提交、原结果可读、原身份重放零执行；1 秒是等待提示，不保证容量可用 |
| D11 planning deadline | 原任务 35 s，恢复预留 5 s，provider 最多 30 s。仿真 4096 在 40 token/s 下约 103 s；`cloud_sim` 的非流式正文很短，usage 是用于模拟等待的计数，不能证明生成了对应 token 数。装配代码读取 `config.agent.max_tokens` | 保存实际 `[agent]` 配置位置、新 lease 指纹与 wire `max_tokens`；核对 512 改动确实生效后比较。先验最终正文非空，再验超时后上游关闭与许可，不直接放宽期限 |
| D12 图片预算 | 获批去重及引用/Base64 同口径估算保持。8192 context/512 output 的 12,420 B 原红测通过；板端仍报告 3733/2742 token 拒绝。真实相机 PNG 574,862 B 超帧，165,143 B 经 Base64 为 220,192 B，能进入但仍被 context 拒绝 | 按下节“功能修复的后续验收”完成预算分项、持久图片与 provider 投影、明确 413 处理；复验原 16384/4096 及有效 512 配置。API 8 MiB 不能代替 256 KiB 帧限；相机来源与新鲜度另验，手工上传或仿真云 200 不证明视觉任务完成 |
| D15 预约记录容量 | 真实限制为 64 条，合计普通预约、request tail 与 in-flight allocation；不是磁盘满。r49 已按定向批准修复最后普通写入结算未退休 Release 尾记录；四个同步/异步与 commit/release 反例转绿，未决写入及 AckPending 继续保护，两平台原 100 请求压力通过 | 按下节验证正常八并发及真实饱和，保存只读 ledger 分类、owner/run、结算阶段与产物输入。八请求 raw 为 4 条容量 429、2 条 Failed 容量错误、2 条空 Completed；目前不足以证明唯一根因。使用占用屏障，不规定错误的“最多一个成功”，不添加自动重试 |

此前 Linux 组合 r46 实际执行 810 项，包含 runtime 库 740 项与工作流 11 项，零 ignored；原普通六席、四个普通工具持有者、八轮、饱和/停止各 1000 ms 的断言保持，停止 p95 为 620.853 ms。r42 原失败在同一秒内普通准入为 69/147/527/1101 ms，仅一个工具进入；其原因仍未确定。r44/r46 独立或组合通过只证明这些执行，不能删除原失败。r49 新增三项回归由两平台各 1 passed/2 failed 转为各 3 passed；原合并回归 Windows 84 项、Linux 83 项，零 failed/ignored，含各自原 100 请求压力。两平台第 100 次采样预约条数为零，所有采样尾记录为空。Windows 第 34 次采样有 1 条预约、额外 961 B，第 50/100 次归零；原采样未标识具体 writer，不据此认定根因。原增长判据通过；约 4 MiB WAL 增长预留是待检查点结算的增长承诺，不是预约记录泄漏。新回归并入原 failure-race-unit-contract，不新增 runner。随后仅修复两组 provider/反思测试的账本池收尾，两平台各 2 项及全目标严格 Clippy 通过，临时数据库无遗留；与之前合并回归分别绑定测试源码摘要。全库 fmt 复查只剩另一写入者 restart.rs:77 的导入顺序，未修改该文件。历史 9/0/2 不再作为当前未执行数量。

最新板端 SIL 总报告补齐 10 分钟混合压力：11,991 次命令、11,966 accepted、25 次 robotd -32603 busy；120 个控制频率样本最低 49.854 Hz。相机 5,650 帧、零错误、平均 11.66 fps；health 44/44 非空并 ACK。五轮 policy 切换最低 49.811 Hz，仍有一次 tick skip 待定位；pickup/pet 仍为模型级。短时 101 样本的 claw PSS 最大 27,994 KiB 属于板端 `b2e4884`；它不代替当前候选 RSS、真机动作或长时验收。

2026-11-24 的 [T13 满载分析](../../.sisyphus/evidence/npu-20261123/full-load-20261124/ANALYSIS.md) 是新的独立失败输入：五分钟 available 最低169.9 MiB、温度最高93.1°C，相机4.91 fps、NPU平均621.16 ms；另三分钟最高93.8°C，Microduck 7097次发送、7082次接受、15次busy，发送率39.4 Hz。系统内存不能替代 Agent RSS，RPC发送率不能替代 robotd 控制tick。原summary中429明确是单席 `runtime_tasks: 1/1` 的准入拒绝，503明确是诊断模式只接受health的限制；没有证据将它们归为模型连接失败。context原参数4096/2048、headroom256、fixed_input2164，固定输入已超过剩余1792 token，须先核对配置与wire。板端产物尚未匹配当前候选，不能由旧软件通过或无OOM覆盖。

剩余推进以本节下方统一六批清单为准；以下是容量、功能和历史输入的事实核对，不另建执行清单：

T13仍为待验输入：独立camera/NPU工作者的沉降、最新帧背压、真实热/内存参数与控制保障归第六批；不直接采用25–30 Hz、85°C或250 MiB建议。原满载证据、owner/session/sequence与250ms意图保持，原生命周期负责降载及恢复。
工作区容量历史与当前缺口（归第六批）：2026-11-25 已按归属退休本批 claw-runtime/claw-api dev 产物并选择性删除三项 `.tmp` 缓存，原清理及失败证据保留。后者逻辑回收 245,322,624 B，D 盘可用空间实测增加 271,843,328 B；原锁、index、发布文件与测试哈希保持。[清理后计量](../../.tmp/closure-20261123/native-resource-r23/post-gate-capacity-final.json)为根 target 6,557,519,871 B、外置 cargo+target 8,330,799,363 B、`.tmp` 3,026,970,171 B、evidence 66,945,558 B，属于摘要更新前计量。`.tmp` 仍超过原 1 GiB，不能宣告空间门通过；其中 NPU 与 wheel 目录合计 2,064,047,715 B，仍由原所有者核对。根 target 与外置缓存已在原上限内，不重复清缓存。历史 facade 前像归档不重复操作，独有失败现场、DB/WAL、未决动作、恢复证据及其他所有者文件保持。
- [x] Docker物理释放的历史核对：11 月 21 日已对 `D:/Docker/wsl/disk/docker_data.vhdx` 完成获准的 DiskPart 压缩、分离和 Desktop 恢复；恢复自检后净释放 17,354,981,376 B（约 16.16 GiB）。[本轮对账](../../.tmp/closure-20261123/native-resource-r23/docker-compaction-reconciliation-20261125.json)绑定四份原始凭据，关闭重复待办。当前数据盘长度 12,171,870,208 B 属于后续使用状态，不能否定历史压缩或计作本轮释放。本轮没有再次停机、调用压缩工具或操作 radxa-build。

历史复盘表区分当时解决的问题与当前仍需验证的行为。各轮锁文件、dirty 输入和产物不同；同一 HEAD 不足以证明候选等价。

| 历史阶段 | 已有成果与证据 | 对当前收口的约束 |
| --- | --- | --- |
| 2026-11-18 三步门禁 | [终版证据](../../.sisyphus/evidence/three-step-20261118/)：薄壳委托、Rust 静态编排和产物对拍 | 历史时效与体积不是当前 Agent 功能或发布证据；统一入口与原硬门继续使用 |
| 2026-11-19–20 集成运行时 | 原六批计划接通固定技能、原 scope、结构化工具结果及受管媒体；历史实施记录在本文件下方 | 不恢复 SOP 直调、默认预算或临时图片旁路；真实补充输入和相机任务还要完整验收 |
| 2026-11-21 生命周期 | [原子尾部分配与组合验证](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261121-tail-allocation-followup/report.md)、停止隔离与人工工具统一 | 准入和记录释放跟随真实工作；原失败、未决动作和 ACK 保护不因后续成功而删除 |
| 2026-11-22–23 结果与容量 | [主线修复记录](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261122-direct-tool-implementation/full-stack-mainline-summary.md)：空 provider、空反思、完整正文/ACK/重放、图片预留和 Release 尾退休 | 软件反例已修复；板端 planning、图片、并发仍失败，缺当前候选的等价产物和完整链路 |
| 2026-11-23 调度与记忆 | [当前应用链](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/scope-validation.json)：旧调度收敛、字面 FTS、LIMIT 前过滤、完整预算与 KGR 来源 | 复用已应用代码；不将词面召回当中文语义检索或实时观测。GC 分页仍按用户决定暂缓 |

实际功能按下表收口，不以 HTTP 200、测试总数或镜像统一代替场景完成：

| Agent 功能 | 当前可依据的能力 | 本轮必须补齐的行为与验收 |
| --- | --- | --- |
| 确定性工具与固定技能 | facade 统一请求、原 owner/预算、确认和 ACK；显式路径零 provider；板端 health 44/44 非空并 ACK | 保留参数错误零 I/O、原 child 续跑和重复请求零执行；按实际 profile 验本地巡检并测延迟阶段 |
| 自然语言规划与结果报告 | 空 provider/空反思反例已修复，完整正文持久与重放已有软件回归 | 新产物贯穿有效配置、wire、非空最终正文、ACK 与重启；断供恢复后重新完成真实请求，不能只检查可用探针 |
| 视觉观测与巡检 | ToolOutput、MediaRef、MCP/provider 投影、媒体与 checkpoint 已有实现及目标回归 | 合法真相机副本进入同一图和模型请求；宿主来源/session/sequence/时效与有限判据接通；413 和 context 拒绝可解释、草稿可修改且不自动重试 |
| 受限动作与停止 | opt-in、匹配 FakeIo 写入、新观测、独立停止许可及未决停止隔离 | 原动作/停止记录分别保留；busy、丢 ACK、切换与人工归还联合验证，证据不足仍 unknown。50 Hz 和物理刹车归控制/HIL 验收 |
| 人工确认与补充信息 | 原 run 确认、取消和恢复入口存在；`resume(run_id, approved)` 只处理 WaitingConfirmation | 补充输入功能尚未实现；区分运行、未沉降、确认、输入等待及 RecoveryRequired，保留原位置/计划/预算，输入不批准动作 |
| 记忆与事件经验 | SQLite/FTS5、MemoryRouter、ECC 和 KGR 来源复用原实现，已批准读路径修复 | 从已提交事件形成有来源摘要，恢复/ACK 不重复抽取；验时间/设备查询与中文场景召回，失败经验保持待审 |
| 资源保护与恢复 | WAL/SHM/尾退休及原 100 请求压力有目标证据；媒体保护和有界维护已存在 | 原 r42 与八并发的持有者/阶段定位；真饱和准确拒绝，沉降后恢复可用；备份/迁移/GC 崩溃窗口与重开验收，GC 已恢复实施及独立验证 |
| 治理、客户端与交付 | 工具 profile 已原子应用，GUI 已接通提案、审批和显式应用；模型完整后像对账已有软件验证；统一 Docker 和现有门禁复用 | 保留模型旧指纹拒绝和同次对账；继续 GUI 错误适配、全库测试语义审查、当前资源与产物、完整门及干净树共同验收 |

最新 [八并发原始记录](../../.sisyphus/evidence/full-stack-20261122/raw/agent_concurrency8.json) 可直接核对四条准入容量错误和两条 Failed 的 `resource_limit`/`retryable=false`；两条完成正文确实为空。旧 [四并发记录](../../.sisyphus/evidence/full-stack-20261122/raw/agent_concurrency_after.json) 的两条 Failed 没有 error 字段，不能用八并发错误补写其历史原因。两组均未记录具体预约持有者、写入阶段或有效容量快照，根因仍未收口。资源是否暂时可恢复须由实际生命周期决定；不能因为 HTTP 429 就自动添加 Retry-After 或重试。原缺陷报告的“最多一个成功”只在实际单席占用夹具内核对，不能作为八席场景的通用期望。

- [x] Hindsight 轻量接点评估与本地检索修复：固定上游提交并核对 retain/recall/reflect、数据库、53 项直接基础依赖与模型声明；采用有界来源和证据整合思路，默认运行时不新增服务或模型。真实 FTS5 分数超过 1 被路由压平的红测已修复；两平台 memory 库各 172 项及 intelligence 组各 19 项通过，零 failed/ignored。后续事件摘要、时间/设备精确查询和外部服务均不据此视为完成；具体接点、成本与回归见 [Hindsight 核对](2026-11-23-hindsight-memory-review.md)。
- [x] GUI 原测试夹具精度修正：仅修改 `store.test.ts` 的原用例，使用真实 RunSnapshot 形状，验证 gap 后正文/序号恢复，补齐合法快照调用，并在原 ACK 用例内验证等待、失败保留和显式重试；纠正只调用 start_run 的旧测试名称。原错误 mock 加正文断言后真实失败，候选五项 npm 检查全部 0，六文件/273 passed、零 failed/skipped；已应用且未增加用例或修改 GUI 产品代码。索引与锁文件保持；原 GUI quality 阶段仍受 evidence 容量守卫阻断，不能由这五项检查替代，见[单文件验证](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/gui-fixture-quality-validation.json)。
### 对话进度与板端覆盖分流（2026-11-30）

2026-12-01 主线源码阶段收口：经三个子代理按文件归属交叉复核，20 个既有源码/测试后像已分六个本地提交保存：Bash 逐文件语法检查 `6e6b922`、部署库/脚本 `8dd13ce`、CLI 错误传播与记忆列表 `38d0d1d`、probe/健康脚本 `4274444`、GUI 投影与同步互斥 `32a97a4`、并发/技能范围/网关契约测试 `8147b7a`。部署库提交后紧接 CLI 消费者提交，没有发布中间状态；原 staged Dockerfile 删除与他人 `deploy/` 内容保持。本轮核对和提交未改变这些受测源码字节，也未重新编译或执行产品测试；历史 28 项 xtask、64 项 deploy、16 项 CLI、4 项 probe、39 条 health 断言、361 项 GUI、12 项 Windows matrix、14 项 Linux 私有 TEMP skill_scope 和32项网关结果仍各自绑定原 HEAD、平台与冻结输入，不累加或重标为新 HEAD 全门。GUI 的锁定安装及完整前端流水线此前已实际通过；该轮视觉证据仅为 Run Center 深色桌面/窄屏两视口，原生 Tauri/真实 IPC 与完整视口/主题当时仍待验。监控文档另收敛 GLIBC 固定提示、原生 `ldd` 与 D18 默认环境的证据表述，不新增板端通过结论。逐提交路径、index 保持、输入与日志哈希、审阅及回滚边界见[阶段交付](../../.sisyphus/evidence/mainline-20261130-session/source-stage-commits-r1/delivery.md)。27 文件保护候选字节保持未应用；原提案 HEAD/index 前置已因本轮提交失效，使用[后继提案](../../.sisyphus/evidence/mainline-20261130-session/waiting-input-submit-full-lib-r1/proposal-source-stage.json)重新绑定，仍须定向批准。整体继续 `UNVERIFIED`，本地阶段提交不代替完整门或发布资格。

2026-12-01 界面及评分后验：静态评分原谓词不能识别已有文字／多模态条件调用，已在共享调用形态处最小修正，并要求两条 Tauri 命令均注册；直接提取实际谓词的 2 项阳性、8 项阴性通过，新回归接入本地与 CI 原 GUI 门，提交 `7c3d15c`。静态得分 100/100 只证明该评分，不代表界面行为或完整门。完整 App 预览检查另发现 `unavailable` 与 null 缓存被误判为契约错误；Worktree 两行修复及无原生桥回归已提交 `2cc56c6`。旧生产像的新增用例实际失败，修复后相关 5 项通过；锁定离线安装、typecheck、lint、全量 Vitest（6 文件、362 项）和 build 均退出 0，134 个 GUI 输入与 54 个构建文件均已冻结。前两轮视觉证据因仍处于加载状态被拒收，第三轮在 Worktree 最终状态断言真实失败；第四轮实际通过 4 视口 × 2 主题 × 10 面板共 80 唯一组，并检查最终 marker、无 loading/busy/skeleton、焦点、溢出、44px 控件及 reduced-motion。主代理实际目视六张代表图，独立审阅核对全部 16 图哈希及浏览器／服务退出；仅为无 Tauri 的浏览器预览，不覆盖原生 IPC。执行输入仍是父 HEAD `36989d5` 加六个明确后像，不能重标为提交后完整门。详见[本批交付及输入登记](../../.sisyphus/evidence/mainline-20261130-session/acceptance-followup-r1/delivery.md)与[第四轮报告](../../.sisyphus/evidence/mainline-20261130-session/full-app-viewport-r4/visual-report.json)。

同批历史 ELF 复核：GNU 与 LLVM 两套 reader 对五个产物的架构、依赖、版本索引及 WEAK 标志一致，均为 ELF64 小端 AArch64；含 WEAK／非 WEAK 最高 GLIBC 依次为 claw 2.30／2.29、claw-gateway 2.30／2.29、robotd 2.30／2.30、libgcc_s 2.17／2.17、libsqlite3 2.29／2.29。仅 claw 有 `$ORIGIN/../lib/claw` RUNPATH；gateway 与 robotd 需要 libgcc_s 但无 RUNPATH/RPATH，有界核对现有启动配置未找到私库搜索路径补偿，故私库定位仍未获证明，不能推断板端必然失败。这些字节只归属历史 `38ceb4c + 未提交优化修复`，未执行 ELF 或部署，也不证明当前 HEAD 可复现构建。详见[逐产物原始解析与限定](../../.sisyphus/evidence/mainline-20261130-session/historical-elf-abi-r1/report.md)。本轮保留全部失败、原暂存删除与他人 deploy；双锁及保护候选不变。完整 required 门、容量、原生 Tauri/IPC、正式包体与资源、ACK/媒体 GC、D14、设备/HIL/长稳及其他原 TODO 继续开放，整体 `UNVERIFIED`。旧保护提案的 HEAD/index 和仅两文档漂移前置失效，后继[应用基线提案](../../.sisyphus/evidence/mainline-20261130-session/acceptance-followup-r1/application-proposal.json)仅重绑相同候选，仍须具体批准，未应用生产。


2026-12-02 D15／U7 软件契约后验：部署 verifier 只检查 claw 并借用其目录，新增 gateway 自身无 RUNPATH 的函数回归实际失败后，已修正为分别检查 claw、claw-gateway 与可选 robotd 的 AArch64 身份及各自直接私库路径；RUNPATH 存在即优先，空值不回退 RPATH，原始目录组件交给文件系统解析，避免不存在的 missing/.. 被提前消去而误通过。assemble 旧布局与 host-provided 名单保持；xtask 在 manifest 后、成功摘要前复用严格 verifier，提交 `64a38eb`。同一父 HEAD `d430cfe` 加冻结后像的 deploy-core 69 项、xtask 28 项、gateway 原32项及新增 HTTP 1项均实际通过，零失败或忽略；格式与三包 all-targets 严格 Clippy 退出0，exact 回归为69项子集，不累计。真实小型 AArch64 C／私库与 QEMU 最终3场景通过：合法包三程序均可运行，分别去掉 gateway／robotd RUNPATH 时 xtask 拒绝且无成功摘要，实际 QEMU127指明缺失私库。首次驱动因不存在的交叉前缀 readelf 停止，下一轮因旧 sysroot 不可得停在原启动检查，两轮整体退出2均保留；仅修临时驱动并复用镜像现有SDK及同一字节xtask后独立通过，没有重编译补跑已通过套件。HTTP 新用例真实启动 gateway，经鉴权、回环HTTP及控制UDS核对原run、Cancel及正文，结构化终态错误完整映射502、不可重试且无Retry-After，提交 `26cd2b3`；仅证明适配器，不关闭真实facade其余终态／幂等或整项U7。独审、逐轮输入、六产物身份及失败原件见[本批交付](../../.sisyphus/evidence/mainline-20261130-session/software-contracts-r1/delivery.md)。双锁、27保护前像、原暂存删除与他人deploy/保持；联合缓存8,332,321,021 B未超原8GiB。真实发布包各程序私库定位、同源构建、ABI／原生loader、D16安装根绑定及完整required门仍待验收，小夹具不替代板端。保护候选仍未批准未应用，旧应用提案已因HEAD/index及源码前置漂移失效，审批前须重新绑定；整体继续UNVERIFIED。

2026-12-02 D15 构建入口后验：确认 Linux 构建脚本仅 claw 设置私库 RUNPATH，gateway 仍用 cargo build。扩展已接入门禁的 Python 夹具后，原14项实际执行，两架构均在 gateway 命令断言失败；仅将 gateway 改为 cargo rustc --bin claw-gateway 的叶二进制链接参数，并增加产物 RUNPATH 断言后，同14项、shell语法与ShellCheck均通过。固定无网镜像和原共享缓存内，从冻结生产命令取得参数，分别实编当前源码的 AArch64／x86_64 gateway，Cargo均记录 fresh=false；产物分别2,045,808／2,339,296 B，均含 $ORIGIN/../lib/claw，最高GLIBC需求均2.30。AArch64使用明确标注的历史claw／SQLite组成混合包，严格打包与复验通过，QEMU跟踪实际加载包内libgcc；只将当前gateway的RUNPATH等长改向不存在的lib/miss目录后，严格打包退出1且无成功摘要，SDK回退虽能启动却未加载包内库。x86_64宿主loader同样实际加载包内libgcc；不是glibc2.31原生宿主或板端证据。收据、输入及产物hash见[本批交付](../../.sisyphus/evidence/mainline-20261130-session/build-runpath-r1/delivery.md)。未整跑重建claw／SQLite、未构建robotd，不关闭完整同源发布包、正式体积、原生ABI／loader、设备或完整required门；缓存最终观察8,336,714,695 B未超8GiB，证据目录仍超64MiB。27保护候选未批准未应用；整体继续UNVERIFIED。

2026-12-02 robotd 构建来源续验：新增 `scripts/build-microduck-robotd.py`，从本地Git显式归档固定上游提交，仅应用原agent补丁，保留原锁与release默认配置，复用既有SDK和共享target，通过离线cargo rustc设置字面量私库RUNPATH。稳定独占源码路径避免每轮随机路径改变Cargo指纹；真实Git反例证实外层仓库会令git apply退出0但未改正文，现仅对apply隔离仓库发现，并加入实际正文回归。原14项保留，最终18项及语法检查通过；RUNPATH参数与Git隔离两类mutation分别触发三个subtest和一项正文失败。真实AArch64离线构建已进入依赖编译，但联合缓存从8,336,714,695 B增至8,600,405,073 B，超过原8GiB上限10,470,481 B后被守卫SIGTERM，leaf为-15、容器收据为2；不记构建成功。只读后验确认两架构均无release robotd或bin fingerprint，未取得本轮归档/构建后锁摘要、ELF或loader证据，不以历史产物替代；不继续重试、另建缓存、放宽预算或自行删除。定向验证、失败现场与独审见[本批交付](../../.sisyphus/evidence/mainline-20261130-session/robotd-build-r1/delivery.md)。双锁、27保护前像、原暂存删除与他人deploy/保持；保护候选仍未批准未应用，完整required门、正式包体、同源包、原生ABI/loader、GUI/IPC、D14、ACK/媒体GC、设备/HIL及长稳继续开放，整体UNVERIFIED。

2026-12-02 robotd 解释器补证：在固定无网 Linux 镜像中显式使用 Python 3.15.0b1，原18项夹具测试全部执行并通过，零错误、零跳过，三文件内存语法检查通过。首次隔离实验因64MiB临时挂载默认为noexec而产生14条failure记录（含subtest）；仅为夹具目录补exec并更换独立attempt后转绿，测试逻辑与输入未改，原失败保留。两轮均未挂载真实Cargo缓存，编译器、Cargo和ELF使用临时替身，真实Git仅作用于临时仓库；独审核对18个唯一结果与源码方法集合及全部输入hash。该结果仅补显式3.15解释器的Linux定向证据，不是Windows原生门、完整required门、robotd实构建或ELF/loader验收；实际缓存超限与27保护候选待批保持。收据、失败和独审见[解释器补证](../../.sisyphus/evidence/mainline-20261130-session/robotd-python315-r2-retry1/delivery.md)。

2026-12-02 资源与robotd续建准入后验：用户明确批准fingerprint `1916c58054a5137a2bf7ff9f138753943eef0878998532cff0d2cdffd9db2903` 后，重新核对604项/15,273,725 B恢复输入、HEAD/index/双锁、27保护前像、镜像/卷归属和零消费者，仅退休指定148,119,016 B测试ELF；一次性收据已消费，联合缓存由8,600,405,073 B降至8,452,286,057 B，其余70,355文件元数据摘要及16项保护内容哈希保持。固定Linux Python 3.15.0b1的维护夹具16项全部通过、目录fsync未mock；构建监控器修正最终日志超限漏判及后验异常后成功标志未清除，五项真实子进程夹具在两行测试路径映射修正后全部通过、零跳过，首次4通过1失败原件保留。已冻结一次8.25 GiB本地续建计划，正式8 GiB、CI及required门未改；两次启动均在执行前因自动权限审查超时被拒，普通权限Docker管道亦不可用，started收据不存在，真实续建/新ELF/loader均NotRun。容量盘点确认.tmp和evidence仍超各自门限，未将历史退休量重复计回收或自行删除其他对象。完整记录见[本批交付](../../.sisyphus/evidence/mainline-20261130-session/space-management-r3/delivery.md)。未应用27保护候选、未改锁、原暂存删除及deploy/；完整同源包、正式体积、原生ABI/loader、required门、设备/HIL和原TODO其余项仍开放，整体UNVERIFIED。

本节接续上一对话中断前尚未交付的覆盖分流工作。基线为 `38ceb4c7a7d338194ded793d63581a6f7dc7d21e`，分支 `codex/workspace-closure-20261127`，工作树 dirty。来源是[板端覆盖总结](../../.sisyphus/evidence/npu-20261129-param-matrix/TEST-COVERAGE-20261130.md)、[板端报告 §16.5/§17/§18](../../deploy/radxa-zero3w/TEST-REPORT.md)、[既有共享源码审阅](../../.sisyphus/evidence/agent-board-20261130/test-triage/mainline-review/mainline-defect-triage-20261130.md)及[本次进度核对](../../.sisyphus/evidence/progress-reconcile-20261130/progress-review.md)。本节中的 D1–D16、U1–U16 均指该板端报告，D17–D19 来自其续接期间新增的 §18；此前 full-stack 的 D1（空 Assistant）、D15（预约容量）等编号维持原义，不能按数字合并问题或证据。

对话核对初期，任务看板的四个 GUI 文件、`concurrent_workflow_matrix.rs` 和 `skill_scope.rs` 匹配原验收后像。原 GUI typecheck/lint/test/build 退出 0，测试为 356 passed；Runtime 并发矩阵 12 passed；`skill_scope` 原 Cargo 命令在私有 Linux 临时目录 14 passed。上述为历史输入结果；后续 GUI 两文件变化及当前验证单列如下。Windows 绑定目录的同一目标 14 failed 仍保留，不能用 Linux 通过关闭该环境限制。受控浏览器布局证据不代替原生 Tauri。

2026-11-30 续接审阅核对了 `gui-review-cross-control` 的两份源码及四份日志 SHA；其 357 项通过回执绑定当时后像，但 run-level 操作先触发时仅更新 React state，重绘前的 ECC handler 仍可进入。`gui-sync-guard` 仅修改 `RunCenterPanel.tsx` 与 `components.test.tsx`，复用同一个同步 `actionPending` ref，覆盖 confirmation、ACK、cancel、ECC review/adjudication 的对话框和后端等待阶段，所有 `finally` 释放；三项同一 `act` 的反向点击回归先实际失败，再随补丁通过。最终 typecheck/lint/Vitest/build 均退出 0，6 个测试文件、361 项通过；首次全量的新测试 mock 泄漏已在测试自身的 `afterEach` 修正，原失败日志及旧断言保留。主代理已核对当前源与四份最终日志哈希，见[实施回执](../../.sisyphus/evidence/precision-fixes-20261130/gui-sync-guard/implementation-receipt.json)。本批未执行 `npm ci`、原生 Tauri 或完整 required 门，不授予发布资格。

随后使用同一组件源码与实际 CSS 的受控 Chromium 夹具，在 `1440×1000` 和 `390×1000` 检查了 document/运行卡片无横向溢出、7 个按钮均至少 `44×44px`、键盘可达及 `2px` 可见焦点、ECC 等待禁用/取消恢复和 reduced-motion 下 spinner 无动画。6 张截图与两份 ARIA 快照见[浏览器回执](../../.sisyphus/evidence/precision-fixes-20261130/gui-visual/implementation-receipt.json)，主代理另实际查看窄屏焦点和桌面等待状态图；自有临时服务已停止。此为深色 Run Center 组件、模拟 store/dialog/backend 的证据，不覆盖完整 App、原生 IPC/对话窗口或全部主题/视口矩阵。静态 scorecard 退出 0、92/100，非 critical 的事件测试正则项仍为 false，未改检查规则，也不据此提升全局验收状态。

原 workspace 严格 Clippy 和 all-targets check 曾退出 0；其后 `bundle.rs`、probe 的 `ledger.rs`、两个 deploy shell、`src/cli.rs` 与 `src/commands.rs` 又发生变化，续接期间又观察到 `monitor-contract.md` 和健康探测脚本/测试更新。原全库通过仅适用于原快照，当前整树需重新验收。原 `all -StrictGitState` 尝试因缓存预算问题退出 143，没有最终通过报告；不得为重跑而清理未知数据、增加缓存或放宽门禁。最初对话核对阶段只更新了本 TODO 与进度证据；随后独立 `precision-fixes-20261130` 批次按下述范围推进了代码修复。

`precision-fixes-20261130` 当前候选修复 `memory list` 空查询导致不显示记录的问题：`RuntimeServices::list_memories` 复用现有 `SqliteMemory::get_filtered`，CLI List 保留原总数/展示格式和 100 条上限，搜索空查询语义不变；新增服务层上限/字段回归与 Unix CLI 集成回归。该修复不关闭 D14，CLI 仍经常规 Runtime 启动并保留既有初始化副作用。部署 verifier 现在对命中的私有 NEEDED 库检查 AArch64 ELF 身份，并新增错架构/非 ELF 反例；另有 probe v2/v3 账本组成与坏值 integration test。候选源和回归已写入，但本批 Cargo 命令未执行：2026-11-30 02:07 +08 的固定缓存历史计量为 `9,315,069,510 B`，超过 `8,589,934,592 B` 上限，runner 在产品命令前停止；随后沙箱内 Docker API 访问被拒绝。续接时经只读权限审批已取得 Docker 服务、登记卷标签和零运行容器证据，服务可用；`docker system df -v` 显示该卷约 8.984 GB，这个近似值不是新的精确逻辑字节计量。精确退休 17 个已登记 Cargo 中间文件并重跑的脚本，连续两次自动权限审批超时，均未启动；没有删除缓存或执行 Cargo。待验计划与保护条件见[维护契约](../../.sisyphus/evidence/precision-fixes-20261130/green-20261130/maintenance-contract.json)。当前 Rust 实现保持 `UNVERIFIED`，不以源码存在或格式检查代替行为验证。

2026-11-30 本轮续推重新核对 587 个冻结输入，均与原维护 manifest 匹配；独立静态审阅核对 17 项清单、三份 runner 和原 8 GiB 守卫，没有改变维护范围。只读 Docker 计量得到登记卷 `9,301,205,584 B`，控制目录 `13,876,278 B`，联合 `9,315,081,862 B`，超原上限 `725,147,270 B`。本轮两次精确维护权限审批仍在创建进程前超时，`started.json`、`retirement.json` 和 `commands.json` 均未生成；没有删除缓存或运行 Cargo，不将超时称为安全否决。现存 ARM ELF 的 SHA 和 Cargo.lock 可与历史部署记录对拍，但缺该次 probe 源码输入摘要，不能替代当前同源构建。结果与权限阻塞见[本轮续推证据](../../.sisyphus/evidence/mainline-20261130-session/delivery.md)；D1/D12/D19、完整门及目标均继续开放。

2026-11-30 后续明确授权后，执行通道恢复；原 C82 的 17 个指定 debug 文件已精确退休，逻辑字节减少 `1,077,025,862 B`。原 587 项快照的八项命令实际终态为七项成功、一项失败：probe 四项、deploy-core 六十四项、memory service/Unix CLI 各一项、gateway 三十二项及健康脚本三十九条断言通过，deploy/probe/gateway 严格 Clippy 通过；runtime/CLI 严格 Clippy 因新异步 `list_memories` 上冗余的 `#[must_use]` 退出 101。原失败、日志和前后零输入漂移保留于[实际执行收据](../../.sisyphus/evidence/mainline-20261130-session/green-after-review/receipt.json)，不改写为八项全绿。最终联合缓存 `8,545,767,375 B`、观察峰值 `8,545,946,273 B` 均低于原 8 GiB 守卫；这不是后续编译峰值额度或物理盘释放证明。原批次终态后仅移除上述冗余属性；另已复现并修正 `xtask shell-static` 的多脚本 `bash -n` 只解析首文件却汇总全过的问题，新回归与严格检查待下一独立快照实际验证。下一批必须另外冻结原 587 清单未含的十五个非 `payload` 板卡 `.sh`；它们仅作静态检查，不执行板端操作。整体与完整门继续为 UNVERIFIED。

2026-11-30 16:09 +08 的续验已实际结束：`followup` 的 fmt、runtime/CLI 严格 Clippy、28 项 xtask 测试（含真实 `/usr/bin/bash` 回归）和 xtask 严格 Clippy通过，但原脚本门禁诚实保留失败。随后最小修正两处 ShellCheck 问题，以及打包测试首组漏传已有 QEMU sysroot 的问题；扩展日志先直接复现 QEMU 127 缺 libc，补齐参数后语法 20、ShellCheck 20、health 39 条断言及 bundle 6 条断言全部通过，零实际 SKIP。生产解析、架构/启动/MANIFEST 校验与门槛未放宽。原失败、诊断红证据及后验见[脚本专项独审](../../.sisyphus/evidence/mainline-20261130-session/shell-closure/independent-review.md)。

U11 本轮仅收敛三类工具错误退出码：原二进制的未知 Info、未知 Test、真实文件读取失败均已复现错误返回 0；当前 CLI 复用相邻 Memory 的操作结果/关闭结果合并，三错误返回非零且统一 shutdown，确认/权限/派发与 D14 原行为保持。当前冻结源码实际重建 CLI 和测试程序，七项精确回归及同一产物的完整默认特性 CLI 组 16 passed / 0 failed / 0 ignored / 0 filtered；七项为子集，不累加覆盖数。一个失败例验证启动/关闭的两份 pair manifest，正常读取验证实际配置正文；新产物再跑 health、bundle 和静态门均通过。两锁保持，执行时 603 项实际输入数组零漂移；完整组不含 headless，也不代替 Windows 原生或全 CLI 矩阵，U11/D14 与全门继续开放。为执行仅按新清单精确退休五个本轮测试程序 190,655,024 逻辑字节，原 C82 不重复；首次计量挂载别名错误在首删前停止、零删除，修正别名后前像重验并成功。最新联合缓存终值及观察峰值 8,371,635,434 B，原 8 GiB 守卫保持。详见[本轮交付与证据](../../.sisyphus/evidence/mainline-20261130-session/execution-result.md)和[U11 独审](../../.sisyphus/evidence/mainline-20261130-session/u11/independent-review.md)。


2026-12-01 WaitingInput 当前源隔离候选 R3 已取得同源局部验证：冻结 603 项输入，候选指纹 `3af9131f3ce652226aebd9a517d74f508e3f0d53723ecdeb56d08fffcebdfab9`；fmt、固定 Python 3.15.0b1 的 11 项 reader 测试、runtime/gateway 严格 all-targets Clippy 通过，同源 retry 的 20 项 runtime 精确回归、完整网关 34 项及根 linux-embedded all-targets check 实际退出 0。两项新 HTTP exact 是完整 34 项的子集，不能累加；mock 控制 socket 证明 HTTP 契约，新增真实 Facade 回归另证同进程丢回复后的原 run/原预算显式 Continue 仅执行一次，provider 零调用。首次非 replay 的持久接纳会尝试用原预算继续，重放不重复派发；网关自身只发送一次 Submit，显式 Continue 用于恢复已接纳回执。真实进程重启、非终态预算过期/耗尽、ACK 后实际保留清理和原生 TUI/Tauri 仍未因此通过。

R3 原构建曾在观察到 `8,628,986,073 B` 后由原 8 GiB 守卫停止（runtime build -15，四后继 NotRun），原失败保留。随后独立合同仅精确退休四个新一代 U11 构建缓存文件 `313,797,725` 逻辑字节；两个路径虽与 C82 重合，前像大小/哈希/inode 不同，不是重放旧维护。原四成功项按相同 603 输入复用，retry 五步骤均通过，观察峰值 `8,326,086,108 B`、终值 `8,291,374,781 B`；12 月 1 日只读卷后验匹配两个测试 ELF 与同一终值。不宣称整轮从未超额、瞬时峰值或物理磁盘释放。独审和精确 27 文件[待批提案](../../.sisyphus/evidence/mainline-20261130-session/waiting-input-current-r3/proposal.md)已登记；运行时/checkpoint/recovery 补丁尚未应用生产，须按 AGENTS.md §8.3 明确批准。执行时零漂移与此后仅 TODO 状态登记分别留证；本节和所有 WaitingInput 全功能复选框继续开放，整体 `UNVERIFIED`。详见[执行交付](../../.sisyphus/evidence/mainline-20261130-session/execution-result.md)。

2026-12-01 继续补充原预算过期边界：R3 之上只新增 graph 测试，逆除测试可逐字节恢复原 R3 图源，生产逻辑未变。前两轮失败保留：R1 fmt 排版失败且后三步骤 NotRun；R2 前三步骤通过，但夹具节点前置预期错误，在调用继续入口前失败，对照未执行。最终后像仅纠正该节点预期，fmt、runtime robot 严格 all-targets Clippy、robot lib no-run 和新旧两个过期 exact 全部 exit 0。新增测试用 helper 构造已接纳的非终态 parent，持原 run 锁，两次 Continue 精确拒绝原预算过期，完整 parent/receipt/sequence、原 received/deadline/limits/消费计数不变，零存储写/锁、action 读取和工具执行；对照证明已完成结果仍可读取。这只证明 graph 准入前过期拒绝，不代表真实公共提交跨 deadline、Facade 过期、次数耗尽或重启。最终过期回归 冻结 603 输入执行时零漂移，观察峰值 `8,491,866,152 B`、终值 `8,292,507,631 B`，无缓存维护。当前增补后的 27 文件[精确待批提案](../../.sisyphus/evidence/mainline-20261130-session/waiting-input-expired-budget-r3/proposal.md)指纹为 `076717db51d158cd2792ba1a6f136d4a2de1abdb0f62bd28c540202dc69afd05`；旧 R3 的 20/34/11 项仍按原指纹保留，不声称在 最终过期回归 重跑，不相加为新的整组。新候选尚未生产应用，WaitingInput 全功能与整体 `UNVERIFIED` 不变。

2026-12-01 Facade 公共输入期限边界补验：在上一隔离候选之上仅参数化 cfg(test) 夹具并新增原预算 Ordinary 期限回归；真实 start 到 WaitingInput、原 worker 沉降后等待同一 std::Instant 预算到期，不替换预算或伪造重启。两个场景分别检查首次 public Submit 精确拒绝，以及 AfterAcceptance 持久接纳后同进程丢回复、原回执只读重放成功而 public Continue 精确拒绝；原 request/graph/receipt、预算身份/非时间用量保持，零 provider/工具派发，许可归零并正常关闭。fmt、runtime robot all-targets 严格 Clippy、lib no-run 与 6 个 exact 逐项实际通过（包含受默认夹具影响的原回归），603 输入执行时零漂移。Ordinary 准入期限到期不等于 Recovery 预留也耗尽；不证明提交期间跨期限、工具次数耗尽、真实进程重启、ACK 清理或原生消费者。观察缓存峰值 8,534,248,910 B、终值 8,293,155,253 B，无维护或额度调整；同源[原始结果与独审](../../.sisyphus/evidence/mainline-20261130-session/waiting-input-facade-expiry-r2/independent-execution-review.md)及[该批27文件提案](../../.sisyphus/evidence/mainline-20261130-session/waiting-input-facade-expiry-r2/proposal.md)绑定 `0b66e5968fad0d9aab8c8175b911bd9dac172cb8c8c3b4aa097d2d85ccf6cd79`。旧结果按原指纹保留、不累加，生产未应用，整体 UNVERIFIED。

2026-12-01 完整 runtime lib 继续复验：在公共期限专项同一候选 `0b66e5968fad0d9aab8c8175b911bd9dac172cb8c8c3b4aa097d2d85ccf6cd79` 上，直接复用其 Cargo 所报、测前后逐字节哈希一致的 Linux robot 测试 ELF，未重编译。完整列表 858 项与实际 858 passed / 0 failed / 0 ignored / 0 filtered 一致；22个已知关键回归均在整库实际执行，不能再加计此前20个exact、两个graph或6个Facade exact。代码/构建输入与前一fresh=false构建相同，604输入仅刷新登记过的TODO后像并增加一个执行helper；执行前后零漂移。唯一命令与Docker均退出0，原8GiB守卫保持，观察峰值 8,293,155,253 B、终值 8,293,155,253 B，无维护或第二target。这是[该候选完整Linux lib证据](../../.sisyphus/evidence/mainline-20261130-session/waiting-input-runtime-full-lib-r1/independent-review.md)，不替代workspace/所有feature/原生消费者、真实进程重启、次数耗尽、ACK全生命周期、干净树、5MiB、设备/HIL或长稳。27生产后像仍未应用，批准指纹不变，最新[精确应用提案](../../.sisyphus/evidence/mainline-20261130-session/waiting-input-runtime-full-lib-r1/proposal.md)补入本次结果和新的报告性前置哈希；整体UNVERIFIED。

2026-12-01 真实进程与次数预算组合复验：新隔离候选 `5a2a2314c423a6047e1e9e9f44b617780f2d52525b35a8bf41150725f7acb29b` 的 fmt、严格 runtime robot all-targets Clippy、lib 编译和八个 exact 均实际通过，各 exact 恰执行一次；产品、选择器及 Docker 均退出0。真实 child 在持久输入回执后、派发前 kill+wait，随后重开及 Submit replay 零派发，一次公共 Continue 恢复原身份和完整原预算，工具一次/provider零，完成、ACK和再次重开原请求去重通过。另一 exact 通过真实预算API预消费计数，证明同进程原control次数耗尽拒绝、正确 FailedBeforeEffect/Failed 和原回执保留；不代表实际执行12个工具或跨进程次数耗尽恢复。R1测试因live/durable时间来源不同失败，证据保留；R2仅精确绑定原持久时间，七项通过后才合并本候选。603输入、6runner执行时零漂移，测前后ELF哈希一致，缓存观察峰 8,503,156,996 B、终 8,294,911,019 B，原8GiB/单target/无维护保持。历史858项全库只属于旧指纹，不能冒充本候选全库通过，也不与本次八项累加。参见[组合执行独审](../../.sisyphus/evidence/mainline-20261130-session/waiting-input-process-budget-r1/independent-execution-review.md)与[最新27文件待批提案](../../.sisyphus/evidence/mainline-20261130-session/waiting-input-process-budget-r1/proposal.md)。生产仍未应用；提交中跨deadline、Recovery耗尽、完整ACK/媒体GC、原生/完整workspace/平台门、干净树、5MiB、设备/HIL/长稳仍开放，整体UNVERIFIED。

2026-12-01 Recovery总期限回归：隔离候选 `f8d21030c20c91dd2a6c33b00181beea412e8346f41dafab85b6bf2ac968ab3b` 的 fmt、严格 runtime robot all-targets Clippy、lib 编译和唯一 expiry exact 均实际通过，Docker退出0；原输入接受后等待同一总期限耗尽，提交只重放原回执，Continue按原期限拒绝，原记录、预算和零派发断言保持。603输入、6runner执行时零漂移，测试产物前后哈希一致，缓存观察峰 8,540,152,944 B、终 8,294,937,095 B，低于8GiB上限。父批次八项结果不累加，生产27文件未应用，整体UNVERIFIED。本项仍不覆盖提交中跨期限、Recovery副作用/重启耗尽、完整ACK/媒体GC、workspace/平台/设备/HIL或发布门。

2026-12-01 Submit提交中总期限回归：隔离候选 `42a19fc2f4f021a4696f9e35578dcdbcdb81ed6fffa10692cf0517d55852088d` 的 fmt、严格 runtime robot all-targets Clippy、lib 编译和唯一新增 exact 均实际通过，Docker退出0；公共Submit先在原Ordinary预算有效时到达AfterAdmission，再等待同一原Recovery总期限耗尽后释放，持久接纳前按原错误拒绝。原request/checkpoint/graph/owner/预算保持，无新输入回执、事件或provider/tool派发，许可归零并正常关闭。603输入、6runner执行时零漂移，测试产物前后哈希一致，缓存观察峰 8,530,932,516 B、终 8,295,254,763 B，原8GiB守卫及无维护保持；采样不证明瞬时峰值。首次启动被宿主编译器守卫拦截且未执行阶段，空闲复查后才实际执行，原拦截证据保留。父1项、再上层8项和历史858项不重跑、不累加。生产27文件未应用，整体UNVERIFIED；Ordinary-only跨界、Recovery副作用/重启耗尽、完整ACK/媒体GC、workspace/平台/设备/HIL或发布门仍开放。

2026-12-01 提交中总期限候选完整 runtime lib 复验：同一隔离候选 `42a19fc2f4f021a4696f9e35578dcdbcdb81ed6fffa10692cf0517d55852088d` 直接复用已构建的 Linux robot ELF，测前后 SHA 一致、未重编译。当前完整列表 861 项与逐名 861 passed / 0 failed / 0 ignored / 0 filtered 完全匹配，唯一父汇总、每名一次ok；25项必需回归包含真实进程强杀/重开、同进程原工具次数预算、原Recovery总期限和AfterAdmission至持久接纳前跨总期限。此前exact均为本完整库的重叠子集，不累加；旧858项仍属于旧指纹。604输入、6runner执行时零漂移，产品/包装器/Docker退出0，原8GiB单target守卫保持，观察峰/终 8,295,254,763/8,295,254,763 B；无缓存维护。详见[同源完整库独审](../../.sisyphus/evidence/mainline-20261130-session/waiting-input-submit-full-lib-r1/independent-review.md)及[27文件未批准提案](../../.sisyphus/evidence/mainline-20261130-session/waiting-input-submit-full-lib-r1/proposal.md)。生产未应用；Ordinary-only跨期限、Recovery副作用/重启耗尽、完整ACK/媒体GC、workspace/全部feature/profile/平台、原生、干净树、5MiB、资源及设备/HIL/长稳继续开放，整体UNVERIFIED。

D12/U7 另新增 `unix::tests::model_profile_mismatch_rejects_before_contacting_upstream`，仅修改 `services/gateway-rust/src/unix.rs` 的测试模块：Full 网关/Restricted 宿主且 `online_allowed=true` 必须在上游连接前返回不可重试的 unavailable，Full/Full 正控制须真实转发一次本地 HTTP POST。它补的是原 diagnostic 早返测试未触达的 profile 比较，不声称当前生产发生 fail-open，也未改变权限或模型路由。源码、锁文件及初始静态检查绑定见[实施记录](../../.sisyphus/evidence/precision-fixes-20261130/d12-model-profile/implementation.json)；原先未执行的 Linux 行为现已包含在上述 gateway 三十二项全目标通过中。续接的整库 `cargo fmt --all -- --check` 和 `git diff --check` 均退出 0，见[初始静态回执](../../.sisyphus/evidence/precision-fixes-20261130/continuation-20261130/static-receipt.json)，不能替代后续新输入复验。

D14 的[只读入口提案](../../.sisyphus/evidence/precision-fixes-20261130/d14-readonly-design/proposal.md)已列出共享装配、查询 SQL 与生命周期锁的精确位置及 11 项状态矩阵。原启动/关闭链会写入，扩展技能和连接后 robot 目录也不能用一张 builtin 表替代；`read_only(true)` 本身不足证明整条入口零写。提案保留活跃 WAL、缺/坏 SHM、损坏、pending recovery、权限与并发宿主的完整验收目标，离线受限首批只能作部分推进。当前为 `PROPOSAL_NOT_APPROVED`，未修改锁/SQLite/VFS/恢复或任何产品行为，也未运行数据库测试；D14 继续开放。

§18 的修复声明现有新归档原件支持不同强度，不能由同一个 verify 字样互相替代。[证据索引](../../.sisyphus/evidence/npu-20261130-optimize/README.md)的 29 项文件大小和 SHA 均与当前归档匹配。`bundle-first-failure.txt` 是首轮 x86_64 verifier 检查 AArch64 包的失败；它不是最终包验证结果。最终包的 [bundle-final-verify.txt](../../.sisyphus/evidence/npu-20261130-optimize/bundle-final-verify.txt) 记录 qemu + sysroot 的包校验 `verify_rc=0`；[board-deploy-verify.txt](../../.sisyphus/evidence/npu-20261130-optimize/board-deploy-verify.txt) 则记录 canonical `/opt/fsq-claw` 安装根 verifier PASS，[board-manifest-check.txt](../../.sisyphus/evidence/npu-20261130-optimize/board-manifest-check.txt) 有 31/31 清单项。后两者是另一次板端安装检查，不是 qemu 包检查；板端独立命令/退出回执及 verifier 二进制与输入仍未完整绑定。

D1 的 [board-probe-neg.txt](../../.sisyphus/evidence/npu-20261130-optimize/board-probe-neg.txt) 记录 v2/v3 样例通过及版本、损坏、负值、超额和缺失反例；矩阵原件也有实根账本探测 PASS。它支持候选 artifact 的 probe 行为，但构建产物、被测源快照及完整预约组成对拍缺少同一份绑定回执，故 D1/U1 保持部分通过、未关闭。D15 的最终包清单不含 glibc 家族，sqlite/libgcc 随包，qemu 启动通过；板端记录另报告已安装二进制哈希及健康链 `binary_alive` 通过。没有逐产物 ABI 下限解析、板端原生 loader 输出和完整构建输入绑定，`host-provided` 名单不构成通用系统库/ABI 保证，D15 仍是部分验证。

后续取回的 [board-health-opt31d.ndjson](../../.sisyphus/evidence/npu-20261130-optimize/board-health-opt31d.ndjson) 与 [board-health-canonical.ndjson](../../.sisyphus/evidence/npu-20261130-optimize/board-health-canonical.ndjson) 各含 7 行有效 JSON 且全部为 `pass`；各自独立的 `.stderr` 文件保存两条 `[embedded]` 横幅。canonical 输出的 `binary_alive.value` 是 `claw 0.1.0`，`agent_socket_observe` 也有成功观测值。原先受污染的 `health-opt31.ndjson` 留作历史，不能覆盖新双流证据。D19 的共享脚本 SHA-256 为 `86f061c0c6655da3d75dc13e066c69b225316128ba38a61a6c9cfdb7ce459b87`，与当前源文件及归档 payload 一致；[board-health-test-36.log](../../.sisyphus/evidence/npu-20261130-optimize/board-health-test-36.log) 记载当时测试脚本 `0c6e53dbbe3a8d7cca67a3baf6903bdd1b3a24f340fe3c03157ce7d985982dd0` 的 36/36 PASS。本地后续仅强化 `test-health-probe.sh` 的 P1/P2/P3，要求恰好一行完整 JSON、必需字段和期望 probe/status，当时测试 SHA 为 `75b225e2ef73d4c1b8c790036c324f24bae57590c72a9c9a6d4a2d88f99e31e6`；bash 语法检查退出 0，整项自测 14 pass/25 fail，严格 JSON 新断言通过，其余失败停在缺少真实 `claw probe` 的 unavailable，该次尚未验证账本/WAL 行为。旧板端 36/36 不能覆盖该次测试后像，见[本地回执](../../.sisyphus/evidence/precision-fixes-20261130/health-probe-selftest/implementation-receipt.json)。`quality_runtime_contracts.ps1` 另有退出 0 的[框架自检](../../.sisyphus/evidence/precision-fixes-20261130/runtime-contracts/receipt.json)，仅使用合成日志，产品测试数为 0。这些原件支持不同范围的进度，不是 required 门或 VERIFIED。D18 的现场 observe PASS 和脚本中 `/run/robotd-agent.sock` 默认值相符；raw 未记录实际调用参数/环境，不能排除覆盖参数，因此默认配置验收仍属部分绑定。

D16 的证据已按执行种类拆分，不把首轮 x86 失败当作包缺陷，也不把 qemu PASS 当作安装根 PASS；qemu 包 PASS 和 canonical 安装根 PASS 均有各自原件，但安装根命令/退出回执、checker 身份和输入清单绑定仍待收齐。D17 在报告中为观察项；既有[板端 HTTP 说明 §4.6](../../deploy/radxa-zero3w/specs/http-api.md)约定该类终态取消为 502，不能预设 409 是修复目标。全量 workspace 门禁、robotd 源码重建、长稳、HIL、回滚、真实 LLM/相机/运动仍未完成，整体验收保持 `UNVERIFIED`。

板端问题按共享根因分流如下。软件修复先在隔离夹具验证，再由部署所有者以同源新产物复验；现场配置规避不等于共享缺陷关闭。

| 板端报告项 | 归属与当前裁决 | 既有 TODO 承接及关闭条件 |
| --- | --- | --- |
| D1 | 主线 probe/runtime 账本版本兼容；候选及 §18 的板端 PASS 原件已见，完整验收待补 | 归“媒体、备份、迁移与事件记忆”的版本/读取者矩阵。核对 v2/v3 全部预约组成、边界、损坏和未知版本，和真实 runtime 总量对拍；将已有 U1 矩阵与准确构建输入、产物及正式日志绑定。不提高阈值、不重写现场账本。 |
| D2 | 主线有效配置的可观测性；embedded 钳制本身有既有契约 | 归“预算与诊断”的实际 window/output/headroom。显示配置值、有效值及原因，保留 4096/2048 等原安全上限与活跃 lease。 |
| D3 | 主线在线/离线能力契约补测 | 归“预算与诊断”。在线无净输入预算应拒绝模型执行；离线 health/固定技能零 provider 的诊断能力分别验证，不能仅凭可启动判定预算失守。 |
| D4 | 主线配置加载、patch 和 CLI 校验的一致性 | 归“预算与诊断”及“调试接口与诊断契约”。先确定未知键兼容政策及参数合法范围，再用同一反例覆盖各入口；配置存储或安全语义变更须形成具体提案。 |
| D5 | 主线首次 `config set` 与 profile-aware 读取默认值不一致 | 归“调试接口与诊断契约”及升级预检。空 HOME、已有 global/local overlay 分别验证，设置无关键不能把整套 PC 默认写入 embedded 配置；模型、权限和活跃快照保持原治理约束。 |
| D6 | 监控/部署接口假设；当前没有 `/healthz` 路由 | 归 U7 的正式 HTTP 契约核对。先使用既有鉴权端点定义探测；若确需新 readiness 接口，另行定义状态和鉴权后实施，不以现有 404 直接判业务路由损坏。 |
| D7 | 测试输入需先修正；`microduck_health` 是工具名，已提供的技能名是 `microduck-health` | 归“等待输入、技能与观测判据”的 preview 复验及 U7。使用实际注册技能和合法参数验证 200、零执行及未知技能拒绝；原错误请求不能证明合法预览失败，也不能证明合法路径已通过。 |
| D8 | 主线路径/probe 契约与板端配置共同负责 | 归版本/读取者矩阵及 CLI/probe 契约。覆盖默认分裂布局、绝对同根、`CLAW_MEMORY_DB`/`CLAW_GRAPH_DB` 覆盖和非默认 cwd。canonical 保留其显式绝对配置；不自动搬库或改写默认目录。 |
| D9、D10、D13 | 报告分别记载部署处理、退出码记录修正及板卡恢复 | 保留原归档结论；不重建开放修复项，也不据此关闭新产物部署、回滚、可用性或完整 CLI 矩阵。 |
| D11 | 环境与计量范围说明 | 归“预算与诊断”的 schema/wire 身份。记录 profile、工具集合、run 和快照，跨环境数值不同本身不建立缺陷；算术或实际预算违规另给同输入反例。 |
| D12 | 主线在线执行契约补测，不能从只读投影 200 推断允许错误 profile 调用模型 | 归 U7 的宿主/网关联调。现有模型转发要求 profile 一致且 `online_allowed`；补错配在线请求在上游模型 I/O 前拒绝的回归，允许的只读诊断/固定技能按其独立契约验证。 |
| D14 | 主线 CLI 只读入口共用完整 runtime 装配而产生目录/存储副作用 | 归“调试接口与诊断契约”及 U11。隔离 HOME/cwd、空库和已有库验证 tool list/info、memory list/search 前后文件不变，复用共享目录/只读入口。当前这些命令没有通用 `--data-dir`，不能把报告中的该旗标当现成解决方案。 |
| D15 | 共享 deploy-core 打包问题；最终包原件显示不带 glibc，兼容性仍部分绑定 | 归“测试框架、资源、清理与集成”的私有库/loader/manifest 验收。分别保留首轮 x86 verifier 失败、最终 qemu 包 `verify_rc=0` 和板端启动/安装证据；冻结系统库与随包库契约，补源到产物绑定、架构/RUNPATH/缺私有库反例和板端原生 loader/ABI 证据。名单中的系统库不能假定所有目标均存在。 |
| D16 | 最终 bundle 的 qemu verify PASS；canonical 安装根另有 PASS 输出，两种输入/执行不得合并 | 与 D15 共用部署验收项。保留 x86 首轮失败为旧 checker/架构输入记录；最终 qemu 包原件为 `verify_rc=0`，canonical 安装根输出及 31/31 manifest 也支持 PASS。仍需将安装根命令、退出码、checker 二进制与完整安装清单绑定；不能为转绿跳过清单或缺库拒绝。静态 PASS 不证明宿主实际库、架构及 ABI。 |
| D17 | §18 的终态 cancel 502 观察；与现有板端 HTTP 说明一致，暂不判代码缺陷 | 归 U7 的 HTTP/核心错误契约补测，核对公共 OpenAPI、宿主和调用者的一致性，覆盖已取消幂等、其他终态拒绝和恢复中状态。不预设改为 409；确需改语义时先形成明确契约，保留真实 transport/unavailable 错误。 |
| D18 | canonical health 原件中 `agent_socket_observe` PASS，脚本默认值与板端记录相符；实际命令环境未绑定 | 归部署健康探测配置。`board-health-canonical.ndjson` 支持现场 observe 成功，脚本默认 `/run/robotd-agent.sock` 与服务配置记录相符；原件未保存实际参数/环境 receipt，不能确认未被 `CLAW_AGENT_SOCKET` 或 `--agent-socket` 覆盖。只读控制连接、运动连接和 daemon 身份仍需区分，不擅自改全局默认或开动作权限。 |
| D19 | 新取回 canonical raw 支持 7 行 stdout NDJSON、stderr 横幅分流及版本值正确；测试/输入绑定仍有限 | 归共享探测脚本/协议回归。保留 `board-health-opt31d` 与 canonical 的 stdout/stderr 两套原件、脚本 SHA `86f061c0c6655da3d75dc13e066c69b225316128ba38a61a6c9cfdb7ce459b87` 和 `board-health-test-36.log` 的 36/36；此前受污染 `health-opt31.ndjson` 作为历史失败保留。确认当前输入的精确命令、源/二进制与测试 SHA/退出回执后再关闭，不等同完整 required 门或 VERIFIED。 |

U1–U16 是既有清单的测试缺口映射，以下不另设完成勾选。优先级沿用来源报告；P0 先完成软件契约和隔离回归，再预约对应板端窗口。命令示例和报告建议不自动授权部署、回滚、reboot、真实动作、填盘、改凭据或调用付费 provider。

| 未测项 | 主要责任与可先行工作 | 既有 TODO 承接及验收边界 |
| --- | --- | --- |
| U1（P0）账本 probe 复测 | §18 的新矩阵已有 PASS；主线与部署共同补齐可复核验收 | 版本/读取者矩阵；绑定已有矩阵的新产物 SHA、实际数据根和 probe 退出码，补 v3 总量/拒绝反例及正式留证。原旧二进制失败保留，不将这次单点通过扩展为全部账本兼容通过。 |
| U2（P0）当前包 10 分钟满负载 | 主线核对采样/判定，板端独占运行 | 当前 release 资源与 T13；绑定产物、模型/相机/robotd 配置、实际负载、RSS/PSS、温度、错误和控制反馈。11-23/11-26 历史结果不能关闭 canonical 缺口。 |
| U3（P0）回滚演练 | 主线先验隔离包切换、版本/备份兼容，真实回滚归部署所有者 | 备份/restore/迁移及部署升级。先核对恢复源、未决效果与前后像，现场切换独立授权；禁止将旧 tar 覆盖生产根作为未审默认步骤。 |
| U4（P0）连续重启与许可耗尽 | 主线测许可计数/拒绝/重放，板端测 systemd/冷启动 | 配置与生命周期、升级预检；真实 ≥3 次 reboot 及耗尽另留身份和记录，以实际配置限额为准，不照抄固定第 5 次结论或提高额度求通过。 |
| U5（P0）真实 motion/停止/急停 | 硬件/HIL 所有者负责；主线先完成两连接、owner、取消和恢复契约 | 等待输入/停止/FakeIo 条目；校准、物理安全条件与现场操作者具备后再另行执行，ACK 或软件停止不证明物理安全状态。 |
| U6（P0）当前相机/ONNX/NPU | 主线验媒体、背压和错误生命周期；板端验当前驱动/模型/相机 | context/持久视觉、完整媒体链与 T13；记录设备和模型哈希、帧来源/时效、识别结果及资源，不复用旧 fixture 结果代替当前设备证据。 |
| U7（P0）HTTP 合法路径 | 主线隔离宿主/网关可先验，部署所有者补 canonical 联调 | preview 与 GUI 统一状态适配；覆盖 events、confirm 原 run、cancel、ACK/重放、合法 preview 和错配在线模型请求拒绝。D6/D7/D12 按上表校正测试假设，不先增加端点或放宽权限。 |
| U8（P1）8h/24h 长稳 | 主线先测有界增长，板端按冻结输入长跑 | T13 与资源后验；采内存、WAL、负载/温度及首错，短测和零 OOM 不能代替长稳。 |
| U9（P1）磁盘/只读/损坏恢复 | 主线先用隔离文件系统/数据库故障；现场破坏性演练另授权 | 联合配额、备份、恢复矩阵；保留损坏原件、恢复源和未决动作，验证拒绝与只读可读性，不删除 `recovery_required` 来通过。 |
| U10（P1）配置全键行为 | 主线负责 profile/加载/patch/CLI 合法及非法矩阵，板端补适用差异 | 预算/诊断和配置升级预检，覆盖 D2–D5；字段存在及读取点统计不代表行为已经验证。 |
| U11（P1）CLI 全子命令 | 主线先在隔离 HOME/cwd/数据根验退出码及副作用；板端补原生 | 调试接口/诊断和 D14；list/search 与 store/clear/migrate 等写操作分别约束，不以管道尾部退出码或帮助输出冒充实际执行。 |
| U12（P1）网络故障/真实 provider | 主线用本地受控服务验断流、重连和错误；真实 provider 归联网集成 | context/传输及取消/恢复；凭据、费用和外部调用需具体授权，不归为必须有硬件才可做；未知远端效果保持不确定。 |
| U13（P1）多客户端与 GUI/TUI E2E | 主线测身份/事件/ACK，受支持桌面验原生 GUI/TUI，板端补宿主/网关 | 测试框架/集成；复用已有任务看板并发反例，补真实 IPC 和客户端交叉，不将 356 项组件测试或浏览器 fixture 标为原生 E2E。 |
| U14（P2）多板/OTA/TLS/看门狗 | 后续部署/运维范围；共享协议反例可回主线 | 挂现有部署升级/生命周期；单板当前闭环不因此自动扩展为机群、证书或固件工程，具体需求与变更范围确定后实施。 |
| U15（P2）robotd 源码重建 | 构建机核对钉值源码、补丁、产物与协议；新包上板另验 | FakeIo/API47 和构建/发布条目；现有二进制或 manifest 不代表可复现重建，重建也不证明真实动作。 |
| U16（P2）专项安全审计 | 主线隔离反例优先，现场补用户/服务权限；安全边界变更另提案 | 原安全/审计与完整门；验证 token、权限拒绝和审计写失败的失败路径。来源 P2 排期不降低已有安全发布条件。 |

实际推进顺序：先收齐 D1、D15/D16 的同源回归及现有 U1 矩阵归档，依据新 stdout/stderr 原件补齐 D19 的精确命令与输入绑定、D18 的默认环境回执，以及安装根 verifier 的输入和退出回执；同时补 U7/U10/U11 的软件契约，将 D17 纳入 HTTP 既有契约补测，再按 U2/U3/U4 的现场条件执行。U5/U6 的硬件窗口、U12 的真实 provider、U13 的原生桌面及 U14 后续范围各自保留责任与前置条件。完整 required 门、当前 5 MiB/容量限制、干净树与同 HEAD 证据仍由原清单管理，整体保持 `UNVERIFIED`。

2026-12-02 robotd 续建与 loader 后验：先前权限阻塞之后，r4 已真实执行；Cargo release 成功，临时 wrapper 因错误地将 Windows CRLF 归档锁哈希固定用于 Linux LF 输入而退出1，外层退出2，原失败收据保持。固定 Linux 环境只读核验持久 robotd 为10,029,456 B、AArch64、字面 RUNPATH `$ORIGIN/../lib/claw`、最高 GLIBC2.30，SHA 与原成功构建日志一致；原 build.json 未挂出而丢失，只登记为恢复检查，不伪造原元数据。新 robotd 搭配已有 gateway、历史 claw/SQLite 的混合包中，严格打包、复验与 QEMU 均通过，实际加载包内 libgcc；仅等长修改 robotd 副本 RUNPATH 后，打包与复验均退出1，QEMU仍可借 SDK 库回退启动。全 manifest、原失败链及独审见[本轮交付](../../.sisyphus/evidence/mainline-20261130-session/delivery-r5/delivery.md)。该结果不关闭完整同源包、原生 ABI/loader、正式体积或 HIL。

2026-12-02 板端 D8 的直接 CLI 路径修复：未显式指定数据根时，`claw probe` 复用现有只读分层配置加载器，分别解析记忆数据库和图库/ledger 根；显式 CLI 根、环境根与逐库覆盖优先级保持。两种日志 feature 分支均将诊断写入 stderr，保留有效配置前像回退警告并保护 NDJSON stdout。历史钉值 ARM ELF 的默认分裂布局反例在 QEMU 下复现；当前冻结源码离线编译退出0，新增五项 Linux exact 回归各1 passed、零失败/忽略，覆盖分层配置、相对路径、显式覆盖、缺文件、坏配置及有效前像，查询前后夹具目录与原字节保持。全库 fmt、默认 CLI 与 linux-embedded CLI 严格 Clippy 均退出0；两种行为/平台证据不互换，Windows、板端重验与完整 required 门仍开放。

本轮 probe 构建另立一次256 MiB临时局部额度，正式8 GiB与CI/required门未改。五项行为回归通过后，首次后验仍因缓存超额78,905,824 B失败，该收据不改判。经独审另立单叶生成缓存维护，精确退休本轮 Cargo 输出登记的102,320,272 B Rust静态归档；其余70,492文件元数据摘要及17项保护内容保持，不重放先前148 MB批准、不删除运行数据。后续静态检查在正式门限内通过，最终联合缓存8,589,148,244 B，仅余786,348 B；不继续追加编译。源码/锁输入可重建功能性产物，不承诺位级相同；本轮临时CLI可执行缓存已退休，重跑黑盒测试前须重新生成匹配产品。原暂存删除、deploy/与双锁保持，整体继续UNVERIFIED。

2026-12-02 D8 健康探测调用链后验：通用 health-probe.sh 原无条件传 memory 根，使新版 claw probe 跳过分层配置；调用者导出的空 CLAW_DATA_ROOT 还会被改成非空默认值。现将日志/磁盘的 shell 默认根保留为独立内部值，仅转发显式 CLI 数据根，原环境值与逐库覆盖保持。先对原生产脚本实际跑出20个路径转发失败，原39项均通过；修正后相同完整脚本71项断言全过（原39项与新增32项，不累加为独立产品测试数），另8个日志/磁盘默认路径场景通过并核对夹具原字节。两个脚本各自 bash -n 与原 required 的 ShellCheck warning 级别均退出0；首轮临时驱动PATH失败及红轮既有info/style诊断保留，未改变门禁。新增fake claw矩阵仅证明argv/env；原数值用例复用已钉值历史ARM产物，不冒充当前Rust默认配置端到端或板端验收。全程无Cargo、缓存删除或临时增额，共享缓存只读且前后均8,589,148,244 B，余786,348 B。三文件及原TODO限定本地提交、独审和逐轮日志见[本轮交付](../../.sisyphus/evidence/mainline-20261130-session/health-probe-paths-r6/delivery.md)。完整门、同源包、原生平台、GUI/IPC、保护候选及其他原TODO保持开放，整体UNVERIFIED。

2026-12-02 D19 单行输出后验：通用健康脚本原只检查子探针stdout非空，子退出0/1/2时都会透传捕获的多行结果。先以JSON/人读六场景实际取得新增24断言8过16败，原71断言保持；共享检查最小补充内部LF拒绝后，同一完整脚本95断言全过（含原71，不与上一批重复累计），额外8个日志/磁盘默认场景仍通过。多行结果只输出固定单行Unavailable并退出2，原stderr与空输出原文保持，不新增生产JSON解析依赖。命令替换会剥去尾随LF，本批不声称校验原始stdout物理行数或任意JSON合法性。红轮粗扫描把失败回显中的三条fake PASS行当标签，原false标志与失败收据保留，另立逐条71标签读回并经独审确认；未重跑或改写原件。两脚本语法、原required warning级ShellCheck及green外层均0，缓存只读前后8,589,148,244 B，零Cargo/退休/增额。精确三文件本地提交与原始证据见[本轮交付](../../.sisyphus/evidence/mainline-20261130-session/health-probe-output-r7/delivery.md)。该软件协议回归不代替当前Rust配置端到端、板端D19来源绑定或完整required门，整体继续UNVERIFIED。

### 依赖、当前候选与统一执行清单

此处是当前唯一推进清单；[设计第11节](2026-11-22-microduck-integrated-design.md#11-剩余实施批次与严谨-todo)给出每项接口、故障与退出条件，[第12节](2026-11-22-microduck-integrated-design.md#12-部署后的升级回退与迭代)给出升级/回退。后续日期条目保留历史，未勾选不等于当前源码全部缺失。状态分为已实现待验、候选待批、待实现、证据缺口、外部验收及明确暂缓；不增加第二张完成表。

两项原提案保留原范围与历史证据：启动预算/实际准入十文件 fingerprint `66f40ea3479b08308bcb4280c4c5f3df2be24914e8e7cab1332b32c766b43a74`；输出完成七文件 fingerprint `482bba9269f84dedaed4bdaa6c739b9eed0439a34fd78aca30e94ff5cd93944d`。已在运动修复后像上三方合并应用为12文件，保留 owner 绑定和新增预算投影，合并后的原恢复/续期必需用例保持；未复制旧文件覆盖。原35项预算/准入及输出/桥/消费者验证保留，各目标重叠不累加；真实长回答仍未验收。提案分别见 [启动预算](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/runtime-readiness-proposal-20261126.md)、[输出完成](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/provider-completion-proposal-20261126.md)，不重复询问或重制候选。

2026-11-26新增证据还包括 [30次无ACK](../../.sisyphus/evidence/npu-20261123/full-load-20261126b/probe-sustained-512.json)、[30次有ACK](../../.sisyphus/evidence/npu-20261123/full-load-20261126b/probe-sustained-512-ack.json)及 [重启空窗分析](../../.sisyphus/evidence/npu-20261123/full-load-20261126b/ANALYSIS.md)第6节。无ACK20次受理/10次429、有ACK30次受理，是阶段相关性证据；未采集正文、worker和许可，不能判定“完成态必持槽”或“512足够长回答”。当前 `register_current_process` 可消费有效permit_pending；是否重复申请或socket残留须在原脚本与对应产物上验证，不先扩重启额度。

| 顺序 | 本批须形成的完整结果 | 继续条件 |
| --- | --- | --- |
| 预算与诊断 | 启动与截断处理已实施；动态context、按run工具schema及真实长回答继续验收 | 复用已合并的固定成本估算和原生命周期，不新建估算器或自动续写 |
| 预约、取消与恢复生命周期 | 足够容量下正常并发、真饱和准确拒绝、沉降后恢复 | 原r42/94/96、D15、ACK及普通模型队列分别留证 |
| context、传输与持久视觉 | 有来源观测进入原图、模型/规则、结果与恢复；超限可处理 | 上游端点和provider协议先核对，必需视觉不静默降级 |
| 等待输入、技能与观测判据 | 原位置续跑、有限判据、停止/续期/接管闭环 | 先证明停止与owner仲裁，再启用renew |
| 媒体、备份、迁移与事件记忆 | 已提交媒体可读、恢复源同代、历史可有界管理 | 用户2026-11-29明确恢复GC推进，执行/验证成对核对完整边界；真实数据切换另批授权 |
| 测试框架、资源、清理与集成 | GUI/治理、资源、发布、升级、全门和源码归属收齐 | 先核对所有者及验证，再精确暂存和本地分批commit；保留其他所有者原暂存内容 |

### 预算与诊断

- [x] 启动预算与输出完成两项候选已在运动后像上按三方合并应用、核对12文件后像并通过两平台后验；提交 `48fa75867c23b2202ce046f9840f8a784cb47fad`。原 Linux 自检因漏带三份依赖失败，补齐后的同命令通过，299个产品输入保持，原失败不覆盖。
- [x] 在原 `Agent::build_request` 保留动态context分项，进入原run/checkpoint诊断；读取不再组装prompt、不刷新预算，成功/拒绝都能重算。提交 `39f957a` 的原两平台回归覆盖拒绝持久化、重启读取、旧记录缺值及元数据算术校验；不将估算称为模型实际 token 消耗。
- [ ] 按run裁剪原 `AgentToolProfile` 的provider catalog，冻结原允许集合/技能依赖；执行仍检查原权限，禁用工具经技能/人工入口也拒绝。
- [x] 确定性 `microduck health` 使用当前 lease 目录的子集，提示数量、schema 预算与实际请求共用该投影；原 4096 window/2048 output 的宿主用例通过，无须降低输出。缺失/禁用工具不能被投影重新授予，普通模型任务的健康工具结果仍送入真实模型 socket，用户和工具图片不走文字捷径。通用模型任务的技能依赖裁剪仍待实施；静态启动诊断继续报告完整绑定目录。
- [ ] 验实际window/output/headroom及钳制来源、schema与完整wire；4096/2048无余量、8192配置仍钳制、零边界和离线零provider分别验。
- [ ] 在已通过的截断文字/流/工具参数、Failed重启零重放及Ollama完成语义回归之外，验证真实>512需求、慢生成、传输流中断和长回答质量；不能把明确拒绝截断等同于512足够。
- [ ] 复验长线程目标保留、裁剪/压缩收益和真实history；`messages=1`、仿真usage或30次短health均不能关闭长回答能力。

### 预约、取消与恢复生命周期

- [x] `verify_existing_memory_layout` 的所有查询结果均先等待原 SQLite 连接关闭再返回，避免当前宿主自己的共享锁阻挡配对恢复。`startup_read_probes_close_before_lifecycle_upgrade` 已纳入原必需契约及框架自检，验证损坏记忆、正常图库历史、真实独占锁获取与原件不变；两平台红测和后验均保留。图库历史成功路径原已有正确关闭，本轮没有重写它；维护许可、额度、格式、线程、重试与实际数据保持。
- [ ] 原native TMPDIR、六席/四持有者/八轮、一秒准备与停止断言下定位r42；采样准入、claim、WAL授权、graph/Prepared、工具进入、终态和ACK的持有者/时延。保留第94/96及100请求旧失败。
- [ ] 原足够空间active=8夹具证明八请求真实重叠，核对ordinary/tail/allocation/WAL峰值；ACK/沉降后回基线，64条真饱和准确拒绝，不扩大额度。
- [x] 原facade夹具在普通和只读诊断准入各执行30个不ACK请求；真实工作和许可沉降、正文/尾记录保护、ACK退休、原身份回放及后续请求通过。仅关闭此软件回归，原输入和日志见本轮验证。
- [ ] 复验板端同线程有/无ACK各30请求，补齐diagnostic槽、event/agent worker、retention caller、AckPending与真实HTTP/model socket归属；正文、ACK返回及关闭后账本一起留证，原20受理/10拒绝仍保留。
- [x] 按[容量提案](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/main-growth-proposal-20261126.md)及本批“仅批准容量修复”精确应用共享WAL对账；[应用凭据](../../.tmp/closure-20261123/no-ack-validation-20261126/main-growth-application-20261126.json)核对两个函数的冻结后像。[Windows后验](../../.tmp/closure-20261123/no-ack-validation-20261126/windows-post-approval-summary.json)实际执行原六项集成、64项存储/检查点单元，严格robot Clippy及范围内格式检查均退出0。零WAL恢复合法容量、真实在途预约及越界拒绝保持；不清空账本、不提高额度。Linux原63项单元、六项集成和八轮急停按相同构建输入复用，新增容量用例不重复计数；原质量框架的必需用例登记仍待前置候选合并后收口。此前容量批仅批准容量修复，报告归档本次按最新直接推进授权完成，原件、ZIP和索引保持。
- [x] 真实Unix model socket核对1 active/1 waiting、第三拒绝、FIFO、等待取消/丢弃/过期、断供及原ID重放；取得active前无durable claim。已修复丢弃等待future后槽位滞留，原claim交接和失败收尾回归保持；断供仍隔离未知远端工作，不宣称自动恢复。
- [ ] 在原dependency记录上接通可信provider终止对账与恢复：核对原owner、resource、call_id和远端session/终止证据；只在可证明工作结束后释放，EOF、健康成功或期限到达均不能单独清除Uncertain。取消、重启、迟到结果、旧ID零重发和恢复后的新请求一并验证，不增加第二份任务表。
- [ ] 完整Host模型路径验证同PID/UID、nonce、共同memory/pids cgroup、robotd隔离、swap和预留；直接facade软件回归不能替代OS/profile。
- [ ] 冻结有来源、有上下界的Retry-After；仅顶层retryable的429可提示，错误/未知动作不自动重发。原1秒与1.9–4.2秒耗时分别保留。
- [ ] 原取消、迟到结果、关闭补偿、ACK并发和重开联合通过；恢复资源需实际沉降和连续健康60秒，旧ID零执行、新请求非空持久成功。

### context、传输与持久视觉

- [ ] 冻结4096窗口下默认结构化感知事实及关键帧路径；有限规则有成功/失败/unknown，不声称任意视觉理解，不新增常驻模型。
- [ ] 必需原图到视觉provider先核验尺寸/detail/真实协议成本；5120token估算与4096窗口不相容时明确不可用。估算/窗口调整须有候选资源与真实wire证据，不以缩字节自动推导预算可用。
- [ ] 接通宿主核实的观测来源和capability，关联owner/run/action、设备session/sequence/同域采集时效；上传旧图和插件自报字段不成为设备事实。
- [ ] 原320/640及受控帧分别进入原相机五场景；两帧聚合同时验传输和context，结果区分接受、写入、后观测、判据与物理unknown。
- [ ] 原图/ToolOutput/MediaRef/checkpoint/provider/ACK/重启关联；缺失/损坏/过期/错owner/旧session失败，重放零重拍/动作，新合法请求验证恢复。
- [ ] HTTP/宿主包装/checkpoint/MCP/桥真实JSON/Base64边界及多图/Unicode/chunked通过；413草稿可编辑，context失败可读，修改输入使用新ID。
- [x] GUI输入暂存使用真实UTF-8 JSON字节，图片读取前拒绝超限；原native错误保留核心类型与本次准入结果，明确拒绝保留可编辑草稿，不确定回复保留原身份，后一次拒绝不能覆盖前一次不确定性。原健康claim/丢弃/超时/取消和HTTP 413零宿主I/O回归已执行；新必需用例并入原框架，修正Cargo目标名匹配并保留解析失败。GUI五项检查与受控桌面/375px/浅色/键盘通过，native错误契约实际非零执行。证据见[本批输入核对](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/gui-input-closure-20261127.json)；此项不关闭checkpoint/MCP/桥或已接纳后的异步失败恢复。
- [x] GUI 上下文面板消费真实 snake_case 响应，在 IPC 边界转换；合并四个实际相同的压缩按钮为 `budget-fit`，明确显示 Session estimate。压缩绑定原 thread 和 projection generation，晚到响应不污染新线程、不能释放新线程 busy。七文件已提交 `f34391b`；真实线协议和四类线程切换反例先红后绿，GUI 全量 290 项及 typecheck/lint/build、审计、375/768/1024/1440px 渲染检查通过。前端渲染夹具不代表原生后端，详见[本批 GUI 证据](../../.sisyphus/evidence/runtime-context-20261128/gui/full-validation.md)。
- [x] [十五文件联合候选](../../.sisyphus/evidence/runtime-context-20261128/proposal.md)已按本批指纹批准并精确应用、提交 `b379e1b`，十五后像匹配：统一净输入装配、自动/手动压缩及 Session no-op；从来源区分永久/瞬态 Provider 错误，包装器转发原 context/取消/期限；17 项 required 登记保持原批次数。隔离 runtime 29 项、API 13 项、providers 完整 192 项、严格 Clippy、全库消费者及 Windows 后验通过。本项勾选仅指实现与定点后验；Linux 原合批11项并发、13项技能通过，但动作恢复6过/1败/2原有忽略，缓存超51,953,502 B，原框架 NotRun，记录不变。诊断加强后的同一恢复目标本次7过/2原有忽略、后续原框架自检通过，不证明旧调度失败的唯一根因已经修复。缺 dist、旧 mtime 无效执行、首次 Clippy 和验证快照漏文件等失败分别保留。
- [x] GUI 已接入 `session_context_preview`，分别展示完整成本和净输入额度、受保护消息与拒绝原因；一次新 lease 的前瞻 Session 估算不标为 active run。旧响应兼容、线程切换、no-op 与同线程压缩/预览乱序回归已执行；新增乱序反例修复前4失败/1通过、修复后5通过，当前前端全量312项及 typecheck/lint/build 通过。Tauri 三项预算投影单测、GUI all-targets 严格 Clippy、全库 fmt 和原框架自检均退出0。原375/1440px渲染证据仅复用于未变化的组件，不代表本次运行过原生WebView或真实模型。原子组、最新 User、pinned、8引用窗口与完整召回预算继续由同一核心装配验证，不在GUI重写算法。
- [ ] 保留原Linux失败输入与二进制，继续在原调度条件下定位首次shutdown前的停止accept异常。此前已通过的诊断路径改变了重放起点，不能替代等价复现；本批新增同一fixture的BeforeHolderDrain分支恢复原await顺序，与稳定AfterHolderDrain分支分别验证，当前尚待产品执行。验证日志必须区分首次动作、进程内重放、重开重放及真实帧，不按交错日志相邻行归属单用例时延。原8GiB缓存此前精确退休96个可重建产物、957,612,330 B；当轮后验8,523,035,078 B、余66,899,514 B，仅证明该阶段低于原门，不关闭完整门工作集与独立.tmp容量问题。

### 等待输入、技能与观测判据

- [ ] 原r24中断语义保持；仅受信技能声明的有限字段进入WaitingInput，参数非法仍在I/O前拒绝，确认不是补充输入。
- [ ] 同批补 API 的WaitingInput、私有HostOperation、graph输入提交和全部消费者，共用原facade；旧ExternalInput仍为恢复隔离。submission_id/sequence/snapshot/values绑定服务端原owner与位置，同内容原回执零执行、异内容冲突，迟到新输入/取消/过期拒绝；完整包装≤262144 B。
- [ ] 输入提交与原child推进持久顺序、强杀/重启、原预算/计划保持；输入不批准动作、不延长35秒，明确新根请求才有新预算。
- [ ] 已有preview/structured/concise/固定技能复验，零预览I/O、模板更新不改活跃任务、未知前序值不编造；四项已有判据不冒充物理到达。
- [ ] 真实Tool/Kernel两连接测试move持有时stop/acquire、原持有者停止、未决ACK、取消、连接关闭、过期与人工归还；原move/stop分连接缺口已修复；停止许可不等于daemon接受，不借用别人的lease。复用私有宿主已验证的principal/peer UID绑定，与原facade control和完整GraphOwner核对；ToolExecutionContext、CommandRequest及GraphOwner目前都不直接提供principal，不能从trace、线程字符串或相同指纹推断。原持有者的连接只能按受信绑定、原快照及新停止动作的独立许可派发。连接生命周期继续由执行future拥有，取消、迟到收尾和新租约不得互相覆盖。
- [x] 原连接停止、受信 owner 与客户端/daemon `agent.renew` 的11文件整批修复已应用、完成原生后验并本地提交；[冻结契约](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/motion-owner-contract-20261126.json)已绑定隔离验证与精确前后像，已按最新直接推进授权实施。新绝对期限≤daemon接收时刻+1000ms，不累加旧期限、不复活过期lease或重置sequence，保持250ms意图与任务预算，续期丢ACK失效且零动作重发。Windows SDK、scope/工具/robot回归、严格Clippy、全库消费者、原框架和格式通过；Linux原输入核对与后续7项动作恢复交叉通过，50Hz保持独立验收。
- [ ] FakeIo/API47固定种子复验busy、切换skip、旧观测和迟到结果；命令尝试/接受Hz与robotd tick分别测，50Hz/HIL及物理急停另验。

### 媒体、备份、迁移与事件记忆

- [ ] 原media同步/发布、graph引用/action事务各边界真实强杀；握手来自同一data_root，两次重开核对hash、身份、预约、锁与零重拍/执行。
- [ ] 原备份媒体/DB/manifest发布、restore隔离/两DB激活、迁移提交/切换分别强杀；旧有效pair及一次preimage保留，不换空库或无限备份。
- [ ] graph/checkpoint/ledger实际版本、读取者、旧文字/图片/技能/未知scope矩阵核对；新输入不兼容时明确拒绝。真实数据切换继续独立授权。
- [ ] GC整批设计覆盖稳定对象keyset游标、回绕/重开、512项孤儿扫描进度、pending_delete与重新核对保护。数据库每轮最多32个候选，孤儿扫描另最多删除32个文件，不能写成全轮总共32项；512是应用层检查条目数，不是操作系统预读硬上限。用户2026-11-29明确撤销暂停，执行者已取得两个真实行为红测，独立验证者确认；当前验证分页修复、配额回收后实际再写入、扫描期间新增保护及文件消失。图Collected资格须保留到媒体退休，请求自身事件/输入引用先按原ACK摘要有界收敛，避免循环保护；历史已缺失graph的对象仍保守保留。旧候选只保留历史归属，不盲套旧前像；不扩大每轮工作量或删除保护。
- [ ] 联合配额90%/75%、保护满额、恢复预约不足、SQLite未缩页、备份复制保护和原retention实测；目标不可达准确拒绝新增，已提交结果可读。
- [ ] 文件回收按MediaStore、session/checkpoint、backup、FileTool/config、诊断/审计各责任核对；没有owner/receipt的相邻前像和未知文件不做全库自动删除。
- [ ] 已提交事件有来源摘要、event/run/action去重、时间/设备过滤、冲突/过期/中文夹具与待审隔离；ACK/恢复不重复抽取或增模型调用，复用FTS5/MemoryRouter。

### 图写入阻塞、急停与完整门收口（2026-11-28）

本段收敛原一秒准备/停止、r42/D15 与相关完整门待办；详细文件责任、故障矩阵和退出条件见[集成设计](2026-11-22-microduck-integrated-design.md#图写入阻塞急停与完整门收口2026-11-28)。不新增并行清单或测试执行器。

前次后验绑定 `a7d3531`：复用输入及日志哈希匹配的原 932 项 runtime 与 3 项真实 SQLite worker 故障证据，另补 runtime_services 26 passed、2 个跨进程 helper ignored；不将不同归属累加为覆盖总数。Linux 原两份框架自检、全工作区消费者与 Windows 全工作区消费者均退出 0。原八轮急停完成一次预热和三次实测，实测普通准备 442–510 ms，停止 p50 的三次中位为 301.539 ms，许可泄漏/停止饥饿均为零。该历史输入的发布及缓存读数不代替当前候选，结果继续保留于[原统一证据](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/release-gate-targeted-20261127.json)。

2026-11-28 前次后验绑定 `a197a12` 和冻结 checkpoint 测试差异：Windows 原八项故障/图写回归及严格 Clippy通过；Linux 18 项精确回归、30 项原存储/恢复集成、runtime_services 26 passed/2 helper ignored、严格 Clippy和全库消费者检查通过。原八轮急停一次预热和三次实测均通过，普通准备 445–610 ms，实测停止 p50 的三次中位为 307.935 ms，零饥饿和许可泄漏；三次实测均零 Rust 重编。只在后续两份框架变化时补原三项锁回归和两平台自检，未重复大批次。末次 Linux 联合缓存 8,079,108,002 B、Windows 8,178,352,079 B；原完整门的 39 Pass/2 Fail/39 NotRun、当前包/RSS、仓库容量及源码归属保持开放，有限急停样本不关闭历史间歇失败。

本批以 `51423f3` 为父提交，实际账本 mutex 与受管 SQLite/VFS、GraphRunner 联合验证取消及原普通期限耗尽；两平台各 9 项精确回归、严格 Clippy 和两份原框架自检通过，新父回归加入原故障组的 77 项 required 清单及缺名自检。Windows 最终仅将测试 helper 的 `Path` 限定为同一 `std::path::Path`，复用未变测试正文的行为证据，并补最终全目标 Clippy；没有重复产品测试。Linux 原八轮普通准备为 516–633 ms，停止 p50/p95 为 383.878/433.361 ms，零饥饿和许可泄漏。32 个唯一 Prepared 写入的 256 段观测均与原 run/action 匹配；阶段耗时可重叠，不相加，当前通过仍不关闭历史间歇超时。统一证据见 `release-gate-targeted-20261127.json` 的 `real_ledger_graph_cancellation_20261128`；候选继续 UNVERIFIED。

- [x] 原失败读数与计费点核对：852/857/885 ms 后第四轮 1,001 ms 未准备齐，停止未提交；之后第四请求 `tool_calls=1`、`active_work=1`、旧 AuthorizeTool/空 phase。当前计费点在许可取得后，因此诊断读取时许可已获得；顺序读取不能反推期限瞬间或排除更早等待。
- [x] 原图运行接通有界阶段观测：操作/图锁等待、预约、SQLite 连接/BEGIN/写入/COMMIT/回滚和 WAL 结算复用原任务生命周期，保留 owner/run/action/sequence 和单调耗时。两平台原五项回归及严格 Clippy 通过；诊断不申请新许可、不写入、不调用 provider/tool，迟到 generation、空页、截断及真实工作沉降均有断言。`finished` 不作为提交成功判据。
- [ ] 账本内部 mutex、OS 锁、序列化、同步、rename 与目录同步继续按原上下文细分。原 r6 日志的 32 个成功诊断样本含 128 个完整写作用域，图写锁等待中位 5 µs、预约 15,127 µs、COMMIT 5,290 µs、WAL 结算 9,226.5 µs；这是历史日志分析。预约还含 checkpoint 校验与编码，不能等同于账本 I/O。当前已核对本地慢写者等待后成功与 OS 文件锁 100 ms 拒绝是两项独立保证，原三项锁回归两平台通过并纳入 required/缺名自检；任务期限、取消沉降与内部失败窗口继续验证，不直接给本地 mutex 套用 100 ms 拒绝。
- [x] 无状态对账的实际重复发布已复现并最小修复：原锁内仍读取和核对容量，只有 `pending_main_growth` 或 `main_growth_baseline` 改变才持久发布。新增真实文件身份、主库增长/WAL 减少、超额拒绝三项回归，接入原 required 清单和缺名自检；Windows 原库、存储集成与 Clippy 已通过，没有增加测试 hook、依赖、额度或格式。
- [x] 在原生 Linux 后端对当前无状态对账候选完成精确回归、原取消/回执/压力、服务及停止后验，记录原输入和缓存计量；不由有限通过关闭原 Linux 一秒准备间歇失败。r6 包和 RSS 按历史输入保留，当前发布与资源验收另行登记。
- [x] 原 managed 夹具补真实 COMMIT 失败与回执竞争：deferred foreign key 证明语句成功而 COMMIT 失败，关闭/回滚后原图、预算和步骤保持且无 Prepared；回执一次 Busy 仅重试结算，三次 Busy 保留已提交结果和未决回执，两者 SQL 均一次。只修改测试范围，两项用例并入原 required 和缺名自检，Windows/Linux 实际执行通过。
- [x] 真实账本锁与图写取消/期限联合回归：持锁期间保留原图及账本、无 Prepared、零工具调用和一个实际工作许可；abort/join 必须自行触发原预算取消，不以测试显式 cancel 遮蔽。释放写者并等待实际沉降后，验证原 owner/期限、FailedBeforeEffect、Cancelled/Denied、零普通预约和在途分配，原尾保留至显式释放；生产路径、额度、格式及线程不变。
- [x] 原 Reservation 账本结算发布后错误恢复：真实 SQLite/VFS 回执红测转绿；同一许可保留 outcome、可选增长量及发布进度，发布后仅校验现存 canonical 并补同步，不重放 SQL、重复退款或覆盖其他写者。普通/尾部、异步/阻塞、错误回执、取消与缺失/损坏账本回归、框架自检和严格 Clippy 均在 Windows/Linux 通过；精确计数与输入见统一证据。故障注入不代替真实磁盘故障或断电验收。
- [x] 同根恢复接口补齐：recover_request_tail_step 的原目录同步错误反例已转绿；现有可恢复项原位保存 owner 与共享 attempt，仅观察到成功的调用方退休身份，错误或等待者取消后仍可按原身份显式重试。live/需回执分配、错误 owner/outcome、缺失/损坏/旧 canonical 均拒绝，其他写者与单次退款保持；两平台存储及 checkpoint 联合回归、框架自检和严格 Clippy 通过。该 API 当前只发现测试调用，不宣称某个宿主生产链已受影响；故障注入不代替断电验收。
- [ ] 在 CodeGraph 核对的共享责任点修复真实主因；红测转绿后验证全部调用者。调整临界区、合并转换或调度前分别证明容量、owner、durable-before-I/O 与恢复不变量，不直接放宽期限或额度。
- [ ] 覆盖预约前失败、同步/rename 失败、授权后取消、SQLite 阻塞/提交未知、回执失败、Prepared/发送强杀；重开保留原身份，未决零自动重发。
- [ ] 联合验证终态、ACK Busy/显式重试、迟到结果与关闭：原结果及附件可读；只有 ACK 与真实工作沉降后要求可退休记录归零；控制记录不提前退休。
- [x] 本阶段原六席/四普通/两 provider/零 waiting、八轮一秒准备与停止组合完成一次预热及三次实测，原期限未放宽；停止未提交不生成停止样本。历史间歇准备失败和根因修复继续由上方未完成项约束，有限样本不代替根因闭环。
- [x] 本阶段原 100 请求存储累积/取消、八并发、动作恢复、robot_brain、备份/服务及消费者交叉已执行或按输入一致性复用；新用例并入原 registry，两份框架自检通过。跨进程 helper 的 ignored 与父进程执行分别记录，框架检查不计作产品覆盖。
- [x] 构建输入修复已提交 `e90da6f`：固定 SDK 复用镜像工具链，SQLite 输入使用原 target 的 checksum 路径，两架构共享 host 编译配置并排斥脚本并发。四项实际脚本回归在 Python 3.12.16/3.15.2 通过，已接入 hardware/CI；原 ELF、GLIBC、私有库和体积守卫保留。
- [x] 原生 Linux 缓存迁移与入口收口：60,368 项逐文件校验后退休旧 `cargo`/`target`，同一控制根与卷合计低于原 8 GiB；最终 Linux 缓存回归 14 项、Windows xtask 26 项和严格 Clippy、两平台原框架通过。L0/L1 阶段列表与当前 xtask 容器帮助探针均退出 0，产品测试数为零。登记后不再运行迁移命令；journal 是历史凭据，合法构建和精确清理继续使用原卷。
- [ ] 当前产品热缓存零编译、包等价与资源后验：旧同输入 AArch64 repeat 的 43 次 Rust 编译保持为失败证据。小 Cargo 探针在原生卷三次热测均有两个 fresh artifact，只证明该目标；当前产品须在同一输入、工具链和原生缓存完成一次预热、三次实测，首错立即停止。不修改时间戳、增加生产 sleep 或清空缓存。
- [ ] 编译峰值、8 GiB 联合缓存及 `.tmp`/evidence/合计容量先核对；只退休有生成来源、恢复方式及零消费者的本批产物。已精确退休 22 个与唯一 canonical 包一致的文件，原日志和失败现场保留，不重复清理。Rust 修复后重测受影响 RSS/profile/包，5 MiB 原守卫与8 MiB对照分别验收。
- [ ] 最终文件归属、同 HEAD 干净树和锁哈希成立后实际执行全部 required 门；Unix 非零与 Windows 原生证据分别收齐。r42/D15 原输入缺失继续登记；真机/长稳独立验收，媒体GC须取得本批实际实现与验证证据。

### 测试框架、资源、清理与集成

- [x] 工具 profile 与 Applied 同库事务已完成；原 SQL 回滚、提交前后强杀/两次重开、丢弃等待、并发原回执及持久状态变化反例通过，原必需用例并入同一测试框架。额度、格式、权限授予与活跃 lease 保持；证据见本批 profile 核对。
- [x] 原模型激活与 Applied 的软件窗口已收口：提案绑定完整配置前后像，原 ledger/activation CAS 仅在完整后像匹配时补 Applied，不重复激活。三处原生强杀各重开两次、回执写入拒绝、原身份并发重试、旧模型名指纹、错误目标与其他配置变化反例通过；两平台原工具/技能、取消/管理/VFS及严格Clippy、全库消费者、框架和fmt通过。原红测、首次编译和负例夹具失败保留于[本批验证](../../.tmp/closure-20261123/production-closure-20261127/model-governance/)。GUI模型应用的受控组件已验收，原生Tauri继续独立验收。
- [x] 压缩与技能预览复用原持久 profile 读取；缓存缺失不默认 all、不把存在的持久 agent 误报为不存在，未知 Agent 明确拒绝，原非法记录继续隔离为空工具目录。扩展原手动压缩用例验证真实持久读取、最新请求和零 provider 调用；两平台原上下文、工具/技能、消费者及静态检查通过，证据见本批持久读取核对。
- [x] GUI 工具 profile 消费者已接通提案、人工审批、显式应用和持久回读；enabled/disabled 同步过滤，编辑或切换 Agent 清除候选，迟到结果不覆盖新选择。丢回复、矛盾回执/配置和显式重试复用原身份并入原四用例，未增加测试数量。原五项 npm 检查、273 项测试、审计与 UI/UX 静态门通过；受控组件已验桌面/窄屏/浅色、横屏 DOM 和键盘焦点。详见[GUI 核对](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/gui-profile-closure-20261127.json)。原生 Tauri IPC 仍单独验收。
- [x] GUI 模型显式应用及回读已接通：不自动批准，核对准确候选、配置、generation/完整指纹及 Applied，丢回复保留原候选和提案重试。原 StrictMode、单飞、错快照/回复、Unicode 限制及治理入口导航回归通过；原五项 npm 检查、审计、UI/UX 静态门和治理检查通过。受控组件实际验桌面、375px 窄屏、浅色和键盘焦点，按钮至少 44px；详见[本批核对](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/gui-model-closure-20261127.json)。这些结果不替代原生 Tauri 或完整门。
- [ ] GUI 的 413/ACK Busy/gap/确认/输入/恢复状态统一适配，保留正文与可编辑草稿；原生 Tauri、完整 GUI 阶段及全门继续验收。
- [x] 已接纳 context/resource_limit 终态 Failed 的原输入可只读恢复，关联原 thread/request/run 与有序附件。两次重开、零 provider/tool 重放、六类媒体 owner 错配、删除/损坏/缺失及编码聚合超限通过；原 ID 修改冲突，新 ID 独立执行，更新 ACK receipt 不复活旧失败。原事件/快照、线程切换和迟到编辑回归及两平台原集成/静态/消费者通过；GUI 恢复仅作用于空草稿，不自动发送或延长预算。详情见本批输入核对的追加阶段；原生 GUI 和完整门另行验收。
- [ ] T13源端最新帧/每适配器一次在途、原生命周期降载/沉降/恢复；先从板卡规格、thermal trip、cgroup和原配置冻结热/内存参数，短测再8h/24h，不改变控制与250ms保障。
- [ ] 当前release文字/技能/视觉/八并发/恢复分别测RSS/PSS、线程、CPU、模型/工具、payload、SQLite/WAL、媒体/备份；一次预热三次中位、压力p95/p99，旧dev采样不替代。纯文字/固定技能的当前发布 RSS 与墙钟已登记于“当前收口状态”，其余场景继续补，不重复这两组未改输入的测量。
- [ ] linked feature/依赖/link map定位5MiB差额，最小收敛且保留安全/恢复/serve/gateway；双架构私有SQLite/loader/manifest/probe及5MiB原守卫实际验。
- [ ] 工作区容量与源码归属按所有者交接；每项旧路径/缓存/脚本检查静态和动态引用、生成来源、消费者及恢复方式后精确清理，保持唯一失败与未决数据。
- [x] 12份过期报告已合并为一个ZIP并发布、校验、登记索引映射后精确退休。新增路径对齐/Unicode和原恢复反例发现并修复重命名缓冲区缺结尾WCHAR，8项管理验证通过；原报告失败、索引前像及原维护脚本保留。逻辑释放489,546B，evidence实测63.94/64MiB；这不关闭.tmp及合计容量失败。
- [ ] 全库按实际模块审查独立断言/真实故障/执行归属，重复Mock测试并入产品目标；不同平台/feature/信任边界/helper不按名称删除。
- [ ] 原框架合批、自检及同运行归属验证零执行/跳过/漏必需用例/子日志/截断/输入漂移都失败；合成自检和重跑不累加产品覆盖。`11cd2a2` 已修复同运行归属，原 Linux 完整契约组通过；`c57841c` 的两平台缓存失败报告和原框架自检通过。首次漏依赖和后续普通负载准备失败分别保留，不重复原整组来覆盖首错。
- [x] 两项原存储反例已在同一registry登记为必需用例，原parser自检加入两项缺失拒绝；Windows/Linux各真实执行原6项存储集成并通过完整自检。两份框架提交为 `ef931451b0e963137959377347a8fd8d65b29b29`；合成自检不计产品覆盖，未新增重复测试目标。
- [ ] 升级预检实际config加载、模板有效预算、包/格式/容量及restart-state；旧宿主未退出不能申请许可，已有有效permit_pending不重复计数，前注册失败与socket残留后一次兼容回退完整演练。
- [ ] `storage-migrate`串入排空/独占/一次preimage/迁移验证/服务切换/首启；损坏配置、意外fallback、pending恢复和新旧格式不兼容均明确处理，不重发未知动作。
- [ ] 完整fmt、严格Clippy、workspace check/test、Unix/robot/headless/GUI/部署/静态时效/容量等required门绑定稳定输入。本批全库fmt检查已退出0，旧restart格式失败保留为历史；目标静态通过不替代同输入完整门，其他所有者文件继续按归属交接。
- [ ] 最后核对未跟踪功能源码、文档事实、锁/dirty及证据；按已授权范围持续本地分批commit，保留其他所有者暂存区，不以隐藏或提交未验改动制造干净树。软件、真机/HIL/长稳和发布资格独立验收；GC按本批实际红绿、故障及资源证据验收。

每项按“原反例、共享根因、最小实现、受影响目标、消费者/故障、资源、证据”交付。已通过且全部适用输入未变才引用原结果；失败保留原断言及一份必要现场，不扩大超时/额度、不重跑无关全库、不堆积候选或完整副本。

### 2026-11-24–25 阶段验证记录（历史）

以下为各阶段当时的输入与结果；当前推进以本节统一清单为准，历史独立通过不关闭旧失败。

本阶段本地备份预约退休及ACK r5已按两份冻结契约精确应用，五文件后像全部匹配，index和锁文件不变。Windows/Linux各8条原合并命令退出0，各104项产品测试通过；两个ignored跨进程helper由通过的父测试实际启动，框架合成计数不累加。Linux实际急停八轮p95为416.795 ms，零饥饿和许可泄漏；原100请求、两配置八并发、相机/拒绝/ACK/重放及严格Clippy保持。原Linux首次编译读到隔离候选缓存的失败发生在任何产品测试之前；修正冻结副本mtime后相同字节输入转绿，原失败保留。记录合并到[本阶段应用与验证](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/recovery-validation.json)的`current_closure.stage_execution.approved_retirements`。图中断 r24 现已批准并应用，原确认/取消、ContextRecovery 投影与预算沉降已纳入本轮后验；有限补充输入仍待办。

2026-11-25 原完整门失败项续验：原 workspace check 和严格 Clippy 已在精确退休污染缓存后退出 0；原 robot runtime 聚合的十六个独立 section 实际执行 864 项，863 passed/1 failed/0 ignored，原 100 请求与八并发通过。失败为普通饱和前置条件，不是停止延迟；原 JSON/日志保留，独立急停八轮复验 p95 492.154 ms 不覆盖聚合失败。两条原 GUI 联网审计均退出 0、漏洞计数为零；全库 fmt 仍仅报另一所有者 restart.rs:77 排序。当前驱动在容器退役前至多保留首份生成的饱和失败夹具，拒绝外来路径、链接与覆盖；七项自检不计产品数量。原生备份采样中的旧临时 SHM/WAL 也有 stdlib SQLite 3.50.4 机制复现：只读快检产生旁文件，随后只重命名 DB；原 `sqlite_backup::with_pair`/`publish_pair` 路径需在既有备份用例内继续核验生成、关闭、发布与崩溃边界，本轮未改存储源码或删除备份。证据并入[原账本](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/recovery-validation.json)的 `current_closure.stage_execution.post_gate_closure_20261125`，不另建待办或覆盖旧完整门失败。

2026-11-25 备份原生续验已复现真实产品缺陷：新增 `wal_pair_verification_keeps_snapshots_self_contained` 在原生产实现上退出 101，报告临时 WAL 遗留。单文件隔离候选在复制完成、目标连接关闭前切换独立临时快照为 DELETE journal mode；20 项原备份/取消/热日志/双库恢复回归及 robot 全目标严格 Clippy 通过。新回归同时验证已提交业务数据、发布前故障、旧快照哈希及写锁释放，原容量/取消夹具补为 WAL 源库。本阶段已按[冻结提案](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/backup-sidecar-proposal-20261125.md)取得定向批准并直接应用，源码 SHA-256 与 18e414310380123a2ba042661fe8b122555a0c85957290d21efcd17f667f0712 一致；[Windows](../../.tmp/closure-20261123/native-resource-r23/backup-sidecar-applied-20261125-windows.json)和[Linux](../../.tmp/closure-20261123/native-resource-r23/backup-sidecar-applied-20261125-linux.json)应用后各为备份 20/0/0、恢复契约 12/0/0、原存储集成 4/0/0，框架、执行计数、修改文件格式及 diff 检查通过，Linux robot 全目标严格 Clippy 通过。前后 input/index/source 稳定，必需用例无缺漏且日志未截断；这些目标存在重叠，不合计唯一测试数。原候选 dev 缓存退休不重复执行，原失败和隔离结果保留于 `post_gate_closure_20261125.backup_sidecar_followup`，应用记录追加于 `backup_sidecar_application_20261125`。不新增产品 runner、依赖、长期工作树或备份，不修改源库模式、额度、期限、格式版本及发布门槛。

[当前生产源码资源采样](../../.tmp/closure-20261123/native-resource-r23/native-resource-current-20261125.json)已收齐：Linux x86_64 dev/robot、2 CPU、1 GiB、512 pids，模拟 provider、无媒体或设备 I/O，一次预热和三次实测。进程生命周期峰值 RSS 62,926,848 B（60.012 MiB），容器峰值 74,031,104 B，采样线程均为 10；提交/终态/ACK/重放/总时长的三次中位数分别为 24.797/253.174/184.089/0.655/462.221 ms。夹具固定 `memory.max_entries=2`、`runtime.max_terminal_requests=2`、active=8、waiting=16，刻意触发保留清理压力，不能代表正常部署时延或视觉验收。四次 provider 进入并结束，工具响应为零，active/waiting 与预约条数归零；WAL 字节承诺单独保留。历史 r23 同公开配置中位 37.444 ms、RSS 68,161,536 B，源码不同，不能归因于本次备份修复或宣称改善；终态及 ACK 延迟纳入原锁/准入待办，下一步按同输入定位提交、等待与清理阶段。当前原 Linux 急停契约一项内部八轮通过，仍不关闭旧 r42 聚合间歇失败。

原容量门随后实际退出 1：[原门禁记录](../../.tmp/closure-20261123/native-resource-r23/backup-sidecar-root-hygiene.json)报告 `.tmp` 2,889.18 MiB 超过 1,024 MiB，受管总量 9,390.36 MiB 超过 8,192 MiB；不以各目录单项通过替代总量门。[后续计量](../../.tmp/closure-20261123/native-resource-r23/backup-sidecar-final-capacity.json)显示外置 cargo+target 7,626,457,329 B、`.tmp` 3,027,243,785 B，唯一镜像且无容器、卷、build cache；不同采样时点分别保留。NPU/wheel 与 GUI 所有者产物继续保留，真实数据和证据不作为缓存处理；本轮没有再次 VHDX 压缩。

失败立即回到本批定位：登记首次失败命令、退出码、输入摘要、实际资源与原run；保存一份必要现场，验证故障确实发生，找共享根因并在原目标中补反例，再修复和重测。未沉降工作、Prepared/Uncertain、AckPending和恢复证据继续保护。不得通过延长超时、降低门槛、忽略测试、换目录独立通过或删除旧失败关闭问题。

审批、文件所有权、原输入缺失及真机条件是明确前置条件，保持对应待办开放，同时继续不依赖它们的工作。完整软件收口、实机/HIL/长稳与发布资格分别验收；任何阶段通过都不替代整体要求。

本次框架续验已通过[原 runtime 聚合](../../.tmp/closure-20261123/native-resource-r23/data-framework-aggregate-20261125.json)：16 个独立执行段、864 passed/0 failed/0 ignored、必需用例无缺漏，前后输入一致，总墙钟 2,137.22 秒。库 750 项、原 100 请求、八并发、急停、确认、恢复和技能均实际执行；20 条契约引用共享这 16 个执行段，不重复计数。该结果不关闭此前 863/1 的急停饱和间歇失败，也不替代完整门或发布证据。

- [x] 既有 `storage-recovery-window-contract` 纳入原源容量/取消、真实 VFS I/O 和 SQLite finish 三项回归；历史 11 项 Linux 全过，应用前 Windows 备份 19/0/0 保留。本阶段加入获批 WAL 自包含回归，当前 RequiredTests 为 12 项，对应框架断言同步更新；应用后 Windows/Linux 各 12/0/0、原存储集成各 4/0/0，已登记于 `backup_sidecar_application_20261125`。应用前 864/0/0 聚合只证明旧输入，不能当本次完整门结果。
- [x] 首份失败夹具留证已接入 `Invoke-ContractTest`：最多 512 项、32 MiB，拒绝外来路径、链接及覆盖，失败仍保留原 Cargo 退出码。九项 Linux 合成自检与两平台原框架自检通过，辅助进程覆盖 `LASTEXITCODE` 的反例从红转绿；合成夹具不计产品测试。本次聚合通过，没有新增真实失败副本。

上述应用前结果并入原账本 `post_gate_closure_20261125.data_framework`，日志只引用 `.tmp` 并登记哈希，新脚本已登记到 `docs/DEV.md`、未被 ignore，但尚未暂存。当时原容量门退出 1，`.tmp` 2,889.43 MiB/1,024 MiB、受管总量 9,542.62 MiB/8,192 MiB，记录保持。备份候选现已获批应用且通过上列两平台验证；图中断 r24 与上下文候选已批准应用，媒体 GC 暂缓及剩余验收仍开放，整体 UNVERIFIED。

[应用后最终容量对账](../../.tmp/closure-20261123/native-resource-r23/backup-sidecar-applied-final-20261125.json)保持原守卫：根 target 6,607.51/7,168 MiB、evidence 63.90/64 MiB，外置 Cargo 缓存 8,372,516,099/8,589,934,592 B；`.tmp` 2,889.69/1,024 MiB、受管总量 9,744.68/8,192 MiB，原容量门退出 1。这些是各次采样时点的实际值；未删除 NPU/wheel、GUI 或唯一失败证据，未弱化缓存的链接保护。最终 Docker 为唯一 `fsq-claw-verify:20261119`、零容器/卷/构建缓存，本阶段未再清理已退休产物或压缩 VHDX；工作树仍 354 项 dirty，index 与两份锁文件保持。容量所有者交接、源码归属、原锁/准入定位与当前发布验收继续按原待办推进。

## 功能修复的后续验收（2026-11-23）

本节及后续原始清单/日期记录保留当时输入与审批状态，不作为第二份当前TODO；其中旧“待批/未实现”以顶部当前事实和统一六批清单校正。原失败与证据不删，不从历史checkbox推断当前功能缺失。

用户补充的三项合并到 D15、D12 及既有锁/准入、模型/多模态待办。三项完整验收仍开放；本批已落实下面勾选的只读账本、预算拒绝及两配置文字回归，前像、后像、原失败与两平台验证统一见 [诊断与回归证据](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/diagnostics-validation.json)。板端依据仍为 `TEST-REPORT.md` 的 §5、§6.2、§6.3 和 `raw/agent_concurrency8.json`；新软件候选与该旧产物没有完整等价输入，不转记为板端根因已修复。

1. [ ] **正常八并发不因预约记录异常耗尽而失败。** 先用明确允许八个活跃请求的冻结 profile、足够字节空间和无遗留未决任务的隔离库，同时提交八个独立文字/只读任务。以实际 provider 或持久写入屏障证明重叠，分别在 claim、WAL allocation、checkpoint、终态、ACK、关闭时采样 ordinary reservation、request tail、in-flight allocation、owner 和字节承诺，定位是否重复预约或结算后滞留。修复只落在原 StorageBudget/session/checkpoint/日志写入的共享责任点；保留 64 条硬限和数据保护。
   - [x] 原账本只读分类接入 `StorageStatus.reservation_records` 与原 run 的 `storage_tail`，旧 JSON 缺字段为 None；三类相加与原预约总数一致，其余子集不重复计数。没有改分配、额度、格式、恢复或授权算法。
   - [x] 原八请求屏障在 16384/4096 与 8192/512 均实际通过；真实 provider 请求采样、原 tail、非空结果、ACK、沉降与原身份重放一起验证，重放不增调用，最终预约及尾记录归零。旧诊断批次两平台各三项结果仍绑定原输入；本批原目标加入图片回归并保留旧断言。该勾选不关闭 r42、板端 D15 或下列全部故障窗口。
   - [ ] 联合运行时的 ACK 收尾反例：原首次单尾日志缺 ACK 返回值，仍未闭合。后续 Linux Windows-bind-mount 运行中八个请求均完成，四个 ACK 成功、四个因全局 flush 超时拒绝；原库只读核对恰好四条 CompletedPendingAck 与 AckPending 尾、零普通预约，八条 provider 工作记录均为 completed。这次尾记录是未确认结果保护，不作为退休泄漏。原一秒急停窗口在 Linux 原生 `/tmp` 单独验证；文件系统与旧 r42/D15 输入分别保留。后续 ACK 候选必须同时保持终态事件顺序、单席准入和取消/关闭沉降，不能只改一个计数或延长超时。
   - [x] 新增 `acknowledgement_retention_pressure_keeps_result_and_allows_explicit_retry`，Windows/Linux 原七项恢复用例实际通过。验证当前无关 caller 导致 ACK 拒绝、原结果与尾保护、解除压力后同 run 显式 ACK、持久会话正文不变及 provider 调用数仍为一。请求明细允许在 ACK 后回收，正文从原会话读取；未修改生产 ACK 实现。这是现有保护与恢复行为的证据，尚未实现上一项等待隔离。
   - 验证：先证明八个任务实际进入且最终正文非空，再覆盖八并发 ACK、失败、取消、迟到结算和重启重放。确认排空后的记录回到基线；只有 ACK 完成且实际写入沉降时才能要求尾记录归零。原 100 请求累积/取消与 r42 锁/准入反例继续归属同一回归。另在真实 64 条饱和、字节满额、单席 profile 下断言准确资源类型、零越权 claim、活跃/Uncertain/AckPending 证据不被回收；同设备普通运动写入仍遵守单写槽。
2. [ ] **context 预算可解释，合法图片能持久进入图和模型请求。** 在原 `Agent::build_request` 计算处形成只读分项：原 lease 指纹、context window、output reserve、headroom、system、tool schema、pinned、最新消息原子组、历史/记忆、媒体、最终估算和被裁剪原因。复用现有 TokenEstimator；文本按 UTF-8 字节上界加协议开销，图片按现有 detail/编码规则，不另建 chars/4 计数器。当前 `tool_schema_tokens` 实际采用序列化 JSON 字节长度加 32 的保守预留，诊断设计分别保存序列化字节和预留 token 数；保持现有换算，不未经行为验证直接除以 4。当前 headroom 为 `min(max(window / 20, 256), window / 4)`；证明分项与原最终检查一致，持久 User 图片只计一次。诊断只输出数字及媒体元数据，不导出 prompt、Base64 或其他 owner 的数据。
   - [x] 三处原预算拒绝已包含实际计算参数，字段为 `input_parts_tokens`，不改变估算或额度。两平台原五项预算回归通过。新增两配置下 durable context refusal、拒绝及重放零 provider、后续合法请求可用与零预约遗留；夹具直接在 shutdown 前核对原 durable request。完整成功请求投影、相机输入及下列多媒体路径继续待验。
   - [x] 受控合法 PNG 已进入原集成目标：320×240 灰度，77128 B，Base64 102840 B；两种可容纳配置各验原引用、checkpoint、真实 provider 请求大小、ACK、重开与零调用重放，以及缺失/同长度损坏、原 Failed 重放和修复后的新显式图片请求。8192/4096 的拒绝及原身份重放零 provider，合法文字后继可用。夹具 CRC/扫描行及 SHA-256 另验；它是用户图片测试输入，未证明设备来源或视觉任务目标。实际平台结果与源链登记在原收口目录，不把五个参数场景算作五项独立产品测试。
   - [x] Responses 桥最终发送内容补齐到原 Python 测试：复用灰度夹具，并让同一原用例读取已有 165143 B 彩色 PNG；持久 User 与 Tool 来源、512/4096 输出参数、图片逐字节保留及工具 call_id 关联均验证。Windows/Linux 原文件各 21 项通过，测试数量未增；相同原用例的 RGB 四个子场景另外登记，不累加覆盖数量。图片遗漏的内存变异使四场景全部失败，恢复原转换器后通过；574862 B PNG 在 opener 前拒绝、零上游调用。仅使用模拟 HTTP opener，未发送外部 API、复制图片或更改生产桥。与实际 host/graph/模型运行的关联仍开放，见[桥验证](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/bridge-wire-validation.json)。
   - 验证：复用 12,420 B PNG 原夹具、64/128 像素源端压缩帧及受控合法 PNG；165,143 B / 574,862 B 原真相机文件已定位于 full-stack-20261122/camera；320 像素原彩色帧已在 ACK r5 隔离候选上通过同一五场景回归，获批应用后仍需复验。574,862 B 超帧、实时来源和时效另验。以实际序列化结果判定准入，不只看分辨率。固定 8192/512 和原 16384/4096 两组输入，记录生效的 `[agent]` 配置、新 lease 与 wire `max_tokens`。共享记忆与历史一起计量；较早图片可被裁剪，不能把自由文字提及旧图当作必保引用。覆盖多图、ImageRef/Base64 等价、长来源 JSON、转义、context/编码超限、文本 provider 拒绝、最新请求/pinned/Assistant-Tool 原子组保护；不以删掉必需图片、降级纯文字或独立适配器成功关闭 D12。
3. [ ] **HTTP 413 有明确限值和客户端处理。** HTTP body 与封装宿主帧超限已统一返回 413，`HOST_REQUEST_BYTES=262144` 保持，宿主帧含 principal/budget、JSON 包装及末尾换行；不重复修复旧 400。当前响应已有上限和缩小新请求/查询原 run 的说明，仍需补可消费的层级、可得编码大小及 GUI 处理，保留 `retryable=false`。durable input 与 provider bridge 分别验限；Python 桥实际为中立请求 JSON 262144 B、stdio 完整行 263168 B（含换行）、Responses 请求/响应 JSON 1048576 B，三层不能混为同一帧限。原 Python 三个用例已增强为各层边界减一/等于/加一、超限零发送和新显式连接恢复，Windows/Linux 各21项通过；这不替代 HTTP 413 客户端验收。API 8 MiB 媒体上限不是有效上传额度，也不能公布忽略文字和包装的固定原图上限。
   - 验证：原网关用例已强化为 18 个子场景，覆盖 262143/262144/262145 B、Content-Length/chunked、Base64、多图、转义及完整宿主包装；Linux 31 项和严格 Clippy通过。真实 7 次合法宿主连接、7 次 chunked 请求已登记，超限零宿主 I/O，拒绝后合法请求仍可用。剩余实际 host/graph 准入与客户端链路：保留可编辑内容、显示限制、无自动循环或空成功，区分 413 和已接受后的 context Failed。已 claim 的 ID 不能换内容；先查原状态，修改内容明确提交新请求。

配套实现与自动化复用现存入口：本批在原 `storage-accumulation-contract` 保留原两个必需用例并登记 durable context refusal；两平台原框架自检通过，实际 Linux 存储段恰好三项产品测试、无缺名，合成自检汇总不累加产品覆盖。预约反例继续使用 `storage_budget.rs`、`services/checkpoint_space_tests.rs`、`storage_reservation_accumulation` 与原 facade 并发目标；预算/媒体使用 `agent/tests.rs`、原 graph/media/provider 目标；413 使用 `claw-gateway` 原 Unix HTTP 测试与 `tools/embodied/tests`。GUI 适配在原 `components.test.tsx` 和既有 store 契约中追加唯一行为用例。以 `GET /v1/runtime`、run diagnostics 和事件提供相同只读事实，不增加第二账本、计数器、HTTP endpoint、runner 或镜像。

本批相机输入回归加入原 `storage-accumulation-contract`，仍复用同一集成目标。恢复故障归属由 `storage-recovery-window-contract` 生产登记七项原库用例，冻结 ACK 候选增加实际 worker 收尾反例后为八项，与已有库测试批次合并；媒体链继续复用已有实际执行的 17 项契约及桥 21 项用例，不为相同窗口新增重复测试。`publish_pair` 已包含媒体独立复制、校验与共同 manifest；备份图片缺失/损坏拒绝已有实际回归。后续按[设计中的逐窗口归属](2026-11-22-microduck-integrated-design.md#媒体备份迁移与事件记忆批次)补强杀、原许可竞争、旧格式矩阵和再次恢复；受控失败不能替代全部崩溃窗口。GC 分页继续暂缓，生产 `media.rs` 保持原前像。

2026-11-24 追加证据：Windows 七项恢复与严格 Clippy通过；Linux 原生 `/tmp` 的七项恢复、原八轮急停、四项存储集成、严格 Clippy和两项框架自检通过。四项集成包含原两个、durable context refusal 与相机持久链路；自检的合成输出不计产品测试。原急停 p50 为 430.716 ms、p95/p99 为 477.247 ms，八个样本、零饥饿和许可泄漏，原六席、四持有者与 1000 ms 门保持。原 Linux 挂载目录 ACK 超时仍保留，不能由原生目录通过覆盖。ACK 等待隔离还须覆盖 control 已退休而 supervisor 未结束的窗口；优先复用原生命周期信号，不新增另一张任务表。具体源码、日志与旧失败归属见[本轮收口记录](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/report.md)。

2026-11-24 ACK 共享路径候选已完成隔离验证，生产尚未应用。r3 的 16 项收尾回归通过，原八并发在八个实际完成任务后出现一项 ACK 成功、七项精确 `runtime_tasks: 1/1` Busy；原错误期待已改为先验证拒绝保护，再作一次原 ID 显式重试，最终仍要求全部 ACK 成功、正文/身份不变与零模型重执行。r4 两配置通过但严格 Clippy 发现旧包装方法只剩测试调用；r5 将它限定为 `cfg(test)`，保留关闭时的全局排空。r5 六条命令均 exit 0：16 项收尾、四项存储集成、原八轮急停、严格 Clippy 与两项框架自检；急停 p95/p99 455.275 ms，饥饿与许可泄漏均零。提案与四个精确前像见 [ACK 定向提案](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/ack-retirement-proposal-r5.md)，fingerprint `e900c5131a91d437f14662e56f6c6b6b48afc0d9b60a31788f06fec65933c3c0`；生产应用等待本批定向审批。

原 165143 B、320×240 RGB PNG 的两份副本 SHA-256 同为 `c76cfaff6c6f5ea90840448c3b8a1b1f203b623e20b1d772065d78e1042abaf0`。已在同一原相机五场景用例内替换隔离输入并通过，未新建测试目标或转码；实际内部 ChatRequest 序列化 JSON 最大222268 B，由原日志登记；选定 provider/bridge 的最终 wire 外壳继续单独验，Base64 本体为 220192 B。8192/4096 拒绝的实际参数为 headroom 409、tool_schema_tokens 1728、conversation_tokens 5165、剩余预算 1959，拒绝及重放零 provider，合法后继可用；这是 context 拒绝而非 413。该输入来自历史捕获，只证明原字节的软件链路，仍须原来源/session/sequence/时效与动作判据。本地备份退休与 ACK r5 已按前置批准应用，原彩色帧的 Responses 桥发送内容也已补验。永久 fixture 归属和同一 host/graph/模型运行关联仍开放；灰度旧输入的历史恢复来源核实后再清理。

2026-11-24 同账本强杀追加核对：原 `restore_quarantines_hot_journal_before_activation` 与配对业务恢复测试改用 nonce 握手、父进程强杀自己的 Child 并 wait/reap，保留原 journal、pair 哈希及 run/action 断言，不增加产品故障接口。新增配对夹具曾把工作区根误作账本根，kill2/kill3 的容量释放结论作废，原日志保留；已改为实际 `RuntimeServices::data_root()` 并在强杀前后读取同一账本。

- [ ] 修复强杀后本地备份预约滞留：修正后的原用例在 Windows/Linux 均失败，两次独占重开仍保留一条269,221,888 B预约，原 Uncertain 尾保持。冻结候选只在原独占 writer 启动阶段退休没有 owner/WAL receipt 的单项本地备份预约，保留实际文件、混合媒体、请求及未决记录；不改64条上限或字节额度。隔离候选83项库/装配回归及严格 Clippy通过，新边界旧实现为1 passed/1 failed。生产应用、Windows复验和原框架必需用例登记待收口；不由这些结果关闭全部强杀窗口。提案及当前输入见[本地备份预约提案](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/local-backup-retirement-proposal.md)与[统一恢复验证](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/recovery-validation.json)。

本轮 Windows 原生 API 已测得 Docker 数据盘实际分配与 Length 均为 12171870208 B；非管理员令牌且无 Optimize-VHD，未停机或压缩。它与下方 2026-11-21 的一次历史压缩证据分开，见 [当前压缩条件](../../.tmp/closure-20261123/docker-compaction-preflight.json)。本轮测试继续使用唯一镜像和 `--rm`，最终容器与缓存状态另行核对。媒体 GC 暂缓、r42 原库缺失、板端 D15 等价输入、完整 required 门和干净树继续开放。

工作区本批仅退休无引用、无消费者且可再生的 npm/npx 缓存与一份 Python 字节码，共 216 文件、53,830,635 逻辑字节；证据合并到原批次，不复制日志或新增归档。原 staged/unstaged/untracked、index、锁文件、故障库和恢复现场保持。根目录卫生通过，全库 fmt 的另一写入者 `restart.rs:77` 失败仍登记；Docker 唯一镜像保留，未执行 VHDX 压缩，不能将文件删除量当作虚拟磁盘实际释放。

每项先保留可复现红测，再验证候选、跨层调用和故障场景；修改后执行受影响 Cargo 目标与严格 Clippy，GUI 变化执行原五门及实际渲染。Unix 用例必须在统一 Linux 镜像内非零执行，Windows 零测试不计通过。性能对照使用一次预热和三次实测中位数，并发压力的完整样本另记 p50/p95；同时记录 RSS/线程、WAL、预约峰值与编码开销。不把容量耗尽当磁盘满，不由局部通过覆盖原失败。新存储、预算或接口安全边界按 §8.3 冻结 proposal、fingerprint、范围与当前前像后定向审批，实施批次不重复备份或重置工作树。

- [ ] 每项门限失败按[设计中的分类与有界自愈契约](2026-11-22-microduck-integrated-design.md#门限触发回退与有界自愈2026-11-23)核对：设计缺陷、参数不匹配、真实容量及暂时故障分开；保存实际限值、持有者与阶段。复用原故障窗口验证保护、释放和恢复后的合法请求，代码回退与持久数据恢复分别验收。不得通过延时、充值、删除未决证据或自动重发未知动作取得通过。

## Hindsight 深评与 GUI 串行推进（2026-11-23）

本批由主代理按下列顺序逐项写入和验证。GUI 写入范围仅为 `MemoryBrowser.tsx`、`i18n.tsx` 和原 `components.test.tsx`；复用 `types/api.ts` 中现存 `MemorySearchResult`，不修改原生接口、store、品牌样式、deploy、host/provider 或 restart。当前 HEAD 和两份锁文件保持，其他已有改动不覆盖。详细设计及技术依据继续使用 [Hindsight 核对](2026-11-23-hindsight-memory-review.md)，不建立另一份待办。

1. [x] 深评与反例：校验固定上游源码；用隔离 SQLite 复现自然语言标点、中文词面、前八条待审候选及 JSON 预算差异。注明这是 SQLite 契约探针，不冒充 Rust 或 Hindsight 服务实测；核对检索深度、返回内容预算、时间窗口、后台任务和授权来源，生产修复仍属于第 5 项。
2. [x] GUI 记忆投影：替换 `any[]`，使用现有结果类型；显示原来源、时间及有意义的相关性分数，删除百分比和“语义搜索”的虚假承诺。旧记录缺少出处时显示不可用，原文按 React 文字渲染，不能提升为当前设备事实。
3. [x] GUI 输入和请求归属：中文输入法确认事件不提交搜索；正常 Enter 仍提交一次。结果标注实际已提交查询，编辑框变化不改写结果归属；原失败重试、单飞和过期响应保护已验证。浏览器 IME 为合成事件，真实 Windows 输入法仍未验。
4. [x] GUI 集成验证：两项新增反例先红后绿，原记忆目标 9 项通过；完整 Vitest 6 个文件/273 passed/零 skipped，锁定安装、typecheck、lint、build、Tailwind 输出契约及现有 UI 静态门通过。Edge IPC 夹具实际检查 375/768/1024/1440 深浅色、横屏、200% 字号、焦点与 reduced-motion；不是原生 Tauri 验收。结果合并进原组件目标，未新增 runner、依赖或镜像。
5. [x] 核心读路径实施：六文件候选已按 fingerprint `A0533A73E186B5A5953C466BB240399826594BD63C450D4D651FE6BB36709EDA` 定向批准并应用；六个后像与冻结契约匹配，调度前置、index 和锁文件保持。Linux 419 项、Windows 418 项均零失败，两平台三包全目标 robot 严格 Clippy通过；全库消费者编译、非零空壳检测和框架自检通过。两平台各两个 process helper 由父测试调用，Linux 停止耗尽专项已实际执行。字面查询、LIMIT 前过滤、完整消息成本及 KGR 出处已在共享路径修复，一般 GUI 检索仍可显示待审记录。此勾选仅覆盖该六文件修复，不包含中文分词、事件记忆、视觉context、预约容量、GUI413或完整门；应用链与日志摘要见 [本批汇总](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/scope-validation.json)。

本批 GUI 结果见 [Hindsight 与 GUI 证据](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-hindsight-gui/report.md)，后续核心读修复见上项应用链。暗色分数字体对比度原为 3.58:1，使用既有次要文本 token 后约为 9.55:1，浅色约 9.91:1。勾选只证明注明范围，完整门和事件/视觉链仍开放。未安装 Hindsight、未外发记忆、未新增嵌入或重排模型，也未改额度、格式和发布门；旧记录作为历史保留，不复制一套成功报告。

## 推进规则与文件责任

当前每个任务由执行与独立验证两个子代理配对；执行者只写契约内文件，验证者独立定义反例、核对实现及实际结果。两人可共享一次最终输入的产品执行，不为增加验证次数重复编译或累加覆盖。主代理独占Git index、统一记录和集成裁决；具体实现按文件所有权并行，缓存写入和资源测量分别独占。实施使用 [karpathy-guidelines](C:/Users/32806/.agents/skills/karpathy-guidelines/SKILL.md) 与已启用的 Ponytail full：先核对共享根因和调用者，复用已有实现，保持最小完整改动，不新增通用工作流 DSL、第二套任务表、预算表或调试数据库。

每项按“契约和反例、实现、目标测试、静态审查、跨层测试、资源证据”推进。勾选只代表所注明的范围通过，不能代表完整批次或发布资格。原失败不得由后续局部成功覆盖。新增接口及安全边界变化沿已批准计划落实；新增范围或实际不可逆操作另按 AGENTS.md 第 8.3 节登记具体 proposal、fingerprint、文件范围和授权，不从本清单推导额外权限。

| 责任范围 | 当前共享实现与消费者 |
| --- | --- |
| 请求与类型 | [runtime.rs](D:/Destop/test/fsq-claw/crates/claw-api/src/runtime.rs)、[skill.rs](D:/Destop/test/fsq-claw/crates/claw-api/src/skill.rs)、[host.rs](D:/Destop/test/fsq-claw/crates/claw-api/src/host.rs)、[types.rs](D:/Destop/test/fsq-claw/crates/claw-api/src/types.rs)、[tool.rs](D:/Destop/test/fsq-claw/crates/claw-api/src/tool.rs) |
| 执行与恢复 | [facade.rs](D:/Destop/test/fsq-claw/crates/claw-runtime/src/facade.rs)、[skill_run.rs](D:/Destop/test/fsq-claw/crates/claw-runtime/src/skill_run.rs)、[graph.rs](D:/Destop/test/fsq-claw/crates/claw-runtime/src/graph.rs)、[execution.rs](D:/Destop/test/fsq-claw/crates/claw-runtime/src/execution.rs)、[checkpoint.rs](D:/Destop/test/fsq-claw/crates/claw-runtime/src/checkpoint.rs)、[session.rs](D:/Destop/test/fsq-claw/crates/claw-runtime/src/session.rs)、[services.rs](D:/Destop/test/fsq-claw/crates/claw-runtime/src/services.rs) |
| 技能与设备 | [skill_loader.rs](D:/Destop/test/fsq-claw/crates/claw-tools/src/skill_loader.rs)、[registry.rs](D:/Destop/test/fsq-claw/crates/claw-tools/src/registry.rs)、[robot.rs](D:/Destop/test/fsq-claw/crates/claw-tools/src/robot.rs)、[microduck_agent.rs](D:/Destop/test/fsq-claw/crates/claw-device-bridge/src/microduck_agent.rs)、[microduck_skills.rs](D:/Destop/test/fsq-claw/crates/claw-tools/src/microduck_skills.rs) |
| CLI/HTTP 与配置 | [cli.rs](D:/Destop/test/fsq-claw/src/cli.rs)、[main.rs](D:/Destop/test/fsq-claw/src/main.rs)、[宿主](D:/Destop/test/fsq-claw/src/host.rs)、[宿主 provider](D:/Destop/test/fsq-claw/src/host/provider.rs)、[网关](D:/Destop/test/fsq-claw/services/gateway-rust/src/unix.rs)、[配置](D:/Destop/test/fsq-claw/crates/claw-config/src/config.rs)、[controller.rs](D:/Destop/test/fsq-claw/crates/claw-runtime/src/controller.rs) |
| 视觉与 provider | [MCP 类型](D:/Destop/test/fsq-claw/crates/claw-api/src/mcp.rs)、[MCP 适配](D:/Destop/test/fsq-claw/crates/claw-tools/src/mcp.rs)、[OpenAI](D:/Destop/test/fsq-claw/crates/claw-providers/src/openai.rs)、[Anthropic](D:/Destop/test/fsq-claw/crates/claw-providers/src/anthropic.rs)、[Responses 实验桥](D:/Destop/test/fsq-claw/tools/embodied/openai_bridge.py) |
| 存储、记忆与诊断 | [storage_budget.rs](D:/Destop/test/fsq-claw/crates/claw-runtime/src/storage_budget.rs)、[backup.rs](D:/Destop/test/fsq-claw/crates/claw-runtime/src/backup.rs)、[intelligence.rs](D:/Destop/test/fsq-claw/crates/claw-runtime/src/intelligence.rs)、[projection.rs](D:/Destop/test/fsq-claw/crates/claw-runtime/src/projection.rs)、[logging.rs](D:/Destop/test/fsq-claw/crates/claw-runtime/src/logging.rs) |

## 现有接口与扩展位置

以下表格保留实施起点及对应验收范围。HTTP 路径和 HostOperation 已存在；显式技能、CLI 和诊断投影已陆续接通，当前验证范围见后续按日期登记，不能将表中的基线缺口视为当前全部缺失。

| 已存在入口 | 本轮需要补齐的行为 |
| --- | --- |
| `POST /v1/runs`、`HostOperation::Start`、`CommandRequest` | 增加显式技能字段，经原请求去重、原 lease 和 Agent 执行；无模型不再依赖特殊健康命令的 provider 解释 |
| `GET /v1/runs/{id}`、`HostOperation::Snapshot` | 投影技能位置、父子动作、中断及分层结果证据；保持 owner 检查与有界响应 |
| `GET /v1/runs/{id}/events`、`HostOperation::Events` | 扩展必要结构化事件；保留现有序号、断流补偿、快照重同步和 SSE 背压 |
| `POST /v1/runs/{id}/confirm`、`HostOperation::Confirm` | 对原技能子步骤确认并续跑，继续检查 displayed sequence 和 snapshot fingerprint |
| `POST /v1/runs/{id}/cancel`、`HostOperation::Cancel` | 排空父子工作；不能将取消或迟到结果变为技能成功 |
| `POST /v1/runs/{id}/ack`、`HostOperation::Ack` | 精确确认原结果；媒体与必要恢复证据按原生命周期受保护 |
| `GET /v1/runtime`、`HostOperation::Runtime` | 扩展技能/工具可用性及设备保证的只读投影；已有资源、maintenance、configuration 和可选 storage_status 继续复用 |
| `RuntimeProjectionService::diagnostics`、`RuntimeFacade::read_logs` | 增加有真实来源的诊断和按任务关联的日志；现有 metrics=None 不能用固定数字替代 |
| `RuntimeFacade::dispatch_skill_sequence` | 已经 `facade.start(CommandRequest)` 执行固定技能；继续核对失败、取消及压力回归，不再调用生产 SOP 同步执行器 |
| CLI `serve --microduck-socket` | 当前生产宿主只装配健康查询；增加显式运动 opt-in 与无模型技能请求命令 |

## 基础修复与基线

- [ ] 验证：重新登记当前 HEAD、dirty 四类、两份锁文件哈希和本轮文件 preimage；验收为用户改动与 index 原有内容保持，失败现场可恢复。
- [ ] 验证：原 `microduck_health` 和 `microduck_action_recovery` 在统一 Linux 镜像非零执行；单技能来源不再静默加载空集合。
- [ ] 验证：运动装配经 durable GraphRunner 真正交换协议；缺物理身份、缺原快照和非法输入均零 socket I/O。
- [ ] 验证：ACK 丢失和 Prepared 强杀后重开零重发；夹具必须真实声明 local_work/completion/query，不提升未知保证。
- [ ] 验证：所有有界等待的模拟服务在超时及失败后 abort 并 join，资源许可与后台任务沉降；不通过提高超时掩盖任务泄漏。
- [ ] 验证：规范化端点的物理身份与 daemon session 分别记录；端点哈希不作为真机设备或校准身份认证。
- [ ] 实现与验证：同一设备的健康端点与 agent 端点由宿主显式绑定并关联设备/session 证据；不能靠不同 socket 名称推断同设备，也不能把 session 当物理资源身份。
- [x] 实现与验证：技能加载器允许并严格校验 number 的 minimum/maximum，运行前检查所有 invocation，运动资产声明原 ±0.25 限值；上限、下限、边界、非法 schema 与“末项非法导致全部叶子零执行”通过本轮目标及集成测试，证据见推进记录。仅 TARGETED_VERIFIED。
- [x] 实现与验证：`Tool::validate_arguments` 在共享 PolicyGate 进入确认及副作用窗口前执行，技能复用同一参数校验；非法输入记为拒绝，零工具预算申请且无 Uncertain。参数检查不授予权限，执行仍复验；完整 runtime robot 库、相关集成、消费者编译及严格 Clippy 通过。仅 TARGETED_VERIFIED。

## 执行链与取消收敛

2026-11-21 实测补充：`embodied_concurrency_contract` 九项在 Windows 和统一 Linux 镜像均实际执行通过，无 ignored；不覆盖下列压力回归失败。连续请求矩阵保持每项两阶段各五十轮，串行失败停止已通过，分支取消和工具争用在组合及单跑中仍触发 WAL 软限。详见本轮具身/预约压力证据；不能以九项通过覆盖全局失败。

- [ ] 修复与验证：`RuntimeServices::checkpoint_wals_guarded` 已按定向批准将既有 reserved_bytes 纳入触发压力，Windows/Linux 原五项检查点回归通过；原全 workflow 仍为 6 passed / 3 failed / 2 ignored，触发修复不能覆盖持续写入与竞争失败。保持原额度、页约束及 100 轮压力；新写锁竞争反例仍失败，50ms 有界等待候选待独立审批和全组复验。
- [ ] 修复与验证：终态投影排队时继承原有准入许可且不占 TaskBudget.active_work，避免原任务已结束后重新申请恢复工作。真实短反例已在诊断槽占用/原工作完成窗口复现缺许可，原请求尚未超时；原准入修复提案待独立审批。ECC、失败/恢复、Full/Closed、取消、恢复与关闭继续验证；不新建默认预算。

2026-11-21 续接审查：终态反例改为关闭前查询 durable row，各有界等待出错后先解除故障屏障、释放 provider 和诊断槽并执行 shutdown，再报告失败。修正后的同一全名在 Windows/Linux 仍各实际执行一项并复现缺原许可，不能勾选上述修复。写锁反例的 PASSIVE 观察者会竞争检查点锁，SQLite 不为该锁竞争调用 busy handler；该夹具不能独自证明 50ms 候选有效，后续须核对同步机制并保留原 100 轮压力和锁等待上界。两项生产提案仍未批准，预约触发之外的生产路径保持原状。

- [ ] 实现：`SkillRunTool` 的原 scope 解析接通全部生产调用者；验证缺 owner、control、父 graph、原工具 profile 或快照均拒绝，不能读取新配置或新建预算代替。
- [ ] 验证：所有子步骤共享原 TaskBudget 的调用计数、输出预算、期限和恢复预留；多技能、多步骤、确认及续跑均不能重新充值。
- [ ] 实现：冻结计划、参数、模板指纹、技能序号和步骤位置保存到 checkpoint；更新 SKILL.md 后等待中的任务仍执行原计划。
- [ ] 验证：稳定子步骤身份保持既有存储所有权格式，碰撞、参数变化、跨 request/owner/trace 的重放都被拒绝。
- [ ] 实现：子步骤 `ConfirmationRequired` 保留原 run_id/action/reason，经工具注册、kernel、graph、Agent、facade 和 HTTP 原样结构化传递，不转换为 failed_before_effect 普通文字。
- [ ] 实现：子步骤 `RecoveryRequired` 保留原不确定记录及父子关系；父任务呈现待恢复，不丢失真实子动作。
- [ ] 实现：确认完成后的父技能续跑从原子步骤继续；前面已提交结果重放，后面未开始步骤不提前执行，provider 不用于模拟续跑。
- [ ] 实现：拒绝确认、取消等待确认和恢复拒绝均完成原记录终结与审计；不能回到新随机身份重试。
- [ ] 实现：`SopEngine` 同步执行、`dispatch_skill_sequence` 和 `run_sequence_step` 转为同一受信技能步骤派发；保留失败语义，删除无执行器假成功及生产直 kernel 入口。
- [ ] 验证：普通动作未决时同设备写入继续阻断；只读观测不占写槽；builtin 停止有独立有界许可，外部工具不能靠 safety_action 获取该许可。
- [ ] 验证：停止记录的提交、释放、恢复和取消不覆盖原运动未决身份；同时未决普通动作与停止各自受保护。
- [ ] 验证：父任务取消时子步骤进入原取消链，迟到结果不能覆盖 Cancelling/Cancelled/RecoveryRequired；durable 事件和工作释放都被等待。
- [ ] 验证：`failure_terminal_revoke`、`resource_settlement`、`facade_estop_under_load`、关闭排空与连续取消原测试联合通过，不能只独立运行新技能用例。
- [ ] 静态审查：生产 SOP/技能不存在默认预算、当前快照替代、随机身份 fallback 或直 kernel 执行；依赖方向、锁顺序、Weak ownership 与单 facade 装配保持一致。

## 技能、反馈与无模型闭环

- [ ] 实现：`CommandRequest.skill_invocations: Option<Vec<SkillInvocation>>`，明确 None、Some([])、未知字段、纯说明文字与媒体混合的契约；显式技能存在时文字不参与模型解释。
- [ ] 实现：请求持久化、idempotency 碰撞比较、恢复读取、备份及所有 Rust 构造者同步携带显式技能；同 ID 不同技能或参数返回冲突，不复用旧结果。
- [ ] 实现：Agent 复用原预算、context、工具派发、checkpoint 和终结/ACK 的无模型分支；不另建 provider→tool 循环或确定性 provider 假装零调用。
- [ ] 验证：实际 provider 调用计数为零，包括工具选择、最终报告和 reflection；错误、确认、取消及重启路径也不得调用模型补流程。
- [ ] 实现：CLI `claw skill run <name> --args <JSON>` 复用 facade 或既有宿主请求；提供稳定请求身份、状态、确认/取消/ACK 与结构化错误，不能绕过 owner。
- [ ] 实现：HTTP 与私有 socket 透传同一显式技能请求；保留 HostRequest 版本兼容、principal/peer 验证、请求帧、总期限和原去重语义。
- [ ] 实现：宿主离线准入识别显式技能，而不是只匹配 `microduck health` 字符串；无模型不代表诊断 profile 可以执行运动。
- [ ] 实现：`serve` 增加运动 opt-in，默认仍只读；装配选择现有 `start_with_microduck_motion`，不注册隐藏运动工具或自动授予新权限。
- [ ] 实现：模型 `skill_run` 与显式技能共用有限固定步骤派发；完整请求在首个 I/O 前检查未知/指导型技能、参数、允许工具和原 profile 可见性。
- [ ] 实现与验证：invocation/步骤/参数与冻结计划的数量、深度和真实序列化字节受原任务及 checkpoint 预算限制；在构造大集合或开始动作前拒绝超限，不把引用计作零成本。
- [ ] 验证：声明输入与 prior StepField 的失败传播正确；缺字段、错误 JSON pointer、错误结果、被裁剪结果均明确拒绝，不能使用空值或模型编造字段。
- [ ] 实现：`agent.skill_guidance=structured|concise` 只改变提示投影，并接通配置序列化、patch、controller 指纹和 lease 快照；两种模式执行与权限结果等价。
- [ ] 实现：健康判据检查实际字段、来源和新鲜度；健康查询成功不等于运动能力可用。
- [ ] 实现：生产运动返回匹配的应用记录和新鲜观测证据，而不是仅 `intent_held_until_deadline`；缺证据继续 Unknown，query=None 保持真实能力。
- [ ] 验证：请求接受、应用写入、后续观测与物理目标各有证据层级；错 action/session/sequence、旧观测、仅 ACK、限速和 daemon 重启不能提升保证。
- [ ] 实现：停止报告区分接受、速度意图清除和安全状态观测；ACK 丢失不自动重发，停止预算或耐久存储不足明确失败。
- [ ] 实现：有限目标判据由受信代码消费观测事实；自由目标没有判据时目标为未知，StepsFinished 不表示物理目标达到。
- [ ] 实现：技能失败结果保留结构化 ToolOutput/is_error；明确 execution state、skill outcome 和 physical target status，不能将失败报告当作工具成功证明。
- [ ] 实现与验证：现有 ECC/environment verdict 只接受匹配的真实证据，检查 DEVICE_ACK、TOOL_RETURN 与目标判据的区别；技能失败、Unknown 和只接受 ACK 不能被提升为物理目标成功或自动学习依据。
- [ ] 验证：在原最多两次 provider 预算内完成模型选技能和结果读取；无模型结果报告确定性产生，不增加 reflection/model 路由。
- [ ] 集成验收：串行完成巡检、受限运动、动作后观测、停止和结果报告；同一套用例同时检查确认、取消、原 run 恢复及资源耗尽。

## 持久媒体完整链路

- [ ] 实现：`ExecutionResult.output`、`ToolActionRecord.output`、`GraphOutcome::Recovered` 统一为 ToolOutput；修改 registry、kernel、graph、恢复、Agent、日志与全部消费者，文字仅来自 text_projection。
- [ ] 实现：`Message.content` 持久文字/工具结果类型保留 tool_call_id、is_error 和媒体引用；不使用 String 旁路或伪造最后一条 User 消息。
- [ ] 实现：宿主签发 MediaRef，记录 ID、MIME、长度、SHA-256；来源/run/action/session/observation 在对应可信记录中关联，外部路径与自签引用拒绝。
- [ ] 实现：RuntimeServices 装配唯一 MediaStore；不新增每个 Agent 的媒体缓存或第二持久事实源。
- [ ] 实现：Binary 由宿主在检查字节及 MIME 后存储并转换为引用；输入和工具输出的归属分别检查，不能借同名内容越权读取。
- [ ] 实现与验证：源端输出有界压缩帧，默认低细节，按需请求更高细节；不支持格式或无法满足字节限值明确失败，首轮不添加主运行时图像转码依赖。
- [ ] 实现：用户 input_parts 保持请求语义，但内部存储改为有界引用；去重核对媒体内容身份，不在请求/历史/checkpoint 重复保存 Base64。
- [ ] 实现：McpContent 正确解析 mimeType、Base64、内容类型与顺序；McpToolAdapter 不再 filter_map(text) 丢弃图片或错误内容。
- [ ] 验证：MCP 无效 MIME/Base64、混合多内容、isError、空内容、未知内容及 4 MiB 限制分别覆盖；解码前后与聚合 payload 都受原预算约束。
- [ ] 实现：新增观测工具的 capability、risk、来源、物理绑定和 local_work 由宿主核实；不能把全部 MCP 工具标为只读、完成或可重试。
- [ ] 实现：从持久 Message 临时生成 ProviderMessage，关联工具来源；provider 投影不写回用户历史，也不参与最新用户请求查找。
- [ ] 实现：Anthropic 原生 tool_result 中携带合法媒体内容；多工具结果、错误结果和确认后恢复的关联一致。
- [ ] 实现：OpenAI Chat 使用关联工具来源的独立观察消息；工具结果与观察投影原子保留，不假造用户指令。
- [ ] 实现：Responses 实验桥支持合法 input_image 和 function_call_output 组合，保留调用关联、工具别名和错误；不将实验桥声明为生产训练框架。
- [ ] 实现：HostProvider 的视觉能力只在完整宿主/网关桥接通并验证后声明；text-only 模型收到必需图片明确 Unavailable，不能静默丢图。
- [ ] 验证：单项/总输出 256 KiB、checkpoint/模型桥帧 256 KiB、MCP 4 MiB 与请求媒体限值分别检查真实 JSON、编码和引用解析开销。
- [ ] 实现：最多 8 个媒体引用的工作窗口与关键帧保留，保护 latest request、pinned 和 Assistant/Tool 原子组；不得拆散工具结果与关联图片。
- [ ] 验证：通过真实 kernel/graph 测多媒体工具结果、多工具轮次、确认等待和 context 裁剪；不能只测试 standalone adapter。
- [ ] 验证：重启重放原媒体与结果，不重拍、不重执行动作；缺失、损坏、过期或错误 owner 媒体不能形成成功恢复。
- [ ] 清理：新全链路通过后删除媒体旁路、String-only 重复结果及过期兼容路径，并同步消费者和历史格式迁移。

## 存储、记忆与一次迁移

- [ ] 实现：图数据库内联不超过 64 KiB 的媒体，更大对象进入同一受管数据根；规范化路径、受管临时文件与发布名不接受外部拼接。
- [ ] 实现：graph 与媒体共享原 128 MiB 配额，文件媒体子上限 32 MiB；新增 StorageClass/实际路径计量，不重复计费，不削减 1 GiB 总预算和恢复/WAL/备份预留。
- [ ] 实现：预约、写临时文件、校验、sync、原子发布，再在图事务提交引用及动作结果；文件发布后的事务失败留下可识别孤儿。
- [ ] 验证：逐个文件/数据库提交边界注入崩溃；重启不得出现已提交结果缺媒体，不用创建空库或旧执行器回退“修复”。
- [ ] 实现：媒体保护引用绑定当前任务、Prepared/Uncertain 动作、收藏与有效恢复证据；ACK、取消和终结后的释放各有准确条件。
- [ ] 实现：按事件及容量触发 GC，90% 高水位、75% 目标低水位，复用维护 worker；无引用对象和结束后的低优先软存档先回收。
- [ ] 验证：保护内容占满或 SQLite 页不缩小时，GC 明确报告未达目标并拒绝新增；不强删、不在活跃任务内进行无预约大型压缩。
- [ ] 实现：备份持 live 引用保护，复制独立媒体副本并核验 SHA-256，完整数据库/媒体/manifest 发布后释放保护；不以 hardlink 代替副本。
- [ ] 验证：备份与 GC 并发、复制失败、满盘、额度预约失败和恢复缺文件，均保留原可恢复数据与结构化原因。
- [ ] 实现：记忆复用 FTS5/bm25、MemoryRouter 和维护 worker，存摘要、来源、媒体引用与有界标签；不新增向量库。
- [ ] 验证：失败经验默认为待审候选，未经批准不改变 skill、prompt、策略或模型路由；从不确定动作不得推导成功经验。
- [ ] 实现：候选最终格式冻结为 graph v2、AgentCheckpoint v5、ledger v3，一次迁移；中间批次用隔离新库或旧库副本，不提前切换真实数据。
- [ ] 实现：迁移停止/排空、独占写锁、preimage、转换、数据库检查、引用校验、重启验证及切换；明确旧普通/停止许可快照的兼容规则。
- [ ] 验证：旧记录缺原预算、owner、快照或动作上下文进入 RecoveryRequired，不能按当前配置补出执行许可。
- [ ] 实现：迁移失败保留原件、候选与只读诊断，提供恢复方法；不静默删除现场、创建空库或回退旧执行链。
- [ ] 验证：原第 96 请求存储累积/取消失败通过同输入复现、修复并联合回归；不延长超时、忽略用例或只跑一次独立成功结果。

## 调试接口与诊断契约

本节每项是上述功能对应的只读诊断或测试机制，不建立特权执行入口。优先扩展 RuntimeProjectionService、现有 runtime/run 快照与事件；是否需要新的 HTTP 路径，应由已冻结的数据契约决定，不能为每个字段新增 endpoint。CLI 使用一个 debug 命令族消费相同投影。故障注入只在测试或明确隔离的离线验证进程启用。

| 诊断对象 | 必需内容 | 共享来源与验收 |
| --- | --- | --- |
| Runtime 能力 | feature/profile、技能可执行性、工具来源/capability、Unavailable 原因、快照身份 | controller lease、registry、skill loader；声明与真实装配一致 |
| Skill 计划 | 输入 schema、固定步骤、绑定来源、判据、计划/模板指纹 | 冻结 SkillTemplate；检查或预览不得 provider/工具 I/O |
| Run 时间线 | 原 owner、父子 run/action、技能位置、等待原因、checkpoint phase、终结与 ACK | controls 和 durable graph/ledger；同 principal、同序号范围 |
| 预算与取消 | 原期限、普通/恢复余额、实际 provider/tools/output/retained、取消与工作沉降 | TaskBudget、admission、OS/profile；读诊断不充值或消费动作许可 |
| Microduck 反馈 | 端点绑定、session/action/observation、请求/应用/观测各层证据、未知原因 | 真实设备协议与动作记录；不包含 lease secret，不把 fake 当真机 |
| 物理隔离 | 普通写槽、停止槽、未决动作、停止是否确认、允许读取/写入原因 | 同一 PhysicalResource；只读，不提供强制清除或重发 |
| 媒体 | ID/MIME/长度/hash、归属、完整性、引用保护/窗口、缺失原因 | MediaStore 与 durable 引用；默认不导出原图/Base64/任意路径 |
| 存储与恢复 | DB/WAL/media/backup/log 实际占用、预约、GC 结果、迁移与 reconciliation 状态 | 既有 StorageStatus/backup/ledger；缺测量返回 unavailable/None |
| 日志与证据 | 时间、run/action、阶段、结构化错误、日志丢失、候选输入摘要 | RuntimeLogManager、事件和证据文件；有界并去除秘密，不复制用户全文 |

- [ ] 实现：技能目录只读投影区分 guidance/executable/unavailable，返回参数和判据、加载诊断与宿主核实的能力；不能将存在 SKILL.md 等同可执行。
- [ ] 实现：工具目录投影显示当前 lease 的可见性与执行所需能力、来源、恢复保证和限制；profile 可见性与安全授权分开展示。
- [ ] 实现：固定计划预览复用生产参数绑定与校验；无 I/O、无 provider、无新预算，缺 prior 结果的动态字段明确待解析。
- [ ] 实现：运行诊断显示原父子身份、原冻结指纹、技能及步骤位置；活跃任务读取原 lease，不能以 current_snapshot 伪装原计划。
- [ ] 实现：等待确认/恢复的诊断返回真正子步骤 run_id、action_id、原因与原 sequence；客户端操作只能经现有 confirm/cancel。
- [ ] 实现：RunSnapshot 与 RuntimeEventKind 携带必要的分层结果及证据引用；保持 durable 写入与事件投影顺序，不只写临时日志。
- [ ] 实现：有界时间线查询和 SSE 断流重同步能读到父子步骤与媒体事件，继承原事件页的行数、字节和 owner 限制。
- [ ] 实现：读取原 TaskBudget 的真实用量/期限/恢复预留及 admission 状态；不可由诊断接口重置预算、刷新期限或建立第二计数器。
- [ ] 实现：取消/关闭诊断展示 active work、待沉降任务和 durability 等待状态；已取消但未排空不能显示资源已经释放。
- [ ] 实现：物理许可诊断只暴露本 owner 可见的普通/停止未决状态与隔离原因；没有 force-clear、自动 resend 或“ACK 代替安全状态”的操作。
- [ ] 实现：Microduck 分层证据投影记录真实 action/session/sequence、新鲜度、cap/limited_by 与未知原因，明确 fake/真机证据来源。
- [ ] 实现：媒体元数据/完整性诊断复用 MediaStore，有界检查且不默认展开媒体内容；缺失/损坏/错误 owner 的读取被拒绝或明确错误。
- [ ] 实现：联合存储诊断包括图/媒体、内联/文件、保护引用、GC 回收与未达水位原因；物理占用和逻辑删除分别报告。
- [ ] 实现：备份/迁移诊断显示格式、数据库和媒体摘要、保护状态、reconciliation 原因及回滚 preimage；不允许从诊断接口修改 SQL 或 reconciliation 文件。
- [ ] 实现：运行关联日志读取与证据摘要导出按已有身份、有界页和内容保护规则实现；不得暴露 provider key、daemon lease、完整 prompt 或其他 owner 数据。
- [ ] 实现：资源统计逐项接入真实来源，缺失时返回 None/Unavailable；不能填充 RuntimeDiagnostics.metrics 的固定值。累计、单任务、窗口和冷/热缓存口径明确。
- [ ] 实现：诊断的主动 provider/device 探测明确可选并有界；默认快照读取不启动任务、拍照、动作或隐式模型调用，无模型计数不被探测伪装。
- [ ] 实现：CLI debug 命令族消费上述同一投影，支持有界结构化输出、明确错误及退出码；不直接访问核心数据库或执行叶子工具。
- [ ] 实现：私有 socket/HTTP 调试扩展同步类型、参数解析、身份、响应上限及网关测试；新字段版本兼容，不扩大控制 socket 可接受操作。
- [ ] 验证：调试的跨 owner 读取、非法游标、聚合超限、SSE 背压、并发写入与取消不影响原任务、权限和预算；不写第二审计/状态库。
- [ ] 验证：诊断读取与“只重放已保存证据”不产生新观测或新动作；检查恢复失败的只读行为，不用重新执行来补缺证据。
- [ ] 实现与验证：测试专用故障注入覆盖持久失败、发送后丢 ACK、Prepared 强杀、迟到结果、session 更换、媒体存储与备份/GC 边界；生产 CLI/HTTP 不暴露注入开关。
- [ ] 验证：真实失败种子、夹具、阶段、run/action/session/sequence、退出码及日志哈希可由测试复现；诊断投影与持久事实逐字段一致。

## 历史清理与集成收口

2026-11-21 文档核对：L3 表与历史静态/自证口径已修正；interface 账本新增锁文件历史说明，integrated 账本补登已有 Windows r2 691 项复验；Microduck README 改用统一镜像的 `--rm --network none` 自检并实际执行通过。当时 Docker 只有统一镜像，无容器、卷和构建缓存；VHDX 当时未压缩。当前实施与失败结果统一登记在本节的 Docker 验收证据，避免重复累计。

- [ ] 清理前核对：每个旧源码入口、脚本和构建文件列精确路径、调用者、配置/动态引用、生成来源、恢复方式和删除前行为；不凭文件名或旧日期删除。
- [ ] 清理：统一执行链验证后删除 SOP 直 kernel、默认预算/随机身份 fallback、无执行器假成功及对应过时测试夹具，保留非持久兼容入口的真实限制。
- [ ] 清理：媒体迁移验证后删除 String-only 结果旁路和假用户观察消息；工具错误、原子消息组及原请求输入语义继续保留。
- [x] Docker 构建入口收敛：唯一配方为 docker/verify.Dockerfile；CI 和当前 DEV/Microduck README 已迁移，两份旧 Dockerfile 在真实双架构验收后删除。原内容与精确调用依据合并保留于统一镜像证据的 retired-dockerfiles.json，不增设兼容脚本或重复安装层。
- [ ] 验证：镜像钉值、L0 gate.ps1/gate.sh、quality-check -InContainer、xtask shell-static 和硬件隔离契约一致；无 Docker 时显式 NotRun，不回退伪通过。
- [x] 统一镜像工具补齐：rg、cargo-audit、Node/npm 离线缓存、两版门禁 Python 与现代 GLib/GTK/WebKit 已安装；原生 workspace check/Clippy、GUI 五门及离线 RustSec 审计实际通过。GUI 的在线 npm audit 和全部 required 门仍须独立验收，不从工具在位推断发布资格。证据见 [统一镜像记录](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261121-unified-image/report.md)。
- [x] Docker 逻辑清理：已验证统一镜像替换旧镜像，删除无消费者的旧 ID 与本轮 candidate 标签，本轮 BuildKit 缓存回收 11.61 GB。统一镜像与同一个受管 Cargo 缓存保留；测试容器均已按 --rm 退役。VHDX 物理回收单独计量。
- [x] Windows Docker VHDX 物理压缩：已定位 D:/Docker/wsl/disk/docker_data.vhdx、正常停止并独占维护，DiskPart 压缩和分离均成功，Desktop 已恢复，原镜像契约 rc=0。压缩瞬间释放17,388,535,808 B（约16.19 GiB）；恢复自检后净减少17,354,981,376 B（约16.16 GiB）。一个镜像、零容器/卷/构建缓存，radxa-build 未操作；原输出与两种计量口径并入统一镜像记录，不重复压缩或建整盘备份。
- [ ] 归属：本任务十个既有新文件已纳入版本控制，八个已审阅门禁/Docker 暂存版本及两份 Dockerfile 退役已收拢；AM/AD 为零，严格 workspace inventory 18包通过。范围外原 index 与 tracked 差异保持，不通过 gitignore 隐藏源码；剩余75个 untracked 均属另一 Agent 的 deploy/，由其负责人独立归属，不纳入来源不明板端数据。完整输入冻结与发布资格继续待验收，精确范围及安全清理证据复用统一镜像记录。
- [ ] 文档：更新 README/DEV/架构/QUALITY_GATES/STATUS/SECURITY 与实际入口和保证一致；历史审计带日期，不用静态测试数量长期冒充当前证据。
- [ ] 文档核对：QUALITY_GATES 的 L3 及静态/自证历史口径已于 2026-11-21 修正；继续逐项核对其他文档与当前源码、实测及历史记录的时效，不能以本次修正覆盖完整事实审查。
- [ ] 验证：部署包真实重打包、manifest 未覆盖文件拒绝和 FILE-COUNT 溢出结构化错误原回归继续通过；原批准修复与本轮变更分别登记。
- [ ] 测量：aarch64 产物、依赖、RSS、线程、provider/tool 调用、payload、序列化、SQLite/WAL、媒体和备份占用实际登记；纯文字路径与视觉增量分别比较。
- [ ] 测量：保留静态层≤2秒、自证层≤8秒；预热一次与三次实测中位数，冷/热分开，全路径约8.5秒只登记实际值。
- [ ] 体积门收口：历史隔离 r23 的 AArch64 `bin/claw` 为 6,972,064 B。11 月 27 日独立 profile 对照在旧 Rust 输入上验证 embedded-release 依赖 `opt-level=z`，原脚本产物为 x86_64 8,027,112 B、AArch64 6,565,680 B，两架构装载与 probe 对拍通过后提交 `d669616`；普通 release O3 保持。两者仍超过 5 MiB（5,242,880 B），8 MiB 实验通过不能替代；AArch64 QEMU 版本/探测中位数分别增加 7.84/2.19 ms。以上不是后续 Rust 修复的当前产物或 RSS 证据，继续按新输入重建和计量，不以再次 strip 或历史实验结论覆盖。
- [ ] 验证：完成 fmt、严格 clippy、workspace check/test、Linux 专项与全部适用 required stage；GUI 产品功能不扩展，但公共 API 消费者和原门必须实际运行。
- [ ] 验证：robot、headless、linux-embedded 的条件编译和相关专项分别实际执行并登记非零计数，普通 workspace 默认 feature 的成功不能覆盖缺失 feature 路径。
- [ ] 证据：最终同 HEAD、同 dirty 差异、锁文件、工具链、feature/profile、夹具、产物和日志哈希登记；保留所有原始失败、未运行及外部限制。
- [ ] 发布资格：只有干净树、所有 required 门及适用原生/人工证据匹配才可 VERIFIED；dirty 候选局部通过仅 TARGETED_VERIFIED，不能自动提交制造干净树。

## 每批验证入口

2026-11-21 测试框架收敛：补齐媒体批量入口，本地完整门及 CI 合并 execution/skills/media/storage 的兼容目标；独立阶段与逐目标明细保留。恢复/安全专项复用现有执行证据解析器，删除两份重复 awk 计数实现；批量 Cargo 收齐失败。新增父测试汇总缺失与同计数子进程的失败反例及完整输出成功对照。删除仅验证自写 MockMemory 的 e2e 测试与替身，把更新/检索契约合入真实 SQLite 集成目标。框架自测、Linux 实际结果及剩余失败继续登记在既有统一镜像证据目录，完整候选仍 UNVERIFIED。

- [x] 专项执行精度：纯库批次只执行全部明确必需用例，混合批次及 workspace 保持完整范围；媒体专项实际通过，不覆盖原整库关闭失败。自测的合成日志随隔离夹具退出清理，公共日志目录未增长。
- [x] 已证明冗余项清理：删去仅测试旧模拟实现的环境/密钥列表、重复构造与关闭烟雾测试；文件树创建断言并入已有真实刷新用例，任务池关闭复用既有排队取消用例，增加零派发与线程收尾断言，通知替换忙等。保留共享断言入口、跨进程 helper、真实密钥环和软件能力反例。路径、前像、恢复来源与逐项裁决见统一镜像证据的 test-cleanup-scope.json、test-source-audit.json。
- [x] 原关闭失败回归修正（2026-11-21）：故障脚本覆盖 event/agent 两个 supervisor 的补偿失败，等待两者收尾与 diagnostic 许可归还后恢复存储；保留 durable Accepted、Quiescing、原 100ms shutdown 和重开 Failed 断言。Windows/Linux 各四项关闭回归通过；同一输入的 Linux 完整 runtime 库 729/0/0 通过。仅修改测试前提与同步，未改生产关闭路径；未声称已捕获历史偶发 Busy 的真实许可持有者。

- [ ] 测试精度收口：继续逐项检查断言是否触达产品、期望值是否独立、故障是否实际发生，以及平台/feature/环境跳过归属；入口与代表性测试审查不证明全部用例已逐个审完。2026-11-21 的两个 ignored 和急停失败是历史状态；当前工作流已全部执行通过，满载原组合间歇失败仍按“当前收口状态”保留，不能删除或放宽断言。

2026-11-20 更新：结构化子步骤确认已贯通，Windows scope 九项及 Linux 共享 skills 三目标十五项主套件验证通过；批准后原子动作只执行一次，拒绝及等待取消核对父子持久终结，普通并发上限为一仍可执行技能。CLI/TUI/Tauri 的新错误类型消费者已适配，全工作区严格 Clippy 通过。仅覆盖这些目标，不勾选包含尚未实现恢复、重启、迟到结果或完整无模型链路的整项 TODO。

2026-11-20：这三个原 ignored 反例已实际执行。前两项转入 facade 的私有钩子库测试，保留原名并删除集成 panic 占位；第三项移除 ignore，副作用和恢复登记断言完整保留。内部库与集成目标都已加入默认测试门。其他 ignored 能力反例已重新枚举，仍须逐项复验；不能以这三项的通过覆盖全部并发/恢复缺口。当前实现与失败证据见 [本轮执行记录](D:/Destop/test/fsq-claw/.sisyphus/evidence/microduck-integrated-20261119/report.md)。

先执行受影响目标，再按批次边界扩大；新故障导致修复后复验相关命令，不无理由重复全套长测。

```text
cargo test --locked -p claw-tools --features robot skill_loader
cargo test --locked -p claw-tools --features robot microduck
cargo test --locked -p claw-runtime --features robot --lib skill_run
cargo test --locked -p claw-runtime --features robot --test skill_scope --test microduck_health --test microduck_action_recovery
cargo test --locked -p claw-runtime --features robot --test facade_skill_sequence --test concurrent_workflow_matrix --test embodied_concurrency_contract
cargo test --locked -p claw-runtime --features robot --test execution_recovery_contract --test resource_settlement --test facade_estop_under_load --test failure_terminal_revoke
cargo test --locked -p claw-runtime --features robot --test storage_reservation_accumulation --test storage_growth --test storage_acceptance
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo check --locked --workspace --all-targets
cargo test --locked --workspace
pwsh -NoProfile -File scripts/quality-check.ps1 -Stage all -StrictGitState
```

上述是验证计划，不表示已运行。Unix 专项在 `fsq-claw-verify:20261119` 内实际非零执行，源码只读、`--rm --network none`、日志与缓存使用受管工作区挂载。新媒体测试、迁移崩溃测试及诊断契约测试随对应实现增加并登记命令；不能编造不存在的测试目标已经通过。

执行顺序：基础修复和参数契约；原步骤中断/续跑及 SOP 收敛；显式技能请求和反馈判据；结构化媒体；联合存储和一次迁移；精确清理与全门。调试投影和故障验证随每个功能同时交付，不能留到演示完成以后再补。

当前进度与日志登记在 [.sisyphus/evidence/microduck-interface-todo-20261119](D:/Destop/test/fsq-claw/.sisyphus/evidence/microduck-interface-todo-20261119/report.md)。整套候选仍 UNVERIFIED。

## 2026-11-20 继续实施状态

显式技能、原 scope/冻结计划、CLI/宿主透传、SOP 收敛和输入 envelope v3 已接通；新增核心复验和发现的问题见 [实施记录](D:/Destop/test/fsq-claw/.sisyphus/evidence/microduck-integrated-20261119/report.md)。graph 当前目标 v2、AgentCheckpoint v5；输入 envelope v3 不代表完整 storage ledger v3 或一次迁移已验收。

- [x] 修复并用内部故障钩子执行 `failed_write_pause_keeps_single_persisted_terminal` 与 `failed_commit_then_old_worker_resume_commits_nothing`，移除不可执行的占位，不扩展生产故障注入接口。
- [x] 执行 `injected_unterminable_task_is_isolated_without_side_effect_growth`：原不确定动作及唯一副作用保留，无关请求可 ACK；默认门必须执行该用例。
- [x] 统一 ACK/GC 的 graph 身份、终态步骤与 FailedBeforeEffect 判定；Prepared/Uncertain/缺失记录继续拒绝，分批 GC 保留持久 fence。
- [x] 缺原预算时持久化 ContextRecoveryRequired；零 provider，无新 control，无虚构动作。快照/ownership 和完整旧库迁移验收继续属于原未勾选事项。
- [x] 新增实测 WAL 检查点及活跃 reader 延后回归；不放宽页/空间预算，重新测量实际 WAL/main growth。
- [ ] 收齐独立 execution/backup 锁后的 Windows 全库复验、Linux 输入稳定测试门，以及其余并发、关闭和恢复反例。首轮全库 3 个失败必须由对应修复和同目标复验解决。
- [ ] 完成原列表中的媒体、诊断、反馈判据、skill_guidance、迁移、profile/资源与清理事项；本节不能替代它们的实现和跨层验收。

所有完整批次仍待集成与全门验收，候选 UNVERIFIED。旧失败和过程输入持续保留；未提交、推送、迁移真实库或执行真机。
## 2026-11-20 媒体及反馈实施补充

本轮已接通 ToolOutput/MessageContent、MCP原生媒体、持久MediaRef/MediaStore、文件备份/恢复与保守GC、取消后重开零重拍、八引用与真实编码帧预算。Microduck实际内置工具已核验fake写记录和新观测，停止同调用读guard；共享设备绑定，不将其当作真机校准。嵌套确认在resume投影时持久保留child run，锁顺序问题已用实际两级确认运动回归复验。

- [x] 内置运动工具经过facade、两次实际审批、一次动作、匹配fake写记录和新观测；原模型调用数零，物理目标unknown。
- [x] 新MCP及provider结果保留顺序/isError/调用身份，多工具图片不拆散原子工具组；Responses桥离线20用例通过。
- [x] 新媒体单事务动作引用校验、发布后取消、重开不重拍、错误owner/缺失/损坏及编码窗口目标回归执行；细节和失败链见实施记录。
- [ ] 用户input_parts已接入宿主引用、原输入去重、历史/checkpoint及重开投影；继续补齐旧图片迁移、存储失败/崩溃边界、GC水位及备份保留验收。
- [ ] skill_guidance、统一只读调试/计划预览/预算和许可诊断、其余ignored并发能力反例、原生/包体/资源测量及最终全门未完成。

历史Linux全库707项的11失败已由后续冻结全库复验解决（证据见实施记录）；该结果不覆盖后续用户图片和诊断变更，新的全库及required输入稳定证据继续登记。候选dirty，未提交/推送/迁移真实库，继续UNVERIFIED。

## 2026-11-20 存储、用户图片与维护继续收敛

- [x] 媒体GC持有图操作锁时不等待内存写锁；锁被请求占用则立即busy并释放图锁。目标回归验证写槽占用、后续获取图锁及回收继续执行。
- [x] 最新用户请求的所有图片必须容纳；按实际Base64与JSON增量计算帧，边界恰好通过、少1字节拒绝、失败预约归零，较早用户图片可按工作窗口省略。
- [x] 同一GC有界回收无引用的宿主正式/临时媒体文件；保护历史、请求、graph/step/action和checkpoint引用，未知文件及符号链接保持。回收字节按实际删除计数，重复回收为零。
- [x] 用户图片和孤儿回收回归加入现有required-case清单，门禁契约测试验证不能遗失这些用例。
- [ ] 新增只读实际StorageStatus及维护上次媒体报告/时间；媒体busy与有界扫描延后参与整体维护状态。目标媒体回归通过，完整消费者静态检查、scope和Linux全库尚待收齐。
- [ ] 原第94请求终态超时仍保留为间歇失败。原临时磁盘路径复验100/100通过，未确定独立根因；测试失败现在保留run/budget/维护计数与临时库。两次改变磁盘路径的复验仅为诊断，不当作原场景通过证据。

这些目标不能替代完整迁移、GC水位、备份/崩溃验收、物理许可诊断、其余并发反例、所有feature/profile/包与完整门。该批次当时 Docker 为唯一镜像、零容器/卷/cache；当前磁盘维护结果见本清单的 Docker 收口条目。

## 2026-11-21 原子尾部分配与组合验证

获批的原子尾部分配已接通三个恢复写入者，原共享额度、owner/receipt、错误分类和未决动作不重发保持。Windows reader 原反例在只有尾部分配时仍失败，按既有相同前像授权继续 SHM 单次原生回调修复；组合检查点、备份、受管 VFS、具身目标和两平台原 100 请求存储压力通过。完整工作流各 9 passed / 0 failed / 2 ignored。结果及旧失败保留于 [组合验证记录](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261121-tail-allocation-followup/report.md)，候选继续 UNVERIFIED。

- [x] 旧无 owner 入口已由获批 r3 的 `start_tool` 与原请求/lease/profile/TaskBudget 替代，四个旁路生产调用归零。旧三次失败仍是修复基线；原六个普通准入占满、八轮一秒停止已通过。当前集成验收与其余限制见下方人工工具状态，不能以此勾选覆盖完整门。
- [x] Linux GUI 原生环境缺口已修复：现代 Debian 库满足 GLib 2.70+，部署另用隔离 glibc 2.31 SDK，不更改 Rust 或板端 sysroot。TUI 原 I/O 错误转换的六项编译失败同时修复；workspace check/Clippy 实际通过。全库已实际执行且仍失败；E2E 与取消审计夹具已修复并复验，急停/robot_brain、包体门与发布资格仍独立登记。
- [ ] 最终输入冻结后统一复验：本次历史 Linux workflow 期间仅改变了另一个急停目标的失败诊断，故 9/0/2 只证明当时目标行为；两个旧 ignored 的后续实际执行见当前收口条目。另一 Agent 的板端报告变化与原暂存内容保持。完整 required 门、媒体迁移/崩溃/GC 水位及 profile/包体/资源继续待办。Docker 仅有逻辑清理与数据盘路径预检证据，VHDX 尚未压缩，不能复用为物理释放验收。

## 人工工具入口当前实施与验收状态（2026-11-22）

当前仍为 UNVERIFIED。人工工具 r3 已获定向批准，指纹 `B6868CB7F873EE637C61EF17402F047A71C581E009C36AA84F8045E3251689DE`，范围和批准见 [proposal-r3.md](D:/Destop/test/fsq-claw/.sisyphus/evidence/microduck-integrated-20261119/validation/20261121-direct-tool-design/proposal-r3.md) 与 [approval.json](D:/Destop/test/fsq-claw/.sisyphus/evidence/microduck-integrated-20261119/validation/20261122-direct-tool-implementation/approval.json)。原尾部分配、Windows SHM、services 修复及另一 Agent 的 deploy/、src/host.rs、restart.rs 保持；不提交、暂存或迁移真实库。

独立清理：删除 `sandbox.rs` 的未使用 Unix CommandExt 导入，修正 `claw-sandbox/src/lib.rs` 过时的资源保证说明。两平台原测试各报告 39 passed；Windows 两项 sh 探测提前返回，不计 Unix 行为证据。最终严格 Clippy 两平台通过，完整门仍未执行。当前命令和源哈希登记在 `20261121-direct-tool-design`。

- [x] 人工单工具 `start_tool` 复用原 facade request/lease/Agent/预算，使用真实 session 与稳定 request ID；四个旧生产入口及原调用者已迁移，当前源码扫描无旧调用。
- [x] 单工具与技能互斥；参数、原 profile/快照、ActionKind 在 I/O 前验证；显式路径的选择、反思与报告 provider 计数为零。
- [x] 完整输入摘要覆盖调用 ID、工具名、参数及媒体；ACK 前后和媒体规范化后改变参数均冲突，重复原请求只重放结果。
- [x] 原请求 envelope、AgentCheckpoint 和子 graph 保存并恢复同一执行模式；未知/丢失上下文明确拒绝，不转自由对话或新默认预算。完整旧库迁移仍独立待验收。
- [x] 一席零等待停止准入已接通；原普通六席、一秒八轮、来源/能力/物理身份/profile/存储检查和未决记录不变。Linux 原满载回归通过，35.80 秒为整项测试墙钟，不是单次停止延迟。Unix + robot 的停止饱和/客户端超时回归保留并由 Linux 实际执行，Windows 不编译该用例。
- [x] 只读 `tool_outcome` 核对原 owner；持久结果元数据保留真实 metrics，输出仍唯一 ToolOutput，旧无测量结果不补零；GUI/TUI 使用原父 run 确认、取消和结果 ACK。
- [x] ExecuteTool 原步骤、下一序号预算及 Prepared 合并为同一 SQLite 事务，保留原步骤和顺序；两平台故障注入验证第一步骤、第二步骤与 Prepared INSERT 失败全部回滚。默认非 SQLite 适配器仍按原顺序写入。
- [ ] 以最终输入收齐 runtime robot、全部共享消费者、存储/取消/备份故障及完整门。已有两平台消费者通过、当前 Windows 原100请求通过、严格 runtime Clippy 与主程序集成通过；最终命令及退出码统一登记在 [r3 实施证据](D:/Destop/test/fsq-claw/.sisyphus/evidence/microduck-integrated-20261119/validation/20261122-direct-tool-implementation/)，旧输入结果不作为新输入资格。
- [ ] Linux GUI GLib 2.70+ 环境已由统一镜像验收；独立收口仍包括原组合准入慢的根因、graph ExternalInput 展平、媒体/备份/GC/迁移全验收、profile/包体/资源及完整 required 门。两个旧 ignored 的当前执行见“当前收口状态”；环境通过不覆盖这些功能缺口。
- [ ] 部署实测回归：保留四并发 hello 的503和健康查询三个429原现场。先收齐模型 socket 具体连接错误、gateway现场日志、原profile/快照与 `runtime_tasks: 1/1` 来源，再冻结共享主干修复；不直接放宽身份或额度。camera→Agent 的真实观测接口及来源/时效/媒体预算与恢复验收仍待补齐。

2026-11-22收口补充：用户已批准 `provider-response-proposal.md`（9BEA1AAD…BBAEF01）和 `audit-retirement-proposal-r10.md`（0BD54080…654E61），receipt见同目录 `approval-r31.json`。共享provider空chat/完整空stream在worker收尾后明确失败，九种空结果无额外模型调用、无Assistant/Completed；合法纯工具调用保留。原反思测试改为验证空critique错误，正常OK与禁用反思原样返回保持。两平台provider/反思各16项通过，人工工具Windows12项/Linux13项通过；Linux停止耗尽实际执行。新用例合入原required清单和框架自测。撤回GHSA的代码与JSON例外均为空，原解析和漏洞门槛不变，联网full audit为零漏洞、rc=0；不升级锁文件。

最新板端 D1 空回复仍须部署所有者按新产物复验；D3 锁现场、D4/D5 主 policy 场景、D8 重启记录与相机入口的当前状态已合并到前面的逐项表。资源采集器未更新共享 samples 的根因已定位，过程文件只读，原生 RSS 尚未取得。embedded 依赖 z 候选减 465,048 B 但 qemu probe 慢 28.79%，按契约撤销两行，未降低 5 MiB 守卫。完整 required 门、媒体/迁移/GC/备份、调度 fallback 和结构化中断继续独立收口；旧 ignored 数量不再作为当前缺口。

## 2026-11-21 停止隔离与原失败回归

- [x] 按 fingerprint `F5927F6F68F3F16333CD7A62C36D82CF3D8DDC55879153064E583D6910752283` 的定向批准修复 `execution.rs` 两处共享许可检查。未决停止阻断普通物理写入；写许可取得后、发送前仍再检查停止状态。普通未决动作与停止记录分别保留，只读观测仍可用。
- [x] 两个新增物理反例在旧实现实际失败，补丁后两平台各 26 项执行/关闭回归通过；Linux 恢复 17、健康 4、动作恢复 4、robot_brain 22 项通过。Windows 恢复 17 与 robot_brain 22 项通过，两个 Unix 专项为零执行，由 Linux 实测补足。两平台 runtime robot 全目标严格 Clippy 通过。
- [x] 三项 robot_brain 旧契约改为核对 FailedBeforeEffect、无输出、真实错误及零 I/O，或核对独立受信停止和原运动记录完整不变。剩余 alias 越过未决停止的真实缺陷由获批补丁修复。原红证据和完整运行日志保留。
- [x] 新回归并入原 physical-permit-contract 与 failure-race-unit-contract，同运行归属、非零执行、必需用例和旧门槛保持，无新增 runner。两平台框架自测通过。
- [x] 人工单工具入口已按独立 r3 批准并入原请求/owner/预算/恢复链，原满载急停通过。旧停止隔离批准与新入口批准分别保留，当前完整验收仍见上方人工工具状态。
- [x] 两个旧 ignored 已在当前工作流中实际执行，r46 全目标 11/11；固定技能失败终结与自由模型只读纠错继续分别验收。保留历史红测，原混合负载的准入慢仍未确定根因，不能以测试数通过宣告全局收口。

证据复用 [统一镜像验证记录](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261121-unified-image/report.md)。本批 Linux 完整库前后输入一致；较早四目标与 Clippy 期间另一 Agent 两份板端文档变化已登记，源码差异及锁文件保持。候选仍为 dirty/UNVERIFIED，未提交；真机、完整 required 门、5MiB 发布守卫及其余 TODO 保持独立验收。

## 图中断与前像归档深审续验（2026-11-24）

以下为 2026-11-24 的历史隔离 r23 审查；当时十八文件的生产补丁尚未应用。当前 r24 应用状态见本文件顶部。原十七文件候选与 r22 逐字节相同，真实工作结束通知及重新准入核对已通过原反例；新增范围仅原重连测试及 import。原 r22 Windows 序号失败经分项诊断确认为两次独立读取跨过 Completed/AckRequired 的两笔提交，r23 等待原已提交事件后保留严格相等、连续性、ACK 清理和调用次数断言，两平台各执行 100 轮。Linux 扩大覆盖复用 337 项并替换重连 1 项，Windows 保留 318 个原通过，补重连 1 项及剩余 13 项；两平台消费者与范围内格式检查已收齐。框架合成汇总不计产品测试，原关闭、重新准入及重连失败现场继续保留。历史前像归档已定向批准并执行，不再待批或重复归档。精确范围、风险和当前待批提案见[审查](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/graph-interruption-review-20261124.md)及[r23 提案](../../.sisyphus/evidence/microduck-integrated-20261119/validation/20261123-concurrency-closure/graph-interruption-proposal-r23.md)，机器摘要为同目录 `recovery-validation.json`。真实补充输入、r42/板端 D15、相机任务与视觉资源增量、5 MiB 发布门、完整 required 门、干净树及真机仍未收口。当前隔离候选的文字 RSS 与两架构产物已登记；VHDX 历史压缩已对账，本轮不重复维护。媒体 GC 继续暂缓，整体 UNVERIFIED。
