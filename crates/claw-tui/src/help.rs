#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]
use crate::app::AppMode;
use crate::theme::TuiTheme;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};

#[derive(Debug, Clone)]
pub struct Shortcut {
    pub key: String,
    pub description: String,
    pub mode: AppMode,
}

/// Help 面板操作结果
#[derive(Debug, Clone, PartialEq)]
pub enum HelpAction {
    /// 无操作
    None,
    /// 关闭帮助面板
    Close,
    /// 执行快捷键对应操作
    ExecuteShortcut(String),
}

#[derive(Debug, Clone)]
pub struct HelpSystem {
    pub visible: bool,
    pub shortcuts: Vec<Shortcut>,
    /// 当前选中的快捷键索引
    selected_index: usize,
    /// 搜索查询
    search_query: String,
    /// 是否处于搜索模式
    search_mode: bool,
    /// 过滤后的快捷键索引
    filtered_indices: Vec<usize>,
}

impl HelpSystem {
    #[must_use]
    pub fn new() -> Self {
        let shortcuts = Self::default_shortcuts();
        let filtered_indices = (0..shortcuts.len()).collect();
        Self {
            visible: false,
            shortcuts,
            selected_index: 0,
            search_query: String::new(),
            search_mode: false,
            filtered_indices,
        }
    }

    pub fn toggle(&mut self) {
        self.visible = !self.visible;
        if self.visible {
            self.reset_selection();
        }
    }

    pub fn hide(&mut self) {
        self.visible = false;
        self.search_mode = false;
        self.search_query.clear();
    }

    /// 重置选择状态
    fn reset_selection(&mut self) {
        self.selected_index = 0;
        self.search_query.clear();
        self.search_mode = false;
        self.filtered_indices = (0..self.shortcuts.len()).collect();
    }

    /// 更新过滤结果
    fn update_filter(&mut self) {
        if self.search_query.is_empty() {
            self.filtered_indices = (0..self.shortcuts.len()).collect();
        } else {
            let query = self.search_query.to_lowercase();
            self.filtered_indices = self
                .shortcuts
                .iter()
                .enumerate()
                .filter(|(_, s)| {
                    s.key.to_lowercase().contains(&query)
                        || s.description.to_lowercase().contains(&query)
                })
                .map(|(i, _)| i)
                .collect();
        }
        // 确保 selected_index 在有效范围内
        if self.selected_index >= self.filtered_indices.len() {
            self.selected_index = self.filtered_indices.len().saturating_sub(1);
        }
    }

    /// 处理键盘输入
    pub fn handle_key(&mut self, key: char) -> HelpAction {
        if !self.visible {
            return HelpAction::None;
        }

        // 搜索模式下的输入处理
        if self.search_mode {
            match key {
                '\x1b' => {
                    // Esc 退出搜索模式
                    self.search_mode = false;
                    self.search_query.clear();
                    self.update_filter();
                    return HelpAction::None;
                }
                '\r' => {
                    // Enter 确认搜索，退出搜索模式
                    self.search_mode = false;
                    return HelpAction::None;
                }
                '\x7f' => {
                    // Backspace 删除搜索字符
                    self.search_query.pop();
                    self.update_filter();
                    return HelpAction::None;
                }
                c if c.is_control() => {
                    // 忽略其他控制字符
                    return HelpAction::None;
                }
                c => {
                    // 添加搜索字符
                    self.search_query.push(c);
                    self.update_filter();
                    return HelpAction::None;
                }
            }
        }

        // 非搜索模式下的快捷键处理
        match key {
            '/' => {
                // 进入搜索模式
                self.search_mode = true;
                self.search_query.clear();
                self.update_filter();
                HelpAction::None
            }
            'j' | '\x0e' => {
                // j 或 Ctrl+N - 下移
                self.move_down();
                HelpAction::None
            }
            'k' | '\x10' => {
                // k 或 Ctrl+P - 上移
                self.move_up();
                HelpAction::None
            }
            '\r' => {
                // Enter - 执行选中的快捷键
                if let Some(&idx) = self.filtered_indices.get(self.selected_index) {
                    let key = self.shortcuts[idx].key.clone();
                    HelpAction::ExecuteShortcut(key)
                } else {
                    HelpAction::None
                }
            }
            '\x1b' | 'q' => {
                // Esc 或 q - 关闭帮助
                self.hide();
                HelpAction::Close
            }
            _ => HelpAction::None,
        }
    }

    /// 处理特殊键（非字符）
    pub fn handle_special_key(&mut self, key: &str) -> HelpAction {
        if !self.visible {
            return HelpAction::None;
        }

        match key {
            "Up" | "k" => {
                self.move_up();
                HelpAction::None
            }
            "Down" | "j" | "Tab" => {
                self.move_down();
                HelpAction::None
            }
            "BackTab" => {
                self.move_up();
                HelpAction::None
            }
            "Enter" => {
                if let Some(&idx) = self.filtered_indices.get(self.selected_index) {
                    let key = self.shortcuts[idx].key.clone();
                    HelpAction::ExecuteShortcut(key)
                } else {
                    HelpAction::None
                }
            }
            "Esc" => {
                if self.search_mode {
                    self.search_mode = false;
                    self.search_query.clear();
                    self.update_filter();
                } else {
                    self.hide();
                    return HelpAction::Close;
                }
                HelpAction::None
            }
            _ => HelpAction::None,
        }
    }

