# Microduck API 47 对照上游 main 与控制权/硬件映射核验（2026-11-15）

> 状态（2026-12-19）：历史核验记录（带固定 SHA，证据性质）。当前事实以 [STATUS.md](../STATUS.md) 与 [CLAW_RUNTIME_ARCHITECTURE.md](../CLAW_RUNTIME_ARCHITECTURE.md) 为准。

证据分级：B = 本地代码/固定源码树（file:line 可查）；C = 上游官方 fetch（URL 标注，main 内容随提交变化）；E = 本文件提出尚未运行的设计。上游 fetch 时刻的 main 为 `API_VERSION = 61`；固定基线 = `d13be2c1a2f4b1e0b0e499b08b92f870518b1384`（API 47，robotd 0.18.4 重建源）。

## 0. 固定 SHA 登记状态（执行书 §2.1 前提一）

固定上游 commit `d13be2c1a2f4b1e0b0e499b08b92f870518b1384` 已在五处登记：`crates/claw-api/src/microduck.rs:136`、`integrations/microduck/README.md:3`、`docs/specs/2026-11-04-microduck-agent-core.md:17`、`.sisyphus/evidence/baseline-20261107/exp2-window-20261114/exp2-api47.sh:18`（`ROBOTD_COMMIT=`）、vendored 源树与归档目录名（`.tmp/microduck-upstream/microduck-d13be2c1….tar.gz`）。**边界**：vendored 树无 `.git`，SHA 可复验性 = 从 GitHub 按 ref 重取比对，非本地 git 校验；归档 tar.gz 的哈希尚未登记（待办，登记动作零风险）。本文件落盘前已核验：pinned 源内 `duck-ipc-proto/src/lib.rs:494` 即 `API_VERSION = 47`，`POLICY_OBS_LEN = 61`（:503）、`POLICY_ACTION_LEN = 14`（:507）、`JOINT_NAMES/JOINT_IDS` 15 舵机（:603/:627）。

## 1. 协议差异表（API 47 → 上游 main/61）

能力 | API 47（本地固定基线） | 上游 main（61） | 决策
---|---|---|---
hello | 本地客户端不发送 hello，直连后首条即 `robot.health`（B，claw-device-bridge/src/microduck.rs:53）；pinned 源 `HelloParams { api_version }` 无 `client`（B，vendored lib.rs:2386） | `HelloParams { api_version, client: Option<String> }`（v60），`deny_unknown_fields`，由 updaterd 应答（C，raw lib.rs） | 当前不依赖新字段；不发送 `client` 即兼容
robot.state | 本地不直接使用该 RPC；经补丁 `agent.observe` 获得子集（move.requested/applied/limited_by、loop.hz/missed、velocities）（B，microduck_agent.rs:27-65）；pinned v47 无 hearing/soccer/autonomous/laser 字段 | 通知流新增 `currents_ma/impact_guard/laser/soccer/autonomous/hearing` 与 `MoveState.source`（v60）（C，raw lib.rs） | 存在就采样：本地 serde default/Option 子集反序列化天然兼容
robot.move | 本地不使用官方 robot.move；运动走补丁新增 `agent.move`（f32 三元速度、租约、观测序号、deadline ≤250ms、`|v| ≤0.25`）（B，microduck_agent.rs:80-95；claw-api/microduck.rs:30,36）。pinned v47 `MoveParams { vx,vy,vyaw }` 通知语义与上游一致 | 同 shape 连续通知，last-writer-wins；`MoveState.source` 标识占用者（C） | 默认不扩大运动权限：继续走 agent 通道租约，不启用官方 robot.move
robot.stop | 本地不使用官方 robot.stop；急停走 `agent.stop`（ack=受理，不证明物理停止——本地 manifest 明文）（B，microduck_agent.rs:99-106；claw-api/microduck.rs:149） | 无参，`IntentResult { accepted, reason }`，"zero the velocity, not go limp"（C） | 同上；`agent.stop` 撤销本地租约语义已实现（B，microduck_agent.rs:279-283）
robot.do | 本地未定义未使用；pinned v47 `DoParams { skill }`（B，vendored lib.rs:2644） | 同 shape；拒绝时报告占用与 homed/sitting（C） | 如启用须先接 refused 语义，不假设必成功
错误码 | 本地透传 `{code,message}` 不做枚举映射；pinned v47 应用码 1-15（无 16）（B，vendored lib.rs:1081-1112） | 应用码 1-16（+SESSIONS_CONNECTED）；PROTOCOL_MISMATCH 退役；未知成员→INVALID_PARAMS 点名（C） | 透传设计兼容；16 仅在 update/os 路径，本地不触达
可选字段 | 全部 serde default/Option 容忍缺省（B） | v60 `client/source/alpha/hearing/autonomous`，v61 NFC 读写（nfcd）（C） | 存在就采样；其余当前不依赖

