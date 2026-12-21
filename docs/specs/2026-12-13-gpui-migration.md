# GPUI GUI and Cargo Gate Migration

**2026-12-19 · In progress.** Tauri/React remains the default desktop application and Windows NSIS packaging target. The opt-in GPUI binary now runs the chat and thread interface through the shared desktop runtime. Feature parity, native acceptance and the default switch are pending. This inventory describes the dirty working tree observed while HEAD was `8a2888df2f98ad81c6abde2c818e1993ffc0035e` on `codex/workspace-closure-20261127`; it is not a clean commit or release attestation.

## Beta parity surface (2026-12-21, B4-C)

The beta frozen In-face (spec §2.1) is the backend event/snapshot projection, i18n, durable target agent binding, manual compression, ECC Approve/Reject, and the read-only workspace roots projection. The table maps each native surface to its facade projection; availability is decided by the backend `ProjectionState`/`reason`, never synthesized by the native panel.

| # | Native surface (`src-tauri/src/native/**`) | Facade projection | Status |
| --- | --- | --- | --- |
| P1 | Threads: `session.rs` `Command::New/Select/TogglePin/AddTag/ClearHistory/ArchiveThread` | `list_sessions` / `create_session` / `archive_session` / `toggle_session_pin` | Wired |
| P2 | Run lifecycle: `Send/Cancel/RetryOriginal/EditFailed/Confirm/Ack/Resync` | `get_run_snapshot`; interrupted–confirm–recover–ACK chain in session | Wired |
| P3 | Manual compression: `Command::Compress`, `CompressionState`, `ContextPreview` | `session_context_preview`; auto-compress stays opt-in, policy projection not faked | Wired |
| P4 | Tool catalog / manual call: `LoadToolCatalog/RunManualTool` | `tool_catalog` / `tool_catalog_for_agent` | Wired |
| P5 | Agent registry: `agents.rs` create/pause/resume/archive | `try_list_agents` / `create_agent` / `pause_agent` / `resume_agent` / `archive_agent` | Wired |
| P6 | Per-agent tool profile governance: propose → review → approved apply | `propose_agent_tool_profile` / `review_governance_change` / `apply_approved_agent_tool_profile` / `agent_tool_profile` | Wired |
| P7 | Governance proposals / review | `list_governance_proposals` / review Approve/Reject | Wired |
| P8 | Model change governance with after-fingerprint and snapshot read-back | `propose_model_change` / review / `apply_approved_model_change` | Wired |
| P9 | ECC human review (Approve/Reject) | `list_ecc_cycles` / `review_ecc_cycle` | Wired |
| P10 | Provider/model read-back | current provider name / availability / capability limits | Partial; full provider projection is G8, deferred |
| P11 | Config read-back | `current_snapshot` | Wired |
| P12 | Workspace roots read-only projection | `workspace_projection` (active root, managed roots) | Wired |
| P13 | Memory search / long-term count / db path | `search_memory` / `memory_count` / `memory_database_path` | Partial; session detail hierarchy is G10, deferred |
| P14 | Runtime diagnostics + health summary | `projections().diagnostics()`; capacity/active/available/rejected/agent/active-run counts | Wired |
| P15 | i18n: locale bootstrap from facade snapshot, read-back and switch | `current_snapshot().config.gui.locale` | Wired |
| P16 | Notes / attachments / in-session search | `notes.rs` / `attachments.rs` / `search.rs` | Wired |

### Deferred post-beta gaps (G1–G10, honest boundary)

These are out of the beta frozen face; they are not implemented in the native surface and no second fact source is built for them. They remain listed as known gaps until the owning batch decides otherwise.

