import React, { useEffect, useMemo, useState } from "react";
import {
  formatFileSize,
  getFileExtension,
  normalizeAttachment,
  resolveAttachmentUrl,
  type AttachmentLike,
  type ComposerAttachment,
} from "../lib/attachments";
import "./Attachments.css";

export interface AttachmentChipsProps {
  attachments: ComposerAttachment[];
  onRemove: (id: string) => void;
  onPreview?: (attachment: ComposerAttachment) => void;
  error?: string | null;
  onClearError?: () => void;
  disabled?: boolean;
}

export interface MessageAttachmentsProps {
  attachments: AttachmentLike[];
  className?: string;
  onPreviewImage?: (attachment: ComposerAttachment) => void;
}

export interface DragDropOverlayProps {
  visible: boolean;
  title?: string;
  subtitle?: string;
}

type IconTone =
  | "folder"
  | "paste"
  | "pdf"
  | "sheet"
  | "slides"
  | "doc"
  | "code"
  | "file";

const SHEET_EXTS = new Set([".xlsx", ".csv", ".tsv"]);
const SLIDE_EXTS = new Set([".pptx"]);
const DOC_EXTS = new Set([".docx", ".md", ".markdown", ".txt", ".log"]);
const CODE_EXTS = new Set([
  ".ts",
  ".tsx",
  ".js",
  ".jsx",
  ".mjs",
  ".cjs",
  ".rs",
  ".py",
  ".go",
  ".java",
  ".kt",
  ".c",
  ".h",
  ".cpp",
  ".hpp",
  ".cc",
  ".cs",
  ".rb",
  ".php",
  ".swift",
  ".scala",
  ".sh",
  ".bash",
  ".zsh",
  ".ps1",
  ".bat",
  ".html",
  ".htm",
  ".css",
  ".scss",
  ".less",
  ".vue",
  ".svelte",
  ".json",
  ".jsonl",
  ".yaml",
  ".yml",
  ".toml",
  ".xml",
  ".sql",
  ".graphql",
  ".proto",
  ".tf",
  ".dockerfile",
]);

function getAttachmentTone(att: ComposerAttachment): IconTone {
  if (att.kind === "directory") return "folder";
  if (att.kind === "pasted_text") return "paste";
  const ext = getFileExtension(att.name);
  const mime = (att.mime_type || "").toLowerCase();
  if (ext === ".pdf" || mime === "application/pdf") return "pdf";
  if (SHEET_EXTS.has(ext) || mime.includes("spreadsheet") || mime === "text/csv") {
    return "sheet";
  }
  if (SLIDE_EXTS.has(ext) || mime.includes("presentation")) return "slides";
  if (CODE_EXTS.has(ext)) return "code";
  if (DOC_EXTS.has(ext) || mime.includes("wordprocessing")) return "doc";
  return "file";
}

function getExtensionBadge(att: ComposerAttachment): string | null {
  if (att.kind === "directory") return "DIR";
  if (att.kind === "pasted_text") return "TEXT";
  const ext = getFileExtension(att.name);
  if (!ext) return null;
  return ext.slice(1).toUpperCase().slice(0, 6);
}

function getAttachmentMetaText(att: ComposerAttachment): string {
  if (att.uploading) return "Uploading…";
  if (att.error) return att.error;
  if (att.kind === "directory") {
    return "Workspace folder";
  }
  const parts: string[] = [];
  if (typeof att.line_count === "number" && att.line_count > 0) {
    parts.push(`${att.line_count} ${att.line_count === 1 ? "line" : "lines"}`);
  }
  if (att.size_bytes > 0) {
    parts.push(formatFileSize(att.size_bytes));
  } else if (att.path && att.source === "workspace_mention") {
    parts.push("Workspace");
  }
  return parts.join(" · ");
}

