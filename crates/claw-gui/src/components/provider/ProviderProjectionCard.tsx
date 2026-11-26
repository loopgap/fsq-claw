import { LoaderCircle } from "lucide-react";
import type { ProviderProjection, ProjectionStatus } from "@/store/appStore";
import { StateNotice } from "@/components/ui/StateNotice";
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
      <div className="ui-panel flex items-center gap-2 px-3 py-2 text-sm text-text-secondary" role="status">
        <LoaderCircle className="h-4 w-4 shrink-0 text-text-muted animate-spin motion-reduce:animate-none" aria-hidden="true" />
        {t("panel.loadingProviderProjection")}
      </div>
    );
  }

  if (status === "unavailable" || status === "error") {
    return (
      <StateNotice
        tone={status === "error" ? "danger" : "warning"}
        code={status === "error" ? "Error" : "Unavailable"}
        title={status === "error" ? t("panel.providerProjectionFailed") : t("panel.providerProjectionUnavailable")}
        description={status === "unavailable" ? t("panel.providerProjectionDesktopOnly") : error ?? t("panel.providerProjectionNoData")}
        action={status === "error" && onRetry ? (
          <button
            type="button"
            onClick={onRetry}
            className="ui-btn ui-btn-danger min-h-11 px-3 text-xs"
          >
            {t("common.retry")}
          </button>
        ) : undefined}
      />
    );
  }

  if (status === "empty" || !projection) {
    return (
      <div className="ui-panel px-3 py-2 text-sm" role="status">
        <p className="font-medium text-text-primary">{t("panel.providerProjection")}</p>
        <p className="mt-1 text-xs leading-5 text-text-secondary">{t("panel.providerProjectionNoData")}</p>
        {onRetry && (
          <button
            type="button"
            onClick={onRetry}
            className="ui-btn ui-btn-secondary min-h-11 px-3 text-xs"
          >
            {t("common.refresh")}
          </button>
        )}
      </div>
    );
  }

  return (
    <section className="ledger" aria-labelledby="provider-projection-title">
      <div className="ledger-head justify-between">
        <div className="flex min-w-0 flex-wrap items-baseline gap-x-3 gap-y-1">
          <h2 id="provider-projection-title" className="text-sm font-semibold text-text-primary">
            {t("panel.providerProjection")}
          </h2>
          <p
            className="min-w-0 truncate font-mono text-xs text-text-secondary"
            title={`${projection.providerName} / ${projection.model}`}
          >
            {projection.providerName} · {projection.model}
          </p>
        </div>
        <span className={`ui-state shrink-0 ${projection.available ? "text-success-500" : "text-warning-500"}`}>
          <span aria-hidden="true" className="h-1.5 w-1.5 shrink-0 rounded-full bg-current" />
          {projection.available ? t("panel.providerAvailable") : t("panel.providerUnavailable")}
        </span>
      </div>
      <dl className="min-w-0">
        {capabilityKeys.map((capability) => {
          const supported = projection.capabilities[capability];
          return (
            <div
              key={capability}
              className="flex min-w-0 items-center justify-between gap-3 border-b border-border-subtle px-3 py-2 last:border-b-0"
            >
              <dt className="min-w-0 truncate text-xs text-text-secondary">{t(capabilityLabels[capability])}</dt>
              <dd className={`flex shrink-0 items-center gap-1.5 font-mono text-[11px] ${supported ? "text-success-500" : "text-warning-500"}`}>
                <span aria-hidden="true" className="h-1.5 w-1.5 shrink-0 rounded-full bg-current" />
                {supported ? t("panel.capabilitySupported") : t("panel.capabilityUnavailable")}
              </dd>
            </div>
          );
        })}
      </dl>
      {!compact && projection.limitations.length > 0 && (
        <div className="border-t border-border-primary px-3 py-2" aria-label={t("panel.providerLimitations")}>
          <h3 className="ui-label">{t("panel.providerLimitations")}</h3>
          <ul className="mt-1 space-y-1">
            {projection.limitations.map((limitation) => (
              <li
                key={`${limitation.capability}:${limitation.reason}`}
                className="break-words text-xs leading-5 text-text-secondary"
              >
                <span className="font-mono text-warning-500">{limitation.capability}</span>
                <span className="text-text-muted"> — </span>
                {limitation.reason}
              </li>
            ))}
          </ul>
        </div>
      )}
      <div className="ui-meta flex flex-wrap gap-x-4 gap-y-1 border-t border-border-primary px-3 py-2">
        <span>{t("panel.runtimeGeneration", { value: projection.generation })}</span>
        <span className="min-w-0 break-all">{t("panel.snapshot", { value: projection.snapshotFingerprint })}</span>
      </div>
    </section>
  );
}
