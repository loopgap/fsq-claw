import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { Check, File, FileCode2, FileCog, FileJson2, FileLock2, FileText, Folder, FolderOpen, GitBranch, RefreshCw, Trash2 } from "lucide-react";
import { isTauriRuntimeAvailable, isWorktreeState, useAppStore, type FileEntry } from "../../store/appStore";
import { useI18n } from "@/i18n";
import { WorkspacePath, workspacePathLabel } from "@/components/workspace/WorkspacePath";
import { StateNotice } from "@/components/ui/StateNotice";

const FILE_RENDER_PAGE_SIZE = 250;
const WORKTREE_FILE_LIST_ID = "worktree-file-list";
const WORKSPACE_ROOT_LIST_ID = "workspace-root-list";
const WORKSPACE_FILTER_THRESHOLD = 5;
const EMPTY_WORKTREE_FILES: FileEntry[] = [];
type WorkspaceAction =
  | { kind: "choosing" }
  | { kind: "switching"; root: string }
  | { kind: "removing"; root: string };
type WorkspaceRemovalFocus = { root: string; preferredRoot: string | null };
const FILE_STATUS_COLORS: Record<FileEntry["status"], string> = {
  modified: "text-warning-500",
  added: "text-success-500",
  deleted: "text-danger-500",
  renamed: "text-warning-500",
  untracked: "text-text-muted",
  unmodified: "text-text-muted",
};
// Git's one-letter status codes are display glyphs derived from the
// projection, never an inferred state.
const FILE_STATUS_CHARS: Record<FileEntry["status"], string> = {
  modified: "M",
  added: "A",
  deleted: "D",
  renamed: "R",
  untracked: "?",
  unmodified: "·",
};
const FILE_ICONS: Record<string, typeof File> = {
  folder: Folder,
  rust: FileCode2,
  python: FileCode2,
  javascript: FileCode2,
  typescript: FileCode2,
  config: FileCog,
  text: FileText,
  shell: FileCode2,
  lock: FileLock2,
  file: FileJson2,
};

export const WorktreeFileRow = memo(function WorktreeFileRow({ file }: { file: FileEntry }) {
  const FileIcon = FILE_ICONS[file.icon] ?? File;
  const statusChar = FILE_STATUS_CHARS[file.status] ?? "·";

  return (
    <div
      className="worktree-file-row flex min-w-0 items-center gap-2 py-1.5 pr-4"
      style={{ paddingLeft: `${file.depth * 16 + 16}px` }}
    >
      <FileIcon className="h-3.5 w-3.5 shrink-0 text-text-muted" aria-hidden="true" />
      <span
        title={file.status}
        aria-label={file.status}
        className={`w-3 shrink-0 text-center font-mono text-[11px] font-medium ${FILE_STATUS_COLORS[file.status] || "text-text-muted"}`}
      >
        {statusChar}
      </span>
      <span className="min-w-0 flex-1 truncate font-mono text-sm leading-5 text-text-primary" title={file.name}>{file.name}</span>
      <span className="shrink-0 font-mono text-[11px] tabular-nums text-text-muted">{file.isDir ? "" : `${(file.size / 1024).toFixed(1)}K`}</span>
    </div>
  );
});

