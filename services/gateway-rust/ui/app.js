"use strict";
(() => {
    const BODY_LIMIT = 240 * 1024;
    const IMAGE_LIMIT = 160 * 1024;
    const MAX_TIMELINE_EVENTS = 100;
    const MAX_EVENT_DETAIL_CHARS = 1200;
    // Allow the host's 35 s task budget and three 15 s heartbeats on a remote link.
    const NETWORK_TIMEOUT_MS = 45_000;
    const CANCELLABLE = new Set(["accepted", "running", "waiting_confirmation"]);
    const TERMINAL = new Set(["cancelled", "completed_pending_ack", "completed", "failed"]);
    function element(id, type) {
        const node = document.getElementById(id);
        if (!(node instanceof type))
            throw new Error("控制台元素缺失或类型错误：" + id);
        return node;
    }
    const dom = {
        lookup_message: element("lookup-message", HTMLElement),
        run_feedback: element("run-feedback", HTMLElement),
        pending_feedback: element("pending-feedback", HTMLElement),
        run_details: element("run-details", HTMLElement),
        run_empty: element("run-empty", HTMLElement),
        gateway_host: element("gateway-host", HTMLElement),
        runtime_thread: element("runtime-thread", HTMLElement),
        runtime_fingerprint: element("runtime-fingerprint", HTMLElement),
        resource_profile: element("resource-profile", HTMLElement),
        memory_available: element("memory-available", HTMLElement),
        read_storage: element("read-storage", HTMLButtonElement),
        storage_message: element("storage-message", HTMLElement),
        storage_values: element("storage-values", HTMLElement),
        device_mode: element("device-mode", HTMLElement),
        motion_access: element("motion-access", HTMLElement),
        usage_active: element("usage-active", HTMLElement),
        usage_waiting: element("usage-waiting", HTMLElement),
        usage_free: element("usage-free", HTMLElement),
        usage_mode: element("usage-mode", HTMLElement),
        host_status: element("host-status", HTMLElement),
        freshness: element("freshness", HTMLElement),
        online_status: element("online-status", HTMLElement),
        connection_message: element("connection-message", HTMLElement),
        request_form: element("request-form", HTMLFormElement),
        user_message: element("user-message", HTMLTextAreaElement),
        request_hint: element("request-hint", HTMLElement),
        operator_image: element("operator-image", HTMLInputElement),
        remove_image: element("remove-image", HTMLButtonElement),
        operator_preview: element("operator-preview", HTMLElement),
        preview_image: element("preview-image", HTMLImageElement),
        preview_caption: element("preview-caption", HTMLElement),
        submit_request: element("submit-request", HTMLButtonElement),
        inspect_health: element("inspect-health", HTMLButtonElement),
        request_message: element("request-message", HTMLElement),
        resolve_request: element("resolve-request", HTMLButtonElement),
        run_state: element("run-state", HTMLElement),
        lookup_form: element("lookup-form", HTMLFormElement),
        lookup_run: element("lookup-run", HTMLInputElement),
        lookup_button: element("lookup-button", HTMLButtonElement),
        run_id: element("run-id", HTMLElement),
        request_id: element("request-id", HTMLElement),
        run_request: element("run-request", HTMLElement),
        run_sequence: element("run-sequence", HTMLElement),
        stream_status: element("stream-status", HTMLElement),
        run_message: element("run-message", HTMLElement),
        run_output: element("run-output", HTMLElement),
        timeline_status: element("timeline-status", HTMLElement),
        event_timeline: element("event-timeline", HTMLElement),
        refresh_diagnostics: element("refresh-diagnostics", HTMLButtonElement),
        diagnostics_status: element("diagnostics-status", HTMLElement),
        diagnostics_summary: element("diagnostics-summary", HTMLElement),
        diagnostics_output: element("diagnostics-output", HTMLElement),
        refresh_run: element("refresh-run", HTMLButtonElement),
        cancel_run: element("cancel-run", HTMLButtonElement),
        ack_run: element("ack-run", HTMLButtonElement),
        pending_confirmation: element("pending-confirmation", HTMLElement),
        pending_action: element("pending-action", HTMLElement),
        approve_action: element("approve-action", HTMLButtonElement),
        reject_action: element("reject-action", HTMLButtonElement),
        transport_status: element("transport-status", HTMLElement),
        refresh_state: element("refresh-state", HTMLButtonElement),
    };
    let runtimeState = null;
    let currentRun = null;
    let currentSnapshotSequence = 0;
    let lastAdmission = null;
    let runController = null;
    let storageController = null;
    let readingRun = false;
    let inFlightMutation = false;
    let retryRequest = null;
    let operatorImage = null;
    let pendingImage = null;
    let previewUrl = null;
    let stateRefreshPending = false;
    let stateRefreshTimer;
    let stopped = false;
    let outputBuffer = "";
    let outputFlushTimer;
    let timelineDropped = 0;
    let timelineIncomplete = false;
    let diagnosticsRunId = null;
    let diagnosticsPending = false;
    let diagnosticsStale = false;
    function record(value) {
        return value !== null && typeof value === "object" && !Array.isArray(value);
    }
    function nonempty(value) {
        return typeof value === "string" && value.trim().length > 0;
    }
    function isCount(value) {
        return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
    }
    function hasThread(value) {
        return record(value) && nonempty(value.thread_id) && nonempty(value.snapshot_fingerprint);
    }
    function matchesRequest(value, expected) {
        return value.request_id === expected.request_id && value.thread_id === expected.thread_id
            && value.snapshot_fingerprint === expected.snapshot_fingerprint
            && (!expected.trace_id || value.trace_id === expected.trace_id)
            && (!expected.agent_id || value.agent_id == null || value.agent_id === expected.agent_id);
    }
    function hasRun(value, runId, expected) {
        return hasThread(value) && value.run_id === runId && nonempty(value.request_id) && nonempty(value.trace_id)
            && (value.agent_id == null || nonempty(value.agent_id))
            && (!expected || matchesRequest(value, expected)) && nonempty(value.state) && states.has(value.state)
            && isCount(value.sequence);
    }
    function validAction(value) {
        return record(value) && nonempty(value.run_id) && typeof value.action_id === "string"
            && nonempty(value.tool_name) && typeof value.reason === "string";
    }
    function isSnapshot(value, runId, expected) {
        return hasRun(value, runId, expected) && nonempty(value.agent_id) && Array.isArray(value.messages)
            && (value.pending_action == null ? value.state !== "waiting_confirmation" : validAction(value.pending_action))
            && typeof value.recovery_required === "boolean" && typeof value.ack_required === "boolean";
    }
    function setText(node, value) {
        const text = value == null || value === "" ? "—" : String(value);
        if (node.textContent !== text)
            node.textContent = text;
    }
    function setTone(node, tone) {
        if (node.dataset.tone !== tone)
            node.dataset.tone = tone;
    }
    function setNotice(node, message, tone = "muted") {
        setText(node, message);
        setTone(node, tone);
    }
    function errorText(error) {
        return error instanceof Error ? error.message : String(error);
    }
    function bytesOf(value) {
        return new TextEncoder().encode(value).byteLength;
    }
    function randomId(prefix) {
        const bytes = new Uint8Array(16);
        crypto.getRandomValues(bytes);
        return prefix + "-" + Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
    }
    async function api(path, options = {}) {
        const headers = new Headers(options.headers || {});
        const mutation = options.method === "POST";
        if (!secureOrigin())
            throw new Error("请使用受信任的 HTTPS 连接网关。");
        if (mutation) {
            headers.set("Content-Type", "application/json");
            headers.set("X-Claw-Console", "1");
        }
        let response;
        try {
            response = await fetch(path, { ...options, headers, mode: "same-origin", redirect: "error", credentials: "same-origin", cache: "no-store" });
        }
        catch (error) {
            throw new Error("网关连接失败，请检查网络与服务状态。" + (error instanceof Error ? " (" + error.message + ")" : ""));
        }
        if (!response.ok) {
            let detail = "HTTP " + response.status;
            try {
                const body = await response.json();
                if (record(body) && typeof body.message === "string")
                    detail = body.message;
                else if (record(body) && typeof body.code === "string")
                    detail = body.code + ": " + detail;
            }
            catch { /* Keep the HTTP status when the gateway returned no JSON body. */ }
            if (response.status === 401)
                detail = "登录已过期或认证失败，请通过浏览器重新登录。";
            if (response.status === 413)
                detail = "请求超过网关或宿主的大小上限。";
            throw Object.assign(new Error(detail), { status: response.status });
        }
        return response;
    }
    async function readJson(path, options = {}) {
        const deadline = AbortSignal.timeout(NETWORK_TIMEOUT_MS);
        const signal = options.signal ? AbortSignal.any([deadline, options.signal]) : deadline;
        try {
            const response = await api(path, { ...options, signal });
            return response.status === 204 ? null : await response.json();
        }
        catch (error) {
            if (deadline.aborted)
                throw new Error("网关响应超时，请核对连接。");
            throw error;
        }
    }
    function secureOrigin() {
        return (location.protocol === "https:" && globalThis.isSecureContext)
            || (location.protocol === "http:" && (location.hostname === "localhost" || location.hostname === "127.0.0.1"));
    }
    function updateRunControls() {
        dom.run_details.hidden = !currentRun;
        dom.run_empty.hidden = !!currentRun;
        const busy = inFlightMutation || readingRun;
        const cancellable = currentRun && CANCELLABLE.has(currentRun.state);
        const confirmable = currentRun?.state === "waiting_confirmation"
            && !currentRun.recovery_required && validAction(currentRun.pending_action);
        dom.lookup_button.disabled = inFlightMutation || !secureOrigin();
        dom.lookup_run.disabled = dom.lookup_button.disabled;
        dom.refresh_run.disabled = !currentRun || busy;
        dom.refresh_diagnostics.disabled = !currentRun || diagnosticsPending || readingRun;
        dom.cancel_run.disabled = !cancellable || busy;
        const needsAck = currentRun?.state === "completed_pending_ack" && currentRun.ack_required;
        dom.ack_run.hidden = !needsAck;
        dom.ack_run.disabled = !needsAck || !!currentRun?.recovery_required || busy;
        dom.pending_confirmation.hidden = !confirmable;
        dom.approve_action.disabled = !confirmable || busy;
        dom.reject_action.disabled = !confirmable || busy;
    }
    function updateSubmitButton() {
        dom.submit_request.disabled = dom.user_message.disabled || !!pendingImage || !dom.user_message.value.trim();
    }
    function updateRuntimeView() {
        const processingImage = !!pendingImage;
        const status = runtimeState?.resource_status;
        const allowed = record(status) ? status.online_allowed : null;
        const busy = !runtimeState || inFlightMutation || !!retryRequest;
        const disabled = busy || allowed !== true;
        dom.user_message.disabled = disabled;
        dom.operator_image.disabled = disabled || processingImage;
        dom.remove_image.disabled = inFlightMutation || !!retryRequest;
        updateSubmitButton();
        dom.inspect_health.disabled = busy || processingImage;
        dom.resolve_request.hidden = !retryRequest;
        dom.resolve_request.disabled = inFlightMutation || !runtimeState;
        dom.request_form.setAttribute("aria-busy", String(inFlightMutation || processingImage));
        if (allowed === true)
            setNotice(dom.online_status, "允许", "positive");
        else if (allowed === false)
            setNotice(dom.online_status, "受限", "warning");
        else
            setNotice(dom.online_status, "未知");
        let hint = "";
        if (retryRequest)
            hint = "上次提交结果未知，请先使用原请求找回任务。";
        else if (runtimeState && allowed !== true) {
            const reason = record(status) && nonempty(status.message) ? status.message : "在线请求暂不可用。";
            hint = reason + " 仍可执行只读健康巡检。";
        }
        if (dom.request_hint.textContent !== hint)
            dom.request_hint.textContent = hint;
    }
    function formatBytes(value) {
        if (!isCount(value))
            return "—";
        return value < 1024 * 1024 ? value + " B" : (value / (1024 * 1024)).toFixed(1) + " MiB";
    }
    function sameHostSnapshot(value, expected) {
        return hasThread(value) && value.thread_id === expected.thread_id
            && value.snapshot_fingerprint === expected.snapshot_fingerprint;
    }
    async function readStorage() {
        if (!runtimeState || storageController)
            return;
        const expected = runtimeState;
        storageController = new AbortController();
        const { signal } = storageController;
        dom.read_storage.disabled = true;
        dom.storage_values.hidden = true;
        setNotice(dom.storage_message, "正在读取存储…");
        try {
            const data = await readJson("/v1/runtime?storage=1", { signal });
            if (signal.aborted)
                return;
            if (!sameHostSnapshot(data, expected) || !record(data) || !record(data.storage_status)) {
                throw new Error("当前配置下未取得有效的存储快照。");
            }
            const storage = data.storage_status;
            const fields = [
                ["记忆库", "memory_database_bytes"], ["图数据库", "graph_database_bytes"],
                ["记忆库 WAL", "memory_wal_bytes"], ["图数据库 WAL", "graph_wal_bytes"],
                ["媒体", "media_file_bytes"], ["日志", "logs_bytes"], ["已预留", "reserved_bytes"],
            ];
            const rows = fields.map(([name, field]) => {
                const row = document.createElement("div");
                const label = document.createElement("dt");
                const value = document.createElement("dd");
                label.textContent = name;
                value.textContent = formatBytes(storage[field]);
                row.append(label, value);
                return row;
            });
            dom.storage_values.replaceChildren(...rows);
            dom.storage_values.hidden = false;
            setNotice(dom.storage_message, "采样于 " + new Date().toLocaleTimeString("zh-CN", { hour12: false }));
        }
        catch (error) {
            if (!signal.aborted)
                setNotice(dom.storage_message, errorText(error), "danger");
        }
        finally {
            if (!signal.aborted) {
                storageController = null;
                dom.read_storage.disabled = !runtimeState;
            }
        }
    }
    async function refreshRuntime() {
        if (stateRefreshPending || stopped)
            return;
        window.clearTimeout(stateRefreshTimer);
        if (!secureOrigin()) {
            setNotice(dom.host_status, "需要 HTTPS", "danger");
            setNotice(dom.transport_status, "连接不受信任", "danger");
            setNotice(dom.connection_message, "局域网访问需要 HTTPS，请通过受信任的地址打开控制台。", "danger");
            dom.refresh_state.disabled = true;
            return;
        }
        stateRefreshPending = true;
        const previous = runtimeState;
        dom.refresh_state.disabled = true;
        dom.refresh_state.setAttribute("aria-busy", "true");
        try {
            const state = await readJson("/v1/runtime");
            if (record(state) && state.mode === "storage_recovery") {
                runtimeState = null;
                setNotice(dom.host_status, "存储恢复中", "warning");
                setNotice(dom.connection_message, limitedText(state.startup_error ?? state.storage_diagnostic, 1000), "warning");
            }
            else {
                if (!hasThread(state))
                    throw new Error("宿主未返回有效的线程 ID 与配置指纹，任务提交已停用。");
                runtimeState = state;
                setNotice(dom.host_status, "已连接", "positive");
                dom.connection_message.textContent = "";
            }
            setText(dom.freshness, new Date().toLocaleTimeString("zh-CN", { hour12: false }));
            setNotice(dom.transport_status, location.protocol === "https:" ? "HTTPS / TLS" : "本机 HTTP", "positive");
        }
        catch (error) {
            runtimeState = null;
            setText(dom.freshness, "—");
            setNotice(dom.host_status, record(error) && error.status === 401 ? "需认证" : "连接失败", "danger");
            setNotice(dom.connection_message, errorText(error), "danger");
            setNotice(dom.transport_status, "不可用", "danger");
        }
        finally {
            if (previous && !sameHostSnapshot(runtimeState, previous)) {
                storageController?.abort();
                storageController = null;
                dom.storage_values.replaceChildren();
                dom.storage_values.hidden = true;
                setNotice(dom.storage_message, "按需扫描宿主存储。");
            }
            dom.read_storage.disabled = !runtimeState || !!storageController;
            const resources = runtimeState?.resource_status;
            const profile = record(resources) ? resources.profile : null;
            setText(dom.resource_profile, nonempty(profile) ? profile : "—");
            setText(dom.memory_available, formatBytes(record(resources) ? resources.memory_available_bytes : null));
            setText(dom.runtime_thread, runtimeState?.thread_id ?? "暂无");
            setText(dom.runtime_fingerprint, runtimeState?.snapshot_fingerprint ?? "暂无");
            const manifest = runtimeState?.microduck;
            setText(dom.device_mode, record(manifest) ? "已配置" : runtimeState ? "未报告配置" : "未知");
            const motion = record(manifest) ? manifest.motion_available : null;
            setText(dom.motion_access, motion === true ? "已配置" : motion === false ? "未启用" : "未知");
            const usage = record(runtimeState?.resource_usage) ? runtimeState.resource_usage : {};
            setText(dom.usage_active, isCount(usage.active) ? usage.active : "—");
            setText(dom.usage_waiting, isCount(usage.waiting) ? usage.waiting : "—");
            setText(dom.usage_free, isCount(usage.available_active) ? usage.available_active : "—");
            const mode = runtimeState?.resource_usage_mode;
            setText(dom.usage_mode, mode === "diagnostic" ? "诊断队列" : mode === "ordinary" ? "常规队列" : "当前队列");
            stateRefreshPending = false;
            dom.refresh_state.disabled = false;
            dom.refresh_state.setAttribute("aria-busy", "false");
            updateRuntimeView();
            if (!stopped && document.visibilityState === "visible")
                stateRefreshTimer = window.setTimeout(refreshRuntime, 5000);
        }
    }
    function runtimeMessageText(content) {
        if (typeof content === "string")
            return content;
        if (!record(content))
            return "";
        if (typeof content.text === "string")
            return content.text;
        if (!Array.isArray(content.content))
            return "";
        return content.content.map((part) => {
            if (!record(part))
                return "";
            if (part.type === "text" && typeof part.text === "string")
                return part.text;
            if (part.type === "json")
                return JSON.stringify(part.value);
            if (part.type === "binary")
                return "[binary " + (part.mime_type || "unknown") + "]";
            if (part.type === "media" && record(part.reference))
                return "[media " + (part.reference.mime_type || "unknown") + "]";
            return "";
        }).filter(Boolean).join("\n");
    }
    function limitedText(value, limit) {
        if (value == null)
            return "未提供";
        const text = typeof value === "string" ? value : JSON.stringify(value, null, 2);
        if (text == null || text === "")
            return "未提供";
        return text.length > limit ? text.slice(0, limit) + "\n…（详情已截断）" : text;
    }
    const states = new Map([
        ["accepted", ["已受理", "muted"]],
        ["running", ["运行中", "positive"]],
        ["waiting_confirmation", ["等待确认", "warning"]],
        ["recovery_required", ["待恢复核对", "danger"]],
        ["cancelling", ["正在取消", "warning"]],
        ["cancelled", ["已取消", "muted"]],
        ["completed_pending_ack", ["结果待签收", "warning"]],
        ["completed", ["已完成", "positive"]],
        ["failed", ["失败", "danger"]],
    ]);
    const eventTypes = new Map([
        ["tool_started", "开始调用"], ["tool_completed", "调用结束"],
        ["confirmation_required", "需要批准"], ["recovery_required", "需要恢复核对"],
        ["completed", "执行结束"], ["failed", "执行失败"],
        ["cancelled", "取消操作"], ["ack_required", "需要签收"],
    ]);
    function showState(node, state) {
        const [label, tone] = states.get(state) ?? [state, "muted"];
        setNotice(node, label, tone);
    }
    function updateTimelineStatus() {
        const count = dom.event_timeline.childElementCount;
        let message = count ? "已接收 " + count + " 条事件" : "尚无事件";
        if (timelineIncomplete)
            message += " · 仅显示已接收的事件，早期记录或缺失序号不可用";
        if (timelineDropped)
            message += " · 已移除最早的 " + timelineDropped + " 条";
        setNotice(dom.timeline_status, message, timelineIncomplete || timelineDropped ? "warning" : "muted");
    }
    function markDiagnosticsStale() {
        if (diagnosticsRunId !== currentRun?.run_id || diagnosticsStale)
            return;
        diagnosticsStale = true;
        setNotice(dom.diagnostics_status, "任务已更新，当前仍显示上次的诊断。", "warning");
    }
    function appendTimelineEvent(event, kind) {
        const label = nonempty(kind.type) && eventTypes.get(kind.type);
        if (!label)
            return;
        const item = document.createElement("li");
        const fields = Object.entries(kind).filter(([key]) => key !== "type");
        const heading = document.createElement(fields.length ? "summary" : "div");
        heading.className = "event-heading";
        const sequence = document.createElement("span");
        sequence.className = "event-sequence";
        sequence.textContent = "#" + event.sequence;
        const type = document.createElement("strong");
        type.textContent = label + (nonempty(kind.tool_name) ? " · " + kind.tool_name : "");
        const status = document.createElement("span");
        status.className = "event-state";
        if (kind.is_error === true)
            setNotice(status, "调用出错", "danger");
        else
            showState(status, event.state);
        heading.append(sequence, type, status);
        if (fields.length) {
            const details = document.createElement("details");
            const detail = document.createElement("pre");
            detail.className = "event-detail";
            detail.textContent = limitedText(Object.fromEntries(fields), MAX_EVENT_DETAIL_CHARS);
            details.append(heading, detail);
            item.append(details);
        }
        else
            item.append(heading);
        dom.event_timeline.append(item);
        if (dom.event_timeline.childElementCount > MAX_TIMELINE_EVENTS) {
            dom.event_timeline.firstElementChild?.remove();
            timelineDropped += 1;
        }
        updateTimelineStatus();
    }
    async function refreshDiagnostics() {
        if (!currentRun || diagnosticsPending || readingRun)
            return;
        const { run_id: runId, sequence, state } = currentRun;
        diagnosticsPending = true;
        dom.diagnostics_summary.setAttribute("aria-busy", "true");
        updateRunControls();
        setNotice(dom.diagnostics_status, "正在读取诊断…");
        try {
            const data = await readJson("/v1/runs/" + encodeURIComponent(runId) + "/diagnostics");
            if (currentRun.run_id !== runId)
                return;
            if (!record(data) || data.run_id !== runId || data.snapshot_fingerprint !== currentRun.snapshot_fingerprint) {
                throw new Error("诊断与当前任务的运行 ID 或配置指纹不一致。");
            }
            diagnosticsRunId = runId;
            diagnosticsStale = currentRun.sequence !== sequence || currentRun.state !== state;
            const rows = [];
            for (const name of ["budget", "persisted_budget", "agent_context_budget", "storage_tail", "graph_writes",
                "actions", "cancelled", "worker_settled", "next_graph_cursor"]) {
                const row = document.createElement("div");
                const label = document.createElement("dt");
                label.textContent = name;
                const content = document.createElement("dd");
                content.textContent = limitedText(data[name], 2000);
                row.append(label, content);
                rows.push(row);
            }
            dom.diagnostics_summary.replaceChildren(...rows);
            setText(dom.diagnostics_output, limitedText(data, 24000));
            let message = diagnosticsStale ? "读取期间任务已更新，请按需刷新。" : "已读取诊断。";
            if (data.next_graph_cursor)
                message += " 宿主仍有后续记录，当前接口仅返回这一页。";
            setNotice(dom.diagnostics_status, message, diagnosticsStale || data.next_graph_cursor ? "warning" : "positive");
        }
        catch (error) {
            if (currentRun.run_id !== runId)
                return;
            diagnosticsRunId = null;
            diagnosticsStale = false;
            dom.diagnostics_summary.replaceChildren();
            setText(dom.diagnostics_output, "—");
            setNotice(dom.diagnostics_status, errorText(error), "danger");
        }
        finally {
            diagnosticsPending = false;
            dom.diagnostics_summary.setAttribute("aria-busy", "false");
            updateRunControls();
        }
    }
    function clearRunFeedback() {
        dom.run_feedback.textContent = "";
        dom.pending_feedback.textContent = "";
    }
    function revealFeedback(node, scroll) {
        // Disabling the original button blurs it. Respect any later navigation.
        if (document.activeElement !== document.body || window.scrollY !== scroll)
            return;
        node.focus({ preventScroll: true });
        node.scrollIntoView({ block: "nearest" });
    }
    function latestMessage(messages, role) {
        for (let i = messages.length - 1; i >= 0; i--) {
            const item = messages[i];
            if (record(item) && nonempty(item.role) && item.role.toLowerCase() === role) {
                return runtimeMessageText(item.content);
            }
        }
        return "";
    }
    function displayRun(snapshot, runId, expected) {
        if (!isSnapshot(snapshot, runId, expected))
            throw new Error("运行快照不完整或与当前请求不符。");
        const snapshotSequence = snapshot.sequence;
        const retainOutput = currentRun?.run_id === runId && snapshotSequence < currentRun.sequence;
        if (lastAdmission?.run_id === runId && !matchesRequest(snapshot, lastAdmission)) {
            throw new Error("运行快照与受理回执不符。");
        }
        if (currentRun?.run_id === runId) {
            if (!matchesRequest(snapshot, currentRun))
                throw new Error("运行快照的请求身份有变，请核对运行编号。");
            // ACK and recovery can change a terminal receipt without advancing the event cursor.
            const acknowledged = currentRun.state === "completed_pending_ack" && snapshot.state === "completed";
            const recovery = snapshot.state === "recovery_required" && snapshot.recovery_required === true;
            if (snapshot.sequence < currentSnapshotSequence || (TERMINAL.has(currentRun.state)
                && snapshot.state !== currentRun.state && !acknowledged && !recovery)) {
                throw new Error("快照早于当前回执，已保留较新的结果。");
            }
            // Volatile tokens can advance the cursor beyond the durable snapshot.
            if (retainOutput)
                snapshot.sequence = currentRun.sequence;
            if (snapshot.sequence > currentRun.sequence)
                timelineIncomplete = true;
            if (snapshot.sequence !== currentRun.sequence || snapshot.state !== currentRun.state)
                markDiagnosticsStale();
        }
        else {
            clearRunFeedback();
            timelineDropped = 0;
            timelineIncomplete = snapshot.sequence > 0;
            dom.event_timeline.replaceChildren();
            diagnosticsRunId = null;
            diagnosticsStale = false;
            dom.diagnostics_summary.replaceChildren();
            setText(dom.diagnostics_output, "—");
            setNotice(dom.diagnostics_status, "按需读取此任务的诊断。");
        }
        currentRun = snapshot;
        currentSnapshotSequence = snapshotSequence;
        showState(dom.run_state, snapshot.state);
        setText(dom.run_id, runId);
        setText(dom.request_id, snapshot.request_id);
        setText(dom.run_sequence, snapshot.sequence);
        dom.run_request.textContent = latestMessage(snapshot.messages, "user").slice(0, 2000);
        const error = record(snapshot.error) && nonempty(snapshot.error.message) ? snapshot.error.message : "";
        const output = latestMessage(snapshot.messages, "assistant") || error;
        if (!retainOutput) {
            window.clearTimeout(outputFlushTimer);
            outputFlushTimer = undefined;
            outputBuffer = "";
            setText(dom.run_output, output.slice(-24000) || "暂无文本输出");
        }
        let message = error;
        if (!message && snapshot.recovery_required)
            message = "外部操作结果未知，请按恢复流程核对。";
        if (!message && snapshot.ack_required)
            message = "请确认已收到结果。";
        dom.run_message.textContent = message;
        setTone(dom.run_message, error || snapshot.recovery_required ? "danger" : "muted");
        setText(dom.pending_action, snapshot.pending_action ? JSON.stringify(snapshot.pending_action, null, 2) : "");
        updateRunControls();
        updateTimelineStatus();
        return snapshot;
    }
    async function loadRun(runId, expected) {
        runController?.abort();
        const controller = new AbortController();
        const { signal } = controller;
        runController = controller;
        readingRun = true;
        updateRunControls();
        setNotice(dom.stream_status, "同步中…");
        try {
            const value = await readJson("/v1/runs/" + encodeURIComponent(runId), { signal });
            if (signal.aborted)
                return;
            const snapshot = displayRun(value, runId, expected);
            if (TERMINAL.has(snapshot.state) || snapshot.state === "recovery_required") {
                setNotice(dom.stream_status, "快照已同步");
            }
            else {
                void subscribeEvents(runId, controller);
            }
            return snapshot;
        }
        catch (error) {
            if (signal.aborted)
                return;
            if (currentRun && !TERMINAL.has(currentRun.state)
                && currentRun.state !== "recovery_required") {
                void subscribeEvents(currentRun.run_id, controller);
            }
            else {
                setNotice(dom.stream_status, "同步失败，需刷新", "warning");
            }
            throw error;
        }
        finally {
            if (!signal.aborted) {
                readingRun = false;
                updateRunControls();
            }
        }
    }
    async function refreshRun(manual = false) {
        if (!currentRun)
            return;
        const scroll = window.scrollY;
        if (manual)
            clearRunFeedback();
        try {
            if (await loadRun(currentRun.run_id, currentRun) && manual) {
                setNotice(dom.run_feedback, "回执已刷新。", "positive");
                revealFeedback(dom.run_feedback, scroll);
            }
        }
        catch (error) {
            setNotice(dom.run_feedback, errorText(error), "danger");
            if (manual)
                revealFeedback(dom.run_feedback, scroll);
        }
    }
    function appendRunText(text) {
        if (!text)
            return;
        outputBuffer = (outputBuffer + text).slice(-24000);
        if (outputFlushTimer)
            return;
        outputFlushTimer = window.setTimeout(() => {
            outputFlushTimer = undefined;
            const previous = dom.run_output.textContent;
            const prefix = previous === "暂无文本输出" ? "" : previous ?? "";
            setText(dom.run_output, (prefix + outputBuffer).slice(-24000));
            outputBuffer = "";
        }, 75);
    }
    function consumeEventPayload(name, raw, runId) {
        const event = JSON.parse(raw);
        if (currentRun?.run_id !== runId)
            return;
        if (name === "snapshot") {
            displayRun(event, runId, currentRun);
            return;
        }
        if (!hasRun(event, runId, currentRun) || !record(event.kind) || !nonempty(event.kind.type)) {
            throw new Error("事件身份或格式与当前任务不符。");
        }
        const kind = event.kind;
        if (kind.type === "snapshot") {
            if (!record(kind.snapshot) || kind.snapshot.sequence !== event.sequence || kind.snapshot.state !== event.state) {
                throw new Error("快照与事件序号或状态不一致。");
            }
            displayRun(kind.snapshot, runId, currentRun);
            return;
        }
        if (event.sequence <= currentRun.sequence)
            return;
        if (event.sequence !== currentRun.sequence + 1) {
            timelineIncomplete = true;
            updateTimelineStatus();
            markDiagnosticsStale();
            void refreshRun();
            return;
        }
        currentRun.sequence = event.sequence;
        setText(dom.run_sequence, event.sequence);
        appendTimelineEvent(event, kind);
        markDiagnosticsStale();
        showState(dom.run_state, event.state);
        if (kind.type === "token" && typeof kind.content === "string")
            appendRunText(kind.content);
        if (record(kind.message))
            appendRunText(runtimeMessageText(kind.message.content));
        if (TERMINAL.has(event.state) || event.state === "waiting_confirmation" || event.state === "recovery_required"
            || kind.type === "cancelled" || kind.type === "ack_required") {
            void refreshRun();
        }
        else if (currentRun.state !== event.state) {
            currentRun.state = event.state;
            updateRunControls();
        }
    }
    async function subscribeEvents(runId, controller) {
        const { signal } = controller;
        const path = "/v1/runs/" + encodeURIComponent(runId);
        function idle() {
            if (signal.aborted)
                return;
            controller.abort();
            setNotice(dom.stream_status, "连接超时，需刷新", "warning");
            setNotice(dom.run_feedback, "事件流未收到心跳，请刷新原任务。", "warning");
        }
        let watchdog = window.setTimeout(idle, NETWORK_TIMEOUT_MS);
        setNotice(dom.stream_status, "连接中…");
        try {
            const response = await api(path + "/events", { signal });
            if (signal.aborted)
                return;
            if (!response.body)
                throw new Error("浏览器未提供事件流读取接口。");
            setNotice(dom.stream_status, "已连接", "positive");
            const reader = response.body.getReader();
            const decoder = new TextDecoder();
            let buffer = "";
            while (!signal.aborted) {
                const result = await reader.read();
                if (signal.aborted)
                    return;
                if (result.done)
                    break;
                window.clearTimeout(watchdog);
                watchdog = window.setTimeout(idle, NETWORK_TIMEOUT_MS);
                buffer += decoder.decode(result.value, { stream: true });
                if (buffer.length > 512 * 1024)
                    throw new Error("事件流缓冲超过上限。");
                let boundary;
                while ((boundary = /\r?\n\r?\n/.exec(buffer))) {
                    const block = buffer.slice(0, boundary.index);
                    buffer = buffer.slice(boundary.index + boundary[0].length);
                    let name = "message";
                    const data = [];
                    for (const line of block.split(/\r?\n/)) {
                        if (line.startsWith("event: "))
                            name = line.slice(7);
                        else if (line.startsWith("data: "))
                            data.push(line.slice(6));
                    }
                    if (data.length)
                        consumeEventPayload(name, data.join("\n"), runId);
                    if (signal.aborted)
                        return;
                }
            }
            if (signal.aborted || currentRun?.run_id !== runId)
                return;
            setNotice(dom.stream_status, "事件流关闭，正在同步…", "warning");
            window.clearTimeout(watchdog);
            const snapshot = await readJson(path, { signal });
            if (signal.aborted || currentRun?.run_id !== runId)
                return;
            displayRun(snapshot, runId, currentRun);
            setNotice(dom.stream_status, "流已关闭，快照已同步");
        }
        catch (error) {
            if (signal.aborted)
                return;
            controller.abort();
            setNotice(dom.stream_status, "已断开，需刷新", "warning");
            setNotice(dom.run_feedback, errorText(error), "warning");
        }
        finally {
            window.clearTimeout(watchdog);
        }
    }
    function assertAdmission(value, body) {
        if (!record(value) || !matchesRequest(value, body) || !nonempty(value.run_id)
            || !nonempty(value.trace_id) || !nonempty(value.agent_id) || typeof value.replay !== "boolean"
            || (currentRun?.run_id === value.run_id && !matchesRequest(value, currentRun))
            || (lastAdmission?.run_id === value.run_id && !matchesRequest(value, lastAdmission))) {
            throw new Error("受理回执与原请求不符。");
        }
    }
    function clearDraft() {
        dom.user_message.value = "";
        clearOperatorImage();
    }
    async function submitBody(body, health) {
        if (inFlightMutation || pendingImage || (retryRequest && body !== retryRequest.body))
            return;
        const payload = JSON.stringify(body);
        if (bytesOf(payload) > BODY_LIMIT) {
            setNotice(dom.request_message, "请求超过 240 KiB，请缩小图片或缩短文字。", "danger");
            return;
        }
        const scroll = window.scrollY;
        const label = health ? "只读健康巡检" : "任务";
        if (readingRun) {
            runController?.abort();
            readingRun = false;
            setNotice(dom.stream_status, "同步已取消，需刷新", "warning");
        }
        inFlightMutation = true;
        updateRuntimeView();
        updateRunControls();
        dom.lookup_message.textContent = "";
        setNotice(dom.request_message, retryRequest ? "正在用原请求重试…" : "正在提交" + label + "…");
        let runId;
        try {
            const accepted = await readJson("/v1/runs", { method: "POST", body: payload });
            assertAdmission(accepted, body);
            runId = accepted.run_id;
            lastAdmission = accepted;
            retryRequest = null;
            if (!health)
                clearDraft();
            setNotice(dom.request_message, label + "已受理。", "positive");
            await loadRun(runId, body);
        }
        catch (error) {
            if (runId) {
                dom.lookup_run.value = runId;
                setNotice(dom.request_message, "已受理，读取回执失败。请查询原编号 " + runId + "。" + errorText(error), "danger");
            }
            else {
                const status = record(error) ? error.status : undefined;
                // A rejected replay cannot establish the result of the original submission.
                const uncertain = !!retryRequest || typeof status !== "number" || status >= 500 || status === 408 || status === 429;
                retryRequest = uncertain ? { body, health } : null;
                const guidance = uncertain ? " 结果未知，重试将复用原请求编号和内容。" : " 请修正后重新提交。";
                setNotice(dom.request_message, errorText(error) + guidance, "danger");
            }
            revealFeedback(dom.request_message, scroll);
        }
        finally {
            inFlightMutation = false;
            updateRuntimeView();
            updateRunControls();
        }
    }
    function startRequest(health) {
        if (!runtimeState || (health ? dom.inspect_health.disabled : dom.submit_request.disabled))
            return;
        const body = {
            thread_id: runtimeState.thread_id,
            request_id: randomId("console"),
            user_message: health ? "microduck health" : dom.user_message.value.trim(),
            snapshot_fingerprint: runtimeState.snapshot_fingerprint,
            agent_id: null,
        };
        if (!health && operatorImage)
            body.input_parts = [operatorImage];
        void submitBody(body, health);
    }
    async function mutateRun(path, body, success) {
        if (!currentRun || inFlightMutation || readingRun)
            return;
        const run = currentRun;
        const scroll = window.scrollY;
        const feedback = path === "/confirm" ? dom.pending_feedback : dom.run_feedback;
        clearRunFeedback();
        inFlightMutation = true;
        setNotice(feedback, "正在提交…");
        updateRuntimeView();
        updateRunControls();
        try {
            const response = await readJson("/v1/runs/" + encodeURIComponent(run.run_id) + path, {
                method: "POST", body: JSON.stringify(body),
            });
            if (path === "/confirm") {
                assertAdmission(response, run);
                if (response.run_id !== run.run_id)
                    throw new Error("确认回执与原任务不符。");
            }
            else if (response !== null)
                throw new Error("网关返回了意外的操作回执。");
            await loadRun(run.run_id, run);
            setNotice(feedback, success, "positive");
        }
        catch (error) {
            setNotice(feedback, errorText(error) + " 请刷新原任务，核对操作结果。", "danger");
        }
        finally {
            inFlightMutation = false;
            updateRunControls();
            updateRuntimeView();
            revealFeedback(feedback, scroll);
        }
    }
    async function confirmAction(approved) {
        if (!currentRun || dom.approve_action.disabled)
            return;
        const label = approved ? "批准" : "拒绝";
        if (!globalThis.confirm(label + "此操作？\n\n" + JSON.stringify(currentRun.pending_action, null, 2)))
            return;
        await mutateRun("/confirm", {
            approved, snapshot_fingerprint: currentRun.snapshot_fingerprint, sequence: currentRun.sequence,
        }, "已提交" + label + "决定。");
    }
    function toBase64(bytes) {
        let binary = "";
        const chunk = 0x8000;
        for (let offset = 0; offset < bytes.length; offset += chunk)
            binary += String.fromCharCode(...bytes.subarray(offset, offset + chunk));
        return btoa(binary);
    }
    async function encodeOperatorImage(file, thread) {
        if (!file || !/^image\/(jpeg|png|webp)$/i.test(file.type))
            throw new Error("只支持 JPEG、PNG 或 WebP 操作员图像。");
        if (file.size > 12 * 1024 * 1024)
            throw new Error("源图像超过 12 MiB，未读取。");
        const bitmap = await createImageBitmap(file).catch((cause) => {
            throw new Error("无法打开这张图片，请选择其他图片后重试。", { cause });
        });
        try {
            let scale = Math.min(1, 1600 / Math.max(bitmap.width, bitmap.height));
            for (let attempt = 0; attempt < 8; attempt += 1) {
                const width = Math.max(1, Math.round(bitmap.width * scale));
                const height = Math.max(1, Math.round(bitmap.height * scale));
                const canvas = document.createElement("canvas");
                canvas.width = width;
                canvas.height = height;
                const context = canvas.getContext("2d", { alpha: false });
                if (!context)
                    throw new Error("浏览器无法创建图片压缩上下文。");
                context.fillStyle = "#ffffff";
                context.fillRect(0, 0, width, height);
                context.drawImage(bitmap, 0, 0, width, height);
                const blob = await new Promise((resolve) => canvas.toBlob(resolve, "image/jpeg", Math.max(.42, .76 - attempt * .045)));
                canvas.width = 0;
                canvas.height = 0;
                if (!blob)
                    throw new Error("浏览器无法压缩所选图像。");
                if (blob.size <= IMAGE_LIMIT) {
                    const bytes = new Uint8Array(await blob.arrayBuffer());
                    const part = { type: "image_base64", media_type: "image/jpeg", data: toBase64(bytes), detail: "auto" };
                    const prospective = {
                        thread_id: thread.thread_id,
                        request_id: "console-" + "0".repeat(32),
                        user_message: dom.user_message.value.trim(),
                        snapshot_fingerprint: thread.snapshot_fingerprint,
                        agent_id: null,
                        input_parts: [part],
                    };
                    if (bytesOf(JSON.stringify(prospective)) <= BODY_LIMIT)
                        return { part, width, height, blob };
                }
                scale *= .78;
            }
            throw new Error("图像压缩后仍会使请求超过 240 KiB，未保留附件。请改用更小的图像。");
        }
        finally {
            bitmap.close();
        }
    }
    function clearOperatorImage() {
        pendingImage = null;
        operatorImage = null;
        dom.operator_image.value = "";
        dom.operator_preview.hidden = true;
        dom.preview_image.removeAttribute("src");
        if (previewUrl)
            URL.revokeObjectURL(previewUrl);
        previewUrl = null;
        dom.remove_image.hidden = true;
        updateRuntimeView();
    }
    dom.refresh_state.addEventListener("click", refreshRuntime);
    dom.read_storage.addEventListener("click", readStorage);
    document.addEventListener("visibilitychange", () => {
        if (document.visibilityState === "hidden")
            window.clearTimeout(stateRefreshTimer);
        else
            void refreshRuntime();
    });
    dom.user_message.addEventListener("input", updateSubmitButton);
    dom.request_form.addEventListener("submit", (event) => {
        event.preventDefault();
        startRequest(false);
    });
    dom.inspect_health.addEventListener("click", () => startRequest(true));
    dom.resolve_request.addEventListener("click", () => {
        if (retryRequest)
            void submitBody(retryRequest.body, retryRequest.health);
    });
    dom.lookup_run.addEventListener("input", () => { dom.lookup_message.textContent = ""; });
    dom.lookup_form.addEventListener("submit", async (event) => {
        event.preventDefault();
        const runId = dom.lookup_run.value.trim();
        if (dom.lookup_button.disabled || !runId || runId.length > 96)
            return;
        setNotice(dom.lookup_message, "正在查询…");
        try {
            const snapshot = await loadRun(runId);
            if (!snapshot)
                return;
            const resolved = retryRequest && matchesRequest(snapshot, retryRequest.body);
            if (retryRequest && resolved) {
                if (!retryRequest.health)
                    clearDraft();
                retryRequest = null;
                updateRuntimeView();
            }
            if (resolved || (!retryRequest && lastAdmission?.run_id === runId)) {
                setNotice(dom.request_message, "已找回原请求的回执。", "positive");
            }
            setNotice(dom.lookup_message, "回执已更新。", "positive");
        }
        catch (error) {
            const retained = currentRun ? " 仍显示上次的回执。" : "";
            setNotice(dom.lookup_message, "查询失败。" + errorText(error) + retained, "danger");
        }
    });
    dom.refresh_run.addEventListener("click", () => refreshRun(true));
    dom.refresh_diagnostics.addEventListener("click", refreshDiagnostics);
    dom.cancel_run.addEventListener("click", async () => {
        if (dom.cancel_run.disabled || !globalThis.confirm("取消当前软件任务？物理急停需使用硬件接口。"))
            return;
        await mutateRun("/cancel", {
            reason: "Operator cancelled from Radxa console; this is not a hardware emergency stop.",
        }, "已提交取消请求。物理状态仍需单独核实。");
    });
    dom.approve_action.addEventListener("click", () => confirmAction(true));
    dom.reject_action.addEventListener("click", () => confirmAction(false));
    dom.ack_run.addEventListener("click", async () => {
        if (dom.ack_run.disabled || !globalThis.confirm("确认收到此任务的结果？签收仅记录软件回执。"))
            return;
        await mutateRun("/ack", {}, "已提交签收确认。");
    });
    dom.operator_image.addEventListener("change", async () => {
        const file = dom.operator_image.files?.[0];
        if (!file || !runtimeState)
            return;
        pendingImage = file;
        dom.remove_image.hidden = false;
        updateRuntimeView();
        setNotice(dom.request_message, "正在本机压缩图像…");
        try {
            const encoded = await encodeOperatorImage(file, runtimeState);
            if (pendingImage !== file)
                return;
            operatorImage = encoded.part;
            if (previewUrl)
                URL.revokeObjectURL(previewUrl);
            previewUrl = URL.createObjectURL(encoded.blob);
            dom.preview_image.src = previewUrl;
            dom.preview_caption.textContent = file.name + " · " + encoded.width + " × " + encoded.height
                + " · " + (encoded.blob.size / 1024).toFixed(0) + " KiB";
            dom.operator_preview.hidden = false;
            setNotice(dom.request_message, "图像已压缩，等待提交。", "positive");
        }
        catch (error) {
            if (pendingImage !== file)
                return;
            clearOperatorImage();
            setNotice(dom.request_message, errorText(error), "danger");
        }
        finally {
            if (pendingImage === file) {
                pendingImage = null;
                updateRuntimeView();
            }
        }
    });
    dom.remove_image.addEventListener("click", () => {
        clearOperatorImage();
        setNotice(dom.request_message, "已移除图像。");
        dom.operator_image.focus();
    });
    window.addEventListener("pagehide", (event) => {
        stopped = true;
        readingRun = false;
        window.clearTimeout(stateRefreshTimer);
        runController?.abort();
        if (!event.persisted && previewUrl)
            URL.revokeObjectURL(previewUrl);
    });
    window.addEventListener("pageshow", (event) => {
        if (!event.persisted)
            return;
        stopped = false;
        void refreshRuntime();
        void refreshRun();
    });
    setText(dom.gateway_host, location.host);
    updateRunControls();
    updateRuntimeView();
    void refreshRuntime();
})();
