//! Native chat presentation. Commands and run state belong to the window and its session.

use super::i18n::{Locale, render, translate, translate_args};
use super::notes::MessageAction;
use super::session::ContextPreview;
use super::theme::{
    Hint, Icon, READING_WIDTH, TARGET, Theme, app_icon, icon_button, mark, reading_font,
};
use super::*;
use claw_api::PolicyDecision;
use gpui::{
    Div, FocusHandle, FontWeight, KeyDownEvent, ScrollHandle, Stateful, relative, transparent_black,
};
use std::hash::{DefaultHasher, Hash, Hasher};

/// Thread maintenance actions that replace the sidebar thread list while open.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ThreadAction {
    ClearHistory,
    ArchiveThread,
}

fn policy_decision_label(decision: &PolicyDecision, locale: Locale) -> String {
    match decision {
        PolicyDecision::Allow => translate(locale, "view.policyAllow").into(),
        PolicyDecision::Confirm { reason } => translate_args(
            locale,
            "view.policyConfirm",
            &[("reason", reason.to_string())],
        ),
        PolicyDecision::Deny { reason } => {
            translate_args(locale, "view.policyDeny", &[("reason", reason.to_string())])
        }
    }
}

pub(super) struct ThreadActions {
    pub(super) thread_id: String,
    pub(super) title: String,
    pub(super) confirm: Option<ThreadAction>,
    pub(super) pending: Option<(u64, ThreadAction)>,
}

// Reserve room for a line of history and both notices above the action row,
// attachments and a multiline draft. The controls retain their full hit targets.
const SHORT_HEIGHT: f32 = 620.;
const MIN_HEIGHT_WITH_MODEL_ROW: f32 = 360.;

// Reveal a newly focused button once. Redrawing after a wheel event must leave the
// reader's scroll position alone, even while that button still has focus.
fn list_focus(
    id: &str,
    row: usize,
    scroll: &ScrollHandle,
    window: &mut Window,
    cx: &mut App,
    existing_focus: Option<FocusHandle>,
) -> FocusHandle {
    let state = window.use_keyed_state(id.to_owned(), cx, |_, cx| {
        (
            existing_focus.unwrap_or_else(|| cx.focus_handle().tab_stop(true)),
            Cell::new(None),
        )
    });
    let (focus, previous) = state.read(cx);
    let current = focus
        .is_focused(window)
        .then_some((row, window.viewport_size()));
    if previous.replace(current) != current && current.is_some() {
        scroll.scroll_to_item(row);
    }
    focus.clone()
}

fn reading_scroll(
    id: &'static str,
    content: impl Hash,
    window: &mut Window,
    cx: &mut App,
) -> ScrollHandle {
    let mut hash = DefaultHasher::new();
    content.hash(&mut hash);
    window
        .use_keyed_state((id, hash.finish() as usize), cx, |_, _| ScrollHandle::new())
        .read(cx)
        .clone()
}

pub(super) fn scroll_keys(scroll: ScrollHandle) -> impl Fn(&KeyDownEvent, &mut Window, &mut App) {
    move |event, window, cx| {
        if event.keystroke.modifiers.number_of_modifiers() != 0 {
            return;
        }
        let mut offset = scroll.offset();
        let page = (scroll.bounds().size.height - px(22.)).max(px(22.));
        offset.y = match event.keystroke.key.as_str() {
            "up" => offset.y + px(22.),
            "down" => offset.y - px(22.),
            "pageup" => offset.y + page,
            "pagedown" => offset.y - page,
            "home" => px(0.),
            "end" => -scroll.max_offset().y,
            _ => return,
        };
        scroll.set_offset(offset);
        window.refresh();
        cx.stop_propagation();
    }
}

pub(super) fn is_activation_key(event: &KeyDownEvent) -> bool {
    event.keystroke.modifiers.number_of_modifiers() == 0
        && matches!(event.keystroke.key.as_str(), "enter" | "space")
}

fn command_button(
    cx: &mut Context<NativeChat>,
    label: &'static str,
    command: Command,
    theme: Theme,
) -> Stateful<Div> {
    let id = match &command {
        Command::Confirm(run, _)
        | Command::Cancel(run)
        | Command::Ack(run)
        | Command::EditFailed(run, _) => {
            let action = run
                .pending_action
                .as_ref()
                .map(|a| (&a.run_id, &a.action_id));
            format!("{label}:{}:{}:{action:?}", run.run_id, run.sequence)
        }
        Command::RetryOriginal {
            thread_id,
            request_id,
        } => format!("retry:{thread_id}:{request_id}"),
        _ => label.to_owned(),
    };
    let (background, foreground) = match &command {
        Command::Confirm(_, true) | Command::Ack(_) => (theme.accent, theme.on_accent),
        Command::Cancel(_) => (theme.danger, theme.on_danger),
        Command::RetryOriginal { .. } => (theme.warning, theme.on_warning),
        _ => (theme.surface, theme.text),
    };
    let click_command = command.clone();
    div()
        .id(id)
        .role(UiRole::Button)
        .aria_label(label)
        .aria_keyshortcuts("Enter Space")
        .tab_index(0)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .gap_2()
        .min_h(px(TARGET))
        .px_3()
        .rounded(px(14.))
        .border_2()
        .border_color(transparent_black())
        .bg(rgb(background))
        .text_color(rgb(foreground))
        .font_weight(FontWeight::SEMIBOLD)
        .cursor_pointer()
        .hover(|style| style.border_color(rgb(theme.line)))
        .active(|style| style.opacity(0.8))
        .focus(|style| style.border_color(rgb(theme.accent)))
        .when(matches!(command, Command::New), |button| {
            button
                .shadow(theme.elevation(6.))
                .child(Icon::Compose.draw(19., theme.accent))
        })
        .when(matches!(command, Command::Resync), |button| {
            button.child(Icon::Sync.draw(18., theme.accent))
        })
        .child(label)
        .on_click(cx.listener(move |this, _, window, cx| {
            if this.dispatch(click_command.clone(), cx) {
                this.restore_focus(window, cx);
            }
        }))
        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
            if !matches!(event.keystroke.key.as_str(), "enter" | "space")
                || event.keystroke.modifiers.number_of_modifiers() != 0
            {
                return;
            }
            if this.dispatch(command.clone(), cx) {
                this.restore_focus(window, cx);
            }
            cx.stop_propagation();
        }))
}

#[allow(clippy::too_many_arguments)]
fn thread_action_button(
    cx: &mut Context<NativeChat>,
    id: String,
    label: &'static str,
    action: ThreadAction,
    confirm: bool,
    cancel: bool,
    busy: bool,
    theme: Theme,
) -> Stateful<Div> {
    let (background, foreground) = if confirm {
        (theme.danger, theme.on_danger)
    } else {
        (theme.surface, theme.text)
    };
    let press = move |this: &mut NativeChat,
                      event: Option<&KeyDownEvent>,
                      window: &mut Window,
                      cx: &mut Context<NativeChat>| {
        if busy || event.is_some_and(|event| !is_activation_key(event)) {
            return;
        }
        if cancel {
            this.cancel_thread_action(cx);
        } else {
            this.request_thread_action(action, window, cx);
        }
    };
    div()
        .id(id)
        .role(UiRole::Button)
        .aria_label(label)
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
        .when(confirm, |button| button.font_weight(FontWeight::SEMIBOLD))
        .cursor_pointer()
        .hover(|style| style.border_color(rgb(theme.line)))
        .active(|style| style.opacity(0.8))
        .focus(|style| style.border_color(rgb(theme.accent)))
        .when(busy, |button| button.opacity(0.55))
        .child(label)
        .on_click(cx.listener(move |this, _, window, cx| press(this, None, window, cx)))
        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
            let activation = is_activation_key(event);
            press(this, Some(event), window, cx);
            if activation {
                cx.stop_propagation();
            }
        }))
}

fn notice(
    id: &'static str,
    error: String,
    scroll: &ScrollHandle,
    short: bool,
    theme: Theme,
) -> Stateful<Div> {
    div()
        .id(id)
        // The first line must fit inside the scroll port, including its padding.
        .min_h(px(if short { 22. } else { 38. }))
        .max_h(px(104.))
        .overflow_y_scroll()
        .track_scroll(scroll)
        .role(UiRole::Alert)
        .px_3()
        .when(!short, |alert| alert.py_2())
        .rounded(px(12.))
        .bg(rgb(theme.danger))
        .text_color(rgb(theme.on_danger))
        .child(error)
}

fn file_label(label: String, theme: Theme) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(7.))
        .min_w_0()
        .text_size(px(13.))
        .text_color(rgb(theme.secondary))
        .child(Icon::File.draw(17., theme.accent))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_ellipsis_middle()
                .child(label),
        )
}

