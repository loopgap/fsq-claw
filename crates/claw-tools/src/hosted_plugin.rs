//! Broker-side adapter for a hosted native plugin.
//!
//! The adapter intentionally has no DLL loading or process spawning logic. A
//! platform host implements [`HostedPluginClient`] and is responsible for
//! establishing the restricted transport. The runtime still sees a normal
//! [`claw_api::Tool`], so policy, checkpoint, and audit decisions stay on the
//! existing execution path.

use async_trait::async_trait;
use claw_api::{
    ClawError, HostedPluginInvokeRequest, HostedPluginInvokeResponse, HostedPluginToolDescriptor,
    Result, Tool, ToolExecutionContext, ToolLimits, ToolOutput, ToolPolicyHint, ToolRisk,
    ToolSemantics,
};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

/// Transport implemented by the restricted plugin host process.
///
/// Implementations must authenticate the peer and enforce the package hash,
/// ABI, capability token, and OS resource boundary before invoking native
/// code. Returning an error is preferred to guessing or falling back in
/// process.
#[async_trait]
pub trait HostedPluginClient: Send + Sync {
    async fn invoke(
        &self,
        request: HostedPluginInvokeRequest,
    ) -> Result<HostedPluginInvokeResponse>;
}

/// Explicit fail-closed client used until a platform host is installed.
/// There is no synthetic success path for a package whose host is missing.
pub struct UnavailableHostedPluginClient {
    reason: String,
}

impl UnavailableHostedPluginClient {
    #[must_use]
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

#[async_trait]
impl HostedPluginClient for UnavailableHostedPluginClient {
    async fn invoke(
        &self,
        _request: HostedPluginInvokeRequest,
    ) -> Result<HostedPluginInvokeResponse> {
        Err(ClawError::NotFound(format!(
            "hosted plugin host unavailable: {}",
            self.reason
        )))
    }
}

/// A model-visible tool whose implementation lives in a separately hosted
/// plugin process.
pub struct HostedPluginTool {
    descriptor: HostedPluginToolDescriptor,
    plugin_id: String,
    capability_token: String,
    client: Arc<dyn HostedPluginClient>,
    limits: ToolLimits,
}

impl HostedPluginTool {
    /// Create a proxy from a manifest descriptor and an authenticated host
    /// client. Empty identity fields are rejected before registration.
    pub fn new(
        plugin_id: impl Into<String>,
        capability_token: impl Into<String>,
        descriptor: HostedPluginToolDescriptor,
        client: Arc<dyn HostedPluginClient>,
        limits: ToolLimits,
    ) -> Result<Self> {
        let plugin_id = plugin_id.into();
        let capability_token = capability_token.into();
        if plugin_id.is_empty() {
            return Err(ClawError::Config(
                "hosted plugin id must not be empty".to_string(),
            ));
        }
        if capability_token.is_empty() {
            return Err(ClawError::Auth(
                "hosted plugin capability token must not be empty".to_string(),
            ));
        }
        if descriptor.name.is_empty() {
            return Err(ClawError::Config(
                "hosted plugin tool name must not be empty".to_string(),
            ));
        }
        if limits.timeout_ms == 0 || limits.max_output_bytes == 0 || limits.max_concurrency == 0 {
            return Err(ClawError::ResourceLimit(
                "hosted plugin limits must be positive".to_string(),
            ));
        }
        Ok(Self {
            descriptor,
            plugin_id,
            capability_token,
            client,
            limits,
        })
    }

    /// Return the immutable descriptor used for provider registration.
    #[must_use]
    pub fn descriptor(&self) -> &HostedPluginToolDescriptor {
        &self.descriptor
    }

