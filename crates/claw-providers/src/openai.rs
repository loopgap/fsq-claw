#![cfg(feature = "openai")]

//! `OpenAI` provider implementation

use async_trait::async_trait;
use claw_api::Result;
use claw_api::{ChatRequest, ClawError, Provider, Response, StreamChunk};
use claw_config::constants::{CONTENT_TYPE_JSON, HEADER_CONTENT_TYPE, OPENAI_BASE_URL};
use futures::StreamExt;
use reqwest::Client;
use serde::{Deserialize, Serialize};

/// `OpenAI` API request
#[derive(Debug, Serialize)]
struct OpenAIRequest {
    model: String,
    messages: Vec<OpenAIMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    frequency_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    presence_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<claw_api::ToolDefinition>>,
}

/// `OpenAI` message
#[derive(Debug, Serialize, Deserialize)]
struct OpenAIMessage {
    role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<OpenAIToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
}

/// `OpenAI` tool call
#[derive(Debug, Serialize, Deserialize)]
struct OpenAIToolCall {
    id: String,
    #[serde(rename = "type")]
    call_type: String,
    function: OpenAIFunctionCall,
}

/// `OpenAI` function call
#[derive(Debug, Serialize, Deserialize)]
struct OpenAIFunctionCall {
    name: String,
    arguments: String,
}

/// `OpenAI` API response
#[derive(Debug, Deserialize)]
struct OpenAIResponse {
    choices: Vec<OpenAIChoice>,
    usage: Option<OpenAIUsage>,
}

