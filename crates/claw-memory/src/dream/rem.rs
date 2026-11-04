//! REM 阶段 - 生成反思

use chrono::Utc;
use tracing::info;

use claw_api::MemoryEntry;

use super::{DreamSystem, Reflection};

impl DreamSystem {
    /// REM 阶段：生成反思和关联
    ///
    /// - 从记忆中提取主题聚类
    /// - 基于聚类生成反思条目
    /// - 关联相关记忆
    pub fn rem_phase(&self, memories: &[MemoryEntry]) -> Vec<Reflection> {
        info!("Dream: REM 阶段 - 生成反思");
        let mut reflections = Vec::new();

        // 按标签聚类记忆
        let clusters = Self::cluster_by_tags(memories);

        for (tag, entries) in &clusters {
            if entries.len() < 2 {
                continue;
            }

            #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
            let avg_importance: f32 =
                (f64::from(entries.iter().map(|e| e.metadata.importance).sum::<f32>())
                    / entries.len() as f64) as f32;

            let source_ids: Vec<String> = entries.iter().map(|e| e.id.clone()).collect();
            let content = Self::generate_reflection_content(tag, entries);

            reflections.push(Reflection {
                content,
                source_ids,
                importance: avg_importance,
                created_at: Utc::now(),
            });

            if reflections.len() >= self.config.max_reflections_per_cycle {
                break;
            }
        }

        // 如果没有标签聚类，尝试基于内容相似度生成反思
        if reflections.is_empty() && memories.len() >= 2 {
            let content_groups = Self::group_by_similarity(memories);
            for group in content_groups {
                if group.len() >= 2 {
                    let source_ids: Vec<String> = group.iter().map(|e| e.id.clone()).collect();
                    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
                    let avg_importance: f32 =
                        (f64::from(group.iter().map(|e| e.metadata.importance).sum::<f32>())
                            / group.len() as f64) as f32;

                    let content = Self::generate_similarity_reflection(&group);
                    reflections.push(Reflection {
                        content,
                        source_ids,
                        importance: avg_importance,
                        created_at: Utc::now(),
                    });

                    if reflections.len() >= self.config.max_reflections_per_cycle {
                        break;
                    }
                }
            }
        }

        info!("REM 阶段完成：生成 {} 条反思", reflections.len());
        reflections
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dream::{DreamConfig, make_entry, noop_memory};

    #[test]
    fn test_rem_phase_generates_reflections_from_tags() {
        let system = DreamSystem::default_config(noop_memory());

        let memories = vec![
            make_entry("1", "learned Rust basics", 0.6, vec!["rust"]),
            make_entry("2", "Rust ownership model", 0.7, vec!["rust"]),
            make_entry("3", "Python scripting", 0.5, vec!["python"]),
        ];

        let reflections = system.rem_phase(&memories);
        assert!(!reflections.is_empty());
        let rust_reflection = reflections.iter().find(|r| r.content.contains("rust"));
        assert!(rust_reflection.is_some());
        assert_eq!(rust_reflection.unwrap().source_ids.len(), 2);
    }

    #[test]
    fn test_rem_phase_skips_single_clusters() {
        let system = DreamSystem::default_config(noop_memory());

        let memories = vec![
            make_entry("1", "unique topic A", 0.5, vec!["tag_a"]),
            make_entry("2", "unique topic B", 0.5, vec!["tag_b"]),
        ];

        let reflections = system.rem_phase(&memories);
        assert!(reflections.is_empty());
    }

    #[test]
    fn test_rem_phase_respects_max_limit() {
        let config = DreamConfig {
            max_reflections_per_cycle: 2,
            ..Default::default()
        };
        let system = DreamSystem::new(config, noop_memory());

        let memories: Vec<MemoryEntry> = (0..10)
            .map(|i| {
                make_entry(
                    &i.to_string(),
                    &format!("memory {}", i),
                    0.5,
                    vec![&format!("tag_{}", i % 3)],
                )
            })
            .collect();

        let reflections = system.rem_phase(&memories);
        assert!(reflections.len() <= 2);
    }

    #[test]
    fn test_rem_phase_empty_memories() {
        let system = DreamSystem::default_config(noop_memory());
        let reflections = system.rem_phase(&[]);
        assert!(reflections.is_empty());
    }

    #[test]
    fn test_rem_phase_reflection_has_source_ids() {
        let system = DreamSystem::default_config(noop_memory());

        let memories = vec![
            make_entry("m1", "topic A entry 1", 0.5, vec!["shared"]),
            make_entry("m2", "topic A entry 2", 0.6, vec!["shared"]),
        ];

        let reflections = system.rem_phase(&memories);
        assert_eq!(reflections.len(), 1);
        let reflection = &reflections[0];
        assert!(reflection.source_ids.contains(&"m1".to_string()));
        assert!(reflection.source_ids.contains(&"m2".to_string()));
        assert!(reflection.importance > 0.0);
    }
}