    fn move_down(&mut self) {
        if !self.filtered_indices.is_empty() {
            self.selected_index = (self.selected_index + 1) % self.filtered_indices.len();
        }
    }

    fn move_up(&mut self) {
        if !self.filtered_indices.is_empty() {
            self.selected_index = if self.selected_index == 0 {
                self.filtered_indices.len() - 1
            } else {
                self.selected_index - 1
            };
        }
    }

    fn default_shortcuts() -> Vec<Shortcut> {
        vec![
            // Normal mode
            Shortcut {
                key: "i".to_string(),
                description: "Enter insert mode".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: ":".to_string(),
                description: "Enter command mode".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "j".to_string(),
                description: "Scroll down".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "k".to_string(),
                description: "Scroll up".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "g".to_string(),
                description: "Scroll to top".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "G".to_string(),
                description: "Scroll to bottom".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "?".to_string(),
                description: "Toggle help".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "q".to_string(),
                description: "Quit".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "Tab".to_string(),
                description: "Cycle panel focus".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "b".to_string(),
                description: "Toggle sidebar".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "c".to_string(),
                description: "Clear chat".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "Enter".to_string(),
                description: "Enter insert mode".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "/".to_string(),
                description: "Open command palette".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "Ctrl+d".to_string(),
                description: "Half-page down".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "Ctrl+u".to_string(),
                description: "Half-page up".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "m".to_string(),
                description: "Jump to Memory panel".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "t".to_string(),
                description: "Jump to Tools panel".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "l".to_string(),
                description: "Jump to Logs panel".to_string(),
                mode: AppMode::Ready,
            },
            // Split pane shortcuts (lazygit style)
            Shortcut {
                key: "s".to_string(),
                description: "Cycle split mode (Single/V/H/Grid)".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "x".to_string(),
                description: "Swap primary/secondary panels".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "+/-".to_string(),
                description: "Adjust split ratio".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "1-5".to_string(),
                description: "Focus panel (1=Chat,2=Tools,3=Memory,4=Logs,5=Files)".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "d".to_string(),
                description: "Toggle diff viewer".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "r".to_string(),
                description: "Toggle resource monitor".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "Right-click".to_string(),
                description: "Open context menu".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "Scroll".to_string(),
                description: "Scroll panel under cursor (mouse wheel)".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "Click".to_string(),
                description: "Select/focus panel or item (left click)".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "Ctrl+P".to_string(),
                description: "Open command palette".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "Ctrl+M".to_string(),
                description: "Open model selector".to_string(),
                mode: AppMode::Ready,
            },
            // Insert mode
            Shortcut {
                key: "Esc".to_string(),
                description: "Return to normal mode".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "Enter".to_string(),
                description: "Send message".to_string(),
                mode: AppMode::Ready,
            },
            Shortcut {
                key: "Backspace".to_string(),
                description: "Delete character".to_string(),
                mode: AppMode::Ready,
            },
            // Command mode
            Shortcut {
                key: "Esc".to_string(),
                description: "Cancel command".to_string(),
                mode: AppMode::Command,
            },
            Shortcut {
                key: "Enter".to_string(),
                description: "Execute command".to_string(),
                mode: AppMode::Command,
            },
        ]
    }

    pub fn render(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        if !self.visible {
            return;
        }

        // 清除底层内容
        frame.render_widget(ratatui::widgets::Clear, area);

        // 居中显示帮助面板
        let popup_area = centered_rect(60, 70, area);

        // 构建标题（包含搜索状态）
        let title = if self.search_mode {
            format!(" Keyboard Shortcuts [search: {}] ", self.search_query)
        } else if !self.search_query.is_empty() {
            format!(" Keyboard Shortcuts [filter: {}] ", self.search_query)
        } else {
            " Keyboard Shortcuts ".to_string()
        };

        let block = Block::default()
            .title(Span::styled(
                title,
                Style::default()
                    .fg(theme.title_fg)
                    .add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme.border_active_fg))
            .style(Style::default().fg(theme.overlay_fg).bg(theme.overlay_bg));

        let _inner_area = block.inner(popup_area);

        // 按模式分组，但只显示过滤后的快捷键
        let mut ready_shortcuts: Vec<(usize, &Shortcut)> = Vec::new();
        let mut command_shortcuts: Vec<(usize, &Shortcut)> = Vec::new();

        for (filtered_idx, &orig_idx) in self.filtered_indices.iter().enumerate() {
            let shortcut = &self.shortcuts[orig_idx];
            match shortcut.mode {
                AppMode::Ready => ready_shortcuts.push((filtered_idx, shortcut)),
                AppMode::Command => command_shortcuts.push((filtered_idx, shortcut)),
                _ => {}
            }
        }

        let mut lines: Vec<Line> = Vec::new();

        // 就绪模式快捷键
        if !ready_shortcuts.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                " Shortcuts",
                Style::default()
                    .fg(theme.info_fg)
                    .add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::from(Span::styled(
                format!(" {}", "─".repeat(29)),
                Style::default().fg(theme.separator_fg),
            )));

