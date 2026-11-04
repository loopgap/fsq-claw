use crate::app::{App, AppMode, ConfirmChoice, MessageRole, RenderRegions, ToolProgressLevel};
use crate::layout::{Panel, SplitMode};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap};

pub fn render(frame: &mut Frame, app: &mut App) {
    let areas = app.layout_state.inner.calculate_areas();
    let full_area = frame.area();

    // Snapshot dirty bits — immutable read, then clear at the end.
    let dirty = app.dirty;

    // ── Layer 0: Setup wizard (highest priority, renders full screen) ──
    if let Some(ref mut wizard) = app.ui.setup_wizard
        && wizard.show
    {
        frame.render_widget(Clear, full_area);
        wizard.render(frame, full_area, &app.ui.theme);
        app.dirty.clear();
        return;
    }

    // ── Layer 1: Base layout ──

    // Header
    if dirty.is_dirty(RenderRegions::HEADER) {
        render_header(frame, app, areas.header);
    }

    // Sidebar
    if dirty.is_dirty(RenderRegions::SIDEBAR)
        && let Some(sidebar_area) = areas.sidebar
    {
        app.layout_state
            .inner
            .sidebar
            .render(frame, sidebar_area, &app.ui.theme);
    }

    // Main content area — only clear+render when dirty
    if dirty.is_dirty(RenderRegions::MAIN) {
        // Clear main content area to prevent stale pixels from previous panel
        frame.render_widget(Clear, areas.main);

        // Welcome screen OR main panel content (mutually exclusive)
        if app.ui.welcome.show {
            app.ui.welcome.render(frame, areas.main, &app.ui.theme);
        } else {
            match app.layout_state.inner.config.split_mode {
                SplitMode::Grid => {
                    // Grid mode: render all 5 panels in grid layout
                    if let Some(grid_areas) = app.layout_state.inner.calculate_grid_areas() {
                        for area in &grid_areas {
                            frame.render_widget(Clear, *area);
                        }
                        render_grid_panels(frame, app, &grid_areas);
                    }
                }
                _ => {
                    // Single/Split mode: render primary panel
                    render_main_content(frame, app, areas.main);

                    // Secondary panel in split mode
                    if let Some(secondary_area) = areas.secondary {
                        frame.render_widget(Clear, secondary_area);
                        render_secondary_panel(frame, app, secondary_area);
                    }
                }
            }
        }
    }

    // Status bar
    if dirty.is_dirty(RenderRegions::STATUS) {
        render_status_bar(frame, app, areas.status);
    }

    // ── Layer 2: Overlays (each clears its own area before rendering) ──
    if dirty.is_dirty(RenderRegions::OVERLAY) {
        // Confirm dialog — render_confirm_dialog clears only its dialog area
        if let AppMode::Confirm(_) = app.layout_state.mode {
            render_confirm_dialog(frame, app, full_area);
        }

        // Clarify dialog (参考 hermes-agent 的 clarify 状态机)
        if let AppMode::Clarify(ref state) = app.layout_state.mode {
            render_clarify_dialog(frame, app, full_area, state);
        }

        // Approval dialog (参考 hermes-agent 的 approval 状态机)
        if let AppMode::Approval(ref state) = app.layout_state.mode {
            render_approval_dialog(frame, app, full_area, state);
        }

        // Model Picker dialog (参考 opencode 的 DialogModel)
        if let AppMode::ModelPicker(ref state) = app.layout_state.mode {
            render_model_picker_dialog(frame, app, full_area, state);
        }

        // Settings panel (TUI 设置，无需手动编辑 JSON)
        if let AppMode::Settings(ref state) = app.layout_state.mode {
            render_settings_panel(frame, app, full_area, state);
        }

        // Help panel — clears only the area it covers
        if app.overlays.help.visible {
            app.overlays.help.render(frame, full_area, &app.ui.theme);
        }

        // Toasts — skips render when no toasts are active
        app.ui.toasts.render(frame, full_area, &app.ui.theme);

        // Command palette — clears only its palette area
        if app.layout_state.mode == AppMode::CommandPalette {
            render_command_palette(frame, app, full_area);
        }

        // Context menu
        if app.overlays.context_menu.visible {
            app.overlays
                .context_menu
                .render(frame, &app.ui.theme, full_area);
        }

        // Diff viewer
        if app.overlays.diff_visible {
            let diff_area = centered_rect(80, 70, full_area);
            frame.render_widget(Clear, diff_area);
            app.overlays.diff_viewer.focused = true;
            app.overlays
                .diff_viewer
                .render(frame, diff_area, &app.ui.theme);
        }

        // Resource monitor
        if app.ui.resource_visible {
            let res_area = centered_rect(60, 60, full_area);
            frame.render_widget(Clear, res_area);
            app.ui.resource_monitor.focused = true;
            app.ui
                .resource_monitor
                .render(frame, res_area, &app.ui.theme);
        }
    }

    // Clear all dirty flags after render
    app.dirty.clear();
}

