//! Agent extension and tool-selection policy.
//!
//! This module deliberately separates *what an agent may see* from the
//! runtime components that execute it.  A profile can opt into, or prune,
//! registered tools and skills, but it can never replace the policy gate,
//! graph runner, checkpoint store, audit chain, recovery manager, event
//! ledger, or configuration store.

use claw_tools::ToolDescriptor;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

/// Runtime components that are owned by the host and are never extension
/// replaceable.  Extensions interact with these through the host APIs only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtectedCoreComponent {
    RuntimeController,
    RuntimeFacade,
    ExecutionKernel,
    PolicyGate,
    GraphRunner,
    CheckpointStore,
    AuditChain,
    RecoveryManager,
    EventLedger,
    ConfigStore,
}

/// Execution location for a native extension.
///
/// Hosted plugins are the only safe default: the host process owns the
/// extension boundary and communicates over a versioned broker protocol.
/// In-process loading is retained only for explicitly approved compatibility
/// deployments and must never be treated as an isolation boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PluginExecutionMode {
    #[default]
    Hosted,
    InProcess,
}

/// Explicit human approval required before an in-process native package may
/// be activated. The fingerprint binds approval to the exact binary hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InProcessGovernanceApproval {
    pub proposal_id: String,
    pub reviewer: String,
    pub approved_fingerprint: String,
    /// Monotonic host restart epoch observed after approval.
    pub restart_epoch: u64,
}

/// Security posture exposed to diagnostics and the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginSecurityState {
    Hosted,
    SecurityDegraded,
}

/// Resource ceilings advertised by a plugin package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginResourceLimits {
    #[serde(default = "default_plugin_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_plugin_output_bytes")]
    pub max_output_bytes: usize,
    #[serde(default = "default_plugin_memory_bytes")]
    pub max_memory_bytes: usize,
}

const fn default_plugin_timeout_ms() -> u64 {
    30_000
}

const fn default_plugin_output_bytes() -> usize {
    1_048_576
}

const fn default_plugin_memory_bytes() -> usize {
    64 * 1_048_576
}

impl Default for PluginResourceLimits {
    fn default() -> Self {
        Self {
            timeout_ms: default_plugin_timeout_ms(),
            max_output_bytes: default_plugin_output_bytes(),
            max_memory_bytes: default_plugin_memory_bytes(),
        }
    }
}

impl ProtectedCoreComponent {
    /// Return the complete protected core list for diagnostics and policy UI.
    #[must_use]
    pub const fn all() -> &'static [Self] {
        &[
            Self::RuntimeController,
            Self::RuntimeFacade,
            Self::ExecutionKernel,
            Self::PolicyGate,
            Self::GraphRunner,
            Self::CheckpointStore,
            Self::AuditChain,
            Self::RecoveryManager,
            Self::EventLedger,
            Self::ConfigStore,
        ]
    }
}

/// Host-registered extension bundle metadata.
///
/// The executable tool instances remain owned by `ToolRegistry`.  This
/// manifest only declares which already-registered extension tools belong to a
/// bundle; it does not load DLLs, replace tools by name, or grant host access.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginManifest {
    /// Version of the package metadata contract.
    #[serde(default = "default_manifest_version")]
    pub manifest_version: u16,
    pub id: String,
    pub version: String,
    /// Version of the stable C ABI exposed by the plugin host.
    #[serde(default = "default_plugin_abi_version")]
    pub abi_version: u32,
    /// SHA-256 of the exact native payload, when the package contains one.
    #[serde(default)]
    pub binary_sha256: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub mode: PluginExecutionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_process_approval: Option<InProcessGovernanceApproval>,
    #[serde(default)]
    pub runtime_min_version: Option<String>,
    #[serde(default)]
    pub resource_limits: PluginResourceLimits,
    /// Host-validated, model-visible descriptors exported by this package.
    #[serde(default)]
    pub tool_descriptors: Vec<claw_api::HostedPluginToolDescriptor>,
    #[serde(default)]
    pub tool_names: BTreeSet<String>,
    #[serde(default)]
    pub requested_capabilities: BTreeSet<String>,
    #[serde(default)]
    pub requested_core_components: BTreeSet<ProtectedCoreComponent>,
}

const fn default_manifest_version() -> u16 {
    2
}

const fn default_plugin_abi_version() -> u32 {
    1
}

