import { create } from "zustand";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { ActionSummary, ChatHistoryMessage, ContentPart, ContextBudgetProjection, ContextCompressionResult, ContextProjection, RobotDiagnostics, RunInput, RuntimeErrorInfo } from "@/types/api";
import { translateText } from "@/i18n";

export type { ActionSummary, ContentPart, RobotDiagnostics } from "@/types/api";

export type ProjectionStatus = "loading" | "ready" | "empty" | "error" | "unavailable";

export function isTauriRuntimeAvailable(): boolean {
  return typeof window !== "undefined"
    && Object.prototype.hasOwnProperty.call(window, "__TAURI_INTERNALS__");
}

export interface GuiPresentationConfig {
  font_size: number;
  sidebar_width: number;
}

export function isGuiPresentationConfig(value: unknown): value is GuiPresentationConfig {
  if (!value || typeof value !== "object") return false;
  const config = value as Partial<GuiPresentationConfig>;
  return typeof config.font_size === "number"
    && Number.isFinite(config.font_size)
    && typeof config.sidebar_width === "number"
    && Number.isFinite(config.sidebar_width);
}

/** Apply the GUI's root presentation values from a validated config snapshot or preview. */
export function applyGuiPresentation(config: GuiPresentationConfig): void {
  if (typeof document === "undefined") return;
  document.documentElement.style.fontSize = `${config.font_size}px`;
  document.documentElement.style.setProperty("--sidebar-width", `${config.sidebar_width}px`);
}

export interface ChatMessage {
  id: string;
  role: "user" | "assistant" | "system" | "tool";
  content: string;
  timestamp: string | null;
  toolCalls?: any[];
  usage?: {
    promptTokens: number;
    completionTokens: number;
    totalTokens: number;
  };
  threadId?: string;
  inputParts?: ContentPart[];
  /** Only a durable context/resource failure exposes an editable input source. */
  failedRunId?: string;
  failedRequestId?: string;
}

/** Project the Rust history wire DTO into the store's presentation shape. */
function projectChatHistoryMessage(message: ChatHistoryMessage): ChatMessage {
  return {
    id: message.id,
    role: message.role,
    content: message.content,
    timestamp: message.timestamp,
    toolCalls: message.tool_calls ?? undefined,
    usage: message.usage
      ? {
          promptTokens: message.usage.prompt_tokens,
          completionTokens: message.usage.completion_tokens,
          totalTokens: message.usage.total_tokens,
        }
      : undefined,
    threadId: message.thread_id ?? undefined,
  };
}

export type ImageDetail = "auto" | "low" | "high";

export function isRuntimeErrorInfo(value: unknown): value is RuntimeErrorInfo {
  if (!value || typeof value !== "object") return false;
  const error = value as Partial<RuntimeErrorInfo>;
  return typeof error.code === "string" && typeof error.message === "string"
    && typeof error.retryable === "boolean" && typeof error.recovery_required === "boolean"
    && (error.audit_reference == null || typeof error.audit_reference === "string");
}

export function runtimeErrorMessage(value: unknown): string {
  if (isRuntimeErrorInfo(value)) return value.message;
  return value instanceof Error ? value.message : String(value);
}

export interface PendingChatRequest {
  threadId: string;
  requestId: string;
  content: string;
  inputParts: ContentPart[];
  messageId: string;
  mayExist: boolean;
}

function matchesPendingChat(pending: PendingChatRequest | null, identity: { thread_id: string; request_id: string }): boolean {
  return pending?.threadId === identity.thread_id && pending.requestId === identity.request_id;
}

export interface ToolInfo {
  name: string;
  description: string;
  category: string;
  parameters: any;
  requiresConfirmation: boolean;
}

export interface AgentState {
  id: string;
  name: string;
  status: "running" | "waiting" | "paused" | "archived" | "completed" | "failed" | "idle";
  model: string;
  currentTask: string;
  stepsCompleted: number;
  contextTokens: number;
  maxContextTokens: number;
  toolsUsed: Record<string, number>;
  metricsAvailable?: boolean;
  createdAt: string;
  lastActive: string;
  parentId?: string | null;
  childIds: string[];
}

export interface ContextState {
  totalTokens: number;
  maxTokens: number;
  messageTokens: number;
  toolTokens: number;
  systemTokens: number;
  compressionHistory: CompressionEvent[] | null;
  memoryLayers: MemoryLayers;
  /**
   * Nullable: the runtime exposes no durable compression-policy projection.
   * `null` renders as an explicit Unavailable; a default here would present an
   * unconnected policy as configured.
   */
  autoCompress: boolean | null;
  compressionThreshold: number | null;
  /** Exact backend request accounting; never recomputed from session estimates. */
  budget: ContextBudgetProjection | null;
}

/** Map the native wire response once at the IPC boundary. */
function projectContext(context: ContextProjection): ContextState {
  return {
    totalTokens: context.total_tokens,
    maxTokens: context.max_tokens,
    messageTokens: context.message_tokens,
    toolTokens: context.tool_tokens,
    systemTokens: context.system_tokens,
    compressionHistory: context.compression_history?.map((event) => ({
      timestamp: event.timestamp,
      beforeTokens: event.before_tokens,
      afterTokens: event.after_tokens,
      method: event.method,
      entriesRemoved: event.entries_removed,
    })) ?? null,
    memoryLayers: {
      shortTermCount: context.memory_layers.short_term_count,
      longTermCount: context.memory_layers.long_term_count,
      episodicCount: context.memory_layers.episodic_count,
      semanticVectors: context.memory_layers.semantic_vectors,
    },
    autoCompress: context.auto_compress,
    compressionThreshold: context.compression_threshold,
    budget: context.budget ?? null,
  };
}

export interface CompressionEvent {
  timestamp: string;
  beforeTokens: number;
  afterTokens: number;
  method: string;
  entriesRemoved: number;
}

export interface MemoryLayers {
  shortTermCount: number;
  longTermCount: number;
  episodicCount: number | null;
  semanticVectors: number | null;
}

export interface FileEntry {
  path: string;
  name: string;
  isDir: boolean;
  depth: number;
  status: "unmodified" | "modified" | "added" | "deleted" | "renamed" | "untracked";
  size: number;
  icon: string;
}

export interface GitStatus {
  branch: string;
  modified: number;
  staged: number;
  untracked: number;
  ahead: number;
  behind: number;
  isClean: boolean;
}

export interface WorktreeState {
  rootPath: string;
  currentBranch: string;
  files: FileEntry[];
  gitStatus: GitStatus;
  recentBranches: string[];
}

/** Validate the small set of fields the worktree panel dereferences. */
export function isWorktreeState(value: unknown): value is WorktreeState {
  if (!value || typeof value !== "object") return false;
  const worktree = value as Partial<WorktreeState>;
  const gitStatus = worktree.gitStatus as Partial<GitStatus> | undefined;
  return typeof worktree.rootPath === "string"
    && typeof worktree.currentBranch === "string"
    && Array.isArray(worktree.files)
    && Array.isArray(worktree.recentBranches)
    && !!gitStatus
    && typeof gitStatus.branch === "string"
    && typeof gitStatus.modified === "number"
    && typeof gitStatus.staged === "number"
    && typeof gitStatus.untracked === "number"
    && typeof gitStatus.ahead === "number"
    && typeof gitStatus.behind === "number"
    && typeof gitStatus.isClean === "boolean";
}

export interface WorkspaceProjection {
  activeRoot: string;
  managedRoots: string[];
}

export interface TaskInfo {
  id: string;
  taskType: string;
  status: string;
  /**
   * `process_projection.duration_ms` is `Option<u64>` on the Rust side: a
   * projection without a measured duration serializes to `null`, which must
   * not be flattened into a synthetic `0`.
   */
  durationMs: number | null;
  agentId?: string | null;
  description: string;
}

export type RunLifecycleState =
  | "accepted"
  | "running"
  | "waiting_confirmation"
  | "recovery_required"
  | "cancelling"
  | "cancelled"
  | "completed_pending_ack"
  | "completed"
  | "failed";

// These sets mirror `claw_api::RunLifecycleState::is_terminal`
// (crates/claw-api/src/runtime.rs:187) and `requires_operator()`.  The runtime
// remains the source of truth; the mirror only keeps the presentation
// projection bounded and avoids treating an ACK receipt as an active worker.
//
// `cancelling` is deliberately absent from both sets. It is progress, not a
// terminal state: `RuntimeFacade::cancel` first publishes
// `kind = Cancelled { reason: "cancellation requested: …" }` together with
// `state = Cancelling` (crates/claw-runtime/src/facade.rs:1810-1815) and only
// writes the durable `state = Cancelled` once the in-flight graph command or
// agent worker actually returns (facade.rs:1823-1829, and the provider-only
// fallback at facade.rs:1863-1869). Treating `cancelling` as terminal would
// report a run as finished while its agent task is still executing.
// `store.test.ts` locks this invariant.
const TERMINAL_RUN_STATES: ReadonlySet<RunLifecycleState> = new Set([
  "cancelled",
  "completed_pending_ack",
  "completed",
  "failed",
]);
const REMOVED_RUN_STATES: ReadonlySet<RunLifecycleState> = new Set([
  "cancelled",
  "completed",
  "failed",
]);
const OPERATOR_RUN_STATES: ReadonlySet<RunLifecycleState> = new Set([
  "waiting_confirmation",
  "recovery_required",
]);

export function isTerminalRunState(state: RunLifecycleState): boolean {
  return TERMINAL_RUN_STATES.has(state);
}

export function isRemovedRunState(state: RunLifecycleState): boolean {
  return REMOVED_RUN_STATES.has(state);
}

export function requiresOperatorRunState(state: RunLifecycleState): boolean {
  return OPERATOR_RUN_STATES.has(state);
}

const requiresOperator = requiresOperatorRunState;

export type EccStage = "observed" | "corrected" | "verified" | "closed" | "escalated";
export type EccSignal =
  | "reflection_issue"
  | "tool_failure"
  | "recovery_required"
  | "context_pressure"
  | "environment_success"
  | "environment_failure";
export type EccReviewStatus = "not_required" | "pending" | "approved" | "rejected";
/**
 * Environment verdict for one cycle, mirroring `ecc_verdict` in claw-api.
 * `null` means the environment did not decide and must never read as success.
 */
export type EccVerdict =
  | "env_success"
  | "env_failure"
  | "operator_success"
  | "operator_failure";
export type EccVerdictSource = "device_ack" | "tool_return" | "operator";
export type EccCorrection =
  | { type: "review_learning_candidate" }
  | { type: "tighten_context"; target_tokens: number }
  | { type: "require_human_recovery" };

