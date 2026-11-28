import { useEffect, useRef, useState } from "react";
import { useAppStore } from "../../store/appStore";
import { useI18n, type TranslationKey } from "@/i18n";
import { RuntimeUnavailableState } from "@/components/ui/RuntimeUnavailableState";

export function ContextPanel() {
  const activeThreadId = useAppStore((state) => state.activeThreadId);
  const context = useAppStore((state) => state.context);
  const contextStatus = useAppStore((state) => state.contextStatus);
  const contextError = useAppStore((state) => state.contextError);
  const loadContext = useAppStore((state) => state.loadContext);
  const triggerCompression = useAppStore((state) => state.triggerCompression);
  const { locale, t } = useI18n();
  const [isCompressing, setIsCompressing] = useState(false);
  const [compressionStatus, setCompressionStatus] = useState("");
  const compressionGeneration = useRef(0);

  useEffect(() => { loadContext(); }, [loadContext]);
  useEffect(() => {
    compressionGeneration.current += 1;
    setIsCompressing(false);
    setCompressionStatus("");
    return () => { compressionGeneration.current += 1; };
  }, [activeThreadId]);

  const rawUsagePercent = context && context.maxTokens > 0
    ? (context.totalTokens / context.maxTokens) * 100
    : 0;
  const usagePercent = Math.min(100, Math.max(0, rawUsagePercent));
  // One bar colour encodes pressure; the bar never uses a gradient.
  const usageTone = rawUsagePercent > 80
    ? "text-danger-500"
    : rawUsagePercent > 60
      ? "text-warning-500"
      : "text-claw-500";

  const compress = async () => {
    if (isCompressing) return;
    const requestGeneration = compressionGeneration.current;
    setIsCompressing(true);
    setCompressionStatus(t("panel.compressing"));
    const success = await triggerCompression("budget-fit");
    if (requestGeneration !== compressionGeneration.current
      || activeThreadId !== useAppStore.getState().activeThreadId) return;
    const result = useAppStore.getState().contextCompressionResult;
    setCompressionStatus(!success ? t("panel.compressionFailed")
      : !result ? t("panel.compressionFinished")
        : t(result.after < result.before ? "panel.compressionMeasured" : "panel.compressionNoReduction", {
          before: result.before.toLocaleString(locale), after: result.after.toLocaleString(locale),
        }));
    setIsCompressing(false);
  };

  // Loading and empty are pending/benign states and must be decided before the
  // unavailable branch: a projection that has not arrived yet is not a fault.
  if (contextStatus === "empty" || contextStatus === "loading") {
    return (
      <section aria-label={t("panel.contextWorkspace")} className="flex h-full min-w-0 flex-col overflow-y-auto">
        <div className="flex min-h-0 flex-1 flex-col">
          <header className="ui-page-head px-4 sm:px-6">
            <div className="min-w-0">
              <p className="page-eyebrow">{t("nav.workspace")}</p>
              <h1 className="ui-title mt-0.5">{t("panel.contextManagement")}</h1>
              <p className="page-description">{t("panel.contextDescription")}</p>
            </div>
          </header>
          <div className="flex flex-1 items-center justify-center p-4 sm:p-6">
            <div role="status" aria-busy={contextStatus === "loading"} className="empty-ledger w-full max-w-xl">
              <span aria-hidden="true" className="ui-skeleton mb-3 block h-2 w-32" />
              <p className="empty-ledger-title">
                {contextStatus === "loading" ? t("panel.loadingContext") : t("panel.contextNoThread")}
              </p>
            </div>
          </div>
        </div>
      </section>
    );
  }

  // The store ships no fabricated context, so a missing projection is an
  // explicit Unavailable state rather than invented token facts.
  if (contextStatus === "unavailable" || contextStatus === "error" || !context) {
    return (
      <section aria-label={t("panel.contextWorkspace")} className="flex h-full min-w-0 flex-col overflow-y-auto">
        <div className="flex min-h-0 flex-1 flex-col">
          <header className="ui-page-head px-4 sm:px-6">
            <div className="min-w-0">
              <p className="page-eyebrow">{t("nav.workspace")}</p>
              <h1 className="ui-title mt-0.5">{t("panel.contextManagement")}</h1>
              <p className="page-description">{t("panel.contextDescription")}</p>
            </div>
          </header>
          <RuntimeUnavailableState
            tone={contextStatus === "error" ? "danger" : "warning"}
            code={contextStatus === "error" ? "Error" : "Unavailable"}
            heading={t("panel.contextUnavailable")}
            description={t("panel.openDesktopContext")}
            meta={contextError ?? undefined}
            action={contextStatus === "error" ? (
              <button
                type="button"
                onClick={() => void loadContext().catch(() => undefined)}
                className="ui-btn ui-btn-danger min-h-11 px-3 text-xs"
              >
                {t("common.retry")}
              </button>
            ) : undefined}
          />
        </div>
      </section>
    );
  }

  const memoryLayers: [TranslationKey, number | null][] = [
    ["panel.shortTerm", context.memoryLayers.shortTermCount],
    ["panel.longTerm", context.memoryLayers.longTermCount],
    ["panel.episodic", context.memoryLayers.episodicCount],
    ["panel.semanticVectors", context.memoryLayers.semanticVectors],
  ];
  const tokenParts: [TranslationKey, number][] = [
    ["panel.messages", context.messageTokens],
    ["panel.tools", context.toolTokens],
    ["panel.system", context.systemTokens],
  ];
  const budget = context.budget;
  const outcomeLabels: Record<string, TranslationKey> = {
    fits: "panel.budgetFits",
    fixed_input_exceeds_window: "panel.budgetFixedExceeded",
    protected_context_exceeds_window: "panel.budgetProtectedExceeded",
    request_exceeds_window: "panel.budgetRequestExceeded",
  };
  const fixedCosts: [TranslationKey, number][] = budget ? [
    ["panel.budgetOutputReserve", budget.output_reserve],
    ["panel.budgetHeadroom", budget.headroom],
    ["panel.budgetSystem", budget.system_tokens],
    ["panel.budgetToolSchema", budget.tool_schema_tokens],
    ["panel.budgetInputParts", budget.input_parts_tokens],
  ] : [];

  return (
    <section
      aria-label={t("panel.contextWorkspace")}
      className="h-full min-w-0 overflow-y-auto"
    >
      <div className="mx-auto max-w-5xl">
        <header className="ui-page-head px-4 sm:px-6">
          <div className="min-w-0">
            <p className="page-eyebrow">{t("nav.workspace")}</p>
            <h1 className="ui-title mt-0.5">{t("panel.contextManagement")}</h1>
            <p className="page-description">{t("panel.contextDescription")}</p>
          </div>
        </header>

        <div className="space-y-4 p-4 sm:p-6">
          <section className="ui-panel" aria-labelledby="context-token-title">
            <div className="ui-panel-header">
              <h2 id="context-token-title" className="ui-label">
                {t("panel.sessionEstimate")}
              </h2>
              <span className="ui-meta">
                {context.totalTokens.toLocaleString(locale)} / {context.maxTokens.toLocaleString(locale)}
                <span className="ml-2 text-text-muted">({rawUsagePercent.toFixed(1)}%)</span>
              </span>
            </div>
            <div className="p-3">
              <div
                role="progressbar"
                aria-label={t("panel.contextUsage")}
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={usagePercent}
                aria-valuetext={`${context.totalTokens.toLocaleString(locale)} / ${context.maxTokens.toLocaleString(locale)} tokens (${rawUsagePercent.toFixed(1)}%)`}
                className={`h-1.5 w-full overflow-hidden rounded bg-surface-inset ${usageTone}`}
              >
                <div
                  className="motion-progress h-full bg-current"
                  style={{ transform: `scaleX(${usagePercent / 100})` }}
                />
              </div>
              <dl className="mt-3 grid grid-cols-1 gap-px bg-border-subtle sm:grid-cols-3">
                {tokenParts.map(([labelKey, value]) => (
                  <div key={labelKey} className="bg-surface-secondary px-3 py-2">
                    <dt className="ui-label">{t(labelKey)}</dt>
                    <dd className="mt-1 font-mono text-sm tabular-nums text-text-primary">
                      {value.toLocaleString(locale)}
                    </dd>
                  </div>
                ))}
              </dl>
            </div>
          </section>

          <section className="ui-panel" aria-labelledby="context-request-budget-title">
            <div className="ui-panel-header">
              <h2 id="context-request-budget-title" className="ui-label">{t("panel.requestBudget")}</h2>
            </div>
            <div className="space-y-3 p-3">
              <p className="text-sm text-text-muted">{t("panel.requestBudgetDescription")}</p>
              {!budget ? (
                <p className="text-sm text-text-muted">{t("panel.requestBudgetUnavailable")}</p>
              ) : (
                <>
                  <p className={budget.outcome === "fits" ? "text-sm text-success-500" : "text-sm text-warning-500"}>
                    {t(outcomeLabels[budget.outcome] ?? "common.unavailable")}
                  </p>
                  <dl className="grid grid-cols-1 gap-px bg-border-subtle sm:grid-cols-2">
                    <div className="bg-surface-secondary px-3 py-2">
                      <dt className="ui-label">{t("panel.budgetAllowance")}</dt>
                      <dd className="mt-1 font-mono text-sm tabular-nums text-text-primary">
                        {budget.input_budget_tokens == null
                          ? t("panel.budgetNoAllowance") : budget.input_budget_tokens.toLocaleString(locale)}
                      </dd>
                    </div>
                    <div className="bg-surface-secondary px-3 py-2">
                      <dt className="ui-label">{t("panel.budgetProtected")}</dt>
                      <dd className="mt-1 font-mono text-sm tabular-nums text-text-primary">
                        {budget.protected_tokens.toLocaleString(locale)}
                      </dd>
                      <p className="ui-meta">{t("panel.budgetMessageCount", { count: budget.protected_messages })}</p>
                    </div>
                    <div className="bg-surface-secondary px-3 py-2">
                      <dt className="ui-label">{t("panel.budgetSelected")}</dt>
                      <dd className="mt-1 font-mono text-sm tabular-nums text-text-primary">
                        {budget.selected_tokens.toLocaleString(locale)}
                      </dd>
                      <p className="ui-meta">{t("panel.budgetMessageCount", { count: budget.selected_messages })}</p>
                    </div>
                    <div className="bg-surface-secondary px-3 py-2">
                      <dt className="ui-label">{t("panel.budgetRequestUpperBound")}</dt>
                      <dd className="mt-1 font-mono text-sm tabular-nums text-text-primary">
                        {budget.request_upper_bound.toLocaleString(locale)}
                      </dd>
                    </div>
                  </dl>
                  <details>
                    <summary className="ui-btn ui-btn-secondary min-h-11 w-fit cursor-pointer px-3 text-sm">
                      {t("panel.budgetFixedCosts")}
                    </summary>
                    <dl className="mt-2 grid grid-cols-1 gap-px bg-border-subtle sm:grid-cols-2">
                      {fixedCosts.map(([label, tokens]) => (
                        <div key={label} className="bg-surface-secondary px-3 py-2">
                          <dt className="ui-label">{t(label)}</dt>
                          <dd className="mt-1 font-mono text-sm tabular-nums text-text-primary">
                            {tokens.toLocaleString(locale)}
                          </dd>
                        </div>
                      ))}
                    </dl>
                  </details>
                </>
              )}
            </div>
          </section>

          <section className="ui-panel" aria-labelledby="context-memory-title">
            <div className="ui-panel-header">
              <h2 id="context-memory-title" className="ui-label">{t("panel.memoryLayers")}</h2>
            </div>
            <dl className="grid grid-cols-1 gap-px bg-border-subtle sm:grid-cols-2">
              {memoryLayers.map(([labelKey, value]) => (
                <div key={labelKey} className="bg-surface-secondary px-3 py-2">
                  <dt className="ui-label">{t(labelKey)}</dt>
                  <dd className="mt-1 font-mono text-sm tabular-nums text-text-primary">
                    {value == null ? t("common.unavailable") : value.toLocaleString(locale)}
                  </dd>
                </div>
              ))}
            </dl>
          </section>

          <section className="ui-panel" aria-labelledby="context-compression-title">
            <div className="ui-panel-header">
              <h2 id="context-compression-title" className="ui-label">{t("panel.compression")}</h2>
              <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
                <span
                  className={`ui-state ${context.autoCompress === null ? "text-text-muted" : context.autoCompress ? "text-success-500" : "text-text-muted"}`}
                >
                  <span aria-hidden="true" className="h-1.5 w-1.5 shrink-0 rounded-full bg-current" />
                  {t("panel.autoCompress", {
                    state: context.autoCompress == null
                      ? t("common.unavailable")
                      : context.autoCompress ? t("panel.enabled") : t("panel.disabled"),
                  })}
                </span>
                {/* No runtime policy projection: never render a fabricated threshold. */}
                <span className="ui-meta">
                  {context.compressionThreshold == null
                    ? t("common.unavailable")
                    : t("panel.threshold", { value: (context.compressionThreshold * 100).toFixed(0) })}
                </span>
              </div>
            </div>
            <div className="p-3">
              <div
                role="group"
                aria-label={t("panel.compressionMethods")}
                aria-busy={isCompressing}
                className="flex flex-wrap gap-2"
              >
                <button
                  type="button"
                  onClick={() => void compress()}
                  disabled={isCompressing}
                  className="ui-btn ui-btn-secondary min-h-11 min-w-28 px-4 text-sm"
                >
                  {t("panel.budgetFit")}
                </button>
              </div>
              <p role="status" aria-live="polite" className="mt-2 min-h-5 text-sm text-text-muted">
                {compressionStatus}
              </p>

              {context.compressionHistory && context.compressionHistory.length > 0 && (
                <div className="mt-2 border-t border-border-primary pt-3">
                  <h3 className="ui-label">{t("panel.recentCompressions")}</h3>
                  <ol className="mt-1">
                    {context.compressionHistory.slice(-5).reverse().map((event, index) => (
                      <li
                        key={`${event.timestamp}-${index}`}
                        className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1 border-b border-border-subtle py-1.5 font-mono text-xs last:border-b-0"
                      >
                        <span className="font-medium text-text-secondary">{event.method}</span>
                        <span className="tabular-nums text-text-muted">
                          {event.beforeTokens.toLocaleString(locale)} → {event.afterTokens.toLocaleString(locale)}
                        </span>
                        <time className="text-text-muted" dateTime={event.timestamp}>
                          {new Date(event.timestamp).toLocaleTimeString(locale)}
                        </time>
                      </li>
                    ))}
                  </ol>
                </div>
              )}
            </div>
          </section>
        </div>
      </div>
    </section>
  );
}
