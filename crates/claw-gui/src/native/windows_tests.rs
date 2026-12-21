//! Real Windows event dispatch with an in-memory session and no provider or user files.

use super::i18n::{Notice, render};
use super::*;
use anyhow::ensure;
use gpui::{AnyWindowHandle, EntityInputHandler, Focusable, InputEvent, KeyUpEvent, Keystroke};

fn press(key: &str, window: &mut Window, app: &mut App) -> Result<()> {
    let keystroke = Keystroke::parse_with_os(key, app.platform_info().os)?;
    window.dispatch_keystroke(keystroke.clone(), app);
    window.dispatch_event(KeyUpEvent { keystroke }.to_platform_input(), app);
    window.draw(app).clear(app);
    Ok(())
}

fn visible_row(scroll: &gpui::ScrollHandle, index: usize) -> bool {
    let viewport = scroll.bounds();
    let offset = scroll.offset().y;
    scroll.bounds_for_item(index).is_some_and(|row| {
        row.top() + offset >= viewport.top() && row.bottom() + offset <= viewport.bottom()
    })
}

fn check_message_notes(
    view: &Entity<NativeChat>,
    window: &mut Window,
    app: &mut App,
) -> Result<()> {
    let mut session = view.read(app).session.clone();
    session.error = None;
    session.messages = vec![
        Message {
            role: Role::Assistant,
            content: "天气预报".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        },
        Message {
            role: Role::User,
            content: "临时消息".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        },
    ]
    .into();
    session.previewing_input = true;
    session.streaming = "生成中".into();
    view.update(app, |chat, cx| {
        chat.show_threads = false;
        chat.apply_session(session.clone(), cx);
        chat.restore_focus(window, cx);
    });
    let input = view.read(app).composer.clone();
    input.update(app, |input, cx| {
        input.clear_if_unchanged(input.revision(), cx);
        input.replace_text_in_range(None, "草稿", window, cx);
    });
    window.refresh();
    window.draw(app).clear(app);
    ensure!(!view.read(app).show_threads);
    ensure!(input.read(app).focus_handle(app).is_focused(window));
    ensure!(input.read(app).text() == "草稿");
    ensure!(input.read(app).parts().is_empty());
    // Reverse through the file picker to the last durable message. The admitted
    // draft and streaming reply must have no focusable message actions.
    for key in ["shift-tab", "shift-tab", "enter"] {
        press(key, window, app)?;
    }
    let note = view
        .read(app)
        .notes
        .editor(&session)
        .cloned()
        .context("missing note editor")?;
    ensure!(note.read(app).focus_handle(app).is_focused(window));
    press("ctrl-k", window, app)?;
    ensure!(view.read(app).search.is_some());
    press("escape", window, app)?;
    ensure!(note.read(app).focus_handle(app).is_focused(window));
    note.update(app, |note, cx| {
        note.replace_and_mark_text_in_range(None, "bei", None, window, cx)
    });
    press("ctrl-k", window, app)?;
    ensure!(view.read(app).search.is_none());
    press("escape", window, app)?;
    ensure!(note.read(app).composing() && view.read(app).notes.editor(&session).is_some());
    note.update(app, |note, cx| {
        note.replace_text_in_range(None, "备注", window, cx)
    });
    press("enter", window, app)?;
    note.update(app, |note, cx| {
        note.replace_text_in_range(None, "复核天气", window, cx)
    });
    for key in ["tab", "enter"] {
        press(key, window, app)?;
    }
    ensure!(view.read(app).notes.text(&session, 0) == Some("备注\n复核天气"));
    ensure!(input.read(app).text() == "草稿");
    ensure!(input.read(app).focus_handle(app).is_focused(window));
    for key in ["shift-tab", "shift-tab", "shift-tab", "enter"] {
        press(key, window, app)?;
    }
    let note_header = render(view.read(app).locale, &Notice::key("notes.noteHeader"));
    let expected = format!("草稿\n> Claw · #1\n> 天气预报\n\n{note_header}\n\n备注\n复核天气\n\n");
    ensure!(input.read(app).text() == expected);
    for key in ["shift-tab", "shift-tab", "enter"] {
        press(key, window, app)?;
    }
    ensure!(view.read(app).notes.text(&session, 0).is_none());
    Ok(())
}

fn check_compact_navigation(
    view: &Entity<NativeChat>,
    queue: &mut mpsc::Receiver<Command>,
    attachment: ContentPart,
    window: &mut Window,
    app: &mut App,
) -> Result<()> {
    let mut session = view.read(app).session.clone();
    session.error = Some(Notice::Raw("请检查草稿和附件。".repeat(32)));
    session.threads = (0..6)
        .map(|i| claw_runtime::SessionSummary {
            id: if i == 0 {
                session.thread_id.clone()
            } else {
                format!("thread-{i}")
            },
            name: format!("会话 {i}"),
            created_at: String::new(),
            updated_at: String::new(),
            message_count: 0,
            pinned: i < 2,
            tags: vec![],
            agent_id: None,
        })
        .collect::<Vec<_>>()
        .into();
    let editor = view.read(app).composer.clone();
    let focus = editor.read(app).focus_handle(app);
    let revision = editor.read(app).revision();
    view.update(app, |chat, cx| {
        chat.apply_session(session.clone(), cx);
        chat.apply_files(&session.thread_id, revision, Ok(vec![attachment; 4]), cx);
    });
    window.refresh();
    window.draw(app).clear(app);
    // A resized multiline input scrolls the caret into view on the following frame.
    window.draw(app).clear(app);
    let caret = editor.update(app, |input, cx| {
        let end = input.text().encode_utf16().count();
        input.bounds_for_range(end..end, Bounds::default(), window, cx)
    });
    ensure!(
        caret.is_some_and(
            |rect| rect.top() >= px(0.) && rect.bottom() <= window.viewport_size().height
        ),
        "caret {caret:?} outside {:?}",
        window.viewport_size()
    );
    press("shift-tab", window, app)?;
    press("shift-tab", window, app)?;
    ensure!(
        visible_row(&view.read(app).files, 3),
        "focused attachment is clipped"
    );

    // Return past the file picker, editor and send button to the compact toggle.
    for key in ["tab", "tab", "tab", "tab", "enter"] {
        press(key, window, app)?;
    }
    ensure!(view.read(app).show_threads);
    // New, tool catalog and search, then the selected thread's row and its
    // pin, tag and manage actions, followed by the remaining sessions. The
    // manage action is the third focusable in the selected row, so reaching
    // the last session takes twelve forward tabs; headings are not tab stops.
    for _ in 0..12 {
        press("tab", window, app)?;
    }
    let threads = view.read(app).threads.clone();
    ensure!(visible_row(&threads, 7), "focused last session is clipped");
    threads.set_offset(gpui::Point::default());
    window.refresh();
    window.draw(app).clear(app);
    ensure!(
        threads.offset().y == px(0.),
        "redraw undid manual scrolling"
    );
    press("shift-tab", window, app)?;
    ensure!(visible_row(&threads, 6), "reverse focus is clipped");
    press("enter", window, app)?;
    ensure!(matches!(queue.try_recv()?, Command::Select(id) if id == "thread-4"));
    ensure!(view.read(app).sidebar_focus.is_focused(window));
    session.thread_id = "thread-4".into();
    session.completed += 1;
    view.update(app, |chat, cx| chat.apply_session(session, cx));
    window.refresh();
    window.draw(app).clear(app);
    ensure!(
        focus.is_focused(window),
        "session switch lost composer focus"
    );

    // Escape closes the compact thread drawer and restores the composer focus.
    let sidebar = view.read(app).sidebar_focus.clone();
    window.focus(&sidebar, app);
    window.draw(app).clear(app);
    press("enter", window, app)?;
    ensure!(
        view.read(app).show_threads,
        "toggle did not open the compact drawer"
    );
    press("escape", window, app)?;
    ensure!(
        !view.read(app).show_threads,
        "Escape did not close the compact drawer"
    );
    ensure!(
        focus.is_focused(window),
        "closing the drawer lost composer focus"
    );
    Ok(())
}

