//! TUI 主题系统
//!
//! 提供统一的颜色主题配置，覆盖所有 UI 组件。

use ratatui::style::{Color, Modifier, Style};

/// TUI 主题颜色配置
///
/// 为所有 UI 组件提供统一的颜色主题。
/// 遵循"平静控制台"设计理念：深色背景 + 冷色调高亮。
#[derive(Debug, Clone)]
pub struct TuiTheme {
    // ──────────────────── 基础颜色 ────────────────────
    /// 背景颜色
    pub bg: Color,
    /// 前景颜色（默认文字）
    pub fg: Color,
    /// 次要前景颜色
    pub fg_secondary: Color,

    // ──────────────────── 边框与分隔 ────────────────────
    /// 边框颜色
    pub border_fg: Color,
    /// 活跃边框颜色
    pub border_active_fg: Color,
    /// 分隔线颜色
    pub separator_fg: Color,

    // ──────────────────── 标题与标签 ────────────────────
    /// 标题文字颜色
    pub title_fg: Color,
    /// 标签文字颜色
    pub label_fg: Color,
    /// 图标颜色
    pub icon_fg: Color,

    // ──────────────────── 状态颜色 ────────────────────
    /// 成功状态颜色
    pub success_fg: Color,
    /// 警告状态颜色
    pub warning_fg: Color,
    /// 错误状态颜色
    pub error_fg: Color,
    /// 信息状态颜色
    pub info_fg: Color,

    // ──────────────────── 交互状态 ────────────────────
    /// 高亮/选中颜色
    pub highlight_fg: Color,
    /// 高亮背景颜色
    pub highlight_bg: Color,
    /// 高亮文字颜色（用于高亮背景上的文字，如选中项）
    pub highlight_text_fg: Color,
    /// 焦点颜色
    pub focus_fg: Color,
    /// 禁用颜色
    pub disabled_fg: Color,

    // ──────────────────── 特定组件 ────────────────────
    /// 指示器颜色（▸/▾ 等）
    pub indicator_fg: Color,
    /// 摘要文字颜色
    pub summary_fg: Color,
    /// 链接颜色
    pub link_fg: Color,
    /// 代码颜色
    pub code_fg: Color,

    // ──────────────────── 模式指示 ────────────────────
    /// Normal 模式颜色
    pub mode_normal_fg: Color,
    /// Insert 模式颜色
    pub mode_insert_fg: Color,
    /// Command 模式颜色
    pub mode_command_fg: Color,

    // ──────────────────── 输入区域 ────────────────────
    /// 输入框边框颜色
    pub input_border_fg: Color,
    /// 输入框焦点边框颜色
    pub input_focus_border_fg: Color,
    /// 输入文字颜色
    pub input_fg: Color,
    /// 占位符颜色
    pub input_placeholder_fg: Color,

    // ──────────────────── 状态栏 ────────────────────
    /// 状态栏背景
    pub statusbar_bg: Color,
    /// 状态栏前景
    pub statusbar_fg: Color,
    /// 状态栏高亮
    pub statusbar_highlight_fg: Color,

    // ──────────────────── 消息气泡 ────────────────────
    /// 用户消息颜色
    pub msg_user_fg: Color,
    /// 助手消息颜色
    pub msg_assistant_fg: Color,
    /// 系统消息颜色
    pub msg_system_fg: Color,

    // ──────────────────── 进度与加载 ────────────────────
    /// 旋转器颜色
    pub spinner_fg: Color,
    /// 进度条颜色
    pub progress_fg: Color,
    /// 进度条背景
    pub progress_bg: Color,

    // ──────────────────── 内容区域 ────────────────────
    /// 内容文字颜色（通用内容区域前景）
    pub content_fg: Color,

    // ──────────────────── 浮层与覆盖 ────────────────────
    /// 浮层背景颜色
    pub overlay_bg: Color,
    /// 浮层前景颜色
    pub overlay_fg: Color,
    /// 浮层边框颜色
    pub overlay_border_fg: Color,
    /// 浮层遮罩背景（半透明效果）
    pub overlay_backdrop_bg: Color,
}

impl Default for TuiTheme {
    fn default() -> Self {
        Self::catppuccin_mocha()
    }
}

