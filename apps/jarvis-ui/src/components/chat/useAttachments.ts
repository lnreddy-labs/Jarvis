import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  MAX_ATTACHMENT_BYTES,
  compressImageToDataUrl,
  createPastedTextAttachment,
  createWorkspaceAttachment,
  fileToBase64,
  formatFileSize,
  generateAttachmentId,
  inferAttachmentKind,
  inferMimeType,
  normalizeAttachment,
  parseDataUrl,
  readTextPreviewAndLines,
  shouldCollapseLargePaste,
  textToBase64,
  uploadAttachment,
  type ComposerAttachment,
} from "../../lib/attachments";
import { browserActions, useBrowserStore } from "../../state/browserStore";
import type { ThreadRecord } from "../../types/jarvis";
import type { WorkspaceMentionSelection } from "../WorkspaceMentionPopover";
import { MAX_ATTACHMENTS } from "./utils";

export interface UseAttachmentsOptions {
  thread: ThreadRecord | null;
  isSecondaryPane: boolean;
  setDraft: React.Dispatch<React.SetStateAction<string>>;
  textareaRef: React.RefObject<HTMLTextAreaElement>;
}

export interface UseAttachmentsResult {
  pendingAttachments: ComposerAttachment[];
  attachmentError: string | null;
  setAttachmentError: React.Dispatch<React.SetStateAction<string | null>>;
  isDragging: boolean;
  hasUploadingAttachments: boolean;
  handleFileChange: (e: React.ChangeEvent<HTMLInputElement>) => Promise<void>;
  handlePaste: (e: React.ClipboardEvent<HTMLTextAreaElement>) => Promise<void>;
  handleDragEnter: (e: React.DragEvent<HTMLDivElement>) => void;
  handleDragOver: (e: React.DragEvent<HTMLDivElement>) => void;
  handleDragLeave: (e: React.DragEvent<HTMLDivElement>) => void;
  handleDrop: (e: React.DragEvent<HTMLDivElement>) => Promise<void>;
  removePendingAttachment: (id: string) => void;
  addWorkspaceAttachment: (selection: Exclude<WorkspaceMentionSelection, { kind: "agent" }>) => void;
  clearAttachments: () => void;
}

