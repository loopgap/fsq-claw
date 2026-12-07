# Quality gate refactor

## Decision

Use a Python standard-library coordinator for the eventual cross-platform quality gate. Keep GitHub Actions responsible for its OS/feature matrices and artifact validation. Keep Rust `xtask` focused on deployment, probe, and shell-static operations. Retain PowerShell checkers only while a migrated caller still needs them; do not create a Python launcher that merely starts the old PowerShell coordinator.

This choice avoids requiring Cargo to build the coordinator before it can test Cargo, and uses the repository's existing Python workflow/cache tooling. It is an architectural choice, not a performance claim. Compare same-commit, same-image, same-cache measurements before claiming a speedup.

## Target ownership

- Python owns gate selection, stable gate IDs, process lifetime and cancellation, log capture, same-run attribution, evidence publication, repository/lockfile snapshots, final verdict, and the single Docker host wrapper.
- A machine-readable gate catalog is the only source for local stage selection and gate metadata. CI keeps its matrix but names the shared gate IDs and is contract-tested against the catalog.
- JSON evidence remains schema version 2 during migration. `VERIFIED`, `FAILED`, and `UNVERIFIED`, required/advisory distinctions, real test-execution proof, and `NotRun` behavior retain their current meanings.
- `scripts/runtime-contracts.json` owns runtime Cargo target metadata and required test names. PowerShell and Python adapters consume it; neither keeps a parallel copy.
- Rust `xtask` remains a domain tool. It may execute its registered deploy checks, but it does not become a second full quality coordinator or a second authority for the gate verdict.
- Docker stays one `docker run` per requested stage. Cache ownership, marker formats, mounted paths, the 8 GiB combined limit, network isolation, read-only source, and host evidence paths are frozen interfaces; cleanup and migration stay separate operations.

## Migration sequence

1. **Freeze shared runtime contracts.** Move target commands, platform scope, stage/group, and required test names into `scripts/runtime-contracts.json`. Keep the existing parser and execution flow. Check Windows and non-Windows projections and ensure the mainline receipt inventory hashes the manifest.
2. **Build a read-only Python planner.** Read the current gate catalog and compare every stage, ID, command, order, required flag, and platform rule with the PowerShell plan. Bootstrap through the registered offline uv/Python pin; system Python on `PATH` is not a prerequisite. Do not execute gates in this phase.
3. **Move process and evidence handling.** Port one low-cost gate family at a time. For each, compare exit code, logs, test counts, same-run references, input hashes, and schema-2 report fields. Keep the old path available until platform-specific parity passes.
4. **Move Docker and cache launch ownership once.** Have all containerized local entry points call the Python host wrapper. Test bind and native-volume paths, argument filtering, ownership rejection, budget enforcement, daemon failure, and evidence write-back. Do not alter or delete caches during this migration.
5. **Align CI callers, then retire the old coordinator.** CI Actions keeps its matrix/artifact jobs but invokes the same gate IDs. Remove the PowerShell coordinator and redundant wrappers only after every repository caller is migrated and required Windows, Linux, Docker, and evidence-compatibility checks pass.

## Exit criteria

A migration step is accepted only when old and new plans or results match on the same inputs and the required contract tests pass. Full replacement is complete only when repository search finds no old coordinator callers, the full required gate set runs on supported hosts, local and CI gate IDs agree, cache ownership and budget tests pass, historical schema-2 reports remain readable, and a current clean-HEAD registration confirms the result. HIL remains separate from host/container gate evidence.

The runtime-contract manifest and read-only quality catalog/planner are implemented in the current working-tree migration. A frozen parity replay compared the old registrations with the planner across Windows, Linux and macOS stages and option sets; rerun that check after any catalog, planner or adapter edit before accepting the plan layer. `quality-check.ps1` still owns execution, evidence, cache and Docker behavior, and existing PowerShell callers remain; process/evidence migration, Docker consolidation, CI alignment and retirement are pending. Plan parity is not gate execution or full acceptance evidence.

## Image-check migration

`scripts/verification-image.py` owns the image gate using Python's standard library. The existing `tests/quality_verify_image.ps1` entry only selects the registered offline Python version, forwards parameters, and returns its exit code. The quality runner still owns the gate ID, logs and evidence; this checker does not create another report store. `tools/embodied/tests/test_verification_image.py` is discovered by the existing Python gate.

The registered tag remains in `quality-check.ps1` and the immutable ID in `docker/verify.Dockerfile`; the Python checker reads both owners. Official acceptance reads the full image inventory and requires exactly that single tag and ID across `fsq-claw-*` and legacy `fsq-microduck-*` repository names, including namespaced repositories, alongside the existing build-recipe, CI and offline capability checks. An alias to the same ID under any repository name also fails retirement acceptance. Unrelated image IDs are outside this check. Explicit candidate mode permits temporary coexistence for pre-promotion capability tests and never satisfies official retirement acceptance.

Promotion is complete only after capability/deployment validation, canonical tag/pin alignment, consumer inspection, removal of the precise obsolete project references, and a passing default image gate. Do not retain a second rollback image or candidate alias after promotion. Preserve historical receipts and the reproducible Dockerfile; rebuilding an old image has a cost. Unrelated repositories, build cache, volumes and containers are outside this image-retirement operation. The checker is read-only and never prunes or removes images itself.

## Compatibility and migration boundaries

Registration checks behavior rather than function spelling. The frozen seed and historical Git module stay hash-bound and read-only. AST extraction executes only the two runtime metadata functions for both supported platform projections. Compare every definition field and batch command, package, and section membership; preserve definition, argument, group, and batch order. Required test names form a set: reject duplicates and compare sorted names. Bind the current manifest, adapter, and normalized metadata hashes to the new baseline. Do not inherit historical execution results.

PowerShell JSON exchange uses one Python helper with strict UTF-8 on both ends. Nonzero process exits and malformed output remain failures. The semantic regression suite covers command/coverage/platform drift, while one real non-ASCII pipe round trip tests the encoding boundary. Registration and board publication reuse `mainline-workflow.py`; a failed registration directory is retained, and retry uses a new directory.

| Concern | Current owner | Migration acceptance and retirement |
| --- | --- | --- |
| Runtime commands and required tests | `runtime-contracts.json` | Both platform projections and all group batches match the frozen definitions before changing a caller. |
| Stage selection and non-runtime gate definitions | `quality-gates.json` + `quality-plan.py` | Compare the catalog projection against the frozen historical registrations on Windows, Linux and macOS. Keep runtime command/test metadata in `runtime-contracts.json`; do not duplicate it in the gate catalog. |
| Process, logs, test attribution, and schema-2 verdict | `quality-check.ps1` and shared parser | Move a complete gate family with failure fixtures and real execution parity; reuse the existing Python workflow publication transaction. Do not add a second board or result store. |
| Docker and cache launch | Existing host wrappers and `xtask` | Consolidate argv construction once and migrate every caller. Keep domain checks in `xtask`; preserve ownership, isolation, budget and evidence paths. |
| CI matrix and artifact qualification | GitHub Actions | Keep matrix scheduling and native artifact validation; check shared gate IDs against the catalog. |

For each migration, record one frozen input snapshot, its parity check, and one focused integration result through existing evidence paths. Parallel reviewers read separate concerns; only one writer owns each changed file family. Run the full required suite after the integrated candidate is stable, rather than after every metadata edit. Reuse same-run test evidence only under the existing feature/platform and section-proof rules. Cleanup remains an explicit owned-cache operation; migration does not create per-run cache copies or another cleanup service.
