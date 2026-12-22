//! Runtime-owned media publication, references and verified reads.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use claw_api::budget::StorageLimits;
use claw_api::media::MediaRef;
use claw_api::storage_budget::{StorageClass, StorageDemand, StorageLimiter, WalDatabase};
use claw_api::{ClawError, ToolContent, ToolOutput};
use claw_memory::sqlite::{ManagedWalConnection, ManagedWalOutcome};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use crate::file_lock::{FileLock, LockKind};
use crate::{GraphOwner, GraphWriteGuard};

const INLINE_BYTES: usize = 64 * 1024;

type StoredMedia = (String, i64, String, Option<Vec<u8>>);

/// Read the bounded file inventory from a stable graph snapshot, never from client paths.
pub(crate) async fn file_inventory(
    connection: &mut sqlx::SqliteConnection,
) -> Result<Vec<MediaRef>, ClawError> {
    let exists: i64 = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'media_objects')")
        .fetch_one(&mut *connection).await.map_err(|error| ClawError::Database(error.to_string()))?;
    if exists == 0 {
        return Ok(Vec::new());
    }
    let invalid: i64 = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM media_objects WHERE inline_data IS NULL AND (length(id) != 32 OR length(mime_type) > 32 OR length(sha256) != 64 OR length <= 65536 OR length > 262144))")
        .fetch_one(&mut *connection).await.map_err(|error| ClawError::Database(error.to_string()))?;
    if invalid != 0 {
        return Err(ClawError::Serialization(
            "invalid stored file media metadata".into(),
        ));
    }
    let has_retired: i64 = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pragma_table_info('media_objects') WHERE name = 'pending_delete')")
        .fetch_one(&mut *connection).await.map_err(|error| ClawError::Database(error.to_string()))?;
    let inventory_sql = if has_retired != 0 {
        "SELECT id, mime_type, length, sha256 FROM media_objects WHERE inline_data IS NULL AND pending_delete = 0 ORDER BY id LIMIT 513"
    } else {
        "SELECT id, mime_type, length, sha256 FROM media_objects WHERE inline_data IS NULL ORDER BY id LIMIT 513"
    };
    let rows: Vec<(String, String, i64, String)> = sqlx::query_as(inventory_sql)
        .fetch_all(&mut *connection)
        .await
        .map_err(|error| ClawError::Database(error.to_string()))?;
    if rows.len() > 512 {
        return Err(ClawError::ResourceLimit(
            "media file inventory exceeds its quota-derived bound".into(),
        ));
    }
    rows.into_iter()
        .map(|(id, mime_type, length, sha256)| {
            if !id.bytes().all(|byte| byte.is_ascii_hexdigit())
                || !sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return Err(ClawError::Serialization(
                    "invalid stored media identity or checksum".into(),
                ));
            }
            claw_api::media::validate_image_mime(&mime_type)?;
            Ok(MediaRef {
                id,
                mime_type,
                length: u64::try_from(length)
                    .map_err(|_| ClawError::Serialization("invalid media length".into()))?,
                sha256,
            })
        })
        .collect()
}

/// One store over the existing graph database and managed data root.
pub(crate) struct MediaStore {
    pool: SqlitePool,
    vfs: claw_memory::sqlite_vfs::WalVfsDatabase,
    limiter: Arc<dyn StorageLimiter>,
    root: PathBuf,
    operation: FileLock,
    transaction_growth_bytes: u64,
    // Progress only: every visited object is rechecked against live protection.
    collection_cursor: std::sync::Mutex<Option<String>>,
    orphan_scan: std::sync::Mutex<Option<tokio::fs::ReadDir>>,
    #[cfg(test)]
    publication_pause: std::sync::Mutex<Option<Arc<MediaPublicationPause>>>,
}

struct MediaWrite {
    owner: GraphOwner,
    run_id: String,
    action_id: String,
    source: String,
    _lifetime: Arc<dyn Send + Sync>,
}

