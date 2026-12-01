import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { CheckCircle2, ChevronRight, CircleStop, Clock3, RefreshCw } from "lucide-react";
import { ProviderProjectionCard } from "@/components/provider/ProviderProjectionCard";
import { StateNotice } from "@/components/ui/StateNotice";
import { RuntimeUnavailableState } from "@/components/ui/RuntimeUnavailableState";
import { ProductGlyph } from "@/components/ProductGlyph";
import { isEccProjectionAtCap, isRunProjectionAtCap, isTerminalRunState, MAX_PROJECTED_ECC_CYCLES, MAX_PROJECTED_RUNS, requiresOperatorRunState, useAppStore, type EccCorrection, type EccCycleProjection, type EccReviewStatus, type EccSignal, type EccVerdict, type EccVerdictSource, type RunLifecycleState, type RunSnapshot } from "@/store/appStore";
import { useI18n, type TranslationKey } from "@/i18n";

const labels: Record<RunLifecycleState, TranslationKey> = {
  accepted: "panel.stateAccepted",
  running: "panel.stateRunning",
  waiting_confirmation: "panel.stateConfirmation",
  recovery_required: "panel.stateRecovery",
  cancelling: "panel.stateCancelling",
  cancelled: "panel.stateCancelled",
  completed_pending_ack: "panel.statePendingAck",
  completed: "panel.stateCompleted",
  failed: "panel.stateFailed",
};

function StateIcon({ state }: { state: RunLifecycleState }) {
  if (state === "recovery_required") return <ProductGlyph name="recovery" size={16} />;
  if (state === "waiting_confirmation") return <ProductGlyph name="confirmation" size={16} />;
  if (state === "completed") return <CheckCircle2 aria-hidden="true" className="h-4 w-4" />;
  if (state === "cancelled" || state === "failed") return <CircleStop aria-hidden="true" className="h-4 w-4" />;
  return <Clock3 aria-hidden="true" className="h-4 w-4" />;
}

/* State always reads as icon + text. The tone reinforces the label and never
   carries the meaning on its own. */
function stateClass(state: RunLifecycleState) {
  if (state === "recovery_required" || state === "failed") return "ui-state ui-state-danger";
  if (state === "waiting_confirmation" || state === "completed_pending_ack") return "ui-state ui-state-warning";
  if (state === "completed") return "ui-state ui-state-success";
  if (state === "cancelled") return "ui-state text-text-muted";
  return "ui-state text-accent-cyan";
}

const eccStageLabels: Record<EccCycleProjection["stage"], TranslationKey> = {
  observed: "panel.eccStageObserved",
  corrected: "panel.eccStageCorrected",
  verified: "panel.eccStageVerified",
  closed: "panel.eccStageClosed",
  escalated: "panel.eccStageEscalated",
};

const eccReviewLabels: Record<EccReviewStatus, TranslationKey> = {
  not_required: "panel.eccNotRequired",
  pending: "panel.eccReviewPending",
  approved: "panel.eccApproved",
  rejected: "panel.eccRejected",
};

const eccSignalLabels: Record<EccSignal, TranslationKey> = {
  reflection_issue: "panel.eccSignalReflectionIssue",
  tool_failure: "panel.eccSignalToolFailure",
  recovery_required: "panel.eccSignalRecoveryRequired",
  context_pressure: "panel.eccSignalContextPressure",
  environment_success: "panel.eccSignalEnvironmentSuccess",
  environment_failure: "panel.eccSignalEnvironmentFailure",
};

const eccVerdictLabels: Record<EccVerdict, TranslationKey> = {
  env_success: "panel.eccVerdictEnvSuccess",
  env_failure: "panel.eccVerdictEnvFailure",
  operator_success: "panel.eccVerdictOperatorSuccess",
  operator_failure: "panel.eccVerdictOperatorFailure",
};

const eccVerdictSourceLabels: Record<EccVerdictSource, TranslationKey> = {
  device_ack: "panel.eccVerdictSourceDeviceAck",
  tool_return: "panel.eccVerdictSourceToolReturn",
  operator: "panel.eccVerdictSourceOperator",
};

