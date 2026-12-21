//! Read-only memory search and context-source summary backed by the shared
//! runtime facade. The source band projects short-term session rows, long-term
//! memory count, the database path, and the context budget preview; no local
//! count or threshold is recomputed here.

use super::i18n::{Notice, render, translate, translate_args};
use super::theme::{Icon, Theme, icon_button};
use super::*;
use gpui::{Div, FocusHandle, KeyDownEvent, ScrollHandle, Stateful};

const SEARCH_LIMIT: usize = 20;
const MAX_QUERY_BYTES: usize = 4096;

#[derive(Clone, Debug)]
pub(super) struct MemorySourceStats {
    pub(super) long_term: usize,
    pub(super) db_path: String,
}

pub(super) enum MemoryRequest {
    Search {
        query: String,
        response: tokio::sync::oneshot::Sender<Result<Vec<claw_api::SearchResult>, Notice>>,
    },
    Source {
        response: tokio::sync::oneshot::Sender<Result<MemorySourceStats, Notice>>,
    },
}

pub(super) enum SearchState {
    Idle,
    Loading,
    Results(Vec<claw_api::SearchResult>),
    Empty,
    Error(Notice),
}

#[derive(Clone, Debug)]
pub(super) enum SourceState {
    Loading,
    Ready(MemorySourceStats),
    Error(Notice),
}

pub(super) struct MemoryBrowser {
    pub(super) input: Entity<Composer>,
    pub(super) scroll: ScrollHandle,
    previous_focus: Option<FocusHandle>,
    input_revision: u64,
    pub(super) state: SearchState,
    pub(super) source: SourceState,
}

pub(super) fn connect(
    runtime: Arc<GuiRuntime>,
    handle: &tokio::runtime::Handle,
) -> mpsc::Sender<MemoryRequest> {
    let (sender, mut receiver) = mpsc::channel::<MemoryRequest>(1);
    handle.spawn(async move {
        while let Some(request) = receiver.recv().await {
            if let Err(error) = runtime.ensure_open() {
                match request {
                    MemoryRequest::Search { response, .. } => {
                        let _ = response.send(Err(Notice::Raw(error)));
                    }
                    MemoryRequest::Source { response } => {
                        let _ = response.send(Err(Notice::Raw(error)));
                    }
                }
                continue;
            }
            let facade = runtime.facade();
            match request {
                MemoryRequest::Search { query, response } => {
                    let outcome =
                        facade
                            .search_memory(query, SEARCH_LIMIT)
                            .await
                            .map_err(|error| {
                                Notice::key_args(
                                    "mem.searchFailed",
                                    vec![("error", error.to_string())],
                                )
                            });
                    let _ = response.send(outcome);
                }
                MemoryRequest::Source { response } => {
                    let outcome = facade
                        .memory_count()
                        .await
                        .map(|long_term| MemorySourceStats {
                            long_term,
                            db_path: facade.memory_database_path().to_string_lossy().into_owned(),
                        })
                        .map_err(|error| {
                            Notice::key_args("mem.sourceFailed", vec![("error", error.to_string())])
                        });
                    let _ = response.send(outcome);
                }
            }
        }
    });
    sender
}

fn validated_query(value: &str) -> std::result::Result<String, Notice> {
    let query = value.trim();
    if query.is_empty() {
        return Err(Notice::key("mem.queryEmpty"));
    }
    if query.len() > MAX_QUERY_BYTES {
        return Err(Notice::key("mem.queryTooLong"));
    }
    Ok(query.to_owned())
}

fn response_is_current(
    panel_open: bool,
    current_generation: u64,
    current_revision: u64,
    response_generation: u64,
    response_revision: u64,
) -> bool {
    panel_open && current_generation == response_generation && current_revision == response_revision
}

impl NativeChat {
    pub(super) fn open_memory_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                .is_some_and(|(_, input)| input.read(cx).composing());
        if composing {
            self.restore_focus(window, cx);
            return;
        }

        if let Some(browser) = &self.memory_search {
            window.focus(&browser.input.read(cx).focus_handle(cx), cx);
            return;
        }

