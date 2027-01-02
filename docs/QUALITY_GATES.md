# Quality Gates and Release Evidence

Release evidence requires a clean commit, a `VERIFIED` result from all required gates, and matching CI artifacts. The local runner records `Cargo.lock` explicitly. The gated input fingerprint also covers `tools/embodied/uv.lock`, which the `python-embodied-lock` gate checks against the Python project.

## Fixed categories

| Category | Weight | Required evidence |
|---|---:|---|
| Software | 20 | Windows/Linux Rust test matrix, the native GPUI entrypoint test, release binary build, and UI/UX scorecard contract |
| Recovery | 20 | graph per-run idempotency, committed-output replay, uncertain-effect handling, checkpoint/state backup restore, runtime recovery, configuration preimages |
| Security | 20 | path/SSRF/policy/audit/sandbox boundary contracts and Rust dependency audits |
| PortabilitySize | 15 | `minimal` and `linux-embedded` profiles; CI dependency and binary architecture/size limits |
| HardwareContract | 15 | device-controller watchdog/lease/transport faults, RobotBrain, and robot tool-policy contracts; deployment-script contracts are maintained as a separate manual workflow and do not gate this mainline category |
| Maintainability | 10 | strict Clippy, warning-free rustdoc, formatting, and repository hygiene |

Categories are all-or-nothing: a category earns its weight only when all of its applicable hard gates pass. Evidence coverage is the percentage of applicable hard gates with a real pass or fail result for the same clean commit. A failure counts as executed evidence but earns no category points. Scores below 100 are diagnostic only and must never be used as a lower release threshold.

For **required** gates (`Required=true`; the runner computes `releaseRequired = Required -and stage not in {quick, core}`), `NotRun`, an explicit skip, a downgraded hard gate, a missing tool/lockfile/hash, an unknown repository identity, or a dirty tree makes the whole result `UNVERIFIED`. Complete evidence with a failed required gate is `FAILED`; complete clean evidence with all required gates passing is `VERIFIED`. Advisory gates (`Required=false`, e.g. the unix-only Microduck contract steps) are recorded with their actual `Fail`/`NotRun` result, count toward disclosure but not toward the verdict, and every such row must be itemized when a `VERIFIED` report is quoted — a `VERIFIED` report with advisory failures is still a 100-score verdict over required gates only, never a claim that those advisory steps passed.

## Current local evidence boundary

完整软件门使用 `python -B scripts/quality-check.py --stage all --strict-git-state`。`quality-gates.json` 登记阶段和非-runtime 门，`runtime-contracts.json` 是 runtime 命令与 required tests 的唯一来源。`quality-plan.py` 投影计划；`quality-check.py` 编排并发布 schema-2，`quality-process.py` 管理子进程/取消/有界日志，`quality-test-evidence.py` 处理全部测试框架与 Cargo section，`quality-verdict.py` 计算判定。

Linux CI 与本地完整门共用 `quality-native-gates.py --group all`，兼容目标合批且保留 `--no-fail-fast`、精确测试名与完整父测试证明。Windows 与非 Windows 投影、命令和批次顺序通过冻结历史元数据摘要核对；新批次不会继承历史执行结果。零测试、全跳过、缺父汇总、缺 required tests、日志截断或原生非零退出均不能通过。同次归因证明不足则执行目标自身命令。

CI 使用 `quality-ci.py` 复用同一进程与证明实现，Actions 继续负责 OS/feature 矩阵、来源 API 与 artifact 传输。二进制架构/大小、Windows PE 子系统/栈预留、发布候选 provenance 和工具/input 哈希仍独立验证。旧 PowerShell 协调器和委托层已移除；退休命令只能出现在冻结历史映射/夹具中，执行器明确拒绝启动它们。

专项批次只有库目标且各契约声明完整 required tests 时才使用去重后的 `--exact` 用例集合；含集成目标的批次仍完整执行。runtime 保存输入、各批日志/回执、最终结果与失败夹具，取消后不再调度新批次。测试输出与状态变更不能把专项通过提升为整库通过。

测试清理须先确定独立契约和保留目标。仅验证自写替身、没有触达产品的测试应合入真实实现测试；相同测试在同次、同 feature/platform 下的重复执行可复用证据。故障条件、持久状态、平台或 feature 不同的检查保留。`ignored` 的能力反例、由父测试启动的子进程 helper 和需要外部环境的用例必须分别登记，不能一起当作废弃测试删除。上述框架能力不代表全库结果已经通过。

源码中的相同函数体、缺少直接断言、测试名称和静态计数只用于生成审阅候选。须沿调用链检查共享断言、真实实现及父测试派发后才裁决。宏生成、参数化、条件编译和环境跳过的实际数量，以同次执行日志为准。2026-11-21 的历史核对记录保存在当次验收机器的 `.sisyphus/evidence/microduck-integrated-20261119/validation/20261121-unified-image/report.md`。

本节不固定日期或计数。当前 local evidence 的解析规则（`docs/STATUS.md` 有同一规则）：

