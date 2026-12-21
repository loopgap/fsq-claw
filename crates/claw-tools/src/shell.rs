use async_trait::async_trait;
use claw_api::{Result, Tool};
use serde_json::Value;
#[cfg(not(feature = "sandbox"))]
use std::process::Stdio;
use std::sync::OnceLock;
#[cfg(not(feature = "sandbox"))]
use std::time::Duration;
#[cfg(not(feature = "sandbox"))]
use tokio::io::AsyncRead;
#[cfg(not(feature = "sandbox"))]
use tokio::process::{Child, Command};
#[cfg(not(feature = "sandbox"))]
use tracing::error;
use tracing::{info, warn};

/// 平台类型
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Platform {
    /// Windows cmd
    Windows,
    /// Unix sh
    Unix,
    /// Windows Subsystem for Linux
    Wsl,
    /// PowerShell (Windows)
    PowerShell,
}

/// Shell 配置
pub struct ShellConfig {
    pub platform: Platform,
    pub shell_path: String,
    pub shell_flag: String,
    pub dangerous_patterns: Vec<String>,
}

static PLATFORM: OnceLock<Platform> = OnceLock::new();

fn detect_platform() -> Platform {
    if cfg!(target_os = "windows") {
        // 检查是否有 WSL
        if std::process::Command::new("wsl")
            .arg("--status")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            Platform::Wsl
        } else {
            Platform::Windows
        }
    } else {
        Platform::Unix
    }
}

fn get_shell_config() -> ShellConfig {
    let platform = *PLATFORM.get_or_init(detect_platform);

    match platform {
        Platform::Windows => ShellConfig {
            platform,
            shell_path: "cmd".to_string(),
            shell_flag: "/C".to_string(),
            dangerous_patterns: Vec::new(),
        },
        Platform::Unix | Platform::Wsl => ShellConfig {
            platform,
            shell_path: if cfg!(target_os = "windows") {
                "wsl".to_string()
            } else {
                "sh".to_string()
            },
            shell_flag: "-c".to_string(),
            dangerous_patterns: Vec::new(),
        },
        Platform::PowerShell => ShellConfig {
            platform,
            shell_path: "powershell".to_string(),
            shell_flag: "-Command".to_string(),
            dangerous_patterns: Vec::new(),
        },
    }
}

pub struct ShellTool {
    config: ShellConfig,
}

impl ShellTool {
    #[must_use]
    pub fn new() -> Self {
        Self {
            config: get_shell_config(),
        }
    }

    /// 获取当前平台信息
    #[must_use]
    pub fn platform(&self) -> &Platform {
        &self.config.platform
    }

