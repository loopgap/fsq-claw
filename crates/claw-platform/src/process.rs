//! Process abstraction: spawn with timeout, kill, graceful shutdown.

use std::time::Duration;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ProcessError {
    #[error("process spawn failed: {0}")]
    SpawnFailed(String),
    #[error("process timed out after {0:?}")]
    TimedOut(Duration),
    #[error("process kill failed: {0}")]
    KillFailed(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Result of a process execution.
#[derive(Debug, Clone)]
pub struct ProcessOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
}

impl ProcessOutput {
    /// Whether the process exited successfully (code 0).
    #[must_use]
    pub fn success(&self) -> bool {
        self.exit_code == Some(0) && !self.timed_out
    }

    /// stdout as lossy UTF-8 string.
    #[cfg(test)] // 生产代码未调用，仅本文件测试使用
    #[must_use]
    pub fn stdout_str(&self) -> String {
        String::from_utf8_lossy(&self.stdout).to_string()
    }

    /// stderr as lossy UTF-8 string.
    #[must_use]
    pub fn stderr_str(&self) -> String {
        String::from_utf8_lossy(&self.stderr).to_string()
    }
}

/// Spawn a shell command with a timeout.
///
/// On Windows, uses `cmd /C`. On Unix, uses `sh -c`.
/// The process is force-killed if it exceeds `timeout`.
///
/// # Errors
///
/// Returns `ProcessError::SpawnFailed` if the process cannot be started,
/// or `ProcessError::TimedOut` if it exceeds the given timeout.
///
/// # Panics
///
/// Panics if the child process stdin/stdout cannot be piped.
pub async fn spawn_shell(command: &str, timeout: Duration) -> Result<ProcessOutput, ProcessError> {
    let mut child = {
        #[cfg(windows)]
        {
            tokio::process::Command::new("cmd")
                .args(["/C", command])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .map_err(|e| ProcessError::SpawnFailed(e.to_string()))?
        }
        #[cfg(not(windows))]
        {
            tokio::process::Command::new("sh")
                .arg("-c")
                .arg(command)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .map_err(|e| ProcessError::SpawnFailed(e.to_string()))?
        }
    };

    let result = tokio::time::timeout(timeout, child.wait()).await;

    match result {
        Ok(Ok(status)) => {
            let exit_code = status.code();
            // Read pipes after wait
            let stdout = read_stdout(child.stdout.take()).await;
            let stderr = read_stderr(child.stderr.take()).await;
            Ok(ProcessOutput {
                stdout,
                stderr,
                exit_code,
                timed_out: false,
            })
        }
        Ok(Err(e)) => Err(ProcessError::Io(e)),
        Err(_) => {
            // Timeout: force kill
            let _ = child.kill().await;
            Ok(ProcessOutput {
                stdout: Vec::new(),
                stderr: b"process timed out".to_vec(),
                exit_code: None,
                timed_out: true,
            })
        }
    }
}

async fn read_stdout(pipe: Option<tokio::process::ChildStdout>) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    match pipe {
        Some(mut p) => {
            let mut buf = Vec::new();
            let _ = p.read_to_end(&mut buf).await;
            buf
        }
        None => Vec::new(),
    }
}

async fn read_stderr(pipe: Option<tokio::process::ChildStderr>) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    match pipe {
        Some(mut p) => {
            let mut buf = Vec::new();
            let _ = p.read_to_end(&mut buf).await;
            buf
        }
        None => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn spawn_echo_succeeds() {
        let out = spawn_shell("echo hello", Duration::from_secs(5))
            .await
            .unwrap();
        assert!(out.success());
        assert!(out.stdout_str().contains("hello"));
    }

    #[tokio::test]
    async fn spawn_timeout_works() {
        let cmd = if cfg!(target_os = "windows") {
            "ping -n 60 127.0.0.1 >nul"
        } else {
            "sleep 60"
        };
        let out = spawn_shell(cmd, Duration::from_millis(200)).await.unwrap();
        assert!(out.timed_out);
        assert!(!out.success());
    }
}
