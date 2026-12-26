import React from "react";
import type { AutomationRecord } from "../../types/jarvis";
import {
  formatDateTime,
  formatDurationMs,
  formatRelativeAgo,
  statusPillMeta,
} from "./scheduleHelpers";
import type {
  AggregatedAutomationRun,
  HistoryStatusCounts,
  RunHistoryStatusFilter,
} from "./types";

export interface AutomationRunHistoryViewProps {
  automations: AutomationRecord[];
  allRuns: AggregatedAutomationRun[];
  filteredRuns: AggregatedAutomationRun[];
  totalRunsCount: number;
  historyStatusFilter: RunHistoryStatusFilter;
  historyStatusCounts: HistoryStatusCounts;
  historyAutomationFilter: string;
  historySearch: string;
  nowMs: number;
  replayingRunId: string | null;
  exportingAuditRunId: string | null;
  onStatusFilterChange: (status: RunHistoryStatusFilter) => void;
  onAutomationFilterChange: (automationId: string) => void;
  onSearchChange: (search: string) => void;
  onResetFilters: () => void;
  onGoToAutomations: () => void;
  onOpenThread: (threadId: string) => void;
  onDryRunReplay: (runId: string, automationName: string) => Promise<void>;
  onExportAuditJson: (runId: string) => Promise<void>;
}

