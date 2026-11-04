import { useCallback, useState, useEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { confirm } from "@tauri-apps/plugin-dialog";
import {
  applyGuiPresentation,
  isGuiPresentationConfig,
  isTauriRuntimeAvailable,
  useAppStore,
} from "@/store/appStore";
import { ProviderProjectionCard } from "@/components/provider/ProviderProjectionCard";
import {
  Settings,
  Palette,
  Type,
  Save,
  RotateCcw,
  LoaderCircle,
  RadioTower,
  AlertTriangle,
  CheckCircle2,
  Activity,
  Cpu,
  Database,
  FolderTree,
  ShieldCheck,
  SlidersHorizontal,
  Wrench,
} from "lucide-react";
import { useI18n } from "@/i18n";

interface GuiConfig {
  theme: string;
  font_size: number;
  sidebar_width: number;
  show_timestamps: boolean;
  compact_mode: boolean;
  streaming: boolean;
  model: string;
  workspace_root?: string;
  managed_workspaces?: string[];
}

export function SettingsPanel() {
  const [config, setConfig] = useState<GuiConfig | null>(null);
  const [loadStatus, setLoadStatus] = useState<"loading" | "ready" | "unavailable" | "error">("loading");
  const [loadError, setLoadError] = useState<string | null>(null);
  const [hasChanges, setHasChanges] = useState(false);
  const [saveState, setSaveState] = useState<"idle" | "saving" | "saved" | "error">("idle");
  const [saveError, setSaveError] = useState<string | null>(null);
  const configRevisionRef = useRef(0);
  const isDarkMode = useAppStore((state) => state.isDarkMode);
  const setDarkMode = useAppStore((state) => state.setDarkMode);
  const loadProviderProjection = useAppStore((state) => state.loadProviderProjection);
  const providerProjection = useAppStore((state) => state.providerProjection);
  const providerProjectionStatus = useAppStore((state) => state.providerProjectionStatus);
  const providerProjectionError = useAppStore((state) => state.providerProjectionError);
  const availableModels = useAppStore((state) => state.availableModels);
  const modelsStatus = useAppStore((state) => state.modelsStatus);
  const loadModels = useAppStore((state) => state.loadModels);
  const context = useAppStore((state) => state.context);
  const setActivePanel = useAppStore((state) => state.setActivePanel);
  const { locale, setLocale, t } = useI18n();

  const loadConfig = useCallback(async (discardUnsavedChanges = false) => {
    const configRevision = configRevisionRef.current;
    if (!isTauriRuntimeAvailable()) {
      setLoadStatus("unavailable");
      setLoadError(null);
      return;
    }
    setLoadStatus("loading");
    setLoadError(null);
    try {
      const c = await invoke<GuiConfig>("get_config");
      if (configRevision !== configRevisionRef.current) {
        setLoadStatus("ready");
        return;
      }
      if (isGuiPresentationConfig(c)) applyGuiPresentation(c);
      setDarkMode(c.theme !== "light");
      setConfig(c);
      if (discardUnsavedChanges) setHasChanges(false);
      setLoadStatus("ready");
    } catch (e) {
      console.error("Failed to load config:", e);
      setLoadStatus("error");
      setLoadError(String(e));
    }
  }, [setDarkMode]);

  useEffect(() => {
    loadConfig();
  }, [loadConfig]);

  useEffect(() => {
    void loadProviderProjection();
    void loadModels();
  }, [loadModels, loadProviderProjection]);

  const saveConfig = async () => {
    if (!config) return;
    const saveRevision = configRevisionRef.current;
    setSaveState("saving");
    setSaveError(null);
    try {
      await invoke("update_config", {
        patch: {
          agent: { stream: config.streaming },
          tui: {
            theme: config.theme,
            show_timestamps: config.show_timestamps,
            compact_mode: config.compact_mode,
          },
          gui: {
            font_size: config.font_size,
            sidebar_width: config.sidebar_width,
          },
          ...(config.workspace_root && config.managed_workspaces ? {
            workspace: {
              root: config.workspace_root,
              managed_roots: config.managed_workspaces,
            },
          } : {}),
        },
      });
      if (configRevisionRef.current !== saveRevision) {
        setSaveState("idle");
        return;
      }
      setHasChanges(false);
      setSaveState("saved");
    } catch (e) {
      console.error("Failed to save config:", e);
      setSaveState("error");
      setSaveError(String(e));
    }
  };

  const updateConfig = (updates: Partial<GuiConfig>) => {
    if (!config) return;
    configRevisionRef.current += 1;
    setConfig((prev) => {
      if (!prev) return null;
      const next = { ...prev, ...updates };
      if (isGuiPresentationConfig(next)) applyGuiPresentation(next);
      return next;
    });
    setHasChanges(true);
    if (saveState !== "saving") {
      setSaveState("idle");
      setSaveError(null);
    }
  };

  const reloadConfig = async () => {
    if (hasChanges) {
      try {
        const accepted = await confirm(t("settings.reloadDiscardConfirm"), {
          title: t("settings.reload"),
          kind: "warning",
        });
        if (!accepted) return;
      } catch (error) {
        console.error("Failed to confirm settings reload:", error);
        setLoadStatus("error");
        setLoadError(String(error));
        return;
      }
    }
    await loadConfig(hasChanges);
  };

  if (!config) {
    const isLoadError = loadStatus === "error";
    const isLoading = loadStatus === "loading";
    return (
      <div className="h-full min-w-0 overflow-y-auto p-4 sm:p-6">
        <div className="mx-auto max-w-5xl space-y-6">
          <header>
            <h1 className="text-2xl font-semibold">{t("settings.title")}</h1>
            <p className="mt-1 text-sm text-text-muted">{t("settings.description")}</p>
          </header>
          <div
            className={`rounded-xl border p-4 text-sm text-text-secondary ${
              isLoadError
                ? "border-danger-500/30 bg-danger-500/10"
                : isLoading
                  ? "border-border-primary bg-surface-secondary"
                  : "border-warning-500/30 bg-warning-500/10"
            }`}
            role={isLoadError ? "alert" : "status"}
            aria-busy={isLoading ? "true" : undefined}
          >
            <div className="flex items-start gap-3">
              {isLoading ? (
                <LoaderCircle className="mt-0.5 h-4 w-4 shrink-0 animate-spin text-text-secondary motion-reduce:animate-none" aria-hidden="true" />
              ) : (
                <AlertTriangle className={`mt-0.5 h-4 w-4 shrink-0 ${isLoadError ? "text-danger-500" : "text-warning-500"}`} aria-hidden="true" />
              )}
              <div className="min-w-0 flex-1">
                <p className={`font-medium ${isLoadError ? "text-danger-500" : isLoading ? "text-text-primary" : "text-warning-500"}`}>
                  {isLoading ? t("settings.loading") : isLoadError ? t("settings.loadFailed") : t("settings.unavailable")}
                </p>
                {isLoadError && <p className="mt-1">{t("settings.loadFailedDescription")}</p>}
                {loadStatus === "unavailable" && <p className="mt-1">{t("settings.unavailableDescription")}</p>}
                {loadError && <p className="mt-2 break-words text-xs text-text-muted">{loadError}</p>}
                {isLoadError && (
                  <button
                    type="button"
                    onClick={() => void loadConfig()}
                    className="mt-3 inline-flex min-h-11 items-center gap-2 rounded-lg border border-border-primary px-3 text-sm text-text-primary transition-colors hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400"
                  >
                    <RotateCcw className="h-4 w-4" aria-hidden="true" />
                    {t("common.retry")}
                  </button>
                )}
              </div>
            </div>
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className="settings-shell flex h-full min-w-0 flex-col overflow-hidden">
      {/* Header */}
      <header className="settings-header flex min-h-16 flex-wrap items-center justify-between gap-3 border-b border-border-primary bg-surface-secondary/50 px-4 py-3 backdrop-blur-sm sm:px-6">
        <div className="flex min-w-0 items-center gap-3">
          <Settings className="h-5 w-5 shrink-0 text-claw-400" />
          <div className="min-w-0">
            <h1 className="truncate text-lg font-semibold">{t("settings.title")}</h1>
            <p className="hidden truncate text-xs text-text-muted sm:block">{t("settings.description")}</p>
          </div>
        </div>
        <div className="flex min-w-0 flex-1 flex-wrap items-center justify-end gap-2">
          {hasChanges && (
            <button
              type="button"
              onClick={() => void saveConfig()}
              disabled={saveState === "saving" || loadStatus === "loading"}
              className="inline-flex min-h-11 items-center gap-2 rounded-lg bg-claw-600 px-4 py-2 text-sm text-white transition-colors hover:bg-claw-500 disabled:cursor-wait disabled:opacity-60"
            >
              {saveState === "saving" ? <LoaderCircle className="h-4 w-4 animate-spin motion-reduce:animate-none" /> : <Save className="h-4 w-4" />}
              {saveState === "saving" ? t("common.saving") : t("common.save")}
            </button>
          )}
          {saveState === "saved" && (
            <span className="inline-flex min-h-11 max-w-full min-w-0 items-center gap-1 text-xs text-success-500" role="status">
              <CheckCircle2 className="h-4 w-4 shrink-0" aria-hidden="true" />
              <span className="break-words">{t("common.saved")}</span>
            </span>
          )}
          {saveError && (
            <span className="inline-flex min-h-11 max-w-full min-w-0 items-center gap-1 text-xs text-danger-500" role="alert" title={saveError}>
              <AlertTriangle className="h-4 w-4 shrink-0" aria-hidden="true" />
              <span className="break-words">{t("settings.saveFailed")}</span>
            </span>
          )}
          <button
            type="button"
            onClick={() => void reloadConfig()}
            disabled={loadStatus === "loading"}
            className="inline-flex min-h-11 min-w-11 shrink-0 items-center justify-center rounded-lg text-text-secondary transition-colors hover:bg-surface-hover hover:text-text-primary disabled:cursor-wait disabled:opacity-60"
            aria-label={t("settings.reload")}
            title={t("settings.reload")}
          >
            {loadStatus === "loading" ? <LoaderCircle className="h-4 w-4 animate-spin motion-reduce:animate-none" aria-hidden="true" /> : <RotateCcw className="h-4 w-4" aria-hidden="true" />}
          </button>
        </div>
      </header>

      <div className="panel-scroll min-h-0 flex-1 space-y-6 p-4 sm:p-6">
        {loadStatus === "loading" && (
          <div className="flex items-center gap-2 rounded-xl border border-border-primary bg-surface-secondary p-4 text-sm text-text-secondary" role="status" aria-busy="true">
            <LoaderCircle className="h-4 w-4 shrink-0 animate-spin motion-reduce:animate-none" aria-hidden="true" />
            {t("settings.loading")}
          </div>
        )}
        {loadStatus === "error" && (
          <div className="rounded-xl border border-danger-500/30 bg-danger-500/10 p-4 text-sm text-text-secondary" role="alert">
            <div className="flex items-start gap-3">
              <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-danger-500" aria-hidden="true" />
              <div className="min-w-0 flex-1">
                <p className="font-medium text-danger-500">{t("settings.reloadFailed")}</p>
                <p className="mt-1">{t("settings.reloadFailedDescription")}</p>
                {loadError && <p className="mt-2 break-words text-xs text-text-muted">{loadError}</p>}
                <button
                  type="button"
                  onClick={() => void reloadConfig()}
                  className="mt-3 inline-flex min-h-11 items-center gap-2 rounded-lg border border-border-primary px-3 text-sm text-text-primary transition-colors hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400"
                >
                  <RotateCcw className="h-4 w-4" aria-hidden="true" />
                  {t("common.retry")}
                </button>
              </div>
            </div>
          </div>
        )}
        <SettingsSection icon={Cpu} title={t("settings.modelProvider")}>
          <SelectSetting
            label={t("settings.model")}
            description={t("settings.modelDescription")}
            value={config.model}
            options={[
              { value: config.model, label: config.model },
              ...availableModels.filter((model) => model !== config.model).map((model) => ({ value: model, label: model })),
            ]}
            onChange={(value) => updateConfig({ model: value })}
          />
          <div className="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-border-subtle bg-surface-inset/50 px-3 py-2.5 text-xs text-text-muted">
            <span>{modelsStatus === "loading" ? t("settings.modelsLoading") : modelsStatus === "ready" ? t("settings.modelsReady", { count: availableModels.length }) : t("settings.modelsFallback")}</span>
            <button type="button" onClick={() => void loadModels()} className="inline-flex min-h-11 items-center gap-2 rounded-lg px-3 text-text-secondary hover:bg-surface-hover hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent-cyan">
              <Activity className="h-4 w-4" aria-hidden="true" />
              {t("settings.refreshModels")}
            </button>
          </div>
          <ProviderProjectionCard
            projection={providerProjection}
            status={providerProjectionStatus}
            error={providerProjectionError}
            onRetry={() => void loadProviderProjection()}
          />
        </SettingsSection>

        {/* Workspace */}
        <SettingsSection icon={FolderTree} title={t("settings.workspace")}>
          <SelectSetting
            label={t("settings.activeWorkspace")}
            description={t("settings.activeWorkspaceDescription")}
            value={config.workspace_root ?? ""}
            options={(config.managed_workspaces ?? [config.workspace_root ?? "."]).map((root) => ({ value: root, label: root }))}
            onChange={(value) => updateConfig({ workspace_root: value })}
          />
          <div className="rounded-lg border border-border-subtle bg-surface-inset/50 px-3 py-3 text-xs leading-5 text-text-muted">
            {t("settings.workspaceSaveHint", { count: config.managed_workspaces?.length ?? 0 })}
          </div>
        </SettingsSection>

        {/* Appearance */}
        <SettingsSection icon={Palette} title={t("settings.appearance")}>
          <SelectSetting
            label={t("settings.language")}
            description={t("settings.languageDescription")}
            value={locale}
            options={[
              { value: "en", label: t("settings.english") },
              { value: "zh-CN", label: t("settings.simplifiedChinese") },
            ]}
            onChange={(value) => setLocale(value as "en" | "zh-CN")}
          />
          <ToggleSetting
            label={t("settings.darkMode")}
            description={t("settings.darkModeDescription")}
            value={isDarkMode}
            onChange={(isDark) => {
              updateConfig({ theme: isDark ? "dark" : "light" });
              setDarkMode(isDark);
            }}
          />
          <RangeSetting
            label={t("settings.fontSize")}
            description={t("settings.fontSizeDescription")}
            value={config.font_size}
            min={10}
            max={24}
            onChange={(v) => updateConfig({ font_size: v })}
          />
          <RangeSetting
            label={t("settings.sidebarWidth")}
            description={t("settings.sidebarWidthDescription")}
            value={config.sidebar_width}
            min={200}
            max={400}
            onChange={(v) => updateConfig({ sidebar_width: v })}
          />
        </SettingsSection>

        {/* Chat */}
        <SettingsSection icon={Type} title={t("settings.chat")}>
          <ToggleSetting
            label={t("settings.timestamps")}
            description={t("settings.timestampsDescription")}
            value={config.show_timestamps}
            onChange={(v) => updateConfig({ show_timestamps: v })}
          />
          <ToggleSetting
            label={t("settings.compactMode")}
            description={t("settings.compactModeDescription")}
            value={config.compact_mode}
            onChange={(v) => updateConfig({ compact_mode: v })}
          />
          <ToggleSetting
            label={t("settings.streaming")}
            description={t("settings.streamingDescription")}
            value={config.streaming}
            onChange={(v) => updateConfig({ streaming: v })}
          />
        </SettingsSection>

        <SettingsSection icon={SlidersHorizontal} title={t("settings.contextAndMemory")}>
          {/* Without a durable context projection these stay Unavailable; no
              invented token budget or compression policy is shown. */}
          <MetricSetting label={t("settings.contextUsage")} value={context ? `${context.totalTokens.toLocaleString()} / ${context.maxTokens.toLocaleString()} tokens` : t("common.unavailable")} />
          <MetricSetting label={t("settings.autoCompression")} value={context?.autoCompress == null ? t("common.unavailable") : context.autoCompress ? t("settings.enabled") : t("settings.disabled")} />
          <MetricSetting label={t("settings.compressionThreshold")} value={context?.compressionThreshold == null ? t("common.unavailable") : `${Math.round(context.compressionThreshold * 100)}%`} />
          <button type="button" onClick={() => setActivePanel("context")} className="inline-flex min-h-11 items-center gap-2 rounded-lg border border-border-primary px-3 text-sm text-text-secondary hover:bg-surface-hover hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent-cyan">
            <Database className="h-4 w-4" aria-hidden="true" />
            {t("settings.openContext")}
          </button>
        </SettingsSection>

        <SettingsSection icon={ShieldCheck} title={t("settings.toolsAndPermissions")}>
          <div className="flex items-start gap-3 rounded-lg border border-border-subtle bg-surface-inset/50 px-3 py-3 text-xs leading-5 text-text-muted">
            <ShieldCheck className="mt-0.5 h-4 w-4 shrink-0 text-accent-cyan" aria-hidden="true" />
            <span>{t("settings.toolsProjectionHint")}</span>
          </div>
          <div className="flex flex-wrap gap-2">
            <button type="button" onClick={() => setActivePanel("tools")} className="inline-flex min-h-11 items-center gap-2 rounded-lg border border-border-primary px-3 text-sm text-text-secondary hover:bg-surface-hover hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent-cyan">
              <Wrench className="h-4 w-4" aria-hidden="true" />
              {t("settings.openTools")}
            </button>
            <button type="button" onClick={() => setActivePanel("debug")} className="inline-flex min-h-11 items-center gap-2 rounded-lg border border-border-primary px-3 text-sm text-text-secondary hover:bg-surface-hover hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent-cyan">
              <Activity className="h-4 w-4" aria-hidden="true" />
              {t("settings.openDiagnostics")}
            </button>
          </div>
        </SettingsSection>

        <SettingsSection icon={RadioTower} title={t("settings.runtimeDiagnostics")}>
          <MetricSetting label={t("settings.runtimeState")} value={isTauriRuntimeAvailable() ? t("settings.connected") : t("settings.unavailable")} />
          <div className="flex items-start gap-3 rounded-lg border border-border-subtle bg-surface-inset/50 px-3 py-3 text-xs leading-5 text-text-muted">
            <Database className="mt-0.5 h-4 w-4 shrink-0 text-accent-cyan" aria-hidden="true" />
            <span>{t("settings.runtimeDiagnosticsHint")}</span>
          </div>
        </SettingsSection>
      </div>
    </div>
  );
}

function SettingsSection({
  icon: Icon,
  title,
  children,
}: {
  icon: typeof Settings;
  title: string;
  children: React.ReactNode;
}) {
  return (
    <section className="settings-card glass-panel p-4 sm:p-5">
      <h2 className="settings-section-title mb-4 flex items-center gap-2 text-sm font-semibold text-text-primary">
        <Icon className="h-4 w-4 text-accent-cyan" aria-hidden="true" />
        {title}
      </h2>
      <div className="space-y-4">{children}</div>
    </section>
  );
}

function SelectSetting({
  label,
  description,
  value,
  options,
  onChange,
}: {
  label: string;
  description: string;
  value: string;
  options: Array<{ value: string; label: string }>;
  onChange: (value: string) => void;
}) {
  return (
    <div className="settings-row motion-surface flex flex-wrap items-center justify-between gap-3">
      <div className="min-w-0">
        <div className="text-sm font-medium text-text-primary">{label}</div>
        <div className="mt-1 text-xs leading-5 text-text-muted">{description}</div>
      </div>
      <select
        value={value}
        onChange={(event) => onChange(event.target.value)}
        className="settings-select min-h-11 min-w-32 rounded-lg border border-border-primary bg-surface-tertiary px-3 py-2 text-sm text-text-primary"
        aria-label={label}
      >
        {options.map((option) => <option key={option.value} value={option.value}>{option.label}</option>)}
      </select>
    </div>
  );
}

function ToggleSetting({
  label,
  description,
  value,
  onChange,
}: {
  label: string;
  description: string;
  value: boolean;
  onChange: (v: boolean) => void;
}) {
  const { t } = useI18n();
  return (
    <div className="settings-row motion-surface flex items-center justify-between gap-4">
      <div className="min-w-0">
        <div className="text-sm font-medium text-text-primary">{label}</div>
        <div className="mt-1 text-xs leading-5 text-text-muted">{description}</div>
      </div>
      <button
        type="button"
        onClick={() => onChange(!value)}
        role="switch"
        aria-checked={value}
        aria-label={label}
        title={`${label}: ${value ? t("settings.toggleOn") : t("settings.toggleOff")}`}
        className={`settings-toggle relative inline-flex min-h-11 min-w-[3.5rem] shrink-0 items-center rounded-full p-1 transition-colors ${
          value ? "bg-claw-600" : "bg-surface-tertiary"
        }`}
      >
        <div
          aria-hidden="true"
          className={`h-5 w-5 rounded-full bg-white shadow-sm transition-transform ${
            value ? "translate-x-7" : "translate-x-0"
          }`}
        />
      </button>
    </div>
  );
}

function RangeSetting({
  label,
  description,
  value,
  min,
  max,
  onChange,
}: {
  label: string;
  description: string;
  value: number;
  min: number;
  max: number;
  onChange: (v: number) => void;
}) {
  return (
    <div className="settings-row motion-surface">
      <div className="mb-2 flex items-center justify-between gap-3">
        <div className="min-w-0">
          <div className="text-sm font-medium text-text-primary">{label}</div>
          <div className="mt-1 text-xs leading-5 text-text-muted">{description}</div>
        </div>
        <output className="shrink-0 font-mono text-sm tabular-nums text-text-primary">{value}px</output>
      </div>
      <input
        aria-label={label}
        type="range"
        min={min}
        max={max}
        value={value}
        onChange={(e) => onChange(Number(e.target.value))}
        className="settings-range h-2 w-full cursor-pointer appearance-none rounded-full bg-surface-tertiary accent-claw-500"
      />
    </div>
  );
}

function MetricSetting({ label, value }: { label: string; value: string }) {
  return (
    <div className="settings-row motion-surface flex items-center justify-between gap-4">
      <span className="text-sm text-text-secondary">{label}</span>
      <span className="max-w-[60%] truncate font-mono text-xs text-text-primary" title={value}>{value}</span>
    </div>
  );
}
