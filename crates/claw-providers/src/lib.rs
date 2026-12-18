//! Claw Providers - LLM backend implementations

#[cfg(feature = "anthropic")]
pub mod anthropic;
#[cfg(feature = "ollama")]
pub mod ollama;
#[cfg(feature = "openai")]
pub mod openai;
mod retry;

/// Decode HTTP byte chunks without replacing a UTF-8 scalar value that is
/// split across chunk boundaries.
#[derive(Debug, Default)]
pub(crate) struct IncrementalUtf8Decoder {
    pending: Vec<u8>,
}

impl IncrementalUtf8Decoder {
    /// Decode one chunk, retaining only an incomplete UTF-8 suffix.
    pub(crate) fn decode(&mut self, bytes: &[u8]) -> String {
        if bytes.is_empty() {
            return String::new();
        }

        if self.pending.is_empty()
            && let Ok(text) = std::str::from_utf8(bytes)
        {
            return text.to_owned();
        }

        let mut input = Vec::with_capacity(self.pending.len().saturating_add(bytes.len()));
        input.extend_from_slice(&self.pending);
        input.extend_from_slice(bytes);
        self.pending.clear();

        let mut output = String::new();
        let mut offset = 0;
        while offset < input.len() {
            match std::str::from_utf8(&input[offset..]) {
                Ok(text) => {
                    output.push_str(text);
                    break;
                }
                Err(error) => {
                    let valid_len = error.valid_up_to();
                    if valid_len > 0 {
                        output
                            .push_str(&String::from_utf8_lossy(&input[offset..offset + valid_len]));
                        offset += valid_len;
                    }

                    match error.error_len() {
                        Some(error_len) => {
                            // Preserve the historical lossy behavior for a
                            // complete invalid sequence, while continuing to
                            // decode any valid suffix in this same chunk.
                            output.push('\u{FFFD}');
                            offset = offset.saturating_add(error_len);
                        }
                        None => {
                            // An incomplete scalar value is only undecodable
                            // because the next HTTP chunk has not arrived yet.
                            self.pending.extend_from_slice(&input[offset..]);
                            break;
                        }
                    }
                }
            }
        }

        output
    }

    /// Flush an incomplete final suffix using the previous lossy semantics.
    pub(crate) fn finish(&mut self) -> String {
        let pending = std::mem::take(&mut self.pending);
        String::from_utf8_lossy(&pending).into_owned()
    }
}

/// Convert a byte stream to text while preserving UTF-8 characters split over
/// adjacent chunks. The raw stream error type is intentionally retained so
/// each provider can keep its existing error mapping.
pub(crate) fn decode_utf8_stream<S, B, E>(
    stream: S,
) -> impl futures::Stream<Item = Result<String, E>>
where
    S: futures::Stream<Item = Result<B, E>> + Unpin,
    B: AsRef<[u8]>,
{
    use futures::StreamExt;

    futures::stream::unfold(
        (stream, IncrementalUtf8Decoder::default(), None::<E>, false),
        |(mut stream, mut decoder, pending_error, finished)| async move {
            if finished {
                return None;
            }

            if let Some(error) = pending_error {
                return Some((Err(error), (stream, decoder, None, false)));
            }

            match stream.next().await {
                Some(Ok(bytes)) => Some((
                    Ok(decoder.decode(bytes.as_ref())),
                    (stream, decoder, None, false),
                )),
                Some(Err(error)) => {
                    let tail = decoder.finish();
                    if tail.is_empty() {
                        Some((Err(error), (stream, decoder, None, false)))
                    } else {
                        Some((Ok(tail), (stream, decoder, Some(error), false)))
                    }
                }
                None => {
                    let tail = decoder.finish();
                    if tail.is_empty() {
                        None
                    } else {
                        Some((Ok(tail), (stream, decoder, None, true)))
                    }
                }
            }
        },
    )
    // A chunk containing only the leading bytes of a UTF-8 scalar has no
    // text yet. Feeding an empty string into a line parser can flush its
    // incomplete line, so wait for the next byte chunk instead.
    .filter(|item| futures::future::ready(!matches!(item, Ok(text) if text.is_empty())))
}

#[cfg(feature = "anthropic")]
pub use anthropic::*;
#[cfg(feature = "ollama")]
pub use ollama::*;
#[cfg(feature = "openai")]
pub use openai::*;
#[cfg(any(feature = "openai", feature = "anthropic", feature = "ollama"))]
use retry::RetryingProvider;

