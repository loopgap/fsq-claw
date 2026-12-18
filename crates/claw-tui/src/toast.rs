//! Toast 通知系统
//!
//! 提供滑入式 Toast 通知，支持动画、进度条和堆叠显示。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Gauge, Paragraph};
use std::time::{Duration, Instant};

/// Toast 通知级别
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ToastLevel {
    /// 信息通知
    Info,
    /// 成功通知
    Success,
    /// 警告通知
    Warning,
    /// 错误通知
    Error,
}

impl ToastLevel {
    /// 获取图标
    #[must_use]
    pub fn icon(&self) -> &str {
        match self {
            ToastLevel::Info => "ℹ",
            ToastLevel::Success => "✓",
            ToastLevel::Warning => "⚠",
            ToastLevel::Error => "✗",
        }
    }

    /// 获取颜色
    #[must_use]
    pub fn color(&self) -> Color {
        match self {
            ToastLevel::Info => Color::Blue,
            ToastLevel::Success => Color::Green,
            ToastLevel::Warning => Color::Yellow,
            ToastLevel::Error => Color::Red,
        }
    }

    /// 从主题获取颜色
    #[must_use]
    pub fn theme_color(&self, theme: &crate::theme::TuiTheme) -> Color {
        match self {
            ToastLevel::Info => theme.info_fg,
            ToastLevel::Success => theme.success_fg,
            ToastLevel::Warning => theme.warning_fg,
            ToastLevel::Error => theme.error_fg,
        }
    }
}

/// Toast 通知
#[derive(Debug, Clone)]
pub struct Toast {
    /// 消息内容
    pub message: String,
    /// 通知级别
    pub level: ToastLevel,
    /// 创建时间
    pub created_at: Instant,
    /// 显示持续时间
    pub duration: Duration,
    /// 动画进度 (0.0 - 1.0)
    pub animation_progress: f32,
    /// 是否正在关闭
    pub is_closing: bool,
}

impl Toast {
    /// 创建新的 Toast
    #[must_use]
    pub fn new(message: impl Into<String>, level: ToastLevel) -> Self {
        Self {
            message: message.into(),
            level,
            created_at: Instant::now(),
            duration: Duration::from_secs(3),
            animation_progress: 0.0,
            is_closing: false,
        }
    }

    /// 设置持续时间
    #[must_use]
    pub fn with_duration(mut self, duration: Duration) -> Self {
        self.duration = duration;
        self
    }

    /// 是否已过期
    #[must_use]
    pub fn is_expired(&self) -> bool {
        self.created_at.elapsed() >= self.duration
    }

    /// 剩余时间比例
    #[must_use]
    pub fn remaining_ratio(&self) -> f32 {
        let elapsed = self.created_at.elapsed().as_secs_f32();
        let total = self.duration.as_secs_f32();
        (1.0 - (elapsed / total)).clamp(0.0, 1.0)
    }

    /// 更新动画
    pub fn tick(&mut self, delta_ms: u32) {
        if self.is_closing {
            self.animation_progress = (self.animation_progress - delta_ms as f32 / 200.0).max(0.0);
        } else if self.animation_progress < 1.0 {
            self.animation_progress = (self.animation_progress + delta_ms as f32 / 200.0).min(1.0);
        }
    }

    /// 开始关闭动画
    pub fn start_closing(&mut self) {
        self.is_closing = true;
        // 确保动画进度为1.0（完全可见），然后开始关闭动画
        self.animation_progress = 1.0;
    }

    /// 动画是否完成
    #[must_use]
    pub fn is_animation_done(&self) -> bool {
        self.is_closing && self.animation_progress <= 0.0
    }
}

/// Toast 管理器
pub struct ToastManager {
    /// Toast 列表
    pub toasts: Vec<Toast>,
    /// 最大可见数量
    max_visible: usize,
}

impl ToastManager {
    /// 创建新的 Toast 管理器
    #[must_use]
    pub fn new() -> Self {
        Self {
            toasts: Vec::new(),
            max_visible: 5,
        }
    }

    /// 添加信息通知
    pub fn info(&mut self, message: impl Into<String>) {
        self.toasts.push(Toast::new(message, ToastLevel::Info));
        self.cleanup();
    }

