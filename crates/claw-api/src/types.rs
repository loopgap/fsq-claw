//! Core types for Claw API

use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Maximum number of explicit multimodal parts in one request.
pub const MAX_MULTIMODAL_PARTS: usize = 8;
/// Maximum encoded request-side media/text payload retained by the durable
/// request ledger. This bounds memory, SQLite and provider request pressure.
pub const MAX_MULTIMODAL_INPUT_BYTES: usize = 8 * 1024 * 1024;

/// Detail hint understood by OpenAI-compatible vision endpoints. Other
/// adapters preserve the request but may ignore this hint.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ImageDetail {
    Auto,
    Low,
    High,
}

/// Provider-neutral input part for the current user request.
///
/// This is deliberately separate from the historical text-only `Message`
/// schema. The runtime persists it with the request/checkpoint and providers
/// project it into their native wire format without downloading remote data.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text {
        text: String,
    },
    /// A bounded local text file, kept distinct from the user's prose so the
    /// GUI can render the attachment name and the runtime can audit it.
    FileText {
        name: String,
        media_type: String,
        text: String,
    },
    ImageUrl {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<ImageDetail>,
    },
    ImageBase64 {
        media_type: String,
        data: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<ImageDetail>,
    },
    /// Internal durable image reference. Public request admission rejects client-supplied refs.
    ImageRef {
        reference: crate::media::MediaRef,
        /// SHA-256 of this original encoded input part, for exact replay matching.
        original_sha256: String,
        /// Original whole request digest retained for compact replay receipts.
        request_sha256: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<ImageDetail>,
    },
}

impl ContentPart {
    /// Validate one part without performing network or filesystem access.
    pub fn validate(&self) -> std::result::Result<(), String> {
        match self {
            Self::ImageRef { .. } => {
                Err("image references may only be issued by the runtime".into())
            }
            Self::Text { text } if text.trim().is_empty() => {
                Err("multimodal text part must not be empty".to_string())
            }
            Self::Text { .. } => Ok(()),
            Self::FileText {
                name,
                media_type,
                text,
            } => {
                if name.trim().is_empty() || name.len() > 256 {
                    return Err("attached text file name must contain 1-256 bytes".to_string());
                }
                if media_type.trim().is_empty() || media_type.len() > 128 {
                    return Err("attached text file media type is invalid".to_string());
                }
                if text.is_empty() {
                    return Err("attached text file must not be empty".to_string());
                }
                if text.len() > MAX_MULTIMODAL_INPUT_BYTES {
                    return Err("attached text file exceeds the multimodal input limit".to_string());
                }
                Ok(())
            }
            Self::ImageUrl { url, .. } => {
                let is_http = url.starts_with("https://") || url.starts_with("http://");
                let is_image_data = url.starts_with("data:image/");
                if !is_http && !is_image_data {
                    return Err("image URL must use http(s) or a base64 image data URL".to_string());
                }
                if url.len() > MAX_MULTIMODAL_INPUT_BYTES {
                    return Err("image URL exceeds the multimodal input limit".to_string());
                }
                if is_image_data {
                    let (mime, data) = url[5..].split_once(";base64,").ok_or_else(|| {
                        "image data URL must contain canonical Base64".to_string()
                    })?;
                    crate::media::validate_image_base64(mime, data, MAX_MULTIMODAL_INPUT_BYTES)
                        .map_err(|error| error.to_string())?;
                }
                Ok(())
            }
            Self::ImageBase64 {
                media_type, data, ..
            } => crate::media::validate_image_base64(media_type, data, MAX_MULTIMODAL_INPUT_BYTES)
                .map_err(|error| error.to_string()),
        }
    }

    /// Return a bounded estimate used for context admission, without decoding
    /// or copying image bytes. Provider billing remains provider-specific.
    #[must_use]
    pub fn estimated_tokens(&self) -> usize {
        match self {
            Self::Text { text } => text.len().saturating_add(16),
            Self::FileText { name, text, .. } => {
                name.len().saturating_add(text.len()).saturating_add(32)
            }
            Self::ImageUrl { url, .. } => 1024usize.saturating_add(url.len().min(4096) / 4),
            Self::ImageBase64 { data, .. } => 1024usize.saturating_add(data.len().min(16_384) / 4),
            Self::ImageRef { reference, .. } => 1024usize.saturating_add(
                usize::try_from(reference.length)
                    .unwrap_or(usize::MAX)
                    .div_ceil(3)
                    .saturating_mul(4)
                    .min(16_384)
                    / 4,
            ),
        }
    }

