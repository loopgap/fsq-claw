import { useEffect, useLayoutEffect, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { isTauriRuntimeAvailable, useAppStore } from "@/store/appStore";
import { Check } from "lucide-react";
import { useI18n } from "@/i18n";

interface Props {
  onClose: () => void;
}

export function ModelSelector({ onClose }: Props) {
  const availableModels = useAppStore((state) => state.availableModels);
  const modelsStatus = useAppStore((state) => state.modelsStatus);
  const modelsError = useAppStore((state) => state.modelsError);
  const currentModel = useAppStore((state) => state.currentModel);
  const setModel = useAppStore((state) => state.setModel);
  const loadModels = useAppStore((state) => state.loadModels);
  const setActivePanel = useAppStore((state) => state.setActivePanel);
  const { t } = useI18n();
  const listRef = useRef<HTMLDivElement>(null);
  const optionRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const modelChangeInFlightRef = useRef(false);
  const disposedRef = useRef(false);
  const [activeIndex, setActiveIndex] = useState<number>(() => {
    const currentIndex = currentModel == null ? -1 : availableModels.indexOf(currentModel);
    return currentIndex >= 0 ? currentIndex : availableModels.length > 0 ? 0 : -1;
  });
  const [pendingModel, setPendingModel] = useState<string | null>(null);
  const [submittedModel, setSubmittedModel] = useState<string | null>(null);
  const [selectionError, setSelectionError] = useState<string | null>(null);
  const isLoading = modelsStatus === "loading";
  const isChanging = pendingModel !== null;
  const hasLoadError = modelsStatus === "error";
  const actionError = modelsError ?? selectionError;
  const hasActionError = Boolean(actionError) && !hasLoadError && modelsStatus !== "unavailable";
  const hasNoModels = (modelsStatus === "empty" || modelsStatus === "ready") && availableModels.length === 0;
  const showRefresh = !isLoading;

  const handleOptionKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    const key = event.key;
    if (key !== "ArrowDown" && key !== "ArrowUp" && key !== "Home" && key !== "End") return;
    const optionCount = availableModels.length;
    if (optionCount === 0) return;
    event.preventDefault();
    const eventTarget = event.target as HTMLButtonElement;
    const eventIndex = Number(eventTarget.dataset.index);
    const currentIndex = Number.isInteger(eventIndex) && eventIndex >= 0 && eventIndex < optionCount
      ? eventIndex
      : activeIndex >= 0 && activeIndex < optionCount
        ? activeIndex
        : 0;
    const nextIndex = key === "Home"
      ? 0
      : key === "End"
        ? optionCount - 1
        : key === "ArrowDown"
          ? (currentIndex + 1) % optionCount
          : (currentIndex - 1 + optionCount) % optionCount;
    const nextOption = optionRefs.current[nextIndex];
    if (!nextOption) return;
    setActiveIndex(nextIndex);
    nextOption.focus();
    if (typeof nextOption.scrollIntoView === "function") {
      nextOption.scrollIntoView({ block: "nearest", inline: "nearest", behavior: "auto" });
    }
  };

  useEffect(() => {
    loadModels();
  }, [loadModels]);

  useEffect(() => {
    disposedRef.current = false;
    return () => { disposedRef.current = true; };
  }, []);

  const handleModelSelection = async (model: string) => {
    if (modelChangeInFlightRef.current) return;
    if (model === currentModel) {
      onClose();
      return;
    }
    if (!isTauriRuntimeAvailable()) return;

    modelChangeInFlightRef.current = true;
    setPendingModel(model);
    setSelectionError(null);
    try {
      const accepted = await confirm(t("panel.modelChangeConfirm", { model }), {
        title: t("panel.modelChangeTitle"),
        kind: "warning",
      });
      if (!accepted || disposedRef.current) return;
      await setModel(model);
      // setModel 只登记治理提案，不切换 runtime 的模型。保持面板打开并说明
      // "已提交审批"，避免用关闭面板冒充"已切换"。
      if (!disposedRef.current) setSubmittedModel(model);
    } catch (error) {
      if (!disposedRef.current) setSelectionError(String(error));
    } finally {
      modelChangeInFlightRef.current = false;
      if (!disposedRef.current) setPendingModel(null);
    }
  };

  useLayoutEffect(() => {
    const currentIndex = currentModel == null ? -1 : availableModels.indexOf(currentModel);
    const targetIndex = currentIndex >= 0 ? currentIndex : availableModels.length > 0 ? 0 : -1;
    setActiveIndex(targetIndex);
    const target = targetIndex >= 0 ? optionRefs.current[targetIndex] : null;
    (target ?? listRef.current)?.focus();
    const handleEscape = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("keydown", handleEscape);
    return () => window.removeEventListener("keydown", handleEscape);
  }, [availableModels, currentModel, modelsStatus, onClose]);

  return (
    <div
      ref={listRef}
      id="model-selector-dialog"
      tabIndex={-1}
      className="ui-panel animate-slide-down absolute left-3 right-3 top-14 z-50 min-w-0 max-w-[calc(100vw-1.5rem)] p-1.5 shadow-xl motion-reduce:animate-none sm:left-auto sm:right-5 sm:w-80"
      role="dialog"
      aria-label={t("panel.selectModel")}
    >
      <div className="ui-label px-2.5 py-2">{t("panel.selectModel")}</div>
      {isLoading && (
        <div className="px-3 py-4 text-sm text-text-secondary" role="status" aria-busy="true">
          <p>{t("panel.loadingModels")}</p>
        </div>
      )}
      {modelsStatus === "unavailable" && (
        <div className="px-3 py-4 text-sm text-text-secondary" role="status">
          <p className="font-medium text-warning-500">{t("panel.modelUnavailable")}</p>
          {modelsError && <p className="mt-1 break-words text-xs text-text-muted">{modelsError}</p>}
        </div>
      )}
      {hasLoadError && (
        <div className="border border-danger-500/40 bg-danger-500/10 px-3 py-4 text-sm text-text-secondary" role="alert">
          <p className="font-medium text-danger-500">{t("panel.modelLoadFailed")}</p>
          {modelsError && <p className="mt-1 break-words text-xs text-text-muted">{modelsError}</p>}
        </div>
      )}
      {hasActionError && (
        <div className="border border-danger-500/40 bg-danger-500/10 px-3 py-4 text-sm text-text-secondary" role="alert">
          <p className="font-medium text-danger-500">{t("panel.modelChangeFailed")}</p>
          <p className="mt-1 break-words text-xs text-text-muted">{actionError}</p>
        </div>
      )}
      {hasNoModels && (
        <div className="px-3 py-4 text-sm text-text-muted" role="status">{t("panel.noModels")}</div>
      )}
      <div
        role="listbox"
        aria-label={t("panel.availableModels")}
        aria-busy={isLoading || isChanging}
        onKeyDown={handleOptionKeyDown}
        className="max-h-72 min-h-0 min-w-0 overflow-y-auto overscroll-contain"
      >
        {(modelsStatus === "ready" || modelsStatus === "loading") && availableModels.map((model, index) => (
          <button
            key={model}
            type="button"
            disabled={isChanging}
            onClick={() => void handleModelSelection(model)}
            className={"flex min-h-11 w-full items-center gap-3 border-l-2 px-3 py-2 text-sm transition-colors disabled:cursor-not-allowed disabled:opacity-60 " +
              (currentModel === model
                ? "border-claw-500 bg-surface-tertiary text-text-primary"
                : "border-transparent hover:bg-surface-hover/60")}
            role="option"
            aria-selected={currentModel === model}
            data-model={model}
            data-index={index}
            ref={(node) => {
              optionRefs.current[index] = node;
            }}
            tabIndex={activeIndex === index ? 0 : -1}
            onFocus={() => setActiveIndex(index)}
          >
            <div className="min-w-0 flex-1 text-left">
              <div className="truncate font-mono text-xs" title={model}>{model}</div>
            </div>
            {currentModel === model && <Check className="h-4 w-4 shrink-0 text-claw-500" aria-hidden="true" />}
          </button>
        ))}
      </div>
      {isChanging && (
        <div className="px-3 py-2 text-xs text-text-secondary" role="status" aria-live="polite">
          {t("panel.changingModel", { model: pendingModel ?? "" })}
        </div>
      )}
      {submittedModel && (
        <div className="px-3 py-2 text-xs text-text-secondary" role="status" aria-live="polite">
          <span className="block">{t("panel.governanceReviewDescription")}</span>
          <span className="mt-1 block font-mono text-text-muted">{submittedModel}</span>
          <button type="button" className="ui-btn ui-btn-secondary mt-2 min-h-11 w-full text-xs"
            onClick={() => { setActivePanel("debug"); onClose(); }}>
            {t("panel.openGovernanceReview")}
          </button>
        </div>
      )}
      {showRefresh && (
        <button
          type="button"
          disabled={isChanging}
          aria-busy={isChanging}
          onClick={() => {
            setSelectionError(null);
            void loadModels();
          }}
          className="ui-btn mt-1 min-h-11 w-full justify-start px-3 text-xs"
        >
          {modelsStatus === "error" ? t("common.retry") : t("common.refresh")}
        </button>
      )}
    </div>
  );
}
