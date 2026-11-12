//! Read-only access to Microduck's local robotd health endpoint.

use claw_api::microduck::{HEALTH_METHOD, MAX_HEALTH_FRAME_BYTES};
use serde::Deserialize;
use serde_json::{Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

use crate::DeviceError;

/// Default socket on a Microduck. The simulator uses a socket in its state directory.
pub const ROBOTD_SOCKET: &str = "/run/robotd.sock";

/// Health reported by robotd for its update health check.
#[derive(Debug, Deserialize, PartialEq)]
pub struct RobotHealth {
    /// Whether the daemon reports healthy operation.
    pub healthy: bool,
    /// Whether an unhealthy verdict is attributed to the board. Older daemons omit this flag.
    #[serde(default)]
    pub degraded: bool,
    /// Daemon-provided explanation, if present.
    pub reason: Option<String>,
    /// SoC temperature in Celsius, when available.
    pub cpu_temp_c: Option<f64>,
}

/// Query a host-selected robotd socket once. The deadline covers connect, write and read.
///
/// # Errors
/// Returns an error on timeout, I/O failure, invalid response or remote refusal.
#[cfg(unix)]
pub async fn read_health(
    socket: &std::path::Path,
    timeout: std::time::Duration,
) -> Result<RobotHealth, DeviceError> {
    if timeout.is_zero() {
        return Err(DeviceError::TimedOut(timeout));
    }
    tokio::time::timeout(timeout, async {
        let stream = tokio::net::UnixStream::connect(socket).await?;
        exchange_health(stream).await
    })
    .await
    .map_err(|_| DeviceError::TimedOut(timeout))?
}

/// Send one fixed, read-only health request on an already connected stream.
/// The caller owns the deadline and must use a fresh stream with no pending request.
pub async fn exchange_health(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
) -> Result<RobotHealth, DeviceError> {
    // One request per connection, so the ID is scoped to that connection.
    let request = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{HEALTH_METHOD}\"}}\n");
    stream.write_all(request.as_bytes()).await?;
    let mut reader =
        BufReader::with_capacity(1024, stream).take((MAX_HEALTH_FRAME_BYTES + 1) as u64);
    let mut frame = Vec::new();
    reader.read_until(b'\n', &mut frame).await?;
    if frame.len() > MAX_HEALTH_FRAME_BYTES || frame.last() != Some(&b'\n') {
        return Err(DeviceError::InvalidMessage(
            "oversized or incomplete robot.health response".into(),
        ));
    }

    let mut response: Map<String, Value> = serde_json::from_slice(&frame)
        .map_err(|error| DeviceError::InvalidMessage(error.to_string()))?;
    if response.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || response.get("id").and_then(Value::as_u64) != Some(1)
    {
        return Err(DeviceError::InvalidMessage(
            "unexpected robot.health response version or ID".into(),
        ));
    }

    match (response.remove("result"), response.remove("error")) {
        (Some(result), None) => serde_json::from_value(result)
            .map_err(|error| DeviceError::InvalidMessage(error.to_string())),
        (None, Some(error)) => {
            #[derive(Deserialize)]
            struct RpcError {
                code: i32,
                message: String,
            }
            let error: RpcError = serde_json::from_value(error)
                .map_err(|error| DeviceError::InvalidMessage(error.to_string()))?;
            Err(DeviceError::RemoteRejected {
                code: error.code,
                message: error.message,
            })
        }
        _ => Err(DeviceError::InvalidMessage(
            "robot.health response must contain exactly one of result or error".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn exchange_with_reply(reply: &[u8]) -> Result<RobotHealth, DeviceError> {
        let (client, server) = tokio::io::duplex(256);
        let fake_robotd = async {
            let mut server = BufReader::new(server);
            let mut request = String::new();
            server.read_line(&mut request).await.unwrap();
            let request: Value = serde_json::from_str(&request).unwrap();
            assert_eq!(
                request,
                serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "robot.health"})
            );
            server.get_mut().write_all(reply).await.unwrap();
        };
        let (result, ()) = tokio::join!(exchange_health(client), fake_robotd);
        result
    }

    #[tokio::test]
    async fn preserves_daemon_verdict_and_missing_measurements() {
        let result = exchange_with_reply(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"healthy\":false,\"degraded\":true,\"reason\":\"no servo power\",\"bus\":{}}}\n",
        )
        .await
        .unwrap();
        assert!(!result.healthy);
        assert!(result.degraded);
        assert_eq!(result.reason.as_deref(), Some("no servo power"));
        assert_eq!(result.cpu_temp_c, None);
    }

    #[tokio::test]
    async fn rejects_invalid_frames_and_preserves_remote_refusal() {
        let mut oversized = vec![b' '; MAX_HEALTH_FRAME_BYTES];
        oversized.push(b'\n');
        let invalid_replies: &[&[u8]] = &[
            b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"healthy\":true}}\n",
            b"{\"jsonrpc\":\"1.0\",\"id\":1,\"result\":{\"healthy\":true}}\n",
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n",
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"healthy\":true},\"error\":null}\n",
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"healthy\":true}}",
            &oversized,
        ];
        for reply in invalid_replies {
            assert!(matches!(
                exchange_with_reply(reply).await,
                Err(DeviceError::InvalidMessage(_))
            ));
        }
        let refusal = exchange_with_reply(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":-32601,\"message\":\"method not found\"}}\n",
        )
        .await;
        assert!(matches!(
            refusal,
            Err(DeviceError::RemoteRejected { code: -32601, message }) if message == "method not found"
        ));
    }

    #[tokio::test]
    async fn missing_degraded_field_defaults_to_false() {
        let result =
            exchange_with_reply(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"healthy\":true}}\n")
                .await
                .unwrap();
        assert!(result.healthy);
        // Older daemons omit the flag; absence means "not degraded", not an
        // error, and the other optional measurements stay absent too.
        assert!(!result.degraded);
        assert_eq!(result.reason, None);
        assert_eq!(result.cpu_temp_c, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn zero_timeout_read_health_is_refused_without_touching_the_socket() {
        // The guard returns before any connection attempt, so a nonexistent
        // path proves the refusal is local rather than I/O.
        let result = read_health(
            std::path::Path::new("/nonexistent-robotd.sock"),
            std::time::Duration::ZERO,
        )
        .await;
        assert!(matches!(result, Err(DeviceError::TimedOut(_))));
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "requires the official duck-sim or a bench robotd socket"]
    async fn reads_running_robotd() {
        let socket = std::env::var_os("FSQ_MICRODUCK_TEST_SOCKET")
            .expect("set FSQ_MICRODUCK_TEST_SOCKET to the robotd socket");
        let health = read_health(
            std::path::Path::new(&socket),
            std::time::Duration::from_secs(1),
        )
        .await
        .expect("robotd must answer robot.health");
        eprintln!("{health:?}");
    }
}
