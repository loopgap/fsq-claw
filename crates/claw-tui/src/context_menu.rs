#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]
//! Context menu system (right-click / key-triggered)
//!
//! Provides a floating context menu with keyboard and mouse navigation,
//! inspired by VS Code, lazygit, and k9s context menus.

use crate::theme::TuiTheme;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Padding};

/// A single context menu item
#[derive(Debug, Clone)]
pub struct MenuItem {
    /// Display label
    pub label: String,
    /// Optional shortcut hint (e.g., "Ctrl+P")
    pub shortcut: Option<String>,
    /// Associated action ID
    pub action: MenuAction,
    /// Whether this item is a separator
    pub is_separator: bool,
    /// Whether this item is disabled
    pub disabled: bool,
}

impl MenuItem {
    /// Create a normal menu item
    pub fn item(label: impl Into<String>, action: MenuAction) -> Self {
        Self {
            label: label.into(),
            shortcut: None,
            action,
            is_separator: false,
            disabled: false,
        }
    }

    /// Create a menu item with shortcut
    pub fn with_shortcut(
        label: impl Into<String>,
        shortcut: impl Into<String>,
        action: MenuAction,
    ) -> Self {
        Self {
            label: label.into(),
            shortcut: Some(shortcut.into()),
            action,
            is_separator: false,
            disabled: false,
        }
    }

    /// Create a separator line
    #[must_use]
    pub fn separator() -> Self {
        Self {
            label: String::new(),
            shortcut: None,
            action: MenuAction::None,
            is_separator: true,
            disabled: false,
        }
    }

    /// Mark as disabled
    #[must_use]
    pub fn disabled(mut self) -> Self {
        self.disabled = true;
        self
    }
}

/// Actions that can be triggered from the context menu
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuAction {
    None,
    /// Switch to a panel
    SwitchPanel(crate::layout::Panel),
    /// Toggle sidebar
    ToggleSidebar,
    /// Cycle split mode
    CycleSplitMode,
    /// Swap split panels
    SwapSplitPanels,
    /// Open command palette
    OpenCommandPalette,
    /// Open help
    OpenHelp,
    /// Clear chat
    ClearChat,
    /// Copy to clipboard
    Copy,
    /// Paste from clipboard
    Paste,
    /// Select all
    SelectAll,
    /// Quit
    Quit,
    /// Custom action with string ID
    Custom(String),
}

/// Context menu position
#[derive(Debug, Clone)]
pub struct MenuPosition {
    pub x: u16,
    pub y: u16,
}

/// Context menu state
#[derive(Debug, Clone)]
pub struct ContextMenu {
    /// Whether the menu is visible
    pub visible: bool,
    /// Menu items
    pub items: Vec<MenuItem>,
    /// Currently selected index
    pub selected: usize,
    /// Position on screen
    pub position: MenuPosition,
    /// Menu title
    pub title: String,
}