impl TuiTheme {
    /// 创建暗色主题（默认）
    #[must_use]
    pub fn dark() -> Self {
        Self {
            // 基础颜色
            bg: Color::Black,
            fg: Color::White,
            fg_secondary: Color::DarkGray,

            // 边框与分隔
            border_fg: Color::DarkGray,
            border_active_fg: Color::Cyan,
            separator_fg: Color::DarkGray,

            // 标题与标签
            title_fg: Color::Cyan,
            label_fg: Color::White,
            icon_fg: Color::Yellow,

            // 状态颜色
            success_fg: Color::Green,
            warning_fg: Color::Yellow,
            error_fg: Color::Red,
            info_fg: Color::Blue,

            // 交互状态
            highlight_fg: Color::Cyan,
            highlight_bg: Color::DarkGray,
            highlight_text_fg: Color::Black,
            focus_fg: Color::Cyan,
            disabled_fg: Color::DarkGray,

            // 特定组件
            indicator_fg: Color::Yellow,
            summary_fg: Color::DarkGray,
            link_fg: Color::Blue,
            code_fg: Color::Green,

            // 模式指示
            mode_normal_fg: Color::Cyan,
            mode_insert_fg: Color::Green,
            mode_command_fg: Color::Yellow,

            // 输入区域
            input_border_fg: Color::DarkGray,
            input_focus_border_fg: Color::Cyan,
            input_fg: Color::White,
            input_placeholder_fg: Color::DarkGray,

            // 状态栏
            statusbar_bg: Color::DarkGray,
            statusbar_fg: Color::White,
            statusbar_highlight_fg: Color::Cyan,

            // 消息气泡
            msg_user_fg: Color::Cyan,
            msg_assistant_fg: Color::Green,
            msg_system_fg: Color::Yellow,

            // 进度与加载
            spinner_fg: Color::Cyan,
            progress_fg: Color::Cyan,
            progress_bg: Color::DarkGray,

            // 内容区域
            content_fg: Color::White,

            // 浮层与覆盖
            overlay_bg: Color::DarkGray,
            overlay_fg: Color::White,
            overlay_border_fg: Color::Cyan,
            overlay_backdrop_bg: Color::Black,
        }
    }

    /// 创建亮色主题
    #[must_use]
    pub fn light() -> Self {
        Self {
            // 基础颜色
            bg: Color::White,
            fg: Color::Black,
            fg_secondary: Color::Gray,

            // 边框与分隔
            border_fg: Color::Gray,
            border_active_fg: Color::Blue,
            separator_fg: Color::Gray,

            // 标题与标签
            title_fg: Color::Blue,
            label_fg: Color::Black,
            icon_fg: Color::Red,

            // 状态颜色
            success_fg: Color::Green,
            warning_fg: Color::Yellow,
            error_fg: Color::Red,
            info_fg: Color::Blue,

            // 交互状态
            highlight_fg: Color::Blue,
            highlight_bg: Color::LightBlue,
            highlight_text_fg: Color::White,
            focus_fg: Color::Blue,
            disabled_fg: Color::Gray,

            // 特定组件
            indicator_fg: Color::Red,
            summary_fg: Color::Gray,
            link_fg: Color::Blue,
            code_fg: Color::Green,

            // 模式指示
            mode_normal_fg: Color::Blue,
            mode_insert_fg: Color::Green,
            mode_command_fg: Color::Red,

            // 输入区域
            input_border_fg: Color::Gray,
            input_focus_border_fg: Color::Blue,
            input_fg: Color::Black,
            input_placeholder_fg: Color::Gray,

            // 状态栏
            statusbar_bg: Color::LightBlue,
            statusbar_fg: Color::Black,
            statusbar_highlight_fg: Color::Blue,

            // 消息气泡
            msg_user_fg: Color::Blue,
            msg_assistant_fg: Color::Green,
            msg_system_fg: Color::Red,

            // 进度与加载
            spinner_fg: Color::Blue,
            progress_fg: Color::Blue,
            progress_bg: Color::LightBlue,

            // 内容区域
            content_fg: Color::Black,

            // 浮层与覆盖
            overlay_bg: Color::White,
            overlay_fg: Color::Black,
            overlay_border_fg: Color::Blue,
            overlay_backdrop_bg: Color::Gray,
        }
    }

    /// 创建高对比度主题（无障碍）
    #[must_use]
    pub fn high_contrast() -> Self {
        Self {
            // 基础颜色
            bg: Color::Black,
            fg: Color::White,
            fg_secondary: Color::Gray,

            // 边框与分隔
            border_fg: Color::White,
            border_active_fg: Color::Cyan,
            separator_fg: Color::White,

            // 标题与标签
            title_fg: Color::Cyan,
            label_fg: Color::White,
            icon_fg: Color::Yellow,

            // 状态颜色
            success_fg: Color::Green,
            warning_fg: Color::Yellow,
            error_fg: Color::Red,
            info_fg: Color::Cyan,

            // 交互状态
            highlight_fg: Color::Cyan,
            highlight_bg: Color::White,
            highlight_text_fg: Color::Black,
            focus_fg: Color::Cyan,
            disabled_fg: Color::Gray,

            // 特定组件
            indicator_fg: Color::Yellow,
            summary_fg: Color::Gray,
            link_fg: Color::Cyan,
            code_fg: Color::Green,

            // 模式指示
            mode_normal_fg: Color::Cyan,
            mode_insert_fg: Color::Green,
            mode_command_fg: Color::Yellow,

            // 输入区域
            input_border_fg: Color::White,
            input_focus_border_fg: Color::Cyan,
            input_fg: Color::White,
            input_placeholder_fg: Color::Gray,

            // 状态栏
            statusbar_bg: Color::White,
            statusbar_fg: Color::Black,
            statusbar_highlight_fg: Color::Cyan,

            // 消息气泡
            msg_user_fg: Color::Cyan,
            msg_assistant_fg: Color::Green,
            msg_system_fg: Color::Yellow,

            // 进度与加载
            spinner_fg: Color::Cyan,
            progress_fg: Color::Cyan,
            progress_bg: Color::White,

            // 内容区域
            content_fg: Color::White,

            // 浮层与覆盖
            overlay_bg: Color::White,
            overlay_fg: Color::Black,
            overlay_border_fg: Color::Cyan,
            overlay_backdrop_bg: Color::Gray,
        }
    }

