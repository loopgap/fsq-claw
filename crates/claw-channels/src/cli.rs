//! CLI channel implementation
//!
//! Provides stdin/stdout communication for the Claw kernel.

use async_trait::async_trait;
use claw_api::{Channel, Result};
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

/// CLI channel for stdin/stdout communication
pub struct CliChannel {
    active: AtomicBool,
}

impl CliChannel {
    /// Create a new CLI channel
    #[must_use]
    pub fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
        }
    }
}

impl Default for CliChannel {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Channel for CliChannel {
    fn name(&self) -> &'static str {
        "cli"
    }

    async fn start(&self) -> Result<()> {
        self.active.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        self.active.store(false, Ordering::SeqCst);
        Ok(())
    }

    async fn send(&self, message: &str) -> Result<()> {
        let stdout = io::stdout();
        let mut handle = stdout.lock();
        handle
            .write_all(message.as_bytes())
            .map_err(|e| claw_api::ClawError::Channel(e.to_string()))?;
        handle
            .write_all(b"\n")
            .map_err(|e| claw_api::ClawError::Channel(e.to_string()))?;
        handle
            .flush()
            .map_err(|e| claw_api::ClawError::Channel(e.to_string()))?;
        Ok(())
    }

    fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cli_channel_name() {
        let channel = CliChannel::new();
        assert_eq!(channel.name(), "cli");
    }

    #[test]
    fn test_cli_channel_initial_not_active() {
        let channel = CliChannel::new();
        assert!(!channel.is_active());
    }

    #[tokio::test]
    async fn test_cli_channel_start_sets_active() {
        let channel = CliChannel::new();
        channel.start().await.unwrap();
        assert!(channel.is_active());
    }

    #[tokio::test]
    async fn test_cli_channel_stop_sets_inactive() {
        let channel = CliChannel::new();
        channel.start().await.unwrap();
        assert!(channel.is_active());
        channel.stop().await.unwrap();
        assert!(!channel.is_active());
    }

    #[tokio::test]
    async fn test_cli_channel_send_writes_stdout() {
        let channel = CliChannel::new();
        // Verify send completes without error
        assert!(channel.send("hello").await.is_ok());
    }
}
