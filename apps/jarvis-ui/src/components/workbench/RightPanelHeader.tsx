import React from "react";
import type { RightPanelTab, ThreadRecord } from "../../types/jarvis";

export interface RightPanelHeaderProps {
  effectiveTab: RightPanelTab;
  maximized: boolean;
  onSelectTab: (tab: RightPanelTab) => void;
  onToggleMaximize?: () => void;
  onClose: () => void;
  // Tab status indicators
  browserNeedsHumanControl: boolean;
  browserIsAgentBrowsing: boolean;
  browserThreadTabCount: number;
  changedFilesCount: number;
  pendingWorkInputCount: number;
  activeWorkBadgeCount: number;
  totalWorkCount: number;
  // Context bar (thread & split-pane binding)
  activeThread: ThreadRecord | null;
  workingDir: string;
  isSplitActive: boolean;
  isSecondaryBound: boolean;
  secondaryThreadId: string | null;
  onSwitchPane: () => void;
}

export const RightPanelHeader: React.FC<RightPanelHeaderProps> = ({
  effectiveTab,
  maximized,
  onSelectTab,
  onToggleMaximize,
  onClose,
  browserNeedsHumanControl,
  browserIsAgentBrowsing,
  browserThreadTabCount,
  changedFilesCount,
  pendingWorkInputCount,
  activeWorkBadgeCount,
  totalWorkCount,
  activeThread,
  workingDir,
  isSplitActive,
  isSecondaryBound,
  secondaryThreadId,
  onSwitchPane,
}) => {
  return (
    <>
      {/* 46px Unified Thread-Scoped Workbench Header */}
      <div className="rp-header">
        <div className="rp-tabs" role="tablist" aria-label="Thread workspace views">
          <button
            type="button"
            role="tab"
            aria-selected={effectiveTab === "browser"}
            className={`rp-tab ${effectiveTab === "browser" ? "active" : ""}`}
            onClick={() => onSelectTab("browser")}
          >
            <svg
              width="13"
              height="13"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.9"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <circle cx="12" cy="12" r="10" />
              <line x1="2" y1="12" x2="22" y2="12" />
              <path d="M12 2a15.3 15.3 0 0 1 4 10 15.3 15.3 0 0 1-4 10 15.3 15.3 0 0 1-4-10 15.3 15.3 0 0 1 4-10z" />
            </svg>
            <span>Browser</span>
            {browserNeedsHumanControl ? (
              <span className="rp-tab-dot is-warn" title="Browser input needed" />
            ) : browserIsAgentBrowsing ? (
              <span className="rp-tab-dot is-live" title="Jarvis is browsing" />
            ) : browserThreadTabCount > 0 ? (
              <span className="rp-tab-badge">{browserThreadTabCount}</span>
            ) : null}
          </button>

          <button
            type="button"
            role="tab"
            aria-selected={effectiveTab === "files"}
            className={`rp-tab ${effectiveTab === "files" ? "active" : ""}`}
            onClick={() => onSelectTab("files")}
          >
            <svg
              width="13"
              height="13"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.9"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
            </svg>
            <span>Files</span>
            {changedFilesCount > 0 && <span className="rp-tab-badge">{changedFilesCount}</span>}
          </button>

          <button
            type="button"
            role="tab"
            aria-selected={effectiveTab === "work"}
            className={`rp-tab ${effectiveTab === "work" ? "active" : ""}`}
            onClick={() => onSelectTab("work")}
          >
            <svg
              width="13"
              height="13"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.9"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <polyline points="22 12 18 12 15 21 9 3 6 12 2 12" />
            </svg>
            <span>Work</span>
            {pendingWorkInputCount > 0 ? (
              <span className="rp-tab-badge rp-tab-badge-warn">{pendingWorkInputCount}</span>
            ) : activeWorkBadgeCount > 0 ? (
              <span className="rp-tab-badge rp-tab-badge-live">{activeWorkBadgeCount}</span>
            ) : totalWorkCount > 0 ? (
              <span className="rp-tab-badge">{totalWorkCount}</span>
            ) : null}
          </button>
        </div>

        <div className="rp-header-actions">
          {onToggleMaximize && (
            <button
              type="button"
              className={`rp-header-btn ${maximized ? "active" : ""}`}
              title={
                maximized
                  ? "Restore split view (Ctrl+Shift+\\)"
                  : "Maximize panel (Ctrl+Shift+\\)"
              }
              aria-label={maximized ? "Restore right panel" : "Maximize right panel"}
              onClick={onToggleMaximize}
            >
              {maximized ? (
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
                  <polyline points="4 14 10 14 10 20" />
                  <polyline points="20 10 14 10 14 4" />
                  <line x1="14" y1="10" x2="21" y2="3" />
                  <line x1="3" y1="21" x2="10" y2="14" />
                </svg>
              ) : (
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
                  <polyline points="15 3 21 3 21 9" />
                  <polyline points="9 21 3 21 3 15" />
                  <line x1="21" y1="3" x2="14" y2="10" />
                  <line x1="3" y1="21" x2="10" y2="14" />
                </svg>
              )}
            </button>
          )}
          <button
            type="button"
            className="rp-close-btn"
            title="Close panel (Cmd/Ctrl + \)"
            aria-label="Close panel"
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
        </div>
      </div>

      {/* Compact Thread Context Chip — shows active bound thread & split pane */}
      {activeThread && (
        <div
          className={`rp-context-bar ${isSecondaryBound ? "is-secondary" : ""}`}
          title={
            workingDir
              ? `Workbench bound to ${activeThread.title || "thread"} (${workingDir})`
              : `Workbench bound to ${activeThread.title || "thread"}`
          }
        >
          <div className="rp-context-chip">
            <span className="rp-context-dot" aria-hidden="true" />
            {isSplitActive && (
              <span className={`rp-pane-badge ${isSecondaryBound ? "is-secondary" : ""}`}>
                {isSecondaryBound ? "Pane 2" : "Pane 1"}
              </span>
            )}
            <span className="rp-context-title truncate">
              {activeThread.title || "Untitled thread"}
            </span>
          </div>
          {isSplitActive && secondaryThreadId && (
            <button
              type="button"
              className="rp-context-switch-btn"
              title={
                isSecondaryBound
                  ? "Bind workbench to primary pane (Pane 1)"
                  : "Bind workbench to secondary pane (Pane 2)"
              }
              onClick={onSwitchPane}
            >
              ⇄ {isSecondaryBound ? "Pane 1" : "Pane 2"}
            </button>
          )}
        </div>
      )}
    </>
  );
};