export interface EccCycleProjection {
  cycle_id: string;
  run_id: string;
  request_id: string;
  snapshot_fingerprint: string;
  stage: EccStage;
  score: number;
  signals: EccSignal[];
  corrections: EccCorrection[];
  candidate_reference: string | null;
  audit_reference: string | null;
  review_status: EccReviewStatus;
  observed_at: string;
  corrected_at: string | null;
  verified_at: string | null;
  closed_at: string | null;
  updated_at: string;
  /** Environment verdict, or `null` when the environment did not decide. */
  verdict: EccVerdict | null;
  verdict_source: EccVerdictSource | null;
  /** JSON array of per-action evidence records backing `verdict`. */
  verdict_provenance: string | null;
}

export interface ProviderCapabilities {
  tools: boolean;
  streaming_tool_calls: boolean;
  model_discovery: boolean;
  structured_output: boolean;
  multimodal_input: boolean;
  limitation_reasons?: Record<string, string | null>;
}

export interface ProviderCapabilityLimitation {
  capability: string;
  state: "supported" | "unavailable";
  reason: string;
}

export interface ProviderProjection {
  providerName: string;
  model: string;
  generation: number;
  snapshotFingerprint: string;
  available: boolean;
  capabilities: ProviderCapabilities;
  limitations: ProviderCapabilityLimitation[];
}

export type GovernanceDomain = "prompt" | "model" | "permission" | "plugin" | "source" | "workspace_rule";
export type GovernanceStatus = "proposed" | "approved" | "rejected" | "applied" | "stale";

export interface GovernanceProposal {
  proposal_id: string;
  domain: GovernanceDomain;
  target: string;
  summary: string;
  before_fingerprint: string;
  after_fingerprint: string;
  requested_by: string;
  status: GovernanceStatus;
  reviewer_id: string | null;
  audit_reference: string | null;
  created_at: string;
  decided_at: string | null;
  applied_at: string | null;
}

export interface RuntimeEvent {
  thread_id: string;
  request_id: string;
  trace_id: string;
  run_id: string | null;
  agent_id: string | null;
  sequence: number;
  snapshot_fingerprint: string;
  state: RunLifecycleState;
  kind: {
    type:
      | "snapshot"
      | "accepted"
      | "token"
      | "tool_started"
      | "tool_completed"
      | "confirmation_required"
      | "recovery_required"
      | "completed"
      | "cancelled"
      | "failed"
      | "ack_required"
      | "ecc_updated";
    snapshot?: RunSnapshot;
    content?: string;
    message?: { role: string; content: string };
    tool_name?: string;
    reason?: string;
    action_id?: string;
    pending_action?: ActionSummary | null;
    error?: {
      code: string;
      message: string;
      retryable: boolean;
      recovery_required: boolean;
      audit_reference?: string | null;
    };
    cycle?: EccCycleProjection;
  };
}

export interface RunSnapshot {
  thread_id: string;
  request_id: string;
  run_id: string;
  trace_id: string;
  /**
   * Nullable because the durable runtime event layer may omit the agent id.
   * The GUI projects the missing value instead of inventing a placeholder so
   * the store never becomes a second source of run identity.
   */
  agent_id: string | null;
  snapshot_fingerprint: string;
  state: RunLifecycleState;
  sequence: number;
  messages: Array<{ role: string; content: string }>;
  pending_action: ActionSummary | null;
  error: RuntimeErrorInfo | null;
  recovery_required: boolean;
  ack_required: boolean;
  ecc: EccCycleProjection | null;
  started_at?: string | null;
  updated_at?: string | null;
}

/**
 * Keep runtime messages in the thread/session projection instead of copying
 * the complete conversation into the bounded GUI run index. Snapshot events
 * still carry messages transiently so the active chat can be reconciled.
 */
function projectRunSnapshot(snapshot: RunSnapshot): RunSnapshot {
  return snapshot.messages.length === 0 ? snapshot : { ...snapshot, messages: [] };
}

function appendRunFailureMessage(
  messages: ChatMessage[],
  runId: string,
  requestId: string,
  threadId: string,
  activeThreadId: string | null,
  error: RunSnapshot["error"],
): ChatMessage[] {
  if (threadId !== activeThreadId) return messages;
  const messageId = `${runId}:error`;
  const existing = messages.findIndex((message) => message.id === messageId);
  if (existing >= 0 && !error) return messages;
  const detail = error?.message?.trim();
  // Only the core error classification may describe retry semantics, and the
  // durable event carries no wall-clock stamp: a locally generated timestamp
  // would present a fabricated fact. Leave it null instead.
  const base = detail
    ? translateText("run.failed", { detail })
    : translateText("run.failedNoDetail");
  const content = error?.retryable
    ? `${base} (${translateText("run.retryable")})`
    : base;
  const failure: ChatMessage = {
    id: messageId,
    role: "system",
    content,
    timestamp: null,
    threadId,
    ...(error && !error.recovery_required && (error.code === "context" || error.code === "resource_limit")
      ? { failedRunId: runId, failedRequestId: requestId } : {}),
  };
  return existing < 0 ? [...messages, failure]
    : messages.map((message, index) => index === existing ? failure : message);
}

/**
 * Defensive front-end bound for the runtime-owned run projection. Runtime
 * admission already imposes its own limit; this cap prevents a stale or
 * incompatible backend from making the GUI grow without limit. Operator
 * states and active runs win over acknowledgement-only entries when trimming.
 */
export const MAX_PROJECTED_RUNS = 256;

/**
 * True when the bounded projection is at its cap, so older durable entries
 * may have been dropped. The operator sees an explicit truncation notice
 * instead of a silently under-reporting count.
 */
export function isRunProjectionAtCap(runs: Record<string, RunSnapshot>): boolean {
  return Object.keys(runs).length >= MAX_PROJECTED_RUNS;
}

function compareProjectedRuns(
  left: [string, RunSnapshot],
  right: [string, RunSnapshot],
): number {
  const [, leftRun] = left;
  const [, rightRun] = right;
  const leftOperator = requiresOperator(leftRun.state) ? 1 : 0;
  const rightOperator = requiresOperator(rightRun.state) ? 1 : 0;
  if (leftOperator !== rightOperator) return rightOperator - leftOperator;

  const leftActive = isTerminalRunState(leftRun.state) ? 0 : 1;
  const rightActive = isTerminalRunState(rightRun.state) ? 0 : 1;
  if (leftActive !== rightActive) return rightActive - leftActive;

  const leftUpdated = leftRun.updated_at ? Date.parse(leftRun.updated_at) : Number.NaN;
  const rightUpdated = rightRun.updated_at ? Date.parse(rightRun.updated_at) : Number.NaN;
  if (Number.isFinite(leftUpdated) && Number.isFinite(rightUpdated) && leftUpdated !== rightUpdated) {
    return rightUpdated - leftUpdated;
  }
  if (leftRun.sequence !== rightRun.sequence) return leftRun.sequence > rightRun.sequence ? -1 : 1;
  return leftRun.run_id.localeCompare(rightRun.run_id);
}

export function boundRunProjection(
  runs: Record<string, RunSnapshot>,
  preferredRunId?: string,
): Record<string, RunSnapshot> {
  const entries = Object.entries(runs)
    .filter(([, run]) => !isRemovedRunState(run.state))
    .sort(compareProjectedRuns)
  if (entries.length <= MAX_PROJECTED_RUNS || !preferredRunId) {
    return Object.fromEntries(entries.slice(0, MAX_PROJECTED_RUNS));
  }
  const preferred = entries.findIndex(([runId]) => runId === preferredRunId);
  if (preferred < 0 || preferred < MAX_PROJECTED_RUNS) {
    return Object.fromEntries(entries.slice(0, MAX_PROJECTED_RUNS));
  }
  const bounded = entries.slice(0, MAX_PROJECTED_RUNS - 1);
  bounded.push(entries[preferred]);
  return Object.fromEntries(bounded);
}

/**
 * Defensive bound for the runtime-owned ECC projection. Pending or otherwise
 * operator-relevant cycles are ranked before ordinary history. The current
 * run is explicitly retained when trimming so a history burst cannot hide the
 * item that the operator is working on. Ties use cycle_id rather than locale
 * collation to keep the result deterministic across runtimes.
 */
export const MAX_PROJECTED_ECC_CYCLES = 256;

/** ECC counterpart of {@link isRunProjectionAtCap}. */
export function isEccProjectionAtCap(cycles: Record<string, EccCycleProjection>): boolean {
  return Object.keys(cycles).length >= MAX_PROJECTED_ECC_CYCLES;
}

function eccCycleRequiresOperator(cycle: EccCycleProjection): boolean {
  return cycle.review_status === "pending"
    || cycle.stage === "escalated"
    || cycle.corrections.some((correction) => correction.type === "require_human_recovery");
}

function compareProjectedEccCycles(
  left: [string, EccCycleProjection],
  right: [string, EccCycleProjection],
): number {
  const [, leftCycle] = left;
  const [, rightCycle] = right;
  const leftOperator = eccCycleRequiresOperator(leftCycle) ? 1 : 0;
  const rightOperator = eccCycleRequiresOperator(rightCycle) ? 1 : 0;
  if (leftOperator !== rightOperator) return rightOperator - leftOperator;

  const leftUpdated = Date.parse(leftCycle.updated_at);
  const rightUpdated = Date.parse(rightCycle.updated_at);
  if (Number.isFinite(leftUpdated) && Number.isFinite(rightUpdated) && leftUpdated !== rightUpdated) {
    return rightUpdated - leftUpdated;
  }
  if (Number.isFinite(leftUpdated) !== Number.isFinite(rightUpdated)) {
    return Number.isFinite(leftUpdated) ? -1 : 1;
  }
  if (leftCycle.cycle_id === rightCycle.cycle_id) return 0;
  return leftCycle.cycle_id < rightCycle.cycle_id ? -1 : 1;
}

export function boundEccProjection(
  cycles: Record<string, EccCycleProjection>,
  preferredRunId?: string,
): Record<string, EccCycleProjection> {
  const entries = Object.entries(cycles).sort(compareProjectedEccCycles);
  if (entries.length <= MAX_PROJECTED_ECC_CYCLES) {
    return Object.fromEntries(entries);
  }

  const bounded = entries.slice(0, MAX_PROJECTED_ECC_CYCLES);
  if (preferredRunId) {
    const selectedCycleIds = new Set(bounded.map(([cycleId]) => cycleId));
    const preferred = entries.filter(([, cycle]) => cycle.run_id === preferredRunId);
    for (const entry of preferred) {
      if (selectedCycleIds.has(entry[0])) continue;

      // Evict the oldest ordinary entry first. If the projection is saturated
      // by operator items, evict the oldest non-current operator item instead;
      // this keeps the current run visible without allowing it to grow the
      // projection past the fixed cap.
      let replacementIndex = -1;
      for (let index = bounded.length - 1; index >= 0; index -= 1) {
        if (!eccCycleRequiresOperator(bounded[index][1])) {
          replacementIndex = index;
          break;
        }
      }
      if (replacementIndex < 0) {
        for (let index = bounded.length - 1; index >= 0; index -= 1) {
          if (bounded[index][1].run_id !== preferredRunId) {
            replacementIndex = index;
            break;
          }
        }
      }
      if (replacementIndex < 0) break;
      selectedCycleIds.delete(bounded[replacementIndex][0]);
      bounded[replacementIndex] = entry;
      selectedCycleIds.add(entry[0]);
    }
  }

  bounded.sort(compareProjectedEccCycles);
  return Object.fromEntries(bounded);
}

