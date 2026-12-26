import React from "react";
import type { AutomationRecord } from "../../types/jarvis";
import {
  formatCountdown,
  formatDateTime,
  formatDurationMs,
  formatRelativeAgo,
  isOnceAutomation,
  primaryScheduleSummary,
  statusPillMeta,
} from "./scheduleHelpers";
import type { TabCounts, ViewTab } from "./types";

export interface AutomationListPaneProps {
  totalAutomationsCount: number;
  filtered: AutomationRecord[];
  viewTab: ViewTab;
  tabCounts: TabCounts;
  selectedId: string | null;
  nowMs: number;
  togglingId: string | null;
  runningId: string | null;
  archivingId: string | null;
  confirmDeleteId: string | null;
  deletingId: string | null;
  onSelect: (id: string) => void;
  onCreateNew: () => void;
  onToggle: (auto: AutomationRecord, nextEnabled: boolean) => Promise<void>;
  onOpenThread: (threadId: string) => void;
  onRunNow: (auto: AutomationRecord, dryRun: boolean) => Promise<void>;
  onRestore: (auto: AutomationRecord) => void;
  onArchive: (auto: AutomationRecord, archived: boolean) => Promise<void>;
  onConfirmDeleteChange: (id: string | null) => void;
  onDelete: (auto: AutomationRecord) => Promise<void>;
}

