//! Memory browser component for TUI

use claw_api::memory::MemoryEntry;
use ratatui::widgets::ListState;

/// Memory browser state
#[derive(Debug, Clone)]
pub struct MemoryBrowser {
    /// All loaded memories
    pub memories: Vec<MemoryEntry>,
    /// Filtered view of memories (indices into memories)
    pub filtered_indices: Vec<usize>,
    /// List selection state
    pub list_state: ListState,
    /// Current search query
    pub search_query: String,
    /// Active filters
    pub filters: MemoryFilters,
    /// Currently selected memory detail view
    pub selected_memory: Option<MemoryEntry>,
    /// Sort order
    pub sort_order: SortOrder,
}

/// Memory filters
#[derive(Debug, Clone, Default)]
pub struct MemoryFilters {
    /// Filter by source
    pub source: Option<String>,
    /// Filter by tags (any match)
    pub tags: Vec<String>,
    /// Minimum importance threshold
    pub min_importance: Option<f32>,
}

/// Sort order for memories
#[derive(Debug, Clone, PartialEq, Default)]
pub enum SortOrder {
    /// Newest first
    #[default]
    NewestFirst,
    /// Oldest first
    OldestFirst,
    /// Highest importance first
    ImportanceDesc,
    /// Lowest importance first
    ImportanceAsc,
}

impl MemoryBrowser {
    /// Create a new memory browser
    #[must_use]
    pub fn new() -> Self {
        Self {
            memories: Vec::new(),
            filtered_indices: Vec::new(),
            list_state: ListState::default(),
            search_query: String::new(),
            filters: MemoryFilters::default(),
            selected_memory: None,
            sort_order: SortOrder::default(),
        }
    }

    /// Load memories into the browser
    pub fn load(&mut self, entries: Vec<MemoryEntry>) {
        self.memories = entries;
        self.apply_filters();
    }

    /// Add a single memory entry with minimal metadata.
    /// For testing / quick inserts — prefer `load()` for production data.
    pub fn add(&mut self, content: String) {
        let id = format!("mem_{:03}", self.memories.len() + 1);
        self.memories.push(MemoryEntry {
            id,
            content,
            metadata: claw_api::memory::MemoryMetadata {
                source: "manual".into(),
                timestamp: chrono::Utc::now(),
                tags: Vec::new(),
                importance: 0.5,
            },
            embedding: None,
        });
        self.apply_filters();
    }

    /// List all filtered memories
    #[must_use]
    pub fn list(&self) -> Vec<&MemoryEntry> {
        self.filtered_indices
            .iter()
            .filter_map(|&idx| self.memories.get(idx))
            .collect()
    }

    /// View details of a specific memory by index
    pub fn view(&mut self, index: usize) -> Option<&MemoryEntry> {
        if let Some(&mem_idx) = self.filtered_indices.get(index) {
            let entry = self.memories.get(mem_idx)?;
            self.selected_memory = Some(entry.clone());
            self.list_state.select(Some(index));
            self.selected_memory.as_ref()
        } else {
            None
        }
    }

    /// View currently selected memory
    pub fn view_selected(&mut self) -> Option<&MemoryEntry> {
        let selected = self.list_state.selected()?;
        self.view(selected)
    }

    /// Search memories by content
    pub fn search(&mut self, query: &str) {
        self.search_query = query.to_string();
        self.apply_filters();
    }

    /// Set filters
    pub fn filter(&mut self, filters: MemoryFilters) {
        self.filters = filters;
        self.apply_filters();
    }

    /// Clear all filters and search
    pub fn clear_filters(&mut self) {
        self.search_query.clear();
        self.filters = MemoryFilters::default();
        self.apply_filters();
    }

    /// Delete a memory by index in filtered view
    pub fn delete(&mut self, index: usize) -> Option<MemoryEntry> {
        if let Some(&mem_idx) = self.filtered_indices.get(index) {
            let removed = self.memories.remove(mem_idx);
            self.apply_filters();

            // Adjust selection
            let total = self.filtered_indices.len();
            if total == 0 {
                self.list_state.select(None);
            } else if let Some(selected) = self.list_state.selected()
                && selected >= total
            {
                self.list_state.select(Some(total - 1));
            }

            // Clear selected if it was the deleted one
            if self.selected_memory.as_ref().map(|m| &m.id) == Some(&removed.id) {
                self.selected_memory = None;
            }

            Some(removed)
        } else {
            None
        }
    }

