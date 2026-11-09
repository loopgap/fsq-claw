<!--
归档说明（2026-11-07 登记）：
本文件自会话粘贴文本 pasted-text-20261107-134845-e39169f4.txt（C:\Users\32806\.zcode\tmp\paste-attachments\2026-11-07\）
第 550-886 行逐字节提取重建。原始文件 2026-11-07-microduck-remaining-design-integration-plan.md
未在本工作区落盘，全盘检索未找到。表格保持粘贴文本中的制表符形式。
如在其他介质找到原始文件，可用其替换本重建版并登记其 SHA-256。
本文件为历史规划材料，仅用于溯源，不代表当前验证状态。
-->

Microduck 剩余设计与集成验收任务书

日期：2026-11-07
适用平台：Linux x86_64、Linux AArch64；开发回归包含 Windows
实现边界：Rust 生产运行时，Python 实验与独立核验；未连接真机
当前状态：`UNVERIFIED`
合入位置：`docs/specs/2026-11-05-rust-backend-python-validation.md`

在启动事件仍占用本请求写入资格、编译与备份共用 768 MiB 临时区的条件下，当前阻塞已经从“缺少预算机制”转为“同请求回执顺序、生产存储接入和可运行验收环境”。本轮保留已有预算、恢复、私有 VFS 和官方 FakeIo 补丁，先完成这些连接处的验证，再投入正式性能与长测。

所附日志记录了 Windows Runtime 623 项通过、0 失败，耗时 80.41 秒；其中已经出现逐库 WAL、共享收尾预留、备份读取额度、校验成本和成套恢复测试。它不能覆盖日志之后提交的启动顺序修复，也不等于 Linux 备份、当前 ARM64 产物或完整 Agent 集成已经通过。

本轮采用已有请求身份与持久回执建立必要顺序，复用现有 SQLite 执行者进行真实文件故障注入，把编译、运行和发布身份分开登记。不增加全局排空等待，不放松旧工作重入检查，不以 sleep、扩大超时或无限重试掩盖顺序问题。

交付限定为三类：修复后的真实 Agent 存储闭环、同一冻结源码对应的 Linux／ARM64 功能证据，以及预算和探针开销均可核验的性能与恢复报告。生产 Rust 原生 Responses、备份自动回收仍受既有审批约束；本计划不代替审批，也不授权新建容器、卷、target 或启动真机动作。
一、材料依据与状态更新
已直接读取的材料

本轮直接读取附件 粘贴的文本 (1).txt，SHA-256：

948be1ea9f7100aa75d1e6bc84b5ac8530a093dea613866622a0baeef5c8819d

该文件包含 623 个不同的测试名称。文本中有 627 次测试名输出，其中包含子进程回归重复输出；最终主测试报告是 623，不将子进程输出重复相加。这里只解析和核对日志，没有重新运行项目测试。

以下内容来自用户提供的 2026-11-07 登记，而非本轮独立复验：Linux／Windows Memory 各 171 项通过；主库空间准入三项红绿测试；官方 API 47 构建及 socket／固定种子短测；QEMU 签名链与 ELF 属性；Sol、Terra 的模型桥回归。相应本地 D:/... 原始报告未在本轮打开。
更新后的证据矩阵
对象	已有证据	尚不能推断	本轮剩余工作
Runtime 623 项	Windows 冻结测试日志	后续补丁已通过全套	启动回执修复后定向及整库复测
Memory 171 项	用户登记两平台通过	Agent 已正确接入	小配额与实际 Facade 联调
WAL／收尾预留	storage_budget 38 个不同测试	全部实际写入者受约束	SQLx、checkpoint、回收生产链路
备份算法	backup 11 项、`sqlite_backup` 8 项	当前 Linux 实际备份已运行	在受控空间内完成模块及集成测试
官方 FakeIo	API 47 socket 与三种子通过登记	真机、策略质量或时序通过	复用该 daemon，与候选宿主端到端联调
ARM 最小链接	用户登记通过	完整宿主可运行	动态加载、私有库、宿主和网关
QEMU	包来源与所选 ELF 静态核验	--version 或 ARM 程序已执行	Linux 实际启动，再逐级运行 ARM
真实模型桥	两种配置各三项通过登记	原生 Responses／全部模型兼容	保留桥路径，原生提案审批后单验
整仓与长测	尚未完成当前冻结验收	历史结果可填补	最终冻结后重新执行对应项

旧规划应删改的条款：不再将 WAL 逐库限额、共享收尾预留、备份限速与哈希成本全部标为“从零实现”。改为“已有模块与测试，核对实际路径、Linux 行为和最新补丁”。源文件数量也必须重新生成清单；不能把上一轮 469 项自动视作这一批新增修复后的文件数。

