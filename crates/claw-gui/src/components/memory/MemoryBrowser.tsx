import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { isTauriRuntimeAvailable, useAppStore } from "../../store/appStore";
import {
  Search,
  RefreshCw,
  Archive,
} from "lucide-react";
import { useI18n } from "@/i18n";
import { StateNotice } from "@/components/ui/StateNotice";
import type { MemorySearchResult } from "@/types/api";

interface MemoryStats {
  total_sessions: number;
  total_messages: number;
  total_tokens: number;
  db_size_mb: number;
  compression_ratio: number | null;
}

type SearchPhase = "idle" | "loading" | "success" | "error";

export function MemoryBrowser() {
  const triggerCompression = useAppStore((state) => state.triggerCompression);
  const { t } = useI18n();
  const [stats, setStats] = useState<MemoryStats | null>(null);
  const [statsError, setStatsError] = useState<string | null>(null);
  const [searchError, setSearchError] = useState<string | null>(null);
  const [compressionStatus, setCompressionStatus] = useState("");
  const [searchQuery, setSearchQuery] = useState("");
  const [searchResults, setSearchResults] = useState<MemorySearchResult[]>([]);
  const [isSearching, setIsSearching] = useState(false);
  const [searchPhase, setSearchPhase] = useState<SearchPhase>("idle");
  const [isRefreshing, setIsRefreshing] = useState(false);
  const [isCompressing, setIsCompressing] = useState(false);
  const refreshInFlight = useRef<Promise<void> | null>(null);
  const lastSearchQuery = useRef<string | null>(null);
  const searchRequestId = useRef(0);
  const activeSearchQuery = useRef<string | null>(null);
  const compressionInFlight = useRef<Promise<boolean> | null>(null);

  const loadStats = useCallback(() => {
    if (refreshInFlight.current) return refreshInFlight.current;
    const request = (async () => {
      setIsRefreshing(true);
      try {
        if (!isTauriRuntimeAvailable()) {
          setStats(null);
          setStatsError(t("panel.memoryUnavailable"));
          return;
        }
        const s = await invoke<MemoryStats>("get_stats");
        setStats(s);
        setStatsError(null);
      } catch (e) {
        setStatsError(String(e));
        console.error("Failed to load stats:", e);
      }
    })();
    refreshInFlight.current = request;
    const settle = () => {
      if (refreshInFlight.current !== request) return;
      refreshInFlight.current = null;
      setIsRefreshing(false);
    };
    void request.then(settle, settle);
    return request;
  }, [t]);

  useEffect(() => {
    void loadStats().catch(() => undefined);
  }, [loadStats]);

  const runSearch = async (query: string) => {
    const requestId = searchRequestId.current + 1;
    searchRequestId.current = requestId;
    activeSearchQuery.current = query;
    setIsSearching(true);
    setSearchError(null);
    setSearchPhase("loading");
    setSearchResults([]);
    try {
      if (!isTauriRuntimeAvailable()) {
        if (requestId !== searchRequestId.current) return;
        setSearchError(t("panel.memorySearchUnavailable"));
        setSearchPhase("error");
        return;
      }
      const results = await invoke<MemorySearchResult[]>("search_memory", {
        query,
        limit: 20,
      });
      if (requestId !== searchRequestId.current) return;
      setSearchResults(results);
      setSearchPhase("success");
    } catch (e) {
      if (requestId !== searchRequestId.current) return;
      setSearchResults([]);
      setSearchError(t("panel.memorySearchFailed", { error: String(e) }));
      setSearchPhase("error");
      console.error("Search failed:", e);
    } finally {
      if (requestId === searchRequestId.current) {
        activeSearchQuery.current = null;
        setIsSearching(false);
      }
    }
  };

  const handleSearch = () => {
    const query = searchQuery.trim();
    if (!query || activeSearchQuery.current === query) return;
    lastSearchQuery.current = query;
    void runSearch(query);
  };

  const retrySearch = () => {
    const query = lastSearchQuery.current;
    if (!query || activeSearchQuery.current === query) return;
    void runSearch(query);
  };

  const handleCompress = () => {
    if (compressionInFlight.current) return;
    setIsCompressing(true);
    setCompressionStatus(t("panel.compressing"));

    // Keep the single-flight guard scoped to the side-effecting compression call.
    // Stats refresh remains independently coalesced by loadStats().
    let compressionRequest: Promise<boolean>;
    try {
      compressionRequest = triggerCompression();
    } catch (error) {
      setCompressionStatus(t("panel.compressionUnavailable"));
      setIsCompressing(false);
      console.error("Compression failed:", error);
      return;
    }
    compressionInFlight.current = compressionRequest;
    const settle = () => {
      if (compressionInFlight.current === compressionRequest) compressionInFlight.current = null;
    };
    void compressionRequest.then(settle, settle);

    void (async () => {
      try {
        const success = await compressionRequest;
        setCompressionStatus(success ? t("panel.compressed") : t("panel.compressionUnavailable"));
        if (success) {
          const currentRefresh = refreshInFlight.current;
          if (currentRefresh) await currentRefresh;
          await loadStats();
        }
      } catch (error) {
        setCompressionStatus(t("panel.compressionUnavailable"));
        console.error("Compression failed:", error);
      } finally {
        setIsCompressing(false);
      }
    })();
  };

  const statValue = (value: number | string) => (stats ? value : statsError ? t("common.unavailable") : t("panel.loadingShort"));

  return (
    <div className="flex h-full flex-col overflow-hidden">
      {/* Header */}
      <header className="flex flex-wrap items-center justify-between gap-2 border-b border-border-primary px-4 py-3 sm:px-6">
        <div className="min-w-0">
          <p className="page-eyebrow">{t("nav.operations")}</p>
          <h1 className="ui-title mt-0.5">{t("panel.memoryBrowser")}</h1>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={handleCompress}
            disabled={isCompressing}
            aria-busy={isCompressing}
            className="ui-btn ui-btn-secondary min-h-11 px-3 text-sm"
          >
            <Archive className="h-4 w-4" aria-hidden="true" />
            {isCompressing ? t("panel.compressing") : t("panel.compress")}
          </button>
          <button
            type="button"
            aria-label={t("panel.refreshMemory")}
            onClick={() => { void loadStats().catch(() => undefined); }}
            disabled={isRefreshing}
            aria-busy={isRefreshing}
            className="ui-icon-btn min-h-11 min-w-11"
          >
            <RefreshCw className={`h-4 w-4 ${isRefreshing ? "animate-spin motion-reduce:animate-none" : ""}`} aria-hidden="true" />
          </button>
        </div>
      </header>

      <div className="panel-scroll flex-1 space-y-4 overflow-y-auto p-4 sm:p-6">
        {/* Stats band */}
        {statsError ? (
          <StateNotice
            tone="warning"
            code="Unavailable"
            title={t("panel.memoryStatsTitle")}
            description={statsError}
            action={isTauriRuntimeAvailable() ? (
              <button
                type="button"
                onClick={() => { void loadStats().catch(() => undefined); }}
                disabled={isRefreshing}
                aria-busy={isRefreshing}
                className="ui-btn ui-btn-secondary min-h-11 px-3 text-xs"
              >
                {t("common.retry")}
              </button>
            ) : undefined}
          />
        ) : (
        <div className="meter-band">
          <div className="meter-cell">
            <div className="ui-label">{t("panel.sessions")}</div>
            <div className="mt-1 font-mono text-base tabular-nums text-text-primary">
              {statValue(stats ? stats.total_sessions : t("panel.loadingShort"))}
            </div>
          </div>
          <div className="meter-cell">
            <div className="ui-label">{t("panel.messages")}</div>
            <div className="mt-1 font-mono text-base tabular-nums text-text-primary">
              {statValue(stats ? stats.total_messages : t("panel.loadingShort"))}
            </div>
          </div>
          <div className="meter-cell">
            <div className="ui-label">{t("panel.tokens")}</div>
            <div className="mt-1 font-mono text-base tabular-nums text-text-primary">
              {statValue(stats ? stats.total_tokens : t("panel.loadingShort"))}
            </div>
          </div>
          <div className="meter-cell">
            <div className="ui-label">{t("panel.dbSize")}</div>
            <div className="mt-1 font-mono text-base tabular-nums text-text-primary">
              {statValue(stats ? `${stats.db_size_mb.toFixed(2)} MB` : t("panel.loadingShort"))}
            </div>
          </div>
        </div>
        )}

        {/* Search */}
        <div className="ui-panel p-3">
          <h3 className="mb-2 flex items-center gap-2 text-sm font-medium text-text-secondary">
            <Search className="h-4 w-4 text-text-muted" aria-hidden="true" />
            {t("panel.memorySearch")}
          </h3>
          <div className="flex flex-wrap gap-2">
            <label htmlFor="memory-search" className="sr-only">{t("panel.searchMemory")}</label>
            <input
              id="memory-search"
              type="text"
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !e.nativeEvent.isComposing && e.keyCode !== 229) handleSearch();
              }}
              placeholder={t("panel.searchPlaceholder")}
              className="ui-field min-h-11 min-w-0 flex-1"
            />
            <button
              type="button"
              onClick={handleSearch}
              disabled={!searchQuery.trim() || activeSearchQuery.current === searchQuery.trim()}
              aria-busy={isSearching}
              className={"ui-btn min-h-11 px-4 text-sm " + (searchQuery.trim() ? "ui-btn-primary" : "ui-btn-secondary")}
            >
              {isSearching ? t("panel.searching") : t("panel.search")}
            </button>
          </div>

          {searchError && (
            <div className="mt-3">
              <StateNotice
                tone="danger"
                title={searchError}
                action={(
                  <button
                    type="button"
                    onClick={retrySearch}
                    disabled={isSearching}
                    aria-busy={isSearching}
                    className="ui-btn ui-btn-danger min-h-11 px-3 text-xs"
                  >
                    {t("common.retry")}
                  </button>
                )}
              />
            </div>
          )}

          {searchPhase !== "idle" && (
            <p className="mt-3 min-w-0 break-words text-xs text-text-muted">
              {t("panel.memoryQuery", { query: lastSearchQuery.current ?? "" })}
            </p>
          )}
          {/* Results */}
          {searchPhase === "success" && searchResults.length === 0 && (
            <p role="status" className="ui-empty text-sm">
              {t("panel.memorySearchNoResults")}
            </p>
          )}
          {searchResults.length > 0 && (
            <div className="mt-3 border-t border-border-primary">
              <p className="py-2 text-xs text-text-muted">{t("panel.memoryEvidence")}</p>
              {searchResults.map((result) => (
                <div key={result.id} className="flex flex-col gap-1 border-b border-border-subtle py-2 last:border-b-0">
                  <div className="flex min-w-0 items-center justify-between gap-3">
                    <span className="min-w-0 truncate font-mono text-[11px] text-text-muted">{result.id}</span>
                    <span className="shrink-0 font-mono text-[11px] text-text-secondary">
                      {t("panel.memoryRelevance", { value: result.score.toPrecision(3) })}
                    </span>
                  </div>
                  <p className="min-w-0 break-words text-sm text-text-primary">{result.content}</p>
                  <p className="min-w-0 whitespace-pre-wrap break-all text-xs text-text-muted">
                    {t("panel.memorySource", { source: typeof result.metadata?.source === "string" && result.metadata.source ? result.metadata.source : t("common.unavailable") })}
                  </p>
                  <p className="text-xs text-text-muted">
                    {t("panel.memoryRecorded")} {result.timestamp ? <time dateTime={result.timestamp}>{result.timestamp}</time> : t("common.unavailable")}
                  </p>
                </div>
              ))}
            </div>
          )}
        </div>

        {/* Compression Info */}
        <div className="ui-panel">
          <div className="ui-panel-header">
            <h3 className="ui-label">{t("panel.compressionStatus")}</h3>
          </div>
          <div className="p-3">
            <div className="flex items-center justify-between gap-3 text-sm">
              <span className="text-text-muted">{t("panel.compressionRatio")}</span>
              <span className="font-mono tabular-nums text-text-primary">
                {stats?.compression_ratio == null
                  ? t("common.unavailable")
                  : `${stats.compression_ratio.toFixed(2)}x`}
              </span>
            </div>
            {stats?.compression_ratio != null && (
              <div className="mt-2 h-1.5 overflow-hidden rounded bg-surface-inset">
                <div
                  className="motion-progress h-full bg-claw-500"
                  style={{
                    transform: `scaleX(${Math.min(stats.compression_ratio * 20, 100) / 100})`,
                  }}
                />
              </div>
            )}
            <p role="status" aria-live="polite" className="mt-2 min-h-5 text-sm text-text-muted">
              {compressionStatus}
            </p>
          </div>
        </div>
      </div>
    </div>
  );
}