- 当前证据由门禁生成到 `.sisyphus/evidence/`。按 `runStartedUtc` 选择本次 `quality-check-*.json`，再从 `stage` 判断覆盖范围。
- 报告自身的 `status`、`score`、`applicableGates`/`evidencedGates`、commit、锁文件 hash 和 `repository.cleanStateStable` 是唯一可引用的事实；不得把任何数字手工写进文档。
- 判定规则不变（作用于 required 门，即 `Required=true` 且 stage 非 quick/core 的步）：`dirty=true` 或 `cleanStateStable=false` → `UNVERIFIED`；完整证据且有 required gate 失败 → `FAILED`；完整、干净、全部 required 通过 → `VERIFIED`。`--stage all` 只选择 hard-gate stages（workspace/recovery/security/profiles/hardware/gui/governance/hygiene）；`quick`/`core` 的 6 个步骤（`check-runtime`/`check-tui`/`test-runtime`/`test-tui`/`test-providers`/`test-root`）是其真子集，分别被 `check-workspace`、`clippy-workspace-strict`、`test-workspace` 全量覆盖，因此在 all 报告中显示为 advisory NotRun 属于设计语义，不是遗漏门禁。advisory 门（`Required=false`，如 Windows 宿主上的 unix-only Microduck 契约步、无 bash 宿主上的 deploy script contracts 步——登记为响亮红行或 NotRun 而非污染所在阶段）按其实际 `Fail`/`NotRun` 记录并参与披露，不参与判定；引用 `VERIFIED` 报告时必须逐项列出 advisory 失败/未运行行——`VERIFIED` 只是对 required 门的满分判定，绝不宣称 advisory 步通过。本地软件门 `VERIFIED` 也不等于 beta 发布验收：人工 IME/读屏/恢复页取消/macOS-Linux 实机等证据缺口以 `docs/specs/2026-12-21-0.0.1-beta-final-spec.md` §12 为准。
- 任何 `VERIFIED` 报告只对它绑定的那个提交有效。历史成功、失败和文档对齐重跑报告全部保留在 `.sisyphus/evidence/`，仅供追溯，不能覆盖当前状态；发布判断必须使用同一提交新生成的 local/CI evidence。
- `releaseEligible=false` 表示 local attestation 仍需匹配 CI artifact 证据；`embeddedReleaseEligible=false` 通常因 HIL `NotRun`，不能把软件门禁当作设备证明。

## UI/UX optimization loop

The `gui` stage retains the [`ui-ux-scorecard-contract`](../scripts/quality-native-gates.py) gate, which checks concrete backend event/snapshot contracts rather than subjective visual claims. The former React source rubric (`ui-ux-score`) was retired with the React/Tauri frontend; GPUI UI/UX static quality is carried by the real-device acceptance hard gate (semantic tokens, visible focus, ≥44px targets, screen-reader equivalent, reduced motion) and the native GPUI entrypoint test.

The real-device acceptance checklist is run against the same commit and recorded in the quality evidence; it does not by itself establish release eligibility. A GPUI change is accepted only when no critical accessibility check regresses, the entrypoint and scorecard-contract tests cover the changed interaction, and the acceptance walkthrough shows no unreachable primary action. Score values must not be hardcoded into current documentation.

The intended loop is: baseline → one cohesive interaction change → targeted test → scorecard → 375/768/1024/1440 smoke → full GUI gate → compare evidence → retain or revert. A lower score is a stop signal even when the build still passes; a higher score without behavioral evidence is not sufficient.

Agent-assisted work follows the repository collaboration contract in [`AGENTS.md`](../AGENTS.md): child agents may report `STARTED`, `PROGRESS`, `DECISION_REQUEST`, `BLOCKED`, `READY_FOR_REVIEW`, `FAILED`, and `COMPLETED`, but may not widen file ownership or approval scope. A child result is scoped evidence only. The parent must bind the result to the same HEAD, dirty-state probe, lockfile hashes, exact command, exit code, and evidence digest before advancing the batch. `TARGETED_VERIFIED` and `INTEGRATION_VERIFIED` never imply release eligibility; only the complete clean evidence state can produce `VERIFIED`.

## Local gate

From the repository root, run:

```text
python -B scripts/quality-check.py --stage all
```

`governance` 是独立的必需阶段，检查规范入口、严格 workspace 归属、生成状态、生产伪实现、GUI 绕过 GraphRunner 的路径，并在内部调用 `verify_release_metadata` 实施发布元数据一致性（由 `scripts/quality-native-gates.py --gate governance-contract` 触发）。后者读取锁定的 Cargo workspace metadata，校验 workspace 包的版本/license/repository、根 `LICENSE`、`about.toml` 与发布工作流契约。当前 dirty tree 或未归属 workspace 源码会使该阶段失败；这是保护证据可信度的预期行为。

Every real run gets a timestamp-plus-random run ID and writes its Markdown/JSON record under `.sisyphus/evidence`. Command logs live under `.tmp/quality/<run-id>/`, so a later invocation cannot overwrite logs referenced by an earlier report. Each record includes the run ID, log path and SHA-256, initial and final commit and dirty state, initial and final `Cargo.lock` hash, toolchain probes, exact command, actual exit code (or `null` when the process never started), duration, category result, and local decision. The runner captures the canonical repository root before creating evidence files, reserves the final report paths, records the actual fmt/Clippy command and version, then probes `HEAD`, Git status, and the lockfile again after every gate. Per-gate repository snapshots are part of the report. Therefore, even a caller-supplied `--report-dir` inside a non-ignored repository path prevents `VERIFIED`. Any input change or unavailable probe makes the result `UNVERIFIED`. Gates omitted by a partial stage are retained as `NotRun`; no passing evidence is inferred from an absent command.

Local evidence has `attestationScope: local` and is necessary but never sufficient for release eligibility. Even a clean local `VERIFIED`/100 result must be paired with the matching-commit CI evidence and its binary artifact checks.

Completed reports and aborted receipts include `execution`: the gate platform, operating system, kernel release, machine architecture, and verification-container flag/image. Markdown displays the same platform identity. These fields describe the process that ran the gates; a Linux kernel under WSL or Docker does not establish Windows-native execution or identify the physical host. Older schema-2 reports without these fields retain their original evidence boundary; rendering them shows an unknown execution platform rather than inferring one from repository paths.

Partial stages are useful for iteration but cannot produce release evidence. `--plan-only` and `--list-stages` describe commands without executing them and intentionally do not create evidence. `--skip-audit` and `--advisory-format` are local diagnostic overrides and always prevent `VERIFIED` status. Reports are always written after an actual run; the retired `-Report` switch is rejected.