fn message_row(message: &Message, theme: Theme, compact: bool, short: bool, locale: Locale) -> Div {
    let row = div()
        .w_full()
        .min_w_0()
        .flex_none()
        .text_size(px(18.))
        .line_height(px(26.));
    if message.role == Role::User {
        let (text, parts) = match &message.content {
            MessageContent::User { text, parts } => (text.clone(), parts.as_slice()),
            other => (other.text_projection().into_owned(), &[][..]),
        };
        return row.flex().justify_end().child(
            div()
                .max_w(relative(if compact { 0.94 } else { 0.82 }))
                .min_w_0()
                .flex()
                .flex_col()
                .items_start()
                .rounded(px(20.))
                .bg(rgb(theme.bubble))
                .when(!short, |bubble| bubble.py(px(11.)))
                .px(px(17.))
                .gap_2()
                .when(!text.is_empty(), |bubble| {
                    bubble.child(div().max_w_full().font(reading_font()).child(text))
                })
                .children(parts.iter().enumerate().map(|(index, part)| {
                    file_label(attachments::label(part, index, locale), theme)
                        .max_w_full()
                        .px_2()
                        .py_1()
                        .rounded(px(9.))
                        .bg(rgb(theme.surface))
                })),
        );
    }
    let assistant = message.role == Role::Assistant;
    let title = div()
        .flex()
        .items_center()
        .gap_2()
        .text_size(px(15.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(if assistant {
            theme.text
        } else {
            theme.secondary
        }))
        .when(assistant, |title| {
            title
                .font(reading_font().bold().italic())
                .text_size(px(19.))
                .child(mark(25., theme.accent))
                .child("Claw")
        })
        .when(message.role == Role::Tool, |title| {
            title
                .child(Icon::Tool.draw(18., theme.secondary))
                .child(translate(locale, "view.roleTool"))
        })
        .when(message.role == Role::System, |title| {
            title
                .child(Icon::Info.draw(18., theme.secondary))
                .child(translate(locale, "view.roleSystem"))
        });
    row.when(!assistant, |row| {
        row.border_l_2()
            .border_color(rgb(theme.line))
            .pl_3()
            .text_size(px(14.))
    })
    .child(title)
    .child(
        div()
            .mt(px(7.))
            .when(assistant, |text| text.font(reading_font()))
            .child(message.content.text_projection().into_owned()),
    )
}

impl NativeChat {
    pub(super) fn request_tool_catalog(&mut self, cx: &mut Context<Self>) {
        if self.tool_catalog_requested_at.is_some() || self.session.tool_catalog_loading {
            return;
        }
        self.tool_catalog_request_error = match self.commands.try_send(Command::LoadToolCatalog) {
            Ok(()) => {
                self.tool_catalog_requested_at = Some(self.session.tool_catalog_completed);
                None
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                Some(translate(self.locale, "view.busyPrevious").into())
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                Some(translate(self.locale, "view.runtimeClosed").into())
            }
        };
        cx.notify();
    }

    fn open_tool_catalog(&mut self, compact: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.show_tool_catalog = true;
        self.tool_catalog_returns_to_composer = compact && self.show_threads;
        if compact {
            self.show_threads = false;
        }
        if self.session.tool_catalog.is_none()
            && self.session.tool_catalog_error.is_none()
            && self.tool_catalog_request_error.is_none()
        {
            self.request_tool_catalog(cx);
        }
        window.focus(&self.tool_catalog_close_focus, cx);
        cx.notify();
    }

    fn close_tool_catalog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_tool_catalog = false;
        if std::mem::take(&mut self.tool_catalog_returns_to_composer) {
            window.focus(&self.composer.read(cx).focus_handle(cx), cx);
        } else {
            window.focus(&self.tool_catalog_focus, cx);
        }
        cx.notify();
    }

    fn tool_catalog_button(
        &self,
        compact: bool,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        icon_button(
            "tool-catalog",
            translate(self.locale, "view.toolCatalog"),
            Icon::Tool,
            theme,
        )
        .track_focus(&self.tool_catalog_focus)
        .on_click(cx.listener(move |this, _, window, cx| {
            this.open_tool_catalog(compact, window, cx);
        }))
        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
            if is_activation_key(event) {
                this.open_tool_catalog(compact, window, cx);
                cx.stop_propagation();
            }
        }))
    }

    fn tool_catalog_panel(
        &self,
        window: &mut Window,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let short = window.viewport_size().height < px(SHORT_HEIGHT);
        let locale = self.locale;
        let loading = self.session.tool_catalog_loading || self.tool_catalog_requested_at.is_some();
        let error = self.tool_catalog_request_error.clone().or_else(|| {
            self.session
                .tool_catalog_error
                .as_ref()
                .map(|notice| render(locale, notice))
        });
        let has_error = error.is_some();
        let close = icon_button(
            "close-tool-catalog",
            translate(locale, "view.backToChat"),
            Icon::Back,
            theme,
        )
        .track_focus(&self.tool_catalog_close_focus)
        .on_click(cx.listener(|this, _, window, cx| this.close_tool_catalog(window, cx)))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            if is_activation_key(event) {
                this.close_tool_catalog(window, cx);
                cx.stop_propagation();
            }
        }));
        let refresh = icon_button(
            "retry-tool-catalog",
            translate(locale, "view.refreshTools"),
            Icon::Sync,
            theme,
        )
        .w_auto()
        .px_3()
        .gap_2()
        .child(translate(locale, "view.refresh"))
        .on_click(cx.listener(|this, _, _, cx| this.request_tool_catalog(cx)))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
            if is_activation_key(event) {
                this.request_tool_catalog(cx);
                cx.stop_propagation();
            }
        }));

        let mut list = div()
            .id("tool-catalog-list")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap(px(12.))
            .p(px(if short { 10. } else { 16. }))
            .overflow_y_scroll()
            .track_scroll(&self.tool_catalog_scroll)
            .tab_index(0)
            .aria_label(translate(locale, "view.toolCatalogContent"))
            .focus(|style| style.border_color(rgb(theme.accent)))
            .on_key_down(scroll_keys(self.tool_catalog_scroll.clone()));

        if loading && self.session.tool_catalog.is_none() {
            list = list.child(
                div()
                    .id("tool-catalog-loading")
                    .role(UiRole::Status)
                    .aria_label(translate(locale, "view.toolsLoading"))
                    .text_color(rgb(theme.secondary))
                    .child(translate(locale, "view.toolsLoading")),
            );
        } else if let Some(error) = error {
            list = list.child(
                div()
                    .id("tool-catalog-unavailable")
                    .role(UiRole::Status)
                    .aria_label(translate(locale, "view.toolsUnavailable"))
                    .aria_description(error.clone())
                    .text_color(rgb(theme.on_danger))
                    .child(error),
            );
            if !loading {
                list = list.child(
                    icon_button(
                        "retry-tool-catalog",
                        translate(locale, "view.retryTools"),
                        Icon::Sync,
                        theme,
                    )
                    .w_auto()
                    .px_3()
                    .gap_2()
                    .child(translate(locale, "view.refresh"))
                    .on_click(cx.listener(|this, _, _, cx| this.request_tool_catalog(cx)))
                    .on_key_down(cx.listener(
                        |this, event: &KeyDownEvent, _, cx| {
                            if is_activation_key(event) {
                                this.request_tool_catalog(cx);
                                cx.stop_propagation();
                            }
                        },
                    )),
                );
            }
        } else if let Some(catalog) = &self.session.tool_catalog {
            if loading {
                list = list.child(
                    div()
                        .id("tool-catalog-loading")
                        .role(UiRole::Status)
                        .aria_label(translate(locale, "view.toolsRefreshing"))
                        .text_color(rgb(theme.secondary))
                        .child(translate(locale, "view.toolsRefreshing")),
                );
            }
            if catalog.is_empty() {
                list = list.child(
                    div()
                        .id("tool-catalog-empty")
                        .role(UiRole::Status)
                        .aria_label(translate(locale, "view.toolsEmpty"))
                        .text_color(rgb(theme.secondary))
                        .child(translate(locale, "view.toolsEmpty")),
                );
            } else {
                let mut entries = div()
                    .id("tool-catalog-entries")
                    .role(UiRole::List)
                    .aria_label(translate(locale, "view.availableTools"))
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(px(12.));
                for (index, descriptor) in catalog.iter().enumerate() {
                    let parameters = match serde_json::to_string_pretty(&descriptor.parameters) {
                        Ok(parameters) => parameters,
                        Err(error) => translate_args(
                            locale,
                            "view.schemaUnavailable",
                            &[("error", error.to_string())],
                        ),
                    };
                    let confirmation = if descriptor.requires_confirmation {
                        translate(locale, "view.needsConfirm")
                    } else {
                        translate(locale, "view.noConfirm")
                    };
                    let policy = self
                        .session
                        .tool_policies
                        .as_ref()
                        .and_then(|policies| policies.get(index))
                        .cloned();
                    let policy_label = policy
                        .as_ref()
                        .map(|decision| policy_decision_label(decision, self.locale));
                    entries = entries.child(
                        div()
                            .id(format!("tool-catalog-entry-{}", descriptor.name))
                            .role(UiRole::ListItem)
                            .aria_label(format!(
                                "{} · {} · {}",
                                descriptor.name,
                                translate_args(
                                    locale,
                                    "view.category",
                                    &[("category", descriptor.category.clone())],
                                ),
                                confirmation
                            ))
                            .aria_description(descriptor.description.clone())
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .gap(px(7.))
                            .rounded(px(14.))
                            .border_1()
                            .border_color(rgb(theme.line))
                            .bg(rgb(theme.sidebar))
                            .p(px(if short { 10. } else { 14. }))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(descriptor.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(rgb(theme.secondary))
                                            .child(translate_args(
                                                locale,
                                                "view.category",
                                                &[("category", descriptor.category.clone())],
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(rgb(if descriptor.requires_confirmation {
                                                theme.on_warning
                                            } else {
                                                theme.secondary
                                            }))
                                            .child(confirmation),
                                    )
                                    .when_some(policy_label, |row, label| {
                                        row.child(
                                            div()
                                                .text_size(px(12.))
                                                .text_color(rgb(theme.secondary))
                                                .child(label),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .text_color(rgb(theme.secondary))
                                    .child(descriptor.description.clone()),
                            )
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_size(px(13.))
                                    .child(translate(locale, "view.argSchema")),
                            )
                            .child(
                                div()
                                    .id(format!("tool-catalog-schema-{}", descriptor.name))
                                    .role(UiRole::Group)
                                    .aria_label(translate(locale, "view.argSchema"))
                                    .aria_description(parameters.clone())
                                    .min_w_0()
                                    .text_size(px(12.))
                                    .text_color(rgb(theme.secondary))
                                    .children(
                                        parameters
                                            .lines()
                                            .map(|line| div().flex_none().child(line.to_owned())),
                                    ),
                            )
                            .child({
                                let name = descriptor.name.clone();
                                let toggle_name = name.clone();
                                let open = self
                                    .manual_tool
                                    .as_ref()
                                    .filter(|(existing, _)| existing == &name)
                                    .cloned();
                                let manual = icon_button(
                                    format!("manual-tool-{}", name),
                                    translate(locale, "view.runManualTool"),
                                    Icon::Tune,
                                    theme,
                                )
                                .w_auto()
                                .flex_none()
                                .px_3()
                                .child(if open.is_some() {
                                    translate(locale, "view.collapse")
                                } else {
                                    translate(locale, "view.manualRun")
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_manual_tool(toggle_name.clone(), cx);
                                }));
                                let mut row = div().flex().flex_wrap().items_center().gap_2();
                                row = row.child(manual);
                                if let Some((_, input)) = open {
                                    row = row.child(
                                        div()
                                            .flex()
                                            .flex_1()
                                            .flex_wrap()
                                            .items_center()
                                            .gap_2()
                                            .min_w_0()
                                            .child(input.clone())
                                            .child(
                                                icon_button(
                                                    format!("manual-tool-run-{}", name),
                                                    translate(locale, "view.executeTool"),
                                                    Icon::Enter,
                                                    theme,
                                                )
                                                .w_auto()
                                                .flex_none()
                                                .px_3()
                                                .child(translate(locale, "view.execute"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.submit_manual_tool(cx);
                                                })),
                                            )
                                            .child(
                                                icon_button(
                                                    format!("manual-tool-cancel-{}", name),
                                                    translate(locale, "view.cancelManual"),
                                                    Icon::Close,
                                                    theme,
                                                )
                                                .w_auto()
                                                .flex_none()
                                                .px_3()
                                                .child(translate(locale, "view.cancel"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.close_manual_tool(cx);
                                                })),
                                            ),
                                    );
                                }
                                row
                            }),
                    );
                }
                list = list.child(entries);
            }
        }

        div()
            .id("tool-catalog-panel")
            .aria_label(translate(locale, "view.toolCatalog"))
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
                if event.keystroke.key.as_str() == "escape"
                    && event.keystroke.modifiers.number_of_modifiers() == 0
                {
                    this.close_tool_catalog(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .min_h(px(TARGET + 8.))
                    .px(px(if short { 10. } else { 16. }))
                    .child(
                        div()
                            .id("tool-catalog-title")
                            .role(UiRole::Heading)
                            .aria_level(1)
                            .flex_1()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(18.))
                            .child(translate(locale, "view.toolCatalog")),
                    )
                    .when(!loading && !has_error, |header| header.child(refresh))
                    .child(close),
            )
            .child(list)
    }

    fn search_button(&self, theme: Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let shortcut = if cfg!(target_os = "macos") {
            "⌘ K"
        } else {
            "Ctrl + K"
        };
        icon_button(
            "search-threads",
            translate_args(
                self.locale,
                "view.searchSession",
                &[("shortcut", shortcut.to_string())],
            ),
            Icon::Search,
            theme,
        )
        .track_focus(&self.search_focus)
        .aria_keyshortcuts(if cfg!(target_os = "macos") {
            "Meta+K"
        } else {
            "Control+K"
        })
        .on_click(cx.listener(|this, _, window, cx| {
            if this.tag_editor.is_none() {
                this.open_search(window, cx);
            }
        }))
    }

    fn memory_search_button(&self, theme: Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        icon_button(
            "memory-search",
            translate(self.locale, "view.searchMemory"),
            Icon::Search,
            theme,
        )
        .track_focus(&self.memory_search_button_focus)
        .aria_expanded(self.memory_search.is_some())
        .on_click(cx.listener(|this, _, window, cx| {
            this.open_memory_search(window, cx);
        }))
    }

    fn toggle_button(&self, compact: bool, theme: Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let label = if compact {
            if self.show_threads {
                translate(self.locale, "view.backToChat")
            } else {
                translate(self.locale, "view.sessionList")
            }
        } else if self.sidebar_collapsed {
            translate(self.locale, "view.expandSidebar")
        } else {
            translate(self.locale, "view.collapseSidebar")
        };
        let icon = if compact {
            if self.show_threads {
                Icon::Back
            } else {
                Icon::Sidebar
            }
        } else {
            Icon::Sidebar
        };
        let expanded = if compact {
            self.show_threads
        } else {
            !self.sidebar_collapsed
        };
        icon_button("toggle-sidebar", label, icon, theme)
            .track_focus(&self.sidebar_focus)
            .aria_expanded(expanded)
            .on_click(cx.listener(move |this, _, window, cx| {
                if compact {
                    this.show_threads = !this.show_threads;
                    this.restore_focus(window, cx);
                } else {
                    this.sidebar_collapsed = !this.sidebar_collapsed;
                    window.focus(&this.sidebar_focus, cx);
                }
                cx.notify();
            }))
    }

    fn thread_row(
        &self,
        thread: &claw_runtime::SessionSummary,
        row: usize,
        window: &mut Window,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = thread.id.clone();
        let button_id = format!("thread-{id}");
        let scroll = self
            .search
            .as_ref()
            .map_or(&self.threads, |search| &search.scroll);
        let focus = list_focus(&button_id, row, scroll, window, cx, None);
        let selected = id == self.session.thread_id;
        let highlighted = self.search.as_ref().is_some_and(|search| {
            search.selected == Some(row)
                && search.input.read(cx).focus_handle(cx).is_focused(window)
        });
        let icon = if self.search.is_some() && thread.pinned {
            Icon::Pin
        } else {
            Icon::Chat
        };
        let icon_color = if selected || highlighted {
            theme.accent
        } else {
            theme.secondary
        };
        let mut details = translate_args(
            self.locale,
            "view.messageCount",
            &[("count", thread.message_count.to_string())],
        );
        if self.search.is_some() && selected {
            details.push_str(" · ");
            details.push_str(translate(self.locale, "view.currentSession"));
        }
        for tag in &thread.tags {
            details.push_str(" · ");
            details.push_str(tag);
        }
        let hint = SharedString::from(format!("{}\n{details}", thread.name));
        let metadata =
            self.search.is_none() && selected && self.idle() && self.session.thread_error.is_none();
        div()
            .flex()
            .flex_none()
            .w_full()
            .min_w_0()
            .items_center()
            .rounded(px(14.))
            .when(selected && self.search.is_none(), |row| {
                row.bg(rgb(theme.surface)).shadow(theme.elevation(6.))
            })
            .child(
                div()
                    .id(button_id)
                    .track_focus(&focus)
                    .role(UiRole::Button)
                    .aria_label(translate_args(
                        self.locale,
                        "view.selectSession",
                        &[("name", thread.name.clone())],
                    ))
                    .aria_description(details.clone())
                    .aria_selected(if self.search.is_some() {
                        highlighted
                    } else {
                        selected
                    })
                    .tooltip(move |_, cx| cx.new(|_| Hint(hint.clone())).into())
                    .min_h(px(TARGET))
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .pl(px(10.))
                    .pr(px(4.))
                    .py(px(9.))
                    .rounded(px(14.))
                    .border_2()
                    .border_color(transparent_black())
                    .when(highlighted, |button| button.bg(rgb(theme.surface)))
                    .when(!selected || self.search.is_some(), |button| {
                        button.hover(|style| style.bg(rgb(theme.hover)))
                    })
                    .focus(|style| style.border_color(rgb(theme.accent)))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_thread(&id, window, cx);
                    }))
                    .child(div().pt(px(2.)).child(icon.draw(17., icon_color)))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .truncate()
                                    .when(selected || highlighted, |title| {
                                        title.font_weight(FontWeight::SEMIBOLD)
                                    })
                                    .child(thread.name.clone()),
                            )
                            .child(
                                div()
                                    .mt(px(3.))
                                    .truncate()
                                    .text_size(px(12.))
                                    .line_height(px(18.))
                                    .text_color(rgb(theme.secondary))
                                    .child(details),
                            ),
                    )
                    .when(highlighted, |button| {
                        button.child(
                            div()
                                .self_center()
                                .pr_2()
                                .child(Icon::Enter.draw(17., theme.accent)),
                        )
                    }),
            )
            .when(metadata, |container| {
                let icon = if thread.pinned {
                    Icon::Unpin
                } else {
                    Icon::Pin
                };
                let label = if thread.pinned {
                    translate(self.locale, "view.unpin")
                } else {
                    translate(self.locale, "view.pin")
                };
                let command = Command::TogglePin {
                    thread_id: thread.id.clone(),
                    pinned: thread.pinned,
                };
                let id = format!("pin-{}-{}", thread.id, thread.pinned);
                let focus = list_focus(&id, row, &self.threads, window, cx, None);
                let tag_focus = list_focus(
                    "add-thread-tag",
                    row,
                    &self.threads,
                    window,
                    cx,
                    Some(self.tag_button_focus.clone()),
                );
                let thread_id = thread.id.clone();
                let click_thread_id = thread_id.clone();
                let manage_thread_id = thread.id.clone();
                let click_manage_thread_id = manage_thread_id.clone();
                let manage_focus = list_focus(
                    &format!("manage-{}", thread.id),
                    row,
                    &self.threads,
                    window,
                    cx,
                    None,
                );
                container
                    .child(
                        icon_button(id, label, icon, theme)
                            .track_focus(&focus)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if this.dispatch(command.clone(), cx) {
                                    this.restore_focus(window, cx);
                                }
                            })),
                    )
                    .child(
                        div()
                            .id("add-thread-tag")
                            .tab_index(0)
                            .track_focus(&tag_focus)
                            .role(UiRole::Button)
                            .aria_label(translate(self.locale, "view.addTag"))
                            .aria_keyshortcuts("Enter Space")
                            .min_h(px(TARGET))
                            .min_w(px(TARGET))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .px_2()
                            .rounded(px(12.))
                            .border_2()
                            .border_color(transparent_black())
                            .text_size(px(12.))
                            .text_color(rgb(theme.accent))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(theme.hover)))
                            .active(|style| style.bg(rgb(theme.selection)))
                            .focus(|style| style.border_color(rgb(theme.accent)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_tag(&click_thread_id, window, cx);
                            }))
                            .on_key_down(cx.listener(
                                move |this, event: &KeyDownEvent, window, cx| {
                                    if matches!(event.keystroke.key.as_str(), "enter" | "space")
                                        && event.keystroke.modifiers.number_of_modifiers() == 0
                                    {
                                        this.open_tag(&thread_id, window, cx);
                                        cx.stop_propagation();
                                    }
                                },
                            ))
                            .child(translate(self.locale, "view.tag")),
                    )
                    .child(
                        icon_button(
                            format!("manage-{}", thread.id),
                            translate(self.locale, "view.manageSession"),
                            Icon::Trash,
                            theme,
                        )
                        .track_focus(&manage_focus)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_thread_actions(&click_manage_thread_id, window, cx);
                        }))
                        .on_key_down(cx.listener(
                            move |this, event: &KeyDownEvent, window, cx| {
                                if is_activation_key(event) {
                                    this.open_thread_actions(&manage_thread_id, window, cx);
                                    cx.stop_propagation();
                                }
                            },
                        )),
                    )
            })
    }

    pub(super) fn open_thread_actions(
        &mut self,
        thread_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.idle()
            || self.search.is_some()
            || self.session.thread_error.is_some()
            || thread_id != self.session.thread_id
            || !self
                .session
                .threads
                .iter()
                .any(|thread| thread.id == thread_id)
            || self.composer.read(cx).composing()
            || self
                .notes
                .editor(&self.session)
                .is_some_and(|input| input.read(cx).composing())
        {
            self.restore_focus(window, cx);
            return;
        }
        let title = self
            .session
            .threads
            .iter()
            .find(|thread| thread.id == thread_id)
            .map_or_else(String::new, |thread| thread.name.clone());
        self.thread_actions = Some(ThreadActions {
            thread_id: thread_id.to_owned(),
            title,
            confirm: None,
            pending: None,
        });
        self.show_threads = true;
        self.restore_focus(window, cx);
        cx.notify();
    }

    fn close_thread_actions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.thread_actions.is_none() {
            return;
        }
        self.thread_actions = None;
        self.restore_focus(window, cx);
        cx.notify();
    }

    fn close_threads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.show_threads {
            return;
        }
        self.show_threads = false;
        self.restore_focus(window, cx);
        cx.notify();
    }

    fn threads_keys(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.prefer_character_input || event.keystroke.modifiers.number_of_modifiers() != 0 {
            return;
        }
        if event.keystroke.key.as_str() == "escape" {
            self.close_threads(window, cx);
            cx.stop_propagation();
        }
    }

    fn cancel_thread_action(&mut self, cx: &mut Context<Self>) {
        if let Some(actions) = &mut self.thread_actions {
            actions.confirm = None;
        }
        cx.notify();
    }

    fn request_thread_action(
        &mut self,
        action: ThreadAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The first press arms the action; the second press against the same
        // thread and an idle session submits it once.
        if !self.idle()
            || self.session.thread_error.is_some()
            || !matches!(
                &self.thread_actions,
                Some(actions) if actions.thread_id == self.session.thread_id
            )
        {
            self.restore_focus(window, cx);
            return;
        }
        let confirmed = self
            .thread_actions
            .as_ref()
            .is_some_and(|actions| actions.confirm == Some(action));
        if !confirmed {
            if let Some(actions) = &mut self.thread_actions {
                actions.confirm = Some(action);
            }
            cx.notify();
            return;
        }
        let Some(thread_id) = self
            .thread_actions
            .as_ref()
            .map(|actions| actions.thread_id.clone())
        else {
            return;
        };
        let command = match action {
            ThreadAction::ClearHistory => Command::ClearHistory { thread_id },
            ThreadAction::ArchiveThread => Command::ArchiveThread { thread_id },
        };
        if self.dispatch(command, cx) {
            if let Some(actions) = &mut self.thread_actions {
                actions.confirm = None;
                actions.pending = Some((self.session.completed, action));
            }
            self.restore_focus(window, cx);
        }
    }

    fn thread_action_keys(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.prefer_character_input || event.keystroke.modifiers.number_of_modifiers() != 0 {
            return;
        }
        if event.keystroke.key.as_str() == "escape" {
            self.close_thread_actions(window, cx);
            cx.stop_propagation();
        }
    }

    fn thread_actions_panel(
        &self,
        actions: &ThreadActions,
        window: &mut Window,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let short = window.viewport_size().height < px(SHORT_HEIGHT);
        let stale = self.session.thread_error.is_some();
        let busy = stale || self.dispatched_at.is_some() || self.session.busy;
        let mut body = div()
            .id("thread-actions-body")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .overflow_y_scroll();
        if let Some(error) = self
            .session
            .thread_error
            .as_ref()
            .or(self.local_error.as_ref())
            .map(|notice| render(self.locale, notice))
        {
            let scroll = reading_scroll("thread-actions-error", &error, window, cx);
            body = body
                .child(notice("thread-actions-error", error, &scroll, short, theme))
                .on_key_down(scroll_keys(scroll));
        }
        if stale {
            // Metadata actions stay blocked until the projection is refreshed.
            body = body.child(command_button(
                cx,
                translate(self.locale, "view.syncStatus"),
                Command::Resync,
                theme,
            ));
        }
        for (action, name, heading, description, request_label, confirm_label) in [
            (
                ThreadAction::ClearHistory,
                "clear",
                translate(self.locale, "view.clearHistory"),
                translate(self.locale, "view.clearHistoryNote"),
                translate(self.locale, "view.clear"),
                translate(self.locale, "view.confirmClear"),
            ),
            (
                ThreadAction::ArchiveThread,
                "archive",
                translate(self.locale, "view.archiveSession"),
                translate(self.locale, "view.archiveNote"),
                translate(self.locale, "view.archive"),
                translate(self.locale, "view.confirmArchive"),
            ),
        ] {
            let armed = actions.confirm == Some(action);
            let mut controls = div().flex().flex_none().gap_2().child(thread_action_button(
                cx,
                format!("thread-action-{name}"),
                if armed { confirm_label } else { request_label },
                action,
                armed,
                false,
                busy,
                theme,
            ));
            if armed {
                controls = controls.child(thread_action_button(
                    cx,
                    format!("thread-action-{name}-cancel"),
                    translate(self.locale, "view.cancel"),
                    action,
                    false,
                    true,
                    busy,
                    theme,
                ));
            }
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .rounded(px(14.))
                    .bg(rgb(theme.surface))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(heading))
                    .child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(18.))
                            .text_color(rgb(theme.secondary))
                            .child(description),
                    )
                    .child(div().pt_1().child(controls)),
            );
        }
        div()
            .id("thread-actions-panel")
            .track_focus(&self.thread_action_focus)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .px(px(5.))
            .gap_2()
            .capture_key_down(cx.listener(Self::thread_action_keys))
            .child(
                div()
                    .flex_none()
                    .min_h(px(TARGET))
                    .min_w_0()
                    .px_2()
                    .child(
                        div()
                            .id("thread-actions-heading")
                            .role(UiRole::Heading)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(translate(self.locale, "view.manageSession")),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(rgb(theme.secondary))
                            .child(actions.title.clone()),
                    ),
            )
            .child(body)
            .child(
                div().flex().flex_none().gap_2().child(
                    icon_button(
                        "close-thread-actions",
                        translate(self.locale, "view.backToChat"),
                        Icon::Back,
                        theme,
                    )
                    .w_auto()
                    .px_3()
                    .gap_2()
                    .on_click(
                        cx.listener(|this, _, window, cx| this.close_thread_actions(window, cx)),
                    )
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        if is_activation_key(event) {
                            this.close_thread_actions(window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .child(translate(self.locale, "view.back")),
                ),
            )
    }

    fn tag_panel(
        &self,
        input: &Entity<Composer>,
        window: &mut Window,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let focused = input.read(cx).focus_handle(cx).is_focused(window);
        let short = window.viewport_size().height < px(SHORT_HEIGHT);
        let can_add = self.idle() && input.read(cx).can_submit();
        let primary = if self.session.thread_error.is_some() {
            command_button(
                cx,
                translate(self.locale, "view.syncStatus"),
                Command::Resync,
                theme,
            )
            .into_any_element()
        } else if can_add {
            icon_button(
                "submit-thread-tag",
                translate(self.locale, "view.add"),
                Icon::Check,
                theme,
            )
            .w_auto()
            .flex_1()
            .gap_2()
            .px_3()
            .bg(rgb(theme.surface))
            .text_color(rgb(theme.accent))
            .on_click(cx.listener(|this, _, _, cx| this.submit_tag(cx)))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space")
                    && event.keystroke.modifiers.number_of_modifiers() == 0
                {
                    this.submit_tag(cx);
                    cx.stop_propagation();
                }
            }))
            .child(translate(self.locale, "view.add"))
            .into_any_element()
        } else {
            div()
                .id("thread-tag-status")
                .role(UiRole::Status)
                .flex_1()
                .min_h(px(TARGET))
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgb(theme.secondary))
                .child(if self.pending_tag.is_some() {
                    translate(self.locale, "view.addingTag")
                } else {
                    translate(self.locale, "view.addTagPrompt")
                })
                .into_any_element()
        };
        let mut body = div()
            .id("thread-tag-form")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .overflow_y_scroll()
            .child(
                div()
                    .flex_none()
                    .min_w_0()
                    .rounded(px(14.))
                    .border_2()
                    .border_color(rgb(if focused { theme.accent } else { theme.line }))
                    .bg(rgb(theme.surface))
                    .px_2()
                    .flex()
                    .child(input.clone()),
            );
        if !short {
            body = body.child(
                div()
                    .px_2()
                    .text_size(px(13.))
                    .text_color(rgb(theme.secondary))
                    .child(translate(self.locale, "view.tagHint")),
            );
        }
        if let Some(error) = self
            .session
            .thread_error
            .as_ref()
            .or(self.local_error.as_ref())
            .map(|notice| render(self.locale, notice))
        {
            let scroll = reading_scroll("tag-error", &error, window, cx);
            body = body
                .child(notice("tag-error", error, &scroll, short, theme))
                .on_key_down(scroll_keys(scroll));
        }
        let title = self
            .session
            .threads
            .iter()
            .find(|thread| thread.id == self.session.thread_id)
            .map(|thread| thread.name.clone())
            .unwrap_or_default();
        div()
            .id("thread-tag-panel")
            .track_focus(&self.tag_form_focus)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .px(px(5.))
            .gap_2()
            .capture_key_down(cx.listener(Self::tag_keys))
            .child(
                div()
                    .flex_none()
                    .min_h(px(TARGET))
                    .min_w_0()
                    .px_2()
                    .child(
                        div()
                            .id("thread-tag-heading")
                            .role(UiRole::Heading)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(translate(self.locale, "view.addTag")),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(rgb(theme.secondary))
                            .child(title),
                    ),
            )
            .child(body)
            .child(
                div().flex().flex_none().gap_2().child(primary).child(
                    icon_button(
                        "cancel-thread-tag",
                        translate(self.locale, "view.cancel"),
                        Icon::Close,
                        theme,
                    )
                    .w_auto()
                    .px_3()
                    .gap_2()
                    .on_click(cx.listener(|this, _, window, cx| this.close_tag(window, cx)))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space")
                            && event.keystroke.modifiers.number_of_modifiers() == 0
                        {
                            this.close_tag(window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .child(translate(self.locale, "view.cancel")),
                ),
            )
    }

    fn sidebar(
        &self,
        compact: bool,
        error: Option<String>,
        window: &mut Window,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let short = window.viewport_size().height < px(SHORT_HEIGHT);
        let panel = div()
            .flex()
            .flex_col()
            .flex_none()
            .h_full()
            .min_h_0()
            .when(compact, |panel| panel.w_full())
            .when(!compact, |panel| {
                panel
                    .w(px(276.))
                    .rounded(px(22.))
                    .border_1()
                    .border_color(rgb(theme.line))
            })
            .bg(rgb(theme.sidebar))
            .p(px(8.))
            .gap(px(if short { 4. } else { 8. }));
        let mut list = div()
            .id("threads")
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(68.))
            .px(px(5.))
            .pb_2()
            .gap(px(3.))
            .overflow_y_scroll();
        if let Some(search) = &self.search {
            let input = search.input.read(cx);
            let focused = input.focus_handle(cx).is_focused(window);
            let status = self.search_status();
            list = list.track_scroll(&search.scroll);
            if let Some(status) = status {
                list = list.child(
                    div()
                        .id("search-status")
                        .role(UiRole::Status)
                        .p_3()
                        .text_color(rgb(theme.secondary))
                        .child(status),
                );
            } else {
                for (row, &index) in search.rows.iter().enumerate() {
                    list = list.child(self.thread_row(
                        &self.session.threads[index],
                        row,
                        window,
                        theme,
                        cx,
                    ));
                }
            }
            return panel
                .capture_key_down(cx.listener(Self::search_keys))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_1()
                        .child(
                            div()
                                .flex_1()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(translate(self.locale, "view.searchHeader")),
                        )
                        .when(status.is_none(), |title| {
                            title.child(
                                div()
                                    .id("match-count")
                                    .role(UiRole::Status)
                                    .text_size(px(13.))
                                    .text_color(rgb(theme.secondary))
                                    .child(translate_args(
                                        self.locale,
                                        "view.searchResults",
                                        &[("count", search.rows.len().to_string())],
                                    )),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .min_w_0()
                        .mx(px(5.))
                        .pl_3()
                        .rounded(px(14.))
                        .border_2()
                        .border_color(rgb(if focused { theme.accent } else { theme.line }))
                        .bg(rgb(theme.surface))
                        .child(div().pr_1().child(Icon::Search.draw(18., theme.secondary)))
                        .child(search.input.clone())
                        .child(
                            icon_button(
                                "close-search",
                                translate(self.locale, "view.closeSearch"),
                                Icon::Close,
                                theme,
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| this.close_search(window, cx)),
                            ),
                        ),
                )
                .child(list)
                .when(!short && status.is_none(), |panel| {
                    panel.child(
                        div()
                            .px_3()
                            .py_1()
                            .text_size(px(12.))
                            .text_color(rgb(theme.secondary))
                            .child(translate(self.locale, "view.searchKeys")),
                    )
                });
        }
        if let Some((_, input)) = &self.tag_editor {
            return panel.child(self.tag_panel(input, window, theme, cx));
        }
        if let Some(actions) = &self.thread_actions {
            return panel.child(self.thread_actions_panel(actions, window, theme, cx));
        }
        list = list.track_scroll(&self.threads);
        let mut group = None;
        let mut headings = 0;
        for (index, thread) in self.session.threads.iter().enumerate() {
            if group != Some(thread.pinned) {
                group = Some(thread.pinned);
                headings += 1;
                list = list.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .pl_3()
                        .pt_3()
                        .pb_1()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(theme.secondary))
                        .when(thread.pinned, |title| {
                            title.child(Icon::Pin.draw(15., theme.secondary))
                        })
                        .child(if thread.pinned {
                            translate(self.locale, "view.pin")
                        } else {
                            translate(self.locale, "view.recentSessions")
                        }),
                );
            }
            list = list.child(self.thread_row(thread, index + headings, window, theme, cx));
        }
        if group.is_none() && error.is_none() {
            list = list.child(div().p_3().text_color(rgb(theme.secondary)).child(
                if self.session.busy {
                    translate(self.locale, "view.sessionsLoading")
                } else {
                    translate(self.locale, "view.noSessions")
                },
            ));
        }
        let toggle = self.toggle_button(compact, theme, cx);
        let brand = div()
            .flex()
            .flex_1()
            .items_center()
            .gap(px(10.))
            .child(app_icon(33.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .font(reading_font().bold())
                    .text_size(px(23.))
                    .line_height(px(28.))
                    .child("FSQ")
                    .child(div().italic().text_color(rgb(theme.accent)).child("Claw")),
            );
        panel
            .when(compact, |panel| {
                panel.capture_key_down(cx.listener(Self::threads_keys))
            })
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .h(px(if short { TARGET } else { 54. }))
                    .px(px(8.))
                    .children(if compact {
                        vec![toggle.into_any_element(), brand.into_any_element()]
                    } else {
                        vec![brand.into_any_element(), toggle.into_any_element()]
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap_2()
                    .px(px(5.))
                    .child(
                        command_button(
                            cx,
                            translate(self.locale, "view.newSession"),
                            Command::New,
                            theme,
                        )
                        .flex_1(),
                    )
                    .when(compact, |actions| {
                        actions.child(self.tool_catalog_button(compact, theme, cx))
                    })
                    .child(self.search_button(theme, cx)),
            )
            .when_some(error, |panel, error| {
                let scroll = reading_scroll(
                    "thread-error",
                    (&self.session.thread_id, &error),
                    window,
                    cx,
                );
                panel
                    .child(notice("thread-error", error, &scroll, short, theme))
                    .on_key_down(scroll_keys(scroll))
            })
            .when(compact && self.needs_sync(), |panel| {
                panel.child(command_button(
                    cx,
                    translate(self.locale, "view.syncStatus"),
                    Command::Resync,
                    theme,
                ))
            })
            .child(list)
    }

    fn status(&self, theme: Theme) -> (&'static str, u32) {
        if self.session.busy || self.dispatched_at.is_some() {
            return (translate(self.locale, "view.syncing"), theme.secondary);
        }
        if self.session.uncertain {
            return (
                translate(self.locale, "view.resultPending"),
                theme.on_warning,
            );
        }
        if let Some(snapshot) = &self.session.snapshot {
            return match snapshot.state {
                RunLifecycleState::Accepted => {
                    (translate(self.locale, "view.requestAccepted"), theme.accent)
                }
                RunLifecycleState::Running => {
                    (translate(self.locale, "view.running"), theme.accent)
                }
                RunLifecycleState::WaitingConfirmation => (
                    translate(self.locale, "view.waitingConfirm"),
                    theme.on_warning,
                ),
                RunLifecycleState::RecoveryRequired => (
                    translate(self.locale, "view.recoveryNeeded"),
                    theme.on_warning,
                ),
                RunLifecycleState::Cancelling => {
                    (translate(self.locale, "view.cancelling"), theme.secondary)
                }
                RunLifecycleState::Cancelled => {
                    (translate(self.locale, "view.cancelled"), theme.secondary)
                }
                RunLifecycleState::CompletedPendingAck => {
                    (translate(self.locale, "view.waitingAck"), theme.accent)
                }
                RunLifecycleState::Completed => {
                    (translate(self.locale, "view.completed"), theme.online)
                }
                RunLifecycleState::Failed => {
                    (translate(self.locale, "view.failed"), theme.on_danger)
                }
            };
        }
        if self.session.thread_id.is_empty() {
            (
                translate(self.locale, "view.selectSessionPrompt"),
                theme.secondary,
            )
        } else {
            (translate(self.locale, "view.ready"), theme.online)
        }
    }

    fn needs_sync(&self) -> bool {
        self.session.uncertain || self.session.thread_error.is_some()
    }

    pub(super) fn idle(&self) -> bool {
        self.dispatched_at.is_none()
            && !self.session.busy
            && !self.session.uncertain
            && !self.preparing
    }

    fn header(&self, compact: bool, window: &Window, theme: Theme, cx: &mut Context<Self>) -> Div {
        let short = window.viewport_size().height < px(SHORT_HEIGHT);
        let (status, tint) = self.status(theme);
        let title = self
            .session
            .threads
            .iter()
            .find(|thread| thread.id == self.session.thread_id)
            .map_or_else(|| WINDOW_TITLE.to_owned(), |thread| thread.name.clone());
        let header_details = window.viewport_size().height < px(MIN_HEIGHT_WITH_MODEL_ROW);
        let model = header_details.then(|| self.model_label());
        let hint = model
            .as_ref()
            .map_or_else(|| title.clone(), |label| format!("{title}\n{label}"));
        div()
            .flex()
            .items_center()
            .flex_none()
            .gap_2()
            .min_w_0()
            .when(!short, |header| header.py(px(6.)))
            .px(px(if compact { 10. } else { 24. }))
            .min_h(px(if short { TARGET } else { 62. }))
            .when(
                self.search.is_none() && (compact || self.sidebar_collapsed),
                |header| header.child(self.toggle_button(compact, theme, cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .id("thread-title")
                            .role(UiRole::Heading)
                            .aria_level(1)
                            .aria_label(title.clone())
                            .when_some(model, |heading, label| heading.aria_description(label))
                            .truncate()
                            .font(reading_font().bold())
                            .text_size(px(if compact { 18. } else { 21. }))
                            .child(title)
                            .tooltip(move |_, cx| cx.new(|_| Hint(hint.clone().into())).into()),
                    )
                    .when(
                        header_details && !self.session.thread_id.is_empty(),
                        |column| column.child(self.context_info(theme)),
                    ),
            )
            .when(
                self.search.is_none() && (self.sidebar_collapsed || compact && !self.needs_sync()),
                |header| header.child(self.search_button(theme, cx)),
            )
            .child(self.tool_catalog_button(compact, theme, cx))
            .child(self.memory_search_button(theme, cx))
            .child(self.diagnostics_button(theme, cx))
            .child(self.agents_button(theme, cx))
            .child(self.workspace_button(theme, cx))
            .child(self.settings_button(theme, cx))
            .child(
                div()
                    .id("run-status")
                    .role(UiRole::Status)
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(7.))
                    .text_color(rgb(theme.secondary))
                    .text_size(px(13.))
                    .child(div().size(px(7.)).rounded_full().bg(rgb(tint)))
                    .child(status),
            )
            .when(self.needs_sync(), |header| {
                header.child(command_button(
                    cx,
                    translate(self.locale, "view.syncStatus"),
                    Command::Resync,
                    theme,
                ))
            })
    }

    pub(super) fn reveal_message_actions(&self, index: usize) {
        self.history.scroll_to_item(index * 2 + 1);
    }

    fn message_actions(
        &self,
        index: usize,
        window: &mut Window,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let saved = self.notes.text(&self.session, index).is_some();
        let mut button = |label: &'static str, icon, action| {
            let thread = self.session.thread_id.clone();
            let id = format!("message-{thread}-{index}-{label}");
            let focus = list_focus(&id, index * 2 + 1, &self.history, window, cx, None);
            let messages = Arc::clone(&self.session.messages);
            icon_button(id, label, icon, theme)
                .aria_description(translate_args(
                    self.locale,
                    "view.messageIndex",
                    &[("index", (index + 1).to_string())],
                ))
                .track_focus(&focus)
                .on_click(cx.listener(move |this, _, window, cx| {
                    if thread == this.session.thread_id
                        && Arc::ptr_eq(&messages, &this.session.messages)
                    {
                        this.message_action(index, action, window, cx);
                    }
                }))
        };
        let edit = if saved {
            translate(self.locale, "view.editNote")
        } else {
            translate(self.locale, "view.addNote")
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .when(self.session.messages[index].role == Role::User, |row| {
                row.justify_end()
            })
            .child(button(
                translate(self.locale, "view.quoteMessage"),
                Icon::Quote,
                MessageAction::Quote,
            ))
            .child(button(edit, Icon::Note, MessageAction::Edit))
            .when(saved, |row| {
                row.child(
                    button(
                        translate(self.locale, "view.quoteWithNote"),
                        Icon::Quote,
                        MessageAction::QuoteWithNote,
                    )
                    .w_auto()
                    .px_2()
                    .gap_1()
                    .text_size(px(13.))
                    .child(translate(self.locale, "view.quoteWithNote")),
                )
                .child(button(
                    translate(self.locale, "view.deleteNote"),
                    Icon::Trash,
                    MessageAction::Delete,
                ))
            })
    }

    fn history(
        &self,
        compact: bool,
        short: bool,
        window: &mut Window,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let streaming = (!self.session.streaming.is_empty()).then(|| Message {
            role: Role::Assistant,
            content: self.session.streaming.clone().into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        });
        let mut history = div()
            .id("history")
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .min_h(px(if short { 26. } else { 66. }))
            .track_scroll(&self.history)
            .overflow_y_scroll()
            .when(!short, |history| history.pt(px(16.)).pb(px(24.)));
        if self.session.messages.is_empty() && streaming.is_none() {
            let prompt = if self.session.busy {
                translate(self.locale, "view.sessionsLoading")
            } else if self.session.thread_id.is_empty() {
                translate(self.locale, "view.newOrSelect")
            } else if self.session.can_send() {
                translate(self.locale, "view.welcome")
            } else {
                return history;
            };
            history = history.child(
                div()
                    .flex()
                    .flex_1()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(16.))
                    .child(mark(55., theme.accent))
                    .child(
                        div()
                            .font(reading_font().bold())
                            .text_size(px(23.))
                            .child(prompt),
                    ),
            );
        }
        let editing = self.notes.editing(&self.session).map(|(index, _)| index);
        for (index, message) in self
            .session
            .messages
            .iter()
            .chain(streaming.iter())
            .enumerate()
        {
            let mut row = message_row(message, theme, compact, short, self.locale);
            if let Some(note) = self.notes.text(&self.session, index) {
                row = div()
                    .flex_none()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(row)
                    .child(
                        div()
                            .mt_2()
                            .when(message.role == Role::User, |note| {
                                note.self_end()
                                    .max_w(relative(if compact { 0.94 } else { 0.82 }))
                            })
                            .border_l_2()
                            .border_color(rgb(theme.accent))
                            .pl_3()
                            .text_size(px(14.))
                            .line_height(px(21.))
                            .child(
                                div()
                                    .text_color(rgb(theme.accent))
                                    .child(translate(self.locale, "view.myNote")),
                            )
                            .child(note.to_owned()),
                    );
            }
            history = history
                .child(row.when(index > 0, |row| row.mt(px(if compact { 8. } else { 14. }))));
            if index < self.session.saved_messages().len() {
                // A separate scroll child keeps the keyboard controls visible even
                // when a single message is taller than the history viewport.
                let controls =
                    if editing.is_none() && !self.preparing && self.dispatched_at.is_none() {
                        self.message_actions(index, window, theme, cx)
                    } else {
                        div()
                            .flex_none()
                            .h(px(TARGET))
                            .flex()
                            .items_center()
                            .text_size(px(13.))
                            .text_color(rgb(theme.accent))
                            .when(message.role == Role::User, |row| row.justify_end())
                            .when(editing == Some(index), |row| {
                                row.child(translate(self.locale, "view.editingNote"))
                            })
                    };
                history = history.child(controls);
            }
        }
        history
    }

    fn run_controls(
        &self,
        window: &mut Window,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if self.session.can_retry_original() {
            return Some(
                div().w_full().flex().child(
                    command_button(
                        cx,
                        translate(self.locale, "view.retryOriginal"),
                        Command::RetryOriginal {
                            thread_id: self.session.thread_id.clone(),
                            request_id: self.session.pending_request_id()?.to_owned(),
                        },
                        theme,
                    )
                    .aria_description(translate(self.locale, "view.retryOriginalAria")),
                ),
            );
        }
        let run = self.session.snapshot.as_ref().filter(|_| self.idle())?;
        let short = window.viewport_size().height < px(SHORT_HEIGHT);
        let mut controls = div().w_full().flex().flex_col().min_h(px(TARGET));
        if Session::editable(run) && self.composer.read(cx).can_restore() {
            let revision = self.composer.read(cx).revision();
            return Some(controls.child(command_button(
                cx,
                translate(self.locale, "view.editOriginal"),
                Command::EditFailed(Arc::clone(run), revision),
                theme,
            )));
        }
        if run.ack_required && run.state == RunLifecycleState::CompletedPendingAck {
            return Some(controls.child(command_button(
                cx,
                translate(self.locale, "view.confirmDone"),
                Command::Ack(Arc::clone(run)),
                theme,
            )));
        }
        // Recovery-gated runs reject cancel in the facade (the uncertain side
        // effect needs an operator recovery decision), so do not surface a
        // Cancel run control that can never succeed in that state.
        if !Session::cancelable(run) {
            return None;
        }
        let mut buttons = div().flex().flex_none().items_center().flex_wrap().gap_2();
        if let Some(action) = run
            .pending_action
            .as_ref()
            .filter(|_| Session::confirmable(run))
        {
            let scroll = reading_scroll(
                "pending-action",
                (
                    &run.thread_id,
                    &run.request_id,
                    &run.run_id,
                    run.sequence,
                    &action.run_id,
                    &action.action_id,
                    &action.tool_name,
                    &action.reason,
                ),
                window,
                cx,
            );
            controls = controls
                .rounded(px(15.))
                .bg(rgb(theme.warning))
                .min_h(px(TARGET + 22. + if short { 2. } else { 32. }))
                .gap(px(if short { 2. } else { 8. }))
                .px_3()
                .when(!short, |controls| controls.py_3())
                .on_key_down(scroll_keys(scroll.clone()))
                .child(
                    div()
                        .id("pending-action")
                        .min_h(px(22.))
                        .max_h(px(110.))
                        .overflow_y_scroll()
                        .track_scroll(&scroll)
                        .text_color(rgb(theme.on_warning))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(translate_args(
                                    self.locale,
                                    "view.pendingTool",
                                    &[("name", action.tool_name.clone())],
                                )),
                        )
                        .child(action.reason.clone()),
                );
            buttons = buttons
                .child(command_button(
                    cx,
                    translate(self.locale, "view.allow"),
                    Command::Confirm(Arc::clone(run), true),
                    theme,
                ))
                .child(command_button(
                    cx,
                    translate(self.locale, "view.deny"),
                    Command::Confirm(Arc::clone(run), false),
                    theme,
                ));
        }
        Some(controls.child(buttons.child(command_button(
            cx,
            translate(self.locale, "view.cancelRun"),
            Command::Cancel(Arc::clone(run)),
            theme,
        ))))
    }

    fn draft_files(
        &self,
        window: &mut Window,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let editor = self.composer.read(cx);
        if editor.parts().is_empty() {
            return None;
        }
        let revision = editor.revision();
        let parts = Arc::clone(editor.parts());
        let removable = !self.preparing && self.dispatched_at.is_none();
        Some(
            div()
                .id("attachments")
                .max_h(px(if window.viewport_size().height < px(SHORT_HEIGHT) {
                    TARGET
                } else {
                    100.
                }))
                .overflow_y_scroll()
                .track_scroll(&self.files)
                .px(px(5.))
                .children(parts.iter().enumerate().map(|(index, part)| {
                    let label = attachments::label(part, index, self.locale);
                    div()
                        .flex()
                        .items_center()
                        .min_h(px(TARGET))
                        .min_w_0()
                        .gap_1()
                        .child(
                            file_label(label.clone(), theme)
                                .pl_3()
                                .py_1()
                                .rounded(px(10.))
                                .bg(rgb(theme.sidebar))
                                .pr_3(),
                        )
                        .when(removable, |row| {
                            let id = format!("remove-{index}-{revision}");
                            let focus = list_focus(&id, index, &self.files, window, cx, None);
                            row.child(
                                icon_button(
                                    id,
                                    translate_args(
                                        self.locale,
                                        "view.removeAttachment",
                                        &[("label", label.clone())],
                                    ),
                                    Icon::Close,
                                    theme,
                                )
                                .track_focus(&focus)
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        if !this.preparing
                                            && this.dispatched_at.is_none()
                                            && this.composer.read(cx).revision() == revision
                                        {
                                            this.composer.update(cx, |editor, cx| {
                                                editor.remove_part(index, cx)
                                            });
                                            this.restore_focus(window, cx);
                                            this.local_error = None;
                                            cx.notify();
                                        }
                                    },
                                )),
                            )
                        })
                })),
        )
    }

    fn composer_bar(&self, window: &mut Window, theme: Theme, cx: &mut Context<Self>) -> Div {
        if let Some((index, input)) = self.notes.editing(&self.session) {
            let focused = input.read(cx).focus_handle(cx).is_focused(window);
            let save = if input.read(cx).can_submit() {
                icon_button(
                    "save-note",
                    translate(self.locale, "view.saveNote"),
                    Icon::Check,
                    theme,
                )
                .on_click(cx.listener(|this, _, window, cx| this.finish_note(true, window, cx)))
                .into_any_element()
            } else {
                div()
                    .flex_none()
                    .size(px(TARGET))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::Check.draw(20., theme.secondary))
                    .into_any_element()
            };
            return div()
                .w_full()
                .flex_none()
                .min_w_0()
                .flex()
                .flex_col()
                .border_2()
                .border_color(rgb(if focused { theme.accent } else { theme.line }))
                .bg(rgb(theme.surface))
                .rounded(px(20.))
                .px_2()
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape"
                        && event.keystroke.modifiers.number_of_modifiers() == 0
                    {
                        this.finish_note(false, window, cx);
                    }
                }))
                .child(
                    div()
                        .px_2()
                        .text_size(px(13.))
                        .text_color(rgb(theme.secondary))
                        .child(translate_args(
                            self.locale,
                            "view.noteCaption",
                            &[("index", (index + 1).to_string())],
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_end()
                        .min_w_0()
                        .gap_2()
                        .child(input.clone())
                        .child(save)
                        .child(
                            icon_button(
                                "cancel-note",
                                translate(self.locale, "view.cancelEditNote"),
                                Icon::Close,
                                theme,
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| this.finish_note(false, window, cx),
                            )),
                        ),
                );
        }
        let short = window.viewport_size().height < px(SHORT_HEIGHT);
        let editor = self.composer.read(cx);
        let focused = editor.focus_handle(cx).is_focused(window);
        let can_send = self.idle()
            && self.session.can_send()
            && self.pending_draft.is_none()
            && editor.can_submit();
        let send_hint = translate(self.locale, "view.composerHint").to_string();
        let send = div()
            .id("send-message")
            .role(UiRole::Button)
            .aria_label(translate(self.locale, "view.sendMessage"))
            .aria_keyshortcuts("Enter")
            .tooltip(move |_, cx| cx.new(|_| Hint(send_hint.clone().into())).into())
            .size(px(TARGET))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .border_2()
            .border_color(transparent_black())
            .bg(rgb(if can_send {
                theme.accent
            } else {
                theme.sidebar
            }))
            .child(Icon::Send.draw(
                23.,
                if can_send {
                    theme.on_accent
                } else {
                    theme.secondary
                },
            ))
            .when(can_send, |button| {
                button
                    .tab_index(0)
                    .cursor_pointer()
                    .hover(|style| style.opacity(0.88))
                    .active(|style| style.opacity(0.75))
                    .focus(|style| style.border_color(rgb(theme.on_accent)))
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(submission) = this.composer.read(cx).submission() {
                            this.send(&submission, cx);
                            this.restore_focus(window, cx);
                        }
                    }))
            });
        let target_chip = self.target_agent_label().map(|label| {
            let chip_id = format!(
                "target-agent-{}",
                self.target_agent.clone().unwrap_or_default()
            );
            div()
                .id(chip_id)
                .role(UiRole::Status)
                .aria_label(translate_args(
                    self.locale,
                    "view.targetAgent",
                    &[("label", label.clone())],
                ))
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .self_center()
                .rounded(px(10.))
                .px_2()
                .py_1()
                .bg(rgb(theme.sidebar))
                .border_1()
                .border_color(rgb(theme.line))
                .text_size(px(12.))
                .text_color(rgb(theme.secondary))
                .child(translate_args(
                    self.locale,
                    "view.dispatchTo",
                    &[("label", label)],
                ))
                .child(
                    icon_button(
                        "clear-target-agent",
                        translate(self.locale, "view.clearTargetAgent"),
                        Icon::Close,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.set_target_agent(None, cx))),
                )
        });
        let input = div()
            .flex()
            .items_end()
            .min_w_0()
            .gap(px(4.))
            .when(self.can_attach(cx), |row| {
                row.child(
                    icon_button(
                        "choose-files",
                        translate(self.locale, "view.addFiles"),
                        Icon::Clip,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.restore_focus(window, cx);
                        this.select_files(None, cx);
                    })),
                )
            })
            .child(self.composer.clone())
            .child(send);
        div()
            .w_full()
            .flex_none()
            .flex()
            .flex_col()
            .min_w_0()
            .px(px(8.))
            .when(!short, |bar| bar.py(px(8.)))
            .gap(px(2.))
            .bg(rgb(theme.surface))
            .rounded(px(26.))
            .shadow(theme.elevation(20.))
            .border_2()
            .border_color(rgb(if focused { theme.accent } else { theme.line }))
            .when_some(target_chip, |bar, chip| bar.child(chip))
            .when_some(self.draft_files(window, theme, cx), |bar, files| {
                bar.child(files)
            })
            .when(self.preparing, |bar| {
                bar.child(
                    div()
                        .px_3()
                        .text_size(px(13.))
                        .child(translate(self.locale, "view.preparingAttachments")),
                )
            })
            .child(input)
    }

    fn model_label(&self) -> String {
        match &self.session.configured_model {
            Some(config) => translate_args(
                self.locale,
                "view.modelConfig",
                &[
                    ("provider", config.provider.clone()),
                    ("model", config.model.clone()),
                ],
            ),
            None if self.session.busy => {
                translate(self.locale, "view.modelConfigLoading").to_string()
            }
            None => translate(self.locale, "view.modelConfigUnavailable").to_string(),
        }
    }

    fn context_info(&self, theme: Theme) -> Stateful<Div> {
        let (label, hint, ratio) = match self.session.context {
            ContextPreview::Ready {
                history_tokens,
                context_window,
            } => (
                translate_args(
                    self.locale,
                    "view.historyEstimate",
                    &[
                        ("history", history_tokens.to_string()),
                        ("window", context_window.to_string()),
                    ],
                ),
                translate_args(
                    self.locale,
                    "view.historyEstimateNote",
                    &[
                        ("history", history_tokens.to_string()),
                        ("window", context_window.to_string()),
                    ],
                ),
                Some(history_tokens as f32 / context_window as f32),
            ),
            ContextPreview::Loading => (
                translate(self.locale, "view.estimatingHistory").to_string(),
                translate(self.locale, "view.estimatingHistoryNote").to_string(),
                None,
            ),
            ContextPreview::Unavailable => (
                translate(self.locale, "view.historyEstimateUnavailable").to_string(),
                translate(self.locale, "view.historyEstimateNoteUnavailable").to_string(),
                None,
            ),
        };
        div()
            .id("session-context")
            .role(UiRole::Status)
            .aria_label(label.clone())
            .aria_description(hint.clone())
            .tooltip(move |_, cx| cx.new(|_| Hint(hint.clone().into())).into())
            .flex()
            .min_w_0()
            .items_center()
            .gap(px(6.))
            .text_size(px(12.))
            .line_height(px(18.))
            .text_color(rgb(theme.secondary))
            .when_some(ratio, |status, ratio| {
                status.child(
                    div()
                        .flex_none()
                        .w(px(40.))
                        .h(px(5.))
                        .rounded_full()
                        .bg(rgb(theme.line))
                        .child(
                            div()
                                .h_full()
                                .w(relative(ratio.min(1.)))
                                .rounded_full()
                                .bg(rgb(if ratio > 1. {
                                    theme.on_warning
                                } else {
                                    theme.accent
                                })),
                        ),
                )
            })
            .child(div().min_w_0().truncate().child(label))
    }

    fn model_info(&self, compact: bool, theme: Theme) -> Div {
        let label = self.model_label();
        let display = match &self.session.configured_model {
            Some(config) if compact => config.model.clone(),
            _ => label.clone(),
        };
        div()
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(7.))
            .min_w_0()
            .px(px(12.))
            .text_size(px(12.))
            .line_height(px(18.))
            .text_color(rgb(theme.secondary))
            .child(Icon::Model.draw(15., theme.secondary))
            .child(
                div()
                    .id("configured-model")
                    .aria_label(label.clone())
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .child(display)
                    .tooltip(move |_, cx| cx.new(|_| Hint(label.clone().into())).into()),
            )
            .when(!self.session.thread_id.is_empty(), |line| {
                line.child(self.context_info(theme))
            })
    }
}

