import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { Activity, BookOpen, ChevronRight, CircleDot, Command, FolderTree, LoaderCircle, PanelRightClose, Radio, Settings2 } from "lucide-react";
import { ClawMark } from "@/components/BrandMark";
import { ProductGlyph } from "@/components/ProductGlyph";
import { WorkspacePath } from "@/components/workspace/WorkspacePath";
import { NAV_ITEMS } from "@/navigation";
import { isTauriRuntimeAvailable, useAppStore, type PanelId } from "@/store/appStore";
import { useI18n } from "@/i18n";

interface WorkspaceRailProps {
  open: boolean;
  onClose: (restoreTrigger?: boolean) => void;
}

const QUICK_ACCESS: readonly PanelId[] = ["run-center", "context", "debug"];

export function WorkspaceRail({ open, onClose }: WorkspaceRailProps) {
  const closeButtonRef = useRef<HTMLButtonElement>(null);
  const railRef = useRef<HTMLElement>(null);
  const openRef = useRef(open);
  openRef.current = open;
  const wasMobileViewportRef = useRef(
    typeof window !== "undefined"
      && typeof window.matchMedia === "function"
      && window.matchMedia("(max-width: 767px)").matches,
  );
  const [isCompactViewport, setIsCompactViewport] = useState(() =>
    typeof window !== "undefined"
      && typeof window.matchMedia === "function"
      && window.matchMedia("(max-width: 1279px)").matches,
  );
  const activePanel = useAppStore((state) => state.activePanel);
  const currentModel = useAppStore((state) => state.currentModel);
  const isLoading = useAppStore((state) => state.isLoading);
  const messageCount = useAppStore((state) => state.messages.length);
  const workspace = useAppStore((state) => state.workspace);
  const workspaceStatus = useAppStore((state) => state.workspaceStatus);
  const setActivePanel = useAppStore((state) => state.setActivePanel);
  const { t } = useI18n();
  const runtimeAvailable = isTauriRuntimeAvailable();
  const activeNavigation = NAV_ITEMS.find((item) => item.id === activePanel);

  useEffect(() => {
    if (typeof window.matchMedia !== "function") return undefined;
    const media = window.matchMedia("(max-width: 1279px)");
    const update = () => {
      const compact = media.matches;
      setIsCompactViewport(compact);
      if (!compact && open) onClose();
    };
    update();
    media.addEventListener("change", update);
    return () => media.removeEventListener("change", update);
  }, [onClose, open]);

  useEffect(() => {
    if (typeof window.matchMedia !== "function") return undefined;
    const media = window.matchMedia("(max-width: 767px)");
    const update = () => {
      const wasMobile = wasMobileViewportRef.current;
      const isMobile = media.matches;
      wasMobileViewportRef.current = isMobile;
      if (!wasMobile && isMobile && openRef.current) onClose();
    };
    update();
    media.addEventListener("change", update);
    return () => media.removeEventListener("change", update);
  }, [onClose]);

  useLayoutEffect(() => {
    const rail = railRef.current;
    if (rail) {
      (rail as HTMLElement & { inert: boolean }).inert = isCompactViewport && !open;
    }
    if (isCompactViewport && open) closeButtonRef.current?.focus();
  }, [isCompactViewport, open]);

  useEffect(() => {
    if (!isCompactViewport || !open) return undefined;

    const handleTab = (event: KeyboardEvent) => {
      if (event.key !== "Tab") return;
      const rail = railRef.current;
      if (!rail) return;
      const focusable = Array.from(
        rail.querySelectorAll<HTMLElement>(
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
      if (!rail.contains(active)) {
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
  }, [isCompactViewport, open]);

  return (
    <aside
      ref={railRef}
      id="workspace-context-rail"
      role={isCompactViewport && open ? "dialog" : undefined}
      aria-modal={isCompactViewport && open ? true : undefined}
      aria-label={t("rail.ariaLabel")}
      aria-hidden={isCompactViewport && !open ? true : undefined}
      className={`motion-panel workspace-rail fixed inset-y-0 right-0 z-drawer flex w-[min(20rem,92vw)] flex-col border-l border-border-primary bg-surface-sidebar shadow-2xl xl:static xl:z-auto xl:w-[var(--workspace-rail-width)] xl:translate-x-0 xl:shadow-none ${open ? "motion-panel-open translate-x-0" : "motion-panel-closed translate-x-full"}`}
    >
      <header className="flex min-h-16 shrink-0 items-center justify-between border-b border-border-primary px-4 py-2.5">
        <div className="flex min-w-0 items-center gap-2.5">
          <span className="workspace-rail-mark" aria-hidden="true"><ClawMark size={20} /></span>
          <div className="min-w-0">
            <p className="truncate text-sm font-semibold text-text-primary">{t("rail.title")}</p>
            <p className="truncate text-[10px] uppercase tracking-[0.16em] text-text-muted">{t("rail.subtitle")}</p>
          </div>
        </div>
        <button
          type="button"
          ref={closeButtonRef}
          onClick={() => onClose()}
          className="inline-flex min-h-11 min-w-11 items-center justify-center rounded-lg text-text-secondary transition-colors hover:bg-surface-hover hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400 xl:hidden"
          aria-label={t("rail.close")}
          title={t("rail.close")}
        >
          <PanelRightClose className="h-4 w-4" aria-hidden="true" />
        </button>
      </header>

      <div className="panel-scroll min-h-0 flex-1 space-y-5 px-3 py-4 sm:px-4">
        <section className="workspace-rail-section" aria-labelledby="rail-surface-heading">
          <div className="mb-2 flex items-center justify-between gap-3">
            <h2 id="rail-surface-heading" className="workspace-rail-label">{t("rail.currentSurface")}</h2>
            <CircleDot className="h-3.5 w-3.5 text-accent-cyan" aria-hidden="true" />
          </div>
          <div className="workspace-rail-card surface-card motion-surface">
            <p className="truncate text-sm font-semibold text-text-primary">{activeNavigation ? t(activeNavigation.labelKey) : t("common.workspace")}</p>
            <p className="mt-1 text-xs leading-5 text-text-secondary">{t("rail.surfaceDescription")}</p>
            <div className="mt-3 border-t border-border-subtle pt-3">
              <div className="flex items-center gap-2 text-[10px] font-semibold uppercase tracking-[0.14em] text-text-muted">
                <FolderTree className="h-3.5 w-3.5 text-accent-cyan" aria-hidden="true" />
                <span>{t("workspace.active")}</span>
                {workspaceStatus === "loading" && (
                  <LoaderCircle className="ml-auto h-3.5 w-3.5 animate-spin motion-reduce:animate-none" aria-label={t("workspace.loading")} />
                )}
              </div>
              {workspace ? (
                <WorkspacePath path={workspace.activeRoot} />
              ) : (
                <p className="mt-2 text-xs leading-5 text-text-muted" role="status">
                  {runtimeAvailable ? t("workspace.loading") : t("workspace.previewReadOnly")}
                </p>
              )}
              <button
                type="button"
                onClick={() => {
                  setActivePanel("worktree");
                  onClose(false);
                }}
                className="motion-press mt-3 inline-flex min-h-11 w-full items-center justify-center gap-2 rounded-lg border border-border-primary px-3 text-xs font-medium text-text-secondary hover:bg-surface-hover hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400"
              >
                <Settings2 className="h-4 w-4" aria-hidden="true" />
                {t("workspace.manage")}
              </button>
            </div>
          </div>
        </section>

        <section className="workspace-rail-section" aria-labelledby="rail-session-heading">
          <div className="mb-2 flex items-center justify-between gap-3">
            <h2 id="rail-session-heading" className="workspace-rail-label">{t("rail.sessionSignal")}</h2>
            <Radio className="h-3.5 w-3.5 text-accent-cyan" aria-hidden="true" />
          </div>
          <dl className="workspace-rail-card surface-card motion-surface grid grid-cols-2 gap-3">
            <div className="min-w-0">
              <dt className="workspace-rail-metric-label">{t("rail.model")}</dt>
              <dd className="mt-1 truncate font-mono text-xs text-text-primary" title={currentModel ?? undefined}>{currentModel ?? t("common.unavailable")}</dd>
            </div>
            <div>
              <dt className="workspace-rail-metric-label">{t("rail.messages")}</dt>
              <dd className="mt-1 font-mono text-xs tabular-nums text-text-primary">{messageCount}</dd>
            </div>
            <div>
              <dt className="workspace-rail-metric-label">{t("rail.runState")}</dt>
              <dd className="mt-1 text-xs font-medium text-text-primary">{isLoading ? t("rail.responding") : t("rail.ready")}</dd>
            </div>
            <div>
              <dt className="workspace-rail-metric-label">{t("rail.bridge")}</dt>
              <dd className={`mt-1 text-xs font-medium ${runtimeAvailable ? "text-success-500" : "text-accent-amber"}`}>
                {runtimeAvailable ? t("rail.desktop") : t("rail.preview")}
              </dd>
            </div>
          </dl>
        </section>

        <section className="workspace-rail-section" aria-labelledby="rail-quick-heading">
          <div className="mb-2 flex items-center justify-between gap-3">
            <h2 id="rail-quick-heading" className="workspace-rail-label">{t("rail.quickAccess")}</h2>
            <Activity className="h-3.5 w-3.5 text-accent-cyan" aria-hidden="true" />
          </div>
          <div className="space-y-1.5">
            {QUICK_ACCESS.map((panelId) => {
              const item = NAV_ITEMS.find((candidate) => candidate.id === panelId);
              if (!item) return null;
              return (
                <button
                  key={item.id}
                  type="button"
                  onClick={() => {
                    setActivePanel(item.id);
                    onClose(false);
                  }}
                  className="workspace-rail-link motion-press flex min-h-11 w-full items-center gap-3 rounded-lg px-3 py-2 text-left text-sm text-text-secondary hover:bg-surface-hover hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400"
                  aria-label={t("rail.openPanel", { panel: t(item.labelKey) })}
                >
                  <span className="workspace-rail-link-icon" aria-hidden="true"><ProductGlyph name={item.glyph} size={16} className="h-4 w-4" /></span>
                  <span className="flex-1">{t(item.labelKey)}</span>
                  <ChevronRight className="h-3.5 w-3.5 text-text-muted" aria-hidden="true" />
                </button>
              );
            })}
          </div>
        </section>

        <section className="workspace-rail-section" aria-labelledby="rail-shortcuts-heading">
          <div className="mb-2 flex items-center justify-between gap-3">
            <h2 id="rail-shortcuts-heading" className="workspace-rail-label">{t("rail.keyboardRhythm")}</h2>
            <Command className="h-3.5 w-3.5 text-accent-cyan" aria-hidden="true" />
          </div>
          <div className="workspace-rail-card surface-card motion-surface space-y-2">
            <div className="flex items-center justify-between gap-3 text-xs text-text-secondary"><span>{t("rail.navigatePanels")}</span><kbd className="workspace-key">Ctrl/⌘ 1–9</kbd></div>
            <div className="flex items-center justify-between gap-3 text-xs text-text-secondary"><span>{t("rail.collapseSidebar")}</span><kbd className="workspace-key">Ctrl/⌘ B</kbd></div>
            <div className="flex items-center justify-between gap-3 text-xs text-text-secondary"><span>{t("rail.closeDrawer")}</span><kbd className="workspace-key">Esc</kbd></div>
          </div>
        </section>

        <div className="flex items-start gap-2 rounded-lg border border-border-subtle bg-surface-inset/60 px-3 py-2.5 text-[11px] leading-5 text-text-muted">
          <BookOpen className="mt-0.5 h-3.5 w-3.5 shrink-0 text-accent-cyan" aria-hidden="true" />
          <span>{runtimeAvailable ? t("rail.liveData") : t("rail.previewData")}</span>
        </div>
      </div>
    </aside>
  );
}
