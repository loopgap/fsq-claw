# 开发规范

仓库级 AI、自动化代理和协作者规则以根目录 [`AGENTS.md`](../AGENTS.md) 为唯一规范源；本文件补充运行时架构、临时文件、脚本和质量门禁细节。任何入口不得维护与 `AGENTS.md` 冲突的第二套规则。

Claw 采用 Windows-first、profile-driven 的开发方式。实现细节必须服从 [运行时架构不变量](CLAW_RUNTIME_ARCHITECTURE.md#3-架构不变量)：展示层不能另建 Agent 工具循环，嵌入式能力必须通过 feature/profile 缩小，安全与恢复语义不能只存在于 UI 分支。

## 架构修改门槛

提交代码前按以下顺序判断：复用现有契约与装配点、使用标准库/已安装依赖、在共享根路径修复问题，最后才新增抽象或依赖。

- CLI/TUI/GUI 的 Agent 对话必须经 `RuntimeFacade`；facade 再通过 `RuntimeController` lease 绑定共享 `Agent`、`ExecutionKernel`、memory、graph runner 与 checkpoint manager。展示层不得直接重新 lease Agent 或调用 provider continuation。
- 工具新增或变更必须声明真实的 capability、risk、policy hint 和 `ToolSemantics`。默认语义是非只读、非幂等且可能有外部副作用；不确定时保持这个保守默认。
- 需要确认的操作必须返回结构化中断并解析原 `run_id`，不得通过重新调用 provider“模拟续跑”。
- 非幂等工具的 `Prepared` 恢复边界不得自动重试；测试必须覆盖 `Uncertain` 路径。
- 上下文修改必须同时验证硬预算、最新请求保留、pinned 区和 Assistant/Tool 原子组。
- 持久化修改必须定义写入顺序、崩溃点、恢复源、无恢复源行为和损坏证据去向。
- 新宿主应使用 `Config::try_load_with_fallback` 或 `RuntimeServices::load`。宽松 `load_with_fallback` 只用于明确允许默认配置的兼容路径。
- 不要把 process containment 描述成文件系统/网络/syscall sandbox；不要把 cross build 描述成设备验证。

## 开发工具链

仓库根的 `rust-toolchain.toml` 固定稳定 Rust。CI、发布候选和本地门禁使用同一版本。升级时一起检查构建、缓存键和证据里的版本。Linux 交叉构建需要与设备镜像兼容的 GNU 链接器和 sysroot。

```powershell
rustup show active-toolchain
rustup target add x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu
$env:GOTOOLCHAIN = 'go1.27.3'
go version
```

Go 网关使用 Go 1.27.3。上述环境变量只作用于当前 PowerShell 会话。开发机优先从一个 Go 安装目录启动，`GOPATH` 与 `GOROOT` 应分开。

Claw 自有验证脚本用 uv 0.13.7 和 Python 3.15.2。虚拟环境放在 `.tmp`，用其中的解释器运行本仓脚本。

```powershell
uv --version
uv python install 3.15.2 3.12.16 --no-bin
uv venv --managed-python --python 3.15.2 .tmp/venv-claw-dev
& ./.tmp/venv-claw-dev/Scripts/python.exe --version
```

Microduck 的仿真与训练依赖在独立的 `microduck_rl` checkout 中安装。上游当前要求 Python 3.12，在该 checkout 运行 `uv sync --locked --python 3.12.16`，使用它自己的 `.venv` 和锁文件。板端 `robotd` 使用其发布产物。

### Linux 无界面宿主

先在开发机启动 `robotd --fake`，再为 Claw 创建同一账户拥有的私有 socket 目录。以下命令使用已有的 `robotd` socket。两个进程可共享账户，并分别使用自己的运行时目录。

```bash
cargo build --locked --profile embedded-release -p claw --no-default-features --features linux-embedded
install -d -m 0700 "$XDG_RUNTIME_DIR/claw"
./target/embedded-release/claw serve \
  --socket "$XDG_RUNTIME_DIR/claw/runtime.sock" \
  --principal operator \
  --microduck-socket /run/robotd.sock
```

离线请求使用 `microduck health`。配置可选的 `--model-socket` 后，Rust 把模型请求交给 Go。运行 Go 网关时，`FSQ_GATEWAY_SOCKET` 指向 Rust socket，`FSQ_GATEWAY_PRINCIPAL` 与宿主一致，HTTP 客户端使用 `FSQ_GATEWAY_TOKEN`。先取 `GET /v1/runtime` 取得当前的线程和快照指纹，再提交请求。事件断流后从快照重新同步。[Go 网关说明](../services/gateway/README.md)

`--microduck-socket` 只接入 `robot.health`。接管补丁在 `robotd --fake` 中验证，动作客户端尚未进入生产宿主的工具目录。[Microduck 兼容补丁](../integrations/microduck/README.md)

## 临时文件管理

所有开发过程中的临时输出必须放在 `.tmp/` 目录下：

```
.tmp/
├── analysis/    # 代码分析报告、架构分析
├── clippy/      # clippy 检查输出
├── test/        # 测试输出、覆盖率报告
└── reports/     # 质量报告、优化报告
```

### 命名规范

- 使用小写字母和下划线
- 包含日期：`report_20260602.md`
- 或使用描述性名称：`clippy_pedantic.txt`

### 示例

```bash
# ✅ 正确
.tmp/clippy/output_20260602.txt
.tmp/reports/quality_report.md
.tmp/analysis/architecture.md

# ❌ 错误（散落在根目录）
clippy_output.txt
quality_report.md
```

## 目录结构

| 目录 | 用途 | 可清理 |
|------|------|--------|
| `/target` | Rust 构建产物 | ✅ |
| `.tmp/` | 所有临时输出 | ✅ |
| `.sisyphus/evidence/` | Sisyphus 证据 | ✅ |
| `.sisyphus/notepads/` | Sisyphus 笔记 | ✅ |
| `scripts/` | 项目脚本 | ❌ |
| `docs/` | 项目文档 | ❌ |
| `src/` | 源代码 | ❌ |
| `crates/` | 工作空间 crates | ❌ |
| `services/gateway/` | Go 网关和模型转发 | ❌ |
| `tools/embodied/` | Python 回放、评测和 Skill 草稿 | ❌ |
| `skills/` | 运行时可加载的 Skill 模板 | ❌ |
| `integrations/microduck/` | 固定上游版本的兼容补丁和复现说明 | ❌ |
| `tests/fixtures/embodied/` | Rust、Go 和 Python 共用协议样本 | ❌ |

## 脚本管理

所有脚本必须放在 `scripts/` 目录下（下面是目录的实际内容，新增脚本必须同步登记）：

```
scripts/
├── quality-check.ps1                  # 统一质量门禁入口（按 Stage 分阶段）
├── check-governance.ps1               # 协作与治理检查
├── check-workspace-inventory.ps1      # Cargo workspace 包归属/忽略检查
├── export-workspace-inventory.ps1     # 导出 workspace 清单
├── check-root-hygiene.ps1             # 根目录卫生与生成/临时 scope 体积守卫
├── check-release-metadata.ps1         # 发布元数据一致性（governance 阶段调用）
├── check-ui-ux.ps1                    # GUI UI/UX 加权 scorecard（gui 阶段）
├── gui-audit.ps1                     # GUI 依赖 npm audit 的 fail-closed 包装
├── gui-audit-exceptions.json         # gui-audit.ps1 的已审阅、带过期日的 advisory 例外
├── stress-test.ps1                   # 有界压力入口，-RobotSimulation 为硬件无关子集
├── generate-release-compliance.ps1    # 本地 SBOM/许可证材料生成入口
├── generate-gui-icons.ps1            # 从母图生成 Tauri ICO/PNG/ICNS 等图标
├── promote-release-candidate.ps1      # release-candidate workflow 调用的候选提升/校验脚本
├── git-preflight.ps1                 # 提交前只读 Git 预检
│
└── 手工辅助脚本（不被任何门禁阶段或 CI workflow 调用，其结论不是门禁证据）：
    ├── complexity_check.sh
    ├── ast_dedup_check.sh
    └── ast_duplicate_scan.py
```

`gui-audit.ps1` 的覆盖面只到 npm advisory 解析，不覆盖许可证、install scripts、锁文件漂移或 GUI 源码审查；详见 `docs/QUALITY_GATES.md`。

### 规范

- **禁止**在根目录放置脚本文件
- PowerShell 脚本：`*.ps1`
- Shell 脚本：`*.sh`
- 批处理脚本：`*.bat` 或 `*.cmd`

### 分阶段验证入口

`scripts/quality-check.ps1` 是当前统一质量门禁入口，按阶段执行，避免把不同范围的失败混在一起：

```powershell
# 查看可用阶段，不触发 Cargo
pwsh -NoProfile -File scripts/quality-check.ps1 -ListStages

# 只打印将要执行的命令
pwsh -NoProfile -File scripts/quality-check.ps1 -Stage all -PlanOnly

# 快速编译检查：runtime + TUI
pwsh -NoProfile -File scripts/quality-check.ps1 -Stage quick

# 完整本地门禁：workspace、recovery、security、profiles、hardware、gui、governance、hygiene
pwsh -NoProfile -File scripts/quality-check.ps1 -Stage all

# GUI 前端门禁：锁定安装、lint、typecheck、Vitest、npm audit
pwsh -NoProfile -File scripts/quality-check.ps1 -Stage gui

# advisory/audit 输出较大时归档到 .tmp/quality，仅显示摘要
pwsh -NoProfile -File scripts/quality-check.ps1 -Stage hygiene -QuietAdvisory -QuietAudit

# 最终归属收口：未跟踪 workspace 源码会阻断
pwsh -NoProfile -File scripts/quality-check.ps1 -Stage hygiene -StrictGitState

# strict 输出未归属文件清单时限制展示数量
pwsh -NoProfile -File scripts/quality-check.ps1 -Stage hygiene -StrictGitState -InventoryUntrackedFileLimit 50

# 临时把 rustfmt 降级为 advisory；日常门禁不要使用
pwsh -NoProfile -File scripts/quality-check.ps1 -Stage hygiene -AdvisoryFormat
```

阶段取自 `scripts/quality-check.ps1` 的 `-Stage` ValidateSet，覆盖范围取自 `Get-StepDefinitions`；下表不固定命令清单，请以 `-Stage <name> -PlanOnly` 的实际输出为准。

**退出码不再代表「通过」。** 上面除 `-Stage all` 外的示例都是 partial 调用，而 partial 调用会让本次未选中的 Required 门禁走 `NotRun`；`NotRun` 现在同样让退出码变红，避免把 UNVERIFIED 当绿灯。所以 `-Stage quick|gui|hygiene` 基本总是 `exit 1` —— 这是正确行为，不是失败。要判断通过与否，请读证据 JSON 的 `status` 字段（`Pass` / `Unverified` / `Fail`）与各 step 的 `Status`，不要只看退出码。`-Stage all` 是唯一覆盖全部 Required 门禁的调用。

| 阶段 | 覆盖范围 |
|------|----------|
| `quick` | `claw-runtime` 与 `claw-tui` 的快速编译检查 |
| `core` | runtime/TUI/providers/root 的包级测试；执行顺序为 `quick` + `core` |
| `workspace` | 全 workspace 编译、strict clippy、全 workspace 测试 |
| `recovery` | graph recovery、状态备份、runtime services recovery、config 与 file preimage 契约 |
| `security` | 安全边界、sandbox 边界与哈希链审计契约 |
| `profiles` | `minimal` 与 `linux-embedded` 各自的 check/test，以及两者的依赖边界检查（见下） |
| `hardware` | device controller、device transport fault、robot brain 与 robot tool 契约测试 |
| `gui` | `claw-gui` 前端 `npm ci`、ESLint、TypeScript、Vitest、npm audit、UI/UX scorecard |
| `governance` | AI 入口、规范文件、伪实现模式、GUI 越界路径、严格 workspace 归属和发布元数据一致性 |
| `hygiene` | unstaged/staged whitespace diff、根目录临时产物检查、workspace inventory、rustfmt、rustdoc、离线依赖审计 |
| `all` | `workspace`、`recovery`、`security`、`profiles`、`hardware`、`gui`、`governance`、`hygiene` |

`all` **不含** `quick`/`core`：脚本把这两个 stage 的步骤排除在 release-required 之外（`New-Step` 中 `$releaseRequired = $Required -and $Stage -ne "quick" -and $Stage -ne "core"`），所以 `-Stage all` 不执行它们，它们报告为 `NotRun`。需要它们的快速反馈时显式加 `-Stage quick` 或 `-Stage core`。

`profiles` 阶段同时覆盖 `minimal` 与 `linux-embedded`：`check-minimal-profile`、`test-minimal-profile`、`minimal-dependency-boundary`，以及 `check-linux-embedded-profile`、`test-linux-embedded-profile`、`embedded-dependency-boundary`。这六个步骤都属于 `PortabilitySize` 类别且默认 required —— `minimal` 是该类别的必需一半，不能只按 `linux-embedded` 理解这个阶段。

### 当前门禁与证据边界

本节不固定日期或计数。当前证据的解析规则与 `docs/QUALITY_GATES.md` 相同：以[质量证据目录](../.sisyphus/evidence/)中 `runStartedUtc` 最新的 `quality-check-*.json` 为准，`stage` 字段决定覆盖面，报告自身的 `status`/`score`/锁文件 hash/`repository.cleanStateStable` 是唯一可引用的事实；`dirty=true` 或 `cleanStateStable=false` 的报告（含全部历史 `VERIFIED` 报告）只能作历史上下文。当前 HEAD 上尚无干净树完整报告，因此不得宣称 `VERIFIED`。`releaseEligible=false` 与 `embeddedReleaseEligible=false`（HIL 为 `NotRun`）是本地/嵌入式的固有边界；匹配 CI artifacts、原生分发 smoke、签名、SBOM 和 HIL 不能由本地分数推断。

说明：

- Windows 下优先使用 `stable-x86_64-pc-windows-gnu` 跑 strict clippy，规避 MSVC rustfmt/clippy 工具链异常。
- `cargo fmt --all -- --check` 默认是 required；只有临时隔离格式漂移时才加 `-AdvisoryFormat`。
- 依赖审计使用 `cargo audit --no-fetch`，避免本地验证依赖网络状态；需要跳过审计时加 `-SkipAudit`。
- GUI 前端使用 `package-lock.json` 和 `npm ci --ignore-scripts` 保持可复现安装，再执行 lint/typecheck/test/audit。
- workspace inventory 默认验证 Cargo workspace 包存在且未被 `.gitignore` 覆盖；`quality-check.ps1` 加 `-StrictGitState` 会把未跟踪 workspace 源码作为失败处理，并对 `src-tauri` 包识别外层 GUI 应用根目录。
- strict inventory 默认展示前 25 个未跟踪文件；可用 `-InventoryUntrackedFileLimit` 调整。
- advisory 步骤输出过长时可加 `-QuietAdvisory`，完整日志默认写入 `.tmp/quality`，可用 `-LogDir` 改写。
- 已允许的 audit warning 树较长时可加 `-QuietAudit`，仍按 `cargo audit` 退出码决定 required 结果。

质量 runner 的证据契约还包括：先记录 canonical repository root、HEAD、dirty 状态和两份锁文件 hash，再在每个 gate 后重新探测；记录实际执行的 rustfmt/Clippy 命令及版本，并为每个 gate 保存 repository snapshot。输入变化、探测不可用或只运行 partial stage 都会使结果 `UNVERIFIED`，不能从缺失命令推断通过。

root hygiene 的体积守卫只扫描以下生成/临时 scope，并同时执行单项预算和 managed total 预算：

| Scope | 用途 | 单项预算 |
|---|---|---:|
| `target` | Rust 构建产物 | 7,168 MiB（7 GiB） |
| `.tmp` | 测试、质量门禁和其他临时输出 | 1,024 MiB（1 GiB） |
| `crates/claw-gui/node_modules` | GUI 锁定安装依赖 | 512 MiB |
| `crates/claw-gui/dist` | GUI 构建输出 | 64 MiB |
| `.sisyphus/evidence` | 质量与协作证据（本 guard 不清理；`quality-check.ps1` 自行裁剪它自己产出的 `quality-check-*` / `aborted-*`） | 64 MiB |

managed total 上限为 8,192 MiB（8 GiB）。单项预算之和可以高于合计预算，合计仍是硬上限；这些预算只约束生成/临时状态，不是当前占用快照。logs、memory、output、audit、checkpoint、backup、recovery/quarantine 等运行时受保护状态不计入，也不由该 guard 清理。

体积守卫的安全清单：

- canonical root 必须是存在的目录，且根目录及其父路径不能是 reparse point；
- 每个 managed scope 必须保持在 canonical root 内，越界解析、非目录、扫描错误或 reparse scope 会失败关闭；
- 递归扫描跳过 reparse point，不跟随链接到工作区之外；缺失 scope 按零计量；
- 根目录临时文件模式（如 `clippy*.log`、`*_output.txt`、`*_results.txt`、`*_report.txt`、`*.tmp`）以及未忽略的额外 `target*` 目录会使检查失败；
- `.sisyphus/evidence` 只按 64 MiB 预算计量，永不由该 guard 自动删除；清理脚本只报告风险，不替代人工确认。

治理阶段调用 `scripts/check-release-metadata.ps1` 作为唯一的发布元数据实现：它使用锁定的 Cargo metadata 校验 workspace 包的版本与 repository 一致性，并将根 Cargo 版本与 GUI `package.json`、`package-lock.json` 和 Tauri 配置对齐，同时 fail-closed 检查根 `LICENSE`、NSIS 打包契约、release-candidate workflow 和 SBOM 工具版本固定。该检查只证明输入与发布契约自洽，不执行 SBOM/许可证材料生成，不生成安装包或签名，也不宣称外部发布已就绪。

### 当前分发边界

仓库已包含根目录 MIT `LICENSE`、本地合规材料生成入口 `scripts/generate-release-compliance.ps1` 和手动触发的 `.github/workflows/release-candidate.yml`。生成入口固定 cargo-cyclonedx 0.5.9、cyclonedx-npm 6.0.0、cargo-about 0.9.1，不安装工具或访问 registry；本地/CI 必须预装或缓存这些工具，且当前候选尚未执行 generator，因此未生成或提交当前 SBOM/第三方许可证材料。release-candidate 需要同提交的 CI `quality_run_id`，在被调用时校验质量与二进制证据、构建 unsigned Windows x64 NSIS、执行安装/启动/终止/卸载 smoke，并上传未发布 bundle；当前真实 CI、该 workflow、NSIS smoke、WebView2 原生运行时验证、签名、SBOM/许可证 generator 和 HIL 均未执行。候选脚本仍执行 CLI 10/5 MiB、NSIS 64 MiB、合规材料 16 MiB、总包 128 MiB 预算；这些预算是守卫，不是当前产物或发布证明。维护者仍需决定版权主体、分发渠道、目标平台、签名密钥与供应链留证后，才能把匹配的 local/CI evidence 提升为外部发布材料。

### GUI 品牌与应用图标

GUI 品牌母图位于 `crates/claw-gui/public/brand/claw-app-icon.svg`，浏览器标志、512px 应用图标、180px Apple touch icon 和单色标志位于同目录；Tauri 的 ICO、PNG、ICNS 及平台尺寸文件也是由母图生成的构建输入，不应手工修改。更新母图后运行：

```powershell
pwsh -NoProfile -File scripts/generate-gui-icons.ps1
```

界面导航使用 `ProductGlyph` 统一产品语义，发送、刷新、复制等通用操作继续使用 Lucide。新增图标必须保持 24px viewBox、currentColor 线性轮廓、可见焦点和 `aria-label`/文本状态，不得以 emoji 或孤立颜色替代状态含义。

### Profile 与迁移验证

本地 `profiles` 阶段验证 feature graph 和 `embedded-release` 配置。Linux 用固定构建镜像中的 GNU 链接器与 glibc 2.31 sysroot 生成双架构 ELF。在该构建环境中运行以下命令，脚本默认构建两个目标，也接受单个目标参数。[构建镜像](../integrations/microduck/embedded-builder.Dockerfile) · [CI 调用](../.github/workflows/quality.yml)

```bash
sh scripts/check-microduck-linux.sh
sh scripts/check-microduck-linux.sh aarch64-unknown-linux-gnu
```

CI 检查 ELF 架构、动态依赖、最高 glibc 符号版本、SHA-256 和 AArch64 可执行文件 5 MiB 上限。AArch64 产物运行时使用 Debian 13 的 `libsqlite3.so.0`。构建时由锁定源码生成的共享库仅供链接。Go 网关单独构建和计量。设备发布前还需设备镜像和硬件在环测试，覆盖掉电恢复、存储耗尽、网络乱序和断开、看门狗、急停及长时间运行。

新增可选 feature 时至少验证：

```powershell
cargo check --locked -p claw --no-default-features
cargo check --locked -p claw --no-default-features --features linux-embedded --profile embedded-release
cargo tree --locked -p claw --no-default-features --features linux-embedded -e features
```

生产构建只选一个高层 capability profile；嵌入式检查必须显式使用 `--no-default-features`。`--all-features` 只验证 feature 组合能共同编译，运行时按桌面 profile 处理，不能作为嵌入式构建或体积证据。

检查 dependency tree 时，`linux-embedded` / `minimal` 不应重新引入 cloud provider、network tool、shell、TUI、sandbox 或 keyring；`minimal` 还必须排除 platform 与 device bridge。SQLite memory/checkpoint 当前仍是两者的基线，不得在文档中宣称无文件系统或无 C 依赖。

## 快速清理

先确认当前目录是仓库根目录，再使用 PowerShell 的显式路径清理临时产物：

```powershell
pwsh -NoProfile -File scripts/check-root-hygiene.ps1 -Root .
cargo clean
```

`check-root-hygiene.ps1` 只报告预算和 reparse-point 风险，不自动删除 `.tmp` 或受保护状态。不要对未解析的变量、workspace root、用户目录或广泛 glob 执行递归删除；若要清理 `.tmp`，必须先确认没有 cargo/npm/CodeGraph 消费者，再针对已确认的具体子目录执行可恢复的人工操作。数据库损坏现场、`.claw-backup-*`、`state-corrupt-*`、审计日志和 CI metadata 不属于普通临时文件，清理前必须确认恢复与留证需求。

## 文档管理

- 项目文档 → `docs/`
- README → 根目录
- API 文档 → `docs/api/`
- 开发规范 → `docs/DEV.md`（本文件）
- 运行时架构与迁移边界 → `docs/CLAW_RUNTIME_ARCHITECTURE.md`
- 安全保证与限制 → `SECURITY.md`

文档只写可由当前代码、测试或 CI 产物证明的事实：

- 不记录未经同一提交复测的性能、启动时间、测试数量或质量分数。
- “5 MiB”分别是 AArch64 `linux-embedded`、Linux x86_64 `minimal` 与 Windows x86_64 `minimal` 的 CI 产物门槛；不代表其他 profile/target 的当前大小，也不构成实机运行证明。
- SHA-256 audit chain 使用 `tamper-evident`，不能写成 `tamper-proof`。
- SQLite 快照只发生在启停边界，不写成连续备份或零数据丢失。
- 机器人 TCP 与通用 UDP telemetry 写成可信 transport 假设，不能写成安全通道；UDP 不得进入执行器命令配置。
- 架构或安全边界变更时，同一修改必须同步更新 [架构文档](CLAW_RUNTIME_ARCHITECTURE.md) 与 [安全文档](../SECURITY.md)。
