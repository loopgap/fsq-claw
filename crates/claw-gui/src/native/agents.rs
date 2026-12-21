//! Native agent registry: list, create, pause, resume and archive through the
//! shared facade with readback verification.

use super::i18n::{Locale, Notice, render, translate, translate_args};
use super::theme::{Icon, TARGET, Theme, icon_button};
use super::*;
use claw_api::{GovernanceDecision, GovernanceDomain, GovernanceProposal, GovernanceStatus};
use claw_runtime::{AgentInfo, AgentToolProfile, RuntimeAgentStatus, RuntimeFacadeError};
use claw_tools::ToolDescriptor;
use gpui::{Div, FocusHandle, FontWeight, KeyDownEvent, ScrollHandle, Stateful, transparent_black};

const REQUESTER: &str = "gpui-agents";
const REVIEWER: &str = "gpui-operator";
const MAX_AGENT_NAME_BYTES: usize = 128;

pub(super) enum AgentsAction {
    Reload,
    Create {
        name: String,
    },
    Pause {
        agent_id: String,
    },
    Resume {
        agent_id: String,
    },
    Archive {
        agent_id: String,
    },
    SelectProfile {
        agent_id: String,
    },
    ProposeProfile {
        agent_id: String,
        profile: AgentToolProfile,
    },
    ReviewProfile {
        proposal_id: String,
        agent_id: String,
        decision: GovernanceDecision,
    },
    ApplyProfile {
        proposal_id: String,
        agent_id: String,
        profile: AgentToolProfile,
    },
}

/// Read-only projection of one agent's tool profile, its visible catalog and
/// the pending tool-profile governance proposals. The profile only trims the
/// provider-visible tool surface; it is not a security boundary.
pub(super) struct AgentProfileView {
    pub(super) profile: AgentToolProfile,
    pub(super) visible: Vec<ToolDescriptor>,
    pub(super) proposals: Vec<GovernanceProposal>,
}

pub(super) struct AgentsResponse {
    pub(super) agents: Result<Vec<AgentInfo>, Notice>,
    pub(super) profile: Option<AgentProfileView>,
    /// Proposal id returned by the latest proposal action, retained by the panel
    /// until its review/application completes.
    pub(super) proposal_id: Option<String>,
    pub(super) notice: Option<Notice>,
    pub(super) error: Option<Notice>,
}

pub(super) struct AgentsRequest {
    pub(super) action: AgentsAction,
    pub(super) response: tokio::sync::oneshot::Sender<AgentsResponse>,
}

pub(super) fn connect(
    runtime: Arc<GuiRuntime>,
    handle: &tokio::runtime::Handle,
) -> mpsc::Sender<AgentsRequest> {
    let (sender, mut receiver) = mpsc::channel::<AgentsRequest>(1);
    handle.spawn(async move {
        while let Some(request) = receiver.recv().await {
            let response = execute(&runtime, request.action).await;
            let _ = request.response.send(response);
        }
    });
    sender
}

pub(super) async fn execute(runtime: &GuiRuntime, action: AgentsAction) -> AgentsResponse {
    if let Err(error) = runtime.ensure_open() {
        return AgentsResponse {
            agents: Err(Notice::Raw(error)),
            profile: None,
            proposal_id: None,
            notice: None,
            error: None,
        };
    }
    let mut notice = None;
    let mut error = None;
    let mut profile = None;
    let mut proposal_id = None;
    let facade = runtime.facade();
    match action {
        AgentsAction::Reload => {}
        AgentsAction::Create { name } => match validated_agent_name(&name) {
            Ok(name) => match facade.create_agent(None, Some(name.to_owned()), None).await {
                Ok(created) => {
                    let confirmed = facade.try_list_agents().await.is_ok_and(|agents| {
                        agents.iter().any(|agent| {
                            agent.id == created.id
                                && agent.name == name
                                && agent.status == RuntimeAgentStatus::Running
                        })
                    });
                    if confirmed {
                        notice = Some(Notice::key_args(
                            "agents.created",
                            vec![("name", name.to_owned()), ("id", created.id)],
                        ));
                    } else {
                        error = Some(Notice::key("agents.createdMismatch"));
                    }
                }
                Err(failure) => {
                    error = Some(Notice::key_args(
                        "agents.createFailed",
                        vec![("failure", failure.to_string())],
                    ))
                }
            },
            Err(message) => error = Some(Notice::key(message)),
        },
        AgentsAction::Pause { agent_id } => {
            let result = facade.pause_agent(&agent_id).await;
            (notice, error) =
                confirm_lifecycle(runtime, &agent_id, RuntimeAgentStatus::Paused, result).await;
        }
        AgentsAction::Resume { agent_id } => {
            let result = facade.resume_agent(&agent_id).await;
            (notice, error) =
                confirm_lifecycle(runtime, &agent_id, RuntimeAgentStatus::Running, result).await;
        }
        AgentsAction::Archive { agent_id } => {
            let result = facade.archive_agent(&agent_id).await;
            (notice, error) =
                confirm_lifecycle(runtime, &agent_id, RuntimeAgentStatus::Archived, result).await;
        }
        AgentsAction::SelectProfile { agent_id } => {
            profile = load_profile(runtime, &agent_id, &mut error).await;
        }
        AgentsAction::ProposeProfile {
            agent_id,
            profile: candidate,
        } => {
            match facade
                .propose_agent_tool_profile(&agent_id, candidate, REQUESTER)
                .await
            {
                Ok(proposal) => {
                    proposal_id = Some(proposal.proposal_id.clone());
                    notice = Some(Notice::key_args(
                        "agents.proposed",
                        vec![("id", proposal.proposal_id)],
                    ));
                }
                Err(failure) => {
                    error = Some(Notice::key_args(
                        "agents.proposeFailed",
                        vec![("failure", failure.to_string())],
                    ))
                }
            }
            profile = load_profile(runtime, &agent_id, &mut error).await;
        }
        AgentsAction::ReviewProfile {
            proposal_id,
            agent_id,
            decision,
        } => {
            match facade
                .review_governance_change(&proposal_id, decision, REVIEWER)
                .await
            {
                Ok(proposal) => {
                    let key = match decision {
                        GovernanceDecision::Approve => "agents.approvedNotice",
                        GovernanceDecision::Reject => "agents.rejectedNotice",
                    };
                    notice = Some(Notice::key_args(key, vec![("id", proposal.proposal_id)]));
                }
                Err(failure) => {
                    error = Some(Notice::key_args(
                        "agents.decisionFailed",
                        vec![("failure", failure.to_string())],
                    ))
                }
            }
            profile = load_profile(runtime, &agent_id, &mut error).await;
        }
        AgentsAction::ApplyProfile {
            proposal_id,
            agent_id,
            profile: candidate,
        } => {
            match facade
                .apply_approved_agent_tool_profile(&proposal_id, &agent_id, candidate)
                .await
            {
                Ok(_) => {
                    notice = Some(Notice::key("agents.applied"));
                }
                Err(failure) => {
                    error = Some(Notice::key_args(
                        "agents.applyFailed",
                        vec![("failure", failure.to_string())],
                    ))
                }
            }
            // A failed or uncertain receipt is reconciled from the durable readback;
            // never retain a stale projection here.
            profile = load_profile(runtime, &agent_id, &mut error).await;
        }
    }
    let agents = facade
        .try_list_agents()
        .await
        .map_err(|failure| Notice::Raw(failure.to_string()));
    AgentsResponse {
        agents,
        profile,
        proposal_id,
        notice,
        error,
    }
}

