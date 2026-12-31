# Runtime formal models

The default gate checks bounded safety properties for admission, action recovery, request lifecycle, snapshot activation and configuration diagnostics. It also checks shutdown progress under the assumptions below. The [runtime review](../docs/specs/2026-12-17-runtime-architecture-and-formal-verification.md) maps the original models to the Rust implementation.

- `RequestLifecycle` checks that every step after a claim preserves its original payload and run ID. A conflict that replaces the payload with another valid value violates `DurableClaimIsImmutable`.
- `SnapshotActivation` checks the bound generation and config across every step. Rebinding an existing lease to another valid history entry violates `BoundLeasesAreImmutable`. A directory sync error after replacement changes the visible file while preserving the published snapshot and history. A normal restart reads the visible value. The model abstracts each save as one value. Field-level merges, write epochs and power loss require separate tests.
- `ActionRecovery` includes startup quarantine and a durable `RecoveryRequired` stage before a prepared action becomes uncertain. Device execution and SQLite crash durability need independent evidence.
- `AdmissionSafety` checks bounded execution and waiting, cancellation and the independent safety lane.
- `AdmissionDrain` models two ordinary callers and one stop caller in the embedded facade. In `RuntimeFacade::start_in_mode` the admission read guard covers reservation through rejection or handoff. A queued caller may park only while its slot is busy, its budget is live and the facade is running. Slot release, budget cancellation and shutdown each make it runnable again. A cancelled waiter cannot start. The shutdown writer waits for readers, then checks both lanes. `AdmissionBudget::wait_until_idle` must observe a release between inspection and suspension. Queue progress and eventual close assume finite submissions, weakly fair internal steps and backend completion. They rely on no timer. Deadlines, Tokio scheduling, diagnostics, direct kernel callers and physical stop require separate tests.

Run them from the repository root after placing the pinned TLA+ Tools jar at `.tmp/formal-tools/tla2tools-1.7.3.jar`:

```text
python -B scripts/check-formal-models.py
```

The runner checks the jar SHA-256 before invoking TLC and stores each model log and the run report in a new directory under `.tmp/formal-models/`. CI downloads the same TLA+ Tools 1.7.3 artifact and verifies the same SHA-256.

The exact upstream artifact is `https://github.com/tlaplus/tlaplus/releases/download/v1.7.3/tla2tools.jar`. Its pinned SHA-256 is `ae7a33bbe99e5a3783c28d826d20e0028fc87f5a8cc8f9520afab00eabbc0bb1`.

## Advisory tier (B14.3)

Five additional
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

`AuditAppendOnly` assumes an open logger at the modeled effect step. The Rust registry can observe an audit error after a tool has acted. Its tests must check explicit failure and preservation of the tool outcome in that order.

Promoting advisory models to the required gate is B14.4, which depends on
P0 approval (B8). The model-to-real-case and source-anchor mapping for the
advisory tier was stored only on the test machine at `.sisyphus/evidence/b14-formal/model-case-mapping.md` relative to the repository root.
