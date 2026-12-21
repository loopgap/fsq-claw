//! Locale-aware string projection for the native GPUI surface.
//!
//! The only durable locale source is `config.gui.locale` projected through the
//! runtime facade. The native surface does not read `localStorage` or keep a
//! second locale copy; an unknown or empty value falls back to English.
//!
//! Copy is stored per-locale (`EN`, `ZH_CN`) rather than per-entry bilingual
//! fields. Adding a language means: add a `static` table, a `Locale` variant
//! with `from_config`/`code`, and a picker item. Call sites resolve through
//! [`translate`], [`translate_args`], or [`render`]; placeholders are filled
//! in that one entry and are never stored as raw `.replace` chains in the UI.

/// Supported UI locales. The runtime config allows `{en, zh-CN}`; anything
/// else falls back to [`Locale::En`] rather than being displayed as a code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub(super) enum Locale {
    #[default]
    En,
    ZhCn,
}

impl Locale {
    /// Resolve a raw `config.gui.locale` value. Trimmed `zh-CN` maps to
    /// [`Locale::ZhCn`]; `en`, empty, and any unknown value fall back to
    /// [`Locale::En`].
    pub(super) fn from_config(value: &str) -> Self {
        match value.trim() {
            "zh-CN" => Locale::ZhCn,
            "en" | "" => Locale::En,
            _ => Locale::En,
        }
    }

    /// The stable locale code persisted in `config.gui.locale`.
    pub(super) fn code(self) -> &'static str {
        match self {
            Locale::En => "en",
            Locale::ZhCn => "zh-CN",
        }
    }
}

