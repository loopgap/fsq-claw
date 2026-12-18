-------------------- MODULE ActionRecovery --------------------
EXTENDS Naturals, TLC

\* One run and one non-idempotent action. phase and requestState are durable.
\* mode, sentThisBoot, and resourceQuarantined describe the current runtime
\* process. A crash clears the local quarantine, which startup restores before
\* the host accepts requests. effects is external-system truth the runtime
\* cannot read. Query results model observations from that system.
Phases == {"Absent", "Prepared", "Committed", "Uncertain"}
Modes == {"Running", "Restarted"}
RequestStates == {"Active", "RecoveryRequired", "Terminal"}
QueryCapabilities == {"Missing", "Compatible"}
QueryResults == {"NotObserved", "Unknown", "Pending", "NotFound", "FinishedOk", "FinishedError", "Error"}
QueryObservations == {"NotAttempted", "Rejected", "Finished"}
CompletionEvidence == {"None", "OriginalReturn", "OriginalQuery"}

VARIABLES phase, requestState, mode, resourceQuarantined, sentThisBoot,
          dispatches, effects, effectObserved, preparedEver,
          startupRecoveryObserved, queryCapability, resourceMatches,
          queryResult, identityMatches, queryObservation, completionEvidence
vars == <<phase, requestState, mode, resourceQuarantined, sentThisBoot,
          dispatches, effects, effectObserved, preparedEver,
          startupRecoveryObserved, queryCapability, resourceMatches,
          queryResult, identityMatches, queryObservation, completionEvidence>>

Init ==
    /\ phase = "Absent"
    /\ requestState = "Active"
    /\ mode = "Running"
    /\ resourceQuarantined = FALSE
    /\ sentThisBoot = FALSE
    /\ dispatches = 0
    /\ effects = 0
    /\ effectObserved = FALSE
    /\ preparedEver = FALSE
    /\ startupRecoveryObserved = FALSE
    /\ queryCapability \in QueryCapabilities
    /\ resourceMatches \in BOOLEAN
    /\ queryResult = "NotObserved"
    /\ identityMatches \in BOOLEAN
    /\ queryObservation = "NotAttempted"
    /\ completionEvidence = "None"

Prepare ==
    /\ mode = "Running"
    /\ requestState = "Active"
    /\ phase = "Absent"
    /\ phase' = "Prepared"
    /\ preparedEver' = TRUE
    /\ UNCHANGED <<requestState, mode, resourceQuarantined, sentThisBoot,
                    dispatches, effects, effectObserved, startupRecoveryObserved,
                    queryCapability, resourceMatches, queryResult, identityMatches,
                    queryObservation, completionEvidence>>

Dispatch ==
    /\ mode = "Running"
    /\ requestState = "Active"
    /\ phase = "Prepared"
    /\ ~sentThisBoot
    /\ dispatches < 2
    /\ sentThisBoot' = TRUE
    /\ dispatches' = dispatches + 1
    /\ UNCHANGED <<phase, requestState, mode, resourceQuarantined, effects,
                    effectObserved, preparedEver, startupRecoveryObserved,
                    queryCapability, resourceMatches, queryResult, identityMatches,
                    queryObservation, completionEvidence>>

ExternalEffect ==
    \* A dispatched remote operation can finish after the host process exits.
    /\ effects < dispatches
    /\ effects' = effects + 1
    /\ UNCHANGED <<phase, requestState, mode, resourceQuarantined, sentThisBoot,
                    dispatches, effectObserved, preparedEver, startupRecoveryObserved,
                    queryCapability, resourceMatches, queryResult, identityMatches,
                    queryObservation, completionEvidence>>

ObserveOriginalReturn ==
    /\ mode = "Running"
    /\ requestState = "Active"
    /\ phase = "Prepared"
    /\ sentThisBoot
    /\ effects = 1
    /\ ~effectObserved
    /\ effectObserved' = TRUE
    /\ completionEvidence' = "OriginalReturn"
    /\ UNCHANGED <<phase, requestState, mode, resourceQuarantined, sentThisBoot,
                    dispatches, effects, preparedEver, startupRecoveryObserved,
                    queryCapability, resourceMatches, queryResult, identityMatches,
                    queryObservation>>

