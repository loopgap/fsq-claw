import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { confirm } from "@tauri-apps/plugin-dialog";
import { isTauriRuntimeAvailable, useAppStore, type GovernanceProposal } from "@/store/appStore";
import { useI18n, type TranslationKey } from "@/i18n";
import { StateNotice } from "@/components/ui/StateNotice";
import {
  Bug,
  Activity,
  RefreshCw,
  AlertTriangle,
  CheckCircle2,
  XCircle,
  Cpu,
  HardDrive,
  Zap,
  Clock,
} from "lucide-react";

import type { DiagnosticsReport } from "@/types/api";

interface DiagnosticLog {
  timestamp: string;
  level: string;
  message: string;
  run_id?: string | null;
  trace_id?: string | null;
}

function isDiagnosticsReport(value: unknown): value is DiagnosticsReport {
  if (!value || typeof value !== "object") return false;
  const report = value as Partial<DiagnosticsReport>;
  const metrics = report.metrics;
  return (report.status === "healthy" || report.status === "warning")
    && (report.provider_available === null || typeof report.provider_available === "boolean")
    && typeof report.memory_available === "boolean"
    && typeof report.uptime_seconds === "number"
    && Array.isArray(report.issues) && report.issues.every((issue) => typeof issue === "string")
    && (metrics === null || (typeof metrics === "object" && metrics !== null
      && [metrics.total_requests, metrics.total_tokens, metrics.avg_latency_ms, metrics.error_count]
        .every((number) => typeof number === "number" && Number.isFinite(number))));
}

function isDiagnosticLog(value: unknown): value is DiagnosticLog {
  if (!value || typeof value !== "object") return false;
  const log = value as Partial<DiagnosticLog>;
  return typeof log.timestamp === "string" && Number.isFinite(Date.parse(log.timestamp))
    && typeof log.level === "string" && typeof log.message === "string"
    && (log.run_id == null || typeof log.run_id === "string")
    && (log.trace_id == null || typeof log.trace_id === "string");
}

