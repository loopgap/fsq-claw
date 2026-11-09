//! Measure real SQLite WAL growth against the requests made by memory writes.
//!
//! The recorder observes reservation requests only. It does not implement the
//! production storage ledger or prove a general bound for other databases.

use std::fmt::Write as _;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use claw_api::storage_budget::{StorageClass, StorageDemand, StorageLimiter, StorageReservation};
use claw_api::{Memory, MemoryMetadata};
use claw_memory::SqliteMemory;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{Connection, SqliteConnection};

const FIELD_LIMIT: usize = 256 * 1024;
const FIXTURE_LIMIT: u64 = 16 * 1024 * 1024;
const BULK_ROWS: usize = 1024;
const BULK_CONTENT_BYTES: usize = 512;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Reserved {
    wal: u64,
    database: u64,
}

#[derive(Debug, Default)]
struct RecorderState {
    active: Reserved,
    outstanding: usize,
    requests: Vec<Vec<StorageDemand>>,
    simultaneous: Vec<Reserved>,
    at_commit: Vec<Reserved>,
}

#[derive(Debug)]
struct ReservationTrace {
    active: Reserved,
    outstanding: usize,
    requests: Vec<Vec<StorageDemand>>,
    simultaneous: Vec<Reserved>,
    at_commit: Vec<Reserved>,
}

impl ReservationTrace {
    fn covers(&self, wal: u64, database: u64) -> bool {
        self.simultaneous
            .iter()
            .any(|entry| entry.wal >= wal && entry.database >= database)
    }

    fn covers_at_commit(&self, wal: u64, database: u64) -> bool {
        self.at_commit
            .iter()
            .any(|entry| entry.wal >= wal && entry.database >= database)
    }
}

#[derive(Default)]
struct ReservationRecorder(Arc<Mutex<RecorderState>>);

struct RecordedReservation {
    state: Arc<Mutex<RecorderState>>,
    reserved: Reserved,
    settled: bool,
}

// Dropping an unsettled reservation leaves the amount outstanding.
impl RecordedReservation {
    fn settle(&mut self, committed: bool) {
        if self.settled {
            return;
        }
        let mut state = self.state.lock().unwrap();
        if committed {
            let active = state.active;
            state.at_commit.push(active);
        }
        state.active.wal = state.active.wal.checked_sub(self.reserved.wal).unwrap();
        state.active.database = state
            .active
            .database
            .checked_sub(self.reserved.database)
            .unwrap();
        state.outstanding = state.outstanding.checked_sub(1).unwrap();
        let active = state.active;
        state.simultaneous.push(active);
        self.settled = true;
    }
}

#[async_trait]
impl StorageReservation for RecordedReservation {
    async fn commit(&mut self) -> claw_api::Result<()> {
        self.settle(true);
        Ok(())
    }

    async fn release(&mut self) -> claw_api::Result<()> {
        self.settle(false);
        Ok(())
    }
}

#[async_trait]
impl StorageLimiter for ReservationRecorder {
    async fn reserve(
        &self,
        demands: &[StorageDemand],
    ) -> claw_api::Result<Box<dyn StorageReservation>> {
        let mut reserved = Reserved::default();
        for demand in demands {
            match demand.class {
                StorageClass::MemoryWal | StorageClass::MemoryWalRecovery => {
                    reserved.wal = reserved.wal.checked_add(demand.bytes).unwrap();
                }
                StorageClass::MemoryDatabase => {
                    reserved.database = reserved.database.checked_add(demand.bytes).unwrap();
                }
                _ => {}
            }
        }
        let mut state = self.0.lock().unwrap();
        state.active.wal = state.active.wal.checked_add(reserved.wal).unwrap();
        state.active.database = state
            .active
            .database
            .checked_add(reserved.database)
            .unwrap();
        state.outstanding += 1;
        state.requests.push(demands.to_vec());
        let active = state.active;
        state.simultaneous.push(active);
        drop(state);
        Ok(Box::new(RecordedReservation {
            state: Arc::clone(&self.0),
            reserved,
            settled: false,
        }))
    }
}

impl ReservationRecorder {
    fn take(&self) -> ReservationTrace {
        let mut state = self.0.lock().unwrap();
        ReservationTrace {
            active: state.active,
            outstanding: state.outstanding,
            requests: std::mem::take(&mut state.requests),
            simultaneous: std::mem::take(&mut state.simultaneous),
            at_commit: std::mem::take(&mut state.at_commit),
        }
    }
}

struct Measurement {
    wal_bytes: u64,
    wal_frame_bytes: u64,
    frames: i64,
    checkpointed_frames: i64,
    page_size: u64,
    database_growth: u64,
    free_pages_before: i64,
    free_pages_after: i64,
}