**跨行事实**：上游 main 无任何 `agent.*` 方法——本地运动面整体是本地补丁的发明（B，integrations/microduck/README.md:18；C，上游方法表无 agent 条目）。上游架构文档："只有 robotd 能驱动电机"（C，architecture.md）。**策略向量契约（61/14/15）在 v47 与 v61 完全一致**——两版差异全部在 RPC 方法面。不升级裁决维持：升级需 daemon+OS/设备配对并单独验收。

## 2. 控制权核验（§2.2 前提二）

| 槽位 | 当前生产配置下的写入者 | 现有护栏 | 现有互斥保证 |
|---|---|---|---|
| robot.move | **不是 fsq-claw**：本地零调用点；生产宿主只装配 `microduck_health`（device-read），`src/host.rs:130` headless 硬拒 `[robot]` 配置；`microduck_motion`（agent.move）为宿主选装且补丁拒绝真实硬件（README:1-3）。官方侧写入者=有 socket 权限的任意进程（padd/mediad/netpadd），无鉴权无源身份（B，.tmp/microduck-arbitration-review/PROPOSAL.md:7） | 宿主 device-write 能力 + PolicyGate（registry 测试证明拒绝时 socket 静默）；守护侧=连接绑定租约、250ms 期限、0.25 上限、观测序号 fencing（B） | 守护纪律级：stale-twist 过期 + 上游 v60 `move.source` 可视化（C，autonomous.md §3）；补丁守护的"人工接管撤销租约"已实现并有负例（B，test_fake_socket.py:92-97）；无跨客户端协商仲裁（C，autonomous.md §7 明列为 future work） |
| robot.head | 本地零面（无工具无 RPC） | 未核验 | 上游为 last-writer-wins + gaze 规则（C） |
| robot.stop/急停 | (a) TCP robot_control 路径有真急停（安全通道+lease_epoch fencing+V2 SafeState ACK），但生产 headless 禁用；(b) microduck agent 通道 stop 仅清速度意图，`safe_state: unconfirmed`，无闩锁急停（B，claw-tools/robot.rs:663-702） | (a) 已测（estop-vs-motion 次序 4 例）；(b) 无 | (b) 任意连接可取新租约——文件已声明不得宣称物理停止 |

**互斥负例现状**：执行书要求的"手柄/人工接管后旧 Agent 重发"负例**已存在于补丁守护层**（test_fake_socket.py:92-97：人工 robot.move 撤销 agent 租约→旧 agent.move 报 expired or invalid control→新 acquire 被拒；另有种子化双实例变体）。"autod 与 fsq-claw 冲突意图"负例**当前不可按原样承载**：本地固定源 d13be2c1 早于 autod（vendored robotd 注释 "until the autonomous brain arrives"），`move.source` 为 v60 字段不在固定源内。可执行的替身：在 `robotd --fake` 上以第二操作口写入者模拟冲突意图（即 test_fake_socket.py 已有模式）；`move.source` 观测半边须待升级到 v60+ 守护才可测。

**执行书 §2.2 最低方案的落地路径**（E 类，待批准后实施）：运动实验装配 `microduck_motion` 时，宿主配置显式禁用官方自主模式（`robot.autonomous active=false`，需 v60+ 守护——固定源上以 FakeIo 侧断言"无第二写入者"替代）+ 复用既有 test_fake_socket.py 接管负例进入正式判据。

## 3. 硬件映射表（§2.3 前提三，E 类草稿）

| 行 | 官方 alpha Dynamixel 配置 | 本地集成假设 | 飞特（HD1910）版 |
|---|---|---|---|
| 设备真实舵机及标定 | 15 舵机，IDs 20-24/30-34/10-14（左腿5/颈头嘴5/右腿5），IMU 桥板占总线 ID 200；home pose 实测表、rest pose 2026-10-03、膝符号规则（B，vendored duck-control/model.rs:1-266） | 无自有标定数据；`physical_motion_limits: None`（B，claw-api/microduck.rs:148）；FakeIo 15 关节假总线（B，duck-control/model.rs:36-52） | **未核验**（全仓零记录，rg 飞特/Feite/HD1910 = 0 命中） |
| 低层策略观测向量 | 61 = gyro3+gravity3+pos14+vel14+prev_action14+command13（3 twist/4 头/6 躯干，躯干 x-y-yaw 训练未绑定）（B，duck-control/obs.rs:5-61） | 本地不构造 61 维向量；`agent.observe` 的 observation 是连接级 u64 计数器（B，robotd-agent.patch）；只有 3 维 twist 进守护 | 未核验（command 块头 4 维与 IMU 桥替换协议均无记录） |
| 低层策略动作向量 | 14 = 15 关节减嘴（MOUTH_INDEX=9，嘴由 theremin/robot.do 驱动）；动作经 scatter 回 15 槽（B，obs.rs:54,112+） | 本地不触碰关节空间；策略动作仅存在于守护内部对 FakeIo | 未核验（换舵机则 mouth-skip 布局与膝符号需重标定） |
| 上层技能目标 | robot.move 扭矩通知 / robot.head 注视 / robot.do 技能名 / robot.stop 仅清意图（B+C） | 本地只暴露 3 维 twist（≤0.25、≤250ms）+ stop；无 head 面（B） | 未核验 |

