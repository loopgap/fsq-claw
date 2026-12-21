-------------------- MODULE GovernanceFingerprint --------------------
EXTENDS TLC, Naturals, FiniteSets

\* Advisory model (B14.3, spec 13.9.1). Bounded abstraction, not a proof of
\* the host approval workflow or §8.3 approval records.
\*
\* Real cases this model captures:
\*
\* 1. PROPOSAL / FINGERPRINT BINDING. An in-process native package may be
\*    activated only against an explicit proposal whose fingerprint matches
\*    the approved binary hash. Approval binds proposal_id +
\*    approved_fingerprint + monotonic restart_epoch
\*    (capabilities.rs:48-54 InProcessGovernanceApproval).
\*    Anchor: crates/claw-runtime/src/capabilities.rs:48-54.
\*
\* 2. FINGERPRINT MISMATCH REJECTS. A changed fingerprint (rebuild, tamper,
\*    mismatched package) invalidates the approval; it must not grant
\*    access. Anchor: capabilities.rs:208 InvalidPluginHash, :222;
\*    validate_package fail-closed.
\*
\* 3. PROTECTED CORE NEVER GRANTED. A proposal that requests a protected
\*    core component (RuntimeController/Facade/ExecutionKernel/PolicyGate/
\*    GraphRunner/CheckpointStore/AuditChain/RecoveryManager/EventLedger/
\*    ConfigStore) is rejected regardless of approval. Plugins register
\*    only into the host ToolRegistry and may not hold these components.
\*    Anchor: capabilities.rs:18-29 ProtectedCoreComponent, :338
\*    ProtectedCoreRequested; AGENTS.md plugin boundary invariant.
\*
\* 4. DUAL / EXPLICIT APPROVAL. A grant requires a named reviewer (non-
\*    empty) and a fresh restart epoch; an approval observed before a
\*    restart is stale and cannot activate anything until re-approved.
\*    Anchor: capabilities.rs:52-53 restart_epoch; §8.3 approval scope /
\*    validity window.
\*
\* Fingerprints and reviewers are abstracted to small bounded naturals; 0
\* means "no reviewer yet". Epochs are bounded to MaxEpoch so TLC explores
\* a finite state space.

MaxEpoch == 2

VARIABLES proposalFingerprint, wantsProtectedCore, approvalGranted,
          approvalFingerprint, reviewer, approvalEpoch, currentEpoch

vars == <<proposalFingerprint, wantsProtectedCore, approvalGranted,
          approvalFingerprint, reviewer, approvalEpoch, currentEpoch>>

Init ==
    /\ proposalFingerprint = 0
    /\ wantsProtectedCore = FALSE
    /\ approvalGranted = FALSE
    /\ approvalFingerprint = 0
    /\ reviewer = 0
    /\ approvalEpoch = 0
    /\ currentEpoch = 0

SubmitProposal ==
    \* A proposal declares its binary fingerprint and whether it asks for a
    \* protected core component.
    /\ proposalFingerprint' \in 1..3
    /\ wantsProtectedCore' \in BOOLEAN
    /\ approvalGranted' = FALSE
    /\ UNCHANGED <<approvalFingerprint, reviewer, approvalEpoch, currentEpoch>>

ApproveProposal ==
    \* Named reviewer signs the proposal; approval binds the exact
    \* fingerprint and the current restart epoch. Protected-core requests
    \* are rejected at this gate.
    /\ ~wantsProtectedCore
    /\ reviewer' \in 1..2
    /\ approvalFingerprint' = proposalFingerprint
    /\ approvalEpoch' = currentEpoch
    /\ approvalGranted' = TRUE
    /\ UNCHANGED <<proposalFingerprint, wantsProtectedCore, currentEpoch>>

RejectProtectedCore ==
    \* Protected core can never be granted, even with a reviewer signature.
    /\ wantsProtectedCore
    /\ approvalGranted' = FALSE
    /\ UNCHANGED <<proposalFingerprint, wantsProtectedCore, approvalFingerprint,
                    reviewer, approvalEpoch, currentEpoch>>

RejectFingerprintMismatch ==
    \* Stale or tampered fingerprint does not match the proposal: reject.
    /\ approvalFingerprint # proposalFingerprint
    /\ approvalGranted' = FALSE
    /\ UNCHANGED <<proposalFingerprint, wantsProtectedCore, approvalFingerprint,
                    reviewer, approvalEpoch, currentEpoch>>

RestartEpochAdvance ==
    \* A host restart advances the monotonic epoch (bounded); the prior
    \* approval is stale until re-approved against the new epoch.
    /\ currentEpoch < MaxEpoch
    /\ currentEpoch' = currentEpoch + 1
    /\ approvalGranted' = FALSE
    /\ UNCHANGED <<proposalFingerprint, wantsProtectedCore, approvalFingerprint,
                    reviewer, approvalEpoch>>

Next ==
    \/ SubmitProposal
    \/ ApproveProposal
    \/ RejectProtectedCore
    \/ RejectFingerprintMismatch
    \/ RestartEpochAdvance

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ proposalFingerprint \in 0..3
    /\ wantsProtectedCore \in BOOLEAN
    /\ approvalGranted \in BOOLEAN
    /\ approvalFingerprint \in 0..3
    /\ reviewer \in 0..2
    /\ approvalEpoch \in 0..MaxEpoch
    /\ currentEpoch \in 0..MaxEpoch

ApprovalBindsFingerprint ==
    approvalGranted => approvalFingerprint = proposalFingerprint

ProtectedCoreNeverApproved ==
    wantsProtectedCore => ~approvalGranted

ApprovalEpochFresh ==
    approvalGranted => approvalEpoch = currentEpoch

ApprovalNeedsReviewer ==
    approvalGranted => reviewer > 0

StaleEpochInvalid ==
    approvalEpoch < currentEpoch => ~approvalGranted

MismatchCannotGrant ==
    approvalFingerprint # proposalFingerprint => ~approvalGranted

=================================================================
