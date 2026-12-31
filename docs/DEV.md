# 开发规范

仓库级 AI、自动化代理和协作者规则以根目录 [`AGENTS.md`](../AGENTS.md) 为唯一规范源；本文件补充运行时架构、临时文件、脚本和质量门禁细节。任何入口不得维护与 `AGENTS.md` 冲突的第二套规则。

Claw 采用 Windows-first、profile-driven 的开发方式。实现细节必须服从 [运行时架构不变量](CLAW_RUNTIME_ARCHITECTURE.md#3-架构不变量)：展示层不能另建 Agent 工具循环，嵌入式能力必须通过 feature/profile 缩小，安全与恢复语义不能只存在于 UI 分支。

## 架构修改门槛

提交代码前按以下顺序判断：复用现有契约与装配点、使用标准库/已安装依赖、在共享根路径修复问题，最后才新增抽象或依赖。

- CLI/TUI/GUI 的 Agent 对话必须经 `RuntimeFacade`；facade 再通过 `RuntimeController` lease 绑定共享 `Agent`、`ExecutionKernel`、memory、graph runner 与 checkpoint manager。展示层不得直接重新 lease Agent 或调用 provider continuation。
- 工作区根/受管根只经 `RuntimeFacade::workspace_projection` 只读投影；文件树、git 状态、统一 diff 在 runtime 未接通，投影显式 `Unavailable`（带 reason）。facade 内不 shell git、不扫 FS，展示层不得增删受管根。
- 工具新增或变更必须声明真实的 capability、risk、policy hint 和 `ToolSemantics`。默认语义是非只读、非幂等且可能有外部副作用；不确定时保持这个保守默认。
- 需要确认的操作必须返回结构化中断并解析原 `run_id`，不得通过重新调用 provider“模拟续跑”。
- 非幂等工具的 `Prepared` 恢复边界不得自动重试；测试必须覆盖 `Uncertain` 路径。
- 上下文修改必须同时验证硬预算、最新请求保留、pinned 区和 Assistant/Tool 原子组。
- 持久化修改必须定义写入顺序、崩溃点、恢复源、无恢复源行为和损坏证据去向。
- 新宿主应使用 `Config::try_load_with_fallback` 或 `RuntimeServices::load`。宽松 `load_with_fallback` 只用于明确允许默认配置的兼容路径。
- 不要把 process containment 描述成文件系统/网络/syscall sandbox；不要把 cross build 描述成设备验证。

新增宿主和 Python 实验入口继续调用 `RuntimeFacade`。旧 `AgentPool::chat` 与 `acknowledge_completed` 在绑定持久运行资源时会直接拒绝，以免绕过请求去重、确认、ACK 和恢复记录；它的非持久对话接口仍保留。不要用旧 AgentPool 承接设备动作或代替 Facade。

## 开发工具链

README 的 Rust 和 Python 标签标明具体组件的依赖下限，TypeScript 标签对应 Gateway 开发工具的锁定版本；平台和界面标签描述已有入口，不代表每个 feature 都适用于所有平台。复现 CI 或发布候选时，使用下表和相应工作流指定的版本。其他版本需要按目标平台和 feature 验证。

| 依赖与用途 | 兼容范围与依据 | 开发与复现版本 |
|---|---|---|
| Rust 与 GPUI | [锁定依赖](../Cargo.lock) `gpui-macros` 和 `gpui_platform_linux` 0.3.0 调用了 Rust 1.100.0 稳定的 `str::trim_prefix`。GPUI 因此需要 Rust ≥1.100。CLI 和整个工作区的最低可用版本尚待验证。 | 主线和发布候选固定 Rust 1.100.1 |
| Python 实验工具 | [项目清单](../tools/embodied/pyproject.toml)和 [uv.lock](../tools/embodied/uv.lock) 均声明 Python ≥3.15。 | Windows 本地门禁、主线 CI 和发布候选固定 Python 3.15.3 |
| Gateway 控制台与发布来源校验 | 修改控制台脚本时用 TypeScript 生成浏览器资源。发布工作流直接运行 [Node.js 校验脚本](../scripts/rc-provenance.mts)。 | Node.js 24、TypeScript 5.9.3 |
| uv | 以当前 0.13.15 为使用基线，后续兼容版本需验证，未建立最低版本矩阵 | 推荐 0.13.15；主线 CI/镜像固定该版本及其来源 |
| 安全审计与发布合规工具 | 不放宽正式工具版本要求 | cargo-audit 0.22.1、cargo-cyclonedx 0.5.9、cargo-about 0.9.1；分别按 CI/生成器 pin 复现 |
| Microduck / MuJoCo Python | 独立环境；不沿用主线 Python 的支持范围 | 推荐并固定 3.12.16；MuJoCo 环境固定 `mujoco-core==4.0.0`、`numpy==2.5.5` |
| Linux 部署 SDK 与独立部署合同 CI | 受目标 GLIBC、ABI、sysroot 与上游 robotd 约束，不推定较新 SDK 兼容 | 私有 Rust sysroot 1.99.1；部署合同 CI 独立固定 Rust 1.99.1 / Python 3.15.2，以各自源码为准 |

仓库根的 [`rust-toolchain.toml`](../rust-toolchain.toml) 固定主线版本。升级时一起核对构建、缓存键和证据中的版本。Linux 交叉构建还需要与设备镜像兼容的 GNU 链接器和 sysroot。主线 AArch64 构建与独立部署的 Rust 版本选择见 [Profile 与迁移验证](#profile-与迁移验证)。

修改 [Gateway 控制台源码](../services/gateway-rust/ui/app.ts)或发布来源校验脚本后，在 [tools/typescript](../tools/typescript/package.json) 目录复用 CI 的锁定工具。浏览器回归默认使用本机 Chrome，也可将 `CHROME_PATH` 指向现有 Chromium 可执行文件。

```sh
npm ci --ignore-scripts --no-audit --no-fund
npm run build
npm run check
npm test
```

核对生成的 `services/gateway-rust/ui/app.js`，与 TypeScript 源码一起提交。Cargo 直接嵌入浏览器资源，离线交叉构建和板端运行只使用生成结果。交互验收见[界面评审](UI_UX_SCORECARD.md)。

Gateway 的手写浏览器源码是 `app.ts`，浏览器回归和发布来源校验使用 `.mts`；`app.js` 是 `tsc` 生成的离线资源，不能直接编辑或删除。CI 重新生成它并检查 Git 差异，再运行严格类型检查和测试。

README 与原生应用使用同一套[品牌资源](../crates/claw-gui/public/brand/)。Windows ICO、Linux PNG、macOS ICNS 和触屏图标由[品牌投影脚本](../crates/claw-gui/packaging/brand/README.md)核对；更新时一起检查这些格式，避免文档与应用显示不同标志。

Cargo 依赖的预计支持范围以各 `Cargo.toml` 的版本约束为准，实际复现版本以 `Cargo.lock` 为准。默认 caret 约束如 `tokio = "1"` 表示 `>=1.0.0, <2.0.0`，`reqwest = "0.12"` 表示 `>=0.12.0, <0.13.0`；这些范围是解析规则，不是每个版本都通过测试的声明。`sqlx = "=0.9.1"`、`libsqlite3-sys = "=0.39.1"` 和 GPUI 系列 `=0.3.0` 等精确 pin 继续保留；git revision、镜像 digest、下载摘要和原生 SDK pin 也不能改写为无上界的“及以上”。

完整依赖明细从当前锁文件读取，按实际 target / feature 选择查看，不在 Markdown 复制长表：

```text
cargo tree --locked --workspace
cargo metadata --locked --format-version 1
```

Windows x64 的 `claw` 主程序由根 `build.rs` 设置 2 MiB 主线程栈预留，以容纳调试构建的异步调用；只给该可执行文件传递链接参数，不增加运行线程。MSVC 构建已检查 PE 预留和实际聊天，GNU 分支仍需对应工具链验证。Linux 和 AArch64 构建不输出该参数，板端资源与性能另按冻结的 Linux 产物验收。

```text
rustup show active-toolchain
rustup target add x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu
```

主线门禁会探测并记录实际的 Python 版本。将虚拟环境放在 `.tmp`，用其中的解释器运行本仓脚本。MuJoCo 使用独立环境。

主线登记、看板归并和质量编排的标准库代码保持 CPython 3.12 兼容基线。登记的规划摘要不绑定宿主 `sys.executable` 的安装路径；实际执行命令、显式 Python 版本、工具链探测和证据中的解释器身份仍保留。该兼容范围不降低正式门禁的固定版本要求，也不改变 `tools/embodied/pyproject.toml` 的 Python 版本约束。采用较新解释器的可选加速特性前，须有实际收益证据、能力检测和语义一致的兼容路径；不能仅按版本号引入第二套实现。

```text
uv --version
uv python install 3.15.3 3.12.16 --no-bin
uv venv --managed-python --python 3.15.3 .tmp/venv-claw-dev
& ./.tmp/venv-claw-dev/Scripts/python.exe --version
```

### Rust Runtime 与 Python 扩展边界

Python 回放、评测、感知和研究任务属于外部实验进程；它们通过版本化的、带截止时间的请求/结果协议与 Rust Runtime 协作，不能直接持有 `RuntimeController`、`PolicyGate`、`GraphRunner`、checkpoint、audit、recovery 或 event ledger。需要执行 Agent 请求时，Python 入口仍调用 `RuntimeFacade`，并沿用原 `run_id`、`request_id`、快照指纹、确认、取消和 ACK 语义；断线或超时不得重新生成一组 provider 工具调用。

每个跨进程调用都必须显式携带协议版本、请求身份、deadline 和能力/资源限制；响应必须区分成功、失败、`Uncertain` 与 `Unavailable`，并返回可诊断的原因。超时、宿主崩溃、协议版本不兼容或输出超过上限时，调用失败或进入恢复核对，不回退到进程内执行，也不得合成固定成功、零值或设备指标。当前仓库没有生产 Hosted Plugin Host：`HostedPluginTool` 由非默认 `claw-tools/hosted-plugin` feature 门控，只有在宿主显式注册 `HostedPluginClient` 后才可用，默认 `UnavailableHostedPluginClient` 会 fail closed。

媒体和运行事件使用独立边界。媒体接口只传递有界、带身份和新鲜度的引用或 latest-frame；不能把连续视频或音频载荷塞进 Runtime/网关 JSON。事件接口传递单调序号和快照恢复信息；断流或缺号时读取完整快照，不能把事件缓存当作第二事实源。真实相机、麦克风、模型服务和物理设备能力未接通时，宿主和 Gateway 必须返回明确 `Unavailable`，不能用 FakeIo、测试 mock 或历史记忆冒充实机观测。

### 本机辅助命令

缺失的本机开发或验证工具可放在仓库根目录被 `.gitignore` 排除的 `.local-tools/`；必需工具应从该工作区相对路径调用，Windows 可执行文件使用 `.exe` 文件名，Linux/macOS 使用无扩展名文件名。该目录不得有符号链接、junction 或特殊文件；全部普通文件（包括二进制、运行库、头文件、静态库、清单和辅助文件）合计不得超过 200,000,000 字节。安装前核对完整依赖闭包和实际占用；若超过上限，继续寻找更小的完整闭包或改用已登记的验证环境，不得只复制主可执行文件后声称工具链可用。
在 `.local-tools/manifest.json` 为每个工具登记名称、版本、来源、工作区相对路径和 SHA-256；多文件工具链须覆盖其执行所需的每个文件。优先复用机器上已有且可执行的安装，但缺失的必需命令可以在上限内维护其本机副本。已有系统安装工作的 `git`、Python、Cargo、Docker、uv 不重复复制；新增其他工具前先确认有实际调用方。不得把本机二进制、机器绝对路径或工具安装脚本提交到仓库。

Microduck 的仿真与训练依赖在独立的 `microduck_rl` checkout 中安装。上游当前要求 Python 3.12，在该 checkout 运行 `uv sync --locked --python 3.12.16`，使用它自己的 `.venv` 和锁文件。板端 `robotd` 使用其发布产物。

### Linux 无界面宿主

先在开发机启动 `robotd --fake`，再为 Claw 创建同一账户拥有的私有 socket 目录。以下示例在 x86_64 Linux 开发机使用已有的 `robotd` socket。两个进程可共享账户，并分别使用自己的运行时目录。

```bash
sh scripts/check-microduck-linux.sh --microduck x86_64-unknown-linux-gnu
install -d -m 0700 "$XDG_RUNTIME_DIR/claw"
./.tmp/microduck-linux-build/microduck/x86_64-unknown-linux-gnu/bin/claw serve \
  --socket "$XDG_RUNTIME_DIR/claw/runtime.sock" \
  --principal operator \
  --microduck-socket /run/robotd.sock
```

离线请求使用 `microduck health`。配置可选的 `--model-socket` 后，宿主把模型请求交给网关。用同一运行目录里的 `bin/claw-gateway` 启动网关。`FSQ_GATEWAY_SOCKET` 指向宿主 socket，`FSQ_GATEWAY_PRINCIPAL` 与宿主一致，HTTP 客户端使用 `FSQ_GATEWAY_TOKEN`。先取 `GET /v1/runtime` 取得当前的线程和快照指纹，再提交请求。事件断流后从快照重新同步。[Rust 网关说明](../services/gateway-rust/README.md)

首次部署可直接跟随 [Microduck 离线入门](microduck-offline-quickstart.md)。构建脚本在开发机运行；构建 ARM64 包时将目标参数替换为 `aarch64-unknown-linux-gnu`，在匹配架构的系统运行。复制时保留完整的 `bin/` 与 `lib/claw/` 相对目录及 SQLite 软链接，不能只复制宿主。Linux 包使用同一锁定源码构建的私有 SQLite，程序通过相对 RUNPATH 查找它；开发机自行运行 Cargo 时也须提供兼容的 SQLite 开发库。

研究档另附只读采样器 `bin/microduck_observe`。按[观测实验](../integrations/microduck/README.md#只读观测实验)使用 FakeIo 的独立 Agent socket 采集，在工作站用 [trials.py](../tools/embodied/README.md#登记核对和对比实验) 登记收据、对比实验和复验目标。修改采集格式或确认规则后，从仓库根运行 `python -B -m unittest discover -s tools/embodied/tests -p "test_trials.py"` 并复跑两种来源的示例。

`memory.path` 与 `workspace.memory_dir` 应始终指向同一组持久数据。记忆数据库首次启动会记录规范化的图库和记忆备份路径；其他宿主共用该库时必须使用相同布局。冲突时先停止相关宿主并核对配置，不要用新路径重新认领原数据。

`memory.max_entries` 在存储器启动时固定，修改后需重启相关宿主。达到上限时新增和批量新增返回容量错误，已有记忆仍可读取和更新；设为 `0` 表示拒绝新增，不表示无限制。该约束不自动删除旧数据，原库已超额时也会保留。Agent 的自动记忆失败沿现有诊断日志报告，正常回复仍可能成功；显式记忆命令会返回错误。多个宿主写同一库时应使用相同上限，并一起升级和重启，旧进程或直接 SQL 不受新写入检查约束。

恢复旧数据库可能丢失快照之后的请求与动作记录。恢复前，备份目录会写入 `recovery-required-*.json`；恢复后及后续重启均暂停启动，等待人工核对已产生的外部效果。保持全部宿主停止，核对记录中的数据库、备份摘要、隔离原件和外部动作结果，再将对应记录的 `status` 改为 `reconciled`，填写非空 `reconciled_by` 与 `reconciliation_note`，保留文件并重新启动。无法确定结果时继续保留 `pending`。损坏或不完整的记录同样阻止启动；不要删除记录来绕过核对。

单独使用 `--microduck-socket` 只装配健康工具 `microduck_health`，调用 `robot.health`。Linux 宿主同时提供 `--microduck-agent-socket` 与 `--allow-motion` 时，通过 `RuntimeServices::start_with_extension` 装配受限运动工具；两个 socket 必须不同，宿主显式关联其物理资源身份。健康与运动工具实现位于扩展 crate `claw-microduck`（单向依赖 `claw-api`/`claw-device-bridge`，不反向依赖 runtime/tools）；`RuntimeServices` 作为受信宿主装配、注册并绑定原始 scope 解析器。当前动作反馈证据来自 `robotd --fake`，端点绑定不证明真机身份、校准或物理任务成功。[Microduck 兼容补丁](../integrations/microduck/README.md)

`claw skill run <技能名> --args <JSON>` 使用 `RuntimeFacade` 执行已注册的固定技能，不调用模型；HTTP 请求在 `CommandRequest.skill_invocations` 中提供相同输入。权限、参数、预算、确认、取消和 ACK 仍走原执行链。Linux headless 的 `claw skill preview` 连接已有宿主，展示计划指纹、步骤和未绑定的前序结果字段，不执行工具、不确认动作，也不预约后续执行资源。实际运行继续检查权限及资源。

CLI `tool test` 复用 facade 既有 admitted 单工具链（`start_tool` → 快照轮询 → `resume` 确认 → `tool_outcome`），不新增 facade 方法；只读探针直接准入，副作用工具必须经显式 resume 才执行，拒绝工具 fail-closed。CLI `memory clear` 走既有 `facade.clear_memory()`；`memory store` 是运维旁路，默认不可达，仅显式 `--allow-maintenance-write` 放行，不经 facade 准入/审计，也不提供环境变量门控（避免跨会话残留形成事实默认启用）。

`agent.skill_guidance` 默认为 `structured`，`concise` 仅缩短模型可见的技能目录；两者使用同一执行器和许可检查，配置更新只影响后续 lease。当前候选的压力、持久媒体和迁移验收进度见 [Microduck TODO](specs/2026-11-19-microduck-runtime-todo.md)，不能以这些入口已接通推断全部验收通过。

### Microduck API 47 离线验证

使用固定官方提交 `d13be2c1a2f4b1e0b0e499b08b92f870518b1384` 构建 `robotd`，先核对归档、补丁和 ELF 哈希。所有设备测试在无网络的 Linux 容器运行，脚本自行启动 `robotd --fake --no-policy`。分别验证共享能力声明、设备 socket、HTTP/SSE 和进程关闭。容器中的回环连接只用于该次测试。

```bash
cargo clippy --locked --offline -p claw-gateway --all-targets -- -D warnings
cargo clippy --locked --offline -p claw --no-default-features --features linux-embedded --all-targets -- -D warnings
cargo test --locked --offline -p claw-runtime --features robot --lib microduck
python3 -B integrations/microduck/tests/test_fake_socket.py /absolute/path/to/robotd
python3 -B integrations/microduck/tests/test_api47_seeded.py /absolute/path/to/robotd
python3 -B tools/embodied/smoke_gateway.py /absolute/path/to/claw /absolute/path/to/claw-gateway /absolute/path/to/robotd
```

无绑定的 `GET /v1/runtime` 省略 `microduck`，有绑定时返回固定参考版本、健康查询限值和分层证据。调试时先保存首个失败的种子、动作 ID、daemon 会话、序号、阶段、退出码和对应日志，再用同一输入复现。记录应区分请求接受、FakeIo 周期写入、后续观测及 `Uncertain`。长程验证从两套实例均就绪后计时，保存采样量、进程资源和延迟分位数。完整质量门禁用 `--stage all --strict-git-state`，报告需要标明受测候选的提交、工作树、锁文件和产物哈希。[离线实验方案](specs/2026-11-05-rust-backend-python-validation.md#长程离线实验)

## 临时文件管理

所有开发过程中的临时输出必须放在 `.tmp/` 目录下：

```
.tmp/
├── analysis/    # 代码分析报告、架构分析
├── clippy/      # clippy 检查输出
├── test/        # 测试输出、覆盖率报告
└── reports/     # 质量报告、优化报告
```

### 空间预算

当前预算以 `scripts/quality-native-gates.py --gate root-hygiene` 为准；`.tmp` 为 1,536 MiB（1.5 GiB），其他范围和合计上限见下文“当前门禁与证据边界”。这替代历史的 300 MB 约定，不改变运行时数据保护规则。

- Rust 检查复用已登记的仓库外 Cargo 缓存。
- 清理前逐项核对精确路径、来源、消费者和恢复方式；独有失败证据先移入 `.sisyphus/evidence/`，不得静默删除。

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
| `/target` | Rust 构建产物 | 无消费者时按精确路径清理 |
| `.tmp/` | 临时输出，也可能包含故障副本与恢复记录 | 逐项核对来源和保留要求 |
| `.sisyphus/evidence/` | 质量与协作证据 | 按证据保留规则管理 |
| `.sisyphus/notepads/` | 实施记录与交接笔记 | 确认记录不再需要后处理 |
| `scripts/` | 项目脚本 | ❌ |
| `docs/` | 项目文档 | ❌ |
| `src/` | 源代码 | ❌ |
| `crates/` | 工作空间 crates | ❌ |
| `services/gateway-rust/` | 可选 Rust 网关、浏览器控制台和模型转发 | ❌ |
| `tools/embodied/` | Python 回放、评测和 Skill 草稿 | ❌ |
| `skills/` | 运行时可加载的 Skill 模板 | ❌ |
| `integrations/microduck/` | 固定上游版本的兼容补丁和复现说明 | ❌ |
| `tests/fixtures/embodied/` | Rust 和 Python 共用协议样本 | ❌ |

## 脚本管理

工程编排使用 Python 标准库和既有 Rust/Node 工具。门禁不启动 PowerShell；旧协调器、委托入口及重复测试脚本已退出当前源码，历史契约通过冻结 Git 对象和测试夹具追溯。

| 职责 | 唯一实现 |
| --- | --- |
| 阶段、顺序、required/platform、同轮归因 | `quality-gates.json`、`runtime-contracts.json` 与 `quality-plan.py` |
| 完整阶段执行、快照、schema-2 报告 | `quality-check.py` |
| 原生进程、取消、有界日志 | `quality-process.py` |
| Cargo/unittest/Vitest 与目标分段证明 | `quality-test-evidence.py` |
| 固定类别与最终判定 | `quality-verdict.py` |
| 外置 target marker、复用、预算与精确清理 | `quality-target.py` |
| 单次 Docker stage 与缓存挂载 | `quality-container.py`，复用 `verification-cache.py` |
| runtime、卫生、治理、profile、UI/audit 门禁 | `quality-native-gates.py --gate <登记名称>` |
| CI 测试执行证明、Windows artifact、候选烟测 | `quality-ci.py`；矩阵与 artifact 传输仍由 Actions 管理 |
| 主线执行、归并和看板发布 | `mainline-run.py`、`mainline-test-evidence.py`、`mainline-required-progress.py`、`mainline-workflow.py` |
| 镜像身份、唯一性与能力检查 | `verification-image.py`；tag/ID 均从 `docker/verify.Dockerfile` 读取 |
| 缓存迁移 | `migrate-verification-cache.py`，仅显式调用；复用原 journal 与 owner |
| 本地合规材料与未发布候选组装 | `generate-release-compliance.py`、`promote-release-candidate.py` |
| Git 预检、工作树清单、硬件标识隔离 | `workspace.py preflight|inventory|hardware-isolation` |
| 压力测试 | `stress-test.py` |

这些入口均位于 `scripts/`。没有系统 Python 时，先用既有 uv 选择固定解释器，例如 `uv run --no-project --offline --no-python-downloads --python 3.15.3 python -B scripts/quality-check.py --list-stages`。后续命令中的 `python` 指该解释器。

[部署脚本契约](../deploy/README.md#与门禁的关系) 由 `xtask shell-static` 逐个执行 `bash -n`、并行运行 ShellCheck，并验证健康探针及包布局。板端操作和 SDK 自证各用独立入口。GUI 依赖审计走 Cargo，许可证、安装脚本和 GUI 源码另行审查。

### 主线修复、证伪、测试与验收

先从唯一看板选择一个影响用户行为的阻塞，沿真实入口定位共享根因，再决定最小修改和验证范围。`NotRun` 只表示当前登记缺少该门的执行证据，不等于发现新缺陷；换提交后的空白 required 清单不能成为反复全量排查的理由。历史证据继续用于判断哪些行为已经检查、哪些输入发生变化，但不迁移成新 HEAD 的正式 Pass。

每个修复批次在现有任务契约和证据目录内记录以下内容，不增加另一份 TODO 或执行脚本：

| 契约字段 | 必须明确的内容 |
| --- | --- |
| 行为与范围 | 原需求、真实调用入口、错误表现、唯一文件所有者及受影响调用者；注明当前 HEAD、dirty 状态、两锁与必要环境 |
| 可证伪条件 | 写出一个会推翻修复结论的具体观察，例如查询新增文件、原 run 被重复执行、非零子进程却被汇总为 Pass |
| 修复前后对照 | 先让同一回归在旧实现上因目标断言失败，再在候选上通过；夹具初始化、工具缺失和编译错误不能冒充目标红基线 |
| 验证与停止 | 精确测试名称、feature/platform、命令、预期结果、超时和既有资源约束；同一失败且无新假设时停止重跑并回到根因 |
| 交付与边界 | 日志及 SHA-256、实际退出码、前后输入、未验证条件、独审结论及回滚；保护边界候选先按 AGENTS §8.3 取得精确批准 |

测试按下面顺序扩大范围，每层只回答其能证明的问题。证伪必须触达真实实现；故意破坏某个本来就必须拒绝的输入，是解析器与准入边界的反例；以 mock 自己的返回值循环断言，不能证明产品行为。并发测试优先使用事件或屏障制造真实重叠，保留有界总超时，避免靠很窄的调度时间窗判定正确性。

| 阶段 | 执行及通过条件 | 扩大范围的条件 |
| --- | --- | --- |
| 定向修复 | 一个真实失败的最小回归，加受影响错误边界；Rust 用精确目标/测试名，Python 用既有 unittest 模块、方法或 `-k` | 修复前因目标断言失败，修复后实际执行非零测试并通过；否则继续定位 |
| 集成验证 | 受影响调用者、同 profile/feature 的契约和必要的持久化、并发或跨层边界 | 接口、共享装配、生命周期或外部协议发生变化；复用同次日志的归属，不重复执行同一测试 |
| 原门验收 | 候选稳定后通过原登记入口运行 required；同一冻结输入的兼容检查合批、Cargo 串行，使用原缓存 | 当前候选需要正式验收；不能以过滤测试、旧 HEAD、构建 fresh 或人工说明代替原命令 |
| 发布资格 | 按 QUALITY_GATES 的同提交、干净树、锁文件、全部 required、适用原生及人工证据裁决 | 只有完整证据支持时使用 `VERIFIED`；软件回归不能代替 CI artifact、原生 IPC 或设备/HIL |

Cargo 的测试名参数默认是子串过滤；精确回归使用完整名称和 `-- --exact`，并核对实际非零执行。同一冻结输入优先选择覆盖本次修改的一个测试目标或合批入口；扩大为完整目标后，不再补跑它已覆盖的同 feature、同平台过滤子集。不同 feature、profile 或平台不能仅因测试同名而复用。完整 workspace 保留原 `--no-fail-fast` 以收齐失败目标，它不保证单个测试二进制内部全部运行；缓存新鲜度交给 Cargo。Python 继续使用标准库 unittest 的发现、过滤及 `subTest`，子进程由现有 runner 处理退出、输出和有界回收。工具用法以固定工具链的 `cargo help test`、`python -m unittest --help` 及官方手册为准，不为过滤、计数或调度引入新依赖。

剩余工作按以下边界选择，具体进度和证据继续只放唯一看板：

| 工作范围 | 决定性验收与下一步 |
| --- | --- |
| D14 只读 CLI | 保留现有 tool/memory 文本协议和共享查询语义；建议缺库明确非零，健康空库才允许空成功。前后核对整个隔离夹具，新增/修改/删除均能证伪零写；损坏、待恢复、权限、锁和活跃 WAL 分别留反例。具体生命周期/恢复补丁批准前不应用，离线子集不关闭完整 D14 |
| WaitingInput 与恢复 | 按当前精确候选冻结原身份、原预算、提交/重放/继续/取消/期限/重启和 ACK 边界；保护批准与真实公共链证据分别取得，不把旧隔离候选计为当前功能可用 |
| 其他功能失败 | 先处理绑定日志中的具体失败，再验证受影响调用者；没有新的失败或输入变化时，不重跑已经回答同一问题的整组 |
| 容量、体积与资格缺口 | 按用户排期保留失败和阻塞，不挤占功能根因修复；不降低门槛或把延期计为通过。原生/设备/外部动作按适用环境与具体授权单列 |

D14 的连接与双锁寿命由共享 lifetime guard 约束；用真实 SQLite worker 的有界屏障覆盖取消后继续工作的风险，再经真实 reader 装配入口验证持锁与关闭释放，避免为测试增加生产 hook。拒绝矩阵复用已初始化夹具，逐项检查具体错误与前后文件快照；循环子场景不额外计作独立测试。sidecar 哨兵只能证明拒绝该文件，真实 WAL 拒绝需真实 WAL 夹具；两者均不能证明支持读取活跃 WAL。Windows 文件锁、共享句柄和 SQLite 打开语义仍须原生测试，Linux 证据不能替代。

#### 既有执行入口与证据发布

`scripts/mainline-workflow.py` 是主线批次的收口入口，复用原登记命令、required 解析器和现有 JSON 看板。执行交给版本控制内的 `mainline-run.py`，不执行 `.tmp` 中的驱动代码。每个批次使用唯一执行前缀；父入口设有 30 分钟 watchdog，用户中断后的收尾也有界。超时先根据匹配本次 spec 的 contract 调用 runner 的 owner 校验与容器停止路径；若仍不能终止，会留下独立 `UNVERIFIED` supervisor 收据，不生成测试结果或 Pass。若 runner 无法终止或该收据无法写入，则停止发布，保留现有看板状态并报告原因。正常进程结束并取得后验收据后，入口生成哈希绑定的 required 快照，更新共享 board，并由同一快照渲染 Markdown 视图和 `CURRENT.md`。相同收据与输入不会增加 revision。`status` 只读取并显示失败项、未运行项、未终态收据及视图/证据漂移；`sync` 只归并终态，不会启动 Cargo。

独立容器完整门报告通过 `sync --quality-report <quality-check-*.json>` 接入同一解析器。解析器仍须验证已终态的 schema-2 `all` 报告、源码、双锁、完整计划和日志；部分阶段不能进入 required 清单。发布成功后，workflow 保存报告路径与 SHA-256，后续 `sync` 和 `status` 复用该绑定；原路径内容改变会拒绝，选择新报告须显式提供新路径。采集期间输入漂移不发布看板或视图；`register` 为新批次清空报告选择，旧选择保留在历史 board 中。

默认入口依赖当前本地登记的 board、baseline 和运行计划，这些证据位于被忽略的 `.sisyphus/evidence`，新 checkout 不自带它们。`status` 返回 `currentHead`、`baselineHead`、`headMatches`、`canSync` 和 `syncBlockedReason`；新 baseline 还返回 `sourceMatches`、`sourceDrift` 和 `registrationRequired`，区分 HEAD、Git 状态、index 及文件新增、删除、内容变化。`canSync` 表示登记输入允许归并，不代表门禁已通过。输入漂移需要重新登记，不能用 `sync` 修复；ignored evidence 的增加不改变源码快照。提交改变 HEAD 后，旧批次继续保留原 HEAD 与原结果；`needsSync` 仅表示历史视图或收据漂移，不会把旧证据认证为新提交。`run` 与 `sync` 会先收尾已有哈希绑定的发布事务，再在新执行或采集前拒绝 HEAD 错配。继续验收时显式调用 `register`，不能改写旧 baseline SHA 或自动继承旧 Pass。

`register` 要求 `.sisyphus/evidence/` 下尚不存在的唯一直接子目录，以及原运行计划和缓存退役收据的路径。它固定使用 `.sisyphus/evidence/required-gates-20261207-v2/required-coverage.json` 作为冻结登记规格种子，验证整个质量登记脚本及历史模块的哈希，并核对冻结历史元数据的摘要。兼容检查比较 Windows 与非 Windows 五个分组的实际定义和合批结果：命令参数、契约和批次顺序必须相同；必需测试名按集合比较且拒绝重复。实现文本可以重构，覆盖、平台和执行语义变化仍拒绝迁移。兼容证明绑定当前模块、runtime JSON 清单及规范化元数据的 SHA-256；旧 launcher 仅通过明确的 argv 迁移表反投影比对，不执行历史代码。新 baseline 保存当前 HEAD、完整 Git/source 快照、锁文件摘要、环境路径及 SHA-256 和旧 board 历史引用。所有门均从 `NotRun` 开始，执行记录为空，不复用旧批次的 Pass、Fail 或尝试记录。已有 dirty 内容可以登记作诊断输入，但整体保持 `UNVERIFIED`；后续 `run` 和 `sync` 拒绝登记快照之后的源码、索引或锁文件漂移。

新批次的 `board.md` 位于其 evidence 目录，canonical board 与 `CURRENT.md` 继续原位发布，生成视图不会反过来改变源码快照。登记先保存只写一次的 snapshot、baseline 和旧 board，再通过原有可恢复事务发布进度、视图与 CURRENT，最后写 board。发布前失败保留旧发布状态和新目录供追溯，重试需新唯一目录；存在 pending 发布时先恢复该事务。环境计划只作为执行配置引用，runner 保留原缓存、预算、资源和镜像约束，并把 `/evidence` 挂载指向新目录；历史环境引用本身不是新产品测试证据。

新 baseline 的 spec 附加挂载只允许仓库内既有的 `.tmp`、evidence 两个精确输出路径，附加环境只允许一次 `HOME=/tmp`。执行前拒绝源码覆盖挂载、重复项和其他环境覆盖；归并时用同一构造函数重建完整容器 argv，并核对 spec 摘要、登记计划与 owner，不能只检查命令末尾。合法输出挂载不构成 GUI 构建或原生运行证据。

```text
# 只读查看登记状态
python -B scripts/mainline-workflow.py status

# 为当前 HEAD 显式登记新批次；目录必须尚不存在
python -B scripts/mainline-workflow.py register --evidence-dir .sisyphus/evidence/<unique-batch> --plan <original-rust-plan.json> --retirement <original-retirement-completed.json>

# 执行精确注册的 spec，然后自动归并结果；prefix 必须唯一
python -B scripts/mainline-workflow.py run <unique-prefix>

# 归并已有终态，不执行产品测试
python -B scripts/mainline-workflow.py sync

# 预览并回收本工具独有的已完成暂存文件
python -B scripts/mainline-workflow.py clean
python -B scripts/mainline-workflow.py clean --apply
```

`tests/test_mainline_*.py` 是快速自动化回归，不运行产品 Cargo/Docker；`tools/embodied/tests/test_mainline_automation.py` 把它们纳入现有 `python-embodied-test` 的 unittest 发现范围，不增加 required 门或放宽通过条件。单独验证自动化可运行：

```text
uv --cache-dir .tmp/uv-workflow-probe run --no-project --offline --no-python-downloads --python 3.15.3 python -B -m unittest discover -s tools/embodied/tests -p test_mainline_automation.py
```

这些回归通过只说明执行与登记逻辑在夹具中符合契约。真实功能仍须运行对应原登记测试，完整验收仍由 `quality-check.py --stage all --strict-git-state` 和适用原生证据裁决。历史结果保留当时的源码和平台绑定；解析旧日志不会变成一次新的产品测试。未终态或证据缺失不能记 Pass；required 的失败行数、实际失败批次和失败测试事件分别呈现，不能当成独立缺陷总数。

直接执行 Cargo 测试时，runner 在进程边界合并 stdout/stderr，并自动委托 `mainline-test-evidence.py` 生成绑定外层收据、日志和源码的测试证据。workspace 的八条恢复/安全归属读取 `quality-gates.json` 并使用共享分段解析器；父测试失败不会因个别段通过而变绿。工作流从已绑定的 runtime wrapper 或直接 Cargo 失败日志提取用例名，workspace 归属行不重复计数。失败批次优先按规范化的源日志路径归并；相同命令的两次不同来源执行分别保留。`failedTestEvents` 是失败事件数，`failedTests` 是去重后的名称检索清单，具体来源与命令查 `failedBatches`，都不能当作独立缺陷总数。编译失败或缺证明时不合成失败用例，也不改变 Fail。证据生成失败单独报告，不自动重跑产品测试。缓存采样复用独立的只读测量容器，避免被测容器自然退出时终止采样；真实测量失败仍终止本次验收。

每次执行的验收必须同时具备：实际进程退出码、停止原因及必要的容器回收证明、前后独立源码快照、预算后验和适用的原测试解析证明。只有退出 0、无停止原因、输入匹配、预算通过且原测试证明完整时，才可登记该执行为 Pass。只有进程收据、运行中采样或空的失败用例列表均不足以通过；后验或解析失败保留原日志和终态，不自动重跑。

验证缓存统一以十进制 28 GB（28,000,000,000 B）为上限；mainline runner 在 27,932,891,136 B（低于上限 64 MiB）提前停止。采样间隔不包含测量耗时，周期观测不保证瞬时峰值或物理硬配额。分别报告观测峰值与后验终值；任一已观测值超过预算都必须披露，不能因前一次采样低于停止线而声称全程满足预算。容量停止、超时、采样或执行器异常归为基础设施停止，保留 required 的 Fail。工作流按源执行回执去重，显示停止原因、关联 required 行及证据，并优先提示解决该前置条件；同一次 workspace 的父门和八个归属不能计作九个独立缺陷。失败测试、失败批次与基础设施停止分别呈现，空列表只说明没有解析到对应事件。

缓存空间不足时，先确认没有消费者，按 Cargo 的 profile/target 目录核对占用及后续使用范围。保留即将复用的 debug 测试产物；已结束任务的生成中间缓存可用 Cargo 官方 `clean --profile <name> --dry-run --verbose` 预览，显式 target 另加 `--target <triple>`。先将实际列出的路径与单一规范化 profile 目录、文件身份及恢复方式绑定，再去掉 `--dry-run` 清理同一范围；不得使用无参数 clean、未经授权扩大预算或新建 target 规避限制。最终二进制、归档和失败数据库必须先核对各自证据与恢复用途，不能因目录名称直接清除。保留离线 registry、锁文件和当前 profile；其他 profile 之后需要时由固定工具链重新生成，不能承诺零成本恢复。Cargo 可能更新 target 根的 `.rustc_info.json`，复核时应单独记录该工具元数据变化，不将它误报为源码变化或忽略其他范围外差异。

只有缺口确实来自已完成的测试 ELF 时，才使用现有 `verification-cache-artifacts.py --control <登记控制根> --native <登记原生缓存根> --plan <精确计划>` 保全。计划逐项绑定路径、字节数、SHA-256、mode 和纳秒 mtime，且限制临时压缩包上限。压缩包与控制根共同计入 28 GB 验证缓存预算；独立读回、恢复映射持久化及源文件复核通过后才移除生成文件。该入口不选择目标，也不处理源码、库文件、链接或用户运行数据；恢复时按映射拒绝覆盖后续新文件。

Python 使用标准库 `unittest`、`subprocess`、`hashlib` 和现有工作流锁处理快测、进程退出与文件证据；同次只读观察可以复用，产品命令前后的完整快照必须独立取得。Rust 的依赖新鲜度和重编译由 Cargo 决定，JSON `compiler-artifact`/`fresh` 只作构建观测，不替代测试执行证明或授权缓存清理。CI 继续复用现有 Actions 的 job 依赖、平台矩阵、缓存和 artifact，不再添加调度器、常驻清理服务或第二套门禁清单。Cargo 选项以固定工具链随附的 `cargo help clean`、`cargo help test` 和官方手册为准；引入额外工具前，先证明现有工具不能解决实际阻塞。

执行和校验逻辑必须归属上述版本控制内的入口及其调用链。新逻辑先扩展现有实现，非平凡行为进入 `tests/test_mainline_*.py`，由既有 unittest 入口发现；文档记录输入、输出、失败语义和资源边界。`.tmp` 只保存临时数据，不作为门禁驱动代码来源；不得为一次故障另写执行器、清理脚本或第二套报告。精确 plan/spec JSON 属于既有入口的数据输入，仍须受其所有权、路径、哈希和注册命令校验。

发布前固定 board 和两个视图的原哈希，采集期间出现人工修改就拒绝覆盖。暂存事务先写快照与视图、最后写 board；中断后仅在目标仍为原值或候选新值时恢复。`status` 会发现未收口事务，下一次 `sync` 恢复。它不提供跨文件原子读取；程序读取以 board 提交点及其绑定哈希为准，视图不一致时先同步。

发布成功后自动回收本入口的已完成暂存。`clean` 可预览遗留暂存，`clean --apply` 只处理 owner 清单及哈希均匹配的 `.tmp/mainline-workflow/stage-*`。采用执行结束和状态同步时的清理，避免为了轮询暂存另开模型定时任务。证据、Cargo 缓存、故障数据库和来源不明内容继续按各自保留规则处理；本入口不会自动删除它们。

常规推进只在出现新信息时扩大范围：

| 情况 | 执行动作 | 避免的重复工作 |
| --- | --- | --- |
| 开始或接续任务 | 读取一次 `status`，从绑定回执定位当前失败和未运行门 | 不重新阅读整段对话或手写累计统计 |
| 同一断言已经精确复现 | 定位失败阶段、形成最小修复，再运行会识别该回归的测试 | 无源码变化或新诊断假设时不重复全组 |
| 定向回归通过 | 验证受影响调用者及跨层契约；最后执行原 required 门 | 不用局部通过覆盖原失败，也不提前全量重编译 |
| 同一运行已覆盖多个契约 | 复用原有 same-run attribution，保留源日志和失败传播 | 不把归属行重复执行或重复累计时长、测试数 |
| 容量不足或消费者仍存在 | 执行前拒绝启动；核对精确所有权和可恢复产物 | 不换缓存、不加预算、不反复构建后再清理 |
| 进程取消或执行异常 | runner 回收自己启动的容器和客户端，保留实际退出与收据缺口 | 不把无终态视为通过，不留下后台 Cargo 消费者 |

主代理持工作流锁，独占 Docker/Cargo/缓存与最终发布。子代理按文件所有权并行处理实现、快测和只读审阅；任务契约只携带必要的基线、接口、文件引用和验收命令。代理交付以可复用代码、测试和证据为准，过程消息只报告新失败、接口决策或可验证结果。机械同步和普通通过结果交给脚本，模型集中处理根因、设计取舍和需要审批的具体候选。

### 规范

- 工程入口放在 `scripts/`，测试放在既有 unittest discovery 中，证据和临时文件仍使用既有受管目录。
- 调度、状态、日志和跨平台工具适配使用共享 Python 实现，不增加 PowerShell/Shell 协调器或一层转发脚本。
- Linux 部署操作保留其原生 shell 实现；不要把原生平台验证当成跨平台结果。

### 分阶段验证入口

```text
python -B scripts/quality-check.py --list-stages
python -B scripts/quality-check.py --stage all --plan-only
python -B scripts/quality-check.py --stage quick
python -B scripts/quality-check.py --stage all --strict-git-state
python -B scripts/quality-check.py --stage gui
python -B scripts/quality-check.py --stage hygiene --strict-git-state --inventory-untracked-file-limit 50
python -B scripts/quality-container.py -- --stage all --strict-git-state --reuse-cargo-target
```

阶段与命令以 catalog 和实际 `--plan-only` 输出为准。`all` 不重复运行 `quick/core`；GUI 锁定安装和构建先于需要嵌入前端产物的 workspace 检查。runtime 兼容 Cargo 目标合批，目标行只在同次成功且完整的日志中核对 section/required tests 后归因。整仓测试仍用 `--no-fail-fast` 收集各目标失败，不放宽原测试范围。

局部阶段保留未选中 required 门的 `NotRun`，因此不能仅凭进程退出码宣称整体通过。完整同 HEAD、干净树、锁文件与工具链一致，且 required 和适用原生证据齐全时才有 `VERIFIED`；迁移契约自测通过不代表产品全门禁已经通过。

`quality-process.py` 在不同平台上使用同一个 argv 契约，只启动登记的 Python/原生门禁；Windows 上的 `.cmd`/`.bat` 批处理入口与 Node/npm CLI 均不被支持。取消先终止本次进程树或带随机标签的容器，再保留失败/aborted 证据，停止后续调度。缓存超预算时保留实际用量和已有结果，不自动删除缓存。

### 开发、收口与发布三段的验证口径

三个阶段的验证强度递增，后一段不能被前一段的局部结论替代：

- **开发中**（写代码或修缺陷时）：结构问题先用 CodeGraph 找调用者和共享根路径再动手；只运行受影响的测试目标（例如 `cargo test --locked -p claw-runtime --test runtime_services`），不为单点修复跑整仓；修错误行为时先留下当前会失败的用例（先红后绿），修复后用同一条命令验证转绿才算修复。
- **一批收口**（一个批次完成时）：按改动面归并验证——宿主或恢复语义改动跑对应阶段的契约测试目标，配置与持久化改动跑 config/file preimage 与 backup 契约，GUI 改动跑 `cargo test --locked -p claw-gui --no-default-features --features native --bin claw-gpui` 与 `cargo clippy --locked -p claw-gui --all-targets -- -D warnings`，部署脚本改动跑 `python -B scripts/quality-native-gates.py --gate deploy-script-contracts`；同一配置的测试一轮执行、结论按类别归属，不为每类结论重复执行同一条命令。
- **提交发布**（批次被接受、准备收口提交时）：完整门禁 `python -B scripts/quality-check.py --stage all --strict-git-state`，要求全程同一 HEAD、两份锁文件哈希一致、干净工作树，证据使用真实产物（`.sisyphus/evidence` 的证据 JSON/Markdown 与 `.tmp/quality` 的日志哈希）。partial 阶段的 `NotRun` 会使结果 `UNVERIFIED`，局部通过不能覆盖全局结论。

### 静态审查、白盒与黑盒验证

| 检查 | 实际证明的内容 | 入口 |
|---|---|---|
| 结构与静态审查 | CodeGraph 提供调用者和共享路径；Clippy、类型检查、governance 与 profile 依赖门分别检查源码约束 | 用 `quality-check.py --stage governance --plan-only` 查看实际命令，再执行对应检查 |
| 白盒回归 | 函数、状态转换、错误传播和跨层契约 | Cargo 指定测试目标、GUI Cargo 测试、Python unittest |
| CLI 黑盒 | 真实 Agent 读取、拒绝写入、确认后写入；原请求不重复发送 | `tools/embodied/check_cli_agent.py` |
| HTTP 黑盒 | 鉴权、运行与事件身份、SSE/快照一致、ACK 与 replay；诊断 profile 拒绝在线模型 | Linux 上的 `tools/embodied/smoke_gateway.py --inspection-only` |
| 物理仿真 | 固定 MuJoCo 4.0.0 的原生接触求解与可选模型装载 | `integrations/microduck/tests/test_mujoco4.py` |

`quality-ci.py test` 与本地门禁共用 `quality-test-evidence.py`。Cargo、unittest 和 Vitest 分别解析自己的输出；忽略、skip 和 todo 不算执行，只有进程成功且至少一项测试实际执行才通过。`test_quality_process.py`、`test_quality_test_evidence.py` 与 `test_quality_ci.py` 验证正常、空套件、全部跳过、异常退出和格式不符，在本地 hygiene 与 CI 中登记。Cargo 的同次运行归属不会使用其他框架的汇总行。

防劣化扫描器按根 `Cargo.toml` 的显式 workspace 成员扫描各自 `src`，同时扫描根 `src`；网关和 GUI 源码因此与其他包使用同一清单，构建缓存不进入扫描。缺失目录、读取错误或无效 UTF-8 会让测试失败。它是正则检查，不能证明 Rust 语法、动态调用路径或运行行为。手工 `ast_duplicate_scan.py` 等脚本也不属于当前门禁，不可据此宣称架构已验证。

黑盒测试使用私有配置、回环模型和独立数据目录。Rust 测试应在不含真实运行数据库的源码副本中执行，复用登记的 Cargo 缓存；复制后记录输入摘要。CLI 输出目录必须是仓库 `.tmp` 下的新目录，不能复用上次结果：

```text
uv run --no-project --offline --no-python-downloads --python 3.15.3 python -B tools/embodied/check_cli_agent.py C:/path/to/claw.exe .tmp/cli-agent-check
```

```bash
/path/to/managed/python -B tools/embodied/smoke_gateway.py --inspection-only /path/to/claw /path/to/claw-gateway /path/to/robotd
```

CLI 的确认写入证据不能替代 HTTP 在线模型验证；diagnostic profile 的拒绝结果不能扩展成模型可用结论。浏览器 IPC 样本只证明界面布局与错误展示，MuJoCo 接触自检也不能替代 `body_server` 接通、机器人场景回归或 HIL。证据必须绑定实际命令、源码与产物哈希、解释器、feature/profile 和退出码。

### 当前门禁与证据边界

质量报告由门禁生成到 `.sisyphus/evidence/`。按 `runStartedUtc` 找到本次报告，再核对 `stage`、提交、锁文件哈希、`status` 和 `repository.cleanStateStable`。候选只有在干净工作树上通过完整门禁后才可使用 `VERIFIED`。本地报告、CI 产物、原生分发、签名、SBOM 和 HIL 各有独立证据要求。报告解析规则见 [质量门禁](QUALITY_GATES.md)。

说明：

- Windows 按被测产物选择 MSVC/GNU 工具链；本轮 MSVC stable 自检已通过，不再以历史异常为由默认切到 GNU。正式 strict Clippy 仍须使用项目固定工具链并记录实际版本。
- `cargo fmt --all -- --check` 默认是 required；只有临时隔离格式漂移时才加 `--advisory-format`。
- 依赖审计使用 `cargo audit --no-fetch`，避免本地验证依赖网络状态；需要跳过审计时加 `--skip-audit`。
- GUI 为原生 GPUI 界面，使用 Cargo 构建、`cargo test` 与 Clippy 校验，不安装 npm 依赖。
- workspace inventory 默认验证 Cargo workspace 包存在且未被 `.gitignore` 覆盖；`quality-check.py` 加 `--strict-git-state` 会把未跟踪 workspace 源码作为失败处理，并对 `claw-gui` 包识别其 GUI 应用根目录。
- strict inventory 默认展示前 25 个未跟踪文件；可用 `--inventory-untracked-file-limit` 调整。
- 步骤日志默认写入 `.tmp/quality`，可用 `--log-dir` 改写；`--log-tail-lines` 设置安静步骤失败时补打的尾部行数，默认 80 行，不改变门禁判定。

质量 runner 的证据契约还包括：先记录 canonical repository root、HEAD、dirty 状态和两份锁文件 hash，再在每个 gate 后重新探测；记录实际执行的 rustfmt/Clippy 命令及版本，并为每个 gate 保存 repository snapshot。输入变化、探测不可用或只运行 partial stage 都会使结果 `UNVERIFIED`，不能从缺失命令推断通过。

root hygiene 的体积守卫只扫描以下生成/临时 scope，并同时执行单项预算和 managed total 预算：

| Scope | 用途 | 单项预算 |
|---|---|---:|
| `target` | Rust 构建产物 | 7,168 MiB（7 GiB） |
| `.tmp` | 测试、质量门禁和其他临时输出 | 1,536 MiB（1.5 GiB） |
| `.sisyphus/evidence` | 质量与协作证据（本 guard 不清理；`quality-check.py` 自行裁剪它自己产出的 `quality-check-*` / `aborted-*`） | 256 MiB |

managed total 上限为 8,192 MiB（8 GiB）。单项预算之和可以高于合计预算，合计仍是硬上限；这些预算只约束生成/临时状态，不是当前占用快照。logs、memory、output、audit、checkpoint、backup、recovery/quarantine 等运行时受保护状态不计入，也不由该 guard 清理。

Linux 验证的 Cargo home 与 target 共用仓库外的构建缓存，默认路径为 `<仓库绝对路径>-build-cache`，可用 `CLAW_VERIFY_CACHE_ROOT` 指定另一个仓库外的绝对路径。L0、L1 与 xtask 共用该路径，保留 `.fsq-claw-verification-cache-owner` 所有权标记，拒绝链接、外来缓存和未迁移的 `.tmp/container-cargo`、`.tmp/container-target`。存在 `.fsq-claw-verification-cache-volume` 时，该路径是控制根，实际缓存位于登记的 Linux 原生卷；入口先核对卷标签和两端 owner，不能重建空的旧 bind 缓存。控制根与原生卷合计执行 28 GB 守卫；容器通过只读 `/verify-cache`、`/verify-cache-control` 计量，通过 `/cargo`、`/target` 写入。GUI 依赖及输出继续隔离在 `.tmp/container-gui`。移动缓存不证明磁盘实际释放；清理仍须核对所有权和消费者。

体积守卫的安全清单：

- canonical root 必须是存在的目录，且根目录及其父路径不能是 reparse point；
- 每个 managed scope 必须保持在 canonical root 内，越界解析、非目录、扫描错误或 reparse scope 会失败关闭；
- 递归扫描跳过 reparse point，不跟随链接到工作区之外；缺失 scope 按零计量；
- 根目录临时文件模式（如 `clippy*.log`、`*_output.txt`、`*_results.txt`、`*_report.txt`、`*.tmp`）以及未忽略的额外 `target*` 目录会使检查失败；
- `.sisyphus/evidence` 只按 256 MiB 预算计量，永不由该 guard 自动删除；清理脚本只报告风险，不替代人工确认。

治理阶段通过 `scripts/quality-native-gates.py --gate governance-contract` 内调 `verify_release_metadata` 作为唯一的发布元数据实现：它通过锁定的 `cargo metadata` 校验 workspace 包的版本、license-file 与 repository 一致性，检查根 `LICENSE`、`about.toml`、release-candidate workflow 与 SBOM 生成器契约（cargo-cyclonedx 0.5.9、cargo-about 0.9.1）。该检查只证明输入与发布契约自洽，不执行 SBOM/许可证材料生成，不生成安装包或签名，也不宣称外部发布已就绪。

### 当前分发边界

[发布候选工作流](../.github/workflows/release-candidate.yml) 接收同一提交的 CI `quality_run_id`，验证五份二进制证据，再构建 Windows GPUI 并组装 CLI 包、合规材料和候选清单。合规工具准备与离线生成分开执行。手动核验、校验和与 GitHub Releases 操作见[发布与产物](RELEASING.md)。安装包、签名和 HIL 各自需要匹配的验收证据。

### GUI 品牌与应用图标

Windows 构建通过 [`icon.rc`](../crates/claw-gui/src/native/icon.rc) 嵌入 `icons/icon.ico`。[原生主题](../crates/claw-gui/src/native/theme.rs) 的 `app_icon` 使用 `128x128.png`，`mark` 使用可着色的 `claw-mark-mono.svg`。这些文件位于 [`crates/claw-gui/src/native/icons/`](../crates/claw-gui/src/native/icons/)。

工具栏和导航图标复用 `Icon::draw` 的 24 单位网格。图标按钮应有可访问的名称、可见焦点和可辨认的状态文本。

### GUI 桌面壳生命周期

原生 GPUI 壳层的启动与生命周期约定（`crates/claw-gui/src/native/`）：

- Windows release 构建链接为 GUI 子系统（PE Subsystem 2），不随进程附带常驻控制台；PE 子系统在构建主机用 `scripts/gui-acceptance-preflight.py preflight`（或 `dumpbin /headers`）核验，不放进单测套件以免被旧/缺失产物误触发。
- 单实例以 127.0.0.1 固定回环端口为槽位，不写磁盘锁或地址文件：bind 成功即主实例；端口被占时先探测，可达则作为次实例发唤醒信号后退出，不可达则短退避重试接管，重试耗尽返回显式 IO 错误而不是误判静默退出。进程死亡由 OS 释放端口，下次启动正常接管。
- 致命启动失败在 release 无控制台时追加写入配置根 `logs/startup-error.log`；落盘失败保留 stderr/退出码语义。
- 三平台打包模板在 `crates/claw-gui/packaging/`：macOS `Info.plist` 与 `ActivationPolicy::Regular`/reopen 回调、Linux `.desktop`+hicolor 图标、Windows 子系统与图标嵌入说明。macOS 与 Linux 无本机构建/实机环境时只做静态模板审阅，不宣称已实机验证；签名、公证、dmg/MSI/NSIS 与供应链材料不在当前 beta 边界内。

### Profile 与迁移验证

本地 `profiles` 阶段检查精简配置和依赖边界。[验证镜像](../docker/verify.Dockerfile) 使用隔离的 glibc 2.31 SDK 构建部署 ELF。独立运行 `check-microduck-linux.sh` 默认选择 Rust 1.99.1，可同时构建两种架构或指定一个目标。

[主线 AArch64 任务](../.github/workflows/quality.yml) 将 runner 的 `rustc --print sysroot` 只读挂载到容器，设置 `MICRODUCK_CI_TOOLCHAIN` 和 `MICRODUCK_AARCH64_RUST_SYSROOT`，并核对 `embedded-builder.txt` 中的 `rustc`、`cargo` 完整版本与宿主一致。以下命令供在验证镜像中独立运行。

```bash
sh scripts/check-microduck-linux.sh
sh scripts/check-microduck-linux.sh aarch64-unknown-linux-gnu
sh scripts/check-microduck-linux.sh --microduck aarch64-unknown-linux-gnu
sh scripts/check-microduck-linux.sh --microduck --profile release aarch64-unknown-linux-gnu
sh scripts/check-microduck-linux.sh --microduck --profile release x86_64-unknown-linux-gnu
```

前两条命令构建通用档，第三条构建 Microduck 研究档，最后两条选择性能优化并按架构分别输出。[构建目录与清单](../integrations/microduck/README.md#构建研究档)按 feature、profile 和 target 隔离。脚本对各档的 AArch64 宿主执行 8 MiB 上限。CI 选择通用档，另行检查宿主 ELF 架构、动态依赖、最高 glibc 符号版本、SHA-256 和 [7 MiB 上限](QUALITY_GATES.md#binary-size-budgets)。两种架构均随包携带由锁定源码构建的私有 SQLite，宿主通过相对 RUNPATH 加载 `lib/claw/libsqlite3.so.0`。网关和私有库单独计量。设备发布前还需设备镜像和硬件在环测试，覆盖掉电恢复、存储耗尽、网络乱序和断开、看门狗、急停及长时间运行。

日常回归用统一 Docker 镜像运行构建契约、FakeIo 和[原生与受管执行对照](../integrations/microduck/README.md#原生与受管执行对照)。内核验证另记宿主和来宾的架构、内核配置、加速器和启动记录。在 x86_64 WSL 上，AMD64 来宾显式选择 KVM，同时核对 QMP 的 `query-kvm` 与来宾串口结果。ARM64 来宾用 TCG 验证引导和接口。调度尾延迟、温升与持续负载在匹配的原生平台测量，并记录实际抢占模式。

新增可选 feature 时至少验证：

```text
cargo check --locked -p claw --no-default-features
cargo check --locked -p claw --no-default-features --features linux-embedded --profile embedded-release
cargo tree --locked -p claw --no-default-features --features linux-embedded -e features
```

生产构建只选一个高层 capability profile；嵌入式检查必须显式使用 `--no-default-features`。`--all-features` 只验证 feature 组合能共同编译，运行时按桌面 profile 处理，不能作为嵌入式构建或体积证据。

检查 dependency tree 时，`linux-embedded` / `minimal` 不应重新引入 cloud provider、network tool、shell、TUI、sandbox 或 keyring；`minimal` 还必须排除 platform 与 device bridge。SQLite memory/checkpoint 当前仍是两者的基线，不得在文档中宣称无文件系统或无 C 依赖。

## 快速清理

先用共享只读入口检查受管范围和预算；输出不会删除临时产物：

```text
python -B scripts/quality-native-gates.py --gate root-hygiene
```

`quality-native-gates.py --gate root-hygiene` 只报告预算和 reparse-point 风险，不自动删除 `.tmp` 或受保护状态。不要对未解析的变量、workspace root、用户目录或广泛 glob 执行递归删除；若要清理 `.tmp`，必须先确认没有 cargo/npm/CodeGraph 消费者，再针对已确认的具体子目录执行可恢复的人工操作。数据库损坏现场、`.claw-backup-*`、`state-corrupt-*`、审计日志和 CI metadata 不属于普通临时文件，清理前必须确认恢复与留证需求。

## 文档管理

- 项目文档 → `docs/`
- README → 根目录
- API 文档 → `docs/api/`
- 开发规范 → `docs/DEV.md`（本文件）
- 运行时架构与迁移边界 → `docs/CLAW_RUNTIME_ARCHITECTURE.md`
- 安全保证与限制 → `SECURITY.md`

文档只写可由当前代码、测试或 CI 产物证明的事实：

- 不记录未经同一提交复测的性能、启动时间、测试数量或质量分数。
- 引用 [CI 包体上限](QUALITY_GATES.md#binary-size-budgets) 时注明 target、feature 和 Cargo profile。产物实测值与长期优化趋势另附同条件的测量记录。
- SHA-256 audit chain 使用 `tamper-evident`，不能写成 `tamper-proof`。
- SQLite 快照只发生在启停边界，不写成连续备份或零数据丢失。
- 机器人 TCP 与通用 UDP telemetry 写成可信 transport 假设，不能写成安全通道；UDP 不得进入执行器命令配置。
- 架构或安全边界变更时，同一修改必须同步更新 [架构文档](CLAW_RUNTIME_ARCHITECTURE.md) 与 [安全文档](../SECURITY.md)。

## Microduck 资源与恢复验证

本轮共享预算与恢复候选的命令、退出码、来源和产物绑定记录在 `.sisyphus/evidence/shared-budget-20261105/`。测试器使用 `.tmp` 内自己的数据根及 TEMP/TMP，不借用运行数据；按文件所有权协调短测，冻结源码后再依次运行 Linux 严格 Clippy、完整门禁、双架构与正式性能/长测。已运行的旧候选不得代替新产物测试。

首次部署与 Python 实验入口保持分开：`claw status` 可以不打开数据库而报告已有文件、备份清单与待核对标记；`restart-state` 读取真实重启记录，`restart-permit` 仅申请次数，不终止或启动进程。后两者会在已存在的数据根创建必要的控制锁文件，不能当作纯文件读取。Linux `minimal` 不包含 OS 资源/重启功能；完整宿主启用 `os-resources`，不通过放宽 minimal 的依赖门禁实现它。

## 测试空间与缓存复用

开发验证共用一个已经确认归属的 Cargo target，不为普通、诊断、回归或每个子代理再建一套依赖缓存。Cargo 按架构和 profile 分开保存产物，详见[官方缓存说明](https://doc.rust-lang.org/cargo/reference/build-cache.html)。原有 `profile.dev.incremental=false` 保持不变。

Windows 的 MSVC 包装只提供编译环境；自动验证仍须显式设置已经核对归属的 `CARGO_TARGET_DIR`，并按原守卫计量，不能把包装脚本视为缓存选择器。读取活动日志使用支持共享读取的入口；完整解析、哈希和结果判定在子进程结束后执行。帮助与阶段列表只验证入口，不计作产品测试。

跨 HEAD 或锁文件继续使用同一仓库、同一任务的 target 时，可以运行：

```text
python -B scripts/quality-check.py --stage all --strict-git-state --cargo-target-dir <已登记的缓存目录> --reuse-cargo-target
```

`--reuse-cargo-target` 只在原 marker 的仓库、任务和路径均匹配时更新输入记录，保留旧记录到本次质量报告；Cargo 仍按源码、feature、工具链与锁文件校验依赖。它不接受无归属或其他仓库的目录，也不能与 `--cleanup-cargo-target` 同用。缓存复用不改变产物哈希校验、锁定构建或干净树要求。删除旧编译中间文件前确认没有编译和测试消费者，保留固定源码、锁文件、正式产物与故障现场。

使用外置 target 时，同时盘点仓库内遗留的 target，避免长期保存两套完整 debug 缓存。清理前逐项确认绝对路径、生成入口、链接和运行进程；可重建的编译中间文件直接清理，不再为它们创建完整备份。记录清理前后的磁盘可用空间，不能把逻辑文件大小当作实际释放量。

质量门禁在确认外置 target 的路径和归属后，分别在执行命令前和全部命令结束后统计普通文件的逻辑字节，并在报告中记录两次结果和固定的 28 GB 上限。目录内出现链接、扫描出错或超额时停止，不自动清理；即使指定了 `--cleanup-cargo-target`，容量检查失败时也保留该目录，其他情况下该选项的清理行为不变。这只是两个时点的检查，不是文件系统配额，不能阻止构建中途的峰值或其他进程并发写入；逻辑字节也不等于磁盘实际分配空间。

需要观察 Cargo 编译事件时，在调用环境设置 `CLAW_VERIFY_OBSERVE_CARGO=1`；`quality-container.py` 仅将该精确值透传为容器环境变量。coordinator 与 runtime adapter 共用 `quality-process.py` 的观察器，只对识别的 Cargo 编译命令追加机器输出格式；已有 `--message-format` 时保持原命令并标为 `Incomplete`。默认不启用，任意脚本内部的其他写入者不因此获得覆盖。

原有有界合并日志是事件的唯一载荷，`CargoObservation` 仅附命令、计数和完整性摘要；实际 artifact 路径仍从父结果 `LogPath` 对应的原始事件读取，并核对 `LogSha256`。未知或损坏事件、缺少成功结束事件、子进程失败或日志截断均标为 `Incomplete`，观察结果不改变原退出码、实际测试执行或 section 判定。合并流也可能包含测试自行输出的 JSON，因此这些记录不能证明完整缓存保留闭包、所有写入者覆盖或授权 GC。真实 Cargo 输出协议及跨平台兼容需要独立验收，合成事件测试不能替代。

缓存后端需先验证 Cargo 所需的时间精度；2026-11-28 的探针确认当前 Windows Docker bind 将亚秒 mtime 取整，原生 Linux 目录保留精度。稳定 compiler、SQLite 路径和 host 编译配置后仍发生同输入重编译，因此不在该后端重复大构建来验收热缓存，不通过修改时间戳、生产 sleep 或整套 clean 掩盖原因。原生卷迁移必须先登记归属、排空消费者和证明恢复路径，旧根与新卷共同遵守 28 GB 验证缓存上限。使用 `python -B scripts/migrate-verification-cache.py --volume-name <明确卷名> --receipt-path <仓库.tmp内回执>` 进行一次迁移；中断时只续接同一归属和卷。完成登记并投入构建后，journal 是迁移时的历史凭据，不能再运行迁移命令检查已经合法更新或清理的缓存。小 Cargo 目标复用只证明该探针；产品热缓存和包等价另行验收，详见[当前收口设计](specs/2026-11-22-microduck-integrated-design.md#原生-linux-缓存迁移与验证效率)。

本地构建与普通回归复用已登记的镜像和共享缓存，兼容 selector 合批串行执行，不按子代理、用例或轮次新增镜像或缓存。常规验证使用 `--rm`，执行结束后不保留容器；确需持续运行或不同 cgroup 的隔离试验时，先固定容器数量和职责。只读检查使用现有 Docker 或 WSL 命令，不启动诊断容器。现有环境不可用时先停止测试并核对原因，不自动创建同名替代环境。

启动前先用 `docker volume inspect` 核对所有命名卷已经存在及其归属；缺失时停止，不能让 `docker run --mount type=volume` 自动生成同名空卷后继续。镜像、卷和缓存分别计量，不把镜像的虚拟大小重复加到每个容器上。清理只针对已核对归属且无使用者的具体对象；卷显示 `0B` 不足以证明数据可删除，不执行全局 prune。

有本地运行数据时，在已核对源码清单的独立验证副本中运行 Cargo 测试。Cargo 会把测试进程的工作目录设为对应包目录；只设置 `TEMP` 不能隔离 `Config::default()` 的相对数据库路径。夹具必须显式配置独立的数据库、记忆、日志和临时目录，结束时关闭连接。验证副本的系统临时目录也设到其 `.tmp`；需要回环连接的测试须在允许本机 socket 的环境运行。系统凭据测试使用专用测试账户和凭据名，普通回归不访问开发者的凭据。

变异测试不能只凭不同的 Cargo path PackageID 假设输出文件名不同。本轮已观察到相同 workspace crate 覆盖同名缓存产物；反例保存在独立文件，结束后对受影响的 workspace 包做定向 clean 并从正式源码重建，不删除整套第三方缓存，不把变异缓存当正式通过证据。

长测事件使用 `resource_suite.py` 的流式 gzip，正常轮询只保留状态变化，同时累计全部样本的实际次数和延迟。每轮压缩 trace 的正常事件最多 14 MiB，另留 2 MiB 保存首错，合计 16 MiB；probe 子进程输出合计 2 MiB，摘要和替身效果日志各有独立上限。预启动服务的控制台也须限量采集；本轮启动器的验收要求是每个角色压缩日志最多 2 MiB、原始输入最多 64 MiB，由资源组外的控制端保存字节数和哈希。语音回放记录大小、身份和结果，跳过音频载荷。触顶使该轮失败并保存首错，不能截断后继续宣称通过。所有轮次的 DB、WAL、备份和日志另行实测，不把事件上限称为整个试验空间上限。`.sisyphus/evidence` 保留摘要、来源与日志哈希以及必要首错，完整受限 trace 放在测试卷或 `.tmp`，不再复制多份；审计、未决动作和恢复副本按各自保留规则管理。Docker 卷内删除量、Windows 文件逻辑大小和宿主实际可用空间分别记录，不据此声称虚拟磁盘已经缩小。Python 字节码是生成物，不纳入源码快照；正式命令可设置 `PYTHONDONTWRITEBYTECODE=1`。

测试夹具结束时先关闭实际工作任务、连接池和文件句柄，再清理自己创建的临时数据库。复验使用同一个构建缓存；同一缺陷不重复复制完整现场，保留一份可复现原件、对应源码摘要和各次结果即可。来源不明文件、未决恢复记录及唯一失败现场不自动清理。备份容量与有效代次需要单独验收：配置里出现 `retention` 不能证明生产路径已回收旧代，也不能靠扩大预算维持测试通过。
