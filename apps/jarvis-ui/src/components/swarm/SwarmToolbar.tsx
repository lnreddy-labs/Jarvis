import React from "react";
import type { SwarmRecord } from "../../types/jarvis";
import { RefreshIcon, TrashIcon } from "./SwarmPrimitives";
import {
  SWARM_PRESETS,
  type NormalizedSwarmStatus,
  type SwarmKpis,
  type SwarmPreset,
} from "./types";

export interface SwarmToolbarProps {
  isEmbedded: boolean;
  swarms: SwarmRecord[];
  selectedSwarmId: string | null;
  activeSwarm: SwarmRecord | null;
  activeSwarmNormStatus: NormalizedSwarmStatus;
  kpis: SwarmKpis;
  hasActiveOrBlockedWorker: boolean;
  stoppingSwarm: boolean;
  updatingStatus: boolean;
  loadingDetail: boolean;
  confirmDelete: boolean;
  deleting: boolean;
  onSelectSwarm: (swarmId: string | null) => void;
  onOpenLaunchModal: (preset?: SwarmPreset) => void;
  onStopSwarm: () => void;
  onUpdateSwarmStatus: (nextStatus: "active" | "paused" | "completed") => void;
  onRefreshSwarm: (swarmId: string) => void;
  onRequestDelete: () => void;
  onConfirmDelete: () => void;
  onCancelDelete: () => void;
}

export const SwarmToolbar: React.FC<SwarmToolbarProps> = ({
  isEmbedded,
  swarms,
  selectedSwarmId,
  activeSwarm,
  activeSwarmNormStatus,
  kpis,
  hasActiveOrBlockedWorker,
  stoppingSwarm,
  updatingStatus,
  loadingDetail,
  confirmDelete,
  deleting,
  onSelectSwarm,
  onOpenLaunchModal,
  onStopSwarm,
  onUpdateSwarmStatus,
  onRefreshSwarm,
  onRequestDelete,
  onConfirmDelete,
  onCancelDelete,
}) => {
  if (isEmbedded) {
    if (!activeSwarm) return null;
    return (
      <div className="swarm-embedded-bar">
        <div className="swarm-inline-stats" aria-label="Swarm mission metrics">
          <span className={`swarm-dot status-${activeSwarmNormStatus}`} aria-hidden="true" />
          <span className={kpis.working > 0 ? "is-working" : ""}>{kpis.working} working</span>
          {kpis.blocked > 0 && (
            <>
              <span className="swarm-stat-sep" aria-hidden="true">
                ·
              </span>
              <span className="is-blocked">{kpis.blocked} blocked</span>
            </>
          )}
          <span className="swarm-stat-sep" aria-hidden="true">
            ·
          </span>
          <span className={kpis.done > 0 ? "is-done" : ""}>{kpis.done} done</span>
          <span className="swarm-stat-sep" aria-hidden="true">
            ·
          </span>
          <span>
            {kpis.messages} {kpis.messages === 1 ? "post" : "posts"}
          </span>
          {kpis.worktrees > 0 && (
            <>
              <span className="swarm-stat-sep" aria-hidden="true">
                ·
              </span>
              <span
                className="is-worktree"
                title={`${kpis.worktrees} isolated git worktree${kpis.worktrees === 1 ? "" : "s"}`}
              >
                {kpis.worktrees} wt
              </span>
            </>
          )}
        </div>

        <div className="swarm-toolbar-actions">
          {hasActiveOrBlockedWorker && (
            <button
              type="button"
              className="swarm-tb-btn is-stop-all"
              disabled={stoppingSwarm}
              onClick={onStopSwarm}
              title="Cancel all active and blocked workers immediately"
            >
              {stoppingSwarm ? "Stopping…" : "Stop All"}
            </button>
          )}
          {activeSwarmNormStatus === "active" && (
            <button
              type="button"
              className="swarm-tb-btn"
              disabled={updatingStatus}
              onClick={() => onUpdateSwarmStatus("paused")}
            >
              Pause
            </button>
          )}
          {(activeSwarmNormStatus === "paused" || activeSwarmNormStatus === "completed") && (
            <button
              type="button"
              className="swarm-tb-btn"
              disabled={updatingStatus}
              onClick={() => onUpdateSwarmStatus("active")}
            >
              Resume
            </button>
          )}
          <button
            type="button"
            className="swarm-icon-btn"
            disabled={loadingDetail}
            onClick={() => onRefreshSwarm(activeSwarm.id)}
            title="Refresh swarm board"
            aria-label="Refresh swarm board"
          >
            <RefreshIcon spinning={loadingDetail} />
          </button>
        </div>
      </div>
    );
  }

  return (
    <div className="swarm-toolbar">
      <div className="swarm-toolbar-left">
        {swarms.length > 0 && (
          <div className="swarm-select-wrap">
            <span
              className={`swarm-dot swarm-select-dot status-${activeSwarmNormStatus}`}
              aria-hidden="true"
            />
            <select
              className="swarm-select"
              value={selectedSwarmId ?? ""}
              onChange={(e) => onSelectSwarm(e.target.value || null)}
              aria-label="Select swarm"
            >
              {swarms.map((sw) => (
                <option key={sw.id} value={sw.id}>
                  {sw.title}
                </option>
              ))}
            </select>
            <span className="swarm-select-caret" aria-hidden="true">
              ▾
            </span>
          </div>
        )}

        <button
          type="button"
          className="btn-primary swarm-new-btn"
          onClick={() => onOpenLaunchModal()}
          title="Launch a new multi-agent swarm"
        >
          + New
        </button>
      </div>

      {activeSwarm && (
        <div className="swarm-inline-stats" aria-label="Swarm mission metrics">
          <span className={kpis.working > 0 ? "is-working" : ""}>{kpis.working} working</span>
          {kpis.blocked > 0 && (
            <>
              <span className="swarm-stat-sep" aria-hidden="true">
                ·
              </span>
              <span className="is-blocked">{kpis.blocked} blocked</span>
            </>
          )}
          <span className="swarm-stat-sep" aria-hidden="true">
            ·
          </span>
          <span className={kpis.done > 0 ? "is-done" : ""}>{kpis.done} done</span>
          <span className="swarm-stat-sep" aria-hidden="true">
            ·
          </span>
          <span>
            {kpis.messages} {kpis.messages === 1 ? "post" : "posts"}
          </span>
          {kpis.worktrees > 0 && (
            <>
              <span className="swarm-stat-sep" aria-hidden="true">
                ·
              </span>
              <span
                className="is-worktree"
                title={`${kpis.worktrees} isolated git worktree${kpis.worktrees === 1 ? "" : "s"}`}
              >
                {kpis.worktrees} wt
              </span>
            </>
          )}
        </div>
      )}

      {activeSwarm && (
        <div className="swarm-toolbar-actions">
          {hasActiveOrBlockedWorker && (
            <button
              type="button"
              className="swarm-tb-btn is-stop-all"
              disabled={stoppingSwarm}
              onClick={onStopSwarm}
              title="Cancel all active and blocked workers immediately"
            >
              {stoppingSwarm ? "Stopping…" : "Stop All"}
            </button>
          )}
          {activeSwarmNormStatus === "active" && (
            <button
              type="button"
              className="swarm-tb-btn"
              disabled={updatingStatus}
              onClick={() => onUpdateSwarmStatus("paused")}
            >
              Pause
            </button>
          )}
          {(activeSwarmNormStatus === "paused" || activeSwarmNormStatus === "completed") && (
            <button
              type="button"
              className="swarm-tb-btn"
              disabled={updatingStatus}
              onClick={() => onUpdateSwarmStatus("active")}
            >
              Resume
            </button>
          )}
          {activeSwarmNormStatus !== "completed" && (
            <button
              type="button"
              className="swarm-tb-btn"
              disabled={updatingStatus}
              onClick={() => onUpdateSwarmStatus("completed")}
            >
              Complete
            </button>
          )}
          {confirmDelete ? (
            <div className="swarm-delete-confirm">
              <button
                type="button"
                className="btn-stop btn-xs"
                disabled={deleting}
                onClick={onConfirmDelete}
              >
                {deleting ? "Deleting…" : "Confirm"}
              </button>
              <button
                type="button"
                className="btn-ghost btn-xs"
                disabled={deleting}
                onClick={onCancelDelete}
              >
                Cancel
              </button>
            </div>
          ) : (
            <button
              type="button"
              className="swarm-icon-btn is-danger"
              onClick={onRequestDelete}
              title="Delete swarm"
              aria-label="Delete swarm"
            >
              <TrashIcon />
            </button>
          )}
        </div>
      )}
    </div>
  );
};

