---- MODULE RequestLifecycle ----
EXTENDS Naturals, FiniteSets

CONSTANTS
    NoPayload, PayloadA, PayloadB,
    NoRunId, Run1,
    NoClient, Alice, Bob

ASSUME
    /\ NoPayload # PayloadA
    /\ NoPayload # PayloadB
    /\ PayloadA # PayloadB
    /\ NoRunId # Run1
    /\ NoClient # Alice
    /\ NoClient # Bob
    /\ Alice # Bob

Payloads == {PayloadA, PayloadB}
Clients == {Alice, Bob}
States == {
    "Unclaimed", "Claimed", "Running", "WaitingConfirmation",
    "Completing", "CompletedPendingAck", "Completed"
}

VARIABLES
    requestState, requestPayload, runId, createdRuns, replayedBy, conflictedBy,
    confirmationRound, resumeOwner, resumeCount, resumedRunIds,
    agentWorkOutstanding, eventWorkOutstanding, confirmationEventPending,
    eventCursor, ledgerCursor, terminalSequence, terminalEventsPersisted,
    acknowledged

vars == <<
    requestState, requestPayload, runId, createdRuns, replayedBy, conflictedBy,
    confirmationRound, resumeOwner, resumeCount, resumedRunIds,
    agentWorkOutstanding, eventWorkOutstanding, confirmationEventPending,
    eventCursor, ledgerCursor, terminalSequence, terminalEventsPersisted,
    acknowledged
>>

Init ==
    /\ requestState = "Unclaimed"
    /\ requestPayload = NoPayload
    /\ runId = NoRunId
    /\ createdRuns = 0
    /\ replayedBy = {}
    /\ conflictedBy = {}
    /\ confirmationRound = 0
    /\ resumeOwner = NoClient
    /\ resumeCount = 0
    /\ resumedRunIds = {}
    /\ agentWorkOutstanding = FALSE
    /\ eventWorkOutstanding = FALSE
    /\ confirmationEventPending = FALSE
    /\ eventCursor = 0
    /\ ledgerCursor = 0
    /\ terminalSequence = 0
    /\ terminalEventsPersisted = FALSE
    /\ acknowledged = FALSE

Submit(client, payload) ==
    IF requestState = "Unclaimed" THEN
        /\ requestState' = "Claimed"
        /\ requestPayload' = payload
        /\ runId' = Run1
        /\ createdRuns' = createdRuns + 1
        /\ UNCHANGED <<replayedBy, conflictedBy, confirmationRound, resumeOwner,
                        resumeCount, resumedRunIds, agentWorkOutstanding,
                        eventWorkOutstanding, confirmationEventPending,
                        eventCursor, ledgerCursor, terminalSequence,
                        terminalEventsPersisted, acknowledged>>
    ELSE IF payload = requestPayload THEN
        /\ replayedBy' = replayedBy \cup {client}
        /\ UNCHANGED <<requestState, requestPayload, runId, createdRuns,
                        conflictedBy, confirmationRound, resumeOwner, resumeCount,
                        resumedRunIds, agentWorkOutstanding, eventWorkOutstanding,
                        confirmationEventPending, eventCursor, ledgerCursor,
                        terminalSequence, terminalEventsPersisted, acknowledged>>
    ELSE
        /\ conflictedBy' = conflictedBy \cup {client}
        /\ UNCHANGED <<requestState, requestPayload, runId, createdRuns,
                        replayedBy, confirmationRound, resumeOwner, resumeCount,
                        resumedRunIds, agentWorkOutstanding, eventWorkOutstanding,
                        confirmationEventPending, eventCursor, ledgerCursor,
                        terminalSequence, terminalEventsPersisted, acknowledged>>

StartRun ==
    /\ requestState = "Claimed"
    /\ requestState' = "Running"
    /\ agentWorkOutstanding' = TRUE
    /\ UNCHANGED <<requestPayload, runId, createdRuns, replayedBy, conflictedBy,
                    confirmationRound, resumeOwner, resumeCount, resumedRunIds,
                    eventWorkOutstanding, confirmationEventPending, eventCursor,
                    ledgerCursor, terminalSequence, terminalEventsPersisted,
                    acknowledged>>

