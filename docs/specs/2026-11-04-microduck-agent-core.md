# Microduck Agent 核心改造方案

> 状态（2026-12-19）：历史快照，部分内容已被后续设计取代。当前事实以 [STATUS.md](../STATUS.md) 与 [CLAW_RUNTIME_ARCHITECTURE.md](../CLAW_RUNTIME_ARCHITECTURE.md) 为准。

2026-11-04。目标平台是 Linux x86_64 和 Linux AArch64。Windows x64 用于现有项目开发和协议单测。首个设备是官方 Pollen Robotics Microduck，板卡、系统镜像和运行中的 `robotd` 版本在联调时以实物为准。

后续网关迁移、Python 实验、子代理分工和验收顺序见 [Rust 生产后端与 Python 验证层重构方案](2026-11-05-rust-backend-python-validation.md)。

## 代码如何归属

| 位置 | 负责的工作 |
| --- | --- |
| 主工作区的 Rust runtime | 保留 `RuntimeFacade`、`RuntimeLease::bind_agent`、`ExecutionKernel`、`ToolRegistry`、`PolicyGate`、审计和恢复。无界面宿主通过 facade 提交、取消和确认原始 run，记录和订阅沿用现有契约。 |
| `claw-device-bridge` | 放设备协议和读回状态。Microduck 通过 Unix socket 调用 `robotd`，通用核心只接收已注册的工具和结构化结果。其他板卡可走自己的适配器。 |
| Microduck 官方 daemon | `robotd` 保留 50 Hz 步态推理、舵机总线和本机安全约束。媒体、网络配置和更新分别由官方服务管理。 |
| 可选的 Go 服务 | 为一个配置好的 Rust 宿主提供认证的 HTTP、SSE 和模型转发。每个设备可以启动自己的宿主和网关，run 决策由 Rust 负责。 |
| Python 工具 | 在独立环境中回放和评测 NDJSON 运行事件，生成 Skill 草稿。Microduck 仿真与训练使用上游 `microduck_rl` 的环境。 |

