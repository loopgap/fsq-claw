use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use claw_api::host::{MODEL_BUDGET_HEADER_BYTES, MODEL_BUDGET_PREFIX, ModelBudget};
use claw_api::types::{Delta, FunctionCall, FunctionCallDelta, ToolCallDelta};
use claw_api::{
    ChatRequest, ClawError, Provider, ProviderCapabilities, ProviderRequestContext, Response, Role,
    StreamChunk, ToolCall,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::net::UnixStream;

use super::{FRAME_BYTES, IO_TIMEOUT, read_frame};

const HEALTH_TOOL: &str = "microduck_health";
pub(super) const HEALTH_COMMAND: &str = "microduck health";
const MODEL_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) fn selected(socket: Option<&Path>) -> Arc<dyn Provider> {
    Arc::new(HostProvider(socket.map(Path::to_path_buf)))
}

struct HostProvider(Option<PathBuf>);

#[async_trait::async_trait]
impl Provider for HostProvider {
    fn name(&self) -> &'static str {
        if self.0.is_some() {
            "gateway-socket"
        } else {
            "local-inspection"
        }
    }

    fn resource_identity(&self) -> String {
        let Some(path) = &self.0 else {
            return "provider:local-inspection".into();
        };
        let canonical = std::fs::canonicalize(path).or_else(|_| {
            let parent = path.parent().ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing socket parent")
            })?;
            let name = path.file_name().ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing socket name")
            })?;
            Ok::<_, std::io::Error>(std::fs::canonicalize(parent)?.join(name))
        });
        canonical.map_or_else(
            |_| "provider:gateway-socket:unverified".into(),
            |path| format!("provider:gateway-socket:{}", path.display()),
        )
    }

    fn resource_identity_for(&self, request: &ChatRequest) -> String {
        if self.0.is_none() || is_inspection_turn(request) {
            "provider:local-inspection".into()
        } else {
            self.resource_identity()
        }
    }

    fn capabilities(&self) -> ProviderCapabilities {
        let mut capabilities = ProviderCapabilities::text_only();
        capabilities.tools = true;
        capabilities.limitation_reasons.tools = None;
        if self.0.is_some() {
            capabilities.multimodal_input = true;
            capabilities.limitation_reasons.multimodal_input = None;
        }
        capabilities
    }

    fn supports_bounded_io(&self) -> bool {
        true
    }

    async fn is_available(&self) -> bool {
        self.warmup().await.is_ok()
    }

    async fn chat(&self, request: &ChatRequest) -> claw_api::Result<Response> {
        if is_inspection_turn(request) {
            return inspect(request);
        }
        match &self.0 {
            Some(socket) => {
                let timeout = model_timeout(request.request_timeout_secs)?;
                tokio::time::timeout(timeout, forward(socket, request, None))
                    .await
                    .map_err(|_| ClawError::Provider("model gateway timed out".into()))?
            }
            None => inspect(request),
        }
    }

    async fn chat_with_context(
        &self,
        request: &ChatRequest,
        context: &ProviderRequestContext,
    ) -> claw_api::Result<Response> {
        if is_inspection_turn(request) || self.0.is_none() {
            if std::time::Instant::now() >= context.deadline {
                return Err(ClawError::Provider("巡检请求已超过期限".into()));
            }
            let mut encoded_request = super::BoundedFrame::new(context.max_request_bytes);
            serde_json::to_writer(&mut encoded_request, request)
                .map_err(|_| ClawError::Provider("巡检请求超过字节上限或无法编码".into()))?;
            drop(encoded_request);
            if request.messages.last().is_some_and(|message| {
                message.role == Role::Tool
                    && claw_api::budget::serialized_json_size(
                        &message.content,
                        context.max_response_bytes,
                    )
                    .is_err()
            }) {
                return Err(ClawError::Provider("巡检结果超过字节上限".into()));
            }
            let response = inspect(request)?;
            let mut encoded_response = super::BoundedFrame::new(context.max_response_bytes);
            serde_json::to_writer(&mut encoded_response, &response)
                .map_err(|_| ClawError::Provider("巡检结果超过字节上限或无法编码".into()))?;
            return Ok(response);
        }
        let Some(socket) = &self.0 else {
            return Err(ClawError::Provider("模型 socket 不可用".into()));
        };
        let clock = claw_platform::resource::read_boot_clock().map_err(provider_error)?;
        let remaining = context
            .deadline
            .saturating_duration_since(std::time::Instant::now());
        let remaining_ms = u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX);
        if remaining_ms == 0 || context.max_request_bytes == 0 || context.max_response_bytes == 0 {
            return Err(ClawError::Provider("模型调用期限或字节额度不足".into()));
        }
        let deadline_uptime_ms = clock
            .uptime_ms
            .checked_add(remaining_ms)
            .ok_or_else(|| ClawError::Provider("模型调用期限无效".into()))?;
        let budget = ModelBudget {
            call_id: context.call_id.clone(),
            trace_id: context.trace_id.clone(),
            boot_id: clock.boot_id,
            deadline_uptime_ms,
            max_request_bytes: context.max_request_bytes.min(FRAME_BYTES),
            max_response_bytes: context.max_response_bytes.min(FRAME_BYTES),
        };
        tokio::time::timeout_at(
            tokio::time::Instant::from_std(context.deadline),
            forward(socket, request, Some(budget)),
        )
        .await
        .map_err(|_| ClawError::Provider("模型调用超时，后台工作可能仍在运行".into()))?
    }

    async fn stream_chat(
        &self,
        request: &ChatRequest,
    ) -> claw_api::Result<
        Box<dyn futures::Stream<Item = claw_api::Result<StreamChunk>> + Send + Unpin>,
    > {
        Ok(response_stream(self.chat(request).await?))
    }

    async fn stream_chat_with_context(
        &self,
        request: &ChatRequest,
        context: &ProviderRequestContext,
    ) -> claw_api::Result<
        Box<dyn futures::Stream<Item = claw_api::Result<StreamChunk>> + Send + Unpin>,
    > {
        Ok(response_stream(
            self.chat_with_context(request, context).await?,
        ))
    }

    async fn warmup(&self) -> claw_api::Result<()> {
        if let Some(socket) = &self.0 {
            tokio::time::timeout(IO_TIMEOUT, UnixStream::connect(socket))
                .await
                .map_err(|_| ClawError::Provider("model socket connection timed out".into()))?
                .map_err(provider_error)?;
        }
        Ok(())
    }

    async fn models(&self) -> claw_api::Result<Vec<String>> {
        Err(ClawError::Provider(
            "model discovery is unavailable on the headless provider".into(),
        ))
    }
}

