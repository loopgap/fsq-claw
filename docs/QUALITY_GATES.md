# Quality Gates and Release Evidence

Claw uses evidence-producing hard gates, not a heuristic quality grade. A build is release-eligible only when its evidence says `VERIFIED`, every hard gate ran and passed, the source tree was clean, and both lockfiles were hashed.

## Fixed categories

| Category | Weight | Required evidence |
|---|---:|---|
| Software | 20 | Windows/Linux Rust test matrix and the GUI typecheck/lint/test/build pipeline |
| Recovery | 20 | graph per-run idempotency, committed-output replay, uncertain-effect handling, checkpoint/state backup restore, runtime recovery, configuration preimages |
| Security | 20 | path/SSRF/policy/audit/sandbox boundary contracts and Rust/npm dependency audits |
| PortabilitySize | 15 | `minimal` and `linux-embedded` profiles; CI dependency and binary architecture/size limits |
| HardwareContract | 15 | device-controller watchdog/lease/transport faults, RobotBrain, robot tool-policy contracts, and the deploy-script contracts (`bash -n` + shellcheck + health-probe regression self-test via `scripts/check-deploy-contracts.ps1`) |
| Maintainability | 10 | strict Clippy, warning-free rustdoc, formatting, and repository hygiene |

Categories are all-or-nothing: a category earns its weight only when all of its applicable hard gates pass. Evidence coverage is the percentage of applicable hard gates with a real pass or fail result for the same clean commit. A failure counts as executed evidence but earns no category points. Scores below 100 are diagnostic only and must never be used as a lower release threshold.

For **required** gates (`Required=true`; the runner computes `releaseRequired = Required -and stage not in {quick, core}`), `NotRun`, an explicit skip, a downgraded hard gate, a missing tool/lockfile/hash, an unknown repository identity, or a dirty tree makes the whole result `UNVERIFIED`. Complete evidence with a failed required gate is `FAILED`; complete clean evidence with all required gates passing is `VERIFIED`. Advisory gates (`Required=false`, e.g. the unix-only Microduck contract steps, or the deploy-script contracts step on a host without bash — registered as loud red or `NotRun` rows instead of poisoning the stage they sit in) are recorded with their actual `Fail`/`NotRun` result, count toward disclosure but not toward the verdict, and every such row must be itemized when a `VERIFIED` report is quoted — a `VERIFIED` report with advisory failures is still a 100-score verdict over required gates only, never a claim that those advisory steps passed.

## Current local evidence boundary

本节不固定日期或计数。当前 local evidence 的解析规则（`docs/STATUS.md` 有同一规则）：

- 当前证据由门禁生成到 `.sisyphus/evidence/`。按 `runStartedUtc` 选择本次 `quality-check-*.json`，再从 `stage` 判断覆盖范围。
- 报告自身的 `status`、`score`、`applicableGates`/`evidencedGates`、commit、锁文件 hash 和 `repository.cleanStateStable` 是唯一可引用的事实；不得把任何数字手工写进文档。
- 判定规则不变（作用于 required 门，即 `Required=true` 且 stage 非 quick/core 的步）：`dirty=true` 或 `cleanStateStable=false` → `UNVERIFIED`；完整证据且有 required gate 失败 → `FAILED`；完整、干净、全部 required 通过 → `VERIFIED`。advisory 门（`Required=false`，如 Windows 宿主上的 unix-only Microduck 契约步、无 bash 宿主上的 deploy script contracts 步——登记为响亮红行或 NotRun 而非污染所在阶段）按其实际 `Fail`/`NotRun` 记录并参与披露，不参与判定；引用 `VERIFIED` 报告时必须逐项列出 advisory 失败/未运行行——`VERIFIED` 只是对 required 门的满分判定，绝不宣称 advisory 步通过。
- 任何 `VERIFIED` 报告只对它绑定的那个提交有效。历史成功、失败和文档对齐重跑报告全部保留在 `.sisyphus/evidence/`，仅供追溯，不能覆盖当前状态；发布判断必须使用同一提交新生成的 local/CI evidence。
- `releaseEligible=false` 表示 local attestation 仍需匹配 CI artifact 证据；`embeddedReleaseEligible=false` 通常因 HIL `NotRun`，不能把软件门禁当作设备证明。

