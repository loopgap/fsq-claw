#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]
use thiserror::Error;

/// 错误严重程度
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorSeverity {
    /// 低：提示性信息
    Low,
    /// 中：需要用户关注
    Medium,
    /// 高：操作失败但可恢复
    High,
    /// 严重：需要立即处理
    Critical,
}

/// TUI 错误类型
#[derive(Error, Debug)]
pub enum TuiError {
    /// IO 错误（文件读写、终端操作等）
    #[error("IO error: {0}")]
    Io(String),

    /// 渲染错误（ratatui 绘制失败等）
    #[error("Render error: {0}")]
    Render(String),

    /// 网络错误（存储错误消息，不依赖 reqwest 类型）
    #[error("Network error: {0}")]
    Network(String),

    /// 网络超时
    #[error("Timeout: {0}")]
    Timeout(String),

    /// LLM Provider 调用失败
    #[error("Provider error: {0}")]
    Provider(String),

    /// 认证失败（API 密钥无效等）
    #[error("Auth error: {0}")]
    Auth(String),

    /// 用户输入无效
    #[error("Invalid input: {0}")]
    InvalidInput(String),

    /// 工具执行失败
    #[error("Tool execution error: {0}")]
    ToolExecution(String),

    /// 通道通信错误
    #[error("Channel error: {0}")]
    Channel(String),

    /// 配置错误
    #[error("Config error: {0}")]
    Config(String),

    /// 运行时失败（durable 适配、快照补偿、事件通道）
    #[error("Runtime error: {0}")]
    Runtime(String),
}

impl TuiError {
    /// 获取用户友好的错误消息
    #[must_use]
    pub fn user_message(&self) -> String {
        match self {
            TuiError::Io(msg) => format!("读写操作失败: {msg}"),
            TuiError::Render(msg) => format!("界面渲染异常: {msg}"),

            TuiError::Network(msg) => {
                let lower = msg.to_lowercase();
                if lower.contains("timeout") || lower.contains("timed out") {
                    "网络连接超时，请检查网络".to_string()
                } else if lower.contains("connect") {
                    "无法连接到服务器，请检查网络设置".to_string()
                } else {
                    format!("网络请求失败: {msg}")
                }
            }

            TuiError::Timeout(detail) => {
                if detail.is_empty() {
                    "网络连接超时，请检查网络".to_string()
                } else {
                    format!("操作超时: {detail}")
                }
            }

            TuiError::Provider(msg) => {
                let lower = msg.to_lowercase();
                if lower.contains("rate") || lower.contains("limit") {
                    "请求频率过高，请稍后重试".to_string()
                } else if lower.contains("model") && lower.contains("not found") {
                    "所选模型不可用，请更换模型后重试".to_string()
                } else {
                    format!("AI 服务调用失败: {msg}")
                }
            }

            TuiError::Auth(msg) => {
                let lower = msg.to_lowercase();
                if lower.contains("expired") || lower.contains("过期") {
                    "认证已过期，请重新配置 API 密钥".to_string()
                } else {
                    "认证失败，请检查 API 密钥".to_string()
                }
            }

            TuiError::InvalidInput(msg) => format!("输入有误: {msg}"),
            TuiError::ToolExecution(msg) => format!("工具执行失败: {msg}"),
            TuiError::Channel(msg) => format!("通信异常: {msg}"),
            TuiError::Config(msg) => format!("配置错误: {msg}"),
            TuiError::Runtime(msg) => format!("运行时失败: {msg}"),
        }
    }

