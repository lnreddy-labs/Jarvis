import React from "react";

import type { WorkspaceTab } from "../types/jarvis";
export type { WorkspaceTab };

interface ActivityRailProps {
  activeTab: WorkspaceTab;
  pendingApprovalCount: number;
  inspectorOpen: boolean;
  sidebarOpen: boolean;
  isMobile: boolean;
  onSelectTab: (tab: WorkspaceTab) => void;
  onOpenPalette: () => void;
  onToggleInspector: () => void;
  onToggleSidebar: () => void;
}

export const ActivityRail: React.FC<ActivityRailProps> = ({
  activeTab,
  pendingApprovalCount,
  inspectorOpen,
  sidebarOpen,
  isMobile,
  onSelectTab,
  onOpenPalette,
  onToggleInspector,
  onToggleSidebar,
}) => {
  return (
    <nav className="activity-rail" aria-label="Primary navigation">
      <div className="rail-group">
        <button
          type="button"
          className={`rail-btn ${activeTab === "chat" ? "active" : ""}`}
          title="Agent Sessions (Threads)"
          aria-label="Agent Sessions"
          onClick={() => {
            if (isMobile) {
              if (activeTab === "chat") {
                onToggleSidebar();
              } else {
                onSelectTab("chat");
              }
            } else if (activeTab === "chat") {
              onToggleSidebar();
            } else {
              onSelectTab("chat");
              if (!sidebarOpen) onToggleSidebar();
            }
          }}
        >
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />
          </svg>
          <span className="rail-mobile-label">Sessions</span>
        </button>

        <button
          type="button"
          className={`rail-btn ${activeTab === "automations" ? "active" : ""}`}
          title="Automations & Schedules"
          aria-label="Automations"
          onClick={() => onSelectTab("automations")}
        >
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <circle cx="12" cy="12" r="9" />
            <polyline points="12 7 12 12 15.5 14" />
          </svg>
          <span className="rail-mobile-label">Auto</span>
        </button>

        <button
          type="button"
          className={`rail-btn ${activeTab === "approvals" ? "active" : ""}`}
          title={`Approval Queue (${pendingApprovalCount} pending)`}
          aria-label="Approval Queue"
          onClick={() => onSelectTab("approvals")}
        >
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" />
            <path d="m9 12 2 2 4-4" />
          </svg>
          {pendingApprovalCount > 0 && (
            <span className="rail-count" aria-label={`${pendingApprovalCount} pending`}>
              {pendingApprovalCount}
            </span>
          )}
          <span className="rail-mobile-label">Approvals</span>
        </button>

        <button
          type="button"
          className={`rail-btn ${activeTab === "traces" ? "active" : ""}`}
          title="Workflow Trace DAG"
          aria-label="Workflow Trace"
          onClick={() => onSelectTab("traces")}
        >
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <circle cx="6" cy="6" r="3" />
            <circle cx="18" cy="6" r="3" />
            <circle cx="18" cy="18" r="3" />
            <path d="M9 6h6" />
            <path d="M6 9v3a6 6 0 0 0 6 6h3" />
          </svg>
          <span className="rail-mobile-label">Trace</span>
        </button>

        <button
          type="button"
          className={`rail-btn ${activeTab === "studio" ? "active" : ""}`}
          title="AGENT.md Studio & Hot Reload"
          aria-label="Agent Studio"
          onClick={() => onSelectTab("studio")}
        >
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <polyline points="16 18 22 12 16 6" />
            <polyline points="8 6 2 12 8 18" />
          </svg>
          <span className="rail-mobile-label">Studio</span>
        </button>

        <button
          type="button"
          className={`rail-btn ${activeTab === "memory" ? "active" : ""}`}
          title="Personal Knowledge Base (LLM Wiki)"
          aria-label="Personal Knowledge Base"
          onClick={() => onSelectTab("memory")}
        >
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <ellipse cx="12" cy="5" rx="9" ry="3" />
            <path d="M3 5v14a9 3 0 0 0 18 0V5" />
            <path d="M3 12a9 3 0 0 0 18 0" />
          </svg>
          <span className="rail-mobile-label">Memory</span>
        </button>

        <button
          type="button"
          className={`rail-btn ${activeTab === "integrations" ? "active" : ""}`}
          title="MCP Integrations & Run Evaluators"
          aria-label="Integrations and Evaluators"
          onClick={() => onSelectTab("integrations")}
        >
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <rect x="3" y="3" width="7" height="7" rx="1" />
            <rect x="14" y="3" width="7" height="7" rx="1" />
            <rect x="14" y="14" width="7" height="7" rx="1" />
            <rect x="3" y="14" width="7" height="7" rx="1" />
          </svg>
          <span className="rail-mobile-label">MCP</span>
        </button>
      </div>

      <div className="rail-group rail-group-desktop-only">
        <button
          type="button"
          className="rail-btn"
          title="Command Palette (Cmd/Ctrl + K)"
          aria-label="Command Palette"
          onClick={onOpenPalette}
        >
          <svg width="19" height="19" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <circle cx="11" cy="11" r="8" />
            <line x1="21" y1="21" x2="16.65" y2="16.65" />
          </svg>
        </button>

        <button
          type="button"
          className={`rail-btn ${inspectorOpen ? "active-subtle" : ""}`}
          title="Toggle Right Inspector (Cmd/Ctrl + \)"
          aria-label="Toggle Right Inspector"
          onClick={onToggleInspector}
        >
          <svg width="19" height="19" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <rect x="3" y="3" width="18" height="18" rx="2" />
            <line x1="15" y1="3" x2="15" y2="21" />
          </svg>
        </button>
      </div>
    </nav>
  );
};
