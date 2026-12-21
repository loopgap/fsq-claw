(() => {
  "use strict";

  const BODY_LIMIT = 240 * 1024;
  const IMAGE_LIMIT = 160 * 1024;
  const MAX_TIMELINE_EVENTS = 100;
  const MAX_EVENT_DETAIL_CHARS = 1200;
  const TIMELINE_EVENT_TYPES = new Set([
    "tool_started", "tool_completed", "confirmation_required", "recovery_required",
    "completed", "failed", "cancelled", "ack_required",
  ]);
  const CANCELLABLE = new Set(["accepted", "running", "waiting_confirmation"]);
  const TERMINAL = new Set(["cancelled", "completed_pending_ack", "completed", "failed"]);
  const $ = (id) => document.getElementById(id);
  const dom = Object.fromEntries([
    "device-mode", "host-status", "freshness", "online-status", "connection-message",
    "request-form", "user-message", "request-hint", "operator-image", "remove-image",
    "operator-preview", "preview-image", "preview-caption", "submit-request", "inspect-health",
    "request-message", "resolve-request", "run-state", "lookup-form", "lookup-run", "lookup-button",
    "run-id", "request-id", "run-request", "run-sequence", "stream-status", "run-message", "run-output",
    "timeline-status", "event-timeline", "refresh-diagnostics", "diagnostics-status", "diagnostics-summary", "diagnostics-output",
    "refresh-run", "cancel-run", "ack-run", "pending-confirmation", "pending-action",
    "approve-action", "reject-action", "hardware-stop", "transport-status", "refresh-state",
  ].map((id) => [id.replaceAll("-", "_"), $(id)]));

  let runtimeState = null;
  let currentRun = null;
  let streamController = null;
  let inFlightMutation = false;
  let retryRequest = null;
  let uncertainRequest = false;
  let operatorImage = null;
  let previewUrl = null;
  let stateReadAt = 0;
  let stateRefreshPending = false;
  let stateRefreshTimer = null;
  let stopped = false;
  let outputBuffer = "";
  let outputFlushTimer = null;
  let timelineRunId = null;
  let timelineEvents = [];
  let timelineDropped = 0;
  let timelineIncomplete = false;
  let diagnosticsRunId = null;
  let diagnosticsPending = false;
  let diagnosticsStale = false;

  function setText(node, value) { node.textContent = value == null || value === "" ? "—" : String(value); }
  function setTone(node, tone) { node.dataset.tone = tone; }
  function setNotice(node, message, tone = "muted") { setText(node, message); setTone(node, tone); }
  function bytesOf(value) { return new TextEncoder().encode(value).byteLength; }

  function randomId(prefix) {
    const bytes = new Uint8Array(16);
    crypto.getRandomValues(bytes);
    return prefix + "-" + Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
  }

  async function api(path, options = {}) {
    const headers = new Headers(options.headers || {});
    const mutation = options.method && options.method.toUpperCase() !== "GET";
    if (!secureOrigin()) throw new Error("同源 TLS 未建立；为保护 Gateway 凭据，未发送请求。");
    if (mutation) {
      headers.set("Content-Type", "application/json");
      headers.set("X-Claw-Console", "1");
    }
    let response;
    try {
      response = await fetch(path, { ...options, headers, credentials: "same-origin", cache: "no-store" });
    } catch (error) {
      throw new Error("无法连接同源 Gateway。请确认使用受信任的 HTTPS，且 Radxa Gateway 正在运行。" + (error instanceof Error ? " (" + error.message + ")" : ""));
    }
    if (!response.ok) {
      let detail = "HTTP " + response.status;
      try {
        const body = await response.json();
        if (typeof body.message === "string") detail = body.message;
        else if (typeof body.code === "string") detail = body.code + ": " + detail;
      } catch { /* Keep the HTTP status when the gateway returned no JSON body. */ }
      if (response.status === 401) detail = "认证失败或登录已过期。请使用 Gateway 配置的 principal 与凭据通过浏览器认证。";
      if (response.status === 413) detail = "请求超过 Gateway/Host 帧大小上限；未完成提交。";
      const error = new Error(detail);
      error.status = response.status;
      throw error;
    }
    return response;
  }

  async function readJson(path, options) {
    const response = await api(path, options);
    return response.status === 204 ? null : response.json();
  }

  function secureOrigin() {
    return globalThis.isSecureContext || location.hostname === "localhost" || location.hostname === "127.0.0.1";
  }

  function updateTransport(connected = true) {
    const https = location.protocol === "https:";
    const localHttp = location.protocol === "http:" && (location.hostname === "localhost" || location.hostname === "127.0.0.1");
    if (!https && !localHttp) {
      setText(dom.transport_status, "连接未受信任：请通过 HTTPS 打开此页面");
      setTone(dom.transport_status, "danger");
      return;
    }
    const protocolLabel = https ? "HTTPS/TLS" : "本机 HTTP";
    setText(dom.transport_status, connected ? "Gateway 同源连接已建立 · " + protocolLabel : protocolLabel + " · Gateway 连接失败");
    setTone(dom.transport_status, connected ? "positive" : "danger");
  }

  function updateRunControls() {
    const state = currentRun && currentRun.state;
    const active = CANCELLABLE.has(state);
    dom.refresh_run.disabled = !currentRun || inFlightMutation;
    dom.refresh_diagnostics.disabled = !currentRun || diagnosticsPending;
    dom.cancel_run.disabled = !active || inFlightMutation;
    dom.cancel_run.textContent = active ? "取消 Agent 运行" : "取消 Agent 运行 · 不可用";
    dom.ack_run.hidden = !(currentRun && currentRun.ack_required);
    dom.ack_run.disabled = !(currentRun && currentRun.ack_required) || !!(currentRun && currentRun.recovery_required) || inFlightMutation;
    const confirmable = state === "waiting_confirmation" && !currentRun.recovery_required && !!currentRun.pending_action;
    dom.pending_confirmation.hidden = !confirmable;
    dom.approve_action.disabled = !confirmable || inFlightMutation;
    dom.reject_action.disabled = !confirmable || inFlightMutation;
  }

  function updateRuntimeView() {
    const age = stateReadAt ? Math.max(0, Math.floor((Date.now() - stateReadAt) / 1000)) : null;
    setText(dom.freshness, age == null ? "尚未读取" : age + " 秒前 · 配置状态");
    const status = runtimeState && runtimeState.resource_status;
    const allowed = status && typeof status.online_allowed === "boolean" ? status.online_allowed : null;
    const hasIdentity = !!(runtimeState && runtimeState.thread_id && runtimeState.snapshot_fingerprint);
    const blockedByUncertainRequest = uncertainRequest && !!retryRequest;
    setText(dom.online_status, allowed === true ? "允许" : allowed === false ? "不可用" : "Unavailable");
    setTone(dom.online_status, allowed === true ? "positive" : allowed === false ? "warning" : "muted");
    const tlsReady = secureOrigin();
    dom.user_message.disabled = !tlsReady || !hasIdentity || allowed !== true || inFlightMutation || blockedByUncertainRequest;
    dom.operator_image.disabled = !tlsReady || !hasIdentity || allowed !== true || inFlightMutation || blockedByUncertainRequest;
    dom.submit_request.disabled = !tlsReady || !hasIdentity || allowed !== true || inFlightMutation || blockedByUncertainRequest || !dom.user_message.value.trim();
    dom.inspect_health.disabled = !tlsReady || !hasIdentity || inFlightMutation || blockedByUncertainRequest;
    const admissionReason = status && typeof status.message === "string" ? " " + status.message : "";
    setText(dom.request_hint, blockedByUncertainRequest ? "上一次提交结果仍不确定。请用原 request_id 重试并找回原 run；当前禁止创建新请求。" : !hasIdentity ? "宿主未提供 thread_id 或快照指纹。" : allowed === true ? "在线准入可用；策略、权限、审计与动作确认仍由宿主执行。" : allowed === false ? "在线 Agent 请求不可用。" + admissionReason + " 仍可提交固定的只读 microduck health 巡检。" : "宿主没有提供可验证的在线准入状态。");
  }

  async function refreshRuntime() {
    if (stateRefreshPending) return;
    stateRefreshPending = true;
    if (stateRefreshTimer) window.clearTimeout(stateRefreshTimer);
    dom.refresh_state.disabled = true;
    if (!secureOrigin()) {
      runtimeState = null;
      updateRuntimeView();
      setText(dom.host_status, "需要 HTTPS");
      setTone(dom.host_status, "danger");
      setText(dom.transport_status, "拒绝不安全的网络连接；请通过 HTTPS 打开操作台");
      setTone(dom.transport_status, "danger");
      setNotice(dom.connection_message, "局域网访问必须使用 HTTPS。页面未发送任何请求或凭据。", "danger");
      stateRefreshPending = false;
      dom.refresh_state.disabled = false;
      return;
    }
    try {
      const state = await readJson("/v1/runtime");
      runtimeState = state && typeof state === "object" ? state : null;
      stateReadAt = Date.now();
      updateRuntimeView();
      setText(dom.host_status, runtimeState ? "已连接" : "Unavailable");
      setTone(dom.host_status, runtimeState ? "positive" : "muted");
      // RuntimeReply.microduck is a configuration manifest, never live hardware status.
      setText(dom.device_mode, "UNAVAILABLE");
      setTone(dom.device_mode, "muted");
      updateTransport(true);
      setNotice(dom.connection_message, runtimeState ? "宿主快照已读取。实时设备、相机和机器人音频状态仍为 Unavailable。" : "宿主未返回可用状态。", runtimeState ? "positive" : "warning");
    } catch (error) {
      runtimeState = null;
      stateReadAt = 0;
      updateRuntimeView();
      setText(dom.host_status, error.status === 401 ? "需浏览器认证" : "连接失败");
      setTone(dom.host_status, "danger");
      setNotice(dom.connection_message, error.message || String(error), "danger");
      updateTransport(false);
    } finally {
      stateRefreshPending = false;
      dom.refresh_state.disabled = false;
      updateRuntimeView();
      if (!stopped && document.visibilityState === "visible") stateRefreshTimer = window.setTimeout(refreshRuntime, 5000);
    }
  }

  function runtimeMessageText(content) {
    if (typeof content === "string") return content;
    if (!content || typeof content !== "object") return "";
    if (typeof content.text === "string") return content.text;
    if (Array.isArray(content.content)) return content.content.map((part) => {
      if (part && part.type === "text" && typeof part.text === "string") return part.text;
      if (part && part.type === "json") return JSON.stringify(part.value);
      if (part && part.type === "binary") return "[binary " + (part.mime_type || "unknown") + "]";
      if (part && part.type === "media") return "[media " + ((part.reference && part.reference.mime_type) || "unknown") + "]";
      return "";
    }).filter(Boolean).join("\n");
    return "";
  }

  function limitedText(value, limit) {
    if (value == null) return "Unavailable";
    const text = typeof value === "string" ? value : JSON.stringify(value, null, 2);
    if (text == null || text === "") return "Unavailable";
    return text.length > limit ? text.slice(0, limit) + "\n…（详情已截断）" : text;
  }

  function updateTimelineStatus() {
    const count = timelineEvents.length;
    const message = !timelineRunId ? "等待运行事件。" : (count ? "本页已接收并保留 " + count + " 条事件。" : "本页尚未收到工具、确认、恢复或终态事件。")
      + (timelineIncomplete ? " 历史不完整：快照或序号缺口之前的事件不可用。" : "")
      + (timelineDropped ? " 容量上限 100 条，已移除最早的 " + timelineDropped + " 条。" : "");
    setNotice(dom.timeline_status, message, timelineIncomplete || timelineDropped ? "warning" : "muted");
  }

  function markDiagnosticsStale() {
    if (diagnosticsRunId !== timelineRunId || diagnosticsStale) return;
    diagnosticsStale = true;
    setNotice(dom.diagnostics_status, "运行已更新；下方仍为上次手动读取的诊断，请按需刷新。", "warning");
  }

  function observeSnapshot(snapshot) {
    if (timelineRunId !== snapshot.run_id) {
      timelineRunId = snapshot.run_id;
      timelineEvents = [];
      timelineDropped = 0;
      timelineIncomplete = Number.isInteger(snapshot.sequence) && snapshot.sequence > 0;
      dom.event_timeline.replaceChildren();
      diagnosticsRunId = null;
      diagnosticsStale = false;
      dom.diagnostics_summary.replaceChildren();
      setText(dom.diagnostics_output, "Unavailable");
      setNotice(dom.diagnostics_status, "尚未读取此 run 的诊断。仅在手动刷新时请求。");
    } else if (currentRun && Number.isInteger(snapshot.sequence) && snapshot.sequence > currentRun.sequence) {
      timelineIncomplete = true;
      markDiagnosticsStale();
    }
    updateTimelineStatus();
  }

  function appendTimelineEvent(event) {
    const kind = event.kind;
    if (!kind || !TIMELINE_EVENT_TYPES.has(kind.type)) return;
    if (timelineEvents.some((item) => item.sequence === event.sequence)) return;
    const item = document.createElement("li");
    const heading = document.createElement("div");
    heading.className = "event-heading";
    const sequence = document.createElement("span");
    sequence.className = "event-sequence";
    sequence.textContent = "#" + event.sequence;
    const type = document.createElement("strong");
    type.textContent = kind.type;
    const status = document.createElement("span");
    status.className = "badge";
    status.textContent = typeof event.state === "string" ? event.state : "Unavailable";
    setTone(status, kind.type === "failed" || kind.type === "recovery_required" || kind.is_error === true ? "danger" : kind.type === "confirmation_required" ? "warning" : kind.type === "completed" ? "positive" : "muted");
    heading.append(sequence, type, status);
    const detail = document.createElement("pre");
    detail.className = "event-detail";
    const fields = Object.fromEntries(Object.entries(kind).filter(([key]) => key !== "type"));
    detail.textContent = Object.keys(fields).length ? limitedText(fields, MAX_EVENT_DETAIL_CHARS) : "宿主未附加详情。";
    item.append(heading, detail);
    dom.event_timeline.append(item);
    timelineEvents.push({ sequence: event.sequence, node: item });
    if (timelineEvents.length > MAX_TIMELINE_EVENTS) {
      timelineEvents.shift().node.remove();
      timelineDropped += 1;
    }
    updateTimelineStatus();
  }

  async function refreshDiagnostics() {
    if (!currentRun || diagnosticsPending) return;
    const runId = currentRun.run_id;
    const sequence = currentRun.sequence;
    diagnosticsPending = true;
    dom.diagnostics_summary.setAttribute("aria-busy", "true");
    updateRunControls();
    setNotice(dom.diagnostics_status, "正在只读读取原 run 的诊断…");
    try {
      const data = await readJson("/v1/runs/" + encodeURIComponent(runId) + "/diagnostics");
      if (!currentRun || currentRun.run_id !== runId) return;
      if (!data || data.run_id !== runId) throw new Error("Gateway 返回的诊断 run_id 不匹配。");
      diagnosticsRunId = runId;
      diagnosticsStale = currentRun.sequence !== sequence;
      const rows = [["budget", data.budget], ["persisted_budget", data.persisted_budget], ["agent_context_budget", data.agent_context_budget], ["storage_tail", data.storage_tail], ["graph_writes", data.graph_writes], ["actions", data.actions], ["cancelled", data.cancelled], ["worker_settled", data.worker_settled], ["next_graph_cursor", data.next_graph_cursor]];
      dom.diagnostics_summary.replaceChildren();
      for (const [name, value] of rows) {
        const row = document.createElement("div");
        const label = document.createElement("dt");
        label.textContent = name;
        const content = document.createElement("dd");
        content.textContent = limitedText(value, 2000);
        row.append(label, content);
        dom.diagnostics_summary.append(row);
      }
      setText(dom.diagnostics_output, limitedText(data, 24000));
      const message = diagnosticsStale ? "读取期间运行已更新；下方为本次返回的只读投影，可按需刷新。" : "原 run 诊断已读取；此页面不轮询诊断。";
      setNotice(dom.diagnostics_status, message + (data.next_graph_cursor ? " 宿主还有后续 action 数据；当前 HTTP 接口未公开 cursor 参数，此处不是完整历史。" : ""), diagnosticsStale || data.next_graph_cursor ? "warning" : "positive");
    } catch (error) {
      if (!currentRun || currentRun.run_id !== runId) return;
      diagnosticsRunId = null;
      diagnosticsStale = false;
      dom.diagnostics_summary.replaceChildren();
      setText(dom.diagnostics_output, "Unavailable");
      setNotice(dom.diagnostics_status, "Unavailable：" + (error.message || String(error)), "danger");
    } finally {
      diagnosticsPending = false;
      dom.diagnostics_summary.setAttribute("aria-busy", "false");
      updateRunControls();
    }
  }

  function displayRun(snapshot) {
    if (!snapshot || typeof snapshot !== "object" || typeof snapshot.run_id !== "string") throw new Error("Gateway 返回了不完整的 run 快照。");
    observeSnapshot(snapshot);
    currentRun = snapshot;
    setText(dom.run_state, String(snapshot.state || "unknown").replaceAll("_", " "));
    const tone = snapshot.state === "completed" ? "positive" : snapshot.state === "failed" || snapshot.state === "recovery_required" ? "danger" : snapshot.state === "waiting_confirmation" || snapshot.state === "cancelling" ? "warning" : "muted";
    setTone(dom.run_state, tone);
    setText(dom.run_id, snapshot.run_id);
    setText(dom.request_id, snapshot.request_id);
    setText(dom.run_sequence, Number.isInteger(snapshot.sequence) ? snapshot.sequence : "—");
    const messages = Array.isArray(snapshot.messages) ? snapshot.messages : [];
    const latestUser = messages.slice().reverse().find((item) => String((item && item.role) || "").toLowerCase() === "user");
    setText(dom.run_request, latestUser ? runtimeMessageText(latestUser.content).slice(0, 2000) : "—");
    const latest = messages.slice().reverse().find((item) => String((item && item.role) || "").toLowerCase() === "assistant");
    const output = latest ? runtimeMessageText(latest.content) : snapshot.error && snapshot.error.message ? snapshot.error.message : "运行状态：" + (snapshot.state || "unknown");
    if (outputFlushTimer) window.clearTimeout(outputFlushTimer);
    outputFlushTimer = null;
    outputBuffer = "";
    setText(dom.run_output, output.slice(-24000) || "运行尚无文本输出。");
    const runMessage = snapshot.error && snapshot.error.message ? snapshot.error.message : snapshot.state === "completed" || snapshot.state === "completed_pending_ack" ? "运行回执已完成。该回执不代表物理动作成功或机器人静止。" : snapshot.state === "recovery_required" ? "运行处于恢复核对状态。外部效果未知；请通过受支持的恢复流程核对。" : "运行状态由宿主快照提供。";
    setText(dom.run_message, runMessage);
    setText(dom.pending_action, snapshot.pending_action ? JSON.stringify(snapshot.pending_action, null, 2) : "");
    updateRunControls();
    updateRuntimeView();
  }

  function setStreamStatus(message, tone = "muted") {
    setText(dom.stream_status, message);
    setTone(dom.stream_status, tone);
  }

  async function refreshRun() {
    if (!currentRun || !currentRun.run_id) return;
    dom.refresh_run.disabled = true;
    try {
      const snapshot = await readJson("/v1/runs/" + encodeURIComponent(currentRun.run_id));
      displayRun(snapshot);
      setStreamStatus("快照已同步", "positive");
      if (!TERMINAL.has(snapshot.state) && snapshot.state !== "recovery_required") subscribeEvents(snapshot.run_id);
    } catch (error) {
      setNotice(dom.request_message, error.message || String(error), "danger");
      updateRunControls();
    }
  }

  function appendRunText(text) {
    if (!text) return;
    outputBuffer = (outputBuffer + text).slice(-24000);
    if (!outputFlushTimer) {
      outputFlushTimer = window.setTimeout(() => {
        outputFlushTimer = null;
        const previous = dom.run_output.textContent === "等待运行回执。" ? "" : dom.run_output.textContent;
        setText(dom.run_output, ((previous ? previous + "\n" : "") + outputBuffer).slice(-24000));
        outputBuffer = "";
      }, 75);
    }
  }

  function consumeEventPayload(eventName, raw, expectedRunId) {
    let event;
    try { event = JSON.parse(raw); } catch { return; }
    if (eventName === "snapshot") {
      if (event && event.run_id === expectedRunId && currentRun && currentRun.run_id === expectedRunId) displayRun(event);
      return;
    }
    if (event && event.kind && event.kind.snapshot) {
      if (event.kind.snapshot.run_id === expectedRunId && currentRun && currentRun.run_id === expectedRunId) displayRun(event.kind.snapshot);
      return;
    }
    if (!event || event.run_id !== expectedRunId || !currentRun || event.run_id !== currentRun.run_id) return;
    if (Number.isInteger(event.sequence)) {
      const previousSequence = Number.isInteger(currentRun.sequence) ? currentRun.sequence : 0;
      if (event.sequence <= previousSequence) return;
      if (event.sequence !== previousSequence + 1) {
        timelineIncomplete = true;
        appendTimelineEvent(event);
        updateTimelineStatus();
        markDiagnosticsStale();
        if (streamController) streamController.abort();
        refreshRun();
        return;
      }
      currentRun.sequence = event.sequence;
      setText(dom.run_sequence, event.sequence);
    } else return;
    appendTimelineEvent(event);
    markDiagnosticsStale();
    if (event.state) setText(dom.run_state, String(event.state).replaceAll("_", " "));
    if (event.kind && typeof event.kind.content === "string") appendRunText(event.kind.content);
    if (event.kind && event.kind.message) appendRunText(runtimeMessageText(event.kind.message.content));
    if (event.kind && ["confirmation_required", "completed", "failed", "cancelled", "ack_required", "recovery_required"].includes(event.kind.type)) refreshRun();
  }

  async function subscribeEvents(runId) {
    if (streamController) streamController.abort();
    const controller = new AbortController();
    streamController = controller;
    setStreamStatus("连接中…");
    try {
      const response = await api("/v1/runs/" + encodeURIComponent(runId) + "/events", { signal: controller.signal });
      if (!response.body) throw new Error("浏览器没有提供事件流读取接口。");
      setStreamStatus("已连接", "positive");
      const reader = response.body.getReader();
      const decoder = new TextDecoder();
      let buffer = "";
      while (true) {
        const result = await reader.read();
        if (result.done) break;
        buffer += decoder.decode(result.value, { stream: true });
        if (buffer.length > 512 * 1024) throw new Error("事件流缓冲超过上限，已断开；请读取原 run 快照。");
        let split;
        while ((split = buffer.indexOf("\n\n")) >= 0) {
          const block = buffer.slice(0, split);
          buffer = buffer.slice(split + 2);
          let name = "message";
          const data = [];
          for (const line of block.split(/\r?\n/)) {
            if (line.startsWith("event: ")) name = line.slice(7);
            else if (line.startsWith("data: ")) data.push(line.slice(6));
          }
          if (data.length) consumeEventPayload(name, data.join("\n"), runId);
        }
      }
      if (!controller.signal.aborted) setStreamStatus("流已关闭 · 快照同步", "warning");
      if (!controller.signal.aborted && currentRun && currentRun.run_id === runId) {
        const snapshot = await readJson("/v1/runs/" + encodeURIComponent(runId));
        displayRun(snapshot);
      }
    } catch (error) {
      if (!controller.signal.aborted) {
        setStreamStatus("流断开 · 可手动刷新", "warning");
        setNotice(dom.request_message, error.message || String(error), "warning");
      }
    }
  }

  async function submitBody(body, isRetry = false) {
    if (inFlightMutation) return;
    inFlightMutation = true;
    updateRuntimeView();
    dom.resolve_request.hidden = true;
    setNotice(dom.request_message, isRetry ? "使用原 request_id 与原请求体提交。" : "正在提交请求；超时后先解析原 request_id。", "warning");
    let acceptedRunId = null;
    try {
      if (bytesOf(JSON.stringify(body)) > BODY_LIMIT) {
        const error = new Error("序列化请求超过 240 KiB 安全上限，未提交。请缩小图像或移除附件。");
        error.noSend = true;
        throw error;
      }
      const accepted = await readJson("/v1/runs", { method: "POST", body: JSON.stringify(body) });
      if (!accepted || typeof accepted.run_id !== "string") throw new Error("Gateway 响应没有 run_id。请查询或使用原 request_id 和相同内容重试。");
      acceptedRunId = accepted.run_id;
      retryRequest = null;
      setNotice(dom.request_message, "请求已受理。run_id：" + accepted.run_id, "positive");
      const snapshot = await readJson("/v1/runs/" + encodeURIComponent(accepted.run_id));
      displayRun(snapshot);
      subscribeEvents(accepted.run_id);
      if (!isRetry) { dom.user_message.value = ""; clearOperatorImage(); }
    } catch (error) {
      if (acceptedRunId) {
        retryRequest = null;
        uncertainRequest = false;
        dom.resolve_request.hidden = true;
        dom.lookup_run.value = acceptedRunId;
        setNotice(dom.request_message, "请求已受理为 run_id " + acceptedRunId + "，但读取快照失败。请查询此 run_id，不要重新提交新请求。", "danger");
      } else {
        const uncertain = !error.noSend && (!error.status || error.status >= 500 || error.status === 408 || error.status === 429);
        retryRequest = uncertain ? body : null;
        uncertainRequest = uncertain;
        dom.resolve_request.hidden = !uncertain;
        if (uncertain) dom.resolve_request.textContent = "以原 request_id 重试并找回原 run";
        setNotice(dom.request_message, (error.message || String(error)) + (uncertain ? "\n结果可能不确定。重试会复用原 request_id 和原请求体；页面不会自动重发。" : "\nGateway 已拒绝请求；修正原因后请显式提交。"), "danger");
      }
    } finally {
      inFlightMutation = false;
      updateRuntimeView();
      updateRunControls();
    }
  }

  async function makeRequest(message, includeImage = true) {
    if (!runtimeState || !runtimeState.thread_id || !runtimeState.snapshot_fingerprint) throw new Error("宿主没有提供 thread_id 或快照指纹，未提交请求。");
    const body = {
      thread_id: runtimeState.thread_id,
      request_id: randomId("console"),
      user_message: message,
      snapshot_fingerprint: runtimeState.snapshot_fingerprint,
      agent_id: null,
    };
    if (includeImage && operatorImage) body.input_parts = [operatorImage];
    if (bytesOf(JSON.stringify(body)) > BODY_LIMIT) throw new Error("序列化请求超过 240 KiB 安全上限，未提交。");
    return body;
  }

  async function runHealthInspection() {
    if (!runtimeState) return;
    try { await submitBody(await makeRequest("microduck health", false)); }
    catch (error) { setNotice(dom.request_message, error.message || String(error), "danger"); }
  }

  async function mutateRun(path, body, successMessage) {
    if (!currentRun || inFlightMutation) return;
    inFlightMutation = true;
    updateRuntimeView();
    updateRunControls();
    try {
      await readJson("/v1/runs/" + encodeURIComponent(currentRun.run_id) + path, { method: "POST", body: JSON.stringify(body) });
      setNotice(dom.request_message, successMessage, "positive");
      await refreshRun();
    } catch (error) {
      setNotice(dom.request_message, (error.message || String(error)) + " 请查询原 run 以确认结果。", "danger");
    } finally {
      inFlightMutation = false;
      updateRunControls();
      updateRuntimeView();
    }
  }

  async function confirmAction(approved) {
    if (!currentRun || !currentRun.pending_action || currentRun.state !== "waiting_confirmation") return;
    const label = approved ? "批准" : "拒绝";
    if (!globalThis.confirm(label + "当前显示的原运行待确认动作？\n\n" + JSON.stringify(currentRun.pending_action, null, 2))) return;
    await mutateRun("/confirm", { approved, snapshot_fingerprint: currentRun.snapshot_fingerprint, sequence: currentRun.sequence }, label + "决定已发送到原 run。");
  }

  function toBase64(bytes) {
    let binary = "";
    const chunk = 0x8000;
    for (let offset = 0; offset < bytes.length; offset += chunk) binary += String.fromCharCode(...bytes.subarray(offset, offset + chunk));
    return btoa(binary);
  }

  async function encodeOperatorImage(file) {
    if (!file || !/^image\/(jpeg|png|webp)$/i.test(file.type)) throw new Error("只支持 JPEG、PNG 或 WebP 操作员图像。");
    if (file.size > 12 * 1024 * 1024) throw new Error("源图像超过 12 MiB，未读取。");
    const bitmap = await createImageBitmap(file);
    try {
      let scale = Math.min(1, 1600 / Math.max(bitmap.width, bitmap.height));
      for (let attempt = 0; attempt < 8; attempt += 1) {
        const width = Math.max(1, Math.round(bitmap.width * scale));
        const height = Math.max(1, Math.round(bitmap.height * scale));
        const canvas = document.createElement("canvas");
        canvas.width = width;
        canvas.height = height;
        const context = canvas.getContext("2d", { alpha: false });
        if (!context) throw new Error("浏览器无法创建图片压缩上下文。");
        context.fillStyle = "#ffffff";
        context.fillRect(0, 0, width, height);
        context.drawImage(bitmap, 0, 0, width, height);
        const blob = await new Promise((resolve) => canvas.toBlob(resolve, "image/jpeg", Math.max(.42, .76 - attempt * .045)));
        canvas.width = 0;
        canvas.height = 0;
        if (!blob) throw new Error("浏览器无法压缩所选图像。");
        if (blob.size <= IMAGE_LIMIT) {
          const bytes = new Uint8Array(await blob.arrayBuffer());
          const part = { type: "image_base64", media_type: "image/jpeg", data: toBase64(bytes), detail: "auto" };
          const prospective = {
            thread_id: runtimeState.thread_id,
            request_id: "console-size-check",
            user_message: dom.user_message.value.trim() || "请分析这张操作员附加图像。它不是机器人相机画面。",
            snapshot_fingerprint: runtimeState.snapshot_fingerprint,
            agent_id: null,
            input_parts: [part],
          };
          if (bytesOf(JSON.stringify(prospective)) <= BODY_LIMIT) return { part, width, height, bytes: blob.size };
        }
        scale *= .78;
      }
      throw new Error("图像压缩后仍会使请求超过 240 KiB，未保留附件。请改用更小的图像。");
    } finally { bitmap.close(); }
  }

  function clearOperatorImage() {
    operatorImage = null;
    dom.operator_image.value = "";
    dom.operator_preview.hidden = true;
    dom.preview_image.removeAttribute("src");
    if (previewUrl) URL.revokeObjectURL(previewUrl);
    previewUrl = null;
    dom.remove_image.hidden = true;
    updateRuntimeView();
  }

  dom.refresh_state.addEventListener("click", refreshRuntime);
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "hidden") {
      if (stateRefreshTimer) window.clearTimeout(stateRefreshTimer);
      stateRefreshTimer = null;
    } else {
      refreshRuntime();
    }
  });
  dom.user_message.addEventListener("input", updateRuntimeView);
  dom.request_form.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (!runtimeState || !dom.user_message.value.trim()) return;
    try { await submitBody(await makeRequest(dom.user_message.value.trim())); }
    catch (error) { setNotice(dom.request_message, error.message || String(error), "danger"); }
  });
  dom.inspect_health.addEventListener("click", runHealthInspection);
  dom.resolve_request.addEventListener("click", () => { if (retryRequest) submitBody(retryRequest, true); });
  dom.lookup_form.addEventListener("submit", async (event) => {
    event.preventDefault();
    const runId = dom.lookup_run.value.trim();
    if (!runId || runId.length > 96) return;
    if (streamController) streamController.abort();
    dom.lookup_button.disabled = true;
    try {
      const snapshot = await readJson("/v1/runs/" + encodeURIComponent(runId));
      displayRun(snapshot);
      if (retryRequest && snapshot.request_id === retryRequest.request_id) {
        retryRequest = null;
        uncertainRequest = false;
        dom.resolve_request.hidden = true;
        updateRuntimeView();
      }
      setNotice(dom.request_message, "已读取 run_id：" + snapshot.run_id, "positive");
      if (!TERMINAL.has(snapshot.state) && snapshot.state !== "recovery_required") subscribeEvents(snapshot.run_id);
      else setStreamStatus("终态快照", "muted");
    } catch (error) { setNotice(dom.request_message, error.message || String(error), "danger"); }
    finally { dom.lookup_button.disabled = false; }
  });
  dom.refresh_run.addEventListener("click", refreshRun);
  dom.refresh_diagnostics.addEventListener("click", refreshDiagnostics);
  dom.cancel_run.addEventListener("click", async () => {
    const warning = "取消此 Agent run？这只是运行取消请求，不是 Microduck 物理急停，也不证明机器人已停止。";
    if (!currentRun || !globalThis.confirm(warning)) return;
    await mutateRun("/cancel", { reason: "Operator cancelled from Radxa console; this is not a hardware emergency stop." }, "取消请求已交给原 run。它不是物理急停。");
  });
  dom.approve_action.addEventListener("click", () => confirmAction(true));
  dom.reject_action.addEventListener("click", () => confirmAction(false));
  dom.ack_run.addEventListener("click", async () => {
    if (!globalThis.confirm("确认收到此原 run 的结果？这只提交运行 ACK，不代表机器人物理状态。")) return;
    await mutateRun("/ack", {}, "ACK 已提交到原 run。");
  });
  dom.operator_image.addEventListener("change", async () => {
    const file = dom.operator_image.files && dom.operator_image.files[0];
    if (!file) return;
    dom.operator_image.disabled = true;
    setNotice(dom.request_message, "正在本机压缩操作员图像。图像不会发送到第三方媒体服务。", "warning");
    try {
      const encoded = await encodeOperatorImage(file);
      operatorImage = encoded.part;
      if (previewUrl) URL.revokeObjectURL(previewUrl);
      const binary = atob(encoded.part.data);
      const bytes = Uint8Array.from(binary, (character) => character.charCodeAt(0));
      previewUrl = URL.createObjectURL(new Blob([bytes], { type: "image/jpeg" }));
      dom.preview_image.src = previewUrl;
      dom.preview_caption.textContent = "操作员附加图像 · " + encoded.width + " × " + encoded.height + " · " + (encoded.bytes / 1024).toFixed(0) + " KiB";
      dom.operator_preview.hidden = false;
      dom.remove_image.hidden = false;
      setNotice(dom.request_message, "图像已压缩并保存在本页面内存中；尚未提交。", "positive");
    } catch (error) {
      clearOperatorImage();
      setNotice(dom.request_message, error.message || String(error), "danger");
    } finally { updateRuntimeView(); }
  });
  dom.remove_image.addEventListener("click", clearOperatorImage);
  window.addEventListener("pagehide", () => {
    stopped = true;
    if (stateRefreshTimer) window.clearTimeout(stateRefreshTimer);
    stateRefreshTimer = null;
    if (streamController) streamController.abort();
    if (previewUrl) URL.revokeObjectURL(previewUrl);
  });

  updateRuntimeView();
  refreshRuntime();
})();
