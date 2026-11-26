//! Tool registry, policy gate, and structured dispatch.

use crate::audit::{AuditEntry, AuditLogger, hash_input};
use crate::file::PathSandbox;
use claw_api::budget::{BudgetPhase, ResourceLimits, TaskBudget, WorkReservation};
use claw_api::{
    ClawError, ExecutionRequest, ExecutionResult, ExecutionState, PolicyDecision, Tool,
    ToolExecutionContext, ToolLimits, ToolLocalWorkLifetime, ToolMetrics, ToolOutput,
    ToolPolicyHint, ToolRisk, ToolSemantics,
};
use claw_config::{Config, SecurityConfig};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;

struct StandaloneWait {
    work: Option<WorkReservation>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for StandaloneWait {
    fn drop(&mut self) {
        if let Some(work) = &self.work {
            self.cancelled.store(true, Ordering::Release);
            work.mark_retained();
        }
    }
}

/// Execution context made available to tool dispatch.
#[derive(Debug, Clone)]
pub struct ToolContext {
    pub trace_id: String,
    pub cwd: PathBuf,
    pub limits: ToolLimits,
    pub confirmed: bool,
}

/// Hash the exact action identity that is about to cross the tool boundary.
///
/// The registry sees the host-frozen [`ExecutionRequest`], so this includes
/// the tool name, action kind, action id and arguments without exposing any of
/// them to audit output. Device adapters use the resulting bounded digest in
/// their command envelope; they must not substitute a trace id or a model
/// argument for it.
fn action_fingerprint(action: &claw_api::Action) -> String {
    let canonical = serde_json::json!({
        "action_id": action.id.as_str(),
        "tool_name": action.name.as_str(),
        "action_kind": &action.kind,
        "summary": &action.summary,
        "arguments": &action.arguments,
    });
    hash_input(&canonical.to_string())
}

/// Runtime profile used to assemble default tool sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolProfile {
    PcAgent,
    EmbeddedAgent,
}

impl ToolProfile {
    /// Capabilities granted to the profile before optional hardware tools are added.
    #[must_use]
    pub const fn capabilities(self) -> &'static [&'static str] {
        match self {
            Self::PcAgent => &["file-read", "file-write", "shell", "network"],
            Self::EmbeddedAgent => &["file-read"],
        }
    }
}

/// Metadata for presenting a tool without owning its executable instance.
#[derive(Debug, Clone)]
pub struct ToolDescriptor {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub category: String,
    pub requires_confirmation: bool,
    /// Registration source, such as `builtin`, `skill`, or `mcp:<server>`.
    pub source: String,
    /// Capability requirements captured when the tool was registered.
    pub required_capabilities: Vec<String>,
    /// Side-effect properties used by durable execution and retry policy.
    pub semantics: ToolSemantics,
}

/// A registration request conflicted with an existing tool name.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ToolRegistrationError {
    #[error("tool '{name}' is already registered by {existing_source}")]
    Duplicate {
        name: String,
        existing_source: String,
    },
}

#[derive(Clone)]
struct RegisteredTool {
    tool: Arc<dyn Tool>,
    descriptor: ToolDescriptor,
}

/// An invocation view issued by this registry's original registered executor.
#[derive(Clone)]
pub struct PreparedTool {
    issuer: Arc<()>,
    original: Arc<dyn Tool>,
    selected: Arc<dyn Tool>,
}

impl PreparedTool {
    /// Read the immutable invocation contract without replacing its registration.
    #[must_use]
    pub fn tool(&self) -> &Arc<dyn Tool> {
        &self.selected
    }
}

/// Policy mode for tool authorization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyMode {
    WhitelistAuto,
    ManualConfirm,
    ReadOnly,
}

/// Central policy gate for all tools.
#[derive(Debug, Clone)]
pub struct PolicyGate {
    mode: PolicyMode,
    security: SecurityConfig,
    allowed_domains: Vec<String>,
    #[cfg(feature = "network")]
    allowed_methods: Vec<String>,
    default_limits: ToolLimits,
    granted_capabilities: BTreeSet<String>,
}

impl PolicyGate {
    /// Hash the effective policy, including host-granted capabilities and overrides.
    ///
    /// # Errors
    /// Returns an error when a policy path cannot be encoded without loss.
    pub fn fingerprint(&self) -> claw_api::Result<String> {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        serde_json::to_writer(
            &mut hash,
            &(
                &self.security,
                format!("{:?}", self.mode),
                self.default_limits,
                &self.granted_capabilities,
            ),
        )
        .map_err(|error| {
            ClawError::Config(format!("policy identity cannot be encoded: {error}"))
        })?;
        Ok(format!("{:x}", hash.finalize()))
    }
    /// Create a policy gate from full configuration.
    #[must_use]
    pub fn from_config(config: &Config) -> Self {
        Self::from_security(config.security.clone())
            .with_limits(ToolLimits {
                timeout_ms: config.tools.default_timeout_ms,
                max_output_bytes: config.tools.max_output_bytes,
                max_concurrency: config.tools.max_concurrency,
            })
            .with_capabilities(ToolProfile::PcAgent.capabilities().iter().copied())
    }

    /// Create a policy gate from security configuration.
    #[must_use]
    pub fn from_security(security: SecurityConfig) -> Self {
        let mode = match security.policy_mode.as_str() {
            "manual_confirm" => PolicyMode::ManualConfirm,
            "read_only" => PolicyMode::ReadOnly,
            _ => PolicyMode::WhitelistAuto,
        };
        let allowed_domains = security.allowed_domains.clone();
        #[cfg(feature = "network")]
        let allowed_methods = security
            .allowed_methods
            .iter()
            .map(|method| method.to_uppercase())
            .collect();

        Self {
            mode,
            security,
            allowed_domains,
            #[cfg(feature = "network")]
            allowed_methods,
            default_limits: ToolLimits::default(),
            granted_capabilities: BTreeSet::new(),
        }
    }

    /// Create a policy gate with explicit mode.
    #[must_use]
    pub fn with_mode(mut self, mode: PolicyMode) -> Self {
        self.mode = mode;
        self
    }

    /// Add allowed network domains.
    #[must_use]
    pub fn with_allowed_domains(mut self, domains: Vec<String>) -> Self {
        self.allowed_domains = domains;
        self
    }

    /// Set default tool limits.
    #[must_use]
    pub fn with_limits(mut self, limits: ToolLimits) -> Self {
        self.default_limits = limits;
        self
    }

    /// Replace the capabilities granted to this policy gate.
    #[must_use]
    pub fn with_capabilities<I, S>(mut self, capabilities: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.granted_capabilities = capabilities.into_iter().map(Into::into).collect();
        self
    }

    /// Default limits applied by this policy.
    #[must_use]
    pub fn default_limits(&self) -> ToolLimits {
        self.default_limits
    }

    /// Evaluate whether a tool invocation may run.
    ///
    /// All `Deny` decisions are logged at `warn` level for audit.
    #[must_use]
    pub fn evaluate(&self, tool: &dyn Tool, arguments: &Value) -> PolicyDecision {
        let decision = self.evaluate_inner(tool, arguments);

        if let PolicyDecision::Deny { ref reason } = decision {
            tracing::warn!(
                tool = tool.name(),
                hint = ?tool.policy_hint(),
                reason = reason.as_str(),
                "[PolicyGate] tool invocation denied"
            );
        }

        decision
    }

    fn evaluate_inner(&self, tool: &dyn Tool, arguments: &Value) -> PolicyDecision {
        if let Err(error) = tool.validate_arguments(arguments) {
            return PolicyDecision::Deny {
                reason: error.to_string(),
            };
        }
        if let Some(capability) = tool
            .required_capability_names_for(arguments)
            .into_iter()
            .find(|capability| !self.granted_capabilities.contains(capability))
        {
            return PolicyDecision::Deny {
                reason: format!(
                    "tool '{}' requires ungranted capability '{capability}'",
                    tool.name()
                ),
            };
        }

        let risk = tool.classify(arguments);

        if let Some(decision) = self.evaluate_by_hint(tool, arguments, risk) {
            return decision;
        }

        if tool.requires_confirmation() {
            return match self.mode {
                PolicyMode::ReadOnly => PolicyDecision::Deny {
                    reason: format!(
                        "tool '{}' requires confirmation and is disabled in read-only mode",
                        tool.name()
                    ),
                },
                PolicyMode::ManualConfirm | PolicyMode::WhitelistAuto => PolicyDecision::Confirm {
                    reason: format!("tool '{}' requires confirmation", tool.name()),
                },
            };
        }

        match self.mode {
            PolicyMode::ReadOnly => {
                if matches!(risk, ToolRisk::Low) {
                    PolicyDecision::Allow
                } else {
                    PolicyDecision::Deny {
                        reason: format!("tool '{}' is not allowed in read-only mode", tool.name()),
                    }
                }
            }
            PolicyMode::ManualConfirm => {
                if matches!(risk, ToolRisk::Low) {
                    PolicyDecision::Allow
                } else {
                    PolicyDecision::Confirm {
                        reason: format!("tool '{}' requires confirmation", tool.name()),
                    }
                }
            }
            PolicyMode::WhitelistAuto => match risk {
                ToolRisk::Low => PolicyDecision::Allow,
                ToolRisk::Medium | ToolRisk::High => PolicyDecision::Confirm {
                    reason: format!(
                        "tool '{}' is not whitelisted for automatic execution",
                        tool.name()
                    ),
                },
                ToolRisk::Critical => PolicyDecision::Deny {
                    reason: format!("tool '{}' is classified as critical risk", tool.name()),
                },
            },
        }
    }

