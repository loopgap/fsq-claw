use async_trait::async_trait;
use claw_api::{
    ChatRequest, ClawError, Provider, ProviderDiagnostics, ProviderRequestContext, Response,
    Result, StreamChunk,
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

    async fn chat_with_retry(
        &self,
        request: &ChatRequest,
        context: Option<&ProviderRequestContext>,
    ) -> Result<Response> {
        crate::validate_chat_request(request)?;
        self.logical_calls.fetch_add(1, Ordering::Relaxed);
        let started = Instant::now();
        let mut attempt = 1u32;
        let max_retries = request.max_retries.unwrap_or(self.max_retries).min(10);
        loop {
            if context.is_some_and(|context| Instant::now() >= context.deadline) {
                self.failed_logical_calls.fetch_add(1, Ordering::Relaxed);
                return Err(ClawError::Timeout(
                    "provider request deadline expired before attempt".into(),
                ));
            }
            self.physical_attempts.fetch_add(1, Ordering::Relaxed);
            let response = match context {
                Some(context) => self.inner.chat_with_context(request, context).await,
                None => self.inner.chat(request).await,
            };
            match response {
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
                    match context {
                        Some(context) => {
                            let retry_at = (Instant::now() + delay).min(context.deadline);
                            tokio::time::sleep_until(retry_at.into()).await;
                        }
                        None => tokio::time::sleep(delay).await,
                    }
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
        context: Option<&ProviderRequestContext>,
    ) -> Result<Box<dyn Stream<Item = Result<StreamChunk>> + Send + Unpin>> {
        crate::validate_chat_request(request)?;
        self.logical_calls.fetch_add(1, Ordering::Relaxed);
        let started = Instant::now();
        let mut attempt = 1u32;
        let max_retries = request.max_retries.unwrap_or(self.max_retries).min(10);
        loop {
            if context.is_some_and(|context| Instant::now() >= context.deadline) {
                self.failed_logical_calls.fetch_add(1, Ordering::Relaxed);
                return Err(ClawError::Timeout(
                    "provider request deadline expired before attempt".into(),
                ));
            }
            self.physical_attempts.fetch_add(1, Ordering::Relaxed);
            self.stream_setup_attempts.fetch_add(1, Ordering::Relaxed);
            let response = match context {
                Some(context) => self.inner.stream_chat_with_context(request, context).await,
                None => self.inner.stream_chat(request).await,
            };
            match response {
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
                    match context {
                        Some(context) => {
                            let retry_at = (Instant::now() + delay).min(context.deadline);
                            tokio::time::sleep_until(retry_at.into()).await;
                        }
                        None => tokio::time::sleep(delay).await,
                    }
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
        ClawError::Provider(_) | ClawError::ProviderTransient(_) => "provider",
        ClawError::Auth(_) => "auth",
        _ => "other",
    }
}

#[async_trait]
impl Provider for RetryingProvider {
    fn name(&self) -> &'static str {
        self.inner.name()
    }

    fn resource_identity(&self) -> String {
        self.inner.resource_identity()
    }

    fn resource_identity_for(&self, request: &ChatRequest) -> String {
        self.inner.resource_identity_for(request)
    }

    fn capabilities(&self) -> claw_api::ProviderCapabilities {
        self.inner.capabilities()
    }

    fn supports_request_cancellation(&self) -> bool {
        self.inner.supports_request_cancellation()
    }

    fn supports_bounded_io(&self) -> bool {
        self.inner.supports_bounded_io()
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
        self.chat_with_retry(request, None).await
    }

    async fn chat_with_context(
        &self,
        request: &ChatRequest,
        context: &ProviderRequestContext,
    ) -> Result<Response> {
        self.chat_with_retry(request, Some(context)).await
    }

    async fn stream_chat(
        &self,
        request: &ChatRequest,
    ) -> Result<Box<dyn Stream<Item = Result<StreamChunk>> + Send + Unpin>> {
        self.stream_with_retry(request, None).await
    }

    async fn stream_chat_with_context(
        &self,
        request: &ChatRequest,
        context: &ProviderRequestContext,
    ) -> Result<Box<dyn Stream<Item = Result<StreamChunk>> + Send + Unpin>> {
        self.stream_with_retry(request, Some(context)).await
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
            self.attempts.fetch_add(1, Ordering::SeqCst);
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

    struct RequestDrop(Arc<AtomicUsize>);

    impl Drop for RequestDrop {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct ContextProvider {
        expected: ProviderRequestContext,
        cancellation: bool,
        bounded: bool,
        pending_setup: bool,
        calls: AtomicUsize,
        dropped: Arc<AtomicUsize>,
    }

    impl ContextProvider {
        fn new(
            expected: ProviderRequestContext,
            guarantees: (bool, bool),
            pending_setup: bool,
        ) -> Self {
            Self {
                expected,
                cancellation: guarantees.0,
                bounded: guarantees.1,
                pending_setup,
                calls: AtomicUsize::new(0),
                dropped: Arc::new(AtomicUsize::new(0)),
            }
        }

        async fn begin_request(&self, context: &ProviderRequestContext) -> Result<RequestDrop> {
            assert_eq!(context.call_id, self.expected.call_id);
            assert_eq!(context.trace_id, self.expected.trace_id);
            assert_eq!(context.deadline, self.expected.deadline);
            assert_eq!(context.deadline_utc, self.expected.deadline_utc);
            assert_eq!(context.max_request_bytes, self.expected.max_request_bytes);
            assert_eq!(context.max_response_bytes, self.expected.max_response_bytes);
            self.calls.fetch_add(1, Ordering::SeqCst);
            if context.max_request_bytes == 0 || context.max_response_bytes == 0 {
                return Err(ClawError::ResourceLimit("fixture byte limit".into()));
            }
            let request = RequestDrop(self.dropped.clone());
            if self.pending_setup {
                std::future::pending::<()>().await;
            }
            Ok(request)
        }
    }

    #[async_trait]
    impl Provider for ContextProvider {
        fn name(&self) -> &'static str {
            "context-fixture"
        }
        fn resource_identity(&self) -> String {
            "trusted:endpoint".into()
        }
        fn resource_identity_for(&self, request: &ChatRequest) -> String {
            format!("trusted:{}", request.model)
        }
        fn supports_request_cancellation(&self) -> bool {
            self.cancellation
        }
        fn supports_bounded_io(&self) -> bool {
            self.bounded
        }
        async fn is_available(&self) -> bool {
            true
        }
        async fn chat(&self, _: &ChatRequest) -> Result<Response> {
            panic!("trusted context must reach the original provider");
        }
        async fn stream_chat(
            &self,
            _: &ChatRequest,
        ) -> Result<Box<dyn Stream<Item = Result<StreamChunk>> + Send + Unpin>> {
            panic!("trusted stream context must reach the original provider");
        }
        async fn chat_with_context(
            &self,
            _: &ChatRequest,
            context: &ProviderRequestContext,
        ) -> Result<Response> {
            let _request = self.begin_request(context).await?;
            Ok(Response {
                content: Some("ok".into()),
                tool_calls: None,
                finish_reason: Some("stop".into()),
                usage: None,
            })
        }
        async fn stream_chat_with_context(
            &self,
            _: &ChatRequest,
            context: &ProviderRequestContext,
        ) -> Result<Box<dyn Stream<Item = Result<StreamChunk>> + Send + Unpin>> {
            let request = self.begin_request(context).await?;
            Ok(Box::new(
                futures::stream::pending::<Result<StreamChunk>>().inspect(move |_| {
                    let _keep_alive = &request;
                }),
            ))
        }
        async fn warmup(&self) -> Result<()> {
            Ok(())
        }
        async fn models(&self) -> Result<Vec<String>> {
            Ok(Vec::new())
        }
    }

    fn context() -> ProviderRequestContext {
        ProviderRequestContext {
            call_id: "original-call".into(),
            trace_id: "original-trace".into(),
            deadline: Instant::now() + std::time::Duration::from_secs(30),
            deadline_utc: "2026-11-28T01:02:03Z".parse().unwrap(),
            max_request_bytes: 61,
            max_response_bytes: 23,
        }
    }

    #[test]
    fn wrapper_preserves_inner_resource_identity_and_guarantees() {
        for (cancellation, bounded) in [(false, false), (false, true), (true, false), (true, true)]
        {
            let inner = Arc::new(ContextProvider::new(
                context(),
                (cancellation, bounded),
                false,
            ));
            let provider = RetryingProvider::new(inner, 0);
            assert_eq!(provider.resource_identity(), "trusted:endpoint");
            assert_eq!(provider.resource_identity_for(&request()), "trusted:test");
            assert_eq!(provider.supports_request_cancellation(), cancellation);
            assert_eq!(provider.supports_bounded_io(), bounded);
        }
    }

    #[tokio::test]
    async fn context_calls_forward_original_limits_and_release_stream_resources() {
        for streaming in [false, true] {
            for (request_bytes, response_bytes) in [(0, 23), (61, 0), (61, 23)] {
                let mut context = context();
                context.max_request_bytes = request_bytes;
                context.max_response_bytes = response_bytes;
                let inner = Arc::new(ContextProvider::new(context.clone(), (true, true), false));
                let provider = RetryingProvider::new(inner.clone(), 3);
                let mut request = request();
                request.max_retries = Some(0);
                let result = if streaming {
                    provider
                        .stream_chat_with_context(&request, &context)
                        .await
                        .map(drop)
                } else {
                    provider
                        .chat_with_context(&request, &context)
                        .await
                        .map(drop)
                };
                let bounded = request_bytes == 0 || response_bytes == 0;
                if bounded {
                    assert!(matches!(result, Err(ClawError::ResourceLimit(_))));
                } else {
                    result.expect("valid context should reach the original provider");
                }
                assert_eq!(inner.calls.load(Ordering::SeqCst), 1);
                assert_eq!(inner.dropped.load(Ordering::SeqCst), usize::from(!bounded));
                assert_eq!(provider.diagnostics().physical_attempts, 1);
                assert_eq!(provider.diagnostics().retries, 0);
            }
        }
    }

    #[tokio::test]
    async fn cancelled_context_calls_drop_inner_pending_work() {
        for streaming in [false, true] {
            let context = context();
            let inner = Arc::new(ContextProvider::new(context.clone(), (true, true), true));
            let inner_lifetime = Arc::downgrade(&inner);
            let provider = RetryingProvider::new(inner.clone(), 3);
            let mut request = request();
            request.max_retries = Some(0);
            let mut call = Box::pin(async {
                if streaming {
                    provider
                        .stream_chat_with_context(&request, &context)
                        .await
                        .map(drop)
                } else {
                    provider
                        .chat_with_context(&request, &context)
                        .await
                        .map(drop)
                }
            });
            assert!(futures::poll!(call.as_mut()).is_pending());
            assert_eq!(inner.calls.load(Ordering::SeqCst), 1);
            assert_eq!(inner.dropped.load(Ordering::SeqCst), 0);
            drop(call);
            assert_eq!(inner.dropped.load(Ordering::SeqCst), 1);
            assert_eq!(provider.diagnostics().physical_attempts, 1);
            assert_eq!(provider.diagnostics().retries, 0);
            drop(provider);
            drop(inner);
            assert!(inner_lifetime.upgrade().is_none());
        }
    }

    #[tokio::test]
    async fn cancelled_context_backoff_does_not_start_another_attempt() {
        for streaming in [false, true] {
            let attempts = Arc::new(AtomicUsize::new(0));
            let inner = Arc::new(FlakyProvider {
                attempts: attempts.clone(),
                failures: usize::MAX,
            });
            let inner_lifetime = Arc::downgrade(&inner);
            let provider = RetryingProvider::new(inner.clone(), 3);
            let request = request();
            let context = context();
            let mut call = Box::pin(async {
                if streaming {
                    provider
                        .stream_chat_with_context(&request, &context)
                        .await
                        .map(drop)
                } else {
                    provider
                        .chat_with_context(&request, &context)
                        .await
                        .map(drop)
                }
            });
            assert!(futures::poll!(call.as_mut()).is_pending());
            assert_eq!(attempts.load(Ordering::SeqCst), 1);
            assert_eq!(provider.diagnostics().retries, 1);
            drop(call);
            assert_eq!(attempts.load(Ordering::SeqCst), 1);
            assert_eq!(provider.diagnostics().physical_attempts, 1);
            drop(provider);
            drop(inner);
            assert!(inner_lifetime.upgrade().is_none());
        }
    }

    #[tokio::test]
    async fn zero_retry_context_request_keeps_one_physical_attempt() {
        for streaming in [false, true] {
            let attempts = Arc::new(AtomicUsize::new(0));
            let provider = RetryingProvider::new(
                Arc::new(FlakyProvider {
                    attempts: attempts.clone(),
                    failures: usize::MAX,
                }),
                3,
            );
            let mut request = request();
            request.max_retries = Some(0);
            let context = context();
            let result = if streaming {
                provider
                    .stream_chat_with_context(&request, &context)
                    .await
                    .map(drop)
            } else {
                provider
                    .chat_with_context(&request, &context)
                    .await
                    .map(drop)
            };
            assert!(result.is_err());
            assert_eq!(attempts.load(Ordering::SeqCst), 1);
            let diagnostics = provider.diagnostics();
            assert_eq!(diagnostics.logical_calls, 1);
            assert_eq!(diagnostics.physical_attempts, 1);
            assert_eq!(diagnostics.stream_setup_attempts, u64::from(streaming));
            assert_eq!(diagnostics.retries, 0);
            assert_eq!(diagnostics.failed_logical_calls, 1);
        }
    }

    #[tokio::test]
    async fn expired_context_does_not_start_chat_or_stream_attempts() {
        for streaming in [false, true] {
            let mut context = context();
            context.deadline = Instant::now();
            let inner = Arc::new(ContextProvider::new(context.clone(), (true, true), false));
            let provider = RetryingProvider::new(inner.clone(), 3);
            let request = request();
            let result = if streaming {
                provider
                    .stream_chat_with_context(&request, &context)
                    .await
                    .map(drop)
            } else {
                provider
                    .chat_with_context(&request, &context)
                    .await
                    .map(drop)
            };
            assert!(matches!(result, Err(ClawError::Timeout(_))));
            assert_eq!(inner.calls.load(Ordering::SeqCst), 0);
            let diagnostics = provider.diagnostics();
            assert_eq!(diagnostics.logical_calls, 1);
            assert_eq!(diagnostics.physical_attempts, 0);
            assert_eq!(diagnostics.stream_setup_attempts, 0);
            assert_eq!(diagnostics.retries, 0);
            assert_eq!(diagnostics.failed_logical_calls, 1);
        }
    }

    #[tokio::test]
    async fn original_context_deadline_prevents_followup_attempts() {
        for streaming in [false, true] {
            let mut context = context();
            context.deadline = Instant::now() + std::time::Duration::from_millis(100);
            let attempts = Arc::new(AtomicUsize::new(0));
            let provider = RetryingProvider::new(
                Arc::new(FlakyProvider {
                    attempts: attempts.clone(),
                    failures: usize::MAX,
                }),
                3,
            );
            let request = request();
            let result = if streaming {
                provider
                    .stream_chat_with_context(&request, &context)
                    .await
                    .map(drop)
            } else {
                provider
                    .chat_with_context(&request, &context)
                    .await
                    .map(drop)
            };
            assert!(matches!(result, Err(ClawError::Timeout(_))));
            assert_eq!(attempts.load(Ordering::SeqCst), 1);
            assert_eq!(provider.diagnostics().physical_attempts, 1);
            assert_eq!(provider.diagnostics().failed_logical_calls, 1);
        }
    }
}