async fn load_profile(
    runtime: &GuiRuntime,
    agent_id: &str,
    error: &mut Option<Notice>,
) -> Option<AgentProfileView> {
    match read_profile_view(runtime, agent_id).await {
        Ok(view) => Some(view),
        Err(message) => {
            *error = Some(Notice::Raw(message));
            None
        }
    }
}

async fn read_profile_view(
    runtime: &GuiRuntime,
    agent_id: &str,
) -> Result<AgentProfileView, String> {
    let facade = runtime.facade();
    let profile = facade
        .agent_tool_profile(agent_id)
        .await
        .map_err(|failure| failure.to_string())?;
    let visible = facade
        .tool_catalog_for_agent(agent_id)
        .await
        .map_err(|failure| failure.to_string())?;
    let proposals = facade
        .list_governance_proposals()
        .await
        .map_err(|failure| failure.to_string())?;
    let target = format!("agent:{agent_id}/tool-profile");
    let proposals = proposals
        .into_iter()
        .filter(|proposal| {
            proposal.target == target
                && matches!(
                    proposal.domain,
                    GovernanceDomain::Permission | GovernanceDomain::Plugin
                )
        })
        .collect();
    Ok(AgentProfileView {
        profile,
        visible,
        proposals,
    })
}

fn with_toggle(profile: &AgentToolProfile, tool: &str, disable: bool) -> AgentToolProfile {
    let mut next = profile.clone();
    if disable {
        next.disabled_tools.insert(tool.to_owned());
        if let Some(allow) = next.enabled_tools.as_mut() {
            allow.remove(tool);
        }
    } else {
        next.disabled_tools.remove(tool);
        if let Some(allow) = next.enabled_tools.as_mut() {
            allow.insert(tool.to_owned());
        }
    }
    next
}

async fn confirm_lifecycle(
    runtime: &GuiRuntime,
    agent_id: &str,
    desired: RuntimeAgentStatus,
    result: Result<(), RuntimeFacadeError>,
) -> (Option<Notice>, Option<Notice>) {
    let observed = runtime
        .facade()
        .try_list_agents()
        .await
        .ok()
        .and_then(|agents| agents.into_iter().find(|agent| agent.id == agent_id));
    let confirmed = observed.as_ref().is_some_and(|agent| {
        agent.status == desired && agent.archived == (desired == RuntimeAgentStatus::Archived)
    });
    let name = observed
        .as_ref()
        .map_or_else(|| agent_id.to_owned(), |agent| agent.name.clone());
    let (done_key, failed_key, mismatch_key) = match desired {
        RuntimeAgentStatus::Paused => (
            "agents.pausedDone",
            "agents.pausedFailed",
            "agents.pausedMismatch",
        ),
        RuntimeAgentStatus::Running => (
            "agents.resumedDone",
            "agents.resumedFailed",
            "agents.resumedMismatch",
        ),
        RuntimeAgentStatus::Archived => (
            "agents.archivedDone",
            "agents.archivedFailed",
            "agents.archivedMismatch",
        ),
    };
    if confirmed {
        (Some(Notice::key_args(done_key, vec![("name", name)])), None)
    } else if let Err(failure) = result {
        (
            None,
            Some(Notice::key_args(
                failed_key,
                vec![("failure", failure.to_string())],
            )),
        )
    } else {
        (None, Some(Notice::key(mismatch_key)))
    }
}

