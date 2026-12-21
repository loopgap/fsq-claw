//! Headless presentation for the shared runtime facade.

use std::io::{self, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use claw_api::budget::{ResourceLimits, TaskBudget};
use claw_api::host::{
    HOST_BUDGET_PROTOCOL_VERSION, HOST_FRAME_BYTES as FRAME_BYTES, HOST_PROTOCOL_VERSION,
    HOST_REQUEST_BYTES as REQUEST_BYTES, HostBudget, HostCancellation as Cancellation,
    HostConfirmation as Confirmation, HostFrame as Frame, HostFrameKind,
    HostOperation as Operation, HostRequest as Request, HostRequestV2, HostResourceStatus,
    MODEL_IDENTITY_NONCE_BYTES, MODEL_IDENTITY_PING_PREFIX, ResourceProfile, control_socket_path,
};
use claw_api::microduck::MicroduckManifest;
use claw_api::{CommandRequest, RunLifecycleState, RunSnapshot, RuntimeErrorInfo};
use claw_runtime::budget::AdmissionSnapshot;
use claw_runtime::{
    MaintenanceStatus, RunAccepted, RuntimeController, RuntimeFacade, RuntimeProfile,
    RuntimeServices, StorageStatus,
};
use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Mutex, Semaphore, broadcast};

mod provider;

pub(crate) async fn preview_skill(
    socket: PathBuf,
    principal: String,
    preview: claw_api::host::HostSkillPreview,
) -> anyhow::Result<()> {
    claw_api::skill::validate_invocations(&preview.invocations)?;
    query_private_host(
        socket,
        principal,
        Operation::SkillPreview,
        String::new(),
        serde_json::to_value(preview)?,
    )
    .await
}

pub(crate) async fn debug_run(
    socket: PathBuf,
    principal: String,
    run_id: String,
) -> anyhow::Result<()> {
    let socket =
        control_socket_path(&socket).context("diagnostic control socket path is unavailable")?;
    query_private_host(
        socket,
        principal,
        Operation::RunDiagnostics,
        run_id,
        Value::Null,
    )
    .await
}

async fn query_private_host(
    socket: PathBuf,
    principal: String,
    op: Operation,
    run_id: String,
    body: Value,
) -> anyhow::Result<()> {
    let parent = socket.parent().context("query socket has no parent")?;
    let metadata = std::fs::symlink_metadata(parent)?;
    let socket_metadata = std::fs::symlink_metadata(&socket)?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.mode() & 0o077 != 0
        || !socket_metadata.file_type().is_socket()
        || socket_metadata.uid() != metadata.uid()
    {
        bail!("query requires an existing private host socket");
    }
    let mut frame = BoundedFrame::new(REQUEST_BYTES);
    serde_json::to_writer(
        &mut frame,
        &Request {
            version: HOST_PROTOCOL_VERSION,
            principal,
            op,
            run_id,
            body,
        },
    )?;
    frame.write_all(b"\n")?;
    let result = tokio::time::timeout(IO_TIMEOUT, async {
        let mut stream = UnixStream::connect(socket).await?;
        stream.write_all(&frame.0).await?;
        let reply = read_frame(&mut stream, FRAME_BYTES).await?;
        let reply: Frame<Value> = serde_json::from_slice(&reply)?;
        Ok::<_, anyhow::Error>(reply)
    })
    .await
    .context("private host query timed out")??;
    if result.kind != HostFrameKind::Result {
        bail!("private host query refused: {}", result.data);
    }
    println!("{}", serde_json::to_string_pretty(&result.data)?);
    Ok(())
}

const IO_TIMEOUT: Duration = Duration::from_secs(2);
const CONNECTIONS: usize = 32;
const CONTROL_CONNECTIONS: usize = 16;
const SUBSCRIPTIONS: usize = 8;
const MAX_TASK_DURATION_MS: u64 = 35_000;
const BOOT_CLOCK_PRECISION_MS: u64 = 10;

#[derive(Serialize)]
struct RuntimeReply<'a> {
    snapshot_fingerprint: String,
    thread_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    microduck: Option<MicroduckManifest>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resource_limits: Option<ResourceLimits>,
    resource_status: HostResourceStatus,
    resource_usage: AdmissionSnapshot,
    resource_usage_mode: &'static str,
    admission: claw_runtime::RuntimeAdmissionSnapshot,
    model_context: claw_runtime::ModelContextBudget,
    maintenance: MaintenanceStatus,
    configuration: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    storage_status: Option<StorageStatus>,
}

#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RuntimeOptions {
    #[serde(default)]
    resource_profile: Option<ResourceProfile>,
    #[serde(default)]
    include_storage: bool,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Reply<'a> {
    Runtime(Box<RuntimeReply<'a>>),
    Accepted(RunAccepted),
    Snapshot(Box<RunSnapshot>),
    SkillPreview(claw_runtime::SkillPlanPreview),
    RunDiagnostics(Box<claw_runtime::RunDiagnostics>),
    Empty,
}

struct Host {
    facade: Arc<RuntimeFacade>,
    owner: u32,
    principal: String,
    thread_id: String,
    offline: bool,
    resource_profile: ResourceProfile,
    microduck_socket: Option<PathBuf>,
    model_socket: Option<PathBuf>,
    resource_recovery: Mutex<ResourceRecovery>,
    // A checked confirmation cannot interleave with another operator command.
    operator: Mutex<()>,
    subscriptions: Semaphore,
    storage_queries: Semaphore,
}

#[derive(Default)]
struct ResourceRecovery {
    failed: bool,
    healthy_since: Option<Instant>,
    last_healthy: Option<Instant>,
    peer: Option<(u32, u64, ResourceProfile)>,
    suspension_pending: bool,
    suspending: bool,
}

struct RequestPeer<'a> {
    pid: Option<u32>,
    start_ticks: Option<u64>,
    profile: Option<ResourceProfile>,
    stream: &'a UnixStream,
}

