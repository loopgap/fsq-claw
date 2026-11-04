#![cfg(feature = "sqlite")]

use async_trait::async_trait;
use claw_api::{Memory, MemoryEntry, MemoryMetadata, Result, SearchResult};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Sqlite, SqlitePool};
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;
use tokio::sync::{Mutex, RwLock};
use tracing::{debug, warn};

/// 批量插入的记录类型
type MemoryInsertTuple = (String, String, String, String, String, f64);
const MAX_SEARCH_RESULTS: usize = 1_000;

/// `SQLite`-backed memory store with full-text search and batch operations.
///
/// Uses FTS5 for full-text search and supports batch inserts/deletes via
/// transaction-wrapped chunked operations for high throughput.
pub struct SqliteMemory {
    pool: RwLock<Option<SqlitePool>>,
    #[cfg(windows)]
    database_path: Option<PathBuf>,
    write_gate: Mutex<()>,
}

impl SqliteMemory {
    /// Create a new `SQLite` memory store with default pool size.
    ///
    /// # Errors
    ///
    /// Returns an error if the database connection or schema initialization fails.
    pub async fn new(database_url: &str) -> Result<Self> {
        Self::with_pool_size(database_url, 4).await
    }

    /// Create a new `SQLite` memory store with a specific pool size.
    /// Use a small pool (2-4) for embedded devices to reduce memory usage.
    ///
    /// # Errors
    ///
    /// Returns an error if the database connection or schema initialization fails.
    pub async fn with_pool_size(database_url: &str, max_connections: u32) -> Result<Self> {
        let max_connections = max_connections.clamp(1, 8);
        let options = SqliteConnectOptions::from_str(database_url)
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(max_connections)
            .connect_with(options)
            .await
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        Self::initialize(pool, None).await
    }

    /// Open a file-backed memory database without constructing a SQLite URL.
    /// This preserves spaces and URL-significant characters in platform paths.
    pub async fn open(database_path: &Path, max_connections: u32) -> Result<Self> {
        let options = SqliteConnectOptions::new()
            .filename(database_path)
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(max_connections.clamp(1, 8))
            .connect_with(options)
            .await
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        Self::initialize(pool, Some(database_path)).await
    }

    async fn initialize(pool: SqlitePool, database_path: Option<&Path>) -> Result<Self> {
        #[cfg(not(windows))]
        let _ = database_path;
        let initialization: Result<()> = async {
            for pragma in [
            "PRAGMA journal_mode=WAL",
            "PRAGMA synchronous=FULL",
            "PRAGMA busy_timeout=5000",
            "PRAGMA foreign_keys=ON",
        ] {
            sqlx::query(pragma)
                .execute(&pool)
                .await
                .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;
        }

        sqlx::query(
            r"
            CREATE TABLE IF NOT EXISTS memories (
                id TEXT PRIMARY KEY,
                content TEXT NOT NULL,
                metadata TEXT NOT NULL,
                embedding BLOB,
                created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                source TEXT DEFAULT '',
                timestamp TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                importance REAL DEFAULT 0.0
            )
            ",
        )
        .execute(&pool)
        .await
        .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        sqlx::query(
            r"
            CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
                content,
                content='memories',
                content_rowid='rowid'
            )
            ",
        )
        .execute(&pool)
        .await
        .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        sqlx::query(
            r"
            CREATE TRIGGER IF NOT EXISTS memories_ai AFTER INSERT ON memories BEGIN
                INSERT INTO memories_fts(rowid, content) VALUES (new.rowid, new.content);
            END
            ",
        )
        .execute(&pool)
        .await
        .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        sqlx::query(
            r"
            CREATE TRIGGER IF NOT EXISTS memories_ad AFTER DELETE ON memories BEGIN
                INSERT INTO memories_fts(memories_fts, rowid, content) VALUES('delete', old.rowid, old.content);
            END
            ",
        )
        .execute(&pool)
        .await
        .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        sqlx::query(
            r"
            CREATE TRIGGER IF NOT EXISTS memories_au AFTER UPDATE ON memories BEGIN
                INSERT INTO memories_fts(memories_fts, rowid, content) VALUES('delete', old.rowid, old.content);
                INSERT INTO memories_fts(rowid, content) VALUES (new.rowid, new.content);
            END
            ",
        )
        .execute(&pool)
        .await
        .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

            Self::run_migrations(&pool).await?;
            Ok(())
        }
        .await;

