//! TUI launcher and event loop.
//!
//! Provides the [`run_tui`] function that drives the terminal UI event loop,
//! handling keyboard input, mouse events, and async TuiEvent messages.

#[cfg(feature = "tui")]
use claw_tui::{App, TuiEvent, render};
#[cfg(feature = "tui")]
use crossterm::event::{self, Event, KeyEventKind};
#[cfg(feature = "tui")]
use ratatui::{Terminal, backend::CrosstermBackend};

#[cfg(feature = "tui")]
#[inline]
fn ctrl_c_should_forward_to_app(active_run: bool) -> bool {
    active_run
}

#[cfg(feature = "tui")]
pub(crate) async fn run_tui(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    app: &mut App,
    mut event_rx: tokio::sync::mpsc::Receiver<TuiEvent>,
) -> anyhow::Result<()> {
    loop {
        // 优化：如果没有任何 dirty 脏区域，短路不进行重绘
        if app.dirty.any_dirty() {
            terminal.draw(|frame| render(frame, app))?;
        }

        if app.layout_state.should_quit {
            return Ok(());
        }

        // 优化：如果处于 idle 状态（没有在 streaming 也没有在跑 queue 任务），将轮询时间降低到 500ms
        let is_idle = !app.chat.chat_panel.is_streaming && !app.input_queue.is_running;
        let poll_dur = if is_idle {
            std::time::Duration::from_millis(500)
        } else {
            std::time::Duration::from_millis(50)
        };

        // 使用 tokio::select! 同时等待 crossterm 事件和 TuiEvent
        tokio::select! {
            // spawn_blocking 将阻塞 of crossterm poll+read 移到专用线程，
            // 避免阻塞 tokio worker 线程。
            result = tokio::task::spawn_blocking(move || {
                if event::poll(poll_dur).unwrap_or(false) {
                    event::read().ok()
                } else {
                    None
                }
            }) => {
                // 超时时驱动动画帧更新和 toast 清理
                app.ui.welcome.tick();
                app.ui.toasts.cleanup();
                if let Ok(Some(ev)) = result {
                    match ev {
                        Event::Key(key) if key.kind == KeyEventKind::Press => {
                            // With an active durable run, let the TUI dispatch Ctrl+C to
                            // RuntimeFacade::cancel. Returning here would make the
                            // presentation disappear before the original run reaches
                            // its durable cancellation state. With no active run,
                            // returning lets main restore the terminal and perform the
                            // bounded RuntimeFacade shutdown.
                            if key.code == crossterm::event::KeyCode::Char('c')
                                && key.modifiers.contains(crossterm::event::KeyModifiers::CONTROL)
                            {
                                if ctrl_c_should_forward_to_app(app.system.active_run_id.is_some()) {
                                    app.handle_input(key);
                                    continue;
                                }
                                return Ok(());
                            }
                            app.handle_input(key);
                        }
                        Event::Resize(width, height) => {
                            // ratatui Terminal 自动处理 resize，无需手动操作
                            tracing::trace!("Terminal resized to {width}x{height}");
                            // Resize 时标记全屏幕 dirty 强制重绘
                            app.dirty.mark_all();
                        }
                        Event::Mouse(mouse) => {
                            // 右键打开上下文菜单
                            if mouse.kind == crossterm::event::MouseEventKind::Down(
                                crossterm::event::MouseButton::Right,
                            ) {
                                app.overlays.context_menu = claw_tui::panel_context_menu();
                                app.overlays.context_menu.open_at(mouse.column, mouse.row);
                            }
                        }
                        _ => {
                            tracing::trace!("Unhandled event");
                        }
                    }
                }
            }
            // 处理来自异步任务的 TuiEvent
            Some(tui_event) = event_rx.recv() => {
                app.handle_event(tui_event);
            }
        }
    }
}

#[cfg(all(test, feature = "tui"))]
mod tests {
    use super::ctrl_c_should_forward_to_app;

    #[test]
    fn ctrl_c_forwards_to_tui_when_a_run_is_active() {
        assert!(ctrl_c_should_forward_to_app(true));
        assert!(!ctrl_c_should_forward_to_app(false));
    }
}
