//! 侧边栏面板组件
//!
//! 集成 `MemoryBrowser` 和 ToolCallVisualizer，支持标签页切换。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Tabs};

use crate::memory_browser::MemoryBrowser;
use crate::theme::TuiTheme;
use crate::tool_viz::ToolCallVisualizer;

/// 侧边栏标签页
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarTab {
    /// 记忆浏览
    Memory,
    /// 工具调用历史
    Tools,
}

impl SidebarTab {
    /// 获取所有标签页
    #[must_use]
    pub fn all() -> &'static [SidebarTab] {
        &[SidebarTab::Memory, SidebarTab::Tools]
    }

    /// 获取标签页名称
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            SidebarTab::Memory => "Memory",
            SidebarTab::Tools => "Tools",
        }
    }

    /// 切换到下一个标签页
    #[must_use]
    pub fn next(&self) -> SidebarTab {
        match self {
            SidebarTab::Memory => SidebarTab::Tools,
            SidebarTab::Tools => SidebarTab::Memory,
        }
    }

    /// 切换到上一个标签页
    #[must_use]
    pub fn prev(&self) -> SidebarTab {
        match self {
            SidebarTab::Memory => SidebarTab::Tools,
            SidebarTab::Tools => SidebarTab::Memory,
        }
    }
}

/// 侧边栏面板
///
/// 集成记忆浏览和工具调用可视化，支持标签页切换和滚动导航。
#[derive(Debug, Clone)]
pub struct Sidebar {
    /// 当前活跃的标签页
    pub active_tab: SidebarTab,
    /// 记忆浏览器
    pub memory_browser: MemoryBrowser,
    /// 工具调用可视化器
    pub tool_viz: ToolCallVisualizer,
    /// 记忆列表滚动偏移
    pub memory_scroll: usize,
    /// 工具列表滚动偏移
    pub tools_scroll: usize,
}

impl Sidebar {
    /// 创建新的侧边栏
    #[must_use]
    pub fn new() -> Self {
        Self {
            active_tab: SidebarTab::Memory,
            memory_browser: MemoryBrowser::new(),
            tool_viz: ToolCallVisualizer::new(),
            memory_scroll: 0,
            tools_scroll: 0,
        }
    }

    /// 向上滚动当前活跃标签页
    pub fn scroll_up(&mut self) {
        match self.active_tab {
            SidebarTab::Memory => {
                self.memory_scroll = self.memory_scroll.saturating_sub(1);
            }
            SidebarTab::Tools => {
                self.tools_scroll = self.tools_scroll.saturating_sub(1);
            }
        }
    }

    /// 向下滚动当前活跃标签页
    pub fn scroll_down(&mut self) {
        match self.active_tab {
            SidebarTab::Memory => {
                let count = self.memory_browser.memories.len();
                if count > 0 {
                    self.memory_scroll = (self.memory_scroll + 1).min(count.saturating_sub(1));
                }
            }
            SidebarTab::Tools => {
                let count = self.tool_viz.count();
                if count > 0 {
                    self.tools_scroll = (self.tools_scroll + 1).min(count.saturating_sub(1));
                }
            }
        }
    }

    /// 切换到下一个标签页
    pub fn next_tab(&mut self) {
        self.active_tab = self.active_tab.next();
    }

    /// 切换到上一个标签页
    pub fn prev_tab(&mut self) {
        self.active_tab = self.active_tab.prev();
    }

    /// 设置活跃标签页
    pub fn set_tab(&mut self, tab: SidebarTab) {
        self.active_tab = tab;
    }

    /// 渲染侧边栏
    pub fn render(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        if area.height < 3 {
            return;
        }

        // 标签页标题区域 (高度 3)
        let chunks = ratatui::layout::Layout::default()
            .direction(ratatui::layout::Direction::Vertical)
            .constraints([
                ratatui::layout::Constraint::Length(3), // 标签页标题
                ratatui::layout::Constraint::Min(1),    // 内容区域
            ])
            .split(area);

        // 渲染标签页标题
        self.render_tabs(frame, chunks[0], theme);

        // 渲染内容
        match self.active_tab {
            SidebarTab::Memory => self.render_memory_content(frame, chunks[1], theme),
            SidebarTab::Tools => self.render_tools_content(frame, chunks[1], theme),
        }
    }

    /// 渲染标签页标题
    fn render_tabs(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let titles: Vec<Line> = SidebarTab::all()
            .iter()
            .map(|tab| {
                let style = if *tab == self.active_tab {
                    Style::default()
                        .fg(theme.highlight_fg)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.disabled_fg)
                };
                Line::from(Span::styled(tab.name(), style))
            })
            .collect();

