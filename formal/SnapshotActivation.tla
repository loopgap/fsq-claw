-------------------- MODULE SnapshotActivation --------------------
\* Each save replaces one abstract value. diskGeneration/diskConfig track
\* the file baseline of the published snapshot. visibleConfig tracks what
\* a normal read sees, including a rename that returned a directory sync
\* error before publication. Sparse merges, write epochs and power loss
\* are outside this model.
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

VARIABLES activeGeneration, activeConfig, diskGeneration, diskConfig, deferredConfig, visibleConfig,
          history, candidateBase, candidateConfig, candidateState,
          candidateGeneration, failedAtGeneration, failedAtConfig,
          leaseGeneration, leaseConfig, lastEvent,
          failureActiveGeneration, failureActiveConfig,
          failureDiskGeneration, failureDiskConfig, failureHistory

vars == <<activeGeneration, activeConfig, diskGeneration, diskConfig, deferredConfig, visibleConfig,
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
    /\ visibleConfig = "base"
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
    /\ UNCHANGED <<activeGeneration, activeConfig, diskGeneration, diskConfig, deferredConfig, visibleConfig,
                    history, candidateGeneration, failedAtGeneration, failedAtConfig,
                    leaseGeneration, leaseConfig, failureActiveGeneration, failureActiveConfig,
                    failureDiskGeneration, failureDiskConfig, failureHistory>>

RecordFailure(c, outcome, event) ==
    /\ candidateState' = [candidateState EXCEPT ![c] = outcome]
    /\ failedAtGeneration' = [failedAtGeneration EXCEPT ![c] = activeGeneration]
    /\ failedAtConfig' = [failedAtConfig EXCEPT ![c] = activeConfig]
    /\ lastEvent' = event
    /\ failureActiveGeneration' = activeGeneration
    /\ failureActiveConfig' = activeConfig
    /\ failureDiskGeneration' = diskGeneration
    /\ failureDiskConfig' = diskConfig
    /\ failureHistory' = history
    /\ UNCHANGED <<activeGeneration, activeConfig, diskGeneration, diskConfig, deferredConfig,
                    history, candidateBase, candidateConfig, candidateGeneration,
                    leaseGeneration, leaseConfig>>

PrepareFailure(c) ==
    /\ candidateState[c] = "empty"
    /\ RecordFailure(c, "failed", "failure")
    /\ UNCHANGED visibleConfig

Ready(c) ==
    /\ candidateState[c] = "prepared"
    /\ candidateBase[c] = activeGeneration
    /\ activeGeneration # "generation-2"

Activate(c) ==
    /\ Ready(c)
    /\ visibleConfig' = candidateConfig[c]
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

\* A restart-required save is visible without publishing a snapshot.
Defer(c) ==
    /\ Ready(c)
    /\ visibleConfig' = candidateConfig[c]
    /\ candidateState' = [candidateState EXCEPT ![c] = "deferred"]
    /\ deferredConfig' = candidateConfig[c]
    /\ lastEvent' = "defer"
    /\ UNCHANGED <<activeGeneration, activeConfig, diskGeneration, diskConfig,
                    history, candidateBase, candidateConfig, candidateGeneration,
                    failedAtGeneration, failedAtConfig, leaseGeneration, leaseConfig,
                    failureActiveGeneration, failureActiveConfig, failureDiskGeneration,
                    failureDiskConfig, failureHistory>>

\* A normal reload reads the latest replacement, even after a sync error.
Restart ==
    /\ deferredConfig # NoConfig \/ visibleConfig # diskConfig
    /\ activeGeneration # "generation-2"
    /\ LET nextGeneration == NextGeneration(activeGeneration)
       IN /\ activeGeneration' = nextGeneration
          /\ activeConfig' = visibleConfig
          /\ diskGeneration' = nextGeneration
          /\ diskConfig' = visibleConfig
          /\ history' = [history EXCEPT ![nextGeneration] = visibleConfig]
          /\ deferredConfig' = NoConfig
          /\ lastEvent' = "restart"
    /\ UNCHANGED <<visibleConfig, candidateBase, candidateConfig, candidateState, candidateGeneration,
                    failedAtGeneration, failedAtConfig, leaseGeneration, leaseConfig,
                    failureActiveGeneration, failureActiveConfig, failureDiskGeneration,
                    failureDiskConfig, failureHistory>>