- **G1** Workspace change write face (add/activate/remove managed roots): read-only projection only (P12).
- **G2** Worktree panel (scan/diff/branch/action): real tree/git/diff backend stays `Unavailable` per spec §2.2; worktree action is not surfaced.
- **G3** Process panel (active task list / system health): only the diagnostics health summary is presented; outstanding capacity and per-task duration are not.
- **G4** Debug raw-log dump and state snapshot inspection: not presented; log/metrics snapshot surfaces stay `Unavailable`.
- **G5** Run Center independent panel (cross-run center / history replay): not present; session keeps only the current run snapshot and the interrupted–confirm–recover–ACK chain.
- **G6** Context panel (frame/snapshot compare / SnapCompact): compression state and budget preview are present; frame comparison view is not.
- **G7** Tool policy/schema detail inspection: tool catalog filters by agent and routes through the profile governance chain; per-tool policy decision and schema inspection are not on screen.
- **G8** Provider full projection (fallback/priority/capability card): only current provider name/availability/capabilities are read back.
- **G9** Agent tree projection: agents render as a flat list.
- **G10** Memory sessions detail/statistics hierarchy: search, long-term count and db path are present; session detail hierarchy is partial.

### Fail-closed and unavailable design points (not gaps)

- **G11** Direct write of an agent tool profile is deliberately absent from the native surface. The native panel only walks the propose → review → approved-apply governance chain. Profile trimming is not a security boundary; the execution entry re-checks fail-closed. The Tauri retirement must not reintroduce a direct-write face.
- **G12** ECC operator adjudication stays `Unavailable`. The cycle projection does not persist the observed action identity, so a precise `ActionSummary` cannot be reconstructed without mis-adjudicating; this surface never activates prompts, providers, tools, policy, or code.

### Default switch and Tauri retirement status

The `claw-gpui` binary entrypoint is present and compiles from the `native` feature. The default entry has **not** been switched to GPUI in this batch, and the Tauri/React frontend, `package.json`/lock, `tauri.conf.json` and Tauri commands have **not** been stripped. The switch and retirement follow parity completion, Windows real-machine acceptance, and explicit user confirmation (spec §5.3.3–5.3.4).

### Windows real-machine acceptance checklist (hard gate)

The native surface must be exercised on a real Windows desktop with a graphics device before the default switch. Static gates cannot substitute for this walk-through.

1. **Rendering.** Narrow and wide layouts, light/dark appearance, panel opening/closing, scroll, message bubbles, root list and capability badges render without overflow or clipping; clean and incremental builds are checked.
2. **IME.** Compose in Chinese/English; candidate input, Enter to send, Shift+Enter newline, and draft preservation after an error or newer edit all behave; composition is not cancelled by panel focus changes.
3. **Focus.** Tab/Shift+Tab reach every actionable control; visible focus indicator is present on the focused button/input; Escape returns to the chat; opening a panel moves focus to its close control; no focus trap.
4. **Screen reader labels.** Every interactive control has an accessible name (aria equivalent); status/error/loading announcements are reachable; icon-only buttons are labeled.
5. **Interruption–confirmation–recovery–ACK.** Cancel a live run, confirm an uncertain state, restore the original input into a draft, retry against the original durable request, and ACK a completed-pending run; the original `run_id` is preserved and a stale projection is not accepted.
6. **Two hidden-window regressions** (need a Windows desktop and graphics device; run explicitly with `--ignored`):
   - `hidden_window_submits_once_and_preserves_newer_edits`
   - `hidden_window_memory_search_uses_its_own_queue_and_discards_stale_results`
7. **UI/UX baseline.** Semantic color tokens are used; every actionable target is at least 44 px; keyboard operation is supported; reduced-motion preference is honored; loading/empty/error states are all present.

## Desktop entry points

Both binaries belong to the [claw-gui Cargo package](../../crates/claw-gui/src-tauri/Cargo.toml). Mainline Rust, CI and the verification image recipe pin `1.100.1`. The deployment workflow owns its separate `1.99.1` pin. GPUI and its platform crates pin `=0.3.0`.

| Frontend | Cargo selection | Launch |
| --- | --- | --- |
| [Tauri/React](../../crates/claw-gui/src-tauri/src/main.rs) | Default binary `claw-gui`, features `webview` and `custom-protocol` | In `crates/claw-gui`, run `npm ci --ignore-scripts` and then `npm run tauri:dev`. |
| [GPUI](../../crates/claw-gui/src-tauri/src/native/mod.rs) | Binary `claw-gpui`, feature `native` | From the repository root, run `cargo run --locked -p claw-gui --no-default-features --features native --bin claw-gpui`. |

