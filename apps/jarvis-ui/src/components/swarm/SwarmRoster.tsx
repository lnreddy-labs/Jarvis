import React, { useMemo, useState } from "react";
import type { ApprovalDecisionPayload } from "../../lib/client";
import type { ApprovalRecord, SwarmRecord, SwarmWorkerRecord } from "../../types/jarvis";
import { FolderIcon } from "./SwarmPrimitives";
import {
  formatWorkerCompactStatus,
  normalizeWorkerStatus,
  summarizeApprovalDetail,
  type NormalizedSwarmStatus,
  type NormalizedWorkerStatus,
  type StageView,
  type SwarmKpis,
} from "./types";

export interface SwarmRosterRailProps {
  activeSwarm: SwarmRecord;
  activeSwarmNormStatus: NormalizedSwarmStatus;
  folderBasename: string;
  goalExpanded: boolean;
  stageView: StageView;
  kpis: SwarmKpis;
  pendingApprovalThreadIds: Set<string>;
  removingWorkerId: string | null;
  onToggleGoalExpanded: () => void;
  onSelectStageView: (view: StageView) => void;
  onOpenThread: (threadId: string) => void;
  onOpenAddWorker: () => void;
  onRemoveWorker: (worker: SwarmWorkerRecord) => void;
}

interface GroupedWorkerEntry {
  worker: SwarmWorkerRecord;
  wStatus: NormalizedWorkerStatus;
}