    /// Build a complete multimodal payload for a user message. A request may
    /// provide only attachments; the text projection is then prepended once.
    pub fn effective_for_user_message(
        message: &str,
        parts: &[Self],
    ) -> std::result::Result<Vec<Self>, String> {
        for part in parts {
            part.validate()?;
        }
        if parts.is_empty() {
            return Ok(Vec::new());
        }
        let message_is_already_present = parts
            .iter()
            .any(|part| matches!(part, Self::Text { text } if text == message));
        if message.is_empty() || message_is_already_present {
            return Ok(parts.to_vec());
        }
        let mut effective = Vec::with_capacity(parts.len().saturating_add(1));
        effective.push(Self::Text {
            text: message.to_string(),
        });
        effective.extend_from_slice(parts);
        Ok(effective)
    }

    /// Decode the local data-URL form for adapters such as Ollama that accept
    /// only base64 image bytes and must never fetch remote URLs.
    pub fn as_ollama_base64(&self) -> std::result::Result<Option<String>, String> {
        match self {
            Self::ImageRef { .. } => {
                Err("durable image reference must be hydrated by the runtime".into())
            }
            Self::ImageBase64 { data, .. } => Ok(Some(data.clone())),
            Self::ImageUrl { url, .. } if url.starts_with("data:image/") => url
                .split_once(",")
                .map(|(_, data)| Some(data.to_string()))
                .ok_or_else(|| "invalid image data URL".to_string()),
            Self::ImageUrl { .. } => Err(
                "remote image URLs are unavailable for the Ollama REST adapter; use base64 data"
                    .to_string(),
            ),
            Self::Text { .. } | Self::FileText { .. } => Ok(None),
        }
    }
}

/// Message role in conversation
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

/// A message in the conversation
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum MessageContent {
    Text(String),
    /// The user's original text and bounded attachments; image payloads are durable refs.
    User {
        text: String,
        parts: Vec<ContentPart>,
    },
    Tool(crate::ToolOutput),
}

impl MessageContent {
    /// Borrow ordinary text; generate a display projection of a structured tool result only when needed.
    #[must_use]
    pub fn text_projection(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Self::Text(text) => std::borrow::Cow::Borrowed(text),
            Self::Tool(output) => std::borrow::Cow::Owned(output.text_projection()),
            Self::User { text, .. } => std::borrow::Cow::Borrowed(text),
        }
    }

    /// Preserve the existing text bound and image estimate without allocating encoded media copies.
    #[must_use]
    pub fn estimated_tokens(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            Self::User { text, parts } => parts.iter().fold(text.len(), |total, part| {
                total.saturating_add(part.estimated_tokens())
            }),
            Self::Tool(output) => output.content.iter().fold(0_usize, |total, content| {
                let tokens = match content {
                    crate::ToolContent::Text { text } => text.len(),
                    crate::ToolContent::Json { value } => {
                        crate::budget::serialized_json_size(value, usize::MAX).unwrap_or(usize::MAX)
                    }
                    crate::ToolContent::Binary { data, .. } => 1024_usize
                        .saturating_add(data.len().div_ceil(3).saturating_mul(4).min(16_384) / 4),
                    crate::ToolContent::Media { reference } => 1024_usize.saturating_add(
                        usize::try_from(reference.length)
                            .unwrap_or(usize::MAX)
                            .div_ceil(3)
                            .saturating_mul(4)
                            .min(16_384)
                            / 4,
                    ),
                };
                total.saturating_add(tokens)
            }),
        }
    }
}

impl From<String> for MessageContent {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}
impl From<&str> for MessageContent {
    fn from(text: &str) -> Self {
        Self::Text(text.to_string())
    }
}
impl From<crate::ToolOutput> for MessageContent {
    fn from(output: crate::ToolOutput) -> Self {
        Self::Tool(output)
    }
}
impl std::fmt::Display for MessageContent {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.text_projection())
    }
}

/// Persistent message with one authoritative content representation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Message {
    pub role: Role,
    pub content: MessageContent,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
}

impl Message {
    /// Estimate the complete message, including tool metadata and protocol framing.
    ///
    /// Text uses UTF-8 bytes; images retain the existing provider-neutral heuristic.
    /// This is an admission estimate, not a provider billing measurement.
    #[must_use]
    pub fn estimated_tokens(&self) -> usize {
        let mut tokens = self
            .content
            .estimated_tokens()
            .saturating_add(self.name.as_ref().map_or(0, String::len))
            .saturating_add(self.tool_call_id.as_ref().map_or(0, String::len))
            .saturating_add(16);
        if let Some(calls) = &self.tool_calls {
            for call in calls {
                tokens = tokens
                    .saturating_add(call.id.len())
                    .saturating_add(call.function.name.len())
                    .saturating_add(call.function.arguments.len())
                    .saturating_add(16);
            }
        }
        tokens
    }
}