The native command disables the WebView build and its frontend asset dependency. Windows startup uses the fallible `WindowsPlatform::new` constructor. The Linux build selects X11 and Wayland. Both launchers use `RuntimeProfile::PcAgent`, the workspace root for debug configuration and the startup directory for release configuration.

## Implemented behavior and data ownership

[GuiRuntime](../../crates/claw-gui/src-tauri/src/desktop.rs) owns startup, initialization, shared logging access and shutdown for each host. It passes thread and request IDs, the current snapshot fingerprint and ordered input parts to `RuntimeFacade::start_with_admission`. The facade owns execution, policy, durable history and recovery. Tauri forwards runtime events over IPC. The [GPUI session](../../crates/claw-gui/src-tauri/src/native/session.rs) subscribes before its first snapshot read and publishes the latest projection through a bounded channel.

- **Threads and display.** Users can create and switch threads, search titles and tags, read history and pin or unpin the selected thread. The selected active thread accepts trimmed, case-sensitive tags of 1–64 UTF-8 bytes through the shared facade. An existing identical tag returns the refreshed projection without another metadata write or recent-thread reorder. The tag editor preserves input after errors and newer edits during submission, including IME composition. Metadata operations preserve the active chat run and draft. The UI adapts to narrow windows and system light/dark appearance. The read-only provider and model label comes from a consistent configuration snapshot. Remote availability requires separate evidence.
- **Input.** The [composer](../../crates/claw-gui/src-tauri/src/native/composer.rs) handles IME composition, Enter to send and Shift+Enter for a newline. It holds thread drafts in memory and preserves edits made during submission. The [attachment reader](../../crates/claw-gui/src-tauri/src/native/attachments.rs) accepts supported images and UTF-8 text files. Each text file is limited to 512 KiB. A draft allows up to eight parts and 8 MiB of serialized UTF-8 JSON including Base64. The shared service limits nonblank message text to 1 MiB. Runtime and context limits also apply.
- **Admission and events.** A definite rejection preserves the draft. An uncertain response preserves the original request ID, message and ordered attachments. Explicit retry first reads the known run or matching durable snapshot. When no admitted run is found, the retained original request can be admitted once within the runtime retention window. A definite non-admission preserves retry eligibility. Replay reads the durable snapshot. Event identity and sequence checks reject stale updates. Gaps or receiver lag clear the partial stream and trigger a refresh. Live token preview pauses at 64 KiB, with final messages loaded from history.
- **Operator actions.** The session rechecks the displayed run against its live snapshot before cancellation, tool approval or rejection, and explicit completion acknowledgement (ACK). Confirmation resumes the original `run_id`. Eligible `context` and `resource_limit` failures allow the user to restore the original input into an empty, unchanged draft. Sending the edited draft creates a new request.
- **Thread maintenance (2026-12-19).** The selected thread's management panel clears its durable messages (`Command::ClearHistory`) or archives the thread (`Command::ArchiveThread`) after an explicit second confirmation. Both commands call `RuntimeFacade::clear_session_history` / `archive_session` directly, and are rejected unless the selected thread is idle with no unfinished run. A failed receipt is reconciled by reading the durable history or thread list back rather than repeating the mutation. Archiving selects the next most recent thread, or the empty state when none remain.
- **Settings and model changes (2026-12-19).** The native settings panel reads the provider projection (provider, model, snapshot generation and fingerprint, availability, capability limits, streaming) from the shared facade snapshot and lists discoverable models. It toggles `agent.stream` through `update_config` and accepts the change only when the receipt reports `changed_fields == ["agent.stream"]`, applies to new requests, needs no restart, and matches the snapshot read back. Model changes go through the governance chain: `propose_model_change` (rejects the active model and invalid candidates), `review_governance_change` (approve or reject after an explicit second confirmation) and `apply_approved_model_change` with the candidate re-supplied or picked in a single-line IME-aware field. An applied change is reported only after the Applied receipt's after-fingerprint and generation match the runtime snapshot and its model. Candidates are never read from the ledger.
- **Agent registry (2026-12-19).** The native agents panel lists agents from `try_list_agents` (name, id, model, active runs, status) and creates, pauses, resumes and archives them directly through `RuntimeFacade::create_agent` / `pause_agent` / `resume_agent` / `archive_agent`. New names are trimmed and limited to 1–128 bytes without control characters; new agents use the active model. Archive requires an explicit second confirmation. Every lifecycle change is confirmed by reading the list back: `Paused`, `Running` or `Archived` (with `archived = true`), and a failed receipt that already reached the target state is reconciled without repeating the mutation. Rejections such as archiving the default agent or acting on an unknown agent are surfaced and the list is refreshed. Dispatch-to-agent and per-agent tool profiles are not part of this slice.
- **Runtime projections.** GPUI can display the registered tool catalog and a basic context-budget preview from shared runtime projections. These do not provide per-agent tool profiles, policy/schema management or context compaction.