/// Construct the configured provider for a model.
///
/// This is the single provider-selection path shared by CLI and GUI hosts, so
/// availability checks and configuration errors cannot drift between entry
/// points.
pub fn provider_from_config(
    model: &str,
    config: &claw_config::Config,
) -> claw_api::Result<std::sync::Arc<dyn claw_api::Provider>> {
    use claw_api::ClawError;
    #[cfg(feature = "ollama")]
    use claw_config::constants::OLLAMA_DEFAULT_URL;
    use claw_config::constants::{ANTHROPIC_BASE_URL, OPENAI_BASE_URL};

    // Prefer an explicit configured model/provider match.  This keeps custom
    // OpenAI-compatible endpoints from being misrouted to Ollama merely
    // because their model name does not start with `gpt`.
    if let Some(provider) = config.providers.custom.iter().find(|provider| {
        provider.enabled
            && (provider.name == model
                || provider.model == model
                || provider.models.iter().any(|known| known == model))
    }) {
        return configured_provider(
            model,
            &provider.api_format,
            provider.api_key.clone().unwrap_or_default(),
            provider.base_url.clone(),
            config,
        );
    }

    let configured = [
        ("openai", config.providers.openai.as_ref()),
        ("azure", config.providers.azure.as_ref()),
        ("groq", config.providers.groq.as_ref()),
        ("deepseek", config.providers.deepseek.as_ref()),
        ("together", config.providers.together.as_ref()),
        ("fireworks", config.providers.fireworks.as_ref()),
        ("google", config.providers.google.as_ref()),
    ];
    if let Some((_, Some(provider))) = configured.into_iter().find(|(_, provider)| {
        provider.is_some_and(|provider| provider.enabled && provider.model == model)
    }) {
        return configured_provider(
            model,
            &provider.api_format,
            provider.api_key.clone().unwrap_or_default(),
            provider.base_url.clone().unwrap_or_else(|| {
                if provider.api_format.eq_ignore_ascii_case("anthropic") {
                    ANTHROPIC_BASE_URL.to_string()
                } else {
                    OPENAI_BASE_URL.to_string()
                }
            }),
            config,
        );
    }

    if model.starts_with("claude") {
        #[cfg(feature = "anthropic")]
        {
            let provider = config
                .providers
                .anthropic
                .as_ref()
                .filter(|provider| provider.enabled)
                .ok_or_else(|| ClawError::Config("Anthropic provider is not enabled".into()))?;
            validate_provider_options("anthropic", &config.agent)?;
            return wrap_provider(
                std::sync::Arc::new(AnthropicProvider::try_with_base_url_and_timeout(
                    provider.api_key.clone().unwrap_or_default(),
                    model.to_string(),
                    provider
                        .base_url
                        .clone()
                        .unwrap_or_else(|| ANTHROPIC_BASE_URL.to_string()),
                    provider_timeout(config),
                )?),
                config,
            );
        }
        #[cfg(not(feature = "anthropic"))]
        return Err(ClawError::Config(
            "Anthropic support is not compiled into this build".into(),
        ));
    }

    if model.starts_with("gpt") {
        #[cfg(feature = "openai")]
        {
            let provider = config
                .providers
                .openai
                .as_ref()
                .filter(|provider| provider.enabled)
                .ok_or_else(|| ClawError::Config("OpenAI provider is not enabled".into()))?;
            validate_provider_options("openai", &config.agent)?;
            return wrap_provider(
                std::sync::Arc::new(OpenAIProvider::try_with_base_url_and_timeout(
                    provider.api_key.clone().unwrap_or_default(),
                    provider
                        .base_url
                        .clone()
                        .unwrap_or_else(|| OPENAI_BASE_URL.to_string()),
                    provider_timeout(config),
                )?),
                config,
            );
        }
        #[cfg(not(feature = "openai"))]
        return Err(ClawError::Config(
            "OpenAI support is not compiled into this build".into(),
        ));
    }

    #[cfg(feature = "ollama")]
    {
        let provider = config
            .providers
            .ollama
            .as_ref()
            .filter(|provider| provider.enabled)
            .ok_or_else(|| {
                ClawError::Config(format!(
                    "No enabled provider matches model '{model}'; enable Ollama for non-Claude/GPT models"
                ))
            })?;
        let base_url = provider
            .base_url
            .clone()
            .unwrap_or_else(|| OLLAMA_DEFAULT_URL.to_string());
        match provider.api_format.trim().to_ascii_lowercase().as_str() {
            "ollama" => {
                validate_provider_options("ollama", &config.agent)?;
                wrap_provider(
                    std::sync::Arc::new(OllamaProvider::try_new_with_timeout(
                        model.to_string(),
                        base_url,
                        provider_timeout(config),
                    )?),
                    config,
                )
            }
            "openai" => {
                #[cfg(feature = "openai")]
                {
                    validate_provider_options("openai", &config.agent)?;
                    let provider =
                        std::sync::Arc::new(OpenAIProvider::try_with_base_url_and_timeout(
                            provider.api_key.clone().unwrap_or_default(),
                            base_url,
                            provider_timeout(config),
                        )?);
                    wrap_provider(
                        std::sync::Arc::new(OllamaOpenAiProvider { inner: provider }),
                        config,
                    )
                }
                #[cfg(not(feature = "openai"))]
                Err(ClawError::Config(
                    "OpenAI-compatible support is not compiled into this build".into(),
                ))
            }
            other => Err(ClawError::Config(format!(
                "unsupported Ollama api_format '{other}'; expected 'ollama' or 'openai'"
            ))),
        }
    }
    #[cfg(not(feature = "ollama"))]
    Err(ClawError::Config(
        "Ollama support is not compiled into this build".into(),
    ))
}