struct Fixture {
    root: tempfile::TempDir,
    memory: SqliteMemory,
    recorder: Arc<ReservationRecorder>,
    observer: SqliteConnection,
    reader: SqliteConnection,
    wal: PathBuf,
}

struct Monitor<'a> {
    root: &'a Path,
    recorder: &'a ReservationRecorder,
    observer: &'a mut SqliteConnection,
    reader: &'a mut SqliteConnection,
    wal: &'a Path,
}

async fn checkpoint(connection: &mut SqliteConnection, mode: &str) -> (i64, i64, i64) {
    let statement = match mode {
        "TRUNCATE" => "PRAGMA wal_checkpoint(TRUNCATE)",
        "NOOP" => "PRAGMA wal_checkpoint(NOOP)",
        _ => panic!("unsupported checkpoint mode"),
    };
    sqlx::query_as(statement)
        .fetch_one(connection)
        .await
        .unwrap()
}

async fn pragma_i64(connection: &mut SqliteConnection, statement: &'static str) -> i64 {
    sqlx::query_scalar(statement)
        .fetch_one(connection)
        .await
        .unwrap()
}

fn file_len(path: &Path) -> u64 {
    match std::fs::metadata(path) {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(error) => panic!("cannot stat {}: {error}", path.display()),
    }
}

fn assert_fixture_size(root: &Path) {
    let bytes: u64 = std::fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().metadata().unwrap().len())
        .sum();
    assert!(bytes <= FIXTURE_LIMIT, "fixture used {bytes} bytes");
}

impl Fixture {
    async fn new(label: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("memory.sqlite3");
        let recorder = Arc::new(ReservationRecorder::default());
        let memory = SqliteMemory::open(&database, 1)
            .await
            .unwrap()
            .with_storage_limiter(recorder.clone());

        // Disable automatic checkpoints on the single actual writer connection.
        let pool = memory.runtime_shared_pool().await.unwrap();
        let mut writer = pool.acquire().await.unwrap();
        let setting = pragma_i64(&mut writer, "PRAGMA wal_autocheckpoint=0").await;
        assert_eq!(setting, 0);
        drop(writer);
        drop(pool);

        // Open the observer after the real schema and triggers exist.
        let options = SqliteConnectOptions::new().filename(&database);
        let mut observer = SqliteConnection::connect_with(&options).await.unwrap();
        let reader = SqliteConnection::connect_with(&options).await.unwrap();
        let (version, source): (String, String) =
            sqlx::query_as("SELECT sqlite_version(), sqlite_source_id()")
                .fetch_one(&mut observer)
                .await
                .unwrap();
        let options: Vec<String> = sqlx::query_scalar("PRAGMA compile_options")
            .fetch_all(&mut observer)
            .await
            .unwrap();
        let (journal,): (String,) = sqlx::query_as("PRAGMA journal_mode")
            .fetch_one(&mut observer)
            .await
            .unwrap();
        assert_eq!(journal.to_ascii_lowercase(), "wal");
        eprintln!("scenario={label} sqlite={version} source={source} options={options:?}");
        let wal = root.path().join("memory.sqlite3-wal");
        Self {
            root,
            memory,
            recorder,
            observer,
            reader,
            wal,
        }
    }

    fn parts(&mut self) -> (&SqliteMemory, Monitor<'_>) {
        let Self {
            root,
            memory,
            recorder,
            observer,
            reader,
            wal,
        } = self;
        (
            memory,
            Monitor {
                root: root.path(),
                recorder,
                observer,
                reader,
                wal,
            },
        )
    }

    async fn close(self) {
        self.reader.close().await.unwrap();
        self.observer.close().await.unwrap();
        self.memory.close().await;
        self.root.close().unwrap();
    }
}

