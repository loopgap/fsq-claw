//! Runtime environment detection.

#[cfg(test)] // 仅 EnvSummary（测试专用）使用
use crate::RuntimeEnv;

/// Check if running under WSL (Windows Subsystem for Linux).
#[cfg(test)] // 生产代码未调用，仅本文件测试使用
#[must_use]
pub fn is_wsl() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/version")
            .map(|v| v.to_lowercase().contains("microsoft"))
            .unwrap_or(false)
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Check if running inside a Docker/container.
#[cfg(test)] // 生产代码未调用，仅本文件测试使用
#[must_use]
pub fn is_container() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::path::Path::new("/.dockerenv").exists()
            || std::fs::read_to_string("/proc/1/cgroup")
                .map(|c| c.contains("docker") || c.contains("containerd"))
                .unwrap_or(false)
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Get available system memory in bytes (approximate).
///
/// Returns `None` if detection fails.
#[cfg(test)]
// 生产代码未调用（resource 模块有独立的 read_available_memory_bytes），仅本文件测试使用
#[must_use]
pub fn available_memory_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|content| {
                content
                    .lines()
                    .find(|line| line.starts_with("MemAvailable:"))
                    .and_then(|line| {
                        line.split_whitespace()
                            .nth(1)
                            .and_then(|kb| kb.parse::<u64>().ok())
                            .map(|kb| kb * 1024)
                    })
            })
    }
    #[cfg(target_os = "windows")]
    {
        // On Windows, use a simple heuristic or return None
        None
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        None
    }
}

/// Summary of the current runtime environment.
#[cfg(test)] // 生产代码未使用，仅本文件测试使用
#[derive(Debug, Clone)]
pub struct EnvSummary {
    pub runtime: RuntimeEnv,
    pub is_wsl: bool,
    pub is_container: bool,
    pub available_memory: Option<u64>,
    pub num_cpus: usize,
}

#[cfg(test)] // 随 EnvSummary 仅测试编译；collect 依赖的 is_wsl/is_container/available_memory_bytes 均为测试专用
impl EnvSummary {
    /// Collect a full environment summary.
    #[cfg(test)] // 生产代码未调用，仅本文件测试使用
    #[must_use]
    pub fn collect() -> Self {
        Self {
            runtime: RuntimeEnv::detect(),
            is_wsl: is_wsl(),
            is_container: is_container(),
            available_memory: available_memory_bytes(),
            num_cpus: std::thread::available_parallelism().map_or(1, std::num::NonZero::get),
        }
    }
}

#[cfg(test)] // 随 EnvSummary 仅测试编译
impl std::fmt::Display for EnvSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "env={} wsl={} container={} cpus={} mem={}",
            self.runtime,
            self.is_wsl,
            self.is_container,
            self.num_cpus,
            self.available_memory.map_or_else(
                || "unknown".to_string(),
                |m| format!("{}MB", m / 1024 / 1024)
            )
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_summary_collects() {
        let summary = EnvSummary::collect();
        assert!(summary.num_cpus >= 1);
        let s = format!("{summary}");
        assert!(!s.is_empty());
    }

    #[test]
    fn wsl_detection_does_not_panic() {
        let _ = is_wsl();
    }

    #[test]
    fn container_detection_does_not_panic() {
        let _ = is_container();
    }
}
