import React, { useEffect, useMemo, useRef, useState } from "react";
import { useActivityStore } from "../state/activityStore";
import {
  chatActions,
  getVisibleSidebarThreads,
  isMainStreamThread,
  MAIN_STREAM_THREAD_ID,
  useChatStore,
} from "../state/chatStore";
import { useConnectionStore } from "../state/connectionStore";
import {
  isActiveMissionStatus,
  isAttentionMissionStatus,
  useMissionsStore,
} from "../state/missionsStore";
import { navigationActions, useNavigationStore } from "../state/navigationStore";
import type {
  A2ATaskRecord,
  ApprovalRecord,
  ClarificationRecord,
  MissionRecord,
  RunRecord,
  SubagentRunRecord,
  SurfaceId,
  SwarmRecord,
  ThreadRecord,
} from "../types/jarvis";
import "../components/Attachments.css";
import "./MainStreamSidebar.css";

type ThreadGroupMode = "workspace" | "time";

const PINNED_STORAGE_KEY = "jarvis.sidebar.pinnedThreads.v1";
const GROUP_MODE_STORAGE_KEY = "jarvis.sidebar.groupMode.v1";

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

function isAutomatedSidebarThread(
  thread: ThreadRecord,
  automationIds: Set<string>,
  automationThreadIds: Set<string>
): boolean {
  const title = thread.title.trim().toLowerCase();
  // Always keep user-initiated specialist Dry-Run threads reachable in the sidebar.
  if (title.startsWith("[dry run]")) {
    return false;
  }
  if (thread.agent_id !== "jarvis") return true;
  if (automationIds.has(thread.agent_id)) return true;
  if (automationThreadIds.has(thread.id)) return true;
  if (/^\[(jira|webhook|auto|schedule|cron|inbox|briefing)\]/.test(title)) {
    return true;
  }
  if (
    title === "daily morning briefing" ||
    title.startsWith("daily morning briefing ")
  ) {
    return true;
  }
  return false;
}

interface ThreadGroup {
  key: string;
  label: string;
  workingDirectory?: string | null;
  threads: ThreadRecord[];
}

interface ThreadAttentionRollup {
  pendingApprovals: number;
  pendingClarifications: number;
  needsInputCount: number;
  needsInput: boolean;
  needsAuth: boolean;
  isAttention: boolean;
  isRunning: boolean;
  isFailed: boolean;
  runningSubagents: number;
  activeLinkedMissions: number;
  latestRunStatus: RunRecord["status"] | null;
}

function missionLinkedToThread(m: MissionRecord, threadId: string): boolean {
  if (m.coordinator_thread_id === threadId) return true;
  if (m.source_ref === threadId || m.source_ref === `thread:${threadId}`) return true;
  const meta = m.metadata;
  if (meta) {
    if (meta.parent_thread_id === threadId) return true;
    if (meta.promoted_from_thread === threadId) return true;
    if (meta.thread_id === threadId) return true;
  }
  return false;
}

