import { ChatMessage } from "@/store/appStore";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { AlertTriangle, FileText, ImageIcon, User, Copy, Check, Wrench } from "lucide-react";
import { lazy, memo, Suspense, useEffect, useRef, useState } from "react";
import { ClawMark } from "@/components/BrandMark";
import { useI18n } from "@/i18n";

interface Props {
  message: ChatMessage;
  isStreaming?: boolean;
}

interface HighlightedCodeProps {
  language: string;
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
      className="my-2 h-56 w-full rounded-lg border border-border-primary bg-white"
    />
  );
}

const HighlightedCode = lazy(async () => {
  const [
    { default: PrismLight },
    { default: oneDark },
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
    default: ({ language, children }: HighlightedCodeProps) => (
      <PrismLight style={oneDark} language={language} PreTag="div" className="rounded-lg !bg-gray-900 !p-0">
        {children}
      </PrismLight>
    ),
  };
});

// Runtime token updates replace only the active message object; shallow memo
// equality keeps completed bubbles out of the Markdown render path.
export const MessageBubble = memo(function MessageBubble({ message, isStreaming = false }: Props) {
  const [copyStatus, setCopyStatus] = useState<"idle" | "copied" | "failed">("idle");
  const copyFeedbackTimer = useRef<number | undefined>(undefined);
  const mounted = useRef(true);
  const { t, formatTime } = useI18n();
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

  return (
    <div className={`group flex gap-3 animate-fade-in motion-reduce:animate-none ${isUser ? "flex-row-reverse" : ""}`}>
      {/* Avatar */}
      <div
        className={`w-8 h-8 rounded-lg flex items-center justify-center flex-shrink-0 ${
          isUser
            ? "bg-claw-600 text-white"
            : isSystem
              ? "bg-amber-500/10 text-amber-700 dark:text-amber-300"
              : "bg-claw-600/20 text-claw-400"
        }`}
      >
        {isUser ? <User className="w-4 h-4" aria-hidden="true" /> : isSystem ? <AlertTriangle className="w-4 h-4" aria-hidden="true" /> : <ClawMark size={17} />}
      </div>

      {/* Content */}
      <div className={`min-w-0 flex-1 max-w-[80%] ${isUser ? "text-right" : ""}`}>
        <div className="flex items-center gap-2 mb-1">
          <span className="text-xs font-medium text-text-secondary">
            {isUser
              ? t("message.you")
              : isSystem
                ? t("message.system")
                : isTool
                  ? t("message.tool")
                  : t("message.claw")}
          </span>
          {message.timestamp !== null && (
            <span className="text-xs text-text-muted">
              {formatTime(message.timestamp)}
            </span>
          )}
          {message.usage && (
            <span className="text-xs text-text-muted bg-surface-tertiary px-1.5 py-0.5 rounded">
              {t("message.tokens", { count: message.usage.totalTokens })}
            </span>
          )}
        </div>

        <div
          className={`relative rounded-xl px-4 py-3 ${
            isUser
              ? "bg-claw-600 text-white ml-auto"
              : isSystem
                ? "border border-amber-500/20 bg-amber-500/5"
                : "bg-surface-secondary border border-border-primary"
          }`}
        >
          {/* Copy button */}
          <button
            onClick={copyContent}
            className="absolute right-1 top-1 inline-flex min-h-11 min-w-11 items-center justify-center rounded-lg opacity-0 transition-opacity hover:bg-surface-hover focus:opacity-100 group-hover:opacity-100"
            aria-label={copyStatus === "copied" ? t("message.copied") : t("message.copy")}
          >
            {copyStatus === "copied" ? (
              <Check className="w-3 h-3 text-green-400" />
            ) : (
              <Copy className="w-3 h-3 text-text-muted" />
            )}
          </button>

          {/* Markdown content */}
          <div className="prose prose-invert prose-sm max-w-none">
            {isStreaming ? (
              <div className="min-w-0 whitespace-pre-wrap break-words">{message.content}</div>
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
                          <code className="bg-gray-800 px-1.5 py-0.5 rounded text-sm" {...props}>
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
                              className="block overflow-x-auto rounded-lg bg-gray-900 p-3 text-left font-mono text-sm text-gray-100"
                            >
                              {code}
                            </code>
                          }
                        >
                          <HighlightedCode language={match[1]}>{code}</HighlightedCode>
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
              className={`mt-2 text-xs ${copyStatus === "failed" ? "text-amber-700 dark:text-amber-300" : "text-green-700 dark:text-green-300"}`}
            >
              {copyStatus === "copied" ? t("message.copied") : t("message.copyFailed")}
            </p>
          )}

          {message.inputParts && message.inputParts.length > 0 && (
            <div className="mt-3 flex flex-wrap gap-2 border-t border-white/10 pt-3" aria-label={t("message.attachments")}>
              {message.inputParts.filter((part) => part.type !== "text").map((part, index) => (
                <figure key={`${part.type}-${index}`} className="max-w-full overflow-hidden rounded-lg border border-white/15 bg-black/10">
                  {part.type === "image_base64" ? (
                    <img
                      src={`data:${part.media_type};base64,${part.data}`}
                      alt={t("message.imageAttachment")}
                      loading="lazy"
                      decoding="async"
                      className="max-h-48 max-w-full object-contain"
                    />
                  ) : part.type === "file_text" ? (
                    <details className="min-w-56 max-w-full">
                      <summary className="flex min-h-11 cursor-pointer items-center gap-2 px-3 text-xs text-text-primary">
                        <FileText className="h-4 w-4 shrink-0 text-accent-cyan" aria-hidden="true" />
                        <span className="truncate" title={part.name}>{part.name}</span>
                      </summary>
                      <pre className="max-h-40 overflow-auto border-t border-white/10 px-3 py-2 text-left font-mono text-[11px] leading-5 text-text-secondary">{part.text}</pre>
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

          {/* Tool calls indicator */}
          {message.toolCalls && message.toolCalls.length > 0 && (
            <div className="mt-3 pt-3 border-t border-border-primary">
              <div className="flex items-center gap-2 text-xs text-text-muted">
                <Wrench className="w-3 h-3" aria-hidden="true" />
                <span>{t("message.tools", { count: message.toolCalls.length })}</span>
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
});

MessageBubble.displayName = "MessageBubble";
