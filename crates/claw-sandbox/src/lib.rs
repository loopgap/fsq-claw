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
//!   Process is force-killed on expiry.
//! - **Output bytes** (`ResourceLimits::output_bytes`): enforced via `truncate_output()`.
//!
//! **NOT enforced** (declared but dead config):
//! - `SandboxConfig::memory_limit` — no cgroup/rlimit integration.
//! - `SandboxConfig::fuel_limit` — WASM fuel metering requires a WASM runtime
//!   (e.g., Wasmtime/Wasmer), which is not currently linked.
//! - `ResourceLimits::memory_mb` — no runtime memory monitoring.
//! - `ResourceLimits::cpu_secs` — only wall-clock timeout, no CPU-time accounting.
//!
//! # Security Posture
//!
//! This sandbox provides **process isolation**, not capability isolation.
//! The executed code has the same OS-level permissions as the host process.
//! It does NOT protect against:
//! - Filesystem access beyond the workspace
//! - Network access
//! - Privilege escalation
//! - Resource exhaustion (memory, CPU cores, disk)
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
