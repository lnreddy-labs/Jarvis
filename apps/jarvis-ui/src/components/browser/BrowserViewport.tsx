import React from "react";
import type { BrowserWsState, InspectedElement, ViewportPresetId } from "./types";

export interface BrowserViewportProps {
  running: boolean;
  threadId: string | null;
  isThreadIsolated: boolean;
  isolationBusy: boolean;
  onToggleIsolation: () => void;
  emptyUrlInput: string;
  onEmptyUrlChange: (val: string) => void;
  starting: boolean;
  onLaunchBrowser: (initialUrl?: string) => void;
  viewportRef: React.RefObject<HTMLDivElement>;
  imgRef: React.RefObject<HTMLImageElement>;
  viewportFocused: boolean;
  onViewportFocus: () => void;
  onViewportBlur: () => void;
  pickMode: boolean;
  onCancelPickMode: () => void;
  onClearHoverElement: () => void;
  isAgentActivelyDriving: boolean;
  isHumanInControl: boolean;
  frameSrc: string | null;
  presetId: ViewportPresetId;
  wsState: BrowserWsState;
  activeTabId: string | null;
  onManualReconnect: () => void;
  onMouseDown: (e: React.MouseEvent<HTMLImageElement>) => void;
  onMouseUp: (e: React.MouseEvent<HTMLImageElement>) => void;
  onMouseMove: (e: React.MouseEvent<HTMLImageElement>) => void;
  onKeyDown: (e: React.KeyboardEvent<HTMLDivElement>) => void;
  onKeyUp: (e: React.KeyboardEvent<HTMLDivElement>) => void;
  onPaste: (e: React.ClipboardEvent<HTMLDivElement>) => void;
  overlayStyle: React.CSSProperties | null;
  activeHighlight: InspectedElement | null;
  showDrivingPrompt: boolean;
  controlBusy: boolean;
  onTakeControl: () => void;
  onDismissDrivingPrompt: () => void;
  activeDriverName: string;
  hudLabel: string;
  pickedElement: InspectedElement | null;
  elementNote: string;
  copiedFlag: "url" | "selector" | null;
  onElementNoteChange: (val: string) => void;
  onCopySelector: (selector: string) => void;
  onDismissPickedElement: () => void;
  onSendPickedElement: (e?: React.FormEvent) => void;
}

