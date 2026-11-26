import type { ReactNode } from "react";

type StateTone = "warning" | "danger" | "info";

interface StateNoticeProps {
  tone?: StateTone;
  code?: ReactNode;
  title: ReactNode;
  description?: ReactNode;
  action?: ReactNode;
  meta?: ReactNode;
}

const DEFAULT_CODES: Record<StateTone, string> = {
  warning: "Unavailable",
  danger: "Error",
  info: "Info",
};

/**
 * One shared, rule-based status line for unavailable, failed and partial
 * projections. It deliberately avoids alert cards so state reads like a
 * console annotation instead of a marketing banner.
 */
export function StateNotice({ tone = "warning", code, title, description, action, meta }: StateNoticeProps) {
  return (
    <div
      role={tone === "danger" ? "alert" : "status"}
      aria-live={tone === "danger" ? "assertive" : "polite"}
      className={"state-notice state-notice-" + tone}
    >
      <span className="state-notice-code">{code ?? DEFAULT_CODES[tone]}</span>
      <div className="min-w-0">
        <p className="state-notice-title">{title}</p>
        {description && <div className="state-notice-text">{description}</div>}
      </div>
      {action && <div className="flex flex-none items-start">{action}</div>}
      {meta && <p className="state-notice-meta">{meta}</p>}
    </div>
  );
}