fn render_header(frame: &mut Frame, app: &App, area: Rect) {
    let t = &app.ui.theme;
    let (mode_str, mode_color) = match app.layout_state.mode {
        AppMode::Ready => ("", t.fg), // 默认状态不显示模式标签
        AppMode::Command => ("CMD", t.mode_command_fg),
        AppMode::Confirm(_) => ("CONFIRM", t.error_fg),
        AppMode::CommandPalette => ("PALETTE", t.info_fg),
        AppMode::Clarify(_) => ("CLARIFY", t.warning_fg),
        AppMode::Approval(_) => ("APPROVE", t.error_fg),
        AppMode::ModelPicker(_) => ("MODEL", t.info_fg),
        AppMode::Settings(_) => ("SETTINGS", t.success_fg),
    };

    let mut spans = vec![
        // Brand with icon
        Span::styled(
            " \u{2618} Claw",
            Style::default().fg(t.title_fg).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" \u{2502} ", Style::default().fg(t.separator_fg)),
        // Mode badge with background
        Span::styled(
            format!(" {mode_str} "),
            Style::default()
                .fg(t.fg)
                .bg(mode_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" \u{2502} ", Style::default().fg(t.separator_fg)),
    ];

    // Panel tabs with numbered shortcuts and icons
    for panel in Panel::all() {
        let is_active = *panel == app.layout_state.inner.active_panel;
        let num = panel.index() + 1;
        let icon = panel.icon();

        let style = if is_active {
            Style::default()
                .fg(t.highlight_text_fg)
                .bg(t.highlight_fg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(t.disabled_fg)
        };
        // Format: "1✉ Chat" with icon prefix
        spans.push(Span::styled(
            format!(" {num}{icon}{} ", panel.name()),
            style,
        ));
    }

    // Split mode indicator (only when not Single)
    if app.layout_state.inner.config.split_mode != SplitMode::Single {
        spans.push(Span::styled(
            " \u{2502} ",
            Style::default().fg(t.separator_fg),
        ));
        spans.push(Span::styled(
            app.layout_state.inner.config.split_mode.name(),
            Style::default().fg(t.info_fg).add_modifier(Modifier::BOLD),
        ));
    }

    let header = Paragraph::new(Line::from(spans)).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(t.separator_fg)),
    );
    frame.render_widget(header, area);
}

/// Render main content based on active panel
fn render_main_content(frame: &mut Frame, app: &mut App, area: Rect) {
    match app.layout_state.inner.active_panel {
        Panel::Chat => render_chat_panel(frame, app, area),
        Panel::Tools => render_tools_panel(frame, app, area),
        Panel::Memory => render_memory_panel(frame, app, area),
        Panel::Logs => render_logs_panel(frame, app, area),
        Panel::Files => render_files_panel(frame, app, area),
    }
}

/// Render the secondary panel in split mode
fn render_secondary_panel(frame: &mut Frame, app: &mut App, area: Rect) {
    match app.layout_state.inner.config.secondary_panel {
        Panel::Chat => render_chat_panel(frame, app, area),
        Panel::Tools => render_tools_panel(frame, app, area),
        Panel::Memory => render_memory_panel(frame, app, area),
        Panel::Logs => render_logs_panel(frame, app, area),
        Panel::Files => render_files_panel(frame, app, area),
    }
}

/// Render all panels in grid mode (3+2 layout)
fn render_grid_panels(frame: &mut Frame, app: &mut App, areas: &[Rect; 5]) {
    let panels = [
        Panel::Chat,
        Panel::Tools,
        Panel::Memory,
        Panel::Logs,
        Panel::Files,
    ];
    for (i, panel) in panels.iter().enumerate() {
        match panel {
            Panel::Chat => render_chat_panel(frame, app, areas[i]),
            Panel::Tools => render_tools_panel(frame, app, areas[i]),
            Panel::Memory => render_memory_panel(frame, app, areas[i]),
            Panel::Logs => render_logs_panel(frame, app, areas[i]),
            Panel::Files => render_files_panel(frame, app, areas[i]),
        }
    }
}

/// Render the file tree panel
fn render_files_panel(frame: &mut Frame, app: &mut App, area: Rect) {
    app.ui.file_tree.focused = true;
    app.ui.file_tree.render(frame, area, &app.ui.theme);
}

fn render_chat_panel(frame: &mut Frame, app: &mut App, area: Rect) {
    let is_ready = matches!(app.layout_state.mode, AppMode::Ready);
    let mode_hint = match &app.layout_state.mode {
        AppMode::Ready => "",
        AppMode::Command => "CMD",
        AppMode::Clarify(_) => "CLARIFY",
        AppMode::Approval(_) => "APPROVE",
        AppMode::ModelPicker(_) => "MODEL",
        _ => "",
    };

    // 使用 DisplayConfig 控制显示（参考 hermes-agent 的配置驱动）
    let display = &app.ui.display_config;
    let show_timestamps = display.timestamps;
    let _compact = display.compact;

    // 渲染聊天面板
    app.chat
        .chat_panel
        .render(area, frame, is_ready, mode_hint, &app.ui.theme);

    // 如果启用时间戳，在状态栏显示
    if show_timestamps {
        let t = &app.ui.theme;
        let timestamp = chrono::Local::now().format("%H:%M:%S").to_string();
        let ts_line = Line::from(Span::styled(
            format!("  {timestamp}"),
            Style::default().fg(t.fg_secondary),
        ));
        let ts_area = Rect::new(
            area.x,
            area.y + area.height.saturating_sub(1),
            area.width,
            1,
        );
        frame.render_widget(Paragraph::new(ts_line), ts_area);
    }
}

