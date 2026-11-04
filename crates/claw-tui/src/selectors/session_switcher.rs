//! 会话切换器组件
//!
//! 提供交互式会话切换功能，支持：
//! - 会话列表（最近使用排序）
//! - 会话预览（最后 N 条消息）
//! - 搜索过滤
//! - 快捷键切换

use crate::fuzzy::FuzzyMatcher;
use crate::overlay::OverlayState;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Widget};

/// 会话信息
#[derive(Debug, Clone)]
pub struct SessionInfo {
    /// 会话 ID
    pub id: String,
    /// 会话名称
    pub name: String,
    /// 最后消息预览
    pub preview: String,
    /// 消息数量
    pub message_count: usize,
    /// 最后活动时间（Unix 时间戳）
    pub last_active: u64,
}

/// 会话切换器动作
#[derive(Debug, Clone, PartialEq)]
pub enum SessionSwitcherAction {
    /// 无操作
    None,
    /// 切换到会话
    SwitchTo(String),
    /// 创建新会话
    NewSession,
    /// 取消
    Cancel,
}

/// 会话切换器组件
#[derive(Debug)]
pub struct SessionSwitcher {
    /// 所有会话
    sessions: Vec<SessionInfo>,
    /// 当前过滤后的会话索引
    filtered_indices: Vec<usize>,
    /// 搜索查询
    search_query: String,
    /// 当前选中索引
    selected_index: usize,
    /// 是否打开
    is_open: bool,
    /// 模糊匹配器
    matcher: FuzzyMatcher,
    /// 浮层状态
    overlay: OverlayState,
    /// 当前活跃会话 ID
    active_session_id: Option<String>,
}

impl SessionSwitcher {
    /// 创建新的会话切换器
    #[must_use]
    pub fn new() -> Self {
        Self {
            sessions: Vec::new(),
            filtered_indices: Vec::new(),
            search_query: String::new(),
            selected_index: 0,
            is_open: false,
            matcher: FuzzyMatcher::new(),
            overlay: OverlayState::modal("Session Switcher".to_string()),
            active_session_id: None,
        }
    }

    /// 设置会话列表
    pub fn set_sessions(&mut self, sessions: Vec<SessionInfo>) {
        // 按最后活动时间排序（最近的在前）
        let mut sorted = sessions;
        sorted.sort_by_key(|b| std::cmp::Reverse(b.last_active));
        self.sessions = sorted;
        self.update_filter();
    }

    /// 设置当前活跃会话
    pub fn set_active_session(&mut self, session_id: Option<String>) {
        self.active_session_id = session_id;
    }

    /// 打开切换器
    pub fn open(&mut self) {
        self.is_open = true;
        self.search_query.clear();
        self.selected_index = 0;
        self.update_filter();
        self.overlay.open();
    }

    /// 关闭切换器
    pub fn close(&mut self) {
        self.is_open = false;
        self.overlay.close();
    }

