import { describe, it, expect, vi, beforeEach } from "vitest";

// Mock Tauri API
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(),
}));

import {
  boundEccProjection,
  boundRunProjection,
  isRemovedRunState,
  isTerminalRunState,
  isWorktreeState,
  requiresOperatorRunState,
  MAX_PROJECTED_ECC_CYCLES,
  MAX_PENDING_RUNTIME_RUNS,
  MAX_SNAPSHOT_RESYNC_IN_FLIGHT,
  MAX_TOKEN_ACCUMULATOR_BYTES,
  MAX_PROJECTED_RUNS,
  TOKEN_FLUSH_THRESHOLD_BYTES,
  useAppStore,
  type ChatMessage,
  type ContextState,
  type EccCycleProjection,
  type RunSnapshot,
  type TaskInfo,
  type Thread,
  type WorktreeState,
} from "@/store/appStore";
import type { ChatHistoryMessage, ContextProjection, RunInput } from "@/types/api";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type RuntimeEvent = {
  payload: {
    thread_id: string;
    request_id: string;
    trace_id: string;
    run_id: string;
    /** Nullable per the runtime event contract. */
    agent_id: string | null;
    sequence: number;
    snapshot_fingerprint: string;
    state: string;
    kind: {
      type: string;
      content?: string;
      message?: { role: string; content: string };
      snapshot?: any;
      action_id?: string;
      tool_name?: string;
      reason?: string;
      pending_action?: { run_id?: string; action_id: string; tool_name: string; reason: string } | null;
      error?: {
        code: string;
        message: string;
        retryable: boolean;
        recovery_required: boolean;
      };
      cycle?: any;
    };
  };
};

const runtimeEventHandlers = new Map<string, (event: RuntimeEvent) => void>();

/**
 * Explicit context fixture. The store no longer ships a fabricated default, so
 * every test that needs a context projection must state the facts it renders.
 */
function contextState(overrides: Partial<ContextState> = {}): ContextState {
  return {
    totalTokens: 0,
    maxTokens: 1000,
    messageTokens: 0,
    toolTokens: 0,
    systemTokens: 0,
    compressionHistory: [],
    memoryLayers: { shortTermCount: 0, longTermCount: 0, episodicCount: null, semanticVectors: null },
    // Matches `get_context`: the runtime exposes no compression policy.
    autoCompress: null,
    compressionThreshold: null,
    budget: null,
    ...overrides,
  };
}

function contextProjection(state = contextState()): ContextProjection {
  return {
    total_tokens: state.totalTokens,
    max_tokens: state.maxTokens,
    message_tokens: state.messageTokens,
    tool_tokens: state.toolTokens,
    system_tokens: state.systemTokens,
    compression_history: state.compressionHistory?.map((event) => ({
      timestamp: event.timestamp,
      before_tokens: event.beforeTokens,
      after_tokens: event.afterTokens,
      method: event.method,
      entries_removed: event.entriesRemoved,
    })) ?? null,
    memory_layers: {
      short_term_count: state.memoryLayers.shortTermCount,
      long_term_count: state.memoryLayers.longTermCount,
      episodic_count: state.memoryLayers.episodicCount,
      semantic_vectors: state.memoryLayers.semanticVectors,
    },
    auto_compress: state.autoCompress,
    compression_threshold: state.compressionThreshold,
  };
}

function deferred<T>() {
  let resolve!: (value: T | PromiseLike<T>) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((resolvePromise, rejectPromise) => {
    resolve = resolvePromise;
    reject = rejectPromise;
  });
  return { promise, resolve, reject };
}

function contextBudget() {
  return {
    context_window: 4096, output_reserve: 512, headroom: 256,
    system_tokens: 64, tool_schema_tokens: 128, input_parts_tokens: 0,
    conversation_tokens: 420, conversation_messages: 3,
    protected_tokens: 100, protected_messages: 1,
    selected_tokens: 200, selected_messages: 2,
    request_upper_bound: 1160, outcome: "fits" as const, input_budget_tokens: 3136,
  };
}

function compressionResult() {
  return { before: 420, after: 200, entries_removed: 1, method: "budget-fit",
    effective_method: "budget-fit", ratio: 200 / 420, budget: contextBudget() };
}

function runtimeSnapshot(sequence: number, overrides: Partial<RunSnapshot> = {}): RunSnapshot {
  return {
    thread_id: "thread-1",
    request_id: "request-1",
    run_id: "run-1",
    trace_id: "trace-1",
    agent_id: "default-agent",
    snapshot_fingerprint: "fp-1",
    state: "running",
    sequence,
    messages: [],
    pending_action: null,
    error: null,
    recovery_required: false,
    ack_required: false,
    ecc: null,
    ...overrides,
  };
}

function eccCycle(index: number, overrides: Partial<EccCycleProjection> = {}): EccCycleProjection {
  return {
    cycle_id: `cycle-${index}`,
    run_id: `run-${index}`,
    request_id: `request-${index}`,
    snapshot_fingerprint: `fp-${index}`,
    stage: "closed",
    score: 0,
    signals: [],
    corrections: [],
    candidate_reference: null,
    audit_reference: null,
    review_status: "not_required",
    observed_at: new Date(index).toISOString(),
    corrected_at: null,
    verified_at: null,
    closed_at: new Date(index).toISOString(),
    updated_at: new Date(index).toISOString(),
    verdict: null,
    verdict_source: null,
    verdict_provenance: null,
    ...overrides,
  };
}

function governanceProposalFixture(overrides: Record<string, unknown> = {}) {
  return {
    proposal_id: "gov:model-1",
    domain: "model",
    target: "config.agent.model",
    summary: "model change",
    before_fingerprint: "sha256:before",
    after_fingerprint: "sha256:after",
    requested_by: "desktop-model-selector",
    status: "proposed",
    reviewer_id: null,
    audit_reference: null,
    created_at: "now",
    decided_at: null,
    applied_at: null,
    ...overrides,
  };
}

