//! Window-local annotations. Only an explicit quote can copy a note into a chat draft.

use std::collections::HashMap;

use super::i18n::{Locale, Notice, translate};
use super::*;

#[derive(Default)]
pub(super) struct Notes {
    saved: HashMap<String, HashMap<usize, Note>>,
    edits: HashMap<String, Edit>,
}

struct Note {
    source: Source,
    text: String,
}

struct Edit {
    index: usize,
    source: Source,
    editor: Entity<Composer>,
}

// History has no durable message ID. Compare the role and the exact visible content
// when a snapshot replaces the row, without retaining attachment payloads.
#[derive(PartialEq)]
struct Source {
    role: Role,
    body: String,
}

impl Source {
    fn at(session: &Session, index: usize, locale: Locale) -> Option<Self> {
        let message = session.saved_messages().get(index)?;
        let body = match &message.content {
            MessageContent::User { text, parts } => attachments::display_text(text, parts, locale),
            other => other.text_projection().into_owned(),
        };
        Some(Self {
            role: message.role,
            body,
        })
    }

    fn quote(&self, index: usize, note: Option<&str>, locale: Locale) -> String {
        let author = match self.role {
            Role::User => translate(locale, "notes.authorYou"),
            Role::Assistant => translate(locale, "notes.authorClaw"),
            Role::Tool => translate(locale, "notes.authorTool"),
            Role::System => translate(locale, "notes.authorSystem"),
        };
        let mut quote = format!("> {author} · #{}", index + 1);
        for line in self
            .body
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .split('\n')
        {
            quote.push_str("\n>");
            if !line.is_empty() {
                quote.push(' ');
                quote.push_str(line);
            }
        }
        if let Some(text) = note {
            quote.push_str("\n\n");
            quote.push_str(translate(locale, "notes.noteHeader"));
            quote.push_str("\n\n");
            quote.push_str(text);
        }
        quote
    }
}

impl Notes {
    pub(super) fn editor(&self, session: &Session) -> Option<&Entity<Composer>> {
        self.editing(session).map(|(_, editor)| editor)
    }

    pub(super) fn editing(&self, session: &Session) -> Option<(usize, &Entity<Composer>)> {
        self.edits
            .get(&session.thread_id)
            .map(|edit| (edit.index, &edit.editor))
    }

    pub(super) fn text(&self, session: &Session, index: usize) -> Option<&str> {
        Some(&self.saved.get(&session.thread_id)?.get(&index)?.text)
    }

