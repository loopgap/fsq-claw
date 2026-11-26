//! Test-only NDJSON adapter around the real runtime assembly.
//! Never expose this process or its fault controls as a production service.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[allow(dead_code)]
#[path = "../tests/support/execution_recovery_fixture.rs"]
mod execution_recovery_fixture;

use async_trait::async_trait;
use claw_api::budget::TaskBudget;
use claw_api::{
    ChatRequest, ClawError, CommandRequest, FunctionCall, Provider, ProviderCapabilities, Response,
    Role, StreamChunk, Tool, ToolCall,
};
use claw_config::Config;
use claw_runtime::restart::{RestartBudget, RestartState};
use claw_runtime::voice::{
    Recognition, StopConfirmation, VoiceFrame, VoiceInterruptHandle, VoiceLimits,
    VoiceRequestIdentity, VoiceSession,
};
use claw_runtime::{RuntimeController, RuntimeFacade, RuntimeProfile, RuntimeServices};
use execution_recovery_fixture::RecoveryFixture;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, mpsc, watch};

const MAX_LINE: usize = 300 * 1024;
const THREAD: &str = "resource-probe";

struct ErrorFields<'a>(&'a mut String);

impl tracing::field::Visit for ErrorFields<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let _ = std::fmt::write(self.0, format_args!(" {}={value:?}", field.name()));
    }
}

struct ErrorSubscriber;

impl tracing::Subscriber for ErrorSubscriber {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.is_event() && *metadata.level() == tracing::Level::ERROR
    }

    fn new_span(&self, attributes: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::Subscriber::new_span(&tracing::subscriber::NoSubscriber::new(), attributes)
    }

    fn record(&self, span: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        tracing::Subscriber::record(&tracing::subscriber::NoSubscriber::new(), span, values);
    }

    fn record_follows_from(&self, span: &tracing::span::Id, follows: &tracing::span::Id) {
        tracing::Subscriber::record_follows_from(
            &tracing::subscriber::NoSubscriber::new(),
            span,
            follows,
        );
    }

    fn event(&self, event: &tracing::Event<'_>) {
        let mut line = format!("ERROR {}", event.metadata().target());
        event.record(&mut ErrorFields(&mut line));
        let _ = writeln!(io::stderr().lock(), "{line}");
    }

    fn enter(&self, span: &tracing::span::Id) {
        tracing::Subscriber::enter(&tracing::subscriber::NoSubscriber::new(), span);
    }

    fn exit(&self, span: &tracing::span::Id) {
        tracing::Subscriber::exit(&tracing::subscriber::NoSubscriber::new(), span);
    }
}

#[cfg(test)]
mod subscriber_tests {
    use super::{ErrorSubscriber, VoiceLimits, VoiceSession, voice_status};

    #[test]
    fn accepts_error_events_but_disables_spans() {
        let _guard = tracing::subscriber::set_default(ErrorSubscriber);
        assert!(tracing::event_enabled!(tracing::Level::ERROR));
        assert!(!tracing::event_enabled!(tracing::Level::WARN));
        assert!(!tracing::span_enabled!(tracing::Level::ERROR));
        assert!(tracing::error_span!("disabled test span").is_disabled());
    }

    #[test]
    fn voice_status_is_null_without_playback() {
        let voice = VoiceSession::new(VoiceLimits::default()).unwrap();
        assert!(voice_status(&voice).is_null());
    }
}

struct ProviderState {
    held: watch::Sender<bool>,
    entered: AtomicUsize,
    finished: AtomicUsize,
    tool_responses: AtomicUsize,
}

impl Default for ProviderState {
    fn default() -> Self {
        let (held, _) = watch::channel(false);
        Self {
            held,
            entered: AtomicUsize::new(0),
            finished: AtomicUsize::new(0),
            tool_responses: AtomicUsize::new(0),
        }
    }
}

struct ProbeProvider(Arc<ProviderState>);