    async fn invoke_host(
        &self,
        arguments: Value,
        context: &ToolExecutionContext,
    ) -> Result<ToolOutput> {
        let request = HostedPluginInvokeRequest {
            protocol_version: claw_api::HOSTED_PLUGIN_PROTOCOL_VERSION,
            plugin_id: self.plugin_id.clone(),
            tool_name: self.descriptor.name.clone(),
            trace_id: context.trace_id.clone(),
            action_id: context.action_id.clone(),
            capability_token: self.capability_token.clone(),
            arguments,
        };
        if !request.is_supported() {
            return Err(ClawError::Auth(
                "hosted plugin invocation envelope is incomplete".to_string(),
            ));
        }

        let response = tokio::time::timeout(
            Duration::from_millis(self.limits.timeout_ms),
            self.client.invoke(request),
        )
        .await
        .map_err(|_| {
            ClawError::Timeout(format!(
                "hosted plugin '{}' timed out after {}ms",
                self.plugin_id, self.limits.timeout_ms
            ))
        })??;

        if !response.is_supported() {
            return Err(ClawError::Tool(
                "hosted plugin returned an unsupported protocol version".to_string(),
            ));
        }
        let output_bytes = serde_json::to_vec(&response.output)
            .map_err(|error| ClawError::Serialization(error.to_string()))?
            .len();
        if output_bytes > self.limits.max_output_bytes {
            return Err(ClawError::ResourceLimit(format!(
                "hosted plugin output is {output_bytes} bytes; limit is {}",
                self.limits.max_output_bytes
            )));
        }
        Ok(response.output)
    }
}

#[async_trait]
impl Tool for HostedPluginTool {
    fn name(&self) -> &str {
        &self.descriptor.name
    }

    fn description(&self) -> &str {
        &self.descriptor.description
    }

    fn parameters(&self) -> Value {
        self.descriptor.parameters.clone()
    }

    async fn execute(&self, _arguments: Value) -> Result<String> {
        Err(ClawError::Tool(
            "hosted plugin requires a trusted execution context".to_string(),
        ))
    }

    async fn execute_output_with_context(
        &self,
        arguments: Value,
        context: &ToolExecutionContext,
    ) -> Result<ToolOutput> {
        self.invoke_host(arguments, context).await
    }

    fn requires_confirmation(&self) -> bool {
        self.descriptor.requires_confirmation
    }

    fn classify(&self, _arguments: &Value) -> ToolRisk {
        self.descriptor.risk
    }

    fn limits(&self) -> ToolLimits {
        self.limits
    }

    fn category(&self) -> &str {
        &self.descriptor.category
    }

    fn policy_hint(&self) -> ToolPolicyHint {
        ToolPolicyHint::Default
    }

    fn required_capability_names(&self) -> Vec<String> {
        self.descriptor.required_capabilities.clone()
    }

    fn required_capability_names_for(&self, _arguments: &Value) -> Vec<String> {
        self.descriptor.required_capabilities.clone()
    }

