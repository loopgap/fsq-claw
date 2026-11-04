import { useEffect, useRef, useState } from "react";
import { FileText, ImagePlus, LoaderCircle, Paperclip, Send, X } from "lucide-react";
import { useI18n } from "@/i18n";
import type { ContentPart } from "@/store/appStore";

interface Props {
  onSend: (content: string, inputParts?: ContentPart[]) => Promise<boolean>;
  isLoading: boolean;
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
  size: number;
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

function attachmentBytes(attachment: PendingAttachment): number {
  if (attachment.part.type === "image_base64") {
    return attachment.part.media_type.length + attachment.part.data.length;
  }
  if (attachment.part.type === "file_text") {
    return attachment.part.name.length + attachment.part.media_type.length + attachment.part.text.length;
  }
  return 0;
}

export function ChatInput({ onSend, isLoading }: Props) {
  const { t } = useI18n();
  const [input, setInput] = useState("");
  const [attachments, setAttachments] = useState<PendingAttachment[]>([]);
  const [attachmentError, setAttachmentError] = useState("");
  const [isPreparingAttachment, setIsPreparingAttachment] = useState(false);
  const [isDragging, setIsDragging] = useState(false);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const dragDepthRef = useRef(0);

  useEffect(() => {
    if (textareaRef.current) {
      textareaRef.current.style.height = "auto";
      textareaRef.current.style.height = `${Math.min(textareaRef.current.scrollHeight, 200)}px`;
    }
  }, [input]);

  const handleFiles = async (files: FileList | File[] | null) => {
    if (!files || files.length === 0) return;
    setAttachmentError("");
    const selected = Array.from(files);
    if (attachments.length + selected.length > MAX_ATTACHMENT_PARTS) {
      setAttachmentError(t("chat.attachmentTooMany"));
      return;
    }
    setIsPreparingAttachment(true);
    try {
      const next: PendingAttachment[] = [];
      let requestBytes = new TextEncoder().encode(input).byteLength + attachments.reduce(
        (total, attachment) => total + attachmentBytes(attachment),
        0,
      );
      for (const file of selected) {
        const id = `${file.name}:${file.lastModified}:${file.size}`;
        if (attachments.some((attachment) => attachment.id === id) || next.some((attachment) => attachment.id === id)) {
          continue;
        }
        if (SUPPORTED_IMAGE_TYPES.has(file.type)) {
          const data = await encodeFile(file);
          const encodedBytes = file.type.length + data.length;
          if (requestBytes + encodedBytes > MAX_REQUEST_BYTES) {
            setAttachmentError(t("chat.attachmentBudget"));
            break;
          }
          requestBytes += encodedBytes;
          next.push({
            id,
            name: file.name,
            size: file.size,
            kind: "image",
            part: { type: "image_base64", media_type: file.type, data, detail: "auto" },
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
        const encodedBytes = file.name.length + mediaType.length + text.length;
        if (requestBytes + encodedBytes > MAX_REQUEST_BYTES) {
          setAttachmentError(t("chat.attachmentBudget"));
          break;
        }
        requestBytes += encodedBytes;
        next.push({
          id,
          name: file.name,
          size: file.size,
          kind: "text",
          part: { type: "file_text", name: file.name, media_type: mediaType, text },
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
    if ((!input.trim() && attachments.length === 0) || isLoading || isPreparingAttachment) return;
    const content = input.trim();
    const parts = attachments.map(({ part }) => part);
    try {
      const started = await onSend(content, parts);
      if (started !== true) {
        setAttachmentError(t("chat.sendNotStarted"));
        return;
      }
      setInput("");
      setAttachments([]);
      setAttachmentError("");
    } catch {
      setAttachmentError(t("chat.sendNotStarted"));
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
    setAttachments((current) => current.filter((attachment) => attachment.id !== id));
    setAttachmentError("");
  };

  const canSend = (input.trim().length > 0 || attachments.length > 0)
    && !isLoading
    && !isPreparingAttachment;

  return (
    <div className="border-t border-border-primary bg-surface-secondary/50 px-3 py-3 backdrop-blur-sm sm:px-6 sm:py-4">
      <div className="mx-auto w-full max-w-5xl">
        <div
          className={`relative glass-panel transition-colors ${isDragging ? "border-accent-cyan bg-accent-cyan/5" : ""}`}
          onDragEnter={handleDragEnter}
          onDragOver={(event) => event.preventDefault()}
          onDragLeave={handleDragLeave}
          onDrop={handleDrop}
        >
          <label htmlFor="chat-message" className="sr-only">{t("chat.messageLabel")}</label>
          {isDragging && (
            <div className="pointer-events-none absolute inset-1 z-10 flex items-center justify-center rounded-lg border-2 border-dashed border-accent-cyan bg-surface-secondary/95 text-sm font-medium text-accent-cyan" role="status">
              <Paperclip className="mr-2 h-4 w-4" aria-hidden="true" />
              {t("chat.dropFiles")}
            </div>
          )}
          {attachments.length > 0 && (
            <div className="flex flex-wrap gap-2 px-3 pt-3" aria-label={t("chat.attachments", { count: attachments.length })}>
              {attachments.map((attachment) => (
                <div key={attachment.id} className="inline-flex min-h-11 max-w-full items-center gap-2 rounded-lg border border-border-primary bg-surface-tertiary px-2 py-1.5 text-xs">
                  {attachment.kind === "image" ? <ImagePlus className="h-4 w-4 shrink-0 text-accent-cyan" aria-hidden="true" /> : <FileText className="h-4 w-4 shrink-0 text-accent-cyan" aria-hidden="true" />}
                  <span className="max-w-48 truncate" title={attachment.name}>{attachment.name}</span>
                  <span className="shrink-0 text-text-muted">{Math.max(1, Math.round(attachment.size / 1024))} KB</span>
                  <button
                    type="button"
                    onClick={() => removeAttachment(attachment.id)}
                    className="motion-press inline-flex min-h-11 min-w-11 items-center justify-center rounded-md text-text-muted transition-colors duration-200 ease-out hover:bg-surface-hover hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent-cyan"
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
            onChange={(event) => setInput(event.target.value)}
            onKeyDown={handleKeyDown}
            placeholder={t("chat.messagePlaceholder")}
            className="min-h-11 max-h-[200px] w-full resize-none bg-transparent px-4 py-3 pr-28 text-sm focus:outline-none"
            rows={1}
            disabled={isLoading || isPreparingAttachment}
          />
          <div className="absolute bottom-1 right-1 flex items-center gap-1">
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
              className="motion-press inline-flex min-h-11 min-w-11 items-center justify-center rounded-lg text-text-muted transition-colors duration-200 ease-out hover:bg-surface-hover hover:text-text-primary disabled:cursor-not-allowed disabled:opacity-40 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent-cyan"
              aria-label={t("chat.attach")}
              title={t("chat.attach")}
            >
              <Paperclip className="h-4 w-4" aria-hidden="true" />
            </button>
            <button
              type="button"
              onClick={() => void handleSend()}
              disabled={!canSend}
              className={`motion-press inline-flex min-h-11 min-w-11 items-center justify-center rounded-lg transition-colors ${
                canSend
                  ? "bg-claw-600 text-white hover:bg-claw-500 shadow-lg shadow-claw-600/20"
                  : "text-text-muted cursor-not-allowed"
              }`}
              aria-label={isLoading || isPreparingAttachment ? t("chat.waiting") : t("chat.send")}
            >
              {isLoading || isPreparingAttachment ? (
                <LoaderCircle className="h-4 w-4 animate-spin motion-reduce:animate-none" />
              ) : (
                <Send className="w-4 h-4" />
              )}
            </button>
          </div>
        </div>
        <div className="mt-2 min-h-4 text-xs text-red-400" role={attachmentError ? "alert" : undefined} aria-live="polite">
          {attachmentError}
        </div>
        <div className="mt-2 flex items-center justify-between gap-3 text-xs text-text-muted">
          <span className="truncate">{t("chat.composerHint")}</span>
          <span className="shrink-0">{attachments.length > 0 ? t("chat.attachments", { count: attachments.length }) : t("chat.chars", { count: input.length })}</span>
        </div>
      </div>
    </div>
  );
}
