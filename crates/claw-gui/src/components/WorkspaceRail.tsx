import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { LoaderCircle, PanelRightClose } from "lucide-react";
import { ClawMark } from "@/components/BrandMark";
import { WorkspacePath } from "@/components/workspace/WorkspacePath";
import { isTauriRuntimeAvailable, useAppStore } from "@/store/appStore";
import { useI18n } from "@/i18n";

interface WorkspaceRailProps {
  open: boolean;
  onClose: (restoreTrigger?: boolean) => void;
}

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
  const currentModel = useAppStore((state) => state.currentModel);
  const isLoading = useAppStore((state) => state.isLoading);
  const messageCount = useAppStore((state) => state.messages.length);
  const workspace = useAppStore((state) => state.workspace);
  const workspaceStatus = useAppStore((state) => state.workspaceStatus);
  const setActivePanel = useAppStore((state) => state.setActivePanel);
  const { t } = useI18n();
  const runtimeAvailable = isTauriRuntimeAvailable();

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
      className={"motion-panel workspace-rail fixed inset-y-0 right-0 z-drawer flex w-[min(20rem,92vw)] flex-col border-l border-border-primary bg-surface-sidebar xl:static xl:z-auto xl:w-[var(--workspace-rail-width)] xl:translate-x-0 xl:shadow-none " +
        (open ? "motion-panel-open translate-x-0" : "motion-panel-closed translate-x-full")}
    >
      <header className="flex min-h-14 shrink-0 items-center justify-between border-b border-border-primary px-4 py-2">
        <div className="flex min-w-0 items-center gap-2.5">
          <span className="workspace-rail-mark" aria-hidden="true"><ClawMark size={16} /></span>
          <div className="min-w-0">
            <p className="truncate text-sm font-semibold text-text-primary">{t("rail.title")}</p>
            <p className="truncate font-mono text-[10px] text-text-muted">{t("rail.subtitle")}</p>
          </div>
        </div>
        <button
          type="button"
          ref={closeButtonRef}
          onClick={() => onClose()}
          className="ui-icon-btn xl:hidden"
          aria-label={t("rail.close")}
          title={t("rail.close")}
        >
          <PanelRightClose className="h-4 w-4" aria-hidden="true" />
        </button>
      </header>

      <div className="panel-scroll flex min-h-0 flex-1 flex-col overflow-y-auto px-4 py-4">
        <section className="inspector-section" aria-labelledby="rail-workspace-heading">
          <div className="inspector-head">
            <h2 id="rail-workspace-heading" className="inspector-title">{t("workspace.active")}</h2>
            {workspaceStatus === "loading" && (
              <LoaderCircle className="h-3.5 w-3.5 animate-spin text-text-muted motion-reduce:animate-none" aria-label={t("workspace.loading")} />
            )}
          </div>
          {workspace ? (
            <WorkspacePath path={workspace.activeRoot} />
          ) : (
            <p className="mt-2 font-mono text-[10px] leading-4 text-text-muted" role="status">
              {runtimeAvailable ? t("workspace.loading") : t("workspace.desktopRequired")}
            </p>
          )}
          <button
            type="button"
            onClick={() => {
              setActivePanel("worktree");
              onClose(false);
            }}
            className="ui-btn ui-btn-secondary mt-3 w-full text-xs"
          >
            {t("workspace.manage")}
          </button>
        </section>

        <section className="inspector-section" aria-labelledby="rail-session-heading">
          <div className="inspector-head">
            <h2 id="rail-session-heading" className="inspector-title">{t("rail.sessionSignal")}</h2>
            <span className={"status-dot " + (runtimeAvailable ? "status-dot-success" : "status-dot-warning")} aria-hidden="true" />
          </div>
          <dl className="inspector-metrics">
            <div className="inspector-metric inspector-metric-wide">
              <dt className="inspector-metric-label">{t("rail.model")}</dt>
              <dd className="inspector-metric-value truncate" title={currentModel ?? undefined}>
                {currentModel ?? "—"}
              </dd>
            </div>
            <div className="inspector-metric">
              <dt className="inspector-metric-label">{t("rail.messages")}</dt>
              <dd className="inspector-metric-value tabular-nums">{messageCount}</dd>
            </div>
            <div className="inspector-metric">
              <dt className="inspector-metric-label">{t("rail.runState")}</dt>
              <dd className="inspector-metric-value">{isLoading ? t("rail.responding") : t("rail.ready")}</dd>
            </div>
            <div className="inspector-metric inspector-metric-wide">
              <dt className="inspector-metric-label">{t("rail.bridge")}</dt>
              <dd className={"inspector-metric-value " + (runtimeAvailable ? "text-success-500" : "text-warning-500")}>
                {runtimeAvailable ? t("rail.desktop") : t("rail.preview")}
              </dd>
            </div>
          </dl>
        </section>

        <div className="mt-auto border-t border-border-subtle pt-3">
          <p className="inspector-title mb-2">{t("rail.keyboardRhythm")}</p>
          <div className="space-y-1.5 font-mono text-[10px] text-text-muted">
            <div className="flex items-center justify-between gap-3"><span>{t("rail.navigatePanels")}</span><span className="text-text-secondary">Ctrl/⌘ 1–9</span></div>
            <div className="flex items-center justify-between gap-3"><span>{t("rail.collapseSidebar")}</span><span className="text-text-secondary">Ctrl/⌘ B</span></div>
            <div className="flex items-center justify-between gap-3"><span>{t("rail.closeDrawer")}</span><span className="text-text-secondary">Esc</span></div>
          </div>
          <p className="mt-3 font-mono text-[10px] leading-4 text-text-muted">
            {runtimeAvailable ? t("rail.liveData") : t("rail.previewData")}
          </p>
        </div>
      </div>
    </aside>
  );
}
