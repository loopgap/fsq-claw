//! Signal handling abstraction.
//!
//! On Unix: registers handlers for SIGTERM, SIGINT, SIGHUP.
//! On Windows: hooks Ctrl+C via `SetConsoleCtrlHandler` (tokio handles this).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Shared shutdown flag that signal handlers set to `true`.
pub type ShutdownFlag = Arc<AtomicBool>;

/// Create a new shutdown flag (initially `false`).
#[must_use]
pub fn shutdown_flag() -> ShutdownFlag {
    Arc::new(AtomicBool::new(false))
}

/// Register signal handlers that set the given shutdown flag.
///
/// Returns a future that resolves when a shutdown signal is received.
/// On Unix this listens for SIGTERM/SIGINT/SIGHUP.
/// On Windows this listens for Ctrl+C.
///
/// # Errors
/// Returns an error if signal handler registration fails.
pub async fn wait_for_shutdown(flag: ShutdownFlag) -> Result<(), std::io::Error> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        let mut sigterm = signal(SignalKind::terminate())?;
        let mut sigint = signal(SignalKind::interrupt())?;
        let mut sighup = signal(SignalKind::hangup())?;

        tokio::select! {
            _ = sigterm.recv() => {
                tracing::info!("Received SIGTERM");
            }
            _ = sigint.recv() => {
                tracing::info!("Received SIGINT");
            }
            _ = sighup.recv() => {
                tracing::info!("Received SIGHUP");
            }
        }
    }

    #[cfg(windows)]
    {
        tokio::signal::ctrl_c().await?;
        tracing::info!("Received Ctrl+C");
    }

    flag.store(true, Ordering::SeqCst);
    Ok(())
}

/// Check if shutdown has been requested.
#[must_use]
pub fn is_shutdown_requested(flag: &ShutdownFlag) -> bool {
    flag.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_flag_initially_false() {
        let flag = shutdown_flag();
        assert!(!is_shutdown_requested(&flag));
    }

    #[test]
    fn shutdown_flag_can_be_set() {
        let flag = shutdown_flag();
        flag.store(true, Ordering::SeqCst);
        assert!(is_shutdown_requested(&flag));
    }
}