Commit ==
    /\ mode = "Running"
    /\ requestState = "Active"
    /\ phase = "Prepared"
    /\ sentThisBoot
    /\ effects = 1
    /\ effectObserved
    /\ completionEvidence = "OriginalReturn"
    /\ phase' = "Committed"
    /\ requestState' = "Terminal"
    /\ resourceQuarantined' = FALSE
    /\ UNCHANGED <<mode, sentThisBoot, dispatches, effects, effectObserved,
                    preparedEver, startupRecoveryObserved, queryCapability,
                    resourceMatches, queryResult, identityMatches, queryObservation,
                    completionEvidence>>

Crash ==
    /\ mode = "Running"
    /\ mode' = "Restarted"
    /\ sentThisBoot' = FALSE
    /\ resourceQuarantined' = FALSE
    /\ IF phase = "Committed"
        THEN UNCHANGED <<effectObserved, queryResult, queryObservation, completionEvidence>>
        ELSE
            /\ effectObserved' = FALSE
            /\ queryResult' = "NotObserved"
            /\ queryObservation' = "NotAttempted"
            /\ completionEvidence' = "None"
    /\ UNCHANGED <<phase, requestState, dispatches, effects, preparedEver,
                    startupRecoveryObserved, queryCapability, resourceMatches,
                    identityMatches>>

RestoreResourceQuarantine ==
    \* Startup scans the durable pending action and restores the matching
    \* physical-resource quarantine before the host accepts new requests.
    /\ mode = "Restarted"
    /\ phase \in {"Prepared", "Uncertain"}
    /\ resourceQuarantined' = TRUE
    /\ startupRecoveryObserved' = TRUE
    /\ UNCHANGED <<phase, requestState, mode, sentThisBoot, dispatches, effects,
                    effectObserved, preparedEver, queryCapability, resourceMatches,
                    queryResult, identityMatches, queryObservation, completionEvidence>>

MarkRequestRecoveryRequired ==
    \* After quarantine succeeds, startup marks the matching durable request.
    \* The action record remains Prepared until GraphRunner resumes it.
    /\ mode = "Restarted"
    /\ phase \in {"Prepared", "Uncertain"}
    /\ resourceQuarantined
    /\ requestState \in {"Active", "RecoveryRequired"}
    /\ requestState' = "RecoveryRequired"
    /\ mode' = "Running"
    /\ UNCHANGED <<phase, resourceQuarantined, sentThisBoot, dispatches, effects,
                    effectObserved, preparedEver, startupRecoveryObserved,
                    queryCapability, resourceMatches, queryResult, identityMatches,
                    queryObservation, completionEvidence>>

PersistUncertainBeforeQuery ==
    \* GraphRunner resumes the original Prepared action, durably changes it to
    \* Uncertain, and only a later transition may query that original action.
    /\ mode = "Running"
    /\ requestState = "RecoveryRequired"
    /\ resourceQuarantined
    /\ phase = "Prepared"
    /\ phase' = "Uncertain"
    /\ UNCHANGED <<requestState, mode, resourceQuarantined, sentThisBoot,
                    dispatches, effects, effectObserved, preparedEver,
                    startupRecoveryObserved, queryCapability, resourceMatches,
                    queryResult, identityMatches, queryObservation, completionEvidence>>

RecoverStable ==
    /\ mode = "Restarted"
    /\ phase \in {"Absent", "Committed"}
    /\ mode' = "Running"
    /\ resourceQuarantined' = FALSE
    /\ UNCHANGED <<phase, requestState, sentThisBoot, dispatches, effects,
                    effectObserved, preparedEver, startupRecoveryObserved,
                    queryCapability, resourceMatches, queryResult, identityMatches,
                    queryObservation, completionEvidence>>

QueryCanProveCompletion ==
    \* Compatible represents a saved/current query-window match, an
    \* independent query, and local work owned by its future. The booleans
    \* model host-resource and original-action identity checks.
    /\ queryCapability = "Compatible"
    /\ phase = "Uncertain"
    /\ requestState = "RecoveryRequired"
    /\ resourceQuarantined
    /\ resourceMatches
    /\ queryResult = "FinishedOk"
    /\ identityMatches

ObserveQueryResult ==
    /\ mode = "Running"
    /\ requestState = "RecoveryRequired"
    /\ resourceQuarantined
    /\ phase = "Uncertain"
    /\ queryObservation = "NotAttempted"
    /\ IF queryCapability = "Compatible" /\ resourceMatches /\ identityMatches
        THEN
            /\ IF effects = 1
                THEN queryResult' \in {"Unknown", "Pending", "NotFound", "FinishedOk", "FinishedError", "Error"}
                ELSE queryResult' \in {"Unknown", "Pending", "NotFound", "FinishedError", "Error"}
            /\ queryObservation' = "Finished"
        ELSE
            /\ queryResult' = "Unknown"
            /\ queryObservation' = "Rejected"
    /\ UNCHANGED <<phase, requestState, mode, resourceQuarantined, sentThisBoot,
                    dispatches, effects, effectObserved, preparedEver,
                    startupRecoveryObserved, queryCapability, resourceMatches,
                    identityMatches, completionEvidence>>