function sameRunIdentity(
  current: Pick<RunSnapshot, "thread_id" | "request_id" | "snapshot_fingerprint">,
  incoming: Pick<RunSnapshot, "thread_id" | "request_id" | "snapshot_fingerprint">,
): boolean {
  return current.thread_id === incoming.thread_id
    && current.request_id === incoming.request_id
    && current.snapshot_fingerprint === incoming.snapshot_fingerprint;
}

export interface Thread {
  id: string;
  title: string;
  agentId?: string | null;
  messageCount: number;
  createdAt: string;
  lastMessageAt: string;
  pinned: boolean;
  tags: string[];
}

export interface SystemHealth {
  agents: { total: number; running: number };
  scheduler: {
    capacity: number | null;
    used: number;
    available?: number;
    rejected_total?: number;
    outstanding_capacity?: number;
    outstanding_used?: number;
    outstanding_available?: number;
    token_resync_count?: number;
    retention_deleted_count?: number;
    closed: boolean;
    phase?: string;
  };
  context: { totalTokens: number; maxTokens: number; usagePercent: number } | null;
  metrics: { totalRequests: number; avgLatencyMs: number | null; errorCount: number } | null;
  /** Optional: omitted by runtimes that have no robot diagnostics projection. */
  robot?: RobotDiagnostics | null;
}

export type PanelId =
  | "chat"
  | "run-center"
  | "agents"
  | "context"
  | "worktree"
  | "process"
  | "memory"
  | "tools"
  | "debug"
  | "settings";

export interface AppState {
  activePanel: PanelId;
  isDarkMode: boolean;
  sidebarCollapsed: boolean;
  mobileNavOpen: boolean;
  isLoading: boolean;

  messages: ChatMessage[];
  /** One bounded, volatile admission draft; canonical replies/events settle its identity. */
  pendingChatRequest: PendingChatRequest | null;
  readFailedRunInput: (runId: string) => Promise<RunInput>;
  streamingMessageId: string | null;
  currentModel: string | null;
  configStatus: ProjectionStatus;
  configError: string | null;
  availableModels: string[];
  modelsStatus: ProjectionStatus;
  modelsError: string | null;

  tools: ToolInfo[];
  toolsStatus: ProjectionStatus;
  toolsError: string | null;
  selectedTool: string | null;

  logs: any[];
  metrics: any | null;

  agents: AgentState[];
  agentsStatus: ProjectionStatus;
  agentsError: string | null;
  selectedAgentId: string | null;

  context: ContextState | null;
  contextStatus: ProjectionStatus;
  contextError: string | null;
  /** Volatile result of the current thread's explicit compression, not history. */
  contextCompressionResult: ContextCompressionResult | null;
  worktree: WorktreeState | null;
  worktreeStatus: ProjectionStatus;
  worktreeError: string | null;
  workspace: WorkspaceProjection | null;
  workspaceStatus: ProjectionStatus;
  workspaceError: string | null;

  tasks: TaskInfo[];
  tasksStatus: "loading" | "ready" | "empty" | "unavailable" | "error";
  tasksError: string | null;
  systemHealth: SystemHealth | null;
  systemHealthStatus: "loading" | "ready" | "unavailable" | "error";
  systemHealthError: string | null;

  runs: Record<string, RunSnapshot>;
  runtimeLifecycleStatus: ProjectionStatus;
  runtimeLifecycleError: string | null;
  activeRunId: string | null;
  eccCycles: Record<string, EccCycleProjection>;
  eccStatus: ProjectionStatus;
  eccError: string | null;
  providerProjection: ProviderProjection | null;
  providerProjectionStatus: ProjectionStatus;
  providerProjectionError: string | null;
  governanceProposals: GovernanceProposal[];
  governanceStatus: ProjectionStatus;
  governanceError: string | null;

  threads: Thread[];
  threadsStatus: ProjectionStatus;
  threadsError: string | null;
  activeThreadId: string | null;

  setActivePanel: (p: PanelId) => void;
  setDarkMode: (isDark: boolean) => void;
  toggleDarkMode: () => void;
  toggleSidebar: () => void;
  setMobileNavOpen: (open: boolean) => void;
  loadConfig: () => Promise<void>;
  sendMessage: (content: string, inputParts?: ContentPart[]) => Promise<boolean>;
  clearChat: () => Promise<boolean>;
  loadTools: () => Promise<void>;
  loadModels: () => Promise<void>;
  setModel: (model: string) => Promise<GovernanceProposal | undefined>;
  applyModelChange: (proposalId: string, model: string) => Promise<void>;
  loadGovernanceProposals: () => Promise<void>;
  reviewGovernanceChange: (proposalId: string, decision: "approve" | "reject", reviewerId?: string) => Promise<void>;

  loadAgents: () => Promise<void>;
  createAgent: (name: string, model?: string, parentId?: string) => Promise<void>;
  deleteAgent: (id: string) => Promise<void>;
  updateAgentStatus: (id: string, status: "running" | "paused" | "archived") => Promise<void>;
  dispatchToAgent: (content: string, agentId: string) => Promise<void>;

  loadContext: () => Promise<void>;
  triggerCompression: (method?: string) => Promise<boolean>;

  loadWorktree: (root?: string) => Promise<void>;
  loadWorkspaces: () => Promise<void>;
  activateWorkspace: (root: string) => Promise<boolean>;
  addWorkspace: (root: string) => Promise<boolean>;
  removeWorkspace: (root: string) => Promise<boolean>;

  loadSystemHealth: () => Promise<void>;
  loadTasks: () => Promise<void>;

  loadThreads: () => Promise<void>;
  createThread: (title: string, agentId?: string) => Promise<void>;
  setActiveThread: (id: string | null) => Promise<void>;
  initializeRuntimeEvents: () => Promise<UnlistenFn>;
  loadRuntimeLifecycle: () => Promise<void>;
  loadEccCycles: () => Promise<void>;
  loadEccCycle: (runId: string) => Promise<EccCycleProjection | null>;
  reviewEccCycle: (cycleId: string, decision: "approve" | "reject") => Promise<void>;
  /** Records the operator's ground-truth decision about one action. */
  adjudicateEccCycle: (
    cycleId: string,
    action: ActionSummary,
    succeeded: boolean,
  ) => Promise<void>;
  loadProviderProjection: () => Promise<void>;
  cancelRun: (runId: string) => Promise<void>;
  resumeRun: (runId: string, approved: boolean) => Promise<void>;
  acknowledgeRun: (runId: string) => Promise<void>;
}

let runtimeLifecycleRequestGeneration = 0;
let worktreeRequestGeneration = 0;
let workspaceRequestGeneration = 0;
let threadProjectionGeneration = 0;
let contextRequestGeneration = 0;
let compressionRequestGeneration = 0;
let workspaceLoadInFlight: Promise<void> | null = null;
let workspaceMutationInFlight: Promise<boolean> | null = null;
let activeRuntimeEventsCleanup: (() => void) | null = null;
let runtimeEventsInitializationGeneration = 0;

function isCurrentThreadProjection(
  requestThreadId: string | null,
  requestGeneration: number,
  activeThreadId: string | null,
): boolean {
  return requestGeneration === threadProjectionGeneration && requestThreadId === activeThreadId;
}

/** Keep volatile token rendering bounded; durable snapshots remain the source of truth. */
export const MAX_TOKEN_ACCUMULATOR_BYTES = 64 * 1024;
export const TOKEN_FLUSH_THRESHOLD_BYTES = 4 * 1024;
/** Bound volatile work by run identity, including queued snapshot recovery. */
export const MAX_PENDING_RUNTIME_RUNS = 256;
/** Keep snapshot recovery responsive without creating an unbounded request fan-out. */
export const MAX_SNAPSHOT_RESYNC_IN_FLIGHT = 8;
const TOKEN_FLUSH_MAX_DELAY_MS = 16;
const tokenEncoder = typeof TextEncoder === "function" ? new TextEncoder() : null;

function utf8ByteLength(value: string): number {
  return tokenEncoder?.encode(value).byteLength ?? value.length;
}

function takeTokenPrefix(value: string, maxBytes: number): string {
  if (maxBytes <= 0) return "";
  if (utf8ByteLength(value) <= maxBytes) return value;

  let result = "";
  let usedBytes = 0;
  for (const character of value) {
    const characterBytes = utf8ByteLength(character);
    if (usedBytes + characterBytes > maxBytes) break;
    result += character;
    usedBytes += characterBytes;
  }
  return result;
}

