use super::management::{ManagementSuccess, management_statement};
use super::{
    AgentToolProfile, ECC_CYCLE_SELECT, EccCycleRow, GovernanceProposalRow, MemoryWriteFailure,
    SessionManager, ecc_cycle_from_row, ecc_review_status_name, governance_domain_name,
    governance_proposal_from_row, governance_status_name, upsert_ecc_cycle_tx,
    with_memory_reservation,
};
use crate::governance::fingerprint_serializable;
use claw_api::{
    ActionSummary, ClawError, EccCycleProjection, EccReviewDecision, EccReviewStatus,
    GovernanceDecision, GovernanceDomain, GovernanceProposal, GovernanceStatus, ecc_verdict,
    ecc_verdict_source,
};
use serde::Serialize;
use sqlx::{AssertSqlSafe, Connection, SqliteConnection};
use std::io::{self, Write};

struct CountBytes(usize);

impl Write for CountBytes {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(data.len());
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn serialized_size(value: &impl Serialize) -> Result<usize, ClawError> {
    let mut counter = CountBytes(0);
    serde_json::to_writer(&mut counter, value)
        .map_err(|error| ClawError::Serialization(error.to_string()))?;
    Ok(counter.0)
}

async fn read_ecc_cycle(
    connection: &mut SqliteConnection,
    namespace: &str,
    key: &str,
    by_cycle_id: bool,
) -> Result<Option<EccCycleProjection>, ClawError> {
    let column = if by_cycle_id { "cycle_id" } else { "run_id" };
    let row: Option<EccCycleRow> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {ECC_CYCLE_SELECT} FROM ecc_cycles WHERE namespace = ? AND {column} = ?"
    )))
    .bind(namespace)
    .bind(key)
    .fetch_optional(connection)
    .await
    .map_err(|error| ClawError::Database(error.to_string()))?;
    row.map(ecc_cycle_from_row).transpose()
}

async fn read_governance_proposal(
    connection: &mut SqliteConnection,
    namespace: &str,
    proposal_id: &str,
) -> Result<Option<GovernanceProposal>, ClawError> {
    let row: Option<GovernanceProposalRow> = sqlx::query_as(
        "SELECT proposal_id, domain, target, summary, before_fingerprint, after_fingerprint, requested_by, status, reviewer_id, audit_reference, created_at, decided_at, applied_at FROM governance_changes WHERE namespace = ? AND proposal_id = ?",
    )
    .bind(namespace)
    .bind(proposal_id)
    .fetch_optional(connection)
    .await
    .map_err(|error| ClawError::Database(error.to_string()))?;
    row.map(governance_proposal_from_row).transpose()
}

fn committed_result<T>(result: Result<T, ClawError>, managed: bool) -> ManagementSuccess<T> {
    let result = if managed {
        result.map_err(|error| {
            ClawError::Execution(format!(
                "management write committed, but reading its result failed: {error}"
            ))
        })
    } else {
        result
    };
    ManagementSuccess::Committed(result)
}

impl SessionManager {
    /// Persist or idempotently update one metadata-only ECC cycle.
    pub async fn upsert_ecc_cycle(
        &self,
        namespace: &str,
        cycle: &EccCycleProjection,
    ) -> Result<EccCycleProjection, ClawError> {
        if self.wal_vfs.get().is_some() {
            return Err(ClawError::Execution(
                "ECC upsert unavailable without the original trusted request identity".to_string(),
            ));
        }
        let reservation_payload = serde_json::to_vec(cycle)
            .map_err(|error| ClawError::Serialization(error.to_string()))?
            .len();
        with_memory_reservation(
            self.storage_limiter.get().map(AsRef::as_ref),
            reservation_payload,
            true,
            true,
            async move {
                let _write_gate = self.runtime_write_gate.lock().await;
                if cycle.candidate_reference.is_some()
                    && cycle.review_status == EccReviewStatus::Pending
                {
                    let (pending,): (i64,) = sqlx::query_as(
                        "SELECT COUNT(*) FROM ecc_cycles WHERE namespace = ? AND review_status = 'pending' AND candidate_reference IS NOT NULL",
                    )
                    .bind(namespace)
                    .fetch_one(&self.pool)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
                    let existing: Option<(i64,)> = sqlx::query_as(
                        "SELECT 1 FROM ecc_cycles WHERE namespace = ? AND run_id = ? AND request_id = ? LIMIT 1",
                    )
                    .bind(namespace)
                    .bind(&cycle.run_id)
                    .bind(&cycle.request_id)
                    .fetch_optional(&self.pool)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
                    if pending >= 256 && existing.is_none() {
                        return Err(ClawError::ResourceLimit(
                            "ECC review backlog is full (256 pending candidates)".to_string(),
                        ));
                    }
                }
                let mut tx = self.pool.begin().await.map_err(|error| ClawError::Database(error.to_string()))?;
                upsert_ecc_cycle_tx(&mut tx, namespace, cycle).await?;
                tx.commit().await.map_err(|error| ClawError::Database(error.to_string()))?;
                self.get_ecc_cycle(namespace, &cycle.run_id)
                    .await?
                    .ok_or_else(|| ClawError::NotFound(cycle.cycle_id.clone()))
            },
        )
        .await
    }

