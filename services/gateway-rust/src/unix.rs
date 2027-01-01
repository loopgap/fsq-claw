use std::convert::Infallible;
use std::future::Future;
use std::io;
use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;

use anyhow::{Context, bail};
use bytes::Bytes;
use claw_api::budget::ResourceLimits;
use claw_api::host::{
    HOST_BUDGET_PROTOCOL_VERSION, HOST_FRAME_BYTES, HOST_PROTOCOL_VERSION, HOST_REQUEST_BYTES,
    HostBudget, HostCancellation, HostConfirmation, HostFrame, HostFrameKind, HostOperation,
    HostRequest, HostRequestV2, HostResourceStatus, MODEL_BUDGET_HEADER_BYTES, MODEL_BUDGET_PREFIX,
    MODEL_IDENTITY_NONCE_BYTES, MODEL_IDENTITY_PING_PREFIX, ModelBudget, ResourceProfile,
    control_socket_path,
};
use futures::stream;
use http_body_util::{BodyExt, Full, Limited, StreamBody, combinators::UnsyncBoxBody};
use hyper::body::{Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf,
};
use tokio::net::{TcpListener, TcpStream, UnixListener, UnixStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout, timeout_at};

use super::transport::{self, Authentication};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const HEARTBEAT: Duration = Duration::from_secs(15);
const TASK_TIMEOUT_MS: u64 = 35_000;
const ORDINARY_TIMEOUT_MS: u64 = 30_000;
const ORDINARY_TIMEOUT: Duration = Duration::from_millis(ORDINARY_TIMEOUT_MS);
const HTTP_START_CONNECTIONS: usize = 32;
const DEFAULT_LISTEN: SocketAddr =
    SocketAddr::new(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 49271);
type Body = UnsyncBoxBody<Bytes, Infallible>;

#[derive(Clone, Copy)]
struct EventStreamLimits {
    heartbeat_interval: Duration,
    event_limit: usize,
}

fn budget_at_receipt(
    clock: claw_platform::resource::BootClock,
    sampling_time: Duration,
    profile: ResourceProfile,
) -> Option<HostBudget> {
    // Clock sampling may itself take time. Round that time up so it is never
    // added to the caller's execution window.
    let sampling_ms = u64::try_from(sampling_time.as_millis())
        .ok()?
        .checked_add(1)?;
    let received_uptime_ms = clock.uptime_ms.checked_sub(sampling_ms)?;
    Some(HostBudget {
        boot_id: clock.boot_id,
        received_uptime_ms,
        deadline_uptime_ms: received_uptime_ms.checked_add(TASK_TIMEOUT_MS)?,
        resource_profile: profile,
    })
}

#[derive(Clone)]
struct Gateway {
    socket: PathBuf,
    principal: String,
    token: String,
    profile: ResourceProfile,
    starts: Arc<Semaphore>,
}

#[derive(Clone)]
struct ModelForwarder {
    client: reqwest::Client,
    url: url::Url,
    token: String,
    gateway: Option<Arc<Gateway>>,
}

fn full(data: impl Into<Bytes>) -> Body {
    Full::new(data.into()).boxed_unsync()
}

fn response(status: StatusCode, data: Value) -> Response<Body> {
    let mut response = Response::new(full(data.to_string()));
    *response.status_mut() = status;
    response.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("application/json"),
    );
    if status == StatusCode::TOO_MANY_REQUESTS
        && data.get("retryable").and_then(Value::as_bool) == Some(true)
    {
        response.headers_mut().insert(
            hyper::header::RETRY_AFTER,
            hyper::header::HeaderValue::from_static("1"),
        );
    }
    response
}

fn failure(status: StatusCode, code: &str, message: &str) -> Response<Body> {
    response(
        status,
        json!({"code": code, "message": message, "retryable": false, "recovery_required": false, "audit_reference": null}),
    )
}

fn console_asset(method: &Method, path: &str) -> Option<(&'static str, &'static str)> {
    if method != Method::GET {
        return None;
    }
    match path {
        "/" | "/index.html" => Some(("text/html; charset=utf-8", include_str!("../ui/index.html"))),
        "/app.js" => Some((
            "text/javascript; charset=utf-8",
            include_str!("../ui/app.js"),
        )),
        "/styles.css" => Some(("text/css; charset=utf-8", include_str!("../ui/styles.css"))),
        _ => None,
    }
}

fn is_console_document(method: &Method, path: &str) -> bool {
    method == Method::GET && matches!(path, "/" | "/index.html" | "/app.js" | "/styles.css")
}

fn console_asset_response(content_type: &'static str, content: &'static str) -> Response<Body> {
    let mut reply = Response::new(full(content));
    reply.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static(content_type),
    );
    reply.headers_mut().insert(
        hyper::header::CACHE_CONTROL,
        hyper::header::HeaderValue::from_static("no-store"),
    );
    reply.headers_mut().insert(
        hyper::header::CONTENT_SECURITY_POLICY,
        hyper::header::HeaderValue::from_static(
            "default-src 'none'; base-uri 'none'; connect-src 'self'; img-src 'self' data: blob:; media-src 'self' blob:; script-src 'self'; style-src 'self'; font-src 'self'; form-action 'self'; frame-ancestors 'none'",
        ),
    );
    reply.headers_mut().insert(
        hyper::header::X_CONTENT_TYPE_OPTIONS,
        hyper::header::HeaderValue::from_static("nosniff"),
    );
    reply.headers_mut().insert(
        hyper::header::REFERRER_POLICY,
        hyper::header::HeaderValue::from_static("no-referrer"),
    );
    reply.headers_mut().insert(
        hyper::header::X_FRAME_OPTIONS,
        hyper::header::HeaderValue::from_static("DENY"),
    );
    reply
}

fn payload_too_large(layer: &str, encoded_bytes: Option<usize>) -> Response<Body> {
    response(
        StatusCode::PAYLOAD_TOO_LARGE,
        json!({
            "code": "invalid_request",
            "message": format!("请求超过 {HOST_REQUEST_BYTES} 字节上限，本次未提交到宿主。请缩小内容后显式提交新请求；已受理的请求请查询原 run_id，保持原 request_id 和内容。"),
            "retryable": false,
            "recovery_required": false,
            "audit_reference": null,
            "request_not_admitted": true,
            "payload_limit": {
                "layer": layer,
                "limit_bytes": HOST_REQUEST_BYTES,
                "encoded_bytes": encoded_bytes,
                "encoding": "utf8_json",
            },
        }),
    )
}

fn error_status(data: &Value) -> StatusCode {
    match data.get("code").and_then(Value::as_str) {
        Some("invalid_request") => StatusCode::BAD_REQUEST,
        Some("unauthorized") => StatusCode::UNAUTHORIZED,
        Some("forbidden" | "permission_denied") => StatusCode::FORBIDDEN,
        Some("not_found") => StatusCode::NOT_FOUND,
        Some(
            "conflict"
            | "idempotency_conflict"
            | "confirmation_required"
            | "recovery_required"
            | "governance_stale",
        ) => StatusCode::CONFLICT,
        Some("busy" | "rate_limit" | "resource_limit") => StatusCode::TOO_MANY_REQUESTS,
        Some("unavailable") => StatusCode::SERVICE_UNAVAILABLE,
        Some("timeout") => StatusCode::GATEWAY_TIMEOUT,
        _ => StatusCode::BAD_GATEWAY,
    }
}

fn route(method: &Method, path: &str) -> Option<(HostOperation, String)> {
    let parts: Vec<_> = path.split('/').collect();
    match (method, parts.as_slice()) {
        (&Method::GET, ["", "v1", "runtime"]) => Some((HostOperation::Runtime, String::new())),
        (&Method::POST, ["", "v1", "runs"]) => Some((HostOperation::Start, String::new())),
        (&Method::POST, ["", "v1", "skills", "preview"]) => {
            Some((HostOperation::SkillPreview, String::new()))
        }
        (&Method::GET, ["", "v1", "runs", id]) if valid_id(id) => {
            Some((HostOperation::Snapshot, (*id).into()))
        }
        (&Method::GET, ["", "v1", "runs", id, "events"]) if valid_id(id) => {
            Some((HostOperation::Events, (*id).into()))
        }
        (&Method::GET, ["", "v1", "runs", id, "diagnostics"]) if valid_id(id) => {
            Some((HostOperation::RunDiagnostics, (*id).into()))
        }
        (&Method::POST, ["", "v1", "runs", id, action]) if valid_id(id) => {
            let op = match *action {
                "confirm" => HostOperation::Confirm,
                "cancel" => HostOperation::Cancel,
                "ack" => HostOperation::Ack,
                _ => return None,
            };
            Some((op, (*id).into()))
        }
        _ => None,
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 96 && !id.bytes().any(|b| b.is_ascii_control() || b == b'%')
}

fn valid_body(op: HostOperation, body: &Value) -> bool {
    match op {
        HostOperation::Start => body.is_object(),
        HostOperation::Confirm => serde_json::from_value::<HostConfirmation>(body.clone())
            .is_ok_and(|v| !v.snapshot_fingerprint.is_empty()),
        HostOperation::Cancel => serde_json::from_value::<HostCancellation>(body.clone()).is_ok(),
        HostOperation::SkillPreview => serde_json::from_value::<claw_api::host::HostSkillPreview>(
            body.clone(),
        )
        .is_ok_and(|preview| {
            !preview.agent_id.is_empty()
                && claw_api::skill::validate_invocations(&preview.invocations).is_ok()
        }),
        _ => true,
    }
}

async fn read_frame(reader: &mut BufReader<UnixStream>, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take((limit + 1) as u64)
        .read_until(b'\n', &mut bytes)
        .await?;
    if bytes.len() > limit || bytes.last() != Some(&b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid frame length",
        ));
    }
    Ok(bytes)
}

impl Gateway {
    async fn connect(
        &self,
        op: HostOperation,
        run_id: String,
        body: Value,
        budget: Option<HostBudget>,
    ) -> anyhow::Result<BufReader<UnixStream>> {
        let body = if op == HostOperation::Runtime && body.is_null() {
            json!({"resource_profile": self.profile})
        } else {
            body
        };
        let mut bytes = match budget {
            Some(budget) => serde_json::to_vec(&HostRequestV2 {
                version: HOST_BUDGET_PROTOCOL_VERSION,
                principal: self.principal.clone(),
                op,
                run_id,
                body,
                budget,
            })?,
            None => serde_json::to_vec(&HostRequest {
                version: HOST_PROTOCOL_VERSION,
                principal: self.principal.clone(),
                op,
                run_id,
                body,
            })?,
        };
        bytes.push(b'\n');
        if bytes.len() > HOST_REQUEST_BYTES {
            bail!("request frame exceeds limit");
        }
        let control = control_socket_path(&self.socket).context("无法确定控制 socket 路径")?;
        let socket_path = if matches!(op, HostOperation::Start | HostOperation::SkillPreview) {
            &self.socket
        } else {
            &control
        };
        let mut socket = timeout(REQUEST_TIMEOUT, UnixStream::connect(socket_path)).await??;
        timeout(WRITE_TIMEOUT, socket.write_all(&bytes)).await??;
        Ok(BufReader::new(socket))
    }

    async fn read(reader: &mut BufReader<UnixStream>) -> anyhow::Result<HostFrame<Value>> {
        Self::read_with_limit(reader, HOST_FRAME_BYTES).await
    }

    async fn read_with_limit(
        reader: &mut BufReader<UnixStream>,
        limit: usize,
    ) -> anyhow::Result<HostFrame<Value>> {
        Ok(serde_json::from_slice(
            &read_frame(reader, limit.min(HOST_FRAME_BYTES)).await?,
        )?)
    }

    async fn call(
        &self,
        op: HostOperation,
        run_id: String,
        body: Value,
        budget: Option<HostBudget>,
    ) -> anyhow::Result<HostFrame<Value>> {
        timeout(REQUEST_TIMEOUT, async {
            let mut reader = self.connect(op, run_id, body, budget).await?;
            Self::read(&mut reader).await
        })
        .await?
    }

    #[cfg(test)]
    async fn handle(self: Arc<Self>, req: Request<Incoming>) -> Result<Response<Body>, Infallible> {
        self.handle_with_transport(req, false).await
    }

    async fn handle_with_transport(
        self: Arc<Self>,
        req: Request<Incoming>,
        tls_enabled: bool,
    ) -> Result<Response<Body>, Infallible> {
        Ok(self.handle_inner(req, tls_enabled).await)
    }

    async fn handle_inner(
        self: Arc<Self>,
        req: Request<Incoming>,
        tls_enabled: bool,
    ) -> Response<Body> {
        let authentication = transport::authenticate(req.headers(), &self.principal, &self.token);
        let Some(authentication) = authentication else {
            let mut reply = failure(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "invalid gateway credentials",
            );
            if is_console_document(req.method(), req.uri().path()) {
                reply.headers_mut().insert(
                    hyper::header::WWW_AUTHENTICATE,
                    hyper::header::HeaderValue::from_static(
                        "Basic realm=\"claw-gateway\", charset=\"UTF-8\"",
                    ),
                );
            }
            return reply;
        };
        if authentication == Authentication::Browser
            && !transport::browser_request_allowed(req.method(), req.headers(), tls_enabled)
        {
            return failure(
                StatusCode::FORBIDDEN,
                "forbidden",
                "cross-origin or unmarked browser mutation rejected",
            );
        }
        if let Some((content_type, content)) = console_asset(req.method(), req.uri().path()) {
            return console_asset_response(content_type, content);
        }
        let Some((op, run_id)) = route(req.method(), req.uri().path()) else {
            return failure(StatusCode::NOT_FOUND, "not_found", "unknown endpoint");
        };
        let include_storage = op == HostOperation::Runtime
            && req
                .uri()
                .query()
                .is_some_and(|query| query.split('&').any(|item| item == "storage=1"));
        let received_at = Instant::now();
        let _start_permit = if op == HostOperation::Start {
            match Arc::clone(&self.starts).try_acquire_owned() {
                Ok(permit) => Some(permit),
                Err(_) => {
                    let mut reply = response(
                        StatusCode::TOO_MANY_REQUESTS,
                        json!({
                            "code": "busy",
                            "message": "提交入口已满；请查询原 run_id，或稍后使用原 request_id 和原内容重试。",
                            "retryable": true,
                            "recovery_required": false,
                            "audit_reference": null
                        }),
                    );
                    reply.headers_mut().insert(
                        hyper::header::CONNECTION,
                        hyper::header::HeaderValue::from_static("close"),
                    );
                    return reply;
                }
            }
        } else {
            None
        };
        let budget = if op == HostOperation::Start {
            let clock = match claw_platform::resource::read_boot_clock() {
                Ok(clock) => clock,
                Err(_) => {
                    return failure(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "unavailable",
                        "无法读取系统运行时间，暂时不能提交请求；请检查宿主环境。",
                    );
                }
            };
            let Some(budget) = budget_at_receipt(clock, received_at.elapsed(), self.profile) else {
                return failure(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    "无法确定请求期限；请检查宿主环境。",
                );
            };
            Some(budget)
        } else {
            None
        };
        let deadline = received_at
            + if budget.is_some() {
                ORDINARY_TIMEOUT
            } else {
                REQUEST_TIMEOUT
            };
        let body = if matches!(
            op,
            HostOperation::Start
                | HostOperation::Confirm
                | HostOperation::Cancel
                | HostOperation::SkillPreview
        ) {
            let result = timeout_at(
                deadline,
                Limited::new(req.into_body(), HOST_REQUEST_BYTES).collect(),
            )
            .await;
            let bytes = match result {
                Ok(Ok(bytes)) => bytes,
                Ok(Err(error)) if error.is::<http_body_util::LengthLimitError>() => {
                    return payload_too_large("http_body", None);
                }
                Ok(Err(_)) => {
                    return failure(
                        StatusCode::BAD_REQUEST,
                        "invalid_request",
                        "无法读取完整请求，请检查连接后使用原 request_id 重试。",
                    );
                }
                Err(_) => {
                    return failure(
                        StatusCode::GATEWAY_TIMEOUT,
                        "timeout",
                        "读取请求超时；请使用原 request_id 和原内容重试。",
                    );
                }
            };
            let Ok(body) = serde_json::from_slice::<Value>(&bytes.to_bytes()) else {
                return failure(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "invalid request body",
                );
            };
            if !valid_body(op, &body) {
                return failure(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "invalid request body",
                );
            }
            body
        } else if include_storage {
            json!({"resource_profile": self.profile, "include_storage": true})
        } else {
            Value::Null
        };
        let envelope = if let Some(budget) = &budget {
            serde_json::to_vec(&HostRequestV2 {
                version: HOST_BUDGET_PROTOCOL_VERSION,
                principal: self.principal.clone(),
                op,
                run_id: run_id.clone(),
                body: body.clone(),
                budget: budget.clone(),
            })
        } else {
            serde_json::to_vec(&HostRequest {
                version: HOST_PROTOCOL_VERSION,
                principal: self.principal.clone(),
                op,
                run_id: run_id.clone(),
                body: body.clone(),
            })
        };
        let envelope_bytes = match envelope {
            Ok(bytes) => bytes.len().saturating_add(1),
            Err(_) => {
                return failure(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "无法编码请求，本次未提交到宿主。请检查输入后显式提交新请求。",
                );
            }
        };
        if envelope_bytes > HOST_REQUEST_BYTES {
            return payload_too_large("host_frame", Some(envelope_bytes));
        }
        if op == HostOperation::Events {
            return self.events(run_id).await;
        }
        match timeout_at(deadline, self.call(op, run_id, body, budget)).await {
            Ok(Ok(HostFrame {
                kind: HostFrameKind::Result,
                mut data,
            })) => {
                // Older hosts ignore the optional query. Report unavailable,
                // while leaving storage-recovery diagnostics untouched.
                if include_storage
                    && data.get("snapshot_fingerprint").is_some()
                    && let Some(object) = data.as_object_mut()
                {
                    object.entry("storage_status").or_insert(Value::Null);
                }
                response(StatusCode::OK, data)
            }
            Ok(Ok(HostFrame {
                kind: HostFrameKind::Error,
                data,
            })) if op == HostOperation::Start
                && data.get("code").and_then(Value::as_str) == Some("invalid_request")
                && data.get("message").and_then(Value::as_str) == Some("invalid request frame") =>
            {
                failure(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    "宿主不支持预算协议或请求帧不兼容；请核对版本并升级宿主。",
                )
            }
            Ok(Ok(HostFrame {
                kind: HostFrameKind::Error,
                data,
            })) => response(error_status(&data), data),
            Ok(Ok(_)) => failure(
                StatusCode::BAD_GATEWAY,
                "invalid_response",
                "invalid runtime response",
            ),
            Ok(Err(error))
                if error
                    .downcast_ref::<tokio::time::error::Elapsed>()
                    .is_some() =>
            {
                failure(
                    StatusCode::GATEWAY_TIMEOUT,
                    "timeout",
                    "等待已超时，后台操作可能仍在运行；请查询原 run_id，或使用原 request_id 和原内容重试。",
                )
            }
            Ok(Err(_)) => failure(
                StatusCode::BAD_GATEWAY,
                "unavailable",
                "宿主连接不可用；请检查路径、账号并确认宿主支持控制 socket。",
            ),
            Err(_) => failure(
                StatusCode::GATEWAY_TIMEOUT,
                "timeout",
                "等待已超时，后台操作可能仍在运行；请查询原 run_id，或使用原 request_id 和原内容重试。",
            ),
        }
    }