export function DebugPanel() {
  const { locale, t } = useI18n();
  const [diagnostics, setDiagnostics] = useState<DiagnosticsReport | null>(null);
  // `null` represents a request that has not produced a result yet. An empty
  // array is reserved for a successful response with no records, so the UI
  // never presents a pending request as a misleading empty state.
  const [logs, setLogs] = useState<DiagnosticLog[] | null>(null);
  const [isRefreshing, setIsRefreshing] = useState(false);
  const [diagnosticsError, setDiagnosticsError] = useState<string | null>(null);
  const [logsError, setLogsError] = useState<string | null>(null);
  const refreshInFlight = useRef(false);
  const governanceProposals = useAppStore((state) => state.governanceProposals);
  const governanceStatus = useAppStore((state) => state.governanceStatus);
  const governanceError = useAppStore((state) => state.governanceError);
  const loadGovernanceProposals = useAppStore((state) => state.loadGovernanceProposals);
  const reviewGovernanceChange = useAppStore((state) => state.reviewGovernanceChange);
  const applyModelChange = useAppStore((state) => state.applyModelChange);

  const refresh = useCallback(async (includeGovernance = false) => {
    if (refreshInFlight.current) return;
    refreshInFlight.current = true;
    if (!isTauriRuntimeAvailable()) {
      setDiagnostics(null);
      setLogs(null);
      setDiagnosticsError(t("panel.diagnosticsUnavailable"));
      setLogsError(null);
      refreshInFlight.current = false;
      return;
    }
    setIsRefreshing(true);
    try {
      const [diagnosticsResult, logsResult] = await Promise.allSettled([
        invoke<unknown>("run_diagnostics"),
        invoke<unknown>("get_logs", { level: null, limit: 100 }),
      ]);
      if (diagnosticsResult.status === "fulfilled" && isDiagnosticsReport(diagnosticsResult.value)) {
        setDiagnostics(diagnosticsResult.value);
        setDiagnosticsError(null);
      } else {
        setDiagnosticsError(diagnosticsResult.status === "rejected"
          ? String(diagnosticsResult.reason) : t("panel.invalidDiagnostics"));
      }
      if (logsResult.status === "fulfilled" && Array.isArray(logsResult.value) && logsResult.value.every(isDiagnosticLog)) {
        setLogs(logsResult.value);
        setLogsError(null);
      } else {
        setLogsError(logsResult.status === "rejected" ? String(logsResult.reason) : t("panel.invalidLogs"));
      }
      if (includeGovernance) await loadGovernanceProposals();
    } finally {
      refreshInFlight.current = false;
      setIsRefreshing(false);
    }
  }, [loadGovernanceProposals, t]);

  useEffect(() => {
    let disposed = false;
    let windowFocused = true;
    let interval: ReturnType<typeof setInterval> | undefined;
    const runRefresh = () => {
      if (disposed) return;
      void refresh().catch(() => undefined);
    };
    const runInitialRefresh = () => {
      if (disposed) return;
      void refresh(true).catch(() => undefined);
    };
    const canPoll = () => windowFocused && document.visibilityState !== "hidden";
    const stopPolling = () => {
      if (interval === undefined) return;
      clearInterval(interval);
      interval = undefined;
    };
    const startPolling = () => {
      if (!canPoll() || interval !== undefined) return;
      interval = setInterval(() => {
        if (canPoll()) runRefresh();
      }, 5000);
    };
    const handleBlur = () => {
      windowFocused = false;
      stopPolling();
    };
    const handleFocus = () => {
      windowFocused = true;
      if (!canPoll()) return;
      runRefresh();
      startPolling();
    };
    const handleVisibilityChange = () => {
      if (!canPoll()) {
        stopPolling();
        return;
      }
      runRefresh();
      startPolling();
    };
    runInitialRefresh();
    startPolling();
    window.addEventListener("blur", handleBlur);
    window.addEventListener("focus", handleFocus);
    document.addEventListener("visibilitychange", handleVisibilityChange);
    return () => {
      disposed = true;
      stopPolling();
      window.removeEventListener("blur", handleBlur);
      window.removeEventListener("focus", handleFocus);
      document.removeEventListener("visibilitychange", handleVisibilityChange);
    };
  }, [refresh]);

  const logsSection = (
    <section className="ui-panel overflow-hidden" aria-labelledby="debug-recent-logs-title">
      <div className="ui-panel-header">
        <h2 id="debug-recent-logs-title" className="flex items-center gap-2 text-sm font-semibold text-text-secondary">
          <Clock className="h-4 w-4 text-text-muted" aria-hidden="true" />
          {t("panel.recentLogs")}
        </h2>
      </div>
      <div className="min-w-0 max-h-96 overflow-y-auto">
        {logsError && (
          <div className="m-3 border border-warning-500/30 bg-warning-500/10 px-3 py-2 text-xs text-text-secondary" role="alert">
            <div className="flex flex-wrap items-start justify-between gap-3">
              <div className="min-w-0 flex-1">
                <p className="font-medium text-warning-500">{t("panel.logsLoadFailed")}</p>
                <p className="mt-1 break-words">{logsError}</p>
              </div>
              <button
                type="button"
                onClick={() => void refresh()}
                disabled={isRefreshing}
                className="ui-btn min-h-11 shrink-0 text-xs text-warning-500"
                aria-busy={isRefreshing}
              >
                {t("common.retry")}
              </button>
            </div>
          </div>
        )}
        {!logsError && logs?.length === 0 && (
          <p className="px-4 py-6 text-sm text-text-secondary" role="status">
            {t("panel.logsEmpty")}
          </p>
        )}
        {logs?.map((log, index) => (
          <div
            key={index}
            className="flex min-w-0 items-start gap-3 border-b border-border-subtle px-4 py-1.5 font-mono text-xs leading-5 last:border-b-0 hover:bg-surface-hover"
          >
            <span className="shrink-0 whitespace-nowrap tabular-nums text-text-muted">
              {new Date(log.timestamp).toLocaleTimeString(locale)}
            </span>
            <span
              className={`w-12 shrink-0 ${
                log.level === "error"
                  ? "text-danger-500"
                  : log.level === "warn"
                    ? "text-warning-500"
                    : "text-accent-cyan"
              }`}
            >
              {log.level}
            </span>
            <span className="min-w-0 flex-1 break-words text-text-primary">
              {log.message}
              {(log.run_id || log.trace_id) && (
                <span className="mt-0.5 block break-all text-[11px] leading-4 text-text-muted">
                  {log.run_id && <span>run_id: {log.run_id} </span>}
                  {log.trace_id && <span>trace_id: {log.trace_id}</span>}
                </span>
              )}
            </span>
          </div>
        ))}
      </div>
    </section>
  );

  if (!diagnostics) {
    return (
      <div className="flex h-full min-w-0 flex-col overflow-hidden">
        <header className="page-head items-center">
          <div className="min-w-0">
            <p className="page-eyebrow">{t("nav.operations")}</p>
            <h1 className="ui-title mt-0.5 truncate">{t("panel.debugTitle")}</h1>
          </div>
          <button
            type="button"
            onClick={() => void refresh(true)}
            disabled={isRefreshing}
            className="inline-flex min-h-11 min-w-11 items-center justify-center rounded-lg transition-colors hover:bg-surface-hover disabled:cursor-wait disabled:opacity-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400"
            aria-label={t("panel.refreshDiagnostics")}
            aria-busy={isRefreshing}
          >
            <RefreshCw className={`h-4 w-4 ${isRefreshing ? "animate-spin motion-reduce:animate-none" : ""}`} aria-hidden="true" />
          </button>
        </header>
        <div className="panel-scroll min-h-0 flex-1 overflow-y-auto p-4 sm:p-6">
          <div className="mx-auto max-w-5xl space-y-4">
            <GovernanceReviewSection
              proposals={governanceProposals}
              status={governanceStatus}
              error={governanceError}
              onRetry={() => void loadGovernanceProposals()}
              onReview={reviewGovernanceChange}
              onApplyModel={applyModelChange}
              t={t}
            />
            <StateNotice
              tone={diagnosticsError ? "danger" : "info"}
              code={diagnosticsError ? "Error" : "Loading"}
              title={diagnosticsError ? t("panel.diagnosticsLoadFailed") : t("panel.loadingDiagnostics")}
              description={diagnosticsError ?? undefined}
              action={diagnosticsError ? (
                <button
                  type="button"
                  onClick={() => void refresh(true)}
                  disabled={isRefreshing}
                  className="ui-btn ui-btn-danger min-h-11 text-xs"
                  aria-busy={isRefreshing}
                >
                  {t("common.retry")}
                </button>
              ) : undefined}
            />
            {logsSection}
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className="flex h-full min-w-0 flex-col overflow-hidden">
      <header className="page-head items-center">
        <div className="min-w-0">
          <p className="page-eyebrow">{t("nav.operations")}</p>
          <div className="mt-0.5 flex min-w-0 items-center gap-2">
            <h1 className="ui-title truncate">{t("panel.debugTitle")}</h1>
            <span
              className={`ui-badge ${
                diagnostics.status === "healthy" && !diagnosticsError
                  ? "text-success-500"
                  : "text-warning-500"
              }`}
            >
              {diagnosticsError ? t("panel.diagnosticsLoadFailed") : diagnostics.status}
            </span>
          </div>
        </div>
        <button
          type="button"
          onClick={() => void refresh(true)}
          disabled={isRefreshing}
          className="inline-flex min-h-11 min-w-11 items-center justify-center rounded-lg transition-colors hover:bg-surface-hover disabled:cursor-wait disabled:opacity-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400"
          aria-label={t("panel.refreshDiagnostics")}
          aria-busy={isRefreshing}
        >
          <RefreshCw className={`h-4 w-4 ${isRefreshing ? "animate-spin motion-reduce:animate-none" : ""}`} aria-hidden="true" />
        </button>
      </header>

      <div className="panel-scroll min-h-0 flex-1 overflow-y-auto p-4 sm:p-6">
        <div className="mx-auto max-w-5xl space-y-4">
        <GovernanceReviewSection
          proposals={governanceProposals}
          status={governanceStatus}
          error={governanceError}
          onRetry={() => void loadGovernanceProposals()}
          onReview={reviewGovernanceChange}
          onApplyModel={applyModelChange}
          t={t}
        />
        {diagnosticsError && (
          <div className="flex flex-wrap items-start justify-between gap-3 border border-warning-500/30 bg-warning-500/10 px-4 py-3 text-sm text-text-secondary" role="alert">
            <div className="min-w-0 flex-1">
              <p className="font-medium text-warning-500">{t("panel.diagnosticsLoadFailed")}</p>
              <p className="mt-1 break-words text-xs">{diagnosticsError}</p>
            </div>
            <button
              type="button"
              onClick={() => void refresh(true)}
              disabled={isRefreshing}
              className="ui-btn min-h-11 shrink-0 text-xs text-warning-500"
              aria-busy={isRefreshing}
            >
              {t("common.retry")}
            </button>
          </div>
        )}
        <div className="meter-band grid-cols-2 lg:grid-cols-4">
          <StatusCard
            icon={Zap}
            label={t("panel.provider")}
            value={diagnostics.provider_available === null ? t("panel.notChecked") : diagnostics.provider_available ? t("panel.available") : t("common.unavailable")}
            status={diagnostics.provider_available === null ? "neutral" : diagnostics.provider_available ? "ok" : "error"}
            hint={t("panel.providerAvailabilityHint")}
            bordered="border-b border-border-subtle lg:border-b-0"
          />
          <StatusCard
            icon={HardDrive}
            label={t("panel.memory")}
            value={diagnostics.memory_available ? t("panel.available") : t("common.unavailable")}
            status={diagnostics.memory_available ? "ok" : "error"}
            bordered="border-b border-border-subtle border-r-0 lg:border-b-0 lg:border-r"
          />
          <StatusCard
            icon={Activity}
            label={t("panel.requests")}
            value={diagnostics?.metrics ? String(diagnostics.metrics.total_requests) : t("common.unavailable")}
            status="neutral"
            bordered="border-border-subtle"
          />
          <StatusCard
            icon={Cpu}
            label={t("panel.tokens")}
            value={diagnostics?.metrics ? String(diagnostics.metrics.total_tokens) : t("common.unavailable")}
            status="neutral"
            bordered="border-border-subtle border-r-0"
          />
        </div>

        <section className="grid gap-4 md:grid-cols-2" aria-label={t("panel.recovery")}>
          <div className="ui-panel min-w-0 overflow-hidden">
            <div className="ui-panel-header">
              <h2 className="flex items-center gap-2 text-sm font-semibold text-text-secondary">
                <HardDrive className="h-4 w-4 text-text-muted" aria-hidden="true" />
                {t("panel.recovery")}
              </h2>
            </div>
            <dl className="text-sm">
              <div className="flex items-center justify-between gap-3 border-b border-border-subtle px-4 py-2">
                <dt className="text-xs text-text-secondary">{t("panel.checkpoint")}</dt>
                <dd className={`ui-state ${diagnostics.recovery?.checkpoint.latest_verified ? "ui-state-success" : "ui-state-danger"}`}>
                  {diagnostics.recovery?.checkpoint.latest_verified ? <CheckCircle2 className="h-3.5 w-3.5" aria-hidden="true" /> : <XCircle className="h-3.5 w-3.5" aria-hidden="true" />}
                  <span>{diagnostics.recovery?.checkpoint.latest_verified ? t("panel.available") : t("common.unavailable")}</span>
                </dd>
              </div>
              <div className="flex items-center justify-between gap-3 px-4 py-2">
                <dt className="text-xs text-text-secondary">{t("panel.memoryBackup")}</dt>
                <dd className={`ui-state ${diagnostics.recovery?.memory.latest_verified ? "ui-state-success" : "ui-state-danger"}`}>
                  {diagnostics.recovery?.memory.latest_verified ? <CheckCircle2 className="h-3.5 w-3.5" aria-hidden="true" /> : <XCircle className="h-3.5 w-3.5" aria-hidden="true" />}
                  <span>{diagnostics.recovery?.memory.latest_verified ? t("panel.available") : t("common.unavailable")}</span>
                </dd>
              </div>
            </dl>
          </div>
          <div className="ui-panel min-w-0 overflow-hidden">
            <div className="ui-panel-header">
              <h2 className="flex items-center gap-2 text-sm font-semibold text-text-secondary">
                <Clock className="h-4 w-4 text-text-muted" aria-hidden="true" />
                {t("panel.recentLogs")}
              </h2>
            </div>
            <div className="px-4 py-3">
              <p className="break-words text-sm text-text-secondary">
                {t("panel.logPolicy", { days: diagnostics.log_status?.retention_days ?? 30, hours: diagnostics.log_status?.cleanup_interval_hours ?? 24 })}
              </p>
              <p className="mt-2 break-words text-xs text-text-muted">
                {t("panel.logDropped", { count: diagnostics.log_status?.dropped_records ?? 0, path: diagnostics.log_status?.directory ?? t("common.unavailable") })}
              </p>
            </div>
          </div>
        </section>

        {diagnostics.issues.length > 0 && (
          <div className="ui-panel overflow-hidden">
            <div className="ui-panel-header">
              <h3 className="flex items-center gap-2 text-sm font-semibold text-warning-500">
                <AlertTriangle className="h-4 w-4" aria-hidden="true" />
                {t("panel.issuesDetected")}
              </h3>
            </div>
            <ul className="min-w-0">
              {diagnostics.issues.map((issue, i) => (
                <li
                  key={i}
                  className="flex min-w-0 items-start gap-2 border-b border-border-subtle px-4 py-2 text-sm text-text-secondary last:border-b-0"
                >
                  <XCircle className="mt-0.5 h-4 w-4 shrink-0 text-warning-500" aria-hidden="true" />
                  <span className="min-w-0 break-words">{issue}</span>
                </li>
              ))}
            </ul>
          </div>
        )}

        <div className="ui-panel overflow-hidden">
          <div className="ui-panel-header">
            <h3 className="flex items-center gap-2 text-sm font-semibold text-text-secondary">
              <Activity className="h-4 w-4 text-text-muted" aria-hidden="true" />
              {t("panel.performanceMetrics")}
            </h3>
          </div>
          <div className="grid min-w-0 grid-cols-1 sm:grid-cols-2">
            <MetricBar
              label={t("panel.avgLatencyLabel")}
              value={diagnostics?.metrics ? `${diagnostics.metrics.avg_latency_ms.toFixed(1)}ms` : t("common.unavailable")}
              percentage={diagnostics?.metrics ? Math.min(diagnostics.metrics.avg_latency_ms / 10, 100) : 0}
            />
            <MetricBar
              label={t("panel.errorRate")}
              value={diagnostics?.metrics ? `${diagnostics.metrics.error_count}` : t("common.unavailable")}
              percentage={diagnostics?.metrics ? Math.min(diagnostics.metrics.error_count * 10, 100) : 0}
              color="red"
              bordered
            />
          </div>
        </div>

        {logsSection}
        </div>
      </div>
    </div>
  );
}

function GovernanceReviewSection({
  proposals,
  status,
  error,
  onRetry,
  onReview,
  onApplyModel,
  t,
}: {
  proposals: GovernanceProposal[];
  status: import("@/store/appStore").ProjectionStatus;
  error: string | null;
  onRetry: () => void;
  onReview: (proposalId: string, decision: "approve" | "reject") => Promise<void>;
  onApplyModel: (proposalId: string, model: string) => Promise<void>;
  t: (key: TranslationKey, params?: Record<string, string | number>) => string;
}) {
  const pending = proposals.filter((proposal) => proposal.status === "proposed"
    || (proposal.domain === "model" && proposal.target === "config.agent.model"
      && (proposal.status === "approved" || proposal.status === "applied")));
  const canReview = status === "ready";
  if (status === "unavailable") return null;
  return (
    <section className="ui-panel overflow-hidden border-warning-500/30" aria-labelledby="governance-review-title">
      <div className="ui-panel-header flex-wrap items-start">
        <div className="min-w-0">
          <h2 id="governance-review-title" className="text-sm font-semibold text-warning-500">{t("panel.governanceReview")}</h2>
          <p className="mt-1 text-xs text-text-muted">{t("panel.governanceReviewDescription")}</p>
        </div>
        <span className="ui-badge text-warning-500">
          {pending.length}
        </span>
      </div>
      {status === "loading" && <p className="px-4 py-3 text-sm text-text-muted">{t("panel.governanceLoading")}</p>}
      {status === "error" && (
        <div className="m-3 border border-warning-500/30 bg-warning-500/10 px-3 py-2 text-xs text-text-secondary" role="alert">
          <div className="flex flex-wrap items-start justify-between gap-3">
            <div className="min-w-0 flex-1">
              <p className="font-medium text-warning-500">{t("panel.governanceLoadFailed")}</p>
              {error && <p className="mt-1 break-words">{error}</p>}
            </div>
            <button
              type="button"
              onClick={onRetry}
              className="ui-btn min-h-11 shrink-0 text-xs text-warning-500"
            >
              {t("common.retry")}
            </button>
          </div>
        </div>
      )}
      {status !== "loading" && status !== "error" && pending.length === 0 && (
        <p className="px-4 py-3 text-sm text-text-secondary">{t("panel.governanceEmpty")}</p>
      )}
      {pending.length > 0 && (
        <ul className="min-w-0">
        {pending.map((proposal) => <GovernanceReviewItem key={proposal.proposal_id} proposal={proposal}
          canReview={canReview} onReview={onReview} onApplyModel={onApplyModel} t={t} />)}
        </ul>
      )}
    </section>
  );
}

function GovernanceReviewItem({ proposal, canReview, onReview, onApplyModel, t }: {
  proposal: GovernanceProposal;
  canReview: boolean;
  onReview: (proposalId: string, decision: "approve" | "reject") => Promise<void>;
  onApplyModel: (proposalId: string, model: string) => Promise<void>;
  t: (key: TranslationKey, params?: Record<string, string | number>) => string;
}) {
  const [model, setModel] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [verified, setVerified] = useState(false);
  const inFlight = useRef(false);
  const disposed = useRef(false);
  const isModel = proposal.domain === "model" && proposal.target === "config.agent.model";
  useEffect(() => {
    disposed.current = false;
    return () => { disposed.current = true; };
  }, []);
  const perform = async (action: "approve" | "reject" | "apply") => {
    if (!canReview || inFlight.current) return;
    inFlight.current = true;
    setBusy(true);
    setError(null);
    try {
      if (action === "apply") {
        await onApplyModel(proposal.proposal_id, model.trim());
        if (!disposed.current) setVerified(true);
      } else {
        const accepted = await confirm(t(action === "approve" ? "panel.governanceApproveConfirm" : "panel.governanceRejectConfirm", {
          target: proposal.target,
        }), { title: t(action === "approve" ? "panel.governanceApprove" : "panel.governanceReject"), kind: "warning" });
        if (accepted && !disposed.current) await onReview(proposal.proposal_id, action);
      }
    } catch (failure) {
      if (!disposed.current) setError(`${action === "apply" ? t("panel.modelApplyFailed") + " " : ""}${String(failure)}`);
    } finally {
      inFlight.current = false;
      if (!disposed.current) setBusy(false);
    }
  };
  return (
    <li className="min-w-0 space-y-3 border-t border-border-subtle px-4 py-3" aria-busy={busy}>
      <div className="min-w-0">
        <p className="break-words text-sm font-medium">{proposal.domain} · {proposal.target}</p>
        <p className="mt-1 break-words text-xs text-text-secondary">{proposal.summary}</p>
        <p className="mt-1 break-all font-mono text-xs text-text-secondary">{proposal.after_fingerprint}</p>
        <p className="mt-1 text-xs text-text-secondary">{t("panel.toolProfileProposalStatus", { status: proposal.status })}</p>
      </div>
      {isModel && (proposal.status === "approved" || proposal.status === "applied") && (
        <div className="space-y-2">
          <label className="block text-sm text-text-secondary" htmlFor={`model-${proposal.proposal_id}`}>{t("panel.modelCandidate")}</label>
          <input id={`model-${proposal.proposal_id}`} value={model} maxLength={256} autoComplete="off"
            disabled={!canReview || busy} className="ui-input min-h-11 w-full min-w-0"
            onChange={(event) => { setModel(event.target.value); setVerified(false); setError(null); }} />
          <p className="text-xs text-text-secondary">{t("panel.modelApplyDescription")}</p>
        </div>
      )}
      <div className="flex flex-wrap gap-2">
        {proposal.status === "proposed" ? <>
          <button type="button" className="ui-btn ui-btn-primary min-h-11 text-xs" disabled={!canReview || busy}
            aria-disabled={!canReview || busy} onClick={() => void perform("approve")}>{t("panel.governanceApprove")}</button>
          <button type="button" className="ui-btn ui-btn-secondary min-h-11 text-xs" disabled={!canReview || busy}
            aria-disabled={!canReview || busy} onClick={() => void perform("reject")}>{t("panel.governanceReject")}</button>
        </> : isModel && (
          <button type="button" className="ui-btn ui-btn-primary min-h-11 text-xs"
            disabled={!canReview || busy || !model.trim()} onClick={() => void perform("apply")}>{t("panel.modelApply")}</button>
        )}
      </div>
      {error && <p role="alert" className="break-words text-sm text-danger-500">{error}</p>}
      {verified && <p role="status" aria-live="polite" className="text-sm text-success-500">{t("panel.modelApplied")}</p>}
    </li>
  );
}

function StatusCard({
  icon: Icon,
  label,
  value,
  status,
  hint,
  bordered = "",
}: {
  icon: typeof Bug;
  label: string;
  value: string;
  status: "ok" | "error" | "neutral";
  hint?: string;
  bordered?: string;
}) {
  return (
    <div className={`meter-cell min-w-0 ${bordered}`}>
      {/* The provider availability fact stays its own glass-panel surface:
          availability is a capability statement, never a connection claim. */}
      <div className="glass-panel min-w-0 rounded-none border-0 bg-transparent">
        <div className="flex items-center gap-1.5">
          <Icon className="h-3.5 w-3.5 shrink-0 text-text-muted" aria-hidden="true" />
          <span className="ui-label">{label}</span>
        </div>
        <div className={`mt-1 flex items-center gap-1.5 font-mono text-sm tabular-nums ${
          status === "ok" ? "text-success-500" : status === "error" ? "text-danger-500" : "text-text-secondary"
        }`}>
          {status === "ok" && <CheckCircle2 className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />}
          {status === "error" && <XCircle className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />}
          <span>{value}</span>
        </div>
        {hint && <p className="mt-1 text-[11px] leading-4 text-text-muted">{hint}</p>}
      </div>
    </div>
  );
}

function MetricBar({
  label,
  value,
  percentage,
  color = "claw",
  bordered = false,
}: {
  label: string;
  value: string;
  percentage: number;
  color?: string;
  bordered?: boolean;
}) {
  return (
    <div className={`min-w-0 px-4 py-3 ${
      bordered
        ? "border-t border-border-subtle sm:border-t-0 sm:border-l"
        : "border-b border-border-subtle sm:border-b-0"
    }`}>
      <div className="flex items-baseline justify-between gap-3">
        <span className="ui-label">{label}</span>
        <span className="font-mono text-sm tabular-nums text-text-primary">{value}</span>
      </div>
      <div className="mt-2 h-1 overflow-hidden bg-surface-inset">
        <div
          className={`motion-progress h-full ${
            color === "red" ? "bg-[oklch(var(--state-danger))]" : "bg-claw-500"
          }`}
          style={{ transform: `scaleX(${Math.min(percentage, 100) / 100})` }}
        />
      </div>
    </div>
  );
}
