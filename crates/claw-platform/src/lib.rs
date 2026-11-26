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
//! - [`perm`] — File permission checking (Unix mode bits / Windows ACL stubs)
//! - [`resource`] — Read-only operating-system resource group limits

pub mod path;
pub mod perm;
pub mod process;
pub mod resource;
pub mod shell;
pub mod signal;
