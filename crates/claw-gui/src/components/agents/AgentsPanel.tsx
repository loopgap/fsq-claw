import { useCallback, useEffect, useRef, useState } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { Archive, Bot, Pause, Play, Plus, Send } from "lucide-react";
import { invoke } from "@tauri-apps/api/core";
import { isTauriRuntimeAvailable, useAppStore } from "@/store/appStore";
import type { ToolInfo } from "@/store/appStore";
import type { AgentToolProfile } from "@/types/api";
import { useI18n } from "@/i18n";
import { AgentTree } from "./AgentTree";
import { AgentCard } from "./AgentCard";

type AgentAction = "create" | "status" | "archive";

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
  const [toolProfileStatus, setToolProfileStatus] = useState<"idle" | "loading" | "ready" | "unavailable" | "error" | "proposed">("idle");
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

  const visibleToolNames = toolProfile?.enabled_tools === null
    ? new Set(toolCatalog.map((tool) => tool.name).filter((name) => !toolProfile.disabled_tools.includes(name)))
    : new Set(toolProfile?.enabled_tools ?? []);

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
    setToolProfile({
      ...toolProfile,
      enabled_tools: [...next].sort(),
      disabled_tools: [],
    });
    setToolProfileStatus("ready");
    setToolProfileError(null);
  };

  const saveToolProfile = async () => {
    if (!selected || !toolProfile) return;
    const saveAgentId = selected.id;
    const saveRevision = toolProfileRevisionRef.current;
    const draft = toolProfile;
    setSavingToolProfile(true);
    setToolProfileError(null);
    try {
      const accepted = await confirm(t("panel.toolProfileChangeConfirm", { name: selected.name }), {
        title: t("panel.toolProfileChangeTitle"),
        kind: "warning",
      });
      if (!accepted) return;
      if (selectedAgentIdRef.current !== saveAgentId || toolProfileRevisionRef.current !== saveRevision) return;
      await invoke<{ proposal_id: string }>("propose_agent_tool_profile", {
        agentId: saveAgentId,
        profile: draft,
        requestedBy: "desktop-agent-tools",
      });
      // 上面的 confirm() 是操作员意图确认；治理审批是另一个环节，
      // 由人在治理面板上决定。这里只提案，不自行批准，也不应用。
      if (selectedAgentIdRef.current !== saveAgentId || toolProfileRevisionRef.current !== saveRevision) return;
      setToolProfileStatus("proposed");
    } catch (error) {
      if (selectedAgentIdRef.current !== saveAgentId || toolProfileRevisionRef.current !== saveRevision) return;
      setToolProfileStatus("error");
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

  return (
    <section
      aria-label={t("panel.agentWorkspace")}
      aria-busy={agentAction !== null}
      className="flex h-full min-w-0 flex-col overflow-hidden lg:flex-row"
    >
      <nav
        aria-label={t("panel.agentRegistry")}
        aria-busy={agentAction === "create"}
        className="flex max-h-[45%] w-full shrink-0 flex-col border-b border-border-primary lg:max-h-none lg:w-72 lg:border-b-0 lg:border-r"
      >
        <div className="shrink-0 border-b border-border-primary p-4">
          <div className="mb-2 flex items-center justify-between gap-3">
            <h1 className="flex items-center gap-2 text-lg font-semibold">
              <Bot className="h-5 w-5 text-claw-400" />
              {t("panel.agents")}
            </h1>
            {!unavailable && (
              <button
                type="button"
                aria-expanded={showCreate}
                aria-controls="create-agent-form"
                disabled={agentAction !== null}
                onClick={() => setShowCreate((visible) => !visible)}
                className="flex min-h-11 items-center gap-2 rounded-lg bg-claw-600 px-3 py-2 text-sm text-white transition-colors hover:bg-claw-500 disabled:cursor-not-allowed disabled:opacity-50"
              >
                <Plus className="h-4 w-4" />
                {t("panel.newAgent")}
              </button>
            )}
          </div>
          <p className="text-xs text-text-muted">
            {agentsStatus === "loading"
              ? t("common.loading")
              : unavailable
                ? t("panel.agentUnavailable")
                : t("panel.runningTotal", { running, total: agents.length })}
          </p>
        </div>

        {unavailable ? (
          <div className="m-3 rounded-xl border border-warning-500/30 bg-warning-500/10 p-4 text-sm text-text-secondary" role={agentsStatus === "error" ? "alert" : "status"}>
            <p className="font-medium text-warning-500">{t("panel.agentUnavailable")}</p>
            <p className="mt-1">{t("panel.openDesktopAgents")}</p>
            {agentsError && <p className="mt-2 break-words text-xs text-text-muted">{agentsError}</p>}
            {agentsStatus === "error" && (
              <button
                type="button"
                onClick={() => void loadAgents().catch(() => undefined)}
                className="motion-press mt-3 min-h-11 rounded-lg border border-warning-500/40 px-3 text-xs font-medium text-warning-500 hover:bg-warning-500/10 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400"
              >
                {t("common.retry")}
              </button>
            )}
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
              <label htmlFor="agent-name" className="mb-1 block text-sm text-text-secondary">
                {t("panel.agentName")}
              </label>
              <input
                id="agent-name"
                required
                value={newName}
                onChange={(event) => setNewName(event.target.value)}
                className="min-h-11 w-full rounded-lg border border-border-primary bg-surface-tertiary px-3 py-2 text-sm"
              />
            </div>
            <div className="flex gap-2">
              <button
                type="submit"
                disabled={agentAction !== null}
                className="min-h-11 flex-1 rounded-lg bg-claw-600 px-3 py-2 text-sm text-white transition-colors hover:bg-claw-500 disabled:cursor-not-allowed disabled:opacity-50"
              >
                {t("panel.createAgent")}
              </button>
              <button
                type="button"
                disabled={agentAction !== null}
                onClick={() => setShowCreate(false)}
                className="min-h-11 rounded-lg border border-border-primary px-3 py-2 text-sm transition-colors hover:bg-surface-hover disabled:cursor-not-allowed disabled:opacity-50"
              >
                {t("panel.cancel")}
              </button>
            </div>
          </form>
        )}

        {!unavailable && (
          <div className="min-h-0 flex-1 overflow-y-auto p-2">
            {agentsStatus === "loading" && agents.length === 0 ? (
              <p className="px-3 py-6 text-center text-sm text-text-muted" role="status">{t("common.loading")}</p>
            ) : agents.length === 0 ? (
              <p className="px-3 py-6 text-center text-sm text-text-muted">{t("panel.noAgents")}</p>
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
          <div className="m-4 break-words rounded-xl border border-danger-500/30 bg-danger-500/10 p-3 text-sm text-danger-500 sm:m-6" role="alert">
            {t("panel.agentActionFailed")}: {agentActionError}
          </div>
        )}
        {selected ? (
          <>
            <header className="flex flex-wrap items-start justify-between gap-3 border-b border-border-primary p-4 sm:p-6">
              <div className="min-w-0">
                <h2 className="break-words text-xl font-semibold">{selected.name}</h2>
                <span className="mt-2 inline-flex rounded bg-surface-tertiary px-2 py-1 text-xs capitalize text-text-secondary">
                  {selected.status}
                </span>
              </div>
              <div className="flex flex-wrap gap-2">
                {selected.status === "running" ? (
                  <button
                    type="button"
                    disabled={agentAction !== null}
                    onClick={() => void handleStatusChange("paused")}
                    className="flex min-h-11 items-center gap-2 rounded-lg border border-warning-500/40 px-3 py-2 text-sm text-warning-500 transition-colors hover:bg-warning-500/10 disabled:cursor-not-allowed disabled:opacity-50 dark:text-warning-300"
                  >
                    <Pause className="h-4 w-4" aria-hidden="true" />
                    {t("panel.pauseAgent")}
                  </button>
                ) : selected.status === "paused" ? (
                  <button
                    type="button"
                    disabled={agentAction !== null}
                    onClick={() => void handleStatusChange("running")}
                    className="flex min-h-11 items-center gap-2 rounded-lg border border-success-500/40 px-3 py-2 text-sm text-success-500 transition-colors hover:bg-success-500/10 disabled:cursor-not-allowed disabled:opacity-50 dark:text-success-300"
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
                    className="flex min-h-11 items-center gap-2 rounded-lg border border-danger-500/30 px-3 py-2 text-sm text-danger-500 transition-colors hover:bg-danger-500/10 disabled:cursor-not-allowed disabled:opacity-50 dark:text-danger-300"
                  >
                    <Archive className="h-4 w-4" aria-hidden="true" />
                    {t("panel.archiveAgent")}
                  </button>
                )}
              </div>
            </header>

            <dl className="grid grid-cols-1 gap-3 p-4 sm:grid-cols-2 sm:p-6">
              <div className="rounded-lg bg-surface-tertiary p-3">
                <dt className="mb-1 text-xs text-text-muted">{t("panel.model")}</dt>
                <dd className="break-words font-mono text-sm">{selected.model}</dd>
              </div>
              <div className="rounded-lg bg-surface-tertiary p-3">
                <dt className="mb-1 text-xs text-text-muted">{t("panel.steps")}</dt>
                <dd className="font-mono text-sm tabular-nums">
                  {selected.metricsAvailable === false ? t("common.unavailable") : selected.stepsCompleted}
                </dd>
              </div>
              <div className="rounded-lg bg-surface-tertiary p-3">
                <dt className="mb-1 text-xs text-text-muted">{t("panel.context")}</dt>
                {selected.metricsAvailable === false ? (
                  <dd className="text-sm text-text-muted">{t("common.unavailable")}</dd>
                ) : (
                  <>
                    <dd className="font-mono text-sm tabular-nums">
                      {selected.contextTokens.toLocaleString()} / {selected.maxContextTokens.toLocaleString()}
                    </dd>
                    <div
                      role="progressbar"
                      aria-label={t("panel.contextUsage")}
                      aria-valuemin={0}
                      aria-valuemax={100}
                      aria-valuenow={Math.round(contextUsage)}
                      className="mt-2 h-1.5 overflow-hidden rounded bg-surface-primary"
                    >
                      <div
                        className="h-full rounded bg-claw-500"
                        style={{ width: `${contextUsage}%` }}
                      />
                    </div>
                  </>
                )}
              </div>
              <div className="rounded-lg bg-surface-tertiary p-3">
                <dt className="mb-1 text-xs text-text-muted">{t("panel.currentTask")}</dt>
                <dd className="break-words text-sm">{selected.currentTask || t("panel.idle")}</dd>
              </div>
            </dl>

            <section className="border-t border-border-primary p-4 sm:p-6" aria-labelledby="agent-dispatch-title">
              <div className="mb-3 min-w-0">
                <h3 id="agent-dispatch-title" className="flex items-center gap-2 text-sm font-semibold text-text-primary">
                  <Send className="h-4 w-4 text-claw-400" aria-hidden="true" />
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
                className="min-h-24 w-full resize-y rounded-lg border border-border-primary bg-surface-tertiary px-3 py-2.5 text-sm outline-none transition focus-visible:ring-2 focus-visible:ring-claw-400 disabled:cursor-not-allowed disabled:opacity-60"
                aria-label={t("panel.dispatchTask")}
              />
              <div className="mt-3 flex flex-wrap items-center gap-3">
                <button
                  type="button"
                  onClick={() => void handleDispatch()}
                  disabled={!dispatchText.trim() || dispatching || selected.status !== "running"}
                  className="min-h-11 rounded-lg bg-claw-600 px-4 py-2 text-sm font-medium text-white transition-colors hover:bg-claw-500 disabled:cursor-not-allowed disabled:opacity-50"
                >
                  {dispatching ? t("panel.dispatchingTask") : t("panel.dispatchTask")}
                </button>
                {selected.status !== "running" && <span className="text-xs text-text-muted">{t("panel.dispatchRequiresRunning")}</span>}
              </div>
              {dispatchError && <p className="mt-2 break-words text-xs text-danger-500" role="alert">{t("panel.dispatchTaskFailed")}: {dispatchError}</p>}
            </section>

            <section className="border-t border-border-primary p-4 sm:p-6" aria-labelledby="agent-tool-profile-title">
              <div className="mb-4 flex flex-wrap items-start justify-between gap-3">
                <div className="min-w-0">
                  <h3 id="agent-tool-profile-title" className="text-sm font-semibold text-text-primary">
                    {t("panel.toolProfile")}
                  </h3>
                  <p className="mt-1 max-w-2xl text-sm leading-6 text-text-secondary">
                    {t("panel.toolProfileDescription")}
                  </p>
                </div>
                {toolProfileStatus === "ready" || toolProfileStatus === "proposed" ? (
                  <button
                    type="button"
                    onClick={() => void saveToolProfile()}
                    disabled={savingToolProfile}
                    className="min-h-11 rounded-lg bg-claw-600 px-3 py-2 text-sm text-white transition-colors hover:bg-claw-500 disabled:cursor-not-allowed disabled:opacity-50"
                  >
                    {savingToolProfile ? t("common.saving") : t("panel.toolProfileSave")}
                  </button>
                ) : null}
              </div>

              {toolProfileStatus === "error" && (
                <div className="mb-3 rounded-xl border border-red-500/30 bg-red-500/10 p-4 text-sm text-text-secondary" role="alert">
                  <p className="font-medium text-red-700 dark:text-red-300">
                    {toolProfile && toolCatalog.length > 0 ? t("panel.toolProfileSaveFailed") : t("panel.toolProfileLoadFailed")}
                  </p>
                  {toolProfileError && <p className="mt-1 break-words text-xs text-text-muted">{toolProfileError}</p>}
                  <button
                    type="button"
                    onClick={() => {
                      if (toolProfile && toolCatalog.length > 0) void saveToolProfile();
                      else void loadToolProfile();
                    }}
                    disabled={savingToolProfile}
                    className="mt-3 min-h-11 rounded-lg border border-red-500/40 px-3 text-xs font-medium text-red-700 transition-colors hover:bg-red-500/10 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400 disabled:cursor-not-allowed disabled:opacity-50 dark:text-red-300"
                  >
                    {toolProfile && toolCatalog.length > 0 ? t("panel.toolProfileSave") : t("common.retry")}
                  </button>
                </div>
              )}

              {toolProfileStatus === "loading" ? (
                <p className="rounded-xl border border-border-primary bg-surface-tertiary p-4 text-sm text-text-muted" role="status">
                  {t("panel.toolProfileLoading")}
                </p>
              ) : toolProfileStatus === "unavailable" ? (
                <p className="rounded-xl border border-warning-500/30 bg-warning-500/10 p-4 text-sm text-text-secondary" role="status">
                  {t("panel.toolProfileUnavailable")}
                </p>
              ) : toolProfile && toolCatalog.length > 0 ? (
                <fieldset disabled={savingToolProfile} aria-busy={savingToolProfile ? "true" : "false"}>
                  <legend className="sr-only">{t("panel.toolProfile")}</legend>
                  <div className="mb-3 flex flex-wrap items-center justify-between gap-2 text-xs text-text-muted">
                    <span>{t("panel.toolsVisibleCount", { visible: visibleToolNames.size, total: toolCatalog.length })}</span>
                    <span className="inline-flex items-center gap-1.5 rounded-full border border-border-primary bg-surface-tertiary px-2.5 py-1">
                      <span aria-hidden="true" className="h-1.5 w-1.5 rounded-full bg-emerald-500" />
                      {t("panel.coreProtected")}
                    </span>
                  </div>
                  <div className="grid max-h-72 grid-cols-1 gap-2 overflow-y-auto pr-1 sm:grid-cols-2" role="group" aria-label={t("panel.toolProfile")}>
                    {toolCatalog.map((tool) => (
                      <label
                        key={tool.name}
                        className="flex min-h-11 cursor-pointer items-center gap-3 rounded-lg border border-border-primary bg-surface-tertiary px-3 py-2.5 transition-colors hover:border-claw-500/50 has-[:focus-visible]:ring-2 has-[:focus-visible]:ring-claw-500/70"
                        title={tool.description}
                      >
                        <input
                          type="checkbox"
                          checked={visibleToolNames.has(tool.name)}
                          onChange={() => toggleTool(tool.name)}
                          className="h-5 w-5 shrink-0 accent-claw-600"
                        />
                        <span className="min-w-0 flex-1">
                          <span className="block truncate text-sm font-medium text-text-primary">{tool.name}</span>
                          <span className="block truncate text-xs text-text-muted">{tool.category}</span>
                        </span>
                        {tool.requiresConfirmation && <span className="shrink-0 text-xs text-amber-700 dark:text-amber-300">{t("panel.confirm")}</span>}
                      </label>
                    ))}
                  </div>
                </fieldset>
              ) : toolProfile ? (
                <p className="rounded-xl border border-border-primary bg-surface-tertiary p-4 text-sm text-text-muted" role="status">
                  {t("panel.noTools")}
                </p>
              ) : null}

              {toolProfileStatus === "proposed" && (
                <p className="mt-3 text-sm text-text-secondary" role="status" aria-live="polite">
                  {t("panel.governanceReviewDescription")}
                </p>
              )}
            </section>

            {selected.childIds.length > 0 && (
              <div className="border-t border-border-primary p-4 sm:p-6">
                <h3 className="mb-3 text-sm font-medium text-text-secondary">{t("panel.agentHierarchy")}</h3>
                <AgentTree agents={agents} rootId={selected.id} />
              </div>
            )}
          </>
        ) : (
          <div className="flex min-h-full items-center justify-center p-6 text-center text-text-muted">
            {unavailable ? t("panel.detailsUnavailable") : t("panel.selectAgent")}
          </div>
        )}
      </section>
    </section>
  );
}