fn render_tools_panel(frame: &mut Frame, app: &App, area: Rect) {
    let t = &app.ui.theme;
    let tool_viz = &app.layout_state.inner.sidebar.tool_viz;
    let history = tool_viz.history();
    let tool_progress = &app.ui.display_config.tool_progress;

    // 根据 tool_progress 级别过滤显示（参考 hermes-agent）
    let filtered_history: Vec<_> = match tool_progress {
        ToolProgressLevel::Off => {
            // 不显示工具调用
            let empty = Paragraph::new("  Tool calls hidden (tool_progress: off)")
                .style(Style::default().fg(t.disabled_fg))
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(t.border_fg))
                        .title(Span::styled(
                            "Tool Calls",
                            Style::default().fg(t.fg_secondary),
                        )),
                );
            frame.render_widget(empty, area);
            return;
        }
        ToolProgressLevel::New => {
            // 只显示最近 5 条
            history.iter().rev().take(5).collect()
        }
        ToolProgressLevel::All => history.iter().rev().collect(),
        ToolProgressLevel::Verbose => history.iter().rev().collect(),
    };

    if filtered_history.is_empty() {
        let empty_lines = vec![
            Line::from(""),
            Line::from(Span::styled(
                "  No tool calls yet",
                Style::default()
                    .fg(t.disabled_fg)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "  Tool calls (search, read files, etc.) will appear here",
                Style::default().fg(t.fg_secondary),
            )),
        ];
        let empty = Paragraph::new(empty_lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(t.border_fg))
                .title(Span::styled(
                    "Tool Calls (0)",
                    Style::default().fg(t.fg_secondary),
                )),
        );
        frame.render_widget(empty, area);
        return;
    }

    let items: Vec<ListItem> = history
        .iter()
        .rev()
        .map(|record| {
            let status_icon = match record.status() {
                crate::tool_viz::ToolCallStatus::Running => "⏳",
                crate::tool_viz::ToolCallStatus::Success => "OK",
                crate::tool_viz::ToolCallStatus::Error => "ERR",
            };
            let duration = record.duration();
            let line = Line::from(vec![
                Span::styled(
                    format!("{status_icon} "),
                    Style::default().fg(match record.status() {
                        crate::tool_viz::ToolCallStatus::Running => t.warning_fg,
                        crate::tool_viz::ToolCallStatus::Success => t.success_fg,
                        crate::tool_viz::ToolCallStatus::Error => t.error_fg,
                    }),
                ),
                Span::styled(
                    record.name.clone(),
                    Style::default().fg(t.title_fg).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(" ({:.1}s)", duration.as_secs_f64()),
                    Style::default().fg(t.fg_secondary),
                ),
            ]);
            ListItem::new(line)
        })
        .collect();

    let title = format!("Tool Calls ({})", history.len());
    let list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(t.border_fg))
            .title(Span::styled(title, Style::default().fg(t.fg_secondary))),
    );

    frame.render_widget(list, area);
}

/// Render memory panel
fn render_memory_panel(frame: &mut Frame, app: &App, area: Rect) {
    let t = &app.ui.theme;
    let memory_browser = &app.layout_state.inner.sidebar.memory_browser;
    let memories = memory_browser.list();

    if memories.is_empty() {
        let empty_lines = vec![
            Line::from(""),
            Line::from(Span::styled(
                "  No memories yet",
                Style::default()
                    .fg(t.disabled_fg)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "  Key information from conversations is auto-saved",
                Style::default().fg(t.fg_secondary),
            )),
            Line::from(Span::styled(
                "  Use :memory command to manage",
                Style::default().fg(t.fg_secondary),
            )),
        ];
        let empty = Paragraph::new(empty_lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(t.border_fg))
                .title(Span::styled(
                    "Memory (0)",
                    Style::default().fg(t.fg_secondary),
                )),
        );
        frame.render_widget(empty, area);
        return;
    }

    let items: Vec<ListItem> = memories
        .iter()
        .enumerate()
        .map(|(i, entry)| {
            let preview = truncate_to_width(&entry.content, 80);
            let line = Line::from(vec![
                Span::styled(
                    format!("{:>3}. ", i + 1),
                    Style::default().fg(t.fg_secondary),
                ),
                Span::styled(preview, Style::default().fg(t.fg)),
            ]);
            ListItem::new(line)
        })
        .collect();

    let title = format!("Memory ({})", memories.len());
    let list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(t.border_fg))
            .title(Span::styled(title, Style::default().fg(t.fg_secondary))),
    );

    frame.render_widget(list, area);
}

/// Render logs panel — shows recent system events and errors
fn render_logs_panel(frame: &mut Frame, app: &App, area: Rect) {
    let t = &app.ui.theme;
    let log_entries: Vec<Line> = app
        .chat
        .messages
        .iter()
        .filter(|m| {
            matches!(m.role, MessageRole::System | MessageRole::Tool)
                || (m.role == MessageRole::Assistant && m.content.contains("Error"))
        })
        .rev()
        .take(200)
        .map(|m| {
            let (icon, color) = match m.role {
                MessageRole::System => ("⚙", t.warning_fg),
                MessageRole::Tool => ("TOOL", t.info_fg),
                _ => ("ERR", t.error_fg),
            };
            let elapsed = m.timestamp.elapsed().as_secs();
            let time_str = if elapsed < 60 {
                format!("{elapsed}s ago")
            } else if elapsed < 3600 {
                format!("{}m ago", elapsed / 60)
            } else {
                format!("{}h ago", elapsed / 3600)
            };
            let preview: String = m.content.chars().take(120).collect();
            Line::from(vec![
                Span::styled(format!("{icon} "), Style::default().fg(color)),
                Span::styled(
                    format!("[{time_str}] "),
                    Style::default().fg(t.fg_secondary),
                ),
                Span::styled(preview, Style::default().fg(t.fg)),
            ])
        })
        .collect();

    let count = log_entries.len();
    let title = format!("Logs ({count})");

    if log_entries.is_empty() {
        let empty_lines = vec![
            Line::from(""),
            Line::from(Span::styled(
                "  No logs yet",
                Style::default()
                    .fg(t.disabled_fg)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "  System events, tool calls, and errors will appear here",
                Style::default().fg(t.fg_secondary),
            )),
            Line::from(Span::styled(
                "  Logs will populate once you start chatting",
                Style::default().fg(t.fg_secondary),
            )),
        ];
        let empty = Paragraph::new(empty_lines)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(t.border_fg))
                    .title(Span::styled(title, Style::default().fg(t.fg_secondary))),
            )
            .wrap(Wrap { trim: true });
        frame.render_widget(empty, area);
    } else {
        let list = List::new(log_entries).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(t.border_fg))
                .title(Span::styled(title, Style::default().fg(t.fg_secondary))),
        );
        frame.render_widget(list, area);
    }
}