function AttachmentIcon({
  tone,
  size = 15,
}: {
  tone: IconTone;
  size?: number;
}) {
  switch (tone) {
    case "folder":
      return (
        <svg
          width={size}
          height={size}
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.9"
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
        >
          <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
        </svg>
      );
    case "paste":
      return (
        <svg
          width={size}
          height={size}
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.9"
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
        >
          <path d="M16 4h2a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h2" />
          <rect x="8" y="2" width="8" height="4" rx="1" ry="1" />
          <line x1="8" y1="12" x2="16" y2="12" />
          <line x1="8" y1="16" x2="13" y2="16" />
        </svg>
      );
    case "code":
      return (
        <svg
          width={size}
          height={size}
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.9"
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
        >
          <polyline points="16 18 22 12 16 6" />
          <polyline points="8 6 2 12 8 18" />
        </svg>
      );
    case "sheet":
      return (
        <svg
          width={size}
          height={size}
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.9"
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
        >
          <rect x="3" y="3" width="18" height="18" rx="2" />
          <line x1="3" y1="9" x2="21" y2="9" />
          <line x1="3" y1="15" x2="21" y2="15" />
          <line x1="9" y1="3" x2="9" y2="21" />
        </svg>
      );
    case "slides":
      return (
        <svg
          width={size}
          height={size}
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.9"
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
        >
          <rect x="2" y="3" width="20" height="14" rx="2" />
          <line x1="8" y1="21" x2="16" y2="21" />
          <line x1="12" y1="17" x2="12" y2="21" />
        </svg>
      );
    case "pdf":
    case "doc":
      return (
        <svg
          width={size}
          height={size}
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.9"
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
        >
          <path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z" />
          <polyline points="14 2 14 8 20 8" />
          <line x1="8" y1="13" x2="16" y2="13" />
          <line x1="8" y1="17" x2="13" y2="17" />
        </svg>
      );
    default:
      return (
        <svg
          width={size}
          height={size}
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.9"
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
        >
          <path d="M13 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V9z" />
          <polyline points="13 2 13 9 20 9" />
        </svg>
      );
  }
}