    /// 创建 Tokyo Night 主题
    #[must_use]
    pub fn tokyo_night() -> Self {
        Self {
            // 基础颜色 (Tokyo Night 色板)
            bg: Color::Rgb(26, 27, 38),            // #1a1b26
            fg: Color::Rgb(192, 202, 245),         // #c0caf5
            fg_secondary: Color::Rgb(86, 95, 137), // #565f89

            // 边框与分隔
            border_fg: Color::Rgb(59, 66, 97),           // #3b4261
            border_active_fg: Color::Rgb(125, 133, 184), // #7d85b8
            separator_fg: Color::Rgb(59, 66, 97),        // #3b4261

            // 标题与标签
            title_fg: Color::Rgb(125, 133, 184), // #7d85b8
            label_fg: Color::Rgb(192, 202, 245), // #c0caf5
            icon_fg: Color::Rgb(224, 175, 104),  // #e0af68

            // 状态颜色
            success_fg: Color::Rgb(158, 206, 106), // #9ece6a
            warning_fg: Color::Rgb(224, 175, 104), // #e0af68
            error_fg: Color::Rgb(247, 118, 142),   // #f7768e
            info_fg: Color::Rgb(125, 133, 184),    // #7d85b8

            // 交互状态
            highlight_fg: Color::Rgb(125, 133, 184), // #7d85b8
            highlight_bg: Color::Rgb(41, 46, 66),    // #292e42
            highlight_text_fg: Color::Black,
            focus_fg: Color::Rgb(125, 133, 184), // #7d85b8
            disabled_fg: Color::Rgb(59, 66, 97), // #3b4261

            // 特定组件
            indicator_fg: Color::Rgb(224, 175, 104), // #e0af68
            summary_fg: Color::Rgb(86, 95, 137),     // #565f89
            link_fg: Color::Rgb(122, 162, 247),      // #7aa2f7
            code_fg: Color::Rgb(158, 206, 106),      // #9ece6a

            // 模式指示
            mode_normal_fg: Color::Rgb(122, 162, 247), // #7aa2f7
            mode_insert_fg: Color::Rgb(158, 206, 106), // #9ece6a
            mode_command_fg: Color::Rgb(224, 175, 104), // #e0af68

            // 输入区域
            input_border_fg: Color::Rgb(59, 66, 97), // #3b4261
            input_focus_border_fg: Color::Rgb(122, 162, 247), // #7aa2f7
            input_fg: Color::Rgb(192, 202, 245),     // #c0caf5
            input_placeholder_fg: Color::Rgb(59, 66, 97), // #3b4261

            // 状态栏
            statusbar_bg: Color::Rgb(33, 37, 53),    // #212535
            statusbar_fg: Color::Rgb(192, 202, 245), // #c0caf5
            statusbar_highlight_fg: Color::Rgb(122, 162, 247), // #7aa2f7

            // 消息气泡
            msg_user_fg: Color::Rgb(122, 162, 247), // #7aa2f7
            msg_assistant_fg: Color::Rgb(158, 206, 106), // #9ece6a
            msg_system_fg: Color::Rgb(224, 175, 104), // #e0af68

            // 进度与加载
            spinner_fg: Color::Rgb(122, 162, 247),  // #7aa2f7
            progress_fg: Color::Rgb(122, 162, 247), // #7aa2f7
            progress_bg: Color::Rgb(41, 46, 66),    // #292e42

            // 内容区域
            content_fg: Color::Rgb(192, 202, 245), // #c0caf5

            // 浮层与覆盖
            overlay_bg: Color::Rgb(41, 46, 66),    // #292e42
            overlay_fg: Color::Rgb(192, 202, 245), // #c0caf5
            overlay_border_fg: Color::Rgb(125, 133, 184), // #7d85b8
            overlay_backdrop_bg: Color::Rgb(26, 27, 38), // #1a1b26
        }
    }