fn validated_agent_name(value: &str) -> Result<&str, &'static str> {
    let name = value.trim();
    if name.is_empty() || name.len() > MAX_AGENT_NAME_BYTES || name.chars().any(char::is_control) {
        Err("agents.nameInvalid")
    } else {
        Ok(name)
    }
}

fn status_label(status: RuntimeAgentStatus, locale: Locale) -> &'static str {
    match status {
        RuntimeAgentStatus::Running => translate(locale, "agents.statusRunning"),
        RuntimeAgentStatus::Paused => translate(locale, "agents.statusPaused"),
        RuntimeAgentStatus::Archived => translate(locale, "agents.statusArchived"),
    }
}

fn governance_status_label(status: GovernanceStatus, locale: Locale) -> &'static str {
    match status {
        GovernanceStatus::Proposed => translate(locale, "agents.statusProposed"),
        GovernanceStatus::Approved => translate(locale, "agents.statusApproved"),
        GovernanceStatus::Rejected => translate(locale, "agents.statusRejected"),
        GovernanceStatus::Applied => translate(locale, "agents.statusApplied"),
        GovernanceStatus::Stale => translate(locale, "agents.statusStale"),
    }
}

pub(super) enum AgentsState {
    Loading,
    Ready(Vec<AgentInfo>),
    Unavailable(Notice),
}

#[derive(Clone, PartialEq, Eq)]
enum AgentsButtonAction {
    Refresh,
    Create,
    Pause(String),
    Resume(String),
    Archive(String),
    SetTarget(String),
    SelectProfile(String),
    ProposeProfile {
        agent_id: String,
        profile: AgentToolProfile,
    },
    ReviewProfile {
        proposal_id: String,
        agent_id: String,
        approve: bool,
    },
    ApplyProfile {
        proposal_id: String,
        agent_id: String,
        profile: AgentToolProfile,
    },
    CancelConfirm,
}

#[derive(Clone, Copy)]
enum AgentsButtonStyle {
    Primary,
    Danger,
    Plain,
}

pub(super) struct AgentsPanel {
    pub(super) input: Entity<Composer>,
    scroll: ScrollHandle,
    previous_focus: Option<FocusHandle>,
    state: AgentsState,
    confirm: Option<String>,
    busy: bool,
    notice: Option<Notice>,
    error: Option<Notice>,
    input_revision: u64,
    /// Agent whose tool-profile section is expanded, if any.
    profile_agent: Option<String>,
    profile_view: Option<AgentProfileView>,
    /// Candidate profile held between dispatch and the proposal response.
    pending_candidate: Option<AgentToolProfile>,
    /// Approved proposal id together with its retained candidate profile.
    pending_profile: Option<(String, AgentToolProfile)>,
}

