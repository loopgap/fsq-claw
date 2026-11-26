//! MCP (Model Context Protocol) client implementation
//!
//! Provides MCP client for connecting to MCP servers and calling tools.
//! Uses JSON-RPC 2.0 protocol over HTTP.

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::Mutex;
use tracing::{debug, error, info};

use async_trait::async_trait;
#[allow(unused_imports)] // McpContent used in tests only
use claw_api::{
    ClawError, McpContent, McpTool, McpToolResult, McpTransport, McpTransportHealth, Tool,
    ToolOutput, ToolPolicyHint,
};
use claw_config::constants::{HTTP_CONNECT_TIMEOUT_SECS, HTTP_REQUEST_TIMEOUT_SECS};

const MAX_MCP_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_MCP_TOOLS: usize = 256;
const MAX_MCP_CATALOG_BYTES: usize = 2 * 1024 * 1024;

/// JSON-RPC 2.0 request
#[derive(Debug, Serialize)]
struct JsonRpcRequest {
    jsonrpc: String,
    id: u64,
    method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    params: Option<Value>,
}

/// JSON-RPC 2.0 response
#[derive(Debug, Deserialize)]
struct JsonRpcResponse {
    #[serde(rename = "jsonrpc")]
    _jsonrpc: String,
    #[serde(rename = "id")]
    _id: Option<u64>,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<JsonRpcError>,
}

/// JSON-RPC 2.0 error
#[derive(Debug, Deserialize)]
struct JsonRpcError {
    code: i64,
    message: String,
    #[serde(rename = "data")]
    _data: Option<Value>,
}

/// MCP client lifecycle. A client becomes usable only after initialize and
/// `notifications/initialized` have both completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpClientState {
    Disconnected,
    Initializing,
    Ready,
    Degraded,
    Closing,
    Closed,
}

/// HTTP transport for MCP
pub struct HttpTransport {
    url: String,
    client: std::result::Result<reqwest::Client, String>,
}

impl HttpTransport {
    /// Create a new HTTP transport
    #[must_use]
    pub fn new(url: &str) -> Self {
        Self {
            url: url.to_string(),
            client: build_http_client().map_err(|e| e.to_string()),
        }
    }

    /// Create a new HTTP transport and return initialization errors.
    ///
    /// # Errors
    ///
    /// Returns `ClawError` if the HTTP client cannot be constructed.
    pub fn try_new(url: &str) -> Result<Self, ClawError> {
        Ok(Self {
            url: url.to_string(),
            client: Ok(build_http_client()
                .map_err(|e| ClawError::Execution(format!("Failed to build HTTP client: {e}")))?),
        })
    }

    fn client(&self) -> Result<&reqwest::Client, ClawError> {
        self.client
            .as_ref()
            .map_err(|e| ClawError::Execution(format!("HTTP client is unavailable: {e}")))
    }
}

#[async_trait::async_trait]
impl McpTransport for HttpTransport {
    async fn send_request(&self, request: Value) -> Result<Value, ClawError> {
        let response = self
            .client()?
            .post(&self.url)
            .json(&request)
            .send()
            .await
            .map_err(|e| ClawError::Execution(format!("HTTP request failed: {e}")))?;
        if response
            .content_length()
            .is_some_and(|length| length > MAX_MCP_RESPONSE_BYTES as u64)
        {
            return Err(ClawError::ResourceLimit(format!(
                "MCP response exceeds {MAX_MCP_RESPONSE_BYTES} bytes"
            )));
        }
        let mut body = Vec::with_capacity(
            response
                .content_length()
                .and_then(|length| usize::try_from(length).ok())
                .unwrap_or(0)
                .min(MAX_MCP_RESPONSE_BYTES),
        );
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|error| {
                ClawError::Execution(format!("Failed to read response: {error}"))
            })?;
            if body.len().saturating_add(chunk.len()) > MAX_MCP_RESPONSE_BYTES {
                return Err(ClawError::ResourceLimit(format!(
                    "MCP response exceeds {MAX_MCP_RESPONSE_BYTES} bytes"
                )));
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body)
            .map_err(|e| ClawError::Execution(format!("Failed to parse response: {e}")))
    }
}

fn build_http_client() -> std::result::Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(HTTP_REQUEST_TIMEOUT_SECS))
        .connect_timeout(Duration::from_secs(HTTP_CONNECT_TIMEOUT_SECS))
        .build()
}

