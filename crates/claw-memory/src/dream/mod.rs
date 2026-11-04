//! 梦境系统：light → REM → deep 三阶段记忆整理
//!
//! 模拟睡眠中的记忆巩固过程：
//! - **Light**: 整理短期记忆，删除重复/过期信息
//! - **REM**: 生成反思和关联
//! - **Deep**: 将重要信息晋升为长期记忆

use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

#[cfg(test)]
use claw_api::MemoryMetadata;
use claw_api::{Memory, MemoryEntry};

pub mod consolidation;
pub mod deep;
pub mod fingerprint;
pub mod light;
pub mod phases;
pub mod rem;

// ============================================================================
// 核心类型
// ============================================================================

/// 梦境阶段
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DreamPhase {
    Light,
    Rem,
    Deep,
}

impl std::fmt::Display for DreamPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DreamPhase::Light => write!(f, "Light"),
            DreamPhase::Rem => write!(f, "REM"),
            DreamPhase::Deep => write!(f, "Deep"),
        }
    }
}

/// 反思条目 - REM 阶段生成
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Reflection {
    /// Human-readable description of the reflection.
    pub content: String,
    /// IDs of the source memories that contributed to this reflection.
    pub source_ids: Vec<String>,
    /// Computed importance score (0.0–1.0).
    pub importance: f32,
    /// Timestamp when this reflection was generated.
    pub created_at: DateTime<Utc>,
}

/// 梦境周期结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DreamResult {
    /// The phases that were executed in this cycle.
    pub phases: Vec<DreamPhase>,
    /// IDs of memories that were cleaned (expired or deduplicated).
    pub cleaned_ids: Vec<String>,
    /// Reflections generated during the REM phase.
    pub reflections: Vec<Reflection>,
    /// Memories promoted to long-term storage during the Deep phase.
    pub promoted_entries: Vec<MemoryEntry>,
    /// Cycle start timestamp.
    pub started_at: DateTime<Utc>,
    /// Cycle completion timestamp.
    pub finished_at: DateTime<Utc>,
}

impl DreamResult {
    /// Returns the total wall-clock duration of the dream cycle.
    #[must_use]
    pub fn duration(&self) -> Duration {
        self.finished_at - self.started_at
    }

    /// Returns `true` if any memories were cleaned, reflected, or promoted.
    #[must_use]
    pub fn has_changes(&self) -> bool {
        !self.cleaned_ids.is_empty()
            || !self.reflections.is_empty()
            || !self.promoted_entries.is_empty()
    }
}

/// 记忆条目的生命周期状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MemoryLifecycle {
    /// Recently created, high recall value.
    Fresh,
    /// Accessed multiple times, consolidated.
    Mature,
    /// Not accessed recently, may be pruned.
    Aging,
    /// Past expiry threshold, candidate for deletion.
    Expired,
}

// ============================================================================
// DreamSystem 配置
// ============================================================================

/// 梦境系统配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DreamConfig {
    /// 短期记忆过期时间 (小时)
    pub short_term_expiry_hours: i64,
    /// 记忆晋升的重要性阈值 (0.0-1.0)
    pub promotion_threshold: f32,
    /// 重复内容相似度阈值 (用于去重)
    pub dedup_similarity_threshold: f32,
    /// 每个周期最大反思数量
    pub max_reflections_per_cycle: usize,
    /// 每个周期最大晋升数量
    pub max_promotions_per_cycle: usize,
}

impl Default for DreamConfig {
    fn default() -> Self {
        Self {
            short_term_expiry_hours: 24,
            promotion_threshold: 0.7,
            dedup_similarity_threshold: 0.9,
            max_reflections_per_cycle: 10,
            max_promotions_per_cycle: 20,
        }
    }
}

// ============================================================================
// DreamSystem 核心
// ============================================================================

/// 梦境系统 - 管理记忆的生命周期 (Light → REM → Deep)
pub struct DreamSystem {
    config: DreamConfig,
    memory: Arc<dyn Memory>,
}

impl DreamSystem {
    /// Create a new dream system with the given configuration and memory backend.
    #[must_use]
    pub fn new(config: DreamConfig, memory: Arc<dyn Memory>) -> Self {
        Self { config, memory }
    }