    fn evaluate_by_hint(
        &self,
        tool: &dyn Tool,
        arguments: &Value,
        risk: ToolRisk,
    ) -> Option<PolicyDecision> {
        match tool.policy_hint() {
            ToolPolicyHint::Default => None,
            ToolPolicyHint::Command => Some(self.evaluate_command(arguments, risk)),
            ToolPolicyHint::File => Some(self.evaluate_file(arguments, risk)),
            #[cfg(feature = "network")]
            ToolPolicyHint::Fetch => Some(self.evaluate_fetch(arguments, risk)),
            #[cfg(not(feature = "network"))]
            ToolPolicyHint::Fetch => None,
            ToolPolicyHint::SearchPath => Some(self.evaluate_search_path(arguments)),
            ToolPolicyHint::Device => Some(self.evaluate_device(tool, arguments, risk)),
        }
    }

    fn evaluate_command(&self, arguments: &Value, risk: ToolRisk) -> PolicyDecision {
        let Some(command) = arguments.get("command").and_then(Value::as_str) else {
            return PolicyDecision::Deny {
                reason: "missing command".to_string(),
            };
        };

        if let Some(blocked) = self
            .security
            .blocked_commands
            .iter()
            .find(|blocked| command.contains(blocked.as_str()))
        {
            return PolicyDecision::Deny {
                reason: format!("command matches blocked pattern '{blocked}'"),
            };
        }

        let command_name = command.split_whitespace().next().unwrap_or_default();
        let explicitly_allowed = self
            .security
            .allowed_commands
            .iter()
            .any(|allowed| allowed == command_name || allowed == command);

        match self.mode {
            PolicyMode::ReadOnly => PolicyDecision::Deny {
                reason: "shell execution is disabled in read-only mode".to_string(),
            },
            PolicyMode::ManualConfirm => PolicyDecision::Confirm {
                reason: format!("command '{command_name}' requires confirmation"),
            },
            PolicyMode::WhitelistAuto if explicitly_allowed && risk <= ToolRisk::High => {
                PolicyDecision::Allow
            }
            PolicyMode::WhitelistAuto => PolicyDecision::Confirm {
                reason: format!("command '{command_name}' is not in allowed_commands"),
            },
        }
    }

    fn evaluate_file(&self, arguments: &Value, risk: ToolRisk) -> PolicyDecision {
        let Some(path) = arguments.get("path").and_then(Value::as_str) else {
            return PolicyDecision::Deny {
                reason: "missing file path".to_string(),
            };
        };

        // Path traversal guard: reject any path containing ".." components
        // before any allowlist/blocklist check. This prevents attackers from
        // bypassing path boundaries with encoded or nested traversal sequences.
        if has_path_traversal(path) {
            return PolicyDecision::Deny {
                reason: format!("path traversal detected: '{path}' contains '..'"),
            };
        }

        if self.path_blocked(path) {
            return PolicyDecision::Deny {
                reason: format!("path '{path}' is blocked"),
            };
        }

        let action = arguments
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("read");
        if !matches!(action, "read" | "write" | "edit") {
            return PolicyDecision::Deny {
                reason: format!("unknown file action '{action}'"),
            };
        }

        if matches!(self.mode, PolicyMode::ReadOnly) && action != "read" {
            return PolicyDecision::Deny {
                reason: format!("file action '{action}' is disabled in read-only mode"),
            };
        }

        if !self.path_allowed(path) {
            return PolicyDecision::Confirm {
                reason: format!("path '{path}' is outside allowed_paths"),
            };
        }

        if matches!(risk, ToolRisk::High | ToolRisk::Critical) && action != "read" {
            PolicyDecision::Confirm {
                reason: format!("file action '{action}' requires confirmation"),
            }
        } else {
            PolicyDecision::Allow
        }
    }

    #[cfg(feature = "network")]
    fn evaluate_fetch(&self, arguments: &Value, risk: ToolRisk) -> PolicyDecision {
        let Some(url) = arguments.get("url").and_then(Value::as_str) else {
            return PolicyDecision::Deny {
                reason: "missing url".to_string(),
            };
        };

        let method = arguments
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("GET")
            .to_uppercase();

        if !self.allowed_methods.iter().any(|m| m == &method) {
            return PolicyDecision::Confirm {
                reason: format!("HTTP method '{method}' requires confirmation"),
            };
        }

        let Some(host) = reqwest::Url::parse(url)
            .ok()
            .and_then(|url| url.host_str().map(ToString::to_string))
        else {
            return PolicyDecision::Deny {
                reason: format!("invalid url '{url}'"),
            };
        };

        if is_private_or_local_host(&host) {
            return PolicyDecision::Confirm {
                reason: format!("url host '{host}' is private or local"),
            };
        }

        if !self.allowed_domains.is_empty()
            && !self
                .allowed_domains
                .iter()
                .any(|allowed| host == *allowed || host.ends_with(&format!(".{allowed}")))
        {
            return PolicyDecision::Confirm {
                reason: format!("domain '{host}' is not in allowed_domains"),
            };
        }

        if matches!(risk, ToolRisk::Critical) {
            PolicyDecision::Deny {
                reason: "fetch request is critical risk".to_string(),
            }
        } else {
            PolicyDecision::Allow
        }
    }

    fn evaluate_search_path(&self, arguments: &Value) -> PolicyDecision {
        let path = arguments.get("path").and_then(Value::as_str).unwrap_or(".");

        if has_path_traversal(path) {
            PolicyDecision::Deny {
                reason: format!("path traversal detected: '{path}' contains '..'"),
            }
        } else if self.path_blocked(path) {
            PolicyDecision::Deny {
                reason: format!("path '{path}' is blocked"),
            }
        } else if !self.path_allowed(path) {
            PolicyDecision::Confirm {
                reason: format!("path '{path}' is outside allowed_paths"),
            }
        } else {
            PolicyDecision::Allow
        }
    }

    /// Device policy: read access and explicitly declared fail-safe commands can
    /// operate in `ReadOnly`; every other write remains denied.
    fn evaluate_device(
        &self,
        tool: &dyn Tool,
        arguments: &Value,
        risk: ToolRisk,
    ) -> PolicyDecision {
        let device = arguments
            .get("device")
            .or_else(|| arguments.get("path"))
            .and_then(Value::as_str)
            .unwrap_or("<unknown>");

        if matches!(self.mode, PolicyMode::ReadOnly) {
            let semantics = tool.semantics_for(arguments);
            if semantics.safety_action {
                return PolicyDecision::Allow;
            }
            if semantics.read_only && matches!(risk, ToolRisk::Low) {
                return PolicyDecision::Allow;
            }
            return PolicyDecision::Deny {
                reason: format!("device operation on '{device}' denied in read-only mode"),
            };
        }

        match risk {
            ToolRisk::Low => PolicyDecision::Allow,
            ToolRisk::Medium | ToolRisk::High => PolicyDecision::Confirm {
                reason: format!("device write to '{device}' requires confirmation"),
            },
            ToolRisk::Critical => PolicyDecision::Deny {
                reason: format!("device write to '{device}' is critical risk"),
            },
        }
    }

    fn path_allowed(&self, path: &str) -> bool {
        if self.security.allowed_paths.is_empty() {
            return true;
        }

        let candidate = normalize_path(path);
        self.security
            .allowed_paths
            .iter()
            .map(|path| normalize_path(&path.display().to_string()))
            .any(|allowed| candidate.starts_with(&allowed))
    }

    fn path_blocked(&self, path: &str) -> bool {
        let candidate = normalize_path(path);
        self.security
            .blocked_paths
            .iter()
            .map(|path| normalize_path(&path.display().to_string()))
            .any(|blocked| candidate.starts_with(&blocked))
    }
}

impl Default for PolicyGate {
    fn default() -> Self {
        Self::from_config(&Config::default())
    }
}