fn render_status_bar(frame: &mut Frame, app: &App, area: Rect) {
    let t = &app.ui.theme;

    let provider_display = if app.system.current_provider.is_empty() {
        "—".to_string()
    } else {
        app.system.current_provider.clone()
    };
    let model_display = if app.system.current_model.is_empty() {
        "—".to_string()
    } else {
        app.system.current_model.clone()
    };

    let conn_color = if app.system.connection_status.contains("connected")
        || app.system.connection_status.contains("ok")
    {
        t.success_fg
    } else if app.system.connection_status.is_empty() {
        t.disabled_fg
    } else {
        t.error_fg
    };

    let term_w = area.width;
    let term_h = area.height;

    let mut spans: Vec<Span> = vec![
        // Provider / Model
        Span::styled(
            format!(" {provider_display}"),
            Style::default()
                .fg(t.success_fg)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" / ", Style::default().fg(t.separator_fg)),
        Span::styled(model_display, Style::default().fg(t.info_fg)),
        Span::styled(" \u{2502} ", Style::default().fg(t.separator_fg)),
        // Terminal size
        Span::styled(
            format!("{term_w}\u{00d7}{term_h}"),
            Style::default().fg(t.fg_secondary),
        ),
        Span::styled(" \u{2502} ", Style::default().fg(t.separator_fg)),
        // Connection indicator
        Span::styled("\u{25cf}", Style::default().fg(conn_color)),
        Span::styled(
            format!(" {} ", app.system.connection_status),
            Style::default().fg(t.fg_secondary),
        ),
    ];

    // Keep the status projection truthful and width-aware. Capability values
    // come from RuntimeFacade; they are never inferred from the model name.
    if term_w > 95 {
        let caps = app.system.provider_capabilities;
        let capability = if app.system.provider_capabilities_loaded {
            format!(
                "tools:{} stream:{} models:{}",
                if caps.tools { "on" } else { "off" },
                if caps.streaming_tool_calls {
                    "on"
                } else {
                    "off"
                },
                if caps.model_discovery { "on" } else { "off" },
            )
        } else {
            "unavailable".to_string()
        };
        spans.push(Span::styled(" │ ", Style::default().fg(t.separator_fg)));
        spans.push(Span::styled(
            format!("Caps {capability}"),
            Style::default().fg(t.fg_secondary),
        ));
    }

    if let Some(ecc) = app.system.ecc.as_ref()
        && term_w > 70
    {
        let review = match ecc.review_status {
            claw_api::EccReviewStatus::Pending => "review",
            claw_api::EccReviewStatus::Approved => "approved",
            claw_api::EccReviewStatus::Rejected => "rejected",
            // `not_required` means no learning candidate needs review, not that the
            // cycle is resolved. Rendering it as "closed" made an escalated cycle read
            // as finished, so report the stage instead when there is one to report.
            claw_api::EccReviewStatus::NotRequired
                if ecc.stage == claw_api::EccStage::Escalated =>
            {
                "escalated"
            }
            claw_api::EccReviewStatus::NotRequired => "not-required",
        };
        spans.push(Span::styled(" │ ", Style::default().fg(t.separator_fg)));
        spans.push(Span::styled(
            format!("ECC:{} {}", review, ecc.score),
            Style::default().fg(if review == "review" {
                t.warning_fg
            } else {
                t.fg_secondary
            }),
        ));
    }

    // Context usage bar (参考 zeroclaw 的 CtxBar)
    if app.system.max_tokens > 0 {
        let pct = app.system.context_usage;
        let bar_width: usize = 10;
        let bar_color = if pct >= 0.9 {
            t.error_fg
        } else if pct >= 0.75 {
            t.warning_fg
        } else {
            t.success_fg
        };
        spans.push(Span::styled(
            " \u{2502} ",
            Style::default().fg(t.separator_fg),
        ));
        spans.push(Span::styled(
            format_context_usage_bar(pct, bar_width),
            Style::default().fg(bar_color),
        ));
    }

    // Right side: key hints (width-aware, only show if space allows)
    // Modern pattern: show Ctrl+P for command palette as primary discovery
    if term_w > 60 {
        spans.push(Span::styled(
            "\u{2502} ",
            Style::default().fg(t.separator_fg),
        ));
        // Command palette hint — primary discovery mechanism
        spans.push(Span::styled(
            "Ctrl+P",
            Style::default()
                .fg(t.highlight_fg)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(":cmd ", Style::default().fg(t.fg_secondary)));
        // Model selector hint
        spans.push(Span::styled(
            "Ctrl+M",
            Style::default()
                .fg(t.highlight_fg)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(":model ", Style::default().fg(t.fg_secondary)));
        spans.push(Span::styled(
            "i",
            Style::default()
                .fg(t.highlight_fg)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(":ins ", Style::default().fg(t.fg_secondary)));
        spans.push(Span::styled(
            "?",
            Style::default()
                .fg(t.highlight_fg)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(":help", Style::default().fg(t.fg_secondary)));
    }

    let status = Paragraph::new(Line::from(spans))
        .style(Style::default().fg(t.fg_secondary).bg(t.statusbar_bg));
    frame.render_widget(status, area);
}

fn format_context_usage_bar(pct: f32, bar_width: usize) -> String {
    let safe_pct = if pct.is_finite() { pct.max(0.0) } else { 0.0 };
    let filled = ((safe_pct.min(1.0) * bar_width as f32).round() as usize).min(bar_width);
    let empty = bar_width.saturating_sub(filled);
    let percent = (safe_pct * 100.0).round() as u32;
    format!(
        "{}{} {percent}%",
        "\u{2588}".repeat(filled),
        "\u{2591}".repeat(empty)
    )
}

/// 渲染居中确认对话框（覆盖层）
fn render_confirm_dialog(frame: &mut Frame, app: &App, area: Rect) {
    if let AppMode::Confirm(ref dialog) = app.layout_state.mode {
        let t = &app.ui.theme;
        frame.render_widget(ratatui::widgets::Clear, area);

        let dialog_area = centered_rect(50, 25, area);

        let block = Block::default()
            .title(Span::styled(
                " ⚠ Confirm ",
                Style::default()
                    .fg(t.warning_fg)
                    .add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(t.overlay_border_fg))
            .style(Style::default().fg(t.overlay_fg).bg(t.overlay_bg));

        let yes_style = if dialog.selected == ConfirmChoice::Yes {
            Style::default()
                .fg(t.highlight_text_fg)
                .bg(t.success_fg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(t.disabled_fg)
        };

        let no_style = if dialog.selected == ConfirmChoice::No {
            Style::default()
                .fg(t.highlight_text_fg)
                .bg(t.error_fg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(t.disabled_fg)
        };

        let mut lines: Vec<Line> = vec![
            Line::from(""),
            Line::from(Span::styled(
                &dialog.message,
                Style::default().fg(t.fg).add_modifier(Modifier::BOLD),
            )),
        ];

        if let Some(ref details) = dialog.details {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                details,
                Style::default().fg(t.fg_secondary),
            )));
        }

        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(" ◀ ", yes_style),
            Span::styled(" Yes ", yes_style),
            Span::styled("    ", Style::default()),
            Span::styled(" No ", no_style),
            Span::styled(" ▶ ", no_style),
        ]));
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "  \u{2190}/\u{2192}/Tab  Enter:confirm  Esc:cancel",
            Style::default().fg(t.fg_secondary),
        )));

        let paragraph = Paragraph::new(lines)
            .block(block)
            .alignment(ratatui::layout::Alignment::Center)
            .wrap(Wrap { trim: true });

        frame.render_widget(paragraph, dialog_area);
    }
}