fn check_thread_search(
    view: &Entity<NativeChat>,
    queue: &mut mpsc::Receiver<Command>,
    window: &mut Window,
    app: &mut App,
) -> Result<()> {
    let mut session = view.read(app).session.clone();
    let draft = view.read(app).composer.clone();
    let revision = draft.read(app).revision();
    press("ctrl-k", window, app)?;
    let search = view.read(app).search.as_ref().context("missing search")?;
    let input = search.input.clone();
    let scroll = search.scroll.clone();
    ensure!(input.read(app).focus_handle(app).is_focused(window));
    input.update(app, |query, cx| {
        query.replace_text_in_range(None, &"超长搜索词🌏".repeat(20), window, cx)
    });
    window.refresh();
    window.draw(app).clear(app);
    window.draw(app).clear(app);
    let caret = input.update(app, |query, cx| {
        let end = query.text().encode_utf16().count();
        query.bounds_for_range(end..end, Bounds::default(), window, cx)
    });
    ensure!(
        caret.is_some_and(
            |rect| rect.left() > px(0.) && rect.right() <= window.viewport_size().width
        )
    );
    press("enter", window, app)?;
    ensure!(queue.is_empty() && view.read(app).search.is_some());
    press("ctrl-a", window, app)?;
    press("backspace", window, app)?;
    press("up", window, app)?;
    ensure!(visible_row(&scroll, 5), "keyboard selection is clipped");
    input.update(app, |query, cx| {
        query.replace_and_mark_text_in_range(None, "hui", None, window, cx)
    });
    for key in ["enter", "escape"] {
        press(key, window, app)?;
        ensure!(
            queue.is_empty() && view.read(app).search.is_some(),
            "{key} handled during composition"
        );
    }
    input.update(app, |query, cx| {
        query.replace_text_in_range(None, "会话", window, cx)
    });
    press("down", window, app)?;
    // The selected ID moves during a refresh, then disappears. Enter must
    // never run the command for the session that took its old position.
    Arc::make_mut(&mut session.threads).swap(1, 5);
    view.update(app, |chat, cx| chat.apply_session(session.clone(), cx));
    window.draw(app).clear(app);
    ensure!(visible_row(&scroll, 5));
    session.threads = session.threads[..5].into();
    view.update(app, |chat, cx| chat.apply_session(session.clone(), cx));
    press("enter", window, app)?;
    ensure!(
        queue.is_empty() && view.read(app).search.is_some(),
        "removed session replaced with adjacent match"
    );
    press("escape", window, app)?;
    ensure!(draft.read(app).focus_handle(app).is_focused(window));
    ensure!(draft.read(app).revision() == revision);
    press("ctrl-k", window, app)?;
    for key in ["down", "enter"] {
        press(key, window, app)?;
    }
    ensure!(matches!(queue.try_recv()?, Command::Select(id) if id == "thread-5"));
    ensure!(view.read(app).search.is_none());
    session.completed += 1;
    session.thread_id = "thread-5".into();
    view.update(app, |chat, cx| chat.apply_session(session, cx));
    window.draw(app).clear(app);
    ensure!(draft.read(app).focus_handle(app).is_focused(window));
    Ok(())
}

