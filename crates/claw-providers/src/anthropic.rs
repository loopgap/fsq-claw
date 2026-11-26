#![cfg(feature = "anthropic")]

//! Anthropic provider implementation

use async_trait::async_trait;
use claw_api::Result;
use claw_api::{ChatRequest, ClawError, Provider, Response, StreamChunk};
use claw_config::constants::{
    ANTHROPIC_API_VERSION, ANTHROPIC_BASE_URL, CONTENT_TYPE_JSON, HEADER_CONTENT_TYPE,
};
use futures::StreamExt;
use reqwest::Client;
use serde::{Deserialize, Serialize};

// ============ SSE Event Types ============

/// Anthropic SSE event wrapper - used to detect event type
#[derive(Debug, Deserialize)]
struct AnthropicSSEEvent {
    #[serde(rename = "type")]
    event_type: String,
}

/// `content_block_delta` event payload
#[derive(Debug, Deserialize)]
struct AnthropicContentBlockDelta {
    #[serde(rename = "type")]
    _event_type: String,
    #[serde(rename = "index")]
    _index: u32,
    delta: AnthropicDelta,
}

/// Delta inside `content_block_delta`
#[derive(Debug, Deserialize)]
struct AnthropicDelta {
    #[serde(rename = "type")]
    _delta_type: String,
    text: Option<String>,
}

/// `message_delta` event payload (carries `finish_reason`)
#[derive(Debug, Deserialize)]
struct AnthropicMessageDelta {
    #[serde(rename = "type")]
    _event_type: String,
    delta: AnthropicMessageDeltaInner,
}

#[derive(Debug, Deserialize)]
struct AnthropicMessageDeltaInner {
    stop_reason: Option<String>,
}

/// SSE error event payload
#[derive(Debug, Deserialize)]
struct AnthropicSSEError {
    #[serde(rename = "type")]
    _event_type: String,
    error: AnthropicSSEErrorDetail,
}

#[derive(Debug, Deserialize)]
struct AnthropicSSEErrorDetail {
    #[serde(rename = "type")]
    _error_type: String,
    message: String,
}

// ============ SSE Parser ============

/// Parsed result from a single SSE event
#[derive(Debug)]
enum SSEEvent {
    /// Text delta from `content_block_delta`
    TextDelta(String),
    /// Message completed with finish reason
    MessageStop(Option<String>),
    /// Ping event (no-op)
    Ping,
    /// Error event
    Error(String),
    /// Other event types we don't handle
    Ignored,
}

/// Parse a single SSE event block (the `data:` payload after blank line)
///
/// SSE format per Anthropic API:
/// ```text
/// event: content_block_delta
/// data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello"}}
/// ```
fn parse_sse_event(data: &str) -> SSEEvent {
    let data = data.trim();
    if data.is_empty() {
        return SSEEvent::Ignored;
    }

    // First pass: detect event type
    let event_type = match serde_json::from_str::<AnthropicSSEEvent>(data) {
        Ok(e) => e.event_type,
        Err(_) => return SSEEvent::Ignored,
    };

    match event_type.as_str() {
        "content_block_delta" => match serde_json::from_str::<AnthropicContentBlockDelta>(data) {
            Ok(delta) => {
                if let Some(text) = delta.delta.text {
                    SSEEvent::TextDelta(text)
                } else {
                    SSEEvent::Ignored
                }
            }
            Err(_) => SSEEvent::Ignored,
        },
        "message_delta" => match serde_json::from_str::<AnthropicMessageDelta>(data) {
            Ok(msg_delta) => SSEEvent::MessageStop(msg_delta.delta.stop_reason),
            Err(_) => SSEEvent::Ignored,
        },
        "message_stop" => SSEEvent::MessageStop(None),
        "ping" => SSEEvent::Ping,
        "error" => match serde_json::from_str::<AnthropicSSEError>(data) {
            Ok(err) => SSEEvent::Error(err.error.message),
            Err(_) => SSEEvent::Error("Unknown SSE error".into()),
        },
        // message_start, content_block_start, content_block_stop → no-op
        _ => SSEEvent::Ignored,
    }
}

/// SSE line-level parser that accumulates lines and emits complete events.
///
/// Handles:
/// - `event:` lines (ignored, type comes from JSON)
/// - `data:` lines (accumulated; multi-line data concatenated)
/// - blank lines (emits accumulated data as one event)
struct SSEParser {
    /// Buffer for current event's data lines (cleared on event boundary)
    data_buffer: String,
    /// Buffer for an incomplete line carried across chunk boundaries.
    /// When a chunk ends without a trailing `\n`, the trailing fragment
    /// is stored here and prepended to the next chunk's input.
    line_buffer: String,
}

impl SSEParser {
    fn new() -> Self {
        Self {
            data_buffer: String::new(),
            line_buffer: String::new(),
        }
    }

    /// Feed raw bytes (potentially containing multiple SSE events)
    /// and return parsed events.
    fn feed(&mut self, input: &str) -> Vec<SSEEvent> {
        let mut events = Vec::new();

        // Prepend any incomplete line fragment from the previous chunk.
        let combined = if self.line_buffer.is_empty() {
            input.to_string()
        } else {
            let mut tmp = std::mem::take(&mut self.line_buffer);
            tmp.push_str(input);
            tmp
        };

        let mut lines: Vec<&str> = combined.split_terminator('\n').collect();

        // If the input did not end with `\n`, the last fragment is an
        // incomplete line — save it for the next chunk.
        if !combined.ends_with('\n')
            && let Some(last) = lines.pop()
        {
            self.line_buffer = last.to_string();
        }

        for line in &lines {
            let line = line.trim_end_matches('\r');

            if line.is_empty() {
                // Blank line = event boundary
                if !self.data_buffer.is_empty() {
                    let data = self.data_buffer.clone();
                    self.data_buffer.clear();
                    events.push(parse_sse_event(&data));
                }
            } else if let Some(data) = line.strip_prefix("data: ") {
                // Data line: accumulate (multi-line data support per SSE spec)
                if !self.data_buffer.is_empty() {
                    self.data_buffer.push('\n');
                }
                self.data_buffer.push_str(data);
            } else if line.starts_with("event: ") {
                // Event type line - we get type from JSON instead, so skip
            } else if line.starts_with(':') {
                // Comment line (SSE spec) - ignore
            }
            // Other lines ignored
        }

        events
    }
}

/// Anthropic API request
#[derive(Debug, Serialize)]
struct AnthropicRequest {
    model: String,
    max_tokens: u32,
    messages: Vec<AnthropicMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop_sequences: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<AnthropicTool>>,
}

#[derive(Debug, Serialize)]
struct AnthropicTool {
    name: String,
    description: String,
    input_schema: serde_json::Value,
}

/// Anthropic message
/// content 可以是纯字符串或 content block 数组 (用于 `tool_result`)
#[derive(Debug, Serialize, Deserialize)]
struct AnthropicMessage {
    role: String,
    content: serde_json::Value,
}

