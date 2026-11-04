//! TUI event handling and dispatch

use super::state::{
    App, AppMode, ChatMessage, ConfirmAction, MessageRole, RenderRegions, TuiEvent,
};
use claw_api::EccReviewStatus;

/// Routing marker for a durable cancellation that `RuntimeFacade` refused.
///
/// The TUI cannot add a dedicated event variant from this module, so the
/// refused-cancel projection is routed through `TuiEvent::Error` and
/// recognised by this prefix. It never means "the run was cancelled".
///
/// It starts with `Failed` for operator readability only. `TuiEvent::Error`
/// is no longer classified by substring, so the prefix is not a routing
/// contract — only `starts_with` below decides whether to release the binding.
const DURABLE_CANCEL_REFUSED: &str = "Failed to cancel durable run";

/// Build the visible projection for a durable cancel that returned `Err`.
///
/// The durable run was **not** cancelled, so this must never be worded as a
/// success. It releases the TUI's own binding and tells the user the runtime
/// may still be working on the run.
fn durable_cancel_failed_message(run_id: &str, error: &dyn std::fmt::Display) -> String {
    format!(
        "{DURABLE_CANCEL_REFUSED} {run_id}: {error}. The TUI stopped tracking this run so you \
         can continue; the runtime may still be working on it."
    )
}