function eccCorrectionLabel(correction: EccCorrection, t: (key: TranslationKey, values?: Record<string, string | number>) => string) {
  if (correction.type === "tighten_context") {
    return t("panel.eccCorrectionTightenContext", { value: correction.target_tokens });
  }
  if (correction.type === "require_human_recovery") return t("panel.eccCorrectionHumanRecovery");
  return t("panel.eccCorrectionReviewCandidate");
}

type RunAction = "cancel" | "confirmation" | "acknowledge";
type ActionDetail = { label: string; value: string };

function robotActionDetails(
  pending: NonNullable<RunSnapshot["pending_action"]>,
  t: (key: TranslationKey, values?: Record<string, string | number>) => string,
  formatTime: (value: string | number | Date) => string,
): ActionDetail[] {
  // Older payloads contain only the required action summary. Additive robot
  // fields are rendered only when the runtime supplied them.
  const details = { ...pending, ...(pending.robot ?? {}) };
  const rows: ActionDetail[] = [];
  const hasText = (value: string | null | undefined): value is string => Boolean(value?.trim());
  const hasNumber = (value: number | null | undefined): value is number => typeof value === "number" && Number.isFinite(value);

  if (hasText(details.device_id)) rows.push({ label: t("panel.robotDevice"), value: details.device_id });
  if (details.assurance_mode === "legacy") {
    rows.push({ label: t("panel.robotAssuranceMode"), value: t("panel.robotModeLegacy") });
  } else if (details.assurance_mode === "guarded") {
    rows.push({ label: t("panel.robotAssuranceMode"), value: t("panel.robotModeGuarded") });
  }
  if (hasText(details.action_summary)) rows.push({ label: t("panel.robotActionSummary"), value: details.action_summary });
  if (hasNumber(details.speed_mm_s)) rows.push({ label: t("panel.robotLinearSpeed"), value: details.speed_mm_s + " mm/s" });
  if (hasNumber(details.angular_speed_mdeg_s)) rows.push({ label: t("panel.robotAngularSpeed"), value: details.angular_speed_mdeg_s + " mdeg/s" });
  if (hasNumber(details.duration_ms)) rows.push({ label: t("panel.robotDuration"), value: details.duration_ms + " ms" });
  if (hasNumber(details.estimated_stop_distance_mm)) {
    rows.push({ label: t("panel.robotEstimatedStopDistance"), value: details.estimated_stop_distance_mm + " mm" });
  }
  if (details.safety_envelope) {
    const envelope = details.safety_envelope;
    const limits = [
      hasNumber(envelope.max_linear_mm_s) ? envelope.max_linear_mm_s + " mm/s" : null,
      hasNumber(envelope.max_angular_speed_mdeg_s) ? envelope.max_angular_speed_mdeg_s + " mdeg/s" : null,
      hasNumber(envelope.max_duration_ms) ? envelope.max_duration_ms + " ms" : null,
      hasNumber(envelope.min_clearance_mm) ? envelope.min_clearance_mm + " mm clearance" : null,
    ].filter((value): value is string => value !== null);
    if (limits.length > 0) rows.push({ label: t("panel.robotSafetyEnvelope"), value: limits.join(" · ") });
  }
  if (hasText(details.expires_at) && Number.isFinite(Date.parse(details.expires_at))) {
    rows.push({ label: t("panel.robotExpires"), value: formatTime(details.expires_at) });
  }
  if (hasText(details.action_fingerprint)) {
    rows.push({ label: t("panel.robotActionFingerprint"), value: details.action_fingerprint });
  }
  return rows;
}