static EN: &[(&str, &str)] = &[
    ("settings.title", "Models & Settings"),
    ("settings.unavailable", "Settings unavailable"),
    ("settings.loading", "Loading runtime configuration…"),
    ("settings.retry", "Retry"),
    ("settings.current", "Current configuration"),
    ("settings.provider", "Provider"),
    ("settings.model", "Current model"),
    ("settings.snapshot", "Runtime snapshot"),
    ("settings.providerAvailable", "Provider availability"),
    ("settings.available", "Available"),
    ("settings.unavailableShort", "Unavailable"),
    ("settings.capabilities", "Capabilities"),
    ("settings.capTool", "Tool calls"),
    ("settings.capStreamingTool", "Streaming tool calls"),
    ("settings.capDiscovery", "Model discovery"),
    ("settings.capStructured", "Structured output"),
    ("settings.capMultimodal", "Multimodal input"),
    ("settings.capNone", "None"),
    ("settings.streaming", "Streaming"),
    ("settings.streamOn", "On"),
    ("settings.streamOff", "Off"),
    ("settings.streamOnBtn", "Enable streaming"),
    ("settings.streamOffBtn", "Disable streaming"),
    ("settings.afterNewRequests", "Applies to new requests only."),
    (
        "settings.streamToolsBound",
        "The bound Agent has tools; tool-bearing turns use the durable non-streaming path. Streaming only applies to plain-text turns with no visible tool.",
    ),
    (
        "settings.streamEligibilityUnknown",
        "The bound Agent's tool catalog could not be resolved. Streaming only applies to plain-text turns with no visible tool.",
    ),
    ("settings.models", "Available models"),
    (
        "settings.modelsEmpty",
        "The provider returned no models; type a model identifier directly.",
    ),
    ("settings.currentSuffix", " (current)"),
    ("settings.appearance", "Appearance & Workspace"),
    ("settings.theme", "Theme"),
    ("settings.fontSize", "Font size"),
    ("settings.sidebarWidth", "Sidebar width"),
    ("settings.timestamps", "Message timestamps"),
    ("settings.compact", "Compact mode"),
    ("settings.workspaceRoot", "Workspace root"),
    ("settings.managedRoots", "Managed workspaces"),
    ("workspace.title", "Workspace"),
    ("workspace.tree", "File tree"),
    ("workspace.gitStatus", "Git status"),
    ("workspace.diff", "Unified diff"),
    ("workspace.available", "Available"),
    ("workspace.empty", "Empty"),
    ("workspace.unavailable", "Unavailable"),
    ("workspace.error", "Error"),
    ("workspace.loading", "Loading…"),
    ("workspace.emptyRoots", "No managed roots"),
    ("workspace.closed", "Workspace panel closed"),
    ("workspace.busy", "Workspace panel busy"),
    ("settings.locale", "Language"),
    ("settings.localeEn", "English"),
    ("settings.localeZh", "中文（zh-CN）"),
    ("settings.themeSystem", "System"),
    ("settings.themeLight", "Light"),
    ("settings.themeDark", "Dark"),
    ("settings.laneEdit", "Editable"),
    ("settings.laneReadOnly", "Read-only"),
    ("settings.restartRequired", "Restart required"),
    ("settings.themeApplied", "Theme updated"),
    ("settings.timestampsApplied", "Timestamps updated"),
    ("settings.compactApplied", "Compact mode updated"),
    (
        "settings.guiReadbackMismatch",
        "Configuration read-back mismatch",
    ),
    (
        "settings.treeNote",
        "File tree, git status and diffs are not projected by the backend yet; managed roots come from durable config.",
    ),
    ("settings.proposeTitle", "Propose model change"),
    (
        "settings.proposeNote",
        "A proposal records a candidate without switching: approve it manually before applying. Pick a model above or type an identifier and press Enter.",
    ),
    ("settings.proposeBtn", "Propose"),
    ("settings.proposals", "Governance proposals"),
    ("settings.proposalsEmpty", "No pending model proposals."),
    ("settings.ecc", "ECC cycles"),
    ("settings.eccEmpty", "No ECC cycle records yet."),
    ("settings.verdictUndecided", "Undecided"),
    ("settings.statusProposed", "Proposed"),
    ("settings.statusApproved", "Approved"),
    ("settings.statusRejected", "Rejected"),
    ("settings.statusApplied", "Applied"),
    ("settings.statusStale", "Stale"),
    ("settings.approve", "Approve"),
    ("settings.reject", "Reject"),
    ("settings.confirmApprove", "Confirm approve"),
    ("settings.confirmReject", "Confirm reject"),
    ("settings.apply", "Apply model"),
    ("settings.confirmApply", "Confirm apply"),
    ("settings.cancel", "Cancel"),
    ("settings.modelShort", "Model · {short}"),
    ("settings.requestedBy", "Requested by: {by}"),
    ("settings.afterSnapshot", "Post-application snapshot: {fp}"),
    (
        "settings.candidateNote",
        "Enter the approved candidate model identifier above before applying.",
    ),
    ("settings.pixels", "{value} px"),
    ("settings.generationValue", "Generation {generation} · {fp}"),
    ("settings.eccRow", "{id} · stage {stage} · score {score}"),
    ("settings.eccVerdict", "Review {review} · verdict {verdict}"),
    ("settings.refresh", "Refresh settings"),
    (
        "settings.streamOnNotice",
        "Streaming enabled; applies to new requests.",
    ),
    (
        "settings.streamOffNotice",
        "Streaming disabled; applies to new requests.",
    ),
    ("settings.saveFailed", "Save configuration failed: {error}"),
    (
        "settings.alreadyCurrent",
        "This model is already the active model.",
    ),
    (
        "settings.proposedNotice",
        "Model change proposal {id} submitted; awaiting approval.",
    ),
    (
        "settings.proposeFailed",
        "Proposal submission failed: {error}",
    ),
    ("settings.approvedNotice", "Approved proposal {id}."),
    ("settings.rejectedNotice", "Rejected proposal {id}."),
    (
        "settings.decisionFailed",
        "Recording governance decision failed: {error}",
    ),
    (
        "settings.appliedNotice",
        "Applied model {model}; new requests use the new model.",
    ),
    (
        "settings.modelNameInvalid",
        "Model identifier must be 1–256 bytes and contain no control characters.",
    ),
    (
        "settings.receiptMismatch",
        "Configuration receipt does not match the expected fields.",
    ),
    (
        "settings.readbackMismatch",
        "Receipt does not match the runtime snapshot.",
    ),
    (
        "settings.streamReadbackMismatch",
        "Config written, but the runtime snapshot readback does not match.",
    ),
    (
        "settings.localeSaveFailed",
        "Saving language configuration failed: {error}",
    ),
    (
        "settings.localeReadbackMismatch",
        "Locale written, but the runtime snapshot readback does not match.",
    ),
    (
        "settings.proposalsLoadFailed",
        "Failed to load governance proposals: {error}",
    ),
    ("settings.applyFailed", "Applying model failed: {error}"),
    (
        "settings.applyReceiptMismatch",
        "Model apply receipt does not match the runtime readback.",
    ),
    (
        "settings.snapshotChanged",
        "Runtime snapshot changed while reading; please refresh.",
    ),
    (
        "settings.busy",
        "A settings operation is already in progress; please wait.",
    ),
    (
        "settings.unavailableState",
        "Settings service unavailable; restart Claw.",
    ),
    ("settings.closed", "Settings service closed; restart Claw."),
    (
        "settings.modelsUnavailable",
        "Model list unavailable: {error}",
    ),
    (
        "settings.eccLoadFailed",
        "Failed to load ECC cycles: {error}",
    ),
    ("settings.eccApprovedNotice", "Approved ECC cycle {id}."),
    ("settings.eccRejectedNotice", "Rejected ECC cycle {id}."),
    (
        "settings.eccReviewFailed",
        "Recording ECC review failed: {error}",
    ),
    (
        "settings.eccReviewMismatch",
        "ECC review receipt does not match the durable read-back.",
    ),
    (
        "settings.eccAdjudicateUnavailable",
        "Adjudication unavailable: the cycle projection does not persist the observed action identity; awaiting a backend read-back surface.",
    ),
    ("view.policyAllow", "Policy: allow"),
    ("view.policyConfirm", "Policy: confirm ({reason})"),
    ("view.policyDeny", "Policy: deny ({reason})"),
    ("view.roleTool", "Tool"),
    ("view.roleSystem", "System"),
    (
        "view.busyPrevious",
        "Finishing the previous action; please retry shortly.",
    ),
    (
        "view.runtimeClosed",
        "Runtime service closed; restart Claw.",
    ),
    ("view.toolCatalog", "Tool catalog"),
    ("view.backToChat", "Back to chat"),
    ("view.refreshTools", "Refresh tool catalog"),
    ("view.refresh", "Refresh"),
    ("view.toolCatalogContent", "Tool catalog contents"),
    ("view.toolsLoading", "Loading tool catalog…"),
    ("view.toolsUnavailable", "Tool catalog unavailable"),
    ("view.retryTools", "Retry loading tools"),
    ("view.toolsRefreshing", "Refreshing tool catalog…"),
    ("view.toolsEmpty", "No tools available"),
    ("view.availableTools", "Available tools"),
    (
        "view.schemaUnavailable",
        "Argument schema cannot be shown: {error}",
    ),
    ("view.needsConfirm", "Needs confirmation"),
    ("view.noConfirm", "No confirmation required"),
    ("view.category", "Category: {category}"),
    ("view.argSchema", "Argument schema"),
    ("view.runManualTool", "Run tool manually"),
    ("view.collapse", "Collapse"),
    ("view.manualRun", "Manual run"),
    ("view.executeTool", "Execute tool"),
    ("view.execute", "Execute"),
    ("view.cancelManual", "Cancel manual run"),
    ("view.cancel", "Cancel"),
    ("view.searchHeader", "Search sessions"),
    ("view.searchSession", "Search sessions · {shortcut}"),
    ("view.searchMemory", "Search memory"),
    ("view.sessionList", "Session list"),
    ("view.expandSidebar", "Expand sidebar"),
    ("view.collapseSidebar", "Collapse sidebar"),
    ("view.messageCount", "{count} messages"),
    ("view.currentSession", "Current session"),
    ("view.selectSession", "Select session: {name}"),
    ("view.unpin", "Unpin"),
    ("view.pin", "Pin"),
    ("view.addTag", "Add session tag"),
    ("view.tag", "Tag"),
    ("view.manageSession", "Manage session"),
    ("view.syncStatus", "Sync status"),
    ("view.clearHistory", "Clear history"),
    (
        "view.clearHistoryNote",
        "Remove all messages of this session; keep the session.",
    ),
    ("view.clear", "Clear"),
    ("view.confirmClear", "Confirm clear"),
    ("view.archiveSession", "Archive session"),
    (
        "view.archiveNote",
        "Remove the current session from the list; keep stored data.",
    ),
    ("view.archive", "Archive"),
    ("view.confirmArchive", "Confirm archive"),
    ("view.back", "Back"),
    ("view.add", "Add"),
    ("view.addingTag", "Adding…"),
    ("view.addTagPrompt", "Type a tag and press Enter to add."),
    ("view.tagHint", "Up to 64 bytes; Enter adds, Esc cancels."),
    ("view.searchResults", "{count} results"),
    ("view.closeSearch", "Close search"),
    ("view.searchKeys", "↑ ↓ select　Enter open　Esc close"),
    ("view.recentSessions", "Recent sessions"),
    ("view.sessionsLoading", "Loading sessions…"),
    ("view.noSessions", "No sessions"),
    ("view.newSession", "New session"),
    ("view.syncing", "Syncing…"),
    ("view.resultPending", "Result pending confirmation"),
    ("view.requestAccepted", "Request accepted"),
    ("view.running", "Running"),
    ("view.waitingConfirm", "Waiting for confirmation"),
    ("view.recoveryNeeded", "Recovery required"),
    ("view.cancelling", "Cancelling"),
    ("view.cancelled", "Cancelled"),
    ("view.waitingAck", "Waiting for receipt"),
    ("view.completed", "Completed"),
    ("view.failed", "Execution failed"),
    ("view.selectSessionPrompt", "Select a session"),
    ("view.ready", "Ready"),
    ("view.messageIndex", "Message {index}"),
    ("view.editNote", "Edit note"),
    ("view.addNote", "Add note"),
    ("view.quoteMessage", "Quote message"),
    ("view.quoteWithNote", "Quote with note"),
    ("view.deleteNote", "Delete note"),
    ("view.newOrSelect", "New or select a session"),
    ("view.welcome", "What would you like to talk about?"),
    ("view.myNote", "My note"),
    ("view.editingNote", "Editing note"),
    ("view.retryOriginal", "Retry original send"),
    (
        "view.retryOriginalAria",
        "Retry once with the original session, request identity, message and attachments.",
    ),
    ("view.editOriginal", "Re-edit original message"),
    ("view.confirmDone", "Confirm done"),
    ("view.pendingTool", "Pending tool: {name}"),
    ("view.allow", "Allow"),
    ("view.deny", "Deny"),
    ("view.cancelRun", "Cancel run"),
    ("view.removeAttachment", "Remove attachment {label}"),
    ("view.saveNote", "Save note"),
    (
        "view.noteCaption",
        "Note for message {index} · kept in this window only",
    ),
    ("view.cancelEditNote", "Cancel editing note"),
    ("view.sendMessage", "Send message"),
    ("view.composerHint", "Enter send, Shift+Enter newline"),
    ("view.targetAgent", "Target agent: {label}"),
    ("view.dispatchTo", "Dispatch to: {label}"),
    ("view.clearTargetAgent", "Clear target agent"),
    ("view.addFiles", "Add image or text file"),
    ("view.preparingAttachments", "Preparing attachments…"),
    ("view.modelConfig", "Model config  {provider} · {model}"),
    ("view.modelConfigLoading", "Reading model config…"),
    ("view.modelConfigUnavailable", "Model config unavailable"),
    (
        "view.historyEstimate",
        "History estimate {history} / {window} tokens",
    ),
    (
        "view.historyEstimateNote",
        "Saved history is about {history} tokens; the current context window is {window} tokens. Actual requests select history by budget, reserving room for system prompt, tools and replies.",
    ),
    ("view.estimatingHistory", "Estimating history…"),
    (
        "view.estimatingHistoryNote",
        "Reading saved session history and the context window.",
    ),
    (
        "view.historyEstimateUnavailable",
        "History estimate unavailable",
    ),
    (
        "view.historyEstimateNoteUnavailable",
        "Cannot read the context preview right now. Re-select the session to refresh the estimate.",
    ),
    ("agents.created", "Agent {name} created ({id})."),
    (
        "agents.createdMismatch",
        "The create receipt does not match the read-back agent list.",
    ),
    ("agents.createFailed", "Failed to create agent: {failure}"),
    ("agents.pause", "Pause"),
    ("agents.resume", "Resume"),
    ("agents.archive", "Archive"),
    ("agents.confirmArchive", "Confirm archive"),
    (
        "agents.proposed",
        "Tool profile proposal {id} submitted, pending approval.",
    ),
    (
        "agents.proposeFailed",
        "Failed to propose tool profile: {failure}",
    ),
    ("agents.approvedNotice", "Approved proposal {id}."),
    ("agents.rejectedNotice", "Rejected proposal {id}."),
    (
        "agents.decisionFailed",
        "Failed to record governance decision: {failure}",
    ),
    (
        "agents.applied",
        "Tool profile applied; it affects future agent leases only.",
    ),
    (
        "agents.applyFailed",
        "Failed to apply tool profile: {failure}",
    ),
    ("agents.pausedDone", "Paused agent {name}."),
    ("agents.pausedFailed", "Pause failed: {failure}"),
    (
        "agents.pausedMismatch",
        "The pause receipt does not match the read-back state.",
    ),
    ("agents.resumedDone", "Resumed agent {name}."),
    ("agents.resumedFailed", "Resume failed: {failure}"),
    (
        "agents.resumedMismatch",
        "The resume receipt does not match the read-back state.",
    ),
    ("agents.archivedDone", "Archived agent {name}."),
    ("agents.archivedFailed", "Archive failed: {failure}"),
    (
        "agents.archivedMismatch",
        "The archive receipt does not match the read-back state.",
    ),
    (
        "agents.nameInvalid",
        "Agent name must be 1–128 bytes and contain no control characters.",
    ),
    (
        "agents.busy",
        "An agent operation is already in progress; please wait.",
    ),
    ("agents.closed", "Agent service closed; restart Claw."),
    ("agents.profileTitle", "Tool profile · {name}"),
    (
        "agents.profileNote",
        "Visible tool trimming applies to future agent leases only; it is not an execution security boundary. Changes are proposed, approved, then applied.",
    ),
    ("agents.enable", "Enable"),
    ("agents.disable", "Disable"),
    ("agents.approve", "Approve"),
    ("agents.reject", "Reject"),
    ("agents.confirmApply", "Confirm apply"),
    ("agents.apply", "Apply"),
    ("agents.unavailableLabel", "Agents unavailable"),
    ("agents.loading", "Loading agent list…"),
    ("agents.runtimeUnavailable", "Runtime unavailable: {error}"),
    ("agents.retry", "Retry"),
    ("agents.create", "Create"),
    ("agents.createTitle", "Create agent"),
    (
        "agents.createNote",
        "The new agent uses the current active model and starts running; type a name and press Enter or click Create.",
    ),
    ("agents.listTitle", "Agent list"),
    (
        "agents.listCount",
        "{count} agents (including the default agent).",
    ),
    ("agents.listEmpty", "The runtime returned no agents."),
    ("agents.refresh", "Refresh agents"),
    ("agents.title", "Agents"),
    ("agents.targeted", "Targeted"),
    ("agents.setTarget", "Set as target"),
    ("agents.collapseProfile", "Collapse profile"),
    ("agents.profile", "Tool profile"),
    (
        "agents.modelActive",
        "Model: {model} · Active runs: {count}",
    ),
    ("agents.idLabel", "ID: {id}"),
    ("agents.unspecified", "Unspecified"),
    ("agents.statusRunning", "Running"),
    ("agents.statusPaused", "Paused"),
    ("agents.statusArchived", "Archived"),
    ("agents.statusProposed", "Proposed"),
    ("agents.statusApproved", "Approved"),
    ("agents.statusRejected", "Rejected"),
    ("agents.statusApplied", "Applied"),
    ("agents.statusStale", "Stale"),
    ("diag.title", "Runtime diagnostics"),
    (
        "diag.unavailable",
        "Runtime diagnostics service unavailable.",
    ),
    (
        "diag.closed",
        "Runtime diagnostics service closed; restart Claw.",
    ),
    (
        "diag.busy",
        "A runtime diagnostics check is already in progress; refresh later.",
    ),
    ("diag.unavailableLabel", "Runtime diagnostics unavailable"),
    ("diag.refresh", "Refresh diagnostics"),
    ("diag.statusTitle", "Runtime diagnostics state"),
    ("diag.waiting", "Waiting for diagnostics."),
    ("diag.loading", "Reading runtime diagnostics…"),
    ("diag.healthy", "Healthy"),
    ("diag.warning", "Issues found"),
    ("diag.panelTitle", "Diagnostics"),
    ("diag.probedAvailable", "Probed available"),
    ("diag.probedUnavailable", "Probed unavailable"),
    ("diag.notProbed", "Not probed"),
    ("diag.available", "Available"),
    ("diag.unavailableShort", "Unavailable"),
    ("diag.status", "Status"),
    ("diag.uptime", "Uptime"),
    ("diag.memory", "Memory storage"),
    ("diag.snapshotGeneration", "Config snapshot generation"),
    ("diag.snapshotFingerprint", "Snapshot fingerprint"),
    ("diag.collectedAt", "Collected at"),
    ("diag.requestTokenMetrics", "Request & token metrics"),
    ("diag.storageReserve", "Storage reserve"),
    ("diag.storageReserveValue", "{bytes} bytes, {items} items"),
    ("diag.storageStatus", "Storage status"),
    ("diag.logsDropped", "Diagnostic logs dropped"),
    (
        "diag.logWriteFailed",
        "Diagnostic log write failed: {error}",
    ),
    ("diag.backupCheck", "Backup check"),
    (
        "diag.backupValue",
        "checkpoint {checkpoint}, memory {memory}, recovery reconcile {recovery}",
    ),
    ("diag.verified", "Verified"),
    ("diag.unverified", "Unverified"),
    ("diag.recoveryNeeded", "Needed"),
    ("diag.recoveryNotNeeded", "Not needed"),
    ("diag.recoveryStatus", "Recovery status"),
    ("diag.admission", "Admission"),
    (
        "diag.admissionValue",
        "Active {active} (idle {activeIdle}), waiting {waiting} (idle {waitingIdle})",
    ),
    ("diag.admissionStatus", "Admission status"),
    ("diag.noIssues", "No runtime issues found."),
    ("diag.runtimeIssues", "Runtime issues"),
    ("diag.activeTasks", "Active tasks"),
    ("diag.admissionCapacity", "Admission capacity"),
    ("diag.capacityValue", "{available} / {capacity} available"),
    ("diag.agentCount", "Agents"),
    ("diag.rejectedRequests", "Rejected requests"),
    ("diag.uptimeHM", "{hours} h {minutes} min"),
    ("diag.uptimeMS", "{minutes} min {seconds} s"),
    ("comp.message", "Message"),
    ("comp.placeholder", "Message Claw…"),
    ("comp.switching", "Session switching, input paused"),
    ("comp.composerHint", "Enter send, Shift+Enter newline"),
    ("comp.myNote", "My note"),
    ("comp.notePlaceholder", "Write a note…"),
    (
        "comp.noteHint",
        "Note stays in this window only. Enter newline, Esc cancel.",
    ),
    ("comp.searchPlaceholder", "Search session title or tags"),
    ("comp.searchLabel", "Search title or tags"),
    (
        "comp.searchHint",
        "Up/down select, Enter open, Esc close search.",
    ),
    ("comp.memorySearch", "Memory search"),
    ("comp.memorySearchLabel", "Search memory"),
    ("comp.memorySearchHint", "Enter run search, Esc close."),
    ("comp.sessionTag", "Session tag"),
    ("comp.tagPlaceholder", "Type a tag…"),
    ("comp.tagHint", "Enter add tag, Esc cancel."),
    ("comp.modelId", "Model identifier"),
    ("comp.modelIdPlaceholder", "Type model identifier…"),
    ("comp.modelIdHint", "Enter propose model change, Esc back."),
    ("comp.agentName", "Agent name"),
    ("comp.agentNamePlaceholder", "Type a 1–128 byte name…"),
    ("comp.agentNameHint", "Enter create agent, Esc back."),
    ("comp.toolArgs", "Tool arguments JSON"),
    (
        "comp.toolArgsHint",
        "Enter execute tool; invalid arguments are not sent.",
    ),
    (
        "comp.draftBudgetExceeded",
        "The staged draft exceeds 8 MiB; send or remove some attachments first.",
    ),
    (
        "comp.quoteComposing",
        "Finish composing the input before quoting.",
    ),
    (
        "comp.quoteSwitching",
        "Session switching; retry the quote shortly.",
    ),
    ("notes.authorYou", "You"),
    ("notes.authorClaw", "Claw"),
    ("notes.authorTool", "Tool"),
    ("notes.authorSystem", "System"),
    ("notes.noteHeader", "**My note**"),
    (
        "notes.composingEdit",
        "Finish composing the input before editing the note.",
    ),
    (
        "search.listUnavailable",
        "Session list unavailable; close search and sync status.",
    ),
    ("search.syncing", "Syncing, please wait…"),
    (
        "search.pendingDraft",
        "Sync the previous send result first.",
    ),
    ("search.empty", "No sessions"),
    ("search.noMatch", "No matching sessions"),
    (
        "tool.invalidJson",
        "Tool arguments are not valid JSON; fix before running.",
    ),
    (
        "attach.budgetError",
        "Local input JSON exceeds 8 MiB; shorten the message or remove attachments.",
    ),
    (
        "attach.nameUnrecognized",
        "Cannot recognize the attachment file name; reselect the file.",
    ),
    ("attach.maxParts", "At most {max} attachments can be added."),
    (
        "attach.partInvalid",
        "Attachment {index} has an invalid format or content; reselect it.",
    ),
    (
        "attach.unsupported",
        "Unsupported format; choose an image or text file.",
    ),
    ("attach.emptyImage", "This image is empty; reselect it."),
    (
        "attach.textTooLarge",
        "Text file exceeds the 512 KiB limit.",
    ),
    ("attach.utf8", "UTF-8 text encoding is required."),
    (
        "attach.partInvalidName",
        "File name or text content is invalid.",
    ),
    ("attach.readFailed", "Read failed ({error})."),
    (
        "attach.regularFileOnly",
        "Regular files are supported only.",
    ),
    ("attach.changed", "The file changed; reselect it."),
    ("attach.textLabel", "Text {number}"),
    ("attach.imageLabel", "Image {number}"),
    ("attach.attachmentPrefix", "Attachment · {label}"),
    ("mem.loading", "Loading…"),
    ("mem.unavailable", "Unavailable"),
    ("mem.sourceBand", "Memory context source"),
    ("mem.shortTerm", "Short-term session"),
    ("mem.longTerm", "Long-term memory"),
    ("mem.database", "Database"),
    ("mem.context", "Context"),
    ("mem.countValue", "{count} items"),
    ("mem.contextLoading", "Estimating…"),
    (
        "mem.compressIdle",
        "Compress the current session context manually; the auto-compression policy is not projected by the runtime.",
    ),
    ("mem.compressLoading", "Compressing the current session…"),
    (
        "mem.compressReady",
        "Before {before} → after {after} tokens, {removed} entries removed.",
    ),
    ("mem.compressFailed", "Compression failed: {error}"),
    ("mem.compressTitle", "Compress session context"),
    ("mem.compressing", "Compressing…"),
    ("mem.compress", "Compress session"),
    ("mem.compressAria", "Session compression"),
    ("mem.searchUnavailable", "Memory search unavailable"),
    ("mem.searchFailed", "Memory search failed: {error}"),
    ("mem.sourceFailed", "Memory statistics unavailable: {error}"),
    ("mem.queryEmpty", "Enter memory search text."),
    (
        "mem.queryTooLong",
        "Memory search text must be at most 4096 bytes.",
    ),
    (
        "mem.searchComposing",
        "Finish composing the input before searching.",
    ),
    (
        "mem.searchBusy",
        "A memory search is already in progress; please wait.",
    ),
    (
        "mem.searchClosed",
        "Memory search service closed; restart Claw.",
    ),
    (
        "mem.sourceBusy",
        "A memory statistics read is already in progress; please wait.",
    ),
    (
        "mem.sourceClosed",
        "Memory statistics service closed; restart Claw.",
    ),
    ("mem.searchTitle", "Memory search"),
    ("mem.search", "Search"),
    ("mem.resultsAria", "Memory search results"),
    (
        "mem.idle",
        "Type a keyword and press Enter to search memory.",
    ),
    ("mem.idleAria", "Waiting for memory search input"),
    ("mem.searching", "Searching memory…"),
    ("mem.searchingAria", "Searching memory"),
    ("mem.empty", "No matching memory found."),
    ("mem.emptyAria", "No matching memory"),
    ("mem.errorAria", "Memory search failed"),
    (
        "mem.resultMeta",
        "Source: {source} · Time: {time} · Relevance: {score}",
    ),
    ("mem.resultAria", "Memory result {index}, {metadata}"),
    ("session.noRetryable", "No retryable original request."),
    (
        "session.changed",
        "The original request or session changed; resync.",
    ),
    (
        "session.retryExpired",
        "The original request retry window passed or it was retried; resync run state.",
    ),
    (
        "session.admissionMissing",
        "The admission record for this send was not found; resync.",
    ),
    (
        "session.archived",
        "The session was archived or does not exist; choose another session.",
    ),
    (
        "session.listRefreshFailed",
        "Refreshing the session list failed; resync. {error}",
    ),
    (
        "session.unknownResult",
        "Send result unknown; resync to avoid a duplicate send.",
    ),
    (
        "session.snapshotMismatch",
        "The original request does not match the run snapshot; resync.",
    ),
    (
        "session.targetMismatch",
        "The run snapshot target agent does not match the selection; resync.",
    ),
    (
        "session.targetAgentMismatch",
        "The target agent binding does not match the durable read-back.",
    ),
    (
        "session.targetAgentRefreshFailed",
        "Failed to read back the target agent: {error}",
    ),
    (
        "session.runStateChanged",
        "Run state changed; resync before operating.",
    ),
    (
        "session.pinStateChanged",
        "The current session or pin state changed; resync.",
    ),
    (
        "session.sessionChanged",
        "The current session changed or was archived; resync.",
    ),
    (
        "session.pendingRequest",
        "The current session still has an unfinished request; handle it first.",
    ),
    (
        "session.pinUnconfirmed",
        "The pin result could not be confirmed; check the session list. {error}",
    ),
    (
        "session.pinUnconfirmedReason",
        "The pin result could not be confirmed. {error} {reason}",
    ),
    (
        "session.tagWriteUnconfirmed",
        "Tag write result could not be confirmed: {write_error}; session list refresh failed: {refresh_error}",
    ),
    (
        "session.tagCommittedListStale",
        "The tag was committed, but the session list refresh failed; resync: {refresh_error}",
    ),
    ("session.addTagFailed", "Could not add tag: {write_error}"),
    (
        "session.tagMissingAfterRefresh",
        "The tag was written, but the refreshed session list does not include it; resync.",
    ),
    (
        "session.clearUnconfirmed",
        "The clear result could not be confirmed; resync: {error}",
    ),
    (
        "session.clearStillPresent",
        "The clear request returned, but history still exists; resync.",
    ),
    (
        "session.clearFailed",
        "Could not clear session history: {error}",
    ),
    (
        "session.toolJsonInvalid",
        "Tool arguments are not valid JSON: {error}",
    ),
    (
        "session.toolSerializeFailed",
        "Tool arguments serialization failed: {error}",
    ),
    (
        "session.archiveUnconfirmed",
        "The archive result could not be confirmed; resync: {error}",
    ),
    (
        "session.archiveStillPresent",
        "The archive request returned, but the session is still in the list; resync.",
    ),
    (
        "session.archiveFailed",
        "Could not archive session: {error}",
    ),
    (
        "session.toolCatalogUnavailable",
        "Tool catalog unavailable: {error}",
    ),
    (
        "session.resyncFirst",
        "Resync to confirm the previous send result first.",
    ),
    (
        "session.sessionOrRequestChanged",
        "The session changed or the previous request has not been handled; resync.",
    ),
    (
        "session.originalInputNotEditable",
        "The original input of the current request cannot be edited.",
    ),
    (
        "session.originalUnavailable",
        "The original request is no longer available.",
    ),
    (
        "session.inputMismatch",
        "The original input does not match the current request; resync.",
    ),
    (
        "session.stateNotAllowed",
        "The current run state does not allow this operation.",
    ),
    (
        "session.longReplyPaused",
        "The reply is long; live preview paused. The full record will show when finished.",
    ),
    (
        "session.draftKept",
        "The session or draft changed; the current content was kept.",
    ),
    (
        "session.composingSwitch",
        "Finish composing the input before switching sessions.",
    ),
    (
        "session.notReadySend",
        "The current session is not ready to send; sync the run state first.",
    ),
    (
        "session.notReadyAttachments",
        "The session is not ready or the attachment limit is reached.",
    ),
    (
        "session.filePickerClosed",
        "The file picker service is closed.",
    ),
    (
        "session.draftChangedReselect",
        "The draft changed; reselect the attachments.",
    ),
    (
        "session.chooseAttachFailed",
        "Failed to select attachments ({error}).",
    ),
    ("session.manualToolCall", "Manual tool call '{tool}'"),
    ("session.defaultTitle", "New session"),
];