impl App {
    /// 处理 TUI 事件
    pub fn handle_event(&mut self, event: TuiEvent) {
        match event {
            TuiEvent::Input(key) => self.handle_input(key),
            TuiEvent::Mouse(mouse) => {
                self.dirty
                    .mark(RenderRegions::MAIN | RenderRegions::SIDEBAR | RenderRegions::OVERLAY);
                self.handle_mouse(mouse);
            }
            TuiEvent::Tick => {
                self.ui.toasts.cleanup();
                self.ui.welcome.tick();
                // 每 5 秒刷新一次系统资源信息
                if self
                    .ui
                    .resource_monitor
                    .last_refresh
                    .is_none_or(|t| t.elapsed().as_secs() >= 5)
                {
                    self.ui.resource_monitor.refresh();
                    self.dirty.mark(RenderRegions::OVERLAY);
                }
                // 超时检测（参考 hermes-agent 的 watchdog）
                if self.input_queue.is_running && self.input_queue.is_timed_out() {
                    let elapsed = self.input_queue.elapsed_secs();
                    let was_timed_out = self.layout_state.status.starts_with("Timeout (");
                    self.layout_state.status = format!("Timeout ({elapsed}s)");
                    if !was_timed_out {
                        self.ui.toasts.warning(format!(
                            "Task running for {elapsed}s. Press Ctrl+C to cancel."
                        ));
                    }
                    self.dirty
                        .mark(RenderRegions::STATUS | RenderRegions::OVERLAY);
                }
                // Toasts may have been cleaned up
                self.dirty.mark(RenderRegions::OVERLAY);
            }
            TuiEvent::RuntimeRunAccepted {
                run_id,
                request_id,
                snapshot_fingerprint,
            } => {
                // A pending request identity is installed before facade.start
                // returns. Acceptance is valid only while that exact request
                // is still active; None means the request was cancelled or
                // otherwise cleared and must not be revived.
                if self.system.active_request_id.as_deref() != Some(request_id.as_str()) {
                    return;
                }
                self.system.active_run_id = Some(run_id);
                self.system.active_request_id = Some(request_id);
                self.system.active_snapshot_fingerprint = Some(snapshot_fingerprint);
                self.layout_state.status = "Running".to_string();
                self.dirty
                    .mark(RenderRegions::STATUS | RenderRegions::OVERLAY);
            }
            TuiEvent::RuntimeRunCancelled {
                run_id,
                request_id,
                reason,
            } => {
                if self.system.active_run_id.as_deref() != Some(run_id.as_str()) {
                    return;
                }
                if self.system.active_request_id.as_deref() != Some(request_id.as_str()) {
                    return;
                }
                self.system.active_run_id = None;
                self.system.active_request_id = None;
                self.system.active_snapshot_fingerprint = None;
                self.system.active_agent_task = None;
                self.system.pending_agent_recovery_messages = None;
                self.input_queue.stop_running();
                self.system.clear_active_task();
                self.layout_state.inner.sidebar.tool_viz.cancel_running();
                self.chat.chat_panel.finish_streaming();
                self.stop_progress();
                self.layout_state.status = "Cancelled".to_string();
                self.ui.toasts.warning(format!("Task cancelled: {reason}"));
                self.dirty.mark_all();
            }
            TuiEvent::ConfigUpdated { model, provider } => {
                self.system.current_model = model.clone();
                self.system.current_provider = provider.clone();
                self.layout_state.status = format!("Model active: {model}");
                self.ui.toasts.success(format!("Model set to {model}"));
                self.dirty.mark(RenderRegions::MAIN | RenderRegions::STATUS);
            }
            TuiEvent::GovernanceApprovalRequired {
                proposal_id,
                target,
            } => {
                let message = format!(
                    "Model change to '{target}' is awaiting human approval (proposal: {proposal_id})"
                );
                self.layout_state.status = "Model change awaiting approval".to_string();
                self.ui.toasts.warning(message.clone());
                self.add_message(MessageRole::System, message);
                self.dirty
                    .mark(RenderRegions::MAIN | RenderRegions::STATUS | RenderRegions::OVERLAY);
            }
            TuiEvent::RuntimeFailed {
                run_id,
                request_id,
                error,
            } => {
                // Admission failures happen before RuntimeFacade has a
                // durable run ID. They use an empty run_id and are matched by
                // the pending request identity installed by the host.
                if run_id.is_empty() {
                    if self.system.active_run_id.is_some()
                        || self.system.active_request_id.as_deref() != Some(request_id.as_str())
                    {
                        return;
                    }
                } else if self.system.active_run_id.as_deref() != Some(run_id.as_str())
                    || self.system.active_request_id.as_deref() != Some(request_id.as_str())
                {
                    return;
                }
                let mut details = format!("{}: {}", error.code, error.message);
                if error.recovery_required {
                    details.push_str(" (manual recovery required)");
                } else if error.retryable {
                    details.push_str(" (retryable)");
                }
                self.layout_state.status = format!("Failed: {}", error.code);
                self.add_message(MessageRole::System, details.clone());
                self.ui.toasts.error(details);
                self.system.active_run_id = None;
                self.system.active_request_id = None;
                self.system.active_snapshot_fingerprint = None;
                self.system.active_agent_task = None;
                self.input_queue.stop_running();
                self.system.clear_active_task();
                self.layout_state.inner.sidebar.tool_viz.cancel_running();
                self.chat.chat_panel.finish_streaming();
                self.stop_progress();
                self.dirty.mark_all();
            }
            TuiEvent::EccUpdated { cycle } => {
                if let Some(active_run_id) = self.system.active_run_id.as_deref()
                    && active_run_id != cycle.run_id
                {
                    return;
                }
                if let Some(active_request_id) = self.system.active_request_id.as_deref()
                    && active_request_id != cycle.request_id
                {
                    return;
                }
                if let Some(fingerprint) = self.system.active_snapshot_fingerprint.as_deref()
                    && fingerprint != cycle.snapshot_fingerprint
                {
                    return;
                }
                let reviewable = cycle.review_status == EccReviewStatus::Pending
                    && cycle.candidate_reference.is_some();
                self.system.ecc = Some(cycle.clone());
                self.layout_state.status = if reviewable {
                    "ECC review required".to_string()
                } else {
                    format!("ECC {:?}", cycle.stage)
                };
                if reviewable {
                    self.ui
                        .toasts
                        .warning("ECC candidate requires review: Enter=approve, No=reject");
                    self.show_confirm_dialog(
                        format!("Review ECC candidate for run '{}'", cycle.run_id),
                        Some(format!(
                            "Candidate: {}\nScore: {}\nFingerprint: {}\nYes approves; No rejects.\nNo runtime policy, provider, tool profile, or code is changed.",
                            cycle.candidate_reference.as_deref().unwrap_or("unknown"),
                            cycle.score,
                            cycle.snapshot_fingerprint,
                        )),
                        super::state::ConfirmAction::ReviewEcc {
                            cycle_id: cycle.cycle_id.clone(),
                            run_id: cycle.run_id.clone(),
                            request_id: cycle.request_id.clone(),
                            snapshot_fingerprint: cycle.snapshot_fingerprint.clone(),
                        },
                    );
                    self.layout_state.status = "ECC review required".to_string();
                }
                self.dirty
                    .mark(RenderRegions::STATUS | RenderRegions::OVERLAY);
            }
            TuiEvent::CapabilityUnavailable { feature, reason } => {
                self.layout_state.status = format!("Unavailable: {feature}");
                self.ui
                    .toasts
                    .warning(format!("{feature} unavailable: {reason}"));
                self.add_message(
                    MessageRole::System,
                    format!("Unavailable: {feature}. {reason}"),
                );
                self.dirty
                    .mark(RenderRegions::MAIN | RenderRegions::STATUS | RenderRegions::OVERLAY);
            }
            TuiEvent::ChatUpdate(token) => {
                if !self.input_queue.is_running {
                    return;
                }

                // chat_panel 是显示的 source of truth
                let is_new_response = self.chat.chat_panel.messages.is_empty()
                    || self
                        .chat
                        .chat_panel
                        .messages
                        .last()
                        .is_none_or(|m| m.role != MessageRole::Assistant);
                if is_new_response {
                    self.chat.chat_panel.start_assistant_response();
                    // 同步到 self.chat.messages（直接 push，避免 add_message 重复写入 chat_panel）
                    self.chat.messages.push(ChatMessage {
                        role: MessageRole::Assistant,
                        content: String::new(),
                        timestamp: std::time::Instant::now(),
                    });
                }
                self.chat.chat_panel.append_stream_token(&token);
                // 同步 token 到 self.chat.messages
                if let Some(last) = self.chat.messages.last_mut()
                    && last.role == MessageRole::Assistant
                {
                    last.content.push_str(&token);
                }
                // Streaming updates: main panel + status bar changed
                self.dirty.mark(RenderRegions::MAIN | RenderRegions::STATUS);
            }
            TuiEvent::ChatComplete {
                messages,
                delivery_receipt,
            } => {
                if !self.input_queue.is_running
                    || !self.system.matches_active_task_completion(&messages)
                {
                    if let Some(receipt) = delivery_receipt {
                        receipt.release(false);
                    }
                    return;
                }
                self.system.active_agent_task = None;
                self.system.active_run_id = None;
                self.system.active_request_id = None;
                self.system.active_snapshot_fingerprint = None;
                self.input_queue.stop_running();
                self.system.clear_active_task();
                self.system.pending_agent_recovery_messages = None;

                // 将后台返回的消息同步回 context 并同步 TUI messages
                self.system.context.replace_messages(messages);
                self.sync_messages_from_context();

                self.chat.chat_panel.finish_streaming();
                self.stop_progress();
                self.layout_state.status = "Ready".to_string();

                // The canonical response is now installed in UI/context state.
                // Release the background task so it can delete the durable
                // completion receipt before any queued duplicate acquires Agent.
                if let Some(receipt) = delivery_receipt {
                    receipt.release(true);
                }

                // 检查是否有待处理输入（参考 hermes-agent 的异步输入队列）
                self.start_next_queued_input();

                // 更新 context 使用率
                let estimated_tokens = self.system.context.estimated_tokens();
                self.system.current_tokens = estimated_tokens as u32;
                if self.system.max_tokens > 0 {
                    self.system.context_usage =
                        (estimated_tokens as f32) / (self.system.max_tokens as f32);
                }

                self.dirty.mark(
                    RenderRegions::MAIN
                        | RenderRegions::STATUS
                        | RenderRegions::SIDEBAR
                        | RenderRegions::OVERLAY,
                );
            }
            TuiEvent::ToolCallStart {
                id,
                name,
                arguments,
            } => {
                if !id.starts_with("cmd_") && !self.input_queue.is_running {
                    return;
                }

                self.layout_state
                    .inner
                    .sidebar
                    .tool_viz
                    .record(id, name.clone(), arguments);
                self.layout_state.status = format!("Tool: {name} running...");
                self.dirty
                    .mark(RenderRegions::SIDEBAR | RenderRegions::STATUS);
            }
            TuiEvent::ToolCallComplete {
                id,
                result,
                is_error,
            } => {
                let is_command_tool = id.starts_with("cmd_") || id.starts_with("confirm-");
                if !is_command_tool && !self.input_queue.is_running {
                    return;
                }

                // 对于来自 :tool 命令的结果（id 以 cmd_ 开头），显示在聊天中
                if is_command_tool {
                    let prefix = if is_error { "Error" } else { "Tool Result" };
                    let role = if is_error {
                        MessageRole::System
                    } else {
                        MessageRole::Tool
                    };
                    self.add_message(role, format!("{prefix}:\n{result}"));
                    if is_error {
                        self.ui.toasts.error("Tool execution failed");
                    } else {
                        self.ui.toasts.success("Tool completed");
                    }
                }
                self.layout_state
                    .inner
                    .sidebar
                    .tool_viz
                    .complete(&id, result, is_error);
                self.layout_state.status = "Ready".to_string();
                self.dirty.mark(
                    RenderRegions::MAIN
                        | RenderRegions::SIDEBAR
                        | RenderRegions::STATUS
                        | RenderRegions::OVERLAY,
                );
            }
            TuiEvent::ToolConfirmationRequired {
                name,
                arguments,
                reason,
            } => {
                self.ui.toasts.warning(reason.clone());
                self.show_confirm_dialog(
                    reason,
                    Some(arguments.clone()),
                    ConfirmAction::ExecuteTool {
                        tool_name: name,
                        args: arguments,
                    },
                );
                self.dirty
                    .mark(RenderRegions::OVERLAY | RenderRegions::STATUS);
            }
            TuiEvent::AgentConfirmationRequired {
                request_id,
                snapshot_fingerprint,
                trace_id,
                run_id,
                user_message,
                tool_name,
                reason,
            } => {
                self.system.active_agent_task = None;
                self.ui.toasts.warning(reason.clone());
                self.show_confirm_dialog(
                    format!("Allow AI tool '{tool_name}'?"),
                    Some(reason),
                    ConfirmAction::ResumeAgentTool {
                        request_id,
                        snapshot_fingerprint,
                        trace_id,
                        run_id,
                        user_message,
                    },
                );
                self.dirty
                    .mark(RenderRegions::OVERLAY | RenderRegions::STATUS);
            }
            TuiEvent::AgentRecoveryRequired {
                request_id,
                snapshot_fingerprint,
                trace_id,
                run_id,
                user_message,
                tool_name,
                action_id,
                messages,
            } => {
                self.system.active_agent_task = None;
                self.system.pending_agent_recovery_messages = Some(messages);
                self.show_confirm_dialog(
                    format!("Reconcile uncertain tool '{tool_name}'?"),
                    Some(format!(
                        "Action '{action_id}' may already have had an effect. Choose Yes only after checking external state; this cancels the pending run and continues. No keeps it recoverable."
                    )),
                    ConfirmAction::ResolveAgentRecovery {
                        request_id,
                        snapshot_fingerprint,
                        trace_id,
                        run_id,
                        user_message,
                    },
                );
                self.dirty
                    .mark(RenderRegions::OVERLAY | RenderRegions::STATUS);
            }
            TuiEvent::Error(msg) => {
                // 陈旧流错误过滤：这是 staleness 门，不是分类器。
                let is_llm_scoped_error = msg.starts_with("LLM Request failed after retries")
                    || msg.starts_with("Stream error:");
                if is_llm_scoped_error && !self.input_queue.is_running {
                    return;
                }

                // 不再猜：进入本分支的就是错误。普通结果走 `TuiEvent::Notice`。
                self.layout_state.status = format!("Error: {msg}");
                self.add_message(MessageRole::System, format!("Error: {msg}"));
                // A refused durable cancel never reaches a terminal state,
                // so no `RuntimeRunCancelled` will ever release this run.
                // Drop the stale binding here, otherwise `is_running`
                // stays true and every later input is only queued.
                if msg.starts_with(DURABLE_CANCEL_REFUSED) {
                    self.release_refused_cancellation_binding();
                }
                let recovery = self.ui.error_recovery.clone();
                let error_msg = msg.clone();
                tokio::spawn(async move {
                    // 不谎称 Provider：运行时失败不是 provider 失败。
                    recovery
                        .record_error(&crate::error::TuiError::Runtime(error_msg))
                        .await;
                });
                self.dirty
                    .mark(RenderRegions::MAIN | RenderRegions::STATUS | RenderRegions::OVERLAY);
            }
            TuiEvent::Notice(msg) => {
                // 一条通知无权把状态改回 "Ready"。
                self.add_message(MessageRole::System, msg);
                self.dirty.mark(RenderRegions::MAIN);
            }
            TuiEvent::CancelRequested => {
                if !self.input_queue.is_running {
                    return;
                }

                // Cancel the original durable run and keep the presentation
                // task alive until the canonical cancelled event is persisted.
                self.input_queue.request_cancel();
                let durable_cancel = if let (Some(facade), Some(run_id)) = (
                    self.system.runtime_facade.clone(),
                    self.system.active_run_id.clone(),
                ) {
                    let request_id = self.system.active_request_id.clone();
                    let event_tx = self.event_tx.clone();
                    tokio::spawn(async move {
                        if let Err(error) = facade.cancel(&run_id, "cancelled by user").await {
                            // The refusal must reach the user. Staying silent
                            // here strands `is_running == true` with no
                            // consumer left to clear it, so every later input is
                            // queued forever and only a restart recovers.
                            tracing::warn!(%error, %run_id, ?request_id, "durable TUI cancellation failed");
                            let _ = event_tx
                                .send(TuiEvent::Error(durable_cancel_failed_message(
                                    &run_id, &error,
                                )))
                                .await;
                        }
                    });
                    true
                } else {
                    false
                };
                if durable_cancel {
                    self.layout_state.status = "Cancelling...".to_string();
                    self.ui.toasts.warning("Cancelling original run...");
                    self.dirty
                        .mark(RenderRegions::STATUS | RenderRegions::OVERLAY);
                    return;
                }
                // Unit/test shells and legacy non-runtime tasks have no
                // durable run to cancel; retain the old local cleanup only
                // for that explicitly unavailable path.
                self.system.active_run_id = None;
                self.system.active_request_id = None;
                self.system.active_snapshot_fingerprint = None;
                self.system.pending_agent_recovery_messages = None;
                self.layout_state.inner.sidebar.tool_viz.cancel_running();
                self.chat.chat_panel.finish_streaming();
                self.stop_progress();
                self.layout_state.status = "Cancelled".to_string();
                self.ui.toasts.warning("Task cancelled");
                self.input_queue.stop_running();
                self.system.clear_active_task();
                self.dirty.mark_all();
            }
            TuiEvent::TaskTimeout { elapsed_secs } => {
                if !self.input_queue.is_running {
                    return;
                }

                // 任务超时通知
                let was_timed_out = self.layout_state.status.starts_with("Timeout (");
                self.layout_state.status = format!("Timeout ({elapsed_secs}s)");
                if !was_timed_out {
                    self.ui.toasts.warning(format!(
                        "Task timed out after {elapsed_secs}s. Press Esc to cancel."
                    ));
                }
                self.dirty
                    .mark(RenderRegions::STATUS | RenderRegions::OVERLAY);
            }
            TuiEvent::ProgressUpdate { message, percent } => {
                if !self.input_queue.is_running {
                    return;
                }

                // 慢任务进度更新
                self.layout_state.status = message.clone();
                if let Some(pct) = percent {
                    self.ui.toasts.info(format!("[{pct}%] {message}"));
                }
                self.dirty.mark(RenderRegions::STATUS);
            }
        }
    }