    /// 判断错误是否可重试
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        match self {
            TuiError::Io(_)
            | TuiError::Render(_)
            | TuiError::Auth(_)
            | TuiError::InvalidInput(_)
            | TuiError::ToolExecution(_)
            | TuiError::Config(_)
            // Durable 失败不得自动重试（AGENTS.md §4）。
            | TuiError::Runtime(_) => false,
            TuiError::Network(msg) => {
                let lower = msg.to_lowercase();
                lower.contains("timeout")
                    || lower.contains("timed out")
                    || lower.contains("connect")
            }
            TuiError::Timeout(_) => true,
            TuiError::Provider(msg) => {
                let lower = msg.to_lowercase();
                lower.contains("rate") || lower.contains("limit") || lower.contains("overloaded")
            }
            TuiError::Channel(_) => true,
        }
    }

    /// 获取错误严重程度
    #[must_use]
    pub fn severity(&self) -> ErrorSeverity {
        match self {
            TuiError::Io(_)
            | TuiError::Render(_)
            | TuiError::Provider(_)
            | TuiError::Channel(_) => ErrorSeverity::High,
            TuiError::Network(_) | TuiError::Timeout(_) | TuiError::ToolExecution(_) => {
                ErrorSeverity::Medium
            }
            TuiError::Auth(_) => ErrorSeverity::Critical,
            TuiError::InvalidInput(_) => ErrorSeverity::Low,
            TuiError::Config(_) => ErrorSeverity::Critical,
            TuiError::Runtime(_) => ErrorSeverity::High,
        }
    }

    /// 获取修复建议
    #[must_use]
    pub fn fix_suggestion(&self) -> Option<String> {
        match self {
            TuiError::Auth(_) => Some("请运行 :setup 配置 API 密钥".to_string()),
            TuiError::Network(msg) => {
                let lower = msg.to_lowercase();
                if lower.contains("timeout") || lower.contains("timed out") {
                    Some("请检查网络连接或稍后重试".to_string())
                } else if lower.contains("connect") {
                    Some("请检查网络连接和代理设置".to_string())
                } else {
                    Some("请检查网络设置".to_string())
                }
            }
            TuiError::Timeout(_) => Some("操作超时，请稍后重试".to_string()),
            TuiError::Provider(msg) => {
                let lower = msg.to_lowercase();
                if lower.contains("rate") || lower.contains("limit") {
                    Some("请求频率过高，请稍后重试".to_string())
                } else if lower.contains("model") && lower.contains("not found") {
                    Some("请运行 :model 切换可用模型".to_string())
                } else {
                    Some("请检查 API 密钥是否有效，或运行 :setup 重新配置".to_string())
                }
            }
            TuiError::Config(_) => Some("请检查配置文件格式是否正确".to_string()),
            TuiError::ToolExecution(_) => Some("工具执行失败，请检查参数是否正确".to_string()),
            TuiError::Channel(_) => Some("通信异常，请重启应用".to_string()),
            TuiError::Io(_) => Some("文件操作失败，请检查权限".to_string()),
            TuiError::Render(_) => Some("界面渲染异常，请重启应用".to_string()),
            TuiError::InvalidInput(_) => None,
            // 运行时失败与 API 密钥无关，绝不能引导去改凭据。
            TuiError::Runtime(_) => Some("请查看运行时诊断日志".to_string()),
        }
    }
}