impl Render for NativeChat {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_restore.is_none() {
            self.focus_restore = Some(cx.on_focus_lost(window, |view, window, cx| {
                view.restore_focus(window, cx);
            }));
            cx.observe_window_appearance(window, |_, _, cx| cx.notify())
                .detach();
        }
        if std::mem::take(&mut self.focus_composer) {
            if self.tag_editor.is_none()
                && self.search.is_none()
                && self.idle()
                && self.session.thread_error.is_none()
                && let Some(focus) = self.tag_previous_focus.take()
            {
                window.focus(&focus, cx);
            } else {
                self.restore_focus(window, cx);
            }
        }
        let theme = Theme::for_preference(window, self.theme_preference);
        let compact = window.viewport_size().width < px(COMPACT_WIDTH);
        let short = window.viewport_size().height < px(SHORT_HEIGHT);
        if let Some(search) = &mut self.search {
            search.update_query(&self.session, cx);
        }
        if let Some((submitted_editor, revision)) = self.tag_close_after_success.take()
            && self.pending_tag.is_none()
            && self.tag_editor.as_ref().is_some_and(|(_, input)| {
                let editor = input.read(cx);
                input.entity_id() == submitted_editor
                    && editor.revision() == revision
                    && !editor.composing()
            })
        {
            let should_restore_trigger = self.tag_form_focus.contains_focused(window, cx);
            self.tag_editor = None;
            self.tag_previous_focus = None;
            if should_restore_trigger {
                window.focus(&self.tag_button_focus, cx);
            }
        }
        let threads_visible = self.search.is_some()
            || self.tag_editor.is_some()
            || self.thread_actions.is_some()
            || self.settings.is_some()
            || self.agents.is_some()
            || if compact {
                self.show_threads
            } else {
                !self.sidebar_collapsed
            };
        let chat_visible = !compact || !threads_visible;
        let error = self
            .local_error
            .as_ref()
            .or(self.session.error.as_ref())
            .map(|notice| render(self.locale, notice));
        let mut root = div()
            .key_context("NativeChat")
            .on_action(cx.listener(|this, _: &SearchThreads, window, cx| {
                if this.tag_editor.is_none() {
                    this.open_search(window, cx);
                }
            }))
            .on_action(|_: &FocusNext, window, cx| window.focus_next(cx))
            .on_action(|_: &FocusPrevious, window, cx| window.focus_prev(cx))
            .flex()
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .text_size(px(15.))
            .line_height(px(22.))
            .text_color(rgb(theme.text))
            .bg(rgb(theme.canvas))
            .when(!compact, |root| {
                root.px(px(10.)).when(!short, |root| root.py(px(10.)))
            });