/// Registry of executable tools.
///
/// # Security
///
/// When an `AuditLogger` is set (via `with_audit_logger`), every tool
/// dispatch is recorded as an `AuditEntry`. The entry stores only a hash
/// of the arguments, never the raw content, to prevent leaking secrets
/// (API keys, passwords) into audit logs.
#[derive(Clone)]
pub struct ToolRegistry {
    execution_issuer: Arc<()>,
    tools: HashMap<String, RegisteredTool>,
    audit_logger: Option<Arc<AuditLogger>>,
    standalone_slots: Arc<tokio::sync::Semaphore>,
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolRegistry {
    /// Issue a handle to this registry's original immutable registration.
    pub fn registered_tool(&self, name: &str) -> claw_api::Result<PreparedTool> {
        let original = self
            .get(name)
            .ok_or_else(|| ClawError::Tool(format!("tool '{name}' not found")))?;
        Ok(PreparedTool {
            issuer: self.execution_issuer.clone(),
            selected: original.clone(),
            original,
        })
    }
    /// Select the original registered tool, or its trusted skill execution snapshot.
    pub async fn prepare_tool(
        &self,
        request: &ExecutionRequest,
        run_id: Option<&str>,
    ) -> claw_api::Result<PreparedTool> {
        let original = self
            .get(&request.action.name)
            .ok_or_else(|| ClawError::Tool(format!("tool '{}' not found", request.action.name)))?;
        let selected = if request.action.name == "skill_run"
            && self.registration_source("skill_run") == Some("builtin")
        {
            original
                .execution_snapshot(
                    &request.action.arguments,
                    &self.execution_context(request, run_id),
                )
                .await?
                .unwrap_or_else(|| original.clone())
        } else {
            original.clone()
        };
        if selected.name() != original.name() {
            return Err(ClawError::PermissionDenied(
                "execution snapshot changed its registered identity".into(),
            ));
        }
        Ok(PreparedTool {
            issuer: self.execution_issuer.clone(),
            original,
            selected,
        })
    }
    /// Hash the registered contracts and host resource bindings without copying the catalog.
    ///
    /// # Errors
    /// Returns an error when registered metadata cannot be encoded without loss.
    pub fn fingerprint(&self) -> claw_api::Result<String> {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        for name in self.names() {
            let registered = self
                .tools
                .get(&name)
                .ok_or_else(|| ClawError::Tool("registered tool disappeared".into()))?;
            let descriptor = &registered.descriptor;
            let tool = &registered.tool;
            let contract = (
                &descriptor.name,
                &descriptor.description,
                &descriptor.parameters,
                &descriptor.category,
                descriptor.requires_confirmation,
                &descriptor.source,
                &descriptor.required_capabilities,
                descriptor.semantics,
                format!("{:?}", tool.policy_hint()),
                tool.physical_resource(),
                tool.recovery_capabilities_for(&serde_json::json!({})),
                tool.limits(),
            );
            serde_json::to_writer(&mut hash, &contract).map_err(|error| {
                ClawError::Config(format!("tool contract cannot be encoded: {error}"))
            })?;
        }
        Ok(format!("{:x}", hash.finalize()))
    }
    /// Create an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            execution_issuer: Arc::new(()),
            tools: HashMap::new(),
            audit_logger: None,
            standalone_slots: Arc::new(tokio::sync::Semaphore::new(8)),
        }
    }

    /// Create a registry from tool instances.
    ///
    /// Duplicate tool names keep the first registration and report the
    /// collision; the process is never aborted. Callers that must react to a
    /// collision use [`ToolRegistry::register_arc`] directly and handle
    /// [`ToolRegistrationError::Duplicate`].
    #[must_use]
    pub fn with_tools(tools: Vec<Arc<dyn Tool>>) -> Self {
        let mut registry = Self::new();
        for tool in tools {
            if let Err(error) = registry.register_arc(tool) {
                tracing::error!(
                    %error,
                    "tool registration skipped; the tool is unavailable in this registry"
                );
            }
        }
        registry
    }

    /// Attach an audit logger to this registry.
    ///
    /// All subsequent `dispatch()` calls will be audit-logged.
    #[must_use]
    pub fn with_audit_logger(mut self, logger: Arc<AuditLogger>) -> Self {
        self.audit_logger = Some(logger);
        self
    }

    /// Register one boxed tool.
    pub fn register<T>(&mut self, tool: T) -> Result<(), ToolRegistrationError>
    where
        T: Tool + 'static,
    {
        self.register_arc(Arc::new(tool))
    }

    /// Register one shared tool.
    pub fn register_arc(&mut self, tool: Arc<dyn Tool>) -> Result<(), ToolRegistrationError> {
        self.register_arc_with_source(tool, "builtin")
    }

    /// Register a tool with an explicit extension source.
    pub fn register_arc_with_source(
        &mut self,
        tool: Arc<dyn Tool>,
        source: impl Into<String>,
    ) -> Result<(), ToolRegistrationError> {
        let name = tool.name().to_string();
        let source = source.into();
        if let Some(existing) = self.tools.get(&name) {
            return Err(ToolRegistrationError::Duplicate {
                name,
                existing_source: existing.descriptor.source.clone(),
            });
        }
        let descriptor = ToolDescriptor {
            name: name.clone(),
            description: tool.description().to_string(),
            parameters: tool.parameters(),
            category: tool.category().to_string(),
            requires_confirmation: tool.requires_confirmation(),
            source,
            required_capabilities: tool
                .required_capabilities()
                .into_iter()
                .map(str::to_string)
                .collect(),
            semantics: tool.semantics(),
        };
        self.tools.insert(name, RegisteredTool { tool, descriptor });
        Ok(())
    }

    /// Return a registered tool by name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools
            .get(name)
            .map(|registered| Arc::clone(&registered.tool))
    }

    /// Return all registered tool names.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.tools.keys().cloned().collect();
        names.sort();
        names
    }

    /// Read the registration origin chosen by the host, without copying the catalog.
    #[must_use]
    pub fn registration_source(&self, name: &str) -> Option<&str> {
        self.tools
            .get(name)
            .map(|registered| registered.descriptor.source.as_str())
    }

    /// Return user-facing metadata for all tools.
    #[must_use]
    pub fn descriptors(&self) -> Vec<ToolDescriptor> {
        let mut descriptors: Vec<ToolDescriptor> = self
            .tools
            .values()
            .map(|registered| registered.descriptor.clone())
            .collect();
        descriptors.sort_by(|a, b| a.name.cmp(&b.name));
        descriptors
    }

    /// Number of tools in the registry.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// Whether the registry is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// Audit a trusted presentation layer rejecting a pending confirmation.
    ///
    /// # Errors
    ///
    /// Returns an error when the attached audit chain cannot be persisted.
    pub fn audit_confirmation_rejected(
        &self,
        request: &ExecutionRequest,
        reason: &str,
    ) -> claw_api::Result<()> {
        let input_hash = hash_input(&request.action.arguments.to_string());
        self.emit_audit(
            &request.action.name,
            "confirmation_rejected",
            &input_hash,
            false,
            0,
            Some(reason),
        )
    }

    /// Record that an operator cancelled a run that was **not** waiting for a
    /// confirmation.
    ///
    /// Cancelling an in-flight or already-uncertain run is not a rejected
    /// confirmation, so it must not borrow that audit event name.
    ///
    /// # Errors
    ///
    /// Returns an error when the attached audit chain cannot be persisted.
    pub fn audit_run_cancelled(
        &self,
        request: &ExecutionRequest,
        reason: &str,
    ) -> claw_api::Result<()> {
        let input_hash = hash_input(&request.action.arguments.to_string());
        self.emit_audit(
            &request.action.name,
            "run_cancelled",
            &input_hash,
            false,
            0,
            Some(reason),
        )
    }

    /// Dispatch an execution request through policy and tool execution.
    pub async fn dispatch(
        &self,
        request: &ExecutionRequest,
        policy: &PolicyGate,
    ) -> ExecutionResult {
        let tool_name = request.action.name.clone();
        let Some(tool) = self.get(&tool_name) else {
            return non_running_result(
                request,
                ExecutionState::Denied,
                PolicyDecision::Deny {
                    reason: format!("tool '{tool_name}' not found"),
                },
                format!("tool '{tool_name}' not found"),
            );
        };

        let decision = policy.evaluate(tool.as_ref(), &request.action.arguments);
        self.dispatch_standalone(request, decision, false, policy, tool)
            .await
    }

    /// Dispatch with a pre-computed policy decision, skipping re-evaluation.
    /// Use when the caller (e.g. `ExecutionKernel`) has already authorized the request.
    pub async fn dispatch_with_decision(
        &self,
        request: &ExecutionRequest,
        decision: PolicyDecision,
        confirmation_granted: bool,
        policy: &PolicyGate,
    ) -> ExecutionResult {
        let tool_name = request.action.name.clone();
        let Some(tool) = self.get(&tool_name) else {
            return non_running_result(
                request,
                ExecutionState::Denied,
                PolicyDecision::Deny {
                    reason: format!("tool '{tool_name}' not found"),
                },
                format!("tool '{tool_name}' not found"),
            );
        };

        self.dispatch_standalone(request, decision, confirmation_granted, policy, tool)
            .await
    }

    async fn dispatch_standalone(
        &self,
        request: &ExecutionRequest,
        decision: PolicyDecision,
        confirmed: bool,
        policy: &PolicyGate,
        tool: Arc<dyn Tool>,
    ) -> ExecutionResult {
        if !decision.is_allowed()
            && !(confirmed && matches!(&decision, PolicyDecision::Confirm { .. }))
        {
            return self
                .dispatch_inner(
                    request, decision, confirmed, policy, &tool, true, None, None, None,
                )
                .await;
        }
        let semantics = tool.semantics_for(&request.action.arguments);
        if !semantics.read_only
            || semantics.external_side_effect
            || !matches!(
                tool.recovery_capabilities_for(&request.action.arguments)
                    .local_work,
                ToolLocalWorkLifetime::FutureOwnsWork
            )
        {
            return self.standalone_denied(
                request,
                "standalone registry only permits declared, nonphysical read-only work",
            );
        }
        let permit = match Arc::clone(&self.standalone_slots).try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => return self.standalone_denied(request, "standalone registry is busy"),
        };
        let budget = match TaskBudget::new(ResourceLimits::default(), Instant::now()) {
            Ok(budget) => budget,
            Err(error) => return self.standalone_denied(request, &error.to_string()),
        };
        if let Err(error) = budget.charge_tool(BudgetPhase::Ordinary) {
            return self.standalone_denied(request, &error.to_string());
        }
        let work = match budget.try_begin_work(BudgetPhase::Ordinary) {
            Ok(work) => work,
            Err(error) => return self.standalone_denied(request, &error.to_string()),
        };
        let limit = std::time::Duration::from_millis(
            merge_limits(policy.default_limits(), tool.limits()).timeout_ms,
        )
        .min(budget.remaining(BudgetPhase::Ordinary));
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut waiting = StandaloneWait {
            work: Some(work.clone()),
            cancelled: Arc::clone(&cancelled),
        };
        let registry = self.clone();
        let worker_request = request.clone();
        let worker_policy = policy.clone();
        let worker_decision = decision.clone();
        let worker = tokio::spawn(async move {
            let _permit = permit;
            let _work = work;
            let transient_failures = AtomicUsize::new(0);
            let mut result = registry
                .dispatch_inner(
                    &worker_request,
                    worker_decision,
                    confirmed,
                    &worker_policy,
                    &tool,
                    false,
                    Some((&budget, &cancelled)),
                    Some(&transient_failures),
                    None,
                )
                .await;
            if let Err(error) = budget.charge_output(result.metrics.output_bytes) {
                result.state = ExecutionState::Failed;
                result.error = Some(error.to_string().into());
                result.output = ToolOutput::default();
                result.output_summary = error.to_string();
            }
            result
        });
        match tokio::time::timeout(limit, worker).await {
            Ok(Ok(result)) => {
                waiting.work.take();
                result
            }
            Ok(Err(error)) => {
                waiting.work.take();
                non_running_result(
                    request,
                    ExecutionState::Failed,
                    decision,
                    format!("standalone worker failed: {error}"),
                )
            }
            Err(_) => non_running_result(
                request,
                ExecutionState::TimedOut,
                decision,
                "standalone wait timed out; underlying work may still run".to_string(),
            ),
        }
    }

    fn standalone_denied(&self, request: &ExecutionRequest, reason: &str) -> ExecutionResult {
        let mut result = non_running_result(
            request,
            ExecutionState::Denied,
            PolicyDecision::Deny {
                reason: reason.to_string(),
            },
            reason.to_string(),
        );
        if let Err(error) = self.emit_audit(
            &request.action.name,
            "dispatch",
            &hash_input(&request.action.arguments.to_string()),
            false,
            0,
            result.error.as_deref(),
        ) {
            attach_audit_failure(&mut result, error);
        }
        result
    }

    /// Run an authorized invocation without dropping it at the registry timeout.
    ///
    /// The caller must own and retain all execution permits until this future
    /// returns, and may separately stop waiting when its deadline expires.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub async fn dispatch_with_decision_unbounded(
        &self,
        request: &ExecutionRequest,
        decision: PolicyDecision,
        confirmation_granted: bool,
        policy: &PolicyGate,
        budget: &TaskBudget,
        cancelled: &AtomicBool,
        transient_failures: &AtomicUsize,
        run_id: Option<&str>,
        prepared: &PreparedTool,
    ) -> ExecutionResult {
        let Some(original) = self.get(&request.action.name) else {
            return non_running_result(
                request,
                ExecutionState::Denied,
                PolicyDecision::Deny {
                    reason: format!("tool '{}' not found", request.action.name),
                },
                format!("tool '{}' not found", request.action.name),
            );
        };
        if !Arc::ptr_eq(&self.execution_issuer, &prepared.issuer)
            || !Arc::ptr_eq(&original, &prepared.original)
        {
            return non_running_result(
                request,
                ExecutionState::Denied,
                PolicyDecision::Deny {
                    reason: "execution snapshot belongs to another registry".into(),
                },
                "execution snapshot belongs to another registry".into(),
            );
        }
        self.dispatch_inner(
            request,
            decision,
            confirmation_granted,
            policy,
            &prepared.selected,
            false,
            Some((budget, cancelled)),
            Some(transient_failures),
            run_id,
        )
        .await
    }

    /// Host-authenticated identity used for execution and original-action lookup.
    #[must_use]
    pub fn execution_context(
        &self,
        request: &ExecutionRequest,
        run_id: Option<&str>,
    ) -> ToolExecutionContext {
        ToolExecutionContext::new(request.trace_id.clone(), request.action.id.clone())
            .with_run_id(run_id.map(str::to_string))
            .with_snapshot_fingerprint(request.snapshot_fingerprint.clone())
            .with_action_fingerprint(action_fingerprint(&request.action))
    }

    /// Effective policy and tool timeout for a registered invocation.
    #[must_use]
    pub fn execution_timeout(
        &self,
        name: &str,
        policy: &PolicyGate,
    ) -> Option<std::time::Duration> {
        self.get(name).map(|tool| {
            std::time::Duration::from_millis(
                merge_limits(policy.default_limits(), tool.limits()).timeout_ms,
            )
        })
    }

    /// Shared dispatch logic after tool lookup and policy decision.
    ///
    /// Records an `AuditEntry` for every execution when an audit logger is attached.
    /// Only the argument hash is logged, never the raw arguments.
    #[allow(clippy::too_many_arguments)]
    async fn dispatch_inner(
        &self,
        request: &ExecutionRequest,
        decision: PolicyDecision,
        confirmation_granted: bool,
        policy: &PolicyGate,
        tool: &Arc<dyn Tool>,
        enforce_timeout: bool,
        retry: Option<(&TaskBudget, &AtomicBool)>,
        transient_failures: Option<&AtomicUsize>,
        run_id: Option<&str>,
    ) -> ExecutionResult {
        let tool_name = request.action.name.clone();
        let input_hash = hash_input(&request.action.arguments.to_string());

        match &decision {
            PolicyDecision::Allow => {}
            PolicyDecision::Confirm { reason } if confirmation_granted => {
                tracing::info!("confirmed tool execution: {} ({})", tool_name, reason);
            }
            PolicyDecision::Confirm { reason } => {
                let mut result = non_running_result(
                    request,
                    ExecutionState::Denied,
                    decision.clone(),
                    format!("confirmation required: {reason}"),
                );
                if let Err(error) = self.emit_audit(
                    &tool_name,
                    "dispatch",
                    &input_hash,
                    false,
                    0,
                    result.error.as_deref(),
                ) {
                    attach_audit_failure(&mut result, error);
                }
                return result;
            }
            PolicyDecision::Deny { reason } => {
                let mut result = non_running_result(
                    request,
                    ExecutionState::Denied,
                    decision.clone(),
                    reason.clone(),
                );
                if let Err(error) = self.emit_audit(
                    &tool_name,
                    "dispatch",
                    &input_hash,
                    false,
                    0,
                    result.error.as_deref(),
                ) {
                    attach_audit_failure(&mut result, error);
                }
                return result;
            }
        }

        let limits = merge_limits(policy.default_limits(), tool.limits());
        let start = Instant::now();
        let execution_context = self.execution_context(request, run_id);
        let semantics = tool.semantics_for(&request.action.arguments);
        let retryable = semantics.read_only
            && semantics.idempotent
            && matches!(
                tool.recovery_capabilities_for(&request.action.arguments)
                    .local_work,
                ToolLocalWorkLifetime::FutureOwnsWork
            );
        let mut attempts = 0;
        let execution = loop {
            let invocation = tool
                .execute_output_with_context(request.action.arguments.clone(), &execution_context);
            let execution = if enforce_timeout {
                tokio::time::timeout(
                    std::time::Duration::from_millis(limits.timeout_ms),
                    invocation,
                )
                .await
            } else {
                Ok(invocation.await)
            };
            let transient = matches!(
                &execution,
                Ok(Err(claw_api::ClawError::Timeout(_)
                    | claw_api::ClawError::Io(_)
                    | claw_api::ClawError::RateLimit(_)))
            );
            if transient && let Some(counter) = transient_failures {
                counter.fetch_add(1, Ordering::AcqRel);
            }
            let Some((budget, cancelled)) = retry else {
                break execution;
            };
            if !retryable
                || !transient
                || attempts >= 2
                || cancelled.load(Ordering::Acquire)
                || budget.is_cancelled()
                || budget.charge_tool(BudgetPhase::Ordinary).is_err()
            {
                break execution;
            }
            attempts += 1;
        };

        let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);

        // Move IDs out of the request for the result (cheap String moves not
        // available through a shared reference, so we clone only the small
        // id/name strings — the expensive `arguments` Value was already
        // consumed above via clone into `tool.execute`).
        let trace_id = request.trace_id.clone();
        let action_id = request.action.id.clone();

        let execution = execution.map(|result| {
            result.and_then(|output| bound_tool_output(output, limits.max_output_bytes))
        });
        let mut result = match execution {
            Ok(Ok((output, truncated, output_bytes))) if !output.is_error => ExecutionResult {
                trace_id,
                action_id,
                tool_name: tool_name.clone(),
                state: ExecutionState::Succeeded,
                decision,
                output_summary: summarize_output(&output.text_projection()),
                output,
                raw_output_truncated: truncated,
                error: None,
                metrics: ToolMetrics {
                    duration_ms,
                    output_bytes,
                    exit_code: None,
                },
                next_steps: Vec::new(),
            },
            Ok(Ok((output, truncated, output_bytes))) => {
                let message = output.text_projection();
                ExecutionResult {
                    trace_id,
                    action_id,
                    tool_name: tool_name.clone(),
                    state: ExecutionState::Failed,
                    decision,
                    output_summary: message.clone(),
                    output,
                    raw_output_truncated: truncated,
                    error: Some(message.into()),
                    metrics: ToolMetrics {
                        duration_ms,
                        output_bytes,
                        exit_code: None,
                    },
                    next_steps: vec![
                        "Inspect the tool error and retry with safer arguments".to_string(),
                    ],
                }
            }
            Ok(Err(error)) => {
                let failure = claw_api::ExecutionFailure::from_error(&error);
                let message = failure.to_string();
                let interrupted = failure.interruption.is_some()
                    && tool_name == "skill_run"
                    && self.registration_source(&tool_name) == Some("builtin");
                ExecutionResult {
                    trace_id,
                    action_id,
                    tool_name: tool_name.clone(),
                    state: if interrupted {
                        ExecutionState::Interrupted
                    } else {
                        ExecutionState::Failed
                    },
                    decision,
                    output_summary: message.clone(),
                    output: ToolOutput::default(),
                    raw_output_truncated: false,
                    error: Some(failure),
                    metrics: ToolMetrics {
                        duration_ms,
                        output_bytes: 0,
                        exit_code: None,
                    },
                    next_steps: vec![
                        "Inspect the tool error and retry with safer arguments".to_string(),
                    ],
                }
            }
            Err(_) => ExecutionResult {
                trace_id,
                action_id,
                tool_name: tool_name.clone(),
                state: ExecutionState::TimedOut,
                decision,
                output_summary: format!("execution timed out after {} ms", limits.timeout_ms),
                output: ToolOutput::default(),
                raw_output_truncated: false,
                error: Some(format!("execution timed out after {} ms", limits.timeout_ms).into()),
                metrics: ToolMetrics {
                    duration_ms,
                    output_bytes: 0,
                    exit_code: None,
                },
                next_steps: vec!["Retry with a smaller workload or higher timeout".to_string()],
            },
        };

        // Audit-log the execution (success or failure)
        let success = result.state == ExecutionState::Succeeded;
        if let Err(error) = self.emit_audit(
            &tool_name,
            "execute",
            &input_hash,
            success,
            duration_ms,
            result.error.as_deref(),
        ) {
            attach_audit_failure(&mut result, error);
        }

        result
    }

    /// Emit an audit entry if an audit logger is attached.
    #[allow(clippy::too_many_arguments)]
    fn emit_audit(
        &self,
        tool: &str,
        action: &str,
        input_hash: &str,
        success: bool,
        duration_ms: u64,
        error: Option<&str>,
    ) -> claw_api::Result<()> {
        if let Some(ref logger) = self.audit_logger {
            let entry = AuditEntry {
                timestamp: chrono::Utc::now(),
                tool: tool.to_string(),
                action: action.to_string(),
                input_hash: input_hash.to_string(),
                success,
                duration_ms,
                error: error.map(ToString::to_string),
            };
            logger.log(&entry)?;
        }
        Ok(())
    }
}