    /// Drop the presentation binding for a run whose durable cancel was refused.
    ///
    /// This does **not** claim the run was cancelled: the runtime rejected the
    /// cancellation, so no terminal event will arrive to release the run. It
    /// only stops the TUI from queueing every future input behind a run it can
    /// no longer cancel, so the user regains a usable prompt.
    fn release_refused_cancellation_binding(&mut self) {
        self.system.active_run_id = None;
        self.system.active_request_id = None;
        self.system.active_snapshot_fingerprint = None;
        self.system.active_agent_task = None;
        self.system.pending_agent_recovery_messages = None;
        self.layout_state.inner.sidebar.tool_viz.cancel_running();
        self.chat.chat_panel.finish_streaming();
        self.stop_progress();
        self.input_queue.stop_running();
        self.system.clear_active_task();
        self.ui
            .toasts
            .warning("Cancellation was refused by the runtime; the TUI stopped tracking this run.");
        self.dirty.mark_all();
    }

    /// Handle input
    pub fn handle_input(&mut self, key: crossterm::event::KeyEvent) {
        // 首次运行设置向导优先处理
        if let Some(ref mut wizard) = self.ui.setup_wizard
            && wizard.show
        {
            use crossterm::event::KeyCode;
            match key.code {
                KeyCode::Enter | KeyCode::Right => {
                    wizard.next_step();
                    if !wizard.show {
                        self.layout_state.status = "Ready".to_string();
                    }
                }
                KeyCode::Esc => {
                    wizard.dismiss();
                    self.layout_state.status = "Ready".to_string();
                }
                KeyCode::Up => {
                    wizard.handle_special_key("up");
                }
                KeyCode::Down => {
                    wizard.handle_special_key("down");
                }
                KeyCode::Tab => {
                    wizard.handle_special_key("tab");
                }
                KeyCode::BackTab => {
                    wizard.handle_special_key("backtab");
                }
                KeyCode::Backspace | KeyCode::Delete => {
                    wizard.handle_special_key("backspace");
                }
                KeyCode::Left => {
                    wizard.handle_special_key("left");
                }
                KeyCode::Char(c) => {
                    wizard.handle_key(c);
                }
                _ => {}
            }
            // Wizard covers full screen; mark everything dirty
            self.dirty.mark_all();
            return;
        }

        // 上下文菜单优先处理
        if self.overlays.context_menu.visible {
            self.handle_context_menu_input(key);
            self.dirty.mark(RenderRegions::OVERLAY);
            return;
        }

        // Diff 查看器优先处理
        if self.overlays.diff_visible {
            self.handle_diff_viewer_input(key);
            self.dirty.mark(RenderRegions::OVERLAY);
            return;
        }

        // Welcome 屏幕由 handle_ready_mode 内部处理

        match self.layout_state.mode.clone() {
            AppMode::Ready => self.handle_ready_mode(key),
            AppMode::Command => self.handle_command_mode(key),
            AppMode::Confirm(_) => self.handle_confirm_mode(key),
            AppMode::CommandPalette => self.handle_palette_input(key),
            AppMode::Clarify(mut state) => {
                self.handle_clarify_mode(key, &mut state);
                if matches!(self.layout_state.mode, AppMode::Clarify(_)) {
                    self.layout_state.mode = AppMode::Clarify(state);
                }
            }
            AppMode::Approval(mut state) => {
                self.handle_approval_mode(key, &mut state);
                if matches!(self.layout_state.mode, AppMode::Approval(_)) {
                    self.layout_state.mode = AppMode::Approval(state);
                }
            }
            AppMode::ModelPicker(mut state) => {
                self.handle_model_picker_mode(key, &mut state);
                if matches!(self.layout_state.mode, AppMode::ModelPicker(_)) {
                    self.layout_state.mode = AppMode::ModelPicker(state);
                }
            }
            AppMode::Settings(mut state) => {
                self.handle_settings_mode(key, &mut state);
                if matches!(self.layout_state.mode, AppMode::Settings(_)) {
                    self.layout_state.mode = AppMode::Settings(state);
                }
            }
        }

        // Any input can change mode, panels, overlays, scroll position, etc.
        // Mark all regions dirty to ensure correctness.
        self.dirty.mark_all();
    }