/// MCP client for connecting to MCP servers
pub struct McpClient {
    /// Server name/identifier
    name: String,
    /// Transport layer
    transport: Arc<Mutex<Option<Arc<dyn McpTransport>>>>,
    /// JSON-RPC request ID counter
    id_counter: AtomicU64,
    /// Whether the client is connected
    connected: std::sync::atomic::AtomicBool,
    /// Protocol lifecycle state, kept separate from the transport health so a
    /// server cannot be used before initialization completes.
    state: Arc<Mutex<McpClientState>>,
    /// Cached tools list
    tools: Arc<Mutex<Vec<McpTool>>>,
}

impl McpClient {
    /// Create a new MCP client
    #[must_use]
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            transport: Arc::new(Mutex::new(None)),
            id_counter: AtomicU64::new(1),
            connected: std::sync::atomic::AtomicBool::new(false),
            state: Arc::new(Mutex::new(McpClientState::Disconnected)),
            tools: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Connect to an MCP server via HTTP
    ///
    /// # Errors
    ///
    /// Returns `ClawError` if the connection or initialization handshake fails.
    pub async fn connect(&self, url: &str) -> Result<(), ClawError> {
        info!("Connecting to MCP server '{}' at {}", self.name, url);

        let transport: Arc<dyn McpTransport> = Arc::new(HttpTransport::try_new(url)?);
        self.install_transport(transport).await
    }

    /// Connect with a custom transport (for testing)
    ///
    /// # Errors
    ///
    /// Returns `ClawError` if the connection or initialization handshake fails.
    pub async fn connect_with_transport(
        &self,
        transport: Box<dyn McpTransport>,
    ) -> Result<(), ClawError> {
        info!(
            "Connecting to MCP server '{}' with custom transport",
            self.name
        );

        self.install_transport(Arc::from(transport)).await
    }

    /// List available tools from the server
    ///
    /// # Errors
    ///
    /// Returns `ClawError` if not connected or the server request fails.
    pub async fn list_tools(&self) -> Result<Vec<McpTool>, ClawError> {
        self.ensure_connected()?;

        debug!("Listing tools from MCP server '{}'", self.name);

        let result = self.send_request("tools/list", None).await?;
        let tools = parse_tools_list(result)?;

        // Cache the tools
        let mut cached = self.tools.lock().await;
        cached.clone_from(&tools);

        debug!("Found {} tools on MCP server '{}'", tools.len(), self.name);
        Ok(tools)
    }

    /// Call a tool on the server
    ///
    /// # Errors
    ///
    /// Returns `ClawError` if not connected, the request fails, or the result cannot be parsed.
    pub async fn call_tool(
        &self,
        name: &str,
        arguments: Value,
    ) -> Result<McpToolResult, ClawError> {
        self.ensure_connected()?;

        info!("Calling tool '{}' on MCP server '{}'", name, self.name);

        let params = serde_json::json!({
            "name": name,
            "arguments": arguments,
        });

        let result = self.send_request("tools/call", Some(params)).await?;
        claw_api::budget::serialized_json_size(&result, MAX_MCP_RESPONSE_BYTES)?;

        let tool_result: McpToolResult = serde_json::from_value(result)
            .map_err(|e| ClawError::Execution(format!("Failed to parse tool result: {e}")))?;

        if tool_result.is_error {
            error!("Tool '{}' returned an MCP error result", name);
        } else {
            debug!("Tool '{}' executed successfully", name);
        }

        Ok(tool_result)
    }

    /// Disconnect from the server
    ///
    /// # Errors
    ///
    /// Returns `ClawError` if the transport lock cannot be acquired.
    pub async fn disconnect(&self) -> Result<(), ClawError> {
        info!("Disconnecting from MCP server '{}'", self.name);
        *self.state.lock().await = McpClientState::Closing;
        let transport = self.transport.lock().await.take();
        if let Some(transport) = transport {
            transport.close().await?;
        }
        self.connected.store(false, Ordering::SeqCst);
        *self.state.lock().await = McpClientState::Closed;

        // Clear cached tools
        let mut tools = self.tools.lock().await;
        tools.clear();

        info!("Disconnected from MCP server '{}'", self.name);
        Ok(())
    }

    /// Check if the client is connected
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    /// Get the server name
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Return the protocol lifecycle state.
    pub async fn state(&self) -> McpClientState {
        *self.state.lock().await
    }

    /// Request cancellation of a request that was already sent to the server.
    pub async fn cancel_request(&self, request_id: u64) -> Result<(), ClawError> {
        let transport = self.transport().await?;
        transport.cancel(request_id).await
    }

    /// Invalidate the cached tool list after a `notifications/tools/list_changed` notification.
    pub async fn invalidate_tools(&self) {
        self.tools.lock().await.clear();
    }

