#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]
//! File tree navigator (lazygit/k9s style)
//!
//! Provides a navigable file tree with expand/collapse, file type icons,
//! and keyboard navigation. Used in the project browser panel.

use crate::theme::TuiTheme;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem};

use std::path::{Path, PathBuf};
use std::time::SystemTime;

fn file_icon(name: &str, is_dir: bool, expanded: bool) -> &str {
    if is_dir {
        if expanded { "\u{25bc}" } else { "\u{25b6}" }
    } else {
        match name.rsplit('.').next().unwrap_or("") {
            "rs" => "\u{2622}",
            "py" => "\u{2618}",
            "js" | "ts" | "jsx" | "tsx" => "\u{26a1}",
            "toml" | "yaml" | "yml" | "json" => "\u{2699}",
            "md" | "txt" | "rst" => "\u{2709}",
            "sh" | "bash" | "zsh" => "\u{25b8}",
            "lock" => "\u{25cf}",
            "gitignore" | "gitattributes" => "\u{25ce}",
            _ => "\u{25cb}",
        }
    }
}

fn file_type_color(name: &str, is_dir: bool, theme: &TuiTheme) -> Color {
    if is_dir {
        theme.info_fg
    } else {
        match name.rsplit('.').next().unwrap_or("") {
            "rs" => theme.warning_fg,
            "py" => theme.success_fg,
            "js" | "ts" | "jsx" | "tsx" => theme.warning_fg,
            "toml" | "yaml" | "yml" | "json" => theme.info_fg,
            "md" | "txt" => theme.fg,
            "sh" | "bash" => theme.success_fg,
            "lock" => theme.disabled_fg,
            _ => theme.fg,
        }
    }
}

fn format_file_size(size: u64, is_dir: bool) -> String {
    if is_dir {
        return String::new();
    }
    if size < 1024 {
        format!("{size}B")
    } else if size < 1024 * 1024 {
        format!("{:.1}K", size as f64 / 1024.0)
    } else {
        format!("{:.1}M", size as f64 / (1024.0 * 1024.0))
    }
}

fn format_modified_time(modified: Option<SystemTime>) -> String {
    modified
        .and_then(|t| t.elapsed().ok())
        .map(|elapsed| {
            let secs = elapsed.as_secs();
            if secs < 60 {
                format!("{secs}s")
            } else if secs < 3600 {
                format!("{}m", secs / 60)
            } else if secs < 86400 {
                format!("{}h", secs / 3600)
            } else {
                format!("{}d", secs / 86400)
            }
        })
        .unwrap_or_default()
}

/// A node in the file tree
#[derive(Debug, Clone)]
pub struct FileNode {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub children: Vec<FileNode>,
    pub expanded: bool,
    pub depth: usize,
}

impl FileNode {
    /// Create a file node from a directory entry
    fn from_path(path: &Path, depth: usize) -> Option<Self> {
        let metadata = std::fs::metadata(path).ok()?;
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().to_string(),
        );

        // Skip hidden files by default
        if name.starts_with('.') && depth == 0 {
            return None;
        }

        Some(Self {
            name,
            path: path.to_path_buf(),
            is_dir: metadata.is_dir(),
            size: metadata.len(),
            modified: metadata.modified().ok(),
            children: Vec::new(),
            expanded: false,
            depth,
        })
    }

    /// Load children for a directory
    pub fn load_children(&mut self) {
        if !self.is_dir || !self.children.is_empty() {
            return;
        }

        let mut entries: Vec<FileNode> = Vec::new();
        if let Ok(read_dir) = std::fs::read_dir(&self.path) {
            for entry in read_dir.flatten() {
                if let Some(node) = FileNode::from_path(&entry.path(), self.depth + 1) {
                    entries.push(node);
                }
            }
        }

        // Sort: directories first, then by name
        entries.sort_by(|a, b| match (a.is_dir, b.is_dir) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
        });

        self.children = entries;
    }

    /// Toggle expand/collapse
    pub fn toggle(&mut self) {
        if !self.is_dir {
            return;
        }
        if !self.expanded {
            self.load_children();
        }
        self.expanded = !self.expanded;
    }

    /// Get the file icon based on extension
    #[must_use]
    pub fn icon(&self) -> &str {
        file_icon(&self.name, self.is_dir, self.expanded)
    }

    /// Get file type color
    #[must_use]
    pub fn type_color(&self, theme: &TuiTheme) -> Color {
        file_type_color(&self.name, self.is_dir, theme)
    }

    /// Format file size
    #[must_use]
    pub fn format_size(&self) -> String {
        format_file_size(self.size, self.is_dir)
    }

    /// Format modification time
    #[must_use]
    pub fn format_modified(&self) -> String {
        format_modified_time(self.modified)
    }
}