Cargo 与 Python unittest 门要求成功进程且非零执行测试数。Ignored, skipped and todo cases do not count as executed. Each gate selects its own output format; Cargo same-run attribution ignores other frameworks' summaries. CI uses `scripts/quality-ci.py test` to reuse the local gate's parser without rerunning the workspace. `scripts/quality-native-gates.py --gate test-execution-contract`, required by local hygiene and CI repository hygiene, checks that zero tests, all-skipped suites, malformed totals and child failures are rejected.

Process-test helpers marked `#[ignore = "launched by …"]` are invoked by their owning parent with an exact test name and bounded child-process handling. Their standalone ignored rows do not count as executed or missing behavioral coverage. Ordinary ignored tests retain their existing unexecuted status; do not infer helper ownership from `ignored` alone or run all helpers with `--ignored`. The shared Cargo parser uses the enclosing test section's final summary, so nested child summaries cannot inflate the parent's execution count or conceal its failure. Overlapping command scopes are reported separately; only matching target, features, platform and frozen inputs permit same-run reuse, and their test totals are never blindly added as unique coverage.

The Rust no-stub test reads the root Cargo workspace member list and scans each member's `src` plus the root `src`, including the gateway. Input read failures and invalid UTF-8 fail the scan. Its regular expressions are source checks, not an AST parser or proof of runtime behavior. Black-box CLI/HTTP checks supplement these gates with real entry points, identities, ACK/replay and observed side effects; their isolated fixtures, interpreter/profile and binary hashes must be recorded separately. An IPC browser fixture or a MuJoCo contact smoke cannot substitute for native-host, online-model, robot-scene or HIL evidence.

### Same-run test attribution

The shared catalog in `scripts/quality-gates.json` owns same-run attribution. Recovery and security gates can reuse matching Cargo sections from `test-workspace`; individual runtime contracts can reuse matching sections from `runtime-all-contracts`. The planner supplies the current attribution inventory, so documentation does not maintain a separate test count. These are references to execution already completed in the same run, not extra executions.

- The coordinator finds the source only among earlier rows of the current run. The attributed row retains the source log path, SHA-256, exit code, timing and `postRepository` snapshot. Its `Note` identifies the source and run ID and states `own command not re-executed`.
- A passing source must have complete logs and the target Cargo parent section, required tests and filter matches. Missing or incomplete section evidence runs the target command independently. A failed source remains a failure for every contract attributed to it; this does not imply a separate product defect for each row.
- A source that is NotRun cannot supply evidence. Partial stages therefore keep their independent commands. Attribution never turns missing execution into Pass.
- Different features, profiles, test formats or independent CI jobs require their own executions. Python unittest gates do not use the Cargo-section attribution parser.
- Since the D2 gate merge (2026-12-19), the 36 runtime contract cases are counted only under the aggregated `runtime-all-contracts` gate (and their four family gates in partial stages). Their individual plan rows are retained as non-required attributions for traceability; they are not independent required gates, do not enter the required verdict, and do not remove the aggregated execution.

### 测试面归属标注（H13，2026-12-20）

本节只读核对 `quality-gates.json` 与 `runtime-contracts.json` 的归属登记，不新增 required 门、不改动 requiredTests 集合、不调整 required 计数。“专属契约”指在 catalog/runtimeContracts 中以 `--test <SectionBin>` 或 `--lib` 精确选定该测试目标并逐 section fail-closed 校验的门；未登记专属契约的测试目标由 required 全量门 `test-workspace`（`cargo test --locked --workspace --no-fail-fast`）兜底执行。`test-root`（`cargo test -p claw`）属 `core` 阶段、非 required 便捷门，不承担判定覆盖。

| 测试面 | 测试目标（SectionBin） | 归属门 | 覆盖说明 |
|---|---|---|---|
| claw-sandbox 库内测试 | `claw_sandbox`（`src/sandbox.rs`，`--lib`） | `sandbox-boundary-contract`（security） | 专属契约：`cargo test -p claw-sandbox --lib`；attribution `SourceGate=test-workspace`、`SectionBin=claw_sandbox`，整 lib 执行。 |
| claw-runtime `runtime_services` | `runtime_services`（`tests/runtime_services.rs`） | `runtime-services-recovery-contract`（recovery） | 专属契约：`cargo test -p claw-runtime --test runtime_services`；attribution `SourceGate=test-workspace`，整测试二进制执行；其中 2 个 `#[ignore]` 用例为父测试派生的子进程 helper，独立不计入执行覆盖。 |
| 根 `anti_regression_test` | `anti_regression_test`（`tests/anti_regression_test.rs`） | `security-boundary-contract`（security） | 专属契约：`cargo test -p claw --test anti_regression_test security`，按 `security` filter 归属；其余用例由 `test-workspace` 全量兜底。 |
| 根 smoke / agent_core / e2e / protocol_compliance / vector_chain | `integration_smoke`、`agent_core_integration`、`e2e`、`protocol_compliance_test`、`vector_chain`（`tests/`） | `test-workspace` 全量兜底 | 无专属契约行；这些根集成目标由 required 全量门 `test-workspace` 执行，`test-root` 为 core 非 required 便捷门，不重复承担判定覆盖。 |
| claw-device-bridge `udp_device` | `udp_device`（`tests/udp_device.rs`） | 暂无专属契约；`test-workspace` 全量兜底 | 已登记的 device 专属契约仅选 `robot_controller`（device-controller-contract）与 `tcp_device`（device-transport-fault-contract），`udp_device` 未列入；仅由全量门执行，未设逐用例 fail-closed 归属。是否补登记专属契约见本节末裁决项。 |
| claw-tools `skill_integration_test` | `skill_integration_test`（`tests/skill_integration_test.rs`） | 暂无专属契约；`test-workspace` 全量兜底 | 已登记的 claw-tools 契约 SectionBin 为 `robot_tool`、`claw_tools`（lib）；`skill_integration_test` 未列入；仅由全量门执行，未设逐用例 fail-closed 归属。是否补登记专属契约见本节末裁决项。 |

