//! Framework-independent desktop runtime services shared by GUI frontends.
//!
//! This module owns GUI startup and durable run operations. Frontends adapt
//! these results to their event and rendering systems; they do not assemble a
//! second runtime or implement provider execution.

use claw_api::{ClawError, CommandRequest, ContentPart, Provider, RunSnapshot, RuntimeErrorInfo};
use claw_config::Config;
use claw_runtime::{
    RunStartError, RuntimeController, RuntimeFacade, RuntimeProfile, RuntimeServices,
};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

const MAX_GUI_MESSAGE_BYTES: usize = 1024 * 1024;

#[cfg(any(test, debug_assertions))]
fn development_workspace_root(manifest_dir: &Path) -> Option<PathBuf> {
    manifest_dir.ancestors().nth(2).map(Path::to_path_buf)
}

/// Use the workspace root in development and the startup directory in release builds.
pub fn runtime_config_root() -> std::io::Result<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(root) = development_workspace_root(Path::new(env!("CARGO_MANIFEST_DIR"))) {
        return Ok(root);
    }

    std::env::current_dir()
}

/// Shared application runtime used by native GUI adapters.
pub struct GuiRuntime {
    facade: Arc<RuntimeFacade>,
    closing: AtomicBool,
}

/// Result of admitting or replaying a durable GUI run.
pub struct StartedRun {
    /// Identity of the original run, including on replay.
    pub run_id: String,
    /// Replayed runs do not publish a new admission event, so adapters must
    /// forward this durable snapshot through their normal projection channel.
    pub replay_snapshot: Option<RunSnapshot>,
}

/// Core runtime error and the admission result of this invocation.
///
/// A rejection cannot disprove a durable claim from an earlier lost reply.
#[derive(Debug, Serialize)]
pub struct RunAdmissionError {
    /// Error details reported by Claw.
    #[serde(flatten)]
    pub error: RuntimeErrorInfo,
    /// True only when the runtime can rule out admission on this invocation.
    pub request_not_admitted: bool,
}

impl RunAdmissionError {
    fn before_runtime(error: ClawError) -> Self {
        Self {
            error: RuntimeErrorInfo::from_error(&error),
            request_not_admitted: true,
        }
    }

    fn from_start(failure: RunStartError) -> Self {
        Self {
            error: failure.error.runtime_error_info(),
            request_not_admitted: failure.request_not_admitted,
        }
    }
}

impl GuiRuntime {
    /// Load the selected working directory's configuration and assemble the
    /// shared runtime. Call [`Self::initialize`] after installing host logging.
    ///
    /// The caller must establish any process working-directory convention
    /// before calling this method; runtime paths remain resolved by the
    /// configuration and shared services.
    pub async fn start(config_root: &Path, profile: RuntimeProfile) -> anyhow::Result<Self> {
        let paths = Config::standard_paths(config_root);
        let config = Config::try_load_with_fallback(&paths.local, &paths.global)?;
        // Credential/provider failures happen before external runtime or
        // hardware resources are opened, preserving startup ordering.
        let provider = Self::build_provider(&config)?;
        let runtime = Arc::new(RuntimeServices::start(&config, profile).await?);
        let controller = Arc::new(RuntimeController::new(
            paths.write_target().to_path_buf(),
            config,
            provider,
            runtime.runtime_bindings(),
            Arc::new(Self::build_provider),
        )?);
        Ok(Self {
            facade: RuntimeFacade::new(controller, runtime),
            closing: AtomicBool::new(false),
        })
    }

    /// Build a provider from a short-lived credential-injected copy.
    /// The copy is never retained in application state or written to a layer.
    fn build_provider(config: &Config) -> claw_api::Result<Arc<dyn Provider>> {
        let mut provider_config = config.clone();
        claw_config::load_credentials_to_config(&mut provider_config)?;
        claw_providers::provider_from_config(&provider_config.agent.model, &provider_config)
    }

    /// Reconcile the facade with durable runtime state before serving requests.
    pub async fn initialize(&self) -> Result<(), claw_runtime::RuntimeFacadeError> {
        self.facade.initialize().await
    }

    /// Access the single facade for canonical events and projections.
    #[must_use]
    pub fn facade(&self) -> &Arc<RuntimeFacade> {
        &self.facade
    }

    /// Shared bounded diagnostic writer for the desktop host.
    #[must_use]
    pub fn log_manager(&self) -> &Arc<claw_runtime::RuntimeLogManager> {
        self.facade.services().log_manager()
    }

