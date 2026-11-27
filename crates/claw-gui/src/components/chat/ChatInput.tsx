import { useEffect, useRef, useState } from "react";
import { FileText, ImagePlus, LoaderCircle, Paperclip, Send, X } from "lucide-react";
import { useI18n } from "@/i18n";
import { runtimeErrorMessage, type ContentPart } from "@/store/appStore";
import type { RunInput } from "@/types/api";

interface Props {
  onSend: (content: string, inputParts?: ContentPart[]) => Promise<boolean>;
  isLoading: boolean;
  threadId?: string | null;
  recoveryRunId?: string;
  onRestore?: (runId: string) => Promise<RunInput>;
}

const MAX_ATTACHMENT_PARTS = 8;
const MAX_REQUEST_BYTES = 8 * 1024 * 1024;
const MAX_TEXT_FILE_BYTES = 512 * 1024;
const SUPPORTED_IMAGE_TYPES = new Set(["image/png", "image/jpeg", "image/webp", "image/gif"]);
const TEXT_EXTENSIONS = new Set([
  "c", "cc", "conf", "cpp", "css", "csv", "env", "go", "h", "hpp", "html", "htm", "ini", "java",
  "js", "json", "jsx", "log", "md", "ps1", "py", "rb", "rs", "sh", "sql", "svg", "toml", "ts", "tsx",
  "txt", "xml", "yaml", "yml",
]);

interface PendingAttachment {
  id: string;
  name: string;
  size: number | null;
  kind: "image" | "text";
  part: ContentPart;
}

function isTextFile(file: File): boolean {
  const extension = file.name.split(".").pop()?.toLowerCase() ?? "";
  return file.type.startsWith("text/")
    || file.type === "application/json"
    || file.type === "application/xml"
    || file.type === "application/javascript"
    || TEXT_EXTENSIONS.has(extension);
}

async function encodeFile(file: File): Promise<string> {
  const bytes = new Uint8Array(await file.arrayBuffer());
  let binary = "";
  for (let offset = 0; offset < bytes.length; offset += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(offset, offset + 0x8000));
  }
  return btoa(binary);
}

function inputJsonBytes(content: string, inputParts: ContentPart[]): number {
  // This bounds local staging. The runtime and each transport check their own envelopes.
  return new TextEncoder().encode(JSON.stringify({ content, inputParts })).byteLength;
}