        let tabs = Tabs::new(titles)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(theme.border_fg))
                    .title(Span::styled(
                        "Sidebar",
                        Style::default().fg(theme.fg_secondary),
                    )),
            )
            .highlight_style(Style::default().fg(theme.highlight_fg))
            .select(match self.active_tab {
                SidebarTab::Memory => 0,
                SidebarTab::Tools => 1,
            });

        frame.render_widget(tabs, area);
    }

    /// 渲染记忆内容（支持滚动）
    fn render_memory_content(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let memories = self.memory_browser.list();

        if memories.is_empty() {
            let empty_lines = vec![
                Line::from(""),
                Line::from(Span::styled(
                    "  No memories yet",
                    Style::default().fg(theme.disabled_fg),
                )),
                Line::from(Span::styled(
                    "  Key info from conversations is auto-saved",
                    Style::default().fg(theme.fg_secondary),
                )),
            ];
            let empty_msg = Paragraph::new(empty_lines).block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(theme.border_fg))
                    .title(Span::styled(
                        "Memory",
                        Style::default().fg(theme.fg_secondary),
                    )),
            );
            frame.render_widget(empty_msg, area);
            return;
        }

        // 计算可见行数（减去边框 2 行）
        let visible_height = area.height.saturating_sub(2) as usize;
        let total = memories.len();

        // 确保滚动偏移在范围内
        let scroll = self.memory_scroll.min(total.saturating_sub(1));
        let visible_start = scroll;
        let visible_end = (visible_start + visible_height).min(total);

        let items: Vec<Line> = memories
            .iter()
            .enumerate()
            .skip(visible_start)
            .take(visible_end - visible_start)
            .map(|(i, entry)| {
                let is_selected = self.memory_browser.list_state.selected() == Some(i);
                let style = if is_selected {
                    theme.selected_item_style()
                } else {
                    theme.item_style()
                };

                let preview = if entry.content.chars().count() > 50 {
                    let truncated: String = entry.content.chars().take(50).collect();
                    format!("{truncated}…")
                } else {
                    entry.content.clone()
                };

                let prefix = if is_selected {
                    theme.selected_indicator()
                } else {
                    theme.unselected_indicator()
                };
                Line::from(Span::styled(format!("{prefix}{preview}"), style))
            })
            .collect();

        // 标题显示滚动信息
        let title = if total > visible_height {
            format!(
                "Memory ({}/{})",
                scroll.min(total.saturating_sub(visible_height)) + 1,
                total
            )
        } else {
            format!("Memory ({total})")
        };

        let list = Paragraph::new(items).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme.border_fg))
                .title(Span::styled(title, Style::default().fg(theme.fg_secondary))),
        );

        frame.render_widget(list, area);
    }

    /// 渲染工具调用内容（支持滚动）
    fn render_tools_content(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let history = self.tool_viz.history();

        if history.is_empty() {
            let empty_lines = vec![
                Line::from(""),
                Line::from(Span::styled(
                    "  No tool calls yet",
                    Style::default().fg(theme.disabled_fg),
                )),
                Line::from(Span::styled(
                    "  Tool calls will appear here",
                    Style::default().fg(theme.fg_secondary),
                )),
            ];
            let empty_msg = Paragraph::new(empty_lines).block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(theme.border_fg))
                    .title(Span::styled(
                        "Tools",
                        Style::default().fg(theme.fg_secondary),
                    )),
            );
            frame.render_widget(empty_msg, area);
            return;
        }

        // 最多显示 50 条，支持滚动
        let display_items: Vec<_> = history.iter().rev().take(50).collect();
        let visible_height = area.height.saturating_sub(2) as usize;
        let total = display_items.len();
        let scroll = self.tools_scroll.min(total.saturating_sub(1));
        let visible_start = scroll;
        let visible_end = (visible_start + visible_height).min(total);

        let items: Vec<Line> = display_items
            .iter()
            .enumerate()
            .skip(visible_start)
            .take(visible_end - visible_start)
            .map(|(_, record)| {
                let (icon, icon_color) = match record.status() {
                    crate::tool_viz::ToolCallStatus::Running => ("⏳", theme.warning_fg),
                    crate::tool_viz::ToolCallStatus::Success => ("OK", theme.success_fg),
                    crate::tool_viz::ToolCallStatus::Error => ("ERR", theme.error_fg),
                };

                let duration_ms = record.duration().as_millis();
                let preview = record.result_preview(30);

                Line::from(vec![
                    Span::styled(format!("{icon} "), Style::default().fg(icon_color)),
                    Span::styled(
                        record.name.clone(),
                        Style::default()
                            .fg(theme.highlight_fg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(" ({duration_ms}ms) "),
                        Style::default().fg(theme.fg_secondary),
                    ),
                    Span::styled(preview, Style::default().fg(theme.fg_secondary)),
                ])
            })
            .collect();

        let title = if total > visible_height {
            format!(
                "Tool Calls ({}/{})",
                scroll.min(total.saturating_sub(visible_height)) + 1,
                history.len()
            )
        } else {
            format!("Tool Calls ({})", history.len())
        };

        let list = Paragraph::new(items).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme.border_fg))
                .title(Span::styled(title, Style::default().fg(theme.fg_secondary))),
        );

        frame.render_widget(list, area);
    }
}