fn check_session_tags(
    view: &Entity<NativeChat>,
    queue: &mut mpsc::Receiver<Command>,
    window: &mut Window,
    app: &mut App,
) -> Result<()> {
    let mut session = view.read(app).session.clone();
    session.streaming = "标签编辑期间保留的输出".into();
    let chat_error = session.error.clone();
    let streaming = session.streaming.clone();
    let messages = Arc::clone(&session.messages);
    let snapshot = session.snapshot.clone();
    let draft = view.read(app).composer.clone();
    draft.update(app, |input, cx| {
        input.replace_text_in_range(None, "保留的聊天草稿", window, cx);
        input.add_parts(
            vec![ContentPart::Text {
                text: "保留的附件".into(),
            }],
            cx,
        );
    });
    let draft_revision = draft.read(app).revision();
    let parts = Arc::clone(draft.read(app).parts());
    view.update(app, |chat, cx| {
        chat.apply_session(session.clone(), cx);
        chat.show_threads = true;
        cx.notify();
    });
    window.refresh();
    window.draw(app).clear(app);
    let sidebar_focus = view.read(app).sidebar_focus.clone();
    window.focus(&sidebar_focus, app);
    for _ in 0..session.threads.len() + 5 {
        if view.read(app).tag_button_focus.is_focused(window) {
            break;
        }
        press("tab", window, app)?;
    }
    ensure!(view.read(app).tag_button_focus.is_focused(window));
    press("enter", window, app)?;
    let mut input = view
        .read(app)
        .tag_editor
        .as_ref()
        .map(|(_, input)| input.clone())
        .context("keyboard did not open tag input")?;
    ensure!(input.read(app).focus_handle(app).is_focused(window));
    input.update(app, |input, cx| {
        input.replace_text_in_range(None, "临时\r\n标签", window, cx);
    });
    ensure!(input.read(app).text() == "临时  标签");
    press("ctrl-a", window, app)?;
    input.update(app, |input, cx| {
        input.replace_text_in_range(None, &"超长标签🌏".repeat(24), window, cx);
    });
    window.draw(app).clear(app);
    window.draw(app).clear(app);
    let caret = input.update(app, |input, cx| {
        let end = input.text().encode_utf16().count();
        input.bounds_for_range(end..end, Bounds::default(), window, cx)
    });
    ensure!(
        caret.is_some_and(|rect| rect.left() > px(0.)
            && rect.right() <= window.viewport_size().width
            && rect.top() >= px(0.)
            && rect.bottom() <= window.viewport_size().height),
        "tag caret {caret:?} outside {:?}",
        window.viewport_size()
    );
    press("ctrl-a", window, app)?;
    input.update(app, |input, cx| {
        input.replace_and_mark_text_in_range(None, "biao", None, window, cx);
    });
    for key in ["enter", "escape", "ctrl-k"] {
        press(key, window, app)?;
        ensure!(
            queue.is_empty()
                && input.read(app).composing()
                && view.read(app).tag_editor.is_some()
                && view.read(app).search.is_none(),
            "{key} interrupted tag composition"
        );
    }
    view.update(app, |chat, cx| chat.close_tag(window, cx));
    ensure!(view.read(app).tag_editor.is_some());
    input.update(app, |input, cx| {
        input.replace_text_in_range(None, "取消这次输入", window, cx);
    });
    press("escape", window, app)?;
    ensure!(view.read(app).tag_editor.is_none());
    ensure!(view.read(app).tag_button_focus.is_focused(window));
    ensure!(queue.is_empty());
    press("enter", window, app)?;
    input = view
        .read(app)
        .tag_editor
        .as_ref()
        .map(|(_, input)| input.clone())
        .context("keyboard did not reopen tag input")?;
    ensure!(input.read(app).focus_handle(app).is_focused(window));
    input.update(app, |input, cx| {
        input.replace_text_in_range(None, " 计划 ", window, cx);
    });
    press("enter", window, app)?;
    ensure!(matches!(
        queue.try_recv()?,
        Command::AddTag { thread_id, tag }
            if thread_id == session.thread_id && tag == "计划"
    ));
    // Drain the queue before repeating both submission entry points.
    press("enter", window, app)?;
    view.update(app, |chat, cx| chat.submit_tag(cx));
    ensure!(queue.is_empty(), "duplicate tag before reconciliation");
    session.thread_error = Some(Notice::Raw("无法保存标签，请同步状态后重试。".repeat(32)));
    session.completed += 1;
    view.update(app, |chat, cx| chat.apply_session(session.clone(), cx));
    window.draw(app).clear(app);
    ensure!(input.read(app).text() == " 计划 ");
    ensure!(view.read(app).tag_editor.is_some());
    for key in ["tab", "enter"] {
        press(key, window, app)?;
    }
    ensure!(matches!(queue.try_recv()?, Command::Resync));
    session.thread_error = None;
    session.completed += 1;
    view.update(app, |chat, cx| chat.apply_session(session.clone(), cx));
    window.draw(app).clear(app);
    ensure!(input.read(app).focus_handle(app).is_focused(window));
    press("enter", window, app)?;
    ensure!(matches!(
        queue.try_recv()?,
        Command::AddTag { thread_id, tag }
            if thread_id == session.thread_id && tag == "计划"
    ));
    input.update(app, |input, cx| {
        input.replace_text_in_range(None, "后续", window, cx);
    });
    let newer = input.read(app).text().to_owned();
    Arc::make_mut(&mut session.threads)
        .iter_mut()
        .find(|thread| thread.id == session.thread_id)
        .context("selected session missing")?
        .tags
        .push("计划".into());
    session.completed += 1;
    view.update(app, |chat, cx| chat.apply_session(session.clone(), cx));
    window.draw(app).clear(app);
    ensure!(view.read(app).tag_editor.is_some());
    ensure!(input.read(app).text() == newer);
    for key in ["tab", "space"] {
        press(key, window, app)?;
    }
    let next_tag = newer.trim().to_owned();
    ensure!(matches!(
        queue.try_recv()?,
        Command::AddTag { thread_id, tag }
            if thread_id == session.thread_id && tag == next_tag
    ));
    let composer_focus = draft.read(app).focus_handle(app);
    window.focus(&composer_focus, app);
    draft.update(app, |input, cx| {
        let end = input.text().encode_utf16().count();
        input.replace_and_mark_text_in_range(Some(end..end), "zhong", None, window, cx);
    });
    ensure!(draft.read(app).composing());
    let composing_text = draft.read(app).text().to_owned();
    Arc::make_mut(&mut session.threads)
        .iter_mut()
        .find(|thread| thread.id == session.thread_id)
        .context("selected session missing")?
        .tags
        .push(next_tag);
    session.completed += 1;
    view.update(app, |chat, cx| chat.apply_session(session.clone(), cx));
    window.draw(app).clear(app);
    ensure!(view.read(app).tag_editor.is_none());
    ensure!(composer_focus.is_focused(window));
    ensure!(draft.read(app).composing());
    ensure!(draft.read(app).text() == composing_text);
    ensure!(view.read(app).session.error == chat_error);
    ensure!(view.read(app).session.streaming == streaming);
    ensure!(view.read(app).session.snapshot == snapshot);
    ensure!(Arc::ptr_eq(&view.read(app).session.messages, &messages));
    ensure!(draft.read(app).revision() > draft_revision);
    ensure!(Arc::ptr_eq(draft.read(app).parts(), &parts));
    ensure!(queue.is_empty());
    draft.update(app, |input, cx| {
        input.replace_text_in_range(None, "完成输入法组词", window, cx);
    });
    ensure!(composer_focus.is_focused(window));
    ensure!(!draft.read(app).composing());
    let committed_draft = draft.read(app).text().to_owned();
    let committed_revision = draft.read(app).revision();
    let tag_button_focus = view.read(app).tag_button_focus.clone();
    window.focus(&tag_button_focus, app);
    press("space", window, app)?;
    input = view
        .read(app)
        .tag_editor
        .as_ref()
        .map(|(_, input)| input.clone())
        .context("keyboard did not reopen tag input after successful addition")?;
    input.update(app, |input, cx| {
        input.replace_text_in_range(None, "焦点回归", window, cx);
    });
    press("enter", window, app)?;
    ensure!(matches!(
        queue.try_recv()?,
        Command::AddTag { thread_id, tag }
            if thread_id == session.thread_id && tag == "焦点回归"
    ));
    press("tab", window, app)?;
    ensure!(!input.read(app).focus_handle(app).is_focused(window));
    ensure!(view.read(app).tag_form_focus.contains_focused(window, app));
    Arc::make_mut(&mut session.threads)
        .iter_mut()
        .find(|thread| thread.id == session.thread_id)
        .context("selected session missing")?
        .tags
        .push("焦点回归".into());
    session.completed += 1;
    view.update(app, |chat, cx| chat.apply_session(session.clone(), cx));
    window.draw(app).clear(app);
    ensure!(view.read(app).tag_editor.is_none());
    ensure!(view.read(app).tag_button_focus.is_focused(window));
    ensure!(draft.read(app).text() == committed_draft);
    ensure!(draft.read(app).revision() == committed_revision);
    ensure!(Arc::ptr_eq(draft.read(app).parts(), &parts));
    ensure!(queue.is_empty());
    for tag in ["回执后编辑", "回执后组词", "回执后重提", "回执后重开"] {
        press("enter", window, app)?;
        input = view
            .read(app)
            .tag_editor
            .as_ref()
            .map(|(_, input)| input.clone())
            .context("keyboard did not open tag input for deferred-close regression")?;
        input.update(app, |input, cx| {
            input.replace_text_in_range(None, tag, window, cx);
        });
        press("enter", window, app)?;
        ensure!(matches!(
            queue.try_recv()?,
            Command::AddTag { thread_id, tag: submitted }
                if thread_id == session.thread_id && submitted == tag
        ));
        let submitted_editor = input.entity_id();
        let submitted_revision = input.read(app).revision();
        Arc::make_mut(&mut session.threads)
            .iter_mut()
            .find(|thread| thread.id == session.thread_id)
            .context("selected session missing")?
            .tags
            .push(tag.into());
        session.completed += 1;
        view.update(app, |chat, cx| chat.apply_session(session.clone(), cx));
        ensure!(
            view.read(app).tag_close_after_success == Some((submitted_editor, submitted_revision))
        );
        // Deliver the receipt, then act before rendering the next frame.
        match tag {
            "回执后编辑" => input.update(app, |input, cx| {
                input.replace_text_in_range(None, "新的输入", window, cx);
            }),
            "回执后组词" => input.update(app, |input, cx| {
                input.replace_and_mark_text_in_range(None, "gengxin", None, window, cx);
            }),
            "回执后重提" => {
                // GPUI draws dirty windows before routing keyboard events.
                // Call the shared submit callback to stay before the next frame.
                view.update(app, |chat, cx| chat.submit_tag(cx));
                ensure!(matches!(
                    queue.try_recv()?,
                    Command::AddTag { thread_id, tag: submitted }
                        if thread_id == session.thread_id && submitted == tag
                ));
                ensure!(input.read(app).revision() == submitted_revision);
                ensure!(view.read(app).pending_tag.is_some());
            }
            _ => {
                view.update(app, |chat, cx| {
                    chat.close_tag(window, cx);
                    chat.open_tag(&session.thread_id, window, cx);
                });
                input = view
                    .read(app)
                    .tag_editor
                    .as_ref()
                    .map(|(_, input)| input.clone())
                    .context("tag input was not reopened before deferred closure")?;
                input.update(app, |input, cx| {
                    input.replace_text_in_range(None, tag, window, cx);
                });
                ensure!(input.entity_id() != submitted_editor);
                ensure!(input.read(app).revision() == submitted_revision);
            }
        }
        let retained_text = input.read(app).text().to_owned();
        let retained_revision = input.read(app).revision();
        window.draw(app).clear(app);
        ensure!(
            view.read(app)
                .tag_editor
                .as_ref()
                .is_some_and(|(_, current)| current.entity_id() == input.entity_id()),
            "{tag} lost the newer tag editor"
        );
        ensure!(input.read(app).text() == retained_text);
        ensure!(input.read(app).revision() == retained_revision);
        ensure!(input.read(app).composing() == (tag == "回执后组词"));
        ensure!(input.read(app).focus_handle(app).is_focused(window));
        if tag == "回执后重提" {
            ensure!(view.read(app).pending_tag.is_some());
            session.completed += 1;
            view.update(app, |chat, cx| chat.apply_session(session.clone(), cx));
            window.draw(app).clear(app);
        } else {
            input.update(app, |input, cx| {
                input.replace_text_in_range(None, "保留输入", window, cx);
            });
            view.update(app, |chat, cx| chat.close_tag(window, cx));
            window.draw(app).clear(app);
        }
        ensure!(view.read(app).tag_editor.is_none());
        ensure!(view.read(app).tag_button_focus.is_focused(window));
        ensure!(queue.is_empty());
    }
    for tag in ["待保存时取消", "待保存时退出"] {
        window.focus(&tag_button_focus, app);
        press("enter", window, app)?;
        input = view
            .read(app)
            .tag_editor
            .as_ref()
            .map(|(_, input)| input.clone())
            .context("keyboard did not open tag input for pending dismissal")?;
        input.update(app, |input, cx| {
            input.replace_text_in_range(None, tag, window, cx);
        });
        press("enter", window, app)?;
        ensure!(matches!(
            queue.try_recv()?,
            Command::AddTag { thread_id, tag: submitted }
                if thread_id == session.thread_id && submitted == tag
        ));
        if tag == "待保存时取消" {
            press("tab", window, app)?;
            press("space", window, app)?;
        } else {
            press("escape", window, app)?;
        }
        ensure!(view.read(app).tag_editor.is_none());
        ensure!(view.read(app).pending_tag.is_some());
        Arc::make_mut(&mut session.threads)
            .iter_mut()
            .find(|thread| thread.id == session.thread_id)
            .context("selected session missing")?
            .tags
            .push(tag.into());
        session.completed += 1;
        view.update(app, |chat, cx| chat.apply_session(session.clone(), cx));
        window.draw(app).clear(app);
        ensure!(view.read(app).tag_editor.is_none());
        ensure!(view.read(app).pending_tag.is_none());
        ensure!(queue.is_empty());
    }
    ensure!(draft.read(app).text() == committed_draft);
    ensure!(draft.read(app).revision() == committed_revision);
    ensure!(Arc::ptr_eq(draft.read(app).parts(), &parts));
    Ok(())
}

