//! Light 阶段 - 整理短期记忆

use chrono::{DateTime, Duration, Utc};
use tracing::{debug, info};

use claw_api::MemoryEntry;

use super::DreamSystem;

impl DreamSystem {
    /// Light 阶段：整理短期记忆
    ///
    /// - 删除过期记忆
    /// - 删除重复/高度相似的记忆（保留重要性更高的）
    /// - 返回被清理的记忆 ID 列表和保留的记忆列表
    ///
    pub fn light_phase(
        &self,
        memories: &[MemoryEntry],
        now: DateTime<Utc>,
    ) -> (Vec<String>, Vec<MemoryEntry>) {
        info!("Dream: Light phase - 整理短期记忆");
        let mut cleaned_ids = Vec::new();
        let mut kept: Vec<MemoryEntry> = Vec::new();

        // 第一步：过滤过期记忆
        let expiry_cutoff = now - Duration::hours(self.config.short_term_expiry_hours);
        let mut valid: Vec<MemoryEntry> = Vec::new();

        for entry in memories {
            if entry.metadata.timestamp < expiry_cutoff {
                debug!(
                    "清理过期记忆: {} (创建于 {})",
                    entry.id, entry.metadata.timestamp
                );
                cleaned_ids.push(entry.id.clone());
            } else {
                valid.push(entry.clone());
            }
        }

        // 第二步：去重（保留重要性更高的）
        let groups = Self::group_by_similarity(&valid);
        for group in groups {
            if group.is_empty() {
                continue;
            }
            if group.len() == 1 {
                kept.extend(group);
            } else {
                let mut sorted = group;
                sorted.sort_by(|a, b| {
                    b.metadata
                        .importance
                        .partial_cmp(&a.metadata.importance)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });

                let best = sorted.remove(0);
                debug!(
                    "去重：保留 {} (重要性: {})，清理 {} 个重复记忆",
                    best.id,
                    best.metadata.importance,
                    sorted.len()
                );
                cleaned_ids.extend(sorted.iter().map(|e| e.id.clone()));
                kept.push(best);
            }
        }

        info!(
            "Light 阶段完成：清理 {} 条记忆，保留 {} 条",
            cleaned_ids.len(),
            kept.len()
        );
        (cleaned_ids, kept)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dream::{make_entry, make_entry_with_time, noop_memory};

    #[test]
    fn test_light_phase_removes_expired() {
        let system = DreamSystem::default_config(noop_memory());
        let now = Utc::now();

        let old_time = now - Duration::hours(48);
        let memories = vec![
            make_entry_with_time("1", "old memory", 0.5, old_time),
            make_entry("2", "recent memory", 0.5, vec![]),
        ];

        let (cleaned, kept) = system.light_phase(&memories, now);
        assert_eq!(cleaned.len(), 1);
        assert_eq!(cleaned[0], "1");
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].id, "2");
    }

    #[test]
    fn test_light_phase_keeps_fresh() {
        let system = DreamSystem::default_config(noop_memory());
        let now = Utc::now();

        let memories = vec![
            make_entry("1", "fresh memory A", 0.5, vec![]),
            make_entry("2", "fresh memory B", 0.5, vec![]),
        ];

        let (cleaned, kept) = system.light_phase(&memories, now);
        assert!(cleaned.is_empty());
        assert_eq!(kept.len(), 2);
    }

    #[test]
    fn test_light_phase_dedup_keeps_highest_importance() {
        let system = DreamSystem::default_config(noop_memory());
        let now = Utc::now();

        let memories = vec![
            make_entry("1", "duplicate content", 0.3, vec![]),
            make_entry("2", "duplicate content", 0.8, vec![]),
            make_entry("3", "unique content", 0.5, vec![]),
        ];

        let (cleaned, kept) = system.light_phase(&memories, now);
        assert!(cleaned.contains(&"1".to_string()));
        assert_eq!(kept.len(), 2);
        assert!(
            kept.iter()
                .any(|e| e.id == "2" && e.metadata.importance == 0.8)
        );
    }

    #[test]
    fn test_light_phase_empty_input() {
        let system = DreamSystem::default_config(noop_memory());
        let now = Utc::now();

        let memories: Vec<MemoryEntry> = vec![];
        let (cleaned, kept) = system.light_phase(&memories, now);
        assert!(cleaned.is_empty());
        assert!(kept.is_empty());
    }

    #[test]
    fn test_light_phase_all_expired() {
        let system = DreamSystem::default_config(noop_memory());
        let now = Utc::now();
        let old = now - Duration::hours(48);

        let memories = vec![
            make_entry_with_time("1", "old A", 0.5, old),
            make_entry_with_time("2", "old B", 0.5, old),
        ];

        let (cleaned, kept) = system.light_phase(&memories, now);
        assert_eq!(cleaned.len(), 2);
        assert!(kept.is_empty());
    }
}
