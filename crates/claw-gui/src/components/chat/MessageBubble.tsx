import { ChatMessage, useAppStore } from "@/store/appStore";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { AlertTriangle, FileText, ImageIcon, Copy, Check, Wrench } from "lucide-react";
import { lazy, memo, Suspense, useEffect, useRef, useState } from "react";
import { useI18n } from "@/i18n";

interface Props {
  message: ChatMessage;
  isStreaming?: boolean;
  index?: number;
}

interface HighlightedCodeProps {
  language: string;
  theme: "light" | "dark";
  children: string;
}

/** Remove active browser capabilities before HTML is placed in a sandboxed preview. */
export function sanitizeHtmlDocument(html: string): string {
  return html
    .replace(/<script\b[\s\S]*?<\/script\s*>/gi, "")
    .replace(/<base\b[^>]*>/gi, "")
    .replace(/<iframe\b[\s\S]*?<\/iframe\s*>/gi, "")
    .replace(/<object\b[\s\S]*?<\/object\s*>/gi, "")
    .replace(/<embed\b[^>]*>/gi, "")
    .replace(/\s+srcdoc\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+)/gi, "")
    .replace(/\s+on[a-z]+\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+)/gi, "")
    .replace(/\s+(href|src|action)\s*=\s*(["'])\s*javascript:[\s\S]*?\2/gi, " $1=$2#$2");
}

/** Plain terminal output stays preformatted; authored Markdown still renders. */
export function looksLikeMarkdown(content: string): boolean {
  return /(^|\n)\s{0,3}(#{1,6}\s|[-*+]\s|\d+\.\s|>\s)|(\*\*|__|`|\[[^\]]+\]\([^)]+\))/.test(content);
}

export function looksLikeStandaloneHtml(content: string): boolean {
  const trimmed = content.trim();
  return trimmed.startsWith("<!doctype html")
    || /^<html(?:\s|>)/i.test(trimmed)
    || (/^<(article|aside|div|main|section|table|ul|ol|h[1-6]|p)(?:\s|>)/i.test(trimmed) && /<\/[^>]+>\s*$/i.test(trimmed));
}

function HtmlPreview({ html, title }: { html: string; title: string }) {
  return (
    <iframe
      title={title}
      sandbox=""
      loading="lazy"
      srcDoc={sanitizeHtmlDocument(html)}
      className="my-2 h-56 w-full rounded-[4px] border border-border-primary bg-white"
    />
  );
}

const HighlightedCode = lazy(async () => {
  const [
    { default: PrismLight },
    { default: oneDark },
    { default: oneLight },
    { default: bash },
    { default: css },
    { default: javascript },
    { default: json },
    { default: jsx },
    { default: markdown },
    { default: markup },
    { default: powershell },
    { default: python },
    { default: rust },
    { default: sql },
    { default: toml },
    { default: tsx },
    { default: typescript },
    { default: yaml },
  ] = await Promise.all([
    import("react-syntax-highlighter/dist/esm/prism-light"),
    import("react-syntax-highlighter/dist/esm/styles/prism/one-dark"),
    import("react-syntax-highlighter/dist/esm/styles/prism/one-light"),
    import("react-syntax-highlighter/dist/esm/languages/prism/bash"),
    import("react-syntax-highlighter/dist/esm/languages/prism/css"),
    import("react-syntax-highlighter/dist/esm/languages/prism/javascript"),
    import("react-syntax-highlighter/dist/esm/languages/prism/json"),
    import("react-syntax-highlighter/dist/esm/languages/prism/jsx"),
    import("react-syntax-highlighter/dist/esm/languages/prism/markdown"),
    import("react-syntax-highlighter/dist/esm/languages/prism/markup"),
    import("react-syntax-highlighter/dist/esm/languages/prism/powershell"),
    import("react-syntax-highlighter/dist/esm/languages/prism/python"),
    import("react-syntax-highlighter/dist/esm/languages/prism/rust"),
    import("react-syntax-highlighter/dist/esm/languages/prism/sql"),
    import("react-syntax-highlighter/dist/esm/languages/prism/toml"),
    import("react-syntax-highlighter/dist/esm/languages/prism/tsx"),
    import("react-syntax-highlighter/dist/esm/languages/prism/typescript"),
    import("react-syntax-highlighter/dist/esm/languages/prism/yaml"),
  ]);

  Object.entries({
    bash,
    css,
    javascript,
    json,
    jsx,
    markdown,
    markup,
    powershell,
    python,
    rust,
    sql,
    toml,
    tsx,
    typescript,
    yaml,
  }).forEach(([language, syntax]) => PrismLight.registerLanguage(language, syntax));

  return {
    default: ({ language, theme, children }: HighlightedCodeProps) => (
      <div className="my-2 overflow-hidden rounded-[4px] border border-border-primary bg-surface-inset">
        <PrismLight
          style={theme === "dark" ? oneDark : oneLight}
          language={language}
          PreTag="div"
          customStyle={{
            margin: 0,
            padding: "0.75rem",
            background: "transparent",
            fontSize: "0.8125rem",
            lineHeight: 1.6,
            fontFamily: "var(--font-mono)",
          }}
        >
          {children}
        </PrismLight>
      </div>
    ),
  };
});

// Runtime token updates replace only the active message object; shallow memo
// equality keeps completed bubbles out of the Markdown render path.
export const MessageBubble = memo(function MessageBubble({ message, isStreaming = false, index }: Props) {
  const [copyStatus, setCopyStatus] = useState<"idle" | "copied" | "failed">("idle");
  const copyFeedbackTimer = useRef<number | undefined>(undefined);
  const mounted = useRef(true);
  const { t, formatTime } = useI18n();
  const isDarkMode = useAppStore((state) => state.isDarkMode);
  const isUser = message.role === "user";
  const isSystem = message.role === "system";
  const isTool = message.role === "tool";

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      if (copyFeedbackTimer.current !== undefined) {
        window.clearTimeout(copyFeedbackTimer.current);
        copyFeedbackTimer.current = undefined;
      }
    };
  }, []);

  const showCopyFeedback = (status: "copied" | "failed") => {
    if (!mounted.current) return;
    if (copyFeedbackTimer.current !== undefined) {
      window.clearTimeout(copyFeedbackTimer.current);
    }
    setCopyStatus(status);
    copyFeedbackTimer.current = window.setTimeout(() => {
      copyFeedbackTimer.current = undefined;
      if (mounted.current) setCopyStatus("idle");
    }, 2000);
  };

  const copyContent = async () => {
    try {
      if (!navigator.clipboard?.writeText) throw new Error("Clipboard unavailable");
      await navigator.clipboard.writeText(message.content);
      showCopyFeedback("copied");
    } catch {
      showCopyFeedback("failed");
    }
  };

  const roleLabel = isUser
    ? t("message.you")
    : isSystem
      ? t("message.system")
      : isTool
        ? t("message.tool")
        : t("message.claw");

  return (
    <article
      className={"entry group animate-fade-in motion-reduce:animate-none " + (isUser ? "entry-user" : "")}
      aria-label={roleLabel}
    >
      <header className="entry-head">
        {typeof index === "number" && (
          <span className="entry-index" aria-hidden="true">{String(index).padStart(2, "0")}</span>
        )}
        {isSystem ? (
          <AlertTriangle className="h-3.5 w-3.5 shrink-0 text-warning-500" aria-hidden="true" />
        ) : isTool ? (
          <Wrench className="h-3.5 w-3.5 shrink-0 text-info-500" aria-hidden="true" />
        ) : (
          <span className={"h-2 w-0.5 flex-none " + (isUser ? "bg-border-strong" : "bg-claw-500")} aria-hidden="true" />
        )}
        <span className={isSystem ? "text-warning-500" : isTool ? "text-info-500" : isUser ? "text-text-primary" : "text-claw-400"}>{roleLabel}</span>
        {message.timestamp !== null && (
          <span className="text-text-muted">{formatTime(message.timestamp)}</span>
        )}
        {message.usage && (
          <span className="ui-badge">{t("message.tokens", { count: message.usage.totalTokens })}</span>
        )}
        <button
          onClick={copyContent}
          className="ui-icon-btn -my-2 ml-auto text-text-muted opacity-55 hover:opacity-100 focus-visible:opacity-100"
          aria-label={copyStatus === "copied" ? t("message.copied") : t("message.copy")}
        >
          {copyStatus === "copied" ? (
            <Check className="w-3.5 h-3.5 text-success-500" aria-hidden="true" />
          ) : (
            <Copy className="w-3.5 h-3.5" aria-hidden="true" />
          )}
        </button>
      </header>

      <div
        className={"mt-2 min-w-0 " + (isSystem ? "border-l-2 border-warning-500/60 pl-3" : "")}
      >
        <div className="prose md-body max-w-none">
          {isStreaming ? (
            <div className="min-w-0 whitespace-pre-wrap break-words">{message.content}</div>
          ) : isTool && !looksLikeMarkdown(message.content) ? (
            <pre className="entry-tool">{message.content}</pre>
          ) : looksLikeStandaloneHtml(message.content) ? (
            <HtmlPreview html={message.content} title={t("message.htmlPreview")} />
          ) : (
            <ReactMarkdown
              remarkPlugins={[remarkGfm]}
              components={{
                code({ className, children, ...props }) {
                  const match = /language-([\w-]+)/.exec(className || "");
                  if (!match) {
                    return (
                      <code className="font-mono text-[0.875em]" {...props}>
                        {children}
                      </code>
                    );
                  }

                  const code = String(children).replace(/\n$/, "");
                  if (["html", "htm", "markup", "xml"].includes(match[1].toLowerCase())) {
                    return <HtmlPreview html={code} title={t("message.htmlPreview")} />;
                  }
                  return (
                    <Suspense
                      fallback={
                        <code
                          role="status"
                          aria-label={t("message.loadingCode")}
                          className="block overflow-x-auto rounded-[4px] border border-border-primary bg-surface-inset p-3 text-left font-mono text-[0.8125rem] text-text-secondary"
                        >
                          {code}
                        </code>
                      }
                    >
                      <HighlightedCode language={match[1]} theme={isDarkMode ? "dark" : "light"}>{code}</HighlightedCode>
                    </Suspense>
                  );
                },
              }}
            >
              {message.content}
            </ReactMarkdown>
          )}
        </div>

        {copyStatus !== "idle" && (
          <p
            role={copyStatus === "failed" ? "alert" : "status"}
            aria-live={copyStatus === "failed" ? "assertive" : "polite"}
            className={"mt-2 text-xs " + (copyStatus === "failed" ? "text-danger-500" : "text-success-500")}
          >
            {copyStatus === "copied" ? t("message.copied") : t("message.copyFailed")}
          </p>
        )}

        {message.inputParts && message.inputParts.length > 0 && (
          <div className="mt-3 flex flex-wrap gap-2 border-t border-border-subtle pt-3" aria-label={t("message.attachments")}>
            {message.inputParts.filter((part) => part.type !== "text").map((part, index) => (
              <figure key={part.type + "-" + index} className="max-w-full overflow-hidden rounded-[4px] border border-border-primary bg-surface-inset">
                {part.type === "image_base64" ? (
                  <img
                    src={"data:" + part.media_type + ";base64," + part.data}
                    alt={t("message.imageAttachment")}
                    loading="lazy"
                    decoding="async"
                    className="max-h-48 max-w-full object-contain"
                  />
                ) : part.type === "file_text" ? (
                  <details className="min-w-56 max-w-full">
                    <summary className="flex min-h-11 cursor-pointer items-center gap-2 px-3 text-xs text-text-primary">
                      <FileText className="h-4 w-4 shrink-0 text-text-muted" aria-hidden="true" />
                      <span className="truncate" title={part.name}>{part.name}</span>
                    </summary>
                    <pre className="max-h-40 overflow-auto border-t border-border-subtle px-3 py-2 text-left font-mono text-[11px] leading-5 text-text-secondary">{part.text}</pre>
                  </details>
                ) : (
                  <div className="flex min-h-16 min-w-40 items-center gap-2 px-3 text-xs">
                    <ImageIcon className="h-4 w-4 shrink-0" aria-hidden="true" />
                    <figcaption>{t("message.remoteImage")}</figcaption>
                  </div>
                )}
              </figure>
            ))}
          </div>
        )}

        {message.toolCalls && message.toolCalls.length > 0 && (
          <div className="mt-3 flex items-center gap-2 border-t border-border-subtle pt-2 text-xs text-text-muted">
            <Wrench className="w-3.5 h-3.5" aria-hidden="true" />
            <span>{t("message.tools", { count: message.toolCalls.length })}</span>
          </div>
        )}
      </div>
    </article>
  );
});

MessageBubble.displayName = "MessageBubble";
