//! Explicit model-role routing and hard run-budget contracts.
//!
//! These contracts are intentionally provider-neutral. A runtime lease copies
//! the plan before a run starts; configuration updates therefore cannot mutate
//! an active run's model or budget.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Semantic role used by one agent run.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ModelRole {
    Primary,
    Planner,
    Executor,
    FastAuxiliary,
    Summarizer,
    Reviewer,
}

/// Explicit provider/model capabilities and per-role ceilings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelRoleProfile {
    pub role: ModelRole,
    pub provider: String,
    pub model: String,
    pub context_window: usize,
    pub completion_reserve: usize,
    #[serde(default)]
    pub supports_tools: bool,
    #[serde(default)]
    pub supports_multimodal: bool,
    pub timeout_ms: u64,
    pub max_concurrency: usize,
    pub max_calls_per_turn: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_role: Option<ModelRole>,
}

impl ModelRoleProfile {
    /// Validate a profile before it is admitted into a runtime lease.
    pub fn validate(&self) -> Result<(), String> {
        if self.provider.trim().is_empty() || self.model.trim().is_empty() {
            return Err("model role provider and model must not be empty".to_string());
        }
        if self.context_window == 0 || self.completion_reserve == 0 {
            return Err("model role context and completion reserve must be positive".to_string());
        }
        if self.completion_reserve >= self.context_window {
            return Err("model role completion reserve must fit inside context window".to_string());
        }
        if self.timeout_ms == 0 || self.max_concurrency == 0 || self.max_calls_per_turn == 0 {
            return Err("model role limits must be positive".to_string());
        }
        Ok(())
    }

    /// Input-token budget left after reserving the completion.
    #[must_use]
    pub fn input_budget(&self) -> usize {
        self.context_window.saturating_sub(self.completion_reserve)
    }
}

/// Immutable role plan captured by a request-owned runtime lease.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelRolePlan {
    #[serde(default)]
    profiles: BTreeMap<ModelRole, ModelRoleProfile>,
}

impl ModelRolePlan {
    /// Add or replace one role before the plan is frozen.
    pub fn insert(&mut self, profile: ModelRoleProfile) -> Result<(), String> {
        profile.validate()?;
        self.profiles.insert(profile.role, profile);
        Ok(())
    }

    /// Return a role profile from the frozen plan.
    #[must_use]
    pub fn get(&self, role: ModelRole) -> Option<&ModelRoleProfile> {
        self.profiles.get(&role)
    }

    /// Validate cross-role fallback references.
    pub fn validate(&self) -> Result<(), String> {
        for profile in self.profiles.values() {
            profile.validate()?;
            if let Some(fallback) = profile.fallback_role {
                if !self.profiles.contains_key(&fallback) {
                    return Err(format!(
                        "model role {:?} fallback {:?} is not configured",
                        profile.role, fallback
                    ));
                }
                if fallback == profile.role {
                    return Err(format!(
                        "model role {:?} cannot fall back to itself",
                        profile.role
                    ));
                }
            }
        }
        Ok(())
    }

    /// Stable ordered view used for a lease fingerprint and diagnostics.
    #[must_use]
    pub fn profiles(&self) -> &BTreeMap<ModelRole, ModelRoleProfile> {
        &self.profiles
    }
}

/// Hard per-run resource budget.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunBudget {
    pub max_provider_calls: u32,
    pub max_tool_calls: usize,
    pub max_tool_output_bytes: usize,
    pub max_concurrent_tools: usize,
    pub max_reflection_rounds: u32,
    pub max_compactions: u32,
    pub max_duration_ms: u64,
}

impl Default for RunBudget {
    fn default() -> Self {
        Self {
            max_provider_calls: 10,
            max_tool_calls: 64,
            max_tool_output_bytes: 16 * 1024 * 1024,
            max_concurrent_tools: 4,
            max_reflection_rounds: 8,
            max_compactions: 8,
            max_duration_ms: 5 * 60 * 1000,
        }
    }
}

impl RunBudget {
    /// Reject zero limits, which otherwise create ambiguous “run forever” or
    /// “run never” behavior at call sites.
    pub fn validate(&self) -> Result<(), String> {
        if self.max_provider_calls == 0
            || self.max_tool_calls == 0
            || self.max_tool_output_bytes == 0
            || self.max_concurrent_tools == 0
            || self.max_duration_ms == 0
        {
            return Err("run budget limits must be positive".to_string());
        }
        Ok(())
    }

    /// Create zeroed usage counters for one run.
    #[must_use]
    pub fn usage(&self) -> RunBudgetUsage {
        RunBudgetUsage::default()
    }
}

/// Monotonic counters associated with one [`RunBudget`].
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunBudgetUsage {
    pub provider_calls: u32,
    pub tool_calls: usize,
    pub tool_output_bytes: usize,
    pub reflection_rounds: u32,
    pub compactions: u32,
    pub elapsed_ms: u64,
}

