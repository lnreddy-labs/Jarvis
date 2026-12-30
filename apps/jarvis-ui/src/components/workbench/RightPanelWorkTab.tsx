import React from "react";
import type { ApprovalDecisionPayload } from "../../lib/client";
import {
  LinkedWorkRail,
  computeLinkedWorkForThread,
  type LinkedWorkSummary,
} from "../../surfaces/chat/LinkedWorkRail";
import type {
  ApprovalRecord,
  BusEvent,
  ClarificationRecord,
  MissionRecord,
  RunRecord,
  StandingRule,
  SubagentRunRecord,
  SwarmRecord,
  ThreadRecord,
  ThreadRightPanelState,
} from "../../types/jarvis";
import { ApprovalQueue } from "../ApprovalQueue";
import { EventStream } from "../EventStream";
import { SubagentMonitor } from "../SubagentMonitor";

export interface ThreadWorkMetrics {
  linkedWork: LinkedWorkSummary;
  linkedWorkerThreadIds: string[];
  threadRuns: RunRecord[];
  threadEventsCount: number;
  threadDirectPendingApprovals: ApprovalRecord[];
  activeWorkBadgeCount: number;
  pendingWorkInputCount: number;
  activeSubagentObj: string | null;
}

export function deriveThreadWorkMetrics(params: {
  threadId: string | null;
  activeThread: ThreadRecord | null;
  selectedSubagentId: string | null;
  approvals: ApprovalRecord[];
  clarifications: ClarificationRecord[];
  runs: RunRecord[];
  events: BusEvent[];
  subagents: SubagentRunRecord[];
  missions: MissionRecord[];
  swarms: SwarmRecord[];
}): ThreadWorkMetrics {
  const {
    threadId,
    activeThread,
    selectedSubagentId,
    approvals,
    clarifications,
    runs,
    events,
    subagents,
    missions,
    swarms,
  } = params;

  const pendingApprovals = approvals.filter((a) => a.status === "pending");
  const pendingClarifications = clarifications.filter((c) => c.status === "pending");

  const linkedWork = computeLinkedWorkForThread({
    thread: activeThread,
    missions,
    swarms,
    subagents,
    runs,
    pendingApprovals,
    pendingClarifications,
  });

  const workerIds = new Set<string>();
  for (const m of linkedWork.missions) {
    if (m.mission.coordinator_thread_id) workerIds.add(m.mission.coordinator_thread_id);
    for (const w of m.swarm?.workers ?? []) {
      if (w.thread_id) workerIds.add(w.thread_id);
    }
  }
  for (const s of linkedWork.standaloneSwarms) {
    for (const w of s.swarm.workers) {
      if (w.thread_id) workerIds.add(w.thread_id);
    }
  }
  const linkedWorkerThreadIds = Array.from(workerIds);

  const threadRuns = (threadId ? runs.filter((r) => r.thread_id === threadId) : []).slice(0, 12);
  const threadEventsCount = threadId
    ? (() => {
        const scopeSet = new Set<string>([threadId, ...linkedWorkerThreadIds]);
        return events.filter((e) => Boolean(e.thread_id && scopeSet.has(e.thread_id))).length;
      })()
    : 0;

  const threadDirectPendingApprovals = pendingApprovals.filter(
    (a) => Boolean(threadId) && (a.thread_id === threadId || a.parent_thread_id === threadId)
  );

  const activeRuns = threadRuns.filter((r) =>
    ["running", "waiting_approval", "waiting_input", "waiting_auth"].includes(r.status)
  ).length;
  const activeWorkBadgeCount = linkedWork.activeWorkCount + activeRuns;
  const pendingWorkInputCount =
    linkedWork.pendingInputCount + threadDirectPendingApprovals.length;

  // Strictly validate subagent drill-down against THIS thread's subagents (fixes cross-thread leak!)
  const activeSubagentObj =
    selectedSubagentId && linkedWork.subagents.some((s) => s.id === selectedSubagentId)
      ? selectedSubagentId
      : null;

  return {
    linkedWork,
    linkedWorkerThreadIds,
    threadRuns,
    threadEventsCount,
    threadDirectPendingApprovals,
    activeWorkBadgeCount,
    pendingWorkInputCount,
    activeSubagentObj,
  };
}