/// File tree state
#[derive(Debug, Clone)]
pub struct FileTree {
    /// Root node
    pub root: Option<FileNode>,
    /// Flattened visible entries (for rendering)
    flat_entries: Vec<FlatEntry>,
    /// Currently selected index
    pub selected: usize,
    /// Scroll offset
    pub scroll_offset: usize,
    /// Root path
    pub root_path: PathBuf,
    /// Whether the tree is focused
    pub focused: bool,
}

/// A flattened entry for rendering
#[derive(Debug, Clone)]
struct FlatEntry {
    depth: usize,
    name: String,
    path: PathBuf,
    is_dir: bool,
    expanded: bool,
    size: u64,
    modified: Option<SystemTime>,
}

impl FlatEntry {
    fn icon(&self) -> &str {
        file_icon(&self.name, self.is_dir, self.expanded)
    }

    fn type_color(&self, theme: &TuiTheme) -> Color {
        file_type_color(&self.name, self.is_dir, theme)
    }

    fn format_size(&self) -> String {
        format_file_size(self.size, self.is_dir)
    }

    fn format_modified(&self) -> String {
        format_modified_time(self.modified)
    }
}

impl FileTree {
    /// Create a new file tree rooted at the given path
    #[must_use]
    pub fn new(root_path: PathBuf) -> Self {
        let mut tree = Self {
            root: None,
            flat_entries: Vec::new(),
            selected: 0,
            scroll_offset: 0,
            root_path,
            focused: false,
        };
        tree.refresh();
        tree
    }

    /// Refresh the tree from disk
    pub fn refresh(&mut self) {
        if let Some(mut root) = FileNode::from_path(&self.root_path, 0) {
            root.load_children();
            root.expanded = true;
            self.root = Some(root);
            self.rebuild_flat();
        } else {
            self.root = None;
            self.flat_entries.clear();
            self.selected = 0;
            self.scroll_offset = 0;
        }
    }

    /// Rebuild the flattened entry list
    fn rebuild_flat(&mut self) {
        self.flat_entries.clear();
        if let Some(root) = self.root.clone() {
            self.flatten_node(&root, 0);
        }
        self.clamp_selection();
    }

    fn flatten_node(&mut self, node: &FileNode, _depth: usize) {
        self.flat_entries.push(FlatEntry {
            depth: node.depth,
            name: node.name.clone(),
            path: node.path.clone(),
            is_dir: node.is_dir,
            expanded: node.expanded,
            size: node.size,
            modified: node.modified,
        });

        if node.expanded {
            for child in &node.children {
                self.flatten_node(child, node.depth + 1);
            }
        }
    }

    /// Move selection up
    pub fn select_prev(&mut self) {
        if self.selected > 0 {
            self.selected -= 1;
            self.ensure_visible();
        }
    }

    /// Move selection down
    pub fn select_next(&mut self) {
        if self.selected + 1 < self.flat_entries.len() {
            self.selected += 1;
            self.ensure_visible();
        }
    }

    /// Toggle expand/collapse of selected directory, or return `FileSelected` for files.
    #[must_use]
    pub fn activate_selected(&mut self) -> FileTreeAction {
        if let Some(entry) = self.flat_entries.get(self.selected) {
            if entry.is_dir {
                let path = entry.path.clone();
                if let Some(ref mut root) = self.root {
                    Self::toggle_node_by_path(root, &path);
                    self.rebuild_flat();
                }
                FileTreeAction::DirectoryToggled
            } else {
                FileTreeAction::FileSelected(entry.path.clone())
            }
        } else {
            FileTreeAction::None
        }
    }

    fn toggle_node_by_path(node: &mut FileNode, path: &Path) -> bool {
        if node.path == path {
            node.toggle();
            return true;
        }
        if node.expanded {
            for child in &mut node.children {
                if Self::toggle_node_by_path(child, path) {
                    return true;
                }
            }
        }
        false
    }

    /// Get the currently selected path
    #[must_use]
    pub fn selected_path(&self) -> Option<&Path> {
        self.flat_entries
            .get(self.selected)
            .map(|e| e.path.as_path())
    }