impl NativeChat {
    pub(super) fn agents_button(&self, theme: Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        icon_button(
            "runtime-agents",
            translate(self.locale, "agents.title"),
            Icon::Agents,
            theme,
        )
        .track_focus(&self.agents_button_focus)
        .aria_expanded(self.agents.is_some())
        .on_click(cx.listener(|this, _, window, cx| this.open_agents(window, cx)))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            if super::view::is_activation_key(event) {
                this.open_agents(window, cx);
                cx.stop_propagation();
            }
        }))
    }

    pub(super) fn open_agents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                .settings
                .as_ref()
                .is_some_and(|panel| panel.input.read(cx).composing());
        if composing || self.agents.is_some() {
            self.restore_focus(window, cx);
            return;
        }
        let previous_focus = if self.show_tool_catalog
            || self.search.is_some()
            || self.tag_editor.is_some()
            || self.memory_search.is_some()
            || self.diagnostics.is_some()
            || self.settings.is_some()
        {
            Some(self.agents_button_focus.clone())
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
        self.settings = None;
        self.settings_generation = self.settings_generation.wrapping_add(1);
        self.local_error = None;
        let input = cx.new(Composer::for_agent_name);
        input.update(cx, |composer, _| composer.set_locale(self.locale));
        cx.observe(&input, |this, input, cx| {
            this.agents_input_changed(&input, cx)
        })
        .detach();
        let input_revision = input.read(cx).revision();
        self.agents = Some(AgentsPanel {
            input,
            scroll: ScrollHandle::new(),
            previous_focus,
            state: AgentsState::Loading,
            confirm: None,
            busy: false,
            notice: None,
            error: None,
            input_revision,
            profile_agent: None,
            profile_view: None,
            pending_candidate: None,
            pending_profile: None,
        });
        self.restore_focus(window, cx);
        self.refresh_agents(cx);
        cx.notify();
    }

    pub(super) fn close_agents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .agents
            .as_ref()
            .is_some_and(|panel| panel.input.read(cx).composing())
        {
            self.restore_focus(window, cx);
            return;
        }
        self.agents_generation = self.agents_generation.wrapping_add(1);
        let previous = self.agents.take().and_then(|panel| panel.previous_focus);
        let fallback = self.agents_button_focus.clone();
        window.focus(previous.as_ref().unwrap_or(&fallback), cx);
        cx.notify();
    }

    pub(super) fn refresh_agents(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = self.agents.as_ref() else {
            return;
        };
        if panel.busy {
            return;
        }
        self.agents_generation = self.agents_generation.wrapping_add(1);
        if let Some(panel) = self.agents.as_mut() {
            panel.state = AgentsState::Loading;
        }
        self.dispatch_agents(AgentsAction::Reload, cx);
        cx.notify();
    }

    fn agents_input_changed(&mut self, input: &Entity<Composer>, cx: &mut Context<Self>) {
        let revision = input.read(cx).revision();
        let Some(panel) = self.agents.as_mut() else {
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

    fn dispatch_agents(&mut self, action: AgentsAction, cx: &mut Context<Self>) {
        let Some(panel) = self.agents.as_mut() else {
            return;
        };
        if panel.busy {
            return;
        }
        panel.busy = true;
        panel.confirm = None;
        panel.notice = None;
        panel.error = None;
        let generation = self.agents_generation;
        let (response, receiver) = tokio::sync::oneshot::channel();
        let sent = match &self.agents_queries {
            Some(sender) => sender
                .try_send(AgentsRequest { action, response })
                .map_err(|error| match error {
                    mpsc::error::TrySendError::Full(_) => Notice::key("agents.busy"),
                    mpsc::error::TrySendError::Closed(_) => Notice::key("agents.closed"),
                }),
            None => Err(Notice::key("agents.closed")),
        };
        if let Err(message) = sent {
            if let Some(panel) = self.agents.as_mut() {
                panel.busy = false;
                panel.error = Some(message);
            }
            cx.notify();
            return;
        }
        cx.spawn(async move |this, cx| {
            let response = receiver.await.unwrap_or_else(|_| AgentsResponse {
                agents: Err(Notice::key("agents.closed")),
                profile: None,
                proposal_id: None,
                notice: None,
                error: None,
            });
            let _ = this.update(cx, |view, cx| {
                view.apply_agents_response(generation, response, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn apply_agents_response(
        &mut self,
        generation: u64,
        response: AgentsResponse,
        cx: &mut Context<Self>,
    ) {
        if generation != self.agents_generation {
            return;
        }
        let Some(panel) = self.agents.as_mut() else {
            return;
        };
        panel.busy = false;
        panel.state = match response.agents {
            Ok(agents) => AgentsState::Ready(agents),
            Err(error) => AgentsState::Unavailable(error),
        };
        panel.profile_view = response.profile;
        if let Some(candidate) = panel.pending_candidate.take()
            && let Some(proposal_id) = response.proposal_id
        {
            panel.pending_profile = Some((proposal_id, candidate));
        }
        panel.notice = response.notice;
        panel.error = response.error;
        cx.notify();
    }

    /// Resolve an agent id to its displayed name from the loaded agent list.
    pub(super) fn agent_name(&self, id: &str) -> Option<String> {
        match &self.agents {
            Some(panel) => match &panel.state {
                AgentsState::Ready(agents) => agents
                    .iter()
                    .find(|agent| agent.id == id)
                    .map(|agent| agent.name.clone()),
                AgentsState::Loading | AgentsState::Unavailable(_) => None,
            },
            None => None,
        }
    }

    /// Per-agent tool profile section: read-only filtered catalog plus the
    /// proposal → review → approved-application governance chain.
    fn profile_section(
        &self,
        panel: &AgentsPanel,
        view: &AgentProfileView,
        cx: &mut Context<Self>,
        theme: Theme,
    ) -> Div {
        let Some(agent_id) = panel.profile_agent.clone() else {
            return div();
        };
        let name = self
            .agent_name(&agent_id)
            .unwrap_or_else(|| agent_id.clone());
        let locale = self.locale;
        let mut section = card(theme).child(div().font_weight(FontWeight::SEMIBOLD).child(
            translate_args(locale, "agents.profileTitle", &[("name", name)]),
        ));
        section = section.child(
            div()
                .text_size(px(12.))
                .line_height(px(18.))
                .text_color(rgb(theme.secondary))
                .child(translate(locale, "agents.profileNote")),
        );
        let mut tools = div().flex().flex_col().gap(px(6.));
        for tool in &view.visible {
            let disabled = view.profile.disabled_tools.contains(&tool.name);
            let candidate = with_toggle(&view.profile, &tool.name, !disabled);
            let toggle = agents_action_button(
                cx,
                format!("agent-{agent_id}-tool-{}", tool.name),
                if disabled {
                    translate(locale, "agents.enable").into()
                } else {
                    translate(locale, "agents.disable").into()
                },
                AgentsButtonAction::ProposeProfile {
                    agent_id: agent_id.clone(),
                    profile: candidate,
                },
                AgentsButtonStyle::Plain,
                panel.busy,
                theme,
            );
            tools = tools.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .child(div().flex_1().min_w_0().child(tool.name.clone()))
                    .child(toggle),
            );
        }
        section = section.child(tools);
        for proposal in &view.proposals {
            let mut row = div().flex().items_center().gap(px(8.)).min_w_0();
            let status = governance_status_label(proposal.status, locale);
            row = row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(format!("{} · {}", proposal.proposal_id, status)),
            );
            match proposal.status {
                GovernanceStatus::Proposed => {
                    row = row.child(agents_action_button(
                        cx,
                        format!("profile-approve-{}", proposal.proposal_id),
                        translate(locale, "agents.approve").into(),
                        AgentsButtonAction::ReviewProfile {
                            proposal_id: proposal.proposal_id.clone(),
                            agent_id: agent_id.clone(),
                            approve: true,
                        },
                        AgentsButtonStyle::Plain,
                        panel.busy,
                        theme,
                    ));
                    row = row.child(agents_action_button(
                        cx,
                        format!("profile-reject-{}", proposal.proposal_id),
                        translate(locale, "agents.reject").into(),
                        AgentsButtonAction::ReviewProfile {
                            proposal_id: proposal.proposal_id.clone(),
                            agent_id: agent_id.clone(),
                            approve: false,
                        },
                        AgentsButtonStyle::Plain,
                        panel.busy,
                        theme,
                    ));
                }
                GovernanceStatus::Approved => {
                    let Some((pending_id, candidate)) = panel.pending_profile.clone() else {
                        continue;
                    };
                    if pending_id != proposal.proposal_id {
                        continue;
                    }
                    let armed = panel.confirm.as_deref() == Some(proposal.proposal_id.as_str());
                    row = row.child(agents_action_button(
                        cx,
                        format!("profile-apply-{}", proposal.proposal_id),
                        if armed {
                            translate(locale, "agents.confirmApply")
                        } else {
                            translate(locale, "agents.apply")
                        }
                        .into(),
                        AgentsButtonAction::ApplyProfile {
                            proposal_id: proposal.proposal_id.clone(),
                            agent_id: agent_id.clone(),
                            profile: candidate,
                        },
                        AgentsButtonStyle::Primary,
                        panel.busy,
                        theme,
                    ));
                }
                GovernanceStatus::Rejected
                | GovernanceStatus::Applied
                | GovernanceStatus::Stale => {}
            }
            section = section.child(row);
        }
        section
    }
    fn press_agents_button(
        &mut self,
        action: AgentsButtonAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            AgentsButtonAction::Refresh => self.refresh_agents(cx),
            AgentsButtonAction::Create => self.create_agent(window, cx),
            AgentsButtonAction::Pause(agent_id) => {
                self.dispatch_agents(AgentsAction::Pause { agent_id }, cx)
            }
            AgentsButtonAction::Resume(agent_id) => {
                self.dispatch_agents(AgentsAction::Resume { agent_id }, cx)
            }
            AgentsButtonAction::Archive(agent_id) => {
                let Some(panel) = self.agents.as_mut() else {
                    return;
                };
                if panel.busy {
                    return;
                }
                if panel.confirm.as_deref() == Some(agent_id.as_str()) {
                    self.dispatch_agents(AgentsAction::Archive { agent_id }, cx);
                } else {
                    panel.confirm = Some(agent_id);
                    panel.notice = None;
                    panel.error = None;
                    cx.notify();
                }
            }
            AgentsButtonAction::SetTarget(agent_id) => {
                let current = self.target_agent.as_deref() == Some(agent_id.as_str());
                self.set_target_agent(if current { None } else { Some(agent_id) }, cx);
                self.close_agents(window, cx);
            }
            AgentsButtonAction::SelectProfile(agent_id) => {
                if let Some(panel) = self.agents.as_mut() {
                    panel.profile_agent = Some(agent_id.clone());
                }
                self.dispatch_agents(AgentsAction::SelectProfile { agent_id }, cx);
            }
            AgentsButtonAction::ProposeProfile {
                agent_id,
                profile: candidate,
            } => {
                if let Some(panel) = self.agents.as_mut() {
                    panel.pending_candidate = Some(candidate.clone());
                }
                self.dispatch_agents(
                    AgentsAction::ProposeProfile {
                        agent_id,
                        profile: candidate,
                    },
                    cx,
                );
            }
            AgentsButtonAction::ReviewProfile {
                proposal_id,
                agent_id,
                approve,
            } => {
                let decision = if approve {
                    GovernanceDecision::Approve
                } else {
                    GovernanceDecision::Reject
                };
                self.dispatch_agents(
                    AgentsAction::ReviewProfile {
                        proposal_id,
                        agent_id,
                        decision,
                    },
                    cx,
                );
            }
            AgentsButtonAction::ApplyProfile {
                proposal_id,
                agent_id,
                profile: candidate,
            } => {
                let Some(panel) = self.agents.as_mut() else {
                    return;
                };
                if panel.busy {
                    return;
                }
                if panel.confirm.as_deref() == Some(proposal_id.as_str()) {
                    self.dispatch_agents(
                        AgentsAction::ApplyProfile {
                            proposal_id,
                            agent_id,
                            profile: candidate,
                        },
                        cx,
                    );
                } else {
                    panel.confirm = Some(proposal_id);
                    panel.notice = None;
                    panel.error = None;
                    cx.notify();
                }
            }
            AgentsButtonAction::CancelConfirm => {
                if let Some(panel) = self.agents.as_mut() {
                    panel.confirm = None;
                    cx.notify();
                }
            }
        }
    }

    fn create_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.agents.as_ref() else {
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
        match validated_agent_name(input.text()) {
            Ok(name) => {
                let name = name.to_owned();
                self.dispatch_agents(AgentsAction::Create { name }, cx);
            }
            Err(message) => {
                if let Some(panel) = self.agents.as_mut() {
                    panel.error = Some(Notice::key(message));
                    panel.notice = None;
                }
                cx.notify();
            }
        }
    }

    pub(super) fn agents_keys(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.agents.as_ref() else {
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
            self.close_agents(window, cx);
            cx.stop_propagation();
        } else if event.keystroke.key == "enter" && input.focus_handle(cx).is_focused(window) {
            self.create_agent(window, cx);
            cx.stop_propagation();
        }
    }

    pub(super) fn agents_panel(
        &self,
        window: &mut Window,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let Some(panel) = &self.agents else {
            let locale = self.locale;
            return div()
                .id("agents-unavailable")
                .role(UiRole::Status)
                .aria_label(translate(locale, "agents.unavailableLabel"))
                .child(translate(locale, "agents.unavailableLabel"));
        };
        let locale = self.locale;
        let short = window.viewport_size().height < px(620.);
        let focused = panel.input.read(cx).focus_handle(cx).is_focused(window);
        let input_text = panel.input.read(cx).text().trim().to_owned();
        let busy = panel.busy;
        let mut body = div()
            .id("agents-body")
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
            let notice_text = render(self.locale, notice);
            body = body.child(
                div()
                    .id("agents-notice")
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
            let error_text = render(self.locale, error);
            body = body.child(
                div()
                    .id("agents-error")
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
            AgentsState::Loading => {
                body = body.child(
                    div()
                        .id("agents-loading")
                        .role(UiRole::Status)
                        .aria_label(translate(locale, "agents.loading"))
                        .text_color(rgb(theme.secondary))
                        .child(translate(locale, "agents.loading")),
                );
            }
            AgentsState::Unavailable(error) => {
                body = body.child(
                    card(theme).child(
                        div()
                            .id("agents-unavailable-state")
                            .role(UiRole::Alert)
                            .flex()
                            .flex_col()
                            .items_start()
                            .gap(px(10.))
                            .child(div().text_color(rgb(theme.secondary)).child(translate_args(
                                locale,
                                "agents.runtimeUnavailable",
                                &[("error", render(locale, error))],
                            )))
                            .child(agents_action_button(
                                cx,
                                "agents-retry".into(),
                                translate(locale, "agents.retry").into(),
                                AgentsButtonAction::Refresh,
                                AgentsButtonStyle::Plain,
                                false,
                                theme,
                            )),
                    ),
                );
            }
            AgentsState::Ready(agents) => {
                let input_row = div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .rounded(px(14.))
                    .border_2()
                    .border_color(rgb(if focused { theme.accent } else { theme.line }))
                    .bg(rgb(theme.surface))
                    .child(div().pl_3().child(Icon::Agents.draw(18., theme.secondary)))
                    .child(panel.input.clone())
                    .child(agents_action_button(
                        cx,
                        "agents-create".into(),
                        translate(locale, "agents.create").into(),
                        AgentsButtonAction::Create,
                        AgentsButtonStyle::Primary,
                        busy || input_text.is_empty(),
                        theme,
                    ));
                body = body.child(
                    card(theme)
                        .child(card_title(translate(locale, "agents.createTitle")))
                        .child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(18.))
                                .text_color(rgb(theme.secondary))
                                .child(translate(locale, "agents.createNote")),
                        )
                        .child(input_row),
                );
                let mut list = card(theme)
                    .child(card_title(translate(locale, "agents.listTitle")))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(theme.secondary))
                            .child(translate_args(
                                locale,
                                "agents.listCount",
                                &[("count", agents.len().to_string())],
                            )),
                    );
                if agents.is_empty() {
                    list = list.child(
                        div()
                            .text_size(px(13.))
                            .text_color(rgb(theme.secondary))
                            .child(translate(locale, "agents.listEmpty")),
                    );
                } else {
                    for agent in agents {
                        list = list.child(agent_row(
                            cx,
                            agent,
                            panel.confirm.as_deref(),
                            self.target_agent.as_deref(),
                            panel.profile_agent.as_deref(),
                            busy,
                            theme,
                            locale,
                        ));
                    }
                }
                body = body.child(list);
                if let Some(view) = &panel.profile_view {
                    body = body.child(self.profile_section(panel, view, cx, theme));
                }
            }
        }
        let refresh = icon_button(
            "refresh-agents",
            translate(locale, "agents.refresh"),
            Icon::Sync,
            theme,
        )
        .on_click(cx.listener(|this, _, _, cx| this.refresh_agents(cx)))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
            if super::view::is_activation_key(event) {
                this.refresh_agents(cx);
                cx.stop_propagation();
            }
        }));
        let close = icon_button(
            "close-agents",
            translate(locale, "view.backToChat"),
            Icon::Back,
            theme,
        )
        .track_focus(&self.agents_close_focus)
        .on_click(cx.listener(|this, _, window, cx| this.close_agents(window, cx)))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            if super::view::is_activation_key(event) {
                this.close_agents(window, cx);
                cx.stop_propagation();
            }
        }));
        div()
            .id("agents-panel")
            .aria_label(translate(locale, "agents.title"))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .rounded(px(if short { 16. } else { 22. }))
            .border_1()
            .border_color(rgb(theme.line))
            .bg(rgb(theme.surface))
            .capture_key_down(cx.listener(Self::agents_keys))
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
                            .child(translate(locale, "agents.title")),
                    )
                    .child(refresh)
                    .child(close),
            )
            .child(body)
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