            for (filtered_idx, shortcut) in &ready_shortcuts {
                let is_selected = *filtered_idx == self.selected_index;
                let key_style = if is_selected {
                    theme.selected_key_style()
                } else {
                    theme.key_style()
                };
                let desc_style = if is_selected {
                    theme.selected_item_style()
                } else {
                    theme.item_style()
                };

                let prefix = if is_selected {
                    theme.selected_indicator()
                } else {
                    theme.unselected_indicator()
                };
                lines.push(Line::from(vec![
                    Span::styled(
                        prefix,
                        if is_selected {
                            Style::default().fg(theme.mode_normal_fg)
                        } else {
                            Style::default()
                        },
                    ),
                    Span::styled(format!("{:>8} ", shortcut.key), key_style),
                    Span::styled(format!(" {}", shortcut.description), desc_style),
                ]));
            }
        }

        // 命令模式
        if !command_shortcuts.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                " Command Mode",
                Style::default()
                    .fg(theme.mode_command_fg)
                    .add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::from(Span::styled(
                format!(" {}", "─".repeat(29)),
                Style::default().fg(theme.separator_fg),
            )));

            for (filtered_idx, shortcut) in &command_shortcuts {
                let is_selected = *filtered_idx == self.selected_index;
                let key_style = if is_selected {
                    theme.selected_key_style()
                } else {
                    theme.key_style()
                };
                let desc_style = if is_selected {
                    theme.selected_item_style()
                } else {
                    theme.item_style()
                };

                let prefix = if is_selected {
                    theme.selected_indicator()
                } else {
                    theme.unselected_indicator()
                };
                lines.push(Line::from(vec![
                    Span::styled(
                        prefix,
                        if is_selected {
                            Style::default().fg(theme.mode_command_fg)
                        } else {
                            Style::default()
                        },
                    ),
                    Span::styled(format!("{:>8} ", shortcut.key), key_style),
                    Span::styled(format!(" {}", shortcut.description), desc_style),
                ]));
            }
        }

        // 无结果提示
        if self.filtered_indices.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "  No matching shortcuts",
                Style::default().fg(theme.disabled_fg),
            )));
        }

        // 底部提示
        lines.push(Line::from(""));
        if self.search_mode {
            lines.push(Line::from(Span::styled(
                " Type to search | Enter confirm | Esc cancel",
                Style::default().fg(theme.fg_secondary),
            )));
        } else {
            lines.push(Line::from(Span::styled(
                " \u{2191}\u{2193}/Tab navigate | Enter execute | / search | Esc close",
                Style::default().fg(theme.fg_secondary),
            )));
        }

        let paragraph = Paragraph::new(lines).block(block).wrap(Wrap { trim: true });

        frame.render_widget(paragraph, popup_area);
    }
}

impl Default for HelpSystem {
    fn default() -> Self {
        Self::new()
    }
}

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

    #[test]
    fn test_help_navigation() {
        let mut help = HelpSystem::new();
        help.visible = true;
        help.reset_selection();

        // 初始选中第一个
        assert_eq!(help.selected_index, 0);

        // j 下移
        help.move_down();
        assert_eq!(help.selected_index, 1);

        // k 上移
        help.move_up();
        assert_eq!(help.selected_index, 0);

        // 循环到底部
        help.move_up();
        assert_eq!(help.selected_index, help.filtered_indices.len() - 1);
    }

    #[test]
    fn test_help_search() {
        let mut help = HelpSystem::new();
        help.visible = true;

        // 进入搜索模式
        let action = help.handle_key('/');
        assert_eq!(action, HelpAction::None);
        assert!(help.search_mode);

        // 输入搜索词
        help.handle_key('i');
        assert_eq!(help.search_query, "i");

        // 应该过滤出包含 "i" 的快捷键
        assert!(help.filtered_indices.len() < help.shortcuts.len());

        // Esc 退出搜索
        let action = help.handle_key('\x1b');
        assert_eq!(action, HelpAction::None);
        assert!(!help.search_mode);
        assert!(help.search_query.is_empty());
    }

    #[test]
    fn test_help_execute() {
        let mut help = HelpSystem::new();
        help.visible = true;
        help.reset_selection();

        // Enter 执行选中的快捷键
        let action = help.handle_key('\r');
        assert!(matches!(action, HelpAction::ExecuteShortcut(_)));
    }

    #[test]
    fn test_help_close() {
        let mut help = HelpSystem::new();
        help.visible = true;

        // q 关闭
        let action = help.handle_key('q');
        assert_eq!(action, HelpAction::Close);
        assert!(!help.visible);
    }
}
