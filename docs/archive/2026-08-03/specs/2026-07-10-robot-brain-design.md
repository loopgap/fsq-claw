# Robot Brain Implementation Plan

**Goal:** Add a safe, transport-agnostic robot interaction and control brain that the existing Claw agent can drive through the established tool-policy-execution path.

**Architecture:** `claw-device-bridge` owns the protocol-neutral control state, command validation, lease, telemetry freshness, emergency-stop latch, and JSON wire encoding. `claw-runtime` wraps it in a `RobotBrain` that uses the existing heartbeat manager for watchdog enforcement. `claw-tools` exposes a thin `robot_control` tool; it is always evaluated through `ExecutionKernel` and `PolicyGate::Device`, never executed directly from an LLM or UI.

**Tech Stack:** Rust 2024, existing Tokio, Serde JSON, `async-trait`, existing `Device`, `HeartbeatManager`, `Tool`, `PolicyGate`, and mock device.

## Invariants

- A motion command must have a live telemetry sample, a matching unexpired lease, and values within configured bounds.
- Emergency stop is immediately encoded and latched locally; no motion is permitted until an explicit reset method is added by a real controller adapter.
- A stale telemetry watchdog sends `Stop` once and reports degraded health.
- `robot_control` is a `ToolPolicyHint::Device` action; device writes are denied in read-only mode and motion still requires user confirmation.
- Raw device frames are never synthesized by the LLM. The only wire format emitted by the generic adapter is a serialized `RobotCommand`.

### Task 1: Define and test the control-domain boundary

**Files:**
- Create: `crates/claw-device-bridge/src/robot.rs`
- Modify: `crates/claw-device-bridge/src/lib.rs`

- [x] Step 1: Write failing unit tests for lease, range validation, stale telemetry, emergency-stop latching, and JSON command encoding.

```rust
#[tokio::test]
async fn motion_requires_fresh_telemetry_and_matching_lease() {
    let device = connected_mock().await;
    let controller = RobotController::new(device, RobotLimits::default());
    assert!(matches!(controller.execute("trace-a", RobotCommand::motion(1, 0, 100)).await, Err(RobotError::TelemetryStale)));
    controller.record_telemetry(RobotTelemetry::nominal());
    controller.acquire_lease("trace-a").await.unwrap();
    assert!(matches!(controller.execute("trace-b", RobotCommand::motion(1, 0, 100)).await, Err(RobotError::LeaseDenied)));
    controller.execute("trace-a", RobotCommand::motion(1, 0, 100)).await.unwrap();
}
```

- [x] Step 2: Run the focused test and confirm it fails because the module does not exist.
- [x] Step 3: Implement `RobotCommand`, `RobotTelemetry`, `RobotLimits`, `RobotController`, and `RobotError`. Use `Arc<dyn Device>` and `tokio::sync::Mutex`; serialize `RobotCommand` into `DeviceMessage::tx`.
- [x] Step 4: Run the module tests and `cargo test -p claw-device-bridge`.

### Task 2: Attach watchdog behavior to the runtime

**Files:**
- Create: `crates/claw-runtime/src/robot.rs`
- Modify: `crates/claw-runtime/src/lib.rs`
- Modify: `crates/claw-runtime/Cargo.toml`

- [x] Step 1: Write a failing `RobotBrain::check_health` test that ages telemetry, verifies `Stop` is emitted exactly once, and returns a degraded `ComponentHealth`.
- [x] Step 2: Run the focused test and confirm it fails because `RobotBrain` is unavailable.
- [x] Step 3: Implement `RobotBrain` as a thin wrapper around `RobotController`. Register its async health callback with the existing `HeartbeatManager`; do not create another scheduler or task pool.
- [x] Step 4: Run the focused test and `cargo test -p claw-runtime`.

### Task 3: Expose robot actions through the existing policy gate

**Files:**
- Create: `crates/claw-tools/src/robot.rs`
- Modify: `crates/claw-tools/src/lib.rs`
- Modify: `crates/claw-tools/Cargo.toml`

- [x] Step 1: Write failing tests proving `robot_control` declares `Device`, classifies observation/stop as low risk, lease acquisition as medium risk, motion as high risk, and rejects malformed commands before device I/O.
- [x] Step 2: Run the focused tests and confirm they fail because the tool is absent.
- [x] Step 3: Implement `RobotTool` with an injected `Arc<RobotController>`, a fixed application owner identity, strict Serde argument parsing, and JSON-only output. It must not parse or forward arbitrary raw payloads.
- [x] Step 4: Add kernel integration tests proving motion requires confirmation while status and emergency stop remain immediately available.
- [x] Step 5: Run `cargo test -p claw-tools` and `cargo test -p claw-runtime`.

### Task 4: Validate the end-to-end safety chain

**Files:**
- Create: `tests/robot_brain_integration.rs`

- [x] Step 1: Write end-to-end tests using `MockDevice` for telemetry, lease, kernel policy, bounded motion, watchdog stop, and emergency-stop latching.
- [x] Step 2: Run the focused integration tests through the device, tools, and runtime crates.
- [x] Step 3: Add only the public exports and dependency wiring needed by these tests.
- [x] Step 4: Run, in order:

```powershell
cargo test -p claw-device-bridge
cargo test -p claw-runtime
cargo test -p claw-tools
cargo test --test robot_brain_integration
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo check --profile embedded-release --no-default-features --features linux-embedded
pwsh -NoProfile -File scripts/quality-check.ps1 -Stage hygiene -QuietAudit
git diff --check
```

Expected: all required commands succeed. A real TCP robot controller adapter and any generic UDP telemetry adapter are verified separately against their published frame specifications and hardware; Mock coverage does not claim hardware-in-the-loop success.

### Task 5: Make the brain runnable from normal Claw entrypoints

- [x] Split TCP into independent read/write halves so a pending telemetry read cannot delay an emergency write.
- [x] Add continuous telemetry ingestion, heartbeat watchdog startup, and an explicit safe `Stop` during shutdown.
- [x] Add optional `[robot]` configuration with an ordered TCP transport and physical control limits.
- [x] Compose `RobotRuntime` into the existing profile-aware `ExecutionKernel` for CLI, TUI, and Chat.
- [x] Expose kernel tool schemas to the TUI LLM loop and require argument-specific user confirmation for risky AI or manual calls.

Example TCP configuration (the peer uses 4-byte big-endian length-prefixed JSON frames):

```toml
[robot]
owner = "claw"
max_linear_mm_s = 1000
max_angular_mdeg_s = 180000
max_motion_duration_ms = 10000
lease_duration_ms = 5000
telemetry_timeout_ms = 1000
command_timeout_ms = 1000

[robot.transport]
kind = "tcp"
addr = "127.0.0.1:9000"
```

UDP remains available only through the generic device bridge for telemetry-oriented adapters. It is intentionally not accepted by `[robot]`, because a successful local datagram send cannot prove delivery of motion or emergency-stop commands.
