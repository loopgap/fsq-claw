//! CLI subcommand handlers.
//!
//! Implements dispatch for Status, Config, Tool, and Memory subcommands.
//! Also contains shared helper functions used across the application.

use chrono::Utc;
use claw_api::{Action, ActionKind, ExecutionRequest, ExecutionState, PolicyDecision};
use claw_runtime::{RuntimeProfile, RuntimeServices};
use std::io::Write;

use crate::cli::{Commands, ConfigAction, MemoryAction, ToolAction};

pub(crate) fn runtime_profile() -> RuntimeProfile {
    // Cargo's `--all-features` necessarily enables both desktop and embedded
    // markers. An explicitly compiled desktop capability profile takes
    // precedence; embedded limits apply only when no desktop profile is
    // present. Dedicated embedded builds use `--no-default-features`.
    if cfg!(all(
        any(feature = "linux-embedded", feature = "minimal"),
        not(any(
            feature = "pc-agent",
            feature = "win-dev",
            feature = "linux-runtime"
        ))
    )) {
        RuntimeProfile::EmbeddedAgent
    } else {
        RuntimeProfile::PcAgent
    }
}

/// Load the layered configuration without hiding malformed or unreadable files.
pub(crate) fn load_config() -> anyhow::Result<claw_config::Config> {
    let current_dir = std::env::current_dir()?;
    let paths = claw_config::Config::standard_paths(&current_dir);
    Ok(claw_config::Config::try_load_with_fallback(
        &paths.local,
        &paths.global,
    )?)
}

pub(crate) fn action_kind_for_tool(tool_name: &str) -> ActionKind {
    match tool_name {
        "shell" | "bash" => ActionKind::Shell,
        "file" => ActionKind::File,
        "fetch" => ActionKind::Fetch,
        "grep" | "glob" => ActionKind::Search,
        "mcp" => ActionKind::Mcp,
        _ => ActionKind::Custom(tool_name.to_string()),
    }
}

#[cfg(any(feature = "cloud-providers", feature = "tui", test))]
pub(crate) fn load_credentials_to_config(config: &mut claw_config::Config) -> anyhow::Result<()> {
    claw_config::load_credentials_to_config(config)?;
    Ok(())
}

