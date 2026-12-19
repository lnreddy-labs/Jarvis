import React, { useMemo, useState } from "react";
import type {
  AgentSummary,
  ApprovalRecord,
  ClarificationRecord,
  ProvidersStatusResponse,
  RunRecord,
  SubagentRunRecord,
  ThreadRecord,
  TriggerSpec,
  WorkspaceTab,
} from "../types/jarvis";

interface SidebarProps {
  activeTab: WorkspaceTab;
  pendingApprovalCount: number;
  activeAutomationCount?: number;
  runningAutomationCount?: number;
  runningSubagentCount?: number;
  subagents?: SubagentRunRecord[];
  inspectorOpen: boolean;
  agents: AgentSummary[];
  threads: ThreadRecord[];
  runs: RunRecord[];
  approvals: ApprovalRecord[];
  clarifications?: ClarificationRecord[];
  selectedThreadId: string | null;
  connected: boolean;
  providerName: string;
  providersStatus: ProvidersStatusResponse | null;
  onSelectTab: (tab: WorkspaceTab) => void;
  onSelectThread: (threadId: string) => void;
  onNewSession: () => void;
  onDeleteThread: (threadId: string) => Promise<void> | void;
  onTriggerAgent: (agentId: string, dryRun?: boolean) => void;
  onOpenStudio: () => void;
  onOpenPalette: () => void;
  onToggleSidebar: () => void;
  onToggleInspector: () => void;
}

function formatTriggerCompact(t: TriggerSpec): string {
  switch (t.type) {
    case "cron":
      return `cron ${t.expression}`;
    case "interval":
      return t.every_secs >= 60
        ? `every ${Math.round(t.every_secs / 60)}m`
        : `every ${t.every_secs}s`;
    case "event":
      return `on ${t.topic}`;
    case "manual":
      return "manual";
  }
}

function getFolderBasename(fullPath?: string | null): string | null {
  if (!fullPath) return null;
  const trimmed = fullPath.trim().replace(/[\\/]+$/, "");
  if (!trimmed) return null;
  const parts = trimmed.split(/[\\/]/).filter(Boolean);
  return parts.length > 0 ? parts[parts.length - 1] : trimmed;
}