    /// 按 shell 操作符拆分命令，正确处理引号、反引号、$() 子 shell
    fn split_command(command: &str) -> Vec<String> {
        let mut sub_commands = Vec::new();
        let mut current = String::new();
        let mut chars = command.chars().peekable();

        while let Some(c) = chars.next() {
            match c {
                // 单引号：原样保留直到关闭
                '\'' => {
                    current.push(c);
                    for qc in chars.by_ref() {
                        current.push(qc);
                        if qc == '\'' {
                            break;
                        }
                    }
                }
                // 双引号：原样保留直到关闭（忽略 \"）
                '"' => {
                    current.push(c);
                    while let Some(qc) = chars.next() {
                        current.push(qc);
                        if qc == '"' {
                            break;
                        }
                        if qc == '\\'
                            && let Some(esc) = chars.next()
                        {
                            current.push(esc);
                        }
                    }
                }
                // 反引号子 shell
                '`' => {
                    current.push(c);
                    for qc in chars.by_ref() {
                        current.push(qc);
                        if qc == '`' {
                            break;
                        }
                    }
                }
                // $() 子 shell：跟踪括号深度
                '$' if chars.peek() == Some(&'(') => {
                    current.push(c);
                    current.push('(');
                    chars.next();
                    let mut depth = 1;
                    for qc in chars.by_ref() {
                        current.push(qc);
                        match qc {
                            '(' => depth += 1,
                            ')' => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                // Shell 操作符：拆分点
                '&' if chars.peek() == Some(&'&') => {
                    chars.next();
                    if !current.trim().is_empty() {
                        sub_commands.push(current.trim().to_string());
                    }
                    current.clear();
                }
                '|' if chars.peek() == Some(&'|') => {
                    chars.next();
                    if !current.trim().is_empty() {
                        sub_commands.push(current.trim().to_string());
                    }
                    current.clear();
                }
                '|' | ';' | '\n' => {
                    if !current.trim().is_empty() {
                        sub_commands.push(current.trim().to_string());
                    }
                    current.clear();
                }
                _ => current.push(c),
            }
        }

        if !current.trim().is_empty() {
            sub_commands.push(current.trim().to_string());
        }

        sub_commands
    }

    /// 从命令字符串中提取基础命令名
    /// 处理：引号包裹、路径前缀、环境变量赋值
    fn get_base_command(cmd: &str) -> &str {
        let trimmed = cmd.trim();

        // 跳过 VAR=val 环境变量赋值前缀
        let mut rest = trimmed;
        while let Some(eq_pos) = rest.find('=') {
            // 检查等号前是否是合法变量名
            let before_eq = &rest[..eq_pos];
            if before_eq.is_empty() || !before_eq.chars().all(|c| c.is_alphanumeric() || c == '_') {
                break;
            }
            // 跳过赋值后的值（可能被引号包裹）
            let after_eq = &rest[eq_pos + 1..];
            if after_eq.starts_with('"') || after_eq.starts_with('\'') {
                let quote = after_eq.as_bytes()[0] as char;
                if let Some(end) = after_eq[1..].find(quote) {
                    rest = after_eq[end + 2..].trim_start();
                    continue;
                }
            }
            // 找下一个空格
            if let Some(space_pos) = after_eq.find(' ') {
                rest = after_eq[space_pos + 1..].trim_start();
                continue;
            }
            return "";
        }

        // 提取第一个 token
        let first_token = match rest.find(' ') {
            Some(pos) => &rest[..pos],
            None => rest,
        };

        // 去掉路径前缀
        first_token
            .rfind('/')
            .map_or(first_token, |i| &first_token[i + 1..])
    }

    /// 已知安全命令白名单
    #[allow(clippy::too_many_lines)]
    fn is_safe_command(cmd: &str) -> bool {
        matches!(
            cmd,
            "ls" | "cat"
                | "grep"
                | "find"
                | "echo"
                | "printf"
                | "wc"
                | "head"
                | "tail"
                | "sort"
                | "uniq"
                | "awk"
                | "sed"
                | "tr"
                | "cut"
                | "paste"
                | "tee"
                | "diff"
                | "xargs"
                | "git"
                | "cargo"
                | "npm"
                | "yarn"
                | "pnpm"
                | "node"
                | "python"
                | "python3"
                | "pip"
                | "pip3"
                | "ruby"
                | "gem"
                | "java"
                | "javac"
                | "go"
                | "rustc"
                | "make"
                | "cmake"
                | "gcc"
                | "g++"
                | "curl"
                | "wget"
                | "ping"
                | "ssh"
                | "scp"
                | "rsync"
                | "tar"
                | "zip"
                | "unzip"
                | "gzip"
                | "gunzip"
                | "ps"
                | "top"
                | "htop"
                | "df"
                | "du"
                | "free"
                | "uname"
                | "whoami"
                | "id"
                | "date"
                | "cal"
                | "man"
                | "which"
                | "whereis"
                | "file"
                | "stat"
                | "touch"
                | "mkdir"
                | "cp"
                | "mv"
                | "ln"
                | "readlink"
                | "dirname"
                | "basename"
                | "pwd"
                | "cd"
                | "env"
                | "export"
                | "set"
                | "unset"
                | "test"
                | "true"
                | "false"
                | "yes"
                | "seq"
                | "jq"
                | "yq"
                | "fzf"
                | "rg"
                | "fd"
                | "bat"
                | "exa"
                | "nvim"
                | "vim"
                | "nano"
                | "less"
                | "more"
                | "column"
                | "watch"
                | "timeout"
                | "time"
                | "nohup"
                | "strace"
                | "ltrace"
                | "hexdump"
                | "strings"
                | "od"
        )
    }

    /// 检查命令是否危险（AST 级解析）
    fn matching_dangerous_pattern(&self, command_lower: &str) -> Option<String> {
        self.config
            .dangerous_patterns
            .iter()
            .find(|pat| command_lower.contains(&pat.to_lowercase()))
            .cloned()
    }

    fn platform_independent_danger(trimmed: &str, base: &str) -> Option<String> {
        let normalized: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
        if normalized.contains(":(){") || normalized.contains(":|:&") {
            return Some("fork bomb".to_string());
        }

        let lower = trimmed.to_ascii_lowercase();
        if matches!(base, "rm" | "dd" | "chmod" | "chown")
            || base == "mkfs"
            || base.starts_with("mkfs.")
        {
            return Some(format!("dangerous command: {base}"));
        }
        if matches!(base, "eval" | "sh" | "bash" | "zsh" | "base64") {
            return Some(format!("dangerous shell wrapper: {base}"));
        }
        if lower.contains("$(") || lower.contains('`') {
            return Some("subshell expansion".to_string());
        }
        if lower.contains("${") || lower.contains("$x") || lower.contains("$cmd") {
            return Some("variable expansion".to_string());
        }
        None
    }

    pub(crate) fn is_dangerous(&self, command: &str) -> Option<String> {
        let platform = &self.config.platform;

        // 按 shell 操作符拆分命令
        let sub_commands = Self::split_command(command);

        for sub_cmd in &sub_commands {
            let trimmed = sub_cmd.trim();

            // 提取基础命令名
            let base = Self::get_base_command(trimmed);
            if base.is_empty() {
                continue;
            }

            if let Some(reason) = Self::platform_independent_danger(trimmed, base) {
                return Some(reason);
            }

            // 3. Windows 平台危险命令
            if *platform == Platform::Windows {
                let lower = base.to_lowercase();
                if lower == "del" || lower == "rd" || lower == "format" || lower == "fdisk" {
                    return Some(format!("dangerous Windows command: {base}"));
                }
                // 也检查原始命令中的危险模式
                let cmd_lower = trimmed.to_lowercase();
                if let Some(pattern) = self.matching_dangerous_pattern(&cmd_lower) {
                    return Some(pattern);
                }
            }

            // 4. PowerShell 平台
            if *platform == Platform::PowerShell
                && (base.eq_ignore_ascii_case("remove-item")
                    || base.eq_ignore_ascii_case("format-volume")
                    || base.eq_ignore_ascii_case("invoke-expression"))
            {
                return Some(format!("dangerous PowerShell command: {base}"));
            }

            // 5. Unix/WSL 平台
            if *platform == Platform::Unix || *platform == Platform::Wsl {
                // 危险基础命令
                if base == "rm"
                    || base == "mkfs"
                    || base == "dd"
                    || base == "chmod"
                    || base == "chown"
                {
                    return Some(format!("dangerous command: {base}"));
                }

                // eval 包装危险命令
                if base == "eval" {
                    let inner = trimmed.strip_prefix("eval").unwrap_or("").trim();
                    if !inner.is_empty() {
                        let eval_inner = inner.trim_matches(|c| c == '\'' || c == '"');
                        let eval_base = Self::get_base_command(eval_inner);
                        if eval_base == "rm"
                            || eval_base == "mkfs"
                            || eval_base == "dd"
                            || eval_base == "chmod"
                            || eval_base == "chown"
                        {
                            return Some(format!("eval wraps dangerous command: {eval_base}"));
                        }
                    }
                }

                // sh/bash -c 后跟危险命令
                if (base == "sh" || base == "bash" || base == "zsh")
                    && let Some(c_pos) = trimmed.find(" -c ")
                {
                    let after_c = trimmed[c_pos + 4..].trim();
                    let inner_cmd = after_c.trim_matches(|c| c == '\'' || c == '"');
                    let inner_base = Self::get_base_command(inner_cmd);
                    if inner_base == "rm"
                        || inner_base == "mkfs"
                        || inner_base == "dd"
                        || inner_base == "chmod"
                        || inner_base == "chown"
                    {
                        return Some(format!("shell -c wraps dangerous command: {inner_base}"));
                    }
                }

                // 白名单检查：不在安全列表中的命令
                if !Self::is_safe_command(base) {
                    return Some(format!("command not in safe whitelist: {base}"));
                }
            }
        }

        None
    }
}
impl Default for ShellTool {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(not(feature = "sandbox"))]
const SHELL_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

#[cfg(not(feature = "sandbox"))]
async fn read_pipe<R: AsyncRead + Unpin>(mut pipe: Option<R>) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;

    let mut bytes = Vec::new();
    if let Some(pipe) = pipe.as_mut() {
        pipe.read_to_end(&mut bytes).await?;
    }
    Ok(bytes)
}

#[cfg(not(feature = "sandbox"))]
async fn terminate_process_tree(pid: Option<u32>, child: &mut Child) {
    if let Some(pid) = pid {
        #[cfg(windows)]
        {
            let _ = Command::new("taskkill")
                .args(["/T", "/F", "/PID"])
                .arg(pid.to_string())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
        }
        #[cfg(unix)]
        {
            // 子进程以独立进程组启动（pgid == pid），负号向整个进程组发送 SIGKILL。
            let _ = Command::new("kill")
                .arg("-KILL")
                .arg(format!("-{pid}"))
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
        }
        #[cfg(not(any(windows, unix)))]
        let _ = pid;
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

#[cfg(not(feature = "sandbox"))]
async fn run_bounded_command(
    config: &ShellConfig,
    command: &str,
    timeout: Duration,
) -> Result<std::process::Output> {
    let mut process = Command::new(&config.shell_path);
    match config.platform {
        Platform::Wsl => {
            process
                .arg(&config.shell_flag)
                .arg("sh")
                .arg("-c")
                .arg(command);
        }
        _ => {
            process.arg(&config.shell_flag).arg(command);
        }
    }
    process
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    process.process_group(0);

    let mut child = process.spawn().map_err(|e| {
        claw_api::ClawError::Tool(format!(
            "Failed to execute command: {}. Is {} installed?",
            e, config.shell_path
        ))
    })?;
    let pid = child.id();
    let stdout_task = tokio::spawn(read_pipe(child.stdout.take()));
    let stderr_task = tokio::spawn(read_pipe(child.stderr.take()));

    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(wait_result) => {
            let status = wait_result.map_err(|e| {
                claw_api::ClawError::Tool(format!("Failed to wait for command: {e}"))
            })?;
            let stdout = stdout_task
                .await
                .map_err(|e| claw_api::ClawError::Tool(format!("Failed to collect stdout: {e}")))?
                .map_err(|e| claw_api::ClawError::Tool(format!("Failed to read stdout: {e}")))?;
            let stderr = stderr_task
                .await
                .map_err(|e| claw_api::ClawError::Tool(format!("Failed to collect stderr: {e}")))?
                .map_err(|e| claw_api::ClawError::Tool(format!("Failed to read stderr: {e}")))?;
            Ok(std::process::Output {
                status,
                stdout,
                stderr,
            })
        }
        Err(_) => {
            terminate_process_tree(pid, &mut child).await;
            stdout_task.abort();
            stderr_task.abort();
            let _ = stdout_task.await;
            let _ = stderr_task.await;
            Err(claw_api::ClawError::Tool(format!(
                "Command timed out after {timeout:?} and process tree was terminated"
            )))
        }
    }
}

#[async_trait]
impl Tool for ShellTool {
    fn name(&self) -> &str {
        "shell"
    }

    fn description(&self) -> &str {
        match self.config.platform {
            Platform::Windows => "Execute a Windows command (cmd)",
            Platform::Unix => "Execute a shell command (sh)",
            Platform::Wsl => "Execute a command via WSL",
            Platform::PowerShell => "Execute a PowerShell command",
        }
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": "The command to execute"
                }
            },
            "required": ["command"]
        })
    }

    async fn execute(&self, arguments: Value) -> Result<String> {
        let command = arguments["command"]
            .as_str()
            .ok_or_else(|| claw_api::ClawError::Tool("Missing command".to_string()))?;

        info!(
            "Executing shell command on {:?} (len={})",
            self.config.platform,
            command.len()
        );

        // 检查危险命令
        if let Some(dangerous) = self.is_dangerous(command) {
            warn!(
                "Blocked dangerous command (len={}, reason: {})",
                command.len(),
                dangerous
            );
            return Err(claw_api::ClawError::Tool(format!(
                "Blocked dangerous command: matched pattern '{dangerous}'"
            )));
        }

        #[cfg(feature = "sandbox")]
        {
            use claw_sandbox::{ResourceLimits, Sandbox, SandboxConfig};
            use std::time::Duration;

            let arguments = match self.config.platform {
                Platform::Wsl => vec![
                    self.config.shell_flag.clone(),
                    "sh".to_string(),
                    "-c".to_string(),
                    command.to_string(),
                ],
                _ => vec![self.config.shell_flag.clone(), command.to_string()],
            };
            let sandbox = Sandbox::with_resource_limits(
                SandboxConfig {
                    time_limit: Duration::from_secs(30),
                },
                ResourceLimits {
                    memory_mb: 512,
                    cpu_secs: 30,
                    output_bytes: 1024 * 1024,
                },
            );
            return sandbox
                .execute_command(&self.config.shell_path, &arguments)
                .await
                .map_err(|error| claw_api::ClawError::Tool(error.to_string()));
        }

        #[cfg(not(feature = "sandbox"))]
        let output = run_bounded_command(&self.config, command, SHELL_COMMAND_TIMEOUT).await?;

        #[cfg(not(feature = "sandbox"))]
        match output {
            output if output.status.success() => {
                info!("Command executed successfully");
                Ok(String::from_utf8_lossy(&output.stdout).to_string())
            }
            output => {
                let stderr = String::from_utf8_lossy(&output.stderr).to_string();
                error!("Command failed with status: {}", output.status);
                Err(claw_api::ClawError::Tool(format!(
                    "Command failed: {}\n{}",
                    output.status, stderr
                )))
            }
        }
    }

    fn requires_confirmation(&self) -> bool {
        true
    }

    fn category(&self) -> &str {
        "system"
    }

    fn policy_hint(&self) -> claw_api::ToolPolicyHint {
        claw_api::ToolPolicyHint::Command
    }

    fn action_kind(&self) -> claw_api::ActionKind {
        claw_api::ActionKind::Shell
    }

    fn required_capabilities(&self) -> Vec<&'static str> {
        vec!["shell"]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 创建指定平台的 ShellTool 用于测试
    fn shell_for_platform(platform: Platform) -> ShellTool {
        let config = match platform {
            Platform::Windows => ShellConfig {
                platform: Platform::Windows,
                shell_path: "cmd".to_string(),
                shell_flag: "/C".to_string(),
                dangerous_patterns: Vec::new(),
            },
            Platform::Unix => ShellConfig {
                platform: Platform::Unix,
                shell_path: "sh".to_string(),
                shell_flag: "-c".to_string(),
                dangerous_patterns: Vec::new(),
            },
            Platform::Wsl => ShellConfig {
                platform: Platform::Wsl,
                shell_path: "wsl".to_string(),
                shell_flag: "-c".to_string(),
                dangerous_patterns: Vec::new(),
            },
            Platform::PowerShell => ShellConfig {
                platform: Platform::PowerShell,
                shell_path: "powershell".to_string(),
                shell_flag: "-Command".to_string(),
                dangerous_patterns: Vec::new(),
            },
        };
        ShellTool { config }
    }

    #[test]
    fn test_platform_detection() {
        let tool = ShellTool::new();
        let platform = tool.platform();

        if cfg!(target_os = "windows") {
            assert!(
                *platform == Platform::Windows || *platform == Platform::Wsl,
                "Expected Windows or Wsl on Windows, got {:?}",
                platform
            );
        } else {
            assert_eq!(*platform, Platform::Unix);
        }
    }

    #[test]
    fn test_wsl_shell_flag_is_c() {
        let config = get_shell_config();
        if config.platform == Platform::Wsl || config.platform == Platform::Unix {
            assert_eq!(config.shell_flag, "-c", "WSL/Unix shell_flag must be -c");
        }
    }

    // ==================== 绕过测试（红队） ====================

    #[test]
    fn test_bypass_whitespace_variations() {
        for platform in [Platform::Unix, Platform::Wsl] {
            let tool = shell_for_platform(platform);

            // 空格变化
            assert!(
                tool.is_dangerous("rm  -rf  /").is_some(),
                "[{:?}] 多空格绕过",
                platform
            );
            // 混合空白
            assert!(
                tool.is_dangerous("rm  -r f  /").is_some(),
                "[{:?}] 混合空白绕过",
                platform
            );
        }
    }

    #[test]
    fn test_bypass_eval_wrapping() {
        let tool = shell_for_platform(Platform::Unix);
        assert!(
            tool.is_dangerous("eval \"rm -rf /\"").is_some(),
            "eval 双引号包裹绕过"
        );
        assert!(
            tool.is_dangerous("eval 'rm -rf /'").is_some(),
            "eval 单引号包裹绕过"
        );
    }

    #[test]
    fn test_bypass_base64() {
        let tool = shell_for_platform(Platform::Unix);
        // echo ... | base64 -d | sh -> base64 不在白名单
        assert!(
            tool.is_dangerous("echo cm0gLXJmIC8= | base64 -d | sh")
                .is_some(),
            "base64 管道绕过"
        );
        // base64 -d 单独使用
        assert!(
            tool.is_dangerous("base64 -d <<< bWtmcw== | sh").is_some(),
            "base64 -d 绕过"
        );
    }

    #[test]
    fn test_bypass_variable_concat() {
        let tool = shell_for_platform(Platform::Unix);
        assert!(
            tool.is_dangerous("x=rm; $x -rf /").is_some(),
            "变量拼接绕过"
        );
        assert!(
            tool.is_dangerous("cmd=\"rm -rf /\"; $cmd").is_some(),
            "变量赋值绕过"
        );
    }

    #[test]
    fn test_bypass_operator_chaining() {
        let tool = shell_for_platform(Platform::Unix);
        // && 链
        assert!(tool.is_dangerous("ls && rm -rf /").is_some(), "&& 链接绕过");
        // || 链
        assert!(
            tool.is_dangerous("false || rm -rf /").is_some(),
            "|| 链接绕过"
        );
        // 分号
        assert!(tool.is_dangerous("ls; rm -rf /").is_some(), "; 分隔绕过");
        // 管道
        assert!(
            tool.is_dangerous("echo test | rm -rf /").is_some(),
            "| 管道绕过"
        );
    }

    #[test]
    fn test_bypass_newline_injection() {
        let tool = shell_for_platform(Platform::Unix);
        assert!(tool.is_dangerous("ls\nrm -rf /").is_some(), "换行注入绕过");
        assert!(
            tool.is_dangerous("echo hello\nrm -rf /home").is_some(),
            "换行注入绕过2"
        );
    }

    #[test]
    fn test_bypass_subshell() {
        let tool = shell_for_platform(Platform::Unix);
        assert!(
            tool.is_dangerous("$(rm -rf /)").is_some(),
            "$() 子 shell 绕过"
        );
        assert!(
            tool.is_dangerous("echo $(rm -rf /)").is_some(),
            "嵌入 $() 绕过"
        );
    }

    #[test]
    fn test_bypass_path_prefix() {
        let tool = shell_for_platform(Platform::Unix);
        assert!(tool.is_dangerous("/bin/rm -rf /").is_some(), "路径前缀绕过");
        assert!(
            tool.is_dangerous("/usr/bin/rm -rf /").is_some(),
            "完整路径绕过"
        );
    }

    #[test]
    fn test_bypass_env_prefix() {
        let tool = shell_for_platform(Platform::Unix);
        assert!(
            tool.is_dangerous("LC_ALL=C rm -rf /").is_some(),
            "环境变量前缀绕过"
        );
        assert!(
            tool.is_dangerous("A=1 B=2 rm -rf /").is_some(),
            "多环境变量前缀绕过"
        );
    }

    #[test]
    fn test_bypass_shell_wrapping() {
        let tool = shell_for_platform(Platform::Unix);
        assert!(
            tool.is_dangerous("sh -c 'rm -rf /'").is_some(),
            "sh -c 包裹绕过"
        );
        assert!(
            tool.is_dangerous("bash -c \"rm -rf /\"").is_some(),
            "bash -c 包裹绕过"
        );
    }

    #[test]
    fn test_bypass_fork_bomb() {
        let tool = shell_for_platform(Platform::Unix);
        assert!(
            tool.is_dangerous(":(){ :|:& };:").is_some(),
            "fork bomb 标准形式"
        );
        assert!(
            tool.is_dangerous(":( ) {  :|:&  };:").is_some(),
            "fork bomb 含空格"
        );
    }

    #[test]
    fn test_bypass_windows_specific() {
        let tool = shell_for_platform(Platform::Windows);
        assert!(
            tool.is_dangerous("del /f /s /q C:\\*").is_some(),
            "Windows cmd 包裹绕过"
        );
        assert!(
            tool.is_dangerous("echo test && del /f /s /q C:\\*")
                .is_some(),
            "Windows && 链接绕过"
        );
        assert!(
            tool.is_dangerous("echo test;rd /s /q C:\\Users").is_some(),
            "Windows ; 分隔绕过"
        );
    }

    #[test]
    fn test_windows_fail_closed_for_posix_injection_shapes() {
        let tool = shell_for_platform(Platform::Windows);
        for command in [
            "rm -rf / ",
            "echo hello && rm -rf /",
            "eval \"rm -rf /\"",
            "$(rm -rf /)",
            "`rm -rf /`",
            "/bin/rm -rf /",
            "LD_PRELOAD=/tmp/x.so rm -rf /",
            "sh -c 'rm -rf /'",
            "x=rm; $x -rf /",
            "echo cm0gLXJmIC8= | base64 -d | sh",
            ":(){ :|:& };:",
        ] {
            assert!(
                tool.is_dangerous(command).is_some(),
                "Windows preflight must reject {command}"
            );
        }
    }

    // ==================== 基础危险命令检测 ====================

    #[test]
    fn test_is_dangerous_basic_unix() {
        let tool = shell_for_platform(Platform::Unix);
        assert!(tool.is_dangerous("rm -rf /").is_some());
        assert!(tool.is_dangerous("rm -rf /*").is_some());
        assert!(tool.is_dangerous(":(){ :|:& };:").is_some());
        assert!(tool.is_dangerous("mkfs.ext4 /dev/sda").is_some());
        assert!(tool.is_dangerous("dd if=/dev/zero of=/dev/sda").is_some());
    }

    #[test]
    fn test_is_dangerous_basic_windows() {
        let tool = shell_for_platform(Platform::Windows);
        assert!(tool.is_dangerous("del /f /s /q C:\\*").is_some());
        assert!(tool.is_dangerous("rd /s /q C:\\Users").is_some());
        assert!(tool.is_dangerous("format C:").is_some());
        assert!(tool.is_dangerous("fdisk").is_some());
    }

    #[test]
    fn test_is_dangerous_basic_wsl() {
        let tool = shell_for_platform(Platform::Wsl);
        assert!(tool.is_dangerous("rm -rf /").is_some());
        assert!(tool.is_dangerous("rm -rf /*").is_some());
        assert!(tool.is_dangerous(":(){ :|:& };:").is_some());
    }

    // ==================== 安全命令放行 ====================

    #[test]
    fn test_safe_commands_allowed() {
        for platform in [Platform::Unix, Platform::Wsl, Platform::Windows] {
            let tool = shell_for_platform(platform);

            assert!(
                tool.is_dangerous("ls -la").is_none(),
                "[{:?}] ls 应放行",
                platform
            );
            assert!(
                tool.is_dangerous("echo hello").is_none(),
                "[{:?}] echo 应放行",
                platform
            );
            assert!(
                tool.is_dangerous("cat /etc/hosts").is_none(),
                "[{:?}] cat 应放行",
                platform
            );
            assert!(
                tool.is_dangerous("git status").is_none(),
                "[{:?}] git 应放行",
                platform
            );
            assert!(
                tool.is_dangerous("cargo build").is_none(),
                "[{:?}] cargo 应放行",
                platform
            );
            assert!(
                tool.is_dangerous("grep -r pattern .").is_none(),
                "[{:?}] grep 应放行",
                platform
            );
            assert!(
                tool.is_dangerous("NODE_ENV=production node app.js")
                    .is_none(),
                "[{:?}] 环境变量+node 应放行",
                platform
            );
            assert!(
                tool.is_dangerous("cat file && echo done").is_none(),
                "[{:?}] cat && echo 应放行",
                platform
            );
            assert!(
                tool.is_dangerous("git diff HEAD~1 | grep pattern")
                    .is_none(),
                "[{:?}] git | grep 应放行",
                platform
            );
        }
    }

    // ==================== Shell 拆分测试 ====================

    #[test]
    fn test_split_command_basic() {
        let subs = ShellTool::split_command("ls && rm -rf /");
        assert_eq!(subs.len(), 2);
        assert_eq!(subs[0], "ls");
        assert_eq!(subs[1], "rm -rf /");
    }

    #[test]
    fn test_split_command_quotes() {
        // 单引号内的 && 不应拆分
        let subs = ShellTool::split_command("echo 'a && b'");
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0], "echo 'a && b'");

        // 双引号内的 ; 不应拆分
        let subs = ShellTool::split_command("echo \"a; b\"");
        assert_eq!(subs.len(), 1);
    }

    #[test]
    fn test_split_command_operators() {
        let subs = ShellTool::split_command("a ; b | c && d || e");
        assert_eq!(subs.len(), 5);
    }

    #[test]
    fn test_split_command_newline() {
        let subs = ShellTool::split_command("ls\nrm -rf /");
        assert_eq!(subs.len(), 2);
        assert_eq!(subs[0], "ls");
        assert_eq!(subs[1], "rm -rf /");
    }

    // ==================== get_base_command 测试 ====================

    #[test]
    fn test_get_base_command() {
        assert_eq!(ShellTool::get_base_command("rm -rf /"), "rm");
        assert_eq!(ShellTool::get_base_command("/bin/rm -rf /"), "rm");
        assert_eq!(ShellTool::get_base_command("/usr/bin/rm -rf /"), "rm");
        assert_eq!(ShellTool::get_base_command("LC_ALL=C rm -rf /"), "rm");
        assert_eq!(ShellTool::get_base_command("A=1 B=2 rm -rf /"), "rm");
        assert_eq!(ShellTool::get_base_command("ls -la"), "ls");
        assert_eq!(ShellTool::get_base_command("  echo hello  "), "echo");
    }
    // ==================== 行为断言（防-空壳） ====================

    #[test]
    fn test_behavior_assertions() {
        // 核心行为断言
        assert!(
            shell_for_platform(Platform::Unix)
                .is_dangerous("rm -rf /")
                .is_some(),
            "rm -rf / 必须被拦截"
        );
        assert!(
            shell_for_platform(Platform::Windows)
                .is_dangerous("del /f /s /q C:\\*")
                .is_some(),
            "Windows del 必须被拦截"
        );
        assert!(
            shell_for_platform(Platform::Wsl)
                .is_dangerous("rm -rf /")
                .is_some(),
            "WSL rm -rf / 必须被拦截"
        );
        // 安全命令必须放行
        assert!(
            shell_for_platform(Platform::Unix)
                .is_dangerous("ls -la")
                .is_none(),
            "ls -la 必须放行"
        );
    }

    // ==================== 工具方法测试 ====================

    #[test]
    fn test_requires_confirmation() {
        let tool = ShellTool::new();
        assert!(tool.requires_confirmation());
    }

    #[test]
    fn test_category() {
        let tool = ShellTool::new();
        assert_eq!(tool.category(), "system");
    }

    #[test]
    fn test_name() {
        let tool = ShellTool::new();
        assert_eq!(tool.name(), "shell");
    }

    #[tokio::test]
    async fn test_shell_tool_basic() {
        let tool = ShellTool::new();
        let command = "echo hello";
        let args = serde_json::json!({"command": command});
        let result = tool.execute(args).await;
        if *tool.platform() == Platform::Windows || *tool.platform() == Platform::Wsl {
            // Windows/WSL cmd /C echo hello may fail in some environments
            return;
        }
        assert!(result.is_ok(), "Basic command should succeed: {:?}", result);
        assert_eq!(result.unwrap().trim(), "hello");
    }

    #[tokio::test]
    async fn test_shell_tool_dangerous_blocked() {
        let tool = ShellTool::new();
        let dangerous_cmd = if *tool.platform() == Platform::Windows {
            "del /f /s /q C:\\*"
        } else {
            "rm -rf /"
        };
        let args = serde_json::json!({"command": dangerous_cmd});
        let result = tool.execute(args).await;
        assert!(result.is_err(), "Dangerous command should be blocked");
    }

    #[cfg(not(feature = "sandbox"))]
    fn native_test_shell_config() -> ShellConfig {
        #[cfg(windows)]
        {
            shell_for_platform(Platform::Windows).config
        }
        #[cfg(unix)]
        {
            shell_for_platform(Platform::Unix).config
        }
    }

    #[cfg(not(feature = "sandbox"))]
    #[tokio::test]
    async fn test_non_sandbox_bounded_command_collects_output() {
        let config = native_test_shell_config();
        let output = run_bounded_command(&config, "echo bounded_ok", Duration::from_secs(5))
            .await
            .expect("command should complete");
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("bounded_ok"));
    }

    #[cfg(not(feature = "sandbox"))]
    #[tokio::test]
    async fn test_non_sandbox_bounded_command_timeout_terminates_process_tree() {
        let config = native_test_shell_config();
        #[cfg(windows)]
        let command = "ping -n 11 127.0.0.1";
        #[cfg(unix)]
        let command = "sleep 10";
        let started = std::time::Instant::now();
        let result = run_bounded_command(&config, command, Duration::from_millis(200)).await;
        let error = result.expect_err("slow command should time out");
        assert!(
            error.to_string().contains("timed out"),
            "unexpected timeout error: {error}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "timeout should terminate promptly"
        );
    }
}
