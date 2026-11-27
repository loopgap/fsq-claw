import { useCallback, useEffect, useRef, useState } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { Archive, Pause, Play, Plus } from "lucide-react";
import { invoke } from "@tauri-apps/api/core";
import { isTauriRuntimeAvailable, useAppStore } from "@/store/appStore";
import type { ToolInfo } from "@/store/appStore";
import type { AgentToolProfile } from "@/types/api";
import { useI18n } from "@/i18n";
import { AgentTree } from "./AgentTree";
import { AgentCard } from "./AgentCard";
import { StateNotice } from "@/components/ui/StateNotice";
import { RuntimeUnavailableState } from "@/components/ui/RuntimeUnavailableState";

type AgentAction = "create" | "status" | "archive";
type ToolProfileCandidate = { proposalId: string; agentId: string; profile: AgentToolProfile };

const statusText: Record<string, string> = {
  running: "text-success-500",
  waiting: "text-warning-500",
  paused: "text-text-muted",
  archived: "text-text-muted",
  completed: "text-claw-500",
  failed: "text-danger-500",
  idle: "text-text-muted",
};

export function AgentsPanel() {
  const agents = useAppStore((state) => state.agents);
  const agentsStatus = useAppStore((state) => state.agentsStatus);
  const agentsError = useAppStore((state) => state.agentsError);
  const selectedAgentId = useAppStore((state) => state.selectedAgentId);
  const loadAgents = useAppStore((state) => state.loadAgents);
  const createAgent = useAppStore((state) => state.createAgent);
  const deleteAgent = useAppStore((state) => state.deleteAgent);
  const updateAgentStatus = useAppStore((state) => state.updateAgentStatus);
  const dispatchToAgent = useAppStore((state) => state.dispatchToAgent);
  const governanceProposals = useAppStore((state) => state.governanceProposals);
  const governanceStatus = useAppStore((state) => state.governanceStatus);
  const governanceError = useAppStore((state) => state.governanceError);
  const loadGovernanceProposals = useAppStore((state) => state.loadGovernanceProposals);
  const reviewGovernanceChange = useAppStore((state) => state.reviewGovernanceChange);
  const [showCreate, setShowCreate] = useState(false);
  const [newName, setNewName] = useState("");
  const [dispatchText, setDispatchText] = useState("");
  const [dispatching, setDispatching] = useState(false);
  const [dispatchError, setDispatchError] = useState<string | null>(null);
  const [agentActionError, setAgentActionError] = useState<string | null>(null);
  const [agentAction, setAgentAction] = useState<AgentAction | null>(null);
  const agentActionRef = useRef<AgentAction | null>(null);
  const [toolCatalog, setToolCatalog] = useState<ToolInfo[]>([]);
  const [toolProfile, setToolProfile] = useState<AgentToolProfile | null>(null);
  const [toolProfileStatus, setToolProfileStatus] = useState<"idle" | "loading" | "ready" | "unavailable" | "error" | "proposed" | "applied">("idle");
  const [toolProfileCandidate, setToolProfileCandidate] = useState<ToolProfileCandidate | null>(null);
  const [toolProfileError, setToolProfileError] = useState<string | null>(null);
  const [savingToolProfile, setSavingToolProfile] = useState(false);
  const toolProfileRequestRef = useRef(0);
  const toolProfileRevisionRef = useRef(0);
  const selectedAgentIdRef = useRef(selectedAgentId);
  selectedAgentIdRef.current = selectedAgentId;
  const { t } = useI18n();

  useEffect(() => {
    loadAgents();
  }, [loadAgents]);

  const loadToolProfile = useCallback(async () => {
    const requestId = ++toolProfileRequestRef.current;
    toolProfileRevisionRef.current += 1;
    setToolProfileCandidate(null);
    if (!selectedAgentId || !isTauriRuntimeAvailable()) {
      setToolCatalog([]);
      setToolProfile(null);
      setToolProfileStatus("unavailable");
      setToolProfileError(null);
      return;
    }
    setToolCatalog([]);
    setToolProfile(null);
    setToolProfileStatus("loading");
    setToolProfileError(null);
    try {
      const [catalog, profile] = await Promise.all([
        invoke<ToolInfo[]>("list_tools"),
        invoke<AgentToolProfile>("get_agent_tool_profile", { agentId: selectedAgentId }),
      ]);
      if (requestId !== toolProfileRequestRef.current || selectedAgentIdRef.current !== selectedAgentId) return;
      setToolCatalog(catalog);
      setToolProfile(profile);
      setToolProfileStatus("ready");
    } catch (error) {
      if (requestId !== toolProfileRequestRef.current || selectedAgentIdRef.current !== selectedAgentId) return;
      setToolProfileStatus("error");
      setToolProfileError(String(error));
    }
  }, [selectedAgentId]);

  useEffect(() => {
    void loadToolProfile();
    return () => {
      toolProfileRequestRef.current += 1;
    };
  }, [loadToolProfile]);

  const selected = agents.find((agent) => agent.id === selectedAgentId);
  const running = agents.filter((agent) => agent.status === "running").length;
  const unavailable = agentsStatus === "unavailable" || agentsStatus === "error";
  const contextUsage = selected?.maxContextTokens
    ? Math.min(Math.max((selected.contextTokens / selected.maxContextTokens) * 100, 0), 100)
    : 0;

  const visibleToolNames = new Set(
    (toolProfile?.enabled_tools ?? toolCatalog.map((tool) => tool.name))
      .filter((name) => !toolProfile?.disabled_tools.includes(name)),
  );
  const toolProfileProposal = toolProfileCandidate?.agentId === selectedAgentId
    ? governanceProposals.find((proposal) => proposal.proposal_id === toolProfileCandidate.proposalId
      && proposal.target === `agent:${toolProfileCandidate.agentId}/tool-profile`
      && (proposal.domain === "permission" || proposal.domain === "plugin"))
    : undefined;

  const beginAgentAction = (action: AgentAction) => {
    if (agentActionRef.current !== null) return false;
    agentActionRef.current = action;
    setAgentAction(action);
    setAgentActionError(null);
    return true;
  };

  const endAgentAction = (action: AgentAction) => {
    if (agentActionRef.current !== action) return;
    agentActionRef.current = null;
    setAgentAction(null);
  };

  const toggleTool = (toolName: string) => {
    if (!toolProfile || savingToolProfile) return;
    const next = new Set(visibleToolNames);
    if (next.has(toolName)) next.delete(toolName);
    else next.add(toolName);
    toolProfileRevisionRef.current += 1;
    setToolProfileCandidate(null);
    setToolProfile({
      ...toolProfile,
      enabled_tools: [...next].sort(),
      disabled_tools: [],
    });
    setToolProfileStatus("ready");
    setToolProfileError(null);
  };

  const saveToolProfile = async () => {
    if (!selected || !toolProfile || savingToolProfile || toolProfileCandidate) return;
    const saveAgentId = selected.id;
    const saveRevision = toolProfileRevisionRef.current;
    const requestId = toolProfileRequestRef.current;
    const draft = toolProfile;
    setSavingToolProfile(true);
    setToolProfileError(null);
    try {
      const accepted = await confirm(t("panel.toolProfileChangeConfirm", { name: selected.name }), {
        title: t("panel.toolProfileChangeTitle"),
        kind: "warning",
      });
      if (!accepted) return;
      if (selectedAgentIdRef.current !== saveAgentId || toolProfileRevisionRef.current !== saveRevision
        || requestId !== toolProfileRequestRef.current) return;
      const proposal = await invoke<{ proposal_id: string }>("propose_agent_tool_profile", {
        agentId: saveAgentId,
        profile: draft,
        requestedBy: "desktop-agent-tools",
      });
      // Creating a proposal does not approve or apply the frozen draft.
      if (selectedAgentIdRef.current !== saveAgentId || toolProfileRevisionRef.current !== saveRevision
        || requestId !== toolProfileRequestRef.current) return;
      setToolProfileCandidate({ proposalId: proposal.proposal_id, agentId: saveAgentId, profile: draft });
      setToolProfileStatus("proposed");
      await loadGovernanceProposals();
    } catch (error) {
      if (selectedAgentIdRef.current !== saveAgentId || toolProfileRevisionRef.current !== saveRevision
        || requestId !== toolProfileRequestRef.current) return;
      setToolProfileStatus("error");
      setToolProfileError(String(error));
    } finally {
      setSavingToolProfile(false);
    }
  };

  const reviewToolProfile = async (decision: "approve" | "reject") => {
    const candidate = toolProfileCandidate;
    if (!candidate || !toolProfileProposal || toolProfileProposal.status !== "proposed"
      || savingToolProfile || governanceStatus !== "ready") return;
    const revision = toolProfileRevisionRef.current;
    const requestId = toolProfileRequestRef.current;
    setSavingToolProfile(true);
    setToolProfileError(null);
    try {
      const accepted = await confirm(t(decision === "approve" ? "panel.governanceApproveConfirm" : "panel.governanceRejectConfirm", {
        target: toolProfileProposal.target,
      }), { title: t("panel.governanceReview"), kind: "warning" });
      if (!accepted || selectedAgentIdRef.current !== candidate.agentId || toolProfileRevisionRef.current !== revision
        || requestId !== toolProfileRequestRef.current) return;
      await reviewGovernanceChange(candidate.proposalId, decision, "desktop-operator");
    } catch (error) {
      if (selectedAgentIdRef.current !== candidate.agentId || toolProfileRevisionRef.current !== revision
        || requestId !== toolProfileRequestRef.current) return;
      setToolProfileError(String(error));
    } finally {
      setSavingToolProfile(false);
    }
  };

  const applyToolProfile = async () => {
    const candidate = toolProfileCandidate;
    if (!candidate || !toolProfileProposal || savingToolProfile || governanceStatus !== "ready"
      || (toolProfileProposal.status !== "approved" && toolProfileProposal.status !== "applied")) return;
    const revision = toolProfileRevisionRef.current;
    const requestId = toolProfileRequestRef.current;
    setSavingToolProfile(true);
    setToolProfileError(null);
    try {
      const application = await invoke<AgentToolProfile>("apply_agent_tool_profile", {
        proposalId: candidate.proposalId,
        agentId: candidate.agentId,
        profile: candidate.profile,
      }).then(
        (profile) => ({ profile, error: null }),
        (error) => ({ profile: null, error: String(error) }),
      );
      // A lost reply still requires reading both durable projections.
      const [current] = await Promise.all([
        invoke<AgentToolProfile>("get_agent_tool_profile", { agentId: candidate.agentId }),
        loadGovernanceProposals(),
      ]);
      if (selectedAgentIdRef.current !== candidate.agentId || toolProfileRevisionRef.current !== revision
        || requestId !== toolProfileRequestRef.current) return;
      if (application.error !== null) throw new Error(application.error);
      const governance = useAppStore.getState();
      const receipt = governance.governanceProposals.find((proposal) => proposal.proposal_id === candidate.proposalId);
      if (governance.governanceStatus !== "ready" || receipt?.status !== "applied" || receipt.target !== `agent:${candidate.agentId}/tool-profile`
        || JSON.stringify(current) !== JSON.stringify(application.profile)) {
        throw new Error(t("panel.toolProfileUnconfirmed"));
      }
      setToolProfile(current);
      setToolProfileCandidate(null);
      setToolProfileStatus("applied");
    } catch (error) {
      if (selectedAgentIdRef.current !== candidate.agentId || toolProfileRevisionRef.current !== revision
        || requestId !== toolProfileRequestRef.current) return;
      setToolProfileError(String(error));
    } finally {
      setSavingToolProfile(false);
    }
  };

  const handleCreate = async () => {
    const trimmedName = newName.trim();
    if (!trimmedName || !beginAgentAction("create")) return;
    try {
      await createAgent(trimmedName);
      setNewName("");
      setShowCreate(false);
    } catch (error) {
      setAgentActionError(String(error));
    } finally {
      endAgentAction("create");
    }
  };

  const handleDispatch = async () => {
    if (!selected || !dispatchText.trim() || selected.status !== "running") return;
    setDispatching(true);
    setDispatchError(null);
    try {
      await dispatchToAgent(dispatchText, selected.id);
      setDispatchText("");
    } catch (error) {
      setDispatchError(String(error));
    } finally {
      setDispatching(false);
    }
  };

  const handleDelete = async () => {
    if (!selected || !beginAgentAction("archive")) return;
    try {
      const accepted = await confirm(t("panel.archiveAgentConfirm", { name: selected.name }), {
        title: t("panel.archiveAgent"),
        kind: "warning",
      });
      if (!accepted) return;
      await deleteAgent(selected.id);
    } catch (error) {
      setAgentActionError(String(error));
    } finally {
      endAgentAction("archive");
    }
  };

  const handleStatusChange = async (status: "running" | "paused" | "archived") => {
    if (!selected || selected.status === status) return;
    if (status === "archived") {
      await handleDelete();
      return;
    }
    if (!beginAgentAction("status")) return;
    try {
      await updateAgentStatus(selected.id, status);
    } catch (error) {
      setAgentActionError(String(error));
    } finally {
      endAgentAction("status");
    }
  };

  if (unavailable && agents.length === 0) {
    return (
      <section aria-label={t("panel.agentWorkspace")} className="flex h-full min-w-0 flex-col overflow-hidden">
        <header className="page-head">
          <div className="min-w-0">
            <p className="page-eyebrow">{t("nav.workspace")}</p>
            <h1 className="ui-title mt-0.5">{t("panel.agents")}</h1>
          </div>
        </header>
        <RuntimeUnavailableState
          tone={agentsStatus === "error" ? "danger" : "warning"}
          code={agentsStatus === "error" ? "Error" : "Unavailable"}
          heading={t("panel.agentUnavailable")}
          description={t("panel.openDesktopAgents")}
          meta={agentsError ?? undefined}
          action={agentsStatus === "error" ? (
            <button
              type="button"
              onClick={() => void loadAgents().catch(() => undefined)}
              className="ui-btn ui-btn-danger min-h-11 px-3 text-xs"
            >
              {t("common.retry")}
            </button>
          ) : undefined}
        />
      </section>
    );
  }

  return (
    <section
      aria-label={t("panel.agentWorkspace")}
      aria-busy={agentAction !== null}
      className="flex h-full min-w-0 flex-col overflow-hidden lg:flex-row"
    >
      <nav
        aria-label={t("panel.agentRegistry")}
        aria-busy={agentAction === "create"}
        className="flex max-h-[45%] w-full shrink-0 flex-col border-b border-border-primary bg-surface-sidebar lg:max-h-none lg:w-72 lg:border-b-0 lg:border-r"
      >
        <div className="shrink-0 border-b border-border-primary px-3 py-3">
          <p className="page-eyebrow">{t("nav.workspace")}</p>
          <div className="mt-1 flex flex-wrap items-center justify-between gap-2">
            <h1 className="text-xl font-semibold tracking-[-0.02em] text-text-primary">{t("panel.agents")}</h1>
            {!unavailable && (
              <button
                type="button"
                aria-expanded={showCreate}
                aria-controls="create-agent-form"
                disabled={agentAction !== null}
                onClick={() => setShowCreate((visible) => !visible)}
                className="ui-btn ui-btn-primary min-h-11 px-3 text-xs"
              >
                <Plus className="h-4 w-4" aria-hidden="true" />
                {t("panel.newAgent")}
              </button>
            )}
          </div>
          <p className="ui-label mt-1">
            {agentsStatus === "loading"
              ? t("common.loading")
              : unavailable
                ? t("panel.agentUnavailable")
                : t("panel.runningTotal", { running, total: agents.length })}
          </p>
        </div>

        {unavailable ? (
          <div className="m-3">
            <StateNotice
              tone={agentsStatus === "error" ? "danger" : "warning"}
              code={agentsStatus === "error" ? "Error" : "Unavailable"}
              title={t("panel.agentUnavailable")}
              description={t("panel.openDesktopAgents")}
              meta={agentsError ?? undefined}
              action={agentsStatus === "error" ? (
                <button
                  type="button"
                  onClick={() => void loadAgents().catch(() => undefined)}
                  className="ui-btn ui-btn-danger min-h-11 px-3 text-xs"
                >
                  {t("common.retry")}
                </button>
              ) : undefined}
            />
          </div>
        ) : showCreate && (
          <form
            id="create-agent-form"
            aria-busy={agentAction === "create"}
            className="shrink-0 space-y-3 border-b border-border-primary bg-surface-secondary p-3"
            onSubmit={(event) => {
              event.preventDefault();
              void handleCreate();
            }}
          >
            <div>
              <label htmlFor="agent-name" className="ui-label mb-1 block">
                {t("panel.agentName")}
              </label>
              <input
                id="agent-name"
                required
                value={newName}
                onChange={(event) => setNewName(event.target.value)}
                className="ui-field"
              />
            </div>
            <div className="flex gap-2">
              <button
                type="submit"
                disabled={agentAction !== null}
                className="ui-btn ui-btn-primary min-h-11 flex-1 px-3 text-sm"
              >
                {t("panel.createAgent")}
              </button>
              <button
                type="button"
                disabled={agentAction !== null}
                onClick={() => setShowCreate(false)}
                className="ui-btn ui-btn-secondary min-h-11 px-3 text-sm"
              >
                {t("panel.cancel")}
              </button>
            </div>
          </form>
        )}

        {!unavailable && (
          <div className="min-h-0 flex-1 overflow-y-auto p-2">
            {agentsStatus === "loading" && agents.length === 0 ? (
              <div role="status" className="ui-empty">
                <span aria-hidden="true" className="ui-skeleton block h-2 w-24" />
                <span className="text-sm">{t("common.loading")}</span>
              </div>
            ) : agents.length === 0 ? (
              <div className="ui-empty">
                <p className="text-sm">{t("panel.noAgents")}</p>
              </div>
            ) : (
              agents.map((agent) => <AgentCard key={agent.id} agent={agent} />)
            )}
          </div>
        )}
      </nav>

      <section
        aria-label={t("panel.agentDetails")}
        aria-busy={agentAction === "status" || agentAction === "archive"}
        className="min-h-0 min-w-0 flex-1 overflow-y-auto"
      >
        {agentActionError && (
          <div className="m-4 border border-danger-500/30 bg-danger-500/10 p-3 text-sm text-danger-500 sm:m-6" role="alert">
            {t("panel.agentActionFailed")}: {agentActionError}
          </div>
        )}
        {selected ? (
          <>
            <header className="flex flex-wrap items-start justify-between gap-3 border-b border-border-primary px-4 py-3 sm:px-6">
              <div className="min-w-0">
                <h2 className="break-words text-lg font-semibold text-text-primary">{selected.name}</h2>
                <span className="ui-state mt-1 text-text-secondary">
                  <span
                    aria-hidden="true"
                    className={`h-1.5 w-1.5 shrink-0 rounded-full bg-current ${statusText[selected.status] ?? "text-text-muted"}`}
                  />
                  <span className="capitalize">{selected.status}</span>
                </span>
              </div>
              <div className="flex flex-wrap gap-2">
                {selected.status === "running" ? (
                  <button
                    type="button"
                    disabled={agentAction !== null}
                    onClick={() => void handleStatusChange("paused")}
                    className="ui-btn min-h-11 border border-warning-500/30 px-3 text-sm text-warning-500 hover:bg-warning-500/10"
                  >
                    <Pause className="h-4 w-4" aria-hidden="true" />
                    {t("panel.pauseAgent")}
                  </button>
                ) : selected.status === "paused" ? (
                  <button
                    type="button"
                    disabled={agentAction !== null}
                    onClick={() => void handleStatusChange("running")}
                    className="ui-btn ui-btn-secondary min-h-11 px-3 text-sm text-success-500"
                  >
                    <Play className="h-4 w-4" aria-hidden="true" />
                    {t("panel.resumeAgent")}
                  </button>
                ) : null}
                {selected.status !== "archived" && (
                  <button
                    type="button"
                    disabled={agentAction !== null}
                    onClick={() => void handleStatusChange("archived")}
                    className="ui-btn min-h-11 border border-danger-500/30 px-3 text-sm text-danger-500 hover:bg-danger-500/10"
                  >
                    <Archive className="h-4 w-4" aria-hidden="true" />
                    {t("panel.archiveAgent")}
                  </button>
                )}
              </div>
            </header>

            <dl className="meter-band agent-meter m-4 sm:m-6">
              <div className="meter-cell">
                <dt className="ui-label">{t("panel.model")}</dt>
                <dd className="mt-1 break-words font-mono text-sm text-text-primary">{selected.model}</dd>
              </div>
              <div className="meter-cell">
                <dt className="ui-label">{t("panel.steps")}</dt>
                <dd className="mt-1 font-mono text-sm tabular-nums text-text-primary">
                  {selected.metricsAvailable === false ? t("common.unavailable") : selected.stepsCompleted}
                </dd>
              </div>
              <div className="meter-cell">
                <dt className="ui-label">{t("panel.context")}</dt>
                {selected.metricsAvailable === false ? (
                  <dd className="mt-1 text-sm text-text-muted">{t("common.unavailable")}</dd>
                ) : (
                  <>
                    <dd className="mt-1 whitespace-nowrap font-mono text-[13px] tabular-nums text-text-primary">
                      {selected.contextTokens.toLocaleString()} / {selected.maxContextTokens.toLocaleString()}
                    </dd>
                    <div
                      role="progressbar"
                      aria-label={t("panel.contextUsage")}
                      aria-valuemin={0}
                      aria-valuemax={100}
                      aria-valuenow={Math.round(contextUsage)}
                      className="mt-2 h-1 w-full overflow-hidden rounded bg-surface-inset text-claw-500"
                    >
                      <div className="h-full bg-current" style={{ width: `${contextUsage}%` }} />
                    </div>
                  </>
                )}
              </div>
              <div className="meter-cell">
                <dt className="ui-label">{t("panel.currentTask")}</dt>
                <dd className="mt-1 break-words text-sm text-text-primary">{selected.currentTask || t("panel.idle")}</dd>
              </div>
            </dl>

            <section className="border-t border-border-primary px-4 py-4 sm:px-6" aria-labelledby="agent-dispatch-title">
              <div className="mb-3 min-w-0">
                <h3 id="agent-dispatch-title" className="ui-label">
                  {t("panel.dispatchTask")}
                </h3>
                <p className="mt-1 max-w-2xl text-sm leading-6 text-text-secondary">
                  {t("panel.dispatchTaskDescription")}
                </p>
              </div>
              <textarea
                value={dispatchText}
                onChange={(event) => setDispatchText(event.target.value)}
                placeholder={t("panel.dispatchTaskPlaceholder")}
                disabled={selected.status !== "running" || dispatching}
                className="ui-field min-h-24 resize-y font-mono text-sm"
                aria-label={t("panel.dispatchTask")}
              />
              <div className="mt-3 flex flex-wrap items-center gap-3">
                <button
                  type="button"
                  onClick={() => void handleDispatch()}
                  disabled={!dispatchText.trim() || dispatching || selected.status !== "running"}
                  className="ui-btn ui-btn-primary min-h-11 px-4 text-sm"
                >
                  {dispatching ? t("panel.dispatchingTask") : t("panel.dispatchTask")}
                </button>
                {selected.status !== "running" && <span className="text-xs text-text-muted">{t("panel.dispatchRequiresRunning")}</span>}
              </div>
              {dispatchError && <p className="mt-2 break-words text-xs text-danger-500" role="alert">{t("panel.dispatchTaskFailed")}: {dispatchError}</p>}
            </section>

            <section className="border-t border-border-primary px-4 py-4 sm:px-6" aria-labelledby="agent-tool-profile-title">
              <div className="mb-3 flex flex-wrap items-start justify-between gap-3">
                <div className="min-w-0">
                  <h3 id="agent-tool-profile-title" className="ui-label">
                    {t("panel.toolProfile")}
                  </h3>
                  <p className="mt-1 max-w-2xl text-sm leading-6 text-text-secondary">
                    {t("panel.toolProfileDescription")}
                  </p>
                </div>
                {!toolProfileCandidate && (toolProfileStatus === "ready" || toolProfileStatus === "applied") ? (
                  <button
                    type="button"
                    onClick={() => void saveToolProfile()}
                    disabled={savingToolProfile}
                    className="ui-btn ui-btn-primary min-h-11 px-3 text-sm"
                  >
                    {savingToolProfile ? t("common.saving") : t("panel.toolProfileSave")}
                  </button>
                ) : null}
              </div>

              {(toolProfileStatus === "error" || toolProfileError !== null) && (
                <div className="mb-3">
                  <StateNotice
                    tone="danger"
                    title={toolProfileCandidate ? t("panel.toolProfileChangeFailed") : toolProfile && toolCatalog.length > 0 ? t("panel.toolProfileSaveFailed") : t("panel.toolProfileLoadFailed")}
                    meta={toolProfileError ?? undefined}
                    action={(
                      <button
                        type="button"
                        onClick={() => {
                          if (toolProfileCandidate) void loadGovernanceProposals();
                          else if (toolProfile && toolCatalog.length > 0) void saveToolProfile();
                          else void loadToolProfile();
                        }}
                        disabled={savingToolProfile}
                        className="ui-btn ui-btn-secondary min-h-11 px-3 text-xs"
                      >
                        {toolProfileCandidate ? t("panel.toolProfileRefresh") : toolProfile && toolCatalog.length > 0 ? t("panel.toolProfileSave") : t("common.retry")}
                      </button>
                    )}
                  />
                </div>
              )}

              {toolProfileStatus === "loading" ? (
                <div role="status" className="ui-empty border border-border-primary bg-surface-secondary">
                  <span aria-hidden="true" className="ui-skeleton block h-2 w-32" />
                  <span className="text-sm">{t("panel.toolProfileLoading")}</span>
                </div>
              ) : toolProfileStatus === "unavailable" ? (
                <StateNotice tone="warning" title={t("panel.toolProfileUnavailable")} />
              ) : toolProfile && toolCatalog.length > 0 ? (
                <fieldset disabled={savingToolProfile} aria-busy={savingToolProfile ? "true" : "false"}>
                  <legend className="sr-only">{t("panel.toolProfile")}</legend>
                  <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
                    <span className="ui-meta">
                      {t("panel.toolsVisibleCount", { visible: visibleToolNames.size, total: toolCatalog.length })}
                    </span>
                    <span className="ui-badge border-border-secondary text-success-500">
                      <span aria-hidden="true" className="h-1.5 w-1.5 rounded-full bg-current" />
                      {t("panel.coreProtected")}
                    </span>
                  </div>
                  <div className="ledger max-h-72 overflow-y-auto" role="group" aria-label={t("panel.toolProfile")}>
                    {toolCatalog.map((tool) => (
                      <label
                        key={tool.name}
                        className="flex min-h-11 cursor-pointer items-center gap-3 border-b border-border-subtle px-3 py-2 last:border-b-0 hover:bg-surface-hover motion-press has-[:focus-visible]:ring-2 has-[:focus-visible]:ring-claw-500/70"
                        title={tool.description}
                      >
                        <input
                          type="checkbox"
                          checked={visibleToolNames.has(tool.name)}
                          onChange={() => toggleTool(tool.name)}
                          className="h-4 w-4 shrink-0 accent-claw-600"
                        />
                        <span className="min-w-0 flex-1">
                          <span className="block truncate text-sm font-medium text-text-primary">{tool.name}</span>
                          <span className="block truncate font-mono text-xs text-text-muted">{tool.category}</span>
                        </span>
                        {tool.requiresConfirmation && <span className="shrink-0 text-xs text-warning-500">{t("panel.confirm")}</span>}
                      </label>
                    ))}
                  </div>
                </fieldset>
              ) : toolProfile ? (
                <p role="status" className="border border-border-primary bg-surface-secondary p-3 text-sm text-text-muted">
                  {t("panel.noTools")}
                </p>
              ) : null}

              {toolProfileCandidate?.agentId === selectedAgentId && (
                <section className="mt-3 space-y-3 border-t border-border-primary pt-3" aria-labelledby="tool-profile-review-title">
                  <h4 id="tool-profile-review-title" className="ui-label">{t("panel.governanceReview")}</h4>
                  <p className="text-sm text-text-secondary">{t("panel.governanceReviewDescription")}</p>
                  <p className="text-sm text-text-secondary">{t("panel.toolProfileApplyDescription")}</p>
                  {toolProfileProposal && (
                    <div className="space-y-1">
                      <p className="text-sm text-text-secondary" role="status" aria-live="polite">
                        {t("panel.toolProfileProposalStatus", { status: toolProfileProposal.status })}
                      </p>
                      <p className="break-all font-mono text-xs text-text-muted">{toolProfileProposal.after_fingerprint}</p>
                    </div>
                  )}
                  {governanceError && <p className="break-words text-sm text-danger-500" role="alert">{governanceError}</p>}
                  <div className="flex flex-wrap gap-2">
                    <button type="button" onClick={() => void loadGovernanceProposals()} disabled={savingToolProfile || governanceStatus === "loading"}
                      className="ui-btn ui-btn-secondary min-h-11 px-3 text-sm">
                      {governanceStatus === "loading" ? t("panel.governanceLoading") : t("panel.toolProfileRefresh")}
                    </button>
                    {toolProfileProposal?.status === "proposed" && (
                      <>
                        <button type="button" onClick={() => void reviewToolProfile("approve")} disabled={savingToolProfile || governanceStatus !== "ready"}
                          className="ui-btn ui-btn-secondary min-h-11 px-3 text-sm">{t("panel.governanceApprove")}</button>
                        <button type="button" onClick={() => void reviewToolProfile("reject")} disabled={savingToolProfile || governanceStatus !== "ready"}
                          className="ui-btn ui-btn-danger min-h-11 px-3 text-sm">{t("panel.governanceReject")}</button>
                      </>
                    )}
                    {(toolProfileProposal?.status === "approved" || toolProfileProposal?.status === "applied") && (
                      <button type="button" onClick={() => void applyToolProfile()} disabled={savingToolProfile || governanceStatus !== "ready"}
                        className="ui-btn ui-btn-primary min-h-11 px-3 text-sm">{t("panel.toolProfileApply")}</button>
                    )}
                  </div>
                </section>
              )}
              {toolProfileStatus === "applied" && (
                <p className="mt-3 text-sm text-success-500" role="status" aria-live="polite">{t("panel.toolProfileApplied")}</p>
              )}
            </section>

            {selected.childIds.length > 0 && (
              <div className="border-t border-border-primary px-4 py-4 sm:px-6">
                <h3 className="ui-label mb-2">{t("panel.agentHierarchy")}</h3>
                <AgentTree agents={agents} rootId={selected.id} />
              </div>
            )}
          </>
        ) : (
          <div className="flex min-h-full items-center justify-center p-6">
            <div className="empty-ledger w-full max-w-sm">
              <span className="empty-ledger-code">{unavailable ? "Unavailable" : "No selection"}</span>
              <p className="empty-ledger-title">{unavailable ? t("panel.detailsUnavailable") : t("panel.selectAgent")}</p>
            </div>
          </div>
        )}
      </section>
    </section>
  );
}