两个日志线索需要展开源码核对：

    services::checkpoint_space_tests::known_gap_checkpoint_grows_main_after_request_receipt_is_settled 的名称表明它涉及回执结算后的主库增长；名称和 ok 不能说明它是在证明修复，还是描述已知缺口。必须读断言并做红绿验证。
    sqlite_backup::tests::private_vfs_counts_real_sqlite_io_without_changing_default 证明了测试覆盖的私有 VFS 行为，不自动证明所有生产连接都使用该 VFS。需记录实际连接选择与 I/O 计数。

二、实施范围与审批分界
范围	本轮动作	不做的扩展
事件顺序与请求身份	修复本请求回执等待	新事件总线、全局串行 Agent
存储准入与回收	验证现有额度进入实际路径	更换数据库、回退旧 SQLite
备份	Linux 执行、限速、恢复、发布验证	未批准的自动删除策略
停止与能力恢复	满载下端到端核验	真实运动、新控制循环
构建与 ARM	复用现有容器、SDK、注册表与脚本	未批准的新卷或 target
模型与语音	既有桥、协议替身与 PCM 组合测试	原生 Responses 提前上线、真实 ASR/TTS
监控	复用固定计数与限时细节	板端新增采集服务器

原仓 HEAD 844592549460cbf3801ba79d23ea61ec5ac6993c 不能代表所有 dirty 候选。原索引、引用、未知卷和历史证据继续保护；不执行未经授权的 commit、push、Docker prune 或清理。

运行故障的自动恢复与工程变更审批是两回事。现有获准恢复应无需逐次人工介入；增加原生 provider、删除备份或改变执行权限仍需批准。未批准功能显式关闭，不阻塞其他已声明离线范围的核验，但不得宣称关闭的功能已经交付。
三、首要修复：只等待本请求的持久回执
设计约束

根据用户登记，完整 Agent 会在启动事件仍持有本请求写入资格时启动下一次写入，继而触发旧工作重入保护。该保护本身不得删除；应建立启动事件完成与下一阶段领取之间的正确顺序。

复用现有请求身份、事件游标、工作所有者和回执。发送到队列、写事务提交、存储额度结算、回执登记是不同事实；只有已满足现有工作退出及结算协议，下一次写入才可领取。Tokio 明确指出，`mpsc::Sender::send` 返回 Ok 并不保证消息最终被接收，更不意味着已经持久化。[1][2]

等待范围：只等待相同受信请求身份及其启动阶段要求的游标。不能等待所有 Agent 的事件队列为空。共享数据库本身仍可能串行写入，但无依赖请求不能额外等待另一请求的后续生命周期事件。

锁顺序：等待回执时不持有回执工作者完成所需的互斥锁、存储操作锁或连接。先核对现有锁顺序，不能直接在未知持锁范围内添加 .await。

取消语义：调用方结束等待，不撤销已经领取的实际工作所有权。回执接收者退出后，工作者仍须提交、回滚或按原协议保留未确认状态；不能靠 drop 一个接收端清空持久限制。已开始的 blocking 工作不能通过外层 abort 强制终止。[3]

提交后回执丢失：允许从已有持久记录核对原请求与游标，禁止重发 provider 或通过创建新请求身份绕过旧工作。

超时收口：沿用父任务截止期及既有补偿规则。不能因为等待启动回执另开一份完整任务预算。
必须覆盖的交错
交错位置	故障注入	通过条件
入队前	队列已满、请求取消	不创建未归属工作，不调用 provider
入队后、事务前	固定屏障暂停工作者	下一阶段不领取该请求写入
事务提交后、额度结算前	暂停结算	原许可继续占用
结算后、通知前	取消回执接收者	可核对持久事实，不重复调用
等待启动期间	shutdown 或人工停止	不开始新副作用，等待有限
两请求交错	暂停一请求的非共享后续工作	另一请求不被全局事件排空挡住
同请求旧事件迟到	注入旧游标或终态之后的事件	不能重新打开终态
写入／结算失败	使用已有故障点	进入既有恢复规则，不伪造成功

定向重跑至少覆盖已存在的 dropped_start_waiter_keeps_claim_registration_and_original_permit、`managed_event_closed_send_retains_committed_work_until_receipt`、`unsettled_event_receipt_quiesces_without_compensation_write` 及相邻启动／shutdown 用例。随后运行真实 Facade 与实际 SQLite 的正常请求、ACK、同身份重放；不能仅通过测试预先排空启动事件来规避生产交错。