impl PluginManifest {
    #[must_use]
    pub fn new(id: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            manifest_version: default_manifest_version(),
            id: id.into(),
            version: version.into(),
            abi_version: default_plugin_abi_version(),
            binary_sha256: None,
            source: None,
            mode: PluginExecutionMode::Hosted,
            in_process_approval: None,
            runtime_min_version: None,
            resource_limits: PluginResourceLimits::default(),
            tool_descriptors: Vec::new(),
            tool_names: BTreeSet::new(),
            requested_capabilities: BTreeSet::new(),
            requested_core_components: BTreeSet::new(),
        }
    }

    /// Validate package metadata before it can be activated by a profile.
    ///
    /// Installation may retain invalid packages for diagnostics, but runtime
    /// activation must fail closed and never load their native payload.
    pub fn validate_package(&self) -> Result<(), CapabilityProfileError> {
        if self.manifest_version != default_manifest_version() {
            return Err(CapabilityProfileError::UnsupportedManifestVersion {
                version: self.manifest_version,
            });
        }
        if self.abi_version != default_plugin_abi_version() {
            return Err(CapabilityProfileError::UnsupportedPluginAbi {
                version: self.abi_version,
            });
        }
        validate_identifier("plugin", &self.id)?;
        if self.version.trim().is_empty() {
            return Err(CapabilityProfileError::InvalidPluginVersion {
                plugin: self.id.clone(),
            });
        }
        if let Some(hash) = &self.binary_sha256
            && (hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
        {
            return Err(CapabilityProfileError::InvalidPluginHash {
                plugin: self.id.clone(),
            });
        }
        if self.resource_limits.timeout_ms == 0
            || self.resource_limits.max_output_bytes == 0
            || self.resource_limits.max_memory_bytes == 0
        {
            return Err(CapabilityProfileError::InvalidPluginLimits {
                plugin: self.id.clone(),
            });
        }
        if self.mode == PluginExecutionMode::InProcess {
            let Some(binary_sha256) = self.binary_sha256.as_deref() else {
                return Err(CapabilityProfileError::InvalidPluginHash {
                    plugin: self.id.clone(),
                });
            };
            let Some(approval) = &self.in_process_approval else {
                return Err(CapabilityProfileError::InProcessApprovalRequired {
                    plugin: self.id.clone(),
                });
            };
            if approval.proposal_id.trim().is_empty()
                || approval.reviewer.trim().is_empty()
                || approval.restart_epoch == 0
                || approval.approved_fingerprint != binary_sha256
            {
                return Err(CapabilityProfileError::InvalidInProcessApproval {
                    plugin: self.id.clone(),
                });
            }
        }
        let mut names = BTreeSet::new();
        for descriptor in &self.tool_descriptors {
            validate_identifier("plugin tool", &descriptor.name)?;
            if !names.insert(descriptor.name.clone()) {
                return Err(CapabilityProfileError::DuplicateTool {
                    name: descriptor.name.clone(),
                });
            }
        }
        Ok(())
    }

    /// Return the posture that must be shown when this package is active.
    #[must_use]
    pub fn security_state(&self) -> PluginSecurityState {
        match self.mode {
            PluginExecutionMode::Hosted => PluginSecurityState::Hosted,
            PluginExecutionMode::InProcess => PluginSecurityState::SecurityDegraded,
        }
    }
}

/// Per-agent tool visibility policy.
///
/// `enabled_tools = None` means all registered tools are visible unless they
/// are explicitly disabled.  Tool visibility is snapshotted when an Agent is
/// bound, so changing a profile never mutates an active run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentToolProfile {
    #[serde(default = "default_profile_id")]
    pub id: String,
    #[serde(default)]
    pub enabled_tools: Option<BTreeSet<String>>,
    #[serde(default)]
    pub disabled_tools: BTreeSet<String>,
    #[serde(default)]
    pub plugins: BTreeMap<String, PluginManifest>,
}

fn default_profile_id() -> String {
    "default".to_string()
}

impl Default for AgentToolProfile {
    fn default() -> Self {
        Self::all()
    }
}

impl AgentToolProfile {
    /// Create the unrestricted profile.  The runtime policy gate still
    /// applies to every visible tool.
    #[must_use]
    pub fn all() -> Self {
        Self {
            id: "default".to_string(),
            enabled_tools: None,
            disabled_tools: BTreeSet::new(),
            plugins: BTreeMap::new(),
        }
    }

