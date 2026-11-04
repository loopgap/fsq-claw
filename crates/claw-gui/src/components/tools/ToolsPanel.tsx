import { useEffect, useState } from "react";
import { isTauriRuntimeAvailable, useAppStore } from "@/store/appStore";
import { invoke } from "@tauri-apps/api/core";
import {
  Wrench,
  Play,
  Terminal,
  FileText,
  Globe,
  Search,
  ChevronRight,
  Clock,
  CheckCircle2,
  XCircle,
} from "lucide-react";
import { useI18n } from "@/i18n";

const categoryIcons: Record<string, typeof Wrench> = {
  system: Terminal,
  file: FileText,
  network: Globe,
  search: Search,
  general: Wrench,
};

interface ExecutionResult {
  state: "Succeeded" | "Failed" | "TimedOut" | "Denied";
  output: string;
  output_summary: string;
  error?: string;
  metrics: { duration_ms: number | null };
}

export function ToolsPanel() {
  const tools = useAppStore((state) => state.tools);
  const toolsStatus = useAppStore((state) => state.toolsStatus);
  const toolsError = useAppStore((state) => state.toolsError);
  const loadTools = useAppStore((state) => state.loadTools);
  const selectedTool = useAppStore((state) => state.selectedTool);
  const { t } = useI18n();
  const [testResult, setTestResult] = useState<any>(null);
  const [isRunning, setIsRunning] = useState(false);
  const [testArgs, setTestArgs] = useState("{}");

  useEffect(() => {
    loadTools();
  }, [loadTools]);

  const runTool = async (name: string) => {
    if (!isTauriRuntimeAvailable()) {
      // Browser preview never executes the tool, so no duration was measured.
      setTestResult({ success: false, output: t("panel.executionUnavailable"), duration_ms: null });
      return;
    }
    setIsRunning(true);
    setTestResult(null);
    try {
      const args = JSON.parse(testArgs);
      const result = await invoke<ExecutionResult>("execute_tool", {
        name,
        arguments: args,
      });
      setTestResult({
        success: result.state === "Succeeded",
        output: result.output || result.error || result.output_summary,
        duration_ms: result.metrics.duration_ms,
      });
    } catch (e) {
      // A rejected dispatch produced no measurement. Reporting `0ms` would
      // assert a timing that never happened.
      setTestResult({ success: false, output: String(e), duration_ms: null });
    } finally {
      setIsRunning(false);
    }
  };

  const selectedToolInfo = tools.find((t) => t.name === selectedTool);

  return (
    <section
      aria-label={t("panel.toolWorkspace")}
      aria-busy={isRunning}
      className="flex h-full min-w-0 flex-col overflow-hidden lg:flex-row"
    >
      {/* Tools List */}
      <nav
        aria-label={t("panel.toolRegistry")}
        className="max-h-[42%] w-full shrink-0 overflow-y-auto border-b border-border-primary lg:max-h-none lg:w-80 lg:border-b-0 lg:border-r"
      >
        <div className="border-b border-border-primary p-4">
          <h1 className="flex items-center gap-2 text-lg font-semibold">
            <Wrench className="w-5 h-5 text-claw-400" />
            {t("panel.toolRegistry")}
          </h1>
          <p className="mt-1 text-sm text-text-muted">
            {toolsStatus === "loading"
              ? t("common.loading")
              : toolsStatus === "unavailable" || toolsStatus === "error"
                ? t("panel.toolUnavailable")
                : t("panel.toolCount", { count: tools.length })}
          </p>
        </div>
        <div className="space-y-1 p-2">
          {toolsStatus === "loading" && tools.length === 0 ? (
            <p className="px-3 py-6 text-center text-sm text-text-muted" role="status">
              {t("common.loading")}
            </p>
          ) : toolsStatus === "unavailable" || toolsStatus === "error" ? (
            <div className="m-2 rounded-xl border border-warning-500/30 bg-warning-500/10 p-4 text-sm text-text-secondary" role={toolsStatus === "error" ? "alert" : "status"}>
              <p className="font-medium text-warning-500">{t("panel.toolUnavailable")}</p>
              <p className="mt-1">{t("panel.openDesktopTools")}</p>
              {toolsError && <p className="mt-2 break-words text-xs text-text-muted">{toolsError}</p>}
              {toolsStatus === "error" && (
                <button
                  type="button"
                  onClick={() => void loadTools().catch(() => undefined)}
                  className="motion-press mt-3 min-h-11 rounded-lg border border-warning-500/40 px-3 text-xs font-medium text-warning-500 hover:bg-warning-500/10 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400"
                >
                  {t("common.retry")}
                </button>
              )}
            </div>
          ) : tools.length === 0 ? (
            <p className="px-3 py-6 text-center text-sm text-text-muted">{t("panel.noTools")}</p>
          ) : tools.map((tool) => {
            const Icon = categoryIcons[tool.category] || Wrench;
            return (
              <button
                type="button"
                key={tool.name}
                onClick={() => useAppStore.setState({ selectedTool: tool.name })}
                aria-pressed={selectedTool === tool.name}
                className={`flex min-h-11 w-full min-w-0 items-center gap-3 rounded-lg px-3 py-2.5 transition-colors ${
                  selectedTool === tool.name
                    ? "bg-claw-600/15 text-claw-700 glow-border dark:text-claw-300"
                    : "hover:bg-surface-hover"
                }`}
              >
                <div className="shrink-0 rounded-lg bg-surface-tertiary p-2 text-text-secondary">
                  <Icon className="w-4 h-4" />
                </div>
                <div className="min-w-0 flex-1 text-left">
                  <div className="text-sm font-medium">{tool.name}</div>
                  <div className="text-xs text-text-muted truncate">{tool.description}</div>
                </div>
                {tool.requiresConfirmation && (
                  <span className="shrink-0 rounded bg-amber-500/10 px-2 py-0.5 text-xs text-amber-700 dark:text-amber-300">
                    {t("panel.confirm")}
                  </span>
                )}
                <ChevronRight className="h-4 w-4 shrink-0 text-text-muted" />
              </button>
            );
          })}
        </div>
      </nav>

      {/* Tool Detail & Test */}
      <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
        {selectedToolInfo ? (
          <>
            <div className="border-b border-border-primary p-4 sm:p-6">
              <div className="mb-4 flex items-start gap-3">
                <div className="shrink-0 rounded-xl bg-surface-tertiary p-3 text-text-secondary">
                  {(() => {
                    const Icon = categoryIcons[selectedToolInfo.category] || Wrench;
                    return <Icon className="w-6 h-6" />;
                  })()}
                </div>
                <div className="min-w-0">
                  <h2 className="break-words text-xl font-semibold">{selectedToolInfo.name}</h2>
                  <p className="mt-1 text-sm text-text-secondary">{selectedToolInfo.description}</p>
                </div>
              </div>
              <div className="flex flex-wrap gap-2">
                <span className="rounded bg-surface-tertiary px-2 py-1 text-xs">
                  {selectedToolInfo.category}
                </span>
                {selectedToolInfo.requiresConfirmation && (
                  <span className="rounded bg-amber-500/10 px-2 py-1 text-xs text-amber-700 dark:text-amber-300">
                    {t("panel.requiresConfirmation")}
                  </span>
                )}
              </div>
            </div>

            {/* Test Area */}
            <div
              role="region"
              aria-label={t("panel.executeTool")}
              className="flex-1 space-y-4 overflow-y-auto p-4 sm:p-6"
              aria-busy={isRunning}
            >
              <div>
                <label
                  htmlFor="tool-arguments"
                  className="mb-2 block text-sm font-medium text-text-secondary"
                >
                  {t("panel.arguments")}
                </label>
                <textarea
                  id="tool-arguments"
                  value={testArgs}
                  onChange={(e) => setTestArgs(e.target.value)}
                  spellCheck={false}
                  className="h-32 w-full rounded-xl border border-border-primary bg-surface-tertiary px-4 py-3 font-mono text-sm"
                  placeholder='{"key": "value"}'
                />
              </div>
              <button
                type="button"
                onClick={() => runTool(selectedToolInfo.name)}
                disabled={isRunning}
                className="flex min-h-11 items-center gap-2 rounded-lg bg-claw-600 px-4 py-2 text-white transition-colors hover:bg-claw-500 disabled:cursor-not-allowed disabled:opacity-50"
              >
                <Play className="w-4 h-4" />
                {isRunning ? t("panel.running") : t("panel.executeTool")}
              </button>
              {testResult && (
                <div
                  role={testResult.success ? "status" : "alert"}
                  className={`p-4 rounded-xl border ${
                    testResult.success
                      ? "border-green-500/20 bg-green-500/5"
                      : "border-red-500/20 bg-red-500/5"
                  }`}
                >
                  <div className="flex items-center gap-2 mb-2">
                    {testResult.success ? (
                      <CheckCircle2 className="h-4 w-4 text-green-700 dark:text-green-300" />
                    ) : (
                      <XCircle className="h-4 w-4 text-red-700 dark:text-red-300" />
                    )}
                    <span className="text-sm font-medium">
                      {testResult.success ? t("panel.success") : t("panel.failed")}
                    </span>
                    <span className="text-xs text-text-muted flex items-center gap-1">
                      <Clock className="w-3 h-3" />
                      {testResult.duration_ms == null
                        ? t("common.unavailable")
                        : t("panel.milliseconds", { value: testResult.duration_ms })}
                    </span>
                  </div>
                  <pre className="overflow-x-auto rounded-lg bg-surface-primary p-3 font-mono text-sm">
                    {testResult.output}
                  </pre>
                </div>
              )}
            </div>
          </>
        ) : (
          <div className="flex flex-1 items-center justify-center p-6 text-text-muted">
            <div className="text-center">
              <Wrench className="w-12 h-12 mx-auto mb-4 opacity-20" />
              <p>{toolsStatus === "unavailable" || toolsStatus === "error" ? t("panel.toolDetailsUnavailable") : t("panel.selectTool")}</p>
            </div>
          </div>
        )}
      </div>
    </section>
  );
}