export const SwarmRosterRail: React.FC<SwarmRosterRailProps> = ({
  activeSwarm,
  activeSwarmNormStatus,
  folderBasename,
  goalExpanded,
  stageView,
  kpis,
  pendingApprovalThreadIds,
  removingWorkerId,
  onToggleGoalExpanded,
  onSelectStageView,
  onOpenThread,
  onOpenAddWorker,
  onRemoveWorker,
}) => {
  const [doneCollapsed, setDoneCollapsed] = useState(false);
  const [confirmRemoveId, setConfirmRemoveId] = useState<string | null>(null);

  const groupedWorkers = useMemo(() => {
    const active: GroupedWorkerEntry[] = [];
    const waiting: GroupedWorkerEntry[] = [];
    const finished: GroupedWorkerEntry[] = [];
    for (const worker of activeSwarm.workers) {
      const rawStatus = normalizeWorkerStatus(worker.status);
      const hasPendingApproval = pendingApprovalThreadIds.has(worker.thread_id);
      const wStatus: NormalizedWorkerStatus = hasPendingApproval ? "blocked" : rawStatus;
      if (wStatus === "working" || wStatus === "blocked") {
        active.push({ worker, wStatus });
      } else if (wStatus === "waiting") {
        waiting.push({ worker, wStatus });
      } else {
        finished.push({ worker, wStatus });
      }
    }
    return { active, waiting, finished };
  }, [activeSwarm.workers, pendingApprovalThreadIds]);

  const renderWorkerRow = ({ worker, wStatus }: GroupedWorkerEntry) => {
    const isSelected = stageView.kind === "worker" && stageView.workerId === worker.id;
    const isWorktree = worker.workspace_mode === "worktree";
    const subtitle = worker.role?.trim() || worker.agent_id;
    const canRemove = wStatus === "stopped" || wStatus === "done" || wStatus === "error";
    const isRemoving = removingWorkerId === worker.id;
    const isConfirming = confirmRemoveId === worker.id;

    return (
      <div
        key={worker.id}
        role="button"
        tabIndex={0}
        className={`swarm-roster-row is-worker status-${wStatus} ${
          isSelected ? "is-active" : ""
        }`}
        onClick={() => {
          setConfirmRemoveId(null);
          onSelectStageView({ kind: "worker", workerId: worker.id });
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            setConfirmRemoveId(null);
            onSelectStageView({ kind: "worker", workerId: worker.id });
          }
        }}
      >
        <div className="swarm-roster-row-top">
          <div className="swarm-roster-row-name">
            <span className={`swarm-dot status-${wStatus}`} />
            <span className="swarm-roster-badge">@{worker.roster_name}</span>
          </div>
          <div className="swarm-roster-row-right">
            {canRemove && isConfirming ? (
              <span
                className="swarm-remove-confirm"
                onClick={(e) => e.stopPropagation()}
              >
                <button
                  type="button"
                  className="swarm-remove-confirm-btn"
                  disabled={Boolean(removingWorkerId)}
                  onClick={() => {
                    setConfirmRemoveId(null);
                    onRemoveWorker(worker);
                  }}
                >
                  {isRemoving ? "…" : "Remove"}
                </button>
                <button
                  type="button"
                  className="swarm-remove-cancel-btn"
                  disabled={Boolean(removingWorkerId)}
                  onClick={() => setConfirmRemoveId(null)}
                  aria-label="Cancel remove"
                >
                  ✕
                </button>
              </span>
            ) : (
              <>
                <span
                  className={`swarm-compact-badge status-${wStatus}${
                    wStatus === "blocked" ? " is-pulsing" : ""
                  }`}
                >
                  {formatWorkerCompactStatus(wStatus)}
                </span>
                {canRemove && (
                  <button
                    type="button"
                    className="swarm-row-remove-btn"
                    disabled={Boolean(removingWorkerId)}
                    title={`Remove @${worker.roster_name}`}
                    aria-label={`Remove @${worker.roster_name}`}
                    onClick={(e) => {
                      e.stopPropagation();
                      setConfirmRemoveId(worker.id);
                    }}
                  >
                    ×
                  </button>
                )}
              </>
            )}
          </div>
        </div>
        <div className="swarm-roster-row-sub">
          <span className="swarm-roster-role truncate" title={subtitle}>
            {subtitle}
          </span>
          {isWorktree && (
            <span
              className="swarm-wt-badge"
              title={worker.worktree_path || "Isolated git worktree"}
            >
              wt
            </span>
          )}
        </div>
      </div>
    );
  };

  return (
    <aside className="swarm-rail" aria-label="Swarm Navigation and Roster">
      {/* Collapsible Goal Summary Card */}
      <button
        type="button"
        className={`swarm-rail-goal ${goalExpanded ? "is-expanded" : ""}`}
        onClick={onToggleGoalExpanded}
        aria-expanded={goalExpanded}
        title={goalExpanded ? "Click to collapse goal" : "Click to expand full goal"}
      >
        <div className="swarm-rail-goal-meta">
          <span className={`swarm-status-pill status-${activeSwarmNormStatus}`}>
            <span className={`swarm-dot status-${activeSwarmNormStatus}`} />
            {activeSwarmNormStatus}
          </span>
          {folderBasename && (
            <span className="swarm-rail-cwd" title={activeSwarm.working_directory ?? undefined}>
              <FolderIcon />
              <span className="truncate">{folderBasename}</span>
            </span>
          )}
        </div>
        <p className={`swarm-rail-goal-text ${goalExpanded ? "is-expanded" : ""}`}>
          {activeSwarm.goal}
        </p>
      </button>

      {/* Primary Nav Rows: # Shared Board & Graph */}
      <div className="swarm-rail-nav">
        <button
          type="button"
          className={`swarm-nav-item ${stageView.kind === "board" ? "is-active" : ""}`}
          onClick={() => onSelectStageView({ kind: "board" })}
        >
          <span className="swarm-nav-hash" aria-hidden="true">
            #
          </span>
          <span className="swarm-nav-label">Shared Board</span>
          <span className="swarm-nav-pill">{kpis.messages}</span>
        </button>
        <button
          type="button"
          className={`swarm-nav-item ${stageView.kind === "graph" ? "is-active" : ""}`}
          onClick={() => onSelectStageView({ kind: "graph" })}
        >
          <span className="swarm-nav-hash" aria-hidden="true">
            ◎
          </span>
          <span className="swarm-nav-label">Graph</span>
          <span className="swarm-nav-pill">{activeSwarm.workers.length + 1}</span>
        </button>
      </div>

      {/* Slim Roster List */}
      <div className="swarm-rail-section-head">
        <span>Roster</span>
        <span className="swarm-pane-count">{activeSwarm.workers.length + 1}</span>
      </div>

      <div className="swarm-rail-roster">
        {/* @coordinator slim row */}
        <div
          role="button"
          tabIndex={0}
          className={`swarm-roster-row is-coordinator ${
            stageView.kind === "coordinator" ? "is-active" : ""
          }`}
          onClick={() => onSelectStageView({ kind: "coordinator" })}
          onKeyDown={(e) => {
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              onSelectStageView({ kind: "coordinator" });
            }
          }}
        >
          <div className="swarm-roster-row-top">
            <div className="swarm-roster-row-name">
              <span className={`swarm-dot status-${activeSwarmNormStatus}`} />
              <span className="swarm-roster-badge is-coordinator">@coordinator</span>
            </div>
            <div className="swarm-roster-row-right">
              {activeSwarm.coordinator_thread_id &&
              pendingApprovalThreadIds.has(activeSwarm.coordinator_thread_id) ? (
                <span className="swarm-compact-badge status-blocked is-pulsing">Approval</span>
              ) : (
                <span className="swarm-lead-tag">lead</span>
              )}
              {activeSwarm.coordinator_thread_id && (
                <button
                  type="button"
                  className="swarm-row-ext-btn"
                  title="Open Coordinator in Chat"
                  aria-label="Open Coordinator in Chat"
                  onClick={(e) => {
                    e.stopPropagation();
                    onOpenThread(activeSwarm.coordinator_thread_id!);
                  }}
                >
                  ↗
                </button>
              )}
            </div>
          </div>
        </div>

        {/* Active (working / blocked) workers */}
        {groupedWorkers.active.length > 0 && (
          <div className="swarm-roster-group">
            <div className="swarm-roster-group-head">
              <span>Active</span>
              <span className="swarm-roster-group-count">{groupedWorkers.active.length}</span>
            </div>
            {groupedWorkers.active.map(renderWorkerRow)}
          </div>
        )}

        {/* Waiting workers */}
        {groupedWorkers.waiting.length > 0 && (
          <div className="swarm-roster-group">
            <div className="swarm-roster-group-head">
              <span>Waiting</span>
              <span className="swarm-roster-group-count">{groupedWorkers.waiting.length}</span>
            </div>
            {groupedWorkers.waiting.map(renderWorkerRow)}
          </div>
        )}

        {/* Collapsible Done / Stopped / Error workers */}
        {groupedWorkers.finished.length > 0 && (
          <div className="swarm-roster-group">
            <button
              type="button"
              className="swarm-roster-group-toggle"
              aria-expanded={!doneCollapsed}
              onClick={() => setDoneCollapsed((prev) => !prev)}
            >
              <span className="swarm-roster-group-caret" aria-hidden="true">
                {doneCollapsed ? "▸" : "▾"}
              </span>
              <span>Done / Stopped</span>
              <span className="swarm-roster-group-count">{groupedWorkers.finished.length}</span>
            </button>
            {!doneCollapsed && groupedWorkers.finished.map(renderWorkerRow)}
          </div>
        )}

        {activeSwarm.workers.length === 0 && (
          <div className="swarm-rail-empty">
            No workers recruited yet. Coordinator can auto-plan or add one below.
          </div>
        )}
      </div>

      {/* Pinned Bottom "+ Add Worker" button */}
      <div className="swarm-rail-footer">
        <button type="button" className="swarm-add-worker-trigger" onClick={onOpenAddWorker}>
          + Add Worker
        </button>
      </div>
    </aside>
  );
};

