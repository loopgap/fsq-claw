//! Provider trait for LLM backends

use crate::error::Result;
use crate::types::{ChatRequest, ContentPart, Message, Response, StreamChunk};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use std::sync::Arc;
use std::time::Instant;

/// Trusted request limits and identity passed to a provider adapter.
#[derive(Debug, Clone)]
pub struct ProviderRequestContext {
    pub call_id: String,
    pub trace_id: String,
    pub deadline: Instant,
    pub deadline_utc: DateTime<Utc>,
    pub max_request_bytes: usize,
    pub max_response_bytes: usize,
}

/// Stable reasons for capabilities that are not available.
///
/// The enum is serializable and copyable for presentation adapters. Use
/// [`ProviderCapabilityReason::as_str`] for the stable human-readable text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ProviderCapabilityReason {
    #[serde(rename = "unverified_tool_contract")]
    UnverifiedToolContract,
    #[serde(rename = "unverified_streaming_tool_calls")]
    UnverifiedStreamingToolCalls,
    #[serde(rename = "unverified_model_discovery")]
    UnverifiedModelDiscovery,
    #[serde(rename = "structured_output_unavailable")]
    StructuredOutputUnavailable,
    #[serde(rename = "multimodal_input_unavailable")]
    MultimodalInputUnavailable,
    #[serde(rename = "anthropic_streaming_tool_calls_unavailable")]
    AnthropicStreamingToolCallsUnavailable,
}

impl ProviderCapabilityReason {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnverifiedToolContract => {
                "The provider adapter does not expose a verified tool contract."
            }
            Self::UnverifiedStreamingToolCalls => {
                "The provider adapter does not expose verified streaming tool calls."
            }
            Self::UnverifiedModelDiscovery => {
                "The provider adapter does not expose a verified model discovery endpoint."
            }
            Self::StructuredOutputUnavailable => {
                "Structured output is not implemented by the provider adapter."
            }
            Self::MultimodalInputUnavailable => {
                "Multimodal input is not implemented by the provider adapter."
            }
            Self::AnthropicStreamingToolCallsUnavailable => {
                "Anthropic streaming tool calls are unavailable in the current SSE adapter; use the durable non-streaming path."
            }
        }
    }
}

impl std::fmt::Display for ProviderCapabilityReason {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Stable limitation reasons for each provider capability.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProviderCapabilityLimitations {
    pub tools: Option<ProviderCapabilityReason>,
    pub streaming_tool_calls: Option<ProviderCapabilityReason>,
    pub model_discovery: Option<ProviderCapabilityReason>,
    pub structured_output: Option<ProviderCapabilityReason>,
    pub multimodal_input: Option<ProviderCapabilityReason>,
}

/// Wire-level multimodal formats verified by a provider adapter.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MultimodalInputFormats {
    pub image_url: bool,
    pub image_base64: bool,
}

/// Declares the protocol features a provider can safely receive and emit.
///
/// Presentation layers must use this projection to show unsupported features
/// as unavailable instead of inferring support from a model name. A capability
/// set is conservative: a feature is advertised only when the provider
/// adapter can preserve its semantics end to end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProviderCapabilities {
    pub tools: bool,
    pub streaming_tool_calls: bool,
    pub model_discovery: bool,
    pub structured_output: bool,
    pub multimodal_input: bool,
    pub multimodal_input_formats: MultimodalInputFormats,
    pub limitation_reasons: ProviderCapabilityLimitations,
}

/// Read-only provider attempt counters. Logical calls count model-level
/// operations; physical attempts include retries and stream setup attempts are
/// tracked separately for diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProviderDiagnostics {
    pub logical_calls: u64,
    pub physical_attempts: u64,
    pub retries: u64,
    pub failed_logical_calls: u64,
    pub stream_setup_attempts: u64,
}