#[async_trait]
impl Provider for ProbeProvider {
    fn name(&self) -> &'static str {
        "resource-probe"
    }
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::openai_chat_completions()
    }
    async fn is_available(&self) -> bool {
        true
    }
    async fn chat(&self, request: &ChatRequest) -> Result<Response, ClawError> {
        let action = request
            .messages
            .last()
            .filter(|message| message.role == Role::User)
            .and_then(|message| match message.content.text_projection().as_ref() {
                "probe-effect-queryable" => Some(("probe_queryable", "{}")),
                "probe-effect-unqueryable" => Some(("probe_unqueryable", "{}")),
                "probe-read-queryable" => Some(("probe_queryable", "{\"read\":true}")),
                "probe-read-unqueryable" => Some(("probe_unqueryable", "{\"read\":true}")),
                _ => None,
            });
        let state = Arc::clone(&self.0);
        let worker = tokio::spawn(async move {
            let mut held = state.held.subscribe();
            state.entered.fetch_add(1, Ordering::SeqCst);
            while *held.borrow_and_update() {
                if held.changed().await.is_err() {
                    break;
                }
            }
            state.finished.fetch_add(1, Ordering::SeqCst);
            if let Some((name, arguments)) = action {
                state.tool_responses.fetch_add(1, Ordering::SeqCst);
                Response {
                    content: None,
                    tool_calls: Some(vec![ToolCall {
                        id: "probe-action".to_string(),
                        function: FunctionCall {
                            name: name.to_string(),
                            arguments: arguments.to_string(),
                        },
                    }]),
                    finish_reason: Some("tool_calls".to_string()),
                    usage: None,
                }
            } else {
                Response {
                    content: Some("probe-ok".to_string()),
                    tool_calls: None,
                    finish_reason: Some("stop".to_string()),
                    usage: None,
                }
            }
        });
        worker
            .await
            .map_err(|error| ClawError::Provider(error.to_string()))
    }
    async fn stream_chat(
        &self,
        _: &ChatRequest,
    ) -> Result<
        Box<dyn futures::Stream<Item = Result<StreamChunk, ClawError>> + Send + Unpin>,
        ClawError,
    > {
        Err(ClawError::Provider(
            "probe streaming is disabled".to_string(),
        ))
    }
    async fn warmup(&self) -> Result<(), ClawError> {
        Ok(())
    }
    async fn models(&self) -> Result<Vec<String>, ClawError> {
        Ok(vec!["resource-probe".to_string()])
    }
}

struct Probe {
    facade: Arc<RuntimeFacade>,
    services: Arc<RuntimeServices>,
    provider: Arc<ProviderState>,
    queryable: Arc<RecoveryFixture>,
    unqueryable: Arc<RecoveryFixture>,
    restart_budget: Option<RestartBudget>,
    voice: tokio::sync::Mutex<VoiceSession>,
    voice_interrupt: Mutex<Option<VoiceInterruptHandle>>,
    output: Mutex<io::Stdout>,
    origin: Instant,
}

impl Probe {
    fn reply(&self, id: u64, result: Result<Value, Value>) {
        let value = match result {
            Ok(value) => {
                json!({"id": id, "ok": true, "result": value, "elapsed_us": self.origin.elapsed().as_micros()})
            }
            Err(error) => {
                json!({"id": id, "ok": false, "error": error, "elapsed_us": self.origin.elapsed().as_micros()})
            }
        };
        if let Ok(mut output) = self.output.lock() {
            let _ = writeln!(output, "{value}");
            let _ = output.flush();
        }
    }

