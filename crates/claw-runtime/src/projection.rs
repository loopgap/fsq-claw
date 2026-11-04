//! Runtime-owned read projections for presentation adapters.
//!
//! The service deliberately exposes immutable snapshots and explicit
//! projection states. GUI and TUI callers can keep a view model without
//! reaching into SQLite, the provider, the execution kernel, or local caches.

use crate::facade::{AgentInfo, RuntimeFacade};
use claw_api::{Projection, RunSnapshot, RuntimeLifecycleSnapshot};
use std::sync::Arc;

#[derive(Clone)]
pub struct RuntimeProjectionService {
    facade: Arc<RuntimeFacade>,
}

impl RuntimeProjectionService {
    #[must_use]
    pub fn new(facade: Arc<RuntimeFacade>) -> Self {
        Self { facade }
    }

    pub async fn runs(&self) -> Projection<Vec<RunSnapshot>> {
        match self.facade.try_list_run_snapshots().await {
            Ok(runs) if runs.is_empty() => Projection::empty(),
            Ok(runs) => Projection::ready(runs),
            Err(error) => Projection::error(error.to_string()),
        }
    }

    pub async fn agents(&self) -> Projection<Vec<AgentInfo>> {
        match self.facade.try_list_agents().await {
            Ok(agents) if agents.is_empty() => Projection::empty(),
            Ok(agents) => Projection::ready(agents),
            Err(error) => Projection::error(error.to_string()),
        }
    }

    pub async fn lifecycle(&self) -> Projection<RuntimeLifecycleSnapshot> {
        match self.facade.try_lifecycle().await {
            Ok(snapshot) => Projection::ready(snapshot),
            Err(error) => Projection::error(error.to_string()),
        }
    }
}
