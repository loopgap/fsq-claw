use async_trait::async_trait;
use claw_api::{
    ChatRequest, ClawError, Provider, ProviderDiagnostics, Response, Result, StreamChunk,
};
use futures::{Stream, StreamExt};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

/// Provider-local retry wrapper.
///
/// Retries are deliberately bounded to the provider call boundary. A stream
/// is considered established once `stream_chat` returns its handle; errors
/// yielded by that stream are never replayed, and tool-bearing Agent turns are
/// never retried by this wrapper.
pub(crate) struct RetryingProvider {
    inner: Arc<dyn Provider>,
    max_retries: u32,
    logical_calls: Arc<AtomicU64>,
    physical_attempts: Arc<AtomicU64>,
    retries: Arc<AtomicU64>,
    failed_logical_calls: Arc<AtomicU64>,
    stream_setup_attempts: Arc<AtomicU64>,
}

impl RetryingProvider {
    pub(crate) fn new(inner: Arc<dyn Provider>, max_retries: u32) -> Self {
        Self {
            inner,
            max_retries,
            logical_calls: Arc::new(AtomicU64::new(0)),
            physical_attempts: Arc::new(AtomicU64::new(0)),
            retries: Arc::new(AtomicU64::new(0)),
            failed_logical_calls: Arc::new(AtomicU64::new(0)),
            stream_setup_attempts: Arc::new(AtomicU64::new(0)),
        }
    }

    async fn chat_with_retry(&self, request: &ChatRequest) -> Result<Response> {
        crate::validate_chat_request(request)?;
        self.logical_calls.fetch_add(1, Ordering::Relaxed);
        let started = Instant::now();
        let mut attempt = 1u32;
        let max_retries = request.max_retries.unwrap_or(self.max_retries).min(10);
        loop {
            self.physical_attempts.fetch_add(1, Ordering::Relaxed);
            match self.inner.chat(request).await {
                Ok(response) => {
                    tracing::debug!(
                        provider = self.inner.name(),
                        attempt,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "provider attempt succeeded"
                    );
                    return Ok(response);
                }
                // A request that advertises tools to the provider is part of
                // an Agent turn whose execution identity must never be
                // replayed by a provider retry. The GraphRunner owns recovery
                // at the durable tool boundary; this wrapper retries only
                // requests with no provider-visible tool catalog.
                Err(error)
                    if request
                        .tools
                        .as_ref()
                        .is_some_and(|tools| !tools.is_empty()) =>
                {
                    self.failed_logical_calls.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(provider = self.inner.name(), attempt, error_code = %error_code(&error), elapsed_ms = started.elapsed().as_millis() as u64, "tool-bearing provider call failed; retry disabled");
                    return Err(error);
                }
                Err(error) if attempt <= max_retries && crate::is_retryable_error(&error) => {
                    self.retries.fetch_add(1, Ordering::Relaxed);
                    let delay = crate::jittered_backoff(
                        attempt - 1,
                        std::time::Duration::from_millis(
                            claw_config::constants::DEFAULT_RETRY_BASE_DELAY_MS,
                        ),
                    );
                    tracing::warn!(provider = self.inner.name(), attempt, error_code = %error_code(&error), delay_ms = delay.as_millis() as u64, elapsed_ms = started.elapsed().as_millis() as u64, "transient provider error; retrying");
                    tokio::time::sleep(delay).await;
                    attempt = attempt.saturating_add(1);
                }
                Err(error) => {
                    self.failed_logical_calls.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(provider = self.inner.name(), attempt, error_code = %error_code(&error), elapsed_ms = started.elapsed().as_millis() as u64, "provider attempt failed");
                    return Err(error);
                }
            }
        }
    }

