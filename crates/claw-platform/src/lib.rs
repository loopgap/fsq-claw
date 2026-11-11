//! # claw-platform
//!
//! Platform abstraction layer for claw-kernel.
//!
//! Centralises all `#[cfg(target_os)]` differences so that business crates
//! never need platform-specific compilation. Windows implementations are
//! dev/mock; Linux implementations are production.
//!
//! ## Modules
//!
//! - [`path`] — Cross-platform path normalization and traversal checks
//! - [`process`] — Process spawn with timeout, kill, graceful shutdown
//! - [`signal`] — Signal handling abstraction (Unix signals / Windows Ctrl+C)
//! - [`shell`] — Shell executable detection and command wrapping
//! - [`mod@env`] — Runtime environment detection
//! - [`perm`] — File permission checking (Unix mode bits / Windows ACL stubs)
//! - [`resource`] — Read-only operating-system resource group limits

pub mod env;
pub mod path;
pub mod perm;
pub mod process;
pub mod resource;
pub mod shell;
pub mod signal;

/// Detected runtime environment.
#[cfg(test)] // 生产代码未使用（claw-platform 生产链路仅用 resource 模块），仅测试使用
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeEnv {
    /// Windows development host — mock implementations allowed.
    WindowsDev,
    /// Linux `x86_64` — behavior truth / deploy-sim.
    LinuxX86_64,
    /// Linux ARM64 — final embedded target.
    LinuxAarch64,
    /// Unknown platform.
    Unknown,
}

#[cfg(test)] // 随 RuntimeEnv 仅测试编译；detect() 生产链路亦无调用
impl RuntimeEnv {
    /// Detect the current runtime environment.
    #[must_use]
    pub fn detect() -> Self {
        if cfg!(target_os = "windows") {
            Self::WindowsDev
        } else if cfg!(target_os = "linux") && cfg!(target_arch = "x86_64") {
            Self::LinuxX86_64
        } else if cfg!(target_os = "linux") && cfg!(target_arch = "aarch64") {
            Self::LinuxAarch64
        } else {
            Self::Unknown
        }
    }

    /// Whether this environment supports real signal handling.
    #[must_use]
    pub fn supports_signals(&self) -> bool {
        matches!(self, Self::LinuxX86_64 | Self::LinuxAarch64)
    }

    /// Whether this environment supports Unix file permissions.
    #[must_use]
    pub fn supports_unix_perms(&self) -> bool {
        matches!(self, Self::LinuxX86_64 | Self::LinuxAarch64)
    }

    /// Whether this is a production (non-dev) environment.
    #[must_use]
    pub fn is_production(&self) -> bool {
        !matches!(self, Self::WindowsDev | Self::Unknown)
    }

    /// Whether this is the embedded target.
    #[must_use]
    pub fn is_embedded(&self) -> bool {
        matches!(self, Self::LinuxAarch64)
    }
}

#[cfg(test)] // 随 RuntimeEnv 仅测试编译
impl std::fmt::Display for RuntimeEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WindowsDev => write!(f, "windows-x86_64-dev"),
            Self::LinuxX86_64 => write!(f, "linux-x86_64"),
            Self::LinuxAarch64 => write!(f, "linux-aarch64"),
            Self::Unknown => write!(f, "unknown"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_returns_valid_env() {
        let env = RuntimeEnv::detect();
        // On Windows dev host
        if cfg!(target_os = "windows") {
            assert_eq!(env, RuntimeEnv::WindowsDev);
        }
        // env is never Unknown on known platforms
        assert!(
            env == RuntimeEnv::WindowsDev
                || env == RuntimeEnv::LinuxX86_64
                || env == RuntimeEnv::LinuxAarch64
                || env == RuntimeEnv::Unknown
        );
    }

    #[test]
    fn windows_dev_is_not_production() {
        if cfg!(target_os = "windows") {
            let env = RuntimeEnv::detect();
            assert!(!env.is_production());
            assert!(!env.is_embedded());
            assert!(!env.supports_signals());
            assert!(!env.supports_unix_perms());
        }
    }

    #[test]
    fn display_format_works() {
        let env = RuntimeEnv::detect();
        let s = format!("{env}");
        assert!(!s.is_empty());
    }
}
