#![cfg(feature = "ollama")]

//! Ollama provider implementation

use async_trait::async_trait;
use claw_api::Result;
use claw_api::{ChatRequest, ClawError, Provider, Response, StreamChunk};
use futures::StreamExt;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};

/// Global counter for generating unique tool call IDs
static TOOL_CALL_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Ollama API chat request
#[derive(Debug, Serialize)]
struct OllamaChatRequest {
    model: String,
    messages: Vec<OllamaMessage>,
    stream: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    options: Option<OllamaOptions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<claw_api::ToolDefinition>>,
}

#[derive(Debug, Serialize)]
struct OllamaOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    num_predict: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop: Option<Vec<String>>,
}

/// Ollama message
#[derive(Debug, Serialize)]
struct OllamaMessage {
    role: String,
    content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    images: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<OllamaRequestToolCall>>,
}

#[derive(Debug, Serialize)]
struct OllamaRequestToolCall {
    function: OllamaRequestFunctionCall,
}

#[derive(Debug, Serialize)]
struct OllamaRequestFunctionCall {
    name: String,
    arguments: serde_json::Value,
}

/// Ollama API chat response
#[derive(Debug, Deserialize)]
struct OllamaChatResponse {
    message: OllamaResponseMessage,
    done: bool,
    #[serde(default)]
    done_reason: Option<String>,
}

/// Ollama response message
#[derive(Debug, Deserialize)]
struct OllamaResponseMessage {
    #[serde(default)]
    content: String,
    _role: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<OllamaToolCall>>,
}

/// Ollama tool call
#[derive(Debug, Deserialize)]
struct OllamaToolCall {
    function: OllamaFunctionCall,
}

/// Ollama function call
#[derive(Debug, Deserialize)]
struct OllamaFunctionCall {
    name: String,
    arguments: serde_json::Value,
}
/// Ollama API models response
#[derive(Debug, Deserialize)]
struct OllamaModelsResponse {
    models: Vec<OllamaModel>,
}

/// Ollama model info
#[derive(Debug, Deserialize)]
struct OllamaModel {
    name: String,
    _modified_at: Option<String>,
    _size: Option<u64>,
}

pub struct OllamaProvider {
    client: std::result::Result<Client, String>,
    _model: String,
    base_url: String,
}

impl OllamaProvider {
    /// Create a new Ollama provider
    #[must_use]
    pub fn new(model: String, base_url: String) -> Self {
        Self {
            client: crate::build_http_client().map_err(|e| e.to_string()),
            _model: model,
            base_url,
        }
    }

    /// Create a new Ollama provider and return initialization errors.
    ///
    /// # Errors
    ///
    /// Returns an error if the HTTP client cannot be constructed.
    pub fn try_new(model: String, base_url: String) -> Result<Self> {
        Self::try_new_with_timeout(
            model,
            base_url,
            Some(std::time::Duration::from_secs(
                claw_config::constants::HTTP_REQUEST_TIMEOUT_SECS,
            )),
        )
    }

