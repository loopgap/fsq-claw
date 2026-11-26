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

/// Name of the motion tool registered when the host enables Microduck motion.
pub const MOTION_TOOL: &str = "microduck_motion";
/// Capability required by the state-changing motion actions. This reuses the
/// existing robot write capability so the policy vocabulary stays the same as
/// `robot_control`'s non-read actions.
pub const MOTION_CAPABILITY: &str = "device-write";
/// Deadline covering one agent-socket connection, request and response.
pub const MOTION_TIMEOUT_MS: u64 = 2_000;
/// Upper bound for a move deadline ahead of the observed capture time. This
/// mirrors `MAX_AGE_MS = 250` in the agent channel added by
/// `integrations/microduck/robotd-agent.patch` as a new file
/// (`robotd/src/agent.rs:18`; the file is not part of reference commit
/// d13be2c1a2f4b1e0b0e499b08b92f870518b1384); the daemon refuses deadlines
/// outside `(now, now + MAX_AGE_MS]`.
pub const MOTION_DEADLINE_HORIZON_MS: u64 = 250;
/// Velocity magnitude cap enforced by the patch-added agent arbitration
/// (`integrations/microduck/robotd-agent.patch`, new file
/// `robotd/src/agent.rs:677`; the file is not part of reference commit
/// d13be2c1a2f4b1e0b0e499b08b92f870518b1384); the tool mirrors it locally so
/// a request that must be refused never opens a socket connection.
pub const MOTION_MAX_VELOCITY: f32 = 0.25;
/// Official agent-socket methods at API 47 (duck-ipc-proto declares no
/// skill-call method; the agent channel comes from
/// `integrations/microduck/robotd-agent.patch` as a new file whose observe
/// dispatch starts at `robotd/src/agent.rs:534` — the file is not part of
/// reference commit d13be2c1a2f4b1e0b0e499b08b92f870518b1384).
pub const MOTION_OBSERVE_METHOD: &str = "agent.observe";
/// Official lease acquisition method.
pub const MOTION_ACQUIRE_METHOD: &str = "agent.acquire";
/// Official bounded-move submission method.
pub const MOTION_MOVE_METHOD: &str = "agent.move";
/// Official intent-clearing stop method.
pub const MOTION_STOP_METHOD: &str = "agent.stop";
/// Socket identity of the motion channel. The official daemon serves
/// `agent.*` on a listener started separately from the operator socket that
/// serves `robot.health`, and refuses identical paths for the two
/// (robotd/src/main.rs:1183-1186 at reference commit
/// d13be2c1a2f4b1e0b0e499b08b92f870518b1384).
pub const MOTION_AGENT_SOCKET_DOC: &str =
    "dedicated agent listener, separate from the operator socket that serves robot.health";

/// Source reference and available functionality, not a device handshake.
#[derive(Clone, Debug, Serialize)]
pub struct MicroduckManifest {
    /// Reference source commit, not the device's reported version.
    pub reference_commit: &'static str,
    /// API version in the reference source, not a negotiated version.
    pub reference_api_version: u32,
    /// The only executable Microduck tool in this runtime.
    pub health: MicroduckHealthManifest,
    /// Motion constraints, present exactly when `motion_available` is true.
    pub motion: Option<MicroduckMotionManifest>,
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

/// Constraints applied by the registered motion tool. Every value mirrors a
/// fixed rule of the reference daemon's agent arbitration; nothing here is
/// negotiated with a device.
#[derive(Clone, Debug, Serialize)]
pub struct MicroduckMotionManifest {
    /// Registered tool name.
    pub tool: &'static str,
    /// Official agent-socket methods the tool uses, in call order.
    pub methods: [&'static str; 4],
    /// Optional fake-daemon evidence endpoint; it does not provide durable recovery query guarantees.
    pub feedback_method: &'static str,
    /// Socket identity of the agent channel: a dedicated listener started
    /// separately from the operator socket that serves `robot.health`, and
    /// the official daemon refuses identical paths for the two.
    pub agent_socket: &'static str,
    /// Capability required by the state-changing actions.
    pub capability: &'static str,
    /// Deadline for one connection, request and response.
    pub timeout_ms: u64,
    /// Upper bound for a move deadline ahead of the capture time.
    pub deadline_horizon_ms: u64,
    /// Velocity magnitude cap enforced locally and by the daemon.
    pub max_velocity: f32,
    /// Accepted actions and their argument contract.
    pub arguments: &'static str,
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
            motion: None,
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

    /// Describe the integration with the agent-channel motion tool enabled.
    ///
    /// Motion stays bounded by the reference daemon's own arbitration: one
    /// exclusive lease per connection, a deadline at most
    /// `MOTION_DEADLINE_HORIZON_MS` ahead of the capture time, and daemon-side
    /// stopping. The acknowledgment of a move proves queue acceptance only.
    #[must_use]
    pub fn health_and_motion() -> Self {
        Self {
            motion: Some(MicroduckMotionManifest {
                tool: MOTION_TOOL,
                methods: [
                    MOTION_OBSERVE_METHOD,
                    MOTION_ACQUIRE_METHOD,
                    MOTION_MOVE_METHOD,
                    MOTION_STOP_METHOD,
                ],
                feedback_method: "agent.applied",
                agent_socket: MOTION_AGENT_SOCKET_DOC,
                capability: MOTION_CAPABILITY,
                timeout_ms: MOTION_TIMEOUT_MS,
                deadline_horizon_ms: MOTION_DEADLINE_HORIZON_MS,
                max_velocity: MOTION_MAX_VELOCITY,
                arguments: "action=observe|move|stop; move requires vx, vy and vyaw",
            }),
            motion_available: true,
            ..Self::health_only()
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
        assert!(value["motion"].is_null());
        assert!(value["physical_motion_limits"].is_null());
    }

    #[test]
    fn motion_manifest_mirrors_official_agent_arbitration() {
        let manifest = MicroduckManifest::health_and_motion();
        assert!(manifest.motion_available);
        let motion = manifest.motion.as_ref().unwrap();
        assert_eq!(motion.tool, MOTION_TOOL);
        assert_eq!(
            motion.methods,
            [
                MOTION_OBSERVE_METHOD,
                MOTION_ACQUIRE_METHOD,
                MOTION_MOVE_METHOD,
                MOTION_STOP_METHOD
            ]
        );
        assert_eq!(motion.capability, MOTION_CAPABILITY);
        assert_eq!(motion.agent_socket, MOTION_AGENT_SOCKET_DOC);
        assert_eq!(motion.timeout_ms, MOTION_TIMEOUT_MS);
        assert_eq!(motion.deadline_horizon_ms, MOTION_DEADLINE_HORIZON_MS);
        assert!((motion.max_velocity - MOTION_MAX_VELOCITY).abs() < f32::EPSILON);
        // The manifest still refuses to claim physical motion knowledge.
        assert!(manifest.physical_motion_limits.is_none());
        assert!(manifest.stop.contains("does not prove physical stopping"));
        let value = serde_json::to_value(&manifest).unwrap();
        assert_eq!(value["motion"]["tool"], MOTION_TOOL);
        assert_eq!(value["motion"]["max_velocity"], 0.25);
    }
}