function AttachmentPreviewModal({
  attachment,
  onClose,
}: {
  attachment: ComposerAttachment;
  onClose: () => void;
}) {
  const [copied, setCopied] = useState(false);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [onClose]);

  const resolvedUrl = resolveAttachmentUrl(attachment);
  const metaText = getAttachmentMetaText(attachment);
  const isImage = attachment.kind === "image" && Boolean(resolvedUrl);

  const handleCopyPreview = async () => {
    const textToCopy = attachment.preview_text || attachment.path || attachment.name;
    try {
      await navigator.clipboard.writeText(textToCopy);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1600);
    } catch {
      // clipboard unavailable
    }
  };

  return (
    <div
      className="att-modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label={`Preview ${attachment.name}`}
      onClick={onClose}
    >
      <div
        className={`att-modal-dialog ${isImage ? "is-image" : "is-doc"}`}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="att-modal-header">
          <div className="att-modal-title-group">
            <span className="att-modal-title" title={attachment.path || attachment.name}>
              {attachment.name}
            </span>
            {metaText && <span className="att-modal-meta">{metaText}</span>}
          </div>
          <div className="att-modal-actions">
            {attachment.preview_text && (
              <button
                type="button"
                className="att-modal-btn"
                onClick={() => void handleCopyPreview()}
              >
                {copied ? "Copied" : "Copy"}
              </button>
            )}
            {attachment.url && resolvedUrl && (
              <a
                href={resolvedUrl}
                target="_blank"
                rel="noopener noreferrer"
                className="att-modal-btn"
              >
                Open
              </a>
            )}
            <button
              type="button"
              className="att-modal-btn"
              onClick={onClose}
              aria-label="Close preview"
            >
              Close (Esc)
            </button>
          </div>
        </div>

        <div className="att-modal-body">
          {isImage && resolvedUrl ? (
            <img
              src={resolvedUrl}
              alt={attachment.name}
              className="att-modal-image"
            />
          ) : (
            <div className="att-modal-doc-body">
              {attachment.path && (
                <div className="att-modal-path-row">
                  <span className="att-modal-path-label">Path</span>
                  <code className="att-modal-path-value">{attachment.path}</code>
                </div>
              )}
              {attachment.preview_text ? (
                <pre className="att-modal-code">
                  <code>{attachment.preview_text}</code>
                </pre>
              ) : (
                <div className="att-modal-empty">
                  <span>
                    {attachment.kind === "directory"
                      ? "Directory attached as workspace context."
                      : `Attached ${attachment.mime_type || "file"} (${formatFileSize(attachment.size_bytes)}).`}
                  </span>
                  {attachment.url && resolvedUrl && (
                    <a
                      href={resolvedUrl}
                      target="_blank"
                      rel="noopener noreferrer"
                      className="att-modal-open-link"
                    >
                      Open original file in new tab ↗
                    </a>
                  )}
                </div>
              )}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}

/**
 * Pending attachment strip rendered inside the chat composer.
 */
export const AttachmentChips: React.FC<AttachmentChipsProps> = ({
  attachments,
  onRemove,
  onPreview,
  error,
  onClearError,
  disabled = false,
}) => {
  const [internalPreview, setInternalPreview] = useState<ComposerAttachment | null>(null);

  if (attachments.length === 0 && !error) {
    return null;
  }

  const handleOpenPreview = (att: ComposerAttachment) => {
    if (att.uploading) return;
    if (onPreview) {
      onPreview(att);
    } else {
      setInternalPreview(att);
    }
  };

  return (
    <>
      <div className="att-composer-bar" role="list" aria-label="Pending attachments">
        {attachments.map((att) => {
          const thumbSrc = att.kind === "image" ? resolveAttachmentUrl(att) : undefined;
          const tone = getAttachmentTone(att);
          const meta = getAttachmentMetaText(att);
          const canPreview = !att.uploading && (Boolean(thumbSrc) || Boolean(att.preview_text) || Boolean(att.url) || Boolean(att.path));

          return (
            <div
              key={att.id}
              role="listitem"
              className={`att-chip ${att.uploading ? "is-uploading" : ""} ${
                att.error ? "has-error" : ""
              } ${att.kind === "directory" ? "is-dir" : ""}`}
            >
              <button
                type="button"
                className="att-chip-main"
                disabled={!canPreview}
                title={
                  att.error
                    ? `${att.name}: ${att.error}`
                    : att.path
                      ? `${att.path} (click to preview)`
                      : `${att.name} (click to preview)`
                }
                onClick={() => handleOpenPreview(att)}
              >
                <span className={`att-chip-visual tone-${tone}`}>
                  {thumbSrc ? (
                    <img
                      src={thumbSrc}
                      alt={att.name}
                      className="att-chip-thumb"
                    />
                  ) : (
                    <AttachmentIcon tone={tone} size={15} />
                  )}
                  {att.uploading && (
                    <span className="att-chip-spinner-overlay" aria-label="Uploading">
                      <span className="att-spinner" />
                    </span>
                  )}
                  {att.error && !att.uploading && (
                    <span className="att-chip-error-dot" aria-label="Upload error" title={att.error}>
                      !
                    </span>
                  )}
                </span>

                <span className="att-chip-info">
                  <span className="att-chip-name">{att.name}</span>
                  {meta && (
                    <span className={`att-chip-meta ${att.error ? "is-error" : ""}`}>
                      {meta}
                    </span>
                  )}
                </span>
              </button>

              <button
                type="button"
                className="att-chip-remove"
                aria-label={`Remove ${att.name}`}
                title="Remove attachment"
                disabled={disabled}
                onClick={() => onRemove(att.id)}
              >
                ×
              </button>
            </div>
          );
        })}

        {error && (
          <div className="att-composer-error" role="alert">
            <svg
              width="13"
              height="13"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              strokeLinecap="round"
              strokeLinejoin="round"
              aria-hidden="true"
            >
              <circle cx="12" cy="12" r="10" />
              <line x1="12" y1="8" x2="12" y2="12" />
              <line x1="12" y1="16" x2="12.01" y2="16" />
            </svg>
            <span>{error}</span>
            {onClearError && (
              <button
                type="button"
                className="att-composer-error-dismiss"
                aria-label="Dismiss attachment error"
                onClick={onClearError}
              >
                ×
              </button>
            )}
          </div>
        )}
      </div>

      {internalPreview && (
        <AttachmentPreviewModal
          attachment={internalPreview}
          onClose={() => setInternalPreview(null)}
        />
      )}
    </>
  );
};

/**
 * Renders persisted user/assistant message attachments:
 * - Image thumbnails with built-in lightbox (or custom `onPreviewImage` callback)
 * - Clickable document, code, pasted text, and workspace folder chips with
 *   expandable inline preview or open-in-tab URL
 */
export const MessageAttachments: React.FC<MessageAttachmentsProps> = ({
  attachments,
  className,
  onPreviewImage,
}) => {
  const [lightboxAtt, setLightboxAtt] = useState<ComposerAttachment | null>(null);
  const [expandedId, setExpandedId] = useState<string | null>(null);
  const [copiedId, setCopiedId] = useState<string | null>(null);

  const normalized = useMemo(
    () => (attachments || []).map(normalizeAttachment),
    [attachments]
  );

  const imageAtts = useMemo(
    () => normalized.filter((a) => a.kind === "image" && Boolean(resolveAttachmentUrl(a))),
    [normalized]
  );

  const chipAtts = useMemo(
    () => normalized.filter((a) => !(a.kind === "image" && Boolean(resolveAttachmentUrl(a)))),
    [normalized]
  );

  if (normalized.length === 0) return null;

  const expandedAtt = expandedId
    ? chipAtts.find((a) => a.id === expandedId) ?? null
    : null;

  const handleImageClick = (att: ComposerAttachment) => {
    if (onPreviewImage) {
      onPreviewImage(att);
    } else {
      setLightboxAtt(att);
    }
  };

  const handleChipClick = (att: ComposerAttachment) => {
    if (att.preview_text || att.path) {
      setExpandedId((cur) => (cur === att.id ? null : att.id));
      return;
    }
    const url = resolveAttachmentUrl(att);
    if (url) {
      window.open(url, "_blank", "noopener,noreferrer");
    }
  };

  const handleCopyText = async (id: string, text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedId(id);
      window.setTimeout(() => {
        setCopiedId((cur) => (cur === id ? null : cur));
      }, 1500);
    } catch {
      // clipboard unavailable
    }
  };

  return (
    <>
      <div className={`att-msg-wrap ${className || ""}`.trim()}>
        {imageAtts.length > 0 && (
          <div className="att-msg-images">
            {imageAtts.map((att) => {
              const src = resolveAttachmentUrl(att);
              if (!src) return null;
              return (
                <button
                  key={att.id}
                  type="button"
                  className="att-msg-img-card"
                  title={`${att.name} — click to zoom`}
                  onClick={() => handleImageClick(att)}
                >
                  <img
                    src={src}
                    alt={att.name}
                    className="att-msg-img"
                    loading="lazy"
                  />
                  <span className="att-msg-img-footer">
                    <span className="att-msg-img-caption">{att.name}</span>
                    {att.size_bytes > 0 && (
                      <span className="att-msg-img-size">
                        {formatFileSize(att.size_bytes)}
                      </span>
                    )}
                  </span>
                </button>
              );
            })}
          </div>
        )}

        {chipAtts.length > 0 && (
          <div className="att-msg-chips">
            {chipAtts.map((att) => {
              const tone = getAttachmentTone(att);
              const badge = getExtensionBadge(att);
              const meta = getAttachmentMetaText(att);
              const isExpanded = expandedId === att.id;
              const openUrl = att.url ? resolveAttachmentUrl(att) : undefined;
              const hasExpandable = Boolean(att.preview_text || att.path);

              return (
                <div
                  key={att.id}
                  className={`att-msg-chip ${isExpanded ? "is-expanded" : ""}`}
                >
                  <button
                    type="button"
                    className="att-msg-chip-btn"
                    title={
                      att.path
                        ? `${att.path}${hasExpandable ? " — click to inspect" : ""}`
                        : att.preview_text
                          ? `${att.name} — click to toggle preview`
                          : openUrl
                            ? `${att.name} — click to open`
                            : att.name
                    }
                    onClick={() => handleChipClick(att)}
                  >
                    <span className={`att-msg-chip-icon tone-${tone}`}>
                      <AttachmentIcon tone={tone} size={14} />
                    </span>
                    <span className="att-msg-chip-body">
                      <span className="att-msg-chip-name">{att.name}</span>
                      {meta && <span className="att-msg-chip-meta">{meta}</span>}
                    </span>
                    {badge && <span className="att-msg-chip-badge">{badge}</span>}
                    {hasExpandable && (
                      <span className="att-msg-chip-caret" aria-hidden="true">
                        {isExpanded ? "▴" : "▾"}
                      </span>
                    )}
                  </button>

                  {openUrl && (
                    <a
                      href={openUrl}
                      target="_blank"
                      rel="noopener noreferrer"
                      className="att-msg-chip-open"
                      title={`Open ${att.name} in new tab`}
                      aria-label={`Open ${att.name} in new tab`}
                    >
                      <svg
                        width="12"
                        height="12"
                        viewBox="0 0 24 24"
                        fill="none"
                        stroke="currentColor"
                        strokeWidth="2"
                        strokeLinecap="round"
                        strokeLinejoin="round"
                        aria-hidden="true"
                      >
                        <path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6" />
                        <polyline points="15 3 21 3 21 9" />
                        <line x1="10" y1="14" x2="21" y2="3" />
                      </svg>
                    </a>
                  )}
                </div>
              );
            })}
          </div>
        )}

        {expandedAtt && (
          <div className="att-inline-preview">
            <div className="att-inline-preview-head">
              <span className="att-inline-preview-title" title={expandedAtt.path || expandedAtt.name}>
                {expandedAtt.path || expandedAtt.name}
              </span>
              <div className="att-inline-preview-actions">
                {(expandedAtt.preview_text || expandedAtt.path) && (
                  <button
                    type="button"
                    className="att-inline-preview-btn"
                    onClick={() =>
                      void handleCopyText(
                        expandedAtt.id,
                        expandedAtt.preview_text || expandedAtt.path || expandedAtt.name
                      )
                    }
                  >
                    {copiedId === expandedAtt.id ? "Copied" : "Copy"}
                  </button>
                )}
                {expandedAtt.url && (
                  <a
                    href={resolveAttachmentUrl(expandedAtt)}
                    target="_blank"
                    rel="noopener noreferrer"
                    className="att-inline-preview-btn"
                  >
                    Open ↗
                  </a>
                )}
                <button
                  type="button"
                  className="att-inline-preview-btn"
                  onClick={() => setExpandedId(null)}
                  aria-label="Close preview"
                >
                  ×
                </button>
              </div>
            </div>
            {expandedAtt.preview_text ? (
              <pre className="att-inline-preview-code">
                <code>{expandedAtt.preview_text}</code>
              </pre>
            ) : (
              <div className="att-inline-preview-path">
                <code>{expandedAtt.path}</code>
              </div>
            )}
          </div>
        )}
      </div>

      {lightboxAtt && (
        <AttachmentPreviewModal
          attachment={lightboxAtt}
          onClose={() => setLightboxAtt(null)}
        />
      )}
    </>
  );
};

/**
 * Full-pane drag-and-drop overlay displayed while dragging files over chat.
 */
export const DragDropOverlay: React.FC<DragDropOverlayProps> = ({
  visible,
  title = "Drop files or images to attach",
  subtitle = "Images, PDFs, Office docs, CSV, JSON, Markdown, and source code (up to 20 MB)",
}) => {
  if (!visible) return null;

  return (
    <div className="att-drop-overlay" aria-live="polite" aria-label={title}>
      <div className="att-drop-card">
        <div className="att-drop-icon" aria-hidden="true">
          <svg
            width="28"
            height="28"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.8"
            strokeLinecap="round"
            strokeLinejoin="round"
          >
            <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" />
            <polyline points="17 8 12 3 7 8" />
            <line x1="12" y1="3" x2="12" y2="15" />
          </svg>
        </div>
        <div className="att-drop-title">{title}</div>
        <div className="att-drop-subtitle">{subtitle}</div>
      </div>
    </div>
  );
};
