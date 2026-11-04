#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]
//! 通用浮层组件系统
//!
//! 支持 Modal、Drawer、Popover、Toast 四种浮层类型。
//! 使用 ratatui 的 Clear widget 清除底层内容。

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

/// 动画类型
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AnimationType {
    /// 淡入/淡出
    Fade,
    /// 从左侧滑入/滑出
    SlideLeft,
    /// 从右侧滑入/滑出
    SlideRight,
    /// 从顶部滑入/滑出
    SlideTop,
    /// 从底部滑入/滑出
    SlideBottom,
}

/// 缓动函数类型
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EasingFunction {
    /// 线性
    Linear,
    /// 缓入
    EaseIn,
    /// 缓出
    EaseOut,
    /// 缓入缓出
    EaseInOut,
}

/// 动画状态
#[derive(Debug, Clone)]
pub struct AnimationState {
    /// 动画类型
    pub anim_type: AnimationType,
    /// 缓动函数
    pub easing: EasingFunction,
    /// 动画进度 (0.0 - 1.0)
    pub progress: f32,
    /// 动画持续时间（毫秒）
    pub duration_ms: u32,
    /// 已经过时间（毫秒）
    pub elapsed_ms: u32,
    /// 是否正在播放
    pub is_playing: bool,
    /// 是否反向播放（关闭动画）
    pub is_reversed: bool,
}

impl AnimationState {
    /// 创建新的动画状态
    #[must_use]
    pub fn new(anim_type: AnimationType, duration_ms: u32) -> Self {
        Self {
            anim_type,
            easing: EasingFunction::EaseInOut,
            progress: 0.0,
            duration_ms,
            elapsed_ms: 0,
            is_playing: false,
            is_reversed: false,
        }
    }

    /// 创建淡入动画
    #[must_use]
    pub fn fade_in(duration_ms: u32) -> Self {
        Self::new(AnimationType::Fade, duration_ms)
    }

    /// 创建滑入动画
    #[must_use]
    pub fn slide_in(direction: Anchor, duration_ms: u32) -> Self {
        let anim_type = match direction {
            Anchor::Left => AnimationType::SlideLeft,
            Anchor::Right => AnimationType::SlideRight,
            Anchor::Top => AnimationType::SlideTop,
            Anchor::Bottom => AnimationType::SlideBottom,
            _ => AnimationType::Fade,
        };
        Self::new(anim_type, duration_ms)
    }

    /// 开始播放动画
    pub fn play(&mut self) {
        self.is_playing = true;
        self.is_reversed = false;
        self.progress = 0.0;
        self.elapsed_ms = 0;
    }

    /// 开始播放关闭动画
    pub fn play_reverse(&mut self) {
        self.is_playing = true;
        self.is_reversed = true;
        self.progress = 1.0;
        self.elapsed_ms = 0;
    }

    /// 停止动画
    pub fn stop(&mut self) {
        self.is_playing = false;
    }

    /// 更新动画状态
    pub fn tick(&mut self, delta_ms: u32) {
        if !self.is_playing {
            return;
        }

        self.elapsed_ms += delta_ms;
        let raw_progress = (self.elapsed_ms as f32) / (self.duration_ms as f32);

        if self.is_reversed {
            self.progress = (1.0 - raw_progress).max(0.0);
            if self.progress <= 0.0 {
                self.is_playing = false;
            }
        } else {
            self.progress = raw_progress.min(1.0);
            if self.progress >= 1.0 {
                self.is_playing = false;
            }
        }
    }

    /// 获取缓动后的进度
    #[must_use]
    pub fn eased_progress(&self) -> f32 {
        match self.easing {
            EasingFunction::Linear => self.progress,
            EasingFunction::EaseIn => ease_in(self.progress),
            EasingFunction::EaseOut => ease_out(self.progress),
            EasingFunction::EaseInOut => ease_in_out(self.progress),
        }
    }

