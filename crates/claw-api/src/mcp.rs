//! MCP (Model Context Protocol) core abstractions.
//!
//! Defines the transport trait and shared data types for MCP communication.
//! Concrete implementations (HTTP, stdio) live in downstream crates.

use crate::error::ClawError;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Observable lifecycle state of an MCP transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTransportHealth {
    Disconnected,
    Ready,
    Degraded,
    Closed,
}

/// Transport trait for MCP communication.
///
/// Implementations handle the wire protocol (HTTP, stdio, etc.)
/// while consumers interact only with this abstraction.
#[async_trait]
pub trait McpTransport: Send + Sync {
    /// Open the underlying connection. Implementations that are connectionless
    /// may keep the default no-op behaviour.
    async fn open(&self) -> Result<(), ClawError> {
        Ok(())
    }

    /// Send a request and receive a response.
    async fn send_request(&self, request: Value) -> Result<Value, ClawError>;

    /// Send a JSON-RPC notification without expecting a response.
    async fn notify(&self, _notification: Value) -> Result<(), ClawError> {
        Ok(())
    }

    /// Request cancellation for an in-flight JSON-RPC request.
    async fn cancel(&self, _request_id: u64) -> Result<(), ClawError> {
        Ok(())
    }

    /// Close the underlying connection and release its resources.
    async fn close(&self) -> Result<(), ClawError> {
        Ok(())
    }

    /// Return the transport's current health without performing I/O.
    fn health(&self) -> McpTransportHealth {
        McpTransportHealth::Ready
    }
}

/// MCP tool definition from server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpTool {
    /// Tool name
    pub name: String,
    /// Tool description
    #[serde(default)]
    pub description: String,
    /// Input schema
    #[serde(default, rename = "inputSchema", alias = "input_schema")]
    pub input_schema: Value,
}

/// MCP tool call result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpToolResult {
    /// Result content
    pub content: Vec<McpContent>,
    /// Whether the tool call was an error
    #[serde(default, rename = "isError")]
    pub is_error: bool,
    /// Structured MCP output complements the ordered content blocks.
    #[serde(
        default,
        rename = "structuredContent",
        skip_serializing_if = "Option::is_none"
    )]
    pub structured_content: Option<Value>,
}

/// MCP content item.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpContent {
    /// Content type (text, image, etc.)
    #[serde(rename = "type")]
    pub content_type: String,
    /// Text content
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Encoded image bytes supplied by the MCP server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    /// MCP uses camel case for media MIME types.
    #[serde(
        default,
        rename = "mimeType",
        alias = "mime_type",
        skip_serializing_if = "Option::is_none"
    )]
    pub mime_type: Option<String>,
}