    /// Delete a memory by ID
    pub fn delete_by_id(&mut self, id: &str) -> Option<MemoryEntry> {
        if let Some(pos) = self.memories.iter().position(|m| m.id == id) {
            let removed = self.memories.remove(pos);
            self.apply_filters();
            Some(removed)
        } else {
            None
        }
    }

    /// Get count of filtered memories
    #[must_use]
    pub fn filtered_count(&self) -> usize {
        self.filtered_indices.len()
    }

    /// Get total count of all memories
    #[must_use]
    pub fn total_count(&self) -> usize {
        self.memories.len()
    }

    /// Scroll selection up
    pub fn scroll_up(&mut self) {
        if let Some(selected) = self.list_state.selected()
            && selected > 0
        {
            self.list_state.select(Some(selected - 1));
        }
    }

    /// Scroll selection down
    pub fn scroll_down(&mut self) {
        let total = self.filtered_indices.len();
        if total == 0 {
            return;
        }
        if let Some(selected) = self.list_state.selected() {
            if selected < total - 1 {
                self.list_state.select(Some(selected + 1));
            }
        } else {
            self.list_state.select(Some(0));
        }
    }

    /// Scroll to top
    pub fn scroll_to_top(&mut self) {
        if !self.filtered_indices.is_empty() {
            self.list_state.select(Some(0));
        }
    }

    /// Scroll to bottom
    pub fn scroll_to_bottom(&mut self) {
        let total = self.filtered_indices.len();
        if total > 0 {
            self.list_state.select(Some(total - 1));
        }
    }