完成标准：旧补丁在复现场景下失败，修复后通过；相关负例仍拒绝非法重入；最后运行该源码身份对应的完整 Runtime。623 是历史结果，不是新版本应凑齐的固定数量。
四、可复用设计：采用最小机制，不迁入整套平台
公开设计	本项目可复用部分	本轮采用方式	不采用部分
Tokio 有界通道、oneshot	所有者执行，逐请求返回结果	优先使用既有事件工作者与回执	无界消息通道、重复执行层
Transactional outbox（同事务事件记录）	状态与事件一致提交，按身份重复消费	核对既有 ledger／cursor／ECC 事务	Kafka、SQS、另建消息平台
Tokio graceful shutdown	停新工作、通知、追踪实际退出	复用当前 supervisor；缺项才补	只发取消信号就宣布退出
SQLite 故障 VFS	第若干次写／同步失败，验证恢复	扩展已有私有 VFS 测试入口	引入整套 SQLite 测试系统
FoundationDB 确定性仿真	固定随机源、假时钟、可重放故障顺序	复用 Python 编排与 Rust 屏障	移植 Flow、另建分布式仿真器
Loom（并发交错检查）	检查小型所有权与原子状态模型	仅在批准 dev 依赖后用于窄模型	模拟整个 Tokio／SQLite 项目
cargo-nextest 复用构建	同一构建分开执行测试	当前先用 Cargo 已有能力；CI 后选用	立即换测试器或重试刷绿
Prometheus 观测原则	固定标签、避免热循环动态标签	复用计数和有限直方图	板端运行 Prometheus 服务

这些资料证明设计机制可借鉴，不证明本项目已经实现它们。[1][4][5][6][7][8][9][10]

增加工具的准入：必须解决当前已复现问题，说明锁文件变化和测试边界；可以用已有屏障、通道或标准库解决时，不增加运行时依赖。
五、主库、WAL 与回收：核对真实字节承诺
已有成果应保留

日志包含 database_wal_limits_count_only_each_database_and_keep_shared_limits、`request_tail_shared_limit_covers_both_databases_and_inflight_writers`、`tail_settlement_retains_inflight_when_measured_wal_exceeds_hard_limit` 等通过记录。继续复用现有额度账本和唯一写入资格，不另建并行计费器。
剩余设计风险

WAL 转写主库：事务提交后，新逻辑页面可能仍在 WAL；后续 checkpoint 才增长主数据库。请求回执结算不能把这部分尚未发生但已承诺的主库扩展预算全部退回。SQLite 明确区分提交与 checkpoint。[11]

核对既有实现是否在适当的持久点保留或转移这项承诺，并在实际主库增长或确认无需增长后结算。复用现有空间账本；没有读取实现前，不强行新增表或字段。

共享空间：主库、两个 WAL、恢复尾部、备份和未知文件共同占用实际卷。每库 24／32 MiB 与共享余量同时检查，不能各自独立通过后再相加超额。8 MiB 收尾额度的共享范围以已批准配置及真实账本为准，不给每条请求各复制一份。

错误返回后仍未知：`SQLITE_FULL`、写入错误、提交错误和结算错误分别注入。没有证据证明回滚或工作退出时，不把异常统统归类为“没有发生写入”。[6][12]

逻辑大小与物理分配：文件长度、分配块、空闲页和可复用 WAL 分开记录；删除行不是归还文件系统空间的同义词。VFS 读取／写入计数描述调用层字节，不冒充块设备实际吞吐。启用 mmap、预分配或其他写入路径时核对是否绕过现有计量。[12][13]
实际路径验收

从 RuntimeFacade 接受请求，经过启动事件、provider 准备、图 checkpoint、终态、ACK、回收及后续 checkpoint。使用真实 SQLx 连接和候选私有 SQLite，不能全部用直接构造的内存对象代替。
验证对象	输入或交错	必须确认
主库增长	WAL 有新增页，先结算请求再 checkpoint	空间承诺未提前丢失
小配额回收	请求与图保留上限设为 2，连续提交及 ACK	合法清理可进行，不永久阻塞准入
回收中断	图标记提交后终止，账本清理前终止	恢复按既有标记续作，无重复副作用
保护记录	Prepared、`Uncertain`、旧无归属、备份引用	保留并说明原因，不默删
多写入者	两进程、同步与异步路径交错	共用额度且不双重退回
慢订阅	SSE 客户端停止读取，同时持续写入	网络等待不持有读事务
回收后重放	同身份、不同参数、过期重试分别发送	重放安全，冲突拒绝，期限不刷新

容量结论：保留上限为 2 是故障压力配置，不是生产推荐容量。必须同时报告记录数、实际字节、待清理原因和正常完成率；仅“没有超过 2 行”不等于服务可用。
六、备份：先运行已有模块，再决定是否改生产设计
已有模块不重复立项

附件已记录 checksum_uses_the_same_read_budget、`full_hash_read_is_included_in_feasibility`、`sqlite_finish_without_done_is_not_success`、`paired_backup_blocks_interleaved_request_and_preserves_business_state` 等通过。这些功能本轮应在 Linux 及真实生产调用中复验，而非重新编写。

