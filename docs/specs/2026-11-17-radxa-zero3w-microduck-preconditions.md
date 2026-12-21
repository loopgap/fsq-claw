# Radxa Zero 3W × Microduck 实机综合运行评估：前置条件核对（2026-11-17）

> 状态（2026-12-19）：历史核对记录（证据性质；硬件部署产物由 `deploy/radxa-zero3w` 并行线持有）。当前事实以 [STATUS.md](../STATUS.md) 与 [CLAW_RUNTIME_ARCHITECTURE.md](../CLAW_RUNTIME_ARCHITECTURE.md) 为准。

证据分级沿用 2026-11-15 API 对照文档口径：B = 本地代码/固定源码树（file:line 可查）；C = 外部 fetch（URL 标注）；E = 本文件提出、尚未运行或待裁决的设计。本文件只核对与登记，不改任何既有 BLOCKED 判定；判定迁移须另行裁决。

## 1. 目标

把 fsq-claw 运行时与 microduck robotd 综合部署到 Radxa Zero 3W 实机做运行评估。本文核对全部前置条件的现状、缺口与既有文档口径，作为部署裁决与排期依据。

## 2. 平台事实（C 类，2026-11-17 fetch）

- SoC：Rockchip RK3566，四核 Arm Cortex-A55（ARMv8-A，aarch64）@ 最高 1.6 GHz；GPU Mali-G52-2EE。
- 内存：LPDDR4，1GB / 2GB / 4GB / 8GB 四档（出货档位决定部署拓扑可行性，见 §3）。
- 无线：Wi-Fi 6 / 蓝牙 5.4；存储：可选板载 eMMC + microSD；尺寸 65 × 30 mm。
- 系统：官方 Debian/Ubuntu 镜像为 arm64（原生 Linux，含 cgroup v2 内核能力）。

