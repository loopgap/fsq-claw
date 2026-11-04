use crate::theme::TuiTheme;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

/// Logo display tier based on terminal width
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LogoTier {
    /// Full logo — terminal width >= 60
    Full,
    /// Compact logo — terminal width >= 40
    Compact,
    /// Minimal — terminal width < 40
    Minimal,
}

/// Welcome screen actions
#[derive(Debug, Clone, PartialEq)]
pub enum WelcomeActionKind {
    None,
    StartChat,
    RunSetup,
    ShowHelp,
    Dismiss,
}

/// Minimal, opencode-inspired welcome screen
pub struct WelcomeScreen {
    pub show: bool,
    pub version: String,
    pub has_api_key: bool,
    pub config_path: String,
    terminal_width: u16,
    terminal_height: u16,
    logo_tier: LogoTier,
    /// Subtle pulse phase (0..4, cycles slowly)
    pulse_phase: u8,
    tick_count: u32,
}

impl WelcomeScreen {
    pub fn new(version: impl Into<String>) -> Self {
        Self {
            show: true,
            version: version.into(),
            has_api_key: false,
            config_path: String::new(),
            terminal_width: 80,
            terminal_height: 24,
            logo_tier: LogoTier::Full,
            pulse_phase: 0,
            tick_count: 0,
        }
    }

    pub fn dismiss(&mut self) {
        self.show = false;
    }

    pub fn update_terminal_size(&mut self, width: u16, height: u16) {
        if self.terminal_width == width && self.terminal_height == height {
            return;
        }
        self.terminal_width = width;
        self.terminal_height = height;
        self.logo_tier = Self::tier_for_width(width);
    }

    pub fn handle_key(&mut self, key: char) -> WelcomeActionKind {
        if !self.show {
            return WelcomeActionKind::None;
        }
        match key {
            '\r' => {
                self.show = false;
                WelcomeActionKind::StartChat
            }
            's' | 'S' => {
                self.show = false;
                WelcomeActionKind::RunSetup
            }
            '?' => WelcomeActionKind::ShowHelp,
            'q' | 'Q' | '\x03' | '\x1b' => {
                self.show = false;
                WelcomeActionKind::Dismiss
            }
            _ => WelcomeActionKind::None,
        }
    }

    /// Animation tick — throttled to ~4fps for subtle pulse
    pub fn tick(&mut self) {
        self.logo_tier = Self::tier_for_width(self.terminal_width);
        self.tick_count = self.tick_count.wrapping_add(1);
        if self.tick_count.is_multiple_of(15) {
            self.pulse_phase = (self.pulse_phase + 1) % 4;
        }
    }

    pub fn check_api_key(&mut self, has_key: bool) {
        self.has_api_key = has_key;
    }

    fn tier_for_width(width: u16) -> LogoTier {
        if width >= 60 {
            LogoTier::Full
        } else if width >= 40 {
            LogoTier::Compact
        } else {
            LogoTier::Minimal
        }
    }

    fn accent_color(&self, theme: &TuiTheme) -> ratatui::style::Color {
        match self.pulse_phase {
            0 | 2 => theme.title_fg,
            1 => theme.highlight_fg,
            3 => theme.info_fg,
            _ => theme.title_fg,
        }
    }

    // ── Render ──

