--------------------------- MODULE AdmissionDrain ---------------------------
EXTENDS FiniteSets, Naturals

\* Two ordinary callers exercise one embedded execution slot and at most
\* one waiter. The separate stop slot has no queue. Each caller submits once.
Tasks == {"first", "second", "stop"}
Lanes == {"ordinary", "stop"}
Lane(t) == IF t = "stop" THEN "stop" ELSE "ordinary"

VARIABLES phase, state, watch
vars == <<phase, state, watch>>

\* The owned admission read guard travels with the reservation to the worker.
Readers == {t \in Tasks : state[t] \in {"Waiting", "Reserved"}}
Holders(lane) == {t \in Tasks : Lane(t) = lane /\
                  state[t] \in {"Reserved", "Running", "CancelledRunning"}}

Init ==
    /\ phase = "Running"
    /\ state = [t \in Tasks |-> "Idle"]
    /\ watch = [lane \in Lanes |-> "Check"]

SetState(t, value) ==
    /\ state' = [state EXCEPT ![t] = value]
    /\ UNCHANGED <<phase, watch>>

Reserve(t) ==
    /\ phase = "Running"
    /\ state[t] = "Idle"
    /\ SetState(t, IF Holders(Lane(t)) = {} THEN "Reserved" ELSE "Waiting")

\* ActivePermit::drop signals after returning the slot, even for an abandoned
\* reservation or an acquisition cancelled before its next poll.
Release(t) ==
    /\ state' = [state EXCEPT ![t] = "Done"]
    /\ watch' = [watch EXCEPT ![Lane(t)] = "Check"]
    /\ UNCHANGED phase

\* Readers already in preparation may reject or hand off before the writer
\* takes the gate. Cancelling a running caller never ends the backend work.
Prepare(t) ==
    /\ t \in Readers
    /\ phase \in {"Running", "Quiescing"}
    /\ \/ /\ state[t] = "Waiting" /\ Holders(Lane(t)) = {}
          /\ SetState(t, "Reserved")
       \/ /\ state[t] = "Reserved" /\ SetState(t, "Running")
       \/ /\ phase = "Quiescing" /\ Release(t)

Cancel(t) ==
    \/ /\ t \in Readers /\ Release(t)
    \/ /\ state[t] = "Running" /\ SetState(t, "CancelledRunning")

Finish(t) ==
    /\ state[t] \in {"Running", "CancelledRunning"}
    /\ Release(t)

BeginShutdown ==
    /\ phase = "Running" /\ phase' = "Quiescing"
    /\ UNCHANGED <<state, watch>>

TakeWriter ==
    /\ phase = "Quiescing" /\ Readers = {}
    /\ phase' = "Draining"
    /\ UNCHANGED <<state, watch>>

\* wait_until_idle registers before inspection. A release between a busy
\* observation and suspension invalidates the pending sleep, just as a wake
\* after suspension makes the observer inspect the semaphore again.
Observe(lane) ==
    /\ phase = "Draining"
    /\ watch[lane] \in {"Check", "Pending"}
    /\ watch' = [watch EXCEPT ![lane] =
           IF @ = "Pending" THEN "Sleeping"
           ELSE IF Holders(lane) = {} THEN "Idle" ELSE "Pending"]
    /\ UNCHANGED <<phase, state>>

Close ==
    /\ phase = "Draining" /\ \A lane \in Lanes : watch[lane] = "Idle"
    /\ phase' = "Closed"
    /\ UNCHANGED <<state, watch>>

Progress ==
    \/ \E t \in Tasks : Prepare(t) \/ Finish(t)
    \/ TakeWriter
    \/ \E lane \in Lanes : Observe(lane)
    \/ Close

Next == Progress \/ BeginShutdown \/ (\E t \in Tasks : Reserve(t) \/ Cancel(t))

\* Every non-stuttering path is finite. Only internal work and real backend
\* completion are fair. No request cancellation or timeout is needed to drain.
Spec == Init /\ [][Next]_vars /\ WF_vars(Progress)

TypeOK ==
    /\ phase \in {"Running", "Quiescing", "Draining", "Closed"}
    /\ state \in [Tasks -> {"Idle", "Waiting", "Reserved", "Running",
                            "CancelledRunning", "Done"}]
    /\ watch \in [Lanes -> {"Check", "Pending", "Sleeping", "Idle"}]

SeparateSlots ==
    /\ \A lane \in Lanes : Cardinality(Holders(lane)) <= 1
    /\ state["stop"] # "Waiting"
    /\ phase = "Running" /\ state["stop"] = "Idle" => ENABLED Reserve("stop")

ClosedIsIdle == phase = "Closed" => \A t \in Tasks : state[t] \in {"Idle", "Done"}
DrainCompletes == (phase = "Quiescing") ~> (phase = "Closed")

=============================================================================