impl ContextMenu {
    /// Create a new context menu
    #[must_use]
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            visible: false,
            items: Vec::new(),
            selected: 0,
            position: MenuPosition { x: 0, y: 0 },
            title: title.into(),
        }
    }

    /// Open the menu at a specific position
    pub fn open_at(&mut self, x: u16, y: u16) {
        self.visible = true;
        self.position = MenuPosition { x, y };
        self.selected = 0;
        // Skip to first non-separator
        self.normalize_selection();
    }

    /// Open the menu centered in the given area
    pub fn open_centered(&mut self, area: Rect) {
        let menu_width = self.calculate_width();
        let menu_height = self.calculate_height();
        let x = area.x + (area.width.saturating_sub(menu_width)) / 2;
        let y = area.y + (area.height.saturating_sub(menu_height)) / 3;
        self.open_at(x, y);
    }

    /// Close the menu
    pub fn close(&mut self) {
        self.visible = false;
    }

    /// Add an item
    pub fn push(&mut self, item: MenuItem) {
        self.items.push(item);
    }

    /// Add multiple items
    pub fn extend(&mut self, items: impl IntoIterator<Item = MenuItem>) {
        self.items.extend(items);
    }

    /// Move selection up
    pub fn select_prev(&mut self) {
        if self.items.is_empty() {
            return;
        }
        loop {
            self.selected = self.selected.saturating_sub(1);
            if self.selected == 0 || !self.items[self.selected].is_separator {
                break;
            }
        }
    }

    /// Move selection down
    pub fn select_next(&mut self) {
        if self.items.is_empty() {
            return;
        }
        let max = self.items.len() - 1;
        loop {
            if self.selected < max {
                self.selected += 1;
            } else {
                break;
            }
            if !self.items[self.selected].is_separator {
                break;
            }
        }
    }

    /// Get the currently selected item's action
    #[must_use]
    pub fn selected_action(&self) -> Option<&MenuAction> {
        self.items.get(self.selected).map(|item| &item.action)
    }

    /// Execute the selected action and close the menu
    pub fn execute_selected(&mut self) -> Option<MenuAction> {
        if let Some(item) = self.items.get(self.selected) {
            if item.disabled {
                return None;
            }
            let action = item.action.clone();
            self.close();
            Some(action)
        } else {
            None
        }
    }

    /// Calculate the width of the menu
    fn calculate_width(&self) -> u16 {
        let label_max = self
            .items
            .iter()
            .map(|item| {
                let shortcut_len = item.shortcut.as_ref().map_or(0, |s| s.len() + 3);
                item.label.len() + shortcut_len
            })
            .max()
            .unwrap_or(20);
        // Padding + borders + extra space
        (label_max as u16 + 10).min(60)
    }

    /// Calculate the height of the menu
    fn calculate_height(&self) -> u16 {
        self.items.len() as u16 + 3 // items + title + borders
    }

    /// Skip to first non-separator item
    fn normalize_selection(&mut self) {
        while self.selected < self.items.len() && self.items[self.selected].is_separator {
            self.selected += 1;
        }
    }

    /// Render the context menu
    pub fn render(&self, frame: &mut Frame, theme: &TuiTheme, area: Rect) {
        if !self.visible {
            return;
        }

        let menu_width = self.calculate_width();
        let menu_height = self.calculate_height().min(area.height.saturating_sub(2));

        // Clamp position to area
        let x = self
            .position
            .x
            .min(area.x + area.width.saturating_sub(menu_width));
        let y = self
            .position
            .y
            .min(area.y + area.height.saturating_sub(menu_height));

        let menu_area = Rect::new(x, y, menu_width, menu_height);

        // Clear background
        frame.render_widget(Clear, menu_area);

        // Build items
        let items: Vec<ListItem> = self
            .items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                if item.is_separator {
                    return ListItem::new(Line::from(Span::styled(
                        "\u{2500}".repeat(menu_width as usize - 2),
                        Style::default().fg(theme.separator_fg),
                    )));
                }

                let is_selected = i == self.selected;
                let is_disabled = item.disabled;

                let label_style = if is_disabled {
                    Style::default().fg(theme.disabled_fg)
                } else if is_selected {
                    Style::default()
                        .fg(theme.highlight_text_fg)
                        .bg(theme.highlight_fg)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.fg)
                };

                let prefix = if is_selected { "\u{25b6} " } else { "  " };
                let mut spans = vec![
                    Span::styled(prefix, label_style),
                    Span::styled(item.label.clone(), label_style),
                ];

                // Right-align shortcut
                if let Some(ref shortcut) = item.shortcut {
                    let padding = (menu_width as usize)
                        .saturating_sub(prefix.len())
                        .saturating_sub(item.label.len())
                        .saturating_sub(shortcut.len())
                        .saturating_sub(3);
                    let shortcut_style = if is_selected {
                        Style::default()
                            .fg(theme.highlight_text_fg)
                            .bg(theme.highlight_fg)
                    } else {
                        Style::default().fg(theme.fg_secondary)
                    };
                    spans.push(Span::raw(" ".repeat(padding)));
                    spans.push(Span::styled(format!("{shortcut} "), shortcut_style));
                }

                // Fill background for selected item
                if is_selected {
                    let used: usize = spans.iter().map(ratatui::prelude::Span::width).sum();
                    let fill = (menu_width as usize).saturating_sub(used).saturating_sub(1);
                    spans.push(Span::styled(
                        " ".repeat(fill),
                        Style::default().bg(theme.highlight_fg),
                    ));
                }

                ListItem::new(Line::from(spans))
            })
            .collect();

        let list = List::new(items).block(
            Block::default()
                .title(Span::styled(
                    format!(" {} ", self.title),
                    Style::default()
                        .fg(theme.title_fg)
                        .add_modifier(Modifier::BOLD),
                ))
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme.border_active_fg))
                .style(Style::default().fg(theme.fg).bg(theme.overlay_bg))
                .padding(Padding::horizontal(1)),
        );

        frame.render_widget(list, menu_area);
    }
}

/// Builder for creating context menus quickly
pub struct MenuBuilder {
    menu: ContextMenu,
}

impl MenuBuilder {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            menu: ContextMenu::new(title),
        }
    }

    #[must_use]
    pub fn item(mut self, label: impl Into<String>, action: MenuAction) -> Self {
        self.menu.push(MenuItem::item(label, action));
        self
    }

    #[must_use]
    pub fn shortcut(
        mut self,
        label: impl Into<String>,
        shortcut: impl Into<String>,
        action: MenuAction,
    ) -> Self {
        self.menu
            .push(MenuItem::with_shortcut(label, shortcut, action));
        self
    }

    #[must_use]
    pub fn separator(mut self) -> Self {
        self.menu.push(MenuItem::separator());
        self
    }

    #[must_use]
    pub fn build(self) -> ContextMenu {
        self.menu
    }
}