    /// Reject new operations as soon as shutdown has been requested.
    pub fn ensure_open(&self) -> Result<(), String> {
        if self.closing.load(Ordering::Acquire) {
            Err("Claw is shutting down; no new operation can start".to_string())
        } else {
            Ok(())
        }
    }

    /// Claim the shutdown task before spawning it in the frontend event loop.
    #[must_use]
    pub fn begin_shutdown(&self) -> bool {
        !self.closing.swap(true, Ordering::AcqRel)
    }

    /// Start or replay the canonical durable request.
    pub async fn start_run(
        &self,
        thread_id: String,
        request_id: String,
        content: String,
        agent_id: Option<String>,
        input_parts: Vec<ContentPart>,
    ) -> Result<StartedRun, RunAdmissionError> {
        self.ensure_open()
            .map_err(|error| RunAdmissionError::before_runtime(ClawError::Execution(error)))?;
        validate_thread_id(&thread_id)
            .map_err(|error| RunAdmissionError::before_runtime(ClawError::Config(error)))?;
        validate_request_id(&request_id)
            .map_err(|error| RunAdmissionError::before_runtime(ClawError::Config(error)))?;
        if !content.trim().is_empty() || input_parts.is_empty() {
            validate_content(&content)?;
        }
        let fingerprint = self.facade.current_snapshot().fingerprint.clone();
        let request = CommandRequest {
            skill_invocations: None,
            thread_id,
            request_id,
            user_message: content,
            snapshot_fingerprint: fingerprint,
            agent_id,
            input_parts,
        };
        let accepted = self
            .facade
            .start_with_admission(request)
            .await
            .map_err(RunAdmissionError::from_start)?;
        let replay_snapshot = if accepted.replay {
            Some(
                self.facade
                    .get_run_snapshot(&accepted.run_id)
                    .await
                    .map_err(|error| RunAdmissionError::from_start(error.into()))?,
            )
        } else {
            None
        };
        Ok(StartedRun {
            run_id: accepted.run_id,
            replay_snapshot,
        })
    }

    async fn check_request(&self, run_id: &str, request_id: &str) -> Result<(), String> {
        validate_request_id(request_id)?;
        let snapshot = self
            .facade
            .get_run_snapshot(run_id)
            .await
            .map_err(|error| error.to_string())?;
        if snapshot.request_id != request_id {
            return Err("request_id does not match the durable run".to_string());
        }
        Ok(())
    }

    /// Cancel the original durable run rather than aborting presentation work.
    pub async fn cancel_run(
        &self,
        run_id: &str,
        reason: Option<&str>,
        request_id: Option<&str>,
    ) -> Result<(), String> {
        if let Some(request_id) = request_id {
            self.check_request(run_id, request_id).await?;
        }
        self.facade
            .cancel(run_id, reason.unwrap_or("cancelled by user"))
            .await
            .map_err(|error| error.to_string())
    }

    /// Resume the original durable run after an explicit operator decision.
    pub async fn resume_run(
        &self,
        run_id: &str,
        request_id: &str,
        approved: bool,
    ) -> Result<StartedRun, String> {
        self.ensure_open()?;
        self.check_request(run_id, request_id).await?;
        let accepted = self
            .facade
            .resume(run_id, approved)
            .await
            .map_err(|error| error.to_string())?;
        let replay_snapshot = if accepted.replay {
            Some(
                self.facade
                    .get_run_snapshot(run_id)
                    .await
                    .map_err(|error| error.to_string())?,
            )
        } else {
            None
        };
        Ok(StartedRun {
            run_id: run_id.to_string(),
            replay_snapshot,
        })
    }

    /// Acknowledge a durable run, optionally validating the request identity.
    pub async fn acknowledge_run(
        &self,
        run_id: &str,
        request_id: Option<&str>,
    ) -> Result<(), String> {
        if let Some(request_id) = request_id {
            self.check_request(run_id, request_id).await?;
        }
        self.facade
            .acknowledge(run_id)
            .await
            .map_err(|error| error.to_string())
    }

    fn check_thread(&self, thread_id: &str) -> Result<(), RuntimeErrorInfo> {
        self.ensure_open()
            .map_err(|error| RuntimeErrorInfo::from_error(&ClawError::Execution(error)))?;
        validate_thread_id(thread_id)
            .map_err(|error| RuntimeErrorInfo::from_error(&ClawError::Config(error)))
    }

    /// Read the latest durable run and any subsequent acknowledgement.
    pub async fn get_latest_run_snapshot(
        &self,
        thread_id: &str,
    ) -> Result<Option<RunSnapshot>, RuntimeErrorInfo> {
        self.check_thread(thread_id)?;
        self.facade
            .get_latest_run_snapshot(thread_id)
            .await
            .map_err(|error| error.runtime_error_info())
    }

