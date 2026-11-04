//! Lightweight Markdown renderer for TUI chat messages
//!
//! Converts Markdown text into ratatui `Line`s with syntax-aware styling.
//! No external dependencies — designed for terminal display.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// Markdown renderer configuration
pub struct MarkdownStyle {
    pub heading_fg: Color,
    pub bold_modifier: Modifier,
    pub code_fg: Color,
    pub code_bg: Color,
    pub blockquote_fg: Color,
    pub list_bullet_fg: Color,
    pub link_fg: Color,
    pub text_fg: Color,
    pub separator_fg: Color,
}

impl MarkdownStyle {
    #[must_use]
    pub fn from_theme(theme: &crate::theme::TuiTheme) -> Self {
        Self {
            heading_fg: theme.title_fg,
            bold_modifier: Modifier::BOLD,
            code_fg: theme.warning_fg,
            code_bg: theme.overlay_bg,
            blockquote_fg: theme.fg_secondary,
            list_bullet_fg: theme.highlight_fg,
            link_fg: theme.info_fg,
            text_fg: theme.fg,
            separator_fg: theme.separator_fg,
        }
    }
}

impl Default for MarkdownStyle {
    fn default() -> Self {
        Self {
            heading_fg: Color::Cyan,
            bold_modifier: Modifier::BOLD,
            code_fg: Color::Yellow,
            code_bg: Color::DarkGray,
            blockquote_fg: Color::Gray,
            list_bullet_fg: Color::Blue,
            link_fg: Color::Blue,
            text_fg: Color::White,
            separator_fg: Color::DarkGray,
        }
    }
}

/// Render a markdown string into styled `Line`s
#[must_use]
pub fn render_markdown(text: &str, style: &MarkdownStyle) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut in_code_block = false;

    for raw_line in text.lines() {
        // Code block fences (3+ backticks)
        if is_code_fence(raw_line) {
            if in_code_block {
                lines.push(Line::from(Span::styled(
                    format!("  {}{}", "\u{2500}", "\u{2500}".repeat(40)),
                    Style::default().fg(style.separator_fg),
                )));
                in_code_block = false;
            } else {
                let lang = raw_line.trim_start().trim_start_matches('\u{0060}');
                let lang_label = if lang.is_empty() {
                    String::new()
                } else {
                    format!(" {lang} ")
                };
                let pad = 40usize.saturating_sub(lang_label.len());
                lines.push(Line::from(Span::styled(
                    format!("  \u{2500}{lang_label}{}", "\u{2500}".repeat(pad)),
                    Style::default().fg(style.separator_fg),
                )));
                in_code_block = true;
            }
            continue;
        }

        if in_code_block {
            lines.push(Line::from(vec![
                Span::styled("  \u{2502} ", Style::default().fg(style.separator_fg)),
                Span::styled(
                    format!(" {raw_line}"),
                    Style::default().fg(style.code_fg).bg(style.code_bg),
                ),
            ]));
            continue;
        }

        // Heading
        if let Some(level) = heading_level(raw_line) {
            let content = raw_line.trim_start().trim_start_matches('#').trim();
            let prefix = match level {
                1 => "\u{2593} ",
                2 => "\u{2592} ",
                3 => "\u{2591} ",
                _ => "  ",
            };
            let mut h_style = Style::default()
                .fg(style.heading_fg)
                .add_modifier(style.bold_modifier);
            if level == 1 {
                h_style = h_style.add_modifier(Modifier::UNDERLINED);
            }
            lines.push(Line::from(vec![
                Span::styled(prefix.to_string(), h_style),
                Span::styled(content.to_string(), h_style),
            ]));
            continue;
        }

        // Horizontal rule
        if is_horizontal_rule(raw_line) {
            lines.push(Line::from(Span::styled(
                format!("  \u{2500}{}", "\u{2500}".repeat(50)),
                Style::default().fg(style.separator_fg),
            )));
            continue;
        }

        // Blockquote
        if let Some(content) = raw_line
            .strip_prefix('>')
            .or_else(|| raw_line.strip_prefix("> "))
        {
            lines.push(Line::from(vec![
                Span::styled(
                    "  \u{258e} ",
                    Style::default()
                        .fg(style.blockquote_fg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    content.to_string(),
                    Style::default().fg(style.blockquote_fg),
                ),
            ]));
            continue;
        }

        // Unordered list
        if let Some(rest) = parse_list_item(raw_line) {
            lines.push(Line::from(vec![
                Span::raw("    "),
                Span::styled("\u{25cf} ", Style::default().fg(style.list_bullet_fg)),
                Span::styled(rest.to_string(), Style::default().fg(style.text_fg)),
            ]));
            continue;
        }

        // Numbered list
        if let Some((num, rest)) = parse_numbered_item(raw_line) {
            lines.push(Line::from(vec![
                Span::raw("    "),
                Span::styled(
                    format!("{num:>2}. "),
                    Style::default().fg(style.list_bullet_fg),
                ),
                Span::styled(rest.to_string(), Style::default().fg(style.text_fg)),
            ]));
            continue;
        }

        // Regular line with inline formatting
        let spans = render_inline(raw_line, style);
        lines.push(Line::from(spans));
    }

    if !lines.is_empty() {
        lines.push(Line::from(""));
    }
    lines
}

