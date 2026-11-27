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
        if self.0.is_none()
            || is_inspection_turn(
                &request.messages,
                request.input_parts.as_deref().map(Vec::as_slice),
            )
        {
            "provider:local-inspection".into()
        } else {
            self.resource_identity()
        }
    }

    fn tool_names_for_request(
        &self,
        messages: &[Arc<claw_api::Message>],
        input_parts: Option<&[claw_api::ContentPart]>,
    ) -> Option<Vec<String>> {
        is_inspection_turn(messages, input_parts).then(|| vec![HEALTH_TOOL.to_string()])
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
        if is_inspection_turn(
            &request.messages,
            request.input_parts.as_deref().map(Vec::as_slice),
        ) {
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
        if is_inspection_turn(
            &request.messages,
            request.input_parts.as_deref().map(Vec::as_slice),
        ) || self.0.is_none()
        {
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

fn is_inspection_turn<M: AsRef<claw_api::Message>>(
    messages: &[M],
    input_parts: Option<&[claw_api::ContentPart]>,
) -> bool {
    if messages.iter().any(|message| matches!(&message.as_ref().content, claw_api::MessageContent::User { parts, .. } if parts.iter().any(|part|matches!(part,claw_api::ContentPart::ImageUrl { .. } | claw_api::ContentPart::ImageBase64 { .. } | claw_api::ContentPart::ImageRef { .. })))) {
        return false;
    }
    if input_parts.is_some_and(|parts| parts.iter().any(|part| matches!(part, claw_api::ContentPart::ImageUrl { .. } | claw_api::ContentPart::ImageBase64 { .. } | claw_api::ContentPart::ImageRef { .. })))
        || messages.iter().any(|message| matches!(&message.as_ref().content, claw_api::MessageContent::Tool(output) if output.content.iter().any(|content| matches!(content, claw_api::ToolContent::Binary { .. } | claw_api::ToolContent::Media { .. }))))
    {
        return false;
    }
    let Some(user) = claw_api::latest_user_message_index(messages)
        .and_then(|index| messages.get(index))
        .map(AsRef::as_ref)
    else {
        return false;
    };
    if !matches!(&user.content, claw_api::MessageContent::Text(text) if text.trim() == HEALTH_COMMAND)
    {
        return false;
    }
    let Some((latest, earlier)) = messages.split_last() else {
        return false;
    };
    let latest = latest.as_ref();
    if latest.role == Role::User {
        return matches!(&latest.content, claw_api::MessageContent::Text(text) if text.trim() == HEALTH_COMMAND);
    }
    latest.role == Role::Tool
        && latest.tool_call_id.as_ref().is_some_and(|id| {
            earlier.iter().rev().any(|message| {
                let message = message.as_ref();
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

    fn catalog_for_request(provider: &dyn Provider, request: &ChatRequest) -> Option<Vec<String>> {
        let history: Vec<_> = request.messages.iter().cloned().map(Arc::new).collect();
        provider.tool_names_for_request(&history, request.input_parts.as_deref().map(Vec::as_slice))
    }

    async fn socket_facade(
        root: &Path,
        socket: &Path,
    ) -> (
        Arc<claw_runtime::RuntimeFacade>,
        Arc<claw_runtime::RuntimeServices>,
    ) {
        let mut config = claw_config::Config::default();
        config.workspace.root = root.to_path_buf();
        config.workspace.memory_dir = root.join("state");
        config.workspace.logs_dir = root.join("logs");
        config.workspace.temp_dir = root.join("tmp");
        config.memory.path = root.join("memory.sqlite3");
        config.runtime.resources.active_tasks = 1;
        config.runtime.resources.waiting_tasks = 1;
        config.agent.max_concurrent_runs = 1;
        config.agent.max_tokens = 512;
        config.agent.context_window = 32768;
        config.agent.stream = false;
        let services = Arc::new(
            claw_runtime::RuntimeServices::start(
                &config,
                claw_runtime::RuntimeProfile::EmbeddedAgent,
            )
            .await
            .unwrap(),
        );
        services
            .session_manager()
            .ensure_session("model-socket-thread", "Model socket admission")
            .await
            .unwrap();
        let provider = selected(Some(socket));
        let factory = Arc::clone(&provider);
        let controller = Arc::new(
            claw_runtime::RuntimeController::new(
                root.join("config.toml"),
                config,
                provider,
                services.runtime_bindings(),
                Arc::new(move |_| Ok(Arc::clone(&factory))),
            )
            .unwrap(),
        );
        let facade = claw_runtime::RuntimeFacade::new(controller, Arc::clone(&services));
        facade.initialize().await.unwrap();
        (facade, services)
    }

    fn socket_request(facade: &claw_runtime::RuntimeFacade, id: &str) -> claw_api::CommandRequest {
        claw_api::CommandRequest {
            thread_id: "model-socket-thread".into(),
            request_id: id.into(),
            user_message: format!("ordinary request {id}"),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
            skill_invocations: None,
        }
    }

    async fn model_call(listener: &tokio::net::UnixListener, expected: &str) -> UnixStream {
        use tokio::io::AsyncReadExt as _;
        tokio::time::timeout(Duration::from_secs(5), async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut prefix = [0; 2];
            stream.read_exact(&mut prefix).await.unwrap();
            assert_eq!(&prefix, MODEL_BUDGET_PREFIX);
            let mut length = [0; 4];
            stream.read_exact(&mut length).await.unwrap();
            let mut header = vec![0; u32::from_be_bytes(length) as usize];
            stream.read_exact(&mut header).await.unwrap();
            let budget: ModelBudget = serde_json::from_slice(&header).unwrap();
            assert!(!budget.call_id.is_empty());
            assert!(!budget.trace_id.is_empty());
            stream.read_exact(&mut length).await.unwrap();
            let mut body = vec![0; u32::from_be_bytes(length) as usize];
            assert!(body.len() <= budget.max_request_bytes);
            stream.read_exact(&mut body).await.unwrap();
            let request: ChatRequest = serde_json::from_slice(&body).unwrap();
            let latest = request
                .messages
                .iter()
                .rev()
                .find(|message| message.role == Role::User && message.name.is_none())
                .unwrap();
            assert_eq!(
                latest.content.text_projection(),
                format!("ordinary request {expected}")
            );
            stream
        })
        .await
        .expect("the actual model socket must receive the admitted request")
    }

    async fn reply_model(mut stream: UnixStream, text: &str) {
        use tokio::io::AsyncWriteExt as _;
        let response = Response {
            content: Some(text.into()),
            tool_calls: None,
            finish_reason: Some("stop".into()),
            usage: None,
        };
        let mut frame =
            serde_json::to_vec(&serde_json::json!({"type":"result","data":response})).unwrap();
        frame.push(b'\n');
        stream.write_all(&frame).await.unwrap();
    }

    async fn wait_admission(facade: &claw_runtime::RuntimeFacade, active: usize, waiting: usize) {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let snapshot = facade.admission_snapshot().ordinary;
                if snapshot.active == active && snapshot.waiting == waiting {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "admission did not settle: {:?}",
                facade.admission_snapshot()
            )
        });
    }

    async fn wait_socket_state(
        facade: &claw_runtime::RuntimeFacade,
        run_id: &str,
        state: claw_api::RunLifecycleState,
    ) -> claw_api::RunSnapshot {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let snapshot = facade.get_run_snapshot(run_id).await.unwrap();
                if snapshot.state == state {
                    return snapshot;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("the original request must persist its actual terminal result")
    }

    async fn unclaimed(
        services: &claw_runtime::RuntimeServices,
        request: &claw_api::CommandRequest,
    ) {
        assert!(
            services
                .session_manager()
                .get_request("runtime", &request.thread_id, &request.request_id)
                .await
                .unwrap()
                .is_none()
        );
    }

    fn assert_socket_response(messages: &[claw_api::Message], expected: &str) {
        let message = messages.last().expect("the result must contain a message");
        assert_eq!(message.role, Role::Assistant);
        assert_eq!(message.content.text_projection(), expected);
    }

    #[tokio::test]
    async fn model_socket_ordinary_queue_is_bounded_and_fifo() {
        use claw_api::RunLifecycleState;
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("model.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let (facade, services) = socket_facade(directory.path(), &socket).await;
        let before = facade.admission_snapshot();
        assert_eq!(before.ordinary.available_active, 1);
        assert_eq!(before.ordinary.available_waiting, 1);
        let first = socket_request(&facade, "first");
        let accepted_first = facade.start(first.clone()).await.unwrap();
        let first_call = model_call(&listener, "first").await;
        let second = socket_request(&facade, "second");
        let mut waiting = tokio::task::JoinSet::new();
        let owner = Arc::clone(&facade);
        let queued = second.clone();
        waiting.spawn(async move { owner.start(queued).await });
        wait_admission(&facade, 1, 1).await;
        unclaimed(&services, &second).await;
        let third = socket_request(&facade, "third");
        assert!(matches!(
            facade.start(third.clone()).await,
            Err(claw_runtime::RuntimeFacadeError::Claw(ClawError::Busy { scope, limit: 2, active: 2 }))
                if scope == "runtime_tasks"
        ));
        unclaimed(&services, &third).await;
        reply_model(first_call, "first completed").await;
        let accepted_second = tokio::time::timeout(Duration::from_secs(5), waiting.join_next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .unwrap();
        let second_call = model_call(&listener, "second").await;
        let first_snapshot = wait_socket_state(
            &facade,
            &accepted_first.run_id,
            RunLifecycleState::CompletedPendingAck,
        )
        .await;
        assert_socket_response(&first_snapshot.messages, "first completed");
        reply_model(second_call, "second completed").await;
        let second_snapshot = wait_socket_state(
            &facade,
            &accepted_second.run_id,
            RunLifecycleState::CompletedPendingAck,
        )
        .await;
        assert_socket_response(&second_snapshot.messages, "second completed");
        wait_admission(&facade, 0, 0).await;
        for (request, expected) in [(&first, "first completed"), (&second, "second completed")] {
            let record = services
                .session_manager()
                .get_request("runtime", &request.thread_id, &request.request_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                record.lifecycle_state,
                RunLifecycleState::CompletedPendingAck
            );
            assert_socket_response(&record.messages, expected);
        }
        facade.acknowledge(&accepted_first.run_id).await.unwrap();
        facade.acknowledge(&accepted_second.run_id).await.unwrap();
        for (request, accepted) in [(first, accepted_first), (second, accepted_second)] {
            let replay = facade.start(request).await.unwrap();
            assert!(replay.replay);
            assert_eq!(replay.run_id, accepted.run_id);
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(25), listener.accept())
                .await
                .is_err()
        );
        assert_eq!(facade.admission_snapshot(), before);
        facade.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn model_socket_cancelled_and_expired_waiters_never_claim_or_send() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("model.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let (facade, services) = socket_facade(directory.path(), &socket).await;
        let accepted = facade.start(socket_request(&facade, "held")).await.unwrap();
        let call = model_call(&listener, "held").await;
        let limits = facade.current_snapshot().config.runtime.resources.clone();
        for mode in ["cancelled", "dropped", "expired"] {
            println!("waiting model request mode={mode}");
            let request = socket_request(&facade, mode);
            let now = std::time::Instant::now();
            let started = if mode == "expired" {
                now - Duration::from_millis(
                    limits.run.max_duration_ms - limits.recovery_reserved_ms - 200,
                )
            } else {
                now
            };
            let budget = claw_api::TaskBudget::new(limits.clone(), started).unwrap();
            let cancellation = budget.clone();
            let mut waiting = tokio::task::JoinSet::new();
            let owner = Arc::clone(&facade);
            let queued = request.clone();
            waiting.spawn(async move { owner.start_with_budget(queued, budget).await });
            wait_admission(&facade, 1, 1).await;
            unclaimed(&services, &request).await;
            if mode == "dropped" {
                waiting.abort_all();
            }
            if mode == "cancelled" {
                cancellation.cancel();
            }
            let result = tokio::time::timeout(Duration::from_secs(5), waiting.join_next())
                .await
                .unwrap()
                .unwrap();
            if mode == "dropped" {
                assert!(result.unwrap_err().is_cancelled());
            } else {
                assert!(result.unwrap().is_err());
            }
            wait_admission(&facade, 1, 0).await;
            unclaimed(&services, &request).await;
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(25), listener.accept())
                .await
                .is_err()
        );
        reply_model(call, "held completed").await;
        wait_socket_state(
            &facade,
            &accepted.run_id,
            claw_api::RunLifecycleState::CompletedPendingAck,
        )
        .await;
        wait_admission(&facade, 0, 0).await;
        facade.acknowledge(&accepted.run_id).await.unwrap();
        facade.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn model_socket_disconnect_is_durable_and_blocks_unconfirmed_reuse() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("model.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let (facade, services) = socket_facade(directory.path(), &socket).await;
        let request = socket_request(&facade, "disconnected");
        let accepted = facade.start(request.clone()).await.unwrap();
        drop(model_call(&listener, "disconnected").await);
        let failed = wait_socket_state(
            &facade,
            &accepted.run_id,
            claw_api::RunLifecycleState::Failed,
        )
        .await;
        assert!(failed.error.is_some());
        wait_admission(&facade, 0, 0).await;
        let resource = selected(Some(&socket)).resource_identity();
        let pending = services
            .session_manager()
            .dependency_work_for_resource(&resource)
            .await
            .unwrap()
            .expect("disconnect cannot prove remote model work ended");
        assert!(pending.uncertain);
        assert_eq!(pending.owner.trace_id, accepted.trace_id);
        facade.shutdown().await.unwrap();
        drop(facade);
        drop(services);
        let (facade, services) = socket_facade(directory.path(), &socket).await;
        let replay = facade.start(request).await.unwrap();
        assert!(replay.replay);
        assert_eq!(replay.run_id, accepted.run_id);
        let restored = facade.get_run_snapshot(&accepted.run_id).await.unwrap();
        assert_eq!(restored.state, claw_api::RunLifecycleState::Failed);
        assert_eq!(restored.error, failed.error);
        assert!(
            tokio::time::timeout(Duration::from_millis(25), listener.accept())
                .await
                .is_err()
        );
        let fresh = facade
            .start(socket_request(&facade, "fresh"))
            .await
            .unwrap();
        let blocked =
            wait_socket_state(&facade, &fresh.run_id, claw_api::RunLifecycleState::Failed).await;
        let error = blocked
            .error
            .expect("unconfirmed dependency must fail closed");
        assert_eq!(error.code, "busy");
        assert!(error.message.contains("dependency_resource"));
        wait_admission(&facade, 0, 0).await;
        let after = services
            .session_manager()
            .dependency_work_for_resource(&resource)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.owner, pending.owner);
        assert_eq!(after.call_id, pending.call_id);
        assert_eq!(after.resource, pending.resource);
        assert_eq!(after.deadline_utc, pending.deadline_utc);
        assert!(after.uncertain);
        assert!(
            tokio::time::timeout(Duration::from_millis(25), listener.accept())
                .await
                .is_err()
        );
        facade.shutdown().await.unwrap();
    }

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
        assert_eq!(
            catalog_for_request(&gateway, &request),
            Some(vec![HEALTH_TOOL.into()]),
        );
        for part in [
            claw_api::ContentPart::ImageBase64 {
                media_type: "image/png".into(),
                data: "AQI=".into(),
                detail: Some(claw_api::ImageDetail::Low),
            },
            claw_api::ContentPart::ImageUrl {
                url: "https://example.invalid/observation.png".into(),
                detail: None,
            },
            claw_api::ContentPart::ImageRef {
                reference: claw_api::media::MediaRef {
                    id: "original-media".into(),
                    mime_type: "image/png".into(),
                    length: 2,
                    sha256: "0".repeat(64),
                },
                original_sha256: "1".repeat(64),
                request_sha256: "2".repeat(64),
                detail: Some(claw_api::ImageDetail::Low),
            },
        ] {
            request.input_parts = Some(Arc::new(vec![part]));
            assert!(catalog_for_request(&gateway, &request).is_none());
            assert_eq!(
                gateway.resource_identity_for(&request),
                gateway.resource_identity()
            );
        }
        request.input_parts = None;
        request.messages.push(claw_api::Message {
            role: Role::Tool,
            content: claw_api::ToolOutput {
                content: vec![claw_api::ToolContent::Binary {
                    mime_type: "image/png".into(),
                    data: vec![1, 2],
                }],
                is_error: false,
            }
            .into(),
            name: None,
            tool_call_id: Some("observation-call".into()),
            tool_calls: None,
        });
        assert!(catalog_for_request(&gateway, &request).is_none());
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

    #[test]
    fn local_inspection_catalog_requires_original_user_and_matching_call() {
        let provider = HostProvider(None);
        let mut request: ChatRequest = serde_json::from_value(serde_json::json!({
            "model":"local",
            "messages":[{"role":"User","content":"microduck health"}],
            "tools":[{"type":"function","function":{"name":"microduck_health","description":"","parameters":{}}}]
        })).unwrap();
        assert_eq!(
            catalog_for_request(&provider, &request),
            Some(vec![HEALTH_TOOL.into()]),
        );
        let response = inspect(&request).unwrap();
        let calls = response.tool_calls.unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].function.name, HEALTH_TOOL);
        let call_id = calls[0].id.clone();
        request.messages.push(claw_api::Message {
            role: Role::Assistant,
            content: "".into(),
            name: None,
            tool_call_id: None,
            tool_calls: Some(calls),
        });
        request.messages.push(claw_api::Message {
            role: Role::Tool,
            content: claw_api::ToolOutput::text("daemon health facts").into(),
            name: None,
            tool_call_id: Some(call_id),
            tool_calls: None,
        });
        assert_eq!(
            catalog_for_request(&provider, &request),
            Some(vec![HEALTH_TOOL.into()]),
        );
        assert_eq!(
            inspect(&request).unwrap().content.as_deref(),
            Some("daemon health facts")
        );
        request.messages.last_mut().unwrap().tool_call_id = Some("unmatched-call".into());
        assert!(catalog_for_request(&provider, &request).is_none());
        assert!(inspect(&request).is_err());
    }

    #[tokio::test]
    async fn local_inspection_result_of_an_ordinary_goal_reaches_model_socket() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("model.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let provider = selected(Some(&socket));
        let request: ChatRequest = serde_json::from_value(serde_json::json!({
            "model":"online",
            "messages":[
                {"role":"User","content":"ordinary request health-result"},
                {"role":"Assistant","content":"","tool_calls":[{"id":"health-call","function":{"name":"microduck_health","arguments":"{}"}}]},
                {"role":"Tool","content":"daemon health facts","tool_call_id":"health-call"}
            ],
            "tools":[{"type":"function","function":{"name":"microduck_health","description":"","parameters":{}}}]
        })).unwrap();
        assert!(catalog_for_request(provider.as_ref(), &request).is_none());
        assert_eq!(
            provider.resource_identity_for(&request),
            provider.resource_identity()
        );
        let context = ProviderRequestContext {
            call_id: "model-call".into(),
            trace_id: "model-trace".into(),
            deadline: std::time::Instant::now() + Duration::from_secs(5),
            deadline_utc: chrono::Utc::now(),
            max_request_bytes: 4096,
            max_response_bytes: 4096,
        };
        let pending =
            tokio::spawn(async move { provider.chat_with_context(&request, &context).await });
        let stream = model_call(&listener, "health-result").await;
        reply_model(stream, "model evaluates the health result").await;
        let response = pending.await.unwrap().unwrap();
        assert_eq!(
            response.content.as_deref(),
            Some("model evaluates the health result")
        );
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
