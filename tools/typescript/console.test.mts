import assert from "node:assert/strict";
import { after, before, test, type TestContext } from "node:test";
import { fileURLToPath } from "node:url";
import { chromium, type Browser, type Page, type Request, type Route } from "playwright-core";

const thread = { thread_id: "lab", snapshot_fingerprint: "fp" };
const runtime = { ...thread, resource_status: { online_allowed: true } };
const storage = {
    ...thread,
    storage_status: { memory_database_bytes: 1_572_864, graph_database_bytes: 123, memory_wal_bytes: 0 },
};
const ui = new URL("../../services/gateway-rust/ui/", import.meta.url);
let browser: Browser;

before(async () => {
    const executablePath = process.env.CHROME_PATH;
    browser = await chromium.launch(executablePath ? { executablePath } : { channel: "chrome" });
});
after(() => browser?.close());

type Response = Parameters<Route["fulfill"]>[0];
type Routes = Record<string, (request: Request) => Response | Promise<Response>>;

async function openConsole(t: TestContext, api: Routes, origin = "https://gateway.test") {
    const page = await browser.newPage();
    page.setDefaultTimeout(8000);
    const errors: unknown[] = [];
    page.on("pageerror", error => errors.push(error));
    t.after(async () => {
        await page.close();
        assert.deepEqual(errors, []);
    });
    const routes: Routes = {
        "GET /": () => ({ path: fileURLToPath(new URL("index.html", ui)) }),
        "GET /styles.css": () => ({ path: fileURLToPath(new URL("styles.css", ui)) }),
        "GET /app.js": () => ({ path: fileURLToPath(new URL("app.js", ui)) }),
        "GET /v1/runtime": () => ({ json: runtime }),
        ...api,
    };
    await page.route("**/*", async route => {
        const request = route.request();
        const url = new URL(request.url());
        try {
            assert.equal(url.origin, origin);
            if (request.method() === "POST") {
                assert.equal(request.headers()["x-claw-console"], "1");
                assert.equal(request.headers()["content-type"], "application/json");
            }
            const key = request.method() + " " + url.pathname + url.search;
            assert.ok(routes[key], "Unexpected request: " + key);
            await route.fulfill(await routes[key](request));
        } catch (error) {
            errors.push(error);
            await route.abort();
        }
    });
    await page.goto(origin);
    return page;
}

function receipt(run_id: string, request_id = "request-" + run_id) {
    return { ...thread, run_id, request_id, trace_id: "trace-" + run_id, agent_id: "agent" };
}

function snapshot(run: ReturnType<typeof receipt>, state = "completed_pending_ack") {
    return { ...run, state, sequence: 4, messages: [], pending_action: null, error: null, ecc: null,
        recovery_required: false, ack_required: state === "completed_pending_ack" };
}

async function lookup(page: Page, id: string) {
    await page.locator("#lookup-run").fill(id);
    await page.locator("#lookup-button").click();
}

function deferred() {
    let resolve!: () => void;
    const promise = new Promise<void>(done => { resolve = done; });
    return { promise, resolve };
}

async function streamEvents(page: Page) {
    return page.evaluateHandle(() => {
        const streams: { controller: ReadableStreamDefaultController<Uint8Array>; signal?: AbortSignal | null }[] = [];
        const fetch = window.fetch.bind(window);
        window.fetch = async (input, options) => {
            if (!String(input).endsWith("/events")) return fetch(input, options);
            const body = new ReadableStream<Uint8Array>({
                start(controller) {
                    streams.push({ controller, signal: options?.signal });
                    options?.signal?.addEventListener("abort", () => controller.error(new DOMException("Aborted", "AbortError")));
                },
            });
            return new Response(body, { headers: { "content-type": "text/event-stream" } });
        };
        return streams;
    });
}

async function sendEvent(streams: Awaited<ReturnType<typeof streamEvents>>, name: string, data: unknown) {
    await streams.evaluate((items, event) => {
        items.at(-1)!.controller.enqueue(new TextEncoder().encode("event: " + event.name + "\ndata: " + JSON.stringify(event.data) + "\n\n"));
    }, { name, data });
}

