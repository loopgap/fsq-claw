------------------------- MODULE AdmissionSafety -------------------------
EXTENDS FiniteSets, Naturals, TLC

CONSTANTS NormalTasks, SafetyTasks, NormalCapacity, NormalWaitCapacity,
          SafetyCapacity, SafetyWaitCapacity

ASSUME
    /\ NormalTasks # {}
    /\ SafetyTasks # {}
    /\ NormalTasks \cap SafetyTasks = {}
    /\ NormalCapacity \in Nat \ {0}
    /\ NormalWaitCapacity \in Nat \ {0}
    /\ SafetyCapacity \in Nat \ {0}
    /\ SafetyWaitCapacity \in Nat \ {0}

AllTasks == NormalTasks \cup SafetyTasks
LifeStates == {"Idle", "Waiting", "Permitted", "Running", "CancelledRunning",
               "CancelledBeforeStart", "Finished", "Rejected"}

VARIABLES states, normalPermits, safetyPermits
vars == <<states, normalPermits, safetyPermits>>

normalOccupied ==
    {task \in NormalTasks :
        states[task] \in {"Permitted", "Running", "CancelledRunning"}}
normalWaiters == {task \in NormalTasks : states[task] = "Waiting"}
safetyOccupied ==
    {task \in SafetyTasks :
        states[task] \in {"Permitted", "Running", "CancelledRunning"}}
safetyWaiters == {task \in SafetyTasks : states[task] = "Waiting"}

Init ==
    /\ states = [task \in AllTasks |-> "Idle"]
    /\ normalPermits = {}
    /\ safetyPermits = {}

SubmitNormal(task) ==
    /\ task \in NormalTasks
    /\ states[task] = "Idle"
    /\ normalWaiters = {}
    /\ Cardinality(normalPermits) < NormalCapacity
    /\ states' = [states EXCEPT ![task] = "Permitted"]
    /\ normalPermits' = normalPermits \cup {task}
    /\ UNCHANGED safetyPermits

QueueNormal(task) ==
    /\ task \in NormalTasks
    /\ states[task] = "Idle"
    /\ Cardinality(normalPermits) = NormalCapacity
    /\ Cardinality(normalWaiters) < NormalWaitCapacity
    /\ states' = [states EXCEPT ![task] = "Waiting"]
    /\ UNCHANGED <<normalPermits, safetyPermits>>

RejectNormalWaiter(task) ==
    /\ task \in NormalTasks
    /\ states[task] = "Idle"
    /\ Cardinality(normalPermits) = NormalCapacity
    /\ Cardinality(normalWaiters) = NormalWaitCapacity
    /\ states' = [states EXCEPT ![task] = "Rejected"]
    /\ UNCHANGED <<normalPermits, safetyPermits>>

AdmitNormal(task) ==
    /\ task \in normalWaiters
    /\ Cardinality(normalPermits) < NormalCapacity
    /\ states' = [states EXCEPT ![task] = "Permitted"]
    /\ normalPermits' = normalPermits \cup {task}
    /\ UNCHANGED safetyPermits

StartNormalWork(task) ==
    /\ task \in normalPermits
    /\ states[task] = "Permitted"
    /\ states' = [states EXCEPT ![task] = "Running"]
    /\ UNCHANGED <<normalPermits, safetyPermits>>

CancelNormalWaiting(task) ==
    /\ task \in normalWaiters
    /\ states' = [states EXCEPT ![task] = "CancelledBeforeStart"]
    /\ UNCHANGED <<normalPermits, safetyPermits>>

CancelNormalPermitted(task) ==
    /\ task \in normalPermits
    /\ states[task] = "Permitted"
    /\ states' = [states EXCEPT ![task] = "CancelledBeforeStart"]
    /\ normalPermits' = normalPermits \ {task}
    /\ UNCHANGED safetyPermits

CancelNormalRunning(task) ==
    /\ task \in normalOccupied
    /\ states[task] = "Running"
    /\ states' = [states EXCEPT ![task] = "CancelledRunning"]
    /\ UNCHANGED <<normalPermits, safetyPermits>>

FinishNormal(task) ==
    /\ task \in normalOccupied
    /\ states[task] \in {"Running", "CancelledRunning"}
    /\ states' = [states EXCEPT ![task] = "Finished"]
    /\ normalPermits' = normalPermits \ {task}
    /\ UNCHANGED safetyPermits

SubmitSafety(task) ==
    /\ task \in SafetyTasks
    /\ states[task] = "Idle"
    /\ safetyWaiters = {}
    /\ Cardinality(safetyPermits) < SafetyCapacity
    /\ states' = [states EXCEPT ![task] = "Permitted"]
    /\ safetyPermits' = safetyPermits \cup {task}
    /\ UNCHANGED normalPermits

QueueSafety(task) ==
    /\ task \in SafetyTasks
    /\ states[task] = "Idle"
    /\ Cardinality(safetyPermits) = SafetyCapacity
    /\ Cardinality(safetyWaiters) < SafetyWaitCapacity
    /\ states' = [states EXCEPT ![task] = "Waiting"]
    /\ UNCHANGED <<normalPermits, safetyPermits>>

