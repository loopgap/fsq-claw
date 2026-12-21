//! Shared runtime assembly for all presentation layers.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(all(feature = "robot", unix))]
use std::sync::Mutex as StdMutex;
use std::sync::RwLock;
#[cfg(feature = "robot")]
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(all(feature = "robot", unix))]
use claw_api::extension::MicroduckExtension;
#[cfg(feature = "robot")]
use claw_api::{Action, ActionKind};
use claw_api::{Memory, SkillTemplate, Tool};
use claw_config::Config;
#[cfg(feature = "robot")]
use claw_device_bridge::RobotError;
use claw_memory::SqliteMemory;
use claw_tools::{
    AuditLogger, PolicyGate, SkillDiagnostic, ToolRegistrationError,
    default_registry_for_workspace, load_skill_templates_from_dir,
};
use thiserror::Error;
use tokio::sync::Mutex;

use crate::backup::BackupStatus;
use crate::controller::RuntimeBindings;
use crate::file_lock::{FileLock, LockKind, MaintenanceGate};
use crate::logging::{RuntimeLogEntry, RuntimeLogManager, RuntimeLogStatus};
use crate::session::SessionManager;
use crate::storage_budget::StorageBudget;
pub use crate::storage_budget::{StorageRecordCounts, StorageStatus};
use crate::{
    Agent, CheckpointManager, ExecutionKernel, GraphRunner, RuntimeProfile, SqliteCheckpointStore,
    StateBackupManager,
};
#[cfg(feature = "robot")]
use crate::{GraphCommand, GraphOutcome, RobotBrain, RobotRuntime};

#[cfg(feature = "robot")]
const ROBOT_TOOL_NAME: &str = "robot_control";