fn attach_audit_failure(result: &mut ExecutionResult, error: claw_api::ClawError) {
    let operation_completed = result.state == ExecutionState::Succeeded;
    let detail = if operation_completed {
        format!(
            "tool execution completed, but audit persistence failed; side effects may have occurred: {error}"
        )
    } else {
        format!("audit persistence failed: {error}")
    };
    if operation_completed {
        result.state = ExecutionState::Failed;
    }
    result.error = Some(match result.error.take() {
        Some(mut existing) => {
            existing.message = format!("{existing}; {detail}");
            existing
        }
        None => detail.clone().into(),
    });
    result.output_summary = detail;
    result.next_steps.push(
        "Repair or restore the audit log before retrying; do not assume the tool was rolled back"
            .to_string(),
    );
    tracing::error!("{}", result.output_summary);
}

/// Create a default registry for a profile.
#[must_use]
pub fn default_registry(profile: ToolProfile) -> ToolRegistry {
    default_registry_with_sandbox(profile, PathSandbox::from_cwd())
}

/// Create the built-in registry with one shared, runtime-owned workspace root.
///
/// The returned handle is updated only after a durable configuration
/// activation. Every file-oriented builtin observes the same root, including
/// requests that are already using the immutable runtime bindings.
pub fn default_registry_for_workspace(
    profile: ToolProfile,
    workspace_root: PathBuf,
) -> (ToolRegistry, Arc<RwLock<PathBuf>>) {
    let sandbox = PathSandbox::new(workspace_root);
    let root = sandbox.shared_root();
    (default_registry_with_sandbox(profile, sandbox), root)
}