fn check_tool_catalog(
    view: &Entity<NativeChat>,
    queue: &mut mpsc::Receiver<Command>,
    window: &mut Window,
    app: &mut App,
) -> Result<()> {
    let mut session = view.read(app).session.clone();
    session.tool_catalog_completed = u64::MAX;
    ensure!(
        window.viewport_size().width < px(COMPACT_WIDTH),
        "tool catalog regression expects the compact viewport"
    );
    let editor = view.read(app).composer.clone();
    let attachment = ContentPart::Text {
        text: "目录打开期间保留的附件".into(),
    };
    editor.update(app, |input, cx| {
        input.clear_if_unchanged(input.revision(), cx);
        input.replace_text_in_range(None, "目录打开期间保留的草稿", window, cx);
        input.add_parts(vec![attachment.clone()], cx);
    });

    let messages: Arc<[Message]> = vec![Message {
        role: Role::User,
        content: "目录打开期间保留的消息".into(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
    }]
    .into();
    let mut run = claw_api::RunSnapshot {
        thread_id: session.thread_id.clone(),
        request_id: "catalog-active-request".into(),
        run_id: "catalog-active-run".into(),
        trace_id: "catalog-active-trace".into(),
        agent_id: "catalog-test-agent".into(),
        snapshot_fingerprint: "catalog-test-snapshot".into(),
        state: RunLifecycleState::Running,
        sequence: 1,
        messages: Vec::new(),
        pending_action: None,
        error: None,
        recovery_required: false,
        ack_required: false,
        ecc: None,
        started_at: None,
        updated_at: None,
    };
    run.thread_id.clone_from(&session.thread_id);
    let active_run = Arc::new(run);
    session.messages = Arc::clone(&messages);
    session.streaming = "活动 run 的输出".into();
    session.snapshot = Some(Arc::clone(&active_run));
    session.busy = true;
    session.error = Some(Notice::Raw("目录打开期间保留的聊天错误".into()));
    view.update(app, |chat, cx| chat.apply_session(session.clone(), cx));
    window.refresh();
    window.draw(app).clear(app);
    view.update(app, |chat, cx| {
        chat.local_error = Some(Notice::Raw("目录期间保留的本地错误".into()));
        cx.notify();
    });
    let expected_session = session.clone();

    let focus = view.read(app).tool_catalog_focus.clone();
    window.focus(&focus, app);
    press("enter", window, app)?;
    ensure!(
        view.read(app).show_tool_catalog,
        "Enter did not open the tool catalog"
    );
    ensure!(view.read(app).tool_catalog_close_focus.is_focused(window));
    ensure!(matches!(queue.try_recv()?, Command::LoadToolCatalog));
    ensure!(
        queue.is_empty(),
        "opening the catalog queued duplicate loads"
    );
    let requested_catalog_count = view
        .read(app)
        .tool_catalog_requested_at
        .context("catalog completion counter was not recorded")?;
    ensure!(
        requested_catalog_count == u64::MAX,
        "the catalog request should capture the counter before wraparound"
    );
    // The catalog read was queued first. A later ordinary command may now be
    // pending while the UI awaits the catalog projection.
    view.update(app, |chat, cx| {
        chat.dispatched_at = Some(chat.session.completed);
        chat.composer
            .update(cx, |input, cx| input.set_switching(true, cx));
    });
    ensure_tool_catalog_state_label(window, "工具目录")?;
    ensure_tool_catalog_state_label(window, "正在加载工具目录")?;
    ensure_tool_catalog_state_not_label(window, "刷新工具目录")?;

    let draft_text = editor.read(app).text().to_owned();
    let draft_parts = Arc::clone(editor.read(app).parts());
    ensure!(draft_text == "目录打开期间保留的草稿");
    ensure!(draft_parts.as_slice() == [attachment]);
    ensure!(view.read(app).session.busy);
    ensure!(Arc::ptr_eq(
        view.read(app)
            .session
            .snapshot
            .as_ref()
            .context("active run was lost")?,
        &active_run
    ));
    ensure!(Arc::ptr_eq(&view.read(app).session.messages, &messages));
    ensure!(view.read(app).session.streaming == "活动 run 的输出");
    ensure!(
        render(
            view.read(app).session.locale,
            view.read(app).session.error.as_ref().unwrap()
        ) == "目录打开期间保留的聊天错误"
    );

    // A catalog load is independent from the normal command already pending.
    session.tool_catalog_loading = true;
    view.update(app, |chat, cx| chat.apply_session(session.clone(), cx));
    window.draw(app).clear(app);
    ensure!(
        view.read(app).tool_catalog_requested_at == Some(requested_catalog_count),
        "loading must remain pending until the catalog counter changes"
    );
    ensure_catalog_preserves_chat(
        view,
        &editor,
        &draft_text,
        &draft_parts,
        &expected_session,
        app,
    )?;

    // Wrap the catalog counter without advancing the normal command sequence.
    session.tool_catalog_completed = requested_catalog_count.wrapping_add(1);
    session.tool_catalog_loading = false;
    session.tool_catalog = Some(Vec::<claw_tools::ToolDescriptor>::new().into());
    view.update(app, |chat, cx| chat.apply_session(session.clone(), cx));
    window.draw(app).clear(app);
    ensure!(view.read(app).tool_catalog_requested_at.is_none());
    ensure!(
        view.read(app).dispatched_at == Some(session.completed),
        "catalog completion must not unlock the pending normal command"
    );
    ensure!(!editor.read(app).can_submit());
    ensure!(
        view.read(app)
            .session
            .tool_catalog
            .as_ref()
            .is_some_and(|items| items.is_empty())
    );
    ensure!(view.read(app).show_tool_catalog);
    ensure_tool_catalog_state_not_label(window, "正在加载工具目录")?;
    ensure_tool_catalog_state_label(window, "暂无可用工具")?;
    ensure_catalog_preserves_chat(
        view,
        &editor,
        &draft_text,
        &draft_parts,
        &expected_session,
        app,
    )?;
    // Queue another directory read before the normal command's receipt. Its
    // completion counter is independent in the reverse delivery order too.
    view.update(app, |chat, cx| chat.request_tool_catalog(cx));
    ensure!(matches!(queue.try_recv()?, Command::LoadToolCatalog));
    let refresh_requested_at = view
        .read(app)
        .tool_catalog_requested_at
        .context("refresh completion counter was not recorded")?;

    // Only the normal command's own receipt unlocks the composer and clears its
    // local error. It must leave the directory read pending.
    session.completed = session.completed.wrapping_add(1);
    view.update(app, |chat, cx| chat.apply_session(session.clone(), cx));
    window.draw(app).clear(app);
    ensure!(view.read(app).tool_catalog_requested_at == Some(refresh_requested_at));
    ensure!(view.read(app).dispatched_at.is_none());
    ensure!(editor.read(app).can_submit());
    ensure!(
        view.read(app).local_error.is_none(),
        "the normal command retains its error-clear behavior"
    );
    view.update(app, |chat, _| {
        chat.local_error = Some(Notice::Raw("目录期间保留的本地错误".into()));
    });
    session.tool_catalog_completed = refresh_requested_at.wrapping_add(1);
    view.update(app, |chat, cx| chat.apply_session(session.clone(), cx));
    window.draw(app).clear(app);
    ensure!(view.read(app).tool_catalog_requested_at.is_none());
    ensure!(
        render(
            view.read(app).locale,
            view.read(app).local_error.as_ref().unwrap()
        ) == "目录期间保留的本地错误"
    );
    ensure_tool_catalog_state_not_label(window, "正在刷新工具目录")?;

    // A watch update may combine both receipts before the UI reads the session.
    view.update(app, |chat, cx| chat.request_tool_catalog(cx));
    ensure!(matches!(queue.try_recv()?, Command::LoadToolCatalog));
    let combined_catalog_count = view
        .read(app)
        .tool_catalog_requested_at
        .context("combined receipt counter was not recorded")?;
    view.update(app, |chat, cx| {
        chat.dispatched_at = Some(chat.session.completed);
        chat.composer
            .update(cx, |input, cx| input.set_switching(true, cx));
    });
    session.completed = session.completed.wrapping_add(1);
    session.tool_catalog_completed = combined_catalog_count.wrapping_add(1);
    view.update(app, |chat, cx| chat.apply_session(session.clone(), cx));
    window.draw(app).clear(app);
    ensure!(view.read(app).tool_catalog_requested_at.is_none());
    ensure!(view.read(app).dispatched_at.is_none());
    ensure!(editor.read(app).can_submit());
    ensure!(
        view.read(app).local_error.is_none(),
        "combined receipts retain the normal command's error-clear behavior"
    );
    view.update(app, |chat, _| {
        chat.local_error = Some(Notice::Raw("目录期间保留的本地错误".into()));
    });
    press("escape", window, app)?;
    ensure!(!view.read(app).show_tool_catalog);
    ensure!(focus.is_focused(window));

    view.update(app, |chat, cx| {
        session.tool_catalog = None;
        session.tool_catalog_error = Some(Notice::Raw("目录读取失败".into()));
        chat.apply_session(session.clone(), cx);
    });
    window.draw(app).clear(app);
    press("enter", window, app)?;
    ensure!(view.read(app).show_tool_catalog);
    ensure!(
        queue.is_empty(),
        "an unavailable catalog retried without user input"
    );
    window.draw(app).clear(app);
    ensure_tool_catalog_state_label(window, "目录读取失败")?;
    ensure_tool_catalog_state_label(window, "工具目录不可用")?;
    ensure_tool_catalog_state_label(window, "重试加载工具目录")?;
    ensure_tool_catalog_state_not_label(window, "刷新工具目录")?;
    ensure_catalog_preserves_chat(
        view,
        &editor,
        &draft_text,
        &draft_parts,
        &expected_session,
        app,
    )?;
    press("enter", window, app)?;
    ensure!(!view.read(app).show_tool_catalog);
    ensure!(focus.is_focused(window));

    session.completed = session.completed.wrapping_add(1);
    session.tool_catalog_error = None;
    session.tool_catalog = Some(
        vec![claw_tools::ToolDescriptor {
            name: "catalog_probe".into(),
            description: format!(
                "目录状态回归工具。{}",
                "用于读取运行时目录的说明。".repeat(48)
            ),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "long_input": {
                        "type": "string",
                        "description": "x".repeat(1024)
                    }
                }
            }),
            category: "read_only".into(),
            requires_confirmation: false,
            source: "builtin".into(),
            required_capabilities: vec!["session-read".into()],
            semantics: claw_api::ToolSemantics {
                read_only: true,
                idempotent: true,
                external_side_effect: false,
                ..Default::default()
            },
        }]
        .into(),
    );
    view.update(app, |chat, cx| chat.apply_session(session.clone(), cx));
    window.draw(app).clear(app);
    press("enter", window, app)?;
    ensure!(view.read(app).show_tool_catalog);
    ensure!(queue.is_empty());
    window.draw(app).clear(app);
    ensure_tool_catalog_accessibility(window)?;
    ensure!(
        view.read(app).tool_catalog_scroll.max_offset().y > px(0.),
        "long tool details should remain inside a vertically scrollable catalog"
    );
    ensure!(
        view.read(app).tool_catalog_scroll.max_offset().x <= px(1.),
        "long tool details must not require horizontal scrolling"
    );
    let viewport = view.read(app).tool_catalog_scroll.bounds();
    ensure!(
        viewport.left() >= px(0.) && viewport.right() <= window.viewport_size().width,
        "catalog scroll port exceeds the compact window"
    );
    ensure_tool_catalog_state_label(window, "目录状态回归工具")?;
    ensure_catalog_preserves_chat(
        view,
        &editor,
        &draft_text,
        &draft_parts,
        &expected_session,
        app,
    )?;
    press("escape", window, app)?;
    ensure!(!view.read(app).show_tool_catalog);
    ensure!(focus.is_focused(window));
    ensure!(queue.is_empty());
    Ok(())
}

