use super::i18n::{Locale, Notice, render, translate, translate_args};
use super::theme::{Icon, Theme, icon_button, reading_font};
use super::*;
use gpui::{Div, FocusHandle, KeyDownEvent, ScrollHandle, Stateful};

pub(super) struct DiagnosticsRequest {
    response: tokio::sync::oneshot::Sender<DiagnosticsResponse>,
}

#[derive(Debug, Clone, Default)]
struct HealthSummary {
    capacity: usize,
    active: usize,
    available: usize,
    rejected: u64,
    agent_count: usize,
    active_run_count: usize,
}

enum DiagnosticsResponse {
    Ready(Box<claw_runtime::RuntimeDiagnostics>, HealthSummary),
    Unavailable(Notice),
}

enum DiagnosticsState {
    Idle,
    Loading,
    Healthy(claw_runtime::RuntimeDiagnostics, HealthSummary),
    Warning(claw_runtime::RuntimeDiagnostics, HealthSummary),
    Unavailable(Notice),
    Error(Notice),
}

pub(super) struct DiagnosticsPanel {
    previous_focus: Option<FocusHandle>,
    scroll: ScrollHandle,
    state: DiagnosticsState,
}

pub(super) fn connect(
    runtime: Arc<GuiRuntime>,
    handle: &tokio::runtime::Handle,
) -> mpsc::Sender<DiagnosticsRequest> {
    let (sender, mut receiver) = mpsc::channel::<DiagnosticsRequest>(1);
    handle.spawn(async move {
        while let Some(request) = receiver.recv().await {
            let result = match runtime.ensure_open() {
                Ok(()) => {
                    let diagnostics = runtime.facade().projections().diagnostics().await;
                    match health_summary(runtime.facade()).await {
                        Ok(health) => DiagnosticsResponse::Ready(Box::new(diagnostics), health),
                        Err(error) => {
                            DiagnosticsResponse::Unavailable(Notice::Raw(error.to_string()))
                        }
                    }
                }
                Err(error) => DiagnosticsResponse::Unavailable(Notice::Raw(error)),
            };
            let _ = request.response.send(result);
        }
    });
    sender
}

async fn health_summary(
    facade: &claw_runtime::RuntimeFacade,
) -> Result<HealthSummary, claw_runtime::RuntimeFacadeError> {
    let (capacity, active, available, rejected) = facade.run_capacity();
    let agents = facade.try_list_agents().await?;
    let runs = facade.try_list_run_snapshots().await?;
    let active_run_count = runs.iter().filter(|run| !run.state.is_terminal()).count();
    Ok(HealthSummary {
        capacity,
        active,
        available,
        rejected,
        agent_count: agents.len(),
        active_run_count,
    })
}

