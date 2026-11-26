import { lazy, Suspense, useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { Sidebar } from "./components/sidebar/Sidebar";
import { ChatPanel } from "./components/chat/ChatPanel";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { isTauriRuntimeAvailable, useAppStore } from "./store/appStore";
import { useKeyboard } from "./hooks/useKeyboard";
import { AlertTriangle, Menu, PanelRight } from "lucide-react";
import { NAV_ITEMS, NAV_SECTIONS } from "./navigation";
import { WorkspaceRail } from "./components/WorkspaceRail";
import { I18nProvider, useI18n } from "./i18n";


const AgentsPanel = lazy(() =>
  import("./components/agents/AgentsPanel").then((module) => ({ default: module.AgentsPanel })),
);
const RunCenterPanel = lazy(() =>
  import("./components/run-center/RunCenterPanel").then((module) => ({ default: module.RunCenterPanel })),
);
const ContextPanel = lazy(() =>
  import("./components/context/ContextPanel").then((module) => ({ default: module.ContextPanel })),
);
const WorktreePanel = lazy(() =>
  import("./components/worktree/WorktreePanel").then((module) => ({ default: module.WorktreePanel })),
);
const ProcessPanel = lazy(() =>
  import("./components/process/ProcessPanel").then((module) => ({ default: module.ProcessPanel })),
);
const MemoryBrowser = lazy(() =>
  import("./components/memory/MemoryBrowser").then((module) => ({ default: module.MemoryBrowser })),
);
const ToolsPanel = lazy(() =>
  import("./components/tools/ToolsPanel").then((module) => ({ default: module.ToolsPanel })),
);
const DebugPanel = lazy(() =>
  import("./components/debug/DebugPanel").then((module) => ({ default: module.DebugPanel })),
);
const SettingsPanel = lazy(() =>
  import("./components/settings/SettingsPanel").then((module) => ({ default: module.SettingsPanel })),
);

export default function App() {
  return (
    <I18nProvider>
      <AppShell />
    </I18nProvider>
  );
}

function AppShell() {
  const activePanel = useAppStore((state) => state.activePanel);
  const currentModel = useAppStore((state) => state.currentModel);
  const messageCount = useAppStore((state) => state.messages.length);
  const isDarkMode = useAppStore((state) => state.isDarkMode);
  const loadConfig = useAppStore((state) => state.loadConfig);
  const initializeRuntimeEvents = useAppStore((state) => state.initializeRuntimeEvents);
  const mobileNavOpen = useAppStore((state) => state.mobileNavOpen);
  const setMobileNavOpen = useAppStore((state) => state.setMobileNavOpen);
  const { t } = useI18n();
  const mainRef = useRef<HTMLElement>(null);
  const mobileMenuTriggerRef = useRef<HTMLButtonElement>(null);
  const workspaceRailTriggerRef = useRef<HTMLButtonElement | null>(null);
  const hasMounted = useRef(false);
  const wasMobileNavOpen = useRef(false);
  const panelBeforeMobileNav = useRef(activePanel);
  const [workspaceRailOpen, setWorkspaceRailOpen] = useState(false);
  const [runtimeEventsStatus, setRuntimeEventsStatus] = useState<"idle" | "retrying" | "failed">("idle");
  const [runtimeEventsRetry, setRuntimeEventsRetry] = useState(0);
  const tauriRuntimeAvailable = isTauriRuntimeAvailable();
  const activeNavigation = NAV_ITEMS.find((item) => item.id === activePanel);
  const activeNavigationLabel = activeNavigation ? t(activeNavigation.labelKey) : t("common.workspace");
  const activeSection = NAV_SECTIONS.find((section) => section.items.some((item) => item.id === activePanel));
  const activeSectionLabel = activeSection ? t(activeSection.labelKey) : t("common.workspace");
  const openWorkspaceRail = useCallback((trigger: HTMLButtonElement) => {
    workspaceRailTriggerRef.current = trigger;
    setMobileNavOpen(false);
    setWorkspaceRailOpen(true);
  }, [setMobileNavOpen]);
  const closeWorkspaceRail = useCallback((restoreTrigger = true) => {
    setWorkspaceRailOpen(false);
    if (!restoreTrigger) {
      mainRef.current?.focus({ preventScroll: true });
      return;
    }
    const restoreFocus = () => {
      const trigger = workspaceRailTriggerRef.current;
      if (trigger?.isConnected && window.getComputedStyle(trigger).display !== "none") {
        trigger.focus();
        return;
      }
      mainRef.current?.focus({ preventScroll: true });
    };
    if (typeof window.requestAnimationFrame === "function") {
      window.requestAnimationFrame(restoreFocus);
    } else {
      restoreFocus();
    }
  }, []);
  useKeyboard();

  useEffect(() => {
    if (!tauriRuntimeAvailable) return;
    loadConfig();
  }, [loadConfig, tauriRuntimeAvailable]);

  useEffect(() => {
    if (!tauriRuntimeAvailable) return;
    let disposed = false;
    let cleanup: (() => void) | undefined;
    if (runtimeEventsRetry > 0) setRuntimeEventsStatus("retrying");
    void initializeRuntimeEvents()
      .then((unlisten) => {
        if (disposed) {
          unlisten();
          return;
        }
        cleanup = unlisten;
        setRuntimeEventsStatus("idle");
      })
      .catch((error) => {
        if (disposed) return;
        // Browser/unit-test shells do not expose the Tauri event bridge.
        console.debug("Runtime event bridge unavailable:", error);
        setRuntimeEventsStatus("failed");
      });
    return () => {
      disposed = true;
      cleanup?.();
    };
  }, [initializeRuntimeEvents, runtimeEventsRetry, tauriRuntimeAvailable]);

  useEffect(() => {
    document.documentElement.classList.toggle("dark", isDarkMode);
  }, [isDarkMode]);

  useEffect(() => {
    if (!hasMounted.current) {
      hasMounted.current = true;
      return;
    }
    mainRef.current?.focus({ preventScroll: true });
  }, [activePanel]);

  useEffect(() => {
    if (mobileNavOpen) {
      wasMobileNavOpen.current = true;
      panelBeforeMobileNav.current = activePanel;
      return;
    }
    if (wasMobileNavOpen.current && panelBeforeMobileNav.current === activePanel && !workspaceRailOpen) {
      mobileMenuTriggerRef.current?.focus();
    }
    wasMobileNavOpen.current = false;
  }, [activePanel, mobileNavOpen, workspaceRailOpen]);

  useEffect(() => {
    if (!mobileNavOpen && !workspaceRailOpen) return;
    const previousOverflow = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    return () => {
      document.body.style.overflow = previousOverflow;
    };
  }, [mobileNavOpen, workspaceRailOpen]);

  useLayoutEffect(() => {
    const activeModal = mobileNavOpen ? "navigation" : workspaceRailOpen ? "workspace" : null;
    if (!activeModal) return undefined;

    const backgroundElements = Array.from(
      document.querySelectorAll<HTMLElement>("[data-modal-background]"),
    );
    const modalSibling = document.getElementById(
      activeModal === "navigation" ? "workspace-context-rail" : "primary-navigation",
    );
    if (modalSibling) backgroundElements.push(modalSibling);

    const previousStates = backgroundElements.map((element) => ({
      element,
      inert: Boolean((element as HTMLElement & { inert: boolean }).inert),
      hadInertAttribute: element.hasAttribute("inert"),
    }));

    for (const element of backgroundElements) {
      (element as HTMLElement & { inert: boolean }).inert = true;
      element.setAttribute("inert", "");
    }

    return () => {
      for (const { element, inert, hadInertAttribute } of previousStates) {
        (element as HTMLElement & { inert: boolean }).inert = inert;
        if (hadInertAttribute) {
          element.setAttribute("inert", "");
        } else {
          element.removeAttribute("inert");
        }
      }
    };
  }, [mobileNavOpen, runtimeEventsStatus, workspaceRailOpen]);

  useEffect(() => {
    if (!workspaceRailOpen) return;
    const handleEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      closeWorkspaceRail();
    };
    window.addEventListener("keydown", handleEscape);
    return () => window.removeEventListener("keydown", handleEscape);
  }, [closeWorkspaceRail, workspaceRailOpen]);

  return (
    <ErrorBoundary>
      <a
        href="#main-content"
        data-modal-background
        className="sr-only z-skip focus:not-sr-only focus:fixed focus:left-3 focus:top-3 focus:rounded-md focus:border focus:border-border-secondary focus:bg-surface-primary focus:px-4 focus:py-3 focus:text-sm focus:text-text-primary focus:shadow-lg"
      >
        {t("app.skipToMain")}
      </a>
      <div className="app-shell relative flex h-dvh min-w-0 overflow-hidden bg-surface-canvas text-text-primary">
        {tauriRuntimeAvailable && runtimeEventsStatus !== "idle" && (
          <div
            role={runtimeEventsStatus === "failed" ? "alert" : "status"}
            aria-live={runtimeEventsStatus === "failed" ? "assertive" : "polite"}
            data-modal-background
            className="absolute left-3 right-3 top-16 z-40 mx-auto flex max-w-2xl items-center gap-3 rounded-md border border-warning-500/30 bg-surface-secondary px-3 py-2 text-sm text-text-primary"
          >
            <AlertTriangle className="h-4 w-4 shrink-0 text-warning-500" aria-hidden="true" />
            <p className="min-w-0 flex-1">
              {runtimeEventsStatus === "retrying" ? t("app.retryingRuntimeEvents") : t("app.runtimeEventsFailed")}
            </p>
            <button
              type="button"
              className="ui-btn ui-btn-secondary shrink-0"
              onClick={() => setRuntimeEventsRetry((attempt) => attempt + 1)}
              disabled={runtimeEventsStatus === "retrying"}
            >
              {runtimeEventsStatus === "retrying" ? t("common.loading") : t("app.retryRuntimeEvents")}
            </button>
          </div>
        )}
        {mobileNavOpen && (
          <button
            type="button"
            className="motion-overlay fixed inset-0 z-scrim bg-black/45 md:hidden"
            onClick={() => setMobileNavOpen(false)}
            tabIndex={-1}
            aria-label={t("app.dismissNavigation")}
          />
        )}
        {workspaceRailOpen && (
          <button
            type="button"
            className="motion-overlay fixed inset-0 z-scrim bg-black/45 xl:hidden"
            onClick={() => closeWorkspaceRail()}
            tabIndex={-1}
            aria-label={t("app.dismissWorkspace")}
          />
        )}
        <Sidebar />
        <button
          type="button"
          onClick={(event) => openWorkspaceRail(event.currentTarget)}
          data-modal-background
          className="motion-press workspace-rail-tab fixed right-0 top-1/2 z-rail-tab hidden -translate-y-1/2 items-center justify-center rounded-l-md border border-r-0 border-border-primary bg-surface-sidebar text-text-secondary hover:bg-surface-hover hover:text-text-primary md:inline-flex xl:hidden"
          aria-label={t("rail.open")}
          aria-expanded={workspaceRailOpen}
          aria-controls="workspace-context-rail"
          aria-haspopup="dialog"
          title={t("rail.open")}
        >
          <PanelRight className="h-4 w-4" aria-hidden="true" />
        </button>
        <main
          id="main-content"
          ref={mainRef}
          data-modal-background
          tabIndex={-1}
          className="workspace-main flex min-w-0 flex-1 flex-col overflow-hidden focus-visible:outline-none"
          aria-label={activeNavigationLabel + " " + t("common.workspace").toLowerCase()}
        >
          <header className="app-mobile-header flex min-h-14 items-center gap-3 border-b border-border-primary bg-surface-secondary/80 px-3 md:hidden">
            <button
              type="button"
              ref={mobileMenuTriggerRef}
              onClick={() => setMobileNavOpen(true)}
              className="ui-icon-btn min-h-11 min-w-11"
              aria-label={t("nav.open")}
              aria-expanded={mobileNavOpen}
              aria-controls="primary-navigation"
            >
              <Menu className="h-5 w-5" aria-hidden="true" />
            </button>
            <div className="min-w-0 flex-1">
              <p className="truncate font-mono text-[10px] uppercase tracking-[0.08em] text-text-muted">{activeSectionLabel}</p>
              <p className="truncate text-sm font-semibold text-text-primary">{activeNavigationLabel}</p>
            </div>
            <button
              type="button"
              onClick={(event) => openWorkspaceRail(event.currentTarget)}
              className="ui-icon-btn min-h-11 min-w-11"
              aria-label={t("rail.open")}
              aria-expanded={workspaceRailOpen}
              aria-controls="workspace-context-rail"
              aria-haspopup="dialog"
            >
              <PanelRight className="h-5 w-5" aria-hidden="true" />
            </button>
          </header>
          <div className="app-statusbar hidden md:flex" data-modal-background>
            <div className="status-breadcrumb">
              <span className="status-brand">CLAW</span>
              <span className="status-sep">/</span>
              <span className="truncate">{activeSectionLabel}</span>
              <span className="status-sep">/</span>
              <span className="status-current">{activeNavigationLabel}</span>
            </div>
            <div className="status-metrics">
              <span className="status-metric">
                <span className={"status-dot " + (tauriRuntimeAvailable ? "status-dot-success" : "status-dot-warning")} aria-hidden="true" />
                {t("rail.bridge")}
                <b>{tauriRuntimeAvailable ? t("rail.desktop") : t("rail.preview")}</b>
              </span>
              <span className="status-metric status-metric-optional" title={currentModel ?? t("common.unavailable")}>
                {t("rail.model")}
                <b className="max-w-40 truncate">{currentModel ?? "—"}</b>
              </span>
              <span className="status-metric">
                {t("rail.messages")}
                <b>{messageCount}</b>
              </span>
            </div>
          </div>
          <div className="workspace-viewport">
            <Suspense
              fallback={
                <div
                  role="status"
                  aria-label={t("app.loadingWorkspace")}
                  className="flex h-full flex-1 flex-col gap-3 px-6 py-8"
                >
                  <span className="ui-skeleton block h-4 w-40" />
                  <span className="ui-skeleton block h-3 w-64" />
                  <span className="ui-skeleton mt-4 block h-24 w-full max-w-3xl" />
                  <span className="sr-only">{t("app.loadingWorkspace")}…</span>
                </div>
              }
            >
              <div key={activePanel} className="motion-panel-view h-full min-h-0 w-full">
                {activePanel === "chat" && <ChatPanel />}
                {activePanel === "run-center" && <RunCenterPanel />}
                {activePanel === "agents" && <AgentsPanel />}
                {activePanel === "context" && <ContextPanel />}
                {activePanel === "worktree" && <WorktreePanel />}
                {activePanel === "process" && <ProcessPanel />}
                {activePanel === "tools" && <ToolsPanel />}
                {activePanel === "debug" && <DebugPanel />}
                {activePanel === "memory" && <MemoryBrowser />}
                {activePanel === "settings" && <SettingsPanel />}
              </div>
            </Suspense>
          </div>
        </main>
        <WorkspaceRail open={workspaceRailOpen} onClose={closeWorkspaceRail} />
      </div>
    </ErrorBoundary>
  );
}