    /// Create a new dream system with default configuration.
    #[must_use]
    pub fn default_config(memory: Arc<dyn Memory>) -> Self {
        Self::new(DreamConfig::default(), memory)
    }

    /// Returns a reference to the dream configuration.
    #[must_use]
    pub fn config(&self) -> &DreamConfig {
        &self.config
    }

    // run_cycle、write_back 已拆分到 phases.rs
    // 辅助方法已拆分到 consolidation.rs、fingerprint.rs
}
// ============================================================================
// 测试工具与核心测试
// ============================================================================

#[cfg(test)]
pub(crate) fn make_entry(id: &str, content: &str, importance: f32, tags: Vec<&str>) -> MemoryEntry {
    MemoryEntry {
        id: id.to_string(),
        content: content.to_string(),
        metadata: MemoryMetadata {
            source: "test".to_string(),
            timestamp: Utc::now(),
            tags: tags.into_iter().map(|s| s.to_string()).collect(),
            importance,
        },
        embedding: None,
    }
}

#[cfg(test)]
pub(crate) fn make_entry_with_time(
    id: &str,
    content: &str,
    importance: f32,
    timestamp: DateTime<Utc>,
) -> MemoryEntry {
    MemoryEntry {
        id: id.to_string(),
        content: content.to_string(),
        metadata: MemoryMetadata {
            source: "test".to_string(),
            timestamp,
            tags: vec![],
            importance,
        },
        embedding: None,
    }
}

