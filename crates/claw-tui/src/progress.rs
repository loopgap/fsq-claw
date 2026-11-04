use crate::theme::TuiTheme;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Gauge, Paragraph};
use std::time::Instant;

/// Braille 字符 spinner（最流畅的动画效果）
const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub struct ProgressIndicator {
    pub message: String,
    pub progress: Option<f32>,
    pub started_at: Instant,
    pub spinner_frame: usize,
}

impl ProgressIndicator {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            progress: None,
            started_at: Instant::now(),
            spinner_frame: 0,
        }
    }

    #[must_use]
    pub fn with_progress(mut self, progress: f32) -> Self {
        self.progress = Some(progress.clamp(0.0, 1.0));
        self
    }

    pub fn tick(&mut self) {
        self.spinner_frame = (self.spinner_frame + 1) % SPINNER_FRAMES.len();
    }

    #[must_use]
    pub fn elapsed_secs(&self) -> u64 {
        self.started_at.elapsed().as_secs()
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        self.tick();

        let spinner = SPINNER_FRAMES[self.spinner_frame];
        let elapsed = self.elapsed_secs();
        let title = format!(" {} {} ({}s) ", spinner, self.message, elapsed);

        if let Some(pct) = self.progress {
            let label = format!("{:.0}%", pct * 100.0);
            let gauge = Gauge::default()
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_type(BorderType::Rounded)  // ⭐ 圆角边框
                        .title(title)
                        .title_style(
                            Style::default()
                                .fg(theme.title_fg)
                                .add_modifier(Modifier::BOLD),
                        )
                        .border_style(Style::default().fg(theme.border_fg)),
                )
                .gauge_style(
                    Style::default()
                        .fg(theme.progress_fg)
                        .bg(theme.progress_bg)
                        .add_modifier(Modifier::BOLD),
                )
                .label(label)
                .ratio(f64::from(pct));
            frame.render_widget(gauge, area);
        } else {
            let spinner_line = Line::from(vec![
                Span::styled(
                    spinner,
                    Style::default()
                        .fg(theme.spinner_fg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(" "),
                Span::styled(&self.message, Style::default().fg(theme.fg)),
            ]);
            let paragraph = Paragraph::new(spinner_line).block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)  // ⭐ 圆角边框
                    .title(title)
                    .title_style(
                        Style::default()
                            .fg(theme.warning_fg)
                            .add_modifier(Modifier::BOLD),
                    )
                    .border_style(Style::default().fg(theme.border_fg)),
            );
            frame.render_widget(paragraph, area);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_spinner_frames_not_empty() {
        assert!(!SPINNER_FRAMES.is_empty());
        for frame in SPINNER_FRAMES {
            assert!(!frame.is_empty());
        }
    }

    #[test]
    fn test_spinner_frames_are_braille() {
        // 验证 spinner 使用 Braille 字符
        for frame in SPINNER_FRAMES {
            assert!(
                frame
                    .chars()
                    .all(|c| ('\u{2800}'..='\u{28FF}').contains(&c)),
                "Spinner frame should be Braille character: {:?}",
                frame
            );
        }
    }

    #[test]
    fn test_progress_indicator_new() {
        let pi = ProgressIndicator::new("Test");
        assert_eq!(pi.message, "Test");
        assert!(pi.progress.is_none());
        assert_eq!(pi.elapsed_secs(), 0);
    }

    #[test]
    fn test_progress_indicator_with_progress() {
        let pi = ProgressIndicator::new("Test").with_progress(0.5);
        assert!(pi.progress.is_some());
        assert!((pi.progress.unwrap() - 0.5).abs() < f32::EPSILON);
    }

    #[test]
    fn test_progress_indicator_progress_clamp() {
        let pi = ProgressIndicator::new("Test").with_progress(1.5);
        assert!((pi.progress.unwrap() - 1.0).abs() < f32::EPSILON);

        let pi = ProgressIndicator::new("Test").with_progress(-0.5);
        assert!((pi.progress.unwrap() - 0.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_progress_indicator_tick() {
        let mut pi = ProgressIndicator::new("Test");
        assert_eq!(pi.spinner_frame, 0);
        pi.tick();
        assert_eq!(pi.spinner_frame, 1);
        pi.tick();
        assert_eq!(pi.spinner_frame, 2);
    }

    #[test]
    fn test_progress_indicator_tick_wrap() {
        let mut pi = ProgressIndicator::new("Test");
        for _ in 0..SPINNER_FRAMES.len() {
            pi.tick();
        }
        assert_eq!(pi.spinner_frame, 0);
    }
}