    /// 添加成功通知
    pub fn success(&mut self, message: impl Into<String>) {
        self.toasts.push(Toast::new(message, ToastLevel::Success));
        self.cleanup();
    }

    /// 添加警告通知
    pub fn warning(&mut self, message: impl Into<String>) {
        self.toasts.push(Toast::new(message, ToastLevel::Warning));
        self.cleanup();
    }

    /// 添加错误通知
    pub fn error(&mut self, message: impl Into<String>) {
        self.toasts
            .push(Toast::new(message, ToastLevel::Error).with_duration(Duration::from_secs(5)));
        self.cleanup();
    }

    /// 清理过期和动画完成的 Toast
    pub fn cleanup(&mut self) {
        // 标记过期的 Toast 为正在关闭
        for toast in &mut self.toasts {
            if toast.is_expired() && !toast.is_closing {
                toast.start_closing();
            }
        }

        // 移除动画完成的 Toast
        self.toasts.retain(|t| !t.is_animation_done());

        // 限制最大可见数量
        let excess = self.toasts.len().saturating_sub(self.max_visible);
        for toast in &mut self.toasts[..excess] {
            if !toast.is_closing {
                toast.start_closing();
            }
        }
    }

    /// 更新动画
    pub fn tick(&mut self, delta_ms: u32) {
        for toast in &mut self.toasts {
            toast.tick(delta_ms);
        }
        self.cleanup();
    }

    /// 渲染 Toast
    pub fn render(&mut self, frame: &mut Frame, area: Rect, theme: &crate::theme::TuiTheme) {
        self.cleanup();

        if self.toasts.is_empty() {
            return;
        }

        let toast_height = 3u16;
        let spacing = 1u16;
        let max_width = 60u16;

        // 从右上角开始渲染
        let start_x = area.x + area.width.saturating_sub(max_width + 4);
        let start_y = area.y + 1;

        for (i, toast) in self.toasts.iter().enumerate() {
            let y_offset = u16::try_from(i).unwrap_or(u16::MAX) * (toast_height + spacing);
            let y = start_y + y_offset;

            // 检查是否超出屏幕
            if y + toast_height > area.y + area.height {
                break;
            }

            // 计算滑入动画偏移
            let slide_offset = if toast.animation_progress < 1.0 {
                let progress = toast.animation_progress;
                let offset = (1.0 - progress) * f32::from(max_width);
                offset as u16
            } else {
                0
            };

            let toast_area = Rect {
                x: start_x + slide_offset,
                y,
                width: max_width.min(area.width.saturating_sub(4)),
                height: toast_height,
            };

            // 清除底层内容
            frame.render_widget(Clear, toast_area);

            let color = toast.level.theme_color(theme);
            let icon = toast.level.icon();
            let remaining = toast.remaining_ratio();

            // 构建内容行
            let line = Line::from(vec![
                Span::styled(
                    format!(" {icon} "),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ),
                Span::raw(&toast.message),
            ]);

            // 边框样式（随时间变暗）
            let border_style = if remaining < 0.3 {
                Style::default().fg(theme.disabled_fg)
            } else {
                Style::default().fg(color)
            };

            // 渲染 Toast 边框和内容
            let block = Block::default()
                .borders(Borders::ALL)
                .border_style(border_style);

            let paragraph = Paragraph::new(line).block(block);
            frame.render_widget(paragraph, toast_area);

            // 渲染进度条
            if toast_height >= 3 {
                let progress_area = Rect {
                    x: toast_area.x + 1,
                    y: toast_area.y + toast_area.height - 1,
                    width: toast_area.width.saturating_sub(2),
                    height: 1,
                };

                let gauge = Gauge::default()
                    .gauge_style(Style::default().fg(color).bg(theme.progress_bg))
                    .ratio(f64::from(remaining));
                frame.render_widget(gauge, progress_area);
            }
        }
    }
}