    /// 创建 Dracula 主题
    #[must_use]
    pub fn dracula() -> Self {
        Self {
            // 基础颜色 (Dracula 色板)
            bg: Color::Rgb(40, 42, 54),             // #282a36
            fg: Color::Rgb(248, 248, 242),          // #f8f8f2
            fg_secondary: Color::Rgb(98, 114, 164), // #6272a4

            // 边框与分隔
            border_fg: Color::Rgb(68, 71, 90),           // #44475a
            border_active_fg: Color::Rgb(189, 147, 249), // #bd93f9
            separator_fg: Color::Rgb(68, 71, 90),        // #44475a

            // 标题与标签
            title_fg: Color::Rgb(189, 147, 249), // #bd93f9
            label_fg: Color::Rgb(248, 248, 242), // #f8f8f2
            icon_fg: Color::Rgb(241, 250, 140),  // #f1fa8c

            // 状态颜色
            success_fg: Color::Rgb(80, 250, 123),  // #50fa7b
            warning_fg: Color::Rgb(241, 250, 140), // #f1fa8c
            error_fg: Color::Rgb(255, 85, 85),     // #ff5555
            info_fg: Color::Rgb(139, 233, 253),    // #8be9fd

            // 交互状态
            highlight_fg: Color::Rgb(189, 147, 249), // #bd93f9
            highlight_bg: Color::Rgb(68, 71, 90),    // #44475a
            highlight_text_fg: Color::Black,
            focus_fg: Color::Rgb(189, 147, 249),   // #bd93f9
            disabled_fg: Color::Rgb(98, 114, 164), // #6272a4

            // 特定组件
            indicator_fg: Color::Rgb(241, 250, 140), // #f1fa8c
            summary_fg: Color::Rgb(98, 114, 164),    // #6272a4
            link_fg: Color::Rgb(139, 233, 253),      // #8be9fd
            code_fg: Color::Rgb(80, 250, 123),       // #50fa7b

            // 模式指示
            mode_normal_fg: Color::Rgb(139, 233, 253), // #8be9fd
            mode_insert_fg: Color::Rgb(80, 250, 123),  // #50fa7b
            mode_command_fg: Color::Rgb(241, 250, 140), // #f1fa8c

            // 输入区域
            input_border_fg: Color::Rgb(68, 71, 90), // #44475a
            input_focus_border_fg: Color::Rgb(189, 147, 249), // #bd93f9
            input_fg: Color::Rgb(248, 248, 242),     // #f8f8f2
            input_placeholder_fg: Color::Rgb(98, 114, 164), // #6272a4

            // 状态栏
            statusbar_bg: Color::Rgb(33, 34, 44),    // #21222c
            statusbar_fg: Color::Rgb(248, 248, 242), // #f8f8f2
            statusbar_highlight_fg: Color::Rgb(189, 147, 249), // #bd93f9

            // 消息气泡
            msg_user_fg: Color::Rgb(139, 233, 253), // #8be9fd
            msg_assistant_fg: Color::Rgb(80, 250, 123), // #50fa7b
            msg_system_fg: Color::Rgb(241, 250, 140), // #f1fa8c

            // 进度与加载
            spinner_fg: Color::Rgb(189, 147, 249),  // #bd93f9
            progress_fg: Color::Rgb(189, 147, 249), // #bd93f9
            progress_bg: Color::Rgb(68, 71, 90),    // #44475a

            // 内容区域
            content_fg: Color::Rgb(248, 248, 242), // #f8f8f2

            // 浮层与覆盖
            overlay_bg: Color::Rgb(68, 71, 90),    // #44475a
            overlay_fg: Color::Rgb(248, 248, 242), // #f8f8f2
            overlay_border_fg: Color::Rgb(189, 147, 249), // #bd93f9
            overlay_backdrop_bg: Color::Rgb(40, 42, 54), // #282a36
        }
    }

