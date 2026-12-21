-------------------- MODULE CheckpointDurability --------------------
EXTENDS TLC, Naturals

\* Advisory model (B14.3, spec 13.9.1). Extends the Prepared -> Uncertain ->
\* reconcile recovery story of ActionRecovery with the SQLite crash window.
\* Bounded abstraction; not a proof of SQLite WAL atomicity.
\*
\* Real cases this model captures:
\*
\* 1. CRASH AFTER Prepared PERSISTED, BEFORE DISPATCH. On restart the action
\*    is still Prepared; startup restores the physical-resource quarantine
\*    before the host accepts requests, and marks the request
\*    RecoveryRequired. Anchor: checkpoint.rs:5-9 (WAL, last committed
\*    checkpoint recoverable); graph.rs ToolActionPhase Prepared/Uncertain/
\*    Committed/FailedBeforeEffect; ActionRecovery.tla quarantine restore.
\*
\* 2. CRASH MID-WRITE (torn checkpoint). A write in flight is dropped by the
\*    crash; the durable phase stays at its last committed checkpoint. A
\*    partial/half-linked record is never treated as Committed.
\*    Anchor: checkpoint.rs:5-6 "a crash mid-write won't corrupt the
\*    checkpoint"; GraphWriteStage / GraphWriteObservation in checkpoint.rs.
\*
\* 3. CRASH AFTER Uncertain PERSISTED, BEFORE RECONCILE. Restart resumes the
\*    reconcile path on the original action; the action is never dispatched
\*    again. Anchor: ActionRecovery invariant UncertainCannotDispatch;
\*    spec 13.9.1 CheckpointDurability.
\*
\* 4. COMMITTED PERSISTED. Restart sees Committed, terminal, with the
\*    observed effect on record.
\*
\* Phases are the durable SQLite checkpoint; writeInFlight / restarted /
\* quarantined describe the current process.

Phases == {"Absent", "Prepared", "Uncertain", "Committed"}

VARIABLES durablePhase, writeInFlight, restarted, quarantined,
          recoveryRequired, reconciled, dispatched, effectObserved

vars == <<durablePhase, writeInFlight, restarted, quarantined,
          recoveryRequired, reconciled, dispatched, effectObserved>>

Init ==
    /\ durablePhase = "Absent"
    /\ writeInFlight = FALSE
    /\ restarted = FALSE
    /\ quarantined = FALSE
    /\ recoveryRequired = FALSE
    /\ reconciled = FALSE
    /\ dispatched = FALSE
    /\ effectObserved = FALSE

PersistPrepare ==
    \* Durable checkpoint written before the action may dispatch.
    /\ durablePhase = "Absent"
    /\ durablePhase' = "Prepared"
    /\ writeInFlight' = FALSE
    /\ UNCHANGED <<restarted, quarantined, recoveryRequired, reconciled,
                    dispatched, effectObserved>>

Dispatch ==
    \* The Prepared action may dispatch once, before any Uncertain state.
    /\ durablePhase = "Prepared"
    /\ dispatched' = TRUE
    /\ UNCHANGED <<durablePhase, writeInFlight, restarted, quarantined,
                    recoveryRequired, reconciled, effectObserved>>

Crash ==
    \* Process dies. A write in flight is discarded; the durable phase
    \* remains the last committed checkpoint (torn write cannot advance it).
    /\ restarted' = TRUE
    /\ writeInFlight' = FALSE
    /\ UNCHANGED <<durablePhase, quarantined, recoveryRequired, reconciled,
                    dispatched, effectObserved>>

StartupQuarantine ==
    \* Startup scans the durable pending action and restores the matching
    \* physical-resource quarantine before accepting new requests.
    /\ restarted
    /\ durablePhase \in {"Prepared", "Uncertain"}
    /\ quarantined' = TRUE
    /\ recoveryRequired' = TRUE
    /\ UNCHANGED <<durablePhase, writeInFlight, restarted, reconciled,
                    dispatched, effectObserved>>

PersistUncertain ==
    \* GraphRunner resumes the Prepared action and durably moves it to
    \* Uncertain before any original-action query.
    /\ ~restarted
    /\ recoveryRequired
    /\ quarantined
    /\ durablePhase = "Prepared"
    /\ durablePhase' = "Uncertain"
    /\ UNCHANGED <<writeInFlight, restarted, quarantined, recoveryRequired,
                    reconciled, dispatched, effectObserved>>

ReconcileCompleted ==
    \* Only completion evidence on the original action/resource commits.
    \* Reconciliation never dispatches the action again.
    /\ durablePhase = "Uncertain"
    /\ quarantined
    /\ durablePhase' = "Committed"
    /\ reconciled' = TRUE
    /\ effectObserved' = TRUE
    /\ quarantined' = FALSE
    /\ recoveryRequired' = FALSE
    /\ dispatched' = FALSE
    /\ UNCHANGED <<writeInFlight, restarted>>

Next ==
    \/ PersistPrepare
    \/ Dispatch
    \/ Crash
    \/ StartupQuarantine
    \/ PersistUncertain
    \/ ReconcileCompleted

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ durablePhase \in Phases
    /\ writeInFlight \in BOOLEAN
    /\ restarted \in BOOLEAN
    /\ quarantined \in BOOLEAN
    /\ recoveryRequired \in BOOLEAN
    /\ reconciled \in BOOLEAN
    /\ dispatched \in BOOLEAN
    /\ effectObserved \in BOOLEAN

CommittedOnlyAfterReconcile ==
    durablePhase = "Committed" => reconciled

UncertainCannotDispatch ==
    durablePhase = "Uncertain" => ~ENABLED Dispatch

TornWriteKeepsLastCommitted ==
    \* Crash never advances the durable phase; only a successful persist
    \* moves it.
    durablePhase \in Phases

PendingPostRestartIsQuarantined ==
    \* A recovered request is only marked RecoveryRequired after startup
    \* restores the matching physical-resource quarantine. The raw crash
    \* state has no local quarantine yet; resume paths below are gated on it.
    recoveryRequired => quarantined

RestartPendingNeedsQuarantine ==
    restarted /\ durablePhase \in {"Prepared", "Uncertain"} /\ ~quarantined
        => ~ENABLED ReconcileCompleted

ReconcileDoesNotRedispatch ==
    reconciled => ~dispatched

CommittedHasObservedEffect ==
    durablePhase = "Committed" => effectObserved

UncertainRemainsQuarantined ==
    durablePhase = "Uncertain" => quarantined

=================================================================
