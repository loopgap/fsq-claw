#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]
//! TUI multi-panel layout with lazygit-style split panes

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::sidebar::Sidebar;
use crate::theme::TuiTheme;

/// Available panels in the TUI
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    /// Chat panel - main conversation
    Chat,
    /// Tools panel - available tools
    Tools,
    /// Memory panel - memory entries
    Memory,
    /// Logs panel - system logs
    Logs,
    /// Files panel - file tree navigator
    Files,
}

impl Panel {
    /// Get the display name of the panel
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Panel::Chat => "Chat",
            Panel::Tools => "Tools",
            Panel::Memory => "Memory",
            Panel::Logs => "Logs",
            Panel::Files => "Files",
        }
    }

    /// Get panel icon for tab display
    #[must_use]
    pub fn icon(&self) -> &str {
        match self {
            Panel::Chat => ">_",
            Panel::Tools => "+x",
            Panel::Memory => "[]",
            Panel::Logs => "::",
            Panel::Files => "+-",
        }
    }

    /// Get all available panels
    #[must_use]
    pub fn all() -> &'static [Panel] {
        &[
            Panel::Chat,
            Panel::Tools,
            Panel::Memory,
            Panel::Logs,
            Panel::Files,
        ]
    }

    /// Get the next panel in cycle order
    #[must_use]
    pub fn next(&self) -> Panel {
        match self {
            Panel::Chat => Panel::Tools,
            Panel::Tools => Panel::Memory,
            Panel::Memory => Panel::Logs,
            Panel::Logs => Panel::Files,
            Panel::Files => Panel::Chat,
        }
    }

    /// Get the previous panel in cycle order
    #[must_use]
    pub fn prev(&self) -> Panel {
        match self {
            Panel::Chat => Panel::Files,
            Panel::Tools => Panel::Chat,
            Panel::Memory => Panel::Tools,
            Panel::Logs => Panel::Memory,
            Panel::Files => Panel::Logs,
        }
    }

    /// Get panel index (0-based)
    #[must_use]
    pub fn index(&self) -> usize {
        match self {
            Panel::Chat => 0,
            Panel::Tools => 1,
            Panel::Memory => 2,
            Panel::Logs => 3,
            Panel::Files => 4,
        }
    }

    /// Get panel by index
    #[must_use]
    pub fn from_index(idx: usize) -> Panel {
        match idx {
            0 => Panel::Chat,
            1 => Panel::Tools,
            2 => Panel::Memory,
            3 => Panel::Logs,
            _ => Panel::Files,
        }
    }
}

/// Split pane mode (lazygit/k9s inspired)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitMode {
    /// Single panel takes full space
    Single,
    /// Left-right vertical split
    Vertical,
    /// Top-bottom horizontal split
    Horizontal,
    /// Grid: 2x2 layout showing all panels
    Grid,
}

impl SplitMode {
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            SplitMode::Single => "Single",
            SplitMode::Vertical => "V-Split",
            SplitMode::Horizontal => "H-Split",
            SplitMode::Grid => "Grid",
        }
    }

    /// Cycle to next split mode
    #[must_use]
    pub fn next(&self) -> SplitMode {
        match self {
            SplitMode::Single => SplitMode::Vertical,
            SplitMode::Vertical => SplitMode::Horizontal,
            SplitMode::Horizontal => SplitMode::Grid,
            SplitMode::Grid => SplitMode::Single,
        }
    }
}

/// Layout configuration for panels
#[derive(Debug, Clone)]
pub struct PanelLayout {
    /// Whether sidebar is visible
    pub sidebar_visible: bool,
    /// Sidebar width percentage (0-100)
    pub sidebar_width: u16,
    /// Header height in lines
    pub header_height: u16,
    /// Status bar height in lines
    pub status_height: u16,
    /// Current split mode
    pub split_mode: SplitMode,
    /// Secondary panel in split mode (the one not focused)
    pub secondary_panel: Panel,
    /// Split ratio (primary/total, 10-90)
    pub split_ratio: u16,
}

impl Default for PanelLayout {
    fn default() -> Self {
        Self {
            sidebar_visible: true,
            sidebar_width: 20,
            header_height: 3,
            status_height: 1,
            split_mode: SplitMode::Single,
            secondary_panel: Panel::Tools,
            split_ratio: 60,
        }
    }
}

/// Multi-panel layout manager
#[derive(Debug, Clone)]
pub struct MultiPanelLayout {
    pub active_panel: Panel,

    pub config: PanelLayout,

    pub width: u16,

