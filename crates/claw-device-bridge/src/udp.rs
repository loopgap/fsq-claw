//! UDP device transport.
//!
//! Sends and receives individual datagrams. No framing needed since
//! UDP is message-oriented. Best for stateless request-response or
//! telemetry streams.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::Mutex;

use crate::error::DeviceError;
use crate::traits::{Device, DeviceInfo, DeviceMessage};

/// Cross-platform UDP payload ceiling (IPv4's maximum application datagram).
pub const MAX_UDP_DATAGRAM_BYTES: usize = 65_507;

/// Configuration for a UDP device.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UdpDeviceConfig {
    /// Local bind address (e.g., "0.0.0.0:0" for any).
    pub local_addr: SocketAddr,
    /// Remote address to send datagrams to.
    pub remote_addr: SocketAddr,
    /// Device name for identification.
    pub name: String,
}

/// UDP device transport.
pub struct UdpDevice {
    config: UdpDeviceConfig,
    socket: Mutex<Option<Arc<UdpSocket>>>,
    connected: Arc<AtomicBool>,
}

impl UdpDevice {
    /// Create a new UDP device.
    #[must_use]
    pub fn new(config: UdpDeviceConfig) -> Self {
        Self {
            config,
            socket: Mutex::new(None),
            connected: Arc::new(AtomicBool::new(false)),
        }
    }
}

#[async_trait]
impl Device for UdpDevice {
    async fn connect(&mut self) -> Result<(), DeviceError> {
        if self.connected.load(Ordering::SeqCst) {
            return Err(DeviceError::AlreadyConnected);
        }

        let socket = UdpSocket::bind(self.config.local_addr)
            .await
            .map_err(|e| DeviceError::ConnectionFailed(e.to_string()))?;

        // Connect to remote so send() goes to the right address by default
        socket
            .connect(self.config.remote_addr)
            .await
            .map_err(|e| DeviceError::ConnectionFailed(e.to_string()))?;

        *self.socket.get_mut() = Some(Arc::new(socket));
        self.connected.store(true, Ordering::SeqCst);
        tracing::info!(
            local = %self.config.local_addr,
            remote = %self.config.remote_addr,
            "UDP device connected"
        );
        Ok(())
    }

    async fn disconnect(&self) -> Result<(), DeviceError> {
        self.connected.store(false, Ordering::SeqCst);
        drop(self.socket.lock().await.take());
        tracing::info!(name = %self.config.name, "UDP device disconnected");
        Ok(())
    }

    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    fn info(&self) -> DeviceInfo {
        DeviceInfo {
            name: self.config.name.clone(),
            transport: "udp".to_string(),
            connected: self.connected.load(Ordering::SeqCst),
            metadata: serde_json::json!({
                "local": self.config.local_addr.to_string(),
                "remote": self.config.remote_addr.to_string(),
            }),
        }
    }

    async fn write(&self, msg: &DeviceMessage, timeout: Duration) -> Result<(), DeviceError> {
        if !self.connected.load(Ordering::SeqCst) {
            return Err(DeviceError::NotConnected);
        }
        if msg.payload.len() > MAX_UDP_DATAGRAM_BYTES {
            return Err(DeviceError::InvalidMessage(format!(
                "datagram too large: {} bytes (maximum {MAX_UDP_DATAGRAM_BYTES})",
                msg.payload.len()
            )));
        }
        let socket = self
            .socket
            .lock()
            .await
            .as_ref()
            .cloned()
            .ok_or(DeviceError::NotConnected)?;
        if !self.connected.load(Ordering::SeqCst) {
            return Err(DeviceError::NotConnected);
        }

        tokio::time::timeout(timeout, socket.send(&msg.payload))
            .await
            .map_err(|_| DeviceError::TimedOut(timeout))?
            .map_err(|e| DeviceError::WriteFailed(e.to_string()))?;

        Ok(())
    }

    async fn read(&self, timeout: Duration) -> Result<DeviceMessage, DeviceError> {
        if !self.connected.load(Ordering::SeqCst) {
            return Err(DeviceError::NotConnected);
        }
        let socket = self
            .socket
            .lock()
            .await
            .as_ref()
            .cloned()
            .ok_or(DeviceError::NotConnected)?;
        if !self.connected.load(Ordering::SeqCst) {
            return Err(DeviceError::NotConnected);
        }

        // The extra byte makes truncation at our protocol ceiling observable.
        let mut buf = vec![0u8; MAX_UDP_DATAGRAM_BYTES + 1];
        let n = tokio::time::timeout(timeout, socket.recv(&mut buf))
            .await
            .map_err(|_| DeviceError::TimedOut(timeout))?
            .map_err(|e| DeviceError::ReadFailed(e.to_string()))?;
        if n > MAX_UDP_DATAGRAM_BYTES {
            return Err(DeviceError::InvalidMessage(format!(
                "datagram too large: {n} bytes (maximum {MAX_UDP_DATAGRAM_BYTES})"
            )));
        }

        buf.truncate(n);
        Ok(DeviceMessage::rx(buf))
    }
}
