//! Native runtime settings: configuration readback, model discovery, and model
//! changes through the governance chain, backed by the shared facade.

use super::i18n::{Locale, Notice, render, translate, translate_args};
use super::theme::{Icon, TARGET, Theme, ThemePreference, icon_button};
use super::*;
use claw_api::{
    EccCycleProjection, EccReviewDecision, EccReviewStatus, GovernanceDecision, GovernanceDomain,
    GovernanceProposal, GovernanceStatus, ProviderCapabilities,
};
use claw_config::{AgentConfigPatch, ConfigPatch, GuiConfig, GuiConfigPatch};
use gpui::{Div, FocusHandle, FontWeight, KeyDownEvent, ScrollHandle, Stateful, transparent_black};

const REQUESTER: &str = "gpui-settings";
const REVIEWER: &str = "gpui-operator";
const MODEL_TARGET: &str = "config.agent.model";
const MAX_MODEL_BYTES: usize = 256;

pub(super) enum SettingsAction {
    Reload,
    ToggleStream {
        enabled: bool,
    },
    Propose {
        model: String,
    },
    Review {
        proposal_id: String,
        decision: GovernanceDecision,
    },
    Apply {
        proposal_id: String,
        model: String,
    },
    SetLocale {
        locale: Locale,
    },
    SetTheme {
        theme: String,
    },
    SetShowTimestamps {
        enabled: bool,
    },
    SetCompactMode {
        enabled: bool,
    },
    /// Record the human review decision for one reviewable ECC cycle. The
    /// backend limits this to review status and audit data; it never activates
    /// prompts, providers, tools, policy, or code.
    ReviewEcc {
        cycle_id: String,
        decision: EccReviewDecision,
    },
}

pub(super) struct SettingsSnapshot {
    pub(super) provider: String,
    pub(super) model: String,
    pub(super) generation: u64,
    pub(super) fingerprint: String,
    pub(super) available: bool,
    pub(super) capabilities: ProviderCapabilities,
    pub(super) streaming: bool,
    /// Whether the bound Agent exposes any visible tool to the provider.
    /// `Some(true)`: tool-bearing turns use the durable non-streaming path;
    /// `Some(false)`: plain-text turns are eligible for native streaming;
    /// `None`: the facade could not resolve the tool catalog (must not present
    /// streaming as active).
    pub(super) has_visible_tools: Option<bool>,
    pub(super) models: Result<Vec<String>, String>,
    pub(super) proposals: Result<Vec<GovernanceProposal>, String>,
    /// Appearance and workspace projection read back from the durable config.
    /// The native GPUI surface currently consumes this read-only; layout
    /// overrides remain a tracked remainder and are not duplicated here.
    pub(super) theme: String,
    pub(super) font_size: u16,
    pub(super) sidebar_width: u16,
    pub(super) show_timestamps: bool,
    pub(super) compact_mode: bool,
    pub(super) workspace_root: String,
    pub(super) managed_roots: Vec<String>,
    /// Durable UI locale projected from `config.gui.locale`. Unknown values
    /// fall back to English; this surface never keeps a second locale copy.
    pub(super) locale: Locale,
    /// ECC cycle metadata projection. Human review (approve/reject) routes
    /// through the facade review chain; operator adjudication stays unavailable
    /// because the projection does not persist the observed action identity.
    /// This surface never activates prompts, providers, tools, policy, or code.
    pub(super) cycles: Result<Vec<EccCycleProjection>, String>,
}

pub(super) struct SettingsResponse {
    pub(super) snapshot: Result<SettingsSnapshot, Notice>,
    pub(super) notice: Option<Notice>,
    pub(super) error: Option<Notice>,
}

pub(super) struct SettingsRequest {
    pub(super) action: SettingsAction,
    pub(super) response: tokio::sync::oneshot::Sender<SettingsResponse>,
}

pub(super) fn connect(
    runtime: Arc<GuiRuntime>,
    handle: &tokio::runtime::Handle,
) -> mpsc::Sender<SettingsRequest> {
    let (sender, mut receiver) = mpsc::channel::<SettingsRequest>(1);
    handle.spawn(async move {
        while let Some(request) = receiver.recv().await {
            let response = execute(&runtime, request.action).await;
            let _ = request.response.send(response);
        }
    });
    sender
}

pub(super) async fn execute(runtime: &GuiRuntime, action: SettingsAction) -> SettingsResponse {
    if let Err(error) = runtime.ensure_open() {
        return SettingsResponse {
            snapshot: Err(Notice::Raw(error)),
            notice: None,
            error: None,
        };
    }
    let mut notice = None;
    let mut error = None;
    match action {
        SettingsAction::Reload => {}
        SettingsAction::ToggleStream { enabled } => {
            match runtime.facade().update_config(stream_patch(enabled)).await {
                Ok(result) => match confirm_stream(runtime, &result, enabled) {
                    Ok(()) => {
                        notice = Some(Notice::key(if enabled {
                            "settings.streamOnNotice"
                        } else {
                            "settings.streamOffNotice"
                        }));
                    }
                    Err(message) => error = Some(message),
                },
                Err(failure) => {
                    error = Some(Notice::key_args(
                        "settings.saveFailed",
                        vec![("error", failure.to_string())],
                    ))
                }
            }
        }
        SettingsAction::Propose { model } => match validated_model(&model) {
            Ok(candidate) => {
                if runtime.facade().current_model() == candidate {
                    error = Some(Notice::key("settings.alreadyCurrent"));
                } else {
                    match runtime
                        .facade()
                        .propose_model_change(candidate.to_owned(), REQUESTER)
                        .await
                    {
                        Ok(proposal) => {
                            notice = Some(Notice::key_args(
                                "settings.proposedNotice",
                                vec![("id", proposal.proposal_id)],
                            ));
                        }
                        Err(failure) => {
                            error = Some(Notice::key_args(
                                "settings.proposeFailed",
                                vec![("error", failure.to_string())],
                            ))
                        }
                    }
                }
            }
            Err(message) => error = Some(message),
        },
        SettingsAction::Review {
            proposal_id,
            decision,
        } => {
            match runtime
                .facade()
                .review_governance_change(&proposal_id, decision, REVIEWER)
                .await
            {
                Ok(proposal) => {
                    notice = Some(Notice::key_args(
                        match decision {
                            GovernanceDecision::Approve => "settings.approvedNotice",
                            GovernanceDecision::Reject => "settings.rejectedNotice",
                        },
                        vec![("id", proposal.proposal_id)],
                    ));
                }
                Err(failure) => {
                    error = Some(Notice::key_args(
                        "settings.decisionFailed",
                        vec![("error", failure.to_string())],
                    ))
                }
            }
        }
        SettingsAction::Apply { proposal_id, model } => {
            match apply_model(runtime, &proposal_id, &model).await {
                Ok(candidate) => {
                    notice = Some(Notice::key_args(
                        "settings.appliedNotice",
                        vec![("model", candidate)],
                    ));
                }
                Err(message) => error = Some(message),
            }
        }
        SettingsAction::SetLocale { locale } => match set_locale(runtime, locale).await {
            Ok(()) => notice = Some(Notice::key("settings.locale")),
            Err(message) => error = Some(message),
        },
        SettingsAction::SetTheme { theme } => match set_theme(runtime, theme).await {
            Ok(()) => notice = Some(Notice::key("settings.themeApplied")),
            Err(message) => error = Some(message),
        },
        SettingsAction::SetShowTimestamps { enabled } => {
            match set_show_timestamps(runtime, enabled).await {
                Ok(()) => notice = Some(Notice::key("settings.timestampsApplied")),
                Err(message) => error = Some(message),
            }
        }
        SettingsAction::SetCompactMode { enabled } => {
            match set_compact_mode(runtime, enabled).await {
                Ok(()) => notice = Some(Notice::key("settings.compactApplied")),
                Err(message) => error = Some(message),
            }
        }
        SettingsAction::ReviewEcc { cycle_id, decision } => {
            let facade = runtime.facade();
            match facade.review_ecc_cycle(&cycle_id, decision).await {
                Ok(cycle) => {
                    // Reconcile the review receipt against the durable read-back
                    // before reporting success; a mismatched cycle leaves no stale
                    // projection in the panel.
                    let confirmed = facade
                        .list_ecc_cycles()
                        .await
                        .map(|cycles| {
                            cycles.iter().any(|stored| {
                                stored.cycle_id == cycle_id
                                    && stored.review_status == cycle.review_status
                            })
                        })
                        .unwrap_or(false);
                    if confirmed {
                        notice = Some(Notice::key_args(
                            match decision {
                                EccReviewDecision::Approve => "settings.eccApprovedNotice",
                                EccReviewDecision::Reject => "settings.eccRejectedNotice",
                            },
                            vec![("id", cycle_id)],
                        ));
                    } else {
                        error = Some(Notice::key("settings.eccReviewMismatch"));
                    }
                }
                Err(failure) => {
                    error = Some(Notice::key_args(
                        "settings.eccReviewFailed",
                        vec![("error", failure.to_string())],
                    ));
                }
            }
        }
    }
    let snapshot = read_snapshot(runtime).await;
    SettingsResponse {
        snapshot,
        notice,
        error,
    }
}

fn validated_model(value: &str) -> Result<&str, Notice> {
    let candidate = value.trim();
    if candidate.is_empty()
        || candidate.len() > MAX_MODEL_BYTES
        || candidate.chars().any(char::is_control)
    {
        Err(Notice::key("settings.modelNameInvalid"))
    } else {
        Ok(candidate)
    }
}