fn register_builtin(registry: &mut ToolRegistry, tool: impl Tool + 'static) {
    if let Err(error) = registry.register(tool) {
        tracing::error!(
            %error,
            "built-in tool registration failed; that capability is unavailable"
        );
    }
}

fn default_registry_with_sandbox(profile: ToolProfile, sandbox: PathSandbox) -> ToolRegistry {
    let mut registry = ToolRegistry::new();

    register_builtin(
        &mut registry,
        crate::FileTool::with_sandbox(sandbox.clone()),
    );
    register_builtin(
        &mut registry,
        crate::GrepTool::with_sandbox(sandbox.clone()),
    );
    register_builtin(&mut registry, crate::GlobTool::with_sandbox(sandbox));
    #[cfg(feature = "network")]
    register_builtin(&mut registry, crate::FetchTool::new());

    match profile {
        ToolProfile::PcAgent => {
            #[cfg(feature = "shell")]
            register_builtin(&mut registry, crate::ShellTool::new());
            // BashTool hard-codes `sh`; do not advertise an unusable tool on
            // Windows. ShellTool already selects cmd or WSL for that host.
            #[cfg(all(feature = "shell", not(windows)))]
            register_builtin(&mut registry, crate::BashTool::new());
        }
        ToolProfile::EmbeddedAgent => {
            // Embedded: NO shell by default — deny-by-default.
            // Only read-only tools are registered: FileTool, GrepTool, GlobTool.
            // Shell/Bash are NOT available — embedded targets must not run arbitrary code.
        }
    }

    registry
}

fn non_running_result(
    request: &ExecutionRequest,
    state: ExecutionState,
    decision: PolicyDecision,
    message: String,
) -> ExecutionResult {
    ExecutionResult {
        trace_id: request.trace_id.clone(),
        action_id: request.action.id.clone(),
        tool_name: request.action.name.clone(),
        state,
        decision,
        output: claw_api::ToolOutput::default(),
        output_summary: message.clone(),
        raw_output_truncated: false,
        error: Some(message.into()),
        metrics: ToolMetrics::default(),
        next_steps: Vec::new(),
    }
}

fn merge_limits(policy_limits: ToolLimits, tool_limits: ToolLimits) -> ToolLimits {
    ToolLimits {
        timeout_ms: policy_limits.timeout_ms.min(tool_limits.timeout_ms),
        max_output_bytes: policy_limits
            .max_output_bytes
            .min(tool_limits.max_output_bytes),
        max_concurrency: policy_limits
            .max_concurrency
            .min(tool_limits.max_concurrency),
    }
}

fn bound_tool_output(
    mut output: claw_api::ToolOutput,
    max_bytes: usize,
) -> claw_api::Result<(claw_api::ToolOutput, bool, usize)> {
    let mut truncated = false;
    let text_only = if let [claw_api::ToolContent::Text { text }] = output.content.as_mut_slice() {
        if text.len() > max_bytes {
            let (bounded, was_truncated) = truncate_utf8(text, max_bytes);
            *text = bounded;
            truncated = was_truncated;
        }
        true
    } else {
        false
    };
    // Scalar text retains its existing raw-byte limit; structured blocks cannot be split.
    let frame_limit = if text_only { usize::MAX } else { max_bytes };
    let bytes = claw_api::budget::serialized_json_size(&output, frame_limit)?;
    Ok((output, truncated, bytes))
}