static ZH_CN: &[(&str, &str)] = &[
    ("settings.title", "模型与设置"),
    ("settings.unavailable", "设置不可用"),
    ("settings.loading", "正在读取运行时配置…"),
    ("settings.retry", "重试"),
    ("settings.current", "当前配置"),
    ("settings.provider", "提供方"),
    ("settings.model", "当前模型"),
    ("settings.snapshot", "运行时快照"),
    ("settings.providerAvailable", "提供方可用性"),
    ("settings.available", "可用"),
    ("settings.unavailableShort", "不可用"),
    ("settings.capabilities", "能力限制"),
    ("settings.capTool", "工具调用"),
    ("settings.capStreamingTool", "流式工具调用"),
    ("settings.capDiscovery", "模型发现"),
    ("settings.capStructured", "结构化输出"),
    ("settings.capMultimodal", "多模态输入"),
    ("settings.capNone", "无"),
    ("settings.streaming", "流式输出"),
    ("settings.streamOn", "已开启"),
    ("settings.streamOff", "已关闭"),
    ("settings.streamOnBtn", "开启流式输出"),
    ("settings.streamOffBtn", "关闭流式输出"),
    ("settings.afterNewRequests", "仅影响之后的新请求。"),
    (
        "settings.streamToolsBound",
        "当前 Agent 绑定工具；含工具回合走持久化非流式路径，流式仅适用于无可见工具的纯文本回合。",
    ),
    (
        "settings.streamEligibilityUnknown",
        "无法确认当前 Agent 的工具目录；流式仅适用于无可见工具的纯文本回合。",
    ),
    ("settings.models", "可用模型"),
    (
        "settings.modelsEmpty",
        "提供方未返回可选模型，可直接输入模型标识。",
    ),
    ("settings.currentSuffix", "（当前）"),
    ("settings.appearance", "外观与工作区"),
    ("settings.theme", "主题"),
    ("settings.fontSize", "字号"),
    ("settings.sidebarWidth", "侧栏宽度"),
    ("settings.timestamps", "消息时间戳"),
    ("settings.compact", "紧凑模式"),
    ("settings.workspaceRoot", "工作区根目录"),
    ("settings.managedRoots", "受管工作区"),
    ("workspace.title", "工作区"),
    ("workspace.tree", "文件树"),
    ("workspace.gitStatus", "Git 状态"),
    ("workspace.diff", "变更差异"),
    ("workspace.available", "可用"),
    ("workspace.empty", "空"),
    ("workspace.unavailable", "未接通"),
    ("workspace.error", "错误"),
    ("workspace.loading", "加载中…"),
    ("workspace.emptyRoots", "暂无托管根目录"),
    ("workspace.closed", "工作区面板已关闭"),
    ("workspace.busy", "工作区面板繁忙"),
    ("settings.locale", "界面语言"),
    ("settings.localeEn", "English"),
    ("settings.localeZh", "中文（zh-CN）"),
    ("settings.themeSystem", "跟随系统"),
    ("settings.themeLight", "浅色"),
    ("settings.themeDark", "深色"),
    ("settings.laneEdit", "可编辑"),
    ("settings.laneReadOnly", "只读"),
    ("settings.restartRequired", "需重启生效"),
    ("settings.themeApplied", "主题已更新"),
    ("settings.timestampsApplied", "时间戳已更新"),
    ("settings.compactApplied", "紧凑模式已更新"),
    ("settings.guiReadbackMismatch", "配置回读不一致"),
    (
        "settings.treeNote",
        "文件树、git 状态与差异暂未由后端投影，当前不展示；受管根目录以持久化配置为准。",
    ),
    ("settings.proposeTitle", "提出模型变更"),
    (
        "settings.proposeNote",
        "提出只记录候选，不会立即切换：需人工批准后再应用。可从上方选可用模型，或直接输入模型标识后按 Enter。",
    ),
    ("settings.proposeBtn", "提出变更"),
    ("settings.proposals", "治理提案"),
    ("settings.proposalsEmpty", "没有待处理的模型变更提案。"),
    ("settings.ecc", "ECC 周期"),
    ("settings.eccEmpty", "暂无 ECC 周期记录。"),
    ("settings.verdictUndecided", "环境未裁决"),
    ("settings.statusProposed", "待审批"),
    ("settings.statusApproved", "已批准"),
    ("settings.statusRejected", "已拒绝"),
    ("settings.statusApplied", "已应用"),
    ("settings.statusStale", "已过期"),
    ("settings.approve", "批准"),
    ("settings.reject", "拒绝"),
    ("settings.confirmApprove", "确认批准"),
    ("settings.confirmReject", "确认拒绝"),
    ("settings.apply", "应用所选模型"),
    ("settings.confirmApply", "确认应用"),
    ("settings.cancel", "取消"),
    ("settings.modelShort", "模型 · {short}"),
    ("settings.requestedBy", "提出者：{by}"),
    ("settings.afterSnapshot", "应用后快照：{fp}"),
    (
        "settings.candidateNote",
        "应用前需在上方填写与批准提案一致的候选模型标识。",
    ),
    ("settings.pixels", "{value} 像素"),
    ("settings.generationValue", "第 {generation} 代 · {fp}"),
    ("settings.eccRow", "{id} · 阶段 {stage} · 评分 {score}"),
    ("settings.eccVerdict", "评审 {review} · 裁决 {verdict}"),
    ("settings.refresh", "刷新设置"),
    (
        "settings.streamOnNotice",
        "已开启流式输出，仅影响之后的新请求。",
    ),
    (
        "settings.streamOffNotice",
        "已关闭流式输出，仅影响之后的新请求。",
    ),
    ("settings.saveFailed", "保存配置失败：{error}"),
    ("settings.alreadyCurrent", "该模型已是当前生效模型。"),
    (
        "settings.proposedNotice",
        "已提出模型变更提案 {id}，等待批准。",
    ),
    ("settings.proposeFailed", "提出模型变更失败：{error}"),
    ("settings.approvedNotice", "已批准提案 {id}。"),
    ("settings.rejectedNotice", "已拒绝提案 {id}。"),
    ("settings.decisionFailed", "记录治理决定失败：{error}"),
    (
        "settings.appliedNotice",
        "已应用模型 {model}，新请求使用新模型。",
    ),
    (
        "settings.modelNameInvalid",
        "模型标识需为 1–256 字节且不含控制字符。",
    ),
    ("settings.receiptMismatch", "配置回执与预期不一致。"),
    ("settings.readbackMismatch", "配置回执与运行时快照不一致。"),
    (
        "settings.streamReadbackMismatch",
        "配置已写入，但运行时快照读回不一致。",
    ),
    ("settings.localeSaveFailed", "保存语言配置失败：{error}"),
    (
        "settings.localeReadbackMismatch",
        "配置已写入，但运行时快照读回不一致。",
    ),
    ("settings.proposalsLoadFailed", "读取治理提案失败：{error}"),
    ("settings.applyFailed", "应用模型失败：{error}"),
    (
        "settings.applyReceiptMismatch",
        "模型应用回执与运行时读回不一致。",
    ),
    (
        "settings.snapshotChanged",
        "运行时快照在读取期间发生变化，请刷新。",
    ),
    ("settings.busy", "已有设置操作正在处理，请稍候。"),
    (
        "settings.unavailableState",
        "设置服务不可用，请重新启动 Claw。",
    ),
    ("settings.closed", "设置服务已关闭，请重新启动 Claw。"),
    ("settings.modelsUnavailable", "模型列表不可用：{error}"),
    ("settings.eccLoadFailed", "读取 ECC 周期失败：{error}"),
    ("settings.eccApprovedNotice", "已批准 ECC 周期 {id}。"),
    ("settings.eccRejectedNotice", "已拒绝 ECC 周期 {id}。"),
    ("settings.eccReviewFailed", "记录 ECC 评审失败：{error}"),
    (
        "settings.eccReviewMismatch",
        "ECC 评审回执与持久化读回不一致。",
    ),
    (
        "settings.eccAdjudicateUnavailable",
        "裁决暂不可用：周期投影未持久化被观察动作身份，待后端读回表面。",
    ),
    ("view.policyAllow", "策略：允许"),
    ("view.policyConfirm", "策略：需确认（{reason}）"),
    ("view.policyDeny", "策略：拒绝（{reason}）"),
    ("view.roleTool", "工具"),
    ("view.roleSystem", "系统"),
    ("view.busyPrevious", "正在处理上一项操作，请稍后重试。"),
    ("view.runtimeClosed", "运行服务已关闭，请重新启动 Claw。"),
    ("view.toolCatalog", "工具目录"),
    ("view.backToChat", "返回聊天"),
    ("view.refreshTools", "刷新工具目录"),
    ("view.refresh", "刷新"),
    ("view.toolCatalogContent", "工具目录内容"),
    ("view.toolsLoading", "正在加载工具目录…"),
    ("view.toolsUnavailable", "工具目录不可用"),
    ("view.retryTools", "重试加载工具目录"),
    ("view.toolsRefreshing", "正在刷新工具目录…"),
    ("view.toolsEmpty", "暂无可用工具"),
    ("view.availableTools", "可用工具"),
    ("view.schemaUnavailable", "参数 schema 无法显示：{error}"),
    ("view.needsConfirm", "需要确认"),
    ("view.noConfirm", "无需确认"),
    ("view.category", "类别：{category}"),
    ("view.argSchema", "参数 schema"),
    ("view.runManualTool", "手动运行工具"),
    ("view.collapse", "收起"),
    ("view.manualRun", "手动运行"),
    ("view.executeTool", "执行工具"),
    ("view.execute", "执行"),
    ("view.cancelManual", "取消手动运行"),
    ("view.cancel", "取消"),
    ("view.searchHeader", "搜索会话"),
    ("view.searchSession", "搜索会话 · {shortcut}"),
    ("view.searchMemory", "搜索记忆"),
    ("view.sessionList", "会话列表"),
    ("view.expandSidebar", "展开侧栏"),
    ("view.collapseSidebar", "收起侧栏"),
    ("view.messageCount", "{count} 条消息"),
    ("view.currentSession", "当前会话"),
    ("view.selectSession", "选择会话：{name}"),
    ("view.unpin", "取消置顶"),
    ("view.pin", "置顶"),
    ("view.addTag", "添加会话标签"),
    ("view.tag", "标签"),
    ("view.manageSession", "管理会话"),
    ("view.syncStatus", "同步状态"),
    ("view.clearHistory", "清空历史记录"),
    (
        "view.clearHistoryNote",
        "删除当前会话的全部消息，保留会话本身。",
    ),
    ("view.clear", "清空"),
    ("view.confirmClear", "确认清空"),
    ("view.archiveSession", "归档会话"),
    (
        "view.archiveNote",
        "从会话列表中移除当前会话，保留已存数据。",
    ),
    ("view.archive", "归档"),
    ("view.confirmArchive", "确认归档"),
    ("view.back", "返回"),
    ("view.add", "添加"),
    ("view.addingTag", "正在添加…"),
    ("view.addTagPrompt", "输入标签后添加"),
    ("view.tagHint", "最多 64 字节，Enter 添加，Esc 取消。"),
    ("view.searchResults", "{count} 个结果"),
    ("view.closeSearch", "关闭搜索"),
    ("view.searchKeys", "↑ ↓ 选择　Enter 打开　Esc 关闭"),
    ("view.recentSessions", "最近会话"),
    ("view.sessionsLoading", "正在加载会话…"),
    ("view.noSessions", "暂无会话"),
    ("view.newSession", "新建会话"),
    ("view.syncing", "正在同步…"),
    ("view.resultPending", "结果待确认"),
    ("view.requestAccepted", "请求已受理"),
    ("view.running", "正在运行"),
    ("view.waitingConfirm", "等待确认"),
    ("view.recoveryNeeded", "需要恢复处理"),
    ("view.cancelling", "正在取消"),
    ("view.cancelled", "已取消"),
    ("view.waitingAck", "等待确认收件"),
    ("view.completed", "已完成"),
    ("view.failed", "执行失败"),
    ("view.selectSessionPrompt", "请选择会话"),
    ("view.ready", "就绪"),
    ("view.messageIndex", "第 {index} 条消息"),
    ("view.editNote", "编辑批注"),
    ("view.addNote", "添加批注"),
    ("view.quoteMessage", "引用消息"),
    ("view.quoteWithNote", "带批注引用"),
    ("view.deleteNote", "删除批注"),
    ("view.newOrSelect", "新建或选择会话"),
    ("view.welcome", "想聊点什么？"),
    ("view.myNote", "我的批注"),
    ("view.editingNote", "正在编辑批注"),
    ("view.retryOriginal", "重试原始发送"),
    (
        "view.retryOriginalAria",
        "使用原会话、请求身份、消息和附件重试一次",
    ),
    ("view.editOriginal", "重新编辑原始消息"),
    ("view.confirmDone", "确认完成"),
    ("view.pendingTool", "待确认工具：{name}"),
    ("view.allow", "允许"),
    ("view.deny", "拒绝"),
    ("view.cancelRun", "取消运行"),
    ("view.removeAttachment", "移除附件 {label}"),
    ("view.saveNote", "保存批注"),
    (
        "view.noteCaption",
        "第 {index} 条消息的批注 · 仅在本窗口保留",
    ),
    ("view.cancelEditNote", "取消编辑批注"),
    ("view.sendMessage", "发送消息"),
    ("view.composerHint", "Enter 发送，Shift+Enter 换行"),
    ("view.targetAgent", "目标智能体：{label}"),
    ("view.dispatchTo", "分派至：{label}"),
    ("view.clearTargetAgent", "取消目标智能体"),
    ("view.addFiles", "添加图片或文本文件"),
    ("view.preparingAttachments", "正在准备附件…"),
    ("view.modelConfig", "模型配置  {provider} · {model}"),
    ("view.modelConfigLoading", "正在读取模型配置…"),
    ("view.modelConfigUnavailable", "模型配置不可用"),
    (
        "view.historyEstimate",
        "历史估算 {history} / {window} tokens",
    ),
    (
        "view.historyEstimateNote",
        "已保存的历史约 {history} tokens，当前配置的上下文上限为 {window} tokens。实际请求按预算选取历史，还需为系统提示、工具和回复预留空间。",
    ),
    ("view.estimatingHistory", "正在估算历史…"),
    (
        "view.estimatingHistoryNote",
        "正在读取已保存的会话历史和上下文上限。",
    ),
    ("view.historyEstimateUnavailable", "历史估算不可用"),
    (
        "view.historyEstimateNoteUnavailable",
        "暂时无法读取上下文预览。重新选择会话可刷新估算。",
    ),
    ("agents.created", "已创建智能体 {name}（{id}）。"),
    (
        "agents.createdMismatch",
        "创建回执与读回的智能体列表不一致。",
    ),
    ("agents.createFailed", "创建智能体失败：{failure}"),
    ("agents.pause", "暂停"),
    ("agents.resume", "恢复"),
    ("agents.archive", "归档"),
    ("agents.confirmArchive", "确认归档"),
    ("agents.proposed", "已提出工具配置提案 {id}，等待批准。"),
    ("agents.proposeFailed", "提出工具配置提案失败：{failure}"),
    ("agents.approvedNotice", "已批准提案 {id}。"),
    ("agents.rejectedNotice", "已拒绝提案 {id}。"),
    ("agents.decisionFailed", "记录治理决定失败：{failure}"),
    (
        "agents.applied",
        "已应用工具配置，仅影响之后的新智能体租约。",
    ),
    ("agents.applyFailed", "应用工具配置失败：{failure}"),
    ("agents.pausedDone", "已暂停智能体 {name}。"),
    ("agents.pausedFailed", "暂停智能体失败：{failure}"),
    (
        "agents.pausedMismatch",
        "暂停回执与读回的智能体状态不一致。",
    ),
    ("agents.resumedDone", "已恢复智能体 {name}。"),
    ("agents.resumedFailed", "恢复智能体失败：{failure}"),
    (
        "agents.resumedMismatch",
        "恢复回执与读回的智能体状态不一致。",
    ),
    ("agents.archivedDone", "已归档智能体 {name}。"),
    ("agents.archivedFailed", "归档智能体失败：{failure}"),
    (
        "agents.archivedMismatch",
        "归档回执与读回的智能体状态不一致。",
    ),
    (
        "agents.nameInvalid",
        "智能体名称需为 1–128 字节且不含控制字符。",
    ),
    ("agents.busy", "已有智能体操作正在处理，请稍候。"),
    ("agents.closed", "智能体服务已关闭，请重新启动 Claw。"),
    ("agents.profileTitle", "工具配置 · {name}"),
    (
        "agents.profileNote",
        "可见工具裁剪仅作用于后续新智能体租约，不是执行安全边界；变更先提案、批准后应用。",
    ),
    ("agents.enable", "启用"),
    ("agents.disable", "禁用"),
    ("agents.approve", "批准"),
    ("agents.reject", "拒绝"),
    ("agents.confirmApply", "确认应用"),
    ("agents.apply", "应用"),
    ("agents.unavailableLabel", "智能体不可用"),
    ("agents.loading", "正在读取智能体列表…"),
    ("agents.runtimeUnavailable", "运行时不可用：{error}"),
    ("agents.retry", "重试"),
    ("agents.create", "创建"),
    ("agents.createTitle", "创建智能体"),
    (
        "agents.createNote",
        "新智能体使用当前生效模型，创建后为运行中状态；输入名称后按 Enter 或点“创建”。",
    ),
    ("agents.listTitle", "智能体列表"),
    ("agents.listCount", "共 {count} 个智能体（含默认智能体）。"),
    ("agents.listEmpty", "运行时未返回任何智能体。"),
    ("agents.refresh", "刷新智能体"),
    ("agents.title", "智能体"),
    ("agents.targeted", "目标中"),
    ("agents.setTarget", "设为目标"),
    ("agents.collapseProfile", "收起配置"),
    ("agents.profile", "工具配置"),
    ("agents.modelActive", "模型：{model} · 活跃运行：{count}"),
    ("agents.idLabel", "ID：{id}"),
    ("agents.unspecified", "未指定"),
    ("agents.statusRunning", "运行中"),
    ("agents.statusPaused", "已暂停"),
    ("agents.statusArchived", "已归档"),
    ("agents.statusProposed", "待批准"),
    ("agents.statusApproved", "已批准"),
    ("agents.statusRejected", "已拒绝"),
    ("agents.statusApplied", "已应用"),
    ("agents.statusStale", "已过期"),
    ("diag.title", "运行诊断"),
    ("diag.unavailable", "运行时诊断服务不可用。"),
    ("diag.closed", "运行时诊断服务已关闭，请重新启动 Claw。"),
    ("diag.busy", "已有运行时诊断正在处理，请稍后刷新。"),
    ("diag.unavailableLabel", "运行时诊断不可用"),
    ("diag.refresh", "刷新运行诊断"),
    ("diag.statusTitle", "运行时诊断状态"),
    ("diag.waiting", "等待运行诊断。"),
    ("diag.loading", "正在读取运行时诊断…"),
    ("diag.healthy", "健康"),
    ("diag.warning", "发现问题"),
    ("diag.panelTitle", "运行诊断"),
    ("diag.probedAvailable", "已探测可用"),
    ("diag.probedUnavailable", "已探测不可用"),
    ("diag.notProbed", "未探测"),
    ("diag.available", "可用"),
    ("diag.unavailableShort", "不可用"),
    ("diag.status", "运行状态"),
    ("diag.uptime", "运行时间"),
    ("diag.memory", "内存存储"),
    ("diag.snapshotGeneration", "配置快照代次"),
    ("diag.snapshotFingerprint", "快照指纹"),
    ("diag.collectedAt", "采集时间"),
    ("diag.requestTokenMetrics", "请求与令牌指标"),
    ("diag.storageReserve", "存储预留"),
    ("diag.storageReserveValue", "{bytes} 字节，{items} 项"),
    ("diag.storageStatus", "存储状态"),
    ("diag.logsDropped", "诊断日志丢弃"),
    ("diag.logWriteFailed", "诊断日志写入失败：{error}"),
    ("diag.backupCheck", "备份校验"),
    (
        "diag.backupValue",
        "checkpoint {checkpoint}，memory {memory}，恢复对账 {recovery}",
    ),
    ("diag.verified", "已验证"),
    ("diag.unverified", "未验证"),
    ("diag.recoveryNeeded", "需要"),
    ("diag.recoveryNotNeeded", "无需"),
    ("diag.recoveryStatus", "恢复状态"),
    ("diag.admission", "普通准入"),
    (
        "diag.admissionValue",
        "活动 {active}（空闲 {activeIdle}），等待 {waiting}（空闲 {waitingIdle}）",
    ),
    ("diag.admissionStatus", "准入状态"),
    ("diag.noIssues", "没有发现运行时问题。"),
    ("diag.runtimeIssues", "运行时问题"),
    ("diag.activeTasks", "活动任务"),
    ("diag.admissionCapacity", "准入容量"),
    ("diag.capacityValue", "{available} / {capacity} 可用"),
    ("diag.agentCount", "智能体数"),
    ("diag.rejectedRequests", "被拒绝请求"),
    ("diag.uptimeHM", "{hours} 小时 {minutes} 分钟"),
    ("diag.uptimeMS", "{minutes} 分钟 {seconds} 秒"),
    ("comp.message", "消息"),
    ("comp.placeholder", "给 Claw 发消息…"),
    ("comp.switching", "正在切换会话，输入已暂停"),
    ("comp.composerHint", "Enter 发送，Shift+Enter 换行"),
    ("comp.myNote", "我的批注"),
    ("comp.notePlaceholder", "写下批注…"),
    (
        "comp.noteHint",
        "批注仅保留在本窗口。Enter 换行，Esc 取消。",
    ),
    ("comp.searchPlaceholder", "搜索会话标题或标签"),
    ("comp.searchLabel", "搜索标题或标签"),
    ("comp.searchHint", "上下键选择，Enter 打开，Esc 关闭搜索。"),
    ("comp.memorySearch", "记忆搜索"),
    ("comp.memorySearchLabel", "搜索记忆"),
    ("comp.memorySearchHint", "Enter 执行搜索，Esc 关闭。"),
    ("comp.sessionTag", "会话标签"),
    ("comp.tagPlaceholder", "输入标签…"),
    ("comp.tagHint", "Enter 添加标签，Esc 取消。"),
    ("comp.modelId", "模型标识"),
    ("comp.modelIdPlaceholder", "输入模型标识…"),
    ("comp.modelIdHint", "Enter 提出模型变更，Esc 返回。"),
    ("comp.agentName", "智能体名称"),
    ("comp.agentNamePlaceholder", "输入 1–128 字节的名称…"),
    ("comp.agentNameHint", "Enter 创建智能体，Esc 返回。"),
    ("comp.toolArgs", "工具参数 JSON"),
    ("comp.toolArgsHint", "Enter 执行工具，参数非法时不发送。"),
    (
        "comp.draftBudgetExceeded",
        "暂存草稿超过 8 MiB，请先发送或移除部分附件。",
    ),
    ("comp.quoteComposing", "请先结束输入法组词，再引用消息。"),
    ("comp.quoteSwitching", "会话正在切换，请稍后再引用。"),
    ("notes.authorYou", "你"),
    ("notes.authorClaw", "Claw"),
    ("notes.authorTool", "工具"),
    ("notes.authorSystem", "系统"),
    ("notes.noteHeader", "**我的批注**"),
    ("notes.composingEdit", "请先结束输入法组词，再编辑批注。"),
    (
        "search.listUnavailable",
        "会话列表不可用，请关闭搜索并同步状态。",
    ),
    ("search.syncing", "正在同步，请稍候…"),
    ("search.pendingDraft", "请先同步上一次发送的结果。"),
    ("search.empty", "暂无会话"),
    ("search.noMatch", "没有匹配的会话"),
    (
        "tool.invalidJson",
        "工具参数不是合法 JSON，请修正后再执行。",
    ),
    (
        "attach.budgetError",
        "本地输入 JSON 超过 8 MiB，请缩短消息或减少附件。",
    ),
    (
        "attach.nameUnrecognized",
        "无法识别附件文件名，请重新选择文件。",
    ),
    ("attach.maxParts", "最多可添加 {max} 个附件。"),
    (
        "attach.partInvalid",
        "第 {index} 个附件的格式或内容无效，请重新选择。",
    ),
    ("attach.unsupported", "格式不受支持，请选择图片或文本文件。"),
    ("attach.emptyImage", "是空图片，请重新选择。"),
    ("attach.textTooLarge", "超过 512 KiB 文本文件限制。"),
    ("attach.utf8", "需要使用 UTF-8 文本编码。"),
    ("attach.partInvalidName", "文件名或文本内容无效。"),
    ("attach.readFailed", "读取失败（{error}）。"),
    ("attach.regularFileOnly", "只支持普通文件。"),
    ("attach.changed", "文件已更改，请重新选择。"),
    ("attach.textLabel", "文本 {number}"),
    ("attach.imageLabel", "图片 {number}"),
    ("attach.attachmentPrefix", "附件 · {label}"),
    ("mem.loading", "正在读取…"),
    ("mem.unavailable", "不可用"),
    ("mem.sourceBand", "记忆上下文源"),
    ("mem.shortTerm", "短期会话"),
    ("mem.longTerm", "长期记忆"),
    ("mem.database", "数据库"),
    ("mem.context", "上下文"),
    ("mem.countValue", "{count} 条"),
    ("mem.contextLoading", "正在估算…"),
    (
        "mem.compressIdle",
        "可手动压缩当前会话上下文；自动压缩策略未由运行时投影。",
    ),
    ("mem.compressLoading", "正在压缩当前会话…"),
    (
        "mem.compressReady",
        "压缩前 {before} → 压缩后 {after} tokens，移除 {removed} 条。",
    ),
    ("mem.compressFailed", "压缩失败：{error}"),
    ("mem.compressTitle", "压缩当前会话上下文"),
    ("mem.compressing", "压缩中…"),
    ("mem.compress", "压缩会话"),
    ("mem.compressAria", "会话压缩"),
    ("mem.searchUnavailable", "记忆搜索不可用"),
    ("mem.searchFailed", "记忆搜索失败：{error}"),
    ("mem.sourceFailed", "记忆统计读取失败：{error}"),
    ("mem.queryEmpty", "请输入记忆搜索内容。"),
    ("mem.queryTooLong", "记忆搜索内容不能超过 4096 字节。"),
    ("mem.searchComposing", "请先结束输入法组词，再执行搜索。"),
    ("mem.searchBusy", "已有记忆搜索正在处理，请稍后重试。"),
    ("mem.searchClosed", "记忆搜索服务已关闭，请重新启动 Claw。"),
    ("mem.sourceBusy", "已有记忆统计正在处理，请稍后重试。"),
    ("mem.sourceClosed", "记忆统计服务已关闭，请重新启动 Claw。"),
    ("mem.searchTitle", "记忆搜索"),
    ("mem.search", "搜索"),
    ("mem.resultsAria", "记忆搜索结果"),
    ("mem.idle", "输入关键词并按 Enter 搜索记忆。"),
    ("mem.idleAria", "等待输入记忆搜索内容"),
    ("mem.searching", "正在搜索记忆…"),
    ("mem.searchingAria", "正在搜索记忆"),
    ("mem.empty", "没有找到匹配的记忆。"),
    ("mem.emptyAria", "没有匹配的记忆"),
    ("mem.errorAria", "记忆搜索失败"),
    (
        "mem.resultMeta",
        "来源：{source} · 时间：{time} · 相关度：{score}",
    ),
    ("mem.resultAria", "记忆结果 {index}，{metadata}"),
    ("session.noRetryable", "没有可重试的原始请求。"),
    ("session.changed", "原始请求或会话已变化，请重新同步。"),
    (
        "session.retryExpired",
        "原请求的重试期限已过或已重试，请重新同步运行状态。",
    ),
    (
        "session.admissionMissing",
        "尚未找到这次发送的受理记录，请重新同步。",
    ),
    ("session.archived", "会话已归档或不存在，请选择其他会话。"),
    (
        "session.listRefreshFailed",
        "会话列表刷新失败，请重新同步。{error}",
    ),
    (
        "session.unknownResult",
        "发送结果未知，请重新同步，避免重复发送。",
    ),
    (
        "session.snapshotMismatch",
        "原请求与运行快照不匹配，请重新同步。",
    ),
    (
        "session.targetMismatch",
        "运行快照的目标智能体与所选不一致，请重新同步。",
    ),
    (
        "session.targetAgentMismatch",
        "目标智能体绑定与持久化读回不一致。",
    ),
    (
        "session.targetAgentRefreshFailed",
        "读回目标智能体失败：{error}",
    ),
    (
        "session.runStateChanged",
        "运行状态已变化，请重新同步后再操作。",
    ),
    (
        "session.pinStateChanged",
        "当前会话或置顶状态已变化，请重新同步。",
    ),
    (
        "session.sessionChanged",
        "当前会话已变化或已归档，请重新同步。",
    ),
    (
        "session.pendingRequest",
        "当前会话仍有未完成的请求，请先处理后再操作。",
    ),
    (
        "session.pinUnconfirmed",
        "无法确认置顶操作的结果，请核对会话列表。{error}",
    ),
    (
        "session.pinUnconfirmedReason",
        "无法确认置顶操作的结果。{error} {reason}",
    ),
    (
        "session.tagWriteUnconfirmed",
        "无法确认标签写入结果：{write_error}；会话列表刷新失败：{refresh_error}",
    ),
    (
        "session.tagCommittedListStale",
        "标签已提交，但会话列表刷新失败，请重新同步：{refresh_error}",
    ),
    ("session.addTagFailed", "无法添加标签：{write_error}"),
    (
        "session.tagMissingAfterRefresh",
        "标签已写入，但刷新后的会话列表未包含该标签，请重新同步。",
    ),
    (
        "session.clearUnconfirmed",
        "无法确认清空结果，请重新同步：{error}",
    ),
    (
        "session.clearStillPresent",
        "清空请求已返回，但历史仍存在，请重新同步。",
    ),
    ("session.clearFailed", "无法清空会话历史：{error}"),
    ("session.toolJsonInvalid", "工具参数不是合法 JSON：{error}"),
    ("session.toolSerializeFailed", "工具参数序列化失败：{error}"),
    (
        "session.archiveUnconfirmed",
        "无法确认归档结果，请重新同步：{error}",
    ),
    (
        "session.archiveStillPresent",
        "归档请求已返回，但会话仍在列表中，请重新同步。",
    ),
    ("session.archiveFailed", "无法归档会话：{error}"),
    ("session.toolCatalogUnavailable", "工具目录不可用：{error}"),
    (
        "session.resyncFirst",
        "请先重新同步，确认上一次发送的结果。",
    ),
    (
        "session.sessionOrRequestChanged",
        "会话已变化或上次请求尚未处理，请重新同步。",
    ),
    (
        "session.originalInputNotEditable",
        "当前请求的原始输入不可编辑。",
    ),
    ("session.originalUnavailable", "原始请求已不可用。"),
    (
        "session.inputMismatch",
        "原始输入与当前请求不匹配，请重新同步。",
    ),
    ("session.stateNotAllowed", "当前运行状态不允许此操作。"),
    (
        "session.longReplyPaused",
        "回复较长，实时预览已暂停，完成后将显示完整记录。",
    ),
    ("session.draftKept", "会话或草稿已更改，已保留当前内容。"),
    (
        "session.composingSwitch",
        "请先结束输入法组词，再切换会话。",
    ),
    (
        "session.notReadySend",
        "当前会话尚未准备好发送，请先同步运行状态。",
    ),
    ("session.notReadyAttachments", "会话未就绪或附件已达上限。"),
    ("session.filePickerClosed", "文件选择服务已关闭。"),
    (
        "session.draftChangedReselect",
        "草稿已更改，请重新选择附件。",
    ),
    ("session.chooseAttachFailed", "选择附件失败（{error}）。"),
    ("session.manualToolCall", "手动调用工具 '{tool}'"),
    ("session.defaultTitle", "新会话"),
];