describe("AppStore", () => {
  beforeEach(() => {
    vi.useRealTimers();
    vi.mocked(invoke).mockReset();
    Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
    useAppStore.setState({
      messages: [],
      pendingChatRequest: null,
      isLoading: false,
      activePanel: "chat",
      isDarkMode: true,
      sidebarCollapsed: false,
      activeThreadId: "thread-1",
      runs: {},
      activeRunId: null,
      streamingMessageId: null,
      mobileNavOpen: false,
      contextCompressionResult: null,
    });
    runtimeEventHandlers.clear();
    vi.mocked(listen).mockReset();
  });

  it("should have correct initial state", () => {
    const state = useAppStore.getState();
    expect(state.activePanel).toBe("chat");
    expect(state.isDarkMode).toBe(true);
    expect(state.messages).toEqual([]);
    expect(state.isLoading).toBe(false);
  });

  it("never treats a cancelling run as terminal or removed", () => {
    // `cancelling` is a progress state, not an outcome. RuntimeFacade::cancel
    // publishes `kind = Cancelled` with `state = Cancelling` first
    // (crates/claw-runtime/src/facade.rs:1810-1815); the durable
    // `state = Cancelled` is only written after the in-flight graph command or
    // agent worker returns (facade.rs:1823-1829). Adding `cancelling` to these
    // sets would silently drop a still-running run from the projection.
    expect(isTerminalRunState("cancelling")).toBe(false);
    expect(isRemovedRunState("cancelling")).toBe(false);
    expect(requiresOperatorRunState("cancelling")).toBe(false);

    // The terminal and removed sets must mirror
    // claw_api::RunLifecycleState::is_terminal() exactly.
    expect(isTerminalRunState("cancelled")).toBe(true);
    expect(isTerminalRunState("completed")).toBe(true);
    expect(isTerminalRunState("completed_pending_ack")).toBe(true);
    expect(isTerminalRunState("failed")).toBe(true);
    for (const state of ["accepted", "running", "waiting_confirmation", "recovery_required"] as const) {
      expect(isTerminalRunState(state)).toBe(false);
      expect(isRemovedRunState(state)).toBe(false);
    }
    // An ACK receipt stays in the projection until acknowledged.
    expect(isTerminalRunState("completed_pending_ack")).toBe(true);
    expect(isRemovedRunState("completed_pending_ack")).toBe(false);
  });

  it("keeps a cancelling run in the projection until the durable cancelled state arrives", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });

    const stop = await useAppStore.getState().initializeRuntimeEvents();
    const runtimeHandler = runtimeEventHandlers.get("runtime-event");
    const base = {
      thread_id: "thread-1",
      request_id: "request-1",
      trace_id: "trace-1",
      run_id: "run-1",
      agent_id: "agent-1",
      snapshot_fingerprint: "fp-1",
    };

    runtimeHandler?.({
      payload: { ...base, sequence: 1, state: "running", kind: { type: "accepted" } },
    });
    // First cancellation event: kind says Cancelled, state is still Cancelling.
    runtimeHandler?.({
      payload: {
        ...base,
        sequence: 2,
        state: "cancelling",
        kind: { type: "cancelled", reason: "cancellation requested: user" },
      },
    });

    let state = useAppStore.getState();
    // The run is still tracked and still streaming: the agent task is in flight.
    expect(state.runs["run-1"]).toEqual(expect.objectContaining({ state: "cancelling" }));
    expect(state.activeRunId).toBe("run-1");
    expect(state.streamingMessageId).toBe("run-1");
    expect(state.isLoading).toBe(true);

    // The durable terminal state arrives only after the worker returns.
    runtimeHandler?.({
      payload: {
        ...base,
        sequence: 3,
        state: "cancelled",
        kind: { type: "cancelled", reason: "user" },
      },
    });

    state = useAppStore.getState();
    // Terminal and removed: the projection entry is dropped.
    expect(state.runs["run-1"]).toBeUndefined();
    expect(state.activeRunId).toBeNull();
    expect(state.streamingMessageId).toBeNull();
    expect(state.isLoading).toBe(false);
    stop();
  });

  it("keeps the GUI run projection bounded and retains the newest incoming run", () => {
    const runs = Object.fromEntries(
      Array.from({ length: MAX_PROJECTED_RUNS + 32 }, (_, index) => {
        const runId = `run-${index}`;
        return [runId, runtimeSnapshot(1, { run_id: runId, trace_id: `trace-${index}` })];
      }),
    );

    const bounded = boundRunProjection(runs, `run-${MAX_PROJECTED_RUNS + 31}`);

    expect(Object.keys(bounded)).toHaveLength(MAX_PROJECTED_RUNS);
    expect(bounded[`run-${MAX_PROJECTED_RUNS + 31}`]).toBeDefined();
  });

  it("keeps the ECC projection bounded while retaining operator and current-run cycles", () => {
    const cycles = Object.fromEntries(
      Array.from({ length: MAX_PROJECTED_ECC_CYCLES + 64 }, (_, index) => {
        const cycle = eccCycle(index);
        return [cycle.cycle_id, cycle];
      }),
    );
    const pending = eccCycle(MAX_PROJECTED_ECC_CYCLES + 64, {
      cycle_id: "pending-cycle",
      run_id: "pending-run",
      review_status: "pending",
      updated_at: new Date(0).toISOString(),
    });
    const current = eccCycle(MAX_PROJECTED_ECC_CYCLES + 65, {
      cycle_id: "current-cycle",
      run_id: "current-run",
      updated_at: new Date(1).toISOString(),
    });
    cycles[pending.cycle_id] = pending;
    cycles[current.cycle_id] = current;

    const bounded = boundEccProjection(cycles, "current-run");

    expect(Object.keys(bounded)).toHaveLength(MAX_PROJECTED_ECC_CYCLES);
    expect(bounded[pending.cycle_id]).toBeDefined();
    expect(bounded[current.cycle_id]).toBeDefined();
  });

  it("coalesces concurrent workspace projection loads", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const projection = deferred<{ activeRoot: string; managedRoots: string[] }>();
    vi.mocked(invoke).mockReturnValue(projection.promise);

    const firstLoad = useAppStore.getState().loadWorkspaces();
    const secondLoad = useAppStore.getState().loadWorkspaces();

    expect(invoke).toHaveBeenCalledOnce();
    expect(invoke).toHaveBeenCalledWith("get_workspace_projection");
    projection.resolve({ activeRoot: "C:/one", managedRoots: ["C:/one"] });
    await Promise.all([firstLoad, secondLoad]);

    expect(useAppStore.getState()).toMatchObject({
      workspace: { activeRoot: "C:/one", managedRoots: ["C:/one"] },
      workspaceStatus: "ready",
      workspaceError: null,
    });
  });

  it("does not let a stale workspace load overwrite a newer mutation", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const staleLoad = deferred<{ activeRoot: string; managedRoots: string[] }>();
    const addResult = deferred<{ activeRoot: string; managedRoots: string[] }>();
    vi.mocked(invoke).mockImplementation((command: string) => {
      if (command === "get_workspace_projection") return staleLoad.promise;
      if (command === "add_workspace") return addResult.promise;
      throw new Error(`Unexpected command: ${command}`);
    });

    const loading = useAppStore.getState().loadWorkspaces();
    const adding = useAppStore.getState().addWorkspace("C:/two");
    addResult.resolve({ activeRoot: "C:/one", managedRoots: ["C:/one", "C:/two"] });
    await expect(adding).resolves.toBe(true);

    staleLoad.resolve({ activeRoot: "C:/old", managedRoots: ["C:/old"] });
    await loading;

    expect(useAppStore.getState()).toMatchObject({
      workspace: { activeRoot: "C:/one", managedRoots: ["C:/one", "C:/two"] },
      workspaceStatus: "ready",
      workspaceError: null,
    });
  });

  it("serializes workspace mutations and lets refresh callers share the result", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const addResult = deferred<{ activeRoot: string; managedRoots: string[] }>();
    vi.mocked(invoke).mockReturnValue(addResult.promise);

    const adding = useAppStore.getState().addWorkspace("C:/two");
    const rejectedRemoval = useAppStore.getState().removeWorkspace("C:/one");
    const refreshDuringMutation = useAppStore.getState().loadWorkspaces();

    await expect(rejectedRemoval).resolves.toBe(false);
    expect(invoke).toHaveBeenCalledOnce();
    expect(invoke).toHaveBeenCalledWith("add_workspace", { root: "C:/two" });

    addResult.resolve({ activeRoot: "C:/one", managedRoots: ["C:/one", "C:/two"] });
    await expect(adding).resolves.toBe(true);
    await refreshDuringMutation;

    expect(invoke).toHaveBeenCalledOnce();
    expect(useAppStore.getState()).toMatchObject({
      workspace: { activeRoot: "C:/one", managedRoots: ["C:/one", "C:/two"] },
      workspaceStatus: "ready",
      workspaceError: null,
    });
  });

  it("propagates agent mutation failures to the presentation caller", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(invoke)
      .mockRejectedValueOnce(new Error("create unavailable"))
      .mockRejectedValueOnce(new Error("delete unavailable"));

    await expect(useAppStore.getState().createAgent("Reviewer")).rejects.toThrow("create unavailable");
    await expect(useAppStore.getState().deleteAgent("agent-1")).rejects.toThrow("delete unavailable");
  });

  it("reports agent status updates as unavailable in browser preview instead of rejecting unhandled", async () => {
    Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
    vi.mocked(invoke).mockClear();

    await expect(useAppStore.getState().updateAgentStatus("agent-1", "paused")).resolves.toBeUndefined();

    expect(vi.mocked(invoke)).not.toHaveBeenCalled();
    expect(useAppStore.getState().agentsStatus).toBe("unavailable");
  });

  it("applies GUI presentation values from a successful config snapshot", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const previousFontSize = document.documentElement.style.fontSize;
    const previousSidebarWidth = document.documentElement.style.getPropertyValue("--sidebar-width");
    vi.mocked(invoke).mockResolvedValue({
      theme: "dark",
      model: "test-model",
      font_size: 18,
      sidebar_width: 320,
    });

    try {
      await useAppStore.getState().loadConfig();

      expect(document.documentElement.style.fontSize).toBe("18px");
      expect(document.documentElement.style.getPropertyValue("--sidebar-width")).toBe("320px");
      expect(useAppStore.getState().isDarkMode).toBe(true);
    } finally {
      document.documentElement.style.fontSize = previousFontSize;
      if (previousSidebarWidth) {
        document.documentElement.style.setProperty("--sidebar-width", previousSidebarWidth);
      } else {
        document.documentElement.style.removeProperty("--sidebar-width");
      }
    }
  });

  it("preserves the last GUI presentation when config fields are invalid", async () => {
    const previousFontSize = document.documentElement.style.fontSize;
    const previousSidebarWidth = document.documentElement.style.getPropertyValue("--sidebar-width");
    document.documentElement.style.fontSize = "16px";
    document.documentElement.style.setProperty("--sidebar-width", "280px");
    vi.mocked(invoke).mockResolvedValue({
      theme: "dark",
      model: "test-model",
      font_size: "not-a-number",
      sidebar_width: 320,
    });

    try {
      await useAppStore.getState().loadConfig();

      expect(document.documentElement.style.fontSize).toBe("16px");
      expect(document.documentElement.style.getPropertyValue("--sidebar-width")).toBe("280px");
    } finally {
      document.documentElement.style.fontSize = previousFontSize;
      if (previousSidebarWidth) {
        document.documentElement.style.setProperty("--sidebar-width", previousSidebarWidth);
      } else {
        document.documentElement.style.removeProperty("--sidebar-width");
      }
    }
  });

  it("marks browser-only projections unavailable without invoking Tauri", async () => {
    await Promise.all([
      useAppStore.getState().loadAgents(),
      useAppStore.getState().loadTools(),
      useAppStore.getState().loadContext(),
      useAppStore.getState().loadWorktree(),
      useAppStore.getState().loadTasks(),
      useAppStore.getState().loadSystemHealth(),
    ]);

    const state = useAppStore.getState();
    expect(state.agentsStatus).toBe("unavailable");
    expect(state.toolsStatus).toBe("unavailable");
    expect(state.contextStatus).toBe("unavailable");
    expect(state.worktreeStatus).toBe("unavailable");
    expect(state.tasksStatus).toBe("unavailable");
    expect(state.systemHealthStatus).toBe("unavailable");
    expect(invoke).not.toHaveBeenCalled();
  });

  it("rejects malformed worktree projections without discarding the last valid snapshot", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const previous: WorktreeState = {
      rootPath: "C:/previous",
      currentBranch: "main",
      files: [],
      gitStatus: { branch: "main", modified: 0, staged: 0, untracked: 0, ahead: 0, behind: 0, isClean: true },
      recentBranches: [],
    };
    useAppStore.setState({ worktree: previous, worktreeStatus: "ready", worktreeError: null });
    vi.mocked(invoke).mockResolvedValue({
      root_path: "C:/broken",
      current_branch: "main",
      files: [],
      git_status: { branch: "main" },
      recent_branches: [],
    });

    await useAppStore.getState().loadWorktree();

    expect(useAppStore.getState().worktree).toEqual(previous);
    expect(useAppStore.getState().worktreeStatus).toBe("error");
    expect(useAppStore.getState().worktreeError).toContain("desktop contract");
  });

  it("accepts the camelCase worktree projection contract", () => {
    expect(isWorktreeState({
      rootPath: "C:/workspace",
      currentBranch: "main",
      files: [],
      gitStatus: { branch: "main", modified: 0, staged: 0, untracked: 0, ahead: 0, behind: 0, isClean: true },
      recentBranches: [],
    })).toBe(true);
  });

  it("keeps the newest worktree scan when responses arrive out of order", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const first = deferred<WorktreeState>();
    const second = deferred<WorktreeState>();
    vi.mocked(invoke)
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(second.promise);
    const firstLoad = useAppStore.getState().loadWorktree("C:/first");
    const secondLoad = useAppStore.getState().loadWorktree("C:/second");
    const makeProjection = (rootPath: string): WorktreeState => ({
      rootPath,
      currentBranch: "main",
      files: [],
      gitStatus: { branch: "main", modified: 0, staged: 0, untracked: 0, ahead: 0, behind: 0, isClean: true },
      recentBranches: [],
    });

    second.resolve(makeProjection("C:/second"));
    await secondLoad;
    first.resolve(makeProjection("C:/first"));
    await firstLoad;

    expect(useAppStore.getState().worktree?.rootPath).toBe("C:/second");
    expect(useAppStore.getState().worktreeStatus).toBe("ready");
  });

  it("should toggle dark mode", () => {
    useAppStore.getState().toggleDarkMode();
    expect(useAppStore.getState().isDarkMode).toBe(false);
    useAppStore.getState().toggleDarkMode();
    expect(useAppStore.getState().isDarkMode).toBe(true);
  });

  it("should set dark mode explicitly", () => {
    useAppStore.getState().setDarkMode(false);
    expect(useAppStore.getState().isDarkMode).toBe(false);
    useAppStore.getState().setDarkMode(true);
    expect(useAppStore.getState().isDarkMode).toBe(true);
  });

  it("should toggle sidebar", () => {
    expect(useAppStore.getState().sidebarCollapsed).toBe(false);
    useAppStore.getState().toggleSidebar();
    expect(useAppStore.getState().sidebarCollapsed).toBe(true);
  });

  it("should change active panel", () => {
    useAppStore.getState().setActivePanel("tools");
    expect(useAppStore.getState().activePanel).toBe("tools");
    useAppStore.getState().setActivePanel("debug");
    expect(useAppStore.getState().activePanel).toBe("debug");
  });

  it("should clear chat messages", async () => {
    useAppStore.setState({
      messages: [
        {
          id: "1",
          role: "user",
          content: "test",
          timestamp: new Date().toISOString(),
        },
      ],
    });
    vi.mocked(invoke).mockResolvedValue(undefined);

    const cleared = await useAppStore.getState().clearChat();

    expect(cleared).toBe(true);
    expect(useAppStore.getState().messages).toHaveLength(0);
  });

  it("preserves chat and reports failure when clearing fails", async () => {
    useAppStore.setState({
      messages: [
        {
          id: "1",
          role: "user",
          content: "keep",
          timestamp: new Date().toISOString(),
        },
      ],
    });
    vi.mocked(invoke).mockRejectedValue(new Error("database busy"));

    const cleared = await useAppStore.getState().clearChat();

    expect(cleared).toBe(false);
    expect(useAppStore.getState().messages).toHaveLength(1);
  });

  it("ignores stale history after switching to a newer thread", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const historyA = deferred<ChatHistoryMessage[]>();
    const historyB = deferred<ChatHistoryMessage[]>();
    const message = (threadId: string, content: string): ChatMessage => ({
      id: `${threadId}-message`,
      role: "assistant",
      content,
      timestamp: "now",
      threadId,
    });
    vi.mocked(invoke).mockImplementation((command, args) => {
      if (command === "get_history") {
        const threadId = (args as { threadId: string }).threadId;
        return threadId === "thread-a" ? historyA.promise : historyB.promise;
      }
      if (command === "get_latest_run_snapshot") return Promise.resolve(null);
      if (command === "get_context") return Promise.resolve(contextProjection());
      throw new Error(`unexpected command: ${command}`);
    });

    const loadA = useAppStore.getState().setActiveThread("thread-a");
    const loadB = useAppStore.getState().setActiveThread("thread-b");

    historyB.resolve([{
      id: "thread-b-message",
      role: "assistant",
      content: "current",
      timestamp: "now",
      thread_id: "thread-b",
    }]);
    await loadB;
    historyA.resolve([{
      id: "thread-a-message",
      role: "assistant",
      content: "stale",
      timestamp: "now",
      thread_id: "thread-a",
    }]);
    await loadA;

    expect(useAppStore.getState().activeThreadId).toBe("thread-b");
    expect(useAppStore.getState().messages).toEqual([message("thread-b", "current")]);
    expect(useAppStore.getState().isLoading).toBe(false);
  });

  it("clears the previous thread projection while the new history is pending", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const historyB = deferred<ChatHistoryMessage[]>();
    const contextB = deferred<ContextState>();
    const previousMessage: ChatMessage = {
      id: "thread-a-message",
      role: "assistant",
      content: "previous thread",
      timestamp: "now",
      threadId: "thread-a",
    };
    const previousContext: ContextState = contextState({ messageTokens: 11 });
    useAppStore.setState({
      activeThreadId: "thread-a",
      messages: [previousMessage],
      context: previousContext,
      contextStatus: "ready",
      contextError: null,
    });
    vi.mocked(invoke).mockImplementation((command, args) => {
      if (command === "get_history") return historyB.promise;
      if (command === "get_latest_run_snapshot") return Promise.resolve(null);
      if (command === "get_context") return contextB.promise.then(contextProjection);
      throw new Error(`unexpected command: ${command} ${(args as { threadId?: string } | undefined)?.threadId ?? ""}`);
    });

    const loadingB = useAppStore.getState().setActiveThread("thread-b");

    expect(useAppStore.getState().activeThreadId).toBe("thread-b");
    expect(useAppStore.getState().messages).toEqual([]);
    expect(useAppStore.getState().isLoading).toBe(true);
    expect(useAppStore.getState().contextStatus).toBe("loading");

    historyB.resolve([{
      id: "thread-b-message",
      role: "assistant",
      content: "current thread",
      timestamp: "now",
      thread_id: "thread-b",
    }]);
    contextB.resolve({ ...previousContext, messageTokens: 22 });
    await loadingB;
    await contextB.promise;
    await Promise.resolve();

    expect(useAppStore.getState().messages.map((message) => message.content)).toEqual(["current thread"]);
    expect(useAppStore.getState().context?.messageTokens).toBe(22);
    expect(useAppStore.getState().contextStatus).toBe("ready");
  });

  it("ignores stale history after clearing the active thread", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const history = deferred<ChatHistoryMessage[]>();
    vi.mocked(invoke).mockImplementation((command) => {
      if (command === "get_history") return history.promise;
      if (command === "get_latest_run_snapshot") return Promise.resolve(null);
      if (command === "get_context") return Promise.resolve(contextProjection());
      throw new Error(`unexpected command: ${command}`);
    });

    const load = useAppStore.getState().setActiveThread("thread-a");
    await useAppStore.getState().setActiveThread(null);
    history.resolve([{
      id: "stale-message",
      role: "assistant",
      content: "stale",
      timestamp: "now",
      thread_id: "thread-a",
    }]);
    await load;

    expect(useAppStore.getState().activeThreadId).toBeNull();
    expect(useAppStore.getState().messages).toEqual([]);
    expect(useAppStore.getState().isLoading).toBe(false);
  });

  it("projects Rust history fields into the store message contract", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const toolCalls = [{
      id: "call-1",
      name: "search",
      arguments: { query: "durable history" },
    }];
    vi.mocked(invoke).mockImplementation((command) => {
      if (command === "get_history") {
        return Promise.resolve([{
          id: "history-message-1",
          role: "assistant",
          content: "history tool result",
          timestamp: null,
          tool_calls: toolCalls,
          usage: { prompt_tokens: 3, completion_tokens: 5, total_tokens: 8 },
          thread_id: "thread-history",
        }]);
      }
      if (command === "get_latest_run_snapshot") return Promise.resolve(null);
      if (command === "get_context") return Promise.resolve(contextProjection());
      throw new Error(`unexpected command: ${command}`);
    });

    await useAppStore.getState().setActiveThread("thread-history");

    expect(useAppStore.getState().messages).toEqual([{
      id: "history-message-1",
      role: "assistant",
      content: "history tool result",
      timestamp: null,
      toolCalls,
      usage: { promptTokens: 3, completionTokens: 5, totalTokens: 8 },
      threadId: "thread-history",
    }]);
  });

  it("ignores stale context after switching to a newer thread", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const contextA = deferred<ContextState>();
    const contextB = deferred<ContextState>();
    const context = (messageTokens: number): ContextState => contextState({ messageTokens });
    vi.mocked(invoke).mockImplementation((command, args) => {
      if (command === "get_history") return Promise.resolve([]);
      if (command === "get_context") {
        const threadId = (args as { threadId: string }).threadId;
        return (threadId === "thread-a" ? contextA.promise : contextB.promise).then(contextProjection);
      }
      throw new Error(`unexpected command: ${command}`);
    });

    await useAppStore.getState().setActiveThread("thread-a");
    const switchToB = useAppStore.getState().setActiveThread("thread-b");
    contextB.resolve(context(22));
    await switchToB;
    await Promise.resolve();
    contextA.resolve(context(11));
    await contextA.promise;
    await Promise.resolve();

    expect(useAppStore.getState().activeThreadId).toBe("thread-b");
    expect(useAppStore.getState().context?.messageTokens).toBe(22);
  });

  it("does not restore in-flight history or context after a successful clear", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const historyBeforeClear = deferred<ChatHistoryMessage[]>();
    const contextBeforeClear = deferred<ContextState>();
    const contextAfterClear = deferred<ContextState>();
    const oldContext: ContextState = contextState({ messageTokens: 11 });
    const clearedContext: ContextState = {
      ...oldContext,
      messageTokens: 0,
    };
    let contextCalls = 0;
    vi.mocked(invoke).mockImplementation((command) => {
      if (command === "clear_history") return Promise.resolve(undefined);
      if (command === "get_history") return historyBeforeClear.promise;
      if (command === "get_context") {
        contextCalls += 1;
        return (contextCalls === 1 ? contextBeforeClear.promise : contextAfterClear.promise).then(contextProjection);
      }
      throw new Error(`unexpected command: ${command}`);
    });

    const loadingA = useAppStore.getState().setActiveThread("thread-a");
    const clearing = useAppStore.getState().clearChat();
    await expect(clearing).resolves.toBe(true);

    contextAfterClear.resolve(clearedContext);
    await contextAfterClear.promise;
    await Promise.resolve();
    historyBeforeClear.resolve([{
      id: "pre-clear-message",
      role: "assistant",
      content: "pre-clear history",
      timestamp: "now",
      thread_id: "thread-a",
    }]);
    contextBeforeClear.resolve(oldContext);
    await loadingA;
    await contextBeforeClear.promise;
    await Promise.resolve();

    expect(useAppStore.getState().messages).toEqual([]);
    expect(useAppStore.getState().context?.messageTokens).toBe(0);
    expect(useAppStore.getState().contextStatus).toBe("ready");
  });

  it("does not clear the newer thread when a previous clear resolves late", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const clearA = deferred<void>();
    vi.mocked(invoke).mockImplementation((command) => {
      if (command === "clear_history") return clearA.promise;
      if (command === "get_history") return Promise.resolve([]);
      if (command === "get_context") return Promise.resolve(contextProjection());
      throw new Error(`unexpected command: ${command}`);
    });

    await useAppStore.getState().setActiveThread("thread-a");
    const messageB: ChatMessage = {
      id: "thread-b-message",
      role: "assistant",
      content: "current",
      timestamp: "now",
      threadId: "thread-b",
    };
    useAppStore.setState({ messages: [{ ...messageB, threadId: "thread-a", id: "thread-a-message" }] });
    const clearing = useAppStore.getState().clearChat();
    await useAppStore.getState().setActiveThread("thread-b");
    useAppStore.setState({ messages: [messageB] });

    clearA.resolve(undefined);
    await expect(clearing).resolves.toBe(true);
    expect(useAppStore.getState().activeThreadId).toBe("thread-b");
    expect(useAppStore.getState().messages).toEqual([messageB]);
  });

  it("reloads durable history when a clear completes after switching away and back", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const clearA = deferred<void>();
    const historyAWhileClearPending = deferred<ChatHistoryMessage[]>();
    const contextAWhileClearPending = deferred<ContextState>();
    const contextAAfterClear = deferred<ContextState>();
    const oldHistory: ChatHistoryMessage[] = [{
      id: "thread-a-message",
      role: "assistant",
      content: "old durable content",
      timestamp: "now",
      thread_id: "thread-a",
    }];
    const oldContext: ContextState = contextState({ messageTokens: 11 });
    const clearedContext: ContextState = {
      ...oldContext,
      messageTokens: 0,
    };
    let threadAHistoryCalls = 0;
    let threadAContextCalls = 0;
    vi.mocked(invoke).mockImplementation((command, args) => {
      if (command === "clear_history") return clearA.promise;
      if (command === "get_history") {
        const threadId = (args as { threadId: string }).threadId;
        if (threadId === "thread-b") return Promise.resolve([]);
        threadAHistoryCalls += 1;
        return threadAHistoryCalls === 1
          ? historyAWhileClearPending.promise
          : Promise.resolve([]);
      }
      if (command === "get_context") {
        const threadId = (args as { threadId: string }).threadId;
        if (threadId === "thread-b") return Promise.resolve(contextProjection());
        threadAContextCalls += 1;
        return (threadAContextCalls === 1
          ? contextAWhileClearPending.promise
          : contextAAfterClear.promise).then(contextProjection);
      }
      if (command === "get_latest_run_snapshot") return Promise.resolve(null);
      throw new Error(`unexpected command: ${command}`);
    });
    useAppStore.setState({
      activeThreadId: "thread-a",
      messages: oldHistory.map((message) => ({
        id: message.id,
        role: message.role,
        content: message.content,
        timestamp: message.timestamp,
        threadId: message.thread_id ?? undefined,
      })),
      context: oldContext,
      contextStatus: "ready",
      contextError: null,
    });

    const clearing = useAppStore.getState().clearChat();
    await useAppStore.getState().setActiveThread("thread-b");
    const reopenAWhileClearPending = useAppStore.getState().setActiveThread("thread-a");
    clearA.resolve(undefined);
    await expect(clearing).resolves.toBe(true);
    contextAAfterClear.resolve(clearedContext);
    await contextAAfterClear.promise;
    await Promise.resolve();

    historyAWhileClearPending.resolve(oldHistory);
    contextAWhileClearPending.resolve(oldContext);
    await reopenAWhileClearPending;
    await contextAWhileClearPending.promise;
    await Promise.resolve();

    expect(threadAHistoryCalls).toBe(2);
    expect(useAppStore.getState().activeThreadId).toBe("thread-a");
    expect(useAppStore.getState().messages).toEqual([]);
    expect(useAppStore.getState().context?.messageTokens).toBe(0);
    expect(useAppStore.getState().contextStatus).toBe("ready");
  });

  it("projects the native context response into the presentation state", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(invoke).mockResolvedValue({
      total_tokens: 120,
      max_tokens: 4096,
      message_tokens: 80,
      tool_tokens: 30,
      system_tokens: 10,
      compression_history: null,
      memory_layers: {
        short_term_count: 3,
        long_term_count: 7,
        episodic_count: null,
        semantic_vectors: null,
      },
      auto_compress: null,
      compression_threshold: null,
    });

    await useAppStore.getState().loadContext();

    expect(useAppStore.getState().contextStatus).toBe("ready");
    expect(useAppStore.getState().context).toEqual(contextState({
      totalTokens: 120,
      maxTokens: 4096,
      messageTokens: 80,
      toolTokens: 30,
      systemTokens: 10,
      compressionHistory: null,
      memoryLayers: { shortTermCount: 3, longTermCount: 7, episodicCount: null, semanticVectors: null },
    }));
  });

  it("preserves the native prospective budget separately from session history", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const budget = contextBudget();
    vi.mocked(invoke).mockResolvedValue({
      ...contextProjection(contextState({ totalTokens: 420, maxTokens: 4096 })), budget,
    });

    await useAppStore.getState().loadContext();

    expect(useAppStore.getState().context?.budget).toEqual(budget);
    expect(useAppStore.getState().context?.totalTokens).toBe(420);
    expect(useAppStore.getState().context?.maxTokens).toBe(4096);
  });

  it("keeps old context responses usable with an unavailable request budget", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(invoke).mockResolvedValue(contextProjection());

    await useAppStore.getState().loadContext();

    expect(useAppStore.getState().contextStatus).toBe("ready");
    expect(useAppStore.getState().context?.budget).toBeNull();
  });

  it("retains actual compression statistics after a current-thread refresh", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const result = compressionResult();
    vi.mocked(invoke).mockImplementation(async (command) =>
      command === "compress_context" ? result : contextProjection());

    await expect(useAppStore.getState().triggerCompression("budget-fit")).resolves.toBe(true);

    expect(useAppStore.getState().contextCompressionResult).toEqual(result);
    expect(useAppStore.getState().context?.compressionHistory).toEqual([]);
  });

  it.each([false, true])("preserves the last-started compression when an older operation finishes late (old error: %s)", async (oldError) => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const older = deferred<ReturnType<typeof compressionResult>>();
    const newer = deferred<ReturnType<typeof compressionResult>>();
    const newResult = { ...compressionResult(), method: "dream-light" };
    const freshContext = contextProjection(contextState({ totalTokens: 200, messageTokens: 200 }));
    let compressionCalls = 0;
    vi.mocked(invoke).mockImplementation((command) => {
      if (command === "compress_context") return ++compressionCalls === 1 ? older.promise : newer.promise;
      if (command === "get_context") return Promise.resolve(freshContext);
      throw new Error("unexpected command");
    });
    const oldCompression = useAppStore.getState().triggerCompression("budget-fit");
    const newCompression = useAppStore.getState().triggerCompression("dream-light");
    newer.resolve(newResult);
    await expect(newCompression).resolves.toBe(true);

    if (oldError) older.reject(new Error("old compression failed"));
    else older.resolve(compressionResult());

    await expect(oldCompression).resolves.toBe(!oldError);
    expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === "get_context")).toHaveLength(1);
    expect(useAppStore.getState().contextCompressionResult).toEqual(newResult);
    expect(useAppStore.getState().context?.totalTokens).toBe(200);
    expect(useAppStore.getState().contextStatus).toBe("ready");
    expect(useAppStore.getState().contextError).toBeNull();
  });

  it.each([false, true])("retires an older compression after its refresh is superseded (old refresh error: %s)", async (oldError) => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const oldRefresh = deferred<ContextProjection>();
    const newResult = { ...compressionResult(), method: "dream-light" };
    let compressionCalls = 0;
    let contextCalls = 0;
    vi.mocked(invoke).mockImplementation((command) => {
      if (command === "compress_context") return Promise.resolve(++compressionCalls === 1 ? compressionResult() : newResult);
      if (command === "get_context") return ++contextCalls === 1
        ? oldRefresh.promise
        : Promise.resolve(contextProjection(contextState({ totalTokens: 200, messageTokens: 200 })));
      throw new Error("unexpected command");
    });
    const oldCompression = useAppStore.getState().triggerCompression("budget-fit");
    await Promise.resolve();
    expect(contextCalls).toBe(1);
    await expect(useAppStore.getState().triggerCompression("dream-light")).resolves.toBe(true);

    if (oldError) oldRefresh.reject(new Error("old preview failed"));
    else oldRefresh.resolve(contextProjection(contextState({ totalTokens: 420, messageTokens: 420 })));

    await expect(oldCompression).resolves.toBe(true);
    expect(contextCalls).toBe(2);
    expect(useAppStore.getState().contextCompressionResult).toEqual(newResult);
    expect(useAppStore.getState().context?.totalTokens).toBe(200);
    expect(useAppStore.getState().contextStatus).toBe("ready");
    expect(useAppStore.getState().contextError).toBeNull();
  });

  it("does not replace a newer failed compression with an older success", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const older = deferred<ReturnType<typeof compressionResult>>();
    let compressionCalls = 0;
    vi.mocked(invoke).mockImplementation((command) => {
      if (command === "compress_context") return ++compressionCalls === 1 ? older.promise : Promise.reject(new Error("new compression failed"));
      if (command === "get_context") return Promise.resolve(contextProjection());
      throw new Error("unexpected command");
    });
    const oldCompression = useAppStore.getState().triggerCompression("budget-fit");
    await expect(useAppStore.getState().triggerCompression("dream-light")).resolves.toBe(false);
    older.resolve(compressionResult());

    await expect(oldCompression).resolves.toBe(true);
    expect(useAppStore.getState().contextCompressionResult).toBeNull();
    expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === "get_context")).toHaveLength(0);
  });

  it.each([false, true])("retires a same-thread context request superseded by compression (old error: %s)", async (oldError) => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const olderContext = deferred<ContextProjection>();
    const result = compressionResult();
    const freshBudget = { ...contextBudget(), conversation_tokens: 200, conversation_messages: 2 };
    const freshContext = { ...contextProjection(contextState({ totalTokens: 200, maxTokens: 4096 })), budget: freshBudget };
    let contextRequests = 0;
    vi.mocked(invoke).mockImplementation((command) => {
      if (command === "compress_context") return Promise.resolve(result);
      if (command === "get_context") return ++contextRequests === 1
        ? olderContext.promise : Promise.resolve(freshContext);
      throw new Error("unexpected command");
    });
    const loadingOlder = useAppStore.getState().loadContext();
    await expect(useAppStore.getState().triggerCompression("budget-fit")).resolves.toBe(true);
    expect(useAppStore.getState().context?.budget).toEqual(freshBudget);

    if (oldError) olderContext.reject(new Error("old preview failed"));
    else olderContext.resolve({ ...contextProjection(contextState({ totalTokens: 420 })), budget: contextBudget() });
    await loadingOlder;

    expect(useAppStore.getState().contextStatus).toBe("ready");
    expect(useAppStore.getState().context?.totalTokens).toBe(200);
    expect(useAppStore.getState().context?.budget).toEqual(freshBudget);
    expect(useAppStore.getState().contextCompressionResult).toEqual(result);
  });

  it.each([{}, undefined])("retires old compression statistics when the backend provides none (%s)", async (result) => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    useAppStore.setState({ contextCompressionResult: compressionResult() });
    vi.mocked(invoke).mockImplementation(async (command) =>
      command === "compress_context" ? result : contextProjection());

    await expect(useAppStore.getState().triggerCompression("budget-fit")).resolves.toBe(true);

    expect(useAppStore.getState().contextCompressionResult).toBeNull();
  });

  it.each([null, "thread-b"])("retires compression statistics when changing threads to %s", async (threadId) => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    useAppStore.setState({ contextCompressionResult: compressionResult() });
    vi.mocked(invoke).mockImplementation(async (command) =>
      command === "get_context" ? contextProjection() : command === "get_history" ? [] : null);

    await useAppStore.getState().setActiveThread(threadId);

    expect(useAppStore.getState().contextCompressionResult).toBeNull();
  });

  it("retires compression statistics on clear and before a failing compression", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    useAppStore.setState({ contextCompressionResult: compressionResult() });
    vi.mocked(invoke).mockImplementation(async (command) =>
      command === "get_context" ? contextProjection() : undefined);

    await expect(useAppStore.getState().clearChat()).resolves.toBe(true);
    expect(useAppStore.getState().contextCompressionResult).toBeNull();
    useAppStore.setState({ contextCompressionResult: compressionResult() });
    const pending = deferred<never>();
    vi.mocked(invoke).mockReturnValue(pending.promise);
    const compressing = useAppStore.getState().triggerCompression("budget-fit");
    expect(useAppStore.getState().contextCompressionResult).toBeNull();
    pending.reject(new Error("compression failed"));

    await expect(compressing).resolves.toBe(false);
    expect(useAppStore.getState().contextCompressionResult).toBeNull();
  });

  it("reports successful context compression after refreshing state", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_context") return contextProjection();
      return {};
    });

    const compressed = await useAppStore.getState().triggerCompression("dream-light");

    expect(compressed).toBe(true);
    expect(invoke).toHaveBeenCalledWith("compress_context", {
      method: "dream-light",
      threadId: "thread-1",
    });
  });

  it("reports context compression failure", async () => {
    vi.mocked(invoke).mockRejectedValue(new Error("compression failed"));

    const compressed = await useAppStore.getState().triggerCompression("dream-deep");

    expect(compressed).toBe(false);
  });

  it.each([false, true])("does not refresh or report an old thread compression after switching (return to origin: %s)", async (returnToOrigin) => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const compression = deferred<ReturnType<typeof compressionResult>>();
    vi.mocked(invoke).mockImplementation((command, args) => {
      if (command === "compress_context") return compression.promise;
      if (command === "get_history") return Promise.resolve([]);
      if (command === "get_latest_run_snapshot") return Promise.resolve(null);
      if (command === "get_context") {
        const { threadId } = args as { threadId: string };
        return Promise.resolve(contextProjection(contextState({ messageTokens: threadId === "thread-b" ? 22 : 11 })));
      }
      throw new Error("unexpected command");
    });
    await useAppStore.getState().setActiveThread("thread-a");
    const compressing = useAppStore.getState().triggerCompression("budget-fit");
    await useAppStore.getState().setActiveThread("thread-b");
    if (returnToOrigin) await useAppStore.getState().setActiveThread("thread-a");
    const contextRequests = vi.mocked(invoke).mock.calls.filter(([command]) => command === "get_context").length;

    compression.resolve(compressionResult());

    await expect(compressing).resolves.toBe(false);
    expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === "get_context")).toHaveLength(contextRequests);
    expect(useAppStore.getState().context?.messageTokens).toBe(returnToOrigin ? 11 : 22);
    expect(useAppStore.getState().contextCompressionResult).toBeNull();
    expect(invoke).toHaveBeenCalledWith("compress_context", { method: "budget-fit", threadId: "thread-a" });
  });

  it("does not report compression success after its refresh is superseded by another thread", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const refreshedA = deferred<ContextProjection>();
    vi.mocked(invoke).mockImplementation((command, args) => {
      if (command === "compress_context") return Promise.resolve(compressionResult());
      if (command === "get_history") return Promise.resolve([]);
      if (command === "get_latest_run_snapshot") return Promise.resolve(null);
      if (command === "get_context") {
        return (args as { threadId: string }).threadId === "thread-a"
          ? refreshedA.promise
          : Promise.resolve(contextProjection(contextState({ messageTokens: 22 })));
      }
      throw new Error("unexpected command");
    });
    useAppStore.setState({ activeThreadId: "thread-a", context: contextState({ messageTokens: 11 }), contextStatus: "ready" });
    const compressing = useAppStore.getState().triggerCompression("budget-fit");
    await Promise.resolve();
    expect(invoke).toHaveBeenCalledWith("get_context", { threadId: "thread-a" });
    await useAppStore.getState().setActiveThread("thread-b");

    refreshedA.resolve(contextProjection());

    await expect(compressing).resolves.toBe(false);
    expect(useAppStore.getState().context?.messageTokens).toBe(22);
    expect(useAppStore.getState().contextCompressionResult).toBeNull();
  });

  it("records send failures as system feedback", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(invoke).mockRejectedValue(new Error("offline"));

    const started = await useAppStore.getState().sendMessage("hello");

    expect(started).toBe(false);
    const messages = useAppStore.getState().messages;
    expect(messages[messages.length - 1]?.role).toBe("system");
  });

  it("keeps the original admission identity until a definite rejection or matching reply", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    for (const requestMayExist of [true, false]) {
      useAppStore.setState({ messages: [], isLoading: false, pendingChatRequest: null, activeThreadId: "thread-1" });
      vi.mocked(invoke).mockClear();
      const error = { code: "resource_limit", message: "Input exceeds 262144 bytes", retryable: false,
        recovery_required: false, audit_reference: null, request_not_admitted: !requestMayExist };
      vi.mocked(invoke).mockRejectedValueOnce(error).mockResolvedValue("run-retried");
      expect(await useAppStore.getState().sendMessage("original draft")).toBe(false);
      const original = vi.mocked(invoke).mock.calls[0]?.[1] as { requestId: string };
      const feedback = useAppStore.getState().messages;
      expect(feedback[feedback.length - 1]?.content).toContain(error.message);
      expect(feedback[feedback.length - 1]?.content).not.toContain("[object Object]");
      if (requestMayExist) {
        expect(useAppStore.getState().pendingChatRequest?.requestId).toBe(original.requestId);
        expect(await useAppStore.getState().sendMessage("changed draft")).toBe(false);
        expect(invoke).toHaveBeenCalledOnce();
        expect(await useAppStore.getState().sendMessage("original draft")).toBe(true);
        expect(vi.mocked(invoke).mock.calls[1]?.[1]).toEqual(expect.objectContaining({ requestId: original.requestId }));
        expect(useAppStore.getState().messages.filter((message) => message.role === "user")).toHaveLength(1);
      } else {
        expect(useAppStore.getState().pendingChatRequest).toBeNull();
        expect(useAppStore.getState().messages.filter((message) => message.role === "user")).toHaveLength(0);
        expect(await useAppStore.getState().sendMessage("changed draft")).toBe(true);
        expect((vi.mocked(invoke).mock.calls[1]?.[1] as { requestId: string }).requestId).not.toBe(original.requestId);
      }
      expect(useAppStore.getState().pendingChatRequest).toBeNull();
      expect(vi.mocked(invoke).mock.calls).toHaveLength(2);
    }
    useAppStore.setState({ messages: [], isLoading: false, pendingChatRequest: null });
    vi.mocked(invoke).mockClear();
    vi.mocked(invoke).mockRejectedValueOnce(new Error("reply lost"))
      .mockRejectedValueOnce({ code: "busy", message: "runtime is busy", retryable: true,
        recovery_required: false, request_not_admitted: true }).mockResolvedValue("original-run");
    expect(await useAppStore.getState().sendMessage("original draft")).toBe(false);
    const pendingId = useAppStore.getState().pendingChatRequest?.requestId;
    expect(await useAppStore.getState().sendMessage("original draft")).toBe(false);
    expect(await useAppStore.getState().sendMessage("changed draft")).toBe(false);
    expect(invoke).toHaveBeenCalledTimes(2);
    expect(useAppStore.getState().pendingChatRequest?.requestId).toBe(pendingId);
    expect(await useAppStore.getState().sendMessage("original draft")).toBe(true);
    for (const [, args] of vi.mocked(invoke).mock.calls) expect(args).toEqual(expect.objectContaining({ requestId: pendingId }));
  });

  it("preserves a failed event before the start reply and fills its identity from gap recovery", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    const admission = deferred<string>();
    const detailed = deferred<RunSnapshot>();
    vi.mocked(invoke).mockImplementation((command) => {
      if (command === "start_run") return admission.promise;
      if (command === "get_run_snapshot") return detailed.promise;
      throw new Error(`unexpected command: ${command}`);
    });
    const stop = await useAppStore.getState().initializeRuntimeEvents();
    try {
      const send = useAppStore.getState().sendMessage("original failed input");
      const requestId = useAppStore.getState().pendingChatRequest!.requestId;
      const failure = runtimeSnapshot(3, { state: "failed", request_id: requestId });
      runtimeEventHandlers.get("runtime-event")?.({ payload: { ...failure, kind: { type: "failed" } } });
      expect(useAppStore.getState().pendingChatRequest).toBeNull();
      const genericMessages = useAppStore.getState().messages;
      expect(genericMessages[genericMessages.length - 1]?.failedRunId).toBeUndefined();
      detailed.resolve({ ...failure, sequence: 4, error: { code: "context", message: "Original input exceeds context",
        retryable: false, recovery_required: false, audit_reference: null } });
      await detailed.promise;
      await Promise.resolve();
      admission.resolve(failure.run_id);
      expect(await send).toBe(true);
      const state = useAppStore.getState();
      expect(state.isLoading).toBe(false);
      expect(state.activeRunId).toBeNull();
      expect(state.runs[failure.run_id]).toBeUndefined();
      expect(state.messages.filter((message) => message.id === `${failure.run_id}:error`)).toEqual([
        expect.objectContaining({ failedRunId: failure.run_id, failedRequestId: requestId,
          content: expect.stringContaining("Original input exceeds context") }),
      ]);
      expect(state.messages.filter((message) => message.role === "user")).toHaveLength(1);
    } finally { stop(); }
  });

  it("restores failed input identity from durable history without restoring an older failure after ACK", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const original: RunInput = { thread_id: "thread-1", request_id: "request-1", run_id: "run-1",
      user_message: "durable original", input_parts: [{ type: "file_text", name: "facts.txt", media_type: "text/plain", text: "facts" }] };
    const failed = runtimeSnapshot(2, { state: "failed", error: { code: "resource_limit", message: "Input is too large",
      retryable: false, recovery_required: false, audit_reference: null } });
    let latest = failed;
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_history") return [{ id: "durable-user", role: "user", content: original.user_message,
        timestamp: null, thread_id: original.thread_id }];
      if (command === "get_context") return contextProjection();
      if (command === "get_latest_run_snapshot") return latest;
      if (command === "get_failed_run_input") return original;
      throw new Error(`unexpected command: ${command}`);
    });
    await useAppStore.getState().setActiveThread("thread-1");
    const restoredMessages = useAppStore.getState().messages;
    expect(restoredMessages[restoredMessages.length - 1]).toEqual(expect.objectContaining({
      failedRunId: "run-1", failedRequestId: "request-1", timestamp: null,
    }));
    expect(await useAppStore.getState().readFailedRunInput("run-1")).toEqual(original);
    expect(useAppStore.getState().messages[0].content).toBe(original.user_message);
    expect(invoke).not.toHaveBeenCalledWith("start_run", expect.anything());
    latest = runtimeSnapshot(1, { state: "completed", run_id: "new-ack", request_id: "new-request" });
    await useAppStore.getState().setActiveThread("thread-1");
    expect(useAppStore.getState().messages).toHaveLength(1);
    expect(useAppStore.getState().messages[0].failedRunId).toBeUndefined();
    expect(useAppStore.getState().activeRunId).toBeNull();
  });

  it("rejects failed input readback with a mismatched identity or unresolved admission", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const source: ChatMessage = { id: "run-1:error", role: "system", content: "context exceeded", timestamp: null,
      threadId: "thread-1", failedRunId: "run-1", failedRequestId: "request-1" };
    useAppStore.setState({ messages: [source] });
    const original: RunInput = { thread_id: "thread-1", request_id: "request-1", run_id: "run-1",
      user_message: "original", input_parts: [] };
    for (const field of ["thread_id", "run_id", "request_id"] as const) {
      vi.mocked(invoke).mockResolvedValue({ ...original, [field]: "wrong" });
      await expect(useAppStore.getState().readFailedRunInput("run-1")).rejects.toThrow("unavailable for editing");
      expect(useAppStore.getState().messages).toEqual([source]);
    }
    vi.mocked(invoke).mockClear();
    const pending = { threadId: "thread-1", requestId: "unresolved", content: "new draft", inputParts: [],
      messageId: "pending-user", mayExist: true };
    useAppStore.setState({ pendingChatRequest: pending });
    await expect(useAppStore.getState().readFailedRunInput("run-1")).rejects.toThrow("unavailable for editing");
    expect(invoke).not.toHaveBeenCalled();
    expect(useAppStore.getState().pendingChatRequest).toEqual(pending);
  });

  it("keeps newer thread and run projections when readbacks arrive late", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    const lateSnapshot = deferred<RunSnapshot>();
    const lateInput = deferred<RunInput>();
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === "get_history") return [];
      if (command === "get_context") return contextProjection();
      if (command === "get_latest_run_snapshot") return (args as { threadId: string }).threadId === "thread-1" ? lateSnapshot.promise : null;
      if (command === "get_failed_run_input") return lateInput.promise;
      throw new Error(`unexpected command: ${command}`);
    });
    const stop = await useAppStore.getState().initializeRuntimeEvents();
    try {
      const loading = useAppStore.getState().setActiveThread("thread-1");
      await Promise.resolve();
      await Promise.resolve();
      const newer = runtimeSnapshot(1, { run_id: "new-run", request_id: "new-request" });
      runtimeEventHandlers.get("runtime-event")?.({ payload: { ...newer, kind: { type: "started" } } });
      lateSnapshot.resolve(runtimeSnapshot(1));
      await loading;
      expect(useAppStore.getState().activeRunId).toBe(newer.run_id);
      expect(useAppStore.getState().runs["run-1"]).toBeUndefined();
      const source: ChatMessage = { id: "run-1:error", role: "system", content: "context exceeded", timestamp: null,
        threadId: "thread-1", failedRunId: "run-1", failedRequestId: "request-1" };
      useAppStore.setState({ messages: [source], isLoading: false, activeRunId: null });
      const reading = useAppStore.getState().readFailedRunInput("run-1");
      const rejected = expect(reading).rejects.toThrow("new input was kept");
      await useAppStore.getState().setActiveThread("thread-2");
      lateInput.resolve({ thread_id: "thread-1", request_id: "request-1", run_id: "run-1", user_message: "stale", input_parts: [] });
      await rejected;
      expect(useAppStore.getState().activeThreadId).toBe("thread-2");
      expect(useAppStore.getState().messages).toEqual([]);
    } finally { stop(); }
  });

  it("retains durable history when latest-run metadata is unavailable", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_history") return [{ id: "original", role: "user", content: "durable", timestamp: null, thread_id: "thread-1" }];
      if (command === "get_context") return contextProjection();
      if (command === "get_latest_run_snapshot") throw new Error("original ledger is unavailable");
      throw new Error(`unexpected command: ${command}`);
    });
    await useAppStore.getState().setActiveThread("thread-1");
    expect(useAppStore.getState().messages[0].content).toBe("durable");
    expect(useAppStore.getState().messages[1].content).toContain("original ledger is unavailable");
    expect(useAppStore.getState().messages.some((message) => message.failedRunId)).toBe(false);
    expect(useAppStore.getState().isLoading).toBe(false);
  });

  it("reduces canonical runtime events and clears streaming state on durable completion", async () => {
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });

    await useAppStore.getState().initializeRuntimeEvents();
    const runtimeHandler = runtimeEventHandlers.get("runtime-event");
    expect(runtimeHandler).toBeDefined();

    const base = { thread_id: "thread-1", request_id: "request-1", trace_id: "trace-1", run_id: "run-1", agent_id: "default-agent", snapshot_fingerprint: "fp-1" };
    runtimeHandler?.({ payload: { ...base, sequence: 1, state: "running", kind: { type: "token", content: "hel" } } });
    runtimeHandler?.({ payload: { ...base, sequence: 2, state: "running", kind: { type: "token", content: "lo" } } });
    runtimeHandler?.({ payload: { ...base, sequence: 3, state: "completed_pending_ack", kind: { type: "completed", message: { role: "assistant", content: "hello" } } } });

    expect(useAppStore.getState().messages).toEqual([
      expect.objectContaining({
        id: "run-1",
        role: "assistant",
        content: "hello",
        threadId: "thread-1",
      }),
    ]);
    expect(useAppStore.getState().streamingMessageId).toBeNull();
  });

  it("clears stale confirmation details when a run resumes", async () => {
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });

    const stop = await useAppStore.getState().initializeRuntimeEvents();
    const runtimeHandler = runtimeEventHandlers.get("runtime-event");
    const base = {
      thread_id: "thread-1",
      request_id: "request-1",
      trace_id: "trace-1",
      run_id: "run-1",
      agent_id: "default-agent",
      snapshot_fingerprint: "fp-1",
    };

    // A durable pending_action is projected as-is.
    runtimeHandler?.({
      payload: {
        ...base,
        sequence: 1,
        state: "waiting_confirmation",
        kind: {
          type: "confirmation_required",
          pending_action: {
            run_id: "run-1",
            action_id: "action-1",
            tool_name: "robot_control",
            reason: "operator confirmation required",
          },
        },
      },
    });
    expect(useAppStore.getState().runs["run-1"]).toEqual(expect.objectContaining({
      pending_action: expect.objectContaining({ action_id: "action-1" }),
      recovery_required: false,
    }));

    runtimeHandler?.({
      payload: { ...base, sequence: 2, state: "running", kind: { type: "started" } },
    });

    expect(useAppStore.getState().runs["run-1"]).toEqual(expect.objectContaining({
      state: "running",
      pending_action: null,
      recovery_required: false,
    }));
    stop();
  });

  it("projects an operator wait without a durable pending action instead of synthesizing one", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });

    const stop = await useAppStore.getState().initializeRuntimeEvents();

    runtimeEventHandlers.get("runtime-event")?.({
      payload: {
        thread_id: "thread-1",
        request_id: "request-1",
        trace_id: "trace-1",
        run_id: "run-1",
        agent_id: null,
        sequence: 1,
        snapshot_fingerprint: "fp-1",
        state: "waiting_confirmation",
        kind: { type: "confirmation_required" },
      },
    });

    const run = useAppStore.getState().runs["run-1"];
    // No invented action card...
    expect(run.pending_action).toBeNull();
    // ...and no invented agent identity either.
    expect(run.agent_id).toBeNull();
    expect(JSON.stringify(run)).not.toContain("default-agent");
    expect(JSON.stringify(run)).not.toContain("unknown");
    stop();
  });

  it("clears stale recovery details when a resumed token flushes", async () => {
    const previousRaf = Object.getOwnPropertyDescriptor(window, "requestAnimationFrame");
    Reflect.deleteProperty(window, "requestAnimationFrame");
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });

    let stop: (() => void) | undefined;
    try {
      stop = await useAppStore.getState().initializeRuntimeEvents();
      const runtimeHandler = runtimeEventHandlers.get("runtime-event");
      const base = {
        thread_id: "thread-1",
        request_id: "request-1",
        trace_id: "trace-1",
        run_id: "run-1",
        agent_id: "default-agent",
        snapshot_fingerprint: "fp-1",
      };

      runtimeHandler?.({
        payload: {
          ...base,
          sequence: 1,
          state: "recovery_required",
          kind: {
            type: "recovery_required",
            pending_action: {
              run_id: "run-1",
              action_id: "action-1",
              tool_name: "robot_control",
              reason: "device acknowledgement is unknown",
            },
          },
        },
      });
      expect(useAppStore.getState().runs["run-1"]).toEqual(expect.objectContaining({
        state: "recovery_required",
        pending_action: expect.objectContaining({ action_id: "action-1" }),
      }));

      runtimeHandler?.({
        payload: { ...base, sequence: 2, state: "running", kind: { type: "token", content: "resumed" } },
      });
      await Promise.resolve();

      expect(useAppStore.getState().runs["run-1"]).toEqual(expect.objectContaining({
        state: "running",
        pending_action: null,
        recovery_required: false,
      }));
    } finally {
      stop?.();
      if (previousRaf) {
        Object.defineProperty(window, "requestAnimationFrame", previousRaf);
      } else {
        Reflect.deleteProperty(window, "requestAnimationFrame");
      }
    }
  });

  it("coalesces streaming tokens into one frame and cancels the pending frame on cleanup", async () => {
    const previousRaf = Object.getOwnPropertyDescriptor(window, "requestAnimationFrame");
    const previousCancelRaf = Object.getOwnPropertyDescriptor(window, "cancelAnimationFrame");
    const frames = new Map<number, FrameRequestCallback>();
    let nextFrameId = 0;
    Object.defineProperty(window, "requestAnimationFrame", {
      configurable: true,
      value: (callback: FrameRequestCallback) => {
        nextFrameId += 1;
        frames.set(nextFrameId, callback);
        return nextFrameId;
      },
    });
    Object.defineProperty(window, "cancelAnimationFrame", {
      configurable: true,
      value: (id: number) => frames.delete(id),
    });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    let stop: (() => void) | undefined;
    let unsubscribe: (() => void) | undefined;

    try {
      stop = await useAppStore.getState().initializeRuntimeEvents();
      const runtimeHandler = runtimeEventHandlers.get("runtime-event");
      const base = { thread_id: "thread-1", request_id: "request-1", trace_id: "trace-1", run_id: "run-1", agent_id: "default-agent", snapshot_fingerprint: "fp-1" };
      let commits = 0;
      unsubscribe = useAppStore.subscribe(() => { commits += 1; });

      runtimeHandler?.({ payload: { ...base, sequence: 1, state: "running", kind: { type: "token", content: "hel" } } });
      runtimeHandler?.({ payload: { ...base, sequence: 2, state: "running", kind: { type: "token", content: "lo" } } });

      expect(frames.size).toBe(1);
      expect(commits).toBe(0);
      expect(useAppStore.getState().messages).toEqual([]);

      const firstFrame = frames.get(1);
      frames.delete(1);
      firstFrame?.(0);

      expect(commits).toBe(1);
      expect(useAppStore.getState().messages).toEqual([
        expect.objectContaining({ id: "run-1", content: "hello" }),
      ]);
      expect(useAppStore.getState().runs["run-1"]).toEqual(expect.objectContaining({ sequence: 2 }));

      runtimeHandler?.({ payload: { ...base, sequence: 3, state: "running", kind: { type: "token", content: "!" } } });
      expect(frames.size).toBe(1);
      stop();
      stop = undefined;
      expect(frames.size).toBe(0);
      unsubscribe();
      unsubscribe = undefined;
    } finally {
      unsubscribe?.();
      stop?.();
      if (previousRaf) {
        Object.defineProperty(window, "requestAnimationFrame", previousRaf);
      } else {
        Reflect.deleteProperty(window, "requestAnimationFrame");
      }
      if (previousCancelRaf) {
        Object.defineProperty(window, "cancelAnimationFrame", previousCancelRaf);
      } else {
        Reflect.deleteProperty(window, "cancelAnimationFrame");
      }
    }
  });

  it("rejects a stale token behind a newer buffered token before its first frame", async () => {
    const previousRaf = Object.getOwnPropertyDescriptor(window, "requestAnimationFrame");
    const previousCancelRaf = Object.getOwnPropertyDescriptor(window, "cancelAnimationFrame");
    const frames = new Map<number, FrameRequestCallback>();
    Object.defineProperty(window, "requestAnimationFrame", {
      configurable: true,
      value: (callback: FrameRequestCallback) => {
        frames.set(1, callback);
        return 1;
      },
    });
    Object.defineProperty(window, "cancelAnimationFrame", {
      configurable: true,
      value: (id: number) => frames.delete(id),
    });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    vi.mocked(invoke).mockResolvedValue(runtimeSnapshot(2));
    let stop: (() => void) | undefined;

    try {
      stop = await useAppStore.getState().initializeRuntimeEvents();
      const runtimeHandler = runtimeEventHandlers.get("runtime-event");
      const base = { thread_id: "thread-1", request_id: "request-1", trace_id: "trace-1", run_id: "run-1", agent_id: "default-agent", snapshot_fingerprint: "fp-1" };
      runtimeHandler?.({ payload: { ...base, sequence: 2, state: "running", kind: { type: "token", content: "new" } } });
      runtimeHandler?.({ payload: { ...base, sequence: 1, state: "running", kind: { type: "token", content: "stale" } } });

      const frame = frames.get(1);
      frames.delete(1);
      frame?.(0);

      expect(useAppStore.getState().runs["run-1"]).toEqual(expect.objectContaining({ sequence: 2 }));
      expect(useAppStore.getState().messages).toEqual([
        expect.objectContaining({ id: "run-1", content: "new" }),
      ]);
    } finally {
      stop?.();
      if (previousRaf) {
        Object.defineProperty(window, "requestAnimationFrame", previousRaf);
      } else {
        Reflect.deleteProperty(window, "requestAnimationFrame");
      }
      if (previousCancelRaf) {
        Object.defineProperty(window, "cancelAnimationFrame", previousCancelRaf);
      } else {
        Reflect.deleteProperty(window, "cancelAnimationFrame");
      }
    }
  });

  it("flushes buffered tokens through the watchdog when an animation frame is stalled", async () => {
    const previousRaf = Object.getOwnPropertyDescriptor(window, "requestAnimationFrame");
    const previousCancelRaf = Object.getOwnPropertyDescriptor(window, "cancelAnimationFrame");
    const frames = new Map<number, FrameRequestCallback>();
    vi.useFakeTimers();
    Object.defineProperty(window, "requestAnimationFrame", {
      configurable: true,
      value: (callback: FrameRequestCallback) => {
        frames.set(1, callback);
        return 1;
      },
    });
    Object.defineProperty(window, "cancelAnimationFrame", {
      configurable: true,
      value: (id: number) => frames.delete(id),
    });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    let stop: (() => void) | undefined;

    try {
      stop = await useAppStore.getState().initializeRuntimeEvents();
      const runtimeHandler = runtimeEventHandlers.get("runtime-event");
      const base = { thread_id: "thread-1", request_id: "request-1", trace_id: "trace-1", run_id: "run-1", agent_id: "default-agent", snapshot_fingerprint: "fp-1" };
      runtimeHandler?.({ payload: { ...base, sequence: 1, state: "running", kind: { type: "token", content: "hel" } } });

      expect(frames.size).toBe(1);
      expect(useAppStore.getState().messages).toEqual([]);

      await vi.advanceTimersByTimeAsync(16);

      expect(frames.size).toBe(0);
      expect(useAppStore.getState().messages).toEqual([
        expect.objectContaining({ id: "run-1", content: "hel" }),
      ]);

      runtimeHandler?.({ payload: { ...base, sequence: 2, state: "completed_pending_ack", kind: { type: "completed", message: { role: "assistant", content: "hello" } } } });
      expect(useAppStore.getState().messages).toEqual([
        expect.objectContaining({ id: "run-1", content: "hello" }),
      ]);
    } finally {
      stop?.();
      vi.useRealTimers();
      if (previousRaf) {
        Object.defineProperty(window, "requestAnimationFrame", previousRaf);
      } else {
        Reflect.deleteProperty(window, "requestAnimationFrame");
      }
      if (previousCancelRaf) {
        Object.defineProperty(window, "cancelAnimationFrame", previousCancelRaf);
      } else {
        Reflect.deleteProperty(window, "cancelAnimationFrame");
      }
    }
  });

  it("rejects an identity-mismatched token before its first frame", async () => {
    const previousRaf = Object.getOwnPropertyDescriptor(window, "requestAnimationFrame");
    const previousCancelRaf = Object.getOwnPropertyDescriptor(window, "cancelAnimationFrame");
    const frames = new Map<number, FrameRequestCallback>();
    Object.defineProperty(window, "requestAnimationFrame", {
      configurable: true,
      value: (callback: FrameRequestCallback) => {
        frames.set(1, callback);
        return 1;
      },
    });
    Object.defineProperty(window, "cancelAnimationFrame", {
      configurable: true,
      value: (id: number) => frames.delete(id),
    });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    let stop: (() => void) | undefined;

    try {
      stop = await useAppStore.getState().initializeRuntimeEvents();
      const runtimeHandler = runtimeEventHandlers.get("runtime-event");
      const base = { thread_id: "thread-1", request_id: "request-1", trace_id: "trace-1", run_id: "run-1", agent_id: "default-agent", snapshot_fingerprint: "fp-1" };
      runtimeHandler?.({ payload: { ...base, sequence: 1, state: "running", kind: { type: "token", content: "safe" } } });
      runtimeHandler?.({
        payload: {
          ...base,
          request_id: "other-request",
          sequence: 2,
          state: "running",
          kind: { type: "token", content: "wrong" },
        },
      });

      const frame = frames.get(1);
      frames.delete(1);
      frame?.(0);

      expect(useAppStore.getState().runs["run-1"]).toEqual(
        expect.objectContaining({ request_id: "request-1", sequence: 1 }),
      );
      expect(useAppStore.getState().messages).toEqual([
        expect.objectContaining({ id: "run-1", content: "safe" }),
      ]);
    } finally {
      stop?.();
      if (previousRaf) {
        Object.defineProperty(window, "requestAnimationFrame", previousRaf);
      } else {
        Reflect.deleteProperty(window, "requestAnimationFrame");
      }
      if (previousCancelRaf) {
        Object.defineProperty(window, "cancelAnimationFrame", previousCancelRaf);
      } else {
        Reflect.deleteProperty(window, "cancelAnimationFrame");
      }
    }
  });

  it("keeps the newest runtime listener active when an earlier cleanup runs", async () => {
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });

    const first = await useAppStore.getState().initializeRuntimeEvents();
    const second = await useAppStore.getState().initializeRuntimeEvents();
    first();
    runtimeEventHandlers.get("runtime-event")?.({
      payload: {
        thread_id: "thread-1",
        request_id: "request-1",
        trace_id: "trace-1",
        run_id: "run-1",
        agent_id: "default-agent",
        sequence: 1,
        snapshot_fingerprint: "fp-1",
        state: "running",
        kind: { type: "accepted" },
      },
    });

    expect(useAppStore.getState().runs["run-1"]).toEqual(expect.objectContaining({ sequence: 1 }));
    second();
  });

  it("disposes a stale in-flight runtime listener without replacing the newest one", async () => {
    const firstListen = deferred<() => void>();
    const secondListen = deferred<() => void>();
    const firstUnlisten = vi.fn();
    const secondUnlisten = vi.fn();
    let calls = 0;
    vi.mocked(listen).mockImplementation((event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      calls += 1;
      return calls === 1 ? firstListen.promise : secondListen.promise;
    });

    const first = useAppStore.getState().initializeRuntimeEvents();
    const second = useAppStore.getState().initializeRuntimeEvents();
    secondListen.resolve(secondUnlisten);
    const secondCleanup = await second;
    firstListen.resolve(firstUnlisten);
    const firstCleanup = await first;

    expect(firstUnlisten).toHaveBeenCalledOnce();
    firstCleanup();
    expect(secondUnlisten).not.toHaveBeenCalled();
    secondCleanup();
    expect(secondUnlisten).toHaveBeenCalledOnce();
  });

  it("ignores a late durable snapshot after runtime listener cleanup", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    const snapshot = deferred<RunSnapshot>();
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_run_snapshot") return snapshot.promise;
      throw new Error(`unexpected command: ${command}`);
    });

    const cleanup = await useAppStore.getState().initializeRuntimeEvents();
    const runtimeHandler = runtimeEventHandlers.get("runtime-event");
    const base = { thread_id: "thread-1", request_id: "request-1", trace_id: "trace-1", run_id: "run-1", agent_id: "default-agent", snapshot_fingerprint: "fp-1" };
    runtimeHandler?.({ payload: { ...base, sequence: 1, state: "running", kind: { type: "token", content: "first" } } });
    runtimeHandler?.({ payload: { ...base, sequence: 3, state: "running", kind: { type: "token", content: "third" } } });
    cleanup();

    snapshot.resolve(runtimeSnapshot(3, { messages: [{ role: "assistant", content: "stale" }] }));
    await new Promise((resolve) => setTimeout(resolve, 0));

    expect(useAppStore.getState().runs).toEqual({});
    expect(useAppStore.getState().messages).toEqual([]);
  });

  it("reduces durable ECC updates without storing prompt or response content", async () => {
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    vi.mocked(invoke).mockResolvedValue(runtimeSnapshot(4));

    await useAppStore.getState().initializeRuntimeEvents();
    runtimeEventHandlers.get("runtime-event")?.({
      payload: {
        thread_id: "thread-1",
        request_id: "request-ecc",
        trace_id: "trace-ecc",
        run_id: "run-ecc",
        agent_id: "default-agent",
        sequence: 4,
        snapshot_fingerprint: "fp-ecc",
        state: "completed_pending_ack",
        kind: {
          type: "ecc_updated",
          cycle: {
            cycle_id: "ecc:run-ecc",
            run_id: "run-ecc",
            request_id: "request-ecc",
            snapshot_fingerprint: "fp-ecc",
            stage: "corrected",
            score: 84,
            signals: ["reflection_issue"],
            corrections: [{ type: "review_learning_candidate" }],
            candidate_reference: "candidate:ecc",
            audit_reference: "audit:ecc",
            review_status: "pending",
            observed_at: "2026-08-04T00:00:00Z",
            corrected_at: "2026-08-04T00:00:01Z",
            verified_at: null,
            closed_at: null,
            updated_at: "2026-08-04T00:00:01Z",
          },
        },
      },
    });

    expect(useAppStore.getState().runs["run-ecc"]?.ecc).toEqual(
      expect.objectContaining({ cycle_id: "ecc:run-ecc", review_status: "pending" }),
    );
    expect(useAppStore.getState().eccCycles["ecc:run-ecc"]?.candidate_reference).toBe("candidate:ecc");
    expect(useAppStore.getState().messages).toEqual([]);
  });

  it("loads and reviews ECC cycles through the canonical Tauri commands", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const cycle = {
      cycle_id: "ecc:run-1",
      run_id: "run-1",
      request_id: "request-1",
      snapshot_fingerprint: "fp-1",
      stage: "corrected",
      score: 80,
      signals: [],
      corrections: [{ type: "review_learning_candidate" }],
      candidate_reference: "candidate:1",
      audit_reference: null,
      review_status: "pending",
      observed_at: "now",
      corrected_at: null,
      verified_at: null,
      closed_at: null,
      updated_at: "now",
    };
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "list_ecc_cycles") return [cycle];
      if (command === "review_ecc_cycle") return { ...cycle, review_status: "approved", audit_reference: "ecc-review:ecc:run-1" };
      throw new Error(`unexpected command: ${command}`);
    });

    await useAppStore.getState().loadEccCycles();
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "list_ecc_cycles") return [cycle];
      if (command === "get_ecc_cycle") return cycle;
      if (command === "review_ecc_cycle") return { ...cycle, review_status: "approved", audit_reference: "ecc-review:ecc:run-1" };
      throw new Error(`unexpected command: ${command}`);
    });
    await useAppStore.getState().loadEccCycle("run-1");
    await useAppStore.getState().reviewEccCycle("ecc:run-1", "approve");

    expect(invoke).toHaveBeenCalledWith("list_ecc_cycles");
    expect(invoke).toHaveBeenCalledWith("get_ecc_cycle", { runId: "run-1" });
    expect(invoke).toHaveBeenCalledWith("review_ecc_cycle", { cycleId: "ecc:run-1", decision: "approve" });
    expect(useAppStore.getState().eccCycles["ecc:run-1"]?.review_status).toBe("approved");
  });

  it("projects an operator verdict only through the explicit adjudication command", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const undecided = eccCycle(1, {
      cycle_id: "ecc:run-1",
      run_id: "run-1",
      candidate_reference: "candidate:1",
      review_status: "pending",
      verdict: null,
      verdict_source: null,
      verdict_provenance: null,
    });
    const action = {
      run_id: "graph:run-9",
      action_id: "action-9",
      tool_name: "robot_control",
      reason: "operator observed the motion complete",
    };
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "adjudicate_ecc_cycle") {
        return {
          ...undecided,
          verdict: "operator_success",
          verdict_source: "operator",
          verdict_provenance: JSON.stringify([
            { run_id: "graph:run-9", action_id: "action-9", tool_name: "robot_control", ack_stage: null },
          ]),
        };
      }
      throw new Error(`unexpected command: ${command}`);
    });

    useAppStore.setState({ eccCycles: { "ecc:run-1": undecided } });
    await useAppStore
      .getState()
      .adjudicateEccCycle("ecc:run-1", action, true);

    // The verdict travels with the exact action identity, never a bare flag.
    expect(invoke).toHaveBeenCalledWith("adjudicate_ecc_cycle", {
      cycleId: "ecc:run-1",
      action,
      succeeded: true,
    });
    const projected = useAppStore.getState().eccCycles["ecc:run-1"];
    expect(projected?.verdict).toBe("operator_success");
    expect(projected?.verdict_source).toBe("operator");
    expect(JSON.parse(projected?.verdict_provenance ?? "[]")[0].action_id).toBe("action-9");
  });

  it("keeps an undecided cycle unknown instead of defaulting it to success", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const chatOnly = eccCycle(2, { cycle_id: "ecc:run-2", run_id: "run-2" });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "list_ecc_cycles") return [chatOnly];
      throw new Error(`unexpected command: ${command}`);
    });

    await useAppStore.getState().loadEccCycles();

    const projected = useAppStore.getState().eccCycles["ecc:run-2"];
    expect(projected?.verdict).toBeNull();
    expect(projected?.verdict_source).toBeNull();
  });

  it("loads provider capability limitations from the runtime projection", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(invoke).mockResolvedValue({
      providerName: "anthropic",
      model: "claude",
      generation: 2,
      snapshotFingerprint: "fp-provider",
      available: true,
      capabilities: {
        tools: true,
        streaming_tool_calls: false,
        model_discovery: true,
        structured_output: false,
        multimodal_input: false,
      },
      limitations: [{ capability: "streaming_tool_calls", state: "unavailable", reason: "durable non-streaming required" }],
    });

    await useAppStore.getState().loadProviderProjection();

    expect(useAppStore.getState().providerProjection?.capabilities.streaming_tool_calls).toBe(false);
    expect(useAppStore.getState().providerProjectionStatus).toBe("ready");
  });

  it("starts a durable run without sending an ACK", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "start_run") {
        return "run-1";
      }
      throw new Error(`unexpected command: ${command}`);
    });

    const started = await useAppStore.getState().sendMessage("hello");

    expect(started).toBe(true);
    expect(invoke).toHaveBeenCalledTimes(1);
  });

  it("dispatches a focused task with an explicit agent override", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "start_run") return "agent:run-1";
      throw new Error(`unexpected command: ${command}`);
    });

    await useAppStore.getState().dispatchToAgent("Inspect the memory boundary", "agent-planner");

    expect(invoke).toHaveBeenCalledWith("start_run", {
      threadId: "thread-1",
      requestId: expect.any(String),
      content: "Inspect the memory boundary",
      agentId: "agent-planner",
    });
    expect(useAppStore.getState().activeRunId).toBe("agent:run-1");
    expect(useAppStore.getState().messages[useAppStore.getState().messages.length - 1]).toEqual(expect.objectContaining({
      role: "user",
      content: "Inspect the memory boundary",
      threadId: "thread-1",
    }));
  });

  it("rejects a duplicate agent dispatch before starting another admission", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const admission = deferred<string>();
    vi.mocked(invoke).mockReturnValue(admission.promise);
    const first = useAppStore.getState().dispatchToAgent("Inspect memory", "agent-planner");
    const duplicate = useAppStore.getState().dispatchToAgent("Inspect again", "agent-planner")
      .then(() => null, (error: unknown) => error);
    expect(await useAppStore.getState().sendMessage("another request")).toBe(false);
    admission.resolve("agent:run-1");
    await first;
    expect(await duplicate).toBeInstanceOf(Error);
    expect(invoke).toHaveBeenCalledOnce();
    expect(useAppStore.getState().messages.filter((message) => message.role === "user")).toHaveLength(1);
  });

  it("keeps an uncertain dispatch identity and agent for an explicit retry", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const lostReply = new Error("reply lost");
    vi.mocked(invoke).mockRejectedValueOnce(lostReply).mockResolvedValue("agent:run-1");
    await expect(useAppStore.getState().dispatchToAgent("Inspect memory", "agent-planner")).rejects.toBe(lostReply);
    const original = vi.mocked(invoke).mock.calls[0]?.[1] as { requestId: string };
    expect(useAppStore.getState().pendingChatRequest).toEqual(expect.objectContaining({
      requestId: original.requestId, agentId: "agent-planner", mayExist: true,
    }));

    await expect(useAppStore.getState().dispatchToAgent("Inspect memory", "agent-reviewer")).rejects.toThrow();
    await expect(useAppStore.getState().dispatchToAgent("Changed task", "agent-planner")).rejects.toThrow();
    expect(await useAppStore.getState().sendMessage("Inspect memory")).toBe(false);
    expect(invoke).toHaveBeenCalledOnce();

    await useAppStore.getState().dispatchToAgent("Inspect memory", "agent-planner");
    expect(vi.mocked(invoke).mock.calls[1]?.[1]).toEqual(expect.objectContaining({
      requestId: original.requestId, agentId: "agent-planner",
    }));
    expect(useAppStore.getState().messages.filter((message) => message.role === "user")).toHaveLength(1);
    expect(useAppStore.getState().pendingChatRequest).toBeNull();
  });

  it("releases a definitely rejected dispatch identity for an edited task", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const rejected = { code: "busy", message: "runtime busy", retryable: true,
      recovery_required: false, request_not_admitted: true };
    vi.mocked(invoke).mockRejectedValueOnce(rejected).mockResolvedValue("agent:run-2");

    await expect(useAppStore.getState().dispatchToAgent("Inspect memory", "agent-planner")).rejects.toBe(rejected);
    const original = vi.mocked(invoke).mock.calls[0]?.[1] as { requestId: string };
    expect(useAppStore.getState().pendingChatRequest).toBeNull();
    expect(useAppStore.getState().messages.filter((message) => message.role === "user")).toHaveLength(0);

    await useAppStore.getState().dispatchToAgent("Edited task", "agent-reviewer");
    expect((vi.mocked(invoke).mock.calls[1]?.[1] as { requestId: string }).requestId).not.toBe(original.requestId);
  });

  it("allows a new thread dispatch while an admitted run continues in another thread", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(invoke).mockImplementation((command, args) => {
      if (command === "start_run") return Promise.resolve((args as { threadId: string }).threadId === "thread-1" ? "run-1" : "run-2");
      if (command === "get_history") return Promise.resolve([]);
      if (command === "get_context") return Promise.resolve(contextProjection());
      if (command === "get_latest_run_snapshot") return Promise.resolve(null);
      throw new Error(`unexpected command: ${command}`);
    });

    await useAppStore.getState().dispatchToAgent("First task", "agent-planner");
    expect(useAppStore.getState().isLoading).toBe(true);
    await useAppStore.getState().setActiveThread("thread-other");
    await useAppStore.getState().dispatchToAgent("Second task", "agent-reviewer");

    expect(useAppStore.getState().activeRunId).toBe("run-2");
    expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === "start_run")).toHaveLength(2);
    expect(invoke).toHaveBeenCalledWith("start_run", expect.objectContaining({
      threadId: "thread-other", agentId: "agent-reviewer", content: "Second task",
    }));
  });

  it("retries a pending chat created before agent overrides were recorded", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    useAppStore.setState({ pendingChatRequest: { threadId: "thread-1", requestId: "legacy-request",
      content: "Original task", inputParts: [], messageId: "legacy-user", mayExist: true } });
    vi.mocked(invoke).mockResolvedValue("run-legacy");

    expect(await useAppStore.getState().sendMessage("Original task")).toBe(true);
    expect(invoke).toHaveBeenCalledWith("start_run", expect.objectContaining({
      requestId: "legacy-request", agentId: null,
    }));
  });

  it.each([false, true])("does not install a late created dispatch thread after navigation (return to empty: %s)", async (returnToEmpty) => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    useAppStore.setState({ activeThreadId: null });
    const created = deferred<Thread>();
    vi.mocked(invoke).mockImplementation((command) => {
      if (command === "create_thread") return created.promise;
      if (command === "get_history") return Promise.resolve([]);
      if (command === "get_context") return Promise.resolve(contextProjection());
      if (command === "get_latest_run_snapshot") return Promise.resolve(null);
      if (command === "start_run") return Promise.resolve("late-run");
      throw new Error(`unexpected command: ${command}`);
    });
    const dispatched = useAppStore.getState().dispatchToAgent("Inspect memory", "agent-planner")
      .then(() => null, (error: unknown) => error);
    await useAppStore.getState().setActiveThread("thread-other");
    if (returnToEmpty) await useAppStore.getState().setActiveThread(null);

    created.resolve({ id: "late-created", title: "Inspect memory", messageCount: 0,
      createdAt: "2026-11-29T00:00:00Z", lastMessageAt: "2026-11-29T00:00:00Z", pinned: false, tags: [] });
    expect(await dispatched).toBeInstanceOf(Error);
    expect(useAppStore.getState().activeThreadId).toBe(returnToEmpty ? null : "thread-other");
    expect(useAppStore.getState().messages).toEqual([]);
    expect(useAppStore.getState().isLoading).toBe(false);
    expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === "start_run")).toHaveLength(0);
  });

  it.each([
    [false, false], [false, true], [true, false], [true, true],
  ])("does not project a late dispatch reply after navigation (return: %s, reject: %s)", async (returnToOrigin, reject) => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const admission = deferred<string>();
    vi.mocked(invoke).mockImplementation((command) => {
      if (command === "start_run") return admission.promise;
      if (command === "get_history") return Promise.resolve([]);
      if (command === "get_context") return Promise.resolve(contextProjection());
      if (command === "get_latest_run_snapshot") return Promise.resolve(null);
      throw new Error(`unexpected command: ${command}`);
    });
    const dispatched = useAppStore.getState().dispatchToAgent("Inspect memory", "agent-planner")
      .then(() => null, (error: unknown) => error);
    await useAppStore.getState().setActiveThread(null);
    if (returnToOrigin) await useAppStore.getState().setActiveThread("thread-1");
    const before = useAppStore.getState();

    if (reject) admission.reject(new Error("late failure"));
    else admission.resolve("late-run");
    await dispatched;

    const after = useAppStore.getState();
    expect(after.activeThreadId).toBe(before.activeThreadId);
    expect(after.messages).toEqual(before.messages);
    expect(after.activeRunId).toBeNull();
    expect(after.isLoading).toBe(false);
  });

  it.each(["completed", "cancelled", "failed"] as const)("does not reattach a dispatch after its %s event precedes admission", async (state) => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    const admission = deferred<string>();
    vi.mocked(invoke).mockReturnValue(admission.promise);
    const stop = await useAppStore.getState().initializeRuntimeEvents();
    try {
      const dispatched = useAppStore.getState().dispatchToAgent("Inspect memory", "agent-planner");
      const requestId = (vi.mocked(invoke).mock.calls[0]?.[1] as { requestId: string }).requestId;
      runtimeEventHandlers.get("runtime-event")?.({ payload: {
        ...runtimeSnapshot(1, { request_id: requestId, agent_id: "agent-planner", state }),
        kind: { type: state, ...(state === "completed" ? { message: { role: "assistant", content: "done" } } : {}) },
      } });
      expect(useAppStore.getState().isLoading).toBe(false);

      admission.resolve("run-1");
      await dispatched;
      expect(useAppStore.getState().activeRunId).toBeNull();
      expect(useAppStore.getState().isLoading).toBe(false);
    } finally { stop(); }
  });

  it("keeps a newer dispatch active when an earlier admission reply arrives last", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    const firstAdmission = deferred<string>();
    const secondAdmission = deferred<string>();
    vi.mocked(invoke).mockReturnValueOnce(firstAdmission.promise).mockReturnValueOnce(secondAdmission.promise);
    const stop = await useAppStore.getState().initializeRuntimeEvents();
    try {
      const first = useAppStore.getState().dispatchToAgent("First task", "agent-planner");
      const requestId = (vi.mocked(invoke).mock.calls[0]?.[1] as { requestId: string }).requestId;
      runtimeEventHandlers.get("runtime-event")?.({ payload: {
        ...runtimeSnapshot(1, { request_id: requestId, agent_id: "agent-planner", state: "completed" }),
        kind: { type: "completed", message: { role: "assistant", content: "done" } },
      } });
      const second = useAppStore.getState().dispatchToAgent("Second task", "agent-reviewer");
      secondAdmission.resolve("run-2");
      await second;
      firstAdmission.resolve("run-1");
      await first;

      expect(useAppStore.getState().activeRunId).toBe("run-2");
      expect(useAppStore.getState().isLoading).toBe(true);
    } finally { stop(); }
  });

  it.each((["accepted", "completed", "cancelled", "failed"] as const).flatMap((state) =>
    [false, true].flatMap((agentOverride) => [false, true].map((snapshot) => ({ state, agentOverride, snapshot }))),
  ))("accepts canonical $state evidence before a lost admission reply (agent: $agentOverride, snapshot: $snapshot)", async ({ state, agentOverride, snapshot }) => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    const admission = deferred<string>();
    vi.mocked(invoke).mockReturnValue(admission.promise);
    const stop = await useAppStore.getState().initializeRuntimeEvents();
    try {
      const started = agentOverride
        ? useAppStore.getState().dispatchToAgent("Inspect memory", "agent-planner").then(() => true, () => false)
        : useAppStore.getState().sendMessage("Inspect memory");
      const requestId = (vi.mocked(invoke).mock.calls[0]?.[1] as { requestId: string }).requestId;
      const observed = runtimeSnapshot(1, { request_id: requestId,
        agent_id: agentOverride ? "agent-planner" : "default-agent", state });
      runtimeEventHandlers.get("runtime-event")?.({ payload: {
        ...observed,
        kind: snapshot ? { type: "snapshot", snapshot: observed }
          : { type: state, ...(state === "completed" ? { message: { role: "assistant", content: "done" } } : {}) },
      } });
      const projected = useAppStore.getState();
      expect(projected.pendingChatRequest).toBeNull();

      admission.reject(new Error("admission reply lost after event"));
      expect(await started).toBe(true);
      expect(useAppStore.getState().messages).toEqual(projected.messages);
      expect(useAppStore.getState().activeRunId).toBe(projected.activeRunId);
      expect(useAppStore.getState().isLoading).toBe(projected.isLoading);
      expect(invoke).toHaveBeenCalledOnce();
    } finally { stop(); }
  });

  it("does not infer admission from a missing pending draft without matching backend evidence", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const admission = deferred<string>();
    vi.mocked(invoke).mockReturnValue(admission.promise);
    const started = useAppStore.getState().dispatchToAgent("Inspect memory", "agent-planner")
      .then(() => null, (error: unknown) => error);
    useAppStore.setState({ pendingChatRequest: null, isLoading: false });
    const failure = new Error("unknown admission");

    admission.reject(failure);
    expect(await started).toBe(failure);
    expect(invoke).toHaveBeenCalledOnce();
  });

  it.each(["unrelated request", "run identity collision"])("does not settle admission from an ignored %s event", async (reason) => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    const admission = deferred<string>();
    vi.mocked(invoke).mockReturnValue(admission.promise);
    const stop = await useAppStore.getState().initializeRuntimeEvents();
    try {
      const started = useAppStore.getState().dispatchToAgent("Inspect memory", "agent-planner")
        .then(() => null, (error: unknown) => error);
      const pending = useAppStore.getState().pendingChatRequest;
      const requestId = (vi.mocked(invoke).mock.calls[0]?.[1] as { requestId: string }).requestId;
      if (reason === "run identity collision") {
        useAppStore.setState({ runs: { "run-1": runtimeSnapshot(1, { request_id: "different-request" }) } });
      }
      runtimeEventHandlers.get("runtime-event")?.({ payload: {
        ...runtimeSnapshot(2, { request_id: reason === "unrelated request" ? "different-request" : requestId,
          state: "completed", agent_id: "agent-planner" }),
        kind: { type: "completed", message: { role: "assistant", content: "another request" } },
      } });
      expect(useAppStore.getState().pendingChatRequest).toBe(pending);

      const failure = new Error("unconfirmed admission");
      admission.reject(failure);
      expect(await started).toBe(failure);
      expect(useAppStore.getState().pendingChatRequest?.requestId).toBe(requestId);
    } finally { stop(); }
  });

  it.each(["event", "native reply"])("shares canonical admission evidence across an explicit retry and its earlier in-flight call (%s)", async (evidence) => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    const originalAdmission = deferred<string>();
    const retryAdmission = deferred<string>();
    let starts = 0;
    vi.mocked(invoke).mockImplementation((command) => {
      if (command === "start_run") return ++starts === 1 ? originalAdmission.promise : retryAdmission.promise;
      if (command === "get_history") return Promise.resolve([]);
      if (command === "get_context") return Promise.resolve(contextProjection());
      if (command === "get_latest_run_snapshot") return Promise.resolve(null);
      throw new Error(`unexpected command: ${command}`);
    });
    const stop = await useAppStore.getState().initializeRuntimeEvents();
    try {
      const original = useAppStore.getState().dispatchToAgent("Inspect memory", "agent-planner")
        .then(() => true, () => false);
      const requestId = (vi.mocked(invoke).mock.calls[0]?.[1] as { requestId: string }).requestId;
      await useAppStore.getState().setActiveThread(null);
      await useAppStore.getState().setActiveThread("thread-1");
      const retry = useAppStore.getState().dispatchToAgent("Inspect memory", "agent-planner")
        .then(() => true, () => false);
      if (evidence === "event") {
        runtimeEventHandlers.get("runtime-event")?.({ payload: {
          ...runtimeSnapshot(1, { request_id: requestId, state: "completed", agent_id: "agent-planner" }),
          kind: { type: "completed", message: { role: "assistant", content: "done" } },
        } });
      } else {
        retryAdmission.resolve("run-1");
        expect(await retry).toBe(true);
      }
      const canonicalMessages = useAppStore.getState().messages;
      originalAdmission.reject(new Error("original reply lost"));
      if (evidence === "event") retryAdmission.reject(new Error("retry reply lost"));

      expect(await original).toBe(true);
      expect(await retry).toBe(true);
      expect(useAppStore.getState().messages).toEqual(canonicalMessages);
      expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === "start_run")).toEqual([
        ["start_run", expect.objectContaining({ requestId })],
        ["start_run", expect.objectContaining({ requestId })],
      ]);
    } finally { stop(); }
  });

  it("routes image input through the canonical multimodal start command", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "start_multimodal_run") return "run-image-1";
      throw new Error(`unexpected command: ${command}`);
    });

    const inputParts = [{
      type: "image_base64" as const,
      media_type: "image/png",
      data: "AQID",
      detail: "auto" as const,
    }];
    const started = await useAppStore.getState().sendMessage("Describe this", inputParts);

    expect(started).toBe(true);
    expect(invoke).toHaveBeenCalledWith("start_multimodal_run", {
      threadId: "thread-1",
      requestId: expect.any(String),
      content: "Describe this",
      agentId: null,
      inputParts,
    });
    const messages = useAppStore.getState().messages;
    expect(messages[messages.length - 1]).toEqual(expect.objectContaining({ inputParts }));
  });

  it("requests durable history when a runtime event sequence has a gap", async () => {
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    vi.mocked(invoke).mockResolvedValue(runtimeSnapshot(3, {
      messages: [{ role: "assistant", content: "recovered" }],
    }));

    await useAppStore.getState().initializeRuntimeEvents();
    const runtimeHandler = runtimeEventHandlers.get("runtime-event");
    const base = { thread_id: "thread-1", request_id: "request-1", trace_id: "trace-1", run_id: "run-1", agent_id: "default-agent", snapshot_fingerprint: "fp-1" };
    runtimeHandler?.({
      payload: { ...base, sequence: 1, state: "running", kind: { type: "token", content: "a" } },
    });
    runtimeHandler?.({
      payload: { ...base, sequence: 3, state: "running", kind: { type: "token", content: "c" } },
    });
    await Promise.resolve();

    expect(invoke).toHaveBeenCalledWith("get_run_snapshot", { runId: "run-1" });
    await vi.waitFor(() => {
      expect(useAppStore.getState().messages).toContainEqual(
        expect.objectContaining({ id: "run-1", role: "assistant", content: "recovered" }),
      );
    });
    expect(useAppStore.getState().runs["run-1"]?.sequence).toBe(3);
  });

  it("requests a snapshot when the first observed event starts after sequence one", async () => {
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    vi.mocked(invoke).mockResolvedValue(runtimeSnapshot(3));

    const stop = await useAppStore.getState().initializeRuntimeEvents();
    const runtimeHandler = runtimeEventHandlers.get("runtime-event");
    const base = {
      thread_id: "thread-1",
      request_id: "request-1",
      trace_id: "trace-1",
      run_id: "run-1",
      agent_id: "default-agent",
      snapshot_fingerprint: "fp-1",
    };
    runtimeHandler?.({
      payload: { ...base, sequence: 3, state: "running", kind: { type: "started" } },
    });
    await Promise.resolve();

    expect(invoke).toHaveBeenCalledWith("get_run_snapshot", { runId: "run-1" });
    stop();
  });

  it("deduplicates repeated gap recovery and bounds unique pending snapshot runs", async () => {
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    const snapshotRequests: Array<{
      runId: string;
      pending: ReturnType<typeof deferred<RunSnapshot>>;
    }> = [];
    let inFlight = 0;
    let peakInFlight = 0;
    vi.mocked(invoke).mockImplementation((_command, args) => {
      const runId = (args as { runId?: string } | undefined)?.runId ?? "unknown";
      const pending = deferred<RunSnapshot>();
      snapshotRequests.push({ runId, pending });
      inFlight += 1;
      peakInFlight = Math.max(peakInFlight, inFlight);
      void pending.promise.then(
        () => { inFlight -= 1; },
        () => { inFlight -= 1; },
      );
      return pending.promise;
    });

    const stop = await useAppStore.getState().initializeRuntimeEvents();
    const runtimeHandler = runtimeEventHandlers.get("runtime-event");
    for (let index = 0; index < MAX_PENDING_RUNTIME_RUNS + 44; index += 1) {
      const runId = `run-bounded-${index}`;
      const base = {
        thread_id: "thread-1",
        request_id: `request-${index}`,
        trace_id: `trace-${index}`,
        run_id: runId,
        agent_id: "default-agent",
        snapshot_fingerprint: `fp-${index}`,
      };
      runtimeHandler?.({
        payload: { ...base, sequence: 1, state: "running", kind: { type: "started" } },
      });
      runtimeHandler?.({
        payload: { ...base, sequence: 3, state: "running", kind: { type: "started" } },
      });
    }

    expect(snapshotRequests).toHaveLength(MAX_SNAPSHOT_RESYNC_IN_FLIGHT);
    expect(peakInFlight).toBeLessThanOrEqual(MAX_SNAPSHOT_RESYNC_IN_FLIGHT);
    expect(Object.keys(useAppStore.getState().runs)).toHaveLength(MAX_PENDING_RUNTIME_RUNS);

    const repeatedBase = {
      thread_id: "thread-1",
      request_id: "request-0",
      trace_id: "trace-0",
      run_id: "run-bounded-0",
      agent_id: "default-agent",
      snapshot_fingerprint: "fp-0",
    };
    runtimeHandler?.({
      payload: {
        ...repeatedBase,
        sequence: 4,
        state: "running",
        kind: { type: "token", content: "x".repeat(MAX_TOKEN_ACCUMULATOR_BYTES + 1) },
      },
    });
    runtimeHandler?.({
      payload: { ...repeatedBase, sequence: 6, state: "running", kind: { type: "started" } },
    });
    expect(snapshotRequests).toHaveLength(MAX_SNAPSHOT_RESYNC_IN_FLIGHT);
    expect(Object.keys(useAppStore.getState().runs)).toHaveLength(MAX_PENDING_RUNTIME_RUNS);

    for (let start = 0; start < MAX_PENDING_RUNTIME_RUNS; start += MAX_SNAPSHOT_RESYNC_IN_FLIGHT) {
      const end = start + MAX_SNAPSHOT_RESYNC_IN_FLIGHT;
      while (snapshotRequests.length < end) {
        await new Promise<void>((resolve) => setTimeout(resolve, 0));
      }
      for (const request of snapshotRequests.slice(start, end)) {
        request.pending.resolve(runtimeSnapshot(1, { run_id: request.runId }));
      }
      await new Promise<void>((resolve) => setTimeout(resolve, 0));
    }

    expect(snapshotRequests).toHaveLength(MAX_PENDING_RUNTIME_RUNS);
    expect(inFlight).toBe(0);

    stop();
  });

  it("ignores stale or identity-mismatched runtime snapshots", async () => {
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    vi.mocked(invoke).mockResolvedValue(runtimeSnapshot(2));

    await useAppStore.getState().initializeRuntimeEvents();
    const runtimeHandler = runtimeEventHandlers.get("runtime-event");
    const base = {
      thread_id: "thread-1",
      request_id: "request-1",
      trace_id: "trace-1",
      run_id: "run-1",
      agent_id: "default-agent",
      snapshot_fingerprint: "fp-1",
    };
    runtimeHandler?.({
      payload: { ...base, sequence: 2, state: "running", kind: { type: "token", content: "ok" } },
    });

    runtimeHandler?.({
      payload: {
        ...base,
        sequence: 1,
        state: "running",
        kind: {
          type: "snapshot",
          snapshot: {
            ...base,
            sequence: 1,
            state: "running",
            messages: [],
            pending_action: null,
            error: null,
            recovery_required: false,
            ack_required: false,
          },
        },
      },
    });
    runtimeHandler?.({
      payload: {
        ...base,
        request_id: "other-request",
        sequence: 99,
        state: "completed",
        kind: {
          type: "snapshot",
          snapshot: {
            ...base,
            request_id: "other-request",
            sequence: 99,
            state: "completed",
            messages: [{ role: "assistant", content: "wrong run" }],
            pending_action: null,
            error: null,
            recovery_required: false,
            ack_required: false,
          },
        },
      },
    });

    expect(useAppStore.getState().runs["run-1"]).toEqual(
      expect.objectContaining({ request_id: "request-1", sequence: 2 }),
    );
  });

  it("does not let an older lifecycle snapshot overwrite a newer runtime event", async () => {
    const previousRaf = Object.getOwnPropertyDescriptor(window, "requestAnimationFrame");
    const previousCancelRaf = Object.getOwnPropertyDescriptor(window, "cancelAnimationFrame");
    const frames = new Map<number, FrameRequestCallback>();
    Object.defineProperty(window, "requestAnimationFrame", {
      configurable: true,
      value: (callback: FrameRequestCallback) => {
        frames.set(1, callback);
        return 1;
      },
    });
    Object.defineProperty(window, "cancelAnimationFrame", {
      configurable: true,
      value: (id: number) => frames.delete(id),
    });
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    const lifecycle = deferred<{ active_runs: RunSnapshot[] }>();
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_runtime_lifecycle") return lifecycle.promise;
      if (command === "get_run_snapshot") return runtimeSnapshot(1);
      throw new Error(`unexpected command: ${command}`);
    });

    let stop: (() => void) | undefined;
    try {
      stop = await useAppStore.getState().initializeRuntimeEvents();
      const refresh = useAppStore.getState().loadRuntimeLifecycle();
      runtimeEventHandlers.get("runtime-event")?.({
        payload: {
          thread_id: "thread-1",
          request_id: "request-1",
          trace_id: "trace-1",
          run_id: "run-1",
          agent_id: "default-agent",
          sequence: 2,
          snapshot_fingerprint: "fp-1",
          state: "running",
          kind: { type: "token", content: "new" },
        },
      });

      const frame = frames.get(1);
      frames.delete(1);
      frame?.(0);

      lifecycle.resolve({ active_runs: [runtimeSnapshot(1)] });
      await refresh;

      expect(useAppStore.getState().runs["run-1"]).toEqual(
        expect.objectContaining({ sequence: 2 }),
      );
      expect(useAppStore.getState().messages).toEqual([
        expect.objectContaining({ id: "run-1", content: "new" }),
      ]);
    } finally {
      stop?.();
      if (previousRaf) {
        Object.defineProperty(window, "requestAnimationFrame", previousRaf);
      } else {
        Reflect.deleteProperty(window, "requestAnimationFrame");
      }
      if (previousCancelRaf) {
        Object.defineProperty(window, "cancelAnimationFrame", previousCancelRaf);
      } else {
        Reflect.deleteProperty(window, "cancelAnimationFrame");
      }
    }
  });

  it("keeps a buffered token visible when lifecycle hydration reaches the same sequence", async () => {
    const previousRaf = Object.getOwnPropertyDescriptor(window, "requestAnimationFrame");
    const previousCancelRaf = Object.getOwnPropertyDescriptor(window, "cancelAnimationFrame");
    const frames = new Map<number, FrameRequestCallback>();
    Object.defineProperty(window, "requestAnimationFrame", {
      configurable: true,
      value: (callback: FrameRequestCallback) => {
        frames.set(1, callback);
        return 1;
      },
    });
    Object.defineProperty(window, "cancelAnimationFrame", {
      configurable: true,
      value: (id: number) => frames.delete(id),
    });
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    const lifecycle = deferred<{ active_runs: RunSnapshot[] }>();
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_runtime_lifecycle") return lifecycle.promise;
      if (command === "get_run_snapshot") return runtimeSnapshot(2);
      throw new Error(`unexpected command: ${command}`);
    });
    let stop: (() => void) | undefined;

    try {
      stop = await useAppStore.getState().initializeRuntimeEvents();
      const refresh = useAppStore.getState().loadRuntimeLifecycle();
      runtimeEventHandlers.get("runtime-event")?.({
        payload: {
          thread_id: "thread-1",
          request_id: "request-1",
          trace_id: "trace-1",
          run_id: "run-1",
          agent_id: "default-agent",
          sequence: 2,
          snapshot_fingerprint: "fp-1",
          state: "running",
          kind: { type: "token", content: "new" },
        },
      });
      lifecycle.resolve({ active_runs: [runtimeSnapshot(2)] });
      await refresh;

      const frame = frames.get(1);
      frames.delete(1);
      frame?.(0);

      expect(useAppStore.getState().runs["run-1"]).toEqual(expect.objectContaining({ sequence: 2 }));
      expect(useAppStore.getState().messages).toEqual([
        expect.objectContaining({ id: "run-1", content: "new" }),
      ]);
    } finally {
      stop?.();
      if (previousRaf) {
        Object.defineProperty(window, "requestAnimationFrame", previousRaf);
      } else {
        Reflect.deleteProperty(window, "requestAnimationFrame");
      }
      if (previousCancelRaf) {
        Object.defineProperty(window, "cancelAnimationFrame", previousCancelRaf);
      } else {
        Reflect.deleteProperty(window, "cancelAnimationFrame");
      }
    }
  });

  it("rejects a delayed runtime event after a newer lifecycle snapshot", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    vi.mocked(invoke).mockResolvedValue({ active_runs: [runtimeSnapshot(5)] });

    await useAppStore.getState().initializeRuntimeEvents();
    await useAppStore.getState().loadRuntimeLifecycle();
    runtimeEventHandlers.get("runtime-event")?.({
      payload: {
        thread_id: "thread-1",
        request_id: "request-1",
        trace_id: "trace-1",
        run_id: "run-1",
        agent_id: "default-agent",
        sequence: 4,
        snapshot_fingerprint: "fp-1",
        state: "running",
        kind: { type: "token", content: "stale" },
      },
    });

    expect(useAppStore.getState().runs["run-1"]).toEqual(
      expect.objectContaining({ sequence: 5 }),
    );
    expect(useAppStore.getState().messages).toEqual([]);
  });

  it("keeps the latest lifecycle response when refreshes resolve out of order", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const first = deferred<{ active_runs: RunSnapshot[] }>();
    const second = deferred<{ active_runs: RunSnapshot[] }>();
    let lifecycleCalls = 0;
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command !== "get_runtime_lifecycle") throw new Error(`unexpected command: ${command}`);
      lifecycleCalls += 1;
      return lifecycleCalls === 1 ? first.promise : second.promise;
    });

    const firstRefresh = useAppStore.getState().loadRuntimeLifecycle();
    const secondRefresh = useAppStore.getState().loadRuntimeLifecycle();
    second.resolve({ active_runs: [runtimeSnapshot(4)] });
    await secondRefresh;
    first.resolve({ active_runs: [runtimeSnapshot(3)] });
    await firstRefresh;

    expect(useAppStore.getState().runs["run-1"]).toEqual(
      expect.objectContaining({ sequence: 4 }),
    );
    expect(useAppStore.getState().runtimeLifecycleStatus).toBe("ready");
    expect(useAppStore.getState().runtimeLifecycleError).toBeNull();
  });

  it.each([false, true])("keeps the latest task refresh when an older request settles last (reject: %s)", async (reject) => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const older = deferred<TaskInfo[]>();
    const newer = deferred<TaskInfo[]>();
    vi.mocked(invoke).mockReturnValueOnce(older.promise).mockReturnValueOnce(newer.promise);
    const olderRefresh = useAppStore.getState().loadTasks();
    const newerRefresh = useAppStore.getState().loadTasks();
    const currentTasks: TaskInfo[] = [{ id: "run-new", taskType: "agent_run", status: "running",
      durationMs: null, agentId: "agent-reviewer", description: "Current task" }];
    newer.resolve(currentTasks);
    await newerRefresh;

    if (reject) older.reject(new Error("old projection failure"));
    else older.resolve([]);
    await olderRefresh;

    expect(useAppStore.getState().tasks).toEqual(currentTasks);
    expect(useAppStore.getState().tasksStatus).toBe("ready");
    expect(useAppStore.getState().tasksError).toBeNull();
  });

  it("ignores stale lifecycle errors after a newer refresh succeeds", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const stale = deferred<{ active_runs: RunSnapshot[] }>();
    const latest = deferred<{ active_runs: RunSnapshot[] }>();
    let lifecycleCalls = 0;
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command !== "get_runtime_lifecycle") throw new Error(`unexpected command: ${command}`);
      lifecycleCalls += 1;
      return lifecycleCalls === 1 ? stale.promise : latest.promise;
    });

    const staleRefresh = useAppStore.getState().loadRuntimeLifecycle();
    const latestRefresh = useAppStore.getState().loadRuntimeLifecycle();
    latest.resolve({ active_runs: [runtimeSnapshot(6)] });
    await latestRefresh;
    stale.reject(new Error("stale lifecycle failure"));
    await staleRefresh;

    expect(useAppStore.getState().runs["run-1"]).toEqual(
      expect.objectContaining({ sequence: 6 }),
    );
    expect(useAppStore.getState().runtimeLifecycleStatus).toBe("ready");
    expect(useAppStore.getState().runtimeLifecycleError).toBeNull();
  });

  it("removes completed runs omitted by an active-only lifecycle response", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_runtime_lifecycle") return { active_runs: [] };
      if (command === "get_run_snapshot") {
        return runtimeSnapshot(2, {
          state: "completed",
          messages: [{ role: "assistant", content: "done" }],
        });
      }
      throw new Error(`unexpected command: ${command}`);
    });

    await useAppStore.getState().initializeRuntimeEvents();
    runtimeEventHandlers.get("runtime-event")?.({
      payload: {
        thread_id: "thread-1",
        request_id: "request-1",
        trace_id: "trace-1",
        run_id: "run-1",
        agent_id: "default-agent",
        sequence: 2,
        snapshot_fingerprint: "fp-1",
        state: "completed",
        kind: { type: "completed", message: { role: "assistant", content: "done" } },
      },
    });
    await useAppStore.getState().loadRuntimeLifecycle();

    expect(useAppStore.getState().runs["run-1"]).toBeUndefined();
  });

  it("keeps an asynchronous run failure visible after removing its terminal run projection", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });

    await useAppStore.getState().initializeRuntimeEvents();
    const failure = {
      thread_id: "thread-1",
      request_id: "request-1",
      trace_id: "trace-1",
      run_id: "run-1",
      agent_id: "default-agent",
      sequence: 1,
      snapshot_fingerprint: "fp-1",
      state: "failed",
      kind: {
        type: "failed",
        error: {
          code: "provider",
          message: "provider connection timed out",
          retryable: true,
          recovery_required: false,
        },
      },
    };
    runtimeEventHandlers.get("runtime-event")?.({ payload: failure });
    runtimeEventHandlers.get("runtime-event")?.({ payload: failure });

    const state = useAppStore.getState();
    expect(state.runs["run-1"]).toBeUndefined();
    expect(state.isLoading).toBe(false);
    const failureMessage = state.messages.find((message) => message.id === "run-1:error");
    expect(failureMessage).toEqual(expect.objectContaining({ role: "system" }));
    // Only the core error text is repeated; the GUI does not invent a retry
    // promise beyond the durable `retryable` classification.
    expect(failureMessage?.content).toContain("provider connection timed out");
    expect(failureMessage?.content).not.toContain("You can retry");
    // No locally generated timestamp: the durable event carries none.
    expect(failureMessage?.timestamp).toBeNull();
  });

  it("does not fabricate wall-clock timestamps for backend-authored assistant messages", async () => {
    const previousRaf = Object.getOwnPropertyDescriptor(window, "requestAnimationFrame");
    const previousCancelRaf = Object.getOwnPropertyDescriptor(window, "cancelAnimationFrame");
    const frames = new Map<number, FrameRequestCallback>();
    Object.defineProperty(window, "requestAnimationFrame", {
      configurable: true,
      value: (callback: FrameRequestCallback) => {
        frames.set(1, callback);
        return 1;
      },
    });
    Object.defineProperty(window, "cancelAnimationFrame", {
      configurable: true,
      value: (id: number) => frames.delete(id),
    });
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_run_snapshot") return runtimeSnapshot(2);
      throw new Error(`unexpected command: ${command}`);
    });

    let stop: (() => void) | undefined;
    try {
      stop = await useAppStore.getState().initializeRuntimeEvents();
      const runtimeHandler = runtimeEventHandlers.get("runtime-event");
      const base = {
        thread_id: "thread-1",
        request_id: "request-1",
        trace_id: "trace-1",
        run_id: "run-1",
        agent_id: "default-agent",
        snapshot_fingerprint: "fp-1",
      };
      runtimeHandler?.({
        payload: { ...base, sequence: 1, state: "running", kind: { type: "token", content: "streamed" } },
      });
      const frame = frames.get(1);
      frames.delete(1);
      frame?.(0);

      // Token projection: the durable stream carries no wall-clock stamp, and a
      // locally generated one would vanish on reload while durable history
      // replays as null.
      expect(useAppStore.getState().messages[0]).toEqual(
        expect.objectContaining({ id: "run-1", content: "streamed", timestamp: null }),
      );

      runtimeHandler?.({
        payload: {
          ...base,
          sequence: 2,
          state: "completed",
          kind: { type: "completed", message: { role: "assistant", content: "streamed" } },
        },
      });

      // Completion projection: same assistant message, same null invariant.
      expect(useAppStore.getState().messages[0]).toEqual(
        expect.objectContaining({ id: "run-1", content: "streamed", timestamp: null }),
      );
    } finally {
      stop?.();
      if (previousRaf) {
        Object.defineProperty(window, "requestAnimationFrame", previousRaf);
      } else {
        Reflect.deleteProperty(window, "requestAnimationFrame");
      }
      if (previousCancelRaf) {
        Object.defineProperty(window, "cancelAnimationFrame", previousCancelRaf);
      } else {
        Reflect.deleteProperty(window, "cancelAnimationFrame");
      }
    }
  });

  it("keeps completed-pending-ack runs in the ACK projection after hydration", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(invoke).mockResolvedValue({
      active_runs: [],
      ack_pending_runs: [runtimeSnapshot(3, {
        state: "completed_pending_ack",
        ack_required: true,
      })],
    });

    await useAppStore.getState().loadRuntimeLifecycle();

    expect(useAppStore.getState().runs["run-1"]).toEqual(
      expect.objectContaining({ state: "completed_pending_ack", ack_required: true }),
    );
    expect(useAppStore.getState().runtimeLifecycleStatus).toBe("ready");
  });

  it("removes an acknowledged receipt when the durable ACK projection is empty", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    useAppStore.setState({
      runs: {
        "run-1": runtimeSnapshot(3, {
          state: "completed_pending_ack",
          ack_required: true,
        }),
      },
      activeRunId: "run-1",
      streamingMessageId: "run-1",
    });
    vi.mocked(invoke).mockResolvedValue({ active_runs: [], ack_pending_runs: [] });

    await useAppStore.getState().loadRuntimeLifecycle();

    expect(useAppStore.getState().runs["run-1"]).toBeUndefined();
    expect(useAppStore.getState().activeRunId).toBeNull();
    expect(useAppStore.getState().streamingMessageId).toBeNull();
  });

  it("keeps recovery-required projection visible across lifecycle hydration", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_run_snapshot") return runtimeSnapshot(4, { state: "recovery_required" });
      if (command === "get_runtime_lifecycle") {
        return {
          active_runs: [runtimeSnapshot(4, {
            state: "recovery_required",
            recovery_required: true,
            pending_action: { run_id: "run-1", action_id: "action-1", tool_name: "robot_control", reason: "device acknowledgement is unknown" },
          })],
        };
      }
      throw new Error(`unexpected command: ${command}`);
    });
    await useAppStore.getState().initializeRuntimeEvents();
    runtimeEventHandlers.get("runtime-event")?.({
      payload: {
        thread_id: "thread-1",
        request_id: "request-1",
        trace_id: "trace-1",
        run_id: "run-1",
        agent_id: "default-agent",
        sequence: 4,
        snapshot_fingerprint: "fp-1",
        state: "recovery_required",
        kind: {
          type: "recovery_required",
          pending_action: {
            run_id: "run-1",
            action_id: "action-1",
            tool_name: "robot_control",
            reason: "device acknowledgement is unknown",
          },
        },
      },
    });
    await useAppStore.getState().loadRuntimeLifecycle();

    expect(useAppStore.getState().runs["run-1"]).toEqual(expect.objectContaining({
      state: "recovery_required",
      recovery_required: true,
      pending_action: expect.objectContaining({ action_id: "action-1" }),
    }));
    expect(useAppStore.getState().isLoading).toBe(false);
  });

  it("reports durable lifecycle errors without replacing the last run projection with empty data", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const recovery = runtimeSnapshot(2, { state: "recovery_required", recovery_required: true });
    useAppStore.setState({ runs: { [recovery.run_id]: recovery } });
    vi.mocked(invoke).mockRejectedValue(new Error("sqlite read failed"));

    await expect(useAppStore.getState().loadRuntimeLifecycle()).rejects.toThrow("sqlite read failed");

    expect(useAppStore.getState().runtimeLifecycleStatus).toBe("error");
    expect(useAppStore.getState().runtimeLifecycleError).toContain("sqlite read failed");
    expect(useAppStore.getState().runs[recovery.run_id]).toEqual(recovery);
  });

  it("preserves optional robot confirmation details without copying snapshot messages", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(invoke).mockResolvedValue({
      active_runs: [runtimeSnapshot(2, {
        messages: [{ role: "assistant", content: "private response" }],
        state: "waiting_confirmation",
        pending_action: {
          run_id: "run-1",
          action_id: "action-robot",
          tool_name: "robot_control",
          reason: "operator confirmation required",
          robot: {
            device_id: "robot-1",
            assurance_mode: "guarded",
            speed_mm_s: 120,
            duration_ms: 500,
          },
        },
      })],
    });

    await useAppStore.getState().loadRuntimeLifecycle();

    expect(useAppStore.getState().runs["run-1"]).toEqual(expect.objectContaining({
      messages: [],
      pending_action: expect.objectContaining({
        robot: expect.objectContaining({ device_id: "robot-1", assurance_mode: "guarded" }),
      }),
    }));
  });

  it("uses the store sequence for gap compensation after lifecycle hydration", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_runtime_lifecycle") return { active_runs: [runtimeSnapshot(5)] };
      if (command === "get_run_snapshot") return runtimeSnapshot(7);
      throw new Error(`unexpected command: ${command}`);
    });

    await useAppStore.getState().initializeRuntimeEvents();
    await useAppStore.getState().loadRuntimeLifecycle();
    runtimeEventHandlers.get("runtime-event")?.({
      payload: {
        thread_id: "thread-1",
        request_id: "request-1",
        trace_id: "trace-1",
        run_id: "run-1",
        agent_id: "default-agent",
        sequence: 7,
        snapshot_fingerprint: "fp-1",
        state: "running",
        kind: { type: "token", content: "latest" },
      },
    });
    await Promise.resolve();
    await Promise.resolve();

    expect(invoke).toHaveBeenCalledWith("get_run_snapshot", { runId: "run-1" });
  });

  it("flushes at the byte threshold and resyncs the durable response after token overflow", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(listen).mockImplementation(async (event, handler) => {
      runtimeEventHandlers.set(event, handler as (runtimeEvent: RuntimeEvent) => void);
      return () => {};
    });
    const durableSnapshot = deferred<RunSnapshot>();
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_run_snapshot") return durableSnapshot.promise;
      throw new Error(`unexpected command: ${command}`);
    });

    await useAppStore.getState().initializeRuntimeEvents();
    const runtimeHandler = runtimeEventHandlers.get("runtime-event");
    const base = { thread_id: "thread-1", request_id: "request-1", trace_id: "trace-1", run_id: "run-1", agent_id: "default-agent", snapshot_fingerprint: "fp-1" };
    const fullResponse = "x".repeat(MAX_TOKEN_ACCUMULATOR_BYTES + TOKEN_FLUSH_THRESHOLD_BYTES);
    runtimeHandler?.({ payload: { ...base, sequence: 1, state: "running", kind: { type: "token", content: fullResponse } } });

    expect(useAppStore.getState().messages[0]?.content).toHaveLength(MAX_TOKEN_ACCUMULATOR_BYTES);
    expect(invoke).toHaveBeenCalledWith("get_run_snapshot", { runId: "run-1" });

    durableSnapshot.resolve(runtimeSnapshot(2, {
      messages: [{ role: "assistant", content: fullResponse }],
    }));
    await new Promise((resolve) => setTimeout(resolve, 0));

    expect(useAppStore.getState().messages[0]?.content).toBe(fullResponse);
    expect(useAppStore.getState().runs["run-1"]?.messages).toEqual([]);
  });

  it("does not duplicate a durable completion returned after runtime events", async () => {
    useAppStore.setState({
      messages: [
        { id: "run-1", role: "assistant", content: "done", timestamp: "now", threadId: "thread-1" },
      ],
    });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "start_run") {
        return "run-1";
      }
      throw new Error(`unexpected command: ${command}`);
    });

    await useAppStore.getState().sendMessage("hello");

    expect(useAppStore.getState().messages.filter((message) => message.role === "assistant")).toHaveLength(1);
  });

  it("routes run controls through the canonical durable command payloads", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { value: {}, configurable: true });
    useAppStore.setState({
      runs: {
        "run-1": {
          thread_id: "thread-1",
          request_id: "request-1",
          run_id: "run-1",
          trace_id: "trace-1",
          agent_id: "default-agent",
          snapshot_fingerprint: "fp-1",
          state: "running",
          sequence: 2,
          messages: [],
          pending_action: null,
          error: null,
          recovery_required: false,
          ack_required: false,
          ecc: null,
        },
      },
    });
    vi.mocked(invoke).mockResolvedValue(undefined);

    await useAppStore.getState().cancelRun("run-1");
    await useAppStore.getState().resumeRun("run-1", true);
    await useAppStore.getState().acknowledgeRun("run-1");

    expect(invoke).toHaveBeenNthCalledWith(1, "cancel_run", {
      runId: "run-1",
      requestId: "request-1",
      reason: "cancelled by user",
    });
    expect(invoke).toHaveBeenNthCalledWith(2, "resume_run", {
      runId: "run-1",
      requestId: "request-1",
      approved: true,
    });
    expect(invoke).toHaveBeenNthCalledWith(3, "acknowledge_run", {
      runId: "run-1",
      requestId: "request-1",
    });
  });

  it("refuses to send run controls without a durable request identity", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { value: {}, configurable: true });
    vi.mocked(invoke).mockResolvedValue(undefined);

    // Without a projected run there is no durable request id to assert
    // against, so the command must fail closed instead of invoking with an
    // absent identity.
    await expect(useAppStore.getState().cancelRun("run-missing")).rejects.toThrow();
    await expect(useAppStore.getState().acknowledgeRun("run-missing")).rejects.toThrow();

    expect(invoke).not.toHaveBeenCalled();
  });

  it("removes the local ACK projection only after durable acknowledgement succeeds", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { value: {}, configurable: true });
    useAppStore.setState({
      runs: {
        "run-ack": runtimeSnapshot(7, {
          run_id: "run-ack",
          request_id: "request-ack",
          state: "completed_pending_ack",
          ack_required: true,
        }),
      },
      activeRunId: "run-ack",
      streamingMessageId: "run-ack",
      messages: [{ id: "run-ack", role: "assistant", content: "durable reply", timestamp: null, threadId: "thread-1" }],
    });
    const acknowledgement = deferred<void>();
    vi.mocked(invoke).mockReturnValueOnce(acknowledgement.promise);

    const pending = useAppStore.getState().acknowledgeRun("run-ack");
    expect(useAppStore.getState().runs["run-ack"]?.ack_required).toBe(true);
    expect(useAppStore.getState().activeRunId).toBe("run-ack");
    expect(useAppStore.getState().streamingMessageId).toBe("run-ack");

    acknowledgement.reject(new Error("database busy"));
    await expect(pending).rejects.toThrow("database busy");
    expect(useAppStore.getState().runs["run-ack"]?.request_id).toBe("request-ack");
    expect(useAppStore.getState().activeRunId).toBe("run-ack");
    expect(useAppStore.getState().streamingMessageId).toBe("run-ack");
    expect(useAppStore.getState().messages[0]?.content).toBe("durable reply");

    vi.mocked(invoke).mockResolvedValueOnce(undefined);
    await useAppStore.getState().acknowledgeRun("run-ack");

    expect(useAppStore.getState().runs["run-ack"]).toBeUndefined();
    expect(useAppStore.getState().activeRunId).toBeNull();
    expect(useAppStore.getState().streamingMessageId).toBeNull();
    expect(useAppStore.getState().messages[0]?.content).toBe("durable reply");
  });

  // 反转自旧断言："applies a model only after durable proposal review and
  // fingerprint apply"。旧断言把"展示层自己批准自己的提案"当成正确行为；
  // 实际那条链用两个不同字面量伪造了并未发生的职责分离。
  it("registers a model change proposal without reviewing or applying it", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { value: {}, configurable: true });
    useAppStore.setState({ currentModel: "old-model" });
    const proposal = governanceProposalFixture();
    // 未预期的命令一律抛错：伪造的 review/apply 链无法静默通过。
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "propose_model_change") return proposal;
      if (command === "list_governance_proposals") return [proposal];
      throw new Error(`unexpected command: ${command}`);
    });

    const submitted = await useAppStore.getState().setModel("new-model");

    const invokedCommands = vi.mocked(invoke).mock.calls.map(([command]) => command);
    expect(invokedCommands).toEqual(["propose_model_change", "list_governance_proposals"]);
    expect(invokedCommands).not.toContain("review_governance_change");
    expect(invokedCommands).not.toContain("apply_model_change");
    expect(submitted?.proposal_id).toBe("gov:model-1");
  });

  it("does not project a proposed model as the active model before human review", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { value: {}, configurable: true });
    useAppStore.setState({ currentModel: "old-model" });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "propose_model_change") return governanceProposalFixture();
      if (command === "list_governance_proposals") return [governanceProposalFixture()];
      throw new Error(`unexpected command: ${command}`);
    });

    await useAppStore.getState().setModel("new-model");

    // runtime 仍在跑旧模型，store 只能是后端事件的投影，不得本地伪造切换。
    expect(useAppStore.getState().currentModel).toBe("old-model");
  });

  it("keeps the old model when proposing its change fails", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { value: {}, configurable: true });
    useAppStore.setState({ currentModel: "old-model" });
    vi.mocked(invoke).mockRejectedValue(new Error("governance approval required"));

    await expect(useAppStore.getState().setModel("new-model")).rejects.toThrow("governance approval required");
    expect(useAppStore.getState().currentModel).toBe("old-model");
  });

  it("reconciles explicit model applications only from matching durable and runtime readback", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { value: {}, configurable: true });
    for (const scenario of ["success", "lost-reply", "uncommitted", "wrong-config", "wrong-snapshot", "wrong-reply", "late-readback"]) {
      const proposal = governanceProposalFixture({ status: scenario === "uncommitted" ? "approved" : "applied" });
      const projection = { providerName: "test", model: "new-model", generation: 2,
        snapshotFingerprint: scenario === "wrong-snapshot" ? "sha256:other" : "sha256:after",
        available: true, capabilities: { tools: true, streaming_tool_calls: true, model_discovery: true,
          structured_output: false, multimodal_input: false }, limitations: [] };
      useAppStore.setState({ currentModel: scenario === "late-readback" ? "newer-model" : "old-model", modelsError: null,
        providerProjection: scenario === "late-readback" ? { ...projection, model: "newer-model", generation: 3,
          snapshotFingerprint: "sha256:newer" } : null });
      vi.mocked(invoke).mockClear();
      let applications = 0;
      vi.mocked(invoke).mockImplementation(async (command) => {
        if (command === "apply_model_change") {
          applications += 1;
          if (scenario === "lost-reply" && applications === 1) throw new Error("reply lost");
          return { generation: 2, fingerprint: scenario === "wrong-reply" ? "sha256:wrong" : "sha256:after" };
        }
        if (command === "get_config") return { model: scenario === "wrong-config" ? "another-model" : "new-model", theme: "dark" };
        if (command === "get_provider_projection") return projection;
        if (command === "list_governance_proposals") return [proposal];
        if (command === "get_models") return ["new-model"];
        throw new Error(`unexpected command: ${command}`);
      });
      const application = useAppStore.getState().applyModelChange("gov:model-1", "new-model");
      if (scenario === "success") {
        await application;
        expect(useAppStore.getState().currentModel).toBe("new-model");
        expect(useAppStore.getState().modelsError).toBeNull();
      } else {
        await expect(application).rejects.toThrow();
        expect(useAppStore.getState().modelsError).not.toBeNull();
        if (scenario === "late-readback") expect(useAppStore.getState().currentModel).toBe("newer-model");
        if (scenario === "lost-reply") {
          await useAppStore.getState().applyModelChange("gov:model-1", "new-model");
          expect(useAppStore.getState().currentModel).toBe("new-model");
          expect(useAppStore.getState().modelsError).toBeNull();
        }
      }
      expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === "apply_model_change")).toEqual(
        Array.from({ length: scenario === "lost-reply" ? 2 : 1 }, () => ["apply_model_change", { proposalId: "gov:model-1", model: "new-model" }]),
      );
      expect(vi.mocked(invoke).mock.calls.map(([command]) => command)).not.toContain("review_governance_change");
    }
    vi.mocked(invoke).mockClear();
    for (const candidate of ["", "x".repeat(257), "模".repeat(100)]) {
      await expect(useAppStore.getState().applyModelChange("gov:model-1", candidate)).rejects.toThrow();
    }
    expect(invoke).not.toHaveBeenCalled();
  });
});
