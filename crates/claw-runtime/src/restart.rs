//! Persistent restart limits for a single cooperating service instance.
//!
//! The host must keep [`RestartLease`] alive until the process exits and must
//! keep the control directory outside database backup and restore operations.

use std::path::Path;
#[cfg(all(target_os = "linux", feature = "os-resources"))]
use std::path::PathBuf;

/// A restart cannot be authorized without reliable process and clock evidence.
#[derive(Debug, thiserror::Error)]
pub enum RestartError {
    /// The required operating-system interfaces are unavailable.
    #[error("restart budget requires Linux and the os-resources feature")]
    Unsupported,
    /// A previous process or another restart operation still owns a lock.
    #[error("restart budget is busy: {0}")]
    Busy(String),
    /// The rolling restart limit has been reached.
    #[error("restart budget exhausted")]
    Exhausted,
    /// A clock moved backwards relative to the durable record.
    #[error("restart clock moved backwards")]
    ClockRollback,
    /// An existing process, clock, or record cannot be verified.
    #[error("restart budget unavailable: {0}")]
    Unavailable(String),
    /// A durable record or its directory could not be read or written.
    #[error("restart budget I/O error: {0}")]
    Io(String),
}

/// The last process recorded by the host.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestartProcess {
    /// Linux process ID in the recorded PID namespace.
    pub pid: u32,
    /// Kernel process start time, in clock ticks since boot.
    pub start_ticks: u64,
    /// Kernel boot ID at process registration.
    pub boot_id: String,
    /// Linux PID namespace identity.
    pub pid_namespace: String,
}

/// Current rolling counts; observing them does not consume a restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartState {
    /// Whether the host has registered an initial process.
    pub initialized: bool,
    /// Last recorded process; this field alone does not prove it is alive.
    pub last_process: Option<RestartProcess>,
    /// Restart permits issued within the last 15 minutes.
    pub last_15_minutes: usize,
    /// Restart permits issued within the last hour.
    pub last_hour: usize,
    /// A permit has been issued and has not yet been consumed by a host.
    pub permit_pending: bool,
}

/// Persistent restart record rooted at `<data_root>/control`.
#[derive(Debug, Clone)]
pub struct RestartBudget {
    #[cfg(all(target_os = "linux", feature = "os-resources"))]
    directory: PathBuf,
}

/// The host must hold this lock for its entire process lifetime.
#[must_use = "the restart lease must be held until the host process exits"]
#[derive(Debug)]
pub struct RestartLease {
    #[cfg(all(target_os = "linux", feature = "os-resources"))]
    _lock: std::fs::File,
}

#[cfg(all(target_os = "linux", feature = "os-resources"))]
mod linux {
    use super::*;
    use claw_platform::resource::{BootClock, read_boot_clock};
    use serde::{Deserialize, Serialize};
    use std::fs::{self, File, OpenOptions, TryLockError};
    use std::io::{ErrorKind, Read, Write};
    use std::time::{SystemTime, UNIX_EPOCH};

    const QUARTER_HOUR_MS: u64 = 15 * 60 * 1_000;
    const HOUR_MS: u64 = 60 * 60 * 1_000;
    const MAX_RECORD_BYTES: u64 = 16 * 1024;

    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Stamp {
        boot_id: String,
        uptime_ms: u64,
    }