    /// Apply a human review decision without activating any prompt, provider,
    /// tool, policy, or source-code change.
    pub async fn review_ecc_cycle(
        &self,
        namespace: &str,
        cycle_id: &str,
        decision: EccReviewDecision,
    ) -> Result<EccCycleProjection, ClawError> {
        let payload = self.validate_management_input(&[namespace.len(), cycle_id.len()])?;
        let input = (namespace.to_string(), cycle_id.to_string(), decision);
        self.management_write(payload, true, true, input, |connection, (namespace, cycle_id, decision), managed| {
            Box::pin(async move {
                let current = read_ecc_cycle(connection, &namespace, &cycle_id, true)
                    .await?
                    .ok_or_else(|| ClawError::NotFound(cycle_id.clone()))?;
                if current.candidate_reference.is_none() {
                    return Err(ClawError::Config(
                        "ECC cycle has no reviewable learning candidate".to_string(),
                    ).into());
                }
                let desired = match decision {
                    EccReviewDecision::Approve => EccReviewStatus::Approved,
                    EccReviewDecision::Reject => EccReviewStatus::Rejected,
                };
                // Approval requires an environment or operator verdict; rejection does not.
                if desired == EccReviewStatus::Approved
                    && !matches!(
                        current.verdict.as_deref(),
                        Some(ecc_verdict::ENV_SUCCESS) | Some(ecc_verdict::OPERATOR_SUCCESS)
                    )
                {
                    return Err(ClawError::PermissionDenied(format!(
                        "ECC publish requires an environment-confirmed verdict (cycle {cycle_id} has {:?})",
                        current.verdict.as_deref()
                    )).into());
                }
                if matches!(current.review_status, EccReviewStatus::Approved | EccReviewStatus::Rejected) {
                    if current.review_status != desired {
                        return Err(ClawError::IdempotencyConflict {
                            thread_id: current.run_id,
                            request_id: cycle_id,
                        }.into());
                    }
                    return Ok(ManagementSuccess::Unwritten(Ok(current)));
                }
                let audit_reference = Some(format!("ecc-review:{cycle_id}"));
                management_statement!(connection, managed, sqlx::query(
                    "UPDATE ecc_cycles SET review_status = ?, audit_reference = ?, updated_at = ? WHERE namespace = ? AND cycle_id = ? AND review_status = 'pending'",
                )
                .bind(ecc_review_status_name(desired))
                .bind(&audit_reference)
                .bind(chrono::Utc::now().to_rfc3339())
                .bind(&namespace)
                .bind(&cycle_id), |error: sqlx::Error| ClawError::Database(error.to_string()));
                let result = read_ecc_cycle(connection, &namespace, &current.run_id, false)
                    .await
                    .and_then(|row| row.ok_or_else(|| ClawError::NotFound(cycle_id)));
                Ok(committed_result(result, managed))
            })
        }).await
    }

    /// Record an operator's adjudication of an unobservable side effect.
    /// The evidence is bound to the exact action presented to the operator.
    pub async fn adjudicate_ecc_cycle(
        &self,
        namespace: &str,
        cycle_id: &str,
        action: &ActionSummary,
        succeeded: bool,
    ) -> Result<EccCycleProjection, ClawError> {
        self.validate_management_input(&[namespace.len(), cycle_id.len()])?;
        let payload = serialized_size(action)?;
        self.validate_management_input(&[namespace.len(), cycle_id.len(), payload])?;
        let input = (
            namespace.to_string(),
            cycle_id.to_string(),
            action.clone(),
            succeeded,
        );
        self.management_write(payload, true, true, input, |connection, (namespace, cycle_id, action, succeeded), managed| {
            Box::pin(async move {
                let action_id = action.action_id.trim();
                if action_id.is_empty() || action.tool_name.trim().is_empty() {
                    return Err(ClawError::Config(
                        "operator adjudication requires a non-empty action_id and tool_name".to_string(),
                    ).into());
                }
                let current = read_ecc_cycle(connection, &namespace, &cycle_id, true)
                    .await?
                    .ok_or_else(|| ClawError::NotFound(cycle_id.clone()))?;
                if current.verdict.is_some() {
                    return Err(ClawError::PermissionDenied(format!(
                        "ECC cycle {cycle_id} already carries verdict {:?}; operator adjudication applies only to an undecided cycle",
                        current.verdict.as_deref()
                    )).into());
                }
                let evidence = serde_json::json!([{
                    "run_id": action.run_id,
                    "action_id": action_id,
                    "tool_name": action.tool_name,
                    "ack_stage": serde_json::Value::Null,
                    "reviewer": action.reason,
                }]).to_string();
                management_statement!(connection, managed, sqlx::query(
                    "UPDATE ecc_cycles SET verdict = ?, verdict_source = ?, verdict_provenance = ?, updated_at = ? WHERE namespace = ? AND cycle_id = ?",
                )
                .bind(if succeeded { ecc_verdict::OPERATOR_SUCCESS } else { ecc_verdict::OPERATOR_FAILURE })
                .bind(ecc_verdict_source::OPERATOR)
                .bind(evidence)
                .bind(chrono::Utc::now().to_rfc3339())
                .bind(&namespace)
                .bind(&cycle_id), |error: sqlx::Error| ClawError::Database(error.to_string()));
                let result = read_ecc_cycle(connection, &namespace, &current.run_id, false)
                    .await
                    .and_then(|row| row.ok_or_else(|| ClawError::NotFound(cycle_id)));
                Ok(committed_result(result, managed))
            })
        }).await
    }

