//! CLI subcommand handlers.
//!
//! Implements dispatch for Status, Config, Tool, and Memory subcommands.
//! Also contains shared helper functions used across the application.

use anyhow::Context;
use chrono::Utc;
use claw_runtime::{RuntimeProfile, RuntimeServices};
use std::path::{Path, PathBuf};

use crate::cli::{Commands, ConfigAction, DeployAction, MemoryAction, ToolAction};
use crate::facade_cli::{bootstrap, run_admitted_tool_test};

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

pub(crate) fn configured_restart_directory(
    config: &claw_config::Config,
) -> anyhow::Result<PathBuf> {
    let diagnostic = RuntimeServices::inspect_storage_read_only(config)?;
    if diagnostic.graph_path.contains('\u{fffd}') {
        anyhow::bail!("无法无损解析数据目录，请使用 --data-dir 指定确切路径");
    }
    let graph = Path::new(&diagnostic.graph_path);
    if graph.file_name() != Some(std::ffi::OsStr::new("graph-checkpoints.db")) {
        anyhow::bail!("运行时数据目录不可用，请使用 --data-dir 指定确切路径");
    }
    graph
        .parent()
        .map(Path::to_path_buf)
        .context("运行时数据目录没有父路径")
}

fn storage_diagnostic_json(config: &claw_config::Config) -> anyhow::Result<String> {
    let diagnostic =
        RuntimeServices::inspect_storage_read_only(config).context("无法只读检查存储状态")?;
    Ok(serde_json::to_string(&diagnostic)?)
}

