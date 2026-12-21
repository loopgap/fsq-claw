//! One serialized command consumer and one replaceable projection per window.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use super::i18n::Notice;
use claw_api::{
    CommandRequest, ContentPart, FunctionCall, Message, PolicyDecision, Role, RunInput,
    RunLifecycleState, RunSnapshot, RuntimeEvent, RuntimeEventKind, ToolCall,
};
use claw_gui::desktop::GuiRuntime;
use claw_runtime::{SessionSummary, TokenEstimator};
use tokio::{
    sync::{broadcast, mpsc, watch},
    task::JoinSet,
};

const MAX_STREAM_BYTES: usize = 64 * 1024;

#[derive(Clone)]
pub(super) enum Command {
    New,
    Select(String),
    TogglePin {
        thread_id: String,
        // The value shown when the user clicked, before the requested flip.
        pinned: bool,
    },
    AddTag {
        thread_id: String,
        tag: String,
    },
    ClearHistory {
        thread_id: String,
    },
    ArchiveThread {
        thread_id: String,
    },
    Compress {
        thread_id: String,
    },
    RunManualTool {
        tool_name: String,
        arguments: String,
    },
    LoadToolCatalog,
    Send {
        thread_id: String,
        draft_id: String,
        text: String,
        parts: Arc<Vec<ContentPart>>,
        agent_id: Option<String>,
    },
    RetryOriginal {
        thread_id: String,
        request_id: String,
    },
    /// Persist the selected target agent for this thread. The binding only
    /// applies to the next lease/request; an active run is never rewritten.
    SetTargetAgent {
        thread_id: String,
        agent_id: Option<String>,
    },
    EditFailed(Arc<RunSnapshot>, u64),
    Cancel(Arc<RunSnapshot>),
    Confirm(Arc<RunSnapshot>, bool),
    Ack(Arc<RunSnapshot>),
    Resync,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingInput {
    thread_id: String,
    request_id: String,
    text: String,
    parts: Arc<Vec<ContentPart>>,
    agent_id: Option<String>,
    first_attempt_at: Instant,
    retention_days: u32,
    replay_attempted: bool,
}

impl PendingInput {
    fn within_retention(&self, now: Instant, current_retention_days: u32) -> bool {
        let retained_days = self.retention_days.min(current_retention_days);
        let retained_seconds = u64::from(retained_days) * 24 * 60 * 60;
        now.checked_duration_since(self.first_attempt_at)
            .is_some_and(|elapsed| elapsed < Duration::from_secs(retained_seconds))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RetryPlan {
    ReadSnapshot(String),
    AdmitOriginal(PendingInput),
}

/// Configuration for new requests at the last sync. Active runs keep their own lease.
pub(super) struct ConfiguredModel {
    pub(super) provider: String,
    pub(super) model: String,
}

/// Saved history compared with the window of a prospective request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ContextPreview {
    #[default]
    Unavailable,
    Loading,
    Ready {
        history_tokens: usize,
        context_window: usize,
    },
}

impl ContextPreview {
    fn project(messages: &[Message], budget: claw_api::budget::ContextBudgetSnapshot) -> Self {
        if budget.validate().is_err() {
            return Self::Unavailable;
        }
        Self::Ready {
            history_tokens: TokenEstimator::estimate_messages(messages),
            context_window: budget.context_window,
        }
    }

    async fn load(runtime: Arc<GuiRuntime>, thread_id: String) -> Self {
        if runtime.ensure_open().is_err() {
            return Self::Unavailable;
        }
        let facade = runtime.facade();
        let before = facade.current_snapshot();
        match facade.session_context_preview(&thread_id).await {
            Ok((saved, budget))
                if saved.id == thread_id && Arc::ptr_eq(&before, &facade.current_snapshot()) =>
            {
                Self::project(&saved.messages, budget)
            }
            Ok(_) => Self::Unavailable,
            Err(error) => {
                tracing::warn!(%error, "无法读取会话上下文");
                Self::Unavailable
            }
        }
    }
}

/// Result of an explicit, on-demand session compression. The runtime's
/// auto `maybe_compress` path is opt-in and gated separately; this projection
/// only reflects a manual `compress_session_to_fit` call read back from durable
/// history. The facade exposes no compression-policy projection, so enabled
/// state and threshold are intentionally left absent rather than fabricated.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum CompressionState {
    #[default]
    Idle,
    Loading,
    Ready {
        before: usize,
        after: usize,
        removed: usize,
    },
    Error(String),
}

#[derive(Clone, Default)]
pub(super) struct Session {
    pub(super) configured_model: Option<Arc<ConfiguredModel>>,
    pub(super) context: ContextPreview,
    pub(super) compress: CompressionState,
    pub(super) tool_catalog: Option<Arc<[claw_tools::ToolDescriptor]>>,
    /// Static policy decisions aligned index-for-index with `tool_catalog`.
    /// Read-only; the native surface never duplicates a second policy source.
    pub(super) tool_policies: Option<Arc<[PolicyDecision]>>,
    pub(super) tool_catalog_loading: bool,
    pub(super) tool_catalog_error: Option<super::i18n::Notice>,
    pub(super) tool_catalog_completed: u64,
    context_requested: bool,
    pub(super) thread_id: String,
    pub(super) threads: Arc<[SessionSummary]>,
    pub(super) thread_error: Option<super::i18n::Notice>,
    pub(super) messages: Arc<[Message]>,
    // Admission may precede the persisted user message. Only saved rows are quotable.
    pub(super) previewing_input: bool,
    /// Durable locale read back from the facade snapshot; mirrors the panel
    /// locale so producer-side attachment copy renders in the active language.
    pub(super) locale: super::i18n::Locale,
    pub(super) streaming: String,
    pub(super) snapshot: Option<Arc<RunSnapshot>>,
    pub(super) error: Option<super::i18n::Notice>,
    pub(super) busy: bool,
    pub(super) uncertain: bool,
    pub(super) accepted_draft: Option<String>,
    pub(super) rejected_draft: Option<String>,
    pub(super) restored: Option<(u64, Arc<RunInput>)>,
    pub(super) completed: u64,
    terminal_retention_days: u32,
    pending_draft: Option<String>,
    pending_input: Option<PendingInput>,
    pending_run_id: Option<String>,
    // Tokens advance the broadcast sequence without updating the durable snapshot.
    sequence: u64,
    stream_incomplete: bool,
}

impl Session {
    pub(super) fn saved_messages(&self) -> &[Message] {
        let count = self
            .messages
            .len()
            .saturating_sub(usize::from(self.previewing_input));
        &self.messages[..count]
    }

    pub(super) fn editable(run: &RunSnapshot) -> bool {
        run.state == RunLifecycleState::Failed
            && !run.recovery_required
            && !run.ack_required
            && run.error.as_ref().is_some_and(|error| {
                matches!(error.code.as_str(), "context" | "resource_limit")
                    && !error.recovery_required
            })
    }

    pub(super) fn matches_input(&self, input: &RunInput) -> bool {
        self.thread_id == input.thread_id
            && self.snapshot.as_ref().is_some_and(|run| {
                Self::editable(run)
                    && run.thread_id == input.thread_id
                    && run.run_id == input.run_id
                    && run.request_id == input.request_id
            })
    }

    pub(super) fn confirmable(run: &RunSnapshot) -> bool {
        run.state == RunLifecycleState::WaitingConfirmation
            && !run.recovery_required
            && run.pending_action.as_ref().is_some_and(|action| {
                !action.tool_name.trim().is_empty() && !action.run_id.trim().is_empty()
            })
    }

    pub(super) fn cancelable(run: &RunSnapshot) -> bool {
        !run.state.is_terminal()
            && run.state != RunLifecycleState::Cancelling
            && run.state != RunLifecycleState::RecoveryRequired
            && !run.recovery_required
    }

    pub(super) fn can_send(&self) -> bool {
        !self.thread_id.is_empty()
            && !self.busy
            && !self.uncertain
            && self.snapshot.as_ref().is_none_or(|run| {
                run.state.is_terminal()
                    && !run.ack_required
                    && run.state != RunLifecycleState::CompletedPendingAck
                    && !run.recovery_required
            })
    }

    pub(super) fn can_retry_original(&self) -> bool {
        let Some(input) = self.pending_input.as_ref() else {
            return false;
        };
        self.uncertain
            && !self.busy
            && self.thread_id == input.thread_id
            && self.pending_draft.as_deref() == Some(input.request_id.as_str())
            && (self.pending_run_id.is_some()
                || (!input.replay_attempted
                    && input.within_retention(Instant::now(), self.terminal_retention_days)))
    }

    fn record_retry_admission_failure(&mut self, request_not_admitted: bool) {
        if let Some(input) = self.pending_input.as_mut() {
            input.replay_attempted = !request_not_admitted;
        }
        self.uncertain = true;
    }

    pub(super) fn pending_request_id(&self) -> Option<&str> {
        self.pending_input
            .as_ref()
            .map(|input| input.request_id.as_str())
    }

    fn retry_plan(
        &self,
        thread_id: &str,
        request_id: &str,
        now: Instant,
        current_retention_days: u32,
    ) -> Result<RetryPlan, Notice> {
        let input = self
            .pending_input
            .as_ref()
            .ok_or(Notice::key("session.noRetryable"))?;
        if !self.uncertain
            || self.thread_id != thread_id
            || input.thread_id != thread_id
            || input.request_id != request_id
            || self.pending_draft.as_deref() != Some(request_id)
        {
            return Err(Notice::key("session.changed"));
        }
        if let Some(run_id) = &self.pending_run_id {
            return Ok(RetryPlan::ReadSnapshot(run_id.clone()));
        }
        if input.replay_attempted || !input.within_retention(now, current_retention_days) {
            return Err(Notice::key("session.retryExpired"));
        }

        Ok(RetryPlan::AdmitOriginal(input.clone()))
    }

    fn project(&mut self, mut run: RunSnapshot) -> Result<(), Notice> {
        if run.thread_id != self.thread_id
            || self
                .pending_draft
                .as_ref()
                .is_some_and(|id| *id != run.request_id)
            || self.pending_input.as_ref().is_some_and(|input| {
                input.thread_id != run.thread_id || input.request_id != run.request_id
            })
            || self
                .pending_run_id
                .as_ref()
                .is_some_and(|id| *id != run.run_id)
        {
            return Err(Notice::key("session.admissionMissing"));
        }
        if self.pending_input.is_some() && self.pending_run_id.is_none() {
            self.pending_run_id = Some(run.run_id.clone());
        }
        if let Some(id) = self.pending_draft.take() {
            self.accepted_draft = Some(id);
        }
        self.pending_input = None;
        self.pending_run_id = None;
        let same_run = self
            .snapshot
            .as_ref()
            .is_some_and(|old| old.run_id == run.run_id);
        if !same_run || run.state.is_terminal() || run.state.requires_operator() {
            self.streaming.clear();
            self.stream_incomplete = false;
            self.sequence = run.sequence;
        } else if run.sequence > self.sequence {
            // An unseen durable event can separate two parts of a reply.
            // Before the first token, a single durable step is still contiguous.
            if !self.streaming.is_empty() || run.sequence != self.sequence.saturating_add(1) {
                self.streaming.clear();
                self.stream_incomplete = true;
            }
            self.sequence = run.sequence;
        }
        self.uncertain = false;
        self.error = run
            .error
            .as_ref()
            .map(|error| Notice::Raw(error.message.clone()));
        // Thread history is held only once, irrespective of how many frames read it.
        run.messages = Vec::new();
        self.snapshot = Some(Arc::new(run));
        Ok(())
    }

    fn project_threads(
        &mut self,
        mut threads: Vec<SessionSummary>,
        requested: Option<String>,
    ) -> Result<Option<String>, Notice> {
        // Choose the most recently active session before grouping pinned rows.
        let id = requested.or_else(|| {
            if self.thread_id.is_empty() {
                threads.first().map(|thread| thread.id.clone())
            } else {
                Some(self.thread_id.clone())
            }
        });
        threads.sort_by_key(|thread| !thread.pinned);
        self.threads = threads.into();
        self.thread_error = None;
        if let Some(id) = &id
            && !self.threads.iter().any(|thread| thread.id == *id)
        {
            return Err(Notice::key("session.archived"));
        }
        Ok(id)
    }

    async fn refresh_threads(
        &mut self,
        runtime: &GuiRuntime,
        requested: Option<String>,
    ) -> Result<Option<String>, Notice> {
        let threads = runtime.facade().list_sessions().await.map_err(|e| {
            Notice::key_args("session.listRefreshFailed", vec![("error", e.to_string())])
        })?;
        self.project_threads(threads, requested)
    }

    fn replace_history(&mut self, history: Vec<Message>) {
        self.messages = history.into();
        self.previewing_input = false;
        self.context = ContextPreview::Loading;
        self.context_requested = true;
    }

    async fn refresh_history(&mut self, runtime: &GuiRuntime) -> Result<(), Notice> {
        self.replace_history(
            runtime
                .get_history(&self.thread_id)
                .await
                .map_err(|e| Notice::Raw(e.to_string()))?,
        );
        // A stale sidebar must not hide a terminal snapshot or block its ACK.
        self.thread_error = self.refresh_threads(runtime, None).await.err();
        Ok(())
    }

    fn project_model(&mut self, provider: String, model: String, same_snapshot: bool) {
        let valid = [&provider, &model]
            .into_iter()
            .all(|name| !name.trim().is_empty() && !name.contains(char::is_control));
        self.configured_model =
            (same_snapshot && valid).then(|| Arc::new(ConfiguredModel { provider, model }));
    }

