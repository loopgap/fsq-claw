//! Runtime-owned read projections for presentation adapters.
//!
//! The service deliberately exposes immutable snapshots and explicit
//! projection states. GUI and TUI callers can keep a view model without
//! reaching into SQLite, the provider, the execution kernel, or local caches.

use crate::facade::{AgentInfo, RuntimeFacade, RuntimeFacadeError};
use crate::{RuntimeLogStatus, RuntimeRecoveryStatus};
use claw_api::{ClawError, Projection, RunSnapshot, RuntimeLifecycleSnapshot};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone)]
pub struct RuntimeProjectionService {
    facade: Arc<RuntimeFacade>,
}

/// Runtime-owned diagnostics; availability is not proof of a successful request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeDiagnostics {
    pub status: String,
    /// None until an explicitly requested availability probe completes.
    pub provider_available: Option<bool>,
    pub memory_available: bool,
    pub uptime_seconds: u64,
    pub snapshot_generation: u64,
    pub snapshot_fingerprint: String,
    pub captured_at: String,
    /// Request/token statistics have no complete runtime source yet.
    pub metrics: Option<serde_json::Value>,
    /// Separate real gates; older saved diagnostic projections may omit them.
    #[serde(default)]
    pub admission: Option<crate::RuntimeAdmissionSnapshot>,
    /// Cached default binding's fixed model costs, not provider availability.
    #[serde(default)]
    pub model_context: Option<crate::ModelContextBudget>,
    /// Actual shared file/reservation accounting, unavailable when its read fails.
    #[serde(default)]
    pub storage: Option<crate::StorageStatus>,
    /// Same periodic worker counters and last media report used by runtime maintenance.
    #[serde(default)]
    pub maintenance: Option<crate::MaintenanceStatus>,
    pub log_status: RuntimeLogStatus,
    pub recovery: Option<RuntimeRecoveryStatus>,
    pub issues: Vec<String>,
}

