//! Watchdog — graceful shutdown coordinator for the Claw runtime.
//!
//! Ties together `HeartbeatManager` (health checks) and `TaskPool`
//! (background tasks) with a shared `ShutdownFlag`.
//!
//! # Shutdown Sequence
//!
//! When the shutdown flag is set (by signal handler or explicit call):
//!
//! 1. **Stop accepting new tasks** — the task pool is drained.
//! 2. **Wait for active tasks** — up to `drain_timeout` per task.
//! 3. **Stop health checks** — `HeartbeatManager::stop()`.
//! 4. **Emit final status** — log aggregate health and task counts.
//!
//! The watchdog does NOT force-kill tasks that exceed `drain_timeout`.
//! Callers should use per-task timeouts (via `TaskPool::submit` with
//! deadline) to ensure tasks are bounded.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tracing::{info, warn};

use crate::heartbeat::HeartbeatManager;

/// Shared shutdown flag type (matches `claw_platform::signal::ShutdownFlag`).
pub type ShutdownFlag = Arc<AtomicBool>;

/// Watchdog configuration.
#[derive(Debug, Clone)]
pub struct WatchdogConfig {
    /// How long to wait for the task pool to drain before giving up.
    pub drain_timeout: Duration,
    /// How often to check the shutdown flag when idle.
    pub poll_interval: Duration,
    /// Whether to register OS signal handlers.
    /// Set to false if signal handling is done elsewhere (e.g., by claw-platform).
    pub register_signals: bool,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        Self {
            drain_timeout: Duration::from_secs(30),
            poll_interval: Duration::from_secs(1),
            register_signals: false,
        }
    }
}

/// Runtime watchdog that coordinates graceful shutdown.
pub struct Watchdog {
    config: WatchdogConfig,
    shutdown_flag: ShutdownFlag,
    heartbeat: HeartbeatManager,
}

impl Watchdog {
    /// Create a new watchdog.
    pub fn new(
        config: WatchdogConfig,
        shutdown_flag: ShutdownFlag,
        heartbeat: HeartbeatManager,
    ) -> Self {
        Self {
            config,
            shutdown_flag,
            heartbeat,
        }
    }

    /// The shared shutdown flag.
    #[must_use]
    pub fn shutdown_flag(&self) -> ShutdownFlag {
        self.shutdown_flag.clone()
    }

    /// Run the watchdog until shutdown is requested.
    ///
    /// This method blocks (async) until the shutdown flag is set, then
    /// executes the graceful shutdown sequence:
    /// 1. Stop the heartbeat manager
    /// 2. Log final health status
    ///
    /// The task pool drain is handled by the caller since it
    /// has access to the `ExecutionKernel`.
    pub async fn run(&self) {
        // Optionally register OS signal handlers
        if self.config.register_signals {
            let flag = self.shutdown_flag.clone();
            tokio::spawn(async move {
                if let Err(e) = register_signal_handler(flag).await {
                    warn!("Failed to register signal handlers: {}", e);
                }
            });
        }

        // Wait for shutdown flag
        self.wait_for_shutdown().await;

        info!("Watchdog: shutdown requested, starting graceful shutdown");

        // 1. Stop health checks
        self.heartbeat.stop().await;

        // 2. Log final status
        let report = self.heartbeat.report().await;
        info!(
            status = %report.status,
            components = report.components.len(),
            "Watchdog: final health status"
        );

        info!(
            drain_timeout = ?self.config.drain_timeout,
            "Watchdog: graceful shutdown complete"
        );
    }

    /// Block until the shutdown flag is set.
    async fn wait_for_shutdown(&self) {
        if self.shutdown_flag.load(Ordering::SeqCst) {
            return;
        }

        loop {
            tokio::time::sleep(self.config.poll_interval).await;
            if self.shutdown_flag.load(Ordering::SeqCst) {
                return;
            }
        }
    }

    /// Check if shutdown has been requested.
    #[must_use]
    pub fn is_shutdown_requested(&self) -> bool {
        self.shutdown_flag.load(Ordering::SeqCst)
    }

    /// Manually trigger shutdown (e.g., from a management endpoint).
    pub fn request_shutdown(&self) {
        self.shutdown_flag.store(true, Ordering::SeqCst);
        info!("Watchdog: shutdown requested manually");
    }
}

/// Register OS signal handlers that set the given shutdown flag.
///
/// On Unix: listens for SIGTERM, SIGINT, SIGHUP.
/// On Windows: listens for Ctrl+C.
async fn register_signal_handler(flag: ShutdownFlag) -> Result<(), std::io::Error> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        let mut sigterm = signal(SignalKind::terminate())?;
        let mut sigint = signal(SignalKind::interrupt())?;
        let mut sighup = signal(SignalKind::hangup())?;

        tokio::select! {
            _ = sigterm.recv() => {
                info!("Received SIGTERM");
            }
            _ = sigint.recv() => {
                info!("Received SIGINT");
            }
            _ = sighup.recv() => {
                info!("Received SIGHUP");
            }
        }
    }

    #[cfg(windows)]
    {
        tokio::signal::ctrl_c().await?;
        info!("Received Ctrl+C");
    }

    flag.store(true, Ordering::SeqCst);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[tokio::test]
    async fn watchdog_shutdown_flag_initially_false() {
        let flag = Arc::new(AtomicBool::new(false));
        let heartbeat = HeartbeatManager::default();
        let watchdog = Watchdog::new(WatchdogConfig::default(), flag, heartbeat);

        assert!(!watchdog.is_shutdown_requested());
    }

    #[tokio::test]
    async fn watchdog_request_shutdown_sets_flag() {
        let flag = Arc::new(AtomicBool::new(false));
        let heartbeat = HeartbeatManager::default();
        let watchdog = Watchdog::new(WatchdogConfig::default(), flag.clone(), heartbeat);

        watchdog.request_shutdown();
        assert!(watchdog.is_shutdown_requested());
        assert!(flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn watchdog_run_completes_when_flag_set() {
        let flag = Arc::new(AtomicBool::new(false));
        let heartbeat = HeartbeatManager::default();
        let watchdog = Watchdog::new(
            WatchdogConfig {
                poll_interval: Duration::from_millis(10),
                ..WatchdogConfig::default()
            },
            flag.clone(),
            heartbeat,
        );

        // Set the flag after a short delay
        let flag_clone = flag.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            flag_clone.store(true, Ordering::SeqCst);
        });

        // run() should complete once the flag is set
        tokio::time::timeout(Duration::from_secs(5), watchdog.run())
            .await
            .expect("watchdog.run() should complete within timeout");
    }

    #[tokio::test]
    async fn watchdog_run_completes_immediately_if_already_set() {
        let flag = Arc::new(AtomicBool::new(true));
        let heartbeat = HeartbeatManager::default();
        let watchdog = Watchdog::new(WatchdogConfig::default(), flag, heartbeat);

        tokio::time::timeout(Duration::from_secs(1), watchdog.run())
            .await
            .expect("watchdog.run() should complete immediately");
    }
}