impl ProviderCapabilities {
    #[must_use]
    pub fn text_only() -> Self {
        Self {
            tools: false,
            streaming_tool_calls: false,
            model_discovery: false,
            structured_output: false,
            multimodal_input: false,
            multimodal_input_formats: MultimodalInputFormats::default(),
            limitation_reasons: ProviderCapabilityLimitations {
                tools: Some(ProviderCapabilityReason::UnverifiedToolContract),
                streaming_tool_calls: Some(ProviderCapabilityReason::UnverifiedStreamingToolCalls),
                model_discovery: Some(ProviderCapabilityReason::UnverifiedModelDiscovery),
                structured_output: Some(ProviderCapabilityReason::StructuredOutputUnavailable),
                multimodal_input: Some(ProviderCapabilityReason::MultimodalInputUnavailable),
            },
        }
    }

    #[must_use]
    pub fn openai_chat_completions() -> Self {
        Self {
            tools: true,
            streaming_tool_calls: true,
            model_discovery: true,
            structured_output: false,
            multimodal_input: true,
            multimodal_input_formats: MultimodalInputFormats {
                image_url: true,
                image_base64: true,
            },
            limitation_reasons: ProviderCapabilityLimitations {
                structured_output: Some(ProviderCapabilityReason::StructuredOutputUnavailable),
                ..ProviderCapabilityLimitations::default()
            },
        }
    }

    #[must_use]
    pub fn anthropic_messages() -> Self {
        Self {
            tools: true,
            streaming_tool_calls: false,
            model_discovery: true,
            structured_output: false,
            multimodal_input: true,
            multimodal_input_formats: MultimodalInputFormats {
                image_url: true,
                image_base64: true,
            },
            limitation_reasons: ProviderCapabilityLimitations {
                streaming_tool_calls: Some(
                    ProviderCapabilityReason::AnthropicStreamingToolCallsUnavailable,
                ),
                structured_output: Some(ProviderCapabilityReason::StructuredOutputUnavailable),
                ..ProviderCapabilityLimitations::default()
            },
        }
    }

    #[must_use]
    pub fn ollama_chat() -> Self {
        Self {
            tools: true,
            streaming_tool_calls: true,
            model_discovery: true,
            structured_output: false,
            multimodal_input: true,
            multimodal_input_formats: MultimodalInputFormats {
                image_url: false,
                image_base64: true,
            },
            limitation_reasons: ProviderCapabilityLimitations {
                structured_output: Some(ProviderCapabilityReason::StructuredOutputUnavailable),
                ..ProviderCapabilityLimitations::default()
            },
        }
    }

    /// Conservatively combine capabilities for a failover provider.
    ///
    /// A feature is advertised only when every possible backend preserves it.
    /// This prevents presentation layers from enabling a feature that may be
    /// routed to a less capable fallback backend.
    #[cfg(test)] // 生产代码未调用（failover 能力合并未接线），仅本文件测试使用
    #[must_use]
    pub fn conservative_intersection<I>(capabilities: I) -> Self
    where
        I: IntoIterator<Item = Self>,
    {
        let capabilities: Vec<Self> = capabilities.into_iter().collect();
        if capabilities.is_empty() {
            return Self::text_only();
        }

        let tools = capabilities.iter().all(|value| value.tools);
        let streaming_tool_calls = capabilities.iter().all(|value| value.streaming_tool_calls);
        let model_discovery = capabilities.iter().all(|value| value.model_discovery);
        let structured_output = capabilities.iter().all(|value| value.structured_output);
        let multimodal_input = capabilities.iter().all(|value| value.multimodal_input);
        let multimodal_input_formats = MultimodalInputFormats {
            image_url: capabilities
                .iter()
                .all(|value| value.multimodal_input_formats.image_url),
            image_base64: capabilities
                .iter()
                .all(|value| value.multimodal_input_formats.image_base64),
        };

        let first_reason = |supported: bool, value: &str| {
            if supported {
                None
            } else {
                capabilities
                    .iter()
                    .find_map(|capability| match value {
                        "tools" => capability.limitation_reasons.tools,
                        "streaming_tool_calls" | "streaming tool calls" => {
                            capability.limitation_reasons.streaming_tool_calls
                        }
                        "model_discovery" => capability.limitation_reasons.model_discovery,
                        "structured_output" => capability.limitation_reasons.structured_output,
                        "multimodal_input" => capability.limitation_reasons.multimodal_input,
                        _ => None,
                    })
                    .or_else(|| Some(default_reason(value)))
            }
        };

        fn default_reason(value: &str) -> ProviderCapabilityReason {
            match value {
                "tools" => ProviderCapabilityReason::UnverifiedToolContract,
                "streaming_tool_calls" | "streaming tool calls" => {
                    ProviderCapabilityReason::UnverifiedStreamingToolCalls
                }
                "model_discovery" => ProviderCapabilityReason::UnverifiedModelDiscovery,
                "structured_output" => ProviderCapabilityReason::StructuredOutputUnavailable,
                "multimodal_input" => ProviderCapabilityReason::MultimodalInputUnavailable,
                _ => ProviderCapabilityReason::UnverifiedToolContract,
            }
        }

        Self {
            tools,
            streaming_tool_calls,
            model_discovery,
            structured_output,
            multimodal_input,
            multimodal_input_formats,
            limitation_reasons: ProviderCapabilityLimitations {
                tools: first_reason(tools, "tools"),
                streaming_tool_calls: first_reason(streaming_tool_calls, "streaming tool calls"),
                model_discovery: first_reason(model_discovery, "model discovery"),
                structured_output: first_reason(structured_output, "structured output"),
                multimodal_input: first_reason(multimodal_input, "multimodal input"),
            },
        }
    }
}