    pub(super) fn reconcile(&mut self, session: &Session, locale: Locale) {
        if let Some(notes) = self.saved.get_mut(&session.thread_id) {
            notes.retain(|&index, note| {
                Source::at(session, index, locale).as_ref() == Some(&note.source)
            });
        }
        if let Some(edit) = self.edits.get(&session.thread_id)
            && Source::at(session, edit.index, locale).as_ref() != Some(&edit.source)
        {
            self.edits.remove(&session.thread_id);
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum MessageAction {
    Quote,
    Edit,
    QuoteWithNote,
    Delete,
}

impl NativeChat {
    pub(super) fn message_action(
        &mut self,
        index: usize,
        action: MessageAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.notes.editor(&self.session).is_some()
            || self.preparing
            || self.dispatched_at.is_some()
        {
            return;
        }
        let Some(source) = Source::at(&self.session, index, self.locale) else {
            return;
        };
        self.local_error = None;
        match action {
            MessageAction::Quote | MessageAction::QuoteWithNote => {
                let note = if matches!(action, MessageAction::QuoteWithNote) {
                    let Some(text) = self.notes.text(&self.session, index) else {
                        return;
                    };
                    Some(text)
                } else {
                    None
                };
                let quote = source.quote(index, note, self.locale);
                self.local_error = self
                    .composer
                    .update(cx, |input, cx| input.insert_quote(&quote, window, cx))
                    .err();
            }
            MessageAction::Edit => {
                if self.composer.read(cx).composing() {
                    self.local_error = Some(Notice::key("notes.composingEdit"));
                } else {
                    let text = self.notes.text(&self.session, index).unwrap_or_default();
                    let editor = cx.new(|cx| Composer::for_note(text, cx));
                    editor.update(cx, |composer, _| composer.set_locale(self.locale));
                    cx.observe(&editor, |_, _, cx| cx.notify()).detach();
                    self.notes.edits.insert(
                        self.session.thread_id.clone(),
                        Edit {
                            index,
                            source,
                            editor,
                        },
                    );
                    self.reveal_message_actions(index);
                }
            }
            MessageAction::Delete => {
                if let Some(notes) = self.notes.saved.get_mut(&self.session.thread_id) {
                    notes.remove(&index);
                }
            }
        }
        self.restore_focus(window, cx);
        cx.notify();
    }

    pub(super) fn finish_note(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let id = &self.session.thread_id;
        let Some(editor) = self.notes.editor(&self.session) else {
            return;
        };
        let input = editor.read(cx);
        if input.composing() || (save && !input.can_submit()) {
            self.restore_focus(window, cx);
            return;
        }
        let Some(edit) = self.notes.edits.remove(id) else {
            return;
        };
        if save {
            self.notes.saved.entry(id.clone()).or_default().insert(
                edit.index,
                Note {
                    source: edit.source,
                    text: input.text().trim().to_owned(),
                },
            );
            self.reveal_message_actions(edit.index);
        }
        self.restore_focus(window, cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCALE: Locale = Locale::ZhCn;

    fn message(role: Role, body: &str) -> Message {
        Message {
            role,
            content: body.into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }
    }

    #[test]
    fn quotes_normalize_lines_and_include_only_explicit_notes_and_visible_attachment_labels() {
        let mut session = Session::default();
        let mut user = message(Role::User, "");
        user.content = MessageContent::User {
            text: "一\r\n\r二\n三".into(),
            parts: vec![ContentPart::FileText {
                name: "天气.md".into(),
                media_type: "text/markdown".into(),
                text: "private file contents".into(),
            }],
        };
        session.messages = vec![user, message(Role::Assistant, "暂存")].into();
        session.previewing_input = true;
        session.streaming = "正在生成".into();
        let source = Source::at(&session, 0, LOCALE).unwrap();
        let quoted = "> 你 · #1\n> 一\n>\n> 二\n> 三\n> 附件 · 天气.md";
        assert_eq!(source.quote(0, None, LOCALE), quoted);
        assert_eq!(
            source.quote(0, Some("待核对"), LOCALE),
            format!("{quoted}\n\n**我的批注**\n\n待核对")
        );
        assert!(Source::at(&session, 1, LOCALE).is_none());
        assert!(Source::at(&session, 2, LOCALE).is_none());
    }

    #[test]
    fn notes_follow_only_the_same_thread_position_role_and_body() {
        let mut session = Session::default();
        session.thread_id = "original".into();
        session.messages = vec![message(Role::Assistant, "相同"); 2].into();
        let mut notes = Notes::default();
        for index in 0..2 {
            let source = Source::at(&session, index, LOCALE).unwrap();
            notes
                .saved
                .entry(session.thread_id.clone())
                .or_default()
                .insert(
                    index,
                    Note {
                        source,
                        text: index.to_string(),
                    },
                );
        }
        session.thread_id = "other".into();
        notes.reconcile(&session, LOCALE);
        assert!(notes.text(&session, 0).is_none());
        session.thread_id = "original".into();
        notes.reconcile(&session, LOCALE);
        assert_eq!(notes.text(&session, 0), Some("0"));
        assert_eq!(notes.text(&session, 1), Some("1"));
        session.messages = vec![
            message(Role::Tool, "相同"),
            message(Role::Assistant, "不同"),
        ]
        .into();
        notes.reconcile(&session, LOCALE);
        assert!(notes.text(&session, 0).is_none());
        assert!(notes.text(&session, 1).is_none());
    }
}