/// Anthropic API response
#[derive(Debug, Deserialize)]
struct AnthropicResponse {
    content: Vec<AnthropicContent>,
    stop_reason: Option<String>,
    usage: Option<AnthropicUsage>,
}

/// Anthropic content block
#[derive(Debug, Deserialize)]
struct AnthropicContent {
    #[serde(rename = "type")]
    content_type: String,
    text: Option<String>,
    // tool_use fields
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    input: Option<serde_json::Value>,
}

/// Anthropic usage
#[derive(Debug, Deserialize)]
struct AnthropicUsage {
    input_tokens: u32,
    output_tokens: u32,
}

#[derive(Debug, Deserialize)]
struct AnthropicModelsResponse {
    data: Vec<AnthropicModel>,
}

#[derive(Debug, Deserialize)]
struct AnthropicModel {
    id: String,
}

/// Anthropic provider
pub struct AnthropicProvider {
    client: std::result::Result<Client, String>,
    api_key: String,
    _model: String,
    base_url: String,
}

impl AnthropicProvider {
    /// Create a new Anthropic provider
    #[must_use]
    pub fn new(api_key: String, model: String) -> Self {
        Self {
            client: crate::build_http_client().map_err(|e| e.to_string()),
            api_key,
            _model: model,
            base_url: ANTHROPIC_BASE_URL.to_string(),
        }
    }

    /// Create a new Anthropic provider and return initialization errors.
    ///
    /// # Errors
    ///
    /// Returns an error if the HTTP client cannot be constructed.
    pub fn try_new(api_key: String, model: String) -> Result<Self> {
        Ok(Self {
            client: Ok(crate::build_http_client()
                .map_err(|e| ClawError::Provider(format!("Failed to build HTTP client: {e}")))?),
            api_key,
            _model: model,
            base_url: ANTHROPIC_BASE_URL.to_string(),
        })
    }

    /// Create a new Anthropic provider with custom base URL
    #[cfg(test)] // 生产代码未调用（生产用 try_new/try_with_base_url），仅本文件测试使用
    #[must_use]
    pub fn with_base_url(api_key: String, model: String, base_url: String) -> Self {
        Self {
            client: crate::build_http_client().map_err(|e| e.to_string()),
            api_key,
            _model: model,
            base_url,
        }
    }

    /// Create a new Anthropic provider with custom base URL and return initialization errors.
    ///
    /// # Errors
    ///
    /// Returns an error if the HTTP client cannot be constructed.
    pub fn try_with_base_url(api_key: String, model: String, base_url: String) -> Result<Self> {
        Self::try_with_base_url_and_timeout(
            api_key,
            model,
            base_url,
            Some(std::time::Duration::from_secs(
                claw_config::constants::HTTP_REQUEST_TIMEOUT_SECS,
            )),
        )
    }

    /// Create an Anthropic provider with an optional total request timeout.
    pub fn try_with_base_url_and_timeout(
        api_key: String,
        model: String,
        base_url: String,
        timeout: Option<std::time::Duration>,
    ) -> Result<Self> {
        Ok(Self {
            client: Ok(crate::build_http_client_with_timeout(timeout)
                .map_err(|e| ClawError::Provider(format!("Failed to build HTTP client: {e}")))?),
            api_key,
            _model: model,
            base_url,
        })
    }

    fn client(&self) -> Result<&Client> {
        self.client
            .as_ref()
            .map_err(|e| ClawError::Provider(format!("HTTP client is unavailable: {e}")))
    }

    fn apply_request_timeout(
        builder: reqwest::RequestBuilder,
        request: &ChatRequest,
    ) -> reqwest::RequestBuilder {
        match request.request_timeout_secs {
            Some(seconds) if seconds > 0 => {
                builder.timeout(std::time::Duration::from_secs(seconds))
            }
            _ => builder,
        }
    }

    fn convert_messages(
        messages: &[claw_api::Message],
        input_parts: Option<&std::sync::Arc<Vec<claw_api::ContentPart>>>,
    ) -> Result<(Vec<AnthropicMessage>, Option<String>)> {
        let projected = claw_api::ProviderMessage::project(
            messages,
            input_parts.map(|parts| parts.as_slice()),
        )?;
        let mut system = Vec::new();
        let mut output = Vec::new();
        for projection in projected {
            let message = projection.message;
            match message.role {
                claw_api::Role::System => {
                    system.push(message.content.text_projection().into_owned())
                }
                claw_api::Role::User => output.push(AnthropicMessage {
                    role: "user".into(),
                    content: match projection.user_parts.as_ref() {
                        Some(parts) => serde_json::Value::Array(
                            parts
                                .iter()
                                .map(Self::convert_content_part)
                                .collect::<Result<Vec<_>>>()?,
                        ),
                        None => serde_json::Value::String(
                            message.content.text_projection().into_owned(),
                        ),
                    },
                }),
                claw_api::Role::Assistant => {
                    let content = if let Some(calls) = &message.tool_calls {
                        let text = message.content.text_projection();
                        let mut blocks = Vec::new();
                        if !text.is_empty() {
                            blocks.push(serde_json::json!({"type":"text","text":text}));
                        }
                        for call in calls {
                            let arguments: serde_json::Value = serde_json::from_str(
                                &call.function.arguments,
                            )
                            .map_err(|error| {
                                ClawError::Serialization(format!(
                                    "invalid Anthropic tool arguments: {error}"
                                ))
                            })?;
                            blocks.push(serde_json::json!({"type":"tool_use","id":call.id,"name":call.function.name,"input":arguments}));
                        }
                        serde_json::Value::Array(blocks)
                    } else {
                        serde_json::Value::String(message.content.text_projection().into_owned())
                    };
                    output.push(AnthropicMessage {
                        role: "assistant".into(),
                        content,
                    });
                }
                claw_api::Role::Tool => {
                    let call_id = message.tool_call_id.as_deref().ok_or_else(|| {
                        ClawError::Serialization(
                            "Anthropic tool result is missing its tool_call_id".into(),
                        )
                    })?;
                    let parts = projection.tool_parts()?;
                    let content = if parts.iter().any(|part| {
                        matches!(
                            part,
                            claw_api::ContentPart::ImageBase64 { .. }
                                | claw_api::ContentPart::ImageUrl { .. }
                        )
                    }) {
                        serde_json::Value::Array(
                            parts
                                .iter()
                                .map(Self::convert_content_part)
                                .collect::<Result<Vec<_>>>()?,
                        )
                    } else {
                        serde_json::Value::String(message.content.text_projection().into_owned())
                    };
                    let mut block = serde_json::json!({"type":"tool_result","tool_use_id":call_id,"content":content});
                    if projection.tool_is_error() {
                        block["is_error"] = true.into();
                    }
                    output.push(AnthropicMessage {
                        role: "user".into(),
                        content: serde_json::json!([block]),
                    });
                }
            }
        }
        Ok((output, (!system.is_empty()).then(|| system.join("\n\n"))))
    }
    fn convert_content_part(part: &claw_api::ContentPart) -> Result<serde_json::Value> {
        Ok(match part {
            claw_api::ContentPart::ImageRef { .. } => {
                return Err(ClawError::Context(
                    "provider image reference has not been hydrated".into(),
                ));
            }
            claw_api::ContentPart::Text { text } => serde_json::json!({
                "type": "text",
                "text": text,
            }),
            claw_api::ContentPart::FileText { name, text, .. } => serde_json::json!({
                "type": "text",
                "text": format!("[Attached file: {name}]\n{text}"),
            }),
            claw_api::ContentPart::ImageUrl { url, .. } => serde_json::json!({
                "type": "image",
                "source": {
                    "type": "url",
                    "url": url,
                }
            }),
            claw_api::ContentPart::ImageBase64 {
                media_type, data, ..
            } => serde_json::json!({
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": media_type,
                    "data": data,
                }
            }),
        })
    }

    fn convert_tools(
        tools: Option<&std::sync::Arc<Vec<claw_api::ToolDefinition>>>,
    ) -> Option<Vec<AnthropicTool>> {
        tools.filter(|tools| !tools.is_empty()).map(|tools| {
            tools
                .iter()
                .map(|tool| AnthropicTool {
                    name: tool.function.name.clone(),
                    description: tool.function.description.clone(),
                    input_schema: tool.function.parameters.clone(),
                })
                .collect()
        })
    }

    fn validate_request(request: &ChatRequest) -> Result<()> {
        crate::validate_chat_request(request)?;
        if request
            .top_p
            .is_some_and(|value| (value - 1.0).abs() > f32::EPSILON)
            || request
                .frequency_penalty
                .is_some_and(|value| value.abs() > f32::EPSILON)
            || request
                .presence_penalty
                .is_some_and(|value| value.abs() > f32::EPSILON)
        {
            return Err(ClawError::Config(
                "Anthropic provider supports temperature and stop_sequences; non-default top_p and penalties are unsupported"
                    .to_string(),
            ));
        }
        Ok(())
    }
}

