use crate::app::{ChatMessage, MessageRole};
use crate::markdown::{MarkdownStyle, render_markdown};
use crate::theme::TuiTheme;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

/// 最大输入字符数
const MAX_INPUT_CHARS: usize = 4096;
/// 警告阈值百分比
const WARN_THRESHOLD: f64 = 0.85;

/// 简单的多行文本输入组件
/// 增强功能：命令历史、语法高亮、自动补全、字符计数、长度警告
#[derive(Debug, Clone)]
pub struct SimpleTextInput {
    /// 输入内容（按行存储）
    lines: Vec<String>,
    /// 当前行
    cursor_line: usize,
    /// 当前列
    cursor_col: usize,
    /// 命令历史
    history: Vec<String>,
    /// 历史导航索引（None 表示当前输入）
    history_index: Option<usize>,
    /// 保存当前输入（用于历史导航时恢复）
    saved_input: String,
    /// 自动补全候选
    autocomplete_candidates: Vec<String>,
    /// 当前选中的补全候选索引
    autocomplete_index: Option<usize>,
}

impl SimpleTextInput {
    #[must_use]
    pub fn new() -> Self {
        Self {
            lines: vec![String::new()],
            cursor_line: 0,
            cursor_col: 0,
            history: Vec::new(),
            history_index: None,
            saved_input: String::new(),
            autocomplete_candidates: Vec::new(),
            autocomplete_index: None,
        }
    }

    fn clamp_to_char_boundary(line: &str, col: usize) -> usize {
        if col >= line.len() {
            line.len()
        } else if line.is_char_boundary(col) {
            col
        } else {
            line.char_indices()
                .map(|(idx, _)| idx)
                .take_while(|&idx| idx < col)
                .last()
                .unwrap_or(0)
        }
    }

    fn previous_char_boundary(line: &str, col: usize) -> usize {
        let col = Self::clamp_to_char_boundary(line, col);
        line.char_indices()
            .map(|(idx, _)| idx)
            .take_while(|&idx| idx < col)
            .last()
            .unwrap_or(0)
    }

    fn next_char_boundary(line: &str, col: usize) -> usize {
        let col = Self::clamp_to_char_boundary(line, col);
        line.char_indices()
            .map(|(idx, _)| idx)
            .find(|&idx| idx > col)
            .unwrap_or(line.len())
    }

    fn char_offset_for_byte_col(line: &str, col: usize) -> usize {
        let col = Self::clamp_to_char_boundary(line, col);
        line[..col].chars().count()
    }

    fn byte_col_for_char_offset(line: &str, char_offset: usize) -> usize {
        line.char_indices()
            .nth(char_offset)
            .map_or(line.len(), |(idx, _)| idx)
    }

    fn cursor_char_offset(&self) -> usize {
        Self::char_offset_for_byte_col(&self.lines[self.cursor_line], self.cursor_col)
    }

    fn cursor_display_col(&self) -> usize {
        let line = &self.lines[self.cursor_line];
        let cursor_col = Self::clamp_to_char_boundary(line, self.cursor_col);
        UnicodeWidthStr::width(&line[..cursor_col])
    }

    /// 获取所有文本内容
    #[must_use]
    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    /// 检查是否为空
    pub fn is_empty(&self) -> bool {
        self.lines.iter().all(String::is_empty)
    }

    /// 清空输入
    pub fn clear(&mut self) {
        self.lines = vec![String::new()];
        self.cursor_line = 0;
        self.cursor_col = 0;
    }