#[cfg(test)]
pub(crate) fn noop_memory() -> Arc<dyn Memory> {
    use async_trait::async_trait;
    use claw_api::{Result, SearchResult};

    struct NoopMemory;

    #[async_trait]
    impl Memory for NoopMemory {
        async fn store(&self, _content: String, _metadata: MemoryMetadata) -> Result<String> {
            Ok("noop-id".to_string())
        }
        async fn search(&self, _query: String, _limit: usize) -> Result<Vec<SearchResult>> {
            Ok(vec![])
        }
        async fn get(&self, _id: &str) -> Result<Option<MemoryEntry>> {
            Ok(None)
        }
        async fn delete(&self, _id: &str) -> Result<()> {
            Ok(())
        }
        async fn update(
            &self,
            _id: &str,
            _content: String,
            _metadata: MemoryMetadata,
        ) -> Result<()> {
            Ok(())
        }
        async fn count(&self) -> Result<usize> {
            Ok(0)
        }
        async fn clear(&self) -> Result<()> {
            Ok(())
        }
    }

    Arc::new(NoopMemory)
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use claw_api::{Result, SearchResult};
    use std::sync::Mutex;

    /// 记录写回操作的 Memory 实现，用于验证写回行为
    #[derive(Clone)]
    struct RecordingMemory {
        stored: Arc<Mutex<Vec<(String, MemoryMetadata)>>>,
        deleted: Arc<Mutex<Vec<String>>>,
    }

    impl RecordingMemory {
        fn new() -> Self {
            Self {
                stored: Arc::new(Mutex::new(Vec::new())),
                deleted: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn stored_entries(&self) -> Vec<(String, MemoryMetadata)> {
            self.stored.lock().unwrap().clone()
        }

        fn deleted_ids(&self) -> Vec<String> {
            self.deleted.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl Memory for RecordingMemory {
        async fn store(&self, content: String, metadata: MemoryMetadata) -> Result<String> {
            self.stored.lock().unwrap().push((content, metadata));
            Ok("recorded-id".to_string())
        }
        async fn search(&self, _query: String, _limit: usize) -> Result<Vec<SearchResult>> {
            Ok(vec![])
        }
        async fn get(&self, _id: &str) -> Result<Option<MemoryEntry>> {
            Ok(None)
        }
        async fn delete(&self, id: &str) -> Result<()> {
            self.deleted.lock().unwrap().push(id.to_string());
            Ok(())
        }
        async fn update(
            &self,
            _id: &str,
            _content: String,
            _metadata: MemoryMetadata,
        ) -> Result<()> {
            Ok(())
        }
        async fn count(&self) -> Result<usize> {
            Ok(0)
        }
        async fn clear(&self) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn test_dream_phase_display() {
        assert_eq!(DreamPhase::Light.to_string(), "Light");
        assert_eq!(DreamPhase::Rem.to_string(), "REM");
        assert_eq!(DreamPhase::Deep.to_string(), "Deep");
    }

    #[test]
    fn test_dream_phase_equality() {
        assert_eq!(DreamPhase::Light, DreamPhase::Light);
        assert_ne!(DreamPhase::Light, DreamPhase::Rem);
        assert_ne!(DreamPhase::Rem, DreamPhase::Deep);
    }

    #[test]
    fn test_dream_phase_clone() {
        let phase = DreamPhase::Light;
        let cloned = phase;
        assert_eq!(phase, cloned);
    }

    #[test]
    fn test_default_config() {
        let config = DreamConfig::default();
        assert_eq!(config.short_term_expiry_hours, 24);
        assert_eq!(config.promotion_threshold, 0.7);
        assert_eq!(config.max_reflections_per_cycle, 10);
        assert_eq!(config.max_promotions_per_cycle, 20);
    }

    #[test]
    fn test_dream_result_has_changes() {
        let result = DreamResult {
            phases: vec![DreamPhase::Light],
            cleaned_ids: vec!["1".to_string()],
            reflections: vec![],
            promoted_entries: vec![],
            started_at: Utc::now(),
            finished_at: Utc::now(),
        };
        assert!(result.has_changes());
    }

    #[test]
    fn test_dream_result_no_changes() {
        let now = Utc::now();
        let result = DreamResult {
            phases: vec![DreamPhase::Light],
            cleaned_ids: vec![],
            reflections: vec![],
            promoted_entries: vec![],
            started_at: now,
            finished_at: now,
        };
        assert!(!result.has_changes());
    }

    #[test]
    fn test_dream_result_duration() {
        let start = Utc::now();
        let end = start + Duration::milliseconds(1500);
        let result = DreamResult {
            phases: vec![DreamPhase::Light],
            cleaned_ids: vec![],
            reflections: vec![],
            promoted_entries: vec![],
            started_at: start,
            finished_at: end,
        };
        assert!(result.duration().num_milliseconds() >= 1500);
    }

    #[test]
    fn test_memory_lifecycle_equality() {
        assert_eq!(MemoryLifecycle::Fresh, MemoryLifecycle::Fresh);
        assert_ne!(MemoryLifecycle::Fresh, MemoryLifecycle::Expired);
    }

    #[tokio::test]
    async fn test_dream_system_default() {
        let system = DreamSystem::default_config(noop_memory());
        assert_eq!(system.config().short_term_expiry_hours, 24);
        assert_eq!(system.config().promotion_threshold, 0.7);
    }

    #[tokio::test]
    async fn test_run_cycle_full() {
        let system = DreamSystem::default_config(noop_memory());
        let memories = vec![
            make_entry("1", "Rust ownership", 0.8, vec!["rust"]),
            make_entry("2", "Rust borrowing", 0.9, vec!["rust"]),
            make_entry("3", "random thought", 0.2, vec!["misc"]),
            make_entry("4", "duplicate content", 0.3, vec![]),
            make_entry("5", "duplicate content", 0.5, vec![]),
        ];
        let result = system.run_cycle(&memories).await;

        assert_eq!(result.phases.len(), 3);
        assert_eq!(result.phases[0], DreamPhase::Light);
        assert_eq!(result.phases[1], DreamPhase::Rem);
        assert_eq!(result.phases[2], DreamPhase::Deep);
        assert!(result.has_changes());
        assert!(result.cleaned_ids.contains(&"4".to_string()));
        assert!(!result.reflections.is_empty());
        assert!(!result.promoted_entries.is_empty());
        assert!(result.finished_at >= result.started_at);
    }

    #[tokio::test]
    async fn test_run_cycle_empty_memories() {
        let system = DreamSystem::default_config(noop_memory());
        let result = system.run_cycle(&[]).await;
        assert_eq!(result.phases.len(), 3);
        assert!(result.cleaned_ids.is_empty());
        assert!(result.reflections.is_empty());
        assert!(result.promoted_entries.is_empty());
    }

    #[tokio::test]
    async fn test_run_cycle_preserves_important() {
        let system = DreamSystem::default_config(noop_memory());
        let memories = vec![
            make_entry("1", "critical knowledge", 0.95, vec!["important"]),
            make_entry("2", "related knowledge", 0.85, vec!["important"]),
        ];
        let result = system.run_cycle(&memories).await;

        assert!(result.cleaned_ids.is_empty());
        assert!(!result.reflections.is_empty());
        assert!(result.promoted_entries.len() >= 2);
        assert!(
            result
                .promoted_entries
                .iter()
                .any(|e| e.content == "critical knowledge")
        );
        assert!(
            result
                .promoted_entries
                .iter()
                .any(|e| e.content == "related knowledge")
        );
    }

    #[tokio::test]
    async fn test_run_cycle_low_importance_not_promoted() {
        let system = DreamSystem::default_config(noop_memory());
        let memories = vec![
            make_entry("1", "trivial note A", 0.1, vec!["low"]),
            make_entry("2", "trivial note B", 0.2, vec!["low"]),
        ];
        let result = system.run_cycle(&memories).await;
        assert!(result.promoted_entries.is_empty());
    }

    #[test]
    fn test_content_fingerprint_unicode_safety() {
        // 中文字符串不应 panic
        let chinese =
            "这是一段很长的中文内容，用于测试多字节字符的截断是否安全。不会在字符边界处panic。";
        let result = DreamSystem::content_fingerprint(chinese);
        assert!(!result.is_empty());

        // 超长中文字符串截断
        let long_chinese: String = "中文测试".repeat(100);
        let result = DreamSystem::content_fingerprint(&long_chinese);
        assert!(result.chars().count() <= 100);

        // 混合多字节字符
        let mixed = "Hello世界🦀日本語テスト";
        let result = DreamSystem::content_fingerprint(mixed);
        assert!(!result.is_empty());
    }

    #[tokio::test]
    async fn test_run_cycle_writeback_stores_reflections_and_promoted() {
        let recorder = RecordingMemory::new();
        let system = DreamSystem::default_config(Arc::new(recorder.clone()));
        let memories = vec![
            make_entry("1", "important knowledge", 0.9, vec!["topic"]),
            make_entry("2", "related knowledge", 0.85, vec!["topic"]),
        ];
        let _result = system.run_cycle(&memories).await;

        let stored = recorder.stored_entries();
        // 应有反思条目和晋升条目被存储
        assert!(!stored.is_empty(), "run_cycle 应将反思和晋升条目写回数据库");

        // 验证反思条目有正确的 source
        let reflections: Vec<_> = stored
            .iter()
            .filter(|(_, m)| m.source == "dream-rem")
            .collect();
        assert!(!reflections.is_empty(), "应有反思条目被存储");
        assert!(
            reflections
                .iter()
                .all(|(_, m)| m.tags.contains(&"reflection".to_string())),
            "反思条目应有 reflection 标签"
        );

        // 验证晋升条目有正确的 source
        let promoted: Vec<_> = stored
            .iter()
            .filter(|(_, m)| m.source.starts_with("dream-promoted:"))
            .collect();
        assert!(!promoted.is_empty(), "应有晋升条目被存储");
    }

    #[tokio::test]
    async fn test_run_cycle_writeback_deletes_cleaned_ids() {
        let recorder = RecordingMemory::new();
        let system = DreamSystem::default_config(Arc::new(recorder.clone()));
        let now = Utc::now();
        let old_time = now - Duration::hours(48);
        let memories = vec![
            make_entry_with_time("old-1", "expired memory", 0.5, old_time),
            make_entry("new-1", "fresh memory", 0.5, vec![]),
        ];
        let _result = system.run_cycle(&memories).await;

        let deleted = recorder.deleted_ids();
        assert!(
            deleted.contains(&"old-1".to_string()),
            "过期记忆 old-1 应被删除，实际删除列表: {:?}",
            deleted
        );
    }

    #[tokio::test]
    async fn test_run_cycle_writeback_empty_memories() {
        let recorder = RecordingMemory::new();
        let system = DreamSystem::default_config(Arc::new(recorder.clone()));
        let _result = system.run_cycle(&[]).await;

        // 空输入不应产生任何写回
        assert!(recorder.stored_entries().is_empty());
        assert!(recorder.deleted_ids().is_empty());
    }
}