fn configured_provider(
    model: &str,
    api_format: &str,
    _api_key: String,
    _base_url: String,
    config: &claw_config::Config,
) -> claw_api::Result<std::sync::Arc<dyn claw_api::Provider>> {
    use claw_api::ClawError;
    validate_provider_options(api_format, &config.agent)?;
    let normalized_api_format = api_format.trim().to_ascii_lowercase();
    match normalized_api_format.as_str() {
        "openai" | "openai-responses" => {
            #[cfg(feature = "openai")]
            {
                let provider = if normalized_api_format == "openai-responses" {
                    OpenAIProvider::try_with_responses_base_url_and_timeout(
                        _api_key,
                        _base_url,
                        provider_timeout(config),
                    )?
                } else {
                    OpenAIProvider::try_with_base_url_and_timeout(
                        _api_key,
                        _base_url,
                        provider_timeout(config),
                    )?
                };
                wrap_provider(std::sync::Arc::new(provider), config)
            }
            #[cfg(not(feature = "openai"))]
            return Err(ClawError::Config(
                "OpenAI-compatible support is not compiled into this build".into(),
            ));
        }
        "anthropic" => {
            #[cfg(feature = "anthropic")]
            {
                wrap_provider(
                    std::sync::Arc::new(AnthropicProvider::try_with_base_url_and_timeout(
                        _api_key,
                        model.to_string(),
                        _base_url,
                        provider_timeout(config),
                    )?),
                    config,
                )
            }
            #[cfg(not(feature = "anthropic"))]
            return Err(ClawError::Config(
                "Anthropic support is not compiled into this build".into(),
            ));
        }
        "ollama" => {
            #[cfg(feature = "ollama")]
            {
                wrap_provider(
                    std::sync::Arc::new(OllamaProvider::try_new_with_timeout(
                        model.to_string(),
                        _base_url,
                        provider_timeout(config),
                    )?),
                    config,
                )
            }
            #[cfg(not(feature = "ollama"))]
            Err(ClawError::Config(
                "Ollama support is not compiled into this build".into(),
            ))
        }
        other => Err(ClawError::Config(format!(
            "unsupported configured provider API format '{other}' for model '{model}'"
        ))),
    }
}

/// Keep the configured built-in Ollama identity stable while using its
/// OpenAI-compatible wire protocol. The protocol adapter remains the source
/// of capabilities and diagnostics; this wrapper only preserves the provider
/// identity used by leases and presentation projections.
#[cfg(all(feature = "ollama", feature = "openai"))]
struct OllamaOpenAiProvider {
    inner: std::sync::Arc<dyn claw_api::Provider>,
}

#[cfg(all(feature = "ollama", feature = "openai"))]
#[async_trait::async_trait]
impl claw_api::Provider for OllamaOpenAiProvider {
    fn name(&self) -> &'static str {
        "ollama"
    }

    fn capabilities(&self) -> claw_api::ProviderCapabilities {
        self.inner.capabilities()
    }

    fn tool_names_for_request(
        &self,
        messages: &[std::sync::Arc<claw_api::Message>],
        input_parts: Option<&[claw_api::ContentPart]>,
    ) -> Option<Vec<String>> {
        self.inner.tool_names_for_request(messages, input_parts)
    }

    fn diagnostics(&self) -> claw_api::ProviderDiagnostics {
        self.inner.diagnostics()
    }

    async fn is_available(&self) -> bool {
        self.inner.is_available().await
    }

    async fn chat(&self, request: &claw_api::ChatRequest) -> claw_api::Result<claw_api::Response> {
        self.inner.chat(request).await
    }

    async fn stream_chat(
        &self,
        request: &claw_api::ChatRequest,
    ) -> claw_api::Result<
        Box<dyn futures::Stream<Item = claw_api::Result<claw_api::StreamChunk>> + Send + Unpin>,
    > {
        self.inner.stream_chat(request).await
    }

    async fn warmup(&self) -> claw_api::Result<()> {
        self.inner.warmup().await
    }

    async fn models(&self) -> claw_api::Result<Vec<String>> {
        self.inner.models().await
    }
}

#[cfg(any(feature = "openai", feature = "anthropic", feature = "ollama"))]
fn provider_timeout(config: &claw_config::Config) -> Option<std::time::Duration> {
    (config.agent.request_timeout_secs > 0)
        .then(|| std::time::Duration::from_secs(config.agent.request_timeout_secs))
}

#[cfg(any(feature = "openai", feature = "anthropic", feature = "ollama"))]
fn wrap_provider(
    provider: std::sync::Arc<dyn claw_api::Provider>,
    config: &claw_config::Config,
) -> claw_api::Result<std::sync::Arc<dyn claw_api::Provider>> {
    Ok(std::sync::Arc::new(RetryingProvider::new(
        provider,
        config.agent.max_retries.min(10),
    )))
}

fn validate_provider_options(
    api_format: &str,
    agent: &claw_config::AgentConfig,
) -> claw_api::Result<()> {
    validate_sampling_values(
        Some(agent.top_p),
        Some(agent.frequency_penalty),
        Some(agent.presence_penalty),
        Some(&agent.stop_sequences),
        Some(agent.max_retries),
    )?;
    let format = api_format.trim().to_ascii_lowercase();
    if matches!(format.as_str(), "anthropic")
        && (agent.top_p != 1.0 || agent.frequency_penalty != 0.0 || agent.presence_penalty != 0.0)
    {
        return Err(claw_api::ClawError::Config(
            "Anthropic provider supports stop_sequences only; non-default top_p and penalties are unsupported".into(),
        ));
    }
    if format == "openai-responses"
        && (agent.frequency_penalty != 0.0
            || agent.presence_penalty != 0.0
            || !agent.stop_sequences.is_empty())
    {
        return Err(claw_api::ClawError::Config(
            "OpenAI Responses API supports temperature and top_p; frequency_penalty, presence_penalty, and stop_sequences are unsupported".into(),
        ));
    }
    if format == "ollama" && (agent.frequency_penalty != 0.0 || agent.presence_penalty != 0.0) {
        return Err(claw_api::ClawError::Config(
            "native Ollama chat supports top_p and stop_sequences; penalties are unsupported"
                .into(),
        ));
    }
    Ok(())
}

/// Validate the sampling and retry fields before a provider can issue a
/// request.  Configuration loading performs the same validation, but the
/// provider factory is also called with in-memory snapshots in tests and by
/// compatibility hosts, so it must remain fail-closed at this boundary.
pub(crate) fn validate_chat_request(request: &claw_api::ChatRequest) -> claw_api::Result<()> {
    validate_sampling_values(
        request.top_p,
        request.frequency_penalty,
        request.presence_penalty,
        request.stop_sequences.as_deref(),
        request.max_retries,
    )
}