impl NativeChat {
    pub(super) fn diagnostics_button(&self, theme: Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let locale = self.locale;
        icon_button(
            "runtime-diagnostics",
            translate(locale, "diag.title"),
            Icon::Info,
            theme,
        )
        .track_focus(&self.diagnostics_button_focus)
        .aria_expanded(self.diagnostics.is_some())
        .on_click(cx.listener(|this, _, window, cx| {
            this.open_runtime_diagnostics(window, cx);
        }))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            if super::view::is_activation_key(event) {
                this.open_runtime_diagnostics(window, cx);
                cx.stop_propagation();
            }
        }))
    }

    pub(super) fn open_runtime_diagnostics(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let composing = self.composer.read(cx).composing()
            || self
                .notes
                .editor(&self.session)
                .is_some_and(|note| note.read(cx).composing())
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
                .is_some_and(|browser| browser.input.read(cx).composing());
        if composing {
            self.restore_focus(window, cx);
            return;
        }

        if self.diagnostics.is_some() {
            window.focus(&self.diagnostics_close_focus, cx);
            return;
        }

        let previous_focus = if self.show_tool_catalog
            || self.search.is_some()
            || self.tag_editor.is_some()
            || self.memory_search.is_some()
        {
            Some(self.diagnostics_button_focus.clone())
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
        self.diagnostics_generation = self.diagnostics_generation.wrapping_add(1);
        self.diagnostics = Some(DiagnosticsPanel {
            previous_focus,
            scroll: ScrollHandle::new(),
            state: DiagnosticsState::Idle,
        });
        self.restore_focus(window, cx);
        self.refresh_runtime_diagnostics(cx);
        cx.notify();
    }

    pub(super) fn close_runtime_diagnostics(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.diagnostics.take() else {
            return;
        };
        self.diagnostics_generation = self.diagnostics_generation.wrapping_add(1);
        if let Some(focus) = panel.previous_focus {
            window.focus(&focus, cx);
        } else {
            window.focus(&self.diagnostics_button_focus, cx);
        }
        cx.notify();
    }

    pub(super) fn refresh_runtime_diagnostics(&mut self, cx: &mut Context<Self>) {
        if self
            .diagnostics
            .as_ref()
            .is_none_or(|panel| matches!(&panel.state, DiagnosticsState::Loading))
        {
            return;
        }

        self.diagnostics_generation = self.diagnostics_generation.wrapping_add(1);
        let generation = self.diagnostics_generation;
        if let Some(panel) = &mut self.diagnostics {
            panel.state = DiagnosticsState::Loading;
        }
        let Some(sender) = &self.diagnostics_queries else {
            if let Some(panel) = &mut self.diagnostics {
                panel.state = DiagnosticsState::Unavailable(Notice::key("diag.unavailable"));
            }
            cx.notify();
            return;
        };
        let (response, receiver) = tokio::sync::oneshot::channel();
        match sender.try_send(DiagnosticsRequest { response }) {
            Ok(()) => {
                cx.spawn(async move |this, cx| {
                    let result = receiver.await.unwrap_or_else(|_| {
                        DiagnosticsResponse::Unavailable(Notice::key("diag.closed"))
                    });
                    let _ = this.update(cx, |view, cx| {
                        view.apply_runtime_diagnostics(generation, result, cx)
                    });
                })
                .detach();
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                if let Some(panel) = &mut self.diagnostics {
                    panel.state = DiagnosticsState::Error(Notice::key("diag.busy"));
                }
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                if let Some(panel) = &mut self.diagnostics {
                    panel.state = DiagnosticsState::Unavailable(Notice::key("diag.closed"));
                }
            }
        }
        cx.notify();
    }

    fn apply_runtime_diagnostics(
        &mut self,
        generation: u64,
        result: DiagnosticsResponse,
        cx: &mut Context<Self>,
    ) {
        if self.diagnostics.is_none() || generation != self.diagnostics_generation {
            return;
        }
        let Some(panel) = &mut self.diagnostics else {
            return;
        };
        panel.state = match result {
            DiagnosticsResponse::Ready(diagnostics, health) if diagnostics.status == "healthy" => {
                DiagnosticsState::Healthy(*diagnostics, health)
            }
            DiagnosticsResponse::Ready(diagnostics, health) => {
                DiagnosticsState::Warning(*diagnostics, health)
            }
            DiagnosticsResponse::Unavailable(error) => DiagnosticsState::Unavailable(error),
        };
        cx.notify();
    }

    pub(super) fn runtime_diagnostics_panel(
        &self,
        window: &mut Window,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let locale = self.locale;
        let Some(panel) = &self.diagnostics else {
            return div()
                .id("runtime-diagnostics-unavailable")
                .role(UiRole::Status)
                .aria_label(translate(locale, "diag.unavailableLabel"))
                .child(translate(locale, "diag.unavailableLabel"));
        };
        let short = window.viewport_size().height < px(620.);
        let is_loading = matches!(&panel.state, DiagnosticsState::Loading);
        let close = icon_button(
            "close-runtime-diagnostics",
            translate(locale, "view.backToChat"),
            Icon::Back,
            theme,
        )
        .track_focus(&self.diagnostics_close_focus)
        .on_click(cx.listener(|this, _, window, cx| this.close_runtime_diagnostics(window, cx)))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            if super::view::is_activation_key(event) {
                this.close_runtime_diagnostics(window, cx);
                cx.stop_propagation();
            }
        }));
        let refresh = (!is_loading).then(|| {
            icon_button(
                "refresh-runtime-diagnostics",
                translate(locale, "diag.refresh"),
                Icon::Sync,
                theme,
            )
            .track_focus(&self.diagnostics_refresh_focus)
            .on_click(cx.listener(|this, _, _, cx| this.refresh_runtime_diagnostics(cx)))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if super::view::is_activation_key(event) {
                    this.refresh_runtime_diagnostics(cx);
                    cx.stop_propagation();
                }
            }))
        });

        let mut body: Stateful<Div> = div()
            .id("runtime-diagnostics-content")
            .role(UiRole::Status)
            .aria_label(translate(locale, "diag.statusTitle"))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap(px(10.))
            .p(px(if short { 10. } else { 16. }))
            .overflow_y_scroll()
            .track_scroll(&panel.scroll)
            .tab_index(0)
            .focus(|style| style.border_color(rgb(theme.accent)))
            .on_key_down(super::view::scroll_keys(panel.scroll.clone()));
        match &panel.state {
            DiagnosticsState::Idle => {
                body = body.child(status_message(
                    "runtime-diagnostics-idle",
                    translate(locale, "diag.waiting"),
                    theme.secondary,
                ));
            }
            DiagnosticsState::Loading => {
                body = body.child(status_message(
                    "runtime-diagnostics-loading",
                    translate(locale, "diag.loading"),
                    theme.secondary,
                ));
            }
            DiagnosticsState::Healthy(diagnostics, health) => {
                body = append_diagnostics(
                    body,
                    diagnostics,
                    translate(locale, "diag.healthy"),
                    theme.online,
                    theme,
                    locale,
                );
                body = health_rows(body, health, theme, locale);
            }
            DiagnosticsState::Warning(diagnostics, health) => {
                body = append_diagnostics(
                    body,
                    diagnostics,
                    translate(locale, "diag.warning"),
                    theme.warning,
                    theme,
                    locale,
                );
                body = health_rows(body, health, theme, locale);
            }
            DiagnosticsState::Unavailable(error) => {
                body = body.child(status_message(
                    "runtime-diagnostics-unavailable-state",
                    render(locale, error),
                    theme.warning,
                ));
            }
            DiagnosticsState::Error(error) => {
                body = body.child(status_message(
                    "runtime-diagnostics-error",
                    render(locale, error),
                    theme.danger,
                ));
            }
        }

        div()
            .id("runtime-diagnostics-panel")
            .aria_label(translate(locale, "diag.panelTitle"))
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .rounded(px(if short { 16. } else { 22. }))
            .border_1()
            .border_color(rgb(theme.line))
            .bg(rgb(theme.surface))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.prefer_character_input
                    || event.keystroke.modifiers.number_of_modifiers() != 0
                {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "escape" => {
                        this.close_runtime_diagnostics(window, cx);
                        cx.stop_propagation();
                    }
                    "enter"
                        if !this.diagnostics_close_focus.is_focused(window)
                            && !this.diagnostics_refresh_focus.is_focused(window) =>
                    {
                        this.refresh_runtime_diagnostics(cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .child(
                        div()
                            .id("runtime-diagnostics-title")
                            .role(UiRole::Heading)
                            .aria_level(1)
                            .flex_1()
                            .text_size(px(18.))
                            .font(reading_font().bold())
                            .child(translate(locale, "diag.panelTitle")),
                    )
                    .when_some(refresh, |header, refresh| header.child(refresh))
                    .child(close),
            )
            .child(body)
    }
}

