//! 模型选择器组件
//!
//! 提供交互式模型选择功能，支持：
//! - 模型列表（从 Provider 获取）
//! - 模糊搜索
//! - 上下键选择
//! - Enter 确认
//! - Esc 取消

use crate::fuzzy::FuzzyMatcher;
use crate::overlay::OverlayState;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Widget};

/// 模型选择器动作
#[derive(Debug, Clone, PartialEq)]
pub enum ModelSelectorAction {
    /// 无操作
    None,
    /// 选择模型
    Select(String),
    /// 取消
    Cancel,
}

/// 模型选择器组件
#[derive(Debug)]
pub struct ModelSelector {
    /// 所有可用模型
    all_models: Vec<String>,
    /// 当前过滤后的模型索引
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
}

impl ModelSelector {
    /// 创建新的模型选择器
    #[must_use]
    pub fn new() -> Self {
        Self {
            all_models: Vec::new(),
            filtered_indices: Vec::new(),
            search_query: String::new(),
            selected_index: 0,
            is_open: false,
            matcher: FuzzyMatcher::new(),
            overlay: OverlayState::modal("Model Selector".to_string()),
        }
    }

    /// 设置可用模型列表
    pub fn set_models(&mut self, models: Vec<String>) {
        self.all_models = models;
        self.update_filter();
    }

    /// 打开选择器
    pub fn open(&mut self) {
        self.is_open = true;
        self.search_query.clear();
        self.selected_index = 0;
        self.update_filter();
        self.overlay.open();
    }

    /// 关闭选择器
    pub fn close(&mut self) {
        self.is_open = false;
        self.overlay.close();
    }