SQLite 备份的完成要求包括 step 得到 SQLITE_DONE，finish 释放成功；只检查 finish 的结果不充分。分步备份可能因源变更重做，重做仍消耗原 I/O 和期限预算。[14]
Linux 模块测试后的最小集成

先运行现有 sqlite_backup 和 backup 测试组，保持同一冻结 test ELF。之后经现有维护入口执行完整流程：校验源身份、预留完整空间、复制、校验、成套发布、恢复到独立目录、对账后验证下一条普通请求。

注入复制中止、哈希读取错误、同步失败、发布失败、恢复激活失败及进程强杀。每个注入记录实际命中点，旧有效备份仍可恢复；不能看到测试脚本启动就计作故障已命中。

跨库协调采用当前实现，先证明允许的中间状态和已有锁顺序。测试通过就不扩大锁范围。请求表与事件在单库中一致提交，不使 WAL 模式的两库提交变成整体原子操作。[4][11]
容量与自动回收审批

备份副本、上一代、恢复工作文件、失败残留和必要证据必须共同预留。两库合计 128 MiB、完整复制后再完整读一次校验，在读额度 4 MiB/s 且零初始令牌时仅读取下界为 64 秒；具体候选应使用实际大小与已冻结的突发额度计算，不能按示例盲目启用 60 秒窗口。

备份自动回收尚待审批，按两条路径核验：未批准时，不自动删除，空间不足明确拒绝并保留上一代；批准后，只删除身份与路径已确认、满足保留规则且没有恢复引用的代次，并测试删除中断。现有“删除路径不越界”测试不能替代自动触发政策的审批。

人工批准工程变更不等于运行时遇到故障必须等待人工。没有足够空间时，任务应在预算内结束，已获准维护窗口可以自动预约；无法维持声明备份新鲜度时，应降低能力声明或暂停相关自主副作用。
七、768 MiB 编译临时区：先避免反复失败
当前事实与计算

用户登记的官方构建使用 -j 1、关闭 incremental 和 dev debug，成功后最低可用 148,594,688 字节，结束时可用 148,570,112 字节，即 141.6875 MiB。该数值仅对应本次 robotd dev 构建，不是 Runtime tests、release LTO 或双架构编译的上界。

若在同一临时区新增 128 MiB 备份，剩余仅 13.6875 MiB，低于现有 16 MiB 停止线；尚未计入旧备份、恢复副本及日志。因此不能直接在该剩余空间上启动满容量备份集成。

每 2 秒检测一次、低于 16 MiB 发送 SIGTERM，是止损而非硬空间保证。例如两次采样间新增写入超过 8 MiB/s，理论上即可消耗 16 MiB；结束进程本身还需要时间。报告不得把该采样策略描述成绝不触及 ENOSPC。

Docker tmpfs 的内容占用内存并计入适用的容器内存约束，还可能使用 swap；tmpfs 大小上限不等于额外 RAM。须同时读空间、inode、内存事件及进程退出原因。[15][16]
立即采用的构建办法

输入完整性先检查：使用完整固定归档或经批准的文件清单，包含本次漏掉的 .duckscore 与 .mid。`cargo metadata` 或搜 Rust 文件不足以证明编译时 include 资产齐全。现有 build script 涉及非 Rust 输入时核对 rerun-if-changed，但不擅自修改固定官方源码或锁。[17]

编译和测试分开：先 cargo test --no-run 构建受影响的 test ELF，再复用它运行多个过滤组。过滤测试名称减少执行量，不保证减少该 lib test 目标的编译／链接体积。[18]

复用现有 target：在锁定 Rust 工具链、target triple、features、profile、RUSTFLAGS、依赖和源码身份一致时复用产物。不要为了每个过滤器创建 target，不在短测之间例行 clean。

明确 debug 与 release：已有 CARGO_PROFILE_DEV_DEBUG=0 不代替读取 test profile 的实际配置。需要追加 CARGO_PROFILE_TEST_DEBUG=0 时先批准并固定；不更改正式 release 优化参数来应付临时测试空间不足。

资源串行：同一受限 target 一次一个长编译／链接工作；备份容量测试与编译分开。第一轮复现可使用单线程测试以定位共享状态，最终仍保留正常并发回归，不能用单线程掩盖并发错误。

清理边界：只复用已经明确批准的精确清理对象，先确认无活动写入者，保留产物身份与证据。既往一次批准 cargo clean 不是今后无限清理授权。未知旧卷、registry、SDK、源码和证据不得删除。

不足时收口：资源测算不满足就登记具体缺口，不反复启动必然失败的编译。提交一次明确的环境调整请求：重用已获准磁盘空间或增加专用缓存容量；批准前不创建资源、不绕过只读挂载。
无需新测试器的命令骨架