    /// 创建 Catppuccin Mocha 主题（最受欢迎的现代终端配色）
    ///
    /// 色板来源: <https://github.com/catppuccin/catppuccin>
    #[must_use]
    pub fn catppuccin_mocha() -> Self {
        Self {
            // 基础颜色 (Catppuccin Mocha)
            bg: Color::Rgb(30, 30, 46),              // #1e1e2e Base
            fg: Color::Rgb(205, 214, 244),           // #cdd6f4 Text
            fg_secondary: Color::Rgb(108, 112, 134), // #6c7086 Overlay0

            // 边框与分隔
            border_fg: Color::Rgb(69, 71, 90), // #45475a Surface0
            border_active_fg: Color::Rgb(137, 180, 250), // #89b4fa Blue
            separator_fg: Color::Rgb(69, 71, 90), // #45475a

            // 标题与标签
            title_fg: Color::Rgb(137, 180, 250), // #89b4fa Blue
            label_fg: Color::Rgb(205, 214, 244), // #cdd6f4 Text
            icon_fg: Color::Rgb(249, 226, 175),  // #f9e2af Yellow

            // 状态颜色
            success_fg: Color::Rgb(166, 227, 161), // #a6e3a1 Green
            warning_fg: Color::Rgb(249, 226, 175), // #f9e2af Yellow
            error_fg: Color::Rgb(243, 139, 168),   // #f38ba8 Red
            info_fg: Color::Rgb(137, 180, 250),    // #89b4fa Blue

            // 交互状态
            highlight_fg: Color::Rgb(137, 180, 250), // #89b4fa Blue
            highlight_bg: Color::Rgb(49, 50, 68),    // #313244 Surface1
            highlight_text_fg: Color::Black,
            focus_fg: Color::Rgb(137, 180, 250), // #89b4fa Blue
            disabled_fg: Color::Rgb(108, 112, 134), // #6c7086 Overlay0

            // 特定组件
            indicator_fg: Color::Rgb(249, 226, 175), // #f9e2af Yellow
            summary_fg: Color::Rgb(108, 112, 134),   // #6c7086 Overlay0
            link_fg: Color::Rgb(137, 180, 250),      // #89b4fa Blue
            code_fg: Color::Rgb(166, 227, 161),      // #a6e3a1 Green

            // 模式指示
            mode_normal_fg: Color::Rgb(137, 180, 250), // #89b4fa Blue
            mode_insert_fg: Color::Rgb(166, 227, 161), // #a6e3a1 Green
            mode_command_fg: Color::Rgb(249, 226, 175), // #f9e2af Yellow

            // 输入区域
            input_border_fg: Color::Rgb(69, 71, 90), // #45475a Surface0
            input_focus_border_fg: Color::Rgb(137, 180, 250), // #89b4fa Blue
            input_fg: Color::Rgb(205, 214, 244),     // #cdd6f4 Text
            input_placeholder_fg: Color::Rgb(108, 112, 134), // #6c7086 Overlay0

            // 状态栏
            statusbar_bg: Color::Rgb(49, 50, 68), // #313244 Surface1
            statusbar_fg: Color::Rgb(205, 214, 244), // #cdd6f4 Text
            statusbar_highlight_fg: Color::Rgb(137, 180, 250), // #89b4fa Blue

            // 消息气泡
            msg_user_fg: Color::Rgb(137, 180, 250), // #89b4fa Blue
            msg_assistant_fg: Color::Rgb(166, 227, 161), // #a6e3a1 Green
            msg_system_fg: Color::Rgb(249, 226, 175), // #f9e2af Yellow

            // 进度与加载
            spinner_fg: Color::Rgb(137, 180, 250), // #89b4fa Blue
            progress_fg: Color::Rgb(137, 180, 250), // #89b4fa Blue
            progress_bg: Color::Rgb(49, 50, 68),   // #313244 Surface1

            // 内容区域
            content_fg: Color::Rgb(205, 214, 244), // #cdd6f4 Text

            // 浮层与覆盖
            overlay_bg: Color::Rgb(49, 50, 68), // #313244 Surface1
            overlay_fg: Color::Rgb(205, 214, 244), // #cdd6f4 Text
            overlay_border_fg: Color::Rgb(137, 180, 250), // #89b4fa Blue
            overlay_backdrop_bg: Color::Rgb(30, 30, 46), // #1e1e2e Base
        }
    }

    // ══════════════════════════════════════════════════════════════════════════
    // Unified Selection & Focus Styles
    // Inspired by lazygit, k9s, opencode
    // ══════════════════════════════════════════════════════════════════════════

    /// Selected list item style (full-row highlight, like lazygit)
    /// Use on the entire `ListItem` or `Line` for consistent selection.
    #[must_use]
    pub fn selected_item_style(&self) -> Style {
        Style::default()
            .fg(self.highlight_text_fg)
            .bg(self.highlight_bg)
            .add_modifier(Modifier::BOLD)
    }

    /// Unselected list item style (normal text, slightly dimmed for contrast)
    #[must_use]
    pub fn item_style(&self) -> Style {
        Style::default().fg(self.fg)
    }