    /// 是否打开
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.is_open
    }

    /// 获取当前选中的会话
    #[must_use]
    pub fn selected_session(&self) -> Option<&SessionInfo> {
        if self.selected_index < self.filtered_indices.len() {
            let idx = self.filtered_indices[self.selected_index];
            Some(&self.sessions[idx])
        } else {
            None
        }
    }

    /// 处理键盘输入
    pub fn handle_key(&mut self, key: char) -> SessionSwitcherAction {
        if !self.is_open {
            return SessionSwitcherAction::None;
        }

        match key {
            // 上移
            'k' | '↑' => {
                self.move_up();
                SessionSwitcherAction::None
            }
            // 下移
            'j' | '↓' => {
                self.move_down();
                SessionSwitcherAction::None
            }
            // 确认
            '\n' | '\r' => {
                if let Some(session) = self.selected_session() {
                    let session_id = session.id.clone();
                    self.close();
                    SessionSwitcherAction::SwitchTo(session_id)
                } else {
                    SessionSwitcherAction::None
                }
            }
            // 取消
            '\x1b' => {
                self.close();
                SessionSwitcherAction::Cancel
            }
            // 新建会话
            'n' => {
                self.close();
                SessionSwitcherAction::NewSession
            }
            // 退格
            '\x7f' | '\x08' => {
                self.search_query.pop();
                self.update_filter();
                SessionSwitcherAction::None
            }
            // 其他字符
            _ => {
                if !key.is_control() {
                    self.search_query.push(key);
                    self.update_filter();
                }
                SessionSwitcherAction::None
            }
        }
    }

    /// 处理特殊键
    pub fn handle_special_key(&mut self, key: &str) -> SessionSwitcherAction {
        if !self.is_open {
            return SessionSwitcherAction::None;
        }

        match key {
            "up" => {
                self.move_up();
                SessionSwitcherAction::None
            }
            "down" => {
                self.move_down();
                SessionSwitcherAction::None
            }
            "enter" => {
                if let Some(session) = self.selected_session() {
                    let session_id = session.id.clone();
                    self.close();
                    SessionSwitcherAction::SwitchTo(session_id)
                } else {
                    SessionSwitcherAction::None
                }
            }
            "esc" => {
                self.close();
                SessionSwitcherAction::Cancel
            }
            "backspace" => {
                self.search_query.pop();
                self.update_filter();
                SessionSwitcherAction::None
            }
            _ => SessionSwitcherAction::None,
        }
    }

    /// 上移选择
    fn move_up(&mut self) {
        if self.selected_index > 0 {
            self.selected_index -= 1;
        } else if !self.filtered_indices.is_empty() {
            self.selected_index = self.filtered_indices.len() - 1;
        }
    }

    /// 下移选择
    fn move_down(&mut self) {
        if !self.filtered_indices.is_empty() {
            self.selected_index = (self.selected_index + 1) % self.filtered_indices.len();
        }
    }

    /// 更新过滤结果
    fn update_filter(&mut self) {
        if self.search_query.is_empty() {
            self.filtered_indices = (0..self.sessions.len()).collect();
        } else {
            self.filtered_indices = self
                .sessions
                .iter()
                .enumerate()
                .filter(|(_, session)| {
                    self.matcher
                        .match_pattern(&self.search_query, &session.name)
                        .is_some()
                        || self
                            .matcher
                            .match_pattern(&self.search_query, &session.preview)
                            .is_some()
                })
                .map(|(idx, _)| idx)
                .collect();
        }

        // 确保选中索引在有效范围内
        if self.selected_index >= self.filtered_indices.len() {
            self.selected_index = self.filtered_indices.len().saturating_sub(1);
        }
    }

    /// 渲染切换器
    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.is_open {
            return;
        }

        // 计算居中区域
        let popup_area = self.centered_rect(70, 80, area);

        // 清除底层内容
        Clear.render(popup_area, buf);

        // 创建布局
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3), // 搜索框
                Constraint::Min(8),    // 会话列表
                Constraint::Length(4), // 预览区
                Constraint::Length(1), // 状态栏
            ])
            .split(popup_area);

        // 渲染搜索框
        self.render_search_box(chunks[0], buf);

        // 渲染会话列表
        self.render_session_list(chunks[1], buf);

        // 渲染预览区
        self.render_preview(chunks[2], buf);

        // 渲染状态栏
        self.render_status_bar(chunks[3], buf);
    }

    /// 渲染搜索框
    fn render_search_box(&self, area: Rect, buf: &mut Buffer) {
        let search_text = format!("🔍 {}", self.search_query);
        let paragraph = Paragraph::new(search_text)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Cyan))
                    .title(" Search Session "),
            )
            .style(Style::default().fg(Color::White));
        paragraph.render(area, buf);
    }

    /// 渲染会话列表
    fn render_session_list(&self, area: Rect, buf: &mut Buffer) {
        let items: Vec<ListItem> = self
            .filtered_indices
            .iter()
            .enumerate()
            .map(|(i, &idx)| {
                let session = &self.sessions[idx];
                let is_active = self
                    .active_session_id
                    .as_ref()
                    .is_some_and(|id| id == &session.id);

                let style = if i == self.selected_index {
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else if is_active {
                    Style::default()
                        .fg(Color::Green)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::White)
                };

                let prefix = if i == self.selected_index {
                    "▶ "
                } else if is_active {
                    "● "
                } else {
                    "  "
                };

                let name = if is_active {
                    format!("{} (active)", session.name)
                } else {
                    session.name.clone()
                };

                let msg_count = format!(" [{} msgs]", session.message_count);

                let line = Line::from(vec![
                    Span::styled(prefix, style),
                    Span::styled(name, style),
                    Span::styled(msg_count, Style::default().fg(Color::DarkGray)),
                ]);
                ListItem::new(line)
            })
            .collect();

        let list = List::new(items).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::DarkGray))
                .title(format!(
                    " Sessions ({}/{}) ",
                    self.filtered_indices.len(),
                    self.sessions.len()
                )),
        );
        list.render(area, buf);
    }

    /// 渲染预览区
    fn render_preview(&self, area: Rect, buf: &mut Buffer) {
        let preview_text = if let Some(session) = self.selected_session() {
            if session.preview.is_empty() {
                "  No messages yet".to_string()
            } else {
                format!("  {}", session.preview)
            }
        } else {
            "  Select a session to preview".to_string()
        };

        let paragraph = Paragraph::new(preview_text)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::DarkGray))
                    .title(" Preview "),
            )
            .style(Style::default().fg(Color::Gray))
            .wrap(ratatui::widgets::Wrap { trim: true });
        paragraph.render(area, buf);
    }

    /// 渲染状态栏
    fn render_status_bar(&self, area: Rect, buf: &mut Buffer) {
        let status = if self.filtered_indices.is_empty() {
            " No matches".to_string()
        } else {
            format!(
                " ↑↓: Navigate | Enter: Switch | n: New | Esc: Cancel | {} sessions",
                self.sessions.len()
            )
        };

        let paragraph = Paragraph::new(status).style(Style::default().fg(Color::DarkGray));
        paragraph.render(area, buf);
    }

    /// 计算居中区域
    fn centered_rect(&self, percent_x: u16, percent_y: u16, r: Rect) -> Rect {
        let popup_layout = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Percentage((100 - percent_y) / 2),
                Constraint::Percentage(percent_y),
                Constraint::Percentage((100 - percent_y) / 2),
            ])
            .split(r);

        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage((100 - percent_x) / 2),
                Constraint::Percentage(percent_x),
                Constraint::Percentage((100 - percent_x) / 2),
            ])
            .split(popup_layout[1])[1]
    }
}

