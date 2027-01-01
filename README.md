<p align="center">
  <img src="crates/claw-gui/public/brand/claw-app-icon.png" width="128" height="128" alt="fsq-claw 应用标志：青紫色环绕六边形">
</p>

# fsq-claw

[![main 分支 CI](https://github.com/loopgap/fsq-claw/actions/workflows/quality.yml/badge.svg?branch=main)](https://github.com/loopgap/fsq-claw/actions/workflows/quality.yml?query=branch%3Amain) [![开发阶段：Beta](https://img.shields.io/badge/Stage-Beta-8b5cf6.svg)](docs/STATUS.md) [![界面：CLI、TUI、GPUI](https://img.shields.io/badge/Interfaces-CLI%20%7C%20TUI%20%7C%20GPUI-0e7490.svg)](#使用) [![平台：Windows 与 Linux](https://img.shields.io/badge/Platforms-Windows%20%7C%20Linux-475569.svg)](#构建-profile)

[![GPUI 需要 Rust ≥1.100](https://img.shields.io/badge/GPUI%20Rust-%E2%89%A51.100-b45309.svg?logo=rust&logoColor=white)](docs/DEV.md#开发工具链) [![实验工具需要 Python ≥3.15](https://img.shields.io/badge/Embodied%20Python-%E2%89%A53.15-306998.svg?logo=python&logoColor=white)](tools/embodied/pyproject.toml) [![Gateway 开发使用 TypeScript 5.9.3](https://img.shields.io/badge/Gateway%20TypeScript-5.9.3-3178c6.svg?logo=typescript&logoColor=white)](tools/typescript/package.json) [![License: MITNC-1.0](https://img.shields.io/badge/License-MITNC--1.0-52525b.svg)](LICENSE)

fsq-claw 是面向桌面和嵌入式 Linux 的 Rust Agent 运行时。你可以用 `claw` 在命令行或终端界面中对话，用 `claw-gpui` 打开原生桌面应用，也可以在 Linux 上启动无界面宿主。各入口通过 `RuntimeFacade` 共享工具授权、审计、确认和恢复机制。

项目处于 Beta 开发阶段。当前能力和验收范围见[项目状态](docs/STATUS.md)，安全保证和限制见[安全说明](SECURITY.md)。

[快速开始](#快速开始) · [选择构建档](#构建-profile) · [Microduck 离线巡检](#嵌入式与-microduck) · [质量与验证](#质量与验证) · [发布](#发布)

## 特性

- **上下文预算**为系统提示、工具定义和模型输出预留空间。超出硬预算时，运行时在请求模型前返回错误。工具调用和对应结果成组保留或移除，召回记忆作为不可信数据处理。
- **工具执行**由 `ExecutionKernel` 统一检查能力、风险、确认、超时和输出上限，并记录审计事件。Windows 通过 Job Object 约束子进程，Unix 使用进程组和 `rlimit`。这些约束只覆盖进程与资源管理。
- **确认与续跑**沿用原 `run_id`。宿主收到最终结果后发送 ACK。非幂等操作中断且外部结果未确定时，运行时保留现场，操作者需先核对外部状态。
- **状态恢复**可使用配置和文件覆盖前的备份。检查点和长期记忆数据库可生成带 SHA-256 清单的成对快照，保留空间需手动管理。

## 快速开始

安装 [rustup](https://rustup.rs) 和本机编译工具。仓库的 [Rust 工具链配置](rust-toolchain.toml) 固定主线编译器版本，其他依赖见[开发工具链](docs/DEV.md#开发工具链)。

在仓库根目录运行以下命令即可查看 CLI 帮助、状态和工具列表。默认构建使用 `pc-agent`，这三条命令无需配置模型。

```bash
cargo run --locked --bin claw -- --help
cargo run --locked --bin claw -- status
cargo run --locked --bin claw -- tool list
```

### 连接本地 Ollama

先启动 Ollama，确认本地已有可用模型。把以下内容合并到项目的 `.claw/config.toml`，将两处模型名改为实际安装的名称，按模型配置调整上下文窗口。

运行时先加载平台全局配置，再读取一个项目配置。当前目录的 `config.toml` 优先于 `.claw/config.toml`。Windows 的全局配置通常位于 `%APPDATA%\claw\config.toml`。

```toml
[agent]
model = "llama3.2:latest"
context_window = 32768

[providers.ollama]
base_url = "http://localhost:11434"
model = "llama3.2:latest"
enabled = true
api_format = "ollama"
```

在同一目录执行 `cargo run --locked --bin claw -- chat` 开始对话，输入 `:q` 退出。需要凭据时，运行时优先读取环境变量，再查系统凭据库和配置文件。请将密钥保存在版本库之外。

## 使用

运行 `cargo build --locked --release --bin claw` 后，默认产物位于 `target/release/`。以下命令假设该目录已加入 `PATH`，也可将 `claw` 替换为 `./target/release/claw` 或 Windows 上的 `.\target\release\claw.exe`。

```bash
claw chat                            # 交互式 Agent
claw chat --model llama3.2:latest    # 指定模型
claw tui                             # 终端界面
claw tool list                       # 查看工具
claw config show                     # 查看配置
claw memory search --query "项目约束" --limit 10
```

`memory store` 为运维旁路，默认不可达，需显式 `--allow-maintenance-write`；`memory clear` 经 `RuntimeFacade` 投影。

原生 GPUI 桌面应用由独立的 `claw-gui` 包构建。Linux 桌面依赖可参照 [CI 安装步骤](.github/workflows/quality.yml)。

```bash
cargo run --locked --release -p claw-gui --no-default-features --features native --bin claw-gpui
```

## 构建 profile

| Profile / feature | 用途 | 主要边界 |
|---|---|---|
| `pc-agent`（默认） | 桌面 CLI 和 TUI | 云模型、网络、Shell、进程约束、设备桥接和系统凭据库 |
| `win-dev` | Windows 轻量开发 | 保留 Shell 和系统凭据库，省去云模型、网络工具、TUI 和进程沙箱 |
| `linux-runtime` | Linux 命令行 | 云模型、网络、Shell、进程约束、设备桥接和系统凭据库，默认不含 `serve` |
| `linux-embedded` | 嵌入式 Linux 无界面宿主 | 含 `headless` 和设备桥接，省去云模型、网络工具、Shell、TUI、进程沙箱和系统凭据库 |
| `microduck` | Microduck 研究档 | 在 `linux-embedded` 上接入机器人健康巡检，运动需独立 socket 和显式授权 |
| `minimal` | 最小运行时基线 | SQLite 记忆、检查点和文件搜索，省去设备桥接与无界面宿主 |

选择一个高层 feature 决定编入哪些能力，用 Cargo profile 决定编译优化方式。选择非默认档时加 `--no-default-features`，例如 `cargo check --locked -p claw --no-default-features --features minimal`。准备好 [Linux 部署 SDK](docs/DEV.md#profile-与迁移验证) 后，可运行以下构建命令。

```bash
sh scripts/check-microduck-linux.sh               # 通用档
sh scripts/check-microduck-linux.sh --microduck   # 研究档，附只读采样器
sh scripts/check-microduck-linux.sh --microduck --profile release aarch64-unknown-linux-gnu
```

脚本默认用 `embedded-release` 优化体积。最后一条命令用 `release` 构建 ARM64 性能档，AMD64 对应 `x86_64-unknown-linux-gnu`。独立部署脚本对各档 AArch64 宿主执行 8 MiB 上限，主线 CI 对 `linux-embedded` 通用档执行 7 MiB 上限。产物目录和清单见[研究档构建说明](integrations/microduck/README.md#构建研究档)。

## 工作空间

| Crate | 职责 |
|---|---|
| `claw-api` | Provider、Tool、Memory、错误与执行语义契约 |
| `claw-config` | 分层 TOML、原子保存、preimage 回退与 OS keyring |
| `claw-runtime` | Agent、上下文、ExecutionKernel、graph checkpoint、状态备份 |
| `claw-tools` | 文件、搜索、shell、fetch、策略门与哈希链审计 |
| `claw-memory` | SQLite 长期记忆与一致性快照接口 |
| `claw-sandbox` | 有界子进程执行；不是 filesystem/network/syscall 隔离 |
| `claw-providers` | OpenAI / Anthropic / Ollama provider 实现与 retry wrapper |
| `claw-platform` | 集中 `#[cfg(target_os)]` 差异：path、process、signal、shell、env、perm |
| `claw-device-bridge` | TCP/UDP 设备传输与机器人安全状态机 |
| `claw-microduck` | Microduck 域扩展：经宿主扩展契约装配的只读健康与有界运动工具 |
| `claw-deploy-core` | 部署包组装与校验的纯 Rust 事实源（ELF/RUNPATH/NEEDED 解析） |
| `claw-probe-core` | 文件类健康探测事实源（存储台账、WAL 停止线、三态报告） |
| `claw-tui` | 终端界面 |
| `claw-gui` | 原生 GPUI 桌面界面（`claw-gpui` 二进制） |
| `xtask` | 部署包组装 / 静态校验 / 健康探测 / 部署契约门禁的构建端入口 |
| `services/gateway-rust` | 可选 Linux HTTP/SSE 网关（`claw-gateway`），对接 `claw serve` |

根包 `claw` 按 feature 组合以上组件。成员、版本和依赖以 [Cargo.toml](Cargo.toml) 为准。

## 嵌入式与 Microduck

Microduck 是具身运行时的机器人适配目标。开发机可选 x86_64 Linux，ARM64 部署见 [Radxa Zero 3W 指南](deploy/radxa-zero3w/README.md)。

在 Linux 上，`claw serve` 通过私有 Unix socket 接收请求。[Rust 网关](services/gateway-rust/README.md)提供 HTTP/SSE 接口和[浏览器控制台](deploy/radxa-zero3w/SKYDIVE-CONSOLE.md)，可查看请求准入、跟踪运行事件、确认动作和签收结果。查询 `robotd` 健康状态需要用 `--microduck` 构建，并在启动时提供 `--microduck-socket`。

- [离线巡检](docs/microduck-offline-quickstart.md)使用研究档和 FakeIo，演练提交 `microduck health`、读取结果和 ACK。
- [构建研究档](integrations/microduck/README.md#构建研究档)后，用随包的 `microduck_observe` 采集控制环频率。也可以在开发机运行 [MuJoCo 球体接触实验](integrations/microduck/README.md#球体接触对照实验)。
- [配对实验](integrations/microduck/README.md#原生与受管执行对照)在同一个 FakeIo 进程上比较直连和受管执行，保留相同的设备时限。
- [登记与对比实验](tools/embodied/README.md#登记核对和对比实验)时保留原始轨迹和收据。`trials.py compare` 比较失效和恢复次数，`trials.py check` 按[预设目标](tools/embodied/README.md#按目标复验一次实验)检查每次变化的顺序和时刻。

FakeIo 用于验证软件链路。实机运动、标定、设备镜像及硬件在环测试需在对应设备上单独验收。

## 质量与验证

按[开发工具链](docs/DEV.md#开发工具链)准备主线固定版本。日常开发可运行 `quick`，完整验收在干净工作树中运行 `all`。

```bash
python -B scripts/quality-check.py --stage quick
python -B scripts/quality-check.py --stage all --strict-git-state
```

本地报告保存在 `.sisyphus/evidence/`，日志保存在 `.tmp/quality/`。引用报告时请核对提交、锁文件、工作树状态及实际执行的门禁。各平台的二进制体积上限以[质量门禁](docs/QUALITY_GATES.md)为准。项目将长期跟踪相同功能和负载下的产物体积与运行性能，持续优化两者。

- [CI](https://github.com/loopgap/fsq-claw/actions/workflows/quality.yml) 在面向 `main` 的 PR 上运行，覆盖 Windows 和 Linux 测试矩阵、恢复、形式化模型、审计、GUI、二进制架构与体积等检查。打开对应运行的 `Quality Gate Evidence` 查看汇总。
- [Deployment Script Contracts](https://github.com/loopgap/fsq-claw/actions/workflows/deploy-contracts.yml) 由维护者手动触发，在 Linux 上构建探针并验证部署脚本。

## 文档

| 文档 | 内容 |
|---|---|
| [运行时架构](docs/CLAW_RUNTIME_ARCHITECTURE.md) | 共享执行路径、组件边界与迁移 |
| [SECURITY.md](SECURITY.md) | 安全保证、限制与剩余风险 |
| [DEV.md](docs/DEV.md) | 开发规范、构建环境与 profile 验证 |
| [QUALITY_GATES.md](docs/QUALITY_GATES.md) | 门禁构成、证据规则与容器化验证 |
| [STATUS.md](docs/STATUS.md) | 当前状态、已知缺口与证据解析 |
| [RELEASING.md](docs/RELEASING.md) | 发布流程与产物边界 |
| [界面评审](docs/UI_UX_SCORECARD.md) | 实际操作、可访问性、界面表现与性能验收 |
| [AGENTS.md](AGENTS.md) | AI/协作规范（唯一规范源） |

## 发布

维护者在目标分支上选择同一提交已成功的 CI 运行，将其运行编号作为 `quality_run_id` 传给 [Release Candidate Promotion](https://github.com/loopgap/fsq-claw/actions/workflows/release-candidate.yml)。工作流核验来源和各平台产物，组装 CLI 包、软件物料清单（SBOM）、许可材料与发布清单，上传为未发布的 Actions 候选包。

候选包经人工核验后，按[发布与产物](docs/RELEASING.md)流程发布到 [GitHub Releases](https://github.com/loopgap/fsq-claw/releases)。

## License

MIT + NO CLAUDE License（`MITNC-1.0`，source-available，非 OSI 开源；对除 Anthropic, PBC 及其关联方外的所有人按 MIT 条款授权；见 [`LICENSE`](LICENSE) 与 [the-shop/mitnc](https://github.com/the-shop/mitnc)）。第三方依赖保留各自许可，发布合规材料由 `scripts/generate-release-compliance.py` 生成。