    /// Retrieve recoverable input for editing without resubmitting the request.
    pub async fn get_failed_run_input(
        &self,
        thread_id: &str,
        run_id: &str,
    ) -> Result<claw_api::RunInput, RuntimeErrorInfo> {
        self.check_thread(thread_id)?;
        self.facade
            .get_failed_run_input(thread_id, run_id)
            .await
            .map_err(|error| error.runtime_error_info())
    }

    /// Load the durable thread messages in their original order.
    pub async fn get_history(&self, thread_id: &str) -> Result<Vec<claw_api::Message>, String> {
        validate_thread_id(thread_id)?;
        self.facade
            .get_session(thread_id)
            .await
            .map_err(|error| format!("Could not load thread: {error}"))?
            .map(|session| session.messages)
            .ok_or_else(|| format!("Thread '{thread_id}' was not found"))
    }

    /// Clear this thread's messages through the runtime's durable store.
    pub async fn clear_history(&self, thread_id: &str) -> Result<(), String> {
        self.ensure_open()?;
        validate_thread_id(thread_id)?;
        self.facade
            .clear_session_history(thread_id)
            .await
            .map_err(|error| format!("Could not clear thread: {error}"))?;
        tracing::info!("Cleared durable history for thread {thread_id}");
        Ok(())
    }

    /// Stop accepting work and drain/close the shared runtime.
    pub async fn shutdown(&self) -> Result<(), claw_runtime::RuntimeServiceError> {
        self.closing.store(true, Ordering::Release);
        self.facade
            .shutdown()
            .await
            .map_err(|error| claw_runtime::RuntimeServiceError::State(error.to_string()))
    }
}

fn validate_content(content: &str) -> Result<(), RunAdmissionError> {
    if content.trim().is_empty() {
        return Err(RunAdmissionError::before_runtime(ClawError::Config(
            "Message cannot be empty".to_string(),
        )));
    }
    if content.len() > MAX_GUI_MESSAGE_BYTES {
        return Err(RunAdmissionError::before_runtime(ClawError::ResourceLimit(
            format!(
                "Message is too large ({} bytes; maximum {MAX_GUI_MESSAGE_BYTES} bytes)",
                content.len()
            ),
        )));
    }
    Ok(())
}

fn validate_thread_id(thread_id: &str) -> Result<(), String> {
    if thread_id.trim().is_empty() || thread_id.len() > 128 {
        return Err("A valid thread_id is required".to_string());
    }
    Ok(())
}

fn validate_request_id(request_id: &str) -> Result<(), String> {
    if request_id.trim().is_empty() || request_id.len() > 128 {
        return Err("A valid request_id is required".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn development_config_root_targets_the_repository() {
        let manifest_dir = Path::new("repo").join("crates").join("claw-gui");

        assert_eq!(
            development_workspace_root(&manifest_dir),
            Some(PathBuf::from("repo"))
        );
    }

    #[test]
    fn oversized_content_has_a_structured_pre_admission_error() {
        for content in [
            "x".repeat(MAX_GUI_MESSAGE_BYTES + 1),
            "中".repeat(MAX_GUI_MESSAGE_BYTES / 3 + 1),
        ] {
            let error = validate_content(&content).unwrap_err();
            let value = serde_json::to_value(error).unwrap();
            assert_eq!(value["code"], "resource_limit");
            assert_eq!(value["request_not_admitted"], true);
            assert_eq!(value["retryable"], false);
        }
        assert!(validate_content(&"x".repeat(MAX_GUI_MESSAGE_BYTES)).is_ok());
    }

    #[test]
    fn invalid_request_identity_is_rejected_before_facade_access() {
        assert!(validate_thread_id(" ").is_err());
        assert!(validate_thread_id(&"t".repeat(129)).is_err());
        assert!(validate_request_id("").is_err());
        assert!(validate_request_id(&"r".repeat(129)).is_err());
    }

    #[test]
    fn runtime_admission_outcome_is_preserved() {
        for request_not_admitted in [true, false] {
            let failure = RunStartError {
                error: claw_runtime::RuntimeFacadeError::Busy {
                    scope: "original".into(),
                    limit: 1,
                    active: 1,
                },
                request_not_admitted,
            };
            let value = serde_json::to_value(RunAdmissionError::from_start(failure)).unwrap();
            assert_eq!(value["code"], "busy");
            assert_eq!(value["retryable"], true);
            assert_eq!(value["request_not_admitted"], request_not_admitted);
        }
    }
}