    #[derive(Debug, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Record {
        version: u8,
        last_wall_ms: u64,
        last_clock: Stamp,
        attempts: Vec<Stamp>,
        owner: RestartProcess,
        permit_pending: bool,
    }

    struct Now {
        boot: BootClock,
        wall_ms: u64,
    }

    fn now() -> Result<Now, RestartError> {
        let boot =
            read_boot_clock().map_err(|error| RestartError::Unavailable(error.to_string()))?;
        let wall_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| RestartError::ClockRollback)?
            .as_millis()
            .try_into()
            .map_err(|_| RestartError::Unavailable("wall clock is too large".into()))?;
        Ok(Now { boot, wall_ms })
    }

    fn stamp(now: &Now) -> Stamp {
        Stamp {
            boot_id: now.boot.boot_id.clone(),
            uptime_ms: now.boot.uptime_ms,
        }
    }

    fn age(now: &Now, attempt: &Stamp, record: &Record) -> Result<u64, RestartError> {
        if attempt.boot_id == now.boot.boot_id {
            now.boot
                .uptime_ms
                .checked_sub(attempt.uptime_ms)
                .ok_or(RestartError::ClockRollback)
        } else {
            // Attempts from an earlier boot have no uptime comparable to this
            // boot.  Use the wall clock recorded with the latest attempt so a
            // reboot does not turn the whole 15-minute window into "age 0" and
            // permanently exhaust the budget before claw-host can start.
            now.wall_ms
                .checked_sub(record.last_wall_ms)
                .ok_or(RestartError::ClockRollback)
        }
    }

    fn counts(record: &Record, now: &Now) -> Result<(usize, usize), RestartError> {
        if record.version != 1 || record.attempts.len() > 4 || record.owner.pid == 0 {
            return Err(RestartError::Unavailable("invalid restart record".into()));
        }
        if now.wall_ms < record.last_wall_ms
            || (record.last_clock.boot_id == now.boot.boot_id
                && now.boot.uptime_ms < record.last_clock.uptime_ms)
        {
            return Err(RestartError::ClockRollback);
        }
        let mut quarter = 0;
        let mut hour = 0;
        for attempt in &record.attempts {
            let age = age(now, attempt, record)?;
            quarter += usize::from(age < QUARTER_HOUR_MS);
            hour += usize::from(age < HOUR_MS);
        }
        Ok((quarter, hour))
    }

    fn state(record: Option<&Record>, now: &Now) -> Result<RestartState, RestartError> {
        match record {
            Some(record) => {
                let (last_15_minutes, last_hour) = counts(record, now)?;
                Ok(RestartState {
                    initialized: true,
                    last_process: Some(record.owner.clone()),
                    last_15_minutes,
                    last_hour,
                    permit_pending: record.permit_pending,
                })
            }
            None => Ok(RestartState {
                initialized: false,
                last_process: None,
                last_15_minutes: 0,
                last_hour: 0,
                permit_pending: false,
            }),
        }
    }

    fn io_error(action: &str, path: &Path, error: std::io::Error) -> RestartError {
        RestartError::Io(format!("{action} {}: {error}", path.display()))
    }

    fn lock(path: &Path) -> Result<File, RestartError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|error| io_error("open", path, error))?;
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(TryLockError::WouldBlock) => Err(RestartError::Busy(path.display().to_string())),
            Err(TryLockError::Error(error)) => Err(io_error("lock", path, error)),
        }
    }

    fn read_record(path: &Path) -> Result<Option<Record>, RestartError> {
        let marker = path.with_file_name("restart-initialized");
        let initialized = match fs::metadata(&marker) {
            Ok(metadata) if metadata.is_file() => true,
            Ok(_) => return Err(RestartError::Unavailable("invalid restart marker".into())),
            Err(error) if error.kind() == ErrorKind::NotFound => false,
            Err(error) => return Err(io_error("read marker", &marker, error)),
        };
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound && !initialized => return Ok(None),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Err(RestartError::Unavailable(
                    "initialized restart record is missing".into(),
                ));
            }
            Err(error) => return Err(io_error("read", path, error)),
        };
        if !initialized {
            return Err(RestartError::Unavailable(
                "restart initialization marker is missing".into(),
            ));
        }
        let mut data = Vec::new();
        file.take(MAX_RECORD_BYTES + 1)
            .read_to_end(&mut data)
            .map_err(|error| io_error("read", path, error))?;
        if data.len() as u64 > MAX_RECORD_BYTES {
            return Err(RestartError::Unavailable(
                "restart record is too large".into(),
            ));
        }
        serde_json::from_slice(&data)
            .map(Some)
            .map_err(|error| RestartError::Unavailable(format!("invalid restart record: {error}")))
    }

    fn initialize_marker(directory: &Path) -> Result<(), RestartError> {
        let marker = directory.join("restart-initialized");
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&marker)
            .map_err(|error| io_error("create marker", &marker, error))?;
        file.sync_all()
            .map_err(|error| io_error("sync marker", &marker, error))?;
        File::open(directory)
            .and_then(|file| file.sync_all())
            .map_err(|error| io_error("sync directory", directory, error))
    }

    fn write_record(directory: &Path, record: &Record) -> Result<(), RestartError> {
        let destination = directory.join("restart-budget.json");
        let temporary = directory.join(format!(".restart-budget-{}.tmp", uuid::Uuid::new_v4()));
        let mut created = false;
        let result = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
                .map_err(|error| io_error("create", &temporary, error))?;
            created = true;
            serde_json::to_writer(&mut file, record)
                .map_err(|error| RestartError::Io(format!("serialize restart record: {error}")))?;
            file.write_all(b"\n")
                .map_err(|error| io_error("write", &temporary, error))?;
            file.sync_all()
                .map_err(|error| io_error("sync", &temporary, error))?;
            fs::rename(&temporary, &destination)
                .map_err(|error| io_error("rename", &destination, error))?;
            File::open(directory)
                .and_then(|file| file.sync_all())
                .map_err(|error| io_error("sync directory", directory, error))
        })();
        if result.is_err() && created && temporary.exists() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }

    fn start_ticks(text: &str) -> Result<u64, RestartError> {
        let (_, rest) = text
            .rsplit_once(") ")
            .ok_or_else(|| RestartError::Unavailable("invalid process stat".into()))?;
        rest.split_whitespace()
            .nth(19)
            .and_then(|value| value.parse().ok())
            .ok_or_else(|| RestartError::Unavailable("missing process start time".into()))
    }

    fn pid_namespace() -> Result<String, RestartError> {
        fs::read_link("/proc/self/ns/pid")
            .map_err(|error| RestartError::Unavailable(format!("PID namespace: {error}")))?
            .into_os_string()
            .into_string()
            .map_err(|_| RestartError::Unavailable("invalid PID namespace".into()))
    }

    fn current_process(now: &Now) -> Result<RestartProcess, RestartError> {
        let stat = fs::read_to_string("/proc/self/stat")
            .map_err(|error| RestartError::Unavailable(format!("process stat: {error}")))?;
        let pid = std::process::id();
        if stat
            .split_whitespace()
            .next()
            .and_then(|value| value.parse::<u32>().ok())
            != Some(pid)
        {
            return Err(RestartError::Unavailable(
                "procfs and process PID namespaces disagree".into(),
            ));
        }
        Ok(RestartProcess {
            pid,
            start_ticks: start_ticks(&stat)?,
            boot_id: now.boot.boot_id.clone(),
            pid_namespace: pid_namespace()?,
        })
    }

    fn ensure_exited(owner: &RestartProcess, now: &Now) -> Result<(), RestartError> {
        if owner.boot_id != now.boot.boot_id {
            return Ok(());
        }
        let current = current_process(now)?;
        if owner.pid_namespace != current.pid_namespace {
            return Err(RestartError::Unavailable(
                "PID namespace changed since registration".into(),
            ));
        }
        let mounts = fs::read_to_string("/proc/mounts")
            .map_err(|error| RestartError::Unavailable(format!("procfs mount: {error}")))?;
        let proc_mount = mounts
            .lines()
            .find_map(|line| {
                let mut fields = line.split_whitespace();
                let _source = fields.next()?;
                let mount = fields.next()?;
                let kind = fields.next()?;
                let options = fields.next()?;
                (mount == "/proc" && kind == "proc").then_some(options)
            })
            .ok_or_else(|| RestartError::Unavailable("procfs mount unavailable".into()))?;
        if proc_mount.split(',').any(|option| {
            option == "hidepid" || (option.starts_with("hidepid=") && option != "hidepid=0")
        }) {
            return Err(RestartError::Unavailable(
                "procfs hides other processes".into(),
            ));
        }
        match fs::read_to_string(format!("/proc/{}/stat", owner.pid)) {
            Ok(stat) if start_ticks(&stat)? == owner.start_ticks => Err(RestartError::Busy(
                format!("previous PID {} has not exited", owner.pid),
            )),
            Ok(_) => Ok(()), // PID was reused; it is not the recorded process.
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(RestartError::Unavailable(format!(
                "previous process status: {error}"
            ))),
        }
    }

    impl RestartBudget {
        /// Opens a restart budget under an existing data root, outside database backups.
        pub fn open(data_root: &Path) -> Result<Self, RestartError> {
            if !data_root.is_dir() {
                return Err(RestartError::Unavailable(
                    "data root must already exist as a directory".into(),
                ));
            }
            let directory = data_root.join("control");
            match fs::create_dir(&directory) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::AlreadyExists && directory.is_dir() => {}
                Err(error) => return Err(io_error("create", &directory, error)),
            }
            File::open(data_root)
                .and_then(|file| file.sync_all())
                .map_err(|error| io_error("sync data root", data_root, error))?;
            Ok(Self { directory })
        }

        /// Reads the durable counts without granting a permit.
        pub fn state(&self) -> Result<RestartState, RestartError> {
            let _record_lock = lock(&self.directory.join("restart-budget.lock"))?;
            let record = read_record(&self.directory.join("restart-budget.json"))?;
            state(record.as_ref(), &now()?)
        }

        /// Grants and durably counts one restart after proving the previous process exited.
        pub fn request_restart(&self) -> Result<RestartState, RestartError> {
            let _record_lock = lock(&self.directory.join("restart-budget.lock"))?;
            let _owner_lock = lock(&self.directory.join("restart-owner.lock"))?;
            let mut record =
                read_record(&self.directory.join("restart-budget.json"))?.ok_or_else(|| {
                    RestartError::Unavailable("initial process has not registered".into())
                })?;
            let now = now()?;
            let (quarter, hour) = counts(&record, &now)?;
            ensure_exited(&record.owner, &now)?;
            if quarter >= 2 || hour >= 4 {
                return Err(RestartError::Exhausted);
            }
            let mut kept = Vec::with_capacity(4);
            for attempt in &record.attempts {
                if age(&now, attempt, &record)? < HOUR_MS {
                    kept.push(attempt.clone());
                }
            }
            kept.push(stamp(&now));
            record.attempts = kept;
            record.last_wall_ms = now.wall_ms;
            record.last_clock = stamp(&now);
            record.permit_pending = true;
            write_record(&self.directory, &record)?;
            state(Some(&record), &now)
        }

        /// Registers this process and holds its ownership lock until the returned lease is dropped.
        /// A missing record permits the first registration; callers must stop any legacy host first.
        pub fn register_current_process(&self) -> Result<RestartLease, RestartError> {
            let _record_lock = lock(&self.directory.join("restart-budget.lock"))?;
            let owner_lock = lock(&self.directory.join("restart-owner.lock"))?;
            let existing = read_record(&self.directory.join("restart-budget.json"))?;
            let now = now()?;
            let process = current_process(&now)?;
            let record = match existing {
                Some(mut record) => {
                    counts(&record, &now)?;
                    if !record.permit_pending {
                        return Err(RestartError::Unavailable(
                            "restart permit has not been granted".into(),
                        ));
                    }
                    ensure_exited(&record.owner, &now)?;
                    record.last_wall_ms = now.wall_ms;
                    record.last_clock = stamp(&now);
                    record.owner = process;
                    record.permit_pending = false;
                    record
                }
                None => {
                    initialize_marker(&self.directory)?;
                    Record {
                        version: 1,
                        last_wall_ms: now.wall_ms,
                        last_clock: stamp(&now),
                        attempts: Vec::new(),
                        owner: process,
                        permit_pending: false,
                    }
                }
            };
            write_record(&self.directory, &record)?;
            Ok(RestartLease { _lock: owner_lock })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::process::{Command, Stdio};
        use std::thread;
        use std::time::{Duration, Instant};

        fn fake_now(boot_id: &str, uptime_ms: u64, wall_ms: u64) -> Now {
            Now {
                boot: BootClock {
                    boot_id: boot_id.into(),
                    uptime_ms,
                },
                wall_ms,
            }
        }

        #[test]
        fn rolling_limits_and_clock_rollback_are_conservative() {
            let clock = fake_now("boot-a", 1_000_000, 5_000_000);
            let mut record = Record {
                version: 1,
                last_wall_ms: clock.wall_ms,
                last_clock: stamp(&clock),
                attempts: vec![
                    Stamp {
                        boot_id: "boot-a".into(),
                        uptime_ms: 100_000,
                    },
                    Stamp {
                        boot_id: "boot-a".into(),
                        uptime_ms: 999_999,
                    },
                ],
                owner: RestartProcess {
                    pid: 10,
                    start_ticks: 3,
                    boot_id: "boot-a".into(),
                    pid_namespace: "pid:[1]".into(),
                },
                permit_pending: false,
            };
            assert_eq!(counts(&record, &clock).unwrap(), (1, 2));
            assert!(matches!(
                counts(&record, &fake_now("boot-a", 999_999, 5_000_000)),
                Err(RestartError::ClockRollback)
            ));
            assert!(matches!(
                counts(&record, &fake_now("boot-a", 1_000_000, 4_999_999)),
                Err(RestartError::ClockRollback)
            ));
            assert_eq!(
                counts(&record, &fake_now("boot-b", 0, 5_000_001)).unwrap(),
                (2, 2)
            );
            assert_eq!(
                counts(&record, &fake_now("boot-b", 0, 5_000_000 + QUARTER_HOUR_MS),).unwrap(),
                (0, 2)
            );
            assert_eq!(
                counts(&record, &fake_now("boot-b", 0, 5_000_000 + HOUR_MS)).unwrap(),
                (0, 0)
            );
            record.last_clock.uptime_ms = 4_000_000;
            record.attempts = [600_000, 1_500_000, 2_400_000, 3_300_000]
                .into_iter()
                .map(|uptime_ms| Stamp {
                    boot_id: "boot-a".into(),
                    uptime_ms,
                })
                .collect();
            assert_eq!(
                counts(&record, &fake_now("boot-a", 4_000_000, 5_000_001)).unwrap(),
                (1, 4)
            );
        }

        #[test]
        fn missing_initialized_record_cannot_reset_the_limit() {
            let dir = tempfile::tempdir().unwrap();
            let budget = RestartBudget::open(dir.path()).unwrap();
            initialize_marker(&dir.path().join("control")).unwrap();
            assert!(matches!(budget.state(), Err(RestartError::Unavailable(_))));
            assert!(matches!(
                budget.register_current_process(),
                Err(RestartError::Unavailable(_))
            ));
        }

        #[test]
        fn process_lock_and_concurrent_restart_requests() {
            const TEST_PATH: &str = "CLAW_RESTART_BUDGET_TEST_PATH";
            const TEST_ROLE: &str = "CLAW_RESTART_BUDGET_TEST_ROLE";
            if let Some(path) = std::env::var_os(TEST_PATH) {
                let path = PathBuf::from(path);
                let budget = RestartBudget::open(&path).unwrap();
                let role = std::env::var(TEST_ROLE).unwrap();
                if role == "owner" {
                    let _lease = budget.register_current_process().unwrap();
                    fs::write(path.join("ready"), b"ready").unwrap();
                    let deadline = Instant::now() + Duration::from_secs(10);
                    while !path.join("release").exists() && Instant::now() < deadline {
                        thread::sleep(Duration::from_millis(10));
                    }
                    assert!(path.join("release").exists());
                } else {
                    match budget.request_restart() {
                        Ok(_) => fs::write(path.join(format!("permit-{role}")), b"ok").unwrap(),
                        Err(RestartError::Busy(_) | RestartError::Exhausted) => {}
                        Err(error) => panic!("unexpected restart failure: {error}"),
                    }
                }
                return;
            }

            let dir = tempfile::tempdir().unwrap();
            let budget = RestartBudget::open(dir.path()).unwrap();
            assert!(matches!(
                budget.request_restart(),
                Err(RestartError::Unavailable(_))
            ));
            let spawn = |role: &str| {
                Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "restart::linux::tests::process_lock_and_concurrent_restart_requests",
                    ])
                    .env(TEST_PATH, dir.path())
                    .env(TEST_ROLE, role)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap()
            };
            let mut owner = spawn("owner");
            let deadline = Instant::now() + Duration::from_secs(10);
            while !dir.path().join("ready").exists() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            assert!(dir.path().join("ready").exists());
            assert!(matches!(
                budget.request_restart(),
                Err(RestartError::Busy(_))
            ));
            fs::write(dir.path().join("release"), b"exit").unwrap();
            assert!(owner.wait().unwrap().success());
            let mut children: Vec<_> = (0..4).map(|index| spawn(&index.to_string())).collect();
            for child in &mut children {
                assert!(child.wait().unwrap().success());
            }
            let permits = (0..4)
                .filter(|index| dir.path().join(format!("permit-{index}")).exists())
                .count();
            assert!((1..=2).contains(&permits));
            let state = budget.state().unwrap();
            assert_eq!(state.last_15_minutes, permits);
            assert_eq!(state.last_hour, permits);
            if permits == 1 {
                assert_eq!(budget.request_restart().unwrap().last_15_minutes, 2);
            }
            assert!(matches!(
                budget.request_restart(),
                Err(RestartError::Exhausted)
            ));
            let lease = budget.register_current_process().unwrap();
            drop(lease);
            assert!(matches!(
                budget.request_restart(),
                Err(RestartError::Busy(_))
            ));
        }
    }
}

#[cfg(not(all(target_os = "linux", feature = "os-resources")))]
impl RestartBudget {
    /// The restart budget currently requires Linux process identity.
    pub fn open(_data_root: &Path) -> Result<Self, RestartError> {
        Err(RestartError::Unsupported)
    }
    /// The restart budget currently requires Linux process identity.
    pub fn state(&self) -> Result<RestartState, RestartError> {
        Err(RestartError::Unsupported)
    }
    /// The restart budget currently requires Linux process identity.
    pub fn request_restart(&self) -> Result<RestartState, RestartError> {
        Err(RestartError::Unsupported)
    }
    /// The restart budget currently requires Linux process identity.
    pub fn register_current_process(&self) -> Result<RestartLease, RestartError> {
        Err(RestartError::Unsupported)
    }
}
