import { useState, useRef, useEffect, useLayoutEffect, useCallback, useMemo } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { useAppStore } from "@/store/appStore";
import { MessageBubble } from "./MessageBubble";
import { ChatInput } from "./ChatInput";
import { ModelSelector } from "./ModelSelector";
import { Code2, Database, GitBranch, TestTube2, Trash2 } from "lucide-react";
import { ClawMark } from "@/components/BrandMark";
import { useI18n } from "@/i18n";

const AUTO_SCROLL_THRESHOLD_PX = 32;
const PAGE_SIZE = 50;

type ScheduledScroll =
  | { kind: "raf"; id: number }
  | { kind: "timeout"; id: number };

export function ChatPanel() {
  const messages = useAppStore((state) => state.messages);
  const isLoading = useAppStore((state) => state.isLoading);
  const streamingMessageId = useAppStore((state) => state.streamingMessageId);
  const clearChat = useAppStore((state) => state.clearChat);
  const sendMessage = useAppStore((state) => state.sendMessage);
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
      {/* Chat Header */}
      <header className="flex min-h-14 items-center justify-end gap-2 border-b border-border-primary bg-surface-secondary/50 px-3 py-2 backdrop-blur-sm sm:justify-between sm:px-6 sm:py-3">
        <div className="hidden min-w-0 items-center gap-2 sm:flex sm:gap-3">
          <ClawMark size={22} />
          <h1 className="shrink-0 whitespace-nowrap text-lg font-semibold">{t("nav.chat")}</h1>
          <span className="hidden whitespace-nowrap rounded-full border border-border-primary bg-surface-tertiary px-2 py-0.5 font-mono text-[10px] uppercase tracking-[0.12em] text-text-muted sm:inline">
            {t("chat.messages", { count: messages.length })}
          </span>
        </div>
        <div className="flex items-center gap-2">
          <button
            ref={modelTriggerRef}
            onClick={toggleModelSelector}
            className="motion-press min-h-11 max-w-36 truncate rounded-lg bg-surface-tertiary px-3 py-1.5 font-mono text-sm transition-colors hover:bg-surface-hover sm:max-w-64"
            aria-haspopup="dialog"
            aria-expanded={showModelSelector}
            aria-controls="model-selector-dialog"
          >
            {currentModel ?? t("common.unavailable")}
          </button>
          <button
            onClick={handleClear}
            disabled={messages.length === 0}
            className="motion-press inline-flex min-h-11 min-w-11 items-center justify-center rounded-lg text-text-muted transition-colors hover:bg-red-400/10 hover:text-red-400 disabled:cursor-not-allowed disabled:opacity-40"
            title={t("chat.clear")}
            aria-label={t("chat.clear")}
          >
            <Trash2 className="w-4 h-4" />
          </button>
        </div>
      </header>

      {/* Model Selector Dropdown */}
      {showModelSelector && (
        <ModelSelector onClose={closeModelSelector} />
      )}

      <div className="sr-only" role="status" aria-live="polite">{clearStatus}</div>

      {/* Messages Area */}
      <div
        ref={messagesScrollRef}
        id="chat-messages"
        role="region"
        onScroll={handleMessagesScroll}
        tabIndex={-1}
        aria-label={t("chat.messageHistory")}
        className="panel-scroll min-h-0 flex-1 overflow-y-auto px-3 py-4 sm:px-6"
      >
        <div className="mx-auto flex min-h-full w-full max-w-5xl flex-col space-y-4">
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
                  className="motion-press min-h-11 self-center rounded-lg border border-border-primary px-4 py-2 text-sm text-text-secondary transition-colors hover:bg-surface-hover hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-claw-400"
                >
                  {t("chat.showEarlier")}
                </button>
              )}
              {messages.slice(renderedStartIndex).map((msg) => (
                <MessageBubble
                  key={msg.id}
                  message={msg}
                  isStreaming={isLoading && msg.role === "assistant" && msg.id === streamingMessageId}
                />
              ))}
            </>
          )}
          {isLoading && <TypingIndicator />}
          <div ref={messagesEndRef} />
        </div>
      </div>

      {/* Input Area */}
      <div className="flex-none">
        <ChatInput onSend={sendMessage} isLoading={isLoading} />
      </div>
    </div>
  );
}

function EmptyState({ onSuggestion }: { onSuggestion: (content: string) => Promise<boolean> }) {
  const { t } = useI18n();
  return (
    <div className="flex min-h-full flex-col items-center justify-center py-6 text-center">
      <div className="brand-hero-mark mb-4 flex h-16 w-16 items-center justify-center rounded-[1.35rem] sm:mb-6 sm:h-20 sm:w-20">
        <ClawMark size={42} />
      </div>
      <p className="mb-2 font-mono text-[10px] font-semibold uppercase tracking-[0.24em] text-accent-cyan">{t("chat.runtimeWorkspace")}</p>
      <h2 className="mb-2 text-2xl font-bold tracking-tight">Claw Kernel</h2>
      <p className="mb-8 max-w-xl text-balance text-text-secondary">
        {t("chat.description")}
      </p>
      <div className="grid w-full max-w-2xl grid-cols-1 gap-3 lg:grid-cols-2">
        {[
          { label: t("chat.suggestionArchitecture"), icon: Code2 },
          { label: t("chat.suggestionLoop"), icon: GitBranch },
          { label: t("chat.suggestionTests"), icon: TestTube2 },
          { label: t("chat.suggestionMemory"), icon: Database },
        ].map(({ label, icon: Icon }) => (
          <button
            key={label}
            onClick={() => onSuggestion(label)}
            className="suggestion-card surface-card motion-surface flex min-h-11 items-center gap-3 px-4 py-3 text-left text-sm hover:bg-surface-hover"
          >
            <span className="suggestion-icon" aria-hidden="true"><Icon className="h-4 w-4" /></span>
            <span>{label}</span>
          </button>
        ))}
      </div>
    </div>
  );
}

function TypingIndicator() {
  const { t } = useI18n();
  return (
    <div className="flex items-center gap-3 px-4 py-3" role="status" aria-label={t("chat.responding")}>
      <div className="w-8 h-8 rounded-lg bg-claw-600/20 flex items-center justify-center">
        <ClawMark size={17} className="animate-pulse motion-reduce:animate-none" />
      </div>
      <div className="flex gap-1">
        {[0, 1, 2].map((i) => (
          <div
            key={i}
            className="w-2 h-2 bg-claw-400 rounded-full animate-typing motion-reduce:animate-none"
            style={{ animationDelay: `${i * 0.2}s` }}
          />
        ))}
      </div>
    </div>
  );
}