pub(super) async fn serve(
    socket: PathBuf,
    principal: String,
    model_socket: Option<PathBuf>,
    microduck_socket: Option<PathBuf>,
    microduck_agent_socket: Option<PathBuf>,
    allow_motion: bool,
) -> anyhow::Result<()> {
    if microduck_agent_socket.is_some() != allow_motion
        || (allow_motion && microduck_socket.is_none())
    {
        bail!("motion requires explicit opt-in and both Microduck sockets");
    }
    let resource_profile = ResourceProfile::from_environment().map_err(anyhow::Error::msg)?;
    if principal.is_empty()
        || principal.len() > 64
        || !principal
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    {
        bail!("principal must have 1 to 64 ASCII letters, digits, dots, underscores or hyphens");
    }
    let (listener, cleanup) = bind_private(&socket)?;
    let control_path = control_socket_path(&socket).context("无法确定控制 socket 路径")?;
    let (control_listener, control_cleanup) = bind_private(&control_path)?;
    let owner = cleanup.owner;
    if control_cleanup.owner != owner {
        bail!("普通 socket 与控制 socket 的所有者必须一致");
    }
    let config = crate::commands::load_config()?;
    if config.robot.is_some() {
        bail!("headless mode requires an inspection-only configuration");
    }
    let diagnostic =
        RuntimeServices::inspect_storage_read_only(&config).context("无法只读检查运行存储")?;
    if diagnostic.reconciliation_required {
        return serve_storage_diagnostic(
            listener,
            control_listener,
            owner,
            principal,
            diagnostic,
            None,
        )
        .await;
    }
    let config_path = claw_config::Config::standard_paths(&std::env::current_dir()?).local;
    let profile = if microduck_agent_socket.is_some() {
        RuntimeProfile::PcAgent
    } else {
        RuntimeProfile::EmbeddedAgent
    };
    let data_root = crate::commands::configured_restart_directory(&config)?;
    std::fs::create_dir_all(&data_root).context("无法创建运行数据目录")?;
    let data_root = std::fs::canonicalize(&data_root).context("无法确认运行数据目录")?;
    if data_root
        .to_str()
        .is_none_or(|path| path.contains('\u{fffd}'))
    {
        bail!("无法无损解析运行数据目录，请使用有效的 UTF-8 路径");
    }
    let _restart_lease = claw_runtime::restart::RestartBudget::open(&data_root)
        .and_then(|budget| budget.register_current_process())
        .context("重启登记失败；请确认旧宿主已停止，并查看 claw restart-state 获取说明")?;
    let services_result = match (&microduck_socket, &microduck_agent_socket) {
        (Some(health), Some(agent)) => {
            RuntimeServices::start_with_microduck_motion(
                &config,
                profile,
                health.clone(),
                agent.clone(),
            )
            .await
        }
        (Some(path), None) => {
            RuntimeServices::start_with_microduck(&config, profile, path.clone()).await
        }
        (None, None) => RuntimeServices::start(&config, profile).await,
        (None, Some(_)) => bail!("motion requires a health socket binding"),
    };
    let services = Arc::new(match services_result {
        Ok(services) => services,
        Err(failure @ claw_runtime::RuntimeServiceError::RecoveryRequired(_)) => {
            let startup_error = failure.to_string();
            let diagnostic =
                RuntimeServices::inspect_storage_read_only(&config).unwrap_or(diagnostic);
            return serve_storage_diagnostic(
                listener,
                control_listener,
                owner,
                principal,
                diagnostic,
                Some(startup_error),
            )
            .await;
        }
        Err(failure) => return Err(failure.into()),
    });
    if services.data_root() != data_root.as_path() {
        bail!("运行数据目录在启动期间发生变化，未启动在线服务");
    }
    if services.reconciliation_required() {
        drop(services);
        let diagnostic = RuntimeServices::inspect_storage_read_only(&config)
            .context("无法只读检查恢复后的运行存储")?;
        return serve_storage_diagnostic(
            listener,
            control_listener,
            owner,
            principal,
            diagnostic,
            None,
        )
        .await;
    }
    let offline = model_socket.is_none() || resource_profile == ResourceProfile::Diagnostic;
    let provider_socket = if resource_profile == ResourceProfile::Diagnostic {
        None
    } else {
        model_socket.clone()
    };
    let provider = provider::selected(provider_socket.as_deref());
    let controller = Arc::new(RuntimeController::new(
        config_path,
        config,
        provider,
        services.runtime_bindings(),
        Arc::new(move |_| Ok(provider::selected(provider_socket.as_deref()))),
    )?);
    if !offline {
        controller
            .current()
            .default_model_context()
            .ensure_model_input_capacity()?;
    }
    let thread_id = format!("headless:{principal}");
    services
        .session_manager()
        .ensure_session(&thread_id, &principal)
        .await?;
    let facade = RuntimeFacade::new(controller, services);
    if microduck_agent_socket.is_some() {
        facade
            .bind_microduck_operator(&thread_id, &principal, owner)
            .await?;
    }
    facade.initialize().await?;
    let host = Arc::new(Host {
        facade: Arc::clone(&facade),
        owner,
        principal,
        thread_id,
        offline,
        resource_profile,
        microduck_socket,
        model_socket,
        resource_recovery: Mutex::new(ResourceRecovery::default()),
        operator: Mutex::new(()),
        subscriptions: Semaphore::new(SUBSCRIPTIONS),
        storage_queries: Semaphore::new(1),
    });
    let capacity = Arc::new(Semaphore::new(CONNECTIONS));
    let control_capacity = Arc::new(Semaphore::new(CONTROL_CONNECTIONS));
    let mut tasks = tokio::task::JoinSet::new();
    if resource_profile != ResourceProfile::Diagnostic {
        let monitor = Arc::clone(&host);
        tasks.spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                let peer = {
                    let recovery = monitor.resource_recovery.lock().await;
                    recovery.peer
                };
                if let Some((pid, ticks, profile)) = peer {
                    let _ = monitor
                        .resource_status(Some(pid), Some(ticks), Some(profile), None)
                        .await;
                }
            }
        });
    }
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let interrupt = tokio::signal::ctrl_c();
    tokio::pin!(interrupt);
    let result = loop {
        tokio::select! {
            signal = &mut interrupt => break signal,
            _ = terminate.recv() => break Ok(()),
            _ = tasks.join_next(), if !tasks.is_empty() => {},
            incoming = async {
                tokio::select! {
                    result = listener.accept() => result.map(|(stream, _)| (stream, false)),
                    result = control_listener.accept() => result.map(|(stream, _)| (stream, true)),
                }
            } => {
                let (stream, control_only) = match incoming {
                    Ok(connection) => connection,
                    Err(error) => break Err(error),
                };
                let credential = match stream.peer_cred() {
                    Ok(credential) if credential.uid() == owner => credential,
                    _ => continue,
                };
                let peer_pid = credential.pid().and_then(|pid| u32::try_from(pid).ok());
                let slots = if control_only { &control_capacity } else { &capacity };
                if let Ok(permit) = Arc::clone(slots).try_acquire_owned() {
                    let host = Arc::clone(&host);
                    tasks.spawn(async move {
                        let _permit = permit;
                        if let Err(error) = host.handle(stream, control_only, peer_pid).await {
                            tracing::debug!(%error, "headless client closed");
                        }
                    });
                }
            }
        }
    };
    drop(listener);
    drop(control_listener);
    let shutdown = facade.shutdown().await;
    tasks.shutdown().await;
    result?;
    shutdown?;
    Ok(())
}

struct SocketCleanup {
    path: PathBuf,
    owner: u32,
    device: u64,
    inode: u64,
}