fn append_diagnostics(
    mut body: Stateful<Div>,
    diagnostics: &claw_runtime::RuntimeDiagnostics,
    status: &str,
    status_color: u32,
    theme: Theme,
    locale: Locale,
) -> Stateful<Div> {
    let provider = match diagnostics.provider_available {
        Some(true) => translate(locale, "diag.probedAvailable").to_owned(),
        Some(false) => translate(locale, "diag.probedUnavailable").to_owned(),
        None => translate(locale, "diag.notProbed").to_owned(),
    };
    let memory = if diagnostics.memory_available {
        translate(locale, "diag.available")
    } else {
        translate(locale, "diag.unavailableShort")
    };
    body = body
        .child(row(
            translate(locale, "diag.status"),
            status.to_owned(),
            status_color,
            theme,
        ))
        .child(row(
            translate(locale, "diag.uptime"),
            format_uptime(diagnostics.uptime_seconds, locale),
            theme.text,
            theme,
        ))
        .child(row(
            translate(locale, "diag.memory"),
            memory.to_owned(),
            theme.text,
            theme,
        ))
        .child(row(
            translate(locale, "settings.provider"),
            provider,
            theme.text,
            theme,
        ))
        .child(row(
            translate(locale, "diag.snapshotGeneration"),
            diagnostics.snapshot_generation.to_string(),
            theme.text,
            theme,
        ))
        .child(row(
            translate(locale, "diag.snapshotFingerprint"),
            diagnostics.snapshot_fingerprint.clone(),
            theme.text,
            theme,
        ))
        .child(row(
            translate(locale, "diag.collectedAt"),
            diagnostics.captured_at.clone(),
            theme.text,
            theme,
        ))
        .child(row(
            translate(locale, "diag.requestTokenMetrics"),
            diagnostics
                .metrics
                .as_ref()
                .map(serde_json::Value::to_string)
                .unwrap_or_else(|| translate(locale, "diag.unavailableShort").into()),
            theme.secondary,
            theme,
        ));

    if let Some(storage) = &diagnostics.storage {
        body = body.child(row(
            translate(locale, "diag.storageReserve"),
            translate_args(
                locale,
                "diag.storageReserveValue",
                &[
                    ("bytes", storage.reserved_bytes.to_string()),
                    ("items", storage.reservations.to_string()),
                ],
            ),
            theme.text,
            theme,
        ));
    } else {
        body = body.child(row(
            translate(locale, "diag.storageStatus"),
            translate(locale, "diag.unavailableShort").into(),
            theme.secondary,
            theme,
        ));
    }

    body = body.child(row(
        translate(locale, "diag.logsDropped"),
        diagnostics.log_status.dropped_records.to_string(),
        theme.text,
        theme,
    ));
    if let Some(error) = &diagnostics.log_status.last_error {
        body = body.child(status_message(
            "runtime-diagnostics-log-error",
            translate_args(
                locale,
                "diag.logWriteFailed",
                &[("error", error.to_string())],
            ),
            theme.danger,
        ));
    }

    if let Some(recovery) = &diagnostics.recovery {
        let verified = |ok: bool| {
            if ok {
                translate(locale, "diag.verified")
            } else {
                translate(locale, "diag.unverified")
            }
        };
        let reconciliation = if recovery.reconciliation_required {
            translate(locale, "diag.recoveryNeeded")
        } else {
            translate(locale, "diag.recoveryNotNeeded")
        };
        body = body.child(row(
            translate(locale, "diag.backupCheck"),
            translate_args(
                locale,
                "diag.backupValue",
                &[
                    (
                        "checkpoint",
                        verified(recovery.checkpoint.latest_verified).to_string(),
                    ),
                    (
                        "memory",
                        verified(recovery.memory.latest_verified).to_string(),
                    ),
                    ("recovery", reconciliation.to_string()),
                ],
            ),
            theme.text,
            theme,
        ));
    } else {
        body = body.child(row(
            translate(locale, "diag.recoveryStatus"),
            translate(locale, "diag.unavailableShort").into(),
            theme.secondary,
            theme,
        ));
    }

    if let Some(admission) = diagnostics.admission {
        body = body.child(row(
            translate(locale, "diag.admission"),
            translate_args(
                locale,
                "diag.admissionValue",
                &[
                    ("active", admission.ordinary.active.to_string()),
                    (
                        "activeIdle",
                        admission.ordinary.available_active.to_string(),
                    ),
                    ("waiting", admission.ordinary.waiting.to_string()),
                    (
                        "waitingIdle",
                        admission.ordinary.available_waiting.to_string(),
                    ),
                ],
            ),
            theme.text,
            theme,
        ));
    } else {
        body = body.child(row(
            translate(locale, "diag.admissionStatus"),
            translate(locale, "diag.unavailableShort").into(),
            theme.secondary,
            theme,
        ));
    }

    if diagnostics.issues.is_empty() {
        body = body.child(status_message(
            "runtime-diagnostics-issues-empty",
            translate(locale, "diag.noIssues"),
            theme.secondary,
        ));
    } else {
        body = body.child(
            div()
                .id("runtime-diagnostics-issues")
                .role(UiRole::List)
                .aria_label(translate(locale, "diag.runtimeIssues"))
                .flex()
                .flex_col()
                .gap(px(6.))
                .children(diagnostics.issues.iter().enumerate().map(|(index, issue)| {
                    div()
                        .id(format!("runtime-diagnostics-issue-{index}"))
                        .role(UiRole::ListItem)
                        .min_w_0()
                        .text_color(rgb(theme.warning))
                        .child(issue.clone())
                })),
        );
    }
    body
}

