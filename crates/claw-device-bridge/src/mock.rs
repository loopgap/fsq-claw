//! Mock device for testing and development.
//!
//! Records all sent messages and can be pre-loaded with responses.
//! Useful for unit testing tool implementations that depend on devices.

use async_trait::async_trait;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::Mutex;

use crate::error::DeviceError;
use crate::traits::{Device, DeviceInfo, DeviceMessage};

/// A mock device that records messages and replays canned responses.
pub struct MockDevice {
    name: String,
    transport: String,
    connected: Arc<AtomicBool>,
    sent: Arc<Mutex<Vec<DeviceMessage>>>,
    /// Pre-loaded responses returned by `read()`.
    responses: Arc<Mutex<VecDeque<DeviceMessage>>>,
}

impl MockDevice {
    /// Create a new mock device.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            transport: "mock".to_string(),
            connected: Arc::new(AtomicBool::new(false)),
            sent: Arc::new(Mutex::new(Vec::new())),
            responses: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    /// Pre-load a response that will be returned by the next `read()` call.
    pub async fn push_response(&self, msg: DeviceMessage) {
        self.responses.lock().await.push_back(msg);
    }

    /// Get all messages that were sent via `write()`.
    pub async fn sent_messages(&self) -> Vec<DeviceMessage> {
        self.sent.lock().await.clone()
    }

    /// Clear recorded sent messages.
    pub async fn clear_sent(&self) {
        self.sent.lock().await.clear();
    }
}

#[async_trait]
impl Device for MockDevice {
    async fn connect(&mut self) -> Result<(), DeviceError> {
        if self.connected.load(Ordering::SeqCst) {
            return Err(DeviceError::AlreadyConnected);
        }
        self.connected.store(true, Ordering::SeqCst);
        tracing::info!(name = %self.name, "Mock device connected");
        Ok(())
    }

    async fn disconnect(&self) -> Result<(), DeviceError> {
        self.connected.store(false, Ordering::SeqCst);
        tracing::info!(name = %self.name, "Mock device disconnected");
        Ok(())
    }

    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    fn local_work_lifetime(&self) -> claw_api::ToolLocalWorkLifetime {
        claw_api::ToolLocalWorkLifetime::FutureOwnsWork
    }

    fn info(&self) -> DeviceInfo {
        DeviceInfo {
            name: self.name.clone(),
            transport: self.transport.clone(),
            connected: self.connected.load(Ordering::SeqCst),
            metadata: serde_json::json!({}),
        }
    }

    async fn write(&self, msg: &DeviceMessage, _timeout: Duration) -> Result<(), DeviceError> {
        if !self.connected.load(Ordering::SeqCst) {
            return Err(DeviceError::NotConnected);
        }
        self.sent.lock().await.push(msg.clone());
        Ok(())
    }

    async fn read(&self, _timeout: Duration) -> Result<DeviceMessage, DeviceError> {
        if !self.connected.load(Ordering::SeqCst) {
            return Err(DeviceError::NotConnected);
        }
        let mut responses = self.responses.lock().await;
        responses
            .pop_front()
            .ok_or_else(|| DeviceError::ReadFailed("no pre-loaded responses".to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Direction;
    use crate::traits::DeviceMessage;
    use std::time::Duration;

    #[tokio::test]
    async fn mock_device_connect_disconnect() {
        let mut device = MockDevice::new("test-device");
        assert!(!device.is_connected());

        device.connect().await.unwrap();
        assert!(device.is_connected());

        let info = device.info();
        assert_eq!(info.name, "test-device");
        assert_eq!(info.transport, "mock");
        assert!(info.connected);

        device.disconnect().await.unwrap();
        assert!(!device.is_connected());
    }

    #[tokio::test]
    async fn mock_device_rejects_double_connect() {
        let mut device = MockDevice::new("test");
        device.connect().await.unwrap();
        let result = device.connect().await;
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), DeviceError::AlreadyConnected));
    }

    #[tokio::test]
    async fn mock_device_write_records_messages() {
        let mut device = MockDevice::new("test");
        device.connect().await.unwrap();

        let msg = DeviceMessage::tx(b"hello");
        device.write(&msg, Duration::from_secs(1)).await.unwrap();

        let sent = device.sent_messages().await;
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].payload, b"hello");
        assert_eq!(sent[0].direction, Direction::Tx);
    }

    #[tokio::test]
    async fn mock_write_future_owns_work_while_the_record_lock_is_busy() {
        let mut device = MockDevice::new("test");
        device.connect().await.unwrap();
        assert_eq!(
            device.local_work_lifetime(),
            claw_api::ToolLocalWorkLifetime::FutureOwnsWork
        );
        let sent = device.sent.lock().await;
        let message = DeviceMessage::tx(b"stop");
        let mut write = Box::pin(device.write(&message, Duration::from_secs(1)));
        assert!(
            tokio::time::timeout(Duration::from_millis(10), write.as_mut())
                .await
                .is_err()
        );
        assert!(sent.is_empty());
        drop(sent);
        write.await.unwrap();
        let recorded = device.sent_messages().await;
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].payload, b"stop");
    }

    #[tokio::test]
    async fn mock_device_read_returns_preloaded() {
        let mut device = MockDevice::new("test");
        device.connect().await.unwrap();

        device.push_response(DeviceMessage::rx(b"response")).await;

        let msg = device.read(Duration::from_secs(1)).await.unwrap();
        assert_eq!(msg.payload, b"response");
        assert_eq!(msg.direction, Direction::Rx);

        // Second read should fail (no more preloaded responses)
        let result = device.read(Duration::from_secs(1)).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn mock_device_write_fails_when_disconnected() {
        let device = MockDevice::new("test");
        let msg = DeviceMessage::tx(b"hello");
        let result = device.write(&msg, Duration::from_secs(1)).await;
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), DeviceError::NotConnected));
    }

    #[tokio::test]
    async fn mock_device_read_fails_when_disconnected() {
        let device = MockDevice::new("test");
        let result = device.read(Duration::from_secs(1)).await;
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), DeviceError::NotConnected));
    }

    #[tokio::test]
    async fn device_message_tx_constructor() {
        let msg = DeviceMessage::tx("test payload");
        assert_eq!(msg.payload, b"test payload");
        assert_eq!(msg.direction, Direction::Tx);
        assert_eq!(msg.metadata, serde_json::Value::Null);
    }

    #[tokio::test]
    async fn device_message_with_metadata() {
        let msg = DeviceMessage::rx(b"data").with_metadata(serde_json::json!({"can_id": 42}));
        assert_eq!(msg.direction, Direction::Rx);
        assert_eq!(msg.metadata["can_id"], 42);
    }
}
