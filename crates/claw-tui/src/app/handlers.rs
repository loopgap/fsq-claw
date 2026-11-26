//! Mode-specific input handlers and command execution

use crate::startup::SetupWizard;
use crate::welcome::WelcomeActionKind;
use claw_api::{Action, ActionKind, ClawError, EccReviewDecision, RunSnapshot};
use claw_runtime::{RuntimeFacade, RuntimeFacadeError};
use std::sync::Arc;

#[cfg(test)]
use claw_api::{ExecutionRequest, ExecutionState};
#[cfg(test)]
use claw_runtime::ExecutionKernel;
#[cfg(test)]
use claw_tools::PolicyGate;

use super::state::{
    App, AppMode, ConfirmAction, ConfirmChoice, ConfirmDialog, DeliveryReceipt, MessageRole,
    RenderRegions, SettingValue, TuiEvent,
};

impl App {
    /// Handle normal mode input — unified routing (opencode-style)
    /// Priority: overlays handle their own input first, then panels, then global keys
    /// 统一就绪模式处理：始终可输入，无 vi 模式切换
    /// 所有导航操作使用 Ctrl+key 组合键
    pub(crate) fn handle_ready_mode(&mut self, key: crossterm::event::KeyEvent) {
        // ── Layer 1: Overlay 自有输入处理 ──

        // Help 面板
        if self.overlays.help.visible {
            use crate::help::HelpAction;
            let action = match key.code {
                crossterm::event::KeyCode::Up => self.overlays.help.handle_special_key("Up"),
                crossterm::event::KeyCode::Down => self.overlays.help.handle_special_key("Down"),
                crossterm::event::KeyCode::Tab => self.overlays.help.handle_special_key("Tab"),
                crossterm::event::KeyCode::BackTab => {
                    self.overlays.help.handle_special_key("BackTab")
                }
                crossterm::event::KeyCode::Enter => self.overlays.help.handle_special_key("Enter"),
                crossterm::event::KeyCode::Esc => self.overlays.help.handle_special_key("Esc"),
                crossterm::event::KeyCode::Char('/') => self.overlays.help.handle_key('/'),
                crossterm::event::KeyCode::Char(c) => self.overlays.help.handle_key(c),
                _ => HelpAction::None,
            };
            match action {
                HelpAction::Close => {}
                HelpAction::ExecuteShortcut(_) => {
                    self.overlays.help.hide();
                }
                HelpAction::None => return,
            }
        }

        // 上下文菜单
        if self.overlays.context_menu.visible {
            self.handle_context_menu_input(key);
            return;
        }

        // Diff 查看器
        if self.overlays.diff_visible {
            self.handle_diff_viewer_input(key);
            return;
        }

        // ── Layer 2: 全局 Ctrl 快捷键 ──

        if key
            .modifiers
            .contains(crossterm::event::KeyModifiers::CONTROL)
        {
            match key.code {
                // Ctrl+Z: 撤销
                crossterm::event::KeyCode::Char('z') => {
                    self.undo();
                    return;
                }
                // Ctrl+P: 命令面板
                crossterm::event::KeyCode::Char('p') => {
                    self.open_command_palette();
                    return;
                }
                // Ctrl+M: 模型选择器
                crossterm::event::KeyCode::Char('m') => {
                    self.open_model_selector();
                    return;
                }
                // Ctrl+,: 设置面板
                crossterm::event::KeyCode::Char(',') => {
                    self.open_settings();
                    return;
                }
                // Ctrl+B: 切换侧边栏
                crossterm::event::KeyCode::Char('b') => {
                    self.layout_state.inner.toggle_sidebar();
                    return;
                }
                // Ctrl+L: 清空聊天
                crossterm::event::KeyCode::Char('l') => {
                    self.clear_chat_history();
                    self.ui.toasts.info("Chat cleared");
                    return;
                }
                // Ctrl+/: 切换帮助
                crossterm::event::KeyCode::Char('/') => {
                    self.overlays.help.toggle();
                    return;
                }
                // Ctrl+D: 向下半页滚动
                crossterm::event::KeyCode::Char('d') => {
                    for _ in 0..10 {
                        self.scroll_down();
                    }
                    return;
                }
                // Ctrl+U: 向上半页滚动
                crossterm::event::KeyCode::Char('u') => {
                    for _ in 0..10 {
                        self.scroll_up();
                    }
                    return;
                }
                // Ctrl+V: 粘贴
                crossterm::event::KeyCode::Char('v') => {
                    match crate::clipboard::paste_from_clipboard() {
                        Ok(text) => {
                            self.chat.chat_panel.input.paste_text(&text);
                            self.sync_chat_input_from_panel();
                            self.ui.toasts.info("Pasted from clipboard");
                        }
                        Err(e) => {
                            self.ui.toasts.error(format!("Paste failed: {e}"));
                        }
                    }
                    return;
                }
                // Ctrl+C cancels the original durable run when one exists.
                // With no active run it retains the clipboard shortcut.
                crossterm::event::KeyCode::Char('c') => {
                    if self.system.active_run_id.is_some() {
                        self.handle_event(TuiEvent::CancelRequested);
                        return;
                    }
                    let text = self.chat.chat_panel.input.text();
                    if !text.is_empty() {
                        match crate::clipboard::copy_to_clipboard(&text) {
                            Ok(()) => self.ui.toasts.info("Copied to clipboard"),
                            Err(e) => self.ui.toasts.error(format!("Copy failed: {e}")),
                        }
                    }
                    return;
                }
                // Ctrl+A: 跳到输入开头
                crossterm::event::KeyCode::Char('a') => {
                    self.chat.chat_panel.input.move_to_start();
                    self.sync_chat_input_from_panel();
                    return;
                }
                // Ctrl+E: 跳到输入末尾
                crossterm::event::KeyCode::Char('e') => {
                    self.chat.chat_panel.input.move_to_end();
                    self.sync_chat_input_from_panel();
                    return;
                }
                _ => {}
            }
        }

        // ── Layer 3: Welcome 屏幕 ──

        if self.ui.welcome.show {
            let action = self.ui.welcome.handle_key(match key.code {
                crossterm::event::KeyCode::Char(c) => c,
                _ => return,
            });
            match action {
                WelcomeActionKind::StartChat => self.ui.welcome.dismiss(),
                WelcomeActionKind::RunSetup => {
                    self.ui.welcome.dismiss();
                    self.ui.setup_wizard = Some(SetupWizard::first_run());
                }
                WelcomeActionKind::ShowHelp => {
                    self.ui.welcome.dismiss();
                    self.overlays.help.toggle();
                }
                WelcomeActionKind::Dismiss => self.ui.welcome.dismiss(),
                WelcomeActionKind::None => {}
            }
            return;
        }

        // ── Layer 4: 输入与导航 ──

        match key.code {
            // Esc: 仅关闭面板/清空输入，不做模式切换
            crossterm::event::KeyCode::Esc => {
                if self.input_queue.is_running {
                    self.handle_event(TuiEvent::CancelRequested);
                    return;
                }
                if self.chat.input.is_empty() {
                    // 输入为空时：如果有活跃面板则关闭，否则不做任何事
                    self.overlays.help.hide();
                    self.overlays.diff_visible = false;
                } else {
                    // 输入非空时：清空输入
                    self.chat.input.clear();
                    self.chat.chat_panel.input.clear();
                    self.chat.cursor_position = 0;
                }
            }

            // Enter: 发送消息（非空时）
            crossterm::event::KeyCode::Enter
                if key
                    .modifiers
                    .contains(crossterm::event::KeyModifiers::CONTROL)
                    || key
                        .modifiers
                        .contains(crossterm::event::KeyModifiers::SHIFT) =>
            {
                // Ctrl+Enter / Shift+Enter: 插入新行
                self.chat.chat_panel.input.insert_newline();
                self.sync_chat_input_from_panel();
            }
            crossterm::event::KeyCode::Enter if !self.chat.chat_panel.input.is_empty() => {
                if let Some(msg) = self.chat.chat_panel.send_message() {
                    self.sync_chat_input_from_panel();
                    self.submit_user_message(msg);
                }
            }

            // Tab: 切换面板
            crossterm::event::KeyCode::Tab => self.next_panel(),
            crossterm::event::KeyCode::BackTab => self.prev_panel(),

            // 方向键: 滚动（仅在输入为空时，否则移动光标）
            crossterm::event::KeyCode::Up => {
                if self.chat.input.is_empty() {
                    self.scroll_up();
                } else {
                    self.chat.chat_panel.input.cursor_up();
                    self.sync_chat_input_from_panel();
                }
            }
            crossterm::event::KeyCode::Down => {
                if self.chat.input.is_empty() {
                    self.scroll_down();
                } else {
                    self.chat.chat_panel.input.cursor_down();
                    self.sync_chat_input_from_panel();
                }
            }
            crossterm::event::KeyCode::Left => {
                self.chat.chat_panel.input.cursor_left();
                self.sync_chat_input_from_panel();
            }
            crossterm::event::KeyCode::Right => {
                self.chat.chat_panel.input.cursor_right();
                self.sync_chat_input_from_panel();
            }

            // Backspace/Delete
            crossterm::event::KeyCode::Backspace => {
                self.chat.chat_panel.input.backspace();
                self.sync_chat_input_from_panel();
            }
            crossterm::event::KeyCode::Delete => {
                self.chat.chat_panel.input.delete();
                self.sync_chat_input_from_panel();
            }

            // 普通字符: 直接输入
            crossterm::event::KeyCode::Char(c) => {
                self.chat.chat_panel.input.input_char(c);
                self.sync_chat_input_from_panel();
            }

            _ => {}
        }
    }

    fn sync_chat_input_from_panel(&mut self) {
        self.chat.input = self.chat.chat_panel.input.text();
        self.chat.cursor_position = self.chat.chat_panel.input.cursor_position().1;
    }

    fn clear_chat_history(&mut self) {
        if self.system.active_run_id.is_some() {
            self.handle_event(TuiEvent::CancelRequested);
            self.ui
                .toasts
                .warning("Cancel the active durable run before clearing chat");
            return;
        }
        if let Some(task) = self.system.active_agent_task.take() {
            task.abort();
        }
        self.input_queue.clear_all();
        self.chat.messages.clear();
        self.chat.chat_panel.clear_messages();
        self.chat.chat_panel.finish_streaming();
        self.chat.list_state.select(None);
        self.stop_progress();
        self.layout_state.inner.sidebar.tool_viz.cancel_running();
        self.layout_state.status = "Ready".to_string();
        self.system.context.clear();
        self.system.snapshots.clear();
        self.system.pending_agent_recovery_messages = None;
        self.system.clear_active_task();
        self.system.current_tokens = 0;
        self.system.context_usage = 0.0;
        self.dirty.mark(
            RenderRegions::MAIN
                | RenderRegions::STATUS
                | RenderRegions::SIDEBAR
                | RenderRegions::OVERLAY,
        );
    }

    pub(crate) fn submit_user_message(&mut self, msg: String) {
        if !self.input_queue.is_running {
            let snapshot = self.system.context.snapshot();
            self.system.snapshots.push(snapshot);
            if self.system.snapshots.len() > 20 {
                self.system.snapshots.remove(0);
            }
        }
        self.add_message(MessageRole::User, msg.clone());
        if self.input_queue.is_running {
            self.input_queue.push(msg);
            self.ui.toasts.info("Message queued (agent is running)");
        } else {
            self.system.begin_active_task();
            self.input_queue.start_running();
            self.spawn_llm_request(msg);
        }
    }

    pub(crate) fn start_next_queued_input(&mut self) -> bool {
        let Some(next_input) = self.input_queue.pop() else {
            return false;
        };

        self.chat.chat_panel.add_user_message(next_input.clone());
        self.submit_user_message(next_input);
        true
    }

    pub(crate) fn handle_confirm_mode(&mut self, key: crossterm::event::KeyEvent) {
        match key.code {
            crossterm::event::KeyCode::Left
            | crossterm::event::KeyCode::Right
            | crossterm::event::KeyCode::Tab
            | crossterm::event::KeyCode::BackTab => {
                self.toggle_confirm_choice();
            }
            crossterm::event::KeyCode::Enter => {
                let dialog = if let AppMode::Confirm(ref dialog) = self.layout_state.mode {
                    dialog.clone()
                } else {
                    return;
                };

                if dialog.selected == ConfirmChoice::Yes {
                    match dialog.action {
                        ConfirmAction::Quit => {
                            self.layout_state.should_quit = true;
                        }
                        ConfirmAction::ExecuteTool { tool_name, args } => {
                            self.execute_tool_request(tool_name, args, true, "confirm-");
                        }
                        ConfirmAction::ResumeAgentTool {
                            request_id,
                            snapshot_fingerprint,
                            trace_id,
                            run_id,
                            user_message,
                        } => self.resume_agent_tool(
                            request_id,
                            snapshot_fingerprint,
                            trace_id,
                            run_id,
                            user_message,
                            true,
                        ),
                        ConfirmAction::ResolveAgentRecovery {
                            request_id,
                            snapshot_fingerprint,
                            trace_id,
                            run_id,
                            user_message,
                        } => {
                            self.system.pending_agent_recovery_messages = None;
                            self.resume_agent_tool(
                                request_id,
                                snapshot_fingerprint,
                                trace_id,
                                run_id,
                                user_message,
                                false,
                            );
                        }
                        ConfirmAction::ReviewEcc {
                            cycle_id,
                            run_id,
                            request_id,
                            snapshot_fingerprint,
                        } => self.review_ecc_cycle(
                            cycle_id,
                            run_id,
                            request_id,
                            snapshot_fingerprint,
                            EccReviewDecision::Approve,
                        ),
                    }
                } else {
                    match dialog.action {
                        ConfirmAction::ExecuteTool { tool_name, args } => {
                            self.record_tool_confirmation_rejected(
                                &tool_name,
                                &args,
                                "user declined TUI confirmation",
                            );
                        }
                        ConfirmAction::ResumeAgentTool {
                            request_id,
                            snapshot_fingerprint,
                            trace_id,
                            run_id,
                            user_message,
                        } => self.resume_agent_tool(
                            request_id,
                            snapshot_fingerprint,
                            trace_id,
                            run_id,
                            user_message,
                            false,
                        ),
                        ConfirmAction::ResolveAgentRecovery { .. } => {
                            self.keep_agent_recovery_pending();
                        }
                        ConfirmAction::ReviewEcc {
                            cycle_id,
                            run_id,
                            request_id,
                            snapshot_fingerprint,
                        } => self.review_ecc_cycle(
                            cycle_id,
                            run_id,
                            request_id,
                            snapshot_fingerprint,
                            EccReviewDecision::Reject,
                        ),
                        ConfirmAction::Quit => {}
                    }
                }

                self.set_mode(AppMode::Ready);
            }
            crossterm::event::KeyCode::Esc => {
                if let AppMode::Confirm(dialog) = self.layout_state.mode.clone() {
                    match dialog.action {
                        ConfirmAction::ExecuteTool { tool_name, args } => {
                            self.record_tool_confirmation_rejected(
                                &tool_name,
                                &args,
                                "user dismissed TUI confirmation",
                            );
                        }
                        ConfirmAction::ResumeAgentTool {
                            request_id,
                            snapshot_fingerprint,
                            trace_id,
                            run_id,
                            user_message,
                        } => self.resume_agent_tool(
                            request_id,
                            snapshot_fingerprint,
                            trace_id,
                            run_id,
                            user_message,
                            false,
                        ),
                        ConfirmAction::ResolveAgentRecovery { .. } => {
                            self.keep_agent_recovery_pending();
                        }
                        ConfirmAction::ReviewEcc { .. } => {
                            self.ui.toasts.info("ECC review left pending");
                        }
                        ConfirmAction::Quit => {}
                    }
                }
                self.set_mode(AppMode::Ready);
            }
            _ => {}
        }
    }