    /// Selection indicator symbol (like k9s/lazygit left arrow)
    #[must_use]
    pub fn selected_indicator(&self) -> &'static str {
        "\u{25b8} " // ▸ (right-pointing small triangle)
    }

    /// Inactive/no-selection indicator (same width for alignment)
    #[must_use]
    pub fn unselected_indicator(&self) -> &'static str {
        "  "
    }

    /// Active panel focus indicator style (left border accent)
    #[must_use]
    pub fn active_panel_border(&self) -> Style {
        Style::default().fg(self.highlight_fg)
    }

    /// Inactive panel border style (dimmed)
    #[must_use]
    pub fn inactive_panel_border(&self) -> Style {
        Style::default().fg(self.disabled_fg)
    }

    /// Active panel title style (bright, bold)
    #[must_use]
    pub fn active_panel_title(&self) -> Style {
        Style::default()
            .fg(self.highlight_fg)
            .add_modifier(Modifier::BOLD)
    }

    /// Inactive panel title style (dimmed)
    #[must_use]
    pub fn inactive_panel_title(&self) -> Style {
        Style::default().fg(self.disabled_fg)
    }

    /// Selected key in help/shortcut list
    #[must_use]
    pub fn selected_key_style(&self) -> Style {
        Style::default()
            .fg(self.highlight_text_fg)
            .bg(self.highlight_fg)
            .add_modifier(Modifier::BOLD)
    }

    /// Unselected key in help/shortcut list
    #[must_use]
    pub fn key_style(&self) -> Style {
        Style::default()
            .fg(self.success_fg)
            .add_modifier(Modifier::BOLD)
    }

    /// Focused input field border
    #[must_use]
    pub fn input_focused_border(&self) -> Style {
        Style::default().fg(self.highlight_fg)
    }

    /// Unfocused input field border
    #[must_use]
    pub fn input_unfocused_border(&self) -> Style {
        Style::default().fg(self.disabled_fg)
    }

    /// Spinner/progress indicator style
    #[must_use]
    pub fn spinner_style(&self) -> Style {
        Style::default()
            .fg(self.spinner_fg)
            .add_modifier(Modifier::BOLD)
    }

    /// Dimmed text for secondary information
    #[must_use]
    pub fn dim_style(&self) -> Style {
        Style::default().fg(self.fg_secondary)
    }
}

/// 主题名称
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeName {
    /// 暗色主题（默认）
    Dark,
    /// 亮色主题
    Light,
    /// 高对比度主题
    HighContrast,
    /// Tokyo Night 主题
    TokyoNight,
    /// Dracula 主题
    Dracula,
    /// Catppuccin Mocha 主题
    CatppuccinMocha,
}

