//! Static description of the Microduck health integration.

use serde::Serialize;

/// Name of the only Microduck tool registered by the runtime.
pub const HEALTH_TOOL: &str = "microduck_health";
/// Official RPC method used by the health tool.
pub const HEALTH_METHOD: &str = "robot.health";
/// Capability required to use the health tool.
pub const HEALTH_CAPABILITY: &str = "device-read";
/// Deadline covering the health connection, write and response.
pub const HEALTH_TIMEOUT_MS: u64 = 2_000;
/// Maximum response frame size, including the newline.
pub const MAX_HEALTH_FRAME_BYTES: usize = 16 * 1024;

/// Source reference and available functionality, not a device handshake.
#[derive(Clone, Debug, Serialize)]
pub struct MicroduckManifest {
    /// Reference source commit, not the device's reported version.
    pub reference_commit: &'static str,
    /// API version in the reference source, not a negotiated version.
    pub reference_api_version: u32,
    /// The only executable Microduck tool in this runtime.
    pub health: MicroduckHealthManifest,
    /// Whether motion is executable through this integration.
    pub motion_available: bool,
    /// Physical motion limits are unknown until calibrated for a real device.
    pub physical_motion_limits: Option<()>,
    /// Scope of the official daemon's stopping responsibility.
    pub stop: &'static str,
    /// Evidence and its limits.
    pub evidence: MicroduckEvidence,
}

/// Constraints applied by the registered health tool.
#[derive(Clone, Debug, Serialize)]
pub struct MicroduckHealthManifest {
    /// Registered tool name.
    pub tool: &'static str,
    /// Fixed upstream method.
    pub method: &'static str,
    /// Required tool capability.
    pub capability: &'static str,
    /// Deadline for connection, request and response.
    pub timeout_ms: u64,
    /// Maximum response frame including newline.
    pub max_response_frame_bytes: usize,
    /// The tool accepts only an empty object.
    pub arguments: &'static str,
}

/// Evidence is separated by source and does not claim real hardware validation.
#[derive(Clone, Debug, Serialize)]
pub struct MicroduckEvidence {
    /// The reference describes fixed upstream source.
    pub source: &'static str,
    /// The scope of FakeIo testing.
    pub fake_io: &'static str,
    /// Status of real-device testing.
    pub physical: &'static str,
}

impl MicroduckManifest {
    /// Describe the fixed integration without probing or changing the device.
    #[must_use]
    pub fn health_only() -> Self {
        Self {
            reference_commit: "d13be2c1a2f4b1e0b0e499b08b92f870518b1384",
            reference_api_version: 47,
            health: MicroduckHealthManifest {
                tool: HEALTH_TOOL,
                method: HEALTH_METHOD,
                capability: HEALTH_CAPABILITY,
                timeout_ms: HEALTH_TIMEOUT_MS,
                max_response_frame_bytes: MAX_HEALTH_FRAME_BYTES,
                arguments: "empty object only",
            },
            motion_available: false,
            physical_motion_limits: None,
            stop: "robotd is responsible for stopping; robot.stop clears velocity intent only and does not prove physical stopping",
            evidence: MicroduckEvidence {
                source: "fixed upstream source reference; no device version handshake",
                fake_io: "simulation tests cover health and control-cycle writes, not physical velocity or stopping",
                physical: "not validated on physical hardware",
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_serializes_unavailable_motion_and_reference() {
        let value = serde_json::to_value(MicroduckManifest::health_only()).unwrap();
        assert_eq!(value["reference_api_version"], 47);
        assert_eq!(value["health"]["tool"], HEALTH_TOOL);
        assert_eq!(value["health"]["method"], HEALTH_METHOD);
        assert_eq!(value["motion_available"], false);
        assert!(value["physical_motion_limits"].is_null());
    }
}
