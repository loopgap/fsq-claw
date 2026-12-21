//! Host-side extension assembly.
//!
//! The runtime exposes a generic extension contract (`start_with_extension`);
//! the trusted host selects the concrete extension, validates the device
//! sockets, and owns the capability grants. The runtime itself never names a
//! concrete extension crate.

use std::path::PathBuf;

#[cfg(feature = "microduck")]
use std::sync::Arc;

#[cfg(feature = "microduck")]
use claw_api::extension::Extension;
#[cfg(feature = "microduck")]
use claw_api::extension::ExtensionSockets;
use claw_config::Config;
use claw_runtime::{RuntimeProfile, RuntimeServiceError, RuntimeServices};

fn state(message: impl Into<String>) -> RuntimeServiceError {
    RuntimeServiceError::State(message.into())
}

/// Resolve and canonicalize one daemon socket, enforcing the host-side rules:
/// absolute path, existing target, and a distinct health/agent identity.
#[cfg(feature = "microduck")]
fn resolve_socket(label: &str, path: &PathBuf) -> Result<PathBuf, RuntimeServiceError> {
    if !path.is_absolute() {
        return Err(state(format!(
            "{label} socket path must be absolute: {}",
            path.display()
        )));
    }
    if !path
        .try_exists()
        .map_err(RuntimeServiceError::CurrentDirectory)?
    {
        return Err(state(format!(
            "cannot resolve Microduck socket: {}",
            path.display()
        )));
    }
    std::fs::canonicalize(path).map_err(RuntimeServiceError::CurrentDirectory)
}

#[cfg(feature = "microduck")]
fn validate_sockets(
    health: &Option<PathBuf>,
    agent: &Option<PathBuf>,
) -> Result<ExtensionSockets, RuntimeServiceError> {
    let health = health
        .as_ref()
        .map(|path| resolve_socket("health", path))
        .transpose()?;
    let agent = agent
        .as_ref()
        .map(|path| resolve_socket("agent", path))
        .transpose()?;
    if let (Some(health), Some(agent)) = (&health, &agent)
        && health == agent
    {
        return Err(state("health and agent sockets must be distinct"));
    }
    Ok(ExtensionSockets { health, agent })
}

#[cfg(feature = "microduck")]
fn build_extension(agent_present: bool) -> Result<Arc<dyn Extension>, RuntimeServiceError> {
    let extension = if agent_present {
        claw_microduck::MicroduckExtensionImpl::health_and_motion()
    } else {
        claw_microduck::MicroduckExtensionImpl::health_only()
    }
    .map_err(|error| RuntimeServiceError::Extension(error.to_string()))?;
    Ok(Arc::new(extension))
}

/// Assemble the runtime with the host-selected extension and grants.
///
/// When the `microduck` feature is not enabled, a socket-bearing request is
/// rejected: the shipped binary must not fabricate an extension it does not
/// link.
pub async fn assemble(
    config: &Config,
    profile: RuntimeProfile,
    health: Option<PathBuf>,
    agent: Option<PathBuf>,
    allow_motion: bool,
) -> Result<RuntimeServices, RuntimeServiceError> {
    if agent.is_some() && !allow_motion {
        return Err(state(
            "motion requires explicit opt-in and both Microduck sockets",
        ));
    }

    #[cfg(feature = "microduck")]
    {
        let sockets = validate_sockets(&health, &agent)?;
        let grants: Vec<String> = if agent.is_some() {
            vec!["device-read".into(), "device-write".into()]
        } else {
            vec!["device-read".into()]
        };
        let extension = build_extension(agent.is_some())?;
        RuntimeServices::start_with_extension(
            config,
            profile,
            Some(extension),
            sockets,
            grants,
            Vec::new(),
        )
        .await
    }

    #[cfg(not(feature = "microduck"))]
    {
        if health.is_some() || agent.is_some() {
            return Err(state("microduck extension requires the microduck feature"));
        }
        RuntimeServices::start_with_tools(config, profile, Vec::new()).await
    }
}