fn is_inspection_turn(request: &ChatRequest) -> bool {
    if request.messages.iter().any(|message| matches!(&message.content, claw_api::MessageContent::User { parts, .. } if parts.iter().any(|part|matches!(part,claw_api::ContentPart::ImageUrl { .. } | claw_api::ContentPart::ImageBase64 { .. } | claw_api::ContentPart::ImageRef { .. })))) {
        return false;
    }
    if request.input_parts.as_ref().is_some_and(|parts| parts.iter().any(|part| matches!(part, claw_api::ContentPart::ImageUrl { .. } | claw_api::ContentPart::ImageBase64 { .. })))
        || request.messages.iter().any(|message| matches!(&message.content, claw_api::MessageContent::Tool(output) if output.content.iter().any(|content| matches!(content, claw_api::ToolContent::Binary { .. } | claw_api::ToolContent::Media { .. }))))
    {
        return false;
    }
    let Some((latest, earlier)) = request.messages.split_last() else {
        return false;
    };
    if latest.role == Role::User {
        return matches!(&latest.content, claw_api::MessageContent::Text(text) if text.trim() == HEALTH_COMMAND);
    }
    latest.role == Role::Tool
        && latest.tool_call_id.as_ref().is_some_and(|id| {
            earlier.iter().rev().any(|message| {
                message.role == Role::Assistant
                    && message.tool_calls.as_ref().is_some_and(|calls| {
                        calls
                            .iter()
                            .any(|call| &call.id == id && call.function.name == HEALTH_TOOL)
                    })
            })
        })
}

fn response_stream(
    response: Response,
) -> Box<dyn futures::Stream<Item = claw_api::Result<StreamChunk>> + Send + Unpin> {
    let calls = response.tool_calls.map(|calls| {
        calls
            .into_iter()
            .enumerate()
            .map(|(index, call)| ToolCallDelta {
                index: index as u32,
                id: Some(call.id),
                function: Some(FunctionCallDelta {
                    name: Some(call.function.name),
                    arguments: Some(call.function.arguments),
                }),
            })
            .collect()
    });
    let chunk = StreamChunk {
        delta: Delta {
            content: response.content,
            tool_calls: calls,
        },
        finish_reason: response.finish_reason,
    };
    Box::new(futures::stream::iter([Ok(chunk)]))
}

fn model_timeout(seconds: Option<u64>) -> claw_api::Result<Duration> {
    match seconds {
        Some(0) => Err(ClawError::Provider(
            "模型调用剩余时间不足一秒，未启动请求".into(),
        )),
        Some(seconds) => Ok(Duration::from_secs(seconds).min(MODEL_TIMEOUT)),
        None => Ok(MODEL_TIMEOUT),
    }
}

