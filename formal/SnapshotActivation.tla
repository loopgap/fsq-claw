-------------------- MODULE SnapshotActivation --------------------
\* Finite abstraction of RuntimeController::prepare/activate plus the
\* restart-required deferral: a deferred patch advances only deferredConfig
\* (the durable overlay applied by the next restart) and never publishes.
\* Restart promotes deferredConfig to the next generation. The controller
\* write epoch is not modeled here; Rust tests cover that boundary. The
\* post-rename parent-directory sync is modeled as DirectorySyncFailure:
\* the activation rename has already succeeded, so active/disk/history
\* advance to the new snapshot; when the parent-directory sync fails the
\* operation returns Err and the candidate is recorded durability-failed.
\* The config does not roll back the activated rename; residual visibility
\* and durability recovery belongs to the upper layer (matching runtime
\* publish_file semantics), and no resident uncertain state machine is kept.
EXTENDS Naturals, TLC

CONSTANTS Candidates, LeaseIds, Configs, NoGeneration, NoConfig

ASSUME Candidates # {}
ASSUME LeaseIds # {}
ASSUME Configs # {}
ASSUME NoConfig \notin Configs

Generations == {"generation-0", "generation-1", "generation-2"}
ASSUME NoGeneration \notin Generations
GenerationValues == Generations \cup {NoGeneration}
ConfigValues == Configs \cup {NoConfig}
CandidateStates == {"empty", "prepared", "failed", "stale", "activated", "deferred"}

NextGeneration(generation) ==
    CASE generation = "generation-0" -> "generation-1"
      [] generation = "generation-1" -> "generation-2"
      [] OTHER -> NoGeneration

VARIABLES activeGeneration, activeConfig, diskGeneration, diskConfig, deferredConfig,
          history, candidateBase, candidateConfig, candidateState,
          candidateGeneration, failedAtGeneration, failedAtConfig,
          leaseGeneration, leaseConfig, lastEvent,
          failureActiveGeneration, failureActiveConfig,
          failureDiskGeneration, failureDiskConfig, failureHistory

vars == <<activeGeneration, activeConfig, diskGeneration, diskConfig, deferredConfig,
         history, candidateBase, candidateConfig, candidateState,
         candidateGeneration, failedAtGeneration, failedAtConfig,
         leaseGeneration, leaseConfig, lastEvent,
         failureActiveGeneration, failureActiveConfig,
         failureDiskGeneration, failureDiskConfig, failureHistory>>

Init ==
    /\ activeGeneration = "generation-0"
    /\ activeConfig = "base"
    /\ diskGeneration = "generation-0"
    /\ diskConfig = "base"
    /\ deferredConfig = NoConfig
    /\ history = [g \in Generations |-> IF g = "generation-0" THEN "base" ELSE NoConfig]
    /\ candidateBase = [c \in Candidates |-> NoGeneration]
    /\ candidateConfig = [c \in Candidates |-> NoConfig]
    /\ candidateState = [c \in Candidates |-> "empty"]
    /\ candidateGeneration = [c \in Candidates |-> NoGeneration]
    /\ failedAtGeneration = [c \in Candidates |-> NoGeneration]
    /\ failedAtConfig = [c \in Candidates |-> NoConfig]
    /\ leaseGeneration = [l \in LeaseIds |-> NoGeneration]
    /\ leaseConfig = [l \in LeaseIds |-> NoConfig]
    /\ lastEvent = "initial"
    /\ failureActiveGeneration = NoGeneration
    /\ failureActiveConfig = NoConfig
    /\ failureDiskGeneration = NoGeneration
    /\ failureDiskConfig = NoConfig
    /\ failureHistory = [g \in Generations |-> NoConfig]

Prepare(c, targetConfig) ==
    /\ candidateState[c] = "empty"
    /\ targetConfig \in Configs
    /\ candidateBase' = [candidateBase EXCEPT ![c] = activeGeneration]
    /\ candidateConfig' = [candidateConfig EXCEPT ![c] = targetConfig]
    /\ candidateState' = [candidateState EXCEPT ![c] = "prepared"]
    /\ lastEvent' = "prepare"
    /\ UNCHANGED <<activeGeneration, activeConfig, diskGeneration, diskConfig, deferredConfig,
                    history, candidateGeneration, failedAtGeneration, failedAtConfig,
                    leaseGeneration, leaseConfig, failureActiveGeneration, failureActiveConfig,
                    failureDiskGeneration, failureDiskConfig, failureHistory>>

