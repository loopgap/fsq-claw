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
2. **Build a read-only Python planner.** Read the current gate catalog and compare every stage, ID, command, order, required flag, and platform rule with the PowerShell plan. Do not execute gates in this phase.
3. **Move process and evidence handling.** Port one low-cost gate family at a time. For each, compare exit code, logs, test counts, same-run references, input hashes, and schema-2 report fields. Keep the old path available until platform-specific parity passes.
4. **Move Docker and cache launch ownership once.** Have all containerized local entry points call the Python host wrapper. Test bind and native-volume paths, argument filtering, ownership rejection, budget enforcement, daemon failure, and evidence write-back. Do not alter or delete caches during this migration.
5. **Align CI callers, then retire the old coordinator.** CI Actions keeps its matrix/artifact jobs but invokes the same gate IDs. Remove the PowerShell coordinator and redundant wrappers only after every repository caller is migrated and required Windows, Linux, Docker, and evidence-compatibility checks pass.

## Exit criteria

A migration step is accepted only when old and new plans or results match on the same inputs and the required contract tests pass. Full replacement is complete only when repository search finds no old coordinator callers, the full required gate set runs on supported hosts, local and CI gate IDs agree, cache ownership and budget tests pass, historical schema-2 reports remain readable, and a current clean-HEAD registration confirms the result. HIL remains separate from host/container gate evidence.

The first step is implemented with this refactor: the PowerShell runtime-contract adapter now reads the shared JSON list; the broader coordinator, Docker wrapper, and CI migration remain pending.