    pub height: u16,

    pub sidebar: Sidebar,
}

impl MultiPanelLayout {
    /// Create a new multi-panel layout
    #[must_use]
    pub fn new() -> Self {
        Self {
            active_panel: Panel::Chat,
            config: PanelLayout::default(),
            width: 80,
            height: 24,
            sidebar: Sidebar::new(),
        }
    }

    /// Switch to the next panel
    pub fn switch_panel(&mut self) {
        self.active_panel = self.active_panel.next();
    }

    /// Switch to the previous panel
    pub fn switch_panel_prev(&mut self) {
        self.active_panel = self.active_panel.prev();
    }

    /// Switch to a specific panel
    pub fn set_panel(&mut self, panel: Panel) {
        self.active_panel = panel;
    }

    /// Toggle sidebar visibility
    pub fn toggle_sidebar(&mut self) {
        self.config.sidebar_visible = !self.config.sidebar_visible;
    }

    /// Cycle split mode (lazygit `s` key)
    pub fn cycle_split_mode(&mut self) {
        self.config.split_mode = self.config.split_mode.next();
    }

    /// Swap primary and secondary panels in split mode
    pub fn swap_split_panels(&mut self) {
        if self.config.split_mode != SplitMode::Single {
            std::mem::swap(&mut self.active_panel, &mut self.config.secondary_panel);
        }
    }

    /// Adjust split ratio (like tmux Ctrl+A then +/-)
    pub fn adjust_split_ratio(&mut self, delta: i16) {
        let new_ratio = self.config.split_ratio as i16 + delta;
        self.config.split_ratio = new_ratio.clamp(20, 80) as u16;
    }

    /// Focus a specific panel by number (1-4), or swap to secondary in split
    pub fn focus_panel(&mut self, idx: usize) {
        let panel = Panel::from_index(idx);
        if self.config.split_mode != SplitMode::Single && panel == self.active_panel {
            // If already focused, swap panels
            self.swap_split_panels();
        } else if self.config.split_mode != SplitMode::Single {
            self.config.secondary_panel = self.active_panel;
            self.active_panel = panel;
        } else {
            self.active_panel = panel;
        }
    }

    /// Resize the layout
    pub fn resize(&mut self, width: u16, height: u16) {
        self.width = width;
        self.height = height;
    }