/// Check if a line is a code fence (starts with 3+ backticks)
fn is_code_fence(line: &str) -> bool {
    let trimmed = line.trim_start();
    let backtick_count = trimmed.chars().take_while(|&c| c == '\u{0060}').count();
    backtick_count >= 3
}

fn heading_level(line: &str) -> Option<u8> {
    let trimmed = line.trim_start();
    let hashes = trimmed.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&hashes) && trimmed.as_bytes().get(hashes).is_none_or(|&b| b == b' ') {
        u8::try_from(hashes).ok()
    } else {
        None
    }
}

fn is_horizontal_rule(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.len() < 3 {
        return false;
    }
    let ch = trimmed.chars().next().unwrap();
    (ch == '-' || ch == '*' || ch == '_') && trimmed.chars().all(|c| c == ch || c == ' ')
}

fn parse_list_item(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    if (trimmed.starts_with("- ") || trimmed.starts_with("* ")) && !trimmed.starts_with("---") {
        Some(&trimmed[2..])
    } else {
        None
    }
}

fn parse_numbered_item(line: &str) -> Option<(String, &str)> {
    let trimmed = line.trim_start();
    let dot_pos = trimmed.find(". ")?;
    let num_str = &trimmed[..dot_pos];
    if !num_str.is_empty() && num_str.chars().all(|c| c.is_ascii_digit()) {
        Some((num_str.to_string(), &trimmed[dot_pos + 2..]))
    } else {
        None
    }
}

/// Render inline markdown with support for nested formatting.
///
/// Supports: `code`, **bold**, *italic*, ~~strikethrough~~, [text](url),
/// and nesting such as **bold `code` text** or *italic **bold** text*.
fn render_inline(text: &str, style: &MarkdownStyle) -> Vec<Span<'static>> {
    render_inline_range(text, style, 0, text.len())
}

/// Recursively render a character range, stripping consumed delimiters.
fn render_inline_range(
    text: &str,
    style: &MarkdownStyle,
    start: usize,
    end: usize,
) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let bytes = &text.as_bytes()[start..end];
    let mut i = 0usize;
    let len = bytes.len();
    let abs = |local: usize| start + local;

    while i < len {
        // --- Inline code `...` (no nesting inside) ---
        if bytes[i] == b'`'
            && let Some(close) = find_closing_byte(bytes, i + 1, b'`')
        {
            let code = &text[abs(i + 1)..abs(close)];
            spans.push(Span::styled(
                format!("`{code}`"),
                Style::default().fg(style.code_fg).bg(style.code_bg),
            ));
            i = close + 1;
            continue;
        }

        // --- Bold **...** (supports nesting) ---
        if i + 1 < len
            && bytes[i] == b'*'
            && bytes[i + 1] == b'*'
            && let Some(close) = find_double_closing_byte(bytes, i + 2, b'*')
        {
            let inner_spans = render_inline_range(text, style, abs(i + 2), abs(close));
            for s in inner_spans {
                let span_fg = s.style.fg.unwrap_or(style.text_fg);
                let span_bg = s.style.bg.unwrap_or(Color::Reset);
                let span_mod = s.style.add_modifier;
                let combined = Style::default()
                    .fg(span_fg)
                    .bg(span_bg)
                    .add_modifier(style.bold_modifier | span_mod);
                spans.push(Span::styled(s.content.to_string(), combined));
            }
            i = close + 2;
            continue;
        }

        // --- Strikethrough ~~...~~ (supports nesting) ---
        if i + 1 < len
            && bytes[i] == b'~'
            && bytes[i + 1] == b'~'
            && let Some(close) = find_double_closing_byte(bytes, i + 2, b'~')
        {
            let inner_spans = render_inline_range(text, style, abs(i + 2), abs(close));
            for s in inner_spans {
                let span_fg = s.style.fg.unwrap_or(style.text_fg);
                let span_bg = s.style.bg.unwrap_or(Color::Reset);
                let span_mod = s.style.add_modifier;
                let combined = Style::default()
                    .fg(span_fg)
                    .bg(span_bg)
                    .add_modifier(Modifier::CROSSED_OUT | span_mod);
                spans.push(Span::styled(s.content.to_string(), combined));
            }
            i = close + 2;
            continue;
        }

        // --- Italic *...* (must not be **, supports nesting) ---
        if bytes[i] == b'*'
            && (i + 1 >= len || bytes[i + 1] != b'*')
            && let Some(close) = find_closing_byte(bytes, i + 1, b'*')
        {
            let inner_spans = render_inline_range(text, style, abs(i + 1), abs(close));
            for s in inner_spans {
                let span_fg = s.style.fg.unwrap_or(style.text_fg);
                let span_bg = s.style.bg.unwrap_or(Color::Reset);
                let span_mod = s.style.add_modifier;
                let combined = Style::default()
                    .fg(span_fg)
                    .bg(span_bg)
                    .add_modifier(Modifier::ITALIC | span_mod);
                spans.push(Span::styled(s.content.to_string(), combined));
            }
            i = close + 1;
            continue;
        }

        // --- Link [text](url) ---
        if bytes[i] == b'['
            && let Some(be) = find_closing_byte(bytes, i + 1, b']')
        {
            let next = be + 1;
            if next < len
                && bytes[next] == b'('
                && let Some(pe) = find_closing_byte(bytes, next + 1, b')')
            {
                let lt = &text[abs(i + 1)..abs(be)];
                let lu = &text[abs(next + 1)..abs(pe)];
                spans.push(Span::styled(
                    format!("{lt} ({lu})"),
                    Style::default()
                        .fg(style.link_fg)
                        .add_modifier(Modifier::UNDERLINED),
                ));
                i = pe + 1;
                continue;
            }
        }

        // --- Plain text until next special char ---
        let buf_start = i;
        while i < len
            && bytes[i] != b'`'
            && bytes[i] != b'*'
            && bytes[i] != b'['
            && bytes[i] != b'~'
        {
            i += 1;
        }
        if i > buf_start {
            spans.push(Span::styled(
                text[abs(buf_start)..abs(i)].to_string(),
                Style::default().fg(style.text_fg),
            ));
        }
    }

    if spans.is_empty() {
        spans.push(Span::styled(
            text[start..end].to_string(),
            Style::default().fg(style.text_fg),
        ));
    }
    spans
}