export interface SwarmEmptyStateProps {
  isLoading: boolean;
  isEmbedded: boolean;
  onOpenLaunchModal: (preset?: SwarmPreset) => void;
}

export const SwarmEmptyState: React.FC<SwarmEmptyStateProps> = ({
  isLoading,
  isEmbedded,
  onOpenLaunchModal,
}) => {
  if (isLoading) {
    return (
      <div className="swarm-empty-hero">
        <p className="muted">Loading swarm board…</p>
      </div>
    );
  }

  if (isEmbedded) {
    return (
      <div className="swarm-empty-hero">
        <p className="muted">Swarm board is initializing for this mission.</p>
      </div>
    );
  }

  return (
    <div className="swarm-empty-hero">
      <div className="swarm-empty-icon" aria-hidden="true">
        <svg
          width="24"
          height="24"
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.8"
        >
          <circle cx="12" cy="5" r="2.5" />
          <circle cx="5" cy="18" r="2.5" />
          <circle cx="19" cy="18" r="2.5" />
          <path d="M10.7 7.2L6.3 15.8M13.3 7.2l4.4 8.6M7.5 18h9" strokeLinecap="round" />
        </svg>
      </div>
      <h3 className="swarm-empty-title">Launch a Multi-Agent Swarm</h3>
      <p className="swarm-empty-sub">
        Coordinate specialist agents on a shared mission board with live <code>@mention</code>{" "}
        steering, isolated git worktrees, and real-time worker inspection.
      </p>
      <button type="button" className="btn-primary" onClick={() => onOpenLaunchModal()}>
        + Launch Your First Swarm
      </button>
      <div className="swarm-presets-row">
        {SWARM_PRESETS.map((preset) => (
          <button
            key={preset.label}
            type="button"
            className="swarm-preset-btn"
            onClick={() => onOpenLaunchModal(preset)}
          >
            {preset.label} →
          </button>
        ))}
      </div>
    </div>
  );
};
