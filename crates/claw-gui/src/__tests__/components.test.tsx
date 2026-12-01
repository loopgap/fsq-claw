import { afterEach, beforeEach, describe, it, expect, vi } from "vitest";
import { Profiler, StrictMode } from "react";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { confirm, open } from "@tauri-apps/plugin-dialog";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useAppStore, type ContextState, type EccCycleProjection, type GovernanceProposal, type WorktreeState } from "@/store/appStore";
import { workspacePathLabel } from "@/components/workspace/WorkspacePath";
import type { AgentToolProfile, MemorySearchResult, RunInput } from "@/types/api";
import App from "@/App";

const governanceActions = {
  loadGovernanceProposals: useAppStore.getState().loadGovernanceProposals,
  reviewGovernanceChange: useAppStore.getState().reviewGovernanceChange,
  applyModelChange: useAppStore.getState().applyModelChange,
};

const chatActions = {
  sendMessage: useAppStore.getState().sendMessage,
  readFailedRunInput: useAppStore.getState().readFailedRunInput,
};

function toolProfileProposal(): GovernanceProposal {
  return {
    proposal_id: "proposal-1", domain: "permission", target: "agent:agent-1/tool-profile",
    summary: "Change the visible tools for new runs", before_fingerprint: "sha256:before",
    after_fingerprint: "sha256:after", requested_by: "desktop-agent-tools", status: "proposed",
    reviewer_id: null, audit_reference: null, created_at: "2026-11-27T00:00:00Z", decided_at: null, applied_at: null,
  };
}