export const Sidebar: React.FC<SidebarProps> = ({
  activeTab,
  pendingApprovalCount,
  activeAutomationCount = 0,
  runningAutomationCount = 0,
  runningSubagentCount = 0,
  subagents = [],
  inspectorOpen,
  agents,
  threads,
  runs,
  approvals,
  clarifications = [],
  selectedThreadId,
  connected,
  providerName,
  providersStatus,
  onSelectTab,
  onSelectThread,
  onNewSession,
  onDeleteThread,
  onTriggerAgent,
  onOpenStudio,
  onOpenPalette,
  onToggleSidebar,
  onToggleInspector,
}) => {
  const [filter, setFilter] = useState("");
  const [deletingThreadId, setDeletingThreadId] = useState<string | null>(null);

  const agentNameById = useMemo(() => {
    const map = new Map<string, string>();
    for (const a of agents) {
      map.set(a.id, a.name);
    }
    return map;
  }, [agents]);

  const { attentionThreads, recentThreads, filteredAgents } = useMemo(() => {
    const q = filter.trim().toLowerCase();

    const sortedThreads = [...threads]
      .filter((t) => {
        if (!q) return true;
        return (
          t.title.toLowerCase().includes(q) ||
          t.agent_id.toLowerCase().includes(q) ||
          (t.working_directory ?? "").toLowerCase().includes(q)
        );
      })
      .sort((a, b) => b.updated_at.localeCompare(a.updated_at));

    const attention: ThreadRecord[] = [];
    const regular: ThreadRecord[] = [];

    for (const thread of sortedThreads) {
      const pendingApp = approvals.filter(
        (a) =>
          a.status === "pending" &&
          (a.thread_id === thread.id || a.parent_thread_id === thread.id)
      ).length;
      const pendingClar = clarifications.filter(
        (c) =>
          c.status === "pending" &&
          (c.thread_id === thread.id || c.parent_thread_id === thread.id)
      ).length;
      const latestRun = runs.find((r) => r.thread_id === thread.id);

      if (
        pendingApp > 0 ||
        pendingClar > 0 ||
        latestRun?.status === "waiting_approval" ||
        latestRun?.status === "waiting_input" ||
        latestRun?.status === "waiting_auth"
      ) {
        attention.push(thread);
      } else {
        regular.push(thread);
      }
    }

    const specialists = agents.filter((a) => {
      if (a.id === "jarvis") return false;
      if (!q) return true;
      return (
        a.name.toLowerCase().includes(q) ||
        a.id.toLowerCase().includes(q) ||
        a.description.toLowerCase().includes(q)
      );
    });

    return {
      attentionThreads: attention,
      recentThreads: regular,
      filteredAgents: specialists,
    };
  }, [agents, threads, approvals, clarifications, runs, filter]);

  const activeProviderLabel = providersStatus
    ? providersStatus.active_model
      ? `${providersStatus.active_label || providersStatus.active_provider} · ${providersStatus.active_model}`
      : providersStatus.active_label || providersStatus.active_provider
    : providerName;

  const handleDeleteClick = async (e: React.MouseEvent, threadId: string) => {
    e.stopPropagation();
    if (deletingThreadId) return;
    setDeletingThreadId(threadId);
    try {
      await onDeleteThread(threadId);
    } finally {
      setDeletingThreadId(null);
    }
  };

  const renderThreadRow = (thread: ThreadRecord) => {
    const isSelected = activeTab === "chat" && thread.id === selectedThreadId;
    const latestRun = runs.find((r) => r.thread_id === thread.id);
    const pendingAppCount = approvals.filter(
      (a) =>
        a.status === "pending" &&
        (a.thread_id === thread.id || a.parent_thread_id === thread.id)
    ).length;
    const pendingClarCount = clarifications.filter(
      (c) =>
        c.status === "pending" &&
        (c.thread_id === thread.id || c.parent_thread_id === thread.id)
    ).length;
    const attentionCount = pendingAppCount + pendingClarCount;

    const dotClass =
      attentionCount > 0 ||
      latestRun?.status === "waiting_approval" ||
      latestRun?.status === "waiting_input" ||
      latestRun?.status === "waiting_auth"
        ? "state-warn"
        : latestRun?.status === "running"
          ? "state-running"
          : latestRun?.status === "failed"
            ? "state-err"
            : "state-idle";

    const statusTag =
      latestRun?.status === "running"
        ? "running"
        : pendingAppCount > 0 || latestRun?.status === "waiting_approval"
          ? "needs approval"
          : pendingClarCount > 0 || latestRun?.status === "waiting_input"
            ? "waiting input"
            : latestRun?.status === "failed"
              ? "failed"
              : null;

    const folderBadge = getFolderBasename(thread.working_directory);
    const isAllowAll =
      thread.permission_mode === "allow-all" || thread.permission_mode === "autopilot";
    const isAssisted = thread.permission_mode === "assisted";
    const agentModeBadge =
      thread.agent_mode === "autopilot"
        ? "Autopilot"
        : thread.agent_mode === "plan"
          ? "Plan"
          : null;
    const mcpCount = thread.enabled_mcp_servers?.length ?? 0;
    const threadRunningSubagents = subagents.filter(
      (s) => s.thread_id === thread.id && s.status.toLowerCase() === "running"
    ).length;
    const showAgentChip = thread.agent_id !== "jarvis";

    return (
      <div
        key={thread.id}
        role="button"
        tabIndex={0}
        className={`session-row ${isSelected ? "active" : ""} ${
          attentionCount > 0 ? "has-attention" : ""
        }`}
        onClick={() => onSelectThread(thread.id)}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            onSelectThread(thread.id);
          }
        }}
        title={
          thread.working_directory
            ? `${thread.title} — ${thread.working_directory}`
            : thread.title
        }
      >
        <span className={`state-dot ${dotClass}`} />
        <div className="session-row-body">
          <span className="session-row-name truncate">{thread.title}</span>
          <div className="session-row-meta">
            {statusTag && (
              <span
                className={`session-row-tag truncate ${
                  latestRun?.status === "running"
                    ? "tag-running"
                    : latestRun?.status === "failed"
                      ? "tag-err"
                      : "tag-warn"
                }`}
              >
                {statusTag}
              </span>
            )}
            {folderBadge && (
              <span
                className="session-meta-chip truncate"
                title={`Working directory: ${thread.working_directory}`}
              >
                <svg
                  width="10"
                  height="10"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="2"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                  aria-hidden="true"
                >
                  <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
                </svg>
                <span className="truncate">{folderBadge}</span>
              </span>
            )}
            {isAllowAll && (
              <span
                className="session-meta-chip chip-autopilot"
                title="Native SDK permissionMode: allow-all"
              >
                Allow All
              </span>
            )}
            {isAssisted && (
              <span
                className="session-meta-chip chip-mcp"
                title="Native SDK permissionMode: assisted"
              >
                Assisted
              </span>
            )}
            {agentModeBadge && (
              <span
                className="session-meta-chip chip-autopilot"
                title={`Native SDK agent mode: ${agentModeBadge}`}
              >
                {agentModeBadge}
              </span>
            )}
            {threadRunningSubagents > 0 && (
              <span
                className="session-meta-chip chip-subagents"
                title={`${threadRunningSubagents} subagent${threadRunningSubagents === 1 ? "" : "s"} currently running`}
              >
                {threadRunningSubagents} subagent{threadRunningSubagents === 1 ? "" : "s"}
              </span>
            )}
            {mcpCount > 0 && (
              <span
                className="session-meta-chip chip-mcp"
                title={`Enabled MCP servers: ${thread.enabled_mcp_servers?.join(", ")}`}
              >
                {mcpCount === 1 ? thread.enabled_mcp_servers?.[0] : `${mcpCount} MCP`}
              </span>
            )}
            {showAgentChip && !statusTag && !folderBadge && (
              <span className="session-row-tag truncate">
                {agentNameById.get(thread.agent_id) ?? thread.agent_id}
              </span>
            )}
          </div>
        </div>

        <div className="session-row-trailing">
          {attentionCount > 0 && (
            <span
              className="session-badge-warn"
              title={`${attentionCount} item${attentionCount === 1 ? "" : "s"} awaiting input`}
            >
              {attentionCount}
            </span>
          )}
          <button
            type="button"
            className="session-delete-btn"
            title="Delete session"
            aria-label={`Delete session ${thread.title}`}
            disabled={deletingThreadId === thread.id}
            onClick={(e) => void handleDeleteClick(e, thread.id)}
          >
            ×
          </button>
        </div>
      </div>
    );
  };

  const renderAgentRow = (agent: AgentSummary) => {
    const agentThread = threads.find((t) => t.agent_id === agent.id);
    const latestRun = runs.find((r) => r.agent_id === agent.id);
    const dotClass =
      latestRun?.status === "running"
        ? "state-running"
        : latestRun?.status === "failed"
          ? "state-err"
          : "state-idle";

    const triggerLabel =
      agent.triggers.length > 0 ? formatTriggerCompact(agent.triggers[0]) : "manual";

    return (
      <div
        key={agent.id}
        role="button"
        tabIndex={0}
        className="session-row session-row-compact"
        onClick={() => {
          if (agentThread) onSelectThread(agentThread.id);
          else onTriggerAgent(agent.id, false);
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            if (agentThread) onSelectThread(agentThread.id);
            else onTriggerAgent(agent.id, false);
          }
        }}
        title={agent.description || agent.name}
      >
        <span className={`state-dot ${dotClass}`} />
        <div className="session-row-body">
          <span className="session-row-name truncate">{agent.name}</span>
          <span className="session-row-tag truncate">{triggerLabel}</span>
        </div>

        <div className="session-row-trailing">
          <button
            type="button"
            className="session-play-btn"
            title={`Run ${agent.name} (Shift+click for dry run)`}
            aria-label={`Run ${agent.name}`}
            onClick={(e) => {
              e.stopPropagation();
              onTriggerAgent(agent.id, e.shiftKey);
            }}
          >
            <svg width="11" height="11" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
              <polygon points="6 4 20 12 6 20 6 4" />
            </svg>
          </button>
        </div>
      </div>
    );
  };

  return (
    <aside className="sidebar" aria-label="Workspace sidebar">
      <div className="sidebar-header">
        <div className="sidebar-brand">
          <span className="jarvis-mark" aria-hidden="true">
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none">
              <path
                d="M12 2.5L20.5 7.4V16.6L12 21.5L3.5 16.6V7.4L12 2.5Z"
                stroke="currentColor"
                strokeWidth="1.8"
                strokeLinejoin="round"
              />
              <circle cx="12" cy="12" r="3" fill="currentColor" />
            </svg>
          </span>
          <span className="sidebar-wordmark">Jarvis</span>
          <span
            className={`dot ${connected ? "online" : "offline"}`}
            title={connected ? "Daemon connected" : "Daemon offline"}
          />
        </div>

        <div className="sidebar-header-actions">
          <button
            type="button"
            className="sidebar-kbd-btn"
            title="Command Palette (Cmd/Ctrl + K)"
            aria-label="Command Palette"
            onClick={onOpenPalette}
          >
            ⌘K
          </button>
          <button
            type="button"
            className="sidebar-icon-btn"
            title="Collapse sidebar (Cmd/Ctrl + B)"
            aria-label="Collapse sidebar"
            onClick={onToggleSidebar}
          >
            <svg
              width="15"
              height="15"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.8"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <rect x="3" y="3" width="18" height="18" rx="2" />
              <line x1="9" y1="3" x2="9" y2="21" />
            </svg>
          </button>
        </div>
      </div>

      <nav className="workspace-nav" aria-label="Workspace sections">
        <button
          type="button"
          className={`nav-pill ${activeTab === "chat" ? "active" : ""}`}
          onClick={() => onSelectTab("chat")}
        >
          <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />
          </svg>
          <span>Sessions</span>
        </button>

        <button
          type="button"
          className={`nav-pill ${activeTab === "automations" ? "active" : ""}`}
          onClick={() => onSelectTab("automations")}
        >
          <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <circle cx="12" cy="12" r="9" />
            <polyline points="12 7 12 12 15.5 14" />
          </svg>
          <span>Automations</span>
          {runningAutomationCount > 0 ? (
            <span className="nav-pill-badge nav-pill-badge-live">{runningAutomationCount}</span>
          ) : activeAutomationCount > 0 ? (
            <span className="nav-pill-badge nav-pill-badge-muted">{activeAutomationCount}</span>
          ) : null}
        </button>

        <button
          type="button"
          className={`nav-pill ${activeTab === "subagents" ? "active" : ""}`}
          onClick={() => onSelectTab("subagents")}
        >
          <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <rect x="2" y="3" width="8" height="7" rx="1.5" />
            <rect x="14" y="3" width="8" height="7" rx="1.5" />
            <rect x="8" y="14" width="8" height="7" rx="1.5" />
            <path d="M6 10v2a2 2 0 0 0 2 2h8a2 2 0 0 0 2-2v-2" />
          </svg>
          <span>Subagents</span>
          {runningSubagentCount > 0 ? (
            <span className="nav-pill-badge nav-pill-badge-live">{runningSubagentCount}</span>
          ) : subagents.length > 0 ? (
            <span className="nav-pill-badge nav-pill-badge-muted">{subagents.length}</span>
          ) : null}
        </button>

        <button
          type="button"
          className={`nav-pill ${activeTab === "approvals" ? "active" : ""}`}
          onClick={() => onSelectTab("approvals")}
        >
          <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" />
            <path d="m9 12 2 2 4-4" />
          </svg>
          <span>Approvals</span>
          {pendingApprovalCount > 0 && (
            <span className="nav-pill-badge">{pendingApprovalCount}</span>
          )}
        </button>

        <button
          type="button"
          className={`nav-pill ${activeTab === "studio" ? "active" : ""}`}
          onClick={() => onSelectTab("studio")}
        >
          <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <polyline points="16 18 22 12 16 6" />
            <polyline points="8 6 2 12 8 18" />
          </svg>
          <span>Studio</span>
        </button>

        <button
          type="button"
          className={`nav-pill ${activeTab === "memory" ? "active" : ""}`}
          onClick={() => onSelectTab("memory")}
        >
          <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <ellipse cx="12" cy="5" rx="9" ry="3" />
            <path d="M3 5v14a9 3 0 0 0 18 0V5" />
            <path d="M3 12a9 3 0 0 0 18 0" />
          </svg>
          <span>Memory</span>
        </button>

        <button
          type="button"
          className={`nav-pill ${activeTab === "integrations" ? "active" : ""}`}
          onClick={() => onSelectTab("integrations")}
        >
          <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <rect x="3" y="3" width="7" height="7" rx="1" />
            <rect x="14" y="3" width="7" height="7" rx="1" />
            <rect x="14" y="14" width="7" height="7" rx="1" />
            <rect x="3" y="14" width="7" height="7" rx="1" />
          </svg>
          <span>MCP</span>
        </button>

        <button
          type="button"
          className={`nav-pill ${activeTab === "traces" ? "active" : ""}`}
          onClick={() => onSelectTab("traces")}
        >
          <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <circle cx="6" cy="6" r="3" />
            <circle cx="18" cy="6" r="3" />
            <circle cx="18" cy="18" r="3" />
            <path d="M9 6h6" />
            <path d="M6 9v3a6 6 0 0 0 6 6h3" />
          </svg>
          <span>Traces</span>
        </button>
      </nav>

      <div className="sidebar-session-cta-wrap">
        <button
          type="button"
          className="sidebar-new-session-btn"
          title="Start a fresh independent task workspace session"
          onClick={onNewSession}
        >
          <svg
            width="13"
            height="13"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="2.2"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
          >
            <line x1="12" y1="5" x2="12" y2="19" />
            <line x1="5" y1="12" x2="19" y2="12" />
          </svg>
          <span>New Session</span>
        </button>
      </div>

      <div className="sidebar-sessions-toolbar">
        <div className="sidebar-search-wrap">
          <svg
            className="sidebar-search-icon"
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
            <circle cx="11" cy="11" r="8" />
            <line x1="21" y1="21" x2="16.65" y2="16.65" />
          </svg>
          <input
            type="text"
            value={filter}
            onChange={(e) => setFilter(e.target.value)}
            placeholder="Filter sessions & agents..."
            aria-label="Filter sessions and agents"
          />
        </div>
      </div>

      <div className="sidebar-scroll">
        {attentionThreads.length > 0 && (
          <div className="session-group">
            <div className="section-label section-label-warn">
              NEEDS ATTENTION · {attentionThreads.length}
            </div>
            <div className="session-list">{attentionThreads.map(renderThreadRow)}</div>
          </div>
        )}

        <div className="session-group">
          <div className="section-label">
            SESSIONS · {recentThreads.length}
          </div>
          <div className="session-list">
            {recentThreads.map(renderThreadRow)}
            {recentThreads.length === 0 && attentionThreads.length === 0 && (
              <div className="empty-hint">
                No sessions yet. Click <strong>+ New Session</strong> to start one.
              </div>
            )}
          </div>
        </div>

        {(filteredAgents.length > 0 || !filter.trim()) && (
          <div className="session-group">
            <div className="section-label-row">
              <span className="section-label" style={{ marginBottom: 0 }}>
                AGENTS · {filteredAgents.length}
              </span>
              <button
                type="button"
                className="section-inline-btn"
                title="Create or edit specialist agents in Studio"
                onClick={onOpenStudio}
              >
                + Studio
              </button>
            </div>
            <div className="session-list">
              {filteredAgents.map(renderAgentRow)}
              {filteredAgents.length === 0 && !filter.trim() && (
                <div className="empty-hint">
                  Use <strong>Studio</strong> to add specialist agents.
                </div>
              )}
            </div>
          </div>
        )}
      </div>

      <div className="sidebar-footer">
        <div
          className="sidebar-provider-status"
          title={connected ? activeProviderLabel : "Daemon offline"}
        >
          <span className={`dot ${connected ? "online" : "offline"}`} />
          <span className="truncate">{connected ? activeProviderLabel : "Daemon offline"}</span>
        </div>
        <button
          type="button"
          className={`sidebar-inspector-btn ${inspectorOpen ? "active" : ""}`}
          title="Toggle Telemetry Inspector (Cmd/Ctrl + \)"
          aria-label="Toggle Telemetry Inspector"
          onClick={onToggleInspector}
        >
          <svg
            width="14"
            height="14"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.8"
            strokeLinecap="round"
            strokeLinejoin="round"
          >
            <rect x="3" y="3" width="18" height="18" rx="2" />
            <line x1="15" y1="3" x2="15" y2="21" />
          </svg>
          <span>⌘\</span>
        </button>
      </div>
    </aside>
  );
};