    /// 粘贴文本（支持多行）
    pub fn paste_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let paste_lines: Vec<&str> = text.lines().collect();
        if paste_lines.len() == 1 {
            // 单行粘贴：插入到当前位置
            let line = paste_lines[0];
            self.cursor_col =
                Self::clamp_to_char_boundary(&self.lines[self.cursor_line], self.cursor_col);
            self.lines[self.cursor_line].insert_str(self.cursor_col, line);
            self.cursor_col += line.len();
        } else {
            self.cursor_col =
                Self::clamp_to_char_boundary(&self.lines[self.cursor_line], self.cursor_col);
            // 多行粘贴：拆分当前行并插入
            let rest = self.lines[self.cursor_line][self.cursor_col..].to_string();
            self.lines[self.cursor_line].truncate(self.cursor_col);

            // 插入第一行到当前位置
            self.lines[self.cursor_line].push_str(paste_lines[0]);

            // 插入中间行
            for &line in &paste_lines[1..paste_lines.len() - 1] {
                self.cursor_line += 1;
                self.lines.insert(self.cursor_line, line.to_string());
            }

            // 插入最后一行
            self.cursor_line += 1;
            let last_line = paste_lines.last().unwrap_or(&"");
            self.lines
                .insert(self.cursor_line, format!("{}{}", last_line, rest));
            self.cursor_col = last_line.len();
        }
    }

    /// 复制全部文本到剪贴板
    pub fn copy_all_to_clipboard(&self) -> Result<(), crate::clipboard::ClipboardError> {
        crate::clipboard::copy_to_clipboard(&self.text())
    }

    /// 处理字符输入
    pub fn input_char(&mut self, c: char) {
        self.cursor_col =
            Self::clamp_to_char_boundary(&self.lines[self.cursor_line], self.cursor_col);
        self.lines[self.cursor_line].insert(self.cursor_col, c);
        self.cursor_col += c.len_utf8();
    }

    /// 处理退格键
    pub fn backspace(&mut self) {
        if self.cursor_col > 0 {
            self.cursor_col =
                Self::clamp_to_char_boundary(&self.lines[self.cursor_line], self.cursor_col);
            let prev_col =
                Self::previous_char_boundary(&self.lines[self.cursor_line], self.cursor_col);
            self.lines[self.cursor_line].drain(prev_col..self.cursor_col);
            self.cursor_col = prev_col;
        } else if self.cursor_line > 0 {
            // 合并到上一行
            let current_line = self.lines.remove(self.cursor_line);
            self.cursor_line -= 1;
            self.cursor_col = self.lines[self.cursor_line].len();
            self.lines[self.cursor_line].push_str(&current_line);
        }
    }

    /// 处理删除键
    pub fn delete(&mut self) {
        self.cursor_col =
            Self::clamp_to_char_boundary(&self.lines[self.cursor_line], self.cursor_col);
        if self.cursor_col < self.lines[self.cursor_line].len() {
            let next_col = Self::next_char_boundary(&self.lines[self.cursor_line], self.cursor_col);
            self.lines[self.cursor_line].drain(self.cursor_col..next_col);
        } else if self.cursor_line < self.lines.len() - 1 {
            // 合并下一行
            let next_line = self.lines.remove(self.cursor_line + 1);
            self.lines[self.cursor_line].push_str(&next_line);
        }
    }

    /// 处理回车键（插入新行）
    pub fn insert_newline(&mut self) {
        self.cursor_col =
            Self::clamp_to_char_boundary(&self.lines[self.cursor_line], self.cursor_col);
        let rest = self.lines[self.cursor_line][self.cursor_col..].to_string();
        self.lines[self.cursor_line].truncate(self.cursor_col);
        self.cursor_line += 1;
        self.cursor_col = 0;
        self.lines.insert(self.cursor_line, rest);
    }

    /// 光标上移
    pub fn cursor_up(&mut self) {
        if self.cursor_line > 0 {
            let char_offset = self.cursor_char_offset();
            self.cursor_line -= 1;
            self.cursor_col =
                Self::byte_col_for_char_offset(&self.lines[self.cursor_line], char_offset);
        }
    }

    /// 光标下移
    pub fn cursor_down(&mut self) {
        if self.cursor_line < self.lines.len() - 1 {
            let char_offset = self.cursor_char_offset();
            self.cursor_line += 1;
            self.cursor_col =
                Self::byte_col_for_char_offset(&self.lines[self.cursor_line], char_offset);
        }
    }

    /// 光标左移
    pub fn cursor_left(&mut self) {
        if self.cursor_col > 0 {
            self.cursor_col =
                Self::previous_char_boundary(&self.lines[self.cursor_line], self.cursor_col);
        } else if self.cursor_line > 0 {
            self.cursor_line -= 1;
            self.cursor_col = self.lines[self.cursor_line].len();
        }
    }

    /// 光标右移
    pub fn cursor_right(&mut self) {
        if self.cursor_col < self.lines[self.cursor_line].len() {
            self.cursor_col =
                Self::next_char_boundary(&self.lines[self.cursor_line], self.cursor_col);
        } else if self.cursor_line < self.lines.len() - 1 {
            self.cursor_line += 1;
            self.cursor_col = 0;
        }
    }

    /// Move cursor to the start of the input.
    pub fn move_to_start(&mut self) {
        self.cursor_line = 0;
        self.cursor_col = 0;
    }

    /// Move cursor to the end of the input.
    pub fn move_to_end(&mut self) {
        self.cursor_line = self.lines.len().saturating_sub(1);
        self.cursor_col = self.lines[self.cursor_line].len();
    }

    /// 历史导航：上一条命令
    pub fn history_up(&mut self) {
        if self.history.is_empty() {
            return;
        }

        match self.history_index {
            None => {
                // 保存当前输入
                self.saved_input = self.text();
                self.history_index = Some(self.history.len() - 1);
                let entry = self.history[self.history.len() - 1].clone();
                self.set_text(&entry);
            }
            Some(idx) if idx > 0 => {
                self.history_index = Some(idx - 1);
                let entry = self.history[idx - 1].clone();
                self.set_text(&entry);
            }
            _ => {}
        }
    }

    pub fn history_down(&mut self) {
        match self.history_index {
            Some(idx) if idx < self.history.len() - 1 => {
                self.history_index = Some(idx + 1);
                let entry = self.history[idx + 1].clone();
                self.set_text(&entry);
            }
            Some(_) => {
                // 恢复保存的输入
                self.history_index = None;
                let saved = self.saved_input.clone();
                self.set_text(&saved);
            }
            None => {}
        }
    }

    /// 提交当前输入到历史
    pub fn submit_to_history(&mut self) {
        let text = self.text();
        if !text.is_empty() && (self.history.is_empty() || self.history.last() != Some(&text)) {
            self.history.push(text);
        }
        self.history_index = None;
        self.saved_input.clear();
    }

    /// 设置文本内容
    fn set_text(&mut self, text: &str) {
        self.lines = text.lines().map(String::from).collect();
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.cursor_line = self.lines.len() - 1;
        self.cursor_col = self.lines[self.cursor_line].len();
    }

    /// 获取当前文本的语法高亮
    #[must_use]
    pub fn syntax_highlight(&self, theme: &TuiTheme) -> Vec<Vec<(String, Style)>> {
        let mut result = Vec::new();

        for line in &self.lines {
            let mut spans = Vec::new();
            let trimmed = line.trim();

            if trimmed.starts_with(':') {
                // 命令高亮
                let cmd_end = trimmed.find(' ').unwrap_or(trimmed.len());
                let (cmd, rest) = trimmed.split_at(cmd_end);
                spans.push((
                    cmd.to_string(),
                    Style::default()
                        .fg(theme.highlight_fg)
                        .add_modifier(Modifier::BOLD),
                ));
                if !rest.is_empty() {
                    spans.push((rest.to_string(), Style::default().fg(theme.fg)));
                }
            } else if trimmed.starts_with('#') {
                // 注释高亮
                spans.push((line.clone(), Style::default().fg(theme.disabled_fg)));
            } else if trimmed.contains("```") {
                // 代码块高亮
                spans.push((line.clone(), Style::default().fg(theme.warning_fg)));
            } else {
                // 普通文本
                spans.push((line.clone(), Style::default().fg(theme.fg)));
            }

            result.push(spans);
        }

        result
    }

    /// 更新自动补全候选
    pub fn update_autocomplete(&mut self) {
        let text = self.text();
        let commands = vec![
            ":help", ":model", ":memory", ":tool", ":status", ":history", ":stress", ":setup",
            ":clear", ":q",
        ];

        if text.starts_with(':') {
            self.autocomplete_candidates = commands
                .iter()
                .filter(|cmd| cmd.starts_with(&text))
                .map(std::string::ToString::to_string)
                .collect();
            if self.autocomplete_candidates.is_empty() {
                self.autocomplete_index = None;
            } else if self.autocomplete_index.is_none() {
                self.autocomplete_index = Some(0);
            }
        } else {
            self.autocomplete_candidates.clear();
            self.autocomplete_index = None;
        }
    }

    /// 获取当前自动补全建议
    #[must_use]
    pub fn get_autocomplete_suggestion(&self) -> Option<&str> {
        self.autocomplete_index
            .and_then(|idx| self.autocomplete_candidates.get(idx))
            .map(std::string::String::as_str)
    }

    /// 应用当前自动补全
    pub fn apply_autocomplete(&mut self) {
        if let Some(suggestion) = self.get_autocomplete_suggestion() {
            let suggestion = suggestion.to_string();
            self.set_text(&suggestion);
            self.autocomplete_candidates.clear();
            self.autocomplete_index = None;
        }
    }

    /// 切换到下一个自动补全候选
    pub fn next_autocomplete(&mut self) {
        if !self.autocomplete_candidates.is_empty() {
            self.autocomplete_index = Some(
                self.autocomplete_index
                    .map_or(0, |idx| (idx + 1) % self.autocomplete_candidates.len()),
            );
        }
    }

    /// 获取字符数（不含空白）
    #[must_use]
    pub fn char_count(&self) -> usize {
        self.text().chars().filter(|c| !c.is_whitespace()).count()
    }

    /// 获取总字符数（含空白）
    #[must_use]
    pub fn total_char_count(&self) -> usize {
        self.text().chars().count()
    }

    /// 是否已达到最大输入限制
    #[must_use]
    pub fn is_at_limit(&self) -> bool {
        self.total_char_count() >= MAX_INPUT_CHARS
    }

    /// 获取输入限制警告信息（接近或超过限制时返回 Some）
    #[must_use]
    pub fn limit_warning(&self) -> Option<String> {
        let count = self.total_char_count();
        let ratio = count as f64 / MAX_INPUT_CHARS as f64;
        if count >= MAX_INPUT_CHARS {
            Some(format!(
                "\u{26a0} Max input limit ({}/{})",
                count, MAX_INPUT_CHARS
            ))
        } else if ratio >= WARN_THRESHOLD {
            let remaining = MAX_INPUT_CHARS - count;
            Some(format!(
                "\u{26a0} Approaching limit ({} chars remaining)",
                remaining
            ))
        } else {
            None
        }
    }

    /// 带限制的字符输入（超出限制时拒绝输入）
    pub fn input_char_limited(&mut self, c: char) -> bool {
        if self.is_at_limit() {
            return false;
        }
        self.input_char(c);
        true
    }

    /// 获取光标位置（用于渲染）
    #[must_use]
    pub fn cursor_position(&self) -> (usize, usize) {
        (self.cursor_line, self.cursor_col)
    }

    /// 获取行数
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// 获取指定行的内容
    #[must_use]
    pub fn line(&self, index: usize) -> &str {
        &self.lines[index]
    }

    /// 渲染输入组件，返回光标在屏幕上的位置
    pub fn render(
        &mut self,
        area: Rect,
        frame: &mut Frame,
        is_focused: bool,
        mode_hint: &str,
        theme: &TuiTheme,
    ) -> Option<(u16, u16)> {
        // 主题感知的颜色
        let input_fg = if is_focused {
            theme.border_active_fg
        } else {
            theme.disabled_fg
        };
        let input_style = Style::default().fg(input_fg);

        // 更新自动补全
        self.update_autocomplete();

        // 构建带语法高亮的内容
        let highlighted = self.syntax_highlight(theme);
        let mut lines: Vec<Line> = Vec::new();

        for spans in &highlighted {
            let line_spans: Vec<Span> = spans
                .iter()
                .map(|(text, style)| Span::styled(text.clone(), *style))
                .collect();
            lines.push(Line::from(line_spans));
        }

        // 添加自动补全提示
        if is_focused && let Some(suggestion) = self.get_autocomplete_suggestion() {
            let current_text = self.text();
            if !current_text.is_empty() && suggestion != current_text {
                lines.push(Line::from(vec![
                    Span::styled("  \u{2192} ", Style::default().fg(theme.fg_secondary)),
                    Span::styled(
                        suggestion[current_text.len()..].to_string(),
                        Style::default()
                            .fg(theme.fg_secondary)
                            .add_modifier(Modifier::ITALIC),
                    ),
                ]));
            }
        }

        // 接近输入限制时显示醒目警告行
        if self.is_at_limit() {
            lines.push(Line::from(Span::styled(
                format!("  \u{26a0} Max input limit ({MAX_INPUT_CHARS} chars)"),
                Style::default()
                    .fg(theme.error_fg)
                    .add_modifier(Modifier::BOLD),
            )));
        }

        // 构建标题（包含字符数、模式和限制警告）
        let char_count = self.char_count();
        let mode_icon = match mode_hint {
            "CMD" => "\u{2699}",
            "" => "\u{270f}", // 默认就绪状态：铅笔图标
            _ => "\u{25ce}",
        };
        let title = if let Some(warning) = self.limit_warning() {
            format!(" {mode_icon} {mode_hint} [{char_count}] {warning} ")
        } else if char_count > 0 {
            format!(" {mode_icon} {mode_hint} [{char_count} chars] ")
        } else {
            format!(" {mode_icon} {mode_hint} ")
        };

        let input = Paragraph::new(lines)
            .style(input_style)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(title)
                    .border_style(Style::default().fg(if is_focused {
                        theme.border_active_fg
                    } else {
                        theme.disabled_fg
                    })),
            )
            .wrap(Wrap { trim: false });

        frame.render_widget(input, area);

        // 返回光标位置
        if is_focused {
            let inner_x = area.x + 1; // 左边框
            let inner_y = area.y + 1; // 上边框
            let cursor_x = inner_x + u16::try_from(self.cursor_display_col()).unwrap_or(u16::MAX);
            let cursor_y = inner_y + u16::try_from(self.cursor_line).unwrap_or(u16::MAX);

            // 确保光标在区域内
            if cursor_x < area.x + area.width - 1 && cursor_y < area.y + area.height - 1 {
                Some((cursor_x, cursor_y))
            } else {
                None
            }
        } else {
            None
        }
    }
}

