//! Shared runtime assembly for all presentation layers.

use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(feature = "robot")]
use std::sync::atomic::{AtomicBool, Ordering};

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
use crate::logging::{RuntimeLogEntry, RuntimeLogManager, RuntimeLogStatus};
use crate::session::SessionManager;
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
    #[error("required extension failed: {0}")]
    Extension(String),
}

/// Recovery health for the two durable state stores owned by the runtime.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct RuntimeRecoveryStatus {
    pub checkpoint: BackupStatus,
    pub memory: BackupStatus,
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
    checkpoint_manager: Arc<CheckpointManager>,
    checkpoint_store: Arc<SqliteCheckpointStore>,
    backup_manager: Arc<StateBackupManager>,
    memory: Arc<dyn Memory>,
    sqlite_memory: Arc<SqliteMemory>,
    session_manager: Arc<SessionManager>,
    memory_backup_manager: Arc<StateBackupManager>,
    logs: Arc<RuntimeLogManager>,
    config: Config,
    workspace_root: Arc<std::sync::RwLock<PathBuf>>,
    profile: RuntimeProfile,
    #[cfg(all(feature = "robot", unix))]
    microduck_socket: Option<PathBuf>,
    #[cfg(feature = "robot")]
    robot: Option<RobotRuntime>,
    skills: Vec<SkillTemplate>,
    extension_diagnostics: Vec<SkillDiagnostic>,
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
        Self::start_inner(config, profile, None).await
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
        if !socket.is_absolute() {
            return Err(RuntimeServiceError::State(
                "Microduck socket path must be absolute".to_string(),
            ));
        }
        if config.robot.is_some() {
            return Err(RuntimeServiceError::State(
                "Microduck health cannot be combined with general robot configuration".to_string(),
            ));
        }
        let socket = socket.canonicalize().map_err(|error| {
            RuntimeServiceError::State(format!("cannot resolve Microduck socket: {error}"))
        })?;
        Self::start_inner(config, profile, Some(socket)).await
    }

    async fn start_inner(
        config: &Config,
        profile: RuntimeProfile,
        microduck_socket: Option<PathBuf>,
    ) -> Result<Self, RuntimeServiceError> {
        #[cfg(not(all(feature = "robot", unix)))]
        let _ = &microduck_socket;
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
            capabilities
        };
        let policy = PolicyGate::from_config(config).with_capabilities(capabilities.clone());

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
        #[cfg(all(feature = "robot", unix))]
        let registry = {
            let mut registry = registry;
            if let Some(socket) = &microduck_socket {
                registry.register(crate::microduck_health::MicroduckHealthTool {
                    socket: socket.clone(),
                })?;
            }
            registry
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
        let granted_capabilities = capabilities.clone();
        let mut skills = Vec::new();
        let mut extension_diagnostics = Vec::new();
        for source in &config.extensions.skills {
            let mut report = load_skill_templates_from_dir(&source.path);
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
        let runtime_memory_dir = resolve_runtime_path(&config.workspace.memory_dir)?;
        std::fs::create_dir_all(&runtime_memory_dir)?;
        let checkpoint_path = runtime_memory_dir.join("graph-checkpoints.db");
        if !checkpoint_path.exists() {
            std::fs::File::create(&checkpoint_path)?;
        }
        let checkpoint_security_path = std::fs::canonicalize(&checkpoint_path)?;
        let state_backup_dir = runtime_memory_dir.join("backups");
        std::fs::create_dir_all(&state_backup_dir)?;
        let state_backup_dir = std::fs::canonicalize(state_backup_dir)?;
        let checkpoint_url = format!(
            "sqlite://{}",
            checkpoint_path.to_string_lossy().replace('\\', "/")
        );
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
            memory_backup_dir,
            3,
        ));
        let backup_manager = Arc::new(StateBackupManager::new(
            checkpoint_path,
            state_backup_dir,
            3,
        ));
        let logs_dir = resolve_runtime_path(&config.workspace.logs_dir)?;
        let logs = RuntimeLogManager::open(
            logs_dir.clone(),
            config.workspace.log_retention_days,
            config.workspace.log_cleanup_interval_hours,
            config.workspace.log_queue_capacity,
        )
        .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
        logs.record("info", "runtime", "diagnostic log manager started");
        let audit = Arc::new(AuditLogger::new(logs_dir.join("audit.jsonl"))?);

        let checkpoint_manager =
            Arc::new(open_checkpoint_manager(&checkpoint_url, &backup_manager).await?);
        let checkpoint_store = match SqliteCheckpointStore::new(&checkpoint_url).await {
            Ok(store) => Arc::new(store),
            Err(error) => {
                close_startup_databases(checkpoint_manager, None, None, None).await;
                return Err(RuntimeServiceError::Checkpoint(error));
            }
        };
        if let Err(error) = backup_manager.create(checkpoint_manager.as_ref()).await {
            close_startup_databases(checkpoint_manager, Some(checkpoint_store), None, None).await;
            return Err(RuntimeServiceError::State(error.to_string()));
        }

        let pool_size = match profile {
            // SQLite serializes writes; four connections preserve read
            // concurrency without creating ten idle handles and excess WAL
            // contention for the common desktop workload.
            RuntimeProfile::PcAgent => 4,
            RuntimeProfile::EmbeddedAgent => 2,
        };
        let sqlite_memory =
            match open_sqlite_memory(&memory_path, pool_size, &memory_backup_manager).await {
                Ok(memory) => Arc::new(memory),
                Err(error) => {
                    close_startup_databases(checkpoint_manager, Some(checkpoint_store), None, None)
                        .await;
                    return Err(error);
                }
            };
        if let Err(error) = memory_backup_manager.create(sqlite_memory.as_ref()).await {
            close_startup_databases(
                checkpoint_manager,
                Some(checkpoint_store),
                Some(sqlite_memory),
                None,
            )
            .await;
            return Err(RuntimeServiceError::State(error.to_string()));
        }
        let session_manager = match SessionManager::open(&memory_path).await {
            Ok(manager) => Arc::new(manager),
            Err(error) => {
                close_startup_databases(
                    checkpoint_manager,
                    Some(checkpoint_store),
                    Some(sqlite_memory),
                    None,
                )
                .await;
                return Err(RuntimeServiceError::Session(error));
            }
        };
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
        let kernel = Arc::new(ExecutionKernel::for_profile_with_registry(
            profile, policy, registry,
        ));
        let graph_runner = Arc::new(GraphRunner::new(
            Arc::clone(&kernel),
            checkpoint_store.clone(),
        ));

        let services = Self {
            kernel,
            graph_runner,
            checkpoint_manager,
            checkpoint_store,
            backup_manager,
            memory,
            sqlite_memory,
            session_manager,
            memory_backup_manager,
            logs,
            config: config.clone(),
            workspace_root: workspace_root_handle,
            profile,
            #[cfg(all(feature = "robot", unix))]
            microduck_socket,
            #[cfg(feature = "robot")]
            robot,
            skills,
            extension_diagnostics,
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
        Ok(services)
    }

    #[must_use]
    pub fn kernel(&self) -> &Arc<ExecutionKernel> {
        &self.kernel
    }

    #[must_use]
    pub fn graph_runner(&self) -> &Arc<GraphRunner> {
        &self.graph_runner
    }

    #[must_use]
    pub fn checkpoint_manager(&self) -> &Arc<CheckpointManager> {
        &self.checkpoint_manager
    }

    #[must_use]
    pub fn memory(&self) -> &Arc<dyn Memory> {
        &self.memory
    }

    /// Access the durable session store shared by every presentation layer.
    #[must_use]
    pub fn session_manager(&self) -> &Arc<SessionManager> {
        &self.session_manager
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
        .with_workspace_root(Arc::clone(&self.workspace_root));
        #[cfg(all(feature = "robot", unix))]
        let bindings = bindings.with_microduck_socket(self.microduck_socket.clone());
        Arc::new(bindings)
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
        })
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
        let output = serde_json::from_str::<serde_json::Value>(&output).map_err(|error| {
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

        if let Err(error) = self
            .backup_manager
            .create(self.checkpoint_manager.as_ref())
            .await
        {
            errors.push(format!("graph checkpoint backup failed: {error}"));
        }
        if let Err(error) = self
            .memory_backup_manager
            .create(self.sqlite_memory.as_ref())
            .await
        {
            errors.push(format!("long-term memory backup failed: {error}"));
        }
        // Keep the stores open when a durable backup fails. The facade must
        // remain quiescing and retryable rather than closing the database and
        // making the failure irreversible.
        if !errors.is_empty() {
            return Err(RuntimeServiceError::State(errors.join("; ")));
        }
        self.session_manager.close().await;
        self.sqlite_memory.close().await;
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

async fn open_sqlite_memory(
    database_path: &Path,
    pool_size: u32,
    backup_manager: &StateBackupManager,
) -> Result<SqliteMemory, RuntimeServiceError> {
    let memory = match SqliteMemory::open(database_path, pool_size).await {
        Ok(memory) => memory,
        Err(open_error) => {
            let restored = backup_manager
                .restore_latest()
                .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
            if restored.is_none() {
                return Err(RuntimeServiceError::State(format!(
                    "long-term memory open failed: {open_error}; no valid backup is available"
                )));
            }
            SqliteMemory::open(database_path, pool_size)
                .await
                .map_err(RuntimeServiceError::Memory)?
        }
    };

    if let Err(integrity_error) = memory.quick_check().await {
        memory.close().await;
        drop(memory);
        let restored = backup_manager
            .restore_latest()
            .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
        if restored.is_none() {
            return Err(RuntimeServiceError::State(format!(
                "{integrity_error}; no valid long-term memory backup is available"
            )));
        }
        let restored = SqliteMemory::open(database_path, pool_size)
            .await
            .map_err(RuntimeServiceError::Memory)?;
        restored
            .quick_check()
            .await
            .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
        return Ok(restored);
    }
    Ok(memory)
}

async fn open_checkpoint_manager(
    database_url: &str,
    backup_manager: &StateBackupManager,
) -> Result<CheckpointManager, RuntimeServiceError> {
    let manager = match CheckpointManager::new(database_url).await {
        Ok(manager) => manager,
        Err(open_error) => {
            let restored = backup_manager
                .restore_latest()
                .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
            if restored.is_none() {
                return Err(RuntimeServiceError::Checkpoint(open_error));
            }
            CheckpointManager::new(database_url)
                .await
                .map_err(RuntimeServiceError::Checkpoint)?
        }
    };

    if let Err(integrity_error) = manager.quick_check().await {
        manager.close().await;
        drop(manager);
        let restored = backup_manager
            .restore_latest()
            .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
        if restored.is_none() {
            return Err(RuntimeServiceError::State(format!(
                "{integrity_error}; no valid backup is available"
            )));
        }
        let restored = CheckpointManager::new(database_url)
            .await
            .map_err(RuntimeServiceError::Checkpoint)?;
        restored
            .quick_check()
            .await
            .map_err(|error| RuntimeServiceError::State(error.to_string()))?;
        return Ok(restored);
    }
    Ok(manager)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_database_paths_are_resolved_with_a_real_parent() {
        let resolved = resolve_runtime_path(Path::new("memory.sqlite3")).unwrap();
        assert!(resolved.is_absolute());
        assert!(resolved.parent().is_some_and(Path::is_dir));
    }

    #[tokio::test]
    async fn corrupt_memory_without_backup_fails_explicitly() {
        let root =
            std::env::temp_dir().join(format!("claw-memory-no-backup-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let database = root.join("memory.sqlite3");
        std::fs::write(&database, b"not a sqlite database").unwrap();
        let backups = StateBackupManager::new(database.clone(), root.join("backups"), 2);

        let error = match open_sqlite_memory(&database, 1, &backups).await {
            Ok(_) => panic!("corrupt memory without a backup must not be replaced silently"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("no valid backup"));
        assert_eq!(std::fs::read(&database).unwrap(), b"not a sqlite database");

        std::fs::remove_dir_all(root).ok();
    }
}