function computeThreadAttentionRollup(
  thread: ThreadRecord | null,
  threadId: string,
  allThreads: ThreadRecord[],
  missions: MissionRecord[],
  swarms: SwarmRecord[],
  runs: RunRecord[],
  approvals: ApprovalRecord[],
  clarifications: ClarificationRecord[],
  subagents: SubagentRunRecord[],
  a2aTasks: A2ATaskRecord[]
): ThreadAttentionRollup {
  const relatedThreadIds = new Set<string>([threadId]);
  const linkedMissionIds = new Set<string>();
  const linkedSwarmIds = new Set<string>();
  const relatedRunIds = new Set<string>();

  if (thread?.mission_id) {
    linkedMissionIds.add(thread.mission_id);
  }

  for (const m of missions) {
    if (missionLinkedToThread(m, threadId) || linkedMissionIds.has(m.id)) {
      linkedMissionIds.add(m.id);
      if (m.coordinator_thread_id) relatedThreadIds.add(m.coordinator_thread_id);
      if (m.swarm_id) linkedSwarmIds.add(m.swarm_id);
    }
  }

  for (const s of swarms) {
    const matchesThread =
      s.coordinator_thread_id === threadId ||
      s.workers.some((w) => w.thread_id === threadId) ||
      (s.mission_id ? linkedMissionIds.has(s.mission_id) : false) ||
      linkedSwarmIds.has(s.id);
    if (matchesThread) {
      linkedSwarmIds.add(s.id);
      if (s.mission_id) linkedMissionIds.add(s.mission_id);
      if (s.coordinator_thread_id) relatedThreadIds.add(s.coordinator_thread_id);
      for (const w of s.workers) {
        if (w.thread_id) relatedThreadIds.add(w.thread_id);
        if (w.active_run_id) relatedRunIds.add(w.active_run_id);
      }
    }
  }

  if (linkedMissionIds.size > 0) {
    for (const m of missions) {
      if (linkedMissionIds.has(m.id)) {
        if (m.coordinator_thread_id) relatedThreadIds.add(m.coordinator_thread_id);
        if (m.swarm_id) linkedSwarmIds.add(m.swarm_id);
      }
    }
    for (const t of allThreads) {
      if (t.mission_id && linkedMissionIds.has(t.mission_id)) {
        relatedThreadIds.add(t.id);
      }
    }
  }

  for (const r of runs) {
    if (
      relatedThreadIds.has(r.thread_id) ||
      (r.mission_id && linkedMissionIds.has(r.mission_id))
    ) {
      relatedRunIds.add(r.id);
      relatedThreadIds.add(r.thread_id);
    }
  }

  for (let hop = 0; hop < 3; hop += 1) {
    let grew = false;
    for (const r of runs) {
      if (r.parent_run_id && relatedRunIds.has(r.parent_run_id)) {
        if (!relatedRunIds.has(r.id)) {
          relatedRunIds.add(r.id);
          grew = true;
        }
        if (!relatedThreadIds.has(r.thread_id)) {
          relatedThreadIds.add(r.thread_id);
          grew = true;
        }
      }
    }
    for (const task of a2aTasks) {
      const linked =
        (task.parent_thread_id && relatedThreadIds.has(task.parent_thread_id)) ||
        (task.parent_run_id && relatedRunIds.has(task.parent_run_id));
      if (linked) {
        if (task.target_thread_id && !relatedThreadIds.has(task.target_thread_id)) {
          relatedThreadIds.add(task.target_thread_id);
          grew = true;
        }
        if (task.child_run_id && !relatedRunIds.has(task.child_run_id)) {
          relatedRunIds.add(task.child_run_id);
          grew = true;
        }
      }
    }
    if (!grew) break;
  }

  const matchedApprovals = approvals.filter(
    (a) =>
      a.status === "pending" &&
      (relatedThreadIds.has(a.thread_id) ||
        (a.parent_thread_id ? relatedThreadIds.has(a.parent_thread_id) : false) ||
        (a.mission_id ? linkedMissionIds.has(a.mission_id) : false) ||
        relatedRunIds.has(a.run_id))
  );

  const matchedClarifications = clarifications.filter(
    (c) =>
      c.status === "pending" &&
      (relatedThreadIds.has(c.thread_id) ||
        (c.parent_thread_id ? relatedThreadIds.has(c.parent_thread_id) : false) ||
        (c.mission_id ? linkedMissionIds.has(c.mission_id) : false) ||
        relatedRunIds.has(c.run_id) ||
        (c.parent_run_id ? relatedRunIds.has(c.parent_run_id) : false))
  );

  let missionReportedApprovals = 0;
  let missionReportedClarifications = 0;
  let activeLinkedMissions = 0;
  let hasWaitingMissionGate = false;

  for (const m of missions) {
    if (!linkedMissionIds.has(m.id)) continue;
    missionReportedApprovals += m.pending_approval_count ?? 0;
    missionReportedClarifications += m.pending_clarification_count ?? 0;
    if (isActiveMissionStatus(m.status) || isAttentionMissionStatus(m.status)) {
      activeLinkedMissions += 1;
    }
    if (m.status === "waiting_approval" || m.status === "waiting_input") {
      hasWaitingMissionGate = true;
    }
  }

  const pendingApprovals = Math.max(matchedApprovals.length, missionReportedApprovals);
  const pendingClarifications = Math.max(
    matchedClarifications.length,
    missionReportedClarifications
  );
  const needsInputCount = pendingApprovals + pendingClarifications;

  const latestDirectRun = runs.find((r) => r.thread_id === threadId) ?? null;
  const hasWaitingRunInput = runs.some(
    (r) =>
      relatedRunIds.has(r.id) &&
      (r.status === "waiting_approval" || r.status === "waiting_input")
  );
  const hasWaitingA2A = a2aTasks.some(
    (task) =>
      task.state === "input-required" &&
      ((task.parent_thread_id && relatedThreadIds.has(task.parent_thread_id)) ||
        (task.target_thread_id && relatedThreadIds.has(task.target_thread_id)))
  );
  const needsAuth = runs.some(
    (r) => relatedRunIds.has(r.id) && r.status === "waiting_auth"
  );

  const runningSubagents = subagents.filter(
    (s) =>
      s.status.toLowerCase() === "running" &&
      (relatedThreadIds.has(s.thread_id) || relatedRunIds.has(s.run_id))
  ).length;

  const isRunning =
    latestDirectRun?.status === "running" ||
    runningSubagents > 0 ||
    runs.some((r) => relatedRunIds.has(r.id) && r.status === "running");

  const needsInput =
    needsInputCount > 0 || hasWaitingRunInput || hasWaitingMissionGate || hasWaitingA2A;
  const isAttention = needsInput || needsAuth;
  const isFailed = !isAttention && !isRunning && latestDirectRun?.status === "failed";

  return {
    pendingApprovals,
    pendingClarifications,
    needsInputCount,
    needsInput,
    needsAuth,
    isAttention,
    isRunning,
    isFailed,
    runningSubagents,
    activeLinkedMissions,
    latestRunStatus: latestDirectRun?.status ?? null,
  };
}