以下仅为执行者在正确冻结副本中的命令模板，本轮未运行；使用现有环境和 target，实际测试名称以 --list 为准。
cargo test --locked --offline -j 1 -p claw-runtime --lib --no-run
cargo test --locked --offline -j 1 -p claw-runtime --lib facade::configured_model_tests -- --test-threads=1
cargo test --locked --offline -j 1 -p claw-runtime --lib sqlite_backup::tests -- --test-threads=1
cargo test --locked --offline -j 1 -p claw-runtime --lib backup::tests -- --test-threads=1
cargo test --locked --offline -j 1 -p claw-runtime --lib storage_budget::tests -- --test-threads=1

同一源码的测试 ELF 可按 Cargo JSON 中的 executable 路径直接复用，但需保留 cwd、必要资产、环境及动态库路径。nextest 的归档与分片在以后 CI 需要跨机分发时可评估；本轮不用安装它解决一个尚未证明来自测试调度器的问题，也不启用自动重试将首次失败刷成通过。[9]
八、官方 FakeIo：复用已经构建成功的证据

固定官方源码清单 119 项、锁与两份补丁哈希按用户登记保留。116 项清单及缺文件失败是历史证据，不覆盖。`robotd 0.18.4` dev ELF 大小 39,023,352 字节，约 37.22 MiB；它不是 bin/claw 的 ARM release 产物，不适用后者 5 MiB 门槛。

已有 socket 脚本与种子 47、4701、4702 的结果说明官方补丁在此次构建下通过对应短测。下一步不再重复证明二进制有 --fake 参数，而是把最新 Rust 宿主接上相同 daemon：
端到端场景	必须保留的配置	验收事实
健康读取	同一 daemon／API 47／schema	实际宿主查询与权限正确
FakeIo 工具执行	production motion 仍关闭	仅仿真 capability 允许调用
普通入口满载	执行槽与等待槽占满	保护登记不等待普通许可
原动作响应丢失	原请求身份不变	查询或隔离，不另发动作
取消后底层未退出	固定屏障控制实际写入	原许可继续占用
重连／人工优先	原有租约及序号协议	旧周期不恢复执行权

仅当官方源码、补丁、工具链或构建配置变化时重建该 daemon；候选宿主变化则重跑与其相关的端到端测试。最终套件仍包含两个原脚本，但不让每天的准备工作反复消耗同样编译成本。
九、QEMU 与 ARM64：逐层增加证据

QEMU 当前仅完成签名链、选定 ELF 哈希和静态属性。`qemu-aarch64-static` 本体为 x86-64 ELF，与在 x86_64 Linux 上模拟 AArch64 的用途一致；它还没有运行过。包来源可信与程序实际可用分开登记。
顺序	实际验证	通过后可声称
Linux 执行准备	路径、哈希、挂载 exec、`--version`	选定 QEMU 在当前 Linux 可启动
最小 ARM 程序	已有探针 ELF 真正执行	基本 AArch64 用户态执行成立
动态 ARM 探针	显式使用批准 sysroot／rootfs 解释器	指定 loader 与必要库匹配
私有 SQLite	实际加载路径、source ID、选项、FTS／JSON	指定 ARM 库运行成立
完整宿主与网关	release ELF、5 MiB、鉴权／ACK／SSE／恢复	该环境的软件功能与 ABI 通过
官方 Face rootfs	镜像身份、分区、daemon 与宿主组合	固定官方用户态兼容通过

优先显式调用已准备的 QEMU，不为便利注册系统级 binfmt、不使用特权容器。加载前检查 host 的 LD_LIBRARY_PATH／`LD_PRELOAD` 等是否污染客体；实际库身份不能仅靠期望目录推断。

官方 Face OS 若本批尚未取得或没有授权提取，不能用交叉 SDK 的 sysroot 冒充。镜像标签、`VERSION_ID`、随附 daemon 和固定 API 47 daemon 分别登记，不将版本差异手工“统一”。

QEMU 用户态将系统调用交给宿主内核；因此只能声明所测 ABI／行为，不能外推 RK3566 调度、温度、电机总线、真实媒体或不同内存模型下所有竞态均已通过。[19]
十、测试应检查不变量，而非继续追逐数量
必须保持的事实
不变量	实际观测	禁止结果
一份工作一个所有者	请求身份、许可、实际工作与回执	双重领取或提前归还
终态不倒退	事件游标和持久请求状态	旧 Accepted／Running 复活终态
未知动作不自动重发	实际执行器调用日志	响应丢失后换身份执行
预算不因重试重置	父任务剩余期限和尝试数	每次重连重新获得额度
空间承诺守恒	已用、有效预留、待结算	同一尾部多次退还
备份发布成套	代次、内容及业务状态	各库正确但组合不可能
故障解除后可用	新请求正常接纳与完成	靠永久拒绝获得预算通过
测试层次