/// Original task consumption; reading this projection never refreshes its deadline.
#[derive(Debug, Clone, Serialize)]
pub struct RunDiagnostics {
    pub run_id: String,
    pub snapshot_fingerprint: String,
    pub budget: Option<claw_api::BudgetSnapshot>,
    pub persisted_budget: Option<claw_api::budget::BudgetCheckpoint>,
    /// Latest primary Agent estimate, read from the original live or durable budget.
    pub agent_context_budget: Option<claw_api::budget::ContextBudgetSnapshot>,
    /// Original trace's WAL tail; absent after retirement or in legacy state.
    pub storage_tail: Option<claw_api::storage_budget::RequestWalTailStatus>,
    /// Live writer phases sampled before the durable reads below; not an action verdict.
    pub graph_writes: crate::GraphWriteDiagnosticPage,
    pub cancelled: bool,
    pub worker_settled: Option<bool>,
    pub actions: Vec<RunActionDiagnostic>,
    pub next_graph_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunActionDiagnostic {
    pub run_id: String,
    pub parent_run_id: String,
    pub action_id: String,
    pub tool_name: String,
    pub status: crate::RunStatus,
    pub node: crate::NodeId,
    pub sequence: u64,
    pub action_phase: Option<crate::ToolActionPhase>,
    pub plan_fingerprint: Option<String>,
    pub completion_evidence: Option<claw_api::ToolCompletionEvidence>,
    pub physical_resource: Option<String>,
    pub media: Vec<claw_api::media::MediaRef>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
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

    /// Inspect the same runtime without rebuilding components or changing state.
    pub async fn diagnostics(&self) -> RuntimeDiagnostics {
        self.diagnostics_with_probe(false).await
    }

    /// Optional availability probing is bounded and never makes a model completion request.
    pub async fn diagnostics_with_probe(&self, probe: bool) -> RuntimeDiagnostics {
        let snapshot = self.facade.current_snapshot();
        let provider_available = if probe {
            tokio::time::timeout(
                std::time::Duration::from_secs(2),
                snapshot.provider.is_available(),
            )
            .await
            .ok()
        } else {
            None
        };
        let memory = self.facade.memory_count().await;
        let recovery = self.facade.recovery_status();
        let log_status = self.facade.log_status();
        let storage = self.facade.storage_status().await;
        let mut issues = diagnostic_issues(provider_available, &memory, &recovery, &log_status);
        if let Err(error) = &storage {
            issues.push(format!("Storage projection unavailable: {error}"));
        }
        RuntimeDiagnostics {
            status: if issues.is_empty() {
                "healthy"
            } else {
                "warning"
            }
            .into(),
            provider_available,
            memory_available: memory.is_ok(),
            uptime_seconds: self.facade.uptime_seconds(),
            snapshot_generation: snapshot.generation,
            snapshot_fingerprint: snapshot.fingerprint.clone(),
            captured_at: chrono::Utc::now().to_rfc3339(),
            metrics: None,
            admission: Some(self.facade.admission_snapshot()),
            model_context: Some(snapshot.default_model_context()),
            storage: storage.ok(),
            maintenance: Some(self.facade.maintenance_status()),
            log_status,
            recovery: recovery.ok(),
            issues,
        }
    }
}

fn diagnostic_issues(
    provider_available: Option<bool>,
    memory: &Result<usize, ClawError>,
    recovery: &Result<RuntimeRecoveryStatus, RuntimeFacadeError>,
    logs: &RuntimeLogStatus,
) -> Vec<String> {
    let mut issues = Vec::new();
    if provider_available == Some(false) {
        issues.push("LLM provider is unavailable".into());
    }
    if let Err(error) = memory {
        issues.push(format!("Memory query failed: {error}"));
    }
    match recovery {
        Ok(status) => {
            if !status.checkpoint.latest_verified {
                issues.push("No verified graph checkpoint backup is available".into());
            }
            if !status.memory.latest_verified {
                issues.push("No verified long-term memory backup is available".into());
            }
            if status.reconciliation_required {
                issues
                    .push("Recovery reconciliation is required before execution can resume".into());
            }
        }
        Err(error) => issues.push(format!("Recovery projection unavailable: {error}")),
    }
    if logs.dropped_records > 0 {
        issues.push(format!(
            "{} diagnostic log records were dropped",
            logs.dropped_records
        ));
    }
    if let Some(error) = &logs.last_error {
        issues.push(format!("Diagnostic log writer error: {error}"));
    }
    issues
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup::BackupStatus;

    fn healthy_inputs() -> (RuntimeRecoveryStatus, RuntimeLogStatus) {
        let backup = BackupStatus {
            database_path: "state.sqlite3".into(),
            backup_directory: "backups".into(),
            retention: 3,
            available_manifests: 1,
            latest_created_at: Some("2026-11-18T00:00:00Z".into()),
            latest_sha256: Some("0".repeat(64)),
            latest_verified: true,
        };
        (
            RuntimeRecoveryStatus {
                checkpoint: backup.clone(),
                memory: backup,
                reconciliation_required: false,
            },
            RuntimeLogStatus {
                directory: "logs".into(),
                retention_days: 30,
                cleanup_interval_hours: 24,
                queue_capacity: 64,
                dropped_records: 0,
                last_cleanup: None,
                last_error: None,
            },
        )
    }

    #[test]
    fn healthy_checks_are_not_degraded_by_unavailable_metrics() {
        let (recovery, logs) = healthy_inputs();
        assert!(diagnostic_issues(Some(true), &Ok(1), &Ok(recovery.clone()), &logs).is_empty());
        assert!(diagnostic_issues(None, &Ok(1), &Ok(recovery), &logs).is_empty());
    }

    #[test]
    fn diagnostics_preserve_memory_and_log_io_causes() {
        let (recovery, mut logs) = healthy_inputs();
        logs.last_error = Some("log disk full".into());
        let issues = diagnostic_issues(
            Some(true),
            &Err(ClawError::Database("memory database locked".into())),
            &Ok(recovery),
            &logs,
        );
        assert!(
            issues
                .iter()
                .any(|issue| issue.contains("memory database locked"))
        );
        assert!(issues.iter().any(|issue| issue.contains("log disk full")));
        assert!(!issues.iter().any(|issue| issue.contains("not initialized")));
    }

    #[test]
    fn diagnostics_report_pending_reconciliation_with_verified_backups() {
        let (mut recovery, logs) = healthy_inputs();
        recovery.reconciliation_required = true;
        assert!(
            diagnostic_issues(Some(true), &Ok(1), &Ok(recovery), &logs)
                .iter()
                .any(|issue| issue.contains("reconciliation"))
        );
    }
}
