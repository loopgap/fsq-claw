//! Read-only workspace projection panel consuming the A9 frozen facade surface.
//!
//! The active root and managed roots are read back from the durable config
//! snapshot. The file tree, git status, and unified diff read surfaces are not
//! wired to a runtime backend yet; their availability is reported by the
//! backend projection (`ProjectionState` + reason) rather than synthesized by
//! this surface.

use super::i18n::{Locale, Notice, render, translate};
use super::theme::{Icon, Theme, icon_button};
use super::*;
use claw_runtime::{WorkspaceCapability, WorkspaceProjection};
use gpui::{Div, FocusHandle, FontWeight, KeyDownEvent, ScrollHandle, Stateful};

pub(super) struct WorkspaceRequest {
    response: tokio::sync::oneshot::Sender<WorkspaceResponse>,
}

pub(super) struct WorkspaceResponse {
    projection: Option<WorkspaceProjection>,
    error: Option<Notice>,
}

pub(super) struct WorkspacePanel {
    previous_focus: Option<FocusHandle>,
    scroll: ScrollHandle,
    projection: Option<WorkspaceProjection>,
    error: Option<Notice>,
}

pub(super) fn connect(
    runtime: Arc<GuiRuntime>,
    handle: &tokio::runtime::Handle,
) -> mpsc::Sender<WorkspaceRequest> {
    let (sender, mut receiver) = mpsc::channel::<WorkspaceRequest>(1);
    handle.spawn(async move {
        while let Some(request) = receiver.recv().await {
            let response = match runtime.ensure_open() {
                Ok(()) => {
                    let envelope = runtime.facade().workspace_projection();
                    WorkspaceResponse {
                        projection: envelope.data,
                        error: envelope.error.map(|error| Notice::Raw(error.message)),
                    }
                }
                Err(error) => WorkspaceResponse {
                    projection: None,
                    error: Some(Notice::Raw(error)),
                },
            };
            let _ = request.response.send(response);
        }
    });
    sender
}

impl NativeChat {
    pub(super) fn workspace_button(&self, theme: Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let locale = self.locale;
        icon_button(
            "workspace-panel",
            translate(locale, "workspace.title"),
            Icon::Tune,
            theme,
        )
        .track_focus(&self.workspace_button_focus)
        .aria_expanded(self.workspace_panel.is_some())
        .on_click(cx.listener(|this, _, window, cx| this.open_workspace(window, cx)))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            if super::view::is_activation_key(event) {
                this.open_workspace(window, cx);
                cx.stop_propagation();
            }
        }))
    }

    pub(super) fn open_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace_panel.is_some() {
            window.focus(&self.workspace_close_focus, cx);
            return;
        }
        let previous_focus = window.focused(cx);
        self.workspace_generation = self.workspace_generation.wrapping_add(1);
        self.workspace_panel = Some(WorkspacePanel {
            previous_focus,
            scroll: ScrollHandle::new(),
            projection: None,
            error: None,
        });
        self.restore_focus(window, cx);
        self.refresh_workspace(cx);
        cx.notify();
    }

    pub(super) fn close_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.workspace_panel.take() else {
            return;
        };
        self.workspace_generation = self.workspace_generation.wrapping_add(1);
        if let Some(focus) = panel.previous_focus {
            window.focus(&focus, cx);
        } else {
            window.focus(&self.workspace_button_focus, cx);
        }
        cx.notify();
    }

    pub(super) fn refresh_workspace(&mut self, cx: &mut Context<Self>) {
        self.workspace_generation = self.workspace_generation.wrapping_add(1);
        let generation = self.workspace_generation;
        let Some(sender) = &self.workspace_queries else {
            if let Some(panel) = &mut self.workspace_panel {
                panel.error = Some(Notice::key("workspace.unavailable"));
            }
            cx.notify();
            return;
        };
        let (response, receiver) = tokio::sync::oneshot::channel();
        match sender.try_send(WorkspaceRequest { response }) {
            Ok(()) => {
                cx.spawn(async move |this, cx| {
                    let result = receiver.await.unwrap_or_else(|_| WorkspaceResponse {
                        projection: None,
                        error: Some(Notice::key("workspace.closed")),
                    });
                    let _ =
                        this.update(cx, |view, cx| view.apply_workspace(generation, result, cx));
                })
                .detach();
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                if let Some(panel) = &mut self.workspace_panel {
                    panel.error = Some(Notice::key("workspace.busy"));
                }
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                if let Some(panel) = &mut self.workspace_panel {
                    panel.error = Some(Notice::key("workspace.closed"));
                }
            }
        }
        cx.notify();
    }

    fn apply_workspace(
        &mut self,
        generation: u64,
        result: WorkspaceResponse,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_panel.is_none() || generation != self.workspace_generation {
            return;
        }
        let Some(panel) = &mut self.workspace_panel else {
            return;
        };
        panel.projection = result.projection;
        panel.error = result.error;
        cx.notify();
    }

    pub(super) fn workspace_panel(
        &self,
        _window: &mut Window,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let locale = self.locale;
        let Some(panel) = &self.workspace_panel else {
            return div()
                .id("workspace-unavailable")
                .role(UiRole::Status)
                .child(translate(locale, "workspace.unavailable"));
        };
        let close = icon_button(
            "close-workspace",
            translate(locale, "view.backToChat"),
            Icon::Back,
            theme,
        )
        .track_focus(&self.workspace_close_focus)
        .on_click(cx.listener(|this, _, window, cx| this.close_workspace(window, cx)))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            if super::view::is_activation_key(event) {
                this.close_workspace(window, cx);
                cx.stop_propagation();
            }
        }));
        let refresh = icon_button(
            "refresh-workspace",
            translate(locale, "diag.refresh"),
            Icon::Sync,
            theme,
        )
        .track_focus(&self.workspace_button_focus)
        .on_click(cx.listener(|this, _, _, cx| this.refresh_workspace(cx)))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
            if super::view::is_activation_key(event) {
                this.refresh_workspace(cx);
                cx.stop_propagation();
            }
        }));

        let mut body = div()
            .id("workspace-content")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap(px(10.))
            .p(px(16.))
            .overflow_y_scroll()
            .track_scroll(&panel.scroll)
            .tab_index(0);

        match (&panel.error, &panel.projection) {
            (Some(error), _) => {
                body = body.child(
                    div()
                        .id("workspace-status")
                        .role(UiRole::Status)
                        .text_color(rgb(theme.warning))
                        .child(render(locale, error)),
                );
            }
            (None, Some(projection)) => {
                body = body.child(active_root_row(locale, theme, &projection.active_root));
                body = body.child(managed_roots_rows(locale, theme, &projection.managed_roots));
                body = body.child(capability_row(
                    locale,
                    theme,
                    translate(locale, "workspace.tree").to_string(),
                    &projection.tree,
                ));
                body = body.child(capability_row(
                    locale,
                    theme,
                    translate(locale, "workspace.gitStatus").to_string(),
                    &projection.git_status,
                ));
                body = body.child(capability_row(
                    locale,
                    theme,
                    translate(locale, "workspace.diff").to_string(),
                    &projection.diff,
                ));
            }
            (None, None) => {
                body = body.child(
                    div()
                        .id("workspace-loading")
                        .role(UiRole::Status)
                        .text_color(rgb(theme.secondary))
                        .child(translate(locale, "diag.loading")),
                );
            }
        }

        div()
            .id("workspace-panel")
            .aria_label(translate(locale, "workspace.title"))
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .rounded(px(22.))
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
                        this.close_workspace(window, cx);
                        cx.stop_propagation();
                    }
                    "enter" if !this.workspace_close_focus.is_focused(window) => {
                        this.refresh_workspace(cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(translate(locale, "workspace.title")),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(refresh)
                            .child(close),
                    ),
            )
            .child(body)
    }
}

