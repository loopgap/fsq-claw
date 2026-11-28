/**
 * Claw GUI API Type Definitions
 * Mirrors the Rust API types for Tauri IPC
 */

export interface ChatMessage {
  id: string;
  role: "user" | "assistant" | "system";
  content: string;
  timestamp: string;
  tool_calls?: ToolCall[];
  usage?: UsageInfo;
  input_parts?: ContentPart[];
}

/**
 * Durable chat history as serialized by the Tauri commands.
 *
 * The runtime DTO intentionally uses Rust's snake_case field names.  The
 * store projects this wire shape into its camelCase presentation type at the
 * IPC boundary instead of making each component understand both contracts.
 */
export interface ChatHistoryMessage {
  id: string;
  role: "user" | "assistant" | "system" | "tool";
  content: string;
  timestamp: string | null;
  tool_calls?: unknown[] | null;
  usage?: UsageInfo | null;
  thread_id?: string | null;
}

export type ImageDetail = "auto" | "low" | "high";

export type ContentPart =
  | { type: "text"; text: string }
  | { type: "file_text"; name: string; media_type: string; text: string }
  | { type: "image_url"; url: string; detail?: ImageDetail | null }
  | { type: "image_base64"; media_type: string; data: string; detail?: ImageDetail | null };

/** Core error classification; adapters preserve these fields without parsing message text. */
export interface RuntimeErrorInfo {
  code: string;
  message: string;
  retryable: boolean;
  recovery_required: boolean;
  audit_reference?: string | null;
}

/** Read-only original input; editing it creates a new request identity. */
export interface RunInput {
  thread_id: string;
  request_id: string;
  run_id: string;
  user_message: string;
  input_parts: ContentPart[];
}

/** A failed native start may have reached its durable claim despite a lost reply. */
export interface RunAdmissionError extends RuntimeErrorInfo {
  /** This attempt admitted no new request; it does not settle an earlier uncertain attempt. */
  request_not_admitted: boolean;
}

export interface ToolCall {
  id: string;
  name: string;
  arguments: Record<string, unknown>;
}

export interface UsageInfo {
  prompt_tokens: number;
  completion_tokens: number;
  total_tokens: number;
}

export interface ChatRequest {
  model: string;
  messages: ChatMessage[];
  temperature?: number;
  top_p?: number;
  frequency_penalty?: number;
  presence_penalty?: number;
  stop_sequences?: string[];
  request_timeout_secs?: number;
  max_retries?: number;
  max_tokens?: number;
  tools?: ToolDefinition[];
  stream?: boolean;
  input_parts?: ContentPart[];
}

/**
 * Presentation-only robot assurance mode. The runtime remains the source of
 * truth; the GUI must never infer this mode from an absent diagnostics field.
 */
export type RobotAssuranceMode = "legacy" | "guarded";

export type RobotProtocolMode = "auto" | "v1" | "v2";

export type RobotOperatingState =
  | "disconnected"
  | "safe_stopped"
  | "ready"
  | "armed"
  | "executing"
  | "protective_stopped"
  | "emergency_stopped"
  | "recovery_required";

export interface RobotProtectiveStopSummary {
  occurred_at?: string | null;
  reason?: string | null;
  command_id?: string | null;
}

/** Device capabilities are optional while older runtimes are still in use. */
export interface RobotCapabilities {
  protocol_version?: string | number | null;
  device_id?: string | null;
  firmware_version?: string | null;
  session_id?: string | null;
  command_ack?: boolean | null;
  device_deduplication?: boolean | null;
  out_of_order_rejection?: boolean | null;
  protective_stop_ack?: boolean | null;
  safety_rated_emergency_stop?: boolean | null;
  telemetry_fields?: string[] | null;
}

/**
 * Read-only diagnostics returned by the runtime's robot projection. Every
 * field is optional to keep the GUI compatible with older Tauri payloads;
 * missing values are rendered as unavailable rather than guessed.
 */
