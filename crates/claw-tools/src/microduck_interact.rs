//! Operator-socket toggle tools for the Microduck interaction features.
//!
//! The official daemon exposes the theremin and chorale switches as JSON-RPC
//! calls on the operator socket (`robot.theremin`, `robot.chorale`;
//! duck-ipc-proto/src/lib.rs:790,802 at reference commit
//! d13be2c1a2f4b1e0b0e499b08b92f870518b1384). The agent channel is a new
//! file added by `integrations/microduck/robotd-agent.patch`
//! (`robotd/src/agent.rs`; `agent.control`, `agent.observe`, `agent.applied`,
//! `agent.acquire` and the `agent.move`/`agent.stop` pair dispatch at
//! `robotd/src/agent.rs:532,534,590,593,631`, and an `agent.release_manual`
//! handler sits in the patch's main.rs), and none of these methods carries
//! these toggles. Both switches are idempotent in both directions and
//! the daemon answers with its own in-band door verdict
//! (`accepted`/`reason`, duck-ipc-proto/src/lib.rs:2565-2569, 5385-5389),
//! which these tools report verbatim instead of turning into a transport
//! outcome.
//!
//! Both tools are assembled registry-level only for now: production wiring
//! into `RuntimeServices` (registration, capability grant, manifest) is a
//! follow-up lane item, mirroring how the motion tool landed. pet_detect and
//! endurance have no socket surface in the official daemon and are excluded
//! from this tool face.

use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use claw_api::{
    ClawError, Result, Tool, ToolCompletionEvidence, ToolLocalWorkLifetime, ToolPolicyHint,
    ToolRecoveryCapabilities, ToolRisk, ToolSemantics,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

/// Registered tool name of the theremin toggle.
pub const THEREMIN_TOOL: &str = "microduck_theremin";
/// Registered tool name of the chorale toggle.
pub const CHORALE_TOOL: &str = "microduck_chorale";
/// Official operator-socket method (duck-ipc-proto/src/lib.rs:790).
pub const THEREMIN_METHOD: &str = "robot.theremin";
/// Official operator-socket method (duck-ipc-proto/src/lib.rs:802).
pub const CHORALE_METHOD: &str = "robot.chorale";
/// Deadline covering one operator-socket connection, write and read.
pub const OPERATE_TIMEOUT_MS: u64 = 2_000;
/// Maximum response frame size, including the newline.
pub const MAX_RESPONSE_FRAME_BYTES: usize = 16 * 1024;

/// One operator-socket request/response exchange. The request is a
/// JSON-RPC line (`Request`, duck-ipc-proto/src/lib.rs:2132-2140) and the
/// reply must carry exactly one of `result` or `error`
/// (`Response`, duck-ipc-proto/src/lib.rs:2272-2280).
async fn call_operator(socket: &Path, method: &'static str, params: Value) -> Result<Value> {
    let request = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    let mut frame = serde_json::to_vec(&request)
        .map_err(|error| ClawError::Tool(format!("{method}: {error}")))?;
    frame.push(b'\n');
    let exchange = async {
        let mut stream = tokio::net::UnixStream::connect(socket)
            .await
            .map_err(|error| ClawError::Io(format!("{method}: {error}")))?;
        stream
            .write_all(&frame)
            .await
            .map_err(|error| ClawError::Io(format!("{method}: {error}")))?;
        let mut reader =
            BufReader::with_capacity(1024, stream).take((MAX_RESPONSE_FRAME_BYTES + 1) as u64);
        let mut reply = Vec::new();
        reader
            .read_until(b'\n', &mut reply)
            .await
            .map_err(|error| ClawError::Io(format!("{method}: {error}")))?;
        if reply.len() > MAX_RESPONSE_FRAME_BYTES || reply.last() != Some(&b'\n') {
            return Err(ClawError::Tool(format!(
                "{method}: oversized or incomplete operator response"
            )));
        }
        parse_operator_reply(method, &reply)
    };
    tokio::time::timeout(Duration::from_millis(OPERATE_TIMEOUT_MS), exchange)
        .await
        .map_err(|_| {
            ClawError::Timeout(format!("{method} timed out after {OPERATE_TIMEOUT_MS} ms"))
        })?
}

/// Validate one operator response envelope and unwrap its result.
fn parse_operator_reply(method: &'static str, reply: &[u8]) -> Result<Value> {
    let mut response: serde_json::Map<String, Value> = serde_json::from_slice(reply)
        .map_err(|error| ClawError::Tool(format!("{method}: {error}")))?;
    if response.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || response.get("id").and_then(Value::as_u64) != Some(1)
    {
        return Err(ClawError::Tool(format!(
            "{method}: unexpected operator response version or id"
        )));
    }
    match (response.remove("result"), response.remove("error")) {
        (Some(result), None) => Ok(result),
        (None, Some(error)) => {
            let code = error.get("code").and_then(Value::as_i64);
            let message = error.get("message").and_then(Value::as_str).unwrap_or("");
            Err(ClawError::Tool(format!(
                "{method} refused ({code:?}): {message}"
            )))
        }
        _ => Err(ClawError::Tool(format!(
            "{method}: operator response must contain exactly one of result or error"
        ))),
    }
}

/// Project the daemon's toggle verdict. `accepted` is the in-band door
/// decision (`ThereminResult`/`ChoraleResult`), not a transport outcome; a
/// missing or non-boolean `accepted` means the answer shape is not what the
/// official protocol defines and is refused instead of guessed.
fn toggle_output(
    tool: &'static str,
    active: bool,
    piece: Option<u8>,
    result: Value,
) -> Result<String> {
    let accepted = result
        .get("accepted")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            ClawError::Tool(format!(
                "{tool}: operator answer has no boolean accepted field"
            ))
        })?;
    let reason = result.get("reason").and_then(Value::as_str);
    let mut output = serde_json::Map::new();
    output.insert("tool".into(), json!(tool));
    output.insert("active".into(), json!(active));
    if let Some(piece) = piece {
        output.insert("piece".into(), json!(piece));
    }
    output.insert("accepted".into(), json!(accepted));
    if let Some(reason) = reason {
        output.insert("reason".into(), json!(reason));
    }
    Ok(Value::Object(output).to_string())
}