impl Default for SimpleTextInput {
    fn default() -> Self {
        Self::new()
    }
}

/// Chat 面板，管理聊天消息的显示和输入
#[derive(Debug)]
pub struct ChatPanel {
    /// 聊天消息列表
    pub messages: Vec<ChatMessage>,
    /// 输入组件
    pub input: SimpleTextInput,
    /// 滚动偏移量
    pub scroll_offset: usize,
    /// 是否自动滚动
    pub auto_scroll: bool,
    /// 是否正在 streaming
    pub is_streaming: bool,
}

impl ChatPanel {
    #[must_use]
    pub fn new() -> Self {
        Self {
            messages: Vec::new(),
            input: SimpleTextInput::new(),
            scroll_offset: 0,
            auto_scroll: true,
            is_streaming: false,
        }
    }

    /// 添加用户消息
    pub fn add_user_message(&mut self, content: String) {
        self.messages.push(ChatMessage {
            role: MessageRole::User,
            content,
            timestamp: std::time::Instant::now(),
        });
        self.auto_scroll = true;
        if self.auto_scroll && !self.messages.is_empty() {
            self.scroll_offset = self.messages.len().saturating_sub(1);
        }
    }

    /// 添加系统消息
    pub fn add_system_message(&mut self, content: String) {
        self.messages.push(ChatMessage {
            role: MessageRole::System,
            content,
            timestamp: std::time::Instant::now(),
        });
        self.auto_scroll = true;
    }