    /// Create an Ollama provider with an optional total request timeout.
    pub fn try_new_with_timeout(
        model: String,
        base_url: String,
        timeout: Option<std::time::Duration>,
    ) -> Result<Self> {
        Ok(Self {
            client: Ok(crate::build_http_client_with_timeout(timeout)
                .map_err(|e| ClawError::Provider(format!("Failed to build HTTP client: {e}")))?),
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

    fn request_options(request: &ChatRequest) -> Result<Option<OllamaOptions>> {
        crate::validate_chat_request(request)?;
        if request
            .frequency_penalty
            .is_some_and(|value| value.abs() > f32::EPSILON)
            || request
                .presence_penalty
                .is_some_and(|value| value.abs() > f32::EPSILON)
        {
            return Err(ClawError::Config(
                "native Ollama chat supports max_tokens, temperature, top_p, and stop_sequences; penalties are unsupported"
                    .to_string(),
            ));
        }

        let temperature = request.temperature;
        let num_predict = request.max_tokens;
        let top_p = request
            .top_p
            .filter(|value| (*value - 1.0).abs() > f32::EPSILON);
        let stop = request
            .stop_sequences
            .clone()
            .filter(|stops| !stops.is_empty());
        if temperature.is_none() && num_predict.is_none() && top_p.is_none() && stop.is_none() {
            Ok(None)
        } else {
            Ok(Some(OllamaOptions {
                temperature,
                num_predict,
                top_p,
                stop,
            }))
        }
    }

    /// Convert messages to Ollama format
    fn convert_messages(
        messages: &[claw_api::Message],
        input_parts: Option<&std::sync::Arc<Vec<claw_api::ContentPart>>>,
    ) -> Result<Vec<OllamaMessage>> {
        let last_user = messages
            .iter()
            .rposition(|message| message.role == claw_api::Role::User);
        messages
            .iter()
            .enumerate()
            .map(|(index, m)| {
                if let claw_api::MessageContent::Tool(output) = &m.content
                    && output.content.iter().any(|content| {
                        matches!(content, claw_api::ToolContent::Binary { .. } | claw_api::ToolContent::Media { .. })
                    })
                {
                    return Err(ClawError::Provider(
                        "Ollama tool-result images are unavailable; choose a provider with tool media support".into(),
                    ));
                }
                let tool_calls = m
                    .tool_calls
                    .as_ref()
                    .map(|tool_calls| {
                        tool_calls
                            .iter()
                            .map(|tool_call| {
                                let arguments = serde_json::from_str(&tool_call.function.arguments)
                                    .map_err(|error| {
                                        ClawError::Serialization(format!(
                                            "invalid Ollama tool arguments for '{}': {error}",
                                            tool_call.function.name
                                        ))
                                    })?;
                                Ok(OllamaRequestToolCall {
                                    function: OllamaRequestFunctionCall {
                                        name: tool_call.function.name.clone(),
                                        arguments,
                                    },
                                })
                            })
                            .collect::<Result<Vec<_>>>()
                    })
                    .transpose()?;

                let original_parts = match &m.content {
                    claw_api::MessageContent::User { parts, .. } => Some(parts.as_slice()),
                    _ if Some(index) == last_user => input_parts.map(|parts| parts.as_slice()),
                    _ => None,
                };
                let images = original_parts
                        .filter(|parts| !parts.is_empty())
                        .map(|parts| -> Result<Vec<String>> {
                            parts
                                .iter()
                                .map(|part| part.as_ollama_base64().map_err(ClawError::Provider))
                                .collect::<Result<Vec<_>>>()
                                .map(|values| values.into_iter().flatten().collect())
                        })
                        .transpose()?
                        .filter(|images| !images.is_empty());

                let attached_text = original_parts
                        .into_iter()
                        .flat_map(|parts| parts.iter())
                        .filter_map(|part| match part {
                            claw_api::ContentPart::FileText { name, text, .. } => {
                                Some(format!("[Attached file: {name}]\n{text}"))
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n\n");
                let content = if attached_text.is_empty() {
                    m.content.text_projection().into_owned()
                } else if m.content.text_projection().is_empty() {
                    attached_text
                } else {
                    format!("{}\n\n{}", m.content, attached_text)
                };

                Ok(OllamaMessage {
                    role: match m.role {
                        claw_api::Role::System => "system".to_string(),
                        claw_api::Role::User => "user".to_string(),
                        claw_api::Role::Assistant => "assistant".to_string(),
                        claw_api::Role::Tool => "tool".to_string(),
                    },
                    content,
                    images,
                    tool_calls,
                })
            })
            .collect()
    }
}

fn response_to_stream_chunk(response: OllamaChatResponse) -> Result<Option<StreamChunk>> {
    let is_done = response.done;
    let tool_calls = response
        .message
        .tool_calls
        .map(|tool_calls| {
            tool_calls
                .into_iter()
                .enumerate()
                .map(|(index, tool_call)| {
                    let arguments =
                        serde_json::to_string(&tool_call.function.arguments).map_err(|error| {
                            ClawError::Serialization(format!(
                                "failed to serialize Ollama tool arguments: {error}"
                            ))
                        })?;
                    Ok(claw_api::ToolCallDelta {
                        index: index as u32,
                        id: Some(format!(
                            "call-{}",
                            TOOL_CALL_COUNTER.fetch_add(1, Ordering::Relaxed)
                        )),
                        function: Some(claw_api::FunctionCallDelta {
                            name: Some(tool_call.function.name),
                            arguments: Some(arguments),
                        }),
                    })
                })
                .collect::<Result<Vec<_>>>()
        })
        .transpose()?;

    let content = response.message.content;
    if !is_done && content.is_empty() && tool_calls.as_ref().is_none_or(Vec::is_empty) {
        return Ok(None);
    }

    let has_tool_calls = tool_calls.as_ref().is_some_and(|calls| !calls.is_empty());
    Ok(Some(StreamChunk {
        delta: claw_api::Delta {
            content: if content.is_empty() {
                None
            } else {
                Some(content)
            },
            tool_calls,
        },
        finish_reason: if is_done {
            Some(response.done_reason.unwrap_or_else(|| {
                if has_tool_calls {
                    "tool_calls".to_string()
                } else {
                    "stop".to_string()
                }
            }))
        } else {
            None
        },
    }))
}

#[async_trait]
impl Provider for OllamaProvider {
    fn name(&self) -> &'static str {
        "ollama"
    }

    fn capabilities(&self) -> claw_api::ProviderCapabilities {
        claw_api::ProviderCapabilities::ollama_chat()
    }

    async fn is_available(&self) -> bool {
        match self.client() {
            Ok(client) => client
                .get(&self.base_url)
                .send()
                .await
                .map(|response| response.status().is_success())
                .unwrap_or(false),
            Err(_) => false,
        }
    }

    async fn chat(&self, request: &ChatRequest) -> Result<Response> {
        let options = Self::request_options(request)?;
        let model = request.model.clone();
        let ollama_request = OllamaChatRequest {
            model,
            messages: Self::convert_messages(&request.messages, request.input_parts.as_ref())?,
            stream: Some(false),
            options,
            tools: request.tools.as_ref().map(|tools| tools.as_ref().clone()),
        };

        let url = format!("{}/api/chat", self.base_url);

        let response =
            Self::apply_request_timeout(self.client()?.post(&url).json(&ollama_request), request)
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

        let ollama_response: OllamaChatResponse = response
            .json()
            .await
            .map_err(|e| ClawError::Provider(format!("Parse error: {e}")))?;

        if !ollama_response.done {
            return Err(ClawError::Provider(
                "native Ollama returned a non-terminal chat response: done=false".into(),
            ));
        }

        let tool_calls = ollama_response
            .message
            .tool_calls
            .map(|tool_calls| {
                tool_calls
                    .into_iter()
                    .map(|tool_call| {
                        Ok(claw_api::ToolCall {
                            id: format!(
                                "call-{}",
                                TOOL_CALL_COUNTER.fetch_add(1, Ordering::Relaxed)
                            ),
                            function: claw_api::FunctionCall {
                                name: tool_call.function.name,
                                arguments: serde_json::to_string(&tool_call.function.arguments)
                                    .map_err(|error| {
                                        ClawError::Serialization(format!(
                                            "failed to serialize Ollama tool arguments: {error}"
                                        ))
                                    })?,
                            },
                        })
                    })
                    .collect::<Result<Vec<_>>>()
            })
            .transpose()?;

        let content = if ollama_response.message.content.is_empty() && tool_calls.is_some() {
            None
        } else {
            Some(ollama_response.message.content)
        };

        Ok(Response {
            content,
            tool_calls,
            finish_reason: ollama_response.done.then(|| {
                ollama_response
                    .done_reason
                    .unwrap_or_else(|| "stop".to_string())
            }),
            usage: None,
        })
    }

    async fn stream_chat(
        &self,
        request: &ChatRequest,
    ) -> Result<Box<dyn futures::Stream<Item = Result<StreamChunk>> + Send + Unpin>> {
        let options = Self::request_options(request)?;
        let model = request.model.clone();
        let ollama_request = OllamaChatRequest {
            model,
            messages: Self::convert_messages(&request.messages, request.input_parts.as_ref())?,
            stream: Some(true),
            options,
            tools: request.tools.as_ref().map(|tools| tools.as_ref().clone()),
        };

        let url = format!("{}/api/chat", self.base_url);

        let response =
            Self::apply_request_timeout(self.client()?.post(&url).json(&ollama_request), request)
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

        let stream = Box::pin(crate::decode_utf8_stream(response.bytes_stream()));

        // Ollama uses JSON Lines format (one JSON object per line, not SSE).
        // We need to buffer bytes, split by newlines, and parse each complete line.
        let parsed = futures::stream::unfold(
            (stream, String::new(), false),
            |(mut byte_stream, mut buffer, done)| async move {
                if done {
                    return None;
                }
                loop {
                    // Try to extract a complete line from the buffer
                    if let Some(newline_pos) = buffer.find('\n') {
                        let line = buffer[..newline_pos].trim().to_string();
                        buffer = buffer[newline_pos + 1..].to_string();
                        if line.is_empty() {
                            continue;
                        }
                        match serde_json::from_str::<OllamaChatResponse>(&line) {
                            Ok(resp) => match response_to_stream_chunk(resp) {
                                Ok(Some(chunk)) => {
                                    let is_done = chunk.finish_reason.is_some();
                                    return Some((Ok(chunk), (byte_stream, buffer, is_done)));
                                }
                                Ok(None) => continue,
                                Err(error) => {
                                    return Some((Err(error), (byte_stream, buffer, true)));
                                }
                            },
                            Err(error) => {
                                return Some((
                                    Err(ClawError::Serialization(format!(
                                        "Ollama JSONL response parse error: {error}"
                                    ))),
                                    (byte_stream, buffer, true),
                                ));
                            }
                        }
                    }
                    // Need more data from the byte stream
                    match byte_stream.next().await {
                        Some(Ok(text)) => {
                            buffer.push_str(&text);
                        }
                        Some(Err(e)) => {
                            return Some((
                                Err(ClawError::Provider(format!("Stream error: {e}"))),
                                (byte_stream, buffer, true),
                            ));
                        }
                        None => {
                            // Stream ended - process any remaining buffer
                            let remaining = buffer.trim().to_string();
                            if !remaining.is_empty() {
                                match serde_json::from_str::<OllamaChatResponse>(&remaining) {
                                    Ok(resp) => match response_to_stream_chunk(resp) {
                                        Ok(Some(chunk)) => {
                                            return Some((
                                                Ok(chunk),
                                                (byte_stream, String::new(), true),
                                            ));
                                        }
                                        Ok(None) => {}
                                        Err(error) => {
                                            return Some((
                                                Err(error),
                                                (byte_stream, String::new(), true),
                                            ));
                                        }
                                    },
                                    Err(error) => {
                                        return Some((
                                            Err(ClawError::Serialization(format!(
                                                "Ollama JSONL response parse error: {error}"
                                            ))),
                                            (byte_stream, String::new(), true),
                                        ));
                                    }
                                }
                            }
                            return None;
                        }
                    }
                }
            },
        );

        Ok(Box::new(Box::pin(parsed)))
    }

    async fn warmup(&self) -> Result<()> {
        // Check if Ollama is running
        let response = self
            .client()?
            .get(format!("{}/api/tags", self.base_url))
            .send()
            .await
            .map_err(|e| ClawError::Provider(format!("Warmup error: {e}")))?;

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response
                .text()
                .await
                .unwrap_or_else(|_| "Unknown error".to_string());
            return Err(crate::classify_http_error(status, &error_text));
        }

        Ok(())
    }

    async fn models(&self) -> Result<Vec<String>> {
        let url = format!("{}/api/tags", self.base_url);
        let response = self
            .client()?
            .get(&url)
            .send()
            .await
            .map_err(|e| ClawError::Provider(format!("HTTP error: {e}")))?;

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response
                .text()
                .await
                .unwrap_or_else(|_| "Unknown error".to_string());
            return Err(crate::classify_http_error(status, &error_text));
        }

        let models_response: OllamaModelsResponse = response
            .json()
            .await
            .map_err(|e| ClawError::Provider(format!("Parse error: {e}")))?;

        Ok(models_response.models.into_iter().map(|m| m.name).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claw_api::{Message, Role};
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn tool_images_are_rejected_before_provider_io() {
        let message = Message {
            role: Role::Tool,
            content: claw_api::MessageContent::Tool(claw_api::ToolOutput {
                is_error: false,
                content: vec![claw_api::ToolContent::Binary {
                    mime_type: "image/png".into(),
                    data: vec![1, 2, 3],
                }],
            }),
            name: Some("capture".into()),
            tool_call_id: Some("capture-1".into()),
            tool_calls: None,
        };
        let error = OllamaProvider::convert_messages(&[message], None).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("tool-result images are unavailable")
        );
    }

    fn make_request() -> ChatRequest {
        ChatRequest {
            model: "llama3.2".into(),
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
    fn test_new() {
        let provider = OllamaProvider::new("llama3.2".into(), "http://localhost:11434".into());
        assert_eq!(provider._model, "llama3.2");
        assert_eq!(provider.base_url, "http://localhost:11434");
    }

    #[test]
    fn test_no_api_key() {
        let provider = OllamaProvider::new("mistral".into(), "http://127.0.0.1:11434".into());
        assert_eq!(provider._model, "mistral");
        assert_eq!(provider.base_url, "http://127.0.0.1:11434");
    }

    #[test]
    fn request_timeout_is_only_attached_when_positive() {
        let client = Client::new();
        for timeout in [None, Some(0)] {
            let mut request = make_request();
            request.request_timeout_secs = timeout;
            let built =
                OllamaProvider::apply_request_timeout(client.post("http://localhost"), &request)
                    .build()
                    .unwrap();
            assert!(built.timeout().is_none());
        }

        let mut request = make_request();
        request.request_timeout_secs = Some(7);
        let built =
            OllamaProvider::apply_request_timeout(client.post("http://localhost"), &request)
                .build()
                .unwrap();
        assert_eq!(
            built.timeout().copied(),
            Some(std::time::Duration::from_secs(7))
        );
    }

    #[test]
    fn default_optional_fields_are_omitted_from_ollama_wire() {
        let payload = serde_json::to_value(OllamaChatRequest {
            model: "llama3.2".into(),
            messages: Vec::new(),
            stream: Some(false),
            options: None,
            tools: None,
        })
        .unwrap();
        assert_eq!(
            payload,
            serde_json::json!({
                "model": "llama3.2",
                "messages": [],
                "stream": false
            })
        );
    }

    #[test]
    fn test_name() {
        let provider = OllamaProvider::new("model".into(), "http://localhost:11434".into());
        assert_eq!(provider.name(), "ollama");
    }

    #[test]
    fn test_capabilities_report_supported_and_unavailable_features() {
        let capabilities =
            OllamaProvider::new("model".into(), "http://localhost:11434".into()).capabilities();
        assert!(capabilities.tools);
        assert!(capabilities.streaming_tool_calls);
        assert!(capabilities.model_discovery);
        assert!(capabilities.limitation_reasons.structured_output.is_some());
        assert!(capabilities.multimodal_input);
        assert!(!capabilities.multimodal_input_formats.image_url);
        assert!(capabilities.multimodal_input_formats.image_base64);
    }

    #[tokio::test]
    async fn test_chat_tool_contract_preserves_request_and_response() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .and(body_partial_json(serde_json::json!({
                "tools": [{
                    "type": "function",
                    "function": {
                        "name": "lookup",
                        "description": "lookup data",
                        "parameters": {"type": "object"}
                    }
                }]
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "function": {
                            "name": "lookup",
                            "arguments": {"city": "Paris"}
                        }
                    }]
                },
                "done": true
            })))
            .mount(&mock_server)
            .await;

        let provider = OllamaProvider::new("llama3.2".into(), mock_server.uri());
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
        let tool_call = response.tool_calls.unwrap().into_iter().next().unwrap();
        assert_eq!(tool_call.function.name, "lookup");
        assert_eq!(tool_call.function.arguments, r#"{"city":"Paris"}"#);
    }

    #[tokio::test]
    async fn sampling_fields_are_forwarded_under_native_options() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .and(body_partial_json(serde_json::json!({
                "options": {"temperature": 0.7, "top_p": 0.5, "stop": ["END"]}
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "message": {"role": "assistant", "content": "ok"},
                "done": true
            })))
            .mount(&mock_server)
            .await;

        let provider = OllamaProvider::new("llama3.2".into(), mock_server.uri());
        let mut request = make_request();
        request.temperature = Some(0.7);
        request.top_p = Some(0.5);
        request.stop_sequences = Some(vec!["END".to_string()]);
        request.max_tokens = Some(512);

        let response = provider.chat(&request).await.expect("request succeeds");
        assert_eq!(response.content.as_deref(), Some("ok"));
        let sent = mock_server.received_requests().await.unwrap();
        assert_eq!(sent.len(), 1);
        let body: serde_json::Value = serde_json::from_slice(&sent[0].body).unwrap();
        assert_eq!(body["options"]["num_predict"], 512);
    }

    #[tokio::test]
    async fn native_penalties_are_rejected_before_network() {
        let provider =
            OllamaProvider::new("llama3.2".into(), "http://127.0.0.1:1/unreachable".into());
        let mut request = make_request();
        request.frequency_penalty = Some(0.5);

        assert!(matches!(
            provider.chat(&request).await,
            Err(ClawError::Config(message)) if message.contains("penalties are unsupported")
        ));
    }

    #[tokio::test]
    async fn invalid_native_sampling_is_rejected_before_network() {
        let provider =
            OllamaProvider::new("llama3.2".into(), "http://127.0.0.1:1/unreachable".into());
        let mut request = make_request();
        request.stop_sequences = Some(vec![String::new()]);

        assert!(matches!(
            provider.chat(&request).await,
            Err(ClawError::Config(message)) if message.contains("stop_sequences")
        ));
    }

    #[test]
    fn test_invalid_tool_arguments_fail_closed() {
        let result = OllamaProvider::convert_messages(
            &[Message {
                role: Role::Assistant,
                content: String::new().into(),
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![claw_api::ToolCall {
                    id: "call_1".into(),
                    function: claw_api::FunctionCall {
                        name: "lookup".into(),
                        arguments: "not-json".into(),
                    },
                }]),
            }],
            None,
        );
        assert!(matches!(result, Err(ClawError::Serialization(_))));
    }

    #[test]
    fn test_convert_messages_all_roles() {
        let _provider = OllamaProvider::new("model".into(), "http://localhost:11434".into());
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
                content: "tool msg".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
        ];
        let converted = OllamaProvider::convert_messages(&messages, None).unwrap();
        assert_eq!(converted.len(), 4);
        assert_eq!(converted[0].role, "system", "System should map to system");
        assert_eq!(converted[1].role, "user", "User should map to user");
        assert_eq!(
            converted[2].role, "assistant",
            "Assistant should map to assistant"
        );
        assert_eq!(converted[3].role, "tool", "Tool should map to tool");
        assert_eq!(converted[0].content, "system msg");
        assert_eq!(converted[1].content, "user msg");
        assert_eq!(converted[2].content, "assistant msg");
        assert_eq!(converted[3].content, "tool msg");
    }