async function openStorage(page: Page) {
    await page.locator("#storage-details > summary").click();
    return { read: page.getByRole("button", { name: "读取存储" }), values: page.locator("#storage-values") };
}

test("a mismatched admission requires explicit replay of the same request; ACK can settle at the same sequence", async t => {
    const submissions: string[] = [];
    let run = receipt("A");
    let state = "completed_pending_ack";
    let acknowledgements = 0;
    const page = await openConsole(t, {
        "POST /v1/runs": request => {
            submissions.push(request.postData()!);
            run = receipt("A", request.postDataJSON().request_id);
            if (submissions.length === 2) return { status: 401, json: {} };
            return { json: submissions.length === 1 ? { ...run, thread_id: "other", replay: false } : { ...run, replay: true } };
        },
        "GET /v1/runs/A": () => ({ json: snapshot(run, state) }),
        "POST /v1/runs/A/ack": request => {
            assert.deepEqual(request.postDataJSON(), {});
            acknowledgements++;
            state = "completed";
            return { body: "null", contentType: "application/json" };
        },
    });
    await page.locator("#user-message").fill("检查本机状态");
    await page.locator("#submit-request").click();
    await page.locator("#resolve-request").waitFor();
    assert.equal(submissions.length, 1);
    assert.ok(await page.locator("#inspect-health").isDisabled());
    assert.ok(await page.locator("#run-details").isHidden());
    await page.locator("#resolve-request").click();
    await page.locator("#request-message").filter({ hasText: "认证" }).waitFor();
    assert.ok(await page.locator("#resolve-request").isVisible());
    await page.locator("#resolve-request").click();
    await page.locator("#ack-run").waitFor();
    assert.deepEqual(submissions, Array(3).fill(submissions[0]));
    page.once("dialog", dialog => dialog.accept());
    await page.locator("#ack-run").click();
    await page.locator('#run-feedback[data-tone="positive"]').waitFor();
    assert.equal(acknowledgements, 1);
    assert.equal(await page.locator("#run-sequence").textContent(), "4");
    state = "completed_pending_ack";
    await lookup(page, "A");
    await page.locator('#lookup-message[data-tone="danger"]').waitFor();
    assert.ok(await page.locator("#ack-run").isHidden());
});

test("diagnostics are manual, and a delayed response cannot replace another run's data", async t => {
    let reads = 0;
    const pending = deferred();
    const page = await openConsole(t, {
        "GET /v1/runs/A": () => ({ json: snapshot(receipt("A")) }),
        "GET /v1/runs/B": () => ({ json: snapshot(receipt("B")) }),
        "GET /v1/runs/A/diagnostics": async () => {
            reads++;
            await pending.promise;
            return { json: { ...receipt("A"), actions: ["old-action"] } };
        },
    });
    await lookup(page, "A");
    await page.locator("#diagnostics-details > summary").click();
    assert.equal(reads, 0);
    await page.locator("#refresh-diagnostics").click();
    await page.locator('#diagnostics-summary[aria-busy="true"]').waitFor({ state: "attached" });
    await lookup(page, "B");
    await page.locator("#run-id").filter({ hasText: "B" }).waitFor({ state: "attached" });
    pending.resolve();
    await page.locator('#diagnostics-summary[aria-busy="false"]').waitFor({ state: "attached" });
    assert.equal(reads, 1);
    assert.equal(await page.locator("#run-id").textContent(), "B");
    assert.equal(await page.locator("#diagnostics-summary").textContent(), "");
    assert.ok(await page.locator("#ack-run").isEnabled());
});

test("a mismatched event envelope cannot activate an embedded ACK", async t => {
    const event = { ...receipt("B"), sequence: 5, state: "completed_pending_ack",
        kind: { type: "snapshot", snapshot: { ...snapshot(receipt("A")), sequence: 5 } } };
    const page = await openConsole(t, {
        "GET /v1/runs/A": () => ({ json: snapshot(receipt("A"), "running") }),
        "GET /v1/runs/A/events": () => ({ contentType: "text/event-stream", body: "data: " + JSON.stringify(event) + "\n\n" }),
    }, "https://robot.local:49306");
    assert.equal(await page.locator("#gateway-host").textContent(), "robot.local:49306");
    await lookup(page, "A");
    await page.locator('#run-feedback[data-tone="warning"]').waitFor();
    assert.equal(await page.locator("#run-sequence").textContent(), "4");
    assert.ok(await page.locator("#ack-run").isHidden());
});

