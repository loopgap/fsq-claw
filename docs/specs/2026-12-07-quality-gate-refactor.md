# Quality gate Python migration

> 状态（2026-12-19）：部分已被取代——门禁脚本已迁移到 Python（`scripts/quality-native-gates.py`、`scripts/quality-check.py`、`scripts/quality-ci.py`）；81 个 required 门按契约族合并为约 12 个判定门由 [2026-12-19 收口规范](2026-12-19-consolidation-cleanup-and-formal-acceptance.md) D2 接管。当前门禁事实以 [QUALITY_GATES.md](../QUALITY_GATES.md) 为准。

Date: 2026-12-07. Scope: engineering orchestration and its callers. Product runtime, policy, persistence/recovery semantics and hardware deployment remain unchanged.

## Ownership and source of truth

| Concern | Owner |
| --- | --- |
| Stages, gate IDs, required/platform and same-run attribution | `scripts/quality-gates.json` |
| Runtime commands and required test names | `scripts/runtime-contracts.json` |
| Read-only projections | `scripts/quality-plan.py` |
| Execution, repository/lock snapshots and schema-2 publication | `scripts/quality-check.py` |
| Process tree/cancellation and bounded UTF-8 logs | `scripts/quality-process.py` |
| Cargo sections, unittest/Vitest and required tests | `scripts/quality-test-evidence.py` |
| Deterministic verdict | `scripts/quality-verdict.py` |
| Native gate implementations | `scripts/quality-native-gates.py` |
| Target owner/reuse/cleanup and budget | `scripts/quality-target.py` |
| One container per stage and existing cache mounts | `scripts/quality-container.py` |
| Image tag/ID | `docker/verify.Dockerfile`; checked by `verification-image.py` |
| Existing bind/native cache format and migration journal | `verification-cache.py`, called by `migrate-verification-cache.py` |
| CI scheduling/OS matrices/artifact transport | GitHub Actions |
| CI test and Windows artifact adapters | `scripts/quality-ci.py` |
| Compliance and local unpublished candidates | `generate-release-compliance.py`, `promote-release-candidate.py` |
| Mainline execution and ledger/view publication | Existing `mainline-*.py` modules |

Python uses the standard library and already installed Rust/Node/domain tools. The retired PowerShell coordinator, module, forwarders and duplicate test entry points are removed. `quality-process.py` rejects their execution. There is no Python launcher wrapping a retired shell coordinator. Linux deployment and SDK native shell checks retain their domain implementation; Rust `xtask` remains the deployment/static-check tool rather than another quality coordinator.

## Preserved contracts

- Required/advisory selection, command order and platform projections are bound to frozen historical metadata. Explicit argv migration maps are verified; no historical code executes and no old Pass is inherited.
- New registrations retain the complete frozen inventory, start at NotRun, and bind current HEAD, locks, sources and environment. Schema-2 consumers remain supported through committed, hash-attributed fixtures.
- The coordinator captures the complete Git/index/source snapshot at the execution boundaries only. Both canonical JSON content hashes and their equality are recorded in the report; mainline registration reuses the same snapshot implementation. Import checks the complete current Linux plan, including row order, before projecting registered rows. Missing source binding or a dirty checkout leaves successful rows Unverified while preserving actual failures.
- A source gate must pass with complete logs and the relevant Cargo parent section/required tests before attribution. Missing proof executes the target; it does not guess Pass.
- Runtime writes input, batch, log and result receipts; failure captures stay separate, cancellation stops further scheduling, and nonzero exits remain failures.
- Report publication uses exclusive temporary/final paths and paired rollback. Path traversal, linked/reparse ancestors and paths outside managed roots are rejected before execution or writes.
- The original schema-1 Cargo owner, explicit handoff/cleanup, mounted target root, 8 GiB combined cache budget and failure preservation remain. Cache migration is an explicit maintenance operation, not an implicit test side effect.
- Docker retains one official image and the existing cache. The host invokes a single Python container entry per stage; no additional probe container is used for each capacity sample.
- The host freezes the inspected image ID, single-image inventory, run token and verifier source hashes in an exclusive receipt mounted read-only at `/run/fsq-claw-image-proof.json`. Docker launches that immutable ID. The image gate verifies this receipt and actually probes capabilities in the current container. Missing proof is NotRun; partial, changed or invalid proof fails. This is local execution provenance, not remote attestation.
- CI retains its matrices, artifact names, raw audit reports, binary identity/size/PE checks and API provenance. Promotion remains local and unpublished. Compliance freezes all actual workspace manifests and tool binaries, then verifies unchanged inputs.

Runtime batching uses the named library tests with exact filters, while integration targets retain their complete test inventory. The frozen historical projection is checked separately from the current execution projection; both retain the same definitions, features and required test names. A receipt must match the registered command, complete execution, test section, input hashes and actual log hash before the mainline collector accepts it. Governance discovers tracked and unignored source paths once through Git rather than traversing GUI dependencies and generated output.

## Validation and qualification

Fast changes run focused unittest contracts first. Once the integrated source is stable, run the shared discovery suite once per applicable host, followed by affected real gates. Evidence stays in `.sisyphus/evidence/quality-executor-20261207/`; receipts bind command, exit code, source and lock hashes. Tests exercise actual parsers/launchers and malformed, missing, tampered, canceled and out-of-budget inputs.

The coordinator requires exactly one terminal result for each planned gate, in plan order, with unchanged identity, category and required status. The verdict separately requires a nonempty required inventory, a required witness for each weighted category, known terminal states, the complete `all` stage and the existing repository/toolchain prerequisites. Empty evidence, missing rows, unknown states and partial execution cannot establish `VERIFIED`.

The existing verdict regression suite exhausts a finite state model against an independent qualification predicate using only the Python standard library. This checks the modeled result states and qualification premises, including adverse combinations; it is not a proof of arbitrary inputs, process behavior, floating-point algorithms or product correctness. Runtime algorithms need their own explicit specification and appropriately scoped proof before any formal correctness claim. The complete framework suite runs through the same test/evidence adapter on Linux and Windows CI; only these jobs fetch the historical Git objects needed for frozen registration compatibility.

Migration tests, plan projections and a container plan-only success do not prove complete Rust workspace/runtime/profile/rustdoc/GUI/audit/CI qualification. A changed Dockerfile does not prove that the installed image was rebuilt. The existing immutable image remains registered until an explicit rebuild and single-image replacement is actually accepted. HIL remains deferred to the later board deployment. Full VERIFIED still requires the same clean HEAD, all required executed passes and applicable native evidence.