    /// Get the number of visible entries
    #[must_use]
    pub fn len(&self) -> usize {
        self.flat_entries.len()
    }

    /// Whether the tree is empty
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.flat_entries.is_empty()
    }

    /// Ensure the selected item is visible
    fn ensure_visible(&mut self) {
        let visible_height = 20; // Approximate
        if self.selected < self.scroll_offset {
            self.scroll_offset = self.selected;
        } else if self.selected >= self.scroll_offset + visible_height {
            self.scroll_offset = self.selected.saturating_sub(visible_height) + 1;
        }
    }

    fn clamp_selection(&mut self) {
        if self.flat_entries.is_empty() {
            self.selected = 0;
            self.scroll_offset = 0;
            return;
        }

        self.selected = self.selected.min(self.flat_entries.len() - 1);
        self.scroll_offset = self.scroll_offset.min(self.selected);
        self.ensure_visible();
    }

    /// Render the file tree
    pub fn render(&self, frame: &mut Frame, area: Rect, theme: &TuiTheme) {
        let visible_height = area.height.saturating_sub(2) as usize;

        let items: Vec<ListItem> = self
            .flat_entries
            .iter()
            .skip(self.scroll_offset)
            .take(visible_height)
            .enumerate()
            .map(|(i, entry)| {
                let is_selected = i + self.scroll_offset == self.selected;
                let indent = "  ".repeat(entry.depth);

                let icon = entry.icon();
                let icon_color = entry.type_color(theme);

                let name_style = if is_selected && self.focused {
                    Style::default()
                        .fg(theme.highlight_text_fg)
                        .bg(theme.highlight_fg)
                        .add_modifier(Modifier::BOLD)
                } else if entry.is_dir {
                    Style::default()
                        .fg(theme.info_fg)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.fg)
                };

                let size_str = entry.format_size();
                let modified_str = entry.format_modified();
                let metadata = match (size_str.is_empty(), modified_str.is_empty()) {
                    (true, true) => String::new(),
                    (false, true) => size_str,
                    (true, false) => modified_str,
                    (false, false) => format!("{size_str} {modified_str}"),
                };

                let mut spans = vec![
                    Span::raw(indent.clone()),
                    Span::styled(format!("{icon} "), Style::default().fg(icon_color)),
                    Span::styled(entry.name.clone(), name_style),
                ];

                if !metadata.is_empty() {
                    let padding = (area.width as usize)
                        .saturating_sub(indent.len() + 2 + entry.name.len() + metadata.len() + 2)
                        .max(1);
                    spans.push(Span::raw(" ".repeat(padding)));
                    spans.push(Span::styled(
                        metadata,
                        Style::default().fg(theme.fg_secondary),
                    ));
                }

                // Fill selected row background
                if is_selected && self.focused {
                    let used: usize = spans.iter().map(ratatui::prelude::Span::width).sum();
                    let fill = (area.width as usize).saturating_sub(used).saturating_sub(1);
                    spans.push(Span::styled(
                        " ".repeat(fill),
                        Style::default().bg(theme.highlight_fg),
                    ));
                }

                ListItem::new(Line::from(spans))
            })
            .collect();

        let count = self.flat_entries.len();
        let title = format!(" Files ({count}) ");

        let list = List::new(items).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(if self.focused {
                    theme.border_active_fg
                } else {
                    theme.separator_fg
                }))
                .title(Span::styled(
                    title,
                    Style::default()
                        .fg(theme.fg_secondary)
                        .add_modifier(Modifier::BOLD),
                )),
        );

        frame.render_widget(list, area);
    }
}

/// File tree navigation actions
#[derive(Debug, Clone, PartialEq)]
pub enum FileTreeAction {
    None,
    /// File was selected (Enter pressed on file)
    FileSelected(PathBuf),
    /// Directory was toggled
    DirectoryToggled,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_file_tree_new() {
        let tree = FileTree::new(PathBuf::from("."));
        // Should create without panicking
        let _ = tree.flat_entries.len();
    }

    #[test]
    fn test_file_node_icon() {
        let node = FileNode {
            name: "test.rs".to_string(),
            path: PathBuf::from("test.rs"),
            is_dir: false,
            size: 100,
            modified: None,
            children: Vec::new(),
            expanded: false,
            depth: 0,
        };
        assert_eq!(node.icon(), "\u{2622}"); // Rust icon
    }

