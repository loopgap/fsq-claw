//! Read-only cgroup limits and a boot-relative clock.
//!
//! The reported limits cover ancestors visible in the caller's cgroup and
//! mount namespaces. A finite limit is evidence of an upper bound; a missing
//! controller or limit is not evidence that a deployment is protected.
//! Verification assumes cgroup membership is not delegated for modification:
//! the application does not move its threads, and cgroup writers must not be
//! able to move them while a process is running. V1 scans at most 64 threads;
//! V2 requires a domain hierarchy.

use std::path::PathBuf;

/// Failure to obtain trustworthy operating-system resource information.
#[derive(Debug, thiserror::Error)]
pub enum ResourceError {
    /// The operating system does not expose the required Linux interfaces.
    #[error("Linux resource information is unsupported on this platform")]
    Unsupported,
    /// An interface, controller, process, or ancestor cannot be inspected.
    #[error("resource information unavailable: {0}")]
    Unavailable(String),
    /// The kernel interface contained an invalid or inconsistent value.
    #[error("invalid resource information: {0}")]
    InvalidData(String),
}

/// A clock which can be compared across processes on the same boot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootClock {
    /// Kernel boot identifier.
    pub boot_id: String,
    /// Milliseconds since boot including suspend, rounded down to the wire precision.
    pub uptime_ms: u64,
}

impl BootClock {
    /// Older peers read centiseconds from `/proc/uptime` and reject future timestamps.
    pub const PRECISION_MS: u64 = 10;
}

/// Version of the hierarchy serving an individual controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CgroupVersion {
    /// A legacy cgroup v1 hierarchy.
    V1,
    /// The unified cgroup v2 hierarchy.
    V2,
}

/// The current process's location in one controller hierarchy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControllerIdentity {
    /// Hierarchy version, which may differ across controllers on hybrid hosts.
    pub version: CgroupVersion,
    /// Absolute hierarchy path reported by `/proc/self/cgroup`.
    pub cgroup_path: PathBuf,
    /// Hierarchy path exposed as the root of the selected mount.
    pub mount_root: PathBuf,
    /// Mount point as seen by this process.
    pub mount_point: PathBuf,
    /// Canonical filesystem path of the process's cgroup.
    pub canonical_path: PathBuf,
}

/// A visible memory controller ancestor, ordered from process to mount root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryAncestor {
    /// Absolute cgroup hierarchy path, not a filesystem mount path.
    pub cgroup_path: PathBuf,
    /// Numeric hard limit, or `None` when unlimited or unavailable.
    pub limit_bytes: Option<u64>,
    /// Whether the kernel provided a readable limit file at this ancestor.
    pub limit_available: bool,
    /// Cgroup v2 swap-only limit, or `None` when unlimited or unavailable.
    pub swap_limit_bytes: Option<u64>,
    /// Whether a cgroup v2 swap-only limit was readable at this ancestor.
    pub swap_limit_available: bool,
    /// Cgroup v1 combined memory-and-swap limit, if finite.
    pub memory_and_swap_limit_bytes: Option<u64>,
    /// Whether the cgroup v1 combined limit was readable at this ancestor.
    pub memory_and_swap_limit_available: bool,
    /// Cgroup v2 OOM-group setting; `None` means it was not available.
    pub oom_group: Option<bool>,
}

/// Memory events available at the selected limiting group.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryEvents {
    /// v2 low-boundary reclaim events.
    pub low: Option<u64>,
    /// v2 high-boundary reclaim events.
    pub high: Option<u64>,
    /// v2 hard-limit events.
    pub max: Option<u64>,
    /// v2 allocation OOM events.
    pub oom: Option<u64>,
    /// Processes killed by an OOM killer.
    pub oom_kill: Option<u64>,
    /// v2 group OOM kills, where the kernel exposes the counter.
    pub oom_group_kill: Option<u64>,
    /// v1 memory limit failures.
    pub fail_count: Option<u64>,
}

/// Observed memory limits and aggregate counters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryGroup {
    /// The current process's membership and mount identity.
    pub identity: ControllerIdentity,
    /// Tightest finite hard limit among visible ancestors.
    pub limit_bytes: Option<u64>,
    /// Hierarchy path providing the tightest limit, if any.
    pub limiting_group: Option<PathBuf>,
    /// Tightest visible cgroup v2 swap-only hard limit, if finite.
    pub swap_limit_bytes: Option<u64>,
    /// Hierarchy path providing the tightest v2 swap-only limit.
    pub swap_limiting_group: Option<PathBuf>,
    /// Tightest visible cgroup v1 combined memory-and-swap limit, if finite.
    /// This is not a swap-only limit and must not be treated as one.
    pub memory_and_swap_limit_bytes: Option<u64>,
    /// Hierarchy path providing the tightest v1 combined limit.
    pub memory_and_swap_limiting_group: Option<PathBuf>,
    /// Current bytes at the limiting group, or at the process group if unlimited.
    pub current_bytes: Option<u64>,
    /// Peak bytes at the same group, when the kernel exposes them.
    pub peak_bytes: Option<u64>,
    /// Events at the same group, when the kernel exposes them.
    pub events: Option<MemoryEvents>,
    /// All visible memory ancestors and their individual hard limits.
    pub ancestors: Vec<MemoryAncestor>,
}

/// A CPU bandwidth quota and its period in microseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuQuota {
    /// Permitted CPU time during each period.
    pub quota_us: u64,
    /// Duration of a quota period.
    pub period_us: u64,
}

/// A visible CPU controller ancestor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuAncestor {
    /// Absolute cgroup hierarchy path.
    pub cgroup_path: PathBuf,
    /// Bandwidth quota, or `None` when unlimited or unavailable.
    pub quota: Option<CpuQuota>,
    /// Whether the kernel provided a readable bandwidth limit.
    pub limit_available: bool,
}

/// CPU usage and throttling counters at the selected limiting group.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CpuEvents {
    /// Aggregate CPU usage in microseconds, when available.
    pub usage_usec: Option<u64>,
    /// Number of elapsed quota periods.
    pub nr_periods: Option<u64>,
    /// Number of periods in which bandwidth was throttled.
    pub nr_throttled: Option<u64>,
    /// Total throttled time in microseconds.
    pub throttled_usec: Option<u64>,
}

/// Observed CPU bandwidth limits and counters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuGroup {
    /// The current process's membership and mount identity.
    pub identity: ControllerIdentity,
    /// Tightest visible bandwidth quota, if finite.
    pub quota: Option<CpuQuota>,
    /// Hierarchy path providing the tightest bandwidth quota.
    pub limiting_group: Option<PathBuf>,
    /// Usage and throttling counters at that group, when available.
    pub events: Option<CpuEvents>,
    /// All visible CPU ancestors and their individual bandwidth quotas.
    pub ancestors: Vec<CpuAncestor>,
}

/// A visible pids controller ancestor; the kernel counts tasks, including threads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PidsAncestor {
    /// Absolute cgroup hierarchy path.
    pub cgroup_path: PathBuf,
    /// Task limit, or `None` when unlimited or unavailable.
    pub limit: Option<u64>,
    /// Whether the kernel provided a readable process limit.
    pub limit_available: bool,
}

/// Observed task-count limits and counters, including threads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PidsGroup {
    /// The current process's membership and mount identity.
    pub identity: ControllerIdentity,
    /// Tightest visible task limit, if finite.
    pub limit: Option<u64>,
    /// Hierarchy path providing the tightest task limit.
    pub limiting_group: Option<PathBuf>,
    /// Current number of tasks at that group, when available.
    pub current: Option<u64>,
    /// Number of times the task limit was hit, when available.
    pub max_events: Option<u64>,
    /// All visible pids ancestors and their individual task limits.
    pub ancestors: Vec<PidsAncestor>,
}

/// The current process and the visible controllers governing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupConstraints {
    /// PID whose membership was read.
    pub process_id: u32,
    /// Whether the process is in Linux's initial cgroup namespace, if known.
    /// A non-initial or unknown namespace can hide ancestors above its root.
    pub cgroup_namespace_is_initial: Option<bool>,
    /// Memory controller, or `None` if unavailable.
    pub memory: Option<MemoryGroup>,
    /// CPU bandwidth controller, or `None` if unavailable.
    pub cpu: Option<CpuGroup>,
    /// Task-count controller, or `None` if unavailable.
    pub pids: Option<PidsGroup>,
}

/// A controller whose hierarchy path can be compared across processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Controller {
    /// Memory controller.
    Memory,
    /// CPU bandwidth controller.
    Cpu,
    /// Task-count controller.
    Pids,
}

/// Read the boot identifier and boot-relative monotonic time.
///
/// # Errors
/// Returns an error if either Linux interface cannot be read or parsed.
pub fn read_boot_clock() -> Result<BootClock, ResourceError> {
    #[cfg(target_os = "linux")]
    {
        linux::read_boot_clock()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(ResourceError::Unsupported)
    }
}

