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
        after_help = "示例：claw serve --socket /tmp/claw-private/runtime.sock --principal operator --microduck-socket /tmp/claw-private/robotd.sock\n启动前请创建归当前用户所有、权限为 0700 的 /tmp/claw-private 目录。\n未配置 --model-socket 时，只接受 microduck health 或显式技能请求；客户端须使用同一 --principal。"
    )]
    Serve {
        /// 宿主 socket 的绝对路径；父目录须由当前用户持有且权限为 0700。
        #[arg(long)]
        socket: std::path::PathBuf,
        /// 操作者身份（1 至 64 个 ASCII 字母、数字、点、下划线或连字符），须与 FSQ_GATEWAY_PRINCIPAL 一致。
        #[arg(long)]
        principal: String,
        /// 可选模型转发 socket；省略后接受健康查询及显式技能请求。
        #[arg(long)]
        model_socket: Option<std::path::PathBuf>,
        /// 可选 robotd socket；仅接入健康查询，不启用运动控制。
        #[arg(long)]
        microduck_socket: Option<std::path::PathBuf>,
        /// 独立 agent socket；仅在明确启用运动时装配。
        #[arg(long, requires_all = ["microduck_socket", "allow_motion"])]
        microduck_agent_socket: Option<std::path::PathBuf>,
        /// 显式启用受限运动意图；诊断 profile 仍只允许读取。
        #[arg(long, requires = "microduck_agent_socket")]
        allow_motion: bool,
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
    /// Prepare an isolated storage migration candidate; leave the original state unchanged.
    StorageMigrate {
        /// Existing source configuration; its runtime must be stopped and drained.
        #[arg(long)]
        source_config: std::path::PathBuf,
        /// New candidate directory in an existing parent directory.
        #[arg(long)]
        destination: std::path::PathBuf,
    },
    /// Read original run diagnostics from the existing private headless host.
    #[cfg(all(unix, feature = "headless"))]
    Debug {
        #[arg(long)]
        socket: std::path::PathBuf,
        #[arg(long)]
        principal: String,
        #[arg(long)]
        run_id: String,
    },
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
    /// Run a fixed skill through the shared runtime without calling a model.
    Skill {
        #[command(subcommand)]
        action: SkillAction,
    },
    /// Manage memory
    Memory {
        #[command(subcommand)]
        action: MemoryAction,
    },
    /// 部署包操作（组装校验事实源与 scripts/deploy/deploy-bundle.sh 的 Rust 下沉库一致）。
    Deploy {
        #[command(subcommand)]
        action: DeployAction,
    },
    /// 板上文件类健康探测（storage_ledger / wal_db_sizes），输出与
    /// docs/deploy/monitor-contract.md 第 1 节一致。
    #[command(
        after_help = "探测点: storage_ledger wal_db_sizes\n退出语义: 0=通过 1=未过阈值 2=不可用（整体取最坏级别）\n阈值用 CLAW_PROBE_* 环境变量（口径见 scripts/deploy/health-probe.sh 文件头）；\nbinary_alive/gateway_tcp/agent_socket_observe/log_tail/disk_free 仍归 health-probe.sh。"
    )]
    Probe {
        /// NDJSON 输出（每探测点一行 {"probe","status","value","expected"}）。
        #[arg(long)]
        json: bool,
        /// 只跑一个探测点。
        #[arg(long)]
        only: Option<String>,
        /// 数据根目录（未指定时按标准配置解析；相对当前目录）。
        #[arg(long)]
        data_root: Option<std::path::PathBuf>,
    },
    /// Start TUI interface
    #[cfg(feature = "tui")]
    Tui,
}