#[cfg(test)]
#[derive(Default)]
struct MediaPublicationPause {
    reached: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct MediaGcReport {
    pub removed_objects: usize,
    pub removed_file_bytes: u64,
    /// Published or temporary files reclaimed without a durable reference.
    #[serde(default)]
    pub removed_orphan_files: usize,
    /// A full database page requires a later attempt to confirm exhaustion.
    #[serde(default)]
    pub database_scan_deferred: bool,
    /// The bounded file scan has more work for a later maintenance attempt.
    #[serde(default)]
    pub orphan_scan_deferred: bool,
    pub busy: bool,
}

impl MediaStore {
    pub(crate) async fn verify_output(
        &self,
        owner: &GraphOwner,
        output: &ToolOutput,
    ) -> Result<(), ClawError> {
        for content in &output.content {
            match content {
                ToolContent::Media { reference } => {
                    self.read(reference, &owner.namespace, &owner.thread_id)
                        .await?;
                }
                ToolContent::Binary { .. } => {
                    return Err(ClawError::Context(
                        "durable tool output contains unnormalized binary media".into(),
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }
    pub(crate) async fn open(
        pool: SqlitePool,
        vfs: claw_memory::sqlite_vfs::WalVfsDatabase,
        limiter: Arc<dyn StorageLimiter>,
        data_root: &Path,
        graph_path: &Path,
        limits: StorageLimits,
    ) -> Result<Arc<Self>, ClawError> {
        let root = data_root.join("media");
        std::fs::create_dir_all(&root)
            .map_err(|error| ClawError::Io(format!("create managed media directory: {error}")))?;
        if std::fs::symlink_metadata(&root)
            .map_err(|error| ClawError::Io(error.to_string()))?
            .file_type()
            .is_symlink()
        {
            return Err(ClawError::Config(
                "managed media directory must not be a symlink".into(),
            ));
        }
        claw_memory::sqlite::execute_managed_schema_statement(
            pool.clone(), vfs.clone(), limiter.clone(), WalDatabase::Graph, limits.wal_transaction_growth_bytes,
            "CREATE TABLE IF NOT EXISTS media_objects (id TEXT PRIMARY KEY, mime_type TEXT NOT NULL, length INTEGER NOT NULL, sha256 TEXT NOT NULL, namespace TEXT NOT NULL, thread_id TEXT NOT NULL, request_id TEXT NOT NULL, trace_id TEXT NOT NULL, run_id TEXT NOT NULL, action_id TEXT NOT NULL, source TEXT NOT NULL, inline_data BLOB, created_at TEXT NOT NULL)",
        ).await?;
        let has_retired: i64 = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pragma_table_info('media_objects') WHERE name = 'pending_delete')")
            .fetch_one(&pool).await.map_err(|error| ClawError::Database(error.to_string()))?;
        if has_retired == 0 {
            claw_memory::sqlite::execute_managed_schema_statement(
                pool.clone(),
                vfs.clone(),
                limiter.clone(),
                WalDatabase::Graph,
                limits.wal_transaction_growth_bytes,
                "ALTER TABLE media_objects ADD COLUMN pending_delete INTEGER NOT NULL DEFAULT 0",
            )
            .await?;
        }
        Ok(Arc::new(Self {
            pool,
            vfs,
            limiter,
            root: std::fs::canonicalize(root).map_err(|error| ClawError::Io(error.to_string()))?,
            operation: FileLock::for_database(graph_path, LockKind::Operations)?,
            transaction_growth_bytes: limits.wal_transaction_growth_bytes,
            collection_cursor: std::sync::Mutex::new(None),
            orphan_scan: std::sync::Mutex::new(None),
            #[cfg(test)]
            publication_pause: std::sync::Mutex::new(None),
        }))
    }

    pub(crate) async fn normalize(
        self: &Arc<Self>,
        owner: &GraphOwner,
        action: &crate::ToolActionRecord,
        mut output: ToolOutput,
        guard: Arc<GraphWriteGuard>,
    ) -> Result<ToolOutput, ClawError> {
        if !guard.permits_request_write(&action.run_id) {
            return Err(ClawError::PermissionDenied(
                "media action has no original graph work".into(),
            ));
        }
        for content in &mut output.content {
            match content {
                ToolContent::Media { reference } => {
                    if action.tool_name != crate::skill_run::SKILL_RUN_TOOL {
                        return Err(ClawError::PermissionDenied(
                            "a tool cannot issue its own media reference".into(),
                        ));
                    }
                    let (owned,): (i64,) = sqlx::query_as("SELECT EXISTS(SELECT 1 FROM media_objects WHERE id = ? AND namespace = ? AND thread_id = ? AND trace_id = ?)")
                        .bind(&reference.id).bind(&owner.namespace).bind(&owner.thread_id).bind(&owner.trace_id).fetch_one(&self.pool).await
                        .map_err(|error| ClawError::Database(error.to_string()))?;
                    if owned == 0 {
                        return Err(ClawError::PermissionDenied(
                            "skill media does not belong to its original task".into(),
                        ));
                    }
                    self.read(reference, &owner.namespace, &owner.thread_id)
                        .await?;
                }
                ToolContent::Binary { mime_type, data } => {
                    let reference = self
                        .store(
                            MediaWrite {
                                owner: owner.clone(),
                                run_id: action.run_id.clone(),
                                action_id: action.action_id.clone(),
                                source: action.tool_name.clone(),
                                _lifetime: guard.clone(),
                            },
                            mime_type.clone(),
                            std::mem::take(data),
                        )
                        .await?;
                    *content = ToolContent::Media { reference };
                }
                _ => {}
            }
        }
        Ok(output)
    }

    pub(crate) async fn normalize_user_input(
        self: &Arc<Self>,
        owner: &GraphOwner,
        mut parts: Vec<claw_api::ContentPart>,
        work: &claw_api::WorkReservation,
        request_sha256: &str,
    ) -> Result<Vec<claw_api::ContentPart>, ClawError> {
        for (index, part) in parts.iter_mut().enumerate() {
            let original_sha256 = format!(
                "{:x}",
                Sha256::digest(
                    serde_json::to_vec(part)
                        .map_err(|error| ClawError::Serialization(error.to_string()))?
                )
            );
            let local = match part {
                claw_api::ContentPart::ImageBase64 {
                    media_type,
                    data,
                    detail,
                } => Some((media_type.clone(), data.as_str(), *detail)),
                claw_api::ContentPart::ImageUrl { url, detail } if url.starts_with("data:") => {
                    let (mime, encoded) = url[5..]
                        .split_once(";base64,")
                        .ok_or_else(|| ClawError::Serialization("invalid image data URL".into()))?;
                    Some((mime.to_string(), encoded, *detail))
                }
                claw_api::ContentPart::ImageRef { .. } => {
                    return Err(ClawError::PermissionDenied(
                        "user input cannot issue its own media ref".into(),
                    ));
                }
                _ => None,
            };
            if let Some((mime, encoded, detail)) = local {
                let data = claw_api::media::decode_image_base64(&mime, encoded, 256 * 1024)?;
                let reference = self
                    .store(
                        MediaWrite {
                            owner: owner.clone(),
                            run_id: format!("agent:{}", owner.trace_id),
                            action_id: format!("input:{index}"),
                            source: "user-input".into(),
                            _lifetime: Arc::new(work.clone()),
                        },
                        mime,
                        data,
                    )
                    .await?;
                *part = claw_api::ContentPart::ImageRef {
                    reference,
                    original_sha256,
                    request_sha256: request_sha256.to_string(),
                    detail,
                };
            }
        }
        Ok(parts)
    }

    async fn store(
        self: &Arc<Self>,
        write: MediaWrite,
        mime_type: String,
        data: Vec<u8>,
    ) -> Result<MediaRef, ClawError> {
        claw_api::media::validate_image_mime(&mime_type)?;
        if data.is_empty() || data.len() > 256 * 1024 {
            return Err(ClawError::ResourceLimit(
                "media payload or original write scope is unavailable".into(),
            ));
        }
        let store = Arc::clone(self);
        tokio::spawn(async move {
            let owner = &write.owner;
            let _operation = store.operation.shared().await?;
            let reference = MediaRef {
                id:uuid::Uuid::new_v4().simple().to_string(), mime_type,
                length:data.len() as u64, sha256:format!("{:x}", Sha256::digest(&data)),
            };
            let file_data = data.len() > INLINE_BYTES;
            let mut reservation = crate::checkpoint::reserve_managed_graph_request(
                store.limiter.as_ref(), &owner.trace_id,
                if file_data { 1024 } else { data.len() + 1024 }, true, true, false,
            ).await?;
            let inline_data = if file_data {
                let mut file_reservation = match store.limiter.reserve(&[StorageDemand { class:StorageClass::MediaFiles, bytes:reference.length }]).await {
                    Ok(reservation) => reservation,
                    Err(error) => {
                        reservation.finish_unbound()?;
                        reservation.settle(ManagedWalOutcome::RolledBack).await?;
                        return Err(error);
                    }
                };
                let root = store.root.clone();
                let id = reference.id.clone();
                let published = tokio::task::spawn_blocking(move || publish_file(&root, &id, &data)).await
                    .map_err(|error| ClawError::Io(format!("media publication worker failed: {error}"))).and_then(|result| result);
                let settled = claw_api::storage_budget::commit_storage_reservation(file_reservation.as_mut()).await;
                if let Err(error) = published.and(settled) {
                    reservation.finish_unbound()?;
                    reservation.settle(ManagedWalOutcome::RolledBack).await?;
                    return Err(error);
                }
                None
            } else { Some(data) };
            #[cfg(test)]
            {
                let pause = store.publication_pause.lock().map_err(|_| ClawError::Execution("media test publication pause is poisoned".into()))?.clone();
                if let Some(pause) = pause {
                    pause.reached.notify_one();
                    pause.release.notified().await;
                }
            }
            let mut connection = ManagedWalConnection::bind(store.pool.clone(), store.vfs.clone(), reservation).await?;
            let result = match connection.parts() {
                Ok((connection, _)) => sqlx::query("INSERT INTO media_objects (id, mime_type, length, sha256, namespace, thread_id, request_id, trace_id, run_id, action_id, source, inline_data, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
                    .bind(&reference.id).bind(&reference.mime_type).bind(reference.length as i64).bind(&reference.sha256)
                    .bind(&owner.namespace).bind(&owner.thread_id).bind(&owner.request_id).bind(&owner.trace_id)
                    .bind(&write.run_id).bind(&write.action_id).bind(&write.source).bind(inline_data).bind(chrono::Utc::now().to_rfc3339())
                    .execute(connection).await.map_err(|error| ClawError::Database(error.to_string())),
                Err(error) => return Err(connection.discard(error).await),
            };
            match result {
                Ok(_) => { connection.finish(ManagedWalOutcome::Committed).await?; Ok(reference) }
                Err(error) => Err(connection.discard(error).await),
            }
        }).await.map_err(|error| ClawError::Execution(format!("media write task failed: {error}")))?
    }

    pub(crate) async fn read_user_input(
        &self,
        reference: &MediaRef,
        owner: &GraphOwner,
        index: usize,
    ) -> Result<Vec<u8>, ClawError> {
        let owned: i64 = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM media_objects WHERE id = ? AND namespace = ? AND thread_id = ? AND request_id = ? AND trace_id = ? AND action_id = ? AND source = 'user-input' AND pending_delete = 0)")
            .bind(&reference.id).bind(&owner.namespace).bind(&owner.thread_id)
            .bind(&owner.request_id).bind(&owner.trace_id).bind(format!("input:{index}"))
            .fetch_one(&self.pool).await.map_err(|error| ClawError::Database(error.to_string()))?;
        if owned == 0 {
            return Err(ClawError::PermissionDenied(
                "stored input image does not belong to the original request".into(),
            ));
        }
        self.read(reference, &owner.namespace, &owner.thread_id)
            .await
    }

    pub(crate) async fn read(
        &self,
        reference: &MediaRef,
        namespace: &str,
        thread_id: &str,
    ) -> Result<Vec<u8>, ClawError> {
        let operation = Arc::new(self.operation.shared().await?);
        if reference.id.len() != 32
            || !reference.id.bytes().all(|byte| byte.is_ascii_hexdigit())
            || reference.length == 0
            || reference.length > 256 * 1024
        {
            return Err(ClawError::Serialization("invalid media reference".into()));
        }
        let row: Option<StoredMedia> = sqlx::query_as("SELECT mime_type, length, sha256, inline_data FROM media_objects WHERE id = ? AND namespace = ? AND thread_id = ? AND pending_delete = 0 AND (inline_data IS NULL OR length(inline_data) <= 65536)")
            .bind(&reference.id).bind(namespace).bind(thread_id).fetch_optional(&self.pool).await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let (mime_type, length, sha256, inline_data) = row.ok_or_else(|| {
            ClawError::PermissionDenied("media is missing or not owned by this thread".into())
        })?;
        if mime_type != reference.mime_type
            || u64::try_from(length).ok() != Some(reference.length)
            || sha256 != reference.sha256
        {
            return Err(ClawError::Serialization(
                "media reference differs from its stored metadata".into(),
            ));
        }
        let data = match inline_data {
            Some(data) => data,
            None => {
                let path = self.root.join(format!("{}.bin", reference.id));
                tokio::task::spawn_blocking(move || {
                    let _operation = operation;
                    use std::io::Read;
                    let metadata = std::fs::symlink_metadata(&path)
                        .map_err(|error| ClawError::Io(format!("inspect media: {error}")))?;
                    if !metadata.is_file()
                        || metadata.file_type().is_symlink()
                        || metadata.len() > 256 * 1024
                    {
                        return Err(ClawError::Serialization(
                            "media file is invalid or oversized".into(),
                        ));
                    }
                    let mut data = Vec::new();
                    std::fs::File::open(path)
                        .and_then(|file| file.take(256 * 1024 + 1).read_to_end(&mut data))
                        .map_err(|error| ClawError::Io(format!("read media: {error}")))?;
                    Ok(data)
                })
                .await
                .map_err(|error| ClawError::Io(format!("media read worker failed: {error}")))??
            }
        };
        if data.len() as u64 != reference.length
            || format!("{:x}", Sha256::digest(&data)) != reference.sha256
        {
            return Err(ClawError::Serialization(
                "media checksum or length verification failed".into(),
            ));
        }
        Ok(data)
    }

    pub(crate) async fn collect(
        &self,
        sessions: &crate::SessionManager,
    ) -> Result<MediaGcReport, ClawError> {
        let Some(operation) = self.operation.try_exclusive().await? else {
            return Ok(MediaGcReport {
                busy: true,
                ..Default::default()
            });
        };
        let operation = Arc::new(operation);
        // A claim holds the memory writer while publishing through the graph operation lock.
        let Some(memory_write) = sessions.try_lock_media_reference_writes() else {
            return Ok(MediaGcReport {
                busy: true,
                ..Default::default()
            });
        };
        let memory_write = Arc::new(memory_write);
        let cursor = self
            .collection_cursor
            .lock()
            .map_err(|_| ClawError::Execution("media collection cursor is poisoned".into()))?
            .clone();
        // Page raw rows through the existing primary key: filtering first can
        // scan the complete inventory when only sparse objects are eligible.
        let rows: Vec<(String, Option<i64>, String, bool)> = sqlx::query_as("SELECT m.id, CASE WHEN m.inline_data IS NULL THEN m.length ELSE NULL END, m.trace_id, CASE WHEN length(m.id) = 32 AND ((json_valid(g.data) AND json_extract(CAST(g.data AS TEXT), '$.collected') = 1) OR m.source = 'user-input') THEN 1 ELSE 0 END FROM media_objects m LEFT JOIN graph_runs g ON g.run_id = m.run_id WHERE m.id > ? ORDER BY m.id LIMIT 32")
            .bind(cursor.as_deref().unwrap_or(""))
            .fetch_all(&self.pool).await.map_err(|error| ClawError::Database(error.to_string()))?;
        let next_cursor = if rows.len() == 32 {
            rows.last().map(|(id, _, _, _)| id.clone())
        } else {
            None
        };
        let mut report = MediaGcReport {
            database_scan_deferred: next_cursor.is_some(),
            ..Default::default()
        };
        for (id, file_length, trace, eligible) in rows {
            if !eligible
                || id.len() != 32
                || !id.bytes().all(|byte| byte.is_ascii_hexdigit())
                || sessions.references_media(&id).await?
            {
                continue;
            }
            if sessions.request_owns_active_media(&trace).await? {
                continue;
            }
            if self.limiter.request_tail_status(&trace).await?.is_some() {
                continue;
            }
            let checkpoint_reference: i64 = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM checkpoints WHERE instr(CAST(data AS TEXT), ?) > 0)",
            )
            .bind(&id)
            .fetch_one(&self.pool)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
            if checkpoint_reference != 0 {
                continue;
            }
            self.retire_object(&id, false).await?;
            if let Some(length) = file_length {
                let length = u64::try_from(length)
                    .map_err(|_| ClawError::Serialization("invalid retired media length".into()))?;
                let root = self.root.clone();
                let file = root.join(format!("{id}.bin"));
                let guard = operation.clone();
                let memory_guard = memory_write.clone();
                let removed = tokio::task::spawn_blocking(move || {
                    let _guards = (guard, memory_guard);
                    remove_managed_media_file(&root, &file, length)
                })
                .await
                .map_err(|error| {
                    ClawError::Io(format!("media collection worker failed: {error}"))
                })??;
                if removed > length {
                    return Err(ClawError::Serialization(
                        "retired media grew beyond its recorded length".into(),
                    ));
                }
                report.removed_file_bytes = report.removed_file_bytes.saturating_add(removed);
            }
            self.retire_object(&id, true).await?;
            report.removed_objects += 1;
        }
        *self
            .collection_cursor
            .lock()
            .map_err(|_| ClawError::Execution("media collection cursor is poisoned".into()))? =
            next_cursor;
        let files = self
            .orphan_scan
            .lock()
            .map_err(|_| ClawError::Execution("media directory cursor is poisoned".into()))?
            .take();
        let mut files = match files {
            Some(files) => files,
            None => tokio::fs::read_dir(&self.root)
                .await
                .map_err(|error| ClawError::Io(format!("read managed media directory: {error}")))?,
        };
        let mut exhausted = false;
        for _ in 0..512 {
            let Some(entry) = files
                .next_entry()
                .await
                .map_err(|error| ClawError::Io(format!("read managed media entry: {error}")))?
            else {
                exhausted = true;
                break;
            };
            let file = entry.path();
            let Some(id) = file
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(managed_media_file_id)
            else {
                continue;
            };
            let referenced: i64 = sqlx::query_scalar("SELECT CASE WHEN EXISTS(SELECT 1 FROM media_objects WHERE id = ?) THEN 1 WHEN EXISTS(SELECT 1 FROM checkpoints WHERE instr(CAST(data AS TEXT), ?) > 0) THEN 1 WHEN EXISTS(SELECT 1 FROM graph_runs WHERE instr(CAST(data AS TEXT), ?) > 0) THEN 1 WHEN EXISTS(SELECT 1 FROM graph_steps WHERE instr(CAST(data AS TEXT), ?) > 0) THEN 1 WHEN EXISTS(SELECT 1 FROM tool_actions WHERE instr(CAST(data AS TEXT), ?) > 0) THEN 1 ELSE 0 END")
                .bind(id).bind(id).bind(id).bind(id).bind(id)
                .fetch_one(&self.pool).await.map_err(|error|ClawError::Database(error.to_string()))?;
            if referenced != 0 || sessions.references_media(id).await? {
                continue;
            }
            let root = self.root.clone();
            let delete_guards = (operation.clone(), memory_write.clone());
            let removed = tokio::task::spawn_blocking(move || {
                let _guards = delete_guards;
                let metadata = match std::fs::symlink_metadata(&file) {
                    Ok(metadata) => metadata,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                    Err(error) => {
                        return Err(ClawError::Io(format!("inspect orphan media: {error}")));
                    }
                };
                if !metadata.is_file()
                    || metadata.file_type().is_symlink()
                    || metadata.len() > 256 * 1024
                {
                    return Ok(None);
                }
                remove_managed_media_file(&root, &file, metadata.len()).map(Some)
            })
            .await
            .map_err(|error| {
                ClawError::Io(format!("orphan collection worker failed: {error}"))
            })??;
            if let Some(bytes) = removed {
                report.removed_orphan_files += 1;
                report.removed_file_bytes = report.removed_file_bytes.saturating_add(bytes);
                if report.removed_orphan_files == 32 {
                    break;
                }
            }
        }
        report.orphan_scan_deferred = !exhausted;
        if !exhausted {
            *self
                .orphan_scan
                .lock()
                .map_err(|_| ClawError::Execution("media directory cursor is poisoned".into()))? =
                Some(files);
        }
        Ok(report)
    }

    async fn retire_object(&self, id: &str, remove: bool) -> Result<(), ClawError> {
        let guard = self
            .limiter
            .reserve(&[StorageDemand {
                class: StorageClass::GraphWalRecovery,
                bytes: self.transaction_growth_bytes,
            }])
            .await?;
        let reservation =
            claw_memory::sqlite::ManagedWalReservation::new(guard, WalDatabase::Graph, None)
                .await?;
        let mut connection =
            ManagedWalConnection::bind(self.pool.clone(), self.vfs.clone(), reservation).await?;
        let sql = if remove {
            "DELETE FROM media_objects WHERE id = ? AND pending_delete = 1"
        } else {
            "UPDATE media_objects SET pending_delete = 1 WHERE id = ?"
        };
        let result = match connection.parts() {
            Ok((connection, _)) => sqlx::query(sql)
                .bind(id)
                .execute(connection)
                .await
                .map_err(|error| ClawError::Database(error.to_string())),
            Err(error) => return Err(connection.discard(error).await),
        };
        match result {
            Ok(_) => connection.finish(ManagedWalOutcome::Committed).await,
            Err(error) => Err(connection.discard(error).await),
        }
    }

    pub(crate) async fn hydrate_messages(
        &self,
        messages: &mut [claw_api::Message],
        owner: &GraphOwner,
        budget: &claw_api::TaskBudget,
        mut additional_bytes: usize,
    ) -> Result<Vec<claw_api::ByteReservation>, ClawError> {
        let mut reserved = Vec::new();
        let limit = budget
            .checkpoint()
            .map_err(|error| ClawError::ResourceLimit(error.to_string()))?
            .limits
            .max_item_bytes;
        let latest_user = messages
            .iter()
            .rposition(|message| message.role == claw_api::Role::User);
        for (index, message) in messages.iter_mut().enumerate().rev() {
            if let claw_api::MessageContent::User { parts, .. } = &mut message.content {
                for part in parts.iter_mut().rev() {
                    let claw_api::ContentPart::ImageRef {
                        reference, detail, ..
                    } = &*part
                    else {
                        continue;
                    };
                    let encoded_length = usize::try_from(reference.length)
                        .map_err(|_| {
                            ClawError::ResourceLimit("saved input length overflow".into())
                        })?
                        .div_ceil(3)
                        .saturating_mul(4);
                    let encoded_overhead = claw_api::budget::serialized_json_size(
                        &claw_api::ContentPart::ImageBase64 {
                            media_type: reference.mime_type.clone(),
                            data: String::new(),
                            detail: *detail,
                        },
                        limit,
                    )
                    .map_err(|error| ClawError::ResourceLimit(error.to_string()))?;
                    let reference_bytes = claw_api::budget::serialized_json_size(part, limit)
                        .map_err(|error| ClawError::ResourceLimit(error.to_string()))?;
                    let growth = encoded_length
                        .saturating_add(encoded_overhead)
                        .saturating_sub(reference_bytes);
                    if reserved.len() == 8 || growth > additional_bytes {
                        if Some(index) == latest_user {
                            return Err(ClawError::ResourceLimit(
                                "newest required user image does not fit the provider frame".into(),
                            ));
                        }
                        *part = claw_api::ContentPart::Text {
                            text: format!(
                                "[stored user image {}; omitted from this frame because of its media limit]",
                                reference.id
                            ),
                        };
                        continue;
                    }
                    let reservation = budget
                        .reserve_bytes(encoded_length.saturating_add(reference.length as usize))
                        .map_err(|error| ClawError::ResourceLimit(error.to_string()))?;
                    let bytes = self
                        .read(reference, &owner.namespace, &owner.thread_id)
                        .await?;
                    let media_type = reference.mime_type.clone();
                    let detail = *detail;
                    *part = claw_api::ContentPart::ImageBase64 {
                        media_type,
                        data: claw_api::media::encode_image_base64(&bytes),
                        detail,
                    };
                    reserved.push(reservation);
                    additional_bytes -= growth;
                }
            }
            if let claw_api::MessageContent::Tool(output) = &mut message.content {
                for content in output.content.iter_mut().rev() {
                    if let ToolContent::Media { reference } = content {
                        if reserved.len() == 8 {
                            *content = ToolContent::Text {
                                text: format!(
                                    "[stored observation {}; outside the current image window]",
                                    reference.id
                                ),
                            };
                            continue;
                        }
                        let encoded = reference
                            .length
                            .checked_add(2)
                            .and_then(|length| (length / 3).checked_mul(4))
                            .and_then(|length| usize::try_from(length).ok())
                            .ok_or_else(|| {
                                ClawError::ResourceLimit("encoded media length overflow".into())
                            })?;
                        let binary_overhead = claw_api::budget::serialized_json_size(
                            &ToolContent::Binary {
                                mime_type: reference.mime_type.clone(),
                                data: Vec::new(),
                            },
                            limit,
                        )
                        .map_err(|error| ClawError::ResourceLimit(error.to_string()))?;
                        let reference_bytes =
                            claw_api::budget::serialized_json_size(content, limit)
                                .map_err(|error| ClawError::ResourceLimit(error.to_string()))?;
                        let growth = binary_overhead
                            .saturating_add(encoded)
                            .saturating_sub(reference_bytes);
                        if growth > additional_bytes {
                            if reserved.is_empty() {
                                return Err(ClawError::ResourceLimit(
                                    "the newest required image does not fit the provider frame"
                                        .into(),
                                ));
                            }
                            let ToolContent::Media { reference } = content else {
                                continue;
                            };
                            *content = ToolContent::Text {
                                text: format!(
                                    "[observation {}; omitted from this provider frame because of its byte limit]",
                                    reference.id
                                ),
                            };
                            continue;
                        }
                        let ToolContent::Media { reference } = content else {
                            continue;
                        };
                        let reservation = budget
                            .reserve_bytes(usize::try_from(reference.length).map_err(|_| {
                                ClawError::ResourceLimit(
                                    "media length cannot be represented".into(),
                                )
                            })?)
                            .map_err(|error| ClawError::ResourceLimit(error.to_string()))?;
                        let data = self
                            .read(reference, &owner.namespace, &owner.thread_id)
                            .await?;
                        let mime_type = reference.mime_type.clone();
                        *content = ToolContent::Binary { mime_type, data };
                        reserved.push(reservation);
                        additional_bytes -= growth;
                    }
                }
            }
        }
        Ok(reserved)
    }
}

fn managed_media_file_id(name: &str) -> Option<&str> {
    let id = name
        .strip_suffix(".bin")
        .or_else(|| name.strip_prefix('.')?.strip_suffix(".tmp"))?;
    (id.len() == 32
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
    .then_some(id)
}

fn remove_managed_media_file(root: &Path, file: &Path, length: u64) -> Result<u64, ClawError> {
    match std::fs::symlink_metadata(file) {
        Ok(metadata)
            if metadata.is_file()
                && !metadata.file_type().is_symlink()
                && metadata.len() == length =>
        {
            std::fs::remove_file(file)
                .map_err(|error| ClawError::Io(format!("remove managed media: {error}")))?;
            #[cfg(unix)]
            std::fs::File::open(root)
                .and_then(|directory| directory.sync_all())
                .map_err(|error| ClawError::Io(error.to_string()))?;
            #[cfg(not(unix))]
            let _ = root;
            Ok(length)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        _ => Err(ClawError::Serialization(
            "retired media is not a managed regular file".into(),
        )),
    }
}

fn publish_file(root: &Path, id: &str, data: &[u8]) -> Result<(), ClawError> {
    use std::io::Write;
    let temporary = root.join(format!(".{id}.tmp"));
    let final_path = root.join(format!("{id}.bin"));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|error| ClawError::Io(format!("create managed media: {error}")))?;
    file.write_all(data)
        .and_then(|()| file.sync_all())
        .map_err(|error| ClawError::Io(format!("sync media: {error}")))?;
    drop(file);
    std::fs::rename(&temporary, final_path)
        .map_err(|error| ClawError::Io(format!("publish media: {error}")))?;
    #[cfg(unix)]
    std::fs::File::open(root)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| ClawError::Io(format!("sync media directory: {error}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use claw_api::{
        ChatRequest, Provider, Response, StreamChunk, Tool, ToolCompletionEvidence,
        ToolLocalWorkLifetime, ToolRecoveryCapabilities, ToolSemantics,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct InputVision(
        Arc<AtomicUsize>,
        Arc<tokio::sync::Notify>,
        Arc<tokio::sync::Notify>,
    );
    #[async_trait]
    impl Provider for InputVision {
        fn name(&self) -> &'static str {
            "input-vision"
        }
        fn capabilities(&self) -> claw_api::ProviderCapabilities {
            claw_api::ProviderCapabilities::openai_chat_completions()
        }
        fn supports_bounded_io(&self) -> bool {
            true
        }
        fn supports_request_cancellation(&self) -> bool {
            true
        }
        async fn is_available(&self) -> bool {
            false
        }
        async fn warmup(&self) -> claw_api::Result<()> {
            Ok(())
        }
        async fn models(&self) -> claw_api::Result<Vec<String>> {
            Ok(Vec::new())
        }
        async fn chat(&self, request: &ChatRequest) -> claw_api::Result<Response> {
            self.0.fetch_add(1, Ordering::SeqCst);
            assert!(
                request.input_parts.is_none(),
                "media must have one provider projection"
            );
            let Some(claw_api::MessageContent::User { parts, .. }) = request
                .messages
                .iter()
                .rev()
                .find(|message| message.role == claw_api::Role::User)
                .map(|message| &message.content)
            else {
                panic!("persistent user content was lost");
            };
            assert!(
                parts
                    .iter()
                    .any(|part| matches!(part, claw_api::ContentPart::ImageBase64 { .. }))
            );
            assert!(
                !parts
                    .iter()
                    .any(|part| matches!(part, claw_api::ContentPart::ImageRef { .. }))
            );
            self.1.notify_one();
            self.2.notified().await;
            Ok(Response {
                content: Some("observed saved image".into()),
                tool_calls: None,
                finish_reason: Some("stop".into()),
                usage: None,
            })
        }
        async fn stream_chat(
            &self,
            _: &ChatRequest,
        ) -> claw_api::Result<
            Box<dyn futures::Stream<Item = claw_api::Result<StreamChunk>> + Send + Unpin>,
        > {
            Err(ClawError::Provider("not streaming".into()))
        }
    }

    #[tokio::test]
    async fn user_image_is_saved_once_and_checkpoint_and_history_reuse_owned_references() {
        use crate::{RuntimeController, RuntimeFacade, RuntimeProfile, RuntimeServices};
        let directory = tempfile::tempdir().unwrap();
        let mut config = claw_config::Config::default();
        config.workspace.root = directory.path().into();
        config.workspace.memory_dir = directory.path().join("runtime");
        config.workspace.logs_dir = directory.path().join("logs");
        config.workspace.temp_dir = directory.path().join("tmp");
        config.memory.path = directory.path().join("memory.db");
        config.agent.stream = false;
        let services = Arc::new(
            RuntimeServices::start(&config, RuntimeProfile::PcAgent)
                .await
                .unwrap(),
        );
        let calls = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let provider: Arc<dyn Provider> =
            Arc::new(InputVision(calls.clone(), entered.clone(), release.clone()));
        let factory = provider.clone();
        let controller = Arc::new(
            RuntimeController::new(
                directory.path().join("config.toml"),
                config.clone(),
                provider,
                services.runtime_bindings(),
                Arc::new(move |_| Ok(factory.clone())),
            )
            .unwrap(),
        );
        let facade = RuntimeFacade::new(controller, services.clone());
        facade.initialize().await.unwrap();
        services
            .session_manager()
            .ensure_session("input-thread", "Input")
            .await
            .unwrap();
        let request = claw_api::CommandRequest {
            thread_id: "input-thread".into(),
            request_id: "input-request".into(),
            user_message: "inspect image".into(),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: vec![claw_api::ContentPart::ImageBase64 {
                media_type: "image/png".into(),
                data: claw_api::media::encode_image_base64(&vec![42_u8; 80 * 1024]),
                detail: Some(claw_api::ImageDetail::Low),
            }],
            skill_invocations: None,
        };
        let accepted = facade.start(request.clone()).await.unwrap();
        if tokio::time::timeout(std::time::Duration::from_secs(10), entered.notified())
            .await
            .is_err()
        {
            let snapshot = facade.get_run_snapshot(&accepted.run_id).await;
            release.notify_one();
            let _ = facade
                .cancel(&accepted.run_id, "vision fixture did not start")
                .await;
            facade.shutdown().await.unwrap();
            panic!("vision fixture did not start: {snapshot:?}");
        }
        let record = services
            .session_manager()
            .get_request_by_run("runtime", &accepted.run_id)
            .await
            .unwrap()
            .unwrap();
        let [claw_api::ContentPart::ImageRef { reference, .. }] = record.input_parts.as_slice()
        else {
            panic!("input did not normalize");
        };
        let checkpoint = services
            .checkpoint_manager()
            .load(&accepted.trace_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(checkpoint.input_parts, record.input_parts);
        assert!(
            matches!(&checkpoint.messages.last().unwrap().content,claw_api::MessageContent::User {parts,..} if parts==&record.input_parts)
        );
        assert_eq!(
            services
                .media_store()
                .read(reference, "runtime", "input-thread")
                .await
                .unwrap()
                .len(),
            80 * 1024
        );
        assert!(
            services
                .media_store()
                .read(reference, "runtime", "another-owner")
                .await
                .is_err()
        );
        let duplicate = facade.start(request.clone()).await.unwrap();
        assert!(duplicate.replay);
        assert_eq!(duplicate.run_id, accepted.run_id);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let mut wrong = request.clone();
        wrong.input_parts = vec![claw_api::ContentPart::ImageBase64 {
            media_type: "image/png".into(),
            data: "AQI=".into(),
            detail: None,
        }];
        assert!(facade.start(wrong).await.is_err());
        let mut forged = request.clone();
        forged.request_id = "forged".into();
        forged.input_parts = record.input_parts.clone();
        assert!(facade.start(forged).await.is_err());
        release.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if facade
                    .get_run_snapshot(&accepted.run_id)
                    .await
                    .unwrap()
                    .state
                    == claw_api::RunLifecycleState::CompletedPendingAck
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        facade.acknowledge(&accepted.run_id).await.unwrap();
        assert!(facade.start(request).await.unwrap().replay);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let objects: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM media_objects")
            .fetch_one(&services.media_store().pool)
            .await
            .unwrap();
        assert_eq!(objects, 1);
        assert_eq!(
            services
                .media_store()
                .collect(services.session_manager())
                .await
                .unwrap()
                .removed_objects,
            0,
            "history references must protect an acknowledged user image"
        );
        let history = services
            .session_manager()
            .get("input-thread")
            .await
            .unwrap()
            .unwrap();
        assert!(history.messages.iter().any(|message|matches!(&message.content,claw_api::MessageContent::User {parts,..} if parts==&record.input_parts)));
        facade.shutdown().await.unwrap();
        drop(facade);
        services.shutdown().await.unwrap();
        drop(services);
        let reopened = RuntimeServices::start(&config, RuntimeProfile::PcAgent)
            .await
            .unwrap();
        let history = reopened
            .session_manager()
            .get("input-thread")
            .await
            .unwrap()
            .unwrap();
        assert!(history.messages.iter().any(|message|matches!(&message.content,claw_api::MessageContent::User {parts,..} if parts==&record.input_parts)));
        let mut provider_messages = history.messages.clone();
        let budget =
            claw_api::TaskBudget::new(Default::default(), std::time::Instant::now()).unwrap();
        let owner = GraphOwner {
            namespace: "runtime".into(),
            thread_id: "input-thread".into(),
            request_id: "input-request".into(),
            trace_id: accepted.trace_id,
        };
        let retained = reopened
            .media_store()
            .hydrate_messages(&mut provider_messages, &owner, &budget, 256 * 1024)
            .await
            .unwrap();
        assert_eq!(retained.len(), 1);
        drop(retained);
        let reference_bytes = serde_json::to_vec(&history.messages).unwrap().len();
        let encoded_bytes = serde_json::to_vec(&provider_messages).unwrap().len();
        let growth = encoded_bytes - reference_bytes;
        let mut exact_frame = history.messages.clone();
        let exact = reopened
            .media_store()
            .hydrate_messages(&mut exact_frame, &owner, &budget, growth)
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_vec(&exact_frame).unwrap().len(),
            encoded_bytes
        );
        drop(exact);
        let mut undersized = history.messages.clone();
        assert!(
            reopened
                .media_store()
                .hydrate_messages(&mut undersized, &owner, &budget, growth - 1)
                .await
                .is_err()
        );
        let mut multi_image = history.messages.clone();
        let user = multi_image
            .iter_mut()
            .find(|message| message.role == claw_api::Role::User)
            .unwrap();
        let claw_api::MessageContent::User { parts, .. } = &mut user.content else {
            panic!("original user image is missing");
        };
        parts.push(record.input_parts[0].clone());
        assert!(
            reopened
                .media_store()
                .hydrate_messages(&mut multi_image, &owner, &budget, growth)
                .await
                .is_err(),
            "every image in the latest user request is required"
        );
        assert_eq!(budget.snapshot().retained_bytes, 0);
        let mut older_frame = history.messages.clone();
        older_frame.push(claw_api::Message {
            role: claw_api::Role::User,
            content: "a later text request".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        });
        assert!(
            reopened
                .media_store()
                .hydrate_messages(&mut older_frame, &owner, &budget, 0)
                .await
                .unwrap()
                .is_empty()
        );
        let path = reopened
            .media_store()
            .root
            .join(format!("{}.bin", reference.id));
        std::fs::write(&path, b"damaged original image").unwrap();
        let mut corrupted_messages = history.messages.clone();
        assert!(
            reopened
                .media_store()
                .hydrate_messages(&mut corrupted_messages, &owner, &budget, 256 * 1024)
                .await
                .is_err()
        );
        assert!(reopened.shutdown().await.is_err());
        std::fs::write(path, vec![42_u8; 80 * 1024]).unwrap();
        reopened.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn collection_reclaims_unreferenced_publication_files_and_keeps_recovery_evidence() {
        let directory = tempfile::tempdir().unwrap();
        let mut config = claw_config::Config::default();
        config.workspace.root = directory.path().into();
        config.workspace.memory_dir = directory.path().join("runtime");
        config.workspace.logs_dir = directory.path().join("logs");
        config.workspace.temp_dir = directory.path().join("tmp");
        config.memory.path = directory.path().join("memory.db");
        let services = Arc::new(
            crate::RuntimeServices::start(&config, crate::RuntimeProfile::PcAgent)
                .await
                .unwrap(),
        );
        let media = services.media_store();
        let memory_write = services
            .session_manager()
            .try_lock_media_reference_writes()
            .unwrap();
        let blocked = services.maintenance_once().await.unwrap();
        assert!(blocked.busy, "maintenance must report deferred media work");
        assert!(blocked.media.busy);
        drop(memory_write);
        let ids = ["a".repeat(32), "b".repeat(32), "c".repeat(32)];
        let data = vec![42_u8; 80 * 1024];
        let mut reservation = media
            .limiter
            .reserve(&[StorageDemand {
                class: StorageClass::MediaFiles,
                bytes: (data.len() * 2 + 10) as u64,
            }])
            .await
            .unwrap();
        publish_file(&media.root, &ids[0], &data).unwrap();
        publish_file(&media.root, &ids[1], &data).unwrap();
        let interrupted = media.root.join(format!(".{}.tmp", ids[2]));
        std::fs::write(&interrupted, b"unfinished").unwrap();
        claw_api::storage_budget::commit_storage_reservation(reservation.as_mut())
            .await
            .unwrap();
        let unknown = media.root.join("unknown-source.txt");
        std::fs::write(&unknown, b"keep unknown files").unwrap();
        let sessions = services.session_manager();
        sessions
            .ensure_session("orphan-recovery", "Recovery evidence")
            .await
            .unwrap();
        sessions
            .save_messages(
                "orphan-recovery",
                &[claw_api::Message {
                    role: claw_api::Role::Assistant,
                    content: format!("recovery evidence {}", ids[1]).into(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                }],
            )
            .await
            .unwrap();
        let report = media.collect(sessions).await.unwrap();
        assert_eq!(report.removed_objects, 0);
        assert_eq!(report.removed_orphan_files, 2);
        assert_eq!(report.removed_file_bytes, data.len() as u64 + 10);
        assert!(!media.root.join(format!("{}.bin", ids[0])).exists());
        assert!(!interrupted.exists());
        assert!(media.root.join(format!("{}.bin", ids[1])).exists());
        assert_eq!(std::fs::read(&unknown).unwrap(), b"keep unknown files");
        assert_eq!(media.collect(sessions).await.unwrap().removed_file_bytes, 0);
        let orphan_ids: Vec<_> = (0..40).map(|index| format!("d{index:031x}")).collect();
        let orphan_data = b"orphan";
        let mut reservation = media
            .limiter
            .reserve(&[StorageDemand {
                class: StorageClass::MediaFiles,
                bytes: (orphan_ids.len() * orphan_data.len()) as u64,
            }])
            .await
            .unwrap();
        for id in &orphan_ids {
            publish_file(&media.root, id, orphan_data).unwrap();
        }
        claw_api::storage_budget::commit_storage_reservation(reservation.as_mut())
            .await
            .unwrap();
        let first = media.collect(sessions).await.unwrap();
        assert_eq!(first.removed_orphan_files, 32);
        assert_eq!(first.removed_file_bytes, 192);
        assert!(first.orphan_scan_deferred);
        assert!(!first.busy);
        let second = media.collect(sessions).await.unwrap();
        assert_eq!(second.removed_orphan_files, 8);
        assert_eq!(second.removed_file_bytes, 48);
        assert!(!second.orphan_scan_deferred);
        assert!(!second.busy);
        for id in &orphan_ids {
            assert!(!media.root.join(format!("{id}.bin")).exists());
        }
        assert_eq!(
            std::fs::read(media.root.join(format!("{}.bin", ids[1]))).unwrap(),
            data
        );
        assert_eq!(std::fs::read(&unknown).unwrap(), b"keep unknown files");
        let paged_ids: Vec<_> = (0..513).map(|index| format!("e{index:031x}")).collect();
        let mut reservation = media
            .limiter
            .reserve(&[StorageDemand {
                class: StorageClass::MediaFiles,
                bytes: paged_ids.len() as u64,
            }])
            .await
            .unwrap();
        for id in &paged_ids {
            publish_file(&media.root, id, b"x").unwrap();
        }
        claw_api::storage_budget::commit_storage_reservation(reservation.as_mut())
            .await
            .unwrap();
        // Pick an actual directory entry beyond the first bounded scan; do not
        // assume that directory enumeration follows filename or creation order.
        let deferred_id = std::fs::read_dir(&media.root)
            .unwrap()
            .skip(512)
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .find_map(|name| {
                managed_media_file_id(&name)
                    .filter(|id| paged_ids.iter().any(|candidate| candidate.as_str() == *id))
                    .map(str::to_owned)
            })
            .unwrap();
        let retained: Vec<_> = paged_ids
            .iter()
            .filter(|id| id.as_str() != deferred_id.as_str())
            .cloned()
            .collect();
        sessions
            .save_messages(
                "orphan-recovery",
                &[claw_api::Message {
                    role: claw_api::Role::Assistant,
                    content: format!("recovery evidence {} {}", ids[1], retained.join(" ")).into(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                }],
            )
            .await
            .unwrap();
        let first_page = media.collect(sessions).await.unwrap();
        assert_eq!(first_page.removed_orphan_files, 0);
        assert!(first_page.orphan_scan_deferred);
        let next_page = media.collect(sessions).await.unwrap();
        assert_eq!(
            next_page.removed_orphan_files, 1,
            "protected directory entries must not starve later orphan files"
        );
        assert_eq!(next_page.removed_file_bytes, 1);
        assert!(!media.root.join(format!("{deferred_id}.bin")).exists());
        assert!(
            retained
                .iter()
                .all(|id| media.root.join(format!("{id}.bin")).is_file())
        );
        #[cfg(unix)]
        {
            let outside = directory.path().join("outside.bin");
            std::fs::write(&outside, b"outside evidence").unwrap();
            let link = media.root.join(format!("{}.bin", ids[0]));
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            assert_eq!(media.collect(sessions).await.unwrap().removed_file_bytes, 0);
            assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
            assert_eq!(std::fs::read(&outside).unwrap(), b"outside evidence");
            let refused = services.shutdown().await.unwrap_err();
            assert!(refused.to_string().contains("unaccounted symlink"));
            assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
            assert_eq!(std::fs::read(&outside).unwrap(), b"outside evidence");
            std::fs::remove_file(link).unwrap();
        }
        services.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn collection_protects_history_and_pending_graphs_and_finishes_interrupted_deletion() {
        let directory = tempfile::tempdir().unwrap();
        let mut config = claw_config::Config::default();
        config.workspace.root = directory.path().into();
        config.workspace.memory_dir = directory.path().join("runtime");
        config.workspace.logs_dir = directory.path().join("logs");
        config.workspace.temp_dir = directory.path().join("tmp");
        config.memory.path = directory.path().join("memory.db");
        let services = crate::RuntimeServices::start(&config, crate::RuntimeProfile::PcAgent)
            .await
            .unwrap();
        let media = services.media_store();
        let memory_write = services
            .session_manager()
            .try_lock_media_reference_writes()
            .unwrap();
        let blocked = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            media.collect(services.session_manager()),
        )
        .await
        .expect("collection must defer rather than wait for the memory writer")
        .unwrap();
        assert!(blocked.busy);
        assert_eq!(blocked.removed_objects, 0);
        assert!(media.operation.try_exclusive().await.unwrap().is_some());
        drop(memory_write);
        let protected: Vec<_> = (0..40).map(|index| format!("{index:032x}")).collect();
        let ids = [
            "11111111111111111111111111111111",
            "22222222222222222222222222222222",
            "33333333333333333333333333333333",
            "44444444444444444444444444444444",
        ];
        let data = vec![42_u8; 80 * 1024];
        let digest = format!("{:x}", Sha256::digest(&data));
        let mut file_guard = media
            .limiter
            .reserve(&[StorageDemand {
                class: StorageClass::MediaFiles,
                bytes: data.len() as u64 * 3,
            }])
            .await
            .unwrap();
        for id in &ids[..3] {
            publish_file(&media.root, id, &data).unwrap();
        }
        claw_api::storage_budget::commit_storage_reservation(file_guard.as_mut())
            .await
            .unwrap();
        let db_guard = media
            .limiter
            .reserve(&[
                StorageDemand {
                    class: StorageClass::GraphDatabase,
                    bytes: 256 * 1024,
                },
                StorageDemand {
                    class: StorageClass::GraphWalRecovery,
                    bytes: media.transaction_growth_bytes,
                },
            ])
            .await
            .unwrap();
        let reservation =
            claw_memory::sqlite::ManagedWalReservation::new(db_guard, WalDatabase::Graph, None)
                .await
                .unwrap();
        let mut managed =
            ManagedWalConnection::bind(media.pool.clone(), media.vfs.clone(), reservation)
                .await
                .unwrap();
        {
            let (connection, _) = managed.parts().unwrap();
            use sqlx::Connection as _;
            let mut transaction = connection.begin_with("BEGIN IMMEDIATE").await.unwrap();
            for id in &protected {
                sqlx::query("INSERT INTO graph_runs (run_id, data) VALUES (?, ?)")
                    .bind(id)
                    .bind(serde_json::to_vec(&serde_json::json!({"collected": true})).unwrap())
                    .execute(&mut *transaction)
                    .await
                    .unwrap();
                sqlx::query("INSERT INTO media_objects (id, mime_type, length, sha256, namespace, thread_id, request_id, trace_id, run_id, action_id, source, inline_data, created_at) VALUES (?, 'image/png', 1, ?, 'runtime', 'gc-thread', 'request', 'trace', ?, 'capture', 'test', ?, '2026-11-20')")
                    .bind(id).bind(format!("{:x}", Sha256::digest([42_u8]))).bind(id).bind(vec![42_u8])
                    .execute(&mut *transaction).await.unwrap();
            }
            for (index, id) in ids.iter().enumerate() {
                sqlx::query("INSERT INTO graph_runs (run_id, data) VALUES (?, ?)")
                    .bind(id)
                    .bind(
                        serde_json::to_vec(&serde_json::json!({"collected": index != 1})).unwrap(),
                    )
                    .execute(&mut *transaction)
                    .await
                    .unwrap();
                sqlx::query("INSERT INTO media_objects (id, mime_type, length, sha256, namespace, thread_id, request_id, trace_id, run_id, action_id, source, inline_data, created_at, pending_delete) VALUES (?, 'image/png', ?, ?, 'runtime', 'gc-thread', 'request', 'trace', ?, 'capture', 'test', NULL, '2026-11-20', ?)")
                    .bind(id).bind(data.len() as i64).bind(&digest).bind(id).bind(i64::from(index == 3))
                    .execute(&mut *transaction).await.unwrap();
            }
            transaction.commit().await.unwrap();
        }
        managed.finish(ManagedWalOutcome::Committed).await.unwrap();
        let sessions = services.session_manager();
        sessions
            .ensure_session("gc-thread", "Protected media")
            .await
            .unwrap();
        sessions
            .save_messages(
                "gc-thread",
                &[claw_api::Message {
                    role: claw_api::Role::User,
                    content: format!("Keep observation {} and {}", ids[0], protected.join(" "))
                        .into(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                }],
            )
            .await
            .unwrap();
        let busy_guard = media.operation.shared().await.unwrap();
        assert!(media.collect(sessions).await.unwrap().busy);
        drop(busy_guard);
        let first = media.collect(sessions).await.unwrap();
        assert!(!first.busy);
        assert_eq!(first.removed_objects, 0);
        let reopened = MediaStore::open(
            media.pool.clone(),
            media.vfs.clone(),
            media.limiter.clone(),
            &config.workspace.memory_dir,
            &config.workspace.memory_dir.join("graph-checkpoints.db"),
            config.runtime.resources.storage,
        )
        .await
        .unwrap();
        assert_eq!(
            reopened.collect(sessions).await.unwrap().removed_objects,
            0,
            "reopening starts a fresh bounded pass without inheriting a stale cursor"
        );
        drop(reopened);
        let report = media.collect(sessions).await.unwrap();
        assert_eq!(
            report.removed_objects, 2,
            "protected oldest objects must not starve later reclaimable objects"
        );
        assert_eq!(
            report.removed_file_bytes,
            data.len() as u64,
            "an already removed file must not count twice"
        );
        for id in &ids[..2] {
            assert!(media.root.join(format!("{id}.bin")).exists());
        }
        assert!(!media.root.join(format!("{}.bin", ids[2])).exists());
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM media_objects")
            .fetch_one(&media.pool)
            .await
            .unwrap();
        assert_eq!(remaining, 2 + protected.len() as i64);
        assert_eq!(media.collect(sessions).await.unwrap().removed_objects, 0);
        sessions
            .save_messages(
                "gc-thread",
                &[claw_api::Message {
                    role: claw_api::Role::User,
                    content: format!("Keep observation {}", ids[0]).into(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                }],
            )
            .await
            .unwrap();
        // Recheck the current protection set when finishing the tail, then wrap
        // to the formerly protected first page without exceeding either page.
        assert_eq!(media.collect(sessions).await.unwrap().removed_objects, 8);
        assert_eq!(media.collect(sessions).await.unwrap().removed_objects, 32);
        assert_eq!(media.collect(sessions).await.unwrap().removed_objects, 0);
        services.shutdown().await.unwrap();
    }

    struct ImageTool {
        data: Arc<Vec<u8>>,
        calls: Arc<AtomicUsize>,
    }
    #[async_trait]
    impl Tool for ImageTool {
        fn name(&self) -> &str {
            "test_image_capture"
        }
        fn description(&self) -> &str {
            "Return one bounded observation"
        }
        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type":"object"})
        }
        fn semantics(&self) -> ToolSemantics {
            ToolSemantics {
                read_only: true,
                idempotent: false,
                destructive: false,
                external_side_effect: false,
                safety_action: false,
            }
        }
        fn recovery_capabilities_for(&self, _: &serde_json::Value) -> ToolRecoveryCapabilities {
            ToolRecoveryCapabilities {
                local_work: ToolLocalWorkLifetime::FutureOwnsWork,
                completion: ToolCompletionEvidence::ExecutionFinished,
                ..Default::default()
            }
        }
        async fn execute(&self, _: serde_json::Value) -> claw_api::Result<String> {
            Err(ClawError::Tool("structured output required".into()))
        }
        async fn execute_output(&self, _: serde_json::Value) -> claw_api::Result<ToolOutput> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(ToolOutput {
                is_error: false,
                content: vec![ToolContent::Binary {
                    mime_type: "image/png".into(),
                    data: self.data.as_ref().clone(),
                }],
            })
        }
    }

    struct NoCalls(Arc<AtomicUsize>);
    #[async_trait]
    impl Provider for NoCalls {
        fn name(&self) -> &'static str {
            "media-no-model"
        }
        async fn is_available(&self) -> bool {
            false
        }
        async fn warmup(&self) -> claw_api::Result<()> {
            Ok(())
        }
        async fn models(&self) -> claw_api::Result<Vec<String>> {
            Ok(Vec::new())
        }
        async fn chat(&self, _: &ChatRequest) -> claw_api::Result<Response> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(ClawError::Provider("no model path expected".into()))
        }
        async fn stream_chat(
            &self,
            _: &ChatRequest,
        ) -> claw_api::Result<
            Box<dyn futures::Stream<Item = claw_api::Result<StreamChunk>> + Send + Unpin>,
        > {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(ClawError::Provider("no stream path expected".into()))
        }
    }

    #[tokio::test]
    async fn graph_media_survives_reopen_and_replay_without_recapture_and_rejects_damage_or_wrong_owner()
     {
        use crate::{
            CheckpointStore, GraphCommand, GraphOutcome, RuntimeController, RuntimeFacade,
            RuntimeProfile, RuntimeServices,
        };
        let directory = tempfile::tempdir().unwrap();
        for (size, cancel_during_publication) in
            [(1024_usize, false), (80 * 1024, false), (80 * 1024, true)]
        {
            let root = directory
                .path()
                .join(format!("{size}-{cancel_during_publication}"));
            std::fs::create_dir_all(root.join("skills/capture")).unwrap();
            std::fs::write(root.join("skills/capture/SKILL.md"), "---\nname: capture\ndescription: capture a bounded observation\nallowed_tools: [test_image_capture]\ninput_schema:\n  type: object\n  additionalProperties: false\nexecution:\n  steps:\n    - action: test_image_capture\n      args: {}\n---\nCapture once.\n").unwrap();
            let mut config = claw_config::Config::default();
            config.workspace.root = root.clone();
            config.workspace.memory_dir = root.join("runtime");
            config.workspace.logs_dir = root.join("logs");
            config.workspace.temp_dir = root.join("tmp");
            config.memory.path = root.join("memory.sqlite3");
            config.agent.stream = false;
            config
                .extensions
                .skills
                .push(claw_config::SkillSourceConfig {
                    path: root.join("skills/capture"),
                    required: true,
                    timeout_ms: None,
                });
            let data = Arc::new(vec![42_u8; size]);
            let calls = Arc::new(AtomicUsize::new(0));
            let provider_calls = Arc::new(AtomicUsize::new(0));
            let services = Arc::new(
                RuntimeServices::start_with_tools(
                    &config,
                    RuntimeProfile::PcAgent,
                    vec![Arc::new(ImageTool {
                        data: data.clone(),
                        calls: calls.clone(),
                    })],
                )
                .await
                .unwrap(),
            );
            let provider: Arc<dyn Provider> = Arc::new(NoCalls(provider_calls.clone()));
            let factory = provider.clone();
            let controller = Arc::new(
                RuntimeController::new(
                    root.join("config.toml"),
                    config.clone(),
                    provider,
                    services.runtime_bindings(),
                    Arc::new(move |_| Ok(factory.clone())),
                )
                .unwrap(),
            );
            let facade = RuntimeFacade::new(controller, services.clone());
            facade.initialize().await.unwrap();
            services
                .session_manager()
                .ensure_session("media-thread", "Media")
                .await
                .unwrap();
            let pause = if cancel_during_publication {
                let pause = Arc::new(MediaPublicationPause::default());
                *services.media_store().publication_pause.lock().unwrap() = Some(pause.clone());
                Some(pause)
            } else {
                None
            };
            let accepted = facade
                .start(claw_api::CommandRequest {
                    thread_id: "media-thread".into(),
                    request_id: "capture-request".into(),
                    user_message: "capture".into(),
                    snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
                    agent_id: None,
                    input_parts: Vec::new(),
                    skill_invocations: Some(vec![claw_api::SkillInvocation {
                        skill: "capture".into(),
                        arguments: serde_json::json!({}),
                    }]),
                })
                .await
                .unwrap();
            if let Some(pause) = pause {
                tokio::time::timeout(std::time::Duration::from_secs(10), pause.reached.notified())
                    .await
                    .unwrap();
                facade
                    .cancel(&accepted.run_id, "cancel during media persistence")
                    .await
                    .unwrap();
                pause.release.notify_one();
            }
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    let snapshot = facade.get_run_snapshot(&accepted.run_id).await.unwrap();
                    if snapshot.state
                        == if cancel_during_publication {
                            claw_api::RunLifecycleState::Cancelled
                        } else {
                            claw_api::RunLifecycleState::CompletedPendingAck
                        }
                    {
                        break;
                    }
                    assert!(
                        !snapshot.state.is_terminal(),
                        "media capture failed: {:?}",
                        snapshot.error
                    );
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let records = services
                .checkpoint_store()
                .pending_action_page(None, 32, 1024 * 1024)
                .await
                .unwrap();
            assert!(
                records.records.is_empty(),
                "a committed capture must not be pending"
            );
            let pool = services.checkpoint_manager().shared_pool();
            let (bytes,): (Vec<u8>,) = sqlx::query_as("SELECT tool_actions.data FROM tool_actions JOIN graph_runs USING(run_id) WHERE graph_runs.owner_trace_id = ? AND json_extract(CAST(tool_actions.data AS TEXT), '$.tool_name') = 'test_image_capture'")
                .bind(&accepted.trace_id).fetch_one(&pool).await.unwrap();
            let action: crate::ToolActionRecord = serde_json::from_slice(&bytes).unwrap();
            let output = action.output.clone().unwrap();
            let [ToolContent::Media { reference }] = output.content.as_slice() else {
                panic!("media was not normalized");
            };
            assert_eq!(
                services
                    .media_store()
                    .read(reference, "runtime", "media-thread")
                    .await
                    .unwrap(),
                *data
            );
            assert!(
                services
                    .media_store()
                    .read(reference, "runtime", "another-thread")
                    .await
                    .is_err()
            );
            if size <= INLINE_BYTES {
                assert!(
                    !services
                        .media_store()
                        .root
                        .join(format!("{}.bin", reference.id))
                        .exists()
                );
            } else {
                assert_eq!(
                    services.storage_status().await.unwrap().media_file_bytes,
                    size as u64
                );
            }
            let owner = GraphOwner {
                namespace: "runtime".into(),
                thread_id: "media-thread".into(),
                request_id: "capture-request".into(),
                trace_id: accepted.trace_id.clone(),
            };
            let graph = services
                .checkpoint_store()
                .load(&action.run_id)
                .await
                .unwrap()
                .unwrap();
            let budget = graph.state.budget.clone().unwrap();
            let original_output = output.clone();
            let media_ref = reference.clone();
            let mut messages: Vec<_> = (0..9)
                .map(|index| claw_api::Message {
                    role: claw_api::Role::Tool,
                    content: output.clone().into(),
                    name: Some("capture".into()),
                    tool_call_id: Some(format!("capture-{index}")),
                    tool_calls: None,
                })
                .collect();
            let projection_budget =
                claw_api::TaskBudget::new(Default::default(), std::time::Instant::now()).unwrap();
            let reservations = services
                .media_store()
                .hydrate_messages(&mut messages, &owner, &projection_budget, usize::MAX)
                .await
                .unwrap();
            assert_eq!(reservations.len(), 8);
            assert!(
                matches!(&messages[0].content, claw_api::MessageContent::Tool(output) if matches!(output.content[0], ToolContent::Text { .. }))
            );
            assert!(
                matches!(original_output.content[0], ToolContent::Media { .. }),
                "provider projection must not rewrite durable history"
            );
            drop(reservations);
            let mut limited_messages: Vec<_> = (0..3)
                .map(|index| claw_api::Message {
                    role: claw_api::Role::Tool,
                    content: output.clone().into(),
                    name: Some("capture".into()),
                    tool_call_id: Some(format!("limited-{index}")),
                    tool_calls: None,
                })
                .collect();
            let limited_reservations = services
                .media_store()
                .hydrate_messages(&mut limited_messages, &owner, &projection_budget, size * 2)
                .await
                .unwrap();
            assert_eq!(
                limited_reservations.len(),
                1,
                "older images must give way to the actual encoded frame limit"
            );
            drop(limited_reservations);
            let mut too_small = vec![claw_api::Message {
                role: claw_api::Role::Tool,
                content: output.clone().into(),
                name: Some("capture".into()),
                tool_call_id: Some("required".into()),
                tool_calls: None,
            }];
            assert!(
                services
                    .media_store()
                    .hydrate_messages(&mut too_small, &owner, &projection_budget, 0)
                    .await
                    .is_err(),
                "the newest required image cannot be silently omitted"
            );
            drop(pool);
            facade.shutdown().await.unwrap();
            drop(facade);
            services.shutdown().await.unwrap();
            drop(services);
            let reopened = RuntimeServices::start_with_tools(
                &config,
                RuntimeProfile::PcAgent,
                vec![Arc::new(ImageTool {
                    data: data.clone(),
                    calls: calls.clone(),
                })],
            )
            .await
            .unwrap();
            let budget = claw_api::TaskBudget::from_checkpoint(
                budget,
                std::time::Instant::now(),
                chrono::Utc::now(),
            )
            .unwrap();
            let replay = reopened
                .graph_runner
                .command_with_owner_and_budget(
                    GraphCommand::StartWithSnapshot {
                        run_id: graph.run_id.clone(),
                        thread_id: graph.thread_id.clone(),
                        goal: graph.state.goal.clone(),
                        action: graph.state.action.clone(),
                        snapshot_fingerprint: graph.state.snapshot_fingerprint.clone().unwrap(),
                    },
                    Some(owner.clone()),
                    budget,
                )
                .await;
            assert!(
                if cancel_during_publication {
                    matches!(replay, GraphOutcome::Cancelled)
                } else {
                    matches!(replay, GraphOutcome::Recovered(ref output) if output == &original_output)
                },
                "capture did not replay its original output: {replay:?}"
            );
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            assert_eq!(provider_calls.load(Ordering::SeqCst), 0);
            if size > INLINE_BYTES {
                let file = reopened
                    .media_store()
                    .root
                    .join(format!("{}.bin", media_ref.id));
                let mut changed = data.as_ref().clone();
                changed[0] ^= 1;
                for corrupted in [b"damaged".as_slice(), changed.as_slice()] {
                    std::fs::write(&file, corrupted).unwrap();
                    let error = reopened
                        .media_store()
                        .read(&media_ref, "runtime", "media-thread")
                        .await
                        .unwrap_err();
                    assert!(
                        matches!(error, ClawError::Serialization(ref reason) if reason == "media checksum or length verification failed"),
                        "{error}"
                    );
                    assert!(
                        reopened.shutdown().await.is_err(),
                        "a backup must not publish a committed result with damaged media"
                    );
                }
                std::fs::remove_file(&file).unwrap();
                let error = reopened
                    .media_store()
                    .read(&media_ref, "runtime", "media-thread")
                    .await
                    .unwrap_err();
                assert!(
                    matches!(error, ClawError::Io(ref reason) if reason.starts_with("inspect media:")),
                    "{error}"
                );
                assert!(
                    reopened.shutdown().await.is_err(),
                    "a backup must not publish a committed result with missing media"
                );
                std::fs::write(&file, data.as_ref()).unwrap();
            }
            reopened.shutdown().await.unwrap();
        }
    }

    #[tokio::test]
    async fn independent_review_media_quota_rejects_then_recovers_after_gc() {
        let directory = tempfile::tempdir().unwrap();
        let mut config = claw_config::Config::default();
        config.workspace.root = directory.path().into();
        config.workspace.memory_dir = directory.path().join("runtime");
        config.workspace.logs_dir = directory.path().join("logs");
        config.workspace.temp_dir = directory.path().join("tmp");
        config.memory.path = directory.path().join("memory.db");
        let cap = config.runtime.resources.storage.graph_db_bytes / 4;
        let services = crate::RuntimeServices::start(&config, crate::RuntimeProfile::PcAgent)
            .await
            .unwrap();
        let media = services.media_store();
        let sessions = services.session_manager();
        let protected = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let orphan = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let data = vec![42_u8; 80 * 1024];
        let length = data.len() as u64;
        let mut publication = media
            .limiter
            .reserve(&[StorageDemand {
                class: StorageClass::MediaFiles,
                bytes: 2 * length,
            }])
            .await
            .unwrap();
        publish_file(&media.root, protected, &data).unwrap();
        publish_file(&media.root, orphan, &data).unwrap();
        publication.commit().await.unwrap();
        let guard = media
            .limiter
            .reserve(&[
                StorageDemand {
                    class: StorageClass::GraphDatabase,
                    bytes: 256 * 1024,
                },
                StorageDemand {
                    class: StorageClass::GraphWalRecovery,
                    bytes: media.transaction_growth_bytes,
                },
            ])
            .await
            .unwrap();
        let reservation =
            claw_memory::sqlite::ManagedWalReservation::new(guard, WalDatabase::Graph, None)
                .await
                .unwrap();
        let mut connection =
            ManagedWalConnection::bind(media.pool.clone(), media.vfs.clone(), reservation)
                .await
                .unwrap();
        let reference = MediaRef {
            id: protected.into(),
            mime_type: "image/png".into(),
            length,
            sha256: format!("{:x}", Sha256::digest(&data)),
        };
        sqlx::query("INSERT INTO media_objects (id, mime_type, length, sha256, namespace, thread_id, request_id, trace_id, run_id, action_id, source, inline_data, created_at) VALUES (?, 'image/png', ?, ?, 'runtime', 'quota-thread', 'request', 'trace', 'quota-run', 'input', 'user-input', NULL, '2026-11-29')")
            .bind(protected).bind(length as i64).bind(&reference.sha256)
            .execute(connection.parts().unwrap().0).await.unwrap();
        connection
            .finish(ManagedWalOutcome::Committed)
            .await
            .unwrap();
        sessions
            .ensure_session("quota-thread", "Quota recovery")
            .await
            .unwrap();
        sessions
            .save_messages(
                "quota-thread",
                &[claw_api::Message {
                    role: claw_api::Role::User,
                    content: protected.into(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                }],
            )
            .await
            .unwrap();
        assert_eq!(
            services.storage_status().await.unwrap().media_file_bytes,
            2 * length
        );
        let mut full = media
            .limiter
            .reserve(&[StorageDemand {
                class: StorageClass::MediaFiles,
                bytes: cap - 2 * length,
            }])
            .await
            .unwrap();
        let rejected = match media
            .limiter
            .reserve(&[StorageDemand {
                class: StorageClass::MediaFiles,
                bytes: 1,
            }])
            .await
        {
            Ok(mut unexpected) => {
                unexpected.release().await.unwrap();
                panic!("full media quota admitted another byte");
            }
            Err(error) => error,
        };
        assert!(
            matches!(&rejected, ClawError::ResourceLimit(reason) if reason.contains("media_files")),
            "{rejected}"
        );
        assert_eq!(
            media
                .read(&reference, "runtime", "quota-thread")
                .await
                .unwrap(),
            data
        );
        let collected = media.collect(sessions).await.unwrap();
        assert_eq!(collected.removed_objects, 0);
        assert_eq!(collected.removed_orphan_files, 1);
        assert_eq!(collected.removed_file_bytes, length);
        assert_eq!(
            services.storage_status().await.unwrap().media_file_bytes,
            length
        );
        assert!(!media.root.join(format!("{orphan}.bin")).exists());
        assert_eq!(
            media
                .read(&reference, "runtime", "quota-thread")
                .await
                .unwrap(),
            data
        );
        let mut recovered = media
            .limiter
            .reserve(&[StorageDemand {
                class: StorageClass::MediaFiles,
                bytes: length,
            }])
            .await
            .unwrap();
        publish_file(&media.root, orphan, &data).unwrap();
        recovered.commit().await.unwrap();
        assert_eq!(
            services.storage_status().await.unwrap().media_file_bytes,
            2 * length
        );
        assert_eq!(
            std::fs::read(media.root.join(format!("{orphan}.bin"))).unwrap(),
            data
        );
        full.release().await.unwrap();
        services.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn independent_review_orphan_cursor_rechecks_new_protection_and_missing_files() {
        let directory = tempfile::tempdir().unwrap();
        let mut config = claw_config::Config::default();
        config.workspace.root = directory.path().into();
        config.workspace.memory_dir = directory.path().join("runtime");
        config.workspace.logs_dir = directory.path().join("logs");
        config.workspace.temp_dir = directory.path().join("tmp");
        config.memory.path = directory.path().join("memory.db");
        let services = crate::RuntimeServices::start(&config, crate::RuntimeProfile::PcAgent)
            .await
            .unwrap();
        let media = services.media_store();
        let sessions = services.session_manager();
        let ids: Vec<_> = (0..40).map(|index| format!("f{index:031x}")).collect();
        let mut publication = media
            .limiter
            .reserve(&[StorageDemand {
                class: StorageClass::MediaFiles,
                bytes: ids.len() as u64,
            }])
            .await
            .unwrap();
        for id in &ids {
            publish_file(&media.root, id, b"x").unwrap();
        }
        publication.commit().await.unwrap();
        let first = media.collect(sessions).await.unwrap();
        assert_eq!(first.removed_orphan_files, 32);
        assert!(first.orphan_scan_deferred);
        let remaining: Vec<_> = ids
            .iter()
            .filter(|id| media.root.join(format!("{id}.bin")).exists())
            .cloned()
            .collect();
        assert_eq!(remaining.len(), 8);
        sessions
            .ensure_session("late-protection", "Late protection")
            .await
            .unwrap();
        sessions
            .save_messages(
                "late-protection",
                &[claw_api::Message {
                    role: claw_api::Role::Assistant,
                    content: remaining[0].clone().into(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                }],
            )
            .await
            .unwrap();
        std::fs::remove_file(media.root.join(format!("{}.bin", remaining[1]))).unwrap();
        let second = media.collect(sessions).await.unwrap();
        assert_eq!(
            second.removed_orphan_files, 6,
            "saved entries must be rechecked, and a disappeared entry must not reset progress"
        );
        assert_eq!(second.removed_file_bytes, 6);
        assert!(media.root.join(format!("{}.bin", remaining[0])).is_file());
        assert_eq!(services.storage_status().await.unwrap().media_file_bytes, 1);
        sessions
            .save_messages("late-protection", &[])
            .await
            .unwrap();
        assert_eq!(
            media.collect(sessions).await.unwrap().removed_orphan_files,
            1
        );
        assert_eq!(services.storage_status().await.unwrap().media_file_bytes, 0);
        services.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn independent_review_orphan_cursor_survives_recreated_directory() {
        let directory = tempfile::tempdir().unwrap();
        let mut config = claw_config::Config::default();
        config.workspace.root = directory.path().into();
        config.workspace.memory_dir = directory.path().join("runtime");
        config.workspace.logs_dir = directory.path().join("logs");
        config.workspace.temp_dir = directory.path().join("tmp");
        config.memory.path = directory.path().join("memory.db");
        let services = crate::RuntimeServices::start(&config, crate::RuntimeProfile::PcAgent)
            .await
            .unwrap();
        let media = services.media_store();
        let sessions = services.session_manager();
        let ids: Vec<_> = (0..33).map(|index| format!("c{index:031x}")).collect();
        let mut publication = media
            .limiter
            .reserve(&[StorageDemand {
                class: StorageClass::MediaFiles,
                bytes: ids.len() as u64,
            }])
            .await
            .unwrap();
        for id in &ids {
            publish_file(&media.root, id, b"x").unwrap();
        }
        publication.commit().await.unwrap();
        assert_eq!(
            media.collect(sessions).await.unwrap().removed_orphan_files,
            32
        );
        for id in &ids {
            let file = media.root.join(format!("{id}.bin"));
            if file.exists() {
                std::fs::remove_file(file).unwrap();
            }
        }
        std::fs::remove_dir(&media.root).unwrap();
        std::fs::create_dir(&media.root).unwrap();
        let new_id = "dddddddddddddddddddddddddddddddd";
        let mut publication = media
            .limiter
            .reserve(&[StorageDemand {
                class: StorageClass::MediaFiles,
                bytes: 1,
            }])
            .await
            .unwrap();
        publish_file(&media.root, new_id, b"n").unwrap();
        publication.commit().await.unwrap();
        let mut removed = 0;
        for _ in 0..3 {
            removed += media.collect(sessions).await.unwrap().removed_orphan_files;
        }
        assert_eq!(
            removed, 1,
            "old iterator must eventually reopen the recreated root"
        );
        assert!(!media.root.join(format!("{new_id}.bin")).exists());
        assert_eq!(services.storage_status().await.unwrap().media_file_bytes, 0);
        services.shutdown().await.unwrap();
    }
    #[tokio::test]
    async fn independent_review_raw_media_page_advances_through_sparse_and_invalid_prefix() {
        let directory = tempfile::tempdir().unwrap();
        let mut config = claw_config::Config::default();
        config.workspace.root = directory.path().into();
        config.workspace.memory_dir = directory.path().join("runtime");
        config.workspace.logs_dir = directory.path().join("logs");
        config.workspace.temp_dir = directory.path().join("tmp");
        config.memory.path = directory.path().join("memory.db");
        let services = Arc::new(
            crate::RuntimeServices::start(&config, crate::RuntimeProfile::PcAgent)
                .await
                .unwrap(),
        );
        let media = services.media_store();
        let eligible_id = "ffffffffffffffffffffffffffffffff";
        let digest = format!("{:x}", Sha256::digest([42_u8]));
        let guard = media
            .limiter
            .reserve(&[
                StorageDemand {
                    class: StorageClass::GraphDatabase,
                    bytes: 256 * 1024,
                },
                StorageDemand {
                    class: StorageClass::GraphWalRecovery,
                    bytes: media.transaction_growth_bytes,
                },
            ])
            .await
            .unwrap();
        let reservation =
            claw_memory::sqlite::ManagedWalReservation::new(guard, WalDatabase::Graph, None)
                .await
                .unwrap();
        let mut connection =
            ManagedWalConnection::bind(media.pool.clone(), media.vfs.clone(), reservation)
                .await
                .unwrap();
        {
            use sqlx::Connection;
            let (connection, _) = connection.parts().unwrap();
            let mut tx = connection.begin_with("BEGIN IMMEDIATE").await.unwrap();
            let prefix = std::iter::once(("0".to_string(), "user-input"))
                .chain((0..63).map(|index| (format!("{index:032x}"), "test-camera")))
                .chain(std::iter::once((eligible_id.to_string(), "user-input")));
            for (id, source) in prefix {
                sqlx::query("INSERT INTO media_objects (id, mime_type, length, sha256, namespace, thread_id, request_id, trace_id, run_id, action_id, source, inline_data, created_at) VALUES (?, 'image/png', 1, ?, 'runtime', 'sparse', 'request', 'sparse-trace', 'missing-uncollected-run', 'capture', ?, ?, '2026-11-29')")
                    .bind(id).bind(&digest).bind(source).bind(vec![42_u8])
                    .execute(&mut *tx).await.unwrap();
            }
            tx.commit().await.unwrap();
        }
        connection
            .finish(ManagedWalOutcome::Committed)
            .await
            .unwrap();
        for page in 0..2 {
            let maintenance = services.maintenance_once().await.unwrap();
            assert!(!maintenance.busy);
            let report = &maintenance.media;
            assert!(
                !report.orphan_scan_deferred,
                "the empty directory must not mask database deferral"
            );
            assert_eq!(
                serde_json::to_value(report).unwrap()["database_scan_deferred"],
                serde_json::json!(true),
                "raw page {page} has not confirmed the database inventory is exhausted"
            );
            assert!(
                maintenance.deferred,
                "raw database deferral must reach the shared maintenance report"
            );
            assert_eq!(
                report.removed_objects, 0,
                "raw page {page} must stop at 32 rows before SQL eligibility filtering"
            );
        }
        let maintenance = services.maintenance_once().await.unwrap();
        assert!(!maintenance.busy);
        let report = &maintenance.media;
        assert!(!report.orphan_scan_deferred);
        assert_eq!(
            serde_json::to_value(report).unwrap()["database_scan_deferred"],
            serde_json::json!(false),
            "the short terminal page confirms database exhaustion"
        );
        assert!(
            !maintenance.deferred,
            "no retention, checkpoint or media work remains deferred"
        );
        assert_eq!(
            report.removed_objects, 1,
            "ineligible and invalid raw rows must advance the cursor to the eligible suffix"
        );
        assert_eq!(report.removed_file_bytes, 0);
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM media_objects")
            .fetch_one(&media.pool)
            .await
            .unwrap();
        assert_eq!(
            remaining, 64,
            "all ineligible and invalid prefix rows must remain intact"
        );
        let suffix: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM media_objects WHERE id = ?")
            .bind(eligible_id)
            .fetch_one(&media.pool)
            .await
            .unwrap();
        assert_eq!(suffix, 0);
        // The two protected full pages now end exactly at the row limit.
        // A full page remains conservatively deferred until a later EOF read.
        for expected in [true, true, false] {
            let maintenance = services.maintenance_once().await.unwrap();
            assert!(!maintenance.busy);
            assert_eq!(maintenance.media.removed_objects, 0);
            assert!(!maintenance.media.orphan_scan_deferred);
            assert_eq!(
                serde_json::to_value(&maintenance.media).unwrap()["database_scan_deferred"],
                serde_json::json!(expected)
            );
            assert_eq!(maintenance.deferred, expected);
        }
        // Reports persisted before the additive field still deserialize safely.
        let mut legacy = serde_json::to_value(report).unwrap();
        legacy
            .as_object_mut()
            .unwrap()
            .remove("database_scan_deferred");
        let legacy: MediaGcReport = serde_json::from_value(legacy).unwrap();
        assert_eq!(
            serde_json::to_value(legacy).unwrap()["database_scan_deferred"],
            serde_json::json!(false)
        );
        services.shutdown().await.unwrap();
    }
}