fn restart_result(data_dir: Option<PathBuf>, permit: bool) -> anyhow::Result<String> {
    let data_dir = match data_dir {
        Some(path) => path,
        None => configured_restart_directory(&load_config()?)?,
    };
    let budget = claw_runtime::restart::RestartBudget::open(&data_dir).with_context(|| {
        format!(
            "无法打开重启记录；请确认使用 Linux 完整 profile（启用 os-resources），且数据目录已存在。首次部署请先停止旧宿主，再正常启动宿主完成登记（{}）",
            data_dir.display()
        )
    })?;
    let current = budget
        .state()
        .context("无法读取重启记录；请检查记录和权限，不要删除或重置")?;
    let state = if permit {
        if !current.initialized {
            anyhow::bail!(
                "首次部署尚未登记，无法申请自动替换；请先确认旧宿主已停止，再正常启动宿主完成登记"
            );
        }
        budget
            .request_restart()
            .context("无法申请重启许可；旧宿主必须已退出，且不得超过重启次数上限")?
    } else {
        current
    };
    Ok(serde_json::to_string(&serde_json::json!({
        "initialized": state.initialized,
        "last_process": state.last_process,
        "last_15_minutes": state.last_15_minutes,
        "last_hour": state.last_hour,
        "permit_pending": state.permit_pending,
    }))?)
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
        Commands::Debug {
            socket,
            principal,
            run_id,
        } => crate::host::debug_run(socket, principal, run_id).await?,
        Commands::StorageMigrate {
            source_config,
            destination,
        } => {
            let config = claw_config::Config::load(&source_config)?;
            let report = claw_runtime::prepare_storage_migration(&config, &destination).await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Commands::Skill { action } => crate::skill::run(action).await?,
        #[cfg(all(unix, feature = "headless"))]
        Commands::Serve { .. } => anyhow::bail!("serve requires the headless host"),
        Commands::RestartState { data_dir } => {
            println!("{}", restart_result(data_dir, false)?);
        }
        Commands::RestartPermit { data_dir } => {
            println!("{}", restart_result(data_dir, true)?);
        }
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
            let config = load_config()?;
            println!("Storage: {}", storage_diagnostic_json(&config)?);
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
            let catalog =
                RuntimeServices::tool_catalog_read_only(&load_config()?, runtime_profile())?;

            let operation_result: anyhow::Result<()> = async {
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
                            anyhow::bail!(
                                "Tool '{name}' not found\nAvailable tools: {}",
                                catalog
                                    .iter()
                                    .map(|t| t.name.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            );
                        }
                    }
                    ToolAction::Test { name, .. } => {
                        if !catalog.iter().any(|tool| tool.name == name) {
                            anyhow::bail!(
                                "Tool '{name}' not found\nAvailable tools: {}",
                                catalog
                                    .iter()
                                    .map(|t| t.name.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            );
                        }
                        let arguments = parsed_tool_args.unwrap_or_else(|| serde_json::json!({}));
                        println!("Testing tool '{name}' with args: {arguments}");
                        let facade_handle = bootstrap(&load_config()?, runtime_profile()).await?;
                        let operation_result =
                            run_admitted_tool_test(&facade_handle.facade, &name, arguments).await;
                        let shutdown_result = facade_handle.shutdown().await;
                        match (operation_result, shutdown_result) {
                            (Ok(()), Ok(())) => {}
                            (Err(error), Ok(())) => return Err(error),
                            (Ok(()), Err(error)) => return Err(error),
                            (Err(operation_error), Err(shutdown_error)) => {
                                anyhow::bail!(
                                    "tool command failed: {operation_error}; runtime shutdown also failed: {shutdown_error}"
                                );
                            }
                        }
                    }
                }
                Ok(())
            }
            .await;
            operation_result?;
        }
        Commands::Memory { action } => {
            let config = load_config()?;
            let action = match action {
                MemoryAction::Search { query, limit } => {
                    let results =
                        RuntimeServices::search_memories_read_only(&config, &query, limit).await?;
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
                    return Ok(());
                }
                MemoryAction::List => {
                    let (count, results) =
                        RuntimeServices::list_memories_read_only(&config, 100).await?;
                    println!("Total memories: {count}\n");
                    for (i, entry) in results.iter().enumerate() {
                        println!("{}. {}", i + 1, entry.content);
                        println!("   ID: {}", entry.id);
                        println!("   Tags: {}", entry.metadata.tags.join(", "));
                    }
                    return Ok(());
                }
                MemoryAction::Store {
                    content,
                    tags,
                    allow_maintenance_write,
                } => {
                    if !allow_maintenance_write {
                        anyhow::bail!(
                            "`memory store` is a maintenance bypass without RuntimeFacade admission; \
                             rerun with --allow-maintenance-write after confirming the write"
                        );
                    }
                    MemoryAction::Store {
                        content,
                        tags,
                        allow_maintenance_write,
                    }
                }
                MemoryAction::Clear => MemoryAction::Clear,
            };
            let facade_handle = bootstrap(&config, runtime_profile()).await?;

            let operation_result: anyhow::Result<()> = async {
                match action {
                    MemoryAction::Store { content, tags, .. } => {
                        let metadata = claw_api::MemoryMetadata {
                            source: "cli".to_string(),
                            timestamp: Utc::now(),
                            tags,
                            importance: 0.5,
                        };
                        let id = facade_handle
                            .services
                            .memory()
                            .store(content, metadata)
                            .await?;
                        println!("Stored memory with ID: {id}");
                    }
                    MemoryAction::Search { .. } | MemoryAction::List => {
                        anyhow::bail!("read-only memory action reached the writer path");
                    }
                    MemoryAction::Clear => {
                        facade_handle.facade.clear_memory().await?;
                        println!("All memories cleared.");
                    }
                }
                Ok(())
            }
            .await;
            let shutdown_result = facade_handle.shutdown().await;
            match (operation_result, shutdown_result) {
                (Ok(()), Ok(())) => {}
                (Err(error), Ok(())) => return Err(error),
                (Ok(()), Err(error)) => return Err(error),
                (Err(operation_error), Err(shutdown_error)) => {
                    anyhow::bail!(
                        "memory command failed: {operation_error}; runtime shutdown also failed: {shutdown_error}"
                    );
                }
            }
        }
        Commands::Deploy { action } => match action {
            DeployAction::Verify { bundle_dir } => {
                // 板上/宿主共用下沉库的静态校验；交叉 gcc 只作错误文案归因
                //（包内 NEEDED 自足校验不依赖外部工具）。
                let outcome =
                    claw_deploy_core::bundle::verify_bundle(&bundle_dir, "aarch64-linux-gnu-gcc")
                        .map_err(|error| anyhow::anyhow!("{error}"))?;
                let sonames: String = outcome
                    .sonames
                    .iter()
                    .map(|soname| format!(" {soname}"))
                    .collect();
                let host_provided: String = outcome
                    .host_provided
                    .iter()
                    .map(|soname| format!(" {soname}"))
                    .collect();
                println!(
                    "deploy-verify: PASS {}（MANIFEST 自校验 OK；file-count={}；shared-libs ({}):{}；host-provided (glibc family):{}；包内 claw ELF 身份、NEEDED 自足（glibc 家族按宿主 ABI）、fail-closed 复查过）",
                    bundle_dir.display(),
                    outcome.packed_count,
                    outcome.lib_subdir,
                    sonames,
                    host_provided
                );
            }
        },
        Commands::Probe {
            json,
            only,
            data_root,
        } => {
            run_file_probes(json, only, data_root)?;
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

/// `claw probe`：文件类健康探测（storage_ledger / wal_db_sizes），走
/// claw-probe-core 下沉库；输出与退出语义对齐 health-probe.sh（0/1/2，
/// 整体取最坏级别；用法错误=64，与 xtask probe 同口径）。
/// 网络/进程类探测点不在此实现，仍归 health-probe.sh。
fn run_file_probes(
    json: bool,
    only: Option<String>,
    data_root: Option<PathBuf>,
) -> anyhow::Result<()> {
    const PROBE_LIST: [&str; 2] = ["storage_ledger", "wal_db_sizes"];
    if let Some(name) = &only
        && !PROBE_LIST.contains(&name.as_str())
    {
        eprintln!(
            "未知探测点: {name}\n可选: {}\n（其余探测点仍归 scripts/deploy/health-probe.sh）",
            PROBE_LIST.join(" ")
        );
        std::process::exit(64);
    }
    let mut defaults = match claw_probe_core::ProbeDefaults::from_env() {
        Ok(defaults) => defaults,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(64);
        }
    };
    let explicit_root =
        data_root.is_some() || std::env::var("CLAW_DATA_ROOT").is_ok_and(|value| !value.is_empty());
    if let Some(root) = data_root {
        defaults.data_root = root;
    }
    if !explicit_root {
        let config = load_config()?;
        defaults.data_root = config.workspace.memory_dir;
        if defaults.memory_db.is_none() {
            defaults.memory_db = Some(config.memory.path);
        }
    }
    let ledger_path = defaults.derived_ledger_path();
    let memory_db = defaults.derived_memory_db();
    let graph_db = defaults.derived_graph_db();
    let names: Vec<String> = match &only {
        Some(name) => vec![name.clone()],
        None => PROBE_LIST.iter().map(|name| (*name).to_string()).collect(),
    };
    if !json && only.is_none() {
        println!("== 文件类健康探测（claw 板端子命令；缺省口径见 health-probe.sh 文件头）==");
    }
    let mut worst = 0;
    for name in &names {
        // 名单已在入口校验：非 storage_ledger 即 wal_db_sizes。
        let result = if name == "storage_ledger" {
            claw_probe_core::ledger::probe_storage_ledger(
                &ledger_path,
                defaults.ledger_max_reserved_bytes,
            )
        } else {
            claw_probe_core::threshold::probe_wal_db_sizes(&memory_db, &graph_db, &defaults.limits)
        };
        worst = claw_probe_core::report::worst_exit(worst, result.status.exit_code());
        if json {
            println!("{}", result.ndjson_line());
        } else {
            println!("{}", result.human_line());
        }
    }
    if !json && only.is_none() {
        println!("== 汇总 ==");
    }
    std::process::exit(worst);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn isolated_runtime_config(root: &Path) -> claw_config::Config {
        let mut config = claw_config::Config::default();
        config.workspace.root = root.to_path_buf();
        config.workspace.managed_roots = vec![root.to_path_buf()];
        config.workspace.memory_dir = root.join("runtime");
        config.workspace.logs_dir = root.join("logs");
        config.workspace.temp_dir = root.join("temp");
        config.memory.path = root.join("long-term.sqlite3");
        config
    }

    #[cfg(not(all(target_os = "linux", feature = "os-resources")))]
    #[test]
    fn restart_without_linux_os_resources_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let error = restart_result(Some(dir.path().to_path_buf()), false).unwrap_err();
        assert!(matches!(
            error.downcast_ref::<claw_runtime::restart::RestartError>(),
            Some(claw_runtime::restart::RestartError::Unsupported)
        ));
        assert!(error.to_string().contains("os-resources"));
        assert!(!dir.path().join("control").exists());
    }

    #[cfg(all(target_os = "linux", feature = "os-resources"))]
    #[test]
    fn restart_commands_show_state_and_reject_unregistered_or_running_host() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let state: serde_json::Value =
            serde_json::from_str(&restart_result(Some(root.clone()), false).unwrap()).unwrap();
        assert_eq!(state["initialized"], false);
        assert_eq!(state["last_process"], serde_json::Value::Null);
        assert_eq!(state["last_15_minutes"], 0);
        assert_eq!(state["last_hour"], 0);
        assert_eq!(state["permit_pending"], false);
        let error = restart_result(Some(root.clone()), true).unwrap_err();
        assert!(error.to_string().contains("首次部署尚未登记"));
        assert!(!root.join("control/restart-initialized").exists());
        let budget = claw_runtime::restart::RestartBudget::open(&root).unwrap();
        let _lease = budget.register_current_process().unwrap();
        let record_path = root.join("control/restart-budget.json");
        let mut record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&record_path).unwrap()).unwrap();
        record["permit_pending"] = serde_json::json!(true);
        std::fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
        let before = std::fs::read(&record_path).unwrap();
        let state: serde_json::Value =
            serde_json::from_str(&restart_result(Some(root.clone()), false).unwrap()).unwrap();
        assert_eq!(state["initialized"], true);
        assert_eq!(state["last_process"]["pid"], std::process::id());
        assert_eq!(state["permit_pending"], true);
        assert_eq!(std::fs::read(&record_path).unwrap(), before);
        assert!(restart_result(Some(root), true).is_err());
        assert_eq!(std::fs::read(record_path).unwrap(), before);

        let damaged = tempfile::tempdir().unwrap();
        std::fs::create_dir(damaged.path().join("control")).unwrap();
        let marker = damaged.path().join("control/restart-initialized");
        std::fs::write(&marker, b"preserve").unwrap();
        assert!(restart_result(Some(damaged.path().to_path_buf()), true).is_err());
        assert_eq!(std::fs::read(marker).unwrap(), b"preserve");
        assert!(!damaged.path().join("control/restart-budget.json").exists());
    }

    #[test]
    fn status_storage_diagnostic_is_read_only_json() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = claw_config::Config::default();
        config.workspace.memory_dir = dir.path().join("state");
        config.memory.path = dir.path().join("memory.db");
        let json: serde_json::Value =
            serde_json::from_str(&storage_diagnostic_json(&config).unwrap()).unwrap();
        assert!(
            json["graph_path"]
                .as_str()
                .unwrap()
                .ends_with("graph-checkpoints.db")
        );
        assert!(json["graph_bytes"].is_null());
        assert!(json["memory_bytes"].is_null());
        assert!(!config.workspace.memory_dir.exists());
        assert!(!config.memory.path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn restart_default_directory_matches_runtime_normalization() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        let external = dir.path().join("external");
        std::fs::create_dir_all(workspace.join("state")).unwrap();
        std::fs::create_dir(&external).unwrap();
        std::os::unix::fs::symlink(&external, workspace.join("link")).unwrap();
        let mut config = claw_config::Config::default();
        config.workspace.memory_dir = workspace.join("link/../state");
        config.memory.path = dir.path().join("memory.db");
        assert_eq!(
            configured_restart_directory(&config).unwrap(),
            workspace.join("state").canonicalize().unwrap()
        );
        use std::os::unix::ffi::OsStringExt;
        let non_utf8 = dir.path().join(std::ffi::OsString::from_vec(vec![0xff]));
        std::fs::create_dir(&non_utf8).unwrap();
        config.workspace.memory_dir = non_utf8;
        assert!(
            configured_restart_directory(&config)
                .unwrap_err()
                .to_string()
                .contains("--data-dir")
        );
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
        let root = tempfile::tempdir().unwrap();
        let config = isolated_runtime_config(root.path());
        let services = RuntimeServices::start(&config, runtime_profile())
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
        services.shutdown().await.unwrap();
        drop(services);
    }

    #[tokio::test]
    #[cfg(feature = "device-bridge")]
    async fn runtime_services_validate_configured_robot() {
        let root = tempfile::tempdir().unwrap();
        let mut config = isolated_runtime_config(root.path());
        config.robot = Some(claw_config::RobotConfig {
            transport: claw_config::RobotTransportConfig::Tcp {
                addr: "127.0.0.1:9".parse().unwrap(),
            },
            owner: "claw".to_string(),
            robot_id: None,
            max_linear_mm_s: 0,
            max_angular_mdeg_s: 180_000,
            max_motion_duration_ms: 10_000,
            lease_duration_ms: 5_000,
            telemetry_timeout_ms: 1_000,
            command_timeout_ms: 1_000,
            assurance_mode: claw_api::RobotAssuranceMode::Guarded,
            protocol_mode: claw_api::RobotProtocolMode::Auto,
            max_acceleration_mm_s2: None,
            max_deceleration_mm_s2: None,
            max_jerk_mm_s3: None,
            min_clearance_mm: None,
            safety_margin_mm: None,
            max_telemetry_age_ms: None,
            max_device_timestamp_age_ms: None,
        });

        assert!(
            RuntimeServices::start(&config, runtime_profile())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    #[cfg(feature = "device-bridge")]
    async fn runtime_services_expose_robot_tool_to_agents() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let root = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // V2 fake TCP: answers the capability handshake, then ACKs every
        // protective stop envelope with SafeState so the Guarded shutdown path
        // is exercised end to end. Test-only fixture; no production API change.
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut received: Vec<Vec<u8>> = Vec::new();
            loop {
                let mut length = [0_u8; 4];
                if stream.read_exact(&mut length).await.is_err() {
                    break;
                }
                let frame_len = u32::from_be_bytes(length) as usize;
                let mut payload = vec![0_u8; frame_len];
                if stream.read_exact(&mut payload).await.is_err() {
                    break;
                }
                let value: serde_json::Value =
                    serde_json::from_slice(&payload).unwrap_or(serde_json::Value::Null);
                let message_type = value.get("type").and_then(|v| v.as_str());
                if message_type == Some("capabilities_request") {
                    let caps = serde_json::json!({
                        "capabilities": {
                            "protocol_version": 2,
                            "device_id": "robot-1",
                            "firmware_version": "test-fw",
                            "session_id": "session-1",
                            "supports_ack": true,
                            "supports_deduplication": true,
                            "supports_sequence_rejection": true,
                            "supports_deadline": true,
                            "supports_protective_stop_ack": true,
                            "telemetry": {
                                "actual_velocity": true,
                                "device_timestamp": true,
                                "clearance": true
                            }
                        }
                    });
                    let bytes = serde_json::to_vec(&caps).unwrap();
                    stream
                        .write_all(&(bytes.len() as u32).to_be_bytes())
                        .await
                        .unwrap();
                    stream.write_all(&bytes).await.unwrap();
                } else {
                    let command_id = value
                        .get("command_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let session = value
                        .get("device_session_id")
                        .or_else(|| value.get("session_id"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("session-1")
                        .to_string();
                    let sequence = value.get("sequence").and_then(|v| v.as_u64()).unwrap_or(0);
                    let ack = serde_json::json!({
                        "protocol_version": 2,
                        "command_id": command_id,
                        "device_session_id": session,
                        "sequence": sequence,
                        "stage": "safe_state",
                        "error_code": null
                    });
                    let bytes = serde_json::to_vec(&ack).unwrap();
                    stream
                        .write_all(&(bytes.len() as u32).to_be_bytes())
                        .await
                        .unwrap();
                    stream.write_all(&bytes).await.unwrap();
                    received.push(payload);
                }
            }
            received
        });
        let mut config = isolated_runtime_config(root.path());
        config.robot = Some(claw_config::RobotConfig {
            transport: claw_config::RobotTransportConfig::Tcp { addr },
            owner: "claw".to_string(),
            robot_id: None,
            max_linear_mm_s: 1_000,
            max_angular_mdeg_s: 180_000,
            max_motion_duration_ms: 10_000,
            lease_duration_ms: 5_000,
            telemetry_timeout_ms: 1_000,
            command_timeout_ms: 1_000,
            assurance_mode: claw_api::RobotAssuranceMode::Guarded,
            protocol_mode: claw_api::RobotProtocolMode::Auto,
            max_acceleration_mm_s2: Some(500),
            max_deceleration_mm_s2: Some(700),
            max_jerk_mm_s3: Some(1_200),
            min_clearance_mm: Some(600),
            safety_margin_mm: Some(100),
            max_telemetry_age_ms: Some(200),
            max_device_timestamp_age_ms: Some(200),
        });
        let services = RuntimeServices::start(&config, runtime_profile())
            .await
            .unwrap();

        assert_eq!(services.agent_tools()[0].name(), "robot_control");
        drop(services);
        drop(server);
    }

    // =========================================================================
    // load_credentials_to_config 测试
    // =========================================================================

    #[test]
    fn test_load_credentials_to_config_preserves_existing_keys() {
        let mut config = claw_config::Config::default();
        config.providers.openai = None;
        config.providers.ollama = None;
        // 设置一个已有的 api_key
        if let Some(ref mut p) = config.providers.anthropic {
            p.api_key = Some("existing-key".to_string());
        }
        load_credentials_to_config(&mut config).unwrap();
        // env/keyring 皆缺省时保留配置既有 key（高优先级命中才覆盖）。
        let key = config
            .providers
            .anthropic
            .as_ref()
            .and_then(|p| p.api_key.as_deref())
            .unwrap_or("");
        assert_eq!(
            key, "existing-key",
            "config API key must be retained when env/keyring are absent"
        );
    }

    #[test]
    fn test_load_credentials_to_config_no_op_for_none_providers() {
        let mut config = claw_config::Config::default();
        // 不启用任何需要读取系统凭据的 provider
        config.providers.anthropic = None;
        config.providers.openai = None;
        config.providers.ollama = None;
        load_credentials_to_config(&mut config).unwrap();
        // None 的 provider 仍然应为 None
        assert!(config.providers.anthropic.is_none());
        assert!(config.providers.openai.is_none());
        assert!(config.providers.ollama.is_none());
    }

    // =========================================================================
    // select_provider 测试
    // =========================================================================
}
