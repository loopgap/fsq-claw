import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { confirm } from "@tauri-apps/plugin-dialog";
import { isTauriRuntimeAvailable, useAppStore } from "@/store/appStore";
import { useI18n, type TranslationKey } from "@/i18n";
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

interface DiagnosticsReport {
  status: string;
  provider_connected: boolean;
  memory_connected: boolean;
  config_loaded: boolean;
  uptime_seconds: number;
  metrics: {
    total_requests: number;
    total_tokens: number;
    avg_latency_ms: number;
    error_count: number;
  } | null;
  log_status?: {
    directory: string;
    retention_days: number;
    cleanup_interval_hours: number;
    queue_capacity: number;
    dropped_records: number;
    last_cleanup?: string | null;
    last_error?: string | null;
  };
  recovery?: {
    checkpoint: { available_manifests: number; latest_verified: boolean; latest_created_at?: string | null };
    memory: { available_manifests: number; latest_verified: boolean; latest_created_at?: string | null };
  } | null;
  issues: string[];
}

export function DebugPanel() {
  const { locale, t } = useI18n();
  const [diagnostics, setDiagnostics] = useState<DiagnosticsReport | null>(null);
  // `null` represents a request that has not produced a result yet. An empty
  // array is reserved for a successful response with no records, so the UI
  // never presents a pending request as a misleading empty state.
  const [logs, setLogs] = useState<any[] | null>(null);
  const [isRefreshing, setIsRefreshing] = useState(false);
  const [diagnosticsError, setDiagnosticsError] = useState<string | null>(null);
  const [logsError, setLogsError] = useState<string | null>(null);
  const refreshInFlight = useRef(false);
  const governanceProposals = useAppStore((state) => state.governanceProposals);
  const governanceStatus = useAppStore((state) => state.governanceStatus);
  const governanceError = useAppStore((state) => state.governanceError);
  const loadGovernanceProposals = useAppStore((state) => state.loadGovernanceProposals);
  const reviewGovernanceChange = useAppStore((state) => state.reviewGovernanceChange);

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
        invoke<DiagnosticsReport>("run_diagnostics"),
        invoke<any[]>("get_logs", { level: null, limit: 100 }),
      ]);
      if (diagnosticsResult.status === "fulfilled") {
        setDiagnostics(diagnosticsResult.value);
        setDiagnosticsError(null);
      } else {
        setDiagnosticsError(String(diagnosticsResult.reason));
      }
      if (logsResult.status === "fulfilled") {
        setLogs(logsResult.value);
        setLogsError(null);
      } else {
        setLogsError(String(logsResult.reason));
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
    <section className="glass-panel p-4" aria-labelledby="debug-recent-logs-title">
      <h2 id="debug-recent-logs-title" className="mb-3 flex items-center gap-2 text-sm font-medium text-text-secondary">
        <Clock className="h-4 w-4" />
        {t("panel.recentLogs")}
      </h2>
      <div className="min-w-0 max-h-96 space-y-1 overflow-y-auto">
        {logsError && (
          <div className="mb-3 rounded-lg border border-warning-500/30 bg-warning-500/10 p-3 text-xs text-text-secondary" role="alert">
            <div className="flex flex-wrap items-start justify-between gap-3">
              <div className="min-w-0 flex-1">
                <p className="font-medium text-warning-500">{t("panel.logsLoadFailed")}</p>
                <p className="mt-1 break-words">{logsError}</p>
              </div>
              <button
                type="button"
                onClick={() => void refresh()}
                disabled={isRefreshing}
                className="motion-press min-h-11 shrink-0 rounded-lg border border-warning-500/40 px-3 text-xs font-medium text-warning-500 hover:bg-warning-500/10 disabled:cursor-wait disabled:opacity-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400"
                aria-busy={isRefreshing}
              >
                {t("common.retry")}
              </button>
            </div>
          </div>
        )}
        {!logsError && logs?.length === 0 && (
          <p className="mt-3 text-sm text-text-secondary" role="status">
            {t("panel.logsEmpty")}
          </p>
        )}
        {logs?.map((log, index) => (
          <div
            key={index}
            className="flex min-w-0 items-start gap-3 rounded px-3 py-1.5 text-sm font-mono hover:bg-surface-hover"
          >
            <span className="shrink-0 whitespace-nowrap text-xs text-text-muted">
              {new Date(log.timestamp).toLocaleTimeString(locale)}
            </span>
            <span
              className={`shrink-0 rounded px-1.5 py-0.5 text-xs ${
                log.level === "error"
                  ? "bg-red-400/10 text-red-400"
                  : log.level === "warn"
                    ? "bg-yellow-400/10 text-yellow-400"
                    : "bg-claw-400/10 text-claw-400"
              }`}
            >
              {log.level}
            </span>
            <span className="min-w-0 flex-1 break-words text-text-primary">{log.message}</span>
          </div>
        ))}
      </div>
    </section>
  );

  if (!diagnostics) {
    return (
      <div className="flex h-full min-w-0 flex-col overflow-hidden">
        <header className="flex min-h-14 items-center justify-between gap-3 border-b border-border-primary bg-surface-secondary/50 px-4 py-3 sm:px-6">
          <div className="flex min-w-0 items-center gap-3">
            <Bug className="h-5 w-5 shrink-0 text-claw-400" />
            <h1 className="truncate text-lg font-semibold">{t("panel.debugTitle")}</h1>
          </div>
          <button
            type="button"
            onClick={() => void refresh(true)}
            disabled={isRefreshing}
            className="inline-flex min-h-11 min-w-11 items-center justify-center rounded-lg transition-colors hover:bg-surface-hover disabled:cursor-wait disabled:opacity-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400"
            aria-label={t("panel.refreshDiagnostics")}
            aria-busy={isRefreshing}
          >
            <RefreshCw className={`h-4 w-4 ${isRefreshing ? "animate-spin motion-reduce:animate-none" : ""}`} />
          </button>
        </header>
        <div className="flex-1 space-y-6 overflow-y-auto p-4 sm:p-6">
          <GovernanceReviewSection
            proposals={governanceProposals}
            status={governanceStatus}
            error={governanceError}
            onRetry={() => void loadGovernanceProposals()}
            onReview={reviewGovernanceChange}
            t={t}
          />
          <div className="mx-auto max-w-5xl rounded-xl border border-warning-500/30 bg-warning-500/10 p-4 text-sm text-text-secondary" role={diagnosticsError ? "alert" : "status"}>
            <p className="font-medium text-warning-500">{diagnosticsError ? t("panel.diagnosticsLoadFailed") : t("panel.loadingDiagnostics")}</p>
            {diagnosticsError && <p className="mt-1 break-words">{diagnosticsError}</p>}
            {diagnosticsError && (
              <button
                type="button"
                onClick={() => void refresh(true)}
                disabled={isRefreshing}
                className="motion-press mt-3 min-h-11 rounded-lg border border-warning-500/40 px-3 text-xs font-medium text-warning-500 hover:bg-warning-500/10 disabled:cursor-wait disabled:opacity-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400"
                aria-busy={isRefreshing}
              >
                {t("common.retry")}
              </button>
            )}
          </div>
          {logsSection}
        </div>
      </div>
    );
  }

  return (
    <div className="flex flex-col h-full overflow-hidden">
      {/* Header */}
      <header className="flex items-center justify-between px-6 py-3 border-b border-border-primary bg-surface-secondary/50">
        <div className="flex items-center gap-3">
          <Bug className="w-5 h-5 text-claw-400" />
          <h1 className="text-lg font-semibold">{t("panel.debugTitle")}</h1>
          {diagnostics && (
            <span
              className={`text-xs px-2 py-0.5 rounded-full ${
                diagnostics.status === "healthy"
                  ? "bg-green-400/10 text-green-400"
                  : "bg-yellow-400/10 text-yellow-400"
              }`}
            >
              {diagnostics.status}
            </span>
          )}
        </div>
        <button
          type="button"
          onClick={() => void refresh(true)}
          disabled={isRefreshing}
          className="inline-flex min-h-11 min-w-11 items-center justify-center rounded-lg transition-colors hover:bg-surface-hover disabled:cursor-wait disabled:opacity-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400"
          aria-label={t("panel.refreshDiagnostics")}
          aria-busy={isRefreshing}
        >
          <RefreshCw className={`w-4 h-4 ${isRefreshing ? "animate-spin motion-reduce:animate-none" : ""}`} />
        </button>
      </header>

      <div className="flex-1 overflow-y-auto p-6 space-y-6">
        <GovernanceReviewSection
          proposals={governanceProposals}
          status={governanceStatus}
          error={governanceError}
          onRetry={() => void loadGovernanceProposals()}
          onReview={reviewGovernanceChange}
          t={t}
        />
        {diagnosticsError && (
          <div className="rounded-xl border border-warning-500/30 bg-warning-500/10 p-4 text-sm text-text-secondary" role="alert">
            <div className="flex flex-wrap items-start justify-between gap-3">
              <div className="min-w-0 flex-1">
                <p className="font-medium text-warning-500">{t("panel.diagnosticsLoadFailed")}</p>
                <p className="mt-1 break-words text-xs">{diagnosticsError}</p>
              </div>
              <button
                type="button"
                onClick={() => void refresh(true)}
                disabled={isRefreshing}
                className="motion-press min-h-11 shrink-0 rounded-lg border border-warning-500/40 px-3 text-xs font-medium text-warning-500 hover:bg-warning-500/10 disabled:cursor-wait disabled:opacity-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400"
                aria-busy={isRefreshing}
              >
                {t("common.retry")}
              </button>
            </div>
          </div>
        )}
        {/* Status Cards */}
        <div className="grid grid-cols-2 lg:grid-cols-4 gap-4">
          <StatusCard
            icon={Zap}
            label={t("panel.provider")}
            value={diagnostics?.provider_connected ? t("panel.connected") : t("panel.disconnected")}
            status={diagnostics?.provider_connected ? "ok" : "error"}
          />
          <StatusCard
            icon={HardDrive}
            label={t("panel.memory")}
            value={diagnostics?.memory_connected ? t("panel.connected") : t("panel.disconnected")}
            status={diagnostics?.memory_connected ? "ok" : "error"}
          />
          <StatusCard
            icon={Activity}
            label={t("panel.requests")}
            value={diagnostics?.metrics ? String(diagnostics.metrics.total_requests) : t("common.unavailable")}
            status="neutral"
          />
          <StatusCard
            icon={Cpu}
            label={t("panel.tokens")}
            value={diagnostics?.metrics ? String(diagnostics.metrics.total_tokens) : t("common.unavailable")}
            status="neutral"
          />
        </div>

        <section className="grid gap-4 md:grid-cols-2" aria-label={t("panel.recovery")}>
          <div className="glass-panel min-w-0 p-4">
            <h2 className="mb-3 flex items-center gap-2 text-sm font-medium text-text-secondary">
              <HardDrive className="h-4 w-4" />
              {t("panel.recovery")}
            </h2>
            <div className="grid grid-cols-2 gap-3 text-sm">
              <div className="rounded-lg border border-border-primary p-3">
                <div className="text-xs text-text-muted">{t("panel.checkpoint")}</div>
                <div className="mt-1 flex items-center gap-2">
                  {diagnostics.recovery?.checkpoint.latest_verified ? <CheckCircle2 className="h-4 w-4 text-success-500" /> : <XCircle className="h-4 w-4 text-danger-500" />}
                  <span>{diagnostics.recovery?.checkpoint.latest_verified ? t("panel.connected") : t("common.unavailable")}</span>
                </div>
              </div>
              <div className="rounded-lg border border-border-primary p-3">
                <div className="text-xs text-text-muted">{t("panel.memoryBackup")}</div>
                <div className="mt-1 flex items-center gap-2">
                  {diagnostics.recovery?.memory.latest_verified ? <CheckCircle2 className="h-4 w-4 text-success-500" /> : <XCircle className="h-4 w-4 text-danger-500" />}
                  <span>{diagnostics.recovery?.memory.latest_verified ? t("panel.connected") : t("common.unavailable")}</span>
                </div>
              </div>
            </div>
          </div>
          <div className="glass-panel min-w-0 p-4">
            <h2 className="mb-3 flex items-center gap-2 text-sm font-medium text-text-secondary">
              <Clock className="h-4 w-4" />
              {t("panel.recentLogs")}
            </h2>
            <p className="break-words text-sm text-text-secondary">
              {t("panel.logPolicy", { days: diagnostics.log_status?.retention_days ?? 30, hours: diagnostics.log_status?.cleanup_interval_hours ?? 24 })}
            </p>
            <p className="mt-2 text-xs text-text-muted">
              {t("panel.logDropped", { count: diagnostics.log_status?.dropped_records ?? 0, path: diagnostics.log_status?.directory ?? t("common.unavailable") })}
            </p>
          </div>
        </section>

        {/* Issues */}
        {diagnostics && diagnostics.issues.length > 0 && (
          <div className="glass-panel p-4">
            <h3 className="text-sm font-medium text-yellow-400 flex items-center gap-2 mb-3">
              <AlertTriangle className="w-4 h-4" />
              {t("panel.issuesDetected")}
            </h3>
            <div className="space-y-2">
              {diagnostics.issues.map((issue, i) => (
                <div
                  key={i}
                  className="flex items-center gap-2 text-sm text-text-secondary bg-yellow-400/5 px-3 py-2 rounded-lg"
                >
                  <XCircle className="w-4 h-4 text-yellow-400 flex-shrink-0" />
                  {issue}
                </div>
              ))}
            </div>
          </div>
        )}

        {/* Metrics */}
        <div className="glass-panel p-4">
          <h3 className="text-sm font-medium text-text-secondary mb-4 flex items-center gap-2">
            <Activity className="w-4 h-4" />
            {t("panel.performanceMetrics")}
          </h3>
          <div className="grid grid-cols-2 gap-4">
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
            />
          </div>
        </div>

        {logsSection}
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
  t,
}: {
  proposals: import("@/store/appStore").GovernanceProposal[];
  status: import("@/store/appStore").ProjectionStatus;
  error: string | null;
  onRetry: () => void;
  onReview: (proposalId: string, decision: "approve" | "reject") => Promise<void>;
  t: (key: TranslationKey, params?: Record<string, string | number>) => string;
}) {
  const pending = proposals.filter((proposal) => proposal.status === "proposed");
  const canReview = status === "ready";
  if (status === "unavailable") return null;
  return (
    <section className="glass-panel border-warning-500/30 p-4" aria-labelledby="governance-review-title">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div>
          <h2 id="governance-review-title" className="text-sm font-semibold text-warning-500">{t("panel.governanceReview")}</h2>
          <p className="mt-1 text-xs text-text-muted">{t("panel.governanceReviewDescription")}</p>
        </div>
        <span className="rounded-full bg-warning-500/10 px-2 py-1 text-xs text-warning-500">
          {pending.length}
        </span>
      </div>
      {status === "loading" && <p className="mt-3 text-sm text-text-muted">{t("panel.governanceLoading")}</p>}
      {status === "error" && (
        <div className="mt-3 rounded-lg border border-warning-500/30 bg-warning-500/10 p-3 text-xs text-text-secondary" role="alert">
          <div className="flex flex-wrap items-start justify-between gap-3">
            <div className="min-w-0 flex-1">
              <p className="font-medium text-warning-500">{t("panel.governanceLoadFailed")}</p>
              {error && <p className="mt-1 break-words">{error}</p>}
            </div>
            <button
              type="button"
              onClick={onRetry}
              className="motion-press min-h-11 shrink-0 rounded-lg border border-warning-500/40 px-3 text-xs font-medium text-warning-500 hover:bg-warning-500/10 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400"
            >
              {t("common.retry")}
            </button>
          </div>
        </div>
      )}
      {status !== "loading" && status !== "error" && pending.length === 0 && (
        <p className="mt-3 text-sm text-text-secondary">{t("panel.governanceEmpty")}</p>
      )}
      <div className="mt-3 space-y-2">
        {pending.map((proposal) => (
          <div key={proposal.proposal_id} className="rounded-lg border border-border-primary bg-surface-secondary/60 p-3">
            <div className="flex min-w-0 flex-wrap items-start justify-between gap-3">
              <div className="min-w-0">
                <p className="text-sm font-medium">{proposal.domain} · {proposal.target}</p>
                <p className="mt-1 break-words text-xs text-text-muted">{proposal.summary}</p>
                <p className="mt-1 break-all font-mono text-[11px] text-text-muted">{proposal.after_fingerprint}</p>
              </div>
              <div className="flex shrink-0 gap-2">
                <button
                  type="button"
                  className="min-h-11 rounded-lg bg-claw-600 px-3 text-xs font-medium text-white hover:bg-claw-500 disabled:cursor-not-allowed disabled:opacity-50"
                  disabled={!canReview}
                  aria-disabled={!canReview}
                  onClick={async () => {
                    if (!canReview) return;
                    const accepted = await confirm(t("panel.governanceApproveConfirm", { target: proposal.target }), {
                      title: t("panel.governanceApprove"),
                      kind: "warning",
                    });
                    if (accepted) await onReview(proposal.proposal_id, "approve");
                  }}
                >
                  {t("panel.governanceApprove")}
                </button>
                <button
                  type="button"
                  className="min-h-11 rounded-lg border border-border-primary px-3 text-xs font-medium hover:bg-surface-hover disabled:cursor-not-allowed disabled:opacity-50"
                  disabled={!canReview}
                  aria-disabled={!canReview}
                  onClick={async () => {
                    if (!canReview) return;
                    const accepted = await confirm(t("panel.governanceRejectConfirm", { target: proposal.target }), {
                      title: t("panel.governanceReject"),
                      kind: "warning",
                    });
                    if (accepted) await onReview(proposal.proposal_id, "reject");
                  }}
                >
                  {t("panel.governanceReject")}
                </button>
              </div>
            </div>
          </div>
        ))}
      </div>
    </section>
  );
}