    /// Sort memories
    pub fn sort(&mut self, order: SortOrder) {
        self.sort_order = order;
        // We sort the filtered indices based on the referenced memory
        let memories = &self.memories;
        match self.sort_order {
            SortOrder::NewestFirst => {
                self.filtered_indices.sort_by(|&a, &b| {
                    memories[b]
                        .metadata
                        .timestamp
                        .cmp(&memories[a].metadata.timestamp)
                });
            }
            SortOrder::OldestFirst => {
                self.filtered_indices.sort_by(|&a, &b| {
                    memories[a]
                        .metadata
                        .timestamp
                        .cmp(&memories[b].metadata.timestamp)
                });
            }
            SortOrder::ImportanceDesc => {
                self.filtered_indices.sort_by(|&a, &b| {
                    memories[b]
                        .metadata
                        .importance
                        .partial_cmp(&memories[a].metadata.importance)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
            }
            SortOrder::ImportanceAsc => {
                self.filtered_indices.sort_by(|&a, &b| {
                    memories[a]
                        .metadata
                        .importance
                        .partial_cmp(&memories[b].metadata.importance)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
            }
        }
    }

    /// Apply current filters and search
    fn apply_filters(&mut self) {
        let query = self.search_query.to_lowercase();
        let filters = &self.filters;

        self.filtered_indices = self
            .memories
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                // Search filter
                if !query.is_empty() {
                    let content_match = entry.content.to_lowercase().contains(&query);
                    let tag_match = entry
                        .metadata
                        .tags
                        .iter()
                        .any(|tag| tag.to_lowercase().contains(&query));
                    if !content_match && !tag_match {
                        return false;
                    }
                }

                // Source filter
                if let Some(ref source) = filters.source
                    && entry.metadata.source != *source
                {
                    return false;
                }

                // Tag filter (any match)
                if !filters.tags.is_empty() {
                    let has_tag = filters
                        .tags
                        .iter()
                        .any(|filter_tag| entry.metadata.tags.contains(filter_tag));
                    if !has_tag {
                        return false;
                    }
                }

                // Importance filter
                if let Some(min_imp) = filters.min_importance
                    && entry.metadata.importance < min_imp
                {
                    return false;
                }

                true
            })
            .map(|(idx, _)| idx)
            .collect();

        // Apply current sort
        self.sort(self.sort_order.clone());

        // Adjust selection
        let total = self.filtered_indices.len();
        if total == 0 {
            self.list_state.select(None);
        } else if let Some(selected) = self.list_state.selected()
            && selected >= total
        {
            self.list_state.select(Some(total - 1));
        }
    }
}

impl Default for MemoryBrowser {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, Utc};
    use claw_api::memory::MemoryMetadata;

    fn create_test_entries() -> Vec<MemoryEntry> {
        let now = Utc::now();
        vec![
            MemoryEntry {
                id: "mem_001".into(),
                content: "Rust is a systems programming language".into(),
                metadata: MemoryMetadata {
                    source: "documentation".into(),
                    timestamp: now - Duration::hours(3),
                    tags: vec!["rust".into(), "programming".into()],
                    importance: 0.9,
                },
                embedding: None,
            },
            MemoryEntry {
                id: "mem_002".into(),
                content: "Python is great for data science".into(),
                metadata: MemoryMetadata {
                    source: "documentation".into(),
                    timestamp: now - Duration::hours(2),
                    tags: vec!["python".into(), "data-science".into()],
                    importance: 0.7,
                },
                embedding: None,
            },
            MemoryEntry {
                id: "mem_003".into(),
                content: "Memory management in Rust uses ownership".into(),
                metadata: MemoryMetadata {
                    source: "tutorial".into(),
                    timestamp: now - Duration::hours(1),
                    tags: vec!["rust".into(), "memory".into()],
                    importance: 0.85,
                },
                embedding: None,
            },
            MemoryEntry {
                id: "mem_004".into(),
                content: "JavaScript runs in the browser".into(),
                metadata: MemoryMetadata {
                    source: "web".into(),
                    timestamp: now,
                    tags: vec!["javascript".into(), "web".into()],
                    importance: 0.6,
                },
                embedding: None,
            },
        ]
    }

    #[test]
    fn test_memory_browser_new() {
        let browser = MemoryBrowser::new();
        assert!(browser.memories.is_empty());
        assert!(browser.filtered_indices.is_empty());
        assert!(browser.search_query.is_empty());
        assert!(browser.selected_memory.is_none());
        assert_eq!(browser.sort_order, SortOrder::NewestFirst);
    }

    #[test]
    fn test_memory_browser_load() {
        let mut browser = MemoryBrowser::new();
        let entries = create_test_entries();
        browser.load(entries);
        assert_eq!(browser.total_count(), 4);
        assert_eq!(browser.filtered_count(), 4);
    }

    #[test]
    fn test_memory_browser_list() {
        let mut browser = MemoryBrowser::new();
        let entries = create_test_entries();
        browser.load(entries);
        let listed = browser.list();
        assert_eq!(listed.len(), 4);
    }

    #[test]
    fn test_memory_browser_search() {
        let mut browser = MemoryBrowser::new();
        let entries = create_test_entries();
        browser.load(entries);

        browser.search("rust");
        assert_eq!(browser.filtered_count(), 2);

        browser.search("python");
        assert_eq!(browser.filtered_count(), 1);

        browser.search("");
        assert_eq!(browser.filtered_count(), 4);
    }

    #[test]
    fn test_memory_browser_search_by_tag() {
        let mut browser = MemoryBrowser::new();
        let entries = create_test_entries();
        browser.load(entries);

        browser.search("web");
        assert_eq!(browser.filtered_count(), 1);
        assert_eq!(browser.list()[0].id, "mem_004");
    }

    #[test]
    fn test_memory_browser_filter_by_source() {
        let mut browser = MemoryBrowser::new();
        let entries = create_test_entries();
        browser.load(entries);

        browser.filter(MemoryFilters {
            source: Some("documentation".into()),
            ..Default::default()
        });
        assert_eq!(browser.filtered_count(), 2);
    }

    #[test]
    fn test_memory_browser_filter_by_tags() {
        let mut browser = MemoryBrowser::new();
        let entries = create_test_entries();
        browser.load(entries);

        browser.filter(MemoryFilters {
            tags: vec!["rust".into()],
            ..Default::default()
        });
        assert_eq!(browser.filtered_count(), 2);
    }

    #[test]
    fn test_memory_browser_filter_by_importance() {
        let mut browser = MemoryBrowser::new();
        let entries = create_test_entries();
        browser.load(entries);

        browser.filter(MemoryFilters {
            min_importance: Some(0.8),
            ..Default::default()
        });
        assert_eq!(browser.filtered_count(), 2);
    }

    #[test]
    fn test_memory_browser_combined_filters() {
        let mut browser = MemoryBrowser::new();
        let entries = create_test_entries();
        browser.load(entries);

        browser.filter(MemoryFilters {
            source: Some("documentation".into()),
            tags: vec!["rust".into()],
            ..Default::default()
        });
        assert_eq!(browser.filtered_count(), 1);
        assert_eq!(browser.list()[0].id, "mem_001");
    }

    #[test]
    fn test_memory_browser_clear_filters() {
        let mut browser = MemoryBrowser::new();
        let entries = create_test_entries();
        browser.load(entries);

        browser.search("rust");
        assert_eq!(browser.filtered_count(), 2);

        browser.clear_filters();
        assert_eq!(browser.filtered_count(), 4);
        assert!(browser.search_query.is_empty());
    }

    #[test]
    fn test_memory_browser_view() {
        let mut browser = MemoryBrowser::new();
        let entries = create_test_entries();
        browser.load(entries);

        let viewed = browser.view(0);
        assert!(viewed.is_some());
        // Default sort is NewestFirst, so index 0 is mem_004 (newest)
        assert_eq!(viewed.unwrap().id, "mem_004");
        assert!(browser.selected_memory.is_some());
    }

    #[test]
    fn test_memory_browser_view_out_of_bounds() {
        let mut browser = MemoryBrowser::new();
        let entries = create_test_entries();
        browser.load(entries);

        let viewed = browser.view(100);
        assert!(viewed.is_none());
    }

    #[test]
    fn test_memory_browser_view_selected() {
        let mut browser = MemoryBrowser::new();
        let entries = create_test_entries();
        browser.load(entries);

        browser.list_state.select(Some(1));
        let viewed = browser.view_selected();
        assert!(viewed.is_some());
        // Default sort is NewestFirst, index 1 is mem_003 (second newest)
        assert_eq!(viewed.unwrap().id, "mem_003");
    }

    #[test]
    fn test_memory_browser_delete() {
        let mut browser = MemoryBrowser::new();
        let entries = create_test_entries();
        browser.load(entries);

        let deleted = browser.delete(0);
        assert!(deleted.is_some());
        // Default sort is NewestFirst, index 0 is mem_004
        assert_eq!(deleted.unwrap().id, "mem_004");
        assert_eq!(browser.total_count(), 3);
        assert_eq!(browser.filtered_count(), 3);
    }

    #[test]
    fn test_memory_browser_delete_by_id() {
        let mut browser = MemoryBrowser::new();
        let entries = create_test_entries();
        browser.load(entries);

        let deleted = browser.delete_by_id("mem_002");
        assert!(deleted.is_some());
        assert_eq!(deleted.unwrap().id, "mem_002");
        assert_eq!(browser.total_count(), 3);
    }

    #[test]
    fn test_memory_browser_delete_nonexistent() {
        let mut browser = MemoryBrowser::new();
        let entries = create_test_entries();
        browser.load(entries);

        let deleted = browser.delete(100);
        assert!(deleted.is_none());
        assert_eq!(browser.total_count(), 4);
    }

    #[test]
    fn test_memory_browser_scroll() {
        let mut browser = MemoryBrowser::new();
        let entries = create_test_entries();
        browser.load(entries);

        // Initially no selection
        assert!(browser.list_state.selected().is_none());

        // Scroll down selects first
        browser.scroll_down();
        assert_eq!(browser.list_state.selected(), Some(0));

        // Scroll down again
        browser.scroll_down();
        assert_eq!(browser.list_state.selected(), Some(1));

        // Scroll up
        browser.scroll_up();
        assert_eq!(browser.list_state.selected(), Some(0));

        // Scroll up at top
        browser.scroll_up();
        assert_eq!(browser.list_state.selected(), Some(0));
    }

    #[test]
    fn test_memory_browser_scroll_top_bottom() {
        let mut browser = MemoryBrowser::new();
        let entries = create_test_entries();
        browser.load(entries);

        browser.scroll_to_bottom();
        assert_eq!(browser.list_state.selected(), Some(3));

        browser.scroll_to_top();
        assert_eq!(browser.list_state.selected(), Some(0));
    }

    #[test]
    fn test_memory_browser_sort_newest_first() {
        let mut browser = MemoryBrowser::new();
        let entries = create_test_entries();
        browser.load(entries);

        browser.sort(SortOrder::NewestFirst);
        assert_eq!(browser.sort_order, SortOrder::NewestFirst);
    }

    #[test]
    fn test_memory_browser_sort_importance() {
        let mut browser = MemoryBrowser::new();
        let entries = create_test_entries();
        browser.load(entries);

        browser.sort(SortOrder::ImportanceDesc);
        let listed = browser.list();
        assert_eq!(listed[0].id, "mem_001"); // importance 0.9
        assert_eq!(listed[1].id, "mem_003"); // importance 0.85
    }

    #[test]
    fn test_memory_browser_default() {
        let browser = MemoryBrowser::default();
        assert!(browser.memories.is_empty());
        assert_eq!(browser.sort_order, SortOrder::NewestFirst);
    }

    #[test]
    fn test_memory_filters_default() {
        let filters = MemoryFilters::default();
        assert!(filters.source.is_none());
        assert!(filters.tags.is_empty());
        assert!(filters.min_importance.is_none());
    }

    #[test]
    fn test_sort_order_default() {
        assert_eq!(SortOrder::default(), SortOrder::NewestFirst);
    }
}
