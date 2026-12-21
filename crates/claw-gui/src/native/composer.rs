//! Native text input using the GPUI 0.3 `examples/input.rs` protocol (Zed Industries,
//! Apache-2.0). Claw uses GPUI's `StyledText` for multiline layout and hit testing.

use std::{collections::HashMap, ops::Range, sync::Arc};

use claw_api::{ContentPart, RunInput};
use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementInputHandler, EntityInputHandler,
    EventEmitter, FocusHandle, Focusable, HighlightStyle, KeyBinding, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, Pixels, Point, Role, ScrollHandle, SharedString, StyledText,
    TextInputAction, TextInputConfiguration, TextLayout, UTF16Selection, UnderlineStyle, Window,
    actions, canvas, div, fill, point, prelude::*, px, rgb, size,
};
use unicode_segmentation::UnicodeSegmentation;

use super::i18n::{Locale, Notice, translate};
use super::theme::{TARGET, Theme, reading_font};

actions!(composer, [SendMessage, NewLine]);

/// Only the host may discard the draft once the runtime accepts the request.
pub(super) struct Submit {
    pub text: String,
    pub revision: u64,
    pub parts: Arc<Vec<ContentPart>>,
}

#[derive(Default)]
struct Draft {
    text: String,
    parts: Arc<Vec<ContentPart>>,
    revision: u64,
    // GPUI shapes UTF-8. Only platform input callbacks use UTF-16.
    anchor: usize,
    head: usize,
    marked: Option<Range<usize>>,
}

fn utf8_range(text: &str, offsets: Range<usize>) -> Range<usize> {
    let bytes = |units: usize| {
        let mut consumed = 0;
        for (offset, ch) in text.char_indices() {
            if consumed >= units {
                return offset;
            }
            consumed += ch.len_utf16();
        }
        text.len()
    };
    let start = bytes(offsets.start);
    start..bytes(offsets.end).max(start)
}

impl Draft {
    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    fn utf16_range(&self, range: Range<usize>) -> Range<usize> {
        let start = self.text[..range.start].encode_utf16().count();
        start..start + self.text[range].encode_utf16().count()
    }

    fn replace(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        composing: bool,
        ime_selection: Option<Range<usize>>,
    ) {
        let target = range
            .map(|range| utf8_range(&self.text, range))
            .or_else(|| self.marked.take())
            .unwrap_or_else(|| self.selection());
        let start = target.start;
        self.text.replace_range(target, text);
        self.revision = self.revision.wrapping_add(1);
        self.marked = (composing && !text.is_empty()).then_some(start..start + text.len());
        // The input method's selection is relative to the replacement, not the document.
        let selection = ime_selection
            .map(|range| utf8_range(text, range))
            .unwrap_or(text.len()..text.len());
        self.anchor = start + selection.start;
        self.head = start + selection.end;
    }