#[derive(Debug, Serialize)]
struct ResponsesFunctionTool {
    #[serde(rename = "type")]
    tool_type: &'static str,
    name: String,
    description: String,
    parameters: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct ResponsesResponse {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    output: Vec<ResponsesOutputItem>,
    #[serde(default)]
    usage: Option<ResponsesUsage>,
    #[serde(default)]
    incomplete_details: Option<ResponsesIncompleteDetails>,
    #[serde(default)]
    error: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct ResponsesOutputItem {
    #[serde(rename = "type")]
    item_type: String,
    #[serde(default)]
    call_id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
    #[serde(default)]
    content: Vec<ResponsesOutputContent>,
}

#[derive(Debug, Deserialize)]
struct ResponsesOutputContent {
    #[serde(rename = "type")]
    item_type: String,
    #[serde(default)]
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ResponsesUsage {
    input_tokens: u32,
    output_tokens: u32,
    total_tokens: u32,
}

#[derive(Debug, Deserialize)]
struct ResponsesIncompleteDetails {
    reason: String,
}

#[derive(Debug, Deserialize)]
struct ResponsesStreamEvent {
    #[serde(rename = "type")]
    event_type: String,
    #[serde(default)]
    delta: Option<String>,
    #[serde(default)]
    output_index: Option<u32>,
    #[serde(default)]
    item: Option<serde_json::Value>,
    #[serde(default)]
    response: Option<ResponsesResponse>,
    #[serde(default)]
    error: Option<serde_json::Value>,
}

/// `OpenAI` choice
#[derive(Debug, Deserialize)]
struct OpenAIChoice {
    message: OpenAIResponseMessage,
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OpenAIResponseMessage {
    content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<OpenAIToolCall>>,
}

/// `OpenAI` usage
#[derive(Debug, Deserialize)]
#[allow(clippy::struct_field_names)]
struct OpenAIUsage {
    prompt_tokens: u32,
    completion_tokens: u32,
    total_tokens: u32,
}

/// `OpenAI` 流式响应（SSE 格式）
#[derive(Debug, Deserialize)]
struct OpenAIStreamResponse {
    choices: Vec<OpenAIStreamChoice>,
}

/// `OpenAI` 流式选择
#[derive(Debug, Deserialize)]
struct OpenAIStreamChoice {
    delta: OpenAIStreamDelta,
    finish_reason: Option<String>,
}

/// `OpenAI` 流式增量内容
#[derive(Debug, Deserialize)]
struct OpenAIStreamDelta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<OpenAIToolCallDelta>>,
}

/// `OpenAI` 流式工具调用增量
#[derive(Debug, Deserialize)]
struct OpenAIToolCallDelta {
    index: u32,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<OpenAIFunctionCallDelta>,
}

/// `OpenAI` 流式函数调用增量
#[derive(Debug, Deserialize)]
struct OpenAIFunctionCallDelta {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

/// SSE 事件类型
enum SseEvent {
    /// 包含数据的事件
    Data(String),
    /// 流结束信号
    Done,
}

#[derive(Debug, Deserialize)]
struct OpenAIModelsResponse {
    data: Vec<OpenAIModel>,
}

#[derive(Debug, Deserialize)]
struct OpenAIModel {
    id: String,
}

/// `OpenAI` SSE 行级解析器，累积行并发出完整事件。
///
/// 处理：
/// - `data:` 行（累积；多行 data 合并）
/// - 空行（将累积的 data 作为一个事件发出）
/// - `data: [DONE]` 终止信号
/// - 跨 chunk 拼接（内部维护行缓冲区和数据缓冲区）
/// - 注释行（以 `:` 开头）忽略
struct OpenAISSEParser {
    /// 当前事件的 data 行缓冲区
    data_buffer: String,
    /// 不完整行的缓冲区（跨 chunk 拼接）
    line_buffer: String,
}

impl OpenAISSEParser {
    fn new() -> Self {
        Self {
            data_buffer: String::new(),
            line_buffer: String::new(),
        }
    }

    /// 输入原始文本（可能包含多个 SSE 事件），返回解析后的事件。
    ///
    /// 支持跨 chunk 拼接：多次调用 `feed()` 时，内部缓冲区会保留
    /// 未完成的行和未完成的事件数据。
    fn feed(&mut self, input: &str) -> Vec<SseEvent> {
        let mut events = Vec::new();

        // 将行缓冲区内容与新输入合并
        let mut combined = std::mem::take(&mut self.line_buffer);
        combined.push_str(input);

        let mut lines: Vec<&str> = combined.split_terminator('\n').collect();

        // 如果输入不以 \n 结尾，最后一部分是不完整的行，需要缓冲
        if !combined.ends_with('\n')
            && !lines.is_empty()
            && let Some(incomplete_line) = lines.pop()
        {
            self.line_buffer = incomplete_line.to_string();
        }

        for line in lines {
            let line = line.trim_end_matches('\r');

            if line.is_empty() {
                // 空行 = 事件边界
                if !self.data_buffer.is_empty() {
                    let data = self.data_buffer.clone();
                    self.data_buffer.clear();
                    if data == "[DONE]" {
                        events.push(SseEvent::Done);
                    } else {
                        events.push(SseEvent::Data(data));
                    }
                }
            } else if let Some(payload) = line.strip_prefix("data: ") {
                // Data 行：累积（支持多行 data 按 SSE 规范合并）
                if !self.data_buffer.is_empty() {
                    self.data_buffer.push('\n');
                }
                self.data_buffer.push_str(payload);
            } else if line.starts_with(':') {
                // 注释行（SSE 规范）- 忽略
            }
            // 其他行（如 event: 行）忽略
        }

        events
    }
}

/// 便捷函数：使用 `OpenAISSEParser` 解析完整文本
#[cfg(test)]
fn parse_sse_events(text: &str) -> Vec<SseEvent> {
    let mut parser = OpenAISSEParser::new();
    parser.feed(text)
}

/// 将 SSE data 字符串解析为 `StreamChunk`
fn parse_sse_chunk(data: &str) -> Result<Option<StreamChunk>> {
    // 尝试解析 JSON
    let stream_resp: OpenAIStreamResponse = serde_json::from_str(data)
        .map_err(|e| ClawError::Provider(format!("SSE JSON parse error: {e}")))?;

    let Some(choice) = stream_resp.choices.first() else {
        return Ok(None); // 无 choices，跳过
    };

    let content = choice.delta.content.clone();

    let tool_calls = choice.delta.tool_calls.as_ref().map(|tcs| {
        tcs.iter()
            .map(|tc| claw_api::ToolCallDelta {
                index: tc.index,
                id: tc.id.clone(),
                function: tc.function.as_ref().map(|f| claw_api::FunctionCallDelta {
                    name: f.name.clone(),
                    arguments: f.arguments.clone(),
                }),
            })
            .collect()
    });

    // 跳过既无 content 又无 tool_calls 且无 finish_reason 的空 chunk
    if content.is_none() && tool_calls.is_none() && choice.finish_reason.is_none() {
        return Ok(None);
    }

    Ok(Some(StreamChunk {
        delta: claw_api::Delta {
            content,
            tool_calls,
        },
        finish_reason: choice.finish_reason.clone(),
    }))
}

fn parse_responses_response(response: ResponsesResponse) -> Result<Response> {
    if let Some(error) = response.error {
        return Err(ClawError::Provider(format!(
            "OpenAI Responses API returned an error: {error}"
        )));
    }
    let mut content = String::new();
    let mut tool_calls = Vec::new();
    for item in response.output {
        match item.item_type.as_str() {
            "message" => {
                for part in item.content {
                    if part.item_type == "output_text"
                        && let Some(text) = part.text
                    {
                        content.push_str(&text);
                    }
                }
            }
            "function_call" => {
                let id = item.call_id.ok_or_else(|| {
                    ClawError::Serialization(
                        "Responses API function call is missing call_id".into(),
                    )
                })?;
                let name = item.name.ok_or_else(|| {
                    ClawError::Serialization("Responses API function call is missing name".into())
                })?;
                let arguments = item.arguments.ok_or_else(|| {
                    ClawError::Serialization(
                        "Responses API function call is missing arguments".into(),
                    )
                })?;
                tool_calls.push(claw_api::ToolCall {
                    id,
                    function: claw_api::FunctionCall { name, arguments },
                });
            }
            _ => {}
        }
    }
    let finish_reason = match response.status.as_deref() {
        Some("incomplete") => Some(
            response
                .incomplete_details
                .map(|details| details.reason)
                .unwrap_or_else(|| "incomplete".into()),
        ),
        Some("failed" | "cancelled") => {
            return Err(ClawError::Provider(format!(
                "OpenAI Responses API finished with status {}",
                response.status.as_deref().unwrap_or("unknown")
            )));
        }
        _ if !tool_calls.is_empty() => Some("tool_calls".into()),
        Some("completed") => Some("stop".into()),
        other => other.map(str::to_owned),
    };
    let usage = response.usage.map(|usage| claw_api::Usage {
        prompt_tokens: usage.input_tokens,
        completion_tokens: usage.output_tokens,
        total_tokens: usage.total_tokens,
    });
    Ok(Response {
        content: (!content.is_empty()).then_some(content),
        tool_calls: (!tool_calls.is_empty()).then_some(tool_calls),
        finish_reason,
        usage,
    })
}

#[derive(Default)]
struct ResponsesStreamState {
    tool_indices: std::collections::HashMap<u32, u32>,
    next_tool_index: u32,
}

impl ResponsesStreamState {
    fn tool_index(&mut self, output_index: u32) -> u32 {
        if let Some(index) = self.tool_indices.get(&output_index) {
            return *index;
        }
        let index = self.next_tool_index;
        self.next_tool_index = self.next_tool_index.saturating_add(1);
        self.tool_indices.insert(output_index, index);
        index
    }
}

fn parse_responses_sse_event(
    data: &str,
    state: &mut ResponsesStreamState,
) -> Result<Option<StreamChunk>> {
    let event: ResponsesStreamEvent = serde_json::from_str(data)
        .map_err(|error| ClawError::Provider(format!("Responses SSE JSON parse error: {error}")))?;
    let index = event.output_index.unwrap_or_default();
    let chunk = match event.event_type.as_str() {
        "response.output_text.delta" => Some(StreamChunk {
            delta: claw_api::Delta {
                content: event.delta,
                tool_calls: None,
            },
            finish_reason: None,
        }),
        "response.output_item.added" => {
            let Some(item) = event.item else {
                return Ok(None);
            };
            if item.get("type").and_then(serde_json::Value::as_str) != Some("function_call") {
                return Ok(None);
            }
            let id = item
                .get("call_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            let name = item
                .get("name")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            Some(StreamChunk {
                delta: claw_api::Delta {
                    content: None,
                    tool_calls: Some(vec![claw_api::ToolCallDelta {
                        index: state.tool_index(index),
                        id,
                        function: Some(claw_api::FunctionCallDelta {
                            name,
                            arguments: None,
                        }),
                    }]),
                },
                finish_reason: None,
            })
        }
        "response.function_call_arguments.delta" => Some(StreamChunk {
            delta: claw_api::Delta {
                content: None,
                tool_calls: Some(vec![claw_api::ToolCallDelta {
                    index: state.tool_index(index),
                    id: None,
                    function: Some(claw_api::FunctionCallDelta {
                        name: None,
                        arguments: event.delta,
                    }),
                }]),
            },
            finish_reason: None,
        }),
        "response.completed" | "response.incomplete" => {
            let response = event.response.ok_or_else(|| {
                ClawError::Serialization("Responses completed event is missing response".into())
            })?;
            if let Some(error) = response.error {
                return Err(ClawError::Provider(format!(
                    "OpenAI Responses API stream failed: {error}"
                )));
            }
            let finish_reason = match response.status.as_deref() {
                Some("incomplete") => Some(
                    response
                        .incomplete_details
                        .map(|details| details.reason)
                        .unwrap_or_else(|| "incomplete".into()),
                ),
                Some("failed" | "cancelled") => {
                    return Err(ClawError::Provider(format!(
                        "OpenAI Responses API finished with status {}",
                        response.status.as_deref().unwrap_or("unknown")
                    )));
                }
                _ if response
                    .output
                    .iter()
                    .any(|item| item.item_type == "function_call") =>
                {
                    Some("tool_calls".into())
                }
                Some("completed") => Some("stop".into()),
                other => other.map(str::to_owned),
            };
            Some(StreamChunk {
                delta: claw_api::Delta {
                    content: None,
                    tool_calls: None,
                },
                finish_reason,
            })
        }
        "response.failed" | "error" => {
            let error = event.error.unwrap_or(serde_json::Value::Null);
            return Err(ClawError::Provider(format!(
                "OpenAI Responses API stream failed: {error}"
            )));
        }
        "response.function_call_arguments.done"
        | "response.output_item.done"
        | "response.content_part.added"
        | "response.content_part.done"
        | "response.output_text.done"
        | "response.created"
        | "response.in_progress"
        | "response.queued" => None,
        _ => None,
    };
    Ok(chunk)
}

/// `OpenAI` provider
pub struct OpenAIProvider {
    client: std::result::Result<Client, String>,
    api_key: String,
    base_url: String,
    api_format: OpenAIProtocol,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenAIProtocol {
    ChatCompletions,
    Responses,
}

impl OpenAIProvider {
    /// Create a new `OpenAI` provider
    #[must_use]
    pub fn new(api_key: String) -> Self {
        Self {
            client: crate::build_http_client().map_err(|e| e.to_string()),
            api_key,
            base_url: OPENAI_BASE_URL.to_string(),
            api_format: OpenAIProtocol::ChatCompletions,
        }
    }

    /// Create a new `OpenAI` provider and return initialization errors.
    ///
    /// # Errors
    ///
    /// Returns an error if the HTTP client cannot be constructed.
    pub fn try_new(api_key: String) -> Result<Self> {
        Ok(Self {
            client: Ok(crate::build_http_client()
                .map_err(|e| ClawError::Provider(format!("Failed to build HTTP client: {e}")))?),
            api_key,
            base_url: OPENAI_BASE_URL.to_string(),
            api_format: OpenAIProtocol::ChatCompletions,
        })
    }

    /// Create a new `OpenAI` provider with custom base URL
    #[cfg(test)] // 生产代码未调用（生产用 try_new/try_with_base_url），仅本文件测试使用
    #[must_use]
    pub fn with_base_url(api_key: String, base_url: String) -> Self {
        Self {
            client: crate::build_http_client().map_err(|e| e.to_string()),
            api_key,
            base_url,
            api_format: OpenAIProtocol::ChatCompletions,
        }
    }

    /// Create a new `OpenAI` provider with custom base URL and return initialization errors.
    ///
    /// # Errors
    ///
    /// Returns an error if the HTTP client cannot be constructed.
    pub fn try_with_base_url(api_key: String, base_url: String) -> Result<Self> {
        Self::try_with_base_url_and_timeout(
            api_key,
            base_url,
            Some(std::time::Duration::from_secs(
                claw_config::constants::HTTP_REQUEST_TIMEOUT_SECS,
            )),
        )
    }

    /// Create an OpenAI-compatible provider with an optional total request timeout.
    pub fn try_with_base_url_and_timeout(
        api_key: String,
        base_url: String,
        timeout: Option<std::time::Duration>,
    ) -> Result<Self> {
        Ok(Self {
            client: Ok(crate::build_http_client_with_timeout(timeout)
                .map_err(|e| ClawError::Provider(format!("Failed to build HTTP client: {e}")))?),
            api_key,
            base_url,
            api_format: OpenAIProtocol::ChatCompletions,
        })
    }

    /// Create an OpenAI Responses API provider with an optional total request timeout.
    ///
    /// # Errors
    /// Returns an error if the HTTP client cannot be constructed.
    pub fn try_with_responses_base_url_and_timeout(
        api_key: String,
        base_url: String,
        timeout: Option<std::time::Duration>,
    ) -> Result<Self> {
        let mut provider = Self::try_with_base_url_and_timeout(api_key, base_url, timeout)?;
        provider.api_format = OpenAIProtocol::Responses;
        Ok(provider)
    }

    #[cfg(test)]
    fn with_responses_base_url(api_key: String, base_url: String) -> Self {
        let mut provider = Self::with_base_url(api_key, base_url);
        provider.api_format = OpenAIProtocol::Responses;
        provider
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
    ) -> Result<Vec<OpenAIMessage>> {
        let projected = claw_api::ProviderMessage::project(
            messages,
            input_parts.map(|parts| parts.as_slice()),
        )?;
        let mut output = Vec::new();
        let mut observations = Vec::new();
        for projection in projected {
            let message = projection.message;
            if message.role != claw_api::Role::Tool {
                output.append(&mut observations);
            }
            let tool_calls = message.tool_calls.as_ref().map(|calls| {
                calls
                    .iter()
                    .map(|call| OpenAIToolCall {
                        id: call.id.clone(),
                        call_type: "function".into(),
                        function: OpenAIFunctionCall {
                            name: call.function.name.clone(),
                            arguments: call.function.arguments.clone(),
                        },
                    })
                    .collect()
            });
            let content = match projection.user_parts.as_ref() {
                Some(parts) => serde_json::Value::Array(
                    parts
                        .iter()
                        .map(Self::convert_content_part)
                        .collect::<Result<Vec<_>>>()?,
                ),
                None => serde_json::Value::String(message.content.text_projection().into_owned()),
            };
            output.push(OpenAIMessage {
                role: match message.role {
                    claw_api::Role::System => "system",
                    claw_api::Role::User => "user",
                    claw_api::Role::Assistant => "assistant",
                    claw_api::Role::Tool => "tool",
                }
                .into(),
                content: Some(content),
                tool_calls,
                tool_call_id: message.tool_call_id.clone(),
            });
            if message.role == claw_api::Role::Tool {
                let images = projection
                    .tool_parts()?
                    .into_iter()
                    .filter(|part| {
                        matches!(
                            part,
                            claw_api::ContentPart::ImageBase64 { .. }
                                | claw_api::ContentPart::ImageUrl { .. }
                        )
                    })
                    .collect::<Vec<_>>();
                if !images.is_empty() {
                    let call_id = message.tool_call_id.as_deref().ok_or_else(|| {
                        ClawError::Serialization("image observation has no tool_call_id".into())
                    })?;
                    let mut parts = vec![
                        serde_json::json!({"type":"text","text":format!("Tool observation for call '{call_id}'; error={}. Source: tool output.", projection.tool_is_error())}),
                    ];
                    for image in images {
                        parts.push(Self::convert_content_part(&image)?);
                    }
                    observations.push(OpenAIMessage {
                        role: "user".into(),
                        content: Some(serde_json::Value::Array(parts)),
                        tool_calls: None,
                        tool_call_id: None,
                    });
                }
            }
        }
        output.append(&mut observations);
        Ok(output)
    }
    fn convert_content_part(part: &claw_api::ContentPart) -> Result<serde_json::Value> {
        match part {
            claw_api::ContentPart::ImageRef { .. } => Err(ClawError::Context(
                "provider image reference has not been hydrated".into(),
            )),
            claw_api::ContentPart::Text { text } => Ok(serde_json::json!({
                "type": "text",
                "text": text,
            })),
            claw_api::ContentPart::FileText { name, text, .. } => Ok(serde_json::json!({
                "type": "text",
                "text": format!("[Attached file: {name}]\n{text}"),
            })),
            claw_api::ContentPart::ImageUrl { url, detail } => {
                let mut image_url = serde_json::Map::from_iter([(
                    "url".to_string(),
                    serde_json::Value::String(url.clone()),
                )]);
                if let Some(detail) = detail {
                    image_url.insert(
                        "detail".to_string(),
                        serde_json::Value::String(Self::image_detail(*detail).to_string()),
                    );
                }
                Ok(serde_json::json!({
                    "type": "image_url",
                    "image_url": image_url,
                }))
            }
            claw_api::ContentPart::ImageBase64 {
                media_type,
                data,
                detail,
            } => {
                let url = format!("data:{media_type};base64,{data}");
                let mut image_url = serde_json::Map::from_iter([(
                    "url".to_string(),
                    serde_json::Value::String(url),
                )]);
                if let Some(detail) = detail {
                    image_url.insert(
                        "detail".to_string(),
                        serde_json::Value::String(Self::image_detail(*detail).to_string()),
                    );
                }
                Ok(serde_json::json!({
                    "type": "image_url",
                    "image_url": image_url,
                }))
            }
        }
    }

    const fn image_detail(detail: claw_api::ImageDetail) -> &'static str {
        match detail {
            claw_api::ImageDetail::Auto => "auto",
            claw_api::ImageDetail::Low => "low",
            claw_api::ImageDetail::High => "high",
        }
    }

    fn responses_request(request: &ChatRequest, stream: bool) -> Result<serde_json::Value> {
        Self::validate_responses_request(request)?;
        let messages = Self::convert_messages(&request.messages, request.input_parts.as_ref())?;
        let mut instructions = Vec::new();
        let mut input = Vec::new();

        for message in messages {
            match message.role.as_str() {
                "system" => {
                    let text = message
                        .content
                        .as_ref()
                        .and_then(serde_json::Value::as_str)
                        .ok_or_else(|| {
                            ClawError::Serialization(
                                "Responses API system messages must contain text".into(),
                            )
                        })?;
                    if !text.is_empty() {
                        instructions.push(text.to_owned());
                    }
                }
                "tool" => {
                    let call_id = message.tool_call_id.ok_or_else(|| {
                        ClawError::Serialization("Responses API tool output has no call ID".into())
                    })?;
                    let output = message
                        .content
                        .and_then(|content| content.as_str().map(str::to_owned))
                        .unwrap_or_default();
                    input.push(serde_json::json!({
                        "type": "function_call_output",
                        "call_id": call_id,
                        "output": output,
                    }));
                }
                "user" | "assistant" => {
                    let role = message.role.clone();
                    if let Some(content) = message.content.filter(|content| !content.is_null()) {
                        let content = Self::responses_content(role.as_str(), content)?;
                        if content.as_str().is_none_or(|text| !text.is_empty())
                            && content.as_array().is_none_or(|parts| !parts.is_empty())
                        {
                            input.push(serde_json::json!({
                                "type": "message",
                                "role": role,
                                "content": content,
                            }));
                        }
                    }
                    if let Some(tool_calls) = message.tool_calls {
                        for call in tool_calls {
                            input.push(serde_json::json!({
                                "type": "function_call",
                                "call_id": call.id,
                                "name": call.function.name,
                                "arguments": call.function.arguments,
                            }));
                        }
                    }
                }
                _ => {
                    return Err(ClawError::Serialization(
                        "unsupported role in Responses API input".into(),
                    ));
                }
            }
        }

        let mut body = serde_json::json!({
            "model": request.model,
            "input": input,
            "stream": stream,
        });
        if !instructions.is_empty() {
            body["instructions"] = serde_json::Value::String(instructions.join("\n\n"));
        }
        if let Some(max_output_tokens) = request.max_tokens {
            body["max_output_tokens"] = serde_json::json!(max_output_tokens);
        }
        if let Some(temperature) = request.temperature {
            body["temperature"] = serde_json::json!(temperature);
        }
        if let Some(top_p) = request
            .top_p
            .filter(|value| (*value - 1.0).abs() > f32::EPSILON)
        {
            body["top_p"] = serde_json::json!(top_p);
        }
        if let Some(tools) = &request.tools {
            let tools = tools
                .iter()
                .map(|tool| ResponsesFunctionTool {
                    tool_type: "function",
                    name: tool.function.name.clone(),
                    description: tool.function.description.clone(),
                    parameters: tool.function.parameters.clone(),
                })
                .collect::<Vec<_>>();
            body["tools"] = serde_json::to_value(tools)
                .map_err(|error| ClawError::Serialization(error.to_string()))?;
        }
        Ok(body)
    }

    fn responses_content(role: &str, content: serde_json::Value) -> Result<serde_json::Value> {
        let serde_json::Value::Array(parts) = content else {
            return Ok(content);
        };
        if role != "user" {
            return Err(ClawError::Serialization(
                "Responses API multimodal content is supported for user messages only".into(),
            ));
        }
        let parts = parts
            .into_iter()
            .map(
                |part| match part.get("type").and_then(serde_json::Value::as_str) {
                    Some("text") => Ok(serde_json::json!({
                        "type": "input_text",
                        "text": part.get("text").cloned().unwrap_or_default(),
                    })),
                    Some("image_url") => {
                        let image = part.get("image_url").ok_or_else(|| {
                            ClawError::Serialization(
                                "OpenAI image input is missing image_url".into(),
                            )
                        })?;
                        let mut input_image = serde_json::Map::new();
                        input_image.insert(
                            "type".into(),
                            serde_json::Value::String("input_image".into()),
                        );
                        input_image.insert(
                            "image_url".into(),
                            image.get("url").cloned().ok_or_else(|| {
                                ClawError::Serialization(
                                    "OpenAI image input is missing its URL".into(),
                                )
                            })?,
                        );
                        if let Some(detail) = image.get("detail") {
                            input_image.insert("detail".into(), detail.clone());
                        }
                        Ok(serde_json::Value::Object(input_image))
                    }
                    _ => Err(ClawError::Serialization(
                        "unsupported Responses API user content part".into(),
                    )),
                },
            )
            .collect::<Result<Vec<_>>>()?;
        Ok(serde_json::Value::Array(parts))
    }

    fn validate_responses_request(request: &ChatRequest) -> Result<()> {
        if request
            .frequency_penalty
            .is_some_and(|value| value.abs() > f32::EPSILON)
            || request
                .presence_penalty
                .is_some_and(|value| value.abs() > f32::EPSILON)
            || request
                .stop_sequences
                .as_ref()
                .is_some_and(|stops| !stops.is_empty())
        {
            return Err(ClawError::Config(
                "OpenAI Responses API does not support frequency_penalty, presence_penalty, or stop_sequences".into(),
            ));
        }
        Ok(())
    }

    async fn chat_responses(&self, request: &ChatRequest) -> Result<Response> {
        crate::validate_chat_request(request)?;
        let body = Self::responses_request(request, false)?;
        let url = format!("{}/responses", self.base_url);
        let response = Self::apply_request_timeout(
            self.client()?
                .post(&url)
                .header("Authorization", format!("Bearer {}", self.api_key))
                .header(HEADER_CONTENT_TYPE, CONTENT_TYPE_JSON)
                .json(&body),
            request,
        )
        .send()
        .await
        .map_err(|error| crate::classify_request_error("HTTP error", error))?;

        let status = response.status();
        if !status.is_success() {
            let error_text = response
                .text()
                .await
                .unwrap_or_else(|_| "Unknown error".to_string());
            return Err(crate::classify_http_error(status, &error_text));
        }
        let response: ResponsesResponse = crate::decode_json_response(response).await?;
        parse_responses_response(response)
    }

    async fn stream_responses_chat(
        &self,
        request: &ChatRequest,
    ) -> Result<Box<dyn futures::Stream<Item = Result<StreamChunk>> + Send + Unpin>> {
        crate::validate_chat_request(request)?;
        let body = Self::responses_request(request, true)?;
        let url = format!("{}/responses", self.base_url);
        let response = Self::apply_request_timeout(
            self.client()?
                .post(&url)
                .header("Authorization", format!("Bearer {}", self.api_key))
                .header(HEADER_CONTENT_TYPE, CONTENT_TYPE_JSON)
                .json(&body),
            request,
        )
        .send()
        .await
        .map_err(|error| crate::classify_request_error("HTTP error", error))?;

        let status = response.status();
        if !status.is_success() {
            let error_text = response
                .text()
                .await
                .unwrap_or_else(|_| "Unknown error".to_string());
            return Err(crate::classify_http_error(status, &error_text));
        }

        let stream = crate::decode_utf8_stream(response.bytes_stream());
        let mut sse_parser = OpenAISSEParser::new();
        let mut state = ResponsesStreamState::default();
        let parsed = stream.flat_map(move |item| match item {
            Ok(text) => {
                let events = sse_parser.feed(&text);
                let chunks = events
                    .into_iter()
                    .filter_map(|event| match event {
                        SseEvent::Data(data) => {
                            match parse_responses_sse_event(&data, &mut state) {
                                Ok(Some(chunk)) => Some(Ok(chunk)),
                                Ok(None) => None,
                                Err(error) => Some(Err(error)),
                            }
                        }
                        SseEvent::Done => None,
                    })
                    .collect::<Vec<_>>();
                futures::stream::iter(chunks)
            }
            Err(error) => {
                futures::stream::iter(vec![Err(crate::classify_body_error("Stream error", error))])
            }
        });
        Ok(Box::new(Box::pin(parsed)))
    }
}

#[async_trait]
impl Provider for OpenAIProvider {
    fn name(&self) -> &'static str {
        "openai"
    }

    fn capabilities(&self) -> claw_api::ProviderCapabilities {
        claw_api::ProviderCapabilities::openai_chat_completions()
    }

    async fn is_available(&self) -> bool {
        !self.api_key.is_empty() && self.client.is_ok()
    }

    async fn chat(&self, request: &ChatRequest) -> Result<Response> {
        if self.api_format == OpenAIProtocol::Responses {
            return self.chat_responses(request).await;
        }
        crate::validate_chat_request(request)?;
        let model = request.model.clone();
        let openai_request = OpenAIRequest {
            model,
            messages: Self::convert_messages(&request.messages, request.input_parts.as_ref())?,
            max_tokens: request.max_tokens,
            temperature: request.temperature,
            top_p: request
                .top_p
                .filter(|value| (*value - 1.0).abs() > f32::EPSILON),
            frequency_penalty: request
                .frequency_penalty
                .filter(|value| value.abs() > f32::EPSILON),
            presence_penalty: request
                .presence_penalty
                .filter(|value| value.abs() > f32::EPSILON),
            stop: request
                .stop_sequences
                .clone()
                .filter(|stops| !stops.is_empty()),
            stream: Some(false),
            tools: request.tools.as_ref().map(|tools| tools.as_ref().clone()),
        };

        let url = format!("{}/chat/completions", self.base_url);

        let response = Self::apply_request_timeout(
            self.client()?
                .post(&url)
                .header("Authorization", format!("Bearer {}", self.api_key))
                .header(HEADER_CONTENT_TYPE, CONTENT_TYPE_JSON)
                .json(&openai_request),
            request,
        )
        .send()
        .await
        .map_err(|error| crate::classify_request_error("HTTP error", error))?;

        let status = response.status();
        if !status.is_success() {
            let error_text = response
                .text()
                .await
                .unwrap_or_else(|_| "Unknown error".to_string());
            return Err(crate::classify_http_error(status, &error_text));
        }

        let openai_response: OpenAIResponse = crate::decode_json_response(response).await?;

        let choice = openai_response
            .choices
            .first()
            .ok_or_else(|| ClawError::Provider("No choices in response".to_string()))?;

        let usage = openai_response.usage.map(|u| claw_api::Usage {
            prompt_tokens: u.prompt_tokens,
            completion_tokens: u.completion_tokens,
            total_tokens: u.total_tokens,
        });

        let tool_calls = choice.message.tool_calls.as_ref().map(|tcs| {
            tcs.iter()
                .map(|tc| claw_api::ToolCall {
                    id: tc.id.clone(),
                    function: claw_api::FunctionCall {
                        name: tc.function.name.clone(),
                        arguments: tc.function.arguments.clone(),
                    },
                })
                .collect()
        });

        Ok(Response {
            content: choice.message.content.clone(),
            tool_calls,
            finish_reason: choice.finish_reason.clone(),
            usage,
        })
    }

    async fn stream_chat(
        &self,
        request: &ChatRequest,
    ) -> Result<Box<dyn futures::Stream<Item = Result<StreamChunk>> + Send + Unpin>> {
        if self.api_format == OpenAIProtocol::Responses {
            return self.stream_responses_chat(request).await;
        }
        crate::validate_chat_request(request)?;
        let model = request.model.clone();
        let openai_request = OpenAIRequest {
            model,
            messages: Self::convert_messages(&request.messages, request.input_parts.as_ref())?,
            max_tokens: request.max_tokens,
            temperature: request.temperature,
            top_p: request
                .top_p
                .filter(|value| (*value - 1.0).abs() > f32::EPSILON),
            frequency_penalty: request
                .frequency_penalty
                .filter(|value| value.abs() > f32::EPSILON),
            presence_penalty: request
                .presence_penalty
                .filter(|value| value.abs() > f32::EPSILON),
            stop: request
                .stop_sequences
                .clone()
                .filter(|stops| !stops.is_empty()),
            stream: Some(true),
            tools: request.tools.as_ref().map(|tools| tools.as_ref().clone()),
        };

        let url = format!("{}/chat/completions", self.base_url);

        let response = Self::apply_request_timeout(
            self.client()?
                .post(&url)
                .header("Authorization", format!("Bearer {}", self.api_key))
                .header(HEADER_CONTENT_TYPE, CONTENT_TYPE_JSON)
                .json(&openai_request),
            request,
        )
        .send()
        .await
        .map_err(|error| crate::classify_request_error("HTTP error", error))?;

        let status = response.status();
        if !status.is_success() {
            let error_text = response
                .text()
                .await
                .unwrap_or_else(|_| "Unknown error".to_string());
            return Err(crate::classify_http_error(status, &error_text));
        }

        let stream = crate::decode_utf8_stream(response.bytes_stream());
        let mut sse_parser = OpenAISSEParser::new();
        let parsed = stream.flat_map(move |item| match item {
            Ok(text) => {
                let events = sse_parser.feed(&text);
                let chunks: Vec<_> = events
                    .into_iter()
                    .filter_map(|event| match event {
                        SseEvent::Data(data) => match parse_sse_chunk(&data) {
                            Ok(Some(chunk)) => Some(Ok(chunk)),
                            Ok(None) => None,
                            Err(e) => Some(Err(e)),
                        },
                        SseEvent::Done => None,
                    })
                    .collect();
                futures::stream::iter(chunks)
            }
            Err(e) => {
                futures::stream::iter(vec![Err(crate::classify_body_error("Stream error", e))])
            }
        });

        Ok(Box::new(Box::pin(parsed)))
    }

    async fn warmup(&self) -> Result<()> {
        // Simple health check
        let url = format!("{}/models", self.base_url);
        let response = self
            .client()?
            .get(&url)
            .header("Authorization", format!("Bearer {}", self.api_key))
            .send()
            .await
            .map_err(|error| crate::classify_request_error("Warmup error", error))?;

        if response.status().is_success() {
            Ok(())
        } else {
            Err(crate::classify_http_error(
                response.status(),
                "Warmup failed",
            ))
        }
    }

    async fn models(&self) -> Result<Vec<String>> {
        let url = format!("{}/models", self.base_url);
        let response = self
            .client()?
            .get(&url)
            .header("Authorization", format!("Bearer {}", self.api_key))
            .send()
            .await
            .map_err(|error| crate::classify_request_error("HTTP error", error))?;
        let status = response.status();
        if !status.is_success() {
            let body = response
                .text()
                .await
                .unwrap_or_else(|_| "Unknown error".to_string());
            return Err(crate::classify_http_error(status, &body));
        }
        let payload: OpenAIModelsResponse = crate::decode_json_response(response).await?;
        Ok(payload.data.into_iter().map(|model| model.id).collect())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn multiple_tool_images_follow_all_tool_outputs_in_the_atomic_group() {
        let tool = |id: &str| claw_api::Message {
            role: claw_api::Role::Tool,
            name: Some("camera".into()),
            tool_call_id: Some(id.into()),
            tool_calls: None,
            content: claw_api::ToolOutput {
                is_error: false,
                content: vec![claw_api::ToolContent::Binary {
                    mime_type: "image/png".into(),
                    data: vec![1, 2],
                }],
            }
            .into(),
        };
        let messages = vec![
            claw_api::Message {
                role: claw_api::Role::Assistant,
                content: "".into(),
                name: None,
                tool_call_id: None,
                tool_calls: Some(
                    ["camera-1", "camera-2"]
                        .into_iter()
                        .map(|id| claw_api::ToolCall {
                            id: id.into(),
                            function: claw_api::FunctionCall {
                                name: "camera".into(),
                                arguments: "{}".into(),
                            },
                        })
                        .collect(),
                ),
            },
            tool("camera-1"),
            tool("camera-2"),
            claw_api::Message {
                role: claw_api::Role::User,
                content: "latest request".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
        ];
        let parts = std::sync::Arc::new(vec![claw_api::ContentPart::Text {
            text: "user attachment".into(),
        }]);
        let before = serde_json::to_string(&messages).unwrap();
        let projected = super::OpenAIProvider::convert_messages(&messages, Some(&parts)).unwrap();
        assert_eq!(
            projected
                .iter()
                .map(|message| message.role.as_str())
                .collect::<Vec<_>>(),
            ["assistant", "tool", "tool", "user", "user", "user"]
        );
        for (index, id) in [(1, "camera-1"), (2, "camera-2")] {
            assert_eq!(projected[index].tool_call_id.as_deref(), Some(id));
            assert!(
                projected[index + 2].content.as_ref().unwrap()[0]["text"]
                    .as_str()
                    .unwrap()
                    .contains(id)
            );
        }
        assert_eq!(
            projected[5].content.as_ref().unwrap()[0]["text"],
            "latest request"
        );
        assert_eq!(
            projected[5].content.as_ref().unwrap()[1]["text"],
            "user attachment"
        );
        assert_eq!(serde_json::to_string(&messages).unwrap(), before);
    }

    #[test]
    fn native_tool_images_keep_call_source_and_do_not_replace_user_attachments() {
        let messages = vec![
            claw_api::Message {
                role: claw_api::Role::User,
                content: "original request".into(),
                name: None,
                tool_calls: None,
                tool_call_id: None,
            },
            claw_api::Message {
                role: claw_api::Role::Tool,
                content: claw_api::ToolOutput {
                    is_error: true,
                    content: vec![claw_api::ToolContent::Binary {
                        mime_type: "image/png".into(),
                        data: vec![1, 2],
                    }],
                }
                .into(),
                name: Some("observe".into()),
                tool_calls: None,
                tool_call_id: Some("camera-call".into()),
            },
        ];
        let before = serde_json::to_string(&messages).unwrap();
        let parts = std::sync::Arc::new(vec![claw_api::ContentPart::Text {
            text: "user attachment".into(),
        }]);
        let projected = super::OpenAIProvider::convert_messages(&messages, Some(&parts)).unwrap();
        assert_eq!(projected.len(), 3);
        assert_eq!(
            projected[0].content.as_ref().unwrap()[0]["text"],
            "original request"
        );
        assert_eq!(projected[1].tool_call_id.as_deref(), Some("camera-call"));
        assert!(
            projected[2].content.as_ref().unwrap()[0]["text"]
                .as_str()
                .unwrap()
                .contains("camera-call")
        );
        assert_eq!(
            projected[2].content.as_ref().unwrap()[1]["image_url"]["url"],
            "data:image/png;base64,AQI="
        );
        assert_eq!(serde_json::to_string(&messages).unwrap(), before);
    }
    use super::*;
    use claw_api::{Message, Role};
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn make_request() -> ChatRequest {
        ChatRequest {
            model: "gpt-4o".into(),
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
        let provider = OpenAIProvider::new("sk-openai-key".into());
        assert_eq!(provider.base_url, "https://api.openai.com/v1");
    }

    #[test]
    fn test_with_base_url() {
        let provider = OpenAIProvider::with_base_url(
            "sk-openai-key".into(),
            "https://custom.openai.com/v1".into(),
        );
        assert_eq!(provider.base_url, "https://custom.openai.com/v1");
    }

    #[test]
    fn responses_request_maps_instructions_images_tools_and_sampling() {
        let mut request = make_request();
        request.messages.insert(
            0,
            Message {
                role: Role::System,
                content: "use concise answers".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
        );
        request.input_parts = Some(std::sync::Arc::new(vec![
            claw_api::ContentPart::Text {
                text: "inspect this image".into(),
            },
            claw_api::ContentPart::ImageBase64 {
                media_type: "image/png".into(),
                data: "aGVsbG8=".into(),
                detail: Some(claw_api::ImageDetail::Low),
            },
        ]));
        request.temperature = Some(0.2);
        request.top_p = Some(0.4);
        request.tools = Some(std::sync::Arc::new(vec![claw_api::ToolDefinition {
            tool_type: "function".into(),
            function: claw_api::FunctionDefinition {
                name: "inspect".into(),
                description: "inspect a scene".into(),
                parameters: serde_json::json!({"type":"object","properties":{}}),
            },
        }]));

        let body = OpenAIProvider::responses_request(&request, true).unwrap();
        assert_eq!(body["model"], "gpt-4o");
        assert_eq!(body["instructions"], "use concise answers");
        assert_eq!(body["max_output_tokens"], 100);
        assert!(
            body["temperature"]
                .as_f64()
                .is_some_and(|value| (value - 0.2).abs() < 1e-6),
            "temperature should retain the requested value: {}",
            body["temperature"]
        );
        assert!(
            body["top_p"]
                .as_f64()
                .is_some_and(|value| (value - 0.4).abs() < 1e-6),
            "top_p should retain the requested value: {}",
            body["top_p"]
        );
        assert_eq!(body["stream"], true);
        assert_eq!(body["input"][0]["role"], "user");
        assert_eq!(body["input"][0]["content"][0]["type"], "input_text");
        assert_eq!(body["input"][0]["content"][0]["text"], "Hello");
        assert_eq!(body["input"][0]["content"][1]["text"], "inspect this image");
        assert_eq!(body["input"][0]["content"][2]["type"], "input_image");
        assert_eq!(
            body["input"][0]["content"][2]["image_url"],
            "data:image/png;base64,aGVsbG8="
        );
        assert_eq!(body["input"][0]["content"][2]["detail"], "low");
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["tools"][0]["name"], "inspect");
        assert_eq!(body["tools"][0]["parameters"]["type"], "object");
    }

    #[test]
    fn responses_request_preserves_function_call_and_tool_output_pairing() {
        let mut request = make_request();
        request.messages = vec![
            Message {
                role: Role::Assistant,
                content: "checking".into(),
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![claw_api::ToolCall {
                    id: "call_1".into(),
                    function: claw_api::FunctionCall {
                        name: "inspect".into(),
                        arguments: "{\"target\":\"door\"}".into(),
                    },
                }]),
            },
            Message {
                role: Role::Tool,
                content: "door is open".into(),
                name: Some("inspect".into()),
                tool_call_id: Some("call_1".into()),
                tool_calls: None,
            },
            Message {
                role: Role::User,
                content: "summarize".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
        ];

        let body = OpenAIProvider::responses_request(&request, false).unwrap();
        assert_eq!(body["input"][0]["type"], "message");
        assert_eq!(body["input"][0]["role"], "assistant");
        assert_eq!(body["input"][1]["type"], "function_call");
        assert_eq!(body["input"][1]["call_id"], "call_1");
        assert_eq!(body["input"][1]["name"], "inspect");
        assert_eq!(body["input"][2]["type"], "function_call_output");
        assert_eq!(body["input"][2]["call_id"], "call_1");
        assert_eq!(body["input"][2]["output"], "door is open");
        assert_eq!(body["input"][3]["role"], "user");
    }

    #[test]
    fn responses_request_rejects_unsupported_sampling_fields() {
        let mut request = make_request();
        request.frequency_penalty = Some(0.1);
        assert!(OpenAIProvider::responses_request(&request, false).is_err());
        request.frequency_penalty = None;
        request.stop_sequences = Some(vec!["END".into()]);
        assert!(OpenAIProvider::responses_request(&request, false).is_err());
    }

    #[test]
    fn responses_response_maps_text_tools_usage_and_completion() {
        let response: ResponsesResponse = serde_json::from_value(serde_json::json!({
            "status": "completed",
            "output": [
                {"type":"message","content":[
                    {"type":"output_text","text":"Door "},
                    {"type":"output_text","text":"is open."}
                ]},
                {"type":"function_call","call_id":"call_1","name":"inspect","arguments":"{\"target\":\"door\"}"}
            ],
            "usage": {"input_tokens": 11, "output_tokens": 7, "total_tokens": 18}
        }))
        .unwrap();
        let response = parse_responses_response(response).unwrap();
        assert_eq!(response.content.as_deref(), Some("Door is open."));
        assert_eq!(response.finish_reason.as_deref(), Some("tool_calls"));
        let call = response.tool_calls.unwrap().remove(0);
        assert_eq!(call.id, "call_1");
        assert_eq!(call.function.name, "inspect");
        assert_eq!(call.function.arguments, "{\"target\":\"door\"}");
        let usage = response.usage.unwrap();
        assert_eq!(usage.prompt_tokens, 11);
        assert_eq!(usage.completion_tokens, 7);
        assert_eq!(usage.total_tokens, 18);
    }

    #[test]
    fn responses_sse_events_map_text_tool_deltas_and_terminal_status() {
        let mut state = ResponsesStreamState::default();
        let text = parse_responses_sse_event(
            r#"{"type":"response.output_text.delta","delta":"open"}"#,
            &mut state,
        )
        .unwrap()
        .unwrap();
        assert_eq!(text.delta.content.as_deref(), Some("open"));

        let added = parse_responses_sse_event(
            r#"{"type":"response.output_item.added","output_index":4,"item":{"type":"function_call","call_id":"call_1","name":"inspect","arguments":""}}"#,
            &mut state,
        )
        .unwrap()
        .unwrap();
        let call = &added.delta.tool_calls.as_ref().unwrap()[0];
        assert_eq!(call.index, 0);
        assert_eq!(call.id.as_deref(), Some("call_1"));
        assert_eq!(
            call.function.as_ref().unwrap().name.as_deref(),
            Some("inspect")
        );

        let arguments_event = serde_json::json!({
            "type": "response.function_call_arguments.delta",
            "output_index": 4,
            "delta": r#"{"target":"door"}"#,
        })
        .to_string();
        let arguments = parse_responses_sse_event(&arguments_event, &mut state)
            .unwrap()
            .unwrap();
        let call = &arguments.delta.tool_calls.as_ref().unwrap()[0];
        assert_eq!(call.index, 0);
        assert_eq!(
            call.function.as_ref().unwrap().arguments.as_deref(),
            Some(r#"{"target":"door"}"#)
        );

        let completed = parse_responses_sse_event(
            r#"{"type":"response.completed","response":{"status":"completed","output":[{"type":"function_call","call_id":"call_1","name":"inspect","arguments":"{}"}]}}"#,
            &mut state,
        )
        .unwrap()
        .unwrap();
        assert_eq!(completed.finish_reason.as_deref(), Some("tool_calls"));
    }

    #[test]
    fn request_timeout_is_only_attached_when_positive() {
        let client = Client::new();
        for timeout in [None, Some(0)] {
            let mut request = make_request();
            request.request_timeout_secs = timeout;
            let built =
                OpenAIProvider::apply_request_timeout(client.post("http://localhost"), &request)
                    .build()
                    .unwrap();
            assert!(built.timeout().is_none());
        }

        let mut request = make_request();
        request.request_timeout_secs = Some(7);
        let built =
            OpenAIProvider::apply_request_timeout(client.post("http://localhost"), &request)
                .build()
                .unwrap();
        assert_eq!(
            built.timeout().copied(),
            Some(std::time::Duration::from_secs(7))
        );
    }

    #[test]
    fn default_optional_fields_are_omitted_from_openai_wire() {
        let payload = serde_json::to_value(OpenAIRequest {
            model: "gpt-4o".into(),
            messages: Vec::new(),
            max_tokens: None,
            temperature: None,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop: None,
            stream: Some(false),
            tools: None,
        })
        .unwrap();
        assert_eq!(
            payload,
            serde_json::json!({
                "model": "gpt-4o",
                "messages": [],
                "stream": false
            })
        );
    }

    #[test]
    fn test_name() {
        let provider = OpenAIProvider::new("key".into());
        assert_eq!(provider.name(), "openai");
    }

    #[test]
    fn test_capabilities_report_supported_and_unavailable_features() {
        let capabilities = OpenAIProvider::new("key".into()).capabilities();
        assert!(capabilities.tools);
        assert!(capabilities.streaming_tool_calls);
        assert!(capabilities.model_discovery);
        assert_eq!(
            capabilities.limitation_reasons.structured_output,
            Some(claw_api::ProviderCapabilityReason::StructuredOutputUnavailable)
        );
        assert_eq!(
            claw_api::ProviderCapabilityReason::StructuredOutputUnavailable.as_str(),
            "Structured output is not implemented by the provider adapter."
        );
        assert!(capabilities.multimodal_input);
        assert!(capabilities.multimodal_input_formats.image_url);
        assert!(capabilities.multimodal_input_formats.image_base64);
    }

    #[tokio::test]
    async fn test_chat_tool_contract_preserves_request_and_response() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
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
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [{
                            "id": "call_123",
                            "type": "function",
                            "function": {
                                "name": "lookup",
                                "arguments": "{\"city\":\"Paris\"}"
                            }
                        }
                        ]
                    },
                    "finish_reason": "tool_calls"
                }]
            })))
            .mount(&mock_server)
            .await;

        let provider = OpenAIProvider::with_base_url("key".into(), mock_server.uri());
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
        assert_eq!(tool_call.id, "call_123");
        assert_eq!(tool_call.function.name, "lookup");
        assert_eq!(tool_call.function.arguments, r#"{"city":"Paris"}"#);
    }

    #[tokio::test]
    async fn responses_chat_posts_native_request_and_converts_function_output() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/responses"))
            .and(body_partial_json(serde_json::json!({
                "input": [{"role":"user","content":"Hello"}],
                "max_output_tokens": 100,
                "stream": false
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": "completed",
                "output": [
                    {"type":"message","content":[{"type":"output_text","text":"Hello there."}]},
                    {"type":"function_call","call_id":"call_42","name":"lookup","arguments":"{\"city\":\"Paris\"}"}
                ],
                "usage": {"input_tokens": 4, "output_tokens": 5, "total_tokens": 9}
            })))
            .mount(&mock_server)
            .await;

        let provider = OpenAIProvider::with_responses_base_url("key".into(), mock_server.uri());
        let response = provider.chat(&make_request()).await.unwrap();
        assert_eq!(response.content.as_deref(), Some("Hello there."));
        assert_eq!(response.finish_reason.as_deref(), Some("tool_calls"));
        let call = response.tool_calls.unwrap().remove(0);
        assert_eq!(call.id, "call_42");
        assert_eq!(call.function.name, "lookup");
        assert_eq!(call.function.arguments, "{\"city\":\"Paris\"}");
        assert_eq!(response.usage.unwrap().total_tokens, 9);
    }