impl From<std::io::Error> for TuiError {
    fn from(e: std::io::Error) -> Self {
        TuiError::Io(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_error_user_message_io() {
        let err = TuiError::Io("file not found".to_string());
        assert!(err.user_message().contains("读写操作失败"));
    }

    #[test]
    fn test_error_user_message_timeout() {
        let err = TuiError::Timeout(String::new());
        assert!(err.user_message().contains("网络连接超时"));
    }

    #[test]
    fn test_error_user_message_timeout_with_detail() {
        let err = TuiError::Timeout("request timeout".to_string());
        assert!(err.user_message().contains("request timeout"));
    }

    #[test]
    fn test_error_user_message_provider_rate_limit() {
        let err = TuiError::Provider("rate limit exceeded".to_string());
        assert!(err.user_message().contains("请求频率过高"));
    }

    #[test]
    fn test_error_user_message_provider_model_not_found() {
        let err = TuiError::Provider("model not found".to_string());
        assert!(err.user_message().contains("所选模型不可用"));
    }

    #[test]
    fn test_error_user_message_provider_generic() {
        let err = TuiError::Provider("some error".to_string());
        assert!(err.user_message().contains("AI 服务调用失败"));
    }

    #[test]
    fn test_error_user_message_auth_expired() {
        let err = TuiError::Auth("token expired".to_string());
        assert!(err.user_message().contains("认证已过期"));
    }

    #[test]
    fn test_error_user_message_auth_generic() {
        let err = TuiError::Auth("invalid key".to_string());
        assert!(err.user_message().contains("认证失败"));
    }

    #[test]
    fn test_error_is_retryable() {
        assert!(!TuiError::Io("".to_string()).is_retryable());
        assert!(!TuiError::Render("".to_string()).is_retryable());
        assert!(TuiError::Timeout("".to_string()).is_retryable());
        assert!(!TuiError::Auth("".to_string()).is_retryable());
        assert!(!TuiError::InvalidInput("".to_string()).is_retryable());
        assert!(!TuiError::ToolExecution("".to_string()).is_retryable());
        assert!(TuiError::Channel("".to_string()).is_retryable());
        assert!(!TuiError::Config("".to_string()).is_retryable());
    }

    #[test]
    fn test_error_is_retryable_provider_rate_limit() {
        let err = TuiError::Provider("rate limit".to_string());
        assert!(err.is_retryable());
    }

    #[test]
    fn test_error_is_retryable_provider_overloaded() {
        let err = TuiError::Provider("overloaded".to_string());
        assert!(err.is_retryable());
    }

    #[test]
    fn test_error_severity() {
        assert_eq!(TuiError::Io("".to_string()).severity(), ErrorSeverity::High);
        assert_eq!(
            TuiError::Render("".to_string()).severity(),
            ErrorSeverity::High
        );
        assert_eq!(
            TuiError::Timeout("".to_string()).severity(),
            ErrorSeverity::Medium
        );
        assert_eq!(
            TuiError::Provider("".to_string()).severity(),
            ErrorSeverity::High
        );
        assert_eq!(
            TuiError::Auth("".to_string()).severity(),
            ErrorSeverity::Critical
        );
        assert_eq!(
            TuiError::InvalidInput("".to_string()).severity(),
            ErrorSeverity::Low
        );
        assert_eq!(
            TuiError::ToolExecution("".to_string()).severity(),
            ErrorSeverity::Medium
        );
        assert_eq!(
            TuiError::Channel("".to_string()).severity(),
            ErrorSeverity::High
        );
        assert_eq!(
            TuiError::Config("".to_string()).severity(),
            ErrorSeverity::Critical
        );
    }

    #[test]
    fn test_error_from_io_error() {
        let io_err = std::io::Error::new(std::io::ErrorKind::NotFound, "test");
        let tui_err: TuiError = io_err.into();
        assert!(matches!(tui_err, TuiError::Io(_)));
    }

    #[test]
    fn test_error_severity_eq() {
        assert_eq!(ErrorSeverity::Low, ErrorSeverity::Low);
        assert_ne!(ErrorSeverity::Low, ErrorSeverity::High);
    }
}

#[test]
fn test_fix_suggestion_all_variants_present() {
    // 所有变体都应返回 Some，除了 InvalidInput
    assert!(TuiError::Io("".to_string()).fix_suggestion().is_some());
    assert!(TuiError::Render("".to_string()).fix_suggestion().is_some());
    assert!(TuiError::Timeout("".to_string()).fix_suggestion().is_some());
    assert!(
        TuiError::Provider("test".to_string())
            .fix_suggestion()
            .is_some()
    );
    assert!(
        TuiError::Auth("test".to_string())
            .fix_suggestion()
            .is_some()
    );
    assert!(
        TuiError::InvalidInput("".to_string())
            .fix_suggestion()
            .is_none()
    );
    assert!(
        TuiError::ToolExecution("".to_string())
            .fix_suggestion()
            .is_some()
    );
    assert!(TuiError::Channel("".to_string()).fix_suggestion().is_some());
    assert!(TuiError::Config("".to_string()).fix_suggestion().is_some());
}

#[test]
fn test_fix_suggestion_network() {
    // Network variant now uses String, no reqwest dependency needed
    let err = TuiError::Network("connection timed out".to_string());
    assert!(err.fix_suggestion().is_some());
    assert!(!err.fix_suggestion().unwrap().is_empty());
    let err2 = TuiError::Network("connect error".to_string());
    assert!(err2.fix_suggestion().is_some());
    let err3 = TuiError::Network("other error".to_string());
    assert!(err3.fix_suggestion().is_some());
}

#[test]
fn test_fix_suggestion_specific_values() {
    assert_eq!(
        TuiError::Auth("test".to_string()).fix_suggestion(),
        Some("请运行 :setup 配置 API 密钥".to_string())
    );
    assert_eq!(
        TuiError::Timeout("".to_string()).fix_suggestion(),
        Some("操作超时，请稍后重试".to_string())
    );
    assert_eq!(
        TuiError::Config("".to_string()).fix_suggestion(),
        Some("请检查配置文件格式是否正确".to_string())
    );
    assert_eq!(
        TuiError::ToolExecution("".to_string()).fix_suggestion(),
        Some("工具执行失败，请检查参数是否正确".to_string())
    );
    assert_eq!(
        TuiError::Channel("".to_string()).fix_suggestion(),
        Some("通信异常，请重启应用".to_string())
    );
    assert_eq!(
        TuiError::Io("".to_string()).fix_suggestion(),
        Some("文件操作失败，请检查权限".to_string())
    );
    assert_eq!(
        TuiError::Render("".to_string()).fix_suggestion(),
        Some("界面渲染异常，请重启应用".to_string())
    );
    assert_eq!(
        TuiError::InvalidInput("".to_string()).fix_suggestion(),
        None
    );
}

#[test]
fn test_fix_suggestion_provider_variants() {
    assert_eq!(
        TuiError::Provider("rate limit".to_string()).fix_suggestion(),
        Some("请求频率过高，请稍后重试".to_string())
    );
    assert_eq!(
        TuiError::Provider("model not found".to_string()).fix_suggestion(),
        Some("请运行 :model 切换可用模型".to_string())
    );
    assert_eq!(
        TuiError::Provider("some error".to_string()).fix_suggestion(),
        Some("请检查 API 密钥是否有效，或运行 :setup 重新配置".to_string())
    );
}

#[test]
fn test_fix_suggestion_auth() {
    let err = TuiError::Auth("invalid key".to_string());
    assert_eq!(
        err.fix_suggestion(),
        Some("请运行 :setup 配置 API 密钥".to_string())
    );
}

// Network 变体测试: 使用 String 值模拟各种网络错误场景
#[test]
fn test_fix_suggestion_timeout() {
    let err = TuiError::Timeout("request timeout".to_string());
    assert_eq!(
        err.fix_suggestion(),
        Some("操作超时，请稍后重试".to_string())
    );
}

#[test]
fn test_fix_suggestion_provider_rate_limit() {
    let err = TuiError::Provider("rate limit exceeded".to_string());
    assert_eq!(
        err.fix_suggestion(),
        Some("请求频率过高，请稍后重试".to_string())
    );
}

#[test]
fn test_fix_suggestion_provider_model_not_found() {
    let err = TuiError::Provider("model not found".to_string());
    assert_eq!(
        err.fix_suggestion(),
        Some("请运行 :model 切换可用模型".to_string())
    );
}

#[test]
fn test_fix_suggestion_provider_generic() {
    let err = TuiError::Provider("some error".to_string());
    assert_eq!(
        err.fix_suggestion(),
        Some("请检查 API 密钥是否有效，或运行 :setup 重新配置".to_string())
    );
}

#[test]
fn test_fix_suggestion_config() {
    let err = TuiError::Config("parse error".to_string());
    assert_eq!(
        err.fix_suggestion(),
        Some("请检查配置文件格式是否正确".to_string())
    );
}

#[test]
fn test_fix_suggestion_tool_execution() {
    let err = TuiError::ToolExecution("command failed".to_string());
    assert_eq!(
        err.fix_suggestion(),
        Some("工具执行失败，请检查参数是否正确".to_string())
    );
}

#[test]
fn test_fix_suggestion_channel() {
    let err = TuiError::Channel("broken pipe".to_string());
    assert_eq!(
        err.fix_suggestion(),
        Some("通信异常，请重启应用".to_string())
    );
}

#[test]
fn test_fix_suggestion_io() {
    let err = TuiError::Io("permission denied".to_string());
    assert_eq!(
        err.fix_suggestion(),
        Some("文件操作失败，请检查权限".to_string())
    );
}

#[test]
fn test_fix_suggestion_render() {
    let err = TuiError::Render("draw failed".to_string());
    assert_eq!(
        err.fix_suggestion(),
        Some("界面渲染异常，请重启应用".to_string())
    );
}

#[test]
fn test_fix_suggestion_invalid_input() {
    let err = TuiError::InvalidInput("bad command".to_string());
    assert_eq!(err.fix_suggestion(), None);
}

#[test]
fn test_all_error_types_have_fix_suggestion() {
    // 验证每个非 InvalidInput 错误类型都有修复建议
    let cases: Vec<(TuiError, &str)> = vec![
        (TuiError::Io("".to_string()), "文件操作失败"),
        (TuiError::Render("".to_string()), "界面渲染异常"),
        (TuiError::Timeout("".to_string()), "操作超时"),
        (TuiError::Provider("generic".to_string()), "API 密钥"),
        (TuiError::Auth("".to_string()), "运行 :setup"),
        (TuiError::ToolExecution("".to_string()), "工具执行失败"),
        (TuiError::Channel("".to_string()), "通信异常"),
        (TuiError::Config("".to_string()), "检查配置文件"),
    ];
    for (err, keyword) in cases {
        let suggestion = err.fix_suggestion();
        assert!(suggestion.is_some(), "{:?} should have fix suggestion", err);
        assert!(
            suggestion.unwrap().contains(keyword),
            "{:?} suggestion should contain '{}'",
            err,
            keyword
        );
    }
    // InvalidInput 不应该有修复建议
    assert!(
        TuiError::InvalidInput("".to_string())
            .fix_suggestion()
            .is_none()
    );
}

/// 运行时失败与 API 凭据无关，绝不能把操作员导向改密钥或 :setup。
#[test]
fn test_fix_suggestion_runtime_never_points_at_credentials() {
    let suggestion =
        TuiError::Runtime("durable action summary missing".to_string()).fix_suggestion();
    let suggestion = suggestion.expect("运行时失败应给出修复建议");
    assert!(
        !suggestion.contains("API 密钥"),
        "运行时失败不得建议改 API 密钥：{suggestion}"
    );
    assert!(
        !suggestion.contains(":setup"),
        "运行时失败不得建议运行 :setup：{suggestion}"
    );
    assert_eq!(suggestion, "请查看运行时诊断日志");
    assert!(!TuiError::Runtime("x".to_string()).is_retryable());
    assert_eq!(
        TuiError::Runtime("x".to_string()).user_message(),
        "运行时失败: x"
    );
}
