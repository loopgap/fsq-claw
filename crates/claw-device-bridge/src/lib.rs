//! Claw Device Bridge — Hardware interface abstractions for embedded runtime.
//!
//! Provides async `Device` trait and concrete transports for communicating
//! with hardware peripherals and network-attached devices.
//!
//! # Transports
//!
//! | Transport | Feature flag | Status |
//! |-----------|-------------|--------|
//! | TCP       | (always)    | ✅ Ready |
//! | UDP       | (always)    | ✅ Ready |
//!
//! Serial and `SocketCAN` are intentionally not advertised as features until
//! concrete transports and contract tests exist. Deployment-specific adapters
//! can implement [`Device`] without changing the robot safety layer.
//!
//! # Security
//!
//! All device writes go through `ToolPolicyHint::Device` in the `PolicyGate`.
//! On embedded targets, device access is default-deny unless explicitly
//! authorized. The `Device::write()` method does NOT bypass policy —
//! callers must pre-authorize via `PolicyGate::evaluate()` before calling.
//!
//! # Timeouts
//!
//! All I/O operations accept a `Duration` timeout. Implementations MUST
//! respect this timeout and cancel the operation if exceeded. This is
//! enforced at the transport level, not by the caller.

pub mod error;
#[cfg(any(unix, test))]
pub mod microduck;
#[cfg(any(unix, test))]
pub mod microduck_agent;
pub mod mock;
pub mod robot;
pub mod tcp;
pub mod traits;
pub mod udp;

pub use error::DeviceError;
pub use robot::{
    RobotAck, RobotAckStage, RobotAssuranceMode, RobotCommand, RobotCommandEnvelope,
    RobotController, RobotControllerDiagnostics, RobotControllerOptions, RobotDeviceCapabilities,
    RobotError, RobotGuardedTelemetry, RobotLimits, RobotMode, RobotOperatingState,
    RobotProtocolMode, RobotStatus, RobotTelemetry, RobotTelemetryCapabilities,
    RobotV2CommandContext, SafetyEnvelope,
};
pub use traits::{Device, DeviceInfo, DeviceMessage, Direction};