/// Errors that prevent a secure runtime from starting or stopping.
#[derive(Debug, Error)]
pub enum RuntimeServiceError {
    #[error("configuration load failed: {0}")]
    Config(claw_api::ClawError),
    #[error("current directory lookup failed: {0}")]
    CurrentDirectory(#[from] std::io::Error),
    #[error("audit logger initialization failed: {0}")]
    Audit(#[from] claw_api::ClawError),
    #[cfg(feature = "robot")]
    #[error("robot runtime failed: {0}")]
    Robot(#[from] RobotError),
    #[error("tool registration failed: {0}")]
    Registration(#[from] ToolRegistrationError),
    #[error("graph checkpoint initialization failed: {0}")]
    Checkpoint(claw_api::ClawError),
    #[error("long-term memory initialization failed: {0}")]
    Memory(claw_api::ClawError),
    #[error("session persistence initialization failed: {0}")]
    Session(claw_api::ClawError),
    #[error("runtime state recovery failed: {0}")]
    State(String),
    #[error("storage recovery requires attention: {0}")]
    RecoveryRequired(String),
    #[error("required extension failed: {0}")]
    Extension(String),
}

/// Recovery health for the two durable state stores owned by the runtime.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct RuntimeRecoveryStatus {
    pub checkpoint: BackupStatus,
    pub memory: BackupStatus,
    /// Execution remains restricted until the recorded restore is reconciled.
    #[serde(default)]
    pub reconciliation_required: bool,
}

/// Observable results from one bounded maintenance attempt.
#[derive(Debug, Clone, serde::Serialize)]
pub struct MaintenanceReport {
    pub removed_requests: usize,
    pub probes_attempted: u64,
    pub busy: bool,
    pub deferred: bool,
    pub media: crate::media::MediaGcReport,
}

/// File-only diagnostics available even when the runtime cannot open its stores.
#[derive(Debug, Clone, serde::Serialize)]
pub struct StorageStartupDiagnostic {
    pub memory_path: String,
    pub graph_path: String,
    pub memory_bytes: Option<u64>,
    pub graph_bytes: Option<u64>,
    pub memory_wal_bytes: Option<u64>,
    pub graph_wal_bytes: Option<u64>,
    pub reconciliation_required: bool,
    pub memory_backup_manifests: Option<usize>,
    pub graph_backup_manifests: Option<usize>,
    pub errors: Vec<String>,
}

#[cfg(feature = "robot")]
#[derive(Debug, Clone)]
struct SafetyStopIdentity {
    snapshot_fingerprint: String,
    run_id: String,
    action_id: String,
}

/// Resources shared by CLI, TUI, GUI, and agent execution.
pub struct RuntimeServices {
    pub kernel: Arc<ExecutionKernel>,
    pub graph_runner: Arc<GraphRunner>,
    pub(crate) skill_run_wiring: Arc<crate::skill_run::Wiring>,
    checkpoint_manager: Arc<CheckpointManager>,
    checkpoint_store: Arc<SqliteCheckpointStore>,
    backup_manager: Arc<StateBackupManager>,
    memory: Arc<dyn Memory>,
    sqlite_memory: Arc<SqliteMemory>,
    memory_lifecycle_guard: Mutex<Option<Arc<File>>>,
    session_manager: Arc<SessionManager>,
    memory_backup_manager: Arc<StateBackupManager>,
    logs: Arc<RuntimeLogManager>,
    data_root: PathBuf,
    storage: Arc<StorageBudget>,
    media: Arc<crate::media::MediaStore>,
    maintenance: MaintenanceGate,
    retention_settings: RwLock<(u32, usize)>,
    reconciliation_required: bool,
    config: Config,
    workspace_root: Arc<std::sync::RwLock<PathBuf>>,
    profile: RuntimeProfile,
    #[cfg(all(feature = "robot", unix))]
    microduck_socket: Option<PathBuf>,
    #[cfg(all(feature = "robot", unix))]
    microduck_manifest: Option<claw_api::microduck::MicroduckManifest>,
    #[cfg(all(feature = "robot", unix))]
    microduck_motion: Option<Arc<dyn claw_api::extension::MotionReservation>>,
    #[cfg(feature = "robot")]
    robot: Option<RobotRuntime>,
    skills: Vec<SkillTemplate>,
    extension_diagnostics: Vec<SkillDiagnostic>,
    /// Volatile per-thread request version clock. The facade bumps it on
    /// every fresh request claim; skill model calls read it to detect that a
    /// newer request claimed the thread before their result is consumed.
    task_version_clock: Arc<crate::TaskVersionClock>,
    shutdown_result: Mutex<Option<Result<(), String>>>,
    shutdown_gate: Mutex<()>,
    #[cfg(feature = "robot")]
    robot_safe_stop_proven: AtomicBool,
    #[cfg(feature = "robot")]
    safety_stop_identity: Arc<Mutex<Option<SafetyStopIdentity>>>,
    #[cfg(feature = "robot")]
    safety_stop_namespace: String,
}

impl RuntimeServices {
    /// Describe configured static tools without starting runtime services or opening stores.
    ///
    /// Configured device tools need a live runtime and are explicitly unavailable here.
    /// Builtins and validated skills use the same assembly as normal startup.
    pub fn tool_catalog_read_only(
        config: &Config,
        profile: RuntimeProfile,
    ) -> Result<Vec<claw_tools::ToolDescriptor>, RuntimeServiceError> {
        if config.robot.is_some() {
            return Err(RuntimeServiceError::State(
                "configured robot tool catalog is unavailable without a live runtime".to_string(),
            ));
        }
        let (mut registry, _) = assemble_workspace_registry(config, profile)?;
        let registered_tools = registry.names();
        register_runtime_skills(
            config,
            &mut registry,
            registered_tools,
            profile.tool_profile().capabilities(),
            Arc::new(crate::skill_run::Wiring::default()),
        )?;
        Ok(registry.descriptors())
    }

    /// Inspect existing storage files without opening a database or creating files.
    pub fn inspect_storage_read_only(
        config: &Config,
    ) -> Result<StorageStartupDiagnostic, RuntimeServiceError> {
        let root = resolve_runtime_path(&config.workspace.memory_dir)?;
        let root = if root.exists() {
            std::fs::canonicalize(root)?
        } else {
            root
        };
        let memory_path = resolve_runtime_path(&config.memory.path)?;
        let memory_path = if memory_path.exists() {
            std::fs::canonicalize(memory_path)?
        } else {
            memory_path
        };
        let graph_path = root.join("graph-checkpoints.db");
        let memory = StateBackupManager::new(memory_path.clone(), root.join("memory-backups"), 3);
        let graph = StateBackupManager::new(graph_path.clone(), root.join("backups"), 3);
        let mut errors = Vec::new();
        let mut reconciliation_required = false;
        for manager in [&memory, &graph] {
            if let Err(error) = manager.check_recovery_reviews() {
                reconciliation_required = true;
                errors.push(error.to_string());
            }
        }
        let mut size = |path: &Path| -> Option<u64> {
            match std::fs::metadata(path) {
                Ok(metadata) if metadata.is_file() => Some(metadata.len()),
                Ok(_) => {
                    errors.push(format!("{} is not a regular file", path.display()));
                    None
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    errors.push(format!("inspect {}: {error}", path.display()));
                    None
                }
            }
        };
        let memory_bytes = size(&memory_path);
        let graph_bytes = size(&graph_path);
        let memory_wal_bytes = size(&sqlite_sidecar_path(&memory_path, "-wal"));
        let graph_wal_bytes = size(&sqlite_sidecar_path(&graph_path, "-wal"));
        let memory_backup_manifests = match memory.status() {
            Ok(status) => Some(status.available_manifests),
            Err(error) => {
                errors.push(error.to_string());
                None
            }
        };
        let graph_backup_manifests = match graph.status() {
            Ok(status) => Some(status.available_manifests),
            Err(error) => {
                errors.push(error.to_string());
                None
            }
        };
        Ok(StorageStartupDiagnostic {
            memory_path: memory_path.display().to_string(),
            graph_path: graph_path.display().to_string(),
            memory_bytes,
            graph_bytes,
            memory_wal_bytes,
            graph_wal_bytes,
            reconciliation_required,
            memory_backup_manifests,
            graph_backup_manifests,
            errors,
        })
    }

    /// List existing offline memories without starting or mutating the runtime.
    ///
    /// Missing stores, active hosts, sidecars and unreconciled recovery are errors.
    pub async fn list_memories_read_only(
        config: &Config,
        limit: usize,
    ) -> Result<(usize, Vec<claw_api::MemoryEntry>), RuntimeServiceError> {
        let mut reader = offline_memory_reader(config).await?;
        let result = async {
            let count = reader.count().await?;
            let entries = reader.list(limit).await?;
            Ok((count, entries))
        }
        .await;
        finish_offline_query(reader, result).await
    }

    /// Search existing offline memories using the shared literal FTS query.
    pub async fn search_memories_read_only(
        config: &Config,
        query: &str,
        limit: usize,
    ) -> Result<Vec<claw_api::SearchResult>, RuntimeServiceError> {
        let mut reader = offline_memory_reader(config).await?;
        let result = reader.search(query, limit).await;
        finish_offline_query(reader, result).await
    }

    /// Load the standard global/project configuration and assemble the runtime.
    pub async fn load(profile: RuntimeProfile) -> Result<Self, RuntimeServiceError> {
        let current_dir = std::env::current_dir()?;
        let paths = Config::standard_paths(&current_dir);
        let config = Config::try_load_with_fallback(&paths.local, &paths.global)
            .map_err(RuntimeServiceError::Config)?;
        Self::start(&config, profile).await
    }

    /// Assemble policy, tools, optional hardware, and the audit logger once.
    pub async fn start(
        config: &Config,
        profile: RuntimeProfile,
    ) -> Result<Self, RuntimeServiceError> {
        Self::start_inner(config, profile, None, None, Vec::new()).await
    }

    /// Register host-selected tools through the same policy, registry and audit.
    /// This does not grant capabilities or allow replacing built-in tools.
    pub async fn start_with_tools(
        config: &Config,
        profile: RuntimeProfile,
        tools: Vec<Arc<dyn claw_api::Tool>>,
    ) -> Result<Self, RuntimeServiceError> {
        Self::start_inner(config, profile, None, None, tools).await
    }

    /// Assemble a runtime with read-only health access to a host-selected Microduck socket.
    ///
    /// # Errors
    /// Returns an error when the socket cannot be canonicalized, its path is not
    /// absolute, a general robot is also configured, or runtime assembly fails.
    #[cfg(all(feature = "robot", unix))]
    pub async fn start_with_microduck(
        config: &Config,
        profile: RuntimeProfile,
        socket: PathBuf,
    ) -> Result<Self, RuntimeServiceError> {
        let socket = Self::prepare_microduck_socket(config, &socket)?;
        Self::start_inner(config, profile, Some(socket), None, Vec::new()).await
    }

    /// Assemble a runtime that additionally exposes bounded Microduck motion
    /// over the official agent channel.
    ///
    /// `socket` is the operator socket that serves `robot.health`;
    /// `agent_socket` is the dedicated agent listener that serves
    /// `agent.*`. The official daemon starts the agent channel on its own
    /// listener and refuses identical paths (robotd/src/main.rs:1183-1186 at
    /// reference commit d13be2c1a2f4b1e0b0e499b08b92f870518b1384), so this
    /// assembly keeps the two identities separate and rejects equality.
    ///
    /// The motion tool requires the `device-write` capability on top of the
    /// read-only health capability. Motion intents stay bounded by the
    /// daemon's agent arbitration: one exclusive lease per connection, a
    /// deadline at most `MOTION_DEADLINE_HORIZON_MS` ahead of the observation,
    /// and daemon-side stopping.
    ///
    /// # Errors
    /// Same validation as [`RuntimeServices::start_with_microduck`] for both
    /// sockets, plus the distinct-path requirement.
    #[cfg(all(feature = "robot", unix))]
    pub async fn start_with_microduck_motion(
        config: &Config,
        profile: RuntimeProfile,
        socket: PathBuf,
        agent_socket: PathBuf,
    ) -> Result<Self, RuntimeServiceError> {
        Self::start_with_microduck_motion_and_tools(
            config,
            profile,
            socket,
            agent_socket,
            Vec::new(),
        )
        .await
    }

    /// Assemble Microduck with additional host-selected tools through the same registry.
    /// Additional tools retain extension provenance and cannot claim the builtin safety lane.
    ///
    /// # Errors
    /// Returns the same validation and registration errors as `start_with_microduck_motion`.
    #[cfg(all(feature = "robot", unix))]
    pub async fn start_with_microduck_motion_and_tools(
        config: &Config,
        profile: RuntimeProfile,
        socket: PathBuf,
        agent_socket: PathBuf,
        tools: Vec<Arc<dyn claw_api::Tool>>,
    ) -> Result<Self, RuntimeServiceError> {
        let socket = Self::prepare_microduck_socket(config, &socket)?;
        let agent_socket = Self::prepare_microduck_socket(config, &agent_socket)?;
        if agent_socket == socket {
            return Err(RuntimeServiceError::State(
                "Microduck agent socket must be distinct from the robot.health socket".to_string(),
            ));
        }
        Self::start_inner(config, profile, Some(socket), Some(agent_socket), tools).await
    }

    /// Validate and resolve a host-selected Microduck socket before assembly.
    #[cfg(all(feature = "robot", unix))]
    fn prepare_microduck_socket(
        config: &Config,
        socket: &Path,
    ) -> Result<PathBuf, RuntimeServiceError> {
        if !socket.is_absolute() {
            return Err(RuntimeServiceError::State(
                "Microduck socket path must be absolute".to_string(),
            ));
        }
        if config.robot.is_some() {
            return Err(RuntimeServiceError::State(
                "Microduck integration cannot be combined with general robot configuration"
                    .to_string(),
            ));
        }
        socket.canonicalize().map_err(|error| {
            RuntimeServiceError::State(format!("cannot resolve Microduck socket: {error}"))
        })
    }

    async fn start_inner(
        config: &Config,
        profile: RuntimeProfile,
        microduck_socket: Option<PathBuf>,
        microduck_agent_socket: Option<PathBuf>,
        host_tools: Vec<Arc<dyn claw_api::Tool>>,
    ) -> Result<Self, RuntimeServiceError> {
        if config
            .workspace
            .memory_dir
            .join(".claw-migration-pending")
            .try_exists()?
        {
            return Err(RuntimeServiceError::RecoveryRequired(
                "offline migration candidate is incomplete; inspect its preimage and manifest"
                    .into(),
            ));
        }
        config
            .runtime
            .resources
            .validate()
            .map_err(claw_api::ClawError::Config)
            .map_err(RuntimeServiceError::Config)?;
        #[cfg(not(all(feature = "robot", unix)))]
        let _ = (&microduck_socket, &microduck_agent_socket);
        #[cfg(not(feature = "robot"))]
        if config.robot.is_some() {
            return Err(RuntimeServiceError::State(
                "robot configuration requires the claw-runtime 'robot' feature".to_string(),
            ));
        }
        if !config.memory.backend.eq_ignore_ascii_case("sqlite") {
            return Err(RuntimeServiceError::State(format!(
                "unsupported long-term memory backend '{}'; only sqlite is durable",
                config.memory.backend
            )));
        }
        if config.memory.path.as_os_str().is_empty() {
            return Err(RuntimeServiceError::State(
                "long-term memory database path cannot be empty".to_string(),
            ));
        }
        #[cfg(feature = "robot")]
        if let Some(robot) = config.robot.as_ref() {
            RobotBrain::validate_config(robot)?;
        }

        let capabilities = profile.tool_profile().capabilities().to_vec();
        #[cfg(feature = "robot")]
        let capabilities = {
            let mut capabilities = capabilities;
            if config.robot.is_some() {
                capabilities.push("device-read");
                capabilities.push("device-write");
            }
            #[cfg(unix)]
            if microduck_socket.is_some() {
                capabilities.push("device-read");
            }
            // Motion is opt-in per host assembly and rides on the dedicated
            // agent socket: the write capability is granted only when the
            // host assembled the motion tool, so a health-only runtime
            // cannot dispatch motion.
            #[cfg(unix)]
            if microduck_agent_socket.is_some() {
                capabilities.push(claw_api::microduck::MOTION_CAPABILITY);
            }
            capabilities
        };
        let policy = PolicyGate::from_config(config).with_capabilities(capabilities.clone());

        let (registry, workspace_root_handle) = assemble_workspace_registry(config, profile)?;
        let mut registry = registry;
        for tool in host_tools {
            registry.register_arc_with_source(tool, "host")?;
        }
        // Prebuild the deferred wiring. The extension host exposes it as the
        // motion scope resolver, and the skill run tool shares the same Wiring.
        let skill_run_wiring = Arc::new(crate::skill_run::Wiring::default());
        #[cfg(all(feature = "robot", unix))]
        let (microduck_manifest, motion_slot) = match (&microduck_socket, &microduck_agent_socket) {
            (None, None) => (None, None),
            _ => {
                let sockets = claw_api::extension::MicroduckSockets {
                    health: microduck_socket.clone(),
                    agent: microduck_agent_socket.clone(),
                };
                let adapter = MicroduckHostAdapter {
                    sockets: &sockets,
                    resolver: Arc::clone(&skill_run_wiring)
                        as Arc<dyn claw_api::extension::MotionScopeResolver>,
                    registered: StdMutex::new(Vec::new()),
                };
                let install = claw_microduck::extension()
                    .install(&adapter, &sockets)
                    .map_err(|error| RuntimeServiceError::Extension(error.to_string()))?;
                for (tool, provenance) in adapter
                    .registered
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .drain(..)
                {
                    registry.register_arc_with_source(tool, &provenance)?;
                }
                (Some(install.manifest.clone()), install.motion)
            }
        };
        #[cfg(feature = "robot")]
        let registered_tools = {
            let mut registered_tools = registry.names();
            if config.robot.is_some() {
                if let Some(existing) = registry
                    .descriptors()
                    .into_iter()
                    .find(|descriptor| descriptor.name == ROBOT_TOOL_NAME)
                {
                    return Err(RuntimeServiceError::Registration(
                        ToolRegistrationError::Duplicate {
                            name: ROBOT_TOOL_NAME.to_string(),
                            existing_source: existing.source,
                        },
                    ));
                }
                registered_tools.push(ROBOT_TOOL_NAME.to_string());
            }
            registered_tools
        };
        #[cfg(not(feature = "robot"))]
        let registered_tools = registry.names();
        let mut registry = registry;
        let (skill_templates, extension_diagnostics, skill_run_wiring) = register_runtime_skills(
            config,
            &mut registry,
            registered_tools,
            &capabilities,
            skill_run_wiring,
        )?;
        let skills = skill_templates.as_ref().clone();
        let runtime_memory_dir = resolve_runtime_path(&config.workspace.memory_dir)?;
        std::fs::create_dir_all(&runtime_memory_dir)?;
        let runtime_memory_dir = std::fs::canonicalize(runtime_memory_dir)?;
        let checkpoint_path =
            normalize_database_path(&runtime_memory_dir.join("graph-checkpoints.db"))?;
        let checkpoint_security_path = checkpoint_path.clone();
        let state_backup_dir = runtime_memory_dir.join("backups");
        std::fs::create_dir_all(&state_backup_dir)?;
        let state_backup_dir = std::fs::canonicalize(state_backup_dir)?;
        let memory_path = normalize_database_path(&config.memory.path)?;
        if memory_path == checkpoint_security_path {
            return Err(RuntimeServiceError::State(
                "long-term memory and graph checkpoints must use different databases".to_string(),
            ));
        }
        let memory_backup_dir = runtime_memory_dir.join("memory-backups");
        std::fs::create_dir_all(&memory_backup_dir)?;
        let memory_backup_dir = std::fs::canonicalize(memory_backup_dir)?;
        if memory_path.starts_with(&memory_backup_dir) || memory_path.starts_with(&state_backup_dir)
        {
            return Err(RuntimeServiceError::State(
                "long-term memory database cannot be stored inside a backup directory".to_string(),
            ));
        }
        let memory_backup_manager = Arc::new(StateBackupManager::new(
            memory_path.clone(),
            memory_backup_dir.clone(),
            3,
        ));
        let backup_manager = Arc::new(StateBackupManager::new(
            checkpoint_path.clone(),
            state_backup_dir,
            3,
        ));
        let logs_dir = resolve_runtime_path(&config.workspace.logs_dir)?;
        std::fs::create_dir_all(&logs_dir)?;
        let storage = StorageBudget::new(
            &runtime_memory_dir,
            &memory_path,
            &checkpoint_path,
            &memory_backup_dir,
            backup_manager.backup_directory(),
            &logs_dir,
            config.runtime.resources.storage,
        )
        .map_err(RuntimeServiceError::Session)?;
        let limiter: Arc<dyn claw_api::storage_budget::StorageLimiter> = storage.clone();
        let maintenance = MaintenanceGate::for_database(&checkpoint_path)
            .map_err(RuntimeServiceError::Checkpoint)?;
        let (memory_lifecycle_guard, graph_lifecycle_guard, reconciliation_required) =
            prepare_database_pair(
                &memory_backup_manager,
                &backup_manager,
                Arc::clone(&limiter),
            )
            .await?;
        let audit = Arc::new(AuditLogger::new_with_limiter(
            logs_dir.join("audit.jsonl"),
            Arc::clone(&limiter),
        )?);
        let logs = RuntimeLogManager::open_with_limiter(
            logs_dir.clone(),
            config.workspace.log_retention_days,
            config.workspace.log_cleanup_interval_hours,
            config.workspace.log_queue_capacity,
            Arc::clone(&limiter),
        )
        .map_err(|error| RuntimeServiceError::State(error.to_string()))?;

        let graph_identity = checkpoint_security_path.to_str().ok_or_else(|| {
            RuntimeServiceError::State("graph database path is not UTF-8".to_string())
        })?;
        // Request-bound memory accounting (store_for_request) requires the
        // private WAL VFS, so the shared production memory must open through
        // the managed storage path; the legacy constructor leaves the backend
        // without accounting and every automatic save would fail.
        let memory_wal_vfs = claw_memory::sqlite_vfs::WalVfsDatabase::register(
            &memory_path,
            claw_api::storage_budget::WalDatabase::Memory,
            config.runtime.resources.storage.wal_per_database_hard_bytes,
        )
        .map_err(RuntimeServiceError::Memory)?;
        let sqlite_memory = match SqliteMemory::open_with_managed_storage(
            &memory_path,
            2,
            &config.runtime.resources.storage,
            Arc::clone(&limiter),
            Arc::clone(&memory_lifecycle_guard),
            memory_wal_vfs,
        )
        .await
        {
            Ok(memory) => Arc::new(memory.with_max_entries(config.memory.max_entries)),
            Err(error) => return Err(RuntimeServiceError::Memory(error)),
        };
        let memory_pool = sqlite_memory
            .runtime_shared_pool()
            .await
            .map_err(RuntimeServiceError::Memory)?;
        let session_manager = match SessionManager::from_shared_pool(
            memory_pool,
            &config.runtime.resources.storage,
            Arc::clone(&limiter),
            sqlite_memory.runtime_wal_vfs(),
        )
        .await
        {
            Ok(manager) => Arc::new(manager),
            Err(error) => {
                sqlite_memory.close().await;
                return Err(RuntimeServiceError::Session(error));
            }
        };
        if let Err(error) = session_manager
            .bind_storage_limits(
                config.runtime.resources.storage,
                config.runtime.terminal_retention_days,
            )
            .await
        {
            session_manager.close().await;
            sqlite_memory.close().await;
            return Err(RuntimeServiceError::Session(error));
        }
        if let Err(error) = session_manager
            .bind_storage_layout(graph_identity, &memory_backup_dir)
            .await
        {
            session_manager.close().await;
            sqlite_memory.close().await;
            return Err(RuntimeServiceError::Session(error));
        }
        let graph_wal_vfs = claw_memory::sqlite_vfs::WalVfsDatabase::register(
            &checkpoint_path,
            claw_api::storage_budget::WalDatabase::Graph,
            config.runtime.resources.storage.wal_per_database_hard_bytes,
        )
        .map_err(RuntimeServiceError::Checkpoint)?;
        let checkpoint_manager = match CheckpointManager::open_with_managed_storage(
            &checkpoint_path,
            &config.runtime.resources.storage,
            Arc::clone(&limiter),
            graph_wal_vfs,
        )
        .await
        {
            Ok(manager) => Arc::new(manager),
            Err(error) => {
                session_manager.close().await;
                sqlite_memory.close().await;
                return Err(RuntimeServiceError::Checkpoint(error));
            }
        };
        drop(graph_lifecycle_guard);
        let checkpoint_store = match SqliteCheckpointStore::from_shared_pool(
            checkpoint_manager.shared_pool(),
            &checkpoint_path,
            &config.runtime.resources.storage,
            Arc::clone(&limiter),
            checkpoint_manager.runtime_wal_vfs(),
        )
        .await
        {
            Ok(store) => Arc::new(store),
            Err(error) => {
                close_startup_databases(
                    checkpoint_manager,
                    None,
                    Some(sqlite_memory),
                    Some(session_manager),
                )
                .await;
                return Err(RuntimeServiceError::Checkpoint(error));
            }
        };
        let mut effects_restricted = reconciliation_required;
        if !reconciliation_required {
            match StateBackupManager::create_pair(
                Arc::clone(&memory_backup_manager),
                Arc::clone(&backup_manager),
                config.runtime.resources.storage,
                Arc::clone(&limiter),
            )
            .await
            {
                Ok(Some(report)) => {
                    tracing::info!(manifest = %report.manifest.display(), memory_bytes = report.memory.size_bytes, graph_bytes = report.graph.size_bytes, "paired startup backup published");
                }
                Ok(None) | Err(claw_api::ClawError::Busy { .. }) => {
                    tracing::warn!("paired startup backup deferred while maintenance is busy");
                }
                Err(claw_api::ClawError::ResourceLimit(error)) => {
                    effects_restricted = true;
                    tracing::warn!(%error, "storage capacity prevents a paired backup; effects are isolated");
                }
                Err(error) => {
                    close_startup_databases(
                        checkpoint_manager,
                        Some(checkpoint_store),
                        Some(sqlite_memory),
                        Some(session_manager),
                    )
                    .await;
                    return Err(RuntimeServiceError::State(error.to_string()));
                }
            }
        }
        #[cfg(feature = "robot")]
        let robot = match config.robot.as_ref() {
            Some(robot_config) => match RobotRuntime::connect(robot_config).await {
                Ok(robot) => Some(robot),
                Err(error) => {
                    close_startup_databases(
                        checkpoint_manager,
                        Some(checkpoint_store),
                        Some(sqlite_memory),
                        Some(Arc::clone(&session_manager)),
                    )
                    .await;
                    return Err(RuntimeServiceError::Robot(error));
                }
            },
            None => None,
        };
        #[cfg(feature = "robot")]
        let registry = {
            let mut registry = registry;
            if let Some(robot) = &robot
                && let Err(registration_error) = registry.register_arc(robot.tool())
            {
                let rollback_error = robot.shutdown().await.err();
                close_startup_databases(
                    checkpoint_manager,
                    Some(checkpoint_store),
                    Some(sqlite_memory),
                    Some(Arc::clone(&session_manager)),
                )
                .await;
                return Err(match rollback_error {
                    Some(rollback_error) => RuntimeServiceError::State(format!(
                        "tool registration failed: {registration_error}; robot startup rollback failed: {rollback_error}"
                    )),
                    None => RuntimeServiceError::Registration(registration_error),
                });
            }
            registry
        };
        let memory: Arc<dyn Memory> = sqlite_memory.clone();
        let registry = registry.with_audit_logger(audit);
        let admission = Arc::new(
            crate::budget::AdmissionBudget::new(
                profile
                    .max_concurrent_runs(config.agent.max_concurrent_runs)
                    .min(config.runtime.resources.active_tasks),
                config.runtime.resources.waiting_tasks,
            )
            .map_err(RuntimeServiceError::Session)?,
        );
        let kernel = Arc::new(
            ExecutionKernel::for_profile_with_registry(profile, policy, registry)
                .with_admission(admission),
        );
        if effects_restricted {
            kernel.restore_global_effect_quarantine();
        }
        let recovery_store: Arc<dyn crate::execution::ToolRecoveryStore> = session_manager.clone();
        kernel
            .set_tool_recovery_store(Arc::downgrade(&recovery_store))
            .map_err(RuntimeServiceError::Session)?;
        let graph_runner = GraphRunner::new(Arc::clone(&kernel), checkpoint_store.clone())
            .with_skill_templates(skill_templates);
        if let Err(error) =
            restore_startup_quarantine(&kernel, &session_manager, &checkpoint_store, &graph_runner)
                .await
        {
            kernel.restore_global_effect_quarantine();
            tracing::error!(%error, "startup recovery scan failed; effects are isolated");
        }
        let media = crate::media::MediaStore::open(
            checkpoint_manager.shared_pool(),
            checkpoint_manager.runtime_wal_vfs().ok_or_else(|| {
                RuntimeServiceError::State("managed media VFS is unavailable".into())
            })?,
            storage.clone(),
            &runtime_memory_dir,
            backup_manager.database_path(),
            config.runtime.resources.storage,
        )
        .await
        .map_err(RuntimeServiceError::Checkpoint)?;
        session_manager
            .bind_media_store(&media)
            .map_err(RuntimeServiceError::Session)?;
        let graph_runner = Arc::new(graph_runner.with_media_store(Arc::clone(&media)));
        skill_run_wiring.wire(&kernel, &graph_runner)?;
        session_manager
            .bind_retention(
                Arc::clone(&graph_runner),
                Arc::clone(&checkpoint_store),
                Arc::clone(&memory_backup_manager),
            )
            .map_err(RuntimeServiceError::Session)?;

        let services = Self {
            kernel,
            graph_runner,
            skill_run_wiring,
            checkpoint_manager,
            checkpoint_store,
            backup_manager,
            memory,
            sqlite_memory,
            memory_lifecycle_guard: Mutex::new(Some(memory_lifecycle_guard)),
            session_manager,
            memory_backup_manager,
            logs,
            data_root: runtime_memory_dir,
            storage,
            media,
            maintenance,
            retention_settings: RwLock::new((
                config.runtime.terminal_retention_days,
                config.runtime.max_terminal_requests,
            )),
            reconciliation_required,
            config: config.clone(),
            workspace_root: workspace_root_handle,
            profile,
            #[cfg(all(feature = "robot", unix))]
            microduck_socket,
            #[cfg(all(feature = "robot", unix))]
            microduck_manifest,
            #[cfg(all(feature = "robot", unix))]
            microduck_motion: motion_slot,
            #[cfg(feature = "robot")]
            robot,
            skills,
            extension_diagnostics,
            task_version_clock: Arc::new(crate::TaskVersionClock::default()),
            shutdown_result: Mutex::new(None),
            shutdown_gate: Mutex::new(()),
            #[cfg(feature = "robot")]
            robot_safe_stop_proven: AtomicBool::new(false),
            #[cfg(feature = "robot")]
            safety_stop_identity: Arc::new(Mutex::new(None)),
            #[cfg(feature = "robot")]
            safety_stop_namespace: format!("runtime-{}", uuid::Uuid::new_v4()),
        };
        #[cfg(feature = "robot")]
        services.install_robot_safety_dispatcher();
        services
            .logs
            .record("info", "runtime", "diagnostic log manager started");
        services
            .logs
            .flush()
            .await
            .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
        Ok(services)
    }

    #[must_use]
    pub fn kernel(&self) -> &Arc<ExecutionKernel> {
        &self.kernel
    }

    #[cfg(all(feature = "robot", unix))]
    pub(crate) fn microduck_motion(
        &self,
    ) -> Option<&Arc<dyn claw_api::extension::MotionReservation>> {
        self.microduck_motion.as_ref()
    }

    #[must_use]
    pub fn graph_runner(&self) -> &Arc<GraphRunner> {
        &self.graph_runner
    }

    #[must_use]
    pub fn checkpoint_manager(&self) -> &Arc<CheckpointManager> {
        &self.checkpoint_manager
    }

    pub(crate) fn checkpoint_store(&self) -> &Arc<SqliteCheckpointStore> {
        &self.checkpoint_store
    }

    /// Shared media storage used by trusted runtime projections.
    #[must_use]
    pub(crate) fn media_store(&self) -> &Arc<crate::media::MediaStore> {
        &self.media
    }

    pub(crate) async fn diagnostic_graph_page(
        &self,
        owner: &crate::GraphOwner,
        cursor: Option<&str>,
    ) -> Result<crate::checkpoint::OwnedGraphPage, claw_api::ClawError> {
        self.checkpoint_store
            .owned_graph_page(owner, cursor, self.config.runtime.resources.max_item_bytes)
            .await
    }

    #[must_use]
    pub fn memory(&self) -> &Arc<dyn Memory> {
        &self.memory
    }

    /// List persisted memories in newest-first order for presentation layers.
    ///
    /// # Errors
    /// Returns a memory error if the durable listing query fails.
    pub async fn list_memories(
        &self,
        limit: usize,
    ) -> claw_api::Result<Vec<claw_api::MemoryEntry>> {
        self.sqlite_memory.get_filtered(None, None, limit).await
    }

    /// Access the durable session store shared by every presentation layer.
    #[must_use]
    pub fn session_manager(&self) -> &Arc<SessionManager> {
        &self.session_manager
    }

    #[cfg(test)]
    pub(crate) fn replace_session_manager_for_test(
        &mut self,
        manager: Arc<SessionManager>,
    ) -> Result<(), claw_api::ClawError> {
        manager.bind_retention(
            Arc::clone(&self.graph_runner),
            Arc::clone(&self.checkpoint_store),
            Arc::clone(&self.memory_backup_manager),
        )?;
        self.session_manager = manager;
        Ok(())
    }

    /// Attach the complete host execution boundary to an agent.
    ///
    /// This also refreshes the provider-visible tool definitions from the same
    /// kernel that owns policy, audit, and dispatch.
    pub fn bind_agent(&self, agent: Agent) -> Result<Agent, claw_api::ClawError> {
        let agent = match self.profile {
            RuntimeProfile::PcAgent => agent,
            RuntimeProfile::EmbeddedAgent => agent.constrain_for_embedded(),
        };
        agent
            .with_kernel((*self.kernel).clone())
            .with_memory(Arc::clone(&self.memory))
            .with_durable_runtime(
                Arc::clone(&self.graph_runner),
                Arc::clone(&self.checkpoint_manager),
            )
    }

    /// Snapshot the shared execution boundary for request-owned leases.
    #[must_use]
    pub fn runtime_bindings(&self) -> Arc<RuntimeBindings> {
        let bindings = RuntimeBindings::new(
            Arc::clone(&self.kernel),
            Arc::clone(&self.graph_runner),
            Arc::clone(&self.checkpoint_manager),
            Arc::clone(&self.memory),
            self.agent_tools(),
            self.profile,
        )
        .with_workspace_root(Arc::clone(&self.workspace_root))
        .with_media_store(Arc::clone(&self.media))
        .with_task_version_clock(Arc::clone(&self.task_version_clock));
        #[cfg(all(feature = "robot", unix))]
        let bindings = bindings
            .with_microduck_socket(self.microduck_socket.clone())
            .with_microduck_manifest(self.microduck_manifest.clone());
        Arc::new(bindings)
    }

    /// The volatile per-thread request version clock shared with the facade's
    /// claim path and every agent lease built from these bindings.
    #[must_use]
    pub(crate) fn task_version_clock(&self) -> Arc<crate::TaskVersionClock> {
        Arc::clone(&self.task_version_clock)
    }

    #[must_use]
    pub fn has_robot(&self) -> bool {
        #[cfg(feature = "robot")]
        {
            self.robot.is_some()
        }
        #[cfg(not(feature = "robot"))]
        {
            false
        }
    }

    /// Return the runtime-owned robot diagnostics projection when robot support
    /// is configured. Presentation layers must not synthesize a healthy robot
    /// state when this projection is unavailable.
    pub async fn robot_diagnostics(&self) -> Option<claw_api::RobotDiagnostics> {
        #[cfg(feature = "robot")]
        {
            match &self.robot {
                Some(robot) => Some(robot.diagnostics().await),
                None => None,
            }
        }
        #[cfg(not(feature = "robot"))]
        {
            None
        }
    }

    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    #[must_use]
    pub fn skills(&self) -> &[SkillTemplate] {
        &self.skills
    }

    #[must_use]
    pub fn extension_diagnostics(&self) -> &[SkillDiagnostic] {
        &self.extension_diagnostics
    }

    /// Shared bounded diagnostic log manager. Audit logs remain owned by the
    /// tool registry and are intentionally not exposed as ordinary logs.
    #[must_use]
    pub fn log_manager(&self) -> &Arc<RuntimeLogManager> {
        &self.logs
    }

    pub async fn read_logs(
        &self,
        level: Option<String>,
        limit: usize,
    ) -> Result<Vec<RuntimeLogEntry>, claw_api::ClawError> {
        self.logs.read(level, limit).await
    }

    #[must_use]
    pub fn log_status(&self) -> RuntimeLogStatus {
        self.logs.status()
    }

    pub fn recovery_status(&self) -> Result<RuntimeRecoveryStatus, claw_api::ClawError> {
        Ok(RuntimeRecoveryStatus {
            checkpoint: self.backup_manager.status()?,
            memory: self.memory_backup_manager.status()?,
            reconciliation_required: self.reconciliation_required,
        })
    }

    /// The canonical directory shared by storage and restart coordination.
    #[must_use]
    pub fn data_root(&self) -> &Path {
        &self.data_root
    }

    /// Whether an operator must reconcile a restored database pair.
    #[must_use]
    pub fn reconciliation_required(&self) -> bool {
        self.reconciliation_required
    }

    /// Share the same accounting source with the log and audit writers.
    #[must_use]
    pub fn storage_limiter(&self) -> Arc<dyn claw_api::storage_budget::StorageLimiter> {
        self.storage.clone()
    }

    /// Read actual file sizes and outstanding reservations.
    pub async fn storage_status(&self) -> Result<StorageStatus, claw_api::ClawError> {
        self.storage.status().await
    }

    /// Apply retention settings only to later request admissions and maintenance.
    pub fn set_retention_limits(
        &self,
        days: u32,
        max_terminal_requests: usize,
    ) -> Result<(), claw_api::ClawError> {
        if max_terminal_requests == 0 {
            return Err(claw_api::ClawError::Config(
                "terminal request limit must be positive".to_string(),
            ));
        }
        let mut settings = self.retention_settings.write().map_err(|_| {
            claw_api::ClawError::Execution("retention settings lock is poisoned".to_string())
        })?;
        self.session_manager
            .set_terminal_retention_days_for_new_requests(days)?;
        *settings = (days, max_terminal_requests);
        Ok(())
    }

    /// Run one non-queued maintenance attempt. Its task owns the lock even if
    /// the caller stops waiting for the result.
    pub async fn maintenance_once(
        self: &Arc<Self>,
    ) -> Result<MaintenanceReport, claw_api::ClawError> {
        let services = Arc::clone(self);
        tokio::spawn(async move { services.maintenance_inner().await })
            .await
            .map_err(|error| {
                claw_api::ClawError::Execution(format!("maintenance task failed: {error}"))
            })?
    }

    async fn maintenance_inner(&self) -> Result<MaintenanceReport, claw_api::ClawError> {
        let Some(guard) = self.maintenance.try_start().await? else {
            return Ok(MaintenanceReport {
                removed_requests: 0,
                probes_attempted: 0,
                busy: true,
                deferred: false,
                media: crate::media::MediaGcReport::default(),
            });
        };
        let (days, maximum) = *self.retention_settings.read().map_err(|_| {
            claw_api::ClawError::Execution("retention settings lock is poisoned".to_string())
        })?;
        let outcome = if self.reconciliation_required {
            crate::session::RetentionOutcome::default()
        } else {
            self.session_manager
                .maintain_runtime_retention_guarded("runtime", days, maximum, Arc::clone(&guard))
                .await?
        };
        let checkpointed = if self.reconciliation_required {
            false
        } else {
            self.checkpoint_wals_guarded(Arc::clone(&guard)).await?
        };
        let media = if self.reconciliation_required {
            crate::media::MediaGcReport::default()
        } else {
            self.media.collect(&self.session_manager).await?
        };
        let before = self.kernel.recovery_status().probes;
        let budget = claw_api::budget::TaskBudget::new(
            self.config.runtime.resources.clone(),
            std::time::Instant::now(),
        )
        .map_err(|error| claw_api::ClawError::Config(error.to_string()))?;
        // A timed-out probe can keep running after this maintenance call returns.
        budget
            .attach_work_lifetime(Arc::clone(&guard) as Arc<dyn Send + Sync>)
            .map_err(|error| claw_api::ClawError::Execution(error.to_string()))?;
        let after = self.kernel.recovery_tick(budget).await;
        drop(guard);
        Ok(MaintenanceReport {
            removed_requests: outcome.deleted,
            probes_attempted: after.probes.saturating_sub(before),
            busy: outcome.busy || media.busy,
            deferred: outcome.deferred
                || !checkpointed
                || media.database_scan_deferred
                || media.orphan_scan_deferred,
            media,
        })
    }

    pub(crate) async fn checkpoint_wals_guarded(
        &self,
        guard: Arc<crate::file_lock::MaintenanceGuard>,
    ) -> Result<bool, claw_api::ClawError> {
        let status = self.storage.status().await?;
        let limits = &self.config.runtime.resources.storage;
        let combined = status
            .memory_wal_bytes
            .saturating_add(status.graph_wal_bytes);
        // Existing reservations can consume WAL headroom before file sizes reach the trigger.
        let pressure = combined.saturating_add(status.reserved_bytes);
        if pressure < limits.wal_soft_bytes / 2
            && status.memory_wal_bytes < limits.wal_per_database_soft_bytes / 2
            && status.graph_wal_bytes < limits.wal_per_database_soft_bytes / 2
        {
            return Ok(true);
        }
        self.storage.reconcile_checkpoint_capacity().await?;
        let mut complete = true;
        for (path, vfs, max_bytes) in [
            (
                self.memory_backup_manager.database_path().to_path_buf(),
                self.sqlite_memory.runtime_wal_vfs(),
                limits.memory_db_bytes,
            ),
            (
                self.backup_manager.database_path().to_path_buf(),
                self.checkpoint_manager.runtime_wal_vfs(),
                limits.graph_db_bytes,
            ),
        ] {
            let vfs = vfs.ok_or_else(|| {
                claw_api::ClawError::Execution("managed checkpoint VFS is unavailable".into())
            })?;
            complete &= checkpoint_managed_database(
                &path,
                vfs,
                max_bytes,
                self.storage.clone(),
                Arc::clone(&guard),
            )
            .await?;
        }
        self.storage.reconcile_checkpoint_capacity().await?;
        Ok(complete)
    }

    #[cfg(feature = "robot")]
    fn install_robot_safety_dispatcher(&self) {
        if let Some(robot) = self.robot.as_ref() {
            let graph_runner = Arc::clone(&self.graph_runner);
            let identity = Arc::clone(&self.safety_stop_identity);
            let namespace = self.safety_stop_namespace.clone();
            robot.set_safety_stop_dispatcher(move |snapshot_fingerprint| {
                let graph_runner = Arc::clone(&graph_runner);
                let identity = Arc::clone(&identity);
                let namespace = namespace.clone();
                async move {
                    Self::dispatch_robot_protective_stop(
                        graph_runner,
                        identity,
                        namespace,
                        snapshot_fingerprint,
                    )
                    .await
                }
            });
        }
    }

    /// Install the process-local snapshot identity used by the watchdog's
    /// guarded protective-stop request. The value is supplied by the runtime
    /// controller, never by a device or presentation payload.
    #[cfg(feature = "robot")]
    pub(crate) fn set_robot_safety_snapshot_fingerprint(&self, fingerprint: &str) {
        if let Some(robot) = self.robot.as_ref() {
            robot.set_safety_snapshot_fingerprint(fingerprint);
        }
    }

    #[cfg(feature = "robot")]
    async fn dispatch_robot_protective_stop(
        graph_runner: Arc<GraphRunner>,
        identity_slot: Arc<Mutex<Option<SafetyStopIdentity>>>,
        namespace: String,
        snapshot_fingerprint: String,
    ) -> Result<(), RobotError> {
        if snapshot_fingerprint.trim().is_empty() {
            return Err(RobotError::Shutdown(
                "guarded protective stop requires a non-empty runtime snapshot fingerprint"
                    .to_string(),
            ));
        }
        // Keep one identity slot for the pending protective stop.  A repeated
        // watchdog tick therefore resumes/replays the same durable graph run
        // instead of allocating an unbounded request-id map.  The identity is
        // cleared only after a terminal SafeState proof; a lost ACK remains
        // replayable and fail-closed.
        let mut identity_guard = identity_slot.lock().await;
        if identity_guard
            .as_ref()
            .is_none_or(|identity| identity.snapshot_fingerprint != snapshot_fingerprint)
        {
            let nonce = uuid::Uuid::new_v4();
            let run_id = format!("{namespace}-{nonce}");
            *identity_guard = Some(SafetyStopIdentity {
                snapshot_fingerprint: snapshot_fingerprint.clone(),
                action_id: format!("{run_id}-action"),
                run_id,
            });
        }
        let Some(identity) = identity_guard.as_ref() else {
            return Err(RobotError::Shutdown(
                "protective stop identity allocation failed".to_string(),
            ));
        };
        let outcome = graph_runner
            .command(GraphCommand::StartWithSnapshot {
                run_id: identity.run_id.clone(),
                thread_id: "runtime-guarded-safety".to_string(),
                goal: "runtime guarded protective stop".to_string(),
                action: Action::new(
                    identity.action_id.clone(),
                    ActionKind::Custom(ROBOT_TOOL_NAME.to_string()),
                    ROBOT_TOOL_NAME,
                    serde_json::json!({"action": "stop"}),
                )
                .with_summary("runtime guarded protective stop"),
                snapshot_fingerprint: identity.snapshot_fingerprint.clone(),
            })
            .await;
        let output = match outcome {
            GraphOutcome::Completed(result) => result.output,
            GraphOutcome::Recovered(output) => output,
            GraphOutcome::Interrupted(interrupt) => {
                return Err(RobotError::Shutdown(format!(
                    "protective stop requires recovery: {interrupt:?}"
                )));
            }
            GraphOutcome::Cancelled => {
                return Err(RobotError::Shutdown(
                    "protective stop graph was cancelled".to_string(),
                ));
            }
            GraphOutcome::Failed(error) => {
                return Err(RobotError::Shutdown(format!(
                    "protective stop execution failed: {error}"
                )));
            }
        };
        let output = output.structured_value().map_err(|error| {
            RobotError::Shutdown(format!(
                "protective stop returned an invalid acknowledgement: {error}"
            ))
        })?;
        let safe_state_confirmed = output
            .get("safe_state_confirmed")
            .and_then(serde_json::Value::as_bool)
            == Some(true);
        let ack_stage = output.get("ack_stage").and_then(serde_json::Value::as_str);
        if !safe_state_confirmed || ack_stage != Some("safe_state") {
            return Err(RobotError::Shutdown(
                "protective stop did not receive a SafeState ACK".to_string(),
            ));
        }
        // A successful graph completion is durable and SafeState-confirmed;
        // the next independent watchdog episode gets a fresh action identity.
        *identity_guard = None;
        Ok(())
    }

    /// Shutdown after a trusted runtime snapshot has authorized the physical
    /// safety action. Guarded/V2 robot connections are stopped through the
    /// shared graph/checkpoint/tool path before the kernel is drained.
    pub async fn shutdown_with_snapshot(
        &self,
        snapshot_fingerprint: &str,
    ) -> Result<(), RuntimeServiceError> {
        #[cfg(not(feature = "robot"))]
        let _ = snapshot_fingerprint;
        let _shutdown_gate = self.shutdown_gate.lock().await;
        if matches!(self.shutdown_result.lock().await.as_ref(), Some(Ok(()))) {
            return Ok(());
        }
        #[cfg(feature = "robot")]
        if let Some(robot) = self.robot.as_ref()
            && robot.requires_trusted_stop_context()
        {
            if snapshot_fingerprint.trim().is_empty() {
                return Err(RuntimeServiceError::State(
                    "guarded/V2 robot shutdown requires a trusted runtime snapshot fingerprint"
                        .to_string(),
                ));
            }
            Self::dispatch_robot_protective_stop(
                Arc::clone(&self.graph_runner),
                Arc::clone(&self.safety_stop_identity),
                self.safety_stop_namespace.clone(),
                snapshot_fingerprint.to_string(),
            )
            .await
            .map_err(RuntimeServiceError::Robot)?;
            self.robot_safe_stop_proven.store(true, Ordering::Release);
        }
        drop(_shutdown_gate);
        self.shutdown().await
    }

    pub async fn shutdown(&self) -> Result<(), RuntimeServiceError> {
        let _shutdown_gate = self.shutdown_gate.lock().await;
        let mut completed = self.shutdown_result.lock().await;
        if matches!(completed.as_ref(), Some(Ok(()))) {
            return Ok(());
        }

        #[cfg(feature = "robot")]
        let robot_safe_stop_proven = self.robot_safe_stop_proven.load(Ordering::Acquire);
        #[cfg(feature = "robot")]
        if let Some(robot) = self.robot.as_ref()
            && robot.requires_trusted_stop_context()
            && !robot_safe_stop_proven
        {
            return Err(RuntimeServiceError::State(
                "guarded/V2 robot shutdown requires a trusted runtime snapshot and SafeState ACK"
                    .to_string(),
            ));
        }

        self.kernel.close_and_drain().await;
        let mut errors = Vec::new();
        #[cfg(feature = "robot")]
        if let Some(robot) = &self.robot {
            let result = if robot_safe_stop_proven {
                robot.shutdown_after_safe_stop().await
            } else {
                robot.shutdown().await
            };
            if let Err(error) = result {
                errors.push(format!("robot fail-safe shutdown failed: {error}"));
            }
        }

        if !self.reconciliation_required {
            match StateBackupManager::create_pair(
                Arc::clone(&self.memory_backup_manager),
                Arc::clone(&self.backup_manager),
                self.config.runtime.resources.storage,
                self.storage.clone(),
            )
            .await
            {
                Ok(Some(report)) => {
                    tracing::info!(manifest = %report.manifest.display(), memory_bytes = report.memory.size_bytes, graph_bytes = report.graph.size_bytes, "paired shutdown backup published");
                }
                Ok(None) => errors.push("paired backup is busy; retry shutdown".to_string()),
                Err(error) => errors.push(format!("paired backup failed: {error}")),
            }
        }
        // Keep the stores open when a durable backup fails. The facade must
        // remain quiescing and retryable rather than closing the database and
        // making the failure irreversible.
        if !errors.is_empty() {
            return Err(RuntimeServiceError::State(errors.join("; ")));
        }
        self.session_manager.close().await;
        self.sqlite_memory.close().await;
        self.memory_lifecycle_guard.lock().await.take();
        self.checkpoint_store.close().await;
        self.checkpoint_manager.close().await;
        if let Err(error) = self.logs.shutdown().await {
            errors.push(format!("diagnostic log shutdown failed: {error}"));
        }

        if errors.is_empty() {
            *completed = Some(Ok(()));
            Ok(())
        } else {
            Err(RuntimeServiceError::State(errors.join("; ")))
        }
    }

    #[must_use]
    pub fn agent_tools(&self) -> Vec<Arc<dyn Tool>> {
        #[cfg(feature = "robot")]
        {
            self.robot
                .as_ref()
                .map(RobotRuntime::tool)
                .into_iter()
                .collect()
        }
        #[cfg(not(feature = "robot"))]
        {
            Vec::new()
        }
    }
}

fn assemble_workspace_registry(
    config: &Config,
    profile: RuntimeProfile,
) -> Result<(claw_tools::ToolRegistry, Arc<RwLock<PathBuf>>), RuntimeServiceError> {
    let configured_workspace_root = resolve_runtime_path(&config.workspace.root)?;
    let workspace_root = if configured_workspace_root.is_dir() {
        configured_workspace_root
    } else {
        // Preserve the legacy default for programmatic hosts that provide
        // a not-yet-created root while keeping the durable path visible in
        // config. A GUI-selected root is validated before activation and
        // never takes this fallback.
        std::env::current_dir()?
    };
    if !workspace_root.is_dir() {
        return Err(RuntimeServiceError::State(format!(
            "workspace root is not a directory: {}",
            workspace_root.display()
        )));
    }
    let (registry, workspace_root_handle) =
        default_registry_for_workspace(profile.tool_profile(), workspace_root);
    Ok((registry, workspace_root_handle))
}

type RegisteredRuntimeSkills = (
    Arc<Vec<SkillTemplate>>,
    Vec<SkillDiagnostic>,
    Arc<crate::skill_run::Wiring>,
);

#[cfg(all(feature = "robot", unix))]
type RegisteredExtensionTool = (Arc<dyn Tool>, String);

#[cfg(all(feature = "robot", unix))]
struct MicroduckHostAdapter<'a> {
    sockets: &'a claw_api::extension::MicroduckSockets,
    resolver: Arc<dyn claw_api::extension::MotionScopeResolver>,
    registered: StdMutex<Vec<RegisteredExtensionTool>>,
}

#[cfg(all(feature = "robot", unix))]
impl claw_api::extension::ExtensionHost for MicroduckHostAdapter<'_> {
    fn register_tool(
        &self,
        tool: Arc<dyn Tool>,
        provenance: &str,
    ) -> Result<(), claw_api::extension::ToolRegistrationError> {
        let mut registered = self
            .registered
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        registered.push((tool, provenance.to_string()));
        Ok(())
    }

    fn socket_path(&self, channel: claw_api::extension::MicroduckChannel) -> Option<PathBuf> {
        match channel {
            claw_api::extension::MicroduckChannel::Health => self.sockets.health.clone(),
            claw_api::extension::MicroduckChannel::Agent => self.sockets.agent.clone(),
        }
    }

    fn scope_resolver(&self) -> Arc<dyn claw_api::extension::MotionScopeResolver> {
        Arc::clone(&self.resolver)
    }

    fn snapshot_fingerprint(&self) -> &str {
        ""
    }
}

fn register_runtime_skills(
    config: &Config,
    registry: &mut claw_tools::ToolRegistry,
    registered_tools: Vec<String>,
    granted_capabilities: &[&str],
    wiring: Arc<crate::skill_run::Wiring>,
) -> Result<RegisteredRuntimeSkills, RuntimeServiceError> {
    let mut skills = Vec::new();
    let mut extension_diagnostics = Vec::new();
    for source in &config.extensions.skills {
        let mut report = if source
            .path
            .extension()
            .is_some_and(|extension| extension == "toml")
        {
            crate::sop::load_sop_templates(&source.path)
        } else {
            load_skill_templates_from_dir(&source.path)
        };
        for template in &report.templates {
            for tool in &template.allowed_tools {
                if !registered_tools.iter().any(|registered| registered == tool) {
                    report.diagnostics.push(SkillDiagnostic {
                        source: template.source.clone(),
                        message: format!(
                            "skill '{}' references missing tool '{tool}'",
                            template.id
                        ),
                    });
                }
            }
            for capability in &template.required_capabilities {
                if !granted_capabilities
                    .iter()
                    .any(|granted| granted == capability)
                {
                    report.diagnostics.push(SkillDiagnostic {
                        source: template.source.clone(),
                        message: format!(
                            "skill '{}' requires ungranted capability '{capability}'",
                            template.id
                        ),
                    });
                }
            }
            // A present contract is host-verifiable data: cross-check its
            // preconditions against the same assembly facts instead of
            // trusting the declaration.
            if let Some(contract) = &template.contract {
                for tool in &contract.preconditions.required_tools {
                    if !registered_tools.iter().any(|registered| registered == tool) {
                        report.diagnostics.push(SkillDiagnostic {
                            source: template.source.clone(),
                            message: format!(
                                "skill '{}' references missing tool '{tool}'",
                                template.id
                            ),
                        });
                    }
                }
                for capability in &contract.preconditions.required_capabilities {
                    if !granted_capabilities
                        .iter()
                        .any(|granted| granted == capability)
                    {
                        report.diagnostics.push(SkillDiagnostic {
                            source: template.source.clone(),
                            message: format!(
                                "skill '{}' requires ungranted capability '{capability}'",
                                template.id
                            ),
                        });
                    }
                }
                if contract.preconditions.motion_available
                    && !registered_tools
                        .iter()
                        .any(|registered| registered == claw_api::microduck::MOTION_TOOL)
                {
                    report.diagnostics.push(SkillDiagnostic {
                        source: template.source.clone(),
                        message: format!(
                            "skill '{}' references missing tool '{}'",
                            template.id,
                            claw_api::microduck::MOTION_TOOL
                        ),
                    });
                }
            }
        }
        if source.required && !report.diagnostics.is_empty() {
            return Err(RuntimeServiceError::Extension(
                report
                    .diagnostics
                    .iter()
                    .map(|diagnostic| {
                        format!("{}: {}", diagnostic.source.display(), diagnostic.message)
                    })
                    .collect::<Vec<_>>()
                    .join("; "),
            ));
        }
        let invalid_sources: std::collections::HashSet<_> = report
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.source.clone())
            .collect();
        skills.extend(
            report
                .templates
                .into_iter()
                .filter(|template| !invalid_sources.contains(&template.source)),
        );
        extension_diagnostics.extend(report.diagnostics);
    }
    let mut skill_ids = std::collections::HashSet::new();
    skills.retain(|template| {
        if skill_ids.insert(template.id.clone()) {
            true
        } else {
            extension_diagnostics.push(SkillDiagnostic {
                source: template.source.clone(),
                message: format!("duplicate skill id '{}'", template.id),
            });
            false
        }
    });
    // Provider-visible skill selection: the final, cross-checked skill set
    // becomes one registered tool. The kernel and graph runner are wired
    // right after they are built below.
    let skill_templates = Arc::new(skills.clone());
    let skill_run_wiring = crate::skill_run::register_skill_run_tool(
        registry,
        Arc::clone(&skill_templates),
        Arc::new(extension_diagnostics.clone()),
        wiring,
    )?;
    Ok((skill_templates, extension_diagnostics, skill_run_wiring))
}