/// The copy table for a locale.
fn table(locale: Locale) -> &'static [(&'static str, &'static str)] {
    match locale {
        Locale::En => EN,
        Locale::ZhCn => ZH_CN,
    }
}

/// Look up the translated copy for `key` under `locale`. A missing entry falls
/// back to English, then to the key literal itself so a missing entry fails
/// visibly instead of rendering an empty label.
pub(super) fn translate(locale: Locale, key: &'static str) -> &'static str {
    if let Some((_, copy)) = table(locale).iter().find(|(k, _)| *k == key) {
        return copy;
    }
    if let Some((_, copy)) = EN.iter().find(|(k, _)| *k == key) {
        return copy;
    }
    key
}

/// Look up `key` and fill every placeholder in `args` in the one entry.
/// This is the single interpolation point for callers that do not carry a
/// [`Notice`]; placeholders never reach the UI as raw `.replace` chains.
pub(super) fn translate_args(
    locale: Locale,
    key: &'static str,
    args: &[(&'static str, String)],
) -> String {
    let mut out = translate(locale, key).to_string();
    for (name, value) in args {
        out = out.replace(&format!("{{{name}}}"), value);
    }
    out
}

/// A channel message that reaches the panel as either a stable dictionary key
/// or a verbatim raw string. Keys are resolved under the panel's own locale;
/// raw facade errors are appended by the caller and are never translated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Notice {
    /// Stable dictionary key; placeholders are filled by the panel.
    Key {
        key: &'static str,
        args: Vec<(&'static str, String)>,
    },
    /// Dynamic facade error, shown verbatim.
    Raw(String),
}

impl Notice {
    /// A stable key with no placeholder arguments.
    pub(super) fn key(key: &'static str) -> Self {
        Self::Key {
            key,
            args: Vec::new(),
        }
    }

    /// A stable key carrying placeholder arguments.
    pub(super) fn key_args(key: &'static str, args: Vec<(&'static str, String)>) -> Self {
        Self::Key { key, args }
    }
}

/// Resolve a channel notice to panel copy under `locale`. Raw strings are
/// returned unchanged.
pub(super) fn render(locale: Locale, notice: &Notice) -> String {
    match notice {
        Notice::Key { key, args } => translate_args(locale, key, args),
        Notice::Raw(raw) => raw.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    fn placeholder_names(copy: &str) -> std::collections::BTreeSet<String> {
        let mut names = std::collections::BTreeSet::new();
        for m in copy.match_indices('{') {
            let rest = &copy[m.0 + 1..];
            if let Some(end) = rest.find('}') {
                names.insert(rest[..end].to_string());
            }
        }
        names
    }

    #[test]
    fn every_entry_has_non_empty_bilingual_copy() {
        for (key, copy) in EN.iter() {
            assert!(!copy.is_empty(), "en copy empty for {key}");
        }
        for (key, copy) in ZH_CN.iter() {
            assert!(!copy.is_empty(), "zh copy empty for {key}");
        }
    }

    #[test]
    fn locale_tables_share_the_same_keys_without_duplicates() {
        let en_keys: std::collections::BTreeSet<_> = EN.iter().map(|(k, _)| *k).collect();
        let zh_keys: std::collections::BTreeSet<_> = ZH_CN.iter().map(|(k, _)| *k).collect();
        assert_eq!(en_keys, zh_keys, "en/zh key sets differ");
        assert_eq!(EN.len(), en_keys.len(), "duplicate keys in EN");
        assert_eq!(ZH_CN.len(), zh_keys.len(), "duplicate keys in ZH_CN");
    }

    #[test]
    fn en_zh_placeholders_match_per_key() {
        let en: std::collections::BTreeMap<_, _> = EN.iter().copied().collect();
        for (key, zh) in ZH_CN.iter() {
            let en_copy = en.get(key).expect("key exists in EN");
            assert_eq!(
                placeholder_names(en_copy),
                placeholder_names(zh),
                "placeholder mismatch for {key}"
            );
        }
    }

    #[test]
    fn unknown_key_falls_back_to_the_key_literal() {
        assert_eq!(translate(Locale::En, "no.such.key"), "no.such.key");
        assert_eq!(translate(Locale::ZhCn, "no.such.key"), "no.such.key");
    }

    #[test]
    fn locale_resolves_from_config_value() {
        assert_eq!(Locale::from_config("zh-CN"), Locale::ZhCn);
        assert_eq!(Locale::from_config("en"), Locale::En);
        assert_eq!(Locale::from_config(""), Locale::En);
        assert_eq!(Locale::from_config("fr"), Locale::En);
        assert_eq!(Locale::ZhCn.code(), "zh-CN");
        assert_eq!(Locale::En.code(), "en");
    }

    #[test]
    fn no_dictionary_key_is_left_unreferenced() {
        let native_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join("native");
        let mut corpus = String::new();
        for entry in fs::read_dir(&native_dir).expect("native dir readable") {
            let path = entry.expect("entry").path();
            if path.extension().map(|ext| ext == "rs").unwrap_or(false)
                && path.file_name().map(|n| n != "i18n.rs").unwrap_or(false)
            {
                corpus.push_str(&fs::read_to_string(&path).expect("source readable"));
            }
        }
        let unreferenced: Vec<&str> = EN
            .iter()
            .map(|(k, _)| *k)
            .filter(|key| !corpus.contains(key))
            .collect();
        assert!(
            unreferenced.is_empty(),
            "dictionary keys never referenced: {unreferenced:?}"
        );
    }
}
