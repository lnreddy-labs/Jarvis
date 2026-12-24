import React, { useMemo, useState } from "react";
import type { ApprovalDecisionPayload } from "../../lib/client";
import { ApprovalCard } from "../../components/ApprovalCard";
import { ClarificationCard } from "../../components/ClarificationCard";
import { isActiveMissionStatus, isAttentionMissionStatus } from "../../state/missionsStore";
import {
  formatMissionStatusLabel,
  missionStatusTone,
} from "../missions/MissionBudgetMeter";
import type {
  ApprovalRecord,
  ClarificationRecord,
  MissionRecord,
  RunRecord,
  SubagentRunRecord,
  SwarmRecord,
  ThreadRecord,
} from "../../types/jarvis";
import "./LinkedWorkRail.css";

export interface LinkedMissionItem {
  mission: MissionRecord;
  swarm: SwarmRecord | null;
  pendingClarifications: ClarificationRecord[];
  pendingApprovals: ApprovalRecord[];
  needsInput: boolean;
  isActive: boolean;
}

export interface LinkedStandaloneSwarmItem {
  swarm: SwarmRecord;
  pendingClarifications: ClarificationRecord[];
  pendingApprovals: ApprovalRecord[];
  needsInput: boolean;
  isActive: boolean;
}

export interface LinkedWorkSummary {
  missions: LinkedMissionItem[];
  standaloneSwarms: LinkedStandaloneSwarmItem[];
  subagents: SubagentRunRecord[];
  unattachedClarifications: ClarificationRecord[];
  unattachedApprovals: ApprovalRecord[];
  totalWorkCount: number;
  activeWorkCount: number;
  pendingInputCount: number;
}

interface LooseThreadLinks {
  thread_id?: string | null;
  parent_thread_id?: string | null;
}

function getExtraThreadId(obj: unknown): string | null {
  const rec = obj as LooseThreadLinks | null | undefined;
  return typeof rec?.thread_id === "string" && rec.thread_id ? rec.thread_id : null;
}

function getExtraParentThreadId(obj: unknown): string | null {
  const rec = obj as LooseThreadLinks | null | undefined;
  return typeof rec?.parent_thread_id === "string" && rec.parent_thread_id
    ? rec.parent_thread_id
    : null;
}

function parseTimestamp(iso?: string | null): number {
  if (!iso) return 0;
  const parsed = Date.parse(iso);
  return Number.isNaN(parsed) ? 0 : parsed;
}

function formatDurationShort(ms?: number | null): string | null {
  if (typeof ms !== "number" || Number.isNaN(ms) || ms <= 0) return null;
  const secs = Math.round(ms / 1000);
  if (secs < 60) return `${secs}s`;
  const mins = Math.floor(secs / 60);
  const rem = secs % 60;
  if (mins < 60) return rem > 0 ? `${mins}m ${rem}s` : `${mins}m`;
  const hrs = Math.floor(mins / 60);
  return `${hrs}h ${mins % 60}m`;
}

function isSwarmActive(swarm: SwarmRecord): boolean {
  const st = swarm.status.toLowerCase();
  if (st === "active") return true;
  return swarm.workers.some((w) => {
    const ws = w.status.toLowerCase();
    return ws === "working" || ws === "blocked";
  });
}

function workerStatusTone(status: string): "live" | "warn" | "ok" | "err" | "idle" {
  const st = status.toLowerCase();
  if (st === "working") return "live";
  if (st === "blocked" || st === "waiting") return "warn";
  if (st === "done" || st === "completed") return "ok";
  if (st === "error" || st === "failed") return "err";
  return "idle";
}

function subagentStatusTone(status: string): "live" | "ok" | "err" | "idle" {
  const st = status.toLowerCase();
  if (st === "running") return "live";
  if (st === "completed") return "ok";
  if (st === "failed") return "err";
  return "idle";
}