最小顺序模型：沿用假时钟、屏障、通道和两类执行器。固定种子控制输入随机性，还要记录实际注入顺序；种子相同并不保证操作系统调度相同。FoundationDB 可借鉴的是可重放故障和不变量验证，不是它的测试规模数字。[7]

窄并发模型：先用既有确定性用例覆盖此次回执交错。仍有无法定位的原子所有权竞态时，再批准 Loom，只建模领取、结算、取消、shutdown 的最小状态；真实 SQL、网络与文件系统用替身。记录线程数和探索界限，达到时间上限不是通过，未使用 Loom 替代类型的路径也不在其证明范围。[8]

真实存储故障：复用已有私有 VFS，在第若干次 xWrite、`xSync` 或额度结算处失败；从正常完成路径取得有限命中集合，逐点验证并覆盖“恢复过程中再次失败”。SIGKILL 验证进程崩溃；它不会自动模拟断电时缓存丢失与写入重排。电源故障模型必须有明确 VFS／块设备语义，不直接破坏未知卷。[6][12]

真实网络故障：本地 HTTP／socket 假上游控制分块、断连、重复和延迟，用真实 Facade 与实际存储验证恢复。正式证据区分虚拟时间与真实墙钟。

临时变异：分别提前释放许可、忽略回执、重置尝试预算或接受未完整备份。对应指定测试必须失败，变异仅在临时副本存在，不合入候选。
十一、模型与语音：将审批后工作留在独立分支

Sol 和 Terra 的 max 模式回归按用户登记属于 Python 测试桥与 Rust Facade。保留请求摘要、实际 provider 路径、模型返回标识和用量；不要由显示名称推断真实模型身份，也不要将六项通过外推为原生 Rust Responses 兼容。

原生 Responses 批准之前，只准备录制／替身协议测试。批准后复用现有 provider 接口、预算、回执、取消和记忆路径，仅在传输适配中转换消息。Responses 使用带类型事件，工具调用与输出通过 call_id 关联；需要处理完整函数项、失败／未完成终态及不完整流，不能把任意 done 或 HTTP 200 直接当作工具执行资格。[20]

必验场景包括普通文字、一个及多个工具调用、UTF-8 和 JSON 跨块、超额响应、429／5xx、读超时、完整参数后断连、取消后迟到结果以及同身份重放。未完成参数零执行；完整参数也须通过当前权限和准入。遇到协议不兼容应关闭该 provider 能力，不退回无界桥调用。

PCM 替身已经有队列顺序、持续时间和独立播放停止确认测试，继续复用。增加它与备份、慢 SSE、停止登记并发的组合测试即可。本轮不引入实际 ASR/TTS，不把替身队列清空当成扬声器物理静音。
十二、最小资源与监控：测量已有实现，不再加常驻服务
优化顺序

先减少重复健康查询、无效记忆保存、长读事务和重复编译；再依据测量调整队列与连接数量。不要先增加线程池、改 opt-level 或重新分配全部 cgroup。Cargo 优化等级与运行速度、体积并非单调关系，且改 profile 会产生不同构建与空间需求。[21]

生产 SQLite 连接的阻塞层、现有执行者和生命周期管理先核对，不为同一次数据库调用叠加新的执行池。TaskTracker 等机制只有现有任务登记无法保证实际退出时才考虑，不能形成两套所有权系统。[5]
必要观测

优先沿用上一版已批准配置；若尚未冻结，本轮候选为每进程常驻计数 64 KiB、限时细节总计 256 KiB、诊断窗口最多 60 秒。它们不是实测性能或设备硬上限，不再同时维护其他冲突探针预算。

本轮新增的必要时间点仅为：启动事件提交、实际领取写入、提交完成、回执结算、下一阶段领取、任务终态。利用现有 trace/request 字段关联；全局指标使用有限类型标签，不为每个请求、SQL 或用户文本创建永久指标。Prometheus 官方建议控制标签数量并限制热循环中的指标处理；这里只借鉴原则，不部署采集服务。[10]

额度和执行权由权威状态直接决定，不能依赖低频监控采样。内存压力读取沿用既有频率，CPU、I/O 与线程摘要默认数秒级；VFS 自带字节计数优先，不每次健康查询扫描全卷。PSI 可辅助观察资源停顿，但不能提供控制期限保证。[22][23]

监控输出阻塞时，允许丢弃的诊断计数后丢弃，审计与动作账本另按持久协议处理；控制和保护路径不等待格式化、导出或文件写入。
探针开销验证

同一 ELF 只开关可选探针，安全、预算和审计始终启用。默认保留候选线：每进程增量 RSS 不超过 1 MiB、300 秒窗口增量 CPU 不超过单核 1 个百分点、不新增专用常驻线程。300 秒的 1 个百分点对应 3 CPU 秒。报告每种进程，不能把多个进程各自达标混成整组只增加 1 个百分点。