    pub fn render(&mut self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        if !self.show {
            return;
        }
        self.update_terminal_size(area.width, area.height);

        let w = area.width;
        let h = area.height;

        if w < 20 || h < 8 {
            self.render_minimal(frame, area, theme);
            return;
        }

        let logo_h: u16 = match self.logo_tier {
            LogoTier::Full => 7,
            LogoTier::Compact => 4,
            LogoTier::Minimal => 2,
        };
        let status_h = 1u16;
        let hints_h = 3u16;
        let footer_h = 1u16;
        let total_content = logo_h + status_h + hints_h + footer_h;
        let top_pad = h.saturating_sub(total_content).max(2) / 2;
        let bottom_pad = h.saturating_sub(top_pad + total_content);

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(top_pad),
                Constraint::Length(logo_h),
                Constraint::Length(1),
                Constraint::Length(status_h),
                Constraint::Length(1),
                Constraint::Length(hints_h),
                Constraint::Length(bottom_pad.max(1)),
                Constraint::Length(footer_h),
            ])
            .split(area);

        self.render_logo(frame, chunks[1], theme);
        self.render_status(frame, chunks[3], theme);
        self.render_hints(frame, chunks[5], theme);
        self.render_footer(frame, chunks[7], theme);
    }

    fn render_minimal(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let version = &self.version;
        let lines = vec![
            Line::from(Span::styled(
                format!("Claw v{version}"),
                Style::default()
                    .fg(theme.title_fg)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                "Enter to start",
                Style::default().fg(theme.fg_secondary),
            )),
        ];
        frame.render_widget(
            Paragraph::new(lines).alignment(ratatui::layout::Alignment::Center),
            area,
        );
    }

    fn render_logo(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let accent = self.accent_color(theme);
        let version = &self.version;

        let lines: Vec<Line> = match self.logo_tier {
            LogoTier::Full => {
                vec![
                    Line::from(Span::styled(
                        "        .----.",
                        Style::default().fg(theme.border_active_fg),
                    )),
                    Line::from(Span::styled(
                        "     .-'  ##  '-.",
                        Style::default().fg(theme.border_active_fg),
                    )),
                    Line::from(vec![
                        Span::styled("   <    ", Style::default().fg(theme.border_active_fg)),
                        Span::styled(
                            "[##]",
                            Style::default().fg(accent).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled("    >", Style::default().fg(theme.border_active_fg)),
                    ]),
                    Line::from(Span::styled(
                        "    '-.  ##  .-'",
                        Style::default().fg(theme.border_active_fg),
                    )),
                    Line::from(vec![Span::styled(
                        "       '----'",
                        Style::default().fg(theme.border_active_fg),
                    )]),
                    Line::from(Span::styled(
                        format!("     CLAW KERNEL v{version}"),
                        Style::default().fg(accent).add_modifier(Modifier::BOLD),
                    )),
                    Line::from(Span::styled(
                        "       AI Agent Runtime",
                        Style::default().fg(theme.fg_secondary),
                    )),
                ]
            }
            LogoTier::Compact => {
                vec![
                    Line::from(Span::styled(
                        format!(" <##> CLAW KERNEL v{version}"),
                        Style::default().fg(accent).add_modifier(Modifier::BOLD),
                    )),
                    Line::from(Span::styled(
                        "       AI Agent Runtime",
                        Style::default().fg(theme.fg_secondary),
                    )),
                ]
            }
            LogoTier::Minimal => vec![
                Line::from(Span::styled(
                    format!("Claw v{version}"),
                    Style::default().fg(accent).add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::styled(
                    "AI Runtime",
                    Style::default().fg(theme.fg_secondary),
                )),
            ],
        };

        frame.render_widget(
            Paragraph::new(lines).alignment(ratatui::layout::Alignment::Center),
            area,
        );
    }

    fn render_status(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let status_line = if self.has_api_key {
            Line::from(vec![
                Span::styled(" ● ", Style::default().fg(theme.success_fg)),
                Span::styled("API Key configured", Style::default().fg(theme.success_fg)),
                Span::styled(
                    format!("  ({})", self.config_path),
                    Style::default().fg(theme.fg_secondary),
                ),
            ])
        } else {
            Line::from(vec![
                Span::styled(" ○ ", Style::default().fg(theme.warning_fg)),
                Span::styled("No API Key detected", Style::default().fg(theme.warning_fg)),
                Span::styled(
                    "  press [s] to setup",
                    Style::default().fg(theme.fg_secondary),
                ),
            ])
        };
        frame.render_widget(
            Paragraph::new(status_line).alignment(ratatui::layout::Alignment::Center),
            area,
        );
    }

    fn render_hints(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let key_style = Style::default()
            .fg(theme.highlight_fg)
            .add_modifier(Modifier::BOLD);
        let desc_style = Style::default().fg(theme.fg_secondary);
        let sep = Style::default().fg(theme.separator_fg);

        let hints = vec![
            Line::from(""),
            Line::from(vec![
                Span::styled("  ", desc_style),
                Span::styled("[Enter]", key_style),
                Span::styled(" Start Chat    ", desc_style),
                Span::styled("│", sep),
                Span::styled("  ", desc_style),
                Span::styled("[s]", key_style),
                Span::styled(" Setup    ", desc_style),
                Span::styled("│", sep),
                Span::styled("  ", desc_style),
                Span::styled("[?]", key_style),
                Span::styled(" Help    ", desc_style),
                Span::styled("│", sep),
                Span::styled("  ", desc_style),
                Span::styled("[q]", key_style),
                Span::styled(" Quit", desc_style),
            ]),
            Line::from(Span::styled(
                "  Click anywhere to start  \u{2502}  Scroll to navigate",
                Style::default().fg(theme.disabled_fg),
            )),
        ];
        frame.render_widget(
            Paragraph::new(hints).alignment(ratatui::layout::Alignment::Center),
            area,
        );
    }

    fn render_footer(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let github_url = env!("CARGO_PKG_REPOSITORY");
        frame.render_widget(
            Paragraph::new(github_url)
                .style(Style::default().fg(theme.link_fg))
                .alignment(ratatui::layout::Alignment::Center),
            area,
        );
    }
}

impl Default for WelcomeScreen {
    fn default() -> Self {
        Self::new(env!("CARGO_PKG_VERSION"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_welcome_screen_default() {
        let ws = WelcomeScreen::default();
        assert!(ws.show);
        assert!(!ws.version.is_empty());
    }

    #[test]
    fn test_welcome_screen_dismiss() {
        let mut ws = WelcomeScreen::new("1.0.0");
        assert!(ws.show);
        ws.dismiss();
        assert!(!ws.show);
    }

    #[test]
    fn test_logo_tier_selection() {
        let mut ws = WelcomeScreen::new("1.0.0");
        ws.update_terminal_size(100, 40);
        assert_eq!(ws.logo_tier, LogoTier::Full);
        ws.update_terminal_size(50, 30);
        assert_eq!(ws.logo_tier, LogoTier::Compact);
        ws.update_terminal_size(30, 20);
        assert_eq!(ws.logo_tier, LogoTier::Minimal);
    }

    #[test]
    fn test_welcome_enter_starts_chat() {
        let mut ws = WelcomeScreen::new("1.0.0");
        let action = ws.handle_key('\r');
        assert_eq!(action, WelcomeActionKind::StartChat);
        assert!(!ws.show);
    }

    #[test]
    fn test_welcome_s_key_runs_setup() {
        let mut ws = WelcomeScreen::new("1.0.0");
        let action = ws.handle_key('s');
        assert_eq!(action, WelcomeActionKind::RunSetup);
        assert!(!ws.show);
    }

    #[test]
    fn test_welcome_question_shows_help() {
        let mut ws = WelcomeScreen::new("1.0.0");
        let action = ws.handle_key('?');
        assert_eq!(action, WelcomeActionKind::ShowHelp);
        assert!(ws.show); // help doesn't dismiss welcome
    }

    #[test]
    fn test_welcome_q_dismisses() {
        let mut ws = WelcomeScreen::new("1.0.0");
        let action = ws.handle_key('q');
        assert_eq!(action, WelcomeActionKind::Dismiss);
        assert!(!ws.show);
    }

    #[test]
    fn test_welcome_ctrl_c_dismisses() {
        let mut ws = WelcomeScreen::new("1.0.0");
        let action = ws.handle_key('\x03');
        assert_eq!(action, WelcomeActionKind::Dismiss);
        assert!(!ws.show);
    }

    #[test]
    fn test_welcome_esc_dismisses() {
        let mut ws = WelcomeScreen::new("1.0.0");
        let action = ws.handle_key('\x1b');
        assert_eq!(action, WelcomeActionKind::Dismiss);
        assert!(!ws.show);
    }

    #[test]
    fn test_welcome_unknown_key_noop() {
        let mut ws = WelcomeScreen::new("1.0.0");
        let action = ws.handle_key('z');
        assert_eq!(action, WelcomeActionKind::None);
        assert!(ws.show);
    }

    #[test]
    fn test_welcome_pulse_animation() {
        let mut ws = WelcomeScreen::new("1.0.0");
        assert_eq!(ws.pulse_phase, 0);
        for _ in 0..15 {
            ws.tick();
        }
        assert_eq!(ws.pulse_phase, 1);
        for _ in 0..45 {
            ws.tick();
        }
        assert_eq!(ws.pulse_phase, 0);
    }

    #[test]
    fn test_welcome_api_key_status() {
        let mut ws = WelcomeScreen::new("1.0.0");
        assert!(!ws.has_api_key);
        ws.check_api_key(true);
        assert!(ws.has_api_key);
    }

    #[test]
    fn test_tier_for_width_boundaries() {
        assert_eq!(WelcomeScreen::tier_for_width(80), LogoTier::Full);
        assert_eq!(WelcomeScreen::tier_for_width(60), LogoTier::Full);
        assert_eq!(WelcomeScreen::tier_for_width(59), LogoTier::Compact);
        assert_eq!(WelcomeScreen::tier_for_width(40), LogoTier::Compact);
        assert_eq!(WelcomeScreen::tier_for_width(39), LogoTier::Minimal);
    }
}