## Verification

From the repository root, run `python -B scripts/quality-check.py --stage gui-native` for the registered native gate. The [gate catalog](../../scripts/quality-gates.json) selects the following Cargo command. The [CI workflow](../../.github/workflows/quality.yml) also selects it on Windows and Linux for `pc-agent`.

**2026-12-19 evidence.** After the thread-maintenance slice, `gui-native-entrypoint` exited 0 with 41 passed / 0 failed / 2 ignored (report `.sisyphus/evidence/quality-check-20261218-174140636-72a8c11b0b5748289e96c72d68304c98.md`, gate log sha256 `dacf8c43…`). After the settings slice it exited 0 with 44 passed / 0 failed / 2 ignored (report `.sisyphus/evidence/quality-check-20261218-181051984-805f6dd124f14b2cb027e93365da9953.md`, gate log sha256 `12f66394…`). After the agent-registry slice it exited 0 with 46 passed / 0 failed / 2 ignored (report `.sisyphus/evidence/quality-check-20261219-122140690-8ff2e2836e8a43b688947a28da26560d.md`, gate log sha256 `ce500dcb…`), and `cargo clippy --locked -p claw-gui --no-default-features --features native --bin claw-gpui -- -D warnings` exited 0 (`.tmp/gpui-agents-clippy.log` sha256 `eeb48e94…`). All reports stay UNVERIFIED as a whole because only this stage ran and the tree is dirty; see `.sisyphus/evidence/gpui-thread-actions-20261219/verification.md`, `.sisyphus/evidence/gpui-settings-20261219/verification.md` and `.sisyphus/evidence/gpui-agents-20261219/verification.md`.

```text
cargo test --locked -p claw-gui --no-default-features --features native --bin claw-gpui
```

The [hidden-window regression](../../crates/claw-gui/src-tauri/src/native/windows_tests.rs) is ignored by default. It needs a Windows desktop and graphics device. Run it separately to exercise focus, keyboard submission, tag editing, IME, attachment removal and draft preservation against a test command queue.

```text
cargo test --locked -p claw-gui --no-default-features --features native --bin claw-gpui -- windows_tests::hidden_window_submits_once_and_preserves_newer_edits --exact --ignored
```

`python -B scripts/quality-check.py --stage gui` covers the WebView frontend, scorecard and npm audits. The full `python -B scripts/quality-check.py --stage all --strict-git-state` includes both GUI stages. Reuse the single verification image and existing Cargo target/cache ownership. Record actual executions and hashes under `.sisyphus/evidence/` following the [quality gates](../QUALITY_GATES.md).

## Conditions for switching the default