    async fn stream_with_retry(
        &self,
        request: &ChatRequest,
    ) -> Result<Box<dyn Stream<Item = Result<StreamChunk>> + Send + Unpin>> {
        crate::validate_chat_request(request)?;
        self.logical_calls.fetch_add(1, Ordering::Relaxed);
        let started = Instant::now();
        let mut attempt = 1u32;
        let max_retries = request.max_retries.unwrap_or(self.max_retries).min(10);
        loop {
            self.physical_attempts.fetch_add(1, Ordering::Relaxed);
            self.stream_setup_attempts.fetch_add(1, Ordering::Relaxed);
            match self.inner.stream_chat(request).await {
                Ok(stream) => {
                    tracing::debug!(
                        provider = self.inner.name(),
                        attempt,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "provider stream established"
                    );
                    let failed_logical_calls = Arc::clone(&self.failed_logical_calls);
                    let stream_failed = Arc::new(AtomicBool::new(false));
                    let observed = stream.map(move |item| {
                        if item.is_err() && !stream_failed.swap(true, Ordering::AcqRel) {
                            failed_logical_calls.fetch_add(1, Ordering::Relaxed);
                        }
                        item
                    });
                    return Ok(Box::new(observed));
                }
                Err(error)
                    if request
                        .tools
                        .as_ref()
                        .is_some_and(|tools| !tools.is_empty()) =>
                {
                    self.failed_logical_calls.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(provider = self.inner.name(), attempt, error_code = %error_code(&error), elapsed_ms = started.elapsed().as_millis() as u64, "tool-bearing stream setup failed; retry disabled");
                    return Err(error);
                }
                Err(error) if attempt <= max_retries && crate::is_retryable_error(&error) => {
                    self.retries.fetch_add(1, Ordering::Relaxed);
                    let delay = crate::jittered_backoff(
                        attempt - 1,
                        std::time::Duration::from_millis(
                            claw_config::constants::DEFAULT_RETRY_BASE_DELAY_MS,
                        ),
                    );
                    tracing::warn!(provider = self.inner.name(), attempt, error_code = %error_code(&error), delay_ms = delay.as_millis() as u64, elapsed_ms = started.elapsed().as_millis() as u64, "transient stream setup error; retrying");
                    tokio::time::sleep(delay).await;
                    attempt = attempt.saturating_add(1);
                }
                Err(error) => {
                    self.failed_logical_calls.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(provider = self.inner.name(), attempt, error_code = %error_code(&error), elapsed_ms = started.elapsed().as_millis() as u64, "provider stream setup failed");
                    return Err(error);
                }
            }
        }
    }
}

fn error_code(error: &ClawError) -> &'static str {
    match error {
        ClawError::Timeout(_) => "timeout",
        ClawError::RateLimit(_) => "rate_limit",
        ClawError::Provider(_) => "provider",
        ClawError::Auth(_) => "auth",
        _ => "other",
    }
}

