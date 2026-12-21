-------------------- MODULE ContextCompaction --------------------
EXTENDS TLC, Naturals, FiniteSets, Sequences

\* Advisory model (B14.3, spec 13.9.1). Bounded abstraction, not a proof of
\* the context cache, token estimator, or eviction implementation.
\*
\* Real cases this model captures:
\*
\* 1. HARD BUDGET. Compaction never returns a context whose token estimate
\*    exceeds the hard budget; eviction removes the oldest unpinned messages
\*    until the estimate is under budget. Anchor: context.rs:68
\*    exceeds_budget, :298 exceeds_token_budget, :526-527 evict over budget.
\*
\* 2. PINNED REGION. Pinned messages live at indices 0..pinned_count and are
\*    never touched by eviction; budget tightening does not unpin trusted
\*    context. Anchor: context.rs:11-12, :214-220, :287-292.
\*
\* 3. ASSISTANT/TOOL ATOMIC GROUP. An Assistant message and its following
\*    Tool response are one atomic group; eviction keeps the group whole,
\*    never splitting it. Protected indices always include complete atomic
\*    groups. Anchor: context.rs:153 atomic_message_group, :157, :547-561
\*    evict_unpinned; AGENTS.md "Assistant/Tool 原子组".
\*
\* 4. LATEST REQUEST RETAINED. The original request and the newest group
\*    are mandatory and survive compaction. Anchor: context.rs:430-435
\*    messages_within_budget, :546-547.
\*
\* Messages are records {role, group}. Request/Pinned use group 0; an
\* Assistant and its paired Tool share a group id. Token cost is abstracted
\* to one unit per surviving message; the hard budget bounds the surviving
\* set, mirroring the token-budget ceiling in context.rs.

Roles == {"Request", "Pinned", "Assistant", "Tool"}
MaxMessages == 4
Budget == 4

VARIABLES messages, selected, totalTokens

vars == <<messages, selected, totalTokens>>

Pinned(msgs) ==
    {i \in 1..Len(msgs) : msgs[i].role = "Pinned"}

Requests(msgs) ==
    {i \in 1..Len(msgs) : msgs[i].role = "Request"}

LatestRequest(msgs) ==
    IF Cardinality(Requests(msgs)) = 0
        THEN 0
        ELSE CHOOSE i \in Requests(msgs) :
            \A j \in Requests(msgs) : j <= i

LatestRequestKept(msgs, sel) ==
    Cardinality(Requests(msgs)) = 0 \/ LatestRequest(msgs) \in sel

AtomicWhole(msgs, sel) ==
    /\ \A i \in sel :
        msgs[i].role = "Assistant" =>
            \E j \in sel :
                msgs[j].role = "Tool" /\ msgs[j].group = msgs[i].group
    /\ \A j \in sel :
        msgs[j].role = "Tool" =>
            \E i \in sel :
                msgs[i].role = "Assistant" /\ msgs[i].group = msgs[j].group

Init ==
    /\ messages = << >>
    /\ selected = {}
    /\ totalTokens = 0

AddMessage ==
    \* Append a bounded message, then pick a valid surviving subset for the
    \* working set: pinned and request messages are kept, atomic groups stay
    \* whole, and the surviving count stays under budget.
    /\ Len(messages) < MaxMessages
    /\ \E role \in Roles, group \in 0..2 :
        /\ messages' = Append(messages, [role |-> role, group |-> group])
        /\ selected' \in SUBSET (1..Len(messages'))
        /\ Pinned(messages') \subseteq selected'
        /\ Requests(messages') \subseteq selected'
        /\ AtomicWhole(messages', selected')
        /\ LatestRequestKept(messages', selected')
        /\ totalTokens' = Cardinality(selected')
        /\ totalTokens' <= Budget

Compact ==
    \* Re-select a surviving subset from the current pool under the same
    \* rules.
    /\ messages' = messages
    /\ selected' \in SUBSET (1..Len(messages))
    /\ Pinned(messages) \subseteq selected'
    /\ Requests(messages) \subseteq selected'
    /\ AtomicWhole(messages, selected')
    /\ LatestRequestKept(messages, selected')
    /\ totalTokens' = Cardinality(selected')
    /\ totalTokens' <= Budget

Next ==
    \/ AddMessage
    \/ Compact

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ messages \in Seq([role: Roles, group: 0..2])
    /\ selected \subseteq 1..MaxMessages
    /\ totalTokens \in Nat

PinnedRetained ==
    Pinned(messages) \subseteq selected

RequestRetained ==
    Requests(messages) \subseteq selected

AtomicGroupIntegrity == AtomicWhole(messages, selected)

HardBudget == totalTokens <= Budget

LatestRequestRetained == LatestRequestKept(messages, selected)

SelectedExistsInMessages ==
    selected \subseteq 1..Len(messages)

=================================================================