控制路径探针必须在原生设备上单独测量；FakeIo 或 QEMU 不填补 20 ms 期限、45 Hz 健康或物理停止证据。
十三、性能与长测：最小投入取得可判定结果
首先固定一个有代表性的闭环

使用不付费的模型替身，走真实 Rust Facade、SQLite、工具契约与事件链。标准请求包括接受、完成、ACK、同身份重放；分别记录逻辑任务数和内部 RPC 数。不得只测健康读取冒充 Agent 业务。

Python 预排 600 个逻辑请求到达时刻，每秒一个、共 10 分钟，不等待上一请求完成。至少接纳 570 个；正常无故障工况下已接纳请求都应正确完成并可对账。发生器漏发或明显无法跟上计划时，判负载无效并保留原因，不从分母去掉。[24]
配对与性能结论

旧冻结候选只作为无副作用性能对照，不部署已知错误路径。首先保证新修复正确；两版本不满足相同功能语义时，不把速度差直接解释成算法优化收益。

固定种子 47、4701、4702，交错先后顺序，保持配置、数据、探针和外部负载一致。沿用预热 120 秒、测量 300 秒的短配对；与 600 请求的 10 分钟接纳试验分开登记。p99 回归候选线为不超过基线的 110%，同时公布完成率、拒绝和最大值。结果跨过门槛且受噪声影响时，按预注册方式加测，不挑最快结果。

只报告实测工作范围内的延迟分布。600 个样本按最近秩得到的 p99 是第 594 个，不能由它推出永久最坏响应上界。
连续运行

一小时双实例测试验证身份、资源与恢复隔离。两实例是否共享父级配额必须明确：若每实例一个预算，另报告合计；若共用父预算，按共享准入验证，不能把两个 256 MiB 预算暗中当成整板只有 256 MiB。

连续 24 小时单实例验证固定业务、维护与故障计划；第 8 小时只取中间读数，不另跑重复 8 小时。1,000 次状态机循环保留在确定性／加速套件，真实长测按已批准的故障类别各至少三次恢复并包含组合故障。若项目尚未批准这一口径，先同步主文档、配置与判定器，不事后偷换条件。

真实长测必须保留无故障业务时段；受限重启仍执行既定次数上限。故障解除后验证新请求恢复，不恢复过期旧任务。首次非预期错误使该轮失败；后续诊断不改写结果，产物变化后重新开始受影响的正式时长。
十四、剩余批次与并行安排
批次	负责的实际工作	进入条件	退出条件
基线固定	最新补丁、锁、资产和源码清单	明确候选边界	与623历史身份分开
回执顺序修复	本请求等待、取消、旧游标与shutdown	可重复失败	红绿、真实Agent、整Runtime通过
生产存储接入	主库空间、小配额回收、VFS计量	回执顺序不再阻塞	完整存储闭环与故障通过
Linux备份	已有模块、限速、成套恢复及强杀	临时空间预检通过	同产物可复验的Linux证据
官方FakeIo集成	当前宿主与已冻结daemon联调	宿主身份冻结	原脚本及端到端组合通过
ARM功能	QEMU启动、probe、私有库、宿主与rootfs	授权资源与镜像具备	每层身份、退出码与功能通过
性能与持续运行	600请求、探针配对、一小时、24小时	功能缺口已关闭	预算、可用性、恢复共同达标
发布范围收口	完整门禁、审批、CI与证据	上述产物不再变化	满足范围条件，否则UNVERIFIED

回执修复、小配额测试设计和 QEMU 静态准备可以并行；同一 target 的长编译、存储容量实验和正式性能测试不得竞争资源。每组文件一个写入者，锁文件由依赖负责人统一修改。原生 Responses 与自动回收提案单独审查，不把它们插入当前故障定位的共享修改批次。
十五、交付判据与停止扩张条件

每个结果绑定源码清单、Cargo.lock、features、工具链、配置、测试脚本、二进制、SQLite 实际身份、环境和原始日志。不要求复制所有历史日志，但引用文件必须存在且哈希可复核。

结果至少分为：已运行通过、已运行失败、环境阻塞、未运行、范围内不适用。Windows 主动拒绝 Linux 专用故障操作属于正确防护，不是 Linux 测试通过；编译被空间保护终止属于构建未完成，不是备份功能失败。

本轮离线完成条件：最新启动修复和主库修复进入同一冻结产物；实际 Agent 完成接受、运行、持久化、ACK、重放与故障恢复；Linux 备份和强杀、官方 FakeIo 端到端、当前 ARM ABI 与功能均有对应证据；正常负载仍可用，资源不持续增长，失败后可自主结束及恢复获准能力。