export interface RightPanelWorkTabProps {
  threadId: string | null;
  activeThread: ThreadRecord | null;
  threads: ThreadRecord[];
  isMobile: boolean;
  linkedWork: LinkedWorkSummary;
  linkedWorkerThreadIds: string[];
  threadRuns: RunRecord[];
  threadEventsCount: number;
  threadDirectPendingApprovals: ApprovalRecord[];
  activeSubagentObj: string | null;
  showRawEvents: boolean;
  rules: StandingRule[];
  runs: RunRecord[];
  events: BusEvent[];
  subagentStreamingById: Record<string, string>;
  subagentReasoningById: Record<string, string>;
  onPatchState: (patch: Partial<ThreadRightPanelState>) => void;
  onClose: () => void;
  onSelectSubagent: (id: string | null) => void;
  onExpandSubagentMonitor: (id: string) => void;
  onDecideApproval: (approvalId: string, payload: ApprovalDecisionPayload) => Promise<void>;
  onAnswerClarification: (
    clarificationId: string,
    payload: { answer?: string; remember?: boolean; dismissed?: boolean }
  ) => Promise<void>;
  onOpenApprovals?: () => void;
  onOpenMission: (missionId: string) => void;
  onOpenSwarmBoard: (swarmId?: string) => void;
  onStopMission: (missionId: string) => Promise<void>;
  onStopSwarm: (swarmId: string) => Promise<void>;
  onRevokeRule: (ruleId: string) => Promise<void>;
  onOpenThread: (threadId: string) => void;
  onCancelRun: (runId: string, threadId?: string) => Promise<void>;
  onReplayRun: (runId: string) => Promise<void>;
}