Microduck 的控制 socket 用 JSON-RPC 2.0，每行一个对象。`robot.health` 是官方更新健康检查使用的读取接口。首批只接这一个方法，保留 `healthy`、`degraded`、`reason` 和可选 SoC 温度。每次新建一条连接，连接、写入和读取共享一个截止时间，响应上限 16 KiB。受信宿主通过 `--microduck-socket` 选定 socket，Agent 工具只能请求固定健康查询。能够访问完整 `robotd` socket 的进程拥有更多能力，部署要实测官方 socket ACL。需要隔离时，在有权限的宿主进程内固定允许的 RPC 方法，把设备 socket 与模型、任意脚本和插件进程隔开。[协议源码](https://github.com/pollen-robotics/microduck/blob/d13be2c1a2f4b1e0b0e499b08b92f870518b1384/duck-ipc-proto/src/lib.rs) · [robotd 实现](https://github.com/pollen-robotics/microduck/blob/d13be2c1a2f4b1e0b0e499b08b92f870518b1384/robotd/src/main.rs) · [官方控制设计](https://github.com/pollen-robotics/microduck/blob/d13be2c1a2f4b1e0b0e499b08b92f870518b1384/docs/design/robotd-design.md)

## 参考实现、Skill 和 RPent

- **离线参考** 旧 `light-claw` 的 `RuntimeLimits` 和 `ByteBudget` 提供队列及数据大小约束的参考。主仓沿用 `RuntimeFacade` 与 `ExecutionKernel` 的并发上限，并在 Unix socket 处检查单帧字节数。旧 SQLite schema、`claw-run-store` 和故障替身保存在离线备份，现有 run、审计和恢复继续使用主仓的 SQLite 实现。COBS、MCU lease 和 epoch 归属原 MCU 适配器。
- **Skill** 沿用 `SkillTemplate`、`SKILL.md` 和现有加载器。首先提供只读巡检 Skill，说明如何读取健康状态、区分未知测量、输出可追溯结果。宿主注册工具，Skill 声明所需能力和允许工具。每个工具仍由 registry 与 policy 实际校验。只加载当前任务需要的内容，按上下文预算截断，保留最新请求、固定消息和完整的 Assistant/Tool 消息组。
- **RPent** 参考其 planner、环境与动作工具的分离。用同一工具契约接官方仿真、测试替身和实物，任务成功由观测或操作员确认。把 Python 侧轨迹和反思导出成带来源、设备和版本的经验草稿，经现有 ECC 审阅后进入可召回记忆。RPent 的机械臂动作、VLA 和仿真进程只在外部开发环境按需启用。[架构](https://rpent.readthedocs.io/en/latest/rst_source/development/architecture.html) · [核心接口](https://rpent.readthedocs.io/en/latest/rst_source/development/interfaces.html) · [记忆设计](https://rpent.readthedocs.io/en/latest/rst_source/development/memory.html)
- **ROS 2 Actions** 参考其动作 ID、接收回执、取消请求和最终结果之间的区分。Microduck 适配器用 `action_id` 核对入队回执，通过独立观测判定结果。丢失回执时由已有运行记录保留不确定状态。[ROS 2 Actions 设计](https://design.ros2.org/articles/actions.html)

## 实施与验收顺序

1. **读健康状态。** 先通过小型协议测试，再用 x86_64 上的官方仿真验证真实 socket。对照 `robotctl health`。无设备、超时、错误 ID、错误版本、缺字段和超长帧都必须明确失败。设备报告不健康仍是有效观测。
2. **跑通无界面 Agent。** 从 `linux-embedded` 起步，提供一次性调用或单进程宿主，复用 `RuntimeServices` 和 `RuntimeFacade`。现有 profile 未编入 cloud provider，需要在宿主注入受控 `Provider`。先用确定性 provider 证明一次请求可以查询健康并返回结果，再按需接带认证的远程 provider。部署默认单 run，工具有界并发、截止时间和输出字节上限。状态和审计放持久分区。测试同一请求重放、取消、恢复和重启。此时即可迁移开发资源到 Linux AArch64 并记录板端资源基线。
3. **逐项接动作。** 核对官方版本的控制权、看门狗和状态事件。官方连续速度意图可由其他客户端覆盖，发出通知无终态回执。离散请求的接受回包也需另查动作结果。Claw 必须先持久化 `Prepared`，失去结果证据时记录 `Uncertain`，恢复时不自动重放。只有经批准的控制权互斥、时限、动作范围、完成证据和真机硬件在环验证都具备时，才开放动作。以实测区分停止意图、静止和硬件急停。审批绑定设备身份、固件、校准、动作参数及运行时快照。
4. **测量后裁剪。** 先确认两个 ELF 的架构、ABI 和特性树。板端记录启动到可接收请求的耗时、空闲/峰值 RSS、CPU、SQLite WAL 和日志增长、端到端 p95/p99。对比启动 Agent 前后 `robotd` 的循环耗时、漏周期和温度。先排除桌面功能、重模型和空闲轮询，再按实测调整 worker 数与 SQLite 连接数。现有 AArch64 5 MiB 是构建门槛，内存和延迟预算由目标板带着官方 daemon 实测后设定。固定构建输入、锁文件哈希和产物哈希留证。
5. **补交互层。** 用稳定后的运行、确认和事件接口接回控制台、TUI 和 GUI。前端只提交请求、接收状态和记录人工决定。

## 开发环境

Linux x86_64 用于跑单元测试、官方仿真和交叉构建。正式构建使用固定镜像中的 Rust 1.99.1、GNU 链接器和 glibc 2.31 sysroot。下列命令在主工作区运行，构建脚本默认生成双架构产物。[构建环境](../DEV.md#profile-与迁移验证) · [仓库质量工作流](../../.github/workflows/quality.yml)

```bash
cargo +1.99.1 test --locked -p claw-device-bridge microduck::tests
sh scripts/check-microduck-linux.sh
```

构建脚本检查 ELF、glibc 符号、动态依赖和 AArch64 的 5 MiB 上限。Microduck 上游板端测试将 AArch64 产物的 glibc 符号版本限制在 2.31，运行环境使用 Debian 13。[Microduck 板端测试](https://github.com/pollen-robotics/microduck/blob/main/scripts/board-test.sh)

按官方文档准备 `microduck`、`microduck_rl`、MuJoCo 和 ONNX Runtime，在独立工作目录运行仿真。先用 `DUCK_SIM_VIEWER=0 scripts/duck-sim` 和 `scripts/duck-sim ctl health` 检查官方服务，再到 fsq-claw 工作区通过同一个 socket 对照读取结果。用固化的 upstream commit 和实际 `robotd` 版本记录联调证据。[Microduck 官方仿真](https://github.com/pollen-robotics/microduck/blob/main/docs/robot/simulation.md)

```bash
FSQ_MICRODUCK_TEST_SOCKET="$HOME/.cache/duck-sim/duck-a.sock" \
  cargo +1.99.1 test --locked -p claw-device-bridge reads_running_robotd \
  -- --ignored --nocapture
```