fn ensure_tool_catalog_state_label(window: &Window, label: &str) -> Result<()> {
    let tree = window
        .debug_a11y_tree_json()
        .context("GPUI accessibility tree unavailable in hidden-window test")?;
    ensure!(
        tree.contains(label),
        "accessibility tree omitted {label:?}: {tree}"
    );
    Ok(())
}

fn ensure_tool_catalog_accessibility(window: &Window) -> Result<()> {
    let tree: serde_json::Value = serde_json::from_str(
        &window
            .debug_a11y_tree_json()
            .context("GPUI accessibility tree unavailable in hidden-window test")?,
    )?;
    let nodes = tree
        .get("nodes")
        .and_then(serde_json::Value::as_object)
        .context("accessibility tree has no nodes object")?;
    let list_id = nodes
        .iter()
        .find(|(_, node)| {
            node.pointer("/aria/role")
                .and_then(serde_json::Value::as_str)
                == Some("List")
                && node
                    .pointer("/aria/label")
                    .and_then(serde_json::Value::as_str)
                    == Some("可用工具")
        })
        .map(|(id, _)| id.as_str())
        .context("accessibility tree omitted the tool catalog list")?;
    let list = nodes
        .get(list_id)
        .context("tool catalog list node is missing")?;
    let children = list
        .get("children")
        .and_then(serde_json::Value::as_array)
        .context("tool catalog list has no child items")?;
    ensure!(
        children.len() == 1,
        "expected one tool catalog item: {list}"
    );
    let item = nodes
        .get(
            children[0]
                .as_str()
                .context("tool catalog child ID is invalid")?,
        )
        .context("tool catalog item node is missing")?;
    ensure!(
        item.pointer("/aria/role")
            .and_then(serde_json::Value::as_str)
            == Some("ListItem"),
        "tool catalog child does not expose the ListItem role: {item}"
    );
    ensure!(
        item.pointer("/aria/label")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|label| {
                label.contains("catalog_probe")
                    && label.contains("read_only")
                    && label.contains("无需确认")
            }),
        "tool catalog item label omitted its name, category or confirmation state: {item}"
    );
    let description = item
        .pointer("/aria/description")
        .and_then(serde_json::Value::as_str)
        .context("tool catalog item has no accessible description")?;
    ensure!(
        description.starts_with("目录状态回归工具。"),
        "tool catalog item omitted its description: {item}"
    );
    let item_children = item
        .get("children")
        .and_then(serde_json::Value::as_array)
        .context("tool catalog item has no schema group")?;
    let (_, schema) = item_children
        .iter()
        .filter_map(|child| {
            let id = child.as_str()?;
            nodes.get(id).map(|node| (id, node))
        })
        .find(|(_, node)| {
            node.pointer("/aria/label")
                .and_then(serde_json::Value::as_str)
                == Some("参数 schema")
        })
        .context("tool catalog schema group is missing")?;
    ensure!(
        schema
            .pointer("/aria/role")
            .and_then(serde_json::Value::as_str)
            == Some("Group")
            && schema
                .pointer("/aria/label")
                .and_then(serde_json::Value::as_str)
                == Some("参数 schema"),
        "tool parameter schema is missing its accessible group semantics: {schema}"
    );
    ensure!(
        schema
            .pointer("/aria/description")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|description| description.contains("long_input")),
        "tool parameter schema is not available in the accessibility tree: {schema}"
    );
    Ok(())
}

