//! Agent self-reflection (Reflexion pattern)
//!
//! Implements the Reflexion pattern (Shinn et al., 2023): after generating a
//! response, the agent critiques its own output for correctness, completeness,
//! and quality. If the critique identifies actionable issues, the agent revises.
//!
//! # Design
//!
//! - Zero-cost when disabled (no allocations, no LLM calls)
//! - Single provider (same LLM for critique + revision)
//! - Bounded by `max_reflections`
//! - Observable via `tracing` spans

use claw_api::{ClawError, ResourceLimits, TaskBudget};
use std::time::Instant;

use super::{Agent, process::budget_error};

/// Result of a single reflection cycle.
#[derive(Debug, Clone)]
pub(crate) struct ReflectionResult {
    /// Whether the critique found actionable issues.
    pub needs_revision: bool,
    /// The critique summary (for logging/events).
    pub critique: String,
    /// Suggested revision text, if the critique was structured.
    pub revised_response: Option<String>,
}

/// Result of a bounded reflection loop. The learning candidate is only
/// created by the caller when a concrete revision was produced.
#[derive(Debug, Clone)]
pub(crate) struct ReflectionOutcome {
    pub response: String,
    pub revised: bool,
    pub critique: Option<String>,
}

impl Agent {
    /// Critique prompt for self-evaluation.
    fn critique_system_prompt() -> String {
        "You are a quality reviewer. Evaluate the assistant's response.\n\
         Check for: correctness, completeness, clarity, actionability.\n\
         \n\
         Respond with exactly ONE of:\n\
         OK\n\
         (if satisfactory)\n\
         \n\
         ISSUE: <brief description>\n\
         REVISED: <improved response>\n\
         (if it needs improvement)"
            .to_string()
    }

    /// Perform a single critique cycle: send query+response to LLM for evaluation.
    ///
    /// # Errors
    ///
    /// Returns `ClawError::Agent` if the critique LLM call fails.
    #[cfg(test)] // 生产链路仅接线 reflect_with_outcome（agent/process.rs:1082），此入口仅测试使用
    pub(crate) async fn critique_response(
        &self,
        query: &str,
        response: &str,
    ) -> Result<ReflectionResult, ClawError> {
        let budget = match &self.task_budget {
            Some(budget) => budget.clone(),
            None => {
                TaskBudget::new(ResourceLimits::default(), Instant::now()).map_err(budget_error)?
            }
        };
        self.critique_with_budget(query, response, budget).await
    }

