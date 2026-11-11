//! Shell executable detection and command wrapping.

/// The shell executable for the current platform.
#[cfg(test)] // 生产代码未调用，仅本文件测试使用
#[must_use]
pub fn shell_executable() -> &'static str {
    if cfg!(target_os = "windows") {
        "cmd"
    } else {
        "sh"
    }
}

/// Wrap a command string for the platform shell.
///
/// On Windows: `["/C", command]`
/// On Unix: `["-c", command]`
#[cfg(test)] // 生产代码未调用，仅本文件测试使用
#[must_use]
pub fn shell_args(command: &str) -> Vec<String> {
    if cfg!(target_os = "windows") {
        vec!["/C".to_string(), command.to_string()]
    } else {
        vec!["-c".to_string(), command.to_string()]
    }
}

/// Script file extension for the platform shell.
#[cfg(test)] // 生产代码未调用，仅本文件测试使用
#[must_use]
pub fn script_extension() -> &'static str {
    if cfg!(target_os = "windows") {
        "bat"
    } else {
        "sh"
    }
}

/// Whether the current platform has a usable shell.
///
/// Always true on Windows (cmd) and Unix (sh).
/// Could be false on stripped embedded systems.
#[must_use]
pub fn has_shell() -> bool {
    if cfg!(target_os = "windows") {
        true
    } else {
        std::process::Command::new("sh")
            .arg("-c")
            .arg("true")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_executable_is_correct() {
        if cfg!(target_os = "windows") {
            assert_eq!(shell_executable(), "cmd");
        } else {
            assert_eq!(shell_executable(), "sh");
        }
    }

    #[test]
    fn shell_args_has_correct_flag() {
        let args = shell_args("echo hello");
        assert_eq!(args.len(), 2);
        assert_eq!(args[1], "echo hello");
        if cfg!(target_os = "windows") {
            assert_eq!(args[0], "/C");
        } else {
            assert_eq!(args[0], "-c");
        }
    }

    #[test]
    fn script_extension_correct() {
        if cfg!(target_os = "windows") {
            assert_eq!(script_extension(), "bat");
        } else {
            assert_eq!(script_extension(), "sh");
        }
    }
}