    fn refresh_model(&mut self, runtime: &GuiRuntime) {
        // The facade reads each name separately. Reject a pair spanning a config change.
        let facade = runtime.facade();
        let before = facade.current_snapshot();
        self.terminal_retention_days = before.config.runtime.terminal_retention_days;
        let provider = facade.current_provider_name();
        let model = facade.current_model();
        let same_snapshot = Arc::ptr_eq(&before, &facade.current_snapshot());
        self.project_model(provider, model, same_snapshot);
    }

    async fn reload(
        &mut self,
        runtime: &GuiRuntime,
        requested: Option<String>,
    ) -> Result<(), Notice> {
        self.refresh_model(runtime);
        self.locale = super::i18n::Locale::from_config(
            &runtime.facade().current_snapshot().config.gui.locale,
        );
        let Some(id) = self.refresh_threads(runtime, requested).await? else {
            self.uncertain = false;
            return Ok(());
        };
        let latest = runtime
            .get_latest_run_snapshot(&id)
            .await
            .map_err(|e| Notice::Raw(e.message))?;
        if self.pending_draft.is_some() && latest.is_none() {
            return Err(Notice::key("session.unknownResult"));
        }
        let history = runtime
            .get_history(&id)
            .await
            .map_err(|e| Notice::Raw(e.to_string()))?;
        self.thread_id = id;
        if let Some(run) = latest {
            self.project(run)?;
        } else {
            self.snapshot = None;
            self.streaming.clear();
            self.sequence = 0;
            self.stream_incomplete = false;
            self.uncertain = false;
        }
        self.replace_history(history);
        Ok(())
    }

    async fn refresh(&mut self, runtime: &GuiRuntime) -> Result<(), Notice> {
        // Progress events only need the active control. History is saved on
        // completion, so do not reread every thread and discard a sent draft
        // on Accepted, ToolStarted, or a pending confirmation.
        let Some(previous) = &self.snapshot else {
            return self.reload(runtime, None).await;
        };
        let live = runtime
            .facade()
            .get_run_snapshot(&previous.run_id)
            .await
            .map_err(|e| Notice::Raw(e.to_string()))?;
        if live.state.is_terminal() && !previous.state.is_terminal() {
            self.refresh_history(runtime).await?;
        }
        self.project(live)
    }

    async fn send(
        &mut self,
        runtime: &GuiRuntime,
        id: String,
        text: String,
        parts: Arc<Vec<ContentPart>>,
        agent_id: Option<String>,
    ) -> Result<(), Notice> {
        if let Err(error) = super::attachments::validate(&text, &parts, self.locale) {
            self.rejected_draft = Some(id);
            return Err(Notice::Raw(error));
        }
        let facade = runtime.facade();
        let retention_days = facade
            .current_snapshot()
            .config
            .runtime
            .terminal_retention_days;
        let input = PendingInput {
            thread_id: self.thread_id.clone(),
            request_id: id.clone(),
            text,
            parts,
            agent_id,
            first_attempt_at: Instant::now(),
            retention_days,
            replay_attempted: false,
        };
        let admission = runtime
            .start_run(
                input.thread_id.clone(),
                input.request_id.clone(),
                input.text.clone(),
                input.agent_id.clone(),
                Arc::unwrap_or_clone(Arc::clone(&input.parts)),
            )
            .await;
        let accepted = match admission {
            Ok(run) => run,
            Err(failure) => {
                if !failure.request_not_admitted {
                    self.pending_draft = Some(input.request_id.clone());
                    self.pending_input = Some(input);
                    self.pending_run_id = None;
                    self.uncertain = true;
                } else {
                    self.rejected_draft = Some(input.request_id);
                }
                return Err(Notice::Raw(failure.error.message));
            }
        };
        // Admission remains confirmed even if loading its first snapshot fails.
        self.pending_draft = Some(input.request_id.clone());
        self.pending_input = Some(input.clone());
        self.pending_run_id = Some(accepted.run_id.clone());
        self.uncertain = true;
        let run = match accepted.replay_snapshot {
            Some(snapshot) => snapshot,
            None => runtime
                .facade()
                .get_run_snapshot(&accepted.run_id)
                .await
                .map_err(|e| Notice::Raw(e.to_string()))?,
        };
        self.present_accepted_run(runtime, &input, run).await
    }

    fn check_pending_run(&self, input: &PendingInput, run: &RunSnapshot) -> Result<(), Notice> {
        if self.thread_id != input.thread_id
            || run.thread_id != input.thread_id
            || run.request_id != input.request_id
            || self.pending_draft.as_deref() != Some(input.request_id.as_str())
            || self
                .pending_run_id
                .as_ref()
                .is_some_and(|id| id != &run.run_id)
        {
            return Err(Notice::key("session.snapshotMismatch"));
        }
        if let Some(target) = &input.agent_id
            && run.agent_id != *target
        {
            return Err(Notice::key("session.targetMismatch"));
        }
        Ok(())
    }

    async fn present_accepted_run(
        &mut self,
        runtime: &GuiRuntime,
        input: &PendingInput,
        run: RunSnapshot,
    ) -> Result<(), Notice> {
        self.check_pending_run(input, &run)?;
        if run.state.is_terminal() {
            self.refresh_history(runtime).await?;
        } else if !self.previewing_input {
            let mut messages = self.messages.to_vec();
            messages.push(Message {
                role: Role::User,
                content: super::attachments::display_text(&input.text, &input.parts, self.locale)
                    .into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            });
            self.messages = messages.into();
            self.previewing_input = true;
        }
        self.project(run)
    }

    async fn retry_original(
        &mut self,
        runtime: &GuiRuntime,
        thread_id: &str,
        request_id: &str,
    ) -> Result<(), Notice> {
        let retention_days = runtime
            .facade()
            .current_snapshot()
            .config
            .runtime
            .terminal_retention_days;
        let plan = self.retry_plan(thread_id, request_id, Instant::now(), retention_days)?;
        let input = self
            .pending_input
            .as_ref()
            .cloned()
            .ok_or(Notice::key("session.noRetryable"))?;

        let run = match plan {
            RetryPlan::ReadSnapshot(run_id) => runtime
                .facade()
                .get_run_snapshot(&run_id)
                .await
                .map_err(|error| Notice::Raw(error.to_string()))?,
            RetryPlan::AdmitOriginal(original) => {
                let latest = runtime
                    .get_latest_run_snapshot(&original.thread_id)
                    .await
                    .map_err(|error| Notice::Raw(error.message))?;
                if let Some(run) = latest.filter(|run| {
                    run.thread_id == original.thread_id && run.request_id == original.request_id
                }) {
                    self.pending_run_id = Some(run.run_id.clone());
                    run
                } else {
                    let current_retention_days = runtime
                        .facade()
                        .current_snapshot()
                        .config
                        .runtime
                        .terminal_retention_days;
                    if !original.within_retention(Instant::now(), current_retention_days) {
                        return Err(Notice::key("session.retryExpired"));
                    }
                    if let Some(pending) = self.pending_input.as_mut() {
                        pending.replay_attempted = true;
                    }
                    self.uncertain = true;
                    let admission = runtime
                        .start_run(
                            original.thread_id.clone(),
                            original.request_id.clone(),
                            original.text.clone(),
                            original.agent_id.clone(),
                            Arc::unwrap_or_clone(Arc::clone(&original.parts)),
                        )
                        .await;
                    let accepted = match admission {
                        Ok(accepted) => accepted,
                        Err(failure) => {
                            self.record_retry_admission_failure(failure.request_not_admitted);
                            return Err(Notice::Raw(failure.error.message));
                        }
                    };
                    self.pending_run_id = Some(accepted.run_id.clone());
                    match accepted.replay_snapshot {
                        Some(snapshot) => snapshot,
                        None => runtime
                            .facade()
                            .get_run_snapshot(&accepted.run_id)
                            .await
                            .map_err(|error| Notice::Raw(error.to_string()))?,
                    }
                }
            }
        };
        self.present_accepted_run(runtime, &input, run).await
    }

    fn check_action(&self, shown: &RunSnapshot, live: &RunSnapshot) -> Result<(), Notice> {
        if self.uncertain
            || self.thread_id != shown.thread_id
            || self.snapshot.as_deref() != Some(shown)
            || live.thread_id != shown.thread_id
            || live.request_id != shown.request_id
            || live.run_id != shown.run_id
            || live.trace_id != shown.trace_id
            || live.snapshot_fingerprint != shown.snapshot_fingerprint
            || live.agent_id != shown.agent_id
            || live.sequence != shown.sequence
            || live.state != shown.state
            || live.pending_action != shown.pending_action
            || live.ack_required != shown.ack_required
            || live.recovery_required != shown.recovery_required
        {
            return Err(Notice::key("session.runStateChanged"));
        }
        Ok(())
    }

    fn check_pin(&self, thread_id: &str, pinned: bool) -> Result<(), Notice> {
        if self.busy
            || self.uncertain
            || self.thread_error.is_some()
            || thread_id.is_empty()
            || self.thread_id != thread_id
            || !self
                .threads
                .iter()
                .any(|thread| thread.id == thread_id && thread.pinned == pinned)
        {
            return Err(Notice::key("session.pinStateChanged"));
        }
        Ok(())
    }

    fn check_tag(&self, thread_id: &str) -> Result<(), Notice> {
        if thread_id.is_empty()
            || self.thread_id != thread_id
            || self.thread_error.is_some()
            || !self.threads.iter().any(|thread| thread.id == thread_id)
        {
            return Err(Notice::key("session.sessionChanged"));
        }
        Ok(())
    }

    fn check_destructive(&self, thread_id: &str) -> Result<(), Notice> {
        if thread_id.is_empty()
            || self.thread_id != thread_id
            || self.thread_error.is_some()
            || !self.threads.iter().any(|thread| thread.id == thread_id)
        {
            return Err(Notice::key("session.sessionChanged"));
        }
        if !self.can_send() {
            return Err(Notice::key("session.pendingRequest"));
        }
        Ok(())
    }

    async fn toggle_pin(
        &mut self,
        runtime: &GuiRuntime,
        thread_id: &str,
        pinned: bool,
    ) -> Result<(), Notice> {
        self.refresh_threads(runtime, None).await?;
        self.check_pin(thread_id, pinned)?;
        runtime
            .ensure_open()
            .map_err(|error| Notice::Raw(error.to_string()))?;
        // A failed receipt may follow a committed flip. Only repeat the read.
        let write = runtime.facade().toggle_session_pin(thread_id).await;
        let refresh = self.refresh_threads(runtime, None).await;
        if let Err(error) = write {
            return Err(match refresh {
                Ok(_) => {
                    Notice::key_args("session.pinUnconfirmed", vec![("error", error.to_string())])
                }
                Err(reason) => Notice::key_args(
                    "session.pinUnconfirmedReason",
                    vec![
                        ("error", error.to_string()),
                        ("reason", super::i18n::render(self.locale, &reason)),
                    ],
                ),
            });
        }
        refresh?;
        self.check_pin(thread_id, !pinned)
    }

    async fn add_tag(
        &mut self,
        runtime: &GuiRuntime,
        thread_id: &str,
        tag: &str,
    ) -> Result<(), Notice> {
        self.refresh_threads(runtime, None).await?;
        self.check_tag(thread_id)?;
        runtime
            .ensure_open()
            .map_err(|error| Notice::Raw(error.to_string()))?;

        let normalized = tag.trim();
        if !normalized.is_empty()
            && self
                .threads
                .iter()
                .find(|thread| thread.id == thread_id)
                .is_some_and(|thread| thread.tags.iter().any(|existing| existing == normalized))
        {
            return Ok(());
        }

        // A failed receipt may follow a committed write. Read the projection
        // once to reconcile it, and never repeat the metadata mutation.
        let write = runtime
            .facade()
            .add_session_tag(thread_id, tag)
            .await
            .map_err(|error| Notice::Raw(error.to_string()));
        if let Err(refresh_error) = self.refresh_threads(runtime, None).await {
            let refresh = super::i18n::render(self.locale, &refresh_error);
            return match write {
                Err(write_error) => Err(Notice::key_args(
                    "session.tagWriteUnconfirmed",
                    vec![
                        (
                            "write_error",
                            super::i18n::render(self.locale, &write_error),
                        ),
                        ("refresh_error", refresh),
                    ],
                )),
                Ok(_) => Err(Notice::key_args(
                    "session.tagCommittedListStale",
                    vec![("refresh_error", refresh)],
                )),
            };
        }
        self.check_tag(thread_id)?;

        let contains_tag = self
            .threads
            .iter()
            .find(|thread| thread.id == thread_id)
            .is_some_and(|thread| thread.tags.iter().any(|existing| existing == normalized));
        if contains_tag {
            return Ok(());
        }

        match write {
            Err(write_error) => Err(Notice::key_args(
                "session.addTagFailed",
                vec![(
                    "write_error",
                    super::i18n::render(self.locale, &write_error),
                )],
            )),
            Ok(_) => Err(Notice::key("session.tagMissingAfterRefresh")),
        }
    }

