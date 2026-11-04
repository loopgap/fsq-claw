//! Error types for device bridge operations.

use std::time::Duration;
use thiserror::Error;

/// Errors that can occur during device operations.
#[derive(Debug, Error)]
pub enum DeviceError {
    /// Connection to the device failed.
    #[error("connection failed: {0}")]
    ConnectionFailed(String),

    /// Device timed out during an operation.
    #[error("device timed out after {0:?}")]
    TimedOut(Duration),

    /// Write to device failed.
    #[error("write failed: {0}")]
    WriteFailed(String),

    /// Read from device failed.
    #[error("read failed: {0}")]
    ReadFailed(String),

    /// Device is not connected.
    #[error("device not connected")]
    NotConnected,

    /// Device is already connected.
    #[error("device already connected")]
    AlreadyConnected,

    /// Invalid message or protocol error.
    #[error("invalid message: {0}")]
    InvalidMessage(String),

    /// The device answered with a protocol-level refusal.
    #[error("device rejected the request ({code}): {message}")]
    RemoteRejected {
        /// Device protocol error code.
        code: i32,
        /// Description returned by the device.
        message: String,
    },

    /// I/O error from the underlying transport.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}