WaitForConfirmation ==
    /\ requestState = "Running"
    /\ confirmationRound = 0
    /\ requestState' = "WaitingConfirmation"
    /\ confirmationRound' = 1
    /\ agentWorkOutstanding' = FALSE
    /\ eventWorkOutstanding' = TRUE
    /\ confirmationEventPending' = TRUE
    /\ UNCHANGED <<requestPayload, runId, createdRuns, replayedBy, conflictedBy,
                    resumeOwner, resumeCount, resumedRunIds, eventCursor,
                    ledgerCursor, terminalSequence, terminalEventsPersisted,
                    acknowledged>>

PersistConfirmationEvent ==
    /\ requestState = "WaitingConfirmation"
    /\ confirmationEventPending
    /\ eventCursor = 0
    /\ eventCursor' = 1
    /\ ledgerCursor' = 1
    /\ confirmationEventPending' = FALSE
    /\ eventWorkOutstanding' = FALSE
    /\ UNCHANGED <<requestState, requestPayload, runId, createdRuns, replayedBy,
                    conflictedBy, confirmationRound, resumeOwner, resumeCount,
                    resumedRunIds, agentWorkOutstanding, terminalSequence,
                    terminalEventsPersisted, acknowledged>>

Resume(client) ==
    /\ requestState = "WaitingConfirmation"
    /\ resumeOwner = NoClient
    /\ confirmationEventPending = FALSE
    /\ eventWorkOutstanding = FALSE
    /\ eventCursor = ledgerCursor
    /\ requestState' = "Running"
    /\ resumeOwner' = client
    /\ resumeCount' = resumeCount + 1
    /\ resumedRunIds' = resumedRunIds \cup {runId}
    /\ agentWorkOutstanding' = TRUE
    /\ UNCHANGED <<requestPayload, runId, createdRuns, replayedBy, conflictedBy,
                    confirmationRound, eventWorkOutstanding,
                    confirmationEventPending, eventCursor, ledgerCursor,
                    terminalSequence, terminalEventsPersisted, acknowledged>>

FinishRun ==
    /\ requestState = "Running"
    /\ requestState' = "Completing"
    /\ terminalSequence' = eventCursor + 2
    /\ terminalEventsPersisted' = FALSE
    /\ eventWorkOutstanding' = TRUE
    /\ UNCHANGED <<requestPayload, runId, createdRuns, replayedBy, conflictedBy,
                    confirmationRound, resumeOwner, resumeCount, resumedRunIds,
                    agentWorkOutstanding, confirmationEventPending, eventCursor,
                    ledgerCursor, acknowledged>>

PersistCompletedEvent ==
    /\ requestState = "Completing"
    /\ eventCursor + 1 < terminalSequence
    /\ eventCursor' = eventCursor + 1
    /\ ledgerCursor' = ledgerCursor + 1
    /\ requestState' = "CompletedPendingAck"
    /\ UNCHANGED <<requestPayload, runId, createdRuns, replayedBy, conflictedBy,
                    confirmationRound, resumeOwner, resumeCount, resumedRunIds,
                    agentWorkOutstanding, eventWorkOutstanding,
                    confirmationEventPending, terminalSequence,
                    terminalEventsPersisted, acknowledged>>

PersistAckRequiredEvent ==
    /\ requestState = "CompletedPendingAck"
    /\ eventCursor + 1 = terminalSequence
    /\ eventCursor' = terminalSequence
    /\ ledgerCursor' = terminalSequence
    /\ terminalEventsPersisted' = TRUE
    /\ eventWorkOutstanding' = FALSE
    /\ UNCHANGED <<requestState, requestPayload, runId, createdRuns, replayedBy,
                    conflictedBy, confirmationRound, resumeOwner, resumeCount,
                    resumedRunIds, agentWorkOutstanding,
                    confirmationEventPending, terminalSequence, acknowledged>>

AgentWorkerDone ==
    /\ requestState \in {"Completing", "CompletedPendingAck"}
    /\ agentWorkOutstanding
    /\ agentWorkOutstanding' = FALSE
    /\ UNCHANGED <<requestState, requestPayload, runId, createdRuns, replayedBy,
                    conflictedBy, confirmationRound, resumeOwner, resumeCount,
                    resumedRunIds, eventWorkOutstanding,
                    confirmationEventPending, eventCursor, ledgerCursor,
                    terminalSequence, terminalEventsPersisted, acknowledged>>