    fn semantics(&self) -> ToolSemantics {
        self.descriptor.semantics
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claw_api::{HOSTED_PLUGIN_PROTOCOL_VERSION, ToolContent};
    use std::sync::Mutex;

    struct MockClient {
        response: HostedPluginInvokeResponse,
        delay: Duration,
        request: Mutex<Option<HostedPluginInvokeRequest>>,
    }

    #[async_trait]
    impl HostedPluginClient for MockClient {
        async fn invoke(
            &self,
            request: HostedPluginInvokeRequest,
        ) -> Result<HostedPluginInvokeResponse> {
            self.request
                .lock()
                .map_err(|_| ClawError::Internal("mock request lock poisoned".to_string()))?
                .replace(request);
            tokio::time::sleep(self.delay).await;
            Ok(self.response.clone())
        }
    }

    fn descriptor() -> HostedPluginToolDescriptor {
        HostedPluginToolDescriptor {
            name: "notes.search".to_string(),
            description: "Search notes".to_string(),
            parameters: serde_json::json!({"type": "object"}),
            category: "plugin".to_string(),
            requires_confirmation: false,
            required_capabilities: vec!["notes-read".to_string()],
            risk: ToolRisk::Low,
            semantics: ToolSemantics {
                read_only: true,
                idempotent: true,
                destructive: false,
                external_side_effect: false,
                safety_action: false,
            },
        }
    }

    fn limits() -> ToolLimits {
        ToolLimits {
            timeout_ms: 50,
            max_output_bytes: 256,
            max_concurrency: 1,
        }
    }

    fn response(output: ToolOutput) -> HostedPluginInvokeResponse {
        HostedPluginInvokeResponse {
            protocol_version: HOSTED_PLUGIN_PROTOCOL_VERSION,
            output,
        }
    }

    #[tokio::test]
    async fn forwards_authenticated_context_and_capabilities() {
        let client = Arc::new(MockClient {
            response: response(ToolOutput::text("ok")),
            delay: Duration::ZERO,
            request: Mutex::new(None),
        });
        let tool =
            HostedPluginTool::new("notes", "cap-token", descriptor(), client.clone(), limits())
                .expect("valid hosted tool");
        let output = tool
            .execute_output_with_context(
                serde_json::json!({"query": "rust"}),
                &ToolExecutionContext::new("trace-1", "action-1"),
            )
            .await
            .expect("host response");
        assert_eq!(output.text_projection(), "ok");
        assert_eq!(tool.required_capability_names(), vec!["notes-read"]);
        let request = client
            .request
            .lock()
            .expect("request lock")
            .clone()
            .expect("request captured");
        assert_eq!(request.plugin_id, "notes");
        assert_eq!(request.capability_token, "cap-token");
        assert_eq!(request.trace_id, "trace-1");
    }

    #[tokio::test]
    async fn rejects_protocol_mismatch_and_oversized_output() {
        let mut bad_response = response(ToolOutput::text("ok"));
        bad_response.protocol_version = HOSTED_PLUGIN_PROTOCOL_VERSION + 1;
        let client = Arc::new(MockClient {
            response: bad_response,
            delay: Duration::ZERO,
            request: Mutex::new(None),
        });
        let tool = HostedPluginTool::new("notes", "token", descriptor(), client, limits())
            .expect("valid hosted tool");
        let error = tool
            .execute_output_with_context(
                serde_json::json!({}),
                &ToolExecutionContext::new("trace", "action"),
            )
            .await
            .expect_err("mismatched protocol must fail");
        assert!(error.to_string().contains("unsupported protocol"));

        let client = Arc::new(MockClient {
            response: response(ToolOutput {
                content: vec![ToolContent::Text {
                    text: "x".repeat(1024),
                }],
                is_error: false,
            }),
            delay: Duration::ZERO,
            request: Mutex::new(None),
        });
        let tool = HostedPluginTool::new(
            "notes",
            "token",
            descriptor(),
            client,
            ToolLimits {
                max_output_bytes: 64,
                ..limits()
            },
        )
        .expect("valid hosted tool");
        let error = tool
            .execute_output_with_context(
                serde_json::json!({}),
                &ToolExecutionContext::new("trace", "action"),
            )
            .await
            .expect_err("oversized output must fail");
        assert!(matches!(error, ClawError::ResourceLimit(_)));
    }

    #[tokio::test]
    async fn times_out_without_fallback_execution() {
        let client = Arc::new(MockClient {
            response: response(ToolOutput::text("late")),
            delay: Duration::from_millis(100),
            request: Mutex::new(None),
        });
        let tool = HostedPluginTool::new(
            "notes",
            "token",
            descriptor(),
            client,
            ToolLimits {
                timeout_ms: 1,
                ..limits()
            },
        )
        .expect("valid hosted tool");
        let error = tool
            .execute_output_with_context(
                serde_json::json!({}),
                &ToolExecutionContext::new("trace", "action"),
            )
            .await
            .expect_err("timeout must fail closed");
        assert!(matches!(error, ClawError::Timeout(_)));
    }
}
