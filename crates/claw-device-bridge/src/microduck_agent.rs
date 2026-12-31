//! Typed client for the separate Microduck Agent socket.
//!
//! An accepted action was queued; it does not establish physical execution or rest.

use std::time::Duration;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

const MAX_FRAME: usize = 65_536;

/// An observation tagged with robotd's monotonic clock and session.
#[derive(Debug, Deserialize, PartialEq)]
pub struct Observation<T = RobotState> {
    /// Daemon session identifier.
    pub session: String,
    /// Observation sequence.
    pub observation: u64,
    /// Capture time in daemon monotonic milliseconds.
    pub captured_ms: u64,
    /// State provided by robotd, when available.
    pub state: Option<T>,
}

/// Selected fields from a robotd state frame; absent fields are not measurements.
#[derive(Debug, Deserialize, PartialEq)]
pub struct RobotState {
    /// Requested and limited control intent, when reported.
    #[serde(rename = "move")]
    pub movement: Option<MoveState>,
    /// Control loop statistics, when reported.
    #[serde(rename = "loop")]
    pub control_loop: Option<LoopState>,
    /// Measured joint velocities; absent or empty means not reported, not zero.
    #[serde(default, deserialize_with = "nonempty_velocities")]
    pub velocities: Option<Vec<f64>>,
}

fn nonempty_velocities<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<f64>>, D::Error> {
    Ok(Option::<Vec<f64>>::deserialize(deserializer)?.filter(|values| !values.is_empty()))
}

/// Requested and limited velocity intent; neither field proves physical movement.
#[derive(Debug, Deserialize, PartialEq)]
pub struct MoveState {
    /// Requested velocity intent.
    pub requested: [f64; 3],
    /// Control intent after limiting; not a measured physical result.
    pub applied: [f64; 3],
    /// Reasons for limiting, empty when none were reported.
    #[serde(default)]
    pub limited_by: Vec<String>,
}

/// Measured control loop statistics.
#[derive(Debug, Deserialize, PartialEq)]
pub struct LoopState {
    /// Achieved loop rate, zero until the first window closes.
    pub hz: f64,
    /// Cumulative ticks that exceeded their deadline.
    pub missed: u64,
}

/// An exclusive lease bound to this connection.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Lease {
    /// Daemon session identifier.
    pub session: String,
    /// Lease identifier.
    pub lease: String,
    /// Expiry time in daemon monotonic milliseconds.
    pub expires_ms: u64,
}

/// A motion request. Deadlines use the daemon's monotonic clock.
#[derive(Debug, Clone, Serialize)]
pub struct MoveAction {
    /// Unique action identifier.
    pub action_id: String,
    /// Monotonically increasing action sequence.
    pub sequence: u64,
    /// Deadline in daemon monotonic milliseconds.
    pub deadline_ms: u64,
    /// Observation sequence on which the action is based.
    pub observation: u64,
    /// Forward velocity.
    pub vx: f32,
    /// Lateral velocity.
    pub vy: f32,
    /// Yaw velocity.
    pub vyaw: f32,
}

/// A stop request. Deadlines use the daemon's monotonic clock.
#[derive(Debug, Serialize)]
pub struct StopAction {
    /// Unique action identifier.
    pub action_id: String,
    /// Monotonically increasing action sequence.
    pub sequence: u64,
    /// Deadline in daemon monotonic milliseconds.
    pub deadline_ms: u64,
}

/// An acknowledgment that robotd accepted an action into its queue.
#[derive(Debug, Deserialize, PartialEq)]
pub struct Accepted {
    /// Identifier supplied by the caller.
    pub action_id: String,
    /// Always true for a valid acknowledgment.
    pub accepted: bool,
}

/// A fake control-cycle write associated with a move action.
///
/// This does not prove that the requested velocity affected the joint targets.
#[derive(Debug, Deserialize, PartialEq)]
pub struct Applied {
    /// Daemon session identifier.
    pub session: String,
    /// Lease associated with the action.
    pub lease: String,
    /// Action identifier.
    pub action_id: String,
    /// Action sequence.
    pub sequence: u64,
    /// Observation sequence on which the action was based.
    pub observation: u64,
    /// Control-cycle write time in daemon monotonic milliseconds.
    pub applied_ms: u64,
}

/// Failure while communicating with the Agent socket.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    /// The input cannot be encoded safely.
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// The connection or its lease is no longer usable.
    #[error("agent connection or lease unavailable")]
    Unavailable,
    /// The daemon explicitly refused the request.
    #[error("agent request rejected ({code}): {message}")]
    Rejected {
        /// Daemon error code.
        code: i32,
        /// Daemon error message.
        message: String,
    },
    /// Read-only request failed or response was invalid.
    #[error("agent communication failed: {0}")]
    Communication(String),
    /// An action may have been sent but no trustworthy acknowledgment was received.
    #[error("action {action_id} has an uncertain result: {reason}")]
    Uncertain {
        /// Action that must not be automatically retried.
        action_id: String,
        /// Communication or protocol failure.
        reason: String,
    },
}