fn validate_sampling_values(
    top_p: Option<f32>,
    frequency_penalty: Option<f32>,
    presence_penalty: Option<f32>,
    stop_sequences: Option<&[String]>,
    max_retries: Option<u32>,
) -> claw_api::Result<()> {
    if let Some(value) = top_p
        && (!value.is_finite() || !(0.0..=1.0).contains(&value))
    {
        return Err(claw_api::ClawError::Config(
            "top_p must be between 0 and 1".to_string(),
        ));
    }
    for (name, value) in [
        ("frequency_penalty", frequency_penalty),
        ("presence_penalty", presence_penalty),
    ] {
        if let Some(value) = value
            && (!value.is_finite() || !(-2.0..=2.0).contains(&value))
        {
            return Err(claw_api::ClawError::Config(format!(
                "{name} must be between -2 and 2"
            )));
        }
    }
    if let Some(stop_sequences) = stop_sequences
        && (stop_sequences.len() > 4
            || stop_sequences
                .iter()
                .any(|stop| stop.is_empty() || stop.len() > 256))
    {
        return Err(claw_api::ClawError::Config(
            "stop_sequences must contain at most 4 entries of 1-256 bytes".to_string(),
        ));
    }
    if max_retries.is_some_and(|value| value > 10) {
        return Err(claw_api::ClawError::Config(
            "max_retries must not exceed 10".to_string(),
        ));
    }
    Ok(())
}

/// Build a shared HTTP client with proper timeouts and connection pool settings.
///
/// Timeouts:
/// - Total request: [`claw_config::constants::HTTP_REQUEST_TIMEOUT_SECS`] (30s)
/// - Connect: [`claw_config::constants::HTTP_CONNECT_TIMEOUT_SECS`] (10s)
/// - Pool idle: 90s (connections recycled after this period)
#[cfg(any(feature = "openai", feature = "anthropic", feature = "ollama"))]
pub(crate) fn build_http_client() -> std::result::Result<reqwest::Client, reqwest::Error> {
    build_http_client_with_timeout(Some(std::time::Duration::from_secs(
        claw_config::constants::HTTP_REQUEST_TIMEOUT_SECS,
    )))
}

/// Build an HTTP client with an optional provider-specific total timeout.
/// `None` leaves the total timeout unset; the runtime run budget still bounds
/// the complete operation and all retry backoff.
#[cfg(any(feature = "openai", feature = "anthropic", feature = "ollama"))]
pub(crate) fn build_http_client_with_timeout(
    timeout: Option<std::time::Duration>,
) -> std::result::Result<reqwest::Client, reqwest::Error> {
    let mut builder =
        reqwest::Client::builder().pool_idle_timeout(std::time::Duration::from_secs(90));
    if let Some(timeout) = timeout {
        // A zero request_timeout_secs deliberately leaves provider-specific
        // timeouts unset; the Agent's RunBudget remains the outer deadline.
        builder = builder
            .timeout(timeout)
            .connect_timeout(std::time::Duration::from_secs(
                claw_config::constants::HTTP_CONNECT_TIMEOUT_SECS,
            ));
    }
    builder.build()
}

/// Classify request/stream errors before their typed origin is discarded.
pub(crate) fn classify_request_error(
    operation: &str,
    error: reqwest::Error,
) -> claw_api::ClawError {
    use claw_api::ClawError;

    let message = format!("{operation}: {error}");
    if error.is_builder() || error.is_redirect() || error.is_decode() {
        ClawError::Provider(message)
    } else if error.is_timeout() {
        ClawError::Timeout(message)
    } else if error.is_connect() || error.is_request() || error.is_body() {
        ClawError::ProviderTransient(message)
    } else {
        ClawError::Provider(message)
    }
}

/// A failure while reading response bytes is not a JSON parser rejection.
pub(crate) fn classify_body_error(operation: &str, error: reqwest::Error) -> claw_api::ClawError {
    let message = format!("{operation}: {error}");
    if error.is_timeout() {
        claw_api::ClawError::Timeout(message)
    } else {
        claw_api::ClawError::ProviderTransient(message)
    }
}

/// Keep interrupted body reads distinct from a complete but invalid JSON body.
pub(crate) async fn decode_json_response<T: serde::de::DeserializeOwned>(
    response: reqwest::Response,
) -> claw_api::Result<T> {
    use claw_api::ClawError;

    let bytes = response
        .bytes()
        .await
        .map_err(|error| classify_body_error("HTTP body error", error))?;
    serde_json::from_slice(&bytes)
        .map_err(|error| ClawError::Provider(format!("Parse error: {error}")))
}

/// Classify an HTTP error response into the appropriate [`claw_api::ClawError`] variant.
///
/// Status code mapping:
/// - 401/403 → `ClawError::Auth` (authentication/authorization failure)
/// - 429 → `ClawError::RateLimit` (rate limited by provider)
/// - 408 → `ClawError::Timeout` (request timed out at server)
/// - 5xx → `ClawError::ProviderTransient` (server-side error, transient)
/// - Other → `ClawError::Provider` (client or unknown error)
///
/// This ensures the runtime recovery system can classify errors correctly:
/// `RateLimit` and `Timeout` are classified as transient (retryable),
/// while `Auth` is permanent (not retryable).
pub(crate) fn classify_http_error(status: reqwest::StatusCode, body: &str) -> claw_api::ClawError {
    use claw_api::ClawError;
    use claw_config::constants::RETRY_AFTER_HEADER;

    match status.as_u16() {
        401 | 403 => ClawError::Auth(format!("{}: {}", status, body)),
        429 => ClawError::RateLimit(format!(
            "{}: {} (check `{}` header for retry timing)",
            status, body, RETRY_AFTER_HEADER
        )),
        408 => ClawError::Timeout(format!("{}: {}", status, body)),
        _ if status.is_server_error() => {
            ClawError::ProviderTransient(format!("API error ({}): {}", status, body))
        }
        _ => ClawError::Provider(format!("API error ({}): {}", status, body)),
    }
}