export const Sidebar: React.FC = () => {
  const { activeSurface, activitySubTab } = useNavigationStore();
  const { threads, mainStreamThreadId, selectedThreadId } = useChatStore();
  const { connected, providerName, providersStatus } = useConnectionStore();
  const { approvals, clarifications, runs, subagents, a2aTasks } = useActivityStore();
  const { missions, swarms, automations } = useMissionsStore();

  const [searchOpen, setSearchOpen] = useState(false);
  const [filter, setFilter] = useState("");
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
  const [nowMs, setNowMs] = useState(() => Date.now());
  const searchInputRef = useRef<HTMLInputElement>(null);

  const mainStreamThread = useMemo(
    () => threads.find((t) => isMainStreamThread(t, mainStreamThreadId)) ?? null,
    [threads, mainStreamThreadId]
  );

  const resolvedMainStreamId = mainStreamThread?.id ?? mainStreamThreadId ?? MAIN_STREAM_THREAD_ID;

  const { automationIds, automationThreadIds } = useMemo(() => {
    const ids = new Set<string>();
    const threadIds = new Set<string>();
    for (const a of automations) {
      ids.add(a.id);
      if (a.last_run?.thread_id) threadIds.add(a.last_run.thread_id);
      for (const run of a.recent_runs ?? []) {
        if (run.thread_id) threadIds.add(run.thread_id);
      }
    }
    return { automationIds: ids, automationThreadIds: threadIds };
  }, [automations]);

  const sidebarThreads = useMemo(
    () =>
      getVisibleSidebarThreads(threads, swarms, missions, resolvedMainStreamId).filter(
        (t) => !isAutomatedSidebarThread(t, automationIds, automationThreadIds)
      ),
    [threads, swarms, missions, resolvedMainStreamId, automationIds, automationThreadIds]
  );

  const threadRollupById = useMemo(() => {
    const map = new Map<string, ThreadAttentionRollup>();
    map.set(
      resolvedMainStreamId,
      computeThreadAttentionRollup(
        mainStreamThread,
        resolvedMainStreamId,
        threads,
        missions,
        swarms,
        runs,
        approvals,
        clarifications,
        subagents,
        a2aTasks
      )
    );
    for (const t of sidebarThreads) {
      map.set(
        t.id,
        computeThreadAttentionRollup(
          t,
          t.id,
          threads,
          missions,
          swarms,
          runs,
          approvals,
          clarifications,
          subagents,
          a2aTasks
        )
      );
    }
    return map;
  }, [
    resolvedMainStreamId,
    mainStreamThread,
    sidebarThreads,
    threads,
    missions,
    swarms,
    runs,
    approvals,
    clarifications,
    subagents,
    a2aTasks,
  ]);

  const mainStreamRollup = threadRollupById.get(resolvedMainStreamId);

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
    const id = window.setInterval(() => setNowMs(Date.now()), 30_000);
    return () => window.clearInterval(id);
  }, []);

  useEffect(() => {
    if (searchOpen) {
      window.setTimeout(() => searchInputRef.current?.focus(), 20);
    }
  }, [searchOpen]);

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

  const pinnedSet = useMemo(() => new Set(pinnedIds), [pinnedIds]);

  const hasMultipleFolders = useMemo(() => {
    const folders = new Set<string>();
    for (const t of sidebarThreads) {
      const normalizedDir = t.working_directory?.trim().replace(/[\\/]+$/, "") || "";
      folders.add(normalizedDir ? normalizedDir.toLowerCase() : "__general__");
      if (folders.size > 1) return true;
    }
    return false;
  }, [sidebarThreads]);

  const { attentionThreads, pinnedThreads, regularThreads, groupedThreads, totalFilteredCount } =
    useMemo(() => {
      const q = filter.trim().toLowerCase();
      const now = new Date(nowMs);

      const sorted = [...sidebarThreads]
        .filter((t) => {
          if (!q) return true;
          return (
            t.title.toLowerCase().includes(q) ||
            (t.working_directory ?? "").toLowerCase().includes(q)
          );
        })
        .sort((a, b) => b.updated_at.localeCompare(a.updated_at));

      const attention: ThreadRecord[] = [];
      const pinned: ThreadRecord[] = [];
      const regular: ThreadRecord[] = [];

      for (const thread of sorted) {
        const rollup = threadRollupById.get(thread.id);
        const needsAttention = Boolean(rollup?.isAttention);

        if (needsAttention) attention.push(thread);
        else if (pinnedSet.has(thread.id)) pinned.push(thread);
        else regular.push(thread);
      }

      const groups: ThreadGroup[] = [];
      if (hasMultipleFolders) {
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
      }

      return {
        attentionThreads: attention,
        pinnedThreads: pinned,
        regularThreads: regular,
        groupedThreads: groups,
        totalFilteredCount: sorted.length,
      };
    }, [sidebarThreads, filter, groupMode, hasMultipleFolders, threadRollupById, pinnedSet, nowMs]);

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
    const rollup = threadRollupById.get(thread.id);
    const pendingAppCount = rollup?.pendingApprovals ?? 0;
    const pendingClarCount = rollup?.pendingClarifications ?? 0;
    const needsInputCount = rollup?.needsInputCount ?? 0;
    const needsInput = Boolean(rollup?.needsInput);
    const threadRunningSubagents = rollup?.runningSubagents ?? 0;

    const isRunning = Boolean(rollup?.isRunning);
    const isAttention = Boolean(rollup?.isAttention);
    const isFailed = Boolean(rollup?.isFailed);

    let subtitleText: string | null = null;
    let subtitleTone: "default" | "running" | "warn" | "err" = "default";

    if (isAttention) {
      subtitleTone = "warn";
      subtitleText =
        pendingAppCount > 0 || rollup?.latestRunStatus === "waiting_approval"
          ? "Needs approval"
          : pendingClarCount > 0 || needsInput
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
      if (!hideWorkspaceLabel && hasMultipleFolders) {
        const folder = getFolderBasename(thread.working_directory);
        if (folder) parts.push(folder);
      }
      if (thread.agent_mode === "plan") parts.push("Plan");
      if (parts.length > 0) subtitleText = parts.join(" · ");
    }

    const inputTooltipParts: string[] = [];
    if (pendingClarCount > 0) {
      inputTooltipParts.push(
        `${pendingClarCount} pending clarification${pendingClarCount === 1 ? "" : "s"}`
      );
    }
    if (pendingAppCount > 0) {
      inputTooltipParts.push(
        `${pendingAppCount} pending approval${pendingAppCount === 1 ? "" : "s"}`
      );
    }
    const inputTooltip =
      inputTooltipParts.length > 0 ? inputTooltipParts.join(" · ") : "Needs input";

    return (
      <div
        key={thread.id}
        role="button"
        tabIndex={0}
        className={`sb-thread-row ${isSelected ? "active" : ""} ${isAttention ? "is-attention" : ""} ${needsInput ? "has-input-badge" : ""}`}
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
          {needsInput ? (
            <span className="sb-input-badge" title={inputTooltip}>
              <span className="sb-input-badge-dot" aria-hidden="true" />
              <span>Input</span>
              {needsInputCount > 1 && (
                <span className="sb-input-badge-count">{needsInputCount}</span>
              )}
            </span>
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

  const activeModelLabel = providersStatus?.active_model?.trim() || providerName;

  // Main Stream card state
  const isMainSelected = activeSurface === "chat" && selectedThreadId === resolvedMainStreamId;
  const msNeedsInput = Boolean(mainStreamRollup?.needsInput);
  const msNeedsInputCount = mainStreamRollup?.needsInputCount ?? 0;
  const msActiveMissions =
    (mainStreamRollup?.activeLinkedMissions ?? 0) > 0
      ? (mainStreamRollup?.activeLinkedMissions ?? 0)
      : activeMissionsCount;
  const msIsRunning = Boolean(mainStreamRollup?.isRunning);
  const msIsFailed = Boolean(mainStreamRollup?.isFailed);
  const msPendingApp = mainStreamRollup?.pendingApprovals ?? 0;
  const msPendingClar = mainStreamRollup?.pendingClarifications ?? 0;
  const msSubagents = mainStreamRollup?.runningSubagents ?? 0;

  let msSubtitle = "Main Stream";
  let msSubtitleTone: "default" | "running" | "warn" | "err" = "default";
  if (msNeedsInput) {
    msSubtitleTone = "warn";
    msSubtitle =
      msPendingApp > 0 && msPendingClar === 0
        ? "Needs approval"
        : msPendingClar > 0
          ? "Waiting for input"
          : "Needs your input";
  } else if (mainStreamRollup?.needsAuth) {
    msSubtitleTone = "warn";
    msSubtitle = "Needs sign-in";
  } else if (msIsRunning) {
    msSubtitleTone = "running";
    msSubtitle =
      msSubagents > 0
        ? `Running · ${msSubagents} subagent${msSubagents === 1 ? "" : "s"}`
        : "Running…";
  } else if (msIsFailed) {
    msSubtitleTone = "err";
    msSubtitle = "Last run failed";
  }

  const msStatusClass =
    msNeedsInput || mainStreamRollup?.needsAuth
      ? "status-warn"
      : msIsRunning
        ? "status-running"
        : msIsFailed
          ? "status-err"
          : "status-idle";

  const msInputTitleParts: string[] = [];
  if (msPendingClar > 0) {
    msInputTitleParts.push(
      `${msPendingClar} pending clarification${msPendingClar === 1 ? "" : "s"}`
    );
  }
  if (msPendingApp > 0) {
    msInputTitleParts.push(
      `${msPendingApp} pending approval${msPendingApp === 1 ? "" : "s"}`
    );
  }
  const msInputTitle =
    msInputTitleParts.length > 0 ? msInputTitleParts.join(" · ") : "Needs input";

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

      {/* Pinned Jarvis (Main Stream) right at the top */}
      <div className="sb-main-stream-section">
        <button
          type="button"
          className={`sb-main-stream-card ${isMainSelected ? "active" : ""} ${
            msNeedsInput || mainStreamRollup?.needsAuth ? "is-attention" : ""
          }`}
          onClick={() => void chatActions.openMainStream()}
          title={
            mainStreamThread?.working_directory
              ? `Jarvis · Main Stream\n${mainStreamThread.working_directory}`
              : "Jarvis · Main Stream — your continuous conversation with Jarvis"
          }
        >
          <span className="sb-main-stream-emblem" aria-hidden="true">
            <img
              src="/jarvis-icon.png"
              alt=""
              width={18}
              height={18}
              className="sb-main-stream-emblem-img"
            />
            <span className={`sb-main-stream-status-dot ${msStatusClass}`} />
          </span>

          <span className="sb-main-stream-body">
            <span className="sb-main-stream-title-row">
              <span className="sb-main-stream-title truncate">Jarvis</span>
            </span>
            <span className={`sb-main-stream-sub truncate tone-${msSubtitleTone}`}>
              {msSubtitle}
            </span>
          </span>

          {(msNeedsInput || msActiveMissions > 0) && (
            <span className="sb-main-stream-badges">
              {msNeedsInput && (
                <span className="sb-input-badge" title={msInputTitle}>
                  <span className="sb-input-badge-dot" aria-hidden="true" />
                  <span>Input</span>
                  {msNeedsInputCount > 1 && (
                    <span className="sb-input-badge-count">{msNeedsInputCount}</span>
                  )}
                </span>
              )}
              {msActiveMissions > 0 && (
                <span
                  className="sb-main-stream-active-pill"
                  title={`${msActiveMissions} active mission${msActiveMissions === 1 ? "" : "s"}`}
                >
                  <span className="sb-main-stream-active-dot" aria-hidden="true" />
                  <span>{msActiveMissions} active</span>
                </span>
              )}
            </span>
          )}
        </button>
      </div>

      {/* 4 Clean Secondary Surfaces */}
      <nav className="sb-calm-nav" aria-label="Workspace Surfaces">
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

        <button
          type="button"
          className={`sb-nav-row ${activeSurface === "schedule" ? "active" : ""}`}
          onClick={() => openSurface("schedule")}
        >
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <rect x="3" y="4" width="18" height="18" rx="2" ry="2" />
            <line x1="16" y1="2" x2="16" y2="6" />
            <line x1="8" y1="2" x2="8" y2="6" />
            <line x1="3" y1="10" x2="21" y2="10" />
          </svg>
          <span>Schedule</span>
          {automations.filter((a) => a.enabled).length > 0 && (
            <span className="sb-nav-pill sb-nav-pill-live">
              {automations.filter((a) => a.enabled).length}
            </span>
          )}
        </button>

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

      {/* Quiet THREADS Section Header */}
      <div className="sb-threads-header">
        <span className="sb-threads-heading">Threads</span>
        <div className="sb-threads-header-actions">
          {hasMultipleFolders && (
            <button
              type="button"
              className="sb-threads-icon-btn"
              title={
                groupMode === "workspace"
                  ? "Grouped by folder (click to group by time)"
                  : "Grouped by time (click to group by folder)"
              }
              aria-label="Toggle thread grouping"
              onClick={toggleGroupMode}
            >
              {groupMode === "workspace" ? (
                <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
                  <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
                </svg>
              ) : (
                <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
                  <circle cx="12" cy="12" r="9" />
                  <polyline points="12 7 12 12 15 15" />
                </svg>
              )}
            </button>
          )}
          <button
            type="button"
            className={`sb-threads-icon-btn ${searchOpen || filter ? "active" : ""}`}
            title="Filter threads"
            aria-label="Filter threads"
            onClick={() => (searchOpen && !filter ? setSearchOpen(false) : setSearchOpen(true))}
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <circle cx="11" cy="11" r="8" />
              <line x1="21" y1="21" x2="16.65" y2="16.65" />
            </svg>
          </button>
          <button
            type="button"
            className="sb-threads-icon-btn sb-threads-add-btn"
            title="New topic thread"
            aria-label="New topic thread"
            onClick={() => chatActions.newSession()}
          >
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" strokeLinejoin="round">
              <line x1="12" y1="5" x2="12" y2="19" />
              <line x1="5" y1="12" x2="19" y2="12" />
            </svg>
          </button>
        </div>
      </div>

      {(searchOpen || filter.length > 0) && (
        <div className="sb-search-bar sb-calm-search-bar">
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
            placeholder="Filter threads…"
          />
          <button
            type="button"
            className="sb-search-clear"
            aria-label="Clear filter"
            onClick={() => {
              setFilter("");
              setSearchOpen(false);
            }}
          >
            ×
          </button>
        </div>
      )}

      {/* Human Chat Threads Only */}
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

        {hasMultipleFolders ? (
          groupedThreads.map((group) => {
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
                      title={`New thread in ${group.label}`}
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
          })
        ) : regularThreads.length > 0 ? (
          <div className="sb-flat-thread-list">
            {regularThreads.map((t) => renderThreadRow(t, true))}
          </div>
        ) : null}

        {totalFilteredCount === 0 && (
          <div className="sb-empty">
            {filter.trim() ? (
              <span>No threads match &ldquo;{filter.trim()}&rdquo;</span>
            ) : (
              <span>No topic threads yet. Click + to start one.</span>
            )}
          </div>
        )}
      </div>

      {/* Ultra-Clean Settings Footer */}
      <div className="sb-settings-footer">
        <button
          type="button"
          className={`sb-nav-row sb-settings-row ${activeSurface === "settings" ? "active" : ""}`}
          title={`Settings (Cmd/Ctrl + ,) · ${connected ? "Online" : "Offline"} (${activeModelLabel})`}
          onClick={() => openSurface("settings")}
        >
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
            <circle cx="12" cy="12" r="3" />
            <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" />
          </svg>
          <span>Settings</span>
          <span className="sb-footer-model" title={activeModelLabel}>
            <span className={`dot ${connected ? "online" : "offline"}`} />
            <span className="truncate">{activeModelLabel}</span>
          </span>
        </button>
      </div>
    </aside>
  );
};