    async fn events(self: Arc<Self>, run_id: String) -> Response<Body> {
        let limits = match self
            .call(HostOperation::Runtime, String::new(), Value::Null, None)
            .await
        {
            Ok(HostFrame {
                kind: HostFrameKind::Result,
                data,
            }) => data
                .get("resource_limits")
                .cloned()
                .and_then(|value| serde_json::from_value::<ResourceLimits>(value).ok())
                .filter(|limits| limits.validate().is_ok()),
            _ => None,
        };
        let Some(limits) = limits else {
            return failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "无法读取宿主的事件字节限制；请检查连接并升级宿主。",
            );
        };
        let event_limit = limits
            .max_item_bytes
            .min(limits.event_page_bytes)
            .min(HOST_FRAME_BYTES);
        let queue_capacity = (limits.event_page_bytes / event_limit).clamp(1, 8);
        let initial = timeout(REQUEST_TIMEOUT, async {
            let mut reader = self
                .connect(HostOperation::Events, run_id.clone(), Value::Null, None)
                .await?;
            let first = Self::read_with_limit(&mut reader, event_limit.saturating_add(64)).await?;
            Ok::<_, anyhow::Error>((reader, first))
        })
        .await;
        let (reader, first) = match initial {
            Ok(Ok(initial)) => initial,
            Ok(Err(error))
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|error| error.kind() == io::ErrorKind::InvalidData) =>
            {
                return failure(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "resource_limit",
                    "事件快照超过字节上限或传输不完整；请检查运行记录和连接。",
                );
            }
            _ => {
                return failure(
                    StatusCode::BAD_GATEWAY,
                    "unavailable",
                    "无法连接宿主的控制 socket；请确认宿主已升级并检查路径。",
                );
            }
        };
        if first.kind == HostFrameKind::Error {
            return response(error_status(&first.data), first.data);
        }
        let Some(last) = sequence(&first.data).filter(|_| first.kind == HostFrameKind::Snapshot)
        else {
            return failure(
                StatusCode::BAD_GATEWAY,
                "invalid_response",
                "missing initial snapshot",
            );
        };
        let Some(initial) = encode_event("snapshot", &first.data, last, event_limit) else {
            return failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "resource_limit",
                "当前快照超过事件字节限制；请检查配置和运行记录。",
            );
        };
        let (sender, receiver) = mpsc::channel::<Bytes>(queue_capacity);
        tokio::spawn(async move {
            self.stream_events(
                reader,
                run_id,
                (initial, last),
                sender,
                EventStreamLimits {
                    heartbeat_interval: HEARTBEAT,
                    event_limit,
                },
            )
            .await;
        });
        let stream = stream::unfold(receiver, |mut receiver| async move {
            receiver
                .recv()
                .await
                .map(|bytes| (Ok::<_, Infallible>(Frame::data(bytes)), receiver))
        });
        let mut response = Response::new(StreamBody::new(stream).boxed_unsync());
        response.headers_mut().insert(
            hyper::header::CONTENT_TYPE,
            hyper::header::HeaderValue::from_static("text/event-stream"),
        );
        response.headers_mut().insert(
            hyper::header::CACHE_CONTROL,
            hyper::header::HeaderValue::from_static("no-cache"),
        );
        response
    }

    async fn stream_events(
        &self,
        mut reader: BufReader<UnixStream>,
        run_id: String,
        initial: (Bytes, u64),
        sender: mpsc::Sender<Bytes>,
        limits: EventStreamLimits,
    ) {
        let EventStreamLimits {
            heartbeat_interval,
            event_limit,
        } = limits;
        let (first, mut last) = initial;
        if !send(&sender, first, event_limit).await {
            return;
        }
        let mut heartbeat = tokio::time::interval(heartbeat_interval);
        heartbeat.tick().await;
        loop {
            let read = Self::read_with_limit(&mut reader, event_limit.saturating_add(64));
            tokio::pin!(read);
            let frame = loop {
                tokio::select! {
                    _ = sender.closed() => return,
                    _ = heartbeat.tick() => if !send(&sender, Bytes::from_static(b": heartbeat\n\n"), event_limit).await { return; },
                    result = &mut read => match result { Ok(frame) => break frame, Err(_) => return },
                }
            };
            let Some(seq) = sequence(&frame.data) else {
                return;
            };
            if frame.kind == HostFrameKind::Snapshot {
                if seq < last || !emit(&sender, "snapshot", &frame.data, seq, event_limit).await {
                    return;
                }
                last = seq;
            } else if frame.kind == HostFrameKind::Event {
                if seq <= last {
                    continue;
                }
                if last.checked_add(1) != Some(seq) {
                    let Ok(HostFrame {
                        kind: HostFrameKind::Result,
                        data,
                    }) = self
                        .call(HostOperation::Snapshot, run_id.clone(), Value::Null, None)
                        .await
                    else {
                        return;
                    };
                    let Some(current) = sequence(&data) else {
                        return;
                    };
                    if current < last
                        || current < seq - 1
                        || !emit(&sender, "snapshot", &data, current, event_limit).await
                    {
                        return;
                    }
                    last = current;
                    if seq <= last {
                        continue;
                    }
                }
                if !emit(&sender, "event", &frame.data, seq, event_limit).await {
                    return;
                }
                last = seq;
            } else {
                return;
            }
        }
    }
}

fn sequence(data: &Value) -> Option<u64> {
    data.get("sequence")?.as_u64()
}
async fn send(sender: &mpsc::Sender<Bytes>, bytes: Bytes, limit: usize) -> bool {
    bytes.len() <= limit && matches!(timeout(WRITE_TIMEOUT, sender.send(bytes)).await, Ok(Ok(())))
}
async fn emit(
    sender: &mpsc::Sender<Bytes>,
    kind: &str,
    data: &Value,
    sequence: u64,
    limit: usize,
) -> bool {
    let Some(bytes) = encode_event(kind, data, sequence, limit) else {
        return false;
    };
    send(sender, bytes, limit).await
}

fn encode_event(kind: &str, data: &Value, sequence: u64, limit: usize) -> Option<Bytes> {
    use std::io::Write as _;

    let mut event = LimitedBuffer {
        data: Vec::new(),
        limit,
    };
    write!(&mut event, "event: {kind}\nid: {sequence}\ndata: ").ok()?;
    serde_json::to_writer(&mut event, data).ok()?;
    event.write_all(b"\n\n").ok()?;
    Some(Bytes::from(event.data))
}

struct LimitedBuffer {
    data: Vec<u8>,
    limit: usize,
}

impl std::io::Write for LimitedBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.data.len()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "buffer exceeds limit",
            ));
        }
        self.data.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct WriteDeadline<T> {
    inner: T,
    duration: Duration,
    deadline: Option<Pin<Box<tokio::time::Sleep>>>,
}
impl<T> WriteDeadline<T> {
    fn new(inner: T, duration: Duration) -> Self {
        Self {
            inner,
            duration,
            deadline: None,
        }
    }
}
impl<T: AsyncRead + Unpin> AsyncRead for WriteDeadline<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}
impl<T: AsyncWrite + Unpin> AsyncWrite for WriteDeadline<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match Pin::new(&mut self.inner).poll_write(cx, buf) {
            Poll::Ready(result) => {
                self.deadline = None;
                Poll::Ready(result)
            }
            Poll::Pending => {
                let duration = self.duration;
                let deadline = self
                    .deadline
                    .get_or_insert_with(|| Box::pin(tokio::time::sleep(duration)));
                if deadline.as_mut().poll(cx).is_ready() {
                    Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "HTTP write timed out",
                    )))
                } else {
                    Poll::Pending
                }
            }
        }
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

async fn serve_http<S>(
    socket: S,
    gateway: Arc<Gateway>,
    tls_enabled: bool,
    mut stop: watch::Receiver<bool>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(2))
        .max_buf_size(16 * 1024);
    let connection = builder.serve_connection(
        TokioIo::new(WriteDeadline::new(socket, WRITE_TIMEOUT)),
        service_fn(move |req| Arc::clone(&gateway).handle_with_transport(req, tls_enabled)),
    );
    tokio::pin!(connection);
    tokio::select! {
        _ = &mut connection => {},
        _ = stop.changed() => {
            connection.as_mut().graceful_shutdown();
            let _ = connection.await;
        }
    }
}

async fn serve_tcp(
    socket: TcpStream,
    gateway: Arc<Gateway>,
    tls: Option<tokio_rustls::TlsAcceptor>,
    stop: watch::Receiver<bool>,
) {
    if let Some(acceptor) = tls {
        if let Ok(Ok(socket)) = timeout(Duration::from_secs(5), acceptor.accept(socket)).await {
            serve_http(socket, gateway, true, stop).await;
        }
    } else {
        serve_http(socket, gateway, false, stop).await;
    }
}

async fn bind_resilient(
    addr: SocketAddr,
    state_path: &Path,
    tls: bool,
    delays: &[Duration],
) -> anyhow::Result<TcpListener> {
    transport::validate_listener(addr, tls)?;
    if addr.ip().is_unspecified() || addr.port() == 0 {
        bail!("FSQ_GATEWAY_LISTEN requires an explicit IP and non-zero port");
    }
    let previous = match std::fs::read_to_string(state_path) {
        Ok(value) => value
            .trim()
            .parse()
            .ok()
            .filter(|address: &SocketAddr| address.ip() == addr.ip()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(error)
                .with_context(|| format!("read gateway listen state {}", state_path.display()));
        }
    };
    if delays.is_empty() {
        bail!("listener retry delays must not be empty");
    }
    let parent = state_path
        .parent()
        .context("listen state requires a parent")?;
    let metadata = std::fs::metadata(parent)
        .with_context(|| format!("inspect gateway listen state parent {}", parent.display()))?;
    if !metadata.is_dir() || metadata.permissions().mode() & 0o077 != 0 {
        bail!("gateway listen state directory must be private (mode 0700)");
    }
    match std::fs::symlink_metadata(state_path) {
        Ok(metadata) if !metadata.file_type().is_file() => {
            bail!("FSQ_GATEWAY_LISTEN_STATE must be a regular file");
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspect gateway listen state {}", state_path.display()));
        }
    }
    const LAST_FALLBACK_PORT: u16 = 49367;
    let ports = std::iter::once(addr.port())
        .chain(previous.map(|address| address.port()))
        .chain(DEFAULT_LISTEN.port().saturating_add(1)..=LAST_FALLBACK_PORT);
    let mut seen = std::collections::BTreeSet::new();
    let mut conflicts = 0;
    for port in ports.filter(|port| seen.insert(*port)) {
        match TcpListener::bind(SocketAddr::new(addr.ip(), port)).await {
            Ok(listener) => {
                let address = listener.local_addr()?;
                transport::validate_listener(address, tls)?;
                write_listen_state(state_path, address)?;
                return Ok(listener);
            }
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                tokio::time::sleep(delays[conflicts.min(delays.len() - 1)]).await;
                conflicts += 1;
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("bind gateway {}", SocketAddr::new(addr.ip(), port)));
            }
        }
    }
    bail!(
        "no gateway port available in {}-{LAST_FALLBACK_PORT}",
        DEFAULT_LISTEN.port()
    )
}

