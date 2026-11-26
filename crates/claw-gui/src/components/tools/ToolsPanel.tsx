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
} from "lucide-react";
import { useI18n } from "@/i18n";
import { StateNotice } from "@/components/ui/StateNotice";
import { RuntimeUnavailableState } from "@/components/ui/RuntimeUnavailableState";

const categoryIcons: Record<string, typeof Wrench> = {
  system: Terminal,
  file: FileText,
  network: Globe,
  search: Search,
  general: Wrench,
};

interface ExecutionResult {
  runtime_run_id?: string;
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
  const [testResult, setTestResult] = useState<{
    success: boolean;
    output: string;
    duration_ms: number | null;
    runtime_run_id?: string;
  } | null>(null);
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
      const displayed = {
        success: result.state === "Succeeded",
        output: result.output || result.error || result.output_summary,
        duration_ms: result.metrics.duration_ms,
        runtime_run_id: result.runtime_run_id,
      };
      setTestResult(displayed);
      if (result.state === "Succeeded" && result.runtime_run_id) {
        try {
          await invoke("acknowledge_run", { runId: result.runtime_run_id });
        } catch (error) {
          setTestResult({
            ...displayed,
            output: `${displayed.output}\nRun ${result.runtime_run_id}: ${String(error)}`,
          });
        }
      }
    } catch (e) {
      // A rejected dispatch produced no measurement. Reporting `0ms` would
      // assert a timing that never happened.
      setTestResult({ success: false, output: String(e), duration_ms: null });
    } finally {
      setIsRunning(false);
    }
  };

  const selectedToolInfo = tools.find((t) => t.name === selectedTool);
  const toolsUnavailable = toolsStatus === "unavailable" || toolsStatus === "error";

  if (toolsUnavailable && tools.length === 0) {
    return (
      <section aria-label={t("panel.toolWorkspace")} className="flex h-full min-w-0 flex-col overflow-hidden">
        <header className="page-head">
          <div className="min-w-0">
            <p className="page-eyebrow">{t("nav.operations")}</p>
            <h1 className="ui-title mt-0.5">{t("panel.toolRegistry")}</h1>
          </div>
        </header>
        <RuntimeUnavailableState
          tone={toolsStatus === "error" ? "danger" : "warning"}
          code={toolsStatus === "error" ? "Error" : "Unavailable"}
          heading={t("panel.toolUnavailable")}
          description={t("panel.openDesktopTools")}
          meta={toolsError ?? undefined}
          action={toolsStatus === "error" ? (
            <button
              type="button"
              onClick={() => void loadTools().catch(() => undefined)}
              className="ui-btn ui-btn-danger min-h-11 px-3 text-xs"
            >
              {t("common.retry")}
            </button>
          ) : undefined}
        />
      </section>
    );
  }

  return (
    <section
      aria-label={t("panel.toolWorkspace")}
      aria-busy={isRunning}
      className="flex h-full min-w-0 flex-col overflow-hidden lg:flex-row"
    >
      {/* Tools List */}
      <nav
        aria-label={t("panel.toolRegistry")}
        className="max-h-[42%] w-full shrink-0 overflow-y-auto border-b border-border-primary bg-surface-sidebar lg:max-h-none lg:w-80 lg:border-b-0 lg:border-r"
      >
        <div className="border-b border-border-primary px-3 py-3">
          <p className="page-eyebrow">{t("nav.operations")}</p>
          <h1 className="mt-1 text-xl font-semibold tracking-[-0.02em] text-text-primary">{t("panel.toolRegistry")}</h1>
          <p className="ui-label mt-1">
            {toolsStatus === "loading"
              ? t("common.loading")
              : toolsUnavailable
                ? t("panel.toolUnavailable")
                : t("panel.toolCount", { count: tools.length })}
          </p>
        </div>
        <div className="p-2">
          {toolsStatus === "loading" && tools.length === 0 ? (
            <div role="status" className="ui-empty">
              <span aria-hidden="true" className="ui-skeleton block h-2 w-24" />
              <span className="text-sm">{t("common.loading")}</span>
            </div>
          ) : toolsUnavailable ? (
            <div className="m-2">
              <StateNotice
                tone={toolsStatus === "error" ? "danger" : "warning"}
                code={toolsStatus === "error" ? "Error" : "Unavailable"}
                title={t("panel.toolUnavailable")}
                description={t("panel.openDesktopTools")}
                meta={toolsError ?? undefined}
                action={toolsStatus === "error" ? (
                  <button
                    type="button"
                    onClick={() => void loadTools().catch(() => undefined)}
                    className="ui-btn ui-btn-danger min-h-11 px-3 text-xs"
                  >
                    {t("common.retry")}
                  </button>
                ) : undefined}
              />
            </div>
          ) : tools.length === 0 ? (
            <div className="ui-empty">
              <p className="text-sm">{t("panel.noTools")}</p>
            </div>
          ) : tools.map((tool) => {
            const Icon = categoryIcons[tool.category] || Wrench;
            const selected = selectedTool === tool.name;
            return (
              <button
                type="button"
                key={tool.name}
                onClick={() => useAppStore.setState({ selectedTool: tool.name })}
                aria-pressed={selected}
                className={`relative mb-1 flex min-h-11 w-full min-w-0 items-center gap-2.5 rounded-lg border px-3 py-2 text-left motion-press focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-claw-500 ${
                  selected
                    ? "border-border-secondary bg-surface-tertiary"
                    : "border-transparent hover:border-border-subtle hover:bg-surface-hover"
                }`}
              >
                {selected && (
                  <span
                    aria-hidden="true"
                    className="gate-ticks absolute left-0 top-1/2 -translate-y-1/2 text-claw-500"
                  />
                )}
                <Icon
                  aria-hidden="true"
                  className={`h-3.5 w-3.5 shrink-0 ${selected ? "text-claw-500" : "text-text-muted"}`}
                />
                <span className="min-w-0 flex-1">
                  <span className="block truncate text-sm font-medium text-text-primary">{tool.name}</span>
                  <span className="block truncate text-xs text-text-muted">{tool.description}</span>
                </span>
                {tool.requiresConfirmation && (
                  <span className="shrink-0 text-xs text-warning-500">{t("panel.confirm")}</span>
                )}
              </button>
            );
          })}
        </div>
      </nav>

      {/* Tool Detail & Test */}
      <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
        {selectedToolInfo ? (
          <>
            <header className="border-b border-border-primary px-4 py-3 sm:px-6">
              <div className="flex flex-wrap items-center gap-2">
                <h2 className="min-w-0 break-words text-lg font-semibold text-text-primary">{selectedToolInfo.name}</h2>
                <span className="ui-badge">{selectedToolInfo.category}</span>
                {selectedToolInfo.requiresConfirmation && (
                  <span className="ui-badge border-warning-500/30 text-warning-500">
                    {t("panel.requiresConfirmation")}
                  </span>
                )}
              </div>
              <p className="mt-1 max-w-3xl text-sm leading-6 text-text-secondary">{selectedToolInfo.description}</p>
            </header>

            {/* Test Area */}
            <div
              role="region"
              aria-label={t("panel.executeTool")}
              className="flex-1 space-y-3 overflow-y-auto p-4 sm:p-6"
              aria-busy={isRunning}
            >
              <dl className="meter-band">
                <div className="meter-cell">
                  <dt className="ui-label">{t("panel.category")}</dt>
                  <dd className="mt-1 font-mono text-sm text-text-primary">{selectedToolInfo.category}</dd>
                </div>
                <div className="meter-cell">
                  <dt className="ui-label">{t("panel.parameters")}</dt>
                  <dd className="mt-1 font-mono text-sm tabular-nums text-text-primary">
                    {Object.keys(selectedToolInfo.parameters?.properties ?? {}).length}
                  </dd>
                </div>
              </dl>
              <div>
                <label
                  htmlFor="tool-arguments"
                  className="ui-label mb-1 block"
                >
                  {t("panel.arguments")}
                </label>
                <textarea
                  id="tool-arguments"
                  value={testArgs}
                  onChange={(e) => setTestArgs(e.target.value)}
                  spellCheck={false}
                  className="ui-field h-32 resize-y font-mono text-sm"
                  placeholder='{"key": "value"}'
                />
              </div>
              <button
                type="button"
                onClick={() => runTool(selectedToolInfo.name)}
                disabled={isRunning}
                className="ui-btn ui-btn-primary min-h-11 px-4 text-sm"
              >
                <Play className="h-4 w-4" aria-hidden="true" />
                {isRunning ? t("panel.running") : t("panel.executeTool")}
              </button>
              {testResult && (
                <div
                  role={testResult.success ? "status" : "alert"}
                  className={`relative border border-border-primary bg-surface-secondary p-3 ${testResult.success ? "text-success-500" : "text-danger-500"}`}
                >
                  <span aria-hidden="true" className="absolute inset-y-0 left-0 w-0.5 bg-current" />
                  <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
                    <span className="ui-state">
                      <span aria-hidden="true" className="h-1.5 w-1.5 shrink-0 rounded-full bg-current" />
                      {testResult.success ? t("panel.success") : t("panel.failed")}
                    </span>
                    <span className="ui-meta">
                      {testResult.duration_ms == null
                        ? t("common.unavailable")
                        : t("panel.milliseconds", { value: testResult.duration_ms })}
                    </span>
                  </div>
                  <pre className="mt-2 overflow-x-auto whitespace-pre-wrap break-words border border-border-subtle bg-surface-inset p-2 font-mono text-sm text-text-primary">
                    {testResult.output}
                  </pre>
                </div>
              )}
            </div>
          </>
        ) : (
          <div className="flex flex-1 items-center justify-center p-6">
            <div className="empty-ledger w-full max-w-sm">
              <span className="empty-ledger-code">{toolsUnavailable ? "Unavailable" : "No selection"}</span>
              <p className="empty-ledger-title">{toolsUnavailable ? t("panel.toolDetailsUnavailable") : t("panel.selectTool")}</p>
            </div>
          </div>
        )}
      </div>
    </section>
  );
}