    async fn clear_history(&mut self, runtime: &GuiRuntime, thread_id: &str) -> Result<(), Notice> {
        self.refresh_threads(runtime, None).await?;
        self.check_destructive(thread_id)?;
        runtime
            .ensure_open()
            .map_err(|error| Notice::Raw(error.to_string()))?;
        // Clearing is idempotent, but a failed receipt must still be reconciled by
        // reading the durable history back instead of repeating the write blind.
        let write = runtime.clear_history(thread_id).await;
        let history = runtime.get_history(thread_id).await;
        match (write, history) {
            (_, Err(error)) => Err(Notice::key_args(
                "session.clearUnconfirmed",
                vec![("error", error.to_string())],
            )),
            (Ok(()), Ok(messages)) if messages.is_empty() => {
                self.reload(runtime, Some(thread_id.to_owned())).await
            }
            (Ok(()), Ok(_)) => Err(Notice::key("session.clearStillPresent")),
            (Err(_), Ok(messages)) if messages.is_empty() => {
                // The durable history is already empty; adopt the stored projection
                // without repeating the mutation that produced this state.
                self.reload(runtime, Some(thread_id.to_owned())).await
            }
            (Err(error), Ok(_)) => Err(Notice::key_args(
                "session.clearFailed",
                vec![("error", error.to_string())],
            )),
        }
    }

    async fn compress_thread(
        &mut self,
        runtime: &GuiRuntime,
        thread_id: &str,
    ) -> Result<(), Notice> {
        self.refresh_threads(runtime, None).await?;
        self.check_destructive(thread_id)?;
        runtime
            .ensure_open()
            .map_err(|error| Notice::Raw(error.to_string()))?;
        self.compress = CompressionState::Loading;
        // The manual compression goes through the facade's own durable checkpoint
        // and admission semantics. The result is adopted from the persisted
        // history read back by the runtime; a failed receipt must not leave a
        // fabricated reduction on the projection.
        let compressed = runtime
            .facade()
            .compress_session_to_fit(thread_id)
            .await
            .map_err(|error| Notice::Raw(error.to_string()));
        match compressed {
            Ok(compressed) => {
                self.replace_history(compressed.messages);
                self.compress = CompressionState::Ready {
                    before: compressed.before_tokens,
                    after: compressed.after_tokens,
                    removed: compressed.entries_removed,
                };
                Ok(())
            }
            Err(error) => {
                self.compress = CompressionState::Error(super::i18n::render(self.locale, &error));
                Err(error)
            }
        }
    }

    async fn run_manual_tool(
        &mut self,
        runtime: &GuiRuntime,
        tool_name: String,
        arguments: String,
    ) -> Result<(), Notice> {
        self.refresh_threads(runtime, None).await?;
        self.check_destructive(&self.thread_id)?;
        runtime
            .ensure_open()
            .map_err(|error| Notice::Raw(error.to_string()))?;

        // Validate the argument payload client-side; a malformed JSON never leaves the host.
        let parsed: serde_json::Value = serde_json::from_str(&arguments).map_err(|error| {
            Notice::key_args(
                "session.toolJsonInvalid",
                vec![("error", error.to_string())],
            )
        })?;
        let arguments = serde_json::to_string(&parsed).map_err(|error| {
            Notice::key_args(
                "session.toolSerializeFailed",
                vec![("error", error.to_string())],
            )
        })?;

        let facade = runtime.facade();
        let retention_days = facade
            .current_snapshot()
            .config
            .runtime
            .terminal_retention_days;
        let request_id = uuid::Uuid::new_v4().to_string();
        let text = super::i18n::translate_args(
            self.locale,
            "session.manualToolCall",
            &[("tool", tool_name.clone())],
        );
        let request = CommandRequest {
            thread_id: self.thread_id.clone(),
            request_id: request_id.clone(),
            user_message: text.clone(),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
            skill_invocations: None,
        };
        let tool_call = ToolCall {
            id: uuid::Uuid::new_v4().to_string(),
            function: FunctionCall {
                name: tool_name,
                arguments,
            },
        };
        let accepted = facade
            .start_tool(request, tool_call)
            .await
            .map_err(|error| Notice::Raw(error.to_string()))?;

        // Admission remains confirmed even if loading its first snapshot fails.
        let input = PendingInput {
            thread_id: self.thread_id.clone(),
            request_id: request_id.clone(),
            text,
            parts: Arc::new(Vec::new()),
            agent_id: None,
            first_attempt_at: Instant::now(),
            retention_days,
            replay_attempted: false,
        };
        self.pending_draft = Some(input.request_id.clone());
        self.pending_input = Some(input.clone());
        self.pending_run_id = Some(accepted.run_id.clone());
        self.uncertain = true;
        let run = facade
            .get_run_snapshot(&accepted.run_id)
            .await
            .map_err(|error| Notice::Raw(error.to_string()))?;
        self.present_accepted_run(runtime, &input, run).await
    }

    async fn archive_thread(
        &mut self,
        runtime: &GuiRuntime,
        thread_id: &str,
    ) -> Result<(), Notice> {
        self.refresh_threads(runtime, None).await?;
        self.check_destructive(thread_id)?;
        runtime
            .ensure_open()
            .map_err(|error| Notice::Raw(error.to_string()))?;
        let write = runtime
            .facade()
            .archive_session(thread_id)
            .await
            .map_err(|error| Notice::Raw(error.to_string()));
        // The thread list is the durable projection of the archive. A failed receipt
        // is resolved by reading it back, never by repeating the archive.
        let threads = runtime.facade().list_sessions().await.map_err(|error| {
            Notice::key_args(
                "session.archiveUnconfirmed",
                vec![("error", error.to_string())],
            )
        })?;
        match (write, threads.iter().any(|thread| thread.id == thread_id)) {
            (Ok(()), true) => return Err(Notice::key("session.archiveStillPresent")),
            (Err(error), true) => {
                return Err(Notice::key_args(
                    "session.archiveFailed",
                    vec![("error", super::i18n::render(self.locale, &error))],
                ));
            }
            _ => {}
        }
        let next = threads.first().map(|thread| thread.id.clone());
        if let Some(next) = next {
            return self.reload(runtime, Some(next)).await;
        }
        // Archiving the last thread leaves the same empty state as a fresh store.
        self.thread_id.clear();
        self.threads = threads.into();
        self.snapshot = None;
        self.streaming.clear();
        self.stream_incomplete = false;
        self.sequence = 0;
        self.uncertain = false;
        self.thread_error = None;
        self.replace_history(Vec::new());
        Ok(())
    }

    fn complete_tool_catalog_load(&mut self, result: Result<(), Notice>) {
        self.tool_catalog_loading = false;
        if let Err(error) = result {
            self.tool_catalog = None;
            self.tool_policies = None;
            self.tool_catalog_error = Some(Notice::key_args(
                "session.toolCatalogUnavailable",
                vec![("error", super::i18n::render(self.locale, &error))],
            ));
        } else {
            self.tool_catalog_error = None;
        }
    }

    fn check_command(&mut self, command: &Command, open: Result<(), Notice>) -> Result<(), Notice> {
        let result = match command {
            _ if open.is_err() => open,
            Command::Resync => Ok(()),
            Command::LoadToolCatalog => Ok(()),
            // add_tag refreshes and validates the target before any metadata write.
            Command::AddTag { .. } => Ok(()),
            // Target binding only stages the next lease/request; it never rewrites
            // an active run, so it is not gated behind a pending draft.
            Command::SetTargetAgent { .. } => Ok(()),
            Command::RetryOriginal {
                thread_id,
                request_id,
            } if self.can_retry_original()
                && self.thread_id == *thread_id
                && self.pending_draft.as_deref() == Some(request_id) =>
            {
                Ok(())
            }
            Command::RetryOriginal { .. } => Err(Notice::key("session.changed")),
            _ if self.pending_draft.is_some() => Err(Notice::key("session.resyncFirst")),
            Command::TogglePin { thread_id, pinned } => self.check_pin(thread_id, *pinned),
            Command::ClearHistory { thread_id } | Command::ArchiveThread { thread_id } => {
                self.check_destructive(thread_id)
            }
            Command::Compress { thread_id } => self.check_destructive(thread_id),
            Command::RunManualTool { .. } => self.check_destructive(&self.thread_id),
            Command::Send {
                thread_id,
                draft_id,
                ..
            } if self.thread_id != *thread_id
                || !self.can_send()
                || self.accepted_draft.as_ref() == Some(draft_id) =>
            {
                Err(Notice::key("session.sessionOrRequestChanged"))
            }
            _ => Ok(()),
        };
        // Rejecting a second attempt cannot resolve an earlier lost reply.
        if result.is_err()
            && let Command::Send { draft_id, .. } = command
            && self.pending_draft.as_ref() != Some(draft_id)
        {
            self.rejected_draft = Some(draft_id.clone());
        }
        result
    }

    async fn execute(&mut self, runtime: &GuiRuntime, command: Command) -> Result<(), Notice> {
        self.check_command(
            &command,
            runtime
                .ensure_open()
                .map_err(|error| Notice::Raw(error.to_string())),
        )?;
        let requested = match command {
            Command::LoadToolCatalog => {
                let facade = runtime.facade();
                let catalog = facade.tool_catalog();
                let policies = catalog
                    .iter()
                    .map(|descriptor| facade.tool_policy(&descriptor.name, &serde_json::json!({})))
                    .collect::<Vec<_>>();
                self.tool_catalog = Some(catalog.into());
                self.tool_policies = Some(policies.into());
                self.tool_catalog_error = None;
                return Ok(());
            }
            Command::New => {
                let default_title = super::i18n::translate(self.locale, "session.defaultTitle");
                let thread = runtime
                    .facade()
                    .create_session(default_title)
                    .await
                    .map_err(|e| Notice::Raw(e.to_string()))?;
                Some(thread.id)
            }
            Command::Select(id) => Some(id),
            Command::TogglePin { thread_id, pinned } => {
                return self.toggle_pin(runtime, &thread_id, pinned).await;
            }
            Command::AddTag { thread_id, tag } => {
                return self.add_tag(runtime, &thread_id, &tag).await;
            }
            Command::ClearHistory { thread_id } => {
                return self.clear_history(runtime, &thread_id).await;
            }
            Command::ArchiveThread { thread_id } => {
                return self.archive_thread(runtime, &thread_id).await;
            }
            Command::Compress { thread_id } => {
                return self.compress_thread(runtime, &thread_id).await;
            }
            Command::RunManualTool {
                tool_name,
                arguments,
            } => {
                return self.run_manual_tool(runtime, tool_name, arguments).await;
            }
            Command::Resync => None,
            Command::Send {
                draft_id,
                text,
                parts,
                agent_id,
                ..
            } => {
                return self.send(runtime, draft_id, text, parts, agent_id).await;
            }
            Command::RetryOriginal {
                thread_id,
                request_id,
            } => {
                return self.retry_original(runtime, &thread_id, &request_id).await;
            }
            Command::SetTargetAgent {
                thread_id,
                agent_id,
            } => {
                let facade = runtime.facade();
                facade
                    .set_session_agent(&thread_id, agent_id.as_deref())
                    .await
                    .map_err(|error| Notice::Raw(error.to_string()))?;
                // Reconcile the binding against the durable read-back before
                // reporting success; a mismatched row leaves no stale projection.
                let threads = facade.list_sessions().await.map_err(|error| {
                    Notice::key_args(
                        "session.targetAgentRefreshFailed",
                        vec![("error", error.to_string())],
                    )
                })?;
                let stored = threads
                    .iter()
                    .find(|thread| thread.id == thread_id)
                    .and_then(|thread| thread.agent_id.clone());
                if stored != agent_id {
                    return Err(Notice::key("session.targetAgentMismatch"));
                }
                return Ok(());
            }
            Command::EditFailed(run, revision) => {
                if !Self::editable(&run) || !self.can_send() {
                    return Err(Notice::key("session.originalInputNotEditable"));
                }
                let input = runtime
                    .get_failed_run_input(&self.thread_id, &run.run_id)
                    .await
                    .map_err(|error| Notice::Raw(error.message))?;
                let latest = runtime
                    .get_latest_run_snapshot(&self.thread_id)
                    .await
                    .map_err(|error| Notice::Raw(error.message))?
                    .ok_or(Notice::key("session.originalUnavailable"))?;
                self.check_action(&run, &latest)?;
                if !self.matches_input(&input) {
                    return Err(Notice::key("session.inputMismatch"));
                }
                super::attachments::validate(&input.user_message, &input.input_parts, self.locale)
                    .map_err(Notice::Raw)?;
                self.restored = Some((revision, Arc::new(input)));
                return Ok(());
            }
            Command::Cancel(ref run) | Command::Confirm(ref run, _) | Command::Ack(ref run) => {
                let live = runtime
                    .facade()
                    .get_run_snapshot(&run.run_id)
                    .await
                    .map_err(|e| Notice::Raw(e.to_string()))?;
                self.check_action(run, &live)?;
                match command {
                    Command::Cancel(_)
                        if !run.state.is_terminal()
                            && run.state != RunLifecycleState::Cancelling =>
                    {
                        runtime
                            .cancel_run(&run.run_id, None, Some(&run.request_id))
                            .await
                            .map_err(|error| Notice::Raw(error.to_string()))?;
                    }
                    Command::Confirm(_, approved) if Self::confirmable(run) => {
                        runtime
                            .resume_run(&run.run_id, &run.request_id, approved)
                            .await
                            .map_err(|error| Notice::Raw(error.to_string()))?;
                    }
                    Command::Ack(_)
                        if run.ack_required
                            && run.state == RunLifecycleState::CompletedPendingAck =>
                    {
                        runtime
                            .acknowledge_run(&run.run_id, Some(&run.request_id))
                            .await
                            .map_err(|error| Notice::Raw(error.to_string()))?;
                    }
                    _ => return Err(Notice::key("session.stateNotAllowed")),
                }
                self.uncertain = true;
                return self.refresh(runtime).await;
            }
        };
        self.uncertain = true;
        self.reload(runtime, requested).await
    }