/// One connection, with at most one request in flight and one connection-bound lease.
pub struct AgentClient<S> {
    stream: Option<BufReader<S>>,
    timeout: Duration,
    next_id: u64,
    lease: Option<Lease>,
}

#[cfg(unix)]
impl AgentClient<tokio::net::UnixStream> {
    /// Connect to the host-selected Agent socket.
    ///
    /// # Errors
    /// Fails on a zero timeout, connection failure, or timeout.
    pub async fn connect(path: &std::path::Path, timeout: Duration) -> Result<Self, AgentError> {
        if timeout.is_zero() {
            return Err(AgentError::InvalidInput("timeout must be nonzero".into()));
        }
        let stream = tokio::time::timeout(timeout, tokio::net::UnixStream::connect(path))
            .await
            .map_err(|_| AgentError::Communication("connect timed out".into()))?
            .map_err(|error| AgentError::Communication(error.to_string()))?;
        Ok(Self::new(stream, timeout))
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AgentClient<S> {
    fn new(stream: S, timeout: Duration) -> Self {
        Self {
            stream: Some(BufReader::new(stream)),
            timeout,
            next_id: 1,
            lease: None,
        }
    }

    /// Read the current observation.
    ///
    /// # Errors
    /// Returns a communication, protocol, or daemon refusal error.
    pub async fn observe(&mut self) -> Result<Observation, AgentError> {
        self.observe_as().await
    }

    /// Read the same observation with a caller-selected projection of the state frame.
    ///
    /// # Errors
    /// Returns a communication, protocol, state decoding, or daemon refusal error.
    pub async fn observe_as<T: DeserializeOwned>(&mut self) -> Result<Observation<T>, AgentError> {
        let observation: Observation<T> = self.request("agent.observe", json!({}), None).await?;
        if observation.session.is_empty() {
            self.invalidate();
            return Err(AgentError::Communication(
                "empty observation session".into(),
            ));
        }
        Ok(observation)
    }

    /// Read the latest fake control-cycle write, if one is retained.
    ///
    /// A missing or overwritten record cannot prove an action was applied.
    /// This endpoint is available only on a compatible fake daemon.
    ///
    /// # Errors
    /// Returns a communication, protocol, or daemon refusal error.
    pub async fn applied(&mut self) -> Result<Option<Applied>, AgentError> {
        #[derive(Deserialize)]
        struct Response {
            applied: Option<Applied>,
        }
        let response: Response = self.request("agent.applied", json!({}), None).await?;
        Ok(response.applied)
    }

    /// Acquire a lease bound to this connection.
    ///
    /// # Errors
    /// Returns an error if a lease is already held or the request fails.
    pub async fn acquire(&mut self) -> Result<&Lease, AgentError> {
        if self.lease.is_some() {
            return Err(AgentError::InvalidInput("lease already held".into()));
        }
        let lease: Lease = self.request("agent.acquire", json!({}), None).await?;
        if lease.session.is_empty() || lease.lease.is_empty() {
            self.invalidate();
            return Err(AgentError::Communication("empty lease or session".into()));
        }
        self.lease = Some(lease);
        self.lease.as_ref().ok_or(AgentError::Unavailable)
    }

    /// Extend this connection's existing lease to an absolute daemon-clock expiry.
    ///
    /// The daemon enforces its 1,000 ms horizon. This never extends an action deadline.
    /// No request is retried; a lost reply or cancellation invalidates local control.
    ///
    /// # Errors
    /// Rejects a non-increasing expiry, an unavailable lease, or daemon/protocol failure.
    pub async fn renew(&mut self, expires_ms: u64) -> Result<&Lease, AgentError> {
        let lease = self.lease.as_ref().ok_or(AgentError::Unavailable)?;
        if expires_ms <= lease.expires_ms {
            return Err(AgentError::InvalidInput(
                "lease expiry must increase".into(),
            ));
        }
        let params = json!({
            "session": lease.session, "lease": lease.lease, "expires_ms": expires_ms,
        });
        // Remove local authority before awaiting so cancellation cannot retain it.
        let lease = self.lease.take().ok_or(AgentError::Unavailable)?;
        let response: Result<Lease, AgentError> = self.request("agent.renew", params, None).await;
        match response {
            Ok(renewed) => {
                if renewed.session != lease.session
                    || renewed.lease != lease.lease
                    || renewed.expires_ms != expires_ms
                {
                    self.invalidate();
                    return Err(AgentError::Communication("invalid lease renewal".into()));
                }
                self.lease = Some(renewed);
                self.lease.as_ref().ok_or(AgentError::Unavailable)
            }
            Err(error) => {
                if matches!(&error, AgentError::Rejected { .. }) && self.stream.is_some() {
                    self.lease = Some(lease);
                }
                Err(error)
            }
        }
    }

    /// Submit a motion once. The acknowledgment only means it was queued.
    ///
    /// # Errors
    /// An uncertain error means the action must not be automatically retried.
    pub async fn move_action(&mut self, action: MoveAction) -> Result<Accepted, AgentError> {
        if action.action_id.trim().is_empty()
            || ![action.vx, action.vy, action.vyaw]
                .iter()
                .all(|v| v.is_finite())
        {
            return Err(AgentError::InvalidInput(
                "empty action ID or non-finite velocity".into(),
            ));
        }
        let id = action.action_id.clone();
        let params = self.action_params(&action)?;
        self.action_request("agent.move", params, &id).await
    }

    /// Submit a stop once; a valid acknowledgment revokes the local lease.
    ///
    /// # Errors
    /// An uncertain error means the action must not be automatically retried.
    pub async fn stop(&mut self, action: StopAction) -> Result<Accepted, AgentError> {
        if action.action_id.trim().is_empty() {
            return Err(AgentError::InvalidInput("empty action ID".into()));
        }
        let id = action.action_id.clone();
        let params = self.action_params(&action)?;
        let result = self.action_request("agent.stop", params, &id).await;
        if result.is_ok() {
            self.lease = None;
        }
        result
    }

    fn action_params(&self, action: &impl Serialize) -> Result<Value, AgentError> {
        let lease = self.lease.as_ref().ok_or(AgentError::Unavailable)?;
        let mut params =
            serde_json::to_value(action).map_err(|e| AgentError::InvalidInput(e.to_string()))?;
        let object = params
            .as_object_mut()
            .ok_or_else(|| AgentError::InvalidInput("action is not an object".into()))?;
        object.insert("session".into(), json!(lease.session));
        object.insert("lease".into(), json!(lease.lease));
        Ok(params)
    }

    async fn action_request(
        &mut self,
        method: &str,
        params: Value,
        action_id: &str,
    ) -> Result<Accepted, AgentError> {
        let ack: Accepted = self.request(method, params, Some(action_id)).await?;
        if !ack.accepted || ack.action_id != action_id {
            self.invalidate();
            return Err(AgentError::Uncertain {
                action_id: action_id.into(),
                reason: "invalid action acknowledgment".into(),
            });
        }
        Ok(ack)
    }

    fn invalidate(&mut self) {
        self.stream = None;
        self.lease = None;
    }

    async fn request<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Value,
        action_id: Option<&str>,
    ) -> Result<T, AgentError> {
        let id = self.next_id;
        let next = id
            .checked_add(1)
            .ok_or_else(|| AgentError::InvalidInput("request IDs exhausted".into()))?;
        let mut frame = serde_json::to_vec(
            &json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}),
        )
        .map_err(|e| AgentError::InvalidInput(e.to_string()))?;
        frame.push(b'\n');
        if frame.len() > MAX_FRAME {
            return Err(AgentError::InvalidInput("request frame too large".into()));
        }
        let mut stream = self.stream.take().ok_or(AgentError::Unavailable)?;
        self.next_id = next;
        // Taking the stream before awaiting also closes it if the future is cancelled.
        let exchange = async {
            stream
                .get_mut()
                .write_all(&frame)
                .await
                .map_err(|e| e.to_string())?;
            let mut reply = Vec::new();
            (&mut stream)
                .take((MAX_FRAME + 1) as u64)
                .read_until(b'\n', &mut reply)
                .await
                .map_err(|e| e.to_string())?;
            if reply.len() > MAX_FRAME || reply.last() != Some(&b'\n') {
                return Err("oversized or incomplete response".to_string());
            }
            let mut response: Map<String, Value> =
                serde_json::from_slice(&reply).map_err(|e| e.to_string())?;
            if response.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
                || response.get("id").and_then(Value::as_u64) != Some(id)
            {
                return Err("unexpected response version or ID".to_string());
            }
            match (response.remove("result"), response.remove("error")) {
                (Some(result), None) => serde_json::from_value(result)
                    .map(Ok)
                    .map_err(|e| e.to_string()),
                (None, Some(error)) => {
                    #[derive(Deserialize)]
                    struct RpcError {
                        code: i32,
                        message: String,
                    }
                    let error: RpcError =
                        serde_json::from_value(error).map_err(|e| e.to_string())?;
                    Ok(Err(AgentError::Rejected {
                        code: error.code,
                        message: error.message,
                    }))
                }
                _ => Err("response must contain exactly one of result or error".to_string()),
            }
        };
        match tokio::time::timeout(self.timeout, exchange).await {
            Ok(Ok(result)) => {
                self.stream = Some(stream);
                result
            }
            outcome => {
                self.lease = None;
                let reason = match outcome {
                    Ok(Err(reason)) => reason,
                    _ => "request timed out".into(),
                };
                Err(match action_id {
                    Some(action_id) => AgentError::Uncertain {
                        action_id: action_id.into(),
                        reason,
                    },
                    None => AgentError::Communication(reason),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::DuplexStream;

    fn client() -> (AgentClient<DuplexStream>, BufReader<DuplexStream>) {
        let (client, server) = tokio::io::duplex(MAX_FRAME * 2);
        (
            AgentClient::new(client, Duration::from_secs(1)),
            BufReader::new(server),
        )
    }

    async fn respond(
        server: &mut BufReader<DuplexStream>,
        id: u64,
        method: &str,
        reply: &str,
    ) -> Value {
        let mut line = String::new();
        server.read_line(&mut line).await.unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["id"], id);
        assert_eq!(request["jsonrpc"], "2.0");
        assert_eq!(request["method"], method);
        server.get_mut().write_all(reply.as_bytes()).await.unwrap();
        request["params"].clone()
    }

    fn motion() -> MoveAction {
        MoveAction {
            action_id: "move-1".into(),
            sequence: 3,
            deadline_ms: 90,
            observation: 4,
            vx: 0.2,
            vy: 0.0,
            vyaw: 0.0,
        }
    }

    #[tokio::test]
    async fn connection_uses_lease_and_reports_only_queue_acceptance() {
        let (mut client, mut server) = client();
        let fake = async {
            respond(&mut server, 1, "agent.observe", "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"session\":\"boot\",\"observation\":4,\"captured_ms\":10,\"state\":{\"move\":{\"requested\":[0.2,0,0],\"applied\":[0.1,0,0],\"limited_by\":[\"speed\"]},\"loop\":{\"hz\":50.0,\"missed\":2},\"velocities\":[0.3]}}}\n").await;
            respond(&mut server, 2, "agent.acquire", "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"session\":\"boot\",\"lease\":\"lease\",\"expires_ms\":80}}\n").await;
            let params = respond(&mut server, 3, "agent.move", "{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"action_id\":\"move-1\",\"accepted\":true}}\n").await;
            assert_eq!(params["session"], "boot");
            assert_eq!(params["lease"], "lease");
            assert_eq!(params["observation"], 4);
            respond(&mut server, 4, "agent.stop", "{\"jsonrpc\":\"2.0\",\"id\":4,\"result\":{\"action_id\":\"stop-1\",\"accepted\":true}}\n").await;
        };
        let caller = async {
            let observation = client.observe().await.unwrap();
            assert_eq!(observation.observation, 4);
            let state = observation.state.unwrap();
            let movement = state.movement.unwrap();
            assert_eq!(movement.requested, [0.2, 0.0, 0.0]);
            assert_eq!(movement.applied, [0.1, 0.0, 0.0]);
            assert_eq!(movement.limited_by, ["speed"]);
            assert_eq!(
                state.control_loop.unwrap(),
                LoopState {
                    hz: 50.0,
                    missed: 2
                }
            );
            assert_eq!(state.velocities, Some(vec![0.3]));
            assert_eq!(client.acquire().await.unwrap().lease, "lease");
            assert_eq!(
                client.move_action(motion()).await.unwrap(),
                Accepted {
                    action_id: "move-1".into(),
                    accepted: true
                }
            );
            client
                .stop(StopAction {
                    action_id: "stop-1".into(),
                    sequence: 4,
                    deadline_ms: 95,
                })
                .await
                .unwrap();
            assert!(matches!(
                client.move_action(motion()).await,
                Err(AgentError::Unavailable)
            ));
        };
        tokio::join!(fake, caller);
    }

    #[test]
    fn missing_state_and_empty_joint_velocities_remain_unreported() {
        for state in [
            json!(null),
            json!({}),
            json!({"velocities": []}),
            json!({"velocities": null}),
        ] {
            let observation: Observation = serde_json::from_value(json!({
                "session": "s", "observation": 1, "captured_ms": 2, "state": state
            }))
            .unwrap();
            if let Some(state) = observation.state {
                assert!(state.movement.is_none());
                assert!(state.control_loop.is_none());
                assert!(state.velocities.is_none());
            }
        }
        let observation: Observation = serde_json::from_value(json!({
            "session": "s", "observation": 1, "captured_ms": 2
        }))
        .unwrap();
        assert!(observation.state.is_none());
        assert!(
            serde_json::from_value::<Observation>(json!({
                "session": "s", "observation": 1, "captured_ms": 2,
                "state": {"move": {"requested": [1, 2], "applied": [0, 0, 0]}}
            }))
            .is_err()
        );
    }

    #[tokio::test]
    async fn applied_reports_only_the_retained_fake_write() {
        let (mut client, mut server) = client();
        let fake = async {
            respond(
                &mut server,
                1,
                "agent.applied",
                "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"applied\":null}}\n",
            )
            .await;
            respond(
                &mut server,
                2,
                "agent.applied",
                "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"applied\":{\"session\":\"s\",\"lease\":\"l\",\"action_id\":\"move-1\",\"sequence\":3,\"observation\":4,\"applied_ms\":10}}}\n",
            )
            .await;
        };
        let caller = async {
            assert_eq!(client.applied().await.unwrap(), None);
            assert_eq!(
                client.applied().await.unwrap(),
                Some(Applied {
                    session: "s".into(),
                    lease: "l".into(),
                    action_id: "move-1".into(),
                    sequence: 3,
                    observation: 4,
                    applied_ms: 10,
                })
            );
        };
        tokio::join!(fake, caller);
    }

    #[tokio::test]
    async fn invalid_ack_disconnect_and_oversized_frame_are_uncertain_without_retry() {
        let mut oversized = " ".repeat(MAX_FRAME);
        oversized.push('\n');
        for reply in [
            "{\"jsonrpc\":\"2.0\",\"id\":99,\"result\":{\"action_id\":\"move-1\",\"accepted\":true}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"action_id\":\"move-1\",\"accepted\":false}}\n",
            "",
            &oversized,
        ] {
            let (mut client, mut server) = client();
            let fake = async {
                respond(&mut server, 1, "agent.acquire", "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"session\":\"s\",\"lease\":\"l\",\"expires_ms\":20}}\n").await;
                respond(&mut server, 2, "agent.move", reply).await;
                drop(server);
            };
            let caller = async {
                client.acquire().await.unwrap();
                assert!(matches!(
                    client.move_action(motion()).await,
                    Err(AgentError::Uncertain { .. })
                ));
                assert!(matches!(
                    client.move_action(motion()).await,
                    Err(AgentError::Unavailable)
                ));
            };
            tokio::join!(fake, caller);
        }
    }

    #[tokio::test]
    async fn refusal_is_preserved_and_bad_input_is_not_sent() {
        let (mut client, mut server) = client();
        let fake = async {
            respond(&mut server, 1, "agent.acquire", "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"session\":\"s\",\"lease\":\"l\",\"expires_ms\":20}}\n").await;
            respond(&mut server, 2, "agent.move", "{\"jsonrpc\":\"2.0\",\"id\":2,\"error\":{\"code\":-32001,\"message\":\"refused\"}}\n").await;
        };
        let caller = async {
            client.acquire().await.unwrap();
            let mut bad = motion();
            bad.vx = f32::NAN;
            assert!(matches!(
                client.move_action(bad).await,
                Err(AgentError::InvalidInput(_))
            ));
            let mut oversized = motion();
            oversized.action_id = "x".repeat(MAX_FRAME);
            assert!(matches!(
                client.move_action(oversized).await,
                Err(AgentError::InvalidInput(_))
            ));
            assert!(matches!(
                client.move_action(motion()).await,
                Err(AgentError::Rejected { code: -32001, .. })
            ));
        };
        tokio::join!(fake, caller);
    }

    #[tokio::test]
    async fn cancelled_action_closes_connection_and_cannot_be_replayed() {
        let (mut client, mut server) = client();
        let fake = async {
            respond(&mut server, 1, "agent.acquire", "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"session\":\"s\",\"lease\":\"l\",\"expires_ms\":20}}\n").await;
            let mut line = String::new();
            server.read_line(&mut line).await.unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&line).unwrap()["method"],
                "agent.move"
            );
            line.clear();
            assert_eq!(server.read_line(&mut line).await.unwrap(), 0);
        };
        let caller = async {
            client.acquire().await.unwrap();
            assert!(
                tokio::time::timeout(Duration::from_millis(30), client.move_action(motion()))
                    .await
                    .is_err()
            );
            assert!(matches!(
                client.move_action(motion()).await,
                Err(AgentError::Unavailable)
            ));
        };
        tokio::join!(fake, caller);
    }

    #[tokio::test]
    async fn action_timeout_returns_uncertain_and_revokes_connection() {
        let (mut client, mut server) = client();
        client.timeout = Duration::from_millis(50);
        let fake = async {
            respond(&mut server, 1, "agent.acquire", "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"session\":\"s\",\"lease\":\"l\",\"expires_ms\":20}}\n").await;
            let mut line = String::new();
            server.read_line(&mut line).await.unwrap();
            line.clear();
            assert_eq!(server.read_line(&mut line).await.unwrap(), 0);
        };
        let caller = async {
            client.acquire().await.unwrap();
            assert!(matches!(
                client.move_action(motion()).await,
                Err(AgentError::Uncertain { .. })
            ));
            assert!(matches!(
                client.move_action(motion()).await,
                Err(AgentError::Unavailable)
            ));
        };
        tokio::join!(fake, caller);
    }

    /// The safe-stop path must match the move path's recovery semantics: a
    /// lost, refused, or timed-out acknowledgment surfaces as an uncertain
    /// result carrying the action id, kills the connection, and the client
    /// never resends the stop on its own.
    #[tokio::test]
    async fn stop_lost_reply_invalid_ack_and_timeout_are_uncertain_without_resend() {
        for (case, timeout_ms) in [
            ("no_reply", None),
            ("accepted_false", None),
            ("timeout", Some(50)),
        ] {
            let (mut client, mut server) = client();
            if let Some(timeout_ms) = timeout_ms {
                client.timeout = Duration::from_millis(timeout_ms);
            }
            let fake = async move {
                respond(
                    &mut server,
                    1,
                    "agent.acquire",
                    "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"session\":\"s\",\"lease\":\"l\",\"expires_ms\":20}}\n",
                )
                .await;
                let mut line = String::new();
                server.read_line(&mut line).await.unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["method"], "agent.stop");
                assert_eq!(request["params"]["action_id"], "stop-1");
                match case {
                    // Drop without replying: the client learns of the loss
                    // from the closed connection. A dropped server half
                    // cannot observe further frames, so the no-resend proof
                    // here is the client-side `Unavailable` below.
                    "no_reply" => drop(server),
                    // An explicit refusal still leaves the outcome unknown.
                    "accepted_false" => {
                        server
                            .get_mut()
                            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"action_id\":\"stop-1\",\"accepted\":false}}\n")
                            .await
                            .unwrap();
                        let mut line = String::new();
                        // The client closes instead of resending the stop.
                        assert_eq!(server.read_line(&mut line).await.unwrap(), 0);
                    }
                    // A silent daemon lets the client time out; the client
                    // closes instead of resending the stop.
                    "timeout" => {
                        let mut line = String::new();
                        assert_eq!(server.read_line(&mut line).await.unwrap(), 0);
                    }
                    _ => unreachable!(),
                }
            };
            let caller = async {
                client.acquire().await.unwrap();
                match client
                    .stop(StopAction {
                        action_id: "stop-1".into(),
                        sequence: 1,
                        deadline_ms: 90,
                    })
                    .await
                {
                    Err(AgentError::Uncertain { action_id, .. }) => {
                        assert_eq!(action_id, "stop-1");
                    }
                    other => panic!("expected an uncertain stop, got {other:?}"),
                }
                // The invalidated connection cannot carry a resend: the next
                // request fails before any frame is written.
                assert!(matches!(
                    client
                        .stop(StopAction {
                            action_id: "stop-1".into(),
                            sequence: 2,
                            deadline_ms: 90,
                        })
                        .await,
                    Err(AgentError::Unavailable)
                ));
            };
            tokio::join!(fake, caller);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn zero_timeout_connect_is_invalid_input() {
        // The guard returns before any connection attempt, so a nonexistent
        // path proves the refusal is local rather than I/O.
        let outcome = AgentClient::connect(
            std::path::Path::new("/nonexistent-robotd-agent.sock"),
            Duration::ZERO,
        )
        .await;
        assert!(matches!(outcome, Err(AgentError::InvalidInput(_))));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn connects_to_agent_unix_socket() {
        let path =
            std::env::temp_dir().join(format!("claw-agent-test-{}.sock", std::process::id()));
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let fake = async {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut request = String::new();
            stream.read_line(&mut request).await.unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&request).unwrap()["method"],
                "agent.observe"
            );
            stream.get_mut().write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"session\":\"s\",\"observation\":8,\"captured_ms\":9}}\n").await.unwrap();
        };
        let caller = async {
            let mut client = AgentClient::connect(&path, Duration::from_secs(1))
                .await
                .unwrap();
            assert_eq!(client.observe().await.unwrap().observation, 8);
        };
        tokio::join!(fake, caller);
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "requires an explicitly selected robotd --fake Agent socket"]
    async fn smoke_fake_robotd_agent_socket() {
        use std::os::unix::fs::FileTypeExt;

        let socket = std::env::var_os("FSQ_MICRODUCK_FAKE_AGENT_SOCKET")
            .expect("set FSQ_MICRODUCK_FAKE_AGENT_SOCKET to a robotd --fake socket");
        let socket = std::fs::canonicalize(socket).expect("fake Agent socket must exist");
        let tmp = std::fs::canonicalize("/tmp").expect("/tmp must exist");
        let workspace_tmp = std::fs::canonicalize(".tmp").ok();
        assert!(
            socket.starts_with(tmp)
                || workspace_tmp
                    .as_ref()
                    .is_some_and(|root| socket.starts_with(root)),
            "fake socket must be under /tmp or the workspace .tmp directory"
        );
        assert!(std::fs::metadata(&socket).unwrap().file_type().is_socket());

        let mut client = AgentClient::connect(&socket, Duration::from_secs(1))
            .await
            .expect("connect to fake Agent socket");
        let observation = client.observe().await.expect("observe fake robotd");
        let state = observation.state.as_ref().expect("fake robotd state");
        assert!(state.movement.is_some(), "fake robotd movement intent");
        assert!(state.control_loop.is_some(), "fake robotd loop statistics");
        let deadline_ms = observation.captured_ms.checked_add(200).unwrap();
        let lease = client.acquire().await.expect("acquire fake lease");
        assert_eq!(lease.session, observation.session);
        let lease_id = lease.lease.clone();
        let moved = client
            .move_action(MoveAction {
                action_id: "fake-smoke-move".into(),
                sequence: 1,
                deadline_ms,
                observation: observation.observation,
                vx: 0.01,
                vy: 0.0,
                vyaw: 0.0,
            })
            .await
            .expect("queue fake move");
        assert_eq!(moved.action_id, "fake-smoke-move");
        assert!(moved.accepted);
        let mut applied = None;
        for _ in 0..10 {
            if let Some(record) = client.applied().await.expect("read fake write")
                && record.action_id == "fake-smoke-move"
            {
                applied = Some(record);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let applied = applied.expect("fake control-cycle write must be observed");
        assert_eq!(applied.session, observation.session);
        assert_eq!(applied.lease, lease_id);
        assert_eq!(applied.sequence, 1);
        assert_eq!(applied.observation, observation.observation);
        assert!(applied.applied_ms >= observation.captured_ms);
        let stop_observation = client.observe().await.expect("observe before fake stop");
        let renewed_expiry_ms = stop_observation.captured_ms.checked_add(1_000).unwrap();
        let renewed = client
            .renew(renewed_expiry_ms)
            .await
            .expect("renew the original fake lease");
        assert_eq!(renewed.lease, lease_id);
        assert_eq!(renewed.expires_ms, renewed_expiry_ms);
        let stop_deadline_ms = stop_observation.captured_ms.checked_add(200).unwrap();
        let stopped = client
            .stop(StopAction {
                action_id: "fake-smoke-stop".into(),
                sequence: 2,
                deadline_ms: stop_deadline_ms,
            })
            .await
            .expect("queue fake stop");
        assert_eq!(stopped.action_id, "fake-smoke-stop");
        assert!(stopped.accepted);
    }

    #[tokio::test]
    async fn renewal_preserves_lease_identity_sequence_and_stop_revocation() {
        let (mut client, mut server) = client();
        let fake = async {
            respond(&mut server, 1, "agent.acquire", "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"session\":\"boot\",\"lease\":\"lease\",\"expires_ms\":80}}\n").await;
            let params = respond(&mut server, 2, "agent.renew", "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"session\":\"boot\",\"lease\":\"lease\",\"expires_ms\":200}}\n").await;
            assert_eq!(
                params,
                json!({"session":"boot","lease":"lease","expires_ms":200})
            );
            let params = respond(&mut server, 3, "agent.move", "{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"action_id\":\"move-1\",\"accepted\":true}}\n").await;
            assert_eq!(params["sequence"], 3);
            assert_eq!(params["deadline_ms"], 90);
            assert_eq!(params["observation"], 4);
            respond(&mut server, 4, "agent.stop", "{\"jsonrpc\":\"2.0\",\"id\":4,\"result\":{\"action_id\":\"stop-1\",\"accepted\":true}}\n").await;
        };
        let caller = async {
            let original = client.acquire().await.unwrap().clone();
            let renewed = client.renew(200).await.unwrap();
            assert_eq!(renewed.session, original.session);
            assert_eq!(renewed.lease, original.lease);
            assert_eq!(renewed.expires_ms, 200);
            client.move_action(motion()).await.unwrap();
            client
                .stop(StopAction {
                    action_id: "stop-1".into(),
                    sequence: 4,
                    deadline_ms: 95,
                })
                .await
                .unwrap();
            assert!(matches!(
                client.renew(300).await,
                Err(AgentError::Unavailable)
            ));
            assert_eq!(client.next_id, 5);
        };
        tokio::join!(fake, caller);
    }

    #[tokio::test]
    async fn renewal_invalid_input_sends_nothing_and_refusal_preserves_original_lease() {
        let (mut client, mut server) = client();
        let fake = async {
            respond(&mut server, 1, "agent.acquire", "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"session\":\"boot\",\"lease\":\"lease\",\"expires_ms\":80}}\n").await;
            respond(&mut server, 2, "agent.renew", "{\"jsonrpc\":\"2.0\",\"id\":2,\"error\":{\"code\":-32000,\"message\":\"expired or invalid control\"}}\n").await;
        };
        let caller = async {
            assert!(matches!(
                client.renew(200).await,
                Err(AgentError::Unavailable)
            ));
            let original = client.acquire().await.unwrap().clone();
            for expiry in [0, 79, 80] {
                assert!(matches!(
                    client.renew(expiry).await,
                    Err(AgentError::InvalidInput(_))
                ));
                assert_eq!(client.next_id, 2);
                assert_eq!(client.lease.as_ref(), Some(&original));
            }
            assert!(matches!(
                client.renew(200).await,
                Err(AgentError::Rejected { code: -32000, .. })
            ));
            assert_eq!(client.lease.as_ref(), Some(&original));
            assert_eq!(client.next_id, 3);
        };
        tokio::join!(fake, caller);
    }

    #[tokio::test]
    async fn invalid_renewal_response_revokes_control_without_retry() {
        for result in [
            json!({"session":"other","lease":"lease","expires_ms":200}),
            json!({"session":"boot","lease":"other","expires_ms":200}),
            json!({"session":"boot","lease":"lease","expires_ms":201}),
            json!({"session":"boot","lease":"lease","expires_ms":"200"}),
        ] {
            let (mut client, mut server) = client();
            let fake = async {
                respond(&mut server, 1, "agent.acquire", "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"session\":\"boot\",\"lease\":\"lease\",\"expires_ms\":80}}\n").await;
                let reply = json!({"jsonrpc":"2.0","id":2,"result":result}).to_string() + "\n";
                respond(&mut server, 2, "agent.renew", &reply).await;
                let mut line = String::new();
                assert_eq!(server.read_line(&mut line).await.unwrap(), 0);
            };
            let caller = async {
                client.acquire().await.unwrap();
                assert!(matches!(
                    client.renew(200).await,
                    Err(AgentError::Communication(_))
                ));
                assert!(client.lease.is_none() && client.stream.is_none());
                assert!(matches!(
                    client.move_action(motion()).await,
                    Err(AgentError::Unavailable)
                ));
                assert!(matches!(
                    client.renew(300).await,
                    Err(AgentError::Unavailable)
                ));
                assert_eq!(client.next_id, 3);
            };
            tokio::join!(fake, caller);
        }
    }

    #[tokio::test]
    async fn lost_and_cancelled_renewal_discard_authority_without_resending() {
        for cancelled in [false, true] {
            let (mut client, mut server) = client();
            client.timeout = Duration::from_millis(40);
            let received = tokio::sync::Notify::new();
            let fake = async {
                respond(&mut server, 1, "agent.acquire", "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"session\":\"boot\",\"lease\":\"lease\",\"expires_ms\":80}}\n").await;
                let mut line = String::new();
                server.read_line(&mut line).await.unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(&line).unwrap()["method"],
                    "agent.renew"
                );
                received.notify_one();
                line.clear();
                assert_eq!(server.read_line(&mut line).await.unwrap(), 0);
            };
            let caller = async {
                client.acquire().await.unwrap();
                if cancelled {
                    // Drop the pending renewal as soon as the peer has read it.
                    tokio::select! {
                        biased;
                        () = received.notified() => {}
                        _ = client.renew(200) => panic!("renewal completed before cancellation"),
                    }
                } else {
                    assert!(matches!(
                        client.renew(200).await,
                        Err(AgentError::Communication(_))
                    ));
                }
                assert!(client.lease.is_none() && client.stream.is_none());
                assert!(matches!(
                    client.move_action(motion()).await,
                    Err(AgentError::Unavailable)
                ));
                assert!(matches!(
                    client.acquire().await,
                    Err(AgentError::Unavailable)
                ));
                assert_eq!(client.next_id, 3);
            };
            tokio::join!(fake, caller);
        }
    }
}
