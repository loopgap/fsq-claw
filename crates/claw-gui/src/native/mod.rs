//! First native GPUI chat slice backed by the shared runtime facade.

// Release Windows builds link as the GUI subsystem so launching the binary
// does not keep a console window alongside the GPUI main window. Debug builds
// keep the console for diagnostics; `cargo test` runs inside its own terminal
// and is unaffected.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod agents;
mod attachments;
mod composer;
mod diagnostics;
mod i18n;
mod memory;
mod notes;
mod packaging;
mod panels;
mod search;
mod session;
mod settings;
mod settings_schema;
mod single_instance;
mod theme;
mod tool_run;
mod view;
#[cfg(all(test, windows))]
mod windows_tests;
mod workspace;

use std::{cell::Cell, rc::Rc, sync::Arc};

use anyhow::{Context as _, Result};
use claw_api::{ContentPart, Message, MessageContent, Role, RunLifecycleState};
use claw_runtime::RuntimeProfile;
#[cfg(target_os = "macos")]
use gpui::ActivationPolicy;
use gpui::{
    App, Application, Bounds, Context, Entity, ExternalPaths, Focusable, InteractiveElement,
    KeyBinding, PathPromptOptions, Render, Role as UiRole, SharedString,
    StatefulInteractiveElement, Window, WindowBounds, WindowOptions, actions, div, prelude::*, px,
    rgb, size,
};
use tokio::{
    runtime::Runtime,
    sync::{Notify, mpsc, watch},
};

use claw_gui::{
    desktop::{GuiRuntime, runtime_config_root},
    logging,
};
use composer::{Composer, Submit};
use diagnostics::{DiagnosticsPanel, DiagnosticsRequest};
use memory::{MemoryBrowser, MemoryRequest};
use notes::Notes;
use search::ThreadSearch;
use session::{Command, CompressionState, ContextPreview, Session};
use view::ThreadAction;
use workspace::{WorkspacePanel, WorkspaceRequest};

const WINDOW_TITLE: &str = "FSQ Claw";
const COMPACT_WIDTH: f32 = 720.;

actions!(native_chat, [FocusNext, FocusPrevious, SearchThreads]);

fn bind_keys(cx: &mut App) {
    Composer::bind_keys(cx);
    cx.bind_keys([
        KeyBinding::new("tab", FocusNext, Some("NativeChat")),
        KeyBinding::new("shift-tab", FocusPrevious, Some("NativeChat")),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-k"
            } else {
                "ctrl-k"
            },
            SearchThreads,
            Some("NativeChat"),
        ),
    ]);
}

fn platform() -> Result<Rc<dyn gpui::Platform>> {
    #[cfg(target_os = "windows")]
    {
        Ok(Rc::new(
            gpui_platform_windows::WindowsPlatform::new(false)
                .context("初始化 Windows 图形平台失败")?,
        ))
    }

    #[cfg(not(target_os = "windows"))]
    {
        Ok(gpui_platform::current_platform(false))
    }
}

fn start_runtime(executor: &Runtime) -> Result<Arc<GuiRuntime>> {
    let config_root = runtime_config_root().context("定位 Claw 配置目录失败")?;
    std::env::set_current_dir(&config_root)
        .with_context(|| format!("切换工作目录失败：{}", config_root.display()))?;
    let runtime = executor.block_on(async {
        let runtime = Arc::new(GuiRuntime::start(&config_root, RuntimeProfile::PcAgent).await?);
        logging::install(Arc::clone(runtime.log_manager()));
        if let Err(error) = runtime.initialize().await {
            if let Err(shutdown_error) = runtime.shutdown().await {
                tracing::error!(%shutdown_error, "启动失败后关闭 Claw runtime 失败");
            }
            return Err(error).context("恢复 Claw 运行状态失败");
        }
        Ok::<_, anyhow::Error>(runtime)
    })?;
    Ok(runtime)
}

