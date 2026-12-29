--------------------------- MODULE AdmissionDrain ---------------------------
EXTENDS FiniteSets, Naturals

\* Two ordinary callers exercise one embedded execution slot and at most
\* one waiter. The separate stop slot has no queue. Each caller submits once.
Tasks == {"first", "second", "stop"}
Lanes == {"ordinary", "stop"}
Lane(t) == IF t = "stop" THEN "stop" ELSE "ordinary"

VARIABLES phase, state, watch, parked, cancelled
vars == <<phase, state, watch, parked, cancelled>>

\* The owned admission read guard travels with the reservation to the worker.
Readers == {t \in Tasks : state[t] \in {"Waiting", "Reserved"}}
Holders(lane) == {t \in Tasks : Lane(t) = lane /\
                  state[t] \in {"Reserved", "Running", "CancelledRunning"}}

Init ==
    /\ phase = "Running"
    /\ state = [t \in Tasks |-> "Idle"]
    /\ watch = [lane \in Lanes |-> "Check"]
    /\ parked = {} /\ cancelled = {}

SetState(t, value) ==
    /\ state' = [state EXCEPT ![t] = value]
    /\ UNCHANGED <<phase, watch, parked, cancelled>>

Reserve(t) ==
    /\ phase = "Running"
    /\ state[t] = "Idle"
    /\ SetState(t, IF Holders(Lane(t)) = {} THEN "Reserved" ELSE "Waiting")

\* ActivePermit::drop signals after returning the slot, even for an abandoned
\* reservation or an acquisition cancelled before its next poll.
Release(t) ==
    /\ state' = [state EXCEPT ![t] = "Done"]
    /\ watch' = [watch EXCEPT ![Lane(t)] = "Check"]
    /\ parked' = {u \in parked : Lane(u) # Lane(t)}
    /\ UNCHANGED <<phase, cancelled>>

\* A parked waiter has registered for the slot, lifecycle and budget signals.
\* Waking makes it runnable. A later poll rechecks the conditions.
Park(t) ==
    /\ phase = "Running" /\ state[t] = "Waiting"
    /\ t \notin cancelled /\ Holders(Lane(t)) # {}
    /\ parked' = parked \cup {t}
    /\ UNCHANGED <<phase, state, watch, cancelled>>

CancelBudget(t) ==
    /\ state[t] = "Waiting" /\ t \notin cancelled
    /\ cancelled' = cancelled \cup {t}
    /\ parked' = parked \ {t}
    /\ UNCHANGED <<phase, state, watch>>

\* Readers already in preparation may reject or hand off before the writer
\* takes the gate. Cancelling a running caller never ends the backend work.
Prepare(t) ==
    /\ t \in Readers /\ t \notin parked
    /\ phase \in {"Running", "Quiescing"}
    /\ \/ Park(t)
       \/ /\ state[t] = "Waiting" /\ Holders(Lane(t)) = {}
          /\ phase = "Running" /\ t \notin cancelled
          /\ SetState(t, "Reserved")
       \/ /\ state[t] = "Reserved" /\ SetState(t, "Running")
       \/ /\ (phase = "Quiescing" \/ t \in cancelled) /\ Release(t)

Cancel(t) ==
    \/ /\ t \in Readers /\ Release(t)
    \/ /\ state[t] = "Running" /\ SetState(t, "CancelledRunning")

Finish(t) ==
    /\ state[t] \in {"Running", "CancelledRunning"}
    /\ Release(t)

BeginShutdown ==
    /\ phase = "Running" /\ phase' = "Quiescing"
    /\ parked' = {}
    /\ UNCHANGED <<state, watch, cancelled>>

TakeWriter ==
    /\ phase = "Quiescing" /\ Readers = {}
    /\ phase' = "Draining"
    /\ UNCHANGED <<state, watch, parked, cancelled>>

\* wait_until_idle registers before inspection. A release between a busy
\* observation and suspension invalidates the pending sleep, just as a wake
\* after suspension makes the observer inspect the semaphore again.
Observe(lane) ==
    /\ phase = "Draining"
    /\ watch[lane] \in {"Check", "Pending"}
    /\ watch' = [watch EXCEPT ![lane] =
           IF @ = "Pending" THEN "Sleeping"
           ELSE IF Holders(lane) = {} THEN "Idle" ELSE "Pending"]
    /\ UNCHANGED <<phase, state, parked, cancelled>>

Close ==
    /\ phase = "Draining" /\ \A lane \in Lanes : watch[lane] = "Idle"
    /\ phase' = "Closed"
    /\ UNCHANGED <<state, watch, parked, cancelled>>

Progress ==
    \/ \E t \in Tasks : Prepare(t) \/ Finish(t)
    \/ TakeWriter
    \/ \E lane \in Lanes : Observe(lane)
    \/ Close

Next == Progress \/ BeginShutdown \/ (\E t \in Tasks : Reserve(t) \/ Cancel(t) \/ CancelBudget(t))

\* Every non-stuttering path is finite. Only internal work and real backend
\* completion are fair. No request cancellation or timeout is needed to drain.
Spec == Init /\ [][Next]_vars /\ WF_vars(Progress)

TypeOK ==
    /\ phase \in {"Running", "Quiescing", "Draining", "Closed"}
    /\ state \in [Tasks -> {"Idle", "Waiting", "Reserved", "Running",
                            "CancelledRunning", "Done"}]
    /\ watch \in [Lanes -> {"Check", "Pending", "Sleeping", "Idle"}]
    /\ parked \subseteq Tasks /\ cancelled \subseteq Tasks

SeparateSlots ==
    /\ \A lane \in Lanes : Cardinality(Holders(lane)) <= 1
    /\ state["stop"] # "Waiting"
    /\ phase = "Running" /\ state["stop"] = "Idle" => ENABLED Reserve("stop")

ClosedIsIdle == phase = "Closed" => \A t \in Tasks : state[t] \in {"Idle", "Done"}

ParkedOnlyWhileBlocked ==
    \A t \in parked : state[t] = "Waiting" /\ phase = "Running" /\
                      t \notin cancelled /\ Holders(Lane(t)) # {}

CancelledWaitersNeverStart == \A t \in cancelled : state[t] \in {"Waiting", "Done"}
WaitersProgress == \A t \in Tasks : (state[t] = "Waiting") ~> (state[t] # "Waiting")
DrainCompletes == (phase = "Quiescing") ~> (phase = "Closed")

=============================================================================
