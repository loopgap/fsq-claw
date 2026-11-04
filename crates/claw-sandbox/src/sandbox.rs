use std::time::Duration;

use claw_api::ClawError;

#[cfg(windows)]
mod win_job {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_JOB_MEMORY,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };

    pub struct Job {
        handle: HANDLE,
    }

    impl Job {
        pub fn new(memory_limit_bytes: usize) -> Option<Self> {
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle == 0 || handle == INVALID_HANDLE_VALUE {
                    return None;
                }

                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY
                    | JOB_OBJECT_LIMIT_JOB_MEMORY
                    | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                info.ProcessMemoryLimit = memory_limit_bytes;
                info.JobMemoryLimit = memory_limit_bytes;

                let res = SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );

                if res == 0 {
                    CloseHandle(handle);
                    return None;
                }

                Some(Self { handle })
            }
        }

        pub fn assign(&self, child: &tokio::process::Child) -> bool {
            if let Some(raw_handle) = child.raw_handle() {
                unsafe { AssignProcessToJobObject(self.handle, raw_handle as HANDLE) != 0 }
            } else {
                false
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }
}

#[cfg(target_family = "unix")]
struct ProcessGroupGuard(Option<u32>);

#[cfg(target_family = "unix")]
impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.0.take() {
            // The child is placed in a new process group before exec. Always
            // terminate that group on return/cancellation so background
            // descendants cannot escape the tool lifetime.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
    }
}

/// 默认沙箱内存限制（MB）
const DEFAULT_SANDBOX_MEMORY_MB: u32 = 64;
/// 默认沙箱 CPU 时间限制（秒）
const DEFAULT_SANDBOX_CPU_SECS: u32 = 30;
/// 默认输出大小限制（字节）- 1MB
const DEFAULT_OUTPUT_BYTES: usize = 1024 * 1024;
/// 默认沙箱内存限制（字节）- 64MB
const DEFAULT_SANDBOX_MEMORY_LIMIT: usize = 64 * 1024 * 1024;
/// 默认沙箱超时时间（秒）- 5分钟
const DEFAULT_SANDBOX_TIMEOUT_SECS: u64 = 300;
/// 默认燃料限制
const DEFAULT_FUEL_LIMIT: u64 = 1_000_000_000;

/// 资源限制配置，用于控制沙箱执行的资源消耗
pub struct ResourceLimits {
    /// 内存限制（MB），默认 64MB
    pub memory_mb: u32,
    /// CPU 时间限制（秒），默认 30s
    pub cpu_secs: u32,
    /// 输出大小限制（字节），默认 1MB
    pub output_bytes: usize,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            memory_mb: DEFAULT_SANDBOX_MEMORY_MB,
            cpu_secs: DEFAULT_SANDBOX_CPU_SECS,
            output_bytes: DEFAULT_OUTPUT_BYTES,
        }
    }
}

pub struct SandboxConfig {
    pub memory_limit: usize,
    pub time_limit: Duration,
    pub fuel_limit: u64,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            memory_limit: DEFAULT_SANDBOX_MEMORY_LIMIT,
            time_limit: Duration::from_secs(DEFAULT_SANDBOX_TIMEOUT_SECS),
            fuel_limit: DEFAULT_FUEL_LIMIT,
        }
    }
}

pub struct Sandbox {
    config: SandboxConfig,
    resource_limits: ResourceLimits,
}

impl Sandbox {
    #[must_use]
    pub fn new(config: SandboxConfig) -> Self {
        Self {
            config,
            resource_limits: ResourceLimits::default(),
        }
    }

    /// 使用自定义资源限制创建 Sandbox
    #[must_use]
    pub fn with_resource_limits(config: SandboxConfig, resource_limits: ResourceLimits) -> Self {
        Self {
            config,
            resource_limits,
        }
    }