export function WorktreePanel() {
  const worktree = useAppStore((state) => state.worktree);
  const worktreeStatus = useAppStore((state) => state.worktreeStatus);
  const worktreeError = useAppStore((state) => state.worktreeError);
  const loadWorktree = useAppStore((state) => state.loadWorktree);
  const workspace = useAppStore((state) => state.workspace);
  const workspaceStatus = useAppStore((state) => state.workspaceStatus);
  const workspaceError = useAppStore((state) => state.workspaceError);
  const loadWorkspaces = useAppStore((state) => state.loadWorkspaces);
  const activateWorkspace = useAppStore((state) => state.activateWorkspace);
  const removeWorkspace = useAppStore((state) => state.removeWorkspace);
  const { t } = useI18n();
  const [isRefreshing, setIsRefreshing] = useState(false);
  const [isRetryingWorkspace, setIsRetryingWorkspace] = useState(false);
  const [visibleFileCount, setVisibleFileCount] = useState(FILE_RENDER_PAGE_SIZE);
  const [workspaceAction, setWorkspaceAction] = useState<WorkspaceAction | null>(null);
  const [workspaceActionError, setWorkspaceActionError] = useState<string | null>(null);
  const [workspaceFilter, setWorkspaceFilter] = useState("");
  const refreshInFlight = useRef(false);
  const workspaceRetryInFlight = useRef(false);
  const workspaceActionInFlight = useRef(false);
  const fileListRef = useRef<HTMLDivElement>(null);
  const workspaceListRef = useRef<HTMLDivElement>(null);
  const workspaceRemovalFocusRef = useRef<WorkspaceRemovalFocus | null>(null);
  const showMoreButtonRef = useRef<HTMLButtonElement>(null);
  const restoreFileListFocusRef = useRef(false);
  const validWorktree = isWorktreeState(worktree);
  const worktreeFiles = validWorktree ? worktree.files : EMPTY_WORKTREE_FILES;
  const workspaceFilterVisible = (workspace?.managedRoots.length ?? 0) >= WORKSPACE_FILTER_THRESHOLD;
  const normalizedWorkspaceFilter = workspaceFilter.trim().toLowerCase();

  const filteredWorkspaceRoots = useMemo(() => {
    const managedRoots = workspace?.managedRoots ?? [];
    if (!workspaceFilterVisible || !normalizedWorkspaceFilter) return managedRoots;

    return managedRoots.filter((root) => (
      root.toLowerCase().includes(normalizedWorkspaceFilter) ||
      workspacePathLabel(root).toLowerCase().includes(normalizedWorkspaceFilter)
    ));
  }, [normalizedWorkspaceFilter, workspace?.managedRoots, workspaceFilterVisible]);

  useEffect(() => {
    if (!workspaceFilterVisible && workspaceFilter) setWorkspaceFilter("");
  }, [workspaceFilter, workspaceFilterVisible]);

  const refresh = useCallback(async () => {
    if (refreshInFlight.current) return;
    refreshInFlight.current = true;
    setIsRefreshing(true);
    try {
      await loadWorktree();
    } finally {
      refreshInFlight.current = false;
      setIsRefreshing(false);
    }
  }, [loadWorktree]);

  useEffect(() => {
    void loadWorkspaces();
    void refresh().catch(() => undefined);
  }, [loadWorkspaces, refresh]);

  const retryWorkspaces = useCallback(async () => {
    if (
      !isTauriRuntimeAvailable()
      || workspaceRetryInFlight.current
      || workspaceActionInFlight.current
      || workspaceStatus === "loading"
    ) return;

    workspaceRetryInFlight.current = true;
    setIsRetryingWorkspace(true);
    setWorkspaceActionError(null);
    try {
      await loadWorkspaces();
    } finally {
      workspaceRetryInFlight.current = false;
      setIsRetryingWorkspace(false);
    }
  }, [loadWorkspaces, workspaceStatus]);

  const chooseWorkspace = useCallback(async () => {
    if (!isTauriRuntimeAvailable() || workspaceActionInFlight.current) return;
    workspaceActionInFlight.current = true;
    setWorkspaceAction({ kind: "choosing" });
    setWorkspaceActionError(null);
    try {
      const { open } = await import("@tauri-apps/plugin-dialog");
      const selected = await open({ directory: true, multiple: false, title: t("workspace.choose") });
      const root = Array.isArray(selected) ? selected[0] : selected;
      if (typeof root === "string" && root.trim()) {
        await activateWorkspace(root);
      }
    } catch (error) {
      console.error("Failed to choose workspace:", error);
      setWorkspaceActionError(t("workspace.dialogFailed"));
    } finally {
      workspaceActionInFlight.current = false;
      setWorkspaceAction(null);
    }
  }, [activateWorkspace, t]);

  const switchWorkspace = useCallback(async (root: string) => {
    if (root === workspace?.activeRoot || !isTauriRuntimeAvailable() || workspaceActionInFlight.current) return;

    workspaceActionInFlight.current = true;
    setWorkspaceAction({ kind: "switching", root });
    setWorkspaceActionError(null);
    try {
      await activateWorkspace(root);
    } catch (error) {
      console.error("Failed to switch workspace:", error);
      setWorkspaceActionError(t("workspace.actionFailed"));
    } finally {
      workspaceActionInFlight.current = false;
      setWorkspaceAction(null);
    }
  }, [activateWorkspace, t, workspace?.activeRoot]);

  const confirmWorkspaceRemoval = useCallback(async (root: string) => {
    if (root === workspace?.activeRoot || !isTauriRuntimeAvailable() || workspaceActionInFlight.current) return;

    workspaceActionInFlight.current = true;
    setWorkspaceAction({ kind: "removing", root });
    setWorkspaceActionError(null);
    try {
      const accepted = await confirm(t("workspace.removeConfirm", { path: root }), {
        title: t("workspace.removeTitle"),
        kind: "warning",
      });
      if (accepted) {
        const managedRoots = workspace?.managedRoots ?? [];
        const removedIndex = managedRoots.indexOf(root);
        const preferredRoot = managedRoots[removedIndex + 1] ?? managedRoots[removedIndex - 1] ?? null;
        const removed = await removeWorkspace(root);
        if (removed) workspaceRemovalFocusRef.current = { root, preferredRoot };
      }
    } catch (error) {
      console.error("Failed to remove workspace:", error);
      setWorkspaceActionError(t("workspace.actionFailed"));
    } finally {
      workspaceActionInFlight.current = false;
      setWorkspaceAction(null);
    }
  }, [removeWorkspace, t, workspace?.activeRoot, workspace?.managedRoots]);

  useLayoutEffect(() => {
    const focusRequest = workspaceRemovalFocusRef.current;
    if (!focusRequest || workspaceAction !== null) return;

    workspaceRemovalFocusRef.current = null;
    if (!workspace || workspace.managedRoots.includes(focusRequest.root)) return;

    const rootList = workspaceListRef.current;
    if (!rootList) return;

    const remainingActions = Array.from(
      rootList.querySelectorAll<HTMLButtonElement>("[data-workspace-root-select]"),
    ).filter((button) => !button.disabled);
    const preferredAction = focusRequest.preferredRoot
      ? remainingActions.find((button) => button.dataset.workspaceRoot === focusRequest.preferredRoot)
      : undefined;
    (preferredAction ?? remainingActions[0] ?? rootList).focus({ preventScroll: true });
  }, [workspace, workspaceAction]);

  useLayoutEffect(() => {
    const showMoreButton = showMoreButtonRef.current;

    return () => {
      if (
        typeof document !== "undefined" &&
        document.activeElement === showMoreButton
      ) {
        restoreFileListFocusRef.current = true;
      }
    };
  }, [worktreeFiles]);

  useLayoutEffect(() => {
    setVisibleFileCount(FILE_RENDER_PAGE_SIZE);
  }, [worktreeFiles]);

  const visibleFiles = useMemo(
    () => worktreeFiles.slice(0, visibleFileCount),
    [worktreeFiles, visibleFileCount],
  );
  const remainingFileCount = Math.max(worktreeFiles.length - visibleFiles.length, 0);
  const nextPageFileCount = Math.min(FILE_RENDER_PAGE_SIZE, remainingFileCount);

  useLayoutEffect(() => {
    if (!restoreFileListFocusRef.current) {
      return;
    }

    restoreFileListFocusRef.current = false;
    if (remainingFileCount === 0) {
      fileListRef.current?.focus({ preventScroll: true });
    }
  }, [remainingFileCount]);

  const showMoreFiles = useCallback(() => {
    const shouldRestoreFocus =
      typeof document !== "undefined" &&
      document.activeElement === showMoreButtonRef.current;

    setVisibleFileCount((currentCount) => {
      const nextCount = Math.min(
        currentCount + FILE_RENDER_PAGE_SIZE,
        worktreeFiles.length,
      );
      if (shouldRestoreFocus && nextCount >= worktreeFiles.length) {
        restoreFileListFocusRef.current = true;
      }
      return nextCount;
    });
  }, [worktreeFiles.length]);

  const showWorktreeNotice = !validWorktree || worktreeStatus === "unavailable" || worktreeStatus === "error";
  const worktreeNoticeIsError = worktreeStatus !== "unavailable" && (!validWorktree || worktreeStatus === "error");

  return (
    <div className="panel-scroll h-full min-w-0 overflow-y-auto p-4 sm:p-6">
      <div className="mx-auto max-w-5xl space-y-6">
      <header className="flex flex-wrap items-end justify-between gap-3 border-b border-border-primary pb-3">
        <div className="min-w-0">
          <p className="page-eyebrow">{t("nav.workspace")}</p>
          <h2 className="ui-title mt-0.5">{t("panel.worktree")}</h2>
          <p className="page-description">{t("panel.worktreeDescription")}</p>
        </div>
      </header>

      <section className="worktree-card space-y-4 p-4 sm:p-5" aria-labelledby="workspace-manager-heading">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="min-w-0">
            <h3 id="workspace-manager-heading" className="text-sm font-semibold text-text-primary">{t("workspace.title")}</h3>
            <p className="mt-1 text-xs leading-5 text-text-muted">{t("workspace.description")}</p>
          </div>
          <button
            type="button"
            onClick={() => void chooseWorkspace()}
            disabled={!isTauriRuntimeAvailable() || workspaceStatus === "loading" || workspaceAction !== null || isRetryingWorkspace}
            aria-busy={workspaceAction?.kind === "choosing" || isRetryingWorkspace}
            className="worktree-action worktree-action-primary shrink-0"
          >
            {workspaceAction?.kind === "choosing" ? <RefreshCw className="h-4 w-4 animate-spin motion-reduce:animate-none" aria-hidden="true" /> : <FolderOpen className="h-4 w-4" aria-hidden="true" />}
            {workspaceAction?.kind === "choosing" ? t("workspace.choosing") : t("workspace.addAndSwitch")}
          </button>
        </div>
        <span className={`block text-xs ${workspaceStatus === "error" ? "text-danger-500" : "text-text-muted"}`} role="status" aria-live="polite" aria-atomic="true">
          {workspaceAction?.kind === "choosing" ? t("workspace.choosing") : workspaceAction?.kind === "switching" ? t("workspace.switchingRoot", { path: workspacePathLabel(workspaceAction.root) }) : workspaceAction?.kind === "removing" ? t("workspace.removing") : isRetryingWorkspace || workspaceStatus === "loading" ? t("workspace.loading") : workspaceStatus === "unavailable" ? t("workspace.desktopOnly") : workspace?.managedRoots.length ? t("workspace.managedCount", { count: workspace.managedRoots.length }) : t("workspace.empty")}
        </span>
        {workspace && (
          <>
            {workspaceFilterVisible && (
              <div className="space-y-1.5">
                <label htmlFor="workspace-root-filter" className="block text-xs font-medium text-text-secondary">
                  {t("workspace.filterLabel")}
                </label>
                <input
                  id="workspace-root-filter"
                  type="search"
                  value={workspaceFilter}
                  onChange={(event) => setWorkspaceFilter(event.target.value)}
                  placeholder={t("workspace.filterPlaceholder")}
                  aria-controls={WORKSPACE_ROOT_LIST_ID}
                  className="ui-field min-h-11"
                />
              </div>
            )}
            <div
              ref={workspaceListRef}
              id={WORKSPACE_ROOT_LIST_ID}
              className="workspace-root-list rounded-none border-0 border-t border-border-primary bg-transparent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400 focus-visible:ring-offset-2 focus-visible:ring-offset-surface-primary"
              role="list"
              aria-label={t("workspace.rootList")}
              tabIndex={-1}
            >
            {filteredWorkspaceRoots.map((root) => {
              const isActive = root === workspace.activeRoot;
              const actionsDisabled = workspaceStatus === "loading" || !isTauriRuntimeAvailable() || workspaceAction !== null || isRetryingWorkspace;
              const isSwitching = workspaceAction?.kind === "switching" && workspaceAction.root === root;
              const isRemoving = workspaceAction?.kind === "removing" && workspaceAction.root === root;

              return (
                <div key={root} className={`workspace-root-row${isActive ? " workspace-root-row-active" : ""}`} role="listitem">
                  <button
                    type="button"
                    onClick={() => { void switchWorkspace(root); }}
                    disabled={isActive || actionsDisabled}
                    aria-pressed={isActive}
                    aria-busy={isSwitching}
                    aria-label={isActive ? undefined : isSwitching ? t("workspace.switchingRoot", { path: workspacePathLabel(root) }) : t("workspace.activateRoot", { path: workspacePathLabel(root) })}
                    data-workspace-root-select="true"
                    data-workspace-root={root}
                    className="workspace-root-select"
                    title={isActive ? t("workspace.current") : isSwitching ? t("workspace.switchingRoot", { path: workspacePathLabel(root) }) : t("workspace.activate")}
                  >
                    {isSwitching ? <RefreshCw className="h-4 w-4 shrink-0 animate-spin motion-reduce:animate-none" aria-hidden="true" /> : <Folder className="h-4 w-4 shrink-0" aria-hidden="true" />}
                    <span className="min-w-0 flex-1">
                      <span className="workspace-root-name">{workspacePathLabel(root)}</span>
                      <WorkspacePath path={root} />
                    </span>
                  </button>
                  {isActive ? (
                    <span className="workspace-root-active" aria-label={t("workspace.current")}>
                      <Check className="h-4 w-4" aria-hidden="true" />
                      {t("workspace.current")}
                    </span>
                  ) : (
                    <button
                      type="button"
                      onClick={() => void confirmWorkspaceRemoval(root)}
                      disabled={actionsDisabled}
                      aria-busy={isRemoving}
                      className="worktree-action worktree-action-danger workspace-root-remove"
                      aria-label={isRemoving ? t("workspace.removingRoot", { path: workspacePathLabel(root) }) : t("workspace.removeRoot", { path: workspacePathLabel(root) })}
                      title={t("workspace.remove")}
                    >
                      {isRemoving ? <RefreshCw className="h-4 w-4 animate-spin motion-reduce:animate-none" aria-hidden="true" /> : <Trash2 className="h-4 w-4" aria-hidden="true" />}
                    </button>
                  )}
                </div>
              );
            })}
            </div>
            {normalizedWorkspaceFilter && filteredWorkspaceRoots.length === 0 && (
              <p className="text-xs text-text-muted" role="status" aria-live="polite">
                {t("workspace.filterEmpty", { query: workspaceFilter.trim() })}
              </p>
            )}
          </>
        )}
        {(workspaceError || workspaceActionError || workspaceStatus === "error") && (
          <div className="space-y-1 break-words text-xs text-danger-500" role="alert" aria-live="assertive" aria-atomic="true">
            {workspaceError && <p>{workspaceError}</p>}
            {workspaceActionError && <p>{workspaceActionError}</p>}
            {workspaceStatus === "error" && (
              <button
                type="button"
                onClick={() => { void retryWorkspaces().catch(() => undefined); }}
                disabled={!isTauriRuntimeAvailable() || workspaceAction !== null || isRetryingWorkspace}
                aria-busy={isRetryingWorkspace}
                className="worktree-action worktree-action-primary mt-2"
              >
                <RefreshCw size={14} aria-hidden="true" className={isRetryingWorkspace ? "animate-spin motion-reduce:animate-none" : ""} />
                {isRetryingWorkspace ? t("workspace.loading") : t("common.retry")}
              </button>
            )}
          </div>
        )}
        {!isTauriRuntimeAvailable() && <p className="text-xs text-text-muted">{t("workspace.previewReadOnly")}</p>}
      </section>

      {showWorktreeNotice ? (
        <StateNotice
          tone={worktreeNoticeIsError ? "danger" : "warning"}
          code={worktreeNoticeIsError ? "Error" : "Unavailable"}
          title={worktreeNoticeIsError ? t("panel.worktreeLoadFailed") : t("panel.worktreeUnavailable")}
          description={worktreeNoticeIsError ? t("panel.worktreeRetryDescription") : t("panel.openDesktopWorktree")}
          meta={worktreeError ?? (worktreeNoticeIsError && !validWorktree ? t("panel.worktreeContractError") : undefined)}
          action={worktreeNoticeIsError ? (
            <button
              type="button"
              onClick={() => { void refresh().catch(() => undefined); }}
              disabled={isRefreshing}
              aria-busy={isRefreshing}
              className="worktree-action worktree-action-danger"
            >
              <RefreshCw size={14} aria-hidden="true" className={isRefreshing ? "animate-spin motion-reduce:animate-none" : ""} />
              {t("common.retry")}
            </button>
          ) : undefined}
        />
      ) : validWorktree ? (
        <>
          <section className="worktree-card" aria-label={t("panel.branch", { value: worktree.gitStatus.branch })}>
            <div className="flex min-w-0 flex-wrap items-center gap-x-4 gap-y-1 px-4 py-2.5">
              <span className="flex min-w-0 items-center gap-2 font-mono text-sm text-text-primary">
                <GitBranch size={14} aria-hidden="true" />
                <span className="truncate" title={worktree.gitStatus.branch}>{t("panel.branch", { value: worktree.gitStatus.branch })}</span>
              </span>
              <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 font-mono text-xs">
                {worktree.gitStatus.modified > 0 && <span className="text-warning-500">{t("panel.modified", { count: worktree.gitStatus.modified })}</span>}
                {worktree.gitStatus.staged > 0 && <span className="text-success-500">{t("panel.staged", { count: worktree.gitStatus.staged })}</span>}
                {worktree.gitStatus.untracked > 0 && <span className="text-text-muted">{t("panel.untracked", { count: worktree.gitStatus.untracked })}</span>}
                {worktree.gitStatus.isClean && <span className="text-success-500">{t("panel.clean")}</span>}
                {worktree.gitStatus.ahead > 0 && <span className="text-accent-cyan">{t("panel.ahead", { count: worktree.gitStatus.ahead })}</span>}
                {worktree.gitStatus.behind > 0 && <span className="text-warning-500">{t("panel.behind", { count: worktree.gitStatus.behind })}</span>}
              </div>
            </div>
            {worktree.recentBranches.length > 0 && (
              <div className="flex min-w-0 flex-wrap items-center gap-x-4 gap-y-1 border-t border-border-subtle px-4 py-2 font-mono text-xs text-text-muted">
                {worktree.recentBranches.map((b) => (
                  b === worktree.gitStatus.branch ? (
                    <span key={b} className="inline-flex min-w-0 items-center gap-1.5 text-claw-400">
                      <span className="gate-ticks" aria-hidden="true" />
                      <span className="truncate" title={b}>{b}</span>
                    </span>
                  ) : (
                    <span key={b} className="min-w-0 truncate" title={b}>{b}</span>
                  )
                ))}
              </div>
            )}
          </section>

          <section className="worktree-card">
            <div className="worktree-card-header flex flex-wrap items-center justify-between gap-2 px-4 py-3">
              <h3 className="text-sm font-semibold text-text-primary">{t("panel.files", { count: worktreeFiles.length })}</h3>
              <button
                type="button"
                onClick={() => { void refresh().catch(() => undefined); }}
                disabled={isRefreshing}
                aria-busy={isRefreshing}
                className="worktree-action worktree-action-primary"
              >
                <RefreshCw size={14} aria-hidden="true" className={isRefreshing ? "animate-spin motion-reduce:animate-none" : ""} />
                {t("panel.refreshFiles")}
              </button>
            </div>
            <div
              ref={fileListRef}
              id={WORKTREE_FILE_LIST_ID}
              role="region"
              aria-label={t("panel.files", { count: worktreeFiles.length })}
              tabIndex={-1}
              className="worktree-file-list max-h-[60vh] overflow-y-auto"
            >
              {worktreeFiles.length === 0 ? (
                <div className="worktree-empty p-6 text-center text-sm">{t("panel.noFiles")}</div>
              ) : (
                <>
                  {visibleFiles.map((file) => <WorktreeFileRow key={file.path} file={file} />)}
                  {remainingFileCount > 0 && (
                    <div className="worktree-list-footer px-4 py-3">
                      <button
                        ref={showMoreButtonRef}
                        type="button"
                        onClick={showMoreFiles}
                        aria-controls={WORKTREE_FILE_LIST_ID}
                        aria-label={t("panel.showMoreFiles", { count: nextPageFileCount })}
                        className="worktree-action worktree-action-primary"
                      >
                        {t("panel.showMoreFiles", { count: nextPageFileCount })}
                      </button>
                    </div>
                  )}
                </>
              )}
            </div>
          </section>
        </>
      ) : null}
      </div>
    </div>
  );
}