export interface SwarmRosterStripProps {
  activeSwarm: SwarmRecord;
  activeSwarmNormStatus: NormalizedSwarmStatus;
  stageView: StageView;
  kpis: SwarmKpis;
  pendingApprovalThreadIds: Set<string>;
  onSelectStageView: (view: StageView) => void;
  onOpenAddWorker: () => void;
}

export const SwarmRosterStrip: React.FC<SwarmRosterStripProps> = ({
  activeSwarm,
  activeSwarmNormStatus,
  stageView,
  kpis,
  pendingApprovalThreadIds,
  onSelectStageView,
  onOpenAddWorker,
}) => (
  <div className="swarm-roster-strip" role="navigation" aria-label="Swarm Roster">
    <div className="swarm-roster-strip-scroll">
      <button
        type="button"
        className={`swarm-roster-pill is-board ${stageView.kind === "board" ? "is-active" : ""}`}
        onClick={() => onSelectStageView({ kind: "board" })}
      >
        <span className="swarm-roster-pill-hash" aria-hidden="true">
          #
        </span>
        <span>Shared Board</span>
        <span className="swarm-roster-pill-count">{kpis.messages}</span>
      </button>

      <button
        type="button"
        className={`swarm-roster-pill is-graph ${stageView.kind === "graph" ? "is-active" : ""}`}
        onClick={() => onSelectStageView({ kind: "graph" })}
        title="Mentions Graph & Timeline Replay"
      >
        <span className="swarm-roster-pill-hash" aria-hidden="true">
          ◎
        </span>
        <span>Graph</span>
      </button>

      <span className="swarm-roster-strip-sep" aria-hidden="true" />

      <button
        type="button"
        className={`swarm-roster-pill is-coordinator ${
          stageView.kind === "coordinator" ? "is-active" : ""
        }`}
        onClick={() => onSelectStageView({ kind: "coordinator" })}
        title="Inspect @coordinator thread"
      >
        <span className={`swarm-dot status-${activeSwarmNormStatus}`} />
        <span className="swarm-roster-pill-handle">@coordinator</span>
        {activeSwarm.coordinator_thread_id &&
        pendingApprovalThreadIds.has(activeSwarm.coordinator_thread_id) ? (
          <span className="swarm-compact-badge status-blocked is-pulsing">Approval</span>
        ) : (
          <span className="swarm-lead-tag">LEAD</span>
        )}
      </button>

      {activeSwarm.workers.map((worker) => {
        const rawStatus = normalizeWorkerStatus(worker.status);
        const hasPendingApproval = pendingApprovalThreadIds.has(worker.thread_id);
        const wStatus = hasPendingApproval ? "blocked" : rawStatus;
        const isSelected = stageView.kind === "worker" && stageView.workerId === worker.id;
        const isWorktree = worker.workspace_mode === "worktree";
        const titleParts = [
          `@${worker.roster_name}`,
          worker.role?.trim() || worker.agent_id,
          formatWorkerCompactStatus(wStatus),
        ];
        return (
          <button
            key={worker.id}
            type="button"
            className={`swarm-roster-pill status-${wStatus} ${isSelected ? "is-active" : ""}`}
            onClick={() => onSelectStageView({ kind: "worker", workerId: worker.id })}
            title={titleParts.join(" · ")}
          >
            <span className={`swarm-dot status-${wStatus}`} />
            <span className="swarm-roster-pill-handle">@{worker.roster_name}</span>
            {(wStatus === "working" || wStatus === "blocked" || wStatus === "error") && (
              <span
                className={`swarm-compact-badge status-${wStatus}${
                  wStatus === "blocked" ? " is-pulsing" : ""
                }`}
              >
                {formatWorkerCompactStatus(wStatus)}
              </span>
            )}
            {isWorktree && (
              <span
                className="swarm-wt-badge"
                title={worker.worktree_path || "Isolated git worktree"}
              >
                wt
              </span>
            )}
          </button>
        );
      })}
    </div>

    <button
      type="button"
      className="swarm-roster-add-pill"
      onClick={onOpenAddWorker}
      title="Recruit another worker into this swarm"
    >
      + Worker
    </button>
  </div>
);