**待主代理裁决（DECISION_REQUEST，B 车道未自行加门）**：`udp_device.rs` 与 `skill_integration_test.rs` 当前只由 `test-workspace` 全量门覆盖，缺少专属契约的逐 section fail-closed 归属。它们不属于未执行盲区（全量门会跑），但是否需要在 `runtime-contracts.json` 补登记专属契约与 requiredTests，属 A 车道 JSON 范围，本波不擅自新增 required。

### Workspace 测试门构成注记（2026-11-16 基线，历史实测，不设阈值）

以下数字来自 20261116-160406986-d8e882bb142b4331a26075cc9cb113ae 报告（commit 6335661）及其 `workspace-test-workspace.log`，只陈述该次运行的构成，不是当前状态声明，不构成阈值或预算；每次运行应重新实测，不得引用本段数字作为现状。

- test-workspace 门总时长 228.5 秒（报告 `DurationMs` 228478），构成三分：编译段 12.02 秒（日志第 3 行的 `Finished` 行，整次 cargo 调用唯一的 Finished，位于所有测试段之前）；执行段约 207.8 秒（42 个测试二进制段各自父进程结果求和，约占门的 91%——优化空间在测试执行本身，不在编译）；其余约 8.7 秒为等待/开销（cargo 逐二进制启动与 doctest rustdoc 编译等；日志无时间戳，无法进一步归因）。
- 执行段集中于少数慢段：claw_runtime 库单测 110.31 秒（665 个测试，占执行段约 53%）——其中单个测试 `managed_ack_bounded_retry_absorbs_maintenance_gate_busy_over_thousand_acks` 在日志第 1673 行打印 `has been running for over 60 seconds`，一个测试占该套件一半以上时间；storage_reservation_accumulation.rs 29.57 秒；claw_tui 库 17.88 秒；tests/runtime_services.rs 17.22 秒（其中 15.14 秒是测试派生的 helper 子进程输出，已含在父结果内，不重复计入；直接对全部结果行求和会得 223.06 秒并出现负余数，反证父结果口径正确）；facade_estop_under_load.rs 8.20 秒。
- 同运行归属消去了这 8 个门的重复执行（该次基线合计约 35 秒/次全量运行）。跨运行方差很大——20261117 同机同缓存同门实测 456.1 秒（基线的两倍）——所以归属收益只能定方向（基线推算约 8.5%），落地后须以新报告重测。

Cargo check, build, test, Clippy, tree, and package-resolution commands use `--locked`. `cargo fmt` and `cargo audit` do not expose a compatible `--locked` option; rustfmt does not resolve dependencies, and cargo-audit reads the existing lockfile directly. The local runner probes `cargo audit --version` before execution. If cargo-audit is unavailable, the audit gate is `NotRun` and the whole record is unscored `UNVERIFIED`; an available audit that executes and finds a vulnerability is a real failed gate and produces `FAILED` evidence.

## CI gate

[Mainline CI](../.github/workflows/quality.yml) runs on pushes to `main` and `develop`, pull requests targeting `main`, a weekly schedule, and manual dispatch. It pins Rust `1.100.1`, Python `3.15.3`, uv `0.13.15` and cargo-audit `0.22.1`. The mainline AArch64 builder mounts the runner’s Rust sysroot read-only and checks both `rustc --version` and `cargo --version` against the runner. The [manual deployment workflow](../.github/workflows/deploy-contracts.yml) declares its own Rust `1.99.1` and Python `3.15.2` pins. The Microduck simulation environment uses Python `3.12.16`.

The offline Python probe records the selected interpreter. A mismatch fails the CI probe and yields `pythonVersionMatches: false` with an `UNVERIFIED` local report. CI checks out the RustSec revision pinned by `RUSTSEC_DB_REVISION`. The local `rust-audit-offline` gate reads the locally available advisory database. Compare database revisions as well as `Cargo.lock` when investigating different audit results. A missing audit tool leaves incomplete evidence. A completed audit with vulnerability findings fails the security gate.

Required CI jobs cover formatting, Clippy, rustdoc, repository hygiene, workspace inventory, governance, platform and feature tests, the Rust gateway and Python tools, recovery and formal models, simulated hardware contracts, binary architecture and size, dependency boundaries, GPUI and the Rust audit. Deployment script contracts run separately. The mainline Linux job also runs the [password SSH regressions](../deploy/radxa-zero3w/tests/test_password_ssh.py) for client configuration and tunnel arguments. The Windows `pc-agent` job runs the configuration case. Both use local fixtures. Board login and live gateway requests require separate device evidence.

Each binary-size job reads and validates the ELF/PE machine field, then records a normalized architecture bound to the matrix target; the Windows job derives that label directly from the PE machine code, while the Linux jobs accept it only after the ELF machine matches the matrix expectation. Each successful job uploads the exact checked binary together with a manifest containing its Rust toolchain, variant, target, feature set, Cargo profile, profile output directory, commit, Cargo.lock hash, size limit, SHA-256, machine identifier and normalized architecture. A failed check can leave a diagnostic artifact without a binary manifest. When the run identity and size limit match, the summary can report the measured size, limit and excess alongside the missing-manifest error. The failed job still blocks promotion. The final `Quality Gate Evidence` job uses `if: always()`, downloads all five binary evidence artifacts, recomputes their size and SHA-256, and validates the manifest machine/architecture binding against the expected matrix values. It rejects any missing artifact or mismatch against the pinned toolchain, checked-out commit, lockfiles, expected feature set, profile, output directory or architecture facts. It records every upstream job and validation result in Markdown and JSON, uploads the summary even after failures, and fails unless all jobs and artifact bindings are complete. `releaseEligible` can be true only for `VERIFIED`/100 evidence with a clean checkout, matching commit and lockfiles, and every downloaded binary hash validated. A skipped or cancelled job or incomplete artifact is `UNVERIFIED`, not a pass.