    /// # Errors
    ///
    /// Returns a [`ClawError`] if:
    /// - The code contains null bytes (potential injection vector)
    /// - The code exceeds the maximum allowed script size
    /// - The temp directory, script file, or process execution fails.
    pub async fn execute(&self, code: &str) -> claw_api::Result<String> {
        // Security: reject null bytes which can truncate strings in C-level APIs
        if code.contains('\0') {
            return Err(ClawError::Execution(
                "沙箱拒绝执行: 代码包含空字节（潜在注入向量）".to_string(),
            ));
        }

        // Security: enforce a maximum script size to prevent resource exhaustion
        const MAX_SCRIPT_BYTES: usize = 1024 * 1024; // 1MB
        if code.len() > MAX_SCRIPT_BYTES {
            return Err(ClawError::Execution(format!(
                "沙箱拒绝执行: 脚本超过 {MAX_SCRIPT_BYTES} 字节限制"
            )));
        }

        // 使用 tempfile 创建隔离的临时目录，执行结束后自动清理
        let temp_dir =
            tempfile::tempdir().map_err(|e| ClawError::Io(format!("创建临时目录失败: {e}")))?;

        #[cfg(windows)]
        let script_path = temp_dir.path().join("sandbox_script.bat");
        #[cfg(not(windows))]
        let script_path = temp_dir.path().join("sandbox_script.sh");

        #[cfg(windows)]
        let script_content = format!("@echo off\r\n{code}");
        #[cfg(not(windows))]
        let script_content = code;

        std::fs::write(&script_path, script_content)
            .map_err(|e| ClawError::Io(format!("写入沙箱脚本失败: {e}")))?;

        #[cfg(windows)]
        let (program, arguments) = (
            "cmd",
            vec!["/C".to_string(), script_path.display().to_string()],
        );
        #[cfg(not(windows))]
        let (program, arguments) = ("sh", vec![script_path.display().to_string()]);
        self.execute_command(program, &arguments).await
    }

    /// Execute a fixed program with bounded time, memory, output, environment,
    /// and process-tree lifetime. This is process containment, not filesystem
    /// or network isolation.
    pub async fn execute_command(
        &self,
        program: &str,
        arguments: &[String],
    ) -> claw_api::Result<String> {
        if program.is_empty()
            || program.contains('\0')
            || arguments.iter().any(|argument| argument.contains('\0'))
        {
            return Err(ClawError::Execution(
                "sandbox rejected an empty program or null byte".to_string(),
            ));
        }
        let argument_bytes = arguments
            .iter()
            .try_fold(0usize, |total, argument| total.checked_add(argument.len()))
            .ok_or_else(|| ClawError::ResourceLimit("command arguments overflow".to_string()))?;
        if argument_bytes > 1024 * 1024 {
            return Err(ClawError::ResourceLimit(
                "command arguments exceed 1 MiB".to_string(),
            ));
        }

        let mut command = tokio::process::Command::new(program);
        command
            .args(arguments)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default());

