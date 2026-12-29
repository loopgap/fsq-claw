<p align="center">
  <img src="crates/claw-gui/src/native/icons/128x128.png" width="96" alt="fsq-claw 图标">
</p>

# fsq-claw

[![License: MITNC-1.0](https://img.shields.io/badge/License-MITNC--1.0-red.svg)](LICENSE)
[![Rust 1.100.1](https://img.shields.io/badge/Rust-1.100.1-orange.svg)](rust-toolchain.toml)
[![Quality](https://github.com/loopgap/fsq-claw/actions/workflows/quality.yml/badge.svg)](https://github.com/loopgap/fsq-claw/actions/workflows/quality.yml)

fsq-claw 是一个面向桌面和嵌入式 Linux 的 Rust Agent 运行时（CLI 二进制名 `claw`，GUI 二进制名 `claw-gpui`）。无界面宿主、CLI、TUI 和原生 GPUI GUI 共用同一条执行路径（`RuntimeFacade` → `RuntimeServices` → `ExecutionKernel`）：编译期 profile 决定设备编入哪些能力，工具授权、审计和崩溃恢复由运行时统一负责。

> **项目状态**：`0.0.1-beta.1`，开发中。当前可核对能力与已知缺口见 [STATUS.md](docs/STATUS.md)；安全保证与限制见 [SECURITY.md](SECURITY.md)。进程沙箱是有界子进程执行，不是完整隔离；交叉编译检查不等于设备实机验证。

## 特性

- **硬上下文预算**：为系统提示、工具定义和模型输出预留空间，超出必需消息预算时在调用 provider 前失败；Assistant 工具调用与对应 Tool 结果作为原子消息组保留或淘汰。
- **记忆降权**：召回内容作为不可信的 `User` 数据进入上下文，不获得系统指令权限。
- **统一执行边界**：工具能力、风险分级、确认、超时、输出上限和审计由内核集中执行；中高风险工具在 CLI/TUI/GUI 中都会明确请求确认。
- **持久续跑**：Agent checkpoint 与工具 graph run 记录确认点、已提交结果、不确定副作用和最终响应终态；续跑使用原 `trace_id`/`run_id`，最终响应在宿主明确 ACK 后才清除。非幂等工具的外部副作用边界附近中断时不自动重试。
- **分层恢复**：配置保留 5 份 preimage，文件覆盖保留相邻 preimage，checkpoint 与长期记忆数据库生成带 SHA-256 manifest 的成对一致性快照（成对备份的自动保留与回收尚未接通，空间不足时报告容量错误并保留旧备份）。
- **平台进程约束**：Windows 清理继承环境、限制时间和输出，用 Job Object 约束内存与进程树；Unix 使用进程组和 `rlimit`。
- **一套运行时，多种形态**：桌面默认 `pc-agent`；嵌入式 `linux-embedded` 不编入 shell、云 provider、TUI、网络工具、进程沙箱和 keyring；Linux 无界面宿主经私有 Unix socket 服务，可选 Rust 网关提供 HTTP/SSE 和模型转发。

## 快速开始

需要 [rustup](https://rustup.rs)；工具链由 [`rust-toolchain.toml`](rust-toolchain.toml) 固定为 Rust 1.100.1，首次构建自动安装。默认 capability profile 为 `pc-agent`。

依赖的预计支持范围、推荐版本和复现 pin 见 [开发工具链](docs/DEV.md#开发工具链)。本机 2026-12-29 探测的 stable 为 Rust 1.101.0，可用于开发兼容性验证；正式门禁仍使用仓库 pin。项目尚未建立最低 Rust 版本的完整验证矩阵，“预计支持该版本及以上”仅限声明的兼容范围，不保证所有未来版本。

```bash
cargo build --locked --release
./target/release/claw --help        # Windows: .\target\release\claw.exe
./target/release/claw status
```

配置按 **平台全局配置 → 项目配置** 叠加，项目配置优先。Windows 全局路径通常是 `%APPDATA%\claw\config.toml`；项目路径依次查找 `./config.toml` 和 `./.claw/config.toml`。

使用本地 Ollama 的最小项目配置（无需把云 API key 写入文件）：

```toml
[agent]
model = "llama3.2:latest"
context_window = 32768

[providers.ollama]
base_url = "http://localhost:11434"
model = "llama3.2:latest"
enabled = true
api_format = "openai"
```

运行时凭据按 **环境变量 > OS 凭据库 > 配置文件** 解析，高优先级命中即覆盖。桌面 profile 编入 `config-keyring`（OS 原生 keyring）；keyring 不可用时回退配置、不阻塞启动。env/keyring 解析得到的密钥是运行时瞬态，不写回配置层；不要把明文凭据提交到版本库。

## 使用

```bash
claw chat                            # 交互式 Agent
claw chat --model llama3.2:latest    # 指定模型
claw tui                             # 终端界面
claw tool list                       # 查看工具
claw config show                     # 查看配置
claw memory search --query "项目约束" --limit 10
```

`memory store` 为运维旁路，默认不可达，需显式 `--allow-maintenance-write`；`memory clear` 经 `RuntimeFacade` 投影。

原生 GPUI 桌面界面（二进制 `claw-gpui`，发行态无控制台窗口）：

```bash
cargo build --locked --release -p claw-gui --no-default-features --features native --bin claw-gpui
./target/release/claw-gpui           # Windows: .\target\release\claw-gpui.exe
```

若进程在非幂等工具的外部副作用边界附近中断，运行时不会自动重试；操作者应先核对外部状态，再决定如何结束该 pending run。

## 构建 profile

| Profile / feature | 用途 | 主要边界 |
|---|---|---|
| `pc-agent`（默认） | Windows/桌面完整运行 | 云 provider、网络、shell、TUI、sandbox、keyring |
| `win-dev` | Windows 轻量开发 | 无云 provider、网络、TUI 与 sandbox |
| `linux-runtime` | Linux x86_64 服务运行 | 云 provider、网络、shell、sandbox、keyring；无 TUI |
| `linux-embedded` | 嵌入式 Linux 基线 | 文件只读能力与 device bridge；不编入 shell/cloud/TUI/network/sandbox/keyring |
| `microduck` | Microduck 研究档 | 在 `linux-embedded` 上装配设备扩展，支持只读巡检，运动需独立 socket 和显式授权 |
| `minimal` | 最小运行时基线 | SQLite memory/checkpoint 与 file/search；额外排除 platform 和 device bridge |

生产构建只选择一个高层 capability profile。嵌入式构建必须 `--no-default-features`；`--all-features` 仅用于仓库全量兼容性检查（桌面 profile 有意优先），不能当作嵌入式产物。交叉编译与产物检查见 [DEV.md](docs/DEV.md#profile-与迁移验证)：

```bash
sh scripts/check-microduck-linux.sh               # 通用档
sh scripts/check-microduck-linux.sh --microduck   # 研究档，附只读采样器
sh scripts/check-microduck-linux.sh --microduck --profile release aarch64-unknown-linux-gnu
```

脚本默认用 `embedded-release` 优化体积。最后一条命令用 `release` 构建 ARM64 性能档，AMD64 对应 `x86_64-unknown-linux-gnu`。各档的 ARM64 宿主都要通过脚本的 8 MiB 检查，CI 对 `linux-embedded` 通用档另有 5 MiB 限额。产物目录和清单见[研究档构建说明](integrations/microduck/README.md#构建研究档)。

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

根 package `claw`（CLI 二进制）按 feature profile 组合以上 crate；成员列表以根 `Cargo.toml` 的 `[workspace] members` 为准。

## 嵌入式与 Microduck

具身版（Embodied）与桌面版共用执行契约。Microduck 是具身版的机器人适配目标，[Radxa Zero 3W](deploy/radxa-zero3w/README.md) 是它的 ARM64 板端部署目标。开发机可选 x86_64。构建时分别选择设备能力和优化档，验收时记录实际运行条件。[分层与构建边界](docs/CLAW_RUNTIME_ARCHITECTURE.md#8-profile-与-feature-边界)

Linux 宿主用 `claw serve` 暴露私有 Unix socket。[Rust 网关](services/gateway-rust/README.md)把 HTTP/SSE 转给同一用户的宿主。查询 `robotd` 健康状态需要用 `--microduck` 构建，通用 `linux-embedded` 档只提供无设备适配的宿主。

- [离线巡检](docs/microduck-offline-quickstart.md)使用研究档和 FakeIo，演练提交 `microduck health`、读取结果和 ACK。
- [构建研究档](integrations/microduck/README.md#构建研究档)后，用随包的 `microduck_observe` 采集控制环频率。也可以在开发机运行 [MuJoCo 球体接触实验](integrations/microduck/README.md#球体接触对照实验)。
- [配对实验](integrations/microduck/README.md#原生与受管执行对照)在同一个 FakeIo 进程上比较直连和受管执行，保留相同的设备时限。
- [登记与对比实验](tools/embodied/README.md#登记核对和对比实验)时保留原始轨迹和收据。`trials.py compare` 比较失效和恢复次数，`trials.py check` 按[预设目标](tools/embodied/README.md#按目标复验一次实验)检查每次变化的顺序和时刻。

FakeIo 结果不能作为真机验收；设备发布前还需设备镜像与硬件在环测试。

## 质量与验证

```bash
python -B scripts/quality-check.py --stage quick   # 快速检查
python -B scripts/quality-check.py --stage all     # 证据型全量门禁
```

`--stage all` 覆盖 workspace、恢复、安全、profile、硬件、GUI、治理和仓库卫生阶段。本仓库不在文档中固化门禁计数、得分或日期：当前证据是 `.sisyphus/evidence/` 中 `runStartedUtc` 最新的 `quality-check-*.json`，解析规则见 [STATUS.md](docs/STATUS.md)；任何 `VERIFIED` 报告只对它绑定的那个提交有效。治理门（`--gate governance-contract`，内调发布元数据校验）、root-hygiene 预算与安全清单、容器化门禁等细节见 [QUALITY_GATES.md](docs/QUALITY_GATES.md)。

CI（`.github/workflows/quality.yml`）对格式、Clippy、rustdoc、治理、profile 感知测试、恢复与硬件契约、二进制架构/体积、GPUI 入口、审计等设硬门。本地门禁通过不等于外部发布。

## 文档

| 文档 | 内容 |
|---|---|
| [运行时架构](docs/CLAW_RUNTIME_ARCHITECTURE.md) | 共享执行路径、组件边界与迁移 |
| [SECURITY.md](SECURITY.md) | 安全保证、限制与剩余风险 |
| [DEV.md](docs/DEV.md) | 开发规范、构建环境与 profile 验证 |
| [QUALITY_GATES.md](docs/QUALITY_GATES.md) | 门禁构成、证据规则与容器化验证 |
| [STATUS.md](docs/STATUS.md) | 当前状态、已知缺口与证据解析 |
| [RELEASING.md](docs/RELEASING.md) | 发布流程与产物边界 |
| [UI_UX_SCORECARD.md](docs/UI_UX_SCORECARD.md) | 交互与可访问性评分规范 |
| [AGENTS.md](AGENTS.md) | AI/协作规范（唯一规范源） |

## 发布

二进制、安装包、SBOM、第三方许可清单与校验和只发布到 **GitHub Releases**，不进入源码树。发布候选由手动触发的 `release-candidate.yml` 绑定同提交 CI 证据组装，人工核验后经 `gh release create` 上传；完整流程与当前边界见 [RELEASING.md](docs/RELEASING.md)。

## License

MIT + NO CLAUDE License（`MITNC-1.0`，source-available，非 OSI 开源；对除 Anthropic, PBC 及其关联方外的所有人按 MIT 条款授权；见 [`LICENSE`](LICENSE) 与 [the-shop/mitnc](https://github.com/the-shop/mitnc)）。第三方依赖保留各自许可，发布合规材料由 `scripts/generate-release-compliance.py` 生成。