    /// Get cached tools (if available)
    pub async fn cached_tools(&self) -> Vec<McpTool> {
        self.tools.lock().await.clone()
    }

    async fn install_transport(&self, transport: Arc<dyn McpTransport>) -> Result<(), ClawError> {
        if !matches!(
            self.state().await,
            McpClientState::Disconnected | McpClientState::Closed
        ) {
            return Err(ClawError::Execution(
                "MCP client is already connected or closing".to_string(),
            ));
        }

        *self.state.lock().await = McpClientState::Initializing;
        transport.open().await?;
        *self.transport.lock().await = Some(Arc::clone(&transport));

        let initialized = async {
            let response = self
                .send_request("initialize", Some(initialization_params()))
                .await?;
            validate_protocol_version(&response)?;
            self.send_notification("notifications/initialized", None)
                .await
        }
        .await;

        match initialized {
            Ok(()) => {
                self.connected.store(true, Ordering::SeqCst);
                *self.state.lock().await = McpClientState::Ready;
                info!("Connected to MCP server '{}'", self.name);
                Ok(())
            }
            Err(error) => {
                let _ = transport.close().await;
                *self.transport.lock().await = None;
                *self.state.lock().await = McpClientState::Degraded;
                Err(error)
            }
        }
    }

    async fn transport(&self) -> Result<Arc<dyn McpTransport>, ClawError> {
        let transport = self
            .transport
            .lock()
            .await
            .as_ref()
            .ok_or_else(|| ClawError::Execution("Not connected".to_string()))?
            .clone();
        if matches!(
            transport.health(),
            McpTransportHealth::Degraded | McpTransportHealth::Closed
        ) {
            *self.state.lock().await = McpClientState::Degraded;
            return Err(ClawError::Execution(
                "MCP transport is unhealthy".to_string(),
            ));
        }
        Ok(transport)
    }

    async fn send_notification(
        &self,
        method: &str,
        params: Option<Value>,
    ) -> Result<(), ClawError> {
        let notification = serde_json::json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        self.transport().await?.notify(notification).await
    }

    /// Send a JSON-RPC request to the server
    async fn send_request(&self, method: &str, params: Option<Value>) -> Result<Value, ClawError> {
        let id = self.id_counter.fetch_add(1, Ordering::SeqCst);

        let request = JsonRpcRequest {
            jsonrpc: "2.0".to_string(),
            id,
            method: method.to_string(),
            params,
        };

        let request_value = serde_json::to_value(&request)
            .map_err(|e| ClawError::Execution(format!("Failed to serialize request: {e}")))?;

        // Clone the transport Arc and release the lock before awaiting.
        // This prevents MutexGuard from being held across await points.
        let transport = self.transport().await?;
        let response_value = transport.send_request(request_value).await?;

        let response: JsonRpcResponse = serde_json::from_value(response_value)
            .map_err(|e| ClawError::Execution(format!("Failed to parse response: {e}")))?;

        if let Some(err) = response.error {
            return Err(ClawError::Execution(format!(
                "JSON-RPC error {}: {}",
                err.code, err.message
            )));
        }

        response
            .result
            .ok_or_else(|| ClawError::Execution("No result in response".to_string()))
    }

    /// Ensure the client is connected
    fn ensure_connected(&self) -> Result<(), ClawError> {
        if !self.is_connected() {
            return Err(ClawError::Execution(
                "Not connected to MCP server".to_string(),
            ));
        }
        Ok(())
    }
}

fn parse_tools_list(mut result: Value) -> Result<Vec<McpTool>, ClawError> {
    let tools_value = result
        .get_mut("tools")
        .map(Value::take)
        .unwrap_or_else(|| Value::Array(Vec::new()));
    let count = tools_value.as_array().map_or(0, Vec::len);
    if count > MAX_MCP_TOOLS {
        return Err(ClawError::ResourceLimit(format!(
            "MCP tool catalog contains {count} tools; limit is {MAX_MCP_TOOLS}"
        )));
    }
    let encoded_bytes = serde_json::to_vec(&tools_value)
        .map_err(|error| ClawError::Serialization(error.to_string()))?
        .len();
    if encoded_bytes > MAX_MCP_CATALOG_BYTES {
        return Err(ClawError::ResourceLimit(format!(
            "MCP tool catalog exceeds {MAX_MCP_CATALOG_BYTES} bytes"
        )));
    }
    serde_json::from_value(tools_value)
        .map_err(|error| ClawError::Execution(format!("Failed to parse tools list: {error}")))
}

