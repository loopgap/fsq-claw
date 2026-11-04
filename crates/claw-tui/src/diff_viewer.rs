#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]
//! Diff viewer widget (lazygit style)
//!
//! Renders unified diffs with syntax-aware coloring:
//! - Green lines for additions (+)
//! - Red lines for deletions (-)
//! - Gray for context (unchanged)
//! - Hunk headers (@@ ... @@)

use crate::theme::TuiTheme;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Padding};

/// A parsed diff line
#[derive(Debug, Clone)]
pub enum DiffLine {
    /// Context line (unchanged)
    Context(String),
    /// Added line (+)
    Added(String),
    /// Removed line (-)
    Removed(String),
    /// Hunk header (@@ ... @@)
    HunkHeader(String),
    /// File header (--- a/... or +++ b/...)
    FileHeader(String),
    /// Separator or empty
    Separator,
}

impl DiffLine {
    /// Parse a raw diff line
    fn parse(raw: &str) -> Self {
        if raw.starts_with("+++") || raw.starts_with("---") {
            DiffLine::FileHeader(raw.to_string())
        } else if raw.starts_with("@@") {
            DiffLine::HunkHeader(raw.to_string())
        } else if let Some(rest) = raw.strip_prefix('+') {
            DiffLine::Added(rest.to_string())
        } else if let Some(rest) = raw.strip_prefix('-') {
            DiffLine::Removed(rest.to_string())
        } else if let Some(rest) = raw.strip_prefix(' ') {
            DiffLine::Context(rest.to_string())
        } else if raw.is_empty() {
            DiffLine::Separator
        } else {
            DiffLine::Context(raw.to_string())
        }
    }
}

/// Diff viewer state
#[derive(Debug, Clone)]
pub struct DiffViewer {
    /// Parsed diff lines
    lines: Vec<DiffLine>,
    /// Scroll offset
    pub scroll_offset: usize,
    /// Whether the viewer is focused
    pub focused: bool,
    /// File name being diffed
    pub file_name: String,
    /// Stats (additions, deletions)
    pub additions: usize,
    pub deletions: usize,
}

impl DiffViewer {
    #[must_use]
    pub fn new() -> Self {
        Self {
            lines: Vec::new(),
            scroll_offset: 0,
            focused: false,
            file_name: String::new(),
            additions: 0,
            deletions: 0,
        }
    }

    /// Load a diff from raw text
    pub fn load_diff(&mut self, diff_text: &str, file_name: &str) {
        self.lines = diff_text.lines().map(DiffLine::parse).collect();
        self.file_name = file_name.to_string();
        self.scroll_offset = 0;
        self.additions = self
            .lines
            .iter()
            .filter(|l| matches!(l, DiffLine::Added(_)))
            .count();
        self.deletions = self
            .lines
            .iter()
            .filter(|l| matches!(l, DiffLine::Removed(_)))
            .count();
    }

    /// Load diff from two text strings (simple line-by-line comparison)
    pub fn load_from_texts(&mut self, old: &str, new: &str, file_name: &str) {
        let diff = simple_diff(old, new);
        self.load_diff(&diff, file_name);
    }

    /// Scroll up
    pub fn scroll_up(&mut self) {
        self.scroll_offset = self.scroll_offset.saturating_sub(1);
    }

    /// Scroll down
    pub fn scroll_down(&mut self) {
        if self.scroll_offset + 1 < self.lines.len() {
            self.scroll_offset += 1;
        }
    }

    /// Scroll to top
    pub fn scroll_to_top(&mut self) {
        self.scroll_offset = 0;
    }

    /// Scroll to bottom
    pub fn scroll_to_bottom(&mut self) {
        let max = self.lines.len().saturating_sub(1);
        self.scroll_offset = max;
    }