impl Drop for SocketCleanup {
    fn drop(&mut self) {
        if std::fs::symlink_metadata(&self.path)
            .is_ok_and(|metadata| metadata.dev() == self.device && metadata.ino() == self.inode)
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn bind_private(path: &Path) -> anyhow::Result<(UnixListener, SocketCleanup)> {
    let name = path
        .file_name()
        .context("expected a Unix socket file name")?;
    let parent = path
        .parent()
        .context("expected a private socket directory")?;
    let parent = parent
        .canonicalize()
        .context("resolve private socket directory")?;
    let directory = std::fs::metadata(&parent)?;
    if !directory.is_dir() || directory.mode() & 0o077 != 0 {
        bail!("socket directory must be private (mode 0700)");
    }
    let path = parent.join(name);
    let listener = UnixListener::bind(&path)
        .context("bind socket (remove an obsolete socket after checking the service is stopped)")?;
    let metadata = std::fs::symlink_metadata(&path)?;
    let cleanup = SocketCleanup {
        path,
        owner: metadata.uid(),
        device: metadata.dev(),
        inode: metadata.ino(),
    };
    if !metadata.file_type().is_socket() || cleanup.owner != directory.uid() {
        bail!("socket and its private directory must have the same owner");
    }
    std::fs::set_permissions(&cleanup.path, std::fs::Permissions::from_mode(0o600))?;
    Ok((listener, cleanup))
}

#[derive(Serialize)]
struct StorageDiagnosticReply {
    mode: &'static str,
    reconciliation_required: bool,
    storage_diagnostic: claw_runtime::StorageStartupDiagnostic,
    #[serde(skip_serializing_if = "Option::is_none")]
    startup_error: Option<String>,
}

async fn serve_storage_diagnostic(
    listener: UnixListener,
    control_listener: UnixListener,
    owner: u32,
    principal: String,
    storage_diagnostic: claw_runtime::StorageStartupDiagnostic,
    startup_error: Option<String>,
) -> anyhow::Result<()> {
    let diagnostic = Arc::new(StorageDiagnosticReply {
        mode: "storage_recovery",
        reconciliation_required: true,
        storage_diagnostic,
        startup_error,
    });
    let principal = Arc::new(principal);
    let capacity = Arc::new(Semaphore::new(CONNECTIONS));
    let control_capacity = Arc::new(Semaphore::new(CONTROL_CONNECTIONS));
    let mut tasks = tokio::task::JoinSet::new();
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let interrupt = tokio::signal::ctrl_c();
    tokio::pin!(interrupt);
    let result = loop {
        tokio::select! {
            signal = &mut interrupt => break signal,
            _ = terminate.recv() => break Ok(()),
            _ = tasks.join_next(), if !tasks.is_empty() => {},
            incoming = async {
                tokio::select! {
                    result = listener.accept() => result.map(|(stream, _)| (stream, false)),
                    result = control_listener.accept() => result.map(|(stream, _)| (stream, true)),
                }
            } => {
                let (stream, control_only) = match incoming {
                    Ok(connection) => connection,
                    Err(error) => break Err(error),
                };
                if !stream.peer_cred().is_ok_and(|credential| credential.uid() == owner) {
                    continue;
                }
                let slots = if control_only { &control_capacity } else { &capacity };
                if let Ok(permit) = Arc::clone(slots).try_acquire_owned() {
                    let principal = Arc::clone(&principal);
                    let diagnostic = Arc::clone(&diagnostic);
                    tasks.spawn(async move {
                        let _permit = permit;
                        if let Err(error) = handle_storage_diagnostic(stream, &principal, &diagnostic).await {
                            tracing::debug!(%error, "static diagnostic client closed");
                        }
                    });
                }
            }
        }
    };
    drop(listener);
    drop(control_listener);
    tasks.shutdown().await;
    result?;
    Ok(())
}

async fn handle_storage_diagnostic(
    mut stream: UnixStream,
    principal: &str,
    diagnostic: &StorageDiagnosticReply,
) -> anyhow::Result<()> {
    let bytes =
        match tokio::time::timeout(IO_TIMEOUT, read_frame(&mut stream, REQUEST_BYTES)).await? {
            Ok(bytes) => bytes,
            Err(failure) if failure.kind() == io::ErrorKind::InvalidData => {
                return write_frame(
                    &mut stream,
                    HostFrameKind::Error,
                    error("invalid_request", "invalid request frame length"),
                )
                .await;
            }
            Err(failure) => return Err(failure.into()),
        };
    let (request, budget) = match parse_host_request(&bytes) {
        Ok(request) => request,
        Err(failure) => return write_frame(&mut stream, HostFrameKind::Error, failure).await,
    };
    if request.principal != principal {
        return write_frame(
            &mut stream,
            HostFrameKind::Error,
            error("forbidden", "unrecognized protocol or principal"),
        )
        .await;
    }
    if budget.is_some() && request.op != Operation::Start {
        return write_frame(
            &mut stream,
            HostFrameKind::Error,
            error("invalid_request", "预算协议仅支持提交新请求"),
        )
        .await;
    }
    if request.op == Operation::Runtime {
        if let Err(failure) = parse_runtime_options(&request.body) {
            return write_frame(&mut stream, HostFrameKind::Error, failure).await;
        }
        return write_frame(&mut stream, HostFrameKind::Result, diagnostic).await;
    }
    let mut failure = error(
        "recovery_required",
        "存储需要核对，暂不接受任务；请读取 /v1/runtime 的静态诊断",
    );
    failure.recovery_required = true;
    write_frame(&mut stream, HostFrameKind::Error, failure).await
}

impl Host {
    async fn handle(
        &self,
        mut stream: UnixStream,
        control_only: bool,
        peer_pid: Option<u32>,
    ) -> anyhow::Result<()> {
        let received_at = Instant::now();
        let bytes =
            match tokio::time::timeout(IO_TIMEOUT, read_frame(&mut stream, REQUEST_BYTES)).await? {
                Ok(bytes) => bytes,
                Err(failure) if failure.kind() == io::ErrorKind::InvalidData => {
                    return write_frame(
                        &mut stream,
                        HostFrameKind::Error,
                        error("invalid_request", "invalid request frame length"),
                    )
                    .await;
                }
                Err(failure) => return Err(failure.into()),
            };
        let (request, wire_budget) = match parse_host_request(&bytes) {
            Ok(request) => request,
            Err(failure) => {
                return write_frame(&mut stream, HostFrameKind::Error, failure).await;
            }
        };
        if request.principal != self.principal {
            return write_frame(
                &mut stream,
                HostFrameKind::Error,
                error("forbidden", "unrecognized protocol or principal"),
            )
            .await;
        }
        if control_only && matches!(request.op, Operation::Start | Operation::SkillPreview) {
            return write_frame(
                &mut stream,
                HostFrameKind::Error,
                error("forbidden", "控制接口不接受新任务，请使用普通 socket"),
            )
            .await;
        }
        if wire_budget.is_some() && request.op != Operation::Start {
            return write_frame(
                &mut stream,
                HostFrameKind::Error,
                error("invalid_request", "预算协议仅支持提交新请求"),
            )
            .await;
        }
        if request.op == Operation::Events {
            let Ok(_subscription) = self.subscriptions.try_acquire() else {
                return write_frame(
                    &mut stream,
                    HostFrameKind::Error,
                    error("busy", "too many subscriptions"),
                )
                .await;
            };
            return self.events(&mut stream, &request.run_id).await;
        }
        let runtime_options = if request.op == Operation::Runtime {
            match parse_runtime_options(&request.body) {
                Ok(options) => options,
                Err(failure) => {
                    return write_frame(&mut stream, HostFrameKind::Error, failure).await;
                }
            }
        } else {
            RuntimeOptions::default()
        };
        let peer_profile = wire_budget
            .as_ref()
            .map(|budget| budget.resource_profile)
            .or(runtime_options.resource_profile);
        let peer_start_ticks = if self.resource_profile != ResourceProfile::Diagnostic
            && matches!(request.op, Operation::Runtime | Operation::Start)
        {
            peer_pid.and_then(|pid| claw_platform::resource::read_process_start_ticks(pid).ok())
        } else {
            None
        };
        let budget = if request.op == Operation::Start {
            let limits = self
                .facade
                .current_snapshot()
                .config
                .runtime
                .resources
                .clone();
            match make_budget(limits, received_at, wire_budget) {
                Ok(budget) => Some(budget),
                Err(error) => {
                    return write_frame(&mut stream, HostFrameKind::Error, error).await;
                }
            }
        } else {
            None
        };
        match self
            .request(
                request,
                budget,
                runtime_options.include_storage,
                RequestPeer {
                    pid: peer_pid,
                    start_ticks: peer_start_ticks,
                    profile: peer_profile,
                    stream: &stream,
                },
            )
            .await
        {
            Ok(data) => write_frame(&mut stream, HostFrameKind::Result, data).await,
            Err(error) => write_frame(&mut stream, HostFrameKind::Error, error).await,
        }
    }

    async fn request(
        &self,
        request: Request,
        budget: Option<TaskBudget>,
        include_storage: bool,
        peer: RequestPeer<'_>,
    ) -> Result<Reply<'_>, RuntimeErrorInfo> {
        use Operation::*;
        let RequestPeer {
            pid: peer_pid,
            start_ticks: peer_start_ticks,
            profile: peer_profile,
            stream: peer_stream,
        } = peer;

        if request.op == Runtime {
            let storage_status = if include_storage {
                let _permit = self
                    .storage_queries
                    .try_acquire()
                    .map_err(|_| error("busy", "存储状态正在读取，请稍后重试"))?;
                // The connection task remains alive after a client disconnects,
                // so its permit covers the underlying blocking scan as well.
                Some(self.facade.storage_status().await.map_err(|failure| {
                    let mut failure = facade_error(failure);
                    failure.message = format!("无法读取存储状态：{}", failure.message);
                    failure
                })?)
            } else {
                None
            };
            let runtime = self.facade.current_snapshot();
            let admission = self.facade.admission_snapshot();
            return Ok(Reply::Runtime(Box::new(RuntimeReply {
                snapshot_fingerprint: runtime.fingerprint.clone(),
                thread_id: &self.thread_id,
                microduck: runtime.microduck_manifest().cloned(),
                resource_limits: Some(runtime.config.runtime.resources.clone()),
                resource_status: self
                    .resource_status(peer_pid, peer_start_ticks, peer_profile, Some(peer_stream))
                    .await,
                resource_usage: if self.offline {
                    admission.diagnostic
                } else {
                    admission.ordinary
                },
                resource_usage_mode: if self.offline {
                    "diagnostic"
                } else {
                    "ordinary"
                },
                admission,
                model_context: runtime.default_model_context(),
                maintenance: self.facade.maintenance_status(),
                configuration: serde_json::json!({
                    "runtime": {
                        "max_terminal_requests": runtime.config.runtime.max_terminal_requests,
                        "terminal_retention_days": runtime.config.runtime.terminal_retention_days,
                    },
                    "memory": {"max_entries": runtime.config.memory.max_entries},
                    "agent": {
                        "max_concurrent_runs": runtime.config.agent.max_concurrent_runs,
                        "context_window": runtime.config.agent.context_window,
                        "max_tokens": runtime.config.agent.max_tokens,
                    },
                }),
                storage_status,
            })));
        }
        if request.op == Start {
            let command: CommandRequest = parse_body(request.body)?;
            if command.thread_id != self.thread_id {
                return Err(error("forbidden", "thread belongs to another principal"));
            }
            if command.request_id.len() > 96 {
                return Err(error("invalid_request", "request_id exceeds 96 bytes"));
            }
            let explicit = command.skill_invocations.is_some();
            let inspection = !explicit
                && command.user_message.trim() == provider::HEALTH_COMMAND
                && command.input_parts.is_empty();
            if self.offline && !inspection && !explicit {
                return Err(error(
                    "unavailable",
                    "离线模式接受 microduck health 或显式技能；在线模型须先验证服务组限制",
                ));
            }
            let diagnostic =
                inspection || (explicit && self.resource_profile == ResourceProfile::Diagnostic);
            if !diagnostic {
                let status = self
                    .resource_status(peer_pid, peer_start_ticks, peer_profile, Some(peer_stream))
                    .await;
                if !status.online_allowed {
                    return Err(error("unavailable", &status.message));
                }
            }
            let budget = budget.ok_or_else(|| error("invalid_request", "缺少受信请求期限"))?;
            let result = if diagnostic {
                self.facade
                    .start_read_only_with_budget(command, budget)
                    .await
            } else {
                self.facade.start_with_budget(command, budget).await
            };
            return result.map(Reply::Accepted).map_err(facade_error);
        }
        if request.op == RunDiagnostics {
            self.snapshot(&request.run_id).await?;
            return self
                .facade
                .run_diagnostics(&request.run_id, None)
                .await
                .map(|diagnostics| Reply::RunDiagnostics(Box::new(diagnostics)))
                .map_err(facade_error);
        }
        if request.op == Snapshot {
            return Ok(Reply::Snapshot(Box::new(
                self.snapshot(&request.run_id).await?,
            )));
        }
        if request.op == SkillPreview {
            let preview: claw_api::host::HostSkillPreview = parse_body(request.body)?;
            return self
                .facade
                .preview_skills(&preview.agent_id, &preview.invocations)
                .await
                .map(Reply::SkillPreview)
                .map_err(facade_error);
        }
        let _operator = self.operator.lock().await;
        let snapshot = self.snapshot(&request.run_id).await?;
        match request.op {
            Confirm => {
                let confirmation: Confirmation = parse_body(request.body)?;
                if snapshot.state != RunLifecycleState::WaitingConfirmation
                    || snapshot.pending_action.is_none()
                    || confirmation.sequence != snapshot.sequence
                    || confirmation.snapshot_fingerprint != snapshot.snapshot_fingerprint
                {
                    return Err(error(
                        "conflict",
                        "confirmation does not match the current pending action",
                    ));
                }
                self.facade
                    .resume(&snapshot.run_id, confirmation.approved)
                    .await
                    .map(Reply::Accepted)
                    .map_err(facade_error)
            }
            Cancel => {
                let cancellation: Cancellation = parse_body(request.body)?;
                if cancellation.reason.trim().is_empty() || cancellation.reason.len() > 512 {
                    return Err(error(
                        "invalid_request",
                        "cancel reason must have 1 to 512 bytes",
                    ));
                }
                self.facade
                    .cancel(&snapshot.run_id, &cancellation.reason)
                    .await
                    .map_err(facade_error)?;
                Ok(Reply::Empty)
            }
            Ack => {
                self.facade
                    .acknowledge(&snapshot.run_id)
                    .await
                    .map_err(facade_error)?;
                Ok(Reply::Empty)
            }
            _ => Err(error(
                "invalid_request",
                "operation is not valid for this connection",
            )),
        }
    }

    async fn snapshot(&self, run_id: &str) -> Result<RunSnapshot, RuntimeErrorInfo> {
        if run_id.is_empty() || run_id.len() > 96 {
            return Err(error("invalid_request", "invalid run_id"));
        }
        let snapshot = self
            .facade
            .get_run_snapshot(run_id)
            .await
            .map_err(facade_error)?;
        if snapshot.thread_id != self.thread_id {
            return Err(error("not_found", "run was not found for this principal"));
        }
        Ok(snapshot)
    }

    async fn resource_status(
        &self,
        peer_pid: Option<u32>,
        peer_start_ticks: Option<u64>,
        peer_profile: Option<ResourceProfile>,
        peer_stream: Option<&UnixStream>,
    ) -> HostResourceStatus {
        let mut status = self
            .check_resource_status(peer_pid, peer_start_ticks, peer_profile)
            .await;
        if self.resource_profile == ResourceProfile::Diagnostic || peer_profile.is_none() {
            return status;
        }
        if !status.online_allowed {
            clear_peer_dependent_status(&mut status);
        }
        let caller_live = match peer_stream {
            Some(stream) => socket_caller_is_live(stream).await,
            None => true,
        };
        if !caller_live {
            unverified_identity(&mut status, "网关连接已关闭；仅保留只读诊断");
        }
        let should_suspend = {
            let mut recovery = self.resource_recovery.lock().await;
            let was_failed = recovery.failed;
            if peer_stream.is_some()
                && caller_live
                && let (Some(pid), Some(ticks), Some(profile)) =
                    (peer_pid, peer_start_ticks, peer_profile)
            {
                recovery.peer = Some((pid, ticks, profile));
            }
            if !status.online_allowed && !recovery.failed {
                recovery.suspension_pending = true;
            }
            apply_resource_recovery(&mut recovery, &mut status, Instant::now());
            let should_suspend = recovery.suspension_pending && !recovery.suspending;
            if should_suspend {
                recovery.suspending = true;
            }
            if recovery.suspension_pending || recovery.suspending {
                recovery.failed = true;
                recovery.healthy_since = None;
                recovery.last_healthy = None;
                status.online_allowed = false;
            }
            if was_failed
                && !recovery.failed
                && !recovery.suspension_pending
                && !recovery.suspending
                && status.online_allowed
                && let Err(failure) = self.facade.resume_optional_work().await
            {
                tracing::error!(%failure, "恢复新任务失败");
                recovery.failed = true;
                recovery.healthy_since = None;
                recovery.last_healthy = None;
                status.online_allowed = false;
                status.message = "资源条件已稳定，但新任务尚未恢复；只读诊断仍可用".into();
            }
            should_suspend
        };
        if should_suspend {
            let result = self
                .facade
                .suspend_optional_work("服务组资源条件不满足")
                .await;
            let mut recovery = self.resource_recovery.lock().await;
            recovery.suspending = false;
            recovery.suspension_pending = result.is_err();
            if let Err(failure) = result {
                tracing::error!(%failure, "无法保存暂停状态，将继续重试");
                status.message = "资源条件失效且暂停状态未能保存；正在重试，只读诊断仍可用".into();
            }
        }
        status
    }

    async fn check_resource_status(
        &self,
        peer_pid: Option<u32>,
        peer_start_ticks: Option<u64>,
        peer_profile: Option<ResourceProfile>,
    ) -> HostResourceStatus {
        use claw_platform::resource::{
            Controller, is_same_group, read_available_memory_bytes, read_group_constraints,
            read_process_start_ticks, read_system_swap_total_bytes, shares_controller_group,
            shares_memory_group,
        };

        let mut status = HostResourceStatus {
            profile: self.resource_profile,
            online_allowed: false,
            memory_limit_bytes: None,
            memory_available_bytes: None,
            pids_limit: None,
            daemon_isolated: None,
            peer_shares_memory_group: None,
            peer_profile_matches: peer_profile.map(|profile| profile == self.resource_profile),
            swap_disabled: None,
            message: "诊断模式只允许只读健康查询；服务组限制尚未验证".into(),
        };
        if self.resource_profile == ResourceProfile::Diagnostic {
            return status;
        }
        if status.peer_profile_matches == Some(false) {
            status.message = "网关与宿主的 FSQ_RESOURCE_PROFILE 不一致".into();
            return status;
        }
        if peer_profile.is_none() {
            status.message = "尚未确认网关的资源配置；仅保留只读诊断".into();
            return status;
        }
        let Some(peer_pid) = peer_pid else {
            status.message = "无法确认网关进程身份；仅保留只读诊断".into();
            return status;
        };
        let Some(peer_start_ticks) = peer_start_ticks else {
            status.message = "无法读取网关进程启动标识；仅保留只读诊断".into();
            return status;
        };
        if read_process_start_ticks(peer_pid).ok() != Some(peer_start_ticks) {
            status.message = "网关进程身份已变化；仅保留只读诊断".into();
            return status;
        }
        let Some((mut model_stream, model_pid)) =
            socket_peer(self.model_socket.as_deref(), Some(self.owner)).await
        else {
            status.message = "无法确认模型网关进程身份；仅保留只读诊断".into();
            return status;
        };
        if model_pid != peer_pid {
            status.message = "模型 socket 与请求网关的进程身份不一致；仅保留只读诊断".into();
            return status;
        }
        let Some((mut daemon_stream, daemon_pid)) =
            socket_peer(self.microduck_socket.as_deref(), None).await
        else {
            status.message = "无法确认 robotd 进程身份；仅保留只读诊断".into();
            return status;
        };
        let Ok(daemon_start_ticks) = read_process_start_ticks(daemon_pid) else {
            status.message = "无法读取 robotd 进程启动标识；仅保留只读诊断".into();
            return status;
        };
        if !matches!(
            tokio::time::timeout(
                IO_TIMEOUT,
                claw_device_bridge::microduck::exchange_health(&mut daemon_stream)
            )
            .await,
            Ok(Ok(_))
        ) || read_process_start_ticks(daemon_pid).ok() != Some(daemon_start_ticks)
        {
            status.message = "robotd 只读查询不可用或进程身份已变化；仅保留只读诊断".into();
            return status;
        }
        status.daemon_isolated = is_same_group(daemon_pid).ok().map(|same| !same);
        if status.daemon_isolated != Some(true) {
            status.message = "无法确认 robotd 与服务组隔离；仅保留只读诊断".into();
            return status;
        }
        let Ok(groups) = read_group_constraints() else {
            status.message = "无法读取服务组限制；仅保留只读诊断".into();
            return status;
        };
        let runtime = self.facade.current_snapshot();
        let limits = &runtime.config.runtime.resources.os_memory;
        let group_budget = match self.resource_profile {
            ResourceProfile::Full => limits.full_group_bytes,
            ResourceProfile::Restricted => limits.limited_group_bytes,
            ResourceProfile::Diagnostic => return status,
        };
        status.memory_available_bytes = read_available_memory_bytes().ok();
        let enough_memory = group_budget
            .checked_add(limits.system_reserve_bytes)
            .zip(status.memory_available_bytes)
            .is_some_and(|(required, available)| available >= required);
        if !enough_memory {
            status.message = "可用内存不足或无法读取；仅保留只读诊断".into();
            return status;
        }
        let Some(memory) = groups.memory else {
            status.message = "无法确认服务组内存上限；仅保留只读诊断".into();
            return status;
        };
        let shared_memory = memory.ancestors.iter().find(|ancestor| {
            ancestor.limit_available
                && ancestor
                    .limit_bytes
                    .is_some_and(|limit| limit <= group_budget)
                && shares_memory_group(peer_pid, &ancestor.cgroup_path).is_ok_and(|shared| shared)
                && shares_memory_group(model_pid, &ancestor.cgroup_path).is_ok_and(|shared| shared)
        });
        status.peer_shares_memory_group = shared_memory.map(|_| true);
        let Some(shared_memory) = shared_memory else {
            status.message = "无法确认宿主与网关共享合格的内存上限；仅保留只读诊断".into();
            return status;
        };
        status.memory_limit_bytes = shared_memory.limit_bytes;
        let system_swap = read_system_swap_total_bytes().ok();
        status.swap_disabled = if system_swap == Some(0) {
            Some(true)
        } else {
            let disabled = memory.ancestors.iter().any(|ancestor| {
                ancestor.swap_limit_available
                    && ancestor.swap_limit_bytes == Some(0)
                    && shares_memory_group(peer_pid, &ancestor.cgroup_path)
                        .is_ok_and(|shared| shared)
                    && shares_memory_group(model_pid, &ancestor.cgroup_path)
                        .is_ok_and(|shared| shared)
            });
            if disabled { Some(true) } else { None }
        };
        if status.swap_disabled != Some(true) {
            status.message = "无法确认服务组禁用交换空间；仅保留只读诊断".into();
            return status;
        }
        let Some(pids) = groups.pids else {
            status.message = "无法确认服务组进程数上限；仅保留只读诊断".into();
            return status;
        };
        status.pids_limit = pids
            .ancestors
            .iter()
            .filter(|ancestor| ancestor.limit_available)
            .filter_map(|ancestor| {
                let limit = ancestor.limit?;
                (shares_controller_group(peer_pid, Controller::Pids, &ancestor.cgroup_path)
                    .is_ok_and(|shared| shared)
                    && shares_controller_group(model_pid, Controller::Pids, &ancestor.cgroup_path)
                        .is_ok_and(|shared| shared))
                .then_some(limit)
            })
            .min();
        if status.pids_limit.is_none() {
            status.message = "无法确认宿主与网关共享进程数上限；仅保留只读诊断".into();
            return status;
        }
        if !model_identity_ping(&mut model_stream).await
            || read_process_start_ticks(peer_pid).ok() != Some(peer_start_ticks)
            || read_process_start_ticks(daemon_pid).ok() != Some(daemon_start_ticks)
        {
            unverified_identity(&mut status, "进程身份或连接活性无法确认；仅保留只读诊断");
            return status;
        }
        status.online_allowed = status.peer_profile_matches == Some(true);
        status.message = if status.online_allowed {
            "已核对当前服务组限制和控制域；运行期间仍需持续复核".into()
        } else {
            "尚未确认网关的资源配置；仅保留只读诊断".into()
        };
        status
    }

    async fn events(&self, stream: &mut UnixStream, run_id: &str) -> anyhow::Result<()> {
        let limits = self
            .facade
            .current_snapshot()
            .config
            .runtime
            .resources
            .clone();
        let mut events = self.facade.subscribe();
        let mut snapshot = match self.snapshot(run_id).await {
            Ok(snapshot) => snapshot,
            Err(error) => return write_frame(stream, HostFrameKind::Error, error).await,
        };
        write_frame(stream, HostFrameKind::Snapshot, &snapshot).await?;
        let mut byte = [0];
        while !snapshot.state.is_terminal() {
            tokio::select! {
                _ = stream.read(&mut byte) => break,
                result = events.recv() => match result {
                    Ok(event) if event.run_id.as_deref() == Some(run_id) && event.sequence > snapshot.sequence => {
                        if snapshot.sequence.checked_add(1) != Some(event.sequence) {
                            snapshot = self.recover_events(stream, snapshot, &limits).await?;
                        }
                        if event.sequence <= snapshot.sequence { continue; }
                        if snapshot.sequence.checked_add(1) != Some(event.sequence) {
                            snapshot = self.refresh(stream, run_id).await?;
                            continue;
                        }
                        write_frame(stream, HostFrameKind::Event, &event).await?;
                        snapshot.sequence = event.sequence;
                        snapshot.state = event.state;
                    }
                    Ok(_) => {},
                    Err(broadcast::error::RecvError::Lagged(_)) => snapshot = self.recover_events(stream, snapshot, &limits).await?,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
        Ok(())
    }

    async fn recover_events(
        &self,
        stream: &mut UnixStream,
        mut snapshot: RunSnapshot,
        limits: &ResourceLimits,
    ) -> anyhow::Result<RunSnapshot> {
        loop {
            let _page_reservation = match self
                .facade
                .reserve_run_bytes(&snapshot.run_id, limits.event_page_bytes.saturating_mul(2))
                .await
            {
                Ok(Some(reservation)) => reservation,
                Ok(None) => return self.refresh(stream, &snapshot.run_id).await,
                Err(_) => {
                    write_frame(
                        stream,
                        HostFrameKind::Error,
                        error(
                            "resource_limit",
                            "事件读取额度已满；请重新连接并查询原 run_id",
                        ),
                    )
                    .await?;
                    bail!("event page memory reservation failed");
                }
            };
            // The facade returns only after the bounded page's read transaction
            // has ended; no database transaction is held while writing.
            let page = match self
                .facade
                .runtime_events_page(
                    &snapshot.run_id,
                    snapshot.sequence,
                    limits.event_page_rows,
                    limits.event_page_bytes,
                )
                .await
            {
                Ok(page) => page,
                Err(failure) => {
                    write_frame(stream, HostFrameKind::Error, facade_error(failure)).await?;
                    bail!("durable event page unavailable after an event gap");
                }
            };
            if page.resync_required {
                return self.refresh(stream, &snapshot.run_id).await;
            }
            let had_events = !page.events.is_empty();
            for event in page.events {
                if event.run_id.as_deref() != Some(snapshot.run_id.as_str())
                    || snapshot.sequence.checked_add(1) != Some(event.sequence)
                {
                    return self.refresh(stream, &snapshot.run_id).await;
                }
                write_frame(stream, HostFrameKind::Event, &event).await?;
                snapshot.sequence = event.sequence;
                snapshot.state = event.state;
            }
            if page.next_sequence != snapshot.sequence || (page.has_more && !had_events) {
                return self.refresh(stream, &snapshot.run_id).await;
            }
            if !page.has_more {
                break;
            }
        }

        // ACK or a new event may race with page delivery. The broadcast was
        // subscribed before the first snapshot; refresh if durable state has
        // advanced and discard duplicates when the receiver catches up.
        let current = match self.snapshot(&snapshot.run_id).await {
            Ok(current) => current,
            Err(failure) => {
                write_frame(stream, HostFrameKind::Error, &failure).await?;
                bail!("durable snapshot unavailable after an event gap");
            }
        };
        if current.sequence > snapshot.sequence {
            write_frame(stream, HostFrameKind::Snapshot, &current).await?;
            return Ok(current);
        }
        Ok(snapshot)
    }

    async fn refresh(&self, stream: &mut UnixStream, run_id: &str) -> anyhow::Result<RunSnapshot> {
        match self.snapshot(run_id).await {
            Ok(snapshot) => {
                write_frame(stream, HostFrameKind::Snapshot, &snapshot).await?;
                Ok(snapshot)
            }
            Err(error) => {
                write_frame(stream, HostFrameKind::Error, &error).await?;
                bail!("durable snapshot unavailable after an event gap");
            }
        }
    }
}

async fn socket_peer(path: Option<&Path>, expected_uid: Option<u32>) -> Option<(UnixStream, u32)> {
    let path = path?;
    let private_parent = if let Some(uid) = expected_uid {
        let directory = path.parent()?.canonicalize().ok()?;
        let metadata = std::fs::metadata(&directory).ok()?;
        if !metadata.is_dir() || metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
            return None;
        }
        Some((directory, metadata))
    } else {
        None
    };
    let before = std::fs::metadata(path).ok()?;
    if !before.file_type().is_socket() || expected_uid.is_some_and(|uid| uid != before.uid()) {
        return None;
    }
    let stream = tokio::time::timeout(IO_TIMEOUT, UnixStream::connect(path))
        .await
        .ok()?
        .ok()?;
    let credential = stream.peer_cred().ok()?;
    let after = std::fs::metadata(path).ok()?;
    if !after.file_type().is_socket()
        || before.dev() != after.dev()
        || before.ino() != after.ino()
        || before.uid() != after.uid()
        || before.mode() != after.mode()
        || credential.uid() != before.uid()
    {
        return None;
    }
    if let Some((directory, before)) = private_parent {
        let after = std::fs::metadata(directory).ok()?;
        if !after.is_dir()
            || before.dev() != after.dev()
            || before.ino() != after.ino()
            || before.uid() != after.uid()
            || before.mode() != after.mode()
        {
            return None;
        }
    }
    let pid = credential
        .pid()
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|pid| *pid != 0)?;
    Some((stream, pid))
}

async fn model_identity_ping(stream: &mut UnixStream) -> bool {
    // Create the challenge only after the resource group has been sampled.
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let mut reply = [0u8; MODEL_IDENTITY_NONCE_BYTES + 1];
    matches!(
        tokio::time::timeout(IO_TIMEOUT, async {
            stream.write_all(MODEL_IDENTITY_PING_PREFIX).await?;
            stream.write_all(nonce.as_bytes()).await?;
            stream.write_all(b"\n").await?;
            stream.read_exact(&mut reply).await?;
            Ok::<(), io::Error>(())
        })
        .await,
        Ok(Ok(()))
    ) && &reply[..MODEL_IDENTITY_NONCE_BYTES] == nonce.as_bytes()
        && reply[MODEL_IDENTITY_NONCE_BYTES] == b'\n'
}

async fn socket_caller_is_live(stream: &UnixStream) -> bool {
    match tokio::time::timeout(Duration::from_millis(2), stream.readable()).await {
        Err(_) => true,
        Ok(Err(_)) => false,
        Ok(Ok(())) => {
            let mut byte = [0];
            matches!(stream.try_read(&mut byte), Err(error) if error.kind() == io::ErrorKind::WouldBlock)
        }
    }
}

fn clear_peer_dependent_status(status: &mut HostResourceStatus) {
    status.daemon_isolated = None;
    status.peer_shares_memory_group = None;
    status.memory_limit_bytes = None;
    status.pids_limit = None;
    status.swap_disabled = None;
}

fn unverified_identity(status: &mut HostResourceStatus, message: &str) {
    status.online_allowed = false;
    clear_peer_dependent_status(status);
    status.message = message.into();
}

fn apply_resource_recovery(
    recovery: &mut ResourceRecovery,
    status: &mut HostResourceStatus,
    now: Instant,
) {
    if !status.online_allowed {
        recovery.failed = true;
        recovery.healthy_since = None;
        recovery.last_healthy = None;
    } else if recovery.failed {
        if recovery
            .last_healthy
            .is_none_or(|last| now.saturating_duration_since(last) > Duration::from_secs(2))
        {
            recovery.healthy_since = Some(now);
        }
        recovery.last_healthy = Some(now);
        if recovery
            .healthy_since
            .is_some_and(|since| now.saturating_duration_since(since) >= Duration::from_secs(60))
        {
            recovery.failed = false;
            recovery.healthy_since = None;
            recovery.last_healthy = None;
        } else {
            status.online_allowed = false;
            status.message = "资源条件正在恢复，需连续稳定 60 秒；当前仅提供只读诊断".into();
        }
    }
}

fn make_budget(
    mut limits: ResourceLimits,
    received_at: Instant,
    wire: Option<HostBudget>,
) -> Result<TaskBudget, RuntimeErrorInfo> {
    limits.run.max_duration_ms = limits.run.max_duration_ms.min(MAX_TASK_DURATION_MS);
    if let Some(wire) = wire {
        let now = Instant::now();
        let clock = claw_platform::resource::read_boot_clock()
            .map_err(|_| error("unavailable", "无法读取系统运行时间，暂时不能提交请求"))?;
        budget_from_clock(limits, wire, clock, now)
    } else {
        TaskBudget::new(limits, received_at)
            .map_err(|_| error("invalid_request", "请求预算无效，请检查运行时配置"))
    }
}

fn budget_from_clock(
    mut limits: ResourceLimits,
    wire: HostBudget,
    clock: claw_platform::resource::BootClock,
    now: Instant,
) -> Result<TaskBudget, RuntimeErrorInfo> {
    let duration = wire
        .deadline_uptime_ms
        .checked_sub(wire.received_uptime_ms)
        .filter(|duration| *duration > 0 && *duration <= MAX_TASK_DURATION_MS)
        .ok_or_else(|| error("invalid_request", "请求期限无效"))?;
    if wire.boot_id != clock.boot_id || wire.received_uptime_ms > clock.uptime_ms {
        return Err(error("invalid_request", "请求时间与当前系统不匹配"));
    }
    limits.run.max_duration_ms = limits.run.max_duration_ms.min(duration);
    if limits.run.max_duration_ms <= limits.recovery_reserved_ms {
        return Err(error("timeout", "剩余期限不足，无法安全启动请求"));
    }
    let elapsed = clock
        .uptime_ms
        .saturating_sub(wire.received_uptime_ms)
        .saturating_add(BOOT_CLOCK_PRECISION_MS);
    if elapsed >= limits.run.max_duration_ms - limits.recovery_reserved_ms {
        return Err(error(
            "timeout",
            "执行期限已到，需保留恢复时间；请查询原 run_id 或使用原 request_id 重试",
        ));
    }
    let received_at = now
        .checked_sub(Duration::from_millis(elapsed))
        .ok_or_else(|| error("invalid_request", "请求时间无效"))?;
    TaskBudget::new(limits, received_at)
        .map_err(|_| error("invalid_request", "请求预算无效，请检查运行时配置"))
}

fn error(code: &str, message: &str) -> RuntimeErrorInfo {
    RuntimeErrorInfo {
        code: code.to_string(),
        message: message.to_string(),
        retryable: code == "busy",
        recovery_required: false,
        audit_reference: None,
    }
}

fn facade_error(error: claw_runtime::RuntimeFacadeError) -> RuntimeErrorInfo {
    error.runtime_error_info()
}

fn parse_body<T: serde::de::DeserializeOwned>(body: Value) -> Result<T, RuntimeErrorInfo> {
    serde_json::from_value(body).map_err(|_| error("invalid_request", "invalid operation body"))
}

fn parse_runtime_options(body: &Value) -> Result<RuntimeOptions, RuntimeErrorInfo> {
    if body.is_null() {
        Ok(RuntimeOptions::default())
    } else {
        parse_body(body.clone())
    }
}

fn parse_host_request(bytes: &[u8]) -> Result<(Request, Option<HostBudget>), RuntimeErrorInfo> {
    #[derive(serde::Deserialize)]
    struct Version {
        version: u8,
    }
    let envelope = match serde_json::from_slice::<Version>(bytes) {
        Ok(Version {
            version: HOST_PROTOCOL_VERSION,
        }) => serde_json::from_slice::<Request>(bytes).map(|request| (request, None)),
        Ok(Version {
            version: HOST_BUDGET_PROTOCOL_VERSION,
        }) => serde_json::from_slice::<HostRequestV2>(bytes).map(|request| {
            (
                Request {
                    version: HOST_BUDGET_PROTOCOL_VERSION,
                    principal: request.principal,
                    op: request.op,
                    run_id: request.run_id,
                    body: request.body,
                },
                Some(request.budget),
            )
        }),
        _ => {
            return Err(error(
                "invalid_request",
                "invalid request frame or unsupported version",
            ));
        }
    };
    envelope.map_err(|_| error("invalid_request", "invalid request frame"))
}

async fn read_frame(stream: &mut UnixStream, limit: usize) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    BufReader::with_capacity(4096, stream)
        .take((limit + 1) as u64)
        .read_until(b'\n', &mut data)
        .await?;
    if data.len() > limit || data.last() != Some(&b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid frame length",
        ));
    }
    Ok(data)
}