/// Shared Tool plumbing for both toggles: capability, semantics, recovery.
/// The official calls are idempotent in both directions
/// (duck-ipc-proto/src/lib.rs:2553-2554, 5373-5374) but remain externally
/// visible mode changes.
fn toggle_semantics() -> ToolSemantics {
    ToolSemantics {
        read_only: false,
        idempotent: true,
        destructive: false,
        external_side_effect: true,
        safety_action: false,
    }
}

fn toggle_recovery() -> ToolRecoveryCapabilities {
    ToolRecoveryCapabilities {
        // Each invocation owns its connection; the synchronous operator
        // answer proves the dispatch ended.
        local_work: ToolLocalWorkLifetime::FutureOwnsWork,
        completion: ToolCompletionEvidence::ExecutionFinished,
        ..ToolRecoveryCapabilities::default()
    }
}

fn active_argument(arguments: &Value) -> Result<bool> {
    arguments
        .get("active")
        .and_then(Value::as_bool)
        .ok_or_else(|| ClawError::Tool("missing or invalid active".to_string()))
}

/// Pick up or put down the Microduck theremin over the operator socket.
pub struct MicroduckThereminTool {
    socket: PathBuf,
}

impl MicroduckThereminTool {
    /// Bind the tool to the host-selected operator socket. Socket
    /// reachability is checked per invocation.
    #[must_use]
    pub fn new(socket: PathBuf) -> Self {
        Self { socket }
    }
}

#[async_trait]
impl Tool for MicroduckThereminTool {
    fn name(&self) -> &str {
        THEREMIN_TOOL
    }