        if threads_visible {
            let thread_error = self
                .session
                .thread_error
                .as_ref()
                .map(|notice| render(self.locale, notice))
                .or_else(|| error.clone().filter(|_| !chat_visible));
            root = root.child(self.sidebar(compact, thread_error, window, theme, cx));
        }
        if self.show_tool_catalog {
            return root.child(self.tool_catalog_panel(window, theme, cx));
        }
        if self.diagnostics.is_some() {
            return root.child(self.runtime_diagnostics_panel(window, theme, cx));
        }
        if self.settings.is_some() {
            return root.child(self.settings_panel(window, theme, cx));
        }
        if self.agents.is_some() {
            return root.child(self.agents_panel(window, theme, cx));
        }
        if self.workspace_panel.is_some() {
            return root.child(self.workspace_panel(window, theme, cx));
        }
        if self.memory_search.is_some() {
            return root.child(self.memory_panel(window, theme, cx));
        }
        if !chat_visible {
            return root;
        }
        let error = error.or_else(|| {
            self.session
                .thread_error
                .as_ref()
                .filter(|_| !threads_visible)
                .map(|notice| render(self.locale, notice))
        });
        let content = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .w_full()
            .max_w(px(READING_WIDTH))
            .gap(px(if short { 2. } else { 12. }))
            .child(self.history(compact, short, window, theme, cx))
            .when_some(error, |column, error| {
                let request = self.session.snapshot.as_ref().map(|run| &run.request_id);
                let scroll = reading_scroll(
                    "chat-error",
                    (&self.session.thread_id, request, &error),
                    window,
                    cx,
                );
                column.child(
                    notice("chat-error", error, &scroll, short, theme)
                        .tab_index(0)
                        .focus(|style| style.bg(rgb(theme.on_danger)).text_color(rgb(theme.danger)))
                        .on_key_down(scroll_keys(scroll)),
                )
            })
            .when_some(self.run_controls(window, theme, cx), |column, controls| {
                column.child(controls)
            })
            .child(self.composer_bar(window, theme, cx))
            .when(
                window.viewport_size().height >= px(MIN_HEIGHT_WITH_MODEL_ROW),
                |column| column.child(self.model_info(compact, theme)),
            );
        root.child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                    this.select_files(Some(paths.paths().to_vec()), cx);
                }))
                .child(self.header(compact, window, theme, cx))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .min_h_0()
                        .flex_1()
                        .px(px(if compact { 14. } else { 30. }))
                        .when(!short, |body| body.pb(px(16.)))
                        .child(content),
                ),
        )
    }
}