async fn write_frame(
    stream: &mut UnixStream,
    kind: HostFrameKind,
    data: impl Serialize,
) -> anyhow::Result<()> {
    let mut bytes = BoundedFrame::new(FRAME_BYTES);
    serde_json::to_writer(&mut bytes, &Frame { kind, data })?;
    bytes.write_all(b"\n")?;
    tokio::time::timeout(IO_TIMEOUT, stream.write_all(&bytes.0)).await??;
    Ok(())
}

struct BoundedFrame(Vec<u8>, usize);

impl BoundedFrame {
    fn new(limit: usize) -> Self {
        Self(Vec::new(), limit.min(FRAME_BYTES))
    }
}

impl Write for BoundedFrame {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.1.saturating_sub(self.0.len()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "outbound frame exceeds limit",
            ));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claw_api::budget::BudgetPhase;
    use claw_platform::resource::BootClock;

    fn wire() -> HostBudget {
        HostBudget {
            boot_id: "boot".into(),
            received_uptime_ms: 20_000,
            deadline_uptime_ms: 55_000,
            resource_profile: claw_api::host::ResourceProfile::Diagnostic,
        }
    }

    fn clock() -> BootClock {
        BootClock {
            boot_id: "boot".into(),
            uptime_ms: 20_100,
        }
    }

    #[test]
    fn budget_counts_transfer_time_and_keeps_shorter_configured_limit() {
        let mut limits = ResourceLimits::default();
        limits.run.max_duration_ms = 20_000;
        let budget = budget_from_clock(limits, wire(), clock(), Instant::now()).unwrap();
        assert!(budget.remaining(BudgetPhase::Recovery) <= Duration::from_millis(19_890));
        assert!(budget.remaining(BudgetPhase::Ordinary) <= Duration::from_millis(14_890));
    }

    #[test]
    fn budget_rejects_wrong_boot_future_and_invalid_deadline() {
        let limits = ResourceLimits::default();
        let mut wrong_boot = wire();
        wrong_boot.boot_id = "other".into();
        assert!(budget_from_clock(limits.clone(), wrong_boot, clock(), Instant::now()).is_err());
        let mut future = wire();
        future.received_uptime_ms = 20_101;
        assert!(budget_from_clock(limits.clone(), future, clock(), Instant::now()).is_err());
        let mut extended = wire();
        extended.deadline_uptime_ms += 1;
        assert!(budget_from_clock(limits.clone(), extended, clock(), Instant::now()).is_err());
        let mut too_short = wire();
        too_short.deadline_uptime_ms = too_short.received_uptime_ms + 5_000;
        assert!(budget_from_clock(limits.clone(), too_short, clock(), Instant::now()).is_err());
        let spent_execution_window = BootClock {
            boot_id: "boot".into(),
            uptime_ms: 49_990,
        };
        assert!(budget_from_clock(limits, wire(), spent_execution_window, Instant::now()).is_err());
    }

    #[test]
    fn failed_group_recovers_only_after_continuous_healthy_observations() {
        let mut recovery = ResourceRecovery::default();
        let mut status = HostResourceStatus {
            profile: ResourceProfile::Full,
            online_allowed: false,
            memory_limit_bytes: None,
            memory_available_bytes: None,
            pids_limit: None,
            daemon_isolated: None,
            peer_shares_memory_group: None,
            peer_profile_matches: None,
            swap_disabled: None,
            message: String::new(),
        };
        let now = Instant::now();
        apply_resource_recovery(&mut recovery, &mut status, now);
        for second in 1..=60 {
            status.online_allowed = true;
            apply_resource_recovery(
                &mut recovery,
                &mut status,
                now + Duration::from_secs(second),
            );
            assert!(!status.online_allowed, "recovered too early at {second}s");
        }
        status.online_allowed = true;
        apply_resource_recovery(&mut recovery, &mut status, now + Duration::from_secs(61));
        assert!(status.online_allowed);

        status.online_allowed = false;
        apply_resource_recovery(&mut recovery, &mut status, now + Duration::from_secs(62));
        status.online_allowed = true;
        apply_resource_recovery(&mut recovery, &mut status, now + Duration::from_secs(63));
        status.online_allowed = true;
        apply_resource_recovery(&mut recovery, &mut status, now + Duration::from_secs(66));
        assert!(
            !status.online_allowed,
            "an unobserved gap must restart the timer"
        );
    }

    #[tokio::test]
    async fn identity_ping_requires_the_exact_fresh_nonce() {
        for mismatch in [false, true] {
            let (mut client, mut server) = UnixStream::pair().unwrap();
            let responder = tokio::spawn(async move {
                let mut request = [0; MODEL_IDENTITY_NONCE_BYTES + 3];
                server.read_exact(&mut request).await.unwrap();
                assert_eq!(&request[..2], MODEL_IDENTITY_PING_PREFIX);
                assert_eq!(request[MODEL_IDENTITY_NONCE_BYTES + 2], b'\n');
                if mismatch {
                    request[2] = if request[2] == b'0' { b'1' } else { b'0' };
                }
                server.write_all(&request[2..]).await.unwrap();
            });
            assert_eq!(model_identity_ping(&mut client).await, !mismatch);
            responder.await.unwrap();
        }
    }

    #[tokio::test]
    async fn closed_caller_is_not_reported_live() {
        let (client, server) = UnixStream::pair().unwrap();
        assert!(socket_caller_is_live(&client).await);
        drop(server);
        client.readable().await.unwrap();
        assert!(!socket_caller_is_live(&client).await);
    }

    #[tokio::test]
    async fn model_peer_requires_a_private_directory_and_matching_owner() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = directory.path().join("model.sock");
        let _listener = UnixListener::bind(&path).unwrap();
        let owner = std::fs::metadata(&path).unwrap().uid();
        assert!(socket_peer(Some(&path), Some(owner)).await.is_some());
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(socket_peer(Some(&path), Some(owner)).await.is_none());
        assert!(socket_peer(Some(&path), None).await.is_some());
    }
}
