//! Skill model-call wrapper — the single model entry point for skill
//! executors.
//!
//! A skill executor that drives the model must fence every response against
//! two volatile facts before the response is parsed or acted on:
//!
//! 1. the thread's request version — a newer request that claimed the same
//!    thread supersedes everything issued under the older version;
//! 2. the skill deadline — a host-configured per-call limit from
//!    `SkillSourceConfig::timeout_ms` that expires earlier than the task
//!    budget's own deadline.
//!
//! The call body reuses [`Agent::managed_provider_chat`], so the task
//! budget's `timeout_at` still terminates a provider worker that runs past
//! its deadline and releases its admission permits. A response that arrives
//! after either fence moved is discarded with a typed reason: the caller
//! logs it and settles the step as a failure — no retry, no state write, no
//! tool dispatch — and, because the wrapper returns before handing the
//! response over, a discarded response is never parsed.

use super::Agent;
use claw_api::{ChatRequest, ClawError, Response, TaskBudget};
use std::time::Instant;

/// Typed reason a skill model call returned nothing consumable.
#[derive(Debug)]
pub enum SkillModelDiscard {
    /// The task budget's provider deadline expired before the response
    /// arrived. The underlying error is the budget-vocabulary error the
    /// managed call produced (worker terminated, permits released).
    Timeout(ClawError),
    /// A newer request claimed the thread between the call's issue and its
    /// completion; the response was discarded unparsed.
    VersionMismatch {
        /// Version read when the call was issued.
        issued: u64,
        /// Version observed when the response arrived.
        current: u64,
    },
    /// The skill deadline passed before or during the call. Distinct from
    /// [`SkillModelDiscard::Timeout`]: the task budget still had room, so
    /// this is the skill source's own fence firing.
    DeadlineExceeded,
}

impl SkillModelDiscard {
    /// The log-safe reason string used by callers that settle a step as
    /// failed without retrying.
    #[must_use]
    pub fn reason(&self) -> String {
        match self {
            Self::Timeout(error) => format!("timeout: {error}"),
            Self::VersionMismatch { issued, current } => {
                format!("version mismatch: issued {issued}, current {current}")
            }
            Self::DeadlineExceeded => "skill deadline exceeded".to_string(),
        }
    }
}

impl Agent {
    /// The single model entry point for skill executors.
    ///
    /// `version_at_selection` is the thread version the executor observed
    /// when it selected the skill; a version the thread has already left by
    /// the time this call is issued refuses to reach the provider at all.
    /// `skill_deadline` is the host-configured skill deadline; `None` keeps
    /// only the task budget's own deadline. On success the response is
    /// returned unparsed — the caller's parse step runs only after both
    /// fences held.
    ///
    /// # Errors
    ///
    /// Returns [`SkillModelDiscard`] for the typed fences; the underlying
    /// provider/budget errors stay inside [`SkillModelDiscard::Timeout`].
    // 七个参数各自承载独立语义（身份、观测版本、预算、期限）；结构体只会把
    // 参数从签名搬进字段，两个调用点（含测试）不会因此更可读。
    #[allow(clippy::too_many_arguments)]
    pub async fn managed_skill_model_call(
        &self,
        trace_id: &str,
        thread_id: &str,
        version_at_selection: u64,
        request: ChatRequest,
        budget: TaskBudget,
        skill_deadline: Option<Instant>,
    ) -> Result<Response, SkillModelDiscard> {
        // Pre-flight fence: a deadline that already passed, or a version the
        // thread has already left, must not reach the provider at all.
        if skill_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err(SkillModelDiscard::DeadlineExceeded);
        }
        let clock = self.task_versions.as_ref().ok_or_else(|| {
            SkillModelDiscard::Timeout(ClawError::Execution(
                "skill model call requires the shared task version clock".to_string(),
            ))
        })?;
        let current = clock.current(thread_id);
        if current != version_at_selection {
            return Err(SkillModelDiscard::VersionMismatch {
                issued: version_at_selection,
                current,
            });
        }
        let issued = current;
        let response = self
            .managed_provider_chat(trace_id, request, budget)
            .await
            .map_err(SkillModelDiscard::Timeout)?;
        // Post-completion fences, before the caller parses the response.
        let current = clock.current(thread_id);
        if current != issued {
            return Err(SkillModelDiscard::VersionMismatch { issued, current });
        }
        if skill_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err(SkillModelDiscard::DeadlineExceeded);
        }
        Ok(response)
    }
}
