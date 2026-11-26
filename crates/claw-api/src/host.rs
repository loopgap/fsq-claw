//! Private NDJSON protocol between the headless host and its gateway.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Current version of the private host protocol.
pub const HOST_PROTOCOL_VERSION: u8 = 1;
/// Version carrying the trusted reception time and deadline for a new run.
pub const HOST_BUDGET_PROTOCOL_VERSION: u8 = 2;
/// Maximum encoded request size, including the newline delimiter.
pub const HOST_REQUEST_BYTES: usize = 256 * 1024;
/// Maximum encoded response size, including the newline delimiter.
pub const HOST_FRAME_BYTES: usize = 1024 * 1024;
/// Prefix identifying a bounded v2 model request.
pub const MODEL_BUDGET_PREFIX: &[u8; 2] = b"2\n";
/// Maximum encoded size of the model budget header.
pub const MODEL_BUDGET_HEADER_BYTES: usize = 4096;
/// Private gateway liveness probe; it never forwards to a model.
pub const MODEL_IDENTITY_PING_PREFIX: &[u8; 2] = b"P\n";
/// Number of hexadecimal characters in one liveness nonce.
pub const MODEL_IDENTITY_NONCE_BYTES: usize = 32;

/// Derive the private control socket beside the ordinary host socket.
#[must_use]
pub fn control_socket_path(socket: &Path) -> Option<PathBuf> {
    let mut name = socket.file_stem()?.to_os_string();
    name.push(".control.sock");
    Some(socket.parent()?.join(name))
}

/// Requested operating-system resource profile.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ResourceProfile {
    /// Restrict the service to read-only diagnostics.
    #[default]
    Diagnostic,
    /// Require the configured full-group limit and independent control domain.
    Full,
    /// Require the configured restricted-group limit and independent control domain.
    Restricted,
}

impl ResourceProfile {
    /// Read the shared profile setting; an absent setting selects diagnostics.
    pub fn from_environment() -> Result<Self, String> {
        match std::env::var("FSQ_RESOURCE_PROFILE") {
            Ok(value) => match value.as_str() {
                "diagnostic" => Ok(Self::Diagnostic),
                "full" => Ok(Self::Full),
                "restricted" => Ok(Self::Restricted),
                _ => Err("FSQ_RESOURCE_PROFILE 必须是 diagnostic、full 或 restricted".into()),
            },
            Err(std::env::VarError::NotPresent) => Ok(Self::Diagnostic),
            Err(std::env::VarError::NotUnicode(_)) => {
                Err("FSQ_RESOURCE_PROFILE 必须是有效文本".into())
            }
        }
    }
}

/// Observed resource-group conditions; `None` means unknown, not zero.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostResourceStatus {
    pub profile: ResourceProfile,
    pub online_allowed: bool,
    pub memory_limit_bytes: Option<u64>,
    pub memory_available_bytes: Option<u64>,
    pub pids_limit: Option<u64>,
    pub daemon_isolated: Option<bool>,
    pub peer_shares_memory_group: Option<bool>,
    pub peer_profile_matches: Option<bool>,
    pub swap_disabled: Option<bool>,
    pub message: String,
}

/// One operation on a connection authenticated by the host.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostRequest {
    pub version: u8,
    pub principal: String,
    pub op: HostOperation,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub body: Value,
}

/// Reception and deadline measured against the Linux boot clock.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HostBudget {
    pub boot_id: String,
    pub received_uptime_ms: u64,
    pub deadline_uptime_ms: u64,
    #[serde(default)]
    pub resource_profile: ResourceProfile,
}

/// A v2 start request whose budget was created by a trusted entry point.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostRequestV2 {
    pub version: u8,
    pub principal: String,
    pub op: HostOperation,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub body: Value,
    pub budget: HostBudget,
}

/// Trusted model-call identity, deadline and byte limits for the private socket.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ModelBudget {
    pub call_id: String,
    pub trace_id: String,
    pub boot_id: String,
    pub deadline_uptime_ms: u64,
    pub max_request_bytes: usize,
    pub max_response_bytes: usize,
}