    /// Persist one metadata-only governance proposal.
    pub async fn create_governance_proposal(
        &self,
        namespace: &str,
        proposal: &GovernanceProposal,
    ) -> Result<GovernanceProposal, ClawError> {
        self.validate_management_input(&[namespace.len()])?;
        let payload = serialized_size(proposal)?;
        self.validate_management_input(&[namespace.len(), payload])?;
        let input = (namespace.to_string(), proposal.clone());
        self.management_write(payload, true, false, input, |connection, (namespace, proposal), managed| {
            Box::pin(async move {
                management_statement!(connection, managed, sqlx::query(
                    "INSERT INTO governance_changes (namespace, proposal_id, domain, target, summary, before_fingerprint, after_fingerprint, requested_by, status, reviewer_id, audit_reference, created_at, decided_at, applied_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(&namespace)
                .bind(&proposal.proposal_id)
                .bind(governance_domain_name(proposal.domain))
                .bind(&proposal.target)
                .bind(&proposal.summary)
                .bind(&proposal.before_fingerprint)
                .bind(&proposal.after_fingerprint)
                .bind(&proposal.requested_by)
                .bind(governance_status_name(proposal.status))
                .bind(&proposal.reviewer_id)
                .bind(&proposal.audit_reference)
                .bind(&proposal.created_at)
                .bind(&proposal.decided_at)
                .bind(&proposal.applied_at), |error: sqlx::Error| {
                    if error.to_string().contains("UNIQUE") {
                        ClawError::IdempotencyConflict {
                            thread_id: namespace.clone(),
                            request_id: proposal.proposal_id.clone(),
                        }
                    } else {
                        ClawError::Database(error.to_string())
                    }
                });
                let result = read_governance_proposal(connection, &namespace, &proposal.proposal_id)
                    .await
                    .and_then(|row| row.ok_or_else(|| ClawError::NotFound(proposal.proposal_id)));
                Ok(committed_result(result, managed))
            })
        }).await
    }

    pub async fn review_governance_proposal(
        &self,
        namespace: &str,
        proposal_id: &str,
        decision: GovernanceDecision,
        reviewer_id: &str,
    ) -> Result<GovernanceProposal, ClawError> {
        let payload = self.validate_management_input(&[
            namespace.len(),
            proposal_id.len(),
            reviewer_id.len(),
        ])?;
        let input = (
            namespace.to_string(),
            proposal_id.to_string(),
            decision,
            reviewer_id.to_string(),
        );
        self.management_write(payload, true, false, input, |connection, (namespace, proposal_id, decision, reviewer_id), managed| {
            Box::pin(async move {
                if reviewer_id.trim().is_empty() || reviewer_id.len() > 128 {
                    return Err(ClawError::Config("reviewer_id must contain 1-128 bytes".to_string()).into());
                }
                let current = read_governance_proposal(connection, &namespace, &proposal_id)
                    .await?
                    .ok_or_else(|| ClawError::NotFound(proposal_id.clone()))?;
                let desired = match decision {
                    GovernanceDecision::Approve => GovernanceStatus::Approved,
                    GovernanceDecision::Reject => GovernanceStatus::Rejected,
                };
                if matches!(current.status, GovernanceStatus::Approved | GovernanceStatus::Rejected | GovernanceStatus::Applied) {
                    let same = current.status == desired
                        || (current.status == GovernanceStatus::Applied && desired == GovernanceStatus::Approved);
                    if same {
                        return Ok(ManagementSuccess::Unwritten(Ok(current)));
                    }
                    return Err(ClawError::IdempotencyConflict { thread_id: namespace, request_id: proposal_id }.into());
                }
                if current.status != GovernanceStatus::Proposed {
                    return Err(ClawError::GovernanceStale {
                        proposal_id,
                        reason: format!("status is {:?}", current.status),
                    }.into());
                }
                let now = chrono::Utc::now().to_rfc3339();
                let audit_reference = format!("governance-review:{proposal_id}");
                management_statement!(connection, managed, sqlx::query(
                    "UPDATE governance_changes SET status = ?, reviewer_id = ?, audit_reference = ?, decided_at = ? WHERE namespace = ? AND proposal_id = ? AND status = 'proposed'",
                )
                .bind(governance_status_name(desired))
                .bind(reviewer_id.trim())
                .bind(&audit_reference)
                .bind(&now)
                .bind(&namespace)
                .bind(&proposal_id), |error: sqlx::Error| ClawError::Database(error.to_string()));
                let result = read_governance_proposal(connection, &namespace, &proposal_id)
                    .await
                    .and_then(|row| row.ok_or_else(|| ClawError::NotFound(proposal_id)));
                Ok(committed_result(result, managed))
            })
        }).await
    }

    pub async fn mark_governance_applied(
        &self,
        namespace: &str,
        proposal_id: &str,
        after_fingerprint: &str,
    ) -> Result<GovernanceProposal, ClawError> {
        let payload = self.validate_management_input(&[
            namespace.len(),
            proposal_id.len(),
            after_fingerprint.len(),
        ])?;
        let input = (
            namespace.to_string(),
            proposal_id.to_string(),
            after_fingerprint.to_string(),
        );
        self.management_write(payload, true, false, input, |connection, (namespace, proposal_id, after_fingerprint), managed| {
            Box::pin(async move {
                let current = read_governance_proposal(connection, &namespace, &proposal_id)
                    .await?
                    .ok_or_else(|| ClawError::NotFound(proposal_id.clone()))?;
                if current.status == GovernanceStatus::Applied {
                    if current.after_fingerprint == after_fingerprint {
                        return Ok(ManagementSuccess::Unwritten(Ok(current)));
                    }
                    return Err(ClawError::GovernanceStale {
                        proposal_id,
                        reason: "already applied with a different fingerprint".to_string(),
                    }.into());
                }
                if current.status != GovernanceStatus::Approved {
                    return Err(ClawError::GovernanceStale {
                        proposal_id,
                        reason: "proposal is not approved".to_string(),
                    }.into());
                }
                if current.after_fingerprint != after_fingerprint {
                    return Err(ClawError::GovernanceStale {
                        proposal_id,
                        reason: "candidate fingerprint does not match".to_string(),
                    }.into());
                }
                let now = chrono::Utc::now().to_rfc3339();
                let audit_reference = format!("governance-apply:{proposal_id}");
                management_statement!(connection, managed, sqlx::query(
                    "UPDATE governance_changes SET status = 'applied', audit_reference = ?, applied_at = ? WHERE namespace = ? AND proposal_id = ? AND status = 'approved'",
                )
                .bind(&audit_reference)
                .bind(&now)
                .bind(&namespace)
                .bind(&proposal_id), |error: sqlx::Error| ClawError::Database(error.to_string()));
                let result = read_governance_proposal(connection, &namespace, &proposal_id)
                    .await
                    .and_then(|row| row.ok_or_else(|| ClawError::NotFound(proposal_id)));
                Ok(committed_result(result, managed))
            })
        }).await
    }

    /// Apply the reviewed profile and its audit state in one owned WAL transaction.
    pub(crate) async fn apply_approved_agent_tool_profile(
        &self,
        namespace: &str,
        proposal_id: &str,
        agent_id: &str,
        profile: &AgentToolProfile,
    ) -> Result<GovernanceProposal, ClawError> {
        let payload = serialized_size(profile)?;
        let payload = self.validate_management_input(&[
            namespace.len(),
            proposal_id.len(),
            agent_id.len(),
            payload,
        ])?;
        let candidate_fingerprint = fingerprint_serializable(profile)?;
        let serialized = serde_json::to_string(profile)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        let input = (
            namespace.to_string(),
            proposal_id.to_string(),
            agent_id.to_string(),
            serialized,
            candidate_fingerprint,
        );
        self.management_write(payload, true, false, input, |connection, (namespace, proposal_id, agent_id, serialized, candidate_fingerprint), _managed| {
            Box::pin(async move {
                let mut transaction = connection.begin_with("BEGIN IMMEDIATE").await
                    .map_err(|error| MemoryWriteFailure::Unknown(ClawError::Database(error.to_string())))?;
                let outcome: Result<(GovernanceProposal, bool), ClawError> = async {
                    let current = read_governance_proposal(&mut transaction, &namespace, &proposal_id)
                        .await?.ok_or_else(|| ClawError::NotFound(proposal_id.clone()))?;
                    if !matches!(current.domain, GovernanceDomain::Permission | GovernanceDomain::Plugin)
                        || current.target != format!("agent:{agent_id}/tool-profile")
                        || !matches!(current.status, GovernanceStatus::Approved | GovernanceStatus::Applied)
                        || current.after_fingerprint != candidate_fingerprint
                    {
                        return Err(ClawError::GovernanceStale {
                            proposal_id: proposal_id.clone(),
                            reason: "tool profile proposal does not match the approved application".into(),
                        });
                    }
                    let previous: String = sqlx::query_scalar(
                        "SELECT tool_profile FROM agents WHERE id = ? AND archived = 0",
                    ).bind(&agent_id).fetch_optional(&mut *transaction).await
                        .map_err(|error| ClawError::Database(error.to_string()))?
                        .ok_or_else(|| ClawError::NotFound(agent_id.clone()))?;
                    let previous_profile: AgentToolProfile = serde_json::from_str(&previous)
                        .map_err(|error| ClawError::Serialization(error.to_string()))?;
                    let actual = fingerprint_serializable(&previous_profile)?;
                    if current.status == GovernanceStatus::Applied {
                        if actual == candidate_fingerprint {
                            return Ok((current, false));
                        }
                        return Err(ClawError::GovernanceStale {
                            proposal_id: proposal_id.clone(),
                            reason: "applied profile no longer matches its durable receipt".into(),
                        });
                    }
                    if actual != current.before_fingerprint {
                        return Err(ClawError::GovernanceStale {
                            proposal_id: proposal_id.clone(),
                            reason: "stored tool profile changed after review".into(),
                        });
                    }
                    let now = chrono::Utc::now().to_rfc3339();
                    let updated = sqlx::query(
                        "UPDATE agents SET tool_profile = ?, updated_at = ? WHERE id = ? AND archived = 0 AND tool_profile = ?",
                    ).bind(&serialized).bind(&now).bind(&agent_id).bind(&previous)
                        .execute(&mut *transaction).await
                        .map_err(|error| ClawError::Database(error.to_string()))?;
                    if updated.rows_affected() != 1 {
                        return Err(ClawError::GovernanceStale {
                            proposal_id: proposal_id.clone(),
                            reason: "stored tool profile changed during application".into(),
                        });
                    }
                    #[cfg(test)]
                    tests::pause_profile_apply("after-profile-update", &namespace, &proposal_id).await;
                    let updated = sqlx::query(
                        "UPDATE governance_changes SET status = 'applied', audit_reference = ?, applied_at = ? WHERE namespace = ? AND proposal_id = ? AND status = 'approved'",
                    ).bind(format!("governance-apply:{proposal_id}")).bind(now).bind(&namespace).bind(&proposal_id)
                        .execute(&mut *transaction).await
                        .map_err(|error| ClawError::Database(error.to_string()))?;
                    if updated.rows_affected() != 1 {
                        return Err(ClawError::GovernanceStale {
                            proposal_id: proposal_id.clone(),
                            reason: "proposal changed during application".into(),
                        });
                    }
                    let applied = read_governance_proposal(&mut transaction, &namespace, &proposal_id)
                        .await?.ok_or_else(|| ClawError::NotFound(proposal_id.clone()))?;
                    Ok((applied, true))
                }.await;
                match outcome {
                    Ok((record, true)) => {
                        transaction.commit().await.map_err(|error| {
                            MemoryWriteFailure::Unknown(ClawError::Database(error.to_string()))
                        })?;
                        #[cfg(test)]
                        tests::pause_profile_apply("after-commit", &namespace, &proposal_id).await;
                        Ok(ManagementSuccess::Committed(Ok(record)))
                    }
                    result => {
                        transaction.rollback().await.map_err(|error| {
                            MemoryWriteFailure::Unknown(ClawError::Database(format!("tool profile rollback failed: {error}")))
                        })?;
                        result.map(|(record, _)| ManagementSuccess::Unwritten(Ok(record)))
                            .map_err(MemoryWriteFailure::NotCommitted)
                    }
                }
            })
        }).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claw_api::budget::StorageLimits;
    use claw_api::storage_budget::{StorageLimiter, WalDatabase};
    use claw_api::{EccCorrection, EccSignal, EccStage, GovernanceDomain};
    use claw_memory::sqlite_vfs::WalVfsDatabase;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    fn cycle(run_id: &str) -> EccCycleProjection {
        EccCycleProjection {
            cycle_id: format!("ecc:{run_id}"),
            run_id: run_id.to_string(),
            request_id: "request-ecc".to_string(),
            snapshot_fingerprint: "sha256:ecc".to_string(),
            stage: EccStage::Verified,
            score: 92,
            signals: vec![EccSignal::ReflectionIssue],
            corrections: vec![EccCorrection::ReviewLearningCandidate],
            candidate_reference: Some("sha256:candidate".to_string()),
            audit_reference: None,
            review_status: EccReviewStatus::Pending,
            observed_at: "2026-08-04T00:00:00Z".to_string(),
            corrected_at: None,
            verified_at: Some("2026-08-04T00:00:02Z".to_string()),
            closed_at: None,
            updated_at: "2026-08-04T00:00:02Z".to_string(),
            verdict: None,
            verdict_source: None,
            verdict_provenance: None,
        }
    }

    fn proposal() -> GovernanceProposal {
        GovernanceProposal {
            proposal_id: "proposal-review".to_string(),
            domain: GovernanceDomain::Prompt,
            target: "assistant".to_string(),
            summary: "proposed change".to_string(),
            before_fingerprint: "before".to_string(),
            after_fingerprint: "after".to_string(),
            requested_by: "operator".to_string(),
            status: GovernanceStatus::Proposed,
            reviewer_id: None,
            audit_reference: None,
            created_at: "2026-08-04T00:00:00Z".to_string(),
            decided_at: None,
            applied_at: None,
        }
    }

    async fn managed_fixture() -> (
        tempfile::TempDir,
        SessionManager,
        Arc<crate::storage_budget::StorageBudget>,
        WalVfsDatabase,
        PathBuf,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let memory_path = root.join("memory.sqlite3");
        let graph_path = root.join("graph.sqlite3");
        std::fs::File::create(&graph_path).unwrap();
        for name in ["memory-backups", "graph-backups", "logs"] {
            std::fs::create_dir(root.join(name)).unwrap();
        }

        // Seed through the existing unmanaged API before opening the managed pool.
        let legacy = SessionManager::open(&memory_path).await.unwrap();
        let journal: String = sqlx::query_scalar("PRAGMA journal_mode = WAL")
            .fetch_one(&legacy.pool)
            .await
            .unwrap();
        assert_eq!(journal, "wal");
        legacy
            .upsert_ecc_cycle("runtime", &cycle("operator"))
            .await
            .unwrap();
        legacy
            .upsert_ecc_cycle("runtime", &cycle("reject"))
            .await
            .unwrap();
        sqlx::query(
            "CREATE TRIGGER review_test_move_result AFTER INSERT ON governance_changes \
             WHEN NEW.proposal_id = 'committed-read-failure' \
             BEGIN UPDATE governance_changes SET proposal_id = 'committed-read-result' \
             WHERE namespace = NEW.namespace AND proposal_id = NEW.proposal_id; END",
        )
        .execute(&legacy.pool)
        .await
        .unwrap();
        legacy.close().await;
        drop(legacy);

        let (manager, ledger, vfs, memory_path) = managed_open(root).await;
        (directory, manager, ledger, vfs, memory_path)
    }

    async fn managed_open(
        root: &Path,
    ) -> (
        SessionManager,
        Arc<crate::storage_budget::StorageBudget>,
        WalVfsDatabase,
        PathBuf,
    ) {
        let memory_path = root.join("memory.sqlite3");
        let graph_path = root.join("graph.sqlite3");
        let limits = StorageLimits::default();
        let ledger = crate::storage_budget::StorageBudget::new(
            root,
            &memory_path,
            &graph_path,
            &root.join("memory-backups"),
            &root.join("graph-backups"),
            &root.join("logs"),
            limits,
        )
        .unwrap();
        let vfs = WalVfsDatabase::register(
            &memory_path,
            WalDatabase::Memory,
            limits.wal_per_database_hard_bytes,
        )
        .unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(vfs.options(SqliteConnectOptions::new().filename(&memory_path)))
            .await
            .unwrap();
        let journal: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(journal, "wal");
        let limiter: Arc<dyn StorageLimiter> = ledger.clone();
        let manager = SessionManager::from_shared_pool(pool, &limits, limiter, Some(vfs.clone()))
            .await
            .unwrap();
        manager.bind_storage_limits(limits, 30).await.unwrap();
        (manager, ledger, vfs, memory_path)
    }

    const PROFILE_KILL_ROOT: &str = "CLAW_PROFILE_APPLY_KILL_ROOT";
    const PROFILE_KILL_STAGE: &str = "CLAW_PROFILE_APPLY_KILL_STAGE";

    pub(super) async fn pause_profile_apply(stage: &str, namespace: &str, proposal_id: &str) {
        if namespace != "runtime"
            || proposal_id != "profile-crash-test"
            || std::env::var(PROFILE_KILL_STAGE).as_deref() != Ok(stage)
        {
            return;
        }
        let root = PathBuf::from(
            std::env::var_os(PROFILE_KILL_ROOT).expect("kill helper requires an isolated root"),
        );
        let mut marker = std::fs::File::create(root.join("profile-apply.marker")).unwrap();
        marker.write_all(stage.as_bytes()).unwrap();
        marker.sync_all().unwrap();
        std::future::pending::<()>().await;
    }

    #[tokio::test]
    async fn managed_profile_apply_process_kill_keeps_pair_atomic() {
        fn candidate() -> AgentToolProfile {
            let mut profile = AgentToolProfile::all();
            profile.disabled_tools.insert("file".into());
            profile
        }
        if let Some(root) = std::env::var_os(PROFILE_KILL_ROOT) {
            let (manager, _ledger, _vfs, _path) = managed_open(Path::new(&root)).await;
            manager
                .apply_approved_agent_tool_profile(
                    "runtime",
                    "profile-crash-test",
                    "profile-agent",
                    &candidate(),
                )
                .await
                .unwrap();
            panic!("kill helper did not reach its requested boundary");
        }
        for stage in ["after-profile-update", "after-commit"] {
            let (directory, manager, ledger, vfs, _path) = managed_fixture().await;
            manager
                .ensure_agent("profile-agent", "Profile test", "none")
                .await
                .unwrap();
            let before = manager
                .get_agent("profile-agent")
                .await
                .unwrap()
                .unwrap()
                .tool_profile;
            let mut proposal = proposal();
            proposal.proposal_id = "profile-crash-test".into();
            proposal.domain = GovernanceDomain::Permission;
            proposal.target = "agent:profile-agent/tool-profile".into();
            proposal.before_fingerprint = fingerprint_serializable(&before).unwrap();
            proposal.after_fingerprint = fingerprint_serializable(&candidate()).unwrap();
            manager
                .create_governance_proposal("runtime", &proposal)
                .await
                .unwrap();
            let approved = manager
                .review_governance_proposal(
                    "runtime",
                    &proposal.proposal_id,
                    GovernanceDecision::Approve,
                    "test-reviewer",
                )
                .await
                .unwrap();
            assert_ledger_settled(&ledger).await;
            manager.close().await;
            drop(manager);
            drop(vfs);
            drop(ledger);
            let child_log =
                std::fs::File::create(directory.path().join("profile-child.log")).unwrap();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "session::review::tests::managed_profile_apply_process_kill_keeps_pair_atomic",
                    "--nocapture",
                ])
                .env(PROFILE_KILL_ROOT, directory.path())
                .env(PROFILE_KILL_STAGE, stage)
                .stdout(child_log.try_clone().unwrap())
                .stderr(child_log)
                .spawn()
                .unwrap();
            let marker = directory.path().join("profile-apply.marker");
            let started = std::time::Instant::now();
            let mut reached = false;
            while started.elapsed() < std::time::Duration::from_secs(5) {
                if std::fs::read(&marker).is_ok_and(|data| data == stage.as_bytes()) {
                    reached = true;
                    break;
                }
                if child.try_wait().unwrap().is_some() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            let killed = child.kill();
            let exited = child.wait();
            assert!(
                reached,
                "child missed {stage}: {}",
                std::fs::read_to_string(directory.path().join("profile-child.log")).unwrap()
            );
            killed.unwrap();
            assert!(!exited.unwrap().success());
            for reopen in 0..2 {
                let (manager, ledger, vfs, _path) = managed_open(directory.path()).await;
                let actual = manager
                    .get_agent("profile-agent")
                    .await
                    .unwrap()
                    .unwrap()
                    .tool_profile;
                let record = manager
                    .get_governance_proposal("runtime", &proposal.proposal_id)
                    .await
                    .unwrap()
                    .unwrap();
                if stage == "after-commit" {
                    assert_eq!(actual, candidate(), "reopen {reopen}");
                    assert_eq!(record.status, GovernanceStatus::Applied);
                    assert!(record.applied_at.is_some());
                } else {
                    assert_eq!(actual, before, "reopen {reopen}");
                    assert_eq!(record, approved);
                }
                let status = ledger.status().await.unwrap();
                assert!(
                    status.reservations > 0 && status.reserved_bytes > 0,
                    "kill before receipt settlement must preserve unknown WAL work: {status:?}"
                );
                manager.close().await;
                drop(manager);
                drop(vfs);
                drop(ledger);
            }
        }
    }

    async fn assert_ledger_settled(ledger: &crate::storage_budget::StorageBudget) {
        let status = ledger.status().await.unwrap();
        assert_eq!(status.reservations, 0, "{status:?}");
        assert_eq!(status.reserved_bytes, 0, "{status:?}");
        assert!(ledger.request_tail_owners().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_ecc_review_preserves_verdict_and_settles_real_ledger() {
        let (_directory, manager, ledger, _vfs, memory_path) = managed_fixture().await;
        assert_ledger_settled(&ledger).await;

        let wal_path = PathBuf::from(format!("{}-wal", memory_path.display()));
        let before = std::fs::read(&wal_path).unwrap_or_default();
        let error = manager.upsert_ecc_cycle("runtime", &cycle("unowned")).await;
        assert!(
            matches!(error, Err(ClawError::Execution(message)) if message.contains("unavailable") && message.contains("identity"))
        );
        assert_eq!(std::fs::read(&wal_path).unwrap_or_default(), before);
        assert!(
            manager
                .get_ecc_cycle("runtime", "unowned")
                .await
                .unwrap()
                .is_none()
        );
        assert_ledger_settled(&ledger).await;

        let cycle_id = "ecc:operator";
        assert!(matches!(
            manager
                .review_ecc_cycle("runtime", cycle_id, EccReviewDecision::Approve)
                .await,
            Err(ClawError::PermissionDenied(_))
        ));
        assert_eq!(
            manager
                .get_ecc_cycle("runtime", "operator")
                .await
                .unwrap()
                .unwrap()
                .review_status,
            EccReviewStatus::Pending
        );
        let action = ActionSummary {
            run_id: "graph:run-9".to_string(),
            action_id: "action-9".to_string(),
            tool_name: "robot_control".to_string(),
            reason: "operator observed completion".to_string(),
        };
        let adjudicated = manager
            .adjudicate_ecc_cycle("runtime", cycle_id, &action, true)
            .await
            .unwrap();
        assert_eq!(
            adjudicated.verdict.as_deref(),
            Some(ecc_verdict::OPERATOR_SUCCESS)
        );
        let evidence: serde_json::Value =
            serde_json::from_str(adjudicated.verdict_provenance.as_deref().unwrap()).unwrap();
        assert_eq!(evidence[0]["run_id"], action.run_id.as_str());
        assert_eq!(evidence[0]["action_id"], action.action_id.as_str());
        assert!(evidence[0]["ack_stage"].is_null());
        assert!(matches!(
            manager
                .adjudicate_ecc_cycle("runtime", cycle_id, &action, false)
                .await,
            Err(ClawError::PermissionDenied(_))
        ));
        let reviewed = manager
            .review_ecc_cycle("runtime", cycle_id, EccReviewDecision::Approve)
            .await
            .unwrap();
        assert_eq!(reviewed.review_status, EccReviewStatus::Approved);
        assert_eq!(
            manager
                .review_ecc_cycle("runtime", cycle_id, EccReviewDecision::Approve)
                .await
                .unwrap()
                .review_status,
            EccReviewStatus::Approved
        );
        assert!(matches!(
            manager
                .review_ecc_cycle("runtime", cycle_id, EccReviewDecision::Reject)
                .await,
            Err(ClawError::IdempotencyConflict { .. })
        ));
        assert_eq!(
            manager
                .review_ecc_cycle("runtime", "ecc:reject", EccReviewDecision::Reject)
                .await
                .unwrap()
                .review_status,
            EccReviewStatus::Rejected
        );
        let after = std::fs::read(&wal_path).unwrap();
        assert_ne!(
            after, before,
            "committed reviews must change the WAL contents"
        );
        assert_eq!(
            ledger.status().await.unwrap().memory_wal_bytes,
            after.len() as u64
        );
        assert_ledger_settled(&ledger).await;
        manager.close().await;
    }

    #[tokio::test]
    async fn managed_governance_review_preserves_state_and_settles_real_ledger() {
        let (_directory, manager, ledger, _vfs, _memory_path) = managed_fixture().await;
        let proposal = proposal();
        let mut oversized = proposal.clone();
        oversized.summary = "x".repeat(256 * 1024 + 1);
        assert!(matches!(
            manager
                .create_governance_proposal("runtime", &oversized)
                .await,
            Err(ClawError::ResourceLimit(_))
        ));
        assert!(
            manager
                .get_governance_proposal("runtime", &proposal.proposal_id)
                .await
                .unwrap()
                .is_none()
        );
        assert_ledger_settled(&ledger).await;
        assert_eq!(
            manager
                .create_governance_proposal("runtime", &proposal)
                .await
                .unwrap()
                .status,
            GovernanceStatus::Proposed
        );
        assert!(matches!(
            manager
                .create_governance_proposal("runtime", &proposal)
                .await,
            Err(ClawError::IdempotencyConflict { .. })
        ));
        assert!(matches!(
            manager
                .mark_governance_applied("runtime", &proposal.proposal_id, "after")
                .await,
            Err(ClawError::GovernanceStale { .. })
        ));
        assert!(matches!(
            manager
                .review_governance_proposal(
                    "runtime",
                    &proposal.proposal_id,
                    GovernanceDecision::Approve,
                    " "
                )
                .await,
            Err(ClawError::Config(_))
        ));
        let approved = manager
            .review_governance_proposal(
                "runtime",
                &proposal.proposal_id,
                GovernanceDecision::Approve,
                " reviewer ",
            )
            .await
            .unwrap();
        assert_eq!(approved.status, GovernanceStatus::Approved);
        assert_eq!(approved.reviewer_id.as_deref(), Some("reviewer"));
        assert!(matches!(
            manager
                .mark_governance_applied("runtime", &proposal.proposal_id, "wrong")
                .await,
            Err(ClawError::GovernanceStale { .. })
        ));
        assert_eq!(
            manager
                .get_governance_proposal("runtime", &proposal.proposal_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            GovernanceStatus::Approved
        );
        let applied = manager
            .mark_governance_applied("runtime", &proposal.proposal_id, "after")
            .await
            .unwrap();
        assert_eq!(applied.status, GovernanceStatus::Applied);
        assert_eq!(
            manager
                .mark_governance_applied("runtime", &proposal.proposal_id, "after")
                .await
                .unwrap()
                .status,
            GovernanceStatus::Applied
        );
        assert!(matches!(
            manager
                .review_governance_proposal(
                    "runtime",
                    &proposal.proposal_id,
                    GovernanceDecision::Reject,
                    "reviewer"
                )
                .await,
            Err(ClawError::IdempotencyConflict { .. })
        ));
        let mut moved_result = proposal.clone();
        moved_result.proposal_id = "committed-read-failure".to_string();
        assert!(matches!(
            manager
                .create_governance_proposal("runtime", &moved_result)
                .await,
            Err(ClawError::Execution(message)) if message.contains("committed")
        ));
        assert!(
            manager
                .get_governance_proposal("runtime", &moved_result.proposal_id)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            manager
                .get_governance_proposal("runtime", "committed-read-result")
                .await
                .unwrap()
                .unwrap()
                .status,
            GovernanceStatus::Proposed
        );
        assert_ledger_settled(&ledger).await;
        manager.close().await;
    }
}
