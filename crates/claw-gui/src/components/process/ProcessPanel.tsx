import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { CircleHelp, CircleStop, ShieldAlert, ShieldCheck, Wifi, WifiOff } from "lucide-react";
import { isTauriRuntimeAvailable, isTerminalRunState, useAppStore, type RunLifecycleState, type RunSnapshot } from "../../store/appStore";
import { useI18n, type TranslationKey } from "@/i18n";
import type { RobotDiagnostics, RobotOperatingState } from "@/types/api";

const runStateLabels: Record<RunLifecycleState, TranslationKey> = {
  accepted: "panel.runStatusAccepted",
  running: "panel.runStatusRunning",
  waiting_confirmation: "panel.runStatusWaitingConfirmation",
  recovery_required: "panel.runStatusRecoveryRequired",
  cancelling: "panel.runStatusCancelling",
  cancelled: "panel.runStatusCancelled",
  completed_pending_ack: "panel.runStatusCompletedPendingAck",
  completed: "panel.runStatusCompleted",
  failed: "panel.runStatusFailed",
};

const robotStateLabels: Record<RobotOperatingState, TranslationKey> = {
  disconnected: "panel.robotStateDisconnected",
  safe_stopped: "panel.robotStateSafeStopped",
  ready: "panel.robotStateReady",
  armed: "panel.robotStateArmed",
  executing: "panel.robotStateExecuting",
  protective_stopped: "panel.robotStateProtectiveStopped",
  emergency_stopped: "panel.robotStateEmergencyStopped",
  recovery_required: "panel.robotStateRecoveryRequired",
};

function robotStateClass(state: RobotOperatingState | null | undefined): string {
  if (state === "emergency_stopped" || state === "recovery_required") return "text-danger-500";
  if (state === "protective_stopped") return "text-warning-500";
  if (state === "safe_stopped" || state === "ready" || state === "armed") return "text-success-500";
  return "text-claw-400";
}

type ProtectiveStopStatus = "requested" | "accepted" | "safe_state";

/**
 * The current runtime returns a generic ExecutionResult. RobotTool places
 * device acknowledgement details in its bounded JSON output, so the outer
 * execution state must never be mistaken for a device ACK.
 */
interface ProtectiveStopExecutionResult {
  state?: string | null;
  output?: string | null;
  error?: string | null;
}

type ProtectiveStopAckPayload = Record<string, unknown>;

const MAX_PROTECTIVE_STOP_OUTPUT_CHARS = 16 * 1024;

function normalizeProtectiveStopState(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const normalized = value.trim().toLowerCase().replace(/[\s_-]/g, "");
  return normalized || null;
}