    async fn handle(&self, input: Value, received_at: Instant) -> Result<Value, Value> {
        let op = text(&input, "op")?;
        match op {
            "start" => {
                let request = CommandRequest {
                    skill_invocations: None,
                    thread_id: THREAD.to_string(),
                    request_id: text(&input, "request_id")?.to_string(),
                    user_message: text(&input, "message")?.to_string(),
                    snapshot_fingerprint: self.facade.current_snapshot().fingerprint.clone(),
                    agent_id: None,
                    input_parts: Vec::new(),
                };
                let budget = TaskBudget::new(
                    self.facade
                        .current_snapshot()
                        .config
                        .runtime
                        .resources
                        .clone(),
                    received_at,
                )
                .map_err(err)?;
                self.facade
                    .start_with_budget(request, budget)
                    .await
                    .map(|value| json!(value))
                    .map_err(|error| json!(error.runtime_error_info()))
            }
            "snapshot" => self
                .facade
                .get_run_snapshot(text(&input, "run_id")?)
                .await
                .map(|value| json!(value))
                .map_err(err),
            "ack" => self
                .facade
                .acknowledge(text(&input, "run_id")?)
                .await
                .map(|()| json!({"acknowledged": true}))
                .map_err(err),
            "cancel" => self
                .facade
                .cancel(text(&input, "run_id")?, "resource probe cancellation")
                .await
                .map(|()| json!({"requested": true}))
                .map_err(err),
            "resources" => Ok(json!(self.facade.resource_snapshot())),
            "storage_status" => self
                .services
                .storage_status()
                .await
                .map(|status| json!(status))
                .map_err(|error| {
                    let code = if matches!(&error, ClawError::Busy { .. }) {
                        "busy"
                    } else {
                        "error"
                    };
                    json!({"code": code, "message": error.to_string()})
                }),
            "restart_state" => {
                let budget = self
                    .restart_budget
                    .as_ref()
                    .ok_or_else(|| err("restart budget unsupported"))?;
                Ok(restart_state_value(budget.state().map_err(err)?))
            }
            "recovery_status" => {
                let status = self.services.kernel().recovery_status();
                Ok(json!({"isolated_tools": status.isolated_tools,
                    "isolated_physical_resources": status.isolated_physical_resources,
                    "physical_unavailable": status.physical_unavailable,
                    "probes": status.probes, "failures": status.failures,
                    "timeouts": status.timeouts, "restored": status.restored}))
            }
            "model_hold" => {
                let held = input
                    .get("held")
                    .and_then(Value::as_bool)
                    .ok_or_else(|| err("missing held"))?;
                self.provider.held.send_replace(held);
                Ok(self.provider_state())
            }
            "model_state" => Ok(self.provider_state()),
            "fixture_state" => Ok(self.fixture_state()),
            "fixture_fault" => {
                let fixture = self.fixture(text(&input, "fixture")?)?;
                let read_fault = input
                    .get("read_fault")
                    .map(|value| value.as_bool().ok_or_else(|| err("invalid read_fault")))
                    .transpose()?;
                let probe_fault = input
                    .get("probe_fault")
                    .map(|value| value.as_bool().ok_or_else(|| err("invalid probe_fault")))
                    .transpose()?;
                if read_fault.is_none() && probe_fault.is_none() {
                    return Err(err("missing fault state"));
                }
                if let Some(value) = read_fault {
                    fixture.read_fault.store(value, Ordering::Release);
                }
                if let Some(value) = probe_fault {
                    fixture.probe_fault.store(value, Ordering::Release);
                }
                Ok(self.fixture_state())
            }
            "fixture_release" => {
                let fixture = self.fixture(text(&input, "fixture")?)?;
                if fixture.release.available_permits() != 0 {
                    return Err(err("fixture release is already pending"));
                }
                fixture.release_one();
                Ok(json!({"released": true}))
            }
            "voice_begin" => {
                let turn = integer(&input, "turn_id")?;
                let budget = TaskBudget::new(
                    self.facade
                        .current_snapshot()
                        .config
                        .runtime
                        .resources
                        .clone(),
                    received_at,
                )
                .map_err(err)?;
                let mut voice = self.voice.lock().await;
                voice.begin_turn(turn, budget).map_err(err)?;
                let handle = voice.interrupt_handle(turn).map_err(err)?;
                *self.voice_interrupt.lock().map_err(err)? = Some(handle);
                Ok(json!({"turn_id": turn}))
            }
            "voice_status" => {
                let voice = self.voice.lock().await;
                Ok(voice_status(&voice))
            }
            "voice_frame" | "voice_playback" => {
                let frame = make_frame(&input)?;
                let mut voice = self.voice.lock().await;
                if op == "voice_frame" {
                    voice.push_frame(frame).map_err(err)?;
                } else {
                    voice.push_playback(frame).map_err(err)?;
                }
                Ok(json!({"queued": true}))
            }
            "voice_pop_playback" => {
                let mut voice = self.voice.lock().await;
                let frame = voice
                    .pop_playback(integer(&input, "turn_id")?)
                    .map_err(err)?;
                match frame {
                    Some(frame) => {
                        let frame = frame.frame().map_err(err)?;
                        Ok(json!({"turn_id": frame.turn_id, "sequence": frame.sequence,
                            "bytes": frame.bytes.len(),
                            "payload": std::str::from_utf8(&frame.bytes).map_err(err)?}))
                    }
                    None => Ok(Value::Null),
                }
            }
            "voice_recognize" => {
                let (captured_at, expires_at) = times(&input)?;
                let result = Recognition {
                    turn_id: integer(&input, "turn_id")?,
                    sequence: integer(&input, "sequence")?,
                    captured_at,
                    expires_at,
                    text: text(&input, "text")?.to_string(),
                    final_result: input
                        .get("final")
                        .and_then(Value::as_bool)
                        .ok_or_else(|| err("missing final"))?,
                };
                self.voice.lock().await.recognize(result).map_err(err)?;
                Ok(json!({"recognized": true}))
            }
            "voice_submit" => {
                let identity = VoiceRequestIdentity {
                    thread_id: THREAD.to_string(),
                    request_id: text(&input, "request_id")?.to_string(),
                    snapshot_fingerprint: self.facade.current_snapshot().fingerprint.clone(),
                    agent_id: None,
                };
                let accepted = self
                    .voice
                    .lock()
                    .await
                    .submit_final(integer(&input, "turn_id")?, identity, &self.facade)
                    .await
                    .map_err(err)?;
                Ok(json!(accepted))
            }
            "voice_interrupt" => {
                let turn_id = integer(&input, "turn_id")?;
                let handle = self
                    .voice_interrupt
                    .lock()
                    .map_err(err)?
                    .clone()
                    .ok_or_else(|| err("no voice turn"))?;
                if !handle.cancel(turn_id) {
                    return Err(err("turn is stale or already interrupted"));
                }
                let interrupted = self.voice.lock().await.interrupt(turn_id).map_err(err)?;
                let cancellation = if let Some(run_id) = interrupted.run_id.as_deref() {
                    match self.facade.cancel(run_id, "voice interruption").await {
                        Ok(()) => json!({"requested": true}),
                        Err(error) => json!({"requested": false, "error": error.to_string()}),
                    }
                } else {
                    Value::Null
                };
                Ok(
                    json!({"run_id": interrupted.run_id, "playback_stop_required": interrupted.playback_stop_required,
                    "cancellation": cancellation}),
                )
            }
            "voice_stop" => {
                let stage = match text(&input, "stage")? {
                    "synthesis" => StopConfirmation::Synthesis,
                    "sending" => StopConfirmation::Sending,
                    "buffer" => StopConfirmation::Buffer,
                    "playback" => StopConfirmation::Playback,
                    _ => return Err(err("invalid stop stage")),
                };
                let complete = self
                    .voice
                    .lock()
                    .await
                    .confirm_stop(integer(&input, "turn_id")?, stage)
                    .map_err(err)?;
                Ok(json!({"complete": complete}))
            }
            "voice_complete" => {
                self.voice
                    .lock()
                    .await
                    .complete_playback(integer(&input, "turn_id")?)
                    .map_err(err)?;
                Ok(json!({"completed": true}))
            }
            "voice_finish" => {
                self.voice
                    .lock()
                    .await
                    .finish_turn(integer(&input, "turn_id")?, &self.facade)
                    .await
                    .map_err(err)?;
                Ok(json!({"finished": true}))
            }
            _ => Err(err("unknown operation")),
        }
    }

