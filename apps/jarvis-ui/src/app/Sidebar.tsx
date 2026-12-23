import React, { useEffect, useMemo, useRef, useState } from "react";
import { formatCompactNumber, getCreditBadgeText } from "../lib/usage";
import { useActivityStore } from "../state/activityStore";
import { chatActions, getVisibleSidebarThreads, useChatStore } from "../state/chatStore";
import { useConnectionStore } from "../state/connectionStore";
import {
  isActiveMissionStatus,
  isAttentionMissionStatus,
  useMissionsStore,
} from "../state/missionsStore";
import { navigationActions, useNavigationStore } from "../state/navigationStore";
import { useWorkforceStore } from "../state/workforceStore";
import type { SurfaceId, ThreadRecord } from "../types/jarvis";
import "../components/Attachments.css";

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
  return new Date(ts).toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

function timeBucketFor(
  iso: string,
  now: Date
): "Today" | "Yesterday" | "Previous 7 Days" | "Earlier" {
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

export const Sidebar: React.FC = () => {
  const { activeSurface, activitySubTab } = useNavigationStore();
  const { threads, selectedThreadId } = useChatStore();
  const { connected, providerName, todayUsage, accountQuota } = useConnectionStore();
  const agents = useWorkforceStore((s) => s.agents);
  const { approvals, clarifications, runs, subagents } = useActivityStore();
  const { missions, swarms, automations } = useMissionsStore();

  const [searchOpen, setSearchOpen] = useState(false);
  const [filter, setFilter] = useState("");
  const [filterKind, setFilterKind] = useState<ThreadFilterKind>(() => {
    try {
      const saved = window.localStorage.getItem(FILTER_KIND_STORAGE_KEY);
      if (saved === "chats" || saved === "auto" || saved === "all") return saved;
    } catch {
      // ignore
    }
    return "all";
  });
  const [groupMode, setGroupMode] = useState<ThreadGroupMode>(() => {
    try {
      const saved = window.localStorage.getItem(GROUP_MODE_STORAGE_KEY);
      if (saved === "time" || saved === "workspace") return saved;
    } catch {
      // ignore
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

  const sidebarThreads = useMemo(
    () => getVisibleSidebarThreads(threads, swarms, missions),
    [threads, swarms, missions]
  );

  const specialistAgents = useMemo(
    () =>
      agents
        .filter((a) => a.enabled && !a.archived && a.id !== "jarvis")
        .sort((a, b) => a.name.localeCompare(b.name)),
    [agents]
  );

  const pendingApprovalsCount = useMemo(
    () => approvals.filter((a) => a.status === "pending").length,
    [approvals]
  );
  const pendingClarificationsCount = useMemo(
    () => clarifications.filter((c) => c.status === "pending").length,
    [clarifications]
  );
  const totalPendingGates = pendingApprovalsCount + pendingClarificationsCount;

  const activeMissionsCount = useMemo(() => {
    if (missions.length > 0) {
      return missions.filter(
        (m) => isActiveMissionStatus(m.status) || isAttentionMissionStatus(m.status)
      ).length;
    }
    const activeSwarms = swarms.filter((s) => s.status.toLowerCase() === "active").length;
    const runningAutos = automations.filter((a) => Boolean(a.active_run_id)).length;
    return activeSwarms + runningAutos;
  }, [missions, swarms, automations]);

  const attentionMissionsCount = useMemo(
    () => missions.filter((m) => isAttentionMissionStatus(m.status)).length,
    [missions]
  );

  useEffect(() => {
    if (!agentPickerOpen) return;
    const onPointerDown = (e: MouseEvent) => {
      if (agentPickerRef.current && !agentPickerRef.current.contains(e.target as Node)) {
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

    const sorted = [...sidebarThreads]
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

      if (needsAttention) attention.push(thread);
      else if (pinnedSet.has(thread.id)) pinned.push(thread);
      else regular.push(thread);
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
        buckets.get(timeBucketFor(thread.updated_at, now))?.push(thread);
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
    sidebarThreads,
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
      await chatActions.deleteThread(threadId);
    } finally {
      setDeletingThreadId(null);
    }
  };

  const openSurface = (surface: SurfaceId) => {
    if (surface === "activity") {
      navigationActions.openSurface("activity", {
        subTab: totalPendingGates > 0 ? "approvals" : activitySubTab,
      });
    } else {
      navigationActions.openSurface(surface);
    }
  };

  const renderThreadRow = (thread: ThreadRecord, hideWorkspaceLabel: boolean) => {
    const isSelected = activeSurface === "chat" && thread.id === selectedThreadId;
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
      if (thread.agent_mode === "plan") parts.push("Plan");
      if (parts.length > 0) subtitleText = parts.join(" · ");
    }

    return (
      <div
        key={thread.id}
        role="button"
        tabIndex={0}
        className={`sb-thread-row ${isSelected ? "active" : ""} ${isAttention ? "is-attention" : ""}`}
        onClick={() => chatActions.selectThread(thread.id, true)}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            chatActions.selectThread(thread.id, true);
          }
        }}
        title={
          thread.working_directory ? `${thread.title}\n${thread.working_directory}` : thread.title
        }
      >
        <span className="sb-thread-glyph" aria-hidden="true">
          {isRunning ? (
            <span className="state-dot state-running" />
          ) : isAttention ? (
            <span className="state-dot state-warn" />
          ) : isFailed ? (
            <span className="state-dot state-err" />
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
            <span className="sb-badge-warn">{attentionCount}</span>
          ) : (
            <span className="sb-thread-time">{formatCompactTime(thread.updated_at, nowMs)}</span>
          )}

          <div className="sb-thread-hover-actions">
            <button
              type="button"
              className={`sb-row-action-btn ${isPinned ? "is-pinned" : ""}`}
              title={isPinned ? "Unpin thread" : "Pin thread"}
              onClick={(e) => togglePin(e, thread.id)}
            >
              ★
            </button>
            <button
              type="button"
              className="sb-row-action-btn sb-row-delete-btn"
              title="Delete thread"
              disabled={deletingThreadId === thread.id}
              onClick={(e) => void handleDeleteClick(e, thread.id)}
            >
              ×
            </button>
          </div>
        </div>
      </div>
    );
  };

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
    <aside className="sidebar" aria-label="Workspace navigation">
      {/* Brand & Quick Utilities */}
      <div className="sidebar-header">
        <div className="sidebar-brand">
          <span
            className="jarvis-mark"
            aria-hidden="true"
            style={{ background: "transparent", padding: 0, border: "none", overflow: "hidden" }}
          >
            <img
              src="/jarvis-icon.png"
              alt="Jarvis"
              width={22}
              height={22}
              style={{
                width: 22,
                height: 22,
                display: "block",
                borderRadius: 5,
                objectFit: "cover",
              }}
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
            onClick={() => (searchOpen && !filter ? setSearchOpen(false) : setSearchOpen(true))}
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
            onClick={() => navigationActions.setPaletteOpen(true)}
          >
            ⌘K
          </button>
          <button
            type="button"
            className="sidebar-icon-btn"
            title="Collapse sidebar (Cmd/Ctrl + B)"
            aria-label="Collapse sidebar"
            onClick={navigationActions.toggleSidebar}
          >
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
              <rect x="3" y="3" width="18" height="18" rx="2" />
              <line x1="9" y1="3" x2="9" y2="21" />
            </svg>
          </button>
        </div>
      </div>

      {/* Primary Action + 5 Operational Surfaces */}
      <nav className="sb-primary-nav" aria-label="6-Surface Navigation">
        <div className="sb-new-thread-wrap" ref={agentPickerRef}>
          <div className={`sb-new-thread-split ${specialistAgents.length > 0 ? "has-picker" : ""}`}>
            <button
              type="button"
              className="sb-new-thread-btn"
              title="Start a fresh Jarvis chat"
              onClick={() => {
                setAgentPickerOpen(false);
                chatActions.newSession();
              }}
            >
              <span className="sb-new-thread-icon" aria-hidden="true">+</span>
              <span>New chat</span>
            </button>

            {specialistAgents.length > 0 && (
              <button
                type="button"
                className={`sb-new-thread-caret-btn ${agentPickerOpen ? "open" : ""}`}
                title="Start a direct chat with a specialist"
                aria-label="Choose specialist for new chat"
                aria-haspopup="menu"
                aria-expanded={agentPickerOpen}
                onClick={() => setAgentPickerOpen((prev) => !prev)}
              >
                ▾
              </button>
            )}
          </div>

          {agentPickerOpen && specialistAgents.length > 0 && (
            <div className="sb-agent-picker-menu" role="menu">
              <div className="sb-agent-picker-head">
                <span>Chat directly with a specialist</span>
                <span className="sb-agent-picker-count">{specialistAgents.length}</span>
              </div>
              <div className="sb-agent-picker-list">
                {specialistAgents.map((agent) => (
                  <button
                    key={agent.id}
                    type="button"
                    role="menuitem"
                    className="sb-agent-picker-item"
                    onClick={() => {
                      setAgentPickerOpen(false);
                      void chatActions.newChat(agent.id);
                    }}
                  >
                    <span className="sb-agent-picker-body">
                      <span className="sb-agent-picker-top">
                        <span className="sb-agent-picker-handle">@{agent.id}</span>
                        <span className="sb-agent-picker-name truncate">{agent.name}</span>
                      </span>
                      {agent.description && (
                        <span className="sb-agent-picker-desc truncate">{agent.description}</span>
                      )}
                    </span>
                  </button>
                ))}
              </div>
              <div className="sb-agent-picker-foot">
                <button
                  type="button"
                  className="sb-agent-picker-studio-btn"
                  onClick={() => {
                    setAgentPickerOpen(false);
                    navigationActions.openSurface("workforce", { subTab: "specialists" });
                  }}
                >
                  <span>Open Workforce</span>
                  <span aria-hidden="true">→</span>
                </button>
              </div>
            </div>
          )}
        </div>

        {/* Surface 1: Home */}
        <button
          type="button"
          className={`sb-nav-row ${activeSurface === "home" ? "active" : ""}`}
          onClick={() => openSurface("home")}
        >
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <circle cx="12" cy="12" r="4" />
            <path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M4.93 19.07l1.41-1.41M17.66 6.34l1.41-1.41" />
          </svg>
          <span>Home</span>
        </button>

        {/* Surface 2: Chat */}
        <button
          type="button"
          className={`sb-nav-row ${activeSurface === "chat" ? "active" : ""}`}
          onClick={() => openSurface("chat")}
        >
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />
          </svg>
          <span>Chat</span>
        </button>

        {/* Surface 3: Missions */}
        <button
          type="button"
          className={`sb-nav-row ${activeSurface === "missions" ? "active" : ""}`}
          onClick={() => openSurface("missions")}
        >
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <circle cx="12" cy="12" r="9" />
            <circle cx="12" cy="12" r="5" />
            <circle cx="12" cy="12" r="1.5" fill="currentColor" />
          </svg>
          <span>Missions</span>
          {attentionMissionsCount > 0 ? (
            <span className="sb-nav-pill sb-nav-pill-warn">{attentionMissionsCount}</span>
          ) : activeMissionsCount > 0 ? (
            <span className="sb-nav-pill sb-nav-pill-live">{activeMissionsCount}</span>
          ) : null}
        </button>

        {/* Surface 4: Workforce */}
        <button
          type="button"
          className={`sb-nav-row ${activeSurface === "workforce" ? "active" : ""}`}
          onClick={() => openSurface("workforce")}
        >
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <path d="M17 21v-2a4 4 0 0 0-4-4H5a4 4 0 0 0-4 4v2" />
            <circle cx="9" cy="7" r="4" />
            <path d="M23 21v-2a4 4 0 0 0-3-3.87" />
            <path d="M16 3.13a4 4 0 0 1 0 7.75" />
          </svg>
          <span>Workforce</span>
        </button>

        {/* Surface 5: Activity */}
        <button
          type="button"
          className={`sb-nav-row ${activeSurface === "activity" ? "active" : ""}`}
          onClick={() => openSurface("activity")}
        >
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <polyline points="22 12 18 12 15 21 9 3 6 12 2 12" />
          </svg>
          <span>Activity</span>
          {totalPendingGates > 0 && (
            <span className="sb-nav-pill sb-nav-pill-warn">{totalPendingGates}</span>
          )}
        </button>
      </nav>

      {/* Threads Filter & Grouping */}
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
          onClick={toggleGroupMode}
          title={groupMode === "workspace" ? "Grouped by folder" : "Grouped by time"}
        >
          <span>{groupMode === "workspace" ? "Folder" : "Time"}</span>
        </button>
      </div>

      {(searchOpen || filter.length > 0) && (
        <div className="sb-search-bar">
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
            placeholder="Filter threads or folders…"
          />
          <button
            type="button"
            className="sb-search-clear"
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
                  title={group.workingDirectory ?? group.label}
                >
                  <span className={`sb-chevron ${isCollapsed ? "collapsed" : ""}`}>▾</span>
                  <span className="sb-group-label truncate">{group.label}</span>
                  <span className="sb-group-count">{group.threads.length}</span>
                </button>
                {isWorkspaceGroup && group.workingDirectory && (
                  <button
                    type="button"
                    className="sb-group-add-btn"
                    title={`New chat in ${group.label}`}
                    onClick={() => chatActions.newSession(group.workingDirectory ?? undefined)}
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
            ) : (
              <span>No threads yet. Click New chat to start.</span>
            )}
          </div>
        )}
      </div>

      {/* Compact Usage & Quota Strip -> Activity: Usage */}
      <button
        type="button"
        className={`sb-usage-strip ${
          activeSurface === "activity" && activitySubTab === "usage" ? "active" : ""
        }`}
        onClick={() => navigationActions.openSurface("activity", { subTab: "usage" })}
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
                ? `${todaySummary.calls} calls`
                : "No calls yet"}
            </span>
            <span className="sb-usage-mode-pill">
              {todayCredit ?? (accountQuota?.mode === "byok" ? "BYOK" : "Details →")}
            </span>
          </div>
        )}
      </button>

      {/* Surface 6: Settings Footer */}
      <div className="sb-settings-footer">
        <button
          type="button"
          className={`sb-nav-row sb-settings-row ${activeSurface === "settings" ? "active" : ""}`}
          title="Settings (Cmd/Ctrl + ,)"
          onClick={() => openSurface("settings")}
        >
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <circle cx="12" cy="12" r="3" />
            <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" />
          </svg>
          <span>Settings</span>
          <span className="sb-footer-status truncate">
            <span className={`dot ${connected ? "online" : "offline"}`} />
            <span className="truncate">{providerName}</span>
          </span>
        </button>
      </div>
    </aside>
  );
};
