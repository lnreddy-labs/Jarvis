import React, { useEffect, useMemo, useRef, useState } from "react";
import type {
  AccountQuotaResponse,
  AgentSummary,
  ApprovalRecord,
  ClarificationRecord,
  GlobalUsageResponse,
  ProvidersStatusResponse,
  RunRecord,
  SubagentRunRecord,
  ThreadRecord,
  WorkspaceTab,
} from "../types/jarvis";
import { formatCompactNumber, getCreditBadgeText } from "../lib/usage";
import "./Attachments.css";

interface SidebarProps {
  activeTab: WorkspaceTab;
  pendingApprovalCount: number;
  activeAutomationCount?: number;
  runningAutomationCount?: number;
  runningSubagentCount?: number;
  activeSwarmCount?: number;
  swarmCount?: number;
  subagents?: SubagentRunRecord[];
  inspectorOpen: boolean;
  agents?: AgentSummary[];
  threads: ThreadRecord[];
  runs: RunRecord[];
  approvals: ApprovalRecord[];
  clarifications?: ClarificationRecord[];
  selectedThreadId: string | null;
  connected: boolean;
  providerName: string;
  providersStatus: ProvidersStatusResponse | null;
  todayUsage?: GlobalUsageResponse | null;
  accountQuota?: AccountQuotaResponse | null;
  onSelectTab: (tab: WorkspaceTab) => void;
  onOpenToday?: () => void;
  onSelectThread: (threadId: string) => void;
  onNewSession: (workingDirectory?: string, agentId?: string) => void;
  onNewChat?: (agentId: string, workingDirectory?: string) => Promise<void> | void;
  onDeleteThread: (threadId: string) => Promise<void> | void;
  onTriggerAgent: (agentId: string, dryRun?: boolean) => void;
  onOpenStudio: () => void;
  onOpenPalette: () => void;
  onOpenSettings: () => void;
  onToggleSidebar: () => void;
  onToggleInspector: () => void;
}

type ThreadFilterKind = "all" | "chats" | "auto";
type ThreadGroupMode = "workspace" | "time";

const PINNED_STORAGE_KEY = "jarvis.sidebar.pinnedThreads.v1";
const GROUP_MODE_STORAGE_KEY = "jarvis.sidebar.groupMode.v1";
const FILTER_KIND_STORAGE_KEY = "jarvis.sidebar.filterKind.v1";

function loadStringArray(key: string): string[] {
  try {
    const raw = window.localStorage.getItem(key);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed.filter((x): x is string => typeof x === "string") : [];
  } catch {
    return [];
  }
}

function getFolderBasename(fullPath?: string | null): string | null {
  if (!fullPath) return null;
  const trimmed = fullPath.trim().replace(/[\\/]+$/, "");
  if (!trimmed) return null;
  const parts = trimmed.split(/[\\/]/).filter(Boolean);
  return parts.length > 0 ? parts[parts.length - 1] : trimmed;
}

function formatCompactTime(iso: string, nowMs: number): string {
  const ts = Date.parse(iso);
  if (Number.isNaN(ts)) return "";
  const diffSec = Math.max(0, Math.floor((nowMs - ts) / 1000));
  if (diffSec < 60) return "now";
  const mins = Math.floor(diffSec / 60);
  if (mins < 60) return `${mins}m`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 24) return `${hrs}h`;
  const days = Math.floor(hrs / 24);
  if (days < 7) return `${days}d`;
  const d = new Date(ts);
  return d.toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

function timeBucketFor(iso: string, now: Date): "Today" | "Yesterday" | "Previous 7 Days" | "Earlier" {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "Earlier";
  const startOfToday = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
  const ts = d.getTime();
  if (ts >= startOfToday) return "Today";
  if (ts >= startOfToday - 86_400_000) return "Yesterday";
  if (ts >= startOfToday - 7 * 86_400_000) return "Previous 7 Days";
  return "Earlier";
}

interface ThreadGroup {
  key: string;
  label: string;
  workingDirectory?: string | null;
  threads: ThreadRecord[];
}

