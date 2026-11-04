import { CheckCircle2, CircleAlert, LoaderCircle, RadioTower } from "lucide-react";
import type { ProviderProjection, ProjectionStatus } from "@/store/appStore";
import { useI18n, type TranslationKey } from "@/i18n";

type CapabilityName =
  | "tools"
  | "streaming_tool_calls"
  | "model_discovery"
  | "structured_output"
  | "multimodal_input";

const capabilityLabels: Record<CapabilityName, TranslationKey> = {
  tools: "panel.capabilityTools",
  streaming_tool_calls: "panel.capabilityStreamingTools",
  model_discovery: "panel.capabilityModelDiscovery",
  structured_output: "panel.capabilityStructuredOutput",
  multimodal_input: "panel.capabilityMultimodal",
};

const capabilityKeys: CapabilityName[] = [
  "tools",
  "streaming_tool_calls",
  "model_discovery",
  "structured_output",
  "multimodal_input",
];

export function ProviderProjectionCard({
  projection,
  status,
  error,
  compact = false,
  onRetry,
}: {
  projection: ProviderProjection | null;
  status: ProjectionStatus;
  error: string | null;
  compact?: boolean;
  onRetry?: () => void;
}) {
  const { t } = useI18n();

  if (status === "loading") {
    return (
      <div className="rounded-xl border border-border-primary bg-surface-secondary p-4 text-sm text-text-secondary" role="status">
        <LoaderCircle className="mr-2 inline h-4 w-4 animate-spin motion-reduce:animate-none" aria-hidden="true" />
        {t("panel.loadingProviderProjection")}
      </div>
    );
  }

  if (status === "unavailable" || status === "error") {
    return (
      <div className="rounded-xl border border-warning-500/30 bg-warning-500/10 p-4 text-sm" role={status === "error" ? "alert" : "status"}>
        <div className="flex items-start gap-2 text-warning-500">
          <CircleAlert className="mt-0.5 h-4 w-4 shrink-0" aria-hidden="true" />
          <span className="font-medium">{status === "error" ? t("panel.providerProjectionFailed") : t("panel.providerProjectionUnavailable")}</span>
        </div>
        <p className="mt-2 text-xs leading-5 text-text-secondary">
          {status === "unavailable" ? t("panel.providerProjectionDesktopOnly") : error ?? t("panel.providerProjectionNoData")}
        </p>
        {status === "error" && onRetry && (
          <button
            type="button"
            onClick={onRetry}
            className="motion-press mt-3 min-h-11 rounded-lg border border-warning-500/40 px-3 text-xs font-medium text-warning-500 hover:bg-warning-500/10 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400"
          >
            {t("common.retry")}
          </button>
        )}
      </div>
    );
  }

  if (status === "empty" || !projection) {
    return (
      <div className="rounded-xl border border-border-primary bg-surface-secondary p-4 text-sm" role="status">
        <div className="flex items-start gap-2 text-text-secondary">
          <RadioTower className="mt-0.5 h-4 w-4 shrink-0 text-claw-400" aria-hidden="true" />
          <span className="font-medium text-text-primary">{t("panel.providerProjection")}</span>
        </div>
        <p className="mt-2 text-xs leading-5 text-text-secondary">{t("panel.providerProjectionNoData")}</p>
        {onRetry && (
          <button
            type="button"
            onClick={onRetry}
            className="motion-press mt-3 min-h-11 rounded-lg border border-border-primary px-3 text-xs font-medium text-text-primary hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400"
          >
            {t("common.refresh")}
          </button>
        )}
      </div>
    );
  }

  return (
    <section className="rounded-xl border border-border-primary bg-surface-secondary p-4" aria-labelledby="provider-projection-title">
      <div className="flex items-start justify-between gap-3">
        <div className="flex min-w-0 items-start gap-2">
          <RadioTower className="mt-0.5 h-4 w-4 shrink-0 text-claw-400" aria-hidden="true" />
          <div className="min-w-0">
            <h2 id="provider-projection-title" className="truncate text-sm font-semibold text-text-primary">
              {t("panel.providerProjection")}
            </h2>
            <p className="mt-1 truncate font-mono text-xs text-text-secondary" title={`${projection.providerName} / ${projection.model}`}>
              {projection.providerName} · {projection.model}
            </p>
          </div>
        </div>
        <span className={`shrink-0 rounded-full border px-2 py-1 text-[11px] ${projection.available ? "border-success-500/40 text-success-500" : "border-warning-500/40 text-warning-500"}`}>
          {projection.available ? t("panel.providerAvailable") : t("panel.providerUnavailable")}
        </span>
      </div>
      <div className="mt-3 grid grid-cols-1 gap-2 sm:grid-cols-2">
        {capabilityKeys.map((capability) => {
          const supported = projection.capabilities[capability];
          return (
            <div key={capability} className="flex min-h-11 items-center justify-between gap-3 rounded-lg border border-border-primary px-3 py-2 text-xs">
              <span className="min-w-0 text-text-secondary">{t(capabilityLabels[capability])}</span>
              <span className={`inline-flex shrink-0 items-center gap-1 ${supported ? "text-success-500" : "text-warning-500"}`}>
                {supported ? <CheckCircle2 className="h-3.5 w-3.5" aria-hidden="true" /> : <CircleAlert className="h-3.5 w-3.5" aria-hidden="true" />}
                {supported ? t("panel.capabilitySupported") : t("panel.capabilityUnavailable")}
              </span>
            </div>
          );
        })}
      </div>
      {!compact && projection.limitations.length > 0 && (
        <div className="mt-3 space-y-2" aria-label={t("panel.providerLimitations")}>
          <h3 className="text-xs font-medium text-text-primary">{t("panel.providerLimitations")}</h3>
          {projection.limitations.map((limitation) => (
            <p key={`${limitation.capability}:${limitation.reason}`} className="break-words rounded-lg border border-warning-500/20 bg-warning-500/5 px-3 py-2 text-xs leading-5 text-text-secondary">
              <span className="font-medium text-warning-500">{limitation.capability}</span>: {limitation.reason}
            </p>
          ))}
        </div>
      )}
      <p className="mt-3 break-all font-mono text-[11px] text-text-muted">
        {t("panel.runtimeGeneration", { value: projection.generation })} · {t("panel.snapshot", { value: projection.snapshotFingerprint })}
      </p>
    </section>
  );
}