    /// 动画是否正在播放
    #[must_use]
    pub fn is_playing(&self) -> bool {
        self.is_playing
    }

    /// 动画是否已完成
    #[must_use]
    pub fn is_finished(&self) -> bool {
        !self.is_playing && self.progress >= 1.0
    }
}

/// 缓入函数 (二次方)
fn ease_in(t: f32) -> f32 {
    t * t
}

/// 缓出函数 (二次方)
fn ease_out(t: f32) -> f32 {
    t * (2.0 - t)
}

/// 缓入缓出函数 (二次方)
fn ease_in_out(t: f32) -> f32 {
    if t < 0.5 {
        2.0 * t * t
    } else {
        -1.0 + (4.0 - 2.0 * t) * t
    }
}
/// 浮层锚点位置
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Anchor {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
    Center,
}

/// 浮层类型
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OverlayKind {
    /// 居中模态对话框，背景变暗
    Modal,
    /// 从边缘滑入的抽屉
    Drawer,
    /// 相对于触发元素的弹出框
    Popover,
    /// 角落通知
    Toast,
}

/// 浮层状态
#[derive(Debug, Clone)]
pub struct OverlayState {
    /// 浮层类型
    pub kind: OverlayKind,
    /// 锚点位置
    pub anchor: Anchor,
    /// 是否打开
    pub is_open: bool,
    /// 动画进度 (0.0 - 1.0)
    pub animation_progress: f32,
    /// 浮层标题
    pub title: String,
    /// 浮层内容
    pub content: Vec<String>,
    /// 浮层宽度百分比
    pub width_percent: u16,
    /// 浮层高度百分比
    pub height_percent: u16,
    /// 动画状态
    pub animation: Option<AnimationState>,
}

impl OverlayState {
    /// 创建新的浮层状态
    #[must_use]
    pub fn new(kind: OverlayKind, anchor: Anchor, title: String) -> Self {
        Self {
            kind,
            anchor,
            is_open: false,
            animation_progress: 0.0,
            title,
            content: Vec::new(),
            width_percent: 50,
            height_percent: 50,
            animation: None,
        }
    }

    /// 创建 Modal 浮层
    #[must_use]
    pub fn modal(title: String) -> Self {
        Self::new(OverlayKind::Modal, Anchor::Center, title)
    }

    /// 创建 Drawer 浮层
    #[must_use]
    pub fn drawer(anchor: Anchor, title: String) -> Self {
        Self::new(OverlayKind::Drawer, anchor, title)
    }

    /// 创建 Popover 浮层
    #[must_use]
    pub fn popover(anchor: Anchor, title: String) -> Self {
        Self::new(OverlayKind::Popover, anchor, title)
    }

    /// 创建 Toast 浮层
    #[must_use]
    pub fn toast(title: String) -> Self {
        Self::new(OverlayKind::Toast, Anchor::BottomRight, title)
    }

    /// 打开浮层
    pub fn open(&mut self) {
        self.is_open = true;
        self.animation_progress = 0.0;
    }

    /// 关闭浮层
    pub fn close(&mut self) {
        self.is_open = false;
        self.animation_progress = 0.0;
    }

    /// 设置动画
    pub fn set_animation(&mut self, animation: AnimationState) {
        self.animation = Some(animation);
    }

    /// 开始打开动画
    pub fn open_with_animation(&mut self) {
        self.is_open = true;
        if let Some(ref mut anim) = self.animation {
            anim.play();
        }
    }

    /// 开始关闭动画
    pub fn close_with_animation(&mut self) {
        if let Some(ref mut anim) = self.animation {
            anim.play_reverse();
        } else {
            self.is_open = false;
        }
    }

    /// 更新动画状态（毫秒增量）
    pub fn tick(&mut self, delta_ms: u32) {
        if let Some(ref mut anim) = self.animation {
            anim.tick(delta_ms);
            self.animation_progress = anim.eased_progress();

            // 如果是关闭动画且已完成，关闭浮层
            if anim.is_reversed && !anim.is_playing {
                self.is_open = false;
            }
        }
    }