fn inspect(request: &ChatRequest) -> claw_api::Result<Response> {
    if !request
        .tools
        .as_ref()
        .is_some_and(|tools| tools.iter().any(|tool| tool.function.name == HEALTH_TOOL))
    {
        return Err(ClawError::Provider(
            "Microduck health is unavailable in this runtime snapshot".into(),
        ));
    }
    let Some((latest, earlier)) = request.messages.split_last() else {
        return Err(ClawError::Provider(
            "offline inspection has no conversation".into(),
        ));
    };
    if latest.role == Role::Tool
        && latest.tool_call_id.as_ref().is_some_and(|id| {
            earlier.iter().rev().any(|message| {
                message.role == Role::Assistant
                    && message.tool_calls.as_ref().is_some_and(|calls| {
                        calls
                            .iter()
                            .any(|call| &call.id == id && call.function.name == HEALTH_TOOL)
                    })
            })
        })
    {
        return Ok(Response {
            content: Some(latest.content.text_projection().into_owned()),
            tool_calls: None,
            finish_reason: Some("stop".into()),
            usage: None,
        });
    }
    if latest.role != Role::User || latest.name.is_some() {
        return Err(ClawError::Provider(
            "offline inspection has an unexpected tool turn".into(),
        ));
    }
    Ok(Response {
        content: None,
        tool_calls: Some(vec![ToolCall {
            id: uuid::Uuid::new_v4().simple().to_string(),
            function: FunctionCall {
                name: HEALTH_TOOL.into(),
                arguments: "{}".into(),
            },
        }]),
        finish_reason: Some("tool_calls".into()),
        usage: None,
    })
}

async fn forward(
    socket: &Path,
    request: &ChatRequest,
    budget: Option<ModelBudget>,
) -> claw_api::Result<Response> {
    use std::io::Write as _;
    use tokio::io::AsyncWriteExt as _;

    #[derive(Serialize)]
    struct ModelRequest<'a> {
        version: u8,
        body: &'a ChatRequest,
    }
    #[derive(Deserialize)]
    struct Reply {
        #[serde(rename = "type")]
        kind: String,
        data: Value,
    }
    let response_limit = budget.as_ref().map_or(FRAME_BYTES, |budget| {
        budget
            .max_response_bytes
            .saturating_add(128)
            .min(FRAME_BYTES)
    });
    let mut frame = super::BoundedFrame::new(
        budget
            .as_ref()
            .map_or(FRAME_BYTES, |budget| budget.max_request_bytes),
    );
    if budget.is_some() {
        serde_json::to_writer(&mut frame, request).map_err(provider_error)?;
    } else {
        serde_json::to_writer(
            &mut frame,
            &ModelRequest {
                version: 1,
                body: request,
            },
        )
        .map_err(provider_error)?;
        frame.write_all(b"\n").map_err(provider_error)?;
    }
    let mut stream = UnixStream::connect(socket).await.map_err(provider_error)?;
    if let Some(budget) = &budget {
        let mut header = super::BoundedFrame::new(MODEL_BUDGET_HEADER_BYTES);
        serde_json::to_writer(&mut header, budget).map_err(provider_error)?;
        let header_len = u32::try_from(header.0.len()).map_err(provider_error)?;
        let body_len = u32::try_from(frame.0.len()).map_err(provider_error)?;
        stream
            .write_all(MODEL_BUDGET_PREFIX)
            .await
            .map_err(provider_error)?;
        stream
            .write_all(&header_len.to_be_bytes())
            .await
            .map_err(provider_error)?;
        stream.write_all(&header.0).await.map_err(provider_error)?;
        stream
            .write_all(&body_len.to_be_bytes())
            .await
            .map_err(provider_error)?;
    }
    stream.write_all(&frame.0).await.map_err(provider_error)?;
    let bytes = read_frame(&mut stream, response_limit)
        .await
        .map_err(provider_error)?;
    let reply: Reply = serde_json::from_slice(&bytes).map_err(provider_error)?;
    if reply.kind != "result" {
        return Err(ClawError::Provider(
            reply
                .data
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("模型网关拒绝请求")
                .to_string(),
        ));
    }
    if let Some(budget) = &budget {
        let mut bounded = super::BoundedFrame::new(budget.max_response_bytes);
        serde_json::to_writer(&mut bounded, &reply.data)
            .map_err(|_| ClawError::Provider("模型结果超过字节上限或无法编码".into()))?;
    }
    serde_json::from_value(reply.data).map_err(provider_error)
}

