import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { isTauriRuntimeAvailable, useAppStore } from "../../store/appStore";
import {
  Database,
  Search,
  Layers,
  Clock,
  HardDrive,
  RefreshCw,
  Archive,
} from "lucide-react";
import { useI18n } from "@/i18n";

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
  const [searchResults, setSearchResults] = useState<any[]>([]);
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
      const results = await invoke<any[]>("search_memory", {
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

  return (
    <div className="flex flex-col h-full overflow-hidden">
      {/* Header */}
      <header className="flex items-center justify-between px-6 py-3 border-b border-border-primary bg-surface-secondary/50">
        <div className="flex items-center gap-3">
          <Database className="w-5 h-5 text-claw-400" />
          <h1 className="text-lg font-semibold">{t("panel.memoryBrowser")}</h1>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={handleCompress}
            disabled={isCompressing}
            aria-busy={isCompressing}
            className="flex min-h-11 items-center gap-2 rounded-lg bg-surface-tertiary px-3 py-1.5 text-sm transition-colors hover:bg-surface-hover disabled:cursor-wait disabled:opacity-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400"
          >
            <Archive className="w-4 h-4" />
            {isCompressing ? t("panel.compressing") : t("panel.compress")}
          </button>
          <button
            type="button"
            aria-label={t("panel.refreshMemory")}
            onClick={() => { void loadStats().catch(() => undefined); }}
            disabled={isRefreshing}
            aria-busy={isRefreshing}
            className="min-h-11 min-w-11 rounded-lg p-2 transition-colors hover:bg-surface-hover disabled:cursor-wait disabled:opacity-50"
          >
            <RefreshCw className={`w-4 h-4 ${isRefreshing ? "animate-spin motion-reduce:animate-none" : ""}`} />
          </button>
        </div>
      </header>

      <div className="flex-1 overflow-y-auto p-6 space-y-6">
        {/* Stats Grid */}
        <div className="grid grid-cols-2 lg:grid-cols-4 gap-4">
          <StatCard icon={Layers} label={t("panel.sessions")} value={stats ? stats.total_sessions : statsError ? t("common.unavailable") : t("panel.loadingShort")} />
          <StatCard icon={Clock} label={t("panel.messages")} value={stats ? stats.total_messages : statsError ? t("common.unavailable") : t("panel.loadingShort")} />
          <StatCard icon={Database} label={t("panel.tokens")} value={stats ? stats.total_tokens : statsError ? t("common.unavailable") : t("panel.loadingShort")} />
          <StatCard
            icon={HardDrive}
            label="DB Size"
            value={stats ? `${stats.db_size_mb.toFixed(2)} MB` : statsError ? t("common.unavailable") : t("panel.loadingShort")}
          />
        </div>
        {statsError && (
          <p role="alert" className="text-sm text-red-300">
            {t("panel.memoryStatisticsUnavailable", { error: statsError })}
          </p>
        )}

        {/* Search */}
        <div className="glass-panel p-4">
          <h3 className="text-sm font-medium text-text-secondary mb-3 flex items-center gap-2">
            <Search className="w-4 h-4" />
            {t("panel.semanticSearch")}
          </h3>
          <div className="flex gap-2">
            <label htmlFor="memory-search" className="sr-only">{t("panel.searchMemory")}</label>
            <input
              id="memory-search"
              type="text"
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              onKeyDown={(e) => e.key === "Enter" && handleSearch()}
              placeholder={t("panel.searchPlaceholder")}
              className="flex-1 bg-surface-tertiary border border-border-primary rounded-lg px-4 py-2 text-sm focus:outline-none focus:ring-2 focus:ring-claw-500/50"
            />
            <button
              type="button"
              onClick={handleSearch}
              disabled={!searchQuery.trim() || activeSearchQuery.current === searchQuery.trim()}
              aria-busy={isSearching}
              className="min-h-11 px-4 py-2 bg-claw-600 hover:bg-claw-500 disabled:cursor-not-allowed disabled:opacity-50 rounded-lg transition-colors text-sm"
            >
              {isSearching ? t("panel.searching") : t("panel.search")}
            </button>
          </div>

          {searchError && (
            <div role="alert" className="mt-3 flex flex-wrap items-center justify-between gap-3 text-sm text-red-300">
              <span className="break-words">{searchError}</span>
              <button
                type="button"
                onClick={retrySearch}
                disabled={isSearching}
                aria-busy={isSearching}
                className="inline-flex min-h-11 items-center rounded px-3 text-sm text-blue-400 hover:bg-blue-950/40 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 disabled:cursor-wait disabled:opacity-50"
              >
                {t("common.retry")}
              </button>
            </div>
          )}

          {/* Results */}
          {searchPhase === "success" && searchResults.length === 0 && (
            <p role="status" className="mt-3 text-sm text-text-secondary">
              {t("panel.memorySearchNoResults")}
            </p>
          )}
          {searchResults.length > 0 && (
            <div className="mt-4 space-y-2">
              {searchResults.map((result, i) => (
                <div
                  key={i}
                  className="p-3 bg-surface-primary rounded-lg border border-border-primary"
                >
                  <div className="flex items-center justify-between mb-1">
                    <span className="text-xs text-text-muted">{result.id}</span>
                    <span className="text-xs text-claw-400">
                      {t("panel.score", { value: (result.score * 100).toFixed(1) })}
                    </span>
                  </div>
                  <p className="text-sm text-text-primary">{result.content}</p>
                </div>
              ))}
            </div>
          )}
        </div>

        {/* Compression Info */}
        <div className="glass-panel p-4">
          <h3 className="text-sm font-medium text-text-secondary mb-3">
            {t("panel.compressionStatus")}
          </h3>
          <div className="flex items-center gap-4">
            <div className="flex-1">
              <div className="flex justify-between text-sm mb-1">
                <span className="text-text-muted">{t("panel.compressionRatio")}</span>
                <span className="font-mono">
                  {stats?.compression_ratio == null
                    ? t("common.unavailable")
                    : `${stats.compression_ratio.toFixed(2)}x`}
                </span>
              </div>
              <div className="h-3 bg-surface-tertiary rounded-full overflow-hidden">
                <div
                  className="motion-progress h-full rounded-full bg-gradient-to-r from-claw-600 to-claw-400"
                  style={{
                    transform: `scaleX(${Math.min((stats?.compression_ratio ?? 0) * 20, 100) / 100})`,
                  }}
                />
              </div>
            </div>
          </div>
          <p role="status" aria-live="polite" className="mt-3 min-h-5 text-sm text-text-muted">
            {compressionStatus}
          </p>
        </div>
      </div>
    </div>
  );
}

function StatCard({
  icon: Icon,
  label,
  value,
}: {
  icon: typeof Database;
  label: string;
  value: number | string;
}) {
  return (
    <div className="glass-panel p-4">
      <div className="flex items-center gap-2 mb-2">
        <Icon className="w-4 h-4 text-text-muted" />
        <span className="text-xs text-text-muted">{label}</span>
      </div>
      <span className="text-2xl font-bold">{value}</span>
    </div>
  );
}