## UI/UX optimization loop

The GUI has a separate weighted scorecard at [`scripts/check-ui-ux.ps1`](../scripts/check-ui-ux.ps1), executed as part of the `gui` stage. It checks concrete contracts rather than subjective visual claims: mobile drawer/desktop sidebar behavior, skip-link and route focus, keyboard editing guards, reduced motion and touch action, projection state feedback, canonical runtime event tests, rendering boundaries, overflow protection, and minimum touch targets.

The scorecard is diagnostic and iterative, while the CI GUI job invokes it with the configured minimum as a hard gate; it does not by itself establish release eligibility. Every UI iteration should record the scorecard output against the same commit and link it from the quality evidence. A change is accepted only when no critical accessibility check regresses, the score remains at or above the configured minimum, the GUI tests cover the changed interaction, and the multi-viewport smoke check has no horizontal overflow or unreachable primary action. Scores must not be hardcoded into current documentation.

The intended loop is: baseline → one cohesive interaction change → targeted test → scorecard → 375/768/1024/1440 smoke → full GUI gate → compare evidence → retain or revert. A lower score is a stop signal even when the build still passes; a higher score without behavioral evidence is not sufficient.

Agent-assisted work follows the repository collaboration contract in [`AGENTS.md`](../AGENTS.md): child agents may report `STARTED`, `PROGRESS`, `DECISION_REQUEST`, `BLOCKED`, `READY_FOR_REVIEW`, `FAILED`, and `COMPLETED`, but may not widen file ownership or approval scope. A child result is scoped evidence only. The parent must bind the result to the same HEAD, dirty-state probe, lockfile hashes, exact command, exit code, and evidence digest before advancing the batch. `TARGETED_VERIFIED` and `INTEGRATION_VERIFIED` never imply release eligibility; only the complete clean evidence state can produce `VERIFIED`.

## Local gate

From the repository root, run:

```powershell
pwsh -NoProfile -File scripts/quality-check.ps1 -Stage all
```

`governance` 是独立的必需阶段，检查规范入口、严格 workspace 归属、生成状态、生产伪实现、GUI 绕过 GraphRunner 的路径，以及由 `scripts/check-release-metadata.ps1` 实施的发布元数据一致性。后者读取锁定的 Cargo workspace metadata，并校验 workspace 包的版本/repository 与 GUI `package.json`、`package-lock.json`、Tauri 配置中的版本对齐。当前 dirty tree 或未归属 workspace 源码会使该阶段失败；这是保护证据可信度的预期行为。

Every real run gets a timestamp-plus-random run ID and writes its Markdown/JSON record under `.sisyphus/evidence`. Command logs live under `.tmp/quality/<run-id>/`, so a later invocation cannot overwrite logs referenced by an earlier report. Each record includes the run ID, log path and SHA-256, initial and final commit and dirty state, initial and final `Cargo.lock` and GUI `package-lock.json` hashes, toolchain probes, exact command, actual exit code (or `null` when the process never started), duration, category result, and local decision. The runner captures the canonical repository root before creating evidence files, reserves the final report paths, records the actual fmt/Clippy command and version, then probes `HEAD`, Git status, and both lockfiles again after every gate. Per-gate repository snapshots are part of the report. Therefore, even a caller-supplied `-ReportDir` inside a non-ignored repository path prevents `VERIFIED`. Any input change or unavailable probe makes the result `UNVERIFIED`. Gates omitted by a partial stage are retained as `NotRun`; no passing evidence is inferred from an absent command.

Local evidence has `attestationScope: local` and is necessary but never sufficient for release eligibility. Even a clean local `VERIFIED`/100 result must be paired with the matching-commit CI evidence and its binary artifact checks.