/// 截断字符串到指定显示宽度（宽度感知，使用 unicode-width）
fn truncate_to_width(s: &str, max_width: usize) -> String {
    use unicode_width::UnicodeWidthChar;
    let mut width = 0;
    let mut result = String::new();

    for c in s.chars() {
        let char_width = c.width().unwrap_or(1);
        if width + char_width > max_width {
            result.push_str("...");
            break;
        }
        result.push(c);
        width += char_width;
    }

    result
}

/// 渲染命令面板覆盖层（VS Code / lazygit 风格）
fn render_command_palette(frame: &mut Frame, app: &App, area: Rect) {
    let t = &app.ui.theme;

    // 计算面板尺寸：宽度 60%，高度自适应（最多显示 12 条结果）
    let palette_w = (area.width * 60 / 100).clamp(40, 80);
    let max_results = 12u16;
    let palette_h = (u16::try_from(app.overlays.palette_results.len()).unwrap_or(u16::MAX) + 3)
        .min(max_results + 3)
        .max(5);

    let palette_x = (area.width - palette_w) / 2;
    let palette_y = area.height / 4;
    let palette_area = Rect::new(palette_x, palette_y, palette_w, palette_h);

    // 清除背景
    frame.render_widget(Clear, palette_area);

    // 构建内容
    let mut lines: Vec<Line> = Vec::new();

    // 搜索输入行
    let input_line = Line::from(vec![
        Span::styled("  🔍 ", Style::default().fg(t.icon_fg)),
        Span::styled(&app.overlays.palette_query, Style::default().fg(t.input_fg)),
        Span::styled("█", Style::default().fg(t.highlight_fg)),
    ]);
    lines.push(input_line);
    lines.push(Line::from(Span::styled(
        format!("  {}", "─".repeat((palette_w as usize).saturating_sub(4))),
        Style::default().fg(t.separator_fg),
    )));

    // 结果列表（支持 category 分组和 keybinding 显示）
    let mut last_category = String::new();
    for (i, cmd) in app.overlays.palette_results.iter().enumerate() {
        let is_selected = i == app.overlays.palette_cursor;
        let prefix = if is_selected {
            t.selected_indicator()
        } else {
            t.unselected_indicator()
        };
        let style = if is_selected {
            t.selected_item_style()
        } else {
            t.item_style()
        };

        // 获取命令详情
        let cmd_name = cmd.trim_start_matches(':');
        let cmd_def = app.ui.commands.commands.get(cmd_name);
        let desc = cmd_def.map_or("", |c| c.description.as_str());
        let category = cmd_def.map_or("General", |c| c.category.as_str());

        // 显示 category 分组标题（opencode 风格）
        if category != last_category && !is_selected {
            lines.push(Line::from(Span::styled(
                format!("  {category}"),
                Style::default()
                    .fg(t.fg_secondary)
                    .add_modifier(Modifier::BOLD),
            )));
            last_category = category.to_string();
        }

        // 构建行内容：prefix + cmd + desc + footer_hint
        let footer = cmd_def.and_then(|c| c.footer_hint());

        // 填满整行以显示选中背景
        let padded_line = if is_selected {
            let content_len = prefix.len() + cmd.len() + 2 + desc.len() + 2;
            let footer_len = footer.as_ref().map_or(0, |f| f.len() + 2);
            let padding = (palette_w as usize)
                .saturating_sub(content_len + footer_len)
                .saturating_sub(2);
            let mut selected_spans = vec![
                Span::styled(format!("{prefix}{cmd}"), style),
                Span::styled(
                    format!("  {desc}"),
                    Style::default().fg(t.fg_secondary).bg(t.highlight_bg),
                ),
            ];
            if let Some(ref footer_text) = footer {
                selected_spans.push(Span::styled(
                    format!("  {footer_text}"),
                    Style::default()
                        .fg(t.highlight_fg)
                        .bg(t.highlight_bg)
                        .add_modifier(Modifier::BOLD),
                ));
            }
            selected_spans.push(Span::styled(
                " ".repeat(padding),
                Style::default().bg(t.highlight_bg),
            ));
            Line::from(selected_spans)
        } else {
            let mut spans = vec![
                Span::styled(format!("{prefix}{cmd}"), style),
                Span::styled(format!("  {desc}"), Style::default().fg(t.fg_secondary)),
            ];
            if let Some(ref footer_text) = footer {
                spans.push(Span::styled(
                    format!("  {footer_text}"),
                    Style::default()
                        .fg(t.highlight_fg)
                        .add_modifier(Modifier::BOLD),
                ));
            }
            Line::from(spans)
        };
        lines.push(padded_line);
    }

    if app.overlays.palette_results.is_empty() {
        lines.push(Line::from(Span::styled(
            "  No matching commands",
            Style::default().fg(t.disabled_fg),
        )));
    }

    let block = Block::default()
        .title(Span::styled(
            " Command Palette ",
            Style::default().fg(t.title_fg).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(t.border_active_fg))
        .style(Style::default().fg(t.overlay_fg).bg(t.overlay_bg));

    let paragraph = Paragraph::new(lines).block(block);
    frame.render_widget(paragraph, palette_area);
}

/// 渲染 Clarify 对话框（参考 hermes-agent 的 clarify 状态机）
fn render_clarify_dialog(
    frame: &mut Frame,
    app: &App,
    area: Rect,
    state: &crate::app::state::ClarifyState,
) {
    let t = &app.ui.theme;
    frame.render_widget(Clear, area);

    let dialog_area = centered_rect(60, 40, area);

    let block = Block::default()
        .title(Span::styled(
            " \u{2753} Clarify ",
            Style::default()
                .fg(t.warning_fg)
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(t.overlay_border_fg))
        .style(Style::default().fg(t.overlay_fg).bg(t.overlay_bg));

    let inner = block.inner(dialog_area);
    frame.render_widget(block, dialog_area);

    let mut lines: Vec<Line> = Vec::new();

    // 问题
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        &state.question,
        Style::default().fg(t.fg).add_modifier(Modifier::BOLD),
    )));

    // 选项
    lines.push(Line::from(""));
    for (i, choice) in state.choices.iter().enumerate() {
        let is_selected = i == state.selected;
        let style = if is_selected {
            t.selected_item_style()
        } else {
            t.item_style()
        };
        let prefix = if is_selected {
            t.selected_indicator()
        } else {
            t.unselected_indicator()
        };
        lines.push(Line::from(vec![
            Span::styled(prefix, style),
            Span::styled(choice.clone(), style),
        ]));
    }

    // "Other" 选项
    let is_other_selected = state.selected == state.choices.len();
    let other_style = if is_other_selected {
        t.selected_item_style()
    } else {
        t.item_style()
    };
    let other_prefix = if is_other_selected {
        t.selected_indicator()
    } else {
        t.unselected_indicator()
    };
    lines.push(Line::from(vec![
        Span::styled(other_prefix, other_style),
        Span::styled("Other (custom input)", other_style),
    ]));

    // 自由输入模式
    if state.freetext {
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::styled("> ", Style::default().fg(t.highlight_fg)),
            Span::styled(&state.freetext_input, Style::default().fg(t.input_fg)),
            Span::styled("\u{2588}", Style::default().fg(t.highlight_fg)),
        ]));
    }

    // 底部提示
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "  {2191}{2193}: navigate  Enter: select  Esc: cancel",
        Style::default().fg(t.fg_secondary),
    )));

    let paragraph = Paragraph::new(lines)
        .style(Style::default().fg(t.overlay_fg).bg(t.overlay_bg))
        .wrap(Wrap { trim: false });
    frame.render_widget(paragraph, inner);
}