/// Dispatch a CLI subcommand to the appropriate handler.
pub(crate) async fn dispatch(action: crate::cli::Commands) -> anyhow::Result<()> {
    match action {
        #[cfg(all(unix, feature = "headless"))]
        Commands::Serve { .. } => anyhow::bail!("serve requires the headless host"),
        Commands::Status => {
            println!("Claw v{}", env!("CARGO_PKG_VERSION"));
            println!("Status: Unavailable (CLI is not connected to a live runtime)");
            let config_path = claw_config::Config::default_path();
            match claw_config::Config::load(&config_path) {
                Ok(config) => {
                    println!("Model: {}", config.agent.model);
                    println!(
                        "Provider: {}",
                        config
                            .providers
                            .anthropic
                            .map_or("none".to_string(), |p| if p.enabled {
                                p.model.clone()
                            } else {
                                "disabled".to_string()
                            })
                    );
                    println!(
                        "Memory: {} ({})",
                        config.memory.backend,
                        config.memory.path.display()
                    );
                }
                Err(_) if !config_path.exists() => {
                    println!("Config: not found at {}", config_path.display());
                    println!("Config: using defaults");
                }
                Err(error) => anyhow::bail!(
                    "configuration at '{}' is invalid and has no valid preimage: {error}",
                    config_path.display()
                ),
            }
        }
        Commands::Config { action } => match action {
            ConfigAction::Show => {
                let config = load_config()?;
                let content = toml::to_string_pretty(&config.redacted_for_display())?;
                println!("{content}");
            }
            ConfigAction::Set { key, value } => {
                let config_path = claw_config::Config::default_path();
                let mut config = if config_path.exists() {
                    claw_config::Config::load(&config_path)?
                } else {
                    claw_config::Config::default()
                };
                let key_clone = key.clone();
                let value_clone = value.clone();
                // Simple key=value setter
                match key.as_str() {
                    "agent.name" => config.agent.name = value,
                    // Changing the active model is a governed action. Writing it here
                    // would bypass RuntimeFacade, produce no durable proposal and leave
                    // no governance ledger entry, so the offline config editor refuses it
                    // rather than opening that side door.
                    "agent.model" => anyhow::bail!(
                        "agent.model is governed: it must go through the governance chain \
                         (propose -> human approve -> fingerprint apply). This offline config \
                         editor cannot produce a proposal, so it refuses the change. Use the \
                         runtime's governance path instead."
                    ),
                    "agent.temperature" => {
                        config.agent.temperature = value.parse::<f32>().map_err(|error| {
                            anyhow::anyhow!("invalid agent.temperature '{value}': {error}")
                        })?;
                    }
                    "agent.max_tokens" => {
                        config.agent.max_tokens = value.parse::<u32>().map_err(|error| {
                            anyhow::anyhow!("invalid agent.max_tokens '{value}': {error}")
                        })?;
                    }
                    "memory.backend" => config.memory.backend = value,
                    "memory.max_entries" => {
                        config.memory.max_entries = value.parse::<usize>().map_err(|error| {
                            anyhow::anyhow!("invalid memory.max_entries '{value}': {error}")
                        })?;
                    }
                    "security.sandbox_enabled" => {
                        config.security.sandbox_enabled = match value.as_str() {
                            "true" | "1" => true,
                            "false" | "0" => false,
                            _ => anyhow::bail!(
                                "invalid security.sandbox_enabled '{value}': expected true/false or 1/0"
                            ),
                        };
                    }
                    _ => anyhow::bail!(
                        "unknown config key '{key_clone}' (supported: agent.*, memory.*, security.sandbox_enabled)"
                    ),
                }
                config.save(&config_path)?;
                println!("Saved {key_clone} = {value_clone}");
            }
        },
        Commands::Tool { action } => {
            let parsed_tool_args = match &action {
                ToolAction::Test {
                    args: Some(args), ..
                } => Some(
                    serde_json::from_str(args)
                        .map_err(|error| anyhow::anyhow!("invalid tool arguments JSON: {error}"))?,
                ),
                ToolAction::Test { args: None, .. } => Some(serde_json::json!({})),
                _ => None,
            };
            let services = RuntimeServices::load(runtime_profile()).await?;
            let kernel = &services.kernel;
            let catalog = kernel.tool_catalog();

            match action {
                ToolAction::List => {
                    println!("Available tools:");
                    println!("{:<15} {:<40} CATEGORY", "NAME", "DESCRIPTION");
                    println!("{:-<15} {:-<40} ", "", "");
                    for tool in &catalog {
                        println!(
                            "{:<15} {:<40} {}",
                            tool.name, tool.description, tool.category
                        );
                    }
                }
                ToolAction::Info { name } => {
                    if let Some(tool) = catalog.iter().find(|tool| tool.name == name) {
                        println!("Tool: {}", tool.name);
                        println!("Description: {}", tool.description);
                        println!("Category: {}", tool.category);
                        println!("Requires confirmation: {}", tool.requires_confirmation);
                        println!("Parameters schema:");
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&tool.parameters).unwrap_or_default()
                        );
                    } else {
                        eprintln!("Tool '{name}' not found");
                        eprintln!(
                            "Available tools: {}",
                            catalog
                                .iter()
                                .map(|t| t.name.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        );
                    }
                }
                ToolAction::Test { name, .. } => {
                    if catalog.iter().any(|tool| tool.name == name) {
                        let arguments = parsed_tool_args.unwrap_or_else(|| serde_json::json!({}));
                        let semantics = kernel
                            .get_tool(&name)
                            .map(|tool| tool.semantics_for(&arguments))
                            .unwrap_or_default();
                        if semantics.external_side_effect && !semantics.read_only {
                            anyhow::bail!(
                                "state-changing tool tests must use the durable RuntimeFacade execution path"
                            );
                        }
                        println!("Testing tool '{name}' with args: {arguments}");

                        let requires_confirmation = matches!(
                            kernel.policy_decision(&name, &arguments),
                            PolicyDecision::Confirm { .. }
                        );
                        let action = Action::new(
                            format!("cli-tool-{name}"),
                            action_kind_for_tool(&name),
                            name.clone(),
                            arguments,
                        );
                        let request = ExecutionRequest::new("cli-tool", "cli tool test", action);
                        if requires_confirmation {
                            eprint!("⚠ Tool '{name}' requires confirmation. Execute? [y/N]: ");
                            std::io::stderr().flush().ok();
                            let mut confirm_input = String::new();
                            std::io::stdin().read_line(&mut confirm_input).ok();
                            if !confirm_input.trim().eq_ignore_ascii_case("y") {
                                kernel
                                    .confirmation_rejected(&request, "user cancelled CLI prompt")?;
                                println!("Aborted.");
                                services.shutdown().await?;
                                return Ok(());
                            }
                        }

                        let result = if requires_confirmation {
                            kernel.dispatch_confirmed(request).await
                        } else {
                            kernel.dispatch(request).await
                        };
                        let success = result.state == ExecutionState::Succeeded;

                        if success {
                            println!("Result:\n{}", result.output);
                        } else {
                            eprintln!("Error: {}", result.error.unwrap_or(result.output_summary));
                        }
                    } else {
                        eprintln!("Tool '{name}' not found");
                        eprintln!(
                            "Available tools: {}",
                            catalog
                                .iter()
                                .map(|t| t.name.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        );
                    }
                }
            }
            services.shutdown().await?;
        }
        Commands::Memory { action } => {
            let config = load_config()?;
            let services = RuntimeServices::start(&config, runtime_profile()).await?;
            let memory = services.memory();

            let operation_result: anyhow::Result<()> = async {
                match action {
                    MemoryAction::Store { content, tags } => {
                        let metadata = claw_api::MemoryMetadata {
                            source: "cli".to_string(),
                            timestamp: Utc::now(),
                            tags,
                            importance: 0.5,
                        };
                        let id = memory.store(content, metadata).await?;
                        println!("Stored memory with ID: {id}");
                    }
                    MemoryAction::Search { query, limit } => {
                        let results = memory.search(query, limit).await?;
                        if results.is_empty() {
                            println!("No memories found.");
                        } else {
                            println!("Found {} result(s):\n", results.len());
                            for (i, result) in results.iter().enumerate() {
                                println!(
                                    "{}. [score: {:.2}] {}",
                                    i + 1,
                                    result.score,
                                    result.entry.content
                                );
                                println!("   ID: {}", result.entry.id);
                                println!("   Tags: {}", result.entry.metadata.tags.join(", "));
                                println!("   Source: {}", result.entry.metadata.source);
                            }
                        }
                    }
                    MemoryAction::List => {
                        let results = memory.search(String::new(), 100).await?;
                        let count = memory.count().await?;
                        println!("Total memories: {count}\n");
                        for (i, result) in results.iter().enumerate() {
                            println!("{}. {}", i + 1, result.entry.content);
                            println!("   ID: {}", result.entry.id);
                            println!("   Tags: {}", result.entry.metadata.tags.join(", "));
                        }
                    }
                    MemoryAction::Clear => {
                        memory.clear().await?;
                        println!("All memories cleared.");
                    }
                }
                Ok(())
            }
            .await;
            let shutdown_result = services.shutdown().await;
            match (operation_result, shutdown_result) {
                (Ok(()), Ok(())) => {}
                (Err(error), Ok(())) => return Err(error),
                (Ok(()), Err(error)) => return Err(error.into()),
                (Err(operation_error), Err(shutdown_error)) => {
                    anyhow::bail!(
                        "memory command failed: {operation_error}; runtime shutdown also failed: {shutdown_error}"
                    );
                }
            }
        }
        // Chat and Tui are intercepted by dedicated modules before dispatch.
        // Reaching them here means that interception was bypassed; fail with
        // a diagnostic rather than aborting the process (AGENTS.md §5
        // forbids `panic!`/`unreachable!` in production code).
        #[cfg(feature = "cloud-providers")]
        crate::cli::Commands::Chat { .. } => {
            anyhow::bail!("chat must be dispatched through chat::run")
        }
        #[cfg(feature = "tui")]
        crate::cli::Commands::Tui => {
            anyhow::bail!("tui must be dispatched through tui_launcher::run_tui")
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_action_kind_for_tool_maps_core_tools() {
        assert_eq!(action_kind_for_tool("shell"), ActionKind::Shell);
        assert_eq!(action_kind_for_tool("file"), ActionKind::File);
        assert_eq!(action_kind_for_tool("fetch"), ActionKind::Fetch);
        assert_eq!(action_kind_for_tool("grep"), ActionKind::Search);
    }

    #[cfg(all(
        any(feature = "linux-embedded", feature = "minimal"),
        not(any(feature = "pc-agent", feature = "win-dev", feature = "linux-runtime"))
    ))]
    #[test]
    fn linux_embedded_profile_cannot_register_process_tools() {
        assert_eq!(runtime_profile(), RuntimeProfile::EmbeddedAgent);
        let registry = claw_tools::default_registry(runtime_profile().tool_profile());
        let names = registry.names();
        assert!(!names.iter().any(|name| name == "shell" || name == "bash"));
    }

    #[cfg(any(feature = "pc-agent", feature = "win-dev", feature = "linux-runtime"))]
    #[test]
    fn desktop_capability_profile_takes_precedence() {
        assert_eq!(runtime_profile(), RuntimeProfile::PcAgent);
    }

    #[tokio::test]
    async fn runtime_services_keep_default_kernel_without_robot_config() {
        let services = RuntimeServices::start(&claw_config::Config::default(), runtime_profile())
            .await
            .unwrap();

        assert!(!services.has_robot());
        assert!(
            services
                .kernel
                .tool_catalog()
                .iter()
                .any(|tool| tool.name == "file")
        );
    }

    #[tokio::test]
    #[cfg(feature = "device-bridge")]
    async fn runtime_services_validate_configured_robot() {
        let config = claw_config::Config {
            robot: Some(claw_config::RobotConfig {
                transport: claw_config::RobotTransportConfig::Tcp {
                    addr: "127.0.0.1:9".parse().unwrap(),
                },
                owner: "claw".to_string(),
                max_linear_mm_s: 0,
                max_angular_mdeg_s: 180_000,
                max_motion_duration_ms: 10_000,
                lease_duration_ms: 5_000,
                telemetry_timeout_ms: 1_000,
                command_timeout_ms: 1_000,
                assurance_mode: claw_api::RobotAssuranceMode::Legacy,
                protocol_mode: claw_api::RobotProtocolMode::Auto,
                max_acceleration_mm_s2: None,
                max_deceleration_mm_s2: None,
                max_jerk_mm_s3: None,
                min_clearance_mm: None,
                safety_margin_mm: None,
                max_telemetry_age_ms: None,
                max_device_timestamp_age_ms: None,
            }),
            ..claw_config::Config::default()
        };

        assert!(
            RuntimeServices::start(&config, runtime_profile())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    #[cfg(feature = "device-bridge")]
    async fn runtime_services_expose_robot_tool_to_agents() {
        use tokio::io::AsyncReadExt;

        let root =
            std::env::temp_dir().join(format!("claw-command-robot-{}", uuid::Uuid::new_v4()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut received = Vec::new();
            stream.read_to_end(&mut received).await.unwrap();
            received
        });
        let mut config = claw_config::Config::default();
        config.workspace.logs_dir = root.join("logs");
        config.workspace.memory_dir = root.join("runtime");
        config.memory.path = root.join("long-term.sqlite3");
        config.robot = Some(claw_config::RobotConfig {
            transport: claw_config::RobotTransportConfig::Tcp { addr },
            owner: "claw".to_string(),
            max_linear_mm_s: 1_000,
            max_angular_mdeg_s: 180_000,
            max_motion_duration_ms: 10_000,
            lease_duration_ms: 5_000,
            telemetry_timeout_ms: 1_000,
            command_timeout_ms: 1_000,
            assurance_mode: claw_api::RobotAssuranceMode::Legacy,
            protocol_mode: claw_api::RobotProtocolMode::Auto,
            max_acceleration_mm_s2: None,
            max_deceleration_mm_s2: None,
            max_jerk_mm_s3: None,
            min_clearance_mm: None,
            safety_margin_mm: None,
            max_telemetry_age_ms: None,
            max_device_timestamp_age_ms: None,
        });
        let services = RuntimeServices::start(&config, runtime_profile())
            .await
            .unwrap();

        assert_eq!(services.agent_tools()[0].name(), "robot_control");

        services.shutdown().await.unwrap();
        let received = tokio::time::timeout(std::time::Duration::from_secs(1), server)
            .await
            .expect("robot transport server did not observe disconnect")
            .unwrap();
        assert!(!received.is_empty(), "shutdown must send a stop frame");
        std::fs::remove_dir_all(root).ok();
    }

    // =========================================================================
    // load_credentials_to_config 测试
    // =========================================================================

    #[test]
    fn test_load_credentials_to_config_no_panic() {
        // 使用默认配置调用，不应 panic（即使 CredentialStore 为空）
        let mut config = claw_config::Config::default();
        load_credentials_to_config(&mut config).unwrap();
        // 验证默认配置的 provider 仍然正确
        assert!(config.providers.anthropic.is_some());
    }

    #[test]
    fn test_load_credentials_to_config_preserves_existing_keys() {
        let mut config = claw_config::Config::default();
        // 设置一个已有的 api_key
        if let Some(ref mut p) = config.providers.anthropic {
            p.api_key = Some("existing-key".to_string());
        }
        load_credentials_to_config(&mut config).unwrap();
        // 已有的 key 不应被覆盖
        let key = config
            .providers
            .anthropic
            .as_ref()
            .and_then(|p| p.api_key.as_deref())
            .unwrap_or("");
        assert_eq!(
            key, "existing-key",
            "existing API key should not be overwritten"
        );
    }

    #[test]
    fn test_load_credentials_to_config_no_op_for_none_providers() {
        let mut config = claw_config::Config::default();
        // 将 openai 和 ollama 设为 None
        config.providers.openai = None;
        config.providers.ollama = None;
        load_credentials_to_config(&mut config).unwrap();
        // None 的 provider 仍然应为 None
        assert!(config.providers.openai.is_none());
        assert!(config.providers.ollama.is_none());
    }

    // =========================================================================
    // select_provider 测试
    // =========================================================================
}
