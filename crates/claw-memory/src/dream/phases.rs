//! 梦境周期执行 - `run_cycle` 和 `write_back`

use chrono::Utc;
use tracing::{info, warn};

use claw_api::MemoryEntry;
use claw_api::MemoryMetadata;

use super::{DreamPhase, DreamResult, DreamSystem};

impl DreamSystem {
    /// 执行完整的梦境周期：Light → REM → Deep
    /// 结束后自动将结果写回 Memory 数据库
    pub async fn run_cycle(&self, memories: &[MemoryEntry]) -> DreamResult {
        let started_at = Utc::now();
        info!("开始梦境周期：{} 条记忆待处理", memories.len());

        let mut phases = Vec::new();

        phases.push(DreamPhase::Light);
        let (cleaned_ids, kept_memories) = self.light_phase(memories, started_at);

        phases.push(DreamPhase::Rem);
        let reflections = self.rem_phase(&kept_memories);

        phases.push(DreamPhase::Deep);
        let promoted_entries = self.deep_phase(&kept_memories, &reflections);

        let finished_at = Utc::now();

        let result = DreamResult {
            phases,
            cleaned_ids,
            reflections,
            promoted_entries,
            started_at,
            finished_at,
        };

        info!(
            "梦境周期完成：清理 {} 条，生成 {} 条反思，晋升 {} 条记忆，耗时 {:?}",
            result.cleaned_ids.len(),
            result.reflections.len(),
            result.promoted_entries.len(),
            result.duration()
        );

        // 将结果写回数据库
        self.write_back(&result).await;

        result
    }

    /// 将梦境周期结果写回 Memory 数据库
    ///
    /// Uses batch operations (`delete_batch` / `store_batch`) to minimize
    /// database round-trips. Each category (deletes, reflections, promoted
    /// entries) is written in a single batch call instead of N individual
    /// transactions.
    async fn write_back(&self, result: &DreamResult) {
        let mut stored = 0usize;
        let mut deleted = 0usize;
        let mut errors = 0usize;

        // 1. 删除被清理的记忆 (batch)
        if !result.cleaned_ids.is_empty() {
            match self.memory.delete_batch(&result.cleaned_ids).await {
                Ok(()) => deleted += result.cleaned_ids.len(),
                Err(e) => {
                    warn!("梦境写回：批量删除失败: {}", e);
                    errors += result.cleaned_ids.len();
                }
            }
        }

        // 2. 存储 REM 阶段生成的反思 (batch)
        let reflection_items: Vec<(String, MemoryMetadata)> = result
            .reflections
            .iter()
            .map(|reflection| {
                let metadata = MemoryMetadata {
                    source: "dream-rem".to_string(),
                    timestamp: reflection.created_at,
                    tags: vec!["reflection".to_string(), "dream".to_string()],
                    importance: reflection.importance,
                };
                (reflection.content.clone(), metadata)
            })
            .collect();

        if !reflection_items.is_empty() {
            let count = reflection_items.len();
            match self.memory.store_batch(reflection_items).await {
                Ok(_) => stored += count,
                Err(e) => {
                    warn!("梦境写回：批量存储反思失败: {}", e);
                    errors += count;
                }
            }
        }

        // 3. 存储 Deep 阶段晋升的长期记忆 (batch)
        let promoted_items: Vec<(String, MemoryMetadata)> = result
            .promoted_entries
            .iter()
            .map(|entry| (entry.content.clone(), entry.metadata.clone()))
            .collect();

        if !promoted_items.is_empty() {
            let count = promoted_items.len();
            match self.memory.store_batch(promoted_items).await {
                Ok(_) => stored += count,
                Err(e) => {
                    warn!("梦境写回：批量存储晋升记忆失败: {}", e);
                    errors += count;
                }
            }
        }

        info!(
            "梦境写回完成：存储 {} 条，删除 {} 条，失败 {} 条",
            stored, deleted, errors
        );
    }
}
