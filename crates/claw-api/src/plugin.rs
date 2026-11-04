//! Versioned protocol contracts for hosted native plugins.
//!
//! These types are deliberately transport-neutral. The runtime may carry them
//! over a Windows named pipe or a Unix domain socket, but the wire payload and
//! its validation remain identical across hosts.

use crate::{ToolOutput, ToolRisk, ToolSemantics};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const HOSTED_PLUGIN_PROTOCOL_VERSION: u16 = 1;

/// One model-visible tool exported by a hosted plugin.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HostedPluginToolDescriptor {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub category: String,
    #[serde(default)]
    pub requires_confirmation: bool,
    #[serde(default)]
    pub required_capabilities: Vec<String>,
    #[serde(default)]
    pub risk: ToolRisk,
    #[serde(default)]
    pub semantics: ToolSemantics,
}

// serde_json::Value has a total, structural equality relation for the
// schema payload; the marker lets manifests remain usable as ordered config
// snapshots without exposing the JSON value to ordering or hashing.
impl Eq for HostedPluginToolDescriptor {}

/// Authenticated invocation envelope sent from the host broker to a plugin.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HostedPluginInvokeRequest {
    pub protocol_version: u16,
    pub plugin_id: String,
    pub tool_name: String,
    pub trace_id: String,
    pub action_id: String,
    pub capability_token: String,
    pub arguments: Value,
}

impl HostedPluginInvokeRequest {
    #[must_use]
    pub fn is_supported(&self) -> bool {
        self.protocol_version == HOSTED_PLUGIN_PROTOCOL_VERSION
            && !self.plugin_id.is_empty()
            && !self.tool_name.is_empty()
            && !self.trace_id.is_empty()
            && !self.action_id.is_empty()
            && !self.capability_token.is_empty()
    }
}

/// Structured response returned by a hosted plugin.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HostedPluginInvokeResponse {
    pub protocol_version: u16,
    pub output: ToolOutput,
}

impl HostedPluginInvokeResponse {
    #[must_use]
    pub fn is_supported(&self) -> bool {
        self.protocol_version == HOSTED_PLUGIN_PROTOCOL_VERSION
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invoke_envelope_requires_all_host_identity_fields() {
        let mut request = HostedPluginInvokeRequest {
            protocol_version: HOSTED_PLUGIN_PROTOCOL_VERSION,
            plugin_id: "notes".to_string(),
            tool_name: "notes.search".to_string(),
            trace_id: "trace".to_string(),
            action_id: "action".to_string(),
            capability_token: "token".to_string(),
            arguments: serde_json::json!({}),
        };
        assert!(request.is_supported());
        request.capability_token.clear();
        assert!(!request.is_supported());
    }
}