impl Monitor<'_> {
    async fn measure<T>(
        &mut self,
        label: &str,
        operation: impl Future<Output = claw_api::Result<T>>,
    ) -> (T, Measurement, ReservationTrace) {
        // No read transaction is held while the previous WAL is truncated.
        let truncated = checkpoint(self.observer, "TRUNCATE").await;
        assert_eq!(truncated.0, 0, "TRUNCATE did not acquire the writer lock");
        assert_eq!(file_len(self.wal), 0, "WAL was not truncated");
        let page_size = u64::try_from(pragma_i64(self.observer, "PRAGMA page_size").await).unwrap();
        let before_pages = pragma_i64(self.observer, "PRAGMA page_count").await;
        let free_pages_before = pragma_i64(self.observer, "PRAGMA freelist_count").await;
        let previous = self.recorder.take();
        assert!(
            previous.requests.is_empty()
                && previous.outstanding == 0
                && previous.active == Reserved::default(),
            "unconsumed or unsettled reservation: {previous:?}"
        );

        // A real snapshot keeps committed frames available to the observer.
        let mut snapshot = self.reader.begin().await.unwrap();
        let _: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memories")
            .fetch_one(&mut *snapshot)
            .await
            .unwrap();
        let result = operation.await.unwrap();
        let wal_bytes = file_len(self.wal);
        let status = checkpoint(self.observer, "NOOP").await;
        assert_eq!(status.0, 0, "NOOP checkpoint failed: {status:?}");
        assert!(
            status.1 > status.2 && status.2 >= 0,
            "reader did not hold WAL frames: {status:?}"
        );
        let frame_bytes = 32 + u64::try_from(status.1).unwrap() * (page_size + 24);
        assert!(
            wal_bytes >= frame_bytes,
            "WAL length {wal_bytes}, frames need {frame_bytes}"
        );
        let after_pages = pragma_i64(self.observer, "PRAGMA page_count").await;
        let free_pages_after = pragma_i64(self.observer, "PRAGMA freelist_count").await;
        snapshot.rollback().await.unwrap();
        let trace = self.recorder.take();
        assert_fixture_size(self.root);
        eprintln!(
            "operation={label} wal_file_bytes={wal_bytes} wal_frame_bytes={frame_bytes} frames={} checkpointed={} page_size={page_size} pages_before={before_pages} pages_after={after_pages} free_before={free_pages_before} free_after={free_pages_after} trace={trace:?}",
            status.1, status.2
        );
        (
            result,
            Measurement {
                wal_bytes,
                wal_frame_bytes: frame_bytes,
                frames: status.1,
                checkpointed_frames: status.2,
                page_size,
                database_growth: u64::try_from(after_pages.saturating_sub(before_pages).max(0))
                    .unwrap()
                    * page_size,
                free_pages_before,
                free_pages_after,
            },
            trace,
        )
    }
}

fn metadata(tag_char: char, max_serialized: bool) -> MemoryMetadata {
    let mut metadata = MemoryMetadata {
        source: "wal-growth-test".to_string(),
        timestamp: chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
        tags: vec![String::new()],
        importance: 0.5,
    };
    if max_serialized {
        // Source is persisted separately and appears in several real indexes.
        metadata.source.clear();
        let overhead = serde_json::to_vec(&metadata).unwrap().len();
        metadata.source = tag_char.to_string().repeat(FIELD_LIMIT - overhead);
        assert_eq!(serde_json::to_vec(&metadata).unwrap().len(), FIELD_LIMIT);
    }
    metadata
}

fn content(seed: usize, size: usize) -> String {
    let mut value = String::with_capacity(size + 32);
    let mut index = 0;
    while value.len() < size {
        write!(value, "term{seed:08x}{index:08x} ").unwrap();
        index += 1;
    }
    value.truncate(size);
    assert_eq!(value.len(), size);
    value
}

fn check_reserved(
    label: &str,
    measurement: &Measurement,
    trace: &ReservationTrace,
    failures: &mut Vec<String>,
) {
    let peak_wal = trace
        .simultaneous
        .iter()
        .map(|entry| entry.wal)
        .max()
        .unwrap_or(0);
    let peak_database = trace
        .simultaneous
        .iter()
        .map(|entry| entry.database)
        .max()
        .unwrap_or(0);
    let covered = trace.covers_at_commit(measurement.wal_bytes, measurement.database_growth);
    eprintln!(
        "comparison={label} wal_file_bytes={} wal_frame_bytes={} peak_wal={peak_wal} db_page_growth_bytes={} peak_db={peak_database} covered_at_commit={covered} frames={} checkpointed={} page_size={} free_before={} free_after={} trace={trace:?}",
        measurement.wal_bytes,
        measurement.wal_frame_bytes,
        measurement.database_growth,
        measurement.frames,
        measurement.checkpointed_frames,
        measurement.page_size,
        measurement.free_pages_before,
        measurement.free_pages_after
    );
    if !covered {
        failures.push(format!(
            "{label}: no simultaneously held reservation covers WAL {} and database growth {} (peak WAL {peak_wal}, peak DB {peak_database})",
            measurement.wal_bytes, measurement.database_growth
        ));
    }
    if trace.outstanding != 0 || trace.active != Reserved::default() {
        failures.push(format!(
            "{label}: unsettled reservation retained: {trace:?}"
        ));
    }
}