    /// 添加助手消息
    pub fn add_assistant_message(&mut self, content: String) {
        self.messages.push(ChatMessage {
            role: MessageRole::Assistant,
            content,
            timestamp: std::time::Instant::now(),
        });
        self.auto_scroll = true;
    }

    /// 开始新的助手响应（streaming 开始时调用）
    pub fn start_assistant_response(&mut self) {
        self.messages.push(ChatMessage {
            role: MessageRole::Assistant,
            content: String::new(),
            timestamp: std::time::Instant::now(),
        });
        self.is_streaming = true;
        self.auto_scroll = true;
    }

    /// 追加 streaming token 到最新的助手消息
    pub fn append_stream_token(&mut self, token: &str) {
        if let Some(last) = self.messages.last_mut()
            && last.role == MessageRole::Assistant
        {
            last.content.push_str(token);
            if self.auto_scroll {
                self.scroll_to_bottom();
            }
        }
    }

    /// 完成 streaming
    pub fn finish_streaming(&mut self) {
        self.is_streaming = false;
    }

    /// 发送消息，返回消息内容（如果非空）
    pub fn send_message(&mut self) -> Option<String> {
        let message = self.input.text().trim().to_string();
        if message.is_empty() {
            None
        } else {
            self.add_user_message(message.clone());
            self.input.clear();
            self.auto_scroll = true;
            Some(message)
        }
    }