export function ChatInput({ onSend, isLoading, threadId, recoveryRunId, onRestore }: Props) {
  const { t } = useI18n();
  const [input, setInput] = useState("");
  const [attachments, setAttachments] = useState<PendingAttachment[]>([]);
  const [attachmentError, setAttachmentError] = useState("");
  const [isPreparingAttachment, setIsPreparingAttachment] = useState(false);
  const [isDragging, setIsDragging] = useState(false);
  const [isRestoring, setIsRestoring] = useState(false);
  const [restorationNotice, setRestorationNotice] = useState("");
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const dragDepthRef = useRef(0);
  const draftRevisionRef = useRef(0);
  const restoreFlightRef = useRef(false);
  const mountedRef = useRef(false);

  useEffect(() => {
    mountedRef.current = true;
    return () => { mountedRef.current = false; draftRevisionRef.current += 1; };
  }, []);
  useEffect(() => { draftRevisionRef.current += 1; }, [threadId, recoveryRunId]);

  useEffect(() => {
    if (textareaRef.current) {
      textareaRef.current.style.height = "auto";
      textareaRef.current.style.height = Math.min(textareaRef.current.scrollHeight, 200) + "px";
    }
  }, [input]);

  const handleFiles = async (files: FileList | File[] | null) => {
    if (!files || files.length === 0) return;
    draftRevisionRef.current += 1;
    setAttachmentError("");
    const selected = Array.from(files);
    if (attachments.length + selected.length > MAX_ATTACHMENT_PARTS) {
      setAttachmentError(t("chat.attachmentTooMany"));
      return;
    }
    setIsPreparingAttachment(true);
    try {
      const next: PendingAttachment[] = [];
      const content = input.trim();
      const staged = attachments.map(({ part }) => part);
      let requestBytes = inputJsonBytes(content, staged);
      if (requestBytes > MAX_REQUEST_BYTES) {
        setAttachmentError(t("chat.attachmentBudget"));
        return;
      }
      for (const file of selected) {
        const id = file.name + ":" + file.lastModified + ":" + file.size;
        if (attachments.some((attachment) => attachment.id === id) || next.some((attachment) => attachment.id === id)) {
          continue;
        }
        if (SUPPORTED_IMAGE_TYPES.has(file.type)) {
          const empty: ContentPart = { type: "image_base64", media_type: file.type, data: "", detail: "auto" };
          const lowerBound = inputJsonBytes(content, [...staged, empty]) + Math.ceil(file.size / 3) * 4;
          if (lowerBound > MAX_REQUEST_BYTES) {
            setAttachmentError(t("chat.attachmentBudget"));
            break;
          }
          const data = await encodeFile(file);
          const part: ContentPart = { ...empty, data };
          requestBytes = inputJsonBytes(content, [...staged, part]);
          if (requestBytes > MAX_REQUEST_BYTES) {
            setAttachmentError(t("chat.attachmentBudget"));
            break;
          }
          staged.push(part);
          next.push({
            id,
            name: file.name,
            size: file.size,
            kind: "image",
            part,
          });
          continue;
        }
        if (!isTextFile(file)) {
          setAttachmentError(t("chat.attachmentUnsupported", { name: file.name }));
          continue;
        }
        if (file.size > MAX_TEXT_FILE_BYTES) {
          setAttachmentError(t("chat.attachmentTextTooLarge", { name: file.name }));
          continue;
        }
        const text = (await file.text()) || "(empty file)";
        const mediaType = file.type || "text/plain";
        const part: ContentPart = { type: "file_text", name: file.name, media_type: mediaType, text };
        requestBytes = inputJsonBytes(content, [...staged, part]);
        if (requestBytes > MAX_REQUEST_BYTES) {
          setAttachmentError(t("chat.attachmentBudget"));
          break;
        }
        staged.push(part);
        next.push({
          id,
          name: file.name,
          size: file.size,
          kind: "text",
          part,
        });
      }
      if (next.length > 0) setAttachments((current) => [...current, ...next]);
    } catch {
      setAttachmentError(t("chat.attachmentReadFailed"));
    } finally {
      setIsPreparingAttachment(false);
      if (fileInputRef.current) fileInputRef.current.value = "";
    }
  };

  const handleSend = async () => {
    if ((!input.trim() && attachments.length === 0) || isLoading || isPreparingAttachment || restoreFlightRef.current) return;
    draftRevisionRef.current += 1;
    const content = input.trim();
    const parts = attachments.map(({ part }) => part);
    if (inputJsonBytes(content, parts) > MAX_REQUEST_BYTES) {
      setAttachmentError(t("chat.attachmentBudget"));
      return;
    }
    try {
      const started = await onSend(content, parts);
      if (started !== true) {
        setAttachmentError(t("chat.sendNotStarted"));
        return;
      }
      setInput("");
      setAttachments([]);
      setAttachmentError("");
      setRestorationNotice("");
    } catch (error) {
      setAttachmentError(`${t("chat.sendNotStarted")} ${runtimeErrorMessage(error)}`);
    }
  };

  const handleRestore = async () => {
    if (!recoveryRunId || !onRestore || input.length > 0 || attachments.length > 0
      || isLoading || isPreparingAttachment || restoreFlightRef.current) return;
    const revision = draftRevisionRef.current;
    restoreFlightRef.current = true;
    setIsRestoring(true);
    setAttachmentError("");
    try {
      const original = await onRestore(recoveryRunId);
      if (!mountedRef.current || revision !== draftRevisionRef.current) return;
      if (original.input_parts.length > MAX_ATTACHMENT_PARTS
        || inputJsonBytes(original.user_message, original.input_parts) > MAX_REQUEST_BYTES) {
        throw new Error(t("chat.attachmentBudget"));
      }
      const restored = original.input_parts.map((part, index): PendingAttachment => {
        const image = part.type === "image_base64" || part.type === "image_url";
        const name = part.type === "file_text" ? part.name : t(image ? "chat.restoredImage" : "chat.restoredText", { index: index + 1 });
        const size = part.type === "image_base64" ? part.data.length / 4 * 3 - (part.data.endsWith("==") ? 2 : part.data.endsWith("=") ? 1 : 0)
          : part.type === "image_url" ? null : new TextEncoder().encode(part.text).byteLength;
        return { id: `${original.run_id}:input:${index}`, name, size, kind: image ? "image" : "text", part };
      });
      draftRevisionRef.current += 1;
      setInput(original.user_message);
      setAttachments(restored);
      setRestorationNotice(t("chat.restoredInputNotice"));
      textareaRef.current?.focus();
    } catch (error) {
      if (mountedRef.current && revision === draftRevisionRef.current) setAttachmentError(runtimeErrorMessage(error));
    } finally {
      restoreFlightRef.current = false;
      if (mountedRef.current) setIsRestoring(false);
    }
  };

  const handleKeyDown = (event: React.KeyboardEvent) => {
    if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) {
      event.preventDefault();
      void handleSend();
    }
  };

  const handleDragEnter = (event: React.DragEvent) => {
    event.preventDefault();
    dragDepthRef.current += 1;
    if (event.dataTransfer.types.includes("Files")) setIsDragging(true);
  };

  const handleDragLeave = (event: React.DragEvent) => {
    event.preventDefault();
    dragDepthRef.current = Math.max(0, dragDepthRef.current - 1);
    if (dragDepthRef.current === 0) setIsDragging(false);
  };

  const handleDrop = (event: React.DragEvent) => {
    event.preventDefault();
    dragDepthRef.current = 0;
    setIsDragging(false);
    void handleFiles(event.dataTransfer.files);
  };

  const removeAttachment = (id: string) => {
    draftRevisionRef.current += 1;
    setAttachments((current) => current.filter((attachment) => attachment.id !== id));
    setAttachmentError("");
  };

  const canSend = (input.trim().length > 0 || attachments.length > 0)
    && !isLoading
    && !isPreparingAttachment
    && !isRestoring;

  return (
    <footer className="composer-shell">
      <div className="mx-auto w-full max-w-[46rem]">
        <div
          className={"composer-frame relative " + (isDragging ? "border-claw-400" : "")}
          onDragEnter={handleDragEnter}
          onDragOver={(event) => event.preventDefault()}
          onDragLeave={handleDragLeave}
          onDrop={handleDrop}
        >
          <label htmlFor="chat-message" className="sr-only">{t("chat.messageLabel")}</label>
          {isDragging && (
            <div className="pointer-events-none absolute inset-1 z-10 flex items-center justify-center rounded-[4px] border border-dashed border-claw-400 bg-surface-primary/95 text-sm font-medium text-claw-600 dark:text-claw-300" role="status">
              <Paperclip className="mr-2 h-4 w-4" aria-hidden="true" />
              {t("chat.dropFiles")}
            </div>
          )}
          {attachments.length > 0 && (
            <div className="flex flex-wrap gap-2 border-b border-border-subtle px-3 py-2" aria-label={t("chat.attachments", { count: attachments.length })}>
              {attachments.map((attachment) => (
                <div key={attachment.id} className="inline-flex min-h-11 max-w-full items-center gap-2 rounded-[4px] border border-border-primary bg-surface-primary px-2 py-1.5 text-xs">
                  {attachment.kind === "image" ? <ImagePlus className="h-4 w-4 shrink-0 text-text-muted" aria-hidden="true" /> : <FileText className="h-4 w-4 shrink-0 text-text-muted" aria-hidden="true" />}
                  <span className="max-w-48 truncate" title={attachment.name}>{attachment.name}</span>
                  <span className="shrink-0 font-mono text-[11px] text-text-muted">{attachment.size === null ? t("chat.unknownSize") : `${Math.max(1, Math.round(attachment.size / 1024))} KB`}</span>
                  <button
                    type="button"
                    onClick={() => removeAttachment(attachment.id)}
                    className="ui-icon-btn"
                    aria-label={t("chat.removeAttachment", { name: attachment.name })}
                  >
                    <X className="h-4 w-4" aria-hidden="true" />
                  </button>
                </div>
              ))}
            </div>
          )}
          <textarea
            id="chat-message"
            ref={textareaRef}
            value={input}
            onChange={(event) => { draftRevisionRef.current += 1; setInput(event.target.value); }}
            onKeyDown={handleKeyDown}
            placeholder={t("chat.messagePlaceholder")}
            className="min-h-[3.25rem] max-h-[200px] w-full resize-none bg-transparent px-4 py-3 pr-28 text-base leading-6 text-text-primary placeholder:text-text-muted focus:outline-none"
            rows={1}
            disabled={isLoading || isPreparingAttachment}
          />
          <div className="absolute bottom-1.5 right-1.5 flex items-center gap-1">
            <input
              ref={fileInputRef}
              type="file"
              accept="image/png,image/jpeg,image/webp,image/gif,text/*,.md,.json,.ts,.tsx,.js,.jsx,.rs,.py,.go,.html,.css,.yaml,.yml,.toml,.sql,.csv,.xml,.svg,.txt,.log,.sh,.ps1"
              multiple
              className="sr-only"
              onChange={(event) => void handleFiles(event.target.files)}
              disabled={isLoading || isPreparingAttachment || attachments.length >= MAX_ATTACHMENT_PARTS}
              aria-hidden="true"
              tabIndex={-1}
            />
            <button
              type="button"
              onClick={() => fileInputRef.current?.click()}
              disabled={isLoading || isPreparingAttachment || attachments.length >= MAX_ATTACHMENT_PARTS}
              className="ui-icon-btn min-h-11 min-w-11"
              aria-label={t("chat.attach")}
              title={t("chat.attach")}
            >
              <Paperclip className="h-4 w-4" aria-hidden="true" />
            </button>
            <button
              type="button"
              onClick={() => void handleSend()}
              disabled={!canSend}
              className={"ui-icon-btn min-h-11 min-w-11 rounded-[4px] " + (canSend ? "bg-claw-600 text-white hover:bg-claw-500" : "text-text-muted")}
              aria-label={isLoading || isPreparingAttachment ? t("chat.waiting") : t("chat.send")}
            >
              {isLoading || isPreparingAttachment ? (
                <LoaderCircle className="h-4 w-4 animate-spin motion-reduce:animate-none" aria-hidden="true" />
              ) : (
                <Send className="h-4 w-4" aria-hidden="true" />
              )}
            </button>
          </div>
        </div>
        <div className="mt-1.5 min-h-4 text-xs text-danger-500" role={attachmentError ? "alert" : undefined} aria-live="polite">
          {attachmentError}
        </div>
        {recoveryRunId && onRestore && (
          <div className="mt-2 flex flex-wrap items-center gap-2 text-xs text-text-secondary">
            <button type="button" onClick={() => void handleRestore()}
              disabled={input.length > 0 || attachments.length > 0 || isLoading || isPreparingAttachment || isRestoring}
              aria-busy={isRestoring} className="ui-btn ui-btn-secondary min-h-11">
              {t("chat.restoreFailedInput")}
            </button>
            <span>{t(input.length > 0 || attachments.length > 0 ? "chat.restoreDraftOccupied" : "chat.restoreInputHint")}</span>
          </div>
        )}
        <div className="mt-1 text-xs text-text-secondary" role="status" aria-live="polite">{restorationNotice}</div>
        <div className="mt-2 flex items-center justify-between gap-3 font-mono text-[10px] uppercase tracking-[0.04em] text-text-muted">
          <span className="truncate">{t("chat.composerHint")}</span>
          <span className="shrink-0 tabular-nums">{attachments.length > 0 ? t("chat.attachments", { count: attachments.length }) : t("chat.chars", { count: input.length })}</span>
        </div>
      </div>
    </footer>
  );
}