RejectQuery ==
    /\ mode = "Running"
    /\ requestState = "RecoveryRequired"
    /\ resourceQuarantined
    /\ phase = "Uncertain"
    /\ queryObservation = "Finished"
    /\ queryResult \in {"Unknown", "Pending", "NotFound", "FinishedError", "Error"}
    /\ queryObservation' = "Rejected"
    /\ UNCHANGED <<phase, requestState, mode, resourceQuarantined, sentThisBoot,
                    dispatches, effects, effectObserved, preparedEver,
                    startupRecoveryObserved, queryCapability, resourceMatches,
                    queryResult, identityMatches, completionEvidence>>

ReconcileCompleted ==
    \* Only an original-action query on the original resource, with successful
    \* completion evidence, commits. Reconciliation never dispatches again.
    /\ mode = "Running"
    /\ requestState = "RecoveryRequired"
    /\ resourceQuarantined
    /\ phase = "Uncertain"
    /\ queryObservation = "Finished"
    /\ QueryCanProveCompletion
    /\ phase' = "Committed"
    /\ requestState' = "Terminal"
    /\ resourceQuarantined' = FALSE
    /\ effectObserved' = TRUE
    /\ queryObservation' = "Finished"
    /\ completionEvidence' = "OriginalQuery"
    /\ UNCHANGED <<mode, sentThisBoot, dispatches, effects, preparedEver,
                    startupRecoveryObserved, queryCapability, resourceMatches,
                    queryResult, identityMatches>>

Next ==
    \/ Prepare
    \/ Dispatch
    \/ ExternalEffect
    \/ ObserveOriginalReturn
    \/ Commit
    \/ Crash
    \/ RestoreResourceQuarantine
    \/ MarkRequestRecoveryRequired
    \/ PersistUncertainBeforeQuery
    \/ RecoverStable
    \/ ObserveQueryResult
    \/ RejectQuery
    \/ ReconcileCompleted

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ phase \in Phases
    /\ requestState \in RequestStates
    /\ mode \in Modes
    /\ resourceQuarantined \in BOOLEAN
    /\ sentThisBoot \in BOOLEAN
    /\ dispatches \in 0..2
    /\ effects \in 0..2
    /\ effectObserved \in BOOLEAN
    /\ preparedEver \in BOOLEAN
    /\ startupRecoveryObserved \in BOOLEAN
    /\ queryCapability \in QueryCapabilities
    /\ resourceMatches \in BOOLEAN
    /\ queryResult \in QueryResults
    /\ identityMatches \in BOOLEAN
    /\ queryObservation \in QueryObservations
    /\ completionEvidence \in CompletionEvidence

DispatchWasPrepared == dispatches > 0 => preparedEver
EffectWasPrepared == effects > 0 => preparedEver
EffectsHaveDispatch == effects <= dispatches
PostRestartPendingEffectCanComplete ==
    mode = "Restarted" /\ dispatches > effects => ENABLED ExternalEffect
AtMostOneDispatch == dispatches <= 1
AtMostOneEffect == effects <= 1
ObservedEffectExists == effectObserved => effects = 1
CommittedHasObservedEffect ==
    phase = "Committed" =>
        /\ effects = 1
        /\ effectObserved
        /\ completionEvidence \in {"OriginalReturn", "OriginalQuery"}
QueryCommitHasMatchingProof ==
    completionEvidence = "OriginalQuery" =>
        /\ queryCapability = "Compatible"
        /\ resourceMatches
        /\ queryResult = "FinishedOk"
        /\ identityMatches
        /\ effects = 1
        /\ effectObserved
SuccessfulQueryIsSound == queryResult = "FinishedOk" => effects = 1
RejectedQueryRemainsUncertain ==
    queryObservation = "Rejected" => phase = "Uncertain"
RecoveryRequiredIsQuarantined ==
    mode = "Running" /\ requestState = "RecoveryRequired" => resourceQuarantined
UncertainCannotDispatch == phase = "Uncertain" => ~ENABLED Dispatch

=================================================================