fn truncate_utf8(output: &str, max_bytes: usize) -> (String, bool) {
    if output.len() <= max_bytes {
        return (output.to_string(), false);
    }

    let mut truncate_at = max_bytes;
    while truncate_at > 0 && !output.is_char_boundary(truncate_at) {
        truncate_at -= 1;
    }

    (
        format!(
            "{}\n... [output truncated, exceeded {} byte limit]",
            &output[..truncate_at],
            max_bytes
        ),
        true,
    )
}

fn summarize_output(output: &str) -> String {
    let first_line = output.lines().next().unwrap_or_default();
    if first_line.is_empty() {
        return "tool completed with empty output".to_string();
    }
    // Fast path for ASCII: avoid iterating chars
    if first_line.is_ascii() {
        let end = first_line.len().min(160);
        first_line[..end].to_string()
    } else {
        let summary: String = first_line.chars().take(160).collect();
        summary
    }
}

fn normalize_path(path: &str) -> PathBuf {
    let expanded = if let Some(rest) = path.strip_prefix("~/") {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(rest)
    } else if path == "~" {
        dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
    } else {
        PathBuf::from(path)
    };

    if expanded.is_absolute() {
        expanded
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(expanded)
    }
}

/// Check whether a path string contains `..` traversal components.
///
/// This is a defense-in-depth check used by `PolicyGate::evaluate_file`
/// before any allowlist/blocklist evaluation. It catches the most common
/// path-escape vector at the policy boundary itself.
fn has_path_traversal(path: &str) -> bool {
    // Fast check: reject any component that is literally `..`.
    // We normalize backslashes so Windows `a\..\b` is caught too.
    let sep_normalized = path.replace('\\', "/");
    sep_normalized.split('/').any(|component| component == "..")
}

/// Check if an IPv6 address string (without brackets) is private/local.
#[cfg(any(feature = "network", test))]
fn is_private_ipv6(host: &str) -> bool {
    // Strip zone-id suffix if present (e.g. "fe80::1%eth0")
    let addr = host.split('%').next().unwrap_or(host);

    // ::1 loopback
    if addr == "::1" {
        return true;
    }
    // :: unspecified
    if addr == "::" {
        return true;
    }
    // ::ffff:a.b.c.d — IPv4-mapped IPv6
    if let Some(mapped) = addr
        .strip_prefix("::ffff:")
        .or_else(|| addr.strip_prefix("0:0:0:0:0:ffff:"))
        .or_else(|| addr.strip_prefix("::ffff:0:"))
    {
        // The mapped part should be a dotted-quad IPv4 address
        if mapped.contains('.') && is_private_ipv4_host(mapped) {
            return true;
        }
    }
    // fc00::/7 unique-local (first hex digit is 'f', second is 'c' or 'd')
    // fe80::/10 link-local  (first hex digits 'fe8' through 'feb')
    if addr.len() >= 2 {
        let bytes = addr.as_bytes();
        if bytes[0] == b'f' || bytes[0] == b'F' {
            match bytes[1] {
                // fc00::/7 unique-local
                b'c' | b'C' | b'd' | b'D' => return true,
                // fe80::/10 link-local (fe80–febf)
                b'e' | b'E' if addr.len() >= 3 => {
                    let third = bytes[2];
                    if third.is_ascii_digit() {
                        // fe8x, fe9x → but only fe80-febf are link-local
                        // fe8x (x=0-f): 0x8 = 1000 → first 10 bits: fe8 = 11111110 10 → ✓
                        // fe9x (x=0-f): 0x9 = 1001 → first 10 bits: fe9 = 11111110 10 → ✓
                        // feax (x=0-f): 0xa = 1010 → first 10 bits: fea = 11111110 10 → ✓
                        // febx (x=0-f): 0xb = 1011 → first 10 bits: feb = 11111110 10 → ✓
                        // fecx → first 10 bits: fec = 11111110 11 → ✗ (out of /10)
                        return matches!(third, b'8' | b'9' | b'a' | b'A' | b'b' | b'B');
                    }
                    if third.is_ascii_hexdigit() {
                        return matches!(third, b'8' | b'9' | b'a' | b'A' | b'b' | b'B');
                    }
                }
                _ => {}
            }
        }
    }
    false
}

/// Check if an IPv4 host string is private/local.
#[cfg(any(feature = "network", test))]
fn is_private_ipv4_host(host: &str) -> bool {
    host.starts_with("127.")
        || host.starts_with("10.")
        || host.starts_with("192.168.")
        || host.starts_with("169.254.")
        || host.starts_with("0.")
        || {
            host.strip_prefix("172.")
                .and_then(|rest| rest.split('.').next())
                .and_then(|s| s.parse::<u8>().ok())
                .is_some_and(|n| (16..=31).contains(&n))
        }
}