impl Default for SessionSwitcher {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_sessions() -> Vec<SessionInfo> {
        vec![
            SessionInfo {
                id: "session-1".to_string(),
                name: "Main Chat".to_string(),
                preview: "Hello, how are you?".to_string(),
                message_count: 10,
                last_active: 1000,
            },
            SessionInfo {
                id: "session-2".to_string(),
                name: "Code Review".to_string(),
                preview: "Let me review the code...".to_string(),
                message_count: 5,
                last_active: 2000,
            },
            SessionInfo {
                id: "session-3".to_string(),
                name: "Debug Session".to_string(),
                preview: "Found the bug!".to_string(),
                message_count: 15,
                last_active: 1500,
            },
        ]
    }

    #[test]
    fn test_session_switcher_new() {
        let switcher = SessionSwitcher::new();
        assert!(!switcher.is_open());
        assert!(switcher.selected_session().is_none());
    }

    #[test]
    fn test_session_switcher_open_close() {
        let mut switcher = SessionSwitcher::new();
        switcher.set_sessions(create_test_sessions());

        switcher.open();
        assert!(switcher.is_open());
        assert!(switcher.selected_session().is_some());

        switcher.close();
        assert!(!switcher.is_open());
    }

    #[test]
    fn test_session_switcher_sorted_by_activity() {
        let mut switcher = SessionSwitcher::new();
        switcher.set_sessions(create_test_sessions());

        switcher.open();

        // 最近活跃的应该在第一位 (session-2, last_active=2000)
        let selected = switcher.selected_session().unwrap();
        assert_eq!(selected.id, "session-2");
    }