/**
 * Explicit context fixture. The store ships no fabricated default context, so
 * tests that assert rendered token facts must state them.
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

function worktreeState(overrides: Partial<WorktreeState> = {}): WorktreeState {
  return {
    rootPath: "C:/repo",
    currentBranch: "main",
    files: [],
    gitStatus: { branch: "main", modified: 0, staged: 0, untracked: 0, ahead: 0, behind: 0, isClean: true },
    recentBranches: [],
    ...overrides,
  };
}

// Mock Tauri API
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn().mockResolvedValue({}),
}));

vi.mock("@tauri-apps/plugin-dialog", () => ({
  confirm: vi.fn(),
  open: vi.fn(),
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(),
}));

describe("Components", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
    vi.mocked(listen).mockResolvedValue(vi.fn());
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_models") return ["test-model", "other-model"];
      if (command === "get_config") return { model: "test-model", theme: "dark" };
      return {};
    });
    useAppStore.setState({
      ...governanceActions,
      governanceProposals: [],
      governanceStatus: "empty",
      governanceError: null,
      activePanel: "chat",
      isDarkMode: true,
      sidebarCollapsed: false,
      mobileNavOpen: false,
      isLoading: false,
      messages: [],
      streamingMessageId: null,
      currentModel: "test-model",
      availableModels: ["test-model", "other-model"],
      contextCompressionResult: null,
    });
  });

  it("should render App without crashing", async () => {
    render(<App />);
    // Should render sidebar
    expect(document.querySelector("aside")).toBeInTheDocument();
    expect(document.querySelector(".motion-panel-view")).toHaveClass("motion-panel-view");
  });

  it("restores accepted failed input explicitly without replaying its original request", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    useAppStore.setState({ ...chatActions, activeThreadId: "failed-thread", activeRunId: null, pendingChatRequest: null,
      messages: [
        { id: "original-user", role: "user", content: "original request", timestamp: null, threadId: "failed-thread" },
        { id: "failed-run:error", role: "system", content: "Context exceeded", timestamp: null, threadId: "failed-thread", failedRunId: "failed-run", failedRequestId: "original-request" },
      ] });
    const original: RunInput = { thread_id: "failed-thread", request_id: "original-request", run_id: "failed-run",
      user_message: "original request", input_parts: [
        { type: "file_text", name: "facts.txt", media_type: "text/plain", text: "原始事实" },
        { type: "image_base64", media_type: "image/png", data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a2uoAAAAASUVORK5CYII=", detail: null },
      ] };
    vi.mocked(invoke).mockImplementation(async (command) => command === "get_failed_run_input" ? original : "new-run");
    const { ChatPanel } = await import("@/components/chat/ChatPanel");
    const { unmount } = render(<StrictMode><ChatPanel /></StrictMode>);
    try {
      const restore = screen.getByRole("button", { name: "Restore failed input" });
      await act(async () => fireEvent.click(restore));
      await waitFor(() => expect(screen.getByRole("textbox", { name: "Message Claw" })).toHaveValue("original request"));
      expect(screen.getByText("facts.txt")).toBeInTheDocument();
      expect(screen.getByText("Stored image 2")).toBeInTheDocument();
      expect(screen.getByText(/Review the original run before submitting/)).toBeInTheDocument();
      expect(invoke).toHaveBeenCalledOnce();
      expect(invoke).toHaveBeenCalledWith("get_failed_run_input", { threadId: "failed-thread", runId: "failed-run" });
      fireEvent.change(screen.getByRole("textbox", { name: "Message Claw" }), { target: { value: "edited request" } });
      await act(async () => fireEvent.click(screen.getByRole("button", { name: "Send message" })));
      await waitFor(() => expect(invoke).toHaveBeenCalledTimes(2));
      const submitted = vi.mocked(invoke).mock.calls[1]?.[1] as { requestId: string; content: string; inputParts: unknown[] };
      expect(submitted.content).toBe("edited request");
      expect(submitted.requestId).not.toBe(original.request_id);
      expect(submitted.inputParts).toEqual(original.input_parts);
      expect(useAppStore.getState().messages.find((message) => message.id === "original-user")?.content).toBe("original request");
    } finally { unmount(); }
  });

  it("keeps new drafts and threads when an original input read finishes late", async () => {
    const { ChatInput } = await import("@/components/chat/ChatInput");
    for (const change of ["edit", "thread", "source", "unmount"] as const) {
      let finish!: (input: RunInput) => void;
      const read = vi.fn(() => new Promise<RunInput>((resolve) => { finish = resolve; }));
      const send = vi.fn().mockResolvedValue(true);
      const view = render(<StrictMode><ChatInput onSend={send} isLoading={false} threadId="original-thread"
        recoveryRunId="original-run" onRestore={read} /></StrictMode>);
      const textbox = screen.getByRole("textbox", { name: "Message Claw" });
      const restore = screen.getByRole("button", { name: "Restore failed input" });
      fireEvent.click(restore);
      fireEvent.click(restore);
      expect(read).toHaveBeenCalledOnce();
      expect(read).toHaveBeenCalledWith("original-run");
      expect(restore).toHaveAttribute("aria-busy", "true");
      if (change === "edit") fireEvent.change(textbox, { target: { value: "new local draft" } });
      else if (change === "thread" || change === "source") view.rerender(<StrictMode><ChatInput onSend={send} isLoading={false}
        threadId={change === "thread" ? "new-thread" : "original-thread"}
        recoveryRunId={change === "source" ? "new-run" : "original-run"} onRestore={read} /></StrictMode>);
      else view.unmount();
      await act(async () => finish({ thread_id: "original-thread", request_id: "original-request", run_id: "original-run",
        user_message: "late original", input_parts: [] }));
      if (change !== "unmount") {
        expect(screen.getByRole("textbox", { name: "Message Claw" })).toHaveValue(change === "edit" ? "new local draft" : "");
        expect(screen.queryByText(/Review the original run before submitting/)).not.toBeInTheDocument();
        view.unmount();
      }
      expect(send).not.toHaveBeenCalled();
    }
  });

  it("does not replace a draft or send work when original input restoration fails or exceeds its limit", async () => {
    const { ChatInput } = await import("@/components/chat/ChatInput");
    for (const result of ["missing", "oversized"] as const) {
      const read = result === "missing" ? vi.fn().mockRejectedValue(new Error("original media is missing"))
        : vi.fn().mockResolvedValue({ thread_id: "thread", request_id: "original-request", run_id: "original-run",
          user_message: "x".repeat(8 * 1024 * 1024), input_parts: [] });
      const send = vi.fn().mockResolvedValue(true);
      const { unmount } = render(<ChatInput onSend={send} isLoading={false} threadId="thread" recoveryRunId="original-run" onRestore={read} />);
      fireEvent.click(screen.getByRole("button", { name: "Restore failed input" }));
      await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent(result === "missing" ? "original media is missing" : "8 MiB"));
      expect(screen.getByRole("textbox", { name: "Message Claw" })).toHaveValue("");
      fireEvent.change(screen.getByRole("textbox", { name: "Message Claw" }), { target: { value: "new draft" } });
      expect(screen.getByRole("button", { name: "Restore failed input" })).toBeDisabled();
      expect(read).toHaveBeenCalledOnce();
      expect(send).not.toHaveBeenCalled();
      unmount();
    }
  });

  it("provides workspace switching and management controls in the sidebar", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const loadWorkspaces = vi.fn().mockResolvedValue(undefined);
    const activateWorkspace = vi.fn().mockResolvedValue(true);
    useAppStore.setState({
      workspace: { activeRoot: "C:/one", managedRoots: ["C:/one", "C:/two"] },
      workspaceStatus: "ready",
      workspaceError: null,
      loadWorkspaces,
      activateWorkspace,
      sidebarCollapsed: false,
    });
    vi.mocked(open).mockResolvedValue("C:/three");
    const { Sidebar } = await import("@/components/sidebar/Sidebar");
    const { unmount } = render(<Sidebar />);

    try {
      const switcher = screen.getByRole("combobox", { name: "Active workspace" });
      fireEvent.change(switcher, { target: { value: "C:/two" } });
      await waitFor(() => expect(activateWorkspace).toHaveBeenCalledWith("C:/two"));

      fireEvent.click(screen.getByRole("button", { name: "Add folder" }));
      await waitFor(() => expect(activateWorkspace).toHaveBeenCalledWith("C:/three"));

      fireEvent.click(screen.getByRole("button", { name: "Manage" }));
      expect(useAppStore.getState().activePanel).toBe("worktree");
      expect(loadWorkspaces).toHaveBeenCalledOnce();
    } finally {
      unmount();
    }
  });

  it("keeps the sidebar workspace picker single-flight and exposes busy semantics", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    let resolvePicker!: (value: string | null) => void;
    const picker = new Promise<string | null>((resolve) => { resolvePicker = resolve; });
    const activateWorkspace = vi.fn().mockResolvedValue(true);
    useAppStore.setState({
      workspace: { activeRoot: "C:/one", managedRoots: ["C:/one"] },
      workspaceStatus: "ready",
      workspaceError: null,
      loadWorkspaces: vi.fn().mockResolvedValue(undefined),
      activateWorkspace,
    });
    vi.mocked(open).mockReturnValue(picker);
    const { Sidebar } = await import("@/components/sidebar/Sidebar");
    const { unmount } = render(<Sidebar />);

    try {
      const addFolder = screen.getByRole("button", { name: "Add folder" });
      const switcher = screen.getByRole("combobox", { name: "Active workspace" });
      fireEvent.click(addFolder);
      await waitFor(() => expect(open).toHaveBeenCalledOnce());

      expect(addFolder).toBeDisabled();
      expect(addFolder).toHaveAttribute("aria-busy", "true");
      expect(switcher).toBeDisabled();
      expect(switcher).toHaveAttribute("aria-busy", "true");
      fireEvent.click(addFolder);
      expect(open).toHaveBeenCalledOnce();

      resolvePicker("C:/two");
      await waitFor(() => expect(activateWorkspace).toHaveBeenCalledWith("C:/two"));
      await waitFor(() => expect(addFolder).toBeEnabled());
      expect(addFolder).toHaveAttribute("aria-busy", "false");
      expect(switcher).toBeEnabled();
      expect(switcher).toHaveAttribute("aria-busy", "false");
    } finally {
      unmount();
    }
  });

  it("surfaces sidebar workspace dialog failures and allows a retry", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    useAppStore.setState({
      workspace: { activeRoot: "C:/one", managedRoots: ["C:/one"] },
      workspaceStatus: "ready",
      workspaceError: null,
      loadWorkspaces: vi.fn().mockResolvedValue(undefined),
    });
    vi.mocked(open).mockRejectedValueOnce(new Error("dialog unavailable")).mockResolvedValueOnce(null);
    const { Sidebar } = await import("@/components/sidebar/Sidebar");
    const { unmount } = render(<Sidebar />);

    try {
      const addFolder = screen.getByRole("button", { name: "Add folder" });
      fireEvent.click(addFolder);
      const alert = await screen.findByRole("alert");
      expect(alert).toHaveTextContent("Could not open the workspace dialog. Try again.");
      await waitFor(() => expect(addFolder).toBeEnabled());
      expect(addFolder).toHaveAttribute("aria-busy", "false");

      fireEvent.click(addFolder);
      await waitFor(() => expect(open).toHaveBeenCalledTimes(2));
      await waitFor(() => expect(addFolder).toBeEnabled());
      expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    } finally {
      unmount();
    }
  });

  it("keeps Windows, UNC, and Unix workspace paths distinguishable without clipping their canonical value", async () => {
    expect(workspacePathLabel("C:\\Users\\claw\\project")).toBe("…/claw/project");
    expect(workspacePathLabel("\\\\server\\share\\project")).toBe("…/share/project");
    expect(workspacePathLabel("/home/claw/project/")).toBe("…/claw/project");

    useAppStore.setState({
      workspace: {
        activeRoot: "C:\\Users\\claw\\project",
        managedRoots: ["C:\\Users\\claw\\project"],
      },
      workspaceStatus: "ready",
    });
    const { Sidebar } = await import("@/components/sidebar/Sidebar");
    const { unmount } = render(<Sidebar />);

    try {
      expect(screen.getByRole("option", { name: "…/claw/project" })).toHaveValue("C:\\Users\\claw\\project");
      expect(screen.getByTitle("C:\\Users\\claw\\project")).toHaveTextContent("C:\\Users\\claw\\project");
    } finally {
      unmount();
    }
  });

  it("manages workspace folders from direct list actions without allowing the active root to be removed", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const loadWorkspaces = vi.fn().mockResolvedValue(undefined);
    const loadWorktree = vi.fn().mockResolvedValue(undefined);
    const activateWorkspace = vi.fn().mockResolvedValue(true);
    const removeWorkspace = vi.fn().mockResolvedValue(true);
    useAppStore.setState({
      workspace: {
        activeRoot: "C:\\dev\\claw\\one",
        managedRoots: ["C:\\dev\\claw\\one", "C:\\dev\\claw\\two"],
      },
      workspaceStatus: "ready",
      workspaceError: null,
      loadWorkspaces,
      loadWorktree,
      activateWorkspace,
      removeWorkspace,
      worktree: worktreeState(),
      worktreeStatus: "ready",
      worktreeError: null,
    });
    vi.mocked(confirm).mockResolvedValue(false);
    const { WorktreePanel } = await import("@/components/worktree/WorktreePanel");
    const { unmount } = render(<WorktreePanel />);

    try {
      const rootList = screen.getByRole("list", { name: "Managed workspace folders" });
      expect(within(rootList).getByText("…/claw/one")).toBeInTheDocument();
      expect(within(rootList).getByText("Current")).toBeInTheDocument();
      expect(screen.queryByRole("button", { name: "Remove …/claw/one" })).not.toBeInTheDocument();

      fireEvent.click(within(rootList).getByRole("button", { name: "Make …/claw/two active" }));
      await waitFor(() => expect(activateWorkspace).toHaveBeenCalledWith("C:\\dev\\claw\\two"));

      const removeSecondaryRoot = screen.getByRole("button", { name: "Remove …/claw/two" });
      fireEvent.click(removeSecondaryRoot);
      await waitFor(() => expect(confirm).toHaveBeenCalledOnce());
      expect(removeWorkspace).not.toHaveBeenCalled();

      vi.mocked(confirm).mockResolvedValue(true);
      fireEvent.click(removeSecondaryRoot);
      await waitFor(() => expect(removeWorkspace).toHaveBeenCalledWith("C:\\dev\\claw\\two"));
    } finally {
      unmount();
    }
  });

  it("keeps direct workspace switching single-flight and recovers target busy state after a false result", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    let resolveSwitch!: (value: boolean) => void;
    const switching = new Promise<boolean>((resolve) => { resolveSwitch = resolve; });
    const activateWorkspace = vi.fn().mockImplementation(async () => {
      const activated = await switching;
      if (!activated) useAppStore.setState({ workspaceStatus: "error", workspaceError: "workspace switch failed" });
      return activated;
    });
    useAppStore.setState({
      workspace: {
        activeRoot: "C:\\dev\\claw\\one",
        managedRoots: ["C:\\dev\\claw\\one", "C:\\dev\\claw\\two", "C:\\dev\\claw\\three"],
      },
      workspaceStatus: "ready",
      workspaceError: null,
      loadWorkspaces: vi.fn().mockResolvedValue(undefined),
      loadWorktree: vi.fn().mockResolvedValue(undefined),
      activateWorkspace,
      worktree: worktreeState(),
      worktreeStatus: "ready",
      worktreeError: null,
    });
    const { WorktreePanel } = await import("@/components/worktree/WorktreePanel");
    const { unmount } = render(<WorktreePanel />);

    try {
      const switchToTwo = screen.getByRole("button", { name: "Make …/claw/two active" });
      fireEvent.click(switchToTwo);
      await waitFor(() => expect(activateWorkspace).toHaveBeenCalledWith("C:\\dev\\claw\\two"));

      expect(activateWorkspace).toHaveBeenCalledOnce();
      expect(switchToTwo).toBeDisabled();
      expect(switchToTwo).toHaveAttribute("aria-busy", "true");
      expect(switchToTwo).toHaveAttribute("aria-label", "Switching to …/claw/two…");
      fireEvent.click(switchToTwo);
      expect(activateWorkspace).toHaveBeenCalledOnce();

      resolveSwitch(false);
      await waitFor(() => expect(switchToTwo).toBeEnabled());
      expect(switchToTwo).toHaveAttribute("aria-busy", "false");
      expect(screen.getByRole("alert")).toHaveTextContent("workspace switch failed");
    } finally {
      unmount();
    }
  });

  it("progressively exposes a keyboard-reachable derived workspace filter with a clear empty state", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const roots = [
      "C:\\dev\\claw\\one",
      "C:\\dev\\claw\\two",
      "C:\\users\\alice\\project",
      "C:\\work\\release\\app",
      "C:\\work\\tools\\scripts",
    ];
    const workspace = { activeRoot: roots[0], managedRoots: roots };
    useAppStore.setState({
      workspace: { activeRoot: roots[0], managedRoots: roots.slice(0, 4) },
      workspaceStatus: "ready",
      workspaceError: null,
      loadWorkspaces: vi.fn().mockResolvedValue(undefined),
      loadWorktree: vi.fn().mockResolvedValue(undefined),
      worktree: worktreeState(),
      worktreeStatus: "ready",
      worktreeError: null,
    });
    const { WorktreePanel } = await import("@/components/worktree/WorktreePanel");
    const { unmount } = render(<WorktreePanel />);

    try {
      expect(screen.queryByRole("searchbox", { name: "Filter workspace roots" })).not.toBeInTheDocument();

      act(() => useAppStore.setState({ workspace }));
      const filter = await screen.findByRole("searchbox", { name: "Filter workspace roots" });
      expect(filter).toHaveClass("min-h-11");
      expect(filter).toHaveAttribute("aria-controls", "workspace-root-list");

      fireEvent.change(filter, { target: { value: "alice/project" } });
      expect(screen.getByText("…/alice/project")).toBeInTheDocument();
      expect(screen.queryByText("…/claw/one")).not.toBeInTheDocument();

      fireEvent.change(filter, { target: { value: "C:\\work\\tools" } });
      expect(screen.getByText("…/tools/scripts")).toBeInTheDocument();
      expect(screen.queryByText("…/release/app")).not.toBeInTheDocument();

      fireEvent.change(filter, { target: { value: "not-managed" } });
      const empty = screen.getByText("No managed workspace roots match “not-managed”.");
      expect(empty).toHaveAttribute("role", "status");
      expect(empty).toHaveTextContent("No managed workspace roots match “not-managed”.");
    } finally {
      unmount();
    }
  });

  it("restores focus to the adjacent workspace action only after a successful projected removal", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const roots = ["C:\\dev\\claw\\one", "C:\\dev\\claw\\two", "C:\\dev\\claw\\three"];
    const removeWorkspace = vi.fn().mockImplementation(async () => {
      useAppStore.setState({
        workspace: { activeRoot: roots[0], managedRoots: [roots[0], roots[2]] },
        workspaceStatus: "ready",
        workspaceError: null,
      });
      return true;
    });
    useAppStore.setState({
      workspace: { activeRoot: roots[0], managedRoots: roots },
      workspaceStatus: "ready",
      workspaceError: null,
      loadWorkspaces: vi.fn().mockResolvedValue(undefined),
      loadWorktree: vi.fn().mockResolvedValue(undefined),
      removeWorkspace,
      worktree: worktreeState(),
      worktreeStatus: "ready",
      worktreeError: null,
    });
    vi.mocked(confirm).mockResolvedValue(true);
    const { WorktreePanel } = await import("@/components/worktree/WorktreePanel");
    const { unmount } = render(<WorktreePanel />);

    try {
      const removeTwo = screen.getByRole("button", { name: "Remove …/claw/two" });
      removeTwo.focus();
      fireEvent.click(removeTwo);

      await waitFor(() => expect(screen.queryByRole("button", { name: "Remove …/claw/two" })).not.toBeInTheDocument());
      expect(removeWorkspace).toHaveBeenCalledWith(roots[1]);
      expect(document.activeElement).toBe(screen.getByRole("button", { name: "Make …/claw/three active" }));
    } finally {
      unmount();
    }
  });

  it("announces workspace projection errors from the management region", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    useAppStore.setState({
      workspace: { activeRoot: "C:/one", managedRoots: ["C:/one"] },
      workspaceStatus: "error",
      workspaceError: "workspace projection failed",
      loadWorkspaces: vi.fn().mockResolvedValue(undefined),
      loadWorktree: vi.fn().mockResolvedValue(undefined),
      worktree: worktreeState(),
      worktreeStatus: "ready",
      worktreeError: null,
    });
    const { WorktreePanel } = await import("@/components/worktree/WorktreePanel");
    const { unmount } = render(<WorktreePanel />);

    try {
      const alert = screen.getByRole("alert");
      expect(alert).toHaveTextContent("workspace projection failed");
      expect(alert).toHaveAttribute("aria-live", "assertive");
      expect(alert.closest("section")).toHaveAttribute("aria-labelledby", "workspace-manager-heading");
    } finally {
      unmount();
    }
  });

  it("offers one accessible workspace projection retry in the sidebar", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    let resolveRetry!: () => void;
    const retryRequest = new Promise<void>((resolve) => { resolveRetry = resolve; });
    const loadWorkspaces = vi.fn()
      .mockResolvedValueOnce(undefined)
      .mockImplementationOnce(async () => {
        await retryRequest;
        useAppStore.setState({ workspaceStatus: "ready", workspaceError: null });
      });
    useAppStore.setState({
      workspace: { activeRoot: "C:/one", managedRoots: ["C:/one"] },
      workspaceStatus: "error",
      workspaceError: "workspace projection failed",
      loadWorkspaces,
    });
    const { Sidebar } = await import("@/components/sidebar/Sidebar");
    const { unmount } = render(<Sidebar />);

    try {
      await waitFor(() => expect(loadWorkspaces).toHaveBeenCalledOnce());
      const retry = screen.getByRole("button", { name: "Retry" });
      const addFolder = screen.getByRole("button", { name: "Add folder" });
      const switcher = screen.getByRole("combobox", { name: "Active workspace" });
      expect(retry).toHaveClass("min-h-11");

      fireEvent.click(retry);
      await waitFor(() => expect(loadWorkspaces).toHaveBeenCalledTimes(2));
      expect(retry).toBeDisabled();
      expect(retry).toHaveAttribute("aria-busy", "true");
      expect(addFolder).toBeDisabled();
      expect(switcher).toBeDisabled();
      fireEvent.click(retry);
      expect(loadWorkspaces).toHaveBeenCalledTimes(2);

      resolveRetry();
      await waitFor(() => expect(screen.queryByRole("button", { name: "Retry" })).not.toBeInTheDocument());
    } finally {
      unmount();
    }
  });

  it("keeps the workspace manager visible and offers one retry when the worktree projection is invalid", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    let resolveRetry!: () => void;
    const retryRequest = new Promise<void>((resolve) => { resolveRetry = resolve; });
    const previousWorktree = useAppStore.getState().worktree;
    const loadWorkspaces = vi.fn()
      .mockResolvedValueOnce(undefined)
      .mockImplementationOnce(() => retryRequest);
    useAppStore.setState({
      workspace: { activeRoot: "C:/one", managedRoots: ["C:/one"] },
      workspaceStatus: "error",
      workspaceError: "workspace projection failed",
      loadWorkspaces,
      loadWorktree: vi.fn().mockResolvedValue(undefined),
      worktree: null,
      worktreeStatus: "error",
      worktreeError: "worktree projection invalid",
    });
    const { WorktreePanel } = await import("@/components/worktree/WorktreePanel");
    const { unmount } = render(<WorktreePanel />);

    try {
      await waitFor(() => expect(loadWorkspaces).toHaveBeenCalledOnce());
      const managerHeading = screen.getByRole("heading", { name: "Workspace roots" });
      const manager = managerHeading.closest("section") as HTMLElement;
      const retry = within(manager).getByRole("button", { name: "Retry" });
      expect(managerHeading).toBeInTheDocument();
      expect(screen.getAllByRole("alert").some((alert) => alert.textContent?.includes("worktree projection invalid"))).toBe(true);

      fireEvent.click(retry);
      await waitFor(() => expect(loadWorkspaces).toHaveBeenCalledTimes(2));
      expect(retry).toBeDisabled();
      expect(retry).toHaveAttribute("aria-busy", "true");
      fireEvent.click(retry);
      expect(loadWorkspaces).toHaveBeenCalledTimes(2);

      resolveRetry();
      await waitFor(() => expect(retry).toBeEnabled());
      expect(retry).toHaveAttribute("aria-busy", "false");
    } finally {
      unmount();
      useAppStore.setState({ worktree: previousWorktree });
    }
  });

  it("allows only one workspace picker while its native dialog is pending", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    let resolvePicker!: (value: string | null) => void;
    const picker = new Promise<string | null>((resolve) => { resolvePicker = resolve; });
    const activateWorkspace = vi.fn().mockResolvedValue(true);
    useAppStore.setState({
      workspace: { activeRoot: "C:/one", managedRoots: ["C:/one"] },
      workspaceStatus: "ready",
      workspaceError: null,
      loadWorkspaces: vi.fn().mockResolvedValue(undefined),
      loadWorktree: vi.fn().mockResolvedValue(undefined),
      activateWorkspace,
      worktree: worktreeState(),
      worktreeStatus: "ready",
      worktreeError: null,
    });
    vi.mocked(open).mockReturnValue(picker);
    const { WorktreePanel } = await import("@/components/worktree/WorktreePanel");
    const { unmount } = render(<WorktreePanel />);

    try {
      const addFolder = screen.getByRole("button", { name: "Add folder" });
      fireEvent.click(addFolder);
      await waitFor(() => expect(open).toHaveBeenCalledOnce());
      expect(addFolder).toBeDisabled();
      expect(addFolder).toHaveAttribute("aria-busy", "true");
      fireEvent.click(addFolder);
      expect(open).toHaveBeenCalledOnce();

      resolvePicker("C:/two");
      await waitFor(() => expect(activateWorkspace).toHaveBeenCalledWith("C:/two"));
      await waitFor(() => expect(addFolder).toBeEnabled());
      expect(addFolder).toHaveAttribute("aria-busy", "false");
    } finally {
      unmount();
    }
  });

  it("serializes pending workspace removals and restores controls after cancellation", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    let resolveConfirmation!: (value: boolean) => void;
    const confirmation = new Promise<boolean>((resolve) => { resolveConfirmation = resolve; });
    useAppStore.setState({
      workspace: { activeRoot: "C:/one", managedRoots: ["C:/one", "C:/two", "C:/three"] },
      workspaceStatus: "ready",
      workspaceError: null,
      loadWorkspaces: vi.fn().mockResolvedValue(undefined),
      loadWorktree: vi.fn().mockResolvedValue(undefined),
      removeWorkspace: vi.fn().mockResolvedValue(true),
      worktree: worktreeState(),
      worktreeStatus: "ready",
      worktreeError: null,
    });
    vi.mocked(confirm).mockReturnValue(confirmation);
    const { WorktreePanel } = await import("@/components/worktree/WorktreePanel");
    const { unmount } = render(<WorktreePanel />);

    try {
      const removeTwo = screen.getByRole("button", { name: "Remove …/C:/two" });
      const removeThree = screen.getByRole("button", { name: "Remove …/C:/three" });
      fireEvent.click(removeTwo);
      await waitFor(() => expect(confirm).toHaveBeenCalledOnce());
      expect(removeTwo).toBeDisabled();
      expect(removeTwo).toHaveAttribute("aria-busy", "true");
      expect(removeThree).toBeDisabled();
      fireEvent.click(removeThree);
      expect(confirm).toHaveBeenCalledOnce();

      resolveConfirmation(false);
      await waitFor(() => expect(removeTwo).toBeEnabled());
      expect(removeTwo).toHaveAttribute("aria-busy", "false");
      expect(removeThree).toBeEnabled();
    } finally {
      unmount();
    }
  });

  it("surfaces native workspace dialog failures and lets the user retry", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    useAppStore.setState({
      workspace: { activeRoot: "C:/one", managedRoots: ["C:/one"] },
      workspaceStatus: "ready",
      workspaceError: null,
      loadWorkspaces: vi.fn().mockResolvedValue(undefined),
      loadWorktree: vi.fn().mockResolvedValue(undefined),
      worktree: worktreeState(),
      worktreeStatus: "ready",
      worktreeError: null,
    });
    vi.mocked(open).mockRejectedValueOnce(new Error("dialog unavailable")).mockResolvedValueOnce(null);
    const { WorktreePanel } = await import("@/components/worktree/WorktreePanel");
    const { unmount } = render(<WorktreePanel />);

    try {
      const addFolder = screen.getByRole("button", { name: "Add folder" });
      fireEvent.click(addFolder);
      const alert = await screen.findByRole("alert");
      expect(alert).toHaveTextContent("Could not open the workspace dialog. Try again.");
      await waitFor(() => expect(addFolder).toBeEnabled());

      fireEvent.click(addFolder);
      await waitFor(() => expect(open).toHaveBeenCalledTimes(2));
      await waitFor(() => expect(addFolder).toBeEnabled());
    } finally {
      unmount();
    }
  });

  it("does not rerender the workspace rail when streaming content changes in place", async () => {
    const { WorkspaceRail } = await import("@/components/WorkspaceRail");
    const onRender = vi.fn();
    const timestamp = new Date().toISOString();
    useAppStore.setState({
      messages: [{ id: "run-1", role: "assistant", content: "first token", timestamp }],
    });

    render(
      <Profiler id="workspace-rail" onRender={onRender}>
        <WorkspaceRail open={false} onClose={vi.fn()} />
      </Profiler>,
    );
    expect(onRender).toHaveBeenCalledTimes(1);

    act(() => {
      useAppStore.setState({
        messages: [{ id: "run-1", role: "assistant", content: "first token second token", timestamp }],
      });
    });

    expect(onRender).toHaveBeenCalledTimes(1);
  });

  it("isolates registry panels from unrelated streaming updates", async () => {
    const { AgentsPanel } = await import("@/components/agents/AgentsPanel");
    const { ContextPanel } = await import("@/components/context/ContextPanel");
    const { ToolsPanel } = await import("@/components/tools/ToolsPanel");
    const onAgentsRender = vi.fn();
    const onContextRender = vi.fn();
    const onToolsRender = vi.fn();
    const loadAgents = vi.fn().mockResolvedValue(undefined);
    const loadContext = vi.fn().mockResolvedValue(undefined);
    const loadTools = vi.fn().mockResolvedValue(undefined);
    const timestamp = new Date().toISOString();

    useAppStore.setState({
      agents: [],
      agentsStatus: "ready",
      agentsError: null,
      selectedAgentId: null,
      loadAgents,
      contextStatus: "ready",
      contextError: null,
      loadContext,
      tools: [],
      toolsStatus: "ready",
      toolsError: null,
      selectedTool: null,
      loadTools,
    });

    render(
      <>
        <Profiler id="agents-panel" onRender={onAgentsRender}>
          <AgentsPanel />
        </Profiler>
        <Profiler id="context-panel" onRender={onContextRender}>
          <ContextPanel />
        </Profiler>
        <Profiler id="tools-panel" onRender={onToolsRender}>
          <ToolsPanel />
        </Profiler>
      </>,
    );

    const initialAgentsRenders = onAgentsRender.mock.calls.length;
    const initialContextRenders = onContextRender.mock.calls.length;
    const initialToolsRenders = onToolsRender.mock.calls.length;

    act(() => {
      useAppStore.setState({
        messages: [{ id: "run-1", role: "assistant", content: "streamed", timestamp }],
      });
    });

    expect(onAgentsRender).toHaveBeenCalledTimes(initialAgentsRenders);
    expect(onContextRender).toHaveBeenCalledTimes(initialContextRenders);
    expect(onToolsRender).toHaveBeenCalledTimes(initialToolsRenders);
  });

  it("keeps Context loading separate from failure and retries its projection", async () => {
    const { ContextPanel } = await import("@/components/context/ContextPanel");
    const loadContext = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      context: null,
      contextStatus: "loading",
      contextError: null,
      loadContext,
    });

    const view = render(<ContextPanel />);
    expect(screen.getByRole("status")).toHaveTextContent("Loading");
    view.unmount();

    useAppStore.setState({ contextStatus: "error", contextError: "context projection failed" });
    const retryView = render(<ContextPanel />);

    const alert = screen.getByRole("alert");
    const callsBeforeRetry = loadContext.mock.calls.length;
    fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(loadContext).toHaveBeenCalledTimes(callsBeforeRetry + 1);
    retryView.unmount();
    // Leave a real projection behind: "ready" without one is not a valid state.
    useAppStore.setState({ context: contextState(), contextStatus: "ready", contextError: null });
  });

  it("keeps Tools loading separate from empty and retries a failed projection", async () => {
    const { ToolsPanel } = await import("@/components/tools/ToolsPanel");
    const loadTools = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      tools: [],
      toolsStatus: "loading",
      toolsError: null,
      selectedTool: null,
      loadTools,
    });

    const view = render(<ToolsPanel />);
    expect(screen.getByRole("status")).toHaveTextContent("Loading");
    expect(screen.queryByText("No tools available")).not.toBeInTheDocument();
    view.unmount();

    useAppStore.setState({ toolsStatus: "error", toolsError: "tool projection failed" });
    const retryView = render(<ToolsPanel />);

    const alert = screen.getByRole("alert");
    const callsBeforeRetry = loadTools.mock.calls.length;
    fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(loadTools).toHaveBeenCalledTimes(callsBeforeRetry + 1);
    retryView.unmount();
    useAppStore.setState({ toolsStatus: "ready", toolsError: null });
  });

  it("keeps Agents loading separate from empty and retries a failed projection", async () => {
    const { AgentsPanel } = await import("@/components/agents/AgentsPanel");
    const loadAgents = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      agents: [],
      agentsStatus: "loading",
      agentsError: null,
      selectedAgentId: null,
      loadAgents,
    });

    const view = render(<AgentsPanel />);
    expect(screen.getByRole("status")).toHaveTextContent("Loading");
    expect(screen.queryByText("No agents available")).not.toBeInTheDocument();
    view.unmount();

    useAppStore.setState({ agentsStatus: "error", agentsError: "agent projection failed" });
    const retryView = render(<AgentsPanel />);

    const alert = screen.getByRole("alert");
    const callsBeforeRetry = loadAgents.mock.calls.length;
    fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(loadAgents).toHaveBeenCalledTimes(callsBeforeRetry + 1);
    retryView.unmount();
    useAppStore.setState({ agentsStatus: "ready", agentsError: null });
  });

  it("surfaces a runtime event bridge failure and retries the listener", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(listen).mockRejectedValueOnce(new Error("bridge unavailable"));

    render(<App />);

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Live runtime updates are unavailable");
    fireEvent.click(within(alert).getByRole("button", { name: "Retry runtime event bridge" }));

    await waitFor(() => expect(listen).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
  });

  it("requires native confirmation before proposing a model change", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { value: {}, configurable: true });
    const setModel = vi.fn().mockResolvedValue(undefined);
    const onClose = vi.fn();
    useAppStore.setState({
      loadModels: vi.fn().mockResolvedValue(undefined),
      setModel,
      availableModels: ["test-model", "other-model"],
      currentModel: "test-model",
      modelsStatus: "ready",
    });
    vi.mocked(confirm).mockResolvedValue(false);
    const { ModelSelector } = await import("@/components/chat/ModelSelector");

    render(<ModelSelector onClose={onClose} />);
    fireEvent.click(screen.getByRole("option", { name: /other-model/i }));

    await waitFor(() => expect(confirm).toHaveBeenCalledOnce());
    expect(setModel).not.toHaveBeenCalled();
    expect(onClose).not.toHaveBeenCalled();
  });

  it("keeps model changes single-flight while a confirmed change is pending", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { value: {}, configurable: true });
    let finishModelChange!: () => void;
    const pendingModelChange = new Promise<undefined>((resolve) => { finishModelChange = () => resolve(undefined); });
    const setModel = vi.fn(() => pendingModelChange);
    const onClose = vi.fn();
    useAppStore.setState({
      loadModels: vi.fn().mockResolvedValue(undefined),
      setModel,
      availableModels: ["test-model", "other-model"],
      currentModel: "test-model",
      modelsStatus: "ready",
      modelsError: null,
    });
    vi.mocked(confirm).mockResolvedValue(true);
    const { ModelSelector } = await import("@/components/chat/ModelSelector");

    render(<StrictMode><ModelSelector onClose={onClose} /></StrictMode>);
    const option = screen.getByRole("option", { name: "other-model" });
    fireEvent.click(option);

    await waitFor(() => expect(setModel).toHaveBeenCalledOnce());
    expect(screen.getByRole("listbox", { name: "Available models" })).toHaveAttribute("aria-busy", "true");
    expect(option).toBeDisabled();
    expect(screen.getByRole("status")).toHaveTextContent("Submitting a model proposal for other-model");
    fireEvent.click(option);
    expect(confirm).toHaveBeenCalledOnce();
    expect(setModel).toHaveBeenCalledOnce();

    await act(async () => {
      finishModelChange();
      await pendingModelChange;
    });
    // 提案已登记但模型未切换，面板不得用关闭冒充"已切换"。
    await waitFor(() => expect(screen.getAllByRole("status").length).toBeGreaterThan(0));
    expect(screen.getByText("Autonomous changes remain proposals until an operator approves them.")).toBeInTheDocument();
    expect(onClose).not.toHaveBeenCalled();
  });

  it("announces a submitted model proposal instead of a completed model switch", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { value: {}, configurable: true });
    const setModel = vi.fn().mockResolvedValue({ proposal_id: "gov:model-1", status: "proposed" });
    const onClose = vi.fn();
    useAppStore.setState({
      loadModels: vi.fn().mockResolvedValue(undefined),
      setModel,
      availableModels: ["test-model", "other-model"],
      currentModel: "test-model",
      modelsStatus: "ready",
      modelsError: null,
    });
    vi.mocked(confirm).mockResolvedValue(true);
    const { ModelSelector } = await import("@/components/chat/ModelSelector");

    render(<ModelSelector onClose={onClose} />);
    fireEvent.click(screen.getByRole("option", { name: "other-model" }));

    await waitFor(() => expect(setModel).toHaveBeenCalledWith("other-model"));
    const status = (await screen.findByText("Autonomous changes remain proposals until an operator approves them.")).closest('[role="status"]');
    expect(status).not.toBeNull();
    // 已提交的模型只是提案：勾选必须仍留在 runtime 实际使用的模型上。
    expect(screen.getByRole("option", { name: "test-model" })).toHaveAttribute("aria-selected", "true");
    expect(screen.getByRole("option", { name: "other-model" })).toHaveAttribute("aria-selected", "false");
    expect(onClose).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Open governance review" }));
    expect(useAppStore.getState().activePanel).toBe("debug");
    expect(onClose).toHaveBeenCalledOnce();
  });

  it("distinguishes model discovery loading from an empty model list", async () => {
    const loadModels = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      loadModels,
      availableModels: [],
      modelsStatus: "loading",
      modelsError: null,
    });
    const { ModelSelector } = await import("@/components/chat/ModelSelector");

    render(<ModelSelector onClose={vi.fn()} />);

    expect(screen.getByRole("dialog", { name: /select model/i })).toHaveFocus();
    expect(screen.getByRole("status")).toHaveTextContent("Loading available models");
    expect(screen.queryByText("No models available")).not.toBeInTheDocument();
    expect(screen.getByRole("listbox")).toHaveAttribute("aria-busy", "true");
    expect(screen.queryByRole("button", { name: "Refresh" })).not.toBeInTheDocument();
  });

  it("moves model-picker focus to the selected option after asynchronous discovery", async () => {
    const loadModels = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      loadModels,
      availableModels: [],
      currentModel: "test-model",
      modelsStatus: "loading",
      modelsError: null,
    });
    const { ModelSelector } = await import("@/components/chat/ModelSelector");
    render(<ModelSelector onClose={vi.fn()} />);

    expect(screen.getByRole("dialog", { name: /select model/i })).toHaveFocus();
    act(() => {
      useAppStore.setState({ availableModels: ["test-model", "other-model"], modelsStatus: "ready" });
    });

    await waitFor(() => expect(screen.getByRole("option", { name: "test-model" })).toHaveFocus());
  });

  it("uses the first visible option as the roving tabstop when the active model is absent", async () => {
    useAppStore.setState({
      loadModels: vi.fn().mockResolvedValue(undefined),
      availableModels: ["other-model", "third-model"],
      currentModel: "missing-model",
      modelsStatus: "ready",
      modelsError: null,
    });
    const { ModelSelector } = await import("@/components/chat/ModelSelector");
    render(<ModelSelector onClose={vi.fn()} />);

    const first = screen.getByRole("option", { name: "other-model" });
    const second = screen.getByRole("option", { name: "third-model" });
    expect(first).toHaveFocus();
    expect(first).toHaveAttribute("tabindex", "0");
    expect(second).toHaveAttribute("tabindex", "-1");
    expect(first).toHaveAttribute("aria-selected", "false");
  });

  it("supports roving keyboard navigation in the model listbox", async () => {
    useAppStore.setState({
      loadModels: vi.fn().mockResolvedValue(undefined),
      availableModels: ["test-model", "other-model", "third-model"],
      currentModel: "test-model",
      modelsStatus: "ready",
      modelsError: null,
    });
    const { ModelSelector } = await import("@/components/chat/ModelSelector");
    render(<ModelSelector onClose={vi.fn()} />);

    const first = screen.getByRole("option", { name: "test-model" });
    const second = screen.getByRole("option", { name: "other-model" });
    const third = screen.getByRole("option", { name: "third-model" });
    expect(first).toHaveAttribute("tabindex", "0");
    expect(second).toHaveAttribute("tabindex", "-1");

    fireEvent.keyDown(first, { key: "ArrowDown" });
    expect(second).toHaveFocus();
    expect(first).toHaveAttribute("tabindex", "-1");
    expect(second).toHaveAttribute("tabindex", "0");
    expect(first).toHaveAttribute("aria-selected", "true");
    expect(second).toHaveAttribute("aria-selected", "false");
    fireEvent.keyDown(second, { key: "End" });
    expect(third).toHaveFocus();
    expect(second).toHaveAttribute("tabindex", "-1");
    expect(third).toHaveAttribute("tabindex", "0");
    fireEvent.keyDown(third, { key: "ArrowDown" });
    expect(first).toHaveFocus();
    expect(first).toHaveAttribute("tabindex", "0");
    expect(third).toHaveAttribute("tabindex", "-1");
    fireEvent.keyDown(first, { key: "ArrowUp" });
    expect(third).toHaveFocus();
    expect(third).toHaveAttribute("tabindex", "0");
    fireEvent.keyDown(third, { key: "Home" });
    expect(first).toHaveFocus();
    expect(first).toHaveAttribute("tabindex", "0");

    fireEvent.focus(second);
    expect(second).toHaveAttribute("tabindex", "0");
    expect(first).toHaveAttribute("tabindex", "-1");
    expect(first).toHaveAttribute("aria-selected", "true");
  });

  it("bounds large model lists and keeps long labels keyboard reachable", async () => {
    const longModel = `provider/${"very-long-model-name-".repeat(12)}latest`;
    const models = Array.from({ length: 128 }, (_, index) => index === 127 ? longModel : `provider-model-${index}`);
    useAppStore.setState({
      loadModels: vi.fn().mockResolvedValue(undefined),
      availableModels: models,
      currentModel: models[0],
      modelsStatus: "ready",
      modelsError: null,
    });
    const { ModelSelector } = await import("@/components/chat/ModelSelector");
    render(<ModelSelector onClose={vi.fn()} />);

    const listbox = screen.getByRole("listbox", { name: "Available models" });
    expect(listbox).toHaveClass("max-h-72", "min-w-0", "overflow-y-auto", "overscroll-contain");
    const first = screen.getByRole("option", { name: models[0] });
    const last = screen.getByRole("option", { name: longModel });
    expect(first).toHaveAttribute("tabindex", "0");
    expect(first).toHaveAttribute("aria-selected", "true");
    expect(last).toHaveAttribute("tabindex", "-1");

    const scrollIntoView = vi.fn();
    Object.defineProperty(last, "scrollIntoView", { configurable: true, value: scrollIntoView });
    fireEvent.keyDown(first, { key: "End" });
    expect(last).toHaveFocus();
    expect(last).toHaveAttribute("tabindex", "0");
    expect(last).toHaveAttribute("aria-selected", "false");
    expect(screen.getByText(longModel)).toHaveAttribute("title", longModel);
    expect(screen.getByText(longModel)).toHaveClass("truncate");
    expect(scrollIntoView).toHaveBeenCalledWith({ block: "nearest", inline: "nearest", behavior: "auto" });

    fireEvent.keyDown(last, { key: "Home" });
    expect(first).toHaveFocus();
    expect(first).toHaveAttribute("tabindex", "0");
    fireEvent.keyDown(first, { key: "ArrowUp" });
    expect(last).toHaveFocus();
    fireEvent.keyDown(last, { key: "ArrowDown" });
    expect(first).toHaveFocus();
  });

  it("shows an empty model projection with a safe refresh action", async () => {
    const loadModels = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      loadModels,
      availableModels: [],
      modelsStatus: "empty",
      modelsError: null,
    });
    const { ModelSelector } = await import("@/components/chat/ModelSelector");

    render(<ModelSelector onClose={vi.fn()} />);
    loadModels.mockClear();

    expect(screen.getByRole("status")).toHaveTextContent("No models available");
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    expect(loadModels).toHaveBeenCalledOnce();
  });

  it("surfaces model discovery errors and only retries discovery", async () => {
    const loadModels = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      loadModels,
      availableModels: [],
      modelsStatus: "error",
      modelsError: "get_models failed",
    });
    const { ModelSelector } = await import("@/components/chat/ModelSelector");

    render(<ModelSelector onClose={vi.fn()} />);
    loadModels.mockClear();

    const alert = screen.getByRole("alert");
    expect(alert).toHaveTextContent("Could not load the model list");
    expect(alert).toHaveTextContent("get_models failed");
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(loadModels).toHaveBeenCalledOnce();
    expect(screen.queryByText("No models available")).not.toBeInTheDocument();
  });

  it("keeps browser-unavailable state distinct from an empty model list", async () => {
    const loadModels = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      loadModels,
      availableModels: [],
      modelsStatus: "unavailable",
      modelsError: null,
    });
    const { ModelSelector } = await import("@/components/chat/ModelSelector");

    render(<ModelSelector onClose={vi.fn()} />);

    expect(screen.getByRole("status")).toHaveTextContent("Model selection unavailable");
    expect(screen.queryByText("No models available")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Refresh" })).toBeEnabled();
  });

  it("keeps the picker open and surfaces governance failures without changing the active model", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { value: {}, configurable: true });
    const onClose = vi.fn();
    const setModel = vi.fn().mockImplementation(async () => {
      useAppStore.setState({ modelsError: "proposal rejected" });
      throw new Error("proposal rejected");
    });
    const loadModels = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      loadModels,
      setModel,
      availableModels: ["test-model", "other-model"],
      currentModel: "test-model",
      modelsStatus: "ready",
      modelsError: null,
    });
    vi.mocked(confirm).mockResolvedValue(true);
    const { ModelSelector } = await import("@/components/chat/ModelSelector");

    render(<ModelSelector onClose={onClose} />);
    fireEvent.click(screen.getByRole("option", { name: /other-model/i }));

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Could not confirm the model change");
    expect(alert).toHaveTextContent("proposal rejected");
    expect(useAppStore.getState().currentModel).toBe("test-model");
    expect(onClose).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "Refresh" })).toBeInTheDocument();
  });

  it("distinguishes initial settings load failures and retries only get_config", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const config = {
      theme: "dark",
      font_size: 14,
      sidebar_width: 240,
      show_timestamps: true,
      compact_mode: false,
      streaming: true,
      model: "test-model",
    };
    const previousFontSize = document.documentElement.style.fontSize;
    const previousSidebarWidth = document.documentElement.style.getPropertyValue("--sidebar-width");
    let configAttempts = 0;
    const originalProviderState = {
      loadProviderProjection: useAppStore.getState().loadProviderProjection,
      providerProjection: useAppStore.getState().providerProjection,
      providerProjectionStatus: useAppStore.getState().providerProjectionStatus,
      providerProjectionError: useAppStore.getState().providerProjectionError,
    };
    useAppStore.setState({
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
      providerProjection: null,
      providerProjectionStatus: "unavailable",
      providerProjectionError: null,
    });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_config") {
        configAttempts += 1;
        if (configAttempts === 1) throw new Error("get_config failed");
        return config;
      }
      return {};
    });

    const { SettingsPanel } = await import("@/components/settings/SettingsPanel");
    const { unmount } = render(<SettingsPanel />);

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Could not load settings.");
    expect(alert).toHaveTextContent("get_config failed");
    expect(within(alert).getByRole("button", { name: "Retry" })).toBeEnabled();

    fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "Reload settings" })).toBeInTheDocument());
    expect(configAttempts).toBe(2);
    expect(document.documentElement.style.fontSize).toBe("14px");
    expect(document.documentElement.style.getPropertyValue("--sidebar-width")).toBe("240px");
    expect(vi.mocked(invoke).mock.calls.some(([command]) => command === "update_config")).toBe(false);

    unmount();
    useAppStore.setState(originalProviderState);
    document.documentElement.style.fontSize = previousFontSize;
    if (previousSidebarWidth) {
      document.documentElement.style.setProperty("--sidebar-width", previousSidebarWidth);
    } else {
      document.documentElement.style.removeProperty("--sidebar-width");
    }
  });

  it("keeps loaded settings visible with an inline refresh error and retry", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const initialConfig = {
      theme: "dark",
      font_size: 14,
      sidebar_width: 240,
      show_timestamps: true,
      compact_mode: false,
      streaming: true,
      model: "test-model",
    };
    const refreshedConfig = { ...initialConfig, font_size: 18, sidebar_width: 320 };
    const previousFontSize = document.documentElement.style.fontSize;
    const previousSidebarWidth = document.documentElement.style.getPropertyValue("--sidebar-width");
    let configAttempts = 0;
    let failRefresh = true;
    const originalProviderState = {
      loadProviderProjection: useAppStore.getState().loadProviderProjection,
      providerProjection: useAppStore.getState().providerProjection,
      providerProjectionStatus: useAppStore.getState().providerProjectionStatus,
      providerProjectionError: useAppStore.getState().providerProjectionError,
    };
    useAppStore.setState({
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
      providerProjection: null,
      providerProjectionStatus: "unavailable",
      providerProjectionError: null,
    });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_config") {
        configAttempts += 1;
        if (configAttempts > 1 && failRefresh) throw new Error("refresh failed");
        return configAttempts > 1 ? refreshedConfig : initialConfig;
      }
      return {};
    });

    const { SettingsPanel } = await import("@/components/settings/SettingsPanel");
    const { unmount } = render(<SettingsPanel />);
    await waitFor(() => expect(screen.getByRole("button", { name: "Reload settings" })).toBeInTheDocument());
    expect(document.documentElement.style.fontSize).toBe("14px");
    expect(document.documentElement.style.getPropertyValue("--sidebar-width")).toBe("240px");

    fireEvent.click(screen.getByRole("button", { name: "Reload settings" }));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Could not refresh settings.");
    expect(alert).toHaveTextContent("Showing the last loaded values");
    expect(alert).toHaveTextContent("refresh failed");
    expect(screen.getByRole("slider", { name: "Font Size" })).toBeInTheDocument();
    expect(document.documentElement.style.fontSize).toBe("14px");
    expect(document.documentElement.style.getPropertyValue("--sidebar-width")).toBe("240px");

    failRefresh = false;
    fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
    expect(configAttempts).toBe(3);
    expect(document.documentElement.style.fontSize).toBe("18px");
    expect(document.documentElement.style.getPropertyValue("--sidebar-width")).toBe("320px");

    unmount();
    useAppStore.setState(originalProviderState);
    document.documentElement.style.fontSize = previousFontSize;
    if (previousSidebarWidth) {
      document.documentElement.style.setProperty("--sidebar-width", previousSidebarWidth);
    } else {
      document.documentElement.style.removeProperty("--sidebar-width");
    }
  });

  it("keeps save success and failure feedback visible in the compact header", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const config = {
      theme: "dark",
      font_size: 14,
      sidebar_width: 240,
      show_timestamps: true,
      compact_mode: false,
      streaming: true,
      model: "test-model",
    };
    const previousFontSize = document.documentElement.style.fontSize;
    const previousSidebarWidth = document.documentElement.style.getPropertyValue("--sidebar-width");
    let failSave = false;
    const originalProviderState = {
      loadProviderProjection: useAppStore.getState().loadProviderProjection,
      providerProjection: useAppStore.getState().providerProjection,
      providerProjectionStatus: useAppStore.getState().providerProjectionStatus,
      providerProjectionError: useAppStore.getState().providerProjectionError,
    };
    useAppStore.setState({
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
      providerProjection: null,
      providerProjectionStatus: "unavailable",
      providerProjectionError: null,
    });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_config") return config;
      if (command === "update_config") {
        if (failSave) throw new Error("write blocked");
        return {};
      }
      return {};
    });

    const { SettingsPanel } = await import("@/components/settings/SettingsPanel");
    const { unmount } = render(<SettingsPanel />);
    await waitFor(() => expect(screen.getByRole("button", { name: "Reload settings" })).toBeInTheDocument());

    fireEvent.change(screen.getByRole("slider", { name: "Font Size" }), { target: { value: "18" } });
    fireEvent.change(screen.getByRole("slider", { name: "Sidebar Width" }), { target: { value: "320" } });
    expect(document.documentElement.style.fontSize).toBe("18px");
    expect(document.documentElement.style.getPropertyValue("--sidebar-width")).toBe("320px");

    fireEvent.click(screen.getByRole("switch", { name: "Show Timestamps" }));
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    const savedText = await screen.findByText("Saved");
    expect(savedText.closest('[role="status"]')).not.toHaveClass("hidden");

    failSave = true;
    fireEvent.click(screen.getByRole("switch", { name: "Show Timestamps" }));
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    const saveAlert = await screen.findByRole("alert");
    expect(saveAlert).toHaveTextContent("Could not save settings.");
    expect(saveAlert).not.toHaveClass("hidden");

    unmount();
    useAppStore.setState(originalProviderState);
    document.documentElement.style.fontSize = previousFontSize;
    if (previousSidebarWidth) {
      document.documentElement.style.setProperty("--sidebar-width", previousSidebarWidth);
    } else {
      document.documentElement.style.removeProperty("--sidebar-width");
    }
  });

  it("keeps a newer settings draft dirty when an earlier save resolves", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const config = {
      theme: "dark",
      font_size: 14,
      sidebar_width: 240,
      show_timestamps: true,
      compact_mode: false,
      streaming: true,
      model: "test-model",
    };
    const previousFontSize = document.documentElement.style.fontSize;
    const previousSidebarWidth = document.documentElement.style.getPropertyValue("--sidebar-width");
    let resolveFirst!: (value: Record<string, never>) => void;
    let resolveSecond!: (value: Record<string, never>) => void;
    const firstSave = new Promise<Record<string, never>>((resolve) => { resolveFirst = resolve; });
    const secondSave = new Promise<Record<string, never>>((resolve) => { resolveSecond = resolve; });
    const saveArgs: Array<{ patch: { gui: { font_size: number }; tui: { theme: string } }}> = [];
    const originalProviderState = {
      loadProviderProjection: useAppStore.getState().loadProviderProjection,
      providerProjection: useAppStore.getState().providerProjection,
      providerProjectionStatus: useAppStore.getState().providerProjectionStatus,
      providerProjectionError: useAppStore.getState().providerProjectionError,
    };
    useAppStore.setState({
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
      providerProjection: null,
      providerProjectionStatus: "unavailable",
      providerProjectionError: null,
    });
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === "get_config") return config;
      if (command === "update_config") {
        saveArgs.push(args as typeof saveArgs[number]);
        return saveArgs.length === 1 ? firstSave : secondSave;
      }
      return {};
    });

    const { SettingsPanel } = await import("@/components/settings/SettingsPanel");
    const { unmount } = render(<SettingsPanel />);
    await screen.findByRole("button", { name: "Reload settings" });

    fireEvent.change(screen.getByRole("slider", { name: "Font Size" }), { target: { value: "16" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(saveArgs).toHaveLength(1));

    fireEvent.change(screen.getByRole("slider", { name: "Font Size" }), { target: { value: "18" } });
    fireEvent.click(screen.getByRole("switch", { name: "Dark Mode" }));
    await act(async () => {
      resolveFirst({});
      await firstSave;
    });
    await waitFor(() => expect(screen.getByRole("button", { name: "Save" })).toBeEnabled());
    expect(screen.queryByText("Saved")).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(saveArgs).toHaveLength(2));
    expect(saveArgs[1].patch.gui.font_size).toBe(18);
    expect(saveArgs[1].patch.tui.theme).toBe("light");
    await act(async () => {
      resolveSecond({});
      await secondSave;
    });
    await waitFor(() => expect(screen.queryByRole("button", { name: "Save" })).not.toBeInTheDocument());
    expect(await screen.findByText("Saved")).toBeInTheDocument();

    unmount();
    useAppStore.setState(originalProviderState);
    document.documentElement.style.fontSize = previousFontSize;
    if (previousSidebarWidth) {
      document.documentElement.style.setProperty("--sidebar-width", previousSidebarWidth);
    } else {
      document.documentElement.style.removeProperty("--sidebar-width");
    }
  });

  it("persists the dark-mode switch through the local settings draft", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const config = {
      theme: "dark",
      font_size: 14,
      sidebar_width: 240,
      show_timestamps: true,
      compact_mode: false,
      streaming: true,
      model: "test-model",
    };
    const originalProviderState = {
      loadProviderProjection: useAppStore.getState().loadProviderProjection,
      providerProjection: useAppStore.getState().providerProjection,
      providerProjectionStatus: useAppStore.getState().providerProjectionStatus,
      providerProjectionError: useAppStore.getState().providerProjectionError,
    };
    useAppStore.setState({
      isDarkMode: false,
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
      providerProjection: null,
      providerProjectionStatus: "unavailable",
      providerProjectionError: null,
    });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_config") return config;
      return {};
    });

    const { SettingsPanel } = await import("@/components/settings/SettingsPanel");
    const { unmount } = render(<SettingsPanel />);
    await screen.findByRole("button", { name: "Reload settings" });

    expect(useAppStore.getState().isDarkMode).toBe(true);
    fireEvent.click(screen.getByRole("switch", { name: "Dark Mode" }));
    expect(useAppStore.getState().isDarkMode).toBe(false);
    expect(screen.getByRole("button", { name: "Save" })).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(vi.mocked(invoke)).toHaveBeenCalledWith(
      "update_config",
      expect.objectContaining({
        patch: expect.objectContaining({
          tui: expect.objectContaining({ theme: "light" }),
        }),
      }),
    ));
    expect(screen.queryByRole("button", { name: "Save" })).not.toBeInTheDocument();

    unmount();
    useAppStore.setState({ ...originalProviderState, isDarkMode: true });
  });

  it("synchronizes the global theme with initial and reloaded config snapshots", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const initialConfig = {
      theme: "light",
      font_size: 14,
      sidebar_width: 240,
      show_timestamps: true,
      compact_mode: false,
      streaming: true,
      model: "test-model",
    };
    const refreshedConfig = { ...initialConfig, theme: "dark" };
    let configAttempts = 0;
    const originalDarkMode = useAppStore.getState().isDarkMode;
    const originalProviderState = {
      loadProviderProjection: useAppStore.getState().loadProviderProjection,
      providerProjection: useAppStore.getState().providerProjection,
      providerProjectionStatus: useAppStore.getState().providerProjectionStatus,
      providerProjectionError: useAppStore.getState().providerProjectionError,
    };
    useAppStore.setState({
      isDarkMode: true,
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
      providerProjection: null,
      providerProjectionStatus: "unavailable",
      providerProjectionError: null,
    });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_config") {
        configAttempts += 1;
        return configAttempts === 1 ? initialConfig : refreshedConfig;
      }
      return {};
    });

    const { SettingsPanel } = await import("@/components/settings/SettingsPanel");
    const { unmount } = render(<SettingsPanel />);
    await screen.findByRole("button", { name: "Reload settings" });
    expect(useAppStore.getState().isDarkMode).toBe(false);

    fireEvent.click(screen.getByRole("button", { name: "Reload settings" }));
    await waitFor(() => expect(configAttempts).toBe(2));
    expect(useAppStore.getState().isDarkMode).toBe(true);

    unmount();
    useAppStore.setState({ ...originalProviderState, isDarkMode: originalDarkMode });
  });

  it("protects unsaved settings across rejected, confirmed, and failed reloads", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const initialConfig = {
      theme: "dark",
      font_size: 14,
      sidebar_width: 240,
      show_timestamps: true,
      compact_mode: false,
      streaming: true,
      model: "test-model",
    };
    const refreshedConfig = { ...initialConfig, font_size: 16 };
    const previousFontSize = document.documentElement.style.fontSize;
    const previousSidebarWidth = document.documentElement.style.getPropertyValue("--sidebar-width");
    let configAttempts = 0;
    const originalProviderState = {
      loadProviderProjection: useAppStore.getState().loadProviderProjection,
      providerProjection: useAppStore.getState().providerProjection,
      providerProjectionStatus: useAppStore.getState().providerProjectionStatus,
      providerProjectionError: useAppStore.getState().providerProjectionError,
    };
    useAppStore.setState({
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
      providerProjection: null,
      providerProjectionStatus: "unavailable",
      providerProjectionError: null,
    });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_config") {
        configAttempts += 1;
        if (configAttempts === 3) throw new Error("refresh failed");
        return configAttempts === 1 ? initialConfig : refreshedConfig;
      }
      return {};
    });
    vi.mocked(confirm).mockResolvedValueOnce(false).mockResolvedValueOnce(true).mockResolvedValueOnce(true);

    const { SettingsPanel } = await import("@/components/settings/SettingsPanel");
    const { unmount } = render(<SettingsPanel />);
    await screen.findByRole("button", { name: "Reload settings" });

    const fontSize = screen.getByRole("slider", { name: "Font Size" });
    fireEvent.change(fontSize, { target: { value: "18" } });
    expect(fontSize).toHaveValue("18");
    expect(screen.getByRole("button", { name: "Save" })).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Reload settings" }));
    await waitFor(() => expect(vi.mocked(confirm)).toHaveBeenCalledTimes(1));
    expect(configAttempts).toBe(1);
    expect(fontSize).toHaveValue("18");
    expect(screen.getByRole("button", { name: "Save" })).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Reload settings" }));
    await waitFor(() => expect(fontSize).toHaveValue("16"));
    expect(configAttempts).toBe(2);
    expect(screen.queryByRole("button", { name: "Save" })).not.toBeInTheDocument();

    fireEvent.change(fontSize, { target: { value: "20" } });
    fireEvent.click(screen.getByRole("button", { name: "Reload settings" }));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Could not refresh settings.");
    expect(fontSize).toHaveValue("20");
    expect(screen.getByRole("button", { name: "Save" })).toBeInTheDocument();
    expect(document.documentElement.style.fontSize).toBe("20px");

    unmount();
    useAppStore.setState(originalProviderState);
    document.documentElement.style.fontSize = previousFontSize;
    if (previousSidebarWidth) {
      document.documentElement.style.setProperty("--sidebar-width", previousSidebarWidth);
    } else {
      document.documentElement.style.removeProperty("--sidebar-width");
    }
  });

  it("keeps a newer settings draft when a confirmed reload resolves", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const initialConfig = {
      theme: "dark",
      font_size: 14,
      sidebar_width: 240,
      show_timestamps: true,
      compact_mode: false,
      streaming: true,
      model: "test-model",
    };
    const refreshedConfig = { ...initialConfig, font_size: 16 };
    const previousFontSize = document.documentElement.style.fontSize;
    const previousSidebarWidth = document.documentElement.style.getPropertyValue("--sidebar-width");
    let configAttempts = 0;
    let resolveRefresh!: (config: typeof refreshedConfig) => void;
    const refreshPromise = new Promise<typeof refreshedConfig>((resolve) => { resolveRefresh = resolve; });
    const originalProviderState = {
      loadProviderProjection: useAppStore.getState().loadProviderProjection,
      providerProjection: useAppStore.getState().providerProjection,
      providerProjectionStatus: useAppStore.getState().providerProjectionStatus,
      providerProjectionError: useAppStore.getState().providerProjectionError,
    };
    useAppStore.setState({
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
      providerProjection: null,
      providerProjectionStatus: "unavailable",
      providerProjectionError: null,
    });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_config") {
        configAttempts += 1;
        return configAttempts === 1 ? initialConfig : refreshPromise;
      }
      return {};
    });
    vi.mocked(confirm).mockResolvedValue(true);

    const { SettingsPanel } = await import("@/components/settings/SettingsPanel");
    const { unmount } = render(<SettingsPanel />);
    await screen.findByRole("button", { name: "Reload settings" });

    const fontSize = screen.getByRole("slider", { name: "Font Size" });
    fireEvent.change(fontSize, { target: { value: "18" } });
    fireEvent.click(screen.getByRole("button", { name: "Reload settings" }));
    await waitFor(() => expect(configAttempts).toBe(2));
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();

    fireEvent.change(fontSize, { target: { value: "20" } });
    await act(async () => {
      resolveRefresh(refreshedConfig);
      await refreshPromise;
    });

    await waitFor(() => expect(fontSize).toHaveValue("20"));
    expect(document.documentElement.style.fontSize).toBe("20px");
    expect(screen.getByRole("button", { name: "Save" })).toBeEnabled();

    unmount();
    useAppStore.setState(originalProviderState);
    document.documentElement.style.fontSize = previousFontSize;
    if (previousSidebarWidth) {
      document.documentElement.style.setProperty("--sidebar-width", previousSidebarWidth);
    } else {
      document.documentElement.style.removeProperty("--sidebar-width");
    }
  });

  it("keeps browser-unavailable settings distinct from a load failure", async () => {
    const { SettingsPanel } = await import("@/components/settings/SettingsPanel");
    render(<SettingsPanel />);

    const status = await screen.findByRole("status");
    expect(status).toHaveTextContent("Settings unavailable.");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Retry" })).not.toBeInTheDocument();
  });

  it("retries a failed provider projection from settings without reloading configuration", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const loadProviderProjection = vi.fn().mockResolvedValue(undefined);
    const originalProviderState = {
      loadProviderProjection: useAppStore.getState().loadProviderProjection,
      providerProjection: useAppStore.getState().providerProjection,
      providerProjectionStatus: useAppStore.getState().providerProjectionStatus,
      providerProjectionError: useAppStore.getState().providerProjectionError,
    };
    useAppStore.setState({
      loadProviderProjection,
      providerProjection: null,
      providerProjectionStatus: "error",
      providerProjectionError: "get_provider_projection failed",
    });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_config") {
        return {
          theme: "dark",
          font_size: 14,
          sidebar_width: 240,
          show_timestamps: true,
          compact_mode: false,
          streaming: true,
          model: "test-model",
        };
      }
      return {};
    });

    const { SettingsPanel } = await import("@/components/settings/SettingsPanel");
    const { unmount } = render(<SettingsPanel />);

    await screen.findByRole("button", { name: "Reload settings" });
    const alert = screen.getByRole("alert");
    fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(loadProviderProjection).toHaveBeenCalledTimes(2));
    expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === "get_config")).toHaveLength(1);

    unmount();
    useAppStore.setState(originalProviderState);
  });

  it("labels an empty provider projection as no data and lets the user refresh it", async () => {
    const { ProviderProjectionCard } = await import("@/components/provider/ProviderProjectionCard");
    const refresh = vi.fn();

    render(
      <ProviderProjectionCard
        projection={null}
        status="empty"
        error={null}
        onRetry={refresh}
      />,
    );

    const status = screen.getByRole("status");
    expect(status).toHaveTextContent("Provider capabilities");
    expect(status).toHaveTextContent("No provider capability projection was returned.");
    expect(status).not.toHaveTextContent("Provider projection unavailable");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();

    fireEvent.click(within(status).getByRole("button", { name: "Refresh" }));
    expect(refresh).toHaveBeenCalledTimes(1);
  });

  it("announces secondary panel loading without collapsing the workspace", async () => {
    useAppStore.setState({ activePanel: "settings" });

    render(<App />);

    expect(screen.getByRole("status", { name: "Loading workspace" })).toHaveClass("flex-1");
  });

  it("uses the displayed 1-9 navigation order for keyboard shortcuts", async () => {
    render(<App />);

    fireEvent.keyDown(window, { key: "9", ctrlKey: true });

    expect(useAppStore.getState().activePanel).toBe("debug");
  });

  it("honors the displayed zero shortcut for settings", async () => {
    render(<App />);

    fireEvent.keyDown(window, { key: "0", ctrlKey: true });

    expect(useAppStore.getState().activePanel).toBe("settings");
  });

  it("does not steal navigation shortcuts from an editing field", async () => {
    render(<App />);

    const input = screen.getByRole("textbox", { name: "Message Claw" });
    fireEvent.keyDown(input, { key: "9", ctrlKey: true });

    expect(useAppStore.getState().activePanel).toBe("chat");
  });

  it("closes mobile navigation after selection and preserves a focus route", async () => {
    render(<App />);

    expect(screen.getByRole("link", { name: "Skip to main content" })).toHaveAttribute(
      "href",
      "#main-content",
    );
    const main = screen.getByRole("main", { name: "Chat workspace" });
    expect(main).toHaveAttribute("tabindex", "-1");

    fireEvent.click(screen.getByRole("button", { name: "Open navigation" }));
    expect(screen.getByRole("button", { name: "Close navigation" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Dismiss navigation drawer" })).toBeInTheDocument();
    expect(document.body.style.overflow).toBe("hidden");

    fireEvent.click(screen.getByRole("button", { name: "Run Center" }));
    await waitFor(() => {
      expect(useAppStore.getState().activePanel).toBe("run-center");
      expect(useAppStore.getState().mobileNavOpen).toBe(false);
      expect(main).toHaveFocus();
    });
    expect(document.body.style.overflow).toBe("");
  });

  it("traps focus in the mobile drawer and inerts the workspace background", async () => {
    const previousMatchMedia = Object.getOwnPropertyDescriptor(window, "matchMedia");
    Object.defineProperty(window, "matchMedia", {
      configurable: true,
      value: (query: string) => ({
        matches: query.includes("767px") || query.includes("1279px"),
        media: query,
        onchange: null,
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
        addListener: vi.fn(),
        removeListener: vi.fn(),
        dispatchEvent: vi.fn(),
      }),
    });

    try {
      render(<App />);

      const trigger = screen.getByRole("button", { name: "Open navigation" });
      fireEvent.click(trigger);

      const drawer = screen.getByRole("dialog", { name: "Primary navigation" });
      const close = within(drawer).getByRole("button", { name: "Close navigation" });
      const language = within(drawer).getByRole("button", { name: "Switch language" });
      const navigationBackdrop = screen.getByRole("button", { name: "Dismiss navigation drawer" });
      const main = screen.getByRole("main", { name: "Chat workspace" });
      const skipLink = screen.getByRole("link", { name: "Skip to main content" });
      const railTrigger = document.querySelector(".workspace-rail-tab") as HTMLElement;
      const rail = document.getElementById("workspace-context-rail") as HTMLElement;

      expect(document.activeElement).toBe(close);
      expect((drawer as HTMLElement & { inert: boolean }).inert).toBe(false);
      await waitFor(() => expect(close).toHaveFocus());
      expect(drawer).toHaveAttribute("aria-modal", "true");
      expect(navigationBackdrop).toHaveAttribute("tabindex", "-1");
      expect((main as HTMLElement & { inert: boolean }).inert).toBe(true);
      expect(main).toHaveAttribute("inert", "");
      expect((skipLink as HTMLElement & { inert: boolean }).inert).toBe(true);
      expect((railTrigger as HTMLElement & { inert: boolean }).inert).toBe(true);
      expect((rail as HTMLElement & { inert: boolean }).inert).toBe(true);

      fireEvent.keyDown(close, { key: "Tab", shiftKey: true });
      expect(language).toHaveFocus();
      fireEvent.keyDown(language, { key: "Tab" });
      expect(close).toHaveFocus();

      fireEvent.keyDown(window, { key: "Escape" });
      await waitFor(() => expect(trigger).toHaveFocus());
      expect((main as HTMLElement & { inert: boolean }).inert).toBe(false);
      expect(main).not.toHaveAttribute("inert");
    } finally {
      if (previousMatchMedia) {
        Object.defineProperty(window, "matchMedia", previousMatchMedia);
      } else {
        Reflect.deleteProperty(window, "matchMedia");
      }
    }
  });

  it("closes the mobile drawer before leaving compact viewport mode", async () => {
    const previousMatchMedia = Object.getOwnPropertyDescriptor(window, "matchMedia");
    let compact = true;
    const listeners = new Map<string, Array<() => void>>();
    Object.defineProperty(window, "matchMedia", {
      configurable: true,
      value: (query: string) => ({
        get matches() {
          return query.includes("767px") ? compact : true;
        },
        media: query,
        onchange: null,
        addEventListener: (_event: string, listener: () => void) => {
          const callbacks = listeners.get(query) ?? [];
          callbacks.push(listener);
          listeners.set(query, callbacks);
        },
        removeEventListener: (_event: string, listener: () => void) => {
          const callbacks = listeners.get(query);
          if (!callbacks) return;
          const index = callbacks.indexOf(listener);
          if (index >= 0) callbacks.splice(index, 1);
        },
        addListener: vi.fn(),
        removeListener: vi.fn(),
        dispatchEvent: vi.fn(),
      }),
    });

    try {
      render(<App />);

      fireEvent.click(screen.getByRole("button", { name: "Open navigation" }));
      const main = screen.getByRole("main", { name: "Chat workspace" });
      await waitFor(() => {
        expect(useAppStore.getState().mobileNavOpen).toBe(true);
        expect((main as HTMLElement & { inert: boolean }).inert).toBe(true);
      });

      compact = false;
      for (const listener of listeners.get("(max-width: 767px)") ?? []) listener();

      await waitFor(() => {
        expect(useAppStore.getState().mobileNavOpen).toBe(false);
        expect((main as HTMLElement & { inert: boolean }).inert).toBe(false);
        expect(main).not.toHaveAttribute("inert");
      });
    } finally {
      if (previousMatchMedia) {
        Object.defineProperty(window, "matchMedia", previousMatchMedia);
      } else {
        Reflect.deleteProperty(window, "matchMedia");
      }
    }
  });

  it("isolates closed compact drawers and restores focus to the exact workspace rail trigger", async () => {
    const previousMatchMedia = Object.getOwnPropertyDescriptor(window, "matchMedia");
    const addEventListener = vi.fn();
    const removeEventListener = vi.fn();
    Object.defineProperty(window, "matchMedia", {
      configurable: true,
      value: (query: string) => ({
        matches: query.includes("767px") || query.includes("1279px"),
        media: query,
        onchange: null,
        addEventListener,
        removeEventListener,
        addListener: vi.fn(),
        removeListener: vi.fn(),
        dispatchEvent: vi.fn(),
      }),
    });

    try {
      const { unmount } = render(<App />);

      const rail = document.getElementById("workspace-context-rail");
      expect(rail).not.toBeNull();
      const trigger = document.querySelector(".workspace-rail-tab") as HTMLButtonElement;
      const main = screen.getByRole("main", { name: "Chat workspace" });
      const navigation = document.getElementById("primary-navigation") as HTMLElement;
      expect(rail).toHaveAttribute("aria-hidden", "true");
      expect((rail as HTMLElement & { inert: boolean }).inert).toBe(true);
      expect(rail).toHaveClass("motion-panel-closed");

      fireEvent.click(trigger);
      const dialog = await screen.findByRole("dialog", { name: "Workspace context" });
      const close = within(dialog).getByRole("button", { name: "Close workspace details" });
      const dialogButtons = within(dialog).getAllByRole("button");
      const lastQuickAccess = dialogButtons[dialogButtons.length - 1];
      await waitFor(() => expect(close).toHaveFocus());
      expect(trigger).toHaveAttribute("aria-haspopup", "dialog");
      expect(dialog).toHaveAttribute("aria-modal", "true");
      expect((rail as HTMLElement & { inert: boolean }).inert).toBe(false);
      expect(rail).toHaveClass("motion-panel-open");
      expect((main as HTMLElement & { inert: boolean }).inert).toBe(true);
      expect((navigation as HTMLElement & { inert: boolean }).inert).toBe(true);
      expect(document.body.style.overflow).toBe("hidden");

      fireEvent.keyDown(close, { key: "Tab", shiftKey: true });
      expect(lastQuickAccess).toHaveFocus();
      fireEvent.keyDown(lastQuickAccess, { key: "Tab" });
      expect(close).toHaveFocus();

      fireEvent.click(screen.getByRole("button", { name: "Dismiss workspace details" }));
      await waitFor(() => expect(trigger).toHaveFocus());
      expect(rail).toHaveAttribute("aria-hidden", "true");
      expect((rail as HTMLElement & { inert: boolean }).inert).toBe(true);
      expect((main as HTMLElement & { inert: boolean }).inert).toBe(false);
      expect((navigation as HTMLElement & { inert: boolean }).inert).toBe(true);
      expect(document.body.style.overflow).toBe("");

      fireEvent.click(trigger);
      await screen.findByRole("dialog", { name: "Workspace context" });
      fireEvent.keyDown(window, { key: "Escape" });
      await waitFor(() => expect(trigger).toHaveFocus());
      expect(addEventListener).toHaveBeenCalled();

      fireEvent.click(trigger);
      const navigationDialog = await screen.findByRole("dialog", { name: "Workspace context" });
      expect(within(navigationDialog).getByText("Active workspace")).toBeInTheDocument();
      fireEvent.click(within(navigationDialog).getByRole("button", { name: "Manage" }));
      await waitFor(() => {
        expect(useAppStore.getState().activePanel).toBe("worktree");
        expect(main).toHaveFocus();
      });
      unmount();
      await waitFor(() => expect(removeEventListener).toHaveBeenCalled());
    } finally {
      if (previousMatchMedia) {
        Object.defineProperty(window, "matchMedia", previousMatchMedia);
      } else {
        Reflect.deleteProperty(window, "matchMedia");
      }
    }
  });

  it("closes the workspace rail before leaving compact modal mode", async () => {
    const previousMatchMedia = Object.getOwnPropertyDescriptor(window, "matchMedia");
    let compact = true;
    const listeners = new Map<string, Array<() => void>>();
    Object.defineProperty(window, "matchMedia", {
      configurable: true,
      value: (query: string) => ({
        get matches() {
          return query.includes("1279px") ? compact : false;
        },
        media: query,
        onchange: null,
        addEventListener: (_event: string, listener: () => void) => {
          const callbacks = listeners.get(query) ?? [];
          callbacks.push(listener);
          listeners.set(query, callbacks);
        },
        removeEventListener: vi.fn(),
        addListener: vi.fn(),
        removeListener: vi.fn(),
        dispatchEvent: vi.fn(),
      }),
    });

    try {
      render(<App />);

      const trigger = document.querySelector(".workspace-rail-tab") as HTMLButtonElement;
      const main = screen.getByRole("main", { name: "Chat workspace" });
      fireEvent.click(trigger);
      await screen.findByRole("dialog", { name: "Workspace context" });
      expect((main as HTMLElement & { inert: boolean }).inert).toBe(true);

      compact = false;
      for (const listener of listeners.get("(max-width: 1279px)") ?? []) listener();

      await waitFor(() => {
        expect(screen.queryByRole("dialog", { name: "Workspace context" })).not.toBeInTheDocument();
        expect((main as HTMLElement & { inert: boolean }).inert).toBe(false);
        expect(document.body.style.overflow).toBe("");
      });
    } finally {
      if (previousMatchMedia) {
        Object.defineProperty(window, "matchMedia", previousMatchMedia);
      } else {
        Reflect.deleteProperty(window, "matchMedia");
      }
    }
  });

  it("closes a tablet rail on the mobile breakpoint while preserving an initially mobile drawer", async () => {
    const previousMatchMedia = Object.getOwnPropertyDescriptor(window, "matchMedia");
    const compact = true;
    let mobile = false;
    const listeners = new Map<string, Array<() => void>>();
    Object.defineProperty(window, "matchMedia", {
      configurable: true,
      value: (query: string) => ({
        get matches() {
          return query.includes("767px") ? mobile : compact;
        },
        media: query,
        onchange: null,
        addEventListener: (_event: string, listener: () => void) => {
          const callbacks = listeners.get(query) ?? [];
          callbacks.push(listener);
          listeners.set(query, callbacks);
        },
        removeEventListener: vi.fn(),
        addListener: vi.fn(),
        removeListener: vi.fn(),
        dispatchEvent: vi.fn(),
      }),
    });

    try {
      const firstRender = render(<App />);
      const tabletTrigger = document.querySelector(".workspace-rail-tab") as HTMLButtonElement;
      const main = screen.getByRole("main", { name: "Chat workspace" });

      fireEvent.click(tabletTrigger);
      await screen.findByRole("dialog", { name: "Workspace context" });
      expect((main as HTMLElement & { inert: boolean }).inert).toBe(true);
      expect(document.body.style.overflow).toBe("hidden");

      act(() => {
        mobile = true;
        for (const listener of listeners.get("(max-width: 767px)") ?? []) listener();
      });

      await waitFor(() => {
        expect(screen.queryByRole("dialog", { name: "Workspace context" })).not.toBeInTheDocument();
        expect((main as HTMLElement & { inert: boolean }).inert).toBe(false);
        expect(main).not.toHaveAttribute("inert");
        expect(document.body.style.overflow).toBe("");
        expect([main, tabletTrigger]).toContain(document.activeElement);
      });

      firstRender.unmount();
      const secondRender = render(<App />);
      const mobileHeader = document.querySelector(".app-mobile-header") as HTMLElement;
      fireEvent.click(within(mobileHeader).getByRole("button", { name: "Open workspace details" }));
      await screen.findByRole("dialog", { name: "Workspace context" });
      secondRender.unmount();
    } finally {
      if (previousMatchMedia) {
        Object.defineProperty(window, "matchMedia", previousMatchMedia);
      } else {
        Reflect.deleteProperty(window, "matchMedia");
      }
    }
  });

  it("makes the document root the single owner of theme state", async () => {
    document.documentElement.classList.add("dark");
    useAppStore.setState({ isDarkMode: false });

    render(<App />);

    await waitFor(() => expect(document.documentElement).not.toHaveClass("dark"));
  });

  it("keeps the brand mark monochrome and the inspector adaptive", async () => {
    render(<App />);

    expect(document.querySelector('svg path[stroke="currentColor"]')).toBeInTheDocument();
    expect(document.querySelector("svg defs")).not.toBeInTheDocument();

    const rail = screen.getByRole("complementary", { name: "Workspace context" });
    expect(rail).toHaveClass("xl:static", "xl:w-[var(--workspace-rail-width)]");
    expect(screen.getAllByRole("button", { name: "Open workspace details" }).some((button) => button.classList.contains("xl:hidden"))).toBe(true);
  });

  it("uses product glyphs for primary navigation while keeping familiar actions separate", async () => {
    render(<App />);

    const primaryNavigation = screen.getByRole("complementary", { name: "Primary navigation" });
    const runCenter = within(primaryNavigation).getByRole("button", { name: /Run Center/ });
    expect(runCenter.querySelector("svg")).toHaveAttribute("viewBox", "0 0 24 24");
    expect(runCenter.querySelector("svg")).toHaveAttribute("aria-hidden", "true");
    expect(runCenter.querySelector("circle")).toBeInTheDocument();
  });

  it("renders ECC review controls and provider limitations from durable projections", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const cycle = {
      cycle_id: "ecc:run-ui",
      run_id: "run-ui",
      request_id: "request-ui",
      snapshot_fingerprint: "fp-ui",
      stage: "corrected",
      score: 82,
      signals: ["reflection_issue"],
      corrections: [{ type: "review_learning_candidate" }],
      candidate_reference: "candidate:ui",
      audit_reference: null,
      review_status: "pending",
      observed_at: "now",
      corrected_at: null,
      verified_at: null,
      closed_at: null,
      updated_at: "now",
      verdict: null,
      verdict_source: null,
      verdict_provenance: null,
    };
    const run = {
      thread_id: "thread-ui",
      request_id: "request-ui",
      run_id: "run-ui",
      trace_id: "trace-ui",
      agent_id: "default-agent",
      snapshot_fingerprint: "fp-ui",
      state: "completed_pending_ack",
      sequence: 4,
      messages: [],
      pending_action: null,
      error: null,
      recovery_required: false,
      ack_required: true,
      ecc: cycle,
    } as const;
    vi.mocked(confirm).mockResolvedValue(true);
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_runtime_lifecycle") return { active_runs: [run] };
      if (command === "list_ecc_cycles") return [cycle];
      if (command === "get_provider_projection") return {
        providerName: "anthropic",
        model: "claude",
        generation: 3,
        snapshotFingerprint: "fp-ui",
        available: true,
        capabilities: { tools: true, streaming_tool_calls: false, model_discovery: true, structured_output: false, multimodal_input: false },
        limitations: [{ capability: "streaming_tool_calls", state: "unavailable", reason: "durable non-streaming required" }],
      };
      if (command === "review_ecc_cycle") return { ...cycle, review_status: "approved" };
      return {};
    });
    const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
    render(<RunCenterPanel />);

    expect(await screen.findByText("Provider capabilities")).toBeInTheDocument();
    expect(await screen.findByText("Learning candidate")).toBeInTheDocument();
    fireEvent.click(await screen.findByRole("button", { name: "Approve candidate" }));

    await waitFor(() => expect(invoke).toHaveBeenCalledWith("review_ecc_cycle", {
      cycleId: "ecc:run-ui",
      decision: "approve",
    }));
  });

  it("offers operator adjudication only while the environment has not decided", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const baseCycle = {
      cycle_id: "ecc:run-ui",
      run_id: "run-ui",
      request_id: "request-ui",
      snapshot_fingerprint: "fp-ui",
      stage: "corrected" as const,
      score: 82,
      signals: [],
      corrections: [],
      candidate_reference: null,
      audit_reference: null,
      review_status: "not_required" as const,
      observed_at: "now",
      corrected_at: null,
      verified_at: null,
      closed_at: null,
      updated_at: "now",
      verdict: null,
      verdict_source: null,
      verdict_provenance: null,
    };
    const pendingAction = {
      run_id: "graph:run-9",
      action_id: "action-9",
      tool_name: "robot_control",
      reason: "operator observed the motion complete",
    };
    const run = (pending_action: typeof pendingAction | null) => ({
      thread_id: "thread-ui",
      request_id: "request-ui",
      run_id: "run-ui",
      trace_id: "trace-ui",
      agent_id: "default-agent",
      snapshot_fingerprint: "fp-ui",
      state: "recovery_required" as const,
      sequence: 4,
      messages: [],
      pending_action,
      error: null,
      recovery_required: true,
      ack_required: false,
      ecc: null,
    });
    vi.mocked(confirm).mockResolvedValue(true);
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_runtime_lifecycle") return { active_runs: [run(pendingAction)] };
      if (command === "list_ecc_cycles") return [baseCycle];
      if (command === "adjudicate_ecc_cycle") {
        return { ...baseCycle, verdict: "operator_success", verdict_source: "operator", verdict_provenance: "[]" };
      }
      if (command === "get_provider_projection") return null;
      return {};
    });

    const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
    render(<RunCenterPanel />);

    // An undecided cycle is labelled unknown, never as a success.
    expect(await screen.findByText("Not decided by the environment")).toBeInTheDocument();
    fireEvent.click(await screen.findByRole("button", { name: "Confirm action succeeded" }));

    await waitFor(() => expect(invoke).toHaveBeenCalledWith("adjudicate_ecc_cycle", {
      cycleId: "ecc:run-ui",
      action: pendingAction,
      succeeded: true,
    }));
  });

  it("hides operator adjudication once the environment decided the verdict", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const decided = {
      cycle_id: "ecc:run-ui",
      run_id: "run-ui",
      request_id: "request-ui",
      snapshot_fingerprint: "fp-ui",
      stage: "verified" as const,
      score: 90,
      signals: ["environment_success" as const],
      corrections: [],
      candidate_reference: "candidate:ui",
      audit_reference: null,
      review_status: "pending" as const,
      observed_at: "now",
      corrected_at: null,
      verified_at: null,
      closed_at: null,
      updated_at: "now",
      verdict: "env_success" as const,
      verdict_source: "device_ack" as const,
      verdict_provenance: "[]",
    };
    const run = {
      thread_id: "thread-ui",
      request_id: "request-ui",
      run_id: "run-ui",
      trace_id: "trace-ui",
      agent_id: "default-agent",
      snapshot_fingerprint: "fp-ui",
      state: "recovery_required" as const,
      sequence: 4,
      messages: [],
      pending_action: {
        run_id: "graph:run-9",
        action_id: "action-9",
        tool_name: "robot_control",
        reason: "unobservable",
      },
      error: null,
      recovery_required: true,
      ack_required: false,
      ecc: decided,
    };
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_runtime_lifecycle") return { active_runs: [run] };
      if (command === "list_ecc_cycles") return [decided];
      if (command === "get_provider_projection") return null;
      return {};
    });

    const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
    render(<RunCenterPanel />);

    expect(await screen.findByText("Environment confirmed success")).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Confirm action succeeded" }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Confirm action had no effect" }),
    ).not.toBeInTheDocument();
  });

  it("marks Run Center refresh busy without making the live region cover the run list", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const refreshRuntimeLifecycle = vi.fn(() => new Promise<void>(() => undefined));
    useAppStore.setState({
      runs: {},
      eccCycles: {},
      runtimeLifecycleStatus: "ready",
      providerProjectionStatus: "unavailable",
      loadRuntimeLifecycle: refreshRuntimeLifecycle,
      loadEccCycles: vi.fn().mockResolvedValue(undefined),
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
    });

    const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
    render(<RunCenterPanel />);

    const refresh = await screen.findByRole("button", { name: /Refreshing run center/ });
    expect(refresh).toBeDisabled();
    expect(refresh).toHaveAttribute("aria-busy", "true");
    const scrollRegion = document.querySelector(".overflow-y-auto");
    expect(scrollRegion).not.toHaveAttribute("aria-live");
  });

  it("offers a safe retry when durable run loading fails", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const refreshRuntimeLifecycle = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      runs: {},
      eccCycles: {},
      runtimeLifecycleStatus: "error",
      runtimeLifecycleError: "durable state unavailable",
      providerProjectionStatus: "unavailable",
      loadRuntimeLifecycle: refreshRuntimeLifecycle,
      loadEccCycles: vi.fn().mockResolvedValue(undefined),
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
    });

    const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
    render(<RunCenterPanel />);

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Run Center could not load durable state");
    fireEvent.click(within(alert).getByRole("button", { name: "Retry loading runs" }));
    await waitFor(() => expect(refreshRuntimeLifecycle).toHaveBeenCalledTimes(2));
  });

  it("retries a failed provider projection once from Run Center", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const loadProviderProjection = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      runs: {},
      eccCycles: {},
      runtimeLifecycleStatus: "ready",
      eccStatus: "ready",
      providerProjection: null,
      providerProjectionStatus: "error",
      providerProjectionError: "get_provider_projection failed",
      loadRuntimeLifecycle: vi.fn().mockResolvedValue(undefined),
      loadEccCycles: vi.fn().mockResolvedValue(undefined),
      loadProviderProjection,
    });

    const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
    render(<RunCenterPanel />);

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("get_provider_projection failed");
    fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(loadProviderProjection).toHaveBeenCalledTimes(2));
  });

  it("wraps long pending action details inside narrow run cards", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const toolName = `tool-${"x".repeat(180)}`;
    const reason = `reason-${"y".repeat(240)}`;
    useAppStore.setState({
      runs: {
        "run-overflow": {
          thread_id: "thread-overflow",
          request_id: "request-overflow",
          run_id: "run-overflow",
          trace_id: "trace-overflow",
          agent_id: "agent-overflow",
          snapshot_fingerprint: "fp-overflow",
          state: "waiting_confirmation",
          sequence: 1,
          messages: [],
          pending_action: { run_id: "run-overflow", action_id: "action-overflow", tool_name: toolName, reason },
          error: null,
          recovery_required: false,
          ack_required: false,
          ecc: null,
        },
      },
      runtimeLifecycleStatus: "ready",
      providerProjectionStatus: "unavailable",
      loadRuntimeLifecycle: vi.fn().mockResolvedValue(undefined),
      loadEccCycles: vi.fn().mockResolvedValue(undefined),
      loadEccCycle: vi.fn().mockResolvedValue(undefined),
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
    });

    const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
    render(<RunCenterPanel />);

    const tool = await screen.findByText(toolName);
    const reasonText = screen.getByText(reason);
    expect(tool).toHaveClass("min-w-0", "break-words");
    expect(reasonText).toHaveClass("min-w-0", "break-words");
    expect(tool.closest("article")).toHaveClass("min-w-0");
  });

  it("shows explicit Unavailable for a run without a durable agent id or pending action", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    useAppStore.setState({
      runs: {
        "run-sparse": {
          thread_id: "thread-sparse",
          request_id: "request-sparse",
          run_id: "run-sparse",
          trace_id: "trace-sparse",
          // The event contract permits a missing agent id.
          agent_id: null,
          snapshot_fingerprint: "fp-sparse",
          state: "waiting_confirmation",
          sequence: 1,
          messages: [],
          // An operator wait with no durable pending action must not be
          // rendered from synthesized values.
          pending_action: null,
          error: null,
          recovery_required: false,
          ack_required: false,
          ecc: null,
        },
      },
      runtimeLifecycleStatus: "ready",
      providerProjectionStatus: "unavailable",
      loadRuntimeLifecycle: vi.fn().mockResolvedValue(undefined),
      loadEccCycles: vi.fn().mockResolvedValue(undefined),
      loadEccCycle: vi.fn().mockResolvedValue(undefined),
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
    });

    const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
    const { container } = render(<RunCenterPanel />);

    await screen.findByText("Agent unavailable");
    expect(screen.getByText("The runtime reported an operator wait without pending action details.")).toBeInTheDocument();
    expect(screen.queryByText("default-agent")).not.toBeInTheDocument();
    expect(screen.queryByText("unknown")).not.toBeInTheDocument();
    expect(screen.queryByText("operator action required")).not.toBeInTheDocument();
    expect(container.textContent).not.toContain("default-agent");
  });

  it("warns that a bounded run projection may under-report its count", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const { MAX_PROJECTED_RUNS } = await import("@/store/appStore");
    useAppStore.setState({
      runs: Object.fromEntries(
        Array.from({ length: MAX_PROJECTED_RUNS }, (_, index) => [
          `run-${index}`,
          {
            thread_id: "thread-1",
            request_id: `request-${index}`,
            run_id: `run-${index}`,
            trace_id: `trace-${index}`,
            agent_id: `agent-${index}`,
            snapshot_fingerprint: "fp-1",
            state: "running" as const,
            sequence: index,
            messages: [],
            pending_action: null,
            error: null,
            recovery_required: false,
            ack_required: false,
            ecc: null,
          },
        ]),
      ),
      runtimeLifecycleStatus: "ready",
      providerProjectionStatus: "unavailable",
      loadRuntimeLifecycle: vi.fn().mockResolvedValue(undefined),
      loadEccCycles: vi.fn().mockResolvedValue(undefined),
      loadEccCycle: vi.fn().mockResolvedValue(undefined),
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
    });

    const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
    render(<RunCenterPanel />);

    expect(
      await screen.findByText(`Showing ${MAX_PROJECTED_RUNS} of ${MAX_PROJECTED_RUNS} runs`),
    ).toBeInTheDocument();
  });

  it("reveals robot confirmation metadata only when the backend supplies it", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    useAppStore.setState({
      runs: {
        "run-robot": {
          thread_id: "thread-robot",
          request_id: "request-robot",
          run_id: "run-robot",
          trace_id: "trace-robot",
          agent_id: "agent-robot",
          snapshot_fingerprint: "fp-robot",
          state: "waiting_confirmation",
          sequence: 2,
          messages: [],
          pending_action: {
            run_id: "run-robot",
            action_id: "action-robot",
            tool_name: "robot_control",
            reason: "operator confirmation required",
            robot: {
              device_id: "robot-1",
              assurance_mode: "guarded",
              speed_mm_s: 120,
              duration_ms: 500,
              estimated_stop_distance_mm: 80,
            },
          },
          error: null,
          recovery_required: false,
          ack_required: false,
          ecc: null,
        },
      },
      runtimeLifecycleStatus: "ready",
      providerProjectionStatus: "unavailable",
      loadRuntimeLifecycle: vi.fn().mockResolvedValue(undefined),
      loadEccCycles: vi.fn().mockResolvedValue(undefined),
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
    });

    const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
    render(<RunCenterPanel />);

    expect(await screen.findByText("robot-1")).toBeInTheDocument();
    expect(screen.getByText("120 mm/s")).toBeInTheDocument();
    expect(screen.getByText("500 ms")).toBeInTheDocument();
    expect(screen.getByText("80 mm")).toBeInTheDocument();
  });

  it("keeps recovery-required runs visible with automatic retry disabled", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    useAppStore.setState({
      runs: {
        "run-recovery": {
          thread_id: "thread-recovery",
          request_id: "request-recovery",
          run_id: "run-recovery",
          trace_id: "trace-recovery",
          agent_id: "agent-recovery",
          snapshot_fingerprint: "fp-recovery",
          state: "recovery_required",
          sequence: 5,
          messages: [],
          pending_action: {
            run_id: "run-recovery",
            action_id: "action-recovery",
            tool_name: "robot_control",
            reason: "device acknowledgement is unknown",
          },
          error: null,
          recovery_required: true,
          ack_required: false,
          ecc: null,
        },
      },
      runtimeLifecycleStatus: "ready",
      providerProjectionStatus: "unavailable",
      loadRuntimeLifecycle: vi.fn().mockResolvedValue(undefined),
      loadEccCycles: vi.fn().mockResolvedValue(undefined),
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
    });

    const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
    render(<RunCenterPanel />);

    const row = await screen.findByRole("article", { name: "Run run-recovery" });
    expect(row).toHaveTextContent("Manual recovery required");
    expect(row).toHaveTextContent("Manual recovery is required. Automatic retry is disabled.");
    expect(row.querySelector("button")?.getAttribute("aria-label")).toMatch(/Cancel run/);
    expect(row.querySelector("button")?.getAttribute("aria-busy")).toBe("false");
    expect(screen.queryByRole("button", { name: "Review confirmation" })).not.toBeInTheDocument();
  });

  it("loads missing ECC data through the single batch projection", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const run = (runId: string, sequence: number) => ({
      thread_id: `thread-${runId}`,
      request_id: `request-${runId}`,
      run_id: runId,
      trace_id: `trace-${runId}`,
      agent_id: "default-agent",
      snapshot_fingerprint: `fp-${runId}`,
      state: "running" as const,
      sequence,
      messages: [],
      pending_action: null,
      error: null,
      recovery_required: false,
      ack_required: false,
      ecc: null,
    });
    const loadEccCycles = vi.fn().mockResolvedValue(undefined);
    const loadEccCycle = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      runs: { "run-a": run("run-a", 2), "run-b": run("run-b", 1) },
      eccCycles: {},
      runtimeLifecycleStatus: "ready",
      eccStatus: "ready",
      providerProjectionStatus: "unavailable",
      loadRuntimeLifecycle: vi.fn().mockResolvedValue(undefined),
      loadEccCycles,
      loadEccCycle,
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
    });

    const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
    render(<RunCenterPanel />);

    await waitFor(() => expect(loadEccCycles).toHaveBeenCalledOnce());
    expect(loadEccCycle).not.toHaveBeenCalled();
    expect(vi.mocked(invoke).mock.calls.some(([command]) => command === "get_ecc_cycle")).toBe(false);
  });

  it("keeps first ECC match semantics while indexing cycles once per render", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const firstCycle = {
      cycle_id: "ecc:first",
      run_id: "run-indexed",
      request_id: "request-indexed",
      snapshot_fingerprint: "fp-indexed",
      stage: "corrected" as const,
      score: 80,
      signals: [],
      corrections: [],
      candidate_reference: "candidate:first",
      audit_reference: null,
      review_status: "not_required" as const,
      observed_at: "now",
      corrected_at: null,
      verified_at: null,
      closed_at: null,
      updated_at: "now",
      verdict: null,
      verdict_source: null,
      verdict_provenance: null,
    };
    const secondCycle = { ...firstCycle, cycle_id: "ecc:second", candidate_reference: "candidate:second" };
    useAppStore.setState({
      runs: {
        "run-indexed": {
          thread_id: "thread-indexed",
          request_id: "request-indexed",
          run_id: "run-indexed",
          trace_id: "trace-indexed",
          agent_id: "default-agent",
          snapshot_fingerprint: "fp-indexed",
          state: "completed" as const,
          sequence: 1,
          messages: [],
          pending_action: null,
          error: null,
          recovery_required: false,
          ack_required: false,
          ecc: null,
        },
      },
      eccCycles: { "ecc:first": firstCycle, "ecc:second": secondCycle },
      runtimeLifecycleStatus: "ready",
      eccStatus: "ready",
      providerProjectionStatus: "unavailable",
      loadRuntimeLifecycle: vi.fn().mockResolvedValue(undefined),
      loadEccCycles: vi.fn().mockResolvedValue(undefined),
      loadEccCycle: vi.fn().mockResolvedValue(undefined),
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
    });

    const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
    render(<RunCenterPanel />);

    expect(await screen.findByText(/candidate:first/)).toBeInTheDocument();
    expect(screen.queryByText(/candidate:second/)).not.toBeInTheDocument();
  });

  it("surfaces one accessible ECC batch retry after a projection error", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const loadEccCycles = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      runs: {},
      eccCycles: {},
      runtimeLifecycleStatus: "ready",
      eccStatus: "error",
      eccError: "list_ecc_cycles failed",
      providerProjectionStatus: "unavailable",
      loadRuntimeLifecycle: vi.fn().mockResolvedValue(undefined),
      loadEccCycles,
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
    });

    const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
    render(<RunCenterPanel />);

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Could not load ECC review data.");
    expect(alert).toHaveTextContent("list_ecc_cycles failed");
    expect(within(alert).getAllByRole("button")).toHaveLength(1);
    fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(loadEccCycles).toHaveBeenCalledTimes(2));
  });

  it("sends image attachments through the multimodal composer contract", async () => {
    const { ChatInput } = await import("@/components/chat/ChatInput");
    const onSend = vi.fn().mockResolvedValue(true);
    render(<ChatInput onSend={onSend} isLoading={false} />);

    const file = new File([new Uint8Array([1, 2, 3])], "diagram.png", { type: "image/png" });
    Object.defineProperty(file, "arrayBuffer", {
      configurable: true,
      value: async () => new Uint8Array([1, 2, 3]).buffer,
    });
    const input = document.querySelector('input[type="file"]');
    expect(input).not.toBeNull();
    fireEvent.change(input as HTMLInputElement, { target: { files: [file] } });

    await screen.findByText("diagram.png");
    fireEvent.change(screen.getByRole("textbox", { name: "Message Claw" }), {
      target: { value: "Describe this image" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));

    await waitFor(() => expect(onSend).toHaveBeenCalledWith("Describe this image", [
      { type: "image_base64", media_type: "image/png", data: "AQID", detail: "auto" },
    ]));
    expect(screen.getByRole("textbox", { name: "Message Claw" })).toHaveValue("");
    expect(screen.queryByText("diagram.png")).not.toBeInTheDocument();
  });

  it("checks complete UTF-8 JSON input at send time and rejects oversized images before reading", async () => {
    const { ChatInput } = await import("@/components/chat/ChatInput");
    const onSend = vi.fn().mockResolvedValue(true);
    const { unmount } = render(<ChatInput onSend={onSend} isLoading={false} />);
    try {
      const textbox = screen.getByRole("textbox", { name: "Message Claw" });
      for (const value of ["中".repeat(Math.ceil(8 * 1024 * 1024 / 3)), '"'.repeat(4 * 1024 * 1024)]) {
        fireEvent.change(textbox, { target: { value } });
        fireEvent.click(screen.getByRole("button", { name: "Send message" }));
        await screen.findByRole("alert");
        expect(onSend).not.toHaveBeenCalled();
        expect(textbox).toHaveValue(value);
      }
      fireEvent.change(textbox, { target: { value: "smaller draft" } });
      const file = new File([new Uint8Array([1])], "oversized.png", { type: "image/png" });
      Object.defineProperty(file, "size", { value: 8 * 1024 * 1024 });
      const read = vi.fn().mockResolvedValue(new Uint8Array([1]).buffer);
      Object.defineProperty(file, "arrayBuffer", { value: read });
      fireEvent.change(document.querySelector('input[type="file"]') as HTMLInputElement, { target: { files: [file] } });
      await screen.findByRole("alert");
      expect(read).not.toHaveBeenCalled();
      expect(screen.queryByText("oversized.png")).not.toBeInTheDocument();
      fireEvent.click(screen.getByRole("button", { name: "Send message" }));
      await waitFor(() => expect(onSend).toHaveBeenCalledOnce());
      expect(onSend).toHaveBeenCalledWith("smaller draft", []);
    } finally { unmount(); }
  });

  it("accepts text files through drag and drop", async () => {
    const { ChatInput } = await import("@/components/chat/ChatInput");
    const onSend = vi.fn().mockResolvedValue(true);
    render(<ChatInput onSend={onSend} isLoading={false} />);

    const file = new File(["# Notes\n\nhello"], "notes.md", { type: "text/markdown" });
    Object.defineProperty(file, "text", {
      configurable: true,
      value: async () => "# Notes\n\nhello",
    });
    const textbox = screen.getByRole("textbox", { name: "Message Claw" });
    fireEvent.drop(textbox, {
      dataTransfer: { files: [file], types: ["Files"] },
    });

    await screen.findByText("notes.md");
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));

    await waitFor(() => expect(onSend).toHaveBeenCalledWith("", [
      { type: "file_text", name: "notes.md", media_type: "text/markdown", text: "# Notes\n\nhello" },
    ]));
    expect(screen.queryByText("notes.md")).not.toBeInTheDocument();
  });

  it("keeps the hidden file input out of the accessibility tree and tab order", async () => {
    const { ChatInput } = await import("@/components/chat/ChatInput");
    render(<ChatInput onSend={vi.fn().mockResolvedValue(true)} isLoading={false} />);

    const fileInput = document.querySelector('input[type="file"]');
    expect(fileInput).not.toBeNull();
    expect(fileInput).toHaveAttribute("aria-hidden", "true");
    expect(fileInput).toHaveAttribute("tabindex", "-1");
    expect(fileInput).not.toHaveAttribute("aria-label");
    const attachButton = screen.getByRole("button", { name: "Attach files" });
    expect(screen.getAllByRole("button", { name: "Attach files" })).toHaveLength(1);
    expect(attachButton).toHaveClass("min-h-11", "min-w-11");
  });

  it("keeps the draft and announces when sending does not start", async () => {
    const { ChatInput } = await import("@/components/chat/ChatInput");
    const onSend = vi.fn().mockResolvedValue(false);
    render(<ChatInput onSend={onSend} isLoading={false} />);

    const textbox = screen.getByRole("textbox", { name: "Message Claw" });
    fireEvent.change(textbox, { target: { value: "Keep this draft" } });
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));

    await waitFor(() => expect(onSend).toHaveBeenCalledWith("Keep this draft", []));
    expect(textbox).toHaveValue("Keep this draft");
    expect(screen.getByRole("alert")).toHaveTextContent("Send did not start");
  });

  it("keeps the draft and announces when sending rejects", async () => {
    const { ChatInput } = await import("@/components/chat/ChatInput");
    const onSend = vi.fn().mockRejectedValue(new Error("offline"));
    render(<ChatInput onSend={onSend} isLoading={false} />);

    const textbox = screen.getByRole("textbox", { name: "Message Claw" });
    fireEvent.change(textbox, { target: { value: "Retry this draft" } });
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));

    await waitFor(() => expect(onSend).toHaveBeenCalledWith("Retry this draft", []));
    expect(textbox).toHaveValue("Retry this draft");
    expect(screen.getByRole("alert")).toHaveTextContent("Send did not start");
  });

  it("does not send Enter while an IME composition is active", async () => {
    const { ChatInput } = await import("@/components/chat/ChatInput");
    const onSend = vi.fn().mockResolvedValue(true);
    render(<ChatInput onSend={onSend} isLoading={false} />);

    const textbox = screen.getByRole("textbox", { name: "Message Claw" });
    fireEvent.change(textbox, { target: { value: "正在输入" } });
    fireEvent.keyDown(textbox, { key: "Enter", isComposing: true });

    expect(onSend).not.toHaveBeenCalled();
    expect(textbox).toHaveValue("正在输入");
  });

  it("sends an empty-state suggestion", async () => {
    const sendMessage = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({ sendMessage });
    const { ChatPanel } = await import("@/components/chat/ChatPanel");
    render(<ChatPanel />);

    fireEvent.click(screen.getByRole("button", { name: "Explain the project architecture" }));

    expect(sendMessage).toHaveBeenCalledWith("Explain the project architecture");
  });

  it("keeps the chat title on one line at medium widths", async () => {
    const { ChatPanel } = await import("@/components/chat/ChatPanel");
    render(<ChatPanel />);

    expect(screen.getByRole("heading", { level: 1 })).toHaveClass(
      "shrink-0",
      "whitespace-nowrap",
    );
    expect(screen.getByText(/0 (messages|条消息)/)).toHaveClass("whitespace-nowrap");
  });

  it("labels tool results without changing the assistant label", async () => {
    const { MessageBubble } = await import("@/components/chat/MessageBubble");
    const timestamp = new Date().toISOString();

    render(
      <>
        <MessageBubble
          message={{ id: "tool-result", role: "tool", content: "Tool result", timestamp }}
        />
        <MessageBubble
          message={{ id: "assistant-result", role: "assistant", content: "Assistant answer", timestamp }}
        />
        <MessageBubble message={{ id: "user-message", role: "user", content: "User prompt", timestamp }} />
        <MessageBubble message={{ id: "system-message", role: "system", content: "System notice", timestamp }} />
      </>,
    );

    expect(screen.getByText("Tool")).toBeInTheDocument();
    expect(screen.getByText("Claw")).toBeInTheDocument();
    expect(screen.getByText("You")).toBeInTheDocument();
    expect(screen.getByText("System")).toBeInTheDocument();
  });

  it("hides the timestamp for history messages whose time is unknown", async () => {
    const { MessageBubble } = await import("@/components/chat/MessageBubble");
    const { container } = render(
      <MessageBubble
        message={{
          id: "history-without-time",
          role: "assistant",
          content: "Historical answer",
          timestamp: null,
        }}
      />,
    );

    expect(container.querySelector("span.text-text-muted")).not.toBeInTheDocument();
  });

  it("localizes the run projection unavailable states in both locales", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    useAppStore.setState({
      runs: {
        "run-sparse": {
          thread_id: "thread-sparse",
          request_id: "request-sparse",
          run_id: "run-sparse",
          trace_id: "trace-sparse",
          agent_id: null,
          snapshot_fingerprint: "fp-sparse",
          state: "recovery_required",
          sequence: 1,
          messages: [],
          pending_action: null,
          error: null,
          recovery_required: true,
          ack_required: false,
          ecc: null,
        },
      },
      runtimeLifecycleStatus: "ready",
      providerProjectionStatus: "unavailable",
      loadRuntimeLifecycle: vi.fn().mockResolvedValue(undefined),
      loadEccCycles: vi.fn().mockResolvedValue(undefined),
      loadEccCycle: vi.fn().mockResolvedValue(undefined),
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
    });

    const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
    const { I18nProvider } = await import("@/i18n");

    for (const [locale, agentLabel, pendingLabel] of [
      ["en", "Agent unavailable", "The runtime reported an operator wait without pending action details."],
      ["zh-CN", "Agent 不可用", "运行时报告需要人工介入，但未提供待处理操作详情。"],
    ] as const) {
      window.localStorage.setItem("claw-locale", locale);
      const view = render(
        <I18nProvider>
          <RunCenterPanel />
        </I18nProvider>,
      );
      expect(screen.getByText(agentLabel)).toBeInTheDocument();
      expect(screen.getByText(pendingLabel)).toBeInTheDocument();
      view.unmount();
    }
    window.localStorage.removeItem("claw-locale");
  });

  it("localizes the HTML preview accessible name and token usage", async () => {
    const { MessageBubble } = await import("@/components/chat/MessageBubble");
    const { I18nProvider } = await import("@/i18n");

    const usageMessage = {
      id: "with-usage",
      role: "assistant" as const,
      content: "<p>preview body</p>",
      timestamp: new Date().toISOString(),
      usage: { promptTokens: 3, completionTokens: 4, totalTokens: 7 },
    };

    for (const [locale, previewTitle, tokenLabel] of [
      ["en", "HTML preview", "7 tokens"],
      ["zh-CN", "HTML 预览", "7 个 token"],
    ] as const) {
      window.localStorage.setItem("claw-locale", locale);
      const view = render(
        <I18nProvider>
          <MessageBubble message={usageMessage} />
        </I18nProvider>,
      );
      // Accessible names must follow the active locale, not a hardcoded string.
      expect(screen.getByTitle(previewTitle)).toBeInTheDocument();
      expect(screen.getByText(tokenLabel)).toBeInTheDocument();
      view.unmount();
    }
    window.localStorage.removeItem("claw-locale");
  });

  it("keeps fenced code readable while syntax highlighting loads", async () => {
    const { MessageBubble } = await import("@/components/chat/MessageBubble");

    render(
      <MessageBubble
        message={{
          id: "code",
          role: "assistant",
          content: "```rust\nfn main() {}\n```",
          timestamp: new Date().toISOString(),
        }}
      />,
    );

    expect(screen.getByRole("status", { name: "Loading code highlighting" })).toHaveTextContent(
      "fn main() {}",
    );
  });

  it("renders the active assistant stream as escaped raw text until completion", async () => {
    const { ChatPanel } = await import("@/components/chat/ChatPanel");
    const message = {
      id: "streaming-assistant",
      role: "assistant" as const,
      content: "**streaming**\n\n- item\n\n```rust\nfn main() {}\n```",
      timestamp: new Date().toISOString(),
    };
    useAppStore.setState({
      messages: [message],
      isLoading: true,
      streamingMessageId: message.id,
    });

    const { unmount } = render(<ChatPanel />);
    const raw = document.querySelector(".whitespace-pre-wrap");
    expect(raw).not.toBeNull();
    expect(raw).toHaveClass("min-w-0", "whitespace-pre-wrap", "break-words");
    expect(raw?.textContent).toBe(message.content);
    expect(raw?.querySelector("strong")).toBeNull();
    expect(raw?.querySelector("li")).toBeNull();

    act(() => useAppStore.setState({ isLoading: false, streamingMessageId: null }));

    await waitFor(() => expect(document.querySelector(".whitespace-pre-wrap")).toBeNull());
    expect(document.querySelector("strong")).toHaveTextContent("streaming");
    expect(document.querySelector("li")).toHaveTextContent("item");
    await waitFor(() => expect(document.querySelector(".prose code")).not.toBeNull());
    expect(document.querySelector(".prose code")).toHaveTextContent("fn main() {}");
    unmount();
  });

  it("does not downgrade historical or non-assistant messages during a stream", async () => {
    const { ChatPanel } = await import("@/components/chat/ChatPanel");
    const timestamp = new Date().toISOString();
    useAppStore.setState({
      messages: [
        { id: "streaming-assistant", role: "assistant", content: "**active**", timestamp },
        { id: "historical-assistant", role: "assistant", content: "**history**", timestamp },
        { id: "user-message", role: "user", content: "**user**", timestamp },
        { id: "tool-message", role: "tool", content: "**tool**", timestamp },
        { id: "system-message", role: "system", content: "**system**", timestamp },
      ],
      isLoading: true,
      streamingMessageId: "streaming-assistant",
    });

    const { unmount } = render(<ChatPanel />);
    const raw = document.querySelectorAll(".whitespace-pre-wrap");
    expect(raw).toHaveLength(1);
    expect(raw[0]?.textContent).toBe("**active**");
    expect(document.querySelectorAll("strong")).toHaveLength(4);
    expect(document.querySelector("strong")).toHaveTextContent("history");
    expect(document.querySelectorAll("strong")[1]).toHaveTextContent("user");
    expect(document.querySelectorAll("strong")[2]).toHaveTextContent("tool");
    expect(document.querySelectorAll("strong")[3]).toHaveTextContent("system");
    unmount();
  });

  it("defers base64 image attachment loading and decoding without changing its display contract", async () => {
    const { MessageBubble } = await import("@/components/chat/MessageBubble");

    render(
      <MessageBubble
        message={{
          id: "image-attachment",
          role: "user",
          content: "Attached image",
          timestamp: new Date().toISOString(),
          inputParts: [
            { type: "image_base64", media_type: "image/png", data: "AQID", detail: "auto" },
          ],
        }}
      />,
    );

    const image = screen.getByRole("img", { name: "Image attachment" });
    expect(image).toHaveAttribute("src", "data:image/png;base64,AQID");
    expect(image).toHaveAttribute("alt", "Image attachment");
    expect(image).toHaveClass("max-h-48", "max-w-full", "object-contain");
    expect(image).toHaveAttribute("loading", "lazy");
    expect(image).toHaveAttribute("decoding", "async");
  });

  it("memoizes stable message bubbles without suppressing content updates", async () => {
    const { MessageBubble } = await import("@/components/chat/MessageBubble");
    const message = {
      id: "stable-message",
      role: "assistant" as const,
      content: "Stable markdown",
      timestamp: new Date().toISOString(),
    };
    const memoizedType = (MessageBubble as unknown as { $$typeof?: symbol }).$$typeof;
    expect(memoizedType).toBe(Symbol.for("react.memo"));

    const { rerender } = render(<MessageBubble message={message} />);
    expect(screen.getByText("Stable markdown")).toBeInTheDocument();
    rerender(<MessageBubble message={message} />);
    expect(screen.getByText("Stable markdown")).toBeInTheDocument();
    rerender(<MessageBubble message={{ ...message, content: "Updated markdown" }} />);
    expect(screen.getByText("Updated markdown")).toBeInTheDocument();
  });

  it("coalesces streaming scroll into one frame and pauses after manual upward scroll", async () => {
    const previousRaf = Object.getOwnPropertyDescriptor(window, "requestAnimationFrame");
    const previousCancelRaf = Object.getOwnPropertyDescriptor(window, "cancelAnimationFrame");
    const previousMatchMedia = Object.getOwnPropertyDescriptor(window, "matchMedia");
    let nextFrameId = 0;
    const frames = new Map<number, FrameRequestCallback>();
    Object.defineProperty(window, "requestAnimationFrame", {
      configurable: true,
      value: (callback: FrameRequestCallback) => {
        const id = ++nextFrameId;
        frames.set(id, callback);
        return id;
      },
    });
    Object.defineProperty(window, "cancelAnimationFrame", {
      configurable: true,
      value: (id: number) => frames.delete(id),
    });
    Object.defineProperty(window, "matchMedia", {
      configurable: true,
      value: () => ({ matches: true }),
    });

    try {
      const scrollIntoView = vi.mocked(HTMLElement.prototype.scrollIntoView);
      scrollIntoView.mockClear();
      const initialMessage = {
        id: "streaming-message",
        role: "assistant" as const,
        content: "a",
        timestamp: new Date().toISOString(),
      };
      useAppStore.setState({ messages: [initialMessage], isLoading: true });
      const { ChatPanel } = await import("@/components/chat/ChatPanel");
      const { unmount } = render(<ChatPanel />);

      await waitFor(() => expect(frames.size).toBe(1));
      const runLatestFrame = () => {
        const pending = [...frames.entries()][frames.size - 1];
        if (!pending) throw new Error("expected a pending scroll frame");
        frames.delete(pending[0]);
        pending[1](0);
      };
      runLatestFrame();
      scrollIntoView.mockClear();

      const secondMessage = { ...initialMessage, content: "ab" };
      useAppStore.setState({ messages: [secondMessage], isLoading: true });
      await waitFor(() => expect(frames.size).toBe(1));
      const firstPendingFrame = [...frames.keys()][0];
      useAppStore.setState({ messages: [{ ...secondMessage, content: "abc" }], isLoading: true });
      await waitFor(() => expect(frames.size).toBe(1));
      expect(frames.has(firstPendingFrame)).toBe(false);
      expect(scrollIntoView).not.toHaveBeenCalled();

      runLatestFrame();
      expect(scrollIntoView).toHaveBeenCalledOnce();
      expect(scrollIntoView).toHaveBeenCalledWith({ behavior: "auto" });

      const scroller = document.querySelector(".panel-scroll") as HTMLElement;
      Object.defineProperty(scroller, "scrollHeight", { configurable: true, value: 1000 });
      Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 400 });
      Object.defineProperty(scroller, "scrollTop", { configurable: true, writable: true, value: 600 });
      fireEvent.scroll(scroller);
      scroller.scrollTop = 400;
      fireEvent.scroll(scroller);
      scrollIntoView.mockClear();

      useAppStore.setState({ messages: [{ ...secondMessage, content: "abcd" }], isLoading: true });
      await waitFor(() => expect(frames.size).toBe(0));
      expect(scrollIntoView).not.toHaveBeenCalled();

      scroller.scrollTop = 600;
      fireEvent.scroll(scroller);
      useAppStore.setState({ messages: [{ ...secondMessage, content: "abcde" }], isLoading: false });
      await waitFor(() => expect(frames.size).toBe(1));
      scrollIntoView.mockClear();
      runLatestFrame();
      expect(scrollIntoView).toHaveBeenCalledWith({ behavior: "auto" });
      unmount();
    } finally {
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
      if (previousMatchMedia) {
        Object.defineProperty(window, "matchMedia", previousMatchMedia);
      } else {
        Reflect.deleteProperty(window, "matchMedia");
      }
    }
  });

  it("bounds long chat history and pages earlier messages without touching the store", async () => {
    const { ChatPanel } = await import("@/components/chat/ChatPanel");
    const messages = Array.from({ length: 125 }, (_, index) => ({
      id: `history-${index}`,
      role: "assistant" as const,
      content: `history-${index}`,
      timestamp: new Date().toISOString(),
    }));
    useAppStore.setState({ messages });

    render(<ChatPanel />);

    expect(screen.getAllByRole("button", { name: "Copy message" })).toHaveLength(50);
    expect(screen.queryByText("history-0")).not.toBeInTheDocument();
    expect(screen.getByText("history-75")).toBeInTheDocument();
    expect(screen.getByText("Showing messages 76–125 of 125")).toBeInTheDocument();
    const messageRegion = screen.getByRole("region", { name: "Message history" });
    expect(messageRegion).toHaveAttribute("id", "chat-messages");
    const showEarlier = screen.getByRole("button", { name: "Show 50 earlier messages" });
    expect(showEarlier).toHaveAttribute("aria-controls", messageRegion.id);

    fireEvent.click(showEarlier);
    expect(screen.getAllByRole("button", { name: "Copy message" })).toHaveLength(100);
    expect(screen.getByText("history-25")).toBeInTheDocument();
    expect(screen.queryByText("history-24")).not.toBeInTheDocument();
    expect(screen.getByText("Showing messages 26–125 of 125")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Show 50 earlier messages" }));
    expect(screen.getAllByRole("button", { name: "Copy message" })).toHaveLength(125);
    expect(screen.getByText("history-0")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Show 50 earlier messages" })).not.toBeInTheDocument();
    expect(messageRegion).toHaveFocus();
    expect(useAppStore.getState().messages).toHaveLength(125);
  });

  it("preserves the scroll anchor while prepending history and does not auto-scroll", async () => {
    const { ChatPanel } = await import("@/components/chat/ChatPanel");
    const messages = Array.from({ length: 125 }, (_, index) => ({
      id: `anchor-${index}`,
      role: "assistant" as const,
      content: `anchor-${index}`,
      timestamp: new Date().toISOString(),
    }));
    useAppStore.setState({ messages });
    render(<ChatPanel />);

    const scroller = document.getElementById("chat-messages") as HTMLElement;
    let scrollHeightRead = 0;
    Object.defineProperty(scroller, "scrollHeight", {
      configurable: true,
      get: () => scrollHeightRead++ === 0 ? 2000 : 2600,
    });
    Object.defineProperty(scroller, "scrollTop", { configurable: true, writable: true, value: 300 });
    Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 400 });
    const scrollIntoView = vi.mocked(HTMLElement.prototype.scrollIntoView);
    await waitFor(() => expect(screen.getByRole("button", { name: "Show 50 earlier messages" })).toBeInTheDocument());
    scrollIntoView.mockClear();

    fireEvent.click(screen.getByRole("button", { name: "Show 50 earlier messages" }));

    expect(scroller.scrollTop).toBe(900);
    expect(scrollIntoView).not.toHaveBeenCalled();
  });

  it("keeps the first rendered message stable for token updates and tail appends", async () => {
    const { ChatPanel } = await import("@/components/chat/ChatPanel");
    const messages = Array.from({ length: 125 }, (_, index) => ({
      id: `stable-${index}`,
      role: "assistant" as const,
      content: `stable-${index}`,
      timestamp: new Date().toISOString(),
    }));
    useAppStore.setState({ messages });
    render(<ChatPanel />);

    const updated = messages.map((message, index) => index === 75 ? { ...message, content: "stable-token-update" } : message);
    act(() => useAppStore.setState({ messages: updated }));
    expect(screen.getByText("stable-token-update")).toBeInTheDocument();
    expect(screen.queryByText("stable-74")).not.toBeInTheDocument();

    act(() => useAppStore.setState({
      messages: [...updated, {
          id: "stable-125",
          role: "assistant" as const,
          content: "stable-125",
          timestamp: new Date().toISOString(),
        }],
    }));
    await waitFor(() => expect(screen.getByText("stable-token-update")).toBeInTheDocument());
    expect(screen.queryByText("stable-74")).not.toBeInTheDocument();
    expect(screen.getByText("stable-125")).toBeInTheDocument();
  });

  it("does not allocate an ID snapshot for a same-ID token update in a long chat history", async () => {
    const { ChatPanel } = await import("@/components/chat/ChatPanel");
    const trackedMap = vi.fn(Array.prototype.map);
    const messages = Array.from({ length: 10_000 }, (_, index) => ({
      id: `hot-${index}`,
      role: "assistant" as const,
      content: `hot-${index}`,
      timestamp: new Date().toISOString(),
    }));
    Object.defineProperty(messages, "map", { configurable: true, value: trackedMap });
    useAppStore.setState({ messages });
    render(<ChatPanel />);
    trackedMap.mockClear();

    const updated = Array.from(messages);
    updated[9_999] = { ...updated[9_999]!, content: "hot-token-update" };
    Object.defineProperty(updated, "map", { configurable: true, value: trackedMap });
    act(() => useAppStore.setState({ messages: updated }));

    expect(screen.getByText("hot-token-update")).toBeInTheDocument();
    expect(trackedMap).not.toHaveBeenCalled();
  });

  it("resets to the latest page when an unchanged-length history replaces a middle ID", async () => {
    const { ChatPanel } = await import("@/components/chat/ChatPanel");
    const messages = Array.from({ length: 125 }, (_, index) => ({
      id: `middle-${index}`,
      role: "assistant" as const,
      content: `middle-${index}`,
      timestamp: new Date().toISOString(),
    }));
    useAppStore.setState({ messages });
    render(<ChatPanel />);

    fireEvent.click(screen.getByRole("button", { name: "Show 50 earlier messages" }));
    expect(screen.getByText("middle-25")).toBeInTheDocument();

    const replacement = Array.from(messages);
    replacement[60] = {
      ...replacement[60]!,
      id: "middle-replaced",
      content: "middle-replaced",
    };
    act(() => useAppStore.setState({ messages: replacement }));

    await waitFor(() => expect(screen.queryByText("middle-25")).not.toBeInTheDocument());
    expect(screen.getByText("middle-75")).toBeInTheDocument();
  });

  it("resets to the latest page when durable history is replaced", async () => {
    const { ChatPanel } = await import("@/components/chat/ChatPanel");
    const messages = Array.from({ length: 125 }, (_, index) => ({
      id: `old-${index}`,
      role: "assistant" as const,
      content: `old-${index}`,
      timestamp: new Date().toISOString(),
    }));
    useAppStore.setState({ messages });
    render(<ChatPanel />);
    expect(screen.getByText("old-75")).toBeInTheDocument();

    const replacement = Array.from({ length: 125 }, (_, index) => ({
      id: `new-${index}`,
      role: "assistant" as const,
      content: `new-${index}`,
      timestamp: new Date().toISOString(),
    }));
    act(() => useAppStore.setState({ messages: replacement }));

    await waitFor(() => expect(screen.getByText("new-75")).toBeInTheDocument());
    expect(screen.queryByText("new-74")).not.toBeInTheDocument();
    expect(screen.queryByText("old-75")).not.toBeInTheDocument();
  });

  it("removes the history control after clear", async () => {
    const { ChatPanel } = await import("@/components/chat/ChatPanel");
    const messages = Array.from({ length: 125 }, (_, index) => ({
      id: `clear-${index}`,
      role: "assistant" as const,
      content: `clear-${index}`,
      timestamp: new Date().toISOString(),
    }));
    const clearChat = vi.fn().mockImplementation(async () => {
      useAppStore.setState({ messages: [] });
      return true;
    });
    useAppStore.setState({ messages, clearChat });
    vi.mocked(confirm).mockResolvedValue(true);
    render(<ChatPanel />);

    fireEvent.click(screen.getByRole("button", { name: "Clear chat" }));
    await waitFor(() => expect(screen.queryByRole("button", { name: "Show 50 earlier messages" })).not.toBeInTheDocument());
    expect(screen.getByText("Runtime workspace")).toBeInTheDocument();
  });

  it("announces clipboard failure without claiming the message was copied", async () => {
    const writeText = vi.fn().mockRejectedValue(new Error("permission denied"));
    const previousClipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });

    try {
      const { MessageBubble } = await import("@/components/chat/MessageBubble");
      render(
        <MessageBubble
          message={{
            id: "copy-failure",
            role: "assistant",
            content: "Keep this private",
            timestamp: new Date().toISOString(),
          }}
        />,
      );

      fireEvent.click(screen.getByRole("button", { name: "Copy message" }));

      expect(await screen.findByRole("alert")).toHaveTextContent("Could not copy message. Try again.");
      expect(screen.queryByText("Copied")).not.toBeInTheDocument();
      expect(writeText).toHaveBeenCalledWith("Keep this private");
    } finally {
      if (previousClipboard) {
        Object.defineProperty(navigator, "clipboard", previousClipboard);
      } else {
        Reflect.deleteProperty(navigator, "clipboard");
      }
    }
  });

  it("announces clipboard success only after the write resolves", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    const previousClipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });

    try {
      const { MessageBubble } = await import("@/components/chat/MessageBubble");
      render(
        <MessageBubble
          message={{
            id: "copy-success",
            role: "assistant",
            content: "Copy this safely",
            timestamp: new Date().toISOString(),
          }}
        />,
      );

      fireEvent.click(screen.getByRole("button", { name: "Copy message" }));

      expect(await screen.findByRole("status")).toHaveTextContent("Copied");
      expect(writeText).toHaveBeenCalledWith("Copy this safely");
    } finally {
      if (previousClipboard) {
        Object.defineProperty(navigator, "clipboard", previousClipboard);
      } else {
        Reflect.deleteProperty(navigator, "clipboard");
      }
    }
  });

  it("copies the complete raw content while an assistant message is streaming", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    const previousClipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    const content = "**copy exactly**\n\n```rust\nfn main() {}\n```";
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });

    try {
      const { MessageBubble } = await import("@/components/chat/MessageBubble");
      render(
        <MessageBubble
          isStreaming
          message={{
            id: "copy-streaming",
            role: "assistant",
            content,
            timestamp: new Date().toISOString(),
          }}
        />,
      );

      fireEvent.click(screen.getByRole("button", { name: "Copy message" }));

      await waitFor(() => expect(writeText).toHaveBeenCalledWith(content));
      expect(document.querySelector(".whitespace-pre-wrap")?.textContent).toBe(content);
    } finally {
      if (previousClipboard) {
        Object.defineProperty(navigator, "clipboard", previousClipboard);
      } else {
        Reflect.deleteProperty(navigator, "clipboard");
      }
    }
  });

  it("keeps the tool workspace labelled and responsive on narrow screens", async () => {
    const loadTools = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      loadTools,
      selectedTool: "robot_control",
      tools: [
        {
          name: "robot_control",
          description: "Execute a policy-gated robot action",
          category: "system",
          parameters: { type: "object" },
          requiresConfirmation: true,
        },
      ],
    });
    const { ToolsPanel } = await import("@/components/tools/ToolsPanel");

    render(<ToolsPanel />);

    expect(screen.getByRole("region", { name: "Tool workspace" })).toHaveClass(
      "min-w-0",
      "flex-col",
      "lg:flex-row",
    );
    expect(screen.getByRole("navigation", { name: "Tool registry" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /robot_control/i })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    expect(screen.getByLabelText("Arguments (JSON)")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Execute Tool" })).toHaveClass("min-h-11");
  });

  it("delegates tool confirmation to the backend", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const loadTools = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      loadTools,
      selectedTool: "bash",
      tools: [
        {
          name: "bash",
          description: "Execute a policy-gated command",
          category: "system",
          parameters: { type: "object" },
          requiresConfirmation: true,
        },
      ],
    });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "execute_tool") {
        return { state: "Succeeded", output: "ok", metrics: { duration_ms: 1 }, runtime_run_id: "agent:gui-tool" };
      }
      return {};
    });
    const { ToolsPanel } = await import("@/components/tools/ToolsPanel");

    render(<ToolsPanel />);
    fireEvent.change(screen.getByLabelText("Arguments (JSON)"), {
      target: { value: '{"command":"echo safe"}' },
    });
    fireEvent.click(screen.getByRole("button", { name: "Execute Tool" }));

    await waitFor(() => expect(invoke).toHaveBeenCalledWith("execute_tool", {
      name: "bash",
      arguments: { command: "echo safe" },
    }));
    expect(invoke).not.toHaveBeenCalledWith("get_tool_policy", expect.anything());
    await waitFor(() => expect(invoke).toHaveBeenCalledWith("acknowledge_run", { runId: "agent:gui-tool" }));
  });

  it("announces tool execution outcomes and exposes execution busy state", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const loadTools = vi.fn().mockResolvedValue(undefined);
    let resolveExecution!: (result: {
      state: "Succeeded" | "Failed";
      output?: string;
      output_summary?: string;
      error?: string;
      metrics: { duration_ms: number };
      runtime_run_id?: string;
    }) => void;
    const pendingExecution = new Promise<{
      state: "Succeeded" | "Failed";
      output?: string;
      output_summary?: string;
      error?: string;
      metrics: { duration_ms: number };
      runtime_run_id?: string;
    }>((resolve) => {
      resolveExecution = resolve;
    });
    let resolveAck!: () => void;
    const pendingAck = new Promise<void>((resolve) => { resolveAck = resolve; });
    let executeAttempts = 0;
    useAppStore.setState({
      loadTools,
      toolsStatus: "ready",
      toolsError: null,
      selectedTool: "bash",
      tools: [{
        name: "bash",
        description: "Execute a policy-gated command",
        category: "system",
        parameters: { type: "object" },
        requiresConfirmation: true,
      }],
    });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "execute_tool") {
        executeAttempts += 1;
        if (executeAttempts === 1) return pendingExecution;
        return { state: "Failed", error: "denied", output_summary: "denied", metrics: { duration_ms: 2 }, runtime_run_id: "agent:failed-tool" };
      }
      if (command === "acknowledge_run") return pendingAck;
      return {};
    });
    const { ToolsPanel } = await import("@/components/tools/ToolsPanel");

    render(<ToolsPanel />);
    const executionRegion = screen.getByRole("region", { name: "Execute Tool" });
    const executeButton = screen.getByRole("button", { name: "Execute Tool" });
    fireEvent.click(executeButton);

    await waitFor(() => expect(executionRegion).toHaveAttribute("aria-busy", "true"));
    expect(executeButton).toBeDisabled();
    expect(invoke).not.toHaveBeenCalledWith("acknowledge_run", expect.anything());
    await act(async () => {
      resolveExecution({ state: "Succeeded", output: "ok", metrics: { duration_ms: 1 }, runtime_run_id: "agent:measured-tool" });
      await pendingExecution;
    });

    expect(await screen.findByRole("status")).toHaveTextContent("Success");
    // A measured duration is rendered; it is never synthesized from nothing.
    expect(screen.getByRole("status")).toHaveTextContent("1ms");
    expect(invoke).toHaveBeenCalledWith("acknowledge_run", { runId: "agent:measured-tool" });
    expect(executionRegion).toHaveAttribute("aria-busy", "true");
    await act(async () => { resolveAck(); await pendingAck; });
    expect(executionRegion).toHaveAttribute("aria-busy", "false");

    fireEvent.click(screen.getByRole("button", { name: "Execute Tool" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Failed");
    expect(screen.getByRole("alert")).toHaveTextContent("2ms");
    expect(executionRegion).toHaveAttribute("aria-busy", "false");
    expect(invoke).not.toHaveBeenCalledWith("acknowledge_run", { runId: "agent:failed-tool" });
    expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === "acknowledge_run")).toHaveLength(1);
  });

  it("keeps the actual tool result and run identity when delivery acknowledgment fails", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    useAppStore.setState({
      loadTools: vi.fn().mockResolvedValue(undefined),
      toolsStatus: "ready", toolsError: null, selectedTool: "bash",
      tools: [{ name: "bash", description: "Execute", category: "system", parameters: { type: "object" }, requiresConfirmation: false }],
    });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "execute_tool") {
        return { state: "Succeeded", output: "actual-output", metrics: { duration_ms: 37 }, runtime_run_id: "agent:retained-tool" };
      }
      if (command === "acknowledge_run") throw new Error("ACK unavailable");
      return {};
    });
    const { ToolsPanel } = await import("@/components/tools/ToolsPanel");
    render(<ToolsPanel />);
    fireEvent.click(screen.getByRole("button", { name: "Execute Tool" }));
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("ACK unavailable"));
    expect(screen.getByRole("status")).toHaveTextContent("Success");
    expect(screen.getByRole("status")).toHaveTextContent("actual-output");
    expect(screen.getByRole("status")).toHaveTextContent("37ms");
    expect(screen.getByRole("status")).toHaveTextContent("agent:retained-tool");
    expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === "execute_tool")).toHaveLength(1);
    expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === "acknowledge_run")).toHaveLength(1);
  });

  it("renders no duration at all when no tool execution was measured", async () => {
    const loadTools = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      toolsStatus: "ready",
      toolsError: null,
      selectedTool: "bash",
      loadTools,
      tools: [{
        name: "bash",
        description: "Execute a policy-gated command",
        category: "system",
        parameters: { type: "object" },
        requiresConfirmation: false,
      }],
    });
    const { ToolsPanel } = await import("@/components/tools/ToolsPanel");

    const view = render(<ToolsPanel />);
    // Browser preview: the tool never runs, so no timing was ever measured.
    fireEvent.click(screen.getByRole("button", { name: "Execute Tool" }));

    const previewAlert = await screen.findByRole("alert");
    expect(previewAlert).toHaveTextContent("Tool execution unavailable in browser preview");
    expect(previewAlert).toHaveTextContent("Unavailable");
    expect(previewAlert).not.toHaveTextContent("0ms");
    expect(invoke).not.toHaveBeenCalledWith("execute_tool", expect.anything());
    view.unmount();

    // A rejected dispatch is likewise unmeasured: reporting `0ms` would assert
    // a timing that never happened.
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(invoke).mockRejectedValue(new Error("tool dispatch failed"));
    render(<ToolsPanel />);
    fireEvent.click(screen.getByRole("button", { name: "Execute Tool" }));

    const failedAlert = await screen.findByRole("alert");
    expect(failedAlert).toHaveTextContent("tool dispatch failed");
    expect(failedAlert).toHaveTextContent("Unavailable");
    expect(failedAlert).not.toHaveTextContent("0ms");
    expect(invoke).not.toHaveBeenCalledWith("acknowledge_run", expect.anything());
  });

  it("keeps the agent workspace labelled and responsive", async () => {
    const loadAgents = vi.fn().mockResolvedValue(undefined);
    const dispatchToAgent = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      loadAgents,
      createAgent: vi.fn().mockResolvedValue(undefined),
      deleteAgent: vi.fn().mockResolvedValue(undefined),
      dispatchToAgent,
      selectedAgentId: "agent-1",
      agents: [
        {
          id: "agent-1",
          name: "Planner",
          status: "running",
          model: "robot-brain",
          currentTask: "Plan a safe route",
          stepsCompleted: 3,
          contextTokens: 250,
          maxContextTokens: 1000,
          toolsUsed: {},
          createdAt: new Date().toISOString(),
          lastActive: new Date().toISOString(),
          childIds: [],
        },
      ],
    });
    const { AgentsPanel } = await import("@/components/agents/AgentsPanel");

    render(<AgentsPanel />);

    expect(screen.getByRole("region", { name: "Agent workspace" })).toHaveClass(
      "flex-col",
      "lg:flex-row",
    );
    expect(screen.getByRole("navigation", { name: "Agent registry" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Planner/i })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    expect(screen.getByRole("region", { name: "Agent details" })).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "New agent" }));
    expect(screen.getByLabelText("Agent name")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Create agent" })).toHaveClass("min-h-11");
    expect(screen.getByRole("textbox", { name: "Dispatch task" })).toBeEnabled();
    fireEvent.change(screen.getByRole("textbox", { name: "Dispatch task" }), {
      target: { value: "Inspect the memory boundary" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Dispatch task" }));
    await waitFor(() => expect(dispatchToAgent).toHaveBeenCalledWith("Inspect the memory boundary", "agent-1"));
  });

  it("locks the agent tool profile controls during a deferred save", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const now = new Date().toISOString();
    const catalog = [
      { name: "bash", description: "Run commands", category: "system", parameters: { type: "object" }, requiresConfirmation: true },
      { name: "read", description: "Read files", category: "filesystem", parameters: { type: "object" }, requiresConfirmation: false },
    ];
    const profile = { id: "profile-1", enabled_tools: ["bash"], disabled_tools: [], plugins: {} };
    let resolvePropose!: (value: { proposal_id: string }) => void;
    const pendingPropose = new Promise<{ proposal_id: string }>((resolve) => { resolvePropose = resolve; });
    let proposeArgs: { profile: typeof profile } | undefined;
    let proposal = toolProfileProposal();
    let resolveApply!: (value: AgentToolProfile) => void;
    const pendingApply = new Promise<AgentToolProfile>((resolve) => { resolveApply = resolve; });
    const secondProfile: AgentToolProfile = { id: "profile-2", enabled_tools: ["read"], disabled_tools: [], plugins: {} };
    let appliedProfile: AgentToolProfile | undefined;
    useAppStore.setState({
      agentsStatus: "ready",
      agentsError: null,
      loadAgents: vi.fn().mockResolvedValue(undefined),
      selectedAgentId: "agent-1",
      agents: [{
        id: "agent-1",
        name: "Planner",
        status: "running",
        model: "robot-brain",
        currentTask: "Plan a safe route",
        stepsCompleted: 1,
        contextTokens: 10,
        maxContextTokens: 100,
        toolsUsed: {},
        createdAt: now,
        lastActive: now,
        childIds: [],
      }],
    });
    vi.mocked(confirm).mockResolvedValue(true);
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === "list_tools") return catalog;
      if (command === "get_agent_tool_profile") {
        return (args as { agentId: string }).agentId === "agent-2" ? secondProfile : appliedProfile ?? profile;
      }
      if (command === "propose_agent_tool_profile") {
        proposeArgs = args as typeof proposeArgs;
        return pendingPropose;
      }
      if (command === "list_governance_proposals") return [proposal];
      if (command === "review_governance_change") {
        proposal = { ...proposal, status: "approved", reviewer_id: "desktop-operator", decided_at: now };
        return proposal;
      }
      if (command === "apply_agent_tool_profile") {
        appliedProfile = (args as { profile: AgentToolProfile }).profile;
        await pendingApply;
        proposal = { ...proposal, status: "applied", applied_at: now };
        return appliedProfile;
      }
      return {};
    });
    const { AgentsPanel } = await import("@/components/agents/AgentsPanel");

    render(<AgentsPanel />);
    await waitFor(() => expect(screen.getAllByRole("checkbox")).toHaveLength(2));
    const checkboxes = screen.getAllByRole("checkbox");
    fireEvent.click(checkboxes[1]);
    expect(checkboxes[1]).toBeChecked();
    fireEvent.click(screen.getByRole("button", { name: "Save tool profile" }));
    await waitFor(() => expect(proposeArgs).toBeDefined());

    const fieldset = document.querySelector("fieldset");
    expect(fieldset).toBeInTheDocument();
    expect(fieldset).toHaveAttribute("aria-busy", "true");
    expect(checkboxes[1]).toBeDisabled();
    fireEvent.click(checkboxes[1]);
    expect(checkboxes[1]).toBeChecked();
    expect(proposeArgs?.profile.enabled_tools).toEqual(["bash", "read"]);

    await act(async () => {
      resolvePropose({ proposal_id: "proposal-1" });
      await pendingPropose;
    });
    // 登记提案后不得声称"已保存"：真正生效要等治理面板的人工批准。
    await waitFor(() => expect(screen.getByText("Autonomous changes remain proposals until an operator approves them.")).toBeInTheDocument());
    expect(screen.queryByText("Tool profile saved for new runs")).not.toBeInTheDocument();
    expect(checkboxes[1]).toBeEnabled();

    fireEvent.click(await screen.findByRole("button", { name: "Approve" }));
    fireEvent.click(await screen.findByRole("button", { name: "Apply approved tool profile" }));
    await waitFor(() => expect(appliedProfile).toBeDefined());
    expect(checkboxes[1]).toBeDisabled();
    act(() => {
      const firstAgent = useAppStore.getState().agents[0];
      useAppStore.setState({ agents: [firstAgent, { ...firstAgent, id: "agent-2", name: "Executor" }] });
    });
    fireEvent.click(screen.getByRole("button", { name: /Executor/ }));
    await waitFor(() => expect(screen.getAllByRole("checkbox")[0]).not.toBeChecked());
    expect(screen.getAllByRole("checkbox")[1]).toBeChecked();
    await act(async () => {
      resolveApply(appliedProfile!);
      await pendingApply;
    });
    await waitFor(() => expect(useAppStore.getState().governanceProposals[0]?.status).toBe("applied"));
    expect(invoke).toHaveBeenCalledWith("apply_agent_tool_profile", {
      proposalId: "proposal-1", agentId: "agent-1", profile: proposeArgs?.profile,
    });
    expect(screen.queryByText("Tool profile saved for new runs")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Apply approved tool profile" })).not.toBeInTheDocument();
    expect(screen.getAllByRole("checkbox")[0]).not.toBeChecked();
    expect(screen.getAllByRole("checkbox")[1]).toBeChecked();
  });

  it("never approves its own tool profile proposal", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const now = new Date().toISOString();
    const catalog = [
      { name: "bash", description: "Run commands", category: "system", parameters: { type: "object" }, requiresConfirmation: true },
      { name: "read", description: "Read files", category: "filesystem", parameters: { type: "object" }, requiresConfirmation: false },
    ];
    const profile: AgentToolProfile = { id: "profile-1", enabled_tools: ["bash"], disabled_tools: ["bash"], plugins: {} };
    let durableProfile = profile;
    let proposedProfile: AgentToolProfile | undefined;
    let proposal = toolProfileProposal();
    const applyArguments: unknown[] = [];
    useAppStore.setState({
      agentsStatus: "ready",
      agentsError: null,
      loadAgents: vi.fn().mockResolvedValue(undefined),
      selectedAgentId: "agent-1",
      agents: [{
        id: "agent-1",
        name: "Planner",
        status: "running",
        model: "robot-brain",
        currentTask: "Plan a safe route",
        stepsCompleted: 1,
        contextTokens: 10,
        maxContextTokens: 100,
        toolsUsed: {},
        createdAt: now,
        lastActive: now,
        childIds: [],
      }],
    });
    vi.mocked(confirm).mockResolvedValue(true);
    const invokedCommands: string[] = [];
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      invokedCommands.push(command);
      if (command === "list_tools") return catalog;
      if (command === "get_agent_tool_profile") return durableProfile;
      if (command === "propose_agent_tool_profile") {
        proposedProfile = (args as { profile: AgentToolProfile }).profile;
        return proposal;
      }
      if (command === "list_governance_proposals") return [proposal];
      if (command === "review_governance_change") {
        expect(args).toEqual({ proposalId: "proposal-1", reviewerId: "desktop-operator", decision: "approve" });
        proposal = { ...proposal, status: "approved", reviewer_id: "desktop-operator", decided_at: now };
        return proposal;
      }
      if (command === "apply_agent_tool_profile") {
        applyArguments.push(args);
        durableProfile = proposedProfile!;
        proposal = { ...proposal, status: "applied", applied_at: now };
        if (applyArguments.length === 1) throw new Error("application reply lost");
        return durableProfile;
      }
      return {};
    });
    const { AgentsPanel } = await import("@/components/agents/AgentsPanel");

    render(<AgentsPanel />);
    await waitFor(() => expect(screen.getAllByRole("checkbox")).toHaveLength(2));
    expect(screen.getAllByRole("checkbox")[0]).not.toBeChecked();
    fireEvent.click(screen.getAllByRole("checkbox")[1]);
    fireEvent.click(screen.getByRole("button", { name: "Save tool profile" }));

    await waitFor(() => expect(invokedCommands).toContain("propose_agent_tool_profile"));
    // 权限/策略路径不得自批：profile 决定 provider-visible 工具裁剪。
    expect(invokedCommands).not.toContain("review_governance_change");
    expect(invokedCommands).not.toContain("apply_agent_tool_profile");

    fireEvent.click(await screen.findByRole("button", { name: "Approve" }));
    const apply = await screen.findByRole("button", { name: "Apply approved tool profile" });
    expect(apply).toHaveClass("min-h-11");
    expect(invokedCommands).not.toContain("apply_agent_tool_profile");
    fireEvent.click(apply);
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("application reply lost");
    expect(screen.queryByText("Tool profile saved for new runs")).not.toBeInTheDocument();
    expect(invokedCommands.filter((command) => command === "get_agent_tool_profile")).toHaveLength(2);
    expect(invokedCommands.filter((command) => command === "list_governance_proposals")).toHaveLength(2);
    fireEvent.click(screen.getByRole("button", { name: "Apply approved tool profile" }));
    await screen.findByText("Tool profile saved for new runs");
    expect(applyArguments).toEqual([
      { proposalId: "proposal-1", agentId: "agent-1", profile: proposedProfile },
      { proposalId: "proposal-1", agentId: "agent-1", profile: proposedProfile },
    ]);
    expect(invokedCommands.filter((command) => command === "propose_agent_tool_profile")).toHaveLength(1);
    expect(invokedCommands.filter((command) => command === "review_governance_change")).toHaveLength(1);
    expect(durableProfile.enabled_tools).toEqual(["read"]);
    expect(screen.getAllByRole("checkbox")[0]).not.toBeChecked();
    expect(screen.getAllByRole("checkbox")[1]).toBeChecked();
    expect(screen.queryByRole("button", { name: "Apply approved tool profile" })).not.toBeInTheDocument();
  });

  it("preserves a failed tool profile draft and exposes a retry", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const now = new Date().toISOString();
    const catalog = [
      { name: "bash", description: "Run commands", category: "system", parameters: { type: "object" }, requiresConfirmation: true },
      { name: "read", description: "Read files", category: "filesystem", parameters: { type: "object" }, requiresConfirmation: false },
    ];
    const profile = { id: "profile-1", enabled_tools: ["bash"], disabled_tools: [], plugins: {} };
    let proposeAttempts = 0;
    let proposal = toolProfileProposal();
    let proposedProfile: AgentToolProfile = profile;
    let durableProfile: AgentToolProfile = profile;
    let inconsistentRead: "receipt" | "profile" = "receipt";
    const applyArguments: unknown[] = [];
    useAppStore.setState({
      agentsStatus: "ready",
      agentsError: null,
      loadAgents: vi.fn().mockResolvedValue(undefined),
      selectedAgentId: "agent-1",
      agents: [{
        id: "agent-1",
        name: "Planner",
        status: "running",
        model: "robot-brain",
        currentTask: "Plan a safe route",
        stepsCompleted: 1,
        contextTokens: 10,
        maxContextTokens: 100,
        toolsUsed: {},
        createdAt: now,
        lastActive: now,
        childIds: [],
      }],
    });
    vi.mocked(confirm).mockResolvedValue(true);
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === "list_tools") return catalog;
      if (command === "get_agent_tool_profile") return durableProfile;
      if (command === "propose_agent_tool_profile") {
        proposeAttempts += 1;
        if (proposeAttempts === 1) throw new Error("write blocked");
        proposedProfile = (args as { profile: AgentToolProfile }).profile;
        return proposal;
      }
      if (command === "list_governance_proposals") return [proposal];
      if (command === "review_governance_change") {
        proposal = { ...proposal, status: "approved", reviewer_id: "desktop-operator", decided_at: now };
        return proposal;
      }
      if (command === "apply_agent_tool_profile") {
        applyArguments.push(args);
        proposal = { ...proposal, status: inconsistentRead === "receipt" ? "approved" : "applied" };
        durableProfile = inconsistentRead === "profile" ? { ...proposedProfile, id: "concurrent-profile" } : proposedProfile;
        return proposedProfile;
      }
      return {};
    });
    const { AgentsPanel } = await import("@/components/agents/AgentsPanel");

    render(<AgentsPanel />);
    await waitFor(() => expect(screen.getAllByRole("checkbox")).toHaveLength(2));
    const readCheckbox = screen.getAllByRole("checkbox")[1];
    fireEvent.click(readCheckbox);
    expect(readCheckbox).toBeChecked();
    fireEvent.click(screen.getByRole("button", { name: "Save tool profile" }));

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Could not save tool profile");
    expect(alert).toHaveTextContent("write blocked");
    expect(readCheckbox).toBeChecked();
    fireEvent.click(within(alert).getByRole("button", { name: "Save tool profile" }));
    await waitFor(() => expect(proposeAttempts).toBe(2));
    await waitFor(() => expect(screen.getByText("Autonomous changes remain proposals until an operator approves them.")).toBeInTheDocument());
    expect(screen.queryByText("Tool profile saved for new runs")).not.toBeInTheDocument();
    fireEvent.click(await screen.findByRole("button", { name: "Approve" }));
    fireEvent.click(await screen.findByRole("button", { name: "Apply approved tool profile" }));
    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("current profile and application receipt do not match"));
    expect(screen.queryByText("Tool profile saved for new runs")).not.toBeInTheDocument();
    inconsistentRead = "profile";
    fireEvent.click(screen.getByRole("button", { name: "Apply approved tool profile" }));
    await waitFor(() => expect(applyArguments).toHaveLength(2));
    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("current profile and application receipt do not match"));
    expect(screen.queryByText("Tool profile saved for new runs")).not.toBeInTheDocument();
    expect(applyArguments[0]).toEqual(applyArguments[1]);
    expect(proposeAttempts).toBe(2);
    expect(readCheckbox).toBeChecked();
  });

  it("recovers from an initial tool profile load failure", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const now = new Date().toISOString();
    const catalog = [{ name: "bash", description: "Run commands", category: "system", parameters: { type: "object" }, requiresConfirmation: true }];
    const profile = { id: "profile-1", enabled_tools: ["bash"], disabled_tools: [], plugins: {} };
    let profileAttempts = 0;
    useAppStore.setState({
      agentsStatus: "ready",
      agentsError: null,
      loadAgents: vi.fn().mockResolvedValue(undefined),
      selectedAgentId: "agent-1",
      agents: [{
        id: "agent-1",
        name: "Planner",
        status: "running",
        model: "robot-brain",
        currentTask: "Plan a safe route",
        stepsCompleted: 1,
        contextTokens: 10,
        maxContextTokens: 100,
        toolsUsed: {},
        createdAt: now,
        lastActive: now,
        childIds: [],
      }],
    });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "list_tools") return catalog;
      if (command === "get_agent_tool_profile") {
        profileAttempts += 1;
        if (profileAttempts === 1) throw new Error("profile load blocked");
        return profile;
      }
      return {};
    });
    const { AgentsPanel } = await import("@/components/agents/AgentsPanel");

    render(<AgentsPanel />);
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Could not load tool profile");
    expect(within(alert).getByRole("button", { name: "Retry" })).toBeEnabled();
    fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(screen.getByRole("checkbox")).toBeChecked());
    expect(profileAttempts).toBe(2);
  });

  it("requires native confirmation before archiving an agent", async () => {
    const deleteAgent = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      loadAgents: vi.fn().mockResolvedValue(undefined),
      deleteAgent,
      selectedAgentId: "agent-1",
      agents: [
        {
          id: "agent-1",
          name: "Planner",
          status: "idle",
          model: "robot-brain",
          currentTask: "",
          stepsCompleted: 0,
          contextTokens: 0,
          maxContextTokens: 1000,
          toolsUsed: {},
          createdAt: new Date().toISOString(),
          lastActive: new Date().toISOString(),
          childIds: [],
        },
      ],
    });
    vi.mocked(confirm).mockResolvedValue(false);
    const { AgentsPanel } = await import("@/components/agents/AgentsPanel");

    render(<AgentsPanel />);
    fireEvent.click(screen.getByRole("button", { name: "Archive agent" }));

    await waitFor(() => expect(confirm).toHaveBeenCalledOnce());
    expect(deleteAgent).not.toHaveBeenCalled();
  });

  it("keeps agent creation input and reports a failed agent action", async () => {
    const createAgent = vi.fn().mockRejectedValue(new Error("create unavailable"));
    useAppStore.setState({
      agents: [],
      agentsStatus: "ready",
      agentsError: null,
      selectedAgentId: null,
      loadAgents: vi.fn().mockResolvedValue(undefined),
      createAgent,
    });
    const { AgentsPanel } = await import("@/components/agents/AgentsPanel");
    render(<AgentsPanel />);

    fireEvent.click(screen.getByRole("button", { name: "New agent" }));
    fireEvent.change(screen.getByLabelText("Agent name"), { target: { value: "Reviewer" } });
    fireEvent.click(screen.getByRole("button", { name: "Create agent" }));

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Agent change failed");
    expect(alert).toHaveTextContent("create unavailable");
    expect(screen.getByLabelText("Agent name")).toHaveValue("Reviewer");
    expect(createAgent).toHaveBeenCalledWith("Reviewer");
  });

  it("keeps agent creation single-flight and exposes pending state", async () => {
    let resolveCreate!: () => void;
    const pendingCreate = new Promise<void>((resolve) => {
      resolveCreate = resolve;
    });
    const createAgent = vi.fn(() => pendingCreate);
    useAppStore.setState({
      agents: [],
      agentsStatus: "ready",
      agentsError: null,
      selectedAgentId: null,
      loadAgents: vi.fn().mockResolvedValue(undefined),
      createAgent,
    });
    const { AgentsPanel } = await import("@/components/agents/AgentsPanel");

    render(<AgentsPanel />);
    fireEvent.click(screen.getByRole("button", { name: "New agent" }));
    fireEvent.change(screen.getByLabelText("Agent name"), { target: { value: "Reviewer" } });
    const createButton = screen.getByRole("button", { name: "Create agent" });
    fireEvent.click(createButton);

    await waitFor(() => expect(createAgent).toHaveBeenCalledOnce());
    const workspace = screen.getByRole("region", { name: "Agent workspace" });
    expect(workspace).toHaveAttribute("aria-busy", "true");
    expect(createButton).toBeDisabled();
    fireEvent.click(createButton);
    expect(createAgent).toHaveBeenCalledOnce();

    await act(async () => {
      resolveCreate();
      await pendingCreate;
    });
    await waitFor(() => expect(workspace).toHaveAttribute("aria-busy", "false"));
  });

  it("keeps status and archive mutations single-flight and restores controls after completion", async () => {
    let resolveStatus!: () => void;
    const pendingStatus = new Promise<void>((resolve) => {
      resolveStatus = resolve;
    });
    const updateAgentStatus = vi.fn(() => pendingStatus);
    let resolveArchive!: () => void;
    const pendingArchive = new Promise<void>((resolve) => {
      resolveArchive = resolve;
    });
    const deleteAgent = vi.fn(() => pendingArchive);
    const now = new Date().toISOString();
    useAppStore.setState({
      agentsStatus: "ready",
      agentsError: null,
      loadAgents: vi.fn().mockResolvedValue(undefined),
      updateAgentStatus,
      deleteAgent,
      selectedAgentId: "agent-1",
      agents: [{
        id: "agent-1",
        name: "Planner",
        status: "running",
        model: "robot-brain",
        currentTask: "Plan a safe route",
        stepsCompleted: 0,
        contextTokens: 0,
        maxContextTokens: 1000,
        toolsUsed: {},
        createdAt: now,
        lastActive: now,
        childIds: [],
      }],
    });
    vi.mocked(confirm).mockResolvedValue(true);
    const { AgentsPanel } = await import("@/components/agents/AgentsPanel");

    render(<AgentsPanel />);
    const details = screen.getByRole("region", { name: "Agent details" });
    const pauseButton = screen.getByRole("button", { name: "Pause intake" });
    fireEvent.click(pauseButton);
    await waitFor(() => expect(updateAgentStatus).toHaveBeenCalledWith("agent-1", "paused"));
    expect(details).toHaveAttribute("aria-busy", "true");
    expect(pauseButton).toBeDisabled();
    fireEvent.click(pauseButton);
    expect(updateAgentStatus).toHaveBeenCalledOnce();

    await act(async () => {
      resolveStatus();
      await pendingStatus;
    });
    await waitFor(() => expect(details).toHaveAttribute("aria-busy", "false"));

    act(() => {
      useAppStore.setState({
        agents: [{
          id: "agent-1",
          name: "Planner",
          status: "paused",
          model: "robot-brain",
          currentTask: "Plan a safe route",
          stepsCompleted: 0,
          contextTokens: 0,
          maxContextTokens: 1000,
          toolsUsed: {},
          createdAt: now,
          lastActive: now,
          childIds: [],
        }],
      });
    });
    const archiveButton = screen.getByRole("button", { name: "Archive agent" });
    fireEvent.click(archiveButton);
    await waitFor(() => expect(deleteAgent).toHaveBeenCalledOnce());
    expect(details).toHaveAttribute("aria-busy", "true");
    expect(archiveButton).toBeDisabled();
    fireEvent.click(archiveButton);
    expect(deleteAgent).toHaveBeenCalledOnce();

    await act(async () => {
      resolveArchive();
      await pendingArchive;
    });
    await waitFor(() => expect(details).toHaveAttribute("aria-busy", "false"));
  });

  it("exposes the agent hierarchy as a static nested list", async () => {
    const now = new Date().toISOString();
    useAppStore.setState({
      loadAgents: vi.fn().mockResolvedValue(undefined),
      selectedAgentId: "parent",
      agents: [
        {
          id: "parent",
          name: "Coordinator",
          status: "running",
          model: "robot-brain",
          currentTask: "Coordinate",
          stepsCompleted: 1,
          contextTokens: 10,
          maxContextTokens: 100,
          toolsUsed: {},
          createdAt: now,
          lastActive: now,
          childIds: ["child"],
        },
        {
          id: "child",
          name: "Navigator",
          status: "waiting",
          model: "robot-brain",
          currentTask: "Await route",
          stepsCompleted: 0,
          contextTokens: 5,
          maxContextTokens: 100,
          toolsUsed: {},
          createdAt: now,
          lastActive: now,
          parentId: "parent",
          childIds: [],
        },
      ],
    });
    const { AgentsPanel } = await import("@/components/agents/AgentsPanel");

    render(<AgentsPanel />);

    const hierarchy = screen.getByRole("list", { name: "Agent hierarchy" });
    expect(screen.queryByRole("tree")).not.toBeInTheDocument();
    expect(hierarchy.querySelectorAll('[role="treeitem"], [role="group"], [aria-level], [aria-expanded]')).toHaveLength(0);
    expect(hierarchy.querySelectorAll(":scope > li")).toHaveLength(1);
    expect(hierarchy.querySelector("ul ul")).toBeInTheDocument();
    expect(screen.getAllByRole("listitem")).toHaveLength(2);
    expect(screen.getByRole("button", { name: /Coordinator running Coordinate/ })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Navigator waiting Await route/ })).toBeInTheDocument();
  });

  it("renders compression policy as Unavailable when the runtime exposes none", async () => {
    useAppStore.setState({
      loadContext: vi.fn().mockResolvedValue(undefined),
      contextStatus: "ready",
      context: contextState({ autoCompress: null, compressionThreshold: null }),
    });
    const { ContextPanel } = await import("@/components/context/ContextPanel");

    const { container } = render(<ContextPanel />);

    // The token projection is real, so it still renders.
    expect(screen.getByRole("progressbar", { name: "Context usage" })).toBeInTheDocument();
    // The unconnected compression policy must not be shown as `0.8` / enabled.
    expect(screen.getAllByText("Unavailable").length).toBeGreaterThanOrEqual(2);
    expect(container.textContent).not.toContain("80%");
    expect(container.textContent).not.toContain("0.8");
  });

  it("shows the native prospective request budget separately from persisted history", async () => {
    useAppStore.setState({ loadContext: vi.fn().mockResolvedValue(undefined), contextStatus: "ready",
      context: contextState({ totalTokens: 420, maxTokens: 4096, budget: {
        context_window: 4096, output_reserve: 512, headroom: 256,
        system_tokens: 64, tool_schema_tokens: 128, input_parts_tokens: 0,
        conversation_tokens: 420, conversation_messages: 3,
        protected_tokens: 100, protected_messages: 1,
        selected_tokens: 200, selected_messages: 2,
        request_upper_bound: 1160, outcome: "fits", input_budget_tokens: 3136,
      } }),
    });
    const { ContextPanel } = await import("@/components/context/ContextPanel");

    render(<ContextPanel />);

    const budget = screen.getByRole("region", { name: "Next request budget" });
    expect(within(budget).getByText("3,136")).toBeInTheDocument();
    expect(within(budget).getByText("100")).toBeInTheDocument();
    expect(within(budget).getByText("200")).toBeInTheDocument();
    expect(within(budget).getByText("1,160")).toBeInTheDocument();
    expect(within(budget).getByText("Fits this request window")).toBeInTheDocument();
    expect(within(budget).getByText(/Preview for a new runtime lease/)).toBeInTheDocument();
    expect(screen.getByRole("progressbar")).toHaveAttribute("aria-valuetext", "420 / 4,096 tokens (10.3%)");
  });

  it.each([
    ["fixed_input_exceeds_window", null, "Fixed request costs exceed the context window."],
    ["protected_context_exceeds_window", 40, "Protected messages exceed the remaining conversation allowance."],
    ["request_exceeds_window", 40, "The selected request exceeds the context window."],
  ] as const)("shows the backend request refusal %s without inventing allowance", async (outcome, inputBudget, reason) => {
    useAppStore.setState({ loadContext: vi.fn().mockResolvedValue(undefined), contextStatus: "ready",
      context: contextState({ budget: {
        context_window: inputBudget === null ? 900 : 1000, output_reserve: 512, headroom: 256,
        system_tokens: 64, tool_schema_tokens: 128, input_parts_tokens: 0,
        conversation_tokens: 420, conversation_messages: 3,
        protected_tokens: outcome === "request_exceeds_window" ? 20 : 100, protected_messages: 1,
        selected_tokens: outcome === "request_exceeds_window" ? 200 : 0,
        selected_messages: outcome === "request_exceeds_window" ? 2 : 0,
        request_upper_bound: outcome === "fixed_input_exceeds_window" ? 960 : outcome === "protected_context_exceeds_window" ? 1060 : 1160,
        outcome, input_budget_tokens: inputBudget,
      } }),
    });
    const { ContextPanel } = await import("@/components/context/ContextPanel");

    render(<ContextPanel />);

    const budget = screen.getByRole("region", { name: "Next request budget" });
    expect(within(budget).getByText(reason)).toBeInTheDocument();
    expect(within(budget).getByText(inputBudget === null ? "No conversation allowance" : "40")).toBeInTheDocument();
    expect(within(budget).queryByText("Fits this request window")).not.toBeInTheDocument();
  });

  it("keeps session estimates available when an old backend provides no request budget", async () => {
    useAppStore.setState({ loadContext: vi.fn().mockResolvedValue(undefined), contextStatus: "ready",
      context: contextState(),
    });
    const { ContextPanel } = await import("@/components/context/ContextPanel");

    render(<ContextPanel />);

    expect(screen.getByRole("progressbar")).toBeInTheDocument();
    expect(screen.getByText("Request budget unavailable from this backend.")).toBeInTheDocument();
  });

  it.each([true, false])("does not claim token savings for a no-op or missing result (no-op: %s)", async (noOp) => {
    useAppStore.setState({ loadContext: vi.fn().mockResolvedValue(undefined), contextStatus: "ready",
      context: contextState(), contextCompressionResult: null,
      triggerCompression: vi.fn().mockImplementation(async () => {
        useAppStore.setState({ contextCompressionResult: noOp
          ? { before: 120, after: 120, entries_removed: 0, method: "budget-fit", effective_method: "budget-fit", ratio: 1 }
          : null });
        return true;
      }),
    });
    const { ContextPanel } = await import("@/components/context/ContextPanel");
    render(<ContextPanel />);

    fireEvent.click(screen.getByRole("button", { name: "Fit to budget" }));

    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent(noOp
      ? "No token reduction: 120 → 120 tokens."
      : "Compression finished; token savings unavailable."));
    expect(screen.getByRole("status")).not.toHaveTextContent("Context compressed");
  });

  it("exposes clamped context usage to assistive technology", async () => {
    useAppStore.setState({
      loadContext: vi.fn().mockResolvedValue(undefined),
      contextStatus: "ready",
      context: {
        totalTokens: 150,
        maxTokens: 100,
        messageTokens: 80,
        toolTokens: 40,
        systemTokens: 30,
        compressionHistory: [],
        memoryLayers: {
          shortTermCount: 2,
          longTermCount: 3,
          episodicCount: 1,
          semanticVectors: 4,
        },
        autoCompress: true,
        compressionThreshold: 0.8,
        budget: null,
      },
    });
    const { ContextPanel } = await import("@/components/context/ContextPanel");

    render(<ContextPanel />);

    const progress = screen.getByRole("progressbar", { name: "Context usage" });
    expect(progress).toHaveAttribute("aria-valuenow", "100");
    expect(progress).toHaveAttribute("aria-valuetext", "150 / 100 tokens (150.0%)");
    expect(progress.firstElementChild).toHaveClass("motion-progress");
    expect(progress.firstElementChild).toHaveStyle({ transform: "scaleX(1)" });
  });

  it("keeps context controls operable on narrow workspaces", async () => {
    useAppStore.setState({ loadContext: vi.fn().mockResolvedValue(undefined), contextStatus: "ready" });
    const { ContextPanel } = await import("@/components/context/ContextPanel");

    render(<ContextPanel />);

    expect(screen.getByRole("region", { name: "Context workspace" })).toHaveClass("min-w-0");
    expect(screen.getByRole("group", { name: "Compression methods" })).toHaveClass("flex-wrap");
    expect(screen.getByRole("button", { name: "Fit to budget" })).toHaveClass("min-h-11");
    expect(screen.getByRole("group", { name: "Compression methods" }).querySelectorAll("button")).toHaveLength(1);
    expect(screen.queryByRole("button", { name: /^(Light|REM|Deep|Summarize)$/ })).not.toBeInTheDocument();
    expect(screen.getByText(/Active runs may use a different snapshot and input budget/)).toBeInTheDocument();
  });

  it("keeps bounded compression history in the workspace scroll flow", async () => {
    useAppStore.setState({
      loadContext: vi.fn().mockResolvedValue(undefined),
      contextStatus: "ready",
      context: {
        ...contextState(),
        compressionHistory: [{
          timestamp: new Date().toISOString(),
          beforeTokens: 100,
          afterTokens: 50,
          method: "dream-light",
          entriesRemoved: 1,
        }],
      },
    });
    const { ContextPanel } = await import("@/components/context/ContextPanel");

    render(<ContextPanel />);

    expect(screen.getByRole("list")).not.toHaveClass("max-h-48", "overflow-y-auto");
  });

  it("reports compression progress and prevents duplicate actions", async () => {
    let finishCompression!: (success: boolean) => void;
    const triggerCompression = vi.fn(
      () => new Promise<boolean>((resolve) => { finishCompression = resolve; }),
    );
    useAppStore.setState({
      loadContext: vi.fn().mockResolvedValue(undefined),
      contextStatus: "ready",
      triggerCompression,
    });
    const { ContextPanel } = await import("@/components/context/ContextPanel");

    render(<ContextPanel />);
    fireEvent.click(screen.getByRole("button", { name: "Fit to budget" }));

    expect(triggerCompression).toHaveBeenCalledWith("budget-fit");
    expect(screen.getByRole("status")).toHaveTextContent("Compressing context");
    expect(screen.getByRole("button", { name: "Fit to budget" })).toBeDisabled();

    await act(async () => {
      useAppStore.setState({ contextCompressionResult: {
        before: 120, after: 60, entries_removed: 1, method: "budget-fit", ratio: 0.5,
      } });
      finishCompression(true);
    });
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("Context compressed"));
  });

  it("keeps compression progress and completion attached to the original thread", async () => {
    let finishA!: (success: boolean) => void;
    let finishB!: (success: boolean) => void;
    const triggerCompression = vi.fn()
      .mockImplementationOnce(() => new Promise<boolean>((resolve) => { finishA = resolve; }))
      .mockImplementationOnce(() => new Promise<boolean>((resolve) => { finishB = resolve; }));
    useAppStore.setState({
      activeThreadId: "thread-a",
      loadContext: vi.fn().mockResolvedValue(undefined),
      contextStatus: "ready",
      context: contextState(),
      triggerCompression,
    });
    const { ContextPanel } = await import("@/components/context/ContextPanel");
    render(<ContextPanel />);
    fireEvent.click(screen.getByRole("button", { name: "Fit to budget" }));
    expect(screen.getByRole("button", { name: "Fit to budget" })).toBeDisabled();

    act(() => { useAppStore.setState({ activeThreadId: "thread-b" }); });

    expect(screen.getByRole("button", { name: "Fit to budget" })).toBeEnabled();
    expect(screen.getByRole("status")).toBeEmptyDOMElement();
    fireEvent.click(screen.getByRole("button", { name: "Fit to budget" }));
    expect(triggerCompression).toHaveBeenCalledTimes(2);
    await act(async () => { finishA(true); });
    expect(screen.getByRole("button", { name: "Fit to budget" })).toBeDisabled();
    expect(screen.getByRole("status")).toHaveTextContent("Compressing context");
    await act(async () => {
      useAppStore.setState({ contextCompressionResult: {
        before: 120, after: 60, entries_removed: 1, method: "budget-fit", ratio: 0.5,
      } });
      finishB(true);
    });
    expect(screen.getByRole("button", { name: "Fit to budget" })).toBeEnabled();
    expect(screen.getByRole("status")).toHaveTextContent("Context compressed");
  });

  it("skips overlapping worktree refreshes and exposes busy state", async () => {
    let resolveWorktree!: () => void;
    const worktreePending = new Promise<void>((resolve) => { resolveWorktree = resolve; });
    const loadWorktree = vi.fn(() => worktreePending);
    useAppStore.setState({
      loadWorktree,
      worktreeStatus: "ready",
      worktreeError: null,
      worktree: {
        rootPath: ".",
        currentBranch: "main",
        files: [],
        gitStatus: { branch: "main", modified: 0, staged: 0, untracked: 0, ahead: 0, behind: 0, isClean: true },
        recentBranches: ["main", "feature/read-only"],
      },
    });
    const { WorktreePanel } = await import("@/components/worktree/WorktreePanel");
    const { unmount } = render(<WorktreePanel />);

    try {
      const refresh = screen.getByRole("button", { name: "Refresh" });
      expect(screen.getByText("feature/read-only")).not.toHaveClass("cursor-pointer");
      expect(loadWorktree).toHaveBeenCalledOnce();
      expect(refresh).toBeDisabled();
      expect(refresh).toHaveAttribute("aria-busy", "true");

      fireEvent.click(refresh);
      expect(loadWorktree).toHaveBeenCalledOnce();

      resolveWorktree();
      await waitFor(() => expect(refresh).toBeEnabled());
      expect(refresh).toHaveAttribute("aria-busy", "false");

      fireEvent.click(refresh);
      await waitFor(() => expect(loadWorktree).toHaveBeenCalledTimes(2));
    } finally {
      unmount();
    }
  });

  it("progressively renders large worktree projections and preserves focus after the final page", async () => {
    const files = Array.from({ length: 501 }, (_, index) => {
      const name = `file-${String(index).padStart(3, "0")}.ts`;
      return {
        path: `src/${name}`,
        name,
        isDir: false,
        depth: index % 3,
        size: index,
        status: "modified" as const,
        icon: "file",
      };
    });
    const loadWorktree = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      loadWorktree,
      worktreeStatus: "ready",
      worktreeError: null,
      worktree: worktreeState({ files }),
    });
    const { WorktreePanel } = await import("@/components/worktree/WorktreePanel");
    const { unmount } = render(<WorktreePanel />);

    try {
      await waitFor(() => expect(loadWorktree).toHaveBeenCalledOnce());
      expect(screen.getByText("file-249.ts")).toBeInTheDocument();
      expect(screen.queryByText("file-250.ts")).not.toBeInTheDocument();

      const showMoreButton = screen.getByRole("button", {
        name: "Show 250 more files",
      });
      const fileList = screen.getByRole("region", { name: "Files (501)" });
      expect(fileList).toHaveClass("max-h-[60vh]", "overflow-y-auto");
      expect(fileList).toHaveClass("worktree-file-list");
      expect(fileList.closest("section")).toHaveClass("worktree-card");
      expect(showMoreButton).toHaveAttribute("aria-controls", fileList.id);
      expect(showMoreButton).toHaveClass("worktree-action", "worktree-action-primary");
      showMoreButton.focus();
      fireEvent.click(showMoreButton);

      expect(screen.getByText("file-499.ts")).toBeInTheDocument();
      expect(screen.queryByText("file-500.ts")).not.toBeInTheDocument();
      fireEvent.click(screen.getByRole("button", { name: "Show 1 more files" }));

      await waitFor(() => expect(screen.getByText("file-500.ts")).toBeInTheDocument());
      expect(screen.queryByRole("button", { name: /Show \d+ more files/ })).not.toBeInTheDocument();
      expect(document.activeElement).toBe(
        screen.getByRole("region", { name: "Files (501)" }),
      );
    } finally {
      unmount();
    }
  });

  it("does not commit an unchanged worktree sibling row when one file updates", async () => {
    const { WorktreeFileRow } = await import("@/components/worktree/WorktreePanel");
    const firstFile = {
      path: "src/first.ts",
      name: "first.ts",
      isDir: false,
      depth: 0,
      size: 1024,
      status: "modified" as const,
      icon: "file",
    };
    const secondFile = {
      path: "src/second.ts",
      name: "second.ts",
      isDir: false,
      depth: 0,
      size: 2048,
      status: "added" as const,
      icon: "file",
    };
    const firstRenders = vi.fn();
    const secondRenders = vi.fn();
    const rowType = WorktreeFileRow as typeof WorktreeFileRow & {
      type: (props: { file: typeof firstFile | typeof secondFile }) => unknown;
    };
    const rowRender = vi.spyOn(rowType, "type");
    try {
      const view = render(
        <>
          <Profiler id="worktree-first-row" onRender={firstRenders}>
            <WorktreeFileRow file={firstFile} />
          </Profiler>
          <Profiler id="worktree-second-row" onRender={secondRenders}>
            <WorktreeFileRow file={secondFile} />
          </Profiler>
        </>,
      );

      view.rerender(
        <>
          <Profiler id="worktree-first-row" onRender={firstRenders}>
            <WorktreeFileRow file={{ ...firstFile, size: 3072 }} />
          </Profiler>
          <Profiler id="worktree-second-row" onRender={secondRenders}>
            <WorktreeFileRow file={secondFile} />
          </Profiler>
        </>,
      );

      expect(rowRender.mock.calls.filter(([props]) => props.file === secondFile)).toHaveLength(1);
      expect(rowRender.mock.calls.filter(([props]) => props.file.path === firstFile.path)).toHaveLength(2);
      expect(firstRenders).toHaveBeenCalled();
      expect(secondRenders).toHaveBeenCalled();
      expect(screen.getByText("first.ts")).toBeInTheDocument();
      expect(screen.getByText("second.ts")).toBeInTheDocument();
    } finally {
      rowRender.mockRestore();
    }
  });

  it("resets the visible worktree window when its projection is replaced", async () => {
    const files = Array.from({ length: 501 }, (_, index) => {
      const name = `file-${String(index).padStart(3, "0")}.ts`;
      return {
        path: `src/${name}`,
        name,
        isDir: false,
        depth: index % 3,
        size: index,
        status: "modified" as const,
        icon: "file",
      };
    });
    const loadWorktree = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      loadWorktree,
      worktreeStatus: "ready",
      worktreeError: null,
      worktree: worktreeState({ files }),
    });
    const { WorktreePanel } = await import("@/components/worktree/WorktreePanel");
    const { unmount } = render(<WorktreePanel />);

    try {
      await waitFor(() => expect(loadWorktree).toHaveBeenCalledOnce());
      fireEvent.click(screen.getByRole("button", { name: "Show 250 more files" }));

      const list = screen.getByRole("region", { name: "Files (501)" });
      list.scrollTop = 36;
      const finalPageButton = screen.getByRole("button", { name: "Show 1 more files" });
      finalPageButton.focus();

      const replacementFiles = files.map((file, index) => {
        const name = `replacement-${String(index).padStart(3, "0")}.ts`;
        return {
          ...file,
          path: `replacement/${name}`,
          name,
        };
      });
      act(() => {
        useAppStore.setState({
          worktree: worktreeState({ files: replacementFiles }),
        });
      });

      await waitFor(() => {
        expect(screen.getByText("replacement-249.ts")).toBeInTheDocument();
        expect(screen.queryByText("replacement-250.ts")).not.toBeInTheDocument();
      });
      const resetButton = screen.getByRole("button", {
        name: "Show 250 more files",
      });
      expect(document.activeElement).toBe(resetButton);
      expect(list.scrollTop).toBe(36);
    } finally {
      unmount();
    }
  });

  it("surfaces worktree errors with a safe retry", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const loadWorktree = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      workspace: { activeRoot: "C:/one", managedRoots: ["C:/one", "C:/two"] },
      workspaceStatus: "ready",
      workspaceError: null,
      loadWorkspaces: vi.fn().mockResolvedValue(undefined),
      activateWorkspace: vi.fn().mockResolvedValue(true),
      loadWorktree,
      worktreeStatus: "error",
      worktreeError: "scan failed",
    });
    const { WorktreePanel } = await import("@/components/worktree/WorktreePanel");
    const { unmount } = render(<WorktreePanel />);

    try {
      expect(screen.getByRole("list", { name: "Managed workspace folders" })).toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Make …/C:/two active" })).toBeEnabled();
      expect(screen.getAllByRole("heading", { name: "Worktree" })).toHaveLength(1);
      const alert = screen.getByRole("alert");
      expect(alert).toHaveTextContent("Could not load the worktree projection.");
      expect(alert).toHaveTextContent("scan failed");
      const retry = within(alert).getByRole("button", { name: "Retry" });
      await waitFor(() => expect(loadWorktree).toHaveBeenCalledOnce());
      await waitFor(() => expect(retry).toBeEnabled());
      fireEvent.click(retry);
      await waitFor(() => expect(loadWorktree).toHaveBeenCalledTimes(2));
    } finally {
      unmount();
    }
  });

  it.each([
    ["unavailable", "status", "Worktree projection unavailable.", true],
    ["unavailable without cached data", "status", "Worktree projection unavailable.", false],
    ["invalid", "alert", "Could not load the worktree projection.", true],
  ] as const)("keeps workspace management visible for a %s worktree projection", async (projection, noticeRole, noticeText, hasRuntime) => {
    if (hasRuntime) Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const loadWorktree = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      workspace: { activeRoot: "C:/one", managedRoots: ["C:/one", "C:/two"] },
      workspaceStatus: "ready",
      workspaceError: null,
      loadWorkspaces: vi.fn().mockResolvedValue(undefined),
      activateWorkspace: vi.fn().mockResolvedValue(true),
      loadWorktree,
      worktreeStatus: projection === "invalid" ? "ready" : "unavailable",
      worktreeError: null,
      worktree: projection === "unavailable"
        ? {
          rootPath: "C:/one",
          currentBranch: "main",
          files: [],
          gitStatus: { branch: "main", modified: 0, staged: 0, untracked: 0, ahead: 0, behind: 0, isClean: true },
          recentBranches: [],
        }
        : projection === "invalid" ? {
          rootPath: "C:/broken",
          currentBranch: "main",
          files: [],
          recentBranches: [],
        } as unknown as WorktreeState : null,
    });
    const { WorktreePanel } = await import("@/components/worktree/WorktreePanel");
    const { unmount } = render(<WorktreePanel />);

    try {
      expect(screen.getByRole("list", { name: "Managed workspace folders" })).toBeInTheDocument();
      const activate = screen.getByRole("button", { name: "Make …/C:/two active" });
      if (hasRuntime) expect(activate).toBeEnabled();
      else expect(activate).toBeDisabled();
      expect(screen.getByText(noticeText).closest(`[role="${noticeRole}"]`)).toBeInTheDocument();
      expect(screen.queryByRole("region", { name: /Files/ })).not.toBeInTheDocument();
      if (projection !== "invalid") {
        expect(screen.getByText("Unavailable")).toBeInTheDocument();
        expect(screen.queryByText(/incomplete worktree projection/)).not.toBeInTheDocument();
        expect(screen.queryByRole("button", { name: "Retry" })).not.toBeInTheDocument();
      }
    } finally {
      unmount();
    }
  });

  it("contains a malformed cached worktree projection behind the retry view", async () => {
    const loadWorktree = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      loadWorktree,
      worktreeStatus: "ready",
      worktreeError: null,
      worktree: {
        rootPath: "C:/broken",
        currentBranch: "main",
        files: [],
        recentBranches: [],
      } as unknown as WorktreeState,
    });
    const { WorktreePanel } = await import("@/components/worktree/WorktreePanel");
    const { unmount } = render(<WorktreePanel />);

    try {
      const alert = screen.getByRole("alert");
      expect(alert).toHaveTextContent("Could not load the worktree projection.");
      expect(alert).toHaveTextContent("incomplete worktree projection");
      await waitFor(() => expect(loadWorktree).toHaveBeenCalledOnce());
    } finally {
      unmount();
    }
  });

  it("skips overlapping memory stats refreshes and exposes busy state", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    let resolveStats!: (value: object) => void;
    const statsPending = new Promise<object>((resolve) => { resolveStats = resolve; });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_stats") return statsPending;
      return {};
    });
    const { MemoryBrowser } = await import("@/components/memory/MemoryBrowser");
    const { unmount } = render(<MemoryBrowser />);

    const statsCalls = () => vi.mocked(invoke).mock.calls.filter(([name]) => name === "get_stats");
    try {
      const refresh = screen.getByRole("button", { name: "Refresh memory statistics" });
      expect(statsCalls()).toHaveLength(1);
      expect(refresh).toBeDisabled();
      expect(refresh).toHaveAttribute("aria-busy", "true");

      fireEvent.click(refresh);
      expect(statsCalls()).toHaveLength(1);

      resolveStats({
        total_sessions: 1,
        total_messages: 2,
        total_tokens: 3,
        db_size_mb: 0.01,
        compression_ratio: null,
      });
      await waitFor(() => expect(refresh).toBeEnabled());
      expect(refresh).toHaveAttribute("aria-busy", "false");
    } finally {
      unmount();
    }
  });

  it("refreshes memory stats once after compression waits for an in-flight sample", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    let resolveBeforeCompression!: (value: object) => void;
    let resolveAfterCompression!: (value: object) => void;
    const beforeCompression = new Promise<object>((resolve) => { resolveBeforeCompression = resolve; });
    const afterCompression = new Promise<object>((resolve) => { resolveAfterCompression = resolve; });
    let statsRequestCount = 0;
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_stats") {
        statsRequestCount += 1;
        return statsRequestCount === 1 ? beforeCompression : afterCompression;
      }
      return {};
    });
    let finishCompression!: (success: boolean) => void;
    const triggerCompression = vi.fn(
      () => new Promise<boolean>((resolve) => { finishCompression = resolve; }),
    );
    useAppStore.setState({ triggerCompression });
    const { MemoryBrowser } = await import("@/components/memory/MemoryBrowser");
    const { unmount } = render(<MemoryBrowser />);

    try {
      const compress = screen.getByRole("button", { name: "Compress" });
      expect(statsRequestCount).toBe(1);

      fireEvent.click(compress);
      finishCompression(true);
      await act(async () => { await Promise.resolve(); });
      expect(statsRequestCount).toBe(1);

      resolveBeforeCompression({
        total_sessions: 1,
        total_messages: 2,
        total_tokens: 3,
        db_size_mb: 0.01,
        compression_ratio: null,
      });
      await waitFor(() => expect(statsRequestCount).toBe(2));
      expect(screen.getByRole("button", { name: "Refresh memory statistics" })).toBeDisabled();

      resolveAfterCompression({
        total_sessions: 1,
        total_messages: 1,
        total_tokens: 2,
        db_size_mb: 0.01,
        compression_ratio: 1,
      });
      await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("Context compressed"));
      expect(statsRequestCount).toBe(2);
    } finally {
      unmount();
    }
  });

  it("releases the memory refresh guard after a synchronous stats failure", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const consoleError = vi.spyOn(console, "error").mockImplementation(() => undefined);
    vi.mocked(invoke).mockImplementation((command) => {
      if (command === "get_stats") throw new Error("stats failed");
      return Promise.resolve({});
    });
    const { MemoryBrowser } = await import("@/components/memory/MemoryBrowser");
    const { unmount } = render(<MemoryBrowser />);
    const statsCalls = () => vi.mocked(invoke).mock.calls.filter(([name]) => name === "get_stats");

    try {
      const refresh = screen.getByRole("button", { name: "Refresh memory statistics" });
      await waitFor(() => expect(refresh).toBeEnabled());
      expect(statsCalls()).toHaveLength(1);

      fireEvent.click(refresh);
      await waitFor(() => expect(statsCalls()).toHaveLength(2));
      expect(refresh).toHaveAttribute("aria-busy", "false");
    } finally {
      unmount();
      consoleError.mockRestore();
    }
  });

  it("surfaces memory search failures separately and retries the last query", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    let searchAttempts = 0;
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_stats") {
        return {
          total_sessions: 1,
          total_messages: 2,
          total_tokens: 3,
          db_size_mb: 0.01,
          compression_ratio: null,
        };
      }
      if (command === "search_memory") {
        searchAttempts += 1;
        if (searchAttempts === 1) throw new Error("search failed");
        return [{ id: "entry-1", content: "Found memory", score: 0.9 }];
      }
      return {};
    });
    const { MemoryBrowser } = await import("@/components/memory/MemoryBrowser");
    const { unmount } = render(<MemoryBrowser />);

    try {
      const input = screen.getByRole("textbox", { name: "Search memory" });
      fireEvent.change(input, { target: { value: "needle" } });
      fireEvent.click(screen.getByRole("button", { name: "Search" }));

      const alert = await screen.findByRole("alert");
      expect(alert).toHaveTextContent("Memory search failed: Error: search failed");
      expect(alert).toHaveTextContent("search failed");
      expect(screen.queryByText(/Memory statistics unavailable/)).not.toBeInTheDocument();

      fireEvent.change(input, { target: { value: "different query" } });
      fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
      await waitFor(() => expect(searchAttempts).toBe(2));
      const searchCalls = vi.mocked(invoke).mock.calls.filter(([name]) => name === "search_memory");
      expect(searchCalls[1]?.[1]).toEqual({ query: "needle", limit: 20 });
      await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
      expect(screen.getByText("Found memory")).toBeInTheDocument();
    } finally {
      unmount();
    }
  });

  it("trims search queries, clears stale results, and ignores out-of-order responses", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    let resolveAlpha!: (value: unknown[]) => void;
    let resolveBeta!: (value: unknown[]) => void;
    const alphaPending = new Promise<unknown[]>((resolve) => { resolveAlpha = resolve; });
    const betaPending = new Promise<unknown[]>((resolve) => { resolveBeta = resolve; });
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === "get_stats") {
        return {
          total_sessions: 1,
          total_messages: 2,
          total_tokens: 3,
          db_size_mb: 0.01,
          compression_ratio: null,
        };
      }
      if (command === "search_memory") {
        const query = args && !Array.isArray(args) && typeof args === "object" && "query" in args
          ? args.query
          : undefined;
        return query === "alpha" ? alphaPending : betaPending;
      }
      return {};
    });
    const { MemoryBrowser } = await import("@/components/memory/MemoryBrowser");
    const { unmount } = render(<MemoryBrowser />);

    try {
      const input = screen.getByRole("textbox", { name: "Search memory" });
      const search = screen.getByRole("button", { name: "Search" });
      fireEvent.change(input, { target: { value: "  alpha  " } });
      fireEvent.click(search);
      fireEvent.change(input, { target: { value: " beta " } });
      expect(search).toBeEnabled();
      fireEvent.click(search);

      const searchCalls = () => vi.mocked(invoke).mock.calls.filter(([name]) => name === "search_memory");
      await waitFor(() => expect(searchCalls()).toHaveLength(2));
      expect(searchCalls()[0]?.[1]).toEqual({ query: "alpha", limit: 20 });
      expect(searchCalls()[1]?.[1]).toEqual({ query: "beta", limit: 20 });
      expect(screen.queryByText("Alpha memory")).not.toBeInTheDocument();

      await act(async () => {
        resolveAlpha([{ id: "alpha", content: "Alpha memory", score: 0.8 }]);
        await Promise.resolve();
        await Promise.resolve();
      });
      expect(screen.queryByText("Alpha memory")).not.toBeInTheDocument();

      await act(async () => {
        resolveBeta([{ id: "beta", content: "Beta memory", score: 0.9 }]);
        await Promise.resolve();
        await Promise.resolve();
      });
      await waitFor(() => expect(screen.getByText("Beta memory")).toBeInTheDocument());
      expect(screen.queryByText("Alpha memory")).not.toBeInTheDocument();
    } finally {
      unmount();
    }
  });

  it("renders memory provenance as text and preserves small relevance scores", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const result: MemorySearchResult = {
      id: "inspection-stop",
      content: '<img src="invalid" onerror="alert(1)"> stop ACK is historical evidence',
      score: 0.00000189,
      timestamp: "2026-11-23T00:00:00Z",
      metadata: { source: 'run:inspection/action:stop "original"', tags: ["episodic"], importance: 0.5 },
    };
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_stats") return { total_sessions: 1, total_messages: 2, total_tokens: 3, db_size_mb: 0.01, compression_ratio: null };
      if (command === "search_memory") return [result];
      return {};
    });
    const { MemoryBrowser } = await import("@/components/memory/MemoryBrowser");
    const { unmount } = render(<MemoryBrowser />);
    try {
      const input = screen.getByRole("textbox", { name: "Search memory" });
      fireEvent.change(input, { target: { value: "stop" } });
      fireEvent.click(screen.getByRole("button", { name: "Search" }));
      await screen.findByText(result.content);
      expect(screen.getByText("Relevance: 0.00000189")).toBeInTheDocument();
      expect(screen.getByText('Source: run:inspection/action:stop "original"')).toBeInTheDocument();
      expect(screen.getByText(result.timestamp)).toHaveAttribute("datetime", result.timestamp);
      expect(document.querySelector('img[src="invalid"]')).not.toBeInTheDocument();
      fireEvent.change(input, { target: { value: "draft query" } });
      expect(screen.getByText("Query: stop")).toBeInTheDocument();
      expect(vi.mocked(invoke).mock.calls.filter(([name]) => name === "search_memory")).toHaveLength(1);
    } finally {
      unmount();
    }
  });

  it("does not submit a memory search while confirming IME input", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_stats") return { total_sessions: 1, total_messages: 2, total_tokens: 3, db_size_mb: 0.01, compression_ratio: null };
      if (command === "search_memory") return [];
      return {};
    });
    const { MemoryBrowser } = await import("@/components/memory/MemoryBrowser");
    const { unmount } = render(<MemoryBrowser />);
    try {
      const input = screen.getByRole("textbox", { name: "Search memory" });
      fireEvent.change(input, { target: { value: "电池" } });
      fireEvent.keyDown(input, { key: "Enter", isComposing: true });
      fireEvent.keyDown(input, { key: "Enter", keyCode: 229 });
      expect(vi.mocked(invoke).mock.calls.filter(([name]) => name === "search_memory")).toHaveLength(0);
      fireEvent.keyDown(input, { key: "Enter", keyCode: 13 });
      await screen.findByText("No matching memories found.");
      expect(vi.mocked(invoke).mock.calls.filter(([name]) => name === "search_memory")).toEqual([
        ["search_memory", { query: "电池", limit: 20 }],
      ]);
    } finally {
      unmount();
    }
  });

  it("disables blank memory searches and announces an empty result", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_stats") {
        return {
          total_sessions: 1,
          total_messages: 2,
          total_tokens: 3,
          db_size_mb: 0.01,
          compression_ratio: null,
        };
      }
      if (command === "search_memory") return [];
      return {};
    });
    const { MemoryBrowser } = await import("@/components/memory/MemoryBrowser");
    const { unmount } = render(<MemoryBrowser />);

    try {
      const input = screen.getByRole("textbox", { name: "Search memory" });
      const search = screen.getByRole("button", { name: "Search" });
      expect(search).toBeDisabled();
      fireEvent.click(search);
      expect(vi.mocked(invoke).mock.calls.filter(([name]) => name === "search_memory")).toHaveLength(0);

      fireEvent.change(input, { target: { value: "   " } });
      expect(search).toBeDisabled();
      fireEvent.change(input, { target: { value: "missing" } });
      fireEvent.click(search);

      const searchPanel = screen.getByRole("heading", { name: "Memory Search" }).closest("div") as HTMLElement;
      const empty = await within(searchPanel).findByRole("status");
      expect(empty).toHaveTextContent("No matching memories found.");
      expect(vi.mocked(invoke).mock.calls.filter(([name]) => name === "search_memory")).toHaveLength(1);
    } finally {
      unmount();
    }
  });

  it("keeps memory compression single-flight and restores the action after refresh", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    let finishCompression!: (success: boolean) => void;
    const triggerCompression = vi.fn(
      () => new Promise<boolean>((resolve) => { finishCompression = resolve; }),
    );
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "get_stats") {
        return {
          total_sessions: 1,
          total_messages: 1,
          total_tokens: 2,
          db_size_mb: 0.01,
          compression_ratio: 1,
        };
      }
      return {};
    });
    useAppStore.setState({ triggerCompression });
    const { MemoryBrowser } = await import("@/components/memory/MemoryBrowser");
    const { unmount } = render(<MemoryBrowser />);

    try {
      const compress = screen.getByRole("button", { name: "Compress" });
      await waitFor(() => expect(vi.mocked(invoke).mock.calls.filter(([name]) => name === "get_stats")).toHaveLength(1));

      fireEvent.click(compress);
      fireEvent.click(compress);
      expect(triggerCompression).toHaveBeenCalledOnce();
      expect(compress).toBeDisabled();
      expect(compress).toHaveAttribute("aria-busy", "true");
      expect(screen.getByRole("status")).toHaveTextContent("Compressing context");

      await act(async () => {
        finishCompression(true);
        await Promise.resolve();
        await Promise.resolve();
      });
      await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("Context compressed"));
      await waitFor(() => expect(compress).toBeEnabled());
      expect(compress).toHaveAttribute("aria-busy", "false");
      expect(vi.mocked(invoke).mock.calls.filter(([name]) => name === "get_stats")).toHaveLength(2);
    } finally {
      unmount();
    }
  });

  it("keeps process metrics and tasks operable on narrow workspaces", async () => {
    const loadTasks = vi.fn().mockResolvedValue(undefined);
    const loadSystemHealth = vi.fn().mockResolvedValue(undefined);
    const loadRuntimeLifecycle = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      loadTasks,
      loadSystemHealth,
      loadRuntimeLifecycle,
      tasks: [],
      runs: {
        "run-1": {
          thread_id: "thread-1",
          request_id: "request-1",
          run_id: "run-1",
          trace_id: "trace-1",
          agent_id: "agent-planner",
          snapshot_fingerprint: "fp-1",
          state: "running",
          sequence: 4,
          messages: [],
          pending_action: null,
          error: null,
          recovery_required: false,
          ack_required: false,
          ecc: null,
        },
      },
      runtimeLifecycleStatus: "ready",
      // The shape `get_system_health` actually returns: context and metrics
      // are explicit nulls, never synthesized numbers.
      systemHealth: {
        agents: { running: 1, total: 2 },
        scheduler: { used: 1, capacity: 4, closed: false },
        context: null,
        metrics: null,
      },
    });
    const { ProcessPanel } = await import("@/components/process/ProcessPanel");

    render(<ProcessPanel />);

    expect(screen.getByRole("region", { name: "System health" })).toHaveClass(
      "grid-cols-2",
      "lg:grid-cols-4",
    );
    const taskTable = screen.getByRole("region", { name: "Task table" });
    expect(taskTable).toHaveAttribute("tabindex", "0");
    expect(taskTable).toHaveClass("overflow-auto", "focus-visible:ring-2");
    expect(screen.getByText("Durable activity (1 active)")).toBeInTheDocument();
    expect(screen.getByText("run-1")).toBeInTheDocument();
    expect(screen.getByText("agent-planner")).toBeInTheDocument();
    expect(screen.getByText("run-1").closest("article")?.parentElement).not.toHaveAttribute("aria-live");
    // Unprojected metrics read as Unavailable with no progressbar.
    expect(screen.getByText("Context usage and error metrics are not exposed by this runtime.")).toBeInTheDocument();
    expect(screen.queryByRole("progressbar")).not.toBeInTheDocument();
    expect(screen.getAllByText("Unavailable").length).toBeGreaterThanOrEqual(2);
    expect(screen.queryByText("25.0%")).not.toBeInTheDocument();
  });

  it("treats a browser-preview runtime as a benign status rather than a danger alert", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    useAppStore.setState({
      loadSystemHealth: vi.fn().mockResolvedValue(undefined),
      loadRuntimeLifecycle: vi.fn().mockResolvedValue(undefined),
      loadTasks: vi.fn().mockResolvedValue(undefined),
      systemHealth: null,
      systemHealthStatus: "unavailable",
      systemHealthError: null,
      tasks: [],
      tasksStatus: "unavailable",
      tasksError: null,
      runs: {},
      runtimeLifecycleStatus: "unavailable",
    });
    const { ProcessPanel } = await import("@/components/process/ProcessPanel");

    render(<ProcessPanel />);

    const notice = await screen.findByText(/Runtime health is unavailable/);
    expect(notice.closest("[role]")).toHaveAttribute("role", "status");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Retry" })).not.toBeInTheDocument();
  });

  it("projects real robot diagnostics without inventing missing state", async () => {
    const { RobotSafetyCard } = await import("@/components/process/ProcessPanel");

    render(
      <RobotSafetyCard
        robot={{
          assurance_mode: "guarded",
          connection_state: "connected",
          telemetry_fresh: false,
          telemetry_age_ms: 250,
          operating_state: "protective_stopped",
          last_protective_stop: { reason: "telemetry timeout", occurred_at: "2026-09-10T08:00:00Z" },
        }}
      />,
    );

    expect(screen.getByRole("heading", { name: "Robot safety" })).toBeInTheDocument();
    expect(screen.getAllByText("Guarded").length).toBeGreaterThan(0);
    expect(screen.getByText("Connected")).toBeInTheDocument();
    expect(screen.getByText("Stale")).toBeInTheDocument();
    expect(screen.getByText("Protective stopped")).toBeInTheDocument();
    expect(screen.getByText(/telemetry timeout/)).toBeInTheDocument();

    const { unmount } = render(<RobotSafetyCard robot={{}} />);
    try {
      expect(screen.getAllByText("Unavailable").length).toBeGreaterThan(0);
      expect(screen.queryByText("Ready")).not.toBeInTheDocument();
    } finally {
      unmount();
    }
  });

  it("keeps an outer success with an unconfirmed inner ACK visibly unconfirmed", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(invoke).mockResolvedValueOnce({
      state: "Succeeded",
      output: JSON.stringify({ ack_stage: "requested", safe_state: "unconfirmed", safe_state_confirmed: false }),
      runtime_run_id: "agent:requested-stop",
    });
    const { RobotSafetyCard } = await import("@/components/process/ProcessPanel");

    render(<RobotSafetyCard robot={{ assurance_mode: "legacy", connection_state: "connected" }} />);

    fireEvent.click(screen.getByRole("button", { name: "Request protective stop" }));
    await waitFor(() => expect(invoke).toHaveBeenCalledWith("execute_tool", {
      name: "robot_control",
      arguments: { action: "stop" },
    }));
    expect(await screen.findByText("Protective stop request sent; device SafeState is not confirmed.")).toBeInTheDocument();
    expect(screen.getByText(/Legacy\/non-safety-rated mode/)).toBeInTheDocument();
    expect(screen.queryByText("Device confirmed SafeState.")).not.toBeInTheDocument();
    await waitFor(() => expect(invoke).toHaveBeenCalledWith("acknowledge_run", { runId: "agent:requested-stop" }));
  });

  it("keeps protective stop single-flight and distinguishes explicit ACK states", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    let resolveStop!: (value: { state: string; output?: string; runtime_run_id?: string }) => void;
    const pendingStop = new Promise<{ state: string; output?: string; runtime_run_id?: string }>((resolve) => { resolveStop = resolve; });
    vi.mocked(invoke).mockImplementationOnce(async () => pendingStop);
    const { RobotSafetyCard } = await import("@/components/process/ProcessPanel");

    render(<RobotSafetyCard robot={{ assurance_mode: "guarded", connection_state: "connected" }} />);

    const stopButton = screen.getByRole("button", { name: "Request protective stop" });
    fireEvent.click(stopButton);
    expect(stopButton).toBeDisabled();
    fireEvent.click(stopButton);
    expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === "execute_tool")).toHaveLength(1);
    expect(invoke).not.toHaveBeenCalledWith("acknowledge_run", expect.anything());

    resolveStop({
      state: "Succeeded",
      output: JSON.stringify({ ack_stage: "accepted" }),
      runtime_run_id: "agent:pending-stop",
    });
    await waitFor(() => expect(screen.getByText("Device accepted the protective stop request; waiting for SafeState.")).toBeInTheDocument());
    expect(screen.queryByText("Device confirmed SafeState.")).not.toBeInTheDocument();
    await waitFor(() => expect(invoke).toHaveBeenCalledWith("acknowledge_run", { runId: "agent:pending-stop" }));
  });

  it("keeps the device stop observation when runtime delivery acknowledgment fails", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "execute_tool") return {
        state: "Succeeded", output: JSON.stringify({ ack_stage: "accepted" }), runtime_run_id: "agent:stop-delivery",
      };
      if (command === "acknowledge_run") throw new Error("ACK unavailable");
      return {};
    });
    const { RobotSafetyCard } = await import("@/components/process/ProcessPanel");
    render(<RobotSafetyCard robot={{ assurance_mode: "guarded", connection_state: "connected" }} />);
    fireEvent.click(screen.getByRole("button", { name: "Request protective stop" }));
    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("agent:stop-delivery"));
    expect(screen.getByRole("alert")).toHaveTextContent("ACK unavailable");
    expect(screen.getByText("Device accepted the protective stop request; waiting for SafeState.")).toBeInTheDocument();
    expect(screen.queryByText("Device confirmed SafeState.")).not.toBeInTheDocument();
    expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === "execute_tool")).toHaveLength(1);
    expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === "acknowledge_run")).toHaveLength(1);
  });

  it("recognizes SafeState only from explicit inner confirmation fields", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(invoke).mockResolvedValueOnce({
      state: "Succeeded",
      output: JSON.stringify({ ack_stage: "safe_state", safe_state: "confirmed", safe_state_confirmed: true }),
    });
    const { RobotSafetyCard } = await import("@/components/process/ProcessPanel");

    render(<RobotSafetyCard robot={{ assurance_mode: "guarded", connection_state: "connected" }} />);

    fireEvent.click(screen.getByRole("button", { name: "Request protective stop" }));
    await waitFor(() => expect(screen.getByText("Device confirmed SafeState.")).toBeInTheDocument());
  });

  it("does not infer SafeState without the exact device ack stage", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(invoke).mockResolvedValueOnce({
      state: "Succeeded",
      output: JSON.stringify({ ack_stage: "safestate", safe_state: "confirmed", safe_state_confirmed: true }),
    });
    const { RobotSafetyCard } = await import("@/components/process/ProcessPanel");

    render(<RobotSafetyCard robot={{ assurance_mode: "guarded", connection_state: "connected" }} />);

    fireEvent.click(screen.getByRole("button", { name: "Request protective stop" }));
    await waitFor(() => expect(screen.getByText("Protective stop request sent; device SafeState is not confirmed.")).toBeInTheDocument());
    expect(screen.queryByText("Device confirmed SafeState.")).not.toBeInTheDocument();
  });

  it("does not commit an unchanged active-run sibling card when one run streams", async () => {
    const { ActiveRunCard } = await import("@/components/process/ProcessPanel");
    const makeRun = (runId: string, sequence: number) => ({
      thread_id: `thread-${runId}`,
      request_id: `request-${runId}`,
      run_id: runId,
      trace_id: `trace-${runId}`,
      agent_id: "agent-planner",
      snapshot_fingerprint: `fp-${runId}`,
      state: "running" as const,
      sequence,
      messages: [],
      pending_action: null,
      error: null,
      recovery_required: false,
      ack_required: false,
      ecc: null,
    });
    const firstRun = makeRun("run-first", 1);
    const secondRun = makeRun("run-second", 1);
    const firstRenders = vi.fn();
    const secondRenders = vi.fn();
    const cardType = ActiveRunCard as typeof ActiveRunCard & {
      type: (props: { run: typeof firstRun }) => unknown;
    };
    const cardRender = vi.spyOn(cardType, "type");
    try {
      const view = render(
        <>
          <Profiler id="active-run-first-card" onRender={firstRenders}>
            <ActiveRunCard run={firstRun} />
          </Profiler>
          <Profiler id="active-run-second-card" onRender={secondRenders}>
            <ActiveRunCard run={secondRun} />
          </Profiler>
        </>,
      );

      view.rerender(
        <>
          <Profiler id="active-run-first-card" onRender={firstRenders}>
            <ActiveRunCard run={{ ...firstRun, sequence: 2 }} />
          </Profiler>
          <Profiler id="active-run-second-card" onRender={secondRenders}>
            <ActiveRunCard run={secondRun} />
          </Profiler>
        </>,
      );

      expect(cardRender.mock.calls.filter(([props]) => props.run === secondRun)).toHaveLength(1);
      expect(cardRender.mock.calls.filter(([props]) => props.run.run_id === firstRun.run_id)).toHaveLength(2);
      expect(firstRenders).toHaveBeenCalled();
      expect(secondRenders).toHaveBeenCalled();
      expect(screen.getByText("run-first")).toBeInTheDocument();
      expect(screen.getByText("run-second")).toBeInTheDocument();
      expect(screen.getByText("Sequence 2")).toBeInTheDocument();
    } finally {
      cardRender.mockRestore();
    }
  });

  it("skips overlapping process polling refreshes until the current load settles", async () => {
    vi.useFakeTimers();
    let resolveHealth!: () => void;
    let resolveLifecycle!: () => void;
    const healthPending = new Promise<void>((resolve) => { resolveHealth = resolve; });
    const lifecyclePending = new Promise<void>((resolve) => { resolveLifecycle = resolve; });
    const loadTasks = vi.fn().mockResolvedValue(undefined);
    const loadSystemHealth = vi.fn(() => healthPending);
    const loadRuntimeLifecycle = vi.fn(() => lifecyclePending);
    useAppStore.setState({ loadTasks, loadSystemHealth, loadRuntimeLifecycle });
    const { ProcessPanel } = await import("@/components/process/ProcessPanel");
    const { unmount } = render(<ProcessPanel />);

    try {
      expect(loadTasks).toHaveBeenCalledOnce();
      expect(loadSystemHealth).toHaveBeenCalledOnce();
      expect(loadRuntimeLifecycle).toHaveBeenCalledOnce();

      await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
      expect(loadSystemHealth).toHaveBeenCalledOnce();
      expect(loadRuntimeLifecycle).toHaveBeenCalledOnce();

      resolveHealth();
      resolveLifecycle();
      await act(async () => { await Promise.resolve(); await Promise.resolve(); });
      await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
      expect(loadSystemHealth).toHaveBeenCalledTimes(2);
      expect(loadRuntimeLifecycle).toHaveBeenCalledTimes(2);

      unmount();
      await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
      expect(loadSystemHealth).toHaveBeenCalledTimes(2);
      expect(loadRuntimeLifecycle).toHaveBeenCalledTimes(2);
    } finally {
      unmount();
      vi.useRealTimers();
    }
  });

  it("pauses process polling while the document is hidden and refreshes once when visible again", async () => {
    vi.useFakeTimers();
    const originalVisibilityState = Object.getOwnPropertyDescriptor(document, "visibilityState");
    let visibilityState: DocumentVisibilityState = "visible";
    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      get: () => visibilityState,
    });
    const loadTasks = vi.fn().mockResolvedValue(undefined);
    const loadSystemHealth = vi.fn().mockResolvedValue(undefined);
    const loadRuntimeLifecycle = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({ loadTasks, loadSystemHealth, loadRuntimeLifecycle });
    const { ProcessPanel } = await import("@/components/process/ProcessPanel");
    const { unmount } = render(<ProcessPanel />);

    try {
      expect(loadSystemHealth).toHaveBeenCalledOnce();
      expect(loadRuntimeLifecycle).toHaveBeenCalledOnce();

      visibilityState = "hidden";
      await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
      expect(loadSystemHealth).toHaveBeenCalledOnce();
      expect(loadRuntimeLifecycle).toHaveBeenCalledOnce();

      visibilityState = "visible";
      await act(async () => {
        document.dispatchEvent(new Event("visibilitychange"));
        await Promise.resolve();
      });
      expect(loadSystemHealth).toHaveBeenCalledTimes(2);
      expect(loadRuntimeLifecycle).toHaveBeenCalledTimes(2);
    } finally {
      unmount();
      if (originalVisibilityState) {
        Object.defineProperty(document, "visibilityState", originalVisibilityState);
      } else {
        Reflect.deleteProperty(document, "visibilityState");
      }
      vi.useRealTimers();
    }
  });

  it("suspends process polling while the window is blurred and catches up once on focus", async () => {
    vi.useFakeTimers();
    const loadTasks = vi.fn().mockResolvedValue(undefined);
    const loadSystemHealth = vi.fn().mockResolvedValue(undefined);
    const loadRuntimeLifecycle = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({ loadTasks, loadSystemHealth, loadRuntimeLifecycle });
    const { ProcessPanel } = await import("@/components/process/ProcessPanel");
    const { unmount } = render(<ProcessPanel />);

    try {
      expect(loadSystemHealth).toHaveBeenCalledOnce();
      expect(loadRuntimeLifecycle).toHaveBeenCalledOnce();

      window.dispatchEvent(new Event("blur"));
      await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
      expect(loadSystemHealth).toHaveBeenCalledOnce();
      expect(loadRuntimeLifecycle).toHaveBeenCalledOnce();

      await act(async () => {
        window.dispatchEvent(new Event("focus"));
        await Promise.resolve();
      });
      expect(loadSystemHealth).toHaveBeenCalledTimes(2);
      expect(loadRuntimeLifecycle).toHaveBeenCalledTimes(2);

      await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
      expect(loadSystemHealth).toHaveBeenCalledTimes(3);
      expect(loadRuntimeLifecycle).toHaveBeenCalledTimes(3);
    } finally {
      unmount();
      vi.useRealTimers();
    }
  });

  it("offers a task-ledger retry without adding task polling", async () => {
    const loadTasks = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      tasksStatus: "error",
      tasksError: "task ledger failed",
      loadTasks,
    });
    const { ProcessPanel } = await import("@/components/process/ProcessPanel");
    render(<ProcessPanel />);

    const alert = screen.getByRole("alert");
    expect(alert).toHaveTextContent("task ledger failed");
    expect(loadTasks).toHaveBeenCalledOnce();
    fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(loadTasks).toHaveBeenCalledTimes(2);
  });

  it("skips overlapping diagnostics polling without reloading governance on each interval", async () => {
    vi.useFakeTimers();
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    let resolveDiagnostics!: (value: object) => void;
    let resolveLogs!: (value: unknown[]) => void;
    let resolveGovernance!: () => void;
    const diagnosticsPending = new Promise<object>((resolve) => { resolveDiagnostics = resolve; });
    const logsPending = new Promise<unknown[]>((resolve) => { resolveLogs = resolve; });
    const governancePending = new Promise<void>((resolve) => { resolveGovernance = resolve; });
    const loadGovernanceProposals = vi.fn(() => governancePending);
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "run_diagnostics") return diagnosticsPending;
      if (command === "get_logs") return logsPending;
      return {};
    });
    useAppStore.setState({ loadGovernanceProposals });
    const { DebugPanel } = await import("@/components/debug/DebugPanel");
    const { unmount } = render(<DebugPanel />);

    const commandCalls = (command: string) => vi.mocked(invoke).mock.calls.filter(([name]) => name === command);
    try {
      expect(screen.getByRole("button", { name: "Refresh diagnostics" })).toBeDisabled();
      expect(commandCalls("run_diagnostics")).toHaveLength(1);
      expect(commandCalls("get_logs")).toHaveLength(1);

      await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
      expect(commandCalls("run_diagnostics")).toHaveLength(1);
      expect(commandCalls("get_logs")).toHaveLength(1);

      resolveDiagnostics({
        status: "healthy",
        provider_available: true,
        memory_available: true,
        config_loaded: true,
        uptime_seconds: 1,
        metrics: { total_requests: 0, total_tokens: 0, avg_latency_ms: 0, error_count: 0 },
        issues: [],
      });
      resolveLogs([]);
      await act(async () => { await Promise.resolve(); await Promise.resolve(); });
      await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
      expect(commandCalls("run_diagnostics")).toHaveLength(1);
      expect(commandCalls("get_logs")).toHaveLength(1);
      expect(loadGovernanceProposals).toHaveBeenCalledOnce();

      resolveGovernance();
      await act(async () => { await Promise.resolve(); await Promise.resolve(); });
      await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
      expect(commandCalls("run_diagnostics")).toHaveLength(2);
      expect(commandCalls("get_logs")).toHaveLength(2);
      expect(loadGovernanceProposals).toHaveBeenCalledOnce();

      unmount();
      await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
      expect(commandCalls("run_diagnostics")).toHaveLength(2);
      expect(commandCalls("get_logs")).toHaveLength(2);
    } finally {
      unmount();
      vi.useRealTimers();
    }
  });

  it("surfaces diagnostics refresh failures as an alert with an accessible retry control", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "run_diagnostics") throw new Error("diagnostics failed");
      if (command === "get_logs") return [];
      return {};
    });
    useAppStore.setState({ loadGovernanceProposals: vi.fn().mockResolvedValue(undefined) });
    const { DebugPanel } = await import("@/components/debug/DebugPanel");
    const { unmount } = render(<DebugPanel />);

    try {
      const alert = await screen.findByRole("alert");
      expect(alert).toHaveTextContent("Could not load diagnostics.");
      expect(alert).toHaveTextContent("diagnostics failed");
      const refresh = screen.getByRole("button", { name: "Refresh diagnostics" });
      expect(refresh).toBeEnabled();
      expect(refresh).toHaveAttribute("aria-busy", "false");
      expect(refresh).toHaveClass("min-h-11", "min-w-11", "focus-visible:ring-2");
      expect(within(alert).getByRole("button", { name: "Retry" })).toHaveClass("min-h-11");
    } finally {
      unmount();
    }
  });

  it("announces a successful empty log response without treating a pending request as empty", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    let resolveLogs!: (value: unknown[]) => void;
    const logsPending = new Promise<unknown[]>((resolve) => { resolveLogs = resolve; });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "run_diagnostics") {
        return {
          status: "healthy",
          provider_available: true,
          memory_available: true,
          config_loaded: true,
          uptime_seconds: 1,
          metrics: { total_requests: 0, total_tokens: 0, avg_latency_ms: 0, error_count: 0 },
          issues: [],
        };
      }
      if (command === "get_logs") return logsPending;
      return {};
    });
    useAppStore.setState({
      governanceStatus: "unavailable",
      loadGovernanceProposals: vi.fn().mockResolvedValue(undefined),
    });
    const { DebugPanel } = await import("@/components/debug/DebugPanel");
    const { unmount } = render(<DebugPanel />);

    try {
      await waitFor(() => expect(document.getElementById("debug-recent-logs-title")).toBeInTheDocument());
      await waitFor(() => expect(vi.mocked(invoke).mock.calls.some(([command]) => command === "get_logs")).toBe(true));
      const getLogsSection = () => document.getElementById("debug-recent-logs-title")?.closest("section") as HTMLElement;
      expect(within(getLogsSection()).queryByRole("status")).not.toBeInTheDocument();
      await act(async () => {
        resolveLogs([]);
        await Promise.resolve();
        await Promise.resolve();
      });
      const emptyState = await within(getLogsSection()).findByRole("status");
      expect(emptyState).toHaveTextContent("No recent logs.");
      expect(within(getLogsSection()).queryByRole("alert")).not.toBeInTheDocument();
    } finally {
      unmount();
    }
  });

  it("wraps long unbroken log messages without hiding diagnostic text", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const longMessage = "x".repeat(4096);
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "run_diagnostics") {
        return {
          status: "healthy",
          provider_available: true,
          memory_available: true,
          config_loaded: true,
          uptime_seconds: 1,
          metrics: { total_requests: 1, total_tokens: 2, avg_latency_ms: 3, error_count: 0 },
          issues: [],
        };
      }
      if (command === "get_logs") {
        return [{ timestamp: "2026-08-09T00:00:00.000Z", level: "error", message: longMessage }];
      }
      return {};
    });
    useAppStore.setState({
      governanceStatus: "unavailable",
      loadGovernanceProposals: vi.fn().mockResolvedValue(undefined),
    });
    const { DebugPanel } = await import("@/components/debug/DebugPanel");
    const { unmount } = render(<DebugPanel />);

    try {
      const message = await screen.findByText(longMessage);
      expect(message).toHaveClass("min-w-0", "flex-1", "break-words");
      expect(message.parentElement).toHaveClass("min-w-0");
    } finally {
      unmount();
    }
  });

  it("keeps successful logs and ready governance visible when cold diagnostics fail", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const loadGovernanceProposals = vi.fn().mockResolvedValue(undefined);
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "run_diagnostics") throw new Error("diagnostics failed");
      if (command === "get_logs") {
        return [{ timestamp: "2026-08-09T00:00:00.000Z", level: "info", message: "log stays visible" }];
      }
      return {};
    });
    useAppStore.setState({
      governanceProposals: [{
        proposal_id: "proposal-ready",
        domain: "model",
        target: "ready-model",
        summary: "proposal remains visible",
        before_fingerprint: "before",
        after_fingerprint: "after",
        requested_by: "operator",
        status: "proposed",
        reviewer_id: null,
        audit_reference: null,
        created_at: "2026-08-09T00:00:00.000Z",
        decided_at: null,
        applied_at: null,
      }],
      governanceStatus: "ready",
      governanceError: null,
      loadGovernanceProposals,
    });
    const { DebugPanel } = await import("@/components/debug/DebugPanel");
    const { unmount } = render(<DebugPanel />);

    try {
      const alert = await screen.findByRole("alert");
      expect(alert).toHaveTextContent("Could not load diagnostics.");
      expect(await screen.findByText("log stays visible")).toBeInTheDocument();
      expect(screen.getByText("proposal remains visible")).toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Approve" })).toBeEnabled();
      expect(screen.getByRole("button", { name: "Reject" })).toBeEnabled();
      expect(loadGovernanceProposals).toHaveBeenCalledOnce();
    } finally {
      unmount();
    }
  });

  it("preserves the last diagnostics when a logs refresh fails and retries logs without governance polling", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    let logAttempts = 0;
    const loadGovernanceProposals = vi.fn().mockResolvedValue(undefined);
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "run_diagnostics") {
        return {
          status: "healthy",
          provider_available: true,
          memory_available: true,
          config_loaded: true,
          uptime_seconds: 1,
          metrics: { total_requests: 1, total_tokens: 2, avg_latency_ms: 3, error_count: 0 },
          issues: [],
        };
      }
      if (command === "get_logs") {
        logAttempts += 1;
        if (logAttempts === 2) throw new Error("logs failed");
        return [{ timestamp: "2026-08-09T00:00:00.000Z", level: "info", message: "last successful log" }];
      }
      return {};
    });
    useAppStore.setState({
      governanceStatus: "unavailable",
      loadGovernanceProposals,
    });
    const { DebugPanel } = await import("@/components/debug/DebugPanel");
    const { unmount } = render(<DebugPanel />);

    try {
      await screen.findByText("last successful log");
      fireEvent.click(screen.getByRole("button", { name: "Refresh diagnostics" }));

      const alert = await screen.findByRole("alert");
      expect(alert).toHaveTextContent("Could not load recent logs.");
      expect(alert).toHaveTextContent("logs failed");
      expect(screen.getByText("last successful log")).toBeInTheDocument();
      const governanceCallsBeforeLogRetry = loadGovernanceProposals.mock.calls.length;
      fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));

      await waitFor(() => expect(logAttempts).toBe(3));
      expect(loadGovernanceProposals).toHaveBeenCalledTimes(governanceCallsBeforeLogRetry);
    } finally {
      unmount();
    }
  });

  it("retains governance proposals and offers an independent retry after their projection fails", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const loadGovernanceProposals = vi.fn().mockResolvedValue(undefined);
    const reviewGovernanceChange = vi.fn().mockResolvedValue(undefined);
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "run_diagnostics") {
        return {
          status: "healthy",
          provider_available: true,
          memory_available: true,
          config_loaded: true,
          uptime_seconds: 1,
          metrics: { total_requests: 1, total_tokens: 2, avg_latency_ms: 3, error_count: 0 },
          issues: [],
        };
      }
      if (command === "get_logs") return [];
      return {};
    });
    useAppStore.setState({
      governanceProposals: [{
        proposal_id: "proposal-1",
        domain: "model",
        target: "test-model",
        summary: "Keep this proposal visible",
        before_fingerprint: "before",
        after_fingerprint: "after",
        requested_by: "operator",
        status: "proposed",
        reviewer_id: null,
        audit_reference: null,
        created_at: "2026-08-09T00:00:00.000Z",
        decided_at: null,
        applied_at: null,
      }],
      governanceStatus: "error",
      governanceError: "list_governance_proposals failed",
      loadGovernanceProposals,
      reviewGovernanceChange,
    });
    const { DebugPanel } = await import("@/components/debug/DebugPanel");
    const { unmount } = render(<DebugPanel />);

    try {
      await screen.findByText("Keep this proposal visible");
      await waitFor(() => expect(loadGovernanceProposals).toHaveBeenCalledOnce());
      const alert = screen.getByRole("alert");
      expect(alert).toHaveTextContent("Could not load governance proposals.");
      expect(alert).toHaveTextContent("list_governance_proposals failed");
      const approve = screen.getByRole("button", { name: "Approve" });
      const reject = screen.getByRole("button", { name: "Reject" });
      expect(approve).toBeDisabled();
      expect(reject).toBeDisabled();
      expect(approve).toHaveAttribute("aria-disabled", "true");
      expect(reject).toHaveAttribute("aria-disabled", "true");
      fireEvent.click(approve);
      fireEvent.click(reject);
      expect(confirm).not.toHaveBeenCalled();
      expect(reviewGovernanceChange).not.toHaveBeenCalled();
      fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
      await waitFor(() => expect(loadGovernanceProposals).toHaveBeenCalledTimes(2));
      expect(screen.getByText("Keep this proposal visible")).toBeInTheDocument();
    } finally {
      unmount();
    }
  });

  it("only enables governance decisions after the current projection is ready", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const reviewGovernanceChange = vi.fn().mockResolvedValue(undefined);
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "run_diagnostics") {
        return {
          status: "healthy",
          provider_available: true,
          memory_available: true,
          config_loaded: true,
          uptime_seconds: 1,
          metrics: { total_requests: 1, total_tokens: 2, avg_latency_ms: 3, error_count: 0 },
          issues: [],
        };
      }
      if (command === "get_logs") return [];
      return {};
    });
    useAppStore.setState({
      governanceProposals: [{
        proposal_id: "proposal-loading",
        domain: "model",
        target: "loading-model",
        summary: "stale proposal while loading",
        before_fingerprint: "before",
        after_fingerprint: "after",
        requested_by: "operator",
        status: "proposed",
        reviewer_id: null,
        audit_reference: null,
        created_at: "2026-08-09T00:00:00.000Z",
        decided_at: null,
        applied_at: null,
      }],
      governanceStatus: "loading",
      governanceError: null,
      loadGovernanceProposals: vi.fn().mockResolvedValue(undefined),
      reviewGovernanceChange,
    });
    const { DebugPanel } = await import("@/components/debug/DebugPanel");
    const { unmount } = render(<DebugPanel />);

    try {
      await screen.findByText("stale proposal while loading");
      const approve = screen.getByRole("button", { name: "Approve" });
      const reject = screen.getByRole("button", { name: "Reject" });
      expect(approve).toBeDisabled();
      expect(reject).toBeDisabled();
      expect(approve).toHaveAttribute("aria-disabled", "true");
      expect(reject).toHaveAttribute("aria-disabled", "true");

      act(() => useAppStore.setState({ governanceStatus: "ready" }));
      expect(approve).toBeEnabled();
      expect(reject).toBeEnabled();
      expect(approve).toHaveAttribute("aria-disabled", "false");
      expect(reject).toHaveAttribute("aria-disabled", "false");
      vi.mocked(confirm).mockResolvedValue(true);
      fireEvent.click(approve);
      await waitFor(() => expect(confirm).toHaveBeenCalledOnce());
      await waitFor(() => expect(reviewGovernanceChange).toHaveBeenCalledWith("proposal-loading", "approve"));
    } finally {
      unmount();
    }
  });

  it("applies an approved model explicitly and retains the original candidate after a failed readback", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    let proposal = { ...toolProfileProposal(), proposal_id: "model-reviewed", domain: "model" as const,
      target: "config.agent.model", status: "approved" as GovernanceProposal["status"], reviewer_id: "operator" };
    let applications = 0;
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === "run_diagnostics") return { status: "healthy", provider_available: true,
        memory_available: true, uptime_seconds: 1, metrics: null, issues: [] };
      if (command === "get_logs") return [];
      if (command === "list_governance_proposals") return [proposal];
      if (command === "apply_model_change") {
        expect(args).toEqual({ proposalId: "model-reviewed", model: "reviewed-model" });
        applications += 1;
        if (applications === 1) throw new Error("Applied write failed");
        proposal = { ...proposal, status: "applied" };
        return { generation: 2, fingerprint: "sha256:after" };
      }
      if (command === "get_config") return { model: "reviewed-model", theme: "dark" };
      if (command === "get_models") return ["reviewed-model"];
      if (command === "get_provider_projection") return { providerName: "test", model: "reviewed-model",
        generation: 2, snapshotFingerprint: "sha256:after", available: true, capabilities: {}, limitations: [] };
      throw new Error(`unexpected command: ${command}`);
    });
    useAppStore.setState({ ...governanceActions, governanceProposals: [proposal], governanceStatus: "ready",
      currentModel: "test-model", providerProjection: null });
    const { DebugPanel } = await import("@/components/debug/DebugPanel");
    const { unmount } = render(<DebugPanel />);
    try {
      const candidate = await screen.findByRole("textbox", { name: "Reviewed model identifier" });
      const apply = screen.getByRole("button", { name: "Apply reviewed model" });
      expect(apply).toBeDisabled();
      expect(applications).toBe(0);
      fireEvent.change(candidate, { target: { value: "reviewed-model" } });
      fireEvent.click(apply);
      await screen.findByText(/Applied write failed/);
      expect(candidate).toHaveValue("reviewed-model");
      expect(applications).toBe(1);
      expect(useAppStore.getState().governanceProposals[0]?.status).toBe("approved");
      fireEvent.click(apply);
      await screen.findByText("Model applied for new requests. Active runs keep their snapshot.");
      expect(applications).toBe(2);
      expect(useAppStore.getState().currentModel).toBe("reviewed-model");
      expect(useAppStore.getState().governanceProposals[0]?.status).toBe("applied");
      expect(vi.mocked(invoke).mock.calls.map(([command]) => command)).not.toContain("review_governance_change");
      expect(confirm).not.toHaveBeenCalled();
    } finally { unmount(); }
  });

  it("pauses debug diagnostics polling while hidden and refreshes once when visible", async () => {
    vi.useFakeTimers();
    const originalVisibilityState = Object.getOwnPropertyDescriptor(document, "visibilityState");
    let visibilityState: DocumentVisibilityState = "visible";
    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      get: () => visibilityState,
    });
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const loadGovernanceProposals = vi.fn().mockResolvedValue(undefined);
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "run_diagnostics") {
        return {
          status: "healthy",
          provider_available: true,
          memory_available: true,
          config_loaded: true,
          uptime_seconds: 1,
          metrics: null,
          issues: [],
        };
      }
      if (command === "get_logs") return [];
      return {};
    });
    useAppStore.setState({ loadGovernanceProposals });
    const { DebugPanel } = await import("@/components/debug/DebugPanel");
    const { unmount } = render(<DebugPanel />);
    const commandCalls = (command: string) => vi.mocked(invoke).mock.calls.filter(([name]) => name === command);

    try {
      await act(async () => { await Promise.resolve(); await Promise.resolve(); await Promise.resolve(); });
      expect(commandCalls("run_diagnostics")).toHaveLength(1);
      expect(commandCalls("get_logs")).toHaveLength(1);
      expect(loadGovernanceProposals).toHaveBeenCalledOnce();

      visibilityState = "hidden";
      await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
      expect(commandCalls("run_diagnostics")).toHaveLength(1);
      expect(commandCalls("get_logs")).toHaveLength(1);

      visibilityState = "visible";
      await act(async () => {
        document.dispatchEvent(new Event("visibilitychange"));
        await Promise.resolve();
      });
      expect(commandCalls("run_diagnostics")).toHaveLength(2);
      expect(commandCalls("get_logs")).toHaveLength(2);
      expect(loadGovernanceProposals).toHaveBeenCalledOnce();
    } finally {
      unmount();
      if (originalVisibilityState) {
        Object.defineProperty(document, "visibilityState", originalVisibilityState);
      } else {
        Reflect.deleteProperty(document, "visibilityState");
      }
      vi.useRealTimers();
    }
  });

  it("suspends debug polling while the window is blurred and refreshes diagnostics without governance on focus", async () => {
    vi.useFakeTimers();
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const loadGovernanceProposals = vi.fn().mockResolvedValue(undefined);
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "run_diagnostics") {
        return {
          status: "healthy",
          provider_available: true,
          memory_available: true,
          config_loaded: true,
          uptime_seconds: 1,
          metrics: null,
          issues: [],
        };
      }
      if (command === "get_logs") return [];
      return {};
    });
    useAppStore.setState({ loadGovernanceProposals });
    const { DebugPanel } = await import("@/components/debug/DebugPanel");
    const { unmount } = render(<DebugPanel />);
    const commandCalls = (command: string) => vi.mocked(invoke).mock.calls.filter(([name]) => name === command);

    try {
      await act(async () => { await Promise.resolve(); await Promise.resolve(); await Promise.resolve(); });
      expect(commandCalls("run_diagnostics")).toHaveLength(1);
      expect(commandCalls("get_logs")).toHaveLength(1);
      expect(loadGovernanceProposals).toHaveBeenCalledOnce();

      window.dispatchEvent(new Event("blur"));
      await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
      expect(commandCalls("run_diagnostics")).toHaveLength(1);
      expect(commandCalls("get_logs")).toHaveLength(1);

      await act(async () => {
        window.dispatchEvent(new Event("focus"));
        await Promise.resolve();
      });
      expect(commandCalls("run_diagnostics")).toHaveLength(2);
      expect(commandCalls("get_logs")).toHaveLength(2);
      expect(loadGovernanceProposals).toHaveBeenCalledOnce();

      await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
      expect(commandCalls("run_diagnostics")).toHaveLength(3);
      expect(commandCalls("get_logs")).toHaveLength(3);
      expect(loadGovernanceProposals).toHaveBeenCalledOnce();
    } finally {
      unmount();
      vi.useRealTimers();
    }
  });

  it("requires native confirmation before clearing chat", async () => {
    const clearChat = vi.fn().mockResolvedValue(true);
    useAppStore.setState({
      clearChat,
      messages: [{ id: "1", role: "user", content: "Keep me", timestamp: new Date().toISOString() }],
    });
    vi.mocked(confirm).mockResolvedValue(false);
    const { ChatPanel } = await import("@/components/chat/ChatPanel");
    render(<ChatPanel />);

    fireEvent.click(screen.getByRole("button", { name: "Clear chat" }));
    await waitFor(() => expect(confirm).toHaveBeenCalledOnce());

    expect(clearChat).not.toHaveBeenCalled();
  });

  it("exposes model menu state and restores focus after Escape", async () => {
    const { ChatPanel } = await import("@/components/chat/ChatPanel");
    render(<ChatPanel />);
    const trigger = screen.getByRole("button", { name: /test-model/i });

    fireEvent.click(trigger);
    expect(trigger).toHaveAttribute("aria-expanded", "true");
    expect(trigger).toHaveAttribute("aria-haspopup", "dialog");
    expect(trigger).toHaveAttribute("aria-controls", "model-selector-dialog");
    expect(screen.getByRole("dialog", { name: /select model/i })).toHaveAttribute("id", "model-selector-dialog");
    expect(screen.getByRole("listbox", { name: "Available models" })).toBeInTheDocument();

    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("listbox", { name: "Available models" })).not.toBeInTheDocument());
    expect(trigger).toHaveFocus();
  });

  it("does not let a stale model-focus timer steal focus after reopening", async () => {
    vi.useFakeTimers();
    useAppStore.setState({
      loadModels: vi.fn().mockResolvedValue(undefined),
      availableModels: ["test-model", "other-model"],
      currentModel: "test-model",
      modelsStatus: "ready",
      modelsError: null,
    });
    const { ChatPanel } = await import("@/components/chat/ChatPanel");
    const { unmount } = render(<ChatPanel />);
    const trigger = screen.getByRole("button", { name: /test-model/i });

    try {
      fireEvent.click(trigger);
      fireEvent.keyDown(window, { key: "Escape" });
      fireEvent.click(trigger);

      await act(async () => {
        await vi.runAllTimersAsync();
      });

      expect(screen.getByRole("dialog", { name: /select model/i })).toBeInTheDocument();
      expect(screen.getByRole("option", { name: "test-model" })).toHaveFocus();
      expect(trigger).not.toHaveFocus();
    } finally {
      unmount();
      vi.useRealTimers();
    }
  });

  it("renders durable ECC review actions and provider limitations without synthetic data", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const reviewEccCycle = vi.fn().mockResolvedValue(undefined);
    const now = new Date().toISOString();
    const cycle = {
      cycle_id: "ecc:run-1",
      run_id: "run-1",
      request_id: "request-1",
      snapshot_fingerprint: "fp-1",
      stage: "corrected" as const,
      score: 82,
      signals: ["context_pressure" as const],
      corrections: [{ type: "tighten_context" as const, target_tokens: 64000 }],
      candidate_reference: "candidate:1",
      audit_reference: "audit:1",
      review_status: "pending" as const,
      observed_at: now,
      corrected_at: now,
      verified_at: null,
      closed_at: null,
      updated_at: now,
      verdict: null,
      verdict_source: null,
      verdict_provenance: null,
    };
    useAppStore.setState({
      runs: {
        "run-1": {
          thread_id: "thread-1",
          request_id: "request-1",
          run_id: "run-1",
          trace_id: "trace-1",
          agent_id: "default-agent",
          snapshot_fingerprint: "fp-1",
          state: "completed",
          sequence: 4,
          messages: [],
          pending_action: null,
          error: null,
          recovery_required: false,
          ack_required: false,
          ecc: cycle,
        },
      },
      eccCycles: { [cycle.cycle_id]: cycle },
      runtimeLifecycleStatus: "ready",
      eccStatus: "ready",
      providerProjectionStatus: "ready",
      providerProjection: {
        providerName: "anthropic",
        model: "claude",
        generation: 2,
        snapshotFingerprint: "fp-1",
        available: true,
        capabilities: {
          tools: true,
          streaming_tool_calls: false,
          model_discovery: true,
          structured_output: false,
          multimodal_input: false,
        },
        limitations: [{ capability: "streaming_tool_calls", state: "unavailable", reason: "durable non-streaming required" }],
      },
      loadRuntimeLifecycle: vi.fn().mockResolvedValue(undefined),
      loadEccCycles: vi.fn().mockResolvedValue(undefined),
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
      reviewEccCycle,
    });
    vi.mocked(confirm).mockResolvedValue(true);

    const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
    render(<RunCenterPanel />);

    expect(screen.getByRole("region", { name: "ECC review" })).toBeInTheDocument();
    expect(screen.getByText("Context pressure")).toBeInTheDocument();
    expect(screen.getByText("Tighten context to 64000 tokens")).toBeInTheDocument();
    expect(screen.getByText("Streaming tool calls")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Approve candidate" }));
    await waitFor(() => expect(reviewEccCycle).toHaveBeenCalledWith("ecc:run-1", "approve"));
  });

  describe("Run Center ECC decisions", () => {
    const originalRunActions = {
      resumeRun: useAppStore.getState().resumeRun,
      acknowledgeRun: useAppStore.getState().acknowledgeRun,
      cancelRun: useAppStore.getState().cancelRun,
    };
    const reviewEccCycle = vi.fn();
    const adjudicateEccCycle = vi.fn();
    const resumeRun = vi.fn();
    const acknowledgeRun = vi.fn();
    const cancelRun = vi.fn();
    const decisions = ["Approve candidate", "Confirm action succeeded"] as const;
    const runActions = [
      { name: "confirmation", button: "Review and decide", action: resumeRun, dialog: true },
      { name: "acknowledgement", button: "Acknowledge receipt", action: acknowledgeRun, dialog: false },
      { name: "cancellation", button: "Cancel run run-decision", action: cancelRun, dialog: true },
    ] as const;

    beforeEach(() => {
      const cycle: EccCycleProjection = {
        cycle_id: "ecc:run-decision",
        run_id: "run-decision",
        request_id: "request-decision",
        snapshot_fingerprint: "fp-decision",
        stage: "corrected",
        score: 82,
        signals: [],
        corrections: [],
        candidate_reference: "candidate:decision",
        audit_reference: null,
        review_status: "pending",
        observed_at: "2026-11-29T00:00:00Z",
        corrected_at: null,
        verified_at: null,
        closed_at: null,
        updated_at: "2026-11-29T00:00:00Z",
        verdict: null,
        verdict_source: null,
        verdict_provenance: null,
      };
      reviewEccCycle.mockReset().mockResolvedValue(undefined);
      adjudicateEccCycle.mockReset().mockResolvedValue(undefined);
      resumeRun.mockReset().mockResolvedValue(undefined);
      acknowledgeRun.mockReset().mockResolvedValue(undefined);
      cancelRun.mockReset().mockResolvedValue(undefined);
      vi.mocked(confirm).mockResolvedValue(true);
      useAppStore.setState({
        runs: {
          "run-decision": {
            thread_id: "thread-decision", request_id: "request-decision", run_id: "run-decision",
            trace_id: "trace-decision", agent_id: "default-agent", snapshot_fingerprint: "fp-decision",
            state: "waiting_confirmation", sequence: 4, messages: [],
            pending_action: { run_id: "graph:decision", action_id: "action-decision", tool_name: "robot_control", reason: "Operator observation" },
            error: null, recovery_required: false, ack_required: true, ecc: cycle,
          },
        },
        eccCycles: { [cycle.cycle_id]: cycle },
        runtimeLifecycleStatus: "ready",
        eccStatus: "ready",
        providerProjectionStatus: "unavailable",
        loadRuntimeLifecycle: vi.fn().mockResolvedValue(undefined),
        loadEccCycles: vi.fn().mockResolvedValue(undefined),
        loadProviderProjection: vi.fn().mockResolvedValue(undefined),
        reviewEccCycle,
        adjudicateEccCycle,
        resumeRun,
        acknowledgeRun,
        cancelRun,
      });
    });

    afterEach(() => {
      act(() => { useAppStore.setState(originalRunActions); });
    });

    it.each(runActions)("serializes run $name before ECC decisions in the same event batch", async ({ button, action, dialog }) => {
      let resolveDialog!: (approved: boolean) => void;
      let rejectAction!: (error: Error) => void;
      action.mockImplementationOnce(() => new Promise<void>((_resolve, reject) => { rejectAction = reject; }));
      if (dialog) vi.mocked(confirm).mockImplementationOnce(() => new Promise<boolean>((resolve) => { resolveDialog = resolve; }));
      const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
      render(<RunCenterPanel />);
      const row = within(screen.getByRole("article", { name: "Run run-decision" }));

      act(() => {
        fireEvent.click(row.getByRole("button", { name: button }));
        for (const decision of decisions) fireEvent.click(row.getByRole("button", { name: decision }));
      });
      expect(confirm).toHaveBeenCalledTimes(dialog ? 1 : 0);
      expect(reviewEccCycle).not.toHaveBeenCalled();
      expect(adjudicateEccCycle).not.toHaveBeenCalled();
      for (const decision of decisions) expect(row.getByRole("button", { name: decision })).toBeDisabled();

      if (dialog) await act(async () => { resolveDialog(true); });
      expect(action).toHaveBeenCalledOnce();
      for (const decision of decisions) expect(row.getByRole("button", { name: decision })).toBeDisabled();
      await act(async () => { rejectAction(new Error("run action rejected")); });
      expect(row.getByRole("alert")).toHaveTextContent("run action rejected");
      for (const decision of decisions) expect(row.getByRole("button", { name: decision })).toBeEnabled();
      expect(action).toHaveBeenCalledOnce();

      fireEvent.click(row.getByRole("button", { name: "Approve candidate" }));
      await waitFor(() => expect(reviewEccCycle).toHaveBeenCalledOnce());
    });

    it.each(decisions)("serializes ECC %s before confirmation and restores controls after cancellation", async (decision) => {
      let resolveDialog!: (approved: boolean) => void;
      vi.mocked(confirm).mockImplementationOnce(() => new Promise<boolean>((resolve) => { resolveDialog = resolve; }));
      const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
      render(<RunCenterPanel />);
      const row = within(screen.getByRole("article", { name: "Run run-decision" }));
      const primary = row.getByRole("button", { name: decision });
      const controls = decisions.map((name) => row.getByRole("button", { name }));

      act(() => {
        fireEvent.click(primary);
        fireEvent.click(row.getByRole("button", { name: "Reject candidate" }));
        fireEvent.click(row.getByRole("button", { name: "Confirm action had no effect" }));
      });
      expect(confirm).toHaveBeenCalledOnce();
      for (const control of controls) {
        expect(control).toBeDisabled();
        expect(control).toHaveAttribute("aria-busy", "true");
      }
      expect(reviewEccCycle).not.toHaveBeenCalled();
      expect(adjudicateEccCycle).not.toHaveBeenCalled();

      await act(async () => { resolveDialog(false); });
      for (const control of controls) expect(control).toBeEnabled();
      expect(reviewEccCycle).not.toHaveBeenCalled();
      expect(adjudicateEccCycle).not.toHaveBeenCalled();

      fireEvent.click(primary);
      const action = decision === "Approve candidate" ? reviewEccCycle : adjudicateEccCycle;
      await waitFor(() => expect(action).toHaveBeenCalledOnce());
      expect(confirm).toHaveBeenCalledTimes(2);
    });

    it.each(decisions)("locks run confirmation, acknowledgement, and cancellation while ECC %s is settling", async (decision) => {
      let resolveDialog!: (approved: boolean) => void;
      vi.mocked(confirm).mockImplementationOnce(() => new Promise<boolean>((resolve) => { resolveDialog = resolve; }));
      const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
      render(<RunCenterPanel />);
      const row = within(screen.getByRole("article", { name: "Run run-decision" }));

      act(() => {
        fireEvent.click(row.getByRole("button", { name: decision }));
        for (const { button } of runActions) fireEvent.click(row.getByRole("button", { name: button }));
      });
      expect(confirm).toHaveBeenCalledOnce();
      expect(row.getByRole("button", { name: "Review and decide" })).toBeDisabled();
      expect(row.getByRole("button", { name: "Acknowledge receipt" })).toBeDisabled();
      expect(row.getByRole("button", { name: "Cancel run run-decision" })).toBeDisabled();
      for (const { action } of runActions) expect(action).not.toHaveBeenCalled();
      expect(reviewEccCycle).not.toHaveBeenCalled();
      expect(adjudicateEccCycle).not.toHaveBeenCalled();

      await act(async () => { resolveDialog(false); });
      expect(row.getByRole("button", { name: "Review and decide" })).toBeEnabled();
      expect(row.getByRole("button", { name: "Acknowledge receipt" })).toBeEnabled();
      expect(row.getByRole("button", { name: "Cancel run run-decision" })).toBeEnabled();
    });

    it.each(decisions)("reports ECC %s dialog failure and permits an explicit retry", async (decision) => {
      vi.mocked(confirm).mockRejectedValueOnce(new Error("confirmation unavailable"));
      const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
      render(<RunCenterPanel />);
      const row = within(screen.getByRole("article", { name: "Run run-decision" }));
      const primary = row.getByRole("button", { name: decision });

      fireEvent.click(primary);
      expect(await row.findByRole("alert")).toHaveTextContent("confirmation unavailable");
      expect(primary).toBeEnabled();
      expect(reviewEccCycle).not.toHaveBeenCalled();
      expect(adjudicateEccCycle).not.toHaveBeenCalled();

      fireEvent.click(primary);
      const action = decision === "Approve candidate" ? reviewEccCycle : adjudicateEccCycle;
      await waitFor(() => expect(action).toHaveBeenCalledOnce());
      expect(row.queryByRole("alert")).not.toBeInTheDocument();
    });

    it.each(decisions)("holds ECC %s through backend settlement and releases a failed decision without automatic retry", async (decision) => {
      let rejectAction!: (error: Error) => void;
      const action = decision === "Approve candidate" ? reviewEccCycle : adjudicateEccCycle;
      action.mockImplementationOnce(() => new Promise<void>((_resolve, reject) => { rejectAction = reject; }));
      const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
      render(<RunCenterPanel />);
      const row = within(screen.getByRole("article", { name: "Run run-decision" }));
      const primary = row.getByRole("button", { name: decision });

      fireEvent.click(primary);
      await waitFor(() => expect(action).toHaveBeenCalledOnce());
      for (const name of decisions) expect(row.getByRole("button", { name })).toBeDisabled();
      for (const { button } of runActions) expect(row.getByRole("button", { name: button })).toBeDisabled();
      fireEvent.click(row.getByRole("button", { name: "Reject candidate" }));
      fireEvent.click(row.getByRole("button", { name: "Confirm action had no effect" }));
      expect(confirm).toHaveBeenCalledOnce();
      if (decision === "Approve candidate") {
        expect(action).toHaveBeenCalledWith("ecc:run-decision", "approve");
        expect(adjudicateEccCycle).not.toHaveBeenCalled();
      } else {
        expect(action).toHaveBeenCalledWith("ecc:run-decision", {
          run_id: "graph:decision", action_id: "action-decision", tool_name: "robot_control", reason: "Operator observation",
        }, true);
        expect(reviewEccCycle).not.toHaveBeenCalled();
      }

      await act(async () => { rejectAction(new Error("decision rejected")); });
      expect(row.getByRole("alert")).toHaveTextContent("decision rejected");
      for (const name of decisions) expect(row.getByRole("button", { name })).toBeEnabled();
      expect(action).toHaveBeenCalledOnce();

      fireEvent.click(primary);
      await waitFor(() => expect(action).toHaveBeenCalledTimes(2));
      expect(confirm).toHaveBeenCalledTimes(2);
      expect(row.queryByRole("alert")).not.toBeInTheDocument();
    });
  });

  it("keeps ACK-pending runs terminal and surfaces failed run controls", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    useAppStore.setState({
      runs: {
        "run-ack": {
          thread_id: "thread-1",
          request_id: "request-ack",
          run_id: "run-ack",
          trace_id: "trace-ack",
          agent_id: "default-agent",
          snapshot_fingerprint: "fp-ack",
          state: "completed_pending_ack",
          sequence: 7,
          messages: [{ role: "assistant", content: "done" }],
          pending_action: null,
          error: null,
          recovery_required: false,
          ack_required: true,
          ecc: null,
        },
      },
      runtimeLifecycleStatus: "ready",
      providerProjectionStatus: "unavailable",
      loadRuntimeLifecycle: vi.fn().mockResolvedValue(undefined),
      loadEccCycles: vi.fn().mockResolvedValue(undefined),
      loadEccCycle: vi.fn().mockResolvedValue(undefined),
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
    });
    vi.mocked(invoke).mockRejectedValue(new Error("acknowledge unavailable"));

    const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
    render(<RunCenterPanel />);

    expect(screen.queryByRole("button", { name: /cancel run/i })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Acknowledge receipt" }));

    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("Run action failed"));
    expect(screen.getByRole("alert")).toHaveTextContent("acknowledge unavailable");
  });

  it("removes the ACK card only after the backend acknowledges the durable receipt", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    useAppStore.setState({
      runs: {
        "run-ack": {
          thread_id: "thread-ack",
          request_id: "request-ack",
          run_id: "run-ack",
          trace_id: "trace-ack",
          agent_id: "default-agent",
          snapshot_fingerprint: "fp-ack",
          state: "completed_pending_ack",
          sequence: 7,
          messages: [],
          pending_action: null,
          error: null,
          recovery_required: false,
          ack_required: true,
          ecc: null,
        },
      },
      runtimeLifecycleStatus: "ready",
      providerProjectionStatus: "unavailable",
      loadRuntimeLifecycle: vi.fn().mockResolvedValue(undefined),
      loadEccCycles: vi.fn().mockResolvedValue(undefined),
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
    });
    vi.mocked(invoke).mockResolvedValue(undefined);

    const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
    render(<RunCenterPanel />);

    fireEvent.click(await screen.findByRole("button", { name: "Acknowledge receipt" }));

    await waitFor(() => expect(screen.queryByRole("article", { name: "Run run-ack" })).not.toBeInTheDocument());
  });

  it("derives Run Center counters with preserved terminal and ordering semantics", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const run = (
      runId: string,
      state: "running" | "waiting_confirmation" | "recovery_required" | "completed_pending_ack" | "failed",
      sequence: number,
      recoveryRequired = false,
    ) => ({
      thread_id: `thread-${runId}`,
      request_id: `request-${runId}`,
      run_id: runId,
      trace_id: `trace-${runId}`,
      agent_id: "default-agent",
      snapshot_fingerprint: `fp-${runId}`,
      state,
      sequence,
      messages: [],
      pending_action: null,
      error: null,
      recovery_required: recoveryRequired,
      ack_required: false,
      ecc: null,
    });
    useAppStore.setState({
      runs: {
        "run-terminal": run("run-terminal", "completed_pending_ack", 1),
        "run-running": run("run-running", "running", 8),
        "run-confirmation": run("run-confirmation", "waiting_confirmation", 7),
        "run-recovery": run("run-recovery", "recovery_required", 6, true),
        "run-failed-recovery": run("run-failed-recovery", "failed", 5, true),
      },
      eccCycles: {},
      runtimeLifecycleStatus: "ready",
      eccStatus: "ready",
      providerProjectionStatus: "unavailable",
      loadRuntimeLifecycle: vi.fn().mockResolvedValue(undefined),
      loadEccCycles: vi.fn().mockResolvedValue(undefined),
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
    });

    const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
    render(<RunCenterPanel />);

    expect(await screen.findByText("3 active")).toBeInTheDocument();
    expect(screen.getByText("1 confirmations")).toBeInTheDocument();
    expect(screen.getByText("2 recovery")).toBeInTheDocument();
    expect(screen.getAllByRole("article").map((row) => row.getAttribute("aria-label"))).toEqual([
      "Run run-running",
      "Run run-confirmation",
      "Run run-recovery",
      "Run run-failed-recovery",
      "Run run-terminal",
    ]);
  });

  it("counts all pending ECC cycles while keeping reviewed cycles out of the Run Center badge", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const cycle = (
      cycleId: string,
      reviewStatus: "pending" | "approved" | "rejected" | "not_required",
    ) => ({
      cycle_id: cycleId,
      run_id: "run-ecc",
      request_id: `request-${cycleId}`,
      snapshot_fingerprint: `fp-${cycleId}`,
      stage: "corrected" as const,
      score: 80,
      signals: [],
      corrections: [],
      candidate_reference: null,
      audit_reference: null,
      review_status: reviewStatus,
      observed_at: "now",
      corrected_at: null,
      verified_at: null,
      closed_at: null,
      updated_at: "now",
      verdict: null,
      verdict_source: null,
      verdict_provenance: null,
    });
    useAppStore.setState({
      runs: {},
      eccCycles: {
        "ecc-pending-1": cycle("ecc-pending-1", "pending"),
        "ecc-approved": cycle("ecc-approved", "approved"),
        "ecc-rejected": cycle("ecc-rejected", "rejected"),
        "ecc-not-required": cycle("ecc-not-required", "not_required"),
        "ecc-pending-2": cycle("ecc-pending-2", "pending"),
      },
      runtimeLifecycleStatus: "ready",
      eccStatus: "ready",
      providerProjectionStatus: "unavailable",
      loadRuntimeLifecycle: vi.fn().mockResolvedValue(undefined),
      loadEccCycles: vi.fn().mockResolvedValue(undefined),
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
    });

    const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
    render(<RunCenterPanel />);

    expect(await screen.findByText("2 ECC reviews")).toBeInTheDocument();
  });

  it("keeps a cancelling run cancellable and a terminal run uncancellable", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const run = (
      runId: string,
      state: "cancelling" | "completed_pending_ack",
      sequence: number,
    ) => ({
      thread_id: `thread-${runId}`,
      request_id: `request-${runId}`,
      run_id: runId,
      trace_id: `trace-${runId}`,
      agent_id: "default-agent",
      snapshot_fingerprint: `fp-${runId}`,
      state,
      sequence,
      messages: [],
      pending_action: null,
      error: null,
      recovery_required: false,
      ack_required: state === "completed_pending_ack",
      ecc: null,
    });
    useAppStore.setState({
      runs: {
        "run-cancelling": run("run-cancelling", "cancelling", 2),
        "run-terminal": run("run-terminal", "completed_pending_ack", 1),
      },
      runtimeLifecycleStatus: "ready",
      providerProjectionStatus: "unavailable",
      loadRuntimeLifecycle: vi.fn().mockResolvedValue(undefined),
      loadEccCycles: vi.fn().mockResolvedValue(undefined),
      loadProviderProjection: vi.fn().mockResolvedValue(undefined),
    });

    const { RunCenterPanel } = await import("@/components/run-center/RunCenterPanel");
    render(<RunCenterPanel />);

    // `cancelling` is in-flight progress, not a durable stop: it stays active
    // and keeps the cancel affordance. Treating it as terminal would hide the
    // control on a run whose agent task is still executing.
    expect(await screen.findByText("1 active")).toBeInTheDocument();
    expect(
      within(await screen.findByRole("article", { name: "Run run-cancelling" }))
        .getByRole("button", { name: /cancel run/i }),
    ).toBeInTheDocument();
    expect(
      within(screen.getByRole("article", { name: "Run run-terminal" }))
        .queryByRole("button", { name: /cancel run/i }),
    ).not.toBeInTheDocument();
  });

  it("lists only non-terminal runs as durable activity", async () => {
    useAppStore.setState({
      loadTasks: vi.fn().mockResolvedValue(undefined),
      loadSystemHealth: vi.fn().mockResolvedValue(undefined),
      loadRuntimeLifecycle: vi.fn().mockResolvedValue(undefined),
      systemHealth: null,
      systemHealthStatus: "unavailable",
      tasks: [],
      tasksStatus: "ready",
      tasksError: null,
      runs: {
        "run-cancelling": {
          thread_id: "thread-cancelling",
          request_id: "request-cancelling",
          run_id: "run-cancelling",
          trace_id: "trace-cancelling",
          agent_id: "default-agent",
          snapshot_fingerprint: "fp-cancelling",
          state: "cancelling",
          sequence: 2,
          messages: [],
          pending_action: null,
          error: null,
          recovery_required: false,
          ack_required: false,
          ecc: null,
        },
        "run-terminal": {
          thread_id: "thread-terminal",
          request_id: "request-terminal",
          run_id: "run-terminal",
          trace_id: "trace-terminal",
          agent_id: "default-agent",
          snapshot_fingerprint: "fp-terminal",
          state: "completed_pending_ack",
          sequence: 1,
          messages: [],
          pending_action: null,
          error: null,
          recovery_required: false,
          ack_required: true,
          ecc: null,
        },
      },
      runtimeLifecycleStatus: "ready",
      runtimeLifecycleError: null,
    });

    const { ProcessPanel } = await import("@/components/process/ProcessPanel");
    render(<ProcessPanel />);

    expect(await screen.findByText("Durable activity (1 active)")).toBeInTheDocument();
    expect(screen.getByText("run-cancelling")).toBeInTheDocument();
    expect(screen.queryByText("run-terminal")).not.toBeInTheDocument();
  });

  it("renders an unmeasured task duration as unavailable rather than zero", async () => {
    useAppStore.setState({
      loadTasks: vi.fn().mockResolvedValue(undefined),
      loadSystemHealth: vi.fn().mockResolvedValue(undefined),
      loadRuntimeLifecycle: vi.fn().mockResolvedValue(undefined),
      systemHealth: null,
      systemHealthStatus: "unavailable",
      runs: {},
      runtimeLifecycleStatus: "ready",
      tasksStatus: "ready",
      tasksError: null,
      tasks: [
        {
          id: "task-measured",
          taskType: "agent_step",
          status: "running",
          durationMs: 5,
          description: "measured step",
        },
        {
          id: "task-unmeasured",
          taskType: "agent_step",
          status: "running",
          // `process_projection.duration_ms` is `Option<u64>`: a projection
          // without a measurement serializes to null.
          durationMs: null,
          description: "unmeasured step",
        },
      ],
    });

    const { ProcessPanel } = await import("@/components/process/ProcessPanel");
    render(<ProcessPanel />);

    const taskTable = await screen.findByRole("region", { name: "Task table" });
    expect(taskTable).toHaveTextContent("5ms");
    expect(taskTable).toHaveTextContent("Unavailable");
    // No path may leak a literal or stringified zero/null duration.
    expect(taskTable).not.toHaveTextContent("0ms");
    expect(taskTable).not.toHaveTextContent("nullms");
    expect(taskTable).not.toHaveTextContent("NaN");
  });

  it("shows provider availability without claiming a connection and retains log identity", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    useAppStore.setState({ loadGovernanceProposals: vi.fn().mockResolvedValue(undefined), governanceStatus: "ready", governanceProposals: [] });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "run_diagnostics") return {
        status: "healthy", provider_available: true, memory_available: true,
        uptime_seconds: 1, metrics: null, issues: [],
      };
      if (command === "get_logs") return [{
        timestamp: "2026-11-18T00:00:00Z", level: "warn", message: "inspect original run",
        run_id: "run-original", trace_id: "trace-original",
      }];
      return {};
    });
    const { DebugPanel } = await import("@/components/debug/DebugPanel");
    render(<DebugPanel />);
    await screen.findByText("healthy");
    const provider = screen.getByText("Provider").closest(".glass-panel");
    expect(provider).toHaveTextContent("Available");
    expect(provider).not.toHaveTextContent("Connected");
    expect(provider).toHaveTextContent("Availability does not prove a request succeeded");
    expect(screen.getByText(/run_id: run-original/)).toBeInTheDocument();
    expect(screen.getByText(/trace_id: trace-original/)).toBeInTheDocument();
  });

  it("shows unchecked provider state without labeling it available or unavailable", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    useAppStore.setState({ loadGovernanceProposals: vi.fn().mockResolvedValue(undefined), governanceStatus: "ready", governanceProposals: [] });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "run_diagnostics") return { status: "healthy", provider_available: null, memory_available: true, uptime_seconds: 1, metrics: null, issues: [] };
      if (command === "get_logs") return [];
      return {};
    });
    const { DebugPanel } = await import("@/components/debug/DebugPanel");
    render(<DebugPanel />);
    const label = await screen.findByText("Provider");
    const card = label.closest(".glass-panel") as HTMLElement;
    expect(card).toHaveTextContent("Not checked");
    expect(card).not.toHaveTextContent("Available");
    expect(card).not.toHaveTextContent("Unavailable");
    expect(vi.mocked(invoke)).toHaveBeenCalledWith("run_diagnostics");
  });

  it("reports malformed diagnostic and log responses without crashing or showing healthy", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    useAppStore.setState({ loadGovernanceProposals: vi.fn().mockResolvedValue(undefined), governanceStatus: "ready", governanceProposals: [] });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "run_diagnostics") return { status: "healthy", issues: null };
      if (command === "get_logs") return [{ timestamp: "invalid", level: "warn", message: {} }];
      return {};
    });
    const { DebugPanel } = await import("@/components/debug/DebugPanel");
    render(<DebugPanel />);
    await screen.findByText("Diagnostics did not match the desktop contract. Retry the panel.");
    expect(screen.getByText("Logs did not match the desktop contract. Retry the panel.")).toBeInTheDocument();
    expect(screen.queryByText("healthy")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Refresh diagnostics" })).toBeEnabled();
  });
});