Partial stages are useful for iteration but cannot produce release evidence. `-PlanOnly` and `-ListStages` describe commands without executing them and intentionally do not create evidence. `-SkipAudit` and `-AdvisoryFormat` are local diagnostic overrides and always prevent `VERIFIED` status. The legacy `-Report` switch remains accepted for compatibility; reports are now always written after an actual run.

### Same-run test attribution

`test-workspace`（`cargo test --locked --workspace --no-fail-fast`，默认特性、同一登记 Cargo 缓存）已经执行了 recovery 与 security 两个类别里 8 个契约门各自单独重跑的同一批测试二进制。这些门使用同运行归属（same-run attribution，定义表 `$script:AttributionSources` 在 `scripts/quality-check.ps1`）：运行循环按定义顺序执行、workspace 阶段先跑，归属门不再重复执行自己的命令，改为引用同一 runId 里 `test-workspace` 的那次执行。证据模型规则：

- 归属行与独立运行行可区分：归属行的 `Note` 以 `attributed to test-workspace in the same run (runId <id>)` 开头并写明 `own command not re-executed`，其 `LogPath`/`LogSha256`/`LogBytes`/退出码/时长继承自源门、指向同一日志文件——这是对同一次运行的引用，不是复制的第二条运行记录。
- 三条硬保证：同 runId 绑定（源门只在本次运行已记录的结果里查找，归属行写明 runId，跨运行引用在结构上不可能）；源门失败时归属行显式连带失败（`Note` 注明 contract fails with it，绝不静默通过）；已执行计数从源日志继承——只有当源日志能证明对应测试段真实执行过（重计规则与 `RequireTestExecution` 相同），且声明了过滤器的门能在该段中找到自己的过滤测试结果行，归属才成立；否则该门回退为执行自己的命令，记录普通的执行行。
- 归属行只可能是 `Pass` 或 `Fail`，不是 `NotRun`（required 门 `NotRun` 会把整次运行判 `UNVERIFIED`）；partial 阶段（如单跑 `-Stage recovery`，此时 `test-workspace` 未选中记 NotRun）下所有归属门自动回退为正常执行，行为与引入归属之前一致。
- 归属清单与不可归属项：8 个门归属到 `test-workspace`——runtime-services-recovery-contract（整二进制 `tests/runtime_services.rs`）、graph-recovery-contract 与 state-backup-contract（claw_runtime lib 的 `graph::tests`/`backup::tests`）、config-preimage-contract（claw_config lib `preimage`）、file-preimage-contract（claw_tools lib 单测）、security-boundary-contract（`tests/anti_regression_test.rs` 的 security 子集）、sandbox-boundary-contract（claw_sandbox lib 整段）、audit-chain-contract（claw_tools lib `audit` 子集）。配置不同的门不可归属，仍各自执行：robot/microduck 门（`--features robot`）、profiles 门（`--no-default-features`）、gui 门（npm）、以及 CI 任务（独立机器上的独立执行）。

### Workspace 测试门构成注记（2026-11-16 基线，历史实测，不设阈值）

以下数字来自 20261116-160406986-d8e882bb142b4331a26075cc9cb113ae 报告（commit 6335661）及其 `workspace-test-workspace.log`，只陈述该次运行的构成，不是当前状态声明，不构成阈值或预算；每次运行应重新实测，不得引用本段数字作为现状。

- test-workspace 门总时长 228.5 秒（报告 `DurationMs` 228478），构成三分：编译段 12.02 秒（日志第 3 行的 `Finished` 行，整次 cargo 调用唯一的 Finished，位于所有测试段之前）；执行段约 207.8 秒（42 个测试二进制段各自父进程结果求和，约占门的 91%——优化空间在测试执行本身，不在编译）；其余约 8.7 秒为等待/开销（cargo 逐二进制启动与 doctest rustdoc 编译等；日志无时间戳，无法进一步归因）。
- 执行段集中于少数慢段：claw_runtime 库单测 110.31 秒（665 个测试，占执行段约 53%）——其中单个测试 `managed_ack_bounded_retry_absorbs_maintenance_gate_busy_over_thousand_acks` 在日志第 1673 行打印 `has been running for over 60 seconds`，一个测试占该套件一半以上时间；storage_reservation_accumulation.rs 29.57 秒；claw_tui 库 17.88 秒；tests/runtime_services.rs 17.22 秒（其中 15.14 秒是测试派生的 helper 子进程输出，已含在父结果内，不重复计入；直接对全部结果行求和会得 223.06 秒并出现负余数，反证父结果口径正确）；facade_estop_under_load.rs 8.20 秒。
- 同运行归属消去了这 8 个门的重复执行（该次基线合计约 35 秒/次全量运行）。跨运行方差很大——20261117 同机同缓存同门实测 456.1 秒（基线的两倍）——所以归属收益只能定方向（基线推算约 8.5%），落地后须以新报告重测。