function StatusCard({
  icon: Icon,
  label,
  value,
  status,
}: {
  icon: typeof Bug;
  label: string;
  value: string;
  status: "ok" | "error" | "neutral";
}) {
  return (
    <div className="glass-panel p-4">
      <div className="flex items-center gap-2 mb-2">
        <Icon className="w-4 h-4 text-text-muted" />
        <span className="text-xs text-text-muted">{label}</span>
      </div>
      <div className="flex items-center gap-2">
        {status === "ok" && <CheckCircle2 className="w-4 h-4 text-green-400" />}
        {status === "error" && <XCircle className="w-4 h-4 text-red-400" />}
        <span className="text-lg font-semibold">{value}</span>
      </div>
    </div>
  );
}

function MetricBar({
  label,
  value,
  percentage,
  color = "claw",
}: {
  label: string;
  value: string;
  percentage: number;
  color?: string;
}) {
  return (
    <div>
      <div className="flex justify-between text-sm mb-1">
        <span className="text-text-muted">{label}</span>
        <span className="font-mono">{value}</span>
      </div>
      <div className="h-2 bg-surface-tertiary rounded-full overflow-hidden">
        <div
          className={`motion-progress h-full rounded-full ${
            color === "red" ? "bg-red-400" : "bg-claw-500"
          }`}
          style={{ transform: `scaleX(${Math.min(percentage, 100) / 100})` }}
        />
      </div>
    </div>
  );
}
