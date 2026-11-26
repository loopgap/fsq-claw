//! Memory trait for agent memory systems

use crate::error::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// A memory entry
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub id: String,
    pub content: String,
    pub metadata: MemoryMetadata,
    pub embedding: Option<Vec<f32>>,
}

/// Memory metadata
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryMetadata {
    pub source: String,
    pub timestamp: chrono::DateTime<chrono::Utc>,
    pub tags: Vec<String>,
    pub importance: f32,
}

/// Observed capacity of a memory backend, when it can report one.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MemoryCapacityStatus {
    pub entries: usize,
    pub max_entries: usize,
    pub can_add: bool,
    pub page_count: u64,
    pub page_size: u64,
    pub free_pages: u64,
    pub max_pages: u64,
}

/// Search result
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub entry: MemoryEntry,
    pub score: f32,
}

/// Trait for memory systems
#[async_trait]
pub trait Memory: Send + Sync {
    /// Return observed capacity, or `None` when the backend cannot report it.
    async fn capacity_status(&self) -> Result<Option<MemoryCapacityStatus>> {
        Ok(None)
    }

    /// Count a skipped automatic save, or return `None` when unsupported.
    fn record_capacity_skip(&self) -> Option<u64> {
        None
    }

    /// Store a memory entry
    async fn store(&self, content: String, metadata: MemoryMetadata) -> Result<String>;

    /// Store an entry on behalf of an existing request.
    ///
    /// Backends that account durable writes to request storage must override
    /// this method and use the original `trace_id` for that accounting.
    /// Other backends retain the behavior of `store` by default. An
    /// implementation that detaches work must move `work` to that worker.
    async fn store_for_request(
        &self,
        _trace_id: &str,
        content: String,
        metadata: MemoryMetadata,
        work: Option<crate::WorkReservation>,
    ) -> Result<String> {
        let _work = work;
        self.store(content, metadata).await
    }

    /// Search using natural-language text, without implicit query operators.
    async fn search(&self, query: String, limit: usize) -> Result<Vec<SearchResult>>;

    /// Recall reviewed historical evidence. Unsupported backends fail closed.
    async fn recall(&self, _query: String, _limit: usize) -> Result<Vec<SearchResult>> {
        Err(crate::ClawError::Memory(
            "reviewed memory recall is unavailable for this backend".into(),
        ))
    }

    /// Get a memory by ID
    async fn get(&self, id: &str) -> Result<Option<MemoryEntry>>;

    /// Delete a memory by ID
    async fn delete(&self, id: &str) -> Result<()>;

    /// Update a memory entry
    async fn update(&self, id: &str, content: String, metadata: MemoryMetadata) -> Result<()>;

    /// Get memory count
    async fn count(&self) -> Result<usize>;

    /// Clear all memories
    async fn clear(&self) -> Result<()>;

    /// Store multiple memory entries in a single batch.
    ///
    /// The default implementation falls back to individual `store` calls.
    /// Implementations backed by a database should override this to wrap all
    /// inserts in a single transaction for better throughput.
    async fn store_batch(&self, items: Vec<(String, MemoryMetadata)>) -> Result<Vec<String>> {
        let mut ids = Vec::with_capacity(items.len());
        for (content, metadata) in items {
            ids.push(self.store(content, metadata).await?);
        }
        Ok(ids)
    }