    /// 清空所有消息
    pub fn clear_messages(&mut self) {
        self.messages.clear();
        self.scroll_offset = 0;
        self.auto_scroll = true;
    }

    /// 向上滚动
    pub fn scroll_up(&mut self) {
        if self.scroll_offset > 0 {
            self.scroll_offset -= 1;
            self.auto_scroll = false;
        }
    }

    /// 向下滚动
    pub fn scroll_down(&mut self) {
        let max_offset = self.messages.len().saturating_sub(1);
        if self.scroll_offset < max_offset {
            self.scroll_offset += 1;
            // 如果滚动到底部，重新启用自动滚动
            if self.scroll_offset >= max_offset {
                self.auto_scroll = true;
            }
        }
    }

    /// 滚动到顶部
    pub fn scroll_to_top(&mut self) {
        self.scroll_offset = 0;
        self.auto_scroll = false;
    }

    /// 滚动到底部
    pub fn scroll_to_bottom(&mut self) {
        if !self.messages.is_empty() {
            self.scroll_offset = self.messages.len().saturating_sub(1);
            self.auto_scroll = true;
        }
    }

    /// 获取消息数量
    #[must_use]
    pub fn message_count(&self) -> usize {
        self.messages.len()
    }

    /// 渲染单条消息（Assistant 消息使用 Markdown 渲染）
    fn render_message(
        message: &ChatMessage,
        md_style: &MarkdownStyle,
        theme: &TuiTheme,
    ) -> ListItem<'static> {
        let (prefix, style) = match message.role {
            MessageRole::User => ("\u{2192} You", Style::default().fg(theme.mode_insert_fg)),
            MessageRole::Assistant => ("\u{2190} AI", Style::default().fg(theme.success_fg)),
            MessageRole::System => ("\u{2699} System", Style::default().fg(theme.warning_fg)),
            MessageRole::Tool => ("\u{2692} Tool", Style::default().fg(theme.info_fg)),
        };