impl Default for ToastManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_toast_creation() {
        let toast = Toast::new("Test", ToastLevel::Info);
        assert_eq!(toast.message, "Test");
        assert_eq!(toast.level, ToastLevel::Info);
        assert!(!toast.is_expired());
        assert_eq!(toast.animation_progress, 0.0);
        assert!(!toast.is_closing);
    }

    #[test]
    fn test_toast_level_icon() {
        assert_eq!(ToastLevel::Info.icon(), "ℹ");
        assert_eq!(ToastLevel::Success.icon(), "✓");
        assert_eq!(ToastLevel::Warning.icon(), "⚠");
        assert_eq!(ToastLevel::Error.icon(), "✗");
    }

    #[test]
    fn test_toast_level_color() {
        assert_eq!(ToastLevel::Info.color(), Color::Blue);
        assert_eq!(ToastLevel::Success.color(), Color::Green);
        assert_eq!(ToastLevel::Warning.color(), Color::Yellow);
        assert_eq!(ToastLevel::Error.color(), Color::Red);
    }

    #[test]
    fn test_toast_with_duration() {
        let toast = Toast::new("Test", ToastLevel::Info).with_duration(Duration::from_secs(10));
        assert_eq!(toast.duration, Duration::from_secs(10));
    }

    #[test]
    fn test_toast_remaining_ratio() {
        let toast = Toast::new("Test", ToastLevel::Info);
        let ratio = toast.remaining_ratio();
        assert!(ratio > 0.9); // 刚创建，应该接近 1.0
    }

    #[test]
    fn test_toast_animation() {
        let mut toast = Toast::new("Test", ToastLevel::Info);
        assert_eq!(toast.animation_progress, 0.0);

        toast.tick(100);
        assert!(toast.animation_progress > 0.0);

        toast.tick(100);
        assert!(toast.animation_progress > 0.0);

        // 动画应该在 200ms 内完成
        toast.tick(100);
        assert_eq!(toast.animation_progress, 1.0);
    }

    #[test]
    fn test_toast_closing_animation() {
        let mut toast = Toast::new("Test", ToastLevel::Info);

        // 先完成打开动画
        toast.tick(300);
        assert_eq!(toast.animation_progress, 1.0);

        // 开始关闭动画
        toast.start_closing();
        assert!(toast.is_closing);

        toast.tick(100);
        assert!(toast.animation_progress < 1.0);

        toast.tick(200);
        assert!(toast.is_animation_done());
    }

    #[test]
    fn test_toast_manager_add() {
        let mut manager = ToastManager::new();
        assert!(manager.toasts.is_empty());

        manager.info("Info message");
        assert_eq!(manager.toasts.len(), 1);
        assert_eq!(manager.toasts[0].level, ToastLevel::Info);

        manager.success("Success message");
        assert_eq!(manager.toasts.len(), 2);
        assert_eq!(manager.toasts[1].level, ToastLevel::Success);

        manager.warning("Warning message");
        assert_eq!(manager.toasts.len(), 3);

        manager.error("Error message");
        assert_eq!(manager.toasts.len(), 4);
    }

    #[test]
    fn test_toast_max_visible() {
        let mut manager = ToastManager::new();
        for i in 0..10 {
            manager.info(format!("Message {}", i));
            // 需要推进动画时间，让旧的 Toast 完成关闭
            manager.tick(300);
        }
        // 应该限制在最大可见数量
        assert!(manager.toasts.len() <= manager.max_visible);
    }

    #[test]
    fn excess_toast_keeps_closing_across_short_frames() {
        let mut manager = ToastManager::new();
        for i in 0..=manager.max_visible {
            manager.info(i.to_string());
        }
        manager.tick(100);
        manager.cleanup();
        assert_eq!(manager.toasts[0].animation_progress, 0.5);
        manager.tick(100);
        assert_eq!(manager.toasts.len(), manager.max_visible);
        assert_eq!(manager.toasts[0].message, "1");
    }

    #[test]
    fn test_toast_manager_tick() {
        let mut manager = ToastManager::new();
        manager.info("Test");

        assert_eq!(manager.toasts[0].animation_progress, 0.0);

        manager.tick(100);
        assert!(manager.toasts[0].animation_progress > 0.0);
    }

    #[test]
    fn test_toast_cleanup_expired() {
        let mut manager = ToastManager::new();
        manager.info("Test");

        // 模拟过期
        manager.toasts[0].created_at = std::time::Instant::now() - Duration::from_secs(10);

        manager.cleanup();

        // 应该标记为正在关闭
        assert!(manager.toasts[0].is_closing);
    }
}
