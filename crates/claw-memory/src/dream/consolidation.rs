//! 记忆整理辅助方法 - 分组、聚类、反思生成、长期记忆创建

use std::collections::HashMap;

use chrono::Utc;

use claw_api::{MemoryEntry, MemoryMetadata};

use super::DreamSystem;

impl DreamSystem {
    /// 按内容相似度分组记忆（简单哈希实现）
    pub(super) fn group_by_similarity(memories: &[MemoryEntry]) -> Vec<Vec<MemoryEntry>> {
        let mut groups: HashMap<String, Vec<MemoryEntry>> = HashMap::new();
        for entry in memories {
            let key = Self::content_fingerprint(&entry.content);
            groups.entry(key).or_default().push(entry.clone());
        }
        groups.into_values().collect()
    }

    /// 按标签聚类记忆
    pub(super) fn cluster_by_tags(memories: &[MemoryEntry]) -> HashMap<String, Vec<MemoryEntry>> {
        let mut clusters: HashMap<String, Vec<MemoryEntry>> = HashMap::new();
        for entry in memories {
            Self::add_entry_to_tag_clusters(&mut clusters, entry);
        }
        clusters
    }

    fn add_entry_to_tag_clusters(
        clusters: &mut HashMap<String, Vec<MemoryEntry>>,
        entry: &MemoryEntry,
    ) {
        if entry.metadata.tags.is_empty() {
            clusters
                .entry("_untagged".to_string())
                .or_default()
                .push(entry.clone());
        } else {
            for tag in &entry.metadata.tags {
                clusters.entry(tag.clone()).or_default().push(entry.clone());
            }
        }
    }

    /// 生成标签聚类的反思内容
    pub(super) fn generate_reflection_content(tag: &str, entries: &[MemoryEntry]) -> String {
        let count = entries.len();
        #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
        let avg_importance: f32 =
            (f64::from(entries.iter().map(|e| e.metadata.importance).sum::<f32>()) / count as f64)
                as f32;
        let topics: Vec<&str> = entries.iter().map(|e| e.content.as_str()).take(3).collect();
        let topic_summary = topics.join("; ");
        format!(
            "关于「{tag}」的记忆聚类：共 {count} 条相关记忆，平均重要性 {avg_importance:.1}。主题包括：{topic_summary}"
        )
    }

    /// 生成相似度聚类的反思内容
    pub(super) fn generate_similarity_reflection(entries: &[MemoryEntry]) -> String {
        let count = entries.len();
        let sample = entries
            .first()
            .map(|e| {
                // Truncate to 50 chars (not bytes) for UTF-8 safety.
                let char_count = e.content.chars().count();
                if char_count > 50 {
                    let truncated: String = e.content.chars().take(50).collect();
                    format!("{truncated}...")
                } else {
                    e.content.clone()
                }
            })
            .unwrap_or_default();
        format!("发现 {count} 条相似记忆，内容主题相关：{sample}")
    }

    /// 创建长期记忆条目
    pub(super) fn create_long_term_entry(entry: &MemoryEntry) -> MemoryEntry {
        let mut new_tags = entry.metadata.tags.clone();
        if !new_tags.contains(&"promoted".to_string()) {
            new_tags.push("promoted".to_string());
        }
        if !new_tags.contains(&"long-term".to_string()) {
            new_tags.push("long-term".to_string());
        }
        MemoryEntry {
            id: format!("lt_{}", uuid::Uuid::new_v4()),
            content: entry.content.clone(),
            metadata: MemoryMetadata {
                source: format!("dream-promoted:{}", entry.id),
                timestamp: Utc::now(),
                tags: new_tags,
                importance: entry.metadata.importance,
            },
            embedding: None,
        }
    }
}