        let mut lines: Vec<Line<'static>> = Vec::new();

        // 消息头（角色标识）
        lines.push(Line::from(vec![Span::styled(
            format!("[{prefix}] "),
            style.add_modifier(Modifier::BOLD),
        )]));

        // 消息内容：Assistant 使用 Markdown，其他使用纯文本
        if message.role == MessageRole::Assistant {
            let md_lines = render_markdown(&message.content, md_style);
            for md_line in md_lines {
                lines.push(md_line);
            }
        } else {
            for line in message.content.lines() {
                lines.push(Line::from(vec![Span::raw(format!("  {line}"))]));
            }
        }

        // 空行分隔
        lines.push(Line::from(""));

        ListItem::new(lines)
    }

    /// 渲染整个 Chat 面板
    pub fn render(
        &mut self,
        area: Rect,
        frame: &mut Frame,
        is_insert_mode: bool,
        mode_hint: &str,
        theme: &TuiTheme,
    ) {
        use ratatui::layout::{Constraint, Direction, Layout};

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(3)])
            .split(area);

        // 渲染消息列表（带 Markdown 支持）
        let md_style = MarkdownStyle::from_theme(theme);
        self.render_messages(chunks[0], frame, &md_style, theme);

        // 渲染输入区域
        let cursor_pos = self
            .input
            .render(chunks[1], frame, is_insert_mode, mode_hint, theme);

        // 设置光标位置
        if let Some((x, y)) = cursor_pos {
            frame.set_cursor_position((x, y));
        }
    }

    /// 渲染消息列表
    fn render_messages(
        &self,
        area: Rect,
        frame: &mut Frame,
        md_style: &MarkdownStyle,
        theme: &TuiTheme,
    ) {
        let visible_height = area.height.saturating_sub(2) as usize;

        // 计算可见范围
        let total_messages = self.messages.len();
        let (start, _end) = if total_messages <= visible_height {
            (0, total_messages)
        } else {
            let max_start = total_messages.saturating_sub(visible_height);
            let start = self.scroll_offset.min(max_start);
            (start, (start + visible_height).min(total_messages))
        };

        // 生成消息列表项
        let items: Vec<ListItem> = self
            .messages
            .iter()
            .skip(start)
            .take(visible_height)
            .map(|m| Self::render_message(m, md_style, theme))
            .collect();

        let streaming_indicator = if self.is_streaming {
            " \u{25cf} streaming"
        } else {
            ""
        };

        let visible_range = format!("{}/{}", (start + 1).min(total_messages), total_messages);
        let title = format!(" Chat ({visible_range}){streaming_indicator} ");

        let messages_list = List::new(items).block(
            Block::default()
                .borders(Borders::ALL)
                .title(title)
                .border_style(Style::default().fg(if self.is_streaming {
                    theme.success_fg
                } else {
                    theme.border_fg
                })),
        );

        frame.render_widget(messages_list, area);
    }
}