    #[test]
    fn test_session_switcher_navigation() {
        let mut switcher = SessionSwitcher::new();
        switcher.set_sessions(create_test_sessions());

        switcher.open();

        // 初始选中第一个
        let selected = switcher.selected_session().unwrap();
        assert_eq!(selected.id, "session-2");

        // 下移
        switcher.handle_key('j');
        let selected = switcher.selected_session().unwrap();
        assert_eq!(selected.id, "session-3");

        // 上移
        switcher.handle_key('k');
        let selected = switcher.selected_session().unwrap();
        assert_eq!(selected.id, "session-2");
    }

    #[test]
    fn test_session_switcher_search() {
        let mut switcher = SessionSwitcher::new();
        switcher.set_sessions(create_test_sessions());

        switcher.open();

        // 搜索 "debug"
        switcher.handle_key('d');
        switcher.handle_key('e');
        switcher.handle_key('b');

        let selected = switcher.selected_session().unwrap();
        assert_eq!(selected.id, "session-3");
    }

    #[test]
    fn test_session_switcher_select() {
        let mut switcher = SessionSwitcher::new();
        switcher.set_sessions(create_test_sessions());

        switcher.open();

        // 按 Enter 选择
        let action = switcher.handle_key('\n');
        assert_eq!(
            action,
            SessionSwitcherAction::SwitchTo("session-2".to_string())
        );
        assert!(!switcher.is_open());
    }

    #[test]
    fn test_session_switcher_new_session() {
        let mut switcher = SessionSwitcher::new();
        switcher.set_sessions(create_test_sessions());

        switcher.open();

        // 按 n 新建会话
        let action = switcher.handle_key('n');
        assert_eq!(action, SessionSwitcherAction::NewSession);
        assert!(!switcher.is_open());
    }

    #[test]
    fn test_session_switcher_cancel() {
        let mut switcher = SessionSwitcher::new();
        switcher.set_sessions(create_test_sessions());

        switcher.open();

        // 按 Esc 取消
        let action = switcher.handle_key('\x1b');
        assert_eq!(action, SessionSwitcherAction::Cancel);
        assert!(!switcher.is_open());
    }

    #[test]
    fn test_session_switcher_active_session() {
        let mut switcher = SessionSwitcher::new();
        switcher.set_sessions(create_test_sessions());
        switcher.set_active_session(Some("session-1".to_string()));

        switcher.open();

        // 当前活跃会话应该被标记
        // 但我们无法直接测试渲染，只测试状态
        assert_eq!(switcher.active_session_id, Some("session-1".to_string()));
    }

    #[test]
    fn test_session_switcher_special_keys() {
        let mut switcher = SessionSwitcher::new();
        switcher.set_sessions(create_test_sessions());

        switcher.open();

        // 特殊键
        switcher.handle_special_key("down");
        let selected = switcher.selected_session().unwrap();
        assert_eq!(selected.id, "session-3");

        switcher.handle_special_key("up");
        let selected = switcher.selected_session().unwrap();
        assert_eq!(selected.id, "session-2");

        let action = switcher.handle_special_key("enter");
        assert_eq!(
            action,
            SessionSwitcherAction::SwitchTo("session-2".to_string())
        );
    }
}
