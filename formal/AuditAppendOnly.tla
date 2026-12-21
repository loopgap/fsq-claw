-------------------- MODULE AuditAppendOnly --------------------
EXTENDS TLC, Naturals

\* Advisory model (B14.3, spec 13.9.1). Bounded abstraction, not a SQLite
\* or filesystem refinement proof.
\*
\* Real cases this model captures:
\*
\* 1. HASH-CHAIN APPEND-ONLY. Every audit record carries prev_hash chained
\*    to the current head and its own entry_hash (audit.rs:59,325-339).
\*    The chain only grows; no record is deleted or rewritten.
\*    Anchor: crates/claw-tools/src/audit.rs ChainedAuditEntry { prev_hash,
\*    entry_hash }; calculate_entry_hash(entry, &prev_hash).
\*
\* 2. WRITE FAILURE IS EXPLICIT, NOT SILENTLY DEGRADED. A reserve/rotation/
\*    manifest write failure puts the logger into a durable `failed` state
\*    and returns an Err; later appends keep returning Err instead of
\*    dropping records quietly (audit.rs:319-323,347-349,362-374).
\*    Anchor: AGENTS.md invariant "审计写入失败必须显式失败或进入不确定
\*    副作用状态，不能静默降级".
\*
\* 3. SIDE EFFECT ALREADY HAPPENED, AUDIT WRITE FAILED. Once an external
\*    effect exists and the audit record cannot be written, the runtime
\*    must surface an explicit failure / Uncertain side-effect state; it
\*    must not report silent success. This model marks auditMarked in that
\*    case.
\*    Anchor: graph.rs ToolActionPhase Uncertain; audit.rs failed state.
\*
\* 4. FAILURE WINDOW: crash between record bytes and manifest commit; the
\*    chain is left at its last verified head (verify_existing_chain on
\*    open, audit.rs:215), never a half-linked entry.

States == {"Open", "Failed"}
WriteResults == {"None", "Ok", "Failed"}

VARIABLES head, chainLen, failedLen, appendState, lastWrite, sideEffectDone,
          auditMarked

vars == <<head, chainLen, failedLen, appendState, lastWrite, sideEffectDone,
          auditMarked>>

Init ==
    /\ head = 0
    /\ chainLen = 0
    /\ failedLen = 0
    /\ appendState = "Open"
    /\ lastWrite = "None"
    /\ sideEffectDone = FALSE
    /\ auditMarked = FALSE

Append ==
    \* Append one chained record: prev_hash = current head, entry_hash =
    \* next sequential id. Chain length and head advance together.
    /\ appendState = "Open"
    /\ chainLen < 8
    /\ head' = chainLen + 1
    /\ chainLen' = chainLen + 1
    /\ failedLen' = failedLen
    /\ lastWrite' = "Ok"
    /\ UNCHANGED <<appendState, sideEffectDone, auditMarked>>

AppendFail ==
    \* Reserve / segment rotation / manifest write failed. The logger
    \* enters a failed state; the chain keeps its last verified head. If an
    \* external effect already exists, the failure is explicitly marked in
    \* the same transition (explicit failure / Uncertain side-effect state),
    \* not left for a silent success path.
    /\ appendState = "Open"
    /\ appendState' = "Failed"
    /\ failedLen' = chainLen
    /\ lastWrite' = "Failed"
    /\ auditMarked' = sideEffectDone
    /\ UNCHANGED <<head, chainLen, sideEffectDone>>

AppendAfterFailure ==
    \* Later append while failed: rejected, no record dropped silently.
    \* Chain head and length stay at the last verified position.
    /\ appendState = "Failed"
    /\ lastWrite' = "Failed"
    /\ UNCHANGED <<head, chainLen, failedLen, appendState, sideEffectDone,
                    auditMarked>>

SideEffect ==
    \* External operation already produced its effect while the logger is
    \* open. Once the logger has failed, no new side effect is accepted.
    /\ appendState = "Open"
    /\ sideEffectDone' = TRUE
    /\ UNCHANGED <<head, chainLen, failedLen, appendState, lastWrite,
                    auditMarked>>

Next ==
    \/ Append
    \/ AppendFail
    \/ AppendAfterFailure
    \/ SideEffect

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ head \in Nat
    /\ chainLen \in Nat
    /\ failedLen \in Nat
    /\ appendState \in States
    /\ lastWrite \in WriteResults
    /\ sideEffectDone \in BOOLEAN
    /\ auditMarked \in BOOLEAN

FailedStateHoldsChain ==
    appendState = "Failed" => /\ chainLen = failedLen /\ head = failedLen

NoSilentDrop == lastWrite = "Failed" => appendState = "Failed"

ChainGrowsOnly == chainLen >= failedLen

FailureMarkedWhenSideEffect ==
    sideEffectDone /\ appendState = "Failed" => auditMarked

OpenStateHasOkOrNone ==
    appendState = "Open" => lastWrite \in {"None", "Ok"}

CommittedHeadIsSequential == chainLen > 0 => head = chainLen

=================================================================