/// 渲染 Approval 对话框（参考 hermes-agent 的 approval 状态机）
fn render_approval_dialog(
    frame: &mut Frame,
    app: &App,
    area: Rect,
    state: &crate::app::state::ApprovalState,
) {
    let t = &app.ui.theme;
    frame.render_widget(Clear, area);

    let dialog_area = centered_rect(60, 30, area);

    let block = Block::default()
        .title(Span::styled(
            " \u{26a0} Approval Required ",
            Style::default().fg(t.error_fg).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(t.error_fg))
        .style(Style::default().fg(t.overlay_fg).bg(t.overlay_bg));

    let inner = block.inner(dialog_area);
    frame.render_widget(block, dialog_area);

    let mut lines: Vec<Line> = Vec::new();

    // 命令信息
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        &state.description,
        Style::default().fg(t.fg).add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(Span::styled(
        format!("Command: {}", state.command),
        Style::default().fg(t.fg_secondary),
    )));

    // 选项
    lines.push(Line::from(""));
    for (i, choice) in state.choices.iter().enumerate() {
        let is_selected = i == state.selected;
        let style = if is_selected {
            match choice.as_str() {
                "approve" => Style::default()
                    .fg(t.highlight_text_fg)
                    .bg(t.success_fg)
                    .add_modifier(Modifier::BOLD),
                "deny" => Style::default()
                    .fg(t.highlight_text_fg)
                    .bg(t.error_fg)
                    .add_modifier(Modifier::BOLD),
                _ => t.selected_item_style(),
            }
        } else {
            t.item_style()
        };
        let prefix = if is_selected {
            t.selected_indicator()
        } else {
            t.unselected_indicator()
        };
        lines.push(Line::from(vec![
            Span::styled(prefix, style),
            Span::styled(choice.clone(), style),
        ]));
    }

    // 底部提示
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "  Tab/Enter: select  Esc: cancel",
        Style::default().fg(t.fg_secondary),
    )));

    let paragraph = Paragraph::new(lines)
        .style(Style::default().fg(t.overlay_fg).bg(t.overlay_bg))
        .wrap(Wrap { trim: false });
    frame.render_widget(paragraph, inner);
}

