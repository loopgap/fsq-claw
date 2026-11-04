//! 可折叠组件
//!
//! 参考 Hermes-ai 的渐进式披露原则：工具调用、日志等默认折叠，只显示摘要标题，
//! 用户可展开查看详情。适用于工具调用、日志、思考轨迹等场景。

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Widget, Wrap};

// Re-export TuiTheme from theme module for backward compatibility
pub use crate::theme::TuiTheme;

// ──────────────────────────── 可折叠组件 ────────────────────────────

/// 可折叠组件
///
/// 实现渐进式披露：默认折叠只显示标题摘要，可展开查看详细内容。
/// 适用于工具调用、日志、思考轨迹等场景。
///
/// # 示例
///
/// ```rust
/// use claw_tui::widgets::collapsible::{CollapsibleWidget, TuiTheme};
/// use ratatui::text::Line;
///
/// let widget = CollapsibleWidget::new(
///     "bash (120ms)",
///     vec![Line::raw("$ ls -la"), Line::raw("total 48")],
///     TuiTheme::default(),
/// );
/// ```
#[derive(Debug, Clone)]
pub struct CollapsibleWidget {
    /// 摘要标题（折叠时显示）
    title: String,
    /// 详细内容（展开时显示）
    content: Vec<Line<'static>>,
    /// 展开状态
    is_expanded: bool,
    /// 主题颜色
    theme: TuiTheme,
    /// 折叠时显示的摘要文本（可选，默认从 content 生成）
    summary: Option<String>,
}

impl CollapsibleWidget {
    /// 创建新的可折叠组件（默认折叠）
    #[must_use]
    pub fn new(title: impl Into<String>, content: Vec<Line<'static>>, theme: TuiTheme) -> Self {
        Self {
            title: title.into(),
            content,
            is_expanded: false,
            theme,
            summary: None,
        }
    }

    /// 设置展开状态
    #[must_use]
    pub fn expanded(mut self, expanded: bool) -> Self {
        self.is_expanded = expanded;
        self
    }

    /// 设置自定义摘要文本
    #[must_use]
    pub fn with_summary(mut self, summary: impl Into<String>) -> Self {
        self.summary = Some(summary.into());
        self
    }

    /// 切换展开/折叠状态
    pub fn toggle(&mut self) {
        self.is_expanded = !self.is_expanded;
    }

    /// 展开
    pub fn expand(&mut self) {
        self.is_expanded = true;
    }

    /// 折叠
    pub fn collapse(&mut self) {
        self.is_expanded = false;
    }

    /// 获取当前展开状态
    #[must_use]
    pub fn is_expanded(&self) -> bool {
        self.is_expanded
    }

    /// 获取标题
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// 获取内容行数
    #[must_use]
    pub fn content_lines(&self) -> usize {
        self.content.len()
    }

    /// 获取摘要文本（折叠时显示）
    fn display_summary(&self) -> String {
        if let Some(ref summary) = self.summary {
            summary.clone()
        } else if self.content.is_empty() {
            String::new()
        } else {
            // 从第一行内容生成摘要
            let first_line = &self.content[0];
            let text: String = first_line
                .spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect();
            if text.len() > 60 {
                format!("{}…", crate::utils::truncate_chars(&text, 60))
            } else {
                text
            }
        }
    }

    /// 渲染折叠状态的标题行
    fn render_collapsed_title(&self) -> Line<'static> {
        let indicator = Span::styled(
            "▸ ",
            Style::default()
                .fg(self.theme.indicator_fg)
                .add_modifier(Modifier::BOLD),
        );
        let title = Span::styled(
            self.title.clone(),
            Style::default()
                .fg(self.theme.title_fg)
                .add_modifier(Modifier::BOLD),
        );
        let summary_text = self.display_summary();
        let summary = if summary_text.is_empty() {
            Span::raw(String::new())
        } else {
            Span::styled(
                format!(" — {summary_text}"),
                Style::default().fg(self.theme.summary_fg),
            )
        };