### Binary size budgets

CI checks the host executable against a hard limit for its target, feature and Cargo profile. The profile and output directory must both match. The limits include roughly 8–12% headroom over the [reference CI measurements](https://github.com/loopgap/fsq-claw/actions/runs/52806387560). One MiB is 1,048,576 bytes.

| Target | Feature | Profile and directory | Limit |
|---|---|---|---:|
| Linux x86-64 | `pc-agent` | `release` | 28 MiB |
| Linux x86-64 | `minimal` | `release` | 19 MiB |
| Linux AArch64 | `linux-embedded` | `embedded-release` | 7 MiB |
| Windows x86-64 | `pc-agent` | `release` | 24 MiB |
| Windows x86-64 | `minimal` | `embedded-release` | 7.5 MiB |

The AArch64 `linux-embedded` CI runtime additionally includes `bin/claw-gateway` and the private SQLite library under `lib/claw/`. Its manifest binds the complete runtime tar by file name, size and SHA-256. The aggregate and candidate scripts check its required files, relative symlink and embedded host hash. The 7 MiB limit applies to the host alone. The [Microduck research profile](../integrations/microduck/README.md#构建研究档) has its own output directory and includes a read-only observer. Both AArch64 builds must pass the script's 8 MiB host limit before any separate CI size check.

Track size and performance over successive builds. Compare executable bytes, cold-start time, resident memory (RSS) and p95 request latency using the same target, profile, features, toolchain, hardware and workload. Record the commit, lockfile hashes, build and test conditions, sample count and artifact hash with each result. Tighten limits when repeated measurements show sustained savings with the same functionality.

### Temporary storage budgets

The root-hygiene volume guard measures only generated/temporary scopes. It applies each scope budget and then the managed-total budget:

| Scope | Purpose | Per-scope budget |
|---|---|---:|
| `target` | Rust build artifacts | 7,168 MiB (7 GiB) |
| `.tmp` | Test, quality-gate, and other temporary output | 1,536 MiB (1.5 GiB) |
| `.sisyphus/evidence` | Quality and collaboration evidence; protected from auto-cleanup | 256 MiB |

The managed-total budget is 8,192 MiB (8 GiB). Per-scope budgets may sum above that aggregate cap; the aggregate remains a hard limit. Runtime-protected state (logs, memory, output, audit, checkpoints, backups, recovery and quarantine) is excluded from this cleanup budget. These are static guardrails, not a claim about current occupancy or release eligibility.

The guard's safety checklist is part of the gate contract: the canonical root and its parent path must exist and must not contain a reparse point; every managed path must resolve inside that root; scans skip reparse points and refuse out-of-root, non-directory, or scan-error cases; a missing scope is measured as zero; forbidden temporary root files and unignored extra `target*` directories fail the check; `.sisyphus/evidence` is measured but never auto-deleted. The guard reports budget and reparse risks; it does not perform cleanup.

Hardware contract tests use deterministic software transports and mocks. They prove protocol, watchdog, lease, telemetry, and policy behavior; they do not claim hardware-in-the-loop, electrical, timing, calibration, or field validation. Embedded release remains blocked until a matching artifact hash has separate HIL evidence; software gate evidence cannot substitute for that evidence.

### Deploy script contracts

`python -B scripts/quality-native-gates.py --gate deploy-script-contracts` delegates to [`xtask shell-static`](../xtask/src/shell_static.rs). It checks the five scripts in `scripts/deploy/` and the board scripts under `deploy/`, excluding generated `payload/` directories. Each script gets its own `bash -n` check. ShellCheck runs at warning severity when available and records `SKIP` when unavailable. The health-probe and bundle self-tests check both exit codes and summary lines. For the storage-ledger and WAL thresholds see [the monitor contract](deploy/monitor-contract.md).

The local `hardware` stage marks this gate as advisory. The manual `Deployment Script Contracts` workflow first builds the `claw` probe and then runs the gate on Linux. Its result is separate from the mainline `HardwareContract` category.

Guarded robot evidence additionally binds the exact device identity, boot session, firmware, calibration and SafetyEnvelope to the tested artifact. Contract tests must cover V2 staged ACK, replay/out-of-order/deadline/session rejection, ACK loss without non-idempotent replay, telemetry freshness/completeness, protective-stop latching, safety-lane admission under ordinary saturation, and restart/shutdown recovery. A successful host write or `Received`/`Accepted` ACK is never sufficient evidence for `Applied` or `SafeState`. Missing HIL measurements, an unmatched fingerprint, a dirty tree, or an unavailable Rust build keeps `ROBOT_DEPLOYMENT_BLOCKED / HIL_UNVERIFIED` even when GUI and static checks pass.

`ROBOT_DEPLOYMENT_BLOCKED / HIL_UNVERIFIED` is this document's name for a policy state, not the name of a gate step. It maps to the report fields `embeddedReleaseEligible` and `hilEvidence`. `scripts/quality-check.py` currently assigns those two fields unconditionally — `embeddedReleaseEligible = False` and `hilEvidence = "NotRun"` — so today they are a constant of the report schema, not the output of any computed HIL gate. No gate step turns them into anything else, and the blocking policy above is what they are meant to express once device-matched HIL evidence exists.

### Robot software simulation gate

`scripts/stress-test.py --robot-simulation` is the bounded, hardware-independent stress entry. It invokes only the exact `claw-runtime` integration test `robot_brain::robot_simulation_stress`; it must not fall back to the broader robot test suite. The test receives `FSQ_ROBOT_SIMULATION_ITERATIONS` and `FSQ_ROBOT_SIMULATION_CONCURRENCY`, and emits exactly one structured `robot_simulation_metrics` line containing only directly observed command outcomes, normal/safety peaks, physical calls, latency sample count, host-only p50/p95/p99, unexpected errors, permit leaks and safety starvation. Busy/replay are measured by the admission stress tests; GUI/store ring bounds and SQLite token/raw-telemetry absence are measured by their targeted tests, not represented as constant fields in this line.

The script fails closed when the exact test or metric line is unavailable, duplicated, malformed, under-sampled, or reports a capacity/resource violation. It checks that the reported iteration/concurrency values equal the requested values, normal and safety peaks stay within their fixed runtime limits, physical calls do not exceed commands, and all reported error/leak/starvation counters are zero. `simulation_host_latency_*` is a mock/host scheduling measurement only; it cannot establish real stop time, stop distance, jitter, sensor coverage, calibration or HIL readiness. Criterion medians remain separate and are never relabeled as request p95/p99.

Robot simulation commands use a repository-external shared `CARGO_TARGET_DIR`; repeated runs must reuse that directory and must not create per-run build copies. The evidence report stores bounded command output and summary metrics only. Missing HIL evidence, even with a passing simulation gate, keeps `ROBOT_DEPLOYMENT_BLOCKED / HIL_UNVERIFIED` (`embeddedReleaseEligible` / `hilEvidence`; see the note above on how those fields are currently assigned).

## Distribution boundary

[候选发布工作流](../.github/workflows/release-candidate.yml) 核对 CI 运行所属仓库、工作流、分支、提交、运行次数及结论，再校验下载的质量摘要和五份二进制证据。主线通过后，候选还需满足合规材料 16 MiB 和整包 128 MiB 的上限。候选清单中的 `published`、`publicationEligible` 均为 `false`。生成与核验步骤见[发布与产物](RELEASING.md)。安装包、签名、实机与 HIL 验收分别记录。

## Historical reports

Existing reports under `docs/archive/` or `.sisyphus/evidence` are retained for traceability, but historical scores and prose summaries are not release evidence. Only current-schema local evidence with stable initial/final repository inputs plus matching-commit CI JSON/Markdown evidence, matching lock and downloaded-artifact hashes, and `VERIFIED` status can support a desktop release decision. Embedded release additionally requires matching-artifact HIL evidence.
## Autonomous governance gate

Every high-risk autonomous iteration must produce a durable proposal before it can affect runtime state. The governance gate checks the `governance_changes` ledger, reviewer identity, candidate fingerprint match, protected-core/plugin rules, and audit references. A proposal that is `proposed`, `rejected`, `stale`, or fingerprint-mismatched is not an authorization. The gate also checks that a registered apply command has at least one production caller, so a "registered but never invoked" apply path cannot stay green. ECC review is intentionally separate and cannot activate model, prompt, permission, plugin, source, or workspace-rule changes.

The GUI confirmation flow and Debug governance panel are presentation adapters only; the RuntimeFacade remains the enforcement point. Automated checks must prove that presentation code does not call RuntimeController activation or mutate tool profiles directly.

## Runtime logging, memory and recovery gate

The runtime logging gate verifies that `workspace.logs_dir`, retention days, cleanup interval and bounded queue capacity round-trip through configuration. Diagnostic cleanup may remove only exact `claw-diagnostic-YYYY-MM-DD.jsonl` files; `audit.jsonl`, SQLite databases, checkpoint files, manifests, backups and recovery quarantine files must remain untouched. The writer must flush on runtime shutdown, report dropped records and surface the last I/O error without blocking request execution.

The resource gate verifies SQLite pool bounds and busy-timeout configuration, bounded TaskPool submission/cancellation, and the absence of an unused global task index. Recovery checks must cover checksum-backed backup status, startup quick-check restore, quarantine of the damaged live database and the 30-second status cache; a cached projection must not replace startup recovery validation.

Runtime admission uses the same bounded gate in Facade and Kernel. Active ordinary work is capped by both agent.max_concurrent_runs and ResourceLimits.active_tasks (at most 8); at most 16 callers may wait. A full entry returns retryable `busy` without creating a durable claim, including replay traffic; inside an accepted entry, replay precedes execution-slot waiting. Trusted local read-only diagnostics have one separate non-queued slot and a Kernel-enforced side-effect restriction. Tool dispatch must hold both global and per-tool permits before `Prepared`. `scripts/stress-test.py` records the same HEAD, dirty state, lock hash, command exit codes, configured iteration/concurrency, and observed Busy count; `--robot-simulation` additionally requires the exact structured robot metrics contract above. Criterion latency regressions remain scheduled/manual evidence rather than a release claim.

Durable admission also enforces `runtime.max_outstanding_runs` (default 256) for every non-terminal request. Terminal detail collection follows the configured retention and row limits. The original fixed retry-window receipt survives ACK and detail collection; unexpired receipts are never evicted to admit new work, and the configured receipt capacity rejects admission instead. Unacknowledged Agent completion checkpoints are retained. Token chunks use a bounded volatile accumulator and are never written as SQLite events; a sequence gap requires snapshot resynchronization. `.tmp/quality` keeps the union of the newest 20 runs and the newest 14 days. `.sisyphus/evidence` applies the same union to the artifacts `quality-check.py` itself produced — it matches only its own `quality-check-*` and `aborted-*` file names and scans the top level only, so anything else in that directory is never touched — and is checked against a 256 MiB preflight limit. A run that ends on an unexpected exception writes an `aborted-<runId>.json` receipt before its temporary files are removed, so an aborted run stays distinguishable from a run that never started.

## 产物新鲜度不变量与验收 preflight/postflight

产物新鲜度由两层保证：`gui-release-build` 构建门在构建后自动断言 Windows release 二进制 PE Subsystem==2（非 Windows 跳过并注明）；`scripts/gui-acceptance-preflight.py` 是 preflight/postflight 单一入口，其唯一状态源是全仓一份 `.sisyphus/evidence/gui-manifest.jsonl`（构建门与验收 preflight 都向它追加记录，不再维护第二状态文件）。验收前跑 preflight（终止只匹配被测 exe 绝对路径的旧实例，校验 exe mtime 不早于 GUI 及其依赖 crate 源码的最后修改时间且 PE Subsystem==2），验收后跑 postflight 清理进程、临时窗口与临时 home；报告只引用 manifest 行号，不重复抄写 SHA。任何被引用的可执行或生成产物若 mtime 早于其依赖源码最后修改时间，即判 stale 作废重建重验，旧二进制结论标 superseded。

## 容器化门禁

宿主入口为 `python -B scripts/quality-container.py -- --stage all --strict-git-state --reuse-cargo-target`。整个 stage 只启动一次正式镜像容器，容器内 Python entry 调用同一个 `quality-check.py`，没有 Shell/PowerShell 门禁协调器。`--plan-only` 只投影计划，不启动 Cargo 或修改 target marker。

| 职责/契约 | 当前实现 |
| --- | --- |
| 唯一镜像 | `docker/verify.Dockerfile` 的 `IMAGE-REF` 和 `IMAGE-ID-PIN`；`verification-image.py` 校验本地唯一项目 tag/ID，候选模式不构成正式资格 |
| 镜像证明 | 宿主冻结真实 inspect ID、inventory、随机 run token 和源码哈希，以只读收据传入；按不可变 ID 启动。容器门禁校验收据后在当前容器实际探测工具能力；缺全部证明为 NotRun，部分或不符为 Fail |
| 依赖审计 | 容器内 cargo-audit 读取锁定 `Cargo.lock` 与同步的 RustSec advisory-db；npm 报告绑定链已退役，无第二依赖审计源 |
| 固定输入 | 保留 Rust/uv/Python/原生 SDK 与数据库 pin。配方不再安装 PowerShell；已安装镜像是否重建必须单独以实际镜像证据说明 |
| 挂载与执行资源 | `/repo:ro`，只开放既有 `.tmp`、evidence、`/cargo`、`/target`；默认 `--network none`，非 Windows 使用调用者 UID/GID；固定 2 CPU、4 GiB 内存、256 PID、`/tmp` 256 MiB tmpfs（rw/exec/nosuid/nodev）与 `CARGO_BUILD_JOBS=2` |
| 缓存 | 继续使用仓库外原有 owned cache 或已登记的原生卷，验证全部父路径、owner、卷标签与迁移状态，不新建第二缓存 |
| target | `quality-target.py` 统一 schema-1 marker、HEAD/lock 绑定、显式复用/清理；空挂载仅在合法容器上下文认领，未归属数据拒绝 |
| 预算 | 两套预算相互独立，勿混淆：workspace  hygiene 总量预算 8 GiB（`quality-budgets.py` 的 `ROOT_HYGIENE_TOTAL_BUDGET_MIB`，coordinator 前后记录）；owned Cargo target 生命周期标记预算 28 000 000 000 字节（`quality-target.py` 的 `BUDGET`，target/cache 认领与清理用）。`verification-cache.py` 一次遍历统计 bind/native 联合逻辑字节；超额保留证据和缓存 |
| 取消 | 核对本次随机 run label 后停止指定容器，等待本次客户端退出，不按名称前缀清理其他消费者 |
| 参数 | 宿主 image/cache 选项由外层消费；report/log/target 宿主路径不透传到容器。阶段及 required 判定仍由 catalog/coordinator 决定 |
| 缓存迁移 | `migrate-verification-cache.py` 显式执行，在同一迁移容器内复用原 probe/journal/resume；不会在普通门禁中隐式迁移或清理 |
| 原生部署域 | `xtask shell-static` 继续拥有部署静态规则和自证；原生脚本的语义不在此次编排迁移中重写 |

容器契约测试通过只证明这些接口。Rust workspace、runtime/profile、GUI、审计、CI artifact 与 HIL 是否验收仍取决于同一候选的实际证据；HIL 不能由 Docker 测试替代。

`--plan-only`、`--list-stages`、`--skip-audit` 阶段不发起依赖审计。容器保持 `--network none`；离线 cargo-audit 读取锁定 `Cargo.lock` 与同步的 advisory-db，漏洞由 RustSec 审计判定器拒绝；npm registry 与两份 npm 原始报告采集链已退役，不再保存第二份报告及哈希。

本地或容器质量入口显式使用 `--allow-cache-over-budget` 时，仍会检查缓存身份、所有权、结构、marker 并记录执行前后字节数；该选项仅跳过容量上限拒绝，使门禁可继续执行。任何带此选项的完整运行都必须为 `UNVERIFIED`，不得用于资格认证。主线 `mainline-run.py --allow-cache-over-budget` 同样只豁免本次容量比较，收据保留命令执行结果、容量测量和豁免状态；主线进度将其标为 `Unverified` 并继续保留结构/归属校验。后续单独评估缓存清理或扩容。

报告目录的 256 MiB 容量检查累计普通文件字节，保留历史失败 fixture 中的 Unix socket 节点；不连接或删除这些节点。扫描仍拒绝符号链接、重解析点、其他特殊文件和读取错误。Cargo 缓存继续使用只允许普通文件及目录的严格扫描，证据扫描不改变缓存规则。

### Runtime formal models

本地 `recovery` 阶段和主线 CI 的 `formal-models` job 都运行六个有限 TLA+ 模型，覆盖激活诊断、动作恢复、请求生命周期、快照激活、准入与安全通道、关闭排空。CI 下载固定版本的 TLA+ Tools 1.7.3 并校验 SHA-256，然后上传 TLC 日志和 JSON 报告。本地把同一 JAR 放到 `.tmp/formal-tools/tla2tools-1.7.3.jar` 后运行 `python -B scripts/check-formal-models.py`。

[`AdmissionDrain`](../formal/AdmissionDrain.tla) 检查预留与交接、取消后后台占用、停止槽隔离和归还通知。在请求有限、内部步骤弱公平且后台最终完成的假设下，关闭最终完成。Rust 回归另查未轮询的取消、关停中与关闭后的请求拒绝、许可结算和统一截止时间。

这些模型只验证各自声明的有限状态空间，不证明 Rust 精化、SQLite 持久化、设备行为、调度公平、硬实时或 HIL。模型假设和实现映射见[运行时架构与形式化验证审查](specs/2026-12-17-runtime-architecture-and-formal-verification.md)。模型门禁是恢复类别中的一个 required job，不能替代 Rust 恢复测试或硬件证据。

### 历史实测基线（2026-11-19，Windows 宿主 Docker Desktop 29.9.3，证据 `.tmp/three-step/containerizer/`）

合约门禁（当时尚未下沉至 xtask 的 `scripts/check-deploy-contracts.ps1`，同一棵 d7e1fdb dirty 树）：容器内含 docker run 开销 3.31-3.42 秒（3 次实跑全部 exit 0），宿主 27.0-28.1 秒（3 次实跑 exit 0）。容器内拆解：docker run 空 overhead 约 0.4-0.6 秒、pwsh 启动约 0.2 秒、shellcheck×8 约 1.1 秒、test-health-probe 自证约 1.1 秒、deploy-bundle 布局回归约 1.0 秒。这是下沉前的历史测量。当前脚本仅委托 xtask shell-static，静态检查与自证由 Rust 编排；静态层≤2.0秒、自证层≤8.0秒分别验收，不能用两层总和代替静态层门槛。verdict 一致性：退出码一致（0/0），19 条判定行 18 条完全一致，唯一差异是容器多执行了一项——`test-deploy-bundle.sh` 共享库布局回归容器内 PASS（通过 6 / 失败 0，镜像有 aarch64 执行能力），宿主缺 `aarch64-linux-gnu-gcc` 按脚本自身纪律显式 SKIP，两侧都没有伪造通过。

证据执行位置实证：`-Stage governance -InContainer` 真实容器运行发布的证据 `quality-check-20261118-163351433-89ed206a16c34083b66efd93e334e34e.json` 中 `schemaVersion=2`、`options.inContainer=true`、`options.containerImage=fsq-claw-verify:20261118`，Markdown 证据含 `Execution location: container (CLAW_VERIFY=1, image: fsq-claw-verify:20261118)`，步骤日志落在宿主 `.tmp/quality/<runId>/`——与容器内路径 `/repo/.tmp/quality/<runId>/` 是同一份文件。该运行的 governance-contract Fail 是容器镜像无 rg 的诚实失败（fail-closed），不是容器化机制的缺陷。

CI 侧 claw 可得性修复（2026-11-19 独立复审发现的 CI 回归）：CI hardware-contracts job 的「Deploy script contracts」步在 cache 恢复与任何构建之前运行，而 `test-health-probe.sh` 的 storage_ledger / wal_db_sizes 探测点本轮起委托 `claw probe`（`scripts/deploy/health-probe.sh` 的 resolve_claw_probe 五级解析全空时如实判 2）。把两脚本复制到无 target 目录的根模拟 CI 干净 checkout 实跑：26 项断言「通过 2 / 失败 24」（24 条 "claw probe 不可得"）→ 退出 1 → required job 必红。修复：job 内在合约门禁之前恢复 cargo 缓存并新增 `cargo build --locked -p claw --bin claw` 步骤——构建产物落在 checkout 的 `target/debug/claw`，即 resolve_claw_probe 的最后一级兜底 `$REPO_ROOT/target/debug/claw`；同条件下复跑（claw 就位、仍无 CARGO_TARGET_DIR/CLAW_PROBE_BIN）：26 项「通过 26 / 失败 0」→ exit 0。

镜像统一（2026-11-19 TS-I1）：此前 `fsq-claw-stage3:20261111`（sim/exp 常驻容器基座）、`fsq-claw-stage3:mujoco4`（microduck 具身线，统一时镜像已不在本地）、`fsq-claw-builder:20261118`（aarch64 交叉构建）、`fsq-claw-verify:20261118`（门禁）并存。`docker/verify.Dockerfile` 重写为自包含多阶段（rust digest 钉死工具链 + debian 同源基座 + qemu/交叉 gcc + shellcheck 0.10.0 + pwsh + git/patch + uv/mujoco venv 一次装齐，构建时 `test_mujoco4.py` 真实无头仿真自证通过），产出统一镜像 `fsq-claw-verify:20261119`（3.71GB）。旧标签处置：`fsq-claw-builder:20261118` 已删；`fsq-claw-stage3:20261111` 被运行中容器 `fsq-claw-stage3` 持有，登记缓删（`docker rmi fsq-claw-stage3:20261111`，待容器退役）；`fsq-claw-verify:20261118` 旧门禁镜像本体已删、标签重指统一镜像（兼容 `scripts/quality-check.ps1` 的 `$script:VerifyImageRef` 常量，常量更新后应移除别名）。`integrations/microduck/mujoco4.Dockerfile` 的 FROM 已改指统一镜像（仅一行，mujoco 层在统一镜像中幂等重装，独立标签重建时机由 microduck 工作线决定）；`.tmp/stage3/container-run.cmd` 的常驻容器镜像引用改指统一镜像（原"重建容器后需补装 patch 与 QEMU"的 rem 已过时——统一镜像自带；exp*.sh 只按容器名 `docker exec fsq-claw-stage3` 引用，不涉及镜像名，无需改动）。
