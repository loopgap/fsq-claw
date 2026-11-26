import type { ReactNode } from "react";
import { useI18n } from "@/i18n";

type StateTone = "warning" | "danger";

interface RuntimeUnavailableStateProps {
  tone?: StateTone;
  code?: ReactNode;
  eyebrow?: ReactNode;
  heading: ReactNode;
  description?: ReactNode;
  meta?: ReactNode;
  action?: ReactNode;
  children?: ReactNode;
}

const SCOPE_ROWS = [
  ["preview.navigation", "preview.available"],
  ["preview.theme", "preview.available"],
  ["preview.shortcuts", "preview.available"],
  ["preview.workspace", "preview.desktop"],
  ["preview.agents", "preview.desktop"],
  ["preview.runs", "preview.desktop"],
  ["preview.settings", "preview.desktop"],
] as const;

/**
 * Full-surface state used when a panel cannot be projected in this runtime.
 * The left column states the fact; the right column keeps the boundary of the
 * preview explicit instead of leaving an empty canvas.
 */
export function RuntimeUnavailableState({
  tone = "warning",
  code = "Unavailable",
  eyebrow,
  heading,
  description,
  meta,
  action,
  children,
}: RuntimeUnavailableStateProps) {
  const { t } = useI18n();
  return (
    <div className="flex flex-1 items-center justify-center overflow-y-auto p-4 pr-16 sm:p-6 sm:pr-16 xl:pr-8">
      <div className="grid w-full max-w-4xl items-start gap-10 md:grid-cols-[minmax(0,1.15fr)_minmax(0,0.85fr)]">
        <div role={tone === "danger" ? "alert" : "status"} aria-live={tone === "danger" ? "assertive" : "polite"}>
          <p className="page-eyebrow">{eyebrow ?? code}</p>
          <h2 className="mt-3 text-[1.75rem] font-semibold leading-8 tracking-[-0.02em] text-text-primary">{heading}</h2>
          {description && <p className="mt-3 max-w-prose text-sm leading-6 text-text-secondary">{description}</p>}
          {meta && <p className="mt-3 break-words font-mono text-xs leading-5 text-text-muted">{meta}</p>}
          {children}
          {action && <div className="mt-6 flex flex-wrap gap-2">{action}</div>}
        </div>
        <aside className="border-t border-border-primary pt-4 md:border-l md:border-t-0 md:pl-8 md:pt-0" aria-label={t("preview.title")}>
          <p className="ui-label">{t("preview.title")}</p>
          <dl className="mt-2">
            {SCOPE_ROWS.map(([label, value]) => (
              <div key={label} className="flex min-h-8 items-center justify-between gap-3 border-b border-border-subtle py-1.5 last:border-b-0">
                <dt className="text-xs text-text-secondary">{t(label)}</dt>
                <dd className={"font-mono text-[10px] uppercase tracking-[0.05em] " + (value === "preview.available" ? "text-success-500" : "text-warning-500")}>
                  {t(value)}
                </dd>
              </div>
            ))}
          </dl>
        </aside>
      </div>
    </div>
  );
}