    #[test]
    fn test_convert_messages_empty() {
        let _provider = OllamaProvider::new("model".into(), "http://localhost:11434".into());
        let messages: Vec<Message> = vec![];
        let converted = OllamaProvider::convert_messages(&messages, None).unwrap();
        assert!(converted.is_empty());
    }

    #[test]
    fn test_new_stores_all_fields() {
        let provider = OllamaProvider::new("codellama".into(), "http://192.168.1.100:11434".into());
        assert_eq!(provider._model, "codellama");
        assert_eq!(provider.base_url, "http://192.168.1.100:11434");
    }

    #[test]
    fn test_convert_messages_preserves_content_with_newlines() {
        let _provider = OllamaProvider::new("model".into(), "http://localhost:11434".into());
        let messages = vec![Message {
            role: Role::User,
            content: "line1\nline2\nline3".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }];
        let converted = OllamaProvider::convert_messages(&messages, None).unwrap();
        assert_eq!(converted.len(), 1);
        assert_eq!(converted[0].content, "line1\nline2\nline3");
    }

    #[test]
    fn test_convert_messages_maps_base64_images_without_fetching_urls() {
        let messages = vec![Message {
            role: Role::User,
            content: "describe".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }];
        let parts = std::sync::Arc::new(vec![claw_api::ContentPart::ImageBase64 {
            media_type: "image/webp".into(),
            data: "aGVsbG8=".into(),
            detail: None,
        }]);
        let converted = OllamaProvider::convert_messages(&messages, Some(&parts)).unwrap();
        assert_eq!(
            converted[0].images.as_deref(),
            Some(["aGVsbG8=".to_string()].as_slice())
        );

        let remote = std::sync::Arc::new(vec![claw_api::ContentPart::ImageUrl {
            url: "https://example.com/image.png".into(),
            detail: None,
        }]);
        assert!(matches!(
            OllamaProvider::convert_messages(&messages, Some(&remote)),
            Err(ClawError::Provider(_))
        ));
    }