fn stream_patch(enabled: bool) -> ConfigPatch {
    ConfigPatch {
        agent: Some(AgentConfigPatch {
            stream: Some(enabled),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn confirm_stream(
    runtime: &GuiRuntime,
    result: &claw_api::ConfigUpdateResult,
    enabled: bool,
) -> Result<(), Notice> {
    let snapshot = runtime.facade().current_snapshot();
    if result.changed_fields != ["agent.stream"]
        || !result.active_for_new_requests
        || result.restart_required
    {
        return Err(Notice::key("settings.receiptMismatch"));
    }
    if result.fingerprint != snapshot.fingerprint || result.generation != snapshot.generation {
        return Err(Notice::key("settings.readbackMismatch"));
    }
    if snapshot.config.agent.stream != enabled {
        return Err(Notice::key("settings.streamReadbackMismatch"));
    }
    Ok(())
}

fn locale_patch(locale: Locale) -> ConfigPatch {
    ConfigPatch {
        gui: Some(GuiConfigPatch {
            font_size: None,
            sidebar_width: None,
            locale: Some(locale.code().to_owned()),
            theme: None,
            show_timestamps: None,
            compact_mode: None,
        }),
        ..Default::default()
    }
}

async fn set_locale(runtime: &GuiRuntime, locale: Locale) -> Result<(), Notice> {
    let facade = runtime.facade();
    let result = facade
        .update_config(locale_patch(locale))
        .await
        .map_err(|failure| {
            Notice::key_args(
                "settings.localeSaveFailed",
                vec![("error", failure.to_string())],
            )
        })?;
    confirm_locale(runtime, &result, locale)
}

fn confirm_locale(
    runtime: &GuiRuntime,
    result: &claw_api::ConfigUpdateResult,
    locale: Locale,
) -> Result<(), Notice> {
    let snapshot = runtime.facade().current_snapshot();
    if result.changed_fields != ["gui.locale"]
        || !result.active_for_new_requests
        || result.restart_required
    {
        return Err(Notice::key("settings.receiptMismatch"));
    }
    if result.fingerprint != snapshot.fingerprint || result.generation != snapshot.generation {
        return Err(Notice::key("settings.readbackMismatch"));
    }
    if snapshot.config.gui.locale != locale.code() {
        return Err(Notice::key("settings.localeReadbackMismatch"));
    }
    Ok(())
}

fn confirm_gui(
    runtime: &GuiRuntime,
    result: &claw_api::ConfigUpdateResult,
    path: &str,
    matches: &dyn Fn(&GuiConfig) -> bool,
) -> Result<(), Notice> {
    let snapshot = runtime.facade().current_snapshot();
    if result.changed_fields != [path] || !result.active_for_new_requests || result.restart_required
    {
        return Err(Notice::key("settings.receiptMismatch"));
    }
    if result.fingerprint != snapshot.fingerprint || result.generation != snapshot.generation {
        return Err(Notice::key("settings.readbackMismatch"));
    }
    if !matches(&snapshot.config.gui) {
        return Err(Notice::key("settings.guiReadbackMismatch"));
    }
    Ok(())
}

fn gui_patch(
    theme: Option<String>,
    show_timestamps: Option<bool>,
    compact_mode: Option<bool>,
) -> ConfigPatch {
    ConfigPatch {
        gui: Some(GuiConfigPatch {
            font_size: None,
            sidebar_width: None,
            locale: None,
            theme,
            show_timestamps,
            compact_mode,
        }),
        ..Default::default()
    }
}

async fn set_theme(runtime: &GuiRuntime, theme: String) -> Result<(), Notice> {
    let facade = runtime.facade();
    let result = facade
        .update_config(gui_patch(Some(theme.clone()), None, None))
        .await
        .map_err(|failure| {
            Notice::key_args("settings.saveFailed", vec![("error", failure.to_string())])
        })?;
    confirm_gui(runtime, &result, "gui.theme", &|gui| gui.theme == theme)
}

async fn set_show_timestamps(runtime: &GuiRuntime, enabled: bool) -> Result<(), Notice> {
    let facade = runtime.facade();
    let result = facade
        .update_config(gui_patch(None, Some(enabled), None))
        .await
        .map_err(|failure| {
            Notice::key_args("settings.saveFailed", vec![("error", failure.to_string())])
        })?;
    confirm_gui(runtime, &result, "gui.show_timestamps", &|gui| {
        gui.show_timestamps == enabled
    })
}

async fn set_compact_mode(runtime: &GuiRuntime, enabled: bool) -> Result<(), Notice> {
    let facade = runtime.facade();
    let result = facade
        .update_config(gui_patch(None, None, Some(enabled)))
        .await
        .map_err(|failure| {
            Notice::key_args("settings.saveFailed", vec![("error", failure.to_string())])
        })?;
    confirm_gui(runtime, &result, "gui.compact_mode", &|gui| {
        gui.compact_mode == enabled
    })
}

async fn apply_model(
    runtime: &GuiRuntime,
    proposal_id: &str,
    model: &str,
) -> Result<String, Notice> {
    let candidate = validated_model(model)?;
    let facade = runtime.facade();
    let application = facade
        .apply_approved_model_change(proposal_id, candidate.to_owned())
        .await;
    // A failed or lost reply can still follow activation, so verify the durable
    // receipt against the snapshot the runtime actually serves before reporting.
    let snapshot = facade.current_snapshot();
    let proposals = facade
        .list_governance_proposals()
        .await
        .map_err(|failure| {
            Notice::key_args(
                "settings.proposalsLoadFailed",
                vec![("error", failure.to_string())],
            )
        })?;
    let confirmed = application.as_ref().is_ok_and(|result| {
        proposals.iter().any(|proposal| {
            proposal.proposal_id == proposal_id
                && proposal.domain == GovernanceDomain::Model
                && proposal.target == MODEL_TARGET
                && proposal.status == GovernanceStatus::Applied
                && proposal.after_fingerprint == snapshot.fingerprint
                && snapshot.config.agent.model == candidate
                && proposal.after_fingerprint == result.fingerprint
                && snapshot.generation == result.generation
        })
    });
    if let Err(failure) = application {
        return Err(Notice::key_args(
            "settings.applyFailed",
            vec![("error", failure.to_string())],
        ));
    }
    if !confirmed {
        return Err(Notice::key("settings.applyReceiptMismatch"));
    }
    Ok(candidate.to_owned())
}

async fn read_snapshot(runtime: &GuiRuntime) -> Result<SettingsSnapshot, Notice> {
    let facade = runtime.facade();
    let before = facade.current_snapshot();
    let provider = facade.current_provider_name();
    let available = facade.provider_available().await;
    let capabilities = facade.current_provider_capabilities();
    let after = facade.current_snapshot();
    if before.generation != after.generation || before.fingerprint != after.fingerprint {
        return Err(Notice::key("settings.snapshotChanged"));
    }
    let has_visible_tools = bound_agent_visible_tools(facade).await;
    Ok(SettingsSnapshot {
        provider,
        model: before.config.agent.model.clone(),
        generation: before.generation,
        fingerprint: before.fingerprint.clone(),
        available,
        capabilities,
        streaming: before.config.agent.stream,
        has_visible_tools,
        models: facade
            .available_models()
            .await
            .map_err(|failure| failure.to_string()),
        proposals: facade
            .list_governance_proposals()
            .await
            .map_err(|failure| failure.to_string()),
        theme: before.config.gui.theme.clone(),
        font_size: before.config.gui.font_size,
        sidebar_width: before.config.gui.sidebar_width,
        show_timestamps: before.config.gui.show_timestamps,
        compact_mode: before.config.gui.compact_mode,
        workspace_root: before.config.workspace.root.display().to_string(),
        managed_roots: before
            .config
            .workspace
            .managed_roots
            .iter()
            .map(|root| root.display().to_string())
            .collect(),
        locale: Locale::from_config(&before.config.gui.locale),
        cycles: facade
            .list_ecc_cycles()
            .await
            .map_err(|failure| failure.to_string()),
    })
}

/// Resolve the bound Agent's provider-visible tool catalog through the
/// profile/lease-scoped facade method. Mirrors the runtime decision: a
/// tool-bearing turn always follows the durable non-streaming checkpoint path;
/// native streaming is only eligible for plain-text turns. `None` means the
/// facade could not resolve the catalog, so the surface must not imply an
/// active stream.
async fn bound_agent_visible_tools(facade: &claw_runtime::RuntimeFacade) -> Option<bool> {
    let agent_id = facade
        .list_sessions()
        .await
        .ok()
        .and_then(|threads| threads.into_iter().find_map(|thread| thread.agent_id))
        .unwrap_or_else(|| "default-agent".to_string());
    facade
        .tool_catalog_for_agent(&agent_id)
        .await
        .map(|catalog| !catalog.is_empty())
        .ok()
}

/// The streaming preference toggle is only actionable when the bound Agent is
/// confirmed plain-text eligible (`Some(false)`). Tool-bearing Agents and an
/// unresolved catalog present read-only, with an explanatory note.
fn streaming_toggle_disabled(has_visible_tools: Option<bool>) -> bool {
    !matches!(has_visible_tools, Some(false))
}

fn pending_model_proposals(proposals: &[GovernanceProposal]) -> Vec<&GovernanceProposal> {
    proposals
        .iter()
        .filter(|proposal| {
            proposal.domain == GovernanceDomain::Model
                && proposal.target == MODEL_TARGET
                && matches!(
                    proposal.status,
                    GovernanceStatus::Proposed
                        | GovernanceStatus::Approved
                        | GovernanceStatus::Applied
                )
        })
        .collect()
}

fn status_label(locale: Locale, status: GovernanceStatus) -> &'static str {
    match status {
        GovernanceStatus::Proposed => translate(locale, "settings.statusProposed"),
        GovernanceStatus::Approved => translate(locale, "settings.statusApproved"),
        GovernanceStatus::Rejected => translate(locale, "settings.statusRejected"),
        GovernanceStatus::Applied => translate(locale, "settings.statusApplied"),
        GovernanceStatus::Stale => translate(locale, "settings.statusStale"),
    }
}

fn short_fingerprint(fingerprint: &str) -> String {
    let mut short: String = fingerprint.chars().take(18).collect();
    if fingerprint.chars().count() > 18 {
        short.push('…');
    }
    short
}

fn short_identifier(identifier: &str) -> String {
    identifier
        .strip_prefix("gov:")
        .unwrap_or(identifier)
        .chars()
        .take(8)
        .collect()
}

fn capability_limits(capabilities: &ProviderCapabilities, locale: Locale) -> String {
    let mut limits = Vec::new();
    if !capabilities.tools {
        limits.push(translate(locale, "settings.capTool"));
    }
    if !capabilities.streaming_tool_calls {
        limits.push(translate(locale, "settings.capStreamingTool"));
    }
    if !capabilities.model_discovery {
        limits.push(translate(locale, "settings.capDiscovery"));
    }
    if !capabilities.structured_output {
        limits.push(translate(locale, "settings.capStructured"));
    }
    if !capabilities.multimodal_input {
        limits.push(translate(locale, "settings.capMultimodal"));
    }
    if limits.is_empty() {
        translate(locale, "settings.capNone").into()
    } else {
        limits.join("、")
    }
}

pub(super) enum SettingsState {
    Loading,
    Ready(Box<SettingsSnapshot>),
    Unavailable(Notice),
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum SettingsConfirm {
    Approve(String),
    Reject(String),
    Apply { proposal_id: String, model: String },
    ApproveEcc(String),
    RejectEcc(String),
}

#[derive(Clone, PartialEq, Eq)]
enum SettingsButtonAction {
    Refresh,
    ToggleStream(bool),
    PickModel(String),
    Propose,
    Approve(String),
    Reject(String),
    Apply(String),
    SetLocale(Locale),
    SetTheme(String),
    SetShowTimestamps(bool),
    SetCompactMode(bool),
    CancelConfirm,
    ApproveEcc(String),
    RejectEcc(String),
}

#[derive(Clone, Copy)]
enum SettingsButtonStyle {
    Primary,
    Danger,
    Plain,
}

pub(super) struct SettingsPanel {
    pub(super) input: Entity<Composer>,
    scroll: ScrollHandle,
    previous_focus: Option<FocusHandle>,
    state: SettingsState,
    confirm: Option<SettingsConfirm>,
    busy: bool,
    notice: Option<Notice>,
    error: Option<Notice>,
    input_revision: u64,
    /// Last durable locale read back from the facade projection; defaults to
    /// English until the first snapshot arrives.
    locale: Locale,
}

impl NativeChat {
    pub(super) fn settings_button(&self, theme: Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        icon_button(
            "runtime-settings",
            translate(self.locale, "settings.title"),
            Icon::Tune,
            theme,
        )
        .track_focus(&self.settings_button_focus)
        .aria_expanded(self.settings.is_some())
        .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx)))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            if super::view::is_activation_key(event) {
                this.open_settings(window, cx);
                cx.stop_propagation();
            }
        }))
    }

    pub(super) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let composing = self.composer.read(cx).composing()
            || self
                .search
                .as_ref()
                .is_some_and(|search| search.input.read(cx).composing())
            || self
                .tag_editor
                .as_ref()
                .is_some_and(|(_, input)| input.read(cx).composing())
            || self
                .memory_search
                .as_ref()
                .is_some_and(|browser| browser.input.read(cx).composing())
            || self
                .agents
                .as_ref()
                .is_some_and(|panel| panel.input.read(cx).composing());
        if composing {
            self.restore_focus(window, cx);
            return;
        }
        if self.settings.is_some() {
            self.restore_focus(window, cx);
            return;
        }
        let previous_focus = if self.show_tool_catalog
            || self.search.is_some()
            || self.tag_editor.is_some()
            || self.memory_search.is_some()
            || self.diagnostics.is_some()
            || self.agents.is_some()
        {
            Some(self.settings_button_focus.clone())
        } else {
            window.focused(cx)
        };
        self.search = None;
        self.tag_editor = None;
        self.tag_previous_focus = None;
        self.tag_close_after_success = None;
        self.show_tool_catalog = false;
        self.tool_catalog_returns_to_composer = false;
        self.memory_search = None;
        self.memory_search_generation = self.memory_search_generation.wrapping_add(1);
        self.diagnostics = None;
        self.diagnostics_generation = self.diagnostics_generation.wrapping_add(1);
        self.agents = None;
        self.agents_generation = self.agents_generation.wrapping_add(1);
        self.local_error = None;
        let input = cx.new(Composer::for_model_candidate);
        cx.observe(&input, |this, input, cx| {
            this.settings_input_changed(&input, cx)
        })
        .detach();
        let input_revision = input.read(cx).revision();
        self.settings = Some(SettingsPanel {
            input,
            scroll: ScrollHandle::new(),
            previous_focus,
            state: SettingsState::Loading,
            confirm: None,
            busy: false,
            notice: None,
            error: None,
            input_revision,
            locale: Locale::En,
        });
        self.restore_focus(window, cx);
        self.refresh_settings(cx);
        cx.notify();
    }

    pub(super) fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .settings
            .as_ref()
            .is_some_and(|panel| panel.input.read(cx).composing())
        {
            self.restore_focus(window, cx);
            return;
        }
        self.settings_generation = self.settings_generation.wrapping_add(1);
        let previous = self.settings.take().and_then(|panel| panel.previous_focus);
        let fallback = self.settings_button_focus.clone();
        window.focus(previous.as_ref().unwrap_or(&fallback), cx);
        cx.notify();
    }

    pub(super) fn refresh_settings(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = self.settings.as_ref() else {
            return;
        };
        if panel.busy {
            return;
        }
        self.settings_generation = self.settings_generation.wrapping_add(1);
        if let Some(panel) = self.settings.as_mut() {
            panel.state = SettingsState::Loading;
        }
        self.dispatch_settings(SettingsAction::Reload, cx);
        cx.notify();
    }

    fn settings_input_changed(&mut self, input: &Entity<Composer>, cx: &mut Context<Self>) {
        let revision = input.read(cx).revision();
        let Some(panel) = self.settings.as_mut() else {
            return;
        };
        if panel.input.entity_id() != input.entity_id() || panel.input_revision == revision {
            return;
        }
        panel.input_revision = revision;
        panel.confirm = None;
        panel.notice = None;
        panel.error = None;
        cx.notify();
    }

    fn dispatch_settings(&mut self, action: SettingsAction, cx: &mut Context<Self>) {
        let Some(panel) = self.settings.as_mut() else {
            return;
        };
        if panel.busy {
            return;
        }
        panel.busy = true;
        panel.confirm = None;
        panel.notice = None;
        panel.error = None;
        let generation = self.settings_generation;
        let (response, receiver) = tokio::sync::oneshot::channel();
        let sent = match &self.settings_queries {
            Some(sender) => sender
                .try_send(SettingsRequest { action, response })
                .map_err(|error| match error {
                    mpsc::error::TrySendError::Full(_) => Notice::key("settings.busy"),
                    mpsc::error::TrySendError::Closed(_) => {
                        Notice::key("settings.unavailableState")
                    }
                }),
            None => Err(Notice::key("settings.unavailableState")),
        };
        if let Err(message) = sent {
            if let Some(panel) = self.settings.as_mut() {
                panel.busy = false;
                panel.error = Some(message);
            }
            cx.notify();
            return;
        }
        cx.spawn(async move |this, cx| {
            let response = receiver.await.unwrap_or_else(|_| SettingsResponse {
                snapshot: Err(Notice::key("settings.closed")),
                notice: None,
                error: None,
            });
            let _ = this.update(cx, |view, cx| {
                view.apply_settings_response(generation, response, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn apply_settings_response(
        &mut self,
        generation: u64,
        response: SettingsResponse,
        cx: &mut Context<Self>,
    ) {
        if generation != self.settings_generation {
            return;
        }
        let Some(panel) = self.settings.as_mut() else {
            return;
        };
        panel.busy = false;
        panel.state = match response.snapshot {
            Ok(snapshot) => {
                panel.locale = snapshot.locale;
                self.theme_preference = ThemePreference::from_config(&snapshot.theme);
                SettingsState::Ready(Box::new(snapshot))
            }
            Err(error) => SettingsState::Unavailable(error),
        };
        panel.notice = response.notice;
        panel.error = response.error;
        cx.notify();
    }

    fn arm_settings_confirm(&mut self, confirm: SettingsConfirm, cx: &mut Context<Self>) {
        let Some(panel) = self.settings.as_mut() else {
            return;
        };
        if panel.busy {
            return;
        }
        if panel.confirm.as_ref() == Some(&confirm) {
            self.confirm_settings_action(confirm, cx);
        } else {
            panel.confirm = Some(confirm);
            panel.notice = None;
            panel.error = None;
            cx.notify();
        }
    }

    fn confirm_settings_action(&mut self, confirm: SettingsConfirm, cx: &mut Context<Self>) {
        let action = match confirm {
            SettingsConfirm::Approve(proposal_id) => SettingsAction::Review {
                proposal_id,
                decision: GovernanceDecision::Approve,
            },
            SettingsConfirm::Reject(proposal_id) => SettingsAction::Review {
                proposal_id,
                decision: GovernanceDecision::Reject,
            },
            SettingsConfirm::Apply { proposal_id, model } => {
                SettingsAction::Apply { proposal_id, model }
            }
            SettingsConfirm::ApproveEcc(cycle_id) => SettingsAction::ReviewEcc {
                cycle_id,
                decision: EccReviewDecision::Approve,
            },
            SettingsConfirm::RejectEcc(cycle_id) => SettingsAction::ReviewEcc {
                cycle_id,
                decision: EccReviewDecision::Reject,
            },
        };
        self.dispatch_settings(action, cx);
    }

    fn press_settings_button(
        &mut self,
        action: SettingsButtonAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            SettingsButtonAction::Refresh => self.refresh_settings(cx),
            SettingsButtonAction::ToggleStream(enabled) => {
                self.dispatch_settings(SettingsAction::ToggleStream { enabled }, cx)
            }
            SettingsButtonAction::PickModel(model) => {
                let Some(panel) = self.settings.as_ref() else {
                    return;
                };
                if panel.busy {
                    return;
                }
                panel
                    .input
                    .update(cx, |input, cx| input.set_text(&model, cx));
                let focus = panel.input.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
            }
            SettingsButtonAction::Propose => self.propose_model(window, cx),
            SettingsButtonAction::Approve(proposal_id) => {
                self.arm_settings_confirm(SettingsConfirm::Approve(proposal_id), cx)
            }
            SettingsButtonAction::Reject(proposal_id) => {
                self.arm_settings_confirm(SettingsConfirm::Reject(proposal_id), cx)
            }
            SettingsButtonAction::ApproveEcc(cycle_id) => {
                self.arm_settings_confirm(SettingsConfirm::ApproveEcc(cycle_id), cx)
            }
            SettingsButtonAction::RejectEcc(cycle_id) => {
                self.arm_settings_confirm(SettingsConfirm::RejectEcc(cycle_id), cx)
            }
            SettingsButtonAction::Apply(proposal_id) => {
                let Some(panel) = self.settings.as_ref() else {
                    return;
                };
                let model = panel.input.read(cx).text().trim().to_owned();
                match validated_model(&model) {
                    Ok(candidate) => self.arm_settings_confirm(
                        SettingsConfirm::Apply {
                            proposal_id,
                            model: candidate.to_owned(),
                        },
                        cx,
                    ),
                    Err(message) => {
                        if let Some(panel) = self.settings.as_mut() {
                            panel.error = Some(message);
                            panel.confirm = None;
                        }
                        cx.notify();
                    }
                }
            }
            SettingsButtonAction::CancelConfirm => {
                if let Some(panel) = self.settings.as_mut() {
                    panel.confirm = None;
                    cx.notify();
                }
            }
            SettingsButtonAction::SetLocale(locale) => {
                self.dispatch_settings(SettingsAction::SetLocale { locale }, cx)
            }
            SettingsButtonAction::SetTheme(theme) => {
                self.dispatch_settings(SettingsAction::SetTheme { theme }, cx)
            }
            SettingsButtonAction::SetShowTimestamps(enabled) => {
                self.dispatch_settings(SettingsAction::SetShowTimestamps { enabled }, cx)
            }
            SettingsButtonAction::SetCompactMode(enabled) => {
                self.dispatch_settings(SettingsAction::SetCompactMode { enabled }, cx)
            }
        }
    }

    fn propose_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.settings.as_ref() else {
            return;
        };
        if panel.busy {
            return;
        }
        let input = panel.input.read(cx);
        if input.composing() {
            window.focus(&input.focus_handle(cx), cx);
            return;
        }
        match validated_model(input.text()) {
            Ok(candidate) => {
                let model = candidate.to_owned();
                self.dispatch_settings(SettingsAction::Propose { model }, cx);
            }
            Err(message) => {
                if let Some(panel) = self.settings.as_mut() {
                    panel.error = Some(message);
                    panel.notice = None;
                }
                cx.notify();
            }
        }
    }

    pub(super) fn settings_keys(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.settings.as_ref() else {
            return;
        };
        if event.prefer_character_input {
            return;
        }
        let input = panel.input.read(cx);
        if input.composing() {
            if event.keystroke.key == "enter" && input.focus_handle(cx).is_focused(window) {
                cx.stop_propagation();
            }
            return;
        }
        if event.keystroke.modifiers.number_of_modifiers() != 0 {
            return;
        }
        if event.keystroke.key == "escape" {
            let closes_on_escape = self
                .active_panel_descriptor()
                .map(|descriptor| descriptor.escape_closes)
                .unwrap_or(true);
            if closes_on_escape {
                self.close_settings(window, cx);
            }
            cx.stop_propagation();
        } else if event.keystroke.key == "enter" && input.focus_handle(cx).is_focused(window) {
            self.propose_model(window, cx);
            cx.stop_propagation();
        }
    }

    pub(super) fn settings_panel(
        &self,
        window: &mut Window,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let Some(panel) = &self.settings else {
            return div()
                .id("settings-unavailable")
                .role(UiRole::Status)
                .aria_label(translate(self.locale, "settings.unavailable"))
                .child(translate(self.locale, "settings.unavailable"));
        };
        let short = window.viewport_size().height < px(620.);
        let focused = panel.input.read(cx).focus_handle(cx).is_focused(window);
        let input_text = panel.input.read(cx).text().trim().to_owned();
        let busy = panel.busy;
        let mut body = div()
            .id("settings-body")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap(px(12.))
            .p(px(if short { 10. } else { 16. }))
            .overflow_y_scroll()
            .track_scroll(&panel.scroll)
            .tab_index(0)
            .on_key_down(super::view::scroll_keys(panel.scroll.clone()));
        if let Some(notice) = &panel.notice {
            let notice_text = render(panel.locale, notice);
            body = body.child(
                div()
                    .id("settings-notice")
                    .role(UiRole::Status)
                    .aria_label(notice_text.clone())
                    .min_h(px(38.))
                    .rounded(px(12.))
                    .px_3()
                    .py_2()
                    .bg(rgb(theme.sidebar))
                    .border_1()
                    .border_color(rgb(theme.line))
                    .text_color(rgb(theme.text))
                    .child(notice_text),
            );
        }
        if let Some(error) = &panel.error {
            let error_text = render(panel.locale, error);
            body = body.child(
                div()
                    .id("settings-error")
                    .role(UiRole::Alert)
                    .aria_label(error_text.clone())
                    .min_h(px(38.))
                    .rounded(px(12.))
                    .px_3()
                    .py_2()
                    .bg(rgb(theme.danger))
                    .text_color(rgb(theme.on_danger))
                    .child(error_text),
            );
        }
        match &panel.state {
            SettingsState::Loading => {
                body = body.child(
                    div()
                        .id("settings-loading")
                        .role(UiRole::Status)
                        .aria_label(translate(panel.locale, "settings.loading"))
                        .text_color(rgb(theme.secondary))
                        .child(translate(panel.locale, "settings.loading")),
                );
            }
            SettingsState::Unavailable(error) => {
                body = body.child(
                    card(theme).child(
                        div()
                            .id("settings-unavailable-state")
                            .role(UiRole::Alert)
                            .flex()
                            .flex_col()
                            .items_start()
                            .gap(px(10.))
                            .child(
                                div()
                                    .text_color(rgb(theme.secondary))
                                    .child(render(panel.locale, error)),
                            )
                            .child(action_button(
                                cx,
                                "settings-retry".into(),
                                translate(panel.locale, "settings.retry").into(),
                                SettingsButtonAction::Refresh,
                                SettingsButtonStyle::Plain,
                                false,
                                theme,
                            )),
                    ),
                );
            }
            SettingsState::Ready(snapshot) => {
                let limits = capability_limits(&snapshot.capabilities, snapshot.locale);
                let current = card(theme)
                    .child(card_title(translate(snapshot.locale, "settings.current")))
                    .child(info_row(
                        translate(snapshot.locale, "settings.provider"),
                        snapshot.provider.clone(),
                        theme,
                    ))
                    .child(info_row(
                        translate(snapshot.locale, "settings.model"),
                        snapshot.model.clone(),
                        theme,
                    ))
                    .child(info_row(
                        translate(snapshot.locale, "settings.snapshot"),
                        translate_args(
                            snapshot.locale,
                            "settings.generationValue",
                            &[
                                ("generation", snapshot.generation.to_string()),
                                ("fp", short_fingerprint(&snapshot.fingerprint)),
                            ],
                        ),
                        theme,
                    ))
                    .child(info_row(
                        translate(snapshot.locale, "settings.providerAvailable"),
                        if snapshot.available {
                            translate(snapshot.locale, "settings.available")
                        } else {
                            translate(snapshot.locale, "settings.unavailableShort")
                        }
                        .into(),
                        theme,
                    ))
                    .child(info_row(
                        translate(snapshot.locale, "settings.capabilities"),
                        limits,
                        theme,
                    ))
                    .child(info_row(
                        translate(snapshot.locale, "settings.streaming"),
                        if snapshot.streaming {
                            translate(snapshot.locale, "settings.streamOn")
                        } else {
                            translate(snapshot.locale, "settings.streamOff")
                        }
                        .into(),
                        theme,
                    ))
                    .child({
                        let stream_disabled = streaming_toggle_disabled(snapshot.has_visible_tools);
                        let stream_note = match snapshot.has_visible_tools {
                            Some(true) => translate(snapshot.locale, "settings.streamToolsBound"),
                            Some(false) => translate(snapshot.locale, "settings.afterNewRequests"),
                            None => translate(snapshot.locale, "settings.streamEligibilityUnknown"),
                        };
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .child(action_button(
                                cx,
                                "settings-stream-toggle".into(),
                                if snapshot.streaming {
                                    translate(snapshot.locale, "settings.streamOffBtn")
                                } else {
                                    translate(snapshot.locale, "settings.streamOnBtn")
                                }
                                .into(),
                                SettingsButtonAction::ToggleStream(!snapshot.streaming),
                                SettingsButtonStyle::Plain,
                                busy || stream_disabled,
                                theme,
                            ))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(rgb(theme.secondary))
                                    .child(stream_note),
                            )
                    });
                body = body.child(current);

                let mut models_card =
                    card(theme).child(card_title(translate(snapshot.locale, "settings.models")));
                match &snapshot.models {
                    Err(error) => {
                        models_card = models_card.child(
                            div()
                                .text_size(px(13.))
                                .text_color(rgb(theme.secondary))
                                .child(translate_args(
                                    snapshot.locale,
                                    "settings.modelsUnavailable",
                                    &[("error", error.to_string())],
                                )),
                        );
                    }
                    Ok(models) if models.is_empty() => {
                        models_card = models_card.child(
                            div()
                                .text_size(px(13.))
                                .text_color(rgb(theme.secondary))
                                .child(translate(snapshot.locale, "settings.modelsEmpty")),
                        );
                    }
                    Ok(models) => {
                        let mut choices = div().flex().flex_wrap().gap(px(8.));
                        for (index, model) in models.iter().enumerate() {
                            let current = model == &snapshot.model;
                            let label: SharedString = if current {
                                format!(
                                    "{model}{}",
                                    translate(snapshot.locale, "settings.currentSuffix")
                                )
                                .into()
                            } else {
                                model.clone().into()
                            };
                            let style = if model == &input_text {
                                SettingsButtonStyle::Primary
                            } else {
                                SettingsButtonStyle::Plain
                            };
                            choices = choices.child(action_button(
                                cx,
                                format!("settings-model-{index}"),
                                label,
                                SettingsButtonAction::PickModel(model.clone()),
                                style,
                                busy,
                                theme,
                            ));
                        }
                        models_card = models_card.child(choices);
                    }
                }
                body = body.child(models_card);

                let mut appearance = card(theme).child(card_title(translate(
                    snapshot.locale,
                    "settings.appearance",
                )));
                for descriptor in
                    settings_schema::fields_in_section(settings_schema::FieldSection::Appearance)
                {
                    appearance = appearance
                        .child(self.descriptor_row(cx, descriptor, snapshot, busy, theme));
                }
                for descriptor in
                    settings_schema::fields_in_section(settings_schema::FieldSection::Workspace)
                {
                    appearance = appearance
                        .child(self.descriptor_row(cx, descriptor, snapshot, busy, theme));
                }
                let appearance = appearance.child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(18.))
                        .text_color(rgb(theme.secondary))
                        .child(translate(snapshot.locale, "settings.treeNote")),
                );
                body = body.child(appearance);

                let input_row = div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .rounded(px(14.))
                    .border_2()
                    .border_color(rgb(if focused { theme.accent } else { theme.line }))
                    .bg(rgb(theme.surface))
                    .child(div().pl_3().child(Icon::Model.draw(18., theme.secondary)))
                    .child(panel.input.clone())
                    .child(action_button(
                        cx,
                        "settings-propose".into(),
                        translate(snapshot.locale, "settings.proposeBtn").into(),
                        SettingsButtonAction::Propose,
                        SettingsButtonStyle::Primary,
                        busy || input_text.is_empty(),
                        theme,
                    ));
                body = body.child(
                    card(theme)
                        .child(card_title(translate(
                            snapshot.locale,
                            "settings.proposeTitle",
                        )))
                        .child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(18.))
                                .text_color(rgb(theme.secondary))
                                .child(translate(snapshot.locale, "settings.proposeNote")),
                        )
                        .child(input_row),
                );

                let mut proposals_card =
                    card(theme).child(card_title(translate(snapshot.locale, "settings.proposals")));
                match &snapshot.proposals {
                    Err(error) => {
                        proposals_card = proposals_card.child(
                            div()
                                .text_size(px(13.))
                                .text_color(rgb(theme.secondary))
                                .child(translate_args(
                                    snapshot.locale,
                                    "settings.proposalsLoadFailed",
                                    &[("error", error.to_string())],
                                )),
                        );
                    }
                    Ok(proposals) => {
                        let pending = pending_model_proposals(proposals);
                        if pending.is_empty() {
                            proposals_card = proposals_card.child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(rgb(theme.secondary))
                                    .child(translate(snapshot.locale, "settings.proposalsEmpty")),
                            );
                        } else {
                            for proposal in pending {
                                proposals_card = proposals_card.child(proposal_row(
                                    cx,
                                    proposal,
                                    panel.confirm.as_ref(),
                                    &input_text,
                                    busy,
                                    snapshot.locale,
                                    theme,
                                ));
                            }
                        }
                    }
                }
                body = body.child(proposals_card);

                let mut ecc_card =
                    card(theme).child(card_title(translate(snapshot.locale, "settings.ecc")));
                match &snapshot.cycles {
                    Err(error) => {
                        ecc_card = ecc_card.child(
                            div()
                                .text_size(px(13.))
                                .text_color(rgb(theme.secondary))
                                .child(translate_args(
                                    snapshot.locale,
                                    "settings.eccLoadFailed",
                                    &[("error", error.to_string())],
                                )),
                        );
                    }
                    Ok(cycles) => {
                        if cycles.is_empty() {
                            ecc_card = ecc_card.child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(rgb(theme.secondary))
                                    .child(translate(snapshot.locale, "settings.eccEmpty")),
                            );
                        } else {
                            for cycle in cycles {
                                ecc_card = ecc_card.child(ecc_cycle_row(
                                    cx,
                                    cycle,
                                    panel.confirm.as_ref(),
                                    busy,
                                    snapshot.locale,
                                    theme,
                                ));
                            }
                        }
                    }
                }
                body = body.child(ecc_card);
            }
        }
        let refresh = icon_button(
            "refresh-settings",
            translate(self.locale, "settings.refresh"),
            Icon::Sync,
            theme,
        )
        .on_click(cx.listener(|this, _, _, cx| this.refresh_settings(cx)))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
            if super::view::is_activation_key(event) {
                this.refresh_settings(cx);
                cx.stop_propagation();
            }
        }));
        let close = icon_button(
            "close-settings",
            translate(self.locale, "view.backToChat"),
            Icon::Back,
            theme,
        )
        .track_focus(&self.settings_close_focus)
        .on_click(cx.listener(|this, _, window, cx| this.close_settings(window, cx)))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            if super::view::is_activation_key(event) {
                this.close_settings(window, cx);
                cx.stop_propagation();
            }
        }));
        let panel_title_key = self
            .active_panel_descriptor()
            .and_then(|descriptor| descriptor.title_key)
            .unwrap_or("settings.title");
        div()
            .id("settings-panel")
            .aria_label(translate(self.locale, panel_title_key))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .rounded(px(if short { 16. } else { 22. }))
            .border_1()
            .border_color(rgb(theme.line))
            .bg(rgb(theme.surface))
            .capture_key_down(cx.listener(Self::settings_keys))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .px_3()
                    .py_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(translate(panel.locale, panel_title_key)),
                    )
                    .child(refresh)
                    .child(close),
            )
            .child(body)
    }

    /// Render one schema descriptor row for the settings form. Editable
    /// fields mount a patch control; read-only fields render the runtime
    /// projection without a control.
    fn descriptor_row(
        &self,
        cx: &mut Context<NativeChat>,
        descriptor: &settings_schema::FieldDescriptor,
        snapshot: &SettingsSnapshot,
        busy: bool,
        theme: Theme,
    ) -> Div {
        let label = translate(snapshot.locale, descriptor.label_key);
        let lane_label = match descriptor.lane {
            settings_schema::FieldLane::Editable => "settings.laneEdit",
            settings_schema::FieldLane::ReadOnly => "settings.laneReadOnly",
        };
        let restart_label = descriptor
            .restart_required
            .then(|| translate(snapshot.locale, "settings.restartRequired"));
        match descriptor.kind {
            settings_schema::FieldKind::ThemeChoice => {
                let choices = [
                    ("system", "settings.themeSystem"),
                    ("light", "settings.themeLight"),
                    ("dark", "settings.themeDark"),
                ];
                let mut buttons = div().flex().flex_wrap().gap(px(8.));
                for (value, label_key) in choices {
                    let active = snapshot.theme == value;
                    buttons = buttons.child(action_button(
                        cx,
                        format!("settings-theme-{value}"),
                        translate(snapshot.locale, label_key).into(),
                        SettingsButtonAction::SetTheme(value.to_owned()),
                        if active {
                            SettingsButtonStyle::Primary
                        } else {
                            SettingsButtonStyle::Plain
                        },
                        busy,
                        theme,
                    ));
                }
                label_control_row(label, lane_label, restart_label, buttons, theme)
            }
            settings_schema::FieldKind::Bool => {
                let enabled = descriptor.path == "gui.show_timestamps" && snapshot.show_timestamps
                    || descriptor.path == "gui.compact_mode" && snapshot.compact_mode;
                let action = if descriptor.path == "gui.show_timestamps" {
                    SettingsButtonAction::SetShowTimestamps(!enabled)
                } else {
                    SettingsButtonAction::SetCompactMode(!enabled)
                };
                let state_label = if enabled {
                    translate(snapshot.locale, "settings.streamOn")
                } else {
                    translate(snapshot.locale, "settings.streamOff")
                };
                let buttons = div().flex().flex_wrap().gap(px(8.)).child(action_button(
                    cx,
                    format!("settings-bool-{}", descriptor.path),
                    state_label.into(),
                    action,
                    SettingsButtonStyle::Plain,
                    busy,
                    theme,
                ));
                label_control_row(label, lane_label, restart_label, buttons, theme)
            }
            settings_schema::FieldKind::LocaleChoice => {
                locale_row(cx, snapshot.locale, busy, theme)
            }
            settings_schema::FieldKind::Number => {
                let value = if descriptor.path == "gui.font_size" {
                    snapshot.font_size.to_string()
                } else {
                    snapshot.sidebar_width.to_string()
                };
                let text = translate_args(snapshot.locale, "settings.pixels", &[("value", value)]);
                info_row(label, text, theme)
            }
            settings_schema::FieldKind::Text => {
                let value = match descriptor.path {
                    "workspace.root" => snapshot.workspace_root.clone(),
                    _ => {
                        if snapshot.managed_roots.is_empty() {
                            translate(snapshot.locale, "settings.capNone").into()
                        } else {
                            snapshot.managed_roots.join("、")
                        }
                    }
                };
                info_row(label, value, theme)
            }
        }
    }
}