test("refreshing after volatile tokens retains output and the subscription while durable and terminal rollbacks remain rejected", async t => {
    const run = receipt("A");
    let durable = { ...snapshot(run, "running"), messages: [] as unknown[] };
    const page = await openConsole(t, {
        "GET /v1/runs/A": () => ({ json: durable }),
        "GET /v1/runs/B": () => ({ json: { ...snapshot(receipt("B")), sequence: 1 } }),
    });
    const streams = await streamEvents(page);
    await lookup(page, "A");
    await page.waitForFunction(items => items.length === 1, streams);
    await sendEvent(streams, "snapshot", durable);
    await sendEvent(streams, "message", { ...run, sequence: 5, state: "running", kind: { type: "token", content: "第一段" } });
    await page.locator("#run-output").filter({ hasText: "第一段" }).waitFor();
    await page.locator("#refresh-run").click();
    await page.waitForFunction(items => items.length === 2, streams);
    assert.ok(await streams.evaluate(items => items[0].signal?.aborted));
    await page.locator('#run-feedback[data-tone="positive"]').waitFor();
    await sendEvent(streams, "snapshot", durable);
    await sendEvent(streams, "message", { ...run, sequence: 6, state: "running", kind: { type: "token", content: "第二段" } });
    await page.locator("#run-output").filter({ hasText: "第一段第二段" }).waitFor();
    assert.equal(await page.locator("#run-sequence").textContent(), "6");
    await sendEvent(streams, "message", { ...run, sequence: 7, state: "running", kind: { type: "token", content: "追加" } });
    await page.locator("#run-output").filter({ hasText: "第一段第二段追加" }).waitFor();
    durable = { ...durable, sequence: 6, messages: [{ role: "assistant", content: "持久文本" }] };
    await sendEvent(streams, "snapshot", durable);
    await sendEvent(streams, "snapshot", { ...durable, sequence: 5 });
    await page.locator('#run-feedback[data-tone="warning"]').waitFor();
    assert.equal(await page.locator("#run-sequence").textContent(), "7");
    assert.equal(await page.locator("#run-output").textContent(), "第一段第二段追加");
    durable = { ...snapshot(run), sequence: 8 };
    await page.locator("#refresh-run").click();
    await page.locator("#ack-run").waitFor();
    durable = { ...snapshot(run, "running"), sequence: 9 };
    await lookup(page, "A");
    await page.locator('#lookup-message[data-tone="danger"]').waitFor();
    assert.equal(await page.locator("#run-sequence").textContent(), "8");
    assert.ok(await page.locator("#ack-run").isEnabled());
    await lookup(page, "B");
    await page.locator('#lookup-message[data-tone="positive"]').waitFor();
    assert.equal(await page.locator("#run-id").textContent(), "B");
    assert.equal(await page.locator("#run-sequence").textContent(), "1");
});

for (const state of ["completed_pending_ack", "completed"]) {
    test("same-sequence durable recovery replaces " + state + " while invalid terminal transitions remain rejected", async t => {
        const run = receipt("A");
        let durable: Record<string, unknown> = snapshot(run, state);
        const page = await openConsole(t, { "GET /v1/runs/A": () => ({ json: durable }) });
        await page.setViewportSize({ width: state === "completed" ? 375 : 1440, height: 900 });
        await lookup(page, "A");
        await page.locator('#lookup-message[data-tone="positive"]').waitFor();
        const terminalLabel = await page.locator("#run-state").textContent();
        const recovery = { ...snapshot(run, "recovery_required"), recovery_required: true,
            error: { message: "签收记录写入失败，请核对原任务。" },
            pending_action: { run_id: "A", action_id: "recover", tool_name: "device_action", reason: "需要恢复核对" } };
        for (const invalid of [
            { ...recovery, sequence: 3 },
            { ...recovery, recovery_required: false },
            { ...recovery, request_id: "other" },
            { ...snapshot(run, "running"), sequence: 5 },
            { ...recovery, state: "running", sequence: 5 },
        ]) {
            durable = invalid;
            await lookup(page, "A");
            await page.locator('#lookup-message[data-tone="danger"]').waitFor();
            assert.equal(await page.locator("#run-state").textContent(), terminalLabel);
            assert.equal(await page.locator("#run-sequence").textContent(), "4");
        }
        durable = recovery;
        await page.locator("#refresh-run").click();
        await page.locator("#run-state").filter({ hasText: "待恢复核对" }).waitFor();
        assert.equal(await page.locator("#run-sequence").textContent(), "4");
        assert.equal(await page.locator("#run-message").getAttribute("data-tone"), "danger");
        assert.match(await page.locator("#run-message").textContent() ?? "", /签收记录写入失败/);
        assert.match(await page.locator("#pending-action").textContent() ?? "", /需要恢复核对/);
        assert.equal(await page.locator("#stream-status").textContent(), "快照已同步");
        for (const id of ["ack-run", "approve-action", "reject-action", "cancel-run"]) {
            assert.ok(await page.locator("#" + id).isDisabled(), id);
        }
    });
}

