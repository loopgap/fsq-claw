//! Headless presentation for the shared runtime facade.

use std::io::{self, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use claw_api::{CommandRequest, RunLifecycleState, RunSnapshot, RuntimeErrorInfo};
use claw_runtime::{
    RunAccepted, RuntimeController, RuntimeFacade, RuntimeProfile, RuntimeServices,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Mutex, Semaphore, broadcast};

mod provider;

const REQUEST_BYTES: usize = 256 * 1024;
const FRAME_BYTES: usize = 1024 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const CONNECTIONS: usize = 16;
const SUBSCRIPTIONS: usize = 8;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u8,
    principal: String,
    op: Operation,
    #[serde(default)]
    run_id: String,
    #[serde(default)]
    body: Value,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Runtime,
    Start,
    Snapshot,
    Confirm,
    Cancel,
    Ack,
    Events,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirmation {
    approved: bool,
    snapshot_fingerprint: String,
    sequence: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cancellation {
    reason: String,
}

#[derive(Serialize)]
struct Frame<T> {
    #[serde(rename = "type")]
    kind: &'static str,
    data: T,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Reply<'a> {
    Runtime {
        snapshot_fingerprint: String,
        thread_id: &'a str,
    },
    Accepted(RunAccepted),
    Snapshot(Box<RunSnapshot>),
    Empty,
}

struct Host {
    facade: Arc<RuntimeFacade>,
    principal: String,
    thread_id: String,
    offline: bool,
    // A checked confirmation cannot interleave with another operator command.
    operator: Mutex<()>,
    subscriptions: Semaphore,
}

pub(super) async fn serve(
    socket: PathBuf,
    principal: String,
    model_socket: Option<PathBuf>,
    microduck_socket: Option<PathBuf>,
) -> anyhow::Result<()> {
    if principal.is_empty()
        || principal.len() > 64
        || !principal
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    {
        bail!("principal must have 1 to 64 ASCII letters, digits, dots, underscores or hyphens");
    }
    let (listener, cleanup) = bind_private(&socket)?;
    let owner = cleanup.owner;
    let config = crate::commands::load_config()?;
    if config.robot.is_some() {
        bail!("headless mode requires an inspection-only configuration");
    }
    let config_path = claw_config::Config::standard_paths(&std::env::current_dir()?).local;
    let profile = RuntimeProfile::EmbeddedAgent;
    let services = Arc::new(match microduck_socket {
        Some(path) => RuntimeServices::start_with_microduck(&config, profile, path).await?,
        None => RuntimeServices::start(&config, profile).await?,
    });
    let offline = model_socket.is_none();
    let provider = provider::selected(model_socket.as_deref());
    let controller = Arc::new(RuntimeController::new(
        config_path,
        config,
        provider,
        services.runtime_bindings(),
        Arc::new(move |_| Ok(provider::selected(model_socket.as_deref()))),
    ));
    let thread_id = format!("headless:{principal}");
    services
        .session_manager()
        .ensure_session(&thread_id, &principal)
        .await?;
    let facade = RuntimeFacade::new(controller, services);
    facade.initialize().await?;
    let host = Arc::new(Host {
        facade: Arc::clone(&facade),
        principal,
        thread_id,
        offline,
        operator: Mutex::new(()),
        subscriptions: Semaphore::new(SUBSCRIPTIONS),
    });
    let capacity = Arc::new(Semaphore::new(CONNECTIONS));
    let mut tasks = tokio::task::JoinSet::new();
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let interrupt = tokio::signal::ctrl_c();
    tokio::pin!(interrupt);
    let result = loop {
        tokio::select! {
            signal = &mut interrupt => break signal,
            _ = terminate.recv() => break Ok(()),
            _ = tasks.join_next(), if !tasks.is_empty() => {},
            incoming = listener.accept() => {
                let (stream, _) = match incoming {
                    Ok(connection) => connection,
                    Err(error) => break Err(error),
                };
                if !stream.peer_cred().is_ok_and(|credential| credential.uid() == owner) {
                    continue;
                }
                if let Ok(permit) = Arc::clone(&capacity).try_acquire_owned() {
                    let host = Arc::clone(&host);
                    tasks.spawn(async move {
                        let _permit = permit;
                        if let Err(error) = host.handle(stream).await {
                            tracing::debug!(%error, "headless client closed");
                        }
                    });
                }
            }
        }
    };
    drop(listener);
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

impl Host {
    async fn handle(&self, mut stream: UnixStream) -> anyhow::Result<()> {
        let bytes =
            match tokio::time::timeout(IO_TIMEOUT, read_frame(&mut stream, REQUEST_BYTES)).await? {
                Ok(bytes) => bytes,
                Err(failure) if failure.kind() == io::ErrorKind::InvalidData => {
                    return write_frame(
                        &mut stream,
                        "error",
                        error("invalid_request", "invalid request frame length"),
                    )
                    .await;
                }
                Err(failure) => return Err(failure.into()),
            };
        let request = match serde_json::from_slice::<Request>(&bytes) {
            Ok(request) => request,
            Err(_) => {
                return write_frame(
                    &mut stream,
                    "error",
                    error("invalid_request", "invalid request frame"),
                )
                .await;
            }
        };
        if request.version != 1 || request.principal != self.principal {
            return write_frame(
                &mut stream,
                "error",
                error("forbidden", "unrecognized protocol or principal"),
            )
            .await;
        }
        if request.op == Operation::Events {
            let Ok(_subscription) = self.subscriptions.try_acquire() else {
                return write_frame(
                    &mut stream,
                    "error",
                    error("busy", "too many subscriptions"),
                )
                .await;
            };
            return self.events(&mut stream, &request.run_id).await;
        }
        match self.request(request).await {
            Ok(data) => write_frame(&mut stream, "result", data).await,
            Err(error) => write_frame(&mut stream, "error", error).await,
        }
    }

    async fn request(&self, request: Request) -> Result<Reply<'_>, RuntimeErrorInfo> {
        use Operation::*;

        if request.op == Runtime {
            let runtime = self.facade.current_snapshot();
            return Ok(Reply::Runtime {
                snapshot_fingerprint: runtime.fingerprint.clone(),
                thread_id: &self.thread_id,
            });
        }
        if request.op == Start {
            let command: CommandRequest = parse_body(request.body)?;
            if command.thread_id != self.thread_id {
                return Err(error("forbidden", "thread belongs to another principal"));
            }
            if command.request_id.len() > 96 {
                return Err(error("invalid_request", "request_id exceeds 96 bytes"));
            }
            if self.offline
                && (command.user_message.trim() != provider::HEALTH_COMMAND
                    || !command.input_parts.is_empty())
            {
                return Err(error(
                    "invalid_request",
                    "offline mode accepts only 'microduck health'",
                ));
            }
            return self
                .facade
                .start(command)
                .await
                .map(Reply::Accepted)
                .map_err(facade_error);
        }
        if request.op == Snapshot {
            return Ok(Reply::Snapshot(Box::new(
                self.snapshot(&request.run_id).await?,
            )));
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

    async fn events(&self, stream: &mut UnixStream, run_id: &str) -> anyhow::Result<()> {
        let mut events = self.facade.subscribe();
        let mut snapshot = match self.snapshot(run_id).await {
            Ok(snapshot) => snapshot,
            Err(error) => return write_frame(stream, "error", error).await,
        };
        write_frame(stream, "snapshot", &snapshot).await?;
        let mut byte = [0];
        while !snapshot.state.is_terminal() {
            tokio::select! {
                _ = stream.read(&mut byte) => break,
                result = events.recv() => match result {
                    Ok(event) if event.run_id.as_deref() == Some(run_id) && event.sequence > snapshot.sequence => {
                        if snapshot.sequence.checked_add(1) != Some(event.sequence) {
                            snapshot = self.refresh(stream, run_id).await?;
                        } else {
                            write_frame(stream, "event", &event).await?;
                            snapshot.sequence = event.sequence;
                            snapshot.state = event.state;
                        }
                    }
                    Ok(_) => {},
                    Err(broadcast::error::RecvError::Lagged(_)) => snapshot = self.refresh(stream, run_id).await?,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
        Ok(())
    }

    async fn refresh(&self, stream: &mut UnixStream, run_id: &str) -> anyhow::Result<RunSnapshot> {
        match self.snapshot(run_id).await {
            Ok(snapshot) => {
                write_frame(stream, "snapshot", &snapshot).await?;
                Ok(snapshot)
            }
            Err(error) => {
                write_frame(stream, "error", &error).await?;
                bail!("durable snapshot unavailable after an event gap");
            }
        }
    }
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
    kind: &'static str,
    data: impl Serialize,
) -> anyhow::Result<()> {
    let mut bytes = BoundedFrame(Vec::new());
    serde_json::to_writer(&mut bytes, &Frame { kind, data })?;
    bytes.write_all(b"\n")?;
    tokio::time::timeout(IO_TIMEOUT, stream.write_all(&bytes.0)).await??;
    Ok(())
}

struct BoundedFrame(Vec<u8>);

impl Write for BoundedFrame {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > FRAME_BYTES - self.0.len() {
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