export function computeLinkedWorkForThread(params: {
  thread: ThreadRecord | null;
  missions: MissionRecord[];
  swarms: SwarmRecord[];
  subagents: SubagentRunRecord[];
  runs: RunRecord[];
  pendingApprovals: ApprovalRecord[];
  pendingClarifications: ClarificationRecord[];
}): LinkedWorkSummary {
  const {
    thread,
    missions,
    swarms,
    subagents,
    runs,
    pendingApprovals,
    pendingClarifications,
  } = params;

  const threadId = thread?.id ?? null;
  if (!threadId) {
    return {
      missions: [],
      standaloneSwarms: [],
      subagents: [],
      unattachedClarifications: [],
      unattachedApprovals: [],
      totalWorkCount: 0,
      activeWorkCount: 0,
      pendingInputCount: 0,
    };
  }

  // 1. Direct swarms linked to this thread
  const directSwarms = swarms.filter(
    (s) =>
      s.coordinator_thread_id === threadId ||
      getExtraParentThreadId(s) === threadId ||
      s.workers.some((w) => w.thread_id === threadId)
  );
  const directSwarmIds = new Set(directSwarms.map((s) => s.id));
  const directSwarmMissionIds = new Set(
    directSwarms.map((s) => s.mission_id).filter((id): id is string => Boolean(id))
  );

  // Mission IDs linked via runs or pending inputs on this thread
  const missionIdsFromRuns = new Set(
    runs
      .filter((r) => r.thread_id === threadId && r.mission_id)
      .map((r) => r.mission_id as string)
  );
  const missionIdsFromPending = new Set<string>();
  for (const a of pendingApprovals) {
    if (a.mission_id && (a.thread_id === threadId || a.parent_thread_id === threadId)) {
      missionIdsFromPending.add(a.mission_id);
    }
  }
  for (const c of pendingClarifications) {
    if (c.mission_id && (c.thread_id === threadId || c.parent_thread_id === threadId)) {
      missionIdsFromPending.add(c.mission_id);
    }
  }

  // 2. Linked missions (direct coordinator thread, parent_thread_id / promoted_from_thread metadata, source_ref, swarm, runs, or pending inputs)
  const sourceRefThreadPrefix = `thread:${threadId}`;
  const linkedMissions = missions.filter((m) => {
    const meta = m.metadata;
    const metaMatches =
      Boolean(meta) &&
      (meta?.parent_thread_id === threadId ||
        meta?.promoted_from_thread === threadId ||
        meta?.thread_id === threadId);
    return (
      m.coordinator_thread_id === threadId ||
      getExtraThreadId(m) === threadId ||
      metaMatches ||
      m.source_ref === sourceRefThreadPrefix ||
      (m.source === "chat" && m.source_ref === threadId) ||
      (thread?.mission_id != null && m.id === thread.mission_id) ||
      (m.swarm_id != null && directSwarmIds.has(m.swarm_id)) ||
      directSwarmMissionIds.has(m.id) ||
      missionIdsFromRuns.has(m.id) ||
      missionIdsFromPending.has(m.id)
    );
  });

  const runMissionMap = new Map<string, string>();
  for (const r of runs) {
    if (r.mission_id) runMissionMap.set(r.id, r.mission_id);
  }

  const swarmById = new Map<string, SwarmRecord>();
  const swarmByMissionId = new Map<string, SwarmRecord>();
  for (const s of swarms) {
    swarmById.set(s.id, s);
    if (s.mission_id) swarmByMissionId.set(s.mission_id, s);
  }

  const attachedSwarmIds = new Set<string>();
  const attachedClarificationIds = new Set<string>();
  const attachedApprovalIds = new Set<string>();
  const linkedWorkerThreadIds = new Set<string>();

  const missionItems: LinkedMissionItem[] = linkedMissions.map((mission) => {
    const swarm =
      (mission.swarm_id ? swarmById.get(mission.swarm_id) : undefined) ??
      swarmByMissionId.get(mission.id) ??
      null;
    if (swarm) {
      attachedSwarmIds.add(swarm.id);
      for (const w of swarm.workers) {
        if (w.thread_id) linkedWorkerThreadIds.add(w.thread_id);
      }
    }
    if (mission.coordinator_thread_id && mission.coordinator_thread_id !== threadId) {
      linkedWorkerThreadIds.add(mission.coordinator_thread_id);
    }

    const workerThreadSet = new Set(swarm?.workers.map((w) => w.thread_id) ?? []);
    const missionOwnCoordThread =
      mission.coordinator_thread_id && mission.coordinator_thread_id !== threadId
        ? mission.coordinator_thread_id
        : null;

    const mClarifications = pendingClarifications.filter((c) => {
      if (c.status !== "pending") return false;
      if (c.mission_id === mission.id) return true;
      if (runMissionMap.get(c.run_id) === mission.id) return true;
      if (workerThreadSet.has(c.thread_id)) return true;
      if (missionOwnCoordThread && c.thread_id === missionOwnCoordThread) return true;
      return false;
    });

    const mApprovals = pendingApprovals.filter((a) => {
      if (a.status !== "pending") return false;
      if (a.mission_id === mission.id) return true;
      if (runMissionMap.get(a.run_id) === mission.id) return true;
      if (workerThreadSet.has(a.thread_id)) return true;
      if (missionOwnCoordThread && a.thread_id === missionOwnCoordThread) return true;
      return false;
    });

    for (const c of mClarifications) attachedClarificationIds.add(c.id);
    for (const a of mApprovals) attachedApprovalIds.add(a.id);

    const needsInput =
      mClarifications.length > 0 ||
      mApprovals.length > 0 ||
      isAttentionMissionStatus(mission.status);
    const isActive =
      isActiveMissionStatus(mission.status) || Boolean(swarm && isSwarmActive(swarm));

    return {
      mission,
      swarm,
      pendingClarifications: mClarifications,
      pendingApprovals: mApprovals,
      needsInput,
      isActive,
    };
  });

  missionItems.sort((a, b) => {
    const aDirectInputs = a.pendingClarifications.length + a.pendingApprovals.length;
    const bDirectInputs = b.pendingClarifications.length + b.pendingApprovals.length;
    if ((aDirectInputs > 0) !== (bDirectInputs > 0)) return bDirectInputs - aDirectInputs;
    if (a.needsInput !== b.needsInput) return a.needsInput ? -1 : 1;
    if (a.isActive !== b.isActive) return a.isActive ? -1 : 1;
    return (
      parseTimestamp(b.mission.updated_at || b.mission.created_at) -
      parseTimestamp(a.mission.updated_at || a.mission.created_at)
    );
  });

  // 3. Standalone swarms linked to this thread (not owned by a linked mission)
  const standaloneSwarms: LinkedStandaloneSwarmItem[] = directSwarms
    .filter((s) => !attachedSwarmIds.has(s.id))
    .map((swarm) => {
      const workerThreadSet = new Set(swarm.workers.map((w) => w.thread_id));
      for (const w of swarm.workers) {
        if (w.thread_id) linkedWorkerThreadIds.add(w.thread_id);
      }

      const sClarifications = pendingClarifications.filter(
        (c) =>
          c.status === "pending" &&
          !attachedClarificationIds.has(c.id) &&
          workerThreadSet.has(c.thread_id)
      );
      const sApprovals = pendingApprovals.filter(
        (a) =>
          a.status === "pending" &&
          !attachedApprovalIds.has(a.id) &&
          workerThreadSet.has(a.thread_id)
      );
      for (const c of sClarifications) attachedClarificationIds.add(c.id);
      for (const a of sApprovals) attachedApprovalIds.add(a.id);

      const needsInput =
        sClarifications.length > 0 ||
        sApprovals.length > 0 ||
        swarm.workers.some((w) => w.status.toLowerCase() === "blocked");
      const isActive = isSwarmActive(swarm);

      return {
        swarm,
        pendingClarifications: sClarifications,
        pendingApprovals: sApprovals,
        needsInput,
        isActive,
      };
    });

  standaloneSwarms.sort((a, b) => {
    const aInputs = a.pendingClarifications.length + a.pendingApprovals.length;
    const bInputs = b.pendingClarifications.length + b.pendingApprovals.length;
    if ((aInputs > 0) !== (bInputs > 0)) return bInputs - aInputs;
    if (a.needsInput !== b.needsInput) return a.needsInput ? -1 : 1;
    if (a.isActive !== b.isActive) return a.isActive ? -1 : 1;
    return (
      parseTimestamp(b.swarm.updated_at || b.swarm.created_at) -
      parseTimestamp(a.swarm.updated_at || a.swarm.created_at)
    );
  });

  // 4. Subagents linked to this thread or its worker threads
  const linkedSubagents = subagents
    .filter(
      (sub) =>
        sub.thread_id === threadId ||
        getExtraParentThreadId(sub) === threadId ||
        linkedWorkerThreadIds.has(sub.thread_id)
    )
    .slice()
    .sort((a, b) => {
      const aRun = a.status.toLowerCase() === "running" ? 1 : 0;
      const bRun = b.status.toLowerCase() === "running" ? 1 : 0;
      if (aRun !== bRun) return bRun - aRun;
      return parseTimestamp(b.started_at) - parseTimestamp(a.started_at);
    });

  // 5. Unattached child-thread clarifications & approvals only
  // (Direct-thread items where thread_id === threadId are already shown inline in Chat.)
  const unattachedClarifications = pendingClarifications.filter(
    (c) =>
      c.status === "pending" &&
      !attachedClarificationIds.has(c.id) &&
      c.thread_id !== threadId &&
      c.parent_thread_id === threadId
  );
  const unattachedApprovals = pendingApprovals.filter(
    (a) =>
      a.status === "pending" &&
      !attachedApprovalIds.has(a.id) &&
      a.thread_id !== threadId &&
      a.parent_thread_id === threadId
  );

  const uniqueInputIds = new Set<string>();
  for (const c of unattachedClarifications) uniqueInputIds.add(`c:${c.id}`);
  for (const a of unattachedApprovals) uniqueInputIds.add(`a:${a.id}`);
  for (const item of missionItems) {
    for (const c of item.pendingClarifications) uniqueInputIds.add(`c:${c.id}`);
    for (const a of item.pendingApprovals) uniqueInputIds.add(`a:${a.id}`);
  }
  for (const item of standaloneSwarms) {
    for (const c of item.pendingClarifications) uniqueInputIds.add(`c:${c.id}`);
    for (const a of item.pendingApprovals) uniqueInputIds.add(`a:${a.id}`);
  }

  const totalWorkCount =
    missionItems.length + standaloneSwarms.length + linkedSubagents.length;
  const activeWorkCount =
    missionItems.filter((m) => m.isActive).length +
    standaloneSwarms.filter((s) => s.isActive).length +
    linkedSubagents.filter((sub) => sub.status.toLowerCase() === "running").length;

  return {
    missions: missionItems,
    standaloneSwarms,
    subagents: linkedSubagents,
    unattachedClarifications,
    unattachedApprovals,
    totalWorkCount,
    activeWorkCount,
    pendingInputCount: uniqueInputIds.size,
  };
}