#[allow(clippy::too_many_arguments)]
fn agent_row(
    cx: &mut Context<NativeChat>,
    agent: &AgentInfo,
    confirm: Option<&str>,
    target: Option<&str>,
    profile: Option<&str>,
    busy: bool,
    theme: Theme,
    locale: Locale,
) -> Stateful<Div> {
    let id = agent.id.clone();
    let armed_archive = confirm == Some(id.as_str());
    let targeted = target == Some(id.as_str());
    let profiled = profile == Some(id.as_str());
    let mut controls = div().flex().flex_wrap().items_center().gap(px(8.));
    if agent.status != RuntimeAgentStatus::Archived && !agent.archived {
        controls = controls.child(agents_action_button(
            cx,
            format!("agents-target-{id}"),
            if targeted {
                translate(locale, "agents.targeted").into()
            } else {
                translate(locale, "agents.setTarget").into()
            },
            AgentsButtonAction::SetTarget(id.clone()),
            if targeted {
                AgentsButtonStyle::Primary
            } else {
                AgentsButtonStyle::Plain
            },
            busy,
            theme,
        ));
        controls = controls.child(agents_action_button(
            cx,
            format!("agents-profile-{id}"),
            if profiled {
                translate(locale, "agents.collapseProfile").into()
            } else {
                translate(locale, "agents.profile").into()
            },
            AgentsButtonAction::SelectProfile(id.clone()),
            if profiled {
                AgentsButtonStyle::Primary
            } else {
                AgentsButtonStyle::Plain
            },
            busy,
            theme,
        ));
    }
    match agent.status {
        RuntimeAgentStatus::Running => {
            controls = controls.child(agents_action_button(
                cx,
                format!("agents-pause-{id}"),
                translate(locale, "agents.pause").into(),
                AgentsButtonAction::Pause(id.clone()),
                AgentsButtonStyle::Plain,
                busy,
                theme,
            ));
        }
        RuntimeAgentStatus::Paused => {
            controls = controls.child(agents_action_button(
                cx,
                format!("agents-resume-{id}"),
                translate(locale, "agents.resume").into(),
                AgentsButtonAction::Resume(id.clone()),
                AgentsButtonStyle::Plain,
                busy,
                theme,
            ));
        }
        RuntimeAgentStatus::Archived => {}
    }
    if agent.status != RuntimeAgentStatus::Archived && !agent.archived {
        controls = controls.child(agents_action_button(
            cx,
            format!("agents-archive-{id}"),
            if armed_archive {
                translate(locale, "agents.confirmArchive")
            } else {
                translate(locale, "agents.archive")
            }
            .into(),
            AgentsButtonAction::Archive(id.clone()),
            if armed_archive {
                AgentsButtonStyle::Danger
            } else {
                AgentsButtonStyle::Plain
            },
            busy,
            theme,
        ));
        if armed_archive {
            controls = controls.child(agents_action_button(
                cx,
                format!("agents-archive-cancel-{id}"),
                translate(locale, "settings.cancel").into(),
                AgentsButtonAction::CancelConfirm,
                AgentsButtonStyle::Plain,
                busy,
                theme,
            ));
        }
    }
    let paused = agent.status == RuntimeAgentStatus::Paused;
    div()
        .id(format!("agents-row-{id}"))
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
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(agent.name.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .rounded(px(8.))
                        .px_2()
                        .text_size(px(12.))
                        .when(paused, |chip| {
                            chip.bg(rgb(theme.warning))
                                .text_color(rgb(theme.on_warning))
                        })
                        .when(!paused, |chip| {
                            chip.bg(rgb(theme.sidebar)).text_color(rgb(theme.secondary))
                        })
                        .child(status_label(agent.status, locale)),
                ),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(rgb(theme.secondary))
                .child(translate_args(
                    locale,
                    "agents.idLabel",
                    &[("id", agent.id.clone())],
                )),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(rgb(theme.secondary))
                .child(translate_args(
                    locale,
                    "agents.modelActive",
                    &[
                        (
                            "model",
                            if agent.model.is_empty() {
                                translate(locale, "agents.unspecified")
                            } else {
                                agent.model.as_str()
                            }
                            .to_string(),
                        ),
                        ("count", agent.active_runs.to_string()),
                    ],
                )),
        )
        .child(controls)
}