fn write_listen_state(path: &Path, address: SocketAddr) -> anyhow::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;

    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .context("FSQ_GATEWAY_LISTEN_STATE requires an absolute path")?;
    if !parent.is_absolute() {
        bail!("FSQ_GATEWAY_LISTEN_STATE requires an absolute path");
    }
    let name = path
        .file_name()
        .context("listen state path needs a file name")?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .context("listen state clock precedes Unix epoch")?
        .as_nanos();
    let temporary = parent.join(format!(
        ".{}.{}.{nonce}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(format!("{address}\n").as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        std::fs::File::open(parent)?.sync_all()
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result.with_context(|| format!("publish gateway listen state {}", path.display()))
}

pub async fn run() -> anyhow::Result<()> {
    let profile = ResourceProfile::from_environment().map_err(anyhow::Error::msg)?;
    let socket = required("FSQ_GATEWAY_SOCKET")?;
    let principal = required("FSQ_GATEWAY_PRINCIPAL")?;
    if principal.len() > 64
        || !principal
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        bail!("invalid FSQ_GATEWAY_PRINCIPAL");
    }
    let token = required("FSQ_GATEWAY_TOKEN")?;
    let gateway = Arc::new(Gateway {
        socket: socket.into(),
        principal,
        token,
        profile,
        starts: Arc::new(Semaphore::new(HTTP_START_CONNECTIONS)),
    });
    let model_socket = std::env::var("FSQ_GATEWAY_MODEL_SOCKET").unwrap_or_default();
    let model_url = std::env::var("FSQ_GATEWAY_MODEL_URL").unwrap_or_default();
    if model_socket.is_empty() != model_url.is_empty() {
        bail!("FSQ_GATEWAY_MODEL_SOCKET and FSQ_GATEWAY_MODEL_URL must be configured together");
    }
    let (shutdown, _) = watch::channel(false);
    let mut tasks = JoinSet::new();
    if !model_socket.is_empty() {
        let url = validate_url(&model_url)?;
        let (listener, cleanup) = bind_model(Path::new(&model_socket))?;
        let owner = cleanup.owner;
        let token = std::env::var("FSQ_GATEWAY_MODEL_TOKEN").unwrap_or_default();
        let stop = shutdown.subscribe();
        let model_gateway = Arc::clone(&gateway);
        tasks.spawn(async move {
            let _cleanup = cleanup;
            if let Err(error) = serve_model(listener, url, token, stop, model_gateway, owner).await
            {
                eprintln!("model socket stopped: {error}");
            }
        });
    }
    let addr = std::env::var("FSQ_GATEWAY_LISTEN").unwrap_or_else(|_| DEFAULT_LISTEN.to_string());
    let cert = std::env::var("FSQ_GATEWAY_TLS_CERT").ok();
    let key = std::env::var("FSQ_GATEWAY_TLS_KEY").ok();
    let tls = transport::load_tls(cert.as_deref(), key.as_deref())?;
    let listener = match std::env::var_os("FSQ_GATEWAY_LISTEN_STATE") {
        Some(path) => {
            bind_resilient(
                addr.parse().context("invalid FSQ_GATEWAY_LISTEN")?,
                Path::new(&path),
                tls.is_some(),
                &[
                    Duration::from_millis(200),
                    Duration::from_millis(400),
                    Duration::from_millis(800),
                    Duration::from_millis(1600),
                ],
            )
            .await?
        }
        None => {
            let address = addr.parse().context("invalid FSQ_GATEWAY_LISTEN")?;
            transport::validate_listener(address, tls.is_some())?;
            TcpListener::bind(address).await?
        }
    };
    let capacity = Arc::new(Semaphore::new(64));
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let result = loop {
        tokio::select! {
            result = tokio::signal::ctrl_c() => break result.map_err(anyhow::Error::from),
            _ = terminate.recv() => break Ok(()),
            _ = tasks.join_next(), if !tasks.is_empty() => {},
            accepted = listener.accept() => {
                let (socket, _) = match accepted { Ok(value) => value, Err(error) => break Err(error.into()) };
                if let Ok(permit) = Arc::clone(&capacity).try_acquire_owned() {
                    let gateway = Arc::clone(&gateway);
                    let tls = tls.clone();
                    let stop = shutdown.subscribe();
                    tasks.spawn(async move {
                        let _permit = permit;
                        serve_tcp(socket, gateway, tls, stop).await;
                    });
                }
            }
        }
    };
    drop(listener);
    let _ = shutdown.send(true);
    if timeout(WRITE_TIMEOUT, async {
        while tasks.join_next().await.is_some() {}
    })
    .await
    .is_err()
    {
        tasks.shutdown().await;
    }
    result
}

fn required(name: &str) -> anyhow::Result<String> {
    let value = std::env::var(name).with_context(|| format!("{name} is required"))?;
    if value.is_empty() {
        bail!("{name} is required");
    }
    Ok(value)
}

fn validate_url(value: &str) -> anyhow::Result<url::Url> {
    let url = url::Url::parse(value)?;
    let loopback = url
        .host_str()
        .and_then(|host| host.trim_matches(['[', ']']).parse::<IpAddr>().ok())
        .is_some_and(|ip| ip.is_loopback());
    if !(url.scheme() == "https" || url.scheme() == "http" && loopback)
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        bail!("model URL must use HTTPS or loopback HTTP and contain no credentials or fragment");
    }
    Ok(url)
}

struct SocketCleanup {
    path: PathBuf,
    device: u64,
    inode: u64,
    owner: u32,
}
impl Drop for SocketCleanup {
    fn drop(&mut self) {
        if std::fs::symlink_metadata(&self.path)
            .is_ok_and(|m| m.dev() == self.device && m.ino() == self.inode)
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}
fn bind_model(path: &Path) -> anyhow::Result<(UnixListener, SocketCleanup)> {
    let parent = path
        .parent()
        .context("missing model socket parent")?
        .canonicalize()?;
    let directory = std::fs::metadata(&parent)?;
    if !directory.is_dir() || directory.mode() & 0o077 != 0 {
        bail!("model socket directory must be private (mode 0700)");
    }
    let path = parent.join(path.file_name().context("missing model socket name")?);
    let listener =
        UnixListener::bind(&path).context("bind model socket; inspect any existing path")?;
    let meta = std::fs::symlink_metadata(&path)?;
    let cleanup = SocketCleanup {
        path,
        device: meta.dev(),
        inode: meta.ino(),
        owner: meta.uid(),
    };
    if !meta.file_type().is_socket() || meta.uid() != directory.uid() {
        bail!("model socket and directory owner differ");
    }
    std::fs::set_permissions(&cleanup.path, std::fs::Permissions::from_mode(0o600))?;
    Ok((listener, cleanup))
}

async fn serve_model(
    listener: UnixListener,
    url: url::Url,
    token: String,
    mut stop: watch::Receiver<bool>,
    gateway: Arc<Gateway>,
    owner: u32,
) -> anyhow::Result<()> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .build()?;
    let forwarder = ModelForwarder {
        client,
        url,
        token,
        gateway: Some(gateway),
    };
    let capacity = Arc::new(Semaphore::new(8));
    let intake = Arc::new(Semaphore::new(16));
    let mut tasks = JoinSet::new();
    let result = loop {
        tokio::select! {
            _ = stop.changed() => break Ok(()),
            _ = tasks.join_next(), if !tasks.is_empty() => {},
            accepted = listener.accept() => {
                let (socket, _) = match accepted { Ok(value) => value, Err(error) => break Err(error.into()) };
                if !socket.peer_cred().is_ok_and(|credential| credential.uid() == owner) {
                    continue;
                }
                if let Ok(permit) = Arc::clone(&intake).try_acquire_owned() {
                    let forwarder = forwarder.clone();
                    let capacity = Arc::clone(&capacity);
                    tasks.spawn(classify_model_socket(socket, forwarder, permit, capacity));
                }
            }
        }
    };
    drop(listener);
    while tasks.join_next().await.is_some() {}
    result
}

async fn classify_model_socket(
    mut socket: UnixStream,
    forwarder: ModelForwarder,
    intake: OwnedSemaphorePermit,
    capacity: Arc<Semaphore>,
) {
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let mut first = [0u8; 1];
    if !matches!(
        timeout(Duration::from_secs(2), socket.read_exact(&mut first)).await,
        Ok(Ok(_))
    ) {
        return;
    }
    if first[0] == MODEL_IDENTITY_PING_PREFIX[0] {
        let _ = timeout(Duration::from_secs(2), async {
            let mut probe = [0u8; MODEL_IDENTITY_NONCE_BYTES + 2];
            socket.read_exact(&mut probe).await?;
            if probe[0] != MODEL_IDENTITY_PING_PREFIX[1]
                || probe[MODEL_IDENTITY_NONCE_BYTES + 1] != b'\n'
                || !probe[1..=MODEL_IDENTITY_NONCE_BYTES]
                    .iter()
                    .all(u8::is_ascii_hexdigit)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid identity probe",
                ));
            }
            socket.write_all(&probe[1..]).await
        })
        .await;
        return;
    }
    let Ok(permit) = capacity.try_acquire_owned() else {
        let reply = "{\"type\":\"error\",\"data\":{\"code\":\"unavailable\",\"message\":\"模型容量已占用，原请求可能仍在运行；请稍后查询。\",\"retryable\":false,\"recovery_required\":false,\"audit_reference\":null}}\n";
        let _ = timeout(WRITE_TIMEOUT, socket.write_all(reply.as_bytes())).await;
        return;
    };
    drop(intake);
    hold_model_slot_prefixed(socket, forwarder, permit, Some((first[0], deadline))).await;
}

#[cfg(test)]
async fn hold_model_slot(
    socket: UnixStream,
    client: reqwest::Client,
    url: url::Url,
    token: String,
    permit: OwnedSemaphorePermit,
    gateway: Option<Arc<Gateway>>,
) {
    let forwarder = ModelForwarder {
        client,
        url,
        token,
        gateway,
    };
    hold_model_slot_prefixed(socket, forwarder, permit, None).await;
}

async fn hold_model_slot_prefixed(
    socket: UnixStream,
    forwarder: ModelForwarder,
    permit: OwnedSemaphorePermit,
    prefix: Option<(u8, Instant)>,
) {
    if matches!(
        model_request_prefixed(socket, forwarder, prefix).await,
        Ok(true)
    ) {
        // shortcut: isolation is process-local until durable model reconciliation is connected.
        permit.forget();
    }
}

async fn model_allowed(gateway: &Gateway, deadline: Instant) -> bool {
    if gateway.profile == ResourceProfile::Diagnostic {
        return false;
    }
    matches!(
        timeout_at(
            deadline.min(Instant::now() + Duration::from_secs(2)),
            gateway.call(HostOperation::Runtime, String::new(), Value::Null, None)
        )
        .await,
        Ok(Ok(HostFrame { kind: HostFrameKind::Result, data }))
            if data.get("resource_status")
                .and_then(|value| serde_json::from_value::<HostResourceStatus>(value.clone()).ok())
                .is_some_and(|status| status.profile == gateway.profile && status.online_allowed)
    )
}

#[cfg(test)]
async fn model_request(
    socket: UnixStream,
    client: reqwest::Client,
    url: url::Url,
    token: String,
    gateway: Option<Arc<Gateway>>,
) -> anyhow::Result<bool> {
    let forwarder = ModelForwarder {
        client,
        url,
        token,
        gateway,
    };
    model_request_prefixed(socket, forwarder, None).await
}

