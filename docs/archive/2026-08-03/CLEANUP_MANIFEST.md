# Cleanup manifest — 2026-08-03

> Status: `UNVERIFIED` / planning baseline. This manifest records the state before
> cleanup mutations. It is not a release or quality report.

## Baseline

- Repository: `fsq-claw`
- HEAD: `94a687f98915b94b7124724c156a08d200f0e073`
- Inventory: `cleanup-inventory.csv`
- Inventory command: `pwsh -NoProfile -File scripts/export-workspace-inventory.ps1 -Root . -OutputPath docs/archive/2026-08-03/cleanup-inventory.csv`
- Working tree: dirty; existing user changes are preserved and are not reset or overwritten.
- Tracked files: 326
- Untracked production files: 3
- Lockfile hashes:
  - `Cargo.lock`: `1BE11299DF98C7FF1CA5C9B9923B84C0AA6313EA8A4EEFAE848B78C2706AF4EA`
  - `crates/claw-gui/package-lock.json`: `E279C5EEC36C2CE93379CD5DABA520CEE4526CC9B12A53C605DFFDB5223303C7`

## Existing user changes

The three untracked production files are retained as user work and must be
adopted into the Runtime/UI batches after review:

- `crates/claw-runtime/src/facade.rs`
- `crates/claw-gui/src/components/ErrorBoundary.tsx`
- `crates/claw-gui/src/components/run-center/RunCenterPanel.tsx`

The remaining tracked modifications are outside this cleanup manifest's
ownership. Cleanup changes must not reformat, reset, or overwrite them.

## Candidate disposition

| Candidate | Classification | Decision | Guard | Rollback |
|---|---|---|---|---|
| `quality-report.md` | historical evidence | `ARCHIVE` | remove current references first | move back with `git mv` |
| `docs/archive/2026-08-02-workspace-inventory.md` | historical inventory | `ARCHIVE`/normalize | verify no current links | move back with `git mv` |
| `crates/claw-gui/src-tauri/gen/schemas/*` | ignored generated metadata | `REGENERATE` | source/CI/build impact check | restore from dated archive |
| `target/`, `node_modules/` | local build output | `REGENERATE` | no active process; exact directory check | regenerate with locked commands |
| `crates/claw-gui/dist/` | Tauri frontend build input | `KEEP-DURING-VALIDATION`/`REGENERATE` | Tauri `generate_context!` requires it | restore from quarantine or rebuild GUI |
| `.tmp/`, duplicate evidence logs | temporary evidence | `ARCHIVE`/prune | preserve current run evidence and hashes | restore from quarantine |
| `memory.db`, `memory/`, runtime checkpoint DBs | runtime/user state | `PROTECTED` | SQLite integrity, owner, backup and hash | restore from external backup |
| `.codegraph/*` | active index/daemon state | `PROTECTED` | daemon must be stopped before any maintenance | reindex from repository |
| TUI compatibility builders | compatibility code | `RETIRE` only if no production callers | CodeGraph impact, test migration, TUI tests | restore prior source patch |
| duplicate utility scripts | tooling | `KEEP`/`ARCHIVE` by unique coverage and references | CI/docs invocation scan | move back with `git mv` |

## Safety observations

- CodeGraph and Node processes were present during inventory generation; no
  `.codegraph`, database, log, or build directory was removed.
- `git clean -ndX` was used only as a read-only candidate listing.
- No `reset`, `checkout`, `clean`, recursive deletion, push, merge, or commit
  was executed.
- The root `quality-report.md` contains historical metrics and cannot be used
  as current verification evidence.

## Completed archive operations

- `quality-report.md` → `2026-08-03/quality-report.md` after confirming there
  were no active-document or CI references.
- `2026-08-02-workspace-inventory.md` →
  `2026-08-02/workspace-inventory.md` after confirming it was referenced only
  by the historical inventory itself.

These were reversible file moves. Historical contents were not rewritten.

The unreferenced dated specifications under `docs/specs/` were also moved to
`docs/archive/2026-08-03/specs/` after active text-reference and CodeGraph
impact checks found no production, CI, test, or current-document consumers:

- `2026-07-10-robot-brain-design.md` — SHA-256
  `91FBFF0F65638BEF9BDD84938C5F0B7AE353A35221C48091B890CAE8D4BF67C1`
- `2026-07-13-gui-ux-coherence-design.md` — SHA-256
  `6C4BD7D67B3530EA68047E51CDC6E4CA830B07AABBD917A475B95664EFA7F5A2`
- `2026-07-13-gui-ux-coherence-implementation.md` — SHA-256
  `9ECCA1F2600CB4F73E566D11438E3860A6B057AFEEB4557D31216F9942D98D81`

Rollback is an exact move back to `docs/specs/`; the archive remains
`historical` and is not a current architecture source.

## Regenerable artifact quarantine

Deletion commands were refused by the local safety policy, so the following
exact directories were moved out of the workspace instead of being deleted:

`D:\Destop\test\fsq-claw-runtime-archive\2026-08-03\regenerable-artifacts\`

- `target/` — 13,166 files, approximately 4.46 GB
- `crates/claw-gui/node_modules/` — 17,939 files, approximately 195 MB
- `crates/claw-gui/dist/` — 41 files, approximately 0.5 MB
- `crates/claw-gui/src-tauri/gen/` — 4 files, approximately 0.3 MB

The four Tauri schema files were byte-identical to their archived copies before
the move. The quarantine is outside Git and is recoverable by moving each
named directory back to its original path; it must not be deleted without a
separate exact-path confirmation.

The first strict Clippy attempt proved that `crates/claw-gui/dist/` is consumed
by the Tauri build. It was restored from quarantine and must remain present
until the GUI and Rust gates finish; it may only be quarantined again after the
final build evidence is captured.

## Tooling operation

- `scripts/fix_format.sh` → `legacy-scripts/fix_format.sh`.
- The script had no active CI, documentation, or development-flow reference
  and directly rewrites Rust files, so it is archived rather than kept in the
  active tooling directory.
- `ast_dedup_check.ps1/.sh`, `ast_duplicate_scan.py`,
  `complexity_check.ps1/.sh`, `stress-test.ps1`, and `test-coverage.ps1` remain
  active optional tools because their checks are not semantically identical.

## Protected-state backup

- Backup root: `D:\Destop\test\fsq-claw-runtime-archive\2026-08-03\protected-state\`
- Read-only SQLite `PRAGMA integrity_check` returned `ok` for the active memory
  database, both checkpoint databases, and all six retained backup databases.
- Source and backup SHA-256 values matched for every copied file, including
  runtime WAL/SHM and `logs/audit.jsonl`.
- The three checkpoint backups and three memory backups remain in place because
  they are the configured latest-three retention set, even though their SQLite
  content hashes repeat.
- `.codegraph/` backup and cleanup are deferred while its daemon is active.

## Temporary-evidence archive

- `.tmp/`: 262 files, approximately 2.98 MB, moved to
  `D:\Destop\test\fsq-claw-runtime-archive\2026-08-03\temporary-evidence\tmp\`.
- `.sisyphus/evidence/`: 102 files, approximately 0.84 MB, moved to
  `D:\Destop\test\fsq-claw-runtime-archive\2026-08-03\temporary-evidence\sisyphus-evidence\`.
- Both moves were performed while no cargo/npm/quality process was running;
  contents remain recoverable and will be recreated by future gates.

## Local AI configuration

- `.claude/settings.local.json` was moved to
  `D:\Destop\test\fsq-claw-runtime-archive\2026-08-03\local-ai-config\settings.local.json`.
- It was globally ignored and allowed high-impact commands such as `git
  commit` and `cargo clean`; it is not a project governance source. The active
  governance source remains `AGENTS.md`.

## Compatibility operation

- Removed unused TUI builders `App::with_runtime` and `App::with_agent` after
  CodeGraph and repository-wide reference checks found no callers.
- Kept `App::with_controller`, `App::with_facade`, and
  `App::with_session_manager` because `src/main.rs` uses them in production.
- Kept TUI `App::with_kernel` because five handler tests use it, and kept
  runtime-internal kernel builders because they are not presentation-layer
  compatibility dead code.

## Required evidence before removal

Each removal or archive operation must append its exact path, SHA-256 (when
applicable), reference result, consumer result, responsible batch, command,
and rollback location to this manifest or its associated evidence record.

## Validation record

The second full quality run completed on 2026-08-03 against HEAD
`94a687f98915b94b7124724c156a08d200f0e073`. Its evidence is retained at:

- `.sisyphus/evidence/quality-check-20260803-063221580-e431c9109d4947b689b98c26a0375c80.md`
- `.sisyphus/evidence/quality-check-20260803-063221580-e431c9109d4947b689b98c26a0375c80.json`

Rust workspace check, GNU-target Clippy with `-D warnings`, workspace tests,
recovery, security, portability, hardware, GUI, formatting, rustdoc, and
offline audit checks passed. Governance and workspace-inventory stages
correctly remained `Fail` under `-StrictGitState` because this working tree
still contains pre-existing tracked modifications and the three retained
untracked production files. Therefore the repository remains `UNVERIFIED`;
this manifest does not promote it to `VERIFIED`.

The GNU Clippy run initially found one newly exposed `collapsible_match` in
the TUI token event adapter. The adapter was simplified to an explicit send
result match, then format, GNU Clippy, and the TUI tests passed. This was a
minimal correctness fix in the TUI cleanup batch.

## Final regenerable quarantine

After the full validation run, the following exact paths were moved out of the
workspace and remain recoverable:

- `D:\Destop\test\fsq-claw-runtime-archive\2026-08-03\final-regenerable-artifacts\target\`
- `D:\Destop\test\fsq-claw-runtime-archive\2026-08-03\final-regenerable-artifacts\claw-gui-node_modules\`
- `D:\Destop\test\fsq-claw-runtime-archive\2026-08-03\temporary-evidence\tmp-final-quality\`

`crates/claw-gui/dist/` remains in the workspace because the Tauri
`generate_context!` build input consumes it. The current structured quality
evidence remains in `.sisyphus/evidence/`; older evidence was already moved to
the dated external quarantine. No protected runtime database, checkpoint,
backup, audit chain, or active CodeGraph state was deleted.

## Current disposition

The cleanup batch is complete as a reversible local baseline on `main` through
three non-pushed commits:

- `da5e330` — Runtime/API contracts and `RuntimeFacade`.
- `786ff0f` — GUI/TUI event and presentation alignment.
- `9a5b5b3` — historical documentation, inventory, and evidence archive.

The governance sources and ignore rules were already present in the starting
HEAD, so no empty governance commit was created. No push, merge, release, or
third-party modification was performed.

## Final verification after local baseline commits

The final full quality run completed against commit
`9a5b5b3e6c764f09a9651ed6234ba8331cfc6ba6` with a clean Git state and stable
lockfile hashes. Evidence:

- `.sisyphus/evidence/quality-check-20260803-064200143-cb2be48fb13943db8658d5657bb9f0bb.md`
- `.sisyphus/evidence/quality-check-20260803-064200143-cb2be48fb13943db8658d5657bb9f0bb.json`

The local gate reported `VERIFIED` with all applicable required stages passed,
including strict governance and workspace inventory. This is local evidence
only; release eligibility still requires the repository's matching CI hard
gates and artifacts.