Cargo check, build, test, Clippy, tree, and package-resolution commands use `--locked`. `cargo fmt` and `cargo audit` do not expose a compatible `--locked` option; rustfmt does not resolve dependencies, and cargo-audit reads the existing lockfile directly. The local runner probes `cargo audit --version` before execution. If cargo-audit is unavailable, the audit gate is `NotRun` and the whole record is unscored `UNVERIFIED`; an available audit that executes and finds a vulnerability is a real failed gate and produces `FAILED` evidence.

## CI gate

The CI workflow pins Rust `1.99.1` for every Rust job and includes that version in cache identities and binary manifests. It also pins cargo-audit `0.22.1`. The embodied-Python interpreter is pinned to `3.15.2`, and both entrances resolve it with the same offline probe (`uv run --no-project --offline --no-python-downloads --python 3.15.2 python --version`, version defined once as `$script:EmbodiedPythonVersion` in `scripts/quality-check.ps1`): CI installs the interpreter and fails the probe step on any mismatch, while the local gate records the probe in its toolchain table and reports `pythonVersionMatches: false` with a reason and an `UNVERIFIED` record — a version mismatch is registered as-is on both sides, never silently passed. Audit installation/version probing and vulnerability findings are classified separately: an unavailable binary produces incomplete, unscored `UNVERIFIED` evidence, while an audit that actually runs and finds a vulnerability produces `FAILED` evidence. The workflow makes the following jobs hard gates: formatting, cross-platform Clippy, warning-free rustdoc, repository-root hygiene and locked workspace inventory, canonical governance and architecture-boundary checks, profile-aware Rust tests, recovery contracts, simulated hardware safety contracts, the required deploy-script contracts step, binary architecture/size and dependency boundaries, the full GUI pipeline (`npm ci --ignore-scripts`, typecheck, lint, test, build, UI/UX scorecard, audit), and the Rust security audit.

Each binary-size job reads and validates the ELF/PE machine field, then records a normalized architecture bound to the matrix target; the Windows job derives that label directly from the PE machine code, while the Linux jobs accept it only after the ELF machine matches the matrix expectation. Each job uploads the exact checked binary together with a manifest containing its Rust toolchain, variant, target, feature set, Cargo profile, profile output directory, commit, both lockfile hashes, size limit, SHA-256, machine identifier and normalized architecture. The final `Quality Gate Evidence` job uses `if: always()`, downloads all five binary evidence artifacts, recomputes their size and SHA-256, and validates the manifest machine/architecture binding against the expected matrix values. It rejects any missing artifact or mismatch against the pinned toolchain, checked-out commit, lockfiles, expected feature set, profile, output directory or architecture facts. It records every upstream job and validation result in Markdown and JSON, uploads the summary even after failures, and fails unless all jobs and artifact bindings are complete. `releaseEligible` can be true only for `VERIFIED`/100 evidence with a clean checkout, matching commit and lockfiles, and every downloaded binary hash validated. A skipped or cancelled job or incomplete artifact is `UNVERIFIED`, not a pass.

Size evidence deliberately separates the Cargo profile name from its output directory. Windows `pc-agent` is built with `release` into `release/`; Windows `minimal` is built with the size-optimized `embedded-release` profile into `embedded-release/`. The Linux matrix records the same two fields for its `release` and `embedded-release` builds, so a report cannot accidentally attest a binary from a different profile directory.