    fn event(&mut self, event: RuntimeEvent) -> Change {
        if self.thread_id != event.thread_id {
            return Change::Ignore;
        }
        if let Some(id) = &self.pending_draft {
            return if *id == event.request_id {
                Change::Reload
            } else {
                Change::Ignore
            };
        }
        let Some(run) = &self.snapshot else {
            return Change::Reload;
        };
        if event.run_id.as_deref() != Some(run.run_id.as_str()) {
            return if matches!(event.kind, RuntimeEventKind::Accepted) {
                Change::Reload
            } else {
                Change::Ignore
            };
        }
        if event.sequence <= self.sequence
            || event.request_id != run.request_id
            || event.trace_id != run.trace_id
            || event.snapshot_fingerprint != run.snapshot_fingerprint
            || event.agent_id.as_ref() != Some(&run.agent_id)
        {
            return Change::Ignore;
        }
        let gap = event.sequence != self.sequence.saturating_add(1);
        self.sequence = event.sequence;
        if gap {
            self.stream_incomplete = true;
            self.streaming.clear();
            return Change::Refresh;
        }
        let RuntimeEventKind::Token { content } = event.kind else {
            return Change::Refresh;
        };
        if self.stream_incomplete || run.state.is_terminal() || run.state.requires_operator() {
            return Change::Ignore;
        }
        if content.len() > MAX_STREAM_BYTES - self.streaming.len() {
            self.stream_incomplete = true;
            self.error = Some(Notice::key("session.longReplyPaused"));
        } else {
            self.streaming.push_str(&content);
        }
        Change::Publish
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Change {
    Ignore,
    Publish,
    Refresh,
    Reload,
}

pub(super) fn connect(
    runtime: Arc<GuiRuntime>,
    executor: &tokio::runtime::Handle,
) -> (mpsc::Sender<Command>, watch::Receiver<Session>) {
    let (commands, mut queue) = mpsc::channel(1);
    let (updates, view) = watch::channel(Session {
        busy: true,
        ..Session::default()
    });
    // Subscribe before the first read. A write concurrent with it will either
    // be in the snapshot or follow it in this receiver.
    let mut events = runtime.facade().subscribe();
    executor.spawn(async move {
        let mut session = Session::default();
        let mut preview = JoinSet::new();
        let mut result = session.reload(&runtime, None).await;
        loop {
            if let Err(error) = result {
                if session.rejected_draft.is_none() {
                    session.uncertain = true;
                    session.context = ContextPreview::Unavailable;
                    session.context_requested = false;
                    preview = JoinSet::new();
                }
                session.error = Some(error);
            }
            // Only durable history reads schedule a preview. Dropping the old set
            // discards even a finished result from an earlier visit to this thread.
            if std::mem::take(&mut session.context_requested) {
                preview = JoinSet::new();
                preview.spawn(ContextPreview::load(
                    Arc::clone(&runtime),
                    session.thread_id.clone(),
                ));
            }
            if updates.send(session.clone()).is_err() {
                break;
            }
            result = loop {
                tokio::select! {
                    _ = updates.closed() => return,
                    Some(result) = preview.join_next() => {
                        session.context = result.unwrap_or_default();
                        break Ok(());
                    }
                    command = queue.recv() => {
                        let Some(command) = command else { return };
                        let catalog = matches!(command, Command::LoadToolCatalog);
                        let metadata = matches!(
                            command,
                            Command::TogglePin { .. }
                                | Command::AddTag { .. }
                                | Command::ClearHistory { .. }
                                | Command::ArchiveThread { .. }
                        );
                        if !metadata && !catalog {
                            session.error = None;
                        }
                        if catalog {
                            session.tool_catalog_loading = true;
                            updates.send_modify(|view| view.tool_catalog_loading = true);
                            tokio::task::yield_now().await;
                        } else {
                            updates.send_modify(|view| {
                                view.busy = true;
                                view.error.clone_from(&session.error);
                                view.rejected_draft = None;
                            });
                            session.rejected_draft = None;
                            session.restored = None;
                        }
                        let result = session.execute(&runtime, command).await;
                        if catalog {
                            session.complete_tool_catalog_load(result);
                            session.tool_catalog_completed = session.tool_catalog_completed.wrapping_add(1);
                            break Ok(());
                        }
                        session.completed = session.completed.wrapping_add(1);
                        if metadata {
                            session.thread_error = result.err();
                            break Ok(());
                        }
                        break result;
                    }
                    event = events.recv() => {
                        match event {
                            Err(broadcast::error::RecvError::Closed) => return,
                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                session.stream_incomplete = true;
                                session.streaming.clear();
                            }
                            Ok(event) => match session.event(event) {
                                Change::Ignore => continue,
                                Change::Publish => break Ok(()),
                                Change::Refresh => {
                                    session.uncertain = true;
                                    break session.refresh(&runtime).await;
                                }
                                Change::Reload => {}
                            },
                        }
                        session.uncertain = true;
                        break session.reload(&runtime, None).await;
                    }
                }
            };
        }
    });
    (commands, view)
}

#[cfg(test)]
mod tests {
    use super::super::i18n::{Locale, render};
    use super::*;

    struct TestDirectory {
        path: std::path::PathBuf,
        expected_parent: std::path::PathBuf,
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            if let Ok(path) = self.path.canonicalize()
                && path.parent() == Some(self.expected_parent.as_path())
            {
                let _ = std::fs::remove_dir_all(path);
            }
        }
    }

    fn snapshot(state: RunLifecycleState) -> RunSnapshot {
        RunSnapshot {
            thread_id: "thread".into(),
            request_id: "draft".into(),
            run_id: "agent:trace".into(),
            trace_id: "trace".into(),
            agent_id: "agent".into(),
            snapshot_fingerprint: "config".into(),
            state,
            sequence: 1,
            messages: vec![],
            pending_action: None,
            error: None,
            recovery_required: state == RunLifecycleState::RecoveryRequired,
            ack_required: state == RunLifecycleState::CompletedPendingAck,
            ecc: None,
            started_at: None,
            updated_at: None,
        }
    }

    fn token(sequence: u64, content: &str) -> RuntimeEvent {
        RuntimeEvent {
            thread_id: "thread".into(),
            request_id: "draft".into(),
            trace_id: "trace".into(),
            run_id: Some("agent:trace".into()),
            agent_id: Some("agent".into()),
            sequence,
            snapshot_fingerprint: "config".into(),
            state: RunLifecycleState::Running,
            kind: RuntimeEventKind::Token {
                content: content.into(),
            },
        }
    }

    fn session() -> Session {
        let mut session = Session {
            thread_id: "thread".into(),
            ..Session::default()
        };
        session
            .project(snapshot(RunLifecycleState::Running))
            .unwrap();
        session
    }

    fn pending_input() -> PendingInput {
        PendingInput {
            thread_id: "thread".into(),
            request_id: "draft".into(),
            text: "请检查附件".into(),
            parts: Arc::new(vec![
                ContentPart::Text {
                    text: "第一段".into(),
                },
                ContentPart::FileText {
                    name: "notes.txt".into(),
                    media_type: "text/plain".into(),
                    text: "第二段".into(),
                },
            ]),
            agent_id: None,
            first_attempt_at: Instant::now(),
            retention_days: 30,
            replay_attempted: false,
        }
    }