export const BrowserViewport: React.FC<BrowserViewportProps> = ({
  running,
  threadId,
  isThreadIsolated,
  isolationBusy,
  onToggleIsolation,
  emptyUrlInput,
  onEmptyUrlChange,
  starting,
  onLaunchBrowser,
  viewportRef,
  imgRef,
  viewportFocused,
  onViewportFocus,
  onViewportBlur,
  pickMode,
  onCancelPickMode,
  onClearHoverElement,
  isAgentActivelyDriving,
  isHumanInControl,
  frameSrc,
  presetId,
  wsState,
  activeTabId,
  onManualReconnect,
  onMouseDown,
  onMouseUp,
  onMouseMove,
  onKeyDown,
  onKeyUp,
  onPaste,
  overlayStyle,
  activeHighlight,
  showDrivingPrompt,
  controlBusy,
  onTakeControl,
  onDismissDrivingPrompt,
  activeDriverName,
  hudLabel,
  pickedElement,
  elementNote,
  copiedFlag,
  onElementNoteChange,
  onCopySelector,
  onDismissPickedElement,
  onSendPickedElement,
}) => {
  if (!running) {
    return (
      <div className="lb-empty-stage">
        <div className="lb-empty-icon" aria-hidden="true">
          <svg
            width="22"
            height="22"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.7"
            strokeLinecap="round"
            strokeLinejoin="round"
          >
            <circle cx="12" cy="12" r="9.5" />
            <path d="M2.5 12h19" />
            <path d="M12 2.5a14.5 14.5 0 0 1 0 19" />
            <path d="M12 2.5a14.5 14.5 0 0 0 0 19" />
          </svg>
        </div>
        <div className="lb-empty-copy">
          <h3 className="lb-empty-title">Live Browser</h3>
          <p className="lb-empty-sub">
            {isThreadIsolated
              ? "Isolated browser session — cookies & logins stay separate for this thread"
              : "Shared persistent browser — logins stay saved across threads and runs"}
          </p>
        </div>
        {threadId && (
          <button
            type="button"
            className={`lb-isolation-toggle ${isThreadIsolated ? "is-isolated" : ""}`}
            aria-pressed={isThreadIsolated}
            data-isolated={isThreadIsolated ? "true" : "false"}
            disabled={isolationBusy}
            title={
              isThreadIsolated
                ? "Isolated session active — cookies, logins, and storage in this thread are separated from other threads. Click to switch to Shared."
                : "Shared session — cookies and logins are shared across threads. Click to isolate this thread's cookies & storage for multi-account workflows."
            }
            onClick={onToggleIsolation}
          >
            <svg
              width="10.5"
              height="10.5"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2.1"
              strokeLinecap="round"
              strokeLinejoin="round"
              aria-hidden="true"
            >
              {isThreadIsolated ? (
                <>
                  <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" />
                  <path d="M9 12l2 2 4-4" />
                </>
              ) : (
                <>
                  <rect x="3" y="11" width="18" height="11" rx="2" ry="2" />
                  <path d="M7 11V7a5 5 0 0 1 9.9-1" />
                </>
              )}
            </svg>
            <span>{isThreadIsolated ? "Isolated Session" : "Shared Session"}</span>
          </button>
        )}
        <form
          className="lb-empty-form"
          onSubmit={(e) => {
            e.preventDefault();
            onLaunchBrowser(emptyUrlInput.trim() || undefined);
          }}
        >
          <input
            type="text"
            className="lb-empty-url"
            value={emptyUrlInput}
            onChange={(e) => onEmptyUrlChange(e.target.value)}
            placeholder="https://… (optional)"
            aria-label="Initial URL to open"
          />
          <button type="submit" className="lb-launch-btn" disabled={starting}>
            {starting ? "Launching…" : "Launch Browser"}
          </button>
        </form>
      </div>
    );
  }

  return (
    <>
      <div
        ref={viewportRef}
        tabIndex={0}
        className={`lb-stage ${viewportFocused ? "focused" : ""} ${
          pickMode ? "picking" : ""
        } ${isAgentActivelyDriving ? "is-agent-driving" : ""} ${
          isHumanInControl ? "is-human-control" : ""
        }`}
        onFocus={onViewportFocus}
        onBlur={onViewportBlur}
        onKeyDown={onKeyDown}
        onKeyUp={onKeyUp}
        onPaste={onPaste}
        onMouseLeave={() => {
          if (pickMode) onClearHoverElement();
        }}
      >
        {frameSrc ? (
          <img
            ref={imgRef}
            src={frameSrc}
            alt="Live shared browser viewport"
            className={`lb-stage-img ${presetId === "fit" ? "fit-mode" : ""}`}
            draggable={false}
            onContextMenu={(e) => e.preventDefault()}
            onMouseDown={onMouseDown}
            onMouseUp={onMouseUp}
            onMouseMove={onMouseMove}
          />
        ) : (
          <div className="lb-stage-placeholder">
            <span>
              {wsState === "connecting"
                ? "Connecting to shared browser…"
                : wsState === "error"
                  ? "Browser stream disconnected."
                  : "Enter a URL above or ask Jarvis to browse."}
            </span>
            {(wsState === "error" || (wsState === "idle" && activeTabId)) && (
              <button
                type="button"
                className="lb-reconnect-btn"
                onClick={onManualReconnect}
              >
                Reconnect stream
              </button>
            )}
          </div>
        )}

        {/* Element Picker Active Banner */}
        {pickMode && (
          <div className="lb-pick-hint">
            <span>Click any element to inspect · Esc to cancel</span>
            <button
              type="button"
              className="lb-pick-cancel"
              onClick={onCancelPickMode}
            >
              Cancel
            </button>
          </div>
        )}

        {/* Real-time Element Picker Highlight Overlay */}
        {overlayStyle && activeHighlight && (
          <div className="rp-picker-overlay" style={overlayStyle}>
            <span className="rp-picker-tag">
              &lt;{activeHighlight.tag}
              {activeHighlight.id ? `#${activeHighlight.id}` : ""}
              {activeHighlight.classes.length > 0 ? `.${activeHighlight.classes[0]}` : ""}&gt;{" "}
              {activeHighlight.rect.width}×{activeHighlight.rect.height}
            </span>
          </div>
        )}

        {/* Gentle 1-Click Driving Protection Prompt */}
        {showDrivingPrompt && isAgentActivelyDriving && (
          <div className="lb-driving-prompt" role="alert">
            <span>Jarvis is driving · Click &ldquo;Take Control&rdquo; to interact</span>
            <button
              type="button"
              className="lb-driving-prompt-btn"
              disabled={controlBusy}
              onClick={onTakeControl}
            >
              Take Control
            </button>
            <button
              type="button"
              className="lb-driving-prompt-close"
              aria-label="Dismiss notice"
              onClick={onDismissDrivingPrompt}
            >
              ×
            </button>
          </div>
        )}

        {/* Translucent Live Action HUD */}
        {isAgentActivelyDriving && (
          <div className="lb-action-hud" aria-live="polite">
            <span className="lb-dot pulsing" />
            <span className="lb-action-hud-agent">{activeDriverName}</span>
            <span className="lb-action-hud-sep">·</span>
            <span className="lb-action-hud-label">{hudLabel}</span>
          </div>
        )}
      </div>

      {/* Picked Element Action Card (Point-and-Prompt) */}
      {pickedElement && (
        <form className="rp-picked-card" onSubmit={onSendPickedElement}>
          <div className="rp-picked-head">
            <div className="rp-picked-meta truncate">
              <span className="rp-picked-badge">&lt;{pickedElement.tag}&gt;</span>
              <code className="rp-picked-sel truncate" title={pickedElement.selector}>
                {pickedElement.selector}
              </code>
            </div>
            <div className="rp-picked-actions">
              <button
                type="button"
                className="rp-link-btn"
                onClick={() => onCopySelector(pickedElement.selector)}
              >
                {copiedFlag === "selector" ? "Copied" : "Copy"}
              </button>
              <button
                type="button"
                className="rp-link-btn"
                onClick={onDismissPickedElement}
                aria-label="Dismiss picked element"
              >
                ×
              </button>
            </div>
          </div>
          {pickedElement.text && (
            <div className="rp-picked-text truncate">“{pickedElement.text}”</div>
          )}
          <div className="rp-picked-prompt-row">
            <input
              type="text"
              className="rp-url-input"
              value={elementNote}
              onChange={(e) => onElementNoteChange(e.target.value)}
              placeholder="Tell Jarvis what to do with this element…"
              autoFocus
            />
            <button type="submit" className="rp-mini-btn rp-mini-btn-accent">
              Send
            </button>
          </div>
        </form>
      )}
    </>
  );
};