fn ensure_tool_catalog_state_not_label(window: &Window, label: &str) -> Result<()> {
    let tree = window
        .debug_a11y_tree_json()
        .context("GPUI accessibility tree unavailable in hidden-window test")?;
    ensure!(
        !tree.contains(label),
        "accessibility tree retained stale state {label:?}"
    );
    Ok(())
}

fn ensure_catalog_preserves_chat(
    view: &Entity<NativeChat>,
    editor: &Entity<Composer>,
    draft_text: &str,
    draft_parts: &Arc<Vec<ContentPart>>,
    expected_session: &Session,
    app: &App,
) -> Result<()> {
    ensure!(editor.read(app).text() == draft_text);
    ensure!(Arc::ptr_eq(editor.read(app).parts(), draft_parts));
    ensure!(view.read(app).session.thread_id == expected_session.thread_id);
    ensure!(view.read(app).session.busy == expected_session.busy);
    ensure!(Arc::ptr_eq(
        view.read(app)
            .session
            .snapshot
            .as_ref()
            .context("active run was lost")?,
        expected_session
            .snapshot
            .as_ref()
            .context("expected active run is missing")?
    ));
    ensure!(Arc::ptr_eq(
        &view.read(app).session.messages,
        &expected_session.messages
    ));
    ensure!(view.read(app).session.streaming == expected_session.streaming);
    ensure!(view.read(app).session.error == expected_session.error);
    ensure!(view.read(app).session.thread_error == expected_session.thread_error);
    ensure!(
        render(
            view.read(app).locale,
            view.read(app).local_error.as_ref().unwrap()
        ) == "目录期间保留的本地错误"
    );
    Ok(())
}

#[test]
#[ignore = "requires a Windows desktop and a graphics device"]
fn hidden_window_memory_search_uses_its_own_queue_and_discards_stale_results() -> Result<()> {
    let (done, result) = std::sync::mpsc::sync_channel::<Result<()>>(1);
    Application::with_platform(platform()?).run(move |cx| {
        bind_keys(cx);
        let (commands, command_queue) = mpsc::channel(1);
        let (memory_queries, mut memory_queue) = mpsc::channel(1);
        let mut session = Session::default();
        session.thread_id = "memory-search-test".into();
        let (_updates, receiver) = watch::channel(session);
        let view = cx.new(|cx| NativeChat::new(commands, receiver, memory_queries, cx));
        let root = view.clone();
        let opening = cx.open_window(
            WindowOptions {
                show: false,
                focus: false,
                ..Default::default()
            },
            move |_, _| root,
        );
        cx.spawn(async move |cx| {
            let check: Result<()> =
                async {
                    let window = AnyWindowHandle::from(opening.await?);
                    let editor = view.read_with(cx, |chat, _| chat.composer.clone());
                    window.update(cx, |_, window, app| -> Result<()> {
                        let focus = editor.read(app).focus_handle(app);
                        window.focus(&focus, app);
                        window.draw(app).clear(app);
                        view.update(app, |chat, cx| chat.open_memory_search(window, cx));
                        window.draw(app).clear(app);
                        // Drain the source-stats request issued when the panel opens.
                        if let Ok(source) = memory_queue.try_recv() {
                            let super::memory::MemoryRequest::Source { response } = source else {
                                anyhow::bail!("expected source request");
                            };
                            let _ = response.send(Ok(super::memory::MemorySourceStats {
                                long_term: 0,
                                db_path: "test".into(),
                            }));
                        }
                        let browser = view
                            .read(app)
                            .memory_search
                            .as_ref()
                            .context("memory panel did not open")?;
                        ensure!(browser.input.read(app).focus_handle(app).is_focused(window));
                        Ok(())
                    })??;

                    view.update(cx, |chat, cx| chat.submit_memory_search(cx));
                    ensure!(view.read_with(cx, |chat, _| matches!(
                        chat.memory_search.as_ref().map(|browser| &browser.state),
                        Some(super::memory::SearchState::Error(_))
                    )));
                    ensure!(command_queue.is_empty());

                    let input = view
                        .read_with(cx, |chat, _| {
                            chat.memory_search
                                .as_ref()
                                .map(|browser| browser.input.clone())
                        })
                        .context("memory search input missing")?;
                    window.update(cx, |_, window, app| -> Result<()> {
                        input.update(app, |input, cx| {
                            input.replace_text_in_range(None, " 记忆 ", window, cx)
                        });
                        press("enter", window, app)
                    })??;
                    let first = memory_queue
                        .recv()
                        .await
                        .context("memory query was not submitted")?;
                    let super::memory::MemoryRequest::Search { query, response } = first else {
                        anyhow::bail!("expected search request")
                    };
                    ensure!(query == "记忆");
                    ensure!(
                        command_queue.is_empty(),
                        "memory search entered the session queue"
                    );
                    ensure!(view.read_with(cx, |chat, _| matches!(
                        chat.memory_search.as_ref().map(|browser| &browser.state),
                        Some(super::memory::SearchState::Loading)
                    )));

                    response
                        .send(Ok(vec![claw_api::SearchResult {
                            entry: claw_api::MemoryEntry {
                                id: "memory-1".into(),
                                content: "可见的记忆结果".into(),
                                metadata: claw_api::MemoryMetadata {
                                    source: "test".into(),
                                    timestamp: chrono::Utc::now(),
                                    tags: vec!["回归".into()],
                                    importance: 0.8,
                                },
                                embedding: None,
                            },
                            score: 0.75,
                        }]))
                        .map_err(|_| anyhow::anyhow!("memory response receiver was dropped"))?;
                    for _ in 0..20 {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(10))
                            .await;
                        if view.read_with(cx, |chat, _| matches!(
                        chat.memory_search.as_ref().map(|browser| &browser.state),
                        Some(super::memory::SearchState::Results(results)) if results.len() == 1
                    )) {
                        break;
                    }
                    }
                    ensure!(view.read_with(cx, |chat, _| matches!(
                        chat.memory_search.as_ref().map(|browser| &browser.state),
                        Some(super::memory::SearchState::Results(results))
                            if results[0].entry.content == "可见的记忆结果"
                    )));

                    window.update(cx, |_, window, app| -> Result<()> {
                        let range = 0..input.read(app).text().encode_utf16().count();
                        input.update(app, |input, cx| {
                            input.replace_text_in_range(Some(range), "旧查询", window, cx)
                        });
                        press("enter", window, app)
                    })??;
                    let stale = memory_queue
                        .recv()
                        .await
                        .context("second memory query was not submitted")?;
                    let super::memory::MemoryRequest::Search { response, .. } = stale else {
                        anyhow::bail!("expected search request")
                    };
                    window.update(cx, |_, window, app| -> Result<()> {
                        let range = 0..input.read(app).text().encode_utf16().count();
                        input.update(app, |input, cx| {
                            input.replace_text_in_range(Some(range), "新查询", window, cx)
                        });
                        Ok(())
                    })??;
                    response
                        .send(Ok(Vec::new()))
                        .map_err(|_| anyhow::anyhow!("stale response receiver was dropped"))?;
                    for _ in 0..20 {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(10))
                            .await;
                        if view.read_with(cx, |chat, _| {
                            matches!(
                                chat.memory_search.as_ref().map(|browser| &browser.state),
                                Some(super::memory::SearchState::Idle)
                            )
                        }) {
                            break;
                        }
                    }
                    ensure!(view.read_with(cx, |chat, app| {
                        matches!(
                            chat.memory_search.as_ref().map(|browser| &browser.state),
                            Some(super::memory::SearchState::Idle)
                        ) && chat
                            .memory_search
                            .as_ref()
                            .is_some_and(|browser| browser.input.read(app).text() == "新查询")
                    }));

                    window.update(cx, |_, window, app| -> Result<()> {
                        press("escape", window, app)?;
                        ensure!(view.read(app).memory_search.is_none());
                        ensure!(editor.read(app).focus_handle(app).is_focused(window));
                        Ok(())
                    })??;
                    ensure!(memory_queue.is_empty());
                    ensure!(command_queue.is_empty());
                    Ok(())
                }
                .await;
            let _ = done.send(check);
            cx.update(|app| app.quit());
        })
        .detach();
    });
    result.recv()?
}

