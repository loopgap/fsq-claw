# Claw

Claw 是一个面向桌面和嵌入式 Linux 的 Rust Agent 运行时。无界面宿主、CLI、TUI 和 Tauri GUI 共用 `RuntimeFacade`、`RuntimeServices` 和 `ExecutionKernel`。编译期 profile 选择设备所需的功能，工具授权、审计和崩溃恢复由运行时负责。

项目不把“进程沙箱”描述成完整隔离，也不把交叉编译描述成设备实机验证。安全边界和剩余风险见 [SECURITY.md](SECURITY.md)，完整设计见 [运行时架构](docs/CLAW_RUNTIME_ARCHITECTURE.md)。当前收口进度与已知缺口见 [STATUS.md](docs/STATUS.md)。

## 当前能力

- 硬上下文预算：为系统提示、工具定义和模型输出预留空间；超出必需消息预算时在调用 provider 前失败。
- 结构保持：Assistant 工具调用与对应 Tool 结果作为原子消息组保留或淘汰。
- 记忆降权：召回内容作为不可信的 `User` 数据进入上下文，不获得系统指令权限。
- 统一执行边界：工具能力、风险分级、确认、超时、输出上限和审计由内核集中执行。
- 持久续跑：核心 Agent 工具入口共用 graph；Agent checkpoint 与工具 graph run 记录确认点、已提交结果、不确定副作用和最终响应终态；续跑使用原 `trace_id` / `run_id`，最终响应在宿主明确 ACK 后才清除。GUI 的完整收口状态以 [STATUS.md](docs/STATUS.md) 为准。
- 分层恢复：配置保留 5 份 preimage；文件覆盖保留相邻 preimage；checkpoint 与长期记忆数据库各保留 3 份带 SHA-256 manifest 的一致性快照。
- Windows 进程约束：清理继承环境、限制时间和输出，并使用 Job Object 约束内存及进程树；Unix 使用进程组和 `rlimit`。
- 嵌入式 profile：默认不编入 shell、云 provider、TUI、网络工具、进程沙箱和 keyring。
- Linux 无界面宿主通过私有 Unix socket 使用同一个运行时。可选 Go 网关提供 HTTP、SSE 和模型转发，Microduck 首个 Skill 读取 `robotd` 健康状态。[启动说明](docs/DEV.md#linux-无界面宿主)

## 快速开始

需要仓库 CI 固定的 Rust 1.99.1 工具链。仓库默认 capability profile 是 `pc-agent`。

```powershell
cargo build --locked --release
./target/release/claw.exe --help
./target/release/claw.exe status
```

配置按“平台全局配置 → 项目配置”叠加，项目配置优先。Windows 全局路径通常是 `%APPDATA%\claw\config.toml`；项目路径依次查找 `./config.toml` 和 `./.claw/config.toml`。

下面是使用本地 Ollama 的最小项目覆盖配置；无需把云 API key 写入文件：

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

桌面 profile 启用 OS 原生 keyring。云 provider 凭据应由宿主通过 `CredentialStore` 写入系统凭据库；配置中的明文 `api_key` 仅用于兼容迁移，不应提交到版本库。

## 使用

```powershell
# 交互式 Agent
./target/release/claw.exe chat

# 指定模型
./target/release/claw.exe chat --model llama3.2:latest

# TUI
./target/release/claw.exe tui

# 查看工具与配置
./target/release/claw.exe tool list
./target/release/claw.exe config show

# 记忆操作
./target/release/claw.exe memory search --query "项目约束" --limit 10
```

`chat`、TUI 和 GUI 在需要执行中高风险工具时会明确请求确认。若进程在非幂等工具的外部副作用边界附近中断，运行时不会自动重试；操作者应先核对外部状态，再决定如何结束该 pending run。

## 构建 profile

| Profile / feature | 用途 | 主要边界 |
|---|---|---|
| `pc-agent`（默认） | Windows/桌面完整运行 | 云 provider、网络、shell、TUI、sandbox、keyring |
| `win-dev` | Windows 轻量开发 | 无云 provider、网络、TUI 与 sandbox |
| `linux-runtime` | Linux x86_64 服务运行 | 云 provider、网络、shell、sandbox、keyring；无 TUI |
| `linux-embedded` | 嵌入式 Linux 基线 | 文件只读能力与 device bridge；不编入 shell/cloud/TUI/network/sandbox/keyring |
| `minimal` | 最小运行时基线 | SQLite memory/checkpoint 与 file/search；额外排除 platform 和 device bridge |

生产构建应只选择一个高层 capability profile。嵌入式构建必须使用 `--no-default-features`；仅为仓库全量兼容性检查使用 `--all-features`，此时桌面 profile 有意优先，不能把该组合当作嵌入式产物。

在固定的 Linux 构建镜像中运行脚本，生成并检查 x86_64 与 AArch64 产物。[构建环境](docs/DEV.md#profile-与迁移验证)

```bash
sh scripts/check-microduck-linux.sh
```

CI 会使用真实 AArch64 GNU linker 生成并检查 ELF 架构，且对该产物执行 5 MiB 上限门禁。这只证明可链接产物及体积，不证明目标设备的驱动、时序、功耗或可靠性；发布前仍需 QEMU（适用时）和设备 HIL 验证。

## 工作空间

| Crate | 职责 |
|---|---|
| `claw-api` | Provider、Tool、Memory、错误与执行语义契约 |
| `claw-config` | 分层 TOML、原子保存、preimage 回退与 OS keyring |
| `claw-runtime` | Agent、上下文、ExecutionKernel、graph checkpoint、状态备份 |
| `claw-tools` | 文件、搜索、shell、fetch、策略门与哈希链审计 |
| `claw-memory` | SQLite 长期记忆与一致性快照接口 |
| `claw-sandbox` | 有界子进程执行；不是 filesystem/network/syscall 隔离 |
| `claw-device-bridge` | TCP/UDP 设备传输与机器人安全状态机 |
| `claw-providers` | OpenAI / Anthropic / Ollama provider 实现与 retry wrapper |
| `claw-channels` | 渠道实现（当前为 CLI channel） |
| `claw-telegram` | Telegram bot 集成 |
| `claw-platform` | 集中 `#[cfg(target_os)]` 差异：path、process、signal、shell、env、perm |
| `claw-tui` | 终端界面 |
| `claw-gui` | Tauri + React 桌面界面 |

另有根 package `claw`（CLI 二进制），它按 feature profile 组合以上 crate。成员列表以根 `Cargo.toml` 的 `[workspace] members` 为准。

## 验证与文档

```powershell
pwsh -NoProfile -File scripts/quality-check.ps1 -Stage quick
pwsh -NoProfile -File scripts/quality-check.ps1 -Stage all
```

`-Stage all` 是证据型全量门禁，会覆盖 workspace、恢复、安全、profile、硬件、GUI、治理和仓库卫生阶段。GUI 阶段包含锁定安装、TypeScript、ESLint、Vitest、构建、依赖审计和 UI/UX scorecard；`crates/claw-gui` 的 `npm run build` 还会执行 `check:tailwind4`，验证 Tailwind CSS 4 生成物。治理阶段还会调用 `scripts/check-release-metadata.ps1`，从 `cargo metadata --locked --no-deps` 与 GUI 清单读取版本/仓库元数据，并要求 workspace 包、`package.json`、`package-lock.json` 与 Tauri 配置保持一致。当前锁文件固定 `tailwindcss` 与 `@tailwindcss/vite` 为 4.3.3，并以 `@import "tailwindcss"` 作为入口。

UI/UX scorecard 的最低分（默认 90）只是可重复的交互与可访问性门禁，不等于发布资格。本文件不固定门禁计数、得分或日期：当前证据是[质量证据目录](.sisyphus/evidence/)中 `runStartedUtc` 最新的 `quality-check-*.json`，其 `status`、`score`、`applicableGates`、commit、锁文件 hash 与 `repository.cleanStateStable` 是唯一可引用的事实（`docs/STATUS.md` 有同一解析规则）。任何标记 `VERIFIED` 的报告只对它自身绑定的那个提交有效，历史全量报告保留在同一目录仅供追溯，不能作为当前状态。`releaseEligible=false` 是本地 attestation 的预期结果，不能替代匹配的 CI artifact 证据。

root-hygiene 只管理生成/临时状态，不在文档中固化会随构建变化的当前占用。受管 scope 和预算如下；每个 scope 先检查单项上限，再检查合计上限：

| Scope | 用途 | 单项预算 |
|---|---|---:|
| `target` | Rust 构建产物 | 7,168 MiB（7 GiB） |
| `.tmp` | 测试、质量门禁和其他临时输出 | 1,024 MiB（1 GiB） |
| `crates/claw-gui/node_modules` | GUI 锁定安装依赖 | 512 MiB |
| `crates/claw-gui/dist` | GUI 构建输出 | 64 MiB |
| `.sisyphus/evidence` | 质量与协作证据（受保护，不自动清理） | 64 MiB |

上述 scope 的 managed total 预算为 8,192 MiB（8 GiB）；单项预算之和可以高于合计预算，合计仍是硬上限。日志、memory、output、audit、checkpoint、backup、recovery/quarantine 等运行时受保护状态不属于该清理预算。安全清单包括：根目录必须是仓库内的 canonical 非 reparse 目录，且根目录及父路径不能是 reparse point；受管路径必须解析在该根目录内；扫描跳过 reparse point 并拒绝越界；缺失 scope 按零计量，非目录、扫描错误或越界按失败处理；根目录临时文件模式和未忽略的额外 `target*` 目录会失败；`.sisyphus/evidence` 只计量、不自动删除。预算是守卫，不是当前占用或发布证据。

当前候选只定义本地质量证据；匹配的真实 CI workflow/artifact 仍未执行，不等同于外部发布。仓库现已包含根目录 MIT `LICENSE`、治理检查 `scripts/check-release-metadata.ps1`、本地合规材料生成入口 `scripts/generate-release-compliance.ps1`（固定 cargo-cyclonedx 0.5.9、cyclonedx-npm 6.0.0、cargo-about 0.9.1，要求工具已预装或缓存并离线运行），以及手动触发的 `.github/workflows/release-candidate.yml`。release-candidate 必须输入同提交的 CI `quality_run_id`，并在被调用时打包未发布的 CLI、合规材料与 unsigned Windows x64 NSIS candidate；本候选尚未执行真实 CI、该 workflow、NSIS install/start/terminate/uninstall smoke、WebView2 原生运行时验证、签名、SBOM/许可证 generator 或 HIL，因此不能把当前工作树当作已有发布证据。元数据一致性门禁和本地生成入口都不等于外部发布；版权主体、分发渠道、目标平台和签名策略仍需维护者另行确定。

- [运行时架构与迁移](docs/CLAW_RUNTIME_ARCHITECTURE.md)
- [安全保证与限制](SECURITY.md)
- [开发与验证规范](docs/DEV.md)
- [质量门禁与证据](docs/QUALITY_GATES.md)
- [UI/UX 评分规范](docs/UI_UX_SCORECARD.md)
- [当前状态与已知缺口](docs/STATUS.md)
- [AI/协作规范](AGENTS.md)

## License

MIT（见 [`LICENSE`](LICENSE)）