PrepareFailure(c) ==
    /\ candidateState[c] = "empty"
    /\ candidateState' = [candidateState EXCEPT ![c] = "failed"]
    /\ failedAtGeneration' = [failedAtGeneration EXCEPT ![c] = activeGeneration]
    /\ failedAtConfig' = [failedAtConfig EXCEPT ![c] = activeConfig]
    /\ lastEvent' = "failure"
    /\ failureActiveGeneration' = activeGeneration
    /\ failureActiveConfig' = activeConfig
    /\ failureDiskGeneration' = diskGeneration
    /\ failureDiskConfig' = diskConfig
    /\ failureHistory' = history
    /\ UNCHANGED <<activeGeneration, activeConfig, diskGeneration, diskConfig, deferredConfig,
                    history, candidateBase, candidateConfig, candidateGeneration,
                    leaseGeneration, leaseConfig>>

Activate(c) ==
    /\ candidateState[c] = "prepared"
    /\ candidateBase[c] = activeGeneration
    /\ activeGeneration # "generation-2"
    /\ LET nextGeneration == NextGeneration(activeGeneration)
       IN /\ activeGeneration' = nextGeneration
          /\ activeConfig' = candidateConfig[c]
          /\ diskGeneration' = nextGeneration
          /\ diskConfig' = candidateConfig[c]
          /\ history' = [history EXCEPT ![nextGeneration] = candidateConfig[c]]
          /\ candidateState' = [candidateState EXCEPT ![c] = "activated"]
          /\ candidateGeneration' = [candidateGeneration EXCEPT ![c] = nextGeneration]
          /\ lastEvent' = "activate"
    /\ UNCHANGED <<candidateBase, candidateConfig, deferredConfig, failedAtGeneration, failedAtConfig,
                    leaseGeneration, leaseConfig, failureActiveGeneration, failureActiveConfig,
                    failureDiskGeneration, failureDiskConfig, failureHistory>>

\* A restart-required patch is persisted for the next restart without
\* publishing a snapshot: active state, history and leases stay unchanged and
\* only deferredConfig (the durable overlay) advances.
Defer(c) ==
    /\ candidateState[c] = "prepared"
    /\ candidateBase[c] = activeGeneration
    /\ activeGeneration # "generation-2"
    /\ candidateState' = [candidateState EXCEPT ![c] = "deferred"]
    /\ deferredConfig' = candidateConfig[c]
    /\ lastEvent' = "defer"
    /\ UNCHANGED <<activeGeneration, activeConfig, diskGeneration, diskConfig,
                    history, candidateBase, candidateConfig, candidateGeneration,
                    failedAtGeneration, failedAtConfig, leaseGeneration, leaseConfig,
                    failureActiveGeneration, failureActiveConfig, failureDiskGeneration,
                    failureDiskConfig, failureHistory>>

\* Restart adopts the deferred overlay as the next immutable snapshot.
Restart ==
    /\ deferredConfig # NoConfig
    /\ activeGeneration # "generation-2"
    /\ LET nextGeneration == NextGeneration(activeGeneration)
       IN /\ activeGeneration' = nextGeneration
          /\ activeConfig' = deferredConfig
          /\ diskGeneration' = nextGeneration
          /\ diskConfig' = deferredConfig
          /\ history' = [history EXCEPT ![nextGeneration] = deferredConfig]
          /\ deferredConfig' = NoConfig
          /\ lastEvent' = "restart"
    /\ UNCHANGED <<candidateBase, candidateConfig, candidateState, candidateGeneration,
                    failedAtGeneration, failedAtConfig, leaseGeneration, leaseConfig,
                    failureActiveGeneration, failureActiveConfig, failureDiskGeneration,
                    failureDiskConfig, failureHistory>>

