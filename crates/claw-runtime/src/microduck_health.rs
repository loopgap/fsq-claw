//! Read-only Microduck health tool assembled by the trusted host.

use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use claw_api::microduck::{HEALTH_CAPABILITY, HEALTH_TIMEOUT_MS, HEALTH_TOOL};
use claw_api::{ClawError, Tool, ToolPolicyHint, ToolRisk, ToolSemantics};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(crate) struct MicroduckHealthTool {
    pub(crate) socket: PathBuf,
    pub(crate) resource_id: String,
}

impl MicroduckHealthTool {
    pub(crate) fn new(socket: PathBuf) -> Self {
        let resource_id = format!(
            "microduck-health:{:x}",
            Sha256::digest(socket.as_os_str().as_bytes())
        );
        Self {
            socket,
            resource_id,
        }
    }
    async fn read_health(&self) -> Result<claw_device_bridge::microduck::RobotHealth, ClawError> {
        claw_device_bridge::microduck::read_health(
            &self.socket,
            Duration::from_millis(HEALTH_TIMEOUT_MS),
        )
        .await
        .map_err(|error| {
            let message = format!("robot.health: {error}");
            match error {
                claw_device_bridge::DeviceError::TimedOut(_) => ClawError::Timeout(message),
                claw_device_bridge::DeviceError::Io(_)
                | claw_device_bridge::DeviceError::ConnectionFailed(_)
                | claw_device_bridge::DeviceError::ReadFailed(_)
                | claw_device_bridge::DeviceError::WriteFailed(_)
                | claw_device_bridge::DeviceError::NotConnected => ClawError::Io(message),
                _ => ClawError::Tool(message),
            }
        })
    }
}

#[async_trait]
impl Tool for MicroduckHealthTool {
    fn physical_resource(&self) -> Option<&str> {
        Some(&self.resource_id)
    }
    fn name(&self) -> &str {
        HEALTH_TOOL
    }

    fn description(&self) -> &str {
        "Read the Microduck robotd health verdict and available measurements"
    }

    fn parameters(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }

    async fn execute(&self, arguments: Value) -> Result<String, ClawError> {
        if !arguments.as_object().is_some_and(serde_json::Map::is_empty) {
            return Err(ClawError::Tool(
                "microduck_health takes no arguments".into(),
            ));
        }
        let health = self.read_health().await?;
        Ok(json!({
            "healthy": health.healthy,
            "degraded": health.degraded,
            "reason": health.reason,
            "cpu_temp_c": health.cpu_temp_c,
        })
        .to_string())
    }

    fn classify(&self, _arguments: &Value) -> ToolRisk {
        ToolRisk::Low
    }

    fn category(&self) -> &str {
        "robot"
    }

    fn policy_hint(&self) -> ToolPolicyHint {
        ToolPolicyHint::Device
    }

