//! Core device abstraction trait and message types.

use async_trait::async_trait;
use claw_api::ToolLocalWorkLifetime;
use serde::{Deserialize, Serialize};
use std::time::Duration;

use crate::error::DeviceError;

/// Direction of a device message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Direction {
    /// Outbound: host → device.
    Tx,
    /// Inbound: device → host.
    Rx,
}

/// A message exchanged with a device.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceMessage {
    /// Raw payload bytes.
    pub payload: Vec<u8>,
    /// Direction of the message.
    pub direction: Direction,
    /// Optional transport-specific metadata.
    pub metadata: serde_json::Value,
}

impl DeviceMessage {
    /// Create a new outbound (Tx) message.
    pub fn tx(payload: impl Into<Vec<u8>>) -> Self {
        Self {
            payload: payload.into(),
            direction: Direction::Tx,
            metadata: serde_json::Value::Null,
        }
    }

    /// Create a new inbound (Rx) message.
    pub fn rx(payload: impl Into<Vec<u8>>) -> Self {
        Self {
            payload: payload.into(),
            direction: Direction::Rx,
            metadata: serde_json::Value::Null,
        }
    }

    /// Set metadata on this message.
    #[must_use]
    pub fn with_metadata(mut self, metadata: serde_json::Value) -> Self {
        self.metadata = metadata;
        self
    }
}

/// Information about a connected device.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// Human-readable device name.
    pub name: String,
    /// Transport type (for example, "tcp" or "udp").
    pub transport: String,
    /// Whether the device is currently connected.
    pub connected: bool,
    /// Device-specific metadata.
    pub metadata: serde_json::Value,
}

/// Async trait for device communication.
///
/// All implementations must:
/// - Respect the `timeout` parameter on every I/O operation
/// - Be cancellation-safe (`tokio::select`! compatible)
/// - Not panic on disconnect — return `DeviceError::NotConnected`
/// - Be Send + Sync (concurrent access from multiple tasks)
#[async_trait]
pub trait Device: Send + Sync {
    /// Connect to the device. Must be called before read/write.
    ///
    /// # Errors
    /// Returns `DeviceError::AlreadyConnected` if already connected.
    async fn connect(&mut self) -> Result<(), DeviceError>;

    /// Disconnect from the device. Safe to call if already disconnected.
    ///
    /// This takes `&self` so a runtime can close a type-erased, shared device
    /// after it has drained all users. Implementations must reject new I/O as
    /// soon as shutdown begins and release their transport resources.
    async fn disconnect(&self) -> Result<(), DeviceError>;

    /// Whether the device is currently connected.
    fn is_connected(&self) -> bool;

    /// Whether read and write futures own their local work until they return.
    ///
    /// A backend with detached work, including after a timeout or error, must
    /// return Unknown. This does not prove cancellation or a remote outcome;
    /// a trusted host must verify the backend before relying on its declaration.
    fn local_work_lifetime(&self) -> ToolLocalWorkLifetime {
        ToolLocalWorkLifetime::Unknown
    }

    /// Get device info (name, transport, connection status).
    fn info(&self) -> DeviceInfo;

    /// Write a message to the device with timeout.
    ///
    /// # Errors
    /// - `DeviceError::NotConnected` if not connected
    /// - `DeviceError::TimedOut` if write exceeds timeout
    /// - `DeviceError::WriteFailed` on transport error
    async fn write(&self, msg: &DeviceMessage, timeout: Duration) -> Result<(), DeviceError>;

    /// Read a message from the device with timeout.
    ///
    /// # Errors
    /// - `DeviceError::NotConnected` if not connected
    /// - `DeviceError::TimedOut` if no data within timeout
    /// - `DeviceError::ReadFailed` on transport error
    async fn read(&self, timeout: Duration) -> Result<DeviceMessage, DeviceError>;

    /// Write raw bytes and read response in one call (request-response pattern).
    ///
    /// Default implementation calls `write()` then `read()`. Transports may
    /// override for more efficient implementations (e.g., serial with
    /// hardware flow control).
    async fn write_read(
        &self,
        msg: &DeviceMessage,
        timeout: Duration,
    ) -> Result<DeviceMessage, DeviceError> {
        self.write(msg, timeout).await?;
        self.read(timeout).await
    }
}