#[allow(clippy::too_many_arguments)]
fn agents_action_button(
    cx: &mut Context<NativeChat>,
    id: String,
    label: SharedString,
    action: AgentsButtonAction,
    style: AgentsButtonStyle,
    disabled: bool,
    theme: Theme,
) -> Stateful<Div> {
    let (background, foreground) = match style {
        AgentsButtonStyle::Primary => (theme.accent, theme.on_accent),
        AgentsButtonStyle::Danger => (theme.danger, theme.on_danger),
        AgentsButtonStyle::Plain => (theme.surface, theme.text),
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
                    this.press_agents_button(action.clone(), window, cx);
                }
            }
        }))
        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
            if !super::view::is_activation_key(event) {
                return;
            }
            if !disabled {
                this.press_agents_button(action.clone(), window, cx);
            }
            cx.stop_propagation();
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_name_trims_and_rejects_invalid_values() {
        assert_eq!(validated_agent_name("  研究助手  "), Ok("研究助手"));
        assert!(validated_agent_name("").is_err());
        assert!(validated_agent_name("  ").is_err());
        assert!(validated_agent_name("line\nbreak").is_err());
        assert!(validated_agent_name(&"a".repeat(MAX_AGENT_NAME_BYTES)).is_ok());
        assert!(validated_agent_name(&"a".repeat(MAX_AGENT_NAME_BYTES + 1)).is_err());
        assert_eq!(
            status_label(RuntimeAgentStatus::Running, Locale::ZhCn),
            "运行中"
        );
        assert_eq!(
            status_label(RuntimeAgentStatus::Paused, Locale::ZhCn),
            "已暂停"
        );
        assert_eq!(
            status_label(RuntimeAgentStatus::Archived, Locale::ZhCn),
            "已归档"
        );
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
        let root = temporary.join(format!("gpui-agents-{name}-{}", uuid::Uuid::new_v4()));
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
        config.providers.openai = Some(ProviderConfig {
            api_key: Some("test-only".into()),
            base_url: Some("http://127.0.0.1:1/v1".into()),
            model: config.agent.model.clone(),
            enabled: true,
            api_format: "openai".into(),
            display_name: None,
        });
        config.save(&root.join("config.toml")).unwrap();
        let runtime = Arc::new(
            GuiRuntime::start(&root, claw_runtime::RuntimeProfile::PcAgent)
                .await
                .unwrap(),
        );
        runtime.initialize().await.unwrap();
        (temporary, directory, runtime)
    }

    #[tokio::test]
    async fn agents_service_lifecycle_changes_follow_the_durable_projection() {
        let (temporary, directory, runtime) = runtime_fixture("lifecycle").await;

        let reloaded = execute(&runtime, AgentsAction::Reload).await;
        assert!(
            reloaded.error.is_none(),
            "reload error: {:?}",
            reloaded.error
        );
        let agents = reloaded.agents.expect("reload lists agents");
        assert!(
            agents.iter().any(|agent| agent.id == "default-agent"),
            "the runtime should register the default agent: {agents:?}"
        );

        // Names are validated before the facade is called.
        let empty = execute(&runtime, AgentsAction::Create { name: "   ".into() }).await;
        assert!(empty.error.is_some());

        let created = execute(
            &runtime,
            AgentsAction::Create {
                name: "  研究助手  ".into(),
            },
        )
        .await;
        assert!(created.error.is_none(), "create error: {:?}", created.error);
        assert!(
            created
                .notice
                .as_ref()
                .is_some_and(|notice| { render(Locale::ZhCn, notice).contains("研究助手") })
        );
        let agents = created.agents.expect("create lists agents");
        let assistant = agents
            .iter()
            .find(|agent| agent.name == "研究助手")
            .expect("the created agent is listed");
        assert_eq!(assistant.status, RuntimeAgentStatus::Running);
        assert_eq!(assistant.model, "gpt-lifecycle-test");
        let assistant_id = assistant.id.clone();

        let paused = execute(
            &runtime,
            AgentsAction::Pause {
                agent_id: assistant_id.clone(),
            },
        )
        .await;
        assert!(paused.error.is_none(), "pause error: {:?}", paused.error);
        let agents = paused.agents.expect("pause lists agents");
        assert_eq!(
            agents
                .iter()
                .find(|agent| agent.id == assistant_id)
                .map(|agent| agent.status),
            Some(RuntimeAgentStatus::Paused)
        );

        let resumed = execute(
            &runtime,
            AgentsAction::Resume {
                agent_id: assistant_id.clone(),
            },
        )
        .await;
        assert!(resumed.error.is_none(), "resume error: {:?}", resumed.error);
        let agents = resumed.agents.expect("resume lists agents");
        assert_eq!(
            agents
                .iter()
                .find(|agent| agent.id == assistant_id)
                .map(|agent| agent.status),
            Some(RuntimeAgentStatus::Running)
        );

        let archived = execute(
            &runtime,
            AgentsAction::Archive {
                agent_id: assistant_id.clone(),
            },
        )
        .await;
        assert!(
            archived.error.is_none(),
            "archive error: {:?}",
            archived.error
        );
        let agents = archived.agents.expect("archive lists agents");
        let receipt = agents
            .iter()
            .find(|agent| agent.id == assistant_id)
            .expect("the archived agent remains listed");
        assert_eq!(receipt.status, RuntimeAgentStatus::Archived);
        assert!(receipt.archived);

        // The default agent cannot be archived; the failure is surfaced.
        let rejected = execute(
            &runtime,
            AgentsAction::Archive {
                agent_id: "default-agent".into(),
            },
        )
        .await;
        assert!(rejected.error.is_some());
        let agents = rejected.agents.expect("failed archive still lists agents");
        assert_eq!(
            agents
                .iter()
                .find(|agent| agent.id == "default-agent")
                .map(|agent| agent.status),
            Some(RuntimeAgentStatus::Running)
        );

        // Unknown agents fail closed.
        let missing = execute(
            &runtime,
            AgentsAction::Pause {
                agent_id: "missing-agent".into(),
            },
        )
        .await;
        assert!(missing.error.is_some());

        runtime.shutdown().await.unwrap();
        drop(runtime);
        let created = directory.path.canonicalize().unwrap();
        assert_eq!(created.parent(), Some(temporary.as_path()));
        drop(directory);
    }

    #[test]
    fn profile_toggle_moves_a_tool_between_disabled_and_enabled() {
        let profile = AgentToolProfile::all();

        let disabled = with_toggle(&profile, "read_file", true);
        assert!(disabled.disabled_tools.contains("read_file"));
        assert_eq!(disabled.enabled_tools, None);

        let enabled = with_toggle(&disabled, "read_file", false);
        assert!(!enabled.disabled_tools.contains("read_file"));
        // An unrestricted profile stays unrestricted; removing a disabled tool
        // does not force an explicit allowlist.
        assert_eq!(enabled.enabled_tools, None);
    }

    #[tokio::test]
    async fn agent_profile_reads_back_profile_and_filtered_catalog() {
        let (_temporary, directory, runtime) = runtime_fixture("profile").await;

        let loaded = execute(
            &runtime,
            AgentsAction::SelectProfile {
                agent_id: "default-agent".into(),
            },
        )
        .await;
        assert!(
            loaded.error.is_none(),
            "profile readback error: {:?}",
            loaded.error
        );
        let view = loaded.profile.expect("profile view is projected");
        assert!(
            !view.visible.is_empty(),
            "the catalog for the default agent is non-empty"
        );
        assert!(
            view.proposals
                .iter()
                .all(|proposal| proposal.target == "agent:default-agent/tool-profile")
        );

        runtime.shutdown().await.unwrap();
        drop(runtime);
        let created = directory.path.canonicalize().unwrap();
        assert_eq!(created.parent(), Some(_temporary.as_path()));
        drop(directory);
    }
}