    fn provider_state(&self) -> Value {
        json!({"held": *self.provider.held.borrow(),
            "entered": self.provider.entered.load(Ordering::SeqCst),
            "finished": self.provider.finished.load(Ordering::SeqCst),
            "tool_responses": self.provider.tool_responses.load(Ordering::SeqCst)})
    }

    fn fixture(&self, name: &str) -> Result<&Arc<RecoveryFixture>, Value> {
        match name {
            "queryable" => Ok(&self.queryable),
            "unqueryable" => Ok(&self.unqueryable),
            _ => Err(err("unknown fixture")),
        }
    }

    fn fixture_state(&self) -> Value {
        fn values(fixture: &RecoveryFixture) -> Value {
            let effects: Vec<_> = fixture.effects().iter().map(|effect| json!({
                "run_id": effect.run_id.clone(), "action_id": effect.action_id.clone(), "attempt": effect.attempt,
            })).collect();
            json!({"calls": fixture.calls.load(Ordering::Acquire),
                "finished": fixture.finished_calls.load(Ordering::Acquire),
                "queries": fixture.queries.load(Ordering::Acquire),
                "probes": fixture.probes.load(Ordering::Acquire),
                "read_fault": fixture.read_fault.load(Ordering::Acquire),
                "probe_fault": fixture.probe_fault.load(Ordering::Acquire),
                "dropped_effects": fixture.dropped_effects.load(Ordering::Acquire),
                "effects": effects})
        }
        json!({"queryable": values(&self.queryable), "unqueryable": values(&self.unqueryable)})
    }
}

