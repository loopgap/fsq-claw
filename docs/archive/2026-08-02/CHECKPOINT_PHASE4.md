# CHECKPOINT — Phase 4: Sandbox, Device Bridge & Runtime Reliability

**Date**: 2026-06-14
**Status**: COMPLETE

---

## Changes Made

### 1. Honest Sandbox Documentation
**File**: `crates/claw-sandbox/src/lib.rs`

Replaced misleading "WASM sandbox" module doc with accurate description:

- **Current**: Process-level sandbox via temp-file + platform shell (.sh/.bat)
- **Enforced**: time_limit (tokio::time::timeout), output_bytes (truncate_output)
- **NOT enforced**: memory_limit, fuel_limit, memory_mb, cpu_secs (dead config)
- **Security posture**: process isolation, NOT capability isolation
- **Roadmap**: Wasmtime-based WASM sandbox as future Phase 5+ work

Also documented the `SandboxConfig::fuel_limit` and `ResourceLimits::memory_mb`
as dead config fields that require a WASM runtime to be meaningful.

---

### 2. ToolPolicyHint::Device Variant
**File**: `crates/claw-api/src/tool.rs`

Added `Device` variant to `ToolPolicyHint` enum:
```rust
Device,  // Tool writes to a device or hardware interface
```

**File**: `crates/claw-tools/src/registry.rs`

Added `evaluate_device()` method to PolicyGate:
- ReadOnly mode: always deny device writes
- Low risk: Allow
- Medium/High risk: Confirm
- Critical risk: Deny

This provides policy-level gating for hardware write operations
on embedded targets (serial, GPIO, I2C, CAN, etc.).

---

### 3. claw-device-bridge Crate (NEW)
**Path**: `crates/claw-device-bridge/`

New crate providing async device transport abstractions:

| Transport | Feature | Status |
|-----------|---------|--------|
| TCP       | (always) | Ready — length-prefixed framing |
| UDP       | (always) | Ready — datagram-based |
| Mock      | (always) | Ready — for testing |
| Serial    | `serial` | Stub (requires tokio-serial) |
| SocketCAN | `socketcan` | Stub |

**Core trait** (`Device`):
- `connect()` / `disconnect()`
- `write(msg, timeout)` / `read(timeout)`
- `write_read(msg, timeout)` — request-response pattern
- `info()` — DeviceInfo with name, transport, connected status
- All I/O is timeout-bounded and cancellation-safe

**Error types** (`DeviceError`):
- ConnectionFailed, TimedOut, WriteFailed, ReadFailed
- NotConnected, AlreadyConnected, InvalidMessage, Io

**Mock device** for testing:
- Records all sent messages
- Pre-loadable responses
- 8 unit tests covering all scenarios

**Integrated into workspace**:
- Added to workspace members
- `device-bridge` feature flag
- Included in `linux-embedded` feature set

---

### 4. Watchdog — Graceful Shutdown Coordinator (NEW)
**File**: `crates/claw-runtime/src/watchdog.rs`

New module tying together HeartbeatManager with shutdown coordination:

**WatchdogConfig**:
- `drain_timeout` (30s) — how long to wait for task pool drain
- `poll_interval` (1s) — how often to check shutdown flag
- `register_signals` (false) — whether to hook OS signals

**Watchdog::run()** sequence:
1. Optionally register SIGTERM/SIGINT/SIGHUP (Unix) or Ctrl+C (Windows)
2. Poll shutdown flag until set
3. Stop HeartbeatManager
4. Log final health status
5. Return (caller handles task pool drain)

**Signal handler**:
- Unix: SIGTERM, SIGINT, SIGHUP via tokio::signal::unix
- Windows: Ctrl+C via tokio::signal::ctrl_c
- Same pattern as claw-platform but self-contained (no cross-crate dep)

**Tests**: 4 unit tests for flag management and run() completion.

---

### 5. Dependency Updates

- Added `bytes = "1"` to workspace dependencies
- Added `claw-device-bridge` as optional dependency to root crate
- Added `device-bridge` feature flag (enabled by `linux-embedded`)

---

## Test Results

| Crate | Tests | New | Status |
|-------|-------|-----|--------|
| claw-api | 28 | 0 | PASS |
| claw-platform | 11 | 0 | PASS |
| claw-tools | 227 | 0 | PASS |
| claw-sandbox | 35 | 0 | PASS |
| claw-runtime | 93 | 5 | PASS |
| claw-config | 135 | 0 | PASS |
| claw-memory | 123 | 0 | PASS |
| claw-providers | 47 | 0 | PASS |
| claw-device-bridge | 8 | 8 | PASS |
| claw (integration) | 458 | 0 | PASS |
| **TOTAL** | **~1220** | **13** | **ALL PASS** |

Clippy: 0 warnings, 0 errors

---

## Architecture After Phase 4

```
claw (root)
  ├── claw-api          — Tool trait with Device hint, required_capabilities
  ├── claw-platform     — Path, process, signal, shell, env, perm
  ├── claw-tools        — PolicyGate: Command, File, Fetch, SearchPath, Device
  ├── claw-runtime      — Watchdog, HeartbeatManager, TaskPool, ExecutionKernel
  ├── claw-device-bridge — TCP/UDP/Mock device transports (linux-embedded)
  ├── claw-sandbox      — Shell-based process isolation (honest docs)
  ├── claw-config       — Feature-gated configuration
  └── ...
```

---

## Security Posture After Phase 4

| Property | Status |
|----------|--------|
| Embedded shell access | BLOCKED (Phase 3) |
| Path traversal at PolicyGate | BLOCKED (Phase 3) |
| Device writes policy-gated | BLOCKED in ReadOnly, risk-gated otherwise |
| Sandbox honesty | DOCUMENTED (not WASM, shell executor) |
| Graceful shutdown | Watchdog + HeartbeatManager + signals |
| Device transport timeouts | ALL I/O timeout-bounded |
| Device transport cancellation | All cancellation-safe (tokio select) |

---

## Next Phase

**Phase 5: Benchmarks, CI & Anti-degradation**
- Replace TBD benchmark data with real measurements
- CI matrix: Windows/Linux/ARM64/security
- Binary size optimization (embedded-release profile)
- Feature matrix CI verification
- Documentation completeness audit