/// Trait for LLM providers
#[async_trait]
pub trait Provider: Send + Sync {
    /// Get the provider name
    fn name(&self) -> &'static str;

    /// Stable host-selected isolation key; never derived from model output.
    fn resource_identity(&self) -> String {
        format!("provider:{}", self.name())
    }

    /// Identify the trusted resource used by this already-built request.
    /// The default groups all requests under the provider's stable identity.
    fn resource_identity_for(&self, _request: &ChatRequest) -> String {
        self.resource_identity()
    }

    /// Select declarations from shared history for a deterministic request, without I/O.
    /// `None` retains the bound catalog. The runtime intersects these names with
    /// that catalog; this projection never grants tool permissions.
    #[must_use]
    fn tool_names_for_request(
        &self,
        _messages: &[Arc<Message>],
        _input_parts: Option<&[ContentPart]>,
    ) -> Option<Vec<String>> {
        None
    }

    /// Return the explicitly supported protocol feature set.
    ///
    /// The default is conservative so third-party providers cannot silently
    /// advertise capabilities they do not implement.
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::text_only()
    }

    /// Return immutable diagnostics without exposing prompts, responses or
    /// credentials. Wrappers may override this to report attempt counters.
    fn diagnostics(&self) -> ProviderDiagnostics {
        ProviderDiagnostics::default()
    }

    /// Whether cancelling a run may drop pending completion futures and streams.
    /// Providers that opt in must release request resources when dropped.
    fn supports_request_cancellation(&self) -> bool {
        false
    }

    /// Whether the adapter enforces `ProviderRequestContext` limits as request
    /// and response content is accepted and retained. Transient network-stack
    /// buffers require a separate operating-system memory limit.
    fn supports_bounded_io(&self) -> bool {
        false
    }

    /// Check if the provider is available
    async fn is_available(&self) -> bool;

    /// Send a chat completion request
    async fn chat(&self, request: &ChatRequest) -> Result<Response>;

    /// Execute with the trusted parent identity and deadline.
    async fn chat_with_context(
        &self,
        request: &ChatRequest,
        _context: &ProviderRequestContext,
    ) -> Result<Response> {
        self.chat(request).await
    }

    /// Send a streaming chat completion request
    async fn stream_chat(
        &self,
        request: &ChatRequest,
    ) -> Result<Box<dyn futures::Stream<Item = Result<StreamChunk>> + Send + Unpin>>;

    /// Stream with the trusted parent identity and deadline.
    async fn stream_chat_with_context(
        &self,
        request: &ChatRequest,
        _context: &ProviderRequestContext,
    ) -> Result<Box<dyn futures::Stream<Item = Result<StreamChunk>> + Send + Unpin>> {
        self.stream_chat(request).await
    }

    /// Warm up the provider connection
    async fn warmup(&self) -> Result<()>;

    /// Get available models
    async fn models(&self) -> Result<Vec<String>>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{ClawError, Result};
    use async_trait::async_trait;

    struct MockProvider {
        provider_name: &'static str,
        available: bool,
    }

    #[async_trait]
    impl Provider for MockProvider {
        fn name(&self) -> &'static str {
            self.provider_name
        }
        async fn is_available(&self) -> bool {
            self.available
        }
        async fn chat(&self, _request: &ChatRequest) -> Result<Response> {
            Ok(Response {
                content: Some("mock response".into()),
                tool_calls: None,
                finish_reason: Some("stop".into()),
                usage: None,
            })
        }
        async fn stream_chat(
            &self,
            _request: &ChatRequest,
        ) -> Result<Box<dyn futures::Stream<Item = Result<StreamChunk>> + Send + Unpin>> {
            Err(ClawError::Provider("stream not supported".into()))
        }
        async fn warmup(&self) -> Result<()> {
            Ok(())
        }
        async fn models(&self) -> Result<Vec<String>> {
            Ok(vec!["model-1".into(), "model-2".into()])
        }
    }

    #[test]
    fn test_provider_name() {
        let p = MockProvider {
            provider_name: "openai",
            available: true,
        };
        assert_eq!(p.name(), "openai");
        assert!(p.tool_names_for_request(&[], None).is_none());
    }

    #[test]
    fn test_capabilities_expose_stable_limitations() {
        let capabilities = ProviderCapabilities::anthropic_messages();
        assert!(capabilities.tools);
        assert!(!capabilities.streaming_tool_calls);
        assert_eq!(
            capabilities.limitation_reasons.streaming_tool_calls,
            Some(ProviderCapabilityReason::AnthropicStreamingToolCallsUnavailable)
        );
        assert_eq!(
            ProviderCapabilityReason::AnthropicStreamingToolCallsUnavailable.as_str(),
            "Anthropic streaming tool calls are unavailable in the current SSE adapter; use the durable non-streaming path."
        );
        assert!(capabilities.limitation_reasons.structured_output.is_some());
    }

    #[test]
    fn test_conservative_intersection_fails_closed() {
        let combined = ProviderCapabilities::conservative_intersection([
            ProviderCapabilities::openai_chat_completions(),
            ProviderCapabilities::anthropic_messages(),
        ]);
        assert!(combined.tools);
        assert!(!combined.streaming_tool_calls);
        assert!(combined.limitation_reasons.streaming_tool_calls.is_some());
    }

    #[tokio::test]
    async fn test_provider_is_available() {
        let p = MockProvider {
            provider_name: "test",
            available: true,
        };
        assert!(p.is_available().await);
    }

    #[tokio::test]
    async fn test_provider_is_not_available() {
        let p = MockProvider {
            provider_name: "test",
            available: false,
        };
        assert!(!p.is_available().await);
    }

    #[tokio::test]
    async fn test_provider_chat() {
        let p = MockProvider {
            provider_name: "test",
            available: true,
        };
        let req = ChatRequest {
            model: "test".into(),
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
        };
        let resp = p.chat(&req).await.unwrap();
        assert_eq!(resp.content.unwrap(), "mock response");
    }

    #[tokio::test]
    async fn test_provider_warmup() {
        let p = MockProvider {
            provider_name: "test",
            available: true,
        };
        assert!(p.warmup().await.is_ok());
    }

    #[tokio::test]
    async fn test_provider_models() {
        let p = MockProvider {
            provider_name: "test",
            available: true,
        };
        let models = p.models().await.unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0], "model-1");
    }

    #[tokio::test]
    async fn test_provider_stream_chat_unsupported() {
        let p = MockProvider {
            provider_name: "test",
            available: true,
        };
        let req = ChatRequest {
            model: "test".into(),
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
            stream: Some(true),
            input_parts: None,
        };
        let result = p.stream_chat(&req).await;
        assert!(result.is_err());
    }
}