impl McpToolResult {
    /// Preserve ordered tool blocks and their error state; unsupported or oversized content fails explicitly.
    pub fn into_tool_output(self, max_bytes: usize) -> Result<crate::ToolOutput, ClawError> {
        if self.content.is_empty() && self.structured_content.is_none() {
            return Err(ClawError::Serialization(
                "MCP tool returned empty content".into(),
            ));
        }
        let mut content = Vec::new();
        let mut used = 0_usize;
        for item in self.content {
            let block = match item.content_type.as_str() {
                "text" => crate::ToolContent::Text {
                    text: item.text.ok_or_else(|| {
                        ClawError::Serialization("MCP text block has no text".into())
                    })?,
                },
                "image" => {
                    let mime = item.mime_type.ok_or_else(|| {
                        ClawError::Serialization("MCP image block has no mimeType".into())
                    })?;
                    let data = item.data.ok_or_else(|| {
                        ClawError::Serialization("MCP image block has no data".into())
                    })?;
                    crate::ToolContent::Binary {
                        data: crate::media::decode_image_base64(
                            &mime,
                            &data,
                            max_bytes.saturating_sub(used),
                        )?,
                        mime_type: mime,
                    }
                }
                kind => {
                    return Err(ClawError::Serialization(format!(
                        "unsupported MCP content type '{kind}'"
                    )));
                }
            };
            let bytes = match &block {
                crate::ToolContent::Text { text } => text.len(),
                crate::ToolContent::Binary { data, mime_type } => {
                    data.len().saturating_add(mime_type.len())
                }
                crate::ToolContent::Json { value } => {
                    crate::budget::serialized_json_size(value, max_bytes)?
                }
                crate::ToolContent::Media { .. } => {
                    return Err(ClawError::Serialization(
                        "MCP cannot issue a trusted media reference".into(),
                    ));
                }
            };
            used = used
                .checked_add(bytes)
                .filter(|bytes| *bytes <= max_bytes)
                .ok_or_else(|| {
                    ClawError::ResourceLimit(
                        "aggregate MCP tool content exceeds its byte limit".into(),
                    )
                })?;
            content.push(block);
        }
        if let Some(value) = self.structured_content {
            crate::budget::serialized_json_size(&value, max_bytes.saturating_sub(used))?;
            content.push(crate::ToolContent::Json { value });
        }
        Ok(crate::ToolOutput {
            content,
            is_error: self.is_error,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn native_mcp_schema_and_ordered_multimedia_preserve_errors() {
        let tool: McpTool = serde_json::from_value(json!({
            "name":"camera", "inputSchema":{"type":"object","required":["detail"]}
        }))
        .unwrap();
        assert_eq!(tool.input_schema["required"][0], "detail");
        assert!(
            serde_json::to_value(&tool)
                .unwrap()
                .get("inputSchema")
                .is_some()
        );
        let result: McpToolResult = serde_json::from_value(json!({
            "content":[{"type":"text","text":"before"},
                {"type":"image","mimeType":"image/png","data":"AQI="},
                {"type":"text","text":"after"}],
            "isError":true, "structuredContent":{"observed":false}
        }))
        .unwrap();
        let output = result.into_tool_output(256).unwrap();
        assert!(output.is_error);
        assert_eq!(
            output.content,
            vec![
                crate::ToolContent::Text {
                    text: "before".into()
                },
                crate::ToolContent::Binary {
                    mime_type: "image/png".into(),
                    data: vec![1, 2]
                },
                crate::ToolContent::Text {
                    text: "after".into()
                },
                crate::ToolContent::Json {
                    value: json!({"observed":false})
                },
            ]
        );
    }

    #[test]
    fn malformed_or_oversized_mcp_blocks_never_become_partial_success() {
        for content in [
            json!([]),
            json!([{"type":"unknown","text":"not text"}]),
            json!([{"type":"text"}]),
            json!([{"type":"image","data":"AQI="}]),
            json!([{"type":"image","mimeType":"text/html","data":"AQI="}]),
            json!([{"type":"image","mimeType":"image/png","data":"A=AA"}]),
            json!([{"type":"text","text":"first"},{"type":"text","text":"last"}]),
        ] {
            let result: McpToolResult = serde_json::from_value(json!({"content":content})).unwrap();
            assert!(result.into_tool_output(8).is_err());
        }
        let result: McpToolResult =
            serde_json::from_value(json!({"content":[],"structuredContent":{"value":"large"}}))
                .unwrap();
        assert!(result.into_tool_output(8).is_err());
    }

    #[test]
    fn test_mcp_tool_serialization() {
        let tool = McpTool {
            name: "read_file".into(),
            description: "Read a file".into(),
            input_schema: json!({"type": "object"}),
        };
        let json = serde_json::to_string(&tool).unwrap();
        assert!(json.contains("\"name\":\"read_file\""));
        let deserialized: McpTool = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.name, "read_file");
    }

    #[test]
    fn test_mcp_tool_result_serde() {
        let result = McpToolResult {
            content: vec![McpContent {
                content_type: "text".into(),
                text: Some("Hello".into()),
                data: None,
                mime_type: None,
            }],
            is_error: false,
            structured_content: None,
        };
        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("\"isError\":false"));
        let deserialized: McpToolResult = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.content[0].text.as_deref(), Some("Hello"));
    }

    #[test]
    fn test_mcp_content_no_text() {
        let content = McpContent {
            content_type: "image".into(),
            text: None,
            data: None,
            mime_type: None,
        };
        let json = serde_json::to_string(&content).unwrap();
        assert!(!json.contains("text"));
    }

    #[test]
    fn test_mcp_tool_default_description() {
        let tool: McpTool = serde_json::from_value(json!({
            "name": "test"
        }))
        .unwrap();
        assert!(tool.description.is_empty());
    }

    #[test]
    fn test_mcp_tool_result_default_is_error() {
        let result: McpToolResult = serde_json::from_value(json!({
            "content": []
        }))
        .unwrap();
        assert!(!result.is_error);
    }
}
