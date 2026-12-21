//! Microduck domain extension.
//!
//! This crate owns the Microduck health and motion tools and their robotd
//! protocol adaptation. It assembles through the host extension contract in
//! `claw_api::extension`; the trusted runtime supplies device sockets, the
//! registry registration entry and the original scope resolver.
//!
//! Dependency direction is fixed: `claw-microduck` depends only on
//! `claw-api` and `claw-device-bridge`. It never depends on the runtime or on
//! `claw-tools`, and it must not hold a protected core component
//! (`RuntimeController`, policy gate, graph runner, checkpoint, audit,
//! recovery, event ledger, configuration store).
//!
//! The daemon channel protocol is available on Unix targets; the extension
//! exposes an empty surface on other platforms.

#[cfg(unix)]
pub mod health;
#[cfg(unix)]
pub mod motion;

#[cfg(unix)]
mod sealed {
    use std::sync::Arc;

    use claw_api::extension::{
        Extension, ExtensionHost, ExtensionInstall, ExtensionManifest, ExtensionSockets,
        MotionReservation,
    };
    use claw_api::microduck::MicroduckManifest;
    use claw_api::{ClawError, Result, Tool};

    use super::health::MicroduckHealthTool;
    use super::motion::MicroduckMotionTool;

    /// Microduck extension assembled by the trusted host.
    ///
    /// The installed manifest is derived from the host-selected sockets; the
    /// extension never probes the device to decide its capability set.
    pub struct MicroduckExtensionImpl {
        manifest: ExtensionManifest,
    }

    fn manifest_value(manifest: &MicroduckManifest) -> Result<ExtensionManifest> {
        serde_json::to_value(manifest).map_err(|error| ClawError::Serialization(error.to_string()))
    }

    impl MicroduckExtensionImpl {
        /// Health-only extension: the operator socket serves `robot.health`.
        pub fn health_only() -> Result<Self> {
            Ok(Self {
                manifest: manifest_value(&MicroduckManifest::health_only())?,
            })
        }

        /// Health + motion extension: the dedicated agent listener serves
        /// `agent.*` alongside the operator health socket.
        pub fn health_and_motion() -> Result<Self> {
            Ok(Self {
                manifest: manifest_value(&MicroduckManifest::health_and_motion())?,
            })
        }
    }

    impl Extension for MicroduckExtensionImpl {
        fn manifest(&self) -> &ExtensionManifest {
            &self.manifest
        }

        fn install(
            &self,
            host: &dyn ExtensionHost,
            sockets: &ExtensionSockets,
        ) -> Result<ExtensionInstall> {
            let mut tools: Vec<Arc<dyn Tool>> = Vec::new();
            let resolver = host.scope_resolver();

            let motion = sockets
                .agent
                .as_ref()
                .map(|socket| {
                    let motion = Arc::new(MicroduckMotionTool::new(socket.clone()));
                    motion.bind_scope_resolver(resolver.clone())?;
                    Ok::<Arc<MicroduckMotionTool>, ClawError>(motion)
                })
                .transpose()?;

            if let Some(health_socket) = &sockets.health {
                let mut health = MicroduckHealthTool::new(health_socket.clone());
                if let Some(motion) = &motion
                    && let Some(resource) = motion.physical_resource()
                {
                    health.set_resource_id(resource.to_string());
                }
                let health = Arc::new(health);
                host.register_tool(health.clone(), "builtin")
                    .map_err(|error| ClawError::Tool(error.to_string()))?;
                tools.push(health);
            }

            if let Some(motion) = &motion {
                host.register_tool(motion.clone(), "builtin")
                    .map_err(|error| ClawError::Tool(error.to_string()))?;
                tools.push(motion.clone());
            }

            let manifest = if sockets.agent.is_some() {
                manifest_value(&MicroduckManifest::health_and_motion())?
            } else {
                manifest_value(&MicroduckManifest::health_only())?
            };
            let motion: Option<Arc<dyn MotionReservation>> =
                motion.map(|tool| Arc::clone(&tool) as Arc<dyn MotionReservation>);
            Ok(ExtensionInstall {
                manifest,
                tools,
                motion,
            })
        }
    }
}

#[cfg(unix)]
pub use sealed::MicroduckExtensionImpl;

/// Default extension entry used by the host runtime.
#[cfg(unix)]
pub fn extension() -> claw_api::Result<MicroduckExtensionImpl> {
    MicroduckExtensionImpl::health_only()
}