        let previous_focus =
            if self.search.is_some() || self.tag_editor.is_some() || self.show_tool_catalog {
                Some(self.memory_search_button_focus.clone())
            } else {
                window.focused(cx)
            };
        self.search = None;
        self.tag_editor = None;
        self.tag_previous_focus = None;
        self.tag_close_after_success = None;
        self.show_tool_catalog = false;
        self.tool_catalog_returns_to_composer = false;
        self.memory_search_generation = self.memory_search_generation.wrapping_add(1);
        let input = cx.new(Composer::for_memory_search);
        input.update(cx, |composer, _| composer.set_locale(self.locale));
        cx.observe(&input, |this, input, cx| {
            this.memory_input_changed(&input, cx)
        })
        .detach();
        let input_revision = input.read(cx).revision();
        self.memory_search = Some(MemoryBrowser {
            input,
            scroll: ScrollHandle::new(),
            previous_focus,
            input_revision,
            state: SearchState::Idle,
            source: SourceState::Loading,
        });
        self.local_error = None;
        self.request_memory_source(cx);
        self.restore_focus(window, cx);
        cx.notify();
    }

    pub(super) fn close_memory_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .memory_search
            .as_ref()
            .is_some_and(|browser| browser.input.read(cx).composing())
        {
            self.restore_focus(window, cx);
            return;
        }
        self.memory_search_generation = self.memory_search_generation.wrapping_add(1);
        let previous_focus = self
            .memory_search
            .take()
            .and_then(|browser| browser.previous_focus);
        if let Some(focus) = previous_focus {
            window.focus(&focus, cx);
        } else {
            window.focus(&self.memory_search_button_focus, cx);
        }
        cx.notify();
    }

    fn memory_input_changed(&mut self, input: &Entity<Composer>, cx: &mut Context<Self>) {
        let revision = input.read(cx).revision();
        let Some(browser) = &mut self.memory_search else {
            return;
        };
        if browser.input.entity_id() != input.entity_id() || browser.input_revision == revision {
            return;
        }
        browser.input_revision = revision;
        browser.state = SearchState::Idle;
        browser.scroll.set_offset(gpui::Point::default());
        self.memory_search_generation = self.memory_search_generation.wrapping_add(1);
        cx.notify();
    }

    pub(super) fn submit_memory_search(&mut self, cx: &mut Context<Self>) {
        let Some(browser) = &self.memory_search else {
            return;
        };
        let input = browser.input.clone();
        let revision = input.read(cx).revision();
        if input.read(cx).composing() {
            self.memory_search_generation = self.memory_search_generation.wrapping_add(1);
            if let Some(browser) = &mut self.memory_search {
                browser.state = SearchState::Error(Notice::key("mem.searchComposing"));
            }
            cx.notify();
            return;
        }
        let query = match validated_query(input.read(cx).text()) {
            Ok(query) => query,
            Err(error) => {
                self.memory_search_generation = self.memory_search_generation.wrapping_add(1);
                if let Some(browser) = &mut self.memory_search {
                    browser.state = SearchState::Error(error);
                }
                cx.notify();
                return;
            }
        };

        self.memory_search_generation = self.memory_search_generation.wrapping_add(1);
        let generation = self.memory_search_generation;
        if let Some(browser) = &mut self.memory_search {
            browser.input_revision = revision;
            browser.state = SearchState::Loading;
        }
        let (response, receiver) = tokio::sync::oneshot::channel();
        match self
            .memory_queries
            .try_send(MemoryRequest::Search { query, response })
        {
            Ok(()) => {
                cx.spawn(async move |this, cx| {
                    let result = receiver
                        .await
                        .unwrap_or_else(|_| Err(Notice::key("mem.searchClosed")));
                    let _ = this.update(cx, |view, cx| {
                        view.apply_memory_search(generation, revision, result, cx)
                    });
                })
                .detach();
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                if let Some(browser) = &mut self.memory_search {
                    browser.state = SearchState::Error(Notice::key("mem.searchBusy"));
                }
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                if let Some(browser) = &mut self.memory_search {
                    browser.state = SearchState::Error(Notice::key("mem.searchClosed"));
                }
            }
        }
        cx.notify();
    }

    fn apply_memory_search(
        &mut self,
        generation: u64,
        revision: u64,
        result: std::result::Result<Vec<claw_api::SearchResult>, Notice>,
        cx: &mut Context<Self>,
    ) {
        let current_revision = self
            .memory_search
            .as_ref()
            .map(|browser| browser.input.read(cx).revision());
        if !response_is_current(
            self.memory_search.is_some(),
            self.memory_search_generation,
            current_revision.unwrap_or_default(),
            generation,
            revision,
        ) {
            return;
        }
        let Some(browser) = &mut self.memory_search else {
            return;
        };
        browser.state = match result {
            Ok(results) if results.is_empty() => SearchState::Empty,
            Ok(results) => SearchState::Results(results),
            Err(error) => SearchState::Error(error),
        };
        cx.notify();
    }

    fn request_memory_source(&mut self, cx: &mut Context<Self>) {
        let (response, receiver) = tokio::sync::oneshot::channel();
        match self
            .memory_queries
            .try_send(MemoryRequest::Source { response })
        {
            Ok(()) => {
                let generation = self.memory_search_generation;
                cx.spawn(async move |this, cx| {
                    let result = receiver
                        .await
                        .unwrap_or_else(|_| Err(Notice::key("mem.sourceClosed")));
                    let _ = this.update(cx, |view, cx| {
                        view.apply_memory_source(generation, result, cx)
                    });
                })
                .detach();
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                if let Some(browser) = &mut self.memory_search {
                    browser.source = SourceState::Error(Notice::key("mem.sourceBusy"));
                }
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                if let Some(browser) = &mut self.memory_search {
                    browser.source = SourceState::Error(Notice::key("mem.sourceClosed"));
                }
            }
        }
    }

    fn apply_memory_source(
        &mut self,
        generation: u64,
        result: Result<MemorySourceStats, Notice>,
        cx: &mut Context<Self>,
    ) {
        if !self.memory_search.is_some() || self.memory_search_generation != generation {
            return;
        }
        let Some(browser) = &mut self.memory_search else {
            return;
        };
        browser.source = match result {
            Ok(stats) => SourceState::Ready(stats),
            Err(error) => SourceState::Error(error),
        };
        cx.notify();
    }

    /// Read-only context-source summary projected from the facade: short-term
    /// session rows, long-term memory count, database path and the context
    /// budget preview. No local count or threshold is recomputed here.
    fn memory_source_band(&self, browser: &MemoryBrowser, theme: Theme) -> Stateful<Div> {
        let locale = self.locale;
        let short_term = self.session.messages.len();
        let (long_term, db_path) = match &browser.source {
            SourceState::Loading => (
                translate(locale, "mem.loading").into(),
                translate(locale, "mem.loading").into(),
            ),
            SourceState::Ready(stats) => (
                translate_args(
                    locale,
                    "mem.countValue",
                    &[("count", stats.long_term.to_string())],
                ),
                stats.db_path.clone(),
            ),
            SourceState::Error(error) => (
                render(locale, error),
                translate(locale, "mem.unavailable").into(),
            ),
        };
        let context = match self.session.context {
            ContextPreview::Ready {
                history_tokens,
                context_window,
            } => format!("{history_tokens} / {context_window} tokens"),
            ContextPreview::Loading => translate(locale, "mem.contextLoading").into(),
            ContextPreview::Unavailable => translate(locale, "mem.unavailable").into(),
        };
        let row = |label: &'static str, value: String| {
            div()
                .flex()
                .min_w_0()
                .items_baseline()
                .gap_2()
                .text_size(px(12.))
                .text_color(rgb(theme.secondary))
                .child(div().flex_none().w(px(64.)).child(label))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(theme.text))
                        .child(value),
                )
        };
        div()
            .id("memory-source-band")
            .role(UiRole::Status)
            .aria_label(translate(locale, "mem.sourceBand"))
            .flex()
            .flex_col()
            .gap(px(4.))
            .min_w_0()
            .rounded(px(12.))
            .border_1()
            .border_color(rgb(theme.line))
            .bg(rgb(theme.sidebar))
            .p(px(10.))
            .child(row(
                translate(locale, "mem.shortTerm"),
                translate_args(
                    locale,
                    "mem.countValue",
                    &[("count", short_term.to_string())],
                ),
            ))
            .child(row(translate(locale, "mem.longTerm"), long_term))
            .child(row(translate(locale, "mem.database"), db_path))
            .child(row(translate(locale, "mem.context"), context))
    }

    fn memory_compress_row(&self, theme: Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let locale = self.locale;
        let busy = matches!(self.session.compress, CompressionState::Loading);
        let disabled = busy || !self.session.can_send();
        let status = match self.session.compress {
            CompressionState::Idle => translate(locale, "mem.compressIdle").into(),
            CompressionState::Loading => translate(locale, "mem.compressLoading").into(),
            CompressionState::Ready {
                before,
                after,
                removed,
            } => translate_args(
                locale,
                "mem.compressReady",
                &[
                    ("before", before.to_string()),
                    ("after", after.to_string()),
                    ("removed", removed.to_string()),
                ],
            ),
            CompressionState::Error(ref error) => translate_args(
                locale,
                "mem.compressFailed",
                &[("error", error.to_string())],
            ),
        };
        let button = icon_button(
            "compress-session",
            translate(locale, "mem.compressTitle"),
            Icon::Tune,
            theme,
        )
        .w_auto()
        .flex_none()
        .px_3()
        .child(if busy {
            translate(locale, "mem.compressing")
        } else {
            translate(locale, "mem.compress")
        })
        .when(!disabled, |button| {
            button
                .tab_index(0)
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| {
                    let thread_id = this.session.thread_id.clone();
                    this.dispatch(Command::Compress { thread_id }, cx);
                }))
        });
        div()
            .id("memory-compress-row")
            .role(UiRole::Status)
            .aria_label(translate(locale, "mem.compressAria"))
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .min_w_0()
            .px(px(10.))
            .py(px(6.))
            .child(button)
            .child(
                div()
                    .min_w_0()
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .text_color(rgb(theme.secondary))
                    .child(status),
            )
    }

    pub(super) fn memory_panel(
        &self,
        window: &mut Window,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let locale = self.locale;
        let Some(browser) = &self.memory_search else {
            return div()
                .id("memory-search-unavailable")
                .role(UiRole::Status)
                .aria_label(translate(locale, "mem.searchUnavailable"))
                .child(translate(locale, "mem.searchUnavailable"));
        };
        let short = window.viewport_size().height < px(620.);
        let input = browser.input.read(cx);
        let focused = input.focus_handle(cx).is_focused(window);
        let state = &browser.state;
        let close = icon_button(
            "close-memory-search",
            translate(locale, "view.backToChat"),
            Icon::Back,
            theme,
        )
        .track_focus(&self.memory_search_close_focus)
        .on_click(cx.listener(|this, _, window, cx| this.close_memory_search(window, cx)))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            if super::view::is_activation_key(event) {
                this.close_memory_search(window, cx);
                cx.stop_propagation();
            }
        }));
        let search = icon_button(
            "run-memory-search",
            translate(locale, "comp.memorySearchLabel"),
            Icon::Search,
            theme,
        )
        .w_auto()
        .flex_none()
        .px_3()
        .child(translate(locale, "mem.search"))
        .on_click(cx.listener(|this, _, _, cx| this.submit_memory_search(cx)))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
            if super::view::is_activation_key(event) {
                this.submit_memory_search(cx);
                cx.stop_propagation();
            }
        }));
        let mut list = div()
            .id("memory-search-results")
            .role(UiRole::List)
            .aria_label(translate(locale, "mem.resultsAria"))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap(px(10.))
            .p(px(if short { 10. } else { 16. }))
            .overflow_y_scroll()
            .track_scroll(&browser.scroll)
            .tab_index(0)
            .focus(|style| style.border_color(rgb(theme.accent)))
            .on_key_down(super::view::scroll_keys(browser.scroll.clone()));

        match state {
            SearchState::Idle => {
                list = list.child(
                    div()
                        .id("memory-search-idle")
                        .role(UiRole::Status)
                        .aria_label(translate(locale, "mem.idleAria"))
                        .text_color(rgb(theme.secondary))
                        .child(translate(locale, "mem.idle")),
                );
            }
            SearchState::Loading => {
                list = list.child(
                    div()
                        .id("memory-search-loading")
                        .role(UiRole::Status)
                        .aria_label(translate(locale, "mem.searchingAria"))
                        .text_color(rgb(theme.secondary))
                        .child(translate(locale, "mem.searching")),
                );
            }
            SearchState::Empty => {
                list = list.child(
                    div()
                        .id("memory-search-empty")
                        .role(UiRole::Status)
                        .aria_label(translate(locale, "mem.emptyAria"))
                        .text_color(rgb(theme.secondary))
                        .child(translate(locale, "mem.empty")),
                );
            }
            SearchState::Error(error) => {
                list = list.child(
                    div()
                        .id("memory-search-error")
                        .role(UiRole::Status)
                        .aria_label(translate(locale, "mem.errorAria"))
                        .aria_description(render(locale, error))
                        .text_color(rgb(theme.on_danger))
                        .child(render(locale, error)),
                );
            }
            SearchState::Results(results) => {
                for (index, result) in results.iter().enumerate() {
                    let metadata = translate_args(
                        locale,
                        "mem.resultMeta",
                        &[
                            ("source", result.entry.metadata.source.clone()),
                            ("time", result.entry.metadata.timestamp.to_rfc3339()),
                            ("score", format!("{:.3}", result.score)),
                        ],
                    );
                    let aria_label = translate_args(
                        locale,
                        "mem.resultAria",
                        &[
                            ("index", (index + 1).to_string()),
                            ("metadata", metadata.clone()),
                        ],
                    );
                    list = list.child(
                        div()
                            .id(format!("memory-result-{index}-{}", result.entry.id))
                            .role(UiRole::ListItem)
                            .aria_label(aria_label)
                            .aria_description(result.entry.content.clone())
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
                                    .text_size(px(13.))
                                    .text_color(rgb(theme.secondary))
                                    .child(metadata),
                            )
                            .child(div().min_w_0().child(result.entry.content.clone())),
                    );
                }
            }
        }

        div()
            .id("memory-search-panel")
            .aria_label(translate(locale, "mem.searchTitle"))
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
                let Some(browser) = &this.memory_search else {
                    return;
                };
                let key = event.keystroke.key.as_str();
                let input = browser.input.read(cx);
                if event.prefer_character_input {
                    return;
                }
                if input.composing() {
                    if key == "enter" && input.focus_handle(cx).is_focused(window) {
                        cx.stop_propagation();
                    }
                    return;
                }
                if event.keystroke.modifiers.number_of_modifiers() != 0 {
                    return;
                }
                if key == "escape" {
                    this.close_memory_search(window, cx);
                    cx.stop_propagation();
                } else if key == "enter" && input.focus_handle(cx).is_focused(window) {
                    this.submit_memory_search(cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .px_3()
                    .py_2()
                    .child(
                        div()
                            .flex_1()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(translate(locale, "mem.searchTitle")),
                    )
                    .child(close),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .min_w_0()
                    .mx(px(10.))
                    .pl_3()
                    .rounded(px(14.))
                    .border_2()
                    .border_color(rgb(if focused { theme.accent } else { theme.line }))
                    .bg(rgb(theme.surface))
                    .child(div().pr_1().child(Icon::Search.draw(18., theme.secondary)))
                    .child(browser.input.clone())
                    .child(search),
            )
            .child(self.memory_source_band(browser, theme))
            .child(list)
            .child(self.memory_compress_row(theme, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_search_trims_and_enforces_utf8_byte_limit() {
        assert_eq!(
            validated_query("  搜索记忆  ").as_ref(),
            Ok(&"搜索记忆".to_string())
        );
        assert!(validated_query("  	 ").is_err());
        assert!(validated_query(&"x".repeat(MAX_QUERY_BYTES)).is_ok());
        assert!(validated_query(&"x".repeat(MAX_QUERY_BYTES + 1)).is_err());
        assert!(validated_query(&"记".repeat(MAX_QUERY_BYTES / 3)).is_ok());
        assert!(validated_query(&"记".repeat(MAX_QUERY_BYTES / 3 + 1)).is_err());
    }

    #[test]
    fn stale_memory_responses_are_rejected_after_edit_close_or_new_search() {
        assert!(response_is_current(true, 4, 9, 4, 9));
        assert!(!response_is_current(false, 4, 9, 4, 9));
        assert!(!response_is_current(true, 5, 9, 4, 9));
        assert!(!response_is_current(true, 4, 10, 4, 9));
    }
}