impl AsRef<Message> for Message {
    fn as_ref(&self) -> &Message {
        self
    }
}

/// Find a chronological Assistant/Tool group without joining reused call IDs from older requests.
#[must_use]
pub fn atomic_message_group<M: AsRef<Message>>(
    messages: &[M],
    index: usize,
) -> Option<std::ops::Range<usize>> {
    let mut start = 0;
    while start < messages.len() {
        let message = messages[start].as_ref();
        let mut end = start + 1;
        if message.role == Role::Assistant
            && message
                .tool_calls
                .as_ref()
                .is_some_and(|calls| !calls.is_empty())
        {
            while end < messages.len() && messages[end].as_ref().role == Role::Tool {
                end += 1;
            }
        }
        if (start..end).contains(&index) {
            return Some(start..end);
        }
        start = end;
    }
    None
}

/// Find the latest original user request, excluding the host's retrieved-memory projection.
#[must_use]
pub fn latest_user_message_index<M: AsRef<Message>>(messages: &[M]) -> Option<usize> {
    messages.iter().rposition(|message| {
        let message = message.as_ref();
        message.role == Role::User && message.name.as_deref() != Some("retrieved_memory")
    })
}

/// Protect pinned context, the latest original user and the trailing atomic group.
#[must_use]
pub fn protected_message_indices<M: AsRef<Message>>(
    messages: &[M],
    pinned_count: usize,
) -> std::collections::BTreeSet<usize> {
    let mut protected = std::collections::BTreeSet::new();
    for index in 0..pinned_count.min(messages.len()) {
        protected.extend(atomic_message_group(messages, index).into_iter().flatten());
    }
    if let Some(index) = latest_user_message_index(messages) {
        protected.extend(atomic_message_group(messages, index).into_iter().flatten());
    }
    if let Some(index) = messages.len().checked_sub(1) {
        protected.extend(atomic_message_group(messages, index).into_iter().flatten());
    }
    protected
}

/// Temporary provider view; it borrows durable identity and never adds observations to user history.
pub struct ProviderMessage<'a> {
    pub message: &'a Message,
    pub user_parts: Option<Vec<ContentPart>>,
}

impl<'a> ProviderMessage<'a> {
    /// Associate user attachments before any provider-specific observation messages are generated.
    pub fn project(
        messages: &'a [Message],
        input_parts: Option<&[ContentPart]>,
    ) -> crate::Result<Vec<Self>> {
        let last_user = latest_user_message_index(messages);
        if last_user.is_none() && input_parts.is_some_and(|parts| !parts.is_empty()) {
            return Err(crate::ClawError::Context(
                "user attachments require the original user message".into(),
            ));
        }
        messages
            .iter()
            .enumerate()
            .map(|(index, message)| {
                if matches!(message.content, MessageContent::Tool(_)) && message.role != Role::Tool
                {
                    return Err(crate::ClawError::Serialization(
                        "tool content is attached to a non-tool message".into(),
                    ));
                }
                let user_parts = if let MessageContent::User { text, parts } = &message.content {
                    if message.role != Role::User {
                        return Err(crate::ClawError::Serialization(
                            "user input content is attached to a non-user message".into(),
                        ));
                    }
                    Some(
                        ContentPart::effective_for_user_message(text, parts)
                            .map_err(crate::ClawError::Config)?,
                    )
                } else if Some(index) == last_user {
                    input_parts
                        .filter(|parts| !parts.is_empty())
                        .map(|parts| {
                            ContentPart::effective_for_user_message(
                                &message.content.text_projection(),
                                parts,
                            )
                            .map_err(crate::ClawError::Config)
                        })
                        .transpose()?
                } else {
                    None
                };
                Ok(Self {
                    message,
                    user_parts,
                })
            })
            .collect()
    }