    /// Resolve a profile against one host-owned registry catalog.
    pub fn resolve(
        &self,
        catalog: &[ToolDescriptor],
    ) -> Result<ResolvedAgentToolProfile, CapabilityProfileError> {
        validate_identifier("profile", &self.id)?;
        let mut descriptors = BTreeMap::new();
        for descriptor in catalog {
            if descriptors
                .insert(descriptor.name.clone(), descriptor)
                .is_some()
            {
                return Err(CapabilityProfileError::DuplicateTool {
                    name: descriptor.name.clone(),
                });
            }
        }

        for name in self.enabled_tools.iter().flatten() {
            ensure_tool_exists(name, &descriptors)?;
        }
        for name in &self.disabled_tools {
            ensure_tool_exists(name, &descriptors)?;
        }

        for (plugin_id, manifest) in &self.plugins {
            manifest.validate_package()?;
            if plugin_id != &manifest.id {
                return Err(CapabilityProfileError::PluginIdMismatch {
                    key: plugin_id.clone(),
                    manifest: manifest.id.clone(),
                });
            }
            validate_identifier("plugin", plugin_id)?;
            if !manifest.requested_core_components.is_empty() {
                return Err(CapabilityProfileError::ProtectedCoreRequested {
                    plugin: plugin_id.clone(),
                    components: manifest.requested_core_components.clone(),
                });
            }
            for name in &manifest.tool_names {
                let descriptor = ensure_tool_exists(name, &descriptors)?;
                if descriptor.source == "builtin" {
                    return Err(CapabilityProfileError::BuiltinToolClaimedByPlugin {
                        plugin: plugin_id.clone(),
                        tool: name.clone(),
                    });
                }
            }
        }

        let mut visible = self
            .enabled_tools
            .clone()
            .unwrap_or_else(|| descriptors.keys().cloned().collect());
        visible.retain(|name| !self.disabled_tools.contains(name));

        // A plugin must be explicitly enabled when a profile uses an allow
        // list.  This prevents a manifest from silently expanding an agent's
        // tool surface.
        if self.enabled_tools.is_some() {
            for manifest in self.plugins.values() {
                for name in &manifest.tool_names {
                    if !visible.contains(name) {
                        return Err(CapabilityProfileError::PluginToolNotEnabled {
                            plugin: manifest.id.clone(),
                            tool: name.clone(),
                        });
                    }
                }
            }
        }

        let tool_definitions = catalog
            .iter()
            .filter(|descriptor| visible.contains(&descriptor.name))
            .map(|descriptor| claw_api::ToolDefinition {
                tool_type: "function".to_string(),
                function: claw_api::FunctionDefinition {
                    name: descriptor.name.clone(),
                    description: descriptor.description.clone(),
                    parameters: descriptor.parameters.clone(),
                },
            })
            .collect();

        Ok(ResolvedAgentToolProfile {
            profile_id: self.id.clone(),
            visible_tools: visible,
            tool_definitions,
        })
    }
}

/// A validated, immutable tool projection used by one Agent lease.
#[derive(Debug, Clone)]
pub struct ResolvedAgentToolProfile {
    pub profile_id: String,
    pub visible_tools: BTreeSet<String>,
    pub tool_definitions: Vec<claw_api::ToolDefinition>,
}

