//! 审计日志系统
//!
//! 记录所有工具执行的审计日志，使用带 SHA-256 哈希链的 JSON Lines 格式。
//! 不记录敏感输入内容，仅记录输入的哈希值。
//!
//! 哈希链只能让链内记录的修改、插入和中间删除变得可检测（tamper-evident），
//! 不能独立证明日志来源，也无法检测攻击者删除完整尾记录或重写整条日志及其哈希。
//! 如需抵抗这些攻击，链头/检查点必须由受保护的外部存储保存或签名。

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use claw_api::storage_budget::{StorageClass, StorageDemand, StorageLimiter, StorageReservation};
use claw_api::{ClawError, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";
const SEGMENT_MAX_BYTES: u64 = 64 * 1024 * 1024;
const RETENTION_DAYS: u64 = 180;
const MAX_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;
/// 等待在途审计提交（settling）的有界期限：正常提交是毫秒级阻塞文件操作，
/// 超过该期限仍为 settling 视作异常并发，按 Busy 拒绝。250ms 期限在 Windows
/// 真实 I/O 方差（杀软扫描/磁盘抖动）下不够：2026-11-17 并发矩阵测试单进程
/// 三并发派发爆发下一轮实测 5/150 次审计落盘被 Busy 拒（提交窗被拖过 250ms），
/// 2s 三层裕量吸收抖动，仍保持有界与串行化语义（89c780e 同模式）。
const AUDIT_SETTLE_WAIT: std::time::Duration = std::time::Duration::from_millis(2000);

/// 审计日志条目
///
/// 记录工具执行的关键信息，不包含敏感输入内容。
/// 输入内容通过哈希处理后存储，防止 API 密钥、密码等泄露。
#[derive(Debug, Deserialize, Serialize)]
pub struct AuditEntry {
    /// 事件发生时间（UTC）
    pub timestamp: DateTime<Utc>,
    /// 工具名称
    pub tool: String,
    /// 执行的动作
    pub action: String,
    /// 输入内容的哈希值（不记录完整输入，防止敏感信息泄露）
    pub input_hash: String,
    /// 执行是否成功
    pub success: bool,
    /// 执行耗时（毫秒）
    pub duration_ms: u64,
    /// 错误信息（仅在失败时有值）
    pub error: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct ChainedAuditEntry {
    #[serde(flatten)]
    entry: AuditEntry,
    prev_hash: String,
    entry_hash: String,
}

#[derive(Serialize)]
struct AuditHashMaterial<'a> {
    timestamp: &'a DateTime<Utc>,
    tool: &'a str,
    action: &'a str,
    input_hash: &'a str,
    success: bool,
    duration_ms: u64,
    error: &'a Option<String>,
    prev_hash: &'a str,
}

struct AuditState {
    /// The handle is optional so rotation can close the current file before
    /// renaming it. Windows does not permit renaming an open file, and a
    /// closed handle is also a useful invariant when rotation fails.
    writer: Option<BufWriter<File>>,
    head_hash: String,
    /// Hash expected immediately before the current segment. This is the
    /// closed-segment tail after rotation, or GENESIS for the first segment.
    segment_prev_hash: String,
    /// First record's `prev_hash` in the current segment, when non-empty.
    segment_first_hash: Option<String>,
    failed: Option<String>,
    bytes: u64,
    pending_commit: Option<Box<dyn StorageReservation>>,
    settling: bool,
}

/// 审计日志记录器
///
/// 每条 JSONL 记录包含 `prev_hash` 和 `entry_hash`。打开既有日志时会从头
/// 逐记录验证整条链；损坏或截断会导致初始化失败，不会静默创建一条新链。
/// 这是无密钥的 tamper-evident 链，并非日志真实性证明；它自身无法发现完整
/// 尾记录被删除，也无法阻止有写权限的攻击者重算整条链。
pub struct AuditLogger {
    state: Mutex<AuditState>,
    log_path: PathBuf,
    limiter: Option<Arc<dyn StorageLimiter>>,
}

impl AuditLogger {
    /// 创建新的审计日志记录器。
    ///
    /// 如果日志文件不存在会自动创建。已存在的日志必须是完整且有效的哈希链，
    /// 新记录才会从最后一个有效条目继续追加。
    ///
    /// # Errors
    ///
    /// Returns an error if the log cannot be opened or its existing chain is invalid.
    pub fn new(log_path: PathBuf) -> Result<Self> {
        Self::new_inner(log_path, None)
    }

    /// Open the audit chain using the shared logs and audit storage limit.
    pub fn new_with_limiter(log_path: PathBuf, limiter: Arc<dyn StorageLimiter>) -> Result<Self> {
        let bytes = audit_manifest_growth_bound(&log_path)?;
        let mut reservation = limiter.reserve_blocking(&[StorageDemand {
            class: StorageClass::LogsAndAudit,
            bytes,
        }])?;
        let logger = Self::new_inner(log_path, Some(limiter))?;
        reservation.commit_blocking()?;
        Ok(logger)
    }

    fn new_inner(log_path: PathBuf, limiter: Option<Arc<dyn StorageLimiter>>) -> Result<Self> {
        if let Some(parent) = log_path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                ClawError::Io(format!("无法创建审计日志目录: {}: {e}", parent.display()))
            })?;
        }

        // Recover an interrupted manifest replacement before deciding whether
        // a non-empty audit.jsonl is a legacy, unsegmented log.
        let manifest = read_manifest(&log_path)?;
        let legacy_migration = log_path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name == "audit.jsonl")
            && manifest.is_none()
            && fs::metadata(&log_path).is_ok_and(|metadata| metadata.len() > 0);
        let legacy_head = if legacy_migration {
            let mut legacy = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&log_path)
                .map_err(|error| ClawError::Io(format!("无法打开旧审计日志: {error}")))?;
            let head = verify_existing_chain(&mut legacy, &log_path, GENESIS_HASH)?;
            legacy.sync_data().map_err(|error| {
                ClawError::Io(format!(
                    "旧审计日志同步失败 {}: {error}",
                    log_path.display()
                ))
            })?;
            drop(legacy);
            let stamp = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            let segment = next_segment_path(&log_path, stamp);
            fs::rename(&log_path, &segment).map_err(|error| {
                ClawError::Io(format!(
                    "旧审计日志迁移失败 {}: {error}",
                    log_path.display()
                ))
            })?;
            Some(head)
        } else {
            None
        };
        if manifest.is_none()
            && legacy_head.is_none()
            && has_segment_files(&log_path).map_err(|error| {
                ClawError::Io(format!(
                    "无法检查无 manifest 审计分段 {}: {error}",
                    log_path.display()
                ))
            })?
        {
            return Err(ClawError::Io(
                "发现没有 manifest 的已关闭审计分段；拒绝创建不连续的新链".to_string(),
            ));
        }
        let segment_prev_hash = legacy_head
            .clone()
            .or_else(|| {
                manifest
                    .as_ref()
                    .map(|manifest| manifest.current_segment_prev_hash.clone())
            })
            .unwrap_or_else(|| GENESIS_HASH.to_string());
        if let Some(manifest) = &manifest {
            validate_manifest(&log_path, manifest)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&log_path)
            .map_err(|e| {
                ClawError::Io(format!("无法打开审计日志文件: {}: {e}", log_path.display()))
            })?;
        let bytes = file
            .metadata()
            .map(|metadata| metadata.len())
            .map_err(|error| {
                ClawError::Io(format!(
                    "无法读取审计日志元数据 {}: {error}",
                    log_path.display()
                ))
            })?;
        let head_hash = verify_existing_chain(&mut file, &log_path, &segment_prev_hash)?;

        if let Some(manifest) = &manifest {
            let current_name = current_segment_name(&log_path);
            let current_entry = manifest
                .segments
                .iter()
                .find(|segment| segment.path == current_name);
            if current_entry.is_some_and(|segment| segment.size != bytes) {
                let Some(segment) = current_entry else {
                    return Err(ClawError::Io("审计日志 manifest 当前分段缺失".to_string()));
                };
                return Err(ClawError::Io(format!(
                    "审计日志 manifest 当前分段大小不匹配: {} != {}",
                    segment.size, bytes
                )));
            }
            if head_hash != manifest.current_head_hash {
                return Err(ClawError::Io(format!(
                    "审计日志 manifest 当前链头不匹配: {} != {}",
                    manifest.current_head_hash, head_hash
                )));
            }
        }

        let logger = Self {
            state: Mutex::new(AuditState {
                writer: Some(BufWriter::new(file)),
                head_hash,
                segment_prev_hash: segment_prev_hash.clone(),
                segment_first_hash: (bytes > 0).then_some(segment_prev_hash),
                failed: None,
                bytes,
                pending_commit: None,
                settling: false,
            }),
            log_path,
            limiter,
        };
        if legacy_head.is_some() {
            let state = logger
                .state
                .lock()
                .map_err(|error| ClawError::Internal(format!("获取审计日志锁失败: {error}")))?;
            prune_segments(
                &logger.log_path,
                &state.head_hash,
                &state.segment_prev_hash,
                None,
            )
            .map_err(|error| ClawError::Io(format!("迁移审计日志 manifest 写入失败: {error}")))?;
        }
        Ok(logger)
    }

    /// 追加并持久化一条审计日志。
    ///
    /// 成功返回前会 flush 并 `sync_data`，因此调用方不会在审计记录仍仅位于用户态
    /// 缓冲区时报告工具成功。一次写入失败后记录器进入 fail-closed 状态。
    ///
    /// # Errors
    ///
    /// Returns an error if serialization, lock acquisition, writing, or persistence fails.
    pub fn log(&self, entry: &AuditEntry) -> Result<()> {
        // settling 只在前一个调用把 pending reservation 提交进存储台账时为真
        // （毫秒级阻塞文件操作）。log() 在整个写入路径上持有 state 锁、只在
        // 提交前放开，因此并发调用的锁交接几乎必然落在提交窗口里——直接返回
        // Busy 会让正常并发下的审计写入（进而整个工具命令）失败。这里在期限
        // 内等待在途提交结束：flag 的语义是串行化提交，不是拒绝服务。
        let settle_wait_started = std::time::Instant::now();
        let mut state;
        loop {
            let guard = self
                .state
                .lock()
                .map_err(|e| ClawError::Internal(format!("获取审计日志锁失败: {e}")))?;
            if !guard.settling {
                state = guard;
                break;
            }
            drop(guard);
            if settle_wait_started.elapsed() > AUDIT_SETTLE_WAIT {
                return Err(ClawError::Busy {
                    scope: "audit_storage_settlement".to_string(),
                    limit: 1,
                    active: 1,
                });
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        if let Some(mut reservation) = state.pending_commit.take() {
            state.settling = true;
            drop(state);
            let result = reservation.commit_blocking();
            state = self
                .state
                .lock()
                .map_err(|e| ClawError::Internal(format!("获取审计日志锁失败: {e}")))?;
            state.settling = false;
            if let Err(error) = result {
                state.pending_commit = Some(reservation);
                return Err(error);
            }
        }
        if let Some(reason) = &state.failed {
            return Err(ClawError::Io(format!(
                "审计日志记录器已进入失败状态: {reason}"
            )));
        }

        let prev_hash = state.head_hash.clone();
        let entry_hash = calculate_entry_hash(entry, &prev_hash)?;
        let record = ChainedAuditEntry {
            entry: AuditEntry {
                timestamp: entry.timestamp,
                tool: entry.tool.clone(),
                action: entry.action.clone(),
                input_hash: entry.input_hash.clone(),
                success: entry.success,
                duration_ms: entry.duration_ms,
                error: entry.error.clone(),
            },
            prev_hash: prev_hash.clone(),
            entry_hash: entry_hash.clone(),
        };
        let json = serde_json::to_string(&record)
            .map_err(|e| ClawError::Serialization(format!("审计日志序列化失败: {e}")))?;

        let record_bytes = json.len() as u64 + 1;
        if record_bytes > SEGMENT_MAX_BYTES {
            let reason =
                format!("单条审计记录超过分段上限: {record_bytes} > {SEGMENT_MAX_BYTES} bytes");
            state.failed = Some(reason.clone());
            return Err(ClawError::Io(reason));
        }
        let mut reservation = match &self.limiter {
            Some(limiter) => {
                let bytes =
                    record_bytes.saturating_add(audit_manifest_growth_bound(&self.log_path)?);
                Some(limiter.reserve_blocking(&[StorageDemand {
                    class: StorageClass::LogsAndAudit,
                    bytes,
                }])?)
            }
            None => None,
        };
        if state.bytes.saturating_add(record_bytes) > SEGMENT_MAX_BYTES {
            if let Err(error) = rotate_segment(&mut state, &self.log_path) {
                let reason = format!("审计日志分段失败: {error}");
                state.failed = Some(reason.clone());
                return Err(ClawError::Io(reason));
            }
            if let Err(error) = prune_segments(
                &self.log_path,
                &state.head_hash,
                &state.segment_prev_hash,
                None,
            ) {
                let reason = format!("审计日志分段 manifest 写入失败: {error}");
                state.failed = Some(reason.clone());
                return Err(ClawError::Io(reason));
            }
        }

        let persistence = (|| -> std::io::Result<()> {
            let writer = state
                .writer
                .as_mut()
                .ok_or_else(|| std::io::Error::other("审计日志当前分段没有打开的文件句柄"))?;
            writeln!(writer, "{json}")?;
            writer.flush()?;
            writer.get_ref().sync_data()
        })();
        if let Err(error) = persistence {
            let reason = format!("写入或持久化审计日志失败: {error}");
            state.failed = Some(reason.clone());
            return Err(ClawError::Io(reason));
        }

        if state.segment_first_hash.is_none() {
            state.segment_first_hash = Some(prev_hash);
        }
        state.head_hash = entry_hash;
        state.bytes = state.bytes.saturating_add(json.len() as u64 + 1);
        if let Err(error) = prune_segments(
            &self.log_path,
            &state.head_hash,
            &state.segment_prev_hash,
            state.segment_first_hash.as_deref(),
        ) {
            let reason = format!("审计日志保留策略失败: {error}");
            state.failed = Some(reason.clone());
            return Err(ClawError::Io(reason));
        }
        if let Some(mut reservation) = reservation.take() {
            state.settling = true;
            drop(state);
            let result = reservation.commit_blocking();
            let mut state = self
                .state
                .lock()
                .map_err(|e| ClawError::Internal(format!("获取审计日志锁失败: {e}")))?;
            state.settling = false;
            if let Err(error) = result {
                state.pending_commit = Some(reservation);
                return Err(error);
            }
        }
        Ok(())
    }

    /// 获取日志文件路径
    pub fn log_path(&self) -> &PathBuf {
        &self.log_path
    }

    #[cfg(test)]
    pub(crate) fn fail_for_test(&self, reason: &str) {
        self.state.lock().unwrap().failed = Some(reason.to_string());
    }
}

impl Drop for AuditLogger {
    fn drop(&mut self) {
        let _ = self.state.lock().map(|mut state| {
            if let Some(writer) = state.writer.as_mut() {
                let _ = writer.flush();
            }
        });
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct AuditManifest {
    retained_chain_anchor: String,
    current_head_hash: String,
    #[serde(default = "default_genesis_hash")]
    current_segment_prev_hash: String,
    segments: Vec<AuditManifestSegment>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, Deserialize)]
struct AuditManifestSegment {
    path: String,
    size: u64,
    modified_at: Option<SystemTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    head_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tail_hash: Option<String>,
}

// A rotation can publish one manifest and then publish another after the
// append. Account for both temporary payloads, including escaped filenames,
// timestamps, sizes and hashes, before either write begins.
fn audit_manifest_growth_bound(log_path: &Path) -> Result<u64> {
    fn segment_bound(name: &str) -> Result<u64> {
        let encoded = serde_json::to_vec(name)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        Ok(u64::try_from(encoded.len())
            .unwrap_or(u64::MAX)
            .saturating_add(512))
    }

    let parent = log_path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let prefix = segment_prefix(log_path);
    let mut bound = 2_048_u64;
    let entries = match fs::read_dir(parent) {
        Ok(entries) => Some(entries),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(ClawError::Io(format!("inspect audit segments: {error}"))),
    };
    if let Some(entries) = entries {
        for entry in entries {
            let entry =
                entry.map_err(|error| ClawError::Io(format!("inspect audit segment: {error}")))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.starts_with(&prefix) && name.ends_with(".jsonl") {
                bound = bound.saturating_add(segment_bound(name)?);
            }
        }
    }
    bound = bound.saturating_add(segment_bound(&current_segment_name(log_path))?);
    let next = format!("{prefix}{}-{}.jsonl", u128::MAX, u32::MAX);
    bound = bound.saturating_add(segment_bound(&next)?);
    Ok(bound.saturating_mul(2))
}

fn manifest_path(log_path: &Path) -> PathBuf {
    log_path.with_extension("manifest.json")
}

fn manifest_backup_path(log_path: &Path) -> PathBuf {
    log_path.with_extension("manifest.json.previous")
}

fn default_genesis_hash() -> String {
    GENESIS_HASH.to_string()
}

fn read_manifest(log_path: &Path) -> Result<Option<AuditManifest>> {
    let path = manifest_path(log_path);
    if !path.exists() {
        let backup = manifest_backup_path(log_path);
        if !backup.exists() {
            return Ok(None);
        }
        fs::rename(&backup, &path).map_err(|error| {
            ClawError::Io(format!(
                "无法恢复审计日志 manifest {}: {error}",
                path.display()
            ))
        })?;
    }
    let content = fs::read_to_string(&path).map_err(|error| {
        ClawError::Io(format!(
            "无法读取审计日志 manifest {}: {error}",
            path.display()
        ))
    })?;
    serde_json::from_str(&content).map(Some).map_err(|error| {
        ClawError::Io(format!(
            "审计日志 manifest {} 无法解析: {error}",
            path.display()
        ))
    })
}

fn current_segment_name(log_path: &Path) -> String {
    log_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("audit.jsonl")
        .to_string()
}

fn segment_prefix(log_path: &Path) -> String {
    let stem = log_path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("audit");
    format!("{stem}.segment-")
}

fn is_hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn segment_path(log_path: &Path, name: &str) -> Option<PathBuf> {
    if name == current_segment_name(log_path) {
        return Some(log_path.to_path_buf());
    }
    let path = Path::new(name);
    let is_single_component = path.components().count() == 1
        && matches!(path.components().next(), Some(Component::Normal(_)));
    if !is_single_component
        || !name.starts_with(segment_prefix(log_path).as_str())
        || !name.ends_with(".jsonl")
    {
        return None;
    }
    Some(
        log_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(name),
    )
}

fn has_segment_files(log_path: &Path) -> std::io::Result<bool> {
    let parent = log_path.parent().unwrap_or_else(|| Path::new("."));
    let prefix = segment_prefix(log_path);
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(&prefix) || !name.ends_with(".jsonl") {
            continue;
        }
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.file_type().is_symlink() {
            return Err(std::io::Error::other(format!(
                "审计日志分段不能是符号链接: {}",
                entry.path().display()
            )));
        }
        if metadata.is_file() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn validate_manifest(log_path: &Path, manifest: &AuditManifest) -> Result<()> {
    if !is_hash(&manifest.retained_chain_anchor)
        || !is_hash(&manifest.current_head_hash)
        || !is_hash(&manifest.current_segment_prev_hash)
    {
        return Err(ClawError::Io("审计日志 manifest 包含无效哈希".to_string()));
    }

    let current_name = current_segment_name(log_path);
    let mut names = std::collections::HashSet::new();
    let mut closed = Vec::new();
    let mut current_entry = None;
    for segment in &manifest.segments {
        if !names.insert(segment.path.clone()) {
            return Err(ClawError::Io(format!(
                "审计日志 manifest 包含重复分段: {}",
                segment.path
            )));
        }
        if segment
            .head_hash
            .as_deref()
            .is_some_and(|hash| !is_hash(hash))
            || segment
                .tail_hash
                .as_deref()
                .is_some_and(|hash| !is_hash(hash))
        {
            return Err(ClawError::Io(format!(
                "审计日志 manifest 分段 {} 包含无效哈希",
                segment.path
            )));
        }
        let Some(path) = segment_path(log_path, &segment.path) else {
            return Err(ClawError::Io(format!(
                "审计日志 manifest 分段路径非法: {}",
                segment.path
            )));
        };
        let metadata = fs::symlink_metadata(&path).map_err(|error| {
            ClawError::Io(format!(
                "审计日志 manifest 分段不存在 {}: {error}",
                path.display()
            ))
        })?;
        if metadata.file_type().is_symlink() {
            return Err(ClawError::Io(format!(
                "审计日志 manifest 分段不能是符号链接: {}",
                path.display()
            )));
        }
        if !metadata.is_file() {
            return Err(ClawError::Io(format!(
                "审计日志 manifest 分段不是普通文件: {}",
                path.display()
            )));
        }
        if metadata.len() != segment.size && segment.path != current_name {
            return Err(ClawError::Io(format!(
                "审计日志 manifest 分段大小不匹配 {}: {} != {}",
                path.display(),
                segment.size,
                metadata.len()
            )));
        }
        if segment.path == current_name {
            current_entry = Some(segment);
        } else {
            closed.push(segment);
        }
    }

    closed.sort_by(|left, right| left.path.cmp(&right.path));
    let mut previous_tail = None;
    for segment in closed {
        let path = segment_path(log_path, &segment.path).ok_or_else(|| {
            ClawError::Io(format!("审计日志 manifest 分段路径非法: {}", segment.path))
        })?;
        let initial = previous_tail.as_deref();
        let (first_prev, tail) = verify_segment_file(&path, initial)?;
        let Some(first_prev) = first_prev else {
            return Err(ClawError::Io(format!(
                "审计日志已关闭分段为空: {}",
                path.display()
            )));
        };
        if initial.is_none() && first_prev != manifest.retained_chain_anchor {
            return Err(ClawError::Io(format!(
                "审计日志 manifest 保留锚点不匹配: {} != {}",
                manifest.retained_chain_anchor, first_prev
            )));
        }
        match &segment.head_hash {
            Some(expected) if expected != &first_prev => {
                return Err(ClawError::Io(format!(
                    "审计日志 manifest 分段首哈希不匹配 {}",
                    path.display()
                )));
            }
            _ => {}
        }
        match &segment.tail_hash {
            Some(expected) if expected != &tail => {
                return Err(ClawError::Io(format!(
                    "审计日志 manifest 分段尾哈希不匹配 {}",
                    path.display()
                )));
            }
            _ => {}
        }
        previous_tail = Some(tail);
    }

    if let Some(previous_tail) = previous_tail {
        if previous_tail != manifest.current_segment_prev_hash {
            return Err(ClawError::Io(format!(
                "审计日志 manifest 分段链接不匹配: {previous_tail} != {}",
                manifest.current_segment_prev_hash
            )));
        }
    } else if manifest.retained_chain_anchor != manifest.current_segment_prev_hash {
        return Err(ClawError::Io(
            "审计日志 manifest 无已关闭分段时锚点不匹配".to_string(),
        ));
    }

    if let Some(segment) = current_entry {
        let path = segment_path(log_path, &segment.path).ok_or_else(|| {
            ClawError::Io(format!(
                "审计日志 manifest 当前分段路径非法: {}",
                segment.path
            ))
        })?;
        let actual_size = fs::metadata(&path)
            .map(|metadata| metadata.len())
            .map_err(|error| {
                ClawError::Io(format!(
                    "无法读取审计日志当前分段大小 {}: {error}",
                    path.display()
                ))
            })?;
        let (first_prev, tail) =
            verify_segment_file(&path, Some(&manifest.current_segment_prev_hash))?;
        if actual_size != segment.size {
            return Err(ClawError::Io(format!(
                "审计日志 manifest 当前分段大小不匹配 {}: {} != {}",
                path.display(),
                segment.size,
                actual_size
            )));
        }
        if let Some(first_prev) = first_prev {
            if first_prev != manifest.current_segment_prev_hash {
                return Err(ClawError::Io(
                    "审计日志当前分段首哈希不匹配 manifest".to_string(),
                ));
            }
            match &segment.head_hash {
                Some(expected) if expected != &first_prev => {
                    return Err(ClawError::Io("审计日志当前分段首哈希不匹配".to_string()));
                }
                _ => {}
            }
        }
        match &segment.tail_hash {
            Some(expected) if expected != &tail => {
                return Err(ClawError::Io("审计日志当前分段尾哈希不匹配".to_string()));
            }
            _ => {}
        }
        if tail != manifest.current_head_hash {
            return Err(ClawError::Io("审计日志当前链头不匹配 manifest".to_string()));
        }
    } else if fs::metadata(log_path).is_ok_and(|metadata| metadata.len() > 0) {
        return Err(ClawError::Io(
            "审计日志当前分段未被 manifest 收录".to_string(),
        ));
    } else if manifest.current_head_hash != manifest.current_segment_prev_hash {
        return Err(ClawError::Io(
            "审计日志空当前分段的链头不匹配 manifest".to_string(),
        ));
    }
    Ok(())
}

fn next_segment_path(log_path: &Path, stamp: u128) -> PathBuf {
    let stem = log_path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("audit");
    let parent = log_path.parent().unwrap_or_else(|| Path::new("."));
    let base = format!("{stem}.segment-{stamp}");
    let mut candidate = parent.join(format!("{base}.jsonl"));
    let mut suffix = 1_u32;
    while candidate.exists() {
        candidate = parent.join(format!("{base}-{suffix}.jsonl"));
        suffix = suffix.saturating_add(1);
    }
    candidate
}

fn rotate_segment(state: &mut AuditState, log_path: &Path) -> std::io::Result<()> {
    let writer = state
        .writer
        .as_mut()
        .ok_or_else(|| std::io::Error::other("审计日志当前分段没有打开的文件句柄"))?;
    writer.flush()?;
    writer.get_ref().sync_data()?;
    let previous_head = state.head_hash.clone();
    let old_writer = state
        .writer
        .take()
        .ok_or_else(|| std::io::Error::other("审计日志当前分段没有打开的文件句柄"))?;
    drop(old_writer);
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let segment = next_segment_path(log_path, stamp);
    fs::rename(log_path, &segment)?;
    state.writer = Some(BufWriter::new(
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)?,
    ));
    state.bytes = 0;
    state.segment_prev_hash = previous_head;
    state.segment_first_hash = None;
    Ok(())
}

fn prune_segments(
    log_path: &Path,
    current_head_hash: &str,
    current_segment_prev_hash: &str,
    current_segment_head_hash: Option<&str>,
) -> std::io::Result<()> {
    prune_segments_at(
        log_path,
        current_head_hash,
        current_segment_prev_hash,
        current_segment_head_hash,
        SystemTime::now(),
    )
}

fn prune_segments_at(
    log_path: &Path,
    current_head_hash: &str,
    current_segment_prev_hash: &str,
    current_segment_head_hash: Option<&str>,
    now: SystemTime,
) -> std::io::Result<()> {
    let parent = log_path.parent().unwrap_or_else(|| Path::new("."));
    let prefix = segment_prefix(log_path);
    let mut segments = Vec::new();
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with(&prefix) || !name.ends_with(".jsonl") {
            continue;
        }
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.file_type().is_symlink() {
            return Err(std::io::Error::other(format!(
                "审计日志分段不能是符号链接: {}",
                entry.path().display()
            )));
        }
        if !metadata.is_file() {
            continue;
        }
        segments.push((entry.path(), metadata.len(), Some(metadata.modified()?)));
    }
    segments.sort_by_key(|(_, _, modified)| *modified);
    let current_metadata = fs::metadata(log_path)?;
    let current_size = current_metadata.len();
    let mut total =
        current_size.saturating_add(segments.iter().map(|(_, size, _)| *size).sum::<u64>());
    let cutoff = now
        .checked_sub(std::time::Duration::from_secs(RETENTION_DAYS * 86_400))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let mut retained_segments = Vec::with_capacity(segments.len());
    for (path, size, modified) in segments {
        let expired = modified.is_some_and(|value| value < cutoff);
        let removed = (expired || total > MAX_TOTAL_BYTES) && fs::remove_file(&path).is_ok();
        if removed {
            total = total.saturating_sub(size);
            continue;
        }
        retained_segments.push((path, size, modified));
    }
    if total > MAX_TOTAL_BYTES {
        return Err(std::io::Error::other(
            "audit log retained size exceeds 1 GiB and no closed segment can be removed",
        ));
    }

    let previous_manifest_path = manifest_path(log_path);
    let previous_manifest = match fs::read_to_string(&previous_manifest_path) {
        Ok(content) => {
            Some(serde_json::from_str::<AuditManifest>(&content).map_err(std::io::Error::other)?)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let mut closed_segments = Vec::new();
    for (path, size, modified_at) in retained_segments {
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_string();
        let known = previous_manifest.as_ref().and_then(|manifest| {
            manifest
                .segments
                .iter()
                .find(|segment| segment.path == name && segment.size == size)
        });
        let (head_hash, tail_hash) = match known {
            Some(segment) if segment.head_hash.is_some() && segment.tail_hash.is_some() => {
                (segment.head_hash.clone(), segment.tail_hash.clone())
            }
            _ => read_segment_bounds(&path)?,
        };
        closed_segments.push(AuditManifestSegment {
            path: name,
            size,
            modified_at,
            head_hash,
            tail_hash,
        });
    }
    closed_segments.sort_by(|left, right| left.path.cmp(&right.path));
    validate_closed_manifest_chain(&closed_segments, current_segment_prev_hash)?;
    if current_size > 0 {
        match current_segment_head_hash {
            Some(head_hash) if head_hash == current_segment_prev_hash => {}
            Some(_) => {
                return Err(std::io::Error::other(
                    "审计日志当前分段首哈希与前一段不匹配",
                ));
            }
            None => {
                return Err(std::io::Error::other("审计日志当前分段缺少首哈希"));
            }
        }
    } else if current_head_hash != current_segment_prev_hash {
        return Err(std::io::Error::other(
            "审计日志空当前分段的链头与前一段不匹配",
        ));
    }
    let current_modified_at = current_metadata.modified()?;
    let current_segment = (current_size > 0).then(|| AuditManifestSegment {
        path: log_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("audit.jsonl")
            .to_string(),
        size: current_size,
        modified_at: Some(current_modified_at),
        head_hash: current_segment_head_hash.map(ToString::to_string),
        tail_hash: Some(current_head_hash.to_string()),
    });
    let mut manifest_segments = closed_segments;
    if let Some(current_segment) = current_segment {
        manifest_segments.push(current_segment);
    }
    let retained_chain_anchor = manifest_segments
        .first()
        .and_then(|segment| segment.head_hash.clone())
        .unwrap_or_else(|| current_segment_prev_hash.to_string());
    let manifest = AuditManifest {
        retained_chain_anchor,
        current_head_hash: current_head_hash.to_string(),
        current_segment_prev_hash: current_segment_prev_hash.to_string(),
        segments: manifest_segments,
        updated_at: Utc::now(),
    };
    let payload = serde_json::to_vec_pretty(&manifest).map_err(std::io::Error::other)?;
    let manifest_path = manifest_path(log_path);
    let temp_path = manifest_path.with_extension("manifest.json.tmp");
    {
        let mut file = File::create(&temp_path)?;
        file.write_all(&payload)?;
        file.sync_all()?;
    }
    let backup_path = manifest_backup_path(log_path);
    if backup_path.exists() {
        fs::remove_file(&backup_path)?;
    }
    if manifest_path.exists() {
        fs::rename(&manifest_path, &backup_path)?;
    }
    if let Err(error) = fs::rename(&temp_path, &manifest_path) {
        if backup_path.exists() {
            let _ = fs::rename(&backup_path, &manifest_path);
        }
        return Err(error);
    }
    if backup_path.exists() {
        fs::remove_file(backup_path)?;
    }
    Ok(())
}

fn validate_closed_manifest_chain(
    segments: &[AuditManifestSegment],
    current_segment_prev_hash: &str,
) -> std::io::Result<()> {
    let mut previous_tail = None;
    for segment in segments {
        let Some(head_hash) = segment.head_hash.as_deref() else {
            return Err(std::io::Error::other(format!(
                "审计日志分段缺少首哈希: {}",
                segment.path
            )));
        };
        let Some(tail_hash) = segment.tail_hash.as_deref() else {
            return Err(std::io::Error::other(format!(
                "审计日志分段缺少尾哈希: {}",
                segment.path
            )));
        };
        match previous_tail.as_deref() {
            Some(previous_tail) if head_hash != previous_tail => {
                return Err(std::io::Error::other(format!(
                    "审计日志分段链断裂: {} 未衔接 {}",
                    segment.path, previous_tail
                )));
            }
            _ => {}
        }
        previous_tail = Some(tail_hash.to_string());
    }
    match previous_tail {
        Some(previous_tail) if previous_tail != current_segment_prev_hash => {
            return Err(std::io::Error::other(
                "审计日志已关闭分段与当前分段链接不匹配",
            ));
        }
        _ => {}
    }
    Ok(())
}

fn verify_segment_file(
    path: &Path,
    initial_prev: Option<&str>,
) -> Result<(Option<String>, String)> {
    let file = File::open(path).map_err(|error| {
        ClawError::Io(format!("无法打开审计日志分段 {}: {error}", path.display()))
    })?;
    let mut reader = BufReader::new(file);
    verify_segment_reader(&mut reader, path, initial_prev)
}

fn verify_segment_reader<R: BufRead>(
    reader: &mut R,
    path: &Path,
    initial_prev: Option<&str>,
) -> Result<(Option<String>, String)> {
    let mut expected_prev = initial_prev.map(ToString::to_string);
    let mut first_prev = None;
    let mut line_bytes = Vec::new();
    let mut line_number = 0_usize;
    loop {
        line_bytes.clear();
        let mut limited_reader = reader.take(SEGMENT_MAX_BYTES.saturating_add(1));
        let bytes_read = limited_reader
            .read_until(b'\n', &mut line_bytes)
            .map_err(|error| {
                ClawError::Io(format!("无法读取审计日志 {}: {error}", path.display()))
            })?;
        if bytes_read == 0 {
            break;
        }
        line_number += 1;
        if bytes_read as u64 > SEGMENT_MAX_BYTES {
            return Err(invalid_chain(
                path,
                &format!("第 {line_number} 行超过单条记录上限 {SEGMENT_MAX_BYTES} bytes"),
            ));
        }
        if line_bytes.last() != Some(&b'\n') {
            return Err(invalid_chain(
                path,
                &format!("第 {line_number} 行被截断（缺少换行符）"),
            ));
        }
        line_bytes.pop();
        if line_bytes.is_empty() {
            return Err(invalid_chain(path, &format!("第 {line_number} 行为空")));
        }
        let line = std::str::from_utf8(&line_bytes).map_err(|error| {
            invalid_chain(path, &format!("第 {line_number} 行不是有效 UTF-8: {error}"))
        })?;
        let record: ChainedAuditEntry = serde_json::from_str(line).map_err(|error| {
            invalid_chain(path, &format!("第 {line_number} 行无法解析: {error}"))
        })?;
        let canonical = serde_json::to_string(&record).map_err(|error| {
            invalid_chain(path, &format!("第 {line_number} 行无法规范化: {error}"))
        })?;
        if canonical != line {
            return Err(invalid_chain(
                path,
                &format!("第 {line_number} 行包含未签入哈希的字段或非规范编码"),
            ));
        }
        if !is_hash(&record.prev_hash) {
            return Err(invalid_chain(
                path,
                &format!("第 {line_number} 行 prev_hash 格式无效"),
            ));
        }
        if first_prev.is_none() {
            first_prev = Some(record.prev_hash.clone());
        }
        match expected_prev.as_deref() {
            Some(expected) if record.prev_hash != expected => {
                return Err(invalid_chain(
                    path,
                    &format!("第 {line_number} 行 prev_hash 不匹配"),
                ));
            }
            _ => {}
        }
        let calculated = calculate_entry_hash(&record.entry, &record.prev_hash)?;
        if record.entry_hash != calculated {
            return Err(invalid_chain(
                path,
                &format!("第 {line_number} 行 entry_hash 不匹配"),
            ));
        }
        expected_prev = Some(record.entry_hash);
    }
    Ok((
        first_prev,
        expected_prev.unwrap_or_else(|| initial_prev.unwrap_or(GENESIS_HASH).to_string()),
    ))
}

fn read_segment_bounds(path: &Path) -> std::io::Result<(Option<String>, Option<String>)> {
    let (first_prev, tail) = verify_segment_file(path, None)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let last_hash = first_prev.as_ref().map(|_| tail);
    Ok((first_prev, last_hash))
}

fn verify_existing_chain(file: &mut File, log_path: &Path, initial_prev: &str) -> Result<String> {
    let mut reader = BufReader::new(file);
    let (_, tail) = verify_segment_reader(&mut reader, log_path, Some(initial_prev))?;
    Ok(tail)
}

fn calculate_entry_hash(entry: &AuditEntry, prev_hash: &str) -> Result<String> {
    let material = AuditHashMaterial {
        timestamp: &entry.timestamp,
        tool: &entry.tool,
        action: &entry.action,
        input_hash: &entry.input_hash,
        success: entry.success,
        duration_ms: entry.duration_ms,
        error: &entry.error,
        prev_hash,
    };
    let canonical = serde_json::to_vec(&material)
        .map_err(|e| ClawError::Serialization(format!("审计哈希序列化失败: {e}")))?;
    Ok(format!("{:x}", Sha256::digest(canonical)))
}

fn invalid_chain(log_path: &Path, detail: &str) -> ClawError {
    ClawError::Io(format!(
        "审计日志完整性校验失败 {}: {detail}；拒绝继续追加",
        log_path.display()
    ))
}

/// 计算输入内容的 SHA-256 哈希值。
#[must_use]
pub fn hash_input(input: &str) -> String {
    format!("{:x}", Sha256::digest(input.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tempfile::{NamedTempFile, tempdir};

    #[derive(Default)]
    struct SettlementState {
        fail_next_commit: AtomicBool,
        unfinished_drops: AtomicUsize,
        release_calls: AtomicUsize,
    }

    #[derive(Default)]
    struct SettlementLimiter(Arc<SettlementState>);

    struct SettlementReservation {
        state: Arc<SettlementState>,
        finished: bool,
    }

    impl Drop for SettlementReservation {
        fn drop(&mut self) {
            if !self.finished {
                self.state.unfinished_drops.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    #[async_trait::async_trait]
    impl StorageReservation for SettlementReservation {
        async fn commit(&mut self) -> Result<()> {
            self.commit_blocking()
        }
        async fn release(&mut self) -> Result<()> {
            self.release_blocking()
        }
        fn commit_blocking(&mut self) -> Result<()> {
            if self.state.fail_next_commit.swap(false, Ordering::SeqCst) {
                return Err(ClawError::Busy {
                    scope: "test_storage".to_string(),
                    limit: 1,
                    active: 1,
                });
            }
            self.finished = true;
            Ok(())
        }
        fn release_blocking(&mut self) -> Result<()> {
            self.state.release_calls.fetch_add(1, Ordering::SeqCst);
            self.finished = true;
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl StorageLimiter for SettlementLimiter {
        async fn reserve(&self, demands: &[StorageDemand]) -> Result<Box<dyn StorageReservation>> {
            self.reserve_blocking(demands)
        }
        fn reserve_blocking(&self, _: &[StorageDemand]) -> Result<Box<dyn StorageReservation>> {
            Ok(Box::new(SettlementReservation {
                state: Arc::clone(&self.0),
                finished: false,
            }))
        }
    }

    fn entry(action: &str) -> AuditEntry {
        AuditEntry {
            timestamp: Utc::now(),
            tool: "test".to_string(),
            action: action.to_string(),
            input_hash: hash_input(action),
            success: true,
            duration_ms: 10,
            error: None,
        }
    }

    #[test]
    fn pending_audit_settlement_retries_without_rewriting_record() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("audit.jsonl");
        let limiter = Arc::new(SettlementLimiter::default());
        let logger = AuditLogger::new_with_limiter(path.clone(), limiter.clone()).unwrap();
        limiter.0.fail_next_commit.store(true, Ordering::SeqCst);
        assert!(logger.log(&entry("first")).is_err());
        assert_eq!(limiter.0.unfinished_drops.load(Ordering::SeqCst), 0);
        logger.log(&entry("second")).unwrap();
        assert_eq!(limiter.0.unfinished_drops.load(Ordering::SeqCst), 0);
        let records = fs::read_to_string(path).unwrap();
        assert_eq!(records.lines().count(), 2);
        assert_eq!(records.matches("\"action\":\"first\"").count(), 1);
    }

    #[test]
    fn audit_initialization_reports_failed_settlement_without_releasing_it() {
        let directory = tempdir().unwrap();
        let limiter = Arc::new(SettlementLimiter::default());
        limiter.0.fail_next_commit.store(true, Ordering::SeqCst);
        let result =
            AuditLogger::new_with_limiter(directory.path().join("audit.jsonl"), limiter.clone());
        assert!(result.is_err());
        assert_eq!(limiter.0.release_calls.load(Ordering::SeqCst), 0);
        assert_eq!(limiter.0.unfinished_drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn entry_serialization_excludes_sensitive_input() {
        let sensitive = "sk-abc123-secret-api-key";
        let audit = AuditEntry {
            input_hash: hash_input(sensitive),
            ..entry("execute")
        };
        let json = serde_json::to_string(&audit).unwrap();
        assert!(!json.contains(sensitive));
        assert!(json.contains("\"success\":true"));
    }

    #[test]
    fn logger_writes_linked_jsonl_and_reopen_continues_chain() {
        let tmp = NamedTempFile::new().unwrap();
        let path = tmp.path().to_path_buf();
        AuditLogger::new(path.clone())
            .unwrap()
            .log(&entry("one"))
            .unwrap();
        AuditLogger::new(path.clone())
            .unwrap()
            .log(&entry("two"))
            .unwrap();

        let content = fs::read_to_string(path).unwrap();
        let records: Vec<ChainedAuditEntry> = content
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].prev_hash, GENESIS_HASH);
        assert_eq!(records[1].prev_hash, records[0].entry_hash);
        assert_eq!(records[1].entry.action, "two");
    }

    #[test]
    fn legacy_audit_jsonl_is_renamed_and_chain_continues() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("audit.jsonl");
        AuditLogger::new(path.clone())
            .unwrap()
            .log(&entry("legacy"))
            .unwrap();
        let manifest = manifest_path(&path);
        fs::remove_file(manifest).unwrap();

        let logger = AuditLogger::new(path.clone()).expect("legacy log should migrate");
        assert!(path.exists(), "a fresh current segment should be created");
        let segments = fs::read_dir(directory.path())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("audit.segment-")
            })
            .count();
        assert_eq!(segments, 1);
        logger.log(&entry("continued")).unwrap();
        drop(logger);

        let reopened = AuditLogger::new(path.clone()).expect("migrated chain should reopen");
        reopened.log(&entry("third")).unwrap();
    }

    #[test]
    fn interrupted_manifest_replace_recovers_the_previous_manifest_without_copying() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("audit.jsonl");
        let logger = AuditLogger::new(path.clone()).unwrap();
        logger.log(&entry("before-interruption")).unwrap();
        drop(logger);

        let manifest = manifest_path(&path);
        let backup = manifest_backup_path(&path);
        fs::rename(&manifest, &backup).unwrap();
        assert!(!manifest.exists());

        let reopened = AuditLogger::new(path.clone())
            .expect("the retained previous manifest should recover an interrupted replace");
        assert!(manifest.exists());
        assert!(!backup.exists());
        reopened.log(&entry("after-recovery")).unwrap();
    }

    #[test]
    fn pruned_segments_are_not_reintroduced_into_manifest() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("audit.jsonl");
        let logger = AuditLogger::new(path.clone()).unwrap();
        logger.log(&entry("closed")).unwrap();
        drop(logger);

        let segment = directory.path().join("audit.segment-old.jsonl");
        fs::rename(&path, &segment).unwrap();
        File::create(&path).unwrap();
        let future = SystemTime::now()
            .checked_add(std::time::Duration::from_secs(RETENTION_DAYS * 86_400 + 1))
            .unwrap();
        prune_segments_at(&path, GENESIS_HASH, GENESIS_HASH, None, future).unwrap();

        assert!(
            !segment.exists(),
            "expired closed segment should be removed"
        );
        let manifest: AuditManifest =
            serde_json::from_str(&fs::read_to_string(manifest_path(&path)).unwrap()).unwrap();
        assert!(manifest.segments.is_empty());
    }

    #[test]
    fn startup_rejects_closed_segments_without_manifest() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("audit.jsonl");
        let logger = AuditLogger::new(path.clone()).unwrap();
        logger.log(&entry("orphan")).unwrap();
        drop(logger);
        fs::remove_file(manifest_path(&path)).unwrap();
        let segment = directory.path().join("audit.segment-orphan.jsonl");
        fs::rename(&path, &segment).unwrap();
        File::create(&path).unwrap();

        let error = AuditLogger::new(path)
            .err()
            .expect("orphaned closed segments must fail closed");
        assert!(error.to_string().contains("没有 manifest"));
    }

    #[test]
    fn startup_rejects_tampered_closed_segment_from_manifest() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("audit.jsonl");
        let logger = AuditLogger::new(path.clone()).unwrap();
        logger.log(&entry("closed")).unwrap();
        drop(logger);

        let segment = directory.path().join("audit.segment-closed.jsonl");
        fs::rename(&path, &segment).unwrap();
        let record: ChainedAuditEntry =
            serde_json::from_str(fs::read_to_string(&segment).unwrap().trim()).unwrap();
        File::create(&path).unwrap();
        prune_segments_at(
            &path,
            &record.entry_hash,
            &record.entry_hash,
            None,
            SystemTime::now(),
        )
        .unwrap();
        let content = fs::read_to_string(&segment)
            .unwrap()
            .replace("closed", "broken");
        fs::write(&segment, content).unwrap();

        let error = AuditLogger::new(path)
            .err()
            .expect("tampered closed segments must fail closed");
        assert!(error.to_string().contains("entry_hash"));
    }

    #[test]
    fn startup_fails_closed_on_tampered_entry() {
        let tmp = NamedTempFile::new().unwrap();
        let path = tmp.path().to_path_buf();
        AuditLogger::new(path.clone())
            .unwrap()
            .log(&entry("original"))
            .unwrap();
        let content = fs::read_to_string(&path).unwrap();
        fs::write(&path, content.replace("original", "tampered")).unwrap();

        let error = AuditLogger::new(path)
            .err()
            .expect("tampering must be rejected");
        assert!(error.to_string().contains("entry_hash"));
    }

    #[test]
    fn startup_rejects_fields_not_covered_by_the_hash() {
        let tmp = NamedTempFile::new().unwrap();
        let path = tmp.path().to_path_buf();
        AuditLogger::new(path.clone())
            .unwrap()
            .log(&entry("original"))
            .unwrap();
        let content = fs::read_to_string(&path).unwrap();
        fs::write(
            &path,
            content.replace("\"prev_hash\"", "\"unsigned\":true,\"prev_hash\""),
        )
        .unwrap();

        let error = AuditLogger::new(path)
            .err()
            .expect("unsigned fields must be rejected");
        assert!(error.to_string().contains("未签入哈希"));
    }

    #[test]
    fn startup_fails_closed_on_truncated_tail() {
        let tmp = NamedTempFile::new().unwrap();
        let path = tmp.path().to_path_buf();
        AuditLogger::new(path.clone())
            .unwrap()
            .log(&entry("complete"))
            .unwrap();
        let mut bytes = fs::read(&path).unwrap();
        bytes.pop();
        fs::write(&path, bytes).unwrap();

        let error = AuditLogger::new(path)
            .err()
            .expect("truncation must be rejected");
        assert!(error.to_string().contains("截断"));
    }

    #[test]
    fn startup_fails_closed_on_invalid_utf8_record() {
        let tmp = NamedTempFile::new().unwrap();
        fs::write(tmp.path(), [0xff, b'\n']).unwrap();

        let error = AuditLogger::new(tmp.path().to_path_buf())
            .err()
            .expect("invalid UTF-8 must be rejected");
        assert!(error.to_string().contains("UTF-8"));
    }

    #[test]
    fn startup_rejects_valid_but_noncanonical_json() {
        let tmp = NamedTempFile::new().unwrap();
        let path = tmp.path().to_path_buf();
        AuditLogger::new(path.clone())
            .unwrap()
            .log(&entry("canonical"))
            .unwrap();
        let content = fs::read_to_string(&path).unwrap();
        fs::write(&path, content.replacen('{', "{ ", 1)).unwrap();

        let error = AuditLogger::new(path)
            .err()
            .expect("noncanonical JSON must be rejected");
        assert!(error.to_string().contains("非规范编码"));
    }

    #[test]
    fn logger_remains_fail_closed_after_persistence_failure() {
        let tmp = NamedTempFile::new().unwrap();
        let logger = AuditLogger::new(tmp.path().to_path_buf()).unwrap();
        logger.fail_for_test("simulated persistence failure");
        assert!(logger.log(&entry("one")).is_err());
        assert!(logger.log(&entry("two")).is_err());
        assert!(fs::read_to_string(tmp.path()).unwrap().is_empty());
    }

    #[test]
    fn hash_input_is_sha256_lower_hex() {
        assert_eq!(hash_input("test").len(), 64);
        assert!(hash_input("test").chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(hash_input("test"), hash_input("test"));
        assert_ne!(hash_input("hello"), hash_input("world"));
    }

    #[test]
    fn logger_creates_parent_directory_and_reports_path() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("nested").join("audit.jsonl");
        let logger = AuditLogger::new(path.clone()).unwrap();
        assert_eq!(logger.log_path(), &path);
        assert!(path.exists());
    }
}