/// Create a default panel context menu
#[must_use]
pub fn panel_context_menu() -> ContextMenu {
    MenuBuilder::new("Panel Actions")
        .shortcut(
            "Chat",
            "1",
            MenuAction::SwitchPanel(crate::layout::Panel::Chat),
        )
        .shortcut(
            "Tools",
            "2",
            MenuAction::SwitchPanel(crate::layout::Panel::Tools),
        )
        .shortcut(
            "Memory",
            "3",
            MenuAction::SwitchPanel(crate::layout::Panel::Memory),
        )
        .shortcut(
            "Logs",
            "4",
            MenuAction::SwitchPanel(crate::layout::Panel::Logs),
        )
        .shortcut(
            "Files",
            "5",
            MenuAction::SwitchPanel(crate::layout::Panel::Files),
        )
        .separator()
        .shortcut("Toggle Sidebar", "B", MenuAction::ToggleSidebar)
        .shortcut("Split Mode", "S", MenuAction::CycleSplitMode)
        .shortcut("Swap Panels", "X", MenuAction::SwapSplitPanels)
        .separator()
        .shortcut("Command Palette", "Ctrl+P", MenuAction::OpenCommandPalette)
        .shortcut("Help", "?", MenuAction::OpenHelp)
        .separator()
        .shortcut("Clear Chat", "C", MenuAction::ClearChat)
        .shortcut("Quit", "Q", MenuAction::Quit)
        .build()
}

/// Create a chat context menu
#[must_use]
pub fn chat_context_menu() -> ContextMenu {
    MenuBuilder::new("Chat Actions")
        .shortcut("Copy", "Ctrl+C", MenuAction::Copy)
        .shortcut("Paste", "Ctrl+V", MenuAction::Paste)
        .separator()
        .shortcut("Clear Chat", "C", MenuAction::ClearChat)
        .shortcut("Select All", "Ctrl+A", MenuAction::SelectAll)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn test_menu_item_create() {
        let item = MenuItem::item("Test", MenuAction::None);
        assert_eq!(item.label, "Test");
        assert!(!item.is_separator);
        assert!(!item.disabled);
    }

    #[test]
    fn test_menu_item_with_shortcut() {
        let item = MenuItem::with_shortcut("Open", "Ctrl+O", MenuAction::None);
        assert_eq!(item.shortcut, Some("Ctrl+O".to_string()));
    }

    #[test]
    fn test_menu_separator() {
        let item = MenuItem::separator();
        assert!(item.is_separator);
    }

    #[test]
    fn test_context_menu_navigation() {
        let mut menu = ContextMenu::new("Test");
        menu.push(MenuItem::item("A", MenuAction::None));
        menu.push(MenuItem::item("B", MenuAction::None));
        menu.push(MenuItem::separator());
        menu.push(MenuItem::item("C", MenuAction::None));

        menu.open_at(0, 0);
        assert_eq!(menu.selected, 0);

        menu.select_next();
        assert_eq!(menu.selected, 1);

        menu.select_next();
        // Should skip separator
        assert_eq!(menu.selected, 3);
    }

    #[test]
    fn test_context_menu_execute() {
        let mut menu = ContextMenu::new("Test");
        menu.push(MenuItem::item("Quit", MenuAction::Quit));
        menu.open_at(0, 0);

        let action = menu.execute_selected();
        assert_eq!(action, Some(MenuAction::Quit));
        assert!(!menu.visible);
    }

    #[test]
    fn test_context_menu_disabled() {
        let mut menu = ContextMenu::new("Test");
        menu.push(MenuItem::item("Disabled", MenuAction::Quit).disabled());
        menu.open_at(0, 0);

        let action = menu.execute_selected();
        assert_eq!(action, None);
        assert!(menu.visible); // Should not close
    }

    #[test]
    fn test_panel_context_menu() {
        let menu = panel_context_menu();
        assert!(!menu.items.is_empty());
        assert_eq!(menu.title, "Panel Actions");
    }

    #[test]
    fn test_menu_builder() {
        let menu = MenuBuilder::new("Test")
            .item("A", MenuAction::None)
            .separator()
            .shortcut("B", "Ctrl+B", MenuAction::None)
            .build();

        assert_eq!(menu.items.len(), 3);
    }

    #[test]
    fn test_context_menu_render() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let theme = TuiTheme::catppuccin_mocha();

        let mut menu = panel_context_menu();
        menu.open_at(10, 5);

        terminal
            .draw(|frame| {
                menu.render(frame, &theme, frame.area());
            })
            .unwrap();
    }
}