fn health_rows(
    mut body: Stateful<Div>,
    health: &HealthSummary,
    theme: Theme,
    locale: Locale,
) -> Stateful<Div> {
    body = body.child(row(
        translate(locale, "diag.activeTasks"),
        format!("{} / {}", health.active_run_count, health.active),
        theme.text,
        theme,
    ));
    body = body.child(row(
        translate(locale, "diag.admissionCapacity"),
        translate_args(
            locale,
            "diag.capacityValue",
            &[
                ("available", health.available.to_string()),
                ("capacity", health.capacity.to_string()),
            ],
        ),
        theme.text,
        theme,
    ));
    body = body.child(row(
        translate(locale, "diag.agentCount"),
        health.agent_count.to_string(),
        theme.text,
        theme,
    ));
    body = body.child(row(
        translate(locale, "diag.rejectedRequests"),
        health.rejected.to_string(),
        theme.secondary,
        theme,
    ));
    body
}

fn row(label: &str, value: String, color: u32, theme: Theme) -> Div {
    div()
        .flex()
        .items_start()
        .gap(px(8.))
        .min_w_0()
        .rounded(px(10.))
        .border_1()
        .border_color(rgb(theme.line))
        .bg(rgb(theme.sidebar))
        .px_3()
        .py_2()
        .child(
            div()
                .w(px(142.))
                .flex_none()
                .text_color(rgb(theme.secondary))
                .child(label.to_owned()),
        )
        .child(div().min_w_0().text_color(rgb(color)).child(value))
}