    /// 是否打开
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.is_open
    }

    /// 获取当前选中的模型
    #[must_use]
    pub fn selected_model(&self) -> Option<&str> {
        if self.selected_index < self.filtered_indices.len() {
            let idx = self.filtered_indices[self.selected_index];
            Some(&self.all_models[idx])
        } else {
            None
        }
    }

    /// 处理键盘输入
    pub fn handle_key(&mut self, key: char) -> ModelSelectorAction {
        if !self.is_open {
            return ModelSelectorAction::None;
        }

        match key {
            // 上移
            'k' | '↑' => {
                self.move_up();
                ModelSelectorAction::None
            }
            // 下移
            'j' | '↓' => {
                self.move_down();
                ModelSelectorAction::None
            }
            // 确认
            '\n' | '\r' => {
                if let Some(model) = self.selected_model() {
                    let model = model.to_string();
                    self.close();
                    ModelSelectorAction::Select(model)
                } else {
                    ModelSelectorAction::None
                }
            }
            // 取消
            '\x1b' => {
                self.close();
                ModelSelectorAction::Cancel
            }
            // 退格
            '\x7f' | '\x08' => {
                self.search_query.pop();
                self.update_filter();
                ModelSelectorAction::None
            }
            // 其他字符
            _ => {
                if !key.is_control() {
                    self.search_query.push(key);
                    self.update_filter();
                }
                ModelSelectorAction::None
            }
        }
    }

    /// 处理特殊键
    pub fn handle_special_key(&mut self, key: &str) -> ModelSelectorAction {
        if !self.is_open {
            return ModelSelectorAction::None;
        }

        match key {
            "up" => {
                self.move_up();
                ModelSelectorAction::None
            }
            "down" => {
                self.move_down();
                ModelSelectorAction::None
            }
            "enter" => {
                if let Some(model) = self.selected_model() {
                    let model = model.to_string();
                    self.close();
                    ModelSelectorAction::Select(model)
                } else {
                    ModelSelectorAction::None
                }
            }
            "esc" => {
                self.close();
                ModelSelectorAction::Cancel
            }
            "backspace" => {
                self.search_query.pop();
                self.update_filter();
                ModelSelectorAction::None
            }
            _ => ModelSelectorAction::None,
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
            self.filtered_indices = (0..self.all_models.len()).collect();
        } else {
            self.filtered_indices = self
                .all_models
                .iter()
                .enumerate()
                .filter(|(_, model)| {
                    self.matcher
                        .match_pattern(&self.search_query, model)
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

    /// 渲染选择器
    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        if !self.is_open {
            return;
        }

        // 计算居中区域
        let popup_area = self.centered_rect(60, 70, area);

        // 清除底层内容
        Clear.render(popup_area, buf);

        // 创建布局
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3), // 搜索框
                Constraint::Min(5),    // 模型列表
                Constraint::Length(1), // 状态栏
            ])
            .split(popup_area);

        // 渲染搜索框
        self.render_search_box(chunks[0], buf);

        // 渲染模型列表
        self.render_model_list(chunks[1], buf);

        // 渲染状态栏
        self.render_status_bar(chunks[2], buf);
    }

    /// 渲染搜索框
    fn render_search_box(&self, area: Rect, buf: &mut Buffer) {
        let search_text = format!("🔍 {}", self.search_query);
        let paragraph = Paragraph::new(search_text)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Cyan))
                    .title(" Search Model "),
            )
            .style(Style::default().fg(Color::White));
        paragraph.render(area, buf);
    }

    /// 渲染模型列表
    fn render_model_list(&self, area: Rect, buf: &mut Buffer) {
        let items: Vec<ListItem> = self
            .filtered_indices
            .iter()
            .enumerate()
            .map(|(i, &idx)| {
                let model = &self.all_models[idx];
                let style = if i == self.selected_index {
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::White)
                };

                let prefix = if i == self.selected_index {
                    "▶ "
                } else {
                    "  "
                };
                let line = Line::from(vec![
                    Span::styled(prefix, style),
                    Span::styled(model.clone(), style),
                ]);
                ListItem::new(line)
            })
            .collect();

        let list = List::new(items).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::DarkGray))
                .title(format!(
                    " Models ({}/{}) ",
                    self.filtered_indices.len(),
                    self.all_models.len()
                )),
        );
        list.render(area, buf);
    }

    /// 渲染状态栏
    fn render_status_bar(&self, area: Rect, buf: &mut Buffer) {
        let status = if self.filtered_indices.is_empty() {
            " No matches".to_string()
        } else {
            format!(
                " ↑↓: Navigate | Enter: Select | Esc: Cancel | {}/{} models",
                self.filtered_indices.len(),
                self.all_models.len()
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

impl Default for ModelSelector {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_model_selector_new() {
        let selector = ModelSelector::new();
        assert!(!selector.is_open());
        assert!(selector.selected_model().is_none());
    }

    #[test]
    fn test_model_selector_open_close() {
        let mut selector = ModelSelector::new();
        selector.set_models(vec!["gpt-4".to_string(), "claude-3".to_string()]);

        selector.open();
        assert!(selector.is_open());
        assert_eq!(selector.selected_model(), Some("gpt-4"));

        selector.close();
        assert!(!selector.is_open());
    }

    #[test]
    fn test_model_selector_navigation() {
        let mut selector = ModelSelector::new();
        selector.set_models(vec![
            "gpt-4".to_string(),
            "claude-3".to_string(),
            "gemini-pro".to_string(),
        ]);

        selector.open();

        // 初始选中第一个
        assert_eq!(selector.selected_model(), Some("gpt-4"));

        // 下移
        selector.handle_key('j');
        assert_eq!(selector.selected_model(), Some("claude-3"));

        // 上移
        selector.handle_key('k');
        assert_eq!(selector.selected_model(), Some("gpt-4"));

        // 循环到末尾
        selector.handle_key('k');
        assert_eq!(selector.selected_model(), Some("gemini-pro"));
    }

    #[test]
    fn test_model_selector_search() {
        let mut selector = ModelSelector::new();
        selector.set_models(vec![
            "gpt-4".to_string(),
            "gpt-4-turbo".to_string(),
            "claude-3".to_string(),
            "gemini-pro".to_string(),
        ]);

        selector.open();

        // 输入搜索词
        selector.handle_key('c');
        selector.handle_key('l');
        assert_eq!(selector.selected_model(), Some("claude-3"));

        // 退格删除
        selector.handle_key('\x7f');
        assert_eq!(selector.selected_model(), Some("claude-3")); // 仍然匹配 "cl" -> "c"
    }

    #[test]
    fn test_model_selector_select() {
        let mut selector = ModelSelector::new();
        selector.set_models(vec!["gpt-4".to_string(), "claude-3".to_string()]);

        selector.open();

        // 按 Enter 选择
        let action = selector.handle_key('\n');
        assert_eq!(action, ModelSelectorAction::Select("gpt-4".to_string()));
        assert!(!selector.is_open());
    }

    #[test]
    fn test_model_selector_cancel() {
        let mut selector = ModelSelector::new();
        selector.set_models(vec!["gpt-4".to_string(), "claude-3".to_string()]);

        selector.open();

        // 按 Esc 取消
        let action = selector.handle_key('\x1b');
        assert_eq!(action, ModelSelectorAction::Cancel);
        assert!(!selector.is_open());
    }

    #[test]
    fn test_model_selector_empty_search() {
        let mut selector = ModelSelector::new();
        selector.set_models(vec!["gpt-4".to_string(), "claude-3".to_string()]);

        selector.open();
        selector.handle_key('x'); // 无匹配
        assert!(selector.selected_model().is_none());
    }

    #[test]
    fn test_model_selector_special_keys() {
        let mut selector = ModelSelector::new();
        selector.set_models(vec!["gpt-4".to_string(), "claude-3".to_string()]);

        selector.open();

        // 特殊键
        selector.handle_special_key("down");
        assert_eq!(selector.selected_model(), Some("claude-3"));

        selector.handle_special_key("up");
        assert_eq!(selector.selected_model(), Some("gpt-4"));

        let action = selector.handle_special_key("enter");
        assert_eq!(action, ModelSelectorAction::Select("gpt-4".to_string()));
    }
}