impl Default for ChatPanel {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_simple_text_input_new() {
        let input = SimpleTextInput::new();
        assert!(input.is_empty());
        assert_eq!(input.text(), "");
        assert_eq!(input.line_count(), 1);
    }

    #[test]
    fn test_simple_text_input_char() {
        let mut input = SimpleTextInput::new();
        input.input_char('h');
        input.input_char('i');
        assert_eq!(input.text(), "hi");
        assert_eq!(input.cursor_position(), (0, 2));
    }

    #[test]
    fn test_simple_text_input_accepts_multibyte_chars() {
        let mut input = SimpleTextInput::new();
        input.input_char('你');
        input.input_char('好');
        assert_eq!(input.text(), "你好");
    }

    #[test]
    fn test_simple_text_input_moves_across_multibyte_boundaries() {
        let mut input = SimpleTextInput::new();
        input.paste_text("你好");
        input.cursor_left();
        input.input_char('呀');
        assert_eq!(input.text(), "你呀好");
    }

    #[test]
    fn test_simple_text_input_backspace() {
        let mut input = SimpleTextInput::new();
        input.input_char('a');
        input.input_char('b');
        input.backspace();
        assert_eq!(input.text(), "a");
        assert_eq!(input.cursor_position(), (0, 1));
    }

    #[test]
    fn test_simple_text_input_newline() {
        let mut input = SimpleTextInput::new();
        input.input_char('a');
        input.insert_newline();
        input.input_char('b');
        assert_eq!(input.text(), "a\nb");
        assert_eq!(input.line_count(), 2);
        assert_eq!(input.cursor_position(), (1, 1));
    }

    #[test]
    fn test_simple_text_input_backspace_merge_lines() {
        let mut input = SimpleTextInput::new();
        input.input_char('a');
        input.insert_newline();
        input.input_char('b');
        input.cursor_up();
        input.cursor_right(); // 移到行尾
        input.backspace(); // 应该合并行
        assert_eq!(input.text(), "ab");
    }

    #[test]
    fn test_simple_text_input_navigation() {
        let mut input = SimpleTextInput::new();
        input.input_char('a');
        input.insert_newline();
        input.input_char('b');
        input.insert_newline();
        input.input_char('c');

        // 光标在 (2, 1)
        assert_eq!(input.cursor_position(), (2, 1));

        input.cursor_up();
        assert_eq!(input.cursor_position(), (1, 1));

        input.cursor_up();
        assert_eq!(input.cursor_position(), (0, 1));

        // 到顶部了，不能再上移
        input.cursor_up();
        assert_eq!(input.cursor_position(), (0, 1));
    }

    #[test]
    fn test_simple_text_input_clear() {
        let mut input = SimpleTextInput::new();
        input.input_char('a');
        input.insert_newline();
        input.input_char('b');
        input.clear();
        assert!(input.is_empty());
        assert_eq!(input.line_count(), 1);
    }