    /// Whether the viewer has content
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Render the diff viewer
    pub fn render(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let visible_height = area.height.saturating_sub(2) as usize;

        let items: Vec<ListItem> = self
            .lines
            .iter()
            .skip(self.scroll_offset)
            .take(visible_height)
            .map(|line| match line {
                DiffLine::Context(text) => ListItem::new(Line::from(vec![
                    Span::styled("  ", Style::default().fg(theme.fg_secondary)),
                    Span::styled(text.clone(), Style::default().fg(theme.fg)),
                ])),
                DiffLine::Added(text) => ListItem::new(Line::from(vec![
                    Span::styled(
                        "+ ",
                        Style::default()
                            .fg(theme.success_fg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(text.clone(), Style::default().fg(theme.success_fg)),
                ])),
                DiffLine::Removed(text) => ListItem::new(Line::from(vec![
                    Span::styled(
                        "- ",
                        Style::default()
                            .fg(theme.error_fg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(text.clone(), Style::default().fg(theme.error_fg)),
                ])),
                DiffLine::HunkHeader(text) => ListItem::new(Line::from(Span::styled(
                    text.clone(),
                    Style::default()
                        .fg(theme.highlight_fg)
                        .add_modifier(Modifier::BOLD),
                ))),
                DiffLine::FileHeader(text) => ListItem::new(Line::from(Span::styled(
                    text.clone(),
                    Style::default()
                        .fg(theme.title_fg)
                        .add_modifier(Modifier::BOLD),
                ))),
                DiffLine::Separator => ListItem::new(Line::from("")),
            })
            .collect();

        let stats = format!(" +{} -{} ", self.additions, self.deletions);
        let title = format!(" Diff: {}{} ", self.file_name, stats);

        let list = List::new(items).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(if self.focused {
                    theme.border_active_fg
                } else {
                    theme.separator_fg
                }))
                .title(Span::styled(
                    title,
                    Style::default()
                        .fg(theme.fg_secondary)
                        .add_modifier(Modifier::BOLD),
                ))
                .padding(Padding::horizontal(1)),
        );

        frame.render_widget(list, area);
    }
}

impl Default for DiffViewer {
    fn default() -> Self {
        Self::new()
    }
}

/// Simple line-by-line diff generator
fn simple_diff(old: &str, new: &str) -> String {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();

    let mut result = String::new();
    result.push_str("--- a/old\n");
    result.push_str("+++ b/new\n");

    // Simple LCS-based diff
    let mut i = 0;
    let mut j = 0;

    while i < old_lines.len() || j < new_lines.len() {
        if i < old_lines.len() && j < new_lines.len() && old_lines[i] == new_lines[j] {
            // Context line
            result.push_str(&format!(" {}\n", old_lines[i]));
            i += 1;
            j += 1;
        } else if i < old_lines.len()
            && (j >= new_lines.len() || !new_lines[j..].contains(&old_lines[i]))
        {
            // Removed line
            result.push_str(&format!("-{}\n", old_lines[i]));
            i += 1;
        } else if j < new_lines.len() {
            // Added line
            result.push_str(&format!("+{}\n", new_lines[j]));
            j += 1;
        } else {
            break;
        }
    }

    // Add hunk header
    let added = new_lines.len();
    let removed = old_lines.len();
    format!("@@ -1,{removed} +1,{added} @@\n{result}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_diff_line_parse() {
        assert!(matches!(DiffLine::parse("+added"), DiffLine::Added(_)));
        assert!(matches!(DiffLine::parse("-removed"), DiffLine::Removed(_)));
        assert!(matches!(DiffLine::parse(" context"), DiffLine::Context(_)));
        assert!(matches!(
            DiffLine::parse("@@ -1,3 +1,4 @@"),
            DiffLine::HunkHeader(_)
        ));
        assert!(matches!(
            DiffLine::parse("--- a/file"),
            DiffLine::FileHeader(_)
        ));
    }

    #[test]
    fn test_diff_viewer_new() {
        let viewer = DiffViewer::new();
        assert!(viewer.is_empty());
        assert_eq!(viewer.additions, 0);
        assert_eq!(viewer.deletions, 0);
    }

    #[test]
    fn test_diff_viewer_load_diff() {
        let mut viewer = DiffViewer::new();
        let diff = "--- a/test\n+++ b/test\n@@ -1,2 +1,3 @@\n line1\n+line2\n line3\n-old\n";
        viewer.load_diff(diff, "test.rs");
        assert!(!viewer.is_empty());
        assert_eq!(viewer.file_name, "test.rs");
        assert!(viewer.additions > 0);
    }

    #[test]
    fn test_simple_diff() {
        let old = "line1\nline2\nline3";
        let new = "line1\nline2 modified\nline3\nline4";
        let diff = simple_diff(old, new);
        assert!(diff.contains('+'));
        assert!(diff.contains('-'));
    }

    #[test]
    fn test_diff_viewer_scroll() {
        let mut viewer = DiffViewer::new();
        viewer.load_diff(
            "line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8\nline9\nline10",
            "test",
        );
        assert_eq!(viewer.scroll_offset, 0);
        viewer.scroll_down();
        assert_eq!(viewer.scroll_offset, 1);
        viewer.scroll_to_bottom();
        assert!(viewer.scroll_offset > 0);
        viewer.scroll_to_top();
        assert_eq!(viewer.scroll_offset, 0);
    }
}