export const AutomationRunHistoryView: React.FC<AutomationRunHistoryViewProps> = ({
  automations,
  allRuns,
  filteredRuns,
  totalRunsCount,
  historyStatusFilter,
  historyStatusCounts,
  historyAutomationFilter,
  historySearch,
  nowMs,
  replayingRunId,
  exportingAuditRunId,
  onStatusFilterChange,
  onAutomationFilterChange,
  onSearchChange,
  onResetFilters,
  onGoToAutomations,
  onOpenThread,
  onDryRunReplay,
  onExportAuditJson,
}) => {
  return (
    <div className="auto-history-view">
      <div className="auto-history-toolbar">
        <div className="automations-filter-pills" role="tablist" aria-label="Filter runs by status">
          {(
            [
              ["all", "All", historyStatusCounts.all],
              ["completed", "Completed", historyStatusCounts.completed],
              ["running", "Running", historyStatusCounts.running],
              ["waiting", "Waiting", historyStatusCounts.waiting],
              ["failed", "Failed", historyStatusCounts.failed],
            ] as Array<[RunHistoryStatusFilter, string, number]>
          ).map(([key, label, count]) => (
            <button
              key={key}
              type="button"
              role="tab"
              aria-selected={historyStatusFilter === key}
              className={`auto-filter-pill ${historyStatusFilter === key ? "active" : ""}`}
              onClick={() => onStatusFilterChange(key)}
            >
              <span>{label}</span>
              <span className="auto-pill-count">{count}</span>
            </button>
          ))}
        </div>

        <div className="auto-history-controls">
          <select
            className="auto-history-select"
            aria-label="Filter runs by automation"
            value={historyAutomationFilter}
            onChange={(e) => onAutomationFilterChange(e.target.value)}
          >
            <option value="all">All Automations ({automations.length})</option>
            {automations.map((auto) => (
              <option key={auto.id} value={auto.id}>
                {auto.name} ({auto.total_runs})
              </option>
            ))}
          </select>

          <input
            type="text"
            className="automations-search"
            placeholder="Search runs, triggers, errors..."
            value={historySearch}
            onChange={(e) => onSearchChange(e.target.value)}
            aria-label="Search run history"
          />
        </div>
      </div>

      <div className="auto-history-panel">
        <div className="auto-history-panel-head">
          <div className="auto-history-panel-meta">
            <span>
              Showing <strong>{filteredRuns.length}</strong> of{" "}
              <strong>{allRuns.length}</strong> recent{" "}
              {allRuns.length === 1 ? "run" : "runs"}
              {totalRunsCount > allRuns.length ? ` (${totalRunsCount} total)` : ""}
            </span>
          </div>
          {(historyStatusFilter !== "all" ||
            historyAutomationFilter !== "all" ||
            historySearch.trim() !== "") && (
            <button
              type="button"
              className="btn-ghost btn-xs"
              onClick={onResetFilters}
            >
              Reset Filters
            </button>
          )}
        </div>

        {filteredRuns.length === 0 ? (
          <div className="auto-history-list">
            <div className="automations-empty">
              <p className="muted">
                {allRuns.length === 0
                  ? "No automation runs recorded yet. Trigger an automation to start building run history."
                  : "No runs match the current filters."}
              </p>
              {allRuns.length === 0 ? (
                <button
                  type="button"
                  className="btn-primary"
                  onClick={onGoToAutomations}
                >
                  Go to Automations
                </button>
              ) : (
                <button
                  type="button"
                  className="btn-secondary"
                  onClick={onResetFilters}
                >
                  Clear Filters
                </button>
              )}
            </div>
          </div>
        ) : (
          <div className="auto-history-list">
            {filteredRuns.map((run) => {
              const pill = statusPillMeta(run.status);
              const isReplaying = replayingRunId === run.id;
              const isExporting = exportingAuditRunId === run.id;
              return (
                <div
                  key={run.id}
                  role="button"
                  tabIndex={0}
                  className="auto-history-row auto-run-row-clickable"
                  onClick={() => {
                    if (run.thread_id) onOpenThread(run.thread_id);
                  }}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" || e.key === " ") {
                      e.preventDefault();
                      if (run.thread_id) onOpenThread(run.thread_id);
                    }
                  }}
                >
                  <div className="auto-history-row-top">
                    <div className="auto-history-row-main">
                      <span className={`auto-status-pill tone-${pill.tone}`}>
                        <span className={`auto-status-dot tone-${pill.tone}`} />
                        <span>{pill.label}</span>
                      </span>
                      <span
                        className="auto-history-name"
                        title={`${run.automationName} (${run.automationId})`}
                      >
                        {run.automationName}
                      </span>
                      <span className="auto-trigger-badge">{run.trigger_source}</span>
                      <span className="auto-history-time-group">
                        <span className="automation-run-time">
                          {formatDateTime(run.started_at)}
                        </span>
                        <span className="auto-run-rel-time">
                          ({formatRelativeAgo(run.started_at, nowMs)})
                        </span>
                      </span>
                      <span className="auto-run-metrics">
                        {formatDurationMs(run.duration_ms)} · {run.steps_taken}{" "}
                        {run.steps_taken === 1 ? "step" : "steps"}
                      </span>
                    </div>

                    <div className="auto-run-row-actions">
                      <button
                        type="button"
                        className="auto-run-secondary-btn"
                        title="Replay this run as a dry run"
                        disabled={isReplaying}
                        onClick={(e) => {
                          e.stopPropagation();
                          void onDryRunReplay(run.id, run.automationName);
                        }}
                        onKeyDown={(e) => e.stopPropagation()}
                      >
                        {isReplaying ? "Replaying..." : "Dry Run"}
                      </button>
                      <button
                        type="button"
                        className="auto-run-secondary-btn"
                        title="Download full audit JSON bundle for this run"
                        disabled={isExporting}
                        onClick={(e) => {
                          e.stopPropagation();
                          void onExportAuditJson(run.id);
                        }}
                        onKeyDown={(e) => e.stopPropagation()}
                      >
                        {isExporting ? "Exporting..." : "Audit JSON"}
                      </button>
                      <span className="auto-open-thread-cue" aria-hidden="true">
                        <span>Open Thread</span>
                        <span className="auto-open-thread-arrow">→</span>
                      </span>
                    </div>
                  </div>

                  {run.error && (
                    <div className="auto-history-error" title={run.error}>
                      {run.error}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
};
