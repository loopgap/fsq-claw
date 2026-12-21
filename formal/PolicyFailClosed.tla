-------------------- MODULE PolicyFailClosed --------------------
EXTENDS TLC, Naturals, FiniteSets

\* Advisory model (B14.3, spec 13.9.1). Bounded abstraction, not a Rust
\* refinement proof.
\*
\* Real cases this model captures (each state maps to a concrete race /
\* config / policy case; see evidence mapping in
\* .sisyphus/evidence/b14-formal/model-case-mapping.md):
\*
\* 1. PROFILE IS NOT A SECURITY BOUNDARY. An AgentToolProfile may prune which
\*    tools are provider-visible, but the dispatch entry re-runs the host
\*    PolicyGate independently. The profile cannot replace the gate, graph
\*    runner, checkpoint store, audit chain, recovery manager, event ledger,
\*    or config store (capabilities.rs module doc; ProtectedCoreComponent,
\*    capabilities.rs:18-29). Invariant: a dispatch happens only after the
\*    entry gate re-check, and only on an Allow decision.
\*    Anchor: crates/claw-runtime/src/capabilities.rs:267-294 (profile change
\*    never mutates an active run; ResolvedAgentToolProfile.exposes),
\*    crates/claw-tools/src/registry.rs:132,245 (PolicyGate.evaluate),
\*    crates/claw-api/src/execution.rs:340-350 (PolicyDecision Allow/Confirm/
\*    Deny).
\*
\* 2. RACE: provider list cached before a profile prunes a tool; the entry
\*    still denies the hidden tool rather than trusting the cached list.
\*    Anchor: capabilities.rs:469-473 (UnknownTool when profile does not
\*    expose the tool).
\*
\* 3. CONFIG: a capability the host has not granted must be Deny at the gate
\*    (registry.rs:139 granted_capabilities; evaluate_inner deny paths).
\*
\* 4. CONFIRM IS NOT AUTO-RUN. A Confirm decision cannot dispatch; approval
\*    is a separate human step (execution.rs:342 Confirm { reason }).
\*
\* Fail-closed: any unknown/undecided/denied/confirmed capability leaves the
\* tool undispatched with no side effect.

Decisions == {"Undecided", "Allow", "Confirm", "Deny"}

VARIABLES profileExposes, gateDecision, capabilityGranted, entryChecked,
          dispatched, sideEffect

vars == <<profileExposes, gateDecision, capabilityGranted, entryChecked,
          dispatched, sideEffect>>

Init ==
    /\ profileExposes = FALSE
    /\ gateDecision = "Undecided"
    /\ capabilityGranted = FALSE
    /\ entryChecked = FALSE
    /\ dispatched = FALSE
    /\ sideEffect = FALSE

ResolveProfile ==
    \* Host-owned catalog resolves the agent's tool profile. This only
    \* prunes provider-visibility; it never authorizes execution. A profile
    \* change never mutates an active run (capabilities.rs:267), so it is
    \* only resolved before the action dispatches.
    /\ ~dispatched
    /\ profileExposes' \in BOOLEAN
    /\ UNCHANGED <<gateDecision, capabilityGranted, entryChecked, dispatched,
                    sideEffect>>

SetGrantedCapability ==
    \* Config case: host grants (or withholds) the capability the gate
    \* checks. The gate reads this, not the provider-visible list.
    /\ ~dispatched
    /\ capabilityGranted' \in BOOLEAN
    /\ UNCHANGED <<profileExposes, gateDecision, entryChecked, dispatched,
                    sideEffect>>

EvaluateGate ==
    \* Dispatch entry re-evaluates the PolicyGate on its own. The decision
    \* does not read profileExposes: the profile is a view, not a boundary.
    /\ ~entryChecked
    /\ IF capabilityGranted
        THEN gateDecision' \in {"Allow", "Confirm"}
        ELSE gateDecision' = "Deny"
    /\ entryChecked' = TRUE
    /\ UNCHANGED <<profileExposes, capabilityGranted, dispatched, sideEffect>>

Dispatch ==
    \* Only the entry gate's Allow decision may accept a side-effecting run.
    \* A hidden (non-exposed) tool is blocked even before the gate.
    /\ entryChecked
    /\ gateDecision = "Allow"
    /\ profileExposes
    /\ ~dispatched
    /\ dispatched' = TRUE
    /\ sideEffect' = TRUE
    /\ UNCHANGED <<profileExposes, gateDecision, capabilityGranted,
                    entryChecked>>

Next ==
    \/ ResolveProfile
    \/ SetGrantedCapability
    \/ EvaluateGate
    \/ Dispatch

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ profileExposes \in BOOLEAN
    /\ gateDecision \in Decisions
    /\ capabilityGranted \in BOOLEAN
    /\ entryChecked \in BOOLEAN
    /\ dispatched \in BOOLEAN
    /\ sideEffect \in BOOLEAN

DispatchRequiresEntryCheck == dispatched => entryChecked

DispatchRequiresAllow == dispatched => gateDecision = "Allow"

DispatchRequiresExposure == dispatched => profileExposes

SideEffectRequiresDispatch == sideEffect => dispatched

NonAllowBlocksDispatch ==
    gateDecision \in {"Confirm", "Deny"} => ~ENABLED Dispatch

HiddenToolBlocked == ~profileExposes => ~ENABLED Dispatch

UndecidedBlocksDispatch == gateDecision = "Undecided" => ~ENABLED Dispatch

=================================================================
