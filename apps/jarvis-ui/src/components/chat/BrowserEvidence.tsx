import React, { useEffect, useMemo } from "react";
import { resolveAttachmentUrl } from "../../lib/attachments";
import {
  browserActions,
  selectThreadBrowserView,
  useBrowserStore,
} from "../../state/browserStore";
import { useNavigationStore } from "../../state/navigationStore";
import type { AttachmentRecord } from "../../types/jarvis";
import type { BrowserHeaderState, VisualEvidenceItem } from "./types";

export function useBrowserHeaderState(threadId?: string | null): BrowserHeaderState {
  const browser = useBrowserStore();
  const rightPanelByThread = useNavigationStore((s) => s.rightPanelByThread);
  const rightPanelTab = useNavigationStore((s) => s.rightPanelTab);

  return useMemo(() => {
    const view = selectThreadBrowserView(
      browser,
      { rightPanelByThread, rightPanelTab },
      threadId
    );
    return {
      threadId: view.threadId,
      stageOpen: view.stageOpen,
      running: view.running,
      isAgentBrowsing: view.isAgentBrowsing,
      activeDomain: view.activeDomain,
      liveActionLabel: view.liveActionLabel,
      needsHumanControl: view.needsHumanControl,
      handoffReason: view.handoffReason,
      controlOwner: view.controlOwner,
      threadTabCount: view.threadTabCount,
    };
  }, [browser, rightPanelByThread, rightPanelTab, threadId]);
}

export const GlobeIcon: React.FC<{ size?: number }> = ({ size = 15 }) => (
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
    <circle cx="12" cy="12" r="10" />
    <line x1="2" y1="12" x2="22" y2="12" />
    <path d="M12 2a15.3 15.3 0 0 1 4 10 15.3 15.3 0 0 1-4 10 15.3 15.3 0 0 1-4-10 15.3 15.3 0 0 1 4-10z" />
  </svg>
);

export const VisualEvidenceStrip: React.FC<{
  items: VisualEvidenceItem[];
  className?: string;
  onPreviewImage: (att: AttachmentRecord) => void;
  onOpenBrowser: () => void;
}> = ({ items, className, onPreviewImage, onOpenBrowser }) => {
  if (items.length === 0) return null;
  return (
    <div
      className={`calm-evidence-strip ${className ?? ""}`.trim()}
      aria-label="Browser visual evidence"
    >
      {items.map(({ attachment, caption }) => {
        const src = resolveAttachmentUrl(attachment);
        if (!src) return null;
        return (
          <div key={attachment.id || src} className="calm-evidence-card">
            <button
              type="button"
              className="calm-evidence-thumb-btn"
              title={`${caption} — click to zoom`}
              onClick={() => onPreviewImage(attachment)}
            >
              <img
                src={src}
                alt={caption}
                className="calm-evidence-img"
                loading="lazy"
              />
              <span className="calm-evidence-zoom-badge" aria-hidden="true">
                <svg
                  width="11"
                  height="11"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="2.1"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                >
                  <circle cx="11" cy="11" r="7" />
                  <line x1="21" y1="21" x2="16.65" y2="16.65" />
                  <line x1="11" y1="8" x2="11" y2="14" />
                  <line x1="8" y1="11" x2="14" y2="11" />
                </svg>
                <span>Inspect</span>
              </span>
            </button>
            <div className="calm-evidence-footer">
              <div className="calm-evidence-meta">
                <span className="calm-evidence-icon" aria-hidden="true">
                  <svg
                    width="12"
                    height="12"
                    viewBox="0 0 24 24"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="1.9"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                  >
                    <rect x="3" y="4" width="18" height="14" rx="2" />
                    <line x1="3" y1="9" x2="21" y2="9" />
                  </svg>
                </span>
                <span className="calm-evidence-caption" title={caption}>
                  {caption}
                </span>
              </div>
              <button
                type="button"
                className="calm-evidence-open-btn"
                title="Open Live Browser"
                aria-label="Open Live Browser"
                onClick={onOpenBrowser}
              >
                <GlobeIcon size={13} />
              </button>
            </div>
          </div>
        );
      })}
    </div>
  );
};

