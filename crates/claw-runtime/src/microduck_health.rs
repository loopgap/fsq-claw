//! Read-only Microduck health tool assembled by the trusted host.

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use claw_api::{ClawError, Tool, ToolPolicyHint, ToolRisk, ToolSemantics};
use serde_json::{Value, json};

pub(crate) struct MicroduckHealthTool {
    pub(crate) socket: PathBuf,
}

#[async_trait]
impl Tool for MicroduckHealthTool {
    fn name(&self) -> &str {
        "microduck_health"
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
        let health =
            claw_device_bridge::microduck::read_health(&self.socket, Duration::from_secs(2))
                .await
                .map_err(|error| ClawError::Tool(format!("robot.health: {error}")))?;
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
        vec!["device-read"]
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
        let registry = ToolRegistry::with_tools(vec![Arc::new(MicroduckHealthTool { socket })]);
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
        let health: Value = serde_json::from_str(&result.output).unwrap();
        assert_eq!(health["healthy"], false);
        assert_eq!(health["degraded"], true);
        assert!(health["cpu_temp_c"].is_null());
        assert_eq!(health["reason"], "offline");
    }
}