/// Operations supported by the headless host.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HostOperation {
    Runtime,
    Start,
    Snapshot,
    Confirm,
    Cancel,
    Ack,
    Events,
    /// Read-only validation and projection of a fixed explicit skill plan.
    SkillPreview,
    /// Read original run accounting and metadata without executing new work.
    RunDiagnostics,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostSkillPreview {
    pub agent_id: String,
    pub invocations: Vec<crate::SkillInvocation>,
}

/// Operator decision bound to the state displayed by the client.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostConfirmation {
    pub approved: bool,
    pub snapshot_fingerprint: String,
    pub sequence: u64,
}

/// Operator request to cancel the named run.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostCancellation {
    pub reason: String,
}

/// One reply or event. The payload type depends on the operation and frame kind.
#[derive(Debug, Serialize, Deserialize)]
pub struct HostFrame<T> {
    #[serde(rename = "type")]
    pub kind: HostFrameKind,
    pub data: T,
}

/// How a host frame should be interpreted by the recipient.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HostFrameKind {
    Result,
    Error,
    Snapshot,
    Event,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_preview_preserves_the_explicit_body_and_rejects_unknown_fields() {
        let request: HostRequest = serde_json::from_value(serde_json::json!({"version":1,"principal":"operator","op":"skill_preview","body":{"agent_id":"default-agent","invocations":[{"skill":"inspect","arguments":{}}]}})).unwrap();
        assert_eq!(request.op, HostOperation::SkillPreview);
        let preview: HostSkillPreview = serde_json::from_value(request.body).unwrap();
        crate::skill::validate_invocations(&preview.invocations).unwrap();
        assert!(
            serde_json::from_value::<HostSkillPreview>(
                serde_json::json!({"agent_id":"default-agent","invocations":[],"force":true})
            )
            .is_err()
        );
    }

    #[test]
    fn host_v1_keeps_existing_request_and_frame_names() -> serde_json::Result<()> {
        let raw = r#"{"version":1,"principal":"operator","op":"events","run_id":"run-1"}"#;
        let request: HostRequest = serde_json::from_str(raw)?;
        assert_eq!(request.op, HostOperation::Events);
        assert!(request.body.is_null());
        assert_eq!(serde_json::to_string(&request)?, raw);

        let frame = HostFrame {
            kind: HostFrameKind::Snapshot,
            data: serde_json::json!({"sequence": 5}),
        };
        assert_eq!(
            serde_json::to_string(&frame)?,
            r#"{"type":"snapshot","data":{"sequence":5}}"#,
        );
        Ok(())
    }

    #[test]
    fn host_v2_budget_does_not_relax_v1_or_accept_unknown_fields() -> serde_json::Result<()> {
        let raw = r#"{"version":2,"principal":"operator","op":"start","body":{},"budget":{"boot_id":"boot","received_uptime_ms":100,"deadline_uptime_ms":35100}}"#;
        let request: HostRequestV2 = serde_json::from_str(raw)?;
        assert_eq!(request.version, HOST_BUDGET_PROTOCOL_VERSION);
        assert_eq!(request.budget.deadline_uptime_ms, 35_100);
        assert!(serde_json::from_str::<HostRequest>(raw).is_err());
        assert!(serde_json::from_str::<HostRequestV2>(
            r#"{"version":2,"principal":"operator","op":"start","body":{},"budget":{"boot_id":"boot","received_uptime_ms":100,"deadline_uptime_ms":35100,"extra":1}}"#
        )
        .is_err());
        Ok(())
    }

    #[test]
    fn control_socket_is_derived_without_extra_configuration() {
        assert_eq!(
            control_socket_path(Path::new("/tmp/private/runtime.sock")),
            Some(PathBuf::from("/tmp/private/runtime.control.sock"))
        );
        assert_eq!(
            control_socket_path(Path::new("/tmp/private/runtime")),
            Some(PathBuf::from("/tmp/private/runtime.control.sock"))
        );
    }
}