/// Namespaced adapter that exposes one remote MCP tool through the normal
/// registry, policy, timeout, audit, and graph execution path.
pub struct McpToolAdapter {
    client: Arc<McpClient>,
    remote_name: String,
    name: String,
    description: String,
    parameters: Value,
}

impl McpToolAdapter {
    #[must_use]
    pub fn new(client: Arc<McpClient>, tool: McpTool) -> Self {
        let server = normalize_tool_component(client.name());
        let remote_name = tool.name;
        let name = format!("mcp__{server}__{}", normalize_tool_component(&remote_name));
        Self {
            client,
            remote_name,
            name,
            description: tool.description,
            parameters: tool.input_schema,
        }
    }
}

#[async_trait]
impl Tool for McpToolAdapter {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters(&self) -> Value {
        self.parameters.clone()
    }

    async fn execute(&self, arguments: Value) -> Result<String, ClawError> {
        Ok(self.execute_output(arguments).await?.text_projection())
    }

    async fn execute_output(&self, arguments: Value) -> Result<ToolOutput, ClawError> {
        let result = self.client.call_tool(&self.remote_name, arguments).await?;
        result.into_tool_output(self.limits().max_output_bytes)
    }

    fn category(&self) -> &str {
        "mcp"
    }

    fn policy_hint(&self) -> ToolPolicyHint {
        ToolPolicyHint::Fetch
    }

    fn required_capabilities(&self) -> Vec<&'static str> {
        vec!["network"]
    }
}

fn normalize_tool_component(component: &str) -> String {
    component
        .chars()
        .map(|character| match character {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '-' => character,
            _ => '_',
        })
        .collect()
}

fn initialization_params() -> Value {
    serde_json::json!({
        "protocolVersion": "2025-11-25",
        "capabilities": {},
        "clientInfo": {"name": "claw", "version": env!("CARGO_PKG_VERSION")},
    })
}

