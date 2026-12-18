--------------------- MODULE ActivationDiagnostics ---------------------
EXTENDS FiniteSets, Sequences, TLC

CONSTANTS Features, RequestUniverse, Available, OptionalWithFallback,
          Requires, Conflicts

ASSUME
    /\ Features \subseteq RequestUniverse
    /\ Available \subseteq Features
    /\ OptionalWithFallback \subseteq Features
    /\ Requires \subseteq {a \o "->" \o b : a \in Features, b \in Features}
    /\ Conflicts \subseteq {a \o "->" \o b : a \in Features, b \in Features}
    /\ \A a, b \in Features :
        ((a \o "->" \o b) \in Conflicts) <=> ((b \o "->" \o a) \in Conflicts)

VARIABLES selected, accepted, submitted

vars == <<selected, accepted, submitted>>
EmptyErrors == <<{}, {}, {}, {}>>

UnknownRequests == selected \ Features
MissingDependencies ==
    {<<a, b>> \in {<<x, y>> : x \in Features, y \in Features} :
        a \in selected /\ b \notin selected /\ (a \o "->" \o b) \in Requires}
SelectedConflicts ==
    {<<a, b>> \in {<<x, y>> : x \in Features, y \in Features} :
        a \in selected /\ b \in selected /\ (a \o "->" \o b) \in Conflicts}
UnavailableRequired ==
    {feature \in selected :
        feature \in Features
        /\ feature \notin Available
        /\ feature \notin OptionalWithFallback}

HardErrors ==
    <<UnknownRequests, MissingDependencies, SelectedConflicts, UnavailableRequired>>
Warnings ==
    {feature \in selected :
        feature \in OptionalWithFallback
        /\ feature \notin Available}
CanActivate == HardErrors = EmptyErrors

Init ==
    /\ selected = {}
    /\ accepted = FALSE
    /\ submitted = FALSE

Choose(nextSelection) ==
    /\ nextSelection \in SUBSET RequestUniverse
    /\ selected' = nextSelection
    /\ accepted' = FALSE
    /\ submitted' = FALSE

Activate ==
    /\ ~submitted
    /\ CanActivate
    /\ accepted' = TRUE
    /\ submitted' = TRUE
    /\ UNCHANGED selected

Reject ==
    /\ ~submitted
    /\ ~CanActivate
    /\ accepted' = FALSE
    /\ submitted' = TRUE
    /\ UNCHANGED selected

Next ==
    \E nextSelection \in SUBSET RequestUniverse : Choose(nextSelection)
    \/ Activate
    \/ Reject

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ selected \subseteq RequestUniverse
    /\ accepted \in BOOLEAN
    /\ submitted \in BOOLEAN

AcceptedOnlyWithoutHardErrors == accepted => CanActivate
RejectedWhenHardErrorsExist == submitted /\ ~CanActivate => ~accepted
HardErrorsBlockActivation == ~CanActivate => ~ENABLED Activate
WarningsDoNotBlockActivation ==
    ~submitted /\ CanActivate /\ Warnings # {} => ENABLED Activate

=============================================================================