**约束重申**：外部大模型或通用 VLA 的动作向量不得直接作为 Microduck 原生运动命令下发；本地唯一合法运动面 = agent.move 的 3 维速度意图（受租约/期限/上限约束）。

## 4. 本轮核验的事实更正（相对执行书 §1 表格）

1. "锁固定上游 SHA"——已闭合（五处登记），残余=归档 tar.gz 哈希登记（零风险待办）。
2. "上游 POLICY_OBS_LEN=61、ACTION_LEN=14，物理舵机 15"——与固定 v47 源逐字一致，**不是上游新增差异**；v47→v61 的差异全部在 RPC 方法面。
3. "官方 API 47 不应直接升级"——维持，且本地根本未使用官方 robot.move/state/do 面（除 health），升级影响面比执行书预估更小：本地面 = health + 补丁 agent.*，补丁需按 v60+ 重植时才有真实升级工作。
4. "官方 autod 描述自主守护进程和手柄退让"——autod 晚于本地固定源（d13be2c1 无 autod），当前无冲突面；冲突负例需 v60+ 守护或以 FakeIo 替身承载。
5. "实验四 p99 438324/340438 µs"——为 exp4-89c780e 同一冻结 ELF 两角色的实测值（独立复算核对与判据行一致），非新旧版本比值（执行书 §6 警告成立，本地证据已按此口径登记）。

## 5. MuJoCo 4.0.0/4.0.1 成对回归冻结清单（2026-11-16 盘点，执行书 §8）

**关键缺口（决定回归可行性）**：固定源内的 MJCF（`kinematics/assets/alpha/robot_walk.xml`，sha256 `078693df…`，110 行已全文读核）是**纯运动学模型**——14 个 hinge 关节 + 1 个 trunk 自由关节，无 `<asset>`/`<geom>` 段、无地板与接触体、无执行器、无 `<option>` 段。4.0.1 修复的稀疏 Cholesky 缺陷作用于**约束 Jacobian 的 Newton 求解路径**，纯运动学模型不经过该路径——**本地资产无法承载成对物理回归**。带接触的物理模型（`robot_groundcontact_backlash.xml` + `scene_backlash.xml`）在外部 RL 仓库，不在固定源内（获取与许可确认=开放项）。kinematics crate 的 FK fixture（`fk_alpha.json`，64 样本）可承载的是**运动学回归**（MJCF→FK 对照），不是物理回归。

**资产哈希（11 文件，find+sort+sha256sum，已复核）**：MJCF `078693df…`；kinematics 源与测试 10 文件（Cargo.toml `a62537e0…`、lib.rs `790bad4e…`——注意 lib.rs:36 `include_str!` 把 MJCF 编译进 crate，改 XML 即改 crate 基线——mjcf.rs `3a80ce00…`、math.rs `d9f33b40…`、hand.rs `ce6b4c01…`、head.rs `e13f0385…`、tof.rs `ac7ca18b…`、fk_against_mujoco.rs `0d5857a0…`、perf_probe.rs `df95426f…`、fixtures/fk_alpha.json `dc7b69ac…`）；duck-sim `scripts/duck-sim` `027505db…`。

**成对回归执行前提（按执行书 §8，全部未决）**：①取得带接触的场景模型（外部 RL 仓库或自建等价接触场景，需说明与官方资产差异）；②MuJoCo 4.0.0 与 4.0.1 双版本运行环境（本地 pip 或容器，**环境选择留待用户确认**，本轮未安装）；③冻结输入序列与种子、每步记录 solver status/关节状态/接触力与穿透/基座倾角/物体位移/终态；④判定规则：任务终态或接触有效性翻转→先冻结新物理基准再继续算法对比；容差内浮点差异→保留旧结果为历史并标注版本。所有最终论文曲线只用声明的同一物理版本与模型哈希。

**上游归档哈希登记（补 2026-11-15 待办）**：`.tmp/microduck-upstream/microduck-d13be2c1a2f4b1e0b0e499b08b92f870518b1384.tar.gz` sha256 = `29de7e830a80d9c111ec5cd55aa228c0f534f8880329cf46df0aba3b1c3aa197`——固定 SHA `d13be2c1…` 的可复验锚点自此有两级（GitHub ref 重取 + 本地归档哈希）。