export interface LinkedWorkRailProps {
  open: boolean;
  isMobile: boolean;
  summary: LinkedWorkSummary;
  onClose: () => void;
  onOpenMission: (missionId: string) => void;
  onOpenSwarmBoard: (swarmId?: string) => void;
  onInspectSubagent: (subagentId: string) => void;
  onOpenThread: (threadId: string) => void;
  onStopMission: (missionId: string) => Promise<void>;
  onStopSwarm: (swarmId: string) => Promise<void>;
  onDecideApproval: (approvalId: string, payload: ApprovalDecisionPayload) => Promise<void>;
  onAnswerClarification: (
    clarificationId: string,
    payload: { answer?: string; remember?: boolean; dismissed?: boolean }
  ) => Promise<void>;
  onPromoteToMission?: () => void;
}

export const LinkedWorkRail: React.FC<LinkedWorkRailProps> = ({
  open,
  isMobile,
  summary,
  onClose,
  onOpenMission,
  onOpenSwarmBoard,
  onInspectSubagent,
  onOpenThread,
  onStopMission,
  onStopSwarm,
  onDecideApproval,
  onAnswerClarification,
  onPromoteToMission,
}) => {
  const [stoppingId, setStoppingId] = useState<string | null>(null);

  const hasUnattachedInputs =
    summary.unattachedClarifications.length > 0 || summary.unattachedApprovals.length > 0;
  const isEmpty = summary.totalWorkCount === 0 && !hasUnattachedInputs;

  const activeSubagentCount = useMemo(
    () => summary.subagents.filter((s) => s.status.toLowerCase() === "running").length,
    [summary.subagents]
  );

  if (!open) return null;

  const renderMissionCard = (item: LinkedMissionItem) => {
    const { mission, swarm, pendingClarifications, pendingApprovals, needsInput, isActive } = item;
    const tone = missionStatusTone(mission.status);
    const inputCount = pendingClarifications.length + pendingApprovals.length;
    const isPaused =
      mission.status === "paused_budget" || mission.status === "interrupted";
    const isDone = !isActive && !needsInput;

    const progressBits: string[] = [];
    if (mission.step_count > 0) {
      progressBits.push(`${mission.completed_step_count}/${mission.step_count} steps`);
    }
    if (swarm && swarm.workers.length > 0) {
      const working = swarm.workers.filter((w) => w.status.toLowerCase() === "working").length;
      progressBits.push(
        working > 0
          ? `${working}/${swarm.workers.length} workers active`
          : `${swarm.workers.length} ${swarm.workers.length === 1 ? "worker" : "workers"}`
      );
    }
    if (mission.usage.tool_calls > 0) {
      progressBits.push(
        `${mission.usage.tool_calls} ${mission.usage.tool_calls === 1 ? "action" : "actions"}`
      );
    }
    const elapsed = formatDurationShort(mission.usage.elapsed_active_ms);
    if (elapsed) progressBits.push(elapsed);

    const liveNote =
      mission.pause_reason?.trim() ||
      mission.error?.trim() ||
      mission.summary?.trim() ||
      swarm?.workers.find((w) => w.status.toLowerCase() === "working" && w.last_summary)?.last_summary?.trim() ||
      null;

    return (
      <div
        key={mission.id}
        className={`lwr-card ${needsInput ? "is-needs-input" : ""} ${
          isActive && !needsInput ? "is-active" : ""
        } ${isDone ? "is-done" : ""}`}
      >
        <div className="lwr-card-top">
          <div className="lwr-card-badges">
            <span className={`lwr-status-chip tone-${tone}`}>
              <span className={`lwr-dot tone-${tone}`} aria-hidden="true" />
              <span>{formatMissionStatusLabel(mission.status)}</span>
            </span>
            <span className="lwr-mode-tag">
              {mission.mode === "swarm" ? "Swarm" : "Single"}
            </span>
          </div>
          {needsInput && (
            <span className="lwr-needs-input-pill">
              {inputCount > 0 ? `Needs Input (${inputCount})` : "Needs Input"}
            </span>
          )}
        </div>

        <h4 className="lwr-card-title" title={mission.title}>
          {mission.title}
        </h4>

        {liveNote && <p className="lwr-card-summary">{liveNote}</p>}

        {progressBits.length > 0 && (
          <div className="lwr-meta-row">{progressBits.join(" · ")}</div>
        )}

        {swarm && swarm.workers.length > 0 && (
          <div className="lwr-worker-list">
            {swarm.workers.slice(0, 6).map((worker) => {
              const wTone = workerStatusTone(worker.status);
              return (
                <button
                  key={worker.id}
                  type="button"
                  className="lwr-worker-row"
                  title={`Open @${worker.roster_name} worker thread`}
                  onClick={() => onOpenThread(worker.thread_id)}
                >
                  <div className="lwr-worker-main">
                    <div className="lwr-worker-head">
                      <span className={`lwr-dot tone-${wTone}`} aria-hidden="true" />
                      <span className="lwr-worker-name truncate">@{worker.roster_name}</span>
                      <span className="lwr-worker-status">{worker.status}</span>
                    </div>
                    {worker.last_summary && (
                      <span className="lwr-worker-summary truncate">
                        {worker.last_summary}
                      </span>
                    )}
                  </div>
                </button>
              );
            })}
          </div>
        )}

        {(pendingClarifications.length > 0 || pendingApprovals.length > 0) && (
          <div className="lwr-inline-slot">
            {pendingClarifications.map((c) => (
              <ClarificationCard
                key={c.id}
                item={c}
                variant="compact"
                onAnswer={onAnswerClarification}
                onJumpToThread={onOpenThread}
              />
            ))}
            {pendingApprovals.map((a) => (
              <ApprovalCard
                key={a.id}
                item={a}
                variant="compact"
                onDecide={onDecideApproval}
                onJumpToThread={onOpenThread}
              />
            ))}
          </div>
        )}

        <div className="lwr-card-actions">
          {isPaused ? (
            <button
              type="button"
              className="btn-primary btn-xs"
              onClick={() => onOpenMission(mission.id)}
            >
              Resolve Pause →
            </button>
          ) : isActive ? (
            <button
              type="button"
              className="btn-ghost btn-xs"
              disabled={stoppingId === mission.id}
              onClick={async () => {
                setStoppingId(mission.id);
                try {
                  await onStopMission(mission.id);
                } finally {
                  setStoppingId((cur) => (cur === mission.id ? null : cur));
                }
              }}
            >
              {stoppingId === mission.id ? "Stopping…" : "Stop"}
            </button>
          ) : null}
          <button
            type="button"
            className="btn-secondary btn-xs"
            onClick={() => onOpenMission(mission.id)}
          >
            Details ↗
          </button>
        </div>
      </div>
    );
  };

  const renderStandaloneSwarmCard = (item: LinkedStandaloneSwarmItem) => {
    const { swarm, pendingClarifications, pendingApprovals, needsInput, isActive } = item;
    const rawStatus = swarm.status.toLowerCase();
    const tone: "live" | "warn" | "ok" | "err" | "idle" =
      rawStatus === "active"
        ? "live"
        : rawStatus === "paused"
          ? "warn"
          : rawStatus === "completed"
            ? "ok"
            : rawStatus === "failed"
              ? "err"
              : "idle";
    const inputCount = pendingClarifications.length + pendingApprovals.length;

    return (
      <div
        key={swarm.id}
        className={`lwr-card ${needsInput ? "is-needs-input" : ""} ${
          isActive && !needsInput ? "is-active" : ""
        } ${!isActive && !needsInput ? "is-done" : ""}`}
      >
        <div className="lwr-card-top">
          <div className="lwr-card-badges">
            <span className={`lwr-status-chip tone-${tone}`}>
              <span className={`lwr-dot tone-${tone}`} aria-hidden="true" />
              <span style={{ textTransform: "capitalize" }}>{swarm.status}</span>
            </span>
            <span className="lwr-mode-tag">Swarm</span>
          </div>
          {needsInput && (
            <span className="lwr-needs-input-pill">
              {inputCount > 0 ? `Needs Input (${inputCount})` : "Needs Input"}
            </span>
          )}
        </div>

        <h4 className="lwr-card-title" title={swarm.title}>
          {swarm.title}
        </h4>

        <div className="lwr-meta-row">
          {swarm.workers.length} {swarm.workers.length === 1 ? "worker" : "workers"} ·{" "}
          {swarm.message_count} {swarm.message_count === 1 ? "post" : "posts"}
        </div>

        {swarm.workers.length > 0 && (
          <div className="lwr-worker-list">
            {swarm.workers.slice(0, 6).map((worker) => {
              const wTone = workerStatusTone(worker.status);
              return (
                <button
                  key={worker.id}
                  type="button"
                  className="lwr-worker-row"
                  title={`Open @${worker.roster_name} worker thread`}
                  onClick={() => onOpenThread(worker.thread_id)}
                >
                  <div className="lwr-worker-main">
                    <div className="lwr-worker-head">
                      <span className={`lwr-dot tone-${wTone}`} aria-hidden="true" />
                      <span className="lwr-worker-name truncate">@{worker.roster_name}</span>
                      <span className="lwr-worker-status">{worker.status}</span>
                    </div>
                    {worker.last_summary && (
                      <span className="lwr-worker-summary truncate">
                        {worker.last_summary}
                      </span>
                    )}
                  </div>
                </button>
              );
            })}
          </div>
        )}

        {(pendingClarifications.length > 0 || pendingApprovals.length > 0) && (
          <div className="lwr-inline-slot">
            {pendingClarifications.map((c) => (
              <ClarificationCard
                key={c.id}
                item={c}
                variant="compact"
                onAnswer={onAnswerClarification}
                onJumpToThread={onOpenThread}
              />
            ))}
            {pendingApprovals.map((a) => (
              <ApprovalCard
                key={a.id}
                item={a}
                variant="compact"
                onDecide={onDecideApproval}
                onJumpToThread={onOpenThread}
              />
            ))}
          </div>
        )}

        <div className="lwr-card-actions">
          {isActive && (
            <button
              type="button"
              className="btn-ghost btn-xs"
              disabled={stoppingId === swarm.id}
              onClick={async () => {
                setStoppingId(swarm.id);
                try {
                  await onStopSwarm(swarm.id);
                } finally {
                  setStoppingId((cur) => (cur === swarm.id ? null : cur));
                }
              }}
            >
              {stoppingId === swarm.id ? "Stopping…" : "Stop"}
            </button>
          )}
          <button
            type="button"
            className="btn-secondary btn-xs"
            onClick={() => onOpenSwarmBoard(swarm.id)}
          >
            Swarm Board ↗
          </button>
        </div>
      </div>
    );
  };

  const railContent = (
    <aside
      className={`lwr-rail ${isMobile ? "is-mobile-drawer" : ""}`}
      aria-label="Linked work command rail"
    >
      <div className="lwr-header">
        <div className="lwr-header-left">
          <span className="lwr-title">Linked Work</span>
          {summary.totalWorkCount > 0 && (
            <span className="lwr-count-pill">{summary.totalWorkCount}</span>
          )}
          {summary.pendingInputCount > 0 && (
            <span className="mc-work-input-badge">
              {summary.pendingInputCount} Input
            </span>
          )}
        </div>
        <button
          type="button"
          className="lwr-close-btn"
          onClick={onClose}
          title="Collapse Linked Work rail"
          aria-label="Collapse Linked Work rail"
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
            aria-hidden="true"
          >
            <line x1="18" y1="6" x2="6" y2="18" />
            <line x1="6" y1="6" x2="18" y2="18" />
          </svg>
        </button>
      </div>

      <div className="lwr-scroll">
        {isEmpty ? (
          <div className="lwr-empty">
            <p className="lwr-empty-title">No linked background work yet</p>
            <p className="lwr-empty-desc">
              Missions, Swarms, and Subagents spawned from this thread will track live here
              with inline approvals and choice cards.
            </p>
            {onPromoteToMission && (
              <button
                type="button"
                className="btn-secondary btn-xs"
                onClick={onPromoteToMission}
              >
                Promote to Mission
              </button>
            )}
          </div>
        ) : (
          <>
            {hasUnattachedInputs && (
              <section className="lwr-section" aria-label="Pending inputs for this thread">
                <div className="lwr-section-head">
                  <span className="lwr-section-label is-warn">Needs Input</span>
                </div>
                <div className="lwr-inline-slot">
                  {summary.unattachedClarifications.map((c) => (
                    <ClarificationCard
                      key={c.id}
                      item={c}
                      variant="compact"
                      onAnswer={onAnswerClarification}
                      onJumpToThread={onOpenThread}
                    />
                  ))}
                  {summary.unattachedApprovals.map((a) => (
                    <ApprovalCard
                      key={a.id}
                      item={a}
                      variant="compact"
                      onDecide={onDecideApproval}
                      onJumpToThread={onOpenThread}
                    />
                  ))}
                </div>
              </section>
            )}

            {(summary.missions.length > 0 || summary.standaloneSwarms.length > 0) && (
              <section className="lwr-section" aria-label="Linked missions and swarms">
                <div className="lwr-section-head">
                  <span className="lwr-section-label">
                    Missions &amp; Swarms (
                    {summary.missions.length + summary.standaloneSwarms.length})
                  </span>
                </div>
                {summary.missions.map(renderMissionCard)}
                {summary.standaloneSwarms.map(renderStandaloneSwarmCard)}
              </section>
            )}

            {summary.subagents.length > 0 && (
              <section className="lwr-section" aria-label="Linked subagents">
                <div className="lwr-section-head">
                  <span className="lwr-section-label">
                    Subagents ({summary.subagents.length}
                    {activeSubagentCount > 0 ? ` · ${activeSubagentCount} live` : ""})
                  </span>
                </div>
                {summary.subagents.map((sub) => {
                  const sTone = subagentStatusTone(sub.status);
                  const runningTool = sub.tool_calls
                    .slice()
                    .reverse()
                    .find((tc) => tc.status === "running");
                  const toolCount = Math.max(sub.total_tool_calls || 0, sub.tool_calls.length);
                  const dur = formatDurationShort(sub.duration_ms);
                  return (
                    <button
                      key={sub.id}
                      type="button"
                      className="lwr-subagent-card"
                      onClick={() => onInspectSubagent(sub.id)}
                      title={`Inspect ${sub.display_name || sub.name}`}
                    >
                      <div className="lwr-subagent-head">
                        <span className="lwr-subagent-name truncate">
                          <span className={`lwr-dot tone-${sTone}`} aria-hidden="true" />
                          <span className="truncate">{sub.display_name || sub.name}</span>
                        </span>
                        <span className="lwr-mode-tag" style={{ textTransform: "capitalize" }}>
                          {sub.status}
                        </span>
                      </div>
                      <div className="lwr-meta-row truncate">
                        {runningTool
                          ? `Running ${runningTool.tool_name}…`
                          : sub.description ||
                            `${toolCount} ${toolCount === 1 ? "tool" : "tools"}${
                              dur ? ` · ${dur}` : ""
                            }`}
                      </div>
                    </button>
                  );
                })}
              </section>
            )}
          </>
        )}
      </div>
    </aside>
  );

  if (isMobile) {
    return (
      <>
        <div className="lwr-backdrop" onClick={onClose} aria-hidden="true" />
        {railContent}
      </>
    );
  }

  return railContent;
};