The AArch64 Microduck runtime additionally includes `bin/claw-gateway` and the private SQLite library under `lib/claw/`. Its manifest binds the complete runtime tar by file name, size and SHA-256; the aggregate and candidate scripts check its required files, relative symlink and embedded host hash. The existing 5 MiB limit still applies to the host alone. A checked host ELF without its matching runtime library is not a runnable deployment package.

The root-hygiene volume guard measures only generated/temporary scopes. It applies each scope budget and then the managed-total budget:

| Scope | Purpose | Per-scope budget |
|---|---|---:|
| `target` | Rust build artifacts | 7,168 MiB (7 GiB) |
| `.tmp` | Test, quality-gate, and other temporary output | 1,024 MiB (1 GiB) |
| `crates/claw-gui/node_modules` | Locked GUI install dependencies | 512 MiB |
| `crates/claw-gui/dist` | GUI build output | 64 MiB |
| `.sisyphus/evidence` | Quality and collaboration evidence; protected from auto-cleanup | 64 MiB |

The managed-total budget is 8,192 MiB (8 GiB). Per-scope budgets may sum above that aggregate cap; the aggregate remains a hard limit. Runtime-protected state (logs, memory, output, audit, checkpoints, backups, recovery and quarantine) is excluded from this cleanup budget. These are static guardrails, not a claim about current occupancy or release eligibility.

The guard's safety checklist is part of the gate contract: the canonical root and its parent path must exist and must not contain a reparse point; every managed path must resolve inside that root; scans skip reparse points and refuse out-of-root, non-directory, or scan-error cases; a missing scope is measured as zero; forbidden temporary root files and unignored extra `target*` directories fail the check; `.sisyphus/evidence` is measured but never auto-deleted. The guard reports budget and reparse risks; it does not perform cleanup.

Hardware contract tests use deterministic software transports and mocks. They prove protocol, watchdog, lease, telemetry, and policy behavior; they do not claim hardware-in-the-loop, electrical, timing, calibration, or field validation. Embedded release remains blocked until a matching artifact hash has separate HIL evidence; software gate evidence cannot substitute for that evidence.

### Deploy script contracts

`scripts/check-deploy-contracts.ps1` is the single shared definition for the deployment scripts in `scripts/deploy/` (`preflight.sh`, `health-probe.sh`, `deploy-bundle.sh`, `test-health-probe.sh`): `bash -n` on all four, `shellcheck --severity=warning` on all four, and the `test-health-probe.sh` regression self-test that keeps the storage-ledger reserved-bytes summing rule and the four WAL stop lines fail-closed (threshold provenance in `docs/deploy/monitor-contract.md` 第 9 节). The local `hardware` stage runs it as an advisory step: a host without bash records an advisory `NotRun` row (same treatment as the unix-only Microduck contracts), and a shellcheck binary absent from both PATH and `.tmp/tools` is registered as an explicit skip inside the step output — never as a pass, never as a fake failure. CI runs the same file as a required step in the `hardware-contracts` job, where bash and shellcheck are always present. The wrapper exits 0 only when the syntax checks pass, the available shellcheck reports nothing at warning severity or above, and the self-test both exits 0 and reports a non-empty pass count in its summary line, so an empty or truncated self-test run cannot read as a pass.

Guarded robot evidence additionally binds the exact device identity, boot session, firmware, calibration and SafetyEnvelope to the tested artifact. Contract tests must cover V2 staged ACK, replay/out-of-order/deadline/session rejection, ACK loss without non-idempotent replay, telemetry freshness/completeness, protective-stop latching, safety-lane admission under ordinary saturation, and restart/shutdown recovery. A successful host write or `Received`/`Accepted` ACK is never sufficient evidence for `Applied` or `SafeState`. Missing HIL measurements, an unmatched fingerprint, a dirty tree, or an unavailable Rust build keeps `ROBOT_DEPLOYMENT_BLOCKED / HIL_UNVERIFIED` even when GUI and static checks pass.

