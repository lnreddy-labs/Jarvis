import React from "react";
import type {
  BrowserControlOwner,
  BrowserTabInfo,
  BrowserTabScope,
} from "../../types/jarvis";
import type { BrowserWsState } from "./types";

export interface BrowserTabStripProps {
  visibleTabs: BrowserTabInfo[];
  totalTabCount: number;
  threadTabCount: number;
  hasOtherTabs: boolean;
  tabScope: BrowserTabScope;
  onTabScopeChange: (scope: BrowserTabScope) => void;
  activeTabId: string | null;
  threadId: string | null;
  threadTitleById: Map<string, string>;
  tabControlOwners: Record<string, BrowserControlOwner>;
  wsState: BrowserWsState;
  headed: boolean;
  isHumanInControl: boolean;
  isAgentActivelyDriving: boolean;
  drivingOtherThreadTitle: string | null;
  activeDriverName: string;
  hudLabel: string;
  viewportDims: { width: number; height: number };
  controlBusy: boolean;
  isThreadIsolated: boolean;
  isolationBusy: boolean;
  onToggleIsolation: () => void;
  onSelectTab: (id: string) => void;
  onCloseTab: (id: string, e: React.MouseEvent) => void;
  onNewTab: () => void;
  onTakeControl: () => void;
}