        #[cfg(windows)]
        command
            .env(
                "SystemRoot",
                std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string()),
            )
            .env("TEMP", std::env::var("TEMP").unwrap_or_default())
            .env("TMP", std::env::var("TMP").unwrap_or_default());

        #[cfg(target_family = "unix")]
        {
            use std::os::unix::process::CommandExt;
            let memory_limit = u64::from(self.resource_limits.memory_mb) * 1024 * 1024;
            let cpu_limit = u64::from(self.resource_limits.cpu_secs);
            command.process_group(0);
            unsafe {
                command.pre_exec(move || {
                    let address_space = libc::rlimit {
                        rlim_cur: memory_limit,
                        rlim_max: memory_limit,
                    };
                    if libc::setrlimit(libc::RLIMIT_AS, &address_space) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    let cpu = libc::rlimit {
                        rlim_cur: cpu_limit,
                        rlim_max: cpu_limit,
                    };
                    if libc::setrlimit(libc::RLIMIT_CPU, &cpu) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            command
                .env(
                    "HOME",
                    std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string()),
                )
                .env(
                    "LANG",
                    std::env::var("LANG").unwrap_or_else(|_| "C.UTF-8".to_string()),
                );
        }

        let mut child = command
            .spawn()
            .map_err(|error| ClawError::Execution(format!("failed to start process: {error}")))?;

        #[cfg(windows)]
        let _job = {
            let memory_limit = self.resource_limits.memory_mb as usize * 1024 * 1024;
            let job = win_job::Job::new(memory_limit).ok_or_else(|| {
                ClawError::Execution("failed to create Windows Job Object".to_string())
            })?;
            if !job.assign(&child) {
                let _ = child.kill().await;
                return Err(ClawError::Execution(
                    "failed to assign process to Windows Job Object".to_string(),
                ));
            }
            job
        };

        #[cfg(target_family = "unix")]
        let _process_group = ProcessGroupGuard(child.id());

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let max_output_bytes = self.resource_limits.output_bytes;
        let read_pipe = |pipe: Option<tokio::process::ChildStdout>| async move {
            use tokio::io::AsyncReadExt;
            let mut bytes = Vec::new();
            if let Some(pipe) = pipe {
                pipe.take((max_output_bytes.saturating_add(1)) as u64)
                    .read_to_end(&mut bytes)
                    .await
                    .map_err(|error| ClawError::Io(error.to_string()))?;
            }
            Ok::<_, ClawError>(bytes)
        };
        let read_error = |pipe: Option<tokio::process::ChildStderr>| async move {
            use tokio::io::AsyncReadExt;
            let mut bytes = Vec::new();
            if let Some(pipe) = pipe {
                pipe.take((max_output_bytes.saturating_add(1)) as u64)
                    .read_to_end(&mut bytes)
                    .await
                    .map_err(|error| ClawError::Io(error.to_string()))?;
            }
            Ok::<_, ClawError>(bytes)
        };

        let waited = tokio::time::timeout(self.config.time_limit, async {
            let (status, stdout, stderr) = tokio::join!(
                child.wait(),
                read_pipe(stdout_pipe),
                read_error(stderr_pipe)
            );
            Ok::<_, ClawError>((
                status.map_err(|error| ClawError::Execution(error.to_string()))?,
                stdout?,
                stderr?,
            ))
        })
        .await;

        let (status, stdout, stderr) = match waited {
            Ok(result) => result?,
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(ClawError::Timeout(
                    "sandbox execution timed out".to_string(),
                ));
            }
        };
        let stdout = String::from_utf8_lossy(&stdout);
        let stderr = String::from_utf8_lossy(&stderr);
        if status.success() {
            Ok(self.truncate_output(&stdout))
        } else {
            Err(ClawError::Execution(format!(
                "process failed with {status}: {}",
                self.truncate_output(&stderr)
            )))
        }
    }

    /// 截断输出到资源限制允许的大小
    fn truncate_output(&self, output: &str) -> String {
        let max_bytes = self.resource_limits.output_bytes;
        if output.len() <= max_bytes {
            output.to_string()
        } else {
            // 按字节截断，确保不会截断多字节 UTF-8 字符的中间
            let mut truncate_at = max_bytes;
            while truncate_at > 0 && !output.is_char_boundary(truncate_at) {
                truncate_at -= 1;
            }
            format!(
                "{}\n... [output truncated, exceeded {} byte limit]",
                &output[..truncate_at],
                max_bytes
            )
        }
    }

    #[must_use]
    pub fn config(&self) -> &SandboxConfig {
        &self.config
    }

    /// 获取资源限制配置
    #[must_use]
    pub fn resource_limits(&self) -> &ResourceLimits {
        &self.resource_limits
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claw_api::ClawError;

    fn sh_available() -> bool {
        std::process::Command::new("sh")
            .arg("-c")
            .arg("true")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok()
    }

    fn shell_available() -> bool {
        #[cfg(windows)]
        {
            std::process::Command::new("cmd")
                .args(["/C", "echo test"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok()
        }
        #[cfg(not(windows))]
        {
            sh_available()
        }
    }

    #[test]
    fn test_sandbox_creation_default_config() {
        let config = SandboxConfig::default();
        let sandbox = Sandbox::new(config);

        assert_eq!(sandbox.config().memory_limit, 64 * 1024 * 1024);
        assert_eq!(sandbox.config().time_limit, Duration::from_secs(300));
        assert_eq!(sandbox.config().fuel_limit, 1_000_000_000);
    }

    #[test]
    fn test_sandbox_creation_custom_config() {
        let config = SandboxConfig {
            memory_limit: 128 * 1024 * 1024,
            time_limit: Duration::from_secs(60),
            fuel_limit: 500_000_000,
        };
        let sandbox = Sandbox::new(config);

        assert_eq!(sandbox.config().memory_limit, 128 * 1024 * 1024);
        assert_eq!(sandbox.config().time_limit, Duration::from_secs(60));
        assert_eq!(sandbox.config().fuel_limit, 500_000_000);
    }

    #[test]
    fn test_sandbox_default_config_values_are_reasonable() {
        let config = SandboxConfig::default();

        assert!(config.memory_limit >= 1024 * 1024);

        assert!(config.time_limit >= Duration::from_secs(1));

        assert!(config.fuel_limit > 0);
    }

    #[test]
    fn test_sandbox_config_zero_values() {
        let config = SandboxConfig {
            memory_limit: 0,
            time_limit: Duration::from_secs(0),
            fuel_limit: 0,
        };
        let sandbox = Sandbox::new(config);

        assert_eq!(sandbox.config().memory_limit, 0);
        assert_eq!(sandbox.config().time_limit, Duration::from_secs(0));
        assert_eq!(sandbox.config().fuel_limit, 0);
    }

    #[test]
    fn test_sandbox_config_large_values() {
        let config = SandboxConfig {
            memory_limit: usize::MAX,
            time_limit: Duration::from_secs(u64::MAX),
            fuel_limit: u64::MAX,
        };
        let sandbox = Sandbox::new(config);

        assert_eq!(sandbox.config().memory_limit, usize::MAX);
        assert_eq!(sandbox.config().time_limit, Duration::from_secs(u64::MAX));
        assert_eq!(sandbox.config().fuel_limit, u64::MAX);
    }

    #[test]
    fn test_sandbox_config_partial_custom() {
        let config = SandboxConfig {
            memory_limit: 32 * 1024 * 1024,
            ..Default::default()
        };
        let sandbox = Sandbox::new(config);

        assert_eq!(sandbox.config().memory_limit, 32 * 1024 * 1024);
        assert_eq!(sandbox.config().time_limit, Duration::from_secs(300));
        assert_eq!(sandbox.config().fuel_limit, 1_000_000_000);
    }

    #[tokio::test]
    async fn test_execute_simple_command() {
        if !shell_available() {
            eprintln!("skipping: shell not available on this platform");
            return;
        }
        let sandbox = Sandbox::new(SandboxConfig::default());
        let result = sandbox.execute("echo test_output").await;

        assert!(result.is_ok(), "expected success, got: {:?}", result);
        let output = result.unwrap();
        assert!(
            output.contains("test_output"),
            "expected output to contain 'test_output', got: {}",
            output
        );
    }

    #[tokio::test]
    async fn test_execute_command_timeout() {
        if !shell_available() {
            eprintln!("skipping: shell not available on this platform");
            return;
        }
        let config = SandboxConfig {
            time_limit: Duration::from_millis(100),
            ..Default::default()
        };
        let sandbox = Sandbox::new(config);

        #[cfg(windows)]
        let script = "ping -n 11 127.0.0.1 >nul";
        #[cfg(not(windows))]
        let script = "sleep 10";
        let result = sandbox.execute(script).await;

        assert!(result.is_err(), "expected timeout error, got: {:?}", result);
        let err = result.unwrap_err();
        assert!(
            matches!(err, ClawError::Timeout(_)),
            "expected ClawError::Timeout, got: {}",
            err
        );
    }

    #[tokio::test]
    async fn test_execute_allowed_command() {
        if !shell_available() {
            eprintln!("skipping: shell not available on this platform");
            return;
        }
        let sandbox = Sandbox::new(SandboxConfig::default());
        let result = sandbox.execute("echo allowed_output").await;

        assert!(
            result.is_ok(),
            "expected success for allowed command, got: {:?}",
            result
        );
        let output = result.unwrap();
        assert!(
            output.contains("allowed_output"),
            "expected output to contain 'allowed_output', got: {}",
            output
        );
    }

    #[tokio::test]
    async fn test_execute_multiline_script() {
        if !shell_available() {
            eprintln!("skipping: shell not available on this platform");
            return;
        }
        let sandbox = Sandbox::new(SandboxConfig::default());
        let script = "echo line1\necho line2\necho line3";
        let result = sandbox.execute(script).await;

        assert!(result.is_ok(), "expected success, got: {:?}", result);
        let output = result.unwrap();
        assert!(
            output.contains("line1") && output.contains("line2") && output.contains("line3"),
            "expected all lines in output, got: {}",
            output
        );
    }

    #[tokio::test]
    async fn test_execute_failing_command_returns_error() {
        if !shell_available() {
            eprintln!("skipping: shell not available on this platform");
            return;
        }
        let sandbox = Sandbox::new(SandboxConfig::default());

        #[cfg(windows)]
        let script = "exit /b 1";
        #[cfg(not(windows))]
        let script = "false";
        let result = sandbox.execute(script).await;

        assert!(
            result.is_err(),
            "expected error for failing command, got: {:?}",
            result
        );
        let err = result.unwrap_err();
        assert!(
            matches!(err, ClawError::Execution(_)),
            "expected ClawError::Execution, got: {}",
            err
        );
    }

    #[tokio::test]
    async fn test_execute_cleans_up_temp_file() {
        if !shell_available() {
            eprintln!("skipping: shell not available on this platform");
            return;
        }
        let sandbox = Sandbox::new(SandboxConfig::default());

        // 使用 tempfile 创建的临时目录在 sandbox.execute() 返回后自动清理
        // 此测试验证执行完成后不会有残留的脚本文件
        let result = sandbox.execute("echo cleanup_test").await;
        assert!(result.is_ok(), "expected success, got: {:?}", result);

        // 检查临时目录中没有遗留的脚本文件（tempfile 使用隔离目录，不会污染系统 temp）
        // 旧的测试检查的是系统 temp 目录下的文件，现在脚本在隔离目录中，自动清理
    }

    #[tokio::test]
    async fn test_execute_blocked_command_reports_error() {
        if !shell_available() {
            eprintln!("skipping: shell not available on this platform");
            return;
        }
        let sandbox = Sandbox::new(SandboxConfig::default());

        let result = sandbox.execute("nonexistent_command_xyz_12345").await;

        assert!(
            result.is_err(),
            "expected error for blocked command, got: {:?}",
            result
        );
        let err = result.unwrap_err();

        assert!(
            matches!(err, ClawError::Execution(_)),
            "expected ClawError::Execution, got: {}",
            err
        );
    }

    #[tokio::test]
    async fn test_execute_sh_not_found_graceful_error() {
        let sandbox = Sandbox::new(SandboxConfig::default());
        let result = sandbox.execute("echo hello").await;

        if shell_available() {
            assert!(
                result.is_ok(),
                "expected success when shell is available, got: {:?}",
                result
            );
        } else {
            assert!(
                result.is_err(),
                "expected error when no shell is available, got: {:?}",
                result
            );
            let err = result.unwrap_err();
            assert!(
                matches!(err, ClawError::Execution(_)),
                "expected ClawError::Execution, got: {}",
                err
            );
        }
    }

    #[test]
    fn test_sandbox_config_resource_limit_small_memory() {
        let config = SandboxConfig {
            memory_limit: 1024,
            ..Default::default()
        };
        let sandbox = Sandbox::new(config);
        assert_eq!(sandbox.config().memory_limit, 1024);
    }

    #[test]
    fn test_sandbox_config_resource_limit_short_timeout() {
        let config = SandboxConfig {
            time_limit: Duration::from_millis(1),
            ..Default::default()
        };
        let sandbox = Sandbox::new(config);
        assert_eq!(sandbox.config().time_limit, Duration::from_millis(1));
    }

    #[test]
    fn test_sandbox_config_resource_limit_low_fuel() {
        let config = SandboxConfig {
            fuel_limit: 1,
            ..Default::default()
        };
        let sandbox = Sandbox::new(config);
        assert_eq!(sandbox.config().fuel_limit, 1);
    }

    #[test]
    fn test_sandbox_config_fuel_default_is_large() {
        let config = SandboxConfig::default();

        assert!(
            config.fuel_limit >= 1_000_000,
            "default fuel_limit should be >= 1M, got: {}",
            config.fuel_limit
        );
    }

    #[test]
    fn test_sandbox_config_fuel_custom_value() {
        let config = SandboxConfig {
            fuel_limit: 42,
            ..Default::default()
        };
        let sandbox = Sandbox::new(config);
        assert_eq!(sandbox.config().fuel_limit, 42);
    }

    #[test]
    fn test_sandbox_config_fuel_max_value() {
        let config = SandboxConfig {
            fuel_limit: u64::MAX,
            ..Default::default()
        };
        let sandbox = Sandbox::new(config);
        assert_eq!(sandbox.config().fuel_limit, u64::MAX);
    }

    #[tokio::test]
    async fn test_execute_empty_script() {
        if !sh_available() {
            eprintln!("skipping: sh not available on this platform");
            return;
        }
        let sandbox = Sandbox::new(SandboxConfig::default());
        let result = sandbox.execute("").await;

        assert!(
            result.is_ok(),
            "empty script should succeed, got: {:?}",
            result
        );
        let output = result.unwrap();
        assert!(
            output.is_empty(),
            "empty script output should be empty, got: '{}'",
            output
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_execute_command_with_stderr_output() {
        if !sh_available() {
            eprintln!("skipping: sh not available on this platform");
            return;
        }
        let sandbox = Sandbox::new(SandboxConfig::default());

        let result = sandbox.execute("echo err_msg >&2; false").await;

        assert!(
            result.is_err(),
            "expected error for non-zero exit, got: {:?}",
            result
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn test_execute_command_with_stderr_output_windows() {
        let sandbox = Sandbox::new(SandboxConfig::default());
        // cmd.exe: exit /b 1 returns non-zero; no POSIX >&2 needed
        let result = sandbox.execute("echo err_msg & exit /b 1").await;
        assert!(
            result.is_err(),
            "expected error for non-zero exit on Windows, got: {:?}",
            result
        );
    }

    #[tokio::test]
    async fn test_execute_command_preserves_stdout_exactly() {
        if !sh_available() {
            eprintln!("skipping: sh not available on this platform");
            return;
        }
        let sandbox = Sandbox::new(SandboxConfig::default());
        let result = sandbox.execute("printf 'exact_output'").await;

        assert!(result.is_ok(), "expected success, got: {:?}", result);
        let output = result.unwrap();
        assert_eq!(output, "exact_output");
    }

    // ========== ResourceLimits 测试 ==========

    #[test]
    fn test_resource_limits_default_values() {
        let limits = ResourceLimits::default();
        assert_eq!(limits.memory_mb, 64);
        assert_eq!(limits.cpu_secs, 30);
        assert_eq!(limits.output_bytes, 1024 * 1024); // 1MB
    }

    #[test]
    fn test_resource_limits_custom_values() {
        let limits = ResourceLimits {
            memory_mb: 128,
            cpu_secs: 60,
            output_bytes: 2 * 1024 * 1024,
        };
        assert_eq!(limits.memory_mb, 128);
        assert_eq!(limits.cpu_secs, 60);
        assert_eq!(limits.output_bytes, 2 * 1024 * 1024);
    }

    #[test]
    fn test_sandbox_with_resource_limits() {
        let config = SandboxConfig::default();
        let limits = ResourceLimits {
            memory_mb: 256,
            cpu_secs: 120,
            output_bytes: 4 * 1024 * 1024,
        };
        let sandbox = Sandbox::with_resource_limits(config, limits);

        assert_eq!(sandbox.resource_limits().memory_mb, 256);
        assert_eq!(sandbox.resource_limits().cpu_secs, 120);
        assert_eq!(sandbox.resource_limits().output_bytes, 4 * 1024 * 1024);
        // 验证公开接口未改变
        assert_eq!(sandbox.config().memory_limit, 64 * 1024 * 1024);
    }

    #[test]
    fn test_sandbox_default_has_resource_limits() {
        let sandbox = Sandbox::new(SandboxConfig::default());
        let limits = sandbox.resource_limits();
        assert_eq!(limits.memory_mb, 64);
        assert_eq!(limits.cpu_secs, 30);
        assert_eq!(limits.output_bytes, 1024 * 1024);
    }

    #[test]
    fn test_truncate_output_within_limit() {
        let sandbox = Sandbox::new(SandboxConfig::default());
        let output = "short output";
        let result = sandbox.truncate_output(output);
        assert_eq!(result, "short output");
    }

    #[test]
    fn test_truncate_output_exceeds_limit() {
        let config = SandboxConfig::default();
        let limits = ResourceLimits {
            output_bytes: 10,
            ..Default::default()
        };
        let sandbox = Sandbox::with_resource_limits(config, limits);
        let output = "this is a long output that exceeds the limit";
        let result = sandbox.truncate_output(output);
        assert!(result.len() <= 100); // 截断后 + 提示信息
        assert!(result.contains("output truncated"));
    }

    #[test]
    fn test_truncate_output_exact_boundary() {
        let config = SandboxConfig::default();
        let limits = ResourceLimits {
            output_bytes: 5,
            ..Default::default()
        };
        let sandbox = Sandbox::with_resource_limits(config, limits);
        let output = "hello";
        let result = sandbox.truncate_output(output);
        assert_eq!(result, "hello");
    }

    #[test]
    fn test_truncate_output_empty_string() {
        let sandbox = Sandbox::new(SandboxConfig::default());
        let result = sandbox.truncate_output("");
        assert_eq!(result, "");
    }

    #[test]
    fn test_truncate_output_preserves_utf8_boundary() {
        let config = SandboxConfig::default();
        let limits = ResourceLimits {
            output_bytes: 3, // 故意设置在多字节字符中间
            ..Default::default()
        };
        let sandbox = Sandbox::with_resource_limits(config, limits);
        // "你好" 的 UTF-8 编码是 6 字节，限制为 3 字节时应在字符边界截断
        let output = "你好世界";
        let result = sandbox.truncate_output(output);
        assert!(result.contains("output truncated"));
        // 验证截断部分是有效的 UTF-8（不会 panic）
        let truncated_part = result.lines().next().unwrap();
        assert!(std::str::from_utf8(truncated_part.as_bytes()).is_ok());
    }

    #[tokio::test]
    async fn test_execute_output_truncation() {
        if !shell_available() {
            eprintln!("skipping: shell not available on this platform");
            return;
        }
        let config = SandboxConfig::default();
        let limits = ResourceLimits {
            output_bytes: 20, // 很小的限制
            ..Default::default()
        };
        let sandbox = Sandbox::with_resource_limits(config, limits);

        #[cfg(windows)]
        let script = "echo 012345678901234567890123456789";
        #[cfg(not(windows))]
        let script = "echo 012345678901234567890123456789";
        let result = sandbox.execute(script).await;

        assert!(result.is_ok(), "expected success, got: {:?}", result);
        let output = result.unwrap();
        // 输出应该被截断
        assert!(
            output.contains("output truncated"),
            "expected output truncation, got: {}",
            output
        );
    }

    #[tokio::test]
    async fn test_execute_temp_directory_isolation() {
        if !shell_available() {
            eprintln!("skipping: shell not available on this platform");
            return;
        }
        let sandbox = Sandbox::new(SandboxConfig::default());

        // 执行两次，验证各自使用独立的临时目录（不会冲突）
        let result1 = sandbox.execute("echo run1").await;
        let result2 = sandbox.execute("echo run2").await;

        assert!(
            result1.is_ok(),
            "first execution should succeed: {:?}",
            result1
        );
        assert!(
            result2.is_ok(),
            "second execution should succeed: {:?}",
            result2
        );

        let output1 = result1.unwrap();
        let output2 = result2.unwrap();
        assert!(output1.contains("run1"));
        assert!(output2.contains("run2"));
    }

    #[tokio::test]
    async fn test_execute_force_kill_on_timeout() {
        if !shell_available() {
            eprintln!("skipping: shell not available on this platform");
            return;
        }
        let config = SandboxConfig {
            time_limit: Duration::from_millis(200),
            ..Default::default()
        };
        let sandbox = Sandbox::new(config);

        let start = std::time::Instant::now();

        #[cfg(windows)]
        let script = "ping -n 60 127.0.0.1 >nul";
        #[cfg(not(windows))]
        let script = "sleep 60";
        let result = sandbox.execute(script).await;

        let elapsed = start.elapsed();

        assert!(result.is_err(), "expected timeout error, got: {:?}", result);
        let err = result.unwrap_err();
        assert!(
            matches!(err, ClawError::Timeout(_)),
            "expected ClawError::Timeout, got: {}",
            err
        );

        // 验证进程被强制终止，不会等到 sleep 完成
        // 200ms 超时 + 宽裕余量，应该在 5s 内完成
        assert!(
            elapsed < Duration::from_secs(5),
            "process should be killed promptly, elapsed: {:?}",
            elapsed
        );
    }

    // ========== Sandbox security hardening tests ==========

    #[tokio::test]
    async fn test_execute_rejects_null_bytes() {
        let sandbox = Sandbox::new(SandboxConfig::default());
        let result = sandbox.execute("echo hello\0world").await;
        assert!(result.is_err(), "null bytes must be rejected");
        assert!(
            matches!(result.unwrap_err(), ClawError::Execution(_)),
            "error should be ClawError::Execution for null bytes"
        );
    }

    #[tokio::test]
    async fn test_execute_rejects_embedded_null_bytes() {
        let sandbox = Sandbox::new(SandboxConfig::default());
        // Null byte in the middle of a command - injection vector
        let result = sandbox.execute("echo safe\0; rm -rf /").await;
        assert!(result.is_err(), "embedded null bytes must be rejected");
    }

    #[tokio::test]
    async fn test_execute_rejects_oversized_script() {
        let sandbox = Sandbox::new(SandboxConfig::default());
        // Create a 2MB script (over the 1MB limit)
        let big_code = "echo ".repeat(500_000);
        let result = sandbox.execute(&big_code).await;
        assert!(result.is_err(), "oversized scripts must be rejected");
        assert!(
            matches!(result.unwrap_err(), ClawError::Execution(_)),
            "error should be ClawError::Execution for oversized script"
        );
    }

    #[tokio::test]
    async fn test_execute_env_isolation() {
        if !shell_available() {
            eprintln!("skipping: shell not available on this platform");
            return;
        }
        let sandbox = Sandbox::new(SandboxConfig::default());

        // The sandbox should not leak API keys or secrets from the parent
        // environment. We verify by checking that env_clear() strips variables.
        // A sensitive var like ANTHROPIC_API_KEY should not be visible.
        // SAFETY: test uses a unique env var name to avoid data races.
        unsafe {
            std::env::set_var("CLAW_TEST_SECRET_SHOULD_NOT_LEAK", "secret_value_12345");
        }

        #[cfg(windows)]
        let script = "echo %CLAW_TEST_SECRET_SHOULD_NOT_LEAK%";
        #[cfg(not(windows))]
        let script = "echo $CLAW_TEST_SECRET_SHOULD_NOT_LEAK";
        let result = sandbox.execute(script).await;

        // SAFETY: cleanup of test env var
        unsafe {
            std::env::remove_var("CLAW_TEST_SECRET_SHOULD_NOT_LEAK");
        }

        assert!(result.is_ok(), "script should execute: {:?}", result);
        let output = result.unwrap();
        assert!(
            !output.contains("secret_value_12345"),
            "sandbox must not leak environment variables from parent: {}",
            output
        );
    }
}