#[test]
#[ignore = "requires a Windows desktop and a graphics device"]
fn hidden_window_submits_once_and_preserves_newer_edits() -> Result<()> {
    let (done, result) = std::sync::mpsc::sync_channel::<Result<()>>(1);
    Application::with_platform(platform()?).run(move |cx| {
        bind_keys(cx);
        let (commands, mut queue) = mpsc::channel(1);
        let (memory_queries, _memory_worker) = mpsc::channel(1);
        let mut session = Session::default();
        session.thread_id = "test-thread".into();
        session.locale = super::i18n::Locale::ZhCn;
        let (_updates, receiver) = watch::channel(session.clone());
        let view = cx.new(|cx| NativeChat::new(commands, receiver, memory_queries, cx));
        view.update(cx, |chat, cx| {
            chat.locale = super::i18n::Locale::ZhCn;
            chat.composer
                .update(cx, |input, _| input.set_locale(super::i18n::Locale::ZhCn));
        });
        let root = view.clone();
        let opening = cx.open_window(
            WindowOptions {
                show: false,
                focus: false,
                ..Default::default()
            },
            move |_, _| root,
        );
        cx.spawn(async move |cx| {
            let check: Result<()> = async {
                let window = AnyWindowHandle::from(opening.await?);
                let editor = view.read_with(cx, |chat, _| chat.composer.clone());
                window.update(cx, |_, window, app| -> Result<()> {
                    let focus = editor.read(app).focus_handle(app);
                    window.focus(&focus, app);
                    window.draw(app).clear(app);
                    ensure!(focus.is_focused(window));
                    window.dispatch_keystroke(Keystroke::parse("tab")?, app);
                    window.draw(app).clear(app);
                    ensure!(!focus.is_focused(window), "Tab did not leave composer");
                    window.dispatch_keystroke(Keystroke::parse("shift-tab")?, app);
                    window.draw(app).clear(app);
                    ensure!(
                        focus.is_focused(window),
                        "Shift+Tab did not return to composer"
                    );
                    Ok(())
                })??;

                for edit_after_send in [false, true] {
                    let enter = Keystroke::parse("enter")?;
                    window.update(cx, |_, window, app| {
                        editor.update(app, |input, cx| {
                            input.replace_text_in_range(None, " 你好\n", window, cx);
                        });
                        window.draw(app).clear(app);
                        window.dispatch_keystroke(enter.clone(), app);
                    })?;
                    let Command::Send {
                        thread_id,
                        draft_id,
                        text,
                        parts,
                        agent_id: _,
                    } = queue.try_recv()?
                    else {
                        anyhow::bail!("Enter did not submit the draft");
                    };
                    ensure!(thread_id == session.thread_id && text == "你好" && parts.is_empty());
                    ensure!(!draft_id.is_empty() && queue.is_empty());
                    session.error = Some(Notice::Raw("definitely not admitted".into()));
                    session.rejected_draft = Some(draft_id.clone());
                    session.completed += 1;
                    view.update(cx, |chat, cx| chat.apply_session(session.clone(), cx));
                    ensure!(editor.read_with(cx, |input, _| input.text() == " 你好\n"));

                    window.update(cx, |_, window, app| {
                        window.dispatch_keystroke(enter.clone(), app);
                    })?;
                    let Command::Send {
                        thread_id: retry_thread,
                        draft_id: retry_id,
                        text: retry_text,
                        ..
                    } = queue.try_recv()?
                    else {
                        anyhow::bail!("the rejected draft could not be resubmitted");
                    };
                    ensure!(retry_thread == session.thread_id && retry_text == "你好");
                    ensure!(!retry_id.is_empty() && retry_id != draft_id && queue.is_empty());

                    window.update(cx, |_, window, app| {
                        window.dispatch_keystroke(enter.clone(), app);
                        if edit_after_send {
                            editor.update(app, |input, cx| {
                                input.replace_text_in_range(None, "新内容", window, cx);
                            });
                        }
                    })?;
                    ensure!(queue.is_empty(), "duplicate command before admission");
                    session.error = None;
                    session.completed += 1;
                    session.rejected_draft = None;
                    session.accepted_draft = Some(retry_id);
                    view.update(cx, |chat, cx| chat.apply_session(session.clone(), cx));
                    let expected = if edit_after_send {
                        " 你好\n新内容"
                    } else {
                        ""
                    };
                    ensure!(editor.read_with(cx, |input, _| input.text() == expected));
                }
                let original = session.thread_id.clone();
                let attachment = ContentPart::FileText {
                    name: "说明.md".into(),
                    media_type: "text/markdown".into(),
                    text: "原始文件".into(),
                };
                let old_revision = editor.read_with(cx, |input, _| input.revision());
                view.update(cx, |chat, cx| {
                    chat.apply_files(&original, old_revision, Ok(vec![attachment.clone()]), cx);
                    session.thread_id = "other-thread".into();
                    chat.apply_session(session.clone(), cx);
                    chat.apply_files(&original, old_revision, Ok(vec![attachment.clone()]), cx);
                });
                ensure!(editor.read_with(cx, |input, _| input.can_restore()));
                let revision = editor.read_with(cx, |input, _| input.revision());
                view.update(cx, |chat, cx| {
                    chat.apply_files(
                        &session.thread_id,
                        revision,
                        Ok(vec![attachment.clone()]),
                        cx,
                    );
                });
                window.update(cx, |_, window, app| -> Result<()> {
                    window.draw(app).clear(app);
                    window.dispatch_keystroke(Keystroke::parse("enter")?, app);
                    Ok(())
                })??;
                let Command::Send {
                    thread_id,
                    draft_id,
                    text,
                    parts,
                    agent_id: _,
                } = queue.try_recv()?
                else {
                    anyhow::bail!("attachment-only input was not submitted");
                };
                ensure!(thread_id == session.thread_id && text.is_empty());
                ensure!(parts.as_slice() == std::slice::from_ref(&attachment));
                session.accepted_draft = Some(draft_id);
                session.completed += 1;
                view.update(cx, |chat, cx| chat.apply_session(session.clone(), cx));
                ensure!(editor.read_with(cx, |input, _| input.can_restore()));
                session.thread_id = original;
                view.update(cx, |chat, cx| chat.apply_session(session.clone(), cx));
                ensure!(
                    editor.read_with(cx, |input, _| input.text() == " 你好\n新内容"
                        && input.parts().as_slice() == std::slice::from_ref(&attachment))
                );
                window.update(cx, |_, window, app| -> Result<()> {
                    let focus = editor.read(app).focus_handle(app);
                    window.focus(&focus, app);
                    window.refresh();
                    window.draw(app).clear(app);
                    press("shift-tab", window, app)?;
                    press("shift-tab", window, app)?;
                    press("enter", window, app)?;
                    ensure!(
                        editor.read(app).parts().is_empty(),
                        "remove did not activate"
                    );
                    ensure!(focus.is_focused(window), "lost focus after removal");
                    press("tab", window, app)?;
                    ensure!(!focus.is_focused(window));
                    press("shift-tab", window, app)?;
                    ensure!(focus.is_focused(window));
                    Ok(())
                })??;

                let retry = Command::RetryOriginal {
                    thread_id: session.thread_id.clone(),
                    request_id: "original-request".into(),
                };
                ensure!(view.update(cx, |chat, cx| chat.dispatch(retry.clone(), cx)));
                let Command::RetryOriginal {
                    thread_id,
                    request_id,
                } = queue.try_recv()?
                else {
                    anyhow::bail!("retry did not submit the original request");
                };
                ensure!(thread_id == session.thread_id && request_id == "original-request");
                // Drain the queue first so its capacity cannot mask duplicate dispatch.
                ensure!(!view.update(cx, |chat, cx| chat.dispatch(retry, cx)));
                ensure!(queue.is_empty(), "duplicate retry before reconciliation");
                session.completed += 1;
                view.update(cx, |chat, cx| chat.apply_session(session.clone(), cx));

                // Busy and final projections can be coalesced by the watch channel.
                // Protect the draft from dispatch until either success or failure.
                for failed in [true, false] {
                    let source = session.thread_id.clone();
                    let before = editor.read_with(cx, |input, _| input.revision());
                    ensure!(view.update(cx, |chat, cx| {
                        chat.dispatch(Command::Select("next".into()), cx)
                    }));
                    ensure!(matches!(queue.try_recv()?, Command::Select(id) if id == "next"));
                    if !failed {
                        session.busy = true;
                        view.update(cx, |chat, cx| chat.apply_session(session.clone(), cx));
                    }
                    window.update(cx, |_, window, app| {
                        editor.update(app, |input, cx| {
                            input.replace_and_mark_text_in_range(None, "zhong", None, window, cx);
                            let escaped =
                                "\u{1}".repeat(claw_api::MAX_MULTIMODAL_INPUT_BYTES / 6 + 1);
                            input.replace_text_in_range(None, &escaped, window, cx);
                        });
                    })?;
                    ensure!(editor.read_with(cx, |input, _| input.revision() == before
                        && !input.can_submit()));
                    session.busy = false;
                    session.completed += 1;
                    if !failed {
                        session.thread_id = "next".into();
                    }
                    view.update(cx, |chat, cx| chat.apply_session(session.clone(), cx));
                    if !failed {
                        ensure!(editor.read_with(cx, |input, _| input.can_restore()
                            && input.check_switch("third").is_ok()));
                        session.thread_id = source;
                        view.update(cx, |chat, cx| chat.apply_session(session.clone(), cx));
                    }
                    ensure!(editor.read_with(cx, |input, _| input.can_submit()
                        && input.text() == " 你好\n新内容"));
                }
                // Hidden Win32 windows have no usable initial client size. Wait for
                // the asynchronous resize before checking actual item bounds.
                let target = size(px(375.), px(320.));
                let resized = |actual: gpui::Size<gpui::Pixels>| {
                    (actual.width - target.width).abs() < px(1.)
                        && (actual.height - target.height).abs() < px(1.)
                };
                window.update(cx, |_, window, _| window.resize(target))?;
                for _ in 0..40 {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(25))
                        .await;
                    let actual = window.update(cx, |_, window, _| window.viewport_size())?;
                    if resized(actual) {
                        break;
                    }
                }
                window.update(cx, |_, window, app| -> Result<()> {
                    let actual = window.viewport_size();
                    ensure!(resized(actual), "unexpected viewport {actual:?}");
                    check_compact_navigation(&view, &mut queue, attachment, window, app)?;
                    check_thread_search(&view, &mut queue, window, app)
                })??;
                let wide_target = size(px(960.), px(720.));
                let wide_resized = |actual: gpui::Size<gpui::Pixels>| {
                    (actual.width - wide_target.width).abs() < px(1.)
                        && (actual.height - wide_target.height).abs() < px(1.)
                };
                window.update(cx, |_, window, _| window.resize(wide_target))?;
                for _ in 0..40 {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(25))
                        .await;
                    let actual = window.update(cx, |_, window, _| window.viewport_size())?;
                    if wide_resized(actual) {
                        break;
                    }
                }
                window.update(cx, |_, window, app| -> Result<()> {
                    ensure!(wide_resized(window.viewport_size()));
                    check_session_tags(&view, &mut queue, window, app)
                })??;
                window.update(cx, |_, window, _| window.resize(target))?;
                for _ in 0..40 {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(25))
                        .await;
                    let actual = window.update(cx, |_, window, _| window.viewport_size())?;
                    if resized(actual) {
                        break;
                    }
                }
                window.update(cx, |_, window, app| -> Result<()> {
                    ensure!(resized(window.viewport_size()));
                    check_message_notes(&view, window, app)
                })??;
                window.update(cx, |_, window, app| -> Result<()> {
                    check_tool_catalog(&view, &mut queue, window, app)
                })??;
                ensure!(queue.is_empty());
                Ok(())
            }
            .await;
            let _ = done.send(check);
            cx.update(|app| app.quit());
        })
        .detach();
    });
    result.recv()?
}