RejectStale(c) ==
    /\ candidateState[c] = "prepared"
    /\ candidateBase[c] # activeGeneration
    /\ candidateState' = [candidateState EXCEPT ![c] = "stale"]
    /\ failedAtGeneration' = [failedAtGeneration EXCEPT ![c] = activeGeneration]
    /\ failedAtConfig' = [failedAtConfig EXCEPT ![c] = activeConfig]
    /\ lastEvent' = "failure"
    /\ failureActiveGeneration' = activeGeneration
    /\ failureActiveConfig' = activeConfig
    /\ failureDiskGeneration' = diskGeneration
    /\ failureDiskConfig' = diskConfig
    /\ failureHistory' = history
    /\ UNCHANGED <<activeGeneration, activeConfig, diskGeneration, diskConfig, deferredConfig,
                    history, candidateBase, candidateConfig, candidateGeneration,
                    leaseGeneration, leaseConfig>>

RejectActivation(c) ==
    /\ candidateState[c] = "prepared"
    /\ candidateBase[c] = activeGeneration
    /\ activeGeneration # "generation-2"
    /\ candidateState' = [candidateState EXCEPT ![c] = "failed"]
    /\ failedAtGeneration' = [failedAtGeneration EXCEPT ![c] = activeGeneration]
    /\ failedAtConfig' = [failedAtConfig EXCEPT ![c] = activeConfig]
    /\ lastEvent' = "failure"
    /\ failureActiveGeneration' = activeGeneration
    /\ failureActiveConfig' = activeConfig
    /\ failureDiskGeneration' = diskGeneration
    /\ failureDiskConfig' = diskConfig
    /\ failureHistory' = history
    /\ UNCHANGED <<activeGeneration, activeConfig, diskGeneration, diskConfig, deferredConfig,
                    history, candidateBase, candidateConfig, candidateGeneration,
                    leaseGeneration, leaseConfig>>

\* Post-rename parent-directory sync failure. The activation rename has
\* already succeeded, so active/disk/history advance to the new snapshot;
\* the sync failure returns Err and records the candidate durability-failed
\* against that new snapshot. The config does not roll back the activated
\* rename; residual visibility/durability recovery belongs to the upper
\* layer, and no resident uncertain state machine is kept.
DirectorySyncFailure(c) ==
    /\ candidateState[c] = "prepared"
    /\ candidateBase[c] = activeGeneration
    /\ activeGeneration # "generation-2"
    /\ LET nextGeneration == NextGeneration(activeGeneration)
       IN /\ activeGeneration' = nextGeneration
          /\ activeConfig' = candidateConfig[c]
          /\ diskGeneration' = nextGeneration
          /\ diskConfig' = candidateConfig[c]
          /\ history' = [history EXCEPT ![nextGeneration] = candidateConfig[c]]
          /\ candidateState' = [candidateState EXCEPT ![c] = "failed"]
          /\ failedAtGeneration' = [failedAtGeneration EXCEPT ![c] = nextGeneration]
          /\ failedAtConfig' = [failedAtConfig EXCEPT ![c] = candidateConfig[c]]
          /\ lastEvent' = "failure"
          /\ failureActiveGeneration' = nextGeneration
          /\ failureActiveConfig' = candidateConfig[c]
          /\ failureDiskGeneration' = nextGeneration
          /\ failureDiskConfig' = candidateConfig[c]
          /\ failureHistory' = history'
    /\ UNCHANGED <<candidateBase, candidateConfig, candidateGeneration, deferredConfig,
                    leaseGeneration, leaseConfig>>

BindCurrentLease(l) ==
    /\ leaseGeneration[l] = NoGeneration
    /\ leaseGeneration' = [leaseGeneration EXCEPT ![l] = activeGeneration]
    /\ leaseConfig' = [leaseConfig EXCEPT ![l] = activeConfig]
    /\ lastEvent' = "lease"
    /\ UNCHANGED <<activeGeneration, activeConfig, diskGeneration, diskConfig, deferredConfig,
                    history, candidateBase, candidateConfig, candidateState, candidateGeneration,
                    failedAtGeneration, failedAtConfig, failureActiveGeneration, failureActiveConfig,
                    failureDiskGeneration, failureDiskConfig, failureHistory>>

RestoreLease(l, generation) ==
    /\ leaseGeneration[l] = NoGeneration
    /\ generation \in Generations
    /\ history[generation] \in Configs
    /\ leaseGeneration' = [leaseGeneration EXCEPT ![l] = generation]
    /\ leaseConfig' = [leaseConfig EXCEPT ![l] = history[generation]]
    /\ lastEvent' = "lease"
    /\ UNCHANGED <<activeGeneration, activeConfig, diskGeneration, diskConfig, deferredConfig,
                    history, candidateBase, candidateConfig, candidateState, candidateGeneration,
                    failedAtGeneration, failedAtConfig, failureActiveGeneration, failureActiveConfig,
                    failureDiskGeneration, failureDiskConfig, failureHistory>>