fn validate_protocol_version(response: &Value) -> Result<(), ClawError> {
    let Some(version) = response.get("protocolVersion") else {
        // Retain compatibility with existing transports while still rejecting
        // servers that explicitly negotiate an incompatible version.
        return Ok(());
    };
    if version.as_str() == Some("2025-11-25") {
        Ok(())
    } else {
        Err(ClawError::Execution(format!(
            "unsupported MCP protocol version: {}",
            version.as_str().unwrap_or("invalid")
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Mock transport for testing
    struct MockTransport {
        responses: Arc<Mutex<Vec<Value>>>,
    }

    impl MockTransport {
        fn new() -> Self {
            Self {
                responses: Arc::new(Mutex::new(Vec::new())),
            }
        }

        async fn push_response(&self, response: Value) {
            self.responses.lock().await.push(response);
        }
    }

    #[async_trait::async_trait]
    impl McpTransport for MockTransport {
        async fn send_request(&self, _request: Value) -> Result<Value, ClawError> {
            let mut responses = self.responses.lock().await;
            if responses.is_empty() {
                return Err(ClawError::Execution(
                    "No mock response available".to_string(),
                ));
            }
            Ok(responses.remove(0))
        }
    }

    fn make_jsonrpc_response(id: u64, result: Value) -> Value {
        let result = if result.get("protocolVersion").and_then(Value::as_str) == Some("1.0") {
            json!({"protocolVersion": "2025-11-25"})
        } else {
            result
        };
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result
        })
    }

    fn make_jsonrpc_error(id: u64, code: i64, message: &str) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": code,
                "message": message
            }
        })
    }

    #[test]
    fn test_mcp_client_new() {
        let client = McpClient::new("test-server");
        assert_eq!(client.name(), "test-server");
        assert!(!client.is_connected());
    }

    #[tokio::test]
    async fn test_mcp_client_connect() {
        let client = McpClient::new("test-server");
        let transport = MockTransport::new();

        // Push initialize response
        transport
            .push_response(make_jsonrpc_response(1, json!({"protocolVersion": "1.0"})))
            .await;

        let result = client.connect_with_transport(Box::new(transport)).await;
        assert!(result.is_ok());
        assert!(client.is_connected());
    }

    #[tokio::test]
    async fn test_mcp_client_rejects_incompatible_protocol_version() {
        let client = McpClient::new("test-server");
        let transport = MockTransport::new();
        transport
            .push_response(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": {"protocolVersion": "2024-01-01"}
            }))
            .await;

        assert!(
            client
                .connect_with_transport(Box::new(transport))
                .await
                .is_err()
        );
        assert_eq!(client.state().await, McpClientState::Degraded);
    }

    #[tokio::test]
    async fn test_mcp_client_list_tools() {
        let client = McpClient::new("test-server");
        let transport = MockTransport::new();

        // Push initialize response
        transport
            .push_response(make_jsonrpc_response(1, json!({"protocolVersion": "1.0"})))
            .await;

        // Push tools/list response
        transport
            .push_response(make_jsonrpc_response(
                2,
                json!({
                    "tools": [
                        {
                            "name": "read_file",
                            "description": "Read a file",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "path": {"type": "string"}
                                }
                            }
                        },
                        {
                            "name": "write_file",
                            "description": "Write a file",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "path": {"type": "string"},
                                    "content": {"type": "string"}
                                }
                            }
                        }
                    ]
                }),
            ))
            .await;

        client
            .connect_with_transport(Box::new(transport))
            .await
            .unwrap();

        let tools = client.list_tools().await.unwrap();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0].name, "read_file");
        assert_eq!(tools[0].description, "Read a file");
        assert_eq!(tools[1].name, "write_file");
        assert_eq!(tools[1].description, "Write a file");
    }

    #[test]
    fn oversized_mcp_tool_count_is_rejected_before_catalog_cache() {
        let tools = (0..=MAX_MCP_TOOLS)
            .map(|index| {
                json!({
                    "name": format!("tool-{index}"),
                    "description": "bounded",
                    "inputSchema": {"type": "object"}
                })
            })
            .collect::<Vec<_>>();

        let error = parse_tools_list(json!({"tools": tools})).unwrap_err();

        assert!(matches!(error, ClawError::ResourceLimit(_)));
        assert!(error.to_string().contains("limit is 256"));
    }

    #[test]
    fn oversized_mcp_tool_schema_is_rejected_before_catalog_cache() {
        let error = parse_tools_list(json!({
            "tools": [{
                "name": "oversized",
                "description": "bounded",
                "inputSchema": {
                    "type": "object",
                    "description": "x".repeat(MAX_MCP_CATALOG_BYTES)
                }
            }]
        }))
        .unwrap_err();

        assert!(matches!(error, ClawError::ResourceLimit(_)));
        assert!(error.to_string().contains("catalog exceeds"));
    }

    #[tokio::test]
    async fn test_mcp_client_call_tool() {
        let client = McpClient::new("test-server");
        let transport = MockTransport::new();

        // Push initialize response
        transport
            .push_response(make_jsonrpc_response(1, json!({"protocolVersion": "1.0"})))
            .await;

        // Push tools/call response
        transport
            .push_response(make_jsonrpc_response(
                2,
                json!({
                    "content": [
                        {
                            "type": "text",
                            "text": "Hello, world!"
                        }
                    ],
                    "isError": false
                }),
            ))
            .await;

        client
            .connect_with_transport(Box::new(transport))
            .await
            .unwrap();

        let result = client
            .call_tool("greet", json!({"name": "world"}))
            .await
            .unwrap();

        assert!(!result.is_error);
        assert_eq!(result.content.len(), 1);
        assert_eq!(result.content[0].content_type, "text");
        assert_eq!(result.content[0].text.as_deref(), Some("Hello, world!"));
    }

    #[tokio::test]
    async fn test_mcp_client_call_tool_error() {
        let client = McpClient::new("test-server");
        let transport = MockTransport::new();

        // Push initialize response
        transport
            .push_response(make_jsonrpc_response(1, json!({"protocolVersion": "1.0"})))
            .await;

        // Push tools/call error response
        transport
            .push_response(make_jsonrpc_response(
                2,
                json!({
                    "content": [
                        {
                            "type": "text",
                            "text": "File not found"
                        }
                    ],
                    "isError": true
                }),
            ))
            .await;

        client
            .connect_with_transport(Box::new(transport))
            .await
            .unwrap();

        let result = client
            .call_tool("read_file", json!({"path": "/nonexistent"}))
            .await
            .unwrap();

        assert!(result.is_error);
        assert_eq!(result.content[0].text.as_deref(), Some("File not found"));
    }

    #[tokio::test]
    async fn test_mcp_client_disconnect() {
        let client = McpClient::new("test-server");
        let transport = MockTransport::new();

        // Push initialize response
        transport
            .push_response(make_jsonrpc_response(1, json!({"protocolVersion": "1.0"})))
            .await;

        client
            .connect_with_transport(Box::new(transport))
            .await
            .unwrap();
        assert!(client.is_connected());

        client.disconnect().await.unwrap();
        assert!(!client.is_connected());
    }

    #[tokio::test]
    async fn test_mcp_client_not_connected() {
        let client = McpClient::new("test-server");

        let result = client.list_tools().await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Not connected"));

        let result = client.call_tool("test", json!({})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Not connected"));
    }

    #[tokio::test]
    async fn test_mcp_client_jsonrpc_error() {
        let client = McpClient::new("test-server");
        let transport = MockTransport::new();

        // Push initialize response
        transport
            .push_response(make_jsonrpc_response(1, json!({"protocolVersion": "1.0"})))
            .await;

        // Push error response for tools/list
        transport
            .push_response(make_jsonrpc_error(2, -32601, "Method not found"))
            .await;

        client
            .connect_with_transport(Box::new(transport))
            .await
            .unwrap();

        let result = client.list_tools().await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Method not found"));
    }

    #[tokio::test]
    async fn test_mcp_client_cached_tools() {
        let client = McpClient::new("test-server");
        let transport = MockTransport::new();

        // Push initialize response
        transport
            .push_response(make_jsonrpc_response(1, json!({"protocolVersion": "1.0"})))
            .await;

        // Push tools/list response
        transport
            .push_response(make_jsonrpc_response(
                2,
                json!({
                    "tools": [
                        {
                            "name": "test_tool",
                            "description": "A test tool",
                            "inputSchema": {"type": "object"}
                        }
                    ]
                }),
            ))
            .await;

        client
            .connect_with_transport(Box::new(transport))
            .await
            .unwrap();

        // List tools to populate cache
        let tools = client.list_tools().await.unwrap();
        assert_eq!(tools.len(), 1);

        // Check cached tools
        let cached = client.cached_tools().await;
        assert_eq!(cached.len(), 1);
        assert_eq!(cached[0].name, "test_tool");
    }

    #[tokio::test]
    async fn test_mcp_client_empty_tools_list() {
        let client = McpClient::new("test-server");
        let transport = MockTransport::new();

        // Push initialize response
        transport
            .push_response(make_jsonrpc_response(1, json!({"protocolVersion": "1.0"})))
            .await;

        // Push empty tools/list response
        transport
            .push_response(make_jsonrpc_response(2, json!({})))
            .await;

        client
            .connect_with_transport(Box::new(transport))
            .await
            .unwrap();

        let tools = client.list_tools().await.unwrap();
        assert_eq!(tools.len(), 0);
    }

    #[test]
    fn test_mcp_tool_serialization() {
        let tool = McpTool {
            name: "test".to_string(),
            description: "A test tool".to_string(),
            input_schema: json!({"type": "object"}),
        };

        let serialized = serde_json::to_string(&tool).unwrap();
        let deserialized: McpTool = serde_json::from_str(&serialized).unwrap();

        assert_eq!(deserialized.name, "test");
        assert_eq!(deserialized.description, "A test tool");
    }

    #[test]
    fn test_mcp_tool_result_serialization() {
        let result = McpToolResult {
            content: vec![McpContent {
                content_type: "text".to_string(),
                text: Some("Hello".to_string()),
                data: None,
                mime_type: None,
            }],
            is_error: false,
            structured_content: None,
        };

        let serialized = serde_json::to_string(&result).unwrap();
        let deserialized: McpToolResult = serde_json::from_str(&serialized).unwrap();

        assert_eq!(deserialized.content.len(), 1);
        assert_eq!(deserialized.content[0].content_type, "text");
        assert_eq!(deserialized.content[0].text.as_deref(), Some("Hello"));
        assert!(!deserialized.is_error);
    }

    #[test]
    fn mcp_adapter_uses_a_collision_safe_namespace() {
        let adapter = McpToolAdapter::new(
            Arc::new(McpClient::new("local server")),
            McpTool {
                name: "read/file".to_string(),
                description: "read a file".to_string(),
                input_schema: json!({"type": "object"}),
            },
        );
        assert_eq!(adapter.name(), "mcp__local_server__read_file");
        assert_eq!(adapter.category(), "mcp");
    }

    #[tokio::test]
    async fn test_mcp_client_multiple_calls() {
        let client = McpClient::new("test-server");
        let transport = MockTransport::new();

        // Push initialize response
        transport
            .push_response(make_jsonrpc_response(1, json!({"protocolVersion": "1.0"})))
            .await;

        // Push multiple tool call responses
        transport
            .push_response(make_jsonrpc_response(
                2,
                json!({
                    "content": [{"type": "text", "text": "Result 1"}],
                    "isError": false
                }),
            ))
            .await;

        transport
            .push_response(make_jsonrpc_response(
                3,
                json!({
                    "content": [{"type": "text", "text": "Result 2"}],
                    "isError": false
                }),
            ))
            .await;

        client
            .connect_with_transport(Box::new(transport))
            .await
            .unwrap();

        let result1 = client.call_tool("tool1", json!({})).await.unwrap();
        assert_eq!(result1.content[0].text.as_deref(), Some("Result 1"));

        let result2 = client.call_tool("tool2", json!({})).await.unwrap();
        assert_eq!(result2.content[0].text.as_deref(), Some("Result 2"));
    }

    #[tokio::test]
    async fn test_mcp_client_concurrent_requests_no_deadlock() {
        // Regression test: MutexGuard must not be held across await points.
        // 10 concurrent send_request calls should complete without deadlock.
        let client = Arc::new(McpClient::new("concurrent-test"));
        let transport = MockTransport::new();

        // Push initialize response
        transport
            .push_response(make_jsonrpc_response(1, json!({"protocolVersion": "1.0"})))
            .await;

        // Push 10 tool call responses (must be before connect_with_transport consumes transport)
        for i in 0..10u64 {
            transport
                .push_response(make_jsonrpc_response(
                    i + 2,
                    json!({
                        "content": [{"type": "text", "text": format!("Result {i}")}],
                        "isError": false
                    }),
                ))
                .await;
        }

        client
            .connect_with_transport(Box::new(transport))
            .await
            .unwrap();

        // Spawn 10 concurrent call_tool tasks using Arc<McpClient>
        let mut handles = Vec::new();
        for i in 0..10 {
            let client = Arc::clone(&client);
            let name = format!("tool_{i}");
            let handle =
                tokio::spawn(async move { client.call_tool(&name, json!({"index": i})).await });
            handles.push(handle);
        }

        // Wait for all with a timeout to detect deadlocks
        let results =
            tokio::time::timeout(Duration::from_secs(5), futures::future::join_all(handles)).await;

        assert!(results.is_ok(), "Concurrent requests deadlocked!");

        for (i, result) in results.unwrap().into_iter().enumerate() {
            let tool_result = result.unwrap().unwrap();
            assert!(!tool_result.is_error, "Request {i} returned error");
            assert_eq!(
                tool_result.content[0].text.as_deref(),
                Some(format!("Result {i}").as_str()),
                "Request {i} got wrong result"
            );
        }
    }

    // ── Edge-case tests ────────────────────────────────────────────────

    #[tokio::test]
    async fn test_mcp_client_connect_failure() {
        let client = McpClient::new("fail-server");
        let transport = MockTransport::new();
        // Push an error response for the initialize request
        transport
            .push_response(make_jsonrpc_error(1, -32000, "Connection refused"))
            .await;

        let result = client.connect_with_transport(Box::new(transport)).await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Connection refused")
        );
        // Client should not be marked as connected
        assert!(!client.is_connected());
    }

    #[tokio::test]
    async fn test_mcp_client_call_tool_after_disconnect() {
        let client = McpClient::new("disconnect-test");
        let transport = MockTransport::new();

        transport
            .push_response(make_jsonrpc_response(1, json!({"protocolVersion": "1.0"})))
            .await;

        client
            .connect_with_transport(Box::new(transport))
            .await
            .unwrap();
        assert!(client.is_connected());

        client.disconnect().await.unwrap();
        assert!(!client.is_connected());

        // Calling after disconnect should fail
        let result = client.call_tool("test", json!({})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Not connected"));
    }

    #[tokio::test]
    async fn test_mcp_client_list_tools_after_disconnect() {
        let client = McpClient::new("disconnect-list-test");
        let transport = MockTransport::new();

        transport
            .push_response(make_jsonrpc_response(1, json!({"protocolVersion": "1.0"})))
            .await;
        // Push a tools/list response for the first connect
        transport
            .push_response(make_jsonrpc_response(
                2,
                json!({"tools": [{"name": "t1", "description": "d1", "inputSchema": {}}]}),
            ))
            .await;

        client
            .connect_with_transport(Box::new(transport))
            .await
            .unwrap();

        // List tools to cache them
        let tools = client.list_tools().await.unwrap();
        assert_eq!(tools.len(), 1);

        // After disconnect, cached_tools should be empty
        client.disconnect().await.unwrap();
        let cached = client.cached_tools().await;
        assert!(cached.is_empty());
    }

    #[tokio::test]
    async fn test_mcp_client_call_tool_with_empty_arguments() {
        let client = McpClient::new("empty-args-test");
        let transport = MockTransport::new();

        transport
            .push_response(make_jsonrpc_response(1, json!({"protocolVersion": "1.0"})))
            .await;
        transport
            .push_response(make_jsonrpc_response(
                2,
                json!({
                    "content": [{"type": "text", "text": "ok"}],
                    "isError": false
                }),
            ))
            .await;

        client
            .connect_with_transport(Box::new(transport))
            .await
            .unwrap();

        let result = client.call_tool("noop", json!({})).await.unwrap();
        assert!(!result.is_error);
    }

    #[test]
    fn test_mcp_client_name_accessor() {
        let client = McpClient::new("my-server");
        assert_eq!(client.name(), "my-server");
    }

    #[tokio::test]
    async fn test_mcp_client_malformed_response() {
        let client = McpClient::new("malformed-test");
        let transport = MockTransport::new();

        transport
            .push_response(make_jsonrpc_response(1, json!({"protocolVersion": "1.0"})))
            .await;
        // Push a malformed tools/list response (not valid McpTool array)
        transport
            .push_response(make_jsonrpc_response(
                2,
                json!({
                    "tools": "not_an_array"
                }),
            ))
            .await;

        client
            .connect_with_transport(Box::new(transport))
            .await
            .unwrap();

        let result = client.list_tools().await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Failed to parse tools list")
        );
    }

    #[tokio::test]
    async fn mcp_adapter_retains_native_images_structured_content_and_errors() {
        let client = Arc::new(McpClient::new("camera-server"));
        let transport = MockTransport::new();
        transport
            .push_response(make_jsonrpc_response(1, json!({"protocolVersion":"1.0"})))
            .await;
        transport
            .push_response(make_jsonrpc_response(
                2,
                json!({
                    "content":[{"type":"text","text":"observation"},
                        {"type":"image","mimeType":"image/png","data":"AQI="}],
                    "isError":true, "structuredContent":{"fresh":false}
                }),
            ))
            .await;
        client
            .connect_with_transport(Box::new(transport))
            .await
            .unwrap();
        let adapter = McpToolAdapter::new(
            client.clone(),
            McpTool {
                name: "observe".into(),
                description: "bounded observation".into(),
                input_schema: json!({"type":"object"}),
            },
        );
        let output = adapter.execute_output(json!({})).await.unwrap();
        assert!(output.is_error);
        assert_eq!(
            output.content,
            vec![
                claw_api::ToolContent::Text {
                    text: "observation".into()
                },
                claw_api::ToolContent::Binary {
                    mime_type: "image/png".into(),
                    data: vec![1, 2]
                },
                claw_api::ToolContent::Json {
                    value: json!({"fresh":false})
                },
            ]
        );
        client.disconnect().await.unwrap();
    }

    #[tokio::test]
    async fn mcp_client_rejects_oversized_results_even_from_a_custom_transport() {
        let client = McpClient::new("bounded-server");
        let transport = MockTransport::new();
        transport
            .push_response(make_jsonrpc_response(1, json!({"protocolVersion":"1.0"})))
            .await;
        transport
            .push_response(make_jsonrpc_response(
                2,
                json!({
                    "content":[{"type":"text","text":"x".repeat(MAX_MCP_RESPONSE_BYTES)}]
                }),
            ))
            .await;
        client
            .connect_with_transport(Box::new(transport))
            .await
            .unwrap();
        assert!(matches!(
            client.call_tool("oversized", json!({})).await,
            Err(ClawError::ResourceLimit(_))
        ));
        client.disconnect().await.unwrap();
    }

    #[tokio::test]
    async fn test_mcp_client_tool_with_multiple_content_items() {
        let client = McpClient::new("multi-content-test");
        let transport = MockTransport::new();

        transport
            .push_response(make_jsonrpc_response(1, json!({"protocolVersion": "1.0"})))
            .await;
        transport
            .push_response(make_jsonrpc_response(
                2,
                json!({
                    "content": [
                        {"type": "text", "text": "part1"},
                        {"type": "text", "text": "part2"},
                        {"type": "image"}
                    ],
                    "isError": false
                }),
            ))
            .await;

        client
            .connect_with_transport(Box::new(transport))
            .await
            .unwrap();

        let result = client.call_tool("multi", json!({})).await.unwrap();
        assert_eq!(result.content.len(), 3);
        assert_eq!(result.content[0].text.as_deref(), Some("part1"));
        assert_eq!(result.content[1].text.as_deref(), Some("part2"));
        assert!(result.content[2].text.is_none());
    }
}
