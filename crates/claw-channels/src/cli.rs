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
        const CHILD: &str = "CLAW_CLI_STDOUT_TEST_CHILD";
        const MESSAGE: &str = "claw stdout probe: 中文 🦆";
        if std::env::var(CHILD).as_deref() == Ok("1") {
            CliChannel::new().send(MESSAGE).await.unwrap();
            return;
        }
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "cli::tests::test_cli_channel_send_writes_stdout",
                "--nocapture",
                "--quiet",
            ])
            .env(CHILD, "1")
            .kill_on_drop(true)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let status = tokio::time::timeout(std::time::Duration::from_secs(10), child.wait()).await;
        if !matches!(status, Ok(Ok(_))) {
            let killed = child.kill().await;
            let joined = child.wait().await;
            panic!("stdout child did not settle: {status:?}; kill={killed:?}; wait={joined:?}");
        }
        let output = child.wait_with_output().await.unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let expected = format!("{MESSAGE}\n");
        assert!(
            output
                .stdout
                .windows(expected.len())
                .any(|bytes| bytes == expected.as_bytes()),
            "stdout did not preserve the message and newline: {:?}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}