async fn close_startup_databases(
    checkpoint_manager: Arc<CheckpointManager>,
    checkpoint_store: Option<Arc<SqliteCheckpointStore>>,
    sqlite_memory: Option<Arc<SqliteMemory>>,
    session_manager: Option<Arc<SessionManager>>,
) {
    if let Some(session_manager) = session_manager {
        session_manager.close().await;
        drop(session_manager);
    }
    if let Some(memory) = sqlite_memory {
        memory.close().await;
        drop(memory);
    }
    if let Some(store) = checkpoint_store {
        store.close().await;
        drop(store);
    }
    checkpoint_manager.close().await;
    drop(checkpoint_manager);
    tokio::task::yield_now().await;
}

fn resolve_runtime_path(path: &Path) -> Result<PathBuf, RuntimeServiceError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            component => normalized.push(component.as_os_str()),
        }
    }
    Ok(normalized)
}

fn sqlite_sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

fn normalize_database_path(path: &Path) -> Result<PathBuf, RuntimeServiceError> {
    let path = resolve_runtime_path(path)?;
    let parent = path.parent().ok_or_else(|| {
        RuntimeServiceError::State("database path must have a parent directory".to_string())
    })?;
    let file_name = path.file_name().ok_or_else(|| {
        RuntimeServiceError::State("database path must include a file name".to_string())
    })?;
    std::fs::create_dir_all(parent)?;
    let parent = std::fs::canonicalize(parent)?;
    let normalized = parent.join(file_name);
    if normalized.exists() {
        Ok(std::fs::canonicalize(normalized)?)
    } else {
        Ok(normalized)
    }
}