Acknowledge ==
    /\ requestState = "CompletedPendingAck"
    /\ agentWorkOutstanding = FALSE
    /\ eventWorkOutstanding = FALSE
    /\ terminalEventsPersisted
    /\ eventCursor >= terminalSequence
    /\ ledgerCursor >= terminalSequence
    /\ acknowledged = FALSE
    /\ requestState' = "Completed"
    /\ acknowledged' = TRUE
    /\ UNCHANGED <<requestPayload, runId, createdRuns, replayedBy, conflictedBy,
                    confirmationRound, resumeOwner, resumeCount, resumedRunIds,
                    agentWorkOutstanding, eventWorkOutstanding,
                    confirmationEventPending, eventCursor, ledgerCursor,
                    terminalSequence, terminalEventsPersisted>>

Next ==
    \/ \E client \in Clients, payload \in Payloads: Submit(client, payload)
    \/ StartRun
    \/ WaitForConfirmation
    \/ PersistConfirmationEvent
    \/ \E client \in Clients: Resume(client)
    \/ FinishRun
    \/ PersistCompletedEvent
    \/ PersistAckRequiredEvent
    \/ AgentWorkerDone
    \/ Acknowledge

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ requestState \in States
    /\ requestPayload \in {NoPayload} \cup Payloads
    /\ runId \in {NoRunId, Run1}
    /\ createdRuns \in 0..1
    /\ replayedBy \subseteq Clients
    /\ conflictedBy \subseteq Clients
    /\ confirmationRound \in 0..1
    /\ resumeOwner \in {NoClient} \cup Clients
    /\ resumeCount \in 0..1
    /\ resumedRunIds \subseteq {Run1}
    /\ agentWorkOutstanding \in BOOLEAN
    /\ eventWorkOutstanding \in BOOLEAN
    /\ confirmationEventPending \in BOOLEAN
    /\ eventCursor \in 0..3
    /\ ledgerCursor \in 0..3
    /\ terminalSequence \in 0..3
    /\ terminalEventsPersisted \in BOOLEAN
    /\ acknowledged \in BOOLEAN

SingleDurableRun == createdRuns <= 1

ClaimBeforeRun ==
    requestState \in {
        "Running", "WaitingConfirmation", "Completing",
        "CompletedPendingAck", "Completed"
    } => createdRuns = 1 /\ requestPayload \in Payloads /\ runId = Run1

ReplayAndConflictKeepClaim ==
    (replayedBy # {} \/ conflictedBy # {})
        => createdRuns = 1 /\ runId = Run1 /\ requestPayload \in Payloads

\* A different well-typed payload must not replace the original claim.
DurableClaimIsImmutable ==
    [][requestState # "Unclaimed" => UNCHANGED <<requestPayload, runId>>]_vars

SingleConfirmationResume ==
    resumeCount <= 1
        /\ (resumeCount = 1 => resumeOwner \in Clients)
        /\ resumedRunIds \subseteq {Run1}

ConfirmationMustBeDurableBeforeResume ==
    confirmationRound = 1 /\ requestState = "Running"
        => eventCursor = 1 /\ ledgerCursor = 1
            /\ confirmationEventPending = FALSE /\ eventWorkOutstanding = FALSE

EventAndLedgerCursorsAgree == eventCursor = ledgerCursor

TerminalEventsCoverSequence ==
    terminalEventsPersisted
        => requestState \in {"CompletedPendingAck", "Completed"}
            /\ terminalSequence > 0
            /\ eventCursor >= terminalSequence
            /\ ledgerCursor >= terminalSequence

AckAfterBothWorkersAndTerminalSequence ==
    acknowledged
        => requestState = "Completed"
            /\ agentWorkOutstanding = FALSE
            /\ eventWorkOutstanding = FALSE
            /\ terminalEventsPersisted
            /\ eventCursor >= terminalSequence
            /\ ledgerCursor >= terminalSequence

====
