# Runtime formal models

The models in this directory specify bounded safety properties for admission and safety lanes, action recovery, request lifecycle, snapshot activation, and configuration diagnostics. ActionRecovery includes the startup quarantine and durable RecoveryRequired stage before a Prepared action becomes Uncertain. SnapshotActivation also models the restart-required deferral (`Defer`/`Restart`) added on 2026-12-19. Their transitions are an abstraction, not proof of Rust refinement or SQLite crash atomicity. Design context, implementation mapping, and proof limits are documented in [the runtime architecture review](../docs/specs/2026-12-17-runtime-architecture-and-formal-verification.md).

Run them from the repository root after placing the pinned TLA+ Tools jar at `.tmp/formal-tools/tla2tools-1.7.3.jar`:

```text
python -B scripts/check-formal-models.py
```

The runner checks the jar SHA-256 before invoking TLC and stores each model log and the run report in a new directory under `.tmp/formal-models/`. CI downloads the same TLA+ Tools 1.7.3 artifact and verifies the same SHA-256.

The exact upstream artifact is `https://github.com/tlaplus/tlaplus/releases/download/v1.7.3/tla2tools.jar`. Its pinned SHA-256 is `ae7a33bbe99e5a3783c28d826d20e0028fc87f5a8cc8f9520afab00eabbc0bb1`.

## Advisory tier (B14.3)

The five required models above are the default gate. Five additional
advisory models — `PolicyFailClosed`, `AuditAppendOnly`,
`CheckpointDurability`, `GovernanceFingerprint`, `ContextCompaction` —
cover the policy fail-closed entry, audit hash-chain append-only,
checkpoint SQLite crash window, governance fingerprint approval, and
context-compaction budget/pinned/atomic-group rules. They are listed in
`ADVISORY_MODELS` in `scripts/check-formal-models.py` and are **not**
required; run them explicitly with:

```text
python -B scripts/check-formal-models.py --include-advisory
```

Promoting advisory models to the required gate is B14.4, which depends on
P0 approval (B8). The model-to-real-case and source-anchor mapping for the
advisory tier is in [`../.sisyphus/evidence/b14-formal/model-case-mapping.md`](../.sisyphus/evidence/b14-formal/model-case-mapping.md).