export const BrowserTabStrip: React.FC<BrowserTabStripProps> = ({
  visibleTabs,
  totalTabCount,
  threadTabCount,
  hasOtherTabs,
  tabScope,
  onTabScopeChange,
  activeTabId,
  threadId,
  threadTitleById,
  tabControlOwners,
  wsState,
  headed,
  isHumanInControl,
  isAgentActivelyDriving,
  drivingOtherThreadTitle,
  activeDriverName,
  hudLabel,
  viewportDims,
  controlBusy,
  isThreadIsolated,
  isolationBusy,
  onToggleIsolation,
  onSelectTab,
  onCloseTab,
  onNewTab,
  onTakeControl,
}) => {
  return (
    <div className="lb-calm-tabstrip">
      <div className="lb-tabs-scroll" role="tablist" aria-label="Browser tabs">
        {visibleTabs.map((tab) => {
          const isSel = tab.id === activeTabId;
          const isAgentTab = Boolean(tab.is_agent_tab);
          const isIsolatedTab = tab.isolated === true;
          const isTabHumanControlled = Boolean(
            tab.control_owner === "human" || tabControlOwners[tab.id] === "human"
          );
          const tabOwnerTid = tab.owner_thread_id ?? null;
          const belongsToOtherThread = Boolean(
            threadId && tabOwnerTid && tabOwnerTid !== threadId
          );
          const tabOwnerThreadTitle = tabOwnerTid
            ? threadTitleById.get(tabOwnerTid) || "Another thread"
            : null;
          const ownerTooltip = tab.owner_label || tab.owner_agent_id;
          const tabTitle = [
            isIsolatedTab
              ? "Isolated session (separate cookies & storage for this thread)"
              : "",
            isTabHumanControlled
              ? tab.handoff_reason
                ? `Human control · ${tab.handoff_reason}`
                : "Human control active on this tab"
              : "",
            belongsToOtherThread && tabOwnerThreadTitle
              ? `Thread: ${tabOwnerThreadTitle}`
              : isAgentTab && ownerTooltip
                ? `Agent tab · ${ownerTooltip}`
                : isAgentTab
                  ? "Agent tab"
                  : "",
            tab.title || "New Tab",
            tab.url,
          ]
            .filter(Boolean)
            .join("\n");

          return (
            <div
              key={tab.id}
              role="tab"
              tabIndex={0}
              aria-selected={isSel}
              className={`lb-tab ${isSel ? "active" : ""} ${isAgentTab ? "is-agent-tab" : ""} ${
                isTabHumanControlled ? "is-human-tab" : ""
              } ${belongsToOtherThread ? "is-other-thread" : ""} ${
                isIsolatedTab ? "is-isolated-tab" : ""
              }`}
              title={tabTitle}
              onClick={() => onSelectTab(tab.id)}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  onSelectTab(tab.id);
                }
              }}
            >
              <span className="lb-tab-icon" aria-hidden="true">
                {isTabHumanControlled ? (
                  <span className="lb-dot warn" />
                ) : isSel ? (
                  <span className={`lb-dot ${wsState === "live" ? "live" : ""}`} />
                ) : (
                  <svg
                    width="11"
                    height="11"
                    viewBox="0 0 24 24"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="2"
                  >
                    <circle cx="12" cy="12" r="9" />
                    <line x1="3" y1="12" x2="21" y2="12" />
                  </svg>
                )}
              </span>

              {isIsolatedTab && (
                <span
                  className="lb-tab-isolated-icon"
                  title="Isolated cookie & storage session"
                  aria-label="Isolated session"
                >
                  <svg
                    width="10"
                    height="10"
                    viewBox="0 0 24 24"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="2.2"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                  >
                    <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" />
                  </svg>
                </span>
              )}

              <span className="lb-tab-title">{tab.title || "New Tab"}</span>

              {isTabHumanControlled ? (
                <span
                  className="lb-human-pill"
                  title={tab.handoff_reason || "You are driving this tab"}
                >
                  <span className="lb-human-pill-dot" />
                  <span>Control</span>
                </span>
              ) : belongsToOtherThread ? (
                <span
                  className="lb-thread-pill"
                  title={
                    tabOwnerThreadTitle
                      ? `Opened in "${tabOwnerThreadTitle}"`
                      : "Opened in another thread"
                  }
                >
                  Other
                </span>
              ) : isAgentTab ? (
                <span
                  className="lb-agent-pill"
                  title={ownerTooltip ? `Owned by ${ownerTooltip}` : "Background agent tab"}
                >
                  <span className="lb-agent-pill-dot" />
                  <span>Agent</span>
                </span>
              ) : null}

              {totalTabCount > 1 && (
                <button
                  type="button"
                  className="lb-tab-close"
                  title="Close tab"
                  aria-label={`Close ${tab.title || "tab"}`}
                  onClick={(e) => onCloseTab(tab.id, e)}
                >
                  ×
                </button>
              )}
            </div>
          );
        })}
        <button
          type="button"
          className="lb-tab-new"
          title={
            isThreadIsolated
              ? "Open new isolated browser tab for this thread"
              : "Open new browser tab for this thread"
          }
          aria-label="New tab"
          onClick={onNewTab}
        >
          +
        </button>
        {threadId && threadTabCount > 0 && hasOtherTabs && (
          <button
            type="button"
            className={`lb-scope-toggle ${tabScope === "all" ? "is-all" : ""}`}
            title={
              tabScope === "all"
                ? `Show only this thread's tabs (${threadTabCount})`
                : `Show all shared Chromium tabs (${totalTabCount})`
            }
            onClick={() => onTabScopeChange(tabScope === "all" ? "thread" : "all")}
          >
            {tabScope === "all" ? `Thread (${threadTabCount})` : `All (${totalTabCount})`}
          </button>
        )}
      </div>

      <div className="lb-control-cluster">
        {threadId && (
          <button
            type="button"
            className={`lb-isolation-toggle ${isThreadIsolated ? "is-isolated" : ""}`}
            aria-pressed={isThreadIsolated}
            data-isolated={isThreadIsolated ? "true" : "false"}
            disabled={isolationBusy}
            title={
              isThreadIsolated
                ? "Isolated session — cookies, logins, and storage in this thread are separated from other threads for multi-account workflows. Click to switch to Shared."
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
            <span>{isThreadIsolated ? "Isolated" : "Shared"}</span>
          </button>
        )}

        {headed && (
          <span className="lb-state-pill is-headed" title="Native Chromium window is open">
            Native
          </span>
        )}

        {isHumanInControl ? (
          <span className="lb-state-pill is-human" title="You are currently driving this tab">
            <span className="lb-dot warn" />
            <span>In Control</span>
          </span>
        ) : isAgentActivelyDriving ? (
          <>
            <span
              className="lb-state-pill is-driving"
              title={`${
                drivingOtherThreadTitle ? `${drivingOtherThreadTitle} · ` : ""
              }${activeDriverName} is actively driving · ${hudLabel}`}
            >
              <span className="lb-dot pulsing" />
              <span>{drivingOtherThreadTitle ? "Other Thread" : "Agent Driving"}</span>
            </span>
            <button
              type="button"
              className="lb-take-btn"
              disabled={controlBusy}
              onClick={onTakeControl}
            >
              Take Control
            </button>
          </>
        ) : (
          <>
            <span
              className="lb-state-pill is-live"
              title={`${isThreadIsolated ? "Isolated session" : "Shared Chromium"} · ${viewportDims.width}×${viewportDims.height}`}
            >
              <span className={`lb-dot ${wsState === "live" ? "live" : ""}`} />
              <span>{wsState === "live" ? "Live" : wsState === "connecting" ? "Sync" : "Idle"}</span>
            </span>
            <button
              type="button"
              className="lb-take-btn"
              disabled={controlBusy}
              title="Pause agent browsing on this tab and take control"
              onClick={onTakeControl}
            >
              Take Control
            </button>
          </>
        )}
      </div>
    </div>
  );
};
