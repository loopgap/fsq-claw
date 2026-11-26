//! Claw Sandbox — Shell-based command isolation
//!
//! # Implementation Status
//!
//! **Current**: Process-level sandbox via temp-file + platform shell.
//! The `Sandbox::execute()` method writes code to a temporary `.sh` (Unix)
//! or `.bat` (Windows) file and runs it through the platform shell.
//!
//! **Enforced limits**:
//! - **Time limit** (`SandboxConfig::time_limit`): enforced via `tokio::time::timeout`.
//!   Process is force-killed on expiry; process groups on Unix and Job Objects
//!   on Windows contain the lifetime of descendants.
//! - **Output bytes** (`ResourceLimits::output_bytes`): bounded pipe reads and
//!   UTF-8-safe truncation limit returned output.
//! - **Memory** (`ResourceLimits::memory_mb`): Unix `RLIMIT_AS` bounds each
//!   process's address space; Windows Job Objects bound each assigned process
//!   and total memory in the job.
//! - **CPU time** (`ResourceLimits::cpu_secs`): Unix `RLIMIT_CPU` bounds each
//!   process's CPU time. Windows relies on the wall-clock timeout.
//!
//! **NOT enforced** (declared but dead config):
//! - `SandboxConfig::memory_limit` — command execution uses `ResourceLimits::memory_mb`.
//! - `SandboxConfig::fuel_limit` — WASM fuel metering requires a WASM runtime
//!   (e.g., Wasmtime/Wasmer), which is not currently linked.
//!
//! Unix per-process limits do not bound aggregate memory or CPU across descendants.
//!
//! # Security Posture
//!
//! This sandbox provides **process isolation**, not capability isolation.
//! The executed code has the same OS-level permissions as the host process.
//! It does NOT protect against:
//! - Filesystem access beyond the workspace
//! - Network access
//! - Privilege escalation
//! - Aggregate resource exhaustion (process count, CPU cores, disk)
//!
//! For production embedded targets, pair this sandbox with:
//! - `PolicyGate` for tool-level authorization
//! - Linux namespaces/cgroups for process containment (Phase 5+)
//! - A WASM runtime for true capability isolation (future)
//!
//! # Roadmap
//!
//! Phase 5+ may introduce a Wasmtime-based sandbox that actually enforces
//! memory and fuel limits via WASM linear memory + fuel metering.

pub mod sandbox;

pub use sandbox::*;