    /// Delete multiple memory entries by ID in a single batch.
    ///
    /// The default implementation falls back to individual `delete` calls.
    /// Implementations backed by a database should override this to wrap all
    /// deletes in a single transaction for better throughput.
    async fn delete_batch(&self, ids: &[String]) -> Result<()> {
        for id in ids {
            self.delete(id).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn sample_metadata() -> MemoryMetadata {
        MemoryMetadata {
            source: "test".into(),
            timestamp: Utc::now(),
            tags: vec!["tag1".into(), "tag2".into()],
            importance: 0.8,
        }
    }

    fn sample_entry() -> MemoryEntry {
        MemoryEntry {
            id: "mem_001".into(),
            content: "hello world".into(),
            metadata: sample_metadata(),
            embedding: None,
        }
    }

    #[test]
    fn test_memory_metadata_construction() {
        let meta = sample_metadata();
        assert_eq!(meta.source, "test");
        assert_eq!(meta.tags.len(), 2);
        assert_eq!(meta.importance, 0.8);
    }

    #[test]
    fn test_memory_metadata_empty_tags() {
        let meta = MemoryMetadata {
            source: "src".into(),
            timestamp: Utc::now(),
            tags: vec![],
            importance: 0.0,
        };
        assert!(meta.tags.is_empty());
    }

    #[test]
    fn test_memory_metadata_serde_roundtrip() {
        let meta = sample_metadata();
        let json = serde_json::to_string(&meta).unwrap();
        let deserialized: MemoryMetadata = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.source, "test");
        assert_eq!(deserialized.tags.len(), 2);
        assert_eq!(deserialized.importance, 0.8);
    }

    #[test]
    fn test_memory_entry_construction() {
        let entry = sample_entry();
        assert_eq!(entry.id, "mem_001");
        assert_eq!(entry.content, "hello world");
        assert!(entry.embedding.is_none());
    }

    #[test]
    fn test_memory_entry_with_embedding() {
        let entry = MemoryEntry {
            id: "mem_002".into(),
            content: "embedded".into(),
            metadata: sample_metadata(),
            embedding: Some(vec![0.1, 0.2, 0.3]),
        };
        let emb = entry.embedding.unwrap();
        assert_eq!(emb.len(), 3);
        assert_eq!(emb[0], 0.1);
    }

    #[test]
    fn test_memory_entry_serde_roundtrip() {
        let entry = sample_entry();
        let json = serde_json::to_string(&entry).unwrap();
        let deserialized: MemoryEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.id, "mem_001");
        assert_eq!(deserialized.content, "hello world");
        assert!(deserialized.embedding.is_none());
    }

    #[test]
    fn test_memory_entry_with_embedding_serde() {
        let entry = MemoryEntry {
            id: "e1".into(),
            content: "c".into(),
            metadata: sample_metadata(),
            embedding: Some(vec![1.0, 2.0]),
        };
        let json = serde_json::to_string(&entry).unwrap();
        let deserialized: MemoryEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.embedding.unwrap(), vec![1.0, 2.0]);
    }

    struct SearchOnlyMemory(std::sync::atomic::AtomicUsize);

    #[async_trait]
    impl Memory for SearchOnlyMemory {
        async fn search(&self, _: String, _: usize) -> Result<Vec<SearchResult>> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Vec::new())
        }
        async fn store(&self, _: String, _: MemoryMetadata) -> Result<String> {
            unreachable!()
        }
        async fn get(&self, _: &str) -> Result<Option<MemoryEntry>> {
            unreachable!()
        }
        async fn delete(&self, _: &str) -> Result<()> {
            unreachable!()
        }
        async fn update(&self, _: &str, _: String, _: MemoryMetadata) -> Result<()> {
            unreachable!()
        }
        async fn count(&self) -> Result<usize> {
            unreachable!()
        }
        async fn clear(&self) -> Result<()> {
            unreachable!()
        }
    }

    #[tokio::test]
    async fn reviewed_recall_is_unavailable_without_backend_support() {
        let memory = SearchOnlyMemory(std::sync::atomic::AtomicUsize::new(0));
        let error = memory.recall("microduck".into(), 8).await.unwrap_err();
        assert!(matches!(error, crate::ClawError::Memory(ref message)
            if message == "reviewed memory recall is unavailable for this backend"));
        assert_eq!(memory.0.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(
            memory
                .search("microduck".into(), 8)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(memory.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn test_search_result_construction() {
        let sr = SearchResult {
            entry: sample_entry(),
            score: 0.95,
        };
        assert_eq!(sr.score, 0.95);
        assert_eq!(sr.entry.id, "mem_001");
    }

    #[test]
    fn test_search_result_serde_roundtrip() {
        let sr = SearchResult {
            entry: sample_entry(),
            score: 0.5,
        };
        let json = serde_json::to_string(&sr).unwrap();
        let deserialized: SearchResult = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.score, 0.5);
        assert_eq!(deserialized.entry.content, "hello world");
    }

    #[test]
    fn test_memory_entry_empty_content() {
        let entry = MemoryEntry {
            id: "empty".into(),
            content: "".into(),
            metadata: sample_metadata(),
            embedding: None,
        };
        assert!(entry.content.is_empty());
    }

    #[test]
    fn test_memory_entry_clone() {
        let entry = sample_entry();
        let cloned = entry.clone();
        assert_eq!(entry.id, cloned.id);
        assert_eq!(entry.content, cloned.content);
    }

    #[test]
    fn test_search_result_clone() {
        let sr = SearchResult {
            entry: sample_entry(),
            score: 0.7,
        };
        let cloned = sr.clone();
        assert_eq!(sr.score, cloned.score);
    }
}