    /// Calculate the main layout areas
    #[must_use]
    pub fn calculate_areas(&self) -> LayoutAreas {
        // Main vertical split: header + content + status
        let vertical = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(self.config.header_height),
                Constraint::Min(1),
                Constraint::Length(self.config.status_height),
            ])
            .split(Rect::new(0, 0, self.width, self.height));

        let header_area = vertical[0];
        let content_area = vertical[1];
        let status_area = vertical[2];

        // Horizontal split for content: sidebar + main
        let main_area = if self.config.sidebar_visible {
            let horizontal = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Percentage(self.config.sidebar_width),
                    Constraint::Percentage(100 - self.config.sidebar_width),
                ])
                .split(content_area);

            horizontal[1]
        } else {
            content_area
        };

        // Split pane calculation
        let (primary_area, secondary_area) = match self.config.split_mode {
            SplitMode::Single => (main_area, None),
            SplitMode::Vertical => {
                let areas = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([
                        Constraint::Percentage(self.config.split_ratio),
                        Constraint::Percentage(100 - self.config.split_ratio),
                    ])
                    .split(main_area);
                (areas[0], Some(areas[1]))
            }
            SplitMode::Horizontal => {
                let areas = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Percentage(self.config.split_ratio),
                        Constraint::Percentage(100 - self.config.split_ratio),
                    ])
                    .split(main_area);
                (areas[0], Some(areas[1]))
            }
            SplitMode::Grid => {
                let rows = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
                    .split(main_area);
                let _top_cols = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
                    .split(rows[0]);
                let _bottom_cols = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
                    .split(rows[1]);
                // In grid mode, primary is top-left, secondary is top-right
                // We return the whole grid and let the render function handle it
                (main_area, None)
            }
        };

        LayoutAreas {
            header: header_area,
            sidebar: if self.config.sidebar_visible {
                let horizontal = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([
                        Constraint::Percentage(self.config.sidebar_width),
                        Constraint::Percentage(100 - self.config.sidebar_width),
                    ])
                    .split(content_area);
                Some(horizontal[0])
            } else {
                None
            },
            main: primary_area,
            secondary: secondary_area,
            status: status_area,
        }
    }

    /// Get grid areas for Grid split mode (3+2 layout for 5 panels)
    #[must_use]
    pub fn calculate_grid_areas(&self) -> Option<[Rect; 5]> {
        if self.config.split_mode != SplitMode::Grid {
            return None;
        }

        let vertical = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(self.config.header_height),
                Constraint::Min(1),
                Constraint::Length(self.config.status_height),
            ])
            .split(Rect::new(0, 0, self.width, self.height));

        let content_area = vertical[1];

        let main_area = if self.config.sidebar_visible {
            let horizontal = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Percentage(self.config.sidebar_width),
                    Constraint::Percentage(100 - self.config.sidebar_width),
                ])
                .split(content_area);
            horizontal[1]
        } else {
            content_area
        };

        // 3 rows: top row (3 panels), middle row (2 panels), or 2 rows with 3+2
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(main_area);

        // Top row: 3 panels (Chat, Tools, Memory)
        let top = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(34),
                Constraint::Percentage(33),
                Constraint::Percentage(33),
            ])
            .split(rows[0]);

        // Bottom row: 2 panels (Logs, Files) centered
        let bottom = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(34),
                Constraint::Percentage(33),
                Constraint::Percentage(33),
            ])
            .split(rows[1]);

        Some([top[0], top[1], top[2], bottom[0], bottom[1]])
    }

    /// Render the layout structure (tabs, borders, status)
    pub fn render(&self, frame: &mut Frame, theme: &TuiTheme) {
        let areas = self.calculate_areas();

        self.render_header(frame, areas.header, theme);

        if let Some(sidebar_area) = areas.sidebar {
            self.sidebar.render(frame, sidebar_area, theme);
        }

        // Render panel borders with active highlight
        self.render_panel_border(frame, areas.main, self.active_panel, true, theme);
        if let Some(secondary_area) = areas.secondary {
            self.render_panel_border(
                frame,
                secondary_area,
                self.config.secondary_panel,
                false,
                theme,
            );
        }

        self.render_status_bar(frame, areas.status, theme);
    }

    fn render_header(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let mut spans = vec![
            Span::styled(
                " \u{2618} Claw ",
                Style::default()
                    .fg(theme.title_fg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" {} ", self.config.split_mode.name()),
                Style::default()
                    .fg(theme.highlight_text_fg)
                    .bg(theme.info_fg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
        ];

        // Panel tabs with numbered shortcuts
        for panel in Panel::all() {
            let is_active = *panel == self.active_panel;
            let is_secondary = self.config.split_mode != SplitMode::Single
                && *panel == self.config.secondary_panel;

            let style = if is_active {
                Style::default()
                    .fg(theme.highlight_text_fg)
                    .bg(theme.highlight_fg)
                    .add_modifier(Modifier::BOLD)
            } else if is_secondary {
                Style::default()
                    .fg(theme.highlight_text_fg)
                    .bg(theme.fg_secondary)
            } else {
                Style::default().fg(theme.disabled_fg)
            };

            let num = panel.index() + 1;
            spans.push(Span::styled(format!(" {num}{} ", panel.name()), style));
        }

        // Split mode hints
        if self.config.split_mode != SplitMode::Single {
            spans.push(Span::styled(
                " \u{2502} ",
                Style::default().fg(theme.separator_fg),
            ));
            spans.push(Span::styled(
                "s:cycle x:swap +/-:resize",
                Style::default().fg(theme.fg_secondary),
            ));
        }

        let header = Paragraph::new(Line::from(spans)).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme.separator_fg))
                .title(Span::styled(
                    " Navigation ",
                    Style::default().fg(theme.fg_secondary),
                )),
        );

        frame.render_widget(header, area);
    }

    fn render_panel_border(
        &self,
        frame: &mut Frame,
        area: Rect,
        panel: Panel,
        is_active: bool,
        theme: &TuiTheme,
    ) {
        let border_style = if is_active {
            theme.active_panel_border()
        } else {
            theme.inactive_panel_border()
        };

        let title_style = if is_active {
            theme.active_panel_title()
        } else {
            theme.inactive_panel_title()
        };

        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(border_style)
            .title(Span::styled(
                format!(" {} {} ", panel.icon(), panel.name()),
                title_style,
            ));
        frame.render_widget(block, area);
    }

    /// Render the status bar
    fn render_status_bar(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let sidebar_status = if self.config.sidebar_visible {
            "\u{25a3} ON"
        } else {
            "\u{25a2} OFF"
        };

        let split_info = if self.config.split_mode == SplitMode::Single {
            String::new()
        } else {
            format!(
                " \u{2502} {} {}/{} ",
                self.config.split_mode.name(),
                self.active_panel.name(),
                self.config.secondary_panel.name(),
            )
        };

        let status = Paragraph::new(Line::from(vec![
            Span::styled(
                format!(" {} ", self.active_panel.name()),
                Style::default()
                    .fg(theme.highlight_text_fg)
                    .bg(theme.highlight_fg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" \u{2502} {sidebar_status} "),
                Style::default().fg(theme.fg_secondary),
            ),
            Span::styled(
                format!(" \u{2502} {}x{} ", self.width, self.height),
                Style::default().fg(theme.fg_secondary),
            ),
            Span::styled(" \u{2502} ", Style::default().fg(theme.separator_fg)),
            Span::styled(
                "1-4",
                Style::default()
                    .fg(theme.highlight_fg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(":focus ", Style::default().fg(theme.fg_secondary)),
            Span::styled(
                "s",
                Style::default()
                    .fg(theme.highlight_fg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(":split ", Style::default().fg(theme.fg_secondary)),
            Span::styled(
                "Tab",
                Style::default()
                    .fg(theme.highlight_fg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(":next ", Style::default().fg(theme.fg_secondary)),
            Span::styled(
                "?",
                Style::default()
                    .fg(theme.highlight_fg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(":help", Style::default().fg(theme.fg_secondary)),
            Span::styled(split_info, Style::default().fg(theme.fg_secondary)),
        ]))
        .style(
            Style::default()
                .fg(theme.fg_secondary)
                .bg(theme.statusbar_bg),
        );

        frame.render_widget(status, area);
    }
}

impl Default for MultiPanelLayout {
    fn default() -> Self {
        Self::new()
    }
}

/// Calculated layout areas
#[derive(Debug, Clone)]
pub struct LayoutAreas {
    /// Header area
    pub header: Rect,
    /// Sidebar area (None if hidden)
    pub sidebar: Option<Rect>,
    /// Main content area (primary panel)
    pub main: Rect,
    /// Secondary panel area (None in Single mode)
    pub secondary: Option<Rect>,
    /// Status bar area
    pub status: Rect,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_panel_name() {
        assert_eq!(Panel::Chat.name(), "Chat");
        assert_eq!(Panel::Tools.name(), "Tools");
        assert_eq!(Panel::Memory.name(), "Memory");
        assert_eq!(Panel::Logs.name(), "Logs");
    }

    #[test]
    fn test_panel_icon() {
        assert!(!Panel::Chat.icon().is_empty());
        assert!(!Panel::Tools.icon().is_empty());
    }

    #[test]
    fn test_panel_all() {
        let panels = Panel::all();
        assert_eq!(panels.len(), 5);
        assert_eq!(panels[0], Panel::Chat);
        assert_eq!(panels[3], Panel::Logs);
        assert_eq!(panels[4], Panel::Files);
    }

    #[test]
    fn test_panel_icons_are_terminal_safe_ascii() {
        for panel in Panel::all() {
            assert!(panel.icon().is_ascii());
            assert!(!panel.icon().is_empty());
        }
    }

    #[test]
    fn test_panel_next_cycle() {
        assert_eq!(Panel::Chat.next(), Panel::Tools);
        assert_eq!(Panel::Tools.next(), Panel::Memory);
        assert_eq!(Panel::Memory.next(), Panel::Logs);
        assert_eq!(Panel::Logs.next(), Panel::Files);
        assert_eq!(Panel::Files.next(), Panel::Chat);
    }

    #[test]
    fn test_panel_prev_cycle() {
        assert_eq!(Panel::Chat.prev(), Panel::Files);
        assert_eq!(Panel::Files.prev(), Panel::Logs);
        assert_eq!(Panel::Logs.prev(), Panel::Memory);
    }

    #[test]
    fn test_panel_index() {
        assert_eq!(Panel::Chat.index(), 0);
        assert_eq!(Panel::Tools.index(), 1);
        assert_eq!(Panel::Memory.index(), 2);
        assert_eq!(Panel::Logs.index(), 3);
        assert_eq!(Panel::from_index(0), Panel::Chat);
        assert_eq!(Panel::from_index(3), Panel::Logs);
    }

    #[test]
    fn test_split_mode_cycle() {
        assert_eq!(SplitMode::Single.next(), SplitMode::Vertical);
        assert_eq!(SplitMode::Vertical.next(), SplitMode::Horizontal);
        assert_eq!(SplitMode::Horizontal.next(), SplitMode::Grid);
        assert_eq!(SplitMode::Grid.next(), SplitMode::Single);
    }

    #[test]
    fn test_multi_panel_layout_new() {
        let layout = MultiPanelLayout::new();
        assert_eq!(layout.active_panel, Panel::Chat);
        assert_eq!(layout.config.split_mode, SplitMode::Single);
        assert_eq!(layout.config.split_ratio, 60);
    }

    #[test]
    fn test_cycle_split_mode() {
        let mut layout = MultiPanelLayout::new();
        assert_eq!(layout.config.split_mode, SplitMode::Single);

        layout.cycle_split_mode();
        assert_eq!(layout.config.split_mode, SplitMode::Vertical);

        layout.cycle_split_mode();
        assert_eq!(layout.config.split_mode, SplitMode::Horizontal);

        layout.cycle_split_mode();
        assert_eq!(layout.config.split_mode, SplitMode::Grid);
    }

    #[test]
    fn test_swap_split_panels() {
        let mut layout = MultiPanelLayout::new();
        layout.config.split_mode = SplitMode::Vertical;
        layout.config.secondary_panel = Panel::Tools;
        layout.active_panel = Panel::Chat;

        layout.swap_split_panels();
        assert_eq!(layout.active_panel, Panel::Tools);
        assert_eq!(layout.config.secondary_panel, Panel::Chat);
    }

    #[test]
    fn test_adjust_split_ratio() {
        let mut layout = MultiPanelLayout::new();
        assert_eq!(layout.config.split_ratio, 60);

        layout.adjust_split_ratio(10);
        assert_eq!(layout.config.split_ratio, 70);

        layout.adjust_split_ratio(-50);
        assert_eq!(layout.config.split_ratio, 20);

        layout.adjust_split_ratio(100);
        assert_eq!(layout.config.split_ratio, 80);
    }

    #[test]
    fn test_focus_panel() {
        let mut layout = MultiPanelLayout::new();
        layout.config.split_mode = SplitMode::Vertical;
        layout.config.secondary_panel = Panel::Tools;

        layout.focus_panel(2); // Memory
        assert_eq!(layout.active_panel, Panel::Memory);
        assert_eq!(layout.config.secondary_panel, Panel::Chat);
    }

    #[test]
    fn test_calculate_areas_single() {
        let layout = MultiPanelLayout::new();
        let areas = layout.calculate_areas();
        assert!(areas.secondary.is_none());
        assert_eq!(areas.header.height, 3);
        assert_eq!(areas.status.height, 1);
    }

    #[test]
    fn test_calculate_areas_vertical_split() {
        let mut layout = MultiPanelLayout::new();
        layout.config.split_mode = SplitMode::Vertical;
        let areas = layout.calculate_areas();
        assert!(areas.secondary.is_some());
        // Primary + secondary should fill the main area
        let main_w = areas.main.width + areas.secondary.unwrap().width;
        assert!(main_w > 0);
    }

    #[test]
    fn test_calculate_areas_horizontal_split() {
        let mut layout = MultiPanelLayout::new();
        layout.config.split_mode = SplitMode::Horizontal;
        let areas = layout.calculate_areas();
        assert!(areas.secondary.is_some());
    }

    #[test]
    fn test_calculate_grid_areas() {
        let mut layout = MultiPanelLayout::new();
        layout.config.split_mode = SplitMode::Grid;
        layout.resize(120, 40);
        let grid = layout.calculate_grid_areas();
        assert!(grid.is_some());
        let areas = grid.unwrap();
        assert_eq!(areas.len(), 5);
    }

    #[test]
    fn test_calculate_grid_areas_none_when_single() {
        let layout = MultiPanelLayout::new();
        assert!(layout.calculate_grid_areas().is_none());
    }

    #[test]
    fn test_toggle_sidebar() {
        let mut layout = MultiPanelLayout::new();
        assert!(layout.config.sidebar_visible);
        layout.toggle_sidebar();
        assert!(!layout.config.sidebar_visible);
    }

    #[test]
    fn test_resize() {
        let mut layout = MultiPanelLayout::new();
        layout.resize(120, 40);
        assert_eq!(layout.width, 120);
        assert_eq!(layout.height, 40);
    }

    #[test]
    fn test_panel_layout_default() {
        let config = PanelLayout::default();
        assert!(config.sidebar_visible);
        assert_eq!(config.split_mode, SplitMode::Single);
        assert_eq!(config.secondary_panel, Panel::Tools);
        assert_eq!(config.split_ratio, 60);
    }
}