export const AutomationListPane: React.FC<AutomationListPaneProps> = ({
  totalAutomationsCount,
  filtered,
  viewTab,
  tabCounts,
  selectedId,
  nowMs,
  togglingId,
  runningId,
  archivingId,
  confirmDeleteId,
  deletingId,
  onSelect,
  onCreateNew,
  onToggle,
  onOpenThread,
  onRunNow,
  onRestore,
  onArchive,
  onConfirmDeleteChange,
  onDelete,
}) => {
  return (
    <div className="automations-list-pane">
      {filtered.length === 0 ? (
        <div className="automations-empty">
          <p className="muted">
            {totalAutomationsCount === 0
              ? "No automations configured yet."
              : viewTab === "archived" && tabCounts.archived === 0
                ? "Nothing archived yet. One-time reminders move here automatically after they run."
                : viewTab === "onetime" && tabCounts.onetime === 0
                  ? "No upcoming one-time reminders. Create one with the Once (One-Time) schedule."
                  : "No automations match the current filter."}
          </p>
          {totalAutomationsCount === 0 && (
            <button type="button" className="btn-primary" onClick={onCreateNew}>
              + Create Your First Automation
            </button>
          )}
        </div>
      ) : (
        filtered.map((auto) => {
          const isSelected = auto.id === selectedId;
          const pill = statusPillMeta(auto.last_run?.status);
          const isArchivedCard = !!auto.archived;
          const isOnce = isOnceAutomation(auto);
          const hasEventTrigger = auto.triggers.some((t) => t.type === "event");
          const hasWatchTrigger = auto.triggers.some((t) => t.type === "watch-folder");
          const countdown =
            auto.enabled && !isArchivedCard ? formatCountdown(auto.next_run_at, nowMs) : null;
          const archivedWhen =
            auto.archived_at ?? auto.last_run?.finished_at ?? auto.last_run?.started_at ?? null;
          return (
            <div
              key={auto.id}
              role="button"
              tabIndex={0}
              className={`automation-card ${isSelected ? "selected" : ""} ${
                !auto.enabled ? "paused" : ""} ${isArchivedCard ? "archived" : ""
              }`}
              onClick={() => onSelect(auto.id)}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  onSelect(auto.id);
                }
              }}
            >
              <div className="automation-card-top">
                <div className="automation-card-title-wrap">
                  <span className="automation-card-title truncate">{auto.name}</span>
                  <span className="automation-id-chip">{auto.id}</span>
                </div>
                {!isArchivedCard && (
                  <label
                    className="auto-switch"
                    title={auto.enabled ? "Pause automation" : "Enable automation"}
                    onClick={(e) => e.stopPropagation()}
                  >
                    <input
                      type="checkbox"
                      checked={auto.enabled}
                      disabled={togglingId === auto.id}
                      onChange={(e) => onToggle(auto, e.target.checked)}
                    />
                    <span className="auto-switch-slider" />
                  </label>
                )}
              </div>

              {auto.description && (
                <p className="automation-card-desc">{auto.description}</p>
              )}

              <div className="automation-card-schedule">
                <span className="auto-schedule-chip">
                  {primaryScheduleSummary(auto.triggers)}
                </span>
                {hasEventTrigger && (
                  <span className="auto-reactive-badge kind-event">Event</span>
                )}
                {hasWatchTrigger && (
                  <span className="auto-reactive-badge kind-watch">Watch</span>
                )}
                {isOnce && <span className="auto-onetime-badge">One-Time</span>}
                {countdown && (
                  <span className="auto-next-chip" title={formatDateTime(auto.next_run_at)}>
                    Next {countdown}
                  </span>
                )}
                {!auto.enabled && !isArchivedCard && (
                  <span className="auto-paused-chip">Paused</span>
                )}
              </div>

              <div className="automation-card-footer">
                <span className={`auto-status-pill tone-${pill.tone}`}>
                  <span className={`auto-status-dot tone-${pill.tone}`} />
                  <span>{pill.label}</span>
                </span>
                <span
                  className={`auto-runs-badge ${auto.total_runs > 0 ? "has-runs" : ""}`}
                >
                  <span className="auto-runs-badge-count">
                    {auto.total_runs} {auto.total_runs === 1 ? "run" : "runs"}
                  </span>
                  {auto.last_run && (
                    <>
                      <span className="auto-runs-badge-sep">·</span>
                      <span className="auto-runs-badge-ago">
                        {formatRelativeAgo(auto.last_run.started_at, nowMs)}
                      </span>
                    </>
                  )}
                </span>
              </div>

              {isArchivedCard ? (
                <div className="auto-archived-block">
                  <div className="auto-archived-head">
                    <span className="auto-archived-pill">
                      {auto.last_run?.status === "completed" ? "Completed · Archived" : "Archived"}
                    </span>
                    {archivedWhen && (
                      <span className="muted auto-archived-when">
                        {formatDateTime(archivedWhen)}
                      </span>
                    )}
                  </div>
                  <div className="auto-archived-result">
                    {auto.last_run ? (
                      <>
                        <span>
                          {statusPillMeta(auto.last_run.status).label} ·{" "}
                          {formatDurationMs(auto.last_run.duration_ms)} · {auto.last_run.steps_taken}{" "}
                          {auto.last_run.steps_taken === 1 ? "step" : "steps"}
                        </span>
                        {auto.last_run.error && (
                          <span className="auto-archived-error" title={auto.last_run.error}>
                            {auto.last_run.error}
                          </span>
                        )}
                      </>
                    ) : (
                      <span>No run recorded yet.</span>
                    )}
                  </div>
                  <div className="auto-card-actions" onClick={(e) => e.stopPropagation()}>
                    {auto.last_run?.thread_id && (
                      <button
                        type="button"
                        className="auto-card-btn primary"
                        onClick={() => onOpenThread(auto.last_run!.thread_id)}
                      >
                        View Result ↗
                      </button>
                    )}
                    <button
                      type="button"
                      className="auto-card-btn"
                      disabled={runningId === auto.id}
                      onClick={() => void onRunNow(auto, false)}
                    >
                      {runningId === auto.id ? "Starting..." : "Run Again"}
                    </button>
                    <button
                      type="button"
                      className="auto-card-btn"
                      disabled={archivingId === auto.id}
                      onClick={() => onRestore(auto)}
                    >
                      Restore
                    </button>
                    {confirmDeleteId === auto.id ? (
                      <>
                        <button
                          type="button"
                          className="auto-card-btn danger"
                          disabled={deletingId === auto.id}
                          onClick={() => void onDelete(auto)}
                        >
                          {deletingId === auto.id ? "Deleting..." : "Confirm Delete"}
                        </button>
                        <button
                          type="button"
                          className="auto-card-btn"
                          onClick={() => onConfirmDeleteChange(null)}
                        >
                          Cancel
                        </button>
                      </>
                    ) : (
                      <button
                        type="button"
                        className="auto-card-btn danger"
                        onClick={() => onConfirmDeleteChange(auto.id)}
                      >
                        Delete
                      </button>
                    )}
                  </div>
                </div>
              ) : (
                <div className="auto-card-actions" onClick={(e) => e.stopPropagation()}>
                  <button
                    type="button"
                    className="auto-card-btn subtle"
                    title="Move to Archived (keeps run history)"
                    disabled={archivingId === auto.id}
                    onClick={() => void onArchive(auto, true)}
                  >
                    Archive
                  </button>
                </div>
              )}
            </div>
          );
        })
      )}
    </div>
  );
};