/// Return the origin's transient classification, never a match on display text.
/// Durable-run and side-effect replay checks remain the caller's responsibility.
pub(crate) fn is_retryable_error(error: &claw_api::ClawError) -> bool {
    matches!(
        error,
        claw_api::ClawError::RateLimit(_)
            | claw_api::ClawError::Timeout(_)
            | claw_api::ClawError::ProviderTransient(_)
    )
}

/// Compute exponential backoff with jitter.
///
/// Returns `base_delay * 2^attempt ± 25% jitter`.
/// Jitter is deterministic per (attempt, base_delay) to aid testing,
/// but still prevents synchronized retry storms across concurrent callers.
pub fn jittered_backoff(attempt: u32, base_delay: std::time::Duration) -> std::time::Duration {
    let base = base_delay * 2u32.saturating_pow(attempt);
    // Jitter range: ±25% of the base delay
    let jitter_range = base.as_millis() / 4;
    if jitter_range == 0 {
        return base;
    }
    // Simple deterministic jitter using attempt as seed (no external rand dep)
    let jitter_offset = (attempt.wrapping_mul(2654435761) as u64) % (2 * jitter_range as u64);
    let jittered_millis = base.as_millis() as i64 - jitter_range as i64 + jitter_offset as i64;
    std::time::Duration::from_millis(jittered_millis.max(0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use claw_api::ClawError;
    #[cfg(feature = "ollama")]
    use claw_config::OllamaProviderConfig;
    use claw_config::{Config, CustomProviderConfig};

    fn custom_provider(api_format: &str) -> CustomProviderConfig {
        CustomProviderConfig {
            name: "custom".into(),
            display_name: "Custom".into(),
            base_url: "http://127.0.0.1:9000/v1".into(),
            api_key: Some("key".into()),
            model: "custom-model".into(),
            api_format: api_format.into(),
            enabled: true,
            models: vec!["custom-model".into()],
        }
    }

    #[cfg(feature = "ollama")]
    fn ollama_provider(api_format: &str) -> OllamaProviderConfig {
        OllamaProviderConfig {
            api_key: Some("local-key".into()),
            base_url: Some("http://127.0.0.1:1".into()),
            model: "llama3.2".into(),
            enabled: true,
            api_format: api_format.into(),
            display_name: None,
        }
    }

    #[cfg(feature = "openai")]
    #[test]
    fn custom_provider_routing_uses_explicit_supported_format() {
        let mut config = Config::default();
        config.providers.custom.push(custom_provider("openai"));
        let provider = provider_from_config("custom-model", &config).unwrap();
        assert_eq!(provider.name(), "openai");
    }

    #[cfg(feature = "openai")]
    #[test]
    fn custom_provider_routes_openai_responses_format_without_network() {
        let mut config = Config::default();
        config
            .providers
            .custom
            .push(custom_provider(" OpenAI-Responses "));
        let provider = provider_from_config("custom-model", &config).unwrap();
        assert_eq!(provider.name(), "openai");

        config.agent.frequency_penalty = 0.1;
        let result = provider_from_config("custom-model", &config);
        assert!(
            matches!(result, Err(ClawError::Config(message)) if message.contains("OpenAI Responses API"))
        );
    }

    #[cfg(feature = "openai")]
    #[tokio::test]
    async fn custom_provider_responses_format_uses_native_http_route() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": "completed",
                "output": [{
                    "type": "message",
                    "content": [{"type": "output_text", "text": "ok"}]
                }]
            })))
            .expect(1)
            .mount(&mock_server)
            .await;

        let mut config = Config::default();
        config.agent.max_retries = 0;
        let mut custom = custom_provider(" OpenAI-Responses ");
        custom.base_url = format!("{}/v1", mock_server.uri());
        config.providers.custom.push(custom);
        let provider = provider_from_config("custom-model", &config).unwrap();
        let mut request = provider_error_test_request();
        request.model = "custom-model".into();

        let response = provider.chat(&request).await.unwrap();
        assert_eq!(response.content.as_deref(), Some("ok"));
        let requests = mock_server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].url.path(), "/v1/responses");
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["model"], "custom-model");
        assert_eq!(body["stream"], false);
        mock_server.verify().await;
    }

    #[test]
    fn unsupported_configured_format_fails_closed() {
        let mut config = Config::default();
        config.providers.custom.push(custom_provider("google"));
        let result = provider_from_config("custom-model", &config);
        assert!(matches!(
            result,
            Err(ClawError::Config(message)) if message.contains("unsupported configured provider API format 'google'")
        ));
    }

    #[cfg(feature = "ollama")]
    #[test]
    fn builtin_ollama_native_route_is_selected_without_network() {
        let mut config = Config::default();
        config.providers.ollama = Some(ollama_provider("ollama"));

        let provider = provider_from_config("llama3.2", &config).unwrap();
        assert_eq!(provider.name(), "ollama");
    }

    #[cfg(all(feature = "ollama", feature = "openai"))]
    #[test]
    fn builtin_ollama_openai_route_is_selected_without_network() {
        let mut config = Config::default();
        config.providers.ollama = Some(ollama_provider("openai"));

        let provider = provider_from_config("llama3.2", &config).unwrap();
        assert_eq!(provider.name(), "ollama");
    }

    #[cfg(all(feature = "ollama", feature = "openai"))]
    #[tokio::test]
    async fn builtin_ollama_openai_route_uses_openai_wire_contract() {
        use claw_api::{ChatRequest, Message, Role};
        use wiremock::matchers::{body_partial_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_partial_json(serde_json::json!({
                "top_p": 0.4,
                "frequency_penalty": -0.2,
                "presence_penalty": 0.3,
                "stop": ["END"]
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{
                    "message": {"role": "assistant", "content": "ok"},
                    "finish_reason": "stop"
                }]
            })))
            .mount(&mock_server)
            .await;

        let mut config = Config::default();
        let mut ollama = ollama_provider("openai");
        ollama.base_url = Some(format!("{}/v1", mock_server.uri()));
        config.providers.ollama = Some(ollama);
        let provider = provider_from_config("llama3.2", &config).unwrap();
        assert_eq!(provider.name(), "ollama");

        let response = provider
            .chat(&ChatRequest {
                model: "llama3.2".into(),
                messages: vec![Message {
                    role: Role::User,
                    content: "hello".into(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                }],
                temperature: None,
                top_p: Some(0.4),
                frequency_penalty: Some(-0.2),
                presence_penalty: Some(0.3),
                stop_sequences: Some(vec!["END".into()]),
                request_timeout_secs: None,
                max_retries: Some(0),
                max_tokens: None,
                tools: None,
                stream: Some(false),
                input_parts: None,
            })
            .await
            .expect("OpenAI-compatible Ollama request should succeed");
        assert_eq!(response.content.as_deref(), Some("ok"));
    }

    #[cfg(feature = "ollama")]
    #[test]
    fn unsupported_ollama_api_format_fails_before_provider_creation() {
        let mut config = Config::default();
        let mut provider = ollama_provider("unsupported");
        provider.base_url = Some("http://[invalid".into());
        config.providers.ollama = Some(provider);

        let result = provider_from_config("llama3.2", &config);
        assert!(matches!(
            result,
            Err(ClawError::Config(message))
                if message.contains("unsupported Ollama api_format")
                    && !message.contains("local-key")
        ));
    }

    #[cfg(feature = "anthropic")]
    #[test]
    fn anthropic_unsupported_sampling_fails_before_network() {
        let mut config = Config::default();
        config.agent.top_p = 0.5;

        let result = provider_from_config("claude-test", &config);
        assert!(matches!(
            result,
            Err(ClawError::Config(message))
                if message.contains("Anthropic") && message.contains("unsupported")
        ));
    }

    #[test]
    fn invalid_agent_sampling_fails_before_provider_creation() {
        let mut config = Config::default();
        config.agent.top_p = f32::NAN;
        config.providers.custom.push(custom_provider("openai"));

        let result = provider_from_config("custom-model", &config);
        assert!(matches!(
            result,
            Err(ClawError::Config(message)) if message.contains("top_p")
        ));
    }

    #[test]
    fn incremental_utf8_decoder_preserves_split_cjk_and_emoji() {
        let expected = "你好，🙂";
        let bytes = expected.as_bytes();

        for split in 1..bytes.len() {
            let mut decoder = IncrementalUtf8Decoder::default();
            let mut decoded = decoder.decode(&bytes[..split]);
            decoded.push_str(&decoder.decode(&bytes[split..]));
            decoded.push_str(&decoder.finish());
            assert_eq!(decoded, expected, "UTF-8 split at byte {split}");
        }
    }

    #[tokio::test]
    async fn incremental_utf8_stream_flushes_final_invalid_suffix_lossily() {
        use futures::StreamExt;

        let chunks = futures::stream::iter([
            Ok::<Vec<u8>, &'static str>(vec![0xe4, 0xbd]),
            Ok(vec![0xa0]),
            Ok(vec![0xf0, 0x9f, 0x99]),
        ]);
        let mut stream = Box::pin(decode_utf8_stream(chunks));
        let mut decoded = String::new();
        while let Some(Ok(text)) = stream.next().await {
            decoded.push_str(&text);
        }

        assert_eq!(decoded, "你�");
    }

    #[tokio::test]
    async fn incremental_utf8_stream_skips_incomplete_scalar_chunks() {
        use futures::StreamExt;

        let bytes = "你".as_bytes();
        let chunks = futures::stream::iter([
            Ok::<Vec<u8>, &'static str>(bytes[..1].to_vec()),
            Ok(bytes[1..2].to_vec()),
            Ok(bytes[2..].to_vec()),
        ]);
        let decoded: Vec<_> = decode_utf8_stream(chunks).collect().await;
        assert_eq!(decoded, vec![Ok("你".to_string())]);
    }

    // ============ classify_http_error tests ============

    #[test]
    fn test_classify_401_returns_auth() {
        let err = classify_http_error(reqwest::StatusCode::UNAUTHORIZED, "Invalid API key");
        assert!(
            matches!(err, ClawError::Auth(_)),
            "401 should be Auth, got: {err}"
        );
        assert!(err.to_string().contains("401"));
        assert!(err.to_string().contains("Invalid API key"));
    }

    #[test]
    fn test_classify_403_returns_auth() {
        let err = classify_http_error(reqwest::StatusCode::FORBIDDEN, "Forbidden");
        assert!(
            matches!(err, ClawError::Auth(_)),
            "403 should be Auth, got: {err}"
        );
    }

    #[test]
    fn test_classify_429_returns_rate_limit() {
        let err = classify_http_error(
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            "Rate limit exceeded",
        );
        assert!(
            matches!(err, ClawError::RateLimit(_)),
            "429 should be RateLimit, got: {err}"
        );
        assert!(err.to_string().contains("429"));
        assert!(err.to_string().contains("Retry-After"));
    }

    #[test]
    fn test_classify_408_returns_timeout() {
        let err = classify_http_error(reqwest::StatusCode::REQUEST_TIMEOUT, "Request Timeout");
        assert!(
            matches!(err, ClawError::Timeout(_)),
            "408 should be Timeout, got: {err}"
        );
    }

    #[test]
    fn test_classify_500_returns_transient_provider() {
        let err = classify_http_error(
            reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            "Internal Server Error",
        );
        assert!(
            matches!(err, ClawError::ProviderTransient(_)),
            "500 should be ProviderTransient, got: {err}"
        );
        assert!(err.to_string().contains("500"));
    }

    #[test]
    fn test_classify_502_returns_transient_provider() {
        let err = classify_http_error(reqwest::StatusCode::BAD_GATEWAY, "Bad Gateway");
        assert!(matches!(err, ClawError::ProviderTransient(_)));
    }

    #[test]
    fn test_classify_503_returns_transient_provider() {
        let err = classify_http_error(
            reqwest::StatusCode::SERVICE_UNAVAILABLE,
            "Service Unavailable",
        );
        assert!(matches!(err, ClawError::ProviderTransient(_)));
    }

    #[test]
    fn test_classify_400_returns_provider() {
        let err = classify_http_error(reqwest::StatusCode::BAD_REQUEST, "Bad Request");
        assert!(
            matches!(err, ClawError::Provider(_)),
            "400 should be Provider (client error), got: {err}"
        );
    }

    #[test]
    fn test_classify_404_returns_provider() {
        let err = classify_http_error(reqwest::StatusCode::NOT_FOUND, "Not Found");
        assert!(matches!(err, ClawError::Provider(_)));
    }

    #[test]
    fn test_retry_classification_is_fail_closed_for_client_and_parse_errors() {
        assert!(is_retryable_error(&ClawError::Timeout("408".into())));
        assert!(is_retryable_error(&ClawError::RateLimit("429".into())));
        assert!(is_retryable_error(&ClawError::ProviderTransient(
            "temporarily unavailable".into()
        )));
        for message in [
            "API error (503): unavailable",
            "HTTP error: invalid URL",
            "Stream error: invalid JSON",
            "Warmup error: invalid configuration",
        ] {
            assert!(!is_retryable_error(&ClawError::Provider(message.into())));
        }
        assert!(!is_retryable_error(&ClawError::Provider(
            "API error (400): invalid request".into(),
        )));
        assert!(!is_retryable_error(&ClawError::Provider(
            "Parse error: malformed response".into(),
        )));
        assert!(!is_retryable_error(&ClawError::Auth("401".into())));
    }

    #[test]
    fn http_status_classification_reaches_runtime_without_body_text_escalation() {
        for (status, retryable, code) in [
            (400, false, "provider"),
            (401, false, "auth"),
            (403, false, "auth"),
            (408, true, "timeout"),
            (413, false, "provider"),
            (429, true, "rate_limit"),
            (500, true, "provider"),
            (503, true, "provider"),
        ] {
            let error = classify_http_error(
                reqwest::StatusCode::from_u16(status).unwrap(),
                "HTTP error: API error (503): misleading upstream text",
            );
            let projected = claw_api::RuntimeErrorInfo::from_error(&error);
            assert_eq!(is_retryable_error(&error), retryable, "status {status}");
            assert_eq!(projected.retryable, retryable, "status {status}");
            assert_eq!(projected.code, code);
            assert!(!projected.recovery_required);
        }
    }

    #[tokio::test]
    async fn malformed_request_stays_permanent_despite_http_error_prefix() {
        let error = reqwest::Client::new()
            .get("http://[invalid")
            .send()
            .await
            .unwrap_err();
        assert!(error.is_builder());
        let error = classify_request_error("HTTP error", error);
        assert!(matches!(error, ClawError::Provider(_)));
        assert!(!is_retryable_error(&error));
        assert!(!claw_api::RuntimeErrorInfo::from_error(&error).retryable);
    }

    #[tokio::test]
    async fn interrupted_http_body_remains_transient_before_json_decoding() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 512];
            while !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                let count = stream.read(&mut chunk).await.unwrap();
                assert!(count > 0, "request ended before its headers");
                request.extend_from_slice(&chunk[..count]);
                assert!(
                    request.len() <= 4096,
                    "request headers exceeded fixture bound"
                );
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 128\r\nConnection: close\r\n\r\n{")
                .await
                .unwrap();
            stream.shutdown().await.unwrap();
        });
        let response = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(2))
            .build()
            .unwrap()
            .get(format!("http://{address}/"))
            .send()
            .await
            .unwrap();
        let error = decode_json_response::<serde_json::Value>(response)
            .await
            .unwrap_err();
        server.await.unwrap();
        assert!(matches!(error, ClawError::ProviderTransient(_)));
        assert!(is_retryable_error(&error));
        assert!(claw_api::RuntimeErrorInfo::from_error(&error).retryable);
    }

    #[cfg(any(feature = "openai", feature = "anthropic", feature = "ollama"))]
    fn providers_for_error_tests(base_url: &str) -> Vec<Box<dyn claw_api::Provider>> {
        vec![
            #[cfg(feature = "openai")]
            Box::new(
                openai::OpenAIProvider::try_with_base_url("test-key".into(), base_url.into())
                    .unwrap(),
            ),
            #[cfg(feature = "anthropic")]
            Box::new(
                anthropic::AnthropicProvider::try_with_base_url_and_timeout(
                    "test-key".into(),
                    "test-model".into(),
                    base_url.into(),
                    Some(std::time::Duration::from_secs(2)),
                )
                .unwrap(),
            ),
            #[cfg(feature = "ollama")]
            Box::new(
                ollama::OllamaProvider::try_new("test-model".into(), base_url.into()).unwrap(),
            ),
        ]
    }

    #[cfg(any(feature = "openai", feature = "anthropic", feature = "ollama"))]
    fn provider_error_test_request() -> claw_api::ChatRequest {
        claw_api::ChatRequest {
            model: "test-model".into(),
            messages: vec![claw_api::Message {
                role: claw_api::Role::User,
                content: "hello".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            }],
            temperature: None,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop_sequences: None,
            request_timeout_secs: Some(2),
            max_retries: Some(0),
            max_tokens: Some(16),
            tools: None,
            stream: None,
            input_parts: None,
        }
    }

    #[cfg(any(feature = "openai", feature = "anthropic", feature = "ollama"))]
    #[tokio::test]
    async fn provider_http_classification_survives_adapters_and_runtime_projection() {
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let providers = providers_for_error_tests(&server.uri());
        let request = provider_error_test_request();
        for (status, retryable) in [(400, false), (413, false), (429, true), (500, true)] {
            server.reset().await;
            Mock::given(wiremock::matchers::any())
                .respond_with(
                    ResponseTemplate::new(status)
                        .set_body_string("HTTP error: API error (503): misleading text"),
                )
                .mount(&server)
                .await;
            for provider in &providers {
                let error = provider.chat(&request).await.unwrap_err();
                assert_eq!(
                    claw_api::RuntimeErrorInfo::from_error(&error).retryable,
                    retryable,
                    "{} chat {status}",
                    provider.name()
                );
                let error = provider
                    .stream_chat(&request)
                    .await
                    .err()
                    .expect("HTTP status must reject stream establishment");
                assert_eq!(
                    claw_api::RuntimeErrorInfo::from_error(&error).retryable,
                    retryable,
                    "{} stream {status}",
                    provider.name()
                );
                let error = provider.warmup().await.unwrap_err();
                assert_eq!(
                    claw_api::RuntimeErrorInfo::from_error(&error).retryable,
                    retryable,
                    "{} warmup {status}",
                    provider.name()
                );
            }
        }
    }

    #[cfg(any(feature = "openai", feature = "anthropic", feature = "ollama"))]
    #[tokio::test]
    async fn complete_invalid_json_is_permanent_across_provider_adapters() {
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(
                ResponseTemplate::new(200).set_body_string("HTTP error: API error (503): not JSON"),
            )
            .mount(&server)
            .await;
        let request = provider_error_test_request();
        for provider in providers_for_error_tests(&server.uri()) {
            let error = provider.chat(&request).await.unwrap_err();
            assert!(
                matches!(error, ClawError::Provider(_)),
                "{}: {error}",
                provider.name()
            );
            assert!(!is_retryable_error(&error));
            assert!(!claw_api::RuntimeErrorInfo::from_error(&error).retryable);
        }
    }

    // ============ jittered_backoff tests ============

    #[test]
    fn test_jittered_backoff_base_preserved() {
        let base = std::time::Duration::from_secs(1);
        let delay = jittered_backoff(0, base);
        // For attempt=0: base=1s, jitter_range=250ms
        // Delay should be between 750ms and 1250ms
        assert!(
            delay >= std::time::Duration::from_millis(750),
            "delay {:?} should be >= 750ms",
            delay
        );
        assert!(
            delay <= std::time::Duration::from_millis(1250),
            "delay {:?} should be <= 1250ms",
            delay
        );
    }

    #[test]
    fn test_jittered_backoff_exponential_growth() {
        let base = std::time::Duration::from_secs(1);
        let d0 = jittered_backoff(0, base);
        let d1 = jittered_backoff(1, base);
        let d2 = jittered_backoff(2, base);
        let d3 = jittered_backoff(3, base);
        // Rough check: each level should be approximately 2x the previous
        // (with jitter overlap possible, so just check ranges)
        // d0: ~1s, d1: ~2s, d2: ~4s, d3: ~8s
        assert!(d1 > d0, "d1 ({:?}) > d0 ({:?})", d1, d0);
        assert!(d2 > d1, "d2 ({:?}) > d1 ({:?})", d2, d1);
        assert!(d3 > d2, "d3 ({:?}) > d2 ({:?})", d3, d2);
    }

    #[test]
    fn test_jittered_backoff_zero_base() {
        let base = std::time::Duration::from_millis(0);
        let delay = jittered_backoff(5, base);
        assert_eq!(delay, std::time::Duration::from_millis(0));
    }

    #[test]
    fn test_jittered_backoff_deterministic() {
        let base = std::time::Duration::from_secs(1);
        let d1 = jittered_backoff(3, base);
        let d2 = jittered_backoff(3, base);
        assert_eq!(d1, d2, "Same inputs should produce same output");
    }

    #[test]
    fn test_jittered_backoff_different_attempts_differ() {
        let base = std::time::Duration::from_secs(2);
        let mut delays: Vec<std::time::Duration> =
            (0..8).map(|i| jittered_backoff(i, base)).collect();
        // At least some should be different (not all identical due to jitter)
        delays.dedup();
        assert!(
            delays.len() > 1,
            "Different attempts should produce varied delays (dedup count: {})",
            delays.len()
        );
    }
}