#[test]
#[ignore = "requires a Windows desktop and a graphics device"]
fn hidden_window_workspace_panel_opens_with_focus_and_escape_closes() -> Result<()> {
    let (done, result) = std::sync::mpsc::sync_channel::<Result<()>>(1);
    Application::with_platform(platform()?).run(move |cx| {
        bind_keys(cx);
        let (commands, queue) = mpsc::channel(1);
        let (memory_queries, _memory_worker) = mpsc::channel(1);
        let mut session = Session::default();
        session.thread_id = "workspace-test".into();
        let (_updates, receiver) = watch::channel(session);
        let view = cx.new(|cx| NativeChat::new(commands, receiver, memory_queries, cx));
        let root = view.clone();
        let opening = cx.open_window(
            WindowOptions {
                show: false,
                focus: false,
                ..Default::default()
            },
            move |_, _| root,
        );
        cx.spawn(async move |cx| {
            let check: Result<()> = async {
                let window = AnyWindowHandle::from(opening.await?);
                window.update(cx, |_, window, app| -> Result<()> {
                    let button = view.read(app).workspace_button_focus.clone();
                    window.focus(&button, app);
                    window.draw(app).clear(app);
                    press("enter", window, app)?;
                    ensure!(
                        view.read(app).workspace_panel.is_some(),
                        "Enter did not open the workspace panel"
                    );
                    ensure!(
                        view.read(app).workspace_close_focus.is_focused(window),
                        "workspace panel did not focus its close control"
                    );
                    let composer = view.read(app).composer.read(app).focus_handle(app);
                    // Tab moves focus to another in-panel control; it must not leak
                    // back to the composer while the panel is open.
                    press("tab", window, app)?;
                    ensure!(
                        view.read(app).workspace_panel.is_some(),
                        "Tab closed the workspace panel"
                    );
                    ensure!(
                        !composer.is_focused(window),
                        "Tab leaked focus back to the composer"
                    );
                    // Escape closes the panel and restores the previous focus.
                    press("escape", window, app)?;
                    ensure!(
                        view.read(app).workspace_panel.is_none(),
                        "Escape did not close the workspace panel"
                    );
                    ensure!(
                        view.read(app).workspace_button_focus.is_focused(window),
                        "focus was not restored after closing the workspace panel"
                    );
                    Ok(())
                })??;
                ensure!(queue.is_empty());
                Ok(())
            }
            .await;
            let _ = done.send(check);
            cx.update(|app| app.quit());
        })
        .detach();
    });
    result.recv()?
}