        if let Err(error) = initialization {
            // Dropping a SQLx pool only starts background close. Await it so a
            // failed open never leaves the database locked during recovery on
            // Windows.
            pool.close().await;
            return Err(error);
        }

        Ok(Self {
            pool: RwLock::new(Some(pool)),
            #[cfg(windows)]
            database_path: database_path.map(Path::to_path_buf),
            write_gate: Mutex::new(()),
        })
    }

    async fn active_pool(&self) -> Result<SqlitePool> {
        self.pool
            .read()
            .await
            .clone()
            .ok_or_else(|| claw_api::ClawError::Memory("SQLite memory is closed".to_string()))
    }

    /// Run SQLite's bounded integrity check.
    pub async fn quick_check(&self) -> Result<()> {
        let pool = self.active_pool().await?;
        let rows: Vec<(String,)> = sqlx::query_as("PRAGMA quick_check")
            .fetch_all(&pool)
            .await
            .map_err(|error| claw_api::ClawError::Memory(error.to_string()))?;
        if rows.len() == 1 && rows[0].0.eq_ignore_ascii_case("ok") {
            Ok(())
        } else {
            Err(claw_api::ClawError::Memory(format!(
                "SQLite quick_check failed: {}",
                rows.into_iter()
                    .map(|row| row.0)
                    .collect::<Vec<_>>()
                    .join("; ")
            )))
        }
    }

    /// Create a transactionally consistent standalone SQLite image.
    pub async fn consistent_copy(&self, destination: &Path) -> Result<()> {
        let _write_gate = self.write_gate.lock().await;
        if destination.exists() {
            return Err(claw_api::ClawError::Io(format!(
                "backup destination already exists: {}",
                destination.display()
            )));
        }
        let destination = destination.to_str().ok_or_else(|| {
            claw_api::ClawError::Io("backup destination is not valid UTF-8".to_string())
        })?;
        let pool = self.active_pool().await?;
        if let Err(error) = sqlx::query("VACUUM INTO ?")
            .bind(destination)
            .execute(&pool)
            .await
        {
            let _ = std::fs::remove_file(destination);
            return Err(claw_api::ClawError::Memory(format!(
                "create consistent SQLite backup: {error}"
            )));
        }
        Ok(())
    }

    /// Close all pooled connections so the database can be replaced on Windows.
    pub async fn close(&self) {
        let _write_gate = self.write_gate.lock().await;
        if let Some(pool) = self.pool.write().await.take() {
            pool.close().await;
        }
        #[cfg(windows)]
        if let Some(path) = &self.database_path {
            wait_for_windows_file_release(path).await;
        }
    }

    /// 运行数据库迁移
    /// 为现有表添加新的结构化列（如果不存在）
    async fn run_migrations(pool: &SqlitePool) -> Result<()> {
        for migration in crate::schema::MEMORY_MIGRATIONS {
            if let Err(e) = sqlx::query(migration).execute(pool).await {
                if e.to_string().contains("duplicate column name") {
                    debug!("列已存在，跳过迁移: {}", e);
                } else {
                    warn!("迁移警告: {}", e);
                }
            }
        }

        if let Err(e) = sqlx::query(crate::schema::MEMORY_BACKFILL)
            .execute(pool)
            .await
        {
            warn!("数据回填警告（非致命）: {}", e);
        }

        for index in crate::schema::MEMORY_INDEXES {
            if let Err(e) = sqlx::query(index).execute(pool).await {
                debug!("索引创建跳过（可能已存在）: {}", e);
            }
        }

        Ok(())
    }

    fn prepare_insert_tuple(
        content: String,
        metadata: MemoryMetadata,
    ) -> Result<MemoryInsertTuple> {
        let id = uuid::Uuid::new_v4().to_string();
        let metadata_json = serde_json::to_string(&metadata)
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        let source = metadata.source.clone();
        let timestamp = metadata.timestamp.to_rfc3339();
        let importance = f64::from(metadata.importance);

        Ok((id, content, metadata_json, source, timestamp, importance))
    }

    async fn insert_chunk(
        tx: &mut sqlx::Transaction<'_, Sqlite>,
        chunk: Vec<MemoryInsertTuple>,
    ) -> Result<()> {
        let mut query_builder = sqlx::QueryBuilder::new(
            "INSERT INTO memories (id, content, metadata, source, timestamp, importance) ",
        );

        query_builder.push_values(
            chunk,
            |mut b, (id, content, metadata_json, source, timestamp, importance)| {
                b.push_bind(id)
                    .push_bind(content)
                    .push_bind(metadata_json)
                    .push_bind(source)
                    .push_bind(timestamp)
                    .push_bind(importance);
            },
        );

        query_builder
            .build()
            .execute(&mut **tx)
            .await
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        Ok(())
    }

    async fn delete_chunk(tx: &mut sqlx::Transaction<'_, Sqlite>, chunk: &[String]) -> Result<()> {
        let placeholders: Vec<&str> = chunk.iter().map(|_| "?").collect();
        let sql = format!(
            "DELETE FROM memories WHERE id IN ({})",
            placeholders.join(",")
        );
        let mut query = sqlx::query(&sql);
        for id in chunk {
            query = query.bind(id);
        }
        query
            .execute(&mut **tx)
            .await
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        Ok(())
    }

    /// # Errors
    ///
    /// Returns an error if the database transaction or insert operations fail.
    pub async fn batch_insert(&self, items: Vec<(String, MemoryMetadata)>) -> Result<Vec<String>> {
        const CHUNK_SIZE: usize = 300;

        if items.is_empty() {
            return Ok(vec![]);
        }

        let _write_gate = self.write_gate.lock().await;
        let pool = self.active_pool().await?;
        let mut tx = pool
            .begin()
            .await
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        let mut ids = Vec::with_capacity(items.len());
        let mut chunk = Vec::with_capacity(CHUNK_SIZE);

        for (content, metadata) in items {
            let entry = Self::prepare_insert_tuple(content, metadata)?;
            ids.push(entry.0.clone());
            chunk.push(entry);

            if chunk.len() == CHUNK_SIZE {
                let full_chunk = std::mem::replace(&mut chunk, Vec::with_capacity(CHUNK_SIZE));
                Self::insert_chunk(&mut tx, full_chunk).await?;
            }
        }

        if !chunk.is_empty() {
            Self::insert_chunk(&mut tx, chunk).await?;
        }

        tx.commit()
            .await
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        Ok(ids)
    }

    /// # Errors
    ///
    /// Returns an error if the database transaction or delete operations fail.
    pub async fn batch_delete(&self, ids: &[String]) -> Result<()> {
        const CHUNK_SIZE: usize = 300;

        if ids.is_empty() {
            return Ok(());
        }

        let _write_gate = self.write_gate.lock().await;
        let pool = self.active_pool().await?;
        let mut tx = pool
            .begin()
            .await
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        for chunk in ids.chunks(CHUNK_SIZE) {
            Self::delete_chunk(&mut tx, chunk).await?;
        }

        tx.commit()
            .await
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        Ok(())
    }
}