维持未验证的条件：完整产物或对应平台证据缺失、最新源码未跑完整门禁、发布政策要求的干净提交／匹配CI缺失，或设备范围没有真实观测。所有子项可分开登记，但整体继续 UNVERIFIED，不能用“测试数增加”代替发布证据。

停止扩张：上述最小闭环没有完成之前，不加入 SuperMimic、VLA、ROS 2、新GUI、插件系统、真实ASR/TTS或新遥测后台。新增代码只修当前反例和必要的执行路径；能通过已有模块与测试解决的，不另建组件。
十六、一手资料与复用边界

资料检索日期：2026-11-07。公开文档用于核对机制；其中 latest／`master` 不等于项目锁定版本。实际实现必须核对当前 Cargo.lock、SQLite、QEMU 和目标系统，不因本文检索而自动升级依赖。

    Tokio Channels：https://tokio.rs/tokio/tutorial/channels 。复用有界消息与逐请求响应，不能把内存回执当作持久性本身。
    Tokio mpsc::Sender：https://docs.rs/tokio/latest/tokio/sync/mpsc/struct.Sender.html 。核对 send、reserve 和取消语义。
    Tokio spawn_blocking：https://docs.rs/tokio/latest/tokio/task/fn.spawn_blocking.html 。核对实际工作不可由外层取消强制结束。
    AWS Transactional outbox：https://docs.aws.amazon.com/prescriptive-guidance/latest/cloud-design-patterns/transactional-outbox.html 。仅复用同事务保存事件、顺序和重复消费原则，不迁入云服务。
    Tokio Graceful Shutdown：https://tokio.rs/tokio/topics/shutdown 。复用停止接纳、通知与等待实际退出的分工。
    SQLite Testing：https://www.sqlite.org/testing.html 。复用 I/O、OOM、崩溃及恢复再失败的分层测试方法。
    FoundationDB Simulation and Testing：https://apple.github.io/foundationdb/testing.html 。复用确定性故障、可重放顺序和不变量，不复制其整个系统。
    Loom：https://docs.rs/loom/latest/loom/ ；https://docs.rs/loom/latest/loom/model/struct.Builder.html 。仅用于获准的小型并发模型，记录探索范围。
    cargo-nextest Archiving：https://nexte.st/docs/ci-features/archiving/ 。未来需要跨机分发时评估，不是本轮前置依赖。
    Prometheus Instrumentation：https://prometheus.io/docs/practices/instrumentation/ 。复用标签数量和热路径开销原则。
    SQLite WAL：https://www.sqlite.org/wal.html 。核对 checkpoint、长读事务和多库原子性边界。
    SQLite VFS：https://www.sqlite.org/vfs.html ；Result Codes：https://www.sqlite.org/rescode.html 。核对注入位置、写入接口及错误语义。
    SQLite mmap：https://www.sqlite.org/mmap.html 。检查实际文件访问路径对计量的影响。
    SQLite Backup API：https://www.sqlite.org/c3ref/backup_finish.html 。核对 DONE、finish、源变更和资源释放。
    Docker tmpfs：https://docs.docker.com/engine/storage/tmpfs/ 。核对临时文件、内存限额和swap关系。
    Linux tmpfs：https://www.kernel.org/doc/html/latest/filesystems/tmpfs.html 。核对大小、inode与虚拟内存机制。
    Cargo Build Scripts：https://doc.rust-lang.org/cargo/reference/build-scripts.html 。核对非Rust资产及重建条件。
    Cargo test：https://doc.rust-lang.org/cargo/commands/cargo-test.html 。核对过滤、no-run与测试目标。
    QEMU User Space：https://www.qemu.org/docs/master/user/main.html 。核对宿主系统调用、线程和用户态验证边界。
    OpenAI Responses Streaming：https://developers.openai.com/api/reference/resources/responses/streaming-events ；Function Calling：https://developers.openai.com/api/docs/guides/function-calling 。仅用于审批后的原生适配设计。
    Cargo Profiles：https://doc.rust-lang.org/cargo/reference/profiles.html 。核对dev／test／release身份与优化权衡。
    Linux cgroup v2：https://docs.kernel.org/admin-guide/cgroup-v2.html 。核对层级、内存与实际限额。
    Linux PSI：https://docs.kernel.org/accounting/psi.html 。用于资源停顿观察，不替代准入或硬实时保护。
    Grafana k6 Open and Closed Models：https://grafana.com/docs/k6/latest/using-k6/scenarios/concepts/open-vs-closed/ 。复用独立到达负载方法，不要求安装k6。

本文件为基于附件、用户登记与公开资料的剩余任务计划。本轮仅核对附件及文档内容，没有操作本地项目、Docker、ARM SDK或设备，没有重跑623项测试、编译或长测。
