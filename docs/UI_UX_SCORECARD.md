# Interface review and acceptance

Use the [cross-platform design guidelines](../DESIGN.md) to review the changed interaction. Record which decision the operator needed to make, which status or evidence guided it, and what happened after the action.

## Replay the same task before and after the change

Use the same inputs, language, theme, viewport, motion preference and input method. Record the revision, local edits, fixture or build identity and screen scale. Label simulated responses. Use an isolated environment for actions that affect persistent state.

| Surface | Task | Acceptance criteria |
|---|---|---|
| Gateway connection | Load the page with delayed, denied, missing and valid runtime data. Disconnect and reconnect. | The operator can distinguish host connectivity, online admission, configured capabilities and observed device health. Unavailable actions have a reason. |
| Gateway submission | Keep a draft with an image, run a health check, then submit the draft. Simulate losing the response. | The inspection sends only the health request. The draft survives inspection. Recover an uncertain submission with its original request ID and identical body. |
| Gateway execution | Open a long confirmation, reject or approve it, then query a similar run ID while the original stream is delayed. Replay a sequence gap and an ACK at the same sequence. | The visible target matches the action. A stale reply cannot change the selection or reopen an acknowledged result. Missing history is identified. Diagnosis and cancellation feedback stay beside their controls. |
| GPUI | Switch threads with a draft, resize with navigation open and confirm a pending action by keyboard. | The draft, thread, focus and decision remain associated with the correct request. Check the native window in both themes. |
| TUI and CLI | Narrow the terminal during a confirmation. Pipe help and status with `NO_COLOR=1` and `TERM=dumb`. | Decisions and cancellation remain distinct without colour. Redirection preserves plain text, structured output and exit status. |

## Inspect the rendered result

- In a real browser, check the Gateway at 320 and 390 CSS pixels wide and at desktop width. Exercise loading, empty, ready, disconnected and error states with long mixed-language text and identifiers. Inspect the entire action and focus outline at each width.
- Tab through the task, activate controls and check focus after delayed responses. Verify accessible names and status announcements. Record which screen reader and input methods were actually used. Check touch targets, reduced motion and contrast against the rendered background.
- Compare request counts, transferred bytes and input-to-paint timing under the same load. Record sample counts, units, hardware and browser version. Measure model latency and device control frequency separately.

Keep screenshots, relevant event traces, test output and outstanding checks under `.sisyphus/evidence/`. Capture transitions with an interaction trace. Verify authenticated HTTP and SSE separately against a running [Gateway](../services/gateway-rust/README.md). Hardware acceptance needs its own [device evidence](QUALITY_GATES.md).

## Automated checks

Run `python -B scripts/quality-native-gates.py --gate ui-ux-scorecard-contract`. The registered gate tests whether GPUI routes run creation and model or tool-profile changes through the shared runtime boundaries. It detects regressions by substituting invalid calls in a test fixture.

Run the affected surface tests as well. For GPUI use the native entrypoint checks in [AGENTS.md](../AGENTS.md). For the Gateway verify [TypeScript generation](DEV.md#开发工具链), run `cargo test --locked -p claw-gateway` on Linux and replay the changed browser flow. Record each result independently under the [quality gates](QUALITY_GATES.md).