fn card(theme: Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .gap(px(8.))
        .rounded(px(14.))
        .border_1()
        .border_color(rgb(theme.line))
        .bg(rgb(theme.sidebar))
        .p(px(12.))
}

fn card_title(title: &'static str) -> Div {
    div().font_weight(FontWeight::SEMIBOLD).child(title)
}

fn info_row(label: &'static str, value: String, theme: Theme) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .min_w_0()
        .child(
            div()
                .flex_none()
                .text_color(rgb(theme.secondary))
                .child(label),
        )
        .child(div().min_w_0().truncate().child(value))
}

/// Label + lane badge on the left, descriptor control on the right.
fn label_control_row(
    label: &'static str,
    lane_label: &'static str,
    restart_label: Option<&'static str>,
    control: Div,
    theme: Theme,
) -> Div {
    let mut badges = div().flex().flex_none().items_center().gap(px(6.));
    badges = badges.child(
        div()
            .rounded(px(8.))
            .px_2()
            .text_size(px(11.))
            .bg(rgb(theme.sidebar))
            .text_color(rgb(theme.secondary))
            .child(lane_label),
    );
    if let Some(restart_label) = restart_label {
        badges = badges.child(
            div()
                .rounded(px(8.))
                .px_2()
                .text_size(px(11.))
                .bg(rgb(theme.warning))
                .text_color(rgb(theme.on_warning))
                .child(restart_label),
        );
    }
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .min_w_0()
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .child(div().text_color(rgb(theme.secondary)).child(label))
                .child(badges),
        )
        .child(control)
}