    /// Project ordered tool content while keeping its call association and error flag in the original message.
    pub fn tool_parts(&self) -> crate::Result<Vec<ContentPart>> {
        let MessageContent::Tool(output) = &self.message.content else {
            return Ok(vec![ContentPart::Text {
                text: self.message.content.text_projection().into_owned(),
            }]);
        };
        output
            .content
            .iter()
            .map(|content| match content {
                crate::ToolContent::Text { text } => Ok(ContentPart::Text { text: text.clone() }),
                crate::ToolContent::Json { value } => Ok(ContentPart::Text {
                    text: value.to_string(),
                }),
                crate::ToolContent::Binary { mime_type, data } => {
                    use base64::Engine as _;
                    crate::media::validate_image_mime(mime_type)?;
                    Ok(ContentPart::ImageBase64 {
                        media_type: mime_type.clone(),
                        data: base64::engine::general_purpose::STANDARD.encode(data),
                        detail: Some(ImageDetail::Low),
                    })
                }
                crate::ToolContent::Media { .. } => Err(crate::ClawError::Context(
                    "provider media reference has not been resolved by the runtime".into(),
                )),
            })
            .collect()
    }

    #[must_use]
    pub fn tool_is_error(&self) -> bool {
        matches!(&self.message.content, MessageContent::Tool(output) if output.is_error)
    }
}

/// A tool call request
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub function: FunctionCall,
}

/// Function call details
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FunctionCall {
    pub name: String,
    pub arguments: String,
}

/// Tool result
#[cfg(test)] // 生产代码未引用，仅本文件 serde 往返测试使用
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub tool_call_id: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
}

/// LLM response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

/// Token usage statistics
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Usage {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub total_tokens: u32,
}

/// Chat completion request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<Message>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frequency_penalty: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence_penalty: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_sequences: Option<Vec<String>>,
    /// Provider-specific request timeout in seconds. `None` delegates to the
    /// provider/runtime default; zero explicitly disables the provider-only
    /// timeout while the run budget remains authoritative.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_timeout_secs: Option<u64>,
    /// Additional provider retries for this logical call. The provider wrapper
    /// clamps this value to its configured safety maximum.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Arc<Vec<ToolDefinition>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
    /// Explicit multimodal parts for the current user request. Historical
    /// `Message` values remain text-only for schema compatibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_parts: Option<Arc<Vec<ContentPart>>>,
}

/// Tool definition for LLM
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    #[serde(rename = "type")]
    pub tool_type: String,
    pub function: FunctionDefinition,
}

/// Function definition
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionDefinition {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

/// Stream chunk
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamChunk {
    pub delta: Delta,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
}

/// Delta content
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Delta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCallDelta>>,
}

/// Tool call delta for streaming
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallDelta {
    pub index: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub function: Option<FunctionCallDelta>,
}