async fn checkpoint_managed_database(
    path: &Path,
    vfs: claw_memory::sqlite_vfs::WalVfsDatabase,
    max_bytes: u64,
    storage: Arc<StorageBudget>,
    guard: Arc<crate::file_lock::MaintenanceGuard>,
) -> Result<bool, claw_api::ClawError> {
    use sqlx::Connection;
    let options = vfs.options(
        sqlx::sqlite::SqliteConnectOptions::new()
            .filename(path)
            .busy_timeout(std::time::Duration::ZERO),
    );
    let options = claw_memory::sqlite::with_sqlite_lifetime_guard(
        options,
        "__claw_checkpoint_storage",
        storage,
    );
    let options = claw_memory::sqlite::with_sqlite_lifetime_guard(
        options,
        "__claw_checkpoint_maintenance",
        guard,
    );
    let mut connection = sqlx::SqliteConnection::connect_with(&options)
        .await
        .map_err(|error| {
            claw_api::ClawError::Database(format!("open maintenance checkpoint: {error}"))
        })?;
    let result = async {
        claw_memory::sqlite::enforce_database_page_limit(&mut connection, max_bytes)
            .await
            .map_err(|error| {
                claw_api::ClawError::Database(format!("checkpoint page limit: {error}"))
            })?;
        let (busy, _, _): (i64, i64, i64) = sqlx::query_as("PRAGMA wal_checkpoint(TRUNCATE)")
            .fetch_one(&mut connection)
            .await
            .map_err(|error| {
                claw_api::ClawError::Database(format!("maintenance checkpoint: {error}"))
            })?;
        Ok(busy == 0)
    }
    .await;
    connection.close().await.map_err(|error| {
        claw_api::ClawError::Database(format!("close maintenance checkpoint: {error}"))
    })?;
    result
}

async fn prepare_database_pair(
    memory: &Arc<StateBackupManager>,
    graph: &Arc<StateBackupManager>,
    limiter: Arc<dyn claw_api::storage_budget::StorageLimiter>,
) -> Result<(Arc<File>, Arc<File>, bool), RuntimeServiceError> {
    for _ in 0..2 {
        let memory_guard = Arc::new(
            FileLock::for_database(memory.database_path(), LockKind::Lifecycle)
                .map_err(RuntimeServiceError::Memory)?
                .shared()
                .await
                .map_err(RuntimeServiceError::Memory)?,
        );
        let graph_guard = Arc::new(
            FileLock::for_database(graph.database_path(), LockKind::Lifecycle)
                .map_err(RuntimeServiceError::Checkpoint)?
                .shared()
                .await
                .map_err(RuntimeServiceError::Checkpoint)?,
        );
        verify_existing_memory_layout(
            memory.database_path(),
            graph.database_path(),
            memory.backup_directory(),
            Arc::clone(&memory_guard),
        )
        .await?;
        let pending = [memory, graph]
            .into_iter()
            .find_map(|manager| manager.check_recovery_reviews().err());
        let memory_health =
            inspect_live_database(memory.database_path(), Arc::clone(&memory_guard)).await?;
        let graph_health =
            inspect_live_database(graph.database_path(), Arc::clone(&graph_guard)).await?;
        if let Some(error) = pending {
            if memory_health == Some(true) && graph_health == Some(true) {
                tracing::warn!(%error, "reconciliation is pending; effects remain isolated");
                return Ok((memory_guard, graph_guard, true));
            }
            return Err(RuntimeServiceError::RecoveryRequired(format!(
                "reconciliation is pending and a live database is unavailable; use read-only storage diagnostics: {error}"
            )));
        }
        let memory_evidence = memory
            .has_recovery_evidence()
            .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
        let graph_evidence = graph
            .has_recovery_evidence()
            .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
        let memory_missing_with_graph_history = memory_health.is_none()
            && graph_health == Some(true)
            && graph_has_history(graph.database_path(), Arc::clone(&graph_guard)).await?;
        let graph_missing_with_memory_history = graph_health.is_none()
            && memory_health == Some(true)
            && memory_has_runtime_history(memory.database_path(), Arc::clone(&memory_guard))
                .await?;
        let needs_restore = memory_health == Some(false)
            || graph_health == Some(false)
            || (memory_health.is_none() && (memory_evidence || memory_missing_with_graph_history))
            || (graph_health.is_none() && (graph_evidence || graph_missing_with_memory_history));
        if !needs_restore {
            return Ok((memory_guard, graph_guard, false));
        }
        drop(graph_guard);
        drop(memory_guard);
        match StateBackupManager::restore_damaged_pair(Arc::clone(memory), Arc::clone(graph), Arc::clone(&limiter)).await {
            Ok(Some(report)) => {
                tracing::warn!(manifest = %report.manifest.display(), memory = %report.memory.restored_from.display(), graph = %report.graph.restored_from.display(), "paired recovery completed and requires reconciliation");
                continue;
            }
            Ok(None) => return Err(RuntimeServiceError::RecoveryRequired(
                "a live database is missing or damaged and no valid paired backup is available; use read-only storage diagnostics".to_string(),
            )),
            Err(error) => return Err(RuntimeServiceError::RecoveryRequired(format!("paired recovery failed: {error}"))),
        }
    }
    Err(RuntimeServiceError::RecoveryRequired(
        "paired recovery did not produce readable databases".to_string(),
    ))
}

async fn inspect_live_database(
    path: &Path,
    guard: Arc<File>,
) -> Result<Option<bool>, RuntimeServiceError> {
    use sqlx::Connection;
    if !path.try_exists()? {
        return Ok(None);
    }
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .busy_timeout(std::time::Duration::ZERO);
    let options =
        claw_memory::sqlite::with_sqlite_lifetime_guard(options, "__claw_database_lifetime", guard);
    let mut connection = match sqlx::SqliteConnection::connect_with(&options).await {
        Ok(connection) => connection,
        Err(error) if sqlite_damage(&error) => return Ok(Some(false)),
        Err(error) => {
            return Err(RuntimeServiceError::State(format!(
                "inspect {}: {error}",
                path.display()
            )));
        }
    };
    let result: Result<(String,), _> = sqlx::query_as("PRAGMA quick_check")
        .fetch_one(&mut connection)
        .await;
    connection
        .close()
        .await
        .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
    match result {
        Ok((status,)) => Ok(Some(status.eq_ignore_ascii_case("ok"))),
        Err(error) if sqlite_damage(&error) => Ok(Some(false)),
        Err(error) => Err(RuntimeServiceError::State(format!(
            "inspect {}: {error}",
            path.display()
        ))),
    }
}

async fn finish_offline_query<T>(
    reader: claw_memory::sqlite::OfflineMemoryReader,
    result: claw_api::Result<T>,
) -> Result<T, RuntimeServiceError> {
    match (result, reader.close().await) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), Ok(())) | (Ok(_), Err(error)) => Err(RuntimeServiceError::Memory(error)),
        (Err(error), Err(close)) => Err(RuntimeServiceError::State(format!(
            "read-only memory query failed: {error}; close failed: {close}"
        ))),
    }
}

async fn persisted_memory_layout(
    connection: &mut sqlx::SqliteConnection,
) -> Result<(bool, Option<(String, String)>), RuntimeServiceError> {
    let exists: Result<(i64,), _> = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='runtime_storage_layout')",
    )
    .fetch_one(&mut *connection)
    .await;
    let (exists,) = match exists {
        Ok(value) => value,
        Err(error) if sqlite_damage(&error) => return Ok((false, None)),
        Err(error) => {
            return Err(RuntimeServiceError::State(format!(
                "inspect memory layout: {error}"
            )));
        }
    };
    if exists == 0 {
        return Ok((false, None));
    }
    let layout = sqlx::query_as(
        "SELECT graph_database, memory_backups FROM runtime_storage_layout WHERE id=1",
    )
    .fetch_optional(&mut *connection)
    .await
    .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
    Ok((true, layout))
}

/// Cooperative runtime writers hold shared lifecycle locks. Only this offline
/// projection takes both existing locks exclusively; direct external SQL writers
/// that ignore those locks are outside this contract.
async fn offline_memory_reader(
    config: &Config,
) -> Result<claw_memory::sqlite::OfflineMemoryReader, RuntimeServiceError> {
    use sqlx::Connection;
    if !config.memory.backend.eq_ignore_ascii_case("sqlite")
        || config.memory.path.as_os_str().is_empty()
    {
        return Err(RuntimeServiceError::State(
            "read-only memory requires an existing sqlite store".into(),
        ));
    }
    let configured_memory = resolve_runtime_path(&config.memory.path)?;
    if !configured_memory.try_exists()? {
        return Err(RuntimeServiceError::Memory(claw_api::ClawError::NotFound(
            format!(
                "memory store is not initialized: {}",
                configured_memory.display()
            ),
        )));
    }
    let root = std::fs::canonicalize(resolve_runtime_path(&config.workspace.memory_dir)?)?;
    let memory_path = std::fs::canonicalize(resolve_runtime_path(&config.memory.path)?)?;
    let graph_path = std::fs::canonicalize(root.join("graph-checkpoints.db"))?;
    let memory_backups = std::fs::canonicalize(root.join("memory-backups"))?;
    let graph_backups = std::fs::canonicalize(root.join("backups"))?;
    if memory_path == graph_path
        || memory_path.starts_with(&memory_backups)
        || memory_path.starts_with(&graph_backups)
    {
        return Err(RuntimeServiceError::State(
            "invalid read-only memory/graph layout".into(),
        ));
    }
    let memory_lock = FileLock::for_database(&memory_path, LockKind::Lifecycle)
        .map_err(RuntimeServiceError::Memory)?;
    let graph_lock = FileLock::for_database(&graph_path, LockKind::Lifecycle)
        .map_err(RuntimeServiceError::Checkpoint)?;
    let memory_lock = memory_lock
        .try_exclusive_existing()
        .await
        .map_err(RuntimeServiceError::Memory)?
        .ok_or_else(|| {
            RuntimeServiceError::Memory(claw_api::ClawError::Busy {
                scope: "offline_memory".into(),
                limit: 1,
                active: 1,
            })
        })?;
    let graph_lock = graph_lock
        .try_exclusive_existing()
        .await
        .map_err(RuntimeServiceError::Checkpoint)?
        .ok_or_else(|| {
            RuntimeServiceError::Memory(claw_api::ClawError::Busy {
                scope: "offline_memory".into(),
                limit: 1,
                active: 1,
            })
        })?;
    if std::fs::canonicalize(resolve_runtime_path(&config.workspace.memory_dir)?)? != root
        || std::fs::canonicalize(resolve_runtime_path(&config.memory.path)?)? != memory_path
        || std::fs::canonicalize(root.join("graph-checkpoints.db"))? != graph_path
        || std::fs::canonicalize(root.join("memory-backups"))? != memory_backups
        || std::fs::canonicalize(root.join("backups"))? != graph_backups
    {
        return Err(RuntimeServiceError::State(
            "read-only storage paths changed while locking".into(),
        ));
    }
    if root.join(".claw-migration-pending").try_exists()? {
        return Err(RuntimeServiceError::RecoveryRequired(
            "offline migration candidate is incomplete".into(),
        ));
    }
    for (database, backups) in [
        (&memory_path, &memory_backups),
        (&graph_path, &graph_backups),
    ] {
        StateBackupManager::new(database.clone(), backups.clone(), 3)
            .check_recovery_reviews()
            .map_err(|error| RuntimeServiceError::RecoveryRequired(error.to_string()))?;
        for suffix in ["-wal", "-shm", "-journal"] {
            if sqlite_sidecar_path(database, suffix).try_exists()? {
                return Err(RuntimeServiceError::State(format!(
                    "read-only offline store unavailable while {} exists",
                    sqlite_sidecar_path(database, suffix).display()
                )));
            }
        }
    }
    let memory_file = offline_database_file(&memory_path)?;
    let graph_file = offline_database_file(&graph_path)?;
    let guards = Arc::new((memory_lock, graph_lock, memory_file, graph_file));
    let options = |path: &Path| {
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(path)
            .read_only(true)
            .immutable(true)
            .busy_timeout(std::time::Duration::ZERO);
        claw_memory::sqlite::with_sqlite_lifetime_guard(
            options,
            "__claw_offline_reader_lifetime",
            Arc::clone(&guards),
        )
    };
    let mut graph = sqlx::SqliteConnection::connect_with(&options(&graph_path))
        .await
        .map_err(|error| RuntimeServiceError::State(format!("open offline graph: {error}")))?;
    let graph_result = async {
        offline_quick_check(&mut graph).await?;
        sqlx::query(
            "SELECT trace_id, data, phase, user_message_hash, updated_at FROM checkpoints LIMIT 0",
        )
        .fetch_all(&mut graph)
        .await
        .map_err(|error| RuntimeServiceError::State(format!("offline graph schema: {error}")))?;
        Ok::<_, RuntimeServiceError>(())
    }
    .await;
    let graph_close = graph.close().await;
    graph_result?;
    graph_close
        .map_err(|error| RuntimeServiceError::State(format!("close offline graph: {error}")))?;
    let mut connection = sqlx::SqliteConnection::connect_with(&options(&memory_path))
        .await
        .map_err(|error| RuntimeServiceError::State(format!("open offline memory: {error}")))?;
    let verified = async {
        sqlx::query("BEGIN")
            .execute(&mut connection)
            .await
            .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
        offline_quick_check(&mut connection).await?;
        let (_, layout) = persisted_memory_layout(&mut connection).await?;
        let expected = (
            graph_path.to_string_lossy().into_owned(),
            memory_backups.to_string_lossy().into_owned(),
        );
        if layout.as_ref() != Some(&expected) {
            return Err(RuntimeServiceError::State(
                "offline memory layout is missing or bound to another workspace".into(),
            ));
        }
        for query in [
            "SELECT id, content, metadata, timestamp FROM memories LIMIT 0",
            "SELECT rowid, content FROM memories_fts LIMIT 0",
        ] {
            sqlx::query(query)
                .fetch_all(&mut connection)
                .await
                .map_err(|error| {
                    RuntimeServiceError::State(format!("offline memory schema: {error}"))
                })?;
        }
        verify_offline_file(&memory_path, &guards.2)?;
        verify_offline_file(&graph_path, &guards.3)?;
        Ok::<_, RuntimeServiceError>(())
    }
    .await;
    match verified {
        Ok(()) => Ok(claw_memory::sqlite::OfflineMemoryReader::from_connection(
            connection,
        )),
        Err(error) => {
            let closed = connection.close().await;
            match closed {
                Ok(()) => Err(error),
                Err(close) => Err(RuntimeServiceError::State(format!(
                    "{error}; close offline memory: {close}"
                ))),
            }
        }
    }
}

fn offline_database_file(path: &Path) -> Result<File, RuntimeServiceError> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    // Keep the verified file identity stable on Windows without opening for writes.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1); // FILE_SHARE_READ; deny write/delete while held.
    }
    let file = options.open(path)?;
    verify_offline_file(path, &file)?;
    Ok(file)
}