/// 渲染 Model Picker 对话框（参考 opencode 的 DialogModel）
fn render_model_picker_dialog(
    frame: &mut Frame,
    app: &App,
    area: Rect,
    state: &crate::app::state::ModelPickerState,
) {
    let t = &app.ui.theme;
    frame.render_widget(Clear, area);

    let dialog_area = centered_rect(60, 50, area);

    let block = Block::default()
        .title(Span::styled(
            " \u{1f916} Model Picker ",
            Style::default().fg(t.info_fg).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(t.border_active_fg))
        .style(Style::default().fg(t.overlay_fg).bg(t.overlay_bg));

    let inner = block.inner(dialog_area);
    frame.render_widget(block, dialog_area);

    let mut lines: Vec<Line> = Vec::new();

    // 搜索输入
    lines.push(Line::from(vec![
        Span::styled("  \u{1f50d} ", Style::default().fg(t.icon_fg)),
        Span::styled(&state.search_query, Style::default().fg(t.input_fg)),
        Span::styled("\u{2588}", Style::default().fg(t.highlight_fg)),
    ]));
    lines.push(Line::from(Span::styled(
        format!("  {}", "\u{2500}".repeat(40)),
        Style::default().fg(t.separator_fg),
    )));

    // 模型列表
    let max_display = 10;
    for (display_idx, &model_idx) in state.filtered_indices.iter().take(max_display).enumerate() {
        let is_selected = display_idx == state.selected;
        let model = state.models.get(model_idx).map_or("", |m| m.as_str());
        let style = if is_selected {
            t.selected_item_style()
        } else {
            t.item_style()
        };
        let prefix = if is_selected {
            t.selected_indicator()
        } else {
            t.unselected_indicator()
        };

        // 高亮当前模型
        let is_current = model == app.system.current_model;
        let model_style = if is_current {
            Style::default()
                .fg(t.success_fg)
                .add_modifier(Modifier::BOLD)
        } else {
            style
        };

        lines.push(Line::from(vec![
            Span::styled(prefix, style),
            Span::styled(model, model_style),
            if is_current {
                Span::styled(" (current)", Style::default().fg(t.fg_secondary))
            } else {
                Span::raw("")
            },
        ]));
    }

    if state.filtered_indices.is_empty() {
        lines.push(Line::from(Span::styled(
            "  No matching models",
            Style::default().fg(t.disabled_fg),
        )));
    }

    // 底部提示
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "  {2191}{2193}: navigate  Enter: select  Esc: cancel",
        Style::default().fg(t.fg_secondary),
    )));

    let paragraph = Paragraph::new(lines)
        .style(Style::default().fg(t.overlay_fg).bg(t.overlay_bg))
        .wrap(Wrap { trim: false });
    frame.render_widget(paragraph, inner);
}