Next ==
    \E c \in Candidates :
        (\E targetConfig \in Configs : Prepare(c, targetConfig))
        \/ PrepareFailure(c)
        \/ Activate(c)
        \/ Defer(c)
        \/ RejectStale(c)
        \/ RejectActivation(c)
        \/ DirectorySyncFailure(c)
    \/ Restart
    \/ \E l \in LeaseIds :
        BindCurrentLease(l)
        \/ \E generation \in Generations : RestoreLease(l, generation)

TypeOK ==
    /\ activeGeneration \in Generations
    /\ activeConfig \in Configs
    /\ diskGeneration \in Generations
    /\ diskConfig \in Configs
    /\ deferredConfig \in ConfigValues
    /\ history \in [Generations -> ConfigValues]
    /\ candidateBase \in [Candidates -> GenerationValues]
    /\ candidateConfig \in [Candidates -> ConfigValues]
    /\ candidateState \in [Candidates -> CandidateStates]
    /\ candidateGeneration \in [Candidates -> GenerationValues]
    /\ failedAtGeneration \in [Candidates -> GenerationValues]
    /\ failedAtConfig \in [Candidates -> ConfigValues]
    /\ leaseGeneration \in [LeaseIds -> GenerationValues]
    /\ leaseConfig \in [LeaseIds -> ConfigValues]
    /\ lastEvent \in {"initial", "prepare", "failure", "activate", "lease", "defer", "restart"}
    /\ failureActiveGeneration \in GenerationValues
    /\ failureActiveConfig \in ConfigValues
    /\ failureDiskGeneration \in GenerationValues
    /\ failureDiskConfig \in ConfigValues
    /\ failureHistory \in [Generations -> ConfigValues]

ActiveMatchesHistory ==
    /\ history[activeGeneration] = activeConfig
    /\ diskGeneration = activeGeneration
    /\ diskConfig = activeConfig

LeaseSnapshotsStayBound ==
    \A l \in LeaseIds :
        IF leaseGeneration[l] = NoGeneration
        THEN TRUE
        ELSE leaseConfig[l] = history[leaseGeneration[l]]

ActivatedCandidateMatchesHistory ==
    \A c \in Candidates :
        IF candidateState[c] = "activated" THEN
            /\ candidateGeneration[c] = NextGeneration(candidateBase[c])
            /\ history[candidateGeneration[c]] = candidateConfig[c]
        ELSE TRUE

\* A deferred candidate is never published in-process: it has no snapshot
\* generation and the active/history/disk state remains untouched until
\* Restart.
DeferredCandidateDoesNotPublish ==
    \A c \in Candidates :
        IF candidateState[c] = "deferred" THEN
            candidateGeneration[c] = NoGeneration
        ELSE TRUE

\* While a deferred overlay is pending it must be the config of a deferred
\* candidate; Restart consumes it.
DeferredConfigMatchesCandidate ==
    deferredConfig # NoConfig =>
        (\E c \in Candidates : candidateState[c] = "deferred" /\ candidateConfig[c] = deferredConfig)

FailedCandidateRecordsUnchangedState ==
    \A c \in Candidates :
        IF candidateState[c] \in {"failed", "stale"} THEN
            /\ failedAtGeneration[c] \in Generations
            /\ failedAtConfig[c] = history[failedAtGeneration[c]]
        ELSE TRUE

StaleCandidateWasRejected ==
    \A c \in Candidates :
        IF candidateState[c] = "stale" THEN
            /\ candidateBase[c] \in Generations
            /\ failedAtGeneration[c] \in Generations
            /\ candidateBase[c] # failedAtGeneration[c]
            /\ candidateGeneration[c] = NoGeneration
        ELSE TRUE

FailurePreservesPublishedState ==
    IF lastEvent = "failure" THEN
        /\ activeGeneration = failureActiveGeneration
        /\ activeConfig = failureActiveConfig
        /\ diskGeneration = failureDiskGeneration
        /\ diskConfig = failureDiskConfig
        /\ history = failureHistory
    ELSE TRUE

Spec == Init /\ [][Next]_vars

======================================================================