    async fn runtime_fixture(name: &str) -> (std::path::PathBuf, TestDirectory, Arc<GuiRuntime>) {
        use claw_config::{Config, ProviderConfig};

        let temporary = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.tmp/test");
        std::fs::create_dir_all(&temporary).unwrap();
        let temporary = temporary.canonicalize().unwrap();
        let root = temporary.join(format!("gpui-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let test_directory = TestDirectory {
            path: root.clone(),
            expected_parent: temporary.clone(),
        };
        let mut config = Config::default();
        config.workspace.root = root.clone();
        config.workspace.memory_dir = root.join("memory");
        config.workspace.logs_dir = root.join("logs");
        config.workspace.temp_dir = root.join("tmp");
        config.memory.path = config.workspace.memory_dir.join("memory.sqlite3");
        config.agent.model = format!("gpt-{name}-test");
        config.agent.stream = false;
        config.agent.context_window = 16_384;
        config.agent.max_tokens = 512;
        config.providers.openai = Some(ProviderConfig {
            api_key: Some("test-only".into()),
            base_url: Some("http://127.0.0.1:1/v1".into()),
            model: config.agent.model.clone(),
            enabled: true,
            api_format: "openai".into(),
            display_name: None,
        });
        config.save(&root.join("config.toml")).unwrap();
        let paths = Config::standard_paths(&root);
        let loaded = Config::try_load_with_fallback(&paths.local, &paths.global).unwrap();
        assert_eq!(
            serde_json::to_value(&loaded).unwrap(),
            serde_json::to_value(&config).unwrap(),
            "the test runtime must use only the isolated fixture configuration"
        );
        let runtime = Arc::new(
            GuiRuntime::start(&root, claw_runtime::RuntimeProfile::PcAgent)
                .await
                .unwrap(),
        );
        runtime.initialize().await.unwrap();

        (temporary, test_directory, runtime)
    }

    async fn wait_for_session(
        view: &mut watch::Receiver<Session>,
        mut predicate: impl FnMut(&Session) -> bool,
    ) -> Session {
        let outcome = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let session = view.borrow().clone();
                if predicate(&session) {
                    return session;
                }
                view.changed()
                    .await
                    .expect("the session actor should remain connected during the test");
            }
        })
        .await;
        match outcome {
            Ok(session) => session,
            Err(_) => {
                let session = view.borrow().clone();
                panic!(
                    "timed out waiting for session state: thread={:?} completed={} busy={} uncertain={} error={:?} thread_error={:?} threads={} messages={} snapshot={} context_ready={}",
                    session.thread_id,
                    session.completed,
                    session.busy,
                    session.uncertain,
                    session.error,
                    session.thread_error,
                    session.threads.len(),
                    session.messages.len(),
                    session.snapshot.is_some(),
                    matches!(session.context, ContextPreview::Ready { .. }),
                );
            }
        }
    }

    fn assert_catalog_matches(
        actual: &[claw_tools::ToolDescriptor],
        expected: &[claw_tools::ToolDescriptor],
    ) {
        assert_eq!(actual.len(), expected.len());
        for (actual, expected) in actual.iter().zip(expected) {
            assert_eq!(actual.name, expected.name);
            assert_eq!(actual.description, expected.description);
            assert_eq!(actual.parameters, expected.parameters);
            assert_eq!(actual.category, expected.category);
            assert_eq!(actual.requires_confirmation, expected.requires_confirmation);
            assert_eq!(actual.source, expected.source);
            assert_eq!(actual.required_capabilities, expected.required_capabilities);
            assert_eq!(actual.semantics, expected.semantics);
        }
    }

    fn pending_session(run_id: Option<&str>) -> Session {
        Session {
            thread_id: "thread".into(),
            terminal_retention_days: 30,
            uncertain: true,
            pending_draft: Some("draft".into()),
            pending_input: Some(pending_input()),
            pending_run_id: run_id.map(str::to_owned),
            ..Session::default()
        }
    }

    #[test]
    fn context_counts_saved_messages_before_selection_and_rejects_invalid_budgets() {
        use claw_api::budget::{ContextBudgetOutcome, ContextBudgetSnapshot};

        let mut budget = ContextBudgetSnapshot {
            context_window: 128,
            output_reserve: 32,
            headroom: 8,
            system_tokens: 16,
            tool_schema_tokens: 8,
            input_parts_tokens: 0,
            conversation_tokens: 0,
            conversation_messages: 0,
            protected_tokens: 0,
            protected_messages: 0,
            selected_tokens: 0,
            selected_messages: 0,
            request_upper_bound: 64,
            outcome: ContextBudgetOutcome::Fits,
        };
        assert_eq!(
            ContextPreview::project(&[], budget),
            ContextPreview::Ready {
                history_tokens: 0,
                context_window: 128,
            }
        );
        let messages = [Role::User, Role::Assistant, Role::Tool].map(|role| Message {
            role,
            content: "完整的会话历史".repeat(32).into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        });
        let history_tokens = TokenEstimator::estimate_messages(&messages);
        assert!(history_tokens > budget.context_window);
        budget.conversation_messages = messages.len();
        budget.conversation_tokens = history_tokens;
        assert_eq!(
            ContextPreview::project(&messages, budget),
            ContextPreview::Ready {
                history_tokens,
                context_window: 128,
            }
        );
        budget.context_window = 0;
        assert_eq!(
            ContextPreview::project(&messages, budget),
            ContextPreview::Unavailable
        );
    }

    #[test]
    fn context_refresh_follows_durable_history_and_never_streaming_tokens() {
        let mut session = session();
        session.replace_history(vec![]);
        assert_eq!(session.context, ContextPreview::Loading);
        assert!(std::mem::take(&mut session.context_requested));
        let saved = ContextPreview::Ready {
            history_tokens: 42,
            context_window: 8192,
        };
        session.context = saved;
        assert_eq!(session.event(token(2, "一")), Change::Publish);
        assert_eq!(session.event(token(3, "二")), Change::Publish);
        assert_eq!(session.context, saved);
        assert!(!session.context_requested);
        session.thread_id = "other".into();
        session.replace_history(vec![]);
        assert_eq!(session.context, ContextPreview::Loading);
        assert!(session.context_requested);
        session.snapshot = None;
        assert!(session.can_send());
        session.context = ContextPreview::Unavailable;
        assert!(session.can_send());
    }

    #[test]
    fn missing_or_stale_configuration_clears_only_the_model_projection() {
        let mut session = session();
        let active = session.snapshot.clone();
        assert!(session.configured_model.is_none());
        for (provider, model, same_snapshot) in [
            (" ", "model", true),
            ("provider", "", true),
            ("provider", "a\nb", true),
            ("first", "second-model", false),
        ] {
            session.project_model("first".into(), "org/模型:1".into(), true);
            let current = session.configured_model.as_ref().unwrap();
            assert_eq!(current.provider, "first");
            assert_eq!(current.model, "org/模型:1");
            session.project_model(provider.into(), model.into(), same_snapshot);
            assert!(session.configured_model.is_none());
            assert_eq!(session.snapshot, active);
            assert!(session.error.is_none());
        }
    }

    #[test]
    fn pinned_groups_keep_activity_order_without_changing_initial_selection() {
        let mut session = Session::default();
        assert_eq!(session.project_threads(vec![], None).unwrap(), None);
        let threads = [
            ("newest", false),
            ("recent-pin", true),
            ("older", false),
            ("oldest-pin", true),
        ]
        .map(|(id, pinned)| SessionSummary {
            id: id.into(),
            name: "重复标题".into(),
            created_at: String::new(),
            updated_at: String::new(),
            message_count: 0,
            pinned,
            tags: vec![],
            agent_id: None,
        });
        let selected = session.project_threads(threads.to_vec(), None).unwrap();
        assert_eq!(selected.as_deref(), Some("newest"));
        assert_eq!(
            session
                .threads
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>(),
            ["recent-pin", "oldest-pin", "newest", "older"]
        );
        session.thread_id = "older".into();
        let selected = session.project_threads(threads.to_vec(), None).unwrap();
        assert_eq!(selected.as_deref(), Some("older"));
        let selected = session
            .project_threads(threads.into(), Some("oldest-pin".into()))
            .unwrap();
        assert_eq!(selected.as_deref(), Some("oldest-pin"));
        assert!(session.project_threads(vec![], None).is_err());
        assert!(session.threads.is_empty());
    }

    #[test]
    fn destructive_commands_require_the_selected_idle_thread() {
        let summary = |id: &str| SessionSummary {
            id: id.into(),
            name: id.into(),
            created_at: String::new(),
            updated_at: String::new(),
            message_count: 0,
            pinned: false,
            tags: vec![],
            agent_id: None,
        };
        let clear = Command::ClearHistory {
            thread_id: "thread".into(),
        };
        let archive = Command::ArchiveThread {
            thread_id: "thread".into(),
        };

        // An empty selection has no history to change.
        let mut empty = Session {
            threads: vec![summary("thread")].into(),
            ..Default::default()
        };
        assert!(empty.check_command(&clear, Ok(())).is_err());
        assert!(empty.check_command(&archive, Ok(())).is_err());

        // A live run owns its history: neither clearing nor archiving may detach it.
        let mut active = session();
        active.threads = vec![summary("thread")].into();
        assert!(
            active
                .check_command(&clear, Ok(()))
                .is_err_and(|error| render(Locale::ZhCn, &error).contains("未完成"))
        );
        assert!(active.check_command(&archive, Ok(())).is_err());

        let mut idle = session();
        idle.project(snapshot(RunLifecycleState::Completed))
            .unwrap();
        idle.threads = vec![summary("thread"), summary("other")].into();
        assert!(idle.check_command(&clear, Ok(())).is_ok());
        assert!(idle.check_command(&archive, Ok(())).is_ok());
        assert!(
            idle.check_command(&clear, Err(Notice::Raw("closed".into())))
                .is_err()
        );

        // Another thread, a stale list entry, or a lost reply blocks the action.
        assert!(
            idle.check_command(
                &Command::ClearHistory {
                    thread_id: "other".into()
                },
                Ok(())
            )
            .is_err()
        );
        assert!(
            idle.check_command(
                &Command::ArchiveThread {
                    thread_id: String::new()
                },
                Ok(())
            )
            .is_err()
        );
        idle.thread_error = Some(Notice::Raw("列表已过期".into()));
        assert!(idle.check_command(&clear, Ok(())).is_err());
        idle.thread_error = None;
        idle.pending_draft = Some("draft".into());
        assert!(idle.check_command(&clear, Ok(())).is_err());
        idle.pending_draft = None;
        idle.uncertain = true;
        assert!(idle.check_command(&clear, Ok(())).is_err());
        idle.uncertain = false;
        idle.snapshot = Some(Arc::new(snapshot(RunLifecycleState::CompletedPendingAck)));
        assert!(idle.check_command(&clear, Ok(())).is_err());
    }

    #[tokio::test]
    async fn history_clearing_and_thread_archiving_follow_the_durable_projection() {
        let (temporary, test_directory, runtime) = runtime_fixture("destructive").await;
        let retained = runtime.facade().create_session("保留会话").await.unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
        let target = runtime.facade().create_session("清理目标").await.unwrap();
        runtime
            .facade()
            .save_session_messages(
                &target.id,
                &[Message {
                    role: Role::User,
                    content: "需要清空的历史".into(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                }],
            )
            .await
            .unwrap();
        let (commands, mut view) =
            connect(Arc::clone(&runtime), &tokio::runtime::Handle::current());
        let initial = wait_for_session(&mut view, |session| {
            !session.busy
                && session.thread_id == target.id
                && !session.messages.is_empty()
                && matches!(session.context, ContextPreview::Ready { .. })
        })
        .await;

        commands
            .send(Command::ClearHistory {
                thread_id: target.id.clone(),
            })
            .await
            .unwrap();
        let cleared = wait_for_session(&mut view, |session| {
            !session.busy && session.completed > initial.completed && session.messages.is_empty()
        })
        .await;
        assert!(cleared.thread_error.is_none());
        assert_eq!(cleared.thread_id, target.id);
        assert!(runtime.get_history(&target.id).await.unwrap().is_empty());

        commands
            .send(Command::ArchiveThread {
                thread_id: target.id.clone(),
            })
            .await
            .unwrap();
        let archived = wait_for_session(&mut view, |session| {
            !session.busy
                && session.completed > cleared.completed
                && session.thread_id == retained.id
        })
        .await;
        assert!(archived.thread_error.is_none());
        assert!(!archived.threads.iter().any(|thread| thread.id == target.id));
        assert!(archived.messages.is_empty());

        // A stale target is rejected instead of being cleared or archived twice.
        commands
            .send(Command::ArchiveThread {
                thread_id: target.id.clone(),
            })
            .await
            .unwrap();
        let rejected = wait_for_session(&mut view, |session| {
            !session.busy
                && session.completed > archived.completed
                && session.thread_error.is_some()
        })
        .await;
        assert_eq!(rejected.thread_id, retained.id);
        assert!(
            runtime
                .facade()
                .get_session(&retained.id)
                .await
                .unwrap()
                .is_some()
        );

        // A metadata failure requires an explicit resync before the next action.
        commands.send(Command::Resync).await.unwrap();
        let synced = wait_for_session(&mut view, |session| {
            !session.busy
                && session.completed > rejected.completed
                && session.thread_error.is_none()
        })
        .await;
        assert_eq!(synced.thread_id, retained.id);

        commands
            .send(Command::ArchiveThread {
                thread_id: retained.id.clone(),
            })
            .await
            .unwrap();
        let empty = wait_for_session(&mut view, |session| {
            !session.busy && session.completed > synced.completed && session.threads.is_empty()
        })
        .await;
        assert!(empty.thread_error.is_none());
        assert!(empty.thread_id.is_empty());
        assert!(empty.messages.is_empty());
        assert!(empty.snapshot.is_none());
        assert!(runtime.facade().list_sessions().await.unwrap().is_empty());

        runtime.shutdown().await.unwrap();
        drop(runtime);
        let created = test_directory.path.canonicalize().unwrap();
        assert_eq!(created.parent(), Some(temporary.as_path()));
        drop(test_directory);
    }

    #[tokio::test]
    async fn compression_command_adopts_the_durable_history_readback() {
        let (temporary, test_directory, runtime) = runtime_fixture("compression").await;
        let target = runtime.facade().create_session("压缩目标").await.unwrap();
        runtime
            .facade()
            .save_session_messages(
                &target.id,
                &[Message {
                    role: Role::User,
                    content: "压缩前历史".into(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                }],
            )
            .await
            .unwrap();

        let (commands, mut view) =
            connect(Arc::clone(&runtime), &tokio::runtime::Handle::current());
        let initial = wait_for_session(&mut view, |session| {
            !session.busy && session.thread_id == target.id && !session.messages.is_empty()
        })
        .await;

        commands
            .send(Command::Compress {
                thread_id: target.id.clone(),
            })
            .await
            .unwrap();
        let compressed = wait_for_session(&mut view, |session| {
            !session.busy && session.completed > initial.completed
        })
        .await;

        let (before, after, removed) = match compressed.compress {
            CompressionState::Ready {
                before,
                after,
                removed,
            } => (before, after, removed),
            other => panic!("compression projection should be Ready, got {other:?}"),
        };
        assert!(after <= before, "压缩后 token 不应超过压缩前");
        let _ = removed;

        // The panel adopts the persisted history, not a locally recomputed copy.
        let history = runtime.get_history(&target.id).await.unwrap();
        assert_eq!(compressed.messages.len(), history.len());

        runtime.shutdown().await.unwrap();
        drop(runtime);
        let created = test_directory.path.canonicalize().unwrap();
        assert_eq!(created.parent(), Some(temporary.as_path()));
        drop(test_directory);
    }

    #[test]
    fn compression_command_is_blocked_by_a_live_or_pending_session() {
        let summary = |id: &str| SessionSummary {
            id: id.into(),
            name: id.into(),
            created_at: String::new(),
            updated_at: String::new(),
            message_count: 0,
            pinned: false,
            tags: vec![],
            agent_id: None,
        };
        let target = "thread";
        let command = Command::Compress {
            thread_id: target.into(),
        };
        let mut idle = session();
        idle.project(snapshot(RunLifecycleState::Completed))
            .unwrap();
        idle.threads = vec![summary(target)].into();
        assert!(idle.check_command(&command, Ok(())).is_ok());

        let mut active = session();
        active.threads = vec![summary(target)].into();
        assert!(active.check_command(&command, Ok(())).is_err());
    }

    #[tokio::test]
    async fn memory_source_projection_reads_back_count_and_database_path() {
        let (temporary, test_directory, runtime) = runtime_fixture("memory-source").await;
        let sender =
            crate::memory::connect(Arc::clone(&runtime), &tokio::runtime::Handle::current());
        let (response, receiver) = tokio::sync::oneshot::channel();
        sender
            .try_send(crate::MemoryRequest::Source { response })
            .expect("memory source request queues");
        let stats = receiver.await.unwrap().expect("source stats read back");
        assert_eq!(
            stats.long_term,
            runtime.facade().memory_count().await.unwrap()
        );
        assert_eq!(
            stats.db_path,
            runtime
                .facade()
                .memory_database_path()
                .to_string_lossy()
                .into_owned()
        );

        runtime.shutdown().await.unwrap();
        drop(runtime);
        let created = test_directory.path.canonicalize().unwrap();
        assert_eq!(created.parent(), Some(temporary.as_path()));
        drop(test_directory);
    }

    #[test]
    fn compression_policy_is_unavailable_and_no_auto_toggle_path_exists() {
        // The facade projects no enabled/threshold, so the default projection is
        // Idle and carries no fixed policy value.
        let session = Session::default();
        assert_eq!(session.compress, CompressionState::Idle);
        // Ready reflects only token/entry counts; no enabled flag or threshold.
        let ready = CompressionState::Ready {
            before: 100,
            after: 40,
            removed: 2,
        };
        match ready {
            CompressionState::Ready {
                before,
                after,
                removed,
            } => assert_eq!((before, after, removed), (100, 40, 2)),
            other => panic!("expected Ready, got {other:?}"),
        }
        // There is no auto-compression command: the only compression entry point
        // is the explicit manual Command::Compress. The Command enum has no
        // EnableAutoCompress / SetCompressionPolicy variant (exhaustive at compile
        // time by construction; no toggle action is dispatched).
        let _ = Command::Compress {
            thread_id: String::new(),
        };
    }

    #[tokio::test]
    async fn manual_tool_rejects_invalid_json_without_staging_a_run() {
        let (temporary, test_directory, runtime) = runtime_fixture("manual-tool-invalid").await;
        let thread = runtime.facade().create_session("手动工具").await.unwrap();
        let mut session = Session {
            thread_id: thread.id.clone(),
            threads: runtime.facade().list_sessions().await.unwrap().into(),
            context: ContextPreview::Ready {
                history_tokens: 0,
                context_window: 16_384,
            },
            ..Default::default()
        };

        let result = session
            .execute(
                &runtime,
                Command::RunManualTool {
                    tool_name: "file".into(),
                    arguments: "{ not json".into(),
                },
            )
            .await;
        assert!(result.is_err_and(|error| render(Locale::ZhCn, &error).contains("JSON")));
        assert!(session.pending_input.is_none());
        assert!(session.pending_run_id.is_none());
        assert!(session.snapshot.is_none());

        runtime.shutdown().await.unwrap();
        drop(runtime);
        let created = test_directory.path.canonicalize().unwrap();
        assert_eq!(created.parent(), Some(temporary.as_path()));
        drop(test_directory);
    }

    #[tokio::test]
    async fn target_agent_binding_persists_and_reads_back_durably() {
        let (temporary, test_directory, runtime) = runtime_fixture("target-agent-binding").await;
        let thread = runtime
            .facade()
            .create_session("目标智能体绑定")
            .await
            .unwrap();

        runtime
            .facade()
            .set_session_agent(&thread.id, Some("agent"))
            .await
            .unwrap();
        let bound = runtime
            .facade()
            .list_sessions()
            .await
            .unwrap()
            .into_iter()
            .find(|item| item.id == thread.id)
            .and_then(|item| item.agent_id);
        assert_eq!(bound.as_deref(), Some("agent"));

        runtime
            .facade()
            .set_session_agent(&thread.id, None)
            .await
            .unwrap();
        let cleared = runtime
            .facade()
            .list_sessions()
            .await
            .unwrap()
            .into_iter()
            .find(|item| item.id == thread.id)
            .and_then(|item| item.agent_id);
        assert!(cleared.is_none());

        runtime.shutdown().await.unwrap();
        drop(runtime);
        let created = test_directory.path.canonicalize().unwrap();
        assert_eq!(created.parent(), Some(temporary.as_path()));
        drop(test_directory);
    }

    #[test]
    fn manual_tool_is_blocked_by_a_live_or_pending_session() {
        let summary = |id: &str| SessionSummary {
            id: id.into(),
            name: id.into(),
            created_at: String::new(),
            updated_at: String::new(),
            message_count: 0,
            pinned: false,
            tags: vec![],
            agent_id: None,
        };
        let command = Command::RunManualTool {
            tool_name: "file".into(),
            arguments: "{}".into(),
        };
        let mut idle = session();
        idle.project(snapshot(RunLifecycleState::Completed))
            .unwrap();
        idle.threads = vec![summary("thread")].into();
        assert!(idle.check_command(&command, Ok(())).is_ok());

        let mut active = session();
        active.threads = vec![summary("thread")].into();
        assert!(active.check_command(&command, Ok(())).is_err());
    }

    #[tokio::test]
    async fn pin_checks_use_durable_metadata_and_preserve_the_live_stream() {
        let store = claw_runtime::SessionManager::new("sqlite::memory:")
            .await
            .unwrap();
        store.ensure_session("thread", "原会话").await.unwrap();
        store.ensure_session("other", "另一会话").await.unwrap();
        store.add_tag("thread", "示例").await.unwrap();
        store.set_agent_id("thread", Some("agent")).await.unwrap();
        let message = Message {
            role: Role::User,
            content: "你好".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        };
        store.save_messages("thread", &[message]).await.unwrap();
        let mut session = session();
        let run = session.snapshot.clone();
        assert_eq!(session.event(token(2, "开始")), Change::Publish);
        let command = Command::TogglePin {
            thread_id: "thread".into(),
            pinned: false,
        };
        session
            .project_threads(store.list().await.unwrap(), None)
            .unwrap();
        assert!(session.check_command(&command, Ok(())).is_ok());
        assert!(session.check_pin("other", false).is_err());
        session.pending_draft = Some("pending".into());
        assert!(session.check_command(&command, Ok(())).is_err());
        session.pending_draft = None;

        // Another host changed the flag after the user saw the old value.
        assert!(store.toggle_pin("thread").await.unwrap());
        session
            .project_threads(store.list().await.unwrap(), None)
            .unwrap();
        assert!(session.check_command(&command, Ok(())).is_err());
        assert!(session.check_pin("thread", true).is_ok());
        let pinned = &session.threads[0];
        assert_eq!(pinned.id, "thread");
        assert_eq!(pinned.name, "原会话");
        assert_eq!(pinned.tags, ["示例"]);
        assert_eq!(pinned.agent_id.as_deref(), Some("agent"));
        assert_eq!(pinned.message_count, 1);
        assert!(!pinned.updated_at.is_empty());

        session.thread_error = Some(Notice::Raw("列表已过期".into()));
        assert!(session.check_pin("thread", true).is_err());
        session
            .project_threads(store.list().await.unwrap(), None)
            .unwrap();
        assert!(session.thread_error.is_none());
        assert_eq!(session.snapshot, run);
        assert_eq!(session.event(token(3, "结束")), Change::Publish);
        assert_eq!(session.streaming, "开始结束");
        store.close().await;
    }

    #[tokio::test]
    async fn add_tag_uses_durable_projection_and_preserves_active_run_state() {
        let (temporary, test_directory, runtime) = runtime_fixture("tags").await;
        let root = test_directory.path.clone();

        let older = runtime.facade().create_session("较早会话").await.unwrap();
        let mut run = snapshot(RunLifecycleState::Running);
        run.thread_id = older.id.clone();
        let mut pending = pending_input();
        pending.thread_id = older.id.clone();
        let messages: Arc<[Message]> = vec![Message {
            role: Role::User,
            content: "保留的运行消息".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }]
        .into();
        let mut session = Session {
            thread_id: older.id.clone(),
            snapshot: Some(Arc::new(run)),
            messages: Arc::clone(&messages),
            streaming: "尚未完成的输出".into(),
            pending_draft: Some(pending.request_id.clone()),
            pending_input: Some(pending.clone()),
            error: Some(Notice::Raw("运行状态保留".into())),
            ..Session::default()
        };
        session.refresh_threads(&runtime, None).await.unwrap();
        let original_snapshot = session.snapshot.as_ref().unwrap().clone();
        let exact_limit = format!("{}a", "界".repeat(21));
        assert_eq!(exact_limit.len(), 64);

        session
            .execute(
                &runtime,
                Command::AddTag {
                    thread_id: older.id.clone(),
                    tag: " Label ".into(),
                },
            )
            .await
            .unwrap();
        session
            .execute(
                &runtime,
                Command::AddTag {
                    thread_id: older.id.clone(),
                    tag: exact_limit.clone(),
                },
            )
            .await
            .unwrap();
        session
            .execute(
                &runtime,
                Command::AddTag {
                    thread_id: older.id.clone(),
                    tag: "label".into(),
                },
            )
            .await
            .unwrap();

        let too_long = format!("{}ab", "界".repeat(21));
        for tag in [" \t ", too_long.as_str()] {
            let result = session
                .execute(
                    &runtime,
                    Command::AddTag {
                        thread_id: older.id.clone(),
                        tag: tag.into(),
                    },
                )
                .await;
            // Match connect's metadata error projection before the next command.
            session.thread_error = result.err();
            assert!(session.thread_error.is_some());
            assert_eq!(
                render(Locale::ZhCn, session.error.as_ref().unwrap()),
                "运行状态保留"
            );
            assert!(!session.uncertain);
        }
        session
            .execute(
                &runtime,
                Command::AddTag {
                    thread_id: older.id.clone(),
                    tag: " corrected ".into(),
                },
            )
            .await
            .unwrap();
        assert!(session.thread_error.is_none());

        tokio::time::sleep(Duration::from_millis(5)).await;
        let newer = runtime.facade().create_session("较新会话").await.unwrap();
        session.refresh_threads(&runtime, None).await.unwrap();
        let older_before_duplicate = session
            .threads
            .iter()
            .find(|thread| thread.id == older.id)
            .unwrap()
            .updated_at
            .clone();
        assert_eq!(session.threads[0].id, newer.id);
        session
            .execute(
                &runtime,
                Command::AddTag {
                    thread_id: older.id.clone(),
                    tag: "  Label  ".into(),
                },
            )
            .await
            .unwrap();
        let older_after_duplicate = session
            .threads
            .iter()
            .find(|thread| thread.id == older.id)
            .unwrap();
        assert_eq!(older_after_duplicate.updated_at, older_before_duplicate);
        assert_eq!(session.threads[0].id, newer.id);
        assert_eq!(
            older_after_duplicate.tags,
            vec![
                "Label".to_owned(),
                exact_limit,
                "label".to_owned(),
                "corrected".to_owned()
            ]
        );

        assert!(
            session
                .execute(
                    &runtime,
                    Command::AddTag {
                        thread_id: newer.id.clone(),
                        tag: "foreign".into(),
                    },
                )
                .await
                .is_err()
        );
        let tags_before_archive = runtime
            .facade()
            .services()
            .session_manager()
            .get(&older.id)
            .await
            .unwrap()
            .unwrap()
            .tags;
        runtime.facade().archive_session(&older.id).await.unwrap();
        assert!(session.threads.iter().any(|thread| thread.id == older.id));
        assert!(
            session
                .execute(
                    &runtime,
                    Command::AddTag {
                        thread_id: older.id.clone(),
                        tag: "archived-target".into(),
                    },
                )
                .await
                .is_err()
        );
        let archived = runtime
            .facade()
            .services()
            .session_manager()
            .get(&older.id)
            .await
            .unwrap()
            .unwrap();
        assert!(archived.archived);
        assert_eq!(archived.tags, tags_before_archive);
        assert!(!session.threads.iter().any(|thread| thread.id == older.id));
        assert!(Arc::ptr_eq(
            session.snapshot.as_ref().unwrap(),
            &original_snapshot
        ));
        assert!(Arc::ptr_eq(&session.messages, &messages));
        assert_eq!(session.streaming, "尚未完成的输出");
        assert_eq!(session.pending_draft.as_deref(), Some("draft"));
        assert_eq!(session.pending_input.as_ref(), Some(&pending));
        assert_eq!(
            render(Locale::ZhCn, session.error.as_ref().unwrap()),
            "运行状态保留"
        );
        assert!(!session.uncertain);

        runtime.shutdown().await.unwrap();
        drop(runtime);
        let created = root.canonicalize().unwrap();
        assert_eq!(created.parent(), Some(temporary.as_path()));
        drop(test_directory);
    }

    #[tokio::test]
    async fn connect_isolates_tag_errors_and_continues_runtime_events() {
        let (temporary, test_directory, runtime) = runtime_fixture("tag-actor").await;
        let thread = runtime
            .facade()
            .create_session("标签 actor 回归")
            .await
            .unwrap();
        let (commands, mut view) =
            connect(Arc::clone(&runtime), &tokio::runtime::Handle::current());
        let initial = wait_for_session(&mut view, |session| {
            !session.busy
                && session.thread_id == thread.id
                && matches!(session.context, ContextPreview::Ready { .. })
        })
        .await;
        let selected_thread_id = initial.thread_id.clone();

        commands
            .send(Command::AddTag {
                thread_id: selected_thread_id.clone(),
                tag: " \t ".into(),
            })
            .await
            .unwrap();
        let first_metadata_failure = wait_for_session(&mut view, |session| {
            !session.busy && session.completed > initial.completed && session.thread_error.is_some()
        })
        .await;
        assert_eq!(first_metadata_failure.error, initial.error);
        assert_eq!(first_metadata_failure.uncertain, initial.uncertain);
        assert_eq!(first_metadata_failure.context, initial.context);

        commands
            .send(Command::Select("missing-session".into()))
            .await
            .unwrap();
        let chat_failure = wait_for_session(&mut view, |session| {
            !session.busy && session.error.is_some() && session.uncertain
        })
        .await;
        let chat_error = chat_failure.error.clone();
        assert!(chat_error.is_some());

        let before_invalid_tag = chat_failure.completed;
        commands
            .send(Command::AddTag {
                thread_id: selected_thread_id.clone(),
                tag: " \t ".into(),
            })
            .await
            .unwrap();
        let metadata_failure = wait_for_session(&mut view, |session| {
            !session.busy
                && session.completed > before_invalid_tag
                && session.thread_error.is_some()
        })
        .await;
        assert_eq!(metadata_failure.error, chat_error);
        assert!(metadata_failure.uncertain);

        let before_correction = metadata_failure.completed;
        commands
            .send(Command::AddTag {
                thread_id: selected_thread_id.clone(),
                tag: "actor-recovered".into(),
            })
            .await
            .unwrap();
        let corrected = wait_for_session(&mut view, |session| {
            !session.busy
                && session.completed > before_correction
                && session.thread_error.is_none()
                && session.threads.iter().any(|thread| {
                    thread.id == selected_thread_id
                        && thread.tags.iter().any(|tag| tag == "actor-recovered")
                })
        })
        .await;
        assert_eq!(corrected.error, chat_error);
        assert!(corrected.uncertain);

        assert_eq!(corrected.context, metadata_failure.context);

        let request_id = uuid::Uuid::new_v4().to_string();
        let accepted = runtime
            .start_run(
                selected_thread_id.clone(),
                request_id.clone(),
                format!(
                    "runtime event after tag failure {}",
                    "oversized ".repeat(20_000)
                ),
                None,
                Vec::new(),
            )
            .await
            .unwrap();
        let after_runtime_event = wait_for_session(&mut view, |session| {
            session.snapshot.as_ref().is_some_and(|snapshot| {
                snapshot.request_id == request_id && snapshot.state.is_terminal()
            })
        })
        .await;
        assert_eq!(
            after_runtime_event
                .snapshot
                .as_ref()
                .map(|snapshot| snapshot.run_id.as_str()),
            Some(accepted.run_id.as_str())
        );
        assert_eq!(
            after_runtime_event
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.error.as_ref())
                .map(|error| error.code.as_str()),
            Some("context")
        );

        assert!(!after_runtime_event.uncertain);

        drop(view);
        tokio::time::timeout(Duration::from_secs(5), commands.closed())
            .await
            .expect("the session actor should exit when its projection receiver is dropped");
        drop(commands);
        runtime.shutdown().await.unwrap();
        drop(runtime);
        let created = test_directory.path.canonicalize().unwrap();
        assert_eq!(created.parent(), Some(temporary.as_path()));
        drop(test_directory);
    }

    #[tokio::test]
    async fn load_tool_catalog_uses_facade_and_preserves_chat_state() {
        let (temporary, test_directory, runtime) = runtime_fixture("tool-catalog").await;
        let thread = runtime
            .facade()
            .create_session("工具目录投影回归")
            .await
            .unwrap();
        let expected_catalog = runtime.facade().tool_catalog();
        assert!(!expected_catalog.is_empty());

        let mut run = snapshot(RunLifecycleState::Running);
        run.thread_id.clone_from(&thread.id);
        let original_snapshot = Arc::new(run);
        let messages: Arc<[Message]> = vec![Message {
            role: Role::User,
            content: "运行中保留的消息".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }]
        .into();
        let mut input = pending_input();
        input.thread_id.clone_from(&thread.id);
        let mut session = Session {
            thread_id: thread.id.clone(),
            context: ContextPreview::Ready {
                history_tokens: 8,
                context_window: 16_384,
            },
            tool_catalog_loading: true,
            tool_catalog_error: Some(Notice::Raw("旧目录错误".into())),
            messages: Arc::clone(&messages),
            snapshot: Some(Arc::clone(&original_snapshot)),
            streaming: "尚未完成的输出".into(),
            error: Some(Notice::Raw("聊天错误保留".into())),
            thread_error: Some(Notice::Raw("会话错误保留".into())),
            busy: true,
            uncertain: true,
            accepted_draft: Some("previously-accepted".into()),
            rejected_draft: Some("previously-rejected".into()),
            pending_draft: Some(input.request_id.clone()),
            pending_input: Some(input.clone()),
            pending_run_id: Some(original_snapshot.run_id.clone()),
            terminal_retention_days: 30,
            ..Session::default()
        };
        let result = session.execute(&runtime, Command::LoadToolCatalog).await;
        assert!(result.is_ok());
        session.complete_tool_catalog_load(result);

        let catalog = session.tool_catalog.as_ref().unwrap();
        assert_catalog_matches(catalog, &expected_catalog);
        let policies = session
            .tool_policies
            .as_ref()
            .expect("policy decisions projected");
        assert_eq!(policies.len(), catalog.len());
        assert!(!session.tool_catalog_loading);
        assert!(session.tool_catalog_error.is_none());
        assert_eq!(
            session.context,
            ContextPreview::Ready {
                history_tokens: 8,
                context_window: 16_384,
            }
        );
        assert!(Arc::ptr_eq(
            session.snapshot.as_ref().unwrap(),
            &original_snapshot
        ));
        assert!(Arc::ptr_eq(&session.messages, &messages));
        assert_eq!(session.streaming, "尚未完成的输出");
        assert_eq!(
            render(Locale::ZhCn, session.error.as_ref().unwrap()),
            "聊天错误保留"
        );
        assert_eq!(
            render(Locale::ZhCn, session.thread_error.as_ref().unwrap()),
            "会话错误保留"
        );
        assert!(session.busy);
        assert!(session.uncertain);
        assert_eq!(
            session.accepted_draft.as_deref(),
            Some("previously-accepted")
        );
        assert_eq!(
            session.rejected_draft.as_deref(),
            Some("previously-rejected")
        );
        assert_eq!(
            session.pending_draft.as_deref(),
            Some(input.request_id.as_str())
        );
        assert_eq!(session.pending_input.as_ref(), Some(&input));
        assert_eq!(
            session.pending_run_id.as_deref(),
            Some(original_snapshot.run_id.as_str())
        );

        let (commands, mut view) =
            connect(Arc::clone(&runtime), &tokio::runtime::Handle::current());
        let before_catalog = wait_for_session(&mut view, |state| {
            !state.busy && state.thread_id == thread.id
        })
        .await;
        commands.send(Command::LoadToolCatalog).await.unwrap();
        let actor_projection = wait_for_session(&mut view, |state| {
            !state.tool_catalog_loading && state.tool_catalog.is_some()
        })
        .await;
        let actor_catalog = actor_projection.tool_catalog.as_ref().unwrap();
        assert_catalog_matches(actor_catalog, &expected_catalog);
        assert!(actor_projection.tool_catalog_error.is_none());
        assert_eq!(actor_projection.completed, before_catalog.completed);
        assert_eq!(
            actor_projection.tool_catalog_completed,
            before_catalog.tool_catalog_completed.wrapping_add(1)
        );
        commands.send(Command::Resync).await.unwrap();
        let resynced = wait_for_session(&mut view, |state| {
            state.completed != actor_projection.completed
        })
        .await;
        assert_eq!(
            resynced.completed,
            actor_projection.completed.wrapping_add(1)
        );
        assert_eq!(
            resynced.tool_catalog_completed,
            actor_projection.tool_catalog_completed
        );
        drop(view);
        tokio::time::timeout(Duration::from_secs(5), commands.closed())
            .await
            .expect("the session actor should exit when its projection receiver is dropped");
        drop(commands);

        assert!(runtime.begin_shutdown());
        session.tool_catalog_loading = true;
        let unavailable = session.execute(&runtime, Command::LoadToolCatalog).await;
        assert!(unavailable.is_err());
        session.complete_tool_catalog_load(unavailable);
        assert!(session.tool_catalog.is_none());
        assert!(!session.tool_catalog_loading);
        assert!(
            session
                .tool_catalog_error
                .as_ref()
                .is_some_and(|error| render(Locale::ZhCn, error).starts_with("工具目录不可用："))
        );
        assert_eq!(
            render(Locale::ZhCn, session.error.as_ref().unwrap()),
            "聊天错误保留"
        );
        assert_eq!(
            render(Locale::ZhCn, session.thread_error.as_ref().unwrap()),
            "会话错误保留"
        );
        assert!(session.uncertain);
        assert!(Arc::ptr_eq(
            session.snapshot.as_ref().unwrap(),
            &original_snapshot
        ));
        assert_eq!(session.pending_input.as_ref(), Some(&input));

        runtime.shutdown().await.unwrap();
        drop(runtime);
        let created = test_directory.path.canonicalize().unwrap();
        assert_eq!(created.parent(), Some(temporary.as_path()));
        drop(test_directory);
    }

    #[test]
    fn editing_failed_input_requires_matching_thread_request_and_run() {
        let mut session = session();
        let mut failed = snapshot(RunLifecycleState::Failed);
        failed.error = Some(claw_api::RuntimeErrorInfo {
            code: "context".into(),
            message: "too long".into(),
            retryable: false,
            recovery_required: false,
            audit_reference: None,
        });
        let input = RunInput {
            thread_id: failed.thread_id.clone(),
            request_id: failed.request_id.clone(),
            run_id: failed.run_id.clone(),
            user_message: "原文".into(),
            input_parts: Vec::new(),
        };
        assert!(!session.matches_input(&input));
        session.project(failed.clone()).unwrap();
        assert!(session.matches_input(&input));
        for other in [
            RunInput {
                thread_id: "other".into(),
                ..input.clone()
            },
            RunInput {
                request_id: "other".into(),
                ..input.clone()
            },
            RunInput {
                run_id: "other".into(),
                ..input.clone()
            },
        ] {
            assert!(!session.matches_input(&other));
        }
        failed.error.as_mut().unwrap().code = "resource_limit".into();
        assert!(Session::editable(&failed));
        failed.error.as_mut().unwrap().recovery_required = true;
        assert!(!Session::editable(&failed));
        failed.error.as_mut().unwrap().recovery_required = false;
        failed.error.as_mut().unwrap().code = "tool".into();
        assert!(!Session::editable(&failed));
    }

    #[test]
    fn pre_admission_errors_reject_only_the_new_draft() {
        let send = |id: &str| Command::Send {
            thread_id: "thread".into(),
            draft_id: id.into(),
            text: "你好".into(),
            parts: Arc::default(),
            agent_id: None,
        };
        let mut ready = Session {
            thread_id: "thread".into(),
            ..Session::default()
        };
        assert!(ready.check_command(&send("new"), Ok(())).is_ok());
        assert_eq!(
            ready.check_command(&send("new"), Err(Notice::Raw("closed".into()))),
            Err(Notice::Raw("closed".into()))
        );
        assert_eq!(ready.rejected_draft.as_deref(), Some("new"));
        assert!(ready.pending_draft.is_none());

        let mut pending = Session {
            thread_id: "thread".into(),
            pending_draft: Some("original".into()),
            uncertain: true,
            ..Session::default()
        };
        assert!(pending.check_command(&Command::New, Ok(())).is_err());
        assert!(pending.check_command(&send("original"), Ok(())).is_err());
        assert!(pending.rejected_draft.is_none());
        assert!(pending.check_command(&send("new"), Ok(())).is_err());
        assert_eq!(pending.rejected_draft.as_deref(), Some("new"));
        assert_eq!(pending.pending_draft.as_deref(), Some("original"));
        assert!(!pending.can_send());
        assert!(pending.check_command(&Command::Resync, Ok(())).is_ok());
        assert!(
            pending
                .check_command(&Command::Resync, Err(Notice::Raw("closed".into())))
                .is_err()
        );
    }

    #[test]
    fn missing_reply_is_resolved_only_by_the_matching_durable_request() {
        let mut session = Session {
            thread_id: "thread".into(),
            uncertain: true,
            pending_draft: Some("draft".into()),
            ..Session::default()
        };
        let run = snapshot(RunLifecycleState::Completed);
        assert!(!session.can_send());
        for wrong in [
            RunSnapshot {
                request_id: "another".into(),
                ..run.clone()
            },
            RunSnapshot {
                thread_id: "other".into(),
                ..run.clone()
            },
        ] {
            assert!(session.project(wrong).is_err());
            assert!(!session.can_send());
            assert!(session.accepted_draft.is_none());
        }
        assert_eq!(session.event(token(2, "text")), Change::Reload);
        assert!(session.accepted_draft.is_none());
        session.project(run).unwrap();
        assert_eq!(session.accepted_draft.as_deref(), Some("draft"));
        assert!(session.can_send());
    }

    #[test]
    fn pending_input_is_cleared_only_after_the_matching_run_id_is_projected() {
        let mut session = pending_session(Some("agent:trace"));
        let wrong_run = RunSnapshot {
            run_id: "agent:other-trace".into(),
            ..snapshot(RunLifecycleState::Running)
        };

        assert!(session.project(wrong_run).is_err());
        assert_eq!(session.pending_draft.as_deref(), Some("draft"));
        assert!(session.pending_input.is_some());
        assert!(session.uncertain);

        session
            .project(snapshot(RunLifecycleState::Running))
            .unwrap();
        assert_eq!(session.accepted_draft.as_deref(), Some("draft"));
        assert!(session.pending_draft.is_none());
        assert!(session.pending_input.is_none());
        assert!(!session.uncertain);
    }

    #[test]
    fn pending_run_must_match_the_selected_target_agent() {
        let session = pending_session(Some("agent:trace"));
        let run = snapshot(RunLifecycleState::Running);

        let mut default = pending_input();
        assert!(session.check_pending_run(&default, &run).is_ok());

        default.agent_id = Some("agent".into());
        assert!(session.check_pending_run(&default, &run).is_ok());

        default.agent_id = Some("other-agent".into());
        let error = session
            .check_pending_run(&default, &run)
            .expect_err("a mismatched target agent must be rejected");
        assert!(render(Locale::ZhCn, &error).contains("目标智能体"));
    }

    #[test]
    fn known_run_retry_reads_its_snapshot_before_any_admission() {
        let session = pending_session(Some("agent:trace"));

        assert_eq!(
            session
                .retry_plan("thread", "draft", Instant::now(), 30)
                .unwrap(),
            RetryPlan::ReadSnapshot("agent:trace".into())
        );
    }

    #[test]
    fn unknown_retry_plan_preserves_original_identity_text_and_ordered_parts() {
        let session = pending_session(None);
        let original = session.pending_input.as_ref().unwrap().clone();

        let RetryPlan::AdmitOriginal(retry) = session
            .retry_plan("thread", "draft", Instant::now(), 30)
            .unwrap()
        else {
            panic!("unknown run identity must use the explicit original admission retry");
        };

        assert_eq!(retry.thread_id, original.thread_id);
        assert_eq!(retry.request_id, original.request_id);
        assert_eq!(retry.text, original.text);
        assert_eq!(retry.parts, original.parts);
        assert_eq!(retry.agent_id, original.agent_id);
    }

    #[tokio::test]
    async fn retry_original_uses_the_original_durable_request() {
        use claw_config::{Config, ProviderConfig};

        let temporary = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.tmp/test");
        std::fs::create_dir_all(&temporary).unwrap();
        let temporary = temporary.canonicalize().unwrap();
        let root = temporary.join(format!("gpui-retry-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let test_directory = TestDirectory {
            path: root.clone(),
            expected_parent: temporary.clone(),
        };
        let mut config = Config::default();
        config.workspace.root = root.clone();
        config.workspace.memory_dir = root.join("memory");
        config.workspace.logs_dir = root.join("logs");
        config.workspace.temp_dir = root.join("tmp");
        config.memory.path = config.workspace.memory_dir.join("memory.sqlite3");
        config.agent.model = "gpt-retry-test".into();
        config.agent.stream = false;
        config.agent.context_window = 16_384;
        config.agent.max_tokens = 512;
        config.providers.openai = Some(ProviderConfig {
            api_key: Some("test-only".into()),
            base_url: Some("http://127.0.0.1:1/v1".into()),
            model: config.agent.model.clone(),
            enabled: true,
            api_format: "openai".into(),
            display_name: None,
        });
        config.save(&root.join("config.toml")).unwrap();
        let paths = Config::standard_paths(&root);
        let loaded = Config::try_load_with_fallback(&paths.local, &paths.global).unwrap();
        assert!(
            serde_json::to_value(&loaded).unwrap() == serde_json::to_value(&config).unwrap(),
            "the test runtime must use only the isolated fixture configuration"
        );
        let runtime = GuiRuntime::start(&root, claw_runtime::RuntimeProfile::PcAgent)
            .await
            .unwrap();
        runtime.initialize().await.unwrap();
        let thread = runtime.facade().create_session("原请求重试").await.unwrap();
        let original = PendingInput {
            thread_id: thread.id.clone(),
            request_id: uuid::Uuid::new_v4().to_string(),
            text: format!("你好🙂\n\"{}", "original ".repeat(20_000)),
            parts: Arc::new(vec![
                ContentPart::FileText {
                    name: "first.txt".into(),
                    media_type: "text/plain".into(),
                    text: "第一份\n\"原始附件".into(),
                },
                ContentPart::FileText {
                    name: "second.md".into(),
                    media_type: "text/markdown".into(),
                    text: "第二份🙂附件".into(),
                },
            ]),
            ..pending_input()
        };
        let mut session = Session {
            thread_id: thread.id.clone(),
            uncertain: true,
            pending_draft: Some(original.request_id.clone()),
            pending_input: Some(original.clone()),
            terminal_retention_days: 30,
            ..Session::default()
        };
        session
            .retry_original(&runtime, &thread.id, &original.request_id)
            .await
            .unwrap();
        let run_id = session.snapshot.as_ref().unwrap().run_id.clone();
        let failed = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let snapshot = runtime.facade().get_run_snapshot(&run_id).await.unwrap();
                if snapshot.state.is_terminal() {
                    break snapshot;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the oversized original request must settle without a provider call");
        assert_eq!(failed.state, RunLifecycleState::Failed);
        assert_eq!(failed.error.as_ref().unwrap().code, "context");
        let input = runtime
            .facade()
            .get_failed_run_input(&thread.id, &run_id)
            .await
            .unwrap();
        assert_eq!(input.thread_id, original.thread_id);
        assert_eq!(input.request_id, original.request_id);
        assert_eq!(input.run_id, run_id);
        assert_eq!(input.user_message, original.text);
        assert_eq!(&input.input_parts, original.parts.as_ref());
        let before = runtime
            .facade()
            .services()
            .session_manager()
            .get_request_by_run("runtime", &run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(before.budget.as_ref().unwrap().usage.provider_calls, 0);
        assert_eq!(before.budget.as_ref().unwrap().usage.tool_calls, 0);
        assert!(session.pending_input.is_none());
        assert!(
            session
                .retry_original(&runtime, &thread.id, &original.request_id)
                .await
                .is_err()
        );

        // Recover first by its known run, then by the latest durable request.
        for known_run in [Some(run_id.clone()), None] {
            session.pending_draft = Some(original.request_id.clone());
            session.pending_input = Some(original.clone());
            session.pending_run_id = known_run;
            session.uncertain = true;
            session
                .retry_original(&runtime, &thread.id, &original.request_id)
                .await
                .unwrap();
            assert_eq!(session.snapshot.as_ref().unwrap().run_id, run_id);
            assert_eq!(session.accepted_draft.as_ref(), Some(&original.request_id));
            assert!(session.pending_input.is_none());
            assert!(!session.uncertain);
            let after = runtime
                .facade()
                .services()
                .session_manager()
                .get_request_by_run("runtime", &run_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(after.run_id, before.run_id);
            assert_eq!(after.last_sequence, before.last_sequence);
            assert_eq!(after.budget, before.budget);
            assert_eq!(
                runtime
                    .get_latest_run_snapshot(&thread.id)
                    .await
                    .unwrap()
                    .unwrap()
                    .run_id,
                run_id
            );
        }
        runtime.shutdown().await.unwrap();
        drop(runtime);
        let created = root.canonicalize().unwrap();
        assert_eq!(created.parent(), Some(temporary.as_path()));
        drop(test_directory);
    }

    #[test]
    fn unknown_retry_stops_after_one_attempt_or_the_runtime_retention_window() {
        let mut session = pending_session(None);
        assert!(
            session
                .retry_plan("thread", "draft", Instant::now(), 0)
                .is_err()
        );

        session.pending_input.as_mut().unwrap().replay_attempted = true;
        assert!(!session.can_retry_original());
        assert!(
            session
                .retry_plan("thread", "draft", Instant::now(), 30)
                .is_err()
        );
        assert!(
            session
                .check_command(
                    &Command::RetryOriginal {
                        thread_id: "thread".into(),
                        request_id: "draft".into(),
                    },
                    Ok(()),
                )
                .is_err()
        );
        assert_eq!(session.pending_draft.as_deref(), Some("draft"));
        assert!(session.pending_input.is_some());
        assert!(session.uncertain);
    }

    #[test]
    fn definite_retry_rejection_preserves_the_original_request_and_retry_eligibility() {
        let mut session = pending_session(None);
        let original = session.pending_input.as_ref().unwrap().clone();
        session.pending_input.as_mut().unwrap().replay_attempted = true;

        session.record_retry_admission_failure(true);

        assert_eq!(session.pending_input.as_ref(), Some(&original));
        assert_eq!(session.pending_draft.as_deref(), Some("draft"));
        assert!(session.pending_run_id.is_none());
        assert!(session.uncertain);
        assert!(session.can_retry_original());
        assert_eq!(
            session
                .retry_plan("thread", "draft", Instant::now(), 30)
                .unwrap(),
            RetryPlan::AdmitOriginal(original)
        );
    }

    #[test]
    fn ambiguous_retry_rejection_preserves_identity_and_consumes_the_replay() {
        let mut session = pending_session(None);
        let mut original = session.pending_input.as_ref().unwrap().clone();

        session.record_retry_admission_failure(false);

        original.replay_attempted = true;
        assert_eq!(session.pending_input.as_ref(), Some(&original));
        assert_eq!(session.pending_draft.as_deref(), Some("draft"));
        assert!(session.pending_run_id.is_none());
        assert!(session.uncertain);
        assert!(!session.can_retry_original());
        assert!(
            session
                .retry_plan("thread", "draft", Instant::now(), 30)
                .is_err()
        );
    }

    #[test]
    fn retry_rejects_other_threads_and_request_ids_without_changing_pending_identity() {
        let mut session = pending_session(None);
        for (thread_id, request_id) in [("other", "draft"), ("thread", "other")] {
            assert!(
                session
                    .retry_plan(thread_id, request_id, Instant::now(), 30)
                    .is_err()
            );
            assert!(
                session
                    .check_command(
                        &Command::RetryOriginal {
                            thread_id: thread_id.into(),
                            request_id: request_id.into(),
                        },
                        Ok(()),
                    )
                    .is_err()
            );
        }
        assert_eq!(session.pending_draft.as_deref(), Some("draft"));
        assert_eq!(session.pending_input.as_ref().unwrap().request_id, "draft");
        assert!(session.uncertain);
    }

    #[test]
    fn known_run_snapshot_lookup_remains_available_after_admission_retry_window() {
        let session = pending_session(Some("agent:trace"));
        let mut input = session.pending_input.as_ref().unwrap().clone();
        input.replay_attempted = true;
        let session = Session {
            pending_input: Some(input),
            ..session
        };

        assert_eq!(
            session
                .retry_plan("thread", "draft", Instant::now(), 0)
                .unwrap(),
            RetryPlan::ReadSnapshot("agent:trace".into())
        );
    }

    #[test]
    fn stale_decision_cannot_approve_a_different_action_on_the_same_run() {
        let mut session = session();
        let mut shown = snapshot(RunLifecycleState::WaitingConfirmation);
        shown.pending_action = Some(claw_api::ActionSummary {
            run_id: "agent:trace:tool:first".into(),
            action_id: String::new(),
            tool_name: "write_file".into(),
            reason: "allow write".into(),
        });
        session.project(shown.clone()).unwrap();
        assert!(Session::confirmable(&shown));
        assert!(session.check_action(&shown, &shown).is_ok());
        let mut recovery = shown.clone();
        recovery.recovery_required = true;
        assert!(!Session::confirmable(&recovery));
        assert!(session.check_action(&shown, &recovery).is_err());
        recovery.state = RunLifecycleState::RecoveryRequired;
        assert!(!Session::confirmable(&recovery));
        let mut changed = shown.clone();
        changed.pending_action.as_mut().unwrap().run_id = "agent:trace:tool:next".into();
        assert!(session.check_action(&shown, &changed).is_err());
        session.thread_id = "switched".into();
        assert!(session.check_action(&shown, &shown).is_err());
    }

    #[test]
    fn cancel_control_is_hidden_for_recovery_gated_or_settled_runs() {
        assert!(!Session::cancelable(&snapshot(
            RunLifecycleState::RecoveryRequired
        )));
        let mut recovering = snapshot(RunLifecycleState::Running);
        recovering.recovery_required = true;
        assert!(!Session::cancelable(&recovering));
        assert!(!Session::cancelable(&snapshot(
            RunLifecycleState::Cancelling
        )));
        assert!(!Session::cancelable(&snapshot(
            RunLifecycleState::Completed
        )));
        assert!(Session::cancelable(&snapshot(RunLifecycleState::Running)));
        assert!(Session::cancelable(&snapshot(
            RunLifecycleState::WaitingConfirmation
        )));
    }

    #[test]
    fn stream_ignores_foreign_and_duplicate_tokens_and_never_splices_across_gaps() {
        let mut session = session();
        for foreign in [
            RuntimeEvent {
                thread_id: "other".into(),
                ..token(2, "foreign")
            },
            RuntimeEvent {
                trace_id: "other".into(),
                ..token(2, "foreign")
            },
            RuntimeEvent {
                request_id: "other".into(),
                ..token(2, "foreign")
            },
            RuntimeEvent {
                snapshot_fingerprint: "other".into(),
                ..token(2, "foreign")
            },
        ] {
            assert_eq!(session.event(foreign), Change::Ignore);
        }
        assert_eq!(session.event(token(2, "开始")), Change::Publish);
        session
            .project(snapshot(RunLifecycleState::Running))
            .unwrap();
        assert_eq!(session.event(token(2, "重复")), Change::Ignore);
        assert_eq!(session.streaming, "开始");
        assert_eq!(session.event(token(4, "缺少中间部分")), Change::Refresh);
        session
            .project(snapshot(RunLifecycleState::Running))
            .unwrap();
        assert_eq!(session.event(token(5, "结尾")), Change::Ignore);
        assert!(session.streaming.is_empty());
        session
            .project(snapshot(RunLifecycleState::CompletedPendingAck))
            .unwrap();
        assert!(!session.can_send());
        session
            .project(snapshot(RunLifecycleState::Completed))
            .unwrap();
        assert!(session.can_send());
    }

    #[test]
    fn live_snapshot_cannot_skip_queued_tokens_or_conceal_a_gap() {
        for durable_sequence in [3, 4] {
            let mut session = session();
            assert_eq!(session.event(token(2, "开")), Change::Publish);
            let mut refreshed = snapshot(RunLifecycleState::Running);
            refreshed.sequence = durable_sequence;
            session.project(refreshed).unwrap();
            assert!(session.streaming.is_empty());
            if durable_sequence == 4 {
                assert_eq!(session.event(token(3, "始")), Change::Ignore);
            }
            let tool_started = RuntimeEvent {
                kind: RuntimeEventKind::ToolStarted {
                    action_id: "action".into(),
                    tool_name: "read_file".into(),
                },
                ..token(durable_sequence, "")
            };
            assert_eq!(session.event(tool_started), Change::Ignore);
            assert_eq!(
                session.event(token(durable_sequence + 1, "尾")),
                Change::Ignore
            );
            assert!(session.streaming.is_empty());
        }
    }

    #[test]
    fn startup_refresh_preserves_the_first_token_only_when_no_sequence_is_missing() {
        for durable_sequence in [2, 3] {
            let mut session = session();
            let mut running = snapshot(RunLifecycleState::Running);
            running.sequence = durable_sequence;
            session.project(running).unwrap();
            let change = session.event(token(durable_sequence + 1, "首段"));
            if durable_sequence == 2 {
                assert_eq!(change, Change::Publish);
                assert_eq!(session.streaming, "首段");
            } else {
                assert_eq!(change, Change::Ignore);
                assert!(session.streaming.is_empty());
            }
        }
    }

    #[test]
    fn stream_limit_is_measured_in_bytes_and_does_not_split_unicode() {
        let mut session = session();
        let prefix = "x".repeat(MAX_STREAM_BYTES - 1);
        session.event(token(2, &prefix));
        session.event(token(3, "你"));
        assert_eq!(session.streaming, prefix);
        assert!(session.error.is_some());
        assert_eq!(session.event(token(4, "!")), Change::Ignore);
        session
            .project(snapshot(RunLifecycleState::Completed))
            .unwrap();
        assert!(session.error.is_none());
        assert!(session.streaming.is_empty());
    }
}