    /// Handle mouse events globally
    pub(crate) fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) {
        use crossterm::event::{MouseButton, MouseEventKind};

        let col = mouse.column;
        let row = mouse.row;

        match mouse.kind {
            // ── Right-click: context menu ──
            MouseEventKind::Down(MouseButton::Right) => {
                self.overlays.context_menu = crate::panel_context_menu();
                self.overlays.context_menu.open_at(col, row);
            }

            // ── Left-click ──
            MouseEventKind::Down(MouseButton::Left) => {
                self.handle_mouse_click(col, row);
            }

            // ── Scroll wheel ──
            MouseEventKind::ScrollUp => {
                self.handle_mouse_scroll_up(col, row);
            }
            MouseEventKind::ScrollDown => {
                self.handle_mouse_scroll_down(col, row);
            }

            _ => {}
        }
    }

    /// Handle left-click at (col, row)
    fn handle_mouse_click(&mut self, col: u16, row: u16) {
        let areas = self.layout_state.inner.calculate_areas();

        // ── Setup wizard: click to select items ──
        if let Some(ref mut wizard) = self.ui.setup_wizard
            && wizard.show
        {
            // Click advances wizard (simple: any click = next step in list-based steps)
            // More precise hit-testing done below per-step
            return;
        }

        // ── Welcome screen: click on hint area = start chat ──
        if self.ui.welcome.show {
            // Any click on the welcome screen starts chat
            self.ui.welcome.dismiss();
            self.set_mode(crate::app::state::AppMode::Ready);
            return;
        }

        // ── Confirm dialog: click on Yes/No ──
        if let crate::app::state::AppMode::Confirm(_) = self.layout_state.mode {
            // Click on the confirm dialog area toggles choice
            self.toggle_confirm_choice();
            return;
        }

        // ── Status bar: click on key hints ──
        if row == areas.status.y {
            // Click on status bar = no-op (could link to help)
            return;
        }

        // ── Header: click on panel tabs ──
        if row >= areas.header.y && row < areas.header.y + areas.header.height {
            self.handle_header_click(col, areas.header);
            return;
        }

        // ── Sidebar: click on tabs or content ──
        if let Some(sidebar_area) = areas.sidebar
            && col >= sidebar_area.x
            && col < sidebar_area.x + sidebar_area.width
        {
            self.handle_sidebar_click(row, sidebar_area);
            return;
        }

        // ── Main panel: click to focus ──
        if col >= areas.main.x
            && col < areas.main.x + areas.main.width
            && row >= areas.main.y
            && row < areas.main.y + areas.main.height
        {
            // Click on main panel = focus it
            if self.layout_state.inner.active_panel != crate::layout::Panel::Chat {
                self.layout_state
                    .inner
                    .set_panel(crate::layout::Panel::Chat);
            }
        }
    }

    /// Handle click on header panel tabs
    fn handle_header_click(&mut self, col: u16, header_area: ratatui::layout::Rect) {
        // Panel tabs start after "☘ Claw │ NORMAL │ " (approx 22 chars)
        let tab_start = header_area.x + 22;
        let panels = crate::layout::Panel::all();

        for (i, panel) in panels.iter().enumerate() {
            let tab_x = tab_start + (i as u16 * 12); // each tab ~12 chars wide
            if col >= tab_x && col < tab_x + 12 {
                self.layout_state.inner.set_panel(*panel);
                return;
            }
        }
    }

    /// Handle click on sidebar
    fn handle_sidebar_click(&mut self, row: u16, sidebar_area: ratatui::layout::Rect) {
        // Tab bar is top 3 rows of sidebar
        if row < sidebar_area.y + 3 {
            // Click on tab area: toggle between Memory and Tools
            if self.layout_state.inner.sidebar.active_tab == crate::sidebar::SidebarTab::Memory {
                self.layout_state
                    .inner
                    .sidebar
                    .set_tab(crate::sidebar::SidebarTab::Tools);
            } else {
                self.layout_state
                    .inner
                    .sidebar
                    .set_tab(crate::sidebar::SidebarTab::Memory);
            }
        }
    }

    /// Handle scroll-up at position
    fn handle_mouse_scroll_up(&mut self, col: u16, row: u16) {
        let areas = self.layout_state.inner.calculate_areas();

        // Sidebar scroll
        if let Some(sidebar_area) = areas.sidebar
            && col >= sidebar_area.x
            && col < sidebar_area.x + sidebar_area.width
            && row >= sidebar_area.y
            && row < sidebar_area.y + sidebar_area.height
        {
            self.layout_state.inner.sidebar.scroll_up();
            return;
        }

        // Main panel scroll
        match self.layout_state.inner.active_panel {
            crate::layout::Panel::Chat => self.scroll_up(),
            crate::layout::Panel::Files => self.ui.file_tree.select_prev(),
            _ => {}
        }
    }

    /// Handle scroll-down at position
    fn handle_mouse_scroll_down(&mut self, col: u16, row: u16) {
        let areas = self.layout_state.inner.calculate_areas();

        // Sidebar scroll
        if let Some(sidebar_area) = areas.sidebar
            && col >= sidebar_area.x
            && col < sidebar_area.x + sidebar_area.width
            && row >= sidebar_area.y
            && row < sidebar_area.y + sidebar_area.height
        {
            self.layout_state.inner.sidebar.scroll_down();
            return;
        }

        // Main panel scroll
        match self.layout_state.inner.active_panel {
            crate::layout::Panel::Chat => self.scroll_down(),
            crate::layout::Panel::Files => self.ui.file_tree.select_next(),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::state::{App, MessageRole, TuiEvent};
    use crate::layout::Panel;
    use claw_api::{EccCorrection, EccCycleProjection, EccReviewStatus, EccSignal, EccStage};
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    fn pending_ecc() -> EccCycleProjection {
        EccCycleProjection {
            cycle_id: "ecc:cycle-1".to_string(),
            run_id: "run-1".to_string(),
            request_id: "request-1".to_string(),
            snapshot_fingerprint: "sha256:fingerprint-1".to_string(),
            stage: EccStage::Corrected,
            score: 82,
            signals: vec![EccSignal::ReflectionIssue],
            corrections: vec![EccCorrection::ReviewLearningCandidate],
            candidate_reference: Some("candidate:1".to_string()),
            audit_reference: Some("audit:1".to_string()),
            review_status: EccReviewStatus::Pending,
            observed_at: "2026-08-04T00:00:00Z".to_string(),
            corrected_at: Some("2026-08-04T00:00:01Z".to_string()),
            verified_at: None,
            closed_at: None,
            updated_at: "2026-08-04T00:00:01Z".to_string(),
            verdict: None,
            verdict_source: None,
            verdict_provenance: None,
        }
    }

    #[test]
    fn ecc_projection_enters_state_and_preserves_original_identity() {
        let mut app = App::new();
        let cycle = pending_ecc();

        app.handle_event(TuiEvent::EccUpdated {
            cycle: cycle.clone(),
        });

        assert_eq!(app.system.ecc, Some(cycle.clone()));
        assert_eq!(app.layout_state.status, "ECC review required");
        assert!(matches!(
            app.layout_state.mode,
            super::super::state::AppMode::Confirm(super::super::state::ConfirmDialog {
                action: super::super::state::ConfirmAction::ReviewEcc {
                    ref cycle_id,
                    ref run_id,
                    ref request_id,
                    ref snapshot_fingerprint,
                },
                ..
            }) if cycle_id == "ecc:cycle-1"
                && run_id == "run-1"
                && request_id == "request-1"
                && snapshot_fingerprint == "sha256:fingerprint-1"
        ));
    }

    #[test]
    fn ecc_projection_with_mismatched_active_run_is_ignored() {
        let mut app = App::new();
        app.system.active_run_id = Some("other-run".to_string());

        app.handle_event(TuiEvent::EccUpdated {
            cycle: pending_ecc(),
        });

        assert!(app.system.ecc.is_none());
        assert!(!matches!(
            app.layout_state.mode,
            super::super::state::AppMode::Confirm(_)
        ));
    }

    #[test]
    fn left_clicking_main_area_focuses_chat_panel() {
        let mut app = App::new();
        app.ui.welcome.dismiss();
        app.layout_state.inner.set_panel(Panel::Files);

        let main = app.layout_state.inner.calculate_areas().main;
        app.handle_event(TuiEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: main.x,
            row: main.y,
            modifiers: KeyModifiers::empty(),
        }));

        assert_eq!(app.layout_state.inner.active_panel, Panel::Chat);
    }

    #[test]
    fn scrolling_main_area_scrolls_chat_not_sidebar() {
        let mut app = App::new();
        app.ui.welcome.dismiss();
        app.layout_state.inner.set_panel(Panel::Chat);
        app.add_message(
            super::super::state::MessageRole::System,
            "first".to_string(),
        );
        app.add_message(
            super::super::state::MessageRole::System,
            "second".to_string(),
        );
        app.chat.list_state.select(Some(0));

        let main = app.layout_state.inner.calculate_areas().main;
        app.handle_event(TuiEvent::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: main.x,
            row: main.y,
            modifiers: KeyModifiers::empty(),
        }));

        assert_eq!(app.chat.list_state.selected(), Some(1));
        assert_eq!(app.layout_state.inner.sidebar.memory_scroll, 0);
    }

    #[test]
    fn repeated_timeout_ticks_do_not_duplicate_warning_toasts() {
        let mut app = App::new();
        app.input_queue.start_running();
        app.input_queue.task_timeout_secs = 1;
        app.input_queue.task_start =
            Some(std::time::Instant::now() - std::time::Duration::from_secs(3));

        app.handle_event(TuiEvent::Tick);
        app.handle_event(TuiEvent::Tick);

        let timeout_toasts = app
            .ui
            .toasts
            .toasts
            .iter()
            .filter(|toast| toast.message.starts_with("Task running for"))
            .count();
        assert_eq!(timeout_toasts, 1);
        assert!(app.layout_state.status.starts_with("Timeout ("));
    }

    #[test]
    fn stale_chat_update_after_cancel_is_ignored() {
        let mut app = App::new();
        app.input_queue.start_running();

        app.handle_event(TuiEvent::ChatUpdate("partial".to_string()));
        app.handle_event(TuiEvent::CancelRequested);
        app.handle_event(TuiEvent::ChatUpdate(" ghost".to_string()));

        assert_eq!(app.chat.messages.len(), 1);
        assert_eq!(app.chat.messages[0].content, "partial");
        assert_eq!(app.chat.chat_panel.messages.len(), 1);
        assert_eq!(app.chat.chat_panel.messages[0].content, "partial");
        assert!(!app.input_queue.is_running);
    }

    #[test]
    fn stale_agent_tool_events_after_cancel_are_ignored() {
        let mut app = App::new();
        app.input_queue.start_running();

        app.handle_event(TuiEvent::CancelRequested);
        app.handle_event(TuiEvent::ToolCallStart {
            id: "call_stale".to_string(),
            name: "file".to_string(),
            arguments: "{}".to_string(),
        });
        app.handle_event(TuiEvent::ToolCallComplete {
            id: "call_stale".to_string(),
            result: "late result".to_string(),
            is_error: false,
        });

        assert_eq!(app.layout_state.inner.sidebar.tool_viz.count(), 0);
        assert!(!app.layout_state.inner.sidebar.tool_viz.has_running());
        assert_eq!(app.layout_state.status, "Cancelled");
    }

    #[test]
    fn cancel_marks_active_agent_tool_call_cancelled() {
        let mut app = App::new();
        app.input_queue.start_running();

        app.handle_event(TuiEvent::ToolCallStart {
            id: "call_active".to_string(),
            name: "file".to_string(),
            arguments: "{}".to_string(),
        });
        assert!(app.layout_state.inner.sidebar.tool_viz.has_running());

        app.handle_event(TuiEvent::CancelRequested);
        app.handle_event(TuiEvent::ToolCallComplete {
            id: "call_active".to_string(),
            result: "late result".to_string(),
            is_error: false,
        });

        let history = app.layout_state.inner.sidebar.tool_viz.history();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].status(), crate::tool_viz::ToolCallStatus::Error);
        assert_eq!(history[0].result.as_deref(), Some("Cancelled"));
        assert!(!app.layout_state.inner.sidebar.tool_viz.has_running());
        assert_eq!(app.layout_state.status, "Cancelled");
    }

    #[test]
    fn idle_cancel_request_does_not_poison_status() {
        let mut app = App::new();
        let previous_status = app.layout_state.status.clone();

        app.handle_event(TuiEvent::CancelRequested);

        assert_eq!(app.layout_state.status, previous_status);
        assert!(!app.input_queue.is_running);
        assert!(!app.input_queue.cancel_requested);
    }

    #[test]
    fn stale_task_timeout_after_cancel_is_ignored() {
        let mut app = App::new();
        app.input_queue.start_running();

        app.handle_event(TuiEvent::CancelRequested);
        app.handle_event(TuiEvent::TaskTimeout { elapsed_secs: 30 });

        assert_eq!(app.layout_state.status, "Cancelled");
        assert!(!app.input_queue.is_running);
    }

    #[test]
    fn repeated_task_timeout_events_do_not_duplicate_warning_toasts() {
        let mut app = App::new();
        app.input_queue.start_running();

        app.handle_event(TuiEvent::TaskTimeout { elapsed_secs: 30 });
        app.handle_event(TuiEvent::TaskTimeout { elapsed_secs: 31 });

        let timeout_toasts = app
            .ui
            .toasts
            .toasts
            .iter()
            .filter(|toast| toast.message.starts_with("Task timed out after"))
            .count();
        assert_eq!(timeout_toasts, 1);
        assert_eq!(app.layout_state.status, "Timeout (31s)");
    }

    #[test]
    fn stale_progress_update_after_cancel_is_ignored() {
        let mut app = App::new();
        app.input_queue.start_running();

        app.handle_event(TuiEvent::CancelRequested);
        app.handle_event(TuiEvent::ProgressUpdate {
            message: "still working".to_string(),
            percent: Some(80),
        });

        assert_eq!(app.layout_state.status, "Cancelled");
        assert!(!app.input_queue.is_running);
    }

    #[test]
    fn command_tool_complete_is_kept_while_idle() {
        let mut app = App::new();

        app.handle_event(TuiEvent::ToolCallComplete {
            id: "cmd_file".to_string(),
            result: "manual result".to_string(),
            is_error: false,
        });

        assert_eq!(app.layout_state.inner.sidebar.tool_viz.count(), 0);
        assert!(app.chat.messages.iter().any(|message| {
            message.role == super::super::state::MessageRole::Tool
                && message.content.contains("manual result")
        }));
        assert_eq!(app.layout_state.status, "Ready");
    }

    #[test]
    fn governance_approval_notice_does_not_change_the_active_model() {
        let mut app = App::new();
        app.system.current_model = "active-model".to_string();

        app.handle_event(TuiEvent::GovernanceApprovalRequired {
            proposal_id: "gov:model-change".to_string(),
            target: "candidate-model".to_string(),
        });

        assert_eq!(app.system.current_model, "active-model");
        assert_eq!(app.layout_state.status, "Model change awaiting approval");
        assert!(app.chat.messages.iter().any(|message| {
            message
                .content
                .contains("awaiting human approval (proposal: gov:model-change)")
        }));
    }

    #[tokio::test]
    async fn stale_llm_error_after_cancel_is_ignored() {
        let mut app = App::new();
        app.input_queue.start_running();

        app.handle_event(TuiEvent::CancelRequested);
        app.handle_event(TuiEvent::Error("Stream error: late failure".to_string()));

        assert!(app.chat.messages.is_empty());
        assert_eq!(app.layout_state.status, "Cancelled");
        assert!(!app.input_queue.is_running);
    }

    #[tokio::test]
    async fn non_llm_async_error_is_kept_while_idle() {
        let mut app = App::new();

        app.handle_event(TuiEvent::Error(
            "Failed to fetch models: provider unavailable".to_string(),
        ));

        assert!(app.chat.messages.iter().any(|message| {
            message.role == super::super::state::MessageRole::System
                && message.content.contains("Failed to fetch models")
        }));
        assert!(app.layout_state.status.contains("Failed to fetch models"));
    }

    #[test]
    fn admission_failure_clears_pending_runtime_state_and_keeps_error_metadata() {
        let mut app = App::new();
        app.input_queue.start_running();
        app.system.begin_active_task();
        app.system.active_request_id = Some("tui-pending".to_string());
        app.chat.chat_panel.is_streaming = true;

        app.handle_event(TuiEvent::RuntimeFailed {
            // An empty run ID denotes a failure before RuntimeFacade accepted
            // a durable run.
            run_id: String::new(),
            request_id: "tui-pending".to_string(),
            error: claw_api::RuntimeErrorInfo {
                code: "busy".to_string(),
                message: "runtime is busy (global: 1/1)".to_string(),
                retryable: true,
                recovery_required: false,
                audit_reference: None,
            },
        });

        assert!(!app.input_queue.is_running);
        assert!(!app.chat.chat_panel.is_streaming);
        assert!(app.system.active_run_id.is_none());
        assert!(app.system.active_request_id.is_none());
        assert!(app.system.active_task_baseline.is_none());
        assert_eq!(app.layout_state.status, "Failed: busy");
        assert!(app.chat.messages.iter().any(|message| {
            message.role == super::super::state::MessageRole::System
                && message.content.contains("busy")
                && message.content.contains("retryable")
        }));
    }

    #[test]
    fn stale_admission_failure_does_not_clear_new_pending_request() {
        let mut app = App::new();
        app.input_queue.start_running();
        app.system.active_request_id = Some("tui-new".to_string());

        app.handle_event(TuiEvent::RuntimeFailed {
            run_id: String::new(),
            request_id: "tui-old".to_string(),
            error: claw_api::RuntimeErrorInfo {
                code: "busy".to_string(),
                message: "old request rejected".to_string(),
                retryable: true,
                recovery_required: false,
                audit_reference: None,
            },
        });

        assert!(app.input_queue.is_running);
        assert_eq!(app.system.active_request_id.as_deref(), Some("tui-new"));
    }

    #[test]
    fn stale_runtime_acceptance_does_not_revive_new_pending_request() {
        let mut app = App::new();
        app.input_queue.start_running();
        app.system.active_request_id = Some("tui-new".to_string());

        app.handle_event(TuiEvent::RuntimeRunAccepted {
            run_id: "run-old".to_string(),
            request_id: "tui-old".to_string(),
            snapshot_fingerprint: "sha256:old".to_string(),
        });

        assert!(app.system.active_run_id.is_none());
        assert_eq!(app.system.active_request_id.as_deref(), Some("tui-new"));
        assert!(app.input_queue.is_running);
    }

    #[test]
    fn late_runtime_acceptance_after_cancel_is_ignored() {
        let mut app = App::new();
        app.input_queue.start_running();
        app.system.active_request_id = Some("tui-cancelled".to_string());

        app.handle_event(TuiEvent::CancelRequested);
        assert!(app.system.active_request_id.is_none());

        app.handle_event(TuiEvent::RuntimeRunAccepted {
            run_id: "run-late".to_string(),
            request_id: "tui-cancelled".to_string(),
            snapshot_fingerprint: "sha256:late".to_string(),
        });

        assert!(app.system.active_run_id.is_none());
        assert!(app.system.active_request_id.is_none());
        assert!(!app.input_queue.is_running);
        assert_eq!(app.layout_state.status, "Cancelled");
    }

    /// A refused durable cancel must stay visible and must hand the TUI back an
    /// actionable state. It must never be projected as "cancelled".
    #[tokio::test]
    async fn refused_durable_cancel_is_visible_and_releases_the_presentation_binding() {
        let mut app = App::new();
        app.input_queue.start_running();
        app.system.begin_active_task();
        app.system.active_run_id = Some("run-stuck".to_string());
        app.system.active_request_id = Some("request-stuck".to_string());
        app.system.active_snapshot_fingerprint = Some("sha256:stuck".to_string());
        app.system.pending_agent_recovery_messages = Some(Vec::new());
        app.handle_event(TuiEvent::ToolCallStart {
            id: "call_running".to_string(),
            name: "file".to_string(),
            arguments: "{}".to_string(),
        });

        app.handle_event(TuiEvent::Error(super::durable_cancel_failed_message(
            "run-stuck",
            &"durable run not found",
        )));

        assert!(
            !app.input_queue.is_running,
            "a refused cancel must not leave every later input queued forever"
        );
        assert!(app.system.active_run_id.is_none());
        assert!(app.system.active_request_id.is_none());
        assert!(app.system.active_snapshot_fingerprint.is_none());
        assert!(app.system.pending_agent_recovery_messages.is_none());
        assert!(!app.layout_state.inner.sidebar.tool_viz.has_running());
        assert!(
            app.layout_state.status.starts_with("Error"),
            "the refusal must stay visible in the status bar, got {:?}",
            app.layout_state.status
        );
        assert!(
            !app.layout_state.status.contains("Cancelled"),
            "a refused cancel must not be reported as cancelled"
        );
        assert!(app.chat.messages.iter().any(|message| {
            message.role == MessageRole::System
                && message.content.contains(super::DURABLE_CANCEL_REFUSED)
                && message.content.contains("run-stuck")
        }));
    }

    /// The release above is scoped to durable cancel refusals; unrelated errors
    /// must not silently drop an active run binding.
    #[tokio::test]
    async fn unrelated_error_keeps_the_active_run_binding() {
        let mut app = App::new();
        app.input_queue.start_running();
        app.system.active_run_id = Some("run-live".to_string());
        app.system.active_request_id = Some("request-live".to_string());

        app.handle_event(TuiEvent::Error(
            "Error: Runtime snapshot compensation failed: store unavailable".to_string(),
        ));

        assert!(app.input_queue.is_running);
        assert_eq!(app.system.active_run_id.as_deref(), Some("run-live"));
    }

    /// `record_error` runs inside a spawned task, so let it land before
    /// reading the stats instead of racing the scheduler.
    async fn settled_error_stats(app: &App) -> crate::error_recovery::ErrorStats {
        let recovery = app.ui.error_recovery.clone();
        for _ in 0..50 {
            let stats = recovery.get_stats().await;
            if stats.error_count > 0 {
                return stats;
            }
            tokio::task::yield_now().await;
        }
        recovery.get_stats().await
    }

    /// A runtime failure whose text matches none of the old substring keywords
    /// must still reach the operator as an error.
    #[tokio::test]
    async fn runtime_failure_without_old_keywords_is_still_an_error() {
        let mut app = App::new();

        // Contains none of "Error" / "Failed" / "failed" / "error:".
        app.handle_event(TuiEvent::Error(
            "Runtime snapshot compensation did not complete: store unavailable".to_string(),
        ));

        assert!(
            app.layout_state.status.starts_with("Error"),
            "运行时失败必须落在错误状态栏，得到 {:?}",
            app.layout_state.status
        );
        assert!(app.chat.messages.iter().any(|message| {
            message.role == MessageRole::System
                && message
                    .content
                    .contains("Runtime snapshot compensation did not complete")
        }));

        let stats = settled_error_stats(&app).await;
        assert_eq!(stats.error_type_counts.get("Runtime"), Some(&1));
    }

    /// Pin: a runtime failure must not inflate the Provider bucket.
    #[tokio::test]
    async fn runtime_failure_is_not_counted_as_provider() {
        let mut app = App::new();

        app.handle_event(TuiEvent::Error(
            "Runtime event adapter failed: subscription dropped".to_string(),
        ));

        let stats = settled_error_stats(&app).await;
        assert_eq!(
            stats.error_type_counts.get("Provider"),
            None,
            "运行时失败不得被谎称成 provider 失败：{:?}",
            stats.error_type_counts
        );
        assert_eq!(stats.error_type_counts.get("Runtime"), Some(&1));
        assert_eq!(stats.error_count, 1);
    }

    /// An ordinary async result carries no error statistics and no authority
    /// to reset the status bar.
    #[tokio::test]
    async fn notice_does_not_touch_error_stats_or_status() {
        let mut app = App::new();
        app.layout_state.status = "Saving ECC review...".to_string();

        app.handle_event(TuiEvent::Notice(
            "Available agents:\nalpha  [Idle]  active=0".to_string(),
        ));

        assert!(app.chat.messages.iter().any(|message| {
            message.role == MessageRole::System && message.content.contains("Available agents")
        }));

        let stats = app.ui.error_recovery.get_stats().await;
        assert_eq!(stats.error_count, 0);
        assert!(stats.error_type_counts.is_empty());
        assert_eq!(
            app.layout_state.status, "Saving ECC review...",
            "一条通知无权把状态改回 Ready"
        );
    }
}