async fn model_request_prefixed(
    socket: UnixStream,
    forwarder: ModelForwarder,
    prefix: Option<(u8, Instant)>,
) -> anyhow::Result<bool> {
    let ModelForwarder {
        client,
        url,
        token,
        gateway,
    } = forwarder;
    let mut socket = socket;
    let mut first = [0u8; 1];
    let intake_deadline = match prefix {
        Some((byte, deadline)) => {
            first[0] = byte;
            deadline
        }
        None => {
            let deadline = Instant::now() + REQUEST_TIMEOUT;
            timeout_at(deadline, socket.read_exact(&mut first)).await??;
            deadline
        }
    };
    let (mut reader, body, model_deadline, request_limit, response_limit, model_ids) =
        if first[0] == MODEL_BUDGET_PREFIX[0] {
            let mut separator = [0u8; 1];
            timeout_at(intake_deadline, socket.read_exact(&mut separator)).await??;
            if separator[0] != MODEL_BUDGET_PREFIX[1] {
                bail!("invalid model version prefix");
            }
            let mut length = [0u8; 4];
            timeout_at(intake_deadline, socket.read_exact(&mut length)).await??;
            let header_len = u32::from_be_bytes(length) as usize;
            if header_len == 0 || header_len > MODEL_BUDGET_HEADER_BYTES {
                bail!("model budget header exceeds limit");
            }
            let mut header = vec![0; header_len];
            timeout_at(intake_deadline, socket.read_exact(&mut header)).await??;
            let budget: ModelBudget = serde_json::from_slice(&header)?;
            let max_item_bytes = ResourceLimits::default().max_item_bytes;
            if !valid_id(&budget.call_id)
                || !valid_id(&budget.trace_id)
                || [&budget.call_id, &budget.trace_id]
                    .into_iter()
                    .any(|id| !id.is_ascii() || id.trim() != id.as_str())
                || budget.max_request_bytes == 0
                || budget.max_request_bytes > max_item_bytes
                || budget.max_response_bytes == 0
                || budget.max_response_bytes > max_item_bytes
            {
                bail!("invalid model budget");
            }
            let now = Instant::now();
            let clock = claw_platform::resource::read_boot_clock()?;
            let remaining = budget
                .deadline_uptime_ms
                .checked_sub(clock.uptime_ms)
                .and_then(|remaining| {
                    remaining.checked_sub(claw_platform::resource::BootClock::PRECISION_MS)
                })
                .filter(|remaining| *remaining > 0)
                .context("model deadline expired")?
                .min(ORDINARY_TIMEOUT_MS);
            if budget.boot_id != clock.boot_id {
                bail!("model deadline belongs to another boot");
            }
            let deadline = now
                .checked_add(Duration::from_millis(remaining))
                .context("invalid model deadline")?
                .min(intake_deadline);
            timeout_at(deadline, socket.read_exact(&mut length)).await??;
            let body_len = u32::from_be_bytes(length) as usize;
            if body_len == 0 || body_len > budget.max_request_bytes {
                bail!("model body exceeds limit");
            }
            let mut body = vec![0; body_len];
            timeout_at(deadline, socket.read_exact(&mut body)).await??;
            let body: Value = serde_json::from_slice(&body)?;
            if body.is_null() {
                bail!("missing model body");
            }
            (
                BufReader::new(socket),
                body,
                deadline,
                budget.max_request_bytes,
                budget.max_response_bytes,
                Some((budget.call_id, budget.trace_id)),
            )
        } else {
            let mut reader = BufReader::new(socket);
            let mut bytes = vec![first[0]];
            if first[0] != b'\n' {
                bytes.extend_from_slice(
                    &timeout_at(
                        intake_deadline,
                        read_frame(&mut reader, HOST_FRAME_BYTES - 1),
                    )
                    .await??,
                );
            }
            let frame: Value = serde_json::from_slice(&bytes)?;
            if frame.get("version").and_then(Value::as_u64) != Some(1) {
                bail!("invalid model version");
            }
            let body = frame
                .get("body")
                .filter(|body| !body.is_null())
                .cloned()
                .context("missing model body")?;
            (
                reader,
                body,
                intake_deadline,
                HOST_FRAME_BYTES,
                HOST_FRAME_BYTES,
                None,
            )
        };
    if let Some(gateway) = gateway.as_deref()
        && !model_allowed(gateway, model_deadline).await
    {
        let reply = HostFrame {
            kind: HostFrameKind::Error,
            data: json!({"code":"unavailable","message":"服务组限制未验证，模型调用已暂停；仍可进行只读诊断。","retryable":false,"recovery_required":false,"audit_reference":null}),
        };
        let mut bytes = serde_json::to_vec(&reply)?;
        bytes.push(b'\n');
        timeout(WRITE_TIMEOUT, reader.get_mut().write_all(&bytes)).await??;
        return Ok(false);
    }
    let request_timeout = model_deadline
        .saturating_duration_since(Instant::now())
        .min(REQUEST_TIMEOUT);
    if request_timeout.is_zero() {
        bail!("model deadline expired");
    }
    let mut encoded = LimitedBuffer {
        data: Vec::new(),
        limit: request_limit,
    };
    serde_json::to_writer(&mut encoded, &body)?;
    let mut request = client
        .post(url)
        .header(hyper::header::CONTENT_TYPE, "application/json")
        .header(hyper::header::ACCEPT_ENCODING, "identity")
        .body(encoded.data)
        .timeout(request_timeout);
    if let Some((call_id, trace_id)) = model_ids {
        request = request
            .header("x-claw-call-id", call_id)
            .header("x-claw-trace-id", trace_id);
    }
    if !token.is_empty() {
        request = request.bearer_auth(token);
    }
    let upstream = async {
        let mut response = request.send().await?;
        if !response.status().is_success() {
            bail!("provider request failed");
        }
        let unsupported_encoding = response
            .headers()
            .get_all(hyper::header::CONTENT_ENCODING)
            .iter()
            .any(|value| {
                value
                    .to_str()
                    .map(|encoding| !encoding.trim().eq_ignore_ascii_case("identity"))
                    .unwrap_or(true)
            });
        if unsupported_encoding {
            bail!("unsupported model content encoding");
        }
        let max_response_length = u64::try_from(response_limit)?;
        if response
            .content_length()
            .is_some_and(|length| length > max_response_length)
        {
            bail!("model response too large");
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if chunk.len() > response_limit.saturating_sub(bytes.len()) {
                bail!("model response too large");
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok::<Value, anyhow::Error>(serde_json::from_slice(&bytes)?)
    };
    let mut extra = [0u8; 1];
    tokio::pin!(upstream);
    let result = if let Some(gateway) = gateway.as_deref() {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;
        loop {
            tokio::select! {
                _ = reader.read(&mut extra) => return Ok(true),
                result = &mut upstream => break result,
                _ = interval.tick() => {
                    if !model_allowed(gateway, model_deadline).await {
                        return Ok(true);
                    }
                }
            }
        }
    } else {
        tokio::select! { _ = reader.read(&mut extra) => return Ok(true), result = &mut upstream => result }
    };
    let uncertain = result.is_err();
    let (kind, data) = match result {
        Ok(data) => (HostFrameKind::Result, data),
        Err(_) => (
            HostFrameKind::Error,
            json!({"code":"unavailable","message":"模型未能返回完整结果，后台工作可能仍在运行。","retryable":false,"recovery_required":false,"audit_reference":null}),
        ),
    };
    let written = async {
        let wire_limit = response_limit.saturating_add(128).min(HOST_FRAME_BYTES);
        let mut reply = serde_json::to_vec(&HostFrame { kind, data })?;
        reply.push(b'\n');
        if reply.len() > wire_limit {
            reply = serde_json::to_vec(&HostFrame {
                kind: HostFrameKind::Error,
                data: json!({"code":"unavailable","message":"模型响应超过字节上限。","retryable":false,"recovery_required":false,"audit_reference":null}),
            })?;
            reply.push(b'\n');
            if reply.len() > wire_limit {
                bail!("model response frame exceeds limit");
            }
        }
        timeout(WRITE_TIMEOUT, reader.get_mut().write_all(&reply)).await??;
        Ok::<(), anyhow::Error>(())
    }
    .await;
    if uncertain {
        return Ok(true);
    }
    written?;
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn listener_fixture() -> (tokio::sync::MutexGuard<'static, ()>, PathBuf, PathBuf) {
        static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let guard = TEST_LOCK.lock().await;
        let directory = std::env::temp_dir().join(format!(
            "claw-listener-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        let state = directory.join("listen");
        (guard, directory, state)
    }

    #[tokio::test]
    async fn listener_falls_back_and_publishes_actual_private_address() {
        let (_guard, directory, state) = listener_fixture().await;
        let occupied = TcpListener::bind(DEFAULT_LISTEN).await.unwrap();
        let listener = bind_resilient(DEFAULT_LISTEN, &state, false, &[Duration::ZERO])
            .await
            .unwrap();
        assert_eq!(
            listener.local_addr().unwrap(),
            SocketAddr::new(DEFAULT_LISTEN.ip(), 49272)
        );
        assert_eq!(
            std::fs::read_to_string(&state).unwrap().trim(),
            listener.local_addr().unwrap().to_string()
        );
        assert_eq!(
            std::fs::metadata(&state).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(
            std::fs::read_dir(&directory)
                .unwrap()
                .all(|entry| entry.unwrap().file_name() == "listen")
        );
        drop(occupied);
        drop(listener);
        std::fs::remove_file(&state).unwrap();
        std::fs::remove_dir(&directory).unwrap();
    }

    #[tokio::test]
    async fn listener_reuses_last_successful_port() {
        let (_guard, directory, state) = listener_fixture().await;
        let previous = SocketAddr::new(DEFAULT_LISTEN.ip(), 49274);
        std::fs::write(&state, format!("{previous}\n")).unwrap();
        let configured = SocketAddr::new(DEFAULT_LISTEN.ip(), 49273);
        let occupied = TcpListener::bind(configured).await.unwrap();
        let listener = bind_resilient(configured, &state, false, &[Duration::ZERO])
            .await
            .unwrap();
        assert_eq!(listener.local_addr().unwrap(), previous);
        drop(occupied);
        drop(listener);
        std::fs::remove_file(&state).unwrap();
        std::fs::remove_dir(&directory).unwrap();
    }

    #[tokio::test]
    async fn listener_reports_exhausted_port_range() {
        let (_guard, directory, state) = listener_fixture().await;
        let mut occupied = Vec::new();
        for port in DEFAULT_LISTEN.port()..=49367 {
            match TcpListener::bind((DEFAULT_LISTEN.ip(), port)).await {
                Ok(listener) => occupied.push(listener),
                Err(error) if error.kind() == io::ErrorKind::AddrInUse => {}
                Err(error) => panic!("listener fixture failed: {error}"),
            }
        }
        let error = bind_resilient(DEFAULT_LISTEN, &state, false, &[Duration::ZERO])
            .await
            .unwrap_err();
        assert!(error.to_string().contains("no gateway port available"));
        assert!(!state.exists());
        drop(occupied);
        std::fs::remove_dir(&directory).unwrap();
    }

    #[tokio::test]
    async fn listener_rejects_invalid_address_without_scanning() {
        let (_guard, directory, state) = listener_fixture().await;
        let error = bind_resilient(
            "192.0.2.1:49271".parse().unwrap(),
            &state,
            false,
            &[Duration::ZERO],
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("loopback"));
        assert!(!state.exists());
        std::fs::remove_dir(&directory).unwrap();
    }

    #[tokio::test]
    async fn listener_does_not_retry_non_conflict_bind_errors() {
        let (_guard, directory, state) = listener_fixture().await;
        let error = bind_resilient("192.0.2.1:49271".parse().unwrap(), &state, false, &[])
            .await
            .unwrap_err();
        assert!(error.to_string().contains("loopback"));
        assert!(!state.exists());
        let error = bind_resilient(
            "192.168.1.20:49271".parse().unwrap(),
            &state,
            true,
            &[Duration::ZERO],
        )
        .await
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("bind gateway 192.168.1.20:49271")
        );
        assert!(!state.exists());
        let error =
            write_listen_state(&directory.join("missing/listen"), DEFAULT_LISTEN).unwrap_err();
        assert!(error.to_string().contains("publish gateway listen state"));
        std::fs::remove_dir(&directory).unwrap();
    }

    #[tokio::test]
    async fn listener_rejects_non_regular_state_without_overwriting_it() {
        let (_guard, directory, state) = listener_fixture().await;
        let target = directory.join("target");
        std::fs::write(&target, "keep\n").unwrap();
        std::os::unix::fs::symlink(&target, &state).unwrap();
        let error = bind_resilient(DEFAULT_LISTEN, &state, false, &[Duration::ZERO])
            .await
            .unwrap_err();
        assert!(error.to_string().contains("must be a regular file"));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep\n");
        std::fs::remove_file(&state).unwrap();
        std::fs::remove_file(&target).unwrap();
        std::fs::remove_dir(&directory).unwrap();
    }

    #[tokio::test]
    async fn listener_rejects_public_state_directory() {
        let (_guard, directory, state) = listener_fixture().await;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).unwrap();
        let error = bind_resilient(DEFAULT_LISTEN, &state, false, &[Duration::ZERO])
            .await
            .unwrap_err();
        assert!(error.to_string().contains("must be private"));
        assert!(!state.exists());
        std::fs::remove_dir(&directory).unwrap();
    }

    #[tokio::test]
    async fn bundled_console_requires_basic_and_sets_browser_security_headers() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let gateway = Arc::new(Gateway {
            socket: PathBuf::from("/tmp/claw-gateway-console-test.sock"),
            principal: "trusted".into(),
            token: "secret".into(),
            profile: ResourceProfile::Diagnostic,
            starts: Arc::new(Semaphore::new(HTTP_START_CONNECTIONS)),
        });
        let server_gateway = Arc::clone(&gateway);
        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let (socket, _) = listener.accept().await.unwrap();
                let gateway = Arc::clone(&server_gateway);
                http1::Builder::new()
                    .serve_connection(
                        TokioIo::new(socket),
                        service_fn(move |request| Arc::clone(&gateway).handle(request)),
                    )
                    .await
                    .unwrap();
            }
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://{address}");
        let unauthorized = client
            .get(format!("{base}/"))
            .header(hyper::header::CONNECTION, "close")
            .send()
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            unauthorized.headers()[hyper::header::WWW_AUTHENTICATE],
            "Basic realm=\"claw-gateway\", charset=\"UTF-8\""
        );

        for (path, content_type, marker) in [
            (
                "/",
                "text/html; charset=utf-8",
                "<title>FSQ-Claw Gateway</title>",
            ),
            (
                "/app.js",
                "text/javascript; charset=utf-8",
                "microduck health",
            ),
            ("/styles.css", "text/css; charset=utf-8", "--background"),
        ] {
            let response = client
                .get(format!("{base}{path}"))
                .basic_auth("trusted", Some("secret"))
                .header(hyper::header::CONNECTION, "close")
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response.headers()[hyper::header::CONTENT_TYPE],
                content_type
            );
            assert_eq!(response.headers()[hyper::header::CACHE_CONTROL], "no-store");
            assert_eq!(
                response.headers()[hyper::header::CONTENT_SECURITY_POLICY],
                "default-src 'none'; base-uri 'none'; connect-src 'self'; img-src 'self' data: blob:; media-src 'self' blob:; script-src 'self'; style-src 'self'; font-src 'self'; form-action 'self'; frame-ancestors 'none'"
            );
            assert!(response.text().await.unwrap().contains(marker));
        }
        server.await.unwrap();
    }

    #[test]
    fn retry_after_is_only_present_for_retryable_429() {
        for (status, data, expected) in [
            (
                StatusCode::TOO_MANY_REQUESTS,
                json!({"retryable": true}),
                Some("1"),
            ),
            (
                StatusCode::TOO_MANY_REQUESTS,
                json!({"retryable": false}),
                None,
            ),
            (
                StatusCode::TOO_MANY_REQUESTS,
                json!({"retryable": "true"}),
                None,
            ),
            (StatusCode::TOO_MANY_REQUESTS, json!({"retryable": 1}), None),
            (
                StatusCode::TOO_MANY_REQUESTS,
                json!({"retryable": null}),
                None,
            ),
            (
                StatusCode::TOO_MANY_REQUESTS,
                json!({"error": {"retryable": true}}),
                None,
            ),
            (StatusCode::TOO_MANY_REQUESTS, json!({}), None),
            (StatusCode::OK, json!({"retryable": true}), None),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"retryable": true}),
                None,
            ),
        ] {
            let reply = response(status, data.clone());
            assert_eq!(reply.status(), status);
            assert_eq!(
                reply
                    .headers()
                    .get(hyper::header::RETRY_AFTER)
                    .map(|value| value.to_str().unwrap()),
                expected,
                "status={status}, data={data}"
            );
        }
    }

    #[test]
    fn reception_budget_includes_clock_sampling_time() {
        let clock = claw_platform::resource::BootClock {
            boot_id: "boot".into(),
            uptime_ms: 20_000,
        };
        let budget = budget_at_receipt(clock, Duration::from_millis(125), ResourceProfile::Full)
            .expect("valid budget");
        assert_eq!(budget.received_uptime_ms, 19_874);
        assert_eq!(budget.deadline_uptime_ms, 54_874);
        assert_eq!(budget.resource_profile, ResourceProfile::Full);
        let early_clock = claw_platform::resource::BootClock {
            boot_id: "boot".into(),
            uptime_ms: 10,
        };
        assert!(
            budget_at_receipt(
                early_clock,
                Duration::from_millis(10),
                ResourceProfile::Full
            )
            .is_none()
        );
    }

    #[tokio::test]
    async fn forwards_host_request_and_preserves_error() {
        let name = format!(
            "claw-gateway-test-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        );
        let path = std::env::temp_dir().join(name);
        let control_path = control_socket_path(&path).expect("control socket path");
        let listener = UnixListener::bind(&control_path).expect("backend socket");
        let backend = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.expect("backend connection");
            let mut reader = BufReader::new(socket);
            let data = read_frame(&mut reader, HOST_REQUEST_BYTES)
                .await
                .expect("request frame");
            let request: HostRequest = serde_json::from_slice(&data).expect("request JSON");
            assert_eq!(request.version, HOST_PROTOCOL_VERSION);
            assert_eq!(request.principal, "trusted");
            assert_eq!(request.op, HostOperation::Confirm);
            assert_eq!(request.run_id, "run-1");
            assert_eq!(request.body["sequence"], 2);
            reader.get_mut().write_all(b"{\"type\":\"error\",\"data\":{\"code\":\"conflict\",\"message\":\"stale\"}}\n").await.expect("reply");
        });
        let gateway = Gateway {
            socket: path.clone(),
            principal: "trusted".into(),
            token: "secret".into(),
            profile: ResourceProfile::Diagnostic,
            starts: Arc::new(Semaphore::new(HTTP_START_CONNECTIONS)),
        };
        let reply = gateway
            .call(
                HostOperation::Confirm,
                "run-1".into(),
                json!({"approved":true,"snapshot_fingerprint":"fp","sequence":2}),
                None,
            )
            .await
            .expect("host call");
        assert_eq!(reply.kind, HostFrameKind::Error);
        assert_eq!(error_status(&reply.data), StatusCode::CONFLICT);
        assert_eq!(reply.data["message"], "stale");
        backend.await.expect("backend task");
        std::fs::remove_file(control_path).expect("remove test socket");
    }

    #[tokio::test]
    async fn http_oversized_body_and_envelope_return_413_before_host_io() {
        use futures::FutureExt;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut rejected = Vec::new();
        for target_bytes in [
            HOST_REQUEST_BYTES - 1,
            HOST_REQUEST_BYTES,
            HOST_REQUEST_BYTES + 1,
        ] {
            let mut body = json!({
                "thread_id":"size-thread", "request_id":"size-request",
                "user_message":"", "snapshot_fingerprint":"fp",
            });
            let overhead = serde_json::to_vec(&body).unwrap().len();
            body["user_message"] = json!("x".repeat(target_bytes - overhead));
            let bytes = serde_json::to_vec(&body).unwrap();
            assert_eq!(bytes.len(), target_bytes);
            rejected.push(bytes);
        }
        // Escaping and Base64 are part of the transport cost, even when the source fits.
        let escaped = "\n\"\\中".repeat(HOST_REQUEST_BYTES / 8);
        assert!(escaped.len() < HOST_REQUEST_BYTES);
        let escaped = serde_json::to_vec(&json!({"user_message": escaped})).unwrap();
        assert!(escaped.len() > HOST_REQUEST_BYTES);
        rejected.push(escaped);
        let encoded = "AAAA".repeat(HOST_REQUEST_BYTES / 6);
        assert!(2 * (encoded.len() / 4 * 3) < HOST_REQUEST_BYTES);
        let images = serde_json::to_vec(&json!({"input_parts": [
            {"type":"image_base64", "mime_type":"image/png", "data":encoded},
            {"type":"image_base64", "mime_type":"image/png", "data":encoded},
        ]}))
        .unwrap();
        assert!(images.len() > HOST_REQUEST_BYTES);
        rejected.push(images);
        let http_requests = rejected.len() * 2 + 5;

        let path = std::env::temp_dir().join(format!(
            "claw-gateway-size-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let backend = UnixListener::bind(&path).unwrap();
        let gateway = Arc::new(Gateway {
            socket: path.clone(),
            principal: "trusted".into(),
            token: "secret".into(),
            profile: ResourceProfile::Diagnostic,
            starts: Arc::new(Semaphore::new(HTTP_START_CONNECTIONS)),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let chunked_seen = Arc::new(AtomicUsize::new(0));
        let server_chunked = Arc::clone(&chunked_seen);
        let server_gateway = Arc::clone(&gateway);
        let mut server = tokio::spawn(async move {
            for _ in 0..http_requests {
                let (socket, _) = listener.accept().await.unwrap();
                let gateway = Arc::clone(&server_gateway);
                let chunked = Arc::clone(&server_chunked);
                http1::Builder::new()
                    .serve_connection(
                        TokioIo::new(socket),
                        service_fn(move |request: Request<Incoming>| {
                            if request
                                .headers()
                                .get(hyper::header::TRANSFER_ENCODING)
                                .is_some_and(|value| value == "chunked")
                            {
                                chunked.fetch_add(1, Ordering::SeqCst);
                            }
                            Arc::clone(&gateway).handle(request)
                        }),
                    )
                    .await
                    .unwrap();
            }
        });
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let mut backend_task = None;
        let exercise = async {
            let mut results = Vec::new();
            for chunked in [false, true] {
                for bytes in &rejected {
                    let payload = if chunked {
                        reqwest::Body::wrap_stream(futures::stream::iter(
                            bytes
                                .chunks(4096)
                                .map(|chunk| Ok::<_, io::Error>(Bytes::copy_from_slice(chunk)))
                                .collect::<Vec<_>>(),
                        ))
                    } else {
                        reqwest::Body::from(bytes.clone())
                    };
                    let response = client
                        .post(format!("http://{address}/v1/runs"))
                        .bearer_auth("secret")
                        .header(hyper::header::CONNECTION, "close")
                        .body(payload)
                        .send()
                        .await?;
                    let status = response.status();
                    let data: Value = response.json().await?;
                    results.push((bytes.len(), status, data));
                    anyhow::ensure!(
                        backend.accept().now_or_never().is_none(),
                        "oversized request connected to host"
                    );
                }
            }
            let backend_connections = Arc::clone(&connections);
            backend_task = Some(tokio::spawn(async move {
                for _ in 0..7 {
                    let (socket, _) = backend.accept().await.unwrap();
                    backend_connections.fetch_add(1, Ordering::SeqCst);
                    let mut reader = BufReader::new(socket);
                    let bytes = read_frame(&mut reader, HOST_REQUEST_BYTES).await.unwrap();
                    let request: HostRequestV2 = serde_json::from_slice(&bytes).unwrap();
                    assert_eq!(request.principal, "trusted");
                    assert_eq!(request.op, HostOperation::Start);
                    let reply = json!({"type":"result", "data":{
                        "run_id":"original", "request_id":request.body["request_id"],
                        "request_bytes":bytes.len(),
                    }});
                    reader
                        .get_mut()
                        .write_all(format!("{reply}\n").as_bytes())
                        .await
                        .unwrap();
                }
            }));
            for chunked in [false, true] {
                for target_bytes in [HOST_REQUEST_BYTES - 1, HOST_REQUEST_BYTES] {
                    let mut bytes = serde_json::to_vec(&json!({
                        "thread_id":"size-thread", "request_id":"small-request",
                        "user_message":"bounded request", "snapshot_fingerprint":"fp",
                    }))?;
                    bytes.resize(target_bytes, b' ');
                    let payload = if chunked {
                        reqwest::Body::wrap_stream(futures::stream::iter(
                            bytes
                                .chunks(4096)
                                .map(|chunk| Ok::<_, io::Error>(Bytes::copy_from_slice(chunk)))
                                .collect::<Vec<_>>(),
                        ))
                    } else {
                        reqwest::Body::from(bytes)
                    };
                    let response = client
                        .post(format!("http://{address}/v1/runs"))
                        .bearer_auth("secret")
                        .header(hyper::header::CONNECTION, "close")
                        .body(payload)
                        .send()
                        .await?;
                    anyhow::ensure!(
                        response.status() == StatusCode::OK,
                        "legal padded HTTP body was rejected"
                    );
                    let reply: Value = response.json().await?;
                    anyhow::ensure!(
                        reply["request_id"] == "small-request",
                        "request identity changed"
                    );
                }
            }
            let response = client
                .post(format!("http://{address}/v1/runs"))
                .bearer_auth("secret")
                .header(hyper::header::CONNECTION, "close")
                .json(&json!({
                    "thread_id":"size-thread", "request_id":"small-request",
                    "user_message":"bounded request", "snapshot_fingerprint":"fp",
                }))
                .send()
                .await?;
            anyhow::ensure!(
                response.status() == StatusCode::OK,
                "small request was rejected after saturation"
            );
            anyhow::ensure!(
                response.json::<Value>().await?["run_id"] == "original",
                "small reply missing"
            );

            let budget = budget_at_receipt(
                claw_platform::resource::read_boot_clock()?,
                Duration::ZERO,
                ResourceProfile::Diagnostic,
            )
            .ok_or_else(|| anyhow::anyhow!("test reception budget unavailable"))?;
            for frame_bytes in [
                HOST_REQUEST_BYTES - 1,
                HOST_REQUEST_BYTES,
                HOST_REQUEST_BYTES + 1,
            ] {
                let mut body = json!({
                    "thread_id":"size-thread", "request_id":"frame-request",
                    "user_message":"", "snapshot_fingerprint":"fp",
                });
                let overhead = serde_json::to_vec(&HostRequestV2 {
                    version: HOST_BUDGET_PROTOCOL_VERSION,
                    principal: "trusted".into(),
                    op: HostOperation::Start,
                    run_id: String::new(),
                    body: body.clone(),
                    budget: budget.clone(),
                })?
                .len()
                    + 1;
                body["user_message"] = json!("x".repeat(frame_bytes - overhead));
                let reply = gateway
                    .call(
                        HostOperation::Start,
                        String::new(),
                        body,
                        Some(budget.clone()),
                    )
                    .await;
                if frame_bytes > HOST_REQUEST_BYTES {
                    let error = reply
                        .err()
                        .ok_or_else(|| anyhow::anyhow!("oversized frame reached host"))?;
                    anyhow::ensure!(
                        error.to_string().contains("request frame exceeds limit"),
                        "wrong oversized frame error"
                    );
                } else {
                    let reply = reply?;
                    anyhow::ensure!(
                        reply.data["request_bytes"] == frame_bytes,
                        "complete frame cost differs"
                    );
                    anyhow::ensure!(
                        reply.data["request_id"] == "frame-request",
                        "frame identity changed"
                    );
                }
            }
            Ok::<_, anyhow::Error>(results)
        }
        .await;
        let server_result = timeout(Duration::from_secs(5), &mut server).await;
        if server_result.is_err() {
            server.abort();
            let _ = server.await;
        }
        let backend_result = if let Some(mut task) = backend_task {
            let result = timeout(Duration::from_secs(5), &mut task).await;
            if result.is_err() {
                task.abort();
                let _ = task.await;
            }
            Some(result)
        } else {
            None
        };
        std::fs::remove_file(path).unwrap();
        let results =
            exercise.expect("all transport cases should complete after worker settlement");
        assert!(matches!(server_result, Ok(Ok(()))), "{server_result:?}");
        assert!(
            matches!(backend_result, Some(Ok(Ok(())))),
            "{backend_result:?}"
        );
        assert_eq!(connections.load(Ordering::SeqCst), 7);
        assert_eq!(chunked_seen.load(Ordering::SeqCst), rejected.len() + 2);
        for (bytes, status, data) in results {
            assert_eq!(
                status,
                StatusCode::PAYLOAD_TOO_LARGE,
                "body={bytes}, {data}"
            );
            assert_eq!(data["code"], "invalid_request");
            assert_eq!(data["retryable"], false);
            assert_eq!(data["request_not_admitted"], true);
            assert_eq!(data["payload_limit"]["limit_bytes"], HOST_REQUEST_BYTES);
            assert_eq!(data["payload_limit"]["encoding"], "utf8_json");
            if bytes > HOST_REQUEST_BYTES {
                assert_eq!(data["payload_limit"]["layer"], "http_body");
                assert!(data["payload_limit"]["encoded_bytes"].is_null());
            } else {
                assert_eq!(data["payload_limit"]["layer"], "host_frame");
                assert!(
                    data["payload_limit"]["encoded_bytes"].as_u64().unwrap()
                        > HOST_REQUEST_BYTES as u64
                );
            }
            assert!(data["message"].as_str().unwrap().contains("262144"));
            assert!(data["message"].as_str().unwrap().contains("未提交到宿主"));
        }
    }

    #[tokio::test]
    async fn http_auth_and_control_requests_preserve_original_run() {
        let path = std::env::temp_dir().join(format!(
            "claw-gateway-control-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let control_path = control_socket_path(&path).unwrap();
        let backend = UnixListener::bind(&control_path).unwrap();
        let gateway = Arc::new(Gateway {
            socket: path,
            principal: "trusted".into(),
            token: "secret".into(),
            profile: ResourceProfile::Diagnostic,
            starts: Arc::new(Semaphore::new(HTTP_START_CONNECTIONS)),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..8 {
                let (socket, _) = listener.accept().await.unwrap();
                let gateway = Arc::clone(&gateway);
                http1::Builder::new()
                    .serve_connection(
                        TokioIo::new(socket),
                        service_fn(move |request| Arc::clone(&gateway).handle(request)),
                    )
                    .await
                    .unwrap();
            }
        });
        let mut reply = Vec::new();
        for auth in [
            "Bearer wrong",
            "bearer Secret",
            "Basic secret",
            "Bearer  secret",
            "Bearer ",
        ] {
            let mut unauthorized = tokio::net::TcpStream::connect(address).await.unwrap();
            unauthorized
                .write_all(format!("POST /v1/runs/original/ack HTTP/1.1\r\nHost: local\r\nAuthorization: {auth}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes())
                .await
                .unwrap();
            reply.clear();
            timeout(Duration::from_secs(2), unauthorized.read_to_end(&mut reply))
                .await
                .unwrap()
                .unwrap();
            assert!(
                String::from_utf8_lossy(&reply).starts_with("HTTP/1.1 401"),
                "{auth}"
            );
        }
        assert!(
            timeout(Duration::from_millis(100), backend.accept())
                .await
                .is_err()
        );

        let backend_task = tokio::spawn(async move {
            for (op, expected) in [
                (
                    HostOperation::Confirm,
                    json!({"approved":true,"snapshot_fingerprint":"fp","sequence":7}),
                ),
                (HostOperation::Cancel, json!({"reason":"stop"})),
                (HostOperation::Ack, Value::Null),
            ] {
                let (socket, _) = backend.accept().await.unwrap();
                let mut reader = BufReader::new(socket);
                let frame = read_frame(&mut reader, HOST_REQUEST_BYTES).await.unwrap();
                let request: HostRequest = serde_json::from_slice(&frame).unwrap();
                assert_eq!(request.principal, "trusted");
                assert_eq!(request.op, op);
                assert_eq!(request.run_id, "original");
                assert_eq!(request.body, expected);
                let data = if op == HostOperation::Confirm {
                    json!({
                        "thread_id":"thread", "request_id":"request", "trace_id":"trace",
                        "snapshot_fingerprint":"fp", "run_id":"original",
                        "agent_id":"agent", "replay":false
                    })
                } else {
                    Value::Null
                };
                reader
                    .get_mut()
                    .write_all(format!("{}\n", json!({"type":"result","data":data})).as_bytes())
                    .await
                    .unwrap();
            }
        });
        for (scheme, action, body) in [
            (
                "bearer",
                "confirm",
                "{\"approved\":true,\"snapshot_fingerprint\":\"fp\",\"sequence\":7}",
            ),
            ("BEARER", "cancel", "{\"reason\":\"stop\"}"),
            ("bEaReR", "ack", ""),
        ] {
            let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
            stream
                .write_all(format!(
                    "POST /v1/runs/original/{action} HTTP/1.1\r\nHost: local\r\nAuthorization: {scheme} secret\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ).as_bytes())
                .await
                .unwrap();
            reply.clear();
            timeout(Duration::from_secs(2), stream.read_to_end(&mut reply))
                .await
                .unwrap()
                .unwrap();
            assert!(String::from_utf8_lossy(&reply).starts_with("HTTP/1.1 200"));
            if action == "confirm" {
                assert!(String::from_utf8_lossy(&reply).contains("\"run_id\":\"original\""));
            }
        }
        backend_task.await.unwrap();
        server.await.unwrap();
        std::fs::remove_file(control_path).unwrap();
    }

    #[tokio::test]
    async fn skill_preview_http_uses_authenticated_ordinary_socket_without_a_task_budget() {
        let directory = std::env::temp_dir().join(format!(
            "claw-preview-http-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("runtime.sock");
        let backend = UnixListener::bind(&path).unwrap();
        let control = UnixListener::bind(control_socket_path(&path).unwrap()).unwrap();
        let gateway = Arc::new(Gateway {
            socket: path,
            principal: "trusted".into(),
            token: "secret".into(),
            profile: ResourceProfile::Diagnostic,
            starts: Arc::new(Semaphore::new(HTTP_START_CONNECTIONS)),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut server = tokio::spawn(async move {
            for _ in 0..3 {
                let (socket, _) = timeout(Duration::from_secs(5), listener.accept())
                    .await
                    .unwrap()
                    .unwrap();
                let gateway = gateway.clone();
                http1::Builder::new()
                    .serve_connection(
                        TokioIo::new(socket),
                        service_fn(move |request| gateway.clone().handle(request)),
                    )
                    .await
                    .unwrap();
            }
        });
        async fn send(address: std::net::SocketAddr, auth: &str, body: &str) -> String {
            let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
            stream.write_all(format!("POST /v1/skills/preview HTTP/1.1\r\nHost: local\r\nAuthorization: {auth}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            let mut bytes = Vec::new();
            timeout(Duration::from_secs(5), stream.read_to_end(&mut bytes))
                .await
                .unwrap()
                .unwrap();
            String::from_utf8(bytes).unwrap()
        }
        let body =
            r#"{"agent_id":"default-agent","invocations":[{"skill":"inspect","arguments":{}}]}"#;
        assert!(
            send(address, "Bearer wrong", body)
                .await
                .starts_with("HTTP/1.1 401")
        );
        assert!(
            send(
                address,
                "Bearer secret",
                r#"{"agent_id":"default-agent","invocations":[],"force":true}"#
            )
            .await
            .starts_with("HTTP/1.1 400")
        );
        assert!(
            timeout(Duration::from_millis(25), backend.accept())
                .await
                .is_err()
        );
        let mut backend_task = tokio::spawn(async move {
            let (socket, _) = timeout(Duration::from_secs(5), backend.accept())
                .await
                .unwrap()
                .unwrap();
            let mut reader = BufReader::new(socket);
            let bytes = read_frame(&mut reader, HOST_REQUEST_BYTES).await.unwrap();
            let request: HostRequest = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(request.version, HOST_PROTOCOL_VERSION);
            assert_eq!(request.op, HostOperation::SkillPreview);
            assert_eq!(request.principal, "trusted");
            assert!(request.run_id.is_empty());
            assert_eq!(request.body, serde_json::from_str::<Value>(body).unwrap());
            reader.get_mut().write_all(b"{\"type\":\"result\",\"data\":{\"plan_fingerprint\":\"fixed-plan\",\"invocations\":[]}}\n").await.unwrap();
        });
        let reply = send(address, "Bearer secret", body).await;
        assert!(reply.starts_with("HTTP/1.1 200"));
        assert!(reply.contains("fixed-plan"));
        assert!(
            timeout(Duration::from_millis(25), control.accept())
                .await
                .is_err()
        );
        for task in [&mut server, &mut backend_task] {
            match timeout(Duration::from_secs(5), &mut *task).await {
                Ok(joined) => joined.unwrap(),
                Err(_) => {
                    task.abort();
                    let _ = task.await;
                    panic!("preview test task did not finish");
                }
            }
        }
        drop(control);
        std::fs::remove_file(directory.join("runtime.sock")).unwrap();
        std::fs::remove_file(control_socket_path(&directory.join("runtime.sock")).unwrap())
            .unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[tokio::test]
    async fn runtime_storage_query_is_opt_in_and_preserves_host_results() {
        let path = std::env::temp_dir().join(format!(
            "claw-gateway-storage-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let control_path = control_socket_path(&path).unwrap();
        let backend = UnixListener::bind(&control_path).unwrap();
        let backend_task = tokio::spawn(async move {
            for index in 0..6 {
                let (stream, _) = backend.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let bytes = read_frame(&mut stream, HOST_REQUEST_BYTES).await.unwrap();
                let request: HostRequest = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(request.op, HostOperation::Runtime);
                assert_eq!(request.body["resource_profile"], "diagnostic");
                assert_eq!(
                    request.body.get("include_storage").and_then(Value::as_bool),
                    (index >= 2).then_some(true)
                );
                let frame = match index {
                    2 => json!({"type":"result","data":{
                        "snapshot_fingerprint":"fp", "thread_id":"thread",
                        "storage_status":{"graph_database_bytes":123}
                    }}),
                    4 => json!({"type":"error","data":{
                        "code":"io", "message":"storage scan failed"
                    }}),
                    5 => json!({"type":"result","data":{
                        "mode":"storage_recovery", "reconciliation_required":true,
                        "storage_diagnostic":{"errors":[]}
                    }}),
                    _ => json!({"type":"result","data":{
                        "snapshot_fingerprint":"fp", "thread_id":"thread"
                    }}),
                };
                stream
                    .get_mut()
                    .write_all(format!("{frame}\n").as_bytes())
                    .await
                    .unwrap();
            }
        });
        let gateway = Arc::new(Gateway {
            socket: path,
            principal: "trusted".into(),
            token: "secret".into(),
            profile: ResourceProfile::Diagnostic,
            starts: Arc::new(Semaphore::new(HTTP_START_CONNECTIONS)),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..6 {
                let (socket, _) = listener.accept().await.unwrap();
                let gateway = Arc::clone(&gateway);
                http1::Builder::new()
                    .serve_connection(
                        TokioIo::new(socket),
                        service_fn(move |request| Arc::clone(&gateway).handle(request)),
                    )
                    .await
                    .unwrap();
            }
        });
        let targets = [
            "/v1/runtime",
            "/v1/runtime?storage=0",
            "/v1/runtime?other=x&storage=1",
            "/v1/runtime?storage=1",
            "/v1/runtime?storage=1",
            "/v1/runtime?storage=1",
        ];
        for (index, target) in targets.iter().enumerate() {
            let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
            stream
                .write_all(
                    format!("GET {target} HTTP/1.1\r\nHost: local\r\nAuthorization: Bearer secret\r\nConnection: close\r\n\r\n")
                        .as_bytes(),
                )
                .await
                .unwrap();
            let mut bytes = Vec::new();
            timeout(Duration::from_secs(5), stream.read_to_end(&mut bytes))
                .await
                .unwrap()
                .unwrap();
            let reply = String::from_utf8(bytes).unwrap();
            if index == 4 {
                assert!(reply.starts_with("HTTP/1.1 502"), "{reply}");
                assert!(reply.contains("\"code\":\"io\""));
                assert!(reply.contains("storage scan failed"));
            } else {
                assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
                match index {
                    0 | 1 => assert!(!reply.contains("storage_status")),
                    2 => assert!(reply.contains("\"graph_database_bytes\":123")),
                    3 => assert!(reply.contains("\"storage_status\":null")),
                    5 => {
                        assert!(reply.contains("\"mode\":\"storage_recovery\""));
                        assert!(!reply.contains("storage_status"));
                    }
                    _ => unreachable!(),
                }
            }
        }
        backend_task.await.unwrap();
        server.await.unwrap();
        std::fs::remove_file(control_path).unwrap();
    }

    #[tokio::test]
    async fn forwards_start_with_v2_reception_budget() {
        let path = std::env::temp_dir().join(format!(
            "claw-gateway-budget-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let listener = UnixListener::bind(&path).expect("backend socket");
        let backend = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.expect("backend connection");
            let mut reader = BufReader::new(socket);
            let data = read_frame(&mut reader, HOST_REQUEST_BYTES)
                .await
                .expect("request frame");
            let request: HostRequestV2 = serde_json::from_slice(&data).expect("request JSON");
            assert_eq!(request.version, HOST_BUDGET_PROTOCOL_VERSION);
            assert_eq!(request.op, HostOperation::Start);
            assert_eq!(request.budget.received_uptime_ms, 100);
            assert_eq!(request.budget.deadline_uptime_ms, 35_100);
            reader
                .get_mut()
                .write_all(b"{\"type\":\"result\",\"data\":{}}\n")
                .await
                .expect("reply");
        });
        let gateway = Gateway {
            socket: path.clone(),
            principal: "trusted".into(),
            token: "secret".into(),
            profile: ResourceProfile::Diagnostic,
            starts: Arc::new(Semaphore::new(HTTP_START_CONNECTIONS)),
        };
        let budget = HostBudget {
            boot_id: "boot".into(),
            received_uptime_ms: 100,
            deadline_uptime_ms: 35_100,
            resource_profile: ResourceProfile::Diagnostic,
        };
        assert_eq!(
            gateway
                .call(HostOperation::Start, String::new(), json!({}), Some(budget))
                .await
                .expect("host call")
                .kind,
            HostFrameKind::Result
        );
        backend.await.expect("backend task");
        std::fs::remove_file(path).expect("remove test socket");
    }

    #[tokio::test]
    async fn thirty_two_incomplete_starts_leave_http_control_available() {
        let path = std::env::temp_dir().join(format!(
            "claw-gateway-admission-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let control_path = control_socket_path(&path).unwrap();
        let ordinary_backend = UnixListener::bind(&path).unwrap();
        let backend = UnixListener::bind(&control_path).unwrap();
        let backend_task = tokio::spawn(async move {
            let (stream, _) = backend.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let request = read_frame(&mut stream, HOST_REQUEST_BYTES).await.unwrap();
            let request: HostRequest = serde_json::from_slice(&request).unwrap();
            assert_eq!(request.op, HostOperation::Runtime);
            stream
                .get_mut()
                .write_all(b"{\"type\":\"result\",\"data\":{\"mode\":\"storage_recovery\",\"reconciliation_required\":true,\"storage_diagnostic\":{\"errors\":[]}}}\n")
                .await
                .unwrap();
        });
        let gateway = Arc::new(Gateway {
            socket: path.clone(),
            principal: "trusted".into(),
            token: "secret".into(),
            profile: ResourceProfile::Diagnostic,
            starts: Arc::new(Semaphore::new(HTTP_START_CONNECTIONS)),
        });
        let starts = Arc::clone(&gateway.starts);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    result = listener.accept() => {
                        let (socket, _) = result.unwrap();
                        let gateway = Arc::clone(&gateway);
                        connections.spawn(async move {
                            let _ = http1::Builder::new().serve_connection(
                                TokioIo::new(socket),
                                service_fn(move |request| Arc::clone(&gateway).handle(request)),
                            ).await;
                        });
                    }
                    Some(_) = connections.join_next(), if !connections.is_empty() => {}
                }
            }
        });
        let start = b"POST /v1/runs HTTP/1.1\r\nHost: local\r\nAuthorization: Bearer secret\r\nContent-Length: 1\r\n\r\n";
        let mut stalled = Vec::new();
        for _ in 0..HTTP_START_CONNECTIONS {
            let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
            stream.write_all(start).await.unwrap();
            stalled.push(stream);
        }
        timeout(Duration::from_secs(5), async {
            while starts.available_permits() != 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("all start slots must be held");
        let mut excess = tokio::net::TcpStream::connect(address).await.unwrap();
        excess.write_all(start).await.unwrap();
        let mut reply = Vec::new();
        timeout(Duration::from_secs(3), excess.read_to_end(&mut reply))
            .await
            .expect("excess start should be rejected")
            .unwrap();
        assert!(String::from_utf8_lossy(&reply).starts_with("HTTP/1.1 429"));
        assert!(String::from_utf8_lossy(&reply).contains("\"retryable\":true"));
        assert!(
            String::from_utf8_lossy(&reply)
                .to_ascii_lowercase()
                .contains("\r\nretry-after: 1\r\n")
        );
        assert!(
            timeout(Duration::from_millis(100), ordinary_backend.accept())
                .await
                .is_err(),
            "rejected starts must not reach the host"
        );
        assert!(
            String::from_utf8_lossy(&reply)
                .to_lowercase()
                .contains("connection: close")
        );
        reply.clear();
        let mut control = tokio::net::TcpStream::connect(address).await.unwrap();
        control.write_all(b"GET /v1/runtime HTTP/1.1\r\nHost: local\r\nAuthorization: Bearer secret\r\nConnection: close\r\n\r\n").await.unwrap();
        timeout(Duration::from_secs(3), control.read_to_end(&mut reply))
            .await
            .expect("control request should remain available")
            .unwrap();
        assert!(String::from_utf8_lossy(&reply).starts_with("HTTP/1.1 200"));
        assert!(String::from_utf8_lossy(&reply).contains("\"mode\":\"storage_recovery\""));
        backend_task.await.unwrap();
        drop(stalled);
        server.abort();
        let _ = server.await;
        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(control_path).unwrap();
    }

    #[tokio::test]
    async fn heartbeat_preserves_partial_frame() {
        let (mut host, stream) = UnixStream::pair().expect("socket pair");
        let gateway = Gateway {
            socket: PathBuf::new(),
            principal: "p".into(),
            token: "s".into(),
            profile: ResourceProfile::Diagnostic,
            starts: Arc::new(Semaphore::new(HTTP_START_CONNECTIONS)),
        };
        let (sender, mut receiver) = mpsc::channel(8);
        let task = tokio::spawn(async move {
            gateway
                .stream_events(
                    BufReader::new(stream),
                    "run".into(),
                    (
                        encode_event("snapshot", &json!({"sequence":0}), 0, 4096)
                            .expect("snapshot fits"),
                        0,
                    ),
                    sender,
                    EventStreamLimits {
                        heartbeat_interval: Duration::from_millis(20),
                        event_limit: 4096,
                    },
                )
                .await;
        });
        assert!(
            String::from_utf8_lossy(&receiver.recv().await.expect("snapshot"))
                .contains("event: snapshot")
        );
        host.write_all(b"{\"type\":\"event\",\"data\":{")
            .await
            .expect("partial frame");
        assert_eq!(
            receiver.recv().await.expect("heartbeat"),
            Bytes::from_static(b": heartbeat\n\n")
        );
        host.write_all(b"\"sequence\":1}}\n")
            .await
            .expect("rest of frame");
        let event = timeout(Duration::from_secs(1), async {
            loop {
                let bytes = receiver.recv().await.expect("event stream");
                if bytes.starts_with(b"event: event") {
                    break bytes;
                }
            }
        })
        .await
        .expect("event timeout");
        assert!(String::from_utf8_lossy(&event).contains("id: 1"));
        drop(receiver);
        timeout(Duration::from_secs(1), task)
            .await
            .expect("stream should close")
            .expect("task");
    }

    #[tokio::test]
    async fn event_gap_refreshes_original_run_before_emitting_later_events() {
        let path = std::env::temp_dir().join(format!(
            "claw-gateway-gap-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let control_path = control_socket_path(&path).unwrap();
        let listener = UnixListener::bind(&control_path).unwrap();
        let backend = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let frame = read_frame(&mut reader, HOST_REQUEST_BYTES).await.unwrap();
            let request: HostRequest = serde_json::from_slice(&frame).unwrap();
            assert_eq!(request.op, HostOperation::Snapshot);
            assert_eq!(request.run_id, "run-1");
            reader
                .get_mut()
                .write_all(b"{\"type\":\"result\",\"data\":{\"sequence\":2}}\n")
                .await
                .unwrap();
        });
        let gateway = Gateway {
            socket: path,
            principal: "trusted".into(),
            token: "secret".into(),
            profile: ResourceProfile::Diagnostic,
            starts: Arc::new(Semaphore::new(HTTP_START_CONNECTIONS)),
        };
        let (mut host, stream) = UnixStream::pair().unwrap();
        let (sender, mut receiver) = mpsc::channel(8);
        let task = tokio::spawn(async move {
            gateway
                .stream_events(
                    BufReader::new(stream),
                    "run-1".into(),
                    (
                        encode_event("snapshot", &json!({"sequence":0}), 0, 4096).unwrap(),
                        0,
                    ),
                    sender,
                    EventStreamLimits {
                        heartbeat_interval: Duration::from_secs(15),
                        event_limit: 4096,
                    },
                )
                .await;
        });
        host.write_all(
            b"{\"type\":\"event\",\"data\":{\"sequence\":3}}\n\
              {\"type\":\"event\",\"data\":{\"sequence\":3}}\n\
              {\"type\":\"event\",\"data\":{\"sequence\":4}}\n\
              {\"type\":\"snapshot\",\"data\":{\"sequence\":4,\"ack_required\":false}}\n\
              {\"type\":\"event\",\"data\":{\"sequence\":5}}\n",
        )
        .await
        .unwrap();
        for (kind, sequence) in [
            ("snapshot", 0),
            ("snapshot", 2),
            ("event", 3),
            ("event", 4),
            ("snapshot", 4),
            ("event", 5),
        ] {
            let bytes = timeout(Duration::from_secs(2), receiver.recv())
                .await
                .expect("event timeout")
                .expect("event stream");
            let event = String::from_utf8_lossy(&bytes);
            assert!(
                event.starts_with(&format!("event: {kind}\nid: {sequence}\ndata: ")),
                "unexpected event: {event}"
            );
        }
        drop(host);
        timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        backend.await.unwrap();
        std::fs::remove_file(control_path).unwrap();
    }

    #[tokio::test]
    async fn oversized_event_frame_closes_subscription() {
        let (mut host, stream) = UnixStream::pair().unwrap();
        let gateway = Gateway {
            socket: PathBuf::new(),
            principal: "p".into(),
            token: "s".into(),
            profile: ResourceProfile::Diagnostic,
            starts: Arc::new(Semaphore::new(HTTP_START_CONNECTIONS)),
        };
        let (sender, mut receiver) = mpsc::channel(1);
        let task = tokio::spawn(async move {
            gateway
                .stream_events(
                    BufReader::new(stream),
                    "run".into(),
                    (
                        encode_event("snapshot", &json!({"sequence":0}), 0, 128).unwrap(),
                        0,
                    ),
                    sender,
                    EventStreamLimits {
                        heartbeat_interval: Duration::from_secs(15),
                        event_limit: 128,
                    },
                )
                .await;
        });
        receiver.recv().await.expect("initial snapshot");
        host.write_all(
            format!(
                "{{\"type\":\"event\",\"data\":{{\"sequence\":1,\"text\":\"{}\"}}}}\n",
                "x".repeat(256)
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        assert!(
            timeout(Duration::from_secs(1), receiver.recv())
                .await
                .unwrap()
                .is_none()
        );
        task.await.unwrap();
    }

    #[tokio::test]
    async fn model_rejects_redirect_with_valid_json() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("upstream listener");
        let address = listener.local_addr().expect("upstream address");
        let upstream = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("upstream connection");
            let mut bytes = [0; 4096];
            assert!(socket.read(&mut bytes).await.expect("request") > 0);
            socket
                .write_all(
                    b"HTTP/1.1 302 Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                )
                .await
                .expect("response");
        });
        let (mut client, server) = UnixStream::pair().expect("model socket pair");
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("client");
        let task = tokio::spawn(model_request(
            server,
            http,
            validate_url(&format!("http://{address}/model")).expect("url"),
            String::new(),
            None,
        ));
        client
            .write_all(b"{\"version\":1,\"body\":{}}\n")
            .await
            .expect("model request");
        let reply: HostFrame<Value> = serde_json::from_slice(
            &read_frame(&mut BufReader::new(client), HOST_FRAME_BYTES)
                .await
                .expect("reply"),
        )
        .expect("reply JSON");
        assert_eq!(reply.kind, HostFrameKind::Error);
        assert_eq!(reply.data["code"], "unavailable");
        assert!(task.await.expect("model task").expect("model request"));
        upstream.await.expect("upstream task");
    }

    #[tokio::test]
    async fn identity_ping_does_not_need_a_model_slot_or_contact_upstream() {
        let (mut client, server) = UnixStream::pair().unwrap();
        let capacity = Arc::new(Semaphore::new(0));
        let intake = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
        let gateway = Arc::new(Gateway {
            socket: PathBuf::new(),
            principal: "operator".into(),
            token: "secret".into(),
            profile: ResourceProfile::Diagnostic,
            starts: Arc::new(Semaphore::new(HTTP_START_CONNECTIONS)),
        });
        let task = tokio::spawn(classify_model_socket(
            server,
            ModelForwarder {
                client: reqwest::Client::new(),
                url: validate_url("http://127.0.0.1:1/model").unwrap(),
                token: String::new(),
                gateway: Some(gateway),
            },
            intake,
            Arc::clone(&capacity),
        ));
        let nonce = b"1234567890abcdef1234567890abcdef\n";
        client.write_all(MODEL_IDENTITY_PING_PREFIX).await.unwrap();
        client.write_all(nonce).await.unwrap();
        let mut reply = [0; MODEL_IDENTITY_NONCE_BYTES + 1];
        timeout(Duration::from_secs(1), client.read_exact(&mut reply))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&reply, nonce);
        task.await.unwrap();
        assert_eq!(capacity.available_permits(), 0);
    }

    #[tokio::test]
    async fn classified_model_requests_preserve_v1_and_v2_frames() {
        let clock = claw_platform::resource::read_boot_clock().unwrap();
        let budget = json!({
            "call_id":"call","trace_id":"trace","boot_id":clock.boot_id,
            "deadline_uptime_ms":clock.uptime_ms + 5_000,
            "max_request_bytes":4096,"max_response_bytes":4096
        });
        for frame in [
            b"{\"version\":1,\"body\":{}}\n".to_vec(),
            model_v2_frame(&budget, b"{}"),
        ] {
            let (mut client, server) = UnixStream::pair().unwrap();
            let capacity = Arc::new(Semaphore::new(1));
            let intake = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
            let gateway = Arc::new(Gateway {
                socket: PathBuf::new(),
                principal: "operator".into(),
                token: "secret".into(),
                profile: ResourceProfile::Diagnostic,
                starts: Arc::new(Semaphore::new(HTTP_START_CONNECTIONS)),
            });
            let task = tokio::spawn(classify_model_socket(
                server,
                ModelForwarder {
                    client: reqwest::Client::new(),
                    url: validate_url("http://127.0.0.1:1/model").unwrap(),
                    token: String::new(),
                    gateway: Some(gateway),
                },
                intake,
                Arc::clone(&capacity),
            ));
            client.write_all(&frame).await.unwrap();
            let reply = read_frame(&mut BufReader::new(client), HOST_FRAME_BYTES)
                .await
                .unwrap();
            let reply: HostFrame<Value> = serde_json::from_slice(&reply).unwrap();
            assert_eq!(reply.kind, HostFrameKind::Error);
            assert_eq!(reply.data["code"], "unavailable");
            task.await.unwrap();
            assert_eq!(capacity.available_permits(), 1);
        }
    }

    #[tokio::test]
    async fn model_headers_come_only_from_the_v2_budget() {
        let clock = claw_platform::resource::read_boot_clock().unwrap();
        let budget = json!({
            "call_id":"Call-123", "trace_id":"Trace_456", "boot_id":clock.boot_id,
            "deadline_uptime_ms":clock.uptime_ms + 10_000,
            "max_request_bytes":4096, "max_response_bytes":4096
        });
        let body = br#"{"call_id":"body-call","trace_id":"body-trace"}"#;
        for (frame, has_budget) in [
            (b"{\"version\":1,\"body\":{\"call_id\":\"body-call\",\"trace_id\":\"body-trace\"}}\n".to_vec(), false),
            (model_v2_frame(&budget, body), true),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let upstream = tokio::spawn(async move {
                let (socket, _) = timeout(Duration::from_secs(5), listener.accept())
                    .await
                    .expect("upstream connection timeout")
                    .unwrap();
                let mut reader = BufReader::new(socket);
                let mut call_ids = Vec::new();
                let mut trace_ids = Vec::new();
                let mut content_length = None;
                loop {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).await.unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':') {
                        let value = value.trim();
                        if name.eq_ignore_ascii_case("x-claw-call-id") {
                            call_ids.push(value.to_string());
                        } else if name.eq_ignore_ascii_case("x-claw-trace-id") {
                            trace_ids.push(value.to_string());
                        } else if name.eq_ignore_ascii_case("content-length") {
                            content_length = Some(value.parse::<usize>().unwrap());
                        }
                    }
                }
                let mut body = vec![0; content_length.expect("content length")];
                reader.read_exact(&mut body).await.unwrap();
                let body: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(body["call_id"], "body-call");
                assert_eq!(body["trace_id"], "body-trace");
                if has_budget {
                    assert_eq!(call_ids, vec!["Call-123".to_string()]);
                    assert_eq!(trace_ids, vec!["Trace_456".to_string()]);
                } else {
                    assert!(call_ids.is_empty());
                    assert!(trace_ids.is_empty());
                }
                reader
                    .get_mut()
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                    .await
                    .unwrap();
            });
            let (mut client, server) = UnixStream::pair().unwrap();
            let task = tokio::spawn(model_request(
                server,
                reqwest::Client::new(),
                validate_url(&format!("http://{address}/model")).unwrap(),
                String::new(),
                None,
            ));
            client.write_all(&frame).await.unwrap();
            let reply = timeout(
                Duration::from_secs(5),
                read_frame(&mut BufReader::new(client), HOST_FRAME_BYTES),
            )
            .await
            .expect("model response timeout")
            .unwrap();
            assert_eq!(
                serde_json::from_slice::<HostFrame<Value>>(&reply).unwrap().kind,
                HostFrameKind::Result
            );
            assert!(!timeout(Duration::from_secs(5), task).await.unwrap().unwrap().unwrap());
            timeout(Duration::from_secs(5), upstream).await.unwrap().unwrap();
        }
    }

    #[tokio::test]
    async fn ambiguous_model_ids_do_not_reach_upstream() {
        let clock = claw_platform::resource::read_boot_clock().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url =
            validate_url(&format!("http://{}/model", listener.local_addr().unwrap())).unwrap();
        for (call_id, trace_id) in [
            (" call", "trace"),
            ("call ", "trace"),
            ("call", " trace"),
            ("call", "trace "),
            ("调用", "trace"),
            ("call", "追踪"),
        ] {
            let budget = json!({
                "call_id":call_id, "trace_id":trace_id, "boot_id":clock.boot_id,
                "deadline_uptime_ms":clock.uptime_ms + 30_000,
                "max_request_bytes":4096, "max_response_bytes":4096
            });
            let (mut client, server) = UnixStream::pair().unwrap();
            let task = tokio::spawn(model_request(
                server,
                reqwest::Client::new(),
                url.clone(),
                String::new(),
                None,
            ));
            client
                .write_all(&model_v2_frame(&budget, b"{}"))
                .await
                .unwrap();
            assert!(
                timeout(Duration::from_secs(2), task)
                    .await
                    .unwrap()
                    .unwrap()
                    .is_err()
            );
            assert!(
                timeout(Duration::from_millis(100), listener.accept())
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn model_rejects_large_or_encoded_responses_before_reading_body() {
        for headers in [
            b"HTTP/1.1 200 OK\r\nContent-Length: 257\r\n\r\n".as_slice(),
            b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 2\r\n\r\n".as_slice(),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let (release, wait) = tokio::sync::oneshot::channel();
            let upstream = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 4096];
                assert!(socket.read(&mut request).await.unwrap() > 0);
                socket.write_all(headers).await.unwrap();
                // Never send the body: rejection must occur from the headers.
                let _ = wait.await;
            });
            let (mut client, server) = UnixStream::pair().unwrap();
            let http = reqwest::Client::builder()
                .no_gzip()
                .no_brotli()
                .no_deflate()
                .no_zstd()
                .build()
                .unwrap();
            let task = tokio::spawn(model_request(
                server,
                http,
                validate_url(&format!("http://{address}/model")).unwrap(),
                String::new(),
                None,
            ));
            let clock = claw_platform::resource::read_boot_clock().unwrap();
            let budget = json!({
                "call_id":"call-1","trace_id":"trace-1","boot_id":clock.boot_id,
                "deadline_uptime_ms":clock.uptime_ms + 5_000,
                "max_request_bytes":4096,"max_response_bytes":256
            });
            client
                .write_all(&model_v2_frame(&budget, b"{}"))
                .await
                .unwrap();
            let reply = timeout(
                Duration::from_secs(2),
                read_frame(&mut BufReader::new(client), HOST_FRAME_BYTES),
            )
            .await
            .expect("the body must not be needed")
            .unwrap();
            assert_eq!(
                serde_json::from_slice::<HostFrame<Value>>(&reply)
                    .unwrap()
                    .kind,
                HostFrameKind::Error
            );
            assert!(task.await.unwrap().unwrap());
            release.send(()).unwrap();
            upstream.await.unwrap();
        }
    }

    #[tokio::test]
    async fn model_limits_chunked_response_before_appending() {
        for length in [256, 257] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let upstream = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 4096];
                assert!(socket.read(&mut request).await.unwrap() > 0);
                let body = format!("{{\"payload\":\"{}\"}}", "x".repeat(length - 14));
                assert_eq!(body.len(), length);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                    body.len(),
                    body
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            });
            let (mut client, server) = UnixStream::pair().unwrap();
            let task = tokio::spawn(model_request(
                server,
                reqwest::Client::new(),
                validate_url(&format!("http://{address}/model")).unwrap(),
                String::new(),
                None,
            ));
            let clock = claw_platform::resource::read_boot_clock().unwrap();
            let budget = json!({
                "call_id":"call-1","trace_id":"trace-1","boot_id":clock.boot_id,
                "deadline_uptime_ms":clock.uptime_ms + 5_000,
                "max_request_bytes":4096,"max_response_bytes":256
            });
            client
                .write_all(&model_v2_frame(&budget, b"{}"))
                .await
                .unwrap();
            let reply = read_frame(&mut BufReader::new(client), HOST_FRAME_BYTES)
                .await
                .unwrap();
            let kind = serde_json::from_slice::<HostFrame<Value>>(&reply)
                .unwrap()
                .kind;
            if length == 256 {
                assert_eq!(kind, HostFrameKind::Result);
                assert!(!task.await.unwrap().unwrap());
            } else {
                assert_eq!(kind, HostFrameKind::Error);
                assert!(task.await.unwrap().unwrap());
            }
            upstream.await.unwrap();
        }
    }

    #[tokio::test]
    async fn disconnect_cancels_model_request() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("upstream listener");
        let address = listener.local_addr().expect("upstream address");
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (cancelled_tx, cancelled_rx) = tokio::sync::oneshot::channel();
        let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();
        let upstream = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("upstream connection");
            let mut bytes = [0; 4096];
            let count = socket.read(&mut bytes).await.expect("upstream request");
            assert!(count > 0);
            started_tx.send(()).expect("notify request");
            loop {
                if socket.read(&mut bytes).await.expect("upstream read") == 0 {
                    break;
                }
            }
            cancelled_tx.send(()).expect("notify cancellation");
            finish_rx.await.expect("release simulated work");
        });
        let (mut client, server) = UnixStream::pair().expect("model socket pair");
        let capacity = Arc::new(Semaphore::new(1));
        let permit = Arc::clone(&capacity)
            .try_acquire_owned()
            .expect("model slot");
        let task = tokio::spawn(hold_model_slot(
            server,
            reqwest::Client::new(),
            validate_url(&format!("http://{address}/model")).expect("url"),
            String::new(),
            permit,
            None,
        ));
        client
            .write_all(b"{\"version\":1,\"body\":{}}\n")
            .await
            .expect("model request");
        timeout(Duration::from_secs(3), started_rx)
            .await
            .expect("upstream start timeout")
            .expect("upstream started");
        drop(client);
        timeout(Duration::from_secs(3), task)
            .await
            .expect("model task timeout")
            .expect("model task");
        timeout(Duration::from_secs(3), cancelled_rx)
            .await
            .expect("upstream cancellation timeout")
            .expect("cancellation observed");
        assert_eq!(capacity.available_permits(), 0);
        assert!(Arc::clone(&capacity).try_acquire_owned().is_err());
        finish_tx.send(()).expect("finish simulated work");
        timeout(Duration::from_secs(3), upstream)
            .await
            .expect("upstream work timeout")
            .expect("upstream task");
        assert_eq!(capacity.available_permits(), 0);
    }

    #[tokio::test]
    async fn model_deadline_closes_upstream_and_retains_uncertain_slot() {
        let clock = claw_platform::resource::read_boot_clock().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (closed_tx, closed_rx) = tokio::sync::oneshot::channel();
        let upstream = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = [0; 4096];
            assert!(socket.read(&mut bytes).await.unwrap() > 0);
            started_tx.send(()).unwrap();
            while socket.read(&mut bytes).await.unwrap() != 0 {}
            closed_tx.send(()).unwrap();
        });
        let (mut client, server) = UnixStream::pair().unwrap();
        let capacity = Arc::new(Semaphore::new(1));
        let permit = Arc::clone(&capacity).try_acquire_owned().unwrap();
        let task = tokio::spawn(hold_model_slot(
            server,
            reqwest::Client::new(),
            validate_url(&format!("http://{address}/model")).unwrap(),
            String::new(),
            permit,
            None,
        ));
        let budget = json!({
            "call_id":"call-1", "trace_id":"trace-1", "boot_id":clock.boot_id,
            "deadline_uptime_ms":clock.uptime_ms + 2_000,
            "max_request_bytes":4096, "max_response_bytes":4096
        });
        client
            .write_all(&model_v2_frame(&budget, b"{}"))
            .await
            .unwrap();
        timeout(Duration::from_secs(3), started_rx)
            .await
            .unwrap()
            .unwrap();
        let response = timeout(
            Duration::from_secs(6),
            read_frame(&mut BufReader::new(client), HOST_FRAME_BYTES),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<HostFrame<Value>>(&response)
                .unwrap()
                .kind,
            HostFrameKind::Error
        );
        timeout(Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap();
        timeout(Duration::from_secs(3), closed_rx)
            .await
            .unwrap()
            .unwrap();
        upstream.await.unwrap();
        assert_eq!(capacity.available_permits(), 0);
    }

    #[tokio::test]
    async fn completed_model_request_returns_its_slot() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("upstream listener");
        let address = listener.local_addr().expect("upstream address");
        let upstream = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("upstream connection");
            let mut bytes = [0; 4096];
            assert!(socket.read(&mut bytes).await.expect("request") > 0);
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .await
                .expect("response");
        });
        let (mut client, server) = UnixStream::pair().expect("model socket pair");
        let capacity = Arc::new(Semaphore::new(1));
        let permit = Arc::clone(&capacity)
            .try_acquire_owned()
            .expect("model slot");
        let task = tokio::spawn(hold_model_slot(
            server,
            reqwest::Client::new(),
            validate_url(&format!("http://{address}/model")).expect("url"),
            String::new(),
            permit,
            None,
        ));
        client
            .write_all(b"{\"version\":1,\"body\":{}}\n")
            .await
            .expect("model request");
        let frame = read_frame(&mut BufReader::new(client), HOST_FRAME_BYTES)
            .await
            .expect("reply");
        assert_eq!(
            serde_json::from_slice::<HostFrame<Value>>(&frame)
                .expect("frame JSON")
                .kind,
            HostFrameKind::Result
        );
        task.await.expect("model task");
        upstream.await.expect("upstream task");
        assert_eq!(capacity.available_permits(), 1);
    }

    #[tokio::test]
    async fn model_v2_checks_boot_deadline_and_byte_limits() {
        let clock = claw_platform::resource::read_boot_clock().expect("boot clock");
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("upstream listener");
        let address = listener.local_addr().expect("upstream address");
        let upstream = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("upstream connection");
            let mut bytes = [0; 4096];
            assert!(socket.read(&mut bytes).await.expect("request") > 0);
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .await
                .expect("response");
        });
        let (mut client, server) = UnixStream::pair().expect("model socket pair");
        let task = tokio::spawn(model_request(
            server,
            reqwest::Client::new(),
            validate_url(&format!("http://{address}/model")).expect("url"),
            String::new(),
            None,
        ));
        let budget = json!({
            "call_id":"call-1","trace_id":"trace-1","boot_id":clock.boot_id,
            "deadline_uptime_ms":clock.uptime_ms + 5_000,
            "max_request_bytes":4096,"max_response_bytes":4096
        });
        let frame = model_v2_frame(&budget, b"{}");
        client.write_all(&frame).await.expect("model request");
        let reply = read_frame(&mut BufReader::new(client), HOST_FRAME_BYTES)
            .await
            .expect("model response");
        assert_eq!(
            serde_json::from_slice::<HostFrame<Value>>(&reply)
                .expect("frame JSON")
                .kind,
            HostFrameKind::Result
        );
        assert!(!task.await.expect("model task").expect("model request"));
        upstream.await.expect("upstream task");

        let (mut client, server) = UnixStream::pair().expect("model socket pair");
        let task = tokio::spawn(model_request(
            server,
            reqwest::Client::new(),
            validate_url(&format!("http://{address}/model")).expect("url"),
            String::new(),
            None,
        ));
        let mut expired = budget;
        expired["deadline_uptime_ms"] = json!(clock.uptime_ms);
        client
            .write_all(&model_v2_frame(&expired, b"{}"))
            .await
            .expect("expired model request");
        assert!(task.await.expect("model task").is_err());
    }

    fn model_v2_frame(budget: &Value, body: &[u8]) -> Vec<u8> {
        let header = serde_json::to_vec(budget).unwrap();
        let mut frame = MODEL_BUDGET_PREFIX.to_vec();
        frame.extend_from_slice(&u32::try_from(header.len()).unwrap().to_be_bytes());
        frame.extend_from_slice(&header);
        frame.extend_from_slice(&u32::try_from(body.len()).unwrap().to_be_bytes());
        frame.extend_from_slice(body);
        frame
    }

    #[tokio::test]
    async fn model_v2_rejects_oversized_header_and_body_before_reading_them() {
        let clock = claw_platform::resource::read_boot_clock().expect("boot clock");
        let url = validate_url("http://127.0.0.1:1/model").unwrap();
        let (mut client, server) = UnixStream::pair().unwrap();
        let task = tokio::spawn(model_request(
            server,
            reqwest::Client::new(),
            url.clone(),
            String::new(),
            None,
        ));
        client.write_all(MODEL_BUDGET_PREFIX).await.unwrap();
        client
            .write_all(
                &u32::try_from(MODEL_BUDGET_HEADER_BYTES + 1)
                    .unwrap()
                    .to_be_bytes(),
            )
            .await
            .unwrap();
        assert!(task.await.unwrap().is_err());

        let (mut client, server) = UnixStream::pair().unwrap();
        let task = tokio::spawn(model_request(
            server,
            reqwest::Client::new(),
            url.clone(),
            String::new(),
            None,
        ));
        let budget = json!({
            "call_id":"call-1","trace_id":"trace-1","boot_id":clock.boot_id,
            "deadline_uptime_ms":clock.uptime_ms + 5_000,
            "max_request_bytes":2,"max_response_bytes":4096
        });
        let header = serde_json::to_vec(&budget).unwrap();
        client.write_all(MODEL_BUDGET_PREFIX).await.unwrap();
        client
            .write_all(&u32::try_from(header.len()).unwrap().to_be_bytes())
            .await
            .unwrap();
        client.write_all(&header).await.unwrap();
        client.write_all(&3u32.to_be_bytes()).await.unwrap();
        assert!(task.await.unwrap().is_err());

        for field in ["max_request_bytes", "max_response_bytes"] {
            let (mut client, server) = UnixStream::pair().unwrap();
            let task = tokio::spawn(model_request(
                server,
                reqwest::Client::new(),
                url.clone(),
                String::new(),
                None,
            ));
            let mut over_limit = budget.clone();
            over_limit[field] = json!(ResourceLimits::default().max_item_bytes + 1);
            let header = serde_json::to_vec(&over_limit).unwrap();
            client.write_all(MODEL_BUDGET_PREFIX).await.unwrap();
            client
                .write_all(&u32::try_from(header.len()).unwrap().to_be_bytes())
                .await
                .unwrap();
            client.write_all(&header).await.unwrap();
            assert!(
                timeout(Duration::from_secs(1), task)
                    .await
                    .unwrap()
                    .unwrap()
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn model_v2_incomplete_body_cannot_outlive_its_deadline() {
        let clock = claw_platform::resource::read_boot_clock().expect("boot clock");
        let (mut client, server) = UnixStream::pair().unwrap();
        let task = tokio::spawn(model_request(
            server,
            reqwest::Client::new(),
            validate_url("http://127.0.0.1:1/model").unwrap(),
            String::new(),
            None,
        ));
        let budget = json!({
            "call_id":"call-1","trace_id":"trace-1","boot_id":clock.boot_id,
            "deadline_uptime_ms":clock.uptime_ms + 1_000,
            "max_request_bytes":16,"max_response_bytes":4096
        });
        let header = serde_json::to_vec(&budget).unwrap();
        client.write_all(MODEL_BUDGET_PREFIX).await.unwrap();
        client
            .write_all(&u32::try_from(header.len()).unwrap().to_be_bytes())
            .await
            .unwrap();
        client.write_all(&header).await.unwrap();
        client.write_all(&4u32.to_be_bytes()).await.unwrap();
        client.write_all(b"{").await.unwrap();
        assert!(
            timeout(Duration::from_secs(5), task)
                .await
                .expect("request deadline must expire")
                .expect("model task")
                .is_err()
        );
    }

    #[tokio::test]
    async fn diagnostic_model_socket_rejects_before_contacting_upstream() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("upstream listener");
        let address = listener.local_addr().expect("upstream address");
        let gateway = Arc::new(Gateway {
            socket: PathBuf::new(),
            principal: "operator".into(),
            token: "secret".into(),
            profile: ResourceProfile::Diagnostic,
            starts: Arc::new(Semaphore::new(HTTP_START_CONNECTIONS)),
        });
        let (mut client, server) = UnixStream::pair().expect("model socket pair");
        let task = tokio::spawn(model_request(
            server,
            reqwest::Client::new(),
            validate_url(&format!("http://{address}/model")).expect("url"),
            String::new(),
            Some(gateway),
        ));
        client
            .write_all(b"{\"version\":1,\"body\":{}}\n")
            .await
            .expect("model request");
        let reply = read_frame(&mut BufReader::new(client), HOST_FRAME_BYTES)
            .await
            .expect("model response");
        let reply: HostFrame<Value> = serde_json::from_slice(&reply).expect("frame JSON");
        assert_eq!(reply.kind, HostFrameKind::Error);
        assert_eq!(reply.data["code"], "unavailable");
        assert!(!task.await.expect("model task").expect("model request"));
        assert!(
            timeout(Duration::from_millis(50), listener.accept())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn model_profile_mismatch_rejects_before_contacting_upstream() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        for host_profile in [ResourceProfile::Restricted, ResourceProfile::Full] {
            let directory = std::env::temp_dir().join(format!(
                "claw-model-profile-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir(&directory).unwrap();
            let socket_path = directory.join("runtime.sock");
            let control_path = control_socket_path(&socket_path).unwrap();
            let mut tasks = JoinSet::<anyhow::Result<()>>::new();
            let result = timeout(Duration::from_secs(5), async {
                let backend = UnixListener::bind(&control_path)?;
                let upstream = TcpListener::bind("127.0.0.1:0").await?;
                let upstream_address = upstream.local_addr()?;
                let host_queries = Arc::new(AtomicUsize::new(0));
                let connections = Arc::new(AtomicUsize::new(0));
                let requests = Arc::new(AtomicUsize::new(0));
                let (stop, mut host_stop) = watch::channel(false);
                let mut upstream_stop = host_stop.clone();
                let queries = Arc::clone(&host_queries);
                tasks.spawn(async move {
                    loop {
                        let (socket, _) = tokio::select! {
                            _ = host_stop.changed() => return Ok(()),
                            accepted = backend.accept() => accepted?,
                        };
                        let mut reader = BufReader::new(socket);
                        let bytes = read_frame(&mut reader, HOST_REQUEST_BYTES).await?;
                        let request: HostRequest = serde_json::from_slice(&bytes)?;
                        anyhow::ensure!(request.op == HostOperation::Runtime);
                        anyhow::ensure!(request.principal == "operator");
                        anyhow::ensure!(request.body["resource_profile"] == "full");
                        queries.fetch_add(1, Ordering::SeqCst);
                        // Keep online_allowed true to exercise the separate profile check.
                        let status = HostResourceStatus {
                            profile: host_profile,
                            online_allowed: true,
                            memory_limit_bytes: Some(512 * 1024 * 1024),
                            memory_available_bytes: Some(256 * 1024 * 1024),
                            pids_limit: Some(64),
                            daemon_isolated: Some(true),
                            peer_shares_memory_group: Some(true),
                            peer_profile_matches: Some(host_profile == ResourceProfile::Full),
                            swap_disabled: Some(true),
                            message: "profile contract fixture".into(),
                        };
                        let mut reply = serde_json::to_vec(&HostFrame {
                            kind: HostFrameKind::Result,
                            data: json!({"resource_status": status}),
                        })?;
                        reply.push(b'\n');
                        reader.get_mut().write_all(&reply).await?;
                    }
                });
                let upstream_connections = Arc::clone(&connections);
                let upstream_requests = Arc::clone(&requests);
                tasks.spawn(async move {
                    loop {
                        let (socket, _) = tokio::select! {
                            _ = upstream_stop.changed() => return Ok(()),
                            accepted = upstream.accept() => accepted?,
                        };
                        upstream_connections.fetch_add(1, Ordering::SeqCst);
                        let requests = Arc::clone(&upstream_requests);
                        http1::Builder::new()
                            .keep_alive(false)
                            .serve_connection(
                                TokioIo::new(socket),
                                service_fn(move |request: Request<Incoming>| {
                                    let requests = Arc::clone(&requests);
                                    async move {
                                        requests.fetch_add(1, Ordering::SeqCst);
                                        assert_eq!(request.method(), Method::POST);
                                        assert_eq!(request.uri().path(), "/model");
                                        let body = request.into_body().collect().await?.to_bytes();
                                        assert_eq!(
                                            serde_json::from_slice::<Value>(&body).unwrap(),
                                            json!({"fixture": "model-profile"})
                                        );
                                        Ok::<_, hyper::Error>(response(
                                            StatusCode::OK,
                                            json!({"fixture": "forwarded"}),
                                        ))
                                    }
                                }),
                            )
                            .await?;
                    }
                });
                let gateway = Arc::new(Gateway {
                    socket: socket_path,
                    principal: "operator".into(),
                    token: "secret".into(),
                    profile: ResourceProfile::Full,
                    starts: Arc::new(Semaphore::new(HTTP_START_CONNECTIONS)),
                });
                let (mut client, server) = UnixStream::pair()?;
                let (finished, completion) = tokio::sync::oneshot::channel();
                let client_http = reqwest::Client::builder().no_proxy().build()?;
                tasks.spawn(async move {
                    let result = model_request(
                        server,
                        client_http,
                        validate_url(&format!("http://{upstream_address}/model"))?,
                        String::new(),
                        Some(gateway),
                    )
                    .await;
                    let _ = finished.send(result);
                    Ok(())
                });
                client
                    .write_all(b"{\"version\":1,\"body\":{\"fixture\":\"model-profile\"}}\n")
                    .await?;
                let reply = read_frame(&mut BufReader::new(client), HOST_FRAME_BYTES).await?;
                let reply: HostFrame<Value> = serde_json::from_slice(&reply)?;
                anyhow::ensure!(!completion.await??, "model work must have finished");
                let matching = host_profile == ResourceProfile::Full;
                if matching {
                    anyhow::ensure!(reply.kind == HostFrameKind::Result);
                    anyhow::ensure!(reply.data == json!({"fixture": "forwarded"}));
                } else {
                    anyhow::ensure!(reply.kind == HostFrameKind::Error);
                    anyhow::ensure!(reply.data["code"] == "unavailable");
                    anyhow::ensure!(reply.data["retryable"] == false);
                }
                anyhow::ensure!(host_queries.load(Ordering::SeqCst) >= 1);
                anyhow::ensure!(connections.load(Ordering::SeqCst) == usize::from(matching));
                anyhow::ensure!(requests.load(Ordering::SeqCst) == usize::from(matching));
                stop.send(true)?;
                while let Some(joined) = tasks.join_next().await {
                    joined??;
                }
                Ok::<_, anyhow::Error>(())
            })
            .await;
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
            if control_path.exists() {
                std::fs::remove_file(&control_path).unwrap();
            }
            std::fs::remove_dir(&directory).unwrap();
            result
                .expect("profile contract fixture timed out")
                .expect("profile contract must hold");
        }
    }

    #[tokio::test]
    async fn blocked_write_has_a_deadline() {
        struct Blocked;
        impl AsyncWrite for Blocked {
            fn poll_write(
                self: Pin<&mut Self>,
                _: &mut TaskContext<'_>,
                _: &[u8],
            ) -> Poll<io::Result<usize>> {
                Poll::Pending
            }
            fn poll_flush(self: Pin<&mut Self>, _: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
            fn poll_shutdown(
                self: Pin<&mut Self>,
                _: &mut TaskContext<'_>,
            ) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
        }
        let mut writer = WriteDeadline::new(Blocked, Duration::from_millis(10));
        assert_eq!(
            writer
                .write_all(b"data")
                .await
                .expect_err("write must time out")
                .kind(),
            io::ErrorKind::TimedOut
        );
    }

    #[test]
    fn routes_and_bodies() {
        assert_eq!(
            route(&Method::GET, "/v1/runtime"),
            Some((HostOperation::Runtime, String::new()))
        );
        assert_eq!(
            route(&Method::POST, "/v1/runs"),
            Some((HostOperation::Start, String::new()))
        );
        assert_eq!(
            route(&Method::POST, "/v1/skills/preview"),
            Some((HostOperation::SkillPreview, String::new()))
        );
        assert!(route(&Method::GET, "/v1/skills/preview").is_none());
        assert_eq!(
            route(&Method::GET, "/v1/runs/run-1"),
            Some((HostOperation::Snapshot, "run-1".into()))
        );
        assert_eq!(
            route(&Method::GET, "/v1/runs/run-1/events"),
            Some((HostOperation::Events, "run-1".into()))
        );
        assert_eq!(
            route(&Method::GET, "/v1/runs/run-1/diagnostics"),
            Some((HostOperation::RunDiagnostics, "run-1".into()))
        );
        assert_eq!(
            route(&Method::POST, "/v1/runs/run-1/confirm"),
            Some((HostOperation::Confirm, "run-1".into()))
        );
        assert_eq!(
            route(&Method::POST, "/v1/runs/run-1/cancel"),
            Some((HostOperation::Cancel, "run-1".into()))
        );
        assert_eq!(
            route(&Method::POST, "/v1/runs/run-1/ack"),
            Some((HostOperation::Ack, "run-1".into()))
        );
        assert!(route(&Method::GET, "/v1/console/capabilities").is_none());
        assert!(route(&Method::POST, "/v1/actions/execute").is_none());
        assert!(route(&Method::POST, "/v1/robot/stop").is_none());
        assert!(valid_body(
            HostOperation::SkillPreview,
            &json!({"agent_id":"default-agent","invocations":[{"skill":"inspect","arguments":{}}]})
        ));
        assert!(!valid_body(
            HostOperation::SkillPreview,
            &json!({"agent_id":"default-agent","invocations":[]})
        ));
        assert!(!valid_body(
            HostOperation::SkillPreview,
            &json!({"agent_id":"default-agent","invocations":[{"skill":"inspect","arguments":{}}],"force":true})
        ));
        assert_eq!(
            route(&Method::POST, "/v1/runs/r/confirm"),
            Some((HostOperation::Confirm, "r".into()))
        );
        assert!(route(&Method::GET, "/v1/runs//events").is_none());
        assert!(valid_body(
            HostOperation::Confirm,
            &json!({"approved":true,"snapshot_fingerprint":"fp","sequence":1})
        ));
        assert!(!valid_body(
            HostOperation::Confirm,
            &json!({"approved":null,"snapshot_fingerprint":"fp","sequence":1})
        ));
        assert!(!valid_body(
            HostOperation::Cancel,
            &json!({"reason":"stop","extra":true})
        ));
    }

    #[test]
    fn event_limit_counts_encoded_bytes_including_sse_envelope() {
        let payload = json!({"message":"健康"});
        let full = encode_event("event", &payload, 1, 4096).expect("event fits");
        assert!(encode_event("event", &payload, 1, full.len() - 1).is_none());
        assert_eq!(
            encode_event("event", &payload, 1, full.len()).unwrap(),
            full
        );
        assert!(encode_event("event", &payload, 1, full.len() + 1).is_some());
    }
    #[test]
    fn model_url_and_error_mapping() {
        assert!(validate_url("https://example.com/model").is_ok());
        assert!(validate_url("http://127.0.0.1:8080/model").is_ok());
        assert!(validate_url("http://example.com/model").is_err());
        assert_eq!(
            error_status(&json!({"code":"not_found"})),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            error_status(&json!({"code":"busy"})),
            StatusCode::TOO_MANY_REQUESTS
        );
    }
}