export const Sidebar: React.FC<SidebarProps> = ({
  activeTab,
  pendingApprovalCount,
  activeAutomationCount = 0,
  runningAutomationCount = 0,
  runningSubagentCount = 0,
  activeSwarmCount = 0,
  swarmCount = 0,
  subagents = [],
  agents = [],
  threads,
  runs,
  approvals,
  clarifications = [],
  selectedThreadId,
  todayUsage = null,
  accountQuota = null,
  onSelectTab,
  onOpenToday,
  onSelectThread,
  onNewSession,
  onNewChat,
  onDeleteThread,
  onOpenStudio,
  onOpenPalette,
  onOpenSettings,
  onToggleSidebar,
}) => {
  const [searchOpen, setSearchOpen] = useState(false);
  const [filter, setFilter] = useState("");
  const [filterKind, setFilterKind] = useState<ThreadFilterKind>(() => {
    try {
      const saved = window.localStorage.getItem(FILTER_KIND_STORAGE_KEY);
      if (saved === "chats" || saved === "auto" || saved === "all") return saved;
    } catch {
      // ignore storage errors
    }
    return "all";
  });
  const [groupMode, setGroupMode] = useState<ThreadGroupMode>(() => {
    try {
      const saved = window.localStorage.getItem(GROUP_MODE_STORAGE_KEY);
      if (saved === "time" || saved === "workspace") return saved;
    } catch {
      // ignore storage errors
    }
    return "workspace";
  });
  const [pinnedIds, setPinnedIds] = useState<string[]>(() => loadStringArray(PINNED_STORAGE_KEY));
  const [collapsedGroups, setCollapsedGroups] = useState<Record<string, boolean>>({});
  const [deletingThreadId, setDeletingThreadId] = useState<string | null>(null);
  const [agentPickerOpen, setAgentPickerOpen] = useState(false);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const searchInputRef = useRef<HTMLInputElement>(null);
  const agentPickerRef = useRef<HTMLDivElement>(null);

  const specialistAgents = useMemo(
    () =>
      agents
        .filter((a) => a.enabled && a.id !== "jarvis")
        .sort((a, b) => a.name.localeCompare(b.name)),
    [agents]
  );

  useEffect(() => {
    if (!agentPickerOpen) return;
    const onPointerDown = (e: MouseEvent) => {
      if (
        agentPickerRef.current &&
        !agentPickerRef.current.contains(e.target as Node)
      ) {
        setAgentPickerOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") setAgentPickerOpen(false);
    };
    document.addEventListener("mousedown", onPointerDown);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [agentPickerOpen]);

  const handleStartAgentThread = (agentId: string) => {
    setAgentPickerOpen(false);
    if (onNewChat) {
      void onNewChat(agentId);
    } else {
      onNewSession(undefined, agentId);
    }
  };

  useEffect(() => {
    const id = window.setInterval(() => setNowMs(Date.now()), 30_000);
    return () => window.clearInterval(id);
  }, []);

  useEffect(() => {
    if (searchOpen) {
      window.setTimeout(() => searchInputRef.current?.focus(), 20);
    }
  }, [searchOpen]);

  const updateFilterKind = (next: ThreadFilterKind) => {
    setFilterKind(next);
    try {
      window.localStorage.setItem(FILTER_KIND_STORAGE_KEY, next);
    } catch {
      // ignore
    }
  };

  const toggleGroupMode = () => {
    const next: ThreadGroupMode = groupMode === "workspace" ? "time" : "workspace";
    setGroupMode(next);
    try {
      window.localStorage.setItem(GROUP_MODE_STORAGE_KEY, next);
    } catch {
      // ignore
    }
  };

  const togglePin = (e: React.MouseEvent, threadId: string) => {
    e.stopPropagation();
    setPinnedIds((prev) => {
      const next = prev.includes(threadId)
        ? prev.filter((id) => id !== threadId)
        : [threadId, ...prev];
      try {
        window.localStorage.setItem(PINNED_STORAGE_KEY, JSON.stringify(next));
      } catch {
        // ignore
      }
      return next;
    });
  };

  const toggleCollapseGroup = (key: string) => {
    setCollapsedGroups((prev) => ({ ...prev, [key]: !prev[key] }));
  };

  const agentNameById = useMemo(() => {
    const map = new Map<string, string>();
    for (const a of agents) map.set(a.id, a.name);
    return map;
  }, [agents]);

  const pinnedSet = useMemo(() => new Set(pinnedIds), [pinnedIds]);

  const { attentionThreads, pinnedThreads, groupedThreads, totalFilteredCount } = useMemo(() => {
    const q = filter.trim().toLowerCase();
    const now = new Date(nowMs);

    const sorted = [...threads]
      .filter((t) => {
        const isAuto = t.agent_id !== "jarvis";
        if (filterKind === "chats" && isAuto) return false;
        if (filterKind === "auto" && !isAuto) return false;
        if (!q) return true;
        return (
          t.title.toLowerCase().includes(q) ||
          t.agent_id.toLowerCase().includes(q) ||
          (agentNameById.get(t.agent_id) ?? "").toLowerCase().includes(q) ||
          (t.working_directory ?? "").toLowerCase().includes(q)
        );
      })
      .sort((a, b) => b.updated_at.localeCompare(a.updated_at));

    const attention: ThreadRecord[] = [];
    const pinned: ThreadRecord[] = [];
    const regular: ThreadRecord[] = [];

    for (const thread of sorted) {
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

      const needsAttention =
        pendingApp > 0 ||
        pendingClar > 0 ||
        latestRun?.status === "waiting_approval" ||
        latestRun?.status === "waiting_input" ||
        latestRun?.status === "waiting_auth";

      if (needsAttention) {
        attention.push(thread);
      } else if (pinnedSet.has(thread.id)) {
        pinned.push(thread);
      } else {
        regular.push(thread);
      }
    }

    const groups: ThreadGroup[] = [];
    if (groupMode === "workspace") {
      const byDir = new Map<string, ThreadGroup>();
      for (const thread of regular) {
        const normalizedDir = thread.working_directory?.trim().replace(/[\\/]+$/, "") || "";
        const key = normalizedDir ? `ws:${normalizedDir.toLowerCase()}` : "ws:__general__";
        let group = byDir.get(key);
        if (!group) {
          group = {
            key,
            label: getFolderBasename(normalizedDir) || "General",
            workingDirectory: normalizedDir || null,
            threads: [],
          };
          byDir.set(key, group);
          groups.push(group);
        }
        group.threads.push(thread);
      }
    } else {
      const order: Array<"Today" | "Yesterday" | "Previous 7 Days" | "Earlier"> = [
        "Today",
        "Yesterday",
        "Previous 7 Days",
        "Earlier",
      ];
      const buckets = new Map<string, ThreadRecord[]>();
      for (const label of order) buckets.set(label, []);
      for (const thread of regular) {
        const bucket = timeBucketFor(thread.updated_at, now);
        buckets.get(bucket)?.push(thread);
      }
      for (const label of order) {
        const list = buckets.get(label) ?? [];
        if (list.length > 0) {
          groups.push({ key: `time:${label}`, label, threads: list });
        }
      }
    }

    return {
      attentionThreads: attention,
      pinnedThreads: pinned,
      groupedThreads: groups,
      totalFilteredCount: sorted.length,
    };
  }, [
    threads,
    filter,
    filterKind,
    groupMode,
    approvals,
    clarifications,
    runs,
    pinnedSet,
    agentNameById,
    nowMs,
  ]);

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

  const renderThreadRow = (thread: ThreadRecord, hideWorkspaceLabel: boolean) => {
    const isSelected = activeTab === "chat" && thread.id === selectedThreadId;
    const isPinned = pinnedSet.has(thread.id);
    const isAutomationThread = thread.agent_id !== "jarvis";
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
    const threadRunningSubagents = subagents.filter(
      (s) => s.thread_id === thread.id && s.status.toLowerCase() === "running"
    ).length;

    const isRunning = latestRun?.status === "running";
    const isAttention =
      attentionCount > 0 ||
      latestRun?.status === "waiting_approval" ||
      latestRun?.status === "waiting_input" ||
      latestRun?.status === "waiting_auth";
    const isFailed = latestRun?.status === "failed";

    // Build ONE calm, concise secondary line (only when useful)
    let subtitleText: string | null = null;
    let subtitleTone: "default" | "running" | "warn" | "err" = "default";

    if (isAttention) {
      subtitleTone = "warn";
      subtitleText =
        pendingAppCount > 0 || latestRun?.status === "waiting_approval"
          ? "Needs approval"
          : pendingClarCount > 0 || latestRun?.status === "waiting_input"
            ? "Waiting for input"
            : "Needs sign-in";
    } else if (isRunning) {
      subtitleTone = "running";
      subtitleText =
        threadRunningSubagents > 0
          ? `Running · ${threadRunningSubagents} subagent${threadRunningSubagents === 1 ? "" : "s"}`
          : "Running…";
    } else if (isFailed) {
      subtitleTone = "err";
      subtitleText = "Last run failed";
    } else {
      const parts: string[] = [];
      if (isAutomationThread) {
        parts.push(agentNameById.get(thread.agent_id) ?? thread.agent_id);
      }
      if (!hideWorkspaceLabel) {
        const folder = getFolderBasename(thread.working_directory);
        if (folder) parts.push(folder);
      }
      if (thread.agent_mode === "plan") {
        parts.push("Plan");
      }
      if (parts.length > 0) {
        subtitleText = parts.join(" · ");
      }
    }

    const timeLabel = formatCompactTime(thread.updated_at, nowMs);

    return (
      <div
        key={thread.id}
        role="button"
        tabIndex={0}
        className={`sb-thread-row ${isSelected ? "active" : ""} ${isAttention ? "is-attention" : ""}`}
        onClick={() => onSelectThread(thread.id)}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            onSelectThread(thread.id);
          }
        }}
        title={
          thread.working_directory
            ? `${thread.title}\n${thread.working_directory}`
            : thread.title
        }
      >
        <span className="sb-thread-glyph" aria-hidden="true">
          {isRunning ? (
            <span className="state-dot state-running" />
          ) : isAttention ? (
            <span className="state-dot state-warn" />
          ) : isFailed ? (
            <span className="state-dot state-err" />
          ) : isAutomationThread ? (
            <svg
              width="12"
              height="12"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              strokeLinecap="round"
              strokeLinejoin="round"
              className="sb-auto-glyph"
            >
              <circle cx="12" cy="12" r="9" />
              <polyline points="12 7 12 12 15 14" />
            </svg>
          ) : (
            <span className="state-dot state-idle" />
          )}
        </span>

        <div className="sb-thread-content">
          <div className="sb-thread-title truncate">{thread.title}</div>
          {subtitleText && (
            <div className={`sb-thread-sub truncate tone-${subtitleTone}`}>{subtitleText}</div>
          )}
        </div>

        <div className="sb-thread-right">
          {attentionCount > 0 ? (
            <span
              className="sb-badge-warn"
              title={`${attentionCount} item${attentionCount === 1 ? "" : "s"} awaiting action`}
            >
              {attentionCount}
            </span>
          ) : (
            <span className="sb-thread-time">{timeLabel}</span>
          )}

          <div className="sb-thread-hover-actions">
            <button
              type="button"
              className={`sb-row-action-btn ${isPinned ? "is-pinned" : ""}`}
              title={isPinned ? "Unpin thread" : "Pin thread"}
              aria-label={isPinned ? `Unpin ${thread.title}` : `Pin ${thread.title}`}
              onClick={(e) => togglePin(e, thread.id)}
            >
              <svg
                width="12"
                height="12"
                viewBox="0 0 24 24"
                fill={isPinned ? "currentColor" : "none"}
                stroke="currentColor"
                strokeWidth="2"
                strokeLinecap="round"
                strokeLinejoin="round"
              >
                <polygon points="12 2 15.09 8.26 22 9.27 17 14.14 18.18 21.02 12 17.77 5.82 21.02 7 14.14 2 9.27 8.91 8.26 12 2" />
              </svg>
            </button>
            <button
              type="button"
              className="sb-row-action-btn sb-row-delete-btn"
              title="Delete thread"
              aria-label={`Delete ${thread.title}`}
              disabled={deletingThreadId === thread.id}
              onClick={(e) => void handleDeleteClick(e, thread.id)}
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
              >
                <line x1="18" y1="6" x2="6" y2="18" />
                <line x1="6" y1="6" x2="18" y2="18" />
              </svg>
            </button>
          </div>
        </div>
      </div>
    );
  };

  return (
    <aside className="sidebar" aria-label="Workspace sidebar">
      {/* Top Brand & Utility Bar */}
      <div className="sidebar-header">
        <div className="sidebar-brand">
          <span className="jarvis-mark" aria-hidden="true" style={{ background: "transparent", padding: 0, border: "none", overflow: "hidden" }}>
            <img
              src="/jarvis-icon.png"
              alt="Jarvis"
              width={22}
              height={22}
              style={{ width: 22, height: 22, display: "block", borderRadius: 5, objectFit: "cover" }}
            />
          </span>
          <span className="sidebar-wordmark">Jarvis</span>
        </div>

        <div className="sidebar-header-actions">
          <button
            type="button"
            className={`sidebar-icon-btn ${searchOpen || filter ? "active" : ""}`}
            title="Filter threads"
            aria-label="Filter threads"
            onClick={() => {
              if (searchOpen && !filter) {
                setSearchOpen(false);
              } else {
                setSearchOpen(true);
              }
            }}
          >
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <circle cx="11" cy="11" r="8" />
              <line x1="21" y1="21" x2="16.65" y2="16.65" />
            </svg>
          </button>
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
            title="Settings (Cmd/Ctrl + ,)"
            aria-label="Open Settings"
            onClick={onOpenSettings}
          >
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
              <circle cx="12" cy="12" r="3" />
              <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" />
            </svg>
          </button>
          <button
            type="button"
            className="sidebar-icon-btn"
            title="Collapse sidebar (Cmd/Ctrl + B)"
            aria-label="Collapse sidebar"
            onClick={onToggleSidebar}
          >
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
              <rect x="3" y="3" width="18" height="18" rx="2" />
              <line x1="9" y1="3" x2="9" y2="21" />
            </svg>
          </button>
        </div>
      </div>

      {/* Primary Action + Core Workflow Nav (Clean Single-Column Hierarchy) */}
      <nav className="sb-primary-nav" aria-label="Primary navigation">
        <div className="sb-new-thread-wrap" ref={agentPickerRef}>
          <div className={`sb-new-thread-split ${specialistAgents.length > 0 ? "has-picker" : ""}`}>
            <button
              type="button"
              className="sb-new-thread-btn"
              title="Start a fresh Jarvis thread"
              onClick={() => {
                setAgentPickerOpen(false);
                onNewSession();
              }}
            >
              <span className="sb-new-thread-icon" aria-hidden="true">
                <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" strokeLinejoin="round">
                  <path d="M12 5v14" />
                  <path d="M5 12h14" />
                </svg>
              </span>
              <span>New thread</span>
            </button>

            {specialistAgents.length > 0 && (
              <button
                type="button"
                className={`sb-new-thread-caret-btn ${agentPickerOpen ? "open" : ""}`}
                title="Start a direct chat with a specialist agent"
                aria-label="Choose agent for new thread"
                aria-haspopup="menu"
                aria-expanded={agentPickerOpen}
                onClick={() => setAgentPickerOpen((prev) => !prev)}
              >
                <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                  <polyline points="6 9 12 15 18 9" />
                </svg>
              </button>
            )}
          </div>

          {agentPickerOpen && specialistAgents.length > 0 && (
            <div
              className="sb-agent-picker-menu"
              role="menu"
              aria-label="Start direct chat with specialist agent"
            >
              <div className="sb-agent-picker-head">
                <span>Chat directly with an agent</span>
                <span className="sb-agent-picker-count">{specialistAgents.length}</span>
              </div>

              <div className="sb-agent-picker-list">
                {specialistAgents.map((agent) => {
                  const showSeparateName =
                    Boolean(agent.name) &&
                    agent.name.trim().toLowerCase() !== agent.id.trim().toLowerCase();
                  return (
                    <button
                      key={agent.id}
                      type="button"
                      role="menuitem"
                      className="sb-agent-picker-item"
                      onClick={() => handleStartAgentThread(agent.id)}
                    >
                      <span className="sb-agent-picker-icon" aria-hidden="true">
                        <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                          <path d="M12 2.5L20.5 7.4V16.6L12 21.5L3.5 16.6V7.4L12 2.5Z" />
                          <circle cx="12" cy="12" r="2.6" fill="currentColor" stroke="none" />
                        </svg>
                      </span>
                      <span className="sb-agent-picker-body">
                        <span className="sb-agent-picker-top">
                          <span className="sb-agent-picker-handle">@{agent.id}</span>
                          {showSeparateName && (
                            <span className="sb-agent-picker-name truncate">{agent.name}</span>
                          )}
                        </span>
                        {agent.description && (
                          <span className="sb-agent-picker-desc truncate">
                            {agent.description}
                          </span>
                        )}
                      </span>
                    </button>
                  );
                })}
              </div>

              <div className="sb-agent-picker-foot">
                <button
                  type="button"
                  className="sb-agent-picker-studio-btn"
                  onClick={() => {
                    setAgentPickerOpen(false);
                    onOpenStudio();
                  }}
                >
                  <span>Manage agents in Studio</span>
                  <span aria-hidden="true">→</span>
                </button>
              </div>
            </div>
          )}
        </div>

        <button
          type="button"
          className={`sb-nav-row ${activeTab === "today" ? "active" : ""}`}
          onClick={() => (onOpenToday ? onOpenToday() : onSelectTab("today"))}
          title="Today — your daily command center"
        >
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <circle cx="12" cy="12" r="4" />
            <path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M4.93 19.07l1.41-1.41M17.66 6.34l1.41-1.41" />
          </svg>
          <span>Today</span>
        </button>

        <button
          type="button"
          className={`sb-nav-row ${activeTab === "automations" ? "active" : ""}`}
          onClick={() => onSelectTab("automations")}
        >
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <circle cx="12" cy="12" r="9" />
            <polyline points="12 7 12 12 15.5 14" />
          </svg>
          <span>Automations</span>
          {runningAutomationCount > 0 ? (
            <span className="sb-nav-pill sb-nav-pill-live">{runningAutomationCount}</span>
          ) : activeAutomationCount > 0 ? (
            <span className="sb-nav-pill">{activeAutomationCount}</span>
          ) : null}
        </button>

        <button
          type="button"
          className={`sb-nav-row ${activeTab === "approvals" ? "active" : ""}`}
          onClick={() => onSelectTab("approvals")}
        >
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" />
            <path d="m9 12 2 2 4-4" />
          </svg>
          <span>Approvals</span>
          {pendingApprovalCount > 0 && (
            <span className="sb-nav-pill sb-nav-pill-warn">{pendingApprovalCount}</span>
          )}
        </button>

        <button
          type="button"
          className={`sb-nav-row ${activeTab === "subagents" ? "active" : ""}`}
          title="Swarm Board & In-Turn Subagents"
          onClick={() => onSelectTab("subagents")}
        >
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <rect x="2" y="3" width="8" height="7" rx="1.5" />
            <rect x="14" y="3" width="8" height="7" rx="1.5" />
            <rect x="8" y="14" width="8" height="7" rx="1.5" />
            <path d="M6 10v2a2 2 0 0 0 2 2h8a2 2 0 0 0 2-2v-2" />
          </svg>
          <span>Swarm</span>
          {activeSwarmCount + runningSubagentCount > 0 ? (
            <span className="sb-nav-pill sb-nav-pill-live">
              {activeSwarmCount + runningSubagentCount}
            </span>
          ) : swarmCount + subagents.length > 0 ? (
            <span className="sb-nav-pill">{swarmCount + subagents.length}</span>
          ) : null}
        </button>
      </nav>

      {/* Threads Header: Filter Segmented Control + Group Mode Toggle */}
      <div className="sb-threads-bar">
        <div className="sb-filter-seg" role="tablist" aria-label="Filter thread type">
          {(
            [
              ["all", "All"],
              ["chats", "Chats"],
              ["auto", "Auto"],
            ] as Array<[ThreadFilterKind, string]>
          ).map(([kind, label]) => (
            <button
              key={kind}
              type="button"
              role="tab"
              aria-selected={filterKind === kind}
              className={`sb-seg-btn ${filterKind === kind ? "active" : ""}`}
              onClick={() => updateFilterKind(kind)}
            >
              {label}
            </button>
          ))}
        </div>

        <button
          type="button"
          className="sb-group-toggle-btn"
          title={
            groupMode === "workspace"
              ? "Grouped by workspace folder — click to group by time"
              : "Grouped by time — click to group by workspace folder"
          }
          aria-label="Toggle thread grouping mode"
          onClick={toggleGroupMode}
        >
          {groupMode === "workspace" ? (
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
            </svg>
          ) : (
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <circle cx="12" cy="12" r="9" />
              <polyline points="12 7 12 12 15 15" />
            </svg>
          )}
          <span>{groupMode === "workspace" ? "Folder" : "Time"}</span>
        </button>
      </div>

      {/* Expandable Inline Search */}
      {(searchOpen || filter.length > 0) && (
        <div className="sb-search-bar">
          <svg
            className="sb-search-icon"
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
            <circle cx="11" cy="11" r="8" />
            <line x1="21" y1="21" x2="16.65" y2="16.65" />
          </svg>
          <input
            ref={searchInputRef}
            type="text"
            value={filter}
            onChange={(e) => setFilter(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape") {
                setFilter("");
                setSearchOpen(false);
              }
            }}
            placeholder="Filter threads or folders..."
            aria-label="Filter threads or folders"
          />
          <button
            type="button"
            className="sb-search-clear"
            aria-label="Close search"
            onClick={() => {
              setFilter("");
              setSearchOpen(false);
            }}
          >
            ×
          </button>
        </div>
      )}

      {/* Scrollable Threads List */}
      <div className="sidebar-scroll sb-threads-scroll">
        {attentionThreads.length > 0 && (
          <div className="sb-group">
            <div className="sb-group-head sb-group-head-warn">
              <span className="sb-group-label">Needs attention</span>
              <span className="sb-group-count">{attentionThreads.length}</span>
            </div>
            <div className="sb-group-list">
              {attentionThreads.map((t) => renderThreadRow(t, false))}
            </div>
          </div>
        )}

        {pinnedThreads.length > 0 && (
          <div className="sb-group">
            <button
              type="button"
              className="sb-group-head sb-group-toggle"
              onClick={() => toggleCollapseGroup("__pinned__")}
              aria-expanded={!collapsedGroups["__pinned__"]}
            >
              <span className={`sb-chevron ${collapsedGroups["__pinned__"] ? "collapsed" : ""}`}>
                ▾
              </span>
              <span className="sb-group-label">Pinned</span>
              <span className="sb-group-count">{pinnedThreads.length}</span>
            </button>
            {!collapsedGroups["__pinned__"] && (
              <div className="sb-group-list">
                {pinnedThreads.map((t) => renderThreadRow(t, false))}
              </div>
            )}
          </div>
        )}

        {groupedThreads.map((group) => {
          const isCollapsed = Boolean(collapsedGroups[group.key]);
          const isWorkspaceGroup = groupMode === "workspace";
          return (
            <div key={group.key} className="sb-group">
              <div className="sb-group-head-wrap">
                <button
                  type="button"
                  className="sb-group-head sb-group-toggle"
                  onClick={() => toggleCollapseGroup(group.key)}
                  aria-expanded={!isCollapsed}
                  title={group.workingDirectory ?? group.label}
                >
                  <span className={`sb-chevron ${isCollapsed ? "collapsed" : ""}`}>▾</span>
                  {isWorkspaceGroup && (
                    <svg
                      className="sb-folder-icon"
                      width="12"
                      height="12"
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
                  )}
                  <span className="sb-group-label truncate">{group.label}</span>
                  <span className="sb-group-count">{group.threads.length}</span>
                </button>

                {isWorkspaceGroup && group.workingDirectory && (
                  <button
                    type="button"
                    className="sb-group-add-btn"
                    title={`New thread in ${group.label}`}
                    aria-label={`New thread in ${group.label}`}
                    onClick={() => onNewSession(group.workingDirectory ?? undefined)}
                  >
                    +
                  </button>
                )}
              </div>

              {!isCollapsed && (
                <div className="sb-group-list">
                  {group.threads.map((t) => renderThreadRow(t, isWorkspaceGroup))}
                </div>
              )}
            </div>
          );
        })}

        {totalFilteredCount === 0 && (
          <div className="sb-empty">
            {filter.trim() ? (
              <span>No threads match &ldquo;{filter.trim()}&rdquo;</span>
            ) : filterKind === "auto" ? (
              <span>No automation runs yet. Trigger one from Automations.</span>
            ) : (
              <span>No threads yet. Click New thread to start.</span>
            )}
          </div>
        )}
      </div>

      {/* Compact Usage & Copilot Quota Strip (1-click to open Usage & Quota view) */}
      {(() => {
        const primaryQuota =
          accountQuota?.available && accountQuota.snapshots.length > 0
            ? accountQuota.snapshots.find((s) => s.key === "premium_interactions") ??
              accountQuota.snapshots[0]
            : null;
        const todaySummary = todayUsage?.summary ?? null;
        const todayTokens = todaySummary?.total_tokens ?? 0;
        const todayCredit = getCreditBadgeText(todaySummary);
        const quotaPct = primaryQuota
          ? primaryQuota.is_unlimited
            ? 100
            : Math.max(0, Math.min(100, Math.round(primaryQuota.remaining_percentage)))
          : null;
        const quotaToneClass =
          primaryQuota && !primaryQuota.is_unlimited
            ? primaryQuota.remaining_percentage <= 10
              ? "tone-danger"
              : primaryQuota.remaining_percentage <= 25
                ? "tone-warn"
                : "tone-normal"
            : "tone-normal";

        return (
          <button
            type="button"
            className={`sb-usage-strip ${activeTab === "usage" ? "active" : ""}`}
            title={
              primaryQuota
                ? `Copilot ${primaryQuota.label}: ${
                    primaryQuota.is_unlimited
                      ? "Unlimited"
                      : `${quotaPct}% remaining (${Math.round(primaryQuota.used_requests)}/${Math.round(primaryQuota.entitlement_requests)} used)`
                  } · Click for full Usage & Quota`
                : `Today's usage: ${todayTokens.toLocaleString()} tokens · Click for full Usage & Quota`
            }
            onClick={() => onSelectTab("usage")}
          >
            <div className="sb-usage-strip-top">
              <span className="sb-usage-strip-title">
                {primaryQuota ? "Copilot Quota" : "Usage · Today"}
              </span>
              <span className={`sb-usage-strip-val ${primaryQuota ? quotaToneClass : ""}`}>
                {primaryQuota
                  ? primaryQuota.is_unlimited
                    ? "Unlimited"
                    : `${quotaPct}% left`
                  : `${formatCompactNumber(todayTokens)} tok`}
              </span>
            </div>

            {primaryQuota ? (
              <>
                <div className="sb-usage-bar-track" aria-hidden="true">
                  <div
                    className={`sb-usage-bar-fill ${quotaToneClass}`}
                    style={{ width: `${Math.max(3, quotaPct ?? 0)}%` }}
                  />
                </div>
                <div className="sb-usage-strip-sub">
                  <span>Today: {formatCompactNumber(todayTokens)} tok</span>
                  {todayCredit && <span className="mc-usage-credit-pill">{todayCredit}</span>}
                </div>
              </>
            ) : (
              <div className="sb-usage-strip-sub">
                <span>
                  {todaySummary && todaySummary.calls > 0
                    ? `${todaySummary.calls} ${todaySummary.calls === 1 ? "call" : "calls"}`
                    : "No calls yet"}
                </span>
                <span className="sb-usage-mode-pill">
                  {todayCredit ??
                    (accountQuota?.mode === "byok" || todaySummary?.has_byok
                      ? "BYOK"
                      : "Details →")}
                </span>
              </div>
            )}
          </button>
        );
      })()}

      {/* Bottom Secondary Tools Dock (1-click access without top clutter) */}
      <div className="sb-tools-dock" role="navigation" aria-label="Workspace tools">
        <button
          type="button"
          className={`sb-dock-btn ${activeTab === "studio" ? "active" : ""}`}
          title="AGENT.md Studio"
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
          className={`sb-dock-btn ${activeTab === "memory" ? "active" : ""}`}
          title="Personal Knowledge Base (LLM Wiki)"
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
          className={`sb-dock-btn ${activeTab === "integrations" ? "active" : ""}`}
          title="MCP Servers"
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
          className={`sb-dock-btn ${activeTab === "traces" ? "active" : ""}`}
          title="Workflow Traces"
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
      </div>
    </aside>
  );
};