/// Function call delta
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionCallDelta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arguments: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_reference_estimate_matches_the_encoded_payload() {
        for length in [1, 2, 3, 4, 12_420, 16_384, 80 * 1024] {
            let encoded = ContentPart::ImageBase64 {
                media_type: "image/png".into(),
                data: crate::media::encode_image_base64(&vec![42; length]),
                detail: Some(ImageDetail::Low),
            };
            let saved = ContentPart::ImageRef {
                reference: crate::media::MediaRef {
                    id: "a".repeat(32),
                    mime_type: "image/png".into(),
                    length: length as u64,
                    sha256: "b".repeat(64),
                },
                original_sha256: "c".repeat(64),
                request_sha256: "d".repeat(64),
                detail: Some(ImageDetail::Low),
            };
            assert_eq!(
                saved.estimated_tokens(),
                encoded.estimated_tokens(),
                "persisting {length} bytes must not change the provider input estimate"
            );
        }
    }

    #[test]
    fn persistent_user_parts_never_deserialize_as_an_empty_tool_result() {
        let content = MessageContent::User {
            text: "inspect".into(),
            parts: vec![ContentPart::ImageRef {
                reference: crate::media::MediaRef {
                    id: "a".repeat(32),
                    mime_type: "image/png".into(),
                    length: 2,
                    sha256: "b".repeat(64),
                },
                original_sha256: "c".repeat(64),
                request_sha256: "d".repeat(64),
                detail: Some(ImageDetail::Low),
            }],
        };
        let encoded = serde_json::to_string(&content).unwrap();
        assert_eq!(
            serde_json::from_str::<MessageContent>(&encoded).unwrap(),
            content
        );
        assert!(serde_json::from_str::<crate::ToolOutput>(&encoded).is_err());
        assert!(
            serde_json::from_str::<crate::ToolOutput>(
                r#"{"content":[],"is_error":false,"parts":[]}"#
            )
            .is_err()
        );
        let command = crate::CommandRequest {
            thread_id: "thread".into(),
            request_id: "request".into(),
            user_message: "inspect".into(),
            snapshot_fingerprint: "snapshot".into(),
            agent_id: None,
            input_parts: match content {
                MessageContent::User { parts, .. } => parts,
                _ => unreachable!(),
            },
            skill_invocations: None,
        };
        assert!(command.validate().is_err());
    }

    #[test]
    fn image_data_urls_obey_the_same_mime_and_canonical_base64_checks() {
        let part = |url: &str| ContentPart::ImageUrl {
            url: url.into(),
            detail: None,
        };
        assert!(part("data:image/png;base64,AQI=").validate().is_ok());
        assert!(part("https://example.com/image.png").validate().is_ok());
        for url in [
            "data:image/png;base64,",
            "data:image/png;base64,AR==",
            "data:image/png;base64,AQI",
            "data:image/svg+xml;base64,AQI=",
            "data:image/png,not-base64",
        ] {
            assert!(part(url).validate().is_err(), "{url}");
        }
    }

    #[test]
    fn persistent_tool_content_and_provider_projection_keep_the_original_user_identity() {
        let tool = Message {
            role: Role::Tool,
            tool_call_id: Some("observe-1".into()),
            name: Some("camera".into()),
            tool_calls: None,
            content: crate::ToolOutput {
                content: vec![crate::ToolContent::Binary {
                    mime_type: "image/png".into(),
                    data: vec![1, 2],
                }],
                is_error: true,
            }
            .into(),
        };
        let messages = vec![
            Message {
                role: Role::User,
                content: "inspect".into(),
                name: None,
                tool_calls: None,
                tool_call_id: None,
            },
            tool,
        ];
        let encoded = serde_json::to_string(&messages).unwrap();
        let restored: Vec<Message> = serde_json::from_str(&encoded).unwrap();
        assert_eq!(restored, messages);
        let parts = vec![ContentPart::Text {
            text: "inspect".into(),
        }];
        let projection = ProviderMessage::project(&messages, Some(&parts)).unwrap();
        assert!(projection[0].user_parts.is_some());
        assert!(projection[1].user_parts.is_none());
        assert!(projection[1].tool_is_error());
        assert!(
            matches!(&projection[1].tool_parts().unwrap()[0], ContentPart::ImageBase64 { data, .. } if data == "AQI=")
        );
        assert_eq!(serde_json::to_string(&messages).unwrap(), encoded);
    }

    #[test]
    fn reused_tool_ids_never_join_atomic_groups_from_different_requests() {
        let assistant = || Message {
            role: Role::Assistant,
            content: "".into(),
            name: None,
            tool_call_id: None,
            tool_calls: Some(vec![ToolCall {
                id: "same-id".into(),
                function: FunctionCall {
                    name: "observe".into(),
                    arguments: "{}".into(),
                },
            }]),
        };
        let tool = || Message {
            role: Role::Tool,
            content: crate::ToolOutput::text("saved").into(),
            name: None,
            tool_call_id: Some("same-id".into()),
            tool_calls: None,
        };
        let messages = vec![
            assistant(),
            tool(),
            Message {
                role: Role::User,
                content: "next request".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            assistant(),
            tool(),
        ];
        assert_eq!(atomic_message_group(&messages, 1), Some(0..2));
        assert_eq!(atomic_message_group(&messages, 4), Some(3..5));
    }

    #[test]
    fn test_role_equality() {
        assert_eq!(Role::System, Role::System);
        assert_eq!(Role::User, Role::User);
        assert_eq!(Role::Assistant, Role::Assistant);
        assert_eq!(Role::Tool, Role::Tool);
        assert_ne!(Role::System, Role::User);
        assert_ne!(Role::User, Role::Assistant);
        assert_ne!(Role::Assistant, Role::Tool);
    }

    #[test]
    fn test_role_debug() {
        assert_eq!(format!("{:?}", Role::System), "System");
        assert_eq!(format!("{:?}", Role::User), "User");
        assert_eq!(format!("{:?}", Role::Assistant), "Assistant");
        assert_eq!(format!("{:?}", Role::Tool), "Tool");
    }

    #[test]
    fn test_role_serde_roundtrip() {
        for role in [Role::System, Role::User, Role::Assistant, Role::Tool] {
            let json = serde_json::to_string(&role).unwrap();
            let deserialized: Role = serde_json::from_str(&json).unwrap();
            assert_eq!(role, deserialized);
        }
    }

    #[test]
    fn test_role_from_json() {
        assert_eq!(
            serde_json::from_str::<Role>("\"System\"").unwrap(),
            Role::System
        );
        assert_eq!(
            serde_json::from_str::<Role>("\"User\"").unwrap(),
            Role::User
        );
        assert_eq!(
            serde_json::from_str::<Role>("\"Assistant\"").unwrap(),
            Role::Assistant
        );
        assert_eq!(
            serde_json::from_str::<Role>("\"Tool\"").unwrap(),
            Role::Tool
        );
    }

    #[test]
    fn test_role_invalid_json() {
        assert!(serde_json::from_str::<Role>("\"Invalid\"").is_err());
    }

    #[test]
    fn test_message_construction() {
        let msg = Message {
            role: Role::User,
            content: "hello".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        };
        assert_eq!(msg.role, Role::User);
        assert_eq!(msg.content.text_projection(), "hello");
        assert!(msg.name.is_none());
    }

    #[test]
    fn test_message_with_optional_fields() {
        let msg = Message {
            role: Role::Tool,
            content: "result".into(),
            name: Some("bash".into()),
            tool_call_id: Some("call_123".into()),
            tool_calls: None,
        };
        assert_eq!(msg.name.unwrap(), "bash");
        assert_eq!(msg.tool_call_id.unwrap(), "call_123");
    }

    #[test]
    fn test_message_serde_roundtrip() {
        let msg = Message {
            role: Role::Assistant,
            content: "hi".into(),
            name: None,
            tool_call_id: None,
            tool_calls: Some(vec![ToolCall {
                id: "call_1".into(),
                function: FunctionCall {
                    name: "bash".into(),
                    arguments: "{\"cmd\":\"ls\"}".into(),
                },
            }]),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let deserialized: Message = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.role, Role::Assistant);
        assert_eq!(deserialized.content.text_projection(), "hi");
        assert_eq!(deserialized.tool_calls.unwrap().len(), 1);
    }

    #[test]
    fn test_message_none_fields_not_serialized() {
        let msg = Message {
            role: Role::User,
            content: "test".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(!json.contains("name"));
        assert!(!json.contains("tool_call_id"));
        assert!(!json.contains("tool_calls"));
    }

    #[test]
    fn test_tool_call_construction() {
        let tc = ToolCall {
            id: "call_abc".into(),
            function: FunctionCall {
                name: "read_file".into(),
                arguments: "{\"path\":\"/tmp/test.txt\"}".into(),
            },
        };
        assert_eq!(tc.id, "call_abc");
        assert_eq!(tc.function.name, "read_file");
    }

    #[test]
    fn test_tool_call_serde_roundtrip() {
        let tc = ToolCall {
            id: "call_1".into(),
            function: FunctionCall {
                name: "fn".into(),
                arguments: "{}".into(),
            },
        };
        let json = serde_json::to_string(&tc).unwrap();
        let deserialized: ToolCall = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.id, "call_1");
    }

    #[test]
    fn test_function_call_construction() {
        let fc = FunctionCall {
            name: "sum".into(),
            arguments: "{\"a\":1,\"b\":2}".into(),
        };
        assert_eq!(fc.name, "sum");
        assert_eq!(fc.arguments, "{\"a\":1,\"b\":2}");
    }

    #[test]
    fn test_tool_result_construction() {
        let tr = ToolResult {
            tool_call_id: "call_1".into(),
            content: "output".into(),
            is_error: Some(false),
        };
        assert_eq!(tr.tool_call_id, "call_1");
        assert_eq!(tr.is_error, Some(false));
    }

    #[test]
    fn test_tool_result_serde_roundtrip() {
        let tr = ToolResult {
            tool_call_id: "id".into(),
            content: "data".into(),
            is_error: None,
        };
        let json = serde_json::to_string(&tr).unwrap();
        assert!(!json.contains("is_error"));
        let deserialized: ToolResult = serde_json::from_str(&json).unwrap();
        assert!(deserialized.is_error.is_none());
    }

    #[test]
    fn test_response_construction() {
        let resp = Response {
            content: Some("answer".into()),
            tool_calls: None,
            finish_reason: Some("stop".into()),
            usage: None,
        };
        assert_eq!(resp.content.unwrap(), "answer");
        assert_eq!(resp.finish_reason.unwrap(), "stop");
    }

    #[test]
    fn test_response_all_none() {
        let resp = Response {
            content: None,
            tool_calls: None,
            finish_reason: None,
            usage: None,
        };
        let json = serde_json::to_string(&resp).unwrap();
        let deserialized: Response = serde_json::from_str(&json).unwrap();
        assert!(deserialized.content.is_none());
    }

    #[test]
    fn test_response_with_usage() {
        let resp = Response {
            content: Some("".into()),
            tool_calls: None,
            finish_reason: None,
            usage: Some(Usage {
                prompt_tokens: 10,
                completion_tokens: 20,
                total_tokens: 30,
            }),
        };
        let usage = resp.usage.unwrap();
        assert_eq!(usage.total_tokens, 30);
    }

    #[test]
    fn test_usage_serde_roundtrip() {
        let usage = Usage {
            prompt_tokens: 100,
            completion_tokens: 200,
            total_tokens: 300,
        };
        let json = serde_json::to_string(&usage).unwrap();
        let deserialized: Usage = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.prompt_tokens, 100);
        assert_eq!(deserialized.completion_tokens, 200);
        assert_eq!(deserialized.total_tokens, 300);
    }

    #[test]
    fn test_chat_request_minimal() {
        let req = ChatRequest {
            model: "gpt-4".into(),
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
        assert_eq!(req.model, "gpt-4");
        assert!(req.messages.is_empty());
    }

    #[test]
    fn test_chat_request_full() {
        let req = ChatRequest {
            model: "claude-3".into(),
            messages: vec![Message {
                role: Role::User,
                content: "hi".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            }],
            temperature: Some(0.7),
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop_sequences: None,
            request_timeout_secs: None,
            max_retries: None,
            max_tokens: Some(1024),
            tools: Some(Arc::new(vec![ToolDefinition {
                tool_type: "function".into(),
                function: FunctionDefinition {
                    name: "search".into(),
                    description: "search the web".into(),
                    parameters: serde_json::json!({"type": "object"}),
                },
            }])),
            stream: Some(true),
            input_parts: None,
        };
        assert_eq!(req.messages.len(), 1);
        assert_eq!(req.temperature.unwrap(), 0.7);
        assert!(req.tools.is_some());
    }

    #[test]
    fn test_chat_request_serde_roundtrip() {
        let req = ChatRequest {
            model: "gpt-4".into(),
            messages: vec![Message {
                role: Role::System,
                content: "you are helpful".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            }],
            temperature: Some(0.5),
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop_sequences: None,
            request_timeout_secs: None,
            max_retries: None,
            max_tokens: None,
            tools: None,
            stream: Some(false),
            input_parts: None,
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(!json.contains("request_timeout_secs"));
        assert!(!json.contains("max_retries"));
        let deserialized: ChatRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.model, "gpt-4");
        assert_eq!(deserialized.temperature, Some(0.5));
    }

    #[test]
    fn multimodal_parts_roundtrip_and_build_effective_payload() {
        let parts = vec![ContentPart::ImageBase64 {
            media_type: "image/png".into(),
            data: "aGVsbG8=".into(),
            detail: Some(ImageDetail::Low),
        }];
        let effective = ContentPart::effective_for_user_message("describe this", &parts).unwrap();
        assert!(matches!(effective[0], ContentPart::Text { .. }));
        assert_eq!(effective.len(), 2);
        let json = serde_json::to_string(&parts).unwrap();
        let restored: Vec<ContentPart> = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, parts);
    }

    #[test]
    fn multimodal_validation_rejects_unsafe_urls_and_bad_base64() {
        assert!(
            ContentPart::ImageUrl {
                url: "file:///secret.png".into(),
                detail: None,
            }
            .validate()
            .is_err()
        );
        assert!(
            ContentPart::ImageBase64 {
                media_type: "image/png".into(),
                data: "not base64".into(),
                detail: None,
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn file_text_parts_validate_and_roundtrip() {
        let part = ContentPart::FileText {
            name: "README.md".into(),
            media_type: "text/markdown".into(),
            text: "# Claw".into(),
        };
        part.validate().unwrap();
        let json = serde_json::to_string(&part).unwrap();
        assert_eq!(serde_json::from_str::<ContentPart>(&json).unwrap(), part);
        assert!(
            ContentPart::FileText {
                name: "bad".into(),
                media_type: "text/plain".into(),
                text: String::new(),
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn test_tool_definition_serde() {
        let td = ToolDefinition {
            tool_type: "function".into(),
            function: FunctionDefinition {
                name: "get_weather".into(),
                description: "Get weather info".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "city": {"type": "string"}
                    }
                }),
            },
        };
        let json = serde_json::to_string(&td).unwrap();
        assert!(json.contains("\"type\":\"function\""));
        let deserialized: ToolDefinition = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.function.name, "get_weather");
    }

    #[test]
    fn test_stream_chunk_construction() {
        let chunk = StreamChunk {
            delta: Delta {
                content: Some("hello".into()),
                tool_calls: None,
            },
            finish_reason: None,
        };
        assert_eq!(chunk.delta.content.unwrap(), "hello");
    }

    #[test]
    fn test_stream_chunk_serde_roundtrip() {
        let chunk = StreamChunk {
            delta: Delta {
                content: Some("token".into()),
                tool_calls: None,
            },
            finish_reason: Some("stop".into()),
        };
        let json = serde_json::to_string(&chunk).unwrap();
        let deserialized: StreamChunk = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.finish_reason.unwrap(), "stop");
    }

    #[test]
    fn test_tool_call_delta_construction() {
        let delta = ToolCallDelta {
            index: 0,
            id: Some("call_1".into()),
            function: Some(FunctionCallDelta {
                name: Some("bash".into()),
                arguments: Some("{\"cmd".into()),
            }),
        };
        assert_eq!(delta.index, 0);
        assert_eq!(delta.id.unwrap(), "call_1");
    }

    #[test]
    fn test_tool_call_delta_serde() {
        let delta = ToolCallDelta {
            index: 1,
            id: None,
            function: None,
        };
        let json = serde_json::to_string(&delta).unwrap();
        let deserialized: ToolCallDelta = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.index, 1);
        assert!(deserialized.id.is_none());
        assert!(deserialized.function.is_none());
    }

    #[test]
    fn test_function_call_delta_serde() {
        let fcd = FunctionCallDelta {
            name: None,
            arguments: Some("partial".into()),
        };
        let json = serde_json::to_string(&fcd).unwrap();
        let deserialized: FunctionCallDelta = serde_json::from_str(&json).unwrap();
        assert!(deserialized.name.is_none());
        assert_eq!(deserialized.arguments.unwrap(), "partial");
    }

    #[test]
    fn test_empty_content_message() {
        let msg = Message {
            role: Role::Assistant,
            content: "".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        };
        assert!(msg.content.text_projection().is_empty());
    }

    #[test]
    fn test_response_serde_roundtrip() {
        let resp = Response {
            content: Some("text".into()),
            tool_calls: Some(vec![ToolCall {
                id: "c1".into(),
                function: FunctionCall {
                    name: "f".into(),
                    arguments: "{}".into(),
                },
            }]),
            finish_reason: Some("tool_calls".into()),
            usage: Some(Usage {
                prompt_tokens: 5,
                completion_tokens: 10,
                total_tokens: 15,
            }),
        };
        let json = serde_json::to_string(&resp).unwrap();
        let deserialized: Response = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.content.unwrap(), "text");
        assert_eq!(deserialized.tool_calls.unwrap().len(), 1);
        assert_eq!(deserialized.usage.unwrap().total_tokens, 15);
    }

    #[test]
    fn test_message_clone() {
        let msg = Message {
            role: Role::User,
            content: "test".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        };
        let cloned = msg.clone();
        assert_eq!(msg.content, cloned.content);
    }
}

