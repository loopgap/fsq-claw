//! CLI argument parsing definitions.
//!
//! Contains the `Cli` struct, `Commands` enum, and all subcommand action enums
//! (`ConfigAction`, `ToolAction`, `MemoryAction`) used by clap to parse
//! command-line arguments.

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "claw")]
#[command(version = env!("CARGO_PKG_VERSION"))]
#[command(about = "Claw AI Agent Runtime", long_about = None)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Commands,
}

#[derive(Subcommand)]
pub(crate) enum Commands {
    /// 启动无界面宿主，通过私有 Unix socket 接收请求。
    #[cfg(all(unix, feature = "headless"))]
    #[command(
        after_help = "示例：claw serve --socket /tmp/claw-private/runtime.sock --principal operator --microduck-socket /tmp/claw-private/robotd.sock\n启动前请创建归当前用户所有、权限为 0700 的 /tmp/claw-private 目录。"
    )]
    Serve {
        /// 宿主 socket 的绝对路径；父目录须由当前用户持有且权限为 0700。
        #[arg(long)]
        socket: std::path::PathBuf,
        /// 操作者身份（1 至 64 个 ASCII 字母、数字、点、下划线或连字符），须与 FSQ_GATEWAY_PRINCIPAL 一致。
        #[arg(long)]
        principal: String,
        /// 可选模型转发 socket；省略后仅接受 microduck health。
        #[arg(long)]
        model_socket: Option<std::path::PathBuf>,
        /// 可选 robotd socket；仅接入健康查询，不启用运动控制。
        #[arg(long)]
        microduck_socket: Option<std::path::PathBuf>,
    },
    /// Start interactive chat
    #[cfg(feature = "cloud-providers")]
    Chat {
        /// Model to use
        #[arg(short, long)]
        model: Option<String>,
    },
    /// Show status
    Status,
    /// 查看已登记宿主的重启次数和待使用许可（JSON）。
    #[command(
        after_help = "默认读取当前配置的 workspace.memory_dir；--data-dir 可指定数据根目录。读取时会在已有数据目录下创建 control 目录和锁文件，不授予许可，也不删除或重置记录。"
    )]
    RestartState {
        /// 数据根目录；省略时使用当前配置。
        #[arg(long)]
        data_dir: Option<std::path::PathBuf>,
    },
    /// 在确认旧宿主退出后申请一次重启许可（JSON）。
    #[command(
        after_help = "首次部署请先确认旧宿主已停止，再正常启动宿主完成登记；未登记时无法申请自动替换。记录损坏时请检查原因，不要删除或重置记录。"
    )]
    RestartPermit {
        /// 数据根目录；省略时使用当前配置。
        #[arg(long)]
        data_dir: Option<std::path::PathBuf>,
    },
    /// Manage configuration
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Manage tools
    Tool {
        #[command(subcommand)]
        action: ToolAction,
    },
    /// Manage memory
    Memory {
        #[command(subcommand)]
        action: MemoryAction,
    },
    /// Start TUI interface
    #[cfg(feature = "tui")]
    Tui,
}

#[derive(Subcommand)]
pub(crate) enum ConfigAction {
    /// Show current configuration
    Show,
    /// Set a configuration value
    Set { key: String, value: String },
}