    #[test]
    fn test_chat_panel_new() {
        let panel = ChatPanel::new();
        assert!(panel.messages.is_empty());
        assert!(panel.auto_scroll);
        assert!(!panel.is_streaming);
        assert_eq!(panel.scroll_offset, 0);
    }

    #[test]
    fn test_chat_panel_send_message() {
        let mut panel = ChatPanel::new();
        panel.input.input_char('h');
        panel.input.input_char('i');

        let msg = panel.send_message();
        assert_eq!(msg, Some("hi".to_string()));
        assert_eq!(panel.message_count(), 1);
        assert_eq!(panel.messages[0].role, MessageRole::User);
        assert!(panel.input.is_empty());
    }

    #[test]
    fn test_chat_panel_send_empty_message() {
        let mut panel = ChatPanel::new();
        let msg = panel.send_message();
        assert_eq!(msg, None);
        assert_eq!(panel.message_count(), 0);
    }

    #[test]
    fn test_chat_panel_streaming() {
        let mut panel = ChatPanel::new();
        panel.start_assistant_response();
        assert!(panel.is_streaming);
        assert_eq!(panel.message_count(), 1);

        panel.append_stream_token("Hello");
        panel.append_stream_token(" world");
        assert_eq!(panel.messages[0].content, "Hello world");

        panel.finish_streaming();
        assert!(!panel.is_streaming);
    }

    #[test]
    fn test_chat_panel_scroll() {
        let mut panel = ChatPanel::new();

        // 添加多条消息
        for i in 0..10 {
            panel.add_user_message(format!("msg {}", i));
        }

        assert_eq!(panel.scroll_offset, 9); // auto_scroll 到底部
        assert!(panel.auto_scroll);

        panel.scroll_up();
        assert_eq!(panel.scroll_offset, 8);
        assert!(!panel.auto_scroll);

        panel.scroll_to_top();
        assert_eq!(panel.scroll_offset, 0);

        panel.scroll_to_bottom();
        assert_eq!(panel.scroll_offset, 9);
        assert!(panel.auto_scroll);
    }

    #[test]
    fn test_chat_panel_clear() {
        let mut panel = ChatPanel::new();
        panel.add_user_message("test".to_string());
        panel.add_assistant_message("response".to_string());
        assert_eq!(panel.message_count(), 2);

        panel.clear_messages();
        assert_eq!(panel.message_count(), 0);
    }

    #[test]
    fn test_chat_panel_multiline_input() {
        let mut panel = ChatPanel::new();
        panel.input.input_char('l');
        panel.input.input_char('i');
        panel.input.input_char('n');
        panel.input.input_char('e');
        panel.input.insert_newline();
        panel.input.input_char('2');

        let msg = panel.send_message();
        assert_eq!(msg, Some("line\n2".to_string()));
    }

    #[test]
    fn test_input_limit_warning_none_when_small() {
        let mut input = SimpleTextInput::new();
        for c in "hello world".chars() {
            input.input_char(c);
        }
        assert!(input.limit_warning().is_none());
        assert!(!input.is_at_limit());
    }

    #[test]
    fn test_input_limit_warning_near_limit() {
        let mut input = SimpleTextInput::new();
        // Fill to just above 85% of 4096 = 3481 chars
        for i in 0..3500 {
            input.input_char((b'a' + (i % 26) as u8) as char);
        }
        let warning = input.limit_warning();
        assert!(warning.is_some());
        assert!(warning.unwrap().contains("Approaching limit"));
        assert!(!input.is_at_limit());
    }

    #[test]
    fn test_input_at_limit_rejects_chars() {
        let mut input = SimpleTextInput::new();
        // Fill to exactly MAX_INPUT_CHARS
        for i in 0..MAX_INPUT_CHARS {
            input.input_char((b'a' + (i % 26) as u8) as char);
        }
        assert!(input.is_at_limit());
        // input_char_limited should reject further input
        assert!(!input.input_char_limited('z'));
        assert_eq!(input.total_char_count(), MAX_INPUT_CHARS);
    }

    #[test]
    fn test_input_char_limited_accepts_when_under() {
        let mut input = SimpleTextInput::new();
        assert!(input.input_char_limited('a'));
        assert_eq!(input.total_char_count(), 1);
    }
}