export const useAppStore = create<AppState>((set, get) => ({
  activePanel: "chat",
  isDarkMode: true,
  sidebarCollapsed: false,
  mobileNavOpen: false,
  isLoading: false,
  messages: [],
  pendingChatRequest: null,
  streamingMessageId: null,
  /**
   * The active model is a durable runtime/config fact. It stays null until
   * `get_config` succeeds so no screen can present an invented model id.
   */
  currentModel: null,
  configStatus: "empty",
  configError: null,
  availableModels: [],
  modelsStatus: "empty",
  modelsError: null,
  tools: [],
  toolsStatus: "empty",
  toolsError: null,
  selectedTool: null,
  logs: [],
  metrics: null,
  agents: [],
  agentsStatus: "empty",
  agentsError: null,
  selectedAgentId: null,
  context: null,
  contextStatus: "empty",
  contextError: null,
  contextCompressionResult: null,
  worktree: null,
  worktreeStatus: "empty",
  worktreeError: null,
  workspace: null,
  workspaceStatus: "empty",
  workspaceError: null,
  tasks: [],
  tasksStatus: "empty",
  tasksError: null,
  systemHealth: null,
  systemHealthStatus: "loading",
  systemHealthError: null,
  runs: {},
  runtimeLifecycleStatus: "empty",
  runtimeLifecycleError: null,
  activeRunId: null,
  eccCycles: {},
  eccStatus: "empty",
  eccError: null,
  providerProjection: null,
  providerProjectionStatus: "empty",
  providerProjectionError: null,
  governanceProposals: [],
  governanceStatus: "empty",
  governanceError: null,
  threads: [],
  threadsStatus: "empty",
  threadsError: null,
  activeThreadId: null,

  setActivePanel: (panel) => set({ activePanel: panel, mobileNavOpen: false }),
  setDarkMode: (isDark) => set({ isDarkMode: isDark }),
  toggleDarkMode: () => set((s) => ({ isDarkMode: !s.isDarkMode })),
  toggleSidebar: () => set((s) => ({ sidebarCollapsed: !s.sidebarCollapsed })),
  setMobileNavOpen: (open) => set({ mobileNavOpen: open }),

  loadConfig: async () => {
    if (!isTauriRuntimeAvailable()) {
      set({ configStatus: "unavailable", configError: null, currentModel: null });
      return;
    }
    set({ configStatus: "loading", configError: null });
    try {
      const config = await invoke<GuiPresentationConfig & { model: string; theme: string }>("get_config");
      if (isGuiPresentationConfig(config)) applyGuiPresentation(config);
      set({ currentModel: config.model, isDarkMode: config.theme !== "light", configStatus: "ready" });
    } catch (e) {
      // Never keep an invented model id on a failed load.
      set({ currentModel: null, configStatus: "error", configError: String(e) });
    }
  },

  sendMessage: async (content, inputParts = []) => {
    if (get().isLoading) return false;
    if (!isTauriRuntimeAvailable()) {
      const errorMsg: ChatMessage = {
        id: crypto.randomUUID(),
        role: "system",
        content: translateText("run.previewUnavailable"),
        timestamp: new Date().toISOString(),
      };
      set((s) => ({ messages: [...s.messages, errorMsg], isLoading: false }));
      return false;
    }
    let { activeThreadId } = get();
    let request: PendingChatRequest | null = null;
    try {
      const pending = get().pendingChatRequest;
      const partFields = ["type", "text", "name", "media_type", "url", "detail", "data"];
      if (pending && (pending.threadId !== activeThreadId || pending.content !== content
        || JSON.stringify(pending.inputParts, partFields) !== JSON.stringify(inputParts, partFields))) {
        throw new Error(translateText("chat.pendingAdmission"));
      }
      set({ isLoading: true });
      if (!activeThreadId) {
        const thread = await invoke<Thread>("create_thread", { title: content.slice(0, 80) });
        if (get().activeThreadId !== null) return false;
        set((s) => ({ threads: [thread, ...s.threads], activeThreadId: thread.id }));
        activeThreadId = thread.id;
      }
      request = pending ?? { threadId: activeThreadId, requestId: crypto.randomUUID(), content,
        inputParts: inputParts.map((part) => ({ ...part })), messageId: crypto.randomUUID(), mayExist: false };
      const userMsg: ChatMessage = {
        id: request.messageId,
        role: "user",
        content,
        timestamp: new Date().toISOString(),
        threadId: activeThreadId,
        inputParts: request.inputParts.length > 0 ? request.inputParts : undefined,
      };
      set((s) => ({ messages: s.messages.some((message) => message.id === userMsg.id) ? s.messages : [...s.messages, userMsg],
        isLoading: true, pendingChatRequest: request }));
      const runId = await invoke<string>(request.inputParts.length > 0 ? "start_multimodal_run" : "start_run", {
        threadId: request.threadId,
        requestId: request.requestId,
        content: request.content,
        agentId: null,
        ...(request.inputParts.length > 0 ? { inputParts: request.inputParts } : {}),
      });
      set((s) => {
        const run = s.runs[runId];
        const failed = s.messages.some((message) => message.id === `${runId}:error` && message.threadId === activeThreadId);
        return { pendingChatRequest: s.pendingChatRequest?.requestId === request?.requestId ? null : s.pendingChatRequest,
          ...(s.activeThreadId === activeThreadId ? { activeRunId: failed ? null : runId,
            isLoading: run ? !isTerminalRunState(run.state) && !requiresOperatorRunState(run.state) : !failed } : {}) };
      });
      return true;
    } catch (e) {
      const errorMsg: ChatMessage = {
        id: crypto.randomUUID(),
        role: "system",
        content: translateText("run.failed", { detail: runtimeErrorMessage(e) }),
        timestamp: new Date().toISOString(),
        threadId: activeThreadId ?? undefined,
      };
      const notSubmitted = isRuntimeErrorInfo(e) && "request_not_admitted" in e && e.request_not_admitted === true;
      set((s) => {
        const run = request ? Object.values(s.runs).find((run) => matchesPendingChat(request, run)) : undefined;
        const samePending = request?.requestId === s.pendingChatRequest?.requestId;
        const discard = notSubmitted && !run && !request?.mayExist && samePending;
        const messages = discard ? s.messages.filter((message) => message.id !== request?.messageId) : s.messages;
        return { pendingChatRequest: discard ? null : samePending && s.pendingChatRequest
          ? { ...s.pendingChatRequest, mayExist: true } : s.pendingChatRequest,
          ...(s.activeThreadId === activeThreadId ? { messages: [...messages, errorMsg],
            isLoading: run ? !isTerminalRunState(run.state) && !requiresOperatorRunState(run.state) : false } : {}) };
      });
      return false;
    }
  },

  readFailedRunInput: async (runId) => {
    if (!isTauriRuntimeAvailable()) throw new Error(translateText("run.previewUnavailable"));
    const state = get();
    const source = state.messages.find((message) => message.failedRunId === runId);
    const threadId = state.activeThreadId;
    const generation = threadProjectionGeneration;
    if (!threadId || source?.threadId !== threadId || !source.failedRequestId
      || state.isLoading || state.pendingChatRequest) {
      throw new Error(translateText("chat.failedInputUnavailable"));
    }
    const input = await invoke<RunInput>("get_failed_run_input", { threadId, runId });
    if (!isCurrentThreadProjection(threadId, generation, get().activeThreadId)
      || get().isLoading || get().pendingChatRequest || !get().messages.includes(source)) {
      throw new Error(translateText("chat.newerDraftKept"));
    }
    if (input.thread_id !== threadId || input.run_id !== runId || input.request_id !== source.failedRequestId
      || typeof input.user_message !== "string" || !Array.isArray(input.input_parts)) {
      throw new Error(translateText("chat.failedInputUnavailable"));
    }
    return input;
  },

  clearChat: async () => {
    try {
      const { activeThreadId } = get();
      if (!activeThreadId) return false;
      const requestGeneration = threadProjectionGeneration;
      await invoke("clear_history", { threadId: activeThreadId });
      if (!isCurrentThreadProjection(activeThreadId, requestGeneration, get().activeThreadId)) {
        if (get().activeThreadId === activeThreadId) {
          await get().setActiveThread(activeThreadId);
        }
        return true;
      }
      threadProjectionGeneration += 1;
      set({ messages: [], contextStatus: "loading", contextError: null, contextCompressionResult: null });
      void get().loadContext();
      return true;
    } catch (e) {
      console.error("Clear failed:", e);
      return false;
    }
  },

  loadTools: async () => {
    if (!isTauriRuntimeAvailable()) {
      set({ toolsStatus: "unavailable", toolsError: null });
      return;
    }
    set({ toolsStatus: "loading", toolsError: null });
    try {
      const tools = await invoke<ToolInfo[]>("list_tools");
      set({ tools, toolsStatus: tools.length === 0 ? "empty" : "ready" });
    } catch (e) {
      console.error("Failed to load tools:", e);
      const error = String(e);
      set({ toolsStatus: error.toLowerCase().includes("unavailable") ? "unavailable" : "error", toolsError: error });
    }
  },

  loadModels: async () => {
    if (!isTauriRuntimeAvailable()) {
      set({ modelsStatus: "unavailable", modelsError: null });
      return;
    }
    set({ modelsStatus: "loading", modelsError: null });
    try {
      const models = await invoke<string[]>("get_models");
      set({ availableModels: models, modelsStatus: models.length === 0 ? "empty" : "ready" });
    } catch (e) {
      console.error("Failed to load models:", e);
      const error = String(e);
      set({ modelsStatus: error.toLowerCase().includes("unavailable") ? "unavailable" : "error", modelsError: error });
    }
  },

  setModel: async (model) => {
    if (!isTauriRuntimeAvailable()) {
      set({ modelsStatus: "unavailable", modelsError: null });
      return;
    }
    try {
      const proposal = await invoke<GovernanceProposal>("propose_model_change", {
        model,
        requestedBy: "desktop-model-selector",
      });
      // 只提案，不自批：store 是展示层，不得把自己的提案当成授权
      // （见 claw-api governance 模块文档）。审批与应用发生在治理面板的人工决定之后。
      // 在那之前 runtime 仍运行旧模型，因此这里也不能把 currentModel 投影成新模型。
      await get().loadGovernanceProposals();
      return proposal;
    } catch (e) {
      set({ modelsError: String(e) });
      throw e;
    }
  },

  applyModelChange: async (proposalId, model) => {
    try {
      if (!isTauriRuntimeAvailable()) throw new Error(translateText("run.previewUnavailable"));
      const candidate = model.trim();
      if (!candidate || new TextEncoder().encode(candidate).byteLength > 256) throw new Error(translateText("panel.modelCandidateInvalid"));
      const application = await invoke<{ generation: number; fingerprint: string }>("apply_model_change", {
        proposalId, model: candidate,
      }).then((value) => ({ value, error: null }), (error: unknown) => ({ value: null, error }));
      // A lost reply can follow activation. Read the actual state before reporting it.
      const [projection, config, proposals] = await Promise.all([
        invoke<ProviderProjection>("get_provider_projection"),
        invoke<{ model: string }>("get_config"),
        invoke<GovernanceProposal[]>("list_governance_proposals"),
      ]);
      const newer = get().providerProjection;
      if ((newer && newer.generation > projection.generation) || config.model !== projection.model) {
        throw new Error(translateText("panel.modelReadbackMismatch"));
      }
      set({ currentModel: config.model, configStatus: "ready", providerProjection: projection,
        providerProjectionStatus: "ready", providerProjectionError: null,
        governanceProposals: proposals, governanceStatus: proposals.length > 0 ? "ready" : "empty", governanceError: null });
      if (application.error !== null) throw application.error;
      const receipt = proposals.find((proposal) => proposal.proposal_id === proposalId);
      if (receipt?.domain !== "model" || receipt.target !== "config.agent.model" || receipt.status !== "applied"
        || config.model !== candidate || receipt.after_fingerprint !== projection.snapshotFingerprint
        || application.value?.fingerprint !== receipt.after_fingerprint
        || application.value.generation !== projection.generation) {
        throw new Error(translateText("panel.modelReadbackMismatch"));
      }
      set({ modelsError: null });
      await get().loadModels();
    } catch (error) {
      set({ modelsError: String(error) });
      throw error;
    }
  },

  loadGovernanceProposals: async () => {
    if (!isTauriRuntimeAvailable()) {
      set({ governanceStatus: "unavailable", governanceError: null });
      return;
    }
    set({ governanceStatus: "loading", governanceError: null });
    try {
      const proposals = await invoke<GovernanceProposal[]>("list_governance_proposals");
      set({ governanceProposals: proposals, governanceStatus: proposals.length === 0 ? "empty" : "ready" });
    } catch (error) {
      const message = String(error);
      set({
        governanceStatus: message.toLowerCase().includes("unavailable") ? "unavailable" : "error",
        governanceError: message,
      });
    }
  },

  reviewGovernanceChange: async (proposalId, decision, reviewerId = "desktop-operator") => {
    if (!isTauriRuntimeAvailable()) {
      set({ governanceStatus: "unavailable", governanceError: null });
      return;
    }
    try {
      const proposal = await invoke<GovernanceProposal>("review_governance_change", {
        proposalId,
        // reviewerId names an operator role, not a verified personal identity.
        // Review requires an explicit human action; proposing or applying never approves.
        reviewerId,
        decision,
      });
      set((state) => ({
        governanceProposals: state.governanceProposals.map((item) =>
          item.proposal_id === proposal.proposal_id ? proposal : item,
        ),
      }));
    } catch (error) {
      const message = String(error);
      set({
        governanceStatus: message.toLowerCase().includes("unavailable") ? "unavailable" : "error",
        governanceError: message,
      });
      throw error;
    }
  },

  // ── Multi-Agent ──────────────────────────────────────────────
  loadAgents: async () => {
    if (!isTauriRuntimeAvailable()) {
      set({ agentsStatus: "unavailable", agentsError: null });
      return;
    }
    set({ agentsStatus: "loading", agentsError: null });
    try {
      const agents = await invoke<AgentState[]>("list_agents");
      set({ agents, agentsStatus: agents.length === 0 ? "empty" : "ready" });
    } catch (e) {
      console.error("Failed to load agents:", e);
      const error = String(e);
      set({ agentsStatus: error.toLowerCase().includes("unavailable") ? "unavailable" : "error", agentsError: error });
    }
  },

  createAgent: async (name, model, parentId) => {
    if (!isTauriRuntimeAvailable()) {
      set({ agentsStatus: "unavailable", agentsError: null });
      return;
    }
    try {
      await invoke("create_agent", {
        request: { name, model, parent_id: parentId },
      });
      await get().loadAgents();
    } catch (e) {
      set({ agentsError: String(e) });
      throw e;
    }
  },

  deleteAgent: async (id) => {
    if (!isTauriRuntimeAvailable()) {
      set({ agentsStatus: "unavailable", agentsError: null });
      return;
    }
    try {
      await invoke("delete_agent", { agentId: id });
      await get().loadAgents();
    } catch (e) {
      set({ agentsError: String(e) });
      throw e;
    }
  },

  updateAgentStatus: async (id, status) => {
    if (!isTauriRuntimeAvailable()) {
      set({ agentsStatus: "unavailable", agentsError: null });
      return;
    }
    try {
      await invoke("update_agent_status", { agentId: id, status });
      await get().loadAgents();
    } catch (e) {
      set({ agentsError: String(e) });
      throw e;
    }
  },

  dispatchToAgent: async (content, agentId) => {
    if (!isTauriRuntimeAvailable()) {
      throw new Error(translateText("run.previewUnavailable"));
    }
    const trimmed = content.trim();
    if (!trimmed) return;
    let threadId = get().activeThreadId;
    if (!threadId) {
      const thread = await invoke<Thread>("create_thread", {
        title: trimmed.slice(0, 80),
        agentId,
      });
      set((state) => ({ threads: [thread, ...state.threads], activeThreadId: thread.id }));
      threadId = thread.id;
    }
    const requestId = crypto.randomUUID();
    const userMessage: ChatMessage = {
      id: requestId,
      role: "user",
      content: trimmed,
      timestamp: new Date().toISOString(),
      threadId,
    };
    set((state) => ({
      messages: [...state.messages, userMessage],
      isLoading: true,
      activeRunId: null,
    }));
    try {
      const runId = await invoke<string>("start_run", {
        threadId,
        requestId,
        content: trimmed,
        agentId,
      });
      set({ activeRunId: runId });
    } catch (error) {
      set((state) => ({
        isLoading: false,
        messages: [
          ...state.messages,
          {
            id: crypto.randomUUID(),
            role: "system",
            content: translateText("run.failed", { detail: String(error) }),
            timestamp: new Date().toISOString(),
            threadId,
          },
        ],
      }));
      throw error;
    }
  },

  // ── Context Management ───────────────────────────────────────
  loadContext: async () => {
    const contextGeneration = ++contextRequestGeneration;
    if (!isTauriRuntimeAvailable()) {
      set({ contextStatus: "unavailable", contextError: null });
      return;
    }
    const threadId = get().activeThreadId;
    const requestGeneration = threadProjectionGeneration;
    if (!threadId) {
      if (isCurrentThreadProjection(null, requestGeneration, get().activeThreadId)) {
        set({ contextStatus: "empty", contextError: null });
      }
      return;
    }
    set({ contextStatus: "loading", contextError: null });
    try {
      const ctx = projectContext(await invoke<ContextProjection>("get_context", { threadId }));
      if (contextGeneration !== contextRequestGeneration
        || !isCurrentThreadProjection(threadId, requestGeneration, get().activeThreadId)) return;
      set({ context: ctx, contextStatus: "ready" });
    } catch (e) {
      if (contextGeneration !== contextRequestGeneration
        || !isCurrentThreadProjection(threadId, requestGeneration, get().activeThreadId)) return;
      console.error("Failed to load context:", e);
      const error = String(e);
      set({ contextStatus: error.toLowerCase().includes("unavailable") ? "unavailable" : "error", contextError: error });
    }
  },

  triggerCompression: async (method) => {
    const compressionGeneration = ++compressionRequestGeneration;
    set({ contextCompressionResult: null });
    if (!isTauriRuntimeAvailable()) return false;
    const threadId = get().activeThreadId;
    const requestGeneration = threadProjectionGeneration;
    if (!threadId) return false;
    try {
      const result = await invoke<ContextCompressionResult | null>("compress_context", { method, threadId });
      if (!isCurrentThreadProjection(threadId, requestGeneration, get().activeThreadId)) return false;
      if (compressionGeneration !== compressionRequestGeneration) return true;
      await get().loadContext();
      if (!isCurrentThreadProjection(threadId, requestGeneration, get().activeThreadId)) return false;
      if (compressionGeneration !== compressionRequestGeneration) return true;
      // Older backends can acknowledge without returning statistics. Never
      // retain a previous result or fabricate savings for that response.
      if (result && Number.isSafeInteger(result.before) && result.before >= 0
        && Number.isSafeInteger(result.after) && result.after >= 0) {
        set({ contextCompressionResult: result });
      }
      return true;
    } catch (e) {
      console.error("Failed to compress context:", e);
      return false;
    }
  },

  // ── Worktree ─────────────────────────────────────────────────
  loadWorktree: async (root) => {
    if (!isTauriRuntimeAvailable()) {
      set({ worktreeStatus: "unavailable", worktreeError: null });
      return;
    }
    const requestGeneration = ++worktreeRequestGeneration;
    set({ worktreeStatus: "loading", worktreeError: null });
    try {
      const wt = await invoke<unknown>("scan_worktree", { root, maxDepth: 4 });
      if (requestGeneration !== worktreeRequestGeneration) return;
      if (!isWorktreeState(wt)) {
        set({
          worktreeStatus: "error",
          worktreeError: "Worktree projection did not match the desktop contract. Retry the panel.",
        });
        return;
      }
      set({ worktree: wt, worktreeStatus: "ready" });
    } catch (e) {
      if (requestGeneration !== worktreeRequestGeneration) return;
      console.error("Failed to load worktree:", e);
      const error = String(e);
      set({ worktreeStatus: error.toLowerCase().includes("unavailable") ? "unavailable" : "error", worktreeError: error });
    }
  },

  loadWorkspaces: () => {
    if (!isTauriRuntimeAvailable()) {
      workspaceRequestGeneration += 1;
      set({ workspaceStatus: "unavailable", workspaceError: null });
      return Promise.resolve();
    }

    if (workspaceMutationInFlight) return workspaceMutationInFlight.then(() => undefined);
    if (workspaceLoadInFlight) return workspaceLoadInFlight;

    const requestGeneration = ++workspaceRequestGeneration;
    set({ workspaceStatus: "loading", workspaceError: null });
    const request = (async () => {
      try {
        const workspace = await invoke<WorkspaceProjection>("get_workspace_projection");
        if (requestGeneration !== workspaceRequestGeneration) return;
        set({ workspace, workspaceStatus: workspace.managedRoots.length === 0 ? "empty" : "ready" });
      } catch (e) {
        if (requestGeneration !== workspaceRequestGeneration) return;
        const error = String(e);
        console.error("Failed to load workspaces:", e);
        set({ workspaceStatus: error.toLowerCase().includes("unavailable") ? "unavailable" : "error", workspaceError: error });
      }
    })().finally(() => {
      if (workspaceLoadInFlight === request) workspaceLoadInFlight = null;
    });
    workspaceLoadInFlight = request;
    return request;
  },

  activateWorkspace: (root) => {
    if (!isTauriRuntimeAvailable()) {
      workspaceRequestGeneration += 1;
      set({ workspaceStatus: "unavailable", workspaceError: "Desktop runtime is unavailable" });
      return Promise.resolve(false);
    }
    if (workspaceMutationInFlight) return Promise.resolve(false);

    const requestGeneration = ++workspaceRequestGeneration;
    workspaceLoadInFlight = null;
    set({ workspaceStatus: "loading", workspaceError: null });
    const mutation = (async () => {
      try {
        const workspace = await invoke<WorkspaceProjection>("activate_workspace", { root });
        if (requestGeneration !== workspaceRequestGeneration) return false;
        set({ workspace, workspaceStatus: "ready" });
        await get().loadWorktree(workspace.activeRoot);
        return true;
      } catch (e) {
        if (requestGeneration !== workspaceRequestGeneration) return false;
        const error = String(e);
        set({ workspaceStatus: "error", workspaceError: error });
        return false;
      }
    })().finally(() => {
      if (workspaceMutationInFlight === mutation) workspaceMutationInFlight = null;
    });
    workspaceMutationInFlight = mutation;
    return mutation;
  },

  addWorkspace: (root) => {
    if (!isTauriRuntimeAvailable()) {
      workspaceRequestGeneration += 1;
      set({ workspaceStatus: "unavailable", workspaceError: "Desktop runtime is unavailable" });
      return Promise.resolve(false);
    }
    if (workspaceMutationInFlight) return Promise.resolve(false);

    const requestGeneration = ++workspaceRequestGeneration;
    workspaceLoadInFlight = null;
    set({ workspaceStatus: "loading", workspaceError: null });
    const mutation = (async () => {
      try {
        const workspace = await invoke<WorkspaceProjection>("add_workspace", { root });
        if (requestGeneration !== workspaceRequestGeneration) return false;
        set({ workspace, workspaceStatus: "ready" });
        return true;
      } catch (e) {
        if (requestGeneration !== workspaceRequestGeneration) return false;
        set({ workspaceStatus: "error", workspaceError: String(e) });
        return false;
      }
    })().finally(() => {
      if (workspaceMutationInFlight === mutation) workspaceMutationInFlight = null;
    });
    workspaceMutationInFlight = mutation;
    return mutation;
  },

  removeWorkspace: (root) => {
    if (!isTauriRuntimeAvailable()) {
      workspaceRequestGeneration += 1;
      set({ workspaceStatus: "unavailable", workspaceError: "Desktop runtime is unavailable" });
      return Promise.resolve(false);
    }
    if (workspaceMutationInFlight) return Promise.resolve(false);

    const requestGeneration = ++workspaceRequestGeneration;
    workspaceLoadInFlight = null;
    set({ workspaceStatus: "loading", workspaceError: null });
    const mutation = (async () => {
      try {
        const workspace = await invoke<WorkspaceProjection>("remove_workspace", { root });
        if (requestGeneration !== workspaceRequestGeneration) return false;
        set({ workspace, workspaceStatus: "ready" });
        return true;
      } catch (e) {
        if (requestGeneration !== workspaceRequestGeneration) return false;
        set({ workspaceStatus: "error", workspaceError: String(e) });
        return false;
      }
    })().finally(() => {
      if (workspaceMutationInFlight === mutation) workspaceMutationInFlight = null;
    });
    workspaceMutationInFlight = mutation;
    return mutation;
  },

  // ── Process Monitoring ───────────────────────────────────────
  loadSystemHealth: async () => {
    if (!isTauriRuntimeAvailable()) {
      set({ systemHealth: null, systemHealthStatus: "unavailable", systemHealthError: null });
      return;
    }
    set({ systemHealthStatus: "loading", systemHealthError: null });
    try {
      const health = await invoke<SystemHealth>("get_system_health");
      set({ systemHealth: health, systemHealthStatus: "ready" });
    } catch (e) {
      console.error("Failed to load system health:", e);
      set({ systemHealth: null, systemHealthStatus: "error", systemHealthError: String(e) });
    }
  },

  loadTasks: async () => {
    if (!isTauriRuntimeAvailable()) {
      set({ tasks: [], tasksStatus: "unavailable", tasksError: null });
      return;
    }
    set({ tasksStatus: "loading", tasksError: null });
    try {
      const tasks = await invoke<TaskInfo[]>("list_tasks");
      set({ tasks, tasksStatus: tasks.length === 0 ? "empty" : "ready" });
    } catch (e) {
      console.error("Failed to load tasks:", e);
      const error = String(e);
      set({
        tasks: [],
        tasksStatus: error.toLowerCase().includes("unavailable") ? "unavailable" : "error",
        tasksError: error,
      });
    }
  },

  // ── Thread Management ────────────────────────────────────────
  loadThreads: async () => {
    if (!isTauriRuntimeAvailable()) {
      set({ threads: [], threadsStatus: "unavailable", threadsError: null });
      return;
    }
    set({ threadsStatus: "loading", threadsError: null });
    try {
      const threads = await invoke<Thread[]>("list_threads");
      set({ threads, threadsStatus: threads.length === 0 ? "empty" : "ready" });
    } catch (e) {
      const error = String(e);
      set({
        threads: [],
        threadsStatus: error.toLowerCase().includes("unavailable") ? "unavailable" : "error",
        threadsError: error,
      });
    }
  },

  createThread: async (title, agentId) => {
    if (!isTauriRuntimeAvailable()) {
      set({ threadsStatus: "unavailable", threadsError: null });
      return;
    }
    set({ threadsStatus: "loading", threadsError: null });
    try {
      const thread = await invoke<Thread>("create_thread", { title, agentId });
      set((s) => ({ threads: [thread, ...s.threads], activeThreadId: thread.id, threadsStatus: "ready" }));
    } catch (e) {
      const error = String(e);
      set({
        threadsStatus: error.toLowerCase().includes("unavailable") ? "unavailable" : "error",
        threadsError: error,
      });
    }
  },

  setActiveThread: async (id) => {
    const requestGeneration = ++threadProjectionGeneration;
    set({ contextCompressionResult: null });
    if (!id) {
      set({
        activeThreadId: null,
        messages: [],
        activeRunId: null,
        streamingMessageId: null,
        isLoading: false,
        contextStatus: "empty",
        contextError: null,
      });
      return;
    }
    set({
      activeThreadId: id,
      messages: [],
      isLoading: true,
      activeRunId: null,
      streamingMessageId: null,
      contextStatus: "loading",
      contextError: null,
    });
    void get().loadContext();
    try {
      const history = await invoke<ChatHistoryMessage[]>("get_history", { threadId: id });
      if (!isCurrentThreadProjection(id, requestGeneration, get().activeThreadId)) return;
      const projected = history.map(projectChatHistoryMessage);
      set({ messages: projected, isLoading: false });
      const projectedRuns = get().runs;
      const projectedActiveRunId = get().activeRunId;
      try {
        const latest = await invoke<RunSnapshot | null>("get_latest_run_snapshot", { threadId: id });
        if (!isCurrentThreadProjection(id, requestGeneration, get().activeThreadId)
          || get().messages !== projected) return;
        if (!latest) return;
        if (latest.thread_id !== id || typeof latest.run_id !== "string" || typeof latest.request_id !== "string") {
          throw new Error(translateText("chat.failedInputUnavailable"));
        }
        if (get().runs[latest.run_id] !== projectedRuns[latest.run_id]
          || get().activeRunId !== projectedActiveRunId) return;
        const removed = isRemovedRunState(latest.state);
        set((state) => {
          const nextRuns = { ...state.runs };
          if (removed) delete nextRuns[latest.run_id];
          else nextRuns[latest.run_id] = projectRunSnapshot(latest);
          return { runs: boundRunProjection(nextRuns, latest.run_id),
            activeRunId: removed ? null : latest.run_id,
            pendingChatRequest: matchesPendingChat(state.pendingChatRequest, latest) ? null : state.pendingChatRequest,
            isLoading: !isTerminalRunState(latest.state) && !requiresOperatorRunState(latest.state),
            messages: latest.state === "failed"
              ? appendRunFailureMessage(state.messages, latest.run_id, latest.request_id, id, id, latest.error)
              : state.messages };
        });
      } catch (error) {
        if (!isCurrentThreadProjection(id, requestGeneration, get().activeThreadId)
          || get().messages !== projected) return;
        set((state) => ({ messages: [...state.messages, { id: crypto.randomUUID(), role: "system",
          content: translateText("chat.latestRunUnavailable", { detail: runtimeErrorMessage(error) }), timestamp: null, threadId: id }] }));
      }
    } catch (error) {
      console.error("Failed to restore thread:", error);
      if (!isCurrentThreadProjection(id, requestGeneration, get().activeThreadId)) return;
      set({ messages: [], isLoading: false });
    }
  },

  initializeRuntimeEvents: async () => {
    const initializationGeneration = ++runtimeEventsInitializationGeneration;
    activeRuntimeEventsCleanup?.();
    type BufferedToken = {
      latest: RuntimeEvent;
      visibleContent: string;
      visibleBytes: number;
      needsResync: boolean;
    };
    type ScheduledTokenFlush =
      | { kind: "frame"; frameId: number; timeoutId: number }
      | { kind: "microtask" };
    type SnapshotResyncState = "queued" | "in_flight";
    const pendingTokens = new Map<string, BufferedToken>();
    const pendingSnapshotResyncs = new Map<string, SnapshotResyncState>();
    const pendingRunIds = new Set<string>();
    let snapshotResyncsInFlight = 0;
    let scheduledTokenFlush: ScheduledTokenFlush | null = null;
    let disposed = false;
    const reservePendingRun = (runId: string): boolean => {
      if (pendingRunIds.has(runId)) return true;
      if (pendingRunIds.size >= MAX_PENDING_RUNTIME_RUNS) return false;
      pendingRunIds.add(runId);
      return true;
    };
    const releasePendingRun = (runId: string) => {
      if (!pendingTokens.has(runId) && !pendingSnapshotResyncs.has(runId)) {
        pendingRunIds.delete(runId);
      }
    };
    const appendToken = (buffered: BufferedToken, content: string) => {
      if (!content || buffered.needsResync) return;
      const remainingBytes = MAX_TOKEN_ACCUMULATOR_BYTES - buffered.visibleBytes;
      if (remainingBytes <= 0) {
        buffered.needsResync = true;
        return;
      }
      const visible = takeTokenPrefix(content, remainingBytes);
      buffered.visibleContent += visible;
      buffered.visibleBytes += utf8ByteLength(visible);
      if (visible.length !== content.length) buffered.needsResync = true;
    };
    const flushBufferedTokens = (runId: string, requestResync = true) => {
      const buffered = pendingTokens.get(runId);
      if (!buffered) return;
      pendingTokens.delete(runId);

      const { latest } = buffered;
      const content = buffered.visibleContent;
      const needsResync = buffered.needsResync;
      set((state) => {
        const previousRun = state.runs[runId];
        if (previousRun && !sameRunIdentity(previousRun, latest)) {
          return state;
        }
        const replaceRun = !previousRun || latest.sequence > previousRun.sequence;
        const isCurrentThread = latest.thread_id === state.activeThreadId;
        const existingMessage = content && isCurrentThread
          ? state.messages.find((message) => message.id === runId)
          : undefined;
        const messages = content && isCurrentThread
          ? existingMessage
            ? state.messages.map((message) =>
                message.id === runId
                  ? { ...message, content: message.content + content }
                  : message,
              )
            : [
                ...state.messages,
                {
                  id: runId,
                  role: "assistant" as const,
                  content,
                  // The durable token stream carries no wall-clock stamp; a
                  // local one would be a fabricated fact that disappears on
                  // reload. Durable history also renders as null.
                  timestamp: null,
                  threadId: latest.thread_id,
                },
              ]
          : state.messages;
        if (!replaceRun && messages === state.messages) {
          return state;
        }
        const terminal = isTerminalRunState(latest.state);
        const removed = isRemovedRunState(latest.state);
        const waitingForOperator = requiresOperator(latest.state);
        const nextRun: RunSnapshot = {
          thread_id: latest.thread_id,
          request_id: latest.request_id,
          run_id: runId,
          trace_id: latest.trace_id,
          agent_id: latest.agent_id,
          snapshot_fingerprint: latest.snapshot_fingerprint,
          state: latest.state,
          sequence: latest.sequence,
          messages: [],
          // An operator wait without a durable pending action is projected as
          // "no details", never as a synthesized action card.
          pending_action: requiresOperator(latest.state) ? latest.kind.pending_action ?? null : null,
          error: previousRun?.error ?? null,
          recovery_required: latest.state === "recovery_required",
          ack_required: latest.state === "completed_pending_ack",
          ecc: previousRun?.ecc ?? null,
        };
        const nextRuns = { ...state.runs };
        if (removed) delete nextRuns[runId];
        else if (replaceRun) nextRuns[runId] = nextRun;
        const nextActiveRunId = isCurrentThread && !removed
          ? runId
          : state.activeRunId === runId
            ? null
            : state.activeRunId;
        return {
          ...(replaceRun ? { runs: boundRunProjection(nextRuns, runId) } : {}),
          pendingChatRequest: matchesPendingChat(state.pendingChatRequest, latest) ? null : state.pendingChatRequest,
          activeRunId: replaceRun ? nextActiveRunId : state.activeRunId,
          streamingMessageId: replaceRun
            ? terminal ? null : runId
            : state.streamingMessageId,
          isLoading: replaceRun && isCurrentThread
            ? !terminal && !waitingForOperator
            : state.isLoading,
          messages,
        };
      });
      if (needsResync && requestResync && !disposed) {
        requestSnapshotResync(runId);
      }
      releasePendingRun(runId);
    };
    const cancelScheduledTokenFlush = () => {
      if (!scheduledTokenFlush) return;
      if (scheduledTokenFlush.kind === "frame") {
        if (typeof window.cancelAnimationFrame === "function") {
          window.cancelAnimationFrame(scheduledTokenFlush.frameId);
        }
        window.clearTimeout(scheduledTokenFlush.timeoutId);
      }
      scheduledTokenFlush = null;
    };
    const flushPendingTokens = () => {
      cancelScheduledTokenFlush();
      if (disposed) {
        pendingTokens.clear();
        pendingSnapshotResyncs.clear();
        pendingRunIds.clear();
        return;
      }
      for (const runId of [...pendingTokens.keys()]) {
        flushBufferedTokens(runId);
      }
    };
    const scheduleTokenFlush = () => {
      const flushImmediately = [...pendingTokens.values()].some(
        (buffered) => buffered.visibleBytes >= TOKEN_FLUSH_THRESHOLD_BYTES || buffered.needsResync,
      );
      if (flushImmediately) {
        flushPendingTokens();
        return;
      }
      if (scheduledTokenFlush) return;
      if (typeof window.requestAnimationFrame === "function") {
        const frameId = window.requestAnimationFrame(flushPendingTokens);
        scheduledTokenFlush = {
          kind: "frame",
          frameId,
          timeoutId: window.setTimeout(flushPendingTokens, TOKEN_FLUSH_MAX_DELAY_MS),
        };
      } else {
        scheduledTokenFlush = { kind: "microtask" };
        queueMicrotask(flushPendingTokens);
      }
    };
    const pumpSnapshotResyncs = () => {
      if (disposed) return;
      while (snapshotResyncsInFlight < MAX_SNAPSHOT_RESYNC_IN_FLIGHT) {
        const next = [...pendingSnapshotResyncs.entries()]
          .find(([, state]) => state === "queued");
        if (!next) return;
        const [runId] = next;
        pendingSnapshotResyncs.set(runId, "in_flight");
        snapshotResyncsInFlight += 1;
        void invoke<RunSnapshot>("get_run_snapshot", { runId })
          .then(applySnapshot)
          .catch((error) => console.error("Failed to resync bounded runtime token projection:", error))
          .finally(() => {
            snapshotResyncsInFlight = Math.max(0, snapshotResyncsInFlight - 1);
            pendingSnapshotResyncs.delete(runId);
            releasePendingRun(runId);
            pumpSnapshotResyncs();
          });
      }
    };
    const requestSnapshotResync = (runId: string) => {
      if (disposed || pendingSnapshotResyncs.has(runId)) return;
      // A saturated volatile projection fails closed: discard the display-only
      // chunk and wait for the next durable lifecycle/snapshot event rather
      // than allocating another map entry or request queue item.
      if (!reservePendingRun(runId)) return;
      pendingSnapshotResyncs.set(runId, "queued");
      pumpSnapshotResyncs();
    };
    const resolveSnapshotResync = (runId: string) => {
      // Keep an in-flight request registered until its own promise settles;
      // otherwise a late duplicate event could enqueue a second request whose
      // entry would be removed by the first request's cleanup.
      if (pendingSnapshotResyncs.get(runId) !== "queued") return;
      pendingSnapshotResyncs.delete(runId);
      releasePendingRun(runId);
      pumpSnapshotResyncs();
    };
    const applySnapshot = (snapshot: RunSnapshot) => {
      if (disposed) return;
      resolveSnapshotResync(snapshot.run_id);
      flushBufferedTokens(snapshot.run_id, false);
      const existingBefore = get().runs[snapshot.run_id];
      const previousSequence = existingBefore?.sequence ?? -1;
      if (snapshot.sequence < previousSequence) return;
      const existing = get().runs[snapshot.run_id];
      if (existing && !sameRunIdentity(existing, snapshot)) {
        return;
      }
      set((state) => {
        const current = state.runs[snapshot.run_id];
        if (current && !sameRunIdentity(current, snapshot)) {
          return state;
        }
        if (current && snapshot.sequence < current.sequence) {
          return state;
        }
        const isCurrentThread = snapshot.thread_id === state.activeThreadId;
        const assistant = [...snapshot.messages].reverse().find((message) => message.role === "assistant");
        const existingMessage = state.messages.find((message) => message.id === snapshot.run_id);
        const projectedMessages = isCurrentThread && assistant
          ? existingMessage
            ? state.messages.map((message) =>
                message.id === snapshot.run_id
                  ? { ...message, content: assistant.content, role: "assistant" as const }
                  : message,
              )
            : [
                ...state.messages,
                {
                  id: snapshot.run_id,
                  role: "assistant" as const,
                  content: assistant.content,
                  // Snapshot messages are backend-authored and carry no
                  // timestamp; stamping one locally would diverge from the
                  // same message replayed through the token projection.
                  timestamp: null,
                  threadId: snapshot.thread_id,
                },
              ]
          : state.messages;
        const messages = snapshot.state === "failed"
          ? appendRunFailureMessage(
              projectedMessages,
              snapshot.run_id,
              snapshot.request_id,
              snapshot.thread_id,
              state.activeThreadId,
              snapshot.error,
            )
          : projectedMessages;
        const terminal = isTerminalRunState(snapshot.state);
        const removed = isRemovedRunState(snapshot.state);
        const projectedSnapshot = projectRunSnapshot(snapshot);
        const nextRuns = { ...state.runs };
        if (removed) delete nextRuns[snapshot.run_id];
        else nextRuns[snapshot.run_id] = projectedSnapshot;
        const nextActiveRunId = isCurrentThread && !removed
          ? snapshot.run_id
          : state.activeRunId === snapshot.run_id
            ? null
            : state.activeRunId;
        return {
          runs: boundRunProjection(nextRuns, snapshot.run_id),
          pendingChatRequest: matchesPendingChat(state.pendingChatRequest, snapshot) ? null : state.pendingChatRequest,
          eccCycles: snapshot.ecc
            ? boundEccProjection(
                { ...state.eccCycles, [snapshot.ecc.cycle_id]: snapshot.ecc },
                snapshot.run_id,
              )
            : state.eccCycles,
          activeRunId: nextActiveRunId,
          streamingMessageId: terminal ? null : state.streamingMessageId,
          isLoading: isCurrentThread && !terminal && !requiresOperator(snapshot.state),
          messages,
        };
      });
    };
    const unlistenRuntime = await listen<RuntimeEvent>("runtime-event", ({ payload }) => {
      if (disposed) return;
      const runId = payload.run_id;
      if (!runId) return;
      if (payload.kind.type === "snapshot" && payload.kind.snapshot) {
        applySnapshot(payload.kind.snapshot);
        return;
      }
      const existing = get().runs[runId];
      const bufferedToken = pendingTokens.get(runId);
      const previous = Math.max(existing?.sequence ?? -1, bufferedToken?.latest.sequence ?? -1);
      const hasPrevious = existing !== undefined || bufferedToken !== undefined;
      if (hasPrevious && payload.sequence <= previous) return;
      if (existing && !sameRunIdentity(existing, payload)) {
        return;
      }
      if (bufferedToken && !sameRunIdentity(bufferedToken.latest, payload)) {
        return;
      }
      const sequenceGap = hasPrevious
        ? payload.sequence > previous + 1
        : payload.sequence > 1;
      if (sequenceGap) {
        requestSnapshotResync(runId);
      }
      if (payload.kind.type === "token") {
        const content = payload.thread_id === get().activeThreadId
          ? payload.kind.content ?? ""
          : "";
        if (bufferedToken) {
          bufferedToken.latest = payload;
          appendToken(bufferedToken, content);
        } else {
          if (!reservePendingRun(runId)) {
            requestSnapshotResync(runId);
            return;
          }
          const nextBufferedToken: BufferedToken = {
            latest: payload,
            visibleContent: "",
            visibleBytes: 0,
            needsResync: false,
          };
          pendingTokens.set(runId, nextBufferedToken);
          appendToken(nextBufferedToken, content);
        }
        scheduleTokenFlush();
        return;
      }
      flushBufferedTokens(runId);
      set((state) => {
        const previousRun = state.runs[runId];
        if (previousRun && !sameRunIdentity(previousRun, payload)) {
          return state;
        }
        if (previousRun && payload.sequence <= previousRun.sequence) {
          return state;
        }
        const ecc = payload.kind.type === "ecc_updated" && payload.kind.cycle
          ? payload.kind.cycle
          : previousRun?.ecc ?? null;
        const terminal = isTerminalRunState(payload.state);
        const removed = isRemovedRunState(payload.state);
        const waitingForOperator = requiresOperator(payload.state);
        const nextRun: RunSnapshot = {
          thread_id: payload.thread_id,
          request_id: payload.request_id,
          run_id: runId,
          trace_id: payload.trace_id,
          agent_id: payload.agent_id,
          snapshot_fingerprint: payload.snapshot_fingerprint,
          state: payload.state,
          sequence: payload.sequence,
          // Conversation history is owned by the thread/session projection;
          // never retain a full message copy in the bounded run index.
          messages: [],
          // See the token-flush projection: an operator wait without a durable
          // pending action stays without action details.
          pending_action: requiresOperator(payload.state) ? payload.kind.pending_action ?? null : null,
          error: payload.kind.error ?? previousRun?.error ?? null,
          recovery_required: payload.state === "recovery_required",
          ack_required: payload.state === "completed_pending_ack",
          ecc,
        };
        const isCurrentThread = nextRun.thread_id === state.activeThreadId;
        const token = payload.kind.type === "token" ? payload.kind.content ?? "" : "";
        const completedMessage = payload.kind.type === "completed" && payload.kind.message
          ? {
              id: runId,
              role: "assistant" as const,
              content: payload.kind.message.content,
              // Backend-authored completion content carries no wall-clock
              // stamp; a local one would be fabricated.
              timestamp: null,
              threadId: nextRun.thread_id,
            }
          : null;
        const existing = state.messages.find((message) => message.id === runId);
        const projectedMessages = isCurrentThread && completedMessage
          ? existing
            ? state.messages.map((message) => message.id === runId ? completedMessage : message)
            : [...state.messages, completedMessage]
          : isCurrentThread && token
            ? existing
              ? state.messages.map((message) => message.id === runId ? { ...message, content: message.content + token } : message)
              : [...state.messages, { id: runId, role: "assistant" as const, content: token, timestamp: null, threadId: nextRun.thread_id }]
            : state.messages;
        const messages = payload.state === "failed"
          ? appendRunFailureMessage(
              projectedMessages,
              runId,
              nextRun.request_id,
              nextRun.thread_id,
              state.activeThreadId,
              nextRun.error,
            )
          : projectedMessages;
        const nextRuns = { ...state.runs };
        if (removed) delete nextRuns[runId];
        else nextRuns[runId] = nextRun;
        const nextActiveRunId = isCurrentThread && !removed
          ? runId
          : state.activeRunId === runId
            ? null
            : state.activeRunId;
        return {
          runs: boundRunProjection(nextRuns, runId),
          pendingChatRequest: matchesPendingChat(state.pendingChatRequest, payload) ? null : state.pendingChatRequest,
          eccCycles: ecc
            ? boundEccProjection({ ...state.eccCycles, [ecc.cycle_id]: ecc }, runId)
            : state.eccCycles,
          activeRunId: nextActiveRunId,
          streamingMessageId: terminal ? null : runId,
          isLoading: isCurrentThread ? !terminal && !waitingForOperator : state.isLoading,
          messages,
        };
      });
    });
    if (initializationGeneration !== runtimeEventsInitializationGeneration) {
      disposed = true;
      cancelScheduledTokenFlush();
      pendingTokens.clear();
      pendingSnapshotResyncs.clear();
      pendingRunIds.clear();
      void unlistenRuntime();
      return () => {};
    }
    const cleanup = () => {
      if (disposed) return;
      disposed = true;
      cancelScheduledTokenFlush();
      pendingTokens.clear();
      pendingSnapshotResyncs.clear();
      pendingRunIds.clear();
      if (activeRuntimeEventsCleanup === cleanup) {
        activeRuntimeEventsCleanup = null;
      }
      void unlistenRuntime();
    };
    activeRuntimeEventsCleanup = cleanup;
    return cleanup;
  },

  cancelRun: async (runId) => {
    if (!isTauriRuntimeAvailable()) throw new Error(translateText("run.previewUnavailable"));
    const requestId = get().runs[runId]?.request_id;
    if (!requestId) throw new Error(translateText("run.durableIdentityUnavailable"));
    await invoke("cancel_run", { runId, requestId, reason: "cancelled by user" });
  },

  resumeRun: async (runId, approved) => {
    if (!isTauriRuntimeAvailable()) throw new Error(translateText("run.previewUnavailable"));
    const requestId = get().runs[runId]?.request_id;
    if (!requestId) throw new Error(translateText("run.durableIdentityUnavailable"));
    await invoke("resume_run", { runId, requestId, approved });
  },

  acknowledgeRun: async (runId) => {
    if (!isTauriRuntimeAvailable()) throw new Error(translateText("run.previewUnavailable"));
    const requestId = get().runs[runId]?.request_id;
    if (!requestId) throw new Error(translateText("run.durableIdentityUnavailable"));
    await invoke("acknowledge_run", { runId, requestId });
    set((state) => {
      if (!state.runs[runId]) return state;
      const runs = { ...state.runs };
      delete runs[runId];
      return {
        runs,
        activeRunId: state.activeRunId === runId ? null : state.activeRunId,
        streamingMessageId: state.streamingMessageId === runId ? null : state.streamingMessageId,
      };
    });
  },

  loadRuntimeLifecycle: async () => {
    const requestGeneration = ++runtimeLifecycleRequestGeneration;
    if (!isTauriRuntimeAvailable()) {
      set({ runtimeLifecycleStatus: "unavailable", runtimeLifecycleError: null });
      return;
    }
    set({ runtimeLifecycleStatus: "loading", runtimeLifecycleError: null });
    try {
      const lifecycle = await invoke<{
        active_runs: RunSnapshot[];
        ack_pending_runs?: RunSnapshot[];
      }>("get_runtime_lifecycle");
      set((state) => {
        if (requestGeneration !== runtimeLifecycleRequestGeneration) return state;
        const runs = { ...state.runs };
        const eccCycles = { ...state.eccCycles };
        let acceptedRunWithEcc = false;
        const ackPendingRuns = lifecycle.ack_pending_runs;
        const ackPendingRunIds = new Set((ackPendingRuns ?? []).map((run) => run.run_id));
        const lifecycleRuns = [
          ...lifecycle.active_runs,
          ...(ackPendingRuns ?? []),
        ];
        const activeRuns = lifecycleRuns.filter((run) => !isRemovedRunState(run.state));
        for (const run of activeRuns) {
          const current = runs[run.run_id];
          if (current && (!sameRunIdentity(current, run) || run.sequence < current.sequence)) {
            continue;
          }
          runs[run.run_id] = projectRunSnapshot(run);
          if (run.ecc) {
            eccCycles[run.ecc.cycle_id] = run.ecc;
            acceptedRunWithEcc = true;
          }
        }
        // The durable lifecycle response contains active work plus the
        // acknowledgement projection. Remove only terminal entries that are
        // not awaiting ACK; event projections omitted by a concurrent
        // response remain until their terminal event arrives.
        for (const [runId, run] of Object.entries(runs)) {
          if (isRemovedRunState(run.state)
            || (Array.isArray(ackPendingRuns)
              && run.state === "completed_pending_ack"
              && !ackPendingRunIds.has(runId))) {
            delete runs[runId];
          }
        }
        const boundedRuns = boundRunProjection(runs, state.activeRunId ?? undefined);
        const activeRunId = state.activeRunId && boundedRuns[state.activeRunId]
          ? state.activeRunId
          : null;
        const streamingMessageId = state.streamingMessageId && boundedRuns[state.streamingMessageId]
          ? state.streamingMessageId
          : null;
        return {
          runs: boundedRuns,
          eccCycles: boundEccProjection(eccCycles, activeRunId ?? undefined),
          activeRunId,
          streamingMessageId,
          runtimeLifecycleStatus: activeRuns.length === 0 ? "empty" : "ready",
          eccStatus: acceptedRunWithEcc ? "ready" : state.eccStatus,
        };
      });
    } catch (error) {
      if (requestGeneration !== runtimeLifecycleRequestGeneration) return;
      const message = String(error);
      set({
        runtimeLifecycleStatus: message.toLowerCase().includes("unavailable") ? "unavailable" : "error",
        runtimeLifecycleError: message,
      });
      throw error;
    }
  },

  loadEccCycles: async () => {
    if (!isTauriRuntimeAvailable()) {
      set({ eccStatus: "unavailable", eccError: null });
      return;
    }
    set({ eccStatus: "loading", eccError: null });
    try {
      const cycles = await invoke<EccCycleProjection[]>("list_ecc_cycles");
      set((state) => {
        const runs = { ...state.runs };
        for (const cycle of cycles) {
          const run = runs[cycle.run_id];
          if (run) runs[cycle.run_id] = { ...run, ecc: cycle };
        }
        return {
          runs,
          eccCycles: boundEccProjection(
            Object.fromEntries(cycles.map((cycle) => [cycle.cycle_id, cycle])),
            state.activeRunId ?? undefined,
          ),
          eccStatus: cycles.length === 0 ? "empty" : "ready",
        };
      });
    } catch (error) {
      const message = String(error);
      set({
        eccStatus: message.toLowerCase().includes("unavailable") ? "unavailable" : "error",
        eccError: message,
      });
    }
  },

  loadEccCycle: async (runId) => {
    if (!isTauriRuntimeAvailable()) {
      set({ eccStatus: "unavailable", eccError: null });
      return null;
    }
    try {
      const cycle = await invoke<EccCycleProjection | null>("get_ecc_cycle", { runId });
      if (!cycle) return null;
      set((state) => ({
        eccCycles: boundEccProjection(
          { ...state.eccCycles, [cycle.cycle_id]: cycle },
          cycle.run_id,
        ),
        runs: cycle.run_id in state.runs
          ? boundRunProjection({ ...state.runs, [cycle.run_id]: { ...state.runs[cycle.run_id], ecc: cycle } }, cycle.run_id)
          : state.runs,
        eccStatus: "ready",
        eccError: null,
      }));
      return cycle;
    } catch (error) {
      set({ eccStatus: "error", eccError: String(error) });
      throw error;
    }
  },

  reviewEccCycle: async (cycleId, decision) => {
    if (!isTauriRuntimeAvailable()) {
      set({ eccStatus: "unavailable", eccError: null });
      return;
    }
    try {
      const cycle = await invoke<EccCycleProjection>("review_ecc_cycle", {
        cycleId,
        decision,
      });
      set((state) => ({
        eccCycles: boundEccProjection(
          { ...state.eccCycles, [cycle.cycle_id]: cycle },
          cycle.run_id,
        ),
        runs: cycle.run_id in state.runs
          ? boundRunProjection({ ...state.runs, [cycle.run_id]: { ...state.runs[cycle.run_id], ecc: cycle } }, cycle.run_id)
          : state.runs,
        eccStatus: "ready",
        eccError: null,
      }));
    } catch (error) {
      set({ eccError: String(error), eccStatus: "error" });
      throw error;
    }
  },

  /**
   * Record the operator's decision about an unobservable side effect.
   *
   * This is the only producer of an `operator_*` verdict, and it never runs
   * automatically. It is separate from `reviewEccCycle` on purpose:
   * adjudicating ground truth is not approving a lesson.
   */
  adjudicateEccCycle: async (cycleId, action, succeeded) => {
    if (!isTauriRuntimeAvailable()) {
      set({ eccStatus: "unavailable", eccError: null });
      return;
    }
    try {
      const cycle = await invoke<EccCycleProjection>("adjudicate_ecc_cycle", {
        cycleId,
        action,
        succeeded,
      });
      set((state) => ({
        eccCycles: boundEccProjection(
          { ...state.eccCycles, [cycle.cycle_id]: cycle },
          cycle.run_id,
        ),
        runs: cycle.run_id in state.runs
          ? boundRunProjection({ ...state.runs, [cycle.run_id]: { ...state.runs[cycle.run_id], ecc: cycle } }, cycle.run_id)
          : state.runs,
        eccStatus: "ready",
        eccError: null,
      }));
    } catch (error) {
      set({ eccError: String(error), eccStatus: "error" });
      throw error;
    }
  },

  loadProviderProjection: async () => {
    if (!isTauriRuntimeAvailable()) {
      set({ providerProjectionStatus: "unavailable", providerProjectionError: null });
      return;
    }
    set({ providerProjectionStatus: "loading", providerProjectionError: null });
    try {
      const projection = await invoke<ProviderProjection>("get_provider_projection");
      set({
        providerProjection: projection,
        providerProjectionStatus: "ready",
      });
    } catch (error) {
      const message = String(error);
      set({
        providerProjectionStatus: message.toLowerCase().includes("unavailable") ? "unavailable" : "error",
        providerProjectionError: message,
      });
    }
  },
}));