#[derive(Subcommand)]
pub(crate) enum ToolAction {
    /// List all available tools
    List,
    /// Show tool details
    Info {
        /// Tool name
        name: String,
    },
    /// Test a tool
    Test {
        /// Tool name
        name: String,
        /// Test arguments (JSON)
        #[arg(short, long)]
        args: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum MemoryAction {
    /// Store a new memory
    Store {
        /// Content to store
        #[arg(short, long)]
        content: String,
        /// Tags (comma-separated)
        #[arg(short, long, value_delimiter = ',')]
        tags: Vec<String>,
    },
    /// Search memories
    Search {
        /// Search query
        #[arg(short, long)]
        query: String,
        /// Max results
        #[arg(short, long, default_value = "10")]
        limit: usize,
    },
    /// List all memories
    List,
    /// Clear all memories
    Clear,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[cfg(all(unix, feature = "headless"))]
    #[test]
    fn test_serve_help_describes_the_offline_setup() {
        let error = match Cli::try_parse_from(["claw", "serve", "--help"]) {
            Err(error) => error,
            Ok(_) => panic!("Expected help output"),
        };
        assert_eq!(error.kind(), clap::error::ErrorKind::DisplayHelp);
        let help = error.to_string();
        for required in [
            "--socket",
            "--principal",
            "--microduck-socket",
            "0700",
            "microduck health",
        ] {
            assert!(help.contains(required), "missing {required} in help");
        }
    }

    #[cfg(feature = "cloud-providers")]
    #[test]
    fn test_cli_chat_command() {
        let cli = Cli::try_parse_from(["claw", "chat", "--model", "gpt-4"]).unwrap();
        match cli.command {
            Commands::Chat { model } => {
                assert_eq!(model, Some("gpt-4".to_string()));
            }
            _ => panic!("Expected Chat command"),
        }
    }

    #[cfg(feature = "cloud-providers")]
    #[test]
    fn test_cli_chat_command_without_model() {
        let cli = Cli::try_parse_from(["claw", "chat"]).unwrap();
        match cli.command {
            Commands::Chat { model } => {
                assert!(model.is_none());
            }
            _ => panic!("Expected Chat command"),
        }
    }

    #[test]
    fn test_cli_status_command() {
        let cli = Cli::try_parse_from(["claw", "status"]).unwrap();
        assert!(matches!(cli.command, Commands::Status));
    }

    #[test]
    fn test_restart_commands_parse_data_dir_and_describe_initial_setup() {
        let cli = Cli::try_parse_from(["claw", "restart-state"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::RestartState { data_dir: None }
        ));
        let cli =
            Cli::try_parse_from(["claw", "restart-permit", "--data-dir", "test-root"]).unwrap();
        assert!(
            matches!(cli.command, Commands::RestartPermit { data_dir: Some(path) } if path == std::path::Path::new("test-root"))
        );
        let help = Cli::try_parse_from(["claw", "restart-permit", "--help"])
            .err()
            .unwrap()
            .to_string();
        assert!(help.contains("首次部署"));
        assert!(help.contains("--data-dir"));
        assert!(help.contains("未登记"));
    }

    #[test]
    fn test_cli_config_show_command() {
        let cli = Cli::try_parse_from(["claw", "config", "show"]).unwrap();
        match cli.command {
            Commands::Config { action } => {
                assert!(matches!(action, ConfigAction::Show));
            }
            _ => panic!("Expected Config command"),
        }
    }

    #[test]
    fn test_cli_config_set_command() {
        let cli = Cli::try_parse_from(["claw", "config", "set", "agent.model", "gpt-4"]).unwrap();
        match cli.command {
            Commands::Config { action } => match action {
                ConfigAction::Set { key, value } => {
                    assert_eq!(key, "agent.model");
                    assert_eq!(value, "gpt-4");
                }
                _ => panic!("Expected Config Set action"),
            },
            _ => panic!("Expected Config command"),
        }
    }

    #[test]
    fn test_cli_tool_list_command() {
        let cli = Cli::try_parse_from(["claw", "tool", "list"]).unwrap();
        match cli.command {
            Commands::Tool { action } => {
                assert!(matches!(action, ToolAction::List));
            }
            _ => panic!("Expected Tool command"),
        }
    }

    #[test]
    fn test_cli_tool_info_command() {
        let cli = Cli::try_parse_from(["claw", "tool", "info", "shell"]).unwrap();
        match cli.command {
            Commands::Tool { action } => match action {
                ToolAction::Info { name } => {
                    assert_eq!(name, "shell");
                }
                _ => panic!("Expected Tool Info action"),
            },
            _ => panic!("Expected Tool command"),
        }
    }

    #[test]
    #[cfg(feature = "tui")]
    fn test_cli_tui_command() {
        let cli = Cli::try_parse_from(["claw", "tui"]).unwrap();
        assert!(matches!(cli.command, Commands::Tui));
    }

    #[test]
    fn test_cli_memory_store_command() {
        let cli = Cli::try_parse_from([
            "claw",
            "memory",
            "store",
            "--content",
            "hello world",
            "--tags",
            "test,unit",
        ])
        .unwrap();
        match cli.command {
            Commands::Memory { action } => match action {
                MemoryAction::Store { content, tags } => {
                    assert_eq!(content, "hello world");
                    assert_eq!(tags, vec!["test", "unit"]);
                }
                _ => panic!("Expected Memory Store action"),
            },
            _ => panic!("Expected Memory command"),
        }
    }

    #[test]
    fn test_cli_memory_search_command() {
        let cli = Cli::try_parse_from([
            "claw",
            "memory",
            "search",
            "--query",
            "rust programming",
            "--limit",
            "5",
        ])
        .unwrap();
        match cli.command {
            Commands::Memory { action } => match action {
                MemoryAction::Search { query, limit } => {
                    assert_eq!(query, "rust programming");
                    assert_eq!(limit, 5);
                }
                _ => panic!("Expected Memory Search action"),
            },
            _ => panic!("Expected Memory command"),
        }
    }

    #[test]
    fn test_cli_invalid_subcommand_fails() {
        let result = Cli::try_parse_from(["claw", "invalid_cmd"]);
        assert!(result.is_err());
    }
}