来源：[Radxa 官方产品页](https://www.radxa.com/products/zeros/zero3w)、[Radxa 文档](https://docs.radxa.com/en/zero/zero3)、[产品简报 PDF](https://dl.radxa.com/zero3/docs/hw/3w/radxa_zero_3w_product_brief.pdf)。

关键推论（B 类交叉验证）：aarch64 与仓库既有交叉构建目标一致——实验三判据 arm64_embedded_release_build 已证 aarch64-unknown-linux-gnu embedded-release 构建成立（strip 后 ELF 7,795,080 字节 ≤ 8 MiB 门禁，GLIBC 2.30，QEMU 验活 step1-4 全过，见闭环验收账本实验三登记）。

## 3. 部署拓扑（E 类，待裁决后才可细化验收）

三种候选角色分配，内存与鉴权面各不相同：

1. 同机全载：fsq-claw 宿主与 robotd 同跑在 Radxa 上。最贴近"完整宿主"验收（FSQ_RESOURCE_PROFILE 贯通路径最短）；1GB 档预判不可行（运行时 SQLite + robotd + 模型网关同机），4GB 档以上预判可行。**须以实机实测取代预判**。
2. robotd 在机、宿主在 PC：Radxa 作为机器人主控只跑 robotd，fsq-claw 宿主留在 PC。跨机时宿主私有 Unix socket 面不可用（socket peer 校验要求私有目录与同 uid，B：src/host.rs 测试 model_peer_requires_a_private_directory_and_matching_owner），须改走 services/gateway-rust 的 HTTP 面，鉴权与控制语义按该面重新核验（E 类开放项）。
3. 宿主在机、robotd 在机器人本体主控：与拓扑 2 镜像，机器人本体主控身份是新的未核验前置。

待用户确认：Radxa 出货内存档位；机器人本体主控是什么硬件；选哪种拓扑。

## 4. 软件侧前置清单

### 4.1 已具备（有登记证据）

| 前置 | 现状与证据 |
| --- | --- |
| aarch64 构建与验活 | exp3 判据 1-8 PASS：交叉工具链、锁文件一致、GLIBC 溯源、embedded-release 构建、ELF ≤8 MiB、QEMU step1-4（B：账本实验三登记） |
| API 47 固定基线 | 固定 SHA 五处登记 + 归档 tar.gz sha256 `29de7e83…` 两级锚点（B：docs/specs/2026-11-15-microduck-api47-upstream-diff.md §0/§5） |
| agent.* 补丁 --fake 全验 | 种子化测试（47/4701/4702）、人工接管撤销租约负例（test_fake_socket.py:92-97）、离线计时诊断补丁与 45 Hz 健康门槛（B：integrations/microduck/README.md） |
| 仿真接口兼容 | sim-compat 三判据：容器 MuJoCo 3.2.6 装载对照 PASS、MJCF 结构 15 njnt 对照 PASS、robotd --sim 无体 IPC 存活实测 PASS（B：账本 sim-compat 登记） |
| 取消链路与失权 | 取消路径 fencing 五时刻契约绿；失败终态摘除失权联动本软件轮收口中（B：facade.rs 终态摘除分支 + storage 结算修复，随本轮登记） |

### 4.2 缺口（每项含解锁条件）

1. **microduck_agent 补丁 --fake 限制未移除**（第一硬前置）。B：integrations/microduck/README.md:3——"代码拒绝在真实机器人或 MuJoCo 模式打开 Agent socket"；README.md:31 列明移除前置：独立审查、控制环性能评估、设备 ACL 验证、匹配设备/固件/校准的 HIL。实机评估启动前须逐项落实并留证据。
2. **ARM64 完整宿主（QEMU step5）BLOCKED**。B：exp3-arm64.sh:196-210（裁决 diag-exp3-r1 方案 A）：smoke 第一阶段无 robotd 在线跑模型与宿主服务组核验互斥，且容器缺在线 cgroup/swap。**实机解禁洞察**：两个阻塞面（无在线 cgroup/swap、无 robotd 在线模型）在 Radxa 原生 Linux 上天然消失——实机完整宿主链验收（鉴权/请求/SSE/ACK/重放）可直接承接 step5 的核验内容。QEMU 版与实机版是替代还是并行、判定如何迁移，须新裁决；裁决前 BLOCKED 口径不变。
3. **robotd --sim 完整回声**：等外部 body_server 资产（无体 IPC 存活已实测，回声未验）。
4. **MuJoCo 成对物理回归**：等外部 RL 仓库接触场景资产（本地 MJCF 纯运动学不经稀疏 Cholesky 路径，B：diff 文档 §5）。不阻塞实机运动评估；口径维持 BLOCKED。
5. **microduck 契约测试 unix-only**：Windows 上 0 tests = 未覆盖非通过；实机（Linux aarch64）上会真正执行，须列为实机验收判据之一。
6. **门禁政策表述澄清**：quality-check.ps1 的 VERIFIED 报告含 Required=false 的 Fail/NotRun 分项，政策文本与判定逻辑表述不一致（B：STATUS.md:89 登记在案）。实机门禁沿用前应先澄清。

## 5. 硬件侧前置清单（全部未核验，实机前须实测登记）

1. **舵机套件身份与标定**：官方 alpha 配置为 Dynamixel 15 舵机（IDs 20-24/30-34/10-14，左腿 5/颈头嘴 5/右腿 5，IMU 桥板占总线 ID 200，B：vendored duck-control/model.rs:1-266）；飞特/HD1910 全仓零记录（B：rg 飞特/Feite/HD1910 = 0 命中）。实机用哪种舵机、home/rest pose 标定表与膝符号规则，须实测登记后方可谈运动评估。
2. **真实运动限值未设**：`physical_motion_limits: None`（B：claw-api/microduck.rs:148，字段本身是 `Option<()>` 占位——限值建模也未开始）。实机运动前必须完成限值建模与填值；agent.move 的租约/250ms/0.25 上限是接口限值不是设备安全限值（B：README.md:26 明文）。
3. **急停语义**：agent 通道 stop 仅清速度意图，`accepted: true` 只说明请求被接收，不证明物理静止，无闩锁急停（B：claw-api/microduck.rs:149 + README.md:27）；TCP robot_control 路径有真急停（安全通道 + lease_epoch fencing + V2 SafeState ACK）但生产 headless 硬拒 `[robot]` 配置（B：src/host.rs:130 一带，diff 文档 §2）。实机须裁决独立急停链路（物理按钮/看门狗），不得宣称 agent.stop 等价急停。
4. **设备 ACL**：agent socket 沿用上游 0660，原 socket 不识别具体客户端，手柄/App/其他客户端同属一个受信来源集合（B：README.md:20）。部署前须核验 socket 访问控制与其他服务转发路径。
5. **daemon 版本策略**：固定 API 47 源（robotd 0.18.4 重建，commit d13be2c1…）维持不升级裁决（B：diff 文档 §1）。实机 daemon 不得混跑 v60+ 未验收版本；`move.source` 观测半边须 v60+ 才可测，当前固定源无 autod（B：diff 文档 §2/§4）。
6. **控制环性能**：45 Hz 健康门槛与 timing 探针已备（B：README.md:50），实机采样属首测。

## 6. 既有文档口径核对结果（语言检查）

逐处核对，判定只分三种：准确保留 / 需补登记 / 待拓扑裁决后更新。

1. STATUS.md:29 "ARM64 完整宿主：step5 = BLOCKED" —— **准确保留**（判定本身不动）；需补登记一条解禁路径认知：实机原生 Linux 是 step5 阻塞面的天然消解路径，见本文件 §4.2 第 2 条。已在 STATUS 本轮登记补注。
2. STATUS.md:130 "ARM64 完整宿主 step5 与 Linux 资源隔离两个 BLOCKED 项须先迁移到具备 cgroup v2 控制器委派的环境（Linux VM/原生机）" —— **准确，且 Radxa 原生 Debian 正是"原生机"候选**：实机阶段可同时解锁 step5 环境与长测环境，排序收益已在 STATUS 补注。24h 长测仍受授权点 2 约束，不因环境到位自动启动。
3. integrations/microduck/README.md:3/:31 —— **准确保留**：这是实机解禁的权威前置清单，本文件 §4.2 第 1 条全文引用不改写。
4. diff 文档 §2 控制权表 "生产宿主只装配 microduck_health、headless 硬拒 [robot] 配置" —— **待拓扑裁决后更新**：若 fsq-claw 上机（拓扑 1），"生产宿主"的定义与装配面会变化，届时该表须按新拓扑重核。本文件 §3 已标注。
5. 《Windows 本机执行目标》执行书的排除项（ARM64 step5、cgroup v2、24h 长测、真实舵机、Feite）—— **口径迁移**：实机化使这五项从"本轮排除"变为"实机阶段必经前置"，归属从"用户侧阻塞"变为"用户侧排期"。迁移登记见 STATUS 本轮条目；各自解锁条件不变（§4.2/§5）。
6. 记忆文件未决清单 —— **需补实机项**，随本轮登记更新。

## 7. 与软件轮的衔接

- 本软件轮正在收口的"失败终态摘除后旧执行者零副作用"判据是实机运动安全的软件前提：实机评估准入必须包含该判据绿 + 六个失败终态反例全绿。
- 失效修复员落地的 storage 结算记账修复（终态尾巴记录退役）同时命中闭环验收账本已登记的实验四 A 类工作包（"冻结存储预约预算 ~3.97 MiB/请求耗尽、终态收缩未生效"，账本:35）——一笔修复对应两条挂账，登记时双引用。
- 容器实验 exp2/exp4 在新提交上的回归仍是软件轮收口的一部分；实机阶段复用同一套判据脚本（改为真机执行面）是最低成本的验收延续。

## 8. 实机验收门槛建议（E 类，待裁决后冻结）

分三个阶段，每阶段独立验收、独立留证：

1. **预装阶段（不接舵机）**：真机原生 Linux 上跑通 --fake 模式全套（种子化测试、契约测试、接管负例）；完整宿主链（=step5 核验内容：鉴权/请求/SSE/ACK/重放）在真机全通；45 Hz timing 探针真机采样报告。
2. **接舵机空载阶段**：全舵机保持位姿无抖动（零运动指令静止安全）；agent.move 三闸（租约/250ms deadline/0.25 上限）真机拒绝行为逐项验证；人工接管负例在真实总线复现；失权后旧 Agent 零动作（软件轮判据的实机对应）。
3. **负载运动阶段**：真实限值建模生效后的受控运动；独立急停链路验证；失权/取消/急停并发场景。

硬门槛沿用既有纪律：任何失权后副作用 > 0 次、任何双终态、任何未授权运动指令 = 该阶段立即停止并修复。所有证据按 LAW 8 归档，五态诚实表述。
