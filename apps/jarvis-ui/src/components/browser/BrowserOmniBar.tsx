import React from "react";
import type { BrowserDevToolsDrawerTab } from "../../types/jarvis";
import type { BrowserWsState, ViewportPresetId } from "./types";
import { VIEWPORT_PRESETS } from "./utils";

export interface BrowserOmniBarProps {
  wsState: BrowserWsState;
  running: boolean;
  managed: boolean;
  headed: boolean;
  urlInput: string;
  isUrlDirty: boolean;
  starting: boolean;
  currentUrl: string;
  copiedFlag: "url" | "selector" | null;
  menuOpen: boolean;
  menuWrapRef: React.RefObject<HTMLDivElement>;
  pickMode: boolean;
  hasMenuErrorDot: boolean;
  hasMenuWarnDot: boolean;
  autoOpenOnAgentBrowse: boolean;
  presetId: ViewportPresetId;
  rotated: boolean;
  customW: string;
  customH: string;
  viewportDims: { width: number; height: number };
  isMobileEmulated: boolean;
  drawerTab: BrowserDevToolsDrawerTab;
  errorCount: number;
  warnCount: number;
  consoleCount: number;
  failedNetCount: number;
  networkCount: number;
  capturesCount: number;
  popoutBusy: boolean;
  embeddedInWorkbench: boolean;
  isMaximized: boolean;
  onNavigateSubmit: (e: React.FormEvent) => void;
  onUrlFocus: () => void;
  onUrlBlur: () => void;
  onUrlChange: (val: string) => void;
  onBack: () => void;
  onForward: () => void;
  onReload: () => void;
  onSnapToChat: () => void;
  onToggleMenu: () => void;
  onCloseMenu: () => void;
  onToggleAutoOpen: () => void;
  onTogglePickMode: () => void;
  onPresetChange: (preset: ViewportPresetId) => void;
  onCustomWChange: (val: string) => void;
  onCustomHChange: (val: string) => void;
  onApplyCustomViewport: () => void;
  onRotate: () => void;
  onToggleDrawerTab: (tab: Exclude<BrowserDevToolsDrawerTab, "none">) => void;
  onTogglePopout: () => void;
  onCopyUrl: () => void;
  onStopBrowser: () => void;
  onToggleMaximize?: () => void;
  onClose?: () => void;
}

