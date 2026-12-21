//! In-memory filtering of the session list already published by the runtime.

use super::i18n::translate;
use super::*;
use claw_runtime::SessionSummary;
use gpui::{FocusHandle, KeyDownEvent, ScrollHandle};

pub(super) struct ThreadSearch {
    pub(super) input: Entity<Composer>,
    pub(super) scroll: ScrollHandle,
    pub(super) rows: Vec<usize>,
    pub(super) selected: Option<usize>,
    previous_focus: Option<FocusHandle>,
    revision: u64,
}

fn matches(threads: &[SessionSummary], query: &str) -> Vec<usize> {
    let term = query.trim().to_lowercase();
    if term.is_empty() {
        return (0..threads.len()).collect();
    }
    threads
        .iter()
        .enumerate()
        .filter_map(|(index, thread)| {
            let found = thread.name.to_lowercase().contains(&term)
                || thread
                    .tags
                    .iter()
                    .any(|tag| tag.to_lowercase().contains(&term));
            found.then_some(index)
        })
        .collect()
}

impl ThreadSearch {
    fn target<'a>(&self, session: &'a Session) -> Option<&'a str> {
        let index = *self.rows.get(self.selected?)?;
        Some(&session.threads.get(index)?.id)
    }

    // On a refresh, keep the same session highlighted even if pinning or
    // incoming messages moved it. A removed target must not select its neighbor.
    pub(super) fn refresh(&mut self, old: &Session, next: &Session, cx: &App) {
        let target = self.target(old);
        self.rows = matches(&next.threads, self.input.read(cx).text());
        self.selected = match target {
            Some(id) => self.rows.iter().position(|&row| next.threads[row].id == id),
            None if old.threads.is_empty() && !self.rows.is_empty() => Some(0),
            None => None,
        };
        if let Some(row) = self.selected {
            self.scroll.scroll_to_item(row);
        }
    }

    pub(super) fn update_query(&mut self, session: &Session, cx: &App) {
        let input = self.input.read(cx);
        if self.revision != input.revision() {
            self.revision = input.revision();
            self.rows = matches(&session.threads, input.text());
            self.selected = (!self.rows.is_empty()).then_some(0);
            self.scroll.set_offset(gpui::Point::default());
        }
    }
}

impl NativeChat {
    pub(super) fn search_status(&self) -> Option<&'static str> {
        let locale = self.locale;
        let search = self.search.as_ref()?;
        if self.session.thread_error.is_some()
            || (self.session.uncertain && self.session.threads.is_empty())
        {
            Some(translate(locale, "search.listUnavailable"))
        } else if self.session.busy || self.dispatched_at.is_some() || self.preparing {
            Some(translate(locale, "search.syncing"))
        } else if self.pending_draft.is_some() {
            Some(translate(locale, "search.pendingDraft"))
        } else if self.session.threads.is_empty() {
            Some(translate(locale, "search.empty"))
        } else if search.rows.is_empty() {
            Some(translate(locale, "search.noMatch"))
        } else {
            None
        }
    }

    pub(super) fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.composer.read(cx).composing()
            || self
                .notes
                .editor(&self.session)
                .is_some_and(|note| note.read(cx).composing())
        {
            self.restore_focus(window, cx);
            return;
        }
        if self.search.is_none() {
            let input = cx.new(Composer::for_search);
            input.update(cx, |composer, _| composer.set_locale(self.locale));
            cx.observe(&input, |_, _, cx| cx.notify()).detach();
            self.search = Some(ThreadSearch {
                input,
                scroll: ScrollHandle::new(),
                rows: (0..self.session.threads.len()).collect(),
                selected: (!self.session.threads.is_empty()).then_some(0),
                previous_focus: window.focused(cx),
                revision: 0,
            });
        }
        self.restore_focus(window, cx);
        cx.notify();
    }

    pub(super) fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(focus) = self.search.take().and_then(|search| search.previous_focus) {
            window.focus(&focus, cx);
        } else {
            self.restore_focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn select_thread(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(search) = &mut self.search {
            search.update_query(&self.session, cx);
            if search.input.read(cx).composing()
                || !search
                    .rows
                    .iter()
                    .any(|&row| self.session.threads[row].id == id)
                || self.search_status().is_some()
            {
                self.restore_focus(window, cx);
                return;
            }
            self.search = None;
            self.show_threads = false;
        }
        self.dispatch(Command::Select(id.to_owned()), cx);
        self.restore_focus(window, cx);
    }

    pub(super) fn search_keys(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(search) = &mut self.search else {
            return;
        };
        let input = search.input.read(cx);
        let key = event.keystroke.key.as_str();
        if event.prefer_character_input {
            return;
        }
        if input.composing() || event.keystroke.modifiers.number_of_modifiers() != 0 {
            // A propagated Return may be replayed as a newline by GPUI. Only the
            // platform's input callbacks should commit the marked text.
            if key == "enter" && input.focus_handle(cx).is_focused(window) {
                cx.stop_propagation();
            }
            return;
        }
        if key == "escape" {
            self.close_search(window, cx);
            cx.stop_propagation();
            return;
        }
        if !input.focus_handle(cx).is_focused(window) || !matches!(key, "up" | "down" | "enter") {
            return;
        }
        cx.stop_propagation();
        search.update_query(&self.session, cx);
        let count = search.rows.len();
        if count == 0 {
            return;
        }
        if key == "enter" {
            if let Some(id) = search.target(&self.session).map(str::to_owned) {
                self.select_thread(&id, window, cx);
            }
            return;
        }
        let row = match (key, search.selected) {
            ("up", Some(index)) if index > 0 => index - 1,
            ("up", _) => count - 1,
            (_, Some(index)) => (index + 1) % count,
            (_, None) => 0,
        };
        search.selected = Some(row);
        search.scroll.scroll_to_item(row);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_matches_titles_and_tags_and_keeps_the_projected_order() {
        let threads = ["项目计划", "Claw 讨论", "书单"].map(|name| SessionSummary {
            id: format!("internal-{name}"),
            name: name.into(),
            created_at: String::new(),
            updated_at: String::new(),
            message_count: 0,
            pinned: name == "项目计划",
            tags: vec![if name == "书单" { "阅读" } else { "CLAW" }.into()],
            agent_id: None,
        });
        assert_eq!(matches(&threads, "   "), [0, 1, 2]);
        assert_eq!(matches(&threads, " cLaW "), [0, 1]);
        assert_eq!(matches(&threads, "讨论"), [1]);
        assert_eq!(matches(&threads, "阅读"), [2]);
        assert!(matches(&threads, "internal").is_empty());
        assert!(matches(&[], "").is_empty());
    }
}