`ROBOT_DEPLOYMENT_BLOCKED / HIL_UNVERIFIED` is this document's name for a policy state, not the name of a gate step. It maps to the report fields `embeddedReleaseEligible` and `hilEvidence`. `scripts/quality-check.ps1` currently assigns those two fields unconditionally — `embeddedReleaseEligible = $false` and `hilEvidence = "NotRun"` — so today they are a constant of the report schema, not the output of any computed HIL gate. No gate step turns them into anything else, and the blocking policy above is what they are meant to express once device-matched HIL evidence exists.

### Robot software simulation gate

`scripts/stress-test.ps1 -RobotSimulation` is the bounded, hardware-independent stress entry. It invokes only the exact `claw-runtime` integration test `robot_brain::robot_simulation_stress`; it must not fall back to the broader robot test suite. The test receives `FSQ_ROBOT_SIMULATION_ITERATIONS` and `FSQ_ROBOT_SIMULATION_CONCURRENCY`, and emits exactly one structured `robot_simulation_metrics` line containing only directly observed command outcomes, normal/safety peaks, physical calls, latency sample count, host-only p50/p95/p99, unexpected errors, permit leaks and safety starvation. Busy/replay are measured by the admission stress tests; GUI/store ring bounds and SQLite token/raw-telemetry absence are measured by their targeted tests, not represented as constant fields in this line.

The script fails closed when the exact test or metric line is unavailable, duplicated, malformed, under-sampled, or reports a capacity/resource violation. It checks that the reported iteration/concurrency values equal the requested values, normal and safety peaks stay within their fixed runtime limits, physical calls do not exceed commands, and all reported error/leak/starvation counters are zero. `simulation_host_latency_*` is a mock/host scheduling measurement only; it cannot establish real stop time, stop distance, jitter, sensor coverage, calibration or HIL readiness. Criterion medians remain separate and are never relabeled as request p95/p99.

Robot simulation commands use a repository-external shared `CARGO_TARGET_DIR`; repeated runs must reuse that directory and must not create per-run build copies. The evidence report stores bounded command output and summary metrics only. Missing HIL evidence, even with a passing simulation gate, keeps `ROBOT_DEPLOYMENT_BLOCKED / HIL_UNVERIFIED` (`embeddedReleaseEligible` / `hilEvidence`; see the note above on how those fields are currently assigned).

## Distribution boundary

质量门禁只证明同一提交的源码、锁文件、构建输入和（在 CI 中）被下载复核的二进制证据。仓库现在包含根目录 MIT `LICENSE`、本地合规材料生成入口 `scripts/generate-release-compliance.ps1` 和手动触发的 `.github/workflows/release-candidate.yml`。生成入口固定 cargo-cyclonedx 0.5.9、cyclonedx-npm 6.0.0、cargo-about 0.9.1，要求本地/CI 预装或缓存工具并离线运行；当前候选尚未执行它，因此不能把未生成的 SBOM/许可证材料写成当前证据。release-candidate 必须绑定同提交 CI `quality_run_id`，在实际运行时校验质量与二进制证据、构建 unsigned Windows x64 NSIS、执行 install/start/terminate/uninstall smoke，并上传未发布 bundle；当前真实 CI、该 workflow、NSIS smoke、WebView2 原生运行时验证、签名、SBOM/许可证 generator 和 HIL 均未执行。即使 local/CI 结果达到 `VERIFIED`，也不能单独宣称已向外部渠道发布；版权主体、渠道、目标平台和签名/供应链留证仍需维护者明确并单独验证。候选打包守卫的 CLI、NSIS、合规材料和总包上限分别为 10/5 MiB、64 MiB、16 MiB 和 128 MiB，预算本身不是产物或发布证明。

## Historical reports

Existing reports under `docs/archive/` or `.sisyphus/evidence` are retained for traceability, but historical scores and prose summaries are not release evidence. Only current-schema local evidence with stable initial/final repository inputs plus matching-commit CI JSON/Markdown evidence, matching lock and downloaded-artifact hashes, and `VERIFIED` status can support a desktop release decision. Embedded release additionally requires matching-artifact HIL evidence.
## Autonomous governance gate

