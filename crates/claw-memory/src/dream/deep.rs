//! Deep 阶段 - 晋升持久事实

use chrono::Utc;
use tracing::{debug, info};

use claw_api::{MemoryEntry, MemoryMetadata};

use super::{DreamSystem, Reflection};

impl DreamSystem {
    /// Deep 阶段：晋升重要记忆为长期记忆
    ///
    /// - 筛选重要性超过阈值的记忆
    /// - 从反思中提取值得持久化的洞察
    /// - 生成晋升的长期记忆条目
    pub fn deep_phase(
        &self,
        memories: &[MemoryEntry],
        reflections: &[Reflection],
    ) -> Vec<MemoryEntry> {
        info!("Dream: Deep 阶段 - 晋升持久事实");
        let mut promoted = Vec::new();

        // 晋升重要性超过阈值的记忆
        for entry in memories {
            if entry.metadata.importance >= self.config.promotion_threshold {
                let promoted_entry = Self::create_long_term_entry(entry);
                debug!(
                    "晋升记忆 {} (重要性: {})",
                    entry.id, entry.metadata.importance
                );
                promoted.push(promoted_entry);

                if promoted.len() >= self.config.max_promotions_per_cycle {
                    break;
                }
            }
        }

        // 从反思中提取持久化洞察
        for reflection in reflections {
            if reflection.importance >= self.config.promotion_threshold {
                let entry = MemoryEntry {
                    id: format!("reflection_{}", uuid::Uuid::new_v4()),
                    content: format!("[反思] {}", reflection.content),
                    metadata: MemoryMetadata {
                        source: "dream-rem".to_string(),
                        timestamp: Utc::now(),
                        tags: vec!["reflection".to_string(), "promoted".to_string()],
                        importance: reflection.importance,
                    },
                    embedding: None,
                };
                promoted.push(entry);

                if promoted.len() >= self.config.max_promotions_per_cycle {
                    break;
                }
            }
        }

        info!("Deep 阶段完成：晋升 {} 条记忆", promoted.len());
        promoted
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dream::{DreamConfig, Reflection, make_entry, noop_memory};

    #[test]
    fn test_deep_phase_promotes_important() {
        let system = DreamSystem::default_config(noop_memory());

        let memories = vec![
            make_entry("1", "important fact", 0.9, vec![]),
            make_entry("2", "less important", 0.3, vec![]),
            make_entry("3", "also important", 0.8, vec![]),
        ];

        let promoted = system.deep_phase(&memories, &[]);
        assert_eq!(promoted.len(), 2);
        assert!(promoted.iter().any(|e| e.content == "important fact"));
        assert!(promoted.iter().any(|e| e.content == "also important"));
    }

    #[test]
    fn test_deep_phase_adds_promoted_tags() {
        let system = DreamSystem::default_config(noop_memory());

        let memories = vec![make_entry("1", "important", 0.9, vec!["existing"])];

        let promoted = system.deep_phase(&memories, &[]);
        assert_eq!(promoted.len(), 1);

        let entry = &promoted[0];
        assert!(entry.metadata.tags.contains(&"promoted".to_string()));
        assert!(entry.metadata.tags.contains(&"long-term".to_string()));
        assert!(entry.metadata.tags.contains(&"existing".to_string()));
    }

    #[test]
    fn test_deep_phase_promotes_reflections() {
        let system = DreamSystem::default_config(noop_memory());

        let reflections = vec![
            Reflection {
                content: "valuable insight".to_string(),
                source_ids: vec!["1".to_string()],
                importance: 0.8,
                created_at: Utc::now(),
            },
            Reflection {
                content: "minor observation".to_string(),
                source_ids: vec!["2".to_string()],
                importance: 0.3,
                created_at: Utc::now(),
            },
        ];

        let promoted = system.deep_phase(&[], &reflections);
        assert_eq!(promoted.len(), 1);
        assert!(promoted[0].content.contains("[反思]"));
        assert!(promoted[0].content.contains("valuable insight"));
    }

    #[test]
    fn test_deep_phase_respects_max_limit() {
        let config = DreamConfig {
            max_promotions_per_cycle: 2,
            ..Default::default()
        };
        let system = DreamSystem::new(config, noop_memory());

        let memories: Vec<MemoryEntry> = (0..10)
            .map(|i| make_entry(&i.to_string(), &format!("important {}", i), 0.9, vec![]))
            .collect();

        let promoted = system.deep_phase(&memories, &[]);
        assert!(promoted.len() <= 2);
    }

    #[test]
    fn test_deep_phase_preserves_content() {
        let system = DreamSystem::default_config(noop_memory());

        let original = make_entry("1", "precious memory", 0.9, vec![]);
        let promoted = system.deep_phase(&[original], &[]);

        assert_eq!(promoted[0].content, "precious memory");
        assert_ne!(promoted[0].id, "1");
        assert!(promoted[0].metadata.source.contains("dream-promoted"));
    }
}