    fn description(&self) -> &str {
        "Pick up or put down the Microduck theremin mode over the operator socket; the daemon answers with its own door verdict (no voice, no depth frames, or the feature switched off). Registry-level tool; production assembly pending."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "active": {
                    "type": "boolean",
                    "description": "true picks the instrument up, false puts it down; idempotent both ways"
                }
            },
            "required": ["active"]
        })
    }

    async fn execute(&self, arguments: Value) -> Result<String> {
        let active = active_argument(&arguments)?;
        let result =
            call_operator(&self.socket, THEREMIN_METHOD, json!({ "active": active })).await?;
        toggle_output(THEREMIN_TOOL, active, None, result)
    }

    fn classify(&self, arguments: &Value) -> ToolRisk {
        if arguments.get("active").and_then(Value::as_bool).is_some() {
            ToolRisk::Medium
        } else {
            ToolRisk::Critical
        }
    }

    fn category(&self) -> &str {
        "robot"
    }

    fn policy_hint(&self) -> ToolPolicyHint {
        ToolPolicyHint::Device
    }

    fn required_capabilities(&self) -> Vec<&'static str> {
        vec!["device-write"]
    }

    fn required_capabilities_for(&self, _arguments: &Value) -> Vec<&'static str> {
        vec!["device-write"]
    }

    fn semantics_for(&self, _arguments: &Value) -> ToolSemantics {
        toggle_semantics()
    }

    fn semantics(&self) -> ToolSemantics {
        toggle_semantics()
    }

    fn recovery_capabilities_for(&self, _arguments: &Value) -> ToolRecoveryCapabilities {
        toggle_recovery()
    }
}

/// Start or stop listening for a Microduck chorale over the operator socket.
pub struct MicroduckChoraleTool {
    socket: PathBuf,
}

impl MicroduckChoraleTool {
    /// Bind the tool to the host-selected operator socket. Socket
    /// reachability is checked per invocation.
    #[must_use]
    pub fn new(socket: PathBuf) -> Self {
        Self { socket }
    }

    /// The optional conducting piece; the follower sings what the
    /// conductor's beacon names regardless, so a piece only pins the choice
    /// of a conductor (duck-ipc-proto/src/lib.rs:5375-5379).
    fn piece_argument(arguments: &Value) -> Result<Option<u8>> {
        match arguments.get("piece") {
            None => Ok(None),
            Some(value) => value
                .as_u64()
                .and_then(|piece| u8::try_from(piece).ok())
                .map(Some)
                .ok_or_else(|| {
                    ClawError::Tool("invalid piece; expected an integer 0..=255".to_string())
                }),
        }
    }
}

#[async_trait]
impl Tool for MicroduckChoraleTool {
    fn name(&self) -> &str {
        CHORALE_TOOL
    }