#[cfg(any(feature = "network", test))]
fn is_private_or_local_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    host == "localhost"
        || host.ends_with(".localhost")
        || is_private_ipv4_host(&host)
        || is_private_ipv6(&host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::Mutex;

    struct BoundIdentityTool(&'static str);
    #[async_trait]
    impl Tool for BoundIdentityTool {
        fn name(&self) -> &str {
            "bound-identity"
        }
        fn description(&self) -> &str {
            "Test a host resource binding"
        }
        fn parameters(&self) -> Value {
            serde_json::json!({"type":"object"})
        }
        fn physical_resource(&self) -> Option<&str> {
            Some(self.0)
        }
        async fn execute(&self, _: Value) -> claw_api::Result<String> {
            Err(ClawError::Tool("identity test performs no I/O".into()))
        }
    }

    #[test]
    fn binding_fingerprint_distinguishes_host_resources_and_policy_overrides() {
        let mut a = ToolRegistry::new();
        let mut b = ToolRegistry::new();
        a.register(BoundIdentityTool("host-a")).unwrap();
        b.register(BoundIdentityTool("host-b")).unwrap();
        assert_ne!(a.fingerprint().unwrap(), b.fingerprint().unwrap());
        let policy = PolicyGate::default();
        assert_ne!(
            policy.fingerprint().unwrap(),
            policy
                .clone()
                .with_capabilities(["device-read"])
                .fingerprint()
                .unwrap()
        );
        assert_ne!(
            policy.fingerprint().unwrap(),
            policy
                .with_mode(PolicyMode::ReadOnly)
                .fingerprint()
                .unwrap()
        );
    }

    #[tokio::test]
    async fn prepared_tool_cannot_cross_registries_even_when_the_tool_arc_is_shared() {
        let tool: Arc<dyn Tool> = Arc::new(EchoTool);
        let mut a = ToolRegistry::new();
        let mut b = ToolRegistry::new();
        a.register_arc(tool.clone()).unwrap();
        b.register_arc(tool).unwrap();
        let request = ExecutionRequest::new(
            "trace",
            "identity test",
            claw_api::Action::new(
                "action",
                claw_api::ActionKind::Custom("echo".into()),
                "echo",
                serde_json::json!({"text":"must not execute"}),
            ),
        );
        let prepared = a.registered_tool("echo").unwrap();
        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        let result = b
            .dispatch_with_decision_unbounded(
                &request,
                PolicyDecision::Allow,
                false,
                &PolicyGate::default(),
                &budget,
                &AtomicBool::new(false),
                &AtomicUsize::new(0),
                Some("run"),
                &prepared,
            )
            .await;
        assert_eq!(result.state, ExecutionState::Denied);
        assert!(result.output.content.is_empty());
        assert!(result.error.unwrap().message.contains("another registry"));
    }

    struct EchoTool;

    struct ContextTool {
        seen_snapshot: Arc<Mutex<Option<String>>>,
        seen_action: Arc<Mutex<Option<String>>>,
    }

    struct StandaloneBlockingTool {
        calls: Arc<AtomicUsize>,
        release: Arc<tokio::sync::Semaphore>,
    }

    #[async_trait]
    impl Tool for StandaloneBlockingTool {
        fn name(&self) -> &str {
            "standalone_blocking"
        }
        fn description(&self) -> &str {
            "bounded standalone read"
        }
        fn parameters(&self) -> Value {
            serde_json::json!({"type":"object"})
        }
        fn semantics(&self) -> ToolSemantics {
            ToolSemantics {
                read_only: true,
                idempotent: true,
                external_side_effect: false,
                ..ToolSemantics::default()
            }
        }
        fn recovery_capabilities_for(
            &self,
            _arguments: &Value,
        ) -> claw_api::ToolRecoveryCapabilities {
            claw_api::ToolRecoveryCapabilities {
                local_work: ToolLocalWorkLifetime::FutureOwnsWork,
                ..Default::default()
            }
        }
        fn limits(&self) -> ToolLimits {
            ToolLimits {
                timeout_ms: 80,
                ..ToolLimits::default()
            }
        }
        async fn execute(&self, _arguments: Value) -> claw_api::Result<String> {
            self.calls.fetch_add(1, Ordering::AcqRel);
            let permit = self
                .release
                .acquire()
                .await
                .map_err(|_| claw_api::ClawError::ResourceLimit("fixture closed".into()))?;
            drop(permit);
            Ok("done".to_string())
        }
    }

    #[tokio::test]
    async fn standalone_timeout_keeps_slots_until_work_exits() {
        let calls = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let registry = Arc::new(ToolRegistry::with_tools(vec![Arc::new(
            StandaloneBlockingTool {
                calls: Arc::clone(&calls),
                release: Arc::clone(&release),
            },
        )]));
        let request = || {
            ExecutionRequest::new(
                "trace",
                "read",
                claw_api::Action::new(
                    "action",
                    claw_api::ActionKind::Custom("standalone_blocking".into()),
                    "standalone_blocking",
                    serde_json::json!({}),
                ),
            )
        };
        let mut workers = Vec::new();
        for _ in 0..8 {
            let registry = Arc::clone(&registry);
            workers.push(tokio::spawn(async move {
                registry.dispatch(&request(), &PolicyGate::default()).await
            }));
        }
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while calls.load(Ordering::Acquire) != 8 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("standalone workers did not start");
        for worker in workers {
            assert_eq!(worker.await.unwrap().state, ExecutionState::TimedOut);
        }
        assert_eq!(
            registry
                .dispatch(&request(), &PolicyGate::default())
                .await
                .state,
            ExecutionState::Denied
        );
        assert_eq!(calls.load(Ordering::Acquire), 8);
        release.add_permits(8);
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while registry.standalone_slots.available_permits() != 8 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("standalone work did not release permits");
        release.add_permits(1);
        assert_eq!(
            registry
                .dispatch(&request(), &PolicyGate::default())
                .await
                .state,
            ExecutionState::Succeeded
        );
    }

    #[async_trait]
    impl Tool for ContextTool {
        fn semantics(&self) -> ToolSemantics {
            ToolSemantics {
                read_only: true,
                idempotent: true,
                external_side_effect: false,
                ..ToolSemantics::default()
            }
        }

        fn recovery_capabilities_for(
            &self,
            _arguments: &Value,
        ) -> claw_api::ToolRecoveryCapabilities {
            claw_api::ToolRecoveryCapabilities {
                local_work: ToolLocalWorkLifetime::FutureOwnsWork,
                ..Default::default()
            }
        }

        fn name(&self) -> &'static str {
            "context"
        }

        fn description(&self) -> &'static str {
            "context"
        }

        fn parameters(&self) -> Value {
            serde_json::json!({"type": "object"})
        }

        async fn execute(&self, _arguments: Value) -> claw_api::Result<String> {
            Ok("ok".to_string())
        }

        async fn execute_output_with_context(
            &self,
            _arguments: Value,
            context: &ToolExecutionContext,
        ) -> claw_api::Result<claw_api::ToolOutput> {
            *self.seen_snapshot.lock().expect("context mutex") =
                context.snapshot_fingerprint.clone();
            *self.seen_action.lock().expect("context mutex") = context.action_fingerprint.clone();
            Ok(claw_api::ToolOutput::text("ok"))
        }
    }

    #[async_trait]
    impl Tool for EchoTool {
        fn semantics(&self) -> ToolSemantics {
            ToolSemantics {
                read_only: true,
                idempotent: true,
                external_side_effect: false,
                ..ToolSemantics::default()
            }
        }

        fn recovery_capabilities_for(
            &self,
            _arguments: &Value,
        ) -> claw_api::ToolRecoveryCapabilities {
            claw_api::ToolRecoveryCapabilities {
                local_work: ToolLocalWorkLifetime::FutureOwnsWork,
                ..Default::default()
            }
        }

        fn name(&self) -> &'static str {
            "echo"
        }

        fn description(&self) -> &'static str {
            "echo"
        }

        fn parameters(&self) -> Value {
            serde_json::json!({"type": "object"})
        }

        async fn execute(&self, arguments: Value) -> claw_api::Result<String> {
            Ok(arguments
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string())
        }
    }

    #[tokio::test]
    async fn dispatch_low_risk_tool_succeeds() {
        let registry = ToolRegistry::with_tools(vec![Arc::new(EchoTool)]);
        let action = claw_api::Action::new(
            "a1",
            claw_api::ActionKind::Custom("echo".to_string()),
            "echo",
            serde_json::json!({"text": "hello"}),
        );
        let request = ExecutionRequest::new("trace", "goal", action);
        let result = registry.dispatch(&request, &PolicyGate::default()).await;
        assert_eq!(result.state, ExecutionState::Succeeded);
        assert_eq!(result.output, ToolOutput::text("hello"));
    }

    #[tokio::test]
    async fn dispatch_propagates_trusted_snapshot_identity_to_tool_context() {
        let seen_snapshot = Arc::new(Mutex::new(None));
        let seen_action = Arc::new(Mutex::new(None));
        let registry = ToolRegistry::with_tools(vec![Arc::new(ContextTool {
            seen_snapshot: Arc::clone(&seen_snapshot),
            seen_action: Arc::clone(&seen_action),
        })]);
        let action = claw_api::Action::new(
            "a1",
            claw_api::ActionKind::Custom("context".to_string()),
            "context",
            serde_json::json!({}),
        );
        let request = ExecutionRequest::new("trace", "goal", action)
            .with_snapshot_fingerprint("snapshot-abc");
        let result = registry.dispatch(&request, &PolicyGate::default()).await;
        assert_eq!(result.state, ExecutionState::Succeeded);
        assert_eq!(
            seen_snapshot.lock().expect("context mutex").as_deref(),
            Some("snapshot-abc")
        );
        let action_fingerprint = seen_action
            .lock()
            .expect("context mutex")
            .clone()
            .expect("action fingerprint");
        assert_eq!(action_fingerprint.len(), 64);
        assert!(action_fingerprint.chars().all(|ch| ch.is_ascii_hexdigit()));
    }

    #[test]
    fn action_fingerprint_uses_serialized_kind_and_frozen_summary() {
        let action = claw_api::Action::new(
            "a1",
            claw_api::ActionKind::Custom("robot_control".to_string()),
            "robot_control",
            serde_json::json!({"action": "motion"}),
        );
        let summarized = action.clone().with_summary("move the robot forward");

        let serialized_kind = serde_json::to_value(&action.kind).expect("serializable action kind");
        assert_eq!(
            serialized_kind,
            serde_json::json!({"Custom": "robot_control"})
        );
        assert_ne!(
            action_fingerprint(&action),
            action_fingerprint(&summarized),
            "confirmation-visible summary must be bound to the action fingerprint"
        );
    }

    #[tokio::test]
    async fn dispatch_does_not_report_success_when_audit_persistence_fails() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let logger = Arc::new(AuditLogger::new(tmp.path().to_path_buf()).unwrap());
        logger.fail_for_test("simulated persistence failure");
        let registry = ToolRegistry::with_tools(vec![Arc::new(EchoTool)]).with_audit_logger(logger);
        let action = claw_api::Action::new(
            "a1",
            claw_api::ActionKind::Custom("echo".to_string()),
            "echo",
            serde_json::json!({"text": "hello"}),
        );
        let request = ExecutionRequest::new("trace", "goal", action);

        let result = registry.dispatch(&request, &PolicyGate::default()).await;

        assert_eq!(result.state, ExecutionState::Failed);
        assert_eq!(result.output, ToolOutput::text("hello"));
        assert!(
            result
                .error
                .as_deref()
                .is_some_and(|error| error.contains("audit persistence failed"))
        );
        assert!(
            result
                .output_summary
                .contains("side effects may have occurred")
        );
    }

    #[test]
    fn duplicate_registration_is_rejected_without_replacing_the_original() {
        let mut registry = ToolRegistry::new();
        registry.register(EchoTool).unwrap();
        let error = registry.register(EchoTool).unwrap_err();
        assert!(matches!(error, ToolRegistrationError::Duplicate { .. }));
        assert_eq!(registry.len(), 1);
        assert_eq!(registry.descriptors()[0].source, "builtin");
    }

    /// A5 regression: `ToolRegistry::with_tools` is a `pub` constructor, so a
    /// duplicate tool name must surface the existing structured
    /// `ToolRegistrationError::Duplicate` instead of aborting the process.
    #[test]
    fn with_tools_reports_a_duplicate_name_without_aborting() {
        let mut registry = ToolRegistry::new();
        registry.register_arc(Arc::new(EchoTool)).unwrap();
        let error = registry.register_arc(Arc::new(EchoTool)).unwrap_err();
        assert!(
            matches!(&error, ToolRegistrationError::Duplicate { name, .. } if name == "echo"),
            "unexpected error: {error}"
        );

        let registry = ToolRegistry::with_tools(vec![
            Arc::new(EchoTool),
            Arc::new(EchoTool),
            Arc::new(ContextTool {
                seen_snapshot: Arc::new(Mutex::new(None)),
                seen_action: Arc::new(Mutex::new(None)),
            }),
        ]);
        assert_eq!(
            registry.len(),
            2,
            "a duplicate must keep exactly one registration per name"
        );
        assert!(registry.get("echo").is_some());
        assert!(registry.get("context").is_some());
    }

    #[cfg(feature = "shell")]
    #[test]
    fn policy_denies_blocked_command() {
        let policy = PolicyGate::default();
        let tool = crate::ShellTool::new();
        let decision = policy.evaluate(&tool, &serde_json::json!({"command": "rm -rf /"}));
        assert!(matches!(decision, PolicyDecision::Deny { .. }));
    }

    #[cfg(feature = "network")]
    #[test]
    fn private_host_requires_confirmation() {
        let policy = PolicyGate::default();
        let tool = crate::FetchTool::new();
        let decision = policy.evaluate(&tool, &serde_json::json!({"url": "http://127.0.0.1"}));
        assert!(matches!(decision, PolicyDecision::Confirm { .. }));
    }

    #[test]
    fn truncation_preserves_utf8() {
        let (text, truncated) = truncate_utf8("你好世界", 5);
        assert!(truncated);
        assert!(text.starts_with("你"));
    }

    #[test]
    fn private_host_172_16_rejected() {
        assert!(is_private_or_local_host("172.16.0.1"));
    }

    #[test]
    fn private_host_172_31_rejected() {
        assert!(is_private_or_local_host("172.31.255.255"));
    }

    #[test]
    fn private_host_172_15_allowed() {
        assert!(!is_private_or_local_host("172.15.0.1"));
    }

    #[test]
    fn private_host_172_32_allowed() {
        assert!(!is_private_or_local_host("172.32.0.1"));
    }

    #[test]
    fn ipv6_loopback_rejected() {
        assert!(is_private_or_local_host("::1"));
    }

    #[test]
    fn ipv6_unspecified_rejected() {
        assert!(is_private_or_local_host("::"));
    }

    #[test]
    fn ipv6_unique_local_fc_rejected() {
        assert!(is_private_or_local_host("fc00::1"));
        assert!(is_private_or_local_host("fd00::1"));
        assert!(is_private_or_local_host("fd12:3456:789a::1"));
    }

    #[test]
    fn ipv6_link_local_fe80_rejected() {
        assert!(is_private_or_local_host("fe80::1"));
        assert!(is_private_or_local_host("fe80::abcd:1234"));
        assert!(is_private_or_local_host("febf::1"));
    }

    #[test]
    fn ipv6_not_private_below_fe80() {
        assert!(!is_private_or_local_host("fe7f::1"));
    }

    #[test]
    fn ipv6_not_private_above_febf() {
        assert!(!is_private_or_local_host("fec0::1"));
    }

    #[test]
    fn ipv6_ipv4_mapped_rejected() {
        assert!(is_private_or_local_host("::ffff:127.0.0.1"));
        assert!(is_private_or_local_host("::ffff:10.0.0.1"));
        assert!(is_private_or_local_host("::ffff:192.168.1.1"));
    }

    #[test]
    fn ipv6_public_allowed() {
        assert!(!is_private_or_local_host("2001:db8::1"));
        assert!(!is_private_or_local_host("2607:f8b0:4004:800::200e"));
    }

    // ── has_path_traversal unit tests ────────────────────────────────────

    #[test]
    fn traversal_rejects_dotdot_prefix() {
        assert!(has_path_traversal("../etc/passwd"));
    }

    #[test]
    fn traversal_rejects_dotdot_in_subdir() {
        assert!(has_path_traversal("subdir/../../etc/passwd"));
    }

    #[test]
    fn traversal_rejects_dotdot_alone() {
        assert!(has_path_traversal(".."));
    }

    #[test]
    fn traversal_allows_safe_paths() {
        assert!(!has_path_traversal("/etc/hosts"));
        assert!(!has_path_traversal("src/main.rs"));
        assert!(!has_path_traversal("./relative"));
    }

    #[test]
    fn traversal_rejects_backslash_variants() {
        // Windows path separators
        assert!(has_path_traversal("subdir\\..\\..\\etc\\passwd"));
        assert!(has_path_traversal("a\\..\\b"));
    }

    #[test]
    fn traversal_ignores_dotdot_inside_component_name() {
        // "..secret" is not the same as ".." component
        assert!(!has_path_traversal("foo/..secret/bar"));
        assert!(!has_path_traversal("..hidden"));
    }

    // ── PolicyGate evaluate_file path traversal test ────────────────────

    #[test]
    fn evaluate_file_denies_traversal() {
        let policy = PolicyGate::default();
        let tool = crate::FileTool::new();
        let decision = policy.evaluate(
            &tool,
            &serde_json::json!({
                "action": "read",
                "path": "../../../etc/passwd"
            }),
        );
        assert!(matches!(decision, PolicyDecision::Deny { .. }));
        let reason = match decision {
            PolicyDecision::Deny { reason } => reason,
            _ => panic!("expected Deny"),
        };
        assert!(reason.contains("traversal"));
    }

    #[test]
    fn evaluate_file_allows_safe_path() {
        let policy = PolicyGate::default();
        let tool = crate::FileTool::new();
        // Use a path that is likely within CWD (which is default allowed_paths empty)
        let decision = policy.evaluate(
            &tool,
            &serde_json::json!({
                "action": "read",
                "path": "src/main.rs"
            }),
        );
        // Empty allowed_paths means all paths allowed; no traversal → Allow or Confirm
        assert!(!matches!(decision, PolicyDecision::Deny { .. }));
    }

    // ── EmbeddedAgent profile: no shell ─────────────────────────────────

    #[test]
    fn embedded_agent_profile_has_no_shell_tools() {
        let registry = default_registry(ToolProfile::EmbeddedAgent);
        assert!(
            registry.get("shell").is_none(),
            "EmbeddedAgent must not register ShellTool"
        );
        assert!(
            registry.get("bash").is_none(),
            "EmbeddedAgent must not register BashTool"
        );
        // Read-only tools should still be present
        assert!(registry.get("file").is_some());
        assert!(registry.get("grep").is_some());
        assert!(registry.get("glob").is_some());
    }

    #[cfg(feature = "shell")]
    #[test]
    fn pc_agent_profile_has_shell_tools() {
        let registry = default_registry(ToolProfile::PcAgent);
        assert!(registry.get("shell").is_some());
        assert_eq!(registry.get("bash").is_some(), cfg!(not(windows)));
    }

    // ── required_capabilities tests ─────────────────────────────────────

    #[cfg(feature = "shell")]
    #[test]
    fn shell_tool_requires_shell_capability() {
        let tool = crate::ShellTool::new();
        assert!(tool.required_capabilities().contains(&"shell"));
    }

    #[cfg(feature = "shell")]
    #[test]
    fn bash_tool_requires_shell_capability() {
        let tool = crate::BashTool::new();
        assert!(tool.required_capabilities().contains(&"shell"));
    }

    #[test]
    fn file_tool_capability_depends_on_action() {
        let tool = crate::FileTool::new();
        assert_eq!(tool.required_capabilities(), vec!["file-read"]);
        assert_eq!(
            tool.required_capabilities_for(&serde_json::json!({"action": "read"})),
            vec!["file-read"]
        );
        assert_eq!(
            tool.required_capabilities_for(&serde_json::json!({"action": "write"})),
            vec!["file-write"]
        );
    }

    #[test]
    fn embedded_policy_allows_file_read_but_denies_file_write() {
        let policy = PolicyGate::default()
            .with_capabilities(ToolProfile::EmbeddedAgent.capabilities().iter().copied());
        let tool = crate::FileTool::new();
        let read = policy.evaluate(
            &tool,
            &serde_json::json!({"action": "read", "path": "README.md"}),
        );
        assert!(!matches!(read, PolicyDecision::Deny { .. }));

        let write = policy.evaluate(
            &tool,
            &serde_json::json!({
                "action": "write",
                "path": "output.txt",
                "content": "blocked"
            }),
        );
        assert!(matches!(
            write,
            PolicyDecision::Deny { reason } if reason.contains("file-write")
        ));
    }

    #[test]
    fn echo_tool_requires_no_capabilities() {
        let tool = EchoTool;
        assert!(tool.required_capabilities().is_empty());
    }

    #[cfg(feature = "shell")]
    #[test]
    fn policy_gate_denies_tools_with_ungranted_capabilities() {
        let policy = PolicyGate::default().with_capabilities(std::iter::empty::<&str>());
        let decision = policy.evaluate(
            &crate::ShellTool::new(),
            &serde_json::json!({"command": "echo ok"}),
        );

        assert!(matches!(decision, PolicyDecision::Deny { reason } if reason.contains("shell")));
    }
}