/// Bring the owning window to the foreground and focus its composer. Used by
/// the Dock reopen handler and the single-instance wake channel.
fn focus_window(view: &Entity<NativeChat>, cx: &mut App) {
    cx.activate(true);
    if let Some(window) = cx.windows().into_iter().next() {
        let _ = window.update(cx, |_, window, cx| {
            window.focus(&view.read(cx).composer.read(cx).focus_handle(cx), cx);
        });
    }
}

fn run(notify: Arc<Notify>) -> Result<()> {
    let app = Application::with_platform(platform()?);
    let executor = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("claw-gpui-runtime")
        .build()
        .context("创建 Claw 异步运行时失败")?;
    let runtime = start_runtime(&executor)?;
    let handle = executor.handle().clone();
    let window_runtime = Arc::clone(&runtime);
    let open_error = Rc::new(Cell::new(None));
    let failure = Rc::clone(&open_error);

    // Shared slot so the Dock reopen handler can reach the root view after the
    // app callback has constructed it.
    let view_handle: Rc<Cell<Option<Entity<NativeChat>>>> = Rc::new(Cell::new(None));
    let reopen_handle = Rc::clone(&view_handle);
    app.on_reopen(move |cx| {
        if let Some(view) = reopen_handle.take() {
            focus_window(&view, cx);
            reopen_handle.set(Some(view));
        }
    });

    app.run(move |cx: &mut App| {
        bind_keys(cx);
        #[cfg(target_os = "macos")]
        cx.set_activation_policy(ActivationPolicy::Regular);
        let (commands, receiver) = session::connect(Arc::clone(&window_runtime), &handle);
        let memory_queries = memory::connect(Arc::clone(&window_runtime), &handle);
        let diagnostics_queries = diagnostics::connect(Arc::clone(&window_runtime), &handle);
        let settings_queries = settings::connect(Arc::clone(&window_runtime), &handle);
        let agents_queries = agents::connect(Arc::clone(&window_runtime), &handle);
        let workspace_queries = workspace::connect(Arc::clone(&window_runtime), &handle);
        let view = cx.new(|cx| NativeChat::new(commands, receiver, memory_queries, cx));
        view_handle.set(Some(view.clone()));
        view.update(cx, |chat, _| {
            chat.diagnostics_queries = Some(diagnostics_queries);
            chat.settings_queries = Some(settings_queries);
            chat.agents_queries = Some(agents_queries);
            chat.workspace_queries = Some(workspace_queries);
        });
        // Bootstrap the durable locale from the facade projection once; panel
        // responses refresh it on the same snapshot read-back path. No second
        // locale copy is kept on the native side.
        let bootstrap_runtime = Arc::clone(&window_runtime);
        let bootstrap_view = view.clone();
        cx.spawn(async move |cx| {
            let locale_code = bootstrap_runtime
                .facade()
                .current_snapshot()
                .config
                .gui
                .locale
                .clone();
            cx.update(|cx| {
                bootstrap_view.update(cx, |chat, cx| {
                    chat.locale = i18n::Locale::from_config(&locale_code);
                    chat.composer
                        .update(cx, |composer, _| composer.set_locale(chat.locale));
                });
            });
        })
        .detach();
        // Single-instance wake: a second launch asks the primary to focus its
        // existing window instead of starting a second runtime.
        let wake_notify = Arc::clone(&notify);
        let wake_handle = Rc::clone(&view_handle);
        cx.spawn(async move |cx| {
            loop {
                wake_notify.notified().await;
                cx.update(|cx| {
                    if let Some(view) = wake_handle.take() {
                        focus_window(&view, cx);
                        wake_handle.set(Some(view));
                    }
                });
            }
        })
        .detach();
        let window = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1080.), px(760.)),
                    cx,
                ))),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some(SharedString::from(WINDOW_TITLE)),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                window.focus(&view.read(cx).composer.read(cx).focus_handle(cx), cx);
                view
            },
        );
        cx.spawn(async move |cx| match window.await {
            Ok(_) => cx.update(|cx| cx.activate(true)),
            Err(error) => {
                failure.set(Some(error));
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.on_app_quit(move |_| {
            let _ = window_runtime.begin_shutdown();
            std::future::ready(())
        })
        .detach();
    });
    // GPUI's quit observers have a shorter deadline than the facade's drain budget.
    let shutdown = executor.block_on(runtime.shutdown());
    if let Some(error) = open_error.take() {
        if let Err(shutdown_error) = shutdown {
            tracing::error!(%shutdown_error, "开窗失败后关闭 Claw runtime 失败");
        }
        return Err(error).context("打开 Claw 窗口失败");
    }
    shutdown.context("关闭 Claw runtime 失败")
}