export const RightPanelWorkTab: React.FC<RightPanelWorkTabProps> = ({
  threadId,
  activeThread,
  threads,
  isMobile,
  linkedWork,
  linkedWorkerThreadIds,
  threadRuns,
  threadEventsCount,
  threadDirectPendingApprovals,
  activeSubagentObj,
  showRawEvents,
  rules,
  runs,
  events,
  subagentStreamingById,
  subagentReasoningById,
  onPatchState,
  onClose,
  onSelectSubagent,
  onExpandSubagentMonitor,
  onDecideApproval,
  onAnswerClarification,
  onOpenApprovals,
  onOpenMission,
  onOpenSwarmBoard,
  onStopMission,
  onStopSwarm,
  onRevokeRule,
  onOpenThread,
  onCancelRun,
  onReplayRun,
}) => {
  return (
    <div className="rp-body rp-tasks-wrap">
      {activeSubagentObj ? (
        <div className="rp-subagent-drill">
          <div className="rp-subbar">
            <button
              type="button"
              className="rp-back-btn"
              onClick={() => {
                onPatchState({ selectedSubagentId: null });
                onSelectSubagent(null);
              }}
            >
              ← Thread work
            </button>
            <button
              type="button"
              className="rp-mini-btn"
              onClick={() => onExpandSubagentMonitor(activeSubagentObj)}
            >
              Full monitor ↗
            </button>
          </div>
          <div className="rp-scroll-list">
            <SubagentMonitor
              mode="drawer"
              subagents={linkedWork.subagents}
              threads={threads}
              activeThreadId={threadId}
              selectedSubagentId={activeSubagentObj}
              streamingById={subagentStreamingById}
              reasoningById={subagentReasoningById}
              onSelectSubagent={(id) => {
                onPatchState({ selectedSubagentId: id });
                onSelectSubagent(id);
              }}
              onOpenThread={onOpenThread}
              onExpandFullMonitor={onExpandSubagentMonitor}
            />
          </div>
        </div>
      ) : (
        <div className="rp-scroll-list rp-tasks-sections">
          {/* Direct thread pending approvals pointer */}
          {threadDirectPendingApprovals.length > 0 && (
            <div className="rp-task-section">
              <div className="rp-task-section-head">
                <span>Pending Approvals ({threadDirectPendingApprovals.length})</span>
                {onOpenApprovals && (
                  <button type="button" className="rp-link-btn" onClick={onOpenApprovals}>
                    Review in Activity →
                  </button>
                )}
              </div>
              {onOpenApprovals ? (
                <div className="rp-empty-inline">
                  Waiting on <code>{threadDirectPendingApprovals[0].tool_name}</code> — approve
                  inline in Chat or open Activity.
                </div>
              ) : (
                <ApprovalQueue
                  approvals={threadDirectPendingApprovals}
                  rules={rules}
                  onDecide={onDecideApproval}
                  onRevokeRule={onRevokeRule}
                  onOpenThread={onOpenThread}
                />
              )}
            </div>
          )}

          {/* Unified Linked Missions, Swarms, Subagents & Child Inputs */}
          <LinkedWorkRail
            open
            embedded
            isMobile={isMobile}
            summary={linkedWork}
            onClose={onClose}
            onOpenMission={onOpenMission}
            onOpenSwarmBoard={onOpenSwarmBoard}
            onInspectSubagent={(subId) => {
              onPatchState({ selectedSubagentId: subId });
              onSelectSubagent(subId);
            }}
            onOpenThread={onOpenThread}
            onStopMission={onStopMission}
            onStopSwarm={onStopSwarm}
            onDecideApproval={onDecideApproval}
            onAnswerClarification={onAnswerClarification}
          />

          {/* Active & Recent Thread Runs */}
          <div className="rp-task-section">
            <div className="rp-task-section-head">
              <span>Thread Runs ({threadRuns.length})</span>
            </div>
            {threadRuns.length === 0 ? (
              <div className="rp-empty-inline">No execution runs in this thread yet.</div>
            ) : (
              <div className="rp-task-list">
                {threadRuns.map((run) => {
                  const isActive = [
                    "running",
                    "waiting_approval",
                    "waiting_input",
                    "waiting_auth",
                  ].includes(run.status);
                  const dotClass = isActive
                    ? run.status === "running"
                      ? "state-running"
                      : "state-warn"
                    : run.status === "failed"
                      ? "state-err"
                      : "state-ok";
                  return (
                    <div key={run.id} className="rp-run-row">
                      <span className={`state-dot ${dotClass}`} />
                      <div className="rp-task-card-body">
                        <span className="rp-task-card-title">
                          {run.status.replace(/_/g, " ")} · {run.trigger_source}
                        </span>
                        <span className="rp-task-card-sub">
                          {run.steps_taken} steps ·{" "}
                          {new Date(run.started_at).toLocaleTimeString([], {
                            hour: "2-digit",
                            minute: "2-digit",
                          })}
                        </span>
                      </div>
                      {isActive ? (
                        <button
                          type="button"
                          className="rp-mini-btn rp-mini-btn-danger"
                          onClick={() => void onCancelRun(run.id, run.thread_id)}
                        >
                          Stop
                        </button>
                      ) : (
                        <button
                          type="button"
                          className="rp-mini-btn"
                          onClick={() => void onReplayRun(run.id)}
                        >
                          Replay
                        </button>
                      )}
                    </div>
                  );
                })}
              </div>
            )}
          </div>

          {/* Collapsible Thread-Scoped Debug Event Log */}
          <div className="rp-task-section">
            <button
              type="button"
              className="rp-collapse-head"
              onClick={() => onPatchState({ showRawEvents: !showRawEvents })}
            >
              <span>{showRawEvents ? "▾" : "▸"} Thread Event Telemetry</span>
              <span className="muted">{threadEventsCount}</span>
            </button>
            {showRawEvents && (
              <EventStream
                events={events}
                runs={runs}
                activeThreadId={threadId}
                activeAgentId={activeThread?.agent_id ?? null}
                linkedThreadIds={linkedWorkerThreadIds}
                onReplayRun={onReplayRun}
              />
            )}
          </div>
        </div>
      )}
    </div>
  );
};
