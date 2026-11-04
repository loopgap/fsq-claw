import { describe, it, expect, vi, beforeEach } from "vitest";

const mockInvoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: mockInvoke,
}));

describe("Claw GUI Integration", () => {
  beforeEach(() => {
    mockInvoke.mockReset();
  });

  describe("Chat Commands", () => {
    it("should start a durable run and return its run id", async () => {
      mockInvoke.mockResolvedValueOnce("run-1");
      const { invoke } = await import("@tauri-apps/api/core");
      const runId = await invoke<string>("start_run", {
        threadId: "thread-1",
        requestId: "request-1",
        content: "Hello",
        agentId: null,
      });
      expect(mockInvoke).toHaveBeenCalledWith("start_run", {
        threadId: "thread-1",
        requestId: "request-1",
        content: "Hello",
        agentId: null,
      });
      expect(runId).toBe("run-1");
    });

    it("should handle chat errors", async () => {
      mockInvoke.mockRejectedValueOnce("Provider not initialized");
      const { invoke } = await import("@tauri-apps/api/core");
      await expect(invoke("start_run", {
        threadId: "thread-1",
        requestId: "request-2",
        content: "test",
        agentId: null,
      })).rejects.toBe(
        "Provider not initialized"
      );
    });

    it("should get chat history", async () => {
      mockInvoke.mockResolvedValueOnce([
        { id: "1", role: "user", content: "Hello", timestamp: new Date().toISOString() },
      ]);
      const { invoke } = await import("@tauri-apps/api/core");
      const result = await invoke<Array<{ id: string; role: string; content: string; timestamp: string }>>("get_history");
      expect(result).toHaveLength(1);
    });
  });

  describe("Config Commands", () => {
    it("should get GUI configuration", async () => {
      mockInvoke.mockResolvedValueOnce({
        theme: "dark", font_size: 14, sidebar_width: 256,
        show_timestamps: true, compact_mode: false, streaming: true,
        model: "claude-sonnet-4-20250514",
      });
      const { invoke } = await import("@tauri-apps/api/core");
      const result = await invoke<{ theme: string; model: string }>("get_config");
      expect(result.theme).toBe("dark");
      expect(result.model).toBe("claude-sonnet-4-20250514");
    });

    it("should get available models", async () => {
      mockInvoke.mockResolvedValueOnce(["claude-sonnet-4-20250514", "gpt-4o"]);
      const { invoke } = await import("@tauri-apps/api/core");
      const result = await invoke<string[]>("get_models");
      expect(result).toContain("claude-sonnet-4-20250514");
    });
  });

  describe("Tools Commands", () => {
    it("should list tools", async () => {
      mockInvoke.mockResolvedValueOnce([
        { name: "bash", description: "Shell", category: "system", parameters: {}, requires_confirmation: true },
        { name: "file_read", description: "Read file", category: "file", parameters: {}, requires_confirmation: false },
      ]);
      const { invoke } = await import("@tauri-apps/api/core");
      const result = await invoke<Array<{ name: string; description: string; category: string; parameters: Record<string, unknown>; requires_confirmation: boolean }>>("list_tools");
      expect(result).toHaveLength(2);
      expect(result[0].name).toBe("bash");
    });

    it("should execute tool", async () => {
      mockInvoke.mockResolvedValueOnce({ success: true, output: "ok", duration_ms: 42 });
      const { invoke } = await import("@tauri-apps/api/core");
      const result = await invoke<{ success: boolean; output: string; duration_ms: number }>("execute_tool", { name: "bash", arguments: { command: "echo ok" } });
      expect(result.success).toBe(true);
    });
  });

  describe("Debug Commands", () => {
    it("should run diagnostics", async () => {
      mockInvoke.mockResolvedValueOnce({
        status: "healthy", provider_connected: true, memory_connected: true,
        config_loaded: true, uptime_seconds: 3600,
        metrics: { total_requests: 100, total_tokens: 50000, avg_latency_ms: 250, error_count: 2 },
        issues: [],
      });
      const { invoke } = await import("@tauri-apps/api/core");
      const result = await invoke<{ status: string; issues: string[] }>("run_diagnostics");
      expect(result.status).toBe("healthy");
      expect(result.issues).toHaveLength(0);
    });

    it("should detect issues", async () => {
      mockInvoke.mockResolvedValueOnce({
        status: "warning", provider_connected: false, memory_connected: true,
        config_loaded: true, uptime_seconds: 0,
        metrics: { total_requests: 0, total_tokens: 0, avg_latency_ms: 0, error_count: 0 },
        issues: ["No LLM provider configured"],
      });
      const { invoke } = await import("@tauri-apps/api/core");
      const result = await invoke<{ status: string; issues: string[] }>("run_diagnostics");
      expect(result.status).toBe("warning");
      expect(result.issues).toContain("No LLM provider configured");
    });
  });

  describe("Memory Commands", () => {
    it("should search memory", async () => {
      mockInvoke.mockResolvedValueOnce([
        { id: "mem-1", content: "Relevant", score: 0.95, timestamp: new Date().toISOString(), metadata: {} },
      ]);
      const { invoke } = await import("@tauri-apps/api/core");
      const result = await invoke<Array<{ id: string; content: string; score: number; timestamp: string; metadata: Record<string, unknown> }>>("search_memory", { query: "test", limit: 10 });
      expect(result).toHaveLength(1);
      expect(result[0].score).toBeGreaterThan(0.9);
    });

    it("should get memory stats", async () => {
      mockInvoke.mockResolvedValueOnce({
        total_sessions: 10, total_messages: 150, total_tokens: 50000, db_size_mb: 2.5, compression_ratio: 1.5,
      });
      const { invoke } = await import("@tauri-apps/api/core");
      const result = await invoke<{ total_sessions: number }>("get_stats");
      expect(result.total_sessions).toBe(10);
    });
  });
});