export const BrowserOmniBar: React.FC<BrowserOmniBarProps> = ({
  wsState,
  running,
  managed,
  headed,
  urlInput,
  isUrlDirty,
  starting,
  currentUrl,
  copiedFlag,
  menuOpen,
  menuWrapRef,
  pickMode,
  hasMenuErrorDot,
  hasMenuWarnDot,
  autoOpenOnAgentBrowse,
  presetId,
  rotated,
  customW,
  customH,
  viewportDims,
  isMobileEmulated,
  drawerTab,
  errorCount,
  warnCount,
  consoleCount,
  failedNetCount,
  networkCount,
  capturesCount,
  popoutBusy,
  embeddedInWorkbench,
  isMaximized,
  onNavigateSubmit,
  onUrlFocus,
  onUrlBlur,
  onUrlChange,
  onBack,
  onForward,
  onReload,
  onSnapToChat,
  onToggleMenu,
  onCloseMenu,
  onToggleAutoOpen,
  onTogglePickMode,
  onPresetChange,
  onCustomWChange,
  onCustomHChange,
  onApplyCustomViewport,
  onRotate,
  onToggleDrawerTab,
  onTogglePopout,
  onCopyUrl,
  onStopBrowser,
  onToggleMaximize,
  onClose,
}) => {
  return (
    <form className="lb-calm-omnibar" onSubmit={onNavigateSubmit}>
      <div className="lb-nav-btns">
        <button
          type="button"
          className="lb-btn-icon"
          title="Back"
          aria-label="Back"
          disabled={wsState !== "live"}
          onClick={onBack}
        >
          <svg
            width="14"
            height="14"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="2"
            strokeLinecap="round"
            strokeLinejoin="round"
          >
            <polyline points="15 18 9 12 15 6" />
          </svg>
        </button>
        <button
          type="button"
          className="lb-btn-icon"
          title="Forward"
          aria-label="Forward"
          disabled={wsState !== "live"}
          onClick={onForward}
        >
          <svg
            width="14"
            height="14"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="2"
            strokeLinecap="round"
            strokeLinejoin="round"
          >
            <polyline points="9 18 15 12 9 6" />
          </svg>
        </button>
        <button
          type="button"
          className="lb-btn-icon"
          title="Reload"
          aria-label="Reload page"
          disabled={wsState !== "live"}
          onClick={onReload}
        >
          <svg
            width="13"
            height="13"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="2"
            strokeLinecap="round"
            strokeLinejoin="round"
          >
            <polyline points="23 4 23 10 17 10" />
            <path d="M20.49 15a9 9 0 1 1-2.12-9.36L23 10" />
          </svg>
        </button>
      </div>

      <div className={`lb-url-box ${isUrlDirty ? "has-go" : ""}`}>
        <input
          type="text"
          className="lb-url-input"
          value={urlInput}
          onFocus={onUrlFocus}
          onBlur={onUrlBlur}
          onChange={(e) => onUrlChange(e.target.value)}
          placeholder="Enter URL (auto-launches browser)…"
          aria-label="Browser URL"
        />
        {isUrlDirty && (
          <button
            type="submit"
            className="lb-url-go"
            title="Navigate (Enter)"
            aria-label="Navigate to URL"
            disabled={starting}
          >
            <svg
              width="11"
              height="11"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2.4"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <line x1="5" y1="12" x2="19" y2="12" />
              <polyline points="12 5 19 12 12 19" />
            </svg>
          </button>
        )}
      </div>

      <div className="lb-omni-actions">
        <button
          type="button"
          className="lb-snap-btn"
          title="Capture screenshot and attach directly to Chat"
          aria-label="Snap screenshot to Chat"
          disabled={wsState !== "live"}
          onClick={onSnapToChat}
        >
          <svg
            width="13"
            height="13"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="2"
            strokeLinecap="round"
            strokeLinejoin="round"
          >
            <path d="M23 19a2 2 0 0 1-2 2H3a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h4l2-3h6l2 3h4a2 2 0 0 1 2 2z" />
            <circle cx="12" cy="13" r="4" />
          </svg>
          <span>Snap</span>
        </button>

        {/* ⋯ Power Overflow Menu */}
        <div className="lb-menu-wrap" ref={menuWrapRef}>
          <button
            type="button"
            className={`lb-btn-icon ${menuOpen ? "is-open" : ""} ${pickMode ? "is-accent" : ""}`}
            title="Browser tools & settings"
            aria-label="Browser tools menu"
            aria-expanded={menuOpen}
            onClick={onToggleMenu}
          >
            <svg width="15" height="15" viewBox="0 0 24 24" fill="currentColor">
              <circle cx="5" cy="12" r="1.8" />
              <circle cx="12" cy="12" r="1.8" />
              <circle cx="19" cy="12" r="1.8" />
            </svg>
            {hasMenuErrorDot && <span className="lb-badge-dot" />}
            {hasMenuWarnDot && <span className="lb-badge-dot warn" />}
          </button>

          {menuOpen && (
            <div className="lb-overflow-menu" role="menu">
              {/* Auto-open toggle */}
              <button
                type="button"
                role="menuitemcheckbox"
                aria-checked={autoOpenOnAgentBrowse}
                className="lb-menu-item"
                onClick={onToggleAutoOpen}
              >
                <span className="lb-menu-item-left">
                  <span className="lb-menu-item-icon">
                    <svg
                      width="14"
                      height="14"
                      viewBox="0 0 24 24"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="2"
                    >
                      <rect x="3" y="4" width="18" height="16" rx="2" />
                      <line x1="14" y1="4" x2="14" y2="20" />
                    </svg>
                  </span>
                  <span>Auto-open when Jarvis browses</span>
                </span>
                <span className={`lb-toggle-track ${autoOpenOnAgentBrowse ? "on" : ""}`}>
                  <span className="lb-toggle-thumb" />
                </span>
              </button>

              {/* Pick Element → Ask Jarvis */}
              <button
                type="button"
                role="menuitem"
                className={`lb-menu-item ${pickMode ? "is-active" : ""}`}
                disabled={wsState !== "live"}
                onClick={() => {
                  onTogglePickMode();
                  onCloseMenu();
                }}
              >
                <span className="lb-menu-item-left">
                  <span className="lb-menu-item-icon">
                    <svg
                      width="14"
                      height="14"
                      viewBox="0 0 24 24"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="2"
                    >
                      <circle cx="12" cy="12" r="8" />
                      <path d="M12 2v4M12 18v4M2 12h4M18 12h4" />
                    </svg>
                  </span>
                  <span>Pick Element → Ask Jarvis</span>
                </span>
                {pickMode && <span className="lb-menu-item-right">Active</span>}
              </button>

              <div className="lb-menu-sep" />

              {/* Viewport inline selector */}
              <div className="lb-menu-section-label">Viewport</div>
              <div className="lb-menu-viewport-block">
                <div className="lb-vp-pills">
                  {VIEWPORT_PRESETS.map((p) => (
                    <button
                      key={p.id}
                      type="button"
                      className={`lb-vp-pill ${presetId === p.id ? "active" : ""}`}
                      disabled={wsState !== "live"}
                      onClick={() => onPresetChange(p.id)}
                    >
                      {p.shortLabel}
                    </button>
                  ))}
                </div>

                {running && (
                  <div className="lb-vp-extra-row">
                    <span className="lb-vp-dim-label">
                      {viewportDims.width}×{viewportDims.height}
                      {isMobileEmulated ? " · Touch" : ""}
                    </span>

                    {presetId === "custom" ? (
                      <div className="lb-vp-custom-inputs">
                        <input
                          type="number"
                          min={280}
                          max={2560}
                          value={customW}
                          onChange={(e) => onCustomWChange(e.target.value)}
                          onBlur={onApplyCustomViewport}
                          onKeyDown={(e) => {
                            if (e.key === "Enter") {
                              e.preventDefault();
                              onApplyCustomViewport();
                            }
                          }}
                          aria-label="Custom width"
                        />
                        <span>×</span>
                        <input
                          type="number"
                          min={280}
                          max={2000}
                          value={customH}
                          onChange={(e) => onCustomHChange(e.target.value)}
                          onBlur={onApplyCustomViewport}
                          onKeyDown={(e) => {
                            if (e.key === "Enter") {
                              e.preventDefault();
                              onApplyCustomViewport();
                            }
                          }}
                          aria-label="Custom height"
                        />
                      </div>
                    ) : presetId !== "fit" ? (
                      <button
                        type="button"
                        className={`lb-vp-pill ${rotated ? "active" : ""}`}
                        disabled={wsState !== "live"}
                        onClick={onRotate}
                      >
                        Rotate
                      </button>
                    ) : null}
                  </div>
                )}
              </div>

              <div className="lb-menu-sep" />

              {/* DevTools Drawer */}
              <div className="lb-menu-section-label">DevTools Drawer</div>
              <button
                type="button"
                role="menuitem"
                className={`lb-menu-item ${drawerTab === "console" ? "is-active" : ""}`}
                disabled={!running}
                onClick={() => {
                  onToggleDrawerTab("console");
                  onCloseMenu();
                }}
              >
                <span className="lb-menu-item-left">
                  <span className="lb-menu-item-icon">
                    <svg
                      width="13.5"
                      height="13.5"
                      viewBox="0 0 24 24"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="2"
                    >
                      <polyline points="4 17 10 11 4 5" />
                      <line x1="12" y1="19" x2="20" y2="19" />
                    </svg>
                  </span>
                  <span>Console</span>
                </span>
                <span className="lb-menu-item-right">
                  {errorCount > 0 ? (
                    <span className="lb-count-badge err">{errorCount}</span>
                  ) : warnCount > 0 ? (
                    <span className="lb-count-badge warn">{warnCount}</span>
                  ) : consoleCount > 0 ? (
                    <span className="lb-count-badge">{consoleCount}</span>
                  ) : null}
                </span>
              </button>

              <button
                type="button"
                role="menuitem"
                className={`lb-menu-item ${drawerTab === "network" ? "is-active" : ""}`}
                disabled={!running}
                onClick={() => {
                  onToggleDrawerTab("network");
                  onCloseMenu();
                }}
              >
                <span className="lb-menu-item-left">
                  <span className="lb-menu-item-icon">
                    <svg
                      width="13.5"
                      height="13.5"
                      viewBox="0 0 24 24"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="2"
                    >
                      <path d="M5 12h14M12 5l7 7-7 7" />
                    </svg>
                  </span>
                  <span>Network</span>
                </span>
                <span className="lb-menu-item-right">
                  {failedNetCount > 0 ? (
                    <span className="lb-count-badge err">{failedNetCount}</span>
                  ) : networkCount > 0 ? (
                    <span className="lb-count-badge">{networkCount}</span>
                  ) : null}
                </span>
              </button>

              <button
                type="button"
                role="menuitem"
                className={`lb-menu-item ${drawerTab === "captures" ? "is-active" : ""}`}
                disabled={!running}
                onClick={() => {
                  onToggleDrawerTab("captures");
                  onCloseMenu();
                }}
              >
                <span className="lb-menu-item-left">
                  <span className="lb-menu-item-icon">
                    <svg
                      width="13.5"
                      height="13.5"
                      viewBox="0 0 24 24"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="2"
                    >
                      <rect x="3" y="3" width="18" height="18" rx="2" />
                      <circle cx="8.5" cy="8.5" r="1.5" />
                      <polyline points="21 15 16 10 5 21" />
                    </svg>
                  </span>
                  <span>Captures</span>
                </span>
                <span className="lb-menu-item-right">
                  {capturesCount > 0 && <span className="lb-count-badge">{capturesCount}</span>}
                </span>
              </button>

              <div className="lb-menu-sep" />

              {/* Native Pop-Out / Return to Background */}
              <button
                type="button"
                role="menuitem"
                className="lb-menu-item"
                disabled={popoutBusy}
                onClick={() => {
                  onCloseMenu();
                  onTogglePopout();
                }}
              >
                <span className="lb-menu-item-left">
                  <span className="lb-menu-item-icon">
                    <svg
                      width="13.5"
                      height="13.5"
                      viewBox="0 0 24 24"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="2"
                    >
                      <path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6" />
                      <polyline points="15 3 21 3 21 9" />
                      <line x1="10" y1="14" x2="21" y2="3" />
                    </svg>
                  </span>
                  <span>
                    {popoutBusy
                      ? "Switching window…"
                      : headed
                        ? "Return to Background"
                        : "Pop Out Native Window"}
                  </span>
                </span>
                {headed && <span className="lb-headed-pill">Open</span>}
              </button>

              {/* Copy Current URL */}
              <button
                type="button"
                role="menuitem"
                className="lb-menu-item"
                disabled={!currentUrl || currentUrl === "about:blank"}
                onClick={() => {
                  onCopyUrl();
                  onCloseMenu();
                }}
              >
                <span className="lb-menu-item-left">
                  <span className="lb-menu-item-icon">
                    <svg
                      width="13.5"
                      height="13.5"
                      viewBox="0 0 24 24"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="2"
                    >
                      <rect x="9" y="9" width="13" height="13" rx="2" />
                      <path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" />
                    </svg>
                  </span>
                  <span>{copiedFlag === "url" ? "Copied URL" : "Copy Current URL"}</span>
                </span>
              </button>

              {/* Stop Browser */}
              {running && managed && (
                <>
                  <div className="lb-menu-sep" />
                  <button
                    type="button"
                    role="menuitem"
                    className="lb-menu-item is-danger"
                    onClick={onStopBrowser}
                  >
                    <span className="lb-menu-item-left">
                      <span className="lb-menu-item-icon">
                        <svg
                          width="13.5"
                          height="13.5"
                          viewBox="0 0 24 24"
                          fill="none"
                          stroke="currentColor"
                          strokeWidth="2"
                        >
                          <rect x="6" y="6" width="12" height="12" rx="2" />
                        </svg>
                      </span>
                      <span>Stop Browser</span>
                    </span>
                  </button>
                </>
              )}
            </div>
          )}
        </div>

        {!embeddedInWorkbench && (onToggleMaximize || onClose) && (
          <span className="lb-omni-divider" aria-hidden="true" />
        )}

        {!embeddedInWorkbench && onToggleMaximize && (
          <button
            type="button"
            className={`lb-btn-icon ${isMaximized ? "is-active" : ""}`}
            title={isMaximized ? "Restore split view" : "Maximize browser stage"}
            aria-label={isMaximized ? "Restore browser stage" : "Maximize browser stage"}
            onClick={onToggleMaximize}
          >
            {isMaximized ? (
              <svg
                width="13.5"
                height="13.5"
                viewBox="0 0 24 24"
                fill="none"
                stroke="currentColor"
                strokeWidth="2"
                strokeLinecap="round"
                strokeLinejoin="round"
              >
                <polyline points="4 14 10 14 10 20" />
                <polyline points="20 10 14 10 14 4" />
                <line x1="14" y1="10" x2="21" y2="3" />
                <line x1="3" y1="21" x2="10" y2="14" />
              </svg>
            ) : (
              <svg
                width="13.5"
                height="13.5"
                viewBox="0 0 24 24"
                fill="none"
                stroke="currentColor"
                strokeWidth="2"
                strokeLinecap="round"
                strokeLinejoin="round"
              >
                <polyline points="15 3 21 3 21 9" />
                <polyline points="9 21 3 21 3 15" />
                <line x1="21" y1="3" x2="14" y2="10" />
                <line x1="3" y1="21" x2="10" y2="14" />
              </svg>
            )}
          </button>
        )}

        {!embeddedInWorkbench && onClose && (
          <button
            type="button"
            className="lb-btn-icon"
            title="Close browser stage"
            aria-label="Close browser stage"
            onClick={onClose}
          >
            <svg
              width="14"
              height="14"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <line x1="18" y1="6" x2="6" y2="18" />
              <line x1="6" y1="6" x2="18" y2="18" />
            </svg>
          </button>
        )}
      </div>
    </form>
  );
};