/// Dimension that interrupted a budgeted run.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunBudgetDimension {
    ProviderCalls,
    ToolCalls,
    ToolOutputBytes,
    ReflectionRounds,
    Compactions,
    Duration,
}

/// Structured, non-retryable budget interruption.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunBudgetExceeded {
    pub dimension: RunBudgetDimension,
    pub limit: u64,
    pub used: u64,
}

impl std::fmt::Display for RunBudgetExceeded {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "run budget exhausted for {:?}: used {}, limit {}",
            self.dimension, self.used, self.limit
        )
    }
}

impl std::error::Error for RunBudgetExceeded {}

impl RunBudgetUsage {
    fn check(
        dimension: RunBudgetDimension,
        used: u64,
        limit: u64,
    ) -> Result<(), RunBudgetExceeded> {
        if used >= limit {
            Err(RunBudgetExceeded {
                dimension,
                limit,
                used,
            })
        } else {
            Ok(())
        }
    }

    pub fn consume_provider_call(&mut self, budget: &RunBudget) -> Result<(), RunBudgetExceeded> {
        Self::check(
            RunBudgetDimension::ProviderCalls,
            u64::from(self.provider_calls),
            u64::from(budget.max_provider_calls),
        )?;
        self.provider_calls = self.provider_calls.saturating_add(1);
        Ok(())
    }

    pub fn consume_tool_calls(
        &mut self,
        count: usize,
        budget: &RunBudget,
    ) -> Result<(), RunBudgetExceeded> {
        let next = self.tool_calls.saturating_add(count);
        if next > budget.max_tool_calls {
            return Err(RunBudgetExceeded {
                dimension: RunBudgetDimension::ToolCalls,
                limit: budget.max_tool_calls as u64,
                used: next as u64,
            });
        }
        self.tool_calls = next;
        Ok(())
    }

    pub fn record_tool_output(
        &mut self,
        bytes: usize,
        budget: &RunBudget,
    ) -> Result<(), RunBudgetExceeded> {
        let next = self.tool_output_bytes.saturating_add(bytes);
        if next > budget.max_tool_output_bytes {
            return Err(RunBudgetExceeded {
                dimension: RunBudgetDimension::ToolOutputBytes,
                limit: budget.max_tool_output_bytes as u64,
                used: next as u64,
            });
        }
        self.tool_output_bytes = next;
        Ok(())
    }

    pub fn record_reflection(&mut self, budget: &RunBudget) -> Result<(), RunBudgetExceeded> {
        Self::check(
            RunBudgetDimension::ReflectionRounds,
            u64::from(self.reflection_rounds),
            u64::from(budget.max_reflection_rounds),
        )?;
        self.reflection_rounds = self.reflection_rounds.saturating_add(1);
        Ok(())
    }

    pub fn record_compaction(&mut self, budget: &RunBudget) -> Result<(), RunBudgetExceeded> {
        Self::check(
            RunBudgetDimension::Compactions,
            u64::from(self.compactions),
            u64::from(budget.max_compactions),
        )?;
        self.compactions = self.compactions.saturating_add(1);
        Ok(())
    }

    pub fn record_elapsed(
        &mut self,
        elapsed_ms: u64,
        budget: &RunBudget,
    ) -> Result<(), RunBudgetExceeded> {
        self.elapsed_ms = self.elapsed_ms.saturating_add(elapsed_ms);
        if self.elapsed_ms > budget.max_duration_ms {
            return Err(RunBudgetExceeded {
                dimension: RunBudgetDimension::Duration,
                limit: budget.max_duration_ms,
                used: self.elapsed_ms,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(role: ModelRole) -> ModelRoleProfile {
        ModelRoleProfile {
            role,
            provider: "test".to_string(),
            model: "model".to_string(),
            context_window: 4096,
            completion_reserve: 512,
            supports_tools: true,
            supports_multimodal: false,
            timeout_ms: 1000,
            max_concurrency: 1,
            max_calls_per_turn: 2,
            fallback_role: None,
        }
    }

    #[test]
    fn role_plan_rejects_missing_fallback() {
        let mut plan = ModelRolePlan::default();
        let mut primary = profile(ModelRole::Primary);
        primary.fallback_role = Some(ModelRole::FastAuxiliary);
        plan.insert(primary).expect("profile valid");
        assert!(plan.validate().is_err());
    }

    #[test]
    fn usage_reports_structured_tool_budget_interrupt() {
        let budget = RunBudget {
            max_tool_calls: 1,
            ..RunBudget::default()
        };
        let mut usage = budget.usage();
        usage.consume_tool_calls(1, &budget).expect("first call");
        let error = usage
            .consume_tool_calls(1, &budget)
            .expect_err("second call");
        assert_eq!(error.dimension, RunBudgetDimension::ToolCalls);
        assert_eq!(error.limit, 1);
    }
}