test("a recovery snapshot behind the volatile cursor updates the receipt without losing streamed output", async t => {
    const run = receipt("A");
    let durable: Record<string, unknown> = snapshot(run, "running");
    const page = await openConsole(t, { "GET /v1/runs/A": () => ({ json: durable }) });
    const streams = await streamEvents(page);
    await lookup(page, "A");
    await page.waitForFunction(items => items.length === 1, streams);
    await sendEvent(streams, "message", { ...run, sequence: 5, state: "running", kind: { type: "token", content: "已接收的文本" } });
    await page.locator("#run-output").filter({ hasText: "已接收的文本" }).waitFor();
    durable = { ...snapshot(run, "recovery_required"), recovery_required: true,
        error: { message: "审计写入失败，请核对原任务。" },
        pending_action: { run_id: "A", action_id: "recover", tool_name: "device_action", reason: "需要恢复核对" } };
    await page.locator("#refresh-run").click();
    await page.locator("#run-state").filter({ hasText: "待恢复核对" }).waitFor();
    assert.match(await page.locator("#run-message").textContent() ?? "", /审计写入失败/);
    assert.match(await page.locator("#pending-action").textContent() ?? "", /需要恢复核对/);
    assert.equal(await page.locator("#stream-status").textContent(), "快照已同步");
    assert.equal(await page.locator("#run-sequence").textContent(), "5");
    assert.equal(await page.locator("#run-output").textContent(), "已接收的文本");
    assert.ok(await page.locator("#cancel-run").isDisabled());
    assert.ok(await page.locator("#approve-action").isDisabled());
    assert.equal(await streams.evaluate(items => items.length), 1);
    assert.ok(await streams.evaluate(items => items[0].signal?.aborted));
});

for (const target of ["A", "B"]) {
    test("a failed lookup of " + target + " restores the displayed run subscription", async t => {
        const run = receipt("A");
        let fail = false;
        const page = await openConsole(t, {
            "GET /v1/runs/A": () => fail ? { status: 502, json: {} } : { json: snapshot(run, "running") },
            "GET /v1/runs/B": () => ({ status: 502, json: {} }),
        });
        const streams = await streamEvents(page);
        await lookup(page, "A");
        await page.waitForFunction(items => items.length === 1, streams);
        fail = true;
        await lookup(page, target);
        await page.locator('#lookup-message[data-tone="danger"]').waitFor();
        await page.waitForFunction(items => items.length === 2, streams);
        assert.ok(await streams.evaluate(items => items[0].signal?.aborted));
        await sendEvent(streams, "snapshot", snapshot(run, "running"));
        await sendEvent(streams, "message", { ...run, sequence: 5, state: "running", kind: { type: "token", content: "仍在接收" } });
        await page.locator("#run-output").filter({ hasText: "仍在接收" }).waitFor();
        assert.equal(await page.locator("#run-id").textContent(), "A");
    });
}