    /// 切换浮层状态
    pub fn toggle(&mut self) {
        if self.is_open {
            self.close();
        } else {
            self.open();
        }
    }

    /// 查询浮层是否打开
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.is_open
    }

    /// 获取动画进度
    #[must_use]
    pub fn animation_progress(&self) -> f32 {
        self.animation_progress
    }

    /// 更新动画进度
    pub fn update_animation(&mut self, delta: f32) {
        if self.is_open {
            self.animation_progress = (self.animation_progress + delta).min(1.0);
        }
    }

    /// 设置浮层内容
    pub fn set_content(&mut self, content: Vec<String>) {
        self.content = content;
    }

    /// 添加内容行
    pub fn add_content(&mut self, line: String) {
        self.content.push(line);
    }

    /// 设置浮层大小
    pub fn set_size(&mut self, width_percent: u16, height_percent: u16) {
        self.width_percent = width_percent;
        self.height_percent = height_percent;
    }

    /// 渲染浮层
    pub fn render(&self, frame: &mut Frame, area: Rect, theme: &crate::theme::TuiTheme) {
        if !self.is_open {
            return;
        }

        match self.kind {
            OverlayKind::Modal => self.render_modal(frame, area, theme),
            OverlayKind::Drawer => self.render_drawer(frame, area, theme),
            OverlayKind::Popover => self.render_popover(frame, area, theme),
            OverlayKind::Toast => self.render_toast(frame, area, theme),
        }
    }

    /// 渲染 Modal 浮层
    fn render_modal(&self, frame: &mut Frame, area: Rect, theme: &crate::theme::TuiTheme) {
        // 清除底层内容（半透明效果）
        frame.render_widget(Clear, area);

        // 计算居中区域
        let modal_area = centered_rect(self.width_percent, self.height_percent, area);

        // 渲染背景遮罩（使用 ░ 字符模拟半透明）
        let backdrop = Paragraph::new("░".repeat((area.width * area.height) as usize))
            .style(Style::default().fg(theme.overlay_backdrop_bg).bg(theme.bg));
        frame.render_widget(backdrop, area);

        // 渲染浮层边框
        let block = Block::default()
            .title(format!(" {} ", self.title))
            .borders(Borders::ALL)
            .style(Style::default().fg(theme.overlay_fg).bg(theme.overlay_bg));

        // 渲染内容
        let lines: Vec<Line> = self
            .content
            .iter()
            .map(|s| Line::from(Span::styled(s, Style::default().fg(theme.overlay_fg))))
            .collect();

        let paragraph = Paragraph::new(lines)
            .block(block)
            .alignment(ratatui::layout::Alignment::Center)
            .wrap(Wrap { trim: true });

        frame.render_widget(paragraph, modal_area);
    }

    /// 渲染 Drawer 浮层
    fn render_drawer(&self, frame: &mut Frame, area: Rect, theme: &crate::theme::TuiTheme) {
        // 清除底层内容
        frame.render_widget(Clear, area);

        // 根据锚点计算抽屉位置
        let drawer_area = match self.anchor {
            Anchor::Left => {
                let chunks = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([
                        Constraint::Percentage(self.width_percent),
                        Constraint::Percentage(100 - self.width_percent),
                    ])
                    .split(area);
                chunks[0]
            }
            Anchor::Right => {
                let chunks = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([
                        Constraint::Percentage(100 - self.width_percent),
                        Constraint::Percentage(self.width_percent),
                    ])
                    .split(area);
                chunks[1]
            }
            Anchor::Top => {
                let chunks = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Percentage(self.height_percent),
                        Constraint::Percentage(100 - self.height_percent),
                    ])
                    .split(area);
                chunks[0]
            }
            Anchor::Bottom => {
                let chunks = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Percentage(100 - self.height_percent),
                        Constraint::Percentage(self.height_percent),
                    ])
                    .split(area);
                chunks[1]
            }
            _ => centered_rect(self.width_percent, self.height_percent, area),
        };

        // 渲染边框
        let block = Block::default()
            .title(format!(" {} ", self.title))
            .borders(Borders::ALL)
            .style(Style::default().fg(theme.overlay_fg).bg(theme.overlay_bg));

        // 渲染内容
        let lines: Vec<Line> = self
            .content
            .iter()
            .map(|s| Line::from(Span::styled(s, Style::default().fg(theme.overlay_fg))))
            .collect();

        let paragraph = Paragraph::new(lines).block(block).wrap(Wrap { trim: true });

        frame.render_widget(paragraph, drawer_area);
    }

    /// 渲染 Popover 浮层
    fn render_popover(&self, frame: &mut Frame, area: Rect, theme: &crate::theme::TuiTheme) {
        // 清除底层内容
        frame.render_widget(Clear, area);

        // 计算弹出框位置（相对于锚点）
        let popover_area = match self.anchor {
            Anchor::TopLeft => {
                let x = area.x;
                let y = area.y;
                Rect::new(
                    x,
                    y,
                    self.width_percent * area.width / 100,
                    self.height_percent * area.height / 100,
                )
            }
            Anchor::TopRight => {
                let w = self.width_percent * area.width / 100;
                let x = area.x + area.width - w;
                let y = area.y;
                Rect::new(x, y, w, self.height_percent * area.height / 100)
            }
            Anchor::BottomLeft => {
                let h = self.height_percent * area.height / 100;
                let x = area.x;
                let y = area.y + area.height - h;
                Rect::new(x, y, self.width_percent * area.width / 100, h)
            }
            Anchor::BottomRight => {
                let w = self.width_percent * area.width / 100;
                let h = self.height_percent * area.height / 100;
                let x = area.x + area.width - w;
                let y = area.y + area.height - h;
                Rect::new(x, y, w, h)
            }
            _ => centered_rect(self.width_percent, self.height_percent, area),
        };

        // 渲染边框
        let block = Block::default()
            .title(format!(" {} ", self.title))
            .borders(Borders::ALL)
            .style(Style::default().fg(theme.overlay_fg).bg(theme.overlay_bg));

        // 渲染内容
        let lines: Vec<Line> = self
            .content
            .iter()
            .map(|s| Line::from(Span::styled(s, Style::default().fg(theme.overlay_fg))))
            .collect();

        let paragraph = Paragraph::new(lines).block(block).wrap(Wrap { trim: true });

        frame.render_widget(paragraph, popover_area);
    }

    /// 渲染 Toast 浮层
    fn render_toast(&self, frame: &mut Frame, area: Rect, theme: &crate::theme::TuiTheme) {
        // Toast 不清除底层内容
        let toast_width = self.width_percent.min(40);
        let toast_height = self.height_percent.min(20);

        let toast_area = match self.anchor {
            Anchor::TopRight => {
                let x = area.x + area.width - toast_width * area.width / 100 - 1;
                let y = area.y + 1;
                Rect::new(
                    x,
                    y,
                    toast_width * area.width / 100,
                    toast_height * area.height / 100,
                )
            }
            Anchor::BottomRight => {
                let x = area.x + area.width - toast_width * area.width / 100 - 1;
                let y = area.y + area.height - toast_height * area.height / 100 - 1;
                Rect::new(
                    x,
                    y,
                    toast_width * area.width / 100,
                    toast_height * area.height / 100,
                )
            }
            Anchor::TopLeft => {
                let x = area.x + 1;
                let y = area.y + 1;
                Rect::new(
                    x,
                    y,
                    toast_width * area.width / 100,
                    toast_height * area.height / 100,
                )
            }
            Anchor::BottomLeft => {
                let x = area.x + 1;
                let y = area.y + area.height - toast_height * area.height / 100 - 1;
                Rect::new(
                    x,
                    y,
                    toast_width * area.width / 100,
                    toast_height * area.height / 100,
                )
            }
            _ => {
                let x = area.x + area.width - toast_width * area.width / 100 - 1;
                let y = area.y + area.height - toast_height * area.height / 100 - 1;
                Rect::new(
                    x,
                    y,
                    toast_width * area.width / 100,
                    toast_height * area.height / 100,
                )
            }
        };

        // 渲染边框
        let block = Block::default()
            .title(format!(" {} ", self.title))
            .borders(Borders::ALL)
            .style(Style::default().fg(theme.warning_fg).bg(theme.overlay_bg));

        // 渲染内容
        let lines: Vec<Line> = self
            .content
            .iter()
            .map(|s| Line::from(Span::styled(s, Style::default().fg(theme.overlay_fg))))
            .collect();

        let paragraph = Paragraph::new(lines).block(block).wrap(Wrap { trim: true });

        frame.render_widget(paragraph, toast_area);
    }
}