fn main() {
    let instance = match single_instance::acquire() {
        Ok(lock) => lock,
        Err(error) => {
            let _ = logging::record_startup_error(&error.into());
            std::process::exit(1);
        }
    };
    if instance.is_secondary() {
        // Another reachable instance already owns the single instance; it was
        // asked to focus its window, so this process exits without starting a
        // second runtime.
        #[cfg(debug_assertions)]
        eprintln!("Claw GPUI 已在运行，已唤起既有窗口");
        return;
    }
    let notify = instance
        .notify()
        .expect("primary instance holds the wake slot");
    if let Err(error) = run(notify) {
        // GUI-subsystem release builds have no console; persist the fatal
        // startup failure so it stays observable. Debug builds keep stderr.
        // If persistence fails, retain the original stderr/exit-code semantics.
        match logging::record_startup_error(&error) {
            Ok(path) => {
                #[cfg(debug_assertions)]
                eprintln!(
                    "Claw GPUI 运行失败：{error:#}（已记录至：{}）",
                    path.display()
                );
                #[cfg(not(debug_assertions))]
                let _ = path;
            }
            Err(write_error) => {
                eprintln!("Claw GPUI 运行失败：{error:#}（启动错误落盘失败：{write_error}）");
            }
        }
        std::process::exit(1);
    }
}

struct NativeChat {
    commands: mpsc::Sender<Command>,
    memory_queries: mpsc::Sender<MemoryRequest>,
    session: Session,
    composer: Entity<Composer>,
    tag_editor: Option<(String, Entity<Composer>)>,
    pending_tag: Option<(String, String, u64)>,
    thread_actions: Option<view::ThreadActions>,
    thread_action_focus: gpui::FocusHandle,
    notes: Notes,
    search: Option<ThreadSearch>,
    pending_draft: Option<(String, u64)>,
    dispatched_at: Option<u64>,
    target_agent: Option<String>,
    /// Last durable locale read back from the facade projection; defaults to
    /// English until the first snapshot arrives. This is a read of the same
    /// durable config.gui.locale projection, not a second locale source.
    locale: i18n::Locale,
    /// Appearance preference read back from the durable `config.gui.theme`
    /// projection; `System` defers to the OS window appearance.
    theme_preference: theme::ThemePreference,
    local_error: Option<i18n::Notice>,
    preparing: bool,
    show_threads: bool,
    sidebar_collapsed: bool,
    history: gpui::ScrollHandle,
    threads: gpui::ScrollHandle,
    files: gpui::ScrollHandle,
    sidebar_focus: gpui::FocusHandle,
    search_focus: gpui::FocusHandle,
    tag_button_focus: gpui::FocusHandle,
    tag_form_focus: gpui::FocusHandle,
    tag_previous_focus: Option<gpui::FocusHandle>,
    tag_close_after_success: Option<(gpui::EntityId, u64)>,
    focus_composer: bool,
    focus_restore: Option<gpui::Subscription>,
    show_tool_catalog: bool,
    tool_catalog_requested_at: Option<u64>,
    tool_catalog_request_error: Option<String>,
    tool_catalog_returns_to_composer: bool,
    tool_catalog_scroll: gpui::ScrollHandle,
    tool_catalog_focus: gpui::FocusHandle,
    tool_catalog_close_focus: gpui::FocusHandle,
    memory_search: Option<MemoryBrowser>,
    memory_search_generation: u64,
    memory_search_button_focus: gpui::FocusHandle,
    memory_search_close_focus: gpui::FocusHandle,
    diagnostics_queries: Option<mpsc::Sender<DiagnosticsRequest>>,
    diagnostics: Option<DiagnosticsPanel>,
    diagnostics_generation: u64,
    diagnostics_button_focus: gpui::FocusHandle,
    diagnostics_close_focus: gpui::FocusHandle,
    diagnostics_refresh_focus: gpui::FocusHandle,
    settings_queries: Option<mpsc::Sender<settings::SettingsRequest>>,
    settings: Option<settings::SettingsPanel>,
    settings_generation: u64,
    settings_button_focus: gpui::FocusHandle,
    settings_close_focus: gpui::FocusHandle,
    agents_queries: Option<mpsc::Sender<agents::AgentsRequest>>,
    agents: Option<agents::AgentsPanel>,
    agents_generation: u64,
    agents_button_focus: gpui::FocusHandle,
    agents_close_focus: gpui::FocusHandle,
    workspace_queries: Option<mpsc::Sender<WorkspaceRequest>>,
    workspace_panel: Option<WorkspacePanel>,
    workspace_generation: u64,
    workspace_button_focus: gpui::FocusHandle,
    workspace_close_focus: gpui::FocusHandle,
    manual_tool: Option<(String, Entity<Composer>)>,
}