        Line::from(vec![indicator, title, summary])
    }

    /// 渲染展开状态的标题行
    fn render_expanded_title(&self) -> Line<'static> {
        let indicator = Span::styled(
            "▾ ",
            Style::default()
                .fg(self.theme.indicator_fg)
                .add_modifier(Modifier::BOLD),
        );
        let title = Span::styled(
            self.title.clone(),
            Style::default()
                .fg(self.theme.title_fg)
                .add_modifier(Modifier::BOLD),
        );

        Line::from(vec![indicator, title])
    }

    /// 计算组件所需的总高度
    #[must_use]
    pub fn required_height(&self) -> u16 {
        if self.is_expanded {
            // 标题行 + 分隔线 + 内容行 + 上下边框
            (1 + 1 + self.content.len() + 2) as u16
        } else {
            // 仅标题行 + 上下边框
            3
        }
    }
}

impl Widget for CollapsibleWidget {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.height < 3 {
            return;
        }

        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(self.theme.border_fg));

        let inner = block.inner(area);
        block.render(area, buf);

        if inner.height == 0 {
            return;
        }

        let mut lines: Vec<Line<'static>> = Vec::with_capacity(if self.is_expanded { 2 + self.content.len() } else { 1 });

        if self.is_expanded {
            lines.push(self.render_expanded_title());
            // 添加分隔线
            lines.push(Line::from(Span::styled(
                "─".repeat(inner.width as usize),
                Style::default().fg(self.theme.border_fg),
            )));
            // 添加内容
            for line in &self.content {
                lines.push(line.clone());
            }
        } else {
            lines.push(self.render_collapsed_title());
        }

        let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
        paragraph.render(inner, buf);
    }
}

impl Widget for &CollapsibleWidget {
    fn render(self, area: Rect, buf: &mut Buffer) {
        self.render(area, buf);
    }
}

// ──────────────────────────── 可折叠列表项 ────────────────────────────

/// 可折叠列表项
///
/// 用于在列表中显示多个可折叠组件。管理一组 `CollapsibleWidget`，
/// 支持通过索引展开/折叠。
#[derive(Debug, Clone)]
pub struct CollapsibleList {
    /// 列表项
    items: Vec<CollapsibleWidget>,
    /// 当前选中索引（用于键盘导航）
    selected: Option<usize>,
}