export const BrowserHeaderTrigger: React.FC<BrowserHeaderState> = ({
  threadId,
  stageOpen,
  running,
  isAgentBrowsing,
  activeDomain,
  liveActionLabel,
  needsHumanControl,
  handoffReason,
  controlOwner,
  threadTabCount,
}) => {
  // State 1 — Handoff Needed (strictly scoped to THIS thread)
  if (needsHumanControl) {
    return (
      <button
        type="button"
        className="calm-browser-pill is-handoff"
        title={
          handoffReason
            ? `Browser input needed: ${handoffReason}`
            : "Browser input needed — click to take control"
        }
        aria-label={
          handoffReason
            ? `Browser input needed: ${handoffReason}`
            : "Browser input needed — click to take control"
        }
        onClick={() => browserActions.openStage({ threadId })}
      >
        <span className="calm-browser-dot is-amber" aria-hidden="true" />
        <span className="calm-browser-pill-text">Browser Input</span>
        <span className="calm-browser-pill-cta" aria-hidden="true">
          · Take Control
        </span>
      </button>
    );
  }

  // State 2 — Agent Actively Browsing in THIS thread
  if (isAgentBrowsing && !stageOpen) {
    const browsingLabel = activeDomain ? `Browsing ${activeDomain}` : "Browsing";
    const tooltip = liveActionLabel
      ? `${liveActionLabel} — click to watch live`
      : activeDomain
        ? `Jarvis is browsing ${activeDomain} — click to watch live`
        : "Jarvis is browsing — click to watch live";
    return (
      <button
        type="button"
        className="calm-browser-pill is-browsing"
        title={tooltip}
        aria-label={`${browsingLabel} — Watch live browser`}
        onClick={() => browserActions.openStage({ threadId })}
      >
        <span className="calm-browser-dot is-live" aria-hidden="true" />
        <span className="calm-browser-pill-label truncate">{browsingLabel}</span>
        <span className="calm-browser-pill-sep" aria-hidden="true">
          ·
        </span>
        <span className="calm-browser-pill-watch">Watch</span>
      </button>
    );
  }

  // State 3 — Idle / Stage Open
  const hasThreadSession = running && threadTabCount > 0;
  const title = stageOpen
    ? "Close Live Browser (Ctrl+Shift+B)"
    : hasThreadSession
      ? `Open Live Browser — ${threadTabCount} tab${threadTabCount > 1 ? "s" : ""} in this thread (Ctrl+Shift+B)`
      : running
        ? "Open Live Browser (Ctrl+Shift+B)"
        : "Open Live Browser (Ctrl+Shift+B)";

  return (
    <button
      type="button"
      className={`calm-browser-icon-btn ${stageOpen ? "is-open" : ""}`}
      title={title}
      aria-label={stageOpen ? "Close Live Browser" : "Open Live Browser"}
      aria-pressed={stageOpen}
      onClick={() => browserActions.toggleStage(threadId)}
    >
      <GlobeIcon size={15} />
      {!stageOpen && hasThreadSession && (
        <span
          className={`calm-browser-icon-dot ${
            controlOwner === "human" ? "is-amber" : "is-live"
          }`}
          aria-hidden="true"
        />
      )}
    </button>
  );
};

export const ImageLightbox: React.FC<{
  image: AttachmentRecord | null;
  threadId?: string | null;
  onClose: () => void;
}> = ({ image, threadId, onClose }) => {
  useEffect(() => {
    if (!image) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [image, onClose]);

  if (!image) return null;

  return (
    <div
      className="lightbox-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Screenshot preview"
      onClick={onClose}
    >
      <div className="lightbox-content" onClick={(e) => e.stopPropagation()}>
        <div className="lightbox-header">
          <span>{image.label || image.name || "Screenshot"}</span>
          <div className="calm-lightbox-actions">
            <button
              type="button"
              className="btn-ghost btn-xs"
              onClick={() => {
                onClose();
                browserActions.openStage({ threadId });
              }}
            >
              Open Browser
            </button>
            <button
              type="button"
              className="btn-ghost btn-xs"
              onClick={onClose}
            >
              Close (Esc)
            </button>
          </div>
        </div>
        <img
          src={resolveAttachmentUrl(image)}
          alt={image.label || image.name || "Full screenshot"}
          className="lightbox-img"
        />
      </div>
    </div>
  );
};