impl ThemeName {
    /// 获取所有可用主题
    #[must_use]
    pub fn all() -> &'static [ThemeName] {
        &[
            ThemeName::Dark,
            ThemeName::Light,
            ThemeName::HighContrast,
            ThemeName::TokyoNight,
            ThemeName::Dracula,
            ThemeName::CatppuccinMocha,
        ]
    }

    /// 获取主题名称
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            ThemeName::Dark => "Dark",
            ThemeName::Light => "Light",
            ThemeName::HighContrast => "High Contrast",
            ThemeName::TokyoNight => "Tokyo Night",
            ThemeName::Dracula => "Dracula",
            ThemeName::CatppuccinMocha => "Catppuccin Mocha",
        }
    }

    /// 获取主题实例
    #[must_use]
    pub fn theme(&self) -> TuiTheme {
        match self {
            ThemeName::Dark => TuiTheme::dark(),
            ThemeName::Light => TuiTheme::light(),
            ThemeName::HighContrast => TuiTheme::high_contrast(),
            ThemeName::TokyoNight => TuiTheme::tokyo_night(),
            ThemeName::Dracula => TuiTheme::dracula(),
            ThemeName::CatppuccinMocha => TuiTheme::catppuccin_mocha(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_theme_is_dark() {
        let theme = TuiTheme::default();
        let catppuccin = TuiTheme::catppuccin_mocha();
        assert_eq!(theme.bg, catppuccin.bg);
        assert_eq!(theme.fg, catppuccin.fg);
    }

    #[test]
    fn test_all_themes_created() {
        let themes = [
            TuiTheme::dark(),
            TuiTheme::light(),
            TuiTheme::high_contrast(),
            TuiTheme::tokyo_night(),
            TuiTheme::dracula(),
            TuiTheme::catppuccin_mocha(),
        ];
        assert_eq!(themes.len(), 6);
    }

    #[test]
    fn test_theme_name_all() {
        let names = ThemeName::all();
        assert_eq!(names.len(), 6);
    }

    #[test]
    fn test_theme_name_to_theme() {
        for name in ThemeName::all() {
            let theme = name.theme();
            // 确保每个主题都能创建
            assert_ne!(theme.bg, Color::Reset);
        }
    }

    #[test]
    fn test_theme_colors_are_distinct() {
        // 验证主题颜色是不同的
        let dark = TuiTheme::dark();
        assert_ne!(dark.bg, dark.fg);
        assert_ne!(dark.success_fg, dark.error_fg);
        assert_ne!(dark.warning_fg, dark.info_fg);
    }

    #[test]
    fn test_theme_name_display() {
        // 验证主题名称显示
        assert_eq!(ThemeName::Dark.name(), "Dark");
        assert_eq!(ThemeName::Light.name(), "Light");
        assert_eq!(ThemeName::HighContrast.name(), "High Contrast");
        assert_eq!(ThemeName::TokyoNight.name(), "Tokyo Night");
        assert_eq!(ThemeName::Dracula.name(), "Dracula");
    }

    #[test]
    fn test_theme_clone() {
        // 验证主题可以克隆
        let dark = TuiTheme::dark();
        let cloned = dark.clone();
        assert_eq!(dark.bg, cloned.bg);
        assert_eq!(dark.fg, cloned.fg);
    }

    #[test]
    fn test_theme_debug() {
        // 验证主题可以调试输出
        let dark = TuiTheme::dark();
        let debug_str = format!("{:?}", dark);
        assert!(!debug_str.is_empty());
    }

    #[test]
    fn test_theme_consistency() {
        // 验证所有主题的一致性
        for name in ThemeName::all() {
            let theme = name.theme();

            // 所有主题都应该有非 Reset 的背景色
            assert_ne!(theme.bg, Color::Reset, "Theme {:?} has Reset bg", name);

            // 所有主题都应该有非 Reset 的前景色
            assert_ne!(theme.fg, Color::Reset, "Theme {:?} has Reset fg", name);

            // 状态颜色应该不同
            assert_ne!(
                theme.success_fg, theme.error_fg,
                "Theme {:?} has same success and error colors",
                name
            );
        }
    }

    #[test]
    fn test_theme_boundary_colors() {
        // 测试边界颜色值
        let dark = TuiTheme::dark();

        // 验证颜色不是 Reset（除非设计如此）
        assert_ne!(dark.bg, Color::Reset);
        assert_ne!(dark.fg, Color::Reset);

        // 验证颜色不是 White（除非设计如此）
        assert_ne!(dark.bg, Color::White);
    }

    #[test]
    fn test_theme_rgb_colors() {
        // 测试 RGB 颜色值
        let tokyo = TuiTheme::tokyo_night();

        // Tokyo Night 主题应该使用 RGB 颜色
        assert!(matches!(tokyo.bg, Color::Rgb(_, _, _)));
        assert!(matches!(tokyo.fg, Color::Rgb(_, _, _)));
    }

    #[test]
    fn test_theme_all_fields() {
        // 验证所有主题字段都已设置
        let dark = TuiTheme::dark();

        // 基础颜色
        assert_ne!(dark.bg, Color::Reset);
        assert_ne!(dark.fg, Color::Reset);
        assert_ne!(dark.fg_secondary, Color::Reset);

        // 边框与分隔
        assert_ne!(dark.border_fg, Color::Reset);
        assert_ne!(dark.border_active_fg, Color::Reset);
        assert_ne!(dark.separator_fg, Color::Reset);

        // 标题与标签
        assert_ne!(dark.title_fg, Color::Reset);
        assert_ne!(dark.label_fg, Color::Reset);
        assert_ne!(dark.icon_fg, Color::Reset);

        // 状态颜色
        assert_ne!(dark.success_fg, Color::Reset);
        assert_ne!(dark.warning_fg, Color::Reset);
        assert_ne!(dark.error_fg, Color::Reset);
        assert_ne!(dark.info_fg, Color::Reset);

        // 交互状态
        assert_ne!(dark.highlight_fg, Color::Reset);
        assert_ne!(dark.highlight_bg, Color::Reset);
        assert_ne!(dark.focus_fg, Color::Reset);
        assert_ne!(dark.disabled_fg, Color::Reset);

        // 特定组件
        assert_ne!(dark.indicator_fg, Color::Reset);
        assert_ne!(dark.summary_fg, Color::Reset);
        assert_ne!(dark.link_fg, Color::Reset);
        assert_ne!(dark.code_fg, Color::Reset);

        // 模式指示
        assert_ne!(dark.mode_normal_fg, Color::Reset);
        assert_ne!(dark.mode_insert_fg, Color::Reset);
        assert_ne!(dark.mode_command_fg, Color::Reset);

        // 输入区域
        assert_ne!(dark.input_border_fg, Color::Reset);
        assert_ne!(dark.input_focus_border_fg, Color::Reset);
        assert_ne!(dark.input_fg, Color::Reset);
        assert_ne!(dark.input_placeholder_fg, Color::Reset);

        // 状态栏
        assert_ne!(dark.statusbar_bg, Color::Reset);
        assert_ne!(dark.statusbar_fg, Color::Reset);
        assert_ne!(dark.statusbar_highlight_fg, Color::Reset);

        // 消息气泡
        assert_ne!(dark.msg_user_fg, Color::Reset);
        assert_ne!(dark.msg_assistant_fg, Color::Reset);
        assert_ne!(dark.msg_system_fg, Color::Reset);

        // 进度与加载
        assert_ne!(dark.spinner_fg, Color::Reset);
        assert_ne!(dark.progress_fg, Color::Reset);
        assert_ne!(dark.progress_bg, Color::Reset);

        // 内容区域
        assert_ne!(dark.content_fg, Color::Reset);
    }

    /// 计算相对亮度 (WCAG 2.0)
    fn relative_luminance(r: f64, g: f64, b: f64) -> f64 {
        let r = if r <= 0.03928 {
            r / 12.92
        } else {
            ((r + 0.055) / 1.055).powf(2.4)
        };
        let g = if g <= 0.03928 {
            g / 12.92
        } else {
            ((g + 0.055) / 1.055).powf(2.4)
        };
        let b = if b <= 0.03928 {
            b / 12.92
        } else {
            ((b + 0.055) / 1.055).powf(2.4)
        };
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    /// 从 Color 计算相对亮度的便捷函数
    fn color_luminance(color: Color) -> f64 {
        let (r, g, b) = color_to_rgb(color);
        relative_luminance(r, g, b)
    }

    /// 计算对比度 (WCAG 2.0)
    fn contrast_ratio(l1: f64, l2: f64) -> f64 {
        let lighter = l1.max(l2);
        let darker = l1.min(l2);
        (lighter + 0.05) / (darker + 0.05)
    }

    /// 从 Color 提取 RGB 值
    fn color_to_rgb(color: Color) -> (f64, f64, f64) {
        match color {
            Color::Rgb(r, g, b) => (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0),
            Color::Black => (0.0, 0.0, 0.0),
            Color::White => (1.0, 1.0, 1.0),
            Color::Red => (1.0, 0.0, 0.0),
            Color::Green => (0.0, 1.0, 0.0),
            Color::Blue => (0.0, 0.0, 1.0),
            Color::Yellow => (1.0, 1.0, 0.0),
            Color::Cyan => (0.0, 1.0, 1.0),
            Color::Magenta => (1.0, 0.0, 1.0),
            _ => (0.5, 0.5, 0.5), // 默认灰色
        }
    }

    #[test]
    fn test_high_contrast_theme_wcag_aa() {
        let theme = TuiTheme::high_contrast();

        // WCAG AA 要求：普通文本对比度 >= 4.5:1
        let bg_lum = color_luminance(theme.bg);
        let fg_lum = color_luminance(theme.fg);
        let contrast = contrast_ratio(bg_lum, fg_lum);

        assert!(
            contrast >= 4.5,
            "High contrast theme bg/fg contrast ratio {:.1}:1 < 4.5:1 WCAG AA requirement",
            contrast
        );
    }

    #[test]
    fn test_dark_theme_wcag_aa() {
        let theme = TuiTheme::dark();

        let bg_lum = color_luminance(theme.bg);
        let fg_lum = color_luminance(theme.fg);
        let contrast = contrast_ratio(bg_lum, fg_lum);

        assert!(
            contrast >= 4.5,
            "Dark theme bg/fg contrast ratio {:.1}:1 < 4.5:1 WCAG AA requirement",
            contrast
        );
    }

    #[test]
    fn test_tokyo_night_theme_wcag_aa() {
        let theme = TuiTheme::tokyo_night();

        let bg_lum = color_luminance(theme.bg);
        let fg_lum = color_luminance(theme.fg);
        let contrast = contrast_ratio(bg_lum, fg_lum);

        assert!(
            contrast >= 4.5,
            "Tokyo Night theme bg/fg contrast ratio {:.1}:1 < 4.5:1 WCAG AA requirement",
            contrast
        );
    }

    #[test]
    fn test_dracula_theme_wcag_aa() {
        let theme = TuiTheme::dracula();

        let bg_lum = color_luminance(theme.bg);
        let fg_lum = color_luminance(theme.fg);
        let contrast = contrast_ratio(bg_lum, fg_lum);

        assert!(
            contrast >= 4.5,
            "Dracula theme bg/fg contrast ratio {:.1}:1 < 4.5:1 WCAG AA requirement",
            contrast
        );
    }

    #[test]
    fn test_all_themes_have_overlay_colors() {
        // 验证所有主题都有浮层颜色
        let themes = [
            TuiTheme::dark(),
            TuiTheme::light(),
            TuiTheme::high_contrast(),
            TuiTheme::tokyo_night(),
            TuiTheme::dracula(),
        ];

        for theme in &themes {
            assert_ne!(theme.overlay_bg, Color::Reset, "overlay_bg not set");
            assert_ne!(theme.overlay_fg, Color::Reset, "overlay_fg not set");
            assert_ne!(
                theme.overlay_border_fg,
                Color::Reset,
                "overlay_border_fg not set"
            );
            assert_ne!(
                theme.overlay_backdrop_bg,
                Color::Reset,
                "overlay_backdrop_bg not set"
            );
        }
    }
}