impl CollapsibleList {
    /// 创建空列表
    #[must_use]
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            selected: None,
        }
    }

    /// 添加一个可折叠项
    pub fn push(&mut self, item: CollapsibleWidget) {
        self.items.push(item);
    }

    /// 获取项数量
    #[must_use]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// 是否为空
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// 选中指定索引的项
    pub fn select(&mut self, index: Option<usize>) {
        self.selected = index;
    }

    /// 获取当前选中索引
    #[must_use]
    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// 切换选中项的展开/折叠状态
    pub fn toggle_selected(&mut self) {
        if let Some(idx) = self.selected
            && idx < self.items.len()
        {
            self.items[idx].toggle();
        }
    }

    /// 展开选中项
    pub fn expand_selected(&mut self) {
        if let Some(idx) = self.selected
            && idx < self.items.len()
        {
            self.items[idx].expand();
        }
    }

    /// 折叠选中项
    pub fn collapse_selected(&mut self) {
        if let Some(idx) = self.selected
            && idx < self.items.len()
        {
            self.items[idx].collapse();
        }
    }

    /// 展开所有项
    pub fn expand_all(&mut self) {
        for item in &mut self.items {
            item.expand();
        }
    }

    /// 折叠所有项
    pub fn collapse_all(&mut self) {
        for item in &mut self.items {
            item.collapse();
        }
    }

    /// 移动选中到下一项
    pub fn select_next(&mut self) {
        if self.items.is_empty() {
            return;
        }
        self.selected = Some(match self.selected {
            Some(idx) => (idx + 1) % self.items.len(),
            None => 0,
        });
    }

    /// 移动选中到上一项
    pub fn select_prev(&mut self) {
        if self.items.is_empty() {
            return;
        }
        self.selected = Some(match self.selected {
            Some(0) => self.items.len() - 1,
            Some(idx) => idx - 1,
            None => self.items.len() - 1,
        });
    }

    /// 获取所有项的引用
    #[must_use]
    pub fn items(&self) -> &[CollapsibleWidget] {
        &self.items
    }

    /// 获取指定索引项的可变引用
    pub fn get_mut(&mut self, index: usize) -> Option<&mut CollapsibleWidget> {
        self.items.get_mut(index)
    }

    /// 渲染列表到指定区域
    pub fn render(&self, frame: &mut ratatui::Frame, area: Rect, theme: &crate::theme::TuiTheme) {
        use ratatui::layout::{Constraint, Direction, Layout};

        let mut constraints: Vec<Constraint> = Vec::with_capacity(self.items.len());
        for item in &self.items {
            constraints.push(Constraint::Length(item.required_height()));
        }

        if constraints.is_empty() {
            let empty = Paragraph::new("No content").block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(theme.border_fg)),
            );
            frame.render_widget(empty, area);
            return;
        }

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints(constraints)
            .split(area);

        for (i, item) in self.items.iter().enumerate() {
            if i < chunks.len() {
                frame.render_widget(item, chunks[i]);
            }
        }
    }
}

impl Default for CollapsibleList {
    fn default() -> Self {
        Self::new()
    }
}