1. Port the remaining WebView operations with Rust regressions and manual checks for each slice. Deletion and history clearing landed 2026-12-19 (see thread maintenance above); configuration readback, streaming toggle and model changes through governance landed 2026-12-19 (see settings and model changes above; the WebView presentation settings for theme, font size, sidebar width, timestamps, compact mode and workspace roots are not part of it yet); agent listing, creation, pause, resume and archive landed 2026-12-19 (see agent registry above). As of 2026-12-21 (B4-C), dispatch-to-agent, per-agent tool profile governance, ECC Approve/Reject review, locale/i18n, memory context source and manual compression, and the read-only workspace roots projection are wired in native; the remaining post-beta gaps are G1–G10 listed in the Beta parity surface section above. The basic tool catalog, memory browser, diagnostics panel and context-budget preview are already present. Keep each existing control available until its replacement passes acceptance.
2. Exercise the real desktop and runtime on Windows first and then on every supported platform. Check rendering, narrow and wide layouts, keyboard focus, IME, clipboard, screen-reader labels, error feedback, interrupted runs, confirmation, cancellation, restart and ACK. Compare clean and incremental builds, cache growth, executable size, startup and idle memory against the WebView baseline.
3. After parity and native acceptance, switch the default and packaging to GPUI. Retire Tauri/WebView, React, the npm manifests, lockfile, cache, gates, audit parser and npm SBOM tooling together with their consumers. Keep the Rust audit and Python coordinator. Require the full software gates on the final clean commit, matching lockfile and CI artifact hashes, and native packaging evidence.

### Dependency audit during migration

The required full and production-only (`--omit=dev`) audits still use npm. [gui-lock-groups.py](../../scripts/gui-lock-groups.py) checks package locations against offline npm resolution for a v3 lockfile. Vulnerability scanning remains a separate step.

The proposed OSV replacement must pin the scanner and locally mounted database by version and hash, specify updates and freshness, and bind both groups to the same manifest and lockfile snapshot. Require offline container execution, raw report hashes, equivalent GHSA alias, exception and severity handling, and coverage of shared production dependencies. Reject unsupported inputs, stale or missing data, malformed reports and unknown advisories. Retain the npm gates until equivalence is demonstrated or the JavaScript dependency graph is retired.

## Post-beta backlog (reference opencode latest design, record only)

These are tracked as follow-ups, not implemented in the beta slice. Direction note: opencode v2.6 has moved from Electron to a native Rust UI, which corroborates the Q3=B native-direction choice.

> 2026-12-22 设计裁决登记（单一事实源）：Q1=A 扩展边界硬化、Q3=A+DIY schema-driven 设置与面板注册化、Q4 残留清理结果、Q2/Q5/Q6/Q7 推荐，统一见
> `docs/specs/2026-12-21-0.0.1-beta-final-spec.md` §13「Post-beta 设计裁决登记」。本节 1–6 条保留为具体 GUI backlog，与该节 Q3 条目一致，不另立第二套结论。

1. **Settings partitioning and search.** Split the settings card into grouped sections; add an in-panel search/filter. Extend the theme token set and run a WCAG 2.2 contrast calibration for light and dark themes (text, focus, warning/danger on tinted surfaces).
2. **Configurable key bindings.** The current `bind_keys` mapping is static; make shortcuts user-configurable through settings, with conflicts resolved deterministically.
3. **Unified Command Palette.** Merge session search, panel switching and actions into a single Ctrl/Cmd+K palette (the current search and panel buttons are separate entry points).
4. **In-session find.** Add an incremental find-in-session search over the visible transcript (match count, next/previous, clear highlight).
5. **Panel/extension slot registration.** First converge the `NativeChat` `Option<XPanel>` fields, `restore_focus` and overlay branches into a `PanelKind`/descriptor table; then treat additional panels as registered slots rather than ad-hoc branches.
6. **Multilingual contribution.** The i18n slice now stores copy in per-locale tables (`EN`, `ZH_CN`) with key-set, duplicate, empty-value and placeholder consistency tests; adding a language becomes a new table + `Locale` variant + picker item. Community translation contribution can build on this structure.

## Historical Windows probe · 2026-12-13

The original plan targeted Rust `1.99.1`. GPUI `0.3.0` (Apache-2.0) declared no minimum Rust version and used `str::trim_prefix`, unavailable on that pin. The probe also identified `expect` in the Windows startup path of `gpui_platform::application()`, motivating the fallible constructor.

In `.tmp/gpui-feasibility`, `cargo +1.100.1 check --locked --offline` and `cargo +1.100.1 build --locked --offline` passed with Visual Studio 18 Build Tools. The isolated lockfile resolved 577 packages. The clean debug build took about 102 seconds, used 3,561,557,464 bytes in its temporary target and produced a 33,121,792-byte debug executable. These measurements cover only the probe. The original inventory counted 945 GUI files excluding generated directories and Git data.