/// Find closing delimiter byte, stopping at newline.
fn find_closing_byte(bytes: &[u8], start: usize, closing: u8) -> Option<usize> {
    for (i, &b) in bytes[start..].iter().enumerate() {
        if b == closing {
            return Some(start + i);
        }
        if b == b'\n' {
            return None;
        }
    }
    None
}

/// Find closing double delimiter (`**`, `~~`), stopping at newline.
fn find_double_closing_byte(bytes: &[u8], start: usize, closing: u8) -> Option<usize> {
    for i in start..bytes.len().saturating_sub(1) {
        if bytes[i] == closing && bytes[i + 1] == closing {
            return Some(i);
        }
        if bytes[i] == b'\n' {
            return None;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_heading_level() {
        assert_eq!(heading_level("# Hello"), Some(1));
        assert_eq!(heading_level("## World"), Some(2));
        assert_eq!(heading_level("### Sub"), Some(3));
        assert_eq!(heading_level("not a heading"), None);
    }

    #[test]
    fn test_horizontal_rule() {
        assert!(is_horizontal_rule("---"));
        assert!(is_horizontal_rule("***"));
        assert!(!is_horizontal_rule("--"));
    }

    #[test]
    fn test_list_item() {
        assert_eq!(parse_list_item("- hello"), Some("hello"));
        assert_eq!(parse_list_item("* world"), Some("world"));
        assert_eq!(parse_list_item("not a list"), None);
    }

    #[test]
    fn test_render_markdown_basic() {
        let style = MarkdownStyle::default();
        let lines = render_markdown("Hello **world**", &style);
        assert!(!lines.is_empty());
    }

    #[test]
    fn test_render_markdown_code_block() {
        let style = MarkdownStyle::default();
        let text = "```rust\nprintln!(\"hello\");\n```";
        let lines = render_markdown(text, &style);
        assert!(lines.len() >= 4);
    }

    #[test]
    fn test_render_inline_nested_bold_code() {
        let style = MarkdownStyle::default();
        let spans = render_inline("use `cargo build` to compile", &style);
        // Should have: "use ", "`cargo build`", " to compile"
        assert!(spans.len() >= 3);
        // The code span should have code_fg color
        let code_span = &spans[1];
        assert_eq!(code_span.style.fg, Some(style.code_fg));
    }

    #[test]
    fn test_render_inline_bold_with_nested_italic() {
        let style = MarkdownStyle::default();
        let spans = render_inline("text **bold *italic* end**", &style);
        // Bold span should contain italic within it
        let has_italic = spans
            .iter()
            .any(|s| s.style.add_modifier.contains(Modifier::ITALIC));
        let has_bold = spans
            .iter()
            .any(|s| s.style.add_modifier.contains(Modifier::BOLD));
        assert!(has_bold, "should have bold modifier");
        assert!(has_italic, "should have italic modifier nested inside bold");
    }

    #[test]
    fn test_render_inline_plain_text() {
        let style = MarkdownStyle::default();
        let spans = render_inline("just plain text", &style);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].style.fg, Some(style.text_fg));
    }
}