/// Read a process's Linux start time in kernel clock ticks since boot.
///
/// This value can detect PID reuse between observations; by itself it does
/// not bind a process to an earlier socket credential.
///
/// # Errors
/// Returns an error if the PID, procfs namespace, or process cannot be read.
pub fn read_process_start_ticks(pid: u32) -> Result<u64, ResourceError> {
    #[cfg(target_os = "linux")]
    {
        linux::read_process_start_ticks(pid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        Err(ResourceError::Unsupported)
    }
}

/// Read the kernel's current estimate of available system memory in bytes.
///
/// This is a snapshot, not a reservation or a guarantee of future availability.
///
/// # Errors
/// Returns an error if `/proc/meminfo` is missing, malformed, or has no
/// `MemAvailable` entry.
pub fn read_available_memory_bytes() -> Result<u64, ResourceError> {
    #[cfg(target_os = "linux")]
    {
        linux::read_available_memory_bytes()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(ResourceError::Unsupported)
    }
}

/// Read total system swap bytes; only a measured zero proves that swap is absent.
///
/// # Errors
/// Returns an error if the kernel value is missing, malformed, or unsupported.
pub fn read_system_swap_total_bytes() -> Result<u64, ResourceError> {
    #[cfg(target_os = "linux")]
    {
        linux::read_system_swap_total_bytes()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(ResourceError::Unsupported)
    }
}

/// Read visible cgroup v1/v2 constraints for the current process.
///
/// # Errors
/// Returns an error when membership, mount identity, or a present value cannot
/// be read consistently. Missing controllers and counters remain `None`.
pub fn read_group_constraints() -> Result<GroupConstraints, ResourceError> {
    #[cfg(target_os = "linux")]
    {
        linux::read_group_constraints()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(ResourceError::Unsupported)
    }
}

/// Determine whether `pid` shares any visible finite controller or OOM group.
///
/// A `true` result does not establish that a shared limit satisfies a budget.
/// Callers must separately inspect the ancestor's limit and membership.
///
/// # Errors
/// Returns `Unavailable` when process identity or the necessary hierarchy
/// cannot be verified; callers must not treat that error as isolation.
pub fn is_same_group(pid: u32) -> Result<bool, ResourceError> {
    #[cfg(target_os = "linux")]
    {
        linux::is_same_group(pid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        Err(ResourceError::Unsupported)
    }
}

/// Check whether the current process and `pid` are both in `group` or below it.
///
/// `group` is an absolute hierarchy path from a reported controller ancestor.
/// This checks membership only; callers must also validate that group's limit.
///
/// # Errors
/// Returns an error if the hierarchy or target process cannot be verified.
pub fn shares_controller_group(
    pid: u32,
    controller: Controller,
    group: &std::path::Path,
) -> Result<bool, ResourceError> {
    #[cfg(target_os = "linux")]
    {
        linux::shares_controller_group(pid, controller, group)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (pid, controller, group);
        Err(ResourceError::Unsupported)
    }
}

/// Check membership in one reported memory ancestor and its descendants.
///
/// # Errors
/// Returns an error if memory membership or the target cannot be verified.
pub fn shares_memory_group(pid: u32, group: &std::path::Path) -> Result<bool, ResourceError> {
    shares_controller_group(pid, Controller::Memory, group)
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::collections::HashMap;
    use std::fs;
    use std::path::{Component, Path, PathBuf};

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Membership {
        version: CgroupVersion,
        controllers: Vec<String>,
        path: PathBuf,
    }

    #[derive(Debug, Clone)]
    struct Mount {
        version: CgroupVersion,
        controllers: Vec<String>,
        root: PathBuf,
        point: PathBuf,
    }

    #[derive(Debug, Clone)]
    struct Located {
        identity: ControllerIdentity,
    }

    fn required(path: &Path) -> Result<String, ResourceError> {
        fs::read_to_string(path)
            .map_err(|error| ResourceError::Unavailable(format!("{}: {error}", path.display())))
    }

    fn optional(path: &Path) -> Result<Option<String>, ResourceError> {
        match fs::read_to_string(path) {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(ResourceError::Unavailable(format!(
                "{}: {error}",
                path.display()
            ))),
        }
    }

    fn safe_hierarchy_path(value: &str) -> Result<PathBuf, ResourceError> {
        let path = PathBuf::from(value);
        if !path.is_absolute()
            || path.components().any(|part| {
                matches!(
                    part,
                    Component::ParentDir | Component::CurDir | Component::Prefix(_)
                )
            })
        {
            return Err(ResourceError::Unavailable(format!(
                "unusable cgroup path {value:?}"
            )));
        }
        Ok(path)
    }

    fn decode_mount_field(value: &str) -> Result<PathBuf, ResourceError> {
        let input = value.as_bytes();
        let mut output = Vec::with_capacity(input.len());
        let mut index = 0;
        while index < input.len() {
            if input[index] == b'\\' {
                let digits = input
                    .get(index + 1..index + 4)
                    .ok_or_else(|| ResourceError::InvalidData("short mountinfo escape".into()))?;
                if !digits.iter().all(|digit| (b'0'..=b'7').contains(digit)) {
                    return Err(ResourceError::InvalidData(
                        "invalid mountinfo escape".into(),
                    ));
                }
                let value = (u16::from(digits[0] - b'0') * 64)
                    + (u16::from(digits[1] - b'0') * 8)
                    + u16::from(digits[2] - b'0');
                let byte = u8::try_from(value).map_err(|_| {
                    ResourceError::InvalidData("mountinfo escape out of range".into())
                })?;
                if byte == 0 {
                    return Err(ResourceError::InvalidData("NUL in mountinfo path".into()));
                }
                output.push(byte);
                index += 4;
            } else {
                output.push(input[index]);
                index += 1;
            }
        }
        let decoded = String::from_utf8(output)
            .map_err(|_| ResourceError::InvalidData("non-UTF-8 mountinfo path".into()))?;
        safe_hierarchy_path(&decoded)
    }

    fn parse_memberships(text: &str) -> Result<Vec<Membership>, ResourceError> {
        let mut entries = Vec::new();
        for line in text.lines().filter(|line| !line.is_empty()) {
            let mut fields = line.splitn(3, ':');
            let hierarchy = fields
                .next()
                .ok_or_else(|| ResourceError::InvalidData("missing hierarchy id".into()))?;
            let names = fields
                .next()
                .ok_or_else(|| ResourceError::InvalidData("missing cgroup controllers".into()))?;
            let path = fields
                .next()
                .ok_or_else(|| ResourceError::InvalidData("missing cgroup path".into()))?;
            let version = if hierarchy == "0" && names.is_empty() {
                CgroupVersion::V2
            } else {
                CgroupVersion::V1
            };
            entries.push(Membership {
                version,
                controllers: names
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect(),
                path: safe_hierarchy_path(path)?,
            });
        }
        Ok(entries)
    }

    fn parse_mounts(text: &str) -> Result<Vec<Mount>, ResourceError> {
        let mut mounts = Vec::new();
        for line in text.lines() {
            let Some((left, right)) = line.split_once(" - ") else {
                continue;
            };
            let left: Vec<_> = left.split_whitespace().collect();
            let right: Vec<_> = right.split_whitespace().collect();
            if left.len() < 5 || right.len() < 3 {
                continue;
            }
            let version = match right[0] {
                "cgroup" => CgroupVersion::V1,
                "cgroup2" => CgroupVersion::V2,
                _ => continue,
            };
            mounts.push(Mount {
                version,
                controllers: right[2].split(',').map(str::to_owned).collect(),
                root: decode_mount_field(left[3])?,
                point: decode_mount_field(left[4])?,
            });
        }
        Ok(mounts)
    }

    fn controller_name(controller: Controller) -> &'static str {
        match controller {
            Controller::Memory => "memory",
            Controller::Cpu => "cpu",
            Controller::Pids => "pids",
        }
    }

    fn membership(
        entries: &[Membership],
        controller: Controller,
    ) -> Result<Option<&Membership>, ResourceError> {
        let name = controller_name(controller);
        let specific: Vec<_> = entries
            .iter()
            .filter(|entry| {
                entry.version == CgroupVersion::V1
                    && entry.controllers.iter().any(|value| value == name)
            })
            .collect();
        if specific.len() > 1 {
            return Err(ResourceError::InvalidData(format!(
                "multiple {name} hierarchies"
            )));
        }
        if let Some(value) = specific.first() {
            return Ok(Some(*value));
        }
        let unified: Vec<_> = entries
            .iter()
            .filter(|entry| entry.version == CgroupVersion::V2)
            .collect();
        if unified.len() > 1 {
            return Err(ResourceError::InvalidData(
                "multiple unified hierarchies".into(),
            ));
        }
        Ok(unified.first().copied())
    }

    fn locate(
        entries: &[Membership],
        mounts: &[Mount],
        controller: Controller,
    ) -> Result<Option<Located>, ResourceError> {
        let Some(member) = membership(entries, controller)? else {
            return Ok(None);
        };
        let name = controller_name(controller);
        let mut candidates: Vec<_> = mounts
            .iter()
            .filter(|mount| {
                mount.version == member.version
                    && (mount.version == CgroupVersion::V2
                        || mount.controllers.iter().any(|value| value == name))
                    && member.path.starts_with(&mount.root)
            })
            .collect();
        candidates.sort_by_key(|mount| mount.root.components().count());
        for mount in candidates {
            let relative = member
                .path
                .strip_prefix(&mount.root)
                .map_err(|_| ResourceError::InvalidData("cgroup mount prefix mismatch".into()))?;
            let canonical_mount = match fs::canonicalize(&mount.point) {
                Ok(path) => path,
                Err(_) => continue,
            };
            let canonical_path = match fs::canonicalize(mount.point.join(relative)) {
                Ok(path) => path,
                Err(_) => continue,
            };
            if !canonical_path.starts_with(&canonical_mount) {
                return Err(ResourceError::Unavailable(
                    "cgroup path escapes its mount".into(),
                ));
            }
            return Ok(Some(Located {
                identity: ControllerIdentity {
                    version: member.version,
                    cgroup_path: member.path.clone(),
                    mount_root: mount.root.clone(),
                    mount_point: canonical_mount,
                    canonical_path,
                },
            }));
        }
        Err(ResourceError::Unavailable(format!(
            "no visible mount for {name} cgroup {}",
            member.path.display()
        )))
    }

    fn ancestors(located: &Located) -> Result<Vec<(PathBuf, PathBuf)>, ResourceError> {
        let mut result = Vec::new();
        let mut path = located.identity.canonical_path.clone();
        loop {
            let relative = path
                .strip_prefix(&located.identity.mount_point)
                .map_err(|_| ResourceError::Unavailable("cgroup ancestor outside mount".into()))?;
            result.push((located.identity.mount_root.join(relative), path.clone()));
            if path == located.identity.mount_point {
                break;
            }
            if !path.pop() {
                return Err(ResourceError::Unavailable(
                    "cgroup ancestor traversal failed".into(),
                ));
            }
        }
        Ok(result)
    }

    // A domain hierarchy keeps every thread in a process in the same cgroup.
    // A threaded subtree needs per-thread inspection and cannot prove this here.
    fn require_v2_domain(
        located: &Located,
        initial_namespace: Option<bool>,
    ) -> Result<(), ResourceError> {
        if located.identity.version != CgroupVersion::V2 {
            return Ok(());
        }
        for (group, path) in ancestors(located)? {
            match optional(&path.join("cgroup.type"))? {
                Some(value) if value.trim() == "domain" => {}
                None if group == Path::new("/") && initial_namespace == Some(true) => {}
                _ => {
                    return Err(ResourceError::Unavailable(format!(
                        "cgroup {} is not a verified domain",
                        group.display()
                    )));
                }
            }
        }
        Ok(())
    }

    fn number(value: &str, name: &str) -> Result<u64, ResourceError> {
        value
            .trim()
            .parse()
            .map_err(|_| ResourceError::InvalidData(format!("invalid {name}: {value:?}")))
    }

    fn optional_number(path: &Path) -> Result<Option<u64>, ResourceError> {
        optional(path)?
            .map(|value| number(&value, &path.display().to_string()))
            .transpose()
    }

    fn limit(path: &Path, v1_memory: bool) -> Result<(Option<u64>, bool), ResourceError> {
        let Some(value) = optional(path)? else {
            return Ok((None, false));
        };
        let value = value.trim();
        if value == "max" || (v1_memory && value == "-1") {
            return Ok((None, true));
        }
        let parsed = number(value, &path.display().to_string())?;
        if v1_memory && parsed >= 0x7fff_ffff_ffff_f000 {
            return Ok((None, true));
        }
        Ok((Some(parsed), true))
    }

    fn key_values(path: &Path) -> Result<Option<HashMap<String, u64>>, ResourceError> {
        let Some(text) = optional(path)? else {
            return Ok(None);
        };
        let mut values = HashMap::new();
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let key = parts.next().ok_or_else(|| {
                ResourceError::InvalidData(format!("empty record in {}", path.display()))
            })?;
            let value = parts.next().ok_or_else(|| {
                ResourceError::InvalidData(format!("missing value in {}", path.display()))
            })?;
            if parts.next().is_some()
                || values.insert(key.to_owned(), number(value, key)?).is_some()
            {
                return Err(ResourceError::InvalidData(format!(
                    "invalid record in {}",
                    path.display()
                )));
            }
        }
        Ok(Some(values))
    }

    fn read_memory(located: Located) -> Result<Option<MemoryGroup>, ResourceError> {
        let dirs = ancestors(&located)?;
        let mut entries = Vec::new();
        let mut best: Option<(u64, PathBuf, PathBuf)> = None;
        let mut best_swap: Option<(u64, PathBuf)> = None;
        let mut best_combined: Option<(u64, PathBuf)> = None;
        for (name, path) in &dirs {
            if located.identity.version == CgroupVersion::V1 {
                match optional_number(&path.join("memory.use_hierarchy"))? {
                    Some(1) => {}
                    Some(0) | None => {
                        return Err(ResourceError::Unavailable(format!(
                            "hierarchical memory accounting unavailable at {}",
                            name.display()
                        )));
                    }
                    Some(_) => {
                        return Err(ResourceError::InvalidData(format!(
                            "invalid memory.use_hierarchy at {}",
                            name.display()
                        )));
                    }
                }
            }
            let filename = if located.identity.version == CgroupVersion::V2 {
                "memory.max"
            } else {
                "memory.limit_in_bytes"
            };
            let (value, available) = limit(
                &path.join(filename),
                located.identity.version == CgroupVersion::V1,
            )?;
            if let Some(value) = value
                && best.as_ref().is_none_or(|(old, _, _)| value <= *old)
            {
                best = Some((value, name.clone(), path.clone()));
            }
            let (swap, swap_available, combined, combined_available) = if located.identity.version
                == CgroupVersion::V2
            {
                let (swap, available) = limit(&path.join("memory.swap.max"), false)?;
                (swap, available, None, false)
            } else {
                let (combined, available) = limit(&path.join("memory.memsw.limit_in_bytes"), true)?;
                (None, false, combined, available)
            };
            if let Some(value) = swap
                && best_swap.as_ref().is_none_or(|(old, _)| value <= *old)
            {
                best_swap = Some((value, name.clone()));
            }
            if let Some(value) = combined
                && best_combined.as_ref().is_none_or(|(old, _)| value <= *old)
            {
                best_combined = Some((value, name.clone()));
            }
            let oom_group = if located.identity.version == CgroupVersion::V2 {
                optional_number(&path.join("memory.oom.group"))?
                    .map(|value| match value {
                        0 => Ok(false),
                        1 => Ok(true),
                        _ => Err(ResourceError::InvalidData(
                            "invalid memory.oom.group".into(),
                        )),
                    })
                    .transpose()?
            } else {
                None
            };
            entries.push(MemoryAncestor {
                cgroup_path: name.clone(),
                limit_bytes: value,
                limit_available: available,
                swap_limit_bytes: swap,
                swap_limit_available: swap_available,
                memory_and_swap_limit_bytes: combined,
                memory_and_swap_limit_available: combined_available,
                oom_group,
            });
        }
        let metrics = best
            .as_ref()
            .map_or(&located.identity.canonical_path, |(_, _, path)| path);
        let (current_name, peak_name) = if located.identity.version == CgroupVersion::V2 {
            ("memory.current", "memory.peak")
        } else {
            ("memory.usage_in_bytes", "memory.max_usage_in_bytes")
        };
        let current_bytes = optional_number(&metrics.join(current_name))?;
        let peak_bytes = optional_number(&metrics.join(peak_name))?;
        let raw_events = key_values(&metrics.join("memory.events"))?;
        let fail_count = if located.identity.version == CgroupVersion::V1 {
            optional_number(&metrics.join("memory.failcnt"))?
        } else {
            None
        };
        let events = if raw_events.is_some() || fail_count.is_some() {
            let get = |key: &str| {
                raw_events
                    .as_ref()
                    .and_then(|values| values.get(key))
                    .copied()
            };
            Some(MemoryEvents {
                low: get("low"),
                high: get("high"),
                max: get("max"),
                oom: get("oom"),
                oom_kill: get("oom_kill"),
                oom_group_kill: get("oom_group_kill"),
                fail_count,
            })
        } else {
            None
        };
        if !entries.iter().any(|entry| entry.limit_available)
            && current_bytes.is_none()
            && peak_bytes.is_none()
            && events.is_none()
        {
            return Ok(None);
        }
        Ok(Some(MemoryGroup {
            identity: located.identity,
            limit_bytes: best.as_ref().map(|item| item.0),
            limiting_group: best.map(|item| item.1),
            swap_limit_bytes: best_swap.as_ref().map(|item| item.0),
            swap_limiting_group: best_swap.map(|item| item.1),
            memory_and_swap_limit_bytes: best_combined.as_ref().map(|item| item.0),
            memory_and_swap_limiting_group: best_combined.map(|item| item.1),
            current_bytes,
            peak_bytes,
            events,
            ancestors: entries,
        }))
    }

    fn cpu_limit(
        path: &Path,
        version: CgroupVersion,
    ) -> Result<(Option<CpuQuota>, bool), ResourceError> {
        if version == CgroupVersion::V2 {
            let Some(text) = optional(&path.join("cpu.max"))? else {
                return Ok((None, false));
            };
            let values: Vec<_> = text.split_whitespace().collect();
            if values.len() != 2 {
                return Err(ResourceError::InvalidData("invalid cpu.max".into()));
            }
            let period_us = number(values[1], "cpu.max period")?;
            if period_us == 0 {
                return Err(ResourceError::InvalidData("zero cpu.max period".into()));
            }
            if values[0] == "max" {
                return Ok((None, true));
            }
            let quota_us = number(values[0], "cpu.max quota")?;
            if quota_us == 0 {
                return Err(ResourceError::InvalidData("zero cpu.max quota".into()));
            }
            Ok((
                Some(CpuQuota {
                    quota_us,
                    period_us,
                }),
                true,
            ))
        } else {
            let Some(quota) = optional(&path.join("cpu.cfs_quota_us"))? else {
                return Ok((None, false));
            };
            let period = optional_number(&path.join("cpu.cfs_period_us"))?
                .ok_or_else(|| ResourceError::Unavailable("missing cpu.cfs_period_us".into()))?;
            if period == 0 {
                return Err(ResourceError::InvalidData("zero cpu.cfs_period_us".into()));
            }
            if quota.trim() == "-1" {
                return Ok((None, true));
            }
            let quota_us = number(&quota, "cpu.cfs_quota_us")?;
            if quota_us == 0 {
                return Err(ResourceError::InvalidData("zero cpu.cfs_quota_us".into()));
            }
            Ok((
                Some(CpuQuota {
                    quota_us,
                    period_us: period,
                }),
                true,
            ))
        }
    }

    fn read_cpu(located: Located) -> Result<Option<CpuGroup>, ResourceError> {
        let dirs = ancestors(&located)?;
        let mut entries = Vec::new();
        let mut best: Option<(CpuQuota, PathBuf, PathBuf)> = None;
        for (name, path) in &dirs {
            let (quota, available) = cpu_limit(path, located.identity.version)?;
            if let Some(quota) = quota
                && best.as_ref().is_none_or(|(old, _, _)| {
                    u128::from(quota.quota_us) * u128::from(old.period_us)
                        <= u128::from(old.quota_us) * u128::from(quota.period_us)
                })
            {
                best = Some((quota, name.clone(), path.clone()));
            }
            entries.push(CpuAncestor {
                cgroup_path: name.clone(),
                quota,
                limit_available: available,
            });
        }
        let metrics = best
            .as_ref()
            .map_or(&located.identity.canonical_path, |(_, _, path)| path);
        let stats = key_values(&metrics.join("cpu.stat"))?;
        let v1_usage = if located.identity.version == CgroupVersion::V1 {
            optional_number(&metrics.join("cpuacct.usage"))?.map(|value| value / 1000)
        } else {
            None
        };
        let events = if stats.is_some() || v1_usage.is_some() {
            let get = |key: &str| stats.as_ref().and_then(|values| values.get(key)).copied();
            Some(CpuEvents {
                usage_usec: get("usage_usec").or(v1_usage),
                nr_periods: get("nr_periods"),
                nr_throttled: get("nr_throttled"),
                throttled_usec: get("throttled_usec")
                    .or_else(|| get("throttled_time").map(|value| value / 1000)),
            })
        } else {
            None
        };
        if !entries.iter().any(|entry| entry.limit_available) && events.is_none() {
            return Ok(None);
        }
        Ok(Some(CpuGroup {
            identity: located.identity,
            quota: best.as_ref().map(|item| item.0),
            limiting_group: best.map(|item| item.1),
            events,
            ancestors: entries,
        }))
    }

    fn read_pids(located: Located) -> Result<Option<PidsGroup>, ResourceError> {
        let dirs = ancestors(&located)?;
        let mut entries = Vec::new();
        let mut best: Option<(u64, PathBuf, PathBuf)> = None;
        for (name, path) in &dirs {
            let (value, available) = limit(&path.join("pids.max"), false)?;
            if let Some(value) = value
                && best.as_ref().is_none_or(|(old, _, _)| value <= *old)
            {
                best = Some((value, name.clone(), path.clone()));
            }
            entries.push(PidsAncestor {
                cgroup_path: name.clone(),
                limit: value,
                limit_available: available,
            });
        }
        let metrics = best
            .as_ref()
            .map_or(&located.identity.canonical_path, |(_, _, path)| path);
        let current = optional_number(&metrics.join("pids.current"))?;
        let max_events =
            key_values(&metrics.join("pids.events"))?.and_then(|events| events.get("max").copied());
        if !entries.iter().any(|entry| entry.limit_available)
            && current.is_none()
            && max_events.is_none()
        {
            return Ok(None);
        }
        Ok(Some(PidsGroup {
            identity: located.identity,
            limit: best.as_ref().map(|item| item.0),
            limiting_group: best.map(|item| item.1),
            current,
            max_events,
            ancestors: entries,
        }))
    }

    fn boot_millis(stamp: rustix::time::Timespec) -> Result<u64, ResourceError> {
        if !(0..1_000_000_000).contains(&stamp.tv_nsec) {
            return Err(ResourceError::InvalidData(
                "invalid boot nanoseconds".into(),
            ));
        }
        let millis = std::time::Duration::try_from(stamp)
            .and_then(|elapsed| u64::try_from(elapsed.as_millis()))
            .map_err(|_| ResourceError::InvalidData("boot time out of range".into()))?;
        Ok(millis - millis % BootClock::PRECISION_MS)
    }

    fn parse_boot_id(text: &str) -> Result<String, ResourceError> {
        let id = text.trim();
        if id.len() != 36
            || !id.bytes().enumerate().all(|(index, byte)| {
                if matches!(index, 8 | 13 | 18 | 23) {
                    byte == b'-'
                } else {
                    byte.is_ascii_hexdigit()
                }
            })
        {
            return Err(ResourceError::InvalidData("invalid boot id".into()));
        }
        Ok(id.to_ascii_lowercase())
    }

    pub(super) fn read_boot_clock() -> Result<BootClock, ResourceError> {
        use rustix::time::{DynamicClockId, clock_gettime_dynamic};

        let boot_id = parse_boot_id(&required(Path::new("/proc/sys/kernel/random/boot_id"))?)?;
        let stamp = clock_gettime_dynamic(DynamicClockId::Boottime)
            .map_err(|error| ResourceError::Unavailable(format!("CLOCK_BOOTTIME: {error}")))?;
        let uptime_ms = boot_millis(stamp)?;
        Ok(BootClock { boot_id, uptime_ms })
    }

    fn parse_meminfo_bytes(text: &str, key: &str) -> Result<u64, ResourceError> {
        let mut found = None;
        let prefix = format!("{key}:");
        for line in text.lines() {
            let Some(value) = line.strip_prefix(prefix.as_str()) else {
                continue;
            };
            if found.is_some() {
                return Err(ResourceError::InvalidData(format!("duplicate {key}")));
            }
            let fields: Vec<_> = value.split_whitespace().collect();
            if fields.len() != 2 || fields[1] != "kB" {
                return Err(ResourceError::InvalidData(format!("invalid {key} unit")));
            }
            found = Some(
                number(fields[0], key)?
                    .checked_mul(1024)
                    .ok_or_else(|| ResourceError::InvalidData(format!("{key} overflow")))?,
            );
        }
        found.ok_or_else(|| ResourceError::Unavailable(format!("{key} is absent")))
    }

    fn parse_available_memory(text: &str) -> Result<u64, ResourceError> {
        parse_meminfo_bytes(text, "MemAvailable")
    }

    pub(super) fn read_available_memory_bytes() -> Result<u64, ResourceError> {
        parse_available_memory(&required(Path::new("/proc/meminfo"))?)
    }

    pub(super) fn read_system_swap_total_bytes() -> Result<u64, ResourceError> {
        parse_meminfo_bytes(&required(Path::new("/proc/meminfo"))?, "SwapTotal")
    }

    fn read_constraints_with_namespace(
        cgroup: &Path,
        mountinfo: &Path,
        initial_namespace: Option<bool>,
    ) -> Result<GroupConstraints, ResourceError> {
        let before = required(cgroup)?;
        let entries = parse_memberships(&before)?;
        let mounts_before = required(mountinfo)?;
        let mounts = parse_mounts(&mounts_before)?;
        let memory = locate(&entries, &mounts, Controller::Memory)?;
        let cpu = locate(&entries, &mounts, Controller::Cpu)?;
        let pids = locate(&entries, &mounts, Controller::Pids)?;
        for located in [&memory, &cpu, &pids].into_iter().flatten() {
            require_v2_domain(located, initial_namespace)?;
        }
        let memory = memory.map(read_memory).transpose()?.flatten();
        let cpu = cpu.map(read_cpu).transpose()?.flatten();
        let pids = pids.map(read_pids).transpose()?.flatten();
        if required(cgroup)? != before || required(mountinfo)? != mounts_before {
            return Err(ResourceError::Unavailable(
                "cgroup membership or mount table changed during inspection".into(),
            ));
        }
        Ok(GroupConstraints {
            process_id: std::process::id(),
            cgroup_namespace_is_initial: initial_namespace,
            memory,
            cpu,
            pids,
        })
    }

    #[cfg(test)]
    fn read_constraints_from(
        cgroup: &Path,
        mountinfo: &Path,
    ) -> Result<GroupConstraints, ResourceError> {
        read_constraints_with_namespace(cgroup, mountinfo, Some(true))
    }

    pub(super) fn read_group_constraints() -> Result<GroupConstraints, ResourceError> {
        // Linux assigns PROC_CGROUP_INIT_INO (0xeffffffb) to the initial
        // cgroup namespace. Any unrecognised or unreadable link stays unknown.
        let initial_namespace = fs::read_link("/proc/self/ns/cgroup")
            .ok()
            .and_then(|link| {
                link.to_str().and_then(|value| {
                    value
                        .strip_prefix("cgroup:[")?
                        .strip_suffix(']')?
                        .parse::<u64>()
                        .ok()
                })
            })
            .map(|inode| inode == 0xefff_fffb);
        let before = snapshot_if_v1(Path::new("/proc/self/task"))?;
        let groups = read_constraints_with_namespace(
            Path::new("/proc/self/cgroup"),
            Path::new("/proc/self/mountinfo"),
            initial_namespace,
        )?;
        if has_v1(&groups) {
            let before = before.ok_or_else(|| {
                ResourceError::Unavailable("v1 thread membership unavailable".into())
            })?;
            verify_own_v1_threads(&groups, &before)?;
            if before != snapshot_threads(Path::new("/proc/self/task"))? {
                return Err(ResourceError::Unavailable(
                    "thread membership changed during inspection".into(),
                ));
            }
        }
        Ok(groups)
    }

    fn process_start_time(text: &str) -> Result<u64, ResourceError> {
        let (_, rest) = text
            .rsplit_once(") ")
            .ok_or_else(|| ResourceError::InvalidData("invalid /proc/pid/stat".into()))?;
        let start = rest
            .split_whitespace()
            .nth(19)
            .ok_or_else(|| ResourceError::InvalidData("missing process start time".into()))?;
        number(start, "process start time")
    }

    pub(super) fn read_process_start_ticks(pid: u32) -> Result<u64, ResourceError> {
        if pid == 0 {
            return Err(ResourceError::InvalidData("PID must be nonzero".into()));
        }
        let own = required(Path::new("/proc/self/stat"))?;
        let own_pid = own
            .split_whitespace()
            .next()
            .ok_or_else(|| ResourceError::InvalidData("missing /proc/self/stat PID".into()))?;
        if number(own_pid, "/proc/self/stat PID")? != u64::from(std::process::id()) {
            return Err(ResourceError::Unavailable(
                "procfs and process PID namespaces do not agree".into(),
            ));
        }
        let target = required(&PathBuf::from(format!("/proc/{pid}/stat")))?;
        let target_pid = target
            .split_whitespace()
            .next()
            .ok_or_else(|| ResourceError::InvalidData("missing process stat PID".into()))?;
        if number(target_pid, "process stat PID")? != u64::from(pid) {
            return Err(ResourceError::Unavailable(
                "process stat PID does not match requested PID".into(),
            ));
        }
        process_start_time(&target)
    }

    #[derive(Debug, PartialEq, Eq)]
    struct ThreadSample {
        tid: u32,
        start_time: u64,
        memberships: Vec<Membership>,
    }

    fn snapshot_threads(task_dir: &Path) -> Result<Vec<ThreadSample>, ResourceError> {
        let entries = fs::read_dir(task_dir).map_err(|error| {
            ResourceError::Unavailable(format!("{}: {error}", task_dir.display()))
        })?;
        let mut tids = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| ResourceError::Unavailable(error.to_string()))?;
            let tid = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
                .filter(|tid| *tid != 0)
                .ok_or_else(|| ResourceError::Unavailable("invalid task entry".into()))?;
            tids.push(tid);
            if tids.len() > 64 {
                return Err(ResourceError::Unavailable(
                    "more than 64 threads cannot be verified".into(),
                ));
            }
        }
        if tids.is_empty() {
            return Err(ResourceError::Unavailable(
                "process has no visible threads".into(),
            ));
        }
        tids.sort_unstable();
        tids.into_iter()
            .map(|tid| {
                let thread = task_dir.join(tid.to_string());
                Ok(ThreadSample {
                    tid,
                    start_time: process_start_time(&required(&thread.join("stat"))?)?,
                    memberships: parse_memberships(&required(&thread.join("cgroup"))?)?,
                })
            })
            .collect()
    }

    fn snapshot_if_v1(task_dir: &Path) -> Result<Option<Vec<ThreadSample>>, ResourceError> {
        let entries = parse_memberships(&required(Path::new("/proc/self/cgroup"))?)?;
        if entries.iter().any(|entry| {
            entry.version == CgroupVersion::V1
                && entry
                    .controllers
                    .iter()
                    .any(|name| matches!(name.as_str(), "memory" | "cpu" | "pids"))
        }) {
            snapshot_threads(task_dir).map(Some)
        } else {
            Ok(None)
        }
    }

    fn has_v1(groups: &GroupConstraints) -> bool {
        groups
            .memory
            .as_ref()
            .is_some_and(|x| x.identity.version == CgroupVersion::V1)
            || groups
                .cpu
                .as_ref()
                .is_some_and(|x| x.identity.version == CgroupVersion::V1)
            || groups
                .pids
                .as_ref()
                .is_some_and(|x| x.identity.version == CgroupVersion::V1)
    }

    fn threads_within(
        threads: &[ThreadSample],
        controller: Controller,
        group: &Path,
    ) -> Result<(), ResourceError> {
        for thread in threads {
            let member = membership(&thread.memberships, controller)?.ok_or_else(|| {
                ResourceError::Unavailable(format!("thread {} lacks controller", thread.tid))
            })?;
            if member.version != CgroupVersion::V1 || !member.path.starts_with(group) {
                return Err(ResourceError::Unavailable(format!(
                    "thread {} is outside cgroup {}",
                    thread.tid,
                    group.display()
                )));
            }
        }
        Ok(())
    }

    fn verify_own_v1_threads(
        groups: &GroupConstraints,
        threads: &[ThreadSample],
    ) -> Result<(), ResourceError> {
        if let Some(memory) = groups
            .memory
            .as_ref()
            .filter(|g| g.identity.version == CgroupVersion::V1)
        {
            for ancestor in &memory.ancestors {
                if ancestor.limit_bytes.is_some()
                    || ancestor.swap_limit_bytes.is_some()
                    || ancestor.memory_and_swap_limit_bytes.is_some()
                    || ancestor.oom_group == Some(true)
                {
                    threads_within(threads, Controller::Memory, &ancestor.cgroup_path)?;
                }
            }
        }
        if let Some(cpu) = groups
            .cpu
            .as_ref()
            .filter(|g| g.identity.version == CgroupVersion::V1)
        {
            for ancestor in &cpu.ancestors {
                if ancestor.quota.is_some() {
                    threads_within(threads, Controller::Cpu, &ancestor.cgroup_path)?;
                }
            }
        }
        if let Some(pids) = groups
            .pids
            .as_ref()
            .filter(|g| g.identity.version == CgroupVersion::V1)
        {
            for ancestor in &pids.ancestors {
                if ancestor.limit.is_some() {
                    threads_within(threads, Controller::Pids, &ancestor.cgroup_path)?;
                }
            }
        }
        Ok(())
    }

    struct Peer {
        groups: GroupConstraints,
        target: Vec<Membership>,
        own_threads: Option<Vec<ThreadSample>>,
        target_threads: Option<Vec<ThreadSample>>,
    }

    fn peer(pid: u32) -> Result<Peer, ResourceError> {
        if pid == 0 {
            return Err(ResourceError::InvalidData("PID must be nonzero".into()));
        }
        let own_stat = required(Path::new("/proc/self/stat"))?;
        let proc_pid = own_stat
            .split_whitespace()
            .next()
            .ok_or_else(|| ResourceError::InvalidData("missing /proc/self/stat PID".into()))?;
        if number(proc_pid, "/proc/self/stat PID")? != u64::from(std::process::id()) {
            return Err(ResourceError::Unavailable(
                "procfs and process PID namespaces do not agree".into(),
            ));
        }
        let self_path = Path::new("/proc/self/cgroup");
        let target_cgroup = PathBuf::from(format!("/proc/{pid}/cgroup"));
        let target_stat = PathBuf::from(format!("/proc/{pid}/stat"));
        let target_task = PathBuf::from(format!("/proc/{pid}/task"));
        let self_before = required(self_path)?;
        let target_start = process_start_time(&required(&target_stat)?)?;
        let target_before = required(&target_cgroup)?;
        let own_threads = snapshot_if_v1(Path::new("/proc/self/task"))?;
        let target_threads = if own_threads.is_some() {
            Some(snapshot_threads(&target_task)?)
        } else {
            None
        };
        let constraints = read_group_constraints()?;
        let target_after = required(&target_cgroup)?;
        let target_start_after = process_start_time(&required(&target_stat)?)?;
        let self_after = required(self_path)?;
        if self_before != self_after
            || target_before != target_after
            || target_start != target_start_after
            || (has_v1(&constraints) && own_threads.is_none())
            || own_threads.as_ref().is_some_and(|before| {
                snapshot_threads(Path::new("/proc/self/task"))
                    .map_or(true, |after| after != *before)
            })
            || target_threads.as_ref().is_some_and(|before| {
                snapshot_threads(&target_task).map_or(true, |after| after != *before)
            })
        {
            return Err(ResourceError::Unavailable(
                "process or cgroup membership changed during inspection".into(),
            ));
        }
        Ok(Peer {
            groups: constraints,
            target: parse_memberships(&target_before)?,
            own_threads,
            target_threads,
        })
    }

    fn target_path<'a>(
        entries: &'a [Membership],
        controller: Controller,
        identity: &ControllerIdentity,
        initial_namespace: Option<bool>,
    ) -> Result<&'a Path, ResourceError> {
        let target = membership(entries, controller)?.ok_or_else(|| {
            ResourceError::Unavailable(format!(
                "target {} controller unavailable",
                controller_name(controller)
            ))
        })?;
        if target.version != identity.version || !target.path.starts_with(&identity.mount_root) {
            return Err(ResourceError::Unavailable(format!(
                "target {} hierarchy is not fully visible",
                controller_name(controller)
            )));
        }
        if target.version == CgroupVersion::V2 {
            let relative = target
                .path
                .strip_prefix(&identity.mount_root)
                .map_err(|_| ResourceError::Unavailable("target cgroup is outside mount".into()))?;
            let canonical_path =
                fs::canonicalize(identity.mount_point.join(relative)).map_err(|error| {
                    ResourceError::Unavailable(format!(
                        "target cgroup cannot be inspected: {error}"
                    ))
                })?;
            if !canonical_path.starts_with(&identity.mount_point) {
                return Err(ResourceError::Unavailable(
                    "target cgroup escapes mount".into(),
                ));
            }
            let mut target_identity = identity.clone();
            target_identity.cgroup_path = target.path.clone();
            target_identity.canonical_path = canonical_path;
            require_v2_domain(
                &Located {
                    identity: target_identity,
                },
                initial_namespace,
            )?;
        }
        Ok(&target.path)
    }

    fn compare_constraints(
        groups: &GroupConstraints,
        target: &[Membership],
    ) -> Result<bool, ResourceError> {
        let memory = groups
            .memory
            .as_ref()
            .ok_or_else(|| ResourceError::Unavailable("memory controller unavailable".into()))?;
        let cpu = groups
            .cpu
            .as_ref()
            .ok_or_else(|| ResourceError::Unavailable("CPU controller unavailable".into()))?;
        let pids = groups
            .pids
            .as_ref()
            .ok_or_else(|| ResourceError::Unavailable("pids controller unavailable".into()))?;
        let memory_target = target_path(
            target,
            Controller::Memory,
            &memory.identity,
            groups.cgroup_namespace_is_initial,
        )?;
        let cpu_target = target_path(
            target,
            Controller::Cpu,
            &cpu.identity,
            groups.cgroup_namespace_is_initial,
        )?;
        let pids_target = target_path(
            target,
            Controller::Pids,
            &pids.identity,
            groups.cgroup_namespace_is_initial,
        )?;
        if memory_target == memory.identity.cgroup_path.as_path()
            || cpu_target == cpu.identity.cgroup_path.as_path()
            || pids_target == pids.identity.cgroup_path.as_path()
        {
            return Ok(true);
        }
        let mut unknown = false;
        for ancestor in &memory.ancestors {
            if memory_target.starts_with(&ancestor.cgroup_path) {
                if ancestor.limit_bytes.is_some()
                    || ancestor.swap_limit_bytes.is_some()
                    || ancestor.memory_and_swap_limit_bytes.is_some()
                    || ancestor.oom_group == Some(true)
                {
                    return Ok(true);
                }
                if memory.identity.version == CgroupVersion::V1
                    || (ancestor.cgroup_path != Path::new("/")
                        && (!ancestor.limit_available
                            || !ancestor.swap_limit_available
                            || ancestor.oom_group.is_none()))
                {
                    unknown = true;
                }
            }
        }
        for ancestor in &cpu.ancestors {
            if cpu_target.starts_with(&ancestor.cgroup_path) {
                if ancestor.quota.is_some() {
                    return Ok(true);
                }
                if ancestor.cgroup_path != Path::new("/") && !ancestor.limit_available {
                    unknown = true;
                }
            }
        }
        for ancestor in &pids.ancestors {
            if pids_target.starts_with(&ancestor.cgroup_path) {
                if ancestor.limit.is_some() {
                    return Ok(true);
                }
                if ancestor.cgroup_path != Path::new("/") && !ancestor.limit_available {
                    unknown = true;
                }
            }
        }
        if unknown {
            Err(ResourceError::Unavailable(
                "shared ancestor constraints cannot be established".into(),
            ))
        } else {
            Ok(false)
        }
    }

    pub(super) fn is_same_group(pid: u32) -> Result<bool, ResourceError> {
        let peer = peer(pid)?;
        if let Some(threads) = &peer.target_threads {
            for thread in threads {
                if compare_constraints(&peer.groups, &thread.memberships)? {
                    return Ok(true);
                }
            }
        } else if compare_constraints(&peer.groups, &peer.target)? {
            return Ok(true);
        }
        require_complete_visibility(&peer.groups)?;
        Ok(false)
    }

    fn require_complete_visibility(groups: &GroupConstraints) -> Result<(), ResourceError> {
        let mounts_are_complete = groups
            .memory
            .as_ref()
            .is_some_and(|group| group.identity.mount_root == Path::new("/"))
            && groups
                .cpu
                .as_ref()
                .is_some_and(|group| group.identity.mount_root == Path::new("/"))
            && groups
                .pids
                .as_ref()
                .is_some_and(|group| group.identity.mount_root == Path::new("/"));
        if groups.cgroup_namespace_is_initial != Some(true) || !mounts_are_complete {
            return Err(ResourceError::Unavailable(
                "cgroup namespace or mounts hide possible common ancestors".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn shares_controller_group(
        pid: u32,
        controller: Controller,
        group: &Path,
    ) -> Result<bool, ResourceError> {
        let peer = peer(pid)?;
        let shared = shares_controller_group_from(&peer.groups, &peer.target, controller, group)?;
        let version = membership(&peer.target, controller)?.map(|entry| entry.version);
        if version == Some(CgroupVersion::V1) {
            threads_within(
                peer.own_threads.as_deref().ok_or_else(|| {
                    ResourceError::Unavailable("own thread membership unavailable".into())
                })?,
                controller,
                group,
            )?;
        }
        if version == Some(CgroupVersion::V1) && shared {
            threads_within(
                peer.target_threads.as_deref().ok_or_else(|| {
                    ResourceError::Unavailable("target thread membership unavailable".into())
                })?,
                controller,
                group,
            )?;
        } else if version == Some(CgroupVersion::V1) {
            // Returning false must also account for every target thread.
            for thread in peer.target_threads.as_deref().ok_or_else(|| {
                ResourceError::Unavailable("target thread membership unavailable".into())
            })? {
                if shares_controller_group_from(
                    &peer.groups,
                    &thread.memberships,
                    controller,
                    group,
                )? {
                    return Err(ResourceError::Unavailable(
                        "target threads have different cgroups".into(),
                    ));
                }
            }
        }
        Ok(shared)
    }

    fn shares_controller_group_from(
        groups: &GroupConstraints,
        target: &[Membership],
        controller: Controller,
        group: &Path,
    ) -> Result<bool, ResourceError> {
        let raw = group
            .to_str()
            .ok_or_else(|| ResourceError::InvalidData("non-UTF-8 group path".into()))?;
        let group = safe_hierarchy_path(raw)?;
        let (identity, visible) = match controller {
            Controller::Memory => {
                let value = groups.memory.as_ref().ok_or_else(|| {
                    ResourceError::Unavailable("memory controller unavailable".into())
                })?;
                (
                    &value.identity,
                    value
                        .ancestors
                        .iter()
                        .any(|entry| entry.cgroup_path == group),
                )
            }
            Controller::Cpu => {
                let value = groups.cpu.as_ref().ok_or_else(|| {
                    ResourceError::Unavailable("CPU controller unavailable".into())
                })?;
                (
                    &value.identity,
                    value
                        .ancestors
                        .iter()
                        .any(|entry| entry.cgroup_path == group),
                )
            }
            Controller::Pids => {
                let value = groups.pids.as_ref().ok_or_else(|| {
                    ResourceError::Unavailable("pids controller unavailable".into())
                })?;
                (
                    &value.identity,
                    value
                        .ancestors
                        .iter()
                        .any(|entry| entry.cgroup_path == group),
                )
            }
        };
        if !visible {
            return Err(ResourceError::Unavailable(
                "requested group is not a visible process ancestor".into(),
            ));
        }
        let target = target_path(
            target,
            controller,
            identity,
            groups.cgroup_namespace_is_initial,
        )?;
        Ok(target.starts_with(&group))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn write(dir: &Path, name: &str, value: &str) {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join(name), value).unwrap();
        }

        #[test]
        fn boot_clock_parses_without_float_or_rounding_up() {
            let millis = |tv_sec, tv_nsec| boot_millis(rustix::time::Timespec { tv_sec, tv_nsec });
            assert_eq!(millis(0, 9_999_999).unwrap(), 0);
            assert_eq!(millis(0, 999_999_999).unwrap(), 990);
            assert_eq!(millis(1, 0).unwrap(), 1_000);
            assert_eq!(millis(123, 459_999_999).unwrap(), 123_450);
            assert_eq!(millis(1, 10_000_000).unwrap(), 1_010);
            assert_eq!(millis(7, 0).unwrap(), 7_000);
            assert!(millis(-1, 0).is_err());
            assert!(millis(0, -1).is_err());
            assert!(millis(0, 1_000_000_000).is_err());
            assert!(millis(i64::MAX, 0).is_err());
            assert_eq!(
                parse_boot_id("A1234567-89AB-CDEF-0123-456789ABCDEF\n").unwrap(),
                "a1234567-89ab-cdef-0123-456789abcdef"
            );
            assert!(parse_boot_id("not-a-boot-id").is_err());
        }

        #[test]
        fn available_memory_requires_one_valid_kib_value() {
            assert_eq!(
                parse_available_memory("MemTotal: 9 kB\nMemAvailable: 7 kB\n").unwrap(),
                7168
            );
            assert!(matches!(
                parse_available_memory("MemTotal: 9 kB\n"),
                Err(ResourceError::Unavailable(_))
            ));
            assert!(parse_available_memory("MemAvailable: 7 MB\n").is_err());
            assert!(parse_available_memory("MemAvailable: 1 kB\nMemAvailable: 2 kB\n").is_err());
            assert!(parse_available_memory("MemAvailable: 18446744073709551615 kB\n").is_err());
            assert_eq!(
                parse_meminfo_bytes("SwapTotal: 0 kB\n", "SwapTotal").unwrap(),
                0
            );
            assert!(matches!(
                parse_meminfo_bytes("MemAvailable: 7 kB\n", "SwapTotal"),
                Err(ResourceError::Unavailable(_))
            ));
        }

        #[test]
        fn mountinfo_escapes_and_process_stat_are_parsed() {
            assert_eq!(
                decode_mount_field("/sys/fs/cgroup\\040test").unwrap(),
                PathBuf::from("/sys/fs/cgroup test")
            );
            assert!(decode_mount_field("/sys/\\xyz").is_err());
            let stat = format!(
                "5 (comm with ) text) S {} 456 {}",
                ["0"; 18].join(" "),
                ["0"; 2].join(" ")
            );
            assert_eq!(process_start_time(&stat).unwrap(), 456);
            assert!(parse_memberships("0::/../../hidden\n").is_err());
        }

        #[test]
        fn process_start_ticks_are_stable_and_zero_pid_is_rejected() {
            let pid = std::process::id();
            let first = read_process_start_ticks(pid).unwrap();
            assert_eq!(read_process_start_ticks(pid).unwrap(), first);
            assert!(matches!(
                read_process_start_ticks(0),
                Err(ResourceError::InvalidData(_))
            ));
        }

        fn v2_fixture() -> (tempfile::TempDir, GroupConstraints) {
            let root = tempfile::tempdir().unwrap();
            let mount = root.path().join("cgroup");
            let group = mount.join("service");
            let leaf = group.join("host");
            for dir in [
                &mount,
                &group,
                &leaf,
                &group.join("gateway"),
                &mount.join("robotd"),
                &mount.join("outside"),
            ] {
                write(dir, "cgroup.type", "domain\n");
            }
            write(&mount, "memory.max", "max\n");
            write(&mount, "memory.swap.max", "max\n");
            write(&mount, "cpu.max", "max 100000\n");
            write(&mount, "pids.max", "max\n");
            write(&group, "memory.max", "268435456\n");
            write(&group, "memory.swap.max", "0\n");
            write(&group, "memory.oom.group", "1\n");
            write(&group, "memory.current", "12345\n");
            write(&group, "memory.peak", "23456\n");
            write(&group, "memory.events", "high 2\noom 1\noom_kill 1\n");
            write(&group, "cpu.max", "100000 100000\n");
            write(
                &group,
                "cpu.stat",
                "usage_usec 50\nnr_periods 4\nnr_throttled 2\nthrottled_usec 7\n",
            );
            write(&group, "pids.max", "64\n");
            write(&group, "pids.current", "9\n");
            write(&group, "pids.events", "max 3\n");
            write(&leaf, "memory.max", "536870912\n");
            write(&leaf, "memory.swap.max", "max\n");
            write(&leaf, "memory.oom.group", "0\n");
            write(&leaf, "cpu.max", "200000 100000\n");
            write(&leaf, "pids.max", "80\n");
            let cgroup = root.path().join("cgroup.txt");
            let mountinfo = root.path().join("mountinfo.txt");
            fs::write(&cgroup, "0::/service/host\n").unwrap();
            fs::write(
                &mountinfo,
                format!("10 9 0:1 / {} rw - cgroup2 cgroup rw\n", mount.display()),
            )
            .unwrap();
            let constraints = read_constraints_from(&cgroup, &mountinfo).unwrap();
            (root, constraints)
        }

        #[test]
        fn v2_uses_tightest_ancestor_and_aggregate_metrics() {
            let (_root, groups) = v2_fixture();
            let memory = groups.memory.unwrap();
            assert_eq!(memory.limit_bytes, Some(268_435_456));
            assert_eq!(memory.swap_limit_bytes, Some(0));
            assert_eq!(
                memory.swap_limiting_group.as_deref(),
                Some(Path::new("/service"))
            );
            assert_eq!(memory.memory_and_swap_limit_bytes, None);
            assert_eq!(
                memory.limiting_group.as_deref(),
                Some(Path::new("/service"))
            );
            assert_eq!(memory.current_bytes, Some(12_345));
            assert_eq!(memory.peak_bytes, Some(23_456));
            assert_eq!(memory.events.unwrap().oom_kill, Some(1));
            let cpu = groups.cpu.unwrap();
            assert_eq!(
                cpu.quota,
                Some(CpuQuota {
                    quota_us: 100_000,
                    period_us: 100_000
                })
            );
            assert_eq!(cpu.limiting_group.as_deref(), Some(Path::new("/service")));
            assert_eq!(cpu.events.unwrap().throttled_usec, Some(7));
            let pids = groups.pids.unwrap();
            assert_eq!(pids.limit, Some(64));
            assert_eq!(pids.current, Some(9));
            assert_eq!(pids.max_events, Some(3));
        }

        #[test]
        fn v2_compares_cpu_quotas_by_ratio_across_periods() {
            let (root, _) = v2_fixture();
            write(
                &root.path().join("cgroup/service"),
                "cpu.max",
                "90000 180000\n",
            );
            write(
                &root.path().join("cgroup/service/host"),
                "cpu.max",
                "60000 100000\n",
            );
            let groups = read_constraints_from(
                &root.path().join("cgroup.txt"),
                &root.path().join("mountinfo.txt"),
            )
            .unwrap();
            let cpu = groups.cpu.unwrap();
            assert_eq!(
                cpu.quota,
                Some(CpuQuota {
                    quota_us: 90_000,
                    period_us: 180_000
                })
            );
            assert_eq!(cpu.limiting_group.as_deref(), Some(Path::new("/service")));
        }

        #[test]
        fn shared_ancestor_is_not_confused_with_different_leaf_groups() {
            let (_root, mut groups) = v2_fixture();
            let sibling = parse_memberships("0::/service/gateway\n").unwrap();
            assert!(compare_constraints(&groups, &sibling).unwrap());
            assert!(
                shares_controller_group_from(
                    &groups,
                    &sibling,
                    Controller::Memory,
                    Path::new("/service")
                )
                .unwrap()
            );
            assert!(
                !shares_controller_group_from(
                    &groups,
                    &sibling,
                    Controller::Memory,
                    Path::new("/service/host")
                )
                .unwrap()
            );
            assert!(matches!(
                shares_controller_group_from(
                    &groups,
                    &sibling,
                    Controller::Memory,
                    Path::new("/unrelated")
                ),
                Err(ResourceError::Unavailable(_))
            ));
            let outside = parse_memberships("0::/robotd\n").unwrap();
            assert!(!compare_constraints(&groups, &outside).unwrap());
            groups.cgroup_namespace_is_initial = None;
            assert!(matches!(
                require_complete_visibility(&groups),
                Err(ResourceError::Unavailable(_))
            ));
            let mut initial_namespace = groups.clone();
            initial_namespace.cgroup_namespace_is_initial = Some(true);
            assert!(require_complete_visibility(&initial_namespace).is_ok());
            let missing = GroupConstraints {
                cpu: None,
                ..groups
            };
            assert!(matches!(
                compare_constraints(&missing, &outside),
                Err(ResourceError::Unavailable(_))
            ));
        }

        #[test]
        fn shared_outer_limit_and_oom_group_are_not_missed() {
            let (root, _) = v2_fixture();
            let mount = root.path().join("cgroup");
            let outside = parse_memberships("0::/robotd\n").unwrap();
            write(&mount, "memory.max", "1073741824\n");
            let groups = read_constraints_from(
                &root.path().join("cgroup.txt"),
                &root.path().join("mountinfo.txt"),
            )
            .unwrap();
            assert!(compare_constraints(&groups, &outside).unwrap());
            write(&mount, "memory.max", "max\n");
            write(&mount, "memory.oom.group", "1\n");
            let groups = read_constraints_from(
                &root.path().join("cgroup.txt"),
                &root.path().join("mountinfo.txt"),
            )
            .unwrap();
            assert!(compare_constraints(&groups, &outside).unwrap());
        }

        #[test]
        fn hidden_mount_ancestors_do_not_prove_isolation() {
            let (_root, mut groups) = v2_fixture();
            groups.cgroup_namespace_is_initial = Some(true);
            groups.memory.as_mut().unwrap().identity.mount_root = PathBuf::from("/hidden");
            assert!(matches!(
                require_complete_visibility(&groups),
                Err(ResourceError::Unavailable(_))
            ));
            let target = parse_memberships("0::/outside\n").unwrap();
            assert!(matches!(
                compare_constraints(&groups, &target),
                Err(ResourceError::Unavailable(_))
            ));
        }

        #[test]
        fn unavailable_shared_ancestor_does_not_prove_isolation() {
            let (root, _) = v2_fixture();
            let group = root.path().join("cgroup/service");
            for name in [
                "memory.max",
                "memory.swap.max",
                "memory.oom.group",
                "cpu.max",
                "pids.max",
            ] {
                fs::remove_file(group.join(name)).unwrap();
            }
            let groups = read_constraints_from(
                &root.path().join("cgroup.txt"),
                &root.path().join("mountinfo.txt"),
            )
            .unwrap();
            let sibling = parse_memberships("0::/service/gateway\n").unwrap();
            assert!(matches!(
                compare_constraints(&groups, &sibling),
                Err(ResourceError::Unavailable(_))
            ));
        }

        #[test]
        fn v1_tracks_independent_controllers_and_unlimited_sentinel() {
            let root = tempfile::tempdir().unwrap();
            let memory = root.path().join("memory");
            let cpu = root.path().join("cpu");
            let pids = root.path().join("pids");
            for dir in [&memory, &cpu, &pids] {
                fs::create_dir_all(dir.join("team/leaf")).unwrap();
            }
            for (dir, value) in [
                (&memory, "9223372036854771712"),
                (&memory.join("team"), "134217728"),
                (&memory.join("team/leaf"), "268435456"),
            ] {
                write(dir, "memory.limit_in_bytes", value);
                write(dir, "memory.use_hierarchy", "1");
            }
            write(&memory.join("team"), "memory.usage_in_bytes", "42");
            write(
                &memory.join("team"),
                "memory.memsw.limit_in_bytes",
                "268435456",
            );
            write(&memory.join("team"), "memory.max_usage_in_bytes", "70");
            write(&memory.join("team"), "memory.failcnt", "3");
            for (dir, quota) in [
                (&cpu, "-1"),
                (&cpu.join("team"), "50000"),
                (&cpu.join("team/leaf"), "100000"),
            ] {
                write(dir, "cpu.cfs_quota_us", quota);
                write(dir, "cpu.cfs_period_us", "100000");
            }
            write(
                &cpu.join("team"),
                "cpu.stat",
                "nr_periods 4\nnr_throttled 2\nthrottled_time 7000\n",
            );
            for (dir, limit) in [
                (&pids, "max"),
                (&pids.join("team"), "64"),
                (&pids.join("team/leaf"), "128"),
            ] {
                write(dir, "pids.max", limit);
            }
            write(&pids.join("team"), "pids.current", "8");
            let cgroup = root.path().join("cgroup.txt");
            let mountinfo = root.path().join("mountinfo.txt");
            fs::write(
                &cgroup,
                "2:memory:/team/leaf\n3:cpu,cpuacct:/team/leaf\n4:pids:/team/leaf\n",
            )
            .unwrap();
            fs::write(&mountinfo, format!("10 9 0:1 / {} rw - cgroup cgroup rw,memory\n11 9 0:2 / {} rw - cgroup cgroup rw,cpu,cpuacct\n12 9 0:3 / {} rw - cgroup cgroup rw,pids\n", memory.display(), cpu.display(), pids.display())).unwrap();
            let groups = read_constraints_from(&cgroup, &mountinfo).unwrap();
            let mem = groups.memory.unwrap();
            assert_eq!(mem.limit_bytes, Some(134_217_728));
            assert_eq!(mem.swap_limit_bytes, None);
            assert_eq!(mem.memory_and_swap_limit_bytes, Some(268_435_456));
            assert!(!mem.ancestors[0].memory_and_swap_limit_available);
            assert!(mem.ancestors[1].memory_and_swap_limit_available);
            assert_eq!(mem.peak_bytes, Some(70));
            assert_eq!(mem.events.unwrap().fail_count, Some(3));
            let cpu = groups.cpu.unwrap();
            assert_eq!(
                cpu.quota,
                Some(CpuQuota {
                    quota_us: 50_000,
                    period_us: 100_000
                })
            );
            assert_eq!(cpu.events.unwrap().throttled_usec, Some(7));
            assert_eq!(groups.pids.unwrap().limit, Some(64));
        }

        #[test]
        fn v1_without_hierarchical_accounting_is_unavailable() {
            let root = tempfile::tempdir().unwrap();
            let memory = root.path().join("memory");
            let child = memory.join("service");
            write(&memory, "memory.use_hierarchy", "0");
            write(&memory, "memory.limit_in_bytes", "134217728");
            write(&child, "memory.use_hierarchy", "0");
            write(&child, "memory.limit_in_bytes", "268435456");
            let cgroup = root.path().join("cgroup.txt");
            let mountinfo = root.path().join("mountinfo.txt");
            fs::write(&cgroup, "2:memory:/service\n").unwrap();
            fs::write(
                &mountinfo,
                format!(
                    "10 9 0:1 / {} rw - cgroup cgroup rw,memory\n",
                    memory.display()
                ),
            )
            .unwrap();
            assert!(matches!(
                read_constraints_from(&cgroup, &mountinfo),
                Err(ResourceError::Unavailable(_))
            ));
        }

        #[test]
        fn threaded_v2_and_unstable_or_escaped_v1_threads_are_unavailable() {
            let (root, groups) = v2_fixture();
            let gateway = root.path().join("cgroup/service/gateway");
            let sibling = parse_memberships("0::/service/gateway\n").unwrap();
            write(&gateway, "cgroup.type", "threaded\n");
            assert!(matches!(
                compare_constraints(&groups, &sibling),
                Err(ResourceError::Unavailable(_))
            ));
            write(&gateway, "cgroup.type", "domain\n");
            write(
                &root.path().join("cgroup/service/host"),
                "cgroup.type",
                "domain threaded\n",
            );
            assert!(matches!(
                read_constraints_from(
                    &root.path().join("cgroup.txt"),
                    &root.path().join("mountinfo.txt")
                ),
                Err(ResourceError::Unavailable(_))
            ));

            let task = root.path().join("task");
            let stat = format!("5 (worker) S {} 456 0", ["0"; 18].join(" "));
            for tid in [5, 6] {
                let dir = task.join(tid.to_string());
                write(&dir, "stat", &stat);
                write(&dir, "cgroup", "2:memory:/team/leaf\n");
            }
            let before = snapshot_threads(&task).unwrap();
            assert!(threads_within(&before, Controller::Memory, Path::new("/team")).is_ok());
            write(&task.join("6"), "cgroup", "2:memory:/other\n");
            let after = snapshot_threads(&task).unwrap();
            assert_ne!(before, after);
            assert!(matches!(
                threads_within(&after, Controller::Memory, Path::new("/team")),
                Err(ResourceError::Unavailable(_))
            ));
            for tid in 7..=69 {
                fs::create_dir_all(task.join(tid.to_string())).unwrap();
            }
            assert!(matches!(
                snapshot_threads(&task),
                Err(ResourceError::Unavailable(_))
            ));
        }
    }
}

#[cfg(all(test, not(target_os = "linux")))]
mod unsupported_tests {
    use super::*;

    #[test]
    fn unavailable_platform_does_not_fabricate_metrics() {
        assert!(matches!(read_boot_clock(), Err(ResourceError::Unsupported)));
        assert!(matches!(
            read_process_start_ticks(1),
            Err(ResourceError::Unsupported)
        ));
        assert!(matches!(
            read_available_memory_bytes(),
            Err(ResourceError::Unsupported)
        ));
        assert!(matches!(
            read_system_swap_total_bytes(),
            Err(ResourceError::Unsupported)
        ));
        assert!(matches!(
            read_group_constraints(),
            Err(ResourceError::Unsupported)
        ));
        assert!(matches!(is_same_group(1), Err(ResourceError::Unsupported)));
    }
}