async fn maximum_fields(failures: &mut Vec<String>) {
    let mut fixture = Fixture::new("maximum-fields").await;
    let first = content(1, FIELD_LIMIT);
    let first_metadata = metadata('a', true);
    eprintln!(
        "maximum input content={} metadata={}",
        first.len(),
        serde_json::to_vec(&first_metadata).unwrap().len()
    );
    let (memory, mut monitor) = fixture.parts();
    let (id, observed, demands) = monitor
        .measure("store-max", memory.store(first, first_metadata))
        .await;
    check_reserved("store-max", &observed, &demands, failures);

    let second = content(2, FIELD_LIMIT);
    let second_metadata = metadata('b', true);
    let (_, observed, demands) = monitor
        .measure("update-max", memory.update(&id, second, second_metadata))
        .await;
    check_reserved("update-max", &observed, &demands, failures);
    assert_eq!(
        memory.get(&id).await.unwrap().unwrap().content.len(),
        FIELD_LIMIT
    );
    let (_, observed, demands) = monitor.measure("delete-max", memory.delete(&id)).await;
    check_reserved("delete-max", &observed, &demands, failures);
    assert!(memory.get(&id).await.unwrap().is_none());
    fixture.close().await;
}

async fn many_rows(failures: &mut Vec<String>) {
    let mut fixture = Fixture::new("many-rows").await;
    let items: Vec<_> = (0..BULK_ROWS)
        .map(|index| {
            (
                content(index + 100, BULK_CONTENT_BYTES),
                metadata('x', false),
            )
        })
        .collect();
    assert!(items.iter().map(|item| item.0.len()).sum::<usize>() <= FIXTURE_LIMIT as usize);
    let ids = fixture.memory.store_batch(items).await.unwrap();
    assert_eq!(ids.len(), BULK_ROWS);
    let seed_demands = fixture.recorder.take();
    assert_eq!(
        seed_demands.outstanding, 0,
        "seed reservation did not settle"
    );
    assert_eq!(seed_demands.active, Reserved::default());
    eprintln!(
        "seed rows={BULK_ROWS} content_bytes={} demands={seed_demands:?}",
        BULK_ROWS * BULK_CONTENT_BYTES
    );
    assert_fixture_size(fixture.root.path());
    let (memory, mut monitor) = fixture.parts();
    let (_, observed, demands) = monitor
        .measure("delete-by-id", memory.delete(&ids[0]))
        .await;
    check_reserved("delete-by-id", &observed, &demands, failures);
    assert_eq!(memory.count().await.unwrap(), BULK_ROWS - 1);
    let (_, observed, demands) = monitor.measure("clear-many", memory.clear()).await;
    check_reserved("clear-many", &observed, &demands, failures);
    assert_eq!(memory.count().await.unwrap(), 0);
    fixture.close().await;
}

fn test_demands(wal: u64, database: u64) -> [StorageDemand; 2] {
    [
        StorageDemand {
            class: StorageClass::MemoryWal,
            bytes: wal,
        },
        StorageDemand {
            class: StorageClass::MemoryDatabase,
            bytes: database,
        },
    ]
}

#[tokio::test]
async fn recorder_does_not_add_released_reservations() {
    let recorder = ReservationRecorder::default();
    let mut first = recorder.reserve(&test_demands(100, 20)).await.unwrap();
    first.release().await.unwrap();
    let mut second = recorder.reserve(&test_demands(90, 80)).await.unwrap();
    second.commit().await.unwrap();
    let trace = recorder.take();
    assert!(trace.covers(100, 20));
    assert!(trace.covers(90, 80));
    assert!(
        !trace.covers(100, 80),
        "different times must not be combined"
    );
    assert!(!trace.covers_at_commit(100, 80));
    assert_eq!(trace.outstanding, 0);
    assert_eq!(trace.active, Reserved::default());

    let unknown = recorder.reserve(&test_demands(30, 40)).await.unwrap();
    drop(unknown);
    let retained = recorder.take();
    assert_eq!(retained.outstanding, 1);
    assert_eq!(
        retained.active,
        Reserved {
            wal: 30,
            database: 40
        }
    );
}

#[tokio::test]
async fn recorder_counts_simultaneous_reservations() {
    let recorder = ReservationRecorder::default();
    let mut first = recorder.reserve(&test_demands(100, 20)).await.unwrap();
    let mut second = recorder.reserve(&test_demands(90, 80)).await.unwrap();
    second.commit().await.unwrap();
    first.release().await.unwrap();
    let trace = recorder.take();
    assert!(trace.covers(190, 100));
    assert!(trace.covers_at_commit(190, 100));
    assert_eq!(trace.outstanding, 0);
    assert_eq!(trace.active, Reserved::default());
}

#[tokio::test]
async fn real_fts_wal_growth_fits_requested_reservations() {
    let mut failures = Vec::new();
    maximum_fields(&mut failures).await;
    many_rows(&mut failures).await;
    assert!(
        failures.is_empty(),
        "actual SQLite growth exceeded requests: {failures:?}"
    );
}
