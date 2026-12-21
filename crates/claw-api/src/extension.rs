//! Host↔extension contract types (domain-agnostic).
//!
//! The extension crate owns the concrete tools and socket protocol; the host
//! runtime assembles them through the traits declared here. The extension
//! never depends on the runtime or on `claw-tools`, and must not hold a
//! protected core component (`RuntimeController`, policy gate, graph runner,
//! checkpoint, audit, recovery, event ledger, configuration store).

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;

use crate::budget::TaskBudget;
use crate::{ClawError, Result, Tool, ToolExecutionContext};

/// A registration conflict with an already-registered tool name.
///
/// Sunk to the API so the host registry and extensions share one error
/// vocabulary without creating an API → `claw-tools` reverse dependency.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ToolRegistrationError {
    #[error("tool '{name}' is already registered by {existing_source}")]
    Duplicate {
        name: String,
        existing_source: String,
    },
    #[error("extension tool registration rejected before policy engagement")]
    PolicyNotEngaged,
}

/// Original motion scope resolved by the trusted host, never from tool-supplied
/// owner fields.
///
/// Carries only API-level values: the authenticated owner identity, the
/// snapshot fingerprint, and the original task budget.
pub struct MotionScope {
    owner: Arc<dyn Send + Sync>,
    snapshot_fingerprint: String,
    budget: TaskBudget,
}

impl MotionScope {
    /// Bind an admitted action to the original authenticated host scope.
    #[must_use]
    pub fn new(
        owner: Arc<dyn Send + Sync>,
        snapshot_fingerprint: String,
        budget: TaskBudget,
    ) -> Self {
        Self {
            owner,
            snapshot_fingerprint,
            budget,
        }
    }

    /// Check the original budget is still live for the given phase.
    pub fn check_live(&self, phase: crate::budget::BudgetPhase) -> Result<()> {
        if self.budget.is_cancelled() || self.budget.remaining(phase).is_zero() {
            return Err(ClawError::ResourceLimit(
                "original motion scope expired or cancelled".into(),
            ));
        }
        Ok(())
    }

    /// Two scopes share an owner only when the identity pointers match and the
    /// snapshot fingerprint is identical.
    pub fn same_owner(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.owner, &other.owner)
            && self.snapshot_fingerprint == other.snapshot_fingerprint
    }

    /// Immutable snapshot fingerprint carried by the original admitted action.
    #[must_use]
    pub fn snapshot_fingerprint(&self) -> &str {
        &self.snapshot_fingerprint
    }

    /// Immutable original task budget carried by the admitted action.
    #[must_use]
    pub fn budget(&self) -> &TaskBudget {
        &self.budget
    }
}

/// Deferred host wiring, checked against the original durable facade control.
#[async_trait::async_trait]
pub trait MotionScopeResolver: Send + Sync {
    /// Resolve the exact admitted action; failure must happen before socket I/O.
    async fn resolve_motion_scope(
        &self,
        context: &ToolExecutionContext,
        arguments: &Value,
    ) -> Result<MotionScope>;
}

/// Dedicated daemon channel an extension asks a socket path for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    /// Operator socket serving the health verdict.
    Health,
    /// Dedicated agent listener serving the motion channel.
    Agent,
}

/// Host-selected daemon sockets, populated before extension installation.
#[derive(Clone, Debug, Default)]
pub struct ExtensionSockets {
    /// Operator socket serving the health verdict.
    pub health: Option<PathBuf>,
    /// Dedicated agent listener serving the motion channel.
    pub agent: Option<PathBuf>,
}

/// Self-reported extension manifest, carried as erased JSON so the host never
/// depends on the concrete manifest type.
pub type ExtensionManifest = Value;

/// The host side presented to an extension during installation.
///
/// Implementations live in the trusted runtime; the extension only registers
/// tools, resolves channel sockets, and reads the host-provided scope resolver.
pub trait ExtensionHost: Send + Sync {
    /// Register a tool with the given provenance.
    ///
    /// Rejects a second registration under an already-used name; the builtin
    /// lane is never silently overridden by an extension.
    fn register_tool(
        &self,
        tool: Arc<dyn Tool>,
        provenance: &str,
    ) -> std::result::Result<(), ToolRegistrationError>;

    /// Resolve the host-selected socket path for a channel, if any.
    fn socket_path(&self, channel: Channel) -> Option<PathBuf>;

    /// Read the trusted host's original scope resolver. The host owns the
    /// resolver; the extension binds it into the motion tool before dispatch.
    fn scope_resolver(&self) -> Arc<dyn MotionScopeResolver>;

    /// Immutable runtime snapshot fingerprint supplied to the host assembly.
    fn snapshot_fingerprint(&self) -> &str;
}

/// Tools installed by an extension on the host.
pub struct ExtensionInstall {
    /// Self-reported manifest; the extension never probes the device for it.
    pub manifest: ExtensionManifest,
    /// Registered tools exposed to the policy gate and executor.
    pub tools: Vec<Arc<dyn Tool>>,
    /// Opaque motion reservation entry, present only when the agent socket
    /// installed a motion tool. The host retains this reservation trait, not
    /// the concrete extension tool.
    pub motion: Option<Arc<dyn MotionReservation>>,
}

/// Opaque reservation entry the motion tool exposes through the install result.
///
/// The host calls it at admission without retaining the concrete extension
/// tool type. Concrete reservation machinery lives in the extension.
pub trait MotionReservation: Send + Sync {
    /// Name of the registered motion tool this reservation backs. The host
    /// matches original durable actions against this name instead of
    /// hardcoding a domain tool name.
    fn motion_tool_name(&self) -> &str;

    /// Reserve a fresh authenticated stop without socket I/O, before durable
    /// preparation.
    ///
    /// Returns `Ok(None)` when no live motion authority is connected; the host
    /// must not invent health or motion availability. Rejects expired,
    /// mismatched, or already reserved original motion authority.
    fn reserve_stop_handoff(
        &self,
        scope: MotionScope,
        context: ToolExecutionContext,
    ) -> Result<Option<Arc<dyn ExtensionStopHandle>>>;
}

/// Generic extension contract assembled by the trusted host.
pub trait Extension: Send + Sync {
    /// Self-reported manifest; must not probe or change the device.
    fn manifest(&self) -> &ExtensionManifest;

    /// Install the extension's tools through the host.
    ///
    /// # Errors
    /// Returns a host or registration error; the extension must not fabricate
    /// health or motion availability when a socket is not connected.
    fn install(
        &self,
        host: &dyn ExtensionHost,
        sockets: &ExtensionSockets,
    ) -> Result<ExtensionInstall>;
}

/// Opaque handle the host retains for a reserved stop admission.
///
/// The host never constructs the underlying reservation; it only keeps the
/// handle for the duration of the admitted request and drops it to release
/// any authority. Concrete reservation machinery lives in the extension.
#[async_trait::async_trait]
pub trait ExtensionStopHandle: Send + Sync + std::fmt::Debug {
    /// Drop authority on drop; callers may also revoke explicitly.
    fn revoke(&self);

    /// Resolve once the reservation's absolute deadline expires or its live
    /// authority is lost. The host driver revokes and settles the awaited
    /// future after this returns.
    async fn wait_revoked(&self);
}