export interface SwarmApprovalsBannerProps {
  pendingApprovals: ApprovalRecord[];
  rosterNameByThreadId: Map<string, string>;
  decidingApprovalId: string | null;
  onMentionClick: (mention: string) => void;
  onOpenApprovals?: () => void;
  onDecideApproval: (approval: ApprovalRecord, payload: ApprovalDecisionPayload) => void;
}

export const SwarmApprovalsBanner: React.FC<SwarmApprovalsBannerProps> = ({
  pendingApprovals,
  rosterNameByThreadId,
  decidingApprovalId,
  onMentionClick,
  onOpenApprovals,
  onDecideApproval,
}) => {
  if (pendingApprovals.length === 0) return null;

  return (
    <div
      className="swarm-approvals-banner"
      role="region"
      aria-label="Swarm worker approvals required"
    >
      <div className="swarm-approvals-banner-head">
        <span className="swarm-dot status-blocked" aria-hidden="true" />
        <span className="swarm-approvals-banner-title">
          Approval Required ({pendingApprovals.length})
        </span>
      </div>
      <div className="swarm-approvals-list">
        {pendingApprovals.map((approval) => {
          const targetRoster = rosterNameByThreadId.get(approval.thread_id) ?? approval.agent_id;
          const busy = decidingApprovalId === approval.id;
          const detailText = summarizeApprovalDetail(approval);
          return (
            <div key={approval.id} className="swarm-approval-row">
              <div className="swarm-approval-info">
                <button
                  type="button"
                  className="swarm-approval-worker"
                  onClick={() => onMentionClick(targetRoster)}
                  title={`Inspect @${targetRoster}`}
                >
                  @{targetRoster}
                </button>
                <code className="swarm-approval-tool">{approval.tool_name}</code>
                <span className="swarm-approval-summary truncate" title={detailText}>
                  {detailText}
                </span>
              </div>
              <div className="swarm-approval-actions">
                {onOpenApprovals ? (
                  <button
                    type="button"
                    className="swarm-approval-btn is-approve"
                    onClick={onOpenApprovals}
                  >
                    Review in Activity →
                  </button>
                ) : (
                  <>
                    <button
                      type="button"
                      className="swarm-approval-btn is-approve"
                      disabled={Boolean(decidingApprovalId)}
                      onClick={() =>
                        onDecideApproval(approval, {
                          approved: true,
                          scope: "once",
                        })
                      }
                    >
                      {busy ? "…" : "Approve Once"}
                    </button>
                    <button
                      type="button"
                      className="swarm-approval-btn is-session"
                      disabled={Boolean(decidingApprovalId)}
                      onClick={() =>
                        onDecideApproval(approval, {
                          approved: true,
                          scope: "session",
                        })
                      }
                    >
                      Allow Session
                    </button>
                    <button
                      type="button"
                      className="swarm-approval-btn is-deny"
                      disabled={Boolean(decidingApprovalId)}
                      onClick={() =>
                        onDecideApproval(approval, {
                          approved: false,
                          note: "Denied from Swarm Board",
                        })
                      }
                    >
                      Deny
                    </button>
                  </>
                )}
              </div>
            </div>
          );
        })}
      </div>
    </div>
  );
};