test("a corrupt image shows a Chinese recovery message and keeps the draft", async t => {
    const page = await openConsole(t, {});
    const draft = page.locator("#user-message");
    const image = page.locator("#operator-image");
    await draft.fill("核对设备状态");
    await image.setInputFiles({ name: "broken.png", mimeType: "image/png", buffer: Buffer.from("invalid image") });
    const error = page.locator('#request-message[data-tone="danger"]');
    await error.waitFor();
    assert.match(await error.innerText(), /无法打开这张图片.*选择其他图片/);
    assert.equal(await draft.inputValue(), "核对设备状态");
    assert.equal(await image.inputValue(), "");
    assert.ok(await page.locator("#operator-preview").isHidden());
    assert.ok(await page.locator("#submit-request").isEnabled());
    await image.setInputFiles({ name: "valid.png", mimeType: "image/png", buffer: await page.screenshot() });
    await page.locator("#operator-preview").waitFor();
    assert.equal(await draft.inputValue(), "核对设备状态");
});

test("restricted access allows only the fixed health inspection and keeps the draft", async t => {
    let online = true;
    let run = receipt("A");
    const page = await openConsole(t, {
        "GET /v1/runtime": () => ({ json: { ...thread, resource_status: { online_allowed: online } } }),
        "POST /v1/runs": request => {
            const body = request.postDataJSON();
            assert.equal(body.user_message, "microduck health");
            assert.equal(body.input_parts, undefined);
            run = receipt("A", body.request_id);
            return { json: { ...run, replay: false } };
        },
        "GET /v1/runs/A": () => ({ json: snapshot(run) }),
    });
    await page.locator("#user-message").fill("草稿");
    online = false;
    await page.locator("#refresh-state").click();
    await page.locator('#online-status[data-tone="warning"]').waitFor({ state: "attached" });
    assert.ok(await page.locator("#submit-request").isDisabled());
    assert.ok(await page.locator("#operator-image").isDisabled());
    await page.locator("#inspect-health").click();
    await page.locator("#ack-run").waitFor();
    assert.equal(await page.locator("#user-message").inputValue(), "草稿");
});

test("a malformed confirmation must not enable operator approval", async t => {
    const page = await openConsole(t, {
        "GET /v1/runs/A": () => ({ json: { ...snapshot(receipt("A"), "waiting_confirmation"), pending_action: {} } }),
    });
    await lookup(page, "A");
    await page.locator('#lookup-message:is([data-tone="danger"], [data-tone="positive"])').waitFor();
    assert.ok(await page.locator("#approve-action").isDisabled());
    assert.ok(await page.locator("#reject-action").isDisabled());
});

test("selecting B while A is loading leaves only B actionable", async t => {
    const pending = deferred();
    const page = await openConsole(t, {
        "GET /v1/runs/A": async () => {
            await pending.promise;
            return { json: snapshot(receipt("A"), "cancelled") };
        },
        "GET /v1/runs/B": () => ({ json: snapshot(receipt("B")) }),
    });
    const sent = page.waitForRequest("**/v1/runs/A");
    await lookup(page, "A");
    await sent;
    await lookup(page, "B");
    await page.locator("#ack-run").waitFor();
    pending.resolve();
    await page.locator("#identity-details summary").click();
    assert.equal(await page.locator("#run-id").textContent(), "B");
    assert.ok(await page.locator("#ack-run").isEnabled());
});

test("storage scans require an explicit request and use the current gateway port", async t => {
    let scans = 0;
    const page = await openConsole(t, {
        "GET /v1/runtime?storage=1": () => {
            scans++;
            return { json: storage };
        },
    }, "https://robot.local:8443");
    await page.locator('#host-status[data-tone="positive"]').waitFor();
    const { read, values } = await openStorage(page);
    await page.waitForRequest("**/v1/runtime");
    assert.equal(scans, 0);
    await read.press("Enter");
    await values.waitFor();
    assert.equal(scans, 1);
    assert.deepEqual(await values.locator("dd").allTextContents(), ["1.5 MiB", "123 B", "0 B", "—", "—", "—", "—"]);
});

for (const [reason, reply] of Object.entries({
    "an older host returning null": { ...thread, storage_status: null },
    "another thread": { ...storage, thread_id: "other" },
    "another configuration": { ...storage, snapshot_fingerprint: "other" },
})) {
    test("storage is unavailable for " + reason, async t => {
        const page = await openConsole(t, { "GET /v1/runtime?storage=1": () => ({ json: reply }) });
        const { read, values } = await openStorage(page);
        await read.click();
        await page.locator('#storage-message[data-tone="danger"]').waitFor();
        assert.ok(await values.isHidden());
        assert.ok(await read.isEnabled());
        assert.ok(await page.locator('#host-status[data-tone="positive"]').isVisible());
    });
}

