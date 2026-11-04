use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use claw_api::types::{Delta, FunctionCall, FunctionCallDelta, ToolCallDelta};
use claw_api::{
    ChatRequest, ClawError, Provider, ProviderCapabilities, Response, Role, StreamChunk, ToolCall,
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

    fn capabilities(&self) -> ProviderCapabilities {
        let mut capabilities = ProviderCapabilities::text_only();
        capabilities.tools = true;
        capabilities.limitation_reasons.tools = None;
        capabilities
    }

    fn supports_request_cancellation(&self) -> bool {
        self.0.is_some()
    }

    async fn is_available(&self) -> bool {
        self.warmup().await.is_ok()
    }

    async fn chat(&self, request: &ChatRequest) -> claw_api::Result<Response> {
        match &self.0 {
            Some(socket) => {
                let timeout = request
                    .request_timeout_secs
                    .filter(|seconds| *seconds != 0)
                    .map_or(MODEL_TIMEOUT, |seconds| {
                        Duration::from_secs(seconds).min(MODEL_TIMEOUT)
                    });
                tokio::time::timeout(timeout, forward(socket, request))
                    .await
                    .map_err(|_| ClawError::Provider("model gateway timed out".into()))?
            }
            None => inspect(request),
        }
    }

    async fn stream_chat(
        &self,
        request: &ChatRequest,
    ) -> claw_api::Result<
        Box<dyn futures::Stream<Item = claw_api::Result<StreamChunk>> + Send + Unpin>,
    > {
        let response = self.chat(request).await?;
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
        Ok(Box::new(futures::stream::iter([Ok(chunk)])))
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
            content: Some(latest.content.clone()),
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

async fn forward(socket: &Path, request: &ChatRequest) -> claw_api::Result<Response> {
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
    let mut frame = super::BoundedFrame(Vec::new());
    serde_json::to_writer(
        &mut frame,
        &ModelRequest {
            version: 1,
            body: request,
        },
    )
    .map_err(provider_error)?;
    frame.write_all(b"\n").map_err(provider_error)?;
    let mut stream = UnixStream::connect(socket).await.map_err(provider_error)?;
    stream.write_all(&frame.0).await.map_err(provider_error)?;
    let bytes = read_frame(&mut stream, FRAME_BYTES)
        .await
        .map_err(provider_error)?;
    let reply: Reply = serde_json::from_slice(&bytes).map_err(provider_error)?;
    if reply.kind != "result" {
        return Err(ClawError::Provider(
            "model gateway rejected the request".into(),
        ));
    }
    serde_json::from_value(reply.data).map_err(provider_error)
}

fn provider_error(error: impl std::fmt::Display) -> ClawError {
    ClawError::Provider(format!("model gateway I/O: {error}"))
}
