pub const SESSION_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_sessions_created_at ON sessions (created_at)",
    "CREATE INDEX IF NOT EXISTS idx_sessions_updated_at ON sessions (updated_at)",
];

pub const MEMORY_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_memories_created_at ON memories (created_at)",
    "CREATE INDEX IF NOT EXISTS idx_memories_source ON memories (source)",
    "CREATE INDEX IF NOT EXISTS idx_memories_importance ON memories (importance)",
    "CREATE INDEX IF NOT EXISTS idx_memories_timestamp ON memories (timestamp)",
    "CREATE INDEX IF NOT EXISTS idx_memories_source_importance ON memories (source, importance)",
    "CREATE INDEX IF NOT EXISTS idx_memories_source_timestamp ON memories (source, timestamp DESC)",
];

#[cfg(test)] // 生产代码未引用（sqlite.rs 单独使用 MEMORY_INDEXES），仅本文件测试使用
pub const ALL_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_sessions_created_at ON sessions (created_at)",
    "CREATE INDEX IF NOT EXISTS idx_sessions_updated_at ON sessions (updated_at)",
    "CREATE INDEX IF NOT EXISTS idx_memories_created_at ON memories (created_at)",
    "CREATE INDEX IF NOT EXISTS idx_memories_source ON memories (source)",
    "CREATE INDEX IF NOT EXISTS idx_memories_importance ON memories (importance)",
    "CREATE INDEX IF NOT EXISTS idx_memories_timestamp ON memories (timestamp)",
    "CREATE INDEX IF NOT EXISTS idx_memories_source_importance ON memories (source, importance)",
    "CREATE INDEX IF NOT EXISTS idx_memories_source_timestamp ON memories (source, timestamp DESC)",
];

/// 迁移语句：为 memories 表添加结构化列
/// 这些列从 metadata JSON 中提取频繁查询的字段
pub const MEMORY_MIGRATIONS: &[&str] = &[
    "ALTER TABLE memories ADD COLUMN source TEXT DEFAULT ''",
    "ALTER TABLE memories ADD COLUMN timestamp TIMESTAMP DEFAULT CURRENT_TIMESTAMP",
    "ALTER TABLE memories ADD COLUMN importance REAL DEFAULT 0.0",
];

/// 从现有 JSON 数据回填结构化列
/// 使用 `SQLite` `json_extract` 函数从 metadata JSON 中提取字段
pub const MEMORY_BACKFILL: &str = r"
UPDATE memories
SET
    source = json_extract(metadata, '$.source'),
    timestamp = json_extract(metadata, '$.timestamp'),
    importance = json_extract(metadata, '$.importance')
WHERE source = '' OR source IS NULL
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_index_count() {
        assert!(ALL_INDEXES.len() >= 8, "应至少有 8 个索引");
    }

    #[test]
    fn test_all_indexes_use_if_not_exists() {
        for index in ALL_INDEXES {
            assert!(
                index.contains("IF NOT EXISTS"),
                "索引应使用 IF NOT EXISTS: {}",
                index
            );
        }
    }

    #[test]
    fn test_index_naming_convention() {
        for index in ALL_INDEXES {
            assert!(
                index.contains("idx_"),
                "索引应遵循 idx_{{table}}_{{column}} 命名规范: {}",
                index
            );
        }
    }

    #[test]
    fn test_indexes_are_create_index_statements() {
        for index in ALL_INDEXES {
            assert!(
                index.starts_with("CREATE INDEX"),
                "应为 CREATE INDEX 语句: {}",
                index
            );
        }
    }
}