fn provider_error(error: impl std::fmt::Display) -> ClawError {
    ClawError::Provider(format!("model gateway I/O: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multimodal_history_uses_selected_gateway_and_local_inspection_stays_text_only() {
        let local = HostProvider(None);
        let gateway = HostProvider(Some(std::env::temp_dir().join("model.sock")));
        assert!(!local.capabilities().multimodal_input);
        assert!(gateway.capabilities().multimodal_input);
        let mut request: ChatRequest = serde_json::from_value(serde_json::json!({
            "model":"vision", "messages":[{"role":"User","content":"microduck health"}],
        }))
        .unwrap();
        assert!(is_inspection_turn(&request));
        request.input_parts = Some(Arc::new(vec![claw_api::ContentPart::ImageBase64 {
            media_type: "image/png".into(),
            data: "AQI=".into(),
            detail: Some(claw_api::ImageDetail::Low),
        }]));
        assert!(!is_inspection_turn(&request));
        assert_eq!(
            gateway.resource_identity_for(&request),
            gateway.resource_identity()
        );
    }

    #[test]
    fn model_timeout_never_turns_zero_into_the_default() {
        assert!(model_timeout(Some(0)).is_err());
        assert_eq!(model_timeout(Some(1)).unwrap(), Duration::from_secs(1));
        assert_eq!(model_timeout(Some(31)).unwrap(), MODEL_TIMEOUT);
        assert_eq!(model_timeout(None).unwrap(), MODEL_TIMEOUT);
    }

    #[tokio::test]
    async fn local_inspection_obeys_the_context_limits_and_deadline() {
        let request: ChatRequest = serde_json::from_value(serde_json::json!({
            "model":"local",
            "messages":[{"role":"User","content":"microduck health"}],
            "tools":[{"type":"function","function":{"name":"microduck_health","description":"","parameters":{}}}]
        }))
        .unwrap();
        let provider = HostProvider(None);
        let online = HostProvider(Some(std::env::temp_dir().join("model.sock")));
        assert_eq!(
            online.resource_identity_for(&request),
            "provider:local-inspection"
        );
        let mut ordinary = request.clone();
        ordinary.messages[0].content = "ordinary request".into();
        assert_eq!(
            online.resource_identity_for(&ordinary),
            online.resource_identity()
        );
        assert_ne!(
            online.resource_identity_for(&ordinary),
            "provider:local-inspection"
        );
        let mut context = ProviderRequestContext {
            call_id: "call".into(),
            trace_id: "trace".into(),
            deadline: std::time::Instant::now() + Duration::from_secs(5),
            deadline_utc: chrono::Utc::now(),
            max_request_bytes: 4096,
            max_response_bytes: 4096,
        };
        assert!(provider.chat_with_context(&request, &context).await.is_ok());
        context.max_response_bytes = 1;
        assert!(
            provider
                .chat_with_context(&request, &context)
                .await
                .is_err()
        );
        context.max_response_bytes = 4096;
        context.max_request_bytes = 1;
        assert!(
            provider
                .chat_with_context(&request, &context)
                .await
                .is_err()
        );
        context.max_request_bytes = 4096;
        context.deadline = std::time::Instant::now();
        assert!(
            provider
                .chat_with_context(&request, &context)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn model_v2_rejects_result_data_larger_than_context() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("model.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut prefix = [0; 2];
            socket.read_exact(&mut prefix).await.unwrap();
            assert_eq!(&prefix, MODEL_BUDGET_PREFIX);
            let mut length = [0; 4];
            socket.read_exact(&mut length).await.unwrap();
            let mut header = vec![0; u32::from_be_bytes(length) as usize];
            socket.read_exact(&mut header).await.unwrap();
            let budget: ModelBudget = serde_json::from_slice(&header).unwrap();
            assert_eq!(budget.max_response_bytes, 128);
            socket.read_exact(&mut length).await.unwrap();
            let mut body = vec![0; u32::from_be_bytes(length) as usize];
            socket.read_exact(&mut body).await.unwrap();
            assert!(serde_json::from_slice::<ChatRequest>(&body).is_ok());
            let reply = serde_json::json!({"type":"result","data":{"content":"x".repeat(130)}});
            socket
                .write_all(reply.to_string().as_bytes())
                .await
                .unwrap();
            socket.write_all(b"\n").await.unwrap();
        });
        let request: ChatRequest =
            serde_json::from_value(serde_json::json!({"model":"test","messages":[]})).unwrap();
        let budget = ModelBudget {
            call_id: "call".into(),
            trace_id: "trace".into(),
            boot_id: "boot".into(),
            deadline_uptime_ms: 1,
            max_request_bytes: 4096,
            max_response_bytes: 128,
        };
        assert!(forward(&path, &request, Some(budget)).await.is_err());
        server.await.unwrap();
    }
}