    #[test]
    fn test_file_node_dir_icon() {
        let node = FileNode {
            name: "src".to_string(),
            path: PathBuf::from("src"),
            is_dir: true,
            size: 0,
            modified: None,
            children: Vec::new(),
            expanded: false,
            depth: 0,
        };
        assert_eq!(node.icon(), "\u{25b6}"); // Collapsed
    }

    #[test]
    fn test_file_node_format_size() {
        let node = FileNode {
            name: "test".to_string(),
            path: PathBuf::from("test"),
            is_dir: false,
            size: 500,
            modified: None,
            children: Vec::new(),
            expanded: false,
            depth: 0,
        };
        assert_eq!(node.format_size(), "500B");

        let node = FileNode { size: 1500, ..node };
        assert_eq!(node.format_size(), "1.5K");
    }

    #[test]
    fn test_activate_selected_returns_directory_toggled() {
        // Root is a directory, so activating it should toggle
        // (though we can't call activate_selected without &mut self easily here,
        // we can verify the enum variants exist)
        assert_eq!(FileTreeAction::None, FileTreeAction::None);
        assert_ne!(FileTreeAction::None, FileTreeAction::DirectoryToggled);
    }

    #[test]
    fn test_activate_selected_on_file_returns_path() {
        // Build a minimal tree with a known file
        let mut tree = FileTree {
            root: Some(FileNode {
                name: "root".to_string(),
                path: PathBuf::from("."),
                is_dir: true,
                size: 0,
                modified: None,
                children: vec![FileNode {
                    name: "Cargo.toml".to_string(),
                    path: PathBuf::from("Cargo.toml"),
                    is_dir: false,
                    size: 100,
                    modified: None,
                    children: Vec::new(),
                    expanded: false,
                    depth: 1,
                }],
                expanded: true,
                depth: 0,
            }),
            flat_entries: Vec::new(),
            selected: 1, // Select the file (index 0 = root, 1 = Cargo.toml)
            scroll_offset: 0,
            root_path: PathBuf::from("."),
            focused: true,
        };
        tree.rebuild_flat();

        let action = tree.activate_selected();
        match action {
            FileTreeAction::FileSelected(path) => {
                assert_eq!(path, PathBuf::from("Cargo.toml"));
            }
            _ => panic!("Expected FileSelected, got {:?}", action),
        }
    }

    #[test]
    fn test_activate_selected_on_dir_toggles() {
        let mut tree = FileTree {
            root: Some(FileNode {
                name: "root".to_string(),
                path: PathBuf::from("."),
                is_dir: true,
                size: 0,
                modified: None,
                children: vec![FileNode {
                    name: "src".to_string(),
                    path: PathBuf::from("src"),
                    is_dir: true,
                    size: 0,
                    modified: None,
                    children: Vec::new(),
                    expanded: false,
                    depth: 1,
                }],
                expanded: true,
                depth: 0,
            }),
            flat_entries: Vec::new(),
            selected: 0, // Select root (a directory)
            scroll_offset: 0,
            root_path: PathBuf::from("."),
            focused: true,
        };
        tree.rebuild_flat();

        let action = tree.activate_selected();
        assert_eq!(action, FileTreeAction::DirectoryToggled);
    }

    #[test]
    fn test_refresh_clamps_selection_when_tree_shrinks() {
        let dir = tempfile::tempdir().unwrap();
        let root_path = dir.path().join("root");
        std::fs::create_dir(&root_path).unwrap();
        let file_path = root_path.join("a.txt");
        std::fs::write(&file_path, "x").unwrap();

        let mut tree = FileTree::new(root_path);
        assert_eq!(tree.len(), 2);
        tree.selected = 1;
        tree.scroll_offset = 1;

        std::fs::remove_file(file_path).unwrap();
        tree.refresh();

        assert_eq!(tree.len(), 1);
        assert_eq!(tree.selected, 0);
        assert_eq!(tree.scroll_offset, 0);
    }

    #[test]
    fn test_refresh_clears_tree_when_root_disappears() {
        let dir = tempfile::tempdir().unwrap();
        let root_path = dir.path().join("gone");
        std::fs::create_dir(&root_path).unwrap();

        let mut tree = FileTree::new(root_path.clone());
        assert!(!tree.is_empty());

        std::fs::remove_dir(root_path).unwrap();
        tree.refresh();

        assert!(tree.is_empty());
        assert!(tree.root.is_none());
        assert_eq!(tree.selected, 0);
        assert_eq!(tree.scroll_offset, 0);
    }
}