    fn keep_agent_recovery_pending(&mut self) {
        if let Some(messages) = self.system.pending_agent_recovery_messages.take() {
            self.handle_event(TuiEvent::ChatComplete {
                messages,
                delivery_receipt: None,
            });
        } else {
            self.input_queue.stop_running();
            self.system.clear_active_task();
            self.system.pending_agent_recovery_messages = None;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn review_ecc_cycle(
        &mut self,
        cycle_id: String,
        run_id: String,
        request_id: String,
        snapshot_fingerprint: String,
        decision: EccReviewDecision,
    ) {
        let Some(facade) = self.system.runtime_facade.clone() else {
            self.handle_event(TuiEvent::CapabilityUnavailable {
                feature: "ECC review".to_string(),
                reason: "RuntimeFacade is not initialized".to_string(),
            });
            return;
        };
        let Some(cycle) = self.system.ecc.as_ref() else {
            self.handle_event(TuiEvent::Error(
                "ECC review projection is unavailable".to_string(),
            ));
            return;
        };
        if cycle.cycle_id != cycle_id
            || cycle.run_id != run_id
            || cycle.request_id != request_id
            || cycle.snapshot_fingerprint != snapshot_fingerprint
        {
            self.handle_event(TuiEvent::Error(
                "ECC review identity no longer matches the active run".to_string(),
            ));
            return;
        }
        let tx = self.event_tx.clone();
        self.layout_state.status = "Saving ECC review...".to_string();
        tokio::spawn(async move {
            match facade.review_ecc_cycle(&cycle_id, decision).await {
                Ok(cycle) => {
                    let _ = tx.send(TuiEvent::EccUpdated { cycle }).await;
                }
                Err(error) => {
                    let _ = tx
                        .send(TuiEvent::Error(format!(
                            "ECC review failed for run {run_id}, request {request_id}: {error}"
                        )))
                        .await;
                }
            }
        });
    }

    // The continuation tuple is deliberately explicit: each field is part of
    // the durable run identity and must not be hidden behind UI state.
    #[allow(clippy::too_many_arguments)]
    fn resume_agent_tool(
        &mut self,
        request_id: String,
        snapshot_fingerprint: String,
        trace_id: String,
        run_id: String,
        user_message: String,
        approved: bool,
    ) {
        let Some(facade) = self.system.runtime_facade.clone() else {
            self.ui
                .toasts
                .error("Durable runtime facade is not initialized");
            self.input_queue.stop_running();
            self.system.clear_active_task();
            return;
        };
        let tx = self.event_tx.clone();
        self.layout_state.status = if approved {
            "Executing approved tool...".to_string()
        } else {
            "Cancelling tool...".to_string()
        };
        self.start_progress(if approved {
            "Executing approved tool..."
        } else {
            "Cancelling original run..."
        });
        let task = tokio::spawn(async move {
            if approved {
                let events = facade.subscribe();
                match facade.resume(&run_id, true).await {
                    Ok(accepted) => {
                        if accepted.snapshot_fingerprint != snapshot_fingerprint {
                            let _ = tx
                                .send(TuiEvent::Error(format!(
                                    "Durable run fingerprint changed for request {request_id}; continuation was not started"
                                )))
                                .await;
                            return;
                        }
                        let _ = tx
                            .send(TuiEvent::RuntimeRunAccepted {
                                run_id: accepted.run_id.clone(),
                                request_id: accepted.request_id.clone(),
                                snapshot_fingerprint: accepted.snapshot_fingerprint.clone(),
                            })
                            .await;
                        consume_runtime_events(facade, tx, events, accepted, user_message, 0).await;
                    }
                    Err(error) => {
                        let _ = tx
                            .send(TuiEvent::Error(format!(
                                "Durable run continuation failed: {error}"
                            )))
                            .await;
                    }
                }
            } else if let Err(error) = facade
                .cancel(&run_id, "user rejected tool confirmation")
                .await
            {
                let _ = tx
                    .send(TuiEvent::Error(format!(
                        "Durable run cancellation failed for request {request_id} trace {trace_id}: {error}"
                    )))
                    .await;
            } else {
                let _ = tx
                    .send(TuiEvent::RuntimeRunCancelled {
                        run_id,
                        request_id,
                        reason: "user rejected tool confirmation".to_string(),
                    })
                    .await;
            }
        });
        self.system.active_agent_task = Some(task.abort_handle());
    }

    fn record_tool_confirmation_rejected(&mut self, tool_name: &str, args: &str, reason: &str) {
        let arguments = serde_json::from_str(args)
            .unwrap_or_else(|_| serde_json::json!({"unparsed_arguments": args}));
        let action = Action::new(
            format!("rejected-{tool_name}"),
            Self::action_kind_for_tool(tool_name),
            tool_name,
            arguments,
        );
        let result = if let Some(facade) = self.system.runtime_facade.as_ref() {
            facade.record_tool_confirmation_rejected(
                "tui-tool",
                "tui tool confirmation rejected",
                action,
                reason,
            )
        } else {
            #[cfg(test)]
            {
                if let Some(kernel) = self.system.kernel.as_ref() {
                    kernel.confirmation_rejected(
                        &ExecutionRequest::new(
                            "tui-tool",
                            "tui tool confirmation rejected",
                            action,
                        ),
                        reason,
                    )
                } else {
                    return;
                }
            }
            #[cfg(not(test))]
            {
                return;
            }
        };
        if let Err(error) = result {
            tracing::error!("tool was cancelled, but rejection audit failed: {error}");
            self.ui.toasts.error(format!(
                "Tool cancelled safely; rejection audit failed: {error}"
            ));
        }
    }

    /// 处理 Clarify 模式输入（参考 hermes-agent 的 clarify 状态机）
    pub(crate) fn handle_clarify_mode(
        &mut self,
        key: crossterm::event::KeyEvent,
        state: &mut super::state::ClarifyState,
    ) {
        match key.code {
            crossterm::event::KeyCode::Up if state.selected > 0 => {
                state.selected -= 1;
            }
            crossterm::event::KeyCode::Down if state.selected < state.choices.len() => {
                state.selected += 1;
            }
            crossterm::event::KeyCode::Enter => {
                if state.freetext {
                    // 提交自由输入
                    let answer = state.freetext_input.clone();
                    self.add_message(super::state::MessageRole::User, answer);
                    self.set_mode(AppMode::Ready);
                } else if state.selected < state.choices.len() {
                    // 选择预设选项
                    let answer = state.choices[state.selected].clone();
                    self.add_message(super::state::MessageRole::User, answer);
                    self.set_mode(AppMode::Ready);
                } else {
                    // 选择 "Other" -> 切换到自由输入模式
                    state.freetext = true;
                }
            }
            crossterm::event::KeyCode::Esc => {
                self.set_mode(AppMode::Ready);
            }
            crossterm::event::KeyCode::Char(c) if state.freetext => {
                state.freetext_input.push(c);
            }
            crossterm::event::KeyCode::Backspace if state.freetext => {
                state.freetext_input.pop();
            }
            _ => {}
        }
    }

    /// 处理 Approval 模式输入（参考 hermes-agent 的 approval 状态机）
    pub(crate) fn handle_approval_mode(
        &mut self,
        key: crossterm::event::KeyEvent,
        state: &mut super::state::ApprovalState,
    ) {
        match key.code {
            crossterm::event::KeyCode::Left
            | crossterm::event::KeyCode::Right
            | crossterm::event::KeyCode::Tab
            | crossterm::event::KeyCode::BackTab => {
                state.selected = (state.selected + 1) % state.choices.len();
            }
            crossterm::event::KeyCode::Enter => {
                let choice = state.choices[state.selected].clone();
                self.set_mode(AppMode::Ready);
                let message = format!(
                    "Approval choice '{choice}' was not applied: no durable action is bound to this dialog"
                );
                self.layout_state.status =
                    "Approval unavailable: no durable action bound".to_string();
                self.ui.toasts.warning(message.clone());
                self.add_message(MessageRole::System, message);
            }
            crossterm::event::KeyCode::Esc => {
                self.set_mode(AppMode::Ready);
            }
            _ => {}
        }
    }

    /// 处理 Model Picker 模式输入（参考 opencode 的 DialogModel）
    pub(crate) fn handle_model_picker_mode(
        &mut self,
        key: crossterm::event::KeyEvent,
        state: &mut super::state::ModelPickerState,
    ) {
        match key.code {
            crossterm::event::KeyCode::Up if state.selected > 0 => {
                state.selected -= 1;
            }
            crossterm::event::KeyCode::Down
                if state.selected < state.filtered_indices.len().saturating_sub(1) =>
            {
                state.selected += 1;
            }
            crossterm::event::KeyCode::Enter => {
                if let Some(&idx) = state.filtered_indices.get(state.selected)
                    && let Some(model) = state.models.get(idx)
                {
                    let model = model.clone();
                    let Some(facade) = self.system.runtime_facade.clone() else {
                        self.handle_event(TuiEvent::CapabilityUnavailable {
                            feature: "model configuration".to_string(),
                            reason: "RuntimeFacade is not initialized".to_string(),
                        });
                        self.set_mode(AppMode::Ready);
                        return;
                    };
                    let tx = self.event_tx.clone();
                    self.layout_state.status = "Requesting model change approval...".to_string();
                    tokio::spawn(async move {
                        match facade.update_model(model.clone()).await {
                            Ok(_) => {
                                let _ = tx
                                    .send(TuiEvent::ConfigUpdated {
                                        provider: facade.current_provider_name(),
                                        model,
                                    })
                                    .await;
                            }
                            Err(RuntimeFacadeError::Claw(
                                ClawError::GovernanceApprovalRequired {
                                    proposal_id,
                                    target,
                                    ..
                                },
                            )) => {
                                let _ = tx
                                    .send(TuiEvent::GovernanceApprovalRequired {
                                        proposal_id,
                                        target,
                                    })
                                    .await;
                            }
                            Err(error) => {
                                let _ = tx
                                    .send(TuiEvent::Error(format!(
                                        "Model change request failed: {error}"
                                    )))
                                    .await;
                            }
                        }
                    });
                }
                self.set_mode(AppMode::Ready);
            }
            crossterm::event::KeyCode::Esc => {
                self.set_mode(AppMode::Ready);
            }
            crossterm::event::KeyCode::Char(c) => {
                state.search_query.push(c);
                self.update_model_picker_filter(state);
            }
            crossterm::event::KeyCode::Backspace => {
                state.search_query.pop();
                self.update_model_picker_filter(state);
            }
            _ => {}
        }
    }

    /// 更新 Model Picker 过滤结果
    fn update_model_picker_filter(&self, state: &mut super::state::ModelPickerState) {
        let query = state.search_query.to_lowercase();
        if query.is_empty() {
            state.filtered_indices = (0..state.models.len()).collect();
        } else {
            state.filtered_indices = state
                .models
                .iter()
                .enumerate()
                .filter(|(_, m)| m.to_lowercase().contains(&query))
                .map(|(i, _)| i)
                .collect();
        }
        state.selected = 0;
    }

    /// 打开 Clarify 模式
    pub fn open_clarify(&mut self, question: String, choices: Vec<String>) {
        self.set_mode(AppMode::Clarify(super::state::ClarifyState {
            question,
            choices,
            selected: 0,
            freetext: false,
            freetext_input: String::new(),
        }));
    }

    /// 打开 Approval 模式
    pub fn open_approval(&mut self, command: String, description: String) {
        self.set_mode(AppMode::Approval(super::state::ApprovalState {
            command,
            description,
            choices: vec![
                "approve".to_string(),
                "deny".to_string(),
                "edit".to_string(),
            ],
            selected: 0,
        }));
    }

    /// 打开 Model Picker 模式
    pub fn open_model_picker(&mut self) {
        let models = self.system.available_models.clone();
        let filtered_indices = (0..models.len()).collect();
        self.set_mode(AppMode::ModelPicker(super::state::ModelPickerState {
            models,
            filtered_indices,
            search_query: String::new(),
            selected: 0,
        }));
    }

    /// 打开 Settings 面板
    pub fn open_settings(&mut self) {
        use super::state::{SettingItem, SettingValue, SettingsState};

        let items = vec![
            SettingItem {
                name: "Theme".to_string(),
                description: "Color theme".to_string(),
                value: SettingValue::Enum(
                    vec![
                        "Dark".to_string(),
                        "Light".to_string(),
                        "High Contrast".to_string(),
                        "Tokyo Night".to_string(),
                        "Dracula".to_string(),
                        "Catppuccin Mocha".to_string(),
                    ],
                    0,
                ),
                editable: true,
            },
            SettingItem {
                name: "Sidebar".to_string(),
                description: "Show sidebar panel".to_string(),
                value: SettingValue::Bool(self.layout_state.inner.config.sidebar_visible),
                editable: true,
            },
            SettingItem {
                name: "Split Mode".to_string(),
                description: "Panel layout mode".to_string(),
                value: SettingValue::Enum(
                    vec![
                        "Single".to_string(),
                        "Vertical".to_string(),
                        "Horizontal".to_string(),
                        "Grid".to_string(),
                    ],
                    0,
                ),
                editable: true,
            },
            SettingItem {
                name: "Streaming".to_string(),
                description: "Stream tokens as they arrive".to_string(),
                value: SettingValue::Bool(self.ui.display_config.streaming),
                editable: true,
            },
            SettingItem {
                name: "Timestamps".to_string(),
                description: "Show message timestamps".to_string(),
                value: SettingValue::Bool(self.ui.display_config.timestamps),
                editable: true,
            },
            SettingItem {
                name: "Tool Progress".to_string(),
                description: "Tool call display level".to_string(),
                value: SettingValue::Enum(
                    vec![
                        "Off".to_string(),
                        "New".to_string(),
                        "All".to_string(),
                        "Verbose".to_string(),
                    ],
                    2,
                ),
                editable: true,
            },
            SettingItem {
                name: "Compact Mode".to_string(),
                description: "Reduce spacing".to_string(),
                value: SettingValue::Bool(self.ui.display_config.compact),
                editable: true,
            },
            SettingItem {
                name: "Bell on Complete".to_string(),
                description: "Ring bell when done".to_string(),
                value: SettingValue::Bool(self.ui.display_config.bell_on_complete),
                editable: true,
            },
            SettingItem {
                name: "Show Reasoning".to_string(),
                description: "Display thinking steps".to_string(),
                value: SettingValue::Bool(self.ui.display_config.show_reasoning),
                editable: true,
            },
        ];

        self.set_mode(AppMode::Settings(SettingsState { selected: 0, items }));
    }

    /// 处理 Settings 面板输入
    pub(crate) fn handle_settings_mode(
        &mut self,
        key: crossterm::event::KeyEvent,
        state: &mut super::state::SettingsState,
    ) {
        match key.code {
            crossterm::event::KeyCode::Esc => {
                self.set_mode(AppMode::Ready);
            }
            crossterm::event::KeyCode::Up if state.selected > 0 => {
                state.selected -= 1;
            }
            crossterm::event::KeyCode::Down
                if state.selected < state.items.len().saturating_sub(1) =>
            {
                state.selected += 1;
            }
            crossterm::event::KeyCode::Enter | crossterm::event::KeyCode::Right => {
                // 切换布尔值或循环枚举值
                if let Some(item) = state.items.get_mut(state.selected)
                    && item.editable
                {
                    match &mut item.value {
                        SettingValue::Bool(v) => *v = !*v,
                        SettingValue::Enum(options, idx) => {
                            *idx = (*idx + 1) % options.len();
                        }
                        _ => {}
                    }
                    // 应用设置
                    self.apply_setting(&item.name, &item.value);
                }
            }
            crossterm::event::KeyCode::Left => {
                // 反向循环枚举值
                if let Some(item) = state.items.get_mut(state.selected)
                    && item.editable
                {
                    match &mut item.value {
                        SettingValue::Bool(v) => *v = !*v,
                        SettingValue::Enum(options, idx) => {
                            *idx = if *idx == 0 {
                                options.len() - 1
                            } else {
                                *idx - 1
                            };
                        }
                        _ => {}
                    }
                    self.apply_setting(&item.name, &item.value);
                }
            }
            _ => {}
        }
    }

    /// 应用设置值
    fn apply_setting(&mut self, name: &str, value: &super::state::SettingValue) {
        use super::state::SettingValue;
        match name {
            "Theme" => {
                if let SettingValue::Enum(_, idx) = value {
                    self.ui.theme = match idx {
                        0 => crate::theme::TuiTheme::dark(),
                        1 => crate::theme::TuiTheme::light(),
                        2 => crate::theme::TuiTheme::high_contrast(),
                        3 => crate::theme::TuiTheme::tokyo_night(),
                        4 => crate::theme::TuiTheme::dracula(),
                        5 => crate::theme::TuiTheme::catppuccin_mocha(),
                        _ => crate::theme::TuiTheme::catppuccin_mocha(),
                    };
                }
            }
            "Sidebar" => {
                if let SettingValue::Bool(v) = value {
                    self.layout_state.inner.config.sidebar_visible = *v;
                }
            }
            "Streaming" => {
                if let SettingValue::Bool(v) = value {
                    self.ui.display_config.streaming = *v;
                }
            }
            "Timestamps" => {
                if let SettingValue::Bool(v) = value {
                    self.ui.display_config.timestamps = *v;
                }
            }
            "Compact Mode" => {
                if let SettingValue::Bool(v) = value {
                    self.ui.display_config.compact = *v;
                }
            }
            "Bell on Complete" => {
                if let SettingValue::Bool(v) = value {
                    self.ui.display_config.bell_on_complete = *v;
                }
            }
            "Show Reasoning" => {
                if let SettingValue::Bool(v) = value {
                    self.ui.display_config.show_reasoning = *v;
                }
            }
            _ => {}
        }
        self.dirty.mark_all();
        // 持久化设置到 config.toml（P0 修复）
        self.persist_display_config();
    }

    /// 将 DisplayConfig 持久化到 config.toml
    fn persist_display_config(&self) {
        let cfg = &self.ui.display_config;
        let tool_progress_str = match cfg.tool_progress {
            super::state::ToolProgressLevel::Off => "off",
            super::state::ToolProgressLevel::New => "new",
            super::state::ToolProgressLevel::All => "all",
            super::state::ToolProgressLevel::Verbose => "verbose",
        };
        // 使用标准路径（避免引入额外依赖）
        let config_dir = if cfg!(target_os = "windows") {
            std::env::var("APPDATA")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|_| std::path::PathBuf::from("."))
                .join("claw")
        } else {
            std::env::var("HOME")
                .map(|h| std::path::PathBuf::from(h).join(".config").join("claw"))
                .unwrap_or_else(|_| std::path::PathBuf::from("."))
        };
        let path = config_dir.join("config.toml");
        // 使用简单的 TOML 字符串构建（避免引入 toml_edit 依赖）
        let display_section = format!(
            "[display]\nstreaming = {}\ntimestamps = {}\ntool_progress = \"{}\"\ncompact = {}\nbell_on_complete = {}\nshow_reasoning = {}\n",
            cfg.streaming,
            cfg.timestamps,
            tool_progress_str,
            cfg.compact,
            cfg.bell_on_complete,
            cfg.show_reasoning
        );
        if path.exists() {
            // 读取现有配置，替换 [display] 段
            if let Ok(existing) = std::fs::read_to_string(&path) {
                let mut lines: Vec<&str> = existing.lines().collect();
                // 移除已有的 [display] 段
                let mut start_idx = None;
                let mut end_idx = lines.len();
                for (i, line) in lines.iter().enumerate() {
                    let trimmed = line.trim();
                    if trimmed == "[display]" {
                        start_idx = Some(i);
                    } else if start_idx.is_some()
                        && trimmed.starts_with('[')
                        && trimmed.ends_with(']')
                    {
                        end_idx = i;
                        break;
                    }
                }
                if let Some(start) = start_idx {
                    lines.drain(start..end_idx);
                }
                let mut content = lines.join("\n");
                content.push('\n');
                content.push_str(&display_section);
                let _ = std::fs::write(&path, content);
            }
        } else {
            let _ = std::fs::write(&path, display_section);
        }
    }

    pub fn show_confirm_dialog(
        &mut self,
        message: String,
        details: Option<String>,
        action: ConfirmAction,
    ) {
        self.set_mode(AppMode::Confirm(ConfirmDialog {
            message,
            details,
            action,
            selected: ConfirmChoice::No,
        }));
    }

    /// 切换确认对话框中的选择（Yes/No）
    pub(crate) fn toggle_confirm_choice(&mut self) {
        if let AppMode::Confirm(ref mut dialog) = self.layout_state.mode {
            dialog.selected = if dialog.selected == ConfirmChoice::Yes {
                ConfirmChoice::No
            } else {
                ConfirmChoice::Yes
            };
        }
    }

    fn action_kind_for_tool(tool_name: &str) -> ActionKind {
        match tool_name {
            "shell" | "bash" => ActionKind::Shell,
            "file" => ActionKind::File,
            "fetch" => ActionKind::Fetch,
            "grep" | "glob" => ActionKind::Search,
            "mcp" => ActionKind::Mcp,
            _ => ActionKind::Custom(tool_name.to_string()),
        }
    }

    fn parse_tool_args(&mut self, tool_name: &str, args: &str) -> Option<serde_json::Value> {
        if args.is_empty() {
            return Some(serde_json::json!({}));
        }

        match serde_json::from_str::<serde_json::Value>(args) {
            Ok(value) => Some(value),
            Err(e) => {
                self.ui.toasts.error(format!("Invalid arguments: {e}"));
                self.add_message(
                    MessageRole::System,
                    format!("Tool '{tool_name}' argument parse error: {e}"),
                );
                None
            }
        }
    }

    fn tool_exists(&self, tool_name: &str) -> bool {
        self.system
            .tool_catalog
            .iter()
            .any(|tool| tool.name == tool_name)
            || self
                .system
                .tools
                .iter()
                .any(|tool| tool.name() == tool_name)
    }

    fn tool_requires_confirmation(&self, tool_name: &str, arguments: &serde_json::Value) -> bool {
        if let Some(facade) = &self.system.runtime_facade {
            return matches!(
                facade.tool_policy(tool_name, arguments),
                claw_api::PolicyDecision::Confirm { .. }
            );
        }
        #[cfg(test)]
        if let Some(kernel) = &self.system.kernel {
            return matches!(
                kernel.policy_decision(tool_name, arguments),
                claw_api::PolicyDecision::Confirm { .. }
            );
        }
        self.system
            .tool_catalog
            .iter()
            .find(|tool| tool.name == tool_name)
            .map(|tool| tool.requires_confirmation)
            .or_else(|| {
                self.system
                    .tools
                    .iter()
                    .find(|tool| tool.name() == tool_name)
                    .map(|tool| tool.requires_confirmation())
            })
            .unwrap_or(false)
    }

    fn tool_names_for_display(&self) -> Vec<String> {
        if self.system.tool_catalog.is_empty() {
            let mut names: Vec<String> = self
                .system
                .tools
                .iter()
                .map(|tool| tool.name().to_string())
                .collect();
            names.sort();
            names
        } else {
            self.system
                .tool_catalog
                .iter()
                .map(|tool| {
                    let suffix = if tool.requires_confirmation { " *" } else { "" };
                    format!("{}{} - {}", tool.name, suffix, tool.description)
                })
                .collect()
        }
    }

    fn execute_tool_request(
        &mut self,
        tool_name: String,
        args: String,
        confirmed: bool,
        event_prefix: &'static str,
    ) {
        if !self.tool_exists(&tool_name) {
            self.ui
                .toasts
                .error(format!("Tool '{tool_name}' not found"));
            self.add_message(MessageRole::System, format!("Tool '{tool_name}' not found"));
            return;
        }

        let Some(arguments) = self.parse_tool_args(&tool_name, &args) else {
            return;
        };

        self.add_message(
            MessageRole::System,
            format!("Executing tool: {tool_name}..."),
        );
        self.ui.toasts.info(format!("Running {tool_name}"));

        let tx = self.event_tx.clone();
        // Every invocation must own a fresh durable identity. Reusing a
        // tool-name-derived ID makes GraphRunner treat later calls as a
        // replay or idempotency collision, even when the arguments differ.
        let run_id = format!("{event_prefix}{tool_name}-{}", uuid::Uuid::new_v4());
        let action = Action::new(
            run_id.clone(),
            Self::action_kind_for_tool(&tool_name),
            tool_name.clone(),
            arguments,
        );
        let Some(facade) = self.system.runtime_facade.clone() else {
            #[cfg(test)]
            {
                let kernel = if let Some(kernel) = self.system.kernel.clone() {
                    kernel
                } else if !self.system.tools.is_empty() {
                    let kernel = Arc::new(ExecutionKernel::with_tools(
                        self.system.tools.clone(),
                        PolicyGate::default(),
                    ));
                    self.system.tool_catalog = kernel.tool_catalog();
                    self.system.kernel = Some(Arc::clone(&kernel));
                    kernel
                } else {
                    self.ui
                        .toasts
                        .error("Durable runtime facade is not initialized");
                    self.add_message(
                        MessageRole::System,
                        "Tool execution is unavailable until the durable runtime is initialized"
                            .to_string(),
                    );
                    return;
                };
                let tx = self.event_tx.clone();
                let request = ExecutionRequest::new("tui-tool", "tui tool dispatch", action);
                tokio::spawn(async move {
                    let result = if confirmed {
                        kernel.dispatch_confirmed(request).await
                    } else {
                        kernel.dispatch(request).await
                    };
                    let is_error = result.state != ExecutionState::Succeeded;
                    let output = if is_error {
                        result
                            .error
                            .map(|error| error.message)
                            .unwrap_or_else(|| result.output_summary.clone())
                    } else {
                        result.output.text_projection()
                    };
                    let _ = tx
                        .send(TuiEvent::ToolCallComplete {
                            id: run_id,
                            result: output,
                            is_error,
                        })
                        .await;
                });
                return;
            }
            #[cfg(not(test))]
            {
                self.ui
                    .toasts
                    .warning("Tool execution unavailable: durable runtime is not initialized");
                self.add_message(
                    MessageRole::System,
                    "Unavailable: tool execution requires the durable RuntimeFacade".to_string(),
                );
                return;
            }
        };
        tokio::spawn(async move {
            let session = match facade.create_session("Manual tools").await {
                Ok(session) => session,
                Err(error) => {
                    let _ = tx.send(TuiEvent::Error(error.to_string())).await;
                    return;
                }
            };
            let runtime_snapshot = facade.current_snapshot();
            let deadline = tokio::time::Instant::now()
                + std::time::Duration::from_millis(
                    runtime_snapshot
                        .config
                        .runtime
                        .resources
                        .run
                        .max_duration_ms,
                );
            let user_message = format!("Execute tool '{}' from the TUI", action.name);
            let mut events = facade.subscribe();
            let accepted = match facade
                .start_tool(
                    claw_api::CommandRequest {
                        thread_id: session.id,
                        request_id: run_id,
                        user_message: user_message.clone(),
                        snapshot_fingerprint: runtime_snapshot.fingerprint.clone(),
                        agent_id: None,
                        input_parts: Vec::new(),
                        skill_invocations: None,
                    },
                    claw_api::ToolCall {
                        id: action.id,
                        function: claw_api::FunctionCall {
                            name: action.name,
                            arguments: action.arguments.to_string(),
                        },
                    },
                )
                .await
            {
                Ok(accepted) => accepted,
                Err(error) => {
                    let _ = tx.send(TuiEvent::Error(error.to_string())).await;
                    return;
                }
            };
            let mut confirmation_resolved = false;
            loop {
                let snapshot = match facade.get_run_snapshot(&accepted.run_id).await {
                    Ok(snapshot) => snapshot,
                    Err(error) => {
                        let _ = tx.send(TuiEvent::Error(error.to_string())).await;
                        return;
                    }
                };
                if snapshot.state == claw_api::RunLifecycleState::WaitingConfirmation
                    && confirmed
                    && !confirmation_resolved
                {
                    if let Err(error) = facade.resume(&accepted.run_id, true).await {
                        let _ = tx
                            .send(TuiEvent::Error(format!(
                                "{error} (run: {})",
                                accepted.run_id
                            )))
                            .await;
                        return;
                    }
                    confirmation_resolved = true;
                } else if (snapshot.state == claw_api::RunLifecycleState::WaitingConfirmation
                    && !confirmed)
                    || snapshot.recovery_required
                {
                    emit_operator_snapshot_projection(&tx, &accepted, &user_message, snapshot)
                        .await;
                    return;
                } else if snapshot.state.is_terminal()
                    || snapshot.state == claw_api::RunLifecycleState::CompletedPendingAck
                {
                    if matches!(
                        snapshot.state,
                        claw_api::RunLifecycleState::CompletedPendingAck
                            | claw_api::RunLifecycleState::Completed
                    ) {
                        let outcome = facade.tool_outcome(&accepted.run_id).await;
                        let output = match outcome {
                            Ok(claw_runtime::GraphOutcome::Completed(result)) => {
                                result.output.text_projection()
                            }
                            Ok(claw_runtime::GraphOutcome::Recovered(output)) => {
                                output.text_projection()
                            }
                            other => {
                                let _ = tx
                                    .send(TuiEvent::Error(format!(
                                        "Tool result unavailable for run {}: {other:?}",
                                        accepted.run_id
                                    )))
                                    .await;
                                return;
                            }
                        };
                        if tx
                            .send(TuiEvent::ToolCallComplete {
                                id: accepted.run_id.clone(),
                                result: output,
                                is_error: false,
                            })
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    emit_snapshot_projection(&facade, &tx, &accepted, &user_message, snapshot)
                        .await;
                    return;
                } else {
                    match tokio::time::timeout_at(deadline, events.recv()).await {
                        Ok(Ok(_))
                        | Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {}
                        other => {
                            let _ = tx
                                .send(TuiEvent::Error(format!(
                                    "Tool result remains pending for run {}: {other:?}",
                                    accepted.run_id
                                )))
                                .await;
                            return;
                        }
                    }
                }
            }
        });
    }

    pub(crate) fn handle_command_mode(&mut self, key: crossterm::event::KeyEvent) {
        match key.code {
            crossterm::event::KeyCode::Esc => {
                self.set_mode(AppMode::Ready);
                self.chat.input.clear();
            }
            crossterm::event::KeyCode::Enter => {
                self.execute_command();
                self.set_mode(AppMode::Ready);
            }
            crossterm::event::KeyCode::Up => {
                if let Some(cmd) = self.ui.commands.history_up() {
                    self.chat.input = cmd.to_string();
                    self.chat.cursor_position = self.chat.input.len();
                }
            }
            crossterm::event::KeyCode::Down => {
                if let Some(cmd) = self.ui.commands.history_down() {
                    self.chat.input = cmd.to_string();
                    self.chat.cursor_position = self.chat.input.len();
                }
            }
            crossterm::event::KeyCode::Tab => {
                self.ui.commands.get_suggestions(&self.chat.input);
                if let Some(suggestion) = self.ui.commands.next_suggestion() {
                    self.chat.input = suggestion.to_string();
                    self.chat.cursor_position = self.chat.input.len();
                }
            }
            crossterm::event::KeyCode::BackTab => {
                self.ui.commands.get_suggestions(&self.chat.input);
                if let Some(suggestion) = self.ui.commands.prev_suggestion() {
                    self.chat.input = suggestion.to_string();
                    self.chat.cursor_position = self.chat.input.len();
                }
            }
            crossterm::event::KeyCode::Char(c) => {
                self.chat.input.push(c);
                self.chat.cursor_position = self.chat.input.len();
            }
            crossterm::event::KeyCode::Backspace => {
                if self.chat.cursor_position > 0 {
                    let cursor_position = self.chat.cursor_position.min(self.chat.input.len());
                    let cursor_position = if self.chat.input.is_char_boundary(cursor_position) {
                        cursor_position
                    } else {
                        self.chat
                            .input
                            .char_indices()
                            .map(|(idx, _)| idx)
                            .take_while(|&idx| idx < cursor_position)
                            .last()
                            .unwrap_or(0)
                    };
                    let previous_position = self
                        .chat
                        .input
                        .char_indices()
                        .map(|(idx, _)| idx)
                        .take_while(|&idx| idx < cursor_position)
                        .last()
                        .unwrap_or(0);
                    self.chat.input.drain(previous_position..cursor_position);
                    self.chat.cursor_position = previous_position;
                }
                if self.chat.input.is_empty() {
                    self.set_mode(AppMode::Ready);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn execute_command(&mut self) {
        let cmd = self.chat.input.clone();
        self.chat.input.clear();
        self.ui.commands.add_to_history(cmd.clone());

        let parts: Vec<&str> = cmd.splitn(2, ' ').collect();
        let command = parts[0];
        let args = if parts.len() > 1 { parts[1].trim() } else { "" };

        // 记录命令使用次数（用于命令面板排序）
        self.ui.commands.record_use(command);

        match command {
            ":q" | ":quit" => {
                self.show_confirm_dialog(
                    "Are you sure you want to quit?".to_string(),
                    None,
                    ConfirmAction::Quit,
                );
            }
            ":clear" => {
                self.clear_chat_history();
                self.ui.toasts.success("Chat history cleared");
            }
            ":help" => {
                let help_text = self.ui.commands.get_help_text();
                self.add_message(MessageRole::System, help_text);
            }
            ":agent" => {
                let Some(facade) = self.system.runtime_facade.clone() else {
                    self.handle_event(TuiEvent::CapabilityUnavailable {
                        feature: "agent registry".to_string(),
                        reason: "RuntimeFacade is not initialized".to_string(),
                    });
                    return;
                };
                if args.is_empty() {
                    let tx = self.event_tx.clone();
                    tokio::spawn(async move {
                        match facade.try_list_agents().await {
                            Err(error) => {
                                let _ = tx
                                    .send(TuiEvent::Error(format!(
                                        "Agent projection unavailable: {error}"
                                    )))
                                    .await;
                            }
                            Ok(agents) if agents.is_empty() => {
                                let _ = tx
                                    .send(TuiEvent::Notice(
                                        "No durable agents are registered".to_string(),
                                    ))
                                    .await;
                            }
                            Ok(agents) => {
                                let listing = agents
                                    .into_iter()
                                    .map(|agent| {
                                        format!(
                                            "{}  [{:?}]  active={}  model={}",
                                            agent.id, agent.status, agent.active_runs, agent.model
                                        )
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                let _ = tx
                                    .send(TuiEvent::Notice(format!("Available agents:\n{listing}")))
                                    .await;
                            }
                        }
                    });
                    self.add_message(
                        MessageRole::System,
                        "Usage: :agent <id> selects the agent for the next request".to_string(),
                    );
                } else {
                    let agent_id = args.to_string();
                    self.system.selected_agent_id = Some(agent_id.clone());
                    self.add_message(
                        MessageRole::System,
                        format!(
                            "Next request will use agent '{agent_id}'; RuntimeFacade validates its durable status"
                        ),
                    );
                }
            }
            ":model" => {
                let Some(facade) = self.system.runtime_facade.clone() else {
                    self.handle_event(TuiEvent::CapabilityUnavailable {
                        feature: "model configuration".to_string(),
                        reason: "RuntimeFacade is not initialized".to_string(),
                    });
                    return;
                };
                if args.is_empty() {
                    let provider_name = facade.current_provider_name();
                    let current_model = facade.current_model();
                    let info = format!(
                        "Current provider: {provider_name}\nCurrent model: {current_model}\nUsage: :model <name>"
                    );
                    if !facade.current_provider_capabilities().model_discovery {
                        self.add_message(MessageRole::System, info);
                        self.handle_event(TuiEvent::CapabilityUnavailable {
                            feature: "model discovery".to_string(),
                            reason: "The active provider does not advertise model discovery"
                                .to_string(),
                        });
                        return;
                    }
                    let tx = self.event_tx.clone();
                    tokio::spawn(async move {
                        match facade.available_models().await {
                            Ok(models) if !models.is_empty() => {
                                let list = models.join("\n  ");
                                let _ = tx
                                    .send(crate::app::TuiEvent::Notice(format!(
                                        "Available models:\n  {list}"
                                    )))
                                    .await;
                            }
                            Ok(_) => {
                                let _ = tx
                                    .send(crate::app::TuiEvent::Notice(
                                        "No models available from provider".to_string(),
                                    ))
                                    .await;
                            }
                            Err(e) => {
                                let _ = tx
                                    .send(crate::app::TuiEvent::Error(format!(
                                        "Failed to fetch models: {e}"
                                    )))
                                    .await;
                            }
                        }
                    });
                    self.add_message(MessageRole::System, info);
                } else {
                    let model = args.to_string();
                    let provider_name = facade.current_provider_name();
                    let tx = self.event_tx.clone();
                    tokio::spawn(async move {
                        match facade.update_model(model.clone()).await {
                            Ok(_) => {
                                let _ = tx
                                    .send(crate::app::TuiEvent::ConfigUpdated {
                                        model,
                                        provider: provider_name,
                                    })
                                    .await;
                            }
                            Err(RuntimeFacadeError::Claw(
                                ClawError::GovernanceApprovalRequired {
                                    proposal_id,
                                    target,
                                    ..
                                },
                            )) => {
                                let _ = tx
                                    .send(crate::app::TuiEvent::GovernanceApprovalRequired {
                                        proposal_id,
                                        target,
                                    })
                                    .await;
                            }
                            Err(error) => {
                                let _ = tx
                                    .send(crate::app::TuiEvent::Error(format!(
                                        "Model update failed: {error}"
                                    )))
                                    .await;
                            }
                        }
                    });
                    self.add_message(
                        MessageRole::System,
                        format!("Preparing model switch to {args} through RuntimeFacade..."),
                    );
                }
            }
            ":memory" => match args {
                "clear" => {
                    if let Some(facade) = self.system.runtime_facade.clone() {
                        let tx = self.event_tx.clone();
                        self.ui.toasts.info("Clearing memory...");
                        tokio::spawn(async move {
                            match facade.clear_memory().await {
                                Ok(()) => {
                                    let _ = tx
                                        .send(crate::app::TuiEvent::Notice(
                                            "Memory cleared successfully".to_string(),
                                        ))
                                        .await;
                                }
                                Err(e) => {
                                    let _ = tx
                                        .send(crate::app::TuiEvent::Error(format!(
                                            "Memory clear failed: {e}"
                                        )))
                                        .await;
                                }
                            }
                        });
                    } else {
                        self.ui.toasts.warning("Memory system not connected");
                        self.add_message(
                            MessageRole::System,
                            "Memory system not connected. Configure memory in config.toml"
                                .to_string(),
                        );
                    }
                }
                "stats" => {
                    if let Some(facade) = self.system.runtime_facade.clone() {
                        let tx = self.event_tx.clone();
                        let local_count = self.chat.chat_panel.messages.len();
                        tokio::spawn(async move {
                            match facade.memory_count().await {
                                Ok(mem_count) => {
                                    let _ = tx.send(crate::app::TuiEvent::Notice(
                                        format!(
                                            "Memory stats:\n  Chat messages: {local_count}\n  Memory entries: {mem_count}\n  Status: connected"
                                        )
                                    )).await;
                                }
                                Err(e) => {
                                    let _ = tx
                                        .send(crate::app::TuiEvent::Error(format!(
                                            "Memory stats error: {e}"
                                        )))
                                        .await;
                                }
                            }
                        });
                    } else {
                        let count = self.chat.chat_panel.messages.len();
                        self.add_message(
                            MessageRole::System,
                            format!(
                                "Memory stats:\n  Chat messages: {count}\n  Memory system: not connected"
                            ),
                        );
                    }
                }
                _ => {
                    self.add_message(
                            MessageRole::System,
                            "Memory commands:\n  :memory stats - Show statistics\n  :memory clear  - Clear memory".to_string(),
                        );
                }
            },
            ":tool" => {
                if args.is_empty() {
                    let tool_names = self.tool_names_for_display();
                    if tool_names.is_empty() {
                        self.add_message(MessageRole::System, "No tools loaded".to_string());
                    } else {
                        self.add_message(
                            MessageRole::System,
                            format!("Available tools:\n  {}", tool_names.join("\n  ")),
                        );
                    }
                } else {
                    // 解析工具名和参数
                    let tool_parts: Vec<&str> = args.splitn(2, ' ').collect();
                    let tool_name = tool_parts[0];
                    let tool_args = if tool_parts.len() > 1 {
                        tool_parts[1].trim()
                    } else {
                        ""
                    };

                    if !self.tool_exists(tool_name) {
                        self.ui
                            .toasts
                            .error(format!("Tool '{tool_name}' not found"));
                        self.add_message(
                            MessageRole::System,
                            format!(
                                "Tool '{tool_name}' not found. Use :tool to list available tools."
                            ),
                        );
                    } else {
                        let Some(arguments) = self.parse_tool_args(tool_name, tool_args) else {
                            return;
                        };
                        if self.tool_requires_confirmation(tool_name, &arguments) {
                            self.show_confirm_dialog(
                                format!("Tool '{}' requires confirmation. Execute?", tool_name),
                                (!tool_args.is_empty()).then(|| tool_args.to_string()),
                                ConfirmAction::ExecuteTool {
                                    tool_name: tool_name.to_string(),
                                    args: tool_args.to_string(),
                                },
                            );
                        } else {
                            self.execute_tool_request(
                                tool_name.to_string(),
                                tool_args.to_string(),
                                false,
                                "cmd_",
                            );
                        }
                    }
                }
            }
            ":status" => {
                let uptime = self.uptime();
                let msg_count = self.chat.chat_panel.messages.len();
                let tool_count = self.system.tool_catalog.len();
                let (provider_name, memory_status, capability_summary) = self
                    .system
                    .runtime_facade
                    .as_ref()
                    .map(|facade| {
                        (
                            facade.current_provider_name(),
                            "connected",
                            self.system.capability_summary(),
                        )
                    })
                    .unwrap_or_else(|| {
                        (
                            "unavailable".to_string(),
                            "unavailable",
                            "unavailable (RuntimeFacade not initialized)".to_string(),
                        )
                    });

                self.add_message(
                    MessageRole::System,
                    format!(
                        "System Status:\n  Uptime: {uptime}\n  Messages: {msg_count}\n  Provider: {provider_name}\n  Memory: {memory_status}\n  Tools: {tool_count}\n  Capabilities: {capability_summary}"
                    ),
                );
            }
            ":history" => {
                if self.ui.commands.history.is_empty() {
                    self.add_message(MessageRole::System, "No command history".to_string());
                } else {
                    let history_text: Vec<String> = self
                        .ui
                        .commands
                        .history
                        .iter()
                        .enumerate()
                        .map(|(i, cmd)| format!("  {}: {}", i + 1, cmd))
                        .collect();
                    self.add_message(
                        MessageRole::System,
                        format!("Command History:\n{}", history_text.join("\n")),
                    );
                }
            }
            ":setup" => {
                self.ui.setup_wizard = Some(crate::startup::SetupWizard::first_run());
                self.ui.toasts.info("Setup wizard started");
            }
            _ => {
                self.ui.toasts.error(format!("Unknown command: {command}"));
                self.add_message(
                    MessageRole::System,
                    format!("Unknown command: {command}\nType :help for available commands"),
                );
            }
        }
    }

    /// 打开命令面板（VS Code / lazygit 风格）
    pub fn open_command_palette(&mut self) {
        self.overlays.palette_query.clear();
        self.overlays.palette_cursor = 0;
        self.update_palette_results();
        self.set_mode(AppMode::CommandPalette);
    }

    /// 打开模型选择器（opencode 风格）
    pub fn open_model_selector(&mut self) {
        // 使用真正的 ModelPicker 模式
        self.open_model_picker();
    }

    /// 更新命令面板的过滤结果（使用模糊搜索）
    fn update_palette_results(&mut self) {
        let matcher = crate::fuzzy::FuzzyMatcher::new();
        let query = &self.overlays.palette_query;

        if query.is_empty() {
            // 显示所有命令
            let mut all: Vec<String> = self
                .ui
                .commands
                .commands
                .keys()
                .map(|k| format!(":{k}"))
                .collect();
            all.sort();
            self.overlays.palette_results = all;
        } else {
            let mut scored: Vec<(f64, String)> = self
                .ui
                .commands
                .commands
                .iter()
                .filter_map(|(name, cmd)| {
                    if let Some(result) = matcher.match_pattern(query, name) {
                        return Some((result.score, format!(":{name}")));
                    }
                    for alias in &cmd.aliases {
                        if let Some(result) = matcher.match_pattern(query, alias) {
                            return Some((result.score, format!(":{name}")));
                        }
                    }
                    if let Some(result) = matcher.match_pattern(query, &cmd.description) {
                        return Some((result.score * 0.5, format!(":{name}")));
                    }
                    None
                })
                .collect();
            scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
            self.overlays.palette_results = scored.into_iter().map(|(_, s)| s).collect();
        }

        if self.overlays.palette_cursor >= self.overlays.palette_results.len() {
            self.overlays.palette_cursor = self.overlays.palette_results.len().saturating_sub(1);
        }
    }

    /// 处理命令面板键盘输入
    pub(crate) fn handle_palette_input(&mut self, key: crossterm::event::KeyEvent) {
        match key.code {
            crossterm::event::KeyCode::Esc => {
                self.set_mode(AppMode::Ready);
            }
            crossterm::event::KeyCode::Enter => {
                if let Some(cmd) = self
                    .overlays
                    .palette_results
                    .get(self.overlays.palette_cursor)
                    .cloned()
                {
                    self.set_mode(AppMode::Ready);
                    self.chat.input = cmd;
                    self.execute_command();
                }
            }
            crossterm::event::KeyCode::Up => {
                self.overlays.palette_cursor = self.overlays.palette_cursor.saturating_sub(1);
            }
            crossterm::event::KeyCode::Down
                if self.overlays.palette_cursor + 1 < self.overlays.palette_results.len() =>
            {
                self.overlays.palette_cursor += 1;
            }
            crossterm::event::KeyCode::Char(c)
                if !key
                    .modifiers
                    .contains(crossterm::event::KeyModifiers::CONTROL) =>
            {
                self.overlays.palette_query.push(c);
                self.update_palette_results();
            }
            crossterm::event::KeyCode::Backspace => {
                self.overlays.palette_query.pop();
                self.update_palette_results();
            }
            _ => {}
        }
    }
    /// Run the canonical durable agent loop. TUI rendering receives a final
    /// chunk plus the bounded canonical history; tools never use a UI-local
    /// dispatch path.
    pub fn spawn_llm_request(&mut self, user_message: String) {
        if self.system.runtime_facade.is_none() {
            self.ui
                .toasts
                .error("Durable runtime facade is not initialized");
            self.input_queue.stop_running();
            self.system.clear_active_task();
            self.layout_state.status = "Ready".to_string();
            self.dirty.mark_all();
            return;
        }
        self.spawn_facade_request(user_message);
    }

    /// Adapt canonical RuntimeEvents into terminal rendering events. The TUI
    /// is intentionally a consumer: it does not bind providers or dispatch
    /// GraphRunner commands itself.
    fn spawn_facade_request(&mut self, user_message: String) {
        let Some(facade) = self.system.runtime_facade.clone() else {
            return;
        };
        let request_id = format!("tui-{}", uuid::Uuid::new_v4());
        let fingerprint = facade.current_snapshot().fingerprint.clone();
        let tx = self.event_tx.clone();
        let selected_agent_id = self.system.selected_agent_id.clone();
        let agent_label = selected_agent_id.as_deref().unwrap_or("thread-default");
        // Keep the request identity while admission is still pending. This
        // lets the event reducer reject stale acceptance/failure events when a
        // request is cancelled or superseded before a durable run exists.
        self.system.active_run_id = None;
        self.system.active_request_id = Some(request_id.clone());
        self.layout_state.status = format!("Thinking... [{agent_label}]");
        self.start_progress("Waiting for response...");
        self.chat.chat_panel.is_streaming = true;
        let task = tokio::spawn(async move {
            let events = facade.subscribe();
            let accepted = match facade
                .start(claw_api::CommandRequest {
                    skill_invocations: None,
                    thread_id: "tui-session".to_string(),
                    request_id: request_id.clone(),
                    user_message: user_message.clone(),
                    snapshot_fingerprint: fingerprint,
                    agent_id: selected_agent_id,
                    input_parts: Vec::new(),
                })
                .await
            {
                Ok(accepted) => accepted,
                Err(error) => {
                    let _ = tx
                        // No durable run ID exists on admission failure. An
                        // empty run_id is the presentation contract for this
                        // pre-accept failure; request_id still protects it
                        // from clearing a newer request's state.
                        .send(TuiEvent::RuntimeFailed {
                            run_id: String::new(),
                            request_id,
                            error: error.runtime_error_info(),
                        })
                        .await;
                    return;
                }
            };
            let _ = tx
                .send(TuiEvent::RuntimeRunAccepted {
                    run_id: accepted.run_id.clone(),
                    request_id: accepted.request_id.clone(),
                    snapshot_fingerprint: accepted.snapshot_fingerprint.clone(),
                })
                .await;
            let mut last_sequence = 0;
            if accepted.replay
                && let Ok(snapshot) = facade.get_run_snapshot(&accepted.run_id).await
            {
                last_sequence = snapshot.sequence;
                if emit_snapshot_projection(&facade, &tx, &accepted, &user_message, snapshot).await
                {
                    return;
                }
            }
            consume_runtime_events(facade, tx, events, accepted, user_message, last_sequence).await;
        });
        self.system.active_agent_task = Some(task.abort_handle());
    }

    /// Undo 撤销功能：回滚到上一个 snapshot 状态并同步渲染
    pub fn undo(&mut self) {
        if self.system.active_run_id.is_some() {
            self.ui
                .toasts
                .warning("Cancel the active durable run before undo");
            return;
        }
        if let Some(snapshot) = self.system.snapshots.pop() {
            if let Some(task) = self.system.active_agent_task.take() {
                task.abort();
            }
            self.input_queue.clear_all();
            self.chat.chat_panel.finish_streaming();
            self.stop_progress();
            self.layout_state.inner.sidebar.tool_viz.cancel_running();
            self.system.clear_active_task();
            self.system.pending_agent_recovery_messages = None;
            self.system.context.restore(snapshot);
            self.sync_messages_from_context();
            let estimated_tokens = self.system.context.estimated_tokens();
            self.system.current_tokens = estimated_tokens as u32;
            self.system.context_usage = if self.system.max_tokens > 0 {
                (estimated_tokens as f32) / (self.system.max_tokens as f32)
            } else {
                0.0
            };
            self.ui.toasts.success("Undo: context rolled back");
            self.dirty.mark(
                RenderRegions::MAIN
                    | RenderRegions::STATUS
                    | RenderRegions::SIDEBAR
                    | RenderRegions::OVERLAY,
            );
        } else {
            self.ui.toasts.warning("Nothing to undo");
        }
    }

    /// Handle diff viewer keyboard input
    pub fn handle_diff_viewer_input(&mut self, key: crossterm::event::KeyEvent) {
        match key.code {
            crossterm::event::KeyCode::Esc | crossterm::event::KeyCode::Char('d') => {
                self.overlays.diff_visible = false;
                self.layout_state.status = "Diff viewer closed".to_string();
            }
            crossterm::event::KeyCode::Up => {
                self.overlays.diff_viewer.scroll_up();
            }
            crossterm::event::KeyCode::Down => {
                self.overlays.diff_viewer.scroll_down();
            }
            crossterm::event::KeyCode::Home => {
                self.overlays.diff_viewer.scroll_to_top();
            }
            crossterm::event::KeyCode::End => {
                self.overlays.diff_viewer.scroll_to_bottom();
            }
            _ => {}
        }
    }

    /// Open the context menu at a centered position
    pub fn open_context_menu(&mut self) {
        self.overlays.context_menu = crate::context_menu::panel_context_menu();
        let area = ratatui::layout::Rect::new(
            0,
            0,
            self.layout_state.inner.width,
            self.layout_state.inner.height,
        );
        self.overlays.context_menu.open_centered(area);
    }

    /// Handle context menu keyboard input
    pub fn handle_context_menu_input(&mut self, key: crossterm::event::KeyEvent) {
        match key.code {
            crossterm::event::KeyCode::Esc | crossterm::event::KeyCode::Char('q') => {
                self.overlays.context_menu.close();
            }
            crossterm::event::KeyCode::Up => {
                self.overlays.context_menu.select_prev();
            }
            crossterm::event::KeyCode::Down => {
                self.overlays.context_menu.select_next();
            }
            crossterm::event::KeyCode::Enter => {
                if let Some(action) = self.overlays.context_menu.execute_selected() {
                    self.execute_menu_action(action);
                }
            }
            _ => {}
        }
    }

    /// Execute a context menu action
    fn execute_menu_action(&mut self, action: crate::context_menu::MenuAction) {
        use crate::context_menu::MenuAction;
        match action {
            MenuAction::SwitchPanel(panel) => {
                self.layout_state.inner.set_panel(panel);
                self.layout_state.status = format!("Panel: {}", panel.name());
            }
            MenuAction::ToggleSidebar => {
                self.toggle_sidebar();
            }
            MenuAction::CycleSplitMode => {
                self.layout_state.inner.cycle_split_mode();
                self.layout_state.status = format!(
                    "Split: {}",
                    self.layout_state.inner.config.split_mode.name()
                );
            }
            MenuAction::SwapSplitPanels => {
                if self.layout_state.inner.config.split_mode != crate::layout::SplitMode::Single {
                    self.layout_state.inner.swap_split_panels();
                }
            }
            MenuAction::OpenCommandPalette => {
                self.open_command_palette();
            }
            MenuAction::OpenHelp => {
                self.overlays.help.toggle();
            }
            MenuAction::ClearChat => {
                self.chat.messages.clear();
                self.chat.chat_panel.clear_messages();
                self.ui.toasts.success("Chat cleared");
            }
            MenuAction::Quit => {
                self.layout_state.should_quit = true;
            }
            MenuAction::Copy | MenuAction::Paste | MenuAction::SelectAll => {
                // Clipboard operations
                match action {
                    MenuAction::Copy => {
                        // Copy last assistant message to clipboard
                        let last_msg = self
                            .chat
                            .chat_panel
                            .messages
                            .iter()
                            .rev()
                            .find(|m| m.role == MessageRole::Assistant)
                            .map(|m| m.content.clone());
                        if let Some(text) = last_msg {
                            match crate::clipboard::copy_to_clipboard(&text) {
                                Ok(()) => self.ui.toasts.success("Copied to clipboard"),
                                Err(e) => self.ui.toasts.error(format!("Copy failed: {e}")),
                            }
                        } else {
                            self.ui.toasts.warning("No assistant message to copy");
                        }
                    }
                    MenuAction::Paste => match crate::clipboard::paste_from_clipboard() {
                        Ok(text) => {
                            for ch in text.chars() {
                                self.chat.chat_panel.input.input_char(ch);
                            }
                            self.ui.toasts.success("Pasted from clipboard");
                        }
                        Err(e) => self.ui.toasts.error(format!("Paste failed: {e}")),
                    },
                    MenuAction::SelectAll => {
                        // Select all text in input (visual feedback)
                        self.ui.toasts.info("Select all");
                    }
                    _ => {}
                }
            }
            MenuAction::None => {}
            MenuAction::Custom(id) => {
                self.layout_state.status = format!("Custom action: {id}");
            }
        }
    }
}

async fn emit_snapshot_projection(
    facade: &Arc<RuntimeFacade>,
    tx: &tokio::sync::mpsc::Sender<TuiEvent>,
    accepted: &claw_runtime::RunAccepted,
    user_message: &str,
    snapshot: RunSnapshot,
) -> bool {
    if let Some(ecc) = snapshot.ecc.clone() {
        let _ = tx.send(TuiEvent::EccUpdated { cycle: ecc }).await;
    }
    match snapshot.state {
        claw_api::RunLifecycleState::Completed
        | claw_api::RunLifecycleState::CompletedPendingAck => {
            let receipt = Arc::new(DeliveryReceipt::new());
            if tx
                .send(TuiEvent::ChatComplete {
                    messages: snapshot.messages,
                    delivery_receipt: Some(Arc::clone(&receipt)),
                })
                .await
                .is_err()
            {
                return true;
            }
            if receipt.wait().await {
                let _ = facade.acknowledge(&snapshot.run_id).await;
            }
            true
        }
        claw_api::RunLifecycleState::WaitingConfirmation
        | claw_api::RunLifecycleState::RecoveryRequired => {
            emit_operator_snapshot_projection(tx, accepted, user_message, snapshot).await
        }
        claw_api::RunLifecycleState::Cancelled => {
            let _ = tx
                .send(TuiEvent::RuntimeRunCancelled {
                    run_id: accepted.run_id.clone(),
                    request_id: accepted.request_id.clone(),
                    reason: "replayed cancelled run".to_string(),
                })
                .await;
            true
        }
        claw_api::RunLifecycleState::Failed => {
            let _ = tx
                .send(failed_snapshot_projection(accepted, &snapshot))
                .await;
            true
        }
        _ => false,
    }
}

/// Project an operator-paused run that the user must resolve.
///
/// A missing `pending_action` is a durable inconsistency, not an absence of
/// work: the run is parked on an operator state that can never be advanced
/// without an action summary. The CLI reports this condition explicitly, so
/// the TUI must not `return true` in silence and strand the run.
async fn emit_operator_snapshot_projection(
    tx: &tokio::sync::mpsc::Sender<TuiEvent>,
    accepted: &claw_runtime::RunAccepted,
    user_message: &str,
    snapshot: RunSnapshot,
) -> bool {
    let Some(action) = snapshot.pending_action else {
        let _ = tx
            .send(TuiEvent::Error(format!(
                "Run {} is paused in {:?} but its durable snapshot has no durable action \
                 summary, so it cannot be resolved from the TUI.",
                accepted.run_id, snapshot.state
            )))
            .await;
        return true;
    };
    let event = match snapshot.state {
        claw_api::RunLifecycleState::WaitingConfirmation => TuiEvent::AgentConfirmationRequired {
            request_id: accepted.request_id.clone(),
            snapshot_fingerprint: accepted.snapshot_fingerprint.clone(),
            trace_id: accepted.trace_id.clone(),
            run_id: accepted.run_id.clone(),
            user_message: user_message.to_string(),
            tool_name: action.tool_name,
            reason: action.reason,
        },
        _ => TuiEvent::AgentRecoveryRequired {
            request_id: accepted.request_id.clone(),
            snapshot_fingerprint: accepted.snapshot_fingerprint.clone(),
            trace_id: accepted.trace_id.clone(),
            run_id: accepted.run_id.clone(),
            user_message: user_message.to_string(),
            tool_name: action.tool_name,
            action_id: action.action_id,
            messages: snapshot.messages,
        },
    };
    let _ = tx.send(event).await;
    true
}

fn failed_snapshot_projection(
    accepted: &claw_runtime::RunAccepted,
    snapshot: &RunSnapshot,
) -> TuiEvent {
    match snapshot.error.clone() {
        Some(error) => TuiEvent::RuntimeFailed {
            run_id: accepted.run_id.clone(),
            request_id: accepted.request_id.clone(),
            error,
        },
        None => TuiEvent::Error("Durable run failed without an error projection".to_string()),
    }
}

async fn resynchronize_runtime_snapshot<
    LoadSnapshot,
    LoadSnapshotFuture,
    ProjectSnapshot,
    ProjectSnapshotFuture,
>(
    tx: &tokio::sync::mpsc::Sender<TuiEvent>,
    accepted: &claw_runtime::RunAccepted,
    last_sequence: &mut u64,
    load_snapshot: &mut LoadSnapshot,
    project_snapshot: &mut ProjectSnapshot,
) -> bool
where
    LoadSnapshot: FnMut(String) -> LoadSnapshotFuture,
    LoadSnapshotFuture: std::future::Future<Output = Result<RunSnapshot, String>>,
    ProjectSnapshot: FnMut(RunSnapshot) -> ProjectSnapshotFuture,
    ProjectSnapshotFuture: std::future::Future<Output = bool>,
{
    match load_snapshot(accepted.run_id.clone()).await {
        Ok(snapshot) if snapshot.snapshot_fingerprint == accepted.snapshot_fingerprint => {
            *last_sequence = snapshot.sequence;
            project_snapshot(snapshot).await
        }
        Ok(_) => {
            tracing::warn!(
                run_id = %accepted.run_id,
                "ignored snapshot compensation with a different fingerprint"
            );
            false
        }
        Err(error) => {
            let _ = tx
                .send(TuiEvent::Error(format!(
                    "Runtime snapshot compensation failed: {error}"
                )))
                .await;
            true
        }
    }
}

async fn consume_runtime_events(
    facade: Arc<RuntimeFacade>,
    tx: tokio::sync::mpsc::Sender<TuiEvent>,
    events: tokio::sync::broadcast::Receiver<claw_api::RuntimeEvent>,
    accepted: claw_runtime::RunAccepted,
    user_message: String,
    last_sequence: u64,
) {
    let snapshot_facade = Arc::clone(&facade);
    let projection_facade = Arc::clone(&facade);
    let projection_tx = tx.clone();
    let projection_accepted = accepted.clone();
    let projection_user_message = user_message.clone();
    consume_runtime_events_with_snapshot_source(
        tx,
        events,
        accepted,
        user_message,
        last_sequence,
        move |run_id| {
            let facade = Arc::clone(&snapshot_facade);
            async move {
                facade
                    .get_run_snapshot(&run_id)
                    .await
                    .map_err(|error| error.to_string())
            }
        },
        move |snapshot| {
            let facade = Arc::clone(&projection_facade);
            let tx = projection_tx.clone();
            let accepted = projection_accepted.clone();
            let user_message = projection_user_message.clone();
            async move {
                emit_snapshot_projection(&facade, &tx, &accepted, &user_message, snapshot).await
            }
        },
    )
    .await;
}

// Injected snapshot callbacks keep lag recovery deterministic in regression tests.
#[allow(clippy::too_many_arguments)]
async fn consume_runtime_events_with_snapshot_source<
    LoadSnapshot,
    LoadSnapshotFuture,
    ProjectSnapshot,
    ProjectSnapshotFuture,
>(
    tx: tokio::sync::mpsc::Sender<TuiEvent>,
    mut events: tokio::sync::broadcast::Receiver<claw_api::RuntimeEvent>,
    accepted: claw_runtime::RunAccepted,
    user_message: String,
    mut last_sequence: u64,
    mut load_snapshot: LoadSnapshot,
    mut project_snapshot: ProjectSnapshot,
) where
    LoadSnapshot: FnMut(String) -> LoadSnapshotFuture,
    LoadSnapshotFuture: std::future::Future<Output = Result<RunSnapshot, String>>,
    ProjectSnapshot: FnMut(RunSnapshot) -> ProjectSnapshotFuture,
    ProjectSnapshotFuture: std::future::Future<Output = bool>,
{
    loop {
        let event = match events.recv().await {
            Ok(event) => event,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                tracing::warn!(
                    run_id = %accepted.run_id,
                    skipped,
                    "TUI runtime event adapter lagged; resynchronizing durable snapshot"
                );
                if resynchronize_runtime_snapshot(
                    &tx,
                    &accepted,
                    &mut last_sequence,
                    &mut load_snapshot,
                    &mut project_snapshot,
                )
                .await
                {
                    return;
                }
                continue;
            }
            Err(error) => {
                let _ = tx
                    .send(TuiEvent::Error(format!(
                        "Runtime event adapter failed: {error}"
                    )))
                    .await;
                return;
            }
        };
        if event.run_id.as_deref() != Some(accepted.run_id.as_str())
            || event.request_id != accepted.request_id
        {
            continue;
        }
        if event.snapshot_fingerprint != accepted.snapshot_fingerprint {
            tracing::warn!(
                run_id = %accepted.run_id,
                request_id = %accepted.request_id,
                event_fingerprint = %event.snapshot_fingerprint,
                expected_fingerprint = %accepted.snapshot_fingerprint,
                "ignored runtime event with a different snapshot fingerprint"
            );
            continue;
        }
        if event.sequence <= last_sequence {
            continue;
        }
        if event.sequence > last_sequence.saturating_add(1) {
            if resynchronize_runtime_snapshot(
                &tx,
                &accepted,
                &mut last_sequence,
                &mut load_snapshot,
                &mut project_snapshot,
            )
            .await
            {
                return;
            }
            continue;
        }
        last_sequence = event.sequence;

        match event.kind {
            claw_api::RuntimeEventKind::Snapshot { snapshot } => {
                if project_snapshot(*snapshot).await {
                    return;
                }
            }
            claw_api::RuntimeEventKind::Token { content } => {
                if tx.send(TuiEvent::ChatUpdate(content)).await.is_err() {
                    return;
                }
            }
            claw_api::RuntimeEventKind::ToolStarted {
                action_id,
                tool_name,
            } => {
                let _ = tx
                    .send(TuiEvent::ToolCallStart {
                        id: action_id,
                        name: tool_name,
                        arguments: String::new(),
                    })
                    .await;
            }
            claw_api::RuntimeEventKind::ToolCompleted {
                action_id,
                output,
                is_error,
                ..
            } => {
                let _ = tx
                    .send(TuiEvent::ToolCallComplete {
                        id: action_id,
                        result: output,
                        is_error,
                    })
                    .await;
            }
            claw_api::RuntimeEventKind::ConfirmationRequired { tool_name, reason } => {
                let _ = tx
                    .send(TuiEvent::AgentConfirmationRequired {
                        request_id: accepted.request_id.clone(),
                        snapshot_fingerprint: accepted.snapshot_fingerprint.clone(),
                        trace_id: accepted.trace_id.clone(),
                        run_id: accepted.run_id.clone(),
                        user_message: user_message.clone(),
                        tool_name,
                        reason,
                    })
                    .await;
                return;
            }
            claw_api::RuntimeEventKind::RecoveryRequired {
                action_id,
                tool_name,
            } => {
                if let Ok(snapshot) = load_snapshot(accepted.run_id.clone()).await {
                    let _ = tx
                        .send(TuiEvent::AgentRecoveryRequired {
                            request_id: accepted.request_id.clone(),
                            snapshot_fingerprint: accepted.snapshot_fingerprint.clone(),
                            trace_id: accepted.trace_id.clone(),
                            run_id: accepted.run_id.clone(),
                            user_message: user_message.clone(),
                            tool_name,
                            action_id,
                            messages: snapshot.messages,
                        })
                        .await;
                }
                return;
            }
            claw_api::RuntimeEventKind::Completed { .. } => {
                if let Ok(snapshot) = load_snapshot(accepted.run_id.clone()).await {
                    let _ = project_snapshot(snapshot).await;
                }
                return;
            }
            claw_api::RuntimeEventKind::Failed { error } => {
                let _ = tx
                    .send(TuiEvent::RuntimeFailed {
                        run_id: accepted.run_id.clone(),
                        request_id: accepted.request_id.clone(),
                        error,
                    })
                    .await;
                return;
            }
            claw_api::RuntimeEventKind::Cancelled { reason } => {
                // `cancel_control` emits this kind first with
                // `state = Cancelling`, while the provider call is still in
                // flight; the durable `state = Cancelled` only lands after the
                // agent task returns. Emitting the terminal projection on the
                // first one would hide the real outcome forever, so keep
                // consuming until the lifecycle state is actually terminal.
                if !event.state.is_terminal() {
                    tracing::warn!(
                        run_id = %accepted.run_id,
                        ?event.state,
                        "cancelled event is not a durable terminal state yet; still consuming"
                    );
                    continue;
                }
                let _ = tx
                    .send(TuiEvent::RuntimeRunCancelled {
                        run_id: accepted.run_id.clone(),
                        request_id: accepted.request_id.clone(),
                        reason,
                    })
                    .await;
                return;
            }
            claw_api::RuntimeEventKind::EccUpdated { cycle } => {
                let _ = tx.send(TuiEvent::EccUpdated { cycle: *cycle }).await;
            }
            claw_api::RuntimeEventKind::Accepted | claw_api::RuntimeEventKind::AckRequired => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::state::{
        App, AppMode, ConfirmAction, ConfirmChoice, ConfirmDialog, DeliveryReceipt, MessageRole,
        TuiEvent,
    };
    use std::sync::Arc;
    use std::time::Duration;

    fn make_app() -> App {
        App::new()
    }

    fn chat_complete(messages: Vec<claw_api::Message>) -> TuiEvent {
        TuiEvent::ChatComplete {
            messages,
            delivery_receipt: None,
        }
    }

    #[test]
    fn test_chat_complete_starts_queued_chat_message_not_command() {
        let mut app = make_app();

        app.input_queue.start_running();
        app.input_queue.push("queued follow-up".to_string());
        app.handle_event(chat_complete(Vec::new()));

        assert!(
            app.chat
                .messages
                .iter()
                .any(|message| message.role == MessageRole::User
                    && message.content == "queued follow-up")
        );
        assert!(app.ui.commands.history.is_empty());
        assert!(!app.input_queue.is_running);
    }

    #[tokio::test]
    async fn accepted_chat_complete_releases_the_delivery_receipt() {
        let mut app = make_app();
        app.input_queue.start_running();
        let receipt = Arc::new(DeliveryReceipt::new());

        app.handle_event(TuiEvent::ChatComplete {
            messages: Vec::new(),
            delivery_receipt: Some(Arc::clone(&receipt)),
        });

        assert!(receipt.wait().await);
    }

    #[tokio::test]
    async fn stale_chat_complete_rejects_the_delivery_receipt() {
        let mut app = make_app();
        let receipt = Arc::new(DeliveryReceipt::new());

        app.handle_event(TuiEvent::ChatComplete {
            messages: Vec::new(),
            delivery_receipt: Some(Arc::clone(&receipt)),
        });

        assert!(!receipt.wait().await);
    }

    #[test]
    fn test_stale_chat_complete_after_cancel_does_not_start_queue() {
        let mut app = make_app();

        app.input_queue.start_running();
        app.input_queue.push("queued after cancel".to_string());
        app.handle_event(TuiEvent::CancelRequested);

        assert!(!app.input_queue.is_running);
        assert_eq!(app.input_queue.total_pending(), 1);

        app.handle_event(chat_complete(Vec::new()));

        assert_eq!(app.input_queue.total_pending(), 1);
        assert!(!app.input_queue.is_running);
        assert!(!app.chat.messages.iter().any(|message| {
            message.role == MessageRole::User && message.content == "queued after cancel"
        }));
    }

    #[test]
    fn test_late_chat_complete_from_cancelled_task_does_not_replace_new_task() {
        let mut app = make_app();
        app.ui.welcome.dismiss();

        app.add_message(MessageRole::User, "old request".to_string());
        app.input_queue.start_running();
        app.handle_event(TuiEvent::CancelRequested);

        app.add_message(MessageRole::User, "new request".to_string());
        app.input_queue.start_running();

        app.handle_event(chat_complete(vec![
            claw_api::Message {
                role: claw_api::Role::User,
                content: "old request".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            claw_api::Message {
                role: claw_api::Role::Assistant,
                content: "old response".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
        ]));

        let messages: Vec<_> = app.system.context.messages_iter().collect();
        assert!(app.input_queue.is_running);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].content.text_projection(), "old request");
        assert_eq!(messages[1].content.text_projection(), "new request");
        assert_eq!(messages[1].role, claw_api::Role::User);
        assert!(
            !app.chat
                .messages
                .iter()
                .any(|message| message.content == "old response")
        );
    }

    #[test]
    fn test_ctrl_l_drops_running_task_and_ignores_late_chat_complete() {
        let mut app = make_app();
        app.ui.welcome.dismiss();

        app.add_message(MessageRole::User, "in flight".to_string());
        app.input_queue.start_running();
        app.input_queue.push("queued after clear".to_string());

        app.handle_event(TuiEvent::Input(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('l'),
            crossterm::event::KeyModifiers::CONTROL,
        )));

        assert!(app.chat.messages.is_empty());
        assert!(app.chat.chat_panel.messages.is_empty());
        assert_eq!(app.system.context.messages_iter().count(), 0);
        assert!(!app.input_queue.is_running);
        assert_eq!(app.input_queue.total_pending(), 0);

        app.handle_event(chat_complete(vec![claw_api::Message {
            role: claw_api::Role::Assistant,
            content: "late response".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }]));

        assert!(app.chat.messages.is_empty());
        assert!(app.chat.chat_panel.messages.is_empty());
        assert_eq!(app.system.context.messages_iter().count(), 0);
        assert_eq!(app.input_queue.total_pending(), 0);
    }

    #[test]
    fn test_ctrl_l_marks_running_tool_calls_cancelled() {
        let mut app = make_app();
        app.ui.welcome.dismiss();
        app.input_queue.start_running();

        app.handle_event(TuiEvent::ToolCallStart {
            id: "call_clear".to_string(),
            name: "file".to_string(),
            arguments: "{}".to_string(),
        });
        assert!(app.layout_state.inner.sidebar.tool_viz.has_running());

        app.handle_event(TuiEvent::Input(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('l'),
            crossterm::event::KeyModifiers::CONTROL,
        )));

        let history = app.layout_state.inner.sidebar.tool_viz.history();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].status(), crate::tool_viz::ToolCallStatus::Error);
        assert_eq!(history[0].result.as_deref(), Some("Cancelled"));
        assert!(!app.layout_state.inner.sidebar.tool_viz.has_running());
    }

    #[test]
    fn test_ctrl_l_clears_undo_snapshots_so_history_cannot_reappear() {
        let mut app = make_app();
        app.ui.welcome.dismiss();

        app.add_message(MessageRole::User, "old history".to_string());
        app.system.snapshots.push(app.system.context.snapshot());

        app.handle_event(TuiEvent::Input(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('l'),
            crossterm::event::KeyModifiers::CONTROL,
        )));
        app.handle_event(TuiEvent::Input(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('z'),
            crossterm::event::KeyModifiers::CONTROL,
        )));

        assert!(app.chat.messages.is_empty());
        assert!(app.chat.chat_panel.messages.is_empty());
        assert_eq!(app.system.context.messages_iter().count(), 0);
        assert!(app.system.snapshots.is_empty());
    }

    #[test]
    fn test_undo_recomputes_context_token_counters_after_restore() {
        let mut app = make_app();
        app.ui.welcome.dismiss();
        app.system.max_tokens = 10_000;

        app.add_message(MessageRole::User, "first message".to_string());
        let restored_tokens = app.system.context.estimated_tokens() as u32;
        let restored_usage = restored_tokens as f32 / app.system.max_tokens as f32;
        app.system.snapshots.push(app.system.context.snapshot());

        app.add_message(
            MessageRole::User,
            "second message that should be removed by undo with enough text to change token count"
                .to_string(),
        );
        let stale_tokens = app.system.context.estimated_tokens() as u32;
        assert!(stale_tokens > restored_tokens);
        app.system.current_tokens = stale_tokens;
        app.system.context_usage = stale_tokens as f32 / app.system.max_tokens as f32;

        app.handle_event(TuiEvent::Input(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('z'),
            crossterm::event::KeyModifiers::CONTROL,
        )));

        assert_eq!(app.system.context.messages_iter().count(), 1);
        assert_eq!(app.system.current_tokens, restored_tokens);
        assert!((app.system.context_usage - restored_usage).abs() < f32::EPSILON);
    }

    #[test]
    fn test_undo_drops_running_task_and_ignores_late_chat_complete() {
        let mut app = make_app();
        app.ui.welcome.dismiss();

        app.add_message(MessageRole::User, "before".to_string());
        app.system.snapshots.push(app.system.context.snapshot());
        app.add_message(MessageRole::User, "in flight".to_string());
        app.input_queue.start_running();
        app.input_queue.push("queued after undo".to_string());

        app.handle_event(TuiEvent::Input(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('z'),
            crossterm::event::KeyModifiers::CONTROL,
        )));

        assert!(!app.input_queue.is_running);
        assert_eq!(app.input_queue.total_pending(), 0);
        assert_eq!(app.system.context.messages_iter().count(), 1);
        assert_eq!(app.chat.messages.len(), 1);
        assert_eq!(app.chat.messages[0].content, "before");

        app.handle_event(chat_complete(vec![claw_api::Message {
            role: claw_api::Role::Assistant,
            content: "late response".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }]));

        assert_eq!(app.system.context.messages_iter().count(), 1);
        assert_eq!(app.chat.messages.len(), 1);
        assert_eq!(app.chat.messages[0].content, "before");
        assert_eq!(app.chat.chat_panel.messages.len(), 1);
        assert_eq!(app.chat.chat_panel.messages[0].content, "before");
    }

    #[test]
    fn test_ctrl_a_moves_chat_input_cursor_to_start() {
        let mut app = make_app();
        app.ui.welcome.dismiss();

        for ch in ['a', 'b', 'c'] {
            app.handle_event(TuiEvent::Input(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(ch),
                crossterm::event::KeyModifiers::empty(),
            )));
        }

        app.handle_event(TuiEvent::Input(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('a'),
            crossterm::event::KeyModifiers::CONTROL,
        )));
        app.handle_event(TuiEvent::Input(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('X'),
            crossterm::event::KeyModifiers::empty(),
        )));

        assert_eq!(app.chat.chat_panel.input.cursor_position(), (0, 1));
        assert_eq!(app.chat.chat_panel.input.text(), "Xabc");
    }

    #[test]
    fn test_ctrl_e_moves_chat_input_cursor_to_end() {
        let mut app = make_app();
        app.ui.welcome.dismiss();

        for ch in ['a', 'b', 'c'] {
            app.handle_event(TuiEvent::Input(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(ch),
                crossterm::event::KeyModifiers::empty(),
            )));
        }
        app.handle_event(TuiEvent::Input(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Left,
            crossterm::event::KeyModifiers::empty(),
        )));

        app.handle_event(TuiEvent::Input(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('e'),
            crossterm::event::KeyModifiers::CONTROL,
        )));
        app.handle_event(TuiEvent::Input(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('X'),
            crossterm::event::KeyModifiers::empty(),
        )));

        assert_eq!(app.chat.chat_panel.input.cursor_position(), (0, 4));
        assert_eq!(app.chat.chat_panel.input.text(), "abcX");
    }

    #[test]
    fn test_ready_input_keeps_legacy_cursor_position_in_sync() {
        let mut app = make_app();
        app.ui.welcome.dismiss();

        for ch in ['a', 'b', 'c'] {
            app.handle_event(TuiEvent::Input(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(ch),
                crossterm::event::KeyModifiers::empty(),
            )));
        }

        assert_eq!(app.chat.cursor_position, 3);

        app.handle_event(TuiEvent::Input(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Left,
            crossterm::event::KeyModifiers::empty(),
        )));

        assert_eq!(app.chat.cursor_position, 2);
    }

    #[test]
    fn test_ready_enter_clears_legacy_input_state_after_send() {
        let mut app = make_app();
        app.ui.welcome.dismiss();

        for ch in ['h', 'i'] {
            app.handle_event(TuiEvent::Input(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(ch),
                crossterm::event::KeyModifiers::empty(),
            )));
        }

        app.handle_event(TuiEvent::Input(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::empty(),
        )));

        assert!(app.chat.chat_panel.input.is_empty());
        assert!(app.chat.input.is_empty());
        assert_eq!(app.chat.cursor_position, 0);
    }

    #[test]
    fn test_command_mode_backspace_removes_multibyte_char() {
        let mut app = make_app();
        app.set_mode(AppMode::Command);
        app.chat.input = ":echo 你好".to_string();
        app.chat.cursor_position = app.chat.input.len();

        app.handle_command_mode(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Backspace,
            crossterm::event::KeyModifiers::empty(),
        ));

        assert_eq!(app.chat.input, ":echo 你");
        assert_eq!(app.chat.cursor_position, app.chat.input.len());
    }

    // ── :help ──
    #[test]
    fn test_command_help() {
        let mut app = make_app();
        app.chat.input = ":help".to_string();
        app.execute_command();
        assert!(app.chat.input.is_empty());
        assert!(
            app.chat
                .messages
                .iter()
                .any(|m| m.role == MessageRole::System)
        );
        let last = app.chat.messages.last().unwrap();
        assert!(last.content.contains("可用命令:"));
        assert!(last.content.contains(":help"));
        assert!(last.content.contains(":quit"));
    }

    // ── :clear ──
    #[test]
    fn test_command_clear() {
        let mut app = make_app();
        app.add_message(MessageRole::User, "hello".to_string());
        app.system.current_tokens = 100;
        app.system.context_usage = 0.5;
        assert_eq!(app.chat.messages.len(), 1);
        assert_eq!(app.system.context.messages_iter().count(), 1);

        app.chat.input = ":clear".to_string();
        app.execute_command();

        assert!(app.chat.messages.is_empty());
        assert!(app.chat.chat_panel.messages.is_empty());
        assert_eq!(app.system.context.messages_iter().count(), 0);
        assert_eq!(app.system.current_tokens, 0);
        assert_eq!(app.system.context_usage, 0.0);
        assert!(!app.ui.toasts.toasts.is_empty());
        assert!(app.ui.toasts.toasts[0].message.contains("cleared"));
    }

    #[test]
    fn test_ctrl_l_clears_chat_and_runtime_context() {
        let mut app = make_app();
        app.ui.welcome.dismiss();
        app.add_message(MessageRole::User, "hello".to_string());
        app.system.current_tokens = 100;
        app.system.context_usage = 0.5;

        app.handle_event(TuiEvent::Input(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('l'),
            crossterm::event::KeyModifiers::CONTROL,
        )));

        assert!(app.chat.messages.is_empty());
        assert!(app.chat.chat_panel.messages.is_empty());
        assert_eq!(app.system.context.messages_iter().count(), 0);
        assert_eq!(app.system.current_tokens, 0);
        assert_eq!(app.system.context_usage, 0.0);
    }

    // ── :quit ──
    #[test]
    fn test_command_quit() {
        let mut app = make_app();
        app.chat.input = ":quit".to_string();
        app.execute_command();
        assert_eq!(
            app.layout_state.mode,
            AppMode::Confirm(ConfirmDialog {
                message: "Are you sure you want to quit?".to_string(),
                details: None,
                action: ConfirmAction::Quit,
                selected: ConfirmChoice::No,
            })
        );
        assert_eq!(app.layout_state.status, "CONFIRM");
    }

    // ── :q alias ──
    #[test]
    fn test_command_q_alias() {
        let mut app = make_app();
        app.chat.input = ":q".to_string();
        app.execute_command();
        assert!(matches!(app.layout_state.mode, AppMode::Confirm(_)));
        assert_eq!(app.layout_state.status, "CONFIRM");
    }

    // ── :setup ──
    #[test]
    fn test_command_setup() {
        let mut app = make_app();
        assert!(app.ui.setup_wizard.is_none());
        app.chat.input = ":setup".to_string();
        app.execute_command();
        let wizard = app.ui.setup_wizard.as_ref().unwrap();
        assert!(wizard.show);
        assert!(wizard.is_first_run);
        assert_eq!(app.ui.toasts.toasts.len(), 1);
        assert!(app.ui.toasts.toasts[0].message.contains("Setup wizard"));
    }

    // ── :model (no args) ──
    #[test]
    fn test_command_model_no_args() {
        let mut app = make_app();
        app.chat.input = ":model".to_string();
        app.execute_command();
        let last = app.chat.messages.last().unwrap();
        assert_eq!(last.role, MessageRole::System);
        assert!(last.content.contains("Unavailable: model configuration"));
        assert!(last.content.contains("RuntimeFacade is not initialized"));
    }

    // ── :model (with args) ──
    #[test]
    fn test_command_model_with_args() {
        let mut app = make_app();
        app.chat.input = ":model gpt-4".to_string();
        app.execute_command();
        let last = app.chat.messages.last().unwrap();
        assert!(last.content.contains("Unavailable: model configuration"));
        assert!(last.content.contains("RuntimeFacade is not initialized"));
        assert!(!app.ui.toasts.toasts.is_empty());
    }

    // ── :memory stats ──
    #[test]
    fn test_command_memory_stats() {
        let mut app = make_app();
        app.chat.input = ":memory stats".to_string();
        app.execute_command();
        let last = app.chat.messages.last().unwrap();
        assert!(last.content.contains("Memory stats"));
        assert!(last.content.contains("Chat messages: 0"));
        assert!(last.content.contains("not connected"));
    }

    // ── :memory clear ──
    #[test]
    fn test_command_memory_clear() {
        let mut app = make_app();
        app.chat.input = ":memory clear".to_string();
        app.execute_command();
        let last = app.chat.messages.last().unwrap();
        // memory is None in test, so shows "not connected"
        assert!(last.content.contains("not connected"));
        assert!(!app.ui.toasts.toasts.is_empty());
        assert!(app.ui.toasts.toasts[0].message.contains("not connected"));
    }

    // ── :memory (no subcommand) ──
    #[test]
    fn test_command_memory_no_subcommand() {
        let mut app = make_app();
        app.chat.input = ":memory".to_string();
        app.execute_command();
        let last = app.chat.messages.last().unwrap();
        assert!(last.content.contains("Memory commands"));
        assert!(last.content.contains(":memory stats"));
        assert!(last.content.contains(":memory clear"));
    }

    // ── :history (with self in history) ──
    #[test]
    fn test_command_history_with_self_in_history() {
        let mut app = make_app();
        // :history is added to history BEFORE the match, so history is never empty
        app.chat.input = ":history".to_string();
        app.execute_command();
        let last = app.chat.messages.last().unwrap();
        assert!(last.content.contains("Command History"));
        assert!(last.content.contains(":history"));
    }

    // ── :history (with entries) ──
    #[test]
    fn test_command_history_with_entries() {
        let mut app = make_app();
        app.ui.commands.add_to_history(":help".to_string());
        app.ui.commands.add_to_history(":clear".to_string());
        app.chat.input = ":history".to_string();
        app.execute_command();
        let last = app.chat.messages.last().unwrap();
        assert!(last.content.contains("Command History"));
        assert!(last.content.contains(":help"));
        assert!(last.content.contains(":clear"));
    }

    // ── :status ──
    #[test]
    fn test_command_status() {
        let mut app = make_app();
        app.chat.input = ":status".to_string();
        app.execute_command();
        let last = app.chat.messages.last().unwrap();
        assert!(last.content.contains("System Status"));
        assert!(last.content.contains("Uptime"));
        assert!(last.content.contains("Messages: 0"));
        assert!(last.content.contains("Provider: unavailable"));
        assert!(last.content.contains("Memory: unavailable"));
        assert!(last.content.contains("Tools: 0"));
        assert!(last.content.contains("Capabilities: unavailable"));
    }

    // ── :tool (no args, no tools loaded) ──
    #[test]
    fn test_command_tool_no_args_empty() {
        let mut app = make_app();
        app.chat.input = ":tool".to_string();
        app.execute_command();
        let last = app.chat.messages.last().unwrap();
        assert!(last.content.contains("No tools loaded"));
    }

    // ── :tool (name not found) ──
    #[test]
    fn test_command_tool_not_found() {
        let mut app = make_app();
        app.chat.input = ":tool nonexistent".to_string();
        app.execute_command();
        assert!(!app.ui.toasts.toasts.is_empty());
        assert!(app.ui.toasts.toasts[0].message.contains("not found"));
    }

    // ── :stress 未注册（反向钉，防重新引入伪造指标）──
    #[test]
    fn stress_command_is_not_registered() {
        let mut app = make_app();
        app.chat.input = ":stress".to_string();
        app.execute_command();
        let last = app.chat.messages.last().unwrap();
        assert!(
            last.content.contains("Unknown command"),
            ":stress 必须是未知命令，实际得到 {last:?}"
        );
        assert!(
            !last.content.contains("Stress Test Results"),
            ":stress 不得再产出合成运行指标"
        );
    }

    // ── unknown command ──
    #[test]
    fn test_command_unknown() {
        let mut app = make_app();
        app.chat.input = ":foobar".to_string();
        app.execute_command();
        let last = app.chat.messages.last().unwrap();
        assert!(last.content.contains("Unknown command"));
        assert!(last.content.contains(":foobar"));
        assert!(last.content.contains(":help"));
        assert!(!app.ui.toasts.toasts.is_empty());
        assert!(app.ui.toasts.toasts[0].message.contains("Unknown command"));
    }

    // ── verify command is added to history ──
    #[test]
    fn test_command_added_to_history() {
        let mut app = make_app();
        assert!(app.ui.commands.history.is_empty());
        app.chat.input = ":help".to_string();
        app.execute_command();
        assert_eq!(app.ui.commands.history.len(), 1);
        assert_eq!(app.ui.commands.history[0], ":help");
    }

    // ── handle_command_mode Enter triggers execute_command ──
    #[test]
    fn test_handle_command_mode_enter() {
        let mut app = make_app();
        app.layout_state.mode = AppMode::Command;
        app.layout_state.status = "COMMAND".to_string();
        app.chat.input = ":help".to_string();
        app.handle_command_mode(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert_eq!(app.layout_state.mode, AppMode::Ready);
        assert_eq!(app.layout_state.status, "");
        assert!(
            app.chat
                .messages
                .iter()
                .any(|m| m.role == MessageRole::System)
        );
    }

    // ── Mock tool for ExecuteTool tests ──
    use async_trait::async_trait;
    use claw_api::error::Result as ClawResult;
    use claw_api::tool::Tool as ToolTrait;

    struct MockTool {
        tool_name: &'static str,
        should_fail: bool,
    }

    struct DynamicRiskTool;

    #[async_trait]
    impl ToolTrait for DynamicRiskTool {
        fn name(&self) -> &'static str {
            "dynamic"
        }
        fn description(&self) -> &'static str {
            "dynamic risk tool"
        }
        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }
        async fn execute(&self, _arguments: serde_json::Value) -> ClawResult<String> {
            Ok("ok".to_string())
        }
        fn classify(&self, arguments: &serde_json::Value) -> claw_api::ToolRisk {
            if arguments["action"] == "move" {
                claw_api::ToolRisk::High
            } else {
                claw_api::ToolRisk::Low
            }
        }
    }

    #[async_trait]
    impl ToolTrait for MockTool {
        fn name(&self) -> &'static str {
            self.tool_name
        }
        fn description(&self) -> &'static str {
            "mock tool for testing"
        }
        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }
        async fn execute(&self, _arguments: serde_json::Value) -> ClawResult<String> {
            if self.should_fail {
                Err(claw_api::error::ClawError::Tool("mock failure".to_string()))
            } else {
                Ok("tool executed successfully".to_string())
            }
        }

        fn semantics(&self) -> claw_api::ToolSemantics {
            claw_api::ToolSemantics {
                read_only: true,
                idempotent: true,
                destructive: false,
                external_side_effect: false,
                safety_action: false,
            }
        }

        fn recovery_capabilities_for(
            &self,
            _arguments: &serde_json::Value,
        ) -> claw_api::ToolRecoveryCapabilities {
            claw_api::ToolRecoveryCapabilities {
                local_work: claw_api::ToolLocalWorkLifetime::FutureOwnsWork,
                ..Default::default()
            }
        }
    }

    fn make_app_with_mock_tool(name: &'static str, should_fail: bool) -> App {
        let mut app = make_app();
        app.system.tools.push(Arc::new(MockTool {
            tool_name: name,
            should_fail,
        }));
        app
    }

    #[test]
    fn test_with_kernel_populates_tool_catalog() {
        let app = App::new().with_kernel(Arc::new(claw_runtime::ExecutionKernel::default()));
        assert!(app.system.kernel.is_some());
        assert!(
            app.system
                .tool_catalog
                .iter()
                .any(|tool| tool.name == "file")
        );
    }

    #[test]
    fn kernel_catalog_is_exposed_to_the_llm() {
        let app = App::new().with_kernel(Arc::new(claw_runtime::ExecutionKernel::default()));

        assert!(
            app.system
                .tool_catalog
                .iter()
                .any(|definition| definition.name == "file")
        );
    }

    #[test]
    fn manual_tool_confirmation_uses_argument_specific_policy() {
        let kernel = claw_runtime::ExecutionKernel::with_tools(
            vec![Arc::new(DynamicRiskTool)],
            claw_tools::PolicyGate::default(),
        );
        let app = App::new().with_kernel(Arc::new(kernel));

        assert!(
            !app.tool_requires_confirmation("dynamic", &serde_json::json!({"action": "status"}))
        );
        assert!(app.tool_requires_confirmation("dynamic", &serde_json::json!({"action": "move"})));
    }

    #[test]
    fn risky_manual_tool_command_opens_executable_confirmation() {
        let kernel = claw_runtime::ExecutionKernel::with_tools(
            vec![Arc::new(DynamicRiskTool)],
            claw_tools::PolicyGate::default(),
        );
        let mut app = App::new().with_kernel(Arc::new(kernel));
        app.chat.input = ":tool dynamic {\"action\":\"move\"}".to_string();

        app.execute_command();

        assert!(matches!(
            app.layout_state.mode,
            AppMode::Confirm(ConfirmDialog {
                action: ConfirmAction::ExecuteTool { ref tool_name, .. },
                ..
            }) if tool_name == "dynamic"
        ));
    }

    #[test]
    fn ai_confirmation_event_opens_executable_confirmation() {
        let mut app = App::new();

        app.handle_event(TuiEvent::ToolConfirmationRequired {
            name: "robot_control".to_string(),
            arguments: "{\"action\":\"motion\"}".to_string(),
            reason: "motion requires confirmation".to_string(),
        });

        assert!(matches!(
            app.layout_state.mode,
            AppMode::Confirm(ConfirmDialog {
                action: ConfirmAction::ExecuteTool { ref tool_name, .. },
                ..
            }) if tool_name == "robot_control"
        ));
    }

    #[test]
    fn durable_agent_confirmation_opens_resume_dialog() {
        let mut app = App::new();
        app.handle_event(TuiEvent::AgentConfirmationRequired {
            request_id: "tui-request".to_string(),
            snapshot_fingerprint: "sha256:test".to_string(),
            trace_id: "tui-trace".to_string(),
            run_id: "agent:tui-trace:tool:call-1".to_string(),
            user_message: "move".to_string(),
            tool_name: "dynamic".to_string(),
            reason: "high risk".to_string(),
        });

        assert!(matches!(
            app.layout_state.mode,
            AppMode::Confirm(ConfirmDialog {
                action: ConfirmAction::ResumeAgentTool { ref run_id, .. },
                ..
            }) if run_id == "agent:tui-trace:tool:call-1"
        ));
    }

    #[test]
    fn ai_request_without_bound_agent_fails_closed() {
        let mut app = App::new();
        app.submit_user_message("hello".to_string());

        assert!(!app.input_queue.is_running);
        assert!(app.ui.toasts.toasts.iter().any(|toast| {
            toast
                .message
                .contains("Durable runtime facade is not initialized")
        }));
    }

    #[test]
    fn confirmed_tool_result_remains_visible_after_agent_task_finishes() {
        let mut app = App::new();

        app.handle_event(TuiEvent::ToolCallComplete {
            id: "confirm-robot_control".to_string(),
            result: "stopped".to_string(),
            is_error: false,
        });

        assert!(
            app.chat
                .messages
                .iter()
                .any(|message| message.content.contains("stopped"))
        );
    }

    // ── ExecuteTool: tool not found ──
    #[test]
    fn test_execute_tool_not_found() {
        let mut app = make_app();
        app.layout_state.mode = AppMode::Confirm(ConfirmDialog {
            message: "Execute tool?".to_string(),
            details: None,
            action: ConfirmAction::ExecuteTool {
                tool_name: "nonexistent".to_string(),
                args: String::new(),
            },
            selected: ConfirmChoice::Yes,
        });
        app.handle_confirm_mode(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        // 应显示错误提示
        assert!(
            app.ui
                .toasts
                .toasts
                .iter()
                .any(|t| t.message.contains("not found"))
        );
        assert!(
            app.chat
                .messages
                .iter()
                .any(|m| m.role == MessageRole::System && m.content.contains("not found"))
        );
        // 确认后应回到 Normal 模式
        assert_eq!(app.layout_state.mode, AppMode::Ready);
    }

    // ── ExecuteTool: invalid JSON args ──
    #[test]
    fn test_execute_tool_invalid_args() {
        let mut app = make_app_with_mock_tool("my_tool", false);
        app.layout_state.mode = AppMode::Confirm(ConfirmDialog {
            message: "Execute tool?".to_string(),
            details: None,
            action: ConfirmAction::ExecuteTool {
                tool_name: "my_tool".to_string(),
                args: "not valid json{".to_string(),
            },
            selected: ConfirmChoice::Yes,
        });
        app.handle_confirm_mode(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        // 应显示参数解析错误
        assert!(
            app.ui
                .toasts
                .toasts
                .iter()
                .any(|t| t.message.contains("Invalid arguments"))
        );
        assert!(
            app.chat.messages.iter().any(
                |m| m.role == MessageRole::System && m.content.contains("argument parse error")
            )
        );
        assert_eq!(app.layout_state.mode, AppMode::Ready);
    }

    // ── ExecuteTool: successful execution ──
    #[tokio::test]
    async fn test_execute_tool_success() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(256);
        let mut app = App::with_sender(tx);
        app.system.tools.push(Arc::new(MockTool {
            tool_name: "echo",
            should_fail: false,
        }));
        app.layout_state.mode = AppMode::Confirm(ConfirmDialog {
            message: "Execute tool?".to_string(),
            details: None,
            action: ConfirmAction::ExecuteTool {
                tool_name: "echo".to_string(),
                args: "{}".to_string(),
            },
            selected: ConfirmChoice::Yes,
        });
        app.handle_confirm_mode(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert!(app.system.kernel.is_some());
        // 应显示执行中的消息
        assert!(
            app.chat.messages.iter().any(
                |m| m.role == MessageRole::System && m.content.contains("Executing tool: echo")
            )
        );
        assert!(
            app.ui
                .toasts
                .toasts
                .iter()
                .any(|t| t.message.contains("Running echo"))
        );
        assert_eq!(app.layout_state.mode, AppMode::Ready);

        // 等待异步工具执行完成
        let event = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await;
        assert!(event.is_ok(), "should receive tool result");
        if let Some(TuiEvent::ToolCallComplete {
            id,
            result,
            is_error,
        }) = event.unwrap()
        {
            assert!(id.contains("confirm-echo"));
            assert_eq!(result, "tool executed successfully");
            assert!(!is_error);
        } else {
            panic!("Expected ToolCallComplete event");
        }
    }

    #[tokio::test]
    async fn repeated_manual_tool_calls_receive_unique_run_ids() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(256);
        let mut app = App::with_sender(tx);
        app.system.tools.push(Arc::new(MockTool {
            tool_name: "echo",
            should_fail: false,
        }));

        app.execute_tool_request("echo".to_string(), "{}".to_string(), false, "cmd_");
        app.execute_tool_request("echo".to_string(), "{}".to_string(), false, "cmd_");

        let first = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("first tool result should arrive")
            .expect("tool result channel should remain open");
        let second = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("second tool result should arrive")
            .expect("tool result channel should remain open");

        let ids = [first, second].into_iter().map(|event| match event {
            TuiEvent::ToolCallComplete {
                id,
                result,
                is_error,
            } => {
                assert_eq!(result, "tool executed successfully");
                assert!(!is_error);
                id
            }
            other => panic!("expected ToolCallComplete, got {other:?}"),
        });
        let ids: Vec<_> = ids.collect();

        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
        assert!(ids.iter().all(|id| id.starts_with("cmd_echo-")));
    }

    // ── ExecuteTool: execution failure ──
    #[tokio::test]
    async fn test_execute_tool_failure() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(256);
        let mut app = App::with_sender(tx);
        app.system.tools.push(Arc::new(MockTool {
            tool_name: "fail_tool",
            should_fail: true,
        }));
        app.layout_state.mode = AppMode::Confirm(ConfirmDialog {
            message: "Execute tool?".to_string(),
            details: None,
            action: ConfirmAction::ExecuteTool {
                tool_name: "fail_tool".to_string(),
                args: "{}".to_string(),
            },
            selected: ConfirmChoice::Yes,
        });
        app.handle_confirm_mode(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert!(app.system.kernel.is_some());
        assert_eq!(app.layout_state.mode, AppMode::Ready);

        // 等待异步工具执行完成
        let event = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await;
        assert!(event.is_ok(), "should receive tool failure event");
        if let Some(TuiEvent::ToolCallComplete {
            id,
            result,
            is_error,
        }) = event.unwrap()
        {
            assert!(id.contains("confirm-fail_tool"));
            assert!(result.contains("mock failure"));
            assert!(is_error);
        } else {
            panic!("Expected ToolCallComplete event with error");
        }
    }

    // ── ExecuteTool: empty args defaults to {} ──
    #[tokio::test]
    async fn test_execute_tool_empty_args() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(256);
        let mut app = App::with_sender(tx);
        app.system.tools.push(Arc::new(MockTool {
            tool_name: "echo",
            should_fail: false,
        }));
        app.layout_state.mode = AppMode::Confirm(ConfirmDialog {
            message: "Execute tool?".to_string(),
            details: None,
            action: ConfirmAction::ExecuteTool {
                tool_name: "echo".to_string(),
                args: String::new(),
            },
            selected: ConfirmChoice::Yes,
        });
        app.handle_confirm_mode(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert_eq!(app.layout_state.mode, AppMode::Ready);

        // 应正常执行，空参数默认为 {}
        let event = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await;
        assert!(event.is_ok(), "should receive tool result");
        if let Some(TuiEvent::ToolCallComplete {
            result, is_error, ..
        }) = event.unwrap()
        {
            assert_eq!(result, "tool executed successfully");
            assert!(!is_error);
        } else {
            panic!("Expected ToolCallComplete event");
        }
    }

    // ── ExecuteTool: selecting No does not execute ──
    #[test]
    fn test_execute_tool_declined() {
        let kernel = Arc::new(claw_runtime::ExecutionKernel::with_tools(
            vec![Arc::new(MockTool {
                tool_name: "echo",
                should_fail: false,
            })],
            claw_tools::PolicyGate::default(),
        ));
        let mut events = kernel.subscribe();
        let mut app = make_app().with_kernel(kernel);
        app.layout_state.mode = AppMode::Confirm(ConfirmDialog {
            message: "Execute tool?".to_string(),
            details: None,
            action: ConfirmAction::ExecuteTool {
                tool_name: "echo".to_string(),
                args: "{}".to_string(),
            },
            selected: ConfirmChoice::No,
        });
        app.handle_confirm_mode(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        // 不执行，应回到 Normal
        assert_eq!(app.layout_state.mode, AppMode::Ready);
        // 不应有执行中的消息
        assert!(
            !app.chat
                .messages
                .iter()
                .any(|m| m.content.contains("Executing tool"))
        );
        assert!(matches!(
            events.try_recv(),
            Ok(claw_api::ExecutionEvent::ConfirmationRejected { .. })
        ));
    }

    #[tokio::test]
    async fn lagged_runtime_events_resync_running_then_terminal_snapshot() {
        use std::collections::VecDeque;

        let accepted = claw_runtime::RunAccepted {
            thread_id: "thread-original".to_string(),
            request_id: "request-original".to_string(),
            run_id: "run-original".to_string(),
            trace_id: "trace-original".to_string(),
            agent_id: "agent-original".to_string(),
            snapshot_fingerprint: "sha256:original".to_string(),
            replay: false,
            dedupe_expires_at: None,
        };
        let snapshot = |state, sequence, error| claw_api::RunSnapshot {
            thread_id: accepted.thread_id.clone(),
            request_id: accepted.request_id.clone(),
            run_id: accepted.run_id.clone(),
            trace_id: accepted.trace_id.clone(),
            agent_id: accepted.agent_id.clone(),
            snapshot_fingerprint: accepted.snapshot_fingerprint.clone(),
            state,
            sequence,
            messages: Vec::new(),
            pending_action: None,
            error,
            recovery_required: false,
            ack_required: false,
            ecc: None,
            started_at: None,
            updated_at: None,
        };
        let snapshots = VecDeque::from([
            snapshot(claw_api::RunLifecycleState::Running, 20, None),
            snapshot(
                claw_api::RunLifecycleState::Failed,
                22,
                Some(claw_api::RuntimeErrorInfo {
                    code: "provider".to_string(),
                    message: "durable failure after lag".to_string(),
                    retryable: true,
                    recovery_required: false,
                    audit_reference: None,
                }),
            ),
        ]);
        let expected_run_id = accepted.run_id.clone();
        let mut snapshots = snapshots;
        let load_snapshot = move |run_id: String| {
            assert_eq!(run_id, expected_run_id);
            let snapshot = snapshots
                .pop_front()
                .expect("one durable snapshot should be loaded for each lag");
            async move { Ok::<_, String>(snapshot) }
        };

        let (tx, mut tui_events) = tokio::sync::mpsc::channel(8);
        let projection_tx = tx.clone();
        let projection_accepted = accepted.clone();
        let project_snapshot = move |snapshot: claw_api::RunSnapshot| {
            let tx = projection_tx.clone();
            let accepted = projection_accepted.clone();
            async move {
                match snapshot.state {
                    claw_api::RunLifecycleState::Running => false,
                    claw_api::RunLifecycleState::Failed => {
                        let _ = tx
                            .send(super::failed_snapshot_projection(&accepted, &snapshot))
                            .await;
                        true
                    }
                    _ => false,
                }
            }
        };

        let (runtime_tx, runtime_rx) = tokio::sync::broadcast::channel(1);
        let unrelated_event = |sequence| claw_api::RuntimeEvent {
            thread_id: "other-thread".to_string(),
            request_id: "other-request".to_string(),
            trace_id: "other-trace".to_string(),
            run_id: Some("other-run".to_string()),
            agent_id: None,
            sequence,
            snapshot_fingerprint: "sha256:other".to_string(),
            state: claw_api::RunLifecycleState::Running,
            kind: claw_api::RuntimeEventKind::Accepted,
        };
        runtime_tx
            .send(unrelated_event(1))
            .expect("first broadcast event should be accepted");
        runtime_tx
            .send(claw_api::RuntimeEvent {
                thread_id: accepted.thread_id.clone(),
                request_id: accepted.request_id.clone(),
                trace_id: accepted.trace_id.clone(),
                run_id: Some(accepted.run_id.clone()),
                agent_id: Some(accepted.agent_id.clone()),
                sequence: 21,
                snapshot_fingerprint: accepted.snapshot_fingerprint.clone(),
                state: claw_api::RunLifecycleState::Running,
                kind: claw_api::RuntimeEventKind::Token {
                    content: "received after running snapshot".to_string(),
                },
            })
            .expect("post-resync event should be accepted");

        let consumer = tokio::spawn(super::consume_runtime_events_with_snapshot_source(
            tx,
            runtime_rx,
            accepted.clone(),
            "test message".to_string(),
            0,
            load_snapshot,
            project_snapshot,
        ));
        let resumed = tokio::time::timeout(Duration::from_secs(5), tui_events.recv())
            .await
            .expect("consumer should continue after a nonterminal snapshot")
            .expect("TUI event channel should remain open");
        assert!(matches!(
            resumed,
            TuiEvent::ChatUpdate(content) if content == "received after running snapshot"
        ));

        runtime_tx
            .send(unrelated_event(2))
            .expect("third broadcast event should be accepted");
        runtime_tx
            .send(unrelated_event(3))
            .expect("fourth broadcast event should be accepted");
        let terminal = tokio::time::timeout(Duration::from_secs(5), tui_events.recv())
            .await
            .expect("terminal snapshot after the second lag should be projected")
            .expect("TUI event channel should remain open");
        match terminal {
            TuiEvent::RuntimeFailed {
                run_id,
                request_id,
                error,
            } => {
                assert_eq!(run_id, accepted.run_id);
                assert_eq!(request_id, accepted.request_id);
                assert_eq!(error.message, "durable failure after lag");
            }
            other => panic!("expected durable RuntimeFailed projection, got {other:?}"),
        }
        consumer
            .await
            .expect("runtime event consumer should stop after terminal projection");
    }

    /// `cancel_control` emits `kind = Cancelled` with `state = Cancelling`
    /// before the in-flight agent task returns. Only `state = Cancelled` is
    /// the durable outcome, so the earlier event must leave the run observable.
    #[tokio::test]
    async fn cancelling_state_cancelled_event_is_progress_not_a_terminal_outcome() {
        let accepted = claw_runtime::RunAccepted {
            thread_id: "thread-cancel".to_string(),
            request_id: "request-cancel".to_string(),
            run_id: "run-cancel".to_string(),
            trace_id: "trace-cancel".to_string(),
            agent_id: "agent-cancel".to_string(),
            snapshot_fingerprint: "sha256:cancel".to_string(),
            replay: false,
            dedupe_expires_at: None,
        };
        let runtime_event = |sequence, state, kind| claw_api::RuntimeEvent {
            thread_id: accepted.thread_id.clone(),
            request_id: accepted.request_id.clone(),
            trace_id: accepted.trace_id.clone(),
            run_id: Some(accepted.run_id.clone()),
            agent_id: Some(accepted.agent_id.clone()),
            sequence,
            snapshot_fingerprint: accepted.snapshot_fingerprint.clone(),
            state,
            kind,
        };

        let (tx, mut tui_events) = tokio::sync::mpsc::channel(8);
        let mut app = super::super::state::App::with_sender(tx.clone());
        app.input_queue.start_running();
        app.system.active_run_id = Some(accepted.run_id.clone());
        app.system.active_request_id = Some(accepted.request_id.clone());
        app.system.active_snapshot_fingerprint = Some(accepted.snapshot_fingerprint.clone());

        let (runtime_tx, runtime_rx) = tokio::sync::broadcast::channel(8);
        let consumer = tokio::spawn(super::consume_runtime_events_with_snapshot_source(
            tx,
            runtime_rx,
            accepted.clone(),
            "cancel me".to_string(),
            0,
            |_run_id: String| async {
                Err::<claw_api::RunSnapshot, String>("snapshot loader is unused".to_string())
            },
            |_snapshot: claw_api::RunSnapshot| async { false },
        ));

        runtime_tx
            .send(runtime_event(
                1,
                claw_api::RunLifecycleState::Cancelling,
                claw_api::RuntimeEventKind::Cancelled {
                    reason: "cancelled by user".to_string(),
                },
            ))
            .expect("cancelling progress event should be accepted");
        runtime_tx
            .send(runtime_event(
                2,
                claw_api::RunLifecycleState::Cancelling,
                claw_api::RuntimeEventKind::Token {
                    content: "provider still finishing".to_string(),
                },
            ))
            .expect("post-cancel token should be accepted");

        let observed = tokio::time::timeout(Duration::from_secs(5), tui_events.recv())
            .await
            .expect("consumer must keep consuming while the run is only Cancelling")
            .expect("TUI event channel should remain open");
        assert!(
            matches!(&observed, TuiEvent::ChatUpdate(content) if content == "provider still finishing"),
            "the Cancelling event must not terminate the run, got {observed:?}"
        );
        assert!(
            matches!(
                tui_events.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ),
            "no terminal projection may be emitted while the run is only Cancelling"
        );
        assert!(app.input_queue.is_running);
        assert_eq!(app.system.active_run_id.as_deref(), Some("run-cancel"));
        assert!(!consumer.is_finished(), "consumer must stay alive");

        runtime_tx
            .send(runtime_event(
                3,
                claw_api::RunLifecycleState::Cancelled,
                claw_api::RuntimeEventKind::Cancelled {
                    reason: "cancelled by user".to_string(),
                },
            ))
            .expect("terminal cancelled event should be accepted");

        let terminal = tokio::time::timeout(Duration::from_secs(5), tui_events.recv())
            .await
            .expect("the terminal Cancelled event must end the run")
            .expect("TUI event channel should remain open");
        assert!(matches!(
            &terminal,
            TuiEvent::RuntimeRunCancelled { run_id, request_id, .. }
                if run_id == &accepted.run_id && request_id == &accepted.request_id
        ));

        app.handle_event(terminal);
        assert!(!app.input_queue.is_running);
        assert!(app.system.active_run_id.is_none());
        consumer
            .await
            .expect("runtime event consumer should stop after the terminal projection");
    }

    /// `ChatComplete` is the only terminal projection without a run id, so it
    /// keeps relying on the active-task baseline. This test only pins that the
    /// queue is still drained by the terminal projection.
    #[tokio::test]
    async fn operator_snapshot_without_a_durable_action_summary_is_reported() {
        let accepted = claw_runtime::RunAccepted {
            thread_id: "thread-operator".to_string(),
            request_id: "request-operator".to_string(),
            run_id: "run-operator".to_string(),
            trace_id: "trace-operator".to_string(),
            agent_id: "agent-operator".to_string(),
            snapshot_fingerprint: "sha256:operator".to_string(),
            replay: false,
            dedupe_expires_at: None,
        };
        let snapshot = |state| claw_api::RunSnapshot {
            thread_id: accepted.thread_id.clone(),
            request_id: accepted.request_id.clone(),
            run_id: accepted.run_id.clone(),
            trace_id: accepted.trace_id.clone(),
            agent_id: accepted.agent_id.clone(),
            snapshot_fingerprint: accepted.snapshot_fingerprint.clone(),
            state,
            sequence: 7,
            messages: Vec::new(),
            pending_action: None,
            error: None,
            recovery_required: false,
            ack_required: false,
            ecc: None,
            started_at: None,
            updated_at: None,
        };

        for (state, label) in [
            (
                claw_api::RunLifecycleState::WaitingConfirmation,
                "confirmation",
            ),
            (claw_api::RunLifecycleState::RecoveryRequired, "recovery"),
        ] {
            let (tx, mut tui_events) = tokio::sync::mpsc::channel(4);
            let stopped = super::emit_operator_snapshot_projection(
                &tx,
                &accepted,
                "operator prompt",
                snapshot(state),
            )
            .await;
            assert!(stopped, "{label} run must stop the consumer");

            let reported = tokio::time::timeout(Duration::from_secs(5), tui_events.recv())
                .await
                .expect("a {label} run without an action summary must report an error")
                .expect("TUI event channel should remain open");
            assert!(
                matches!(&reported, TuiEvent::Error(message)
                    if message.contains("no durable action summary")
                    && message.contains(&accepted.run_id)),
                "expected a visible {label} projection error, got {reported:?}"
            );
        }
    }
}