    fn description(&self) -> &str {
        "Start or stop listening for a Microduck chorale over the operator socket; the daemon refuses when there is no voice, no radio, or the robot has not opted in (the [chorale] accept configuration defaults to false). Registry-level tool; production assembly pending."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "active": {
                    "type": "boolean",
                    "description": "true starts listening for other ducks, false stops and falls silent; idempotent both ways"
                },
                "piece": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": 255,
                    "description": "optional: pin which piece this robot picks when it conducts; a follower always sings the conductor's piece"
                }
            },
            "required": ["active"]
        })
    }

    async fn execute(&self, arguments: Value) -> Result<String> {
        let active = active_argument(&arguments)?;
        let piece = Self::piece_argument(&arguments)?;
        let mut params = json!({ "active": active });
        if let Some(piece) = piece {
            params["piece"] = json!(piece);
        }
        let result = call_operator(&self.socket, CHORALE_METHOD, params).await?;
        toggle_output(CHORALE_TOOL, active, piece, result)
    }

    fn classify(&self, arguments: &Value) -> ToolRisk {
        if arguments.get("active").and_then(Value::as_bool).is_some() {
            ToolRisk::Medium
        } else {
            ToolRisk::Critical
        }
    }

    fn category(&self) -> &str {
        "robot"
    }

    fn policy_hint(&self) -> ToolPolicyHint {
        ToolPolicyHint::Device
    }

    fn required_capabilities(&self) -> Vec<&'static str> {
        vec!["device-write"]
    }

    fn required_capabilities_for(&self, _arguments: &Value) -> Vec<&'static str> {
        vec!["device-write"]
    }

    fn semantics_for(&self, _arguments: &Value) -> ToolSemantics {
        toggle_semantics()
    }

    fn semantics(&self) -> ToolSemantics {
        toggle_semantics()
    }

    fn recovery_capabilities_for(&self, _arguments: &Value) -> ToolRecoveryCapabilities {
        toggle_recovery()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::{AuditLogger, PolicyGate, ToolRegistry};
    use claw_api::{Action, ActionKind, ExecutionRequest, ExecutionState};
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    use super::*;

    fn request(name: &str, arguments: Value) -> ExecutionRequest {
        ExecutionRequest::new(
            "trace",
            "toggle test",
            Action::new("action", ActionKind::Custom(name.into()), name, arguments),
        )
    }

    async fn expect_no_connection(listener: &UnixListener) {
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(25), listener.accept())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn descriptors_denied_without_device_write_and_socket_stays_silent() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("robotd.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let tools: Vec<Arc<dyn Tool>> = vec![
            Arc::new(MicroduckThereminTool::new(socket.clone())),
            Arc::new(MicroduckChoraleTool::new(socket)),
        ];
        let registry = ToolRegistry::with_tools(tools);
        let descriptors = registry.descriptors();
        assert_eq!(descriptors.len(), 2);
        for descriptor in &descriptors {
            assert_eq!(descriptor.required_capabilities, ["device-write"]);
            assert!(!descriptor.semantics.read_only);
            assert!(descriptor.semantics.idempotent);
            assert!(descriptor.semantics.external_side_effect);
        }
        let no_capabilities = PolicyGate::default().with_capabilities(std::iter::empty::<&str>());
        for (name, arguments) in [
            (THEREMIN_TOOL, json!({"active": true})),
            (CHORALE_TOOL, json!({"active": false, "piece": 1})),
        ] {
            let denied = registry
                .dispatch(&request(name, arguments), &no_capabilities)
                .await;
            assert_eq!(denied.state, ExecutionState::Denied);
        }
        expect_no_connection(&listener).await;
    }

    #[tokio::test]
    async fn audit_log_contains_both_toggle_tool_names_for_refused_dispatch() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("robotd.sock");
        let log_path = directory.path().join("audit.jsonl");
        let logger = Arc::new(AuditLogger::new(log_path.clone()).unwrap());
        let tools: Vec<Arc<dyn Tool>> = vec![
            Arc::new(MicroduckThereminTool::new(socket.clone())),
            Arc::new(MicroduckChoraleTool::new(socket)),
        ];
        let registry = ToolRegistry::with_tools(tools).with_audit_logger(logger);
        let no_capabilities = PolicyGate::default().with_capabilities(std::iter::empty::<&str>());
        for (name, arguments) in [
            (THEREMIN_TOOL, json!({"active": true})),
            (CHORALE_TOOL, json!({"active": false})),
        ] {
            let denied = registry
                .dispatch(&request(name, arguments), &no_capabilities)
                .await;
            assert_eq!(denied.state, ExecutionState::Denied);
        }
        let contents = std::fs::read_to_string(log_path).unwrap();
        assert!(contents.contains(THEREMIN_TOOL), "{contents}");
        assert!(contents.contains(CHORALE_TOOL), "{contents}");
    }

    #[tokio::test]
    async fn theremin_toggle_reports_the_daemon_verdict_on_one_connection_per_call() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("robotd.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let fake = tokio::spawn(async move {
            for (params, reply) in [
                (
                    json!({"active": true}),
                    "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"accepted\":true}}\n",
                ),
                (
                    json!({"active": false}),
                    "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"accepted\":false,\"reason\":\"no depth frames\"}}\n",
                ),
            ] {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(&line).unwrap(),
                    json!({"jsonrpc":"2.0","id":1,"method":"robot.theremin","params":params})
                );
                stream.get_mut().write_all(reply.as_bytes()).await.unwrap();
                // The tool closes instead of keeping the connection open.
                let mut line = String::new();
                assert_eq!(stream.read_line(&mut line).await.unwrap(), 0);
            }
        });
        let theremin = MicroduckThereminTool::new(socket.clone());
        let up = theremin.execute(json!({"active": true})).await.unwrap();
        let down = theremin.execute(json!({"active": false})).await.unwrap();
        fake.await.unwrap();
        let up: Value = serde_json::from_str(&up).unwrap();
        assert_eq!(up["tool"], THEREMIN_TOOL);
        assert_eq!(up["active"], true);
        assert_eq!(up["accepted"], true);
        assert!(up["reason"].is_null());
        let down: Value = serde_json::from_str(&down).unwrap();
        assert_eq!(down["accepted"], false);
        assert_eq!(down["reason"], "no depth frames");
    }

    #[tokio::test]
    async fn chorale_toggle_sends_optional_piece_and_reports_the_verdict() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("robotd.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let fake = tokio::spawn(async move {
            for (params, reply) in [
                (
                    json!({"active": true, "piece": 2}),
                    "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"accepted\":true}}\n",
                ),
                (
                    json!({"active": false}),
                    "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"accepted\":false,\"reason\":\"the robot has not opted in\"}}\n",
                ),
            ] {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(&line).unwrap(),
                    json!({"jsonrpc":"2.0","id":1,"method":"robot.chorale","params":params})
                );
                stream.get_mut().write_all(reply.as_bytes()).await.unwrap();
                let mut line = String::new();
                assert_eq!(stream.read_line(&mut line).await.unwrap(), 0);
            }
        });
        let chorale = MicroduckChoraleTool::new(socket.clone());
        let with_piece = chorale
            .execute(json!({"active": true, "piece": 2}))
            .await
            .unwrap();
        let without_piece = chorale.execute(json!({"active": false})).await.unwrap();
        fake.await.unwrap();
        let with_piece: Value = serde_json::from_str(&with_piece).unwrap();
        assert_eq!(with_piece["tool"], CHORALE_TOOL);
        assert_eq!(with_piece["piece"], 2);
        assert_eq!(with_piece["accepted"], true);
        let without_piece: Value = serde_json::from_str(&without_piece).unwrap();
        assert!(without_piece.get("piece").is_none());
        assert_eq!(without_piece["accepted"], false);
        assert_eq!(without_piece["reason"], "the robot has not opted in");
    }

    #[tokio::test]
    async fn invalid_arguments_fail_before_any_connection() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("robotd.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let theremin = MicroduckThereminTool::new(socket.clone());
        let chorale = MicroduckChoraleTool::new(socket);
        for arguments in [json!({}), json!({"active": "yes"})] {
            assert!(theremin.execute(arguments).await.is_err());
        }
        for arguments in [
            json!({"piece": 1}),
            json!({"active": true, "piece": 256}),
            json!({"active": true, "piece": -1}),
        ] {
            assert!(chorale.execute(arguments).await.is_err());
        }
        expect_no_connection(&listener).await;
    }

    #[tokio::test]
    async fn missing_socket_fails_instead_of_fabricating_success() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("absent-robotd.sock");
        let theremin = MicroduckThereminTool::new(socket);
        let outcome = theremin.execute(json!({"active": true})).await;
        assert!(
            matches!(outcome, Err(ClawError::Io(_))),
            "a missing socket must surface as I/O failure: {outcome:?}"
        );
    }

    #[tokio::test]
    async fn daemon_refusals_and_malformed_frames_surface_as_failures() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("robotd.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let fake = tokio::spawn(async move {
            for reply in [
                "{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":-32000,\"message\":\"off\"}}\n",
                "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"accepted\":true}}\n",
                "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"accepted\":true},\"error\":null}\n",
                "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"accepted\":true}}",
            ] {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(&line).unwrap()["method"],
                    "robot.theremin"
                );
                stream.get_mut().write_all(reply.as_bytes()).await.unwrap();
                drop(stream);
            }
        });
        let theremin = MicroduckThereminTool::new(socket);
        let expectations = [
            // The refusal message carries the daemon code as the Option
            // debug form and the daemon text verbatim.
            "refused (Some(-32000)): off",
            "unexpected operator response version or id",
            "exactly one of result or error",
            "oversized or incomplete operator response",
        ];
        for expected in expectations {
            let error = theremin.execute(json!({"active": true})).await.unwrap_err();
            assert!(
                error.to_string().contains(expected),
                "expected \"{expected}\" in: {error}"
            );
        }
        fake.await.unwrap();
    }

    #[tokio::test]
    async fn refusal_message_preserves_the_daemon_code_and_text() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("robotd.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let fake = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            stream
                .get_mut()
                .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":-32000,\"message\":\"no voice\"}}\n")
                .await
                .unwrap();
            drop(stream);
        });
        let chorale = MicroduckChoraleTool::new(socket);
        let error = chorale.execute(json!({"active": true})).await.unwrap_err();
        fake.await.unwrap();
        assert!(
            error
                .to_string()
                .contains("refused (Some(-32000)): no voice")
        );
    }
}
