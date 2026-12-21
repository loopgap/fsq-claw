# 主线 Agent 与镜像边界

本文只描述当前主线实现和测试镜像应保留的最小范围，避免把可 SSH 注入的调试资产固化进镜像。

## 主线 Agent

入口在 `crates/claw-runtime/src/agent/`：

- `mod.rs`：`Agent` 循环与 `AgentConfig`。`for_embedded()` 将迭代压到 5、并发 1、重试 1，关闭 reflection/thinking，并收紧上下文预算。
- `process.rs`：持久化执行状态机，使用 `AgentCheckpoint`/`AgentCheckpointPhase`，覆盖工具待执行、恢复和不确定效果。
- `compression.rs`：上下文压缩只保留硬预算驱逐路径；默认 Agent 不额外启用压缩预算。
- `tools.rs`、`reflection.rs`、`skill_model.rs`、`kgr.rs`：工具执行、反思、技能模型和推理步骤，均通过配置/预算约束。

工具注册在 `crates/claw-tools/src/registry.rs`：

- 默认内置：`FileTool`、`GrepTool`、`GlobTool`，启用 `network` 时加 `FetchTool`。
- `PcAgent` 才注册 `ShellTool`；`EmbeddedAgent` 明确不注册 shell/bash，只读文件工具。
- 最新工作树改动删除 `crates/claw-tools/src/bash.rs` 和 `microduck_interact.rs`，同时收紧 `shell.rs`/`fetch.rs`，方向是减少专用交互工具、把能力收敛到通用工具与显式配置。

运行时画像在 `src/commands.rs::runtime_profile()`：同时启用桌面与嵌入式标记时桌面优先；纯 `linux-embedded`/`minimal` 构建走嵌入式预算。

## 镜像最小边界

应固化进镜像：

- `claw` 宿主进程、`claw-gateway`、私有共享库；
- Microduck 运行时：`robotd`、`/opt/robot`、`models/`、ONNX runtime、`skills/` 与 `claw-host` Microduck drop-in；
- 首启 LAN Gateway 脚本与 systemd/timer/dispatcher；
- `fsq-network-watchdog.timer`：30 秒周期；仅当 NetworkManager 状态为 `disconnected/unavailable/unknown/asleep` 时尝试 Wi-Fi 恢复，`connected/connecting` 不动作；未做真实断网注入，避免验证时丢失 SSH；
- `fsq-camera-snapshot`：固定 IMX219 `exposure=4095,gain=8192` 的抓拍入口；
- 网络、SSH、Avahi、蓝牙、相机/NPU 内核与固件等必须在本机启动的能力；
- `config/` 与运行时 `skills/` 目录，保持配置路径可用。

不应固化，走 SSH 注入：

- `tests/`（FakeIo、API47、ONNX、preflight、camera/network 测试脚本）；
- `board/`（安装、预检、health probe 等诊断脚本）；
- 其余只服务于一次性诊断的文档/脚本。

Microduck 是长期产品面，不属于可删的测试特化；`--fake` 只是当前测试镜像的 robotd 运行模式。

## 构建开关

`deploy/radxa-zero3w/image/build.sh`：

- `ROBOTD_REQUIRED=1`（默认）：安装并启用 `robotd`、`/opt/robot` 与 Microduck drop-in。
- `BAKE_TEST_ASSETS=0`（默认）：不安装 tests/board 诊断脚本；ONNX wheel、模型、fixture、skills 仍保留。
- 需要完整诊断镜像时显式传 `BAKE_TEST_ASSETS=1`。

`verify-security.sh` 支持 `IMAGE_VARIANT=lean`：允许 tests/board 不存在，但仍校验 robotd、服务、LAN、TLS、权限、NPU/camera overlay 等运行时安全面。