    fn adjacent(&self, backwards: bool) -> usize {
        if backwards {
            self.text[..self.head]
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(i, _)| i)
        } else {
            self.head
                + self.text[self.head..]
                    .graphemes(true)
                    .next()
                    .map_or(0, str::len)
        }
    }

    fn is_empty(&self) -> bool {
        self.text.is_empty() && self.parts.is_empty()
    }

    fn can_submit(&self) -> bool {
        self.marked.is_none() && (!self.text.trim().is_empty() || !self.parts.is_empty())
    }

    fn submission(&self) -> Option<Submit> {
        self.can_submit().then(|| Submit {
            text: self.text.trim().to_owned(),
            revision: self.revision,
            parts: Arc::clone(&self.parts),
        })
    }

    fn restore(&mut self, revision: u64, input: &RunInput) -> bool {
        if self.revision != revision || !self.is_empty() || self.marked.is_some() {
            return false;
        }
        self.replace(None, &input.user_message, false, None);
        self.parts = Arc::new(input.input_parts.clone());
        true
    }

    fn insert_quote(&mut self, quote: &str, locale: Locale) -> Result<(), Notice> {
        if self.marked.is_some() {
            return Err(Notice::key("comp.quoteComposing"));
        }
        // Insert after the selection, retaining both the selected text and the suffix.
        let position = self.selection().end;
        let mut next = self.text.clone();
        let prefix = if position != 0 && !next[..position].ends_with('\n') {
            "\n"
        } else {
            ""
        };
        let insertion = format!("{prefix}{}\n\n", quote.trim_end());
        next.insert_str(position, &insertion);
        super::attachments::validate(&next, &self.parts, locale).map_err(Notice::Raw)?;
        let caret = self.utf16_range(position..position);
        self.replace(Some(caret), &insertion, false, None);
        Ok(())
    }

    fn clear_if_unchanged(&mut self, revision: u64) -> bool {
        if self.revision != revision {
            return false;
        }
        *self = Self {
            revision: revision.wrapping_add(1),
            ..Self::default()
        };
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputKind {
    Message,
    Note,
    Search,
    MemorySearch,
    Tag,
    ModelCandidate,
    AgentName,
    ToolArgs,
}

pub(super) struct Composer {
    focus: FocusHandle,
    kind: InputKind,
    draft: Draft,
    saved: HashMap<String, Draft>,
    switching: bool,
    layout: Option<TextLayout>,
    scroll: ScrollHandle,
    dragging: bool,
    reveal_cursor: bool,
    input_replaced: bool,
    locale: Locale,
}

impl EventEmitter<Submit> for Composer {}

impl Focusable for Composer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Composer {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle().tab_stop(true),
            kind: InputKind::Message,
            draft: Draft::default(),
            saved: HashMap::new(),
            switching: false,
            layout: None,
            scroll: ScrollHandle::new(),
            dragging: false,
            reveal_cursor: false,
            input_replaced: false,
            locale: Locale::default(),
        }
    }

    /// Adopt the durable locale read back from the facade projection. The
    /// composer never holds a second locale source; this mirrors the value on
    /// the NativeChat state.
    pub(super) fn set_locale(&mut self, locale: Locale) {
        self.locale = locale;
    }

    pub(super) fn for_note(value: &str, cx: &mut Context<Self>) -> Self {
        let mut editor = Self::new(cx);
        editor.kind = InputKind::Note;
        editor.draft.replace(None, value, false, None);
        editor.reveal_cursor = true;
        editor
    }

    pub(super) fn for_search(cx: &mut Context<Self>) -> Self {
        Self {
            kind: InputKind::Search,
            ..Self::new(cx)
        }
    }

    pub(super) fn for_memory_search(cx: &mut Context<Self>) -> Self {
        Self {
            kind: InputKind::MemorySearch,
            ..Self::new(cx)
        }
    }

    pub(super) fn for_tag(cx: &mut Context<Self>) -> Self {
        Self {
            kind: InputKind::Tag,
            ..Self::new(cx)
        }
    }

    pub(super) fn for_model_candidate(cx: &mut Context<Self>) -> Self {
        Self {
            kind: InputKind::ModelCandidate,
            ..Self::new(cx)
        }
    }

    pub(super) fn for_agent_name(cx: &mut Context<Self>) -> Self {
        Self {
            kind: InputKind::AgentName,
            ..Self::new(cx)
        }
    }

    pub(super) fn for_tool_args(cx: &mut Context<Self>) -> Self {
        Self {
            kind: InputKind::ToolArgs,
            ..Self::new(cx)
        }
    }

    pub(super) fn bind_keys(cx: &mut App) {
        cx.bind_keys([
            KeyBinding::new("enter", SendMessage, Some("Composer")),
            KeyBinding::new("shift-enter", NewLine, Some("Composer")),
            KeyBinding::new("enter", NewLine, Some("Note")),
            KeyBinding::new("shift-enter", NewLine, Some("Note")),
        ]);
    }

    pub(super) fn text(&self) -> &str {
        &self.draft.text
    }

    pub(super) fn parts(&self) -> &Arc<Vec<ContentPart>> {
        &self.draft.parts
    }

    pub(super) fn revision(&self) -> u64 {
        self.draft.revision
    }

    pub(super) fn can_submit(&self) -> bool {
        !self.switching && self.draft.can_submit()
    }

    pub(super) fn composing(&self) -> bool {
        self.draft.marked.is_some()
    }

    /// Replace the whole draft, used when a single-line picker fills its field.
    pub(super) fn set_text(&mut self, value: &str, cx: &mut Context<Self>) {
        if self.switching || self.draft.marked.is_some() {
            return;
        }
        let range = 0..self.draft.text.len();
        let value = value.replace(['\r', '\n'], " ");
        if self.draft.text == value {
            return;
        }
        self.draft.replace(Some(range), &value, false, None);
        self.reset_layout(cx);
    }

    pub(super) fn insert_quote(
        &mut self,
        quote: &str,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Result<(), Notice> {
        if self.switching {
            return Err(Notice::key("comp.quoteSwitching"));
        }
        self.draft.insert_quote(quote, self.locale)?;
        self.changed(window, cx);
        Ok(())
    }

    pub(super) fn can_restore(&self) -> bool {
        self.draft.is_empty() && self.draft.marked.is_none()
    }

    pub(super) fn check_switch(&self, destination: &str) -> Result<(), String> {
        if self.draft.marked.is_some() {
            return Err(translate(self.locale, "session.composingSwitch").to_string());
        }
        // Keep the combined payload of inactive drafts within one input budget.
        let mut left = claw_api::MAX_MULTIMODAL_INPUT_BYTES;
        for draft in self
            .saved
            .iter()
            .filter(|(id, _)| *id != destination)
            .map(|(_, draft)| draft)
            .chain(std::iter::once(&self.draft))
        {
            if !draft.is_empty() {
                let bytes = claw_api::budget::serialized_json_size(
                    &(&draft.text, draft.parts.as_slice()),
                    left,
                )
                .map_err(|_| translate(self.locale, "comp.draftBudgetExceeded").to_string())?;
                left -= bytes;
            }
        }
        Ok(())
    }

    // The saved-draft budget and IME state were checked before dispatch. Keep
    // that exact draft until the actor selects the destination or reports failure.
    pub(super) fn set_switching(&mut self, switching: bool, cx: &mut Context<Self>) {
        if self.switching != switching {
            self.switching = switching;
            self.dragging = false;
            cx.notify();
        }
    }

    pub(super) fn switch_thread(&mut self, from: &str, to: &str, cx: &mut Context<Self>) {
        if from.is_empty() || from == to {
            return;
        }
        let previous = std::mem::take(&mut self.draft);
        self.draft = self.saved.remove(to).unwrap_or_default();
        self.draft.revision = previous.revision.wrapping_add(1);
        if !previous.is_empty() {
            self.saved.insert(from.to_owned(), previous);
        }
        self.reset_layout(cx);
    }

    pub(super) fn restore(
        &mut self,
        revision: u64,
        input: &RunInput,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.draft.restore(revision, input) {
            return false;
        }
        self.reset_layout(cx);
        true
    }

    pub(super) fn add_parts(&mut self, parts: Vec<ContentPart>, cx: &mut Context<Self>) {
        Arc::make_mut(&mut self.draft.parts).extend(parts);
        self.draft.revision = self.draft.revision.wrapping_add(1);
        cx.notify();
    }

    pub(super) fn remove_part(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.draft.parts.len() {
            Arc::make_mut(&mut self.draft.parts).remove(index);
            self.draft.revision = self.draft.revision.wrapping_add(1);
            cx.notify();
        }
    }

    /// The send button and the keyboard share the same IME and whitespace checks.
    pub(super) fn submission(&self) -> Option<Submit> {
        if self.switching {
            return None;
        }
        self.draft.submission()
    }

    pub(super) fn clear_if_unchanged(&mut self, revision: u64, cx: &mut Context<Self>) {
        if self.draft.clear_if_unchanged(revision) {
            self.reset_layout(cx);
        }
    }

    fn reset_layout(&mut self, cx: &mut Context<Self>) {
        self.layout = None;
        self.dragging = false;
        self.input_replaced = true;
        self.reveal_cursor = true;
        self.scroll.set_offset(Point::default());
        cx.notify();
    }

    fn changed(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.layout = None;
        self.reveal_cursor = true;
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }

    fn move_to(&mut self, index: usize, extend: bool, window: &Window, cx: &mut Context<Self>) {
        self.draft.head = self.text().floor_char_boundary(index);
        if !extend {
            self.draft.anchor = self.draft.head;
        }
        self.reveal_cursor = true;
        window.notify_text_selection_changed(&self.focus);
        cx.notify();
    }

    fn point_index(&self, position: Point<Pixels>) -> Option<usize> {
        let layout = self.layout.as_ref()?;
        let index = match layout.index_for_position(position) {
            Ok(index) | Err(index) => index,
        };
        // A placeholder has a layout but is never part of the draft.
        Some(self.text().floor_char_boundary(index))
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        if self.switching
            || self.draft.marked.is_some()
            || event.prefer_character_input
            || modifiers.alt
        {
            return;
        }
        let selection = self.draft.selection();
        if modifiers.secondary(cx) && modifiers.number_of_modifiers() == 1 {
            match key {
                "a" => {
                    self.draft.anchor = 0;
                    self.move_to(self.text().len(), true, window, cx);
                }
                "c" | "x" if !selection.is_empty() => {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        self.text()[selection].to_owned(),
                    ));
                    if key == "x" {
                        self.replace_text_in_range(None, "", window, cx);
                    }
                }
                "v" => {
                    if let Some(item) = cx.read_from_clipboard() {
                        self.paste(item, window, cx);
                    }
                }
                _ => return,
            }
        } else if !modifiers.control && !modifiers.platform && !modifiers.function {
            let head = self.draft.head;
            let to = match key {
                "left" if !modifiers.shift && !selection.is_empty() => selection.start,
                "right" if !modifiers.shift && !selection.is_empty() => selection.end,
                "left" | "right" => self.draft.adjacent(key == "left"),
                "home" => self.text()[..head].rfind('\n').map_or(0, |i| i + 1),
                "end" => self.text()[head..]
                    .find('\n')
                    .map_or(self.text().len(), |i| head + i),
                "up" | "down" => {
                    let Some(layout) = &self.layout else { return };
                    let Some(mut position) = layout.position_for_index(head) else {
                        return;
                    };
                    position.y += layout.line_height() * if key == "up" { -0.5 } else { 1.5 };
                    self.point_index(position).unwrap_or(head)
                }
                "backspace" | "delete" => {
                    if selection.is_empty() {
                        self.draft.anchor = self.draft.adjacent(key == "backspace");
                    }
                    self.replace_text_in_range(None, "", window, cx);
                    cx.stop_propagation();
                    return;
                }
                _ => return,
            };
            self.move_to(to, modifiers.shift, window, cx);
        } else {
            return;
        }
        cx.stop_propagation();
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        window.request_virtual_keyboard();
        if self.draft.marked.is_none()
            && let Some(index) = self.point_index(event.position)
        {
            self.dragging = true;
            self.move_to(index, event.modifiers.shift, window, cx);
        }
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.dragging
            && let Some(index) = self.point_index(event.position)
        {
            self.move_to(index, true, window, cx);
        }
    }
}

