//! Retained kernel-isolation/probe tests for the Microduck health tool.
//!
//! The production tool lives in `claw-microduck`. This module keeps the
//! assertions that depend on the runtime `ExecutionKernel`; registry-fixture
//! behavior assertions live in the extension crate's dev-dependency tests.

#[cfg(all(feature = "robot", unix))]
#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use claw_api::microduck::HEALTH_TOOL;
    use claw_api::{Action, ActionKind, ExecutionRequest, ExecutionState};
    use claw_microduck::health::MicroduckHealthTool;
    use claw_tools::PolicyGate;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    use crate::ExecutionKernel;

    fn request(arguments: serde_json::Value) -> ExecutionRequest {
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
    async fn failed_health_queries_are_isolated_then_probed_without_inventing_health() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("robotd.sock");
        let kernel = ExecutionKernel::with_tools(
            vec![Arc::new(MicroduckHealthTool::new(socket.clone()))],
            PolicyGate::default().with_capabilities(["device-read"]),
        );
        let failed = kernel.dispatch(request(serde_json::json!({}))).await;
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
                serde_json::from_str::<serde_json::Value>(&line).unwrap(),
                serde_json::json!({"jsonrpc":"2.0","id":1,"method":"robot.health"})
            );
            stream
                .get_mut()
                .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"healthy\":false,\"degraded\":true,\"reason\":\"offline\"}}\n")
                .await
                .unwrap();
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
