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
    #[serde(default)]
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
            }],
            is_error: false,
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
