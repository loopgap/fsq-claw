//! Channel trait for communication interfaces

use crate::error::Result;
use async_trait::async_trait;

/// Trait for communication channels
#[async_trait]
pub trait Channel: Send + Sync {
    /// Get the channel name
    fn name(&self) -> &'static str;

    /// Start listening for messages
    async fn start(&self) -> Result<()>;

    /// Stop the channel
    async fn stop(&self) -> Result<()>;

    /// Send a message to the channel
    async fn send(&self, message: &str) -> Result<()>;

    /// Check if the channel is active
    fn is_active(&self) -> bool;
}