fn status_message(id: &'static str, message: impl Into<SharedString>, color: u32) -> Stateful<Div> {
    div()
        .id(id)
        .role(UiRole::Status)
        .min_w_0()
        .text_color(rgb(color))
        .child(message.into())
}

fn format_uptime(seconds: u64, locale: Locale) -> String {
    let hours = seconds / 3_600;
    let minutes = seconds % 3_600 / 60;
    let seconds = seconds % 60;
    if hours > 0 {
        translate_args(
            locale,
            "diag.uptimeHM",
            &[
                ("hours", hours.to_string()),
                ("minutes", minutes.to_string()),
            ],
        )
    } else {
        translate_args(
            locale,
            "diag.uptimeMS",
            &[
                ("minutes", minutes.to_string()),
                ("seconds", seconds.to_string()),
            ],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claw_config::{Config, ProviderConfig};
    use std::path::PathBuf;

    struct FixtureDirectory {
        path: PathBuf,
        expected_parent: PathBuf,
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

    async fn runtime_fixture(name: &str) -> (PathBuf, FixtureDirectory, Arc<GuiRuntime>) {
        let temporary = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.tmp/test");
        std::fs::create_dir_all(&temporary).unwrap();
        let temporary = temporary.canonicalize().unwrap();
        let root = temporary.join(format!("gpui-health-{name}-{}", uuid::Uuid::new_v4()));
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
    async fn health_summary_follows_the_live_projection() {
        let (_temp, _dir, runtime) = runtime_fixture("health").await;
        let health = health_summary(runtime.facade())
            .await
            .expect("health projection reads back");
        assert!(health.agent_count >= 1);
        assert_eq!(health.active_run_count, 0);
        assert!(health.active <= health.capacity);
        assert!(health.available <= health.capacity);

        let sender = connect(runtime, &tokio::runtime::Handle::current());
        let (response, receiver) = tokio::sync::oneshot::channel();
        sender
            .try_send(DiagnosticsRequest { response })
            .expect("diagnostics channel accepts the request");
        match receiver.await.expect("diagnostics response arrives") {
            DiagnosticsResponse::Ready(_, ready) => {
                assert_eq!(ready.agent_count, health.agent_count);
                assert_eq!(ready.active_run_count, 0);
            }
            DiagnosticsResponse::Unavailable(error) => {
                panic!("health unavailable: {error:?}");
            }
        }
    }
}
