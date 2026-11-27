import { useState, useRef, useEffect, useLayoutEffect, useCallback, useMemo } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { isTauriRuntimeAvailable, useAppStore } from "@/store/appStore";
import { MessageBubble } from "./MessageBubble";
import { ChatInput } from "./ChatInput";
import { ModelSelector } from "./ModelSelector";
import { ArrowUpRight, ChevronDown, Trash2 } from "lucide-react";
import { useI18n } from "@/i18n";

const AUTO_SCROLL_THRESHOLD_PX = 32;
const PAGE_SIZE = 50;

type ScheduledScroll =
  | { kind: "raf"; id: number }
  | { kind: "timeout"; id: number };

const QUICK_COMMANDS = [
  { labelKey: "chat.suggestionArchitecture", hint: "01" },
  { labelKey: "chat.suggestionLoop", hint: "02" },
  { labelKey: "chat.suggestionTests", hint: "03" },
  { labelKey: "chat.suggestionMemory", hint: "04" },
] as const;

export function ChatPanel() {
  const messages = useAppStore((state) => state.messages);
  const isLoading = useAppStore((state) => state.isLoading);
  const streamingMessageId = useAppStore((state) => state.streamingMessageId);
  const clearChat = useAppStore((state) => state.clearChat);
  const sendMessage = useAppStore((state) => state.sendMessage);
  const readFailedRunInput = useAppStore((state) => state.readFailedRunInput);
  const activeThreadId = useAppStore((state) => state.activeThreadId);
  const currentModel = useAppStore((state) => state.currentModel);
  const { t } = useI18n();
  const messagesEndRef = useRef<HTMLDivElement>(null);
  const messagesScrollRef = useRef<HTMLDivElement>(null);
  const scheduledScrollRef = useRef<ScheduledScroll | null>(null);
  const shouldAutoScrollRef = useRef(true);
  const previousMessageIdsRef = useRef<string[]>([]);
  const historyAnchorRef = useRef<{ scrollTop: number; scrollHeight: number } | null>(null);
  const focusMessagesAfterPageRef = useRef(false);
  const [firstRenderedIndex, setFirstRenderedIndex] = useState(() => Math.max(messages.length - PAGE_SIZE, 0));
  const modelTriggerRef = useRef<HTMLButtonElement>(null);
  const modelFocusRestoreTimerRef = useRef<number | null>(null);
  const [showModelSelector, setShowModelSelector] = useState(false);
  const [clearStatus, setClearStatus] = useState("");
  const recoveryRunId = useMemo(() => {
    for (let index = messages.length - 1; index >= 0; index -= 1) {
      const message = messages[index];
      if (message.role === "user") return undefined;
      if (message.threadId === activeThreadId && message.failedRunId && message.failedRequestId) return message.failedRunId;
    }
    return undefined;
  }, [activeThreadId, messages]);

  const { messageIdSnapshot, historyWasReplaced, renderedStartIndex } = useMemo(() => {
    const previousMessageIds = previousMessageIdsRef.current;
    const sharedLength = Math.min(messages.length, previousMessageIds.length);
    let sharedIdsChanged = false;
    for (let index = 0; index < sharedLength; index += 1) {
      if (messages[index]?.id !== previousMessageIds[index]) {
        sharedIdsChanged = true;
        break;
      }
    }
    const replaced = previousMessageIds.length === 0
      ? messages.length !== 0
      : messages.length < previousMessageIds.length || sharedIdsChanged;
    const nextRenderedStartIndex = messages.length === 0
      ? 0
      : replaced
        ? Math.max(messages.length - PAGE_SIZE, 0)
        : Math.min(firstRenderedIndex, messages.length);
    return {
      messageIdSnapshot: messages.length !== previousMessageIds.length || sharedIdsChanged
        ? messages.map((message) => message.id)
        : null,
      historyWasReplaced: replaced,
      renderedStartIndex: nextRenderedStartIndex,
    };
  }, [firstRenderedIndex, messages]);

  useLayoutEffect(() => {
    if (messageIdSnapshot) previousMessageIdsRef.current = messageIdSnapshot;

    if (messages.length === 0) {
      historyAnchorRef.current = null;
      focusMessagesAfterPageRef.current = false;
      setFirstRenderedIndex((current) => current === 0 ? current : 0);
      return;
    }
    if (historyWasReplaced) {
      const nextFirstIndex = Math.max(messages.length - PAGE_SIZE, 0);
      setFirstRenderedIndex((current) => current === nextFirstIndex ? current : nextFirstIndex);
    }
  }, [historyWasReplaced, messageIdSnapshot, messages.length]);

  useLayoutEffect(() => {
    const anchor = historyAnchorRef.current;
    if (!anchor) return;
    historyAnchorRef.current = null;
    const container = messagesScrollRef.current;
    if (!container) return;
    container.scrollTop = anchor.scrollTop + (container.scrollHeight - anchor.scrollHeight);
    if (focusMessagesAfterPageRef.current) {
      focusMessagesAfterPageRef.current = false;
      container.focus({ preventScroll: true });
    }
  }, [firstRenderedIndex]);

  const cancelScheduledScroll = useCallback(() => {
    const scheduled = scheduledScrollRef.current;
    if (!scheduled) return;
    if (scheduled.kind === "raf" && typeof window.cancelAnimationFrame === "function") {
      window.cancelAnimationFrame(scheduled.id);
    } else {
      window.clearTimeout(scheduled.id);
    }
    scheduledScrollRef.current = null;
  }, []);

  const cancelModelFocusRestore = useCallback(() => {
    if (modelFocusRestoreTimerRef.current === null) return;
    window.clearTimeout(modelFocusRestoreTimerRef.current);
    modelFocusRestoreTimerRef.current = null;
  }, []);

  useEffect(() => cancelModelFocusRestore, [cancelModelFocusRestore]);

  const handleMessagesScroll = useCallback(() => {
    const container = messagesScrollRef.current;
    if (!container) return;
    const distanceFromBottom = container.scrollHeight - container.scrollTop - container.clientHeight;
    shouldAutoScrollRef.current = distanceFromBottom <= AUTO_SCROLL_THRESHOLD_PX;
  }, []);

  const handleShowEarlier = useCallback(() => {
    const container = messagesScrollRef.current;
    if (!container || firstRenderedIndex === 0) return;
    cancelScheduledScroll();
    shouldAutoScrollRef.current = false;
    historyAnchorRef.current = {
      scrollTop: container.scrollTop,
      scrollHeight: container.scrollHeight,
    };
    const nextFirstIndex = Math.max(firstRenderedIndex - PAGE_SIZE, 0);
    if (nextFirstIndex === 0) focusMessagesAfterPageRef.current = true;
    setFirstRenderedIndex(nextFirstIndex);
  }, [cancelScheduledScroll, firstRenderedIndex]);

  useEffect(() => {
    if (!shouldAutoScrollRef.current) return undefined;
    cancelScheduledScroll();

    const scrollToLatest = () => {
      scheduledScrollRef.current = null;
      if (!shouldAutoScrollRef.current) return;
      const reducedMotion = typeof window.matchMedia === "function"
        && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
      messagesEndRef.current?.scrollIntoView?.({
        behavior: reducedMotion || isLoading ? "auto" : "smooth",
      });
    };

    if (typeof window.requestAnimationFrame === "function") {
      scheduledScrollRef.current = {
        kind: "raf",
        id: window.requestAnimationFrame(scrollToLatest),
      };
    } else {
      scheduledScrollRef.current = {
        kind: "timeout",
        id: window.setTimeout(scrollToLatest, 0),
      };
    }

    return cancelScheduledScroll;
  }, [cancelScheduledScroll, isLoading, messages]);

  const closeModelSelector = useCallback(() => {
    setShowModelSelector(false);
    cancelModelFocusRestore();
    modelFocusRestoreTimerRef.current = window.setTimeout(() => {
      modelFocusRestoreTimerRef.current = null;
      modelTriggerRef.current?.focus();
    }, 0);
  }, [cancelModelFocusRestore]);

  const toggleModelSelector = useCallback(() => {
    if (showModelSelector) {
      closeModelSelector();
      return;
    }
    cancelModelFocusRestore();
    setShowModelSelector(true);
  }, [cancelModelFocusRestore, closeModelSelector, showModelSelector]);

  const handleClear = async () => {
    const approved = await confirm(t("chat.clearConfirm"), {
      title: t("chat.clearTitle"),
      kind: "warning",
    });
    if (!approved) return;
    setClearStatus((await clearChat()) ? t("chat.cleared") : t("chat.clearFailed"));
  };

  return (
    <div className="relative flex h-full min-w-0 flex-col">
      <header className="page-head bg-surface-primary">
        <div className="min-w-0">
          <p className="page-eyebrow">{t("chat.runtimeWorkspace")}</p>
          <div className="mt-0.5 flex min-w-0 items-baseline gap-3">
            <h1 className="ui-title shrink-0 whitespace-nowrap">{t("nav.chat")}</h1>
            <span className="whitespace-nowrap font-mono text-[10px] uppercase tracking-[0.06em] text-text-muted">
              {t("chat.messages", { count: messages.length })}
            </span>
          </div>
        </div>
        <div className="flex flex-none items-center gap-1.5">
          <button
            ref={modelTriggerRef}
            onClick={toggleModelSelector}
            className="model-trigger"
            aria-haspopup="dialog"
            aria-expanded={showModelSelector}
            aria-controls="model-selector-dialog"
          >
            <span className="ui-label hidden sm:inline">{t("rail.model")}</span>
            <span className="min-w-0 truncate text-text-primary">{currentModel ?? t("common.unavailable")}</span>
            <ChevronDown className="h-3.5 w-3.5 flex-none text-text-muted" aria-hidden="true" />
          </button>
          <button
            onClick={handleClear}
            disabled={messages.length === 0}
            className="ui-icon-btn min-h-11 min-w-11 text-text-muted hover:text-danger-500"
            title={t("chat.clear")}
            aria-label={t("chat.clear")}
          >
            <Trash2 className="w-4 h-4" aria-hidden="true" />
          </button>
        </div>
      </header>

      {showModelSelector && (
        <ModelSelector onClose={closeModelSelector} />
      )}

      <div className="sr-only" role="status" aria-live="polite">{clearStatus}</div>

      <div
        ref={messagesScrollRef}
        id="chat-messages"
        role="region"
        onScroll={handleMessagesScroll}
        tabIndex={-1}
        aria-label={t("chat.messageHistory")}
        className="panel-scroll min-h-0 flex-1 overflow-y-auto px-3 py-4 sm:px-6 sm:py-6"
      >
        <div className="mx-auto flex min-h-full w-full max-w-[46rem] flex-col gap-2">
          {messages.length === 0 ? (
            <EmptyState onSuggestion={sendMessage} />
          ) : (
            <>
              <div className="sr-only" role="status">
                {t("chat.showingMessages", {
                  start: renderedStartIndex + 1,
                  end: messages.length,
                  total: messages.length,
                })}
              </div>
              {renderedStartIndex > 0 && (
                <button
                  type="button"
                  onClick={handleShowEarlier}
                  aria-controls="chat-messages"
                  className="ui-btn ui-btn-secondary min-h-11 self-center text-xs"
                >
                  {t("chat.showEarlier")}
                </button>
              )}
              {messages.slice(renderedStartIndex).map((msg, offset) => (
                <MessageBubble
                  key={msg.id}
                  message={msg}
                  index={renderedStartIndex + offset + 1}
                  isStreaming={isLoading && msg.role === "assistant" && msg.id === streamingMessageId}
                />
              ))}
            </>
          )}
          {isLoading && <TypingIndicator />}
          <div ref={messagesEndRef} />
        </div>
      </div>

      <div className="flex-none">
        <ChatInput onSend={sendMessage} isLoading={isLoading} threadId={activeThreadId}
          recoveryRunId={recoveryRunId} onRestore={readFailedRunInput} />
      </div>
    </div>
  );
}