/// 创建居中矩形区域
///
/// # Arguments
/// * `percent_x` - 宽度百分比
/// * `percent_y` - 高度百分比
/// * `area` - 父区域
///
/// # Returns
/// 居中后的矩形区域
#[must_use]
pub fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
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
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn test_overlay_state_new() {
        let overlay = OverlayState::new(OverlayKind::Modal, Anchor::Center, "Test".to_string());
        assert_eq!(overlay.kind, OverlayKind::Modal);
        assert_eq!(overlay.anchor, Anchor::Center);
        assert!(!overlay.is_open());
        assert_eq!(overlay.animation_progress(), 0.0);
        assert_eq!(overlay.title, "Test");
    }

    #[test]
    fn test_overlay_state_modal() {
        let overlay = OverlayState::modal("Modal".to_string());
        assert_eq!(overlay.kind, OverlayKind::Modal);
        assert_eq!(overlay.anchor, Anchor::Center);
        assert_eq!(overlay.title, "Modal");
    }

    #[test]
    fn test_overlay_state_drawer() {
        let overlay = OverlayState::drawer(Anchor::Right, "Drawer".to_string());
        assert_eq!(overlay.kind, OverlayKind::Drawer);
        assert_eq!(overlay.anchor, Anchor::Right);
        assert_eq!(overlay.title, "Drawer");
    }

    #[test]
    fn test_overlay_state_popover() {
        let overlay = OverlayState::popover(Anchor::BottomRight, "Popover".to_string());
        assert_eq!(overlay.kind, OverlayKind::Popover);
        assert_eq!(overlay.anchor, Anchor::BottomRight);
        assert_eq!(overlay.title, "Popover");
    }

    #[test]
    fn test_overlay_state_toast() {
        let overlay = OverlayState::toast("Toast".to_string());
        assert_eq!(overlay.kind, OverlayKind::Toast);
        assert_eq!(overlay.anchor, Anchor::BottomRight);
        assert_eq!(overlay.title, "Toast");
    }

    #[test]
    fn test_overlay_open_close() {
        let mut overlay = OverlayState::modal("Test".to_string());
        assert!(!overlay.is_open());

        overlay.open();
        assert!(overlay.is_open());
        assert_eq!(overlay.animation_progress(), 0.0);

        overlay.close();
        assert!(!overlay.is_open());
        assert_eq!(overlay.animation_progress(), 0.0);
    }

    #[test]
    fn test_overlay_toggle() {
        let mut overlay = OverlayState::modal("Test".to_string());
        assert!(!overlay.is_open());

        overlay.toggle();
        assert!(overlay.is_open());

        overlay.toggle();
        assert!(!overlay.is_open());
    }

    #[test]
    fn test_overlay_animation() {
        let mut overlay = OverlayState::modal("Test".to_string());
        overlay.open();

        overlay.update_animation(0.5);
        assert_eq!(overlay.animation_progress(), 0.5);

        overlay.update_animation(0.3);
        assert_eq!(overlay.animation_progress(), 0.8);

        overlay.update_animation(0.5);
        assert_eq!(overlay.animation_progress(), 1.0); // 应该被限制在 1.0
    }

    #[test]
    fn test_overlay_content() {
        let mut overlay = OverlayState::modal("Test".to_string());
        assert!(overlay.content.is_empty());

        overlay.add_content("Line 1".to_string());
        overlay.add_content("Line 2".to_string());
        assert_eq!(overlay.content.len(), 2);
        assert_eq!(overlay.content[0], "Line 1");
        assert_eq!(overlay.content[1], "Line 2");

        overlay.set_content(vec!["New Line".to_string()]);
        assert_eq!(overlay.content.len(), 1);
        assert_eq!(overlay.content[0], "New Line");
    }

    #[test]
    fn test_overlay_size() {
        let mut overlay = OverlayState::modal("Test".to_string());
        assert_eq!(overlay.width_percent, 50);
        assert_eq!(overlay.height_percent, 50);

        overlay.set_size(75, 60);
        assert_eq!(overlay.width_percent, 75);
        assert_eq!(overlay.height_percent, 60);
    }

    #[test]
    fn test_centered_rect() {
        let area = Rect::new(0, 0, 100, 100);
        let centered = centered_rect(50, 50, area);

        assert_eq!(centered.x, 25);
        assert_eq!(centered.y, 25);
        assert_eq!(centered.width, 50);
        assert_eq!(centered.height, 50);
    }

    #[test]
    fn test_centered_rect_different_sizes() {
        let area = Rect::new(0, 0, 80, 24);

        let centered = centered_rect(50, 50, area);
        assert_eq!(centered.x, 20);
        assert_eq!(centered.y, 6);
        assert_eq!(centered.width, 40);
        assert_eq!(centered.height, 12);

        let centered = centered_rect(80, 80, area);
        assert_eq!(centered.x, 8);
        assert_eq!(centered.y, 2);
        assert_eq!(centered.width, 64);
        assert_eq!(centered.height, 20); // ratatui Percentage rounding: 24*80/100 ≈ 20
    }

    #[test]
    fn test_overlay_render_modal() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();

        let overlay = OverlayState::modal("Test Modal".to_string());

        terminal
            .draw(|frame| {
                overlay.render(frame, frame.area(), &crate::theme::TuiTheme::default());
            })
            .unwrap();

        // Modal 不打开时不渲染
        assert!(!overlay.is_open());
    }

    #[test]
    fn test_overlay_render_drawer() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();

        let mut overlay = OverlayState::drawer(Anchor::Right, "Test Drawer".to_string());
        overlay.open();
        overlay.add_content("Drawer content".to_string());

        terminal
            .draw(|frame| {
                overlay.render(frame, frame.area(), &crate::theme::TuiTheme::default());
            })
            .unwrap();

        assert!(overlay.is_open());
    }

    #[test]
    fn test_overlay_render_toast() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();

        let mut overlay = OverlayState::toast("Test Toast".to_string());
        overlay.open();
        overlay.add_content("Toast message".to_string());

        terminal
            .draw(|frame| {
                overlay.render(frame, frame.area(), &crate::theme::TuiTheme::default());
            })
            .unwrap();

        assert!(overlay.is_open());
    }

    #[test]
    fn test_overlay_render_popover() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();

        let mut overlay = OverlayState::popover(Anchor::BottomRight, "Test Popover".to_string());
        overlay.open();
        overlay.add_content("Popover content".to_string());

        terminal
            .draw(|frame| {
                overlay.render(frame, frame.area(), &crate::theme::TuiTheme::default());
            })
            .unwrap();

        assert!(overlay.is_open());
    }

    #[test]
    fn test_animation_state_new() {
        let anim = AnimationState::new(AnimationType::Fade, 300);
        assert_eq!(anim.anim_type, AnimationType::Fade);
        assert_eq!(anim.duration_ms, 300);
        assert_eq!(anim.progress, 0.0);
        assert!(!anim.is_playing);
        assert!(!anim.is_reversed);
    }

    #[test]
    fn test_animation_fade_in() {
        let anim = AnimationState::fade_in(200);
        assert_eq!(anim.anim_type, AnimationType::Fade);
        assert_eq!(anim.duration_ms, 200);
    }

    #[test]
    fn test_animation_slide_in() {
        let anim = AnimationState::slide_in(Anchor::Left, 300);
        assert_eq!(anim.anim_type, AnimationType::SlideLeft);

        let anim = AnimationState::slide_in(Anchor::Right, 300);
        assert_eq!(anim.anim_type, AnimationType::SlideRight);
    }

    #[test]
    fn test_animation_play() {
        let mut anim = AnimationState::fade_in(300);
        anim.play();
        assert!(anim.is_playing);
        assert!(!anim.is_reversed);
        assert_eq!(anim.progress, 0.0);
    }

    #[test]
    fn test_animation_play_reverse() {
        let mut anim = AnimationState::fade_in(300);
        anim.play_reverse();
        assert!(anim.is_playing);
        assert!(anim.is_reversed);
        assert_eq!(anim.progress, 1.0);
    }

    #[test]
    fn test_animation_tick() {
        let mut anim = AnimationState::fade_in(100);
        anim.play();

        anim.tick(50);
        assert_eq!(anim.progress, 0.5);
        assert!(anim.is_playing);

        anim.tick(50);
        assert_eq!(anim.progress, 1.0);
        assert!(!anim.is_playing); // 动画完成
    }

    #[test]
    fn test_animation_tick_reverse() {
        let mut anim = AnimationState::fade_in(100);
        anim.play_reverse();

        anim.tick(50);
        assert_eq!(anim.progress, 0.5);
        assert!(anim.is_playing);

        anim.tick(50);
        assert_eq!(anim.progress, 0.0);
        assert!(!anim.is_playing); // 动画完成
    }

    #[test]
    fn test_animation_easing() {
        let mut anim = AnimationState::fade_in(100);
        anim.easing = EasingFunction::EaseIn;
        anim.play();

        anim.tick(50);
        let eased = anim.eased_progress();
        assert!(eased < 0.5); // EaseIn 在前半段较慢
    }

    #[test]
    fn test_animation_stop() {
        let mut anim = AnimationState::fade_in(100);
        anim.play();
        anim.tick(50);
        anim.stop();
        assert!(!anim.is_playing);
    }

    #[test]
    fn test_overlay_with_animation() {
        let mut overlay = OverlayState::modal("Test".to_string());
        let anim = AnimationState::fade_in(200);
        overlay.set_animation(anim);

        overlay.open_with_animation();
        assert!(overlay.is_open());
        assert!(overlay.animation.is_some());
        assert!(overlay.animation.as_ref().unwrap().is_playing());
    }

    #[test]
    fn test_overlay_close_with_animation() {
        let mut overlay = OverlayState::modal("Test".to_string());
        let anim = AnimationState::fade_in(200);
        overlay.set_animation(anim);

        overlay.open();
        overlay.close_with_animation();
        // 动画播放中，浮层仍然打开
        assert!(overlay.is_open());

        // 模拟动画完成
        if let Some(ref mut anim) = overlay.animation {
            anim.tick(200);
        }
        overlay.tick(200);
        assert!(!overlay.is_open());
    }

    #[test]
    fn test_easing_functions() {
        assert_eq!(ease_in(0.0), 0.0);
        assert_eq!(ease_in(0.5), 0.25);
        assert_eq!(ease_in(1.0), 1.0);

        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(0.5), 0.75);
        assert_eq!(ease_out(1.0), 1.0);

        assert_eq!(ease_in_out(0.0), 0.0);
        assert_eq!(ease_in_out(0.5), 0.5);
        assert_eq!(ease_in_out(1.0), 1.0);
    }
}