#[cfg(windows)]
async fn wait_for_windows_file_release(path: &Path) {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::Duration;

    const ATTEMPTS: usize = 100;
    for attempt in 0..ATTEMPTS {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(path)
        {
            Ok(file) => {
                drop(file);
                return;
            }
            Err(_) if attempt + 1 < ATTEMPTS => {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            Err(error) => {
                warn!(
                    path = %path.display(),
                    %error,
                    "SQLite worker did not release the database before the close deadline"
                );
            }
        }
    }
}

#[async_trait]
impl Memory for SqliteMemory {
    async fn store(&self, content: String, metadata: MemoryMetadata) -> Result<String> {
        let _write_gate = self.write_gate.lock().await;
        let id = uuid::Uuid::new_v4().to_string();
        let metadata_json = serde_json::to_string(&metadata)
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        let source = metadata.source.clone();
        let timestamp = metadata.timestamp.to_rfc3339();
        let importance = f64::from(metadata.importance);
        let pool = self.active_pool().await?;

        sqlx::query("INSERT INTO memories (id, content, metadata, source, timestamp, importance) VALUES (?, ?, ?, ?, ?, ?)")
            .bind(&id)
            .bind(&content)
            .bind(&metadata_json)
            .bind(&source)
            .bind(&timestamp)
            .bind(importance)
            .execute(&pool)
            .await
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        Ok(id)
    }

    async fn search(&self, query: String, limit: usize) -> Result<Vec<SearchResult>> {
        let pool = self.active_pool().await?;
        let rows: Vec<(String, String, String, f64)> = sqlx::query_as(
            r"
            SELECT m.id, m.content, m.metadata, bm25(memories_fts) as rank
            FROM memories_fts
            JOIN memories m ON m.rowid = memories_fts.rowid
            WHERE memories_fts MATCH ?
            ORDER BY rank
            LIMIT ?
            ",
        )
        .bind(&query)
        .bind(i64::try_from(limit.min(MAX_SEARCH_RESULTS)).unwrap_or(i64::MAX))
        .fetch_all(&pool)
        .await
        .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        Ok(rows
            .into_iter()
            .filter_map(|(id, content, metadata_json, rank)| {
                let metadata: MemoryMetadata = serde_json::from_str(&metadata_json).ok()?;

                #[allow(clippy::cast_possible_truncation)]
                let score = (1.0 / (1.0 + rank)) as f32;
                Some(SearchResult {
                    entry: MemoryEntry {
                        id,
                        content,
                        metadata,
                        embedding: None,
                    },
                    score,
                })
            })
            .collect())
    }

    async fn get(&self, id: &str) -> Result<Option<MemoryEntry>> {
        let pool = self.active_pool().await?;
        let row: Option<(String, String, String)> =
            sqlx::query_as("SELECT id, content, metadata FROM memories WHERE id = ?")
                .bind(id)
                .fetch_optional(&pool)
                .await
                .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        match row {
            Some((id, content, metadata_json)) => {
                let metadata: MemoryMetadata = serde_json::from_str(&metadata_json)
                    .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;
                Ok(Some(MemoryEntry {
                    id,
                    content,
                    metadata,
                    embedding: None,
                }))
            }
            None => Ok(None),
        }
    }

    async fn delete(&self, id: &str) -> Result<()> {
        let _write_gate = self.write_gate.lock().await;
        let pool = self.active_pool().await?;
        sqlx::query("DELETE FROM memories WHERE id = ?")
            .bind(id)
            .execute(&pool)
            .await
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        Ok(())
    }

    async fn update(&self, id: &str, content: String, metadata: MemoryMetadata) -> Result<()> {
        let _write_gate = self.write_gate.lock().await;
        let metadata_json = serde_json::to_string(&metadata)
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        let source = metadata.source.clone();
        let timestamp = metadata.timestamp.to_rfc3339();
        let importance = f64::from(metadata.importance);
        let pool = self.active_pool().await?;

        sqlx::query("UPDATE memories SET content = ?, metadata = ?, source = ?, timestamp = ?, importance = ? WHERE id = ?")
            .bind(&content)
            .bind(&metadata_json)
            .bind(&source)
            .bind(&timestamp)
            .bind(importance)
            .bind(id)
            .execute(&pool)
            .await
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        Ok(())
    }

    async fn count(&self) -> Result<usize> {
        let pool = self.active_pool().await?;
        let row: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM memories")
            .fetch_one(&pool)
            .await
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;
        Ok(usize::try_from(row.0)
            .map_err(|_| claw_api::ClawError::Memory("invalid count".to_string()))?)
    }

    async fn clear(&self) -> Result<()> {
        let _write_gate = self.write_gate.lock().await;
        let pool = self.active_pool().await?;
        sqlx::query("DELETE FROM memories")
            .execute(&pool)
            .await
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        Ok(())
    }

    async fn store_batch(&self, items: Vec<(String, MemoryMetadata)>) -> Result<Vec<String>> {
        self.batch_insert(items).await
    }

    async fn delete_batch(&self, ids: &[String]) -> Result<()> {
        self.batch_delete(ids).await
    }
}

/// 扩展查询方法：支持基于结构化列的过滤
impl SqliteMemory {
    /// 按来源过滤记忆
    /// # Errors
    ///
    /// Returns an error if the database query fails.
    pub async fn get_by_source(&self, source: &str, limit: usize) -> Result<Vec<MemoryEntry>> {
        let pool = self.active_pool().await?;
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT id, content, metadata FROM memories WHERE source = ? ORDER BY timestamp DESC LIMIT ?"
        )
        .bind(source)
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(&pool)
        .await
        .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        Self::rows_to_entries(rows)
    }

    /// 按最小重要性过滤记忆
    ///
    /// # Errors
    ///
    /// Returns an error if the database query fails.
    pub async fn get_by_importance(
        &self,
        min_importance: f32,
        limit: usize,
    ) -> Result<Vec<MemoryEntry>> {
        let pool = self.active_pool().await?;
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT id, content, metadata FROM memories WHERE importance >= ? ORDER BY importance DESC LIMIT ?"
        )
        .bind(f64::from(min_importance))
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(&pool)
        .await
        .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        Self::rows_to_entries(rows)
    }

    /// 按时间范围过滤记忆
    ///
    /// # Errors
    ///
    /// Returns an error if the database query fails.
    pub async fn get_by_time_range(
        &self,
        after: chrono::DateTime<chrono::Utc>,
        before: Option<chrono::DateTime<chrono::Utc>>,
        limit: usize,
    ) -> Result<Vec<MemoryEntry>> {
        let after_str = after.to_rfc3339();
        let pool = self.active_pool().await?;

        let rows: Vec<(String, String, String)> = match before {
            Some(before) => {
                let before_str = before.to_rfc3339();
                sqlx::query_as(
                    "SELECT id, content, metadata FROM memories WHERE timestamp >= ? AND timestamp <= ? ORDER BY timestamp DESC LIMIT ?"
                )
                .bind(&after_str)
                .bind(&before_str)
                .bind(i64::try_from(limit).unwrap_or(i64::MAX))
                .fetch_all(&pool)
                .await
            }
            None => {
                sqlx::query_as(
                    "SELECT id, content, metadata FROM memories WHERE timestamp >= ? ORDER BY timestamp DESC LIMIT ?"
                )
                .bind(&after_str)
                .bind(i64::try_from(limit).unwrap_or(i64::MAX))
                .fetch_all(&pool)
                .await
            }
        }
        .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        Self::rows_to_entries(rows)
    }

    /// 组合过滤：同时按来源和重要性过滤
    ///
    /// # Errors
    ///
    /// Returns an error if the database query fails.
    pub async fn get_filtered(
        &self,
        source: Option<&str>,
        min_importance: Option<f32>,
        limit: usize,
    ) -> Result<Vec<MemoryEntry>> {
        let pool = self.active_pool().await?;
        let mut query = String::from("SELECT id, content, metadata FROM memories WHERE 1=1");

        if source.is_some() {
            query.push_str(" AND source = ?");
        }
        if min_importance.is_some() {
            query.push_str(" AND importance >= ?");
        }

        query.push_str(" ORDER BY timestamp DESC LIMIT ?");

        let mut q = sqlx::query_as(&query);

        if let Some(src) = source {
            q = q.bind(src);
        }
        if let Some(imp) = min_importance {
            q = q.bind(f64::from(imp));
        }
        q = q.bind(i64::try_from(limit).unwrap_or(i64::MAX));

        let rows: Vec<(String, String, String)> = q
            .fetch_all(&pool)
            .await
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        Self::rows_to_entries(rows)
    }

    /// 辅助函数：将数据库行转换为 `MemoryEntry`
    fn rows_to_entries(rows: Vec<(String, String, String)>) -> Result<Vec<MemoryEntry>> {
        let mut entries = Vec::with_capacity(rows.len());
        for (id, content, metadata_json) in rows {
            if let Ok(metadata) = serde_json::from_str(&metadata_json) {
                entries.push(MemoryEntry {
                    id,
                    content,
                    metadata,
                    embedding: None,
                });
            }
        }

        Ok(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use std::sync::Arc;

    fn test_metadata(source: &str) -> MemoryMetadata {
        MemoryMetadata {
            source: source.into(),
            timestamp: Utc::now(),
            tags: vec!["test".into()],
            importance: 0.5,
        }
    }

    async fn setup_db() -> SqliteMemory {
        SqliteMemory::new("sqlite::memory:")
            .await
            .expect("failed to create in-memory db")
    }

    #[tokio::test]
    async fn test_batch_insert_empty() {
        let db = setup_db().await;
        let ids = db.batch_insert(vec![]).await.unwrap();
        assert!(ids.is_empty());
    }

    #[tokio::test]
    async fn test_batch_insert_single() {
        let db = setup_db().await;
        let items = vec![("hello world".to_string(), test_metadata("test"))];
        let ids = db.batch_insert(items).await.unwrap();
        assert_eq!(ids.len(), 1);

        let entry = db.get(&ids[0]).await.unwrap();
        assert!(entry.is_some());
        assert_eq!(entry.unwrap().content, "hello world");
    }

    #[tokio::test]
    async fn test_batch_insert_multiple() {
        let db = setup_db().await;
        let items: Vec<(String, MemoryMetadata)> = (0..10)
            .map(|i| (format!("item-{i}"), test_metadata("batch")))
            .collect();

        let ids = db.batch_insert(items).await.unwrap();
        assert_eq!(ids.len(), 10);

        let count = db.count().await.unwrap();
        assert_eq!(count, 10);

        for id in &ids {
            let entry = db.get(id).await.unwrap();
            assert!(entry.is_some());
        }
    }

    #[tokio::test]
    async fn test_batch_insert_spans_chunks() {
        let db = setup_db().await;
        let items: Vec<(String, MemoryMetadata)> = (0..305)
            .map(|i| (format!("chunked-{i}"), test_metadata("batch")))
            .collect();

        let ids = db.batch_insert(items).await.unwrap();

        assert_eq!(ids.len(), 305);
        assert_eq!(db.count().await.unwrap(), 305);
        assert_eq!(
            db.get(ids.last().expect("insert should return ids"))
                .await
                .unwrap()
                .expect("last chunk entry should be persisted")
                .content,
            "chunked-304"
        );
    }

    #[tokio::test]
    async fn test_batch_insert_preserves_existing_data() {
        let db = setup_db().await;

        let existing_id = db
            .store("existing".to_string(), test_metadata("pre"))
            .await
            .unwrap();

        let items = vec![
            ("batch-1".to_string(), test_metadata("batch")),
            ("batch-2".to_string(), test_metadata("batch")),
        ];
        let batch_ids = db.batch_insert(items).await.unwrap();
        assert_eq!(batch_ids.len(), 2);

        let entry = db.get(&existing_id).await.unwrap();
        assert!(entry.is_some());
        assert_eq!(entry.unwrap().content, "existing");

        assert_eq!(db.count().await.unwrap(), 3);
    }

    #[tokio::test]
    async fn test_batch_delete_empty() {
        let db = setup_db().await;
        db.batch_delete(&[]).await.unwrap();
    }

    #[tokio::test]
    async fn test_batch_delete_multiple() {
        let db = setup_db().await;
        let items: Vec<(String, MemoryMetadata)> = (0..5)
            .map(|i| (format!("del-{i}"), test_metadata("del")))
            .collect();
        let ids = db.batch_insert(items).await.unwrap();
        assert_eq!(db.count().await.unwrap(), 5);

        db.batch_delete(&ids[..3]).await.unwrap();
        assert_eq!(db.count().await.unwrap(), 2);

        for id in &ids[..3] {
            assert!(db.get(id).await.unwrap().is_none());
        }

        for id in &ids[3..] {
            assert!(db.get(id).await.unwrap().is_some());
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_memory_writes_are_serialized() {
        let db = Arc::new(setup_db().await);
        let mut tasks = Vec::new();
        for index in 0..32 {
            let db = Arc::clone(&db);
            tasks.push(tokio::spawn(async move {
                db.store(format!("concurrent-{index}"), test_metadata("concurrent"))
                    .await
            }));
        }

        for task in tasks {
            task.await
                .expect("memory writer task should not panic")
                .expect("concurrent memory write should succeed");
        }
        assert_eq!(db.count().await.unwrap(), 32);
        db.close().await;
    }

    #[tokio::test]
    async fn file_database_can_be_checked_and_copied_with_special_path_characters() {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("memory #1.sqlite3");
        let snapshot = root.path().join("snapshot #1.sqlite3");
        let memory = SqliteMemory::open(&database, 2).await.unwrap();
        memory
            .store("durable memory".to_string(), test_metadata("backup"))
            .await
            .unwrap();

        memory.quick_check().await.unwrap();
        memory.consistent_copy(&snapshot).await.unwrap();
        memory.close().await;
        drop(memory);

        let restored = SqliteMemory::open(&snapshot, 1).await.unwrap();
        restored.quick_check().await.unwrap();
        assert_eq!(restored.count().await.unwrap(), 1);
        restored.close().await;
    }

    #[tokio::test]
    async fn close_releases_file_while_shared_memory_handles_remain() {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("memory.sqlite3");
        let moved = root.path().join("memory.closed.sqlite3");
        let memory = Arc::new(SqliteMemory::open(&database, 2).await.unwrap());
        let retained = Arc::clone(&memory);

        memory.close().await;
        std::fs::rename(&database, &moved).expect("close must release the SQLite file on Windows");
        assert!(retained.count().await.is_err());
    }

    #[test]
    fn test_bm25_score_ordering() {
        // FTS5 BM25 返回负值：越小（越负）= 越相关
        // 转换公式: score = 1.0 / (1.0 + rank)
        // rank=-0.8 (更相关) 应比 rank=-0.2 (较不相关) 得分更高
        let rank_better: f64 = -0.8;
        let rank_worse: f64 = -0.2;
        let score_better = 1.0_f64 / (1.0 + rank_better);
        let score_worse = 1.0_f64 / (1.0 + rank_worse);
        assert!(
            score_better > score_worse,
            "更相关的 BM25 结果应有更高分数: score_better={score_better}, score_worse={score_worse}"
        );
    }

    #[test]
    fn test_bm25_score_boundary() {
        // rank=0 时应得到 score=1.0
        let rank: f64 = 0.0;
        let score = 1.0_f64 / (1.0 + rank);
        assert!(
            (score - 1.0).abs() < f64::EPSILON,
            "rank=0 时 score 应为 1.0，实际得到 {score}"
        );
    }
}