    fn required_capabilities(&self) -> Vec<&'static str> {
        vec![HEALTH_CAPABILITY]
    }

    fn semantics(&self) -> ToolSemantics {
        ToolSemantics {
            read_only: true,
            idempotent: true,
            destructive: false,
            external_side_effect: false,
            safety_action: false,
        }
    }

    fn recovery_capabilities_for(&self, _arguments: &Value) -> claw_api::ToolRecoveryCapabilities {
        claw_api::ToolRecoveryCapabilities {
            local_work: claw_api::ToolLocalWorkLifetime::FutureOwnsWork,
            completion: claw_api::ToolCompletionEvidence::ExecutionFinished,
            ..claw_api::ToolRecoveryCapabilities::default()
        }
    }

    fn health_probe_supported(&self) -> bool {
        true
    }

    async fn probe_health(&self) -> Result<(), ClawError> {
        self.read_health().await.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use claw_api::{Action, ActionKind, ExecutionRequest, ExecutionState};
    use claw_tools::{PolicyGate, ToolRegistry};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    use super::*;

    fn request(arguments: Value) -> ExecutionRequest {
        ExecutionRequest::new(
            "trace",
            "read health",
            Action::new(
                "action",
                ActionKind::Custom("microduck_health".into()),
                "microduck_health",
                arguments,
            ),
        )
    }

    #[tokio::test]
    async fn registry_requires_device_read_and_uses_only_host_socket() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("robotd.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let registry = ToolRegistry::with_tools(vec![Arc::new(MicroduckHealthTool::new(socket))]);
        let manifest = claw_api::microduck::MicroduckManifest::health_only();
        let descriptors = registry.descriptors();
        assert_eq!(descriptors.len(), 1);
        let descriptor = &descriptors[0];
        assert_eq!(descriptor.name, manifest.health.tool);
        assert_eq!(
            descriptor.required_capabilities,
            [manifest.health.capability]
        );
        assert_eq!(
            descriptor.parameters,
            json!({"type": "object", "properties": {}, "additionalProperties": false})
        );
        assert!(descriptor.semantics.read_only);
        assert!(descriptor.semantics.idempotent);
        assert!(!descriptor.semantics.external_side_effect);
        assert_eq!(manifest.health.method, claw_api::microduck::HEALTH_METHOD);
        assert_eq!(manifest.health.timeout_ms, 2_000);
        assert_eq!(manifest.health.max_response_frame_bytes, 16_384);
        assert!(!manifest.motion_available);
        let no_capability = PolicyGate::default().with_capabilities(std::iter::empty::<&str>());
        let read_capability = PolicyGate::default().with_capabilities(["device-read"]);

        let denied = registry.dispatch(&request(json!({})), &no_capability).await;
        assert_eq!(denied.state, ExecutionState::Denied);
        let invalid = registry
            .dispatch(&request(json!({"path": "/tmp/other"})), &read_capability)
            .await;
        assert_eq!(invalid.state, ExecutionState::Failed);
        assert!(
            tokio::time::timeout(Duration::from_millis(25), listener.accept())
                .await
                .is_err()
        );

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&line).unwrap(),
                json!({"jsonrpc": "2.0", "id": 1, "method": "robot.health"})
            );
            stream.get_mut().write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"healthy\":false,\"degraded\":true,\"reason\":\"offline\"}}\n").await.unwrap();
        });
        let result = registry
            .dispatch(&request(json!({})), &read_capability)
            .await;
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.state, ExecutionState::Succeeded);
        let health = result.output.structured_value().unwrap();
        assert_eq!(health["healthy"], false);
        assert_eq!(health["degraded"], true);
        assert!(health["cpu_temp_c"].is_null());
        assert_eq!(health["reason"], "offline");
    }

    #[tokio::test]
    async fn failed_health_queries_are_isolated_then_probed_without_inventing_health() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("robotd.sock");
        let kernel = crate::ExecutionKernel::with_tools(
            vec![Arc::new(MicroduckHealthTool::new(socket.clone()))],
            PolicyGate::default().with_capabilities(["device-read"]),
        );
        let failed = kernel.dispatch(request(json!({}))).await;
        assert_eq!(failed.state, ExecutionState::Failed);
        assert_eq!(kernel.recovery_status().isolated_tools, 1);
        assert_eq!(kernel.recovery_status().failures, 3);

        let listener = UnixListener::bind(&socket).unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&line).unwrap(),
                json!({"jsonrpc":"2.0", "id":1, "method":"robot.health"})
            );
            stream.get_mut().write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"healthy\":false,\"degraded\":true,\"reason\":\"offline\"}}\n").await.unwrap();
        });
        let budget = claw_api::budget::TaskBudget::new(
            claw_api::budget::ResourceLimits::default(),
            std::time::Instant::now(),
        )
        .unwrap();
        assert!(!kernel.probe_tool(HEALTH_TOOL, budget).await.unwrap());
        server.await.unwrap();
        assert_eq!(kernel.recovery_status().probes, 1);
        assert_eq!(kernel.recovery_status().isolated_tools, 1);
    }
}