export interface RobotDiagnostics {
  assurance_mode?: RobotAssuranceMode | null;
  protocol_mode?: RobotProtocolMode | null;
  connection_state?: "connected" | "disconnected" | "unavailable" | null;
  /** Compatibility alias for older diagnostics payloads. */
  connection?: "connected" | "disconnected" | "unavailable" | null;
  connected?: boolean | null;
  telemetry_fresh?: boolean | null;
  telemetry_age_ms?: number | null;
  operating_state?: RobotOperatingState | null;
  device_id?: string | null;
  firmware_version?: string | null;
  session_id?: string | null;
  device_session_id?: string | null;
  last_protective_stop?: RobotProtectiveStopSummary | null;
  last_protective_stop_reason?: string | null;
  unavailable_reason?: string | null;
  capabilities?: RobotCapabilities | null;
}

/** Optional details progressively exposed by a real pending action payload. */
export interface RobotActionDetails {
  device_id?: string | null;
  assurance_mode?: RobotAssuranceMode | null;
  action_summary?: string | null;
  speed_mm_s?: number | null;
  angular_speed_mdeg_s?: number | null;
  duration_ms?: number | null;
  estimated_stop_distance_mm?: number | null;
  safety_envelope?: {
    max_linear_mm_s?: number | null;
    max_angular_speed_mdeg_s?: number | null;
    max_duration_ms?: number | null;
    min_clearance_mm?: number | null;
  } | null;
  expires_at?: string | null;
  action_fingerprint?: string | null;
}

/** Mirrors claw_api::ActionSummary while allowing additive robot metadata. */
export interface ActionSummary extends RobotActionDetails {
  run_id: string;
  action_id: string;
  tool_name: string;
  reason: string;
  robot?: RobotActionDetails | null;
}

export interface ToolDefinition {
  name: string;
  description: string;
  parameters: Record<string, unknown>;
}

export interface PluginManifest {
  manifest_version: number;
  id: string;
  version: string;
  abi_version: number;
  binary_sha256: string | null;
  source: string | null;
  mode: "hosted" | "in_process";
  in_process_approval: {
    proposal_id: string;
    reviewer: string;
    approved_fingerprint: string;
    restart_epoch: number;
  } | null;
  runtime_min_version: string | null;
  resource_limits: {
    timeout_ms: number;
    max_output_bytes: number;
    max_memory_bytes: number;
  };
  tool_descriptors: HostedPluginToolDescriptor[];
  tool_names: string[];
  requested_capabilities: string[];
  requested_core_components: string[];
}

export interface HostedPluginToolDescriptor {
  name: string;
  description: string;
  parameters: unknown;
  category: string;
  requires_confirmation: boolean;
  required_capabilities: string[];
  risk: 'low' | 'medium' | 'high' | 'critical';
  semantics: {
    read_only: boolean;
    idempotent: boolean;
    destructive: boolean;
    external_side_effect: boolean;
    safety_action: boolean;
  };
}

export type ModelRole =
  | "primary"
  | "planner"
  | "executor"
  | "fast_auxiliary"
  | "summarizer"
  | "reviewer";

export interface ModelRoleProfile {
  role: ModelRole;
  provider: string;
  model: string;
  context_window: number;
  completion_reserve: number;
  supports_tools: boolean;
  supports_multimodal: boolean;
  timeout_ms: number;
  max_concurrency: number;
  max_calls_per_turn: number;
  fallback_role: ModelRole | null;
}

export interface RunBudget {
  max_provider_calls: number;
  max_tool_calls: number;
  max_tool_output_bytes: number;
  max_concurrent_tools: number;
  max_reflection_rounds: number;
  max_compactions: number;
  max_duration_ms: number;
}