function EmptyState({ onSuggestion }: { onSuggestion: (content: string) => Promise<boolean> }) {
  const { t } = useI18n();
  return (
    <div className="mx-auto flex min-h-full w-full max-w-[40rem] flex-col justify-center py-8">
      <div className="relative border-t border-border-primary pt-5">
        <span className="gate-ticks absolute -top-[3px] left-0 text-claw-500" aria-hidden="true" />
        <h2 className="text-[2rem] font-semibold leading-[2.5rem] tracking-[-0.025em] text-text-primary">Claw Kernel</h2>
        <p className="mt-3 max-w-[52ch] text-sm leading-6 text-text-secondary">
          {t("chat.description")}
        </p>
      </div>
      <div className="mt-8 w-full">
        {QUICK_COMMANDS.map(({ labelKey, hint }) => (
          <button
            key={labelKey}
            onClick={() => onSuggestion(t(labelKey))}
            className="command-row group motion-press"
          >
            <span className="command-index" aria-hidden="true">{hint}</span>
            <span className="min-w-0 flex-1 text-sm">{t(labelKey)}</span>
            <ArrowUpRight className="command-arrow h-3.5 w-3.5 flex-none text-text-muted" aria-hidden="true" />
          </button>
        ))}
      </div>
      <div className="mt-6 flex flex-wrap items-center gap-x-5 gap-y-1 font-mono text-[10px] uppercase tracking-[0.06em] text-text-muted">
        <span>{t("rail.ready")}</span>
        <span className="status-sep">/</span>
        <span>{t("rail.bridge")}: {isTauriRuntimeAvailable() ? t("rail.desktop") : t("rail.preview")}</span>
      </div>
    </div>
  );
}

function TypingIndicator() {
  const { t } = useI18n();
  return (
    <div className="flex items-center gap-3 py-2" role="status" aria-label={t("chat.responding")}>
      <span className="gate-ticks text-claw-500" aria-hidden="true" />
      <span className="text-xs text-text-secondary">{t("chat.responding")}</span>
    </div>
  );
}