fn locale_row(cx: &mut Context<NativeChat>, locale: Locale, busy: bool, theme: Theme) -> Div {
    let options = [
        (Locale::En, translate(locale, "settings.localeEn")),
        (Locale::ZhCn, translate(locale, "settings.localeZh")),
    ];
    let mut choices = div().flex().flex_wrap().gap(px(8.));
    for (candidate, label) in options {
        let active = candidate == locale;
        choices = choices.child(action_button(
            cx,
            format!("settings-locale-{}", candidate.code()),
            label.into(),
            SettingsButtonAction::SetLocale(candidate),
            if active {
                SettingsButtonStyle::Primary
            } else {
                SettingsButtonStyle::Plain
            },
            busy,
            theme,
        ));
    }
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .min_w_0()
        .child(
            div()
                .flex_none()
                .text_color(rgb(theme.secondary))
                .child(translate(locale, "settings.locale")),
        )
        .child(choices)
}

#[allow(clippy::too_many_arguments)]
fn proposal_row(
    cx: &mut Context<NativeChat>,
    proposal: &GovernanceProposal,
    confirm: Option<&SettingsConfirm>,
    input_text: &str,
    busy: bool,
    locale: Locale,
    theme: Theme,
) -> Stateful<Div> {
    let id = proposal.proposal_id.clone();
    let short = short_identifier(&id);
    let armed_approve = matches!(confirm, Some(SettingsConfirm::Approve(armed)) if armed == &id);
    let armed_reject = matches!(confirm, Some(SettingsConfirm::Reject(armed)) if armed == &id);
    let armed_apply =
        matches!(confirm, Some(SettingsConfirm::Apply { proposal_id, .. }) if proposal_id == &id);
    let pending = proposal.status == GovernanceStatus::Proposed;
    let mut controls = div().flex().flex_wrap().items_center().gap(px(8.));
    match proposal.status {
        GovernanceStatus::Proposed => {
            controls = controls
                .child(action_button(
                    cx,
                    format!("settings-approve-{id}"),
                    if armed_approve {
                        translate(locale, "settings.confirmApprove")
                    } else {
                        translate(locale, "settings.approve")
                    }
                    .into(),
                    SettingsButtonAction::Approve(id.clone()),
                    if armed_approve {
                        SettingsButtonStyle::Primary
                    } else {
                        SettingsButtonStyle::Plain
                    },
                    busy,
                    theme,
                ))
                .child(action_button(
                    cx,
                    format!("settings-reject-{id}"),
                    if armed_reject {
                        translate(locale, "settings.confirmReject")
                    } else {
                        translate(locale, "settings.reject")
                    }
                    .into(),
                    SettingsButtonAction::Reject(id.clone()),
                    if armed_reject {
                        SettingsButtonStyle::Danger
                    } else {
                        SettingsButtonStyle::Plain
                    },
                    busy,
                    theme,
                ));
            if armed_approve || armed_reject {
                controls = controls.child(action_button(
                    cx,
                    format!("settings-cancel-{id}"),
                    translate(locale, "settings.cancel").into(),
                    SettingsButtonAction::CancelConfirm,
                    SettingsButtonStyle::Plain,
                    busy,
                    theme,
                ));
            }
        }
        GovernanceStatus::Approved | GovernanceStatus::Applied => {
            controls = controls.child(action_button(
                cx,
                format!("settings-apply-{id}"),
                if armed_apply {
                    translate(locale, "settings.confirmApply")
                } else {
                    translate(locale, "settings.apply")
                }
                .into(),
                SettingsButtonAction::Apply(id.clone()),
                if armed_apply {
                    SettingsButtonStyle::Primary
                } else {
                    SettingsButtonStyle::Plain
                },
                busy || input_text.is_empty(),
                theme,
            ));
            if armed_apply {
                controls = controls.child(action_button(
                    cx,
                    format!("settings-cancel-{id}"),
                    translate(locale, "settings.cancel").into(),
                    SettingsButtonAction::CancelConfirm,
                    SettingsButtonStyle::Plain,
                    busy,
                    theme,
                ));
            }
        }
        GovernanceStatus::Rejected | GovernanceStatus::Stale => {}
    }
    let mut row = div()
        .id(format!("settings-proposal-{id}"))
        .flex()
        .flex_col()
        .min_w_0()
        .gap(px(6.))
        .rounded(px(12.))
        .border_1()
        .border_color(rgb(theme.line))
        .bg(rgb(theme.surface))
        .p(px(10.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .min_w_0()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(translate_args(
                            locale,
                            "settings.modelShort",
                            &[("short", short)],
                        )),
                )
                .child(
                    div()
                        .flex_none()
                        .rounded(px(8.))
                        .px_2()
                        .text_size(px(12.))
                        .when(pending, |chip| {
                            chip.bg(rgb(theme.warning))
                                .text_color(rgb(theme.on_warning))
                        })
                        .when(!pending, |chip| {
                            chip.bg(rgb(theme.sidebar)).text_color(rgb(theme.secondary))
                        })
                        .child(status_label(locale, proposal.status)),
                ),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(rgb(theme.secondary))
                .child(translate_args(
                    locale,
                    "settings.requestedBy",
                    &[("by", proposal.requested_by.clone())],
                )),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(rgb(theme.secondary))
                .child(translate_args(
                    locale,
                    "settings.afterSnapshot",
                    &[("fp", short_fingerprint(&proposal.after_fingerprint))],
                )),
        )
        .child(controls);
    let needs_candidate = matches!(
        proposal.status,
        GovernanceStatus::Approved | GovernanceStatus::Applied
    ) && input_text.is_empty();
    row = row.when(needs_candidate, |row| {
        row.child(
            div()
                .text_size(px(12.))
                .text_color(rgb(theme.secondary))
                .child(translate(locale, "settings.candidateNote")),
        )
    });
    row
}