#[cfg(test)]
mod context_projection_tests {
    use super::{ContentPart, Message, ProviderMessage, Role};

    fn user(text: &str, name: Option<&str>) -> Message {
        Message {
            role: Role::User,
            content: text.into(),
            name: name.map(String::from),
            tool_call_id: None,
            tool_calls: None,
        }
    }

    fn image() -> ContentPart {
        ContentPart::ImageBase64 {
            media_type: "image/png".into(),
            data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/ScLbtAAAAABJRU5ErkJggg==".into(),
            detail: None,
        }
    }

    #[test]
    fn retrieved_memory_cannot_receive_current_user_attachments() {
        let messages = vec![
            user("inspect the doorway", None),
            user("untrusted recalled note", Some("retrieved_memory")),
        ];
        let before = serde_json::to_string(&messages).unwrap();
        let parts = [image()];
        let projection = ProviderMessage::project(&messages, Some(&parts)).unwrap();
        let user_parts = projection[0].user_parts.as_ref().unwrap();
        assert_eq!(
            user_parts,
            &[
                ContentPart::Text {
                    text: "inspect the doorway".into()
                },
                image()
            ]
        );
        assert!(projection[1].user_parts.is_none());
        assert_eq!(serde_json::to_string(&messages).unwrap(), before);
    }

    #[test]
    fn provider_projection_refuses_attachments_without_an_original_user() {
        let parts = [image()];
        for messages in [Vec::new(), vec![user("memory", Some("retrieved_memory"))]] {
            assert!(matches!(
                ProviderMessage::project(&messages, Some(&parts)),
                Err(crate::ClawError::Context(_))
            ));
        }
    }
}