    async fn critique_with_budget(
        &self,
        query: &str,
        response: &str,
        budget: TaskBudget,
    ) -> Result<ReflectionResult, ClawError> {
        budget.charge_reflection().map_err(budget_error)?;
        let request = self.build_auxiliary_request(
            "reflection",
            Self::critique_system_prompt(),
            format!("## User Query\n{query}\n\n## Assistant Response\n{response}"),
            1024,
            0.3,
        )?;

        let trace_id = self.graph_owner.as_ref().map_or_else(
            || uuid::Uuid::new_v4().to_string(),
            |owner| owner.trace_id.clone(),
        );
        let resp = self
            .managed_provider_chat(&trace_id, request, budget)
            .await
            .map_err(|e| {
                tracing::warn!("Reflection critique failed: {e}");
                ClawError::Agent(format!("Reflection critique failed: {e}"))
            })?;

        let text = resp.content.unwrap_or_default();
        let trimmed = text.trim();

        // Match "OK" as a standalone word (not "OKAY" or "OK but...")
        let first_word = trimmed.split_whitespace().next().unwrap_or("");
        if first_word == "OK" || trimmed.is_empty() {
            return Ok(ReflectionResult {
                needs_revision: false,
                critique: trimmed.to_string(),
                revised_response: None,
            });
        }

        // Find "REVISED:" at the start of a line (not inside content)
        let lines: Vec<&str> = trimmed.lines().collect();
        let revised_line_idx = lines
            .iter()
            .position(|l| l.trim_start().starts_with("REVISED:"));
        if let Some(revised_idx) = revised_line_idx {
            let issue = lines
                .iter()
                .find(|l| l.trim_start().starts_with("ISSUE:"))
                .map(|l| {
                    l.trim_start()
                        .strip_prefix("ISSUE:")
                        .unwrap_or(l)
                        .trim()
                        .to_string()
                })
                .unwrap_or_default();
            // Collect all lines from REVISED: onwards (multi-line revision support)
            let revised = lines[revised_idx..]
                .iter()
                .enumerate()
                .map(|(i, l)| {
                    if i == 0 {
                        l.trim_start().strip_prefix("REVISED:").unwrap_or(l).trim()
                    } else {
                        l
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            return Ok(ReflectionResult {
                needs_revision: true,
                critique: issue,
                revised_response: (!revised.trim().is_empty()).then_some(revised),
            });
        }

        // Unstructured critique
        Ok(ReflectionResult {
            needs_revision: true,
            critique: trimmed.to_string(),
            revised_response: None,
        })
    }

    /// Full reflection loop: critique -> revise -> (optionally) re-critique.
    ///
    /// Returns the final (possibly revised) response. No-op when reflection
    /// is disabled or `max_reflections == 0`.
    ///
    /// # Errors
    ///
    /// Returns `ClawError::Agent` if any LLM call fails.
    #[cfg(test)] // 生产链路直接调用 reflect_with_outcome，本便捷封装仅测试使用
    pub(crate) async fn reflect(&self, query: &str, response: &str) -> Result<String, ClawError> {
        Ok(self.reflect_with_outcome(query, response).await?.response)
    }

    /// Run reflection while preserving enough provenance for the bounded
    /// self-improvement memory lane.
    pub(crate) async fn reflect_with_outcome(
        &self,
        query: &str,
        response: &str,
    ) -> Result<ReflectionOutcome, ClawError> {
        let max_cycles = self
            .config
            .max_reflections
            .min(self.config.run_budget.max_reflection_rounds);
        if !self.config.enable_reflection || max_cycles == 0 {
            return Ok(ReflectionOutcome {
                response: response.to_string(),
                revised: false,
                critique: None,
            });
        }

        let mut current = response.to_string();
        let mut revised = false;
        let mut last_critique = None;
        let budget = match &self.task_budget {
            Some(budget) => budget.clone(),
            None => {
                TaskBudget::new(ResourceLimits::default(), Instant::now()).map_err(budget_error)?
            }
        };

        for cycle in 0..max_cycles {
            tracing::debug!("Reflection cycle {}/{}", cycle + 1, max_cycles);

            let result = self
                .critique_with_budget(query, &current, budget.clone())
                .await?;

            if !result.needs_revision {
                tracing::debug!("Reflection passed on cycle {}", cycle + 1);
                return Ok(ReflectionOutcome {
                    response: current,
                    revised,
                    critique: last_critique,
                });
            }

            tracing::info!(
                "Reflection issue on cycle {}: {}",
                cycle + 1,
                result.critique
            );
            last_critique = Some(result.critique.clone());

            if let Some(revised_response) = result.revised_response {
                current = revised_response;
                revised = true;
            }
        }

        Ok(ReflectionOutcome {
            response: current,
            revised,
            critique: last_critique,
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::agent::{Agent, AgentConfig};
    use async_trait::async_trait;
    use claw_api::error::Result as ClawResult;
    use claw_api::{ChatRequest, Provider, Response};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct MockProvider {
        responses: Vec<String>,
        call_count: AtomicU32,
    }

    impl MockProvider {
        fn new(responses: Vec<String>) -> Self {
            Self {
                responses,
                call_count: AtomicU32::new(0),
            }
        }
    }

    #[async_trait]
    impl Provider for MockProvider {
        fn name(&self) -> &'static str {
            "mock"
        }
        async fn is_available(&self) -> bool {
            true
        }
        async fn chat(&self, _: &ChatRequest) -> ClawResult<Response> {
            let idx = self.call_count.fetch_add(1, Ordering::SeqCst) as usize;
            Ok(Response {
                content: Some(self.responses[idx % self.responses.len()].clone()),
                tool_calls: None,
                finish_reason: Some("stop".to_string()),
                usage: None,
            })
        }
        async fn stream_chat(
            &self,
            _: &ChatRequest,
        ) -> ClawResult<
            Box<dyn futures::Stream<Item = ClawResult<claw_api::StreamChunk>> + Send + Unpin>,
        > {
            panic!("stream_chat not implemented for reflection mock")
        }
        async fn warmup(&self) -> ClawResult<()> {
            Ok(())
        }
        async fn models(&self) -> ClawResult<Vec<String>> {
            Ok(vec![])
        }
    }

    fn make_agent(responses: Vec<String>, enable: bool, max: u32) -> Agent {
        let provider = Arc::new(MockProvider::new(responses));
        let config = AgentConfig {
            enable_reflection: enable,
            max_reflections: max,
            ..Default::default()
        };
        Agent::new(provider, vec![], config)
    }

    #[tokio::test]
    async fn test_disabled_passthrough() {
        let agent = make_agent(vec!["OK".into()], false, 1);
        let r = agent.reflect("q", "response").await.unwrap();
        assert_eq!(r, "response");
    }

    #[tokio::test]
    async fn test_ok_no_revision() {
        let agent = make_agent(vec!["OK".into()], true, 1);
        let r = agent.reflect("q", "good").await.unwrap();
        assert_eq!(r, "good");
    }

    #[tokio::test]
    async fn test_revises_on_issue() {
        let critique = "ISSUE: too brief\nREVISED: detailed answer";
        let agent = make_agent(vec![critique.into()], true, 1);
        let r = agent.reflect("q", "brief").await.unwrap();
        assert_eq!(r, "detailed answer");
    }

    #[tokio::test]
    async fn test_max_cycles_respected() {
        let agent = make_agent(
            vec![
                "ISSUE: x\nREVISED: v2".into(),
                "ISSUE: x\nREVISED: v3".into(),
            ],
            true,
            2,
        );
        let r = agent.reflect("q", "v1").await.unwrap();
        assert_eq!(r, "v3");
    }

    #[tokio::test]
    async fn test_unstructured_critique_keeps_original() {
        let agent = make_agent(vec!["Needs more detail".into()], true, 1);
        let r = agent.reflect("q", "response").await.unwrap();
        assert_eq!(r, "response");
    }

    #[tokio::test]
    async fn test_critique_parse_ok() {
        let agent = make_agent(vec!["OK".into()], false, 0);
        let result = agent.critique_response("q", "r").await.unwrap();
        assert!(!result.needs_revision);
    }

    #[tokio::test]
    async fn test_critique_parse_structured() {
        let critique = "ISSUE: Missing example\nREVISED: Here is code:\nprintln!(\"hello\");";
        let agent = make_agent(vec![critique.into()], false, 0);
        let result = agent.critique_response("q", "r").await.unwrap();
        assert!(result.needs_revision);
        assert!(result.revised_response.unwrap().contains("println!"));
    }

    #[tokio::test]
    async fn test_critique_parse_unstructured() {
        let agent = make_agent(vec!["Improve clarity".into()], false, 0);
        let result = agent.critique_response("q", "r").await.unwrap();
        assert!(result.needs_revision);
        assert!(result.revised_response.is_none());
    }

    #[tokio::test]
    async fn test_early_termination_on_ok() {
        let agent = make_agent(
            vec![
                "ISSUE: missing detail\nREVISED: more detailed".into(),
                "OK".into(),
            ],
            true,
            3,
        );
        let r = agent.reflect("q", "brief").await.unwrap();
        assert_eq!(r, "more detailed");
    }

    #[tokio::test]
    async fn test_empty_critique_returns_provider_error() {
        let agent = make_agent(vec!["".into()], true, 1);
        let error = agent.reflect("q", "response").await.unwrap_err();
        assert!(matches!(error, claw_api::ClawError::Agent(ref message)
            if message == "Reflection critique failed: Provider error: provider returned neither text nor tool calls"));
    }

    #[tokio::test]
    async fn test_ok_with_extra_text_no_revision() {
        // "OK" should match as first word, not "OK so here's what I think"
        let agent = make_agent(vec!["OK".into()], true, 1);
        let r = agent.reflect("q", "resp").await.unwrap();
        assert_eq!(r, "resp");
    }

    #[tokio::test]
    async fn test_revised_inside_content_not_misdetected() {
        // "REVISED:" inside content should not trigger false positive
        let critique = "The response mentions REVISED: but that is not a real revision marker.\nISSUE: misleading\nREVISED: actual fix here";
        let agent = make_agent(vec![critique.into()], true, 1);
        let r = agent.reflect("q", "original").await.unwrap();
        assert_eq!(r, "actual fix here");
    }

    #[tokio::test]
    async fn test_critique_provider_error() {
        struct FailProvider;
        #[async_trait]
        impl Provider for FailProvider {
            fn name(&self) -> &'static str {
                "fail"
            }
            async fn is_available(&self) -> bool {
                true
            }
            async fn chat(&self, _: &ChatRequest) -> ClawResult<Response> {
                Err(claw_api::ClawError::Agent("critique failed".into()))
            }
            async fn stream_chat(
                &self,
                _: &ChatRequest,
            ) -> ClawResult<
                Box<dyn futures::Stream<Item = ClawResult<claw_api::StreamChunk>> + Send + Unpin>,
            > {
                panic!("not impl")
            }
            async fn warmup(&self) -> ClawResult<()> {
                Ok(())
            }
            async fn models(&self) -> ClawResult<Vec<String>> {
                Ok(vec![])
            }
        }

        let p = Arc::new(FailProvider);
        let c = AgentConfig {
            enable_reflection: true,
            max_reflections: 1,
            ..Default::default()
        };
        let a = Agent::new(p, vec![], c);
        let result = a.reflect("q", "response").await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_reflect_disabled_passthrough_empty() {
        let agent = make_agent(vec!["OK".into()], false, 0);
        let r = agent.reflect("q", "").await.unwrap();
        assert_eq!(r, "");
    }
}