impl ResolvedAgentToolProfile {
    #[must_use]
    pub fn exposes(&self, tool_name: &str) -> bool {
        self.visible_tools.contains(tool_name)
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CapabilityProfileError {
    #[error("invalid {kind} identifier '{value}'")]
    InvalidIdentifier { kind: &'static str, value: String },
    #[error("tool '{name}' is not registered in the host catalog")]
    UnknownTool { name: String },
    #[error("tool '{name}' appears more than once in the host catalog")]
    DuplicateTool { name: String },
    #[error("plugin key '{key}' does not match manifest id '{manifest}'")]
    PluginIdMismatch { key: String, manifest: String },
    #[error("plugin '{plugin}' attempted to claim protected core components: {components:?}")]
    ProtectedCoreRequested {
        plugin: String,
        components: BTreeSet<ProtectedCoreComponent>,
    },
    #[error("plugin '{plugin}' cannot claim builtin tool '{tool}'")]
    BuiltinToolClaimedByPlugin { plugin: String, tool: String },
    #[error("plugin '{plugin}' tool '{tool}' is not enabled by the profile")]
    PluginToolNotEnabled { plugin: String, tool: String },
    #[error("plugin manifest version {version} is not supported")]
    UnsupportedManifestVersion { version: u16 },
    #[error("plugin ABI version {version} is not supported")]
    UnsupportedPluginAbi { version: u32 },
    #[error("plugin '{plugin}' has an invalid version")]
    InvalidPluginVersion { plugin: String },
    #[error("plugin '{plugin}' has an invalid binary SHA-256")]
    InvalidPluginHash { plugin: String },
    #[error("plugin '{plugin}' has invalid resource limits")]
    InvalidPluginLimits { plugin: String },
    #[error("in-process plugin '{plugin}' requires explicit governance approval")]
    InProcessApprovalRequired { plugin: String },
    #[error("in-process plugin '{plugin}' has invalid or stale governance approval")]
    InvalidInProcessApproval { plugin: String },
}

fn validate_identifier(kind: &'static str, value: &str) -> Result<(), CapabilityProfileError> {
    let valid = !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        && !value.contains("..")
        && !value.starts_with('.')
        && !value.ends_with('.');
    if valid {
        Ok(())
    } else {
        Err(CapabilityProfileError::InvalidIdentifier {
            kind,
            value: value.to_string(),
        })
    }
}

fn ensure_tool_exists<'a>(
    name: &str,
    descriptors: &'a BTreeMap<String, &'a ToolDescriptor>,
) -> Result<&'a ToolDescriptor, CapabilityProfileError> {
    descriptors
        .get(name)
        .copied()
        .ok_or_else(|| CapabilityProfileError::UnknownTool {
            name: name.to_string(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use claw_api::ToolSemantics;
    use serde_json::json;

    fn descriptor(name: &str, source: &str) -> ToolDescriptor {
        ToolDescriptor {
            name: name.to_string(),
            description: format!("{name} tool"),
            parameters: json!({"type": "object"}),
            category: "test".to_string(),
            requires_confirmation: false,
            source: source.to_string(),
            required_capabilities: Vec::new(),
            semantics: ToolSemantics::default(),
        }
    }

    #[test]
    fn allow_list_and_disable_are_resolved_in_catalog_order() {
        let catalog = vec![
            descriptor("read", "builtin"),
            descriptor("plugin.notes", "plugin:notes"),
        ];
        let mut profile = AgentToolProfile::all();
        profile.id = "focused".to_string();
        profile.enabled_tools = Some(
            ["read", "plugin.notes"]
                .into_iter()
                .map(str::to_string)
                .collect(),
        );
        profile.disabled_tools.insert("plugin.notes".to_string());
        let resolved = profile.resolve(&catalog).expect("profile resolves");
        assert_eq!(resolved.tool_definitions[0].function.name, "read");
        assert!(!resolved.exposes("plugin.notes"));
    }

    #[test]
    fn plugin_cannot_claim_builtin_or_protected_core() {
        let catalog = vec![descriptor("read", "builtin")];
        let mut profile = AgentToolProfile::all();
        let mut manifest = PluginManifest::new("notes", "1.0.0");
        manifest.tool_names.insert("read".to_string());
        manifest
            .requested_core_components
            .insert(ProtectedCoreComponent::GraphRunner);
        profile.plugins.insert("notes".to_string(), manifest);
        let error = profile.resolve(&catalog).expect_err("must fail closed");
        assert!(matches!(
            error,
            CapabilityProfileError::ProtectedCoreRequested { .. }
        ));
    }

    #[test]
    fn plugin_manifest_defaults_to_hosted_v2_and_validates_hash() {
        let manifest = PluginManifest::new("notes", "1.0.0");
        assert_eq!(manifest.manifest_version, 2);
        assert_eq!(manifest.abi_version, 1);
        assert_eq!(manifest.mode, PluginExecutionMode::Hosted);
        manifest
            .validate_package()
            .expect("default manifest is valid");

        let mut invalid = manifest;
        invalid.binary_sha256 = Some("not-a-sha256".to_string());
        assert!(matches!(
            invalid.validate_package(),
            Err(CapabilityProfileError::InvalidPluginHash { .. })
        ));
    }

    #[test]
    fn unsupported_plugin_contract_fails_closed() {
        let mut manifest = PluginManifest::new("notes", "1.0.0");
        manifest.abi_version = 99;
        assert!(matches!(
            manifest.validate_package(),
            Err(CapabilityProfileError::UnsupportedPluginAbi { version: 99 })
        ));
    }

    #[test]
    fn in_process_requires_exact_hash_and_governance_restart() {
        let mut manifest = PluginManifest::new("notes", "1.0.0");
        manifest.mode = PluginExecutionMode::InProcess;
        assert!(matches!(
            manifest.validate_package(),
            Err(CapabilityProfileError::InvalidPluginHash { .. })
        ));

        let hash = "a".repeat(64);
        manifest.binary_sha256 = Some(hash.clone());
        assert!(matches!(
            manifest.validate_package(),
            Err(CapabilityProfileError::InProcessApprovalRequired { .. })
        ));
        manifest.in_process_approval = Some(InProcessGovernanceApproval {
            proposal_id: "proposal-1".to_string(),
            reviewer: "operator".to_string(),
            approved_fingerprint: hash,
            restart_epoch: 1,
        });
        manifest.validate_package().expect("approved package");
        assert_eq!(
            manifest.security_state(),
            PluginSecurityState::SecurityDegraded
        );
    }

    #[test]
    fn allow_list_cannot_silently_expand_for_plugin_tools() {
        let catalog = vec![descriptor("plugin.notes", "plugin:notes")];
        let mut profile = AgentToolProfile::all();
        profile.enabled_tools = Some(BTreeSet::new());
        let mut manifest = PluginManifest::new("notes", "1.0.0");
        manifest.tool_names.insert("plugin.notes".to_string());
        profile.plugins.insert("notes".to_string(), manifest);
        assert!(matches!(
            profile.resolve(&catalog),
            Err(CapabilityProfileError::PluginToolNotEnabled { .. })
        ));
    }
}