const RunRow = memo(function RunRow({ run, ecc }: { run: RunSnapshot; ecc: EccCycleProjection | undefined }) {
  const cancelRun = useAppStore((state) => state.cancelRun);
  const resumeRun = useAppStore((state) => state.resumeRun);
  const acknowledgeRun = useAppStore((state) => state.acknowledgeRun);
  const reviewEccCycle = useAppStore((state) => state.reviewEccCycle);
  const adjudicateEccCycle = useAppStore((state) => state.adjudicateEccCycle);
  const [reviewing, setReviewing] = useState(false);
  const actionPending = useRef(false);
  const [reviewError, setReviewError] = useState<string | null>(null);
  const [actionBusy, setActionBusy] = useState<RunAction | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const { t, formatTime } = useI18n();
  const isActive = !isTerminalRunState(run.state);
  const canCancel = isActive;
  const pendingActionDetails = run.pending_action
    ? robotActionDetails(run.pending_action, t, formatTime)
    : [];
  const pendingAction = run.pending_action;
  const handleCancel = async () => {
    if (actionPending.current) return;
    actionPending.current = true;
    setActionError(null);
    setActionBusy("cancel");
    try {
      const approved = await confirm(
        t("panel.cancelRunConfirm", { run: run.run_id.slice(0, 12) }),
        { title: t("panel.cancelRun", { run: run.run_id.slice(0, 12) }), kind: "warning" },
      );
      if (approved) await cancelRun(run.run_id);
    } catch (error) {
      setActionError(String(error));
    } finally {
      actionPending.current = false;
      setActionBusy(null);
    }
  };
  const handleConfirmation = async () => {
    if (!run.pending_action || actionPending.current) return;
    actionPending.current = true;
    setActionError(null);
    setActionBusy("confirmation");
    try {
      const detailLines = robotActionDetails(run.pending_action, t, formatTime)
        .map((detail) => detail.label + ": " + detail.value)
        .join("\n");
      const approved = await confirm(
        run.pending_action.tool_name + "\n\n" + run.pending_action.reason + (detailLines ? "\n\n" + detailLines : "") + "\n\n" + t("panel.snapshot") + " " + run.snapshot_fingerprint + "\n" + t("panel.trace") + " " + run.trace_id,
        { title: t("panel.confirmRun", { run: run.run_id.slice(0, 12) }), kind: "warning" },
      );
      await resumeRun(run.run_id, approved);
    } catch (error) {
      setActionError(String(error));
    } finally {
      actionPending.current = false;
      setActionBusy(null);
    }
  };
  const handleAcknowledge = async () => {
    if (actionPending.current) return;
    actionPending.current = true;
    setActionError(null);
    setActionBusy("acknowledge");
    try {
      await acknowledgeRun(run.run_id);
    } catch (error) {
      setActionError(String(error));
    } finally {
      actionPending.current = false;
      setActionBusy(null);
    }
  };
  const handleReview = async (decision: "approve" | "reject") => {
    if (!ecc?.candidate_reference || ecc.review_status !== "pending" || actionPending.current) return;
    actionPending.current = true;
    setReviewing(true);
    setReviewError(null);
    try {
      const approved = await confirm(
        decision === "approve" ? t("panel.eccApproveConfirm") : t("panel.eccRejectConfirm"),
        { title: t(decision === "approve" ? "panel.eccApprove" : "panel.eccReject"), kind: "warning" },
      );
      if (!approved) return;
      await reviewEccCycle(ecc.cycle_id, decision);
    } catch (error) {
      setReviewError(String(error));
    } finally {
      actionPending.current = false;
      setReviewing(false);
    }
  };
  // Operator adjudication applies only where the environment could not decide.
  // It is never offered for a decided cycle, so a verdict cannot be rewritten.
  const canAdjudicate = Boolean(
    ecc && ecc.verdict === null && pendingAction && pendingAction.action_id.trim() !== "",
  );
  const handleAdjudicate = async (succeeded: boolean) => {
    if (!ecc || !pendingAction || ecc.verdict !== null || actionPending.current) return;
    actionPending.current = true;
    setReviewing(true);
    setReviewError(null);
    try {
      const confirmed = await confirm(
        succeeded ? t("panel.eccAdjudicateSuccessConfirm") : t("panel.eccAdjudicateFailureConfirm"),
        { title: t(succeeded ? "panel.eccAdjudicateSuccess" : "panel.eccAdjudicateFailure"), kind: "warning" },
      );
      if (!confirmed) return;
      await adjudicateEccCycle(ecc.cycle_id, {
        run_id: pendingAction.run_id || run.run_id,
        action_id: pendingAction.action_id,
        tool_name: pendingAction.tool_name,
        reason: pendingAction.reason,
      }, succeeded);
    } catch (error) {
      setReviewError(String(error));
    } finally {
      actionPending.current = false;
      setReviewing(false);
    }
  };
  return (
    <article
      className="ledger-row motion-list-item min-w-0 flex-col gap-2 p-3"
      aria-label={t("panel.runLabel", { run: run.run_id })}
    >
      <div className="flex w-full min-w-0 flex-wrap items-start justify-between gap-x-4 gap-y-2">
        <div className="min-w-0 flex-1">
          <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
            <span className={stateClass(run.state)}>
              <StateIcon state={run.state} />
              <span>{t(labels[run.state])}</span>
            </span>
            {isActive && <span className="gate-ticks text-claw-400" aria-hidden="true" />}
            <span className="ui-meta min-w-0 truncate" title={run.run_id}>{run.run_id}</span>
            <span className="ui-meta text-text-muted">{t("panel.sequence", { value: run.sequence })}</span>
          </div>
          <p className="mt-1 min-w-0 break-words text-xs text-text-secondary">
            {t("panel.thread")} <span className="font-mono">{run.thread_id.slice(0, 8)}</span> · {t("panel.agent")} <span className="font-mono">{run.agent_id ?? t("run.agentUnavailable")}</span>
          </p>
        </div>
        {/* Operator decisions are ordered by priority: confirm and acknowledge
            lead, cancel stays available last and destructive-flagged. */}
        <div className="flex flex-none items-center gap-2">
          {run.pending_action && run.state === "waiting_confirmation" && (
            <button
              type="button"
              disabled={actionBusy !== null || reviewing}
              className="ui-btn ui-btn-primary motion-press min-h-11 px-3 text-xs"
              onClick={() => void handleConfirmation()}
              aria-busy={actionBusy === "confirmation"}
            >
              {t("panel.reviewConfirmation")}
            </button>
          )}
          {run.ack_required && (
            <button
              type="button"
              disabled={actionBusy !== null || reviewing}
              className="ui-btn ui-btn-primary motion-press min-h-11 px-3 text-xs"
              onClick={() => void handleAcknowledge()}
              aria-busy={actionBusy === "acknowledge"}
            >
              {t("panel.acknowledge")}
            </button>
          )}
          {canCancel && (
            <button
              type="button"
              disabled={actionBusy !== null || reviewing}
              className="ui-btn ui-btn-danger motion-press min-h-11 min-w-11 flex-none px-2"
              onClick={() => void handleCancel()}
              aria-label={t("panel.cancelRun", { run: run.run_id })}
              aria-busy={actionBusy === "cancel"}
            >
              {actionBusy === "cancel"
                ? <RefreshCw className="h-4 w-4 animate-spin motion-reduce:animate-none" aria-hidden="true" />
                : <CircleStop className="h-4 w-4" aria-hidden="true" />}
            </button>
          )}
        </div>
      </div>
      {run.pending_action && (
        <div className="w-full min-w-0 border-l-2 border-warning-500/50 bg-warning-500/10 px-3 py-2 text-xs" role="status">
          <p className="min-w-0 break-words font-medium text-warning-500">{run.pending_action.tool_name}</p>
          <p className="mt-1 min-w-0 break-words text-text-secondary">{run.pending_action.reason}</p>
          {pendingActionDetails.length > 0 && (
            <dl className="mt-2 grid w-full gap-x-4 gap-y-1.5 sm:grid-cols-2">
              {pendingActionDetails.map((detail) => (
                <div key={detail.label} className="min-w-0">
                  <dt className="ui-label">{detail.label}</dt>
                  <dd className="break-words font-mono text-xs text-text-secondary">{detail.value}</dd>
                </div>
              ))}
            </dl>
          )}
          {run.state === "recovery_required" && (
            <p className="mt-2 font-medium text-danger-500">{t("panel.recoveryManualOnly")}</p>
          )}
        </div>
      )}
      {/* An operator wait without a durable pending action must read as
          explicitly unavailable rather than render a synthesized card. */}
      {requiresOperatorRunState(run.state) && !run.pending_action && (
        <p className="w-full min-w-0 break-words border-l-2 border-warning-500/50 bg-warning-500/10 px-3 py-2 text-xs text-warning-500" role="status">
          {t("panel.pendingActionUnavailable")}
        </p>
      )}
      {run.error && (
        <p className="w-full min-w-0 break-words border-l-2 border-danger-500/40 bg-danger-500/10 px-3 py-2 text-xs text-danger-500" role="alert">
          <span className="font-mono">{t("panel.errorCode", { value: run.error.code })}</span> {run.error.message}
          {run.error.retryable && <span className="ml-2">· {t("panel.retryable")}</span>}
        </p>
      )}
      {run.error?.audit_reference && (
        <p className="w-full break-all font-mono text-xs text-text-muted">
          {t("panel.audit", { value: run.error.audit_reference })}
        </p>
      )}
      {actionError && (
        <p className="w-full min-w-0 break-words border-l-2 border-danger-500/40 bg-danger-500/10 px-3 py-2 text-xs text-danger-500" role="alert">
          {t("panel.runActionFailed")}: {actionError}
        </p>
      )}
      <details className="group w-full min-w-0 border-t border-border-subtle pt-1">
        <summary className="flex min-h-11 cursor-pointer select-none items-center gap-1.5 text-text-muted transition-colors hover:text-text-secondary">
          <ChevronRight className="h-3.5 w-3.5 flex-none transition-transform group-open:rotate-90" aria-hidden="true" />
          <span className="ui-label">{run.ack_required ? t("panel.receiptPending") : t("panel.durableState")}</span>
        </summary>
        <div className="grid w-full min-w-0 gap-x-4 gap-y-1 pb-1 pt-1 sm:grid-cols-2">
          <p className="min-w-0 break-all font-mono text-xs text-text-muted" title={run.trace_id}>
            {t("panel.trace")} {run.trace_id}
          </p>
          <p className="min-w-0 break-all font-mono text-xs text-text-muted" title={run.snapshot_fingerprint}>
            {t("panel.snapshot")} {run.snapshot_fingerprint}
          </p>
          <p className="min-w-0 font-mono text-xs text-text-muted sm:col-span-2">{t("panel.request", { value: run.request_id.slice(0, 8) })}</p>
        </div>
      </details>
      {ecc && (
        <section className="w-full min-w-0 border-t border-border-subtle pt-2" aria-label={t("panel.ecc")}>
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="ui-label flex items-center gap-1.5 text-text-secondary"><ProductGlyph name="audit" size={14} />{t("panel.ecc")}</span>
            <span className="ui-meta text-text-muted">{t(eccStageLabels[ecc.stage])} · {t("panel.eccScore", { value: ecc.score })}</span>
          </div>
          <p className="mt-1 text-xs text-text-secondary">{t(eccReviewLabels[ecc.review_status])}</p>
          <p className="mt-1 text-xs text-text-secondary">
            <span className="font-medium text-text-primary">{t("panel.eccVerdict")}</span>{" "}
            {/* An undecided cycle is unknown, never success. */}
            {ecc.verdict === null
              ? t("panel.eccVerdictUnknown")
              : t(eccVerdictLabels[ecc.verdict]) + (ecc.verdict_source ? " · " + t(eccVerdictSourceLabels[ecc.verdict_source]) : "")}
          </p>
          {ecc.candidate_reference && (
            <p className="mt-1 break-all text-xs text-text-secondary">
              <span className="font-medium text-text-primary">{t("panel.eccCandidate")}</span>{" "}
              <span className="font-mono text-xs text-text-muted">{t("panel.eccCandidateReference", { value: ecc.candidate_reference })}</span>
            </p>
          )}
          {(ecc.signals.length > 0 || ecc.corrections.length > 0) && (
            <div className="mt-2 flex flex-wrap gap-1">
              {ecc.signals.map((signal) => <span key={signal} className="ui-badge">{t(eccSignalLabels[signal])}</span>)}
              {ecc.corrections.map((correction, index) => <span key={correction.type + "-" + index} className="ui-badge">{eccCorrectionLabel(correction, t)}</span>)}
            </div>
          )}
          <p className="mt-2 text-xs leading-5 text-text-muted">{t("panel.eccMetadataOnly")}</p>
          {ecc.review_status === "pending" && ecc.candidate_reference && (
            <div className="mt-2 flex flex-wrap gap-2">
              <button type="button" disabled={reviewing || actionBusy !== null} aria-busy={reviewing} onClick={() => void handleReview("approve")} className="ui-btn ui-btn-secondary motion-press min-h-11 px-3 text-xs font-medium text-success-500 disabled:cursor-wait disabled:opacity-50">
                {t("panel.eccApprove")}
              </button>
              <button type="button" disabled={reviewing || actionBusy !== null} aria-busy={reviewing} onClick={() => void handleReview("reject")} className="ui-btn ui-btn-danger motion-press min-h-11 px-3 text-xs disabled:cursor-wait disabled:opacity-50">
                {t("panel.eccReject")}
              </button>
            </div>
          )}
          {canAdjudicate && (
            <div className="mt-2 flex flex-wrap items-center gap-2">
              <span className="ui-label">{t("panel.eccAdjudicate")}</span>
              <button type="button" disabled={reviewing || actionBusy !== null} aria-busy={reviewing} onClick={() => void handleAdjudicate(true)} className="ui-btn ui-btn-secondary motion-press min-h-11 px-3 text-xs font-medium text-success-500 disabled:cursor-wait disabled:opacity-50">
                {t("panel.eccAdjudicateSuccess")}
              </button>
              <button type="button" disabled={reviewing || actionBusy !== null} aria-busy={reviewing} onClick={() => void handleAdjudicate(false)} className="ui-btn ui-btn-danger motion-press min-h-11 px-3 text-xs disabled:cursor-wait disabled:opacity-50">
                {t("panel.eccAdjudicateFailure")}
              </button>
            </div>
          )}
          {reviewError && <p className="mt-2 break-words text-xs text-danger-500" role="alert">{t("panel.eccReviewFailed")}: {reviewError}</p>}
        </section>
      )}
    </article>
  );
});