test("a new fingerprint cancels a delayed scan and a new thread clears the next sample", async t => {
    let active = runtime;
    const pending = deferred();
    const page = await openConsole(t, {
        "GET /v1/runtime": () => ({ json: active }),
        "GET /v1/runtime?storage=1": async () => {
            if (active.snapshot_fingerprint === thread.snapshot_fingerprint) {
                await pending.promise;
                return { json: storage };
            }
            return { json: { ...active, storage_status: { graph_database_bytes: 321 } } };
        },
    }, "https://robot.local:49306");
    const { read, values } = await openStorage(page);
    const sent = page.waitForRequest("**/v1/runtime?storage=1");
    await read.click();
    const oldScan = await sent;
    assert.ok(await read.isDisabled());
    const cancelled = page.waitForEvent("requestfailed", request => request === oldScan);
    active = { ...runtime, snapshot_fingerprint: "fp-next" };
    await page.locator("#refresh-state").click();
    await page.locator("#runtime-fingerprint").filter({ hasText: "fp-next" }).waitFor({ state: "attached" });
    pending.resolve();
    await cancelled;
    assert.ok(await values.isHidden());
    await read.click();
    await values.filter({ hasText: "321 B" }).waitFor();
    active = { ...active, thread_id: "next" };
    await page.locator("#refresh-state").click();
    await page.locator("#runtime-thread").filter({ hasText: "next" }).waitFor({ state: "attached" });
    assert.ok(await values.isHidden());
    assert.equal(await values.textContent(), "");
});

test("a disconnect clears queue and storage data and keeps the draft through recovery", async t => {
    const connected = { json: { ...runtime, resource_usage: { active: 2, waiting: 0, available_active: 6 } } };
    let host: Response = connected;
    const page = await openConsole(t, {
        "GET /v1/runtime": () => host,
        "GET /v1/runtime?storage=1": () => ({ json: storage }),
    }, "https://fsq-test.local:8443");
    await page.locator("#user-message").fill("待提交");
    const { read, values } = await openStorage(page);
    await read.click();
    await values.waitFor();
    const counts = page.locator(".queue dd");
    assert.deepEqual(await counts.allTextContents(), ["2", "0", "6"]);
    host = { status: 502, json: { code: "unavailable" } };
    await page.locator("#refresh-state").click();
    await page.locator('#host-status[data-tone="danger"]').waitFor();
    assert.deepEqual(await counts.allTextContents(), ["—", "—", "—"]);
    assert.ok(await read.isDisabled());
    assert.ok(await values.isHidden());
    assert.equal(await values.textContent(), "");
    assert.ok(await page.locator("#submit-request").isDisabled());
    host = { json: { mode: "storage_recovery", startup_error: "恢复校验中" } };
    await page.locator("#refresh-state").click();
    await page.locator('#host-status[data-tone="warning"]').waitFor();
    assert.match(await page.locator("#connection-message").innerText(), /恢复校验中/);
    assert.ok(await read.isDisabled());
    assert.ok(await page.locator("#submit-request").isDisabled());
    host = connected;
    await page.locator("#refresh-state").click();
    await page.locator('#host-status[data-tone="positive"]').waitFor();
    assert.deepEqual(await counts.allTextContents(), ["2", "0", "6"]);
    assert.equal(await page.locator("#user-message").inputValue(), "待提交");
    assert.ok(await values.isHidden());
    await read.click();
    await values.filter({ hasText: "123 B" }).waitFor();
});

test("an insecure non-loopback page never contacts the API", async t => {
    const page = await openConsole(t, { "GET /v1/runtime": () => assert.fail("insecure runtime request") }, "http://gateway.test");
    await page.locator('#host-status[data-tone="danger"]').waitFor();
    for (const id of ["submit-request", "lookup-button", "inspect-health", "refresh-state", "read-storage"]) {
        assert.ok(await page.locator("#" + id).isDisabled(), id);
    }
});
