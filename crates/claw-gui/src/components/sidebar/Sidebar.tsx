import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { isTauriRuntimeAvailable, useAppStore } from "@/store/appStore";
import {
  Moon,
  Sun,
  ChevronLeft,
  ChevronRight,
  X,
  Languages,
  FolderOpen,
  FolderPlus,
  LoaderCircle,
  RefreshCw,
  Settings2,
} from "lucide-react";
import { ClawLogo } from "@/components/BrandMark";
import { ProductGlyph } from "@/components/ProductGlyph";
import { workspacePathLabel } from "@/components/workspace/WorkspacePath";
import { NAV_SECTIONS } from "@/navigation";
import { useI18n } from "@/i18n";

type WorkspaceDialogState = "idle" | "choosing";

export function Sidebar() {
  const closeButtonRef = useRef<HTMLButtonElement>(null);
  const sidebarRef = useRef<HTMLElement>(null);
  const [isCompactViewport, setIsCompactViewport] = useState(() =>
    typeof window !== "undefined"
      && typeof window.matchMedia === "function"
      && window.matchMedia("(max-width: 767px)").matches,
  );
  const activePanel = useAppStore((state) => state.activePanel);
  const setActivePanel = useAppStore((state) => state.setActivePanel);
  const isDarkMode = useAppStore((state) => state.isDarkMode);
  const toggleDarkMode = useAppStore((state) => state.toggleDarkMode);
  const sidebarCollapsed = useAppStore((state) => state.sidebarCollapsed);
  const toggleSidebar = useAppStore((state) => state.toggleSidebar);
  const mobileNavOpen = useAppStore((state) => state.mobileNavOpen);
  const setMobileNavOpen = useAppStore((state) => state.setMobileNavOpen);
  const workspace = useAppStore((state) => state.workspace);
  const workspaceStatus = useAppStore((state) => state.workspaceStatus);
  const workspaceError = useAppStore((state) => state.workspaceError);
  const loadWorkspaces = useAppStore((state) => state.loadWorkspaces);
  const activateWorkspace = useAppStore((state) => state.activateWorkspace);
  const { locale, setLocale, t } = useI18n();
  const [workspaceDialogState, setWorkspaceDialogState] = useState<WorkspaceDialogState>("idle");
  const [workspaceDialogError, setWorkspaceDialogError] = useState<string | null>(null);
  const [isRetryingWorkspace, setIsRetryingWorkspace] = useState(false);
  const workspaceDialogInFlight = useRef(false);
  const workspaceRetryInFlight = useRef(false);
  const workspaceControlsVisible = mobileNavOpen || !sidebarCollapsed;
  const choosingWorkspace = workspaceDialogState === "choosing";
  const workspaceBusy = choosingWorkspace || isRetryingWorkspace || workspaceStatus === "loading";
  const workspacePreviewOnly = !workspace && workspaceStatus === "unavailable";
  const workspaceStatusId = "sidebar-workspace-status";

  useEffect(() => {
    void loadWorkspaces();
  }, [loadWorkspaces]);

  const openWorkspaceManager = useCallback(() => {
    setActivePanel("worktree");
    setMobileNavOpen(false);
  }, [setActivePanel, setMobileNavOpen]);

  const selectWorkspace = useCallback(async (root: string) => {
    const activated = await activateWorkspace(root);
    if (activated) setMobileNavOpen(false);
  }, [activateWorkspace, setMobileNavOpen]);

  const addAndSelectWorkspace = useCallback(async () => {
    if (!isTauriRuntimeAvailable() || workspaceDialogInFlight.current || workspaceStatus === "loading") return;
    workspaceDialogInFlight.current = true;
    setWorkspaceDialogState("choosing");
    setWorkspaceDialogError(null);
    try {
      const { open } = await import("@tauri-apps/plugin-dialog");
      const selected = await open({ directory: true, multiple: false, title: t("workspace.choose") });
      const root = Array.isArray(selected) ? selected[0] : selected;
      if (typeof root === "string" && root.trim()) await selectWorkspace(root);
    } catch (error) {
      console.error("Failed to choose workspace:", error);
      setWorkspaceDialogError(t("workspace.dialogFailed"));
    } finally {
      workspaceDialogInFlight.current = false;
      setWorkspaceDialogState("idle");
    }
  }, [selectWorkspace, t, workspaceStatus]);

  const retryWorkspaces = useCallback(async () => {
    if (!isTauriRuntimeAvailable() || workspaceRetryInFlight.current || workspaceStatus === "loading") return;

    workspaceRetryInFlight.current = true;
    setIsRetryingWorkspace(true);
    setWorkspaceDialogError(null);
    try {
      await loadWorkspaces();
    } finally {
      workspaceRetryInFlight.current = false;
      setIsRetryingWorkspace(false);
    }
  }, [loadWorkspaces, workspaceStatus]);

  useLayoutEffect(() => {
    const sidebar = sidebarRef.current;
    if (sidebar) {
      (sidebar as HTMLElement & { inert: boolean }).inert = isCompactViewport && !mobileNavOpen;
    }
    if (mobileNavOpen && isCompactViewport) closeButtonRef.current?.focus();
  }, [isCompactViewport, mobileNavOpen]);

  useEffect(() => {
    if (!mobileNavOpen || !isCompactViewport) return undefined;

    const handleTab = (event: KeyboardEvent) => {
      if (event.key !== "Tab") return;
      const sidebar = sidebarRef.current;
      if (!sidebar) return;

      const focusable = Array.from(
        sidebar.querySelectorAll<HTMLElement>(
          "a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex='-1'])",
        ),
      );
      if (focusable.length === 0) {
        event.preventDefault();
        return;
      }

      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      const active = document.activeElement;
      if (!sidebar.contains(active)) {
        event.preventDefault();
        first.focus();
      } else if (event.shiftKey && active === first) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && active === last) {
        event.preventDefault();
        first.focus();
      }
    };

    window.addEventListener("keydown", handleTab);
    return () => window.removeEventListener("keydown", handleTab);
  }, [isCompactViewport, mobileNavOpen]);

  useEffect(() => {
    if (typeof window.matchMedia !== "function") return undefined;
    const media = window.matchMedia("(max-width: 767px)");
    const update = () => {
      const compact = media.matches;
      setIsCompactViewport(compact);
      if (!compact && mobileNavOpen) setMobileNavOpen(false);
    };
    update();
    media.addEventListener("change", update);
    return () => media.removeEventListener("change", update);
  }, [mobileNavOpen, setMobileNavOpen]);

  return (
    <aside
      ref={sidebarRef}
      id="primary-navigation"
      role={isCompactViewport && mobileNavOpen ? "dialog" : undefined}
      aria-modal={isCompactViewport && mobileNavOpen ? true : undefined}
      aria-hidden={isCompactViewport && !mobileNavOpen ? true : undefined}
      className={"motion-panel app-sidebar fixed inset-y-0 left-0 z-drawer flex w-[min(18rem,85vw)] flex-shrink-0 flex-col border-r border-border-primary bg-surface-sidebar md:static md:z-auto md:translate-x-0 md:transform-none md:shadow-none " +
        (mobileNavOpen ? "motion-panel-open translate-x-0" : "motion-panel-closed -translate-x-full") +
        " " + (sidebarCollapsed ? "md:w-16" : "md:w-[var(--sidebar-width)]")}
      aria-label={t("nav.primary")}
    >
      <div className="flex min-h-16 items-center justify-between gap-2 border-b border-border-primary px-3 py-2.5 md:px-4">
        {(mobileNavOpen || !sidebarCollapsed) && <ClawLogo />}
        {sidebarCollapsed && !mobileNavOpen && <ClawLogo compact className="mx-auto" />}
        <button
          ref={closeButtonRef}
          onClick={() => setMobileNavOpen(false)}
          className="ui-icon-btn md:hidden"
          aria-label={t("nav.close")}
          title={t("nav.close")}
        >
          <X className="w-5 h-5" aria-hidden="true" />
        </button>
        <button
          onClick={toggleSidebar}
          tabIndex={isCompactViewport ? -1 : undefined}
          className="ui-icon-btn hidden md:inline-flex"
          aria-label={sidebarCollapsed ? t("nav.expand") : t("nav.collapse")}
          title={sidebarCollapsed ? t("nav.expand") : t("nav.collapse")}
        >
          {sidebarCollapsed ? <ChevronRight className="w-4 h-4" aria-hidden="true" /> : <ChevronLeft className="w-4 h-4" aria-hidden="true" />}
        </button>
      </div>

      <section className="sidebar-workspace border-b border-border-primary px-3 py-3" aria-labelledby="sidebar-workspace-heading">
        {workspaceControlsVisible ? (
          <>
            <div className="mb-2 flex items-center justify-between gap-2">
              <h2 id="sidebar-workspace-heading" className="nav-section-label">{t("workspace.rootLabel")}</h2>
              {workspaceBusy && (
                <LoaderCircle
                  className="h-3.5 w-3.5 animate-spin text-text-muted motion-reduce:animate-none"
                  aria-hidden="true"
                />
              )}
            </div>
            {!workspace && workspaceStatus === "unavailable" ? (
              <div className="border border-border-primary bg-surface-inset/50 px-2.5 py-2" role="status">
                <div className="flex min-w-0 items-center gap-2">
                  <FolderOpen className="h-4 w-4 flex-none text-text-muted" aria-hidden="true" />
                  <span className="min-w-0 flex-1 truncate text-xs font-medium text-text-secondary">{t("workspace.localPreview")}</span>
                  <span className="ui-badge flex-none">{t("rail.preview")}</span>
                </div>
                <p className="mt-1.5 font-mono text-[10px] leading-4 text-text-muted">{t("workspace.desktopRequired")}</p>
              </div>
            ) : (
              <>
                <label className="block">
                  <span className="sr-only">{t("workspace.active")}</span>
                  <select
                    value={workspace?.activeRoot ?? ""}
                    onChange={(event) => void selectWorkspace(event.target.value)}
                    disabled={!workspace || workspaceBusy}
                    aria-busy={workspaceBusy}
                    aria-describedby={workspaceStatusId}
                    className="ui-field min-h-11 font-mono text-xs"
                    aria-label={t("workspace.active")}
                  >
                    {!workspace && <option value="">{t("workspace.loading")}</option>}
                    {workspace?.managedRoots.map((root) => <option key={root} value={root}>{workspacePathLabel(root)}</option>)}
                  </select>
                </label>
                {workspace && (
                  <p className="mt-2 truncate font-mono text-[10px] leading-4 text-text-muted" title={workspace.activeRoot}>
                    {workspace.activeRoot}
                  </p>
                )}
              </>
            )}
            <div className="mt-2 grid grid-cols-2 gap-2">
              {!workspacePreviewOnly && (
                <button
                  type="button"
                  onClick={() => void addAndSelectWorkspace()}
                  disabled={!isTauriRuntimeAvailable() || workspaceBusy}
                  aria-busy={workspaceBusy}
                  aria-describedby={workspaceStatusId}
                  className="ui-btn min-h-11 gap-1.5 px-2 text-[11px]"
                >
                  {choosingWorkspace ? <LoaderCircle className="h-4 w-4 animate-spin motion-reduce:animate-none" aria-hidden="true" /> : <FolderPlus className="h-4 w-4" aria-hidden="true" />}
                  <span>{choosingWorkspace ? t("workspace.choosing") : t("workspace.addAndSwitch")}</span>
                </button>
              )}
              <button
                type="button"
                onClick={openWorkspaceManager}
                disabled={workspaceBusy}
                aria-busy={workspaceBusy}
                aria-describedby={workspacePreviewOnly ? undefined : workspaceStatusId}
                className={"ui-btn min-h-11 gap-1.5 px-2 text-[11px]" + (workspacePreviewOnly ? " col-span-2" : "")}
              >
                <Settings2 className="h-4 w-4" aria-hidden="true" />
                <span>{t("workspace.manage")}</span>
              </button>
            </div>
            {!(workspaceStatus === "unavailable" && !workspace) && (
            <span
              id={workspaceStatusId}
              className="mt-2 block font-mono text-[10px] leading-4 text-text-muted"
              role="status"
              aria-live="polite"
            >
              {choosingWorkspace ? t("workspace.choosing") : workspaceStatus === "loading" ? t("workspace.loading") : workspace?.managedRoots.length ? t("workspace.managedCount", { count: workspace.managedRoots.length }) : t("workspace.empty")}
            </span>
            )}
            {workspaceError && (
              <div className="mt-2 flex flex-wrap items-center gap-2 text-[10px] leading-4 text-danger-500" role="alert" aria-live="assertive" aria-atomic="true">
                <p className="min-w-0 flex-1 break-words">{workspaceError}</p>
                {workspaceStatus === "error" && (
                  <button
                    type="button"
                    onClick={() => { void retryWorkspaces().catch(() => undefined); }}
                    disabled={!isTauriRuntimeAvailable() || workspaceBusy}
                    aria-busy={isRetryingWorkspace}
                    aria-describedby={workspaceStatusId}
                    className="ui-btn ui-btn-danger min-h-11 shrink-0 px-3"
                  >
                    {isRetryingWorkspace ? <LoaderCircle className="h-4 w-4 animate-spin motion-reduce:animate-none" aria-hidden="true" /> : <RefreshCw className="h-4 w-4" aria-hidden="true" />}
                    <span>{isRetryingWorkspace ? t("workspace.loading") : t("common.retry")}</span>
                  </button>
                )}
              </div>
            )}
            {workspaceDialogError && <p className="mt-2 break-words text-[10px] leading-4 text-danger-500" role="alert">{workspaceDialogError}</p>}
          </>
        ) : (
          <button
            type="button"
            onClick={toggleSidebar}
            className="ui-icon-btn w-full"
            aria-label={t("workspace.openSwitcher")}
            title={t("workspace.openSwitcher")}
          >
            <FolderOpen className="h-4 w-4" aria-hidden="true" />
          </button>
        )}
      </section>

      <nav className="min-h-0 flex-1 space-y-3 overflow-x-hidden overflow-y-auto px-2 py-2" aria-label={t("nav.sections")}>
        {NAV_SECTIONS.map(({ labelKey, items }) => (
          <div key={labelKey} className="space-y-0.5">
            {(mobileNavOpen || !sidebarCollapsed) && (
              <p className="nav-section-label px-2 pb-1 pt-1.5">{t(labelKey)}</p>
            )}
            {items.map(({ id, glyph, labelKey: itemLabelKey, shortcut }) => {
              const label = t(itemLabelKey);
              return (
                <button
                  key={id}
                  onClick={() => {
                    setActivePanel(id);
                    setMobileNavOpen(false);
                  }}
                  className={"motion-press nav-item group flex min-h-11 w-full items-center justify-start gap-2.5 rounded-[4px] px-2.5 " +
                    (sidebarCollapsed ? "md:justify-center" : "md:justify-start") +
                    (activePanel === id ? " nav-item-active" : " text-text-secondary")}
                  title={label}
                  aria-current={activePanel === id ? "page" : undefined}
                >
                  <span className="nav-icon-shell" aria-hidden="true">
                    <ProductGlyph name={glyph} size={18} className="h-[18px] w-[18px] flex-shrink-0" />
                  </span>
                  {(mobileNavOpen || !sidebarCollapsed) && (
                    <>
                      <span className="flex-1 text-left text-sm font-medium">{label}</span>
                      {!mobileNavOpen && (
                        <span className="hidden font-mono text-[10px] text-text-muted opacity-0 transition-opacity duration-100 group-hover:opacity-100 group-focus-visible:opacity-100 md:block" aria-hidden="true">{shortcut}</span>
                      )}
                    </>
                  )}
                </button>
              );
            })}
          </div>
        ))}
      </nav>

      <div className="border-t border-border-primary">
        <div className={"grid gap-1 p-2 " + (sidebarCollapsed && !mobileNavOpen ? "grid-cols-1" : "grid-cols-2")}>
          <button
            onClick={toggleDarkMode}
            className={"motion-press nav-item flex min-h-11 w-full items-center justify-start gap-2 rounded-[4px] px-2 text-xs " + (sidebarCollapsed && !mobileNavOpen ? "md:justify-center" : "")}
            aria-label={isDarkMode ? t("nav.useLight") : t("nav.useDark")}
            title={isDarkMode ? t("nav.useLight") : t("nav.useDark")}
          >
            <span className="nav-icon-shell">
              {isDarkMode ? <Sun className="h-3.5 w-3.5" aria-hidden="true" /> : <Moon className="h-3.5 w-3.5" aria-hidden="true" />}
            </span>
            {(mobileNavOpen || !sidebarCollapsed) && (
              <span className="truncate">{isDarkMode ? t("nav.lightMode") : t("nav.darkMode")}</span>
            )}
          </button>
          <button
            type="button"
            onClick={() => setLocale(locale === "en" ? "zh-CN" : "en")}
            className={"motion-press nav-item flex min-h-11 w-full items-center justify-start gap-2 rounded-[4px] px-2 text-xs " + (sidebarCollapsed && !mobileNavOpen ? "md:justify-center" : "")}
            aria-label={t("nav.switchLanguage")}
            title={t("nav.switchLanguage")}
          >
            <span className="nav-icon-shell"><Languages className="h-3.5 w-3.5" aria-hidden="true" /></span>
            {(mobileNavOpen || !sidebarCollapsed) && <span className="truncate">{locale === "en" ? t("nav.chineseShort") : t("nav.englishShort")}</span>}
          </button>
        </div>
      </div>
    </aside>
  );
}