/** One backend request assembly for a new lease, not an active run snapshot. */
export interface ContextBudgetProjection {
  context_window: number;
  output_reserve: number;
  headroom: number;
  system_tokens: number;
  tool_schema_tokens: number;
  input_parts_tokens: number;
  conversation_tokens: number;
  conversation_messages: number;
  protected_tokens: number;
  protected_messages: number;
  selected_tokens: number;
  selected_messages: number;
  request_upper_bound: number;
  outcome: "fits" | "fixed_input_exceeds_window" | "protected_context_exceeds_window" | "request_exceeds_window";
  /** Null when fixed request costs exceed the window. Never computed by the UI. */
  input_budget_tokens: number | null;
}

/** Actual manual compression result; older backends may omit the budget. */
export interface ContextCompressionResult {
  before: number;
  after: number;
  entries_removed: number;
  method: string;
  effective_method?: string;
  ratio: number;
  budget?: ContextBudgetProjection | null;
}

/** Persisted-session estimates returned by get_context; not a live run budget. */
export interface ContextProjection {
  total_tokens: number;
  max_tokens: number;
  message_tokens: number;
  tool_tokens: number;
  system_tokens: number;
  compression_history: {
    timestamp: string;
    before_tokens: number;
    after_tokens: number;
    method: string;
    entries_removed: number;
  }[] | null;
  memory_layers: {
    short_term_count: number;
    long_term_count: number;
    episodic_count: number | null;
    semantic_vectors: number | null;
  };
  auto_compress: boolean | null;
  compression_threshold: number | null;
  /** Absent on older backends; session estimates remain usable. */
  budget?: ContextBudgetProjection | null;
}

export interface ContextItem {
  origin:
    | "runtime_contract"
    | "user_request"
    | "assistant"
    | "tool"
    | "retrieved_memory"
    | "verified_summary"
    | "workspace_map"
    | "candidate";
  trust: "untrusted_retrieved" | "candidate" | "external" | "verified" | "host_trusted";
  priority: number;
  token_cost: number;
  run_id: string;
  source_fingerprint: string;
  atomic_group?: string;
  selection_reason?: string;
}

export interface WorkspaceMapEntry {
  path: string;
  symbol: string;
  signature: string;
  references: string[];
  token_cost: number;
}

export interface WorkspaceMapSelection {
  entry: WorkspaceMapEntry;
  context: ContextItem;
}

/** Agent-local visibility only; host policy and durable execution remain immutable. */
export interface AgentToolProfile {
  id: string;
  enabled_tools: string[] | null;
  disabled_tools: string[];
  plugins: Record<string, PluginManifest>;
}

export interface ProviderInfo {
  name: string;
  available: boolean;
  models: string[];
}

export interface MemorySearchResult {
  id: string;
  content: string;
  score: number;
  timestamp: string;
  metadata: Record<string, unknown>;
}

export interface ToolExecutionResult {
  success: boolean;
  output: string;
  duration_ms: number;
}

export interface DiagnosticsReport {
  status: "healthy" | "warning";
  provider_available: boolean | null;
  memory_available: boolean;
  uptime_seconds: number;
  snapshot_generation?: number;
  snapshot_fingerprint?: string;
  captured_at?: string;
  metrics: Omit<PerformanceMetrics, "uptime_seconds"> | null;
  log_status?: {
    directory: string; retention_days: number; cleanup_interval_hours: number; queue_capacity: number;
    dropped_records: number; last_cleanup?: string | null; last_error?: string | null;
  };
  recovery?: {
    checkpoint: { available_manifests: number; latest_verified: boolean; latest_created_at?: string | null };
    memory: { available_manifests: number; latest_verified: boolean; latest_created_at?: string | null };
  } | null;
  issues: string[];
}

export interface PerformanceMetrics {
  total_requests: number;
  total_tokens: number;
  avg_latency_ms: number;
  error_count: number;
  uptime_seconds: number;
}

export type PanelId = "chat" | "tools" | "debug" | "memory" | "settings";