Every high-risk autonomous iteration must produce a durable proposal before it can affect runtime state. The governance gate checks the `governance_changes` ledger, reviewer identity, candidate fingerprint match, protected-core/plugin rules, and audit references. A proposal that is `proposed`, `rejected`, `stale`, or fingerprint-mismatched is not an authorization. The gate also checks that a registered apply command has at least one production caller, so a "registered but never invoked" apply path cannot stay green. ECC review is intentionally separate and cannot activate model, prompt, permission, plugin, source, or workspace-rule changes.

The GUI confirmation flow and Debug governance panel are presentation adapters only; the RuntimeFacade remains the enforcement point. Automated checks must prove that presentation code does not call RuntimeController activation or mutate tool profiles directly.

## Runtime logging, memory and recovery gate

The runtime logging gate verifies that `workspace.logs_dir`, retention days, cleanup interval and bounded queue capacity round-trip through configuration. Diagnostic cleanup may remove only exact `claw-diagnostic-YYYY-MM-DD.jsonl` files; `audit.jsonl`, SQLite databases, checkpoint files, manifests, backups and recovery quarantine files must remain untouched. The writer must flush on runtime shutdown, report dropped records and surface the last I/O error without blocking request execution.

The resource gate verifies SQLite pool bounds and busy-timeout configuration, bounded TaskPool submission/cancellation, and the absence of an unused global task index. Recovery checks must cover checksum-backed backup status, startup quick-check restore, quarantine of the damaged live database and the 30-second status cache; a cached projection must not replace startup recovery validation.

Runtime admission uses the same bounded gate in Facade and Kernel. Active ordinary work is capped by both agent.max_concurrent_runs and ResourceLimits.active_tasks (at most 8); at most 16 callers may wait. A full entry returns retryable `busy` without creating a durable claim, including replay traffic; inside an accepted entry, replay precedes execution-slot waiting. Trusted local read-only diagnostics have one separate non-queued slot and a Kernel-enforced side-effect restriction. Tool dispatch must hold both global and per-tool permits before `Prepared`. `scripts/stress-test.ps1` records the same HEAD, dirty state, lock hash, command exit codes, configured iteration/concurrency, and observed Busy count; `-RobotSimulation` additionally requires the exact structured robot metrics contract above. Criterion latency regressions remain scheduled/manual evidence rather than a release claim.

Durable admission also enforces `runtime.max_outstanding_runs` (default 256) for every non-terminal request. Terminal detail collection follows the configured retention and row limits. The original fixed retry-window receipt survives ACK and detail collection; unexpired receipts are never evicted to admit new work, and the configured receipt capacity rejects admission instead. Unacknowledged Agent completion checkpoints are retained. Token chunks use a bounded volatile accumulator and are never written as SQLite events; a sequence gap requires snapshot resynchronization. `.tmp/quality` keeps the union of the newest 20 runs and the newest 14 days. `.sisyphus/evidence` applies the same union to the artifacts `quality-check.ps1` itself produced — it matches only its own `quality-check-*` and `aborted-*` file names and scans the top level only, so anything else in that directory is never touched — and is checked against a 64 MiB preflight limit. A run that ends on an unexpected exception writes an `aborted-<runId>.json` receipt before its temporary files are removed, so an aborted run stays distinguishable from a run that never started.

The GUI dependency gate runs both the full audit and `npm audit --omit=dev --audit-level=moderate` through `scripts/gui-audit.ps1`. The wrapper parses and validates npm audit v2 JSON (`auditReportVersion`, `vulnerabilities`, and `metadata`) before making any decision; empty, malformed, or command-error output is a failure. The production audit is a hard gate and requires zero `moderate`, `high`, or `critical` findings. The full audit is also hard and may pass only when the parsed GHSA advisory set exactly matches the non-expired, reviewed entries in `scripts/gui-audit-exceptions.json`; additions, changes, or expired exceptions fail closed. CI stores and hashes both raw JSON reports.