RejectSafetyWaiter(task) ==
    /\ task \in SafetyTasks
    /\ states[task] = "Idle"
    /\ Cardinality(safetyPermits) = SafetyCapacity
    /\ Cardinality(safetyWaiters) = SafetyWaitCapacity
    /\ states' = [states EXCEPT ![task] = "Rejected"]
    /\ UNCHANGED <<normalPermits, safetyPermits>>

AdmitSafety(task) ==
    /\ task \in safetyWaiters
    /\ Cardinality(safetyPermits) < SafetyCapacity
    /\ states' = [states EXCEPT ![task] = "Permitted"]
    /\ safetyPermits' = safetyPermits \cup {task}
    /\ UNCHANGED normalPermits

StartSafetyWork(task) ==
    /\ task \in safetyPermits
    /\ states[task] = "Permitted"
    /\ states' = [states EXCEPT ![task] = "Running"]
    /\ UNCHANGED <<normalPermits, safetyPermits>>

CancelSafetyWaiting(task) ==
    /\ task \in safetyWaiters
    /\ states' = [states EXCEPT ![task] = "CancelledBeforeStart"]
    /\ UNCHANGED <<normalPermits, safetyPermits>>

CancelSafetyPermitted(task) ==
    /\ task \in safetyPermits
    /\ states[task] = "Permitted"
    /\ states' = [states EXCEPT ![task] = "CancelledBeforeStart"]
    /\ safetyPermits' = safetyPermits \ {task}
    /\ UNCHANGED normalPermits

CancelSafetyRunning(task) ==
    /\ task \in safetyOccupied
    /\ states[task] = "Running"
    /\ states' = [states EXCEPT ![task] = "CancelledRunning"]
    /\ UNCHANGED <<normalPermits, safetyPermits>>

FinishSafety(task) ==
    /\ task \in safetyOccupied
    /\ states[task] \in {"Running", "CancelledRunning"}
    /\ states' = [states EXCEPT ![task] = "Finished"]
    /\ safetyPermits' = safetyPermits \ {task}
    /\ UNCHANGED normalPermits

SafetyAdmission == \E task \in SafetyTasks : AdmitSafety(task)

Next ==
    \/ \E task \in NormalTasks : SubmitNormal(task)
    \/ \E task \in NormalTasks : QueueNormal(task)
    \/ \E task \in NormalTasks : RejectNormalWaiter(task)
    \/ \E task \in normalWaiters : AdmitNormal(task)
    \/ \E task \in normalPermits : StartNormalWork(task)
    \/ \E task \in normalWaiters : CancelNormalWaiting(task)
    \/ \E task \in normalPermits : CancelNormalPermitted(task)
    \/ \E task \in normalOccupied : CancelNormalRunning(task)
    \/ \E task \in normalOccupied : FinishNormal(task)
    \/ \E task \in SafetyTasks : SubmitSafety(task)
    \/ \E task \in SafetyTasks : QueueSafety(task)
    \/ \E task \in SafetyTasks : RejectSafetyWaiter(task)
    \/ \E task \in safetyWaiters : AdmitSafety(task)
    \/ \E task \in safetyPermits : StartSafetyWork(task)
    \/ \E task \in safetyWaiters : CancelSafetyWaiting(task)
    \/ \E task \in safetyPermits : CancelSafetyPermitted(task)
    \/ \E task \in safetyOccupied : CancelSafetyRunning(task)
    \/ \E task \in safetyOccupied : FinishSafety(task)

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ states \in [AllTasks -> LifeStates]
    /\ normalPermits \subseteq NormalTasks
    /\ safetyPermits \subseteq SafetyTasks

NormalCapacityBound == Cardinality(normalPermits) <= NormalCapacity
NormalWaitBound == Cardinality(normalWaiters) <= NormalWaitCapacity
SafetyCapacityBound == Cardinality(safetyPermits) <= SafetyCapacity
SafetyWaitBound == Cardinality(safetyWaiters) <= SafetyWaitCapacity

NormalPermitMatchesState == normalPermits = normalOccupied
SafetyPermitMatchesState == safetyPermits = safetyOccupied

CancelledRunningRetainsPermit ==
    /\ \A task \in NormalTasks :
        states[task] = "CancelledRunning" => task \in normalPermits
    /\ \A task \in SafetyTasks :
        states[task] = "CancelledRunning" => task \in safetyPermits
CancelledBeforeStartHasNoPermit ==
    \A task \in AllTasks :
        states[task] = "CancelledBeforeStart"
            => task \notin normalPermits /\ task \notin safetyPermits

NormalSaturationDoesNotBlockSafety ==
    Cardinality(normalPermits) = NormalCapacity
        /\ safetyWaiters # {}
        /\ Cardinality(safetyPermits) < SafetyCapacity
        => ENABLED SafetyAdmission

=============================================================================