fn verify_offline_file(path: &Path, file: &File) -> Result<(), RuntimeServiceError> {
    let handle = file.metadata()?;
    let current = std::fs::symlink_metadata(path)?;
    if !handle.is_file()
        || !current.is_file()
        || handle.len() != current.len()
        || handle.modified()? != current.modified()?
    {
        return Err(RuntimeServiceError::State(
            "offline database identity changed".into(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if handle.dev() != current.dev() || handle.ino() != current.ino() {
            return Err(RuntimeServiceError::State(
                "offline database identity changed".into(),
            ));
        }
    }
    Ok(())
}

async fn offline_quick_check(
    connection: &mut sqlx::SqliteConnection,
) -> Result<(), RuntimeServiceError> {
    let rows: Vec<(String,)> = sqlx::query_as("PRAGMA quick_check")
        .fetch_all(connection)
        .await
        .map_err(|error| {
            RuntimeServiceError::State(format!("offline database integrity: {error}"))
        })?;
    if rows.len() != 1 || !rows[0].0.eq_ignore_ascii_case("ok") {
        return Err(RuntimeServiceError::State(
            "offline database integrity check failed".into(),
        ));
    }
    Ok(())
}

async fn verify_existing_memory_layout(
    memory_path: &Path,
    graph_path: &Path,
    memory_backups: &Path,
    guard: Arc<File>,
) -> Result<(), RuntimeServiceError> {
    use sqlx::Connection;
    if !memory_path.try_exists()? {
        return Ok(());
    }
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(memory_path)
        .read_only(true)
        .busy_timeout(std::time::Duration::ZERO);
    let options =
        claw_memory::sqlite::with_sqlite_lifetime_guard(options, "__claw_database_lifetime", guard);
    let mut connection = match sqlx::SqliteConnection::connect_with(&options).await {
        Ok(connection) => connection,
        Err(error) if sqlite_damage(&error) => return Ok(()),
        Err(error) => {
            return Err(RuntimeServiceError::State(format!(
                "inspect memory layout: {error}"
            )));
        }
    };
    let result = async {
        let (table_exists, layout) = persisted_memory_layout(&mut connection).await?;
        if table_exists {
            let graph = graph_path
                .to_str()
                .ok_or_else(|| RuntimeServiceError::State("graph path is not UTF-8".to_string()))?;
            let backups = memory_backups
                .to_str()
                .ok_or_else(|| RuntimeServiceError::State("backup path is not UTF-8".to_string()))?;
            if layout
                .as_ref()
                .is_some_and(|(old_graph, old_backups)| old_graph != graph || old_backups != backups)
            {
                return Err(RuntimeServiceError::State("memory.path is already bound to a different workspace.memory_dir; use the original workspace or a separate memory database".to_string()));
            }
        }
        Ok(())
    }
    .await;
    // Recovery may upgrade this shared lifecycle lock immediately after the probe.
    connection
        .close()
        .await
        .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
    result
}

fn sqlite_damage(error: &sqlx::Error) -> bool {
    let message = error.to_string().to_ascii_lowercase();
    message.contains("not a database") || message.contains("database disk image is malformed")
}

async fn graph_has_history(path: &Path, guard: Arc<File>) -> Result<bool, RuntimeServiceError> {
    use sqlx::Connection;
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .read_only(true);
    let options =
        claw_memory::sqlite::with_sqlite_lifetime_guard(options, "__claw_database_lifetime", guard);
    let mut connection = sqlx::SqliteConnection::connect_with(&options)
        .await
        .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
    for (table, query) in [
        ("graph_runs", "SELECT EXISTS(SELECT 1 FROM graph_runs)"),
        ("tool_actions", "SELECT EXISTS(SELECT 1 FROM tool_actions)"),
        ("checkpoints", "SELECT EXISTS(SELECT 1 FROM checkpoints)"),
    ] {
        let (exists,): (i64,) = sqlx::query_as(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
        )
        .bind(table)
        .fetch_one(&mut connection)
        .await
        .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
        if exists != 0 {
            let (history,): (i64,) = sqlx::query_as(sqlx::AssertSqlSafe(query))
                .fetch_one(&mut connection)
                .await
                .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
            if history != 0 {
                connection
                    .close()
                    .await
                    .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
                return Ok(true);
            }
        }
    }
    connection
        .close()
        .await
        .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
    Ok(false)
}

async fn memory_has_runtime_history(
    path: &Path,
    guard: Arc<File>,
) -> Result<bool, RuntimeServiceError> {
    use sqlx::Connection;
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .read_only(true);
    let options =
        claw_memory::sqlite::with_sqlite_lifetime_guard(options, "__claw_database_lifetime", guard);
    let mut connection = sqlx::SqliteConnection::connect_with(&options)
        .await
        .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
    let (layout,): (i64,) = sqlx::query_as("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='runtime_storage_layout')")
        .fetch_one(&mut connection).await.map_err(|error| RuntimeServiceError::State(error.to_string()))?;
    let (tracked,): (i64,) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('runtime_requests') WHERE name='graph_gc')",
    )
    .fetch_one(&mut connection)
    .await
    .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
    let mut has_history = layout != 0;
    if tracked != 0 {
        let (requests,): (i64,) = sqlx::query_as(
            "SELECT EXISTS(SELECT 1 FROM runtime_requests WHERE graph_gc IS NOT NULL)",
        )
        .fetch_one(&mut connection)
        .await
        .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
        has_history |= requests != 0;
    }
    connection
        .close()
        .await
        .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
    Ok(has_history)
}

async fn restore_startup_quarantine(
    kernel: &ExecutionKernel,
    sessions: &SessionManager,
    store: &SqliteCheckpointStore,
    graph_runner: &GraphRunner,
) -> Result<(), claw_api::ClawError> {
    let _operation =
        store
            .try_collection_lock()
            .await?
            .ok_or_else(|| claw_api::ClawError::Busy {
                scope: "startup_recovery".to_string(),
                limit: 1,
                active: 1,
            })?;
    let mut cursor: Option<(String, String)> = None;
    for index in 0..4096 {
        let page = store
            .pending_action_page(
                cursor
                    .as_ref()
                    .map(|(run, action)| (run.as_str(), action.as_str())),
                16,
                1024 * 1024,
            )
            .await?;
        for (graph, action) in page.records {
            if action.phase == crate::ToolActionPhase::AwaitingChild
                && graph.state.action.name == crate::skill_run::SKILL_RUN_TOOL
                && kernel.tool_registration_source(&graph.state.action.name) == Some("builtin")
                && graph.status == crate::RunStatus::Waiting
                && graph.current_node == crate::NodeId::AwaitConfirmation
                && !graph.collected
                && let (Some(owner), Some(snapshot), Some(crate::Interrupt::Child(interruption))) = (
                    &graph.owner,
                    graph.state.snapshot_fingerprint.as_deref(),
                    &graph.interrupt,
                )
                && graph.thread_id == owner.trace_id
                && action
                    .error
                    .as_ref()
                    .and_then(|error| error.interruption.as_deref())
                    == Some(interruption)
                && let Some(record) = sessions
                    .get_request(&owner.namespace, &owner.thread_id, &owner.request_id)
                    .await?
                && record.trace_id == owner.trace_id
                && record.snapshot_fingerprint == snapshot
                && matches!(
                    record.lifecycle_state,
                    claw_api::RunLifecycleState::WaitingConfirmation
                        | claw_api::RunLifecycleState::RecoveryRequired
                )
                && let Some(saved_budget) = record.budget
                && let Ok(budget) = claw_api::TaskBudget::from_checkpoint(
                    saved_budget,
                    std::time::Instant::now(),
                    chrono::Utc::now(),
                )
                && graph_runner
                    .child_checkpoint(&graph, interruption, &budget)
                    .await
                    .is_ok()
            {
                // The dispatcher settled; the original child remains independently recoverable.
                continue;
            }
            let request = crate::graph::request_for_checkpoint(&graph);
            let quarantine = kernel.restore_resource_quarantine(
                &graph.run_id,
                &request,
                action.recovery.as_ref(),
            );
            match (&graph.owner, graph.state.snapshot_fingerprint.as_deref()) {
                (Some(owner), Some(snapshot)) if graph.thread_id == owner.trace_id => {
                    let record = sessions
                        .get_request(&owner.namespace, &owner.thread_id, &owner.request_id)
                        .await?;
                    match record {
                        Some(record)
                            if record.trace_id == owner.trace_id
                                && record.snapshot_fingerprint == snapshot =>
                        {
                            if !record.lifecycle_state.is_terminal() {
                                let summary = claw_api::ActionSummary {
                                    run_id: graph.run_id.clone(),
                                    action_id: action.action_id.clone(),
                                    tool_name: action.tool_name.clone(),
                                    reason: format!(
                                        "action was {:?} at interruption (read_only={}, idempotent={}, external_side_effect={})",
                                        action.phase,
                                        action.semantics.read_only,
                                        action.semantics.idempotent,
                                        action.semantics.external_side_effect,
                                    ),
                                };
                                sessions
                                    .restore_request_recovery(owner, snapshot, Some(&summary), None)
                                    .await?;
                            }
                        }
                        _ => {
                            kernel.restore_global_effect_quarantine();
                            tracing::warn!(run_id = %graph.run_id, "interrupted graph has no matching durable request");
                        }
                    }
                }
                _ => {
                    kernel.restore_global_effect_quarantine();
                    tracing::warn!(run_id = %graph.run_id, "interrupted graph has no trusted request identity");
                }
            }
            quarantine?;
        }
        if !page.has_more {
            break;
        }
        cursor = Some(page.next_cursor.ok_or_else(|| {
            claw_api::ClawError::Serialization("missing action recovery cursor".to_string())
        })?);
        if index == 4095 {
            return Err(claw_api::ClawError::ResourceLimit(
                "too many action recovery pages".to_string(),
            ));
        }
    }
    let mut cursor: Option<String> = None;
    for index in 0..4096 {
        let page = sessions
            .tool_recovery_page(cursor.as_deref(), 64, 1024 * 1024)
            .await?;
        for checkpoint in page.records {
            kernel.restore_tool_recovery(&checkpoint)?;
        }
        if !page.has_more {
            return Ok(());
        }
        cursor = Some(page.next_cursor.ok_or_else(|| {
            claw_api::ClawError::Serialization("missing tool recovery cursor".to_string())
        })?);
        if index == 4095 {
            return Err(claw_api::ClawError::ResourceLimit(
                "too many tool recovery pages".to_string(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
async fn guard_database_before_open(
    backup_manager: &StateBackupManager,
    operation_lock: &FileLock,
    graph_database: Option<&str>,
) -> Result<File, RuntimeServiceError> {
    let path = backup_manager.database_path();
    let lifecycle = FileLock::for_database(path, LockKind::Lifecycle)
        .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
    let mut guard = lifecycle
        .shared()
        .await
        .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
    backup_manager
        .check_recovery_reviews()
        .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
    if !path.try_exists()?
        && backup_manager
            .has_recovery_evidence()
            .map_err(|error| RuntimeServiceError::State(error.to_string()))?
    {
        drop(guard);
        if !recover_database(backup_manager, operation_lock, graph_database).await? {
            return Err(RuntimeServiceError::State(format!(
                "database {} is missing and recovery evidence exists, but no valid backup is available",
                path.display()
            )));
        }
        guard = lifecycle
            .shared()
            .await
            .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
        if !path.try_exists()? {
            return Err(RuntimeServiceError::State(format!(
                "database {} is still missing after recovery",
                path.display()
            )));
        }
    }
    Ok(guard)
}

#[cfg(test)]
async fn open_sqlite_memory(
    database_path: &Path,
    pool_size: u32,
    max_entries: usize,
    backup_manager: &StateBackupManager,
    operation_lock: &FileLock,
    graph_database: &str,
) -> Result<(SqliteMemory, File), RuntimeServiceError> {
    let lifecycle = FileLock::for_database(database_path, LockKind::Lifecycle)
        .map_err(RuntimeServiceError::Memory)?;
    let mut guard =
        guard_database_before_open(backup_manager, operation_lock, Some(graph_database)).await?;
    let memory = match SqliteMemory::open(database_path, pool_size).await {
        Ok(memory) => memory,
        Err(open_error) => {
            drop(guard);
            if !recover_database(backup_manager, operation_lock, Some(graph_database)).await? {
                return Err(RuntimeServiceError::State(format!(
                    "long-term memory open failed: {open_error}; no valid backup is available"
                )));
            }
            guard = lifecycle
                .shared()
                .await
                .map_err(RuntimeServiceError::Memory)?;
            SqliteMemory::open(database_path, pool_size)
                .await
                .map_err(RuntimeServiceError::Memory)?
        }
    }
    .with_max_entries(max_entries);

    if let Err(integrity_error) = memory.quick_check().await {
        memory.close().await;
        drop(memory);
        drop(guard);
        if !recover_database(backup_manager, operation_lock, Some(graph_database)).await? {
            return Err(RuntimeServiceError::State(format!(
                "{integrity_error}; no valid long-term memory backup is available"
            )));
        }
        let guard = lifecycle
            .shared()
            .await
            .map_err(RuntimeServiceError::Memory)?;
        let restored = SqliteMemory::open(database_path, pool_size)
            .await
            .map_err(RuntimeServiceError::Memory)?
            .with_max_entries(max_entries);
        restored
            .quick_check()
            .await
            .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
        return Ok((restored, guard));
    }
    Ok((memory, guard))
}

#[cfg(test)]
async fn recover_database(
    backup_manager: &StateBackupManager,
    operation_lock: &FileLock,
    graph_database: Option<&str>,
) -> Result<bool, RuntimeServiceError> {
    use sqlx::Connection;

    let path = backup_manager.database_path();
    let lifecycle = FileLock::for_database(path, LockKind::Lifecycle)
        .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
    let Some(_lifecycle) = lifecycle
        .try_exclusive()
        .await
        .map_err(|error| RuntimeServiceError::State(error.to_string()))?
    else {
        return Err(RuntimeServiceError::State(format!(
            "database recovery busy: {} has open runtime pools",
            path.display()
        )));
    };
    let Some(_operation) = operation_lock
        .try_exclusive()
        .await
        .map_err(|error| RuntimeServiceError::State(error.to_string()))?
    else {
        return Err(RuntimeServiceError::State(format!(
            "database recovery busy: graph operations are active for {}",
            path.display()
        )));
    };

    backup_manager
        .check_recovery_reviews()
        .map_err(|error| RuntimeServiceError::State(error.to_string()))?;

    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .read_only(true);
    if let Ok(mut connection) = sqlx::SqliteConnection::connect_with(&options).await {
        let checked: Result<Vec<(String,)>, _> = sqlx::query_as("PRAGMA quick_check")
            .fetch_all(&mut connection)
            .await;
        let closed = connection.close().await;
        if closed.is_ok()
            && checked.is_ok_and(|rows| rows.len() == 1 && rows[0].0.eq_ignore_ascii_case("ok"))
        {
            return Ok(true);
        }
    }
    if let Some(graph_database) = graph_database {
        backup_manager
            .verify_memory_restore_layout(graph_database)
            .await
            .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
    }
    match backup_manager
        .restore_latest()
        .map_err(|error| RuntimeServiceError::State(error.to_string()))?
    {
        Some(_) => Err(RuntimeServiceError::State(format!(
            "database {} restored; manual reconciliation is required before runtime startup",
            path.display()
        ))),
        None => Ok(false),
    }
}

#[cfg(test)]
mod checkpoint_space_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_tool_catalog_preserves_builtins_and_skill_run_without_files() {
        let root = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.workspace.root = root.path().to_path_buf();
        config.workspace.memory_dir = root.path().join("missing-state");
        config.workspace.logs_dir = root.path().join("missing-logs");
        config.memory.path = root.path().join("missing.db");
        for profile in [RuntimeProfile::PcAgent, RuntimeProfile::EmbeddedAgent] {
            let (registry, _) =
                default_registry_for_workspace(profile.tool_profile(), root.path().to_path_buf());
            let builtins = registry.descriptors();
            let catalog = RuntimeServices::tool_catalog_read_only(&config, profile).unwrap();
            assert_eq!(catalog.len(), builtins.len() + 1);
            for expected in builtins {
                let actual = catalog
                    .iter()
                    .find(|tool| tool.name == expected.name)
                    .unwrap();
                assert_eq!(actual.description, expected.description);
                assert_eq!(actual.parameters, expected.parameters);
                assert_eq!(actual.category, expected.category);
                assert_eq!(actual.requires_confirmation, expected.requires_confirmation);
                assert_eq!(actual.source, expected.source);
                assert_eq!(actual.required_capabilities, expected.required_capabilities);
                assert_eq!(actual.semantics, expected.semantics);
            }
            assert!(catalog.iter().any(|tool| tool.name == "skill_run"));
            assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn read_only_tool_catalog_rejects_missing_required_skill_without_files() {
        let root = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.workspace.root = root.path().to_path_buf();
        config.extensions.skills = vec![claw_config::SkillSourceConfig {
            path: root.path().join("missing-skill"),
            required: true,
            timeout_ms: None,
        }];
        let error =
            RuntimeServices::tool_catalog_read_only(&config, RuntimeProfile::PcAgent).unwrap_err();
        assert!(matches!(error, RuntimeServiceError::Extension(_)));
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[cfg(all(feature = "robot", unix))]
    async fn microduck_test_facade(
        config: &Config,
        services: Arc<RuntimeServices>,
    ) -> Arc<crate::RuntimeFacade> {
        struct NoModel;
        #[async_trait::async_trait]
        impl claw_api::Provider for NoModel {
            fn name(&self) -> &'static str {
                "motion-assembly-no-model"
            }
            async fn is_available(&self) -> bool {
                true
            }
            async fn chat(
                &self,
                _: &claw_api::ChatRequest,
            ) -> claw_api::Result<claw_api::Response> {
                Err(claw_api::ClawError::Provider(
                    "explicit stop must not call a model".into(),
                ))
            }
            async fn stream_chat(
                &self,
                _: &claw_api::ChatRequest,
            ) -> claw_api::Result<
                Box<
                    dyn futures::Stream<Item = claw_api::Result<claw_api::StreamChunk>>
                        + Send
                        + Unpin,
                >,
            > {
                Err(claw_api::ClawError::Provider(
                    "explicit stop must not stream a model".into(),
                ))
            }
            async fn warmup(&self) -> claw_api::Result<()> {
                Ok(())
            }
            async fn models(&self) -> claw_api::Result<Vec<String>> {
                Ok(Vec::new())
            }
        }
        services
            .session_manager()
            .ensure_session("motion-thread", "Motion contract")
            .await
            .unwrap();
        let provider: Arc<dyn claw_api::Provider> = Arc::new(NoModel);
        let factory = provider.clone();
        let controller = Arc::new(
            crate::RuntimeController::new(
                config.workspace.root.join("config.toml"),
                config.clone(),
                provider,
                services.runtime_bindings(),
                Arc::new(move |_| Ok(factory.clone())),
            )
            .unwrap(),
        );
        let facade = crate::RuntimeFacade::new(controller, services);
        facade.initialize().await.unwrap();
        facade
    }

    #[cfg(all(feature = "robot", unix))]
    #[tokio::test]
    async fn start_with_microduck_motion_rejects_invalid_sockets() {
        let root = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.workspace.root = root.path().to_path_buf();
        config.workspace.memory_dir = root.path().join("runtime");
        config.workspace.logs_dir = root.path().join("logs");
        config.workspace.temp_dir = root.path().join("tmp");
        config.memory.path = root.path().join("memory.db");
        let existing = root.path().join("existing.sock");
        std::fs::write(&existing, b"").unwrap();
        let missing = RuntimeServices::start_with_microduck_motion(
            &config,
            RuntimeProfile::PcAgent,
            root.path().join("missing.sock"),
            existing.clone(),
        )
        .await;
        assert!(
            matches!(missing, Err(RuntimeServiceError::State(message)) if message.contains("cannot resolve Microduck socket"))
        );
        let missing_agent = RuntimeServices::start_with_microduck_motion(
            &config,
            RuntimeProfile::PcAgent,
            existing.clone(),
            root.path().join("missing-agent.sock"),
        )
        .await;
        assert!(
            matches!(missing_agent, Err(RuntimeServiceError::State(message)) if message.contains("cannot resolve Microduck socket"))
        );
        let relative = RuntimeServices::start_with_microduck_motion(
            &config,
            RuntimeProfile::PcAgent,
            std::path::PathBuf::from("relative.sock"),
            existing.clone(),
        )
        .await;
        assert!(
            matches!(relative, Err(RuntimeServiceError::State(message)) if message.contains("must be absolute"))
        );
        // The official daemon refuses identical operator and agent paths
        // (robotd/src/main.rs:1183-1186); the assembly mirrors that guard.
        let identical = RuntimeServices::start_with_microduck_motion(
            &config,
            RuntimeProfile::PcAgent,
            existing.clone(),
            existing,
        )
        .await;
        assert!(
            matches!(identical, Err(RuntimeServiceError::State(message)) if message.contains("must be distinct"))
        );
    }

    #[cfg(all(feature = "robot", unix))]
    #[tokio::test]
    async fn microduck_motion_registers_tool_and_grants_motion_capability() {
        use claw_api::ExecutionState;
        use claw_api::microduck::{MOTION_DEADLINE_HORIZON_MS, MOTION_TOOL};
        use serde_json::{Value, json};
        use std::time::Duration;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::UnixListener;

        let root = tempfile::tempdir().unwrap();
        let socket = root.path().join("robotd.sock");
        let health_listener = UnixListener::bind(&socket).unwrap();
        let agent_socket = root.path().join("robotd-agent.sock");
        let agent_listener = UnixListener::bind(&agent_socket).unwrap();
        let mut config = Config::default();
        config.workspace.root = root.path().to_path_buf();
        config.workspace.memory_dir = root.path().join("runtime");
        config.workspace.logs_dir = root.path().join("logs");
        config.workspace.temp_dir = root.path().join("tmp");
        config.memory.path = root.path().join("memory.db");
        let baseline = RuntimeServices::start(&config, RuntimeProfile::PcAgent)
            .await
            .unwrap();
        let baseline_names: std::collections::BTreeSet<_> =
            baseline.kernel().tool_names().into_iter().collect();
        baseline.shutdown().await.unwrap();
        let services = Arc::new(
            RuntimeServices::start_with_microduck_motion(
                &config,
                RuntimeProfile::PcAgent,
                socket.clone(),
                agent_socket.clone(),
            )
            .await
            .unwrap(),
        );
        let newly_registered: Vec<String> = services
            .kernel()
            .tool_names()
            .into_iter()
            .filter(|name| !baseline_names.contains(name))
            .collect();
        assert!(newly_registered.contains(&"microduck_health".to_string()));
        assert!(newly_registered.contains(&MOTION_TOOL.to_string()));
        let motion_tool = services.kernel().get_tool(MOTION_TOOL).unwrap();
        assert!(motion_tool.physical_resource().is_some());
        assert_eq!(
            motion_tool.physical_resource(),
            services
                .kernel()
                .get_tool("microduck_health")
                .unwrap()
                .physical_resource()
        );
        assert_eq!(
            motion_tool.required_capabilities(),
            ["device-read", "device-write"]
        );
        assert!(
            motion_tool
                .semantics_for(&json!({"action": "move"}))
                .external_side_effect
        );
        assert!(
            motion_tool
                .semantics_for(&json!({"action": "observe"}))
                .read_only
        );

        // Prove the motion capability grant end to end with the low-risk
        // stop action: it requires device-write, so a health-only runtime
        // would deny it before any socket contact. The stop traffic must
        // reach the agent socket only.
        let facade = microduck_test_facade(&config, services.clone()).await;
        let mut fake = tokio::spawn(async move {
            let (stream, _) = agent_listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            for (method, result) in [
                (
                    "agent.observe",
                    json!({"session": "fake", "observation": 4, "captured_ms": 1_000}),
                ),
                (
                    "agent.acquire",
                    json!({"session": "fake", "lease": "fake-lease", "expires_ms": 1_500}),
                ),
            ] {
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["method"], method);
                let response = json!({"jsonrpc":"2.0", "id":request["id"], "result":result});
                stream
                    .get_mut()
                    .write_all(format!("{response}\n").as_bytes())
                    .await
                    .unwrap();
            }
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], "agent.stop");
            assert_eq!(request["params"]["action_id"], "kernel-stop");
            assert_eq!(
                request["params"]["deadline_ms"],
                1_000 + MOTION_DEADLINE_HORIZON_MS
            );
            let response = json!({"jsonrpc":"2.0","id":request["id"],"result":{"action_id":"kernel-stop","accepted":true}});
            stream
                .get_mut()
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], "agent.observe");
            let response = json!({"jsonrpc":"2.0","id":request["id"],"result":{"session":"fake","observation":8,"captured_ms":1_010,"state":{"move":{"requested":[0,0,0],"applied":[0,0,0]}}}});
            stream
                .get_mut()
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
            let mut line = String::new();
            assert_eq!(stream.read_line(&mut line).await.unwrap(), 0);
        });
        let accepted = facade
            .start_tool(
                claw_api::CommandRequest {
                    thread_id: "motion-thread".into(),
                    request_id: "motion-assembly-stop".into(),
                    user_message: "stop the microduck".into(),
                    snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
                    agent_id: None,
                    input_parts: Vec::new(),
                    skill_invocations: None,
                },
                claw_api::ToolCall {
                    id: "kernel-stop".into(),
                    function: claw_api::FunctionCall {
                        name: MOTION_TOOL.into(),
                        arguments: json!({"action":"stop"}).to_string(),
                    },
                },
            )
            .await
            .unwrap();
        let outcome = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let state = facade
                    .get_run_snapshot(&accepted.run_id)
                    .await
                    .unwrap()
                    .state;
                if state.is_terminal() || state == claw_api::RunLifecycleState::RecoveryRequired {
                    return facade.tool_outcome(&accepted.run_id).await.unwrap();
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
        if !matches!(&outcome, Ok(GraphOutcome::Completed(result)) if result.state == ExecutionState::Succeeded)
        {
            fake.abort();
            let _ = fake.await;
            facade.shutdown().await.unwrap();
            panic!("motion dispatch failed before fake protocol completed: {outcome:?}");
        }
        let GraphOutcome::Completed(result) = outcome.unwrap() else {
            unreachable!()
        };
        match tokio::time::timeout(Duration::from_secs(10), &mut fake).await {
            Ok(joined) => joined.unwrap(),
            Err(error) => {
                fake.abort();
                let _ = fake.await;
                panic!("fake protocol did not finish: {error}");
            }
        }
        assert_eq!(result.state, ExecutionState::Succeeded);
        let output = result.output.structured_value().unwrap();
        assert_eq!(output["request_status"], "accepted");
        assert_eq!(output["application_status"], "velocity_intent_cleared");
        // The agent-only exchange must leave the health socket untouched.
        assert!(
            tokio::time::timeout(Duration::from_millis(25), health_listener.accept())
                .await
                .is_err()
        );
        facade.shutdown().await.unwrap();
    }

    #[cfg(all(feature = "robot", unix))]
    #[tokio::test]
    async fn microduck_health_and_motion_tools_use_distinct_sockets() {
        use claw_api::microduck::{HEALTH_TOOL, MOTION_TOOL};
        use claw_api::{ExecutionRequest, ExecutionState};
        use serde_json::{Value, json};
        use std::time::Duration;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::UnixListener;

        let root = tempfile::tempdir().unwrap();
        let socket = root.path().join("robotd.sock");
        let health_listener = Arc::new(tokio::sync::Mutex::new(
            UnixListener::bind(&socket).unwrap(),
        ));
        let agent_socket = root.path().join("robotd-agent.sock");
        let agent_listener = UnixListener::bind(&agent_socket).unwrap();
        let mut config = Config::default();
        config.workspace.root = root.path().to_path_buf();
        config.workspace.memory_dir = root.path().join("runtime");
        config.workspace.logs_dir = root.path().join("logs");
        config.workspace.temp_dir = root.path().join("tmp");
        config.memory.path = root.path().join("memory.db");
        let services = Arc::new(
            RuntimeServices::start_with_microduck_motion(
                &config,
                RuntimeProfile::PcAgent,
                socket.clone(),
                agent_socket.clone(),
            )
            .await
            .unwrap(),
        );

        let facade = microduck_test_facade(&config, services.clone()).await;

        // Health traffic must reach the operator socket and never the agent
        // socket.
        let health_fake_listener = Arc::clone(&health_listener);
        let health_fake = tokio::spawn(async move {
            let (stream, _) = health_fake_listener.lock().await.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(
                request,
                json!({"jsonrpc": "2.0", "id": 1, "method": "robot.health"})
            );
            let response = json!({"jsonrpc":"2.0","id":1,"result":{"healthy":true}});
            stream
                .get_mut()
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
        });
        let health_request = ExecutionRequest::new(
            "trace",
            "read health",
            Action::new(
                "kernel-health",
                ActionKind::Custom(HEALTH_TOOL.into()),
                HEALTH_TOOL,
                json!({}),
            ),
        );
        let health_result = services.kernel().dispatch(health_request).await;
        health_fake.await.unwrap();
        assert_eq!(health_result.state, ExecutionState::Succeeded);
        let health = health_result.output.structured_value().unwrap();
        assert_eq!(health["healthy"], true);
        assert!(
            tokio::time::timeout(Duration::from_millis(25), agent_listener.accept())
                .await
                .is_err()
        );

        // Motion traffic must reach the agent socket and never the operator
        // socket.
        let mut motion_fake = tokio::spawn(async move {
            let (stream, _) = agent_listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            for (method, result) in [
                (
                    "agent.observe",
                    json!({"session": "fake", "observation": 1, "captured_ms": 500}),
                ),
                (
                    "agent.acquire",
                    json!({"session": "fake", "lease": "fake-lease", "expires_ms": 1_000}),
                ),
            ] {
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["method"], method);
                let response = json!({"jsonrpc":"2.0", "id":request["id"], "result":result});
                stream
                    .get_mut()
                    .write_all(format!("{response}\n").as_bytes())
                    .await
                    .unwrap();
            }
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], "agent.stop");
            let response = json!({"jsonrpc":"2.0","id":request["id"],"result":{"action_id":"kernel-stop","accepted":true}});
            stream
                .get_mut()
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], "agent.observe");
            let response = json!({"jsonrpc":"2.0","id":request["id"],"result":{"session":"fake","observation":8,"captured_ms":1_010,"state":{"move":{"requested":[0,0,0],"applied":[0,0,0]}}}});
            stream
                .get_mut()
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
            let mut line = String::new();
            assert_eq!(stream.read_line(&mut line).await.unwrap(), 0);
        });
        let accepted = facade
            .start_tool(
                claw_api::CommandRequest {
                    thread_id: "motion-thread".into(),
                    request_id: "distinct-sockets-stop".into(),
                    user_message: "stop the microduck".into(),
                    snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
                    agent_id: None,
                    input_parts: Vec::new(),
                    skill_invocations: None,
                },
                claw_api::ToolCall {
                    id: "kernel-stop".into(),
                    function: claw_api::FunctionCall {
                        name: MOTION_TOOL.into(),
                        arguments: json!({"action":"stop"}).to_string(),
                    },
                },
            )
            .await
            .unwrap();
        let stop_result = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let state = facade
                    .get_run_snapshot(&accepted.run_id)
                    .await
                    .unwrap()
                    .state;
                if state.is_terminal() || state == claw_api::RunLifecycleState::RecoveryRequired {
                    return facade.tool_outcome(&accepted.run_id).await.unwrap();
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
        if !matches!(&stop_result, Ok(GraphOutcome::Completed(result)) if result.state == ExecutionState::Succeeded)
        {
            motion_fake.abort();
            let _ = motion_fake.await;
            facade.shutdown().await.unwrap();
            panic!("distinct-socket motion dispatch failed: {stop_result:?}");
        }
        match tokio::time::timeout(Duration::from_secs(10), &mut motion_fake).await {
            Ok(joined) => joined.unwrap(),
            Err(error) => {
                motion_fake.abort();
                let _ = motion_fake.await;
                panic!("distinct-socket fake did not finish: {error}");
            }
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(25), async {
                health_listener.lock().await.accept().await
            })
            .await
            .is_err()
        );
        facade.shutdown().await.unwrap();
    }

    #[cfg(all(feature = "robot", unix))]
    #[tokio::test]
    async fn microduck_motion_graph_persists_prepared_before_the_move_frame() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use crate::graph::CheckpointStore;
        use crate::{Interrupt, ToolActionPhase};
        use claw_api::microduck::{MOTION_DEADLINE_HORIZON_MS, MOTION_TOOL};
        use claw_microduck::motion::MicroduckMotionTool;
        use claw_tools::ToolRegistry;
        use serde_json::{Value, json};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::UnixListener;

        const RUN_ID: &str = "microduck-motion-graph-run";
        const ACTION_ID: &str = "microduck-motion-move";

        let temp = tempfile::tempdir().unwrap();
        // The motion tool speaks to the dedicated agent socket; this fake
        // listener plays that role.
        let socket = temp.path().join("robotd-agent.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let database_url = format!(
            "sqlite://{}?mode=rwc",
            temp.path().join("graph.db").display()
        );
        let store = Arc::new(SqliteCheckpointStore::new(&database_url).await.unwrap());
        let moves = Arc::new(AtomicUsize::new(0));
        let fake_store = Arc::clone(&store);
        let fake_moves = Arc::clone(&moves);
        let fake = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            for (method, result) in [
                (
                    "agent.observe",
                    json!({"session": "fake", "observation": 4, "captured_ms": 1_000}),
                ),
                (
                    "agent.acquire",
                    json!({"session": "fake", "lease": "fake-lease", "expires_ms": 1_500}),
                ),
            ] {
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["method"], method);
                let response = json!({"jsonrpc":"2.0", "id":request["id"], "result":result});
                stream
                    .get_mut()
                    .write_all(format!("{response}\n").as_bytes())
                    .await
                    .unwrap();
            }
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], "agent.move");
            assert_eq!(request["params"]["action_id"], ACTION_ID);
            assert_eq!(request["params"]["observation"], 4);
            assert_eq!(
                request["params"]["deadline_ms"],
                1_000 + MOTION_DEADLINE_HORIZON_MS
            );
            assert_eq!(
                fake_store
                    .load_action(RUN_ID, ACTION_ID)
                    .await
                    .unwrap()
                    .unwrap()
                    .phase,
                ToolActionPhase::Prepared
            );
            fake_moves.fetch_add(1, Ordering::SeqCst);
            // Drop without replying: the acknowledgment is lost, so the
            // action stays uncertain and must never be replayed.
        });

        let registry = ToolRegistry::with_tools(vec![Arc::new(MicroduckMotionTool::new(socket))]);
        let policy = PolicyGate::default().with_capabilities(["device-write"]);
        let runner = GraphRunner::new(
            Arc::new(ExecutionKernel::new(registry, policy)),
            Arc::clone(&store) as Arc<dyn CheckpointStore>,
        );
        let command = |run_id: &'static str| GraphCommand::Start {
            run_id: run_id.into(),
            thread_id: "thread".into(),
            goal: "queue one bounded motion".into(),
            action: Action::new(
                ACTION_ID,
                ActionKind::Custom(MOTION_TOOL.into()),
                MOTION_TOOL,
                json!({"action": "move", "vx": 0.01, "vy": 0.0, "vyaw": 0.0}),
            ),
        };
        assert!(matches!(
            runner.command(command(RUN_ID)).await,
            GraphOutcome::Interrupted(Interrupt::Confirmation { .. })
        ));
        let outcome = runner
            .command(GraphCommand::Resume {
                run_id: RUN_ID.into(),
                approved: true,
            })
            .await;
        fake.await.unwrap();
        assert_eq!(moves.load(Ordering::SeqCst), 1);
        assert!(
            matches!(
                outcome,
                GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
            ),
            "{outcome:?}"
        );
        assert_eq!(
            store
                .load_action(RUN_ID, ACTION_ID)
                .await
                .unwrap()
                .unwrap()
                .phase,
            ToolActionPhase::Uncertain
        );

        // Reopening the same run must not resend the move frame.
        for outcome in [
            runner.command(command(RUN_ID)).await,
            runner
                .command(GraphCommand::Resume {
                    run_id: RUN_ID.into(),
                    approved: true,
                })
                .await,
        ] {
            assert!(
                matches!(
                    outcome,
                    GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
                ),
                "{outcome:?}"
            );
        }
        assert_eq!(moves.load(Ordering::SeqCst), 1);
        drop(runner);
        store.close().await;
    }

    #[tokio::test]
    async fn managed_memory_uses_real_ledger_and_reconnects_without_unaccounted_wal() {
        use claw_api::budget::{BudgetPhase, ResourceLimits, StorageLimits, TaskBudget};
        use claw_api::storage_budget::{RequestWalTail, StorageLimiter, WalDatabase};

        const MIB: u64 = 1024 * 1024;
        let root = tempfile::tempdir().unwrap();
        let memory_path = root.path().join("memory.db");
        let graph_path = root.path().join("graph.db");
        let memory_backups = root.path().join("memory-backups");
        let graph_backups = root.path().join("graph-backups");
        let logs = root.path().join("logs");
        for directory in [&memory_backups, &graph_backups, &logs] {
            std::fs::create_dir(directory).unwrap();
        }
        let limits = StorageLimits {
            memory_db_bytes: 8 * MIB,
            graph_db_bytes: 8 * MIB,
            wal_soft_bytes: 4 * MIB,
            wal_reserve_bytes: 4 * MIB,
            wal_per_database_soft_bytes: 2 * MIB,
            wal_per_database_hard_bytes: 4 * MIB,
            wal_transaction_growth_bytes: 256 * 1024,
            ..StorageLimits::default()
        };
        let storage = StorageBudget::new(
            root.path(),
            &memory_path,
            &graph_path,
            &memory_backups,
            &graph_backups,
            &logs,
            limits,
        )
        .unwrap();
        let limiter: Arc<dyn StorageLimiter> = storage.clone();
        let lifecycle = Arc::new(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(root.path().join("managed-memory.lifecycle.lock"))
                .unwrap(),
        );
        lifecycle.lock_shared().unwrap();
        let vfs = claw_memory::sqlite_vfs::WalVfsDatabase::register(
            &memory_path,
            WalDatabase::Memory,
            limits.wal_per_database_hard_bytes,
        )
        .unwrap();
        let memory = SqliteMemory::open_with_managed_storage(
            &memory_path,
            2,
            &limits,
            Arc::clone(&limiter),
            Arc::clone(&lifecycle),
            vfs.clone(),
        )
        .await
        .unwrap();
        assert!(memory.runtime_wal_vfs().is_some());
        assert_eq!(storage.status().await.unwrap().reservations, 0);

        let trace = "managed-ledger-trace";
        let tail = RequestWalTail {
            memory_bytes: 512 * 1024,
            graph_bytes: 0,
        };
        limiter.reserve_request_tail(trace, tail).await.unwrap();
        let budget = TaskBudget::new(
            ResourceLimits {
                storage: limits,
                ..ResourceLimits::default()
            },
            std::time::Instant::now(),
        )
        .unwrap();
        let work = budget.try_begin_work(BudgetPhase::Ordinary).unwrap();
        let id = memory
            .store_for_request(
                trace,
                "actual ledger and WAL receipt".to_string(),
                claw_api::MemoryMetadata {
                    source: "managed-ledger-test".to_string(),
                    timestamp: chrono::Utc::now(),
                    tags: vec!["offline-test".to_string()],
                    importance: 0.5,
                },
                Some(work),
            )
            .await
            .unwrap();
        assert_eq!(
            memory.get(&id).await.unwrap().unwrap().content,
            "actual ledger and WAL receipt"
        );
        let written = storage.status().await.unwrap();
        assert_eq!(written.reservations, 1);
        assert_eq!(written.reserved_bytes, tail.memory_bytes);
        assert!(written.memory_wal_bytes <= limits.wal_per_database_hard_bytes);
        limiter.release_request_tail(trace).await.unwrap();
        assert_eq!(storage.status().await.unwrap().reservations, 0);
        memory.close().await;
        drop(memory);

        let reopened = SqliteMemory::open_with_managed_storage(
            &memory_path,
            2,
            &limits,
            Arc::clone(&limiter),
            Arc::clone(&lifecycle),
            vfs,
        )
        .await
        .unwrap();
        assert!(reopened.get(&id).await.unwrap().is_some());
        let pool = reopened.runtime_shared_pool().await.unwrap();
        let main_before = std::fs::read(&memory_path).unwrap();
        let wal_path = memory_path.with_extension("db-wal");
        let journal_path = memory_path.with_extension("db-journal");
        let read_optional = |path: &Path| match std::fs::read(path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => panic!("read managed fixture {}: {error}", path.display()),
        };
        let wal_before = read_optional(&wal_path);
        let journal_before = read_optional(&journal_path);
        let mut first = pool.acquire().await.unwrap();
        let mut second = pool.acquire().await.unwrap();
        for connection in [&mut first, &mut second] {
            let page_size: i64 = sqlx::query_scalar("PRAGMA page_size")
                .fetch_one(&mut **connection)
                .await
                .unwrap();
            let max_pages: i64 = sqlx::query_scalar("PRAGMA max_page_count")
                .fetch_one(&mut **connection)
                .await
                .unwrap();
            assert_eq!(
                u64::try_from(max_pages).unwrap(),
                limits.memory_db_bytes / u64::try_from(page_size).unwrap()
            );
            let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memories")
                .fetch_one(&mut **connection)
                .await
                .unwrap();
            assert_eq!(count, 1);
        }
        assert_eq!(std::fs::read(&memory_path).unwrap(), main_before);
        assert_eq!(read_optional(&wal_path), wal_before);
        assert_eq!(read_optional(&journal_path), journal_before);
        assert_eq!(storage.status().await.unwrap().reservations, 0);
        drop(first);
        drop(second);
        drop(pool);
        reopened.close().await;
    }

    struct BlockingHealthProbe {
        started: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }

    #[async_trait::async_trait]
    impl claw_api::Tool for BlockingHealthProbe {
        fn name(&self) -> &str {
            "maintenance_blocking_probe"
        }

        fn description(&self) -> &str {
            "A health probe that remains active until the test releases it"
        }

        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }

        async fn execute(&self, _: serde_json::Value) -> claw_api::Result<String> {
            Err(claw_api::ClawError::Execution(
                "not used by this test".to_string(),
            ))
        }

        fn semantics(&self) -> claw_api::ToolSemantics {
            claw_api::ToolSemantics {
                read_only: true,
                idempotent: true,
                external_side_effect: false,
                ..Default::default()
            }
        }

        fn limits(&self) -> claw_api::ToolLimits {
            claw_api::ToolLimits {
                timeout_ms: 30,
                ..Default::default()
            }
        }

        fn health_probe_supported(&self) -> bool {
            true
        }

        async fn probe_health(&self) -> claw_api::Result<()> {
            self.started.notify_one();
            self.release.notified().await;
            Ok(())
        }
    }

    fn isolated_config(root: &Path) -> Config {
        let mut config = Config::default();
        config.workspace.root = root.to_path_buf();
        config.workspace.logs_dir = root.join("logs");
        config.workspace.memory_dir = root.join("runtime");
        config.workspace.temp_dir = root.join("tmp");
        config.memory.path = root.join("memory.sqlite3");
        config
    }

    fn offline_memory_fixture_snapshot(
        root: &Path,
    ) -> std::collections::BTreeMap<PathBuf, Option<Vec<u8>>> {
        let mut snapshot = std::collections::BTreeMap::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(directory) = pending.pop() {
            for entry in std::fs::read_dir(directory).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                let relative = path.strip_prefix(root).unwrap().to_path_buf();
                if entry.file_type().unwrap().is_dir() {
                    snapshot.insert(relative, None);
                    pending.push(path);
                } else {
                    snapshot.insert(relative, Some(std::fs::read(path).unwrap()));
                }
            }
        }
        snapshot
    }

    async fn assert_offline_memory_rejection_is_read_only(config: &Config, expected: &str) {
        let before = offline_memory_fixture_snapshot(&config.workspace.root);
        for error in [
            RuntimeServices::list_memories_read_only(config, 100)
                .await
                .unwrap_err(),
            RuntimeServices::search_memories_read_only(config, "", 0)
                .await
                .unwrap_err(),
        ] {
            assert!(
                error.to_string().contains(expected),
                "expected {expected:?}, got {error}"
            );
        }
        assert_eq!(
            offline_memory_fixture_snapshot(&config.workspace.root),
            before
        );
    }

    #[tokio::test]
    async fn timed_out_probe_keeps_maintenance_locked_until_work_finishes() {
        let root = tempfile::tempdir().unwrap();
        let config = isolated_config(root.path());
        let probe = Arc::new(BlockingHealthProbe {
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        });
        let first = Arc::new(
            RuntimeServices::start_with_tools(
                &config,
                RuntimeProfile::EmbeddedAgent,
                vec![probe.clone()],
            )
            .await
            .unwrap(),
        );
        let second = Arc::new(
            RuntimeServices::start(&config, RuntimeProfile::EmbeddedAgent)
                .await
                .unwrap(),
        );
        first
            .kernel()
            .restore_tool_recovery(&crate::ToolRecoveryCheckpoint {
                tool_name: "maintenance_blocking_probe".to_string(),
                isolated: true,
            })
            .unwrap();
        let running = {
            let first = Arc::clone(&first);
            tokio::spawn(async move { first.maintenance_once().await })
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), probe.started.notified())
            .await
            .expect("the health probe must start");
        let report = tokio::time::timeout(std::time::Duration::from_secs(5), running)
            .await
            .expect("the timed-out maintenance call must return")
            .unwrap()
            .unwrap();
        assert!(!report.busy);
        assert_eq!(report.probes_attempted, 1);
        let during_probe = second.maintenance_once().await.unwrap();

        let lock_path = config
            .workspace
            .memory_dir
            .join("graph-checkpoints.db.claw-maintenance.lock");
        let (released_tx, released_rx) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let result = (|| -> std::io::Result<()> {
                let file = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(lock_path)?;
                file.lock()?;
                drop(file);
                Ok(())
            })();
            let _ = released_tx.send(result);
        });
        probe.release.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(5), released_rx)
            .await
            .expect("the maintenance lock must be released after the probe exits")
            .unwrap()
            .unwrap();
        assert!(
            during_probe.busy,
            "maintenance must remain locked while the probe runs"
        );
        assert!(!second.maintenance_once().await.unwrap().busy);
        second.shutdown().await.unwrap();
        first.shutdown().await.unwrap();
    }

    #[test]
    fn read_only_startup_diagnostics_do_not_create_missing_data() {
        let root = tempfile::tempdir().unwrap();
        let config = isolated_config(root.path());
        let diagnostics = RuntimeServices::inspect_storage_read_only(&config).unwrap();
        assert!(diagnostics.memory_bytes.is_none());
        assert!(diagnostics.graph_bytes.is_none());
        assert!(!config.memory.path.exists());
        assert!(!config.workspace.memory_dir.exists());
        assert!(!config.workspace.logs_dir.exists());
    }

    #[tokio::test]
    async fn offline_memory_projection_preserves_rows_and_rejects_sidecars_and_recovery() {
        let root = tempfile::tempdir().unwrap();
        let config = isolated_config(root.path());
        let services = RuntimeServices::start(&config, RuntimeProfile::EmbeddedAgent)
            .await
            .unwrap();
        let metadata = claw_api::MemoryMetadata {
            source: "offline-test".into(),
            timestamp: chrono::Utc::now(),
            tags: vec!["retained".into()],
            importance: 0.5,
        };
        let id = services
            .memory()
            .store("offline sentinel".into(), metadata)
            .await
            .unwrap();
        assert!(
            RuntimeServices::list_memories_read_only(&config, 100)
                .await
                .is_err()
        );
        services.shutdown().await.unwrap();
        drop(services);
        let before = offline_memory_fixture_snapshot(root.path());
        let (count, entries) = RuntimeServices::list_memories_read_only(&config, 1)
            .await
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(entries[0].id, id);
        assert_eq!(entries[0].metadata.tags, ["retained"]);
        let results = RuntimeServices::search_memories_read_only(&config, "sentinel", 1)
            .await
            .unwrap();
        assert_eq!(results[0].entry.id, id);
        assert!(
            RuntimeServices::search_memories_read_only(&config, "", 0)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(offline_memory_fixture_snapshot(root.path()), before);
        let graph_path = config.workspace.memory_dir.join("graph-checkpoints.db");
        for database in [&config.memory.path, &graph_path] {
            for suffix in ["-wal", "-shm", "-journal"] {
                let path = sqlite_sidecar_path(database, suffix);
                std::fs::write(&path, b"unresolved sentinel").unwrap();
                assert_offline_memory_rejection_is_read_only(
                    &config,
                    &format!("{} exists", path.file_name().unwrap().to_string_lossy()),
                )
                .await;
                std::fs::remove_file(path).unwrap();
            }
        }
        for path in [
            config.workspace.memory_dir.join(".claw-migration-pending"),
            config
                .workspace
                .memory_dir
                .join("memory-backups/recovery-required-invalid.json"),
            config
                .workspace
                .memory_dir
                .join("backups/recovery-required-invalid.json"),
        ] {
            std::fs::write(&path, b"unresolved sentinel").unwrap();
            assert_offline_memory_rejection_is_read_only(
                &config,
                "storage recovery requires attention:",
            )
            .await;
            std::fs::remove_file(path).unwrap();
        }
        std::fs::write(&config.memory.path, b"not a database").unwrap();
        assert!(
            RuntimeServices::list_memories_read_only(&config, 100)
                .await
                .is_err()
        );
        assert_eq!(
            std::fs::read(&config.memory.path).unwrap(),
            b"not a database"
        );
    }

    #[tokio::test]
    async fn offline_memory_reader_holds_both_lifecycle_locks_and_rejects_either_owner() {
        let root = tempfile::tempdir().unwrap();
        let config = isolated_config(root.path());
        let services = RuntimeServices::start(&config, RuntimeProfile::EmbeddedAgent)
            .await
            .unwrap();
        services.shutdown().await.unwrap();
        drop(services);
        let graph_path = config.workspace.memory_dir.join("graph-checkpoints.db");
        let locks = [&config.memory.path, &graph_path]
            .map(|path| FileLock::for_database(path, LockKind::Lifecycle).unwrap());
        let before = offline_memory_fixture_snapshot(root.path());
        for lock in &locks {
            let owner = lock.shared().await.unwrap();
            for error in [
                RuntimeServices::list_memories_read_only(&config, 100)
                    .await
                    .unwrap_err(),
                RuntimeServices::search_memories_read_only(&config, "", 0)
                    .await
                    .unwrap_err(),
            ] {
                assert!(matches!(
                    error,
                    RuntimeServiceError::Memory(claw_api::ClawError::Busy { scope, .. })
                        if scope == "offline_memory"
                ));
            }
            drop(owner);
            assert_eq!(offline_memory_fixture_snapshot(root.path()), before);
        }

        let mut reader = offline_memory_reader(&config).await.unwrap();
        assert_eq!(reader.count().await.unwrap(), 0);
        for lock in &locks {
            assert!(matches!(
                lock.shared().await,
                Err(claw_api::ClawError::Busy { scope, .. }) if scope == "database_lock"
            ));
        }
        reader.close().await.unwrap();
        for lock in &locks {
            drop(lock.try_exclusive_existing().await.unwrap().unwrap());
        }
        assert_eq!(offline_memory_fixture_snapshot(root.path()), before);
    }

    #[tokio::test]
    async fn offline_memory_projection_rejects_graph_schema_and_memory_layout_without_writes() {
        use sqlx::Connection;

        let root = tempfile::tempdir().unwrap();
        let config = isolated_config(root.path());
        let services = RuntimeServices::start(&config, RuntimeProfile::EmbeddedAgent)
            .await
            .unwrap();
        services.shutdown().await.unwrap();
        drop(services);
        let graph_path = config.workspace.memory_dir.join("graph-checkpoints.db");
        let graph_before = std::fs::read(&graph_path).unwrap();
        let memory_before = std::fs::read(&config.memory.path).unwrap();
        for (path, mutation, expected) in [
            (
                &graph_path,
                "DROP TABLE checkpoints",
                "offline graph schema:",
            ),
            (
                &config.memory.path,
                "UPDATE runtime_storage_layout SET graph_database = 'another workspace' WHERE id=1",
                "offline memory layout is missing or bound to another workspace",
            ),
            (
                &config.memory.path,
                "DROP TABLE runtime_storage_layout",
                "offline memory layout is missing or bound to another workspace",
            ),
        ] {
            let options = sqlx::sqlite::SqliteConnectOptions::new()
                .filename(path)
                .journal_mode(sqlx::sqlite::SqliteJournalMode::Delete);
            let mut connection = sqlx::SqliteConnection::connect_with(&options)
                .await
                .unwrap();
            sqlx::query(mutation)
                .execute(&mut connection)
                .await
                .unwrap();
            connection.close().await.unwrap();
            assert_offline_memory_rejection_is_read_only(&config, expected).await;
            std::fs::write(&graph_path, &graph_before).unwrap();
            std::fs::write(&config.memory.path, &memory_before).unwrap();
        }
    }

    #[tokio::test]
    async fn offline_memory_cancelled_reader_keeps_both_locks_until_sqlite_worker_closes() {
        use sqlx::Connection;

        struct Closed {
            guards: Option<(File, File, File, File)>,
            closed: std::sync::mpsc::Sender<()>,
        }
        impl Drop for Closed {
            fn drop(&mut self) {
                drop(self.guards.take());
                let _ = self.closed.send(());
            }
        }
        struct ReleaseWorker(Option<std::sync::mpsc::Sender<()>>);
        impl Drop for ReleaseWorker {
            fn drop(&mut self) {
                if let Some(release) = self.0.take() {
                    let _ = release.send(());
                }
            }
        }

        let root = tempfile::tempdir().unwrap();
        let memory_path = root.path().join("memory.sqlite3");
        let graph_path = root.path().join("graph-checkpoints.db");
        for (path, schema) in [
            (
                &memory_path,
                "CREATE VIEW memories AS SELECT 1 WHERE 'a' COLLATE __claw_test_offline_block < 'b'",
            ),
            (&graph_path, "CREATE TABLE checkpoints (trace_id TEXT)"),
        ] {
            let options = sqlx::sqlite::SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .collation("__claw_test_offline_block", str::cmp);
            let mut connection = sqlx::SqliteConnection::connect_with(&options)
                .await
                .unwrap();
            sqlx::query(schema).execute(&mut connection).await.unwrap();
            connection.close().await.unwrap();
        }
        let locks = [&memory_path, &graph_path]
            .map(|path| FileLock::for_database(path, LockKind::Lifecycle).unwrap());
        for lock in &locks {
            drop(lock.shared().await.unwrap());
        }
        let before = offline_memory_fixture_snapshot(root.path());
        let (closed_tx, closed_rx) = std::sync::mpsc::channel();
        let guard = Arc::new(Closed {
            guards: Some((
                locks[0].try_exclusive_existing().await.unwrap().unwrap(),
                locks[1].try_exclusive_existing().await.unwrap().unwrap(),
                offline_database_file(&memory_path).unwrap(),
                offline_database_file(&graph_path).unwrap(),
            )),
            closed: closed_tx,
        });
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release = ReleaseWorker(Some(release_tx));
        let release_rx = std::sync::Mutex::new(release_rx);
        let entered = std::sync::atomic::AtomicBool::new(false);
        let options = claw_memory::sqlite::with_sqlite_lifetime_guard(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&memory_path)
                .read_only(true)
                .immutable(true),
            "__claw_offline_reader_lifetime",
            guard,
        )
        .collation("__claw_test_offline_block", move |left, right| {
            if !entered.swap(true, std::sync::atomic::Ordering::AcqRel) {
                let _ = entered_tx.send(());
                if let Ok(receiver) = release_rx.lock() {
                    let _ = receiver.recv_timeout(std::time::Duration::from_secs(20));
                }
            }
            left.cmp(right)
        });
        let connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        drop(options);
        let mut reader = claw_memory::sqlite::OfflineMemoryReader::from_connection(connection);
        let task = tokio::spawn(async move { reader.count().await });
        tokio::task::spawn_blocking(move || {
            entered_rx.recv_timeout(std::time::Duration::from_secs(5))
        })
        .await
        .unwrap()
        .unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        for lock in &locks {
            assert!(matches!(
                lock.shared().await,
                Err(claw_api::ClawError::Busy { scope, .. }) if scope == "database_lock"
            ));
        }
        drop(release);
        tokio::task::spawn_blocking(move || {
            closed_rx.recv_timeout(std::time::Duration::from_secs(5))
        })
        .await
        .unwrap()
        .unwrap();
        for lock in &locks {
            drop(lock.try_exclusive_existing().await.unwrap().unwrap());
        }
        assert_eq!(offline_memory_fixture_snapshot(root.path()), before);
    }

    #[tokio::test]
    async fn memory_listing_returns_entries_and_respects_limit() {
        let root = tempfile::tempdir().unwrap();
        let config = isolated_config(root.path());
        let services = RuntimeServices::start(&config, RuntimeProfile::EmbeddedAgent)
            .await
            .unwrap();
        let metadata = |tag: &str| claw_api::MemoryMetadata {
            source: "test".to_string(),
            timestamp: chrono::Utc::now(),
            tags: vec![tag.to_string()],
            importance: 0.5,
        };

        let first_id = services
            .memory()
            .store("first listed memory".to_string(), metadata("first"))
            .await
            .unwrap();
        let second_id = services
            .memory()
            .store("second listed memory".to_string(), metadata("second"))
            .await
            .unwrap();

        let entries = services.list_memories(100).await.unwrap();
        assert_eq!(entries.len(), 2);
        for (id, content, tag) in [
            (&first_id, "first listed memory", "first"),
            (&second_id, "second listed memory", "second"),
        ] {
            let entry = entries.iter().find(|entry| &entry.id == id).unwrap();
            assert_eq!(entry.content.as_str(), content);
            assert_eq!(entry.metadata.tags.first().map(String::as_str), Some(tag));
        }
        assert_eq!(services.list_memories(1).await.unwrap().len(), 1);
        assert!(services.list_memories(0).await.unwrap().is_empty());

        services.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn interrupted_pair_restore_keeps_effects_isolated_and_evidence_intact() {
        for missing_memory in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let config = isolated_config(root.path());
            let first = RuntimeServices::start(&config, RuntimeProfile::EmbeddedAgent)
                .await
                .unwrap();
            first.session_manager().create("keep").await.unwrap();
            first.shutdown().await.unwrap();
            let database = if missing_memory {
                config.memory.path.clone()
            } else {
                config.workspace.memory_dir.join("graph-checkpoints.db")
            };
            let parent = database.parent().unwrap();
            let quarantined = parent.join("state-corrupt-interrupted.sqlite3");
            let temporary = parent.join(".state-restore-interrupted.tmp");
            std::fs::rename(&database, &quarantined).unwrap();
            std::fs::write(&temporary, b"interrupted restore").unwrap();
            let restarted = Arc::new(
                RuntimeServices::start(&config, RuntimeProfile::EmbeddedAgent)
                    .await
                    .unwrap(),
            );
            assert!(restarted.reconciliation_required());
            assert!(restarted.kernel().recovery_status().effects_unavailable);
            assert_eq!(restarted.session_manager().count().await.unwrap(), 1);
            assert_eq!(
                restarted.maintenance_once().await.unwrap().removed_requests,
                0
            );
            assert!(quarantined.exists());
            assert!(temporary.exists());
            let diagnostic = RuntimeServices::inspect_storage_read_only(&config).unwrap();
            assert!(diagnostic.reconciliation_required);
            restarted.shutdown().await.unwrap();
        }
    }

    #[tokio::test]
    async fn startup_marks_only_the_matching_interrupted_request() {
        use crate::{CheckpointStore, GraphCheckpoint, GraphOwner, GraphState, GraphStep};

        let root = tempfile::tempdir().unwrap();
        let config = isolated_config(root.path());
        let services = RuntimeServices::start(&config, RuntimeProfile::EmbeddedAgent)
            .await
            .unwrap();
        let sessions = services.session_manager();
        let store = &services.checkpoint_store;
        let cases = [
            ("prepared", crate::ToolActionPhase::Prepared),
            ("uncertain", crate::ToolActionPhase::Uncertain),
            (
                "untrusted_waiting_child",
                crate::ToolActionPhase::AwaitingChild,
            ),
            ("wrong_trace", crate::ToolActionPhase::Prepared),
            ("wrong_snapshot", crate::ToolActionPhase::Prepared),
            ("legacy", crate::ToolActionPhase::Prepared),
            ("terminal", crate::ToolActionPhase::Prepared),
        ];
        for (name, phase) in cases {
            let trace = format!("trace-{name}");
            let run_id = format!("agent:{trace}:tool:call");
            sessions
                .test_permitted_claim(
                    crate::RequestIdentity {
                        namespace: "runtime",
                        thread_id: "thread",
                        request_id: name,
                        trace_id: if name == "wrong_trace" {
                            "other-trace"
                        } else {
                            &trace
                        },
                        snapshot_fingerprint: "snapshot",
                    },
                    "input",
                    "default-agent",
                    &format!("request-{name}"),
                    &crate::AgentToolProfile::all(),
                    None,
                    config.runtime.resources.clone(),
                )
                .await
                .unwrap();
            sessions
                .test_permitted_lifecycle(crate::RequestLifecycleUpdate {
                    namespace: "runtime",
                    thread_id: "thread",
                    request_id: name,
                    lifecycle_state: if name == "terminal" {
                        claw_api::RunLifecycleState::Failed
                    } else {
                        claw_api::RunLifecycleState::Running
                    },
                    sequence: 1,
                    messages: &[],
                    ack_required: false,
                    recovery_action: None,
                })
                .await
                .unwrap();
            let now = chrono::Utc::now();
            let graph = GraphCheckpoint {
                graph_version: crate::GRAPH_VERSION,
                run_id: run_id.clone(),
                thread_id: trace.clone(),
                status: crate::RunStatus::Running,
                current_node: crate::NodeId::ExecuteTool,
                sequence: 1,
                state: GraphState {
                    skill_plan: None,
                    goal: "agent tool dispatch".to_string(),
                    action: claw_api::Action::new(
                        "call",
                        claw_api::ActionKind::Custom("test".to_string()),
                        "test",
                        serde_json::json!({}),
                    ),
                    parent_namespace: Vec::new(),
                    confirmation_granted: false,
                    snapshot_fingerprint: Some(
                        if name == "wrong_snapshot" {
                            "other-snapshot"
                        } else {
                            "snapshot"
                        }
                        .to_string(),
                    ),
                    budget: None,
                },
                interrupt: None,
                updated_at: now,
                owner: if name == "legacy" {
                    None
                } else {
                    Some(GraphOwner {
                        namespace: "runtime".to_string(),
                        thread_id: "thread".to_string(),
                        request_id: name.to_string(),
                        trace_id: trace,
                    })
                },
                collected: false,
            };
            let step = GraphStep {
                run_id: run_id.clone(),
                sequence: 1,
                node: crate::NodeId::ExecuteTool,
                status: crate::RunStatus::Running,
                action_id: "call".to_string(),
                idempotency_key: format!("{run_id}:call"),
                committed: false,
                created_at: now,
            };
            let action = crate::ToolActionRecord {
                result_metadata: None,
                run_id: run_id.clone(),
                action_id: "call".to_string(),
                tool_name: "test".to_string(),
                idempotency_key: format!("{run_id}:call"),
                semantics: claw_api::ToolSemantics::default(),
                phase,
                output: None,
                error: None,
                updated_at: now,
                recovery: None,
            };
            // Seed historical/mismatched records through a private fixture transaction;
            // the production graph API must continue rejecting writes without original work.
            use claw_api::storage_budget::{
                StorageClass, StorageDemand, StorageLimiter as _, WalDatabase,
            };
            use claw_memory::sqlite::{
                ManagedWalConnection, ManagedWalOutcome, ManagedWalReservation,
            };
            use sqlx::Connection as _;
            let allocation = services
                .storage
                .reserve(&[
                    StorageDemand {
                        class: StorageClass::GraphDatabase,
                        bytes: 256 * 1024,
                    },
                    StorageDemand {
                        class: StorageClass::GraphWalRecovery,
                        bytes: config
                            .runtime
                            .resources
                            .storage
                            .wal_transaction_growth_bytes,
                    },
                ])
                .await
                .unwrap();
            let reservation = ManagedWalReservation::new(allocation, WalDatabase::Graph, None)
                .await
                .unwrap();
            let mut managed = ManagedWalConnection::bind(
                services.checkpoint_manager.shared_pool(),
                services.checkpoint_manager.runtime_wal_vfs().unwrap(),
                reservation,
            )
            .await
            .unwrap();
            {
                let (connection, _) = managed.parts().unwrap();
                let mut transaction = connection.begin_with("BEGIN IMMEDIATE").await.unwrap();
                sqlx::query("INSERT INTO graph_runs (run_id, owner_namespace, owner_trace_id, data) VALUES (?, ?, ?, ?)")
                    .bind(&graph.run_id).bind(graph.owner.as_ref().map(|owner| &owner.namespace))
                    .bind(graph.owner.as_ref().map(|owner| &owner.trace_id)).bind(serde_json::to_vec(&graph).unwrap())
                    .execute(&mut *transaction).await.unwrap();
                sqlx::query("INSERT INTO graph_steps (run_id, sequence, data) VALUES (?, ?, ?)")
                    .bind(&step.run_id)
                    .bind(step.sequence as i64)
                    .bind(serde_json::to_vec(&step).unwrap())
                    .execute(&mut *transaction)
                    .await
                    .unwrap();
                sqlx::query("INSERT INTO tool_actions (run_id, action_id, data) VALUES (?, ?, ?)")
                    .bind(&action.run_id)
                    .bind(&action.action_id)
                    .bind(serde_json::to_vec(&action).unwrap())
                    .execute(&mut *transaction)
                    .await
                    .unwrap();
                transaction.commit().await.unwrap();
            }
            managed.finish(ManagedWalOutcome::Committed).await.unwrap();
        }

        restore_startup_quarantine(services.kernel(), sessions, store, services.graph_runner())
            .await
            .unwrap();
        for (name, phase) in cases {
            let record = sessions
                .get_request("runtime", "thread", name)
                .await
                .unwrap()
                .unwrap();
            if matches!(name, "prepared" | "uncertain" | "untrusted_waiting_child") {
                assert_eq!(
                    record.lifecycle_state,
                    claw_api::RunLifecycleState::RecoveryRequired
                );
                assert_eq!(record.last_sequence, 1);
                let action = record.recovery_action.unwrap();
                assert_eq!(action.run_id, format!("agent:trace-{name}:tool:call"));
                assert_eq!(action.action_id, "call");
                assert_eq!(action.tool_name, "test");
                assert!(action.reason.contains(&format!("{phase:?}")));
                assert!(action.reason.contains("external_side_effect=true"));
            } else {
                assert_eq!(
                    record.lifecycle_state,
                    if name == "terminal" {
                        claw_api::RunLifecycleState::Failed
                    } else {
                        claw_api::RunLifecycleState::Running
                    }
                );
                assert!(record.recovery_action.is_none());
            }
            let saved = store
                .load_action(&format!("agent:trace-{name}:tool:call"), "call")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(saved.phase, phase);
        }
        assert!(services.kernel().recovery_status().effects_unavailable);
        services.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn cancelled_sqlite_actor_keeps_storage_lock_after_services_drop() {
        use claw_api::storage_budget::{StorageClass, StorageDemand, StorageLimiter};
        struct Closed(std::sync::mpsc::Sender<()>);
        impl Drop for Closed {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let root = tempfile::tempdir().unwrap();
        let config = isolated_config(root.path());
        let services = RuntimeServices::start(&config, RuntimeProfile::EmbeddedAgent)
            .await
            .unwrap();
        // Keep only the memory SQLite actor outstanding at the cancellation point.
        services.checkpoint_store.close().await;
        services.checkpoint_manager.close().await;
        let storage = Arc::clone(&services.storage);
        let used = storage.status().await.unwrap().memory_database_bytes;
        let remaining = config.runtime.resources.storage.memory_db_bytes - used;
        assert!(remaining > 8192);
        let reservation = storage
            .reserve_blocking(&[StorageDemand {
                class: StorageClass::MemoryDatabase,
                bytes: remaining - 4096,
            }])
            .unwrap();
        let pool = services.sqlite_memory.runtime_shared_pool().await.unwrap();
        let mut connection = pool.acquire().await.unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (closed_tx, closed_rx) = std::sync::mpsc::channel();
        let release_rx = std::sync::Mutex::new(release_rx);
        let entered = std::sync::atomic::AtomicBool::new(false);
        let closed = Closed(closed_tx);
        {
            let mut handle = connection.lock_handle().await.unwrap();
            handle
                .create_collation("__claw_test_block", move |left, right| {
                    let _closed = &closed;
                    if !entered.swap(true, std::sync::atomic::Ordering::AcqRel) {
                        entered_tx.send(()).unwrap();
                        release_rx.lock().unwrap().recv().unwrap();
                    }
                    left.cmp(right)
                })
                .unwrap();
        }
        let task = tokio::spawn(async move {
            let _reservation = reservation;
            sqlx::query("SELECT 'a' COLLATE __claw_test_block < 'b'")
                .fetch_one(&mut *connection)
                .await
        });
        tokio::task::spawn_blocking(move || {
            entered_rx.recv_timeout(std::time::Duration::from_secs(5))
        })
        .await
        .unwrap()
        .unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        drop(pool);
        drop(services);
        drop(storage);
        let graph_path = config.workspace.memory_dir.join("graph-checkpoints.db");
        let peer = StorageBudget::new(
            &config.workspace.memory_dir,
            &config.memory.path,
            &graph_path,
            &config.workspace.memory_dir.join("memory-backups"),
            &config.workspace.memory_dir.join("backups"),
            &config.workspace.logs_dir,
            config.runtime.resources.storage,
        )
        .unwrap();
        assert!(peer.status().await.unwrap().reservations >= 1);
        assert!(matches!(
            peer.reserve_blocking(&[StorageDemand {
                class: StorageClass::MemoryDatabase,
                bytes: 4097
            }]),
            Err(claw_api::ClawError::ResourceLimit(_))
        ));
        drop(peer);
        release_tx.send(()).unwrap();
        tokio::task::spawn_blocking(move || {
            closed_rx.recv_timeout(std::time::Duration::from_secs(5))
        })
        .await
        .unwrap()
        .unwrap();
        let reopened = StorageBudget::new(
            &config.workspace.memory_dir,
            &config.memory.path,
            &graph_path,
            &config.workspace.memory_dir.join("memory-backups"),
            &config.workspace.memory_dir.join("backups"),
            &config.workspace.logs_dir,
            config.runtime.resources.storage,
        )
        .unwrap();
        // Actor shutdown proves the lock is free, not the cancelled write's outcome.
        assert_eq!(reopened.status().await.unwrap().reservations, 1);
        assert!(matches!(
            reopened.reserve_blocking(&[StorageDemand {
                class: StorageClass::MemoryDatabase,
                bytes: 4097
            }]),
            Err(claw_api::ClawError::ResourceLimit(_))
        ));
    }

    #[test]
    fn relative_database_paths_are_resolved_with_a_real_parent() {
        let resolved = resolve_runtime_path(Path::new("memory.sqlite3")).unwrap();
        assert!(resolved.is_absolute());
        assert!(resolved.parent().is_some_and(Path::is_dir));
    }

    #[tokio::test]
    async fn startup_read_probes_close_before_lifecycle_upgrade() {
        use sqlx::Connection;

        let root = tempfile::tempdir().unwrap();
        let memory = root.path().join("memory.sqlite3");
        let graph = root.path().join("graph.sqlite3");
        let backups = root.path().join("backups");
        std::fs::write(&memory, b"not a sqlite database").unwrap();
        let mut connection = sqlx::SqliteConnection::connect_with(
            &sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&graph)
                .create_if_missing(true),
        )
        .await
        .unwrap();
        sqlx::query("CREATE TABLE graph_runs (id INTEGER PRIMARY KEY)")
            .execute(&mut connection)
            .await
            .unwrap();
        sqlx::query("INSERT INTO graph_runs VALUES (1)")
            .execute(&mut connection)
            .await
            .unwrap();
        connection.close().await.unwrap();
        let memory_lock = FileLock::for_database(&memory, LockKind::Lifecycle).unwrap();
        let graph_lock = FileLock::for_database(&graph, LockKind::Lifecycle).unwrap();

        for iteration in 0..16 {
            let memory_guard = Arc::new(memory_lock.shared().await.unwrap());
            verify_existing_memory_layout(&memory, &graph, &backups, Arc::clone(&memory_guard))
                .await
                .unwrap();
            assert_eq!(
                Arc::strong_count(&memory_guard),
                1,
                "damaged-memory worker still holds the lifecycle lease at iteration {iteration}"
            );
            drop(memory_guard);
            assert!(memory_lock.try_exclusive().await.unwrap().is_some());

            let graph_guard = Arc::new(graph_lock.shared().await.unwrap());
            assert!(
                graph_has_history(&graph, Arc::clone(&graph_guard))
                    .await
                    .unwrap()
            );
            assert_eq!(
                Arc::strong_count(&graph_guard),
                1,
                "history worker still holds the lifecycle lease at iteration {iteration}"
            );
            drop(graph_guard);
            assert!(graph_lock.try_exclusive().await.unwrap().is_some());
        }
        assert_eq!(std::fs::read(memory).unwrap(), b"not a sqlite database");
    }

    #[tokio::test]
    async fn corrupt_memory_without_backup_fails_explicitly() {
        let root =
            std::env::temp_dir().join(format!("claw-memory-no-backup-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let database = root.join("memory.sqlite3");
        std::fs::write(&database, b"not a sqlite database").unwrap();
        let backups = StateBackupManager::new(database.clone(), root.join("backups"), 2);
        let operation_lock = FileLock::for_database(&database, LockKind::Operations).unwrap();

        let error = match open_sqlite_memory(
            &database,
            1,
            usize::MAX,
            &backups,
            &operation_lock,
            "test-graph",
        )
        .await
        {
            Ok(_) => panic!("corrupt memory without a backup must not be replaced silently"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("no valid backup"));
        assert_eq!(std::fs::read(&database).unwrap(), b"not a sqlite database");

        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn recovery_refuses_to_replace_a_database_with_an_open_pool() {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("graph.sqlite3");
        std::fs::File::create(&database).unwrap();
        let url = format!("sqlite://{}", database.to_string_lossy().replace('\\', "/"));
        let manager = CheckpointManager::new(&url).await.unwrap();
        let backups = StateBackupManager::new(database.clone(), root.path().join("backups"), 3);
        let operation = FileLock::for_database(&database, LockKind::Operations).unwrap();
        let error = recover_database(&backups, &operation, None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("busy"));
        assert!(database.exists());
        assert!(!std::fs::read_dir(root.path()).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("state-corrupt-")
        }));
        manager.close().await;
        assert!(recover_database(&backups, &operation, None).await.unwrap());
    }

    #[tokio::test]
    async fn shared_memory_accepts_canonical_layout_and_rejects_a_different_one() {
        let root = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        #[cfg(windows)]
        let runtime_dir = "runtime # space";
        #[cfg(not(windows))]
        let runtime_dir = "runtime # space ?";
        config.workspace.root = root.path().to_path_buf();
        config.workspace.logs_dir = root.path().join("logs");
        config.workspace.memory_dir = root.path().join(runtime_dir);
        config.workspace.temp_dir = root.path().join("tmp");
        config.memory.path = root.path().join("memory.sqlite3");
        let first = RuntimeServices::start(&config, RuntimeProfile::PcAgent)
            .await
            .unwrap();

        std::fs::create_dir(root.path().join("alias")).unwrap();
        let mut alias = config.clone();
        alias.workspace.memory_dir = root.path().join("alias").join("..").join(runtime_dir);
        let second = RuntimeServices::start(&alias, RuntimeProfile::PcAgent)
            .await
            .unwrap();

        let mut conflict = config;
        conflict.workspace.memory_dir = root.path().join("other-runtime");
        let error = match RuntimeServices::start(&conflict, RuntimeProfile::PcAgent).await {
            Ok(_) => panic!("shared memory must reject a different graph and backup layout"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("memory.path"));
        let backup_dir = conflict.workspace.memory_dir.join("memory-backups");
        assert_eq!(std::fs::read_dir(backup_dir).unwrap().count(), 0);
        assert_eq!(
            std::fs::read_dir(conflict.workspace.memory_dir.join("backups"))
                .unwrap()
                .count(),
            0
        );
        second.shutdown().await.unwrap();
        first.shutdown().await.unwrap();
    }

    /// The shipped skill sources at the repository root. The motion skill
    /// there is the artifact the contract tests exercise end to end.
    #[cfg(all(feature = "robot", unix))]
    fn shipped_skills_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills")
    }

    #[cfg(all(feature = "robot", unix))]
    fn config_with_skill_source(root: &Path, skills: PathBuf) -> Config {
        let mut config = Config::default();
        config.workspace.root = root.to_path_buf();
        config.workspace.memory_dir = root.join("runtime");
        config.workspace.logs_dir = root.join("logs");
        config.workspace.temp_dir = root.join("tmp");
        config.memory.path = root.join("memory.db");
        config.extensions.skills = vec![claw_config::SkillSourceConfig {
            path: skills,
            required: false,
            // 保持既有行为：技能模型调用仅由任务预算自身期限约束。
            timeout_ms: None,
        }];
        config
    }

    #[cfg(all(feature = "robot", unix))]
    #[tokio::test]
    async fn motion_skill_dropped_on_health_only_host() {
        use tokio::net::UnixListener;

        let root = tempfile::tempdir().unwrap();
        let socket = root.path().join("robotd.sock");
        // Bind the health socket so assembly can canonicalize the path; the
        // daemon itself is never contacted by assembly.
        let _health_listener = UnixListener::bind(&socket).unwrap();
        let config = config_with_skill_source(root.path(), shipped_skills_dir());
        let services =
            RuntimeServices::start_with_microduck(&config, RuntimeProfile::PcAgent, socket.clone())
                .await
                .unwrap();
        assert!(
            services
                .skills()
                .iter()
                .all(|template| template.id != "microduck-motion-intent"),
            "the motion skill must be dropped from a health-only host, got: {:?}",
            services
                .skills()
                .iter()
                .map(|t| t.id.clone())
                .collect::<Vec<_>>()
        );
        assert!(
            services.extension_diagnostics().iter().any(|diagnostic| {
                diagnostic.message.contains("microduck-motion-intent")
                    && diagnostic.message.contains("references missing tool")
            }),
            "the drop must be explained by a missing-tool diagnostic: {:?}",
            services.extension_diagnostics()
        );
        services.shutdown().await.unwrap();
    }

    #[cfg(all(feature = "robot", unix))]
    #[tokio::test]
    async fn motion_skill_reports_ungranted_capability() {
        use tokio::net::UnixListener;

        let root = tempfile::tempdir().unwrap();
        let socket = root.path().join("robotd.sock");
        let _health_listener = UnixListener::bind(&socket).unwrap();
        let config = config_with_skill_source(root.path(), shipped_skills_dir());
        let services =
            RuntimeServices::start_with_microduck(&config, RuntimeProfile::PcAgent, socket)
                .await
                .unwrap();
        assert!(
            services.extension_diagnostics().iter().any(|diagnostic| {
                diagnostic.message.contains("microduck-motion-intent")
                    && diagnostic
                        .message
                        .contains("requires ungranted capability 'device-write'")
            }),
            "the health-only host must report the ungranted device-write capability: {:?}",
            services.extension_diagnostics()
        );
        services.shutdown().await.unwrap();
    }
}