function isRecord(value: unknown): value is ProtectiveStopAckPayload {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function parseProtectiveStopOutput(output: unknown): ProtectiveStopAckPayload | null {
  if (typeof output !== "string") return null;
  const boundedOutput = output.length > MAX_PROTECTIVE_STOP_OUTPUT_CHARS
    ? output.slice(0, MAX_PROTECTIVE_STOP_OUTPUT_CHARS)
    : output;
  try {
    const parsed: unknown = JSON.parse(boundedOutput);
    return isRecord(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

function explicitProtectiveStopState(result: ProtectiveStopExecutionResult): string | null {
  const payload = parseProtectiveStopOutput(result.output);
  if (!payload) return null;

  const nestedAck = isRecord(payload.device_ack) ? payload.device_ack.state : payload.device_ack;
  const values = [
    payload.ack_stage,
    payload.ack_state,
    payload.device_ack_state,
    nestedAck,
    payload.application_status,
    payload.safe_state,
  ].map(normalizeProtectiveStopState);
  const hasUnconfirmedValue = values.some((state) => [
    "unconfirmed",
    "unknown",
    "pending",
    "received",
    "requested",
  ].includes(state ?? ""));
  if (payload.safe_state_confirmed === false || hasUnconfirmedValue) return "unconfirmed";

  const hasSafeState = payload.ack_stage === "safe_state"
    && payload.safe_state_confirmed === true;
  if (hasSafeState) return "safestate";
  if (values.some((state) => state === "accepted")) return "accepted";
  return null;
}

function protectiveStopFailureState(result: ProtectiveStopExecutionResult): string | null {
  return normalizeProtectiveStopState(result.state);
}

function isProtectiveStopFailure(state: string | null): boolean {
  return ["failed", "timedout", "denied", "cancelled"].includes(state ?? "");
}

function protectiveStopErrorMessage(error: unknown): string {
  const message = error instanceof Error
    ? error.message
    : typeof error === "string"
      ? error
      : "Protective stop request failed";
  const trimmed = message.trim();
  if (!trimmed) return "Protective stop request failed";
  return trimmed.length > 240 ? `${trimmed.slice(0, 240)}…` : trimmed;
}

export function RobotSafetyCard({ robot }: { robot: RobotDiagnostics }) {
  const { t, formatTime } = useI18n();
  const [stopRequestPending, setStopRequestPending] = useState(false);
  const [stopStatus, setStopStatus] = useState<ProtectiveStopStatus | null>(null);
  const [stopError, setStopError] = useState<string | null>(null);
  const stopRequestInFlight = useRef(false);
  const connection = robot.connection_state ?? robot.connection;
  const isConnected = connection === "connected" || robot.connected === true;
  const isDisconnected = connection === "disconnected" || robot.connected === false;
  const connectionLabel = isConnected
    ? t("panel.robotConnected")
    : isDisconnected
      ? t("panel.robotDisconnected")
      : t("panel.robotUnavailable");
  const ConnectionIcon = isConnected ? Wifi : isDisconnected ? WifiOff : CircleHelp;
  const modeLabel = robot.assurance_mode === "guarded"
    ? t("panel.robotModeGuarded")
    : robot.assurance_mode === "legacy"
      ? t("panel.robotModeLegacy")
      : t("panel.robotUnavailable");
  const telemetryLabel = robot.telemetry_fresh === true
    ? t("panel.robotTelemetryFresh")
    : robot.telemetry_fresh === false
      ? t("panel.robotTelemetryStale")
      : t("panel.robotUnavailable");
  const telemetryAge = typeof robot.telemetry_age_ms === "number" && Number.isFinite(robot.telemetry_age_ms)
    ? t("panel.robotTelemetryAge", { value: Math.max(0, Math.round(robot.telemetry_age_ms)) })
    : null;
  const stateLabel = robot.operating_state && robotStateLabels[robot.operating_state]
    ? t(robotStateLabels[robot.operating_state])
    : t("panel.robotUnavailable");
  const stop = robot.last_protective_stop;
  const stopReason = robot.last_protective_stop_reason?.trim() || null;
  const stopLabel = stop === null && stopReason === null
    ? t("panel.robotNoRecentProtectiveStop")
    : stop && typeof stop === "object"
      ? [
          stop.reason?.trim() || null,
          stop.occurred_at && Number.isFinite(Date.parse(stop.occurred_at)) ? formatTime(stop.occurred_at) : null,
        ].filter((value): value is string => value !== null).join(" · ") || stopReason || t("panel.robotUnavailable")
      : stopReason || t("panel.robotUnavailable");

  const requestProtectiveStop = useCallback(async () => {
    if (stopRequestInFlight.current) return;
    if (!isTauriRuntimeAvailable()) {
      setStopStatus(null);
      setStopError(t("panel.robotStopRuntimeUnavailable"));
      return;
    }

    stopRequestInFlight.current = true;
    setStopRequestPending(true);
    setStopStatus(null);
    setStopError(null);
    try {
      const result = await invoke<ProtectiveStopExecutionResult>("execute_tool", {
        name: "robot_control",
        arguments: { action: "stop" },
      });
      const ackState = explicitProtectiveStopState(result);
      const outerState = protectiveStopFailureState(result);
      if (isProtectiveStopFailure(outerState)) {
        setStopError(protectiveStopErrorMessage(result.error));
      } else if (ackState === "safestate") {
        setStopStatus("safe_state");
      } else if (ackState === "accepted") {
        setStopStatus("accepted");
      } else {
        // A successful host dispatch, or an unconfirmed inner payload, is not
        // a device ACK. Keep this explicit and fail safe.
        setStopStatus("requested");
      }
    } catch (error) {
      setStopError(protectiveStopErrorMessage(error));
    } finally {
      stopRequestInFlight.current = false;
      setStopRequestPending(false);
    }
  }, [t]);

  const stopStatusLabel = stopStatus === "safe_state"
    ? t("panel.robotStopSafeStateConfirmed")
    : stopStatus === "accepted"
      ? t("panel.robotStopAcceptedWaiting")
      : stopStatus === "requested"
        ? t("panel.robotStopRequestedUnconfirmed")
        : null;
  const stopModeWarning = robot.assurance_mode === "guarded"
    ? t("panel.robotStopAckUnconfirmed")
    : t("panel.robotStopLegacyUnconfirmed");

  return (
    <section
      aria-labelledby="robot-safety-heading"
      className="overflow-hidden rounded-xl border border-border-primary bg-surface-secondary"
    >
      <div className="flex flex-wrap items-start justify-between gap-3 border-b border-border-primary px-4 py-3">
        <div className="flex min-w-0 items-center gap-2">
          <ShieldCheck className="h-4 w-4 shrink-0 text-claw-400" aria-hidden="true" />
          <h2 id="robot-safety-heading" className="text-sm font-semibold">{t("panel.robotSafety")}</h2>
        </div>
        <span className="rounded-full border border-border-primary px-2.5 py-1 text-[11px] text-text-secondary">
          {modeLabel}
        </span>
      </div>
      <dl className="grid gap-x-4 gap-y-3 p-4 text-xs sm:grid-cols-2 lg:grid-cols-4">
        <div className="min-w-0">
          <dt className="text-text-muted">{t("panel.robotAssuranceMode")}</dt>
          <dd className="mt-1 flex min-w-0 items-start gap-1.5 break-words font-medium text-text-secondary">
            {robot.assurance_mode === "guarded" ? <ShieldCheck className="mt-0.5 h-3.5 w-3.5 shrink-0 text-success-500" aria-hidden="true" /> : <ShieldAlert className="mt-0.5 h-3.5 w-3.5 shrink-0 text-warning-500" aria-hidden="true" />}
            <span>{modeLabel}</span>
          </dd>
        </div>
        <div className="min-w-0">
          <dt className="text-text-muted">{t("panel.robotConnection")}</dt>
          <dd className="mt-1 flex min-w-0 items-start gap-1.5 break-words font-medium text-text-secondary">
            <ConnectionIcon className="mt-0.5 h-3.5 w-3.5 shrink-0" aria-hidden="true" />
            <span>{connectionLabel}</span>
          </dd>
        </div>
        <div className="min-w-0">
          <dt className="text-text-muted">{t("panel.robotTelemetry")}</dt>
          <dd className="mt-1 break-words font-medium text-text-secondary">
            {telemetryLabel}{telemetryAge ? <span className="ml-1 text-text-muted">· {telemetryAge}</span> : null}
          </dd>
        </div>
        <div className="min-w-0">
          <dt className="text-text-muted">{t("panel.robotOperatingState")}</dt>
          <dd className={`mt-1 flex min-w-0 items-start gap-1.5 break-words font-medium ${robotStateClass(robot.operating_state)}`}>
            {robot.operating_state === "emergency_stopped" || robot.operating_state === "recovery_required" ? <ShieldAlert className="mt-0.5 h-3.5 w-3.5 shrink-0" aria-hidden="true" /> : <ShieldCheck className="mt-0.5 h-3.5 w-3.5 shrink-0" aria-hidden="true" />}
            <span>{stateLabel}</span>
          </dd>
        </div>
        <div className="min-w-0 sm:col-span-2 lg:col-span-4">
          <dt className="text-text-muted">{t("panel.robotLastProtectiveStop")}</dt>
          <dd className="mt-1 break-words text-text-secondary">{stopLabel}</dd>
        </div>
      </dl>
      <div className="border-t border-border-primary px-4 py-3">
        <div className="flex flex-wrap items-center gap-3">
          <button
            type="button"
            onClick={() => { void requestProtectiveStop(); }}
            disabled={stopRequestPending}
            aria-busy={stopRequestPending}
            className="inline-flex min-h-11 min-w-[12rem] items-center justify-center gap-2 rounded-lg border border-warning-500/50 px-3 py-2 text-xs font-medium text-warning-600 transition hover:bg-warning-500/10 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-warning-400 disabled:cursor-wait disabled:opacity-60 dark:text-warning-300 motion-reduce:transition-none"
          >
            <CircleStop className="h-4 w-4 shrink-0" aria-hidden="true" />
            {stopRequestPending ? t("panel.robotRequestingProtectiveStop") : t("panel.robotRequestProtectiveStop")}
          </button>
          <p className="text-xs text-text-muted">{stopModeWarning}</p>
        </div>
        {stopStatusLabel && (
          <p className="mt-2 text-xs text-text-secondary" role="status" aria-live="polite" aria-atomic="true">
            {stopStatusLabel}
          </p>
        )}
        {stopError && (
          <p className="mt-2 break-words text-xs text-danger-500" role="alert" aria-live="assertive">
            {t("panel.robotStopFailed", { error: stopError })}
          </p>
        )}
      </div>
      {robot.unavailable_reason && (
        <p className="border-t border-border-primary px-4 py-3 text-xs text-text-muted" role="status">
          {t("panel.robotUnavailableReason", { reason: robot.unavailable_reason })}
        </p>
      )}
    </section>
  );
}

export const ActiveRunCard = memo(function ActiveRunCard({ run }: { run: RunSnapshot }) {
  const { t } = useI18n();

  return (
    <article className="min-w-0 rounded-lg border border-border-primary bg-surface-tertiary p-3">
      <div className="flex items-start justify-between gap-3">
        <div className="min-w-0">
          <p className="truncate font-mono text-xs text-text-primary" title={run.run_id}>{run.run_id}</p>
          <p className="mt-1 text-xs text-text-secondary">{t(runStateLabels[run.state])}</p>
        </div>
        <span className="shrink-0 rounded-full border border-claw-400/30 px-2 py-1 text-[11px] text-claw-400">{t("panel.sequence", { value: run.sequence })}</span>
      </div>
      <dl className="mt-3 grid grid-cols-2 gap-x-3 gap-y-2 text-[11px]">
        <div className="min-w-0"><dt className="text-text-muted">{t("panel.agent")}</dt><dd className="truncate font-mono text-text-secondary" title={run.agent_id ?? undefined}>{run.agent_id ?? t("common.unavailable")}</dd></div>
        <div className="min-w-0"><dt className="text-text-muted">{t("panel.thread")}</dt><dd className="truncate font-mono text-text-secondary" title={run.thread_id}>{run.thread_id}</dd></div>
        <div className="min-w-0"><dt className="text-text-muted">{t("panel.request")}</dt><dd className="truncate font-mono text-text-secondary" title={run.request_id}>{run.request_id}</dd></div>
        <div className="min-w-0"><dt className="text-text-muted">{t("panel.snapshot")}</dt><dd className="truncate font-mono text-text-secondary" title={run.snapshot_fingerprint}>{run.snapshot_fingerprint}</dd></div>
      </dl>
    </article>
  );
});

export function ProcessPanel() {
  const tasks = useAppStore((state) => state.tasks);
  const tasksStatus = useAppStore((state) => state.tasksStatus);
  const tasksError = useAppStore((state) => state.tasksError);
  const systemHealth = useAppStore((state) => state.systemHealth);
  const systemHealthStatus = useAppStore((state) => state.systemHealthStatus);
  const systemHealthError = useAppStore((state) => state.systemHealthError);
  const runs = useAppStore((state) => state.runs);
  const runtimeLifecycleStatus = useAppStore((state) => state.runtimeLifecycleStatus);
  const runtimeLifecycleError = useAppStore((state) => state.runtimeLifecycleError);
  const loadTasks = useAppStore((state) => state.loadTasks);
  const loadSystemHealth = useAppStore((state) => state.loadSystemHealth);
  const loadRuntimeLifecycle = useAppStore((state) => state.loadRuntimeLifecycle);
  const { t } = useI18n();
  const refreshInFlight = useRef(false);

  const refresh = useCallback(async () => {
    if (refreshInFlight.current) return;
    refreshInFlight.current = true;
    try {
      const [healthResult, lifecycleResult] = await Promise.allSettled([
        loadSystemHealth(),
        loadRuntimeLifecycle(),
      ]);
      if (healthResult.status === "rejected") throw healthResult.reason;
      if (lifecycleResult.status === "rejected") throw lifecycleResult.reason;
    } finally {
      refreshInFlight.current = false;
    }
  }, [loadRuntimeLifecycle, loadSystemHealth]);

  const requestRefresh = useCallback(() => {
    void refresh().catch(() => undefined);
  }, [refresh]);

  useEffect(() => {
    let disposed = false;
    let windowFocused = true;
    let interval: ReturnType<typeof setInterval> | undefined;
    const runRefresh = () => {
      if (disposed) return;
      void refresh().catch(() => undefined);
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
    void loadTasks();
    runRefresh();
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
  }, [loadTasks, refresh]);

  const activeRuns = useMemo(
    () => Object.values(runs).filter((run) => !isTerminalRunState(run.state)),
    [runs],
  );

  return (
    <div className="h-full min-w-0 overflow-y-auto p-4 sm:p-6">
      <div className="mx-auto max-w-5xl space-y-6">
        <h1 className="text-xl font-semibold sm:text-2xl">{t("panel.processMonitor")}</h1>

        {systemHealthStatus === "unavailable" && (
          // Browser preview is a benign environment limitation, not a fault:
          // no alert role and no danger-coloured retry affordance.
          <div role="status" className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-border-primary bg-surface-secondary p-4 text-sm text-text-secondary">
            <p>{t("panel.runtimeHealthUnavailable")}</p>
          </div>
        )}
        {systemHealthStatus === "error" && (
          <div role="alert" className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-danger-500/30 bg-danger-500/10 p-4 text-sm text-danger-500">
            <p>{t("panel.runtimeHealthError", { error: systemHealthError ?? "" })}</p>
            <button
              type="button"
              onClick={requestRefresh}
              className="inline-flex min-h-11 shrink-0 items-center justify-center rounded-lg px-3 font-medium text-danger-600 underline decoration-transparent underline-offset-2 transition hover:decoration-current focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-danger-500 dark:text-danger-300"
            >
              {t("common.retry")}
            </button>
          </div>
        )}
        {systemHealth && (
          <>
          {/* This runtime reports no context/metrics projection; say so
              explicitly rather than leaving two dead metric cards. */}
          {(systemHealth.context == null || systemHealth.metrics == null) && (
            <p className="text-xs text-text-muted" role="status">{t("panel.projectionsUnavailable")}</p>
          )}
          <section aria-label={t("panel.systemHealth")} className="grid grid-cols-2 gap-3 lg:grid-cols-4 lg:gap-4">
            <div className="rounded-xl border border-border-primary bg-surface-secondary p-3 sm:p-4">
              <div className="mb-1 text-xs text-text-muted">{t("panel.agents")}</div>
              <div className="font-mono text-2xl tabular-nums">
                {systemHealth.agents.running}
                <span className="text-sm text-text-muted">/{systemHealth.agents.total}</span>
              </div>
            </div>
            <div className="rounded-xl border border-border-primary bg-surface-secondary p-3 sm:p-4">
              <div className="mb-1 text-xs text-text-muted">{t("panel.scheduler")}</div>
              <div className="font-mono text-2xl tabular-nums">
                {systemHealth.scheduler.used}
                <span className="text-sm text-text-muted">/{systemHealth.scheduler.capacity ?? "—"}</span>
              </div>
              {systemHealth.scheduler.closed && (
                <div className="mt-1 text-xs font-medium text-red-700 dark:text-red-300">{t("panel.closed")}</div>
              )}
            </div>
            <div className="rounded-xl border border-border-primary bg-surface-secondary p-3 sm:p-4">
              <div className="mb-1 text-xs text-text-muted">{t("panel.context")}</div>
              <div className="font-mono text-2xl tabular-nums">
                {systemHealth.context?.usagePercent == null ? t("common.unavailable") : `${systemHealth.context.usagePercent.toFixed(1)}%`}
              </div>
              {systemHealth.context?.usagePercent != null && <div
                role="progressbar"
                aria-label={t("panel.contextUsage")}
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={systemHealth.context.usagePercent}
                className="mt-2 h-1 w-full overflow-hidden rounded bg-surface-tertiary"
              >
                <div
                  className="h-full rounded bg-claw-500"
                  style={{ width: `${systemHealth.context.usagePercent}%` }}
                />
              </div>}
            </div>
            <div className="rounded-xl border border-border-primary bg-surface-secondary p-3 sm:p-4">
              <div className="mb-1 text-xs text-text-muted">{t("panel.errors")}</div>
              <div className="font-mono text-2xl tabular-nums">{systemHealth.metrics?.errorCount ?? t("common.unavailable")}</div>
              <div className="mt-1 text-xs text-text-muted">
                {systemHealth.metrics?.avgLatencyMs == null ? t("common.unavailable") : t("panel.avgLatency", { value: systemHealth.metrics.avgLatencyMs.toFixed(0) })}
              </div>
            </div>
          </section>
          </>
        )}
        {systemHealth?.robot && typeof systemHealth.robot === "object" && (
          <RobotSafetyCard robot={systemHealth.robot} />
        )}

        <section
          aria-labelledby="durable-activity-heading"
          className="overflow-hidden rounded-xl border border-border-primary bg-surface-secondary"
        >
          <div className="flex flex-wrap items-start justify-between gap-3 border-b border-border-primary px-4 py-3">
            <div>
              <h2 id="durable-activity-heading" className="text-sm font-semibold">
                {t("panel.durableActivity", { count: activeRuns.length })}
              </h2>
              <p className="mt-1 text-xs text-text-muted">{t("panel.durableActivityDescription")}</p>
            </div>
            {runtimeLifecycleStatus === "loading" && <span className="text-xs text-text-muted" role="status">{t("panel.loadingDurableRuns")}</span>}
          </div>
          {runtimeLifecycleStatus === "unavailable" ? (
            <p className="p-6 text-sm text-text-muted" role="status">{t("panel.runUnavailable")}</p>
          ) : runtimeLifecycleStatus === "error" ? (
            <div className="flex flex-wrap items-center justify-between gap-3 p-6 text-sm text-danger-500" role="alert">
              <p>{runtimeLifecycleError ?? t("panel.runLoadFailed")}</p>
              <button
                type="button"
                onClick={requestRefresh}
                className="inline-flex min-h-11 shrink-0 items-center justify-center rounded-lg px-3 font-medium underline decoration-transparent underline-offset-2 transition hover:decoration-current focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-danger-500"
              >
                {t("common.retry")}
              </button>
            </div>
          ) : activeRuns.length === 0 ? (
            <p className="p-6 text-center text-sm text-text-muted">{t("panel.noDurableActivity")}</p>
          ) : (
            <div className="grid gap-3 p-4 lg:grid-cols-2">
              {activeRuns.map((run) => (
                <ActiveRunCard key={run.run_id} run={run} />
              ))}
            </div>
          )}
        </section>

        <section
          aria-labelledby="tasks-heading"
          className="overflow-hidden rounded-xl border border-border-primary bg-surface-secondary"
        >
          <div className="border-b border-border-primary px-4 py-3">
            <h2 id="tasks-heading" className="text-sm font-semibold">
              {t("panel.tasks", { count: tasksStatus === "unavailable" ? t("common.unavailable") : tasks.length })}
            </h2>
          </div>
          <div
            role="region"
            aria-label={t("panel.taskTable")}
            tabIndex={0}
            className="max-h-[50vh] overflow-auto focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-claw-400"
          >
            {tasksStatus === "loading" ? (
              <div className="p-6 text-center text-sm text-text-muted" role="status">{t("panel.loadingTasks")}</div>
            ) : tasksStatus === "unavailable" ? (
              <div className="p-6 text-center text-sm text-text-muted" role="status">
                {t("panel.taskLedgerUnavailable")}
              </div>
            ) : tasksStatus === "error" ? (
              <div className="flex flex-wrap items-center justify-center gap-3 p-6 text-center text-sm text-danger-500" role="alert">
                <p>{tasksError}</p>
                <button
                  type="button"
                  onClick={() => void loadTasks().catch(() => undefined)}
                  className="inline-flex min-h-11 shrink-0 items-center justify-center rounded-lg px-3 font-medium underline decoration-transparent underline-offset-2 transition hover:decoration-current focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-danger-500"
                >
                  {t("common.retry")}
                </button>
              </div>
            ) : tasks.length === 0 ? (
              <div className="p-6 text-center text-sm text-text-muted">{t("panel.noActiveTasks")}</div>
            ) : (
              <table className="min-w-[44rem] w-full text-sm" aria-label={t("panel.activeTasks")}>
                <thead>
                  <tr className="border-b border-border-primary text-left text-xs text-text-muted">
                    <th className="px-4 py-2 font-medium">{t("panel.id")}</th>
                    <th className="px-4 py-2 font-medium">{t("panel.type")}</th>
                    <th className="px-4 py-2 font-medium">{t("panel.status")}</th>
                    <th className="px-4 py-2 font-medium">{t("panel.duration")}</th>
                    <th className="px-4 py-2 font-medium">{t("panel.description")}</th>
                  </tr>
                </thead>
                <tbody>
                  {tasks.map((task) => (
                    <tr
                      key={task.id}
                      className="border-b border-border-primary last:border-b-0 hover:bg-surface-hover"
                    >
                      <td className="px-4 py-2 font-mono text-xs text-text-secondary">
                        {task.id.slice(0, 8)}
                      </td>
                      <td className="px-4 py-2 text-text-secondary">{task.taskType}</td>
                      <td className="px-4 py-2">
                        <span className={`rounded px-2 py-0.5 text-xs font-medium ${
                          task.status === "completed" ? "bg-green-500/10 text-green-700 dark:text-green-300"
                          : task.status === "running" ? "bg-claw-500/10 text-claw-700 dark:text-claw-300"
                          : task.status === "failed" ? "bg-red-500/10 text-red-700 dark:text-red-300"
                          : "bg-surface-tertiary text-text-secondary"
                        }`}>{task.status}</span>
                      </td>
                      <td className="px-4 py-2 font-mono text-xs tabular-nums text-text-secondary">
                        {/* A projection without a measured duration must read as
                            unavailable, never as a synthesized `0ms`. */}
                        {task.durationMs == null ? t("common.unavailable") : t("panel.milliseconds", { value: task.durationMs })}
                      </td>
                      <td className="max-w-xs px-4 py-2 text-text-secondary" title={task.description}>
                        {task.description}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
          </div>
        </section>
      </div>
    </div>
  );
}