fn active_root_row(locale: Locale, theme: Theme, root: &str) -> Stateful<Div> {
    div()
        .id("workspace-active-root")
        .flex()
        .flex_col()
        .gap(px(4.))
        .rounded(px(12.))
        .border_1()
        .border_color(rgb(theme.line))
        .bg(rgb(theme.surface))
        .p(px(10.))
        .child(
            div()
                .text_size(px(12.))
                .text_color(rgb(theme.secondary))
                .child(translate(locale, "settings.workspaceRoot")),
        )
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(root.to_owned()),
        )
}

fn managed_roots_rows(locale: Locale, theme: Theme, roots: &[String]) -> Stateful<Div> {
    let mut row = div()
        .id("workspace-managed-roots")
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            div()
                .text_size(px(12.))
                .text_color(rgb(theme.secondary))
                .child(translate(locale, "settings.managedRoots")),
        );
    if roots.is_empty() {
        row = row.child(
            div()
                .text_size(px(13.))
                .text_color(rgb(theme.secondary))
                .child(translate(locale, "workspace.emptyRoots")),
        );
    } else {
        for root in roots {
            row = row.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(rgb(theme.line))
                    .bg(rgb(theme.surface))
                    .px(px(10.))
                    .py(px(6.))
                    .child(div().text_size(px(13.)).child(root.clone())),
            );
        }
    }
    row
}

fn capability_row(
    locale: Locale,
    theme: Theme,
    label: String,
    capability: &WorkspaceCapability,
) -> Stateful<Div> {
    let badge = state_label(locale, capability.state);
    let reason = capability.reason.clone().unwrap_or_default();
    div()
        .id(format!("workspace-capability-{label}"))
        .flex()
        .flex_col()
        .gap(px(4.))
        .rounded(px(12.))
        .border_1()
        .border_color(rgb(theme.line))
        .bg(rgb(theme.surface))
        .p(px(10.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(label))
                .child(
                    div()
                        .rounded(px(8.))
                        .px(px(8.))
                        .py(px(2.))
                        .bg(rgb(theme.hover))
                        .text_color(rgb(theme.secondary))
                        .text_size(px(12.))
                        .child(badge),
                ),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(rgb(theme.secondary))
                .child(reason),
        )
}

fn state_label(locale: Locale, state: claw_api::ProjectionState) -> String {
    match state {
        claw_api::ProjectionState::Ready => translate(locale, "workspace.available").to_string(),
        claw_api::ProjectionState::Empty => translate(locale, "workspace.empty").to_string(),
        claw_api::ProjectionState::Unavailable => {
            translate(locale, "workspace.unavailable").to_string()
        }
        claw_api::ProjectionState::Error => translate(locale, "workspace.error").to_string(),
        claw_api::ProjectionState::Loading => translate(locale, "workspace.loading").to_string(),
    }
}