impl EntityInputHandler for Composer {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = utf8_range(self.text(), range);
        *actual = Some(self.draft.utf16_range(range.clone()));
        Some(self.text()[range].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.draft.utf16_range(self.draft.selection()),
            reversed: self.draft.head < self.draft.anchor,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = utf8_range(self.text(), range);
        self.draft.anchor = range.start;
        self.move_to(range.end, true, window, cx);
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.text().encode_utf16().count())
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.draft
            .marked
            .clone()
            .map(|range| self.draft.utf16_range(range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.draft.marked = None;
        self.changed(window, cx);
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.switching {
            return;
        }
        if matches!(
            self.kind,
            InputKind::Search
                | InputKind::MemorySearch
                | InputKind::Tag
                | InputKind::ModelCandidate
                | InputKind::AgentName
        ) && text.contains(['\r', '\n'])
        {
            self.draft
                .replace(range, &text.replace(['\r', '\n'], " "), false, None);
        } else {
            self.draft.replace(range, text, false, None);
        }
        self.changed(window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.switching {
            return;
        }
        if matches!(
            self.kind,
            InputKind::Search
                | InputKind::MemorySearch
                | InputKind::Tag
                | InputKind::ModelCandidate
                | InputKind::AgentName
        ) && text.contains(['\r', '\n'])
        {
            self.draft
                .replace(range, &text.replace(['\r', '\n'], " "), true, selected);
        } else {
            self.draft.replace(range, text, true, selected);
        }
        self.changed(window, cx);
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.layout.as_ref()?;
        let bytes = utf8_range(self.text(), range);
        let start = layout.position_for_index(bytes.start)?;
        let end = layout.position_for_index(bytes.end)?;
        let width = if start.y == end.y {
            end.x - start.x
        } else {
            layout.bounds().right() - start.x
        };
        Some(Bounds::new(
            start,
            size(width.max(px(1.)), layout.line_height()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(
            self.text()[..self.point_index(position)?]
                .encode_utf16()
                .count(),
        )
    }

    fn text_input_configuration(
        &mut self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> TextInputConfiguration {
        TextInputConfiguration {
            input_action: match self.kind {
                InputKind::Message => TextInputAction::Send,
                InputKind::Note => TextInputAction::Enter,
                InputKind::Search | InputKind::MemorySearch => TextInputAction::Search,
                InputKind::Tag | InputKind::ModelCandidate | InputKind::AgentName => {
                    TextInputAction::Enter
                }
                InputKind::ToolArgs => TextInputAction::Enter,
            },
            ..Default::default()
        }
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::for_window(window);
        if std::mem::take(&mut self.input_replaced) {
            window.notify_text_input_changed(&self.focus);
        }
        let content = SharedString::from(self.text().to_owned());
        let search = matches!(self.kind, InputKind::Search | InputKind::MemorySearch);
        let single_line = matches!(
            self.kind,
            InputKind::Search
                | InputKind::MemorySearch
                | InputKind::Tag
                | InputKind::ModelCandidate
                | InputKind::AgentName
        );
        let locale = self.locale;
        let (id, context, label, placeholder, description) = match self.kind {
            InputKind::Message => (
                "composer",
                "Composer",
                translate(locale, "comp.message"),
                translate(locale, "comp.placeholder"),
                if self.switching {
                    translate(locale, "comp.switching")
                } else {
                    translate(locale, "comp.composerHint")
                },
            ),
            InputKind::Note => (
                "note-editor",
                "Note",
                translate(locale, "comp.myNote"),
                translate(locale, "comp.notePlaceholder"),
                translate(locale, "comp.noteHint"),
            ),
            InputKind::Search => (
                "thread-search",
                "ThreadSearch",
                translate(locale, "comp.searchLabel"),
                translate(locale, "comp.searchPlaceholder"),
                translate(locale, "comp.searchHint"),
            ),
            InputKind::MemorySearch => (
                "memory-search",
                "MemorySearch",
                translate(locale, "comp.memorySearch"),
                translate(locale, "comp.memorySearchLabel"),
                translate(locale, "comp.memorySearchHint"),
            ),
            InputKind::Tag => (
                "thread-tag-input",
                "TagInput",
                translate(locale, "comp.sessionTag"),
                translate(locale, "comp.tagPlaceholder"),
                translate(locale, "comp.tagHint"),
            ),
            InputKind::ModelCandidate => (
                "model-candidate-input",
                "ModelCandidate",
                translate(locale, "comp.modelId"),
                translate(locale, "comp.modelIdPlaceholder"),
                translate(locale, "comp.modelIdHint"),
            ),
            InputKind::AgentName => (
                "agent-name-input",
                "AgentName",
                translate(locale, "comp.agentName"),
                translate(locale, "comp.agentNamePlaceholder"),
                translate(locale, "comp.agentNameHint"),
            ),
            InputKind::ToolArgs => (
                "tool-args-input",
                "ToolArgs",
                translate(locale, "comp.toolArgs"),
                "{\"key\": \"value\"}",
                translate(locale, "comp.toolArgsHint"),
            ),
        };
        let mut text = if content.is_empty() {
            StyledText::new(placeholder)
        } else {
            StyledText::new(content.clone())
        };
        if let Some(marked) = self.draft.marked.clone() {
            text = text.with_highlights([(
                marked,
                HighlightStyle {
                    underline: Some(UnderlineStyle {
                        thickness: px(1.),
                        color: None,
                        wavy: false,
                    }),
                    ..Default::default()
                },
            )]);
        } else if !self.draft.selection().is_empty() {
            text = text.with_highlights([(
                self.draft.selection(),
                HighlightStyle {
                    background_color: Some(rgb(theme.selection).into()),
                    ..Default::default()
                },
            )]);
        }
        let layout = text.layout().clone();
        let entity = cx.entity();
        let focus = self.focus.clone();
        let scroll = self.scroll.clone();
        let old_size = scroll.bounds().size;
        let head = self.draft.head;
        let switching = self.switching;
        let reveal = std::mem::take(&mut self.reveal_cursor);
        let overlay = canvas(
            |_, _, _| (),
            move |_, (), window, cx| {
                let bounds = scroll.bounds();
                if !switching {
                    window.handle_input(
                        &focus,
                        ElementInputHandler::new(bounds, entity.clone()),
                        cx,
                    );
                }
                if !switching
                    && focus.is_focused(window)
                    && let Some(origin) = layout.position_for_index(head)
                {
                    let height = layout.line_height();
                    window.paint_quad(fill(
                        Bounds::new(origin, size(px(1.5), height)),
                        rgb(theme.accent),
                    ));
                    if reveal || bounds.size != old_size {
                        let delta = if single_line {
                            let dx = (bounds.left() - origin.x).max(px(0.))
                                + (bounds.right() - origin.x - px(2.)).min(px(0.));
                            point(dx, px(0.))
                        } else {
                            let dy = (bounds.top() - origin.y).max(px(0.))
                                + (bounds.bottom() - origin.y - height).min(px(0.));
                            point(px(0.), dy)
                        };
                        if delta != Point::default() {
                            scroll.set_offset(scroll.offset() + delta);
                            window.request_animation_frame();
                        }
                    }
                }
                // Retain only a measured layout. Each edit invalidates it until the next paint.
                entity.update(cx, |this, _| this.layout = Some(layout));
            },
        )
        .absolute()
        .inset_0();

        div()
            .id(id)
            .key_context(context)
            .track_focus(&self.focus)
            .role(match self.kind {
                InputKind::Search | InputKind::MemorySearch => Role::SearchInput,
                InputKind::Tag | InputKind::ModelCandidate | InputKind::AgentName => {
                    Role::TextInput
                }
                InputKind::Message | InputKind::Note | InputKind::ToolArgs => {
                    Role::MultilineTextInput
                }
            })
            .aria_label(label)
            .aria_value(content)
            .aria_description(description)
            .when(!switching, |input| input.cursor(CursorStyle::IBeam))
            .flex_1()
            .min_w_0()
            .min_h(px(TARGET))
            .max_h(if single_line || window.viewport_size().height < px(320.) {
                px(TARGET)
            } else {
                (window.viewport_size().height * 0.25).min(px(196.))
            })
            .px(px(6.))
            .py(px(10.))
            .when(!search, |input| input.font(reading_font()))
            .text_size(px(if search { 16. } else { 17. }))
            .line_height(px(24.))
            .text_color(rgb(if self.text().is_empty() || switching {
                theme.secondary
            } else {
                theme.text
            }))
            .map(|input| {
                if single_line {
                    input
                        .flex()
                        .whitespace_nowrap()
                        .overflow_x_scroll()
                        .overflow_y_hidden()
                        .child(div().flex_none().child(text))
                } else {
                    input.overflow_y_scroll().child(text)
                }
            })
            .track_scroll(&self.scroll)
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(|this, _: &SendMessage, _, cx| {
                if let Some(submission) = this.submission() {
                    cx.emit(submission);
                }
            }))
            .on_action(cx.listener(|this, _: &NewLine, window, cx| {
                if this.draft.marked.is_none() {
                    this.replace_text_in_range(None, "\n", window, cx);
                }
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.dragging = false),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.dragging = false),
            )
            .child(overlay)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_keeps_selection_suffix_and_attachments_and_is_atomic_on_rejection() {
        let mut draft = Draft::default();
        draft.replace(None, "前🌏后", false, Some(1..3));
        std::mem::swap(&mut draft.anchor, &mut draft.head);
        draft.parts = Arc::new(vec![ContentPart::Text {
            text: "附件".into(),
        }]);
        let parts = Arc::clone(&draft.parts);
        let revision = draft.revision;
        draft.insert_quote("> 选择", Locale::default()).unwrap();
        assert_eq!(draft.text, "前🌏\n> 选择\n\n后");
        assert_eq!(&draft.text[draft.head..], "后");
        assert_eq!(draft.anchor, draft.head);
        assert!(Arc::ptr_eq(&parts, &draft.parts));
        assert!(!draft.clear_if_unchanged(revision));

        let revision = draft.revision;
        assert!(
            draft
                .insert_quote(
                    &"\u{1}".repeat(claw_api::MAX_MULTIMODAL_INPUT_BYTES / 6 + 1),
                    Locale::default()
                )
                .is_err()
        );
        assert_eq!(draft.revision, revision);
        assert_eq!(draft.text, "前🌏\n> 选择\n\n后");
        draft.replace(None, "zhong", true, None);
        let marked = draft.marked.clone();
        assert!(draft.insert_quote("> 测试", Locale::default()).is_err());
        assert_eq!(draft.marked, marked);
        draft.replace(None, "中", false, None);
        assert_eq!(draft.text, "前🌏\n> 选择\n\n中后");
    }

    #[test]
    fn failed_input_is_staged_once_and_never_overwrites_newer_edits() {
        let mut draft = Draft::default();
        let original = RunInput {
            thread_id: "thread".into(),
            request_id: "previous".into(),
            run_id: "failed".into(),
            user_message: String::new(),
            input_parts: vec![ContentPart::Text {
                text: "附件".into(),
            }],
        };
        assert!(draft.restore(0, &original));
        assert!(!draft.restore(draft.revision, &original));
        let sent = draft.submission().unwrap();
        assert!(sent.text.is_empty());
        assert_eq!(sent.parts.as_slice(), original.input_parts);
        assert!(draft.clear_if_unchanged(sent.revision));
        let before = draft.revision;
        draft.replace(None, "草稿", false, None);
        assert!(!draft.restore(before, &original));
        draft.replace(Some(0..2), "", false, None);
        assert!(draft.is_empty());
        assert!(!draft.restore(before, &original));
    }

    #[test]
    fn composition_is_replaced_in_place_and_cannot_submit_early() {
        let mut draft = Draft::default();
        draft.replace(None, "A🙂Z", false, None);
        draft.replace(Some(1..3), "拼🙂", true, Some(1..3));
        assert_eq!(draft.text, "A拼🙂Z");
        assert_eq!(draft.utf16_range(draft.selection()), 2..4);
        assert!(draft.submission().is_none());
        draft.replace(None, "拼音", false, None);
        assert_eq!(draft.submission().unwrap().text, "A拼音Z");
        assert_eq!(draft.text, "A拼音Z");
    }

    #[test]
    fn admission_clears_only_the_submitted_edit_even_with_surrounding_whitespace() {
        let mut draft = Draft::default();
        draft.replace(None, " 你好\n", false, None);
        let sent = draft.submission().unwrap();
        assert_eq!(sent.text, "你好");
        assert!(draft.clear_if_unchanged(sent.revision));
        assert!(draft.submission().is_none());

        draft.replace(None, "新消息", false, None);
        let sent = draft.submission().unwrap();
        draft.replace(None, "!", false, None);
        draft.replace(Some(3..4), "", false, None);
        assert!(!draft.clear_if_unchanged(sent.revision));
        assert_eq!(draft.text, "新消息");
    }

    #[test]
    fn editing_preserves_graphemes_and_reverse_selections() {
        let mut draft = Draft::default();
        draft.replace(None, "a\u{301}👨‍👩‍👧‍👦", false, None);
        draft.anchor = draft.adjacent(true);
        draft.replace(None, "\n中", false, None);
        draft.head = 0;
        assert_eq!(draft.adjacent(false), "a\u{301}".len());
        assert_eq!(draft.text, "a\u{301}\n中");
        draft.replace(None, " \n", false, None);
        assert!(draft.submission().is_none());
    }

    #[test]
    fn ime_offsets_are_bounded_even_inside_a_surrogate_pair() {
        assert_eq!(utf8_range("A🙂中", 2..usize::MAX), 5..8);
        assert_eq!(utf8_range("A🙂中", 1..3), 1..5);
    }
}