    #[test]
    fn test_ollama_tool_calls_deserialize() {
        let json = r#"{
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [
                    {
                        "function": {
                            "name": "get_weather",
                            "arguments": {"city": "NYC"}
                        }
                    }
                ]
            },
            "done": true
        }"#;
        let resp: OllamaChatResponse = serde_json::from_str(json).unwrap();
        assert!(resp.message.tool_calls.is_some());
        let tcs = resp.message.tool_calls.as_ref().unwrap();
        assert_eq!(tcs.len(), 1);
        assert_eq!(tcs[0].function.name, "get_weather");
    }

    #[test]
    fn test_ollama_tool_calls_none_when_absent() {
        let json = r#"{
            "message": {
                "role": "assistant",
                "content": "Hello!"
            },
            "done": true
        }"#;
        let resp: OllamaChatResponse = serde_json::from_str(json).unwrap();
        assert!(resp.message.tool_calls.is_none());
        assert_eq!(resp.message.content, "Hello!");
    }

    #[test]
    fn test_ollama_multiple_tool_calls() {
        let json = r#"{
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [
                    {"function": {"name": "read_file", "arguments": {"path": "a.txt"}}},
                    {"function": {"name": "write_file", "arguments": {"path": "b.txt", "content": "hi"}}}
                ]
            },
            "done": true
        }"#;
        let resp: OllamaChatResponse = serde_json::from_str(json).unwrap();
        let tcs = resp.message.tool_calls.as_ref().unwrap();
        assert_eq!(tcs.len(), 2);
        assert_eq!(tcs[0].function.name, "read_file");
        assert_eq!(tcs[1].function.name, "write_file");
    }

    // ============ Error Path Tests ============

    #[tokio::test]
    async fn test_is_available_network_error() {
        let provider = OllamaProvider::new("model".into(), "http://127.0.0.1:1".into());
        assert!(!provider.is_available().await);
    }

    #[tokio::test]
    async fn test_is_available_requires_success_status() {
        let unavailable_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/"))
            .respond_with(ResponseTemplate::new(503).set_body_string("Service Unavailable"))
            .mount(&unavailable_server)
            .await;
        let unavailable = OllamaProvider::new("model".into(), unavailable_server.uri());
        assert!(!unavailable.is_available().await);

        let available_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&available_server)
            .await;
        let available = OllamaProvider::new("model".into(), available_server.uri());
        assert!(available.is_available().await);
    }

    #[tokio::test]
    async fn test_chat_server_error_500() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(500).set_body_string("Internal Server Error"))
            .mount(&mock_server)
            .await;

        let provider = OllamaProvider::new("llama3.2".into(), mock_server.uri());

        let result = provider.chat(&make_request()).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("API error"));
    }

    #[tokio::test]
    async fn test_chat_network_error_unreachable() {
        let provider = OllamaProvider::new("model".into(), "http://127.0.0.1:1".into());

        let result = provider.chat(&make_request()).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("HTTP error"));
    }

    #[tokio::test]
    async fn test_chat_parse_error_invalid_json() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_string("not valid json"))
            .mount(&mock_server)
            .await;

        let provider = OllamaProvider::new("llama3.2".into(), mock_server.uri());

        let result = provider.chat(&make_request()).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Parse error"));
    }

    #[tokio::test]
    async fn test_chat_parse_error_empty_response() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_string(""))
            .mount(&mock_server)
            .await;

        let provider = OllamaProvider::new("llama3.2".into(), mock_server.uri());

        let result = provider.chat(&make_request()).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Parse error"));
    }

    #[tokio::test]
    async fn test_chat_parse_error_malformed_json() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{\"broken\""))
            .mount(&mock_server)
            .await;

        let provider = OllamaProvider::new("llama3.2".into(), mock_server.uri());

        let result = provider.chat(&make_request()).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Parse error"));
    }

    #[tokio::test]
    async fn test_stream_chat_server_error_500() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(500).set_body_string("Internal Server Error"))
            .mount(&mock_server)
            .await;

        let provider = OllamaProvider::new("llama3.2".into(), mock_server.uri());

        let result = provider.stream_chat(&make_request()).await;
        assert!(result.is_err());
        if let Err(e) = result {
            assert!(e.to_string().contains("API error"));
        }
    }

    #[tokio::test]
    async fn test_stream_chat_network_error() {
        let provider = OllamaProvider::new("model".into(), "http://127.0.0.1:1".into());

        let result = provider.stream_chat(&make_request()).await;
        assert!(result.is_err());
        if let Err(e) = result {
            assert!(e.to_string().contains("HTTP error"));
        }
    }

    #[tokio::test]
    async fn test_warmup_network_error() {
        let provider = OllamaProvider::new("model".into(), "http://127.0.0.1:1".into());

        let result = provider.warmup().await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Warmup error"));
    }

    #[tokio::test]
    async fn test_warmup_requires_success_status() {
        let unavailable_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/tags"))
            .respond_with(ResponseTemplate::new(500).set_body_string("Internal Server Error"))
            .mount(&unavailable_server)
            .await;
        let unavailable = OllamaProvider::new("model".into(), unavailable_server.uri());
        let error = unavailable.warmup().await.unwrap_err();
        assert!(error.to_string().contains("500"));
        assert!(error.to_string().contains("Internal Server Error"));

        let available_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/tags"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&available_server)
            .await;
        let available = OllamaProvider::new("model".into(), available_server.uri());
        assert!(available.warmup().await.is_ok());
    }

    #[tokio::test]
    async fn test_models_network_error() {
        let provider = OllamaProvider::new("model".into(), "http://127.0.0.1:1".into());

        // Network errors propagate as errors (only non-success status falls back to defaults)
        let result = provider.models().await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("HTTP error"));
    }

    #[tokio::test]
    async fn test_models_server_error_is_explicit() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/tags"))
            .respond_with(ResponseTemplate::new(500).set_body_string("Internal Server Error"))
            .mount(&mock_server)
            .await;

        let provider = OllamaProvider::new("llama3.2".into(), mock_server.uri());

        // Model discovery must not invent a catalog when the provider is down.
        let result = provider.models().await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("500"));
    }

    // ============ SSE Parsing Tests ============

    #[tokio::test]
    async fn test_ollama_sse_parse() {
        let mock_server = MockServer::start().await;
        // Ollama returns JSON Lines: each line is a complete JSON object
        let body = "\
{\"model\":\"llama3.2\",\"message\":{\"role\":\"assistant\",\"content\":\"Hello\"},\"done\":false}\n\
{\"model\":\"llama3.2\",\"message\":{\"role\":\"assistant\",\"content\":\" world\"},\"done\":false}\n\
{\"model\":\"llama3.2\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true}\n";
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&mock_server)
            .await;

        let provider = OllamaProvider::new("llama3.2".into(), mock_server.uri());
        let stream = provider.stream_chat(&make_request()).await.unwrap();
        let chunks: Vec<_> = futures::StreamExt::collect(stream).await;
        let results: Vec<_> = chunks.into_iter().collect();

        // Should have content chunks + finish chunk
        assert!(
            results.len() >= 2,
            "Expected at least 2 chunks, got {}",
            results.len()
        );
        assert_eq!(
            results[0].as_ref().unwrap().delta.content.as_deref(),
            Some("Hello")
        );
        assert_eq!(
            results[1].as_ref().unwrap().delta.content.as_deref(),
            Some(" world")
        );
    }

    #[tokio::test]
    async fn truncated_chat_preserves_done_reason() {
        for with_tool in [false, true] {
            let mock_server = MockServer::start().await;
            let mut message = serde_json::json!({"role": "assistant", "content": "partial"});
            if with_tool {
                message["tool_calls"] = serde_json::json!([{
                    "function": {"name": "lookup", "arguments": {"city": "Paris"}}
                }]);
            }
            Mock::given(method("POST"))
                .and(path("/api/chat"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "message": message, "done": true, "done_reason": "length"
                })))
                .mount(&mock_server)
                .await;
            let provider = OllamaProvider::new("llama3.2".into(), mock_server.uri());
            let response = provider.chat(&make_request()).await.unwrap();
            assert_eq!(response.finish_reason.as_deref(), Some("length"));
            assert_eq!(response.tool_calls.is_some(), with_tool);
        }
    }

    #[tokio::test]
    async fn nonterminal_chat_does_not_return_success() {
        for with_tool in [false, true] {
            let mock_server = MockServer::start().await;
            let mut message = serde_json::json!({"role": "assistant", "content": "partial"});
            if with_tool {
                message["tool_calls"] = serde_json::json!([{
                    "function": {"name": "lookup", "arguments": {"city": "Paris"}}
                }]);
            }
            Mock::given(method("POST"))
                .and(path("/api/chat"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "message": message, "done": false
                })))
                .mount(&mock_server)
                .await;
            let provider = crate::retry::RetryingProvider::new(
                std::sync::Arc::new(OllamaProvider::new("llama3.2".into(), mock_server.uri())),
                3,
            );
            let response = provider.chat(&make_request()).await;
            assert_eq!(mock_server.received_requests().await.unwrap().len(), 1);
            assert_eq!(provider.diagnostics().physical_attempts, 1);
            assert_eq!(provider.diagnostics().retries, 0);
            assert!(
                matches!(response, Err(ClawError::Provider(ref message))
                    if message.contains("non-terminal") && message.contains("done=false")),
                "with_tool={with_tool}: {response:?}"
            );
        }
    }

    #[test]
    fn truncated_stream_preserves_done_reason() {
        for with_tool in [false, true] {
            let mut message = serde_json::json!({"role": "assistant", "content": "partial"});
            if with_tool {
                message["tool_calls"] = serde_json::json!([{
                    "function": {"name": "lookup", "arguments": {"city": "Paris"}}
                }]);
            }
            let response = serde_json::from_value(serde_json::json!({
                "message": message, "done": true, "done_reason": "length"
            }))
            .unwrap();
            let chunk = response_to_stream_chunk(response).unwrap().unwrap();
            assert_eq!(chunk.finish_reason.as_deref(), Some("length"));
            assert_eq!(chunk.delta.tool_calls.is_some(), with_tool);
        }
    }

    #[tokio::test]
    async fn test_ollama_sse_done_signal() {
        let mock_server = MockServer::start().await;
        let body = "\
{\"model\":\"llama3.2\",\"message\":{\"role\":\"assistant\",\"content\":\"Hi\"},\"done\":false}\n\
{\"model\":\"llama3.2\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true}\n";
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&mock_server)
            .await;

        let provider = OllamaProvider::new("llama3.2".into(), mock_server.uri());
        let stream = provider.stream_chat(&make_request()).await.unwrap();
        let chunks: Vec<_> = futures::StreamExt::collect(stream).await;
        let results: Vec<_> = chunks.into_iter().collect();

        // Last chunk should have finish_reason "stop"
        let last = results.last().unwrap().as_ref().unwrap();
        assert_eq!(last.finish_reason.as_deref(), Some("stop"));
    }

    #[tokio::test]
    async fn test_ollama_sse_empty_content_skipped() {
        let mock_server = MockServer::start().await;
        let body = "\
{\"model\":\"llama3.2\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":false}\n\
{\"model\":\"llama3.2\",\"message\":{\"role\":\"assistant\",\"content\":\"Real\"},\"done\":false}\n\
{\"model\":\"llama3.2\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true}\n";
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&mock_server)
            .await;

        let provider = OllamaProvider::new("llama3.2".into(), mock_server.uri());
        let stream = provider.stream_chat(&make_request()).await.unwrap();
        let chunks: Vec<_> = futures::StreamExt::collect(stream).await;
        let results: Vec<_> = chunks.into_iter().collect();

        // Empty content with done=false should be skipped
        let content_chunks: Vec<_> = results
            .iter()
            .filter(|r| r.as_ref().unwrap().delta.content.is_some())
            .collect();
        assert_eq!(content_chunks.len(), 1);
        assert_eq!(
            content_chunks[0].as_ref().unwrap().delta.content.as_deref(),
            Some("Real")
        );
    }

    #[tokio::test]
    async fn test_ollama_sse_malformed_json_fails_closed() {
        let mock_server = MockServer::start().await;
        let line1 = "not valid json";
        let line2 = serde_json::json!({"model":"llama3.2","message":{"role":"assistant","content":"Good"},"done":false});
        let line3 = "{broken";
        let line4 = serde_json::json!({"model":"llama3.2","message":{"role":"assistant","content":""},"done":true});
        let body = format!("{}\n{}\n{}\n{}\n", line1, line2, line3, line4);
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&mock_server)
            .await;

        let provider = OllamaProvider::new("llama3.2".into(), mock_server.uri());
        let stream = provider.stream_chat(&make_request()).await.unwrap();
        let chunks: Vec<_> = futures::StreamExt::collect(stream).await;
        let results: Vec<_> = chunks.into_iter().collect();

        // A malformed line must not be silently discarded because it may
        // contain a lost tool call or terminate the durable stream ambiguously.
        assert!(results.iter().any(|result| result.is_err()));
    }

    // ============ Tool Call ID Uniqueness Tests ============

    #[tokio::test]
    async fn test_tool_calls_uuid_uniqueness() {
        let mock_server = MockServer::start().await;
        let json = serde_json::json!({
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [
                    {"function": {"name": "read_file", "arguments": {"path": "a.txt"}}},
                    {"function": {"name": "read_file", "arguments": {"path": "b.txt"}}}
                ]
            },
            "done": true
        });
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_string(json.to_string()))
            .mount(&mock_server)
            .await;

        let provider = OllamaProvider::new("llama3.2".into(), mock_server.uri());
        let result = provider.chat(&make_request()).await.unwrap();
        let tool_calls = result.tool_calls.unwrap();

        assert_eq!(tool_calls.len(), 2);
        // IDs must be unique (UUID-based)
        assert_ne!(
            tool_calls[0].id, tool_calls[1].id,
            "Tool call IDs must be unique"
        );
        // IDs must start with 'call-'
        assert!(tool_calls[0].id.starts_with("call-"));
        assert!(tool_calls[1].id.starts_with("call-"));
    }

    #[tokio::test]
    async fn test_tool_calls_different_functions_unique_ids() {
        let mock_server = MockServer::start().await;
        let json = serde_json::json!({
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [
                    {"function": {"name": "read_file", "arguments": {"path": "a.txt"}}},
                    {"function": {"name": "write_file", "arguments": {"path": "b.txt", "content": "hi"}}}
                ]
            },
            "done": true
        });
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_string(json.to_string()))
            .mount(&mock_server)
            .await;

        let provider = OllamaProvider::new("llama3.2".into(), mock_server.uri());
        let result = provider.chat(&make_request()).await.unwrap();
        let tool_calls = result.tool_calls.unwrap();

        assert_eq!(tool_calls.len(), 2);
        assert_ne!(tool_calls[0].id, tool_calls[1].id);
        assert_eq!(tool_calls[0].function.name, "read_file");
        assert_eq!(tool_calls[1].function.name, "write_file");
    }
}
