# CHECKPOINT — Phase 2 Complete

**Sealed:** 2026-06-14
**Phase:** 2 — Platform Boundary & Feature Layering

## What Changed

### New Crate: `claw-platform`
- **path.rs** — Cross-platform path normalization, tilde expansion, traversal detection, containment checks
- **process.rs** — `spawn_shell()` with timeout, force-kill, stdout/stderr capture
- **signal.rs** — `ShutdownFlag`, `wait_for_shutdown()` (SIGTERM/SIGINT/SIGHUP on Unix, Ctrl+C on Windows)
- **shell.rs** — `shell_executable()`, `shell_args()`, `script_extension()`, `has_shell()`
- **env.rs** — `RuntimeEnv::detect()`, WSL detection, container detection, `EnvSummary`
- **perm.rs** — `is_readable()`, `is_writable()`, `unix_mode()` (Unix real, Windows stubs)

### Feature Matrix Restructured
| Feature | Description |
|---|---|
| `win-dev` | Windows development: mock tools, no heavy deps |
| `linux-runtime` | Linux x86_64: real process, signals, cloud providers |
| `linux-embedded` | ARM64 target: device bridge, policy gate, bounded runtime |
| `pc-agent` | Full desktop agent (backward compat) |
| `embedded`/`minimal` | Aliases for `linux-embedded` |

### Workspace Cargo.toml
- Added `crates/claw-platform` to workspace members
- Added `claw-platform` as optional dependency of root `claw` package
- Added `win-dev`, `linux-runtime`, `linux-embedded` features

## Build Verification

| Command | Result |
|---|---|
| `cargo check --workspace` | ✅ PASS |
| `cargo check --no-default-features --features win-dev` | ✅ PASS |
| `cargo check --no-default-features --features linux-embedded` | ✅ PASS |
| `cargo test --workspace` | ✅ ~1013 passed, 1 pre-existing failure |

## Test Count Delta
- Before: ~981 passed
- After: ~1013 passed (+32 from claw-platform + sandbox test count normalization)

## Not Changed
- No business logic modified
- No existing crate boundaries violated
- Sandbox still fake (Phase 4)
- README metrics still TBD (Phase 5)

## Phase 3 Entry Conditions
- ✅ claw-platform provides platform abstraction
- ✅ Feature matrix enables layered builds
- ✅ No regressions