impl NativeChat {
    fn new(
        commands: mpsc::Sender<Command>,
        receiver: watch::Receiver<Session>,
        memory_queries: mpsc::Sender<MemoryRequest>,
        cx: &mut Context<Self>,
    ) -> Self {
        let composer = cx.new(Composer::new);
        cx.subscribe(&composer, |this, _, event: &Submit, cx| {
            this.send(event, cx);
        })
        .detach();
        cx.observe(&composer, |_, _, cx| cx.notify()).detach();

        let mut session_updates = receiver;
        let session = session_updates.borrow_and_update().clone();
        cx.spawn(async move |this, cx| {
            while session_updates.changed().await.is_ok() {
                let current = session_updates.borrow_and_update().clone();
                if this
                    .update(cx, |view, cx| view.apply_session(current, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        Self {
            commands,
            memory_queries,
            session,
            composer,
            tag_editor: None,
            pending_tag: None,
            thread_actions: None,
            thread_action_focus: cx.focus_handle(),
            notes: Notes::default(),
            search: None,
            pending_draft: None,
            dispatched_at: None,
            target_agent: None,
            locale: i18n::Locale::default(),
            theme_preference: theme::ThemePreference::default(),
            local_error: None,
            preparing: false,
            show_threads: false,
            sidebar_collapsed: false,
            history: gpui::ScrollHandle::new(),
            threads: gpui::ScrollHandle::new(),
            files: gpui::ScrollHandle::new(),
            sidebar_focus: cx.focus_handle().tab_stop(true),
            search_focus: cx.focus_handle().tab_stop(true),
            tag_button_focus: cx.focus_handle().tab_stop(true),
            tag_form_focus: cx.focus_handle(),
            tag_previous_focus: None,
            tag_close_after_success: None,
            focus_composer: false,
            focus_restore: None,
            show_tool_catalog: false,
            tool_catalog_requested_at: None,
            tool_catalog_request_error: None,
            tool_catalog_returns_to_composer: false,
            tool_catalog_scroll: gpui::ScrollHandle::new(),
            tool_catalog_focus: cx.focus_handle().tab_stop(true),
            tool_catalog_close_focus: cx.focus_handle().tab_stop(true),
            memory_search: None,
            memory_search_generation: 0,
            memory_search_button_focus: cx.focus_handle().tab_stop(true),
            memory_search_close_focus: cx.focus_handle().tab_stop(true),
            diagnostics_queries: None,
            diagnostics: None,
            diagnostics_generation: 0,
            diagnostics_button_focus: cx.focus_handle().tab_stop(true),
            diagnostics_close_focus: cx.focus_handle().tab_stop(true),
            diagnostics_refresh_focus: cx.focus_handle().tab_stop(true),
            settings_queries: None,
            settings: None,
            settings_generation: 0,
            settings_button_focus: cx.focus_handle().tab_stop(true),
            settings_close_focus: cx.focus_handle().tab_stop(true),
            agents_queries: None,
            agents: None,
            agents_generation: 0,
            agents_button_focus: cx.focus_handle().tab_stop(true),
            agents_close_focus: cx.focus_handle().tab_stop(true),
            workspace_queries: None,
            workspace_panel: None,
            workspace_generation: 0,
            workspace_button_focus: cx.focus_handle().tab_stop(true),
            workspace_close_focus: cx.focus_handle().tab_stop(true),
            manual_tool: None,
        }
    }

    fn restore_focus(&self, window: &mut Window, cx: &mut App) {
        if self.diagnostics.is_some() {
            window.focus(&self.diagnostics_close_focus, cx);
        } else if let Some(agents) = &self.agents {
            window.focus(&agents.input.read(cx).focus_handle(cx), cx);
        } else if self.settings.is_some() {
            // Open on the visible close control at the top of the panel; on a
            // short/high-DPI window the model input card can sit below the fold.
            window.focus(&self.settings_close_focus, cx);
        } else if self.workspace_panel.is_some() {
            window.focus(&self.workspace_close_focus, cx);
        } else if let Some(browser) = &self.memory_search {
            window.focus(&browser.input.read(cx).focus_handle(cx), cx);
        } else if self.show_tool_catalog {
            window.focus(&self.tool_catalog_close_focus, cx);
        } else if let Some(search) = &self.search {
            window.focus(&search.input.read(cx).focus_handle(cx), cx);
        } else if let Some((_, input)) = &self.tag_editor {
            window.focus(&input.read(cx).focus_handle(cx), cx);
        } else if self.thread_actions.is_some() {
            window.focus(&self.thread_action_focus, cx);
        } else if self.show_threads && window.viewport_size().width < px(COMPACT_WIDTH) {
            window.focus(&self.sidebar_focus, cx);
        } else if let Some(note) = self.notes.editor(&self.session) {
            window.focus(&note.read(cx).focus_handle(cx), cx);
        } else {
            window.focus(&self.composer.read(cx).focus_handle(cx), cx);
        }
    }

    fn apply_session(&mut self, session: Session, cx: &mut Context<Self>) {
        let tool_catalog_finished = self
            .tool_catalog_requested_at
            .is_some_and(|before| before != session.tool_catalog_completed);
        if tool_catalog_finished {
            self.tool_catalog_requested_at = None;
            self.tool_catalog_request_error = None;
        }
        let finished = self
            .dispatched_at
            .is_some_and(|before| before != session.completed);
        if finished {
            self.dispatched_at = None;
            self.composer
                .update(cx, |editor, cx| editor.set_switching(false, cx));
        }
        // Follow new output only while the reader is already at the end.
        let changed_thread = self.session.thread_id != session.thread_id;
        if finished && let Some((thread_id, tag, revision)) = self.pending_tag.take() {
            let projected = session.thread_error.is_none()
                && session.threads.iter().any(|thread| {
                    thread.id == thread_id && thread.tags.iter().any(|item| item == &tag)
                });
            if projected
                && let Some((editor_thread, editor)) = &self.tag_editor
                && editor_thread == &thread_id
                && editor.read(cx).revision() == revision
            {
                self.tag_close_after_success = Some((editor.entity_id(), revision));
            }
        }
        if changed_thread {
            self.tag_editor = None;
            self.pending_tag = None;
            self.tag_previous_focus = None;
            self.tag_close_after_success = None;
            self.thread_actions = None;
            // Restore the durable thread-level target agent from the read-back
            // projection; an unbound thread falls back to default routing.
            self.target_agent = session
                .threads
                .iter()
                .find(|thread| thread.id == session.thread_id)
                .and_then(|thread| thread.agent_id.clone());
        }
        if !Arc::ptr_eq(&self.session.threads, &session.threads)
            && let Some(search) = &mut self.search
        {
            search.refresh(&self.session, &session, cx);
        }
        if changed_thread
            || !Arc::ptr_eq(&self.session.messages, &session.messages)
            || self.session.previewing_input != session.previewing_input
        {
            self.notes.reconcile(&session, self.locale);
        }
        if changed_thread
            || (self.history.max_offset().y + self.history.offset().y <= px(2.)
                && (!Arc::ptr_eq(&self.session.messages, &session.messages)
                    || self.session.streaming != session.streaming))
        {
            self.history.scroll_to_bottom();
        }
        if changed_thread {
            self.composer.update(cx, |editor, cx| {
                editor.switch_thread(&self.session.thread_id, &session.thread_id, cx)
            });
            // The list and chat share the same toggle handle, so closing the list
            // on a successful switch does not fire GPUI's focus-lost callback.
            if self.show_threads {
                self.focus_composer = true;
                self.show_threads = false;
            }
        }
        if finished || changed_thread {
            self.local_error = None;
        }
        if finished
            && let Some((revision, input)) = &session.restored
            && (!session.matches_input(input)
                || !self
                    .composer
                    .update(cx, |editor, cx| editor.restore(*revision, input, cx)))
        {
            self.local_error = Some(i18n::Notice::key("session.draftKept"));
        }
        if finished
            && let Some(actions) = &mut self.thread_actions
            && let Some((_, action)) = actions.pending.take()
        {
            if session.thread_error.is_some() {
                actions.confirm = None;
            } else if action == ThreadAction::ClearHistory {
                // Archiving switches the thread (and closes the panel above);
                // clearing keeps the thread, so close the finished confirmation.
                self.thread_actions = None;
            }
        }
        if let Some((draft_id, revision)) = self.pending_draft.as_ref()
            && session.accepted_draft.as_deref() == Some(draft_id)
        {
            self.composer.update(cx, |composer, cx| {
                composer.clear_if_unchanged(*revision, cx)
            });
            self.pending_draft = None;
        } else if finished
            && self
                .pending_draft
                .as_ref()
                .is_some_and(|(id, _)| session.rejected_draft.as_ref() == Some(id))
        {
            // A definite pre-admission rejection leaves the user's draft intact.
            self.pending_draft = None;
        }
        self.session = session;
        cx.notify();
    }

    fn dispatch(&mut self, command: Command, cx: &mut Context<Self>) -> bool {
        if self.dispatched_at.is_some() || self.session.busy || self.preparing {
            return false;
        }
        let destination = match &command {
            Command::Select(id) => Some(id.as_str()),
            Command::New => Some(""),
            _ => None,
        };
        let switching = destination.is_some_and(|id| id.is_empty() || id != self.session.thread_id);
        if let Some(id) = destination {
            if id == self.session.thread_id && !id.is_empty() {
                self.show_threads = false;
                cx.notify();
            } else if let Err(error) = self.composer.read(cx).check_switch(id).and_then(|()| {
                if self
                    .notes
                    .editor(&self.session)
                    .is_some_and(|note| note.read(cx).composing())
                {
                    Err(i18n::translate(self.locale, "session.composingSwitch").to_string())
                } else {
                    Ok(())
                }
            }) {
                self.local_error = Some(i18n::Notice::Raw(error));
                self.show_threads = false;
                cx.notify();
                return false;
            }
        }
        self.local_error = match self.commands.try_send(command) {
            Ok(()) => {
                self.dispatched_at = Some(self.session.completed);
                if switching {
                    self.composer
                        .update(cx, |editor, cx| editor.set_switching(true, cx));
                }
                None
            }
            Err(mpsc::error::TrySendError::Full(_)) => Some(i18n::Notice::key("view.busyPrevious")),
            Err(mpsc::error::TrySendError::Closed(_)) => {
                Some(i18n::Notice::key("view.runtimeClosed"))
            }
        };
        cx.notify();
        self.local_error.is_none()
    }

    fn open_tag(&mut self, thread_id: &str, window: &mut Window, cx: &mut Context<Self>) {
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
        if self.tag_editor.is_none() {
            let input = cx.new(Composer::for_tag);
            input.update(cx, |composer, _| composer.set_locale(self.locale));
            cx.observe(&input, |_, _, cx| cx.notify()).detach();
            self.tag_editor = Some((thread_id.to_owned(), input));
            self.tag_previous_focus = Some(self.tag_button_focus.clone());
        }
        self.show_threads = true;
        self.restore_focus(window, cx);
        cx.notify();
    }

    fn close_tag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .tag_editor
            .as_ref()
            .is_some_and(|(_, input)| input.read(cx).composing())
        {
            self.restore_focus(window, cx);
            return;
        }
        self.tag_editor = None;
        if let Some(focus) = self.tag_previous_focus.take()
            && self.idle()
            && self.session.thread_error.is_none()
            && (window.viewport_size().width >= px(COMPACT_WIDTH) || self.show_threads)
        {
            window.focus(&focus, cx);
        } else {
            self.restore_focus(window, cx);
        }
        cx.notify();
    }

    fn submit_tag(&mut self, cx: &mut Context<Self>) {
        let Some((thread_id, input)) = &self.tag_editor else {
            return;
        };
        if !self.idle()
            || self.search.is_some()
            || self.session.thread_error.is_some()
            || thread_id != &self.session.thread_id
            || !self
                .session
                .threads
                .iter()
                .any(|thread| &thread.id == thread_id)
        {
            return;
        }
        let Some(submission) = input.read(cx).submission() else {
            return;
        };
        let pending = (
            thread_id.clone(),
            submission.text.clone(),
            submission.revision,
        );
        if self.dispatch(
            Command::AddTag {
                thread_id: thread_id.clone(),
                tag: submission.text,
            },
            cx,
        ) {
            self.pending_tag = Some(pending);
        }
    }

    fn tag_keys(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, input)) = &self.tag_editor else {
            return;
        };
        let editor = input.read(cx);
        let focused = editor.focus_handle(cx).is_focused(window);
        let key = event.keystroke.key.as_str();
        if event.prefer_character_input {
            return;
        }
        if editor.composing() || event.keystroke.modifiers.number_of_modifiers() != 0 {
            if key == "enter" && focused {
                cx.stop_propagation();
            }
            return;
        }
        if key == "escape" {
            self.close_tag(window, cx);
            cx.stop_propagation();
        } else if key == "enter" && focused {
            self.submit_tag(cx);
            cx.stop_propagation();
        }
    }

    fn send(&mut self, submission: &Submit, cx: &mut Context<Self>) {
        if self.preparing
            || self.dispatched_at.is_some()
            || self.notes.editor(&self.session).is_some()
        {
            return;
        }
        if !self.session.can_send() || self.pending_draft.is_some() {
            self.local_error = Some(i18n::Notice::key("session.notReadySend"));
            cx.notify();
            return;
        }
        let draft_id = uuid::Uuid::new_v4().to_string();
        let command = Command::Send {
            thread_id: self.session.thread_id.clone(),
            draft_id: draft_id.clone(),
            text: submission.text.clone(),
            parts: Arc::clone(&submission.parts),
            agent_id: self.target_agent.clone(),
        };
        if self.dispatch(command, cx) {
            self.pending_draft = Some((draft_id, submission.revision));
        }
    }

    /// Pin the selected agent as the target for the next request in this thread.
    /// The binding is staged durably through the facade; it only affects the next
    /// lease/request and never rewrites an active run.
    fn set_target_agent(&mut self, agent_id: Option<String>, cx: &mut Context<Self>) {
        let agent_id = agent_id.filter(|id| !id.trim().is_empty());
        self.target_agent = agent_id.clone();
        let thread_id = self.session.thread_id.clone();
        // Persist the thread-level binding; the durable read-back reconciles the
        // panel projection once the command consumer reloads the thread list.
        let _ = self.commands.try_send(Command::SetTargetAgent {
            thread_id,
            agent_id,
        });
        cx.notify();
    }

    /// Resolve the target agent id to its displayed name for the composer chip.
    fn target_agent_label(&self) -> Option<String> {
        let id = self.target_agent.as_deref()?;
        Some(self.agent_name(id).unwrap_or_else(|| id.to_owned()))
    }

    fn can_attach(&self, cx: &App) -> bool {
        !self.preparing
            && self.notes.editor(&self.session).is_none()
            && self.pending_draft.is_none()
            && self.dispatched_at.is_none()
            && self.session.can_send()
            && self.composer.read(cx).parts().len() < claw_api::MAX_MULTIMODAL_PARTS
    }

    fn select_files(&mut self, dropped: Option<Vec<std::path::PathBuf>>, cx: &mut Context<Self>) {
        if !self.can_attach(cx) {
            self.local_error = Some(i18n::Notice::key("session.notReadyAttachments"));
            cx.notify();
            return;
        }
        let editor = self.composer.read(cx);
        let revision = editor.revision();
        let existing = Arc::clone(editor.parts());
        let text = editor.text().to_owned();
        let thread = self.session.thread_id.clone();
        let locale = self.locale;
        self.preparing = true;
        self.local_error = None;
        cx.notify();
        let prompt = dropped.is_none().then(|| {
            cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: true,
                prompt: Some(i18n::translate(self.locale, "view.addFiles").into()),
            })
        });
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let selection: Result<Option<Vec<std::path::PathBuf>>, i18n::Notice> = match prompt {
                Some(prompt) => match prompt.await {
                    Ok(paths) => paths.map_err(|error| {
                        i18n::Notice::key_args(
                            "session.chooseAttachFailed",
                            vec![("error", error.to_string())],
                        )
                    }),
                    Err(_) => Err(i18n::Notice::key("session.filePickerClosed")),
                },
                None => Ok(dropped),
            };
            let result: Result<Vec<ContentPart>, i18n::Notice> = match selection {
                Ok(Some(paths)) => executor
                    .spawn(async move { attachments::read_files(&paths, &text, &existing, locale) })
                    .await
                    .map_err(i18n::Notice::Raw),
                Ok(None) => Ok(Vec::new()),
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |this, cx| {
                this.apply_files(&thread, revision, result, cx)
            });
        })
        .detach();
    }

    fn apply_files(
        &mut self,
        thread: &str,
        revision: u64,
        result: Result<Vec<ContentPart>, i18n::Notice>,
        cx: &mut Context<Self>,
    ) {
        self.preparing = false;
        if thread == self.session.thread_id && self.dispatched_at.is_none() {
            match result {
                Err(error) => self.local_error = Some(error),
                Ok(parts) if parts.is_empty() => {}
                Ok(_) if self.composer.read(cx).revision() != revision => {
                    self.local_error = Some(i18n::Notice::key("session.draftChangedReselect"));
                }
                Ok(parts) => self
                    .composer
                    .update(cx, |editor, cx| editor.add_parts(parts, cx)),
            }
        }
        cx.notify();
    }
}
