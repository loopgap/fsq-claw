import { useEffect, useState } from "react";
import { useAppStore } from "../../store/appStore";
import { useI18n, type TranslationKey } from "@/i18n";

const compressionMethods = [
  ["panel.light", "dream-light"],
  ["panel.rem", "dream-rem"],
  ["panel.deep", "dream-deep"],
  ["panel.summarize", "summarize"],
] as const;

export function ContextPanel() {
  const context = useAppStore((state) => state.context);
  const contextStatus = useAppStore((state) => state.contextStatus);
  const contextError = useAppStore((state) => state.contextError);
  const loadContext = useAppStore((state) => state.loadContext);
  const triggerCompression = useAppStore((state) => state.triggerCompression);
  const { locale, t } = useI18n();
  const [isCompressing, setIsCompressing] = useState(false);
  const [compressionStatus, setCompressionStatus] = useState("");

  useEffect(() => { loadContext(); }, [loadContext]);

  const rawUsagePercent = context && context.maxTokens > 0
    ? (context.totalTokens / context.maxTokens) * 100
    : 0;
  const usagePercent = Math.min(100, Math.max(0, rawUsagePercent));
  const barColor = rawUsagePercent > 80
    ? "bg-red-500"
    : rawUsagePercent > 60
      ? "bg-amber-500"
      : "bg-claw-500";

  const compress = async (method: string) => {
    if (isCompressing) return;
    setIsCompressing(true);
    setCompressionStatus(t("panel.compressing"));
    const success = await triggerCompression(method);
    setCompressionStatus(success ? t("panel.compressed") : t("panel.compressionFailed"));
    setIsCompressing(false);
  };

  // Loading and empty are pending/benign states and must be decided before the
  // unavailable branch: a projection that has not arrived yet is not a fault.
  if (contextStatus === "empty" || contextStatus === "loading") {
    return (
      <section aria-label={t("panel.contextWorkspace")} className="h-full min-w-0 overflow-y-auto">
        <div className="mx-auto max-w-5xl space-y-4 p-4 sm:space-y-6 sm:p-6">
          <header>
            <h1 className="text-2xl font-semibold">{t("panel.contextManagement")}</h1>
            <p className="mt-1 text-sm text-text-muted">{t("panel.contextDescription")}</p>
          </header>
          <div className="rounded-xl border border-border-primary bg-surface-secondary p-6 text-sm text-text-secondary" role="status" aria-busy={contextStatus === "loading"}>
            {contextStatus === "loading" ? t("panel.loadingContext") : t("panel.contextNoThread")}
          </div>
        </div>
      </section>
    );
  }

  // The store ships no fabricated context, so a missing projection is an
  // explicit Unavailable state rather than invented token facts.
  if (contextStatus === "unavailable" || contextStatus === "error" || !context) {
    return (
      <section aria-label={t("panel.contextWorkspace")} className="h-full min-w-0 overflow-y-auto">
        <div className="mx-auto max-w-5xl space-y-4 p-4 sm:space-y-6 sm:p-6">
          <header>
            <h1 className="text-2xl font-semibold">{t("panel.contextManagement")}</h1>
            <p className="mt-1 text-sm text-text-muted">{t("panel.contextDescription")}</p>
          </header>
          <div className="rounded-xl border border-warning-500/30 bg-warning-500/10 p-4 text-sm text-text-secondary" role={contextStatus === "error" ? "alert" : "status"}>
            <p className="font-medium text-warning-500">{contextStatus === "error" ? t("panel.contextUnavailable") : t("common.unavailable")}</p>
            {contextStatus === "error" && <p className="mt-1">{t("panel.openDesktopContext")}</p>}
            {contextError && <p className="mt-2 break-words text-xs text-text-muted">{contextError}</p>}
            {contextStatus === "error" && (
              <button
                type="button"
                onClick={() => void loadContext().catch(() => undefined)}
                className="motion-press mt-3 min-h-11 rounded-lg border border-warning-500/40 px-3 text-xs font-medium text-warning-500 hover:bg-warning-500/10 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400"
              >
                {t("common.retry")}
              </button>
            )}
          </div>
        </div>
      </section>
    );
  }

  return (
    <section
      aria-label={t("panel.contextWorkspace")}
      className="h-full min-w-0 overflow-y-auto"
    >
      <div className="mx-auto max-w-5xl space-y-4 p-4 sm:space-y-6 sm:p-6">
        <header>
          <h1 className="text-2xl font-semibold">{t("panel.contextManagement")}</h1>
          <p className="mt-1 text-sm text-text-muted">
            {t("panel.contextDescription")}
          </p>
        </header>

        <section className="surface-card motion-surface p-4 sm:p-6">
          <h2 className="mb-4 text-lg font-semibold">{t("panel.tokenUsage")}</h2>
          <div
            role="progressbar"
            aria-label={t("panel.contextUsage")}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={usagePercent}
            aria-valuetext={`${context.totalTokens.toLocaleString(locale)} / ${context.maxTokens.toLocaleString(locale)} tokens (${rawUsagePercent.toFixed(1)}%)`}
            className="mb-4 h-3 w-full overflow-hidden rounded-full bg-surface-tertiary"
          >
            <div
              className={`motion-progress h-full rounded-full ${barColor}`}
              style={{ transform: `scaleX(${usagePercent / 100})` }}
            />
          </div>
          <div className="font-mono text-xl font-medium tabular-nums sm:text-2xl">
            {context.totalTokens.toLocaleString(locale)} / {context.maxTokens.toLocaleString(locale)}
            <span className="ml-2 text-sm text-text-muted">({rawUsagePercent.toFixed(1)}%)</span>
          </div>
          <dl className="mt-6 grid grid-cols-1 gap-3 sm:grid-cols-3">
            {[
              ["panel.messages", context.messageTokens],
              ["panel.tools", context.toolTokens],
              ["panel.system", context.systemTokens],
            ].map(([labelKey, value]) => (
              <div key={labelKey} className="rounded-lg bg-surface-tertiary p-4">
                <dt className="text-xs text-text-muted">{t(labelKey as TranslationKey)}</dt>
                <dd className="mt-1 font-mono text-xl tabular-nums">{value.toLocaleString(locale)}</dd>
              </div>
            ))}
          </dl>
        </section>

        <section className="surface-card motion-surface p-4 sm:p-6">
          <h2 className="mb-4 text-lg font-semibold">{t("panel.memoryLayers")}</h2>
          <dl className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            {[
              ["panel.shortTerm", context.memoryLayers.shortTermCount],
              ["panel.longTerm", context.memoryLayers.longTermCount],
              ["panel.episodic", context.memoryLayers.episodicCount],
              ["panel.semanticVectors", context.memoryLayers.semanticVectors],
            ].map(([labelKey, value]) => (
              <div key={labelKey} className="rounded-lg bg-surface-tertiary p-4">
                <dt className="text-xs text-text-muted">{t(labelKey as TranslationKey)}</dt>
                <dd className="mt-1 font-mono text-lg tabular-nums">
                  {value == null ? t("common.unavailable") : value.toLocaleString(locale)}
                </dd>
              </div>
            ))}
          </dl>
        </section>

        <section className="surface-card motion-surface p-4 sm:p-6">
          <h2 className="text-lg font-semibold">{t("panel.compression")}</h2>
          <div className="mt-3 flex flex-col gap-2 text-sm sm:flex-row sm:items-center sm:justify-between">
            <span className="inline-flex items-center gap-2 text-text-secondary">
              <span
                aria-hidden="true"
                className={`h-2 w-2 rounded-full ${context.autoCompress === null ? "bg-text-muted" : context.autoCompress ? "bg-green-500" : "bg-text-muted"}`}
              />
              {t("panel.autoCompress", {
                state: context.autoCompress == null
                  ? t("common.unavailable")
                  : context.autoCompress ? t("panel.enabled") : t("panel.disabled"),
              })}
            </span>
            {/* No runtime policy projection: never render a fabricated threshold. */}
            <span className="text-text-muted">
              {context.compressionThreshold == null
                ? t("common.unavailable")
                : t("panel.threshold", { value: (context.compressionThreshold * 100).toFixed(0) })}
            </span>
          </div>
          <div
            role="group"
            aria-label={t("panel.compressionMethods")}
            aria-busy={isCompressing}
            className="mt-4 flex flex-wrap gap-2"
          >
            {compressionMethods.map(([labelKey, method]) => (
              <button
                type="button"
                key={method}
                onClick={() => compress(method)}
                disabled={isCompressing}
                className="min-h-11 min-w-28 flex-1 rounded-lg border border-border-primary bg-surface-tertiary px-4 py-2 text-sm font-medium transition-colors hover:bg-surface-hover disabled:cursor-not-allowed disabled:opacity-50"
              >
                {t(labelKey)}
              </button>
            ))}
          </div>
          <p role="status" aria-live="polite" className="mt-3 min-h-5 text-sm text-text-muted">
            {compressionStatus}
          </p>

          {context.compressionHistory && context.compressionHistory.length > 0 && (
            <div className="mt-4 border-t border-border-primary pt-4">
              <h3 className="mb-2 text-sm font-medium text-text-secondary">{t("panel.recentCompressions")}</h3>
              <ol className="space-y-2">
                {context.compressionHistory.slice(-5).reverse().map((event, index) => (
                  <li
                    key={`${event.timestamp}-${index}`}
                    className="flex flex-wrap items-center justify-between gap-2 rounded-lg bg-surface-tertiary p-3 text-xs"
                  >
                    <span className="font-medium text-text-secondary">{event.method}</span>
                    <span className="font-mono tabular-nums text-text-muted">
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
        </section>
      </div>
    </section>
  );
}