export function useAttachments({
  thread,
  isSecondaryPane,
  setDraft,
  textareaRef,
}: UseAttachmentsOptions): UseAttachmentsResult {
  const [pendingAttachments, setPendingAttachments] = useState<ComposerAttachment[]>([]);
  const [attachmentError, setAttachmentError] = useState<string | null>(null);
  const [isDragging, setIsDragging] = useState(false);

  const pendingChatScreenshot = useBrowserStore((s) => s.pendingChatScreenshot);

  const pendingAttachmentsRef = useRef<ComposerAttachment[]>([]);
  pendingAttachmentsRef.current = pendingAttachments;

  const dragDepthRef = useRef(0);

  const hasUploadingAttachments = useMemo(
    () => pendingAttachments.some((att) => att.uploading),
    [pendingAttachments]
  );

  // Reset attachment & drag state on thread switch
  useEffect(() => {
    setPendingAttachments([]);
    setAttachmentError(null);
    dragDepthRef.current = 0;
    setIsDragging(false);
  }, [thread?.id]);

  // Seamless `Snap to Chat` screenshot intake from Live Browser (scoped to target thread)
  useEffect(() => {
    if (isSecondaryPane || !pendingChatScreenshot || !thread) return;
    if (
      pendingChatScreenshot.threadId &&
      pendingChatScreenshot.threadId !== thread.id
    ) {
      return;
    }
    const { attachment, prompt } = pendingChatScreenshot;
    browserActions.consumePendingChatScreenshot();

    if (pendingAttachmentsRef.current.length >= MAX_ATTACHMENTS) {
      setAttachmentError(`You can attach up to ${MAX_ATTACHMENTS} items per message.`);
      return;
    }

    const normalized = normalizeAttachment({
      ...attachment,
      kind: "image",
      source: attachment.source || "browser_snap",
      name: attachment.name || attachment.label || "browser-snapshot.png",
      mime_type: attachment.mime_type || "image/png",
    });

    setAttachmentError(null);
    const tempId = normalized.id || generateAttachmentId();
    const targetThreadId = thread.id;
    const hasPersistedUrl = Boolean(normalized.url);
    const parsedData = normalized.data_url ? parseDataUrl(normalized.data_url) : null;

    if (prompt && prompt.trim().length > 0) {
      setDraft((prev) => (prev.trim().length === 0 ? prompt.trim() : prev));
    }

    if (hasPersistedUrl || !parsedData) {
      setPendingAttachments((prev) => {
        if (prev.length >= MAX_ATTACHMENTS) return prev;
        return [...prev, { ...normalized, id: tempId, uploading: false }];
      });
    } else {
      setPendingAttachments((prev) => {
        if (prev.length >= MAX_ATTACHMENTS) return prev;
        return [...prev, { ...normalized, id: tempId, uploading: true }];
      });

      void uploadAttachment(targetThreadId, {
        name: normalized.name,
        mime_type: parsedData.mimeType || normalized.mime_type || "image/png",
        data_base64: parsedData.base64,
        kind: "image",
        source: normalized.source || "browser_snap",
      })
        .then((uploaded) => {
          setPendingAttachments((prev) =>
            prev.map((item) =>
              item.id === tempId
                ? {
                    ...uploaded,
                    data_url: uploaded.url
                      ? undefined
                      : uploaded.data_url || normalized.data_url,
                    uploading: false,
                  }
                : item
            )
          );
        })
        .catch(() => {
          // Fall back cleanly to inline data_url so Snap to Chat still works
          setPendingAttachments((prev) =>
            prev.map((item) =>
              item.id === tempId
                ? { ...item, uploading: false, error: undefined }
                : item
            )
          );
        });
    }

    window.requestAnimationFrame(() => {
      textareaRef.current?.focus();
    });
  }, [isSecondaryPane, pendingChatScreenshot, thread, setDraft, textareaRef]);

  const addFiles = async (files: FileList | File[]) => {
    if (!thread) return;
    setAttachmentError(null);
    const list = Array.from(files);
    if (list.length === 0) return;

    const remainingSlots = Math.max(0, MAX_ATTACHMENTS - pendingAttachments.length);
    if (remainingSlots === 0) {
      setAttachmentError(`You can attach up to ${MAX_ATTACHMENTS} items per message.`);
      return;
    }

    const selected = list.slice(0, remainingSlots);
    if (list.length > remainingSlots) {
      setAttachmentError(`Only the first ${remainingSlots} attachment(s) were added (max ${MAX_ATTACHMENTS}).`);
    }

    const validFiles: File[] = [];
    for (const file of selected) {
      if (file.size > MAX_ATTACHMENT_BYTES) {
        setAttachmentError(
          `"${file.name}" exceeds the ${formatFileSize(MAX_ATTACHMENT_BYTES)} limit.`
        );
        continue;
      }
      validFiles.push(file);
    }
    if (validFiles.length === 0) return;

    const targetThreadId = thread.id;

    await Promise.all(
      validFiles.map(async (file) => {
        const tempId = generateAttachmentId();
        const kind = inferAttachmentKind(file);
        const mime = inferMimeType(file);
        const fileName =
          file.name || (kind === "image" ? "pasted-screenshot.png" : "attachment");

        const placeholder: ComposerAttachment = {
          id: tempId,
          kind,
          name: fileName,
          mime_type: mime,
          size_bytes: file.size,
          source: "user_upload",
          uploading: true,
        };
        setPendingAttachments((prev) => [...prev, placeholder]);

        try {
          if (kind === "image") {
            const compressedDataUrl = await compressImageToDataUrl(file);
            // Show local thumbnail immediately while upload completes
            setPendingAttachments((prev) =>
              prev.map((item) =>
                item.id === tempId ? { ...item, data_url: compressedDataUrl } : item
              )
            );
            const parsed = parseDataUrl(compressedDataUrl);
            const uploadMime = parsed?.mimeType || mime;
            const dataBase64 = parsed?.base64 ?? (await fileToBase64(file));
            const uploaded = await uploadAttachment(targetThreadId, {
              name: fileName,
              mime_type: uploadMime,
              data_base64: dataBase64,
              kind: "image",
              source: "user_upload",
            });
            setPendingAttachments((prev) =>
              prev.map((item) =>
                item.id === tempId
                  ? {
                      ...uploaded,
                      data_url: uploaded.url ? undefined : uploaded.data_url || compressedDataUrl,
                      uploading: false,
                    }
                  : item
              )
            );
          } else {
            const [stats, dataBase64] = await Promise.all([
              readTextPreviewAndLines(file),
              fileToBase64(file),
            ]);
            const uploaded = await uploadAttachment(targetThreadId, {
              name: fileName,
              mime_type: mime,
              data_base64: dataBase64,
              kind: "file",
              source: "user_upload",
              preview_text: stats?.preview_text,
              line_count: stats?.line_count,
            });
            setPendingAttachments((prev) =>
              prev.map((item) =>
                item.id === tempId ? { ...uploaded, uploading: false } : item
              )
            );
          }
        } catch (err) {
          const message =
            err instanceof Error ? err.message : `Failed to attach ${fileName}`;
          setPendingAttachments((prev) =>
            prev.map((item) =>
              item.id === tempId
                ? { ...item, uploading: false, error: message }
                : item
            )
          );
          setAttachmentError(message);
        }
      })
    );
  };

  const handleFileChange = async (e: React.ChangeEvent<HTMLInputElement>) => {
    if (e.target.files && e.target.files.length > 0) {
      await addFiles(e.target.files);
      e.target.value = "";
    }
  };

  const handlePaste = async (e: React.ClipboardEvent<HTMLTextAreaElement>) => {
    const items = Array.from(e.clipboardData?.items ?? []);
    const files: File[] = [];
    for (const item of items) {
      if (item.kind === "file") {
        const f = item.getAsFile();
        if (f) files.push(f);
      }
    }
    if (files.length > 0) {
      e.preventDefault();
      await addFiles(files);
      return;
    }

    const pastedText = e.clipboardData?.getData("text/plain") ?? "";
    if (thread && shouldCollapseLargePaste(pastedText)) {
      if (pendingAttachments.length >= MAX_ATTACHMENTS) {
        setAttachmentError(`You can attach up to ${MAX_ATTACHMENTS} items per message.`);
        return;
      }
      e.preventDefault();
      setAttachmentError(null);

      const pastedChip = createPastedTextAttachment(pastedText);
      const tempId = pastedChip.id;
      const targetThreadId = thread.id;

      setPendingAttachments((prev) => [...prev, { ...pastedChip, uploading: true }]);

      try {
        const uploaded = await uploadAttachment(targetThreadId, {
          name: pastedChip.name,
          mime_type: pastedChip.mime_type,
          data_base64: textToBase64(pastedText),
          kind: "pasted_text",
          source: "paste",
          preview_text: pastedChip.preview_text,
          line_count: pastedChip.line_count,
        });
        setPendingAttachments((prev) =>
          prev.map((item) =>
            item.id === tempId ? { ...uploaded, uploading: false } : item
          )
        );
      } catch (err) {
        const message =
          err instanceof Error ? err.message : "Failed to save pasted text";
        setPendingAttachments((prev) =>
          prev.map((item) =>
            item.id === tempId ? { ...item, uploading: false, error: message } : item
          )
        );
        setAttachmentError(message);
      }
    }
  };

  const handleDragEnter = (e: React.DragEvent<HTMLDivElement>) => {
    if (Array.from(e.dataTransfer.types).includes("Files")) {
      e.preventDefault();
      dragDepthRef.current += 1;
      setIsDragging(true);
    }
  };

  const handleDragOver = (e: React.DragEvent<HTMLDivElement>) => {
    if (Array.from(e.dataTransfer.types).includes("Files")) {
      e.preventDefault();
      e.dataTransfer.dropEffect = "copy";
      if (!isDragging) setIsDragging(true);
    }
  };

  const handleDragLeave = (e: React.DragEvent<HTMLDivElement>) => {
    if (Array.from(e.dataTransfer.types).includes("Files")) {
      e.preventDefault();
      dragDepthRef.current = Math.max(0, dragDepthRef.current - 1);
      if (dragDepthRef.current === 0) {
        setIsDragging(false);
      }
    }
  };

  const handleDrop = async (e: React.DragEvent<HTMLDivElement>) => {
    e.preventDefault();
    dragDepthRef.current = 0;
    setIsDragging(false);
    if (e.dataTransfer.files && e.dataTransfer.files.length > 0) {
      await addFiles(e.dataTransfer.files);
    }
  };

  const removePendingAttachment = useCallback((id: string) => {
    setPendingAttachments((prev) => prev.filter((att) => att.id !== id));
  }, []);

  const addWorkspaceAttachment = useCallback(
    (selection: Exclude<WorkspaceMentionSelection, { kind: "agent" }>) => {
      setAttachmentError(null);
      setPendingAttachments((prev) => {
        if (prev.some((a) => a.path && a.path === selection.path)) {
          return prev;
        }
        if (prev.length >= MAX_ATTACHMENTS) {
          setAttachmentError(`You can attach up to ${MAX_ATTACHMENTS} items per message.`);
          return prev;
        }
        return [...prev, createWorkspaceAttachment(selection)];
      });
    },
    []
  );

  const clearAttachments = useCallback(() => {
    setPendingAttachments([]);
    setAttachmentError(null);
  }, []);

  return {
    pendingAttachments,
    attachmentError,
    setAttachmentError,
    isDragging,
    hasUploadingAttachments,
    handleFileChange,
    handlePaste,
    handleDragEnter,
    handleDragOver,
    handleDragLeave,
    handleDrop,
    removePendingAttachment,
    addWorkspaceAttachment,
    clearAttachments,
  };
}