/// 渲染 Settings 面板（TUI 设置，无需手动编辑 JSON）
fn render_settings_panel(
    frame: &mut Frame,
    app: &App,
    area: Rect,
    state: &crate::app::state::SettingsState,
) {
    let t = &app.ui.theme;
    frame.render_widget(Clear, area);

    let dialog_area = centered_rect(60, 70, area);

    let block = Block::default()
        .title(Span::styled(
            " \u{2699} Settings ",
            Style::default().fg(t.title_fg).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(t.border_active_fg))
        .style(Style::default().fg(t.overlay_fg).bg(t.overlay_bg));

    let inner = block.inner(dialog_area);
    frame.render_widget(block, dialog_area);

    let mut lines: Vec<Line> = Vec::new();

    // 标题
    lines.push(Line::from(Span::styled(
        "  Use ↑↓ to navigate, ←→ or Enter to change, Esc to close",
        Style::default().fg(t.fg_secondary),
    )));
    lines.push(Line::from(""));

    // 设置项
    for (i, item) in state.items.iter().enumerate() {
        let is_selected = i == state.selected;
        let prefix = if is_selected {
            t.selected_indicator()
        } else {
            t.unselected_indicator()
        };

        let name_style = if is_selected {
            Style::default()
                .fg(t.highlight_text_fg)
                .bg(t.highlight_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(t.fg).add_modifier(Modifier::BOLD)
        };

        let value_str = match &item.value {
            crate::app::state::SettingValue::Bool(v) => {
                if *v {
                    "✓ ON".to_string()
                } else {
                    "✗ OFF".to_string()
                }
            }
            crate::app::state::SettingValue::Enum(options, idx) => {
                options.get(*idx).cloned().unwrap_or_default()
            }
            crate::app::state::SettingValue::String(s) => s.clone(),
            crate::app::state::SettingValue::Number(n) => n.to_string(),
        };

        let value_style = match &item.value {
            crate::app::state::SettingValue::Bool(true) => Style::default()
                .fg(t.success_fg)
                .add_modifier(Modifier::BOLD),
            crate::app::state::SettingValue::Bool(false) => Style::default().fg(t.disabled_fg),
            _ => Style::default().fg(t.info_fg),
        };

        // 填满整行以显示选中背景
        let name_width = 20;
        let desc_width = 30;
        let value_width = 15;
        let padding =
            (dialog_area.width as usize).saturating_sub(name_width + desc_width + value_width + 6);

        let line = if is_selected {
            Line::from(vec![
                Span::styled(
                    format!("{prefix}{:<width$}", item.name, width = name_width),
                    name_style,
                ),
                Span::styled(
                    format!("{:<width$}", item.description, width = desc_width),
                    Style::default().fg(t.fg_secondary).bg(t.highlight_bg),
                ),
                Span::styled(
                    format!("{:>width$}", value_str, width = value_width),
                    value_style,
                ),
                Span::styled(" ".repeat(padding), Style::default().bg(t.highlight_bg)),
            ])
        } else {
            Line::from(vec![
                Span::styled(
                    format!("{prefix}{:<width$}", item.name, width = name_width),
                    name_style,
                ),
                Span::styled(
                    format!("{:<width$}", item.description, width = desc_width),
                    Style::default().fg(t.fg_secondary),
                ),
                Span::styled(
                    format!("{:>width$}", value_str, width = value_width),
                    value_style,
                ),
            ])
        };
        lines.push(line);
    }

    // 底部提示
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "  ↑↓: navigate  ←→/Enter: toggle  Esc: close",
        Style::default().fg(t.fg_secondary),
    )));

    let paragraph = Paragraph::new(lines)
        .style(Style::default().fg(t.overlay_fg).bg(t.overlay_bg))
        .wrap(Wrap { trim: false });
    frame.render_widget(paragraph, inner);
}

/// Create a centered rectangle
fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup_layout[1])[1]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::MessageRole;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn test_render_basic() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::new();

        terminal
            .draw(|frame| {
                render(frame, &mut app);
            })
            .unwrap();
    }

    #[test]
    fn test_render_chat_panel() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::new();
        app.add_message(MessageRole::User, "Hello".to_string());
        app.add_message(MessageRole::Assistant, "Hi there!".to_string());

        terminal
            .draw(|frame| {
                render(frame, &mut app);
            })
            .unwrap();
    }

    #[test]
    fn test_render_tools_panel() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::new();
        app.layout_state.inner.set_panel(Panel::Tools);

        terminal
            .draw(|frame| {
                render(frame, &mut app);
            })
            .unwrap();
    }

    #[test]
    fn test_render_memory_panel() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::new();
        app.layout_state.inner.set_panel(Panel::Memory);

        terminal
            .draw(|frame| {
                render(frame, &mut app);
            })
            .unwrap();
    }

    #[test]
    fn test_render_with_sidebar_hidden() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::new();
        app.layout_state.inner.toggle_sidebar();

        terminal
            .draw(|frame| {
                render(frame, &mut app);
            })
            .unwrap();
    }

    #[test]
    fn test_centered_rect() {
        let area = Rect::new(0, 0, 100, 100);
        let centered = centered_rect(50, 50, area);
        assert_eq!(centered.width, 50);
        assert_eq!(centered.height, 50);
    }

    #[test]
    fn test_context_usage_bar_has_fixed_width() {
        assert_eq!(
            format_context_usage_bar(0.0, 10),
            "\u{2591}\u{2591}\u{2591}\u{2591}\u{2591}\u{2591}\u{2591}\u{2591}\u{2591}\u{2591} 0%"
        );
        assert_eq!(
            format_context_usage_bar(0.5, 10),
            "\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2591}\u{2591}\u{2591}\u{2591}\u{2591} 50%"
        );
        assert_eq!(
            format_context_usage_bar(1.2, 10),
            "\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588} 120%"
        );
    }
}
