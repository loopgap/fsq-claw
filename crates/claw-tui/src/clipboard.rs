#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]
//! Clipboard support for TUI
//!
//! Uses platform-specific clipboard commands:
//! - Windows: PowerShell Get-Clipboard / Set-Clipboard
//! - Linux/macOS: xclip / xsel / pbcopy / pbpaste
//!
//! Works over SSH when X11 forwarding is enabled, or via OSC 52
//! for terminals that support it (iTerm2, kitty, `WezTerm`, Windows Terminal).

use std::io::Write;
use std::process::{Command, Stdio};

/// Clipboard provider
pub struct Clipboard;

impl Clipboard {
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    /// Copy text to the system clipboard
    pub fn copy(&self, text: &str) -> Result<(), ClipboardError> {
        if text.is_empty() {
            return Err(ClipboardError::Empty);
        }

        #[cfg(target_os = "windows")]
        {
            // Windows: use PowerShell
            let mut child = Command::new("powershell")
                .args(["-NoProfile", "-Command", "Set-Clipboard -Value $input"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| ClipboardError::Io(e.to_string()))?;

            if let Some(ref mut stdin) = child.stdin {
                stdin
                    .write_all(text.as_bytes())
                    .map_err(|e| ClipboardError::Io(e.to_string()))?;
            }
            child
                .wait()
                .map_err(|e| ClipboardError::Io(e.to_string()))?;
            Ok(())
        }

        #[cfg(target_os = "macos")]
        {
            let mut child = Command::new("pbcopy")
                .stdin(Stdio::piped())
                .spawn()
                .map_err(|e| ClipboardError::Io(e.to_string()))?;
            if let Some(ref mut stdin) = child.stdin {
                stdin.write_all(text.as_bytes())?;
            }
            child.wait()?;
            Ok(())
        }

        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            // Linux: try xclip, then xsel, then wl-copy (Wayland)
            if let Ok(mut child) = Command::new("xclip")
                .args(["-selection", "clipboard"])
                .stdin(Stdio::piped())
                .spawn()
            {
                if let Some(ref mut stdin) = child.stdin {
                    stdin.write_all(text.as_bytes())?;
                }
                child.wait()?;
                return Ok(());
            }

            if let Ok(mut child) = Command::new("xsel")
                .args(["--clipboard", "--input"])
                .stdin(Stdio::piped())
                .spawn()
            {
                if let Some(ref mut stdin) = child.stdin {
                    stdin.write_all(text.as_bytes())?;
                }
                child.wait()?;
                return Ok(());
            }

            if let Ok(mut child) = Command::new("wl-copy").stdin(Stdio::piped()).spawn() {
                if let Some(ref mut stdin) = child.stdin {
                    stdin.write_all(text.as_bytes())?;
                }
                child.wait()?;
                return Ok(());
            }

            Err(ClipboardError::NotAvailable)
        }
    }

    /// Paste from the system clipboard
    pub fn paste(&self) -> Result<String, ClipboardError> {
        #[cfg(target_os = "windows")]
        {
            let output = Command::new("powershell")
                .args(["-NoProfile", "-Command", "Get-Clipboard"])
                .output()
                .map_err(|e| ClipboardError::Io(e.to_string()))?;

            if output.status.success() {
                Ok(String::from_utf8_lossy(&output.stdout)
                    .trim_end()
                    .to_string())
            } else {
                Err(ClipboardError::Io("Get-Clipboard failed".into()))
            }
        }

        #[cfg(target_os = "macos")]
        {
            let output = Command::new("pbpaste")
                .output()
                .map_err(|e| ClipboardError::Io(e.to_string()))?;
            Ok(String::from_utf8_lossy(&output.stdout).to_string())
        }

        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            let output = Command::new("xclip")
                .args(["-selection", "clipboard", "-o"])
                .output()
                .or_else(|_| {
                    Command::new("xsel")
                        .args(["--clipboard", "--output"])
                        .output()
                })
                .or_else(|_| Command::new("wl-paste").output())
                .map_err(|e| ClipboardError::Io(e.to_string()))?;

            if output.status.success() {
                Ok(String::from_utf8_lossy(&output.stdout).to_string())
            } else {
                Err(ClipboardError::NotAvailable)
            }
        }
    }

    /// Get clipboard method description
    #[must_use]
    pub fn method(&self) -> &str {
        #[cfg(target_os = "windows")]
        {
            "PowerShell"
        }
        #[cfg(target_os = "macos")]
        {
            "pbcopy/pbpaste"
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            "xclip/xsel/wl-copy"
        }
    }
}

impl Default for Clipboard {
    fn default() -> Self {
        Self::new()
    }
}

/// Clipboard error types
#[derive(Debug, Clone)]
pub enum ClipboardError {
    NotAvailable,
    Empty,
    Io(String),
}

impl std::fmt::Display for ClipboardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClipboardError::NotAvailable => write!(f, "Clipboard not available"),
            ClipboardError::Empty => write!(f, "Empty text"),
            ClipboardError::Io(msg) => write!(f, "Clipboard I/O: {msg}"),
        }
    }
}

impl std::error::Error for ClipboardError {}

impl From<std::io::Error> for ClipboardError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// Quick copy helper
pub fn copy_to_clipboard(text: &str) -> Result<(), ClipboardError> {
    Clipboard::new().copy(text)
}

/// Quick paste helper
pub fn paste_from_clipboard() -> Result<String, ClipboardError> {
    Clipboard::new().paste()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_clipboard_empty() {
        let cb = Clipboard::new();
        assert!(cb.copy("").is_err());
    }
}