impl Default for Sidebar {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sidebar_tab_name() {
        assert_eq!(SidebarTab::Memory.name(), "Memory");
        assert_eq!(SidebarTab::Tools.name(), "Tools");
    }

    #[test]
    fn test_sidebar_tab_all() {
        let tabs = SidebarTab::all();
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs[0], SidebarTab::Memory);
        assert_eq!(tabs[1], SidebarTab::Tools);
    }

    #[test]
    fn test_sidebar_tab_next() {
        assert_eq!(SidebarTab::Memory.next(), SidebarTab::Tools);
        assert_eq!(SidebarTab::Tools.next(), SidebarTab::Memory);
    }

    #[test]
    fn test_sidebar_tab_prev() {
        assert_eq!(SidebarTab::Memory.prev(), SidebarTab::Tools);
        assert_eq!(SidebarTab::Tools.prev(), SidebarTab::Memory);
    }

    #[test]
    fn test_sidebar_new() {
        let sidebar = Sidebar::new();
        assert_eq!(sidebar.active_tab, SidebarTab::Memory);
        assert!(sidebar.memory_browser.memories.is_empty());
        assert_eq!(sidebar.tool_viz.count(), 0);
    }

    #[test]
    fn test_sidebar_default() {
        let sidebar = Sidebar::default();
        assert_eq!(sidebar.active_tab, SidebarTab::Memory);
    }

    #[test]
    fn test_sidebar_next_tab() {
        let mut sidebar = Sidebar::new();
        assert_eq!(sidebar.active_tab, SidebarTab::Memory);

        sidebar.next_tab();
        assert_eq!(sidebar.active_tab, SidebarTab::Tools);

        sidebar.next_tab();
        assert_eq!(sidebar.active_tab, SidebarTab::Memory);
    }

    #[test]
    fn test_sidebar_prev_tab() {
        let mut sidebar = Sidebar::new();
        assert_eq!(sidebar.active_tab, SidebarTab::Memory);

        sidebar.prev_tab();
        assert_eq!(sidebar.active_tab, SidebarTab::Tools);

        sidebar.prev_tab();
        assert_eq!(sidebar.active_tab, SidebarTab::Memory);
    }

    #[test]
    fn test_sidebar_set_tab() {
        let mut sidebar = Sidebar::new();
        sidebar.set_tab(SidebarTab::Tools);
        assert_eq!(sidebar.active_tab, SidebarTab::Tools);

        sidebar.set_tab(SidebarTab::Memory);
        assert_eq!(sidebar.active_tab, SidebarTab::Memory);
    }

    #[test]
    fn test_sidebar_scroll_initial() {
        let sidebar = Sidebar::new();
        assert_eq!(sidebar.memory_scroll, 0);
        assert_eq!(sidebar.tools_scroll, 0);
    }

    #[test]
    fn test_sidebar_scroll_up_saturates() {
        let mut sidebar = Sidebar::new();
        assert_eq!(sidebar.memory_scroll, 0);
        sidebar.scroll_up();
        assert_eq!(sidebar.memory_scroll, 0); // can't go below 0
    }

    #[test]
    fn test_sidebar_scroll_down_memory() {
        let mut sidebar = Sidebar::new();
        // Add some memories
        sidebar.memory_browser.add("Memory 1".to_string());
        sidebar.memory_browser.add("Memory 2".to_string());
        sidebar.memory_browser.add("Memory 3".to_string());

        sidebar.scroll_down();
        assert_eq!(sidebar.memory_scroll, 1);

        sidebar.scroll_down();
        assert_eq!(sidebar.memory_scroll, 2);

        // Can't scroll past last item
        sidebar.scroll_down();
        assert_eq!(sidebar.memory_scroll, 2);
    }

    #[test]
    fn test_sidebar_scroll_down_tools() {
        let mut sidebar = Sidebar::new();
        sidebar.set_tab(SidebarTab::Tools);

        sidebar.scroll_down();
        assert_eq!(sidebar.tools_scroll, 0); // no items, stays at 0
    }

    #[test]
    fn test_sidebar_scroll_tab_independent() {
        let mut sidebar = Sidebar::new();
        sidebar.memory_browser.add("Memory 1".to_string());
        sidebar.memory_browser.add("Memory 2".to_string());

        sidebar.scroll_down();
        assert_eq!(sidebar.memory_scroll, 1);
        assert_eq!(sidebar.tools_scroll, 0);

        sidebar.set_tab(SidebarTab::Tools);
        assert_eq!(sidebar.memory_scroll, 1); // preserved
        assert_eq!(sidebar.tools_scroll, 0);
    }
}
