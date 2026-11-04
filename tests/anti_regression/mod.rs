//! 防劣化测试框架
//!
//! 本模块用于检测代码中的空壳/虚假实现，防止代码质量劣化。

#[cfg(all(feature = "network-tools", feature = "shell-tools"))]
pub mod security_bypass;
#[cfg(all(feature = "shell-tools", feature = "sandbox"))]
pub mod security_hardening;
pub mod stub_detection;