fn err(error: impl std::fmt::Display) -> Value {
    json!({"message": error.to_string()})
}
fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str, Value> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| err(format!("missing {key}")))
}
fn integer(value: &Value, key: &str) -> Result<u64, Value> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| err(format!("missing {key}")))
}
fn times(input: &Value) -> Result<(Instant, Instant), Value> {
    let now = Instant::now();
    let age = Duration::from_millis(input.get("age_ms").and_then(Value::as_u64).unwrap_or(0));
    let lifetime = Duration::from_millis(integer(input, "lifetime_ms")?);
    let captured = now.checked_sub(age).ok_or_else(|| err("invalid age"))?;
    let expires = captured
        .checked_add(lifetime)
        .ok_or_else(|| err("invalid lifetime"))?;
    Ok((captured, expires))
}
fn voice_status(voice: &VoiceSession) -> Value {
    match voice.playback_queue_status() {
        Some((turn_id, queued_playback_frames, queued_playback_bytes, stopping)) => json!({
            "turn_id": turn_id,
            "queued_playback_frames": queued_playback_frames,
            "queued_playback_bytes": queued_playback_bytes,
            "stopping": stopping,
        }),
        None => Value::Null,
    }
}

fn make_frame(input: &Value) -> Result<VoiceFrame, Value> {
    let (captured_at, expires_at) = times(input)?;
    Ok(VoiceFrame {
        turn_id: integer(input, "turn_id")?,
        sequence: integer(input, "sequence")?,
        captured_at,
        expires_at,
        duration: Duration::from_millis(integer(input, "duration_ms")?),
        bytes: text(input, "payload")?.as_bytes().to_vec(),
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    New,
    Resume,
    RestartState,
    RestartPermit,
}

fn prepare_root() -> Result<(PathBuf, File, Mode), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let first = args.next().ok_or(
        "usage: resource_probe [--resume|--restart-state|--restart-permit] DATA_DIRECTORY",
    )?;
    let mode = if first == "--resume" {
        Mode::Resume
    } else if first == "--restart-state" {
        Mode::RestartState
    } else if first == "--restart-permit" {
        Mode::RestartPermit
    } else {
        Mode::New
    };
    let resume = mode != Mode::New;
    let path = if resume {
        PathBuf::from(args.next().ok_or("missing resume directory")?)
    } else {
        PathBuf::from(first)
    };
    if args.next().is_some() {
        return Err("unexpected arguments".into());
    }
    let temp_root = std::env::current_dir()?.join(".tmp").canonicalize()?;
    let root = if resume {
        path.canonicalize()?
    } else {
        let name = path.file_name().ok_or("invalid data directory")?;
        let parent = path.parent().ok_or("missing data parent")?.canonicalize()?;
        if !parent.starts_with(&temp_root) {
            return Err("data directory must be inside .tmp".into());
        }
        let root = parent.join(name);
        std::fs::create_dir(&root)?;
        root.canonicalize()?
    };
    if root == temp_root || !root.starts_with(&temp_root) {
        return Err("data directory must be inside .tmp".into());
    }
    let marker = root.join("resource-probe.marker");
    if resume {
        require_regular_file(&marker)?;
        if std::fs::read(&marker)? != b"fsq-resource-probe-v1\n" {
            return Err("invalid test-root marker".into());
        }
    } else {
        let mut marker = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(marker)?;
        marker.write_all(b"fsq-resource-probe-v1\n")?;
        marker.sync_all()?;
    }
    let lock_path = root.join("resource-probe.lock");
    if resume {
        require_regular_file(&lock_path)?;
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(!resume)
        .truncate(false)
        .open(lock_path)?;
    lock.try_lock()?;
    if resume {
        require_regular_file(&root.join("effects-queryable.ndjson"))?;
        require_regular_file(&root.join("effects-unqueryable.ndjson"))?;
    }
    Ok((root, lock, mode))
}

fn require_regular_file(path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    if !std::fs::symlink_metadata(path)?.file_type().is_file() {
        return Err("test-root file must be a regular file".into());
    }
    Ok(())
}

fn restart_state_value(state: RestartState) -> Value {
    json!({"initialized": state.initialized, "last_process": state.last_process,
        "last_15_minutes": state.last_15_minutes, "last_hour": state.last_hour,
        "permit_pending": state.permit_pending})
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing::subscriber::set_global_default(ErrorSubscriber)?;
    let (root, _root_lock, mode) = prepare_root()?;
    if matches!(mode, Mode::RestartState | Mode::RestartPermit) {
        let data_root = root.join("runtime");
        if !std::fs::symlink_metadata(&data_root)?.file_type().is_dir() {
            return Err("test runtime directory must be a regular directory".into());
        }
        let budget = RestartBudget::open(&data_root)?;
        let state = if mode == Mode::RestartPermit {
            budget.request_restart()?
        } else {
            budget.state()?
        };
        println!("{}", restart_state_value(state));
        return Ok(());
    }
    #[cfg(not(target_os = "linux"))]
    if mode == Mode::Resume {
        return Err("restart budget is unsupported on this platform".into());
    }
    let runtime_root = root.join("runtime");
    if mode == Mode::New {
        std::fs::create_dir(&runtime_root)?;
    } else if !std::fs::symlink_metadata(&runtime_root)?
        .file_type()
        .is_dir()
    {
        return Err("test runtime directory must be a regular directory".into());
    }
    #[cfg(target_os = "linux")]
    let (restart_budget, _restart_lease) = {
        let budget = RestartBudget::open(&runtime_root)?;
        let lease = budget.register_current_process()?;
        (Some(budget), Some(lease))
    };
    #[cfg(not(target_os = "linux"))]
    let (restart_budget, _restart_lease) = (
        None::<RestartBudget>,
        None::<claw_runtime::restart::RestartLease>,
    );
    let mut config = Config::default();
    config.workspace.root = root.clone();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = runtime_root;
    config.workspace.temp_dir = root.join("tmp");
    config.memory.path = root.join("memory.sqlite3");
    config.security.allowed_paths = vec![root.clone()];
    config.agent.stream = false;
    config.agent.max_concurrent_runs = 8;
    config.runtime.resources.active_tasks = 8;
    config.runtime.max_terminal_requests = 2;
    config.memory.max_entries = 2;
    match (
        std::env::var("FSQ_PROBE_STORAGE_VOLUME_BYTES"),
        std::env::var("FSQ_PROBE_STORAGE_BACKUP_BYTES"),
    ) {
        (Err(std::env::VarError::NotPresent), Err(std::env::VarError::NotPresent)) => {}
        (Ok(volume), Ok(backup)) => {
            config.runtime.resources.storage.volume_bytes = volume.parse()?;
            config.runtime.resources.storage.backup_temp_bytes = backup.parse()?;
        }
        _ => return Err("both probe storage limits must be provided together".into()),
    }
    config
        .runtime
        .resources
        .storage
        .validate()
        .map_err(std::io::Error::other)?;
    let queryable = RecoveryFixture::new("probe_queryable", "probe_fake_device", true);
    let unqueryable = RecoveryFixture::new("probe_unqueryable", "probe_fake_device", false);
    queryable.timeout_ms.store(5_000, Ordering::Release);
    unqueryable.timeout_ms.store(5_000, Ordering::Release);
    queryable.open_effect_log(&root.join("effects-queryable.ndjson"), mode == Mode::Resume)?;
    unqueryable.open_effect_log(
        &root.join("effects-unqueryable.ndjson"),
        mode == Mode::Resume,
    )?;
    let tools: Vec<Arc<dyn Tool>> = vec![queryable.clone(), unqueryable.clone()];
    let services =
        Arc::new(RuntimeServices::start_with_tools(&config, RuntimeProfile::PcAgent, tools).await?);
    services
        .session_manager()
        .ensure_session(THREAD, "Resource probe")
        .await?;
    let state = Arc::new(ProviderState::default());
    let provider: Arc<dyn Provider> = Arc::new(ProbeProvider(Arc::clone(&state)));
    let factory = Arc::clone(&provider);
    let controller = Arc::new(
        RuntimeController::new(
            root.join("config.toml"),
            config,
            provider,
            services.runtime_bindings(),
            Arc::new(move |_| Ok(Arc::clone(&factory))),
        )
        .unwrap(),
    );
    let facade = RuntimeFacade::new(controller, Arc::clone(&services));
    facade.initialize().await?;
    let probe = Arc::new(Probe {
        facade,
        services,
        provider: state,
        queryable,
        unqueryable,
        restart_budget,
        voice: tokio::sync::Mutex::new(VoiceSession::new(VoiceLimits::default())?),
        voice_interrupt: Mutex::new(None),
        output: Mutex::new(io::stdout()),
        origin: Instant::now(),
    });
    let snapshot = probe.facade.current_snapshot();
    let restart_state = probe
        .restart_budget
        .as_ref()
        .map(|budget| budget.state().map(restart_state_value))
        .transpose()?;
    probe.reply(
        0,
        Ok(json!({"ready": true, "pid": std::process::id(), "thread_id": THREAD,
        "fingerprint": snapshot.fingerprint.clone(), "restart_state": restart_state,
        "storage_limits": snapshot.config.runtime.resources.storage,
        "resource_limits": snapshot.config.runtime.resources,
        "configuration": {
                "agent.max_concurrent_runs": snapshot.config.agent.max_concurrent_runs,
                "runtime.resources.active_tasks": snapshot.config.runtime.resources.active_tasks,
                "runtime.resources.waiting_tasks": snapshot.config.runtime.resources.waiting_tasks,
            "runtime.max_terminal_requests": snapshot.config.runtime.max_terminal_requests,
            "memory.max_entries": snapshot.config.memory.max_entries,
        }})),
    );
    let (sender, mut receiver) = mpsc::channel::<(Vec<u8>, Instant)>(64);
    std::thread::spawn(move || {
        let stdin = io::stdin();
        let mut input = stdin.lock();
        loop {
            let mut line = Vec::new();
            let size = match (&mut input)
                .take((MAX_LINE + 1) as u64)
                .read_until(b'\n', &mut line)
            {
                Ok(size) => size,
                Err(_) => break,
            };
            if size == 0 {
                break;
            }
            let valid = size <= MAX_LINE && line.last() == Some(&b'\n');
            let received_at = Instant::now();
            if sender.blocking_send((line, received_at)).is_err() || !valid {
                break;
            }
        }
    });
    let slots = Arc::new(Semaphore::new(128));
    let controls = Arc::new(Semaphore::new(16));
    let mut tasks = tokio::task::JoinSet::new();
    while let Some((line, received_at)) = receiver.recv().await {
        if line.len() > MAX_LINE || line.last() != Some(&b'\n') {
            probe.reply(0, Err(err("input line exceeds limit or is truncated")));
            break;
        }
        let input: Value = match serde_json::from_slice(&line) {
            Ok(value) => value,
            Err(error) => {
                probe.reply(0, Err(err(error)));
                break;
            }
        };
        let Some(id) = input
            .get("id")
            .and_then(Value::as_u64)
            .filter(|id| *id != 0)
        else {
            probe.reply(0, Err(err("invalid request id")));
            break;
        };
        if input.get("op").and_then(Value::as_str) == Some("shutdown") {
            probe.provider.held.send_replace(false);
            while tasks.join_next().await.is_some() {}
            let result = probe
                .facade
                .shutdown()
                .await
                .map(|()| json!({"shutdown": true}))
                .map_err(err);
            probe.reply(id, result);
            return Ok(());
        }
        let ordinary = matches!(
            input.get("op").and_then(Value::as_str),
            Some("start" | "voice_submit")
        );
        let gate = if ordinary { &slots } else { &controls };
        let permit = match Arc::clone(gate).try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                probe.reply(id, Err(err("probe request limit reached")));
                continue;
            }
        };
        let probe = Arc::clone(&probe);
        tasks.spawn(async move {
            let _permit = permit;
            let result = probe.handle(input, received_at).await;
            probe.reply(id, result);
        });
        while tasks.try_join_next().is_some() {}
    }
    probe.provider.held.send_replace(false);
    while tasks.join_next().await.is_some() {}
    probe.facade.shutdown().await?;
    Ok(())
}