#[allow(clippy::too_many_arguments)]
fn ecc_cycle_row(
    cx: &mut Context<NativeChat>,
    cycle: &EccCycleProjection,
    confirm: Option<&SettingsConfirm>,
    busy: bool,
    locale: Locale,
    theme: Theme,
) -> Stateful<Div> {
    let id = cycle.cycle_id.clone();
    let armed_approve = matches!(confirm, Some(SettingsConfirm::ApproveEcc(armed)) if armed == &id);
    let armed_reject = matches!(confirm, Some(SettingsConfirm::RejectEcc(armed)) if armed == &id);
    let verdict = cycle
        .verdict
        .as_deref()
        .unwrap_or(translate(locale, "settings.verdictUndecided"))
        .to_owned();
    // Review action: only a pending reviewable candidate can be approved or
    // rejected. The backend independently guards approval behind an
    // environment-confirmed verdict; this surface only surfaces that receipt.
    let reviewable = matches!(cycle.review_status, EccReviewStatus::Pending)
        && cycle.candidate_reference.is_some();
    let mut controls = div().flex().flex_wrap().items_center().gap(px(8.));
    if reviewable {
        controls = controls
            .child(action_button(
                cx,
                format!("settings-ecc-approve-{id}"),
                if armed_approve {
                    translate(locale, "settings.confirmApprove")
                } else {
                    translate(locale, "settings.approve")
                }
                .into(),
                SettingsButtonAction::ApproveEcc(id.clone()),
                if armed_approve {
                    SettingsButtonStyle::Primary
                } else {
                    SettingsButtonStyle::Plain
                },
                busy,
                theme,
            ))
            .child(action_button(
                cx,
                format!("settings-ecc-reject-{id}"),
                if armed_reject {
                    translate(locale, "settings.confirmReject")
                } else {
                    translate(locale, "settings.reject")
                }
                .into(),
                SettingsButtonAction::RejectEcc(id.clone()),
                if armed_reject {
                    SettingsButtonStyle::Danger
                } else {
                    SettingsButtonStyle::Plain
                },
                busy,
                theme,
            ));
        if armed_approve || armed_reject {
            controls = controls.child(action_button(
                cx,
                format!("settings-ecc-cancel-{id}"),
                translate(locale, "settings.cancel").into(),
                SettingsButtonAction::CancelConfirm,
                SettingsButtonStyle::Plain,
                busy,
                theme,
            ));
        }
    }
    let mut row = div()
        .id(format!("settings-ecc-{id}"))
        .flex()
        .flex_col()
        .min_w_0()
        .gap(px(6.))
        .rounded(px(12.))
        .border_1()
        .border_color(rgb(theme.line))
        .bg(rgb(theme.surface))
        .p(px(10.))
        .child(
            div().flex().items_center().gap(px(8.)).min_w_0().child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(translate_args(
                        locale,
                        "settings.eccRow",
                        &[
                            ("id", id),
                            ("stage", format!("{:?}", cycle.stage)),
                            ("score", format!("{}", cycle.score)),
                        ],
                    )),
            ),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(rgb(theme.secondary))
                .child(translate_args(
                    locale,
                    "settings.eccVerdict",
                    &[
                        ("review", format!("{:?}", cycle.review_status)),
                        ("verdict", verdict.to_string()),
                    ],
                )),
        )
        .child(controls);
    // Adjudication (operator verdict) is not wired: the cycle projection does
    // not persist the observed action identity, so the exact ActionSummary the
    // backend requires cannot be rebuilt on the native side. Surface an explicit
    // Unavailable state instead of fabricating a summary or a fixed success.
    if cycle.verdict.is_none() {
        row = row.child(
            div()
                .text_size(px(12.))
                .text_color(rgb(theme.secondary))
                .child(translate(locale, "settings.eccAdjudicateUnavailable")),
        );
    }
    row
}

