import React, { useMemo, useState } from "react";
import { isImageAttachment, resolveAttachmentUrl } from "../lib/attachments";
import { browserActions, useBrowserStore } from "../state/browserStore";
import { chatActions, useChatStore } from "../state/chatStore";
import { navigationActions } from "../state/navigationStore";
import type { ImageAttachment } from "../types/jarvis";
import { LiveBrowserPanel } from "./LiveBrowserPanel";
import "./BrowserStage.css";

export const BrowserStage: React.FC = () => {
  const { stageOpen, stageWidth, stageMaximized, isAgentBrowsing, controlOwner, needsHumanControl } =
    useBrowserStore();
  const { messages, selectedThreadId } = useChatStore();
  const [previewLightbox, setPreviewLightbox] = useState<ImageAttachment | null>(null);

  const capturedScreenshots = useMemo<ImageAttachment[]>(() => {
    const out: ImageAttachment[] = [];
    for (const m of messages) {
      if (m.attachments && m.attachments.length > 0) {
        for (const att of m.attachments) {
          if (!isImageAttachment(att)) continue;
          const resolvedSrc = resolveAttachmentUrl(att);
          if (!resolvedSrc) continue;
          out.push({
            ...att,
            data_url: resolvedSrc,
            label: att.label || att.name || "Screenshot",
          });
        }
      }
    }
    return out.reverse();
  }, [messages]);

  if (!stageOpen) return null;

  const handleStartResize = (e: React.MouseEvent) => {
    e.preventDefault();
    const startX = e.clientX;
    const startWidth = stageWidth;
    const onMove = (ev: MouseEvent) => {
      const delta = startX - ev.clientX;
      browserActions.setStageWidth(startWidth + delta, false);
    };
    const onUp = (ev: MouseEvent) => {
      const delta = startX - ev.clientX;
      browserActions.setStageWidth(startWidth + delta, true);
      document.removeEventListener("mousemove", onMove);
      document.removeEventListener("mouseup", onUp);
      document.body.style.cursor = "";
      document.body.style.userSelect = "";
    };
    document.body.style.cursor = "col-resize";
    document.body.style.userSelect = "none";
    document.addEventListener("mousemove", onMove);
    document.addEventListener("mouseup", onUp);
  };

  const handleSendToChat = (promptText: string) => {
    if (!selectedThreadId) return;
    navigationActions.openSurface("chat");
    void chatActions.sendMessage(selectedThreadId, promptText, false);
  };

  const handleAttachScreenshotToChat = (attachment: ImageAttachment, prompt?: string) => {
    browserActions.stageScreenshotForChat(attachment, prompt);
  };

  const stateToneClass = needsHumanControl
    ? "is-handoff"
    : controlOwner === "human"
      ? "is-human"
      : isAgentBrowsing
        ? "is-agent-driving"
        : "";

  return (
    <aside
      className={`browser-stage ${stageMaximized ? "is-maximized" : ""} ${stateToneClass}`}
      style={stageMaximized ? undefined : { width: `${stageWidth}px` }}
      aria-label="Live Browser Stage"
    >
      <div
        className="browser-stage-resize-handle"
        title={
          stageMaximized
            ? "Double-click to restore split view"
            : "Drag to resize · Double-click to maximize"
        }
        onMouseDown={stageMaximized ? undefined : handleStartResize}
        onDoubleClick={() => browserActions.toggleStageMaximized(selectedThreadId)}
      />

      <div className="browser-stage-inner">
        <LiveBrowserPanel
          threadId={selectedThreadId}
          capturedScreenshots={capturedScreenshots}
          onSendToChat={handleSendToChat}
          onAttachScreenshotToChat={handleAttachScreenshotToChat}
          onOpenLightbox={setPreviewLightbox}
          isMaximized={stageMaximized}
          onToggleMaximize={() => browserActions.toggleStageMaximized(selectedThreadId)}
          onClose={() => browserActions.closeStage(selectedThreadId)}
        />
      </div>

      {previewLightbox && (
        <div
          className="lightbox-backdrop"
          role="dialog"
          aria-modal="true"
          onClick={() => setPreviewLightbox(null)}
        >
          <div className="lightbox-content" onClick={(e) => e.stopPropagation()}>
            <div className="lightbox-header">
              <span>{previewLightbox.label || previewLightbox.name || "Screenshot"}</span>
              <button
                type="button"
                className="btn-ghost btn-xs"
                onClick={() => setPreviewLightbox(null)}
              >
                Close
              </button>
            </div>
            <img
              src={resolveAttachmentUrl(previewLightbox)}
              alt={previewLightbox.label || previewLightbox.name || "Full screenshot"}
              className="lightbox-img"
            />
          </div>
        </div>
      )}
    </aside>
  );
};