// ──────────────────────────── 测试 ────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    #[test]
    fn test_collapsible_widget_new() {
        let widget = CollapsibleWidget::new(
            "test title",
            vec![Line::raw("content line 1")],
            TuiTheme::default(),
        );

        assert_eq!(widget.title(), "test title");
        assert!(!widget.is_expanded());
        assert_eq!(widget.content_lines(), 1);
    }

    #[test]
    fn test_collapsible_widget_expanded_builder() {
        let widget =
            CollapsibleWidget::new("title", vec![Line::raw("content")], TuiTheme::default())
                .expanded(true);

        assert!(widget.is_expanded());
    }

    #[test]
    fn test_collapsible_widget_toggle() {
        let mut widget =
            CollapsibleWidget::new("title", vec![Line::raw("content")], TuiTheme::default());

        assert!(!widget.is_expanded());

        widget.toggle();
        assert!(widget.is_expanded());

        widget.toggle();
        assert!(!widget.is_expanded());
    }

    #[test]
    fn test_collapsible_widget_expand_collapse() {
        let mut widget =
            CollapsibleWidget::new("title", vec![Line::raw("content")], TuiTheme::default());

        widget.expand();
        assert!(widget.is_expanded());

        widget.collapse();
        assert!(!widget.is_expanded());
    }

    #[test]
    fn test_collapsible_widget_custom_summary() {
        let widget = CollapsibleWidget::new(
            "title",
            vec![Line::raw("some long content here")],
            TuiTheme::default(),
        )
        .with_summary("custom summary");

        assert_eq!(widget.display_summary(), "custom summary");
    }

    #[test]
    fn test_collapsible_widget_auto_summary() {
        let widget = CollapsibleWidget::new(
            "title",
            vec![Line::raw("auto generated summary text")],
            TuiTheme::default(),
        );

        assert_eq!(widget.display_summary(), "auto generated summary text");
    }

    #[test]
    fn test_collapsible_widget_auto_summary_truncation() {
        let long_text = "a".repeat(100);
        let widget =
            CollapsibleWidget::new("title", vec![Line::raw(long_text)], TuiTheme::default());

        let summary = widget.display_summary();
        // 60 bytes of 'a' + '…' (3 bytes UTF-8) = 63 bytes
        assert!(summary.len() <= 63);
        assert!(summary.ends_with('…'));
    }

    #[test]
    fn test_collapsible_widget_empty_content() {
        let widget = CollapsibleWidget::new("empty title", vec![], TuiTheme::default());

        assert_eq!(widget.content_lines(), 0);
        assert_eq!(widget.display_summary(), "");
        assert_eq!(widget.required_height(), 3); // collapsed = 1 + 2 borders
    }

    #[test]
    fn test_collapsible_widget_required_height_collapsed() {
        let widget = CollapsibleWidget::new(
            "title",
            vec![Line::raw("line1"), Line::raw("line2"), Line::raw("line3")],
            TuiTheme::default(),
        );

        // 折叠状态：1 行标题 + 2 行边框
        assert_eq!(widget.required_height(), 3);
    }

    #[test]
    fn test_collapsible_widget_required_height_expanded() {
        let widget = CollapsibleWidget::new(
            "title",
            vec![Line::raw("line1"), Line::raw("line2"), Line::raw("line3")],
            TuiTheme::default(),
        )
        .expanded(true);

        // 展开状态：1 行标题 + 1 行分隔线 + 3 行内容 + 2 行边框
        assert_eq!(widget.required_height(), 7);
    }

    #[test]
    fn test_tui_theme_default() {
        let theme = TuiTheme::default();
        assert_eq!(theme.title_fg, Color::Cyan);
        assert_eq!(theme.indicator_fg, Color::Yellow);
        assert_eq!(theme.content_fg, Color::White);
        assert_eq!(theme.border_fg, Color::DarkGray);
    }

    #[test]
    fn test_tui_theme_dark() {
        let theme = TuiTheme::dark();
        assert_eq!(theme.title_fg, Color::Cyan);
        assert_eq!(theme.indicator_fg, Color::Yellow);
    }

    #[test]
    fn test_tui_theme_light() {
        let theme = TuiTheme::light();
        assert_eq!(theme.title_fg, Color::Blue);
        assert_eq!(theme.indicator_fg, Color::Red);
        assert_eq!(theme.content_fg, Color::Black);
    }

    #[test]
    fn test_collapsible_list_new() {
        let list = CollapsibleList::new();
        assert!(list.is_empty());
        assert_eq!(list.len(), 0);
        assert_eq!(list.selected(), None);
    }

    #[test]
    fn test_collapsible_list_default() {
        let list = CollapsibleList::default();
        assert!(list.is_empty());
    }

    #[test]
    fn test_collapsible_list_push() {
        let mut list = CollapsibleList::new();
        list.push(CollapsibleWidget::new("t1", vec![], TuiTheme::default()));
        list.push(CollapsibleWidget::new("t2", vec![], TuiTheme::default()));

        assert_eq!(list.len(), 2);
        assert!(!list.is_empty());
    }

    #[test]
    fn test_collapsible_list_select() {
        let mut list = CollapsibleList::new();
        list.push(CollapsibleWidget::new("t1", vec![], TuiTheme::default()));
        list.push(CollapsibleWidget::new("t2", vec![], TuiTheme::default()));

        assert_eq!(list.selected(), None);

        list.select(Some(1));
        assert_eq!(list.selected(), Some(1));

        list.select(None);
        assert_eq!(list.selected(), None);
    }

    #[test]
    fn test_collapsible_list_toggle_selected() {
        let mut list = CollapsibleList::new();
        list.push(CollapsibleWidget::new(
            "t1",
            vec![Line::raw("c1")],
            TuiTheme::default(),
        ));
        list.push(CollapsibleWidget::new(
            "t2",
            vec![Line::raw("c2")],
            TuiTheme::default(),
        ));

        // 没有选中项时不应 panic
        list.toggle_selected();
        assert!(!list.items()[0].is_expanded());

        list.select(Some(0));
        list.toggle_selected();
        assert!(list.items()[0].is_expanded());
        assert!(!list.items()[1].is_expanded());

        list.toggle_selected();
        assert!(!list.items()[0].is_expanded());
    }

    #[test]
    fn test_collapsible_list_expand_collapse_selected() {
        let mut list = CollapsibleList::new();
        list.push(CollapsibleWidget::new(
            "t1",
            vec![Line::raw("c1")],
            TuiTheme::default(),
        ));
        list.select(Some(0));

        list.expand_selected();
        assert!(list.items()[0].is_expanded());

        list.collapse_selected();
        assert!(!list.items()[0].is_expanded());
    }

    #[test]
    fn test_collapsible_list_expand_collapse_all() {
        let mut list = CollapsibleList::new();
        list.push(CollapsibleWidget::new("t1", vec![], TuiTheme::default()));
        list.push(CollapsibleWidget::new("t2", vec![], TuiTheme::default()));
        list.push(CollapsibleWidget::new("t3", vec![], TuiTheme::default()));

        list.expand_all();
        assert!(list.items().iter().all(|i| i.is_expanded()));

        list.collapse_all();
        assert!(list.items().iter().all(|i| !i.is_expanded()));
    }

    #[test]
    fn test_collapsible_list_navigation() {
        let mut list = CollapsibleList::new();
        list.push(CollapsibleWidget::new("t1", vec![], TuiTheme::default()));
        list.push(CollapsibleWidget::new("t2", vec![], TuiTheme::default()));
        list.push(CollapsibleWidget::new("t3", vec![], TuiTheme::default()));

        // 初始无选中
        assert_eq!(list.selected(), None);

        // select_next 从 None 到 0
        list.select_next();
        assert_eq!(list.selected(), Some(0));

        // 继续前进
        list.select_next();
        assert_eq!(list.selected(), Some(1));

        list.select_next();
        assert_eq!(list.selected(), Some(2));

        // 循环回到 0
        list.select_next();
        assert_eq!(list.selected(), Some(0));

        // select_prev 从 0 到最后一个
        list.select_prev();
        assert_eq!(list.selected(), Some(2));

        list.select_prev();
        assert_eq!(list.selected(), Some(1));

        list.select_prev();
        assert_eq!(list.selected(), Some(0));
    }

    #[test]
    fn test_collapsible_list_navigation_empty() {
        let mut list = CollapsibleList::new();

        // 空列表不应 panic
        list.select_next();
        assert_eq!(list.selected(), None);

        list.select_prev();
        assert_eq!(list.selected(), None);
    }

    #[test]
    fn test_collapsible_list_get_mut() {
        let mut list = CollapsibleList::new();
        list.push(CollapsibleWidget::new(
            "t1",
            vec![Line::raw("c1")],
            TuiTheme::default(),
        ));

        assert!(list.get_mut(0).is_some());
        assert!(list.get_mut(1).is_none());

        list.get_mut(0).unwrap().expand();
        assert!(list.items()[0].is_expanded());
    }

    #[test]
    fn test_collapsible_list_items() {
        let mut list = CollapsibleList::new();
        list.push(CollapsibleWidget::new("t1", vec![], TuiTheme::default()));
        list.push(CollapsibleWidget::new("t2", vec![], TuiTheme::default()));

        let items = list.items();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title(), "t1");
        assert_eq!(items[1].title(), "t2");
    }

    #[test]
    fn test_collapsible_widget_clone() {
        let widget =
            CollapsibleWidget::new("title", vec![Line::raw("content")], TuiTheme::default());
        let cloned = widget.clone();

        assert_eq!(cloned.title(), widget.title());
        assert_eq!(cloned.is_expanded(), widget.is_expanded());
        assert_eq!(cloned.content_lines(), widget.content_lines());
    }

    #[test]
    fn test_collapsible_list_clone() {
        let mut list = CollapsibleList::new();
        list.push(CollapsibleWidget::new("t1", vec![], TuiTheme::default()));
        list.select(Some(0));

        let cloned = list.clone();
        assert_eq!(cloned.len(), list.len());
        assert_eq!(cloned.selected(), list.selected());
    }

    #[test]
    fn test_collapsible_widget_theme_clone() {
        let theme = TuiTheme::default();
        let cloned = theme.clone();
        assert_eq!(cloned.title_fg, theme.title_fg);
        assert_eq!(cloned.indicator_fg, theme.indicator_fg);
    }

    #[test]
    fn test_collapsible_list_empty_render() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let backend = TestBackend::new(40, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        let list = CollapsibleList::new();
        let theme = crate::theme::TuiTheme::default();

        terminal
            .draw(|frame| {
                list.render(frame, frame.area(), &theme);
            })
            .unwrap();
    }

    #[test]
    fn test_collapsible_list_with_items_render() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let backend = TestBackend::new(60, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut list = CollapsibleList::new();

        list.push(
            CollapsibleWidget::new(
                "bash (120ms)",
                vec![
                    Line::raw("$ ls -la"),
                    Line::raw("total 48"),
                    Line::raw("drwxr-xr-x  5 user staff  160 Jan  1 00:00 ."),
                ],
                TuiTheme::default(),
            )
            .with_summary("ls -la"),
        );

        list.push(
            CollapsibleWidget::new(
                "grep (50ms)",
                vec![
                    Line::raw("$ grep -r 'pattern' ."),
                    Line::raw("./file.rs:42:pattern"),
                ],
                TuiTheme::default(),
            )
            .expanded(true),
        );

        list.push(CollapsibleWidget::new(
            "echo (10ms)",
            vec![Line::raw("hello world")],
            TuiTheme::default(),
        ));

        let theme = crate::theme::TuiTheme::default();

        terminal
            .draw(|frame| {
                list.render(frame, frame.area(), &theme);
            })
            .unwrap();
    }

    #[test]
    fn test_collapsible_widget_direct_render() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let backend = TestBackend::new(50, 10);
        let mut terminal = Terminal::new(backend).unwrap();

        let widget = CollapsibleWidget::new(
            "test tool (100ms)",
            vec![Line::raw("line 1"), Line::raw("line 2")],
            TuiTheme::default(),
        );

        terminal
            .draw(|frame| {
                frame.render_widget(widget, frame.area());
            })
            .unwrap();
    }

    #[test]
    fn test_collapsible_widget_render_expanded() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let backend = TestBackend::new(50, 10);
        let mut terminal = Terminal::new(backend).unwrap();

        let widget = CollapsibleWidget::new(
            "test tool (100ms)",
            vec![Line::raw("line 1"), Line::raw("line 2")],
            TuiTheme::default(),
        )
        .expanded(true);

        terminal
            .draw(|frame| {
                frame.render_widget(widget, frame.area());
            })
            .unwrap();
    }

    #[test]
    fn test_collapsible_widget_render_small_area() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        // 高度为 2，不足以渲染（最小需要 3）
        let backend = TestBackend::new(50, 2);
        let mut terminal = Terminal::new(backend).unwrap();

        let widget =
            CollapsibleWidget::new("title", vec![Line::raw("content")], TuiTheme::default());

        // 不应 panic
        terminal
            .draw(|frame| {
                frame.render_widget(widget, frame.area());
            })
            .unwrap();
    }

    #[test]
    fn test_render_collapsed_and_expanded_title_lines() {
        let widget = CollapsibleWidget::new("bash", vec![Line::raw("output")], TuiTheme::default());

        let collapsed_line = widget.render_collapsed_title();
        assert_eq!(collapsed_line.spans.len(), 3); // indicator + title + summary

        let expanded_widget = widget.expanded(true);
        let expanded_line = expanded_widget.render_expanded_title();
        assert_eq!(expanded_line.spans.len(), 2); // indicator + title
    }
}