#[async_trait]
impl Provider for AnthropicProvider {
    fn name(&self) -> &'static str {
        "anthropic"
    }

    fn capabilities(&self) -> claw_api::ProviderCapabilities {
        claw_api::ProviderCapabilities::anthropic_messages()
    }

    async fn is_available(&self) -> bool {
        !self.api_key.is_empty() && self.client.is_ok()
    }

    async fn chat(&self, request: &ChatRequest) -> Result<Response> {
        Self::validate_request(request)?;
        let model = request.model.clone();
        let (messages, system) =
            Self::convert_messages(&request.messages, request.input_parts.as_ref())?;
        let anthropic_request = AnthropicRequest {
            model,
            max_tokens: request
                .max_tokens
                .unwrap_or(claw_config::constants::DEFAULT_MAX_TOKENS),
            messages,
            system,
            temperature: request.temperature,
            stream: Some(false),
            stop_sequences: request
                .stop_sequences
                .clone()
                .filter(|stops| !stops.is_empty()),
            tools: Self::convert_tools(request.tools.as_ref()),
        };

        let url = format!("{}/v1/messages", self.base_url);

        let response = Self::apply_request_timeout(
            self.client()?
                .post(&url)
                .header("x-api-key", &self.api_key)
                .header("anthropic-version", ANTHROPIC_API_VERSION)
                .header(HEADER_CONTENT_TYPE, CONTENT_TYPE_JSON)
                .json(&anthropic_request),
            request,
        )
        .send()
        .await
        .map_err(|e| ClawError::Provider(format!("HTTP error: {e}")))?;

        let status = response.status();
        if !status.is_success() {
            let error_text = response
                .text()
                .await
                .unwrap_or_else(|_| "Unknown error".to_string());
            return Err(crate::classify_http_error(status, &error_text));
        }

        let anthropic_response: AnthropicResponse = response
            .json()
            .await
            .map_err(|e| ClawError::Provider(format!("Parse error: {e}")))?;

        let mut text_parts = Vec::new();
        let mut tool_calls = Vec::new();

        for c in &anthropic_response.content {
            if c.content_type == "tool_use" {
                if let (Some(id), Some(name), Some(input)) = (&c.id, &c.name, &c.input) {
                    tool_calls.push(claw_api::ToolCall {
                        id: id.clone(),
                        function: claw_api::FunctionCall {
                            name: name.clone(),
                            arguments: serde_json::to_string(input).unwrap_or_default(),
                        },
                    });
                }
            } else if let Some(text) = &c.text {
                text_parts.push(text.clone());
            }
        }

        let content = if text_parts.is_empty() {
            None
        } else {
            Some(text_parts.join(""))
        };

        let tool_calls = if tool_calls.is_empty() {
            None
        } else {
            Some(tool_calls)
        };

        let usage = anthropic_response.usage.map(|u| claw_api::Usage {
            prompt_tokens: u.input_tokens,
            completion_tokens: u.output_tokens,
            total_tokens: u.input_tokens + u.output_tokens,
        });

        Ok(Response {
            content,
            tool_calls,
            finish_reason: anthropic_response.stop_reason,
            usage,
        })
    }

    async fn stream_chat(
        &self,
        request: &ChatRequest,
    ) -> Result<Box<dyn futures::Stream<Item = Result<StreamChunk>> + Send + Unpin>> {
        Self::validate_request(request)?;
        if request
            .tools
            .as_ref()
            .is_some_and(|tools| !tools.is_empty())
        {
            return Err(ClawError::Provider(
                "Anthropic streaming tool calls are unavailable; use the durable non-streaming path"
                    .to_string(),
            ));
        }
        let model = request.model.clone();
        let (messages, system) =
            Self::convert_messages(&request.messages, request.input_parts.as_ref())?;
        let anthropic_request = AnthropicRequest {
            model,
            max_tokens: request
                .max_tokens
                .unwrap_or(claw_config::constants::DEFAULT_MAX_TOKENS),
            messages,
            system,
            temperature: request.temperature,
            stream: Some(true),
            stop_sequences: request
                .stop_sequences
                .clone()
                .filter(|stops| !stops.is_empty()),
            tools: Self::convert_tools(request.tools.as_ref()),
        };

        let url = format!("{}/v1/messages", self.base_url);

        let response = Self::apply_request_timeout(
            self.client()?
                .post(&url)
                .header("x-api-key", &self.api_key)
                .header("anthropic-version", ANTHROPIC_API_VERSION)
                .header(HEADER_CONTENT_TYPE, CONTENT_TYPE_JSON)
                .json(&anthropic_request),
            request,
        )
        .send()
        .await
        .map_err(|e| ClawError::Provider(format!("HTTP error: {e}")))?;

        let status = response.status();
        if !status.is_success() {
            let error_text = response
                .text()
                .await
                .unwrap_or_else(|_| "Unknown error".to_string());
            return Err(crate::classify_http_error(status, &error_text));
        }

        let stream = crate::decode_utf8_stream(response.bytes_stream());
        let mut sse_parser = SSEParser::new();
        let mapped = stream.flat_map(move |item| {
            match item {
                Ok(text) => {
                    let events = sse_parser.feed(&text);
                    let chunks: Vec<_> = events
                        .into_iter()
                        .filter_map(|event| match event {
                            SSEEvent::TextDelta(text) => Some(Ok(StreamChunk {
                                delta: claw_api::Delta {
                                    content: Some(text),
                                    tool_calls: None,
                                },
                                finish_reason: None,
                            })),
                            SSEEvent::MessageStop(finish_reason) => Some(Ok(StreamChunk {
                                delta: claw_api::Delta {
                                    content: None,
                                    tool_calls: None,
                                },
                                finish_reason,
                            })),
                            SSEEvent::Error(msg) => {
                                Some(Err(ClawError::Provider(format!("SSE error: {msg}"))))
                            }
                            // Ping and Ignored → filter out
                            _ => None,
                        })
                        .collect();
                    futures::stream::iter(chunks)
                }
                Err(e) => futures::stream::iter(vec![Err(ClawError::Provider(format!(
                    "Stream error: {e}"
                )))]),
            }
        });

        Ok(Box::new(Box::pin(mapped)))
    }

    async fn warmup(&self) -> Result<()> {
        // Health check via GET /v1/models - no tokens consumed
        let url = format!("{}/v1/models", self.base_url);
        let response = self
            .client()?
            .get(&url)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", ANTHROPIC_API_VERSION)
            .send()
            .await
            .map_err(|e| ClawError::Provider(format!("Warmup error: {e}")))?;

        if response.status().is_success() {
            Ok(())
        } else {
            Err(ClawError::Provider("Warmup failed".to_string()))
        }
    }

    async fn models(&self) -> Result<Vec<String>> {
        let url = format!("{}/v1/models", self.base_url);
        let response = self
            .client()?
            .get(&url)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", ANTHROPIC_API_VERSION)
            .send()
            .await
            .map_err(|e| ClawError::Provider(format!("HTTP error: {e}")))?;
        let status = response.status();
        if !status.is_success() {
            let body = response
                .text()
                .await
                .unwrap_or_else(|_| "Unknown error".to_string());
            return Err(crate::classify_http_error(status, &body));
        }
        let payload: AnthropicModelsResponse = response
            .json()
            .await
            .map_err(|e| ClawError::Provider(format!("Parse error: {e}")))?;
        Ok(payload.data.into_iter().map(|model| model.id).collect())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn native_tool_results_preserve_media_order_and_error_flag() {
        let messages = vec![claw_api::Message {
            role: claw_api::Role::Tool,
            name: Some("observe".into()),
            tool_calls: None,
            tool_call_id: Some("camera-call".into()),
            content: claw_api::ToolOutput {
                is_error: true,
                content: vec![
                    claw_api::ToolContent::Text {
                        text: "before image".into(),
                    },
                    claw_api::ToolContent::Binary {
                        mime_type: "image/png".into(),
                        data: vec![1, 2],
                    },
                    claw_api::ToolContent::Text {
                        text: "after image".into(),
                    },
                ],
            }
            .into(),
        }];
        let (projected, _) = super::AnthropicProvider::convert_messages(&messages, None).unwrap();
        let result = &projected[0].content[0];
        assert_eq!(result["tool_use_id"], "camera-call");
        assert_eq!(result["is_error"], true);
        assert_eq!(result["content"][0]["text"], "before image");
        assert_eq!(result["content"][1]["source"]["data"], "AQI=");
        assert_eq!(result["content"][2]["text"], "after image");
        assert!(matches!(
            messages[0].content,
            claw_api::MessageContent::Tool(_)
        ));
    }
    use super::*;
    use claw_api::{Message, Role};
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn make_request() -> ChatRequest {
        ChatRequest {
            model: "claude-3-5-sonnet-20241022".into(),
            messages: vec![Message {
                role: Role::User,
                content: "Hello".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            }],
            temperature: None,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop_sequences: None,
            request_timeout_secs: None,
            max_retries: None,
            max_tokens: Some(100),
            tools: None,
            stream: None,
            input_parts: None,
        }
    }

    #[test]
    fn test_new_default_base_url() {
        let provider =
            AnthropicProvider::new("sk-ant-key123".into(), "claude-3-5-sonnet-20241022".into());
        assert_eq!(provider.base_url, "https://api.anthropic.com");
    }

    #[test]
    fn test_with_base_url() {
        let provider = AnthropicProvider::with_base_url(
            "sk-ant-key123".into(),
            "claude-3".into(),
            "https://custom.anthropic.com".into(),
        );
        assert_eq!(provider.base_url, "https://custom.anthropic.com");
    }

    #[test]
    fn request_timeout_is_only_attached_when_positive() {
        let client = Client::new();
        for timeout in [None, Some(0)] {
            let mut request = make_request();
            request.request_timeout_secs = timeout;
            let built =
                AnthropicProvider::apply_request_timeout(client.post("http://localhost"), &request)
                    .build()
                    .unwrap();
            assert!(built.timeout().is_none());
        }

        let mut request = make_request();
        request.request_timeout_secs = Some(7);
        let built =
            AnthropicProvider::apply_request_timeout(client.post("http://localhost"), &request)
                .build()
                .unwrap();
        assert_eq!(
            built.timeout().copied(),
            Some(std::time::Duration::from_secs(7))
        );
    }

    #[test]
    fn default_optional_fields_are_omitted_from_anthropic_wire() {
        let payload = serde_json::to_value(AnthropicRequest {
            model: "claude-test".into(),
            max_tokens: 100,
            messages: Vec::new(),
            system: None,
            temperature: None,
            stream: Some(false),
            stop_sequences: None,
            tools: None,
        })
        .unwrap();
        assert_eq!(
            payload,
            serde_json::json!({
                "model": "claude-test",
                "max_tokens": 100,
                "messages": [],
                "stream": false
            })
        );
    }

    #[test]
    fn test_name() {
        let provider = AnthropicProvider::new("key".into(), "model".into());
        assert_eq!(provider.name(), "anthropic");
    }

    #[tokio::test]
    async fn test_chat_tool_contract_preserves_request_and_response() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .and(body_partial_json(serde_json::json!({
                "tools": [{
                    "name": "lookup",
                    "description": "lookup data",
                    "input_schema": {"type": "object"}
                }]
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "content": [{
                    "type": "tool_use",
                    "id": "toolu_123",
                    "name": "lookup",
                    "input": {"city": "Paris"}
                }],
                "stop_reason": "tool_use",
                "usage": {"input_tokens": 4, "output_tokens": 3}
            })))
            .mount(&mock_server)
            .await;

        let provider =
            AnthropicProvider::with_base_url("key".into(), "claude-test".into(), mock_server.uri());
        let mut request = make_request();
        request.tools = Some(std::sync::Arc::new(vec![claw_api::ToolDefinition {
            tool_type: "function".into(),
            function: claw_api::FunctionDefinition {
                name: "lookup".into(),
                description: "lookup data".into(),
                parameters: serde_json::json!({"type": "object"}),
            },
        }]));

        let response = provider.chat(&request).await.unwrap();
        let tool_call = response.tool_calls.unwrap().remove(0);
        assert_eq!(tool_call.id, "toolu_123");
        assert_eq!(tool_call.function.name, "lookup");
        assert_eq!(tool_call.function.arguments, r#"{"city":"Paris"}"#);
    }

    #[tokio::test]
    async fn stop_sequences_are_forwarded_without_unsupported_sampling_fields() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .and(body_partial_json(serde_json::json!({
                "temperature": 0.7,
                "stop_sequences": ["END"]
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "content": [{"type": "text", "text": "ok"}],
                "stop_reason": "end_turn"
            })))
            .mount(&mock_server)
            .await;

        let provider =
            AnthropicProvider::with_base_url("key".into(), "claude-test".into(), mock_server.uri());
        let mut request = make_request();
        request.temperature = Some(0.7);
        request.stop_sequences = Some(vec!["END".to_string()]);

        let response = provider.chat(&request).await.expect("request succeeds");
        assert_eq!(response.content.as_deref(), Some("ok"));
    }

    #[test]
    fn test_tool_result_without_id_fails_closed() {
        let result = AnthropicProvider::convert_messages(
            &[Message {
                role: Role::Tool,
                content: "result".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            }],
            None,
        );
        assert!(matches!(result, Err(ClawError::Serialization(_))));
    }

    #[test]
    fn test_convert_messages_maps_base64_image_block() {
        let messages = vec![Message {
            role: Role::User,
            content: "describe".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }];
        let parts = std::sync::Arc::new(vec![claw_api::ContentPart::ImageBase64 {
            media_type: "image/jpeg".into(),
            data: "aGVsbG8=".into(),
            detail: None,
        }]);
        let (converted, _) = AnthropicProvider::convert_messages(&messages, Some(&parts)).unwrap();
        assert_eq!(converted[0].content[0]["type"], "text");
        assert_eq!(converted[0].content[1]["type"], "image");
        assert_eq!(converted[0].content[1]["source"]["type"], "base64");
        assert_eq!(
            converted[0].content[1]["source"]["media_type"],
            "image/jpeg"
        );
    }

    #[tokio::test]
    async fn test_stream_tool_calls_fail_closed_when_unavailable() {
        let provider = AnthropicProvider::new("key".into(), "model".into());
        let mut request = make_request();
        request.tools = Some(std::sync::Arc::new(vec![claw_api::ToolDefinition {
            tool_type: "function".into(),
            function: claw_api::FunctionDefinition {
                name: "lookup".into(),
                description: "lookup data".into(),
                parameters: serde_json::json!({"type":"object"}),
            },
        }]));
        let error = match provider.stream_chat(&request).await {
            Ok(_) => panic!("streaming tool calls must fail closed"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("unavailable"));
    }

    #[test]
    fn test_is_available_with_key() {
        let provider = AnthropicProvider::new("valid-key".into(), "model".into());
        assert!(futures::executor::block_on(provider.is_available()));
    }

    #[test]
    fn test_is_available_empty_key() {
        let provider = AnthropicProvider::new("".into(), "model".into());
        assert!(!futures::executor::block_on(provider.is_available()));
    }

    #[test]
    fn test_convert_messages_all_roles() {
        let messages = vec![
            Message {
                role: Role::System,
                content: "system msg".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            Message {
                role: Role::User,
                content: "user msg".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            Message {
                role: Role::Assistant,
                content: "assistant msg".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            Message {
                role: Role::Tool,
                content: "tool result".into(),
                name: None,
                tool_call_id: Some("toolu_123".into()),
                tool_calls: None,
            },
        ];
        let (converted, system) = AnthropicProvider::convert_messages(&messages, None).unwrap();
        // System 消息被提取到 system parameter，不在 messages 数组中
        assert_eq!(
            converted.len(),
            3,
            "Should have User, Assistant, Tool (system extracted)"
        );
        assert_eq!(converted[0].role, "user", "User should map to user");
        assert_eq!(
            converted[1].role, "assistant",
            "Assistant should map to assistant"
        );
        assert_eq!(
            converted[2].role, "user",
            "Tool should map to user with tool_result"
        );
        // 验证 system 消息被正确提取
        assert_eq!(
            system,
            Some("system msg".to_string()),
            "System should be extracted to system parameter"
        );
        // 验证 content 类型
        assert_eq!(
            converted[0].content,
            serde_json::Value::String("user msg".into())
        );
        assert_eq!(
            converted[1].content,
            serde_json::Value::String("assistant msg".into())
        );
        // 验证 tool_result 格式
        let tool_content = &converted[2].content;
        let tool_arr = tool_content
            .as_array()
            .expect("Tool content should be array");
        assert_eq!(tool_arr.len(), 1);
        assert_eq!(tool_arr[0]["type"], "tool_result");
        assert_eq!(tool_arr[0]["tool_use_id"], "toolu_123");
        assert_eq!(tool_arr[0]["content"], "tool result");
    }

    #[test]
    fn test_convert_messages_empty() {
        let messages: Vec<Message> = vec![];
        let (converted, system) = AnthropicProvider::convert_messages(&messages, None).unwrap();
        assert!(converted.is_empty());
        assert!(system.is_none());
    }

    #[tokio::test]
    async fn test_models_returns_multiple() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(r#"{"data":[{"id":"claude-test"},{"id":"claude-small"}]}"#),
            )
            .mount(&mock_server)
            .await;
        let provider =
            AnthropicProvider::with_base_url("key".into(), "model".into(), mock_server.uri());
        let models = provider.models().await.unwrap();
        assert_eq!(models, vec!["claude-test", "claude-small"]);
    }

    #[test]
    fn test_anthropic_tool_use_deserialize() {
        let json = r#"{
            "content": [
                {"type": "text", "text": "I'll check the weather."},
                {"type": "tool_use", "id": "toolu_abc", "name": "get_weather", "input": {"city": "NYC"}}
            ],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 10, "output_tokens": 20}
        }"#;
        let resp: AnthropicResponse = serde_json::from_str(json).unwrap();
        assert_eq!(resp.content.len(), 2);
        assert_eq!(resp.content[0].content_type, "text");
        assert_eq!(
            resp.content[0].text.as_deref(),
            Some("I'll check the weather.")
        );
        assert_eq!(resp.content[1].content_type, "tool_use");
        assert_eq!(resp.content[1].id.as_deref(), Some("toolu_abc"));
        assert_eq!(resp.content[1].name.as_deref(), Some("get_weather"));
        assert!(resp.content[1].input.is_some());
    }

    #[test]
    fn test_anthropic_tool_use_none_when_absent() {
        let json = r#"{
            "content": [{"type": "text", "text": "Hello!"}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 5, "output_tokens": 10}
        }"#;
        let resp: AnthropicResponse = serde_json::from_str(json).unwrap();
        assert_eq!(resp.content.len(), 1);
        assert_eq!(resp.content[0].content_type, "text");
        assert!(resp.content[0].id.is_none());
        assert!(resp.content[0].name.is_none());
    }

    #[test]
    fn test_anthropic_multiple_tool_uses() {
        let json = r#"{
            "content": [
                {"type": "tool_use", "id": "t1", "name": "read_file", "input": {"path": "a.txt"}},
                {"type": "tool_use", "id": "t2", "name": "write_file", "input": {"path": "b.txt"}}
            ],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 10, "output_tokens": 20}
        }"#;
        let resp: AnthropicResponse = serde_json::from_str(json).unwrap();
        assert_eq!(resp.content.len(), 2);
        assert_eq!(resp.content[0].id.as_deref(), Some("t1"));
        assert_eq!(resp.content[0].name.as_deref(), Some("read_file"));
        assert_eq!(resp.content[1].id.as_deref(), Some("t2"));
        assert_eq!(resp.content[1].name.as_deref(), Some("write_file"));
    }

    // ============ Error Path Tests ============

    #[tokio::test]
    async fn test_chat_invalid_api_key_401() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(401).set_body_string("Invalid API key"))
            .mount(&mock_server)
            .await;

        let provider = AnthropicProvider::with_base_url(
            "invalid-key".into(),
            "claude-3-5-sonnet-20241022".into(),
            mock_server.uri(),
        );

        let result = provider.chat(&make_request()).await;
        assert!(result.is_err());
        let err = result.unwrap_err();
        // 401 → ClawError::Auth (permanent, non-retryable)
        assert!(
            matches!(err, claw_api::ClawError::Auth(_)),
            "401 should be Auth error, got: {err}"
        );
        assert!(err.to_string().contains("Invalid API key"));
    }

    #[tokio::test]
    async fn test_chat_forbidden_403() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(403).set_body_string("Forbidden"))
            .mount(&mock_server)
            .await;

        let provider = AnthropicProvider::with_base_url(
            "invalid-key".into(),
            "claude-3-5-sonnet-20241022".into(),
            mock_server.uri(),
        );

        let result = provider.chat(&make_request()).await;
        assert!(result.is_err());
        let err = result.unwrap_err();
        // 403 → ClawError::Auth (permanent, non-retryable)
        assert!(
            matches!(err, claw_api::ClawError::Auth(_)),
            "403 should be Auth error, got: {err}"
        );
    }

    #[tokio::test]
    async fn test_chat_rate_limit_429() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(429).set_body_string("Rate limit exceeded"))
            .mount(&mock_server)
            .await;

        let provider = AnthropicProvider::with_base_url(
            "key".into(),
            "claude-3-5-sonnet-20241022".into(),
            mock_server.uri(),
        );

        let result = provider.chat(&make_request()).await;
        assert!(result.is_err());
        let err = result.unwrap_err();
        // 429 → ClawError::RateLimit (transient, retryable)
        assert!(
            matches!(err, claw_api::ClawError::RateLimit(_)),
            "429 should be RateLimit error, got: {err}"
        );
        assert!(err.to_string().contains("Retry-After"));
    }

    #[tokio::test]
    async fn test_chat_server_error_500() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(500).set_body_string("Internal Server Error"))
            .mount(&mock_server)
            .await;

        let provider = AnthropicProvider::with_base_url(
            "key".into(),
            "claude-3-5-sonnet-20241022".into(),
            mock_server.uri(),
        );

        let result = provider.chat(&make_request()).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("API error"));
    }

    #[tokio::test]
    async fn test_chat_network_error_unreachable() {
        let provider = AnthropicProvider::with_base_url(
            "key".into(),
            "claude-3-5-sonnet-20241022".into(),
            "http://127.0.0.1:1".into(),
        );

        let result = provider.chat(&make_request()).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("HTTP error"));
    }

    #[tokio::test]
    async fn test_chat_parse_error_invalid_json() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_string("not valid json"))
            .mount(&mock_server)
            .await;

        let provider = AnthropicProvider::with_base_url(
            "key".into(),
            "claude-3-5-sonnet-20241022".into(),
            mock_server.uri(),
        );

        let result = provider.chat(&make_request()).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Parse error"));
    }

    #[tokio::test]
    async fn test_chat_parse_error_empty_response() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_string(""))
            .mount(&mock_server)
            .await;

        let provider = AnthropicProvider::with_base_url(
            "key".into(),
            "claude-3-5-sonnet-20241022".into(),
            mock_server.uri(),
        );

        let result = provider.chat(&make_request()).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Parse error"));
    }

    #[tokio::test]
    async fn test_chat_parse_error_malformed_json() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{\"broken\""))
            .mount(&mock_server)
            .await;

        let provider = AnthropicProvider::with_base_url(
            "key".into(),
            "claude-3-5-sonnet-20241022".into(),
            mock_server.uri(),
        );

        let result = provider.chat(&make_request()).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Parse error"));
    }

    #[tokio::test]
    async fn test_stream_chat_invalid_api_key_401() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(401).set_body_string("Unauthorized"))
            .mount(&mock_server)
            .await;

        let provider = AnthropicProvider::with_base_url(
            "invalid-key".into(),
            "claude-3-5-sonnet-20241022".into(),
            mock_server.uri(),
        );

        let result = provider.stream_chat(&make_request()).await;
        assert!(result.is_err());
        if let Err(e) = result {
            assert!(
                matches!(e, claw_api::ClawError::Auth(_)),
                "401 stream should be Auth error, got: {e}"
            );
        }
    }

    #[tokio::test]
    async fn test_stream_chat_network_error() {
        let provider = AnthropicProvider::with_base_url(
            "key".into(),
            "claude-3-5-sonnet-20241022".into(),
            "http://127.0.0.1:1".into(),
        );

        let result = provider.stream_chat(&make_request()).await;
        assert!(result.is_err());
        if let Err(e) = result {
            assert!(e.to_string().contains("HTTP error"));
        }
    }

    #[tokio::test]
    async fn test_warmup_invalid_api_key_401() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(401).set_body_string("Unauthorized"))
            .mount(&mock_server)
            .await;

        let provider = AnthropicProvider::with_base_url(
            "invalid-key".into(),
            "claude-3-5-sonnet-20241022".into(),
            mock_server.uri(),
        );

        let result = provider.warmup().await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Warmup failed"));
    }

    #[tokio::test]
    async fn test_warmup_network_error() {
        let provider = AnthropicProvider::with_base_url(
            "key".into(),
            "claude-3-5-sonnet-20241022".into(),
            "http://127.0.0.1:1".into(),
        );

        let result = provider.warmup().await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Warmup error"));
    }

    #[tokio::test]
    async fn test_warmup_uses_get_not_post() {
        let mock_server = MockServer::start().await;
        // Only expect GET /v1/models - no POST to /v1/messages
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": []})))
            .mount(&mock_server)
            .await;

        let provider = AnthropicProvider::with_base_url(
            "test-key".into(),
            "claude-3-5-sonnet-20241022".into(),
            mock_server.uri(),
        );

        let result = provider.warmup().await;
        assert!(result.is_ok(), "warmup should succeed with GET /v1/models");
    }

    // ============ SSE Parser Tests ============

    #[test]
    fn test_anthropic_sse_parse_content_block_delta() {
        let mut parser = SSEParser::new();
        let input = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}\n\n";
        let events = parser.feed(input);
        assert_eq!(events.len(), 1);
        match &events[0] {
            SSEEvent::TextDelta(text) => assert_eq!(text, "Hello"),
            _ => panic!("Expected TextDelta"),
        }
    }

    #[test]
    fn test_anthropic_sse_parse_multiple_deltas() {
        let mut parser = SSEParser::new();
        let input = concat!(
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\" world\"}}\n\n",
        );
        let events = parser.feed(input);
        assert_eq!(events.len(), 2);
        match &events[0] {
            SSEEvent::TextDelta(t) => assert_eq!(t, "Hello"),
            _ => panic!("Expected TextDelta"),
        }
        match &events[1] {
            SSEEvent::TextDelta(t) => assert_eq!(t, " world"),
            _ => panic!("Expected TextDelta"),
        }
    }

    #[test]
    fn test_anthropic_sse_parse_message_stop() {
        let mut parser = SSEParser::new();
        let input = "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
        let events = parser.feed(input);
        assert_eq!(events.len(), 1);
        match &events[0] {
            SSEEvent::MessageStop(reason) => assert!(reason.is_none()),
            _ => panic!("Expected MessageStop"),
        }
    }

    #[test]
    fn test_anthropic_sse_parse_message_delta_with_stop_reason() {
        let mut parser = SSEParser::new();
        let input = "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":15}}\n\n";
        let events = parser.feed(input);
        assert_eq!(events.len(), 1);
        match &events[0] {
            SSEEvent::MessageStop(reason) => assert_eq!(reason.as_deref(), Some("end_turn")),
            _ => panic!("Expected MessageStop"),
        }
    }

    #[test]
    fn test_anthropic_sse_parse_ping() {
        let mut parser = SSEParser::new();
        let input = "event: ping\ndata: {\"type\":\"ping\"}\n\n";
        let events = parser.feed(input);
        assert_eq!(events.len(), 1);
        match &events[0] {
            SSEEvent::Ping => {}
            _ => panic!("Expected Ping"),
        }
    }

    #[test]
    fn test_anthropic_sse_parse_error() {
        let mut parser = SSEParser::new();
        let input = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
        let events = parser.feed(input);
        assert_eq!(events.len(), 1);
        match &events[0] {
            SSEEvent::Error(msg) => assert_eq!(msg, "Overloaded"),
            _ => panic!("Expected Error"),
        }
    }

    #[test]
    fn test_anthropic_sse_parse_ignored_events() {
        let mut parser = SSEParser::new();
        let input = concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        );
        let events = parser.feed(input);
        // All three should be Ignored (no text content)
        assert_eq!(events.len(), 3);
        for event in &events {
            match event {
                SSEEvent::Ignored => {}
                _ => panic!("Expected Ignored for non-delta events"),
            }
        }
    }

    #[test]
    fn test_anthropic_sse_parse_full_conversation() {
        let mut parser = SSEParser::new();
        // Simulates a full Anthropic streaming response
        let input = concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_123\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-3-5-sonnet-20241022\"}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"I am\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\" Claude.\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":10}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        );
        let events = parser.feed(input);
        // Should get: Ignored, Ignored, TextDelta("I am"), TextDelta(" Claude."), Ignored, MessageStop(Some("end_turn")), MessageStop(None)
        assert_eq!(events.len(), 7);
        match &events[0] {
            SSEEvent::Ignored => {}
            _ => panic!("Expected Ignored"),
        }
        match &events[1] {
            SSEEvent::Ignored => {}
            _ => panic!("Expected Ignored"),
        }
        match &events[2] {
            SSEEvent::TextDelta(t) => assert_eq!(t, "I am"),
            _ => panic!("Expected TextDelta"),
        }
        match &events[3] {
            SSEEvent::TextDelta(t) => assert_eq!(t, " Claude."),
            _ => panic!("Expected TextDelta"),
        }
        match &events[4] {
            SSEEvent::Ignored => {}
            _ => panic!("Expected Ignored"),
        }
        match &events[5] {
            SSEEvent::MessageStop(r) => assert_eq!(r.as_deref(), Some("end_turn")),
            _ => panic!("Expected MessageStop"),
        }
        match &events[6] {
            SSEEvent::MessageStop(r) => assert!(r.is_none()),
            _ => panic!("Expected MessageStop"),
        }
    }

    #[test]
    fn test_anthropic_sse_parse_chunked_delivery() {
        // Simulates SSE data arriving split across multiple HTTP chunks.
        // A data: line is split mid-JSON across two chunks; the parser
        // must buffer the incomplete line and only parse once the newline arrives.
        let mut parser = SSEParser::new();

        // Chunk 1: complete event: line + partial data: line (no trailing \n)
        let events1 = parser.feed("event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel");
        // The data line has no trailing newline yet, so it is buffered in data_buffer.
        // No event boundary (blank line) has been seen, so zero events are emitted.
        assert_eq!(
            events1.len(),
            0,
            "no event emitted until blank-line boundary"
        );

        // Chunk 2: remainder of the data line + blank line (event boundary)
        let events2 = parser.feed("lo\"}}\n\n");
        assert_eq!(
            events2.len(),
            1,
            "should emit one complete event after buffering"
        );
        match &events2[0] {
            SSEEvent::TextDelta(t) => assert_eq!(t, "Hello"),
            other => panic!("Expected TextDelta, got {:?}", other),
        }
    }

    #[test]
    fn test_anthropic_sse_multiline_data_crosses_single_lf_chunk_boundary() {
        let mut parser = SSEParser::new();
        let first = parser.feed(
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\n",
        );
        assert!(first.is_empty(), "single LF must not end an SSE event");

        let events = parser.feed("data: \"text\":\"Hello\"}}\n\n");
        assert_eq!(events.len(), 1);
        match &events[0] {
            SSEEvent::TextDelta(text) => assert_eq!(text, "Hello"),
            other => panic!("Expected TextDelta, got {:?}", other),
        }
    }

    #[test]
    fn test_anthropic_sse_parse_chunked_multiple_events() {
        // Two events split across three chunks — tests cross-chunk buffering.
        let mut parser = SSEParser::new();

        // Chunk 1: first event complete + second event data line started (incomplete)
        let events1 = parser.feed(
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"A\"}}\n\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"tex",
        );
        // First event has blank-line boundary → emitted. Second data line is buffered.
        assert_eq!(events1.len(), 1, "first event emitted; second is buffered");
        match &events1[0] {
            SSEEvent::TextDelta(t) => assert_eq!(t, "A"),
            other => panic!("Expected TextDelta(A), got {:?}", other),
        }

        // Chunk 2: complete the second event's data line + blank-line boundary
        let events2 = parser.feed("t\":\"B\"}}\n\n");
        assert_eq!(
            events2.len(),
            1,
            "second event emitted after buffer completion"
        );
        match &events2[0] {
            SSEEvent::TextDelta(t) => assert_eq!(t, "B"),
            other => panic!("Expected TextDelta(B), got {:?}", other),
        }
    }

    #[test]
    fn test_anthropic_sse_parse_multi_line_data() {
        // SSE spec allows multiple data: lines to be concatenated with newlines
        let mut parser = SSEParser::new();
        let input = "data: {\"type\":\"content_block_delta\",\"index\":0,\ndata: \"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n\n";
        let events = parser.feed(input);
        assert_eq!(events.len(), 1);
        match &events[0] {
            SSEEvent::TextDelta(t) => assert_eq!(t, "Hi"),
            _ => panic!("Expected TextDelta"),
        }
    }

    #[test]
    fn test_anthropic_sse_parse_empty_data() {
        let mut parser = SSEParser::new();
        // Empty data lines produce empty buffer, so no event is emitted
        let events = parser.feed("data: \n\n");
        // data_buffer stays empty (strip_prefix produces empty string), so no event
        assert_eq!(events.len(), 0);
    }

    #[test]
    fn test_anthropic_sse_parse_comment_lines() {
        let mut parser = SSEParser::new();
        let input = ": this is a comment\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n\n";
        let events = parser.feed(input);
        assert_eq!(events.len(), 1);
        match &events[0] {
            SSEEvent::TextDelta(t) => assert_eq!(t, "Hi"),
            _ => panic!("Expected TextDelta"),
        }
    }

    #[test]
    fn test_parse_sse_event_invalid_json() {
        let event = parse_sse_event("not valid json");
        match event {
            SSEEvent::Ignored => {}
            _ => panic!("Expected Ignored for invalid JSON"),
        }
    }

    #[test]
    fn test_parse_sse_event_content_block_delta_no_text() {
        // content_block_delta with no text field
        let event = parse_sse_event(
            "{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\"}}",
        );
        match event {
            SSEEvent::Ignored => {}
            _ => panic!("Expected Ignored when text is missing"),
        }
    }

    // ============ 防劣化测试: System/Tool 消息保留 ============

    #[test]
    fn test_system_message_preserved() {
        // 验证 system 消息不被降级为 user，而是作为 system parameter 传递
        let messages = vec![
            Message {
                role: Role::System,
                content: "You are a helpful assistant".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            Message {
                role: Role::User,
                content: "Hello".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
        ];
        let (converted, system) = AnthropicProvider::convert_messages(&messages, None).unwrap();

        // System 消息不应出现在 messages 数组中
        assert_eq!(
            converted.len(),
            1,
            "System message should be extracted from messages"
        );
        assert_eq!(converted[0].role, "user", "Only user message should remain");

        // System 消息应作为 system parameter
        assert_eq!(
            system,
            Some("You are a helpful assistant".to_string()),
            "System message should be preserved as system parameter"
        );
    }

    #[test]
    fn test_multiple_system_messages_merged() {
        // 验证多个 system 消息被合并为一个 system parameter
        let messages = vec![
            Message {
                role: Role::System,
                content: "Rule 1: Be helpful".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            Message {
                role: Role::System,
                content: "Rule 2: Be concise".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            Message {
                role: Role::User,
                content: "Hello".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
        ];
        let (converted, system) = AnthropicProvider::convert_messages(&messages, None).unwrap();

        assert_eq!(
            converted.len(),
            1,
            "Only user message should remain in messages"
        );
        assert_eq!(
            system,
            Some("Rule 1: Be helpful\n\nRule 2: Be concise".to_string()),
            "Multiple system messages should be merged with double newline"
        );
    }

    #[test]
    fn test_tool_result_format() {
        // 验证 tool 结果格式正确: tool_result content block
        let messages = vec![
            Message {
                role: Role::User,
                content: "What's the weather?".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            Message {
                role: Role::Assistant,
                content: "I'll check the weather.".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            Message {
                role: Role::Tool,
                content: "Sunny, 25°C".into(),
                name: None,
                tool_call_id: Some("toolu_weather".into()),
                tool_calls: None,
            },
        ];
        let (converted, _system) = AnthropicProvider::convert_messages(&messages, None).unwrap();

        assert_eq!(
            converted.len(),
            3,
            "Should have user, assistant, tool_result"
        );

        // 验证 tool 消息被转为 user 消息
        assert_eq!(
            converted[2].role, "user",
            "Tool should be converted to user role"
        );

        // 验证 tool_result content block 格式
        let tool_content = &converted[2].content;
        let tool_arr = tool_content
            .as_array()
            .expect("Tool content should be a JSON array");
        assert_eq!(tool_arr.len(), 1, "Should have one content block");
        assert_eq!(
            tool_arr[0]["type"].as_str().unwrap(),
            "tool_result",
            "Content block type should be tool_result"
        );
        assert_eq!(
            tool_arr[0]["tool_use_id"].as_str().unwrap(),
            "toolu_weather",
            "tool_use_id should match"
        );
        assert_eq!(
            tool_arr[0]["content"].as_str().unwrap(),
            "Sunny, 25°C",
            "Tool result content should match"
        );
    }

    #[test]
    fn test_tool_result_without_call_id() {
        // Missing tool_call_id must fail closed instead of producing an
        // unresolvable Anthropic tool result.
        let messages = vec![Message {
            role: Role::Tool,
            content: "some result".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }];
        assert!(matches!(
            AnthropicProvider::convert_messages(&messages, None),
            Err(ClawError::Serialization(_))
        ));
    }

    #[test]
    fn test_no_system_messages_returns_none() {
        // 验证没有 system 消息时 system 返回 None
        let messages = vec![Message {
            role: Role::User,
            content: "Hello".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }];
        let (_converted, system) = AnthropicProvider::convert_messages(&messages, None).unwrap();
        assert!(
            system.is_none(),
            "system should be None when no System messages present"
        );
    }
}