    #[tokio::test]
    async fn responses_stream_chat_converts_text_and_tool_events() {
        let mock_server = MockServer::start().await;
        let body = concat!(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Door\"}\n\n",
            "data: {\"type\":\"response.output_item.added\",\"output_index\":2,\"item\":{\"type\":\"function_call\",\"call_id\":\"call_1\",\"name\":\"inspect\",\"arguments\":\"\"}}\n\n",
            "data: {\"type\":\"response.function_call_arguments.delta\",\"output_index\":2,\"delta\":\"{}\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[{\"type\":\"function_call\",\"call_id\":\"call_1\",\"name\":\"inspect\",\"arguments\":\"{}\"}]}}\n\n"
        );
        Mock::given(method("POST"))
            .and(path("/responses"))
            .and(body_partial_json(serde_json::json!({"stream": true})))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(body),
            )
            .mount(&mock_server)
            .await;

        let provider = OpenAIProvider::with_responses_base_url("key".into(), mock_server.uri());
        let mut stream = provider.stream_chat(&make_request()).await.unwrap();
        let mut chunks = Vec::new();
        while let Some(chunk) = stream.next().await {
            chunks.push(chunk.unwrap());
        }
        assert_eq!(chunks.len(), 4);
        assert_eq!(chunks[0].delta.content.as_deref(), Some("Door"));
        assert_eq!(
            chunks[1].delta.tool_calls.as_ref().unwrap()[0]
                .id
                .as_deref(),
            Some("call_1")
        );
        assert_eq!(chunks[2].delta.tool_calls.as_ref().unwrap()[0].index, 0);
        assert_eq!(chunks[3].finish_reason.as_deref(), Some("tool_calls"));
    }

    #[tokio::test]
    async fn responses_stream_chat_preserves_incomplete_terminal_reason() {
        for reason in [Some("max_output_tokens"), Some("content_filter"), None] {
            let mock_server = MockServer::start().await;
            let terminal = serde_json::json!({
                "type": "response.incomplete",
                "sequence_number": 3,
                "response": {
                    "id": "resp_incomplete",
                    "status": "incomplete",
                    "output": [],
                    "incomplete_details": reason.map(|reason| serde_json::json!({"reason": reason})),
                    "error": null
                }
            });
            let body = format!(
                "data: {{\"type\":\"response.output_text.delta\",\"delta\":\"Partial answer\"}}\n\ndata: {terminal}\n\n"
            );
            Mock::given(method("POST"))
                .and(path("/responses"))
                .and(body_partial_json(serde_json::json!({"stream": true})))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("content-type", "text/event-stream")
                        .set_body_string(body),
                )
                .mount(&mock_server)
                .await;

            let provider = OpenAIProvider::with_responses_base_url("key".into(), mock_server.uri());
            let mut stream = provider.stream_chat(&make_request()).await.unwrap();
            let mut chunks = Vec::new();
            while let Some(chunk) = stream.next().await {
                chunks.push(chunk.unwrap());
            }
            assert_eq!(chunks.len(), 2);
            assert_eq!(chunks[0].delta.content.as_deref(), Some("Partial answer"));
            assert_eq!(
                chunks[1].finish_reason.as_deref(),
                Some(reason.unwrap_or("incomplete"))
            );
            assert!(chunks[1].delta.content.is_none());
            assert!(chunks[1].delta.tool_calls.is_none());
        }
    }

    #[tokio::test]
    async fn sampling_fields_are_forwarded_to_openai_compatible_api() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(body_partial_json(serde_json::json!({
                "temperature": 0.7,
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

        let provider = OpenAIProvider::with_base_url("key".into(), mock_server.uri());
        let mut request = make_request();
        request.temperature = Some(0.7);
        request.top_p = Some(0.4);
        request.frequency_penalty = Some(-0.2);
        request.presence_penalty = Some(0.3);
        request.stop_sequences = Some(vec!["END".to_string()]);

        let response = provider.chat(&request).await.expect("request succeeds");
        assert_eq!(response.content.as_deref(), Some("ok"));
    }

    #[test]
    fn test_is_available_with_key() {
        let provider = OpenAIProvider::new("valid-key".into());
        assert!(futures::executor::block_on(provider.is_available()));
    }

    #[test]
    fn test_is_available_empty_key() {
        let provider = OpenAIProvider::new("".into());
        assert!(!futures::executor::block_on(provider.is_available()));
    }

    #[test]
    fn test_convert_messages_all_roles() {
        let _provider = OpenAIProvider::new("key".into());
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
        let converted = OpenAIProvider::convert_messages(&messages, None).unwrap();
        assert_eq!(converted.len(), 4);
        assert_eq!(converted[0].role, "system", "System should map to system");
        assert_eq!(converted[1].role, "user", "User should map to user");
        assert_eq!(
            converted[2].role, "assistant",
            "Assistant should map to assistant"
        );
        assert_eq!(converted[3].role, "tool", "Tool should map to tool");
        assert_eq!(converted[0].content, Some(serde_json::json!("system msg")));
        assert_eq!(converted[1].content, Some(serde_json::json!("user msg")));
        assert_eq!(
            converted[2].content,
            Some(serde_json::json!("assistant msg"))
        );
        assert_eq!(converted[3].content, Some(serde_json::json!("tool msg")));
    }

    #[test]
    fn test_openai_tool_calls_deserialize() {
        let json = r#"{
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [
                        {
                            "id": "call_abc123",
                            "type": "function",
                            "function": {
                                "name": "get_weather",
                                "arguments": "{\"city\":\"NYC\"}"
                            }
                        }
                    ]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 20, "total_tokens": 30}
        }"#;
        let resp: OpenAIResponse = serde_json::from_str(json).unwrap();
        let choice = resp.choices.first().unwrap();
        assert!(choice.message.tool_calls.is_some());
        let tcs = choice.message.tool_calls.as_ref().unwrap();
        assert_eq!(tcs.len(), 1);
        assert_eq!(tcs[0].id, "call_abc123");
        assert_eq!(tcs[0].function.name, "get_weather");
        assert_eq!(tcs[0].function.arguments, "{\"city\":\"NYC\"}");
    }

    #[test]
    fn test_openai_tool_calls_none_when_absent() {
        let json = r#"{
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "Hello!"
                },
                "finish_reason": "stop"
            }]
        }"#;
        let resp: OpenAIResponse = serde_json::from_str(json).unwrap();
        let choice = resp.choices.first().unwrap();
        assert!(choice.message.tool_calls.is_none());
        assert_eq!(choice.message.content.as_deref(), Some("Hello!"));
    }

    #[test]
    fn test_openai_multiple_tool_calls() {
        let json = r#"{
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [
                        {"id": "c1", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"a.txt\"}"}},
                        {"id": "c2", "type": "function", "function": {"name": "write_file", "arguments": "{\"path\":\"b.txt\",\"content\":\"hi\"}"}}
                    ]
                },
                "finish_reason": "tool_calls"
            }]
        }"#;
        let resp: OpenAIResponse = serde_json::from_str(json).unwrap();
        let choice = resp.choices.first().unwrap();
        let tcs = choice.message.tool_calls.as_ref().unwrap();
        assert_eq!(tcs.len(), 2);
        assert_eq!(tcs[0].id, "c1");
        assert_eq!(tcs[0].function.name, "read_file");
        assert_eq!(tcs[1].id, "c2");
        assert_eq!(tcs[1].function.name, "write_file");
    }

    #[test]
    fn test_convert_messages_empty() {
        let _provider = OpenAIProvider::new("key".into());
        let messages: Vec<Message> = vec![];
        let converted = OpenAIProvider::convert_messages(&messages, None).unwrap();
        assert!(converted.is_empty());
    }

    #[tokio::test]
    async fn test_models_returns_multiple() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(r#"{"data":[{"id":"gpt-4o"},{"id":"custom-model"}]}"#),
            )
            .mount(&mock_server)
            .await;
        let provider = OpenAIProvider::with_base_url("key".into(), mock_server.uri());
        let models = provider.models().await.unwrap();
        assert_eq!(models, vec!["gpt-4o", "custom-model"]);
    }

    // ============ Error Path Tests ============

    #[tokio::test]
    async fn test_chat_invalid_api_key_401() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(401).set_body_string("Invalid API key"))
            .mount(&mock_server)
            .await;

        let provider = OpenAIProvider::with_base_url("invalid-key".into(), mock_server.uri());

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
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(403).set_body_string("Forbidden"))
            .mount(&mock_server)
            .await;

        let provider = OpenAIProvider::with_base_url("invalid-key".into(), mock_server.uri());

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
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(429).set_body_string("Rate limit exceeded"))
            .mount(&mock_server)
            .await;

        let provider = OpenAIProvider::with_base_url("key".into(), mock_server.uri());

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
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(500).set_body_string("Internal Server Error"))
            .mount(&mock_server)
            .await;

        let provider = OpenAIProvider::with_base_url("key".into(), mock_server.uri());

        let result = provider.chat(&make_request()).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("API error"));
    }

    #[tokio::test]
    async fn test_chat_network_error_unreachable() {
        let provider = OpenAIProvider::with_base_url("key".into(), "http://127.0.0.1:1".into());

        let result = provider.chat(&make_request()).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("HTTP error"));
    }

    #[tokio::test]
    async fn test_chat_parse_error_invalid_json() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string("not valid json"))
            .mount(&mock_server)
            .await;

        let provider = OpenAIProvider::with_base_url("key".into(), mock_server.uri());

        let result = provider.chat(&make_request()).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Parse error"));
    }

    #[tokio::test]
    async fn test_chat_parse_error_empty_response() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string(""))
            .mount(&mock_server)
            .await;

        let provider = OpenAIProvider::with_base_url("key".into(), mock_server.uri());

        let result = provider.chat(&make_request()).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Parse error"));
    }

    #[tokio::test]
    async fn test_chat_parse_error_malformed_json() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{\"broken\""))
            .mount(&mock_server)
            .await;

        let provider = OpenAIProvider::with_base_url("key".into(), mock_server.uri());

        let result = provider.chat(&make_request()).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Parse error"));
    }

    #[tokio::test]
    async fn test_chat_empty_choices() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"choices":[]}"#))
            .mount(&mock_server)
            .await;

        let provider = OpenAIProvider::with_base_url("key".into(), mock_server.uri());

        let result = provider.chat(&make_request()).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("No choices"));
    }

    #[tokio::test]
    async fn test_stream_chat_invalid_api_key_401() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(401).set_body_string("Unauthorized"))
            .mount(&mock_server)
            .await;

        let provider = OpenAIProvider::with_base_url("invalid-key".into(), mock_server.uri());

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
        let provider = OpenAIProvider::with_base_url("key".into(), "http://127.0.0.1:1".into());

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
            .and(path("/models"))
            .respond_with(ResponseTemplate::new(401).set_body_string("Unauthorized"))
            .mount(&mock_server)
            .await;

        let provider = OpenAIProvider::with_base_url("invalid-key".into(), mock_server.uri());

        let result = provider.warmup().await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Warmup failed"));
    }

    #[tokio::test]
    async fn test_warmup_network_error() {
        let provider = OpenAIProvider::with_base_url("key".into(), "http://127.0.0.1:1".into());

        let result = provider.warmup().await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Warmup error"));
    }

    // ============ SSE Parser Tests ============

    #[test]
    fn test_openai_sse_parse_single_chunk() {
        // 防-空壳：解析 data: {json} 得到干净文本
        let sse_data =
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"},\"finish_reason\":null}]}\n\n";
        let events = parse_sse_events(sse_data);
        assert_eq!(events.len(), 1);
        match &events[0] {
            SseEvent::Data(data) => {
                let chunk = parse_sse_chunk(data).unwrap().unwrap();
                assert_eq!(chunk.delta.content.as_deref(), Some("Hi"));
                assert!(chunk.finish_reason.is_none());
            }
            _ => panic!("Expected Data event"),
        }
    }

    #[test]
    fn test_openai_sse_parse_done_signal() {
        let sse_data = "data: [DONE]\n\n";
        let events = parse_sse_events(sse_data);
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], SseEvent::Done));
    }

    #[test]
    fn test_openai_sse_parse_multiple_chunks() {
        // 模拟真实 API 响应：多个 token
        let sse_data = "data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"},\"finish_reason\":null}]}\n\n\
                         data: {\"choices\":[{\"delta\":{\"content\":\" world\"},\"finish_reason\":null}]}\n\n\
                         data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
                         data: [DONE]\n\n";
        let events = parse_sse_events(sse_data);
        assert_eq!(events.len(), 4); // 3 data + 1 DONE

        // 第一个 chunk: "Hello"
        match &events[0] {
            SseEvent::Data(data) => {
                let chunk = parse_sse_chunk(data).unwrap().unwrap();
                assert_eq!(chunk.delta.content.as_deref(), Some("Hello"));
            }
            _ => panic!("Expected Data event"),
        }

        // 第二个 chunk: " world"
        match &events[1] {
            SseEvent::Data(data) => {
                let chunk = parse_sse_chunk(data).unwrap().unwrap();
                assert_eq!(chunk.delta.content.as_deref(), Some(" world"));
            }
            _ => panic!("Expected Data event"),
        }

        // 第三个 chunk: finish_reason=stop
        match &events[2] {
            SseEvent::Data(data) => {
                let chunk = parse_sse_chunk(data).unwrap().unwrap();
                assert!(chunk.delta.content.is_none());
                assert_eq!(chunk.finish_reason.as_deref(), Some("stop"));
            }
            _ => panic!("Expected Data event"),
        }

        // 第四个: DONE
        assert!(matches!(events[3], SseEvent::Done));
    }

    #[test]
    fn test_openai_sse_parse_tool_calls_delta() {
        // 防-协议：tool_calls delta 正确解析
        let sse_data = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_abc\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"\"}}]},\"finish_reason\":null}]}\n\n\
                         data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"city\\\":\\\"NYC\\\"}\"}}]},\"finish_reason\":null}]}\n\n\
                         data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n\
                         data: [DONE]\n\n";
        let events = parse_sse_events(sse_data);
        assert_eq!(events.len(), 4);

        // 第一个 chunk: tool_call id + name
        match &events[0] {
            SseEvent::Data(data) => {
                let chunk = parse_sse_chunk(data).unwrap().unwrap();
                let tcs = chunk.delta.tool_calls.as_ref().unwrap();
                assert_eq!(tcs.len(), 1);
                assert_eq!(tcs[0].index, 0);
                assert_eq!(tcs[0].id.as_deref(), Some("call_abc"));
                assert_eq!(
                    tcs[0].function.as_ref().unwrap().name.as_deref(),
                    Some("get_weather")
                );
            }
            _ => panic!("Expected Data event"),
        }

        // 第二个 chunk: tool_call arguments
        match &events[1] {
            SseEvent::Data(data) => {
                let chunk = parse_sse_chunk(data).unwrap().unwrap();
                let tcs = chunk.delta.tool_calls.as_ref().unwrap();
                assert_eq!(
                    tcs[0].function.as_ref().unwrap().arguments.as_deref(),
                    Some("{\"city\":\"NYC\"}")
                );
            }
            _ => panic!("Expected Data event"),
        }

        // 第三个 chunk: finish_reason=tool_calls
        match &events[2] {
            SseEvent::Data(data) => {
                let chunk = parse_sse_chunk(data).unwrap().unwrap();
                assert_eq!(chunk.finish_reason.as_deref(), Some("tool_calls"));
            }
            _ => panic!("Expected Data event"),
        }
    }

    #[test]
    fn test_openai_sse_parse_empty_choices() {
        let sse_data = "data: {\"choices\":[]}\n\n";
        let events = parse_sse_events(sse_data);
        assert_eq!(events.len(), 1);
        match &events[0] {
            SseEvent::Data(data) => {
                let result = parse_sse_chunk(data).unwrap();
                assert!(result.is_none()); // 无 choices，跳过
            }
            _ => panic!("Expected Data event"),
        }
    }

    #[test]
    fn test_openai_sse_parse_multiline_data() {
        // 多行 data 字段合并
        let sse_data = "data: {\"choices\":[\ndata: {\"delta\":{\"content\":\"test\"}}]}\n\n";
        let events = parse_sse_events(sse_data);
        assert_eq!(events.len(), 1);
        // 合并后应该是无效 JSON，但这验证了多行合并逻辑
        // 实际使用中，OpenAI 不会发送跨行的 JSON
    }

    #[test]
    fn test_openai_sse_parse_no_content_no_tool_calls() {
        // 既无 content 又无 tool_calls 的 chunk 应被跳过
        let sse_data = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":null}]}\n\n";
        let events = parse_sse_events(sse_data);
        assert_eq!(events.len(), 1);
        match &events[0] {
            SseEvent::Data(data) => {
                let result = parse_sse_chunk(data).unwrap();
                assert!(result.is_none()); // 应该跳过
            }
            _ => panic!("Expected Data event"),
        }
    }

    #[test]
    fn test_openai_sse_parse_comment_lines_ignored() {
        // 注释行应被忽略
        let sse_data = ": This is a comment\ndata: {\"choices\":[{\"delta\":{\"content\":\"Hi\"},\"finish_reason\":null}]}\n\n";
        let events = parse_sse_events(sse_data);
        assert_eq!(events.len(), 1);
        match &events[0] {
            SseEvent::Data(data) => {
                let chunk = parse_sse_chunk(data).unwrap().unwrap();
                assert_eq!(chunk.delta.content.as_deref(), Some("Hi"));
            }
            _ => panic!("Expected Data event"),
        }
    }

    #[test]
    fn test_openai_sse_parse_real_api_response_sample() {
        // 防-协议：用真实 API 响应样本验证解析
        let sse_data = "data: {\"id\":\"chatcmpl-123\",\"object\":\"chat.completion.chunk\",\"created\":1694268190,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},\"finish_reason\":null}]}\n\n\
                         data: {\"id\":\"chatcmpl-123\",\"object\":\"chat.completion.chunk\",\"created\":1694268190,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hello\"},\"finish_reason\":null}]}\n\n\
                         data: {\"id\":\"chatcmpl-123\",\"object\":\"chat.completion.chunk\",\"created\":1694268190,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"!\"},\"finish_reason\":null}]}\n\n\
                         data: {\"id\":\"chatcmpl-123\",\"object\":\"chat.completion.chunk\",\"created\":1694268190,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
                         data: [DONE]\n\n";
        let events = parse_sse_events(sse_data);
        assert_eq!(events.len(), 5); // 4 data + 1 DONE

        // 第一个 chunk: 空 content (role only)
        match &events[0] {
            SseEvent::Data(data) => {
                let chunk = parse_sse_chunk(data).unwrap().unwrap();
                // content 是空字符串，不是 None
                assert_eq!(chunk.delta.content.as_deref(), Some(""));
            }
            _ => panic!("Expected Data event"),
        }

        // 第二个 chunk: "Hello"
        match &events[1] {
            SseEvent::Data(data) => {
                let chunk = parse_sse_chunk(data).unwrap().unwrap();
                assert_eq!(chunk.delta.content.as_deref(), Some("Hello"));
            }
            _ => panic!("Expected Data event"),
        }

        // 第三个 chunk: "!"
        match &events[2] {
            SseEvent::Data(data) => {
                let chunk = parse_sse_chunk(data).unwrap().unwrap();
                assert_eq!(chunk.delta.content.as_deref(), Some("!"));
            }
            _ => panic!("Expected Data event"),
        }

        // 第四个 chunk: finish_reason=stop
        match &events[3] {
            SseEvent::Data(data) => {
                let chunk = parse_sse_chunk(data).unwrap().unwrap();
                assert_eq!(chunk.finish_reason.as_deref(), Some("stop"));
            }
            _ => panic!("Expected Data event"),
        }

        // 第五个: DONE
        assert!(matches!(events[4], SseEvent::Done));
    }

    #[test]
    fn test_convert_messages_preserves_tool_calls() {
        // 防-H2：验证 tool_calls 信息不丢失
        let messages = vec![Message {
            role: Role::Assistant,
            content: "I'll call a tool".into(),
            name: None,
            tool_call_id: None,
            tool_calls: Some(vec![claw_api::ToolCall {
                id: "call_123".into(),
                function: claw_api::FunctionCall {
                    name: "get_weather".into(),
                    arguments: "{\"city\":\"NYC\"}".into(),
                },
            }]),
        }];
        let converted = OpenAIProvider::convert_messages(&messages, None).unwrap();
        assert_eq!(converted.len(), 1);
        let tool_calls = converted[0].tool_calls.as_ref().unwrap();
        assert_eq!(tool_calls.len(), 1);
        assert_eq!(tool_calls[0].id, "call_123");
        assert_eq!(tool_calls[0].function.name, "get_weather");
        assert_eq!(tool_calls[0].function.arguments, "{\"city\":\"NYC\"}");
    }

    #[test]
    fn test_convert_messages_none_tool_calls() {
        // 没有 tool_calls 的消息应该保持 None
        let messages = vec![Message {
            role: Role::User,
            content: "Hello".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }];
        let converted = OpenAIProvider::convert_messages(&messages, None).unwrap();
        assert!(converted[0].tool_calls.is_none());
    }

    #[test]
    fn test_convert_messages_maps_multimodal_content_parts() {
        let messages = vec![Message {
            role: Role::User,
            content: "describe".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }];
        let parts = std::sync::Arc::new(vec![claw_api::ContentPart::ImageBase64 {
            media_type: "image/png".into(),
            data: "aGVsbG8=".into(),
            detail: Some(claw_api::ImageDetail::High),
        }]);
        let converted = OpenAIProvider::convert_messages(&messages, Some(&parts)).unwrap();
        let content = converted[0].content.as_ref().unwrap();
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[1]["type"], "image_url");
        assert_eq!(
            content[1]["image_url"]["url"],
            "data:image/png;base64,aGVsbG8="
        );
        assert_eq!(content[1]["image_url"]["detail"], "high");
    }

    // ============ OpenAISSEParser 测试 ============

    #[test]
    fn test_openai_sse_parser_chunked_delivery() {
        // 模拟 SSE 数据分多个 chunk 到达
        let mut parser = OpenAISSEParser::new();

        // 第一个 chunk：部分数据
        let events1 = parser.feed("data: {\"choices\":[{\"delta\":{\"content\":\"Hel");
        assert!(events1.is_empty(), "数据不完整，不应有事件");

        // 第二个 chunk：剩余数据 + 空行
        let events2 = parser.feed("lo\"},\"finish_reason\":null}]}\n\n");
        assert_eq!(events2.len(), 1);
        match &events2[0] {
            SseEvent::Data(data) => {
                let chunk = parse_sse_chunk(data).unwrap().unwrap();
                assert_eq!(chunk.delta.content.as_deref(), Some("Hello"));
            }
            _ => panic!("Expected Data event"),
        }
    }

    #[test]
    fn test_openai_sse_parser_empty_feed_preserves_partial_line() {
        let mut parser = OpenAISSEParser::new();
        assert!(
            parser
                .feed("data: {\"choices\":[{\"delta\":{\"content\":\"你")
                .is_empty()
        );
        assert!(parser.feed("").is_empty());

        let events = parser.feed("好\"}}]}\n\n");
        assert_eq!(events.len(), 1);
        let SseEvent::Data(data) = &events[0] else {
            panic!("expected a complete SSE data event");
        };
        let chunk = parse_sse_chunk(data).unwrap().unwrap();
        assert_eq!(chunk.delta.content.as_deref(), Some("你好"));
    }

    #[test]
    fn test_openai_sse_parser_multiline_data_crosses_single_lf_chunk_boundary() {
        let mut parser = OpenAISSEParser::new();
        let first = parser.feed("data: {\"choices\":[{\"delta\":\n");
        assert!(first.is_empty(), "single LF must not end an SSE event");

        let events = parser.feed("data: {\"content\":\"Hello\"},\"finish_reason\":null}]}\n\n");
        assert_eq!(events.len(), 1);
        let SseEvent::Data(data) = &events[0] else {
            panic!("expected one complete SSE data event");
        };
        let chunk = parse_sse_chunk(data).unwrap().unwrap();
        assert_eq!(chunk.delta.content.as_deref(), Some("Hello"));
    }

    #[test]
    fn test_openai_sse_parser_state_across_feeds() {
        // 验证 parser 在多次 feed 调用间正确维护状态
        let mut parser = OpenAISSEParser::new();

        // 第一个完整事件分两次 feed
        let events1 = parser.feed("data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}");
        assert!(events1.is_empty(), "未遇到空行，不应有事件");

        // The first LF ends the data line but is not the blank-line boundary.
        let line_end = parser.feed("\n");
        assert!(line_end.is_empty(), "single LF must not end an SSE event");

        // The second LF creates the blank line that dispatches the event.
        let events2 = parser.feed("\n");
        assert_eq!(events2.len(), 1);
        match &events2[0] {
            SseEvent::Data(data) => {
                let chunk = parse_sse_chunk(data).unwrap().unwrap();
                assert_eq!(chunk.delta.content.as_deref(), Some("Hi"));
            }
            _ => panic!("Expected Data event"),
        }

        // 第二个事件在同一 feed 中
        let events3 = parser.feed("data: {\"choices\":[{\"delta\":{\"content\":\" there\"}}]}\n\n");
        assert_eq!(events3.len(), 1);
        match &events3[0] {
            SseEvent::Data(data) => {
                let chunk = parse_sse_chunk(data).unwrap().unwrap();
                assert_eq!(chunk.delta.content.as_deref(), Some(" there"));
            }
            _ => panic!("Expected Data event"),
        }
    }

    #[test]
    fn test_openai_sse_parse_malformed_json() {
        // 畸形 JSON 应返回解析错误
        let sse_data = "data: {invalid json}\n\n";
        let events = parse_sse_events(sse_data);
        assert_eq!(events.len(), 1);
        match &events[0] {
            SseEvent::Data(data) => {
                let result = parse_sse_chunk(data);
                assert!(result.is_err());
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("SSE JSON parse error")
                );
            }
            _ => panic!("Expected Data event"),
        }
    }

    #[test]
    fn test_openai_sse_parse_only_done() {
        // 仅包含 [DONE] 信号的流
        let sse_data = "data: [DONE]\n\n";
        let events = parse_sse_events(sse_data);
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], SseEvent::Done));
    }

    #[test]
    fn test_openai_sse_parser_empty_input() {
        // 空输入不应产生事件
        let mut parser = OpenAISSEParser::new();
        let events = parser.feed("");
        assert!(events.is_empty());
    }

    #[test]
    fn test_openai_sse_parse_multiple_tool_calls_in_delta() {
        // 单个 delta 中包含多个 tool_calls
        let sse_data = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"read_file\",\"arguments\":\"\"}},{\"index\":1,\"id\":\"c2\",\"function\":{\"name\":\"write_file\",\"arguments\":\"\"}}]},\"finish_reason\":null}]}\n\n";
        let events = parse_sse_events(sse_data);
        assert_eq!(events.len(), 1);
        match &events[0] {
            SseEvent::Data(data) => {
                let chunk = parse_sse_chunk(data).unwrap().unwrap();
                let tcs = chunk.delta.tool_calls.as_ref().unwrap();
                assert_eq!(tcs.len(), 2);
                assert_eq!(tcs[0].index, 0);
                assert_eq!(tcs[0].id.as_deref(), Some("c1"));
                assert_eq!(tcs[1].index, 1);
                assert_eq!(tcs[1].id.as_deref(), Some("c2"));
            }
            _ => panic!("Expected Data event"),
        }
    }

    #[test]
    fn test_openai_sse_parse_carriage_return_line_endings() {
        // 验证 Windows 风格换行符 (\r\n) 正确处理
        let sse_data =
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"},\"finish_reason\":null}]}\r\n\r\n";
        let events = parse_sse_events(sse_data);
        assert_eq!(events.len(), 1);
        match &events[0] {
            SseEvent::Data(data) => {
                let chunk = parse_sse_chunk(data).unwrap().unwrap();
                assert_eq!(chunk.delta.content.as_deref(), Some("Hi"));
            }
            _ => panic!("Expected Data event"),
        }
    }

    #[test]
    fn test_tool_calls_preserved() {
        // 防-协议：多轮对话中 tool_calls 信息不断裂
        // 模拟：User → Assistant(tool_calls) → Tool(result) → Assistant(final)
        let messages = vec![
            Message {
                role: Role::User,
                content: "What's the weather in NYC?".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            Message {
                role: Role::Assistant,
                content: String::new().into(),
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![claw_api::ToolCall {
                    id: "call_weather_001".into(),
                    function: claw_api::FunctionCall {
                        name: "get_weather".into(),
                        arguments: "{\"city\":\"NYC\"}".into(),
                    },
                }]),
            },
            Message {
                role: Role::Tool,
                content: "{\"temp\":72,\"condition\":\"sunny\"}".into(),
                name: None,
                tool_call_id: Some("call_weather_001".into()),
                tool_calls: None,
            },
            Message {
                role: Role::Assistant,
                content: "The weather in NYC is 72°F and sunny.".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
        ];

        let converted = OpenAIProvider::convert_messages(&messages, None).unwrap();
        assert_eq!(converted.len(), 4);

        // User 消息：无 tool_calls
        assert_eq!(converted[0].role, "user");
        assert!(converted[0].tool_calls.is_none());
        assert!(converted[0].tool_call_id.is_none());

        // Assistant 消息：tool_calls 必须保留
        assert_eq!(converted[1].role, "assistant");
        let tcs = converted[1]
            .tool_calls
            .as_ref()
            .expect("tool_calls should be present");
        assert_eq!(tcs.len(), 1);
        assert_eq!(tcs[0].id, "call_weather_001");
        assert_eq!(tcs[0].call_type, "function");
        assert_eq!(tcs[0].function.name, "get_weather");
        assert_eq!(tcs[0].function.arguments, "{\"city\":\"NYC\"}");

        // Tool 消息：tool_call_id 必须保留（关联 tool 结果与调用）
        assert_eq!(converted[2].role, "tool");
        assert_eq!(
            converted[2].tool_call_id.as_deref(),
            Some("call_weather_001")
        );
        assert!(converted[2].tool_calls.is_none());

        // 最终 Assistant 消息：无 tool_calls
        assert_eq!(converted[3].role, "assistant");
        assert!(converted[3].tool_calls.is_none());
        assert!(converted[3].tool_call_id.is_none());
    }

    #[test]
    fn test_convert_messages_multi_turn_multiple_tool_calls() {
        // 防-协议：多个并行 tool_calls 在多轮对话中全部保留
        let messages = vec![
            Message {
                role: Role::User,
                content: "Compare weather in NYC and London".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            Message {
                role: Role::Assistant,
                content: String::new().into(),
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![
                    claw_api::ToolCall {
                        id: "call_nyc".into(),
                        function: claw_api::FunctionCall {
                            name: "get_weather".into(),
                            arguments: "{\"city\":\"NYC\"}".into(),
                        },
                    },
                    claw_api::ToolCall {
                        id: "call_lon".into(),
                        function: claw_api::FunctionCall {
                            name: "get_weather".into(),
                            arguments: "{\"city\":\"London\"}".into(),
                        },
                    },
                ]),
            },
            Message {
                role: Role::Tool,
                content: "{\"temp\":72}".into(),
                name: None,
                tool_call_id: Some("call_nyc".into()),
                tool_calls: None,
            },
            Message {
                role: Role::Tool,
                content: "{\"temp\":60}".into(),
                name: None,
                tool_call_id: Some("call_lon".into()),
                tool_calls: None,
            },
            Message {
                role: Role::Assistant,
                content: "NYC is 72°F, London is 60°F.".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
        ];

        let converted = OpenAIProvider::convert_messages(&messages, None).unwrap();
        assert_eq!(converted.len(), 5);

        // 验证 assistant 消息有 2 个 tool_calls
        let tcs = converted[1].tool_calls.as_ref().unwrap();
        assert_eq!(tcs.len(), 2);
        assert_eq!(tcs[0].id, "call_nyc");
        assert_eq!(tcs[0].function.name, "get_weather");
        assert_eq!(tcs[1].id, "call_lon");
        assert_eq!(tcs[1].function.name, "get_weather");
        assert_eq!(tcs[1].function.arguments, "{\"city\":\"London\"}");

        // 验证两个 tool 消息分别携带正确的 tool_call_id
        assert_eq!(converted[2].role, "tool");
        assert_eq!(converted[2].tool_call_id.as_deref(), Some("call_nyc"));
        assert_eq!(converted[3].role, "tool");
        assert_eq!(converted[3].tool_call_id.as_deref(), Some("call_lon"));
    }
}