RejectStale(c) ==
    /\ candidateState[c] = "prepared"
    /\ candidateBase[c] # activeGeneration
    /\ RecordFailure(c, "stale", "failure")
    /\ UNCHANGED visibleConfig

RejectActivation(c) ==
    /\ Ready(c)
    /\ RecordFailure(c, "failed", "failure")
    /\ UNCHANGED visibleConfig

\* Config::save_patch returns before RuntimeController::activate publishes.
DirectorySyncFailure(c) ==
    /\ Ready(c)
    /\ RecordFailure(c, "failed", "syncFailure")
    /\ visibleConfig' = candidateConfig[c]

BindCurrentLease(l) ==
    /\ leaseGeneration[l] = NoGeneration
    /\ leaseGeneration' = [leaseGeneration EXCEPT ![l] = activeGeneration]
    /\ leaseConfig' = [leaseConfig EXCEPT ![l] = activeConfig]
    /\ lastEvent' = "lease"
    /\ UNCHANGED <<activeGeneration, activeConfig, diskGeneration, diskConfig, deferredConfig, visibleConfig,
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
    /\ UNCHANGED <<activeGeneration, activeConfig, diskGeneration, diskConfig, deferredConfig, visibleConfig,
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
    /\ visibleConfig \in Configs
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
    /\ lastEvent \in {"initial", "prepare", "failure", "syncFailure", "activate", "lease", "defer", "restart"}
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

\* A newer generation can also match history. Check the original pair across steps.
BoundLeasesAreImmutable ==
    [][\A l \in LeaseIds : leaseGeneration[l] # NoGeneration
        => UNCHANGED <<leaseGeneration[l], leaseConfig[l]>>]_vars

ActivatedCandidateMatchesHistory ==
    \A c \in Candidates :
        IF candidateState[c] = "activated" THEN
            /\ candidateGeneration[c] = NextGeneration(candidateBase[c])
            /\ history[candidateGeneration[c]] = candidateConfig[c]
        ELSE TRUE

\* Defer assigns no snapshot generation to this candidate.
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
    IF lastEvent \in {"failure", "syncFailure"} THEN
        /\ activeGeneration = failureActiveGeneration
        /\ activeConfig = failureActiveConfig
        /\ diskGeneration = failureDiskGeneration
        /\ diskConfig = failureDiskConfig
        /\ history = failureHistory
    ELSE TRUE

\* Compare every transition to its actual pre-state, including a previous
\* replacement that is still visible after an ordinary failure.
FileStep ==
    /\ lastEvent' \in {"failure", "syncFailure"} =>
        UNCHANGED <<activeGeneration, activeConfig, diskGeneration, diskConfig,
                    history, deferredConfig, candidateGeneration, leaseGeneration, leaseConfig>>
    /\ CASE lastEvent' = "syncFailure" ->
                \E c \in Candidates :
                    /\ candidateState[c] = "prepared"
                    /\ candidateState'[c] = "failed"
                    /\ visibleConfig' = candidateConfig[c]
          [] lastEvent' = "activate" -> visibleConfig' = activeConfig'
          [] lastEvent' = "defer" -> visibleConfig' = deferredConfig'
          [] lastEvent' = "restart" -> activeConfig' = visibleConfig /\ UNCHANGED visibleConfig
          [] OTHER -> UNCHANGED visibleConfig

FileEffects == [][FileStep]_vars

\* A distinct candidate can be prepared and every eligible candidate can
\* reach the post-rename failure through an explicit Next step.
DirectorySyncFailureReachable ==
    \A c \in Candidates :
        /\ lastEvent = "initial" =>
            ENABLED (Next /\ candidateState'[c] = "prepared"
                          /\ candidateBase'[c] = activeGeneration /\ candidateConfig'[c] # activeConfig)
        /\ candidateState[c] = "prepared" /\ candidateBase[c] = activeGeneration
            /\ activeGeneration # "generation-2" =>
            ENABLED (Next /\ lastEvent' = "syncFailure" /\ candidateState'[c] = "failed"
                          /\ visibleConfig' = candidateConfig[c] /\ UNCHANGED activeConfig)

Spec == Init /\ [][Next]_vars

======================================================================