#[async_trait]
impl Provider for RetryingProvider {
    fn name(&self) -> &'static str {
        self.inner.name()
    }

    fn capabilities(&self) -> claw_api::ProviderCapabilities {
        self.inner.capabilities()
    }

    fn tool_names_for_request(
        &self,
        messages: &[Arc<claw_api::Message>],
        input_parts: Option<&[claw_api::ContentPart]>,
    ) -> Option<Vec<String>> {
        self.inner.tool_names_for_request(messages, input_parts)
    }

    fn diagnostics(&self) -> ProviderDiagnostics {
        ProviderDiagnostics {
            logical_calls: self.logical_calls.load(Ordering::Relaxed),
            physical_attempts: self.physical_attempts.load(Ordering::Relaxed),
            retries: self.retries.load(Ordering::Relaxed),
            failed_logical_calls: self.failed_logical_calls.load(Ordering::Relaxed),
            stream_setup_attempts: self.stream_setup_attempts.load(Ordering::Relaxed),
        }
    }

    async fn is_available(&self) -> bool {
        self.inner.is_available().await
    }

    async fn chat(&self, request: &ChatRequest) -> Result<Response> {
        self.chat_with_retry(request).await
    }

    async fn stream_chat(
        &self,
        request: &ChatRequest,
    ) -> Result<Box<dyn Stream<Item = Result<StreamChunk>> + Send + Unpin>> {
        self.stream_with_retry(request).await
    }

    async fn warmup(&self) -> Result<()> {
        self.inner.warmup().await
    }

    async fn models(&self) -> Result<Vec<String>> {
        self.inner.models().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claw_api::StreamChunk;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FlakyProvider {
        attempts: Arc<AtomicUsize>,
        failures: usize,
    }

    #[async_trait]
    impl Provider for FlakyProvider {
        fn name(&self) -> &'static str {
            "flaky"
        }
        async fn is_available(&self) -> bool {
            true
        }
        async fn chat(&self, _request: &ChatRequest) -> Result<Response> {
            let attempt = self.attempts.fetch_add(1, Ordering::SeqCst);
            if attempt < self.failures {
                Err(ClawError::RateLimit("429".to_string()))
            } else {
                Ok(Response {
                    content: Some("ok".to_string()),
                    tool_calls: None,
                    finish_reason: Some("stop".to_string()),
                    usage: None,
                })
            }
        }
        async fn stream_chat(
            &self,
            _request: &ChatRequest,
        ) -> Result<Box<dyn Stream<Item = Result<StreamChunk>> + Send + Unpin>> {
            Err(ClawError::Timeout("setup".to_string()))
        }
        async fn warmup(&self) -> Result<()> {
            Ok(())
        }
        async fn models(&self) -> Result<Vec<String>> {
            Ok(vec![])
        }
    }

    fn request() -> ChatRequest {
        ChatRequest {
            model: "test".to_string(),
            messages: vec![],
            temperature: None,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop_sequences: None,
            request_timeout_secs: None,
            max_retries: None,
            max_tokens: None,
            tools: None,
            stream: None,
            input_parts: None,
        }
    }

    #[tokio::test]
    async fn retries_only_transient_chat_errors_with_extra_attempt_semantics() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let provider = RetryingProvider::new(
            Arc::new(FlakyProvider {
                attempts: Arc::clone(&attempts),
                failures: 2,
            }),
            2,
        );
        let response = provider
            .chat(&request())
            .await
            .expect("retry should succeed");
        assert_eq!(response.content.as_deref(), Some("ok"));
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        let diagnostics = provider.diagnostics();
        assert_eq!(diagnostics.logical_calls, 1);
        assert_eq!(diagnostics.physical_attempts, 3);
        assert_eq!(diagnostics.retries, 2);
        assert_eq!(diagnostics.failed_logical_calls, 0);
    }

    #[tokio::test]
    async fn retry_budget_zero_preserves_permanent_failure() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let provider = RetryingProvider::new(
            Arc::new(FlakyProvider {
                attempts: Arc::clone(&attempts),
                failures: 1,
            }),
            0,
        );
        assert!(provider.chat(&request()).await.is_err());
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn tool_bearing_chat_does_not_retry_the_agent_turn() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let provider = RetryingProvider::new(
            Arc::new(FlakyProvider {
                attempts: Arc::clone(&attempts),
                failures: 2,
            }),
            3,
        );
        let mut request = request();
        request.tools = Some(Arc::new(vec![claw_api::ToolDefinition {
            tool_type: "function".to_string(),
            function: claw_api::FunctionDefinition {
                name: "noop".to_string(),
                description: String::new(),
                parameters: serde_json::json!({"type": "object"}),
            },
        }]));
        assert!(provider.chat(&request).await.is_err());
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }

    struct StreamChunkErrorProvider;

    #[async_trait]
    impl Provider for StreamChunkErrorProvider {
        fn name(&self) -> &'static str {
            "stream-error"
        }

        async fn is_available(&self) -> bool {
            true
        }

        async fn chat(&self, _request: &ChatRequest) -> Result<Response> {
            Err(ClawError::Provider("chat is not used".to_string()))
        }

        async fn stream_chat(
            &self,
            _request: &ChatRequest,
        ) -> Result<Box<dyn Stream<Item = Result<StreamChunk>> + Send + Unpin>> {
            let stream = futures::stream::iter(vec![
                Ok(StreamChunk {
                    delta: claw_api::Delta {
                        content: Some("partial".to_string()),
                        tool_calls: None,
                    },
                    finish_reason: None,
                }),
                Err(ClawError::Provider("connection lost".to_string())),
                Err(ClawError::Provider("duplicate failure".to_string())),
            ]);
            Ok(Box::new(stream))
        }

        async fn warmup(&self) -> Result<()> {
            Ok(())
        }

        async fn models(&self) -> Result<Vec<String>> {
            Ok(vec![])
        }
    }

    #[tokio::test]
    async fn stream_chunk_failure_is_observed_without_replaying_the_stream() {
        let provider = RetryingProvider::new(Arc::new(StreamChunkErrorProvider), 3);
        let mut stream = provider
            .stream_chat(&request())
            .await
            .expect("stream setup should succeed");
        assert!(stream.next().await.expect("partial chunk").is_ok());
        assert!(stream.next().await.expect("first failure").is_err());
        assert!(stream.next().await.expect("second failure").is_err());

        let diagnostics = provider.diagnostics();
        assert_eq!(diagnostics.logical_calls, 1);
        assert_eq!(diagnostics.physical_attempts, 1);
        assert_eq!(diagnostics.stream_setup_attempts, 1);
        assert_eq!(diagnostics.retries, 0);
        assert_eq!(diagnostics.failed_logical_calls, 1);
    }

    #[tokio::test]
    async fn invalid_sampling_request_fails_before_inner_provider_call() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let provider = RetryingProvider::new(
            Arc::new(FlakyProvider {
                attempts: Arc::clone(&attempts),
                failures: 0,
            }),
            2,
        );
        let mut request = request();
        request.top_p = Some(1.1);

        assert!(matches!(
            provider.chat(&request).await,
            Err(ClawError::Config(message)) if message.contains("top_p")
        ));
        assert_eq!(attempts.load(Ordering::SeqCst), 0);
        assert_eq!(provider.diagnostics(), ProviderDiagnostics::default());
    }
}