type RunFilter = "all" | "active" | "confirmations" | "recovery" | "ecc";
type RunFilterKey = Exclude<RunFilter, "all">;

export function RunCenterPanel() {
  const runs = useAppStore((state) => state.runs);
  const eccCycles = useAppStore((state) => state.eccCycles);
  const loadRuntimeLifecycle = useAppStore((state) => state.loadRuntimeLifecycle);
  const loadEccCycles = useAppStore((state) => state.loadEccCycles);
  const loadProviderProjection = useAppStore((state) => state.loadProviderProjection);
  const runtimeLifecycleStatus = useAppStore((state) => state.runtimeLifecycleStatus);
  const runtimeLifecycleError = useAppStore((state) => state.runtimeLifecycleError);
  const eccStatus = useAppStore((state) => state.eccStatus);
  const eccError = useAppStore((state) => state.eccError);
  const providerProjection = useAppStore((state) => state.providerProjection);
  const providerProjectionStatus = useAppStore((state) => state.providerProjectionStatus);
  const providerProjectionError = useAppStore((state) => state.providerProjectionError);
  const { t } = useI18n();
  const [refreshPending, setRefreshPending] = useState(false);
  const [runFilter, setRunFilter] = useState<RunFilter>("all");
  const refreshBusy = refreshPending || runtimeLifecycleStatus === "loading";
  const refreshRuns = useCallback(() => {
    setRefreshPending(true);
    void loadRuntimeLifecycle()
      .catch(() => undefined)
      .finally(() => setRefreshPending(false));
  }, [loadRuntimeLifecycle]);
  useEffect(() => {
    refreshRuns();
    void loadEccCycles();
    void loadProviderProjection();
  }, [loadEccCycles, loadProviderProjection, refreshRuns]);
  const { list, activeCount, confirmationCount, recoveryCount } = useMemo(() => {
    const list = Object.values(runs).sort((a, b) => b.sequence - a.sequence);
    let activeCount = 0;
    let confirmationCount = 0;
    let recoveryCount = 0;
    for (const run of list) {
      if (!isTerminalRunState(run.state)) activeCount += 1;
      if (run.state === "waiting_confirmation") confirmationCount += 1;
      if (run.recovery_required) recoveryCount += 1;
    }
    return { list, activeCount, confirmationCount, recoveryCount };
  }, [runs]);
  const { eccByRunId, pendingEccCount } = useMemo(() => {
    const index = new Map<string, EccCycleProjection>();
    let pendingEccCount = 0;
    for (const cycle of Object.values(eccCycles)) {
      if (!index.has(cycle.run_id)) index.set(cycle.run_id, cycle);
      if (cycle.review_status === "pending") pendingEccCount += 1;
    }
    return { eccByRunId: index, pendingEccCount };
  }, [eccCycles]);
  const eccLoading = eccStatus === "loading";
  const runsAtCap = isRunProjectionAtCap(runs);
  const eccAtCap = isEccProjectionAtCap(eccCycles);
  // Counters double as ledger filters. A filter is only selectable while it can
  // actually narrow the ledger, so no synthesized empty view is required.
  const filters: { key: RunFilterKey; count: number; label: string; match: (run: RunSnapshot) => boolean }[] = [
    { key: "active", count: activeCount, label: t("panel.active"), match: (run) => !isTerminalRunState(run.state) },
    { key: "confirmations", count: confirmationCount, label: t("panel.confirmations"), match: (run) => run.state === "waiting_confirmation" },
    { key: "recovery", count: recoveryCount, label: t("panel.recovery"), match: (run) => run.recovery_required },
    { key: "ecc", count: pendingEccCount, label: t("panel.eccReviewPendingCount"), match: (run) => (run.ecc ?? eccByRunId.get(run.run_id))?.review_status === "pending" },
  ];
  const selectedFilter = filters.find((filter) => filter.key === runFilter);
  const effectiveFilter: RunFilter = selectedFilter && list.some(selectedFilter.match) ? selectedFilter.key : "all";
  const effectiveMatch = effectiveFilter === "all" ? null : (filters.find((filter) => filter.key === effectiveFilter)?.match ?? null);
  const visibleRuns = effectiveMatch ? list.filter(effectiveMatch) : list;

  const runHeader = (
    <header className="page-head">
      <div className="min-w-0">
        <p className="page-eyebrow">{t("panel.runOperations")}</p>
        <h1 id="run-center-title" className="ui-title mt-0.5">{t("panel.runCenter")}</h1>
        <p className="mt-1 max-w-prose text-sm text-text-secondary">{t("panel.runDescription")}</p>
      </div>
      <button
        type="button"
        onClick={refreshRuns}
        disabled={refreshBusy}
        className="ui-icon-btn motion-press min-h-11 min-w-11 flex-none border border-border-primary disabled:cursor-wait"
        aria-label={t(refreshBusy ? "panel.refreshingRunCenter" : "panel.refreshRunCenter")}
        aria-busy={refreshBusy}
      >
        <RefreshCw className={"h-4 w-4 motion-reduce:animate-none" + (refreshBusy ? " animate-spin" : "")} aria-hidden="true" />
      </button>
    </header>
  );

  if (runtimeLifecycleStatus === "error" || runtimeLifecycleStatus === "unavailable") {
    return (
      <section className="flex min-h-0 flex-1 flex-col overflow-hidden" aria-labelledby="run-center-title">
        {runHeader}
        <RuntimeUnavailableState
          tone={runtimeLifecycleStatus === "error" ? "danger" : "warning"}
          code={runtimeLifecycleStatus === "error" ? "Error" : "Unavailable"}
          heading={runtimeLifecycleStatus === "unavailable" ? t("panel.runUnavailable") : t("panel.runLoadFailed")}
          description={t("panel.runDesktopRequired")}
          meta={runtimeLifecycleError ?? undefined}
          action={runtimeLifecycleStatus === "error" ? (
            <button
              type="button"
              onClick={refreshRuns}
              disabled={refreshBusy}
              className="ui-btn ui-btn-danger motion-press min-h-11 flex-none px-3 text-xs"
              aria-busy={refreshBusy}
            >
              {t("panel.retryRunCenter")}
            </button>
          ) : undefined}
        >
          <div className="mt-5 border-t border-border-subtle pt-3">
            <p className="ui-label">{t("panel.providerProjection")}</p>
            <p className="mt-1 text-xs leading-5 text-text-secondary">
              {providerProjectionStatus === "error"
                ? providerProjectionError ?? t("panel.providerProjectionNoData")
                : t("panel.providerProjectionUnavailable")}
            </p>
          </div>
        </RuntimeUnavailableState>
      </section>
    );
  }

  return (
    <section className="flex min-h-0 flex-1 flex-col overflow-hidden" aria-labelledby="run-center-title">
      {runHeader}
      <div className="min-h-0 flex-1 overflow-y-auto p-4 md:p-6">
        <div className="mb-4">
          <ProviderProjectionCard
            projection={providerProjection}
            status={providerProjectionStatus}
            error={providerProjectionError}
            onRetry={() => void loadProviderProjection()}
          />
        </div>
        {eccStatus === "error" && (
          <div className="mb-4">
            <StateNotice
              tone="danger"
              title={t("panel.eccLoadFailed")}
              description={eccError ?? undefined}
              action={(
                <button
                  type="button"
                  onClick={() => void loadEccCycles()}
                  disabled={eccLoading}
                  className="ui-btn ui-btn-danger motion-press min-h-11 flex-none px-3 text-xs"
                  aria-busy={eccLoading}
                >
                  {t("common.retry")}
                </button>
              )}
            />
          </div>
        )}
        {runtimeLifecycleStatus === "loading" && (
          <div className="ledger" role="status">
            <div className="ledger-head">
              <span className="gate-ticks text-claw-400" aria-hidden="true" />
              <span className="min-w-0 flex-1">{t("panel.loadingDurableRuns")}</span>
            </div>
            <div aria-hidden="true">
              <div className="ui-row p-3"><div className="ui-skeleton h-3 w-32" /><div className="ui-skeleton mt-2 h-3 w-56" /></div>
              <div className="ui-row p-3"><div className="ui-skeleton h-3 w-40" /><div className="ui-skeleton mt-2 h-3 w-48" /></div>
              <div className="ui-row p-3"><div className="ui-skeleton h-3 w-24" /><div className="ui-skeleton mt-2 h-3 w-64" /></div>
            </div>
          </div>
        )}
        {runtimeLifecycleStatus !== "loading" && (
          <>
            <div className="meter-band mb-3">
              {filters.map((filter) => {
                const selected = effectiveFilter === filter.key;
                const filterable = filter.count > 0 && list.some(filter.match);
                return (
                  <div key={filter.key} className="meter-cell">
                    <button
                      type="button"
                      aria-pressed={selected}
                      disabled={!filterable}
                      onClick={() => setRunFilter(selected ? "all" : filter.key)}
                      className={"ui-btn motion-press min-h-11 w-full justify-between gap-2 px-2 text-xs " + (selected ? "bg-surface-tertiary text-text-primary" : "text-text-secondary")}
                    >
                      <span className="font-mono text-xs tabular-nums">{filter.count} {filter.label}</span>
                      {selected && <span className="gate-ticks text-claw-400" aria-hidden="true" />}
                    </button>
                  </div>
                );
              })}
            </div>
            {/* Bounded projections must not silently under-report their counts. */}
            {(runsAtCap || eccAtCap) && (
              <p className="mb-3 text-xs text-text-muted" role="status">
                {runsAtCap && t("panel.runsTruncated", { shown: list.length, total: MAX_PROJECTED_RUNS })}
                {runsAtCap && eccAtCap ? " · " : null}
                {eccAtCap && t("panel.eccTruncated", { shown: Object.keys(eccCycles).length, total: MAX_PROJECTED_ECC_CYCLES })}
              </p>
            )}
            {list.length === 0 ? (
              <div className="ledger">
                <p className="ui-empty text-sm">{t("panel.noDurableRuns")}</p>
              </div>
            ) : (
              <div className="ledger">
                {visibleRuns.map((run) => <RunRow key={run.run_id} run={run} ecc={run.ecc ?? eccByRunId.get(run.run_id)} />)}
              </div>
            )}
          </>
        )}
      </div>
    </section>
  );
}