#[allow(clippy::too_many_arguments)]
fn action_button(
    cx: &mut Context<NativeChat>,
    id: String,
    label: SharedString,
    action: SettingsButtonAction,
    style: SettingsButtonStyle,
    disabled: bool,
    theme: Theme,
) -> Stateful<Div> {
    let (background, foreground) = match style {
        SettingsButtonStyle::Primary => (theme.accent, theme.on_accent),
        SettingsButtonStyle::Danger => (theme.danger, theme.on_danger),
        SettingsButtonStyle::Plain => (theme.surface, theme.text),
    };
    div()
        .id(id)
        .role(UiRole::Button)
        .aria_label(label.clone())
        .aria_keyshortcuts("Enter Space")
        .tab_index(0)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .gap_2()
        .min_h(px(TARGET))
        .px_3()
        .rounded(px(12.))
        .border_2()
        .border_color(transparent_black())
        .bg(rgb(background))
        .text_color(rgb(foreground))
        .cursor_pointer()
        .hover(|style| style.border_color(rgb(theme.line)))
        .active(|style| style.opacity(0.8))
        .focus(|style| style.border_color(rgb(theme.accent)))
        .when(disabled, |button| button.opacity(0.55))
        .child(label)
        .on_click(cx.listener({
            let action = action.clone();
            move |this, _, window, cx| {
                if !disabled {
                    this.press_settings_button(action.clone(), window, cx);
                }
            }
        }))
        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
            if !super::view::is_activation_key(event) {
                return;
            }
            if !disabled {
                this.press_settings_button(action.clone(), window, cx);
            }
            cx.stop_propagation();
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proposal(
        id: &str,
        domain: GovernanceDomain,
        target: &str,
        status: GovernanceStatus,
    ) -> GovernanceProposal {
        GovernanceProposal {
            proposal_id: id.into(),
            domain,
            target: target.into(),
            summary: "candidate".into(),
            before_fingerprint: "before".into(),
            after_fingerprint: "after".into(),
            requested_by: REQUESTER.into(),
            status,
            reviewer_id: None,
            audit_reference: None,
            created_at: "2026-12-19T00:00:00Z".into(),
            decided_at: None,
            applied_at: None,
        }
    }

    #[test]
    fn validated_model_trims_and_rejects_invalid_candidates() {
        assert_eq!(validated_model("  next-model  "), Ok("next-model"));
        assert!(validated_model("").is_err());
        assert!(validated_model("   ").is_err());
        assert!(validated_model("line\nbreak").is_err());
        assert!(validated_model(&"x".repeat(MAX_MODEL_BYTES)).is_ok());
        assert!(validated_model(&"x".repeat(MAX_MODEL_BYTES + 1)).is_err());
    }

    #[test]
    fn pending_model_proposals_keep_only_actionable_model_entries() {
        let proposals = vec![
            proposal(
                "gov:1",
                GovernanceDomain::Model,
                MODEL_TARGET,
                GovernanceStatus::Proposed,
            ),
            proposal(
                "gov:2",
                GovernanceDomain::Model,
                MODEL_TARGET,
                GovernanceStatus::Rejected,
            ),
            proposal(
                "gov:3",
                GovernanceDomain::Model,
                "config.agent.top_p",
                GovernanceStatus::Approved,
            ),
            proposal(
                "gov:4",
                GovernanceDomain::Prompt,
                MODEL_TARGET,
                GovernanceStatus::Proposed,
            ),
            proposal(
                "gov:5",
                GovernanceDomain::Model,
                MODEL_TARGET,
                GovernanceStatus::Approved,
            ),
            proposal(
                "gov:6",
                GovernanceDomain::Model,
                MODEL_TARGET,
                GovernanceStatus::Applied,
            ),
        ];
        let pending = pending_model_proposals(&proposals);
        let ids: Vec<&str> = pending
            .iter()
            .map(|proposal| proposal.proposal_id.as_str())
            .collect();
        assert_eq!(ids, ["gov:1", "gov:5", "gov:6"]);
        assert_eq!(
            status_label(Locale::ZhCn, GovernanceStatus::Proposed),
            "待审批"
        );
        assert_eq!(
            status_label(Locale::ZhCn, GovernanceStatus::Applied),
            "已应用"
        );
        assert_eq!(short_identifier("gov:1234567890"), "12345678");
        assert_eq!(
            short_fingerprint("abcdefghijklmnopqrstuvwxyz"),
            "abcdefghijklmnopqr…"
        );
        assert_eq!(short_fingerprint("short"), "short");
    }

    #[test]
    fn locale_from_config_maps_known_values_and_falls_back_to_english() {
        assert_eq!(Locale::from_config("zh-CN"), Locale::ZhCn);
        assert_eq!(Locale::from_config("en"), Locale::En);
        assert_eq!(Locale::from_config(""), Locale::En);
        // Unknown values must not surface as a raw code; they fall back to English.
        assert_eq!(Locale::from_config("fr"), Locale::En);
        assert_eq!(Locale::from_config(" zh-CN "), Locale::ZhCn);
        assert_eq!(Locale::En.code(), "en");
        assert_eq!(Locale::ZhCn.code(), "zh-CN");
        assert_eq!(translate(Locale::En, "settings.locale"), "Language");
        assert_eq!(translate(Locale::ZhCn, "settings.locale"), "界面语言");
    }

    struct FixtureDirectory {
        path: std::path::PathBuf,
        expected_parent: std::path::PathBuf,
    }

    impl Drop for FixtureDirectory {
        fn drop(&mut self) {
            if let Ok(path) = self.path.canonicalize()
                && path.parent() == Some(self.expected_parent.as_path())
            {
                let _ = std::fs::remove_dir_all(path);
            }
        }
    }

    async fn runtime_fixture(
        name: &str,
    ) -> (std::path::PathBuf, FixtureDirectory, Arc<GuiRuntime>) {
        use claw_config::{Config, ProviderConfig};

        let temporary = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.tmp/test");
        std::fs::create_dir_all(&temporary).unwrap();
        let temporary = temporary.canonicalize().unwrap();
        let root = temporary.join(format!("gpui-settings-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let directory = FixtureDirectory {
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
        config.gui.theme = "dark".to_owned();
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
        (temporary, directory, runtime)
    }

    #[tokio::test]
    async fn settings_service_changes_streaming_and_models_only_with_verified_readback() {
        let (temporary, directory, runtime) = runtime_fixture("governance").await;
        let initial_model = runtime.facade().current_model();

        let reloaded = execute(&runtime, SettingsAction::Reload).await;
        assert!(reloaded.error.is_none());
        let snapshot = reloaded.snapshot.expect("reload reads the snapshot");
        assert_eq!(snapshot.provider, "openai");
        assert_eq!(snapshot.model, initial_model);
        assert!(!snapshot.streaming);
        assert!(snapshot.proposals.as_ref().is_ok_and(Vec::is_empty));
        // Appearance and workspace projection mirrors the durable config readback.
        assert_eq!(snapshot.theme, "dark");
        assert_eq!(snapshot.font_size, 14);
        assert_eq!(snapshot.sidebar_width, 256);
        assert!(!snapshot.show_timestamps);
        assert!(!snapshot.compact_mode);
        // The durable locale projects from `config.gui.locale`; the default
        // fixture has no override, so it reads back as English.
        assert_eq!(snapshot.locale, Locale::En);
        // ECC cycle metadata is projected read-only; the empty fixture yields no
        // pending cycles, and a missing projection must surface as an Err, not a
        // fabricated empty list.
        assert!(snapshot.cycles.as_ref().is_ok_and(Vec::is_empty));
        // ECC review routes through the facade chain; an unknown cycle id
        // surfaces the backend error instead of a fabricated success or notice.
        let unknown_review = execute(
            &runtime,
            SettingsAction::ReviewEcc {
                cycle_id: "ecc:missing".into(),
                decision: EccReviewDecision::Reject,
            },
        )
        .await;
        assert!(unknown_review.error.is_some());
        assert!(unknown_review.notice.is_none());
        let config = runtime.facade().current_snapshot().config.workspace.clone();
        assert_eq!(snapshot.workspace_root, config.root.display().to_string());
        assert_eq!(
            snapshot.managed_roots,
            config
                .managed_roots
                .iter()
                .map(|root| root.display().to_string())
                .collect::<Vec<_>>()
        );

        // Streaming is a hot agent patch: the receipt must match the readback.
        let enabled = execute(&runtime, SettingsAction::ToggleStream { enabled: true }).await;
        assert!(enabled.error.is_none());
        assert!(enabled.notice.is_some());
        let snapshot = enabled.snapshot.expect("toggle reads the snapshot");
        assert!(snapshot.streaming);
        assert!(runtime.facade().current_snapshot().config.agent.stream);

        // Proposing the active model is rejected without writing a proposal.
        let same = execute(
            &runtime,
            SettingsAction::Propose {
                model: initial_model.clone(),
            },
        )
        .await;
        assert!(same.error.is_some());
        assert!(
            runtime
                .facade()
                .list_governance_proposals()
                .await
                .unwrap()
                .is_empty()
        );

        // Proposal requires an explicit review before any application.
        let proposed = execute(
            &runtime,
            SettingsAction::Propose {
                model: "  gpt-governed-test  ".into(),
            },
        )
        .await;
        assert!(
            proposed.error.is_none(),
            "propose error: {:?}",
            proposed.error
        );
        let snapshot = proposed.snapshot.expect("propose reads the snapshot");
        assert_eq!(snapshot.model, initial_model);
        let proposals = snapshot.proposals.expect("proposals are readable");
        assert_eq!(proposals.len(), 1);
        let proposal_id = proposals[0].proposal_id.clone();
        assert_eq!(proposals[0].domain, GovernanceDomain::Model);
        assert_eq!(proposals[0].status, GovernanceStatus::Proposed);
        assert_eq!(proposals[0].requested_by, REQUESTER);

        let premature = execute(
            &runtime,
            SettingsAction::Apply {
                proposal_id: proposal_id.clone(),
                model: "gpt-governed-test".into(),
            },
        )
        .await;
        assert!(premature.error.is_some());
        assert_eq!(runtime.facade().current_model(), initial_model);

        let approved = execute(
            &runtime,
            SettingsAction::Review {
                proposal_id: proposal_id.clone(),
                decision: GovernanceDecision::Approve,
            },
        )
        .await;
        assert!(approved.error.is_none());
        let snapshot = approved.snapshot.expect("review reads the snapshot");
        let proposals = snapshot.proposals.expect("proposals are readable");
        assert_eq!(proposals[0].status, GovernanceStatus::Approved);
        assert_eq!(proposals[0].reviewer_id.as_deref(), Some(REVIEWER));

        // A mismatched candidate fails fingerprint binding and changes nothing.
        let stale = execute(
            &runtime,
            SettingsAction::Apply {
                proposal_id: proposal_id.clone(),
                model: "gpt-other-test".into(),
            },
        )
        .await;
        assert!(stale.error.is_some());
        assert_eq!(runtime.facade().current_model(), initial_model);

        let applied = execute(
            &runtime,
            SettingsAction::Apply {
                proposal_id: proposal_id.clone(),
                model: " gpt-governed-test ".into(),
            },
        )
        .await;
        assert!(applied.error.is_none());
        assert!(
            applied.notice.as_ref().is_some_and(|notice| {
                render(Locale::ZhCn, notice).contains("gpt-governed-test")
            })
        );
        let snapshot = applied.snapshot.expect("apply reads the snapshot");
        assert_eq!(snapshot.model, "gpt-governed-test");
        assert_eq!(runtime.facade().current_model(), "gpt-governed-test");
        let proposals = snapshot.proposals.expect("proposals are readable");
        let receipt = proposals
            .iter()
            .find(|proposal| proposal.proposal_id == proposal_id)
            .expect("the applied proposal is listed");
        assert_eq!(receipt.status, GovernanceStatus::Applied);
        assert_eq!(receipt.after_fingerprint, snapshot.fingerprint);

        // Invalid candidates never reach the facade.
        let empty = execute(&runtime, SettingsAction::Propose { model: "  ".into() }).await;
        assert!(empty.error.is_some());
        let invalid_apply = execute(
            &runtime,
            SettingsAction::Apply {
                proposal_id,
                model: String::new(),
            },
        )
        .await;
        assert!(invalid_apply.error.is_some());

        runtime.shutdown().await.unwrap();
        drop(runtime);
        let created = directory.path.canonicalize().unwrap();
        assert_eq!(created.parent(), Some(temporary.as_path()));
        drop(directory);
    }

    #[tokio::test]
    async fn set_locale_writes_through_config_patch_and_reads_back_from_durable_snapshot() {
        let (temporary, directory, runtime) = runtime_fixture("locale").await;

        let switched = execute(
            &runtime,
            SettingsAction::SetLocale {
                locale: Locale::ZhCn,
            },
        )
        .await;
        assert!(
            switched.error.is_none(),
            "set locale error: {:?}",
            switched.error
        );
        let snapshot = switched.snapshot.expect("locale readback snapshot");
        assert_eq!(snapshot.locale, Locale::ZhCn);
        assert_eq!(
            runtime.facade().current_snapshot().config.gui.locale,
            "zh-CN"
        );

        // Switching back must go through the same durable patch, not a local copy.
        let back = execute(&runtime, SettingsAction::SetLocale { locale: Locale::En }).await;
        assert!(back.error.is_none());
        let snapshot = back.snapshot.expect("english readback snapshot");
        assert_eq!(snapshot.locale, Locale::En);
        assert_eq!(runtime.facade().current_snapshot().config.gui.locale, "en");

        runtime.shutdown().await.unwrap();
        drop(runtime);
        let created = directory.path.canonicalize().unwrap();
        assert_eq!(created.parent(), Some(temporary.as_path()));
        drop(directory);
    }

    #[tokio::test]
    async fn streaming_projection_matches_bound_agent_tool_catalog() {
        let (temporary, directory, runtime) = runtime_fixture("streaming").await;

        // Bind a fresh Agent to a session so the projection resolves that
        // Agent's profile/lease-scoped catalog, matching the runtime decision.
        let agent = runtime
            .facade()
            .create_agent(Some("stream-agent".into()), None, None)
            .await
            .expect("agent is registered");
        let session = runtime
            .facade()
            .create_session("stream")
            .await
            .expect("session is created");
        runtime
            .facade()
            .set_session_agent(&session.id, Some(agent.id.as_str()))
            .await
            .expect("session agent is bound");

        let reloaded = execute(&runtime, SettingsAction::Reload).await;
        assert!(reloaded.error.is_none());
        let snapshot = reloaded.snapshot.expect("reload reads the snapshot");

        // The projection must agree with the profile/lease-scoped facade
        // catalog; an unresolved catalog surfaces as None rather than a
        // fabricated answer.
        let expected = runtime
            .facade()
            .tool_catalog_for_agent(&agent.id)
            .await
            .map(|catalog| !catalog.is_empty())
            .ok();
        assert_eq!(snapshot.has_visible_tools, expected);
        assert_eq!(snapshot.has_visible_tools, Some(true));

        // A tool-bearing Agent and an unresolved catalog present read-only;
        // only a confirmed plain-text Agent keeps the preference actionable.
        assert!(streaming_toggle_disabled(Some(true)));
        assert!(streaming_toggle_disabled(None));
        assert!(!streaming_toggle_disabled(Some(false)));

        runtime.shutdown().await.unwrap();
        drop(runtime);
        let created = directory.path.canonicalize().unwrap();
        assert_eq!(created.parent(), Some(temporary.as_path()));
        drop(directory);
    }
}