#[derive(Subcommand)]
pub(crate) enum DeployAction {
    /// 静态校验既有部署包或板端安装根（MANIFEST 自校验、FILE-COUNT、包内 claw
    /// ELF 身份、NEEDED 自足（glibc 家族按目标机宿主 ABI）、fail-closed 排除复查）。
    #[command(
        after_help = "校验对象是部署包目录（deploy-bundle.sh 或 cargo xtask bundle 的输出）；\n包内文件与清单不一致、缺运行库或命中排除模式时退出 1。"
    )]
    Verify {
        /// 部署包目录。
        #[arg(long)]
        bundle_dir: std::path::PathBuf,
    },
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
pub(crate) enum SkillAction {
    /// Validate a fixed plan and show its unresolved bindings without running it.
    #[cfg(all(unix, feature = "headless"))]
    Preview {
        name: String,
        #[arg(long, default_value = "{}")]
        args: String,
        #[arg(long, default_value = "default-agent")]
        agent_id: String,
        /// Existing host socket; preview uses its original registry and snapshot.
        #[arg(long)]
        socket: std::path::PathBuf,
        #[arg(long)]
        principal: String,
    },
    /// Execute a registered skill; confirmation, cancellation and ACK use the original run.
    Run {
        name: String,
        #[arg(long, default_value = "{}")]
        args: String,
        #[arg(long, default_value = "cli-skills")]
        thread_id: String,
        /// Reuse this ID after a lost reply; changed arguments are rejected.
        #[arg(long)]
        request_id: Option<String>,
        #[cfg(all(unix, feature = "device-bridge"))]
        #[arg(long)]
        microduck_socket: Option<std::path::PathBuf>,
        #[cfg(all(unix, feature = "device-bridge"))]
        #[arg(long, requires_all = ["microduck_socket", "allow_motion"])]
        microduck_agent_socket: Option<std::path::PathBuf>,
        /// Explicitly enable bounded motion intents on the host-selected agent socket.
        #[cfg(all(unix, feature = "device-bridge"))]
        #[arg(long, requires = "microduck_agent_socket")]
        allow_motion: bool,
    },
}

#[derive(Subcommand)]
pub(crate) enum MemoryAction {
    /// Store a new memory (maintenance bypass: offline write without RuntimeFacade
    /// admission; not available by default, requires --allow-maintenance-write).
    Store {
        /// Content to store
        #[arg(short, long)]
        content: String,
        /// Tags (comma-separated)
        #[arg(short, long, value_delimiter = ',')]
        tags: Vec<String>,
        /// Maintenance bypass: confirm an offline memory write without the
        /// RuntimeFacade admission/audit path.
        #[arg(long)]
        allow_maintenance_write: bool,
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
    /// Clear all memories through the RuntimeFacade projection surface.
    Clear,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn skill_run_preserves_explicit_arguments_and_stable_request_id() {
        let command = Cli::try_parse_from([
            "claw",
            "skill",
            "run",
            "inspect",
            "--args",
            "{\"mode\":\"bounded\"}",
            "--request-id",
            "request-1",
        ])
        .unwrap();
        let Commands::Skill {
            action:
                SkillAction::Run {
                    name,
                    args,
                    request_id,
                    ..
                },
        } = command.command
        else {
            panic!("wrong skill command");
        };
        assert_eq!(name, "inspect");
        assert_eq!(args, "{\"mode\":\"bounded\"}");
        assert_eq!(request_id.as_deref(), Some("request-1"));
    }

    #[cfg(all(unix, feature = "headless"))]
    #[test]
    fn serve_motion_requires_opt_in_and_both_sockets() {
        assert!(
            Cli::try_parse_from([
                "claw",
                "serve",
                "--socket",
                "/tmp/host.sock",
                "--principal",
                "operator",
                "--microduck-agent-socket",
                "/tmp/agent.sock"
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "claw",
                "serve",
                "--socket",
                "/tmp/host.sock",
                "--principal",
                "operator",
                "--microduck-socket",
                "/tmp/health.sock",
                "--microduck-agent-socket",
                "/tmp/agent.sock",
                "--allow-motion"
            ])
            .is_ok()
        );
    }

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
                MemoryAction::Store {
                    content,
                    tags,
                    allow_maintenance_write,
                } => {
                    assert_eq!(content, "hello world");
                    assert_eq!(tags, vec!["test", "unit"]);
                    assert!(!allow_maintenance_write);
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
