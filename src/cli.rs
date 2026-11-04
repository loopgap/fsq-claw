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
    /// Serve the headless agent over a private Unix socket.
    #[cfg(all(unix, feature = "headless"))]
    Serve {
        #[arg(long)]
        socket: std::path::PathBuf,
        #[arg(long)]
        principal: String,
        #[arg(long)]
        model_socket: Option<std::path::PathBuf>,
        /// Enable inspection of this host-selected robotd socket.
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